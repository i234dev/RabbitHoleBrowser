//! `Encode` / `Decode` for the content-thread messages (`ToContent`,
//! `FromContent`) and the types they carry.
//!
//! Every enum has explicit numeric tags, written as one `match` per enum in
//! the encoder (exhaustive: a new variant does not compile until it has a
//! tag) and the inverse in the decoder. Tags are part of the wire format:
//! never renumber, only add.
//!
//! Not plain data, and how it crosses (see docs/multiprocess.md):
//! - `Request.redirect_check` (a closure) is not encoded and decodes as
//!   `None`. Brokered fetches carry a separate redirect-check flag.
//! - `&'static str` values (`Loading` phase, `Hover.cursor`, `MemReport`
//!   label, the `Sec-Fetch-Site` of a redirect chain) are sent as strings
//!   and mapped onto fixed tables on decode; unknown strings decode to a
//!   safe default. Nothing is leaked.
//! - `Favicon` crosses as raster RGBA.
//! - `Download` events never cross ([`crosses_process`]); the reserved tag
//!   decodes to an error.
//! - `Frame.video` and `Frame.raster_timing` are not encoded. The canvas
//!   pixels may travel out of band ([`encode_frame`] / [`decode_frame`]).
//!   The video plane of a frame follows the frame in the same message
//!   ([`VideoInfo`]); the pictures themselves go through shared memory.
//! - A sticky inset backed by a process-local math expression is resolved
//!   against the layer's viewport before crossing the channel.

use std::sync::Arc;

use rabbithole_engine::consent::{Choice, ConsentOutcome};
use rabbithole_engine::gfx::{Color, Image, Rect};
use rabbithole_engine::layout::paint::{LayerMotion, PageLayer, RasterForeground, VideoBackdrop, VideoGroupFilter, VideoPlane, MAX_GROUP_FILTERS, MAX_VIDEO_BACKDROPS};
use rabbithole_engine::layout::StickyPatch;
use rabbithole_engine::net::{
    Body, CacheMode, CredentialsMode, Destination, NavigationRedirectContext, NetEvent, Priority, RedirectMode, ReferrerPolicy,
    Request, RequestHeaderValue, RequestMode, Url,
};
use rabbithole_engine::net::{FetchError, Response, ResponseType};
use rabbithole_engine::net::CookieContext;
use rabbithole_engine::script::{WindowInfo, WindowMessage, WindowOpenRequest};
use rabbithole_engine::style::{Edges, FilterOp, Length};
use rabbithole_engine::{Modifiers, Viewport};

use super::wire::{Decode, Encode, Reader, WireError, Writer};
use crate::autocookies::{ConsentMode, ConsentPolicy, ConsentEvent, SiteRule};
use crate::gui::browsing_context::BlankOrigin;
use crate::gui::content::{ContentSettings, DomRow, Frame, FromContent, KeyInput, NodeDetails, PageState, Pixels, ToContent, ViewSize};
use crate::gui::shortcut::{IconCandidate, PageLinks};

/// Largest width or height accepted for a frame canvas or an icon.
pub const MAX_DIMENSION: u32 = 16384;

/// Known `Hover.cursor` values; unknown ones decode to the first.
const CURSORS: [&str; 3] = ["default", "pointer", "text"];
/// Known `Loading` phases; unknown ones decode to the first.
const PHASES: [&str; 4] = ["Loading", "Running scripts", "Loading images", "Loading scripts"];
/// Known `MemReport` labels; unknown ones decode to the first.
const MEM_LABELS: [&str; 5] = ["ipc", "suspended", "low memory", "trim", "nav finish"];

/// The entry of `table` equal to `s`, else the first entry.
fn known(table: &'static [&'static str], s: &str) -> &'static str {
    table.iter().copied().find(|k| *k == s).unwrap_or(table[0])
}

/// Does this message cross a process boundary? Downloads and context
/// handoffs are sent directly to the UI by the browser.
pub fn crosses_process(msg: &FromContent) -> bool {
    !matches!(msg, FromContent::Download(_) | FromContent::ContextHandoff { .. })
}

/// Enum with explicit tags: the encoder match is exhaustive.
macro_rules! tagged {
    ($t:ty, $name:literal, { $($v:path = $n:literal),* $(,)? }) => {
        impl Encode for $t {
            fn encode(&self, w: &mut Writer) { w.tag(match self { $($v => $n,)* }); }
        }
        impl Decode for $t {
            fn decode(r: &mut Reader) -> Result<Self, WireError> {
                match r.tag()? { $($n => Ok($v),)* t => Err(WireError::Tag($name, t)) }
            }
        }
    };
}

tagged!(Destination, "Destination", {
    Destination::Document = 0, Destination::Frame = 1, Destination::IFrame = 2, Destination::Image = 3,
    Destination::Style = 4, Destination::Script = 5, Destination::Worker = 6, Destination::SharedWorker = 7,
    Destination::AudioWorklet = 8, Destination::PaintWorklet = 9, Destination::Font = 10, Destination::Audio = 11,
    Destination::Video = 12, Destination::Empty = 13,
});
tagged!(RequestMode, "RequestMode", {
    RequestMode::Navigate = 0, RequestMode::SameOrigin = 1, RequestMode::NoCors = 2, RequestMode::Cors = 3,
});
tagged!(CredentialsMode, "CredentialsMode", {
    CredentialsMode::Omit = 0, CredentialsMode::SameOrigin = 1, CredentialsMode::Include = 2,
});
tagged!(RedirectMode, "RedirectMode", {
    RedirectMode::Follow = 0, RedirectMode::Error = 1, RedirectMode::Manual = 2,
});
tagged!(ReferrerPolicy, "ReferrerPolicy", {
    ReferrerPolicy::NoReferrer = 0, ReferrerPolicy::NoReferrerWhenDowngrade = 1, ReferrerPolicy::Origin = 2,
    ReferrerPolicy::OriginWhenCrossOrigin = 3, ReferrerPolicy::SameOrigin = 4, ReferrerPolicy::StrictOrigin = 5,
    ReferrerPolicy::StrictOriginWhenCrossOrigin = 6, ReferrerPolicy::UnsafeUrl = 7,
});
tagged!(CacheMode, "CacheMode", {
    CacheMode::Default = 0, CacheMode::NoStore = 1, CacheMode::Reload = 2, CacheMode::NoCache = 3,
    CacheMode::ForceCache = 4, CacheMode::OnlyIfCached = 5,
});
tagged!(Priority, "Priority", {
    Priority::Lowest = 0, Priority::Low = 1, Priority::Medium = 2, Priority::High = 3, Priority::Highest = 4,
});
tagged!(ResponseType, "ResponseType", {
    ResponseType::Basic = 0, ResponseType::Cors = 1, ResponseType::Default = 2, ResponseType::Opaque = 3, ResponseType::OpaqueRedirect = 4,
});
tagged!(ConsentMode, "ConsentMode", { ConsentMode::Off = 0, ConsentMode::Accept = 1, ConsentMode::Reject = 2 });
tagged!(SiteRule, "SiteRule", { SiteRule::Accept = 0, SiteRule::Reject = 1, SiteRule::Never = 2 });
tagged!(Choice, "Choice", { Choice::Accept = 0, Choice::Reject = 1 });
tagged!(ConsentOutcome, "ConsentOutcome", {
    ConsentOutcome::Accepted = 0, ConsentOutcome::Rejected = 1, ConsentOutcome::NoButton = 2, ConsentOutcome::StillShown = 3,
});

// ------------------------------------------------------------ plain data

impl Encode for Rect {
    fn encode(&self, w: &mut Writer) { self.x.encode(w); self.y.encode(w); self.w.encode(w); self.h.encode(w); }
}
impl Decode for Rect {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Rect { x: f32::decode(r)?, y: f32::decode(r)?, w: f32::decode(r)?, h: f32::decode(r)? })
    }
}

impl Encode for Color {
    fn encode(&self, w: &mut Writer) { w.u8(self.r); w.u8(self.g); w.u8(self.b); w.u8(self.a); }
}
impl Decode for Color {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Color { r: r.u8()?, g: r.u8()?, b: r.u8()?, a: r.u8()? })
    }
}

impl Encode for Modifiers {
    fn encode(&self, w: &mut Writer) { self.ctrl.encode(w); self.shift.encode(w); self.alt.encode(w); self.meta.encode(w); }
}
impl Decode for Modifiers {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Modifiers { ctrl: bool::decode(r)?, shift: bool::decode(r)?, alt: bool::decode(r)?, meta: bool::decode(r)? })
    }
}

impl Encode for Viewport {
    fn encode(&self, w: &mut Writer) { self.width.encode(w); self.height.encode(w); }
}
impl Decode for Viewport {
    fn decode(r: &mut Reader) -> Result<Self, WireError> { Ok(Viewport { width: f32::decode(r)?, height: f32::decode(r)? }) }
}

impl Encode for ViewSize {
    fn encode(&self, w: &mut Writer) { self.viewport.encode(w); self.scale.encode(w); self.width.encode(w); self.height.encode(w); }
}
impl Decode for ViewSize {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(ViewSize { viewport: Viewport::decode(r)?, scale: f32::decode(r)?, width: u32::decode(r)?, height: u32::decode(r)? })
    }
}

impl Encode for Url {
    fn encode(&self, w: &mut Writer) {
        self.scheme.encode(w);
        self.username.encode(w);
        self.password.encode(w);
        self.host.encode(w);
        self.has_host.encode(w);
        self.port.encode(w);
        self.path.encode(w);
        self.opaque_path.encode(w);
        self.query.encode(w);
        self.fragment.encode(w);
    }
}
impl Decode for Url {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Url {
            scheme: String::decode(r)?,
            username: String::decode(r)?,
            password: String::decode(r)?,
            host: String::decode(r)?,
            has_host: bool::decode(r)?,
            port: Option::<u16>::decode(r)?,
            path: String::decode(r)?,
            opaque_path: bool::decode(r)?,
            query: Option::<String>::decode(r)?,
            fragment: Option::<String>::decode(r)?,
        })
    }
}

impl Encode for Body {
    fn encode(&self, w: &mut Writer) { self.content_type.encode(w); w.byte_vec(&self.data); }
}
impl Decode for Body {
    fn decode(r: &mut Reader) -> Result<Self, WireError> { Ok(Body { content_type: String::decode(r)?, data: r.byte_vec()? }) }
}

impl Encode for RequestHeaderValue {
    fn encode(&self, w: &mut Writer) { w.byte_vec(self.as_bytes()); }
}
impl Decode for RequestHeaderValue {
    fn decode(r: &mut Reader) -> Result<Self, WireError> { Ok(RequestHeaderValue::from_bytes(r.byte_vec()?)) }
}

impl Encode for NavigationRedirectContext {
    fn encode(&self, w: &mut Writer) { self.site().encode(w); self.same_site_chain().encode(w); }
}
impl Decode for NavigationRedirectContext {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let site = String::decode(r)?;
        Ok(NavigationRedirectContext::from_parts(&site, bool::decode(r)?))
    }
}

