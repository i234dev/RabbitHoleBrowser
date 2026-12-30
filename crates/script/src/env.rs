//! The host environment: what the engine provides to scripts (DOM access,
//! layout queries, networking, storage, navigation, UI prompts).

use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::Rect;
use rabbithole_net::wake::NetworkSignal;
use rabbithole_net::{Request, Response, Url};
use rabbithole_style::ComputedStyle;
use std::cell::RefCell;
use std::rc::Rc;

/// An owned value from a form entry list, in the order submitted by the page.
pub enum FormSubmissionValue {
    Text(String),
    File { filename: String, mime: String, bytes: Vec<u8> },
}

/// The box of a pseudo-element: its border rectangle in document coordinates
/// and its used margins and paddings (top, right, bottom, left).
#[derive(Clone, Copy, Debug)]
pub struct PseudoBox {
    pub rect: Rect,
    pub margin: [f32; 4],
    pub padding: [f32; 4],
}

/// How a script-driven scroll moves (CSSOM View `ScrollBehavior`): `Instant`
/// jumps, `Smooth` animates, `Auto` follows the `scroll-behavior` property of
/// the scrolling box. Scripts set it around the scroll calls they make; the
/// host treats scrolls as `Instant` otherwise.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum ScrollBehavior {
    #[default]
    Instant,
    Auto,
    Smooth,
}

/// A `window.open() call served by an auxiliary browsing context.
#[derive(Debug, Clone)]
pub struct AuxWindowOpen {
    /// The resolved URL, or None to leave the initial about:blank document.
    pub url: Option<Url>,
    /// The browsing context name (never empty; `_blank` creates a new one).
    pub name: String,
    pub noopener: bool,
    pub noreferrer: bool,
    /// The policy of the link that asked, over the document's.
    pub referrer_policy: Option<rabbithole_net::ReferrerPolicy>,
    /// Size, position and toolbar visibility from the window features.
    pub geometry: crate::windows::PopupGeometry,
}

/// Services the embedding engine offers to the bindings. One instance is
/// passed into every `ScriptHost` entry point.
/// Sandboxing flags a document can carry (HTML "sandboxing flag set").
pub const SANDBOX_NO_POPUPS: u32 = 1;
pub const SANDBOX_NO_MODALS: u32 = 2;
/// Set when the top may not be navigated even with transient activation.
pub const SANDBOX_NO_TOP_NAVIGATION: u32 = 4;
pub const SANDBOX_NO_DOWNLOADS: u32 = 8;
/// Popups opened by the document keep its sandbox (no allow-popups-to-escape-sandbox).
pub const SANDBOX_KEEP_IN_POPUPS: u32 = 16;
/// The top may not be navigated without transient activation.
pub const SANDBOX_NO_TOP_NAVIGATION_UNACTIVATED: u32 = 32;
/// No links to other programs (none of allow-popups, allow-top-navigation and
/// allow-top-navigation-to-custom-protocols).
pub const SANDBOX_NO_CUSTOM_PROTOCOLS: u32 = 64;

/// What script may see of a linked stylesheet.
#[derive(Debug, Clone)]
pub enum LinkedSheet {
    /// The text its CSSOM rules come from.
    Text(std::sync::Arc<str>),
    /// Loaded, but the document may not read its rules.
    NotReadable,
    /// Not fetched (yet), or refused.
    NotLoaded,
}

