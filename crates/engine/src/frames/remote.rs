//! A remote frame has a WindowProxy and a layout box here, but no Page,
//! script realm or raster. Only the browser can connect two renderers.
use super::*;
use crate::permissions_policy::{FeatureSet, FrameContainer, MAX_ALLOW, MAX_PERMISSIONS_HEADER};
use std::cell::{Cell, RefCell};

/// Browser stopped a local frame GET before fetching the cross-site hop.
/// Only the absolute URL follows. Never interpret this as a site grant.
pub const REMOTE_FRAME_REDIRECT: &str = "rh-frame-redirect:";

pub(crate) fn embedding_headers(headers: &[(String, String)]) -> (Vec<(String, bool)>, Option<String>) {
    let mut csp = Vec::new();
    let mut xfo = Vec::new();
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("content-security-policy") {
            csp.push((value.clone(), false));
        } else if name.eq_ignore_ascii_case("content-security-policy-report-only") {
            csp.push((value.clone(), true));
        } else if name.eq_ignore_ascii_case("x-frame-options") {
            xfo.push(value.as_str());
        }
    }
    (csp, (!xfo.is_empty()).then(|| xfo.join(", ")))
}

/// Whether a frame's response may not be shown under `ancestors`.
pub(crate) fn refuses_embedding(url: &Url, headers: &[(String, String)], ancestors: &[String]) -> bool {
    let (csp, xfo) = embedding_headers(headers);
    url.is_http() && (!csp.is_empty() || xfo.is_some()) && frame_response_blocked(&csp, xfo.as_deref(), url, ancestors).0
}

/// Broker-side embedding check, before sending a response body or
/// discovering any subresources in a child renderer.
pub fn allows_embedded_headers(url: &Url, headers: &[(String, String)], ancestors: &[String]) -> bool {
    allows_frame_response(url, headers, ancestors, false)
}

/// Only a renderer already isolated before the request can accept an
/// opaque sandbox from the response. Ancestor checks apply in both cases.
pub fn allows_frame_response(url: &Url, headers: &[(String, String)], ancestors: &[String], origin_sandboxed: bool) -> bool {
    if !url.is_http() || ancestors.is_empty() || ancestors.len() > MAX_DEPTH as usize { return false; }
    if !origin_sandboxed && super::response_sandbox(headers, url).opaque_origin { return false; }
    let (csp, xfo) = embedding_headers(headers);
    !frame_response_blocked(&csp, xfo.as_deref(), url, ancestors).0
}

/// The source lists a frame's navigation is checked against. One header line
/// and all of a response's headers have the same limits (`ipc::policy`). A
/// list is carried whole or the frame does not load: part of one allows
/// something else.
pub const MAX_POLICIES: usize = 64;
pub const MAX_SOURCE_LIST: usize = 64 * 1024;
const MAX_FRAME_POLICY: usize = 256 * 1024;

/// Whether these lists can be handed over.
pub fn frame_policy_fits(policy: &[String]) -> bool {
    policy.len() <= MAX_POLICIES && policy.iter().all(|list| list.len() <= MAX_SOURCE_LIST)
        && policy.iter().map(String::len).sum::<usize>() <= MAX_FRAME_POLICY
}

const MAX_FORM_BYTES: usize = 512 * 1024;

/// Longest frame name handed to the process of a cross-site frame. Names carry
/// data (an advertisement can put its whole document there). They have no limit
/// in the specification, but this one reaches the browser process. A frame with
/// a longer name loads with an empty one: half of it would be broken data.
pub const MAX_REMOTE_NAME: usize = 1024 * 1024;

/// Bound the payload before retaining a navigation or scheduling beforeunload.
pub(super) fn allowed_remote_payload(request: &Request) -> bool {
    match (&*request.method, request.body.as_ref()) {
        ("GET", None) => true,
        ("POST", Some(body)) => body.data.len() <= MAX_FORM_BYTES,
        _ => false,
    }
}

/// Check the owner's effective source lists, including every redirect.
/// Each string contains just source expressions, never a full CSP header.
pub fn allows_frame_target(policy: &[String], owner_origin: &str, target: &Url, redirected: bool) -> bool {
    if !frame_policy_fits(policy) || owner_origin.len() > 4096 || !target.is_http() {
        return false;
    }
    let Some(owner) = Url::parse_absolute(owner_origin).filter(|url| url.is_http() && url.origin() == owner_origin) else {
        return false;
    };
    policy.iter().all(|sources| {
        if !sources.bytes().all(|b| (32..=126).contains(&b) && !matches!(b, b';' | b',')) {
            return false;
        }
        let list: Vec<String> = sources.split_ascii_whitespace().map(str::to_string).collect();
        rabbithole_net::csp::matches_source_list(target, &list, &owner, redirected)
    })
}

#[derive(Clone, Debug)]
pub(crate) struct InheritedPolicy {
    frame: Vec<String>,
    object: Vec<String>,
}

impl super::ChildFrame {
    /// Remember the name of the document that is about to go.
    fn keep_name(&mut self) {
        let Some(name) = self.page.as_ref().and_then(|p| p.script.host.as_ref()).and_then(|h| h.window_name()) else { return };
        self.name_kept = (self.name_given.as_ref() != Some(&name)).then_some(name);
    }
}

impl Page {
    /// The page's policy blocks everything when it is over the limits.
    fn source_lists(&self, object: bool) -> Vec<String> {
        self.whole_source_lists(object).unwrap_or_else(|| vec!["'none'".into()])
    }

    /// The console line of a frame that the policy of the page blocked.
    pub(super) fn warn_blocked_frame(&mut self, node: NodeId, url: &Url) {
        let object = self.doc.is_element(node, "object");
        if !url.is_http() { return; }
        if self.whole_source_lists(object).is_none() {
            self.warn_frame(url, &format!("not loaded: the frame sources in the Content Security Policy of the page are over the limit ({MAX_POLICIES} lists, {MAX_SOURCE_LIST} bytes each, {MAX_FRAME_POLICY} in all)"));
        } else if !allows_frame_target(&self.source_lists(object), &origin_of(self), url, false) {
            self.warn_frame(url, "not loaded: the Content Security Policy of the page does not allow it");
        }
    }

    fn whole_source_lists(&self, object: bool) -> Option<Vec<String>> {
        use rabbithole_net::csp::fallback_list;
        let effective = if object { "object-src" } else { "frame-src" };
        let mut lists = self.frames.inherited_policy.as_ref().map(|inherited| {
            if object { inherited.object.clone() } else { inherited.frame.clone() }
        }).unwrap_or_default();
        for policy in crate::page_csp(self).into_iter().filter(|p| !p.report_only) {
            let Some(list) = fallback_list(effective).iter().find_map(|name| policy.directive(name)) else { continue };
            // Quoted nonces, script hashes and keywords other than 'self'
            // and 'none' never participate in a frame URL match.
            let sources = list.iter().filter(|s| !s.starts_with('\'') || s.eq_ignore_ascii_case("'self'") || s.eq_ignore_ascii_case("'none'"))
                .map(String::as_str).collect::<Vec<_>>().join(" ");
            if lists.contains(&sources) { continue; }
            lists.push(sources);
            if !frame_policy_fits(&lists) { return None; }
        }
        Some(lists)
    }
}

/// Opaque marker in Canvas::data format (0x00RRGGBB). A composition hint
/// only. The browser independently confines the layer to its frame box.
pub fn remote_frame_color(id: u64) -> u32 {
    let key = (id as u32).wrapping_mul(4051);
    0x00e0_e0e0 | ((key & 15) << 16) | ((key & 240) << 4) | ((key >> 8) & 15)
}

fn placeholder(id: u64, natural: (f32, f32)) -> Arc<Image> {
    let [_, r, g, b] = remote_frame_color(id).to_be_bytes();
    let mut image = Image::new(2, 2, [r, g, b, 255].repeat(4))
        .with_natural_size(natural.0.round() as u32, natural.1.round() as u32);
    image.frame_raster = true;
    Arc::new(image)
}

/// A remote box moves with its document, its fixed viewport, or a single
/// viewport sticky layer. The same translation always applies to its clip.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum RemoteAnchor {
    #[default]
    Document,
    Viewport,
    Sticky(rabbithole_layout::display_list::StickyAnchor),
}

impl RemoteAnchor {
    pub fn offset(self, scroll: (f32, f32)) -> (f32, f32) {
        match self {
            Self::Document => (0., 0.),
            Self::Viewport => scroll,
            Self::Sticky(anchor) => anchor.offset(scroll),
        }
    }
}