impl Encode for Request {
    fn encode(&self, w: &mut Writer) {
        self.method.encode(w);
        self.url.encode(w);
        self.body.encode(w);
        self.headers.encode(w);
        self.referer.encode(w);
        self.initiator.encode(w);
        self.navigation_redirect.encode(w);
        self.follow_redirects.encode(w);
        self.dest.encode(w);
        self.mode.encode(w);
        self.credentials.encode(w);
        self.redirect.encode(w);
        self.referrer_policy.encode(w);
        self.cache.encode(w);
        self.priority.encode(w);
        self.script_encoding.is_some().encode(w);
        if let Some(name) = self.script_encoding {
            w.byte_vec(name.as_bytes());
        }
    }
}
impl Decode for Request {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let mut req = Request {
            method: String::decode(r)?,
            url: Url::decode(r)?,
            body: Option::<Body>::decode(r)?,
            headers: Vec::<(String, RequestHeaderValue)>::decode(r)?,
            referer: Option::<Url>::decode(r)?,
            initiator: Option::<Url>::decode(r)?,
            navigation_redirect: Option::<NavigationRedirectContext>::decode(r)?,
            follow_redirects: bool::decode(r)?,
            dest: Destination::decode(r)?,
            script_encoding: None,
            mode: Option::<RequestMode>::decode(r)?,
            credentials: CredentialsMode::decode(r)?,
            redirect: RedirectMode::decode(r)?,
            referrer_policy: ReferrerPolicy::decode(r)?,
            cache: CacheMode::decode(r)?,
            priority: Option::<Priority>::decode(r)?,
            redirect_check: None,
            redirect_handoff: None,
        };
        if bool::decode(r)? {
            // Match borrowed bytes against the fixed table. Never allocate
            // or intern a renderer-supplied label, or accept a non-script hint.
            let len = r.len(1)?;
            if req.dest != Destination::Script || len > 32 {
                return Err(WireError::Invalid("script encoding"));
            }
            let bytes = r.take(len)?;
            let name = rabbithole_engine::net::encoding::NAMES.iter().copied()
                .find(|name| name.as_bytes() == bytes)
                .ok_or(WireError::Invalid("script encoding"))?;
            req.script_encoding = Some(name);
        }
        Ok(req)
    }
}

impl Encode for NetEvent {
    fn encode(&self, w: &mut Writer) {
        self.method.encode(w);
        self.url.encode(w);
        self.dest.encode(w);
        self.status.encode(w);
        self.content_type.encode(w);
        self.size.encode(w);
        self.duration.encode(w);
        self.error.encode(w);
    }
}
impl Decode for NetEvent {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(NetEvent {
            method: String::decode(r)?,
            url: Url::decode(r)?,
            dest: Destination::decode(r)?,
            status: Option::<u16>::decode(r)?,
            content_type: String::decode(r)?,
            size: Option::<u64>::decode(r)?,
            duration: std::time::Duration::decode(r)?,
            error: Option::<String>::decode(r)?,
        })
    }
}

impl Encode for FetchError {
    fn encode(&self, w: &mut Writer) {
        match self {
            FetchError::Blocked(s) => { w.tag(0); s.encode(w); }
            FetchError::UnsupportedScheme(s) => { w.tag(1); s.encode(w); }
            FetchError::Io(s) => { w.tag(2); s.encode(w); }
            FetchError::Http(code) => { w.tag(3); code.encode(w); }
            FetchError::Timeout => w.tag(4),
            FetchError::TooLarge => w.tag(5),
            FetchError::Cors(s) => { w.tag(6); s.encode(w); }
            FetchError::Robots(s) => { w.tag(7); s.encode(w); }
            FetchError::Other(s) => { w.tag(8); s.encode(w); }
        }
    }
}
impl Decode for FetchError {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => FetchError::Blocked(String::decode(r)?),
            1 => FetchError::UnsupportedScheme(String::decode(r)?),
            2 => FetchError::Io(String::decode(r)?),
            3 => FetchError::Http(u16::decode(r)?),
            4 => FetchError::Timeout,
            5 => FetchError::TooLarge,
            6 => FetchError::Cors(String::decode(r)?),
            7 => FetchError::Robots(String::decode(r)?),
            8 => FetchError::Other(String::decode(r)?),
            t => return Err(WireError::Tag("FetchError", t)),
        })
    }
}

impl Encode for Response {
    fn encode(&self, w: &mut Writer) {
        self.url.encode(w);
        self.status.encode(w);
        self.content_type.encode(w);
        self.charset.encode(w);
        w.byte_vec(&self.body);
        self.headers.encode(w);
        self.status_text.encode(w);
    }
}
impl Decode for Response {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Response {
            url: Url::decode(r)?,
            status: u16::decode(r)?,
            content_type: String::decode(r)?,
            charset: Option::<String>::decode(r)?,
            body: r.byte_vec()?,
            headers: Vec::<(String, String)>::decode(r)?,
            status_text: Option::<String>::decode(r)?,
        })
    }
}

impl Encode for WindowMessage {
    fn encode(&self, w: &mut Writer) { self.source.encode(w); self.data.encode(w); self.origin.encode(w); self.target_origin_key.encode(w); }
}
impl Decode for WindowMessage {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(WindowMessage { source: u64::decode(r)?, data: String::decode(r)?, origin: String::decode(r)?, target_origin_key: Option::<String>::decode(r)? })
    }
}

impl Encode for WindowOpenRequest {
    fn encode(&self, w: &mut Writer) {
        self.source.encode(w);
        self.source_origin.encode(w);
        self.source_url.encode(w);
        self.source_base_url.encode(w);
        self.url.encode(w);
        self.name.encode(w);
        self.noopener.encode(w);
        self.noreferrer.encode(w);
    }
}
impl Decode for WindowOpenRequest {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(WindowOpenRequest {
            source: u64::decode(r)?,
            source_origin: String::decode(r)?,
            source_url: Url::decode(r)?,
            source_base_url: Url::decode(r)?,
            url: Option::<Url>::decode(r)?,
            name: String::decode(r)?,
            noopener: bool::decode(r)?,
            noreferrer: bool::decode(r)?,
        })
    }
}

impl Encode for WindowInfo {
    fn encode(&self, w: &mut Writer) {
        self.url.encode(w);
        self.base_url.encode(w);
        self.origin.encode(w);
        self.origin_key.encode(w);
        self.opener.encode(w);
        self.closed.encode(w);
        self.name.encode(w);
    }
}
impl Decode for WindowInfo {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(WindowInfo {
            url: Url::decode(r)?,
            base_url: Url::decode(r)?,
            origin: String::decode(r)?,
            origin_key: String::decode(r)?,
            opener: Option::<u64>::decode(r)?,
            closed: bool::decode(r)?,
            name: String::decode(r)?,
        })
    }
}

impl Encode for CookieContext {
    fn encode(&self, w: &mut Writer) {
        self.initiator.encode(w);
        self.top_level_navigation.encode(w);
        self.safe_method.encode(w);
        self.same_site_chain.encode(w);
    }
}
impl Decode for CookieContext {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(CookieContext {
            initiator: Option::<Url>::decode(r)?,
            top_level_navigation: bool::decode(r)?,
            safe_method: bool::decode(r)?,
            same_site_chain: bool::decode(r)?,
        })
    }
}

impl Encode for BlankOrigin {
    fn encode(&self, w: &mut Writer) { self.origin.encode(w); self.key.encode(w); self.base_url.encode(w); }
}
impl Decode for BlankOrigin {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(BlankOrigin { origin: String::decode(r)?, key: String::decode(r)?, base_url: Url::decode(r)? })
    }
}

impl Encode for ConsentPolicy {
    fn encode(&self, w: &mut Writer) { self.mode.encode(w); self.sites.encode(w); }
}
impl Decode for ConsentPolicy {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(ConsentPolicy { mode: ConsentMode::decode(r)?, sites: std::collections::BTreeMap::decode(r)? })
    }
}

impl Encode for ContentSettings {
    fn encode(&self, w: &mut Writer) {
        self.javascript.encode(w);
        self.images.encode(w);
        self.block_trackers.encode(w);
        self.adblock_allowed.encode(w);
        self.accept_language.encode(w);
        self.download_dir.encode(w);
        self.ask_download.encode(w);
        self.consent.encode(w);
    }
}
impl Decode for ContentSettings {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(ContentSettings {
            javascript: bool::decode(r)?,
            images: bool::decode(r)?,
            block_trackers: bool::decode(r)?,
            adblock_allowed: std::collections::BTreeSet::decode(r)?,
            accept_language: String::decode(r)?,
            download_dir: std::path::PathBuf::decode(r)?,
            ask_download: bool::decode(r)?,
            consent: ConsentPolicy::decode(r)?,
        })
    }
}

impl Encode for KeyInput {
    fn encode(&self, w: &mut Writer) {
        self.key.encode(w);
        self.code.encode(w);
        self.text.encode(w);
        self.mods.encode(w);
        self.repeat.encode(w);
        self.pressed.encode(w);
        self.clipboard.encode(w);
    }
}
impl Decode for KeyInput {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(KeyInput {
            key: String::decode(r)?,
            code: String::decode(r)?,
            text: Option::<String>::decode(r)?,
            mods: Modifiers::decode(r)?,
            repeat: bool::decode(r)?,
            pressed: bool::decode(r)?,
            clipboard: Option::<String>::decode(r)?,
        })
    }
}

impl Encode for DomRow {
    fn encode(&self, w: &mut Writer) { self.node.encode(w); self.depth.encode(w); self.label.encode(w); self.is_text.encode(w); }
}
impl Decode for DomRow {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(DomRow { node: usize::decode(r)?, depth: usize::decode(r)?, label: String::decode(r)?, is_text: bool::decode(r)? })
    }
}

impl Encode for NodeDetails {
    fn encode(&self, w: &mut Writer) { self.node.encode(w); self.styles.encode(w); self.attrs.encode(w); }
}
impl Decode for NodeDetails {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(NodeDetails { node: Option::<usize>::decode(r)?, styles: Vec::decode(r)?, attrs: Vec::decode(r)? })
    }
}

impl Encode for PageState {
    fn encode(&self, w: &mut Writer) {
        self.editing.encode(w);
        self.key_listeners.encode(w);
        self.focused.encode(w);
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        self.focus_control.encode(w);
        self.wheel_listeners.encode(w);
        self.wheel_blocking.encode(w);
        self.scroll_lock_x.encode(w);
        self.scroll_lock_y.encode(w);
        self.has_selection.encode(w);
        self.inner_scroll_target.encode(w);
        self.blocked.encode(w);
        self.fullscreen.encode(w);
        self.orientation.code().encode(w);
    }
}
impl Decode for PageState {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(PageState {
            editing: bool::decode(r)?,
            key_listeners: bool::decode(r)?,
            focused: bool::decode(r)?,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            focus_control: Option::decode(r)?,
            wheel_listeners: bool::decode(r)?,
            wheel_blocking: bool::decode(r)?,
            scroll_lock_x: bool::decode(r)?,
            scroll_lock_y: bool::decode(r)?,
            has_selection: bool::decode(r)?,
            inner_scroll_target: bool::decode(r)?,
            blocked: u64::decode(r)?,
            fullscreen: bool::decode(r)?,
            orientation: crate::gui::content::OrientationLock::from_code(u8::decode(r)?),
        })
    }
}

impl Encode for ConsentEvent {
    fn encode(&self, w: &mut Writer) {
        self.host.encode(w);
        self.url.encode(w);
        self.outcome.encode(w);
        self.choice.encode(w);
        self.button.encode(w);
        self.vendor.encode(w);
        self.in_frame.encode(w);
        self.steps.encode(w);
    }
}
impl Decode for ConsentEvent {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(ConsentEvent {
            host: String::decode(r)?,
            url: String::decode(r)?,
            outcome: ConsentOutcome::decode(r)?,
            choice: Choice::decode(r)?,
            button: String::decode(r)?,
            vendor: Option::<String>::decode(r)?,
            in_frame: bool::decode(r)?,
            steps: Vec::decode(r)?,
        })
    }
}

impl Encode for IconCandidate {
    fn encode(&self, w: &mut Writer) { self.url.encode(w); self.size.encode(w); }
}
impl Decode for IconCandidate {
    fn decode(r: &mut Reader) -> Result<Self, WireError> { Ok(IconCandidate { url: Url::decode(r)?, size: Option::<u32>::decode(r)? }) }
}

impl Encode for PageLinks {
    fn encode(&self, w: &mut Writer) { self.page.encode(w); self.title.encode(w); self.manifest.encode(w); self.icons.encode(w); }
}
impl Decode for PageLinks {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(PageLinks { page: Url::decode(r)?, title: String::decode(r)?, manifest: Option::<Url>::decode(r)?, icons: Vec::decode(r)? })
    }
}