pub trait HostEnv {
    fn indexed_db_registry(&self) -> Option<crate::IndexedDbRegistry> { None }
    /// Reserved client supplied when committing a service-worker navigation.
    fn service_worker_client(&self) -> Option<crate::ServiceWorkerClient> { None }
    /// In-memory registrations shared by this browser engine across pages.
    fn service_worker_registry(&self) -> Option<crate::ServiceWorkerRegistry> { None }
    /// Set only while constructing a service worker's isolated realm.
    fn service_worker_scope(&self) -> Option<crate::ServiceWorkerScope> { None }
    fn doc(&mut self) -> &mut Document;
    fn document_url(&self) -> Url;
    fn referrer_policy(&self) -> rabbithole_net::ReferrerPolicy { Default::default() }
    /// A fragment navigation arrived: its element becomes `:target` and is
    /// scrolled to.
    fn indicate_fragment(&mut self, _fragment: &str) {}
    /// `document.referrer` of this document.
    fn document_referrer(&self) -> String { String::new() }
    /// `document.referrer` of the document in frame `id`.
    fn frame_referrer(&mut self, _id: u64) -> Option<String> { None }
    /// The document response's Content-Security-Policy header values
    /// (`true`: report-only).
    fn csp_headers(&self) -> Vec<(String, bool)> { Vec::new() }
    /// The document response's `Reporting-Endpoints` (name, absolute URL).
    fn reporting_endpoints(&self) -> Vec<(String, String)> { Vec::new() }
    /// The document can finish loading before its first script realm exists.
    fn document_is_complete(&self) -> bool { false }
    /// Parsing finished while a child still delays the load event.
    fn document_is_interactive(&self) -> bool { false }
    /// Effective origin, including inheritance by an initial about:blank.
    fn security_origin(&self) -> String { self.document_url().origin() }
    /// The sheet of the stylesheet `<link>` element `node`, of this document
    /// or of the scriptable frame `frame`, as script may see it.
    fn linked_sheet(&mut self, _frame: Option<u64>, _node: NodeId) -> LinkedSheet { LinkedSheet::NotLoaded }
    /// The sheet at `url` that the sheet of element `node` imports. Asked on
    /// every access: rules read before stay closed once the sheet was fetched
    /// again and a redirect took it to another origin.
    fn imported_sheet(&mut self, _frame: Option<u64>, _node: NodeId, _url: &str, _modifiers: &rabbithole_css::UrlModifiers, _source: &str) -> LinkedSheet {
        LinkedSheet::NotLoaded
    }
    /// The document has an opaque origin because a sandbox without
    /// `allow-same-origin` applies: no storage, cookies or `document.domain`.
    fn opaque_origin(&self) -> bool { false }
    /// The document's sandbox lets none of its own script run.
    fn author_scripts_disabled(&self) -> bool { false }
    /// The document has no `localStorage` or `sessionStorage` area.
    fn storage_denied(&self) -> bool { self.opaque_origin() }
    /// The origin as the embedder tells origins apart: unlike
    /// [`HostEnv::security_origin`], two opaque origins may differ.
    fn origin_identity(&self) -> String { self.security_origin() }
    /// The fetcher for a service worker's own requests: what it fetches is
    /// made for the worker, not for this document, and listed in no
    /// document's resource timing. None: an environment with no network of
    /// its own to offer.
    fn detached_fetcher(&mut self) -> Option<rabbithole_net::Fetcher> { None }
    /// The fetcher for a request this document makes now and whoever is
    /// running later may send (a service worker letting it through): `req`
    /// is stamped as this document's, and its timing goes to this document.
    fn request_fetcher(&mut self, _req: &mut Request) -> Option<rabbithole_net::Fetcher> { None }
    /// Frame `id` exists with a document this realm may not access.
    fn frame_cross_origin(&mut self, _id: u64) -> bool { false }
    /// Is this the document of a frame whose top-level document, in whatever
    /// process, is of another origin?
    fn cross_origin_to_top(&self) -> bool { false }
    /// Restrictions of the embedding `sandbox` attribute (`SANDBOX_*` bits).
    fn sandbox_flags(&self) -> u32 { 0 }
    /// Whether a sandbox applies to the document, whatever it allows.
    fn sandboxed(&self) -> bool { false }
    /// Whether the document has transient user activation.
    fn has_transient_activation(&self) -> bool { false }
    /// Top-level context owned by the embedder; absent in workers/headless hosts.
    fn window_context(&self) -> Option<crate::WindowContext> { None }
    fn base_url(&self) -> Url;
    /// DOM or style changed: the engine should restyle + relayout lazily.
    fn mark_dom_dirty(&mut self);
    /// Retire the browsing contexts removed by a completed DOM operation.
    fn retire_detached_frames(&mut self, _owner_frame: Option<u64>) {}
    /// Force restyle + layout now (before geometry queries).
    fn ensure_layout(&mut self);
    /// Brings layout up to date and answers a number that changes with the
    /// boxes and styles of this document. `None`: they changed since the
    /// last paint, or it is not known.
    fn rendered_stamp(&mut self) -> Option<u64> {
        None
    }
    /// View transition hook (see `crates/engine/src/view_transition.rs`).
    /// `op` is one of `capture-old`, `capture-new`, `running`, `end` or
    /// `skip`. `Ok(running)` answers `running` (true while the pseudo-element
    /// animations still run) and is false for the other operations;
    /// `Err("InvalidStateError: ...")` makes the transition fail.
    fn view_transition(&mut self, _op: &str) -> Result<bool, String> { Ok(false) }
    /// Record the last remembered sizes of `contain-intrinsic-size: auto`
    /// elements (at each rendering opportunity).
    fn record_remembered_sizes(&mut self) {}
    /// Web fonts (or stylesheets) the embedder is still loading in the
    /// background (`document.fonts.ready` waits for them).
    fn font_loads_pending(&mut self) -> bool {
        false
    }
    /// `document.fonts.load()` asked for these (lower-cased) families:
    /// load their `@font-face` fonts even when no text uses them yet.
    fn load_font_families(&mut self, _families: Vec<String>) {}
    /// The document selection as rendered text (`Selection.toString()`),
    /// when the embedder lays the document out.
    fn selection_text(&mut self) -> Option<String> {
        None
    }
    /// The rendered boxes of a DOM range, in viewport coordinates.
    fn range_client_rects(&mut self, _frame: Option<u64>, _start: rabbithole_dom::BoundaryPoint, _end: rabbithole_dom::BoundaryPoint) -> Vec<Rect> {
        Vec::new()
    }
    /// The caret position (text node, UTF-16 offset) nearest to a viewport
    /// point in laid out text (`caretPositionFromPoint`).
    fn caret_position(&mut self, _x: f32, _y: f32) -> Option<(NodeId, usize)> {
        None
    }
    /// Border box of a node in document coordinates (after `ensure_layout`).
    fn node_rect(&mut self, node: NodeId) -> Option<Rect>;
    /// The `offsetWidth` / `offsetHeight` of a box broken across columns:
    /// the size of the box around its fragments. `None` when unbroken.
    fn node_fragments_size(&mut self, _node: NodeId) -> Option<(f32, f32)> { None }
    /// The used dimensions of an image inside an SVG viewport.
    fn svg_image_size(&mut self, _node: NodeId) -> Option<(f32, f32)> { None }
    /// Query addressable SVG characters in the text layout used for paint.
    fn svg_text_metrics(&mut self, _node: NodeId, _range: std::ops::Range<usize>, _point: Option<rabbithole_gfx::Point>)
        -> Option<rabbithole_gfx::font::SvgTextMetrics> { None }
    /// Nearest rendered SVG viewport in user units, for geometry lengths.
    fn svg_viewport(&mut self, _node: NodeId) -> Option<(f32, f32)> { None }
    /// The box a pseudo-element of a node generates in the current layout.
    fn pseudo_box(&mut self, _node: NodeId, _pseudo: rabbithole_css::PseudoElement) -> Option<PseudoBox> {
        None
    }
    /// Convert a point or quad, or return the corners of all fragments
    /// if no local coordinates are supplied.
    fn geometry(
        &mut self,
        _from: crate::geometry::Node,
        _to: Option<crate::geometry::Node>,
        _points: Option<&[[f64; 2]]>,
    ) -> Result<Vec<[f64; 2]>, crate::geometry::Error> {
        Err(crate::geometry::Error::NoBox)
    }
    /// Includes generated inlines on omitted lines, which have no rectangles.
    fn has_offset_box(&mut self, frame: Option<u64>, node: NodeId) -> bool {
        match frame {
            Some(id) => self.frame_node_rect(id, node).is_some(),
            None => self.node_rect(node).is_some(),
        }
    }
    /// First decorated inline box in untransformed document coordinates.
    fn first_inline_box(&mut self, _node: NodeId) -> Option<Rect> {
        None
    }
    /// Corrections to the layout position for offsetLeft and offsetTop.
    fn offset_adjustment(&mut self, _frame: Option<u64>, _node: NodeId, _parent: Option<NodeId>) -> (f32, f32) {
        (0.0, 0.0)
    }
    /// Pointer coordinates relative to the target's padding edge.
    fn mouse_offset(&mut self, node: NodeId, x: f32, y: f32) -> Option<(f32, f32)> {
        let rect = self.node_rect(node)?;
        let border = self.computed_style(node).map(|style| (style.border_width.left, style.border_width.top)).unwrap_or_default();
        let (sx, sy) = self.scroll();
        Some((x + sx - rect.x - border.0, y + sy - rect.y - border.1))
    }
    /// Is `id` the pointerId of an active pointer (the mouse, or a touch
    /// contact in progress) in this document or a bridged frame?
    fn pointer_active(&mut self, _frame: Option<u64>, id: i32) -> bool { id == 1 }
    /// The mouse's requested capture target in this document or a bridged frame.
    fn pending_pointer_capture(&mut self, _frame: Option<u64>, _id: i32) -> Option<NodeId> { None }
    /// Set a capture target in the document receiving the active press.
    fn set_pointer_capture(&mut self, _frame: Option<u64>, _id: i32, _node: NodeId) {}
    /// Clear a capture request when the caller owns it.
    fn release_pointer_capture(&mut self, _frame: Option<u64>, _id: i32, _node: NodeId) {}
    /// `getClientRects()` boxes of a node (document coordinates): by
    /// default its border box alone.
    fn node_client_rects(&mut self, node: NodeId) -> Vec<Rect> {
        self.node_rect(node).into_iter().collect()
    }
    /// Bounding box of the border box as painted: mapped through the CSS
    /// transforms of the node and its ancestors (`getBoundingClientRect`),
    /// document coordinates.
    fn node_client_rect(&mut self, node: NodeId) -> Option<Rect> {
        self.node_rect(node)
    }
    /// Elements painted at a viewport point, topmost first (the engine's
    /// paint-order hit test). `None` = not supported (geometric fallback).
    fn elements_from_point(&mut self, _x: f32, _y: f32) -> Option<Vec<NodeId>> {
        None
    }
    /// Update the embedder's in-memory editing clipboard.
    fn write_edit_clipboard(&mut self, _text: String, _html: Option<String>) {}
    /// A script copied `text` with the user's activation: the clipboard of
    /// the system takes it too.
    fn copy_to_system(&mut self, _text: &str) {}
    /// The embedder's in-memory editing clipboard: plain text and HTML.
    fn read_edit_clipboard(&mut self) -> Option<(String, Option<String>)> { None }
    fn author_white_space(&mut self, _frame: Option<u64>, _node: NodeId) -> bool { false }
    fn computed_style(&mut self, node: NodeId) -> Option<Rc<ComputedStyle>>;
    /// The current styles of `node` and its flat-tree element ancestors
    /// (root first) when they can be resolved without a style flush; None
    /// when a flush is needed (then use [`HostEnv::computed_style`]).
    fn style_chain_without_flush(&mut self, _node: NodeId) -> Option<Vec<(NodeId, Rc<ComputedStyle>)>> {
        None
    }
    /// The x-height (in px) of the first available font of a node's
    /// computed style (what `1ex` is worth on it).
    fn ex_height(&mut self, _node: NodeId) -> Option<f32> { None }
    /// Final Grid axis metadata after bringing this document's layout up to
    /// date. None for no box, a stacking axis or an unsupported completion.
    fn anchor_style(&mut self, _frame: Option<u64>, _node: NodeId, _pseudo: Option<rabbithole_css::PseudoElement>) -> Option<Rc<ComputedStyle>> { None }
    fn used_grid_tracks(&mut self, _node: NodeId, _rows: bool) -> Option<Rc<rabbithole_style::UsedGridTrackList>> { None }
    /// Used margins and paddings (top, right, bottom, left) of a node's
    /// box after layout, for resolved values of percentages.
    fn used_box_edges(&mut self, _node: NodeId) -> Option<([f32; 4], [f32; 4])> { None }
    /// The space classic scrollbars take (none unless that internal
    /// setting is on): in the element's box as (vertical bar width,
    /// horizontal bar height), and `Document::ROOT` asks the same of the
    /// viewport's.
    fn scrollbar_space(&mut self, _node: NodeId) -> (f32, f32) { (0.0, 0.0) }
    /// Scroll state of an element's box (after layout): (scroll offset,
    /// scroll size). `None` = no box / not supported.
    fn element_scroll(&mut self, _node: NodeId) -> Option<((f32, f32), (f32, f32))> {
        None
    }
    /// Physical padding box and current offset of a scrolling box.
    /// A zero scroll range still counts for scrollIntoView's nearest option.
    fn element_scrollport(&mut self, _node: NodeId) -> Option<(Rect, (f32, f32))> { None }
    /// Whether a rendered region has room to scroll on an input axis.
    fn has_scrollable_region(&mut self, _node: NodeId) -> bool { false }
    /// Offset-only reads need not traverse descendants to measure overflow.
    fn element_scroll_offset(&mut self, node: NodeId) -> Option<(f32, f32)> {
        self.element_scroll(node).map(|(offset, _)| offset)
    }
    /// Scroll an element's scroll container (clamped). Returns whether it moved.
    fn set_element_scroll(&mut self, _node: NodeId, _x: f32, _y: f32) -> bool {
        false
    }
    /// Scrollable size of the document (the root scroller's
    /// scrollWidth / scrollHeight: at least the viewport).
    fn document_scroll_size(&mut self) -> Option<(f32, f32)> {
        None
    }
    fn viewport(&self) -> (f32, f32);
    /// The viewport, after bringing a frame's size up to date with its
    /// owner's layout (a script reading it must see a resize its owner just
    /// made).
    fn fresh_viewport(&mut self) -> (f32, f32) {
        self.viewport()
    }
    /// Device pixels per CSS pixel (`window.devicePixelRatio`, the
    /// `resolution` media feature).
    fn device_pixel_ratio(&self) -> f32 {
        1.0
    }
    /// The document's color scheme (`prefers-color-scheme`).
    fn color_scheme(&self) -> rabbithole_css::media::ColorScheme {
        Default::default()
    }
    /// The whole display in CSS pixels (`screen.width` and friends), when
    /// the embedder knows it; `None` = the viewport stands for the screen.
    fn screen_size(&self) -> Option<(f32, f32)> {
        None
    }
    /// `history.scrollRestoration` is `manual`: the embedder leaves the scroll
    /// alone when it comes back to this document.
    fn manual_scroll_restoration(&self) -> bool {
        false
    }
    fn set_manual_scroll_restoration(&mut self, _manual: bool) {}
    /// `innerWidth` and `innerHeight`, not rounded.
    fn inner_size(&mut self) -> (f32, f32) {
        self.fresh_viewport()
    }
    /// How much larger than one of the screen a CSS pixel is because the page
    /// asked for a narrow layout: a part of `visualViewport.scale`.
    fn layout_zoom(&self) -> f32 {
        1.0
    }
    /// The visual viewport of a pinch zoom: its scale and its offset inside
    /// the layout viewport. Only the top document's ever differs from this.
    fn visual_viewport(&self) -> (f32, f32, f32) {
        (1.0, 0.0, 0.0)
    }
    /// The screen shall show the document from (`x`, `y`) on: a zoomed page
    /// moves its visual viewport over the layout viewport first. Returns
    /// where the page itself has to scroll for the rest.
    fn show_from(&mut self, x: f32, y: f32) -> (f32, f32) {
        (x, y)
    }
    fn scroll(&self) -> (f32, f32);
    /// The scroll position after bringing layout up to date, with the
    /// scroll anchoring adjustment it makes (what `scrollTop` and
    /// `scrollY` report).
    /// A relative scroll (`scrollBy`) is starting / ending: snapping keeps
    /// its direction.
    fn set_scroll_relative(&mut self, _by: bool) {}
    fn scroll_settled(&mut self) -> (f32, f32) {
        self.scroll()
    }
    fn set_scroll(&mut self, x: f32, y: f32);
    /// Smooth scrolls, for the promises of the scroll methods: a mark before
    /// a call, the scrolls it started, and whether one ended interrupted
    /// (`None` while it runs).
    fn scroll_mark(&mut self) -> u64 {
        0
    }
    fn scrolls_since(&self, _mark: u64) -> Vec<u64> {
        Vec::new()
    }
    fn scroll_outcome(&self, _serial: u64) -> Option<bool> {
        Some(false)
    }
    /// The behavior of the scrolls the script makes next (`set_scroll`,
    /// `set_element_scroll`) until it is set back to `Instant`.
    fn set_scroll_behavior(&mut self, _b: ScrollBehavior) {}
    /// A script call that scrolls several boxes in turn (`scrollIntoView`)
    /// starts (`true`) / ends (`false`): smooth scrolls are laid out at their
    /// destination meanwhile, so the later boxes are scrolled by where the
    /// earlier ones end up, and they start moving at the end.
    fn scroll_preview(&mut self, _on: bool) {}
    /// Rendered text is about to be read: decide what is skipped first.
    fn settle_content_relevancy(&mut self) {}
    /// `scrollIntoView()` has brought `node` into view (the scroll
    /// positions are the eventual ones).
    fn scrolled_into_view(&mut self, _node: NodeId) {}
    /// Synchronous resource fetch (same cookie jar / caches as the page).
    fn fetch(&mut self, req: Request) -> Result<Response, String>;
    /// [`Self::fetch`] as the environment that made this one: HTML has the
    /// static imports of a worker's own module script fetched for the
    /// document or worker creating it, whatever the worker's origin.
    fn fetch_as_creator(&mut self, req: Request) -> Result<Response, String> {
        self.fetch(req)
    }
    /// [`Self::fetch_background`], as [`Self::fetch_as_creator`].
    fn fetch_background_as_creator(&mut self, req: Request) -> Option<std::sync::mpsc::Receiver<Result<Response, String>>> {
        self.fetch_background(req)
    }
    /// Start a fetch on a background thread; the result arrives on the
    /// returned channel. `None` (the default) means "not supported": the
    /// caller falls back to the synchronous `fetch`.
    fn fetch_background(&mut self, _req: Request) -> Option<std::sync::mpsc::Receiver<Result<Response, String>>> {
        None
    }
    /// XHR timestamps completion on the network worker, so a busy script
    /// does not turn an already completed response into a timeout.
    fn fetch_background_xhr(&mut self, _req: Request) -> Option<std::sync::mpsc::Receiver<(std::time::Instant, Result<Response, String>)>> {
        None
    }
    /// Fetch API request yielding response metadata before its body.
    fn fetch_background_stream(&mut self, _req: Request) -> Option<std::sync::mpsc::Receiver<Result<rabbithole_net::fetch::ApiStreamResponse, rabbithole_net::fetch::FetchError>>> {
        None
    }
    /// Who this environment's requests are made for.
    fn client(&mut self) -> rabbithole_net::Initiator {
        rabbithole_net::Initiator::of(&self.document_url())
    }
    /// Open a WebSocket (`new WebSocket(url, protocols)`); the bindings
    /// poll it from the event loop. `None` (default) = unsupported.
    fn open_websocket(&mut self, _url: Url, _protocols: Vec<String>) -> Option<Result<rabbithole_net::WebSocket, String>> {
        None
    }
    /// Open an EventSource (`new EventSource(url, {withCredentials})`);
    /// polled like WebSockets. `None` (default) = unsupported.
    fn open_event_source(&mut self, _url: Url, _with_credentials: bool) -> Option<Result<rabbithole_net::EventSource, String>> {
        None
    }
    /// [`HostEnv::open_websocket`] for a client other than the document.
    fn open_websocket_for(&mut self, _url: Url, _protocols: Vec<String>, _client: &rabbithole_net::Initiator) -> Option<Result<rabbithole_net::WebSocket, String>> {
        None
    }
    /// [`HostEnv::open_event_source`] for a client other than the document.
    fn open_event_source_for(&mut self, _url: Url, _with_credentials: bool, _client: &rabbithole_net::Initiator) -> Option<Result<rabbithole_net::EventSource, String>> {
        None
    }
    /// The page's fetcher for media resources (range requests with the
    /// page's cookies). `None` = an isolated fetcher.
    fn media_fetcher(&mut self) -> Option<rabbithole_net::Fetcher> {
        None
    }
    /// Told of every result that arrives on the channels this environment
    /// hands out. None: they are polled.
    fn network_signal(&self) -> Option<NetworkSignal> {
        None
    }
    /// The document has (or, with 0, no longer has) transient user
    /// activation for `remaining_ms` more milliseconds. Navigations it
    /// starts meanwhile follow a user gesture (`Sec-Fetch-User`).
    fn set_user_activation(&mut self, _remaining_ms: f64) {}
    /// A permitted same-origin HTTP download initiated by a hyperlink.
    fn download_link(&mut self, _url: Url, _policy: rabbithole_net::ReferrerPolicy) {}
    /// Whether this document may not navigate to `url` because it is a local
    /// resource (the embedder reports it in the console).
    fn refuses_local(&mut self, _url: &Url) -> bool { false }
    fn navigate(&mut self, url: Url, replace: bool);
    /// `navigate` for a link a script clicked, which may have its own
    /// referrer policy.
    fn navigate_link(&mut self, url: Url, replace: bool, _policy: Option<rabbithole_net::ReferrerPolicy>) { self.navigate(url, replace) }
    fn reload_document(&mut self, url: Url) { self.navigate(url, true); }
    fn history_url_changed(&mut self, _url: &str) {}
    /// Update the fully active document's URL after a cross-document
    /// `document.open()`, without requesting a navigation.
    fn document_open_url_changed(&mut self, frame: Option<u64>, url: &Url) -> bool {
        if frame.is_none() && self.has_browsing_context() {
            self.history_url_changed(&url.to_string());
            true
        } else {
            false
        }
    }
    /// Decoded pixels of a loaded image element: (width, height, RGBA).
    /// With `honor_orientation`, an element whose computed
    /// `image-orientation` is `none` gives its pixels as stored, without
    /// the EXIF orientation.
    fn image_pixels(&mut self, _node: NodeId, _honor_orientation: bool) -> Option<(u32, u32, Vec<u8>)> {
        None
    }
    /// HTML "origin-clean": whether the pixels [`HostEnv::image_pixels`]
    /// gives for `node` may be read back by the document. `credentials` is
    /// the element's CORS setting (`None` without `crossorigin`).
    fn image_readable(&mut self, _node: NodeId, _credentials: Option<bool>, _video: Option<bool>) -> bool {
        false
    }
    /// The decoded source together with its intrinsic dimensions. A host
    /// that only supplies pixels has one pixel per source coordinate.
    fn canvas_image(&mut self, node: NodeId, honor_orientation: bool) -> Option<std::sync::Arc<rabbithole_gfx::Image>> {
        let (w, h, rgba) = self.image_pixels(node, honor_orientation)?;
        Some(std::sync::Arc::new(rabbithole_gfx::Image::new(w, h, rgba)))
    }
    /// A canvas bitmap to render for `node` (straight RGBA), or `None`.
    fn set_canvas_image(&mut self, _node: NodeId, _width: u32, _height: u32, _rgba: Option<Vec<u8>>) {}
    fn set_video_image(&mut self, node: NodeId, width: u32, height: u32, rgba: Vec<u8>, _reader: crate::VideoReader) {
        self.set_canvas_image(node, width, height, Some(rgba));
    }
    /// Decoders return immutable pictures. Hosts that need an owned Vec
    /// keep the legacy callback and copy only when another reader exists.
    fn set_shared_video_image(&mut self, node: NodeId, width: u32, height: u32, rgba: std::sync::Arc<Vec<u8>>, reader: crate::VideoReader) {
        let rgba = std::sync::Arc::try_unwrap(rgba).unwrap_or_else(|shared| {
            use rabbithole_media::perf::{add, timer, Counter};
            let _t = timer(Counter::HandoffNs);
            add(Counter::HandoffCopies, 1);
            add(Counter::HandoffBytes, shared.len() as u64);
            shared.as_ref().clone()
        });
        self.set_video_image(node, width, height, rgba, reader);
    }
    fn trace_video_frame(&mut self, _node: NodeId, _timing: crate::FrameTiming) {}
    /// Drop the video frame `node` shows, if it shows one (its poster, if it
    /// has one, shows again).
    fn reset_video_picture(&mut self, _node: NodeId) {}
    /// The embedder composites pictures of this size for the video `node`
    /// itself: the page needs no copy of them.
    /// `reader` is the player the picture comes from: a layer built for
    /// another player (the page swapped the media behind the element) does
    /// not count.
    fn video_layered(&mut self, _node: NodeId, _width: u32, _height: u32, _reader: &crate::VideoReader) -> bool {
        false
    }
    /// The video `node` is within (or near) the area being shown, so its
    /// pictures are worth copying into the page. Far off screen, playback
    /// carries on but pictures are not handed over.
    fn video_near_viewport(&mut self, _node: NodeId) -> bool {
        true
    }
    /// The canvas `node` may show in (or near) the area being shown. False
    /// only when the engine knows no pixel of it can be visible soon: its box
    /// is far outside the viewport or an ancestor's scrollport, it has no box
    /// (display:none), or it is hidden. Any doubt (layout not current, sticky
    /// boxes, frames) answers true.
    fn canvas_near_viewport(&mut self, _node: NodeId) -> bool {
        true
    }
    /// The play button of the blocked video `node` is visible at the viewport
    /// point (`x`, `y`), inside its touch target, with nothing painted over it.
    fn video_button_hit(&mut self, _node: NodeId, _x: f32, _y: f32) -> bool {
        false
    }
    /// The play button of the blocked video `node` was painted.
    fn video_button_drawn(&mut self, _node: NodeId) -> bool {
        true
    }
    /// Render 2D surface `surface` (`width`×`height`) for `node`; the
    /// embedder takes its pixels when it shows them
    /// ([`ScriptHost::canvas_pixels`]). False: not supported (the caller
    /// hands over the pixels with `set_canvas_image`).
    fn set_canvas_surface(&mut self, _node: NodeId, _surface: u32, _width: u32, _height: u32) -> bool {
        false
    }
    /// The engine's fonts (canvas text); `None` = bundled fonts.
    fn font_context(&mut self) -> Option<std::rc::Rc<rabbithole_gfx::FontContext>> {
        None
    }
    /// `document.cookie` getter, for the document's present address `url`.
    fn cookies(&mut self, url: &Url) -> String;
    /// `document.cookie` setter (one `Set-Cookie`-like string).
    fn set_cookie(&mut self, url: &Url, value: &str);
    fn storage_get(&mut self, local: bool, key: &str) -> Option<String>;
    /// `None` removes the key.
    fn storage_set(&mut self, local: bool, key: &str, value: Option<&str>);
    fn storage_keys(&mut self, local: bool) -> Vec<String>;
    /// Bytes used and local-storage quota for a serialized origin.
    fn local_storage_estimate(&mut self, _origin: &str) -> (usize, usize) {
        let usage = self.storage_keys(true).into_iter().map(|key| {
            let value = self.storage_get(true, &key).unwrap_or_default();
            (key.encode_utf16().count() + value.encode_utf16().count()) * 2
        }).sum();
        (usage, 10 * 1024 * 1024)
    }
    /// Whether storing `value` under `key` would exceed the area's quota.
    fn storage_exceeds_quota(&mut self, _local: bool, _key: &str, _value: &str) -> bool {
        false
    }
    /// `clear()`: remove every key (one `storage` event for the change).
    fn storage_clear(&mut self, local: bool) {
        for k in self.storage_keys(local) {
            self.storage_set(local, &k, None);
        }
    }
    fn log(&mut self, level: &str, msg: &str);
    /// Log an uncaught exception of a muted script: only the console gets
    /// its text, not whoever this environment tells about errors.
    fn log_muted_error(&mut self, msg: &str) { self.log("error", msg); }
    fn alert(&mut self, msg: &str);
    fn confirm(&mut self, msg: &str) -> bool;
    fn prompt(&mut self, msg: &str, default: &str) -> Option<String>;
    fn user_agent(&self) -> String;
    /// The `Accept-Language` value the page's requests carry; the source of
    /// `navigator.language` and `navigator.languages`, which must agree
    /// with what the server was told (pages hydrate server markup chosen
    /// by that header against what these report).
    fn accept_language(&self) -> String {
        "en-US,en;q=0.9".to_string()
    }
    fn title_changed(&mut self, title: &str);
    /// Monotonic milliseconds (for `performance.now()` and timers).
    fn now_ms(&self) -> f64;
    /// Fill `buf` with cryptographically secure random bytes. Discard its
    /// contents on error, since the source may have written a partial result.
    fn random_bytes(&mut self, buf: &mut [u8]) -> std::io::Result<()>;
    /// `window.open` / `target=_blank`.
    fn open_window(&mut self, url: Url, noreferrer: bool);
    /// Interaction state visible to DOM selector queries in an active document.
    fn selector_state(&mut self, _frame: Option<u64>) -> rabbithole_css::MatchState {
        rabbithole_css::MatchState::default()
    }