/// How the owner's painting combines with one remote frame, for the raster
/// it was computed with. The owner paints the frame's box with the marker
/// (see [`remote_frame_color`]). Anything the owner paints above the box
/// (translucent masks, gradients, opacity groups, rounded clips) changes
/// those pixels, so the browser cannot find the box by its colour alone.
///
/// For every device pixel of the matte, the owner's painting is linear in
/// the colour `C` of the frame: `pixel = K + T * C` per channel, with `K` the
/// pixel when the frame is painted black and `T` its transmittance (the
/// pixel with the frame painted white, minus `K`). The browser composes the
/// child there as `K + T * child`, after checking that the pixel it got from
/// the owner's frame is `K + T * marker`. Pixels outside the matte (or a
/// frame without one) keep the plain marker rule.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RemoteMatte {
    /// [`RemoteFrame::id`] of the frame.
    pub id: u64,
    /// Device px from the frame's placement origin (where the browser puts
    /// the top-left corner of the frame's content box: the rounded device
    /// position of `RemoteFrame::rect` for the painted scroll, moved by its
    /// [`RemoteAnchor`]) to the matte's top-left pixel. Usually zero or
    /// positive (a clip), possibly negative.
    pub offset: (i32, i32),
    pub width: u32,
    pub height: u32,
    /// `width * height` pixels, row-major, `0xTTRRGGBB`: `RRGGBB` is `K` and
    /// `TT` the transmittance `T` (255: the frame shows unchanged, 0: the
    /// owner covers it completely). Run-length coded: a dimmer is one run.
    pub pixels: MattePixels,
    /// Per-channel transmittance `0x00RRGGBB` when the channels differ
    /// (blend modes, coloured filters); `TT` of `pixels` is then their mean.
    pub tint: Option<MattePixels>,
    /// Rectangles (device px, relative to the matte's top-left pixel:
    /// x, y, width, height) where an owner element that receives pointer
    /// events lies above the frame. Input there goes to the owner.
    pub occluders: Vec<(i32, i32, u32, u32)>,
    /// Set when the frame is drawn under a rotation, scale or skew (its own
    /// or an ancestor's): `[a, b, c, d, e, f]` maps a device pixel of the
    /// owner's raster, relative to the placement origin above, to the pixel of
    /// the child's raster (`x' = a*x + c*y + e`, `y' = b*x + d*y + f`, both
    /// in device px at the frame's box size). The matte then covers the
    /// device bounding box of the frame's transformed clip, and the browser
    /// samples the child through this map instead of copying it by position.
    pub xform: Option<[f32; 6]>,
    /// Where the owner shows nothing of the frame but no owner element takes the pointer, the
    /// frame still gets it (other browsers hit test an invisible frame normally).
    pub through: MatteThrough,
}

/// What the browser does with the pixels of a matte that show nothing (`T = 0`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MatteThrough {
    /// The owner keeps the input there (covered by a clip-path or rounded shape, or not live).
    #[default]
    No,
    /// Pixels with `T = 0` outside the occluders, which the owner painted as `K`, go to the frame.
    /// Nothing is composed: the owner's pixels stay as they are.
    Clear,
    /// The owner never painted the frame's placeholder (opacity 0): every owner pixel of the matte
    /// outside the occluders goes to the frame, whatever `K` is. The matte is one run.
    Blind,
}

/// Words of a matte (or of its tint plane), row-major, run-length coded: most
/// of a matte is one value (a dimmer) and only the pixels along a fractional
/// edge differ. Runs are `(end, word)` with `end` the exclusive, strictly
/// increasing, index of the run's last pixel; equal neighbours are merged by
/// [`MatteBuilder`], so the same pixels have the same runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MattePixels { runs: Arc<[(u32, u32)]> }

impl MattePixels {
    /// `runs` as `(end, word)`; None unless the ends strictly increase from above zero.
    pub fn from_runs(runs: Vec<(u32, u32)>) -> Option<Self> {
        (runs.first().is_none_or(|r| r.0 > 0) && runs.windows(2).all(|w| w[0].0 < w[1].0)).then(|| Self { runs: runs.into() })
    }
    pub fn runs(&self) -> &[(u32, u32)] { &self.runs }
    /// Number of pixels.
    pub fn len(&self) -> usize { self.runs.last().map_or(0, |r| r.0 as usize) }
    pub fn is_empty(&self) -> bool { self.runs.is_empty() }
    /// Bytes of the runs on the wire.
    pub fn wire_bytes(&self) -> usize { self.runs.len() * 8 }
    /// Fill `out` with the pixels from index `from` on (which must exist).
    pub fn copy_to(&self, from: usize, out: &mut [u32]) {
        let mut i = self.runs.partition_point(|r| r.0 as usize <= from);
        let (mut at, end) = (from, from + out.len());
        while at < end {
            let (stop, word) = self.runs[i];
            let to = (stop as usize).min(end);
            out[at - from..to - from].fill(word);
            at = to;
            i += 1;
        }
    }
}

impl std::ops::Index<usize> for MattePixels {
    type Output = u32;
    fn index(&self, i: usize) -> &u32 { &self.runs[self.runs.partition_point(|r| r.0 as usize <= i)].1 }
}

impl From<Vec<u32>> for MattePixels {
    fn from(pixels: Vec<u32>) -> Self {
        let mut b = MatteBuilder::default();
        for p in pixels { b.push(p, 1); }
        b.finish()
    }
}

/// Builds [`MattePixels`] in row-major order.
#[derive(Default)]
pub struct MatteBuilder { runs: Vec<(u32, u32)> }

impl MatteBuilder {
    pub fn push(&mut self, word: u32, count: u32) {
        if count == 0 { return; }
        match self.runs.last_mut() {
            Some(last) if last.1 == word => last.0 += count,
            Some(last) => { let end = last.0 + count; self.runs.push((end, word)); }
            None => self.runs.push((count, word)),
        }
    }
    pub fn finish(self) -> MattePixels { MattePixels { runs: self.runs.into() } }
}

/// One live remote browsing context. Both rectangles use CSS pixels in
/// the same coordinate system as the owner's layer.
#[derive(Clone, Debug)]
pub struct RemoteFrame {
    pub id: u64,
    /// Initial target name from the owner, never a routing address.
    pub name: String,
    /// What the frame element set for the body when the navigation began.
    pub margins: rabbithole_dom::FrameMargins,
    pub navigation: u64,
    /// Snapshots share the initial navigation payload until handoff.
    pub request: Arc<Request>,
    /// Only update an existing browser context with the same id and serial.
    /// Never navigate, including when a renderer has since been torn down.
    pub placement_only: bool,
    pub anchor: RemoteAnchor,
    pub rect: Rect,
    pub clip: Rect,
    pub interactive: bool,
    /// Drawn rotated, scaled or skewed: `rect` is the image of the box corner and
    /// `clip` the bounding box of the transformed clip, which may exceed `rect`.
    /// The frame's matte carries the map (see [`RemoteMatte::xform`]).
    pub warped: bool,
    /// Nearest owner first. The browser validates against its own tree.
    pub ancestors: Vec<String>,
    /// Retained in the browser. Do not send these lists to a child.
    pub frame_policy: Vec<String>,
    pub scripts_disabled: bool,
    pub forms_disabled: bool,
    pub origin_sandboxed: bool,
    /// Restrictions in force when the frame began navigating.
    pub sandbox_flags: u32,
    /// Sandboxed without `allow-popups`: the frame opens no tabs.
    pub popups_disabled: bool,
    /// Sandboxed so that the frame may not ask for other programs.
    pub apps_disabled: bool,
    /// Sandboxed so that the frame may never send the tab elsewhere.
    pub top_disabled: bool,
    /// Its sandbox lets it do so without a press of the user
    /// (`allow-top-navigation`). A frame without a sandbox needs one.
    pub top_unasked: bool,
    /// The frame elements from this one up to the owner's root, nearest
    /// first: the browser decides the permissions policy from them.
    pub containers: Vec<FrameContainer>,
    /// The frame element is fullscreen in the owner.
    pub fullscreen: bool,
    /// The element's used color scheme is dark: a document of another scheme
    /// is not seen through (CSS Color Adjustment 1).
    pub dark: bool,
}

/// The child addresses an ancestor with (0, 0). In an ancestor's renderer,
/// both directions use the local frame ID and its navigation generation
/// of the remote child that heads the chain towards the other endpoint.
/// The browser authenticates each sender and checks the target before
/// releasing the serialized data to a different process.
///
/// `hop` and `desc` select the endpoints beyond the nearest hop:
/// - from a child (id 0): `hop` indexes the root document's ancestors,
///   nearest first (0 is the parent). `desc` is 0.
/// - to a remote child (id != 0): `hop` is the sender's level above the
///   frame that owns that child (0 is the owner). `desc` is 0 for the
///   child itself, otherwise the browser's token of a deeper descendant.
/// - delivered to a child (id 0): `hop` indexes the sender in the
///   receiver's ancestors.
/// - delivered to an ancestor (id != 0): `hop` is the receiving frame's
///   level above the owner of the child, `desc` the sender's token (0 when
///   the sender is that child).
/// Largest serialized cross-process frame message, header included. Pages
/// post megabyte-sized payloads (encoded scripts, attestations, images)
/// between frames; Chromium accepts them. A larger message is dropped.
pub const MAX_REMOTE_MESSAGE: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub struct RemoteMessage {
    /// Nonzero for direct, same-origin sibling messages only. This is
    /// the receiving renderer's handle for a particular peer document.
    pub sibling: u64,
    pub id: u64,
    pub navigation: u64,
    pub data: String,
    pub target_origin: String,
    pub hop: u32,
    pub desc: u64,
    /// The browser's proof for `desc`, returned verbatim. Opaque here.
    pub proof: u64,
    /// A same-origin local frame of the child's renderer: the sender of an
    /// upward message, and the receiver of the reply. 0 is the root document.
    /// The renderer that owns the frame validates it against its own tree.
    pub frame: u64,
}