// ------------------------------------------------------- favicon (raster)

/// An icon as raster RGBA, or none when it has no usable raster (broken,
/// empty or inconsistent). Vector and animated images send the pixels they
/// currently show.
fn encode_icon(icon: &Option<Arc<Image>>, w: &mut Writer) {
    let raster = icon.as_ref().filter(|i| !i.broken && i.width > 0 && i.height > 0 && i.width <= MAX_DIMENSION && i.height <= MAX_DIMENSION).and_then(|i| {
        let len = i.width as usize * i.height as usize * 4;
        [i.pixels(), i.rgba.as_slice()].into_iter().find(|p| p.len() == len).map(|p| (i, p))
    });
    match raster {
        None => w.u8(0),
        Some((i, pixels)) => {
            w.u8(1);
            w.u32(i.width);
            w.u32(i.height);
            w.u32(i.natural_width);
            w.u32(i.natural_height);
            w.byte_vec(pixels);
        }
    }
}

fn decode_icon(r: &mut Reader) -> Result<Option<Arc<Image>>, WireError> {
    match r.u8()? {
        0 => Ok(None),
        1 => {
            let (width, height, natural_width, natural_height) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
            if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION { return Err(WireError::Invalid("icon size")); }
            let rgba = r.byte_vec()?;
            if rgba.len() as u64 != width as u64 * height as u64 * 4 { return Err(WireError::Invalid("icon pixels")); }
            Ok(Some(Arc::new(Image {
                width, height, rgba, video_frame: false, natural_width, natural_height,
                frame_raster: false, anim: None, broken: false, no_ratio: false, vector: None, unoriented: None, source: None,
            })))
        }
        _ => Err(WireError::Invalid("option")),
    }
}

// ----------------------------------------------------------------- frames

impl Encode for Length {
    fn encode(&self, w: &mut Writer) {
        match self {
            Length::Px(v) => { w.tag(0); v.encode(w); }
            Length::Percent(v) => { w.tag(1); v.encode(w); }
            Length::Auto => w.tag(2),
            Length::Calc(a, b) => { w.tag(3); a.encode(w); b.encode(w); }
            Length::MinContent => w.tag(4),
            Length::MaxContent => w.tag(5),
            Length::FitContent => w.tag(6),
            // An index into a table of this process: meaningless elsewhere.
            Length::Math(_) => w.tag(2),
        }
    }
}
impl Decode for Length {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        match r.tag()? {
            0 => Ok(Length::Px(f32::decode(r)?)),
            1 => Ok(Length::Percent(f32::decode(r)?)),
            2 => Ok(Length::Auto),
            3 => Ok(Length::Calc(f32::decode(r)?, f32::decode(r)?)),
            4 => Ok(Length::MinContent),
            5 => Ok(Length::MaxContent),
            6 => Ok(Length::FitContent),
            t => Err(WireError::Tag("Length", t)),
        }
    }
}

impl Encode for StickyPatch {
    fn encode(&self, w: &mut Writer) {
        self.item.encode(w);
        self.scope.encode(w);
        self.margin_rect.encode(w);
        self.border_rect.encode(w);
        self.cb.encode(w);
        self.inset.top.encode(w);
        self.inset.right.encode(w);
        self.inset.bottom.encode(w);
        self.inset.left.encode(w);
        self.bounds.encode(w);
        self.port.encode(w);
    }
}
impl Decode for StickyPatch {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(StickyPatch {
            item: usize::decode(r)?,
            scope: u32::decode(r)?,
            margin_rect: Rect::decode(r)?,
            border_rect: Rect::decode(r)?,
            cb: Rect::decode(r)?,
            inset: Edges { top: Length::decode(r)?, right: Length::decode(r)?, bottom: Length::decode(r)?, left: Length::decode(r)? },
            bounds: Rect::decode(r)?,
            port: Option::<Rect>::decode(r)?,
        })
    }
}

impl Encode for LayerMotion {
    fn encode(&self, w: &mut Writer) {
        match self {
            LayerMotion::Fixed => w.tag(0),
            LayerMotion::Scroll => w.tag(1),
            LayerMotion::Sticky { patch, viewport, at } => {
                // The math table belongs to the renderer. Resolve only these
                // insets, with the same axis bases as sticky_offset_for.
                let mut patch = *patch;
                let resolve = |value: Length, base: f32| match value {
                    Length::Math(_) => value.resolve(base).filter(|v| v.is_finite()).map_or(Length::Auto, Length::Px),
                    other => other,
                };
                patch.inset.top = resolve(patch.inset.top, viewport.1);
                patch.inset.bottom = resolve(patch.inset.bottom, viewport.1);
                patch.inset.left = resolve(patch.inset.left, viewport.0);
                patch.inset.right = resolve(patch.inset.right, viewport.0);
                w.tag(2);
                patch.encode(w);
                viewport.encode(w);
                at.encode(w);
            }
        }
    }
}
impl Decode for LayerMotion {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        match r.tag()? {
            0 => Ok(LayerMotion::Fixed),
            1 => Ok(LayerMotion::Scroll),
            2 => Ok(LayerMotion::Sticky { patch: StickyPatch::decode(r)?, viewport: <(f32, f32)>::decode(r)?, at: <(f32, f32)>::decode(r)? }),
            t => Err(WireError::Tag("LayerMotion", t)),
        }
    }
}

impl Encode for PageLayer {
    fn encode(&self, w: &mut Writer) {
        self.motion.encode(w);
        let bands = self.band_list();
        w.len(bands.len());
        for (bounds, band) in bands {
            bounds.encode(w);
            let (width, pixels) = band.parts();
            w.len(width);
            w.u32_vec(pixels);
        }
    }
}
impl Decode for PageLayer {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let motion = LayerMotion::decode(r)?;
        // Each band takes at least a rect (16 bytes), a width and a length.
        let n = r.len(32)?;
        let mut bands = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            let bounds = Rect::decode(r)?;
            let width = r.len(0)?;
            let pixels = r.u32_vec()?;
            if width > MAX_DIMENSION as usize { return Err(WireError::Invalid("layer width")); }
            let band = RasterForeground::from_parts(width, pixels).ok_or(WireError::Invalid("layer band"))?;
            bands.push((bounds, band));
        }
        PageLayer::from_bands(motion, bands).ok_or(WireError::Invalid("layer bands"))
    }
}

/// Encode a frame. With `pixels == false` the canvas pixels are left out
/// (only its size is written): the transport delivers them through shared
/// memory and hands them to [`decode_frame`]. `video` and `raster_timing`
/// are never encoded.
pub fn encode_frame(frame: &Frame, w: &mut Writer, pixels: bool) {
    frame.seq.encode(w);
    frame.origin.encode(w);
    frame.scale.encode(w);
    frame.scroll.encode(w);
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    frame.remote_revision.encode(w);
    frame.content.encode(w);
    frame.background.encode(w);
    frame.scroll_containers.as_slice().encode(w);
    w.len(frame.layers.len());
    for layer in &frame.layers { layer.encode(w); }
    w.u32(frame.canvas.width);
    w.u32(frame.canvas.height);
    pixels.encode(w);
    if pixels { w.u32_vec(&frame.canvas.data); }
}

/// Decode a frame. If the message carries the pixels they are used;
/// otherwise `canvas` must be given and match the encoded size.
pub fn decode_frame(r: &mut Reader, canvas: Option<Arc<Pixels>>) -> Result<Frame, WireError> {
    decode_frame_with(r, |_, _| canvas)
}

/// Like [`decode_frame`], but the canvas is made from the encoded size
/// (`canvas_for(width, height)`), for pixels that live in shared memory.
pub fn decode_frame_with(r: &mut Reader, canvas_for: impl FnOnce(u32, u32) -> Option<Arc<Pixels>>) -> Result<Frame, WireError> {
    decode_frame_payload(r, canvas_for, true)
}

/// The chunk protocol already supplied the pixel storage. Reject a second
/// inline image before allocating or decoding its payload.
#[cfg(target_os = "macos")]
pub fn decode_chunked_frame(r: &mut Reader, canvas: impl FnOnce(u32, u32) -> Option<Arc<Pixels>>) -> Result<Frame, WireError> {
    decode_frame_payload(r, canvas, false)
}

fn decode_frame_payload(r: &mut Reader, canvas_for: impl FnOnce(u32, u32) -> Option<Arc<Pixels>>, inline: bool) -> Result<Frame, WireError> {
    let seq = u64::decode(r)?;
    let origin = <(f32, f32)>::decode(r)?;
    let scale = f32::decode(r)?;
    let scroll = <(f32, f32)>::decode(r)?;
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    let remote_revision = u64::decode(r)?;
    let content = <(f32, f32)>::decode(r)?;
    let background = Color::decode(r)?;
    let scroll_containers = Vec::<(Rect, bool, bool, bool)>::decode(r)?;
    // Each layer takes at least a tag, a count and (below) nothing more.
    let n = r.len(12)?;
    let mut layers = Vec::with_capacity(n.min(64));
    for _ in 0..n { layers.push(Arc::new(PageLayer::decode(r)?)); }
    let (width, height) = (r.u32()?, r.u32()?);
    if width > MAX_DIMENSION || height > MAX_DIMENSION { return Err(WireError::Invalid("frame size")); }
    let canvas = if bool::decode(r)? {
        if !inline { return Err(WireError::Invalid("inline pixels in credited frame")); }
        let data = r.u32_vec()?;
        if data.len() as u64 != width as u64 * height as u64 { return Err(WireError::Invalid("frame pixels")); }
        Arc::new(Pixels { width, height, data: data.into() })
    } else {
        let canvas = canvas_for(width, height).ok_or(WireError::Invalid("frame canvas"))?;
        if (canvas.width, canvas.height) != (width, height) || canvas.data.len() as u64 != width as u64 * height as u64 {
            return Err(WireError::Invalid("frame canvas size"));
        }
        canvas
    };
    Ok(Frame {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        remote_revision,
        seq, video: Vec::new(), layers, raster_timing: None, canvas, origin, scale, scroll, content, background, scroll_containers: Arc::new(scroll_containers),
    })
}

// ------------------------------------------------------------------- video

/// Largest width or height of a video picture a renderer may send.
pub const MAX_VIDEO_DIMENSION: u32 = 8192;
/// Largest video picture (RGBA bytes): 4096 x 8192 pixels.
pub const MAX_VIDEO_BYTES: usize = 128 * 1024 * 1024;
/// Most partially covered pixels a video plane lists.
const MAX_VIDEO_EDGES: usize = 1 << 18;
/// Most pixels of the page foreground over a video.
const MAX_VIDEO_FOREGROUND: usize = 1 << 24;

/// Is `(width, height)` a picture size the browser accepts?
pub fn video_size_ok(width: u32, height: u32) -> bool {
    width >= 1 && height >= 1 && width <= MAX_VIDEO_DIMENSION && height <= MAX_VIDEO_DIMENSION
        && (width as usize).saturating_mul(height as usize).saturating_mul(4) <= MAX_VIDEO_BYTES
}

/// The video of a frame: which stream shows it, the size of its pictures and
/// where the pictures go.
pub struct VideoInfo {
    pub stream: u32,
    pub size: (u32, u32),
    pub plane: VideoPlane,
}