    /// The live focus from the embedder, when it tracks the focus chain.
    /// `Some(None)` reports an active document with no focused element.
    fn focused_node(&mut self, _frame: Option<u64>) -> Option<Option<NodeId>> {
        None
    }
    fn focus_node(&mut self, node: Option<NodeId>);
    fn focused_context(&self, _frame: Option<u64>) -> Option<u64> { None }
    /// The focus leaves `node`: the word composed there, if any.
    fn take_composition(&mut self, _node: NodeId) -> Option<String> { None }
    fn local_focused_node(&mut self) -> Option<NodeId> {
        self.focused_node(None).flatten()
    }
    fn select_focus_context(&mut self, _selected: bool) {}
    fn is_active_focus_document(&mut self, _serial: u64, _document: &rabbithole_dom::DocumentWeak) -> bool { false }
    fn focus_is_in_descendant(&self) -> bool { false }
    fn document_has_focus(&self, _frame: Option<u64>) -> bool {
        self.has_browsing_context()
    }
    fn update_focus(&mut self, node: Option<NodeId>, _update: crate::focus::FocusUpdate) {
        self.focus_node(node);
    }
    /// Submit a form (build the request and navigate); `submitter` is the
    /// button used, if any.
    fn submit_form(&mut self, form: NodeId, submitter: Option<NodeId>);
    /// The address the submission would go to, for `form-action`.
    fn submission_url(&mut self, _form: NodeId, _submitter: Option<NodeId>, _entries: Option<&[(String, FormSubmissionValue)]>) -> Option<Url> {
        None
    }
    /// Submit the entry list after a `formdata` handler has changed it.
    fn submit_form_entries(&mut self, form: NodeId, submitter: Option<NodeId>, _entries: &[(String, FormSubmissionValue)]) {
        self.submit_form(form, submitter);
    }
    /// A script set an image element's `src`/`srcset`. Return true when the
    /// engine loads it and fires `load`/`error` itself (the default fakes a
    /// `load` event).
    fn image_src_changed(&mut self, _node: NodeId) -> bool {
        false
    }
    /// `img.decode()` asks for the image now: the engine starts a load it
    /// deferred because the element is far from the viewport.
    fn image_load_now(&mut self, _node: NodeId) {}
    /// (naturalWidth, naturalHeight, complete, currentSrc) of an image
    /// element, when the engine tracks it.
    fn image_state(&mut self, _node: NodeId) -> Option<(u32, u32, bool, String)> {
        None
    }