/// A WindowProxy for a remote descendant that is not a direct child.
struct DescendantProxy {
    frame: u64,
    id: u64,
    navigation: u64,
    desc: u64,
    proof: u64,
    /// The sender's local frame in its renderer (0: the root).
    local: u64,
}

// Above the browser's frame limit, so no legitimate page loses a source.
const MAX_DESCENDANT_PROXIES: usize = 64;
const MAX_QUEUED_MESSAGES: usize = 512;
const MAX_QUEUED_BYTES: usize = 2 * MAX_REMOTE_MESSAGE;

#[derive(Default)]
pub(crate) struct FrameIsolation {
    pub(super) site: String,
    parent: Option<RemoteParent>,
    messages: RefCell<Vec<RemoteMessage>>,
    /// Where a document here wants the tab to go; the browser decides.
    top_navigation: RefCell<Option<Request>>,
    descendants: RefCell<Vec<DescendantProxy>>,
}

/// Only container names supplied by the common owner, never a document's
/// mutable window.name. The token is private to the receiving renderer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteSibling {
    pub name: String,
    pub token: u64,
}

struct SiblingWindow {
    frame: u64,
    token: u64,
}

#[derive(Default)]
struct Siblings {
    pending: Option<(String, Vec<RemoteSibling>)>,
    origin: String,
    active: Vec<SiblingWindow>,
}

struct RemoteParent {
    siblings: RefCell<Siblings>,
    name: String,
    margins: rabbithole_dom::FrameMargins,
    ancestors: Vec<String>,
    scripts_disabled: bool,
    forms_disabled: bool,
    /// Refused until the embedder says the iframe's sandbox allows them.
    popups_allowed: bool,
    origin_sandboxed: bool,
    /// The policy features the browser gave this renderer's root.
    granted: Cell<FeatureSet>,
    // These are synthetic entries in this renderer's own frame registry.
    root: Cell<u64>,
    proxies: RefCell<Vec<u64>>,
}

pub(super) struct RemoteNavigation {
    name: String,
    margins: rabbithole_dom::FrameMargins,
    serial: u64,
    frame_policy: Vec<String>,
    request: Arc<Request>,
    placement_only: bool,
    loaded_document: Option<u64>,
    sandbox: Sandbox,
}

/// Snapshot at navigation start. A beforeunload handler or another script
/// cannot clear restrictions while the document is being fetched.
#[derive(Default, Clone, Copy)]
pub(super) struct Sandbox {
    pub scripts_disabled: bool,
    pub forms_disabled: bool,
    pub opaque: bool,
    pub flags: u32,
}

impl Sandbox {
    pub(super) fn with(self, other: Self) -> Self {
        Self {
            scripts_disabled: self.scripts_disabled || other.scripts_disabled,
            forms_disabled: self.forms_disabled || other.forms_disabled,
            opaque: self.opaque || other.opaque,
            flags: self.flags | other.flags,
        }
    }
}

impl ChildFrame {
    pub(crate) fn remote_navigation(&self) -> Option<u64> {
        self.remote.as_ref().map(|r| r.serial)
    }

    pub(super) fn remote_policy_tightened(&self, sandbox: Sandbox) -> bool {
        self.remote.as_ref().is_some_and(|remote| {
            let issued = remote.sandbox;
            (sandbox.opaque && !issued.opaque)
                || (sandbox.scripts_disabled && !issued.scripts_disabled)
                || (sandbox.forms_disabled && !issued.forms_disabled)
                || sandbox.flags & !issued.flags != 0
        })
    }

    pub(super) fn remote_loading(&self) -> bool {
        self.remote.as_ref().is_some_and(|remote| remote.loaded_document.is_none())
    }

    pub(super) fn block_navigation(&mut self, engine: &Engine) {
        // Even inline srcdoc can discover styles, fonts and other resources
        // with its creator's credentials. No loader runs for this document.
        self.start_load(engine, |_| FrameFetch::document(loaded_frame_document(
            Err("Frame navigation blocked by embedding policy".into())
        )));
    }
}

impl Engine {
    pub(super) fn inherited_policy(&self, page: &Page) -> Option<Box<InheritedPolicy>> {
        self.frame_isolation.as_ref()?;
        let frame = page.source_lists(false);
        let object = page.source_lists(true);
        (!frame.is_empty() || !object.is_empty()).then(|| Box::new(InheritedPolicy { frame, object }))
    }

    pub(super) fn frame_policy(&self, page: &Page, node: NodeId) -> Vec<String> {
        if self.frame_isolation.is_none() { return Vec::new(); }
        page.source_lists(page.doc.is_element(node, "object"))
    }

    pub(super) fn frame_target_supported(&self, owner: &Page, target: &Url) -> bool {
        self.frame_isolation.is_none() || target.is_http() || match target.scheme.as_str() {
            "about" => target.is_inherited_document(),
            "blob" => target.origin() != "null" && target.origin() == origin_of(owner),
            _ => false,
        }
    }

    /// Validate before the loader, including inline resources. An opaque
    /// sandbox needs a browser-issued, credentialless HTTP(S) navigation.
    pub(super) fn frame_preflight(&self, page: &Page, node: NodeId, mut sandbox: Sandbox, target: Option<&Url>) -> (Sandbox, Vec<String>, bool) {
        if self.frame_isolation.is_none() { return (sandbox, Vec::new(), true); }
        let policy = self.frame_policy(page, node);
        if let Some(target) = target {
            if !self.frame_target_supported(page, target) {
                sandbox.opaque = true;
                return (sandbox, policy, false);
            }
            if target.is_http() && !allows_frame_target(&policy, &origin_of(page), target, false) {
                return (sandbox, policy, false);
            }
        }
        let allowed = !sandbox.opaque || target.is_some_and(Url::is_http);
        (sandbox, policy, allowed)
    }

    /// Opt in before constructing any pages with this engine. The site
    /// is the process grant, independent of the current document's URL.
    pub fn isolate_frames(&mut self, site: String) {
        self.frame_isolation = Some(Box::new(FrameIsolation { site, ..Default::default() }));
    }

    /// Configure a worker whose root document is itself embedded.
    pub fn set_remote_parent(&mut self, ancestors: Vec<String>, scripts_disabled: bool, origin_sandboxed: bool) {
        self.loader.sandbox = super::DocumentSandbox {
            sandboxed: origin_sandboxed || scripts_disabled,
            opaque_origin: origin_sandboxed, scripts_disabled, ..Default::default()
        };
        if origin_sandboxed {
            super::refuse_files_if_opaque(&mut self.loader);
            self.loader.fetcher.cookie_broker = None;
            self.loader.fetcher.cookies = None;
        }
        let isolation = self.frame_isolation.get_or_insert_with(Default::default);
        isolation.parent = Some(RemoteParent {
            siblings: RefCell::default(),
            name: String::new(), margins: Default::default(),
            ancestors, scripts_disabled, forms_disabled: false, popups_allowed: false, origin_sandboxed,
            granted: Cell::new(0), root: Cell::new(0), proxies: RefCell::default(),
        });
        if scripts_disabled {
            self.loader.load_scripts = false;
            self.scripting = false;
        }
    }

    /// The browser's answer to what this embedded document may use; it
    /// arrives before the document's response.
    pub fn set_remote_grant(&self, granted: FeatureSet) {
        if let Some(parent) = self.frame_isolation.as_ref().and_then(|state| state.parent.as_ref()) {
            parent.granted.set(granted);
        }
    }

    pub(crate) fn remote_grant(&self, feature: &str) -> bool {
        let parent = self.frame_isolation.as_ref().and_then(|state| state.parent.as_ref());
        crate::permissions_policy::feature_bit(feature)
            .is_some_and(|(bit, _)| parent.is_some_and(|parent| parent.granted.get() & bit != 0))
    }

    /// Set the embedded root's initial window.name before loading its scripts.
    pub fn set_remote_frame_name(&mut self, name: String) {
        if let Some(parent) = self.frame_isolation.as_mut().and_then(|state| state.parent.as_mut()) {
            parent.name = name;
        }
    }