impl Encode for VideoInfo {
    fn encode(&self, w: &mut Writer) {
        w.u32(self.stream);
        w.u32(self.size.0);
        w.u32(self.size.1);
        let p = &self.plane;
        p.dest.encode(w);
        p.src.encode(w);
        p.clip.encode(w);
        p.pixelated.encode(w);
        match &p.foreground {
            Some(f) => {
                w.u8(1);
                let (width, pixels) = f.parts();
                w.len(width);
                w.u32_vec(pixels);
            }
            None => w.u8(0),
        }
        w.len(p.edges().len());
        for &(x, y, color) in p.edges() {
            w.u32(x);
            w.u32(y);
            w.u32(color);
        }
        w.len(p.clipped().len());
        for &(x, y, color, coverage) in p.clipped() {
            w.u32(x);
            w.u32(y);
            w.u32(color);
            w.u8(coverage);
        }
        p.device_clip().encode(w);
        p.raster_offset_y().encode(w);
        // Boxes with a `url()` or `drop-shadow()` filter never reach a plane.
        w.len(p.backdrops().len());
        for b in p.backdrops() {
            b.rect.encode(w);
            for (h, v) in b.radii { h.encode(w); v.encode(w); }
            w.len(b.filters.len());
            for f in &b.filters {
                let (tag, v) = match f {
                    FilterOp::Blur(v) => (0u8, *v), FilterOp::Brightness(v) => (1, *v), FilterOp::Contrast(v) => (2, *v),
                    FilterOp::Grayscale(v) => (3, *v), FilterOp::Sepia(v) => (4, *v), FilterOp::Saturate(v) => (5, *v),
                    FilterOp::HueRotate(v) => (6, *v), FilterOp::Invert(v) => (7, *v), FilterOp::Opacity(v) => (8, *v),
                    FilterOp::DropShadow { .. } | FilterOp::Url(_) => (255, 0.0),
                };
                w.u8(tag);
                v.encode(w);
            }
        }
        // A group filter holds pixel-wise functions only (no blur, shadow or url).
        match p.group_filter() {
            Some(g) => {
                w.u8(1);
                w.len(g.filters.len());
                for f in &g.filters {
                    let (tag, v) = match f {
                        FilterOp::Brightness(v) => (1u8, *v), FilterOp::Contrast(v) => (2, *v),
                        FilterOp::Grayscale(v) => (3, *v), FilterOp::Sepia(v) => (4, *v), FilterOp::Saturate(v) => (5, *v),
                        FilterOp::HueRotate(v) => (6, *v), FilterOp::Invert(v) => (7, *v), FilterOp::Opacity(v) => (8, *v),
                        FilterOp::Blur(_) | FilterOp::DropShadow { .. } | FilterOp::Url(_) => (255, 0.0),
                    };
                    w.u8(tag);
                    v.encode(w);
                }
                match &g.inner {
                    Some(f) => {
                        w.u8(1);
                        let (width, pixels) = f.parts();
                        w.len(width);
                        w.u32_vec(pixels);
                    }
                    None => w.u8(0),
                }
            }
            None => w.u8(0),
        }
    }
}

fn decode_backdrop(r: &mut Reader) -> Result<VideoBackdrop, WireError> {
    let rect = sane_rect(Rect::decode(r)?)?;
    let mut radii = [(0.0f32, 0.0f32); 4];
    for corner in &mut radii {
        let (h, v) = (f32::decode(r)?, f32::decode(r)?);
        if ![h, v].iter().all(|x| x.is_finite() && (0.0..=1e7).contains(x)) { return Err(WireError::Invalid("backdrop radii")); }
        *corner = (h, v);
    }
    let n = r.len(5)?;
    if n > 16 { return Err(WireError::Length(n as u64)); }
    let mut filters = Vec::with_capacity(n);
    for _ in 0..n {
        let tag = r.u8()?;
        let v = f32::decode(r)?;
        if !v.is_finite() || v.abs() > 1e4 { return Err(WireError::Invalid("backdrop filter")); }
        filters.push(match tag {
            0 => FilterOp::Blur(v), 1 => FilterOp::Brightness(v), 2 => FilterOp::Contrast(v), 3 => FilterOp::Grayscale(v),
            4 => FilterOp::Sepia(v), 5 => FilterOp::Saturate(v), 6 => FilterOp::HueRotate(v), 7 => FilterOp::Invert(v),
            8 => FilterOp::Opacity(v), _ => return Err(WireError::Invalid("backdrop filter tag")),
        });
    }
    Ok(VideoBackdrop { rect, radii, filters })
}

/// A rectangle of finite, moderate numbers.
fn sane_rect(r: Rect) -> Result<Rect, WireError> {
    if [r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite() && v.abs() <= 1e7) && r.w >= 0.0 && r.h >= 0.0 {
        Ok(r)
    } else {
        Err(WireError::Invalid("video rect"))
    }
}

impl Decode for VideoInfo {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let stream = r.u32()?;
        let size = (r.u32()?, r.u32()?);
        if !video_size_ok(size.0, size.1) { return Err(WireError::Invalid("video size")); }
        let dest = sane_rect(Rect::decode(r)?)?;
        let src = sane_rect(Rect::decode(r)?)?;
        let clip = sane_rect(Rect::decode(r)?)?;
        let pixelated = bool::decode(r)?;
        let foreground = match r.u8()? {
            0 => None,
            1 => {
                let width = r.len(0)?;
                let pixels = r.u32_vec()?;
                if width > MAX_DIMENSION as usize || pixels.len() > MAX_VIDEO_FOREGROUND { return Err(WireError::Invalid("video foreground")); }
                Some(Arc::new(RasterForeground::from_parts(width, pixels).ok_or(WireError::Invalid("video foreground"))?))
            }
            _ => return Err(WireError::Invalid("video foreground tag")),
        };
        // Each edge takes three u32.
        let n = r.len(12)?;
        if n > MAX_VIDEO_EDGES { return Err(WireError::Length(n as u64)); }
        let mut edges = Vec::with_capacity(n.min(4096));
        for _ in 0..n { edges.push((r.u32()?, r.u32()?, r.u32()?)); }
        // Pixels an irregular clip leaves uncovered: three u32 and a u8 each.
        let n = r.len(13)?;
        if n > MAX_VIDEO_EDGES { return Err(WireError::Length(n as u64)); }
        let mut clipped = Vec::with_capacity(n.min(4096));
        for _ in 0..n { clipped.push((r.u32()?, r.u32()?, r.u32()?, r.u8()?)); }
        let device_clip = sane_rect(Rect::decode(r)?)?;
        let offset = f32::decode(r)?;
        if !offset.is_finite() || offset.abs() > 1e7 { return Err(WireError::Invalid("video offset")); }
        let n = r.len(1)?;
        if n > MAX_VIDEO_BACKDROPS { return Err(WireError::Length(n as u64)); }
        let mut backdrops = Vec::with_capacity(n);
        for _ in 0..n { backdrops.push(decode_backdrop(r)?); }
        let group = match r.u8()? {
            0 => None,
            1 => {
                let n = r.len(5)?;
                if n > MAX_GROUP_FILTERS { return Err(WireError::Length(n as u64)); }
                let mut filters = Vec::with_capacity(n);
                for _ in 0..n {
                    let tag = r.u8()?;
                    let v = f32::decode(r)?;
                    if !v.is_finite() || v.abs() > 1e4 { return Err(WireError::Invalid("group filter")); }
                    filters.push(match tag {
                        1 => FilterOp::Brightness(v), 2 => FilterOp::Contrast(v), 3 => FilterOp::Grayscale(v),
                        4 => FilterOp::Sepia(v), 5 => FilterOp::Saturate(v), 6 => FilterOp::HueRotate(v), 7 => FilterOp::Invert(v),
                        8 => FilterOp::Opacity(v), _ => return Err(WireError::Invalid("group filter tag")),
                    });
                }
                let inner = match r.u8()? {
                    0 => None,
                    1 => {
                        let width = r.len(0)?;
                        let pixels = r.u32_vec()?;
                        if width > MAX_DIMENSION as usize || pixels.len() > MAX_VIDEO_FOREGROUND { return Err(WireError::Invalid("group foreground")); }
                        Some(Arc::new(RasterForeground::from_parts(width, pixels).ok_or(WireError::Invalid("group foreground"))?))
                    }
                    _ => return Err(WireError::Invalid("group foreground tag")),
                };
                Some(VideoGroupFilter { filters, inner })
            }
            _ => return Err(WireError::Invalid("group filter flag")),
        };
        Ok(VideoInfo { stream, size, plane: VideoPlane::from_parts(dest, src, clip, pixelated, foreground, edges, clipped, device_clip, offset, backdrops, group) })
    }
}

// --------------------------------------------------------------- messages

impl Encode for ToContent {
    fn encode(&self, w: &mut Writer) {
        match self {
            ToContent::Navigate { request, push_history } => { w.tag(0); request.encode(w); push_history.encode(w); }
            ToContent::ContextNavigate { id, ticket, request, replace, blank, javascript_origin } => {
                w.tag(1);
                id.encode(w);
                ticket.encode(w);
                request.encode(w);
                replace.encode(w);
                blank.encode(w);
                javascript_origin.encode(w);
            }
            ToContent::ContextMessage { id, ticket, message } => { w.tag(2); id.encode(w); ticket.encode(w); message.encode(w); }
            ToContent::LoadHtml { html, url, push_history } => { w.tag(3); html.encode(w); url.encode(w); push_history.encode(w); }
            ToContent::TraverseSameDocument(url) => { w.tag(4); url.encode(w); }
            ToContent::Stop => w.tag(5),
            ToContent::ExitFullscreen => w.tag(39),
            ToContent::TrimMemory => w.tag(6),
            ToContent::Settle => w.tag(7),
            ToContent::MemReport(label) => { w.tag(8); label.encode(w); }
            ToContent::Resize(size) => { w.tag(9); size.encode(w); }
            ToContent::SetActive(active) => { w.tag(10); active.encode(w); }
            ToContent::Scroll { x, y } => { w.tag(11); x.encode(w); y.encode(w); }
            ToContent::PointerMove { x, y, mods } => { w.tag(12); x.encode(w); y.encode(w); mods.encode(w); }
            ToContent::PointerLeave { mods } => { w.tag(13); mods.encode(w); }
            ToContent::PointerDown { x, y, button, mods, click_count } => {
                w.tag(14);
                x.encode(w);
                y.encode(w);
                button.encode(w);
                mods.encode(w);
                click_count.encode(w);
            }
            ToContent::PointerUp { x, y, button, mods, inside } => {
                w.tag(15);
                x.encode(w);
                y.encode(w);
                button.encode(w);
                mods.encode(w);
                inside.encode(w);
            }
            ToContent::Wheel { x, y, dx, dy, mods, scrolled } => {
                w.tag(16);
                x.encode(w);
                y.encode(w);
                dx.encode(w);
                dy.encode(w);
                mods.encode(w);
                scrolled.encode(w);
            }
            ToContent::TouchScroll { x, y, dx, dy } => { w.tag(17); x.encode(w); y.encode(w); dx.encode(w); dy.encode(w); }
            ToContent::Key(key) => { w.tag(18); key.encode(w); }
            ToContent::Text(text) => { w.tag(19); text.encode(w); }
            ToContent::Find(text) => { w.tag(20); text.encode(w); }
            ToContent::FindStep(step) => { w.tag(21); step.encode(w); }
            ToContent::FindClose => w.tag(22),
            ToContent::SelectOption { node, index } => { w.tag(23); node.encode(w); index.encode(w); }
            ToContent::CopySelection => w.tag(24),
            ToContent::Eval(text) => { w.tag(25); text.encode(w); }
            ToContent::JavascriptUrl(url) => { w.tag(26); url.encode(w); }
            ToContent::ShowText => w.tag(27),
            ToContent::ShortcutLinks => w.tag(28),
            ToContent::ShowReader { source, push_history } => { w.tag(29); source.encode(w); push_history.encode(w); }
            ToContent::Settings(settings) => { w.tag(30); settings.encode(w); }
            ToContent::PrintPdf(path) => { w.tag(31); path.encode(w); }
            ToContent::InspectTree => w.tag(32),
            ToContent::CopyElements => w.tag(33),
            ToContent::InspectNode(node) => { w.tag(34); node.encode(w); }
            ToContent::InspectAt { x, y } => { w.tag(35); x.encode(w); y.encode(w); }
            ToContent::SaveUrl(url) => { w.tag(36); url.encode(w); }
            ToContent::Shutdown => w.tag(37),
            ToContent::Crash => w.tag(38),
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            ToContent::RemoteLoaded { id, navigation, document } => {
                w.tag(40); id.encode(w); navigation.encode(w); document.encode(w);
            }
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            ToContent::RemoteMessage { message, origin } => { w.tag(41); message.encode(w); origin.encode(w); }
            // (Test-only message: never sent between processes.)
            #[cfg(test)]
            ToContent::RepaintEveryScroll => w.tag(255),
            #[cfg(test)]
            ToContent::TestVideoFrame { .. } => w.tag(254),
        }
    }
}

