//! A remote frame has a WindowProxy and a layout box here, but no Page,
//! script realm or raster. Only the browser can connect two renderers.
use super::*;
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

/// Broker-side embedding check, before sending a response body or
/// discovering any subresources in a child renderer.
pub fn allows_embedded_headers(url: &Url, headers: &[(String, String)], ancestors: &[String]) -> bool {
    if !url.is_http() || ancestors.is_empty() || ancestors.len() > MAX_DEPTH as usize { return false; }
    let (csp, xfo) = embedding_headers(headers);
    !frame_response_blocked(&csp, xfo.as_deref(), url, ancestors).0
}

const MAX_POLICIES: usize = 16;
const MAX_SOURCE_LIST: usize = 4096;
const MAX_FORM_BYTES: usize = 512 * 1024;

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
    if policy.len() > MAX_POLICIES || owner_origin.len() > MAX_SOURCE_LIST || !target.is_http() {
        return false;
    }
    let Some(owner) = Url::parse_absolute(owner_origin).filter(|url| url.is_http() && url.origin() == owner_origin) else {
        return false;
    };
    policy.iter().all(|sources| {
        if sources.len() > MAX_SOURCE_LIST || !sources.bytes().all(|b| (32..=126).contains(&b) && !matches!(b, b';' | b',')) {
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

impl Page {
    fn source_lists(&self, object: bool) -> Vec<String> {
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
            if lists.len() >= MAX_POLICIES || sources.len() > MAX_SOURCE_LIST {
                return vec!["'none'".into()];
            }
            lists.push(sources);
        }
        lists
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

/// One live remote browsing context. Both rectangles use CSS pixels in
/// the same coordinate system as the owner's layer.
#[derive(Clone, Debug)]
pub struct RemoteFrame {
    pub id: u64,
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
    /// Nearest owner first. The browser validates against its own tree.
    pub ancestors: Vec<String>,
    /// Retained in the browser. Do not send these lists to a child.
    pub frame_policy: Vec<String>,
    pub scripts_disabled: bool,
    pub forms_disabled: bool,
    pub origin_sandboxed: bool,
}

/// The child addresses its owner with (0, 0). In the owner's renderer,
/// both directions use the local frame ID and its navigation generation.
/// The browser authenticates each sender and checks the target before
/// releasing the serialized data to a different process.
#[derive(Clone, Debug)]
pub struct RemoteMessage {
    pub id: u64,
    pub navigation: u64,
    pub data: String,
    pub target_origin: String,
}

#[derive(Default)]
pub(crate) struct FrameIsolation {
    pub(super) site: String,
    parent: Option<RemoteParent>,
    messages: RefCell<Vec<RemoteMessage>>,
}

struct RemoteParent {
    ancestors: Vec<String>,
    scripts_disabled: bool,
    forms_disabled: bool,
    origin_sandboxed: bool,
    // These are synthetic entries in this renderer's own frame registry.
    root: Cell<u64>,
    proxies: RefCell<Vec<u64>>,
}

pub(super) struct RemoteNavigation {
    serial: u64,
    frame_policy: Vec<String>,
    request: Arc<Request>,
    placement_only: bool,
    loaded_document: Option<u64>,
    scripts_disabled: bool,
    forms_disabled: bool,
    origin_sandboxed: bool,
}

/// Snapshot at navigation start. A beforeunload handler or another script
/// cannot clear restrictions while the document is being fetched.
#[derive(Default, Clone, Copy)]
pub(super) struct Sandbox {
    pub scripts_disabled: bool,
    pub forms_disabled: bool,
    pub opaque: bool,
}

impl Sandbox {
    pub(super) fn with(self, other: Self) -> Self {
        Self {
            scripts_disabled: self.scripts_disabled || other.scripts_disabled,
            forms_disabled: self.forms_disabled || other.forms_disabled,
            opaque: self.opaque || other.opaque,
        }
    }
}

impl ChildFrame {
    pub(super) fn remote_policy_tightened(&self, sandbox: Sandbox) -> bool {
        self.remote.as_ref().is_some_and(|remote| {
            (sandbox.opaque && !remote.origin_sandboxed)
                || (sandbox.scripts_disabled && !remote.scripts_disabled)
                || (sandbox.forms_disabled && !remote.forms_disabled)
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
            "about" => matches!(target.path.as_str(), "blank" | "srcdoc"),
            "blob" => target.origin() != "null" && target.origin() == origin_of(owner),
            _ => false,
        }
    }

    /// Validate before the loader, including inline resources. A remote
    /// opaque sandbox may be described, but must be denied by the browser
    /// until a credential-free process is available.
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
        let allowed = !sandbox.opaque || target.is_some_and(|url| self.requires_remote_frame(url));
        (sandbox, policy, allowed)
    }

    /// Opt in before constructing any pages with this engine. The site
    /// is the process grant, independent of the current document's URL.
    pub fn isolate_frames(&mut self, site: String) {
        self.frame_isolation = Some(Box::new(FrameIsolation { site, ..Default::default() }));
    }

    /// Configure a worker whose root document is itself embedded.
    pub fn set_remote_parent(&mut self, ancestors: Vec<String>, scripts_disabled: bool, origin_sandboxed: bool) {
        let isolation = self.frame_isolation.get_or_insert_with(Default::default);
        isolation.parent = Some(RemoteParent {
            ancestors, scripts_disabled, forms_disabled: false, origin_sandboxed,
            root: Cell::new(0), proxies: RefCell::default(),
        });
        if scripts_disabled {
            self.loader.load_scripts = false;
            self.scripting = false;
        }
    }

    pub(crate) fn has_remote_parent(&self) -> bool {
        self.frame_isolation.as_ref().is_some_and(|state| state.parent.is_some())
    }

    /// Apply the embedding sandbox after set_remote_parent and before
    /// building a document. The policy survives in-worker navigations.
    pub fn disable_remote_forms(&mut self) {
        if let Some(parent) = self.frame_isolation.as_mut().and_then(|state| state.parent.as_mut()) {
            parent.forms_disabled = true;
        }
    }

    pub(super) fn frame_sandbox(&self, page: &Page, node: NodeId) -> Sandbox {
        if self.frame_isolation.is_none() { return Sandbox::default(); }
        Sandbox {
            scripts_disabled: frame_scripts_disabled(page.frame_scripts_disabled, &page.doc, node),
            forms_disabled: page.frame_forms_disabled || lacks_frame_sandbox_permission(&page.doc, node, "allow-forms"),
            opaque: page.frame_origin_sandboxed || lacks_frame_sandbox_permission(&page.doc, node, "allow-same-origin"),
        }
    }

    pub(crate) fn is_remote_ancestor(&self, id: u64) -> bool {
        self.frame_isolation.as_ref().and_then(|state| state.parent.as_ref())
            .is_some_and(|parent| parent.proxies.borrow().contains(&id))
    }

    pub(super) fn frame_depth_limit(&self, page: &Page) -> bool {
        page.frame_depth >= MAX_DEPTH || (self.has_remote_parent() && page.frame_ancestor_origins.len() >= MAX_DEPTH as usize)
    }

    pub(super) fn requires_remote_frame(&self, url: &Url) -> bool {
        self.frame_isolation.as_ref().is_some_and(|state| {
            (url.is_http() || url.scheme == "file") && rabbithole_net::site_key(url) != state.site
        })
    }

    /// Check every response, including service worker responses and
    /// redirects, before handing it to build_page_unscripted. A sandbox
    /// requiring a unique origin must not use a site worker's credentials.
    pub fn allows_remote_response(&self, loaded: &crate::LoadedPage) -> bool {
        let Some(state) = &self.frame_isolation else { return true };
        let Some(parent) = &state.parent else { return true };
        !parent.origin_sandboxed && !parent.ancestors.is_empty()
            && parent.ancestors.len() <= MAX_DEPTH as usize
            && loaded.url.is_http() && rabbithole_net::site_key(&loaded.url) == state.site
            && !frame_response_blocked(&loaded.csp_headers, loaded.x_frame_options.as_deref(), &loaded.url, &parent.ancestors).0
    }

    pub(crate) fn attach_remote_parent(&self, page: &mut Page) {
        let Some(state) = &self.frame_isolation else { return };
        state.messages.borrow_mut().clear();
        let Some(parent) = &state.parent else { return };
        page.frame_ancestor_origins = parent.ancestors.clone();
        page.frame_scripts_disabled = parent.scripts_disabled;
        page.frame_forms_disabled = parent.forms_disabled;
        page.frame_origin_sandboxed = parent.origin_sandboxed;
        page.doc.stop_document_autofocus();
        let mut registry = self.frames.borrow_mut();
        let mut proxies = parent.proxies.borrow_mut();
        for id in proxies.drain(..) {
            // Previous documents may still be retained by history.
            registry.entries.remove(&id);
        }
        parent.root.set(page.frame_id);
        let mut child = page.frame_id;
        for origin in &parent.ancestors {
            let id = new_frame_id();
            registry.entries.insert(id, FrameEntry {
                children: vec![child], url: origin.clone(), ..Default::default()
            });
            proxies.push(id);
            child = id;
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
            self.install_frame(page, i, Err("Blocked by Content Security Policy".into()), None, out);
            return;
        }
        // Keep subframe cookie semantics on a broker-supplied redirect too.
        request.dest = frame_destination(&page.doc, node, true);
        if redirected {
            request.initiator = Url::parse_absolute(&origin_of(page)).filter(Url::is_http);
        }
        self.discard_frame_document(page, i);
        let frame = &mut page.frames.children[i];
        let id = frame.id;
        frame.remote = Some(Box::new(RemoteNavigation {
            serial: new_frame_id(), request: Arc::new(request), placement_only: false,
            frame_policy, loaded_document: None, forms_disabled,
            scripts_disabled: sandbox.scripts_disabled,
            origin_sandboxed: sandbox.opaque,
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

    pub(super) fn discard_frame_document(&self, page: &mut Page, i: usize) {
        let frame = &mut page.frames.children[i];
        let id = frame.id;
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

    fn collect_root_frames(&self, compositor: bool) -> Vec<RemoteFrame> {
        let mut frames = Vec::new();
        self.collect_remote_frames(&mut frames, (0.0, 0.0), None, true, compositor);
        frames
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
                    remote.request = Arc::new(placement);
                }
                remote.placement_only = true;
                return true;
            }
            if frame.page.as_mut().is_some_and(|page| page.release_remote_request(id, navigation)) {
                return true;
            }
        }
        false
    }

    fn collect_remote_frames(&self, out: &mut Vec<RemoteFrame>, origin: (f32, f32), inherited: Option<(Rect, RemoteAnchor)>, interactive: bool, compositor: bool) {
        for frame in &self.frames.children {
            if !self.doc.is_connected(frame.node) { continue; }
            if frame.remote.is_none() && frame.page.as_ref().is_none_or(|p| p.frames.children.is_empty()) {
                continue;
            }
            let (rect, clip, accepts_input, anchor) = self.remote_box(frame, compositor).unwrap_or_default();
            // A fixed box in a local child ignores just that child's scroll.
            // Its host still determines how it moves with the root document.
            let offset = if inherited.is_some() && anchor != RemoteAnchor::Viewport {
                (origin.0 - self.page_scroll.0, origin.1 - self.page_scroll.1)
            } else { origin };
            let rect = rect.translate(offset.0, offset.1);
            let clip = clip.translate(offset.0, offset.1);
            let (clip, anchor) = inherited.map_or((clip, anchor), |(outer, anchor)| (outer.intersect(&clip), anchor));
            let interactive = interactive && accepts_input && !clip.is_empty();
            if let Some(remote) = &frame.remote {
                if frame.pending.is_some() || frame.stale { continue; }
                out.push(RemoteFrame {
                    id: frame.id, navigation: remote.serial, request: Arc::clone(&remote.request),
                    placement_only: remote.placement_only,
                    frame_policy: remote.frame_policy.clone(),
                    rect, clip, anchor, interactive, ancestors: ancestor_origins_of(self),
                    scripts_disabled: remote.scripts_disabled, forms_disabled: remote.forms_disabled, origin_sandboxed: remote.origin_sandboxed,
                });
            } else if let Some(local) = &frame.page {
                // Only the renderer root's scroll is controlled by the
                // compositor. Inner scroll offsets stay in the document.
                local.collect_remote_frames(out, (rect.x, rect.y), Some((clip, anchor)), interactive, false);
            }
        }
    }

    // Follow the same clips and inverse transforms as normal hit testing.
    // The browser currently composites rectangular, unscaled layers only.
    fn remote_box(&self, frame: &ChildFrame, mut compositor: bool) -> Option<(Rect, Rect, bool, RemoteAnchor)> {
        use rabbithole_layout::HitScope;
        let mut rect = self.frame_content_rect(frame.node)?;
        if frame.script_only || self.frame_hidden || rect.is_empty() {
            return Some((rect, Rect::default(), false, RemoteAnchor::Document));
        }
        let hits = &self.display_list.hits;
        let mut node = Some(frame.node);
        while let Some(n) = node {
            if self.styles.get(n).is_some_and(|s| s.opacity < 1.0) {
                return Some((rect, Rect::default(), false, RemoteAnchor::Document));
            }
            node = self.doc.flat_parent(n);
        }
        let hit = hits.entries.iter().rev().find(|e| e.node == frame.node);
        let interactive = hit.is_some() && !self.doc.is_inert(frame.node);
        let Some(entry) = hit.or_else(|| hits.passive_frame(frame.node)) else {
            // Before the marker has been painted there may be no recorded
            // scope yet. Never grant input based on geometry alone.
            let visible = self.styles.get(frame.node).is_some_and(|s| s.visibility == rabbithole_style::Visibility::Visible);
            let (rect, fixed) = self.client_fragment_placement(frame.node, rect);
            let anchor = if fixed { RemoteAnchor::Viewport } else { RemoteAnchor::Document };
            return Some((rect, if visible { rect } else { Rect::default() }, false, anchor));
        };
        let mut clip = rect.intersect(&entry.rect);
        let mut scope = entry.scope;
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
                            return Some((rect, clip, interactive, RemoteAnchor::Sticky(anchor)));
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
                HitScope::Transform(_) | HitScope::Shape(_) => return Some((rect, Rect::default(), false, RemoteAnchor::Document)),
                HitScope::Fixed => return Some((rect, clip, interactive, RemoteAnchor::Viewport)),
            }
            scope = item.parent;
        }
        Some((rect, clip, interactive, RemoteAnchor::Document))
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

impl Engine {
    pub(super) fn route_remote_message(&self, page: &Page, message: &FrameMessage) -> bool {
        let Some(state) = &self.frame_isolation else { return false };
        let (id, navigation) = if self.remote_parent_id(page.frame_id) == Some(message.to) {
            if message.from != page.frame_id { return true; }
            (0, 0)
        } else if let Some((owner, remote)) = page.remote_owner(message.to) {
            if owner != message.from { return true; }
            (message.to, remote.serial)
        } else {
            return false;
        };
        let target_origin = match message.target_origin.as_str() {
            "*" | "/" => message.target_origin.clone(),
            value => {
                let Some(url) = Url::parse_absolute(value).filter(Url::is_http) else { return true };
                url.origin()
            }
        };
        let mut queue = state.messages.borrow_mut();
        if queue.len() < 64 && message.data.len() <= 256 * 1024 && message.target_origin.len() <= 4096 {
            queue.push(RemoteMessage {
                id, navigation, data: message.data.clone(), target_origin,
            });
        }
        true
    }

    pub fn take_remote_messages(&self) -> Vec<RemoteMessage> {
        self.frame_isolation.as_ref().map(|state| state.messages.take()).unwrap_or_default()
    }

    /// The browser supplies the committed sender origin. Recheck the
    /// receiver and targetOrigin after any pending navigation here.
    pub fn deliver_remote_message(&self, page: &mut Page, message: RemoteMessage, origin: String) -> ScriptOutcome {
        if message.data.len() > 256 * 1024 || message.target_origin.len() > 4096
            || (origin != "null" && !Url::parse_absolute(&origin).is_some_and(|url| url.is_http() && url.origin() == origin)) {
            return ScriptOutcome::default();
        }
        let (from, to) = if message.id == 0 && message.navigation == 0 {
            let Some(parent) = self.remote_parent_id(page.frame_id) else { return ScriptOutcome::default() };
            if page.frame_ancestor_origins.first() != Some(&origin) { return ScriptOutcome::default(); }
            (parent, page.frame_id)
        } else {
            let Some((owner, remote)) = page.remote_owner(message.id) else { return ScriptOutcome::default() };
            if remote.serial != message.navigation { return ScriptOutcome::default(); }
            (message.id, owner)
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
            let mut out = if frame.script_only || page.script.host.is_none() { ScriptOutcome::default() }
                else { self.dispatch_event(page, node, "load", EventInit::simple(false, false)) };
            out.relayout = true;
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