    /// Set the body margins that the frame element asks for.
    pub fn set_remote_frame_margins(&mut self, margins: rabbithole_dom::FrameMargins) {
        if let Some(parent) = self.frame_isolation.as_mut().and_then(|state| state.parent.as_mut()) {
            parent.margins = margins;
        }
    }

    /// The browser supplies a same-origin view of named peers before
    /// navigation, then replaces it when peer documents come and go.
    pub fn set_remote_siblings(&self, origin: String, peers: Vec<RemoteSibling>) {
        let Some(parent) = self.frame_isolation.as_ref().and_then(|state| state.parent.as_ref()) else { return };
        let mut siblings = parent.siblings.borrow_mut();
        if parent.root.get() == 0 {
            siblings.pending = Some((origin, peers));
            return;
        }
        let Some(ancestor) = parent.proxies.borrow().first().copied() else { return };
        let mut registry = self.frames.borrow_mut();
        let mut old = std::mem::take(&mut siblings.active);
        let mut children = Vec::new();
        if !parent.origin_sandboxed && origin == siblings.origin && peers.len() <= 48 {
            for peer in peers {
                // Zero denotes the receiver itself, keeping the direct
                // children in the order supplied by their common owner.
                if peer.token == 0 {
                    if !children.contains(&parent.root.get()) { children.push(parent.root.get()); }
                    continue;
                }
                if siblings.active.iter().any(|p| p.token == peer.token) { continue; }
                let index = old.iter().position(|p| p.token == peer.token);
                let frame = index.map_or_else(new_frame_id, |i| old.swap_remove(i).frame);
                let entry = registry.entries.entry(frame).or_default();
                entry.parent = Some(ancestor);
                entry.name = (!peer.name.is_empty()).then_some(peer.name);
                entry.url = origin.clone();
                children.push(frame);
                siblings.active.push(SiblingWindow { frame, token: peer.token });
            }
        }
        if !children.contains(&parent.root.get()) { children.push(parent.root.get()); }
        for previous in old { registry.entries.remove(&previous.frame); }
        if let Some(window) = registry.entries.get_mut(&ancestor) { window.children = children; }
    }

    fn sibling_handle(&self, frame: u64) -> Option<u64> {
        let parent = self.frame_isolation.as_ref()?.parent.as_ref()?;
        parent.siblings.borrow().active.iter().find(|p| p.frame == frame).map(|p| p.token)
    }

    pub(crate) fn has_remote_parent(&self) -> bool {
        self.frame_isolation.as_ref().is_some_and(|state| state.parent.is_some())
    }

    /// Carry the element's restrictions into the loader, including those
    /// on modals, downloads and top navigation.
    pub fn restrict_remote_sandbox(&mut self, flags: u32) {
        self.loader.sandbox.flags |= flags;
        self.loader.sandbox.sandboxed |= flags != 0;
    }

    /// Apply the embedding sandbox after set_remote_parent and before
    /// building a document. The policy survives in-worker navigations.
    pub fn disable_remote_forms(&mut self) {
        if let Some(parent) = self.frame_isolation.as_mut().and_then(|state| state.parent.as_mut()) {
            parent.forms_disabled = true;
            self.loader.sandbox.forms_disabled = true;
            self.loader.sandbox.sandboxed = true;
        }
    }

    /// The iframe that embeds this renderer's root lets its popups leave the
    /// sandbox. Apply like `disable_remote_forms`, before building a document.
    pub fn allow_remote_popups(&mut self) {
        if let Some(parent) = self.frame_isolation.as_mut().and_then(|state| state.parent.as_mut()) {
            parent.popups_allowed = true;
        }
    }

    /// The sandbox flags of a root document that has no local parent.
    pub(crate) fn remote_sandbox_flags(&self) -> u32 {
        let parent = self.frame_isolation.as_ref().and_then(|state| state.parent.as_ref());
        if parent.is_some_and(|p| !p.popups_allowed) { rabbithole_script::SANDBOX_NO_POPUPS } else { 0 }
    }

    pub(super) fn frame_sandbox(&self, page: &Page, node: NodeId) -> Sandbox {
        if self.frame_isolation.is_none() { return Sandbox::default(); }
        let policy = super::DocumentSandbox::for_frame(page, node);
        Sandbox {
            scripts_disabled: policy.scripts_disabled,
            forms_disabled: policy.forms_disabled,
            opaque: policy.opaque_origin,
            flags: policy.flags,
        }
    }

    /// A WindowProxy with no document in this renderer: a remote ancestor
    /// or sibling, or a remote descendant that is not a direct child.
    pub(crate) fn is_remote_ancestor(&self, id: u64) -> bool {
        self.remote_ancestor_index(id).is_some() || self.sibling_handle(id).is_some() || self.descendant_target(id).is_some()
    }

    fn remote_ancestor_index(&self, id: u64) -> Option<usize> {
        self.frame_isolation.as_ref()?.parent.as_ref()?.proxies.borrow().iter().position(|&p| p == id)
    }

    fn remote_ancestor_at(&self, index: usize) -> Option<u64> {
        self.frame_isolation.as_ref()?.parent.as_ref()?.proxies.borrow().get(index).copied()
    }

    /// (head child id, navigation, token, proof, local frame) behind a descendant proxy.
    /// Using a proxy makes it the most recently used.
    fn descendant_target(&self, proxy: u64) -> Option<(u64, u64, u64, u64, u64)> {
        let mut list = self.frame_isolation.as_ref()?.descendants.borrow_mut();
        let at = list.iter().position(|d| d.frame == proxy)?;
        let found = list.remove(at);
        let out = (found.id, found.navigation, found.desc, found.proof, found.local);
        list.push(found);
        Some(out)
    }

    /// The stable WindowProxy of a deeper descendant, created on first use.
    /// A cap evicts the oldest, which only costs an unreachable old source.
    fn descendant_proxy(&self, id: u64, navigation: u64, desc: u64, proof: u64, local: u64, origin: &str) -> Option<u64> {
        let state = self.frame_isolation.as_ref()?;
        let mut list = state.descendants.borrow_mut();
        let mut registry = self.frames.borrow_mut();
        if let Some(at) = list.iter().position(|d| d.id == id && d.navigation == navigation && d.desc == desc && d.local == local) {
            let mut found = list.remove(at);
            found.proof = proof;
            if let Some(entry) = registry.entries.get_mut(&found.frame) { entry.url = origin.to_string(); }
            let frame = found.frame;
            list.push(found);
            return Some(frame);
        }
        if list.len() >= MAX_DESCENDANT_PROXIES {
            let old = list.remove(0);
            registry.entries.remove(&old.frame);
        }
        let frame = new_frame_id();
        registry.entries.insert(frame, FrameEntry { url: origin.to_string(), ..Default::default() });
        list.push(DescendantProxy { frame, id, navigation, desc, proof, local });
        Some(frame)
    }

    pub(super) fn frame_depth_limit(&self, page: &Page) -> bool {
        page.frame_depth >= MAX_DEPTH || (self.has_remote_parent() && page.frame_ancestor_origins.len() >= MAX_DEPTH as usize)
    }

    /// Check before consulting a service worker or the local loader. Even
    /// a same-URL iframe needs its own process under the origin sandbox.
    pub(super) fn requires_remote_frame(&self, url: &Url, origin_sandboxed: bool) -> bool {
        self.frame_isolation.as_ref().is_some_and(|state| {
            (url.is_http() && origin_sandboxed)
                || ((url.is_http() || url.scheme == "file") && rabbithole_net::site_key(url) != state.site)
        })
    }

    /// Check every response, including service worker responses and
    /// redirects, before handing it to build_page_unscripted. A sandbox
    /// requiring a unique origin must not use a site worker's credentials.
    pub fn allows_remote_response(&self, loaded: &crate::LoadedPage) -> bool {
        let Some(state) = &self.frame_isolation else { return true };
        let Some(parent) = &state.parent else { return true };
        parent.origin_sandboxed == loaded.sandbox.opaque_origin && !parent.ancestors.is_empty()
            && parent.ancestors.len() <= MAX_DEPTH as usize
            && loaded.url.is_http() && rabbithole_net::site_key(&loaded.url) == state.site
            && !frame_response_blocked(&loaded.csp_headers, loaded.x_frame_options.as_deref(), &loaded.url, &parent.ancestors).0
    }

