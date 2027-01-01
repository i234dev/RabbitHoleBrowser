//! The browser owns cross-site frame routing. Renderer-local frame ids are
//! meaningful only together with the sending tab, epoch and navigation.
//! Nothing in a renderer snapshot names a process, tab or storage partition.

use rabbithole_engine::net::Initiator;
use super::{policy, sites, wire::{Decode, Encode, Reader, WireError, Writer}};
use rabbithole_engine::{FeatureSet, FrameContainer, FrameMargins, MAX_ALLOW, MAX_PAGE_MARGIN, MAX_PERMISSIONS_HEADER, RemoteAnchor, RemoteFrame, RemoteMessage, RemoteSibling, gfx::Rect, layout::display_list::StickyAnchor};
use rabbithole_engine::net::{Body, Destination, ReferrerPolicy, Request, Url};
use std::collections::HashSet;
use std::sync::Arc;

pub(crate) const MAX_DEPTH: usize = 4;
pub(crate) const MAX_FRAMES: usize = 48;
const MAX_MESSAGE: usize = rabbithole_engine::MAX_REMOTE_MESSAGE;
const MAX_NAME: usize = rabbithole_engine::MAX_REMOTE_NAME;
/// What the frames of a page may keep in the browser in names, all together.
pub(crate) const MAX_PAGE_NAMES: usize = 8 * 1024 * 1024;
/// The same for the source lists their navigations are checked against.
pub(crate) const MAX_PAGE_POLICIES: usize = 4 * 1024 * 1024;
/// A longer name is not repeated to the other frames of the page: it is data
/// for the frame, not something to find it by.
pub(crate) const MAX_SIBLING_NAME: usize = 4096;
const MAX_FORM: usize = 512 * 1024;
/// Everything in a snapshot but the names, which have their own limit.
const MAX_SNAPSHOT: usize = 2 * 1024 * 1024;

/// Browser-issued start parameters. All embedded sites of a top document
/// have a distinct, transient storage namespace separate from normal tabs.
#[derive(Clone, Debug)]
pub struct Embedding {
    pub name: String,
    /// What the frame element sets for the body of the document.
    pub margins: FrameMargins,
    pub partition: u64,
    pub ancestors: Vec<String>,
    /// A unique document origin and a renderer with no site storage grant.
    pub origin_sandboxed: bool,
    pub sandbox_flags: u32,
    pub scripts_disabled: bool,
    pub forms_disabled: bool,
    /// The child must know, so that its `window.open` answers null.
    pub popups_disabled: bool,
    /// Parent policy stays in the browser, never in the child StartTab.
    pub frame_policy: Vec<String>,
    /// Inputs of the permissions policy. Browser only, like `frame_policy`.
    pub delegation: Delegation,
}

/// What the browser itself holds about the document that sent a snapshot:
/// the features its containers gave it (not its own header applied) and the
/// `Permissions-Policy` of its response, if the browser delivered it. The
/// default has nothing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sender {
    pub granted: FeatureSet,
    pub header: Option<String>,
}

/// The owner as the browser knows it, and the frame elements as the owner
/// reports them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Delegation {
    pub owner: Sender,
    pub containers: Vec<FrameContainer>,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub revision: u64,
    /// Filled in by the browser on receipt; never on the wire.
    pub sender: Sender,
    pub frames: Vec<RemoteFrame>,
}

fn read_text(r: &mut Reader, max: usize) -> Result<String, WireError> {
    let n = r.len(1)?;
    if n > max { return Err(WireError::Length(n as u64)); }
    std::str::from_utf8(r.take(n)?)
        .map(str::to_owned)
        .map_err(|_| WireError::Invalid("remote frame utf-8"))
}

/// Only the browser's MessageEvent sender may be serialized as "null".
/// Ancestor identities and same-origin sibling lists still need a tuple.
pub(crate) fn read_message_origin(r: &mut Reader) -> Result<String, WireError> {
    let origin = read_text(r, policy::MAX_ORIGIN)?;
    if origin != "null" && origin_url(&origin).is_none() {
        return Err(WireError::Invalid("remote frame origin"));
    }
    Ok(origin)
}