impl Decode for ToContent {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => ToContent::Navigate { request: Request::decode(r)?, push_history: bool::decode(r)? },
            1 => ToContent::ContextNavigate {
                id: u64::decode(r)?,
                ticket: u64::decode(r)?,
                request: Request::decode(r)?,
                replace: bool::decode(r)?,
                blank: Option::<BlankOrigin>::decode(r)?,
                javascript_origin: Option::<String>::decode(r)?,
            },
            2 => ToContent::ContextMessage { id: u64::decode(r)?, ticket: u64::decode(r)?, message: WindowMessage::decode(r)? },
            3 => ToContent::LoadHtml { html: String::decode(r)?, url: Url::decode(r)?, push_history: bool::decode(r)? },
            4 => ToContent::TraverseSameDocument(Url::decode(r)?),
            5 => ToContent::Stop,
            6 => ToContent::TrimMemory,
            7 => ToContent::Settle,
            8 => ToContent::MemReport(known(&MEM_LABELS, &String::decode(r)?)),
            9 => ToContent::Resize(ViewSize::decode(r)?),
            10 => ToContent::SetActive(bool::decode(r)?),
            11 => ToContent::Scroll { x: f32::decode(r)?, y: f32::decode(r)? },
            12 => ToContent::PointerMove { x: f32::decode(r)?, y: f32::decode(r)?, mods: Modifiers::decode(r)? },
            13 => ToContent::PointerLeave { mods: Modifiers::decode(r)? },
            14 => ToContent::PointerDown {
                x: f32::decode(r)?,
                y: f32::decode(r)?,
                button: u8::decode(r)?,
                mods: Modifiers::decode(r)?,
                click_count: u8::decode(r)?,
            },
            15 => ToContent::PointerUp {
                x: f32::decode(r)?,
                y: f32::decode(r)?,
                button: u8::decode(r)?,
                mods: Modifiers::decode(r)?,
                inside: bool::decode(r)?,
            },
            16 => ToContent::Wheel {
                x: f32::decode(r)?,
                y: f32::decode(r)?,
                dx: f32::decode(r)?,
                dy: f32::decode(r)?,
                mods: Modifiers::decode(r)?,
                scrolled: bool::decode(r)?,
            },
            17 => ToContent::TouchScroll { x: f32::decode(r)?, y: f32::decode(r)?, dx: f32::decode(r)?, dy: f32::decode(r)? },
            18 => ToContent::Key(KeyInput::decode(r)?),
            19 => ToContent::Text(String::decode(r)?),
            20 => ToContent::Find(String::decode(r)?),
            21 => ToContent::FindStep(isize::decode(r)?),
            22 => ToContent::FindClose,
            23 => ToContent::SelectOption { node: usize::decode(r)?, index: usize::decode(r)? },
            24 => ToContent::CopySelection,
            25 => ToContent::Eval(String::decode(r)?),
            26 => ToContent::JavascriptUrl(Url::decode(r)?),
            27 => ToContent::ShowText,
            28 => ToContent::ShortcutLinks,
            29 => ToContent::ShowReader { source: Url::decode(r)?, push_history: bool::decode(r)? },
            30 => ToContent::Settings(ContentSettings::decode(r)?),
            31 => ToContent::PrintPdf(std::path::PathBuf::decode(r)?),
            32 => ToContent::InspectTree,
            33 => ToContent::CopyElements,
            34 => ToContent::InspectNode(Option::<usize>::decode(r)?),
            35 => ToContent::InspectAt { x: f32::decode(r)?, y: f32::decode(r)? },
            36 => ToContent::SaveUrl(Url::decode(r)?),
            37 => ToContent::Shutdown,
            38 => ToContent::Crash,
            39 => ToContent::ExitFullscreen,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            40 => ToContent::RemoteLoaded { id: u64::decode(r)?, navigation: u64::decode(r)?, document: u64::decode(r)? },
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            41 => ToContent::RemoteMessage {
                message: rabbithole_engine::RemoteMessage::decode(r)?,
                origin: super::embedding::read_origin(r)?,
            },
            t => return Err(WireError::Tag("ToContent", t)),
        })
    }
}

impl Encode for FromContent {
    /// Frames carry their pixels (see [`encode_frame`] for the shared
    /// memory variant). `Download` encodes as a reserved tag that does not
    /// decode: check [`crosses_process`] first.
    fn encode(&self, w: &mut Writer) {
        match self {
            FromContent::Frame(frame) => { w.tag(0); encode_frame(frame, w, true); }
            FromContent::VideoReady => w.tag(1),
            FromContent::Committed { url, title, push_history } => { w.tag(2); url.encode(w); title.encode(w); push_history.encode(w); }
            FromContent::Loading(phase) => { w.tag(3); phase.map(str::to_string).encode(w); }
            FromContent::Title(title) => { w.tag(4); title.encode(w); }
            FromContent::UrlChanged { url, push_history } => { w.tag(5); url.encode(w); push_history.encode(w); }
            FromContent::HistoryGo(n) => { w.tag(6); n.encode(w); }
            FromContent::HistoryTraversed { delta, url } => { w.tag(7); delta.encode(w); url.encode(w); }
            FromContent::Favicon(icon) => { w.tag(8); encode_icon(icon, w); }
            FromContent::Hover { cursor, link } => { w.tag(9); cursor.encode(w); link.encode(w); }
            FromContent::State(state) => { w.tag(10); state.encode(w); }
            FromContent::Console(lines) => { w.tag(11); lines.encode(w); }
            FromContent::EvalResult(text) => { w.tag(12); text.encode(w); }
            FromContent::Navigate { request, push_history } => { w.tag(13); request.encode(w); push_history.encode(w); }
            FromContent::ContextHandoff { .. } => unreachable!("browser-only context handoff"),
            FromContent::OpenTab(url) => { w.tag(14); url.encode(w); }
            FromContent::OpenContext(id) => { w.tag(15); id.encode(w); }
            FromContent::FocusContext(id) => { w.tag(16); id.encode(w); }
            FromContent::CloseContext(id) => { w.tag(17); id.encode(w); }
            FromContent::Dialog(text) => { w.tag(18); text.encode(w); }
            FromContent::ScrollTo { x, y } => { w.tag(19); x.encode(w); y.encode(w); }
            FromContent::ScrollBy { dx, dy } => { w.tag(20); dx.encode(w); dy.encode(w); }
            FromContent::History(n) => { w.tag(21); n.encode(w); }
            FromContent::ContextMenu { link, image, has_selection } => { w.tag(22); link.encode(w); image.encode(w); has_selection.encode(w); }
            FromContent::SelectDropdown { node, options, rect } => { w.tag(23); node.encode(w); options.encode(w); rect.encode(w); }
            FromContent::Clipboard(text) => { w.tag(24); text.encode(w); }
            FromContent::Status(text) => { w.tag(25); text.encode(w); }
            FromContent::FindResult { count, current } => { w.tag(26); count.encode(w); current.encode(w); }
            FromContent::Download(_) => w.tag(27),
            FromContent::Network(event) => { w.tag(28); event.encode(w); }
            FromContent::DomTree(rows) => { w.tag(29); rows.encode(w); }
            FromContent::ElementsHtml(html) => { w.tag(30); html.encode(w); }
            FromContent::NodeDetails(details) => { w.tag(31); details.encode(w); }
            FromContent::Consent(event) => { w.tag(32); event.encode(w); }
            FromContent::Crashed(text) => { w.tag(33); text.encode(w); }
            FromContent::ShortcutLinks(links) => { w.tag(34); links.encode(w); }
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            FromContent::RemoteFrames(frames) => { w.tag(35); frames.encode(w); }
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            FromContent::RemoteMessage(message) => { w.tag(36); message.encode(w); }
        }
    }
}

impl Decode for FromContent {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Self::decode_message(r, true)
    }
}