    pub(crate) fn attach_remote_parent(&self, page: &mut Page) {
        let Some(state) = &self.frame_isolation else { return };
        state.messages.borrow_mut().clear();
        state.top_navigation.take();
        for old in state.descendants.take() {
            self.frames.borrow_mut().entries.remove(&old.frame);
        }
        let Some(parent) = &state.parent else { return };
        page.frame_ancestor_origins = parent.ancestors.clone();
        page.doc.frame_margins = parent.margins;
        page.frame_scripts_disabled = parent.scripts_disabled;
        page.frame_forms_disabled = parent.forms_disabled;
        page.frame_origin_sandboxed = parent.origin_sandboxed;
        if parent.origin_sandboxed {
            page.frame_origin = Some(opaque_origin_of(page.frame_id));
            page.local_files = false;
        }
        // The embedder says only what its sandbox takes away, so one that
        // allows all of it cannot be told from no sandbox here.
        page.frame_sandboxed = parent.scripts_disabled || parent.forms_disabled || !parent.popups_allowed || parent.origin_sandboxed;
        page.doc.stop_document_autofocus();
        let mut registry = self.frames.borrow_mut();
        let mut proxies = parent.proxies.borrow_mut();
        for id in proxies.drain(..) {
            // Previous documents may still be retained by history.
            registry.entries.remove(&id);
        }
        let pending = {
            let mut siblings = parent.siblings.borrow_mut();
            for old in siblings.active.drain(..) { registry.entries.remove(&old.frame); }
            siblings.origin = origin_of(page);
            siblings.pending.take()
        };
        parent.root.set(page.frame_id);
        if !parent.name.is_empty() {
            page.frame_name = Some(parent.name.clone());
            registry.entries.entry(page.frame_id).or_default().name = page.frame_name.clone();
        }
        let mut child = page.frame_id;
        for origin in &parent.ancestors {
            let id = new_frame_id();
            registry.entries.insert(id, FrameEntry {
                children: vec![child], url: origin.clone(), ..Default::default()
            });
            proxies.push(id);
            child = id;
        }
        drop(proxies);
        drop(registry);
        if let Some((origin, peers)) = pending {
            self.set_remote_siblings(origin, peers);
        }
    }

    // Only WindowProxy tree queries see remote ancestors. Local focus and
    // synchronous DOM operations stop at this worker's root.
    pub(crate) fn remote_parent_id(&self, frame: u64) -> Option<u64> {
        let parent = self.frame_isolation.as_ref()?.parent.as_ref()?;
        let ids = parent.proxies.borrow();
        let index = if frame == parent.root.get() { 0 } else { ids.iter().position(|&id| id == frame)? + 1 };
        ids.get(index).copied()
    }

    pub(super) fn install_remote_frame(&self, page: &mut Page, i: usize, mut request: Request, redirected: bool, out: &mut ScriptOutcome) {
        let node = page.frames.children[i].node;
        if !allowed_remote_payload(&request) {
            self.install_frame(page, i, Err("Unsupported remote frame payload".into()), None, out);
            return;
        }
        let sandbox = page.frames.children[i].sandbox.with(self.frame_sandbox(page, node));
        let forms_disabled = sandbox.forms_disabled;
        if forms_disabled && request.method != "GET" {
            self.install_frame(page, i, Err("Form submission blocked by sandbox".into()), None, out);
            return;
        }
        let mut frame_policy = self.frame_policy(page, node);
        for list in &page.frames.children[i].requested_policy {
            if !frame_policy.contains(list) { frame_policy.push(list.clone()); }
        }
        if !allows_frame_target(&frame_policy, &origin_of(page), &request.url, redirected) {
            page.warn_frame(&request.url, "not loaded: the Content Security Policy of the page does not allow it");
            self.install_frame(page, i, Err("Blocked by Content Security Policy".into()), None, out);
            return;
        }
        // Keep subframe cookie semantics on a broker-supplied redirect too.
        request.dest = frame_destination(&page.doc, node, true);
        if redirected {
            request.set_client(page.client());
        }
        let mut name = page.next_frame_name(i).unwrap_or_default();
        if name.len() > MAX_REMOTE_NAME {
            page.warn_frame(&request.url, &format!("starts without its name: {} bytes, the limit is {MAX_REMOTE_NAME}", name.len()));
            name = String::new();
        }
        for (what, len, limit) in [("allow attribute", page.doc.attr(node, "allow").map_or(0, str::len), MAX_ALLOW),
            ("Permissions-Policy of the page", page.permissions_policy.as_ref().map_or(0, |h| h.len()), MAX_PERMISSIONS_HEADER)] {
            if len > limit { page.warn_frame(&request.url, &format!("gets no permissions: the {what} has {len} bytes, the limit is {limit}")); }
        }
        self.discard_frame_document(page, i);
        let margins = rabbithole_dom::FrameMargins::of(&page.doc, node);
        let frame = &mut page.frames.children[i];
        let id = frame.id;
        frame.remote = Some(Box::new(RemoteNavigation {
            name, margins,
            serial: new_frame_id(), request: Arc::new(request), placement_only: false,
            frame_policy, loaded_document: None, sandbox,
        }));
        if !frame.script_only {
            // Going through ordinary image painting preserves clips and
            // foreground content without exposing any child pixels.
            let image = placeholder(id, attr_size(&page.doc, node));
            frame.image = Some(image.clone());
            page.images.insert(node, image.clone());
            if let Some(b) = find_box_mut(&mut page.layout.root, node) { b.image = Some(image); }
            page.invalidate_video_foreground();
            self.rebuild_display_list(page);
        }
        out.relayout = true;
    }

    /// The document in frame `i` is about to go: its element does not stay
    /// fullscreen for the next one.
    pub(super) fn leave_frame_fullscreen(&self, page: &mut Page, i: usize) {
        let frame = &mut page.frames.children[i];
        if std::mem::take(&mut frame.implied_fullscreen) || frame.page.as_ref().is_some_and(|p| p.fullscreen_active()) {
            let node = frame.node;
            self.set_element_fullscreen(page, node, false);
        }
    }

    fn set_element_fullscreen(&self, page: &mut Page, node: NodeId, on: bool) {
        if !on && !page.doc.is_fullscreen(node) { return; }
        if self.scripting { self.ensure_script_host(page); }
        if let Some(mut host) = page.script.host.take() {
            let mut env = crate::scripting::EngineEnv { engine: self, page };
            host.realm().begin_task();
            host.frame_fullscreen(&mut env, node, on);
            host.run_jobs(&mut env);
            host.realm().set_deadline(None);
            page.script.host = Some(host);
        } else if !on || page.doc.is_connected(node) {
            page.doc.set_fullscreen(node, on);
        }
        self.restyle(page);
    }

    /// The browser shows (or no longer shows) a frame of another process
    /// fullscreen: the frame element and the containers of its local
    /// ancestors follow. Returns false for a frame that is gone.
    pub fn set_remote_frame_fullscreen(&self, page: &mut Page, id: u64, navigation: u64, on: bool) -> bool {
        self.remote_frame_fullscreen(page, id, navigation, on).is_some()
    }

    /// Returns whether the container of `page` is to follow too.
    fn remote_frame_fullscreen(&self, page: &mut Page, id: u64, navigation: u64, on: bool) -> Option<bool> {
        let found = page.frames.children.iter().position(|c| c.id == id && c.remote_navigation() == Some(navigation));
        let (i, follow) = match found {
            Some(i) => (i, true),
            None => {
                let i = page.frames.children.iter().position(|c| c.page.as_ref().is_some_and(|p| find_frame_page(p, id)))?;
                let follow = self.with_child(page, i, |child| self.remote_frame_fullscreen(child, id, navigation, on)).flatten()?;
                (i, follow)
            }
        };
        if !follow { return Some(false); }
        let node = page.frames.children[i].node;
        self.set_element_fullscreen(page, node, on);
        page.frames.children[i].implied_fullscreen = on && page.doc.is_fullscreen(node);
        // Leaving: the containers above go only while nothing else of this
        // document stays fullscreen.
        Some(on || page.doc.fullscreen.is_empty())
    }

    pub(super) fn discard_frame_document(&self, page: &mut Page, i: usize) {
        self.leave_frame_fullscreen(page, i);
        let frame = &mut page.frames.children[i];
        let id = frame.id;
        frame.keep_name();
        frame.pending = None;
        frame.stale = false;
        frame.initial_document = false;
        frame.deferred_initial_load = false;
        frame.page = None;
        frame.remote = None;
        frame.image = None;
        frame.dirty = false;
        frame.unpainted = false;
        frame.canvas = None;
        frame.plane = None;
        if let Some(host) = page.script.host.as_mut() {
            host.forget_frame_document(id);
        }
        let mut registry = self.frames.borrow_mut();
        registry.reset_document_focus(id);
        if let Some(entry) = registry.entries.get_mut(&id) {
            entry.url.clear();
            for descendant in std::mem::take(&mut entry.children) {
                registry.remove_tree(descendant);
            }
        }
        drop(registry);
        // Revoke any previously observed local document, including the
        // synchronously created initial about:blank.
        for binding in self.frame_proxy_documents(id) {
            if self.shared_frame_agents { binding.commit_shared(None); } else { binding.commit(None); }
        }
    }
}

impl Page {
    /// Include non-visible contexts. They still own a load event, a
    /// WindowProxy and their own script lifecycle.
    pub fn remote_frames(&self) -> Vec<RemoteFrame> {
        self.collect_root_frames(false)
    }