pub(crate) fn read_origin(r: &mut Reader) -> Result<String, WireError> {
    let origin = read_message_origin(r)?;
    if origin == "null" { return Err(WireError::Invalid("remote frame origin")); }
    Ok(origin)
}

pub(crate) fn origin_url(origin: &str) -> Option<Url> {
    if origin.len() > policy::MAX_ORIGIN { return None; }
    let url = Url::parse_absolute(origin)?;
    (url.is_http() && !url.host.is_empty() && url.origin() == origin).then_some(url)
}

fn write_margins(margins: FrameMargins, w: &mut Writer) {
    margins.width.encode(w);
    margins.height.encode(w);
}

fn read_margins(r: &mut Reader) -> Result<FrameMargins, WireError> {
    let margins = FrameMargins { width: Option::<u32>::decode(r)?, height: Option::<u32>::decode(r)? };
    if margins.width.max(margins.height).is_some_and(|px| px > MAX_PAGE_MARGIN) { return Err(WireError::Invalid("remote frame margins")); }
    Ok(margins)
}

pub(super) fn read_name(r: &mut Reader) -> Result<String, WireError> { read_text(r, MAX_NAME) }

fn read_ancestors(r: &mut Reader) -> Result<Vec<String>, WireError> {
    let n = r.len(8)?;
    if !(1..=MAX_DEPTH).contains(&n) { return Err(WireError::Invalid("remote frame depth")); }
    (0..n).map(|_| read_origin(r)).collect()
}

impl Encode for Embedding {
    fn encode(&self, w: &mut Writer) {
        self.partition.encode(w);
        self.ancestors.encode(w);
        self.name.encode(w);
        write_margins(self.margins, w);
        self.origin_sandboxed.encode(w);
        self.sandbox_flags.encode(w);
        self.scripts_disabled.encode(w);
        self.forms_disabled.encode(w);
        self.popups_disabled.encode(w);
    }
}

impl Decode for Embedding {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let partition = r.u64()?;
        if partition == 0 { return Err(WireError::Invalid("remote partition")); }
        Ok(Self {
            partition, ancestors: read_ancestors(r)?, name: read_text(r, MAX_NAME)?, margins: read_margins(r)?,
            origin_sandboxed: bool::decode(r)?, sandbox_flags: r.u32()?,
            scripts_disabled: bool::decode(r)?, forms_disabled: bool::decode(r)?,
            popups_disabled: bool::decode(r)?, frame_policy: Vec::new(), delegation: Delegation::default(),
        })
    }
}

/// A local descendant may add same-site ancestors but cannot change the
/// authenticated parent origin used for form submission and postMessage.
/// A local owner with a different origin needs its own browser record.
pub(crate) fn valid_chain(ancestors: &[String], owner: &Url, inherited: &[String]) -> bool {
    if ancestors.len() > MAX_DEPTH || ancestors.len() <= inherited.len() || !ancestors.ends_with(inherited) {
        return false;
    }
    let prefix = &ancestors[..ancestors.len() - inherited.len()];
    let site = sites::key_for_url(owner);
    let known = owner.origin();
    prefix.first() == Some(&known) && prefix.last() == Some(&known) && prefix.iter().all(|origin| {
        origin_url(origin).is_some_and(|url| sites::key_for_url(&url) == site)
    })
}

/// Authenticate targetOrigin *before* sending any bytes to another process.
/// Each renderer checks it again against its live document before dispatch.
pub(crate) fn message_allowed(target: &str, from: &str, to: &str) -> bool {
    if (from != "null" && origin_url(from).is_none()) || (to != "null" && origin_url(to).is_none()) {
        return false;
    }
    // "null" describes an opaque sender to the recipient. It never names
    // a recipient or establishes same-origin access, even to another "null".
    if to == "null" { return target == "*"; }
    if target.trim() != target { return false; }
    match target {
        "*" => true,
        "/" => from == to,
        other => Url::parse_absolute(other).is_some_and(|u| u.is_http() && u.origin() == to),
    }
}