impl FromContent {
    /// A descriptor-free renderer carries every canvas through image credits.
    pub(super) fn decode_message(r: &mut Reader, allow_inline_frame: bool) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 if !allow_inline_frame => return Err(WireError::Invalid("frame requires an image credit")),
            0 => FromContent::Frame(decode_frame(r, None)?),
            1 => FromContent::VideoReady,
            2 => FromContent::Committed { url: Url::decode(r)?, title: String::decode(r)?, push_history: bool::decode(r)? },
            3 => FromContent::Loading(Option::<String>::decode(r)?.map(|s| known(&PHASES, &s))),
            4 => FromContent::Title(String::decode(r)?),
            5 => FromContent::UrlChanged { url: Url::decode(r)?, push_history: bool::decode(r)? },
            6 => FromContent::HistoryGo(i32::decode(r)?),
            7 => FromContent::HistoryTraversed { delta: i32::decode(r)?, url: Url::decode(r)? },
            8 => FromContent::Favicon(decode_icon(r)?),
            9 => FromContent::Hover { cursor: known(&CURSORS, &String::decode(r)?), link: Option::<Url>::decode(r)? },
            10 => FromContent::State(PageState::decode(r)?),
            11 => FromContent::Console(Vec::decode(r)?),
            12 => FromContent::EvalResult(String::decode(r)?),
            13 => FromContent::Navigate { request: Request::decode(r)?, push_history: bool::decode(r)? },
            14 => FromContent::OpenTab(Url::decode(r)?),
            15 => FromContent::OpenContext(u64::decode(r)?),
            16 => FromContent::FocusContext(u64::decode(r)?),
            17 => FromContent::CloseContext(u64::decode(r)?),
            18 => FromContent::Dialog(String::decode(r)?),
            19 => FromContent::ScrollTo { x: f32::decode(r)?, y: f32::decode(r)? },
            20 => FromContent::ScrollBy { dx: f32::decode(r)?, dy: f32::decode(r)? },
            21 => FromContent::History(isize::decode(r)?),
            22 => FromContent::ContextMenu { link: Option::<Url>::decode(r)?, image: Option::<Url>::decode(r)?, has_selection: bool::decode(r)? },
            23 => FromContent::SelectDropdown { node: usize::decode(r)?, options: Vec::decode(r)?, rect: Rect::decode(r)? },
            24 => FromContent::Clipboard(String::decode(r)?),
            25 => FromContent::Status(String::decode(r)?),
            26 => FromContent::FindResult { count: usize::decode(r)?, current: usize::decode(r)? },
            27 => return Err(WireError::Invalid("download event")),
            28 => FromContent::Network(NetEvent::decode(r)?),
            29 => FromContent::DomTree(Vec::decode(r)?),
            30 => FromContent::ElementsHtml(Option::<String>::decode(r)?),
            31 => FromContent::NodeDetails(NodeDetails::decode(r)?),
            32 => FromContent::Consent(ConsentEvent::decode(r)?),
            33 => FromContent::Crashed(String::decode(r)?),
            34 => FromContent::ShortcutLinks(PageLinks::decode(r)?),
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            35 => FromContent::RemoteFrames(super::embedding::Snapshot::decode(r)?),
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            36 => FromContent::RemoteMessage(rabbithole_engine::RemoteMessage::decode(r)?),
            t => return Err(WireError::Tag("FromContent", t)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::wire::{from_bytes, to_bytes};
    use crate::gui::loader::DownloadEvent;

    fn url(s: &str) -> Url { Url::parse(s).unwrap() }

    fn request() -> Request {
        let mut r = Request::post(url("https://example.test/a?b=1#c"), Body { content_type: "text/plain".into(), data: vec![0, 1, 255] })
            .with_dest(Destination::IFrame)
            .with_header("x-a", "b")
            .with_header_bytes("x-bin", vec![0xff, 0x80, 0x00])
            .with_referer(url("https://example.test/"))
            .with_mode(RequestMode::Cors, CredentialsMode::Omit)
            .with_redirect(RedirectMode::Manual)
            .with_referrer_policy(ReferrerPolicy::UnsafeUrl)
            .with_cache_mode(CacheMode::ForceCache)
            .with_priority(Priority::Lowest);
        r.initiator = Some(url("https://origin.test/"));
        r.navigation_redirect = Some(NavigationRedirectContext::from_parts("same-site", true));
        r.follow_redirects = false;
        r
    }

    fn view() -> ViewSize { ViewSize::new(1200, 800, 2.0) }
    fn mods() -> Modifiers { Modifiers { ctrl: true, shift: false, alt: true, meta: false } }

    fn settings() -> ContentSettings {
        let mut s = ContentSettings::new(true, false, true);
        s.adblock_allowed.insert("example.test".into());
        s.download_dir = "/tmp/dl".into();
        s.ask_download = true;
        s.consent = ConsentPolicy { mode: ConsentMode::Reject, sites: [("a.test".to_string(), SiteRule::Never), ("b.test".to_string(), SiteRule::Accept)].into_iter().collect() };
        s
    }

    /// Index of each `ToContent` variant; fails to compile when one is added.
    fn to_index(m: &ToContent) -> usize {
        use ToContent as T;
        match m {
            T::Navigate { .. } => 0, T::ContextNavigate { .. } => 1, T::ContextMessage { .. } => 2, T::LoadHtml { .. } => 3,
            T::TraverseSameDocument(_) => 4, T::Stop => 5, T::TrimMemory => 6, T::Settle => 7, T::MemReport(_) => 8,
            T::Resize(_) => 9, T::SetActive(_) => 10, T::Scroll { .. } => 11, T::PointerMove { .. } => 12,
            T::PointerLeave { .. } => 13, T::PointerDown { .. } => 14, T::PointerUp { .. } => 15, T::Wheel { .. } => 16,
            T::TouchScroll { .. } => 17, T::Key(_) => 18, T::Text(_) => 19, T::Find(_) => 20, T::FindStep(_) => 21,
            T::FindClose => 22, T::SelectOption { .. } => 23, T::CopySelection => 24, T::Eval(_) => 25,
            T::JavascriptUrl(_) => 26, T::ShowText => 27, T::ShortcutLinks => 28, T::ShowReader { .. } => 29,
            T::Settings(_) => 30, T::PrintPdf(_) => 31, T::InspectTree => 32, T::CopyElements => 33, T::InspectNode(_) => 34,
            T::InspectAt { .. } => 35, T::SaveUrl(_) => 36, T::Shutdown => 37, T::Crash => 38, T::ExitFullscreen => 39,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))] T::RemoteLoaded { .. } => 40,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))] T::RemoteMessage { .. } => 41,
            #[cfg(test)] T::RepaintEveryScroll => 255,
            #[cfg(test)] T::TestVideoFrame { .. } => 254,
        }
    }
    const TO_COUNT: usize = if cfg!(any(target_os = "linux", target_os = "macos", windows)) { 42 } else { 40 };

    /// Index of each `FromContent` variant; fails to compile when one is added.
    fn from_index(m: &FromContent) -> usize {
        use FromContent as F;
        match m {
            F::Frame(_) => 0, F::VideoReady => 1, F::Committed { .. } => 2, F::Loading(_) => 3, F::Title(_) => 4,
            F::UrlChanged { .. } => 5, F::HistoryGo(_) => 6, F::HistoryTraversed { .. } => 7, F::Favicon(_) => 8,
            F::Hover { .. } => 9, F::State(_) => 10, F::Console(_) => 11, F::EvalResult(_) => 12, F::Navigate { .. } => 13,
            F::OpenTab(_) => 14, F::OpenContext(_) => 15, F::FocusContext(_) => 16, F::CloseContext(_) => 17,
            F::Dialog(_) => 18, F::ScrollTo { .. } => 19, F::ScrollBy { .. } => 20, F::History(_) => 21,
            F::ContextMenu { .. } => 22, F::SelectDropdown { .. } => 23, F::Clipboard(_) => 24, F::Status(_) => 25,
            F::FindResult { .. } => 26, F::Download(_) => 27, F::Network(_) => 28, F::DomTree(_) => 29,
            F::ElementsHtml(_) => 30, F::NodeDetails(_) => 31, F::Consent(_) => 32, F::Crashed(_) => 33,
            F::ShortcutLinks(_) => 34,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))] F::RemoteFrames(_) => 35,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))] F::RemoteMessage(_) => 36,
            F::ContextHandoff { .. } => unreachable!("not a protocol variant"),
        }
    }
    const FROM_COUNT: usize = if cfg!(any(target_os = "linux", target_os = "macos", windows)) { 37 } else { 35 };

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    fn remote_message() -> rabbithole_engine::RemoteMessage {
        rabbithole_engine::RemoteMessage { id: 8, navigation: 12, data: "payload".into(), target_origin: "https://child.test".into() }
    }

    fn to_samples() -> Vec<ToContent> {
        use ToContent as T;
        vec![
            T::Navigate { request: request(), push_history: true },
            T::ContextNavigate {
                id: 7, ticket: 9, request: request(), replace: true,
                blank: Some(BlankOrigin { origin: "https://example.test".into(), key: "k".into(), base_url: url("https://example.test/base") }),
                javascript_origin: Some("https://example.test".into()),
            },
            T::ContextMessage { id: 1, ticket: 2, message: WindowMessage { source: 3, data: "{\"a\":1}".into(), origin: "https://example.test".into(), target_origin_key: Some("key".into()) } },
            T::LoadHtml { html: "<p>héllo</p>".into(), url: url("about:blank"), push_history: false },
            T::TraverseSameDocument(url("https://example.test/#x")),
            T::Stop, T::TrimMemory, T::Settle,
            T::MemReport("low memory"),
            T::Resize(view()),
            T::SetActive(true),
            T::Scroll { x: 1.5, y: -2.25 },
            T::PointerMove { x: 1.0, y: 2.0, mods: mods() },
            T::PointerLeave { mods: mods() },
            T::PointerDown { x: 1.0, y: 2.0, button: 2, mods: mods(), click_count: 3 },
            T::PointerUp { x: 1.0, y: 2.0, button: 1, mods: mods(), inside: true },
            T::Wheel { x: 1.0, y: 2.0, dx: 3.0, dy: -4.0, mods: mods(), scrolled: true },
            T::TouchScroll { x: 1.0, y: 2.0, dx: 3.0, dy: 4.0 },
            T::Key(KeyInput { key: "a".into(), code: "KeyA".into(), text: Some("a".into()), mods: mods(), repeat: true, pressed: true, clipboard: Some("clip".into()) }),
            T::Text("ñandú".into()),
            T::Find("needle".into()),
            T::FindStep(-1),
            T::FindClose,
            T::SelectOption { node: 12, index: 3 },
            T::CopySelection,
            T::Eval("1+1".into()),
            T::JavascriptUrl(url("javascript:void(0)")),
            T::ShowText, T::ShortcutLinks,
            T::ShowReader { source: url("https://example.test/article"), push_history: true },
            T::Settings(settings()),
            T::PrintPdf("/tmp/out.pdf".into()),
            T::InspectTree, T::CopyElements,
            T::InspectNode(Some(5)),
            T::InspectAt { x: 10.0, y: 20.0 },
            T::SaveUrl(url("https://example.test/file.bin")),
            T::Shutdown, T::Crash, T::ExitFullscreen,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            T::RemoteLoaded { id: 8, navigation: 12, document: 2 },
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            T::RemoteMessage { message: remote_message(), origin: "https://parent.test".into() },
        ]
    }

    fn icon() -> Arc<Image> {
        Arc::new(Image {
            width: 2, height: 1, rgba: vec![1, 2, 3, 4, 5, 6, 7, 8], video_frame: false, natural_width: 16, natural_height: 8,
            frame_raster: false, anim: None, broken: false, no_ratio: false, vector: None, unoriented: None, source: None,
        })
    }

    fn layer(motion: LayerMotion) -> PageLayer {
        let band = RasterForeground::from_parts(3, vec![0xff00_0001, 2, 3, 4, 5, 0x8000_0006]).unwrap();
        PageLayer::from_bands(motion, vec![(Rect::new(0.0, 4.0, 3.0, 2.0), band)]).unwrap()
    }

    fn frame() -> Frame {
        let patch = StickyPatch {
            item: 3, scope: 2,
            margin_rect: Rect::new(1.0, 2.0, 3.0, 4.0), border_rect: Rect::new(5.0, 6.0, 7.0, 8.0), cb: Rect::new(0.0, 0.0, 100.0, 900.0),
            inset: Edges { top: Length::Px(4.0), right: Length::Auto, bottom: Length::Percent(5.0), left: Length::Calc(1.0, 2.0) },
            bounds: Rect::new(9.0, 9.0, 9.0, 9.0), port: Some(Rect::new(0.0, 0.0, 50.0, 60.0)),
        };
        Frame {
            seq: 42,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            remote_revision: 17,
            video: Vec::new(),
            layers: vec![
                Arc::new(layer(LayerMotion::Fixed)),
                Arc::new(layer(LayerMotion::Sticky { patch, viewport: (800.0, 600.0), at: (0.0, 12.0) })),
                Arc::new(PageLayer::from_bands(LayerMotion::Scroll, Vec::new()).unwrap()),
            ],
            raster_timing: None,
            canvas: Arc::new(Pixels { width: 3, height: 2, data: vec![1, 2, 3, 0xffffff, 5, 0x123456].into() }),
            origin: (0.0, -100.5), scale: 2.0, scroll: (1.0, 2.0), content: (800.0, 5000.0),
            background: Color::rgba(1, 2, 3, 4),
            scroll_containers: Arc::new(vec![(Rect::new(1.0, 2.0, 3.0, 4.0), true, false, true), (Rect::new(0.0, 0.0, 9.0, 9.0), false, true, false)]),
        }
    }

    fn from_samples() -> Vec<FromContent> {
        use FromContent as F;
        vec![
            F::Frame(frame()),
            F::VideoReady,
            F::Committed { url: url("https://example.test/"), title: "T".into(), push_history: true },
            F::Loading(Some("Loading images")),
            F::Title("título".into()),
            F::UrlChanged { url: url("https://example.test/#a"), push_history: false },
            F::HistoryGo(-2),
            F::HistoryTraversed { delta: 1, url: url("https://example.test/b") },
            F::Favicon(Some(icon())),
            F::Hover { cursor: "pointer", link: Some(url("https://example.test/l")) },
            F::State(PageState {
                editing: true, key_listeners: false, focused: true,
                #[cfg(any(target_os = "linux", target_os = "macos", windows))]
                focus_control: Some((7, Rect::new(1.0, 3.0, 64.0, 16.0))),
                wheel_listeners: true, wheel_blocking: false, scroll_lock_x: true, scroll_lock_y: false,
                has_selection: true, inner_scroll_target: true, blocked: 99, fullscreen: true,
                orientation: crate::gui::content::OrientationLock::Landscape,
            }),
            F::Console(vec![("log".into(), "hi".into()), ("error".into(), "bad".into())]),
            F::EvalResult("42".into()),
            F::Navigate { request: request(), push_history: true },
            F::OpenTab(url("https://example.test/new")),
            F::OpenContext(4), F::FocusContext(5), F::CloseContext(6),
            F::Dialog("alert".into()),
            F::ScrollTo { x: 1.0, y: 2.0 },
            F::ScrollBy { dx: -1.0, dy: 2.5 },
            F::History(-1),
            F::ContextMenu { link: Some(url("https://example.test/l")), image: None, has_selection: true },
            F::SelectDropdown { node: 8, options: vec![("a".into(), true, false), ("b".into(), false, true)], rect: Rect::new(1.0, 2.0, 3.0, 4.0) },
            F::Clipboard("c".into()),
            F::Status("s".into()),
            F::FindResult { count: 5, current: 2 },
            F::Download(DownloadEvent::Done { id: 1, error: None }),
            F::Network(NetEvent {
                method: "GET".into(), url: url("https://example.test/x"), dest: Destination::Image, status: Some(200),
                content_type: "image/png".into(), size: Some(1234), duration: std::time::Duration::new(1, 500), error: Some("e".into()),
            }),
            F::DomTree(vec![DomRow { node: 1, depth: 0, label: "<html>".into(), is_text: false }, DomRow { node: 2, depth: 1, label: "\"t\"".into(), is_text: true }]),
            F::ElementsHtml(Some("<html></html>".into())),
            F::NodeDetails(NodeDetails { node: Some(3), styles: vec![("color".into(), "red".into())], attrs: vec![("id".into(), "a".into())] }),
            F::Consent(ConsentEvent {
                host: "example.test".into(), url: "https://example.test/".into(), outcome: ConsentOutcome::NoButton, choice: Choice::Reject,
                button: "ok".into(), vendor: Some("v".into()), in_frame: true, steps: vec!["a".into(), "b".into()],
            }),
            F::Crashed("panic at x".into()),
            F::ShortcutLinks(PageLinks {
                page: url("https://example.test/"), title: "t".into(), manifest: Some(url("https://example.test/m.json")),
                icons: vec![IconCandidate { url: url("https://example.test/i.png"), size: Some(192) }, IconCandidate { url: url("https://example.test/j.png"), size: None }],
            }),
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            F::RemoteFrames(super::super::embedding::Snapshot { revision: 17, frames: Vec::new() }),
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            F::RemoteMessage(remote_message()),
        ]
    }

    fn frames_equal(a: &Frame, b: &Frame) {
        assert_eq!(a.seq, b.seq);
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        assert_eq!(a.remote_revision, b.remote_revision);
        assert_eq!((a.origin, a.scale, a.scroll, a.content, a.background), (b.origin, b.scale, b.scroll, b.content, b.background));
        assert_eq!((a.canvas.width, a.canvas.height, &a.canvas.data[..]), (b.canvas.width, b.canvas.height, &b.canvas.data[..]));
        assert_eq!(*a.scroll_containers, *b.scroll_containers);
        assert_eq!(a.layers.len(), b.layers.len());
        for (x, y) in a.layers.iter().zip(&b.layers) {
            assert_eq!(x.motion, y.motion);
            assert_eq!(x.band_list().len(), y.band_list().len());
            for ((rx, fx), (ry, fy)) in x.band_list().iter().zip(y.band_list()) {
                assert_eq!(rx, ry);
                assert_eq!(fx.parts(), fy.parts());
            }
        }
        assert!(b.video.is_empty() && b.raster_timing.is_none());
    }

    fn assert_same(a: &FromContent, b: &FromContent) {
        match (a, b) {
            (FromContent::Frame(x), FromContent::Frame(y)) => frames_equal(x, y),
            _ => assert_eq!(format!("{a:?}"), format!("{b:?}")),
        }
    }

    #[test]
    fn samples_cover_every_variant_once() {
        let to: Vec<usize> = to_samples().iter().map(to_index).collect();
        assert_eq!(to, (0..TO_COUNT).collect::<Vec<_>>());
        let from: Vec<usize> = from_samples().iter().map(from_index).collect();
        assert_eq!(from, (0..FROM_COUNT).collect::<Vec<_>>());
    }

    #[test]
    fn to_content_round_trips() {
        for m in to_samples() {
            let back: ToContent = from_bytes(&to_bytes(&m)).unwrap_or_else(|e| panic!("{m:?}: {e}"));
            assert_eq!(format!("{m:?}"), format!("{back:?}"));
        }
    }

    #[test]
    fn from_content_round_trips() {
        for m in from_samples() {
            if !crosses_process(&m) {
                assert!(matches!(from_bytes::<FromContent>(&to_bytes(&m)), Err(WireError::Invalid("download event"))));
                continue;
            }
            let back: FromContent = from_bytes(&to_bytes(&m)).unwrap_or_else(|e| panic!("{m:?}: {e}"));
            assert_same(&m, &back);
        }
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    fn remote_message_requires_a_canonical_sender_origin() {
        for origin in ["https://parent.test/path", "null", "file:///page"] {
            let message = ToContent::RemoteMessage { message: remote_message(), origin: origin.into() };
            assert!(matches!(from_bytes::<ToContent>(&to_bytes(&message)), Err(WireError::Invalid("remote frame origin"))));
        }
    }

    #[test]
    fn download_does_not_cross() {
        assert!(!crosses_process(&FromContent::Download(DownloadEvent::Done { id: 1, error: None })));
        assert!(crosses_process(&FromContent::VideoReady));
    }

    #[test]
    fn request_script_encoding_crosses_only_as_a_canonical_script_hint() {
        let script = Request::get(url("https://example.test/a")).with_dest(Destination::Script);
        for name in rabbithole_engine::net::encoding::NAMES {
            let request = script.clone().with_script_encoding(Some(name));
            let back: Request = from_bytes(&to_bytes(&request)).unwrap();
            assert_eq!(back.script_encoding, Some(name));
            assert!(back.headers.is_empty());
        }
        let request = script.with_script_encoding(Some(" utf-16 "));
        let bytes = to_bytes(&request);
        assert_eq!(from_bytes::<Request>(&bytes).unwrap().script_encoding, Some("UTF-16LE"));
        assert!(from_bytes::<Request>(&bytes[..bytes.len() - 1]).is_err());
        for label in ["", "utf-16", "unrecognized", "UTF-8\r\nX: label", "123456789012345678901234567890123"] {
            let mut bad = request.clone();
            bad.script_encoding = Some(label);
            assert_eq!(from_bytes::<Request>(&to_bytes(&bad)).unwrap_err(), WireError::Invalid("script encoding"));
        }
        let mut bad = request;
        bad.dest = Destination::Image;
        assert_eq!(from_bytes::<Request>(&to_bytes(&bad)).unwrap_err(), WireError::Invalid("script encoding"));
    }

    #[test]
    fn request_drops_the_redirect_check() {
        let mut r = request();
        r.redirect_check = Some(rabbithole_engine::net::RedirectCheck(Arc::new(|_| true)));
        let back: Request = from_bytes(&to_bytes(&r)).unwrap();
        assert!(back.redirect_check.is_none());
        assert_eq!(format!("{:?}", back), format!("{:?}", { let mut r = r.clone(); r.redirect_check = None; r }));
        assert_eq!(back.headers[1].1.as_bytes(), &[0xff, 0x80, 0x00]);
    }

    #[test]
    fn static_strings_map_to_tables() {
        for phase in PHASES {
            let back: FromContent = from_bytes(&to_bytes(&FromContent::Loading(Some(phase)))).unwrap();
            assert!(matches!(back, FromContent::Loading(Some(p)) if p == phase));
        }
        for cursor in CURSORS {
            let back: FromContent = from_bytes(&to_bytes(&FromContent::Hover { cursor, link: None })).unwrap();
            assert!(matches!(back, FromContent::Hover { cursor: c, .. } if c == cursor));
        }
        for label in MEM_LABELS {
            let back: ToContent = from_bytes(&to_bytes(&ToContent::MemReport(label))).unwrap();
            assert!(matches!(back, ToContent::MemReport(l) if l == label));
        }
        // Unknown values fall back to a safe default.
        let mut w = Writer::new();
        w.tag(9);
        "crosshair".encode(&mut w);
        None::<Url>.encode(&mut w);
        assert!(matches!(from_bytes::<FromContent>(&w.buf), Ok(FromContent::Hover { cursor: "default", link: None })));
        let mut w = Writer::new();
        w.tag(3);
        Some("???").map(String::from).encode(&mut w);
        assert!(matches!(from_bytes::<FromContent>(&w.buf), Ok(FromContent::Loading(Some("Loading")))));
        let mut w = Writer::new();
        w.tag(8);
        "???".encode(&mut w);
        assert!(matches!(from_bytes::<ToContent>(&w.buf), Ok(ToContent::MemReport("ipc"))));
        let ctx: NavigationRedirectContext = from_bytes(&{ let mut w = Writer::new(); "weird".encode(&mut w); true.encode(&mut w); w.buf }).unwrap();
        assert_eq!(ctx.site(), "cross-site");
    }

    #[test]
    fn favicon_edge_cases() {
        // No raster: none. Inconsistent buffer: none. Animated: the current frame.
        let broken = Arc::new(Image { broken: true, ..(*icon()).clone() });
        let short = Arc::new(Image { rgba: vec![0; 3], ..(*icon()).clone() });
        for none in [None, Some(broken), Some(short)] {
            let back: FromContent = from_bytes(&to_bytes(&FromContent::Favicon(none))).unwrap();
            assert!(matches!(back, FromContent::Favicon(None)));
        }
        let FromContent::Favicon(Some(back)) = from_bytes::<FromContent>(&to_bytes(&FromContent::Favicon(Some(icon())))).unwrap() else { panic!() };
        assert_eq!((back.width, back.height, back.natural_width, back.natural_height), (2, 1, 16, 8));
        assert_eq!(back.rgba, icon().rgba);
        // Wrong pixel count and huge sizes are rejected.
        let mut w = Writer::new();
        w.tag(8);
        w.u8(1);
        for v in [2u32, 2, 2, 2] { w.u32(v); }
        w.byte_vec(&[0; 8]);
        assert!(from_bytes::<FromContent>(&w.buf).is_err());
        let mut w = Writer::new();
        w.tag(8);
        w.u8(1);
        for v in [u32::MAX, u32::MAX, 1, 1] { w.u32(v); }
        w.byte_vec(&[]);
        assert!(from_bytes::<FromContent>(&w.buf).is_err());
    }

    #[test]
    fn frame_without_pixels_uses_the_given_canvas() {
        let f = frame();
        let mut w = Writer::new();
        encode_frame(&f, &mut w, false);
        let full = {
            let mut w = Writer::new();
            encode_frame(&f, &mut w, true);
            w.buf.len()
        };
        assert_eq!(full - w.buf.len(), 8 + f.canvas.data.len() * 4);
        assert!(decode_frame(&mut Reader::new(&w.buf), None).is_err());
        let wrong = Arc::new(Pixels { width: 3, height: 3, data: vec![0; 9].into() });
        assert!(decode_frame(&mut Reader::new(&w.buf), Some(wrong)).is_err());
        let mut r = Reader::new(&w.buf);
        let back = decode_frame(&mut r, Some(f.canvas.clone())).unwrap();
        assert!(r.is_empty());
        frames_equal(&f, &back);
        // With pixels in the stream, the canvas argument is not needed.
        let mut w = Writer::new();
        encode_frame(&f, &mut w, true);
        frames_equal(&f, &decode_frame(&mut Reader::new(&w.buf), None).unwrap());
    }

    #[test]
    fn sticky_math_insets_keep_their_viewport_positions_across_ipc() {
        use rabbithole_engine::style::{intern_math, MathNode};
        // clamp(0px, 5%, 50px) resolves to 35px vertically and 50px horizontally.
        let inset = Length::Math(intern_math(MathNode::Clamp(Box::new([
            MathNode::Leaf(0.0, 0.0), MathNode::Leaf(0.0, 5.0), MathNode::Leaf(50.0, 0.0),
        ]))));
        let rect = Rect::new(0.0, 0.0, 100.0, 50.0);
        let patch = StickyPatch {
            item: 0, scope: 0, margin_rect: rect, border_rect: rect, bounds: rect,
            cb: Rect::new(0.0, 0.0, 4000.0, 4000.0), port: None,
            inset: Edges { top: inset, right: inset, bottom: inset, left: inset },
        };
        let source = layer(LayerMotion::Sticky { patch, viewport: (1200.0, 700.0), at: (0.0, 0.0) });
        let received = from_bytes::<PageLayer>(&to_bytes(&source)).unwrap();
        let LayerMotion::Sticky { patch, .. } = received.motion else { panic!("missing sticky layer") };
        assert_eq!((patch.inset.top, patch.inset.bottom), (Length::Px(35.0), Length::Px(35.0)));
        assert_eq!((patch.inset.left, patch.inset.right), (Length::Px(50.0), Length::Px(50.0)));
        let area = Rect::new(0.0, 78.0, 1200.0, 700.0);
        for scroll in [(0.0f32, 0.0f32), (12.0, 240.0), (0.0, 192.0)] {
            let at = |layer: &PageLayer| layer.position(area, (-scroll.0, area.y - scroll.1), (0.0, area.y), scroll, 1.0);
            assert_eq!(at(&received), at(&source));
            assert_eq!(at(&received), (0.0, 78.0));
        }
    }

    #[test]
    fn frame_size_is_checked() {
        let mut f = frame();
        f.canvas = Arc::new(Pixels { width: 3, height: 2, data: vec![0; 6].into() });
        let mut w = Writer::new();
        encode_frame(&f, &mut w, true);
        let mut bytes = w.buf;
        // The canvas width follows the layers; find it by re-encoding with a lie.
        let pos = bytes.len() - (6 * 4 + 8 + 1 + 8);
        bytes[pos..pos + 4].copy_from_slice(&4u32.to_le_bytes());
        assert!(decode_frame(&mut Reader::new(&bytes), None).is_err());
        bytes[pos..pos + 4].copy_from_slice(&(MAX_DIMENSION + 1).to_le_bytes());
        assert!(decode_frame(&mut Reader::new(&bytes), None).is_err());
    }

    #[test]
    fn every_strict_prefix_fails() {
        let mut samples: Vec<(Vec<u8>, bool)> = to_samples().iter().map(|m| (to_bytes(m), true)).collect();
        samples.extend(from_samples().iter().filter(|m| crosses_process(m)).map(|m| (to_bytes(m), false)));
        for (bytes, to) in samples {
            for n in 0..bytes.len() {
                let res = if to { from_bytes::<ToContent>(&bytes[..n]).map(|_| ()) } else { from_bytes::<FromContent>(&bytes[..n]).map(|_| ()) };
                assert!(res.is_err(), "prefix {n} of {} bytes decoded", bytes.len());
            }
        }
    }

    struct Xorshift(u64);
    impl Xorshift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize { (self.next() % n as u64) as usize }
    }

    #[test]
    fn random_mutations_never_panic() {
        let mut samples: Vec<Vec<u8>> = to_samples().iter().map(to_bytes).collect();
        samples.extend(from_samples().iter().filter(|m| crosses_process(m)).map(to_bytes));
        let mut rng = Xorshift(0x9e37_79b9_7f4a_7c15);
        let (mut ok, mut err) = (0, 0);
        for _ in 0..20_000 {
            let mut bytes = samples[rng.below(samples.len())].clone();
            for _ in 0..1 + rng.below(4) {
                match rng.below(3) {
                    0 if !bytes.is_empty() => { let i = rng.below(bytes.len()); bytes[i] ^= 1 << rng.below(8); }
                    1 => { let i = rng.below(bytes.len() + 1); bytes.insert(i, rng.next() as u8); }
                    _ if !bytes.is_empty() => { let i = rng.below(bytes.len()); bytes.remove(i); }
                    _ => {}
                }
            }
            for res in [from_bytes::<ToContent>(&bytes).map(|_| ()), from_bytes::<FromContent>(&bytes).map(|_| ())] {
                if res.is_ok() { ok += 1 } else { err += 1 }
            }
        }
        assert!(err > 0);
        eprintln!("mutations: {ok} decoded, {err} rejected");
    }

    #[test]
    fn hostile_lengths_are_rejected() {
        let hostile = |tag: u32, prefix: &[u8], len: u64, trailing: usize| {
            let mut w = Writer::new();
            w.tag(tag);
            w.bytes(prefix);
            w.u64(len);
            w.bytes(&vec![0; trailing]);
            w.buf
        };
        for len in [u64::MAX, u64::MAX / 4, 1 << 40, 1 << 27, 1000] {
            // ToContent::Text, Eval, LoadHtml (html), Settings are strings/sets deep inside.
            assert!(matches!(from_bytes::<ToContent>(&hostile(19, &[], len, 10)), Err(WireError::Length(_))));
            assert!(from_bytes::<ToContent>(&hostile(25, &[], len, 10)).is_err());
            assert!(from_bytes::<FromContent>(&hostile(11, &[], len, 10)).is_err());
            assert!(from_bytes::<FromContent>(&hostile(29, &[], len, 10)).is_err());
            assert!(from_bytes::<FromContent>(&hostile(23, &0u64.to_le_bytes(), len, 10)).is_err());
            // Favicon pixel vector.
            let mut icon = vec![1u8];
            for v in [1u32, 1, 1, 1] { icon.extend_from_slice(&v.to_le_bytes()); }
            assert!(from_bytes::<FromContent>(&hostile(8, &icon, len, 10)).is_err());
        }
        // A frame whose pixel vector claims more than is there.
        let f = frame();
        let mut w = Writer::new();
        encode_frame(&f, &mut w, true);
        let n = w.buf.len();
        let at = n - 6 * 4 - 8;
        w.buf[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(matches!(decode_frame(&mut Reader::new(&w.buf), None), Err(WireError::Length(_))));
        // A frame claiming a huge layer count.
        let mut w = Writer::new();
        w.tag(0);
        w.u64(1);
        (0.0f32, 0.0f32).encode(&mut w);
        1f32.encode(&mut w);
        (0.0f32, 0.0f32).encode(&mut w);
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        w.u64(0);
        (2.0f32, 2.0f32).encode(&mut w);
        Color::WHITE.encode(&mut w);
        w.u64(0);
        w.u64(u64::MAX);
        assert!(matches!(from_bytes::<FromContent>(&w.buf), Err(WireError::Length(_))));
    }

    #[test]
    fn unknown_tags_are_rejected() {
        for tag in [TO_COUNT as u32, 1000, u32::MAX] {
            assert!(matches!(from_bytes::<ToContent>(&tag.to_le_bytes()), Err(WireError::Tag("ToContent", _))));
        }
        for tag in [FROM_COUNT as u32, 1000, u32::MAX] {
            assert!(matches!(from_bytes::<FromContent>(&tag.to_le_bytes()), Err(WireError::Tag("FromContent", _))));
        }
    }

    fn sample_video() -> VideoInfo {
        let foreground = RasterForeground::from_parts(2, vec![0xff00_0001, 2, 3, 0x8000_0006]).unwrap();
        VideoInfo {
            stream: 3,
            size: (64, 48),
            plane: VideoPlane::from_parts(
                Rect::new(8.0, 16.0, 128.0, 96.0), Rect::new(0.0, 0.0, 64.0, 48.0), Rect::new(8.0, 16.0, 128.0, 96.0), false,
                Some(Arc::new(foreground)), vec![(0, 0, 0x00ff_ffff), (5, 1, 0x0000_ff00)], vec![(1, 2, 0x0012_3456, 100), (3, 0, 0x00ab_cdef, 0)],
                Rect::new(8.0, 16.0, 128.0, 96.0), 12.5,
                vec![VideoBackdrop { rect: Rect::new(0.0, 60.0, 128.0, 36.0), radii: [(4.0, 4.0), (0.0, 0.0), (0.0, 0.0), (4.0, 4.0)], filters: vec![FilterOp::Blur(8.0), FilterOp::Saturate(1.5)] }],
                Some(VideoGroupFilter { filters: vec![FilterOp::Brightness(0.5), FilterOp::Grayscale(1.0)],
                    inner: Some(Arc::new(RasterForeground::from_parts(2, vec![0xff00_0001, 2]).unwrap())) }),
            ),
        }
    }

    #[test]
    fn video_info_round_trips_and_rejects_hostile_values() {
        let info = sample_video();
        let bytes = to_bytes(&info);
        let back: VideoInfo = from_bytes(&bytes).unwrap();
        assert_eq!((back.stream, back.size), (3, (64, 48)));
        assert_eq!((back.plane.dest, back.plane.src, back.plane.clip, back.plane.pixelated), (info.plane.dest, info.plane.src, info.plane.clip, false));
        assert_eq!(back.plane.edges(), info.plane.edges());
        assert_eq!(back.plane.clipped(), info.plane.clipped());
        assert_eq!(back.plane.backdrops(), info.plane.backdrops());
        let (a, b) = (back.plane.group_filter().expect("group"), info.plane.group_filter().unwrap());
        assert_eq!(a.filters, b.filters);
        assert_eq!(a.inner.as_ref().map(|f| f.parts().1.to_vec()), b.inner.as_ref().map(|f| f.parts().1.to_vec()));
        assert_eq!(back.plane.backdrops().len(), 1);
        assert_eq!((back.plane.device_clip(), back.plane.raster_offset_y()), (info.plane.device_clip(), 12.5));
        assert_eq!(back.plane.foreground.as_ref().unwrap().parts(), info.plane.foreground.as_ref().unwrap().parts());
        for n in 0..bytes.len() {
            assert!(from_bytes::<VideoInfo>(&bytes[..n]).is_err(), "truncated at {n}");
        }
        // Sizes: zero, above the dimension cap, above the byte cap.
        for size in [(0u32, 48u32), (64, 0), (8193, 8), (8192, 8192)] {
            let mut bad = bytes.clone();
            bad[4..8].copy_from_slice(&size.0.to_le_bytes());
            bad[8..12].copy_from_slice(&size.1.to_le_bytes());
            assert!(from_bytes::<VideoInfo>(&bad).is_err(), "{size:?}");
        }
        // A NaN or huge rectangle.
        for value in [f32::NAN, f32::INFINITY, 1e12] {
            let mut bad = bytes.clone();
            bad[12..16].copy_from_slice(&value.to_le_bytes());
            assert!(from_bytes::<VideoInfo>(&bad).is_err(), "{value}");
        }
        // An edge count far beyond the message.
        let mut w = Writer::new();
        w.u32(1);
        w.u32(8);
        w.u32(8);
        for r in [Rect::new(0.0, 0.0, 8.0, 8.0); 3] { r.encode(&mut w); }
        w.u8(0);
        w.u8(0);
        w.u64(u64::MAX);
        assert!(from_bytes::<VideoInfo>(&w.buf).is_err());
    }

    #[test]
    fn a_hostile_foreground_cannot_make_the_compositor_read_outside_it() {
        use rabbithole_engine::gfx::Canvas;
        // A 2x2 foreground over a plane whose device clip is much larger, and
        // clipped pixels outside the canvas.
        let mut info = sample_video();
        info.plane = VideoPlane::from_parts(
            Rect::new(0.0, 0.0, 64.0, 48.0), Rect::new(0.0, 0.0, 64.0, 48.0), Rect::new(0.0, 0.0, 64.0, 48.0), false,
            info.plane.foreground.clone(), Vec::new(), vec![(u32::MAX, u32::MAX, 0, 1), (63, 47, 0, 254), (1 << 30, 0, 0, 0)],
            Rect::new(0.0, 0.0, 64.0, 48.0), 0.0,
            vec![VideoBackdrop { rect: Rect::new(-1e6, -1e6, 2e6, 2e6), radii: [(1e6, 1e6); 4], filters: vec![FilterOp::Blur(1e4)] }],
            Some(VideoGroupFilter { filters: vec![FilterOp::Brightness(1e4), FilterOp::HueRotate(1e4)], inner: None }),
        );
        let mut dst = Canvas::new(64, 48);
        let rgba = vec![200u8; 64 * 48 * 4];
        assert!(info.plane.composite(&mut dst, &rgba, (64, 48), Rect::new(0.0, 0.0, 64.0, 48.0), (0.0, 0.0), 1.0));
    }
}