    /// Keep a simple sticky layer's translation out of the descriptor.
    /// The browser can then follow the layer between owner repaints.
    pub fn remote_frame_layers(&self) -> Vec<RemoteFrame> {
        self.collect_root_frames(true)
    }

    /// The mattes of the remote frames of this page's current display list
    /// for a raster at `scale` device px per CSS px and page scroll `scroll`,
    /// covering the viewport (`viewport_dev` device px). Only frames whose box
    /// the owner paints over (or groups, clips or blends) get one; a frame
    /// whose marker is intact needs none. See [`RemoteMatte`].
    pub fn remote_frame_mattes(&mut self, scale: f32, scroll: (f32, f32), viewport_dev: (u32, u32)) -> Vec<RemoteMatte> {
        self.compute_frame_mattes(scale, scroll, viewport_dev, true)
    }

    /// How many regions of the display list the mattes have rastered so far.
    #[doc(hidden)]
    pub fn matte_rasters(&self) -> u64 { self.frames.matte_rasters }

    /// Entries and bytes of the cached nested stand-in rasters (tests).
    #[doc(hidden)]
    pub fn nested_stand_in_stats(&self) -> (usize, usize) {
        (self.frames.nested_stand_ins.len(), self.frames.nested_stand_ins.iter().map(|(_, i)| i.rgba.len()).sum())
    }

    /// [`Page::remote_frame_mattes`] always rastered (no analytic shortcut, no
    /// cache): the reference the shortcut is tested against.
    #[doc(hidden)]
    pub fn remote_frame_mattes_raster(&mut self, scale: f32, scroll: (f32, f32), viewport_dev: (u32, u32)) -> Vec<RemoteMatte> {
        self.compute_frame_mattes(scale, scroll, viewport_dev, false)
    }

    fn collect_root_frames(&self, compositor: bool) -> Vec<RemoteFrame> {
        let mut frames = Vec::new();
        self.collect_remote_frames(&mut frames, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], None, true, compositor, &[]);
        frames
    }

    /// The name for the next document of frame `i`: the one its document has
    /// (`window.name` outlives it, whatever the site of the next), or the
    /// attribute if the page changed that since.
    pub(super) fn next_frame_name(&mut self, i: usize) -> Option<String> {
        let attr = self.doc.attr(self.frames.children[i].node, "name").map(str::to_string);
        let given = attr.clone().unwrap_or_default();
        let frame = &mut self.frames.children[i];
        frame.keep_name();
        if frame.name_given.as_ref() != Some(&given) { frame.name_kept = None; }
        frame.name_given = Some(given);
        frame.name_kept.clone().or(attr)
    }

    /// Tell the page's console what happened to a frame of another site.
    pub fn warn_frame(&mut self, url: &Url, what: &str) {
        let line = format!("Frame of {} {what}", url.origin());
        if std::env::var_os("RH_JS_LOG").is_some() { eprintln!("[js:warn] {line}"); }
        self.script.console.push(("warn".into(), line));
    }

    /// Called once the browser owns the navigation or the embedder rejected
    /// it. Keep geometry and message routing alive without retaining a form
    /// body or making a resize look like a new navigation. Already queued
    /// snapshots own the original Arc until their transport is done.
    pub fn release_remote_request(&mut self, id: u64, navigation: u64) -> bool {
        for frame in &mut self.frames.children {
            if !self.doc.is_connected(frame.node) { continue; }
            if frame.id == id {
                if frame.pending.is_some() || frame.stale { return false; }
                let Some(remote) = frame.remote.as_mut() else { return false };
                if remote.serial != navigation || remote.placement_only { return false; }
                let request = &remote.request;
                if request.body.is_some() {
                    // Arc::make_mut would copy the form if transport is pending.
                    let mut placement = Request::new(&request.method, request.url.clone());
                    placement.dest = request.dest;
                    placement.referrer_policy = request.referrer_policy;
                    placement.referer = request.referer.clone();
                    placement.set_client(request.client().clone());
                    remote.request = Arc::new(placement);
                }
                remote.placement_only = true;
                // The browser has these, and the new document its name.
                remote.name = String::new();
                remote.frame_policy = Vec::new();
                return true;
            }
            if frame.page.as_mut().is_some_and(|page| page.release_remote_request(id, navigation)) {
                return true;
            }
        }
        false
    }

    /// `map` takes this page's viewport to the root's document: a translation,
    /// or an affine when a local frame on the way is rotated, scaled or skewed.
    fn collect_remote_frames(&self, out: &mut Vec<RemoteFrame>, map: [f32; 6], inherited: Option<(Rect, RemoteAnchor)>, interactive: bool, compositor: bool, outer: &[FrameContainer]) {
        for frame in &self.frames.children {
            if !self.doc.is_connected(frame.node) { continue; }
            if frame.remote.is_none() && frame.page.as_ref().is_none_or(|p| p.frames.children.is_empty()) {
                continue;
            }
            let (rect, clip, accepts_input, anchor, warped, linear) = self.remote_box(frame, compositor).unwrap_or_default();
            // A fixed box in a local child ignores just that child's scroll.
            // Its host still determines how it moves with the root document.
            let scroll = if inherited.is_some() && anchor != RemoteAnchor::Viewport { self.page_scroll } else { (0.0, 0.0) };
            let turned = map[0..4] != [1.0, 0.0, 0.0, 1.0];
            let corner = rabbithole_gfx::path::transform_point(&map, rabbithole_gfx::Point::new(rect.x - scroll.0, rect.y - scroll.1));
            let rect = Rect::new(corner.x, corner.y, rect.w, rect.h);
            let clip = if clip.is_empty() { Rect::default() } else {
                rabbithole_gfx::path::transform_rect_bounds(&map, clip.translate(-scroll.0, -scroll.1))
            };
            let warped = warped || turned;
            let (clip, anchor) = inherited.map_or((clip, anchor), |(outer, anchor)| (outer.intersect(&clip), anchor));
            let interactive = interactive && accepts_input && !clip.is_empty();
            if let Some(remote) = &frame.remote {
                if frame.pending.is_some() || frame.stale { continue; }
                out.push(RemoteFrame {
                    name: remote.name.clone(), margins: remote.margins,
                    id: frame.id, navigation: remote.serial, request: Arc::clone(&remote.request),
                    placement_only: remote.placement_only,
                    frame_policy: remote.frame_policy.clone(),
                    rect, clip, anchor, interactive, warped, ancestors: ancestor_origins_of(self),
                    scripts_disabled: remote.sandbox.scripts_disabled, forms_disabled: remote.sandbox.forms_disabled,
                    origin_sandboxed: remote.sandbox.opaque, sandbox_flags: remote.sandbox.flags,
                    // A tab cannot inherit a sandbox, so one that would keep it
                    // is refused like one the sandbox forbids.
                    popups_disabled: remote.sandbox.flags
                        & (rabbithole_script::SANDBOX_NO_POPUPS | rabbithole_script::SANDBOX_KEEP_IN_POPUPS) != 0,
                    // (The browser asks for a press of the user itself.)
                    apps_disabled: !crate::frames::sandbox_opens_apps(crate::frames::DocumentSandbox::for_frame(self, frame.node).flags, true),
                    top_disabled: crate::frames::DocumentSandbox::for_frame(self, frame.node).flags & rabbithole_script::SANDBOX_NO_TOP_NAVIGATION != 0,
                    top_unasked: self.doc.attr(frame.node, "sandbox").is_some()
                        && crate::frames::DocumentSandbox::for_frame(self, frame.node).flags & rabbithole_script::SANDBOX_NO_TOP_NAVIGATION_UNACTIVATED == 0,
                    containers: self.frame_containers(frame.node, outer),
                    fullscreen: self.doc.is_fullscreen(frame.node),
                    dark: self.styles.get(frame.node).is_some_and(|s| s.color_scheme_dark),
                });
            } else if let Some(local) = &frame.page {
                // Only the renderer root's scroll is controlled by the
                // compositor. Inner scroll offsets stay in the document.
                // The child's viewport starts at the box's corner and is turned with it.
                let inner = rabbithole_style::multiply_matrix([map[0], map[1], map[2], map[3], 0.0, 0.0], [linear[0], linear[1], linear[2], linear[3], 0.0, 0.0]);
                local.collect_remote_frames(out, [inner[0], inner[1], inner[2], inner[3], rect.x, rect.y], Some((clip, anchor)), interactive, false, &self.frame_containers(frame.node, outer));
            }
        }
    }

    /// The frame element at `node`, then `outer`, the elements above this
    /// document. Too long to report means nothing is delegated.
    fn frame_containers(&self, node: NodeId, outer: &[FrameContainer]) -> Vec<FrameContainer> {
        let header = self.permissions_policy.clone();
        if header.as_ref().is_some_and(|h| h.len() > MAX_PERMISSIONS_HEADER) { return Vec::new(); }
        let allow = self.doc.attr(node, "allow");
        let long = allow.as_ref().is_some_and(|a| a.len() > MAX_ALLOW);
        let declared = declared_frame_origin(self, node);
        let tuple = declared.len() <= 2048 && (declared.starts_with("https://") || declared.starts_with("http://"));
        let mut out = vec![FrameContainer {
            allow: if long { Some(String::new()) } else { allow.map(|a| a.to_string()) },
            allowfullscreen: !long && self.doc.attr(node, "allowfullscreen").is_some(),
            declared_origin: if tuple { declared } else { "null".into() },
            header,
        }];
        out.extend_from_slice(outer);
        out
    }

    // Follow the same clips and inverse transforms as normal hit testing.
    // The browser currently composites rectangular, unscaled layers only.
    // The last flag: a rotation, scale or skew moved the box; `rect` then is
    // the image of its top-left corner and `clip` the bounding box of the
    // transformed clip (see `RemoteMatte::xform`). The last value is the
    // linear part of that map.
    fn remote_box(&self, frame: &ChildFrame, mut compositor: bool) -> Option<(Rect, Rect, bool, RemoteAnchor, bool, [f32; 4])> {
        let mut linear = [1.0f32, 0.0, 0.0, 1.0];
        use rabbithole_layout::HitScope;
        let mut rect = self.frame_content_rect(frame.node)?;
        if frame.script_only || self.frame_hidden || rect.is_empty() {
            return Some((rect, Rect::default(), false, RemoteAnchor::Document, false, linear));
        }
        let hits = &self.display_list.hits;
        // Opacity groups and shape clips no longer hide the frame: its matte
        // (see `remote_frame_mattes`) carries their exact coverage.
        let hit = hits.entries.iter().rev().find(|e| e.node == frame.node);
        let interactive = hit.is_some() && !self.doc.is_inert(frame.node);
        let Some(entry) = hit.or_else(|| hits.passive_frame(frame.node)) else {
            // Before the marker has been painted there may be no recorded
            // scope yet. Never grant input based on geometry alone.
            let visible = self.styles.get(frame.node).is_some_and(|s| s.visibility == rabbithole_style::Visibility::Visible);
            let (rect, fixed) = self.client_fragment_placement(frame.node, rect);
            let anchor = if fixed { RemoteAnchor::Viewport } else { RemoteAnchor::Document };
            return Some((rect, if visible { rect } else { Rect::default() }, false, anchor, false, linear));
        };
        let mut clip = rect.intersect(&entry.rect);
        let mut scope = entry.scope;
        let mut warped = false;
        while let Some(index) = scope {
            let item = hits.scopes.get(index as usize)?;
            match item.scope {
                HitScope::Clip(bounds) => clip = clip.intersect(&bounds),
                // Walk from the iframe outwards. Each sticky ancestor
                // contributes its own translation, in clip order. The
                // accumulated total would count outer scopes twice.
                HitScope::Sticky { ancestor, delta: (x, y), .. } => {
                    // A clip above this sticky would move independently.
                    // Nested stickies need their parent's local viewport.
                    // Leave both cases to the normal hit-scope walk.
                    if compositor && ancestor.is_none() && item.parent.is_none() {
                        let vp = (self.viewport.width, self.viewport.height);
                        if let Some(anchor) = self.display_list.sticky.iter()
                            .find(|p| p.scope == index).and_then(|p| p.viewport_anchor(vp))
                        {
                            return Some((rect, clip, interactive, RemoteAnchor::Sticky(anchor), warped, linear));
                        }
                    }
                    compositor = false;
                    rect = rect.translate(x, y);
                    clip = clip.translate(x, y);
                }
                HitScope::Transform(Some([1.0, 0.0, 0.0, 1.0, x, y])) => {
                    rect = rect.translate(-x, -y);
                    clip = clip.translate(-x, -y);
                }
                HitScope::Shape { bounds, .. } => clip = clip.intersect(&bounds),
                // Another 2D affine: the corner and the clip's bounding box move
                // with it; the matte carries the exact shape and the map.
                HitScope::Transform(Some(inverse)) => {
                    // A 3D group records its flattened matrix here, but it is painted
                    // projected: such a frame cannot be placed by an affine map.
                    if frame.image.as_ref().is_some_and(|image| under_3d(&self.display_list.items, image, false)) {
                        return Some((rect, Rect::default(), false, RemoteAnchor::Document, false, linear));
                    }
                    let Some(forward) = super::matte::invert(inverse).filter(|f| f.iter().all(|v| v.is_finite())) else {
                        return Some((rect, Rect::default(), false, RemoteAnchor::Document, false, linear));
                    };
                    let corner = rabbithole_gfx::path::transform_point(&forward, rabbithole_gfx::Point::new(rect.x, rect.y));
                    rect = Rect::new(corner.x, corner.y, rect.w, rect.h);
                    clip = rabbithole_gfx::path::transform_rect_bounds(&forward, clip);
                    let m = rabbithole_style::multiply_matrix([forward[0], forward[1], forward[2], forward[3], 0.0, 0.0], [linear[0], linear[1], linear[2], linear[3], 0.0, 0.0]);
                    linear = [m[0], m[1], m[2], m[3]];
                    warped = true;
                }
                HitScope::Transform(None) => return Some((rect, Rect::default(), false, RemoteAnchor::Document, false, linear)),
                HitScope::Fixed => return Some((rect, clip, interactive, RemoteAnchor::Viewport, warped, linear)),
            }
            scope = item.parent;
        }
        Some((rect, clip, interactive, RemoteAnchor::Document, warped, linear))
    }

    fn remote_owner(&self, id: u64) -> Option<(u64, &RemoteNavigation)> {
        for child in &self.frames.children {
            if !self.doc.is_connected(child.node) { continue; }
            if child.id == id {
                if child.pending.is_some() || child.stale { return None; }
                return Some((self.frame_id, child.remote.as_deref()?));
            }
            if let Some(found) = child.page.as_ref().and_then(|p| p.remote_owner(id)) { return Some(found); }
        }
        None
    }
}