impl Encode for RemoteSibling {
    fn encode(&self, w: &mut Writer) {
        self.token.encode(w);
        self.name.encode(w);
    }
}

pub(super) fn read_siblings(r: &mut Reader) -> Result<Vec<RemoteSibling>, WireError> {
    let count = r.len(16)?;
    if count > MAX_FRAMES { return Err(WireError::Invalid("remote sibling count")); }
    let mut peers = Vec::with_capacity(count);
    let mut seen = HashSet::new();
    for _ in 0..count {
        let token = r.u64()?;
        if !seen.insert(token) { return Err(WireError::Invalid("duplicate remote sibling")); }
        peers.push(RemoteSibling { token, name: read_text(r, MAX_SIBLING_NAME)? });
    }
    if count != 0 && !seen.contains(&0) { return Err(WireError::Invalid("missing remote receiver")); }
    Ok(peers)
}

impl Encode for RemoteMessage {
    fn encode(&self, w: &mut Writer) {
        self.id.encode(w);
        self.navigation.encode(w);
        self.hop.encode(w);
        self.desc.encode(w);
        self.proof.encode(w);
        self.frame.encode(w);
        self.sibling.encode(w);
        self.data.encode(w);
        self.target_origin.encode(w);
    }
}

impl Decode for RemoteMessage {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let (id, navigation) = (r.u64()?, r.u64()?);
        if (id == 0) != (navigation == 0) {
            return Err(WireError::Invalid("remote message route"));
        }
        let (hop, desc, proof, frame) = (r.u32()?, r.u64()?, r.u64()?, r.u64()?);
        // An ancestor index, or the sender's level above a frame's owner.
        if hop as usize >= MAX_DEPTH || (id == 0 && (desc != 0 || proof != 0)) {
            return Err(WireError::Invalid("remote message route"));
        }
        let sibling = r.u64()?;
        if sibling != 0 && (id != 0 || hop != 0 || frame != 0) {
            return Err(WireError::Invalid("remote sibling route"));
        }
        let data = read_text(r, MAX_MESSAGE)?;
        let target_origin = read_text(r, policy::MAX_ORIGIN)?;
        Ok(Self { id, navigation, data, target_origin, hop, desc, proof, frame, sibling })
    }
}

pub(crate) fn clean_url(url: &Url) -> bool {
    if !url.is_http() || url.host.is_empty() || !url.has_host || url.opaque_path
        || !url.username.is_empty() || !url.password.is_empty() {
        return false;
    }
    let text = url.to_string();
    text.len() <= policy::MAX_URL && Url::parse_absolute(&text).as_ref() == Some(url)
}

fn form_type(t: &str) -> bool {
    t.len() <= 256 && t.bytes().all(|b| (0x20..=0x7e).contains(&b)) &&
        matches!(t.split(';').next().unwrap_or("").trim().to_ascii_lowercase().as_str(),
                 "text/plain" | "application/x-www-form-urlencoded" | "multipart/form-data")
}

pub(crate) fn valid_request(request: &Request) -> bool {
    if !clean_url(&request.url) { return false; }
    match (&*request.method, &request.body) {
        ("GET", None) => true,
        ("POST", Some(body)) => body.data.len() <= MAX_FORM && form_type(&body.content_type),
        _ => false,
    }
}

/// Carry only frame navigation data. Never forward a renderer-supplied
/// cookie, authorization header, path in the referrer, or fetch override.
pub(crate) fn navigation(source: &Request, initiator: &str, origin_sandboxed: bool) -> Option<Request> {
    if !valid_request(source) { return None; }
    let origin = origin_url(initiator)?;
    let mut request = Request::new(&source.method, source.url.clone());
    request.body = source.body.clone();
    request.dest = Destination::IFrame;
    request.referrer_policy = source.referrer_policy;
    request.set_client(Initiator::of(&origin));
    if origin_sandboxed { policy::opaque_frame_request(&mut request); }
    if source.referer.is_some() {
        request.referer = Some(origin);
    }
    Some(request)
}

fn coordinate_ok(value: f32) -> bool {
    value.is_finite() && value.abs() <= 16_777_216.0
}