    // ------------------------------------------------ nested browsing contexts
    // Frames are identified by engine-wide ids; the defaults describe a
    // single top-level window with no frames.

    /// Id of this document's frame.
    fn frame_id(&self) -> u64 {
        0
    }
    /// Does this document still have its browsing context? (False once
    /// its frame element left the parent's document.)
    fn has_browsing_context(&self) -> bool {
        true
    }
    /// The quota pool this document's fetchLater() requests count against
    /// (the id of the top-level frame when this document is same-origin with
    /// it, else this document's own frame id) and the pool's total quota.
    fn deferred_fetch_pool(&self) -> (u64, usize) {
        (self.frame_id(), crate::deferred::TOP_LEVEL_QUOTA)
    }
    /// Parent frame of frame `id` (None for a top-level window).
    fn frame_parent(&self, _id: u64) -> Option<u64> {
        None
    }
    /// Child frames of frame `id`, in document order.
    fn frame_children(&self, _id: u64) -> Vec<u64> {
        Vec::new()
    }
    /// Does frame `id` still exist (`closed` is its negation)?
    /// Whether frame `id`'s document is fully active as far as this
    /// document can tell (its frame element, and theirs up to here, are
    /// still connected).
    fn frame_fully_active(&self, _id: u64) -> bool {
        true
    }
    /// Navigation of a direct isolated child. Used only to discard obsolete
    /// port forwarding state in the owning window.
    fn frame_remote_navigation(&self, _id: u64) -> Option<u64> {
        None
    }
    fn frame_exists(&self, id: u64) -> bool {
        id == self.frame_id()
    }
    /// Identity of a fully active same-origin frame's current script scope.
    /// The id alone is insufficient because it survives navigation.
    fn active_frame_task_scope(&self, _id: u64) -> Option<std::rc::Weak<()>> {
        None
    }
    /// URL of the document in frame `id`.
    fn frame_url(&self, _id: u64) -> Option<String> {
        None
    }
    /// Navigate frame `id` (`frame.location = url`, or a link naming it
    /// with `link_policy`; None is the document's policy).
    fn navigate_frame(&mut self, _id: u64, _url: &str, _link_policy: Option<rabbithole_net::ReferrerPolicy>) {}
    /// Reload the active document of frame `id`.
    fn reload_frame(&mut self, id: u64, url: &str) { self.navigate_frame(id, url, None); }
    /// The frame an `<iframe>` element of this document hosts.
    fn frame_of_element(&self, _node: NodeId) -> Option<u64> {
        None
    }
    /// A frame element in a same-origin owner document, including a nested
    /// document reached through contentDocument. Existing iframe policies apply.
    fn ensure_frame_in(&mut self, owner: u64, node: NodeId) -> Option<u64> {
        if owner == self.frame_id() { self.ensure_frame(node) } else { None }
    }
    /// The document of frame `id`, when this document may script it (same
    /// origin); scripts here then read and change it directly.
    fn frame_document(&mut self, _id: u64) -> Option<&mut Document> {
        None
    }
    /// The retired DOM while its own unloading script is on the stack.
    /// The arena distinguishes the previous document from a replacement
    /// that has already committed in the same frame.
    fn unloading_frame_document(&mut self, _id: u64, _arena: &crate::AuxiliaryDocument) -> Option<&mut Document> {
        None
    }
    /// One incarnation of a same-origin frame's document for bridged nodes.
    fn frame_document_handle(&mut self, _id: u64) -> Option<crate::FrameDocument> {
        None
    }
    /// Binding retained by a WindowProxy for its latest committed document.
    fn frame_proxy_document(&mut self, _id: u64) -> Option<std::rc::Rc<crate::FrameProxyDocument>> {
        None
    }
    /// Origin eligible to read a document through a retained WindowProxy.
    fn frame_proxy_access_origin(&self) -> Option<String> {
        None
    }
    /// For a frame (any origin): the part of its viewport that shows through
    /// its ancestor frames' viewports, as `[left, top, right, bottom]` in this
    /// frame's coordinates (possibly empty), then the frame origin in the
    /// top-level viewport (x, y) and that viewport's size (w, h). `None` for
    /// a top-level document. Cross-origin frames cannot see their owner, yet
    /// an IntersectionObserver there still observes against the top viewport.
    fn frame_visible_in_top(&mut self) -> Option<[f32; 8]> {
        None
    }
    /// `window.frameElement`: (parent frame id, the hosting `<iframe>` in
    /// the parent's document) when this document is a same-origin frame.
    fn frame_element(&mut self) -> Option<(u64, NodeId)> {
        None
    }
    /// Is the "fullscreen" permissions-policy feature enabled in this
    /// document (default allowlist `'self'`)? Top-level documents: yes.
    /// Is the permissions-policy `feature` enabled in this document: allowed by
    /// every ancestor's `Permissions-Policy` header and the `allow` attribute of
    /// each container, else by the feature's default allowlist (`'self'` when
    /// `default_self`, `*` otherwise)?
    fn permissions_policy_allows(&mut self, _feature: &str, _default_self: bool) -> bool {
        true
    }
    fn fullscreen_allowed(&mut self) -> bool {
        true
    }
    /// Computed value of custom property `name` (`--*`) on an element of
    /// this document. None: not set (or unsupported).
    fn computed_custom_property(&mut self, _node: NodeId, _pseudo: Option<rabbithole_css::PseudoElement>, _name: &str) -> Option<Vec<rabbithole_css::Token>> {
        None
    }
    fn computed_custom_property_names(&mut self, _node: NodeId, _pseudo: Option<rabbithole_css::PseudoElement>) -> Vec<Rc<str>> {
        Vec::new()
    }
    fn computed_pseudo_style(&mut self, _node: NodeId, _pseudo: rabbithole_css::PseudoElement) -> Option<Rc<ComputedStyle>> {
        None
    }
    /// Computed style of a node of a same-origin frame's document.
    fn frame_computed_style(&mut self, _id: u64, _node: NodeId) -> Option<Rc<ComputedStyle>> {
        None
    }
    /// Computed custom property of a node or pseudo-element in a same-origin frame.
    fn frame_computed_custom_property(
        &mut self,
        _id: u64,
        _node: NodeId,
        _pseudo: Option<rabbithole_css::PseudoElement>,
        _name: &str,
    ) -> Option<Vec<rabbithole_css::Token>> {
        None
    }
    /// Viewport of a same-origin frame, in CSS pixels.
    fn frame_viewport(&mut self, _id: u64) -> Option<(f32, f32)> { None }
    /// As used_grid_tracks, in the identified same-origin document.
    fn frame_used_grid_tracks(&mut self, _id: u64, _node: NodeId, _rows: bool) -> Option<Rc<rabbithole_style::UsedGridTrackList>> { None }
    /// Border box of a node of a same-origin frame's document (frame
    /// coordinates), after bringing the frame's layout up to date.
    fn frame_node_rect(&mut self, _id: u64, _node: NodeId) -> Option<Rect> {
        None
    }
    /// The painted border box in the same-origin frame's viewport.
    fn frame_node_client_rect(&mut self, id: u64, node: NodeId) -> Option<Rect> {
        self.frame_node_rect(id, node)
    }
    /// The painted client fragments in the same-origin frame's viewport.
    fn frame_node_client_rects(&mut self, id: u64, node: NodeId) -> Vec<Rect> {
        self.frame_node_client_rect(id, node).into_iter().collect()
    }
    /// The frame an `<iframe>` element hosts, creating its initial
    /// `about:blank` document right away when it has none yet (as browsers
    /// do on insertion).
    fn ensure_frame(&mut self, node: NodeId) -> Option<u64> {
        self.frame_of_element(node)
    }
    /// Initial `window.name` (the `name` attribute of the hosting iframe).
    fn frame_name(&self) -> Option<String> {
        None
    }
    /// The child frame of frame `id` named `name` (named access:
    /// `window.frames[name]`, `parent[name]`).
    fn frame_named_child(&self, _id: u64, _name: &str) -> Option<u64> {
        None
    }
    /// The `name` of the iframe hosting frame `id`.
    fn frame_name_of(&self, _id: u64) -> Option<String> {
        None
    }
    /// The frame a navigation or `window.open()` target `name` selects: a
    /// named child frame of this document, else an open auxiliary context.
    fn frame_named_target(&self, name: &str) -> Option<u64> {
        self.frame_named_child(self.frame_id(), name)
    }
    /// Create an auxiliary browsing context (a popup) for `window.open()`
    /// when the embedder keeps it in this agent (see [`AuxWindowOpen`]).
    /// None leaves the window to [`HostEnv::open_window`].
    fn open_aux_window(&mut self, _request: AuxWindowOpen) -> Option<u64> {
        None
    }
    /// Whether frame `id` is an auxiliary browsing context (its own
    /// top-level context, however the embedder stores it).
    fn frame_is_aux(&self, _id: u64) -> bool {
        false
    }
    /// The opener of auxiliary context `id`, while it is open and not disowned.
    fn frame_opener(&self, _id: u64) -> Option<u64> {
        None
    }
    /// `window.name = name` in auxiliary context `id` (the name outlives
    /// the document and selects the context as a navigation target).
    fn set_aux_window_name(&mut self, _id: u64, _name: &str) {}
    /// Whether the window's toolbars are shown (`locationbar.visible`, ...):
    /// false for a popup.
    fn window_bars_visible(&self) -> bool {
        true
    }
    /// The window's position on the screen (`screenX`, `screenY`).
    fn window_screen_position(&self) -> (i32, i32) {
        (0, 0)
    }
    /// `window.close()` on auxiliary context `id` (a no-op for any other frame).
    fn close_aux_window(&mut self, _id: u64) {}
    /// `window.opener = null` in auxiliary context `id`.
    fn disown_aux_window(&mut self, _id: u64) {}
    /// Queue a `postMessage` to frame `target` (`data` is the serialized
    /// structured clone, `target_origin` as given to `postMessage`).
    fn post_message(&mut self, _target: u64, _data: String, _target_origin: String) {}
    /// Run `call` synchronously in the realm of same-origin frame `id` (a
    /// descendant of this document's frame): scripts of a same-origin
    /// parent dispatch events at the frame's nodes, call its functions
    /// (`iframe.contentWindow.f()`) and so on. None when the frame cannot
    /// be scripted from here.
    fn frame_call(&mut self, _id: u64, _call: crate::FrameCall) -> Option<crate::FrameReply> {
        None
    }
    /// Microtask checkpoint of the frames this realm called into through
    /// [`HostEnv::frame_call`]: same-origin frames share the event loop, so
    /// their microtasks run when this realm's do.
    fn frame_checkpoint(&mut self) {}
    /// Run `f` with the environment of frame `frame` when its document is
    /// still the one of realm `serial` (a realm sharing this agent, see
    /// [`crate::agent`]): a frame above or below this document. Returns
    /// whether `f` ran (false: the frame is gone or holds another
    /// document now).
    fn with_frame_env(&mut self, _frame: u64, _serial: u64, _f: &mut dyn FnMut(&mut dyn HostEnv)) -> bool {
        false
    }
    /// The realm (serial, see `ScriptHost::realm_serial`) of the document
    /// of same-origin frame `id`, created if the document has none yet.
    /// None for a cross-origin or missing frame.
    fn frame_realm(&mut self, _id: u64) -> Option<u64> {
        None
    }
    fn shared_frame_agents(&self) -> bool { false }
    /// This document finished loading again (a script-created parser of
    /// `document.open()` reached the end and the window fired `load`): a
    /// frame's container (`<iframe>`) fires `load` in the parent.
    fn document_load_complete(&mut self) {}
    /// A script-created parser replaces the document's pending load.
    fn document_load_started(&mut self) {}
    /// Take a blank iframe's initial load for synchronous delivery. False
    /// if it was already delivered (e.g. a state-preserving move).
    fn take_initial_frame_load(&mut self, _node: NodeId) -> bool { false }
    /// The script animations' effects changed (Web Animations): the
    /// embedder applies the registry's effects to rendering and computed
    /// styles.
    fn web_animations(&mut self, _registry: &crate::WebAnimations) {}
    /// Style of `node` with the script effects of composite order up to
    /// (and including) `order` applied (`Animation.commitStyles`).
    fn web_animation_style(&mut self, _node: NodeId, _order: u64) -> Option<Rc<ComputedStyle>> { None }
    /// The CSS animations and transitions of the document (after flushing
    /// style), for `getAnimations()`.
    fn css_animations(&mut self) -> Vec<crate::CssAnimationInfo> { Vec::new() }
    /// One CSS animation or transition by id.
    fn css_animation(&mut self, _id: u64) -> Option<crate::CssAnimationInfo> { None }
    /// A script changed a CSS animation's playback: start time (embedder
    /// clock ms), hold time (local ms), playback rate. Both times `None`
    /// cancels it.
    fn set_css_animation(&mut self, _id: u64, _start: Option<f64>, _hold: Option<f64>, _rate: f64) {}
    /// As above, evaluated at the document timeline sample (embedder clock ms).
    fn set_css_animation_at(&mut self, id: u64, start: Option<f64>, hold: Option<f64>, rate: f64, _sample_ms: f64) {
        self.set_css_animation(id, start, hold, rate);
    }
}