impl Page {
    fn frame_page(&self, id: u64) -> Option<&Page> {
        if self.frame_id == id { return Some(self); }
        self.frames.children.iter().find_map(|c| c.page.as_ref().and_then(|p| p.frame_page(id)))
    }

    /// A local frame may speak for this renderer's document only when it is
    /// really that origin: not an opaque, sandboxed or data frame, and not a
    /// same-site subframe of another origin. The browser stamps the root's.
    fn local_sender_shares_root_origin(&self, id: u64, posted_from: &str) -> bool {
        let Some(sender) = self.frame_page(id) else { return false };
        let root = origin_of(self);
        !sender.frame_origin_sandboxed && !self.frame_origin_sandboxed
            && !is_opaque_origin(&root) && origin_of(sender) == root
            // As of postMessage time too: a frame that navigated since is not that sender.
            && posted_from == root
    }

    /// Ids from the frame `id` up to this page's root, nearest first.
    fn local_chain(&self, id: u64) -> Option<Vec<u64>> {
        if self.frame_id == id { return Some(vec![id]); }
        for child in &self.frames.children {
            if let Some(mut chain) = child.page.as_ref().and_then(|p| p.local_chain(id)) {
                chain.push(self.frame_id);
                return Some(chain);
            }
        }
        None
    }
}

impl Engine {
    pub(super) fn route_remote_message(&self, page: &Page, message: &FrameMessage) -> bool {
        let Some(state) = &self.frame_isolation else { return false };
        // (id, navigation, hop, desc, proof, frame), see RemoteMessage.
        let sibling = self.sibling_handle(message.to).unwrap_or(0);
        let route = if sibling != 0 {
            if message.from != page.frame_id || message.from_origin != origin_of(page) { return true; }
            (0, 0, 0, 0, 0, 0)
        } else if let Some(index) = self.remote_ancestor_index(message.to) {
            // The root or any local frame below it. The browser, not this
            // renderer, names the origin it delivers: that of the document.
            if message.from != page.frame_id && !page.local_sender_shares_root_origin(message.from, &message.from_origin) { return true; }
            (0, 0, index as u32, 0, 0, if message.from == page.frame_id { 0 } else { message.from })
        } else {
            let (head, desc, proof, frame) = match self.descendant_target(message.to) {
                Some((head, navigation, desc, proof, frame)) => {
                    // The proxy is only good for the navigation it came from.
                    match page.remote_owner(head) {
                        Some((_, remote)) if remote.serial == navigation => (head, desc, proof, frame),
                        _ => return true,
                    }
                }
                None => (message.to, 0, 0, 0),
            };
            let Some((owner, remote)) = page.remote_owner(head) else { return false };
            // Any local ancestor chain member may address the remote child.
            let Some(hop) = page.local_chain(owner).and_then(|chain| chain.iter().position(|&f| f == message.from)) else { return true };
            (head, remote.serial, hop as u32, desc, proof, frame)
        };
        let target_origin = match message.target_origin.as_str() {
            "*" | "/" => message.target_origin.clone(),
            value => {
                let Some(url) = Url::parse_absolute(value).filter(Url::is_http) else { return true };
                url.origin()
            }
        };
        let mut queue = state.messages.borrow_mut();
        // A script may post a few hundred messages in one task and expects
        // all of them in order. Bound the count and the bytes held.
        let queued: usize = queue.iter().map(|m| m.data.len()).sum();
        if queue.len() < MAX_QUEUED_MESSAGES && queued + message.data.len() <= MAX_QUEUED_BYTES
            && message.data.len() <= MAX_REMOTE_MESSAGE && message.target_origin.len() <= 4096 {
            queue.push(RemoteMessage {
                sibling, id: route.0, navigation: route.1, data: message.data.clone(), target_origin,
                hop: route.2, desc: route.3, proof: route.4, frame: route.5,
            });
        }
        true
    }