fn rect_ok(rect: Rect) -> bool {
    [rect.x, rect.y, rect.w, rect.h].into_iter().all(coordinate_ok)
        && rect.w >= 0.0 && rect.h >= 0.0
}

// The mode shares the existing interactivity byte. Reserve the maximum
// sticky payload even when some of the four insets are automatic.
const STICKY_BYTES: usize = 3 * 16 + 2 * 4 + 4 * (1 + 4);

fn anchor_bytes(anchor: RemoteAnchor) -> Option<usize> {
    let RemoteAnchor::Sticky(a) = anchor else { return Some(0) };
    let valid = [a.border, a.margin, a.container].into_iter().all(rect_ok)
        && [a.viewport.0, a.viewport.1].into_iter().all(|n| coordinate_ok(n) && n > 0.0)
        && a.inset.into_iter().flatten().all(coordinate_ok);
    valid.then_some(STICKY_BYTES)
}

/// Used by the worker to fail individual invalid/unsupported frames closed
/// and finish their load events, without aborting the owning document.
fn valid_descriptor_request(frame: &RemoteFrame) -> bool {
    if frame.placement_only {
        return frame.name.is_empty() && frame.frame_policy.is_empty() && frame.request.body.is_none() && matches!(frame.request.method.as_str(), "GET" | "POST")
            && clean_url(&frame.request.url);
    }
    valid_request(&frame.request)
}

/// Why the browser does not take this frame, for the page's console.
pub(crate) fn refusal(frame: &RemoteFrame) -> String {
    let url = frame.request.url.to_string().len();
    let form = frame.request.body.as_ref().map_or(0, |b| b.data.len());
    if url > policy::MAX_URL { return format!("not loaded: its address has {url} bytes, the limit is {}", policy::MAX_URL); }
    if form > MAX_FORM { return format!("not loaded: its form has {form} bytes, the limit is {MAX_FORM}"); }
    if frame.ancestors.len() > MAX_DEPTH { return format!("not loaded: more than {MAX_DEPTH} frames deep"); }
    if descriptor_size(frame).is_none() { return "not loaded: its address, policy or position is not valid".into(); }
    format!("not loaded: the page has more than {MAX_FRAMES} frames of other sites, or too much data in them")
}

pub(crate) fn descriptor_size(frame: &RemoteFrame) -> Option<usize> {
    if frame.id == 0 || frame.navigation == 0 || !rect_ok(frame.rect) || !rect_ok(frame.clip)
        || frame.name.len() > MAX_NAME || !(1..=MAX_DEPTH).contains(&frame.ancestors.len())
        || !frame.ancestors.iter().all(|s| origin_url(s).is_some())
        || !rabbithole_engine::frame_policy_fits(&frame.frame_policy)
        || frame.margins.width.max(frame.margins.height).is_some_and(|px| px > MAX_PAGE_MARGIN)
        || frame.containers.len() > frame.ancestors.len() || !frame.containers.iter().all(valid_container)
        || !valid_descriptor_request(frame) {
        return None;
    }
    // Upper bound includes all vector lengths, scalars and optional fields,
    // not the name: see MAX_PAGE_NAMES.
    Some(256 + 18 + anchor_bytes(frame.anchor)? + frame.request.url.to_string().len()
        + frame.frame_policy.iter().map(|p| p.len() + 8).sum::<usize>()
        + frame.ancestors.iter().map(|o| o.len() + 8).sum::<usize>()
        + frame.request.body.as_ref().map_or(0, |b| b.data.len() + b.content_type.len())
        + frame.containers.iter().map(|c| 32 + c.declared_origin.len() + c.allow.as_ref().map_or(0, String::len)
            + c.header.as_ref().map_or(0, String::len)).sum::<usize>())
}

fn valid_container(container: &FrameContainer) -> bool {
    container.allow.as_ref().is_none_or(|a| a.len() <= MAX_ALLOW)
        && container.header.as_ref().is_none_or(|h| h.len() <= MAX_PERMISSIONS_HEADER)
        && (container.declared_origin == "null" || origin_url(&container.declared_origin).is_some())
}