type EnvPtr = *mut (dyn HostEnv + 'static);

rabbithole_tls::thread_local! {
    /// Stack of active environments (re-entrant entry points push/pop),
    /// each with the serial of the realm whose document it serves.
    static ENV: RefCell<Vec<(EnvPtr, u64)>> = const { RefCell::new(Vec::new()) };
}

/// RAII guard that makes `env` reachable from native functions for the
/// duration of an entry point.
pub(crate) struct EnvGuard;

impl EnvGuard {
    /// `serial`: the realm (see [`crate::agent`]) whose document `env` is.
    pub(crate) fn enter(env: &mut dyn HostEnv, serial: u64) -> EnvGuard {
        // SAFETY: the pointer is only dereferenced through `with_env` while
        // this guard is alive, i.e. while the `&mut dyn HostEnv` borrow that
        // produced it is still held by the calling entry point. The guard is
        // dropped before that borrow ends, and natives never store the
        // reference. The lifetime is erased only to put it in a thread-local.
        let ptr: EnvPtr = unsafe { std::mem::transmute::<*mut (dyn HostEnv + '_), EnvPtr>(env as *mut dyn HostEnv) };
        ENV.with(|e| e.borrow_mut().push((ptr, serial)));
        EnvGuard
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        ENV.with(|e| {
            e.borrow_mut().pop();
        });
    }
}

/// Run `f` with the environment of the realm whose natives run now.
/// Panics when called outside an entry point (a bindings bug).
///
/// That is the innermost environment, except when a function of another
/// realm of a shared agent is running (see [`crate::agent`]): then the
/// environment of that realm's frame, found on the stack (an entry point
/// of that frame is suspended below) or asked from the engine; a realm
/// whose document is gone gets an environment without a document.
#[inline]
pub(crate) fn with_env<R>(f: impl FnOnce(&mut dyn HostEnv) -> R) -> R {
    let active = crate::agent::active().serial;
    let (ptr, found) = ENV.with(|e| {
        let e = e.borrow();
        let top = *e.last().expect("script host: no active environment");
        if top.1 == active {
            return (top.0, true);
        }
        match e.iter().rev().find(|x| x.1 == active) {
            Some(x) => (x.0, true),
            None => (top.0, false),
        }
    });
    // SAFETY: see `EnvGuard::enter`; the pointer is valid while the guard
    // that pushed it is alive, and we are inside that guard's scope. The
    // stack discipline (push on enter, pop on drop) guarantees the pointers
    // belong to live entry points. Natives run on the same thread and never
    // hold two `&mut` to the env at once because `with_env` closures are
    // not nested across engine calls.
    let env: &mut dyn HostEnv = unsafe { &mut *ptr };
    if found {
        return f(env);
    }
    foreign_env(env, f)
}

/// Is an environment of realm `serial` on the stack?
pub(crate) fn env_on_stack(serial: u64) -> bool {
    ENV.with(|e| e.borrow().iter().rev().any(|x| x.1 == serial))
}

/// Run `f` with the innermost environment, if any.
pub(crate) fn with_top_env<R>(f: impl FnOnce(&mut dyn HostEnv) -> R) -> Option<R> {
    let ptr = ENV.with(|e| e.borrow().last().map(|x| x.0))?;
    // SAFETY: as in `with_env`.
    Some(f(unsafe { &mut *ptr }))
}

/// [`with_env`] for a realm of a shared agent whose environment is not on
/// the stack.
#[cold]
#[inline(never)]
fn foreign_env<R>(outer: &mut dyn HostEnv, f: impl FnOnce(&mut dyn HostEnv) -> R) -> R {
    let active = crate::agent::active();
    let mut f = Some(f);
    let mut out = None;
    let reached = outer.with_frame_env(active.frame, active.serial, &mut |env| {
        let _g = EnvGuard::enter(env, active.serial);
        if let Some(f) = f.take() {
            out = Some(f(env));
        }
    });
    if let (true, Some(out)) = (reached, out) {
        return out;
    }
    let f = f.take().expect("environment callback already ran");
    let retired = crate::agent::retired_document(active);
    let doc = match &retired {
        Some(d) => crate::agent::DetachedDoc::Retired(d.borrow_retired()),
        None => crate::agent::DetachedDoc::Empty(Document::new()),
    };
    let mut detached = crate::agent::DetachedEnv { outer, doc };
    f(&mut detached)
}

pub(crate) fn env_active() -> bool {
    ENV.with(|e| !e.borrow().is_empty())
}