    /// `target` is the top page, in another renderer: `request` is for the tab.
    /// Any other ancestor there belongs to another document, and stays.
    pub(crate) fn ask_for_top(&self, target: u64, request: Request) {
        let Some(state) = &self.frame_isolation else { return };
        let top = state.parent.as_ref().and_then(|parent| parent.proxies.borrow().last().copied());
        if top == Some(target) && request.url.is_http() && allowed_remote_payload(&request) {
            *state.top_navigation.borrow_mut() = Some(request);
        }
    }

    pub fn take_top_navigation(&self) -> Option<Request> {
        self.frame_isolation.as_ref()?.top_navigation.take()
    }

    pub fn take_remote_messages(&self) -> Vec<RemoteMessage> {
        self.frame_isolation.as_ref().map(|state| state.messages.take()).unwrap_or_default()
    }

    /// The browser supplies the committed sender origin. Recheck the
    /// receiver and targetOrigin after any pending navigation here.
    pub fn deliver_remote_message(&self, page: &mut Page, message: RemoteMessage, origin: String) -> ScriptOutcome {
        if message.data.len() > MAX_REMOTE_MESSAGE || message.target_origin.len() > 4096
            || (origin != "null" && !Url::parse_absolute(&origin).is_some_and(|url| url.is_http() && url.origin() == origin)) {
            return ScriptOutcome::default();
        }
        let hop = message.hop as usize;
        let (from, to) = if message.sibling != 0 {
            if message.id != 0 || message.navigation != 0 || hop != 0 || message.frame != 0
                || message.desc != 0 || message.proof != 0 || origin_of(page) != origin {
                return ScriptOutcome::default();
            }
            let Some(parent) = self.frame_isolation.as_ref().and_then(|s| s.parent.as_ref()) else { return ScriptOutcome::default() };
            if parent.root.get() != page.frame_id || parent.origin_sandboxed { return ScriptOutcome::default(); }
            let siblings = parent.siblings.borrow();
            let Some(peer) = siblings.active.iter().find(|p| p.token == message.sibling) else { return ScriptOutcome::default() };
            (peer.frame, page.frame_id)
        } else if message.id == 0 && message.navigation == 0 {
            if message.desc != 0 || message.proof != 0 { return ScriptOutcome::default(); }
            let Some(ancestor) = self.remote_ancestor_at(hop) else { return ScriptOutcome::default() };
            if page.frame_ancestor_origins.get(hop) != Some(&origin) { return ScriptOutcome::default(); }
            // A reply to a local frame: only one of exactly the root's origin.
            let to = if message.frame == 0 { page.frame_id } else {
                if !page.local_sender_shares_root_origin(message.frame, &origin_of(page)) { return ScriptOutcome::default(); }
                message.frame
            };
            (ancestor, to)
        } else {
            let Some((owner, remote)) = page.remote_owner(message.id) else { return ScriptOutcome::default() };
            if remote.serial != message.navigation { return ScriptOutcome::default(); }
            if message.desc == 0 && remote.sandbox.opaque != (origin == "null") {
                return ScriptOutcome::default();
            }
            let Some(to) = page.local_chain(owner).and_then(|chain| chain.get(hop).copied()) else { return ScriptOutcome::default() };
            let from = if message.desc == 0 && message.frame == 0 { Some(message.id) }
                else { self.descendant_proxy(message.id, message.navigation, message.desc, message.proof, message.frame, &origin) };
            let Some(from) = from else { return ScriptOutcome::default() };
            (from, to)
        };
        let m = FrameMessage { remote: true, from, to, from_origin: origin, data: message.data, target_origin: message.target_origin };
        deliver_in_tree(self, page, &m).unwrap_or_default()
    }

    /// Release the load delay exactly once for this navigation. Failed
    /// loads also fire load, as with a local iframe.
    pub fn remote_frame_loaded(&self, page: &mut Page, id: u64, navigation: u64) -> ScriptOutcome {
        self.remote_document_loaded(page, id, navigation, 0)
    }

    /// A self-navigation keeps its owner's frame and navigation identity.
    /// Dispatch one load for each new document, ignoring stale completions.
    pub fn remote_document_loaded(&self, page: &mut Page, id: u64, navigation: u64, document: u64) -> ScriptOutcome {
        let Some((owner, remote)) = page.remote_owner(id) else { return ScriptOutcome::default() };
        if remote.serial != navigation || remote.loaded_document.is_some_and(|last| last >= document) {
            return ScriptOutcome::default();
        }
        self.complete_remote_load(page, owner, id, document)
    }

    fn complete_remote_load(&self, page: &mut Page, owner: u64, id: u64, document: u64) -> ScriptOutcome {
        if page.frame_id == owner {
            let Some(frame) = page.frames.children.iter_mut().find(|frame| frame.id == id) else {
                return ScriptOutcome::default();
            };
            let Some(remote) = &mut frame.remote else { return ScriptOutcome::default() };
            remote.loaded_document = Some(document);
            let node = frame.node;
            frame.holding = false;
            let held = std::mem::take(&mut frame.held);
            let mut out = if frame.script_only || page.script.host.is_none() { ScriptOutcome::default() }
                else { self.dispatch_event(page, node, "load", EventInit::simple(false, false)) };
            out.relayout = true;
            // Messages posted while the frame was deferred go out now.
            self.frames.borrow_mut().outbox.extend(held);
            set_mail_pending();
            return out;
        }
        let mut out = ScriptOutcome::default();
        if let Some(index) = page.frames.children.iter().position(|c| c.page.as_ref().is_some_and(|child| find_frame_page(child, owner))) {
            let (node, child_id) = (page.frames.children[index].node, page.frames.children[index].id);
            if let Some(o) = self.with_child(page, index, |child| self.complete_remote_load(child, owner, id, document)) {
                self.frame_click_done(page, node, child_id, o, &mut out);
            }
        }
        out
    }
}

/// Whether `target` is painted inside a 3D transform group of `items`.
fn under_3d(items: &[rabbithole_layout::DisplayItem], target: &Arc<Image>, inside: bool) -> bool {
    use rabbithole_layout::DisplayItem as D;
    items.iter().any(|item| match item {
        D::Image { image, .. } => inside && Arc::ptr_eq(image, target),
        D::Filtered { items, .. } | D::Blended { items, .. } | D::Isolated { items, .. } => under_3d(items, target, inside),
        D::Transform3d(group) => under_3d(&group.items, target, true),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use crate::{Engine, Viewport};

    #[test]
    fn a_root_sandboxed_from_another_process_is_sandboxed_with_its_frames() {
        // (Scripts and forms disabled, popups allowed.)
        for (scripts, forms, popups, sandboxed) in [(false, false, true, false), (true, false, true, true), (false, true, true, true), (false, false, false, true)] {
            let mut engine = Engine::new_bundled_fonts_only();
            engine.isolate_frames("https://child.test".into());
            engine.set_remote_parent(vec!["https://owner.test".into()], scripts, false);
            if forms { engine.disable_remote_forms(); }
            if popups { engine.allow_remote_popups(); }
            let url = rabbithole_net::Url::parse("https://child.test/").unwrap();
            let mut page = engine.load_html("<iframe srcdoc=x></iframe>", url, Viewport { width: 300.0, height: 200.0 });
            // (The frame loads on a later turn, on a loader thread.)
            for _ in 0..600 {
                engine.tick(&mut page);
                engine.flush_display_list(&mut page);
                if page.frames.children.first().is_some_and(|c| c.page.is_some()) { break; }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let inner = page.frames.children.first().and_then(|c| c.page.as_deref());
            let inner = inner.unwrap_or_else(|| panic!("no srcdoc frame: {scripts} {forms} {popups}, {:?}", page.frames.children.iter().map(|c| c.id).collect::<Vec<_>>()));
            assert_eq!((page.frame_sandboxed, inner.frame_sandboxed), (sandboxed, sandboxed), "{scripts} {forms} {popups}");
        }
    }
}