fn read_container(r: &mut Reader) -> Result<FrameContainer, WireError> {
    let allow = bool::decode(r)?.then(|| read_text(r, MAX_ALLOW)).transpose()?;
    let allowfullscreen = bool::decode(r)?;
    let declared_origin = read_text(r, policy::MAX_ORIGIN)?;
    let header = bool::decode(r)?.then(|| read_text(r, MAX_PERMISSIONS_HEADER)).transpose()?;
    Ok(FrameContainer { allow, allowfullscreen, declared_origin, header })
}

impl Snapshot {
    pub(crate) fn select(frames: Vec<RemoteFrame>, prior: &HashSet<(u64, u64)>) -> (Vec<RemoteFrame>, HashSet<(u64, u64)>) {
        let mut selected = Vec::new();
        let mut denied = HashSet::new();
        let mut budget = MAX_SNAPSHOT - 64;
        let mut names = MAX_PAGE_NAMES;
        for mut frame in frames {
            // Better a frame without its name than no frame.
            if frame.name.len() > names { frame.name = String::new(); }
            // A denial completes this navigation. Reordering frames or freeing
            // capacity must not retry a completed form or evict another frame.
            let key = (frame.id, frame.navigation);
            if prior.contains(&key) || selected.len() >= MAX_FRAMES {
                denied.insert(key);
            } else if let Some(size) = descriptor_size(&frame).filter(|n| *n <= budget) {
                budget -= size;
                names -= frame.name.len();
                selected.push(frame);
            } else {
                denied.insert(key);
            }
        }
        (selected, denied)
    }
}

impl Encode for Snapshot {
    fn encode(&self, w: &mut Writer) {
        self.revision.encode(w);
        w.len(self.frames.len());
        for frame in &self.frames {
            frame.id.encode(w);
            frame.navigation.encode(w);
            frame.request.url.to_string().encode(w);
            frame.placement_only.encode(w);
            (frame.request.method == "POST").encode(w);
            frame.request.body.encode(w);
            frame.request.referer.is_some().encode(w);
            frame.request.referrer_policy.encode(w);
            frame.rect.encode(w);
            frame.clip.encode(w);
            let input = u8::from(frame.interactive) | if frame.warped { 0x80 } else { 0 };
            match frame.anchor {
                RemoteAnchor::Document => w.u8(input),
                RemoteAnchor::Viewport => w.u8(2 | input),
                RemoteAnchor::Sticky(a) => {
                    w.u8(4 | input);
                    a.border.encode(w);
                    a.margin.encode(w);
                    a.container.encode(w);
                    a.viewport.encode(w);
                    for inset in a.inset { inset.encode(w); }
                }
            }
            frame.ancestors.encode(w);
            frame.name.encode(w);
            write_margins(frame.margins, w);
            frame.scripts_disabled.encode(w);
            frame.forms_disabled.encode(w);
            frame.popups_disabled.encode(w);
            frame.apps_disabled.encode(w);
            frame.top_disabled.encode(w);
            frame.top_unasked.encode(w);
            frame.origin_sandboxed.encode(w);
            frame.sandbox_flags.encode(w);
            frame.frame_policy.encode(w);
            frame.fullscreen.encode(w);
            frame.dark.encode(w);
            w.len(frame.containers.len());
            for container in &frame.containers {
                container.allow.encode(w);
                container.allowfullscreen.encode(w);
                container.declared_origin.encode(w);
                container.header.encode(w);
            }
        }
    }
}

impl Decode for Snapshot {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        // This is the last field of FromContent::RemoteFrames.
        let total = r.remaining();
        if total > MAX_SNAPSHOT + MAX_PAGE_NAMES { return Err(WireError::Length(total as u64)); }
        let mut names = 0;
        let revision = r.u64()?;
        if revision == 0 { return Err(WireError::Invalid("remote snapshot revision")); }
        let n = r.len(16)?;
        if n > MAX_FRAMES { return Err(WireError::Length(n as u64)); }
        let mut frames = Vec::with_capacity(n);
        let mut seen = HashSet::with_capacity(n);
        for _ in 0..n {
            let (id, navigation) = (r.u64()?, r.u64()?);
            if !seen.insert(id) { return Err(WireError::Invalid("duplicate remote frame")); }
            let raw = read_text(r, policy::MAX_URL)?;
            let url = Url::parse_absolute(&raw).ok_or(WireError::Invalid("remote URL"))?;
            if url.to_string() != raw { return Err(WireError::Invalid("remote URL")); }
            let placement_only = bool::decode(r)?;
            let post = bool::decode(r)?;
            let has_body = bool::decode(r)?;
            if has_body != (post && !placement_only) {
                return Err(WireError::Invalid("remote form payload"));
            }
            let mut request = if has_body {
                let content_type = read_text(r, 256)?;
                let len = r.len(1)?;
                if len > MAX_FORM { return Err(WireError::Length(len as u64)); }
                Request::post(url, Body { content_type, data: r.take(len)?.to_vec() })
            } else {
                Request::new(if post { "POST" } else { "GET" }, url)
            };
            let referrer = bool::decode(r)?;
            request.dest = Destination::IFrame;
            request.referrer_policy = ReferrerPolicy::decode(r)?;
            let rect = Rect::decode(r)?;
            let clip = Rect::decode(r)?;
            let flags = r.u8()?;
            let interactive = flags & 1 != 0;
            let warped = flags & 0x80 != 0;
            let anchor = match (flags & 0x7f) >> 1 {
                0 => RemoteAnchor::Document,
                1 => RemoteAnchor::Viewport,
                2 => {
                    let mut a = StickyAnchor {
                        border: Rect::decode(r)?,
                        margin: Rect::decode(r)?,
                        container: Rect::decode(r)?,
                        viewport: <(f32, f32)>::decode(r)?,
                        inset: [None; 4],
                    };
                    for inset in &mut a.inset { *inset = Option::<f32>::decode(r)?; }
                    RemoteAnchor::Sticky(a)
                }
                _ => return Err(WireError::Invalid("remote frame placement")),
            };
            let ancestors = read_ancestors(r)?;
            let name = read_text(r, MAX_NAME)?;
            names += name.len();
            let margins = read_margins(r)?;
            if referrer { if let Some(origin) = origin_url(&ancestors[0]) { request.set_client(Initiator::of(&origin)); request = request.with_referer(origin); } }
            let scripts_disabled = bool::decode(r)?;
            let forms_disabled = bool::decode(r)?;
            let popups_disabled = bool::decode(r)?;
            let apps_disabled = bool::decode(r)?;
            let top_disabled = bool::decode(r)?;
            let top_unasked = bool::decode(r)?;
            let origin_sandboxed = bool::decode(r)?;
            let sandbox_flags = r.u32()?;
            let count = r.len(8)?;
            if count > rabbithole_engine::MAX_POLICIES { return Err(WireError::Invalid("remote frame policies")); }
            let frame_policy = (0..count).map(|_| read_text(r, rabbithole_engine::MAX_SOURCE_LIST)).collect::<Result<Vec<_>, _>>()?;
            let fullscreen = bool::decode(r)?;
            let dark = bool::decode(r)?;
            let count = r.len(3)?;
            if count > ancestors.len() { return Err(WireError::Invalid("remote frame containers")); }
            let containers = (0..count).map(|_| read_container(r)).collect::<Result<Vec<_>, _>>()?;
            let frame = RemoteFrame { id, name, margins, navigation, request: Arc::new(request), placement_only, rect, clip, anchor, interactive, warped, ancestors, scripts_disabled, forms_disabled, origin_sandboxed, sandbox_flags, popups_disabled, apps_disabled, top_disabled, top_unasked, frame_policy, containers, fullscreen, dark };
            if descriptor_size(&frame).is_none() { return Err(WireError::Invalid("invalid remote frame")); }
            frames.push(frame);
        }
        if names > MAX_PAGE_NAMES || total - names > MAX_SNAPSHOT { return Err(WireError::Length(total as u64)); }
        Ok(Self { revision, sender: Sender::default(), frames })
    }
}

#[cfg(test)]
#[path = "embedding/tests.rs"]
mod tests;
