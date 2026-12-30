//! The engine ties everything together: fetch → parse → style → layout →
//! paint, plus hit testing, scrolling state and text extraction.
//!
//! Loading is split in two stages so a GUI can keep its event loop alive:
//! a [`Loader`] (`Clone + Send`) fetches and decodes every resource on a
//! background thread and yields a [`LoadedPage`] (plain data), and the
//! [`Engine`] turns it into a [`Page`] (styles, layout, display list) on the
//! thread that owns the fonts and paints.

pub mod animations;
pub mod census;
pub mod memreport;
pub mod consent;
mod carousel;
pub mod caret_keys;
mod content_visibility;
mod cosmetic;
pub mod diff;
mod editing;
mod control_input;
pub mod field_menu;
pub mod ime;
mod permissions_policy;
pub mod forms;
mod form_state;
pub use form_state::{bounded_form_state, SavedControl, SavedState, MAX_SAVED_CONTROLS, MAX_SAVED_ENTRY, MAX_SAVED_VALUE};
pub mod frames;
mod geometry;
pub use permissions_policy::{delegated_features, feature_bit, own_features, FeatureSet, FrameContainer, ALL_FEATURES, MAX_ALLOW, MAX_PERMISSIONS_HEADER};
pub use frames::{response_is_opaque, allows_embedded_headers, allows_frame_response, allows_frame_target, remote_frame_color, RemoteAnchor, RemoteMatte, MatteThrough, MatteBuilder, MattePixels, RemoteFrame, RemoteMessage, RemoteSibling, DARK_CANVAS, RemoteUnder, UnderCanvas, UnderItems, UnderPiece, UnderRun, MAX_UNDER_BYTES, MAX_UNDER_FRAMES, MAX_UNDER_PIECES, UNDER_PIECE, MAX_REMOTE_MESSAGE, REMOTE_FRAME_REDIRECT};
mod home;
mod service_worker_navigation;
mod storage_broker;
pub use service_worker_navigation::PendingServiceWorkerNavigation;
pub mod images;
pub mod incremental;
pub mod tiles;
pub mod timelines;
mod deadpage;
mod early;
pub mod keyscroll;
pub mod overlays;
mod snap;
mod sources;
pub mod pointer;
pub mod touch;
pub mod reader;
mod resources;
mod svg_filters;
mod svg_selection;
mod present;
pub mod reftest;
pub mod tile_golden;
pub mod scripting;
pub mod select;
mod textarea;
mod sizes;
mod text;
mod userscroll;
mod view_transition;
mod visual;

pub use select::{SelectStart, TextRun};
pub use visual::{PhoneLayout, PhoneViewport, ScreenAnchor, ZoomLimits};

pub use forms::{ChosenFile, ControlKind};
pub use pointer::{ClickAction, Modifiers};
pub use control_input::ControlKey;
pub use touch::{TouchAction, TouchArea, TouchAreas, TouchPhase, TouchResult, MAX_TOUCH_AREAS};
pub use rabbithole_net::{Body, Request, StreamedResponse};

use rabbithole_css::{parse_media_query, MatchState, PseudoElement, Rule};
use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::{Canvas, Color, FontContext, Image, ImageAccess, Rect};
use rabbithole_layout::{DisplayList, LayoutContext, LayoutTree, ScrollInfo};
use rabbithole_layout::tree::clamp_scroll;
use rabbithole_net::{decode_text, Destination, FetchError, Fetcher, Initiator, LocalFiles, Response, Url};
use rabbithole_style::{FontFace, MediaEnv, StyleOptions, StyledTree, Stylesheet};
use sources::Sources;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

pub use rabbithole_css as css;
pub use rabbithole_dom as dom;
pub use rabbithole_gfx as gfx;
pub use rabbithole_html as html;
pub use rabbithole_layout as layout;
pub use rabbithole_net as net;
pub use rabbithole_style as style;
pub use rabbithole_svg as svg;
pub use rabbithole_script as script;
pub use rabbithole_script::js::realm::LIVE_REALMS;
/// Freeing the JS heaps of replaced pages in slices (see `rabbithole_js::heap`).
pub use rabbithole_script::js::heap::{defer_teardown, take_teardown_stats, teardown_finish, teardown_pending, teardown_step, TeardownStats};
pub use images::{choose_candidate, eval_sizes, media_matches, parse_srcset, select_image, ImageChoice, ImageInfo, SrcCandidate};
pub use rabbithole_script::{IdbChange, IdbChangeReply, IdbStoreUpdate, StorageBroker};
pub use storage_broker::FileStorageBroker;
pub use scripting::{Dialog, DialogPolicy, LocalStorage, PendingNavigation, ScriptOutcome, ScriptState, SessionTotal, SessionWriter, SESSION_TAB_QUOTA};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub enum EngineError {
    BadUrl(String),
    Fetch(String),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::BadUrl(u) => write!(f, "invalid URL: {u}"),
            EngineError::Fetch(e) => write!(f, "fetch failed: {e}"),
        }
    }
}
impl std::error::Error for EngineError {}

impl From<FetchError> for EngineError {
    fn from(e: FetchError) -> Self {
        EngineError::Fetch(e.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub width: f32,
    pub height: f32,
}

// ================================================================== Loader

/// Shared caches (thread-safe) for decoded images, stylesheet text and
/// font files across page loads.
#[derive(Default)]
struct Caches {
    images: HashMap<String, Option<Arc<Image>>>,
    /// The `None` entries of `images` whose request gave no response (a
    /// network or CORS failure, or an HTTP error): the next navigation asks
    /// again. What could not be decoded stays.
    unfetched_images: HashSet<String>,
    /// Insertion order of `images` entries (oldest evicted first).
    image_age: HashMap<String, (u64, std::time::Instant)>,
    image_seq: u64,
    /// Images a page at rest gave up while another may still show them.
    images_let_go: Vec<std::sync::Weak<Image>>,
    /// Byte budget of the decoded-image cache (None: unlimited).
    image_budget: Option<usize>,
    /// Stylesheet responses, by [`css_key`].
    css: HashMap<String, Arc<CssSheet>>,
    /// Keys of `<link>` elements with `integrity` metadata: their entries
    /// keep the raw body.
    css_want_integrity: HashSet<String>,
    /// Image-request URLs that answered with a document (HTML / XML / text)
    /// instead of an image: an `<object>` showing one is a nested browsing
    /// context, not a failed load (no fallback content).
    documents: HashSet<String>,
    fonts: HashMap<String, Option<Arc<Vec<u8>>>>,
    /// The origins those of `fonts` came through.
    font_origins: HashMap<String, Vec<String>>,
}

impl Caches {
    /// The font `request` asks for, for a document of `sources`: `None` when
    /// it was not fetched yet, `Some(None)` when there is none to use.
    fn font(&self, request: &FontRequest, sources: &Sources) -> Option<Option<Arc<Vec<u8>>>> {
        let data = self.fonts.get(&request.key)?.clone();
        let origins = self.font_origins.get(&request.key).map_or(&[][..], Vec::as_slice);
        Some(data.filter(|_| sources.accept("font-src", &request.url, origins)))
    }
}

/// The origin of every URL a response came through (see [`ImageAccess::origins`]).
fn response_origins(response: &Response, urls: &[Url]) -> Vec<String> {
    // Only `data:` and `blob:` are nobody's: a `file:` or any other URL
    // has an opaque origin, which no document shares.
    urls.iter().chain([&response.url]).filter(|u| !matches!(u.scheme.as_str(), "data" | "blob")).map(Url::origin).collect()
}

/// Who may read the pixels of an image `response` that came through `urls`,
/// asked for with the CORS request (origin, credentials, granted) `cors`.
/// The fetcher checks a CORS request hop by hop and keeps the CORS headers
/// to itself: what it answered is what was granted.
fn image_access(response: &Response, urls: &[Url], cors: Option<(String, bool, bool)>) -> Arc<ImageAccess> {
    // (Status 0 is an opaque answer, which grants nothing.)
    let cors = cors.map(|(origin, credentials, granted)| (origin, credentials, granted && response.status != 0));
    let origins = response_origins(response, urls);
    Arc::new(ImageAccess { origins, cors })
}

/// A fetched stylesheet, with what decides how a document may use it.
pub(crate) struct CssSheet {
    pub(crate) text: Arc<str>,
    /// The fetch failed (network or CORS error, HTTP error status): the
    /// `<link>` gets an `error` event and has no sheet.
    pub(crate) failed: bool,
    /// Served over HTTP with a Content-Type other than `text/css`.
    wrong_type: bool,
    /// Who may read it: the origins of its URL chain and the CORS request
    /// it passed.
    access: ImageAccess,
    /// The raw body, kept for Subresource Integrity.
    raw: Option<Arc<[u8]>>,
    /// What the text names, worked out when first needed.
    requests: std::sync::OnceLock<SheetRequests>,
}

/// The requests a style sheet's text can lead to.
#[derive(Default)]
struct SheetRequests {
    /// The sheets it imports.
    imports: Vec<CssRequest>,
    /// Every URL it names (each string and `url()`), imports included.
    named: Vec<Url>,
}

fn sheet_requests(text: &str, base: &Url, source: &Url) -> SheetRequests {
    let mut requests = SheetRequests::default();
    let tokens = css::Tokenizer::tokenize(text);
    for (i, token) in tokens.iter().enumerate() {
        match token {
            css::Token::AtKeyword(name) if name.eq_ignore_ascii_case("import") => {
                if let Some((href, modifiers, _)) = css::urls::import_url(&tokens[i + 1..]) {
                    if let Some(url) = css_import_url(base, href).filter(|u| u.scheme != "data") {
                        requests.imports.push(CssRequest::import(url, source, Some(&modifiers), false));
                    }
                }
            }
            css::Token::Url(reference) | css::Token::String(reference) => {
                if let Some(target) = css_import_url(base, reference).filter(|u| u.scheme != "data") {
                    requests.named.push(target);
                }
            }
            _ => {}
        }
    }
    requests
}

/// Whether `text` can hold an `@import`: an `@` followed by the first letter
/// of the name or by an escape. Cheaper than [`sheet_requests`], and never
/// false for a text in which that finds an import.
fn may_import(text: &str) -> bool {
    text.as_bytes().windows(2).any(|w| w[0] == b'@' && matches!(w[1], b'i' | b'I' | b'\\'))
}

impl CssSheet {
    /// The `style-src-elem` violations of the way this response to a request
    /// for `url` came, of an element with `nonce` or of an import.
    fn redirect_violations(&self, csp: &[rabbithole_net::csp::Policy], url: &Url, nonce: Option<&str>) -> Vec<rabbithole_net::csp::Violation> {
        if csp.is_empty() || self.failed {
            return Vec::new();
        }
        let own = url.origin();
        sources::way(self.access.origins.iter().filter(|origin| **origin != own), |hop| rabbithole_net::csp::check_style_element(csp, hop, nonce, true))
    }

    /// The text a document applies. A wrong Content-Type is ignored, except
    /// in quirks mode for a CORS-same-origin response whose URL has the
    /// document's origin: one redirected through another origin needs the
    /// CORS request it passed (HTML "link type stylesheet").
    pub(crate) fn applicable(&self, quirks: bool, origin: &str) -> Option<Arc<str>> {
        let cors = self.access.cors.as_ref().map(|c| c.1);
        let quirk = quirks && self.access.origins.last().is_some_and(|url| url == origin) && self.access.readable_by(origin, cors);
        (!self.wrong_type || quirk).then(|| self.text.clone())
    }

    /// Whether a document of `origin` may read the rules of this sheet,
    /// linked with `url` and the CORS setting `cors` (CSSOM "origin-clean").
    /// A local document reads its `file:` sheets.
    pub(crate) fn readable_by(&self, url: &Url, cors: Option<bool>, origin: &str, local_files: bool) -> bool {
        local_files && url.scheme == "file" || self.access.readable_by(origin, cors)
    }

    /// Whether the `integrity` metadata lets this sheet be used; None while
    /// the body it is checked against has not been kept.
    pub(crate) fn integrity(&self, metadata: &str, readable: bool) -> Option<bool> {
        self.raw.as_ref().map(|raw| sri_allows(metadata, readable, raw))
    }
}

/// The CORS setting of a stylesheet link for `url`: None without CORS (no
/// `crossorigin` attribute, or a URL no server answers), else whether it
/// sends credentials to other origins.
pub(crate) fn link_cors(url: &Url, crossorigin: Option<&str>) -> Option<bool> {
    crossorigin.filter(|_| url.is_http()).map(|mode| mode.eq_ignore_ascii_case("use-credentials"))
}

/// The client origin that names an entry for `url` in the shared caches, when
/// the client is not of the URL's own origin. Its answer is not another
/// origin's: the server may have refused or allowed just this one
/// (`Cross-Origin-Resource-Policy`, `Access-Control-Allow-Origin`).
fn foreign_client<'a>(url: &str, origin: &'a str) -> Option<&'a str> {
    if !url.starts_with("http:") && !url.starts_with("https:") {
        return None;
    }
    if !origin.starts_with("http") {
        return Some("null");
    }
    (!url.strip_prefix(origin).is_some_and(|rest| rest.starts_with(['/', '?', '#']))).then_some(origin)
}

/// The cache key of a linked or imported stylesheet: its URL without the
/// fragment, and the client's origin if that is another one. A CORS request
/// is a resource of its own for each client origin and credentials mode.
pub(crate) fn css_key(url: &Url, cors: Option<bool>, origin: &str) -> String {
    let url = url.without_fragment();
    match cors {
        None => {
            let url = url.to_string();
            match foreign_client(&url, origin) {
                Some(origin) => format!("\u{1}{origin} - {url}"),
                None => url,
            }
        }
        Some(credentials) => format!("\u{1}{origin} {} {url}", credentials as u8),
    }
}

/// [`css_key`] for a stylesheet request of `page`: what script and the events
/// of a page look up has to carry the name its loader stored it under.
pub(crate) fn page_css_key(page: &Page, url: &Url, cors: Option<bool>) -> String {
    css_key(url, cors, &frames::serialize_origin(&frames::page_origin(page)))
}

/// Images fetched this recently are not evicted (callers are about to use them).
const IMAGE_EVICT_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

impl Caches {
    fn image_bytes(&self) -> usize {
        self.images.values().flatten().map(|i| { let (a, b) = i.heap_bytes(); a + b }).sum()
    }

    /// Count reclaimable bytes separately from the cost of cache entries.
    fn image_cache_stats(&self) -> (usize, usize, usize, usize) {
        let mut storage = HashSet::new();
        let (mut n, mut bytes, mut un, mut unb) = (0, 0, 0, 0);
        for img in self.images.values().flatten() {
            let (a, b) = img.heap_bytes_once(&mut storage);
            n += 1;
            bytes += a + b;
            if Arc::strong_count(img) == 1 {
                un += 1;
                unb += img.unshared_bytes();
            }
        }
        (n, bytes, un, unb)
    }

    fn enforce_image_budget(&mut self) {
        if let Some(budget) = self.image_budget {
            self.evict_unreferenced_images(budget, IMAGE_EVICT_GRACE);
        }
    }

    /// Evict unreferenced images, oldest first, until the cache is at most
    /// `target` bytes (0: all of them). Returns the bytes freed.
    fn evict_unreferenced_images(&mut self, target: usize, grace: std::time::Duration) -> usize {
        let mut total = self.image_bytes();
        if total <= target && target > 0 {
            return 0;
        }
        let now = std::time::Instant::now();
        let mut order: Vec<(u64, String)> = self
            .images
            .iter()
            .filter(|(_, v)| v.as_ref().is_none_or(|i| Arc::strong_count(i) == 1))
            .filter(|(k, _)| self.image_age.get(*k).is_none_or(|(_, t)| now.duration_since(*t) >= grace))
            .map(|(k, _)| (self.image_age.get(k).map(|a| a.0).unwrap_or(0), k.clone()))
            .collect();
        order.sort();
        let mut freed = 0;
        for (_, k) in order {
            if total <= target && target > 0 {
                break;
            }
            // Failed decodes (None) are tiny; keep them so they are not retried.
            let Some(Some(img)) = self.images.get(&k) else { continue };
            let (a, b) = img.heap_bytes();
            // Evict the full entry from the cache budget. Its decoded
            // pixels can still be visible on a page at another density.
            freed += img.unshared_bytes();
            if let Some(Some(evicted)) = self.images.remove(&k) {
                // Only forced trims should discard physical pages. Routine
                // budget evictions can reuse the allocation on the next decode.
                if grace.is_zero() {
                    evicted.discard_on_trim();
                }
            }
            self.image_age.remove(&k);
            total = total.saturating_sub(a + b);
        }
        freed
    }
}

/// Rough memory held by a page (and its frames), for diagnostics.
#[derive(Debug, Default, Clone, Copy)]
pub struct PageMemory {
    pub images: usize,
    /// Decoded images and encoded bytes, including detached raster sources.
    pub image_bytes: usize,
    /// Subset of image_bytes kept only for detached elements in this page.
    pub detached_image_bytes: usize,
    pub anim_bytes: usize,
    pub display_items: usize,
    /// Binaries of the WebAssembly modules the process keeps so messages can
    /// carry them (of every page, like `process_bytes`).
    pub message_module_bytes: usize,
    pub js_live_objects: usize,
    pub js_slots: usize,
    /// Allocated minus freed by the page's thread, through its own calls
    /// only: it drifts when blocks cross threads (frame buffers freed by the
    /// window thread, messages), so only differences over short intervals
    /// mean anything. See `process_bytes`.
    pub thread_bytes: isize,
    /// Live bytes of the whole process (every thread, exact to a few MB):
    /// what the memory report should show.
    pub process_bytes: isize,
}

#[derive(Default)]
struct CountedImages {
    views: HashSet<*const Image>,
    storage: HashSet<*const ()>,
}

impl CountedImages {
    fn add(&mut self, img: &Arc<Image>) -> Option<(usize, usize)> {
        self.views.insert(Arc::as_ptr(img)).then(|| img.heap_bytes_once(&mut self.storage))
    }
}

impl Page {
    /// Count image views separately but charge shared pixels only once.
    pub fn memory_report(&mut self) -> PageMemory {
        self.memory_with_images(&mut CountedImages::default())
    }

    fn memory_with_images(&mut self, seen: &mut CountedImages) -> PageMemory {
        let mut m = PageMemory { process_bytes: rabbithole_script::js::alloc::process_bytes_in_use(), message_module_bytes: rabbithole_script::message_module_bytes(), ..Default::default() };
        self.add_memory(&mut m, seen, &mut HashSet::new());
        m
    }

    fn add_memory(&mut self, m: &mut PageMemory, seen: &mut CountedImages, heaps: &mut HashSet<usize>) {
        for img in self.images.values() {
            if let Some((a, b)) = seen.add(img) {
                m.images += 1;
                m.image_bytes += a;
                m.anim_bytes += b;
            }
        }
        let detached = self.detached_image_bytes();
        m.image_bytes += detached;
        m.detached_image_bytes += detached;
        m.display_items += self.display_list.items.len();
        if let Some(host) = self.script.host.as_mut() {
            let realm = host.realm();
            // Frames of one page may share its script heap: count it once.
            if heaps.insert(&realm.heap as *const _ as usize) {
                let (live, slots, bytes) = realm.heap_report();
                m.js_live_objects += live;
                m.js_slots += slots;
                m.thread_bytes = m.thread_bytes.max(bytes);
            }
            host.for_each_worker_realm(&mut |_, realm| {
                if heaps.insert(&realm.heap as *const _ as usize) {
                    let (live, slots, _) = realm.heap_report();
                    m.js_live_objects += live;
                    m.js_slots += slots;
                }
            });
        }
        for child in self.frames.children.iter_mut() {
            if let Some(p) = child.page.as_mut() {
                p.add_memory(m, seen, heaps);
            }
        }
    }

    /// Run a full garbage collection in the page's script heap (and its
    /// frames'). Returns the objects freed.
    pub fn collect_garbage(&mut self) -> usize {
        let mut heaps: HashSet<usize> = HashSet::new();
        self.collect_garbage_in(&mut heaps)
    }

    /// Frames of one page may share its script heap (a same-origin frame's realm lives in the page's
    /// agent): each heap is collected once, however many pages use it.
    fn collect_garbage_in(&mut self, heaps: &mut HashSet<usize>) -> usize {
        let mut freed = 0;
        if let Some(host) = self.script.host.as_mut() {
            let realm = host.realm();
            if heaps.insert(&realm.heap as *const _ as usize) {
                freed += realm.gc_and_shrink();
            }
            freed += host.collect_workers_in(heaps);
        }
        for child in self.frames.children.iter_mut() {
            if let Some(p) = child.page.as_mut() {
                freed += p.collect_garbage_in(heaps);
            }
        }
        freed
    }

    pub fn compact_garbage(&mut self) -> usize {
        let mut heaps: HashSet<usize> = HashSet::new();
        self.compact_garbage_in(&mut heaps)
    }

    fn compact_garbage_in(&mut self, heaps: &mut HashSet<usize>) -> usize {
        let mut freed = 0;
        if let Some(host) = self.script.host.as_mut() {
            let realm = host.realm();
            if heaps.insert(&realm.heap as *const _ as usize) {
                let before = realm.heap_report().0;
                realm.compact_now();
                freed += before.saturating_sub(realm.heap_report().0);
            }
            // Workers get the collection and table trim but not the compaction
            // pass (it trims property vectors, which needs the prototype-epoch
            // fix of the watched-map trim in every realm it runs in).
            freed += host.collect_workers_in(heaps);
        }
        for child in self.frames.children.iter_mut() {
            if let Some(p) = child.page.as_mut() {
                freed += p.compact_garbage_in(heaps);
            }
        }
        freed
    }
}

/// Resource loader: fetches a document and everything it references.
/// Cheap to clone; safe to move to a background thread.
#[derive(Clone)]
pub struct Loader {
    pub fetcher: Fetcher,
    pub load_images: bool,
    pub load_stylesheets: bool,
    pub load_fonts: bool,
    pub load_scripts: bool,
    pub max_images: usize,
    pub max_background_images: usize,
    pub max_fonts: usize,
    /// The address of the page's icon, in the batch that loads it.
    pub(crate) icon: Option<Url>,
    /// Set on the loader of a top-level phone navigation, so resource
    /// discovery can use the layout selected by the parsed HTML.
    pub phone_viewport: Option<PhoneViewport>,
    /// Device pixels per CSS pixel (picks `srcset` candidates).
    pub device_pixel_ratio: f32,
    /// The reader prefers dark pages (picks sources with a `media`).
    pub prefers_dark: bool,
    /// Page whose subresources are being fetched (referer / Sec-Fetch-Site).
    pub initiator: Option<Url>,
    /// The Resource Timing records of the document the requests are for.
    timings: Option<ResourceTimings>,
    /// That page's origin, serialized, when bound to one (an opaque origin
    /// is `null`, and a sandboxed document's is not its URL's).
    origin: Option<String>,
    /// The sandboxing of the document being loaded, known before there is a
    /// page to ask: an opaque origin makes its markup's requests as such.
    pub(crate) sandbox: frames::DocumentSandbox,
    /// Who that page's requests are for; `None` takes it from `initiator`.
    client: Option<Initiator>,
    /// Who asked for the `data:` document being loaded, whose address does not
    /// say it.
    made_by: Option<Initiator>,
    /// That page's referrer policy (`None`: the default policy).
    pub referrer_policy: Option<rabbithole_net::ReferrerPolicy>,
    /// Policies of its elements' `referrerpolicy` attributes, by URL.
    pub element_referrer_policies: Arc<HashMap<String, rabbithole_net::ReferrerPolicy>>,
    /// The Content Security Policies of the document being loaded, known
    /// before there is a page to ask: of its response, or of the creator of a
    /// document without one. Its own `<meta>` ones are not here.
    pub(crate) csp: Arc<Vec<rabbithole_net::csp::Policy>>,
    /// Fetch `<img>` and CSS background images before the page is built
    /// (otherwise the engine loads them in the background after the first
    /// layout, so the page can be shown sooner).
    pub prefetch_images: bool,
    /// Do not fetch or decode `<img>` elements far from the visible area
    /// until scrolling brings them near (see `docs/image-memory.md`). On
    /// unless `RH_NO_IMAGE_DEFER` is set.
    pub defer_offscreen_images: bool,
    /// Leave external scripts unfetched in [`LoadedPage::scripts`] (empty
    /// `source`, `url` set) so the page can be painted before they arrive;
    /// fetch them with [`Loader::fetch_script_sources`]. Such a progressive
    /// loader does not hold the first paint for slow web fonts either (see
    /// `resources`).
    pub defer_scripts: bool,
    /// Of the document of a frame, while it is requested: the origins of its
    /// ancestors. A response they may not embed asks for nothing.
    pub(crate) embedded_in: Vec<String>,
    network_policy: permissions_policy::NetworkPolicy,
    /// The object URLs a batch of images asks for, read from their page's
    /// store when they were asked for (workers cannot reach it).
    pub(crate) blobs: Arc<HashMap<String, Response>>,
    /// Parse `text/xml` / `application/xml` responses as XML documents
    /// (frames do; top-level views show XML sources as text).
    /// `application/xhtml+xml` and `image/svg+xml` are always XML.
    pub xml_documents: bool,
    /// The sites where the user wants what lies over the pages taken away
    /// (`overlays`).
    pub overlay_sites: Arc<overlays::Sites>,
    /// The document's requests made while it arrived (see [`early`]).
    early: Option<Arc<early::EarlyRequests>>,
    caches: Arc<Mutex<Caches>>,
}

/// An external or inline script in document order.
#[derive(Debug, Clone)]
pub struct ScriptSource {
    pub node: NodeId,
    pub url: Option<Url>,
    pub source: String,
    pub is_module: bool,
    /// Captured at preparation, before a script can mutate the element.
    pub script_encoding: Option<&'static str>,
    pub defer: bool,
    pub is_async: bool,
    /// Captured when the parser prepares this script for fetching.
    pub render_blocking: bool,
    /// The element's CORS setting (`None` without `crossorigin`, else
    /// whether it is `use-credentials`); module scripts always have one.
    pub cors: Option<bool>,
    /// An external script's response was opaque (see `Response::opaque`):
    /// its errors are muted.
    pub opaque: bool,
    /// An external script already fetched, including an empty response.
    pub fetched: bool,
    /// An external script whose fetch failed (network error or HTTP
    /// error status): it does not run and gets an `error` event.
    pub failed: bool,
    /// An external script's `integrity` attribute, as the element had it
    /// when the script was planned.
    pub integrity: Option<String>,
    /// The document's policy was asked about it (it is, once, before it runs
    /// or its imports are requested).
    pub prepared: bool,
}

/// The base URL of the scripts after the elements seen so far. A script starts
/// fetching when its element is encountered: a later base element cannot
/// change an earlier script request.
#[derive(Default)]
pub(crate) struct ScriptBase {
    seen: bool,
    url: Option<Url>,
}

/// Element `n` as a script of the document, if it is one. The elements are
/// given in document order.
pub(crate) fn plan_script(doc: &Document, n: NodeId, fallback_base: &Url, base: &mut ScriptBase) -> Option<ScriptSource> {
    let el = doc.element(n)?;
    if !base.seen && el.tag == "base" && el.ns == rabbithole_dom::Namespace::Html {
        if let Some(href) = el.attr("href") {
            base.seen = true;
            base.url = fallback_base.join(href.trim())
                .filter(|url| !matches!(url.scheme.as_str(), "data" | "javascript"));
        }
    }
    // (Only HTML and SVG script elements are scripts.)
    if el.tag != "script" || !matches!(el.ns, rabbithole_dom::Namespace::Html | rabbithole_dom::Namespace::Svg) {
        return None;
    }
    let ty = rabbithole_script::script_block_type(el.attr("type"), el.attr("language"));
    let is_module = ty == rabbithole_script::ScriptBlockType::Module;
    if !(is_module || ty == rabbithole_script::ScriptBlockType::Classic) || (!is_module && el.attr("nomodule").is_some()) {
        return None;
    }
    let mut script = ScriptSource {
        node: n,
        url: None,
        source: String::new(),
        is_module,
        script_encoding: None,
        defer: el.attr("defer").is_some() || is_module,
        is_async: el.attr("async").is_some(),
        render_blocking: rabbithole_script::element_render_blocking(doc, n,
            !is_module && el.attr("async").is_none() && el.attr("defer").is_none()),
        cors: el.attr("crossorigin").map(|v| v.eq_ignore_ascii_case("use-credentials")).or(is_module.then_some(false)),
        opaque: false,
        fetched: false,
        failed: false,
        integrity: None,
        prepared: false,
    };
    match rabbithole_script::script_reference(el).map(str::trim).filter(|s| !s.is_empty()) {
        Some(src) => {
            script.url = Some(base.url.as_ref().unwrap_or(fallback_base).join(src)?);
            script.integrity = el.attr("integrity").filter(|v| !v.trim().is_empty()).map(str::to_owned);
            if !is_module && el.ns == rabbithole_dom::Namespace::Html {
                script.script_encoding = el.attr("charset").and_then(rabbithole_net::script_encoding);
            }
        }
        None if el.ns == rabbithole_dom::Namespace::Svg => script.source = doc.child_text_content(n),
        None => script.source = doc.text_content(n),
    }
    Some(script)
}

impl ScriptSource {
    /// What `<link rel=preload as=script>` asks for: the script of an element
    /// still to come.
    pub(crate) fn preload(node: NodeId, cors: Option<bool>) -> ScriptSource {
        ScriptSource {
            node, url: None, source: String::new(), is_module: false, script_encoding: None, defer: false, is_async: false, render_blocking: false,
            cors, opaque: false, fetched: false, failed: false, integrity: None, prepared: false,
        }
    }

    /// An external script whose source is not here yet.
    pub(crate) fn is_coming(&self) -> bool {
        self.url.is_some() && !self.fetched && !self.failed && self.source.is_empty()
    }

    fn runs_during_parse(&self) -> bool {
        !self.is_module && match &self.url {
            Some(_) => !self.defer && !self.is_async,
            None => !self.source.trim().is_empty(),
        }
    }

    /// Take the fetched script of a document of origin `origin`.
    fn finish_fetch(&mut self, result: &Result<Response, FetchError>, origin: &str) {
        self.fetched = true;
        let refused = match (&self.integrity, result) {
            (Some(metadata), Ok(resp)) => resp.status < 400 && !rabbithole_script::script_integrity_allows(metadata, self.cors.is_some(), origin, resp),
            _ => false,
        };
        self.opaque = result.as_ref().is_ok_and(|resp| resp.opaque);
        match result {
            _ if refused => {
                self.source.clear();
                self.failed = true;
            }
            Ok(resp) if resp.status < 400 && !self.is_module => {
                self.source = rabbithole_net::decode_script(&resp.body, resp.charset.as_deref(), self.script_encoding);
            }
            Ok(resp) if resp.status < 400 && rabbithole_script::module_script_text(resp).is_some() => {
                self.source = rabbithole_script::module_script_text(resp).unwrap_or_default();
            }
            failed => {
                if std::env::var_os("RH_DEBUG_SCRIPTS").is_some() {
                    if let Some(url) = &self.url {
                        match failed {
                            Ok(resp) => eprintln!("[script] failed to load {url}: HTTP {}", resp.status),
                            Err(error) => eprintln!("[script] failed to load {url}: {error}"),
                        }
                    }
                }
                self.source.clear();
                self.failed = true;
            }
        }
    }
}

/// A fetched web font (from `@font-face`).
#[derive(Debug, Clone)]
pub struct LoadedFont {
    pub face: FontFace,
    pub data: Arc<Vec<u8>>,
}

/// A face's descriptors (what tells its registration apart).
fn face_key(f: &FontFace) -> String {
    format!("{:?}", (f.family.to_ascii_lowercase(), f.weight, f.italic, f.stretch, &f.unicode_range, &f.sources))
}

/// Credentials, referrer and integrity belong to the selected source.
#[derive(Clone)]
struct FontRequest {
    url: Url,
    key: String,
    options: Option<Arc<css::urls::UrlRequest>>,
}

type FontPick = Vec<(FontFace, FontRequest)>;

#[derive(Default)]
pub(crate) struct FontFetch {
    requests: Vec<FontRequest>,
    /// Faces waiting for a particular cache key.
    faces: Vec<(FontFace, String)>,
}

/// The document's `@font-face` rules as CSS-connected `FontFace`s for
/// `document.fonts`: loaded when the face was fetched and decoded, loading
/// when the first paint did not wait for it (`pending`) and it has not
/// ended, else unloaded (faces no text uses are not fetched).
fn css_font_faces(faces: &[FontFace], loaded: &[LoadedFont], registered: &HashSet<String>, pending: &[(FontFace, String)]) -> Vec<rabbithole_dom::CssFontFace> {
    let percent = |(lo, hi): (u16, u16)| if lo == hi { format!("{lo}%") } else { format!("{lo}% {hi}%") };
    faces
        .iter()
        // (Faces added by script are listed by `document.fonts` itself.)
        .filter(|f| !f.from_script)
        .map(|f| rabbithole_dom::CssFontFace {
            family: f.family.clone(),
            style: if f.italic { "italic" } else { "normal" }.into(),
            weight: if f.weight.0 == f.weight.1 { f.weight.0.to_string() } else { format!("{} {}", f.weight.0, f.weight.1) },
            stretch: if f.stretch == (100, 100) { "normal".into() } else { percent(f.stretch) },
            unicode_range: match &f.unicode_range {
                None => "U+0-10FFFF".into(),
                Some(r) => r.iter().map(|&(lo, hi)| if lo == hi { format!("U+{lo:X}") } else { format!("U+{lo:X}-{hi:X}") }).collect::<Vec<_>>().join(", "),
            },
            display: f.display.clone(),
            has_url: f.sources.iter().any(|s| !s.url.is_empty()),
            status: if loaded.iter().any(|l| l.face == *f) || registered.contains(&face_key(f)) {
                "loaded"
            } else if pending.iter().any(|(p, _)| p == f) {
                "loading"
            } else {
                "unloaded"
            },
        })
        .collect()
}

/// The policy of the last valid `<meta name="referrer">` (HTML §4.2.5.3,
/// with the legacy keywords).
fn document_referrer_policy(doc: &Document) -> Option<rabbithole_net::ReferrerPolicy> {
    doc.descendants(Document::ROOT).filter_map(|n| meta_referrer_policy(doc, n)).last()
}

/// The schemes of the first `<meta name="color-scheme">` whose content is
/// valid (HTML §4.2.5.1).
fn document_color_scheme(doc: &Document) -> Option<String> {
    let ident = |s: &str| s.starts_with(|c: char| c.is_alphabetic() || c == '-' || c == '_') && s.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_');
    doc.descendants(Document::ROOT)
        .filter(|&n| doc.is_element(n, "meta") && doc.attr(n, "name").is_some_and(|v| v.trim().eq_ignore_ascii_case("color-scheme")))
        .filter_map(|n| doc.attr(n, "content"))
        .find(|v| !v.trim().is_empty() && v.split_ascii_whitespace().all(ident))
        .map(str::to_string)
}

/// The policy element `n` gives its document.
pub(crate) fn meta_referrer_policy(doc: &Document, n: NodeId) -> Option<rabbithole_net::ReferrerPolicy> {
    use rabbithole_net::ReferrerPolicy as P;
    if !doc.is_element(n, "meta") || !doc.attr(n, "name").is_some_and(|v| v.trim().eq_ignore_ascii_case("referrer")) {
        return None;
    }
    match doc.attr(n, "content")?.trim().to_ascii_lowercase().as_str() {
        "never" => Some(P::NoReferrer),
        "default" => Some(P::StrictOriginWhenCrossOrigin),
        "always" => Some(P::UnsafeUrl),
        "origin-when-crossorigin" => Some(P::OriginWhenCrossOrigin),
        other if !other.contains(',') => P::parse(other),
        _ => None,
    }
}

/// Referrer policies of `referrerpolicy` attributes on `<img>`, `<script>`
/// and `<link>`, by resolved URL.
pub(crate) fn element_referrer_policies(doc: &Document, base: &Url) -> HashMap<String, rabbithole_net::ReferrerPolicy> {
    doc.descendants(Document::ROOT).filter_map(|n| element_referrer_policy(doc, n, base)).collect()
}

/// The URL element `n` asks for and the policy its `referrerpolicy` sets.
pub(crate) fn element_referrer_policy(doc: &Document, n: NodeId, base: &Url) -> Option<(String, rabbithole_net::ReferrerPolicy)> {
    let el = doc.element(n)?;
    let attr = match el.tag.as_str() {
        "img" | "script" => "src",
        "link" => "href",
        _ => return None,
    };
    let policy = el.attr("referrerpolicy").and_then(rabbithole_net::ReferrerPolicy::parse)?;
    Some((base.join(el.attr(attr)?.trim())?.to_string(), policy))
}

impl Loader {
    /// The referrer policy of a subresource request for `url`.
    pub(crate) fn subresource_policy(&self, url: &Url) -> rabbithole_net::ReferrerPolicy {
        self.element_referrer_policies.get(&url.to_string()).copied().or(self.referrer_policy).unwrap_or_default()
    }

    /// Only local documents use `file:` resources. The network refuses the
    /// others' fetches; this also keeps them from what a `file:` document
    /// left in the caches shared with them.
    fn may_use(&self, url: &Url) -> bool {
        url.scheme != "file" || self.fetcher.local_files != LocalFiles::Refused
    }

    /// Report this loader's requests to the document owning `queue`.
    fn report_to(&mut self, queue: &ResourceTimings) {
        report_timings_to(&mut self.fetcher, queue);
        self.timings = Some(queue.clone());
    }

    /// Note what the style sheet fetched from `url` (with the CORS setting
    /// `cors`) asks for, if the document may not read it: those requests get
    /// no Resource Timing entry. Called before any of them is made. The
    /// sheets it imports that are cached already (an earlier document may
    /// have fetched them) are noted too; false while one is still missing.
    fn note_sheet_requests(&self, url: &Url, cors: Option<bool>, sheet: &Arc<CssSheet>, depth: usize) -> bool {
        let Some(timings) = &self.timings else { return true };
        if sheet.failed {
            return true;
        }
        let origin = self.css_origin();
        let key = css_key(url, cors, &origin);
        let readable = sheet.readable_by(url, cors, &origin, self.fetcher.local_files != LocalFiles::Refused);
        let hidden = {
            let mut queue = timings.lock().unwrap();
            let hidden = !readable || queue.unreadable.contains(&url.without_fragment().to_string());
            // The sheets are collected again after many DOM changes.
            if queue.noted.get(&key).is_some_and(|(seen, was_hidden)| std::ptr::eq(seen.as_ptr(), Arc::as_ptr(sheet)) && (*was_hidden || !hidden)) {
                return true;
            }
            // (Marked first: sheets may import each other.)
            queue.noted.insert(key.clone(), (Arc::downgrade(sheet), hidden));
            hidden
        };
        // Of a sheet the document may read, only the imports matter: a large
        // sheet without any is not read through a second time.
        if !hidden && !may_import(&sheet.text) {
            return true;
        }
        let requests = sheet.requests.get_or_init(|| sheet_requests(&sheet.text, url, url));
        if hidden {
            timings.lock().unwrap().unreadable.extend(requests.named.iter().map(|u| u.without_fragment().to_string()));
        }
        let complete = self.note_cached_imports(&requests.imports, depth);
        if !complete {
            timings.lock().unwrap().noted.remove(&key);
        }
        complete
    }

    /// Note each of the imported sheets `imports` that is cached.
    fn note_cached_imports(&self, imports: &[CssRequest], depth: usize) -> bool {
        if depth >= MAX_IMPORT_DEPTH {
            return true;
        }
        let mut complete = true;
        for request in imports {
            let child = self.caches.lock().unwrap().css.get(&self.css_request_key(request)).cloned();
            complete &= child.is_some_and(|child| self.note_sheet_requests(&request.url, request.cors, &child, depth + 1));
        }
        complete
    }

    /// [`Loader::note_sheet_requests`] for the sheets a `<style>` element's
    /// text imports.
    fn note_inline_imports(&self, text: &str, base: &Url, document: &Url) {
        let Some(timings) = &self.timings else { return };
        if !may_import(text) {
            return;
        }
        let key = hash_of(&(text, base.to_string()));
        if timings.lock().unwrap().noted_inline.contains(&key) {
            return;
        }
        if self.note_cached_imports(&sheet_requests(text, base, document).imports, 0) {
            timings.lock().unwrap().noted_inline.insert(key);
        }
    }

    /// This loader for the requests of `page`: who they are for and `file:`.
    pub(crate) fn for_files_of(&self, page: &Page) -> Loader {
        let mut loader = self.clone();
        loader.report_to(&page.resource_timings);
        loader.fetcher.local_files = page_files(page.local_files);
        loader.network_policy.restrictions.include(page.network_restrictions);
        loader.fetcher.restrict_local_network(page.network_restrictions);
        loader.origin = Some(frames::serialize_origin(&frames::page_origin(page)));
        loader.client = Some(page.client());
        loader
    }

    /// Bind to `page` for loading its frames' documents: the initiator
    /// and referrer policy only (no element attributes to collect; each
    /// new document binds its own).
    pub(crate) fn bound_to_frames_of(&self, page: &Page) -> Loader {
        let initiator = page.srcdoc.as_ref().map(|s| s.fallback_base.clone()).unwrap_or_else(|| page.location_url());
        Loader { initiator: Some(initiator), origin: Some(frames::serialize_origin(&frames::page_origin(page))), client: Some(page.client()), referrer_policy: Some(page.referrer_policy), element_referrer_policies: Arc::default(), ..self.for_files_of(page) }
    }

    /// Bind to `page` for its subresource requests.
    pub(crate) fn bound_to(&self, page: &Page) -> Loader {
        // An iframe srcdoc document's requests come from its creator: its
        // fallback base URL stands for the parent document.
        let initiator = page.srcdoc.as_ref().map(|s| s.fallback_base.clone()).unwrap_or_else(|| page.location_url());
        Loader {
            initiator: Some(initiator),
            origin: Some(frames::serialize_origin(&frames::page_origin(page))),
            client: Some(page.client()),
            referrer_policy: Some(page.referrer_policy),
            element_referrer_policies: Arc::new(element_referrer_policies(&page.doc, &page.base_url)),
            early: page.early.clone(),
            ..self.for_files_of(page)
        }
    }
}

/// The mark for the fetches of a document that is or is not local.
pub(crate) fn page_files(local: bool) -> LocalFiles {
    if local { LocalFiles::Document } else { LocalFiles::Refused }
}

/// Subresource Integrity for a stylesheet response (SRI §3.3.5): metadata
/// with a known hash needs a response the document may read (same origin, or
/// one that passed CORS) whose body matches.
fn sri_allows(metadata: &str, readable: bool, body: &[u8]) -> bool {
    !rabbithole_script::integrity_has_hash(metadata) || readable && rabbithole_script::integrity_matches(metadata, body)
}

/// Which of the sheets still to fetch a collection waits for. The others are
/// left to the caller, which has them fetched and collects again.
pub(crate) enum Wait<'a> {
    All,
    /// Those that apply as things are: not one for print.
    InUse(&'a mut Vec<CssRequest>),
    None(&'a mut Vec<CssRequest>),
}

/// Whether the sheet of the `<link>` or `<style>` element `n` is in use.
pub(crate) fn sheet_applies(doc: &Document, n: NodeId, env: &MediaEnv, dpr: f32) -> bool {
    doc.attr(n, "disabled").is_none()
        && !doc.attr(n, "rel").is_some_and(|r| r.split_ascii_whitespace().any(|token| token.eq_ignore_ascii_case("alternate")))
        && doc.attr(n, "media").is_none_or(|m| m.trim().is_empty() || parse_media_query(m).evaluate_dpr(env, dpr))
}

#[derive(Clone)]
pub(crate) struct CssRequest {
    url: Url,
    render_blocking: bool,
    /// Credentials for a CORS request, or None for a default style fetch.
    cors: Option<bool>,
    options: Option<Arc<css::urls::UrlRequest>>,
}

impl CssRequest {
    fn import(url: Url, source: &Url, modifiers: Option<&css::UrlModifiers>, render_blocking: bool) -> Self {
        let cors = modifiers.and_then(|m| m.cross_origin).filter(|_| url.is_http());
        let options = modifiers.filter(|m| !m.is_empty()).and_then(|m| {
            let source = m.referrer_policy.map(|_| source.to_string());
            css::urls::UrlRequest::new(m.clone(), source.as_deref())
        });
        Self { url, render_blocking, cors, options }
    }

    fn key(&self, origin: &str) -> String {
        let key = css_key(&self.url, self.cors, origin);
        match &self.options {
            Some(options) => options.key(&key),
            None => key,
        }
    }
}

/// Keep the document as client for cookies, CORS and network policy. Only
/// the referrer of this request comes from the declaring sheet.
fn apply_css_referrer(request: &mut Request, options: Option<&css::urls::UrlRequest>) {
    let Some(options) = options else { return };
    if let Some(policy) = options.modifiers.referrer_policy.and_then(net::ReferrerPolicy::parse) {
        request.referrer_policy = policy;
        if let Some(source) = &options.source {
            request.referer = Url::parse_absolute(source).filter(Url::is_http);
        }
    }
}

/// Check integrity before decoding or exposing any bytes. An opaque
/// response cannot be tested for a matching digest.
fn css_integrity(options: Option<&css::urls::UrlRequest>, response: &Response, readable: impl FnOnce() -> bool) -> bool {
    options.and_then(|o| o.modifiers.integrity.as_deref()).is_none_or(|meta| {
        sri_allows(meta, response.status != 0 && readable(), &response.body)
    })
}

/// Keep request options with an image through discovery, deferral and
/// decoding. A layout key is never parsed back into a network address.
struct ImageRequest {
    url: Url,
    cors: Option<bool>,
    options: Option<Arc<css::urls::UrlRequest>>,
}

impl ImageRequest {
    fn new(url: Url, cors: Option<bool>) -> Self {
        Self { url, cors, options: None }
    }

    fn css(source: &rabbithole_style::ImageUrl, mask: bool) -> Option<Self> {
        let url = Url::parse_absolute(source)?;
        if url.scheme == "javascript" { return None; }
        let options = source.options().cloned();
        let cors = options.as_ref().and_then(|o| o.modifiers.cross_origin).or(mask.then_some(false));
        Some(Self { url, cors, options })
    }

    fn key(&self, loader: &Loader) -> String {
        loader.css_variant_key(loader.image_key(&self.url.to_string(), self.cors), self.options.as_deref())
    }
}

/// One document's subresource fetches not yet reported to its Resource
/// Timing: filled by the fetchers bound to the document, drained by its
/// script tick, and gone with it. A fetcher bound to no document reports
/// nothing.
pub type ResourceTimings = Arc<Mutex<TimingQueue>>;

/// A document's pending timing records (dereferences to them) and which of
/// its requests it may not know of.
#[derive(Default)]
pub struct TimingQueue {
    events: Vec<rabbithole_net::TimingEvent>,
    /// URLs named by style sheets the document may not read.
    unreadable: HashSet<String>,
    /// Those among them that an element of the document asked for itself.
    own: HashSet<String>,
    /// The sheets already noted, by cache key: which one, and whether it was
    /// unreadable.
    noted: HashMap<String, (std::sync::Weak<CssSheet>, bool)>,
    /// The `<style>` texts whose imports are all noted.
    noted_inline: HashSet<u64>,
}

impl std::ops::Deref for TimingQueue {
    type Target = Vec<rabbithole_net::TimingEvent>;
    fn deref(&self) -> &Self::Target {
        &self.events
    }
}

impl std::ops::DerefMut for TimingQueue {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.events
    }
}

impl TimingQueue {
    /// Note that an element of the document asks for `url`.
    pub(crate) fn asked_by_element(&mut self, url: &Url) {
        self.own.insert(url.without_fragment().to_string());
    }

    /// Whether a request is one only an unreadable style sheet made (CSS
    /// images, fonts and `@import`: the document learns nothing of them).
    fn hidden(&self, url: &Url, dest: Destination) -> bool {
        if !matches!(dest, Destination::Image | Destination::Font | Destination::Style) {
            return false;
        }
        let url = url.without_fragment().to_string();
        self.unreadable.contains(&url) && !self.own.contains(&url)
    }
}

/// Make `fetcher` report its requests to the document owning `queue`.
pub(crate) fn report_timings_to(fetcher: &mut Fetcher, queue: &ResourceTimings) {
    let queue = queue.clone();
    let signal = fetcher.signal.clone();
    // One append per subresource fetch; fetch()/XHR (reported by
    // script) and navigations are skipped.
    fetcher.timing = Some(rabbithole_net::TimingObserver(Arc::new(move |event: rabbithole_net::TimingEvent| {
        if !event.beacon && matches!(event.dest, rabbithole_net::Destination::Empty | rabbithole_net::Destination::Document | rabbithole_net::Destination::SharedWorker) {
            return;
        }
        // Downloads never create a new frame document or a timing
        // entry, even when the response arrives before the load task.
        if matches!(event.dest, Destination::IFrame | Destination::Frame)
            && is_download(event.content_disposition.as_deref(), &event.content_type) {
            return;
        }
        let mut queue = queue.lock().unwrap();
        if queue.hidden(&event.request_url, event.dest) {
            return;
        }
        if queue.len() >= 1024 {
            queue.remove(0);
        }
        queue.push(event);
        drop(queue);
        if let Some(signal) = &signal {
            signal.notify();
        }
    })));
}

/// CSS Values 4 §4.5.2: an empty CSS URL is invalid. The generic URL
/// resolver would turn it into a request for the importing sheet or page.
fn css_import_url(base: &Url, href: &str) -> Option<Url> {
    if href.is_empty() { None } else { base.join(href) }
}

/// A stylesheet element refused by Content Security Policy or Subresource
/// Integrity (see `Loader::collect_stylesheets_with`).
pub(crate) struct StyleRefusal {
    pub node: NodeId,
    /// The sheet is dropped (a report-only violation does not block).
    pub blocked: bool,
    /// A CSP violation (enforced or report-only) must be reported; false
    /// for an integrity failure.
    pub csp: bool,
    /// The refused request: of a `<link>`, or of a sheet that the element's
    /// sheet imports (which does not drop the element's own).
    pub url: Option<Url>,
    /// The `<style>` element's text.
    pub source: String,
    /// Identifies the refused content (URL or text) for de-duplication.
    pub key: u64,
    /// What to report, when asking again about `url` would not tell: an
    /// import has no nonce, and a response has the way it came.
    pub violations: Vec<rabbithole_net::csp::Violation>,
}

/// A stylesheet or style attribute violation to report at its element.
pub(crate) struct StyleViolation {
    pub node: NodeId,
    pub effective: &'static str,
    pub url: Option<Url>,
    /// Inline source.
    pub source: String,
    /// See [`StyleRefusal::violations`].
    pub found: Vec<rabbithole_net::csp::Violation>,
}

/// The document whose sheets import others, as [`Loader::resolve_imports`]
/// needs it.
struct ImportsFor<'a> {
    env: MediaEnv,
    quirks: bool,
    csp: &'a [rabbithole_net::csp::Policy],
    /// The element of the sheet, if it has one, for the reports.
    owner: Option<NodeId>,
    refused: &'a std::cell::RefCell<Vec<StyleRefusal>>,
}

impl ImportsFor<'_> {
    /// Whether an import of `url` may go on with `violations`, which are kept
    /// for the reports.
    fn allows(&self, url: &Url, violations: Vec<rabbithole_net::csp::Violation>) -> bool {
        let allowed = !refuses(&violations);
        if let Some(node) = self.owner.filter(|_| !violations.is_empty()) {
            let key = hash_of(&("import", url.to_string()));
            self.refused.borrow_mut().push(StyleRefusal { node, blocked: false, csp: true, url: Some(url.clone()), source: String::new(), key, violations });
        }
        allowed
    }
}

/// Whether one of `violations` is of a policy that is enforced.
fn refuses(violations: &[rabbithole_net::csp::Violation]) -> bool {
    violations.iter().any(|v| !v.report_only)
}

/// The `style-src-elem` violations of an `@import` of `url`: the nonce and the
/// hashes of the element are for its own sheet.
fn import_violations(csp: &[rabbithole_net::csp::Policy], url: &Url) -> Vec<rabbithole_net::csp::Violation> {
    rabbithole_net::csp::check_url(csp, "style-src-elem", url, false)
}

fn hash_of<T: std::hash::Hash + ?Sized>(v: &T) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// The page's Content Security Policy list: its header policies and the
/// `<meta http-equiv>` policies among the children of `<head>`. Empty, after
/// a header check and a walk of `<head>`'s children, for most pages.
pub(crate) fn page_csp(page: &Page) -> Vec<rabbithole_net::csp::Policy> {
    page_csp_ordered(page).0
}

/// [`page_csp`], with the number of header policies (they come first) and
/// the first `<meta>` element that delivered a policy: a `<meta>` policy
/// only applies to the nodes the parser created after it.
pub(crate) fn page_csp_ordered(page: &Page) -> (Vec<rabbithole_net::csp::Policy>, usize, Option<NodeId>) {
    use rabbithole_net::csp::parse_header;
    // A blank or srcdoc document's 'self' is its origin, or (sandboxed into
    // an opaque one) its creator's URL, as the policy it inherits has it.
    let own = crate::frames::inherited_url(page);
    let blank_base = (page.url.is_blank_document() && page.base_url.is_http()).then_some(&page.base_url);
    let self_url = own.as_ref().unwrap_or_else(|| page.srcdoc.as_ref().map_or(blank_base.unwrap_or(&page.url), |s| &s.fallback_base));
    let mut out: Vec<rabbithole_net::csp::Policy> = page.csp_headers.iter().flat_map(|(value, report_only)| parse_header(value, self_url, *report_only)).collect();
    let header_len = out.len();
    let first_meta = meta_csp(&page.doc, self_url, &mut out);
    (out, header_len, first_meta)
}

/// Add the policies of the `<meta http-equiv>` children of the `<head>` of
/// `doc` to `out`; the first element that has one.
fn meta_csp(doc: &Document, self_url: &Url, out: &mut Vec<rabbithole_net::csp::Policy>) -> Option<NodeId> {
    use rabbithole_net::csp::parse_header;
    let mut first_meta = None;
    let head = doc.child_elements(Document::ROOT).next().and_then(|html| doc.child_elements(html).find(|&c| doc.is_element(c, "head")));
    if let Some(head) = head {
        for n in doc.child_elements(head) {
            if doc.is_element(n, "meta") && doc.attr(n, "http-equiv").is_some_and(|v| v.trim().eq_ignore_ascii_case("content-security-policy")) {
                if let Some(content) = doc.attr(n, "content") {
                    let before = out.len();
                    out.extend(parse_header(content, self_url, false));
                    if out.len() > before && first_meta.is_none() {
                        first_meta = Some(n);
                    }
                }
            }
        }
    }
    first_meta
}

/// Original document resource and about base URL of a loaded srcdoc.
struct SrcdocDocument {
    html: String,
    fallback_base: Url,
}

/// Everything needed to build a [`Page`]; plain data, `Send`.
pub struct LoadedPage {
    pub url: Url,
    pub base_url: Url,
    srcdoc: Option<Arc<SrcdocDocument>>,
    /// Who made this `about:` or `data:` document, when its loader knew. Its base
    /// address does not say so: any `<base>` changes that.
    made_by: Option<Initiator>,
    /// See [`Page::local_files`].
    local_files: bool,
    pub doc: Document,
    pub title: String,
    pub status: u16,
    pub content_type: String,
    pub sheets: Vec<Stylesheet>,
    pub images: Vec<(NodeId, Arc<Image>)>,
    pub background_images: Vec<(String, Arc<Image>)>,
    pub fonts: Vec<LoadedFont>,
    pub scripts: Vec<ScriptSource>,
    /// Viewport used for media queries while discovering resources.
    pub viewport: Viewport,
    /// Only actual HTML responses, excluding the HTML wrappers for other media.
    phone_viewport: Option<PhoneViewport>,
    /// The response's `Referrer-Policy` header, if any.
    pub referrer_policy: Option<rabbithole_net::ReferrerPolicy>,
    /// `document.referrer`: what the document's request sent.
    pub referrer: String,
    /// The response's `Content-Security-Policy` (false) and
    /// `Content-Security-Policy-Report-Only` (true) header values.
    pub csp_headers: Vec<(String, bool)>,
    /// Stylesheet elements refused while loading (Subresource Integrity).
    pub(crate) style_refusals: Vec<StyleRefusal>,
    /// Images and fonts of its sheets that violate its policies.
    violations_found: Vec<sources::Found>,
    /// The response's `X-Frame-Options` header values joined with ", ".
    pub x_frame_options: Option<String>,
    /// The response's `Permissions-Policy` header values joined with ", ".
    pub permissions_policy: Option<String>,
    network_restrictions: rabbithole_net::local_network::Restrictions,
    /// The response's `Reporting-Endpoints` (name, absolute URL).
    pub reporting_endpoints: Vec<(String, String)>,
    /// The Resource Timing records of this document's own requests.
    pub resource_timings: ResourceTimings,
    /// The sandboxing the document was loaded under: its requests were made
    /// for it, and the page takes it.
    pub(crate) sandbox: frames::DocumentSandbox,
    /// See [`Loader::early`].
    early: Option<Arc<early::EarlyRequests>>,
    /// What its scripts' requests say of where they come from: the policy the
    /// document was loaded under and those of its elements.
    request_policy: (Option<rabbithole_net::ReferrerPolicy>, Arc<HashMap<String, rabbithole_net::ReferrerPolicy>>),
    /// Web fonts the first paint did not wait for, still on their way.
    pub(crate) pending_fonts: Option<resources::PendingFonts>,
    /// Style sheets not in use, which it did not wait for either.
    late_sheets: Vec<CssRequest>,
}

impl LoadedPage {
    /// A phone can turn while this document is loading.
    pub fn resize_phone(&mut self, phone: Option<PhoneViewport>) {
        self.phone_viewport = self.phone_viewport.and(phone);
    }

    /// The referrer of a document whose response no redirect loop wrote
    /// (`data:`, `blob:`, a service worker's): what `req` would send.
    pub fn set_referrer_of(&mut self, req: &Request) {
        self.referrer = req.referer.as_ref().and_then(|from| rabbithole_net::cors::referrer_for(from, &req.url, req.referrer_policy)).unwrap_or_default();
    }

    /// `loader` for requests made in this document's name after loading
    /// (deferred script downloads).
    pub fn bind_loader(&self, loader: &Loader) -> Loader {
        let mut loader = loader.clone();
        loader.report_to(&self.resource_timings);
        loader.sandbox = self.sandbox;
        loader.early = self.early.clone();
        (loader.referrer_policy, loader.element_referrer_policies) = self.request_policy.clone();
        if self.sandbox.opaque_origin {
            loader.initiator = Some(self.url.clone());
        }
        loader
    }
}

const MAX_IMPORT_DEPTH: usize = 4;

/// Largest image and font accepted.
const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_FONT_BYTES: usize = 8 * 1024 * 1024;

/// Largest external script body accepted.
const MAX_SCRIPT_BYTES: usize = 32 * 1024 * 1024;

/// Result of navigating to a URL: a page to display, or a download.
pub enum Loaded {
    Page(LoadedPage),
    /// The response is not displayable (binary, or `Content-Disposition:
    /// attachment`); the body is still unread so it can be streamed to disk.
    Download(StreamedResponse),
    /// The response asks to stay where one is (204 No Content, 205 Reset
    /// Content): no document comes of it.
    NoContent,
}

/// Is a navigation response saved instead of shown? `Content-Disposition:
/// attachment`, or a type the page cannot render. The one rule the loader
/// and the browser process (which decides for top-level navigations before
/// the renderer receives any body) share.
pub fn is_download(content_disposition: Option<&str>, content_type: &str) -> bool {
    content_disposition.is_some_and(|cd| cd.trim_start().to_ascii_lowercase().starts_with("attachment")) || !is_displayable(content_type)
}

/// Can a response of this content type be rendered as a page?
pub fn is_displayable(content_type: &str) -> bool {
    let ct = content_type.trim().to_ascii_lowercase();
    ct.is_empty()
        || ct.starts_with("text/")
        || ct.starts_with("image/")
        || ct.starts_with("application/xhtml")
        || ct.contains("json")
        || ct.contains("xml")
        || ct.contains("javascript")
        || ct.contains("ecmascript")
}

impl Default for Loader {
    fn default() -> Self {
        Loader {
            fetcher: Fetcher::default(),
            load_images: true,
            load_stylesheets: true,
            load_fonts: true,
            load_scripts: true,
            max_images: 120,
            max_background_images: 40,
            max_fonts: 24,
            icon: None,
            phone_viewport: None,
            device_pixel_ratio: 1.0,
            prefers_dark: false,
            initiator: None,
            timings: None,
            origin: None,
            sandbox: Default::default(),
            client: None,
            made_by: None,
            referrer_policy: None,
            element_referrer_policies: Arc::default(),
            csp: Arc::default(),
            prefetch_images: true,
            defer_offscreen_images: images::image_defer_default(),
            defer_scripts: false,
            embedded_in: Vec::new(),
            network_policy: Default::default(),
            blobs: Arc::default(),
            xml_documents: false,
            overlay_sites: Arc::default(),
            early: None,
            caches: Arc::new(Mutex::new(Caches::default())),
        }
    }
}

impl Loader {
    pub fn new() -> Loader {
        Loader::default()
    }

    /// Fetch and prepare a page. `url` may be anything a user would type.
    pub fn load(&self, url: &str, viewport: Viewport) -> Result<LoadedPage, EngineError> {
        let url = Url::parse(url).ok_or_else(|| EngineError::BadUrl(url.to_string()))?;
        if url.scheme == "about" {
            let html = match url.path.as_str() {
                "home" | "" => home::HOME_HTML,
                _ => "",
            };
            return Ok(self.load_html(html, url, viewport));
        }
        self.retry_failed_images();
        let resp = self.fetcher.fetch(&url)?;
        let mut page = self.load_response(resp, viewport);
        inherit_fragment(&mut page.url, &url);
        Ok(page)
    }

    /// Navigate with an arbitrary request (form POST, link with referer).
    /// Distinguishes pages from downloads.
    pub fn load_request(&self, req: &Request, viewport: Viewport) -> Result<Loaded, EngineError> {
        if !matches!(req.dest, Destination::Frame | Destination::IFrame) {
            self.retry_failed_images();
        }
        self.load_request_in_site(req, viewport, None)
    }

    fn load_request_in_site(&self, req: &Request, viewport: Viewport, frame_site: Option<&str>) -> Result<Loaded, EngineError> {
        if req.url.scheme == "about" {
            return self.load(&req.url.to_string(), viewport).map(Loaded::Page);
        }
        let stream = self.fetcher.request_stream(req)?;
        // Backstop before parsing, decoding or initiating any subresources.
        // In process mode the browser already stops at the redirect itself.
        if frame_site.is_some() && req.url.is_http() && !stream.url.is_http() {
            return Err(EngineError::Fetch("Unsupported frame response URL".into()));
        }
        if frame_site.is_some_and(|site| (stream.url.is_http() || stream.url.scheme == "file")
            && rabbithole_net::site_key(&stream.url) != site) {
            return Err(EngineError::Fetch(if req.method == "GET" && stream.url.is_http() {
                format!("{REMOTE_FRAME_REDIRECT}{}", stream.url)
            } else {
                "Unsupported cross-site frame redirect".into()
            }));
        }
        if matches!(stream.status, 204 | 205) {
            return Ok(Loaded::NoContent);
        }
        if is_download(stream.header("content-disposition"), &stream.content_type) {
            return Ok(Loaded::Download(stream));
        }
        // The app's documents are parsed while they come.
        let html = stream.content_type.trim_start().starts_with("text/html");
        let mut bound = self.bound_to_response(&stream.headers, &stream.url);
        bound.made_by = (stream.url.scheme == "data").then(|| req.client().clone());
        let mut arriving = (self.defer_scripts && html).then(|| early::Arriving::new(&bound, &stream.headers, &stream.url, stream.charset.as_deref(), viewport));
        let refused = !self.embedded_in.is_empty() && frames::refuses_embedding(&stream.url, &stream.headers, &self.embedded_in);
        let mut resp = stream.into_response_seen(self.fetcher.max_body, |bytes| {
            if let Some(arriving) = &mut arriving {
                arriving.push(bytes);
            }
        })?;
        if refused {
            // (Its place is taken by an empty document when it is installed.)
            resp.body.clear();
            resp.content_type = "text/html".into();
        }
        // An empty HTTP error in a frame is still a response. Keep its
        // final URL, status and embedding headers for the frame installer.
        if resp.status >= 400 && resp.body.is_empty()
            && !matches!(req.dest, Destination::Frame | Destination::IFrame) {
            return Err(EngineError::Fetch(format!("HTTP {}", resp.status)));
        }
        let sent = resp.header(rabbithole_net::SENT_REFERRER).is_some();
        let mut page = bound.load_response_bound(resp, viewport, arriving.and_then(early::Arriving::finish));
        inherit_fragment(&mut page.url, &req.url);
        if !sent {
            page.set_referrer_of(req);
        }
        Ok(Loaded::Page(page))
    }

    /// Turn an HTTP(-like) response into a page based on its content type.
    pub fn load_response(&self, resp: Response, viewport: Viewport) -> LoadedPage {
        self.bound_to_response(&resp.headers, &resp.url).load_response_bound(resp, viewport, None)
    }

    /// This loader for the document a response brings.
    fn bound_to_response(&self, headers: &[(String, String)], url: &Url) -> Loader {
        // Subresources follow the response's Referrer-Policy (a <meta
        // name=referrer> found while loading overrides it).
        let header_policy = rabbithole_net::ReferrerPolicy::from_headers(headers);
        // The response's own restrictions bind its document's first request.
        let sandbox = self.sandbox.restrict(frames::response_sandbox(headers, url));
        let load_scripts = self.load_scripts && !sandbox.scripts_disabled;
        let early = self.defer_scripts.then(Arc::default);
        // (A `data:` or `blob:` document has those of its creator too.)
        let mut csp = if matches!(url.scheme.as_str(), "about" | "data" | "blob") { self.csp.to_vec() } else { Vec::new() };
        csp.extend(frames::embedding_headers(headers).0.iter().flat_map(|(value, report_only)| rabbithole_net::csp::parse_header(value, url, *report_only)));
        let csp = Arc::new(csp);
        let mut bound = Loader { initiator: Some(url.clone()), origin: None, client: None, made_by: None, referrer_policy: header_policy, element_referrer_policies: Arc::default(), csp, sandbox, load_scripts, early, embedded_in: Vec::new(), ..self.clone() };
        bound.bind_network_policy(url, headers);
        bound
    }

    /// `parsed`: the document, if it was parsed while it arrived, and its
    /// encoding.
    fn load_response_bound(&self, resp: Response, viewport: Viewport, parsed: Option<(Document, &'static str)>) -> LoadedPage {
        let ct = resp.content_type.as_str();
        let url = resp.url.clone();
        let essence = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        let xml = matches!(essence.as_str(), "application/xhtml+xml" | "image/svg+xml") || (self.xml_documents && (essence == "text/xml" || essence == "application/xml" || (essence.ends_with("+xml") && essence.starts_with("application/"))))
            || (matches!(essence.as_str(), "text/xml" | "application/xml") && xml_root_is_xhtml(&resp.body));
        let phone = self.phone_viewport.filter(|_| url.scheme != "about"
            && matches!(essence.as_str(), "" | "text/html" | "application/xhtml+xml"));
        if let Some(view) = phone {
            rabbithole_css::media::set_device_size(Some(view.screen_css()));
        }
        let layout = |doc: &Document| phone.map_or(viewport, |v| v.for_document(doc).viewport);
        let mut page = if xml {
            let (text, encoding) = rabbithole_net::decode_text_with_encoding(&resp.body, resp.charset.as_deref());
            // Bytes invalid in the document's encoding are a fatal error.
            let mut doc = if rabbithole_net::charset::decodes_cleanly(&resp.body, encoding) {
                rabbithole_html::xml::parse_xml(&text)
            } else {
                rabbithole_html::xml::parser_error_document(&format!("invalid {encoding} byte sequence"))
            };
            doc.content_type = essence.clone();
            doc.character_set = encoding.to_string();
            let viewport = layout(&doc);
            self.load_document(doc, url, viewport)
        } else if phone.is_some() || ct.starts_with("text/html") || ct.starts_with("application/xhtml") || ct.is_empty() {
            let (mut doc, encoding) = parsed.unwrap_or_else(|| {
                let (html, encoding) = rabbithole_net::decode_text_with_encoding(&resp.body, resp.charset.as_deref());
                (rabbithole_html::parse_with_scripting(&html, self.load_scripts), encoding)
            });
            doc.character_set = encoding.to_string();
            let viewport = layout(&doc);
            self.load_document(doc, url, viewport)
        } else if ct.starts_with("image/") {
            let html = format!(
                "<html><head><title>{0}</title></head><body style=\"margin:0;background:#222;display:flex;align-items:center;justify-content:center;min-height:100vh\"><img src=\"{0}\" alt=\"image\"></body></html>",
                escape_html(&url.to_string())
            );
            self.load_html(&html, url, viewport)
        } else if ct.starts_with("text/") || ct.contains("json") || ct.contains("xml") || ct.contains("javascript") {
            let text = decode_text(&resp.body, resp.charset.as_deref());
            let html = format!(
                "<html><head><title>{}</title></head><body><pre style=\"white-space:pre-wrap;overflow-wrap:anywhere\">{}</pre></body></html>",
                escape_html(&url.to_string()),
                escape_html(&text)
            );
            self.load_html(&html, url, viewport)
        } else {
            let html = format!(
                "<html><head><title>Download</title></head><body><h1>Cannot display this content</h1><p><code>{}</code> ({} bytes) is of type <code>{}</code>.</p></body></html>",
                escape_html(&url.to_string()),
                resp.body.len(),
                escape_html(ct)
            );
            self.load_html(&html, url, viewport)
        };
        page.phone_viewport = phone;
        page.status = resp.status;
        page.referrer = resp.header(rabbithole_net::SENT_REFERRER).unwrap_or_default().to_string();
        page.referrer_policy = rabbithole_net::ReferrerPolicy::from_headers(&resp.headers);
        (page.csp_headers, page.x_frame_options) = frames::embedding_headers(&resp.headers);
        let policies: Vec<&str> = resp.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("permissions-policy")).map(|(_, v)| v.as_str()).collect();
        page.permissions_policy = (!policies.is_empty()).then(|| policies.join(", "));
        let endpoints: Vec<&str> = resp.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("reporting-endpoints")).map(|(_, v)| v.as_str()).collect();
        if !endpoints.is_empty() {
            page.reporting_endpoints = rabbithole_net::reporting::parse_reporting_endpoints(&endpoints.join(", "), &page.url).into_iter().map(|(n, u)| (n, u.to_string())).collect();
        }
        let essence = resp.content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if !essence.is_empty() && (essence.starts_with("text/html") || essence.contains("xml")) {
            page.doc.content_type = essence;
        }
        page.content_type = resp.content_type;
        page
    }

    /// Prepare a page from HTML source with the given document URL.
    pub fn load_html(&self, html: &str, url: Url, viewport: Viewport) -> LoadedPage {
        // With scripting on, `<noscript>` content is raw text (HTML spec).
        let doc = rabbithole_html::parse_with_scripting(html, self.load_scripts);
        self.load_document(doc, url, viewport)
    }

    /// Prepare a page from HTML source of an `iframe srcdoc` document: its
    /// URL is about:srcdoc and its fallback base URL the parent's, so that
    /// relative subresource URLs resolve (HTML "fallback base URL").
    pub fn load_srcdoc(&self, html: &str, url: Url, fallback_base: Url, viewport: Viewport) -> LoadedPage {
        let doc = rabbithole_html::parse_with_scripting(html, self.load_scripts);
        let srcdoc = (url.scheme == "about" && url.path == "srcdoc").then(|| {
            Arc::new(SrcdocDocument { html: html.to_string(), fallback_base: fallback_base.clone() })
        });
        let mut loaded = self.load_document_with_base(doc, url, Some(fallback_base), viewport);
        loaded.srcdoc = srcdoc;
        loaded.made_by = self.client.clone();
        loaded
    }

    /// Prepare a page from a parsed document (HTML or XML).
    pub fn load_document(&self, doc: Document, url: Url, viewport: Viewport) -> LoadedPage {
        self.load_document_with_base(doc, url, None, viewport)
    }

    fn load_document_with_base(&self, doc: Document, url: Url, fallback_base: Option<Url>, viewport: Viewport) -> LoadedPage {
        // The document's referrer policy: its <meta name=referrer>, else
        // the response's (bound by `load_response`); documents with a local
        // scheme (about:srcdoc, about:blank, data:) inherit their creator's.
        let same_load = self.initiator.as_ref() == Some(&url) || matches!(url.scheme.as_str(), "about" | "data" | "blob");
        let inherited = if same_load { self.referrer_policy } else { None };
        let fallback = fallback_base.as_ref().unwrap_or(&url);
        let base = doc.find_element("base").and_then(|b| doc.attr(b, "href")).and_then(|h| fallback.join(h)).unwrap_or_else(|| fallback.clone());
        // An about:srcdoc document's requests come from its creator.
        let srcdoc = url.scheme == "about" && url.path == "srcdoc";
        let initiator = if srcdoc && fallback_base.as_ref().is_some_and(|b| b.is_http() || b.scheme == "file") { fallback_base.clone() } else { Some(url.clone()) };
        // A file: document is local, an about: one inherits from the loader's
        // document (the operator's own for a top level one), no other is.
        let mut fetcher = self.fetcher.clone();
        fetcher.local_files = match url.scheme.as_str() {
            "file" => LocalFiles::Document,
            "about" | "rabbithole" if self.fetcher.local_files != LocalFiles::Refused => LocalFiles::Document,
            _ => LocalFiles::Refused,
        };
        // The requests made while loading belong to the new document.
        let resource_timings = self.early.as_ref().map_or_else(ResourceTimings::default, |early| early.timings.clone());
        report_timings_to(&mut fetcher, &resource_timings);
        let client = if self.sandbox.opaque_origin {
            // An opaque origin makes its markup's requests as such, before
            // there is a page to ask.
            let creator = match url.scheme.as_str() {
                "about" => self.client.as_ref().and_then(Initiator::creator).cloned(),
                "data" => self.made_by.as_ref().and_then(Initiator::creator).cloned(),
                _ => initiator.clone().filter(Url::is_http),
            };
            Some(Initiator::Opaque(creator))
        } else {
            match url.scheme.as_str() {
                // An about: document's requests are its creator's.
                "about" => self.client.clone(),
                "data" => self.made_by.as_ref().map(|maker| Initiator::Opaque(maker.creator().filter(|url| url.is_http()).cloned())),
                "blob" => Some(Initiator::page(&url.origin()).unwrap_or_default()),
                _ => None,
            }
        };
        let mut bound = Loader {
            fetcher,
            timings: Some(resource_timings.clone()),
            initiator,
            origin: None,
            client,
            referrer_policy: document_referrer_policy(&doc).or(inherited),
            element_referrer_policies: Arc::new(element_referrer_policies(&doc, &base)),
            ..self.clone()
        };
        // Synthetic documents such as srcdoc have no HTTP response.
        if bound.network_policy.has_container() { bound.bind_network_policy(&url, &[]); }
        let local = matches!(url.scheme.as_str(), "about" | "data" | "blob");
        let mut loaded = bound.load_bound_document(doc, url, fallback_base, viewport);
        loaded.resource_timings = resource_timings;
        // Documents with a local scheme (about:srcdoc, data:) keep the
        // policy they inherited for their own scripts' requests too.
        if local {
            loaded.referrer_policy = loaded.referrer_policy.or(inherited);
        }
        loaded
    }

    fn load_bound_document(&self, doc: Document, url: Url, fallback_base: Option<Url>, viewport: Viewport) -> LoadedPage {
        let title = doc.title().unwrap_or_default();
        let fallback = fallback_base.as_ref().unwrap_or(&url);
        let base_url = doc
            .find_element("base")
            .and_then(|b| doc.attr(b, "href"))
            .and_then(|h| fallback.join(h))
            .unwrap_or_else(|| fallback.clone());

        let debug = std::env::var("RH_DEBUG_FETCH").is_ok();
        let t = std::time::Instant::now();
        let mut style_refusals = Vec::new();
        rabbithole_css::media::set_device_pixel_ratio(self.device_pixel_ratio);
        rabbithole_css::media::set_color_scheme(rabbithole_css::media::ColorScheme::new(self.prefers_dark, None));
        let env = media_env(viewport, self.load_scripts);
        let mut csp = self.csp.to_vec();
        let self_url = if url.is_inherited_document() { fallback } else { &url };
        meta_csp(&doc, self_url, &mut csp);
        let mut late_sheets = Vec::new();
        let wait = if self.defer_scripts { Wait::InUse(&mut late_sheets) } else { Wait::All };
        let sheets = self.collect_stylesheets_with(&doc, &base_url, env, wait, None, &csp, &mut style_refusals);
        if debug {
            eprintln!("[load] stylesheets {:?}", t.elapsed());
        }

        // A throw-away cascade on this thread to discover referenced
        // resources (background images, web fonts). Styles are recomputed
        // by the engine on the UI thread.
        let base_str = base_url.to_string();
        let opts = StyleOptions {
            state: &MatchState::default(),
            resolve_url: &|base, raw| resolve_url(base, raw),
            document_base: &base_str,
        };
        let t = std::time::Instant::now();
        let styles = {
            // Resource discovery has no document font view yet, and may run
            // on the same thread as a retained page's synchronous load.
            let _font_units = rabbithole_style::values::scope_unit_fonts(None, Vec::new());
            // Only the properties that reference resources (and `display`,
            // which hides them) are needed here: the other declarations
            // are left out of this cascade.
            let cascade = |prune: bool| match discovery_sheets(&doc, &sheets, prune) {
                Some(discovery) => rabbithole_style::style_tree_with(&doc, &discovery, &env, &opts),
                // Nothing to discover: no element is looked at.
                None => StyledTree::empty(),
            };
            let styles = cascade(true);
            if verify_discovery() {
                let all = cascade(false);
                let (a, b) = (discovered(&doc, &styles), discovered(&doc, &all));
                if a != b {
                    panic!("RH_VERIFY_DISCOVERY: {url}: pruned discovery found {a:?}, complete discovery {b:?}");
                }
            }
            styles
        };
        if debug {
            eprintln!("[load] discovery cascade {:?}", t.elapsed());
        }
        let t = std::time::Instant::now();
        let images = if self.load_images && self.prefetch_images { self.load_images(&doc, &styles, &base_url, viewport, &csp) } else { Vec::new() };
        if debug {
            eprintln!("[load] images {:?}", t.elapsed());
        }
        let t = std::time::Instant::now();
        let sources = Sources::new(&csp);
        let background_images = if self.load_images && self.prefetch_images { self.load_background_images(&styles, &sources) } else { Vec::new() };
        if debug {
            eprintln!("[load] background images {:?}", t.elapsed());
        }
        let t = std::time::Instant::now();
        // A progressive loader paints without waiting for slow fonts.
        let (fonts, pending_fonts) = if !self.load_fonts {
            (Vec::new(), None)
        } else if self.defer_scripts {
            self.fonts_for_first_paint(&doc, &styles, &sources)
        } else {
            (self.load_fonts(&doc, &styles, &sources), None)
        };
        if debug {
            eprintln!("[load] fonts {:?}", t.elapsed());
        }
        let t = std::time::Instant::now();
        let scripts = if !self.load_scripts {
            Vec::new()
        } else if self.defer_scripts {
            self.plan_scripts(&doc, fallback)
        } else {
            self.collect_scripts(&doc, fallback)
        };
        if debug {
            eprintln!("[load] scripts {:?}", t.elapsed());
        }
        let pending_faces = pending_fonts.as_ref().map_or(&[][..], |p| p.faces());
        let css_font_faces = css_font_faces(&styles.font_faces, &fonts, &HashSet::new(), pending_faces);
        drop(styles);
        let mut doc = doc;
        if let Some(inherited) = fallback_base.filter(|_| url.is_inherited_document()) {
            doc.fallback_base = Some(inherited.to_string());
        }
        doc.css_font_faces = css_font_faces;

        LoadedPage {
            sandbox: self.sandbox,
            pending_fonts,
            late_sheets,
            url,
            base_url,
            srcdoc: None,
            made_by: self.made_by.clone(),
            local_files: self.fetcher.local_files != LocalFiles::Refused,
            doc,
            title,
            status: 200,
            content_type: "text/html".into(),
            sheets,
            images,
            background_images,
            fonts,
            scripts,
            viewport,
            phone_viewport: None,
            referrer_policy: None,
            csp_headers: Vec::new(),
            style_refusals,
            violations_found: sources.take(),
            x_frame_options: None,
            permissions_policy: None,
            network_restrictions: self.network_policy.restrictions,
            reporting_endpoints: Vec::new(),
            referrer: String::new(),
            resource_timings: ResourceTimings::default(),
            early: self.early.clone(),
            request_policy: (self.referrer_policy, self.element_referrer_policies.clone()),
        }
    }

    // ------------------------------------------------------------ styles

    pub(crate) fn collect_stylesheets(&self, doc: &Document, base: &Url, env: MediaEnv, origin: Option<&Url>, csp: &[rabbithole_net::csp::Policy], refused: &mut Vec<StyleRefusal>) -> Vec<Stylesheet> {
        self.collect_stylesheets_with(doc, base, env, Wait::All, origin, csp, refused)
    }

    /// [`Loader::collect_stylesheets`] without waiting for the network:
    /// linked HTTP(S) sheets not fetched yet are left out and listed in
    /// `deferred` (to fetch in the background; see `resources`).
    pub(crate) fn collect_stylesheets_deferred(&self, doc: &Document, base: &Url, env: MediaEnv, deferred: &mut Vec<CssRequest>, origin: Option<&Url>, csp: &[rabbithole_net::csp::Policy], refused: &mut Vec<StyleRefusal>) -> Vec<Stylesheet> {
        self.collect_stylesheets_with(doc, base, env, Wait::None(deferred), origin, csp, refused)
    }

    /// `origin`: the document's URL (default: the loader's initiator), for
    /// the same-origin test of Subresource Integrity. With `csp`, `<style>`
    /// and `<link>` elements it refuses are left out (links are not even
    /// fetched) and listed in `refused`, as are sheets failing integrity.
    fn collect_stylesheets_with(&self, doc: &Document, base: &Url, env: MediaEnv, wait: Wait, origin: Option<&Url>, csp: &[rabbithole_net::csp::Policy], refused: &mut Vec<StyleRefusal>) -> Vec<Stylesheet> {
        // A restricted context loads a document's sheets in its name, so that
        // a web page's requests never pass for the operator's.
        if let Some(document) = origin.filter(|o| self.fetcher.net.access().is_some() && self.initiator.as_ref() != Some(*o)) {
            let bound = Loader { initiator: Some(document.clone()), ..self.clone() };
            return bound.collect_stylesheets_with(doc, base, env, wait, origin, csp, refused);
        }
        #[derive(Clone, PartialEq, Eq, Hash)]
        enum Src {
            /// Text, media and whether it parses in quirks mode (a sheet of
            /// a quirks document; never a constructed one).
            Inline(String, Option<String>, bool),
            Link(Url, Option<String>, Option<bool>),
            /// The `@font-face` rules of `document.fonts`.
            ScriptFaces(String),
        }
        // (source, shadow root scope or None for the document, element)
        let mut sources: Vec<(Src, Option<NodeId>, Option<NodeId>)> = Vec::new();
        // `<link>` elements with integrity metadata.
        let mut link_integrity: HashMap<NodeId, String> = HashMap::new();
        // Alternate style sheets nobody enabled: fetched, not applied.
        let mut unapplied: std::collections::HashSet<NodeId> = Default::default();
        let quirks = doc.quirks_mode == rabbithole_dom::QuirksMode::Quirks;
        let mut scan = |root: NodeId, scope: Option<NodeId>, sources: &mut Vec<(Src, Option<NodeId>, Option<NodeId>)>, link_integrity: &mut HashMap<NodeId, String>| {
            for n in doc.descendants(root) {
                let Some(el) = doc.element(n) else { continue };
                // With scripting enabled `<noscript>` content is inert raw text
                // for a real HTML parser: its style sheets must not apply (sites
                // like Google put `div,span{display:none}` there).
                if matches!(el.tag.as_str(), "style" | "link") && self.load_scripts && in_noscript(doc, n) {
                    continue;
                }
                // A disabled link has no style sheet and requests none.
                if el.tag == "link" {
                    if el.attr("disabled").is_some() {
                        continue;
                    }
                    if el.attr("rel").is_some_and(|r| r.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("alternate")))
                        && !doc.enabled_sheet_links.contains(&n)
                    {
                        unapplied.insert(n);
                    }
                }
                if let Some((source, text)) = doc.sheet_overrides.get(&n).filter(|_| !unapplied.contains(&n)) {
                    // Sheet modified through the CSSOM (insertRule, ...).
                    if el.tag == "link" || *source == doc.text_content(n) {
                        let media = el.attr("media").map(|m| m.to_string());
                        sources.push((Src::Inline(text.clone(), media, quirks), scope, None));
                        continue;
                    }
                }
                match el.tag.as_str() {
                    // (A type other than text/css makes a style element
                    // hold no style sheet.)
                    "style" if el.attr("type").is_some_and(|t| !t.is_empty() && !t.eq_ignore_ascii_case("text/css")) => {}
                    "style" => {
                        let media = el.attr("media").map(|m| m.to_string());
                        sources.push((Src::Inline(doc.text_content(n), media, quirks), scope, Some(n)));
                    }
                    "link" => {
                        let rel = el.attr("rel").unwrap_or("").to_ascii_lowercase();
                        let is_sheet = rel.split_ascii_whitespace().any(|r| r == "stylesheet");
                        if !is_sheet || !self.load_stylesheets {
                            continue;
                        }
                        let Some(href) = el.attr("href") else { continue };
                        let Some(url) = base.join(href) else { continue };
                        let media = el.attr("media").map(|m| m.to_string());
                        if let Some(meta) = el.attr("integrity").filter(|m| !m.trim().is_empty()) {
                            link_integrity.insert(n, meta.to_string());
                        }
                        let cors = link_cors(&url, el.attr("crossorigin"));
                        sources.push((Src::Link(url, media, cors), scope, Some(n)));
                    }
                    _ => {}
                }
            }
            // Constructed sheets adopted by the document / shadow root
            // come after its own sheets.
            if let Some(list) = doc.adopted_styles.get(&root) {
                for text in list {
                    sources.push((Src::Inline(text.clone(), None, false), scope, None));
                }
            }
        };
        scan(Document::ROOT, None, &mut sources, &mut link_integrity);
        if let Some(list) = doc.adopted_styles.get(&Document::SCRIPT_FONT_FACES) {
            for text in list {
                sources.push((Src::ScriptFaces(text.clone()), None, None));
            }
        }
        // (Last: script registrations take precedence over `@property`.)
        if let Some(list) = doc.adopted_styles.get(&Document::SCRIPT_PROPERTIES) {
            for text in list {
                sources.push((Src::Inline(text.clone(), None, false), None, None));
            }
        }
        for root in doc.connected_shadow_roots() {
            scan(root, Some(root), &mut sources, &mut link_integrity);
        }

        sources.retain(|(src, ..)| !matches!(src, Src::Link(url, ..) if !self.may_use(url)));

        // Content Security Policy (`style-src-elem`): refused elements are
        // dropped before anything is fetched.
        if !csp.is_empty() {
            sources.retain(|(src, _, elem)| {
                let Some(n) = *elem else { return true };
                let nonce = doc.attr(n, "nonce");
                let (violations, url, text) = match src {
                    Src::Inline(text, ..) => {
                        let hash = |alg: &str| rabbithole_script::digest_base64(alg, text.as_bytes());
                        (rabbithole_net::csp::check_inline(csp, "style-src-elem", nonce, &hash), None, text.clone())
                    }
                    // (Elements only: this source has none.)
                    Src::ScriptFaces(_) => return true,
                    Src::Link(url, ..) => (rabbithole_net::csp::check_style_element(csp, url, nonce, false), Some(url.clone()), String::new()),
                };
                if violations.is_empty() {
                    return true;
                }
                let blocked = refuses(&violations);
                let key = match &url {
                    Some(u) => hash_of(&u.to_string()),
                    None => hash_of(&text),
                };
                refused.push(StyleRefusal { node: n, blocked, csp: true, url, source: text, key, violations: Vec::new() });
                !blocked
            });
        }

        // The initial scan sees parser-created sheets. A later scan after
        // a DOM mutation needs an explicit blocking token in the head.
        let blocking = |elem: Option<NodeId>| elem.is_some_and(|n| {
            rabbithole_script::element_render_blocking(doc, n, origin.is_none())
                && sheet_applies(doc, n, &env, self.device_pixel_ratio)
        });
        // A sheet for print or another screen, or an alternate one.
        let idle = |elem: Option<NodeId>| elem.is_some_and(|n| !sheet_applies(doc, n, &env, self.device_pixel_ratio));
        let css_origin = self.css_origin();
        let mut to_fetch: Vec<CssRequest> = Vec::new();
        let mut in_use: HashSet<String> = HashSet::new();
        {
            let mut caches = self.caches.lock().unwrap();
            for (s, _, elem) in &sources {
                if let Src::Link(u, _, cors) = s {
                    let key = css_key(u, *cors, &css_origin);
                    // The raw body of a sheet with integrity metadata is
                    // kept: one cached without it is fetched again.
                    let mut missing = !caches.css.contains_key(&key);
                    if !link_integrity.is_empty() && elem.is_some_and(|n| link_integrity.contains_key(&n)) {
                        caches.css_want_integrity.insert(key.clone());
                        missing |= caches.css.get(&key).is_some_and(|sheet| !sheet.failed && sheet.raw.is_none());
                    }
                    if missing && !idle(*elem) {
                        in_use.insert(key.clone());
                    }
                    if missing && !to_fetch.iter().any(|x| css_key(&x.url, x.cors, &css_origin) == key) {
                        to_fetch.push(CssRequest { url: u.clone(), render_blocking: blocking(*elem), cors: *cors, options: None });
                    }
                }
            }
        }
        let (deferred, all) = match wait {
            Wait::All => (None, false),
            Wait::InUse(deferred) => (Some(deferred), false),
            Wait::None(deferred) => (Some(deferred), true),
        };
        if let Some(deferred) = deferred {
            to_fetch.retain(|u| {
                let later = u.url.is_http() && (all || !in_use.contains(&css_key(&u.url, u.cors, &css_origin)));
                if later {
                    deferred.push(u.clone());
                }
                !later
            });
        }
        self.fetch_css_into_cache(&to_fetch);

        let mut sheets: Vec<Stylesheet> = Vec::new();
        // A <base> can change how a URL resolves, but an inline sheet
        // still refers from the document, including on a later restyle.
        let document = origin.or(self.initiator.as_ref()).unwrap_or(base);
        let import_key = format!("{} ", quirks as u8);
        let inline_key = format!("{import_key}{base}");
        // A constructed sheet of a quirks document must not share the parse
        // of a `<style>` with the same text.
        let constructed_key = quirks.then(|| format!("constructed {inline_key}"));
        let base_str = base.to_string();
        // Shadow trees of the same component share their sheets: parse each
        // (source) once and list every shadow root it is scoped to.
        let mut shadow_sheet_of: std::collections::HashMap<Src, usize> = std::collections::HashMap::new();
        // Identical sources (the same `<style>` text twice) get distinct
        // ids: the style engine tells sheets apart by id.
        let mut occurrences: HashMap<Src, u32> = HashMap::new();
        for (place, (s, scope, elem)) in sources.into_iter().enumerate() {
            if elem.is_some_and(|n| unapplied.contains(&n)) {
                continue;
            }
            if let Some(root) = scope {
                if let Some(&i) = shadow_sheet_of.get(&s) {
                    sheets[i].shadow_scopes.push(root);
                    sheets[i].shadow_places.push(place);
                    continue;
                }
            }
            if let Src::Inline(text, ..) = &s {
                self.note_inline_imports(text, base, document);
            }
            let imports_refused = std::cell::RefCell::new(Vec::new());
            let imports_for = ImportsFor { env, quirks, csp, owner: elem, refused: &imports_refused };
            // The thread's parse cache outlives the loader. Never put
            // resolved @imports there: their bytes and permissions belong
            // to this document's resource cache, even on a text hit.
            let parse = |text: &str, media: Option<&str>, key: &str, quirk: bool, external: Option<&Url>| {
                let url = external.unwrap_or(base);
                let imports = may_import(text);
                let mut sheet = parsed_sheet_cached(text, media, key, || {
                    let mut sheet = rabbithole_css::parse_stylesheet_in(text, quirk);
                    sheet.base_url = Some(url.to_string());
                    if imports { sheet } else { wrap_media(sheet, media) }
                });
                if !imports { return sheet; }
                self.resolve_imports(&mut sheet, url, external.unwrap_or(document), 0, blocking(elem), &imports_for);
                wrap_media(sheet, media)
            };
            let parsed = match &s {
                Src::ScriptFaces(text) => Some(parsed_sheet_cached(text, None, "script-faces", || rabbithole_css::parse_stylesheet(text))),
                Src::Inline(text, media, quirk) => {
                    let key = constructed_key.as_deref().filter(|_| !*quirk).unwrap_or(&inline_key);
                    Some(parse(text, media.as_deref(), key, *quirk, None))
                }
                Src::Link(url, media, cors) => {
                    let key = css_key(url, *cors, &css_origin);
                    let entry = self.caches.lock().unwrap().css.get(&key).cloned();
                    if let Some(sheet) = &entry {
                        self.note_sheet_requests(url, *cors, sheet, 0);
                    }
                    let mut text = entry.as_ref().and_then(|sheet| sheet.applicable(quirks, &css_origin));
                    // Content Security Policy, for where the response came from.
                    if let (Some(sheet), Some(n)) = (&entry, elem) {
                        let violations = sheet.redirect_violations(csp, url, doc.attr(n, "nonce"));
                        if !violations.is_empty() {
                            let blocked = refuses(&violations);
                            refused.push(StyleRefusal { node: n, blocked, csp: true, url: Some(url.clone()), source: String::new(), key: hash_of(&("redirect", url.to_string())), violations });
                            if blocked {
                                text = None;
                            }
                        }
                    }
                    // Subresource Integrity.
                    if let (Some(sheet), Some(meta)) = (entry.filter(|sheet| !sheet.failed && text.is_some()), elem.and_then(|n| link_integrity.get(&n))) {
                        let verdict = sheet.integrity(meta, sheet.readable_by(url, *cors, &css_origin, self.fetcher.local_files != LocalFiles::Refused));
                        if verdict != Some(true) {
                            // None: being fetched again (see above).
                            if verdict == Some(false) {
                                refused.push(StyleRefusal { node: elem.unwrap(), blocked: true, csp: false, url: Some(url.clone()), source: String::new(), key: hash_of(&key), violations: Vec::new() });
                            }
                            text = None;
                        }
                    }
                    text.map(|text| parse(&text, media.as_deref(), &format!("link {import_key}{url}"), quirks, Some(url)))
                }
            };
            refused.append(&mut imports_refused.borrow_mut());
            if let Some(mut sheet) = parsed {
                sheet.source_id = {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    s.hash(&mut h);
                    self.load_stylesheets.hash(&mut h);
                    base_str.hash(&mut h);
                    sheet.rules.len().hash(&mut h);
                    if scope.is_none() {
                        let seen = occurrences.entry(s.clone()).or_insert(0);
                        if *seen > 0 {
                            seen.hash(&mut h);
                        }
                        *seen += 1;
                    }
                    // (An even id marks the `document.fonts` rules.)
                    if matches!(s, Src::ScriptFaces(_)) { (h.finish() & !1) | 2 } else { h.finish() | 1 }
                };
                // `@scope` without a root scopes to the owner's parent
                // (the host, when the owner is a shadow root's child).
                sheet.implicit_scope = elem.and_then(|e| doc.parent(e)).map(|p| if doc.is_shadow_root(p) { doc.shadow_host(p).unwrap_or(p) } else { p }).filter(|&p| p != Document::ROOT);
                if let Some(root) = scope {
                    sheet.shadow_scopes = vec![root];
                    sheet.shadow_places = vec![place];
                    shadow_sheet_of.insert(s, sheets.len());
                }
                sheets.push(sheet);
            }
        }
        sheets
    }

    /// Fetch stylesheets and (recursively) the sheets they `@import` into
    /// the cache, so that collecting them later does not wait for the
    /// network. Runs on a background thread. `csp`: the document's policies,
    /// which `urls` passed already.
    pub(crate) fn fetch_css_with_imports(&self, urls: &[CssRequest], env: MediaEnv, csp: &[rabbithole_net::csp::Policy]) {
        rabbithole_css::media::set_color_scheme(rabbithole_css::media::ColorScheme::new(self.prefers_dark, None));
        let mut level = urls.to_vec();
        for _ in 0..MAX_IMPORT_DEPTH {
            if level.is_empty() {
                break;
            }
            self.fetch_css_into_cache(&level);
            let origin = self.css_origin();
            let texts: Vec<_> = {
                let caches = self.caches.lock().unwrap();
                level.into_iter().filter_map(|r| {
                    let sheet = caches.css.get(&r.key(&origin))?;
                    // (Without the nonce of a `<link>`: at worst its imports wait for the collection.)
                    (!refuses(&sheet.redirect_violations(csp, &r.url, None))).then(|| (r, sheet.text.clone()))
                }).collect()
            };
            let mut next = Vec::new();
            for (parent, text) in texts {
                if !may_import(&text) {
                    continue;
                }
                for r in rabbithole_css::parse_stylesheet(&text).rules.iter() {
                    if let Rule::Import { href, modifiers, query, supported: true, .. } = r {
                        if let Some(url) = css_import_url(&parent.url, href).filter(|u| self.may_use(u) && !refuses(&import_violations(csp, u))) {
                            let render_blocking = parent.render_blocking && query.evaluate_dpr(&env, self.device_pixel_ratio);
                            next.push(CssRequest::import(url, &parent.url, modifiers.as_deref(), render_blocking));
                        }
                    }
                }
            }
            let caches = self.caches.lock().unwrap();
            let mut seen = HashSet::new();
            next.retain(|r| {
                let key = r.key(&origin);
                !caches.css.contains_key(&key) && seen.insert(key)
            });
            drop(caches);
            level = next;
        }
    }

    pub(crate) fn css_request_key(&self, request: &CssRequest) -> String {
        request.key(&self.css_origin())
    }

    /// The client origin of this loader's stylesheet requests.
    fn css_origin(&self) -> String {
        self.client_origin().unwrap_or_else(|| "null".into())
    }

    fn css_request(&self, url: &Url, render_blocking: bool, cors: Option<bool>) -> Request {
        let mut req = Request::get(url.clone()).with_dest(Destination::Style)
            .with_referrer_policy(self.subresource_policy(url)).with_render_blocking(render_blocking);
        if let Some(referrer) = self.initiator.clone() {
            req = req.with_referer(referrer);
        }
        let mut req = self.claim(req);
        if let Some(credentials) = cors {
            req.cors_from(credentials);
        }
        req
    }

    fn fetch_css_into_cache(&self, urls: &[CssRequest]) {
        if urls.is_empty() {
            return;
        }
        let origin = self.css_origin();
        // Duplicate requests share the one started by the first element.
        let mut seen = HashSet::new();
        let (items, requests): (Vec<_>, Vec<_>) = urls.iter().filter_map(|r| {
            let key = r.key(&origin);
            if !seen.insert(key.clone()) {
                return None;
            }
            let mut request = self.css_request(&r.url, r.render_blocking, r.cors);
            apply_css_referrer(&mut request, r.options.as_deref());
            Some(((key, r), request))
        }).unzip();
        let results = self.request_many(&self.fetcher, &requests, 6);
        let mut arrived = Vec::new();
        for ((key, item), r) in items.into_iter().zip(results) {
            let (u, cors) = (&item.url, item.cors);
            let sheet = match r {
                // Status 0 is an opaque answer, which no CORS request accepts.
                Ok((resp, urls)) if resp.status < 400 && (cors.is_none() || resp.status != 0)
                    && css_integrity(item.options.as_deref(), &resp, || {
                        let grant = cors.map(|c| (origin.clone(), c, net::cors_enforced()));
                        image_access(&resp, &urls, grant).readable_by(&origin, cors)
                    }) => {
                    let mime = resp.content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
                    let raw = self.caches.lock().unwrap().css_want_integrity.contains(&key).then(|| Arc::from(resp.body.as_slice()));
                    CssSheet {
                        text: Arc::from(rabbithole_net::decode_css(&resp.body, resp.charset.as_deref())),
                        failed: false,
                        wrong_type: u.is_http() && !mime.is_empty() && mime != "text/css",
                        // A CORS request that succeeded was allowed by every hop.
                        access: ImageAccess { origins: response_origins(&resp, &urls), cors: cors.map(|credentials| (origin.clone(), credentials, net::cors_enforced())) },
                        raw,
                        requests: Default::default(),
                    }
                }
                other => {
                    if std::env::var_os("RH_DEBUG_FETCH").is_some() {
                        match &other {
                            Ok((resp, _)) => eprintln!("[fetch] css {u}: HTTP {}", resp.status),
                            Err(e) => eprintln!("[fetch] css {u}: {e}"),
                        }
                    }
                    CssSheet { text: Arc::from(""), failed: true, wrong_type: false, access: ImageAccess { origins: vec!["null".into()], cors: None }, raw: None, requests: Default::default() }
                }
            };
            let sheet = Arc::new(sheet);
            self.caches.lock().unwrap().css.insert(key.clone(), sheet.clone());
            arrived.push((u, cors, sheet));
        }
        // All are cached before any is noted, as one may import another.
        for (url, cors, sheet) in arrived {
            self.note_sheet_requests(url, cors, &sheet, 0);
        }
    }

    /// Replace `@import` rules with the imported sheet's rules (wrapped in
    /// their media query), fetching as needed, up to a fixed depth. One that
    /// the document's policies refuse is not asked for, nor taken from the cache.
    fn resolve_imports(&self, sheet: &mut Stylesheet, sheet_url: &Url, source: &Url, depth: usize, blocking: bool, page: &ImportsFor) {
        if depth >= MAX_IMPORT_DEPTH || !self.load_stylesheets {
            Arc::make_mut(&mut sheet.rules).retain(|r| !matches!(r, Rule::Import { .. }));
            return;
        }
        let imports: Vec<_> = sheet.rules.iter().enumerate().filter_map(|(i, rule)| {
            let Rule::Import { href, modifiers, query, supported: true, .. } = rule else { return None };
            let url = css_import_url(sheet_url, href).filter(|u| self.may_use(u) && page.allows(u, import_violations(page.csp, u)))?;
            let blocking = blocking && query.evaluate_dpr(&page.env, self.device_pixel_ratio);
            let request = CssRequest::import(url, source, modifiers.as_deref(), blocking);
            Some((i, request))
        }).collect();
        if !sheet.rules.iter().any(|r| matches!(r, Rule::Import { supported: true, .. })) {
            return;
        }
        let to_fetch: Vec<_> = {
            let origin = self.css_origin();
            let caches = self.caches.lock().unwrap();
            imports.iter().filter(|(_, r)| !caches.css.contains_key(&r.key(&origin)))
                .map(|(_, r)| r.clone()).collect()
        };
        self.fetch_css_into_cache(&to_fetch);

        let mut new_rules = Vec::with_capacity(sheet.rules.len());
        let mut import_iter = imports.into_iter().peekable();
        for (i, rule) in Arc::unwrap_or_clone(std::mem::take(&mut sheet.rules)).into_iter().enumerate() {
            let request = import_iter.next_if(|(idx, _)| *idx == i).map(|(_, request)| request);
            let Rule::Import { query, layer, supported, .. } = rule else {
                new_rules.push(rule);
                continue;
            };
            if !supported {
                continue;
            }
            let loaded = request.and_then(|request| {
                let entry = self.caches.lock().unwrap().css.get(&self.css_request_key(&request)).cloned();
                let entry = entry.filter(|s| !s.failed)?;
                if !page.allows(&request.url, entry.redirect_violations(page.csp, &request.url, None)) {
                    return None;
                }
                let text = entry.applicable(page.quirks, &self.css_origin())?;
                Some((request, text))
            });
            let Some((request, text)) = loaded else {
                // The layer has its place in the order though the sheet did not load, or was
                // refused (CSS Cascade 5, "Importing Style Sheets": `@import`).
                if let Some(name) = &layer {
                    new_rules.push(rabbithole_css::import_into_layer(Vec::new(), name).0);
                }
                continue;
            };
            let url = request.url;
            let mut imported = rabbithole_css::parse_stylesheet_in(&text, page.quirks);
            imported.base_url = Some(url.to_string());
            self.resolve_imports(&mut imported, &url, &url, depth + 1, request.render_blocking, page);
            // Preserve the declaring sheet, not just resolved URL
            // strings: the source of a referrer is this sheet.
            let import_base = imported.base_url.map(String::into_boxed_str);
            let mut imported_rules = Arc::unwrap_or_clone(imported.rules);
            if let Some(name) = &layer {
                let (declaration, rules) = rabbithole_css::import_into_layer(imported_rules, name);
                new_rules.push(declaration);
                imported_rules = rules;
            }
            new_rules.push(Rule::Media { query, import_base, rules: imported_rules });
        }
        sheet.rules = Arc::new(new_rules);
    }

    // ------------------------------------------------------------ images

    fn load_images(&self, doc: &Document, styles: &StyledTree, base: &Url, viewport: Viewport, csp: &[rabbithole_net::csp::Policy]) -> Vec<(NodeId, Arc<Image>)> {
        let mut wanted: Vec<(NodeId, Url, f32)> = Vec::new();
        for n in doc.shadow_including_descendants(Document::ROOT) {
            if !images::is_image_element(doc, n) {
                continue;
            }
            if styles.get(n).is_none() && !doc.is_image_submit_button(n) {
                continue; // display:none
            }
            // `loading=lazy` waits for layout (the engine loads it when it
            // comes near the viewport); without scripting it is eager.
            if self.load_scripts && images::is_lazy(doc, n) {
                continue;
            }
            let Some(choice) = images::select_image(doc, n, viewport, self.device_pixel_ratio, self.load_scripts, None).filter(|c| !images::is_dangling_fetch(&c.url)) else { continue };
            let Some(url) = encoding_join(doc, base, &choice.url) else { continue };
            if url.scheme == "javascript" || !self.may_use(&url) || images::is_blocked_set(doc, n, &url, || self.font_client()) {
                continue;
            }
            // (The page asks again about this one, and reports it.)
            if refuses(&rabbithole_net::csp::check_request(csp, images::source_directive(doc, n), &url, &self.font_client())) {
                continue;
            }
            if let Some(timings) = &self.timings {
                timings.lock().unwrap().asked_by_element(&url);
            }
            wanted.push((n, url, choice.density));
            // Where the rest are is only known after layout: the engine
            // loads the ones near the viewport then.
            let cap = if self.defer_offscreen_images { self.max_images.min(images::PREFETCH_DEFER_IMAGES) } else { self.max_images };
            if wanted.len() >= cap {
                break;
            }
        }
        let requests: Vec<_> = wanted.iter().map(|(n, u, _)| ImageRequest::new(u.clone(), images::cors_credentials(doc, *n))).collect();
        let caches = self.fetch_images_with_hints(&requests, None);
        let sources = Sources::new(csp);
        wanted
            .into_iter()
            .zip(requests)
            .filter_map(|((n, _, d), request)| caches.images.get(&request.key(self)).cloned().flatten()
                .filter(|img| sources.accept(images::source_directive(doc, n), &request.url, images::origins(img))).map(|img| (n, images::apply_density(img, d))))
            .collect()
    }

    /// A finished fetch for `url` from the shared cache: `None` = not
    /// fetched yet, `Some(None)` = failed / undecodable.
    pub(crate) fn cached_image(&self, url: &str) -> Option<Option<Arc<Image>>> {
        self.caches.lock().unwrap().images.get(url).cloned()
    }

    /// [`Loader::cached_image`] for a request of CORS setting `cors`
    /// ([`images::cors_credentials`]): a response that was not asked for it
    /// has to be fetched again.
    pub(crate) fn cached_image_for(&self, url: &str, cors: Option<bool>) -> Option<Option<Arc<Image>>> {
        self.cached_image(&self.image_key(url, cors))
    }

    /// The name of an image request in the decoded-image cache: its URL, the
    /// client's origin if that is another one, and for a CORS request (`cors`:
    /// with credentials or not) always the origin and the credentials mode, so
    /// that no entry answers for another client or kind of request. (What the network may reuse is the HTTP cache's business.)
    pub(crate) fn image_key(&self, url: &str, cors: Option<bool>) -> String {
        match cors {
            // (A serialized HTTP URL holds no space.)
            Some(credentials) if url.starts_with("http:") || url.starts_with("https:") => format!("{url} {} {credentials}", self.cors_origin()),
            _ => self.client_key(url),
        }
    }

    /// The name of a font, or of an image without CORS, in the shared caches.
    fn client_key(&self, url: &str) -> String {
        match self.client_origin().as_deref().and_then(|origin| foreign_client(url, origin)) {
            Some(origin) => format!("{url} {origin}"),
            None => url.to_string(),
        }
    }

    /// The origin CORS image requests are made for. With none known it is an
    /// opaque one: such a request must neither go out without CORS nor share
    /// a cache entry with an ordinary one.
    fn cors_origin(&self) -> String {
        self.client_origin().unwrap_or_else(|| "null".into())
    }

    fn font_client(&self) -> Initiator {
        if self.sandbox.opaque_origin {
            if let Some(client @ Initiator::Opaque(_)) = &self.client { return client.clone(); }
            return Initiator::Opaque(self.initiator.clone().filter(Url::is_http));
        }
        self.client.clone().or_else(|| self.initiator.as_ref().map(Initiator::of)).unwrap_or_default()
    }

    /// Set who `request` is for, over what its referrer suggests.
    pub(crate) fn claim(&self, mut request: Request) -> Request {
        match &self.client {
            // There is no page to ask yet: see `Loader::sandbox`.
            client if self.sandbox.opaque_origin && !matches!(client, Some(Initiator::Opaque(_))) => {
                request.set_client(Initiator::Opaque(self.initiator.clone().filter(Url::is_http)));
            }
            Some(client) => request.set_client(client.clone()),
            None => {}
        }
        request
    }

    /// The origin its CORS image requests are made for.
    fn client_origin(&self) -> Option<String> {
        // (There is no page to ask yet: see `Loader::sandbox`.)
        if self.sandbox.opaque_origin {
            return Some("null".into());
        }
        // (The same value its requests carry, whenever it is named: not the
        // URL or base URL that stands as their referrer.)
        if let Some(origin) = self.client.as_ref().and_then(Initiator::origin) {
            return Some(origin);
        }
        self.origin.clone().or_else(|| self.initiator.as_ref().map(Url::origin))
    }

    /// A display variant `new` replaced `old` in a page: when the shared
    /// cache holds `old` it takes the smaller `new`, so the full decode is
    /// freed once no page uses it (`new` keeps the encoded bytes).
    pub(crate) fn replace_cached_image(&self, old: &Arc<Image>, new: &Arc<Image>) {
        if new.width as u64 * new.height as u64 >= old.width as u64 * old.height as u64 {
            return;
        }
        let mut caches = self.caches.lock().unwrap();
        for v in caches.images.values_mut() {
            if v.as_ref().is_some_and(|c| Arc::ptr_eq(c, old)) {
                *v = Some(new.clone());
            }
        }
    }

    /// A page at rest gave up the pixels of `image`: the shared cache lets go of it too, once no
    /// other page shows it ([`Loader::forget_unused_images`]). Before, the next page that wants it
    /// would decode it again and have it in memory twice.
    pub(crate) fn let_image_go(&self, image: &Arc<Image>) {
        let mut caches = self.caches.lock().unwrap();
        let weak = Arc::downgrade(image);
        if !caches.images_let_go.iter().any(|i| i.ptr_eq(&weak)) { caches.images_let_go.push(weak); }
    }

    /// Drop from the shared cache the images that pages at rest gave up and
    /// nothing else holds by now: when a page rests, and when a tab ends.
    pub fn forget_unused_images(&self) {
        let mut caches = self.caches.lock().unwrap();
        let caches = &mut *caches;
        if caches.images_let_go.is_empty() { return; }
        let let_go: HashSet<*const Image> = caches.images_let_go.iter().map(std::sync::Weak::as_ptr).collect();
        caches.images.retain(|key, v| {
            let gone = v.as_ref().is_some_and(|c| Arc::strong_count(c) == 1 && let_go.contains(&Arc::as_ptr(c)));
            if gone { caches.image_age.remove(key); }
            !gone
        });
        caches.images_let_go.retain(|i| i.strong_count() > 0);
    }

    /// Did `url` (fetched as an image) turn out to be a document?
    pub(crate) fn is_document_resource(&self, url: &str) -> bool {
        self.caches.lock().unwrap().documents.contains(url)
    }

    fn css_variant_key(&self, key: String, options: Option<&css::urls::UrlRequest>) -> String {
        let Some(options) = options else { return key };
        let document = self.initiator.as_ref()
            .filter(|_| options.source.is_none() && options.modifiers.referrer_policy.is_some())
            .map(ToString::to_string);
        options.key_with_document(&key, document.as_deref())
    }

    fn load_background_images(&self, styles: &StyledTree, sources: &Sources) -> Vec<(String, Arc<Image>)> {
        let mut keys = Vec::new();
        let mut requests = Vec::new();
        let mut seen = HashSet::new();
        let cap = if self.defer_offscreen_images { self.max_background_images.min(images::PREFETCH_DEFER_BACKGROUNDS) } else { self.max_background_images };
        images::for_each_css_image(styles, |_, source, mask| {
            if keys.len() >= cap { return; }
            let key = images::layout_key(source, mask);
            if seen.contains(key.as_ref()) { return; }
            let key = key.into_owned();
            seen.insert(key.clone());
            if let Some(request) = ImageRequest::css(source, mask).filter(|r| self.may_use(&r.url) && sources.ask("img-src", &r.url)) {
                keys.push(key);
                requests.push(request);
            }
        });
        let caches = self.fetch_images_with_hints(&requests, None);
        keys.into_iter().zip(requests)
            .filter_map(|(key, request)| caches.images.get(&request.key(self)).cloned().flatten()
                .filter(|image| sources.accept("img-src", &request.url, images::origins(image))).map(|image| (key, image)))
            .collect()
    }

    /// The page queue has already scheduled this URL on a background worker.
    /// Use the same thread for the request and its decode, including any
    /// size hint that reduces the decoded image before it reaches the cache.
    fn fetch_image_on_worker(&self, request: &ImageRequest, hints: &HashMap<String, (f32, f32)>) -> (String, Option<Arc<Image>>) {
        let key = request.key(self);
        let caches = self.fetch_images_with_hints(std::slice::from_ref(request), Some(hints));
        let image = caches.images.get(&key).cloned().flatten();
        (key, image)
    }

    /// The request for an image, and for a CORS one the `Origin` it is made
    /// for and whether it has credentials.
    fn image_request(&self, url: &Url, cors: Option<bool>) -> (Request, Option<(String, bool)>) {
        let mut request = Request::get(url.clone()).with_dest(Destination::Image).with_referrer_policy(self.subresource_policy(url));
        if let Some(referrer) = self.initiator.clone() {
            request = request.with_referer(referrer);
        }
        request = self.claim(request);
        // Nobody is asked for a password because of an icon.
        request.user_activation = self.icon.as_ref() != Some(url);
        let cors = cors.map(|credentials| (self.cors_origin(), credentials));
        if let Some((_, credentials)) = &cors {
            if self.client_origin().is_none() {
                request.set_client(Initiator::default());
            }
            request.cors_from(*credentials);
        }
        (request, cors)
    }

    /// Hand off the locked cache on both hits and insertion so a forced trim
    /// cannot evict an image before the caller takes its reference.
    fn fetch_images_with_hints(&self, urls: &[ImageRequest], worker_hints: Option<&HashMap<String, (f32, f32)>>) -> std::sync::MutexGuard<'_, Caches> {
        let mut to_fetch: Vec<(String, &ImageRequest)> = Vec::new();
        let mut hits = Vec::new();
        {
            let mut caches = self.caches.lock().unwrap();
            // Make room first: the images this call adds must stay until
            // its callers have picked them up.
            caches.enforce_image_budget();
            for image in urls {
                let key = image.key(self);
                if !caches.images.contains_key(&key) && !to_fetch.iter().any(|x| x.0 == key) {
                    to_fetch.push((key, image));
                }
            }
            if to_fetch.is_empty() {
                return caches;
            }
            // A mixed batch still needs its hits while the lock is released
            // for the misses. Never reinsert them after an explicit clear.
            if to_fetch.len() < urls.len() {
                hits.extend(urls.iter().filter_map(|image| caches.images.get(&image.key(self))?.clone()));
            }
        }
        let mut fetcher = self.fetcher.clone();
        fetcher.max_body = MAX_IMAGE_BYTES;
        let debug = std::env::var("RH_DEBUG_FETCH").is_ok();
        let t0 = std::time::Instant::now();
        let on_worker = worker_hints.is_some() && to_fetch.len() == 1;
        let requests: Vec<_> = to_fetch.iter().map(|(_, image)| {
            let (mut request, cors) = self.image_request(&image.url, image.cors);
            apply_css_referrer(&mut request, image.options.as_deref());
            (request, cors)
        }).collect();
        let (requests, cors): (Vec<_>, Vec<_>) = requests.into_iter().unzip();
        let results = if on_worker {
            vec![self.request_one(&fetcher, &requests[0])]
        } else {
            // Two kinds of request for one URL (with and without
            // `crossorigin`) go one after the other: the second can then be
            // answered by what the first left in the HTTP cache.
            let mut seen = HashSet::new();
            let first: Vec<bool> = to_fetch.iter().map(|(_, image)| seen.insert(image.url.to_string())).collect();
            if first.iter().all(|&f| f) {
                self.request_many(&fetcher, &requests, 8)
            } else {
                let mut waves = [true, false].map(|wave| {
                    let of_wave: Vec<Request> = requests.iter().zip(&first).filter(|(_, f)| **f == wave).map(|(r, _)| r.clone()).collect();
                    self.request_many(&fetcher, &of_wave, 8).into_iter()
                });
                first.iter().map(|&f| waves[usize::from(!f)].next().expect("one answer per request")).collect()
            }
        };
        // (A refused CORS request is a network error. A non-HTTP URL makes
        // no CORS request.)
        let cors: Vec<Option<(String, bool, bool)>> = cors.into_iter().zip(&requests).map(|(cors, request)| {
            cors.map(|(origin, credentials)| (origin, credentials, request.mode.is_some() && rabbithole_net::cors_enforced()))
        }).collect();
        let (results, access): (Vec<_>, Vec<_>) = results.into_iter().zip(cors).map(|(result, cors)| match result {
            Ok((response, urls)) => {
                let access = image_access(&response, &urls, cors);
                (Ok(response), Some(access))
            }
            Err(error) => (Err(error), None),
        }).unzip();
        if debug {
            eprintln!("[fetch] {} images in {:?}", to_fetch.len(), t0.elapsed());
            for ((_, image), r) in to_fetch.iter().zip(results.iter()) {
                let u = &image.url;
                match r {
                    Ok(resp) => eprintln!("[fetch]   {} -> {} {} {}B", u, resp.status, resp.content_type, resp.body.len()),
                    Err(e) => eprintln!("[fetch]   {} -> ERROR {}", u, e),
                }
            }
        }
        // Decode without holding the cache lock (the UI thread
        // polls the cache while background loads run).
        type Job = (String, Url, Option<Response>, Option<Arc<ImageAccess>>);
        let jobs: Vec<Job> = to_fetch.into_iter().zip(results).zip(access).map(|(((key, image), r), access)| {
            let response = r.ok().filter(|resp| {
                (resp.status < 400 || shown_error_image(resp))
                    && !(resp.status == 0 && image.cors.is_some() && image.url.is_http())
                    && css_integrity(image.options.as_deref(), resp, || {
                        access.as_ref().is_some_and(|a| a.readable_by(&self.cors_origin(), image.cors))
                    })
            });
            (key, image.url.clone(), response, access)
        }).collect();
        let decode = |(key, u, resp, access): &Job| {
            let td = std::time::Instant::now();
            let key = key.clone();
            let img = resp.as_ref().and_then(|r| decode_image(&r.body, &r.content_type, &u.path, u.fragment.as_deref()).map(|i| i.with_source(&r.body))).map(|i| match worker_hints.and_then(|h| h.get(&key)) {
                Some(&(w, h)) => images::display_hint(i, w, h),
                None => i,
            }).map(|i| match access {
                Some(access) => i.with_access(access.clone()),
                None => i,
            }).map(Arc::new);
            if debug {
                eprintln!("[decode] {:?} {} -> {}", td.elapsed(), u, img.as_ref().map(|i| format!("{}x{}{}", i.width, i.height, if i.is_animated() { " animated" } else { "" })).unwrap_or_else(|| "none".into()));
            }
            (key, img)
        };
        let decoded = if on_worker {
            let _turn = images::DecodeTurn::wait();
            vec![decode(&jobs[0])]
        } else {
            let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 8);
            let next = std::sync::atomic::AtomicUsize::new(0);
            let results = Mutex::new(Vec::with_capacity(jobs.len()));
            std::thread::scope(|scope| {
                for _ in 0..threads.min(jobs.len()) {
                    scope.spawn(|| loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(job) = jobs.get(i) else { break };
                        let item = decode(job);
                        results.lock().unwrap().push(item);
                    });
                }
            });
            results.into_inner().unwrap()
        };
        let mut caches = self.caches.lock().unwrap();
        drop(hits);
        for (k, img) in decoded {
            if img.is_none() && jobs.iter().any(|job| job.0 == k && job.2.is_none()) {
                caches.unfetched_images.insert(k.clone());
            } else {
                caches.unfetched_images.remove(&k);
            }
            if img.is_none() {
                let doc_type = jobs.iter().find(|job| job.0 == k).and_then(|job| job.2.as_ref()).map(|r| {
                    let mime = r.content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
                    matches!(mime.as_str(), "text/html" | "application/xhtml+xml" | "text/xml" | "application/xml" | "text/plain" | "image/svg+xml") || mime.ends_with("+xml")
                });
                if doc_type == Some(true) {
                    caches.documents.insert(k.clone());
                }
            }
            caches.image_seq += 1;
            let seq = caches.image_seq;
            caches.image_age.insert(k.clone(), (seq, std::time::Instant::now()));
            caches.images.insert(k, img);
        }
        caches
    }

    /// Limit the decoded-image cache to `bytes` (entries no page holds
    /// are evicted, oldest first). None: unlimited.
    pub fn set_image_cache_budget(&self, bytes: Option<usize>) {
        let mut caches = self.caches.lock().unwrap();
        caches.image_budget = bytes;
        caches.enforce_image_budget();
    }

    /// Entries, bytes, entries only the cache holds, and bytes their eviction can free.
    pub fn image_cache_stats(&self) -> (usize, usize, usize, usize) {
        self.caches.lock().unwrap().image_cache_stats()
    }

    /// Forget the images that could not be fetched, so that a new document
    /// asks for them again: a navigation or a reload. (The documents already
    /// shown keep what they have, and do not ask again for their layouts.)
    pub fn retry_failed_images(&self) {
        let mut caches = self.caches.lock().unwrap();
        for key in std::mem::take(&mut caches.unfetched_images) {
            if matches!(caches.images.get(&key), Some(None)) {
                caches.images.remove(&key);
                caches.image_age.remove(&key);
            }
        }
    }

    /// Forget every cached image and failed fetch (pages keep the ones
    /// they hold). Used when the blocking rules change, so a request
    /// blocked earlier is made again, and a cached one is blocked.
    pub fn clear_image_cache(&self) {
        let mut caches = self.caches.lock().unwrap();
        caches.images.clear();
        caches.image_age.clear();
    }

    /// Drop every cached image no live page holds (all of them with
    /// `force`; otherwise not those fetched moments ago, which a loading
    /// page is about to pick up). Returns bytes freed.
    pub fn trim_image_cache(&self, force: bool) -> usize {
        let mut caches = self.caches.lock().unwrap();
        caches.evict_unreferenced_images(0, if force { std::time::Duration::ZERO } else { IMAGE_EVICT_GRACE })
    }

    // ------------------------------------------------------------- fonts

    fn load_fonts(&self, doc: &Document, styles: &StyledTree, sources: &Sources) -> Vec<LoadedFont> {
        self.load_fonts_for(doc, styles, None, sources)
    }

    /// [`Loader::load_fonts`]; `also` are families to load even when no
    /// text uses them yet (rules added by scripts, which canvases and
    /// later styles may use).
    fn load_fonts_for(&self, doc: &Document, styles: &StyledTree, also: Option<&HashSet<String>>, sources: &Sources) -> Vec<LoadedFont> {
        self.load_fonts_skipping(doc, styles, also, &|_| false, sources)
    }

    /// [`Loader::load_fonts_for`] leaving out the faces `skip` holds
    /// (registered already: they do not use up the font budget).
    fn load_fonts_skipping(&self, doc: &Document, styles: &StyledTree, also: Option<&HashSet<String>>, skip: &dyn Fn(&FontFace) -> bool, sources: &Sources) -> Vec<LoadedFont> {
        if styles.font_faces.is_empty() {
            return Vec::new();
        }
        let picked = self.pick_fonts(doc, styles, also, skip, sources);
        let (_, fetch) = self.cached_fonts(&picked, sources);
        self.fetch_fonts_into_cache(&fetch);
        let caches = self.caches.lock().unwrap();
        picked
            .into_iter()
            .filter_map(|(face, request)| caches.font(&request, sources).flatten().map(|data| LoadedFont { face, data }))
            .collect()
    }

    /// The source of `face` to ask for: of those the document allows.
    fn font_source(&self, face: &FontFace, sources: &Sources) -> Option<FontRequest> {
        // Prefer woff2, then woff, then ttf/otf; skip eot/svg.
        let mut best: Option<(u8, &style::FontSource)> = None;
        for src in &face.sources {
            let fmt = src.format.as_deref().map(|f| f.to_ascii_lowercase()).unwrap_or_else(|| {
                let lower = src.url.to_ascii_lowercase();
                let path = lower.split('?').next().unwrap_or("");
                if path.ends_with(".woff2") {
                    "woff2".into()
                } else if path.ends_with(".woff") {
                    "woff".into()
                } else if path.ends_with(".ttf") || path.ends_with(".otf") {
                    "truetype".into()
                } else {
                    String::new()
                }
            });
            let rank = match fmt.as_str() {
                "woff2" | "woff2-variations" => 3,
                "woff" => 2,
                "truetype" | "opentype" | "truetype-variations" => 1,
                _ => 0,
            };
            if rank > 0 && best.map(|(r, _)| rank > r).unwrap_or(true) && Url::parse_absolute(&src.url).is_none_or(|url| sources.ask("font-src", &url)) {
                best = Some((rank, src));
            }
        }
        let (_, source) = best?;
        let url = Url::parse_absolute(&source.url).filter(|u| u.scheme != "javascript" && self.may_use(u))?;
        let key = self.css_variant_key(self.client_key(&url.to_string()), source.options.as_deref());
        Some(FontRequest { url, key, options: source.options.clone() })
    }

    /// The faces of the `@font-face` rules to load for the page (see
    /// [`Loader::load_fonts`]) with their font URLs.
    fn pick_fonts(&self, doc: &Document, styles: &StyledTree, also: Option<&HashSet<String>>, skip: &dyn Fn(&FontFace) -> bool, sources: &Sources) -> FontPick {
        // Only fetch families that some element actually asks for. (Styles
        // mostly repeat their neighbours' family lists: skip repeats.)
        let mut used: HashSet<String> = HashSet::new();
        // Those named after a generic family (see `needs_font_after_generic`).
        let mut used_after: HashSet<(String, rabbithole_gfx::Family)> = HashSet::new();
        // The (weight, italic) pairs each family is asked for.
        let mut used_styles: HashMap<String, HashSet<(u16, bool)>> = HashMap::new();
        let mut last: Option<(&Vec<String>, rabbithole_gfx::Family, u16, bool)> = None;
        for s in styles
            .styles
            .iter()
            .flatten()
            .chain(styles.before.iter().flatten())
            .chain(styles.after.iter().flatten())
        {
            let italic = s.font_style == rabbithole_style::FontStyle::Italic;
            if last.is_some_and(|(l, g, w, i)| *l == s.font_family_list && g == s.font_family && w == s.font_weight && i == italic) {
                continue;
            }
            last = Some((&s.font_family_list, s.font_family, s.font_weight, italic));
            for f in &s.font_family_list {
                let after = f.strip_prefix(rabbithole_gfx::AFTER_GENERIC);
                let name = after.unwrap_or(f).trim_matches('"').to_ascii_lowercase();
                used_styles.entry(name.clone()).or_default().insert((s.font_weight, italic));
                if after.is_some() {
                    used_after.insert((name, s.font_family));
                } else {
                    used.insert(name);
                }
            }
        }
        // Characters the page shows (text and generated content), so faces
        // whose `unicode-range` covers none of them are not fetched (font
        // services split each family into a dozen script subsets, which
        // would use up the font budget before icon fonts are reached).
        // Collected only when a face in use has a `unicode-range`.
        used_after.retain(|(name, _)| !used.contains(name) && styles.font_faces.iter().any(|f| f.family.eq_ignore_ascii_case(name)));
        let needs_chars = !used_after.is_empty() || styles.font_faces.iter().any(|f| f.unicode_range.is_some() && used.contains(&f.family.to_ascii_lowercase()));
        let mut used_chars = vec![0u64; if needs_chars { 65536 / 64 } else { 0 }];
        let mut astral: HashSet<u32> = HashSet::new();
        if needs_chars {
            let mut note = |s: &str| {
                for ch in s.chars() {
                    let c = ch as u32;
                    if c < 65536 {
                        used_chars[(c / 64) as usize] |= 1 << (c % 64);
                    } else {
                        astral.insert(c);
                    }
                }
            };
            for n in 0..doc.node_count() {
                match &doc.node(n).data {
                    rabbithole_dom::NodeData::Text(t) => note(t),
                    // Form controls show their values and placeholders.
                    rabbithole_dom::NodeData::Element(el) => {
                        for a in ["value", "placeholder", "alt"] {
                            if let Some(v) = el.attr(a) {
                                note(v);
                            }
                        }
                    }
                    _ => {}
                }
            }
            for s in styles.before.iter().flatten().chain(styles.after.iter().flatten()) {
                if let rabbithole_style::Content::Items(items) = &s.content {
                    for it in items {
                        if let rabbithole_style::ContentItem::String(t) = it {
                            note(t);
                        }
                    }
                }
            }
        }
        for (name, generic) in used_after {
            if astral.iter().any(|&c| needs_font_after_generic(c, generic))
                || (0..65536).any(|c| used_chars[(c / 64) as usize] & (1 << (c % 64)) != 0 && needs_font_after_generic(c, generic))
            {
                used.insert(name);
            }
        }
        let covers = |ranges: &Option<Vec<(u32, u32)>>| -> bool {
            let Some(ranges) = ranges else { return true };
            ranges.iter().any(|&(lo, hi)| {
                if astral.iter().any(|c| *c >= lo && *c <= hi) {
                    return true;
                }
                let hi = hi.min(65535);
                (lo..=hi).any(|c| used_chars[(c / 64) as usize] & (1 << (c % 64)) != 0)
            })
        };
        let mut picked = Vec::new();
        // Font services declare every weight of a family (a dozen or more
        // faces per family). When the faces in use do not fit the budget,
        // fetch only those that match a weight and style the page asks for,
        // so the families declared last (icon fonts) are reached.
        let candidates = styles.font_faces.iter().filter(|f| {
            let family = f.family.to_ascii_lowercase();
            also.is_some_and(|a| a.contains(&family)) || (used.contains(&family) && covers(&f.unicode_range))
        });
        let needed: Option<HashSet<usize>> = (candidates.count() > self.max_fonts).then(|| {
            let mut keep = HashSet::new();
            for (i, face) in styles.font_faces.iter().enumerate() {
                let family = face.family.to_ascii_lowercase();
                if also.is_some_and(|a| a.contains(&family)) || !used.contains(&family) {
                    keep.insert(i);
                }
            }
            for (family, wanted) in &used_styles {
                let faces: Vec<usize> = (0..styles.font_faces.len()).filter(|&i| styles.font_faces[i].family.eq_ignore_ascii_case(family) && covers(&styles.font_faces[i].unicode_range)).collect();
                for &(weight, italic) in wanted {
                    // Style first, then the weight nearest by the CSS rules.
                    let same: Vec<usize> = faces.iter().copied().filter(|&i| styles.font_faces[i].italic == italic).collect();
                    let pool = if same.is_empty() { &faces } else { &same };
                    let w = |i: usize| styles.font_faces[i].weight;
                    let rank = |i: usize| -> (u8, i32) {
                        let (lo, hi) = w(i);
                        let (lo, hi) = (lo as i32, hi as i32);
                        let want = weight as i32;
                        if lo <= want && want <= hi {
                            return (0, 0);
                        }
                        let above = lo > want;
                        let dist = if above { lo - want } else { want - hi };
                        // 400..=500 look up to 500 first, then below; light
                        // weights look below first; heavy ones above first.
                        let group = if (400..=500).contains(&weight) {
                            if above && lo <= 500 { 1 } else if !above { 2 } else { 3 }
                        } else if weight < 400 {
                            if !above { 1 } else { 2 }
                        } else if above {
                            1
                        } else {
                            2
                        };
                        (group, dist)
                    };
                    if let Some(&best) = pool.iter().min_by_key(|&&i| rank(i)) {
                        keep.insert(best);
                        // Faces split by `unicode-range` share a weight.
                        for &i in pool.iter() {
                            if styles.font_faces[i].weight == styles.font_faces[best].weight {
                                keep.insert(i);
                            }
                        }
                    }
                }
            }
            keep
        });
        for (index, face) in styles.font_faces.iter().enumerate() {
            let family = face.family.to_ascii_lowercase();
            let forced = also.is_some_and(|a| a.contains(&family));
            if !forced && (!used.contains(&family) || !covers(&face.unicode_range)) {
                continue;
            }
            if needed.as_ref().is_some_and(|keep| !keep.contains(&index)) {
                continue;
            }
            if skip(face) {
                continue;
            }
            if let Some(request) = self.font_source(face, sources) {
                picked.push((face.clone(), request));
            }
            if picked.len() >= self.max_fonts {
                break;
            }
        }
        picked
    }

    /// The faces of `pick` whose fonts are in the cache, and the fetch of
    /// the others.
    fn cached_fonts(&self, pick: &FontPick, sources: &Sources) -> (Vec<LoadedFont>, FontFetch) {
        let caches = self.caches.lock().unwrap();
        let mut loaded = Vec::new();
        let mut fetch = FontFetch::default();
        for (face, request) in pick {
            match caches.font(request, sources) {
                Some(Some(data)) => loaded.push(LoadedFont { face: face.clone(), data }),
                Some(None) => {}
                None => {
                    if !fetch.requests.iter().any(|r| r.key == request.key) {
                        fetch.requests.push(request.clone());
                    }
                    fetch.faces.push((face.clone(), request.key.clone()));
                }
            }
        }
        (loaded, fetch)
    }

    /// [`Loader::load_fonts_for`] without waiting for the network: the
    /// faces whose fonts are cached, and the fetch of the others (to run in
    /// the background).
    pub(crate) fn load_fonts_deferred(&self, doc: &Document, styles: &StyledTree, also: Option<&HashSet<String>>, skip: &dyn Fn(&FontFace) -> bool, sources: &Sources) -> (Vec<LoadedFont>, FontFetch) {
        if styles.font_faces.is_empty() {
            return (Vec::new(), FontFetch::default());
        }
        self.cached_fonts(&self.pick_fonts(doc, styles, also, skip, sources), sources)
    }

    fn font_request(&self, url: &Url, credentials: bool) -> Request {
        let mut request = Request::get(url.clone()).with_dest(Destination::Font).with_referrer_policy(self.subresource_policy(url));
        request.set_client(self.font_client());
        request.referer = self.initiator.clone();
        // Validate each hop and send credentials according to the source.
        // Ordinary CSS fonts use anonymous CORS.
        request.cors_from(credentials);
        request
    }

    /// Fetch fonts into the cache (CORS and integrity checked).
    pub(crate) fn fetch_fonts_into_cache(&self, fetch: &FontFetch) {
        if fetch.requests.is_empty() { return; }
        let mut fetcher = self.fetcher.clone();
        fetcher.max_body = MAX_FONT_BYTES;
        let requests: Vec<Request> = fetch.requests.iter().map(|font| {
            let options = font.options.as_deref();
            let credentials = options.and_then(|o| o.modifiers.cross_origin).unwrap_or(false);
            let mut request = self.font_request(&font.url, credentials);
            apply_css_referrer(&mut request, options);
            request
        }).collect();
        let results = self.request_many(&fetcher, &requests, 6);
        for (font, result) in fetch.requests.iter().zip(results) {
            let mut origins = Vec::new();
            let data = match result {
                Ok((resp, urls)) if resp.status != 0 && resp.status < 400 && !resp.body.is_empty()
                    && css_integrity(font.options.as_deref(), &resp, || {
                        !font.url.is_http() || net::cors_enforced()
                            || image_access(&resp, &urls, None).readable_by(&self.cors_origin(), None)
                    }) => {
                    origins = response_origins(&resp, &urls);
                    Some(Arc::new(resp.body))
                }
                _ => None,
            };
            let mut caches = self.caches.lock().unwrap();
            caches.fonts.insert(font.key.clone(), data);
            caches.font_origins.insert(font.key.clone(), origins);
        }
    }

    // ----------------------------------------------------------- scripts

    fn collect_scripts(&self, doc: &Document, fallback_base: &Url) -> Vec<ScriptSource> {
        let mut out = self.plan_scripts(doc, fallback_base);
        let initiator = self.initiator.clone().unwrap_or_else(|| fallback_base.clone());
        self.fetch_non_async_script_sources(&initiator, &mut out);
        out
    }

    /// Fetch the sources of external scripts planned without them (see
    /// [`Loader::defer_scripts`]). `page_url` is the document's URL.
    pub fn fetch_script_sources(&self, page_url: &Url, scripts: &mut [ScriptSource]) {
        self.fetch_script_sources_matching(page_url, scripts, true);
    }

    /// Fetch classic and deferred scripts before handing the document to
    /// its script host. The engine starts async downloads separately.
    pub fn fetch_non_async_script_sources(&self, page_url: &Url, scripts: &mut [ScriptSource]) {
        self.fetch_script_sources_matching(page_url, scripts, false);
    }

    /// Like [`Loader::fetch_non_async_script_sources`], giving each script to
    /// `arrived` as soon as it is here, in whatever order they come.
    pub fn fetch_scripts_as_they_come(&self, page_url: &Url, scripts: &[ScriptSource], mut arrived: impl FnMut(ScriptSource)) {
        let mut wanted: Vec<(Request, Vec<ScriptSource>)> = Vec::new();
        let mut indices = HashMap::new();
        // Those the parser would wait for are asked for first.
        let (first, rest): (Vec<_>, Vec<_>) = scripts.iter().filter(|s| s.is_coming() && !s.is_async).partition(|s| s.runs_during_parse());
        for script in first.into_iter().chain(rest) {
            let Some(url) = &script.url else { continue };
            let index = *indices.entry((url, script.script_encoding, script.cors)).or_insert_with(|| {
                wanted.push((self.script_request(url.clone(), page_url, script), Vec::new()));
                wanted.len() - 1
            });
            wanted[index].1.push(script.clone());
        }
        let mut fetcher = self.fetcher.clone();
        fetcher.max_body = MAX_SCRIPT_BYTES;
        let origin = self.document_origin(page_url);
        let requests: Vec<Request> = wanted.iter().map(|(request, _)| request.clone()).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            for _ in 0..requests.len().min(24) {
                let (tx, requests, fetcher, next) = (tx.clone(), &requests, &fetcher, &next);
                scope.spawn(move || loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(request) = requests.get(i) else { break };
                    let _ = tx.send((i, self.request_one(fetcher, request).map(|(response, _)| response)));
                });
            }
            drop(tx);
            for (i, result) in rx {
                for mut script in wanted[i].1.drain(..) {
                    script.finish_fetch(&result, &origin);
                    arrived(script);
                }
            }
        });
    }

    fn fetch_script_sources_matching(&self, page_url: &Url, scripts: &mut [ScriptSource], include_async: bool) {
        // The broker checks a script using the request's encoding. Only
        // share a completed fetch when its interpretation is identical.
        let mut requests = Vec::new();
        let mut indices = HashMap::new();
        let mut external = Vec::new();
        for (i, script) in scripts.iter().enumerate() {
            let Some(url) = &script.url else { continue };
            if (!include_async && script.is_async) || script.fetched || script.failed || !script.source.is_empty() {
                continue;
            }
            let index = *indices.entry((url, script.script_encoding, script.cors)).or_insert_with(|| {
                requests.push(self.script_request(url.clone(), page_url, script));
                requests.len() - 1
            });
            external.push((i, index));
        }
        if requests.is_empty() {
            return;
        }
        // App bundles of large sites exceed 8 MB (a video site's main
        // bundle is ~10 MB): allow as much as for documents.
        let mut fetcher = self.fetcher.clone();
        fetcher.max_body = MAX_SCRIPT_BYTES;
        let results: Vec<_> = self.request_many(&fetcher, &requests, 6).into_iter().map(|r| r.map(|(resp, _)| resp)).collect();
        let origin = self.document_origin(page_url);
        for (idx, index) in external {
            scripts[idx].finish_fetch(&results[index], &origin);
        }
    }

    /// Something the page's event loop waits for is there.
    pub(crate) fn notify_arrival(&self) {
        if let Some(signal) = &self.fetcher.signal {
            signal.notify();
        }
    }

    /// The serialized origin of the document at `url` this loader loads for.
    fn document_origin(&self, url: &Url) -> String {
        if self.sandbox.opaque_origin {
            return "null".into();
        }
        self.client.as_ref().and_then(Initiator::origin).unwrap_or_else(|| url.origin())
    }

    fn script_request(&self, url: Url, initiator: &Url, script: &ScriptSource) -> Request {
        let policy = self.subresource_policy(&url);
        let request = self.claim(Request::get(url).with_dest(Destination::Script).with_script_encoding(script.script_encoding)
            .with_render_blocking(script.render_blocking).with_referer(initiator.clone()).with_referrer_policy(policy));
        // Nothing on the page waits for it (Chrome's order, too).
        let mut request = if script.defer || script.is_async { request.with_priority(rabbithole_net::Priority::Medium) } else { request };
        if let Some(use_credentials) = script.cors {
            request.cors_from(use_credentials);
        }
        request
    }

    fn fetch_async_script(&self, url: Url, initiator: &Url, script: &ScriptSource) -> std::sync::mpsc::Receiver<early::Answer> {
        let request = self.script_request(url, initiator, script);
        if let Some(coming) = self.early.as_ref().and_then(|early| early.take(&request)) {
            return coming;
        }
        let mut fetcher = self.fetcher.clone();
        fetcher.max_body = MAX_SCRIPT_BYTES;
        let (tx, rx) = rabbithole_net::wake::wake_channel(fetcher.signal.as_ref());
        std::thread::spawn(move || {
            let _ = tx.send(fetcher.request_with_url_list(&request));
        });
        rx
    }

    /// The document's scripts in order; inline ones with their source,
    /// external ones with only their URL.
    fn plan_scripts(&self, doc: &Document, fallback_base: &Url) -> Vec<ScriptSource> {
        let mut base = ScriptBase::default();
        doc.descendants(Document::ROOT).filter_map(|n| plan_script(doc, n, fallback_base, &mut base)).collect()
    }

    /// Drop cached images, stylesheets and fonts.
    pub fn clear_caches(&self) {
        let mut caches = self.caches.lock().unwrap();
        let budget = caches.image_budget;
        *caches = Caches::default();
        caches.image_budget = budget;
    }

    /// One diagnostics line of what the shared caches hold.
    pub fn cache_report(&self) -> String {
        let c = self.caches.lock().unwrap();
        let css: usize = c.css.values().map(|s| s.text.len()).sum();
        let fonts: usize = c.fonts.values().flatten().map(|f| f.len()).sum();
        let raw: Vec<usize> = c.css.values().filter_map(|s| s.raw.as_ref().map(|b| b.len())).collect();
        let integrity: usize = raw.iter().sum();
        let (hn, hb) = self.fetcher.net.cache.as_ref().map(|h| h.mem_stats()).unwrap_or((0, 0));
        format!(
            "css={}/{}KB fonts={}/{}KB css_integrity={}/{}KB documents={} http_mem={hn}/{}KB",
            c.css.len(), css / 1024, c.fonts.len(), fonts / 1024, raw.len(), integrity / 1024, c.documents.len(), hb / 1024
        )
    }

    /// Drop shared text and font caches nothing uses (all with `force`,
    /// including the HTTP cache's memory; the disk cache stays).
    pub fn trim_caches(&self, force: bool) {
        let mut c = self.caches.lock().unwrap();
        c.css.retain(|_, v| Arc::strong_count(v) > 1);
        c.fonts.retain(|_, v| v.as_ref().is_some_and(|f| Arc::strong_count(f) > 1));
        let Caches { fonts, font_origins, .. } = &mut *c;
        font_origins.retain(|key, _| fonts.contains_key(key));
        c.documents.clear();
        drop(c);
        if force {
            if let Some(h) = self.fetcher.net.cache.as_ref() {
                h.clear_memory();
            }
            self.fetcher.close_connections();
        }
    }
}

// ================================================================== Engine

/// Owns the fonts and builds/paints pages. Single-threaded.
pub struct Engine {
    /// Lay out the contents of `content-visibility: auto` elements wherever
    /// they are: for embedders that read the whole page rather than show a
    /// viewport of it (agents, text and capture commands).
    pub render_skipped_contents: bool,
    /// Web pages take `sans-serif`, `serif`, `monospace` and `system-ui` from
    /// the system's fonts (see `FontContext::use_system_generics`). Off by
    /// default: test runners compare with the bundled fonts.
    pub system_generics: bool,
    pub indexed_db: rabbithole_script::IndexedDbRegistry,
    /// Registrations survive document navigation within this Engine; no disk persistence yet.
    pub service_workers: rabbithole_script::ServiceWorkerRegistry,
    pub fonts: Rc<FontContext>,
    pub(crate) edit_clipboard: std::cell::RefCell<editing::EditClipboard>,
    pub loader: Loader,
    /// Delegate hyperlink downloads to the embedder. A headless engine
    /// makes the request but has no destination on disk.
    pub link_download: Option<Box<dyn Fn(Request)>>,
    /// Run page scripts (JavaScript) when building pages.
    pub scripting: bool,
    /// Start far-away cross-origin frames without a `loading` attribute only
    /// when they come near the viewport (off with `RABBITHOLE_AUTO_LAZY_FRAMES=0`).
    pub auto_lazy_frames: bool,
    /// Share JavaScript agents for accessible frames in the same page.
    pub shared_frame_agents: bool,
    /// Keep `window.open()` popups in this engine as auxiliary browsing
    /// contexts of the opening page (same-origin scripting, `opener`,
    /// named targets) instead of handing the URL to the embedder.
    pub aux_windows: bool,
    /// The embedder takes links to other programs (`Url::leaves_browser`):
    /// a frame that goes to one keeps its document, and the request comes out
    /// with the new windows.
    pub app_links: bool,
    /// The color of the caret this engine draws in the picture of the child
    /// frame that has the keyboard (`None`: it draws none). The embedder draws
    /// that of the root document ([`Engine::root_marks`]).
    pub frame_caret: Option<Color>,
    /// The root document lies in a frame of a page elsewhere, which says what
    /// it is seen on, with or without a parent set by `set_remote_parent`.
    pub embedded: bool,
    /// Echo `console.*` output and script errors to stderr.
    pub console_to_stderr: bool,
    /// Origin-scoped `localStorage` shared by all pages (and by engines on
    /// other threads via [`Engine::share_local_storage`]).
    pub local_storage: Arc<Mutex<LocalStorage>>,
    /// `sessionStorage` of the browsing context this engine shows: it outlives
    /// every document. An embedder with tabs gives each tab its own (see
    /// [`Engine::share_session_storage`]); nothing of it is written to disk.
    pub session_storage: Arc<Mutex<LocalStorage>>,
    /// Monotonic clock origin for timers / `performance.now()`.
    pub start: std::time::Instant,
    /// Device pixels per CSS pixel (see [`Engine::set_device_pixel_ratio`]).
    pub device_pixel_ratio: f32,
    /// The reader prefers dark pages (see [`Engine::set_prefers_dark`]).
    pub(crate) prefers_dark: bool,
    /// The whole display in CSS pixels, when the embedder knows it (see [`Engine::set_screen_size`]).
    pub screen_size: Option<(f32, f32)>,
    /// Heed the viewport meta of top documents (phones). The value is the
    /// layout scale supplied by the embedder. Phone HTML navigations compute
    /// it from the document and [`PhoneViewport`]. `None` uses the given size.
    pub viewport_meta: Option<f32>,
    /// How `confirm()`/`prompt()` are answered on newly built pages
    /// (before their scripts run).
    pub dialog_policy: scripting::DialogPolicy,
    /// Real top-level context transport, configured by the browser embedder.
    pub window_context: Option<rabbithole_script::WindowContext>,
    /// Frame tree of all pages (what scripts see of other frames) and
    /// queued cross-frame messages.
    pub frames: std::cell::RefCell<frames::FrameRegistry>,
    frame_isolation: Option<Box<frames::FrameIsolation>>,
    /// Set while a frame's page is being built.
    pub(crate) frame_context: std::cell::RefCell<Option<frames::FrameContext>>,
    /// The last canvas a frame was painted over black in, for the next one.
    pub(crate) frame_black: std::cell::RefCell<Option<Canvas>>,
    /// URLs (without fragment) of the documents loaded so far (pages and
    /// frames): links to them match `:visited`.
    pub visited: std::cell::RefCell<HashSet<String>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub text: String,
    pub href: Url,
}

/// Image installs run by the timer tick, and the time they took (µs); read by
/// the app's scroll statistics.
pub static IMAGE_INSTALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static IMAGE_INSTALL_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Time in timer callbacks and their jobs run by the tick (µs), and the
/// longest such run; read by the app's scroll statistics.
pub static SCRIPT_TIMER_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static SCRIPT_TIMER_MAX_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A loaded, styled and laid out document.
/// Pages (documents and frames) alive in the process.
pub static LIVE_PAGES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct LivePage;

impl LivePage {
    fn new() -> LivePage {
        LIVE_PAGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        LivePage
    }
}

impl Drop for LivePage {
    fn drop(&mut self) {
        LIVE_PAGES.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub struct Page {
    live: LivePage,
    /// May this document read and navigate to `file:` URLs? Only local
    /// documents, and those inheriting from one.
    pub(crate) local_files: bool,
    /// The last local resource refused to this document. Embedders report it
    /// from here: a page can write anything to its console.
    refused_local: Option<Url>,
    /// The document's referrer policy (`Referrer-Policy` header, then
    /// `<meta name=referrer>`), for the navigations it starts.
    pub referrer_policy: rabbithole_net::ReferrerPolicy,
    /// `document.referrer`.
    pub(crate) referrer: String,
    /// Content Security Policy header values of the document's response
    /// (`true`: report-only).
    pub csp_headers: Vec<(String, bool)>,
    /// The `Permissions-Policy` header of the document's response.
    pub permissions_policy: Option<String>,
    network_restrictions: rabbithole_net::local_network::Restrictions,
    /// The response's `Reporting-Endpoints` (name, absolute URL).
    pub reporting_endpoints: Vec<(String, String)>,
    /// The Resource Timing records of this document's own requests.
    pub resource_timings: ResourceTimings,
    /// Its requests made while it arrived, until it has loaded.
    early: Option<Arc<early::EarlyRequests>>,
    /// Document-local web-font aliases/fallback over the Engine's shared store.
    pub fonts: Rc<FontContext>,
    pub url: Url,
    /// Base for relative URLs (`<base href>` or the document URL).
    pub base_url: Url,
    srcdoc: Option<Arc<SrcdocDocument>>,
    /// Who made this `about:` or `data:` document, when its loader knew. Its base
    /// address does not say so: any `<base>` changes that.
    made_by: Option<Initiator>,
    pub doc: Document,
    pub title: String,
    pub status: u16,
    pub sheets: Vec<Stylesheet>,
    pub styles: StyledTree,
    pub layout: LayoutTree,
    pub display_list: DisplayList,
    pub images: HashMap<NodeId, Arc<Image>>,
    video_sources: Vec<present::VideoSource>,
    pub background_images: HashMap<String, Arc<Image>>,
    pub scripts: Vec<ScriptSource>,
    pub viewport: Viewport,
    /// Canvas background (propagated from `html`/`body`).
    pub background: Color,
    /// Page scroll position used for sticky/fixed placement in the
    /// current display list.
    pub page_scroll: (f32, f32),
    /// Scroll offsets of inner scroll containers.
    pub scroll_offsets: HashMap<NodeId, (f32, f32)>,
    /// Dynamic selector state (hover/focus/active/target).
    pub state: MatchState,
    /// Whether any stylesheet uses dynamic pseudo-classes (so hover
    /// changes need a restyle).
    pub has_dynamic_rules: bool,
    /// JavaScript state (host, pending navigation, console, ...).
    pub script: ScriptState,
    /// Hash of the document's stylesheet sources (to detect changes).
    pub sheet_signature: u64,
    /// The reader prefers dark. In a frame: its element's used scheme is dark.
    pub prefers_dark: bool,
    /// The schemes the document's `<meta name=color-scheme>` lists.
    pub(crate) color_scheme_meta: Option<String>,
    /// Collect the sheets once more at the next flush (the cosmetic filter
    /// sheet depends on the classes and ids present after scripts ran: set
    /// when the `load` event fires).
    pub cosmetic_rescan: bool,
    /// The ad blocker's element-hiding sheet, computed when the page is
    /// built and again at the `load` event (never on other sheet
    /// collections, which append this cached copy).
    pub cosmetic_sheet: Option<Stylesheet>,
    /// What the user had taken away from over the page.
    pub(crate) overlays: overlays::State,
    /// What of that goes on by itself: none in most pages.
    pub(crate) standing: Option<Box<overlays::standing::Standing>>,
    /// The host whose rules of the user's hold here, on a site the user chose.
    pub(crate) overlay_host: Option<String>,
    /// Scroll position requested by scripts (consumed by the UI).
    pub requested_scroll: Option<(f32, f32)>,
    /// `history.scrollRestoration` is `manual`.
    pub manual_scroll_restoration: bool,
    /// A layout moved `page_scroll` to keep the scroll anchor in place
    /// (the embedder follows and clears it).
    pub scroll_anchored: bool,
    /// Layout count and snap signatures at the last re-snap check.
    pub(crate) snap_layouts: u64,
    /// The root's `scroll-snap-type` at the last check.
    pub(crate) snap_root: Option<(bool, bool, bool)>,
    pub(crate) initial_scroll: snap::InitialScroll,
    pub(crate) scroll_snapshots: std::collections::HashMap<NodeId, snap::ScrollSnapshot>,
    /// A re-snap is running (its own scrolls lay out again).
    pub(crate) snapping: bool,
    /// A `scrollBy` is in progress (snapping keeps its direction).
    pub(crate) scroll_by: bool,
    /// The smooth scrolls being advanced right now (their listeners can ask for them again).
    pub(crate) scroll_in_flight: Vec<keyscroll::ScrollAnimation>,
    /// The last smooth scroll's serial; those that reached their end; those
    /// the current scroll method call joined.
    pub(crate) scroll_serial: u64,
    pub(crate) scroll_done: Vec<u64>,
    pub(crate) scroll_joined: Vec<u64>,
    /// Smooth scrolls of a running `scrollIntoView`, laid out at their destination until it ends.
    pub(crate) scroll_preview: Option<Vec<keyscroll::ScrollAnimation>>,
    /// Boxes whose smooth scroll was replaced or cancelled since it was last cleared.
    pub(crate) scroll_cancelled: Vec<Option<NodeId>>,
    /// The behavior of the scrolls the running script makes.
    pub(crate) script_scroll_behavior: rabbithole_script::ScrollBehavior,
    pub(crate) snap_sigs: Vec<snap::SnapSignature>,
    pub(crate) carousel: carousel::CarouselPage,
    /// Smooth keyboard scrolls in progress and when the next step is due.
    pub(crate) scroll_animations: Vec<keyscroll::ScrollAnimation>,
    pub(crate) scroll_animation_due: f64,
    /// Scrolls by the user that have not settled yet.
    pub(crate) user_scrolls: userscroll::UserScrolls,
    /// The scroll anchor selected in the last clean layout (CSS Scroll
    /// Anchoring), invalidated when the page scrolls.
    pub(crate) scroll_anchor: Option<rabbithole_layout::ScrollAnchor>,
    /// Snap events not yet dispatched.
    pub(crate) snap_changes: Vec<snap::SnapChange>,
    /// Scrollers whose snap positions changed during a smooth scroll: it
    /// snaps again as it ends.
    pub(crate) snap_held: Vec<Option<NodeId>>,
    /// `content-visibility: auto` relevancy.
    pub(crate) content: content_visibility::ContentRelevancy,
    /// The scroll anchors of scrolled element scroll containers.
    pub(crate) element_anchors: Vec<(NodeId, rabbithole_layout::ScrollAnchor)>,
    /// Image loading after the first layout (lazy, srcset, scripts).
    pub image_state: images::ImageState,
    /// Stylesheets and web fonts loading in the background.
    pub(crate) resources: resources::ResourceLoads,
    svg_filters: svg_filters::Cache,
    /// Hover / pressed-button state for pointer events.
    pub pointer: pointer::PointerState,
    /// Pinch zoom (see [`visual`]).
    pub(crate) visual: visual::VisualState,
    /// Incremental style/layout state (see [`incremental`]).
    pub incr: incremental::IncrementalState,
    /// Engine-wide id of this document's browsing context.
    pub frame_id: u64,
    /// Nesting depth (0 = top-level page).
    pub frame_depth: u32,
    /// Created only if another realm accesses this frame's DOM.
    frame_document_handle: Option<rabbithole_script::FrameDocument>,
    /// A frame retired while waiting to run pagehide and unload.
    unload_arena: Option<UnloadArena>,
    /// `window.name` from the hosting iframe's `name` attribute.
    pub frame_name: Option<String>,
    /// Inherited origin (about:blank / srcdoc frames).
    pub frame_origin: Option<String>,
    /// The hosting sandbox disables scripting for this page.
    pub(crate) frame_scripts_disabled: bool,
    pub(crate) frame_forms_disabled: bool,
    /// The hosting sandbox prevents sharing the creator's origin.
    pub(crate) frame_origin_sandboxed: bool,
    /// A sandbox applies ([`frames::DocumentSandbox::sandboxed`]).
    pub(crate) frame_sandboxed: bool,
    /// This document is a `file:` document or inherits the origin of one.
    pub(crate) file_origin: bool,
    /// `rabbithole_script::SANDBOX_*` bits of the hosting sandbox.
    pub(crate) frame_sandbox_flags: u32,
    /// Origins of this frame's ancestors, nearest first (`"null"` when
    /// opaque); empty for a top-level page.
    pub(crate) frame_ancestor_origins: Vec<String>,
    /// An owner in the frame chain has no rendered box.
    pub(crate) frame_hidden: bool,
    /// An offscreen embedded document: no animation ticks, throttled timers.
    pub(crate) offscreen: bool,
    /// Documents of this page's `<iframe>` elements.
    pub frames: frames::Frames,
    /// Running CSS transitions and animations.
    pub anim: animations::AnimationState,
    /// Stylesheet and style attribute CSP violations to report at their
    /// elements.
    pub(crate) csp_style_violations: Vec<StyleViolation>,
    /// Refused stylesheet content already reported: (element, content key).
    pub(crate) csp_style_reported: HashSet<(NodeId, u64)>,
}

enum UnloadArena {
    Queued(rabbithole_script::AuxiliaryDocument),
    Running(rabbithole_script::AuxiliaryDocument),
}

impl Page {
    /// Whether this document is refused `url` because it is a local resource;
    /// says so in the page's console.
    pub(crate) fn refuses_local(&mut self, url: &Url) -> bool {
        let refused = url.scheme == "file" && !self.local_files;
        if refused {
            self.script.console.push(("error".into(), rabbithole_net::local_refusal(url)));
            self.refused_local = Some(url.clone());
        }
        refused
    }

    /// Take the last local resource this document was refused, if any.
    pub fn take_refused_local(&mut self) -> Option<Url> {
        self.refused_local.take()
    }
}

impl Page {
    /// Retire the document when it leaves its frame, even when unloading
    /// scripts must wait for the caller to finish. Retained wrappers can
    /// immediately use the old DOM, including nodes adopted by the caller.
    fn retire_document(&mut self) -> Option<rabbithole_script::AuxiliaryDocument> {
        if self.frame_depth != 0 {
            self.doc.retire_frame_document();
        }
        // Keep this handle while handlers run so wrappers created during
        // unload share the same arena as previously retained wrappers.
        if let Some(handle) = &self.frame_document_handle {
            return handle.retire(&mut self.doc, self.url.to_string(), self.base_url.to_string());
        }
        // Same-origin frames share an agent: other realms may still hold
        // this document's nodes. Its realm keeps the document for them.
        if let Some(host) = self.script.host.as_mut().filter(|h| h.shares_agent()) {
            self.doc.url = Some(host.location_override().unwrap_or_else(|| self.url.to_string()));
            if self.doc.fallback_base.is_none() && self.url.scheme == "about" {
                self.doc.fallback_base = Some(self.base_url.to_string());
            }
            return host.retire_document(std::mem::replace(&mut self.doc, Document::new()));
        }
        None
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        match self.unload_arena.take() {
            Some(UnloadArena::Running(arena)) => arena.swap_for_unload(&mut self.doc),
            Some(UnloadArena::Queued(_)) => {}
            None => { self.retire_document(); }
        }
        // The passive parts (nodes, styles, layout, display list) are freed
        // later in slices when the embedder asked for it.
        if rabbithole_script::js::heap::teardown_deferred() {
            rabbithole_script::js::heap::park_passive(Box::new(deadpage::DeadPage::take(self)));
        }
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

fn shared_frame_agents_enabled() -> bool {
    std::env::var_os("RABBITHOLE_SHARED_REALMS").is_none_or(|value| value == "1")
}

impl Engine {
    pub fn new() -> Engine {
        rabbithole_style::install_supports_validator();
        let fonts = FontContext::new();
        fonts.load_system_fonts();
        let fonts = Rc::new(fonts);
        Engine {
            render_skipped_contents: false,
            system_generics: false,
            service_workers: Default::default(),
            fonts,
            loader: Loader::new(),
            scripting: true,
            shared_frame_agents: shared_frame_agents_enabled(),
            aux_windows: false,
            app_links: false,
            frame_caret: None,
            embedded: false,
            console_to_stderr: std::env::var("RH_JS_LOG").is_ok(),
            local_storage: Arc::new(Mutex::new(LocalStorage::default())),
            session_storage: Arc::new(Mutex::new(LocalStorage::session(Default::default()))),
            indexed_db: Default::default(),
            start: std::time::Instant::now(),
            device_pixel_ratio: 1.0,
            prefers_dark: false,
            screen_size: None,
            viewport_meta: None,
            dialog_policy: scripting::DialogPolicy::default(),
            window_context: None,
            link_download: None,
            frames: Default::default(),
            edit_clipboard: Default::default(),
            frame_context: Default::default(),
            frame_black: Default::default(),
            frame_isolation: None,
            auto_lazy_frames: std::env::var_os("RABBITHOLE_AUTO_LAZY_FRAMES").is_none_or(|v| v != "0"),
            visited: Default::default(),
        }
    }

    /// Engine without system font discovery (faster startup for tests/CLI).
    pub fn new_bundled_fonts_only() -> Engine {
        rabbithole_style::install_supports_validator();
        let fonts = Rc::new(FontContext::new());
        Engine {
            render_skipped_contents: false,
            system_generics: false,
            service_workers: Default::default(),
            fonts,
            loader: Loader::new(),
            scripting: true,
            shared_frame_agents: shared_frame_agents_enabled(),
            aux_windows: false,
            app_links: false,
            frame_caret: None,
            embedded: false,
            console_to_stderr: std::env::var("RH_JS_LOG").is_ok(),
            local_storage: Arc::new(Mutex::new(LocalStorage::default())),
            session_storage: Arc::new(Mutex::new(LocalStorage::session(Default::default()))),
            indexed_db: Default::default(),
            start: std::time::Instant::now(),
            device_pixel_ratio: 1.0,
            prefers_dark: false,
            screen_size: None,
            viewport_meta: None,
            dialog_policy: scripting::DialogPolicy::default(),
            window_context: None,
            link_download: None,
            frames: Default::default(),
            edit_clipboard: Default::default(),
            frame_context: Default::default(),
            frame_black: Default::default(),
            frame_isolation: None,
            auto_lazy_frames: std::env::var_os("RABBITHOLE_AUTO_LAZY_FRAMES").is_none_or(|v| v != "0"),
            visited: Default::default(),
        }
    }

    /// Persist `localStorage` to a file (loaded now, saved after script runs).
    pub fn set_local_storage_path(&mut self, path: std::path::PathBuf) {
        *self.local_storage.lock().unwrap() = LocalStorage::load(path);
    }

    /// Load IndexedDB snapshots for this profile and persist future commits.
    pub fn set_indexed_db_storage_path(&mut self, path: std::path::PathBuf) -> std::io::Result<()> {
        self.indexed_db = rabbithole_script::IndexedDbRegistry::open(path)?;
        Ok(())
    }

    /// Route `localStorage` and IndexedDB through `broker` instead of files
    /// (sandboxed renderer). Cache Storage stays in memory.
    pub fn set_storage_broker(&mut self, broker: Arc<dyn StorageBroker>) {
        self.local_storage = Arc::new(Mutex::new(LocalStorage::with_broker(broker.clone())));
        self.indexed_db = rabbithole_script::IndexedDbRegistry::with_broker(broker);
    }

    /// Configure Cache Storage data budgets without clearing existing entries.
    pub fn set_cache_storage_limits(&self, limits: rabbithole_script::CacheStorageLimits) -> Result<(), String> {
        self.service_workers.set_cache_storage_limits(limits)
    }
    pub fn cache_storage_usage(&self, origin: &Url) -> rabbithole_script::CacheStorageUsage {
        self.service_workers.cache_storage_usage(origin)
    }

    /// Use another engine's `localStorage` (engines on several threads,
    /// e.g. one per browser tab, then see the same data and file).
    pub fn share_local_storage(&mut self, storage: Arc<Mutex<LocalStorage>>) {
        self.local_storage = storage;
    }

    /// Keep `sessionStorage` in `storage`, which the embedder holds for the
    /// tab this engine shows a document of.
    pub fn share_session_storage(&mut self, storage: Arc<Mutex<LocalStorage>>) {
        self.session_storage = storage;
    }

    /// Synchronous convenience: load + build.
    pub fn load(&mut self, url: &str, viewport: Viewport) -> Result<Page, EngineError> {
        if let Some(target) = Url::parse(url).filter(|u| u.is_http()) {
            if let Some(page) = service_worker_navigation::load(self, target, viewport)? { return Ok(page); }
        }
        let loaded = self.loader.load(url, viewport)?;
        Ok(self.build_page(loaded, viewport))
    }

    /// Synchronous convenience for HTML source.
    pub fn load_html(&mut self, html: &str, url: Url, viewport: Viewport) -> Page {
        let loaded = self.loader.load_html(html, url, viewport);
        self.build_page(loaded, viewport)
    }

    /// Turn loaded resources into a styled, laid out page.
    pub fn build_page(&mut self, loaded: LoadedPage, viewport: Viewport) -> Page {
        let mut page = self.build_page_unscripted(loaded, viewport);
        self.finish_page_load(&mut page);
        page
    }

    /// First half of [`Engine::build_page`]: web fonts, style, layout and
    /// display list, without running scripts, so the page can be painted
    /// right away (progressive rendering). Call [`Engine::finish_page_load`]
    /// next (after filling `page.scripts` when they were deferred).
    /// Links of `page` whose destination is in the visited history (for
    /// `:visited`), recomputed when the DOM or the history changed. Only
    /// links within the document's own origin count.
    pub(crate) fn update_visited_links(&self, page: &mut Page, log: &rabbithole_dom::MutationLog, base: &str) {
        let visited = self.visited.borrow();
        let epoch = page.doc.epoch();
        // (A document changes its origin only by taking a `frame_origin`.)
        if let Some((old_epoch, count, old_base, old_origin)) = &mut page.incr.visited_key {
            if *count == visited.len() && old_base.as_str() == base && *old_origin == page.frame_origin
                && (*old_epoch == epoch || !touches_links(&page.doc, log, &page.state.visited))
            {
                *old_epoch = epoch;
                return;
            }
        }
        let mut links = HashSet::new();
        // How the addresses of the origin start (an opaque one has none).
        let origin = frames::page_origin(page);
        let within = format!("{origin}/");
        if !visited.is_empty() && !frames::is_opaque_origin(&origin) {
            // Destinations by `href` text, kept while the base URL is the
            // same (most links are unchanged from one restyle to the next).
            let (resolved_base, resolved) = &mut page.incr.link_targets;
            if resolved_base.as_str() != base || resolved.len() > 20_000 {
                base.clone_into(resolved_base);
                resolved.clear();
            }
            for n in page.doc.descendants(Document::ROOT) {
                let Some(el) = page.doc.element(n) else { continue };
                if !matches!(el.tag.as_str(), "a" | "area") {
                    continue;
                }
                let Some(href) = el.attr("href") else { continue };
                if !resolved.contains_key(href) {
                    resolved.insert(href.to_string(), page.base_url.join(href.trim()).map(|u| u.to_string()));
                }
                let target = &resolved[href];
                if target.as_ref().is_some_and(|t| t.starts_with(&within) && visited.contains(t)) {
                    links.insert(n);
                }
            }
        }
        if *page.state.visited != links {
            page.state.visited = std::sync::Arc::new(links);
        }
        page.incr.visited_key = Some((epoch, visited.len(), base.to_owned(), page.frame_origin.clone()));
    }

    /// Fetch the ICC profiles of the sheets' `@color-profile` rules that
    /// were not fetched yet (CSS Color 5 §9), like web fonts: `color(--name
    /// ...)` is invalid until its profile has arrived. True when a usable
    /// profile was added (styles must be computed again).
    pub(crate) fn load_color_profiles(&self, page: &Page, env: &MediaEnv) -> bool {
        if !self.loader.load_fonts {
            return false;
        }
        let base = page.base_url.to_string();
        let state = MatchState::default();
        let opts = StyleOptions { state: &state, resolve_url: &|b, raw| resolve_url(b, raw), document_base: &base };
        let mut urls: Vec<Url> = Vec::new();
        for (_, u) in rabbithole_style::color_profile::collect(&page.sheets, env, &opts) {
            if !rabbithole_style::color_profile::is_registered(&u) {
                if let Some(u) = Url::parse_absolute(&u) {
                    if !urls.contains(&u) && !refuses(&import_violations(&page.svg_filters.policies, &u)) {
                        urls.push(u);
                    }
                }
            }
        }
        if urls.is_empty() {
            return false;
        }
        let mut fetcher = self.loader.fetcher.clone();
        report_timings_to(&mut fetcher, &page.resource_timings);
        fetcher.restrict_local_network(page.network_restrictions);
        fetcher.local_files = page_files(page.local_files);
        fetcher.max_body = 4 * 1024 * 1024;
        let policy = page.referrer_policy;
        let results = fetcher.fetch_many_with_policy(&urls, 4, Destination::Style, Some(&page.url), &page.client(), &|_| policy);
        let mut added = false;
        for (u, r) in urls.iter().zip(results) {
            let body = r.ok().filter(|resp| resp.status == 0 || (200..300).contains(&resp.status)).map(|resp| resp.body);
            added |= rabbithole_style::color_profile::register(&u.to_string(), body.as_deref());
        }
        added
    }

    /// Fonts of `@font-face` rules that appeared after the page loaded
    /// (inserted style sheets, CSSOM edits) load like the initial ones.
    pub(crate) fn load_added_fonts(&self, page: &mut Page, uses_unloaded: bool) {
        if !self.loader.load_fonts {
            return;
        }
        let sig = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for f in &page.styles.font_faces {
                f.family.hash(&mut h);
                for s in &f.sources {
                    s.url.hash(&mut h);
                    s.format.hash(&mut h);
                    s.options.hash(&mut h);
                }
                f.weight.hash(&mut h);
                f.italic.hash(&mut h);
            }
            h.finish()
        };
        let first = page.incr.font_faces_seen().is_none();
        if page.incr.font_faces_seen() == Some(sig) && !uses_unloaded {
            return;
        }
        page.incr.set_font_faces_seen(sig);
        if page.styles.font_faces.is_empty() {
            return;
        }
        // Families of rules that appeared since the last flush load at once.
        let previous = page.incr.known_families();
        let current: HashSet<String> = page.styles.font_faces.iter().map(|f| f.family.to_ascii_lowercase()).collect();
        let fresh_families: HashSet<String> = current.difference(&previous).cloned().collect();
        page.incr.set_known_families(current);
        let csp = if first { Vec::new() } else { page_csp(page) };
        let sources = Sources::new(&csp);
        let loaded = if first {
            Vec::new()
        } else if !page.resources.in_background() {
            // Still loading: fetched at once (they delay `load`).
            let bound = self.loader.bound_to(page);
            let also: HashSet<String> = fresh_families.into_iter().chain(page.resources.waiting_families().cloned()).chain(page.resources.requested.iter().cloned()).collect();
            let registered = page.incr.registered_faces();
            // (One already on its way is neither asked for again nor waited
            // for here: it delays `load` itself.)
            bound.load_fonts_skipping(&page.doc, &page.styles, Some(&also), &|f| registered.contains(&face_key(f)) || page.resources.is_fetching(f, &bound, &sources), &sources)
        } else {
            // Families still waiting for their fonts stay picked (their
            // faces register once the fonts arrive).
            let mut also = fresh_families;
            also.extend(page.resources.waiting_families().cloned());
            also.extend(page.resources.requested.iter().cloned());
            let registered = page.incr.registered_faces();
            // (The cache is shared with other documents: see `may_use`.)
            let loader = if self.loader.fetcher.net.access().is_some() { self.loader.bound_to(page) } else { self.loader.bound_to_frames_of(page) };
            let (mut loaded, fetch) = loader.load_fonts_deferred(&page.doc, &page.styles, Some(&also), &|f| registered.contains(&face_key(f)), &sources);
            // `font-display: fallback` / `optional` past their swap period.
            loaded.retain(|f| !page.resources.given_up.contains(&face_key(&f.face)));
            if !fetch.requests.is_empty() {
                self.start_font_loads(page, fetch);
            }
            loaded
        };
        page.report_found(sources.take());
        self.register_web_fonts(page, &loaded);
        if !first {
            page.doc.css_font_faces = css_font_faces(&page.styles.font_faces, &loaded, &page.incr.registered_faces(), &page.resources.first_paint);
        }
        let unloaded: HashSet<String> = page.styles.font_faces.iter()
            .filter(|f| !page.doc.css_font_faces.iter().any(|c| c.family == f.family && c.status == "loaded"))
            .map(|f| f.family.to_ascii_lowercase()).collect();
        page.incr.set_unloaded_families(unloaded);
    }

    /// Give `loaded` to the page's fonts, leaving out those it has, and
    /// mark what names their families to be styled and laid out again.
    pub(crate) fn register_web_fonts(&self, page: &mut Page, loaded: &[LoadedFont]) {
        let mut added = false;
        let mut added_families: HashSet<String> = HashSet::new();
        let fonts_before = page.fonts.selection_generation();
        for f in loaded {
            let key = format!("{:?}", (f.face.family.to_ascii_lowercase(), f.face.weight, f.face.italic, f.face.stretch, &f.face.unicode_range, f.data.len()));
            page.incr.note_registered_face(face_key(&f.face));
            if page.incr.register_web_font(key) {
                let ids = page.fonts.add_font_face_with_metrics(&f.face.family, f.face.weight, f.face.italic, f.face.stretch, f.face.unicode_range.as_deref(), f.face.metric_overrides, &f.data);
                if !f.face.feature_settings.is_empty() {
                    for id in ids {
                        page.fonts.set_face_features(id, &f.face.feature_settings);
                    }
                }
                added = true;
                added_families.insert(f.face.family.to_ascii_lowercase());
            }
        }
        // Requested families stop taking part once their faces are in (the
        // font budget of later picks is for faces still to load).
        if !added_families.is_empty() {
            page.resources.requested.retain(|f| !added_families.contains(f));
        }
        if added {
            // Only text whose `font-family` names an added family can
            // change (glyphs, metrics, font-relative units).
            let names = |list: &Vec<String>| list.iter().any(|f| added_families.contains(&f.trim().trim_matches(|c| c == '"' || c == '\'' || c == rabbithole_gfx::AFTER_GENERIC).to_ascii_lowercase()));
            let mut affected: Vec<NodeId> = Vec::new();
            let mut last: Option<(&Vec<String>, bool)> = None;
            let st = &page.styles;
            for n in 0..st.styles.len() {
                let mut hit = false;
                for s in [st.styles.get(n), st.before.get(n), st.after.get(n), st.marker.get(n), st.first_letter.get(n), st.first_line.get(n)].into_iter().flatten().flatten() {
                    let h = match last {
                        Some((l, h)) if *l == s.font_family_list => h,
                        _ => {
                            let h = names(&s.font_family_list);
                            last = Some((&s.font_family_list, h));
                            h
                        }
                    };
                    hit |= h;
                }
                if hit {
                    affected.push(n);
                }
            }
            if !page.incr.fonts_added(&page.fonts, fonts_before, affected) {
                page.incr.mark_layout_full();
            }
        }
    }

    pub fn build_page_unscripted(&self, mut loaded: LoadedPage, viewport: Viewport) -> Page {
        // The browser checks the response headers before releasing the
        // body. Repeat the check at commit for synthetic and worker loads.
        let blocked_embed = self.has_remote_parent() && self.frame_context.borrow().is_none()
            && !self.allows_remote_response(&loaded);
        if blocked_embed {
            loaded = self.loader.load_html("<!doctype html><body></body>", Url::parse("data:text/html,").expect("data URL"), viewport);
        }
        // (Where it leads inside the document is another destination: a link
        // to a part of the page is not visited until it is followed.)
        self.visited.borrow_mut().extend([loaded.url.to_string(), loaded.url.without_fragment().to_string()]);
        let fonts = Rc::new(self.fonts.document_scope());
        // (The browser's own pages keep the bundled fonts.)
        if self.system_generics && (loaded.url.scheme != "about" || matches!(loaded.url.path.as_str(), "blank" | "srcdoc")) {
            fonts.use_system_generics();
        }
        let mut registered = HashSet::new();
        let mut initial_web_fonts = Vec::new();
        for f in &loaded.fonts {
            // Faces that differ only in unicode-range (the subsets of a
            // hosted font) are all needed: each covers its own characters.
            let key = (f.face.family.to_ascii_lowercase(), f.face.weight, f.face.italic, f.face.stretch, f.face.unicode_range.clone());
            if registered.insert(key.clone()) {
                initial_web_fonts.push((format!("{:?}", (key.0, key.1, key.2, key.3, &key.4, f.data.len())), face_key(&f.face)));
                let ids = fonts.add_font_face_with_metrics(&f.face.family, f.face.weight, f.face.italic, f.face.stretch, f.face.unicode_range.as_deref(), f.face.metric_overrides, &f.data);
                if !f.face.feature_settings.is_empty() {
                    for id in ids {
                        fonts.set_face_features(id, &f.face.feature_settings);
                    }
                }
            }
        }
        let has_dynamic_rules = loaded.sheets.iter().any(sheet_has_dynamic_rules);
        let target = target_id(loaded.url.fragment.as_deref());
        let loaded_sandbox = loaded.sandbox;
        let mut frame = self.frame_context.borrow_mut().take();
        let inherited_policy = frame.as_mut().and_then(|f| f.inherited_policy.take());
        // Documents with a local scheme inherit their creator's policies,
        // ahead of any of their own.
        let local_scheme = loaded.url.scheme == "blob" || loaded.url.scheme == "data" || loaded.url.is_inherited_document();
        if local_scheme {
            if let Some(f) = frame.as_mut() {
                let mut headers = std::mem::take(&mut f.inherited_csp);
                if !headers.is_empty() {
                    headers.append(&mut loaded.csp_headers);
                    loaded.csp_headers = headers;
                }
            }
        }
        let referrer_policy = document_referrer_policy(&loaded.doc).or(loaded.referrer_policy).unwrap_or_default();
        let style_refusals = std::mem::take(&mut loaded.style_refusals);
        let violations_found = std::mem::take(&mut loaded.violations_found);
        let file_origin = loaded.url.scheme == "file" || frame.as_ref().is_some_and(|f| f.file_origin);
        let phone = loaded.phone_viewport.filter(|_| self.viewport_meta.is_some() && frame.is_none() && !self.has_remote_parent());
        let mut page = Page {
            live: LivePage::new(),
            local_files: loaded.local_files && !frame.as_ref().is_some_and(|f| f.origin_sandboxed),
            refused_local: None,
            referrer_policy,
            csp_headers: loaded.csp_headers,
            permissions_policy: loaded.permissions_policy,
            network_restrictions: loaded.network_restrictions,
            reporting_endpoints: loaded.reporting_endpoints,
            referrer: loaded.referrer,
            resource_timings: loaded.resource_timings,
            early: loaded.early,
            fonts,
            url: loaded.url,
            base_url: loaded.base_url,
            srcdoc: loaded.srcdoc,
            made_by: loaded.made_by,
            doc: loaded.doc,
            title: loaded.title,
            status: loaded.status,
            sheets: loaded.sheets,
            styles: StyledTree::empty(),
            layout: empty_layout(),
            display_list: DisplayList::default(),
            images: loaded.images.into_iter().collect(),
            video_sources: Vec::new(),
            background_images: loaded.background_images.into_iter().collect(),
            scripts: loaded.scripts,
            viewport,
            background: Color::TRANSPARENT,
            page_scroll: (0.0, 0.0),
            scroll_offsets: HashMap::new(),
            state: MatchState { target_id: target, ..Default::default() },
            has_dynamic_rules,
            script: ScriptState::default(),
            requested_scroll: None,
            manual_scroll_restoration: false,
            scroll_anchored: false,
            snap_layouts: 0,
            snap_root: None,
            initial_scroll: Default::default(),
            scroll_snapshots: Default::default(),
            snapping: false,
            scroll_by: false,
            scroll_in_flight: Vec::new(),
            scroll_serial: 0,
            scroll_done: Vec::new(),
            scroll_joined: Vec::new(),
            scroll_preview: None,
            scroll_cancelled: Vec::new(),
            script_scroll_behavior: rabbithole_script::ScrollBehavior::Instant,
            snap_sigs: Vec::new(),
            carousel: Default::default(),
            scroll_animations: Vec::new(),
            scroll_animation_due: 0.0,
            user_scrolls: Default::default(),
            scroll_anchor: None,
            element_anchors: Vec::new(),
            content: Default::default(),
            snap_changes: Vec::new(),
            snap_held: Vec::new(),
            pointer: pointer::PointerState::default(),
            visual: visual::VisualState::new(phone),
            sheet_signature: 0,
            prefers_dark: frame.as_ref().map_or(self.prefers_dark, |f| f.dark),
            color_scheme_meta: None,
            cosmetic_rescan: false,
            cosmetic_sheet: None,
            overlays: Default::default(),
            standing: None,
            overlay_host: frame.as_ref().and_then(|f| f.overlay_host.clone()),
            image_state: images::ImageState::default(),
            resources: Default::default(),
            svg_filters: Default::default(),
            incr: incremental::IncrementalState::default(),
            frame_id: frame.as_ref().map(|f| f.id).unwrap_or_else(frames::new_frame_id),
            frame_depth: frame.as_ref().map(|f| f.depth).unwrap_or(0),
            frame_document_handle: None,
            unload_arena: None,
            frame_name: frame.as_ref().and_then(|f| f.name.clone()),
            frame_scripts_disabled: frame.as_ref().is_some_and(|f| f.scripts_disabled),
            frame_forms_disabled: frame.as_ref().is_some_and(|f| f.forms_disabled),
            frame_origin_sandboxed: frame.as_ref().is_some_and(|f| f.origin_sandboxed),
            frame_sandboxed: frame.as_ref().is_some_and(|f| f.sandboxed),
            file_origin,
            frame_sandbox_flags: frame.as_ref().map_or_else(|| self.remote_sandbox_flags(), |f| f.sandbox_flags),
            frame_ancestor_origins: frame.as_ref().map(|f| f.ancestor_origins.clone()).unwrap_or_default(),
            frame_hidden: frame.as_ref().is_some_and(|f| f.hidden),
            offscreen: false,
            frame_origin: frame.and_then(|f| f.origin),
            frames: frames::Frames::default(),
            anim: animations::AnimationState::default(),
            csp_style_violations: Vec::new(),
            csp_style_reported: HashSet::new(),
        };
        page.frames.inherited_policy = inherited_policy;
        if page.frame_depth == 0 && self.frame_isolation.is_some() {
            self.attach_remote_parent(&mut page);
        }
        // A sandboxed HTTP document can run in its own credentialless
        // renderer. Local opaque placeholders still have no active document.
        if blocked_embed || (self.frame_isolation.is_some() && page.frame_depth != 0 && page.frame_origin_sandboxed) {
            page.frames.isolated_opaque = true;
            page.frame_origin = Some("null".into());
            page.frame_origin_sandboxed = true;
            page.local_files = false;
            page.frame_forms_disabled = true;
            page.frame_scripts_disabled = true;
        }
        // What the document was loaded under, on top of its container's.
        if loaded_sandbox.opaque_origin && !page.frame_origin_sandboxed {
            page.frame_origin = Some(frames::opaque_origin_of(page.frame_id));
            page.frame_origin_sandboxed = true;
            page.local_files = false;
        }
        page.frame_scripts_disabled |= loaded_sandbox.scripts_disabled;
        page.frame_forms_disabled |= loaded_sandbox.forms_disabled;
        page.frame_sandbox_flags |= loaded_sandbox.flags;
        page.frame_sandboxed |= loaded_sandbox.sandboxed;
        // A window the embedder opens in a tab of its own cannot take the
        // sandbox with it, so a document whose popups must keep it opens none.
        if page.frame_depth == 0 && !self.aux_windows && (self.window_context.is_some() || self.has_remote_parent())
            && loaded_sandbox.flags & rabbithole_script::SANDBOX_KEEP_IN_POPUPS != 0 {
            page.frame_sandbox_flags |= rabbithole_script::SANDBOX_NO_POPUPS;
        }
        for (key, face) in initial_web_fonts {
            page.incr.register_web_font(key);
            // (Or a later sheet has it fetched again once the shared
            // caches let go of it.)
            page.incr.note_registered_face(face);
        }
        if page.frame_depth != 0 {
            // Only the top-level document runs the autofocus steps. A nested
            // document would otherwise collect candidates forever and walk
            // every inserted subtree for them.
            page.doc.stop_document_autofocus();
        }
        if page.frame_depth == 0 {
            if let Some(context) = &self.window_context {
                if page.url.is_blank_document() {
                    if let Some(info) = context.host.info(context.id) {
                        // A popup inherits from the document that opened it.
                        page.local_files &= info.opener.is_none() && info.origin == "null";
                        page.frame_origin = Some(info.origin);
                        page.file_origin |= info.file_origin;
                        page.inherit_about_base(info.base_url);
                        page.inherit_window_policy(info.policy);
                    }
                }
                let own = page_csp(&page).into_iter().map(|p| (p.serialized, p.report_only)).collect();
                let policy = rabbithole_script::WindowPolicy { csp: own, sandboxed: false, referrer: Some(page.referrer_policy) };
                context.host.document_changed(context.id, page.url.clone(), frames::serialize_origin(&frames::page_origin(&page)), policy);
            }
        }
        if self.scripting && !page.frame_scripts_disabled {
            if let Some(script) = page.scripts.iter().find(|script| script.runs_during_parse()) {
                page.frames.begin_parser_lazy_frames(&page.doc, script.node);
                page.script.parser_waits_at = Some((script.node, page.doc.node_count()));
            }
            page.script.before_scripts = true;
        }
        page.viewport = page.layout_viewport();
        page.script.dialog_policy = self.dialog_policy.clone();
        page.sheet_signature = stylesheet_signature(&page.doc);
        page.color_scheme_meta = document_color_scheme(&page.doc);
        page.resources.progressive = self.loader.defer_scripts && page.frame_depth == 0;
        let mut late_sheets = std::mem::take(&mut loaded.late_sheets);
        self.apply_load_time_style_policy(&mut page, style_refusals, &mut late_sheets);
        page.report_found(violations_found);
        if let Some(pending) = loaded.pending_fonts.take() {
            self.adopt_pending_fonts(&mut page, pending);
        }
        if !late_sheets.is_empty() {
            self.start_css_loads(&mut page, late_sheets);
        }
        // Element hiding (computed once here, once at `load`).
        let origin = page.srcdoc.as_ref().map_or_else(|| page.url.clone(), |s| s.fallback_base.clone());
        page.cosmetic_sheet = self.loader.cosmetic_sheet(&page.doc, Some(&origin));
        if let Some(sheet) = page.cosmetic_sheet.clone() {
            page.sheets.push(sheet);
        }
        // (Before the first picture.)
        self.set_overlay_site_of_new(&mut page);
        if let Some(fragment) = page.url.fragment.clone() {
            page.set_target(Some(&fragment));
        }
        self.restyle(&mut page);
        page
    }

    /// Content Security Policy and Subresource Integrity for the styles of a
    /// page just built: sheets are collected again under the policy, and
    /// `style` attributes are checked against `style-src-attr`. Nothing
    /// happens for a page without policy or refusals.
    fn apply_load_time_style_policy(&self, page: &mut Page, mut refusals: Vec<StyleRefusal>, late: &mut Vec<CssRequest>) {
        let (csp, header_len, first_meta) = page_csp_ordered(page);
        // A sandboxed document's CORS sheets are asked for again under its
        // own origin, which the load could not always know.
        let opaque_cors = page.frame_origin_sandboxed && page.doc.descendants(Document::ROOT).any(|n| page.doc.is_element(n, "link") && page.doc.attr(n, "crossorigin").is_some());
        // (Its sheets too, if the load went by policies that are not its own.)
        if !csp.is_empty() || opaque_cors || refusals.iter().any(|r| r.csp) {
            let origin = page.srcdoc.as_ref().map_or_else(|| page.url.clone(), |s| s.fallback_base.clone());
            refusals.clear();
            late.clear();
            let wait = if page.resources.progressive { Wait::InUse(late) } else { Wait::All };
            page.sheets = self.loader.for_files_of(page).collect_stylesheets_with(&page.doc, &page.base_url, page_media_env(page, self.scripting, self.device_pixel_ratio), wait, Some(&origin), &csp, &mut refusals);
            page.has_dynamic_rules = page.sheets.iter().any(sheet_has_dynamic_rules);
            let mut found = Vec::new();
            for n in page.doc.descendants(Document::ROOT) {
                let Some(value) = page.doc.element(n).and_then(|el| el.attr("style")) else { continue };
                let hash = |alg: &str| rabbithole_script::digest_base64(alg, value.as_bytes());
                // (Attributes parsed before the policy's `<meta>`, such as
                // the root element's, are not subject to it.)
                let policies = if first_meta.is_some_and(|m| n < m) { &csp[..header_len] } else { &csp[..] };
                let violations = rabbithole_net::csp::check_inline(policies, "style-src-attr", None, &hash);
                if !violations.is_empty() {
                    found.push((n, violations.iter().any(|v| !v.report_only), value.to_string()));
                }
            }
            for (n, blocked, value) in found {
                if blocked {
                    page.doc.csp_blocked_style_attrs.insert(n);
                }
                page.csp_style_violations.push(StyleViolation { node: n, effective: "style-src-attr", url: None, source: value, found: Vec::new() });
            }
            // Inline event handler attributes are checked (and reported) as
            // the parser creates them; the script side finds which fail.
            let handlers: Vec<NodeId> = page.doc.descendants(Document::ROOT).filter(|&n| page.doc.element(n).is_some_and(|el| el.attrs.iter().any(|(name, _)| name.starts_with("on") && name.len() > 2))).collect();
            for n in handlers {
                page.csp_style_violations.push(StyleViolation { node: n, effective: "script-src-attr", url: None, source: String::new(), found: Vec::new() });
            }
        }
        page.svg_filters.policies = csp;
        if !refusals.is_empty() {
            page.apply_style_refusals(refusals);
            if !page.doc.blocked_sheets.is_empty() {
                self.queue_link_events(page);
            }
        }
    }

    /// Second half of [`Engine::build_page`]: run the page's scripts (load
    /// events included), then apply `<meta http-equiv=refresh>`. What the
    /// scripts asked for (navigation, windows, dialogs, scrolling) is left
    /// on the page for the embedder.
    pub fn finish_page_load(&self, page: &mut Page) {
        self.start_page_load_scripts(page);
        while !self.continue_page_load(page, None) {}
    }

    /// [`Engine::finish_page_load`] in steps: queue the load-time scripts,
    /// then call [`Engine::continue_page_load`] until it returns true
    /// (painting and handling input in between keeps the page responsive
    /// while a long list of scripts runs).
    pub fn start_page_load_scripts(&self, page: &mut Page) {
        if self.scripting && (!page.scripts.is_empty() || has_inline_handlers(&page.doc) || has_media_elements(&page.doc) || page.script.service_worker_client.is_some()) {
            self.begin_page_scripts(page);
        }
    }

    /// Run load-time scripts for about `slice` (`None`: all); once they are
    /// done, apply `<meta http-equiv=refresh>`. Returns true when the load
    /// is complete.
    pub fn continue_page_load(&self, page: &mut Page, slice: Option<std::time::Duration>) -> bool {
        let out = if self.page_scripts_pending(page) {
            let Some(out) = self.run_page_scripts_for(page, slice) else {
                return false;
            };
            out
        } else {
            self.complete_document_without_scripts(page)
        };
        // Keep what the scripts asked for during load (redirects via
        // `location`, `window.open`, dialogs) for the embedder to apply.
        if out.navigation.is_some() {
            page.script.pending_navigation = out.navigation;
        }
        page.script.new_windows.extend(out.new_windows);
        page.script.dialogs.extend(out.dialogs);
        if out.scroll_to.is_some() {
            page.requested_scroll = out.scroll_to;
        }
        page.visual.moved = out.visual_to.or(page.visual.moved);
        self.shrink_oversized_images(page);
        // `<meta http-equiv="refresh" content="N; url=...">` (N <= 5 s is
        // followed right away; longer delays are left to the user).
        if page.script.pending_navigation.is_none() {
            page.script.pending_navigation = page.take_meta_refresh(self.scripting, false);
        }
        true
    }

    /// Take the navigation a page requested by itself (script redirect or
    /// meta refresh), if any.
    pub fn take_page_navigation(&self, page: &mut Page) -> Option<PendingNavigation> {
        page.script.pending_navigation.take()
    }

    /// Bring style, layout and the display list up to date (after DOM,
    /// viewport or selector-state changes). Incremental: only what changed
    /// is restyled, rebuilt and laid out again (see [`incremental`]).
    pub fn restyle(&self, page: &mut Page) {
        let before = page.incr.generation();
        let t = std::time::Instant::now();
        self.flush_style(page);
        let t_style = t.elapsed();
        self.relayout_only(page);
        if incremental::debug_enabled() {
            eprintln!("[incr] restyle: style {:?}, layout+dl {:?}", t_style, t.elapsed() - t_style);
        }
        // (Re)select image sources for the new viewport / DOM and start
        // lazy or script-requested loads; cached results show right away.
        // Nothing changed: nothing to select (scrolling syncs lazy images).
        // Script-set sources (`img.src`, `new Image()`, possibly detached) are
        // selected even when no restyle happened.
        let script_images = !page.image_state.script_nodes.is_empty();
        let dpr_changed = page.incr.take_dpr_change(self.device_pixel_ratio);
        if (page.incr.generation() != before || dpr_changed || script_images) && self.sync_images(page) {
            self.relayout_only(page);
        }
        if page.incr.generation() != before || dpr_changed {
            // Layout moved or resized images: their display variants follow.
            self.schedule_image_variants(page);
        }
        self.sync_frames(page);
    }

    /// Current computed style of one element, including any pending layout
    /// on which a custom function can depend.
    pub fn computed_style_now(&self, page: &mut Page, node: NodeId) -> Option<Rc<rabbithole_style::ComputedStyle>> {
        self.flush_computed_style(page);
        page.styles.get(node).cloned().or_else(|| self.unrendered_style(page, node))
    }

    /// Bring layout + display list up to date (images, scroll offsets or
    /// styles changed); only damaged boxes are laid out again.
    pub fn relayout_only(&self, page: &mut Page) {
        self.flush_display_list(page);
    }

    /// Rebuild only the display list (after scrolling: sticky/fixed boxes
    /// and inner scroll offsets).
    pub fn rebuild_display_list(&self, page: &mut Page) {
        if page.vt_suppressed() {
            // The last frame stays; the transition dirties the list again
            // when it captures the new state or is skipped.
            page.incr.mark_display_list_clean();
            return;
        }
        let vt_paint = self.vt_paint(page);
        let _font_units = rabbithole_style::values::scope_unit_fonts(Some(page.fonts.clone()), rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
        let Page { fonts, doc, styles, images, background_images, viewport, scroll_offsets, page_scroll, layout, display_list, incr, state, base_url: page_base, url, frame_origin, referrer_policy, svg_filters, anim, resource_timings, network_restrictions, .. } = page;
        let ctx = LayoutContext {
            doc,
            styles,
            fonts,
            images,
            background_images,
            viewport_width: viewport.width,
            viewport_height: viewport.height,
            scroll_offsets,
            page_scroll: *page_scroll,
        };
        // Highlight styles, only while something is selected or
        // highlighted.
        let highlights = highlight_styles(doc, styles, incr, state, page_base);
        svg_selection::update(doc, styles, incr, images, highlights.as_ref().and_then(|h| h.selection.as_ref()));
        let filters = svg_filters::Resolver {
            loader: &self.loader, page_url: url, inherited_origin: frame_origin.as_deref(),
            document: url, base: page_base, referrer_policy: *referrer_policy, cache: svg_filters, timings: resource_timings, restrictions: *network_restrictions,
        };
        // With a compositor: simple elements whose transform / opacity
        // animate become runs it can move without a repaint.
        let promoted = if anim.promote_layers { anim.compositor_nodes() } else { Default::default() };
        let built = if let Some(vt) = &vt_paint {
            rabbithole_layout::build_display_list_view_transition(layout, &ctx, highlights.as_ref(), Some(&filters), vt)
        } else if promoted.is_empty() {
            rabbithole_layout::build_display_list_with_resources(layout, &ctx, highlights.as_ref(), &filters)
        } else {
            rabbithole_layout::build_display_list_promoting(layout, &ctx, highlights.as_ref(), Some(&filters), &promoted)
        };
        let old = std::mem::replace(display_list, built);
        incr.display_list_replaced(old);
        incr.mark_display_list_clean();
        self.wake_animated_pictures(page);
    }

    /// The snapshots of the view transition elements `nodes` (see
    /// `rabbithole_layout::view_transition`): their painting without the
    /// `hidden` elements, `root` being the root element.
    pub(crate) fn vt_snapshots(&self, page: &mut Page, root: NodeId, hidden: &HashSet<NodeId>, hidden_backdrops: &HashSet<NodeId>, nodes: &[(NodeId, bool)]) -> Vec<Option<rabbithole_layout::view_transition::VtSnapshot>> {
        let _font_units = rabbithole_style::values::scope_unit_fonts(Some(page.fonts.clone()), rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
        let Page { fonts, doc, styles, images, background_images, viewport, scroll_offsets, page_scroll, layout, url, frame_origin, referrer_policy, svg_filters, base_url: page_base, frame_depth, resource_timings, network_restrictions, .. } = page;
        let ctx = LayoutContext {
            doc,
            styles,
            fonts,
            images,
            background_images,
            viewport_width: viewport.width,
            viewport_height: viewport.height,
            scroll_offsets,
            page_scroll: *page_scroll,
        };
        let filters = svg_filters::Resolver {
            loader: &self.loader, page_url: url, inherited_origin: frame_origin.as_deref(),
            document: url, base: page_base, referrer_policy: *referrer_policy, cache: svg_filters, timings: resource_timings, restrictions: *network_restrictions,
        };
        let vt = rabbithole_layout::view_transition::VtPaint { root_style: layout.root.style.clone(), root_node: root, groups: Vec::new(), hidden: hidden.clone(), hidden_backdrops: hidden_backdrops.clone(), opaque_canvas: *frame_depth == 0 };
        nodes.iter().map(|&(n, backdrop)| if backdrop {
            rabbithole_layout::capture_view_transition_backdrop(layout, &ctx, Some(&filters), n)
        } else {
            rabbithole_layout::capture_view_transition_snapshot(layout, &ctx, None, Some(&filters), &vt, n)
        }).collect()
    }

    /// Repaint when the document selection or the custom highlights
    /// changed since the display list was built (cheap when they did not).
    /// Returns whether there is something to paint: it was rebuilt, or a
    /// caret, which is no part of it, moved in editable content.
    pub fn sync_selection(&self, page: &mut Page) -> bool {
        let selection = page.doc.selection();
        let caret = selection.filter(|s| s.is_collapsed()).map(|s| s.start);
        let before = std::mem::replace(&mut page.incr.caret_at, caret);
        let now = selection.filter(|s| !s.is_collapsed());
        if now == page.display_list.selection && page.doc.custom_highlights_key() == page.display_list.highlights_key {
            return before != caret && [before, caret].into_iter().flatten().any(|p| page.doc.editing_host(p.node).is_some());
        }
        if page.incr.dirty() {
            self.flush_display_list(page);
        } else {
            self.rebuild_display_list(page);
        }
        true
    }

    /// Change the viewport (window resize).
    pub fn relayout(&mut self, page: &mut Page, viewport: Viewport) {
        page.viewport = viewport;
        self.restyle(page);
    }

    /// Update the page scroll position (sticky/fixed elements follow it).
    /// Cheap: only the display list is rebuilt, and only when the page has
    /// sticky or fixed boxes or inner scroll offsets.
    pub fn set_page_scroll(&self, page: &mut Page, x: f32, y: f32) {
        if page.page_scroll == (x, y) {
            return;
        }
        page.page_scroll = (x, y);
        page.initial_scroll.note_scroll(None);
        page.anim.tl_pending |= page.anim.has_timelines();
        // Scrolling invalidates the scroll anchor; select it again now
        // when the layout is current (else after the next layout, which
        // then is not adjusted).
        page.scroll_anchor = None;
        page.incr.anchor_fresh = false;
        if page.incr.layout_current() && !page.doc.has_mutations() {
            self.select_scroll_anchor(page);
        }
        if page.layout.viewport_anchored {
            // Fixed boxes anchored to scrolling content (or the reverse) move
            // with the page scroll: only a new layout places them.
            page.incr.invalidate_layout();
            self.relayout_only(page);
        } else if page.incr.depends_on_page_scroll(&page.layout) {
            self.rebuild_display_list(page);
        } else {
            // Only sticky boxes move: patch their translations in place.
            page.display_list.update_page_scroll((x, y), (page.viewport.width, page.viewport.height));
        }
        // The viewport's scroll markers (the root's, and the links of scroll
        // target groups) follow its position.
        let root = page.doc.html_element();
        if page.styles.carousel.iter().any(|(&n, c)| c.target_group || Some(n) == root) {
            self.flush_display_list(page);
        }
        self.sync_lazy_images(page);
        self.resume_visible_lazy_frames(page);
        // A picture that was left out of the animation clock because it was
        // far from the viewport may be near it now: run the clock again.
        if page.image_state.animation_parked {
            page.image_state.next_frame = Some(std::time::Instant::now());
        }
        // Scrolling brings skipped contents into range.
        if page.incr.layout_current() && !page.doc.has_mutations() && self.update_content_relevancy(page) {
            self.rebuild_display_list(page);
        }
        if page.doc.html_element().and_then(|h| page.styles.get(h)).is_some_and(|s| s.rare.is_some() && snap::snap_type(s).is_some()) {
            self.note_snap_targets(page, None);
        }
    }

    /// Only a viewport scroll with a known relative intent can update
    /// the root's scrolled state. Raw embedder offsets, anchoring and
    /// automatic snap corrections all use set_page_scroll directly.
    fn viewport_scroll_motion(&self, page: &mut Page, from: (f32, f32)) {
        if page.page_scroll == from || !page.incr.has_containers {
            return;
        }
        let Some(html) = page.doc.html_element() else { return };
        if page.state.containers.get(&html).is_some_and(|c| c.scroll_state.is_some()) {
            let delta = (page.page_scroll.0 - from.0, page.page_scroll.1 - from.1);
            self.flush_layout_after_scroll(page, Some((html, delta)));
        }
    }

    /// Scroll the innermost scroll container under (x, y) (document
    /// coordinates) by (dx, dy). Returns false when there is none (the
    /// caller should scroll the page instead) or it is already at its limit.
    pub fn scroll_at(&self, page: &mut Page, x: f32, y: f32, dx: f32, dy: f32) -> bool {
        self.scroll_at_view(page, (x, y), (x, y), dx, dy)
    }

    /// [`Self::scroll_at`] for a point given in document coordinates and
    /// in viewport coordinates (the latter locates fixed boxes).
    pub fn scroll_at_view(&self, page: &mut Page, doc: (f32, f32), view: (f32, f32), dx: f32, dy: f32) -> bool {
        let (x, y) = doc;
        // A frame that is at its end hands the step to the containers
        // around it, then to the caller (the page).
        if self.frame_scroll_at(page, x, y, dx, dy) == Some(true) {
            return true;
        }
        let Some(info) = page.layout.scroll_container_under_axes(&page.doc, doc, view, (dx != 0.0, dy != 0.0)) else {
            return false;
        };
        let (end_x, end_y) = info.end;
        let nx = if info.user_axes.0 { clamp_scroll(info.offset.0 + dx, end_x) } else { info.offset.0 };
        let ny = if info.user_axes.1 { clamp_scroll(info.offset.1 + dy, end_y) } else { info.offset.1 };
        if (nx, ny) == info.offset {
            return false;
        }
        // With tiled rendering a step by the user lands on a whole device pixel, so the
        // contents move by whole pixels and what was painted can be kept. A step too small to move
        // a pixel keeps its fraction. Untiled rendering keeps the offset as it is.
        let tiled = crate::tiles::enabled();
        let snap = |old: f32, new: f32, end: f32| {
            if !tiled || new == old {
                return new;
            }
            let dpr = self.device_pixel_ratio.max(1.0);
            let to = clamp_scroll((new * dpr).round() / dpr, end);
            if to != old { to } else { new }
        };
        let (nx, ny) = (snap(info.offset.0, nx, end_x), snap(info.offset.1, ny, end_y));
        let delta = (nx - info.offset.0, ny - info.offset.1);
        page.initial_scroll.note_scroll(Some(info.node));
        if let Some(from) = page.layout.box_of(&page.doc, info.node).map(|b| b.scroll_offset) {
            self.note_user_scroll(page, Some(info.node), from);
        }
        self.apply_scroll_motion(page, info.node, info.axes.to_layout((nx, ny)), Some(delta));
        true
    }

    /// Whether `overscroll-behavior` keeps a user scroll that nothing under
    /// the point could take from moving the page (CSS Overscroll Behavior 1
    /// §3): on the scroll container there, or on a frame's root.
    pub fn overscroll_contained(&self, page: &Page, doc: (f32, f32), view: (f32, f32), dx: f32, dy: f32) -> bool {
        let contains = |node| {
            page.styles.get(node).is_some_and(|s| {
                (dx != 0.0 && s.overscroll_x != rabbithole_style::Overscroll::Auto) || (dy != 0.0 && s.overscroll_y != rabbithole_style::Overscroll::Auto)
            })
        };
        if let Some((node, x, y)) = page.frame_at_viewport(view.0, view.1) {
            if let Some(child) = page.frames.children.iter().find(|c| c.node == node).and_then(|c| c.page.as_ref()) {
                let root = child.doc.html_element();
                let at = (x + child.page_scroll.0, y + child.page_scroll.1);
                if self.overscroll_contained(child, at, (x, y), dx, dy)
                    || root.and_then(|n| child.styles.get(n)).is_some_and(|s| {
                        (dx != 0.0 && s.overscroll_x != rabbithole_style::Overscroll::Auto) || (dy != 0.0 && s.overscroll_y != rabbithole_style::Overscroll::Auto)
                    })
                {
                    return true;
                }
            }
        }
        page.layout.scroll_container_under_axes(&page.doc, doc, view, (dx != 0.0, dy != 0.0)).is_some_and(|info| contains(info.node))
    }

    /// Whether `overscroll-behavior-y` on the root or the body keeps a scroll
    /// past the top of the page to the page. (Either: pages set it on both.)
    /// Not on a page the user freed (`overlays`): that was part of the lock.
    pub fn overscroll_kept(&self, page: &Page) -> bool {
        if page.overlays_freed() { return false; }
        [page.doc.html_element(), page.doc.body()].into_iter().flatten()
            .any(|n| page.styles.get(n).is_some_and(|s| s.overscroll_y != rabbithole_style::Overscroll::Auto))
    }

    /// Whether a finger that pulls down at this point pulls the page itself,
    /// if that is at its top: no scroller or frame around the point has
    /// anything above to scroll to, and no `overscroll-behavior` keeps the
    /// scroll inside.
    pub fn pull_reaches_page(&self, page: &Page, doc: (f32, f32), view: (f32, f32)) -> bool {
        // (Where the content starts at the bottom the offsets are negative.)
        let above = |at: f32, end: f32| at > end.min(0.0) + 0.5;
        if let Some((node, x, y)) = page.frame_at_viewport(view.0, view.1) {
            if let Some(child) = page.frames.children.iter().find(|c| c.node == node).and_then(|c| c.page.as_ref()) {
                let at = (x + child.page_scroll.0, y + child.page_scroll.1);
                if above(child.page_scroll.1, child.viewport_scroll_end().1) || !self.pull_reaches_page(child, at, (x, y)) {
                    return false;
                }
            }
        }
        !self.overscroll_kept(page)
            && page.layout.scroll_containers_under_axes(&page.doc, doc, view, (false, true)).iter().all(|info| {
                !above(info.offset.1, info.end.1)
                    && page.styles.get(info.node).is_none_or(|s| s.overscroll_y == rabbithole_style::Overscroll::Auto)
            })
    }

    /// Move a scroll container's contents to `offset` (already clamped).
    fn apply_scroll_offset(&self, page: &mut Page, node: NodeId, offset: (f32, f32)) {
        self.apply_scroll_motion(page, node, offset, None);
    }

    /// The offset uses layout axes. Only relative scrolls carry a
    /// displacement, expressed in the physical axes of scroll-state().
    fn apply_scroll_motion(&self, page: &mut Page, node: NodeId, offset: (f32, f32), delta: Option<(f32, f32)>) {
        let before = page.scroll_offsets.insert(node, offset).unwrap_or_default();
        page.incr.element_moved = true;
        page.pointer.scroll_gen = page.pointer.scroll_gen.wrapping_add(1);
        page.anim.tl_pending |= page.anim.has_timelines();
        // Anchored boxes follow their anchors through scrolling, which only a
        // new layout resolves.
        let anchored = page.styles.any_position_area
            && page.doc.descendants(node).any(|n| page.styles.get(n).is_some_and(|s| s.anchor_names.is_some() || s.needs_anchor_layout()));
        if !page.incr.dirty() && !anchored && page.layout.set_scroll_offset(&page.doc, node, offset) {
            // Clean layout: scroll by translating the container's contents.
            page.incr.scrolled(node, offset);
            self.rebuild_display_list(page);
        } else {
            self.relayout_only(page);
        }
        self.reselect_element_anchor(page, node);
        if page.styles.get(node).is_some_and(|s| s.rare.is_some() && snap::snap_type(s).is_some()) {
            self.note_snap_targets(page, Some(node));
        }
        // `scroll-state()` queries look at the scroll position.
        if page.incr.has_containers && page.state.containers.get(&node).is_some_and(|c| c.scroll_state.is_some()) {
            self.flush_layout_after_scroll(page, delta.map(|d| (node, d)));
        }
        // Scroll markers and buttons follow the scroll position.
        if !page.styles.carousel.is_empty() {
            self.flush_display_list(page);
        }
        self.sync_scroller_images(page, node, before);
        self.resume_visible_lazy_frames(page);
    }

    /// Scroll state of an element's box: (scroll offset, scroll size). A
    /// box that does not clip reports its padding box (nothing scrolled).
    pub fn element_scroll(&self, page: &Page, node: NodeId) -> Option<((f32, f32), (f32, f32))> {
        let (b, _, axes) = page.layout.scrollport(&page.doc, node)?;
        if let Some(size) = b.unfragmented_scroll_size().filter(|_| !b.clips) {
            // Broken across columns: its scrolling area is that of the
            // unbroken box (CSSOM View in fragmentation, as browsers do).
            return Some(((0.0, 0.0), size));
        }
        let area = scrolling_area(b);
        let size = if b.clips { (area.0.max(b.scroll_width), area.1.max(b.scroll_height)) } else { area };
        Some((if b.clips { axes.to_physical(b.scroll_offset) } else { (0.0, 0.0) }, axes.pair(size)))
    }

    /// Scroll an element's scroll container to `(x, y)` (clamped; e.g.
    /// `element.scrollTop = ...`). Returns whether it moved.
    pub fn set_element_scroll(&self, page: &mut Page, node: NodeId, x: f32, y: f32) -> bool {
        let relative = page.scroll_by;
        self.set_element_scroll_with_intent(page, node, x, y, relative, true)
    }

    fn set_element_scroll_with_intent(&self, page: &mut Page, node: NodeId, x: f32, y: f32, relative: bool, snap: bool) -> bool {
        let Some((b, _, axes)) = page.layout.scrollport(&page.doc, node) else { return false };
        if !b.scroll_container {
            return false;
        }
        page.initial_scroll.note_scroll(Some(node));
        let (x, y) = axes.to_layout((x, y));
        // The scrolling area may extend past what layout recorded (content
        // overflowing through negative margins, end padding).
        // (Layout records that larger size once an offset needs it.)
        let area = scrolling_area(b);
        let end = b.scroll_end((b.scroll_width.max(area.0), b.scroll_height.max(area.1)));
        let to = (clamp_scroll(x, end.0), clamp_scroll(y, end.1));
        let current = b.scroll_offset;
        let from = page.scroll_by.then_some(current);
        let to = if snap { self.snap_position(page, Some(node), to, from) } else { to };
        if to == current {
            return false;
        }
        let delta = relative.then(|| axes.to_physical((to.0 - current.0, to.1 - current.1)));
        self.apply_scroll_motion(page, node, to, delta);
        true
    }

    /// Set the hovered element (None = nothing). Restyles only when the
    /// page has dynamic rules; returns true when a repaint is needed.
    pub fn set_hover(&self, page: &mut Page, node: Option<NodeId>) -> bool {
        if page.state.hovered == node {
            return false;
        }
        page.state.hovered = node;
        if page.has_dynamic_rules {
            self.restyle(page);
            true
        } else {
            false
        }
    }

    pub fn set_focus(&self, page: &mut Page, node: Option<NodeId>) -> bool {
        use rabbithole_script::focus::FocusUpdate;
        let update = if node.is_some() { FocusUpdate::ActivateContext } else { FocusUpdate::ClearElement };
        self.set_focus_with_update(page, node, update)
    }

    pub(crate) fn set_focus_with_update(&self, page: &mut Page, node: Option<NodeId>, update: rabbithole_script::focus::FocusUpdate) -> bool {
        let focused = {
            let mut registry = self.frames.borrow_mut();
            registry.update_focus(page.frame_id, node, update);
            if registry.document_has_focus(page.frame_id) { node } else { None }
        };
        let ring = page.state.focus_visible;
        let changed = self.update_page_focus(page, focused);
        // (The focus ring is the user agent's own `:focus-visible` rule.)
        if changed && (page.has_dynamic_rules || ring || page.state.focus_visible) {
            self.restyle(page);
        }
        changed
    }

    pub(crate) fn update_page_focus(&self, page: &mut Page, node: Option<NodeId>) -> bool {
        if page.state.focused == node {
            return false;
        }
        page.doc.break_edit_group();
        page.doc.focus_editing_host(node);
        page.pointer.sequential_focus_start = None;
        page.state.focused = node;
        page.state.focus_visible = node.map(|n| page.focus_should_be_visible(n)).unwrap_or(false);
        // The focused editable is the anchor's priority candidate.
        if page.page_scroll.1 > 0.0 || !page.element_anchors.is_empty() {
            if page.incr.layout_current() && !page.doc.has_mutations() {
                self.select_scroll_anchor(page);
            } else {
                page.incr.anchor_fresh = false;
            }
        }
        true
    }

    /// Paint the page region starting at (scroll_x, scroll_y) into `canvas`.
    pub fn render(&self, page: &Page, canvas: &mut Canvas, scroll_x: f32, scroll_y: f32) {
        self.render_scaled(page, canvas, scroll_x, scroll_y, 1.0);
    }

    /// Paint with a device scale (HiDPI / zoom): the page is laid out in
    /// CSS pixels for a viewport of `canvas size / scale` and painted
    /// magnified by `scale`. Scroll offsets are in CSS pixels.
    /// Child frames changed since [`Engine::present`] are painted from
    /// their current content (slower than presenting first).
    pub fn render_scaled(&self, page: &Page, canvas: &mut Canvas, scroll_x: f32, scroll_y: f32, scale: f32) {
        self.render_scaled_over(page, canvas, (scroll_x, scroll_y), scale, Color::WHITE);
    }

    /// [`Self::render_scaled`] over `backdrop`.
    pub(crate) fn render_scaled_over(&self, page: &Page, canvas: &mut Canvas, (scroll_x, scroll_y): (f32, f32), scale: f32, backdrop: Color) {
        // (A translucent background is painted by the display list over the
        // backdrop; filling it here too would apply it twice.)
        canvas.clear(backdrop);
        if page.background.a == 255 {
            let full = Rect::new(0.0, 0.0, canvas.width as f32, canvas.height as f32);
            canvas.fill_rect(full, page.background);
        }
        let area = Rect::new(scroll_x, scroll_y, canvas.width as f32 / scale, canvas.height as f32 / scale);
        let list = self.display_list_to_paint(page, Some(area));
        if (scale - 1.0).abs() > 1e-3 {
            canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            rabbithole_layout::paint(&list, canvas, &page.fonts, scroll_x, scroll_y);
            canvas.pop_transform();
        } else {
            rabbithole_layout::paint(&list, canvas, &page.fonts, scroll_x, scroll_y);
        }
    }
}

/// The response URL keeps the request's fragment unless a redirect gave
/// it its own (Fetch: "location URL's fragment").
fn inherit_fragment(url: &mut Url, requested: &Url) {
    if url.fragment.is_none() {
        url.fragment = requested.fragment.clone();
    }
}

/// Parse `href` against `base` with `doc`'s character encoding for the
/// query (HTML "encoding-parse a URL").
pub(crate) fn encoding_join(doc: &Document, base: &Url, href: &str) -> Option<Url> {
    if doc.character_set.eq_ignore_ascii_case("utf-8") {
        return base.join(href);
    }
    match rabbithole_net::encoding::Encoding::for_label(&doc.character_set) {
        Some(enc) => rabbithole_net::url::parse_with_encoding(href, Some(base), enc),
        None => base.join(href),
    }
}

fn empty_layout() -> LayoutTree {
    LayoutTree::empty()
}

/// `SvgTree::parse_view` for a document that sees the preference `dark`.
fn parse_svg(text: &str, viewport: Option<(f32, f32)>, fragment: Option<&str>, dark: bool) -> Option<rabbithole_svg::SvgTree> {
    let before = rabbithole_css::media::color_scheme();
    rabbithole_css::media::set_color_scheme(rabbithole_css::media::ColorScheme::new(dark, None));
    let tree = rabbithole_svg::SvgTree::parse_view(text, viewport, fragment);
    rabbithole_css::media::set_color_scheme(before);
    tree
}

/// An SVG document as an image, for elements of one color scheme.
fn svg_image(text: &Arc<str>, fragment: &Option<String>, dark: bool) -> Option<Image> {
    let tree = parse_svg(text, None, fragment.as_deref(), dark)?;
    let (w, h) = tree.resolve_size(None, None);
    let scale = if w.max(h) < 512.0 { 2.0 } else { 1.0 };
    let (pw, ph) = ((w * scale).round().clamp(1.0, 2048.0) as u32, (h * scale).round().clamp(1.0, 2048.0) as u32);
    rabbithole_tls::thread_local! {
        static SVG_FONTS: FontContext = FontContext::new();
    }
    let mut img = SVG_FONTS.with(|fonts| tree.rasterize(fonts, pw, ph)).with_natural_size(w.round().max(1.0) as u32, h.round().max(1.0) as u32);
    let (iw, ih, viewbox) = tree.intrinsic_size();
    // A zero `width` or `height` is a natural dimension of zero; a
    // zero height follows the width through the `viewBox` ratio.
    let zero = tree.zero_size();
    if zero.0 || zero.1 {
        let nw = if zero.0 { 0.0 } else { img.natural_width as f32 };
        let nh = match viewbox.filter(|v| v.w > 0.0 && v.h > 0.0) {
            _ if !zero.1 => img.natural_height as f32,
            Some(v) if !zero.0 => nw * v.h / v.w,
            _ => 0.0,
        };
        (img.natural_width, img.natural_height) = (nw.round() as u32, nh.round() as u32);
    }
    img.no_ratio = viewbox.is_none() && !(iw.is_some() && ih.is_some());
    // Natural dimensions (CSS Images 3 §4.1 / SVG 2 §8.2): each of
    // width and height when given in absolute units; the ratio from
    // both of them, else from the viewBox.
    let ratio = match (iw, ih) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some(w / h),
        (Some(_), Some(_)) => None,
        _ => viewbox.filter(|v| v.w > 0.0 && v.h > 0.0).map(|v| v.w / v.h),
    };
    let mut vector = rabbithole_gfx::image::Vector::new(iw, ih, ratio, Box::new(SvgImageRender { text: text.clone(), fragment: fragment.clone(), dark }));
    vector.zero_size = tree.zero_size();
    img.vector = Some(Arc::new(vector));
    Some(img)
}

/// Decode a raster image, or rasterize an SVG document at its intrinsic
/// size (×2 for crispness when scaled, capped at 2048 px).
fn decode_image(bytes: &[u8], content_type: &str, path: &str, fragment: Option<&str>) -> Option<Image> {
    let looks_svg = content_type.contains("svg")
        || path.to_ascii_lowercase().ends_with(".svg")
        || (bytes.len() > 5 && bytes.iter().take(512).any(|&b| b == b'<') && std::str::from_utf8(&bytes[..bytes.len().min(2048)]).map(|s| s.contains("<svg")).unwrap_or(false));
    if looks_svg {
        let text: Arc<str> = decode_text(bytes, None).into();
        let fragment = fragment.map(str::to_string);
        let mut img = svg_image(&text, &fragment, false)?;
        if text.contains("prefers-color-scheme") {
            let dark = svg_image(&text, &fragment, true).map(Arc::new);
            if let Some(vector) = img.vector.as_mut().and_then(Arc::get_mut) {
                vector.dark = dark;
            }
        }
        return Some(img);
    }
    Image::decode(bytes)
}

/// Renders an SVG image document at concrete sizes (re-parsed per new
/// size; renderings are cached by the image).
struct SvgImageRender {
    text: Arc<str>,
    /// The `<view>` shown (URL fragment).
    fragment: Option<String>,
    dark: bool,
}

impl rabbithole_gfx::image::VectorRender for SvgImageRender {
    fn render(&self, w: f32, h: f32, scale: f32) -> Option<Image> {
        rabbithole_tls::thread_local! {
            static SVG_FONTS: FontContext = FontContext::new();
        }
        let tree = parse_svg(&self.text, Some((w, h)), self.fragment.as_deref(), self.dark)?;
        Some(SVG_FONTS.with(|fonts| tree.rasterize_viewport(fonts, w, h, scale)))
    }
}

/// Rasterize inline `<svg>` elements of a document into images keyed by
/// node, so layout/paint treat them as replaced images (the pixels are
/// drawn when the page is presented, see [`present`]).
/// Rasterize the rendered outermost `<svg>` elements of the document (or
/// only the elements `only`) that have no image yet.
/// Roots using filters are added to `filtered` (they are rasterized again
/// when their content changes).
fn rasterize_inline_svgs(page: &mut Page, loader: &Loader, only: Option<&[NodeId]>) {
    let Page { doc, styles, images, incr, url, base_url, frame_origin, referrer_policy, svg_filters, resource_timings, network_restrictions, .. } = page;
    let filters = svg_filters::Resolver {
        loader, page_url: url, inherited_origin: frame_origin.as_deref(), document: url,
        base: base_url, referrer_policy: *referrer_policy, cache: svg_filters, timings: resource_timings, restrictions: *network_restrictions,
    };
    let (rendered, trees, pending) = (&mut incr.inline_svgs, &mut incr.svg_trees, &mut incr.pending_svgs);
    let mut roots = Vec::new();
    let candidates: Vec<NodeId> = match only {
        None => doc.shadow_including_descendants(Document::ROOT),
        Some(nodes) => nodes.to_vec(),
    };
    for n in candidates {
        if doc.is_element(n, "svg") && styles.get(n).is_some() {
            // Skip svg nested inside another svg.
            let nested = doc.ancestor_or_self(n, |a| a != n && doc.is_element(a, "svg")).is_some();
            if !nested {
                roots.push(n);
            }
        }
    }
    for n in roots {
        if images.contains_key(&n) {
            continue;
        }
        let Some(tree) = build_inline_svg(doc, styles, n, None, Some(&filters)) else { continue };
        rendered.insert(n);
        let Some(st) = styles.get(n) else { continue };
        let document = doc.parent(n) == Some(Document::ROOT) && doc.svg_root() == Some(n);
        let (w, h) = if document {
            // A standalone SVG takes its initial viewport from the page.
            // Build the percentage geometry at that size for the first hit
            // test and paint, without stretching a default-sized raster.
            (st.width.resolve(page.viewport.width).unwrap_or(page.viewport.width),
             st.height.resolve(page.viewport.height).unwrap_or(page.viewport.height))
        } else {
            let px = |l| match l { rabbithole_style::Length::Px(v) => Some(v), _ => None };
            tree.resolve_size(px(st.width), px(st.height))
        };
        if w <= 0.0 || h <= 0.0 || !w.is_finite() || !h.is_finite() {
            continue;
        }
        let scale = if w.max(h) < 256.0 { 2.0 } else { 1.0 };
        let (pw, ph) = ((w * scale).round().clamp(1.0, 2048.0) as u32, (h * scale).round().clamp(1.0, 2048.0) as u32);
        // Without a viewBox (and both width and height), the laid-out size
        // is the viewport: percentages resolve against it and user units
        // are CSS px.
        let (tree, kind, scale) = if tree.viewport_dependent() {
            let kind = present::SvgRaster::for_viewport(w, h, st.effective_zoom);
            let tree = build_inline_svg(doc, styles, n, kind.viewport(), Some(&filters)).unwrap_or(tree);
            // Rounding a subpixel width up to one pixel must not magnify
            // the other axis. Preserve the chosen sampling scale instead.
            let scale = if w < 1.0 { scale } else { pw as f32 / w };
            let scale = scale.min(2048.0 / h);
            (tree, kind, scale)
        } else {
            (tree, present::SvgRaster::Fixed(pw, ph), scale)
        };
        let tree = std::sync::Arc::new(tree);
        trees.insert(n, present::InlineSvg { uses: tree.outside_uses().into(), tree: Some(tree.clone()), kind });
        let p = present::PendingSvg::new(n, Some(tree), kind, scale);
        // Layout sees the raster's size now; the pixels are drawn when
        // the page is presented.
        images.insert(n, p.placeholder.clone());
        pending.push(p);
    }
}

/// The SVG renderer's tree of the inline `<svg>` root `n` (`viewport`:
/// its laid-out size when that is its viewport), with the page's styles.
pub(crate) fn build_inline_svg(doc: &Document, styles: &StyledTree, n: NodeId, viewport: Option<(f32, f32)>, resources: Option<&dyn rabbithole_svg::FilterResources>) -> Option<rabbithole_svg::SvgTree> {
    let style_of = |node: NodeId, prop: &str| -> Option<String> {
        let s = styles.get(node)?;
        match prop {
            "color" => Some(css_color(s.color)),
            "opacity" if s.opacity < 1.0 => Some(format!("{}", s.opacity)),
            "display" if s.display.is_none() => Some("none".into()),
            "visibility" if s.visibility == rabbithole_style::Visibility::Hidden => Some("hidden".into()),
            // A visible descendant can override a hidden ancestor even
            // when only the page stylesheet supplied the declaration.
            "visibility" if doc.parent(node).and_then(|p| styles.get(p))
                .is_some_and(|p| p.visibility == rabbithole_style::Visibility::Hidden) => Some("visible".into()),
            "pointer-events" if s.pointer_events != rabbithole_style::PointerEvents::Auto => Some(s.pointer_events.as_str().into()),
            // The page's font size where it differs from what the drawing
            // inherits (the root starts from the renderer's 16px), so the
            // renderer's own `font-size` attributes keep working.
            "font-size" => {
                // The SVG viewport already maps user units through the
                // page zoom. Compare both sizes in the same local units.
                let local = |style: &rabbithole_style::ComputedStyle| {
                    let size = style.computed_font_size();
                    if style.effective_zoom > 0.0 { size / style.effective_zoom } else { size }
                };
                let size = local(s);
                let inherited = if node == n { 16.0 } else { doc.parent(node).and_then(|p| styles.get(p)).map_or(16.0, |p| local(p)) };
                (size != inherited).then(|| format!("{size}px"))
            }
            // Likewise the page's font family list.
            "font-family" => {
                let inherited = if node == n { None } else { doc.parent(node).and_then(|p| styles.get(p)).map(|p| &p.font_family_list) };
                (!s.font_family_list.is_empty() && inherited != Some(&s.font_family_list)).then(|| rabbithole_gfx::listed_families(&s.font_family_list)).filter(|l| !l.is_empty())
            }
            "transform" => svg_transform_text(s, doc.attr(node, "transform")),
            "transform-origin" => s.transform3d.as_ref().filter(|t| t.origin_specified).map(|_| format!("{} {}", svg_length_text(&s.transform_origin.0), svg_length_text(&s.transform_origin.1))),
            "transform-box" => s.transform3d.as_ref().map(|t| t.transform_box).filter(|b| *b != rabbithole_style::TransformBox::ViewBox).map(|b| {
                match b {
                    rabbithole_style::TransformBox::ContentBox => "content-box",
                    rabbithole_style::TransformBox::BorderBox => "border-box",
                    rabbithole_style::TransformBox::FillBox => "fill-box",
                    rabbithole_style::TransformBox::StrokeBox => "stroke-box",
                    rabbithole_style::TransformBox::ViewBox => "view-box",
                }
                .to_string()
            }),
            _ => s.svg_props.iter().find(|(n, _)| n == prop).map(|(_, v)| rabbithole_svg::tokens_to_string(v).trim().to_string()),
        }
    };
    rabbithole_svg::SvgTree::from_styled_dom(doc, n, styles, &style_of, viewport, resources)
}

/// A length for the SVG renderer's transform parser: `Npx`, `N%` or
/// `Apx+B%`.
fn svg_length_text(l: &rabbithole_style::Length) -> String {
    match l {
        rabbithole_style::Length::Percent(p) => format!("{p}%"),
        rabbithole_style::Length::Calc(px, pct) => format!("{px}px+{pct}%"),
        other => format!("{}px", other.resolve_or_zero(0.0)),
    }
}

/// The element's CSS transform (`translate`, `rotate`, `scale` and
/// `transform`) for the SVG renderer, which resolves percentages against
/// the element's transform box. The SVG attribute supplies `transform`
/// when CSS leaves that property unspecified.
fn svg_transform_text(s: &rabbithole_style::ComputedStyle, attribute: Option<&str>) -> Option<String> {
    use rabbithole_style::TransformOp as T;
    if !s.has_transform() && !s.transform_specified {
        return None;
    }
    let matrix = |[a, b, c, d, x, y]: [f32; 6]| format!("matrix({a}, {b}, {c}, {d}, {x}, {y})");
    let mut out = String::new();
    for op in s.transform_ops().iter() {
        let f = match op {
            T::Translate(x, y) | T::Translate3d(x, y, _) => format!("translate({}, {})", svg_length_text(x), svg_length_text(y)),
            T::Scale(x, y) | T::Scale3d(x, y, _) => format!("scale({x}, {y})"),
            T::Rotate(a) => format!("rotate({a}rad)"),
            T::Rotate3d(x, y, z, a) if *x == 0.0 && *y == 0.0 && *z != 0.0 => format!("rotate({}rad)", if *z < 0.0 { -a } else { *a }),
            T::Skew(x, y) => format!("skew({x}rad, {y}rad)"),
            T::SkewX(x) => format!("skewX({x}rad)"),
            T::SkewY(y) => format!("skewY({y}rad)"),
            T::Matrix(m) => matrix(*m),
            other => matrix(rabbithole_gfx::mat4::flatten_2d(&rabbithole_style::op_matrix_3d(other, 0.0, 0.0))),
        };
        out.push_str(&f);
        out.push(' ');
    }
    if !s.transform_specified && s.transform.is_empty() {
        if let Some(value) = attribute {
            out.push_str(&matrix(rabbithole_svg::parse_transform_attribute(value)));
        }
    }
    Some(out)
}

fn css_color(c: Color) -> String {
    format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, c.a as f32 / 255.0)
}

rabbithole_tls::thread_local! {
    static MEDIA_SCREEN: std::cell::Cell<Option<(f32, f32)>> = const { std::cell::Cell::new(None) };
}

/// The display size (CSS px) that `device-width` measures; the top-level
/// viewport stands for it when unknown.
pub(crate) fn set_media_screen_size(size: Option<(f32, f32)>) {
    MEDIA_SCREEN.with(|s| s.set(size));
}

fn media_env(viewport: Viewport, scripting: bool) -> MediaEnv {
    MediaEnv { width: viewport.width, height: viewport.height, screen: true, scripting }
}

/// The media environment of a page. The top-level page's viewport is the
/// screen that `device-width` and friends measure, for it and its frames.
/// Sets the thread's device pixel ratio to `dpr` for the style pass.
fn page_media_env(page: &Page, scripting: bool, dpr: f32) -> MediaEnv {
    // Every frame depth shares the display's pixel ratio (`resolution`).
    rabbithole_css::media::set_device_pixel_ratio(dpr);
    if page.frame_depth == 0 {
        let screen = MEDIA_SCREEN.with(|s| s.get()).or_else(|| page.visual.phone.map(PhoneViewport::screen_css));
        rabbithole_css::media::set_device_size(Some(screen.unwrap_or((page.viewport.width, page.viewport.height))));
    }
    rabbithole_css::media::set_color_scheme(page.color_scheme());
    let mut env = media_env(page.viewport, scripting);
    if page.frame_depth > 0 {
        // A frame's viewport is clamped to 1px; a collapsed frame is 0.
        if env.width <= 1.0 {
            env.width = 0.0;
        }
        if env.height <= 1.0 {
            env.height = 0.0;
        }
    }
    env
}

/// The highlight pseudo-element styles needed to paint the selection and
/// the custom highlights (`None` when nothing is highlighted).
fn highlight_styles(doc: &Document, styles: &rabbithole_style::StyledTree, incr: &incremental::IncrementalState, state: &rabbithole_style::MatchState, base: &Url) -> Option<rabbithole_style::highlight::PaintHighlights> {
    let sel = doc.selection().filter(|s| !s.is_collapsed());
    if sel.is_none() && doc.custom_highlights().is_empty() {
        return None;
    }
    let se = incr.style_engine()?;
    let base_str = base.to_string();
    let opts = rabbithole_style::StyleOptions { state, resolve_url: &|b, r| resolve_url(b, r), document_base: &base_str };
    let originating = |ranges: &mut dyn Iterator<Item = (rabbithole_dom::BoundaryPoint, rabbithole_dom::BoundaryPoint)>| {
        let mut elements: Vec<NodeId> = Vec::new();
        for (a, b) in ranges {
            elements.extend(doc.text_in_range(a, b).into_iter().filter_map(|(t, _, _)| doc.flat_parent(t).or_else(|| doc.parent(t))));
        }
        elements.sort_unstable();
        elements.dedup();
        elements
    };
    let mut out = rabbithole_style::highlight::PaintHighlights::default();
    if let Some(sel) = sel {
        let mut elements = originating(&mut std::iter::once((sel.start, sel.end)));
        // Selected replaced elements are tinted with their own style.
        elements.extend(doc.replaced_in_range(sel.start, sel.end));
        elements.sort_unstable();
        elements.dedup();
        out.selection = Some(se.selection_styles(doc, &opts, styles, &elements));
    }
    // Painting order: priority, then registration order (later on top).
    let mut custom: Vec<(usize, &str, i32, Vec<(rabbithole_dom::BoundaryPoint, rabbithole_dom::BoundaryPoint)>)> = doc.custom_highlight_ranges().into_iter().enumerate().map(|(i, (n, p, r))| (i, n, p, r)).collect();
    custom.sort_by_key(|c| (c.2, c.0));
    for (_, name, _, ranges) in custom {
        if ranges.is_empty() {
            continue;
        }
        let which = rabbithole_css::PseudoElement::Highlight(rabbithole_css::selector::highlight_atom(name));
        let elements = originating(&mut ranges.iter().copied());
        let st = se.highlight_styles(doc, &opts, styles, &elements, which);
        out.custom.push((ranges, st));
    }
    Some(out)
}

fn resolve_url(base: &str, raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with("data:") {
        // (Images are kept under the parsed URL, which drops tabs and
        // newlines and encodes what is not ASCII.)
        let clean = raw.bytes().fold(true, |ok, b| ok & (0x20..0x7f).contains(&b));
        return if clean { Some(raw.to_string()) } else { Url::parse_absolute(raw).map(|u| u.to_string()) };
    }
    // (Subresources of dangling markup are not fetched.)
    if Url::potentially_dangling_markup(raw) {
        return None;
    }
    // Every `url()` of a cascade resolves against the same few bases:
    // keep the last one parsed.
    rabbithole_tls::thread_local! {
        static LAST_BASE: std::cell::RefCell<Option<(String, Option<Url>)>> = const { std::cell::RefCell::new(None) };
    }
    LAST_BASE.with(|last| {
        let mut last = last.borrow_mut();
        if last.as_ref().is_none_or(|(b, _)| b != base) {
            *last = Some((base.to_string(), Url::parse_absolute(base)));
        }
        last.as_ref().and_then(|(_, u)| u.as_ref()).and_then(|u| u.join(raw)).map(|u| u.to_string())
    })
}

/// Properties whose computed values the loader's resource discovery reads
/// (images, generated content, fonts) or that decide whether an element
/// is rendered at all, by group: a group's declarations are kept or left
/// out together, so the cascade of a kept property is unchanged.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DiscoveryGroup {
    /// `display`, `all`: whether an element (and so what it references)
    /// is rendered.
    Rendered,
    /// `content`: generated content (and whether `::before` / `::after`
    /// exist at all).
    Content,
    Font,
    Background,
    Mask,
    /// `border-image*` and `border`, which resets it.
    BorderImage,
    /// `list-style*`, for `list-style-image`.
    ListStyle,
    Cursor,
}

fn discovery_group(name: &str) -> Option<DiscoveryGroup> {
    let name = name.strip_prefix("-webkit-").unwrap_or(name);
    Some(match name {
        "display" | "all" => DiscoveryGroup::Rendered,
        "content" => DiscoveryGroup::Content,
        "font" | "font-family" => DiscoveryGroup::Font,
        "list-style" | "list-style-image" => DiscoveryGroup::ListStyle,
        "cursor" => DiscoveryGroup::Cursor,
        "shape-outside" => DiscoveryGroup::Mask,
        _ if name.starts_with("background") => DiscoveryGroup::Background,
        _ if name.starts_with("mask") => DiscoveryGroup::Mask,
        _ if name.starts_with("border-image") || name == "border" => DiscoveryGroup::BorderImage,
        _ => return None,
    })
}

/// Can the font of a generic family lack the character `c`? Then the web
/// fonts named after that family are asked for. (Letters of European
/// scripts and usual punctuation do not ask for one.) After `system-ui`,
/// which stands for the system's fonts of every script, only private-use
/// characters do.
pub(crate) fn needs_font_after_generic(c: u32, generic: rabbithole_gfx::Family) -> bool {
    if generic == rabbithole_gfx::Family::System {
        return matches!(c, 0xE000..=0xF8FF | 0xF0000..);
    }
    !(c < 0x590 || matches!(c, 0x1E00..=0x218F | 0xFE00..=0xFE0F | 0xFEFF | 0xFFFC | 0xFFFD))
}

/// Could a declaration value reference a resource: a URL, or a function
/// other than colours, math and gradients (`var()`, `image-set()`,
/// `attr()`... and anything unknown)?
fn may_reference_resource(value: &[rabbithole_css::Token]) -> bool {
    use rabbithole_css::Token;
    value.iter().any(|t| match t {
        Token::Url(_) | Token::BadUrl => true,
        Token::Function(f) => {
            let f = f.to_ascii_lowercase();
            let f = f.strip_prefix("-webkit-").unwrap_or(&f);
            !matches!(
                f,
                "rgb" | "rgba" | "hsl" | "hsla" | "hwb" | "lab" | "lch" | "oklab" | "oklch" | "color" | "color-mix" | "calc" | "min" | "max" | "clamp"
                    | "linear-gradient" | "radial-gradient" | "conic-gradient" | "repeating-linear-gradient" | "repeating-radial-gradient" | "repeating-conic-gradient"
            )
        }
        _ => false,
    })
}

/// The groups resource discovery needs for `doc` styled by `sheets`
/// (indexed by `DiscoveryGroup as usize`): a group whose declarations
/// cannot reference a resource can only produce values discovery ignores,
/// and `display` / `content` matter only when something they decide on
/// is looked at. `None`: keep every group (a `style` attribute uses a
/// function, so the sheets alone do not say which groups reference what).
fn discovery_groups(doc: &Document, sheets: &[Stylesheet]) -> Option<[bool; 8]> {
    fn scan(rules: &[Rule], res: &mut [bool; 8], font_faces: &mut bool) {
        for r in rules {
            match r {
                Rule::Style(sr) => {
                    for d in sr.declarations.iter() {
                        if let Some(g) = discovery_group(&d.name) {
                            if !res[g as usize] && may_reference_resource(&d.value) {
                                res[g as usize] = true;
                            }
                        }
                    }
                }
                Rule::Media { rules, .. } | Rule::Supports { rules, .. } => scan(rules, res, font_faces),
                Rule::FontFace(_) => *font_faces = true,
                _ => {}
            }
        }
    }
    let mut images = false;
    for n in doc.shadow_including_descendants(Document::ROOT) {
        let Some(el) = doc.element(n) else { continue };
        if el.attr("style").is_some_and(|v| v.contains('(')) {
            return None;
        }
        images |= images::is_image_element(doc, n);
    }
    let mut res = [false; 8];
    let mut font_faces = false;
    for s in sheets {
        scan(&s.rules, &mut res, &mut font_faces);
    }
    let background_attr = (0..doc.node_count()).any(|n| doc.attr(n, "background").is_some());
    use DiscoveryGroup as G;
    let mut keep = [false; 8];
    keep[G::Font as usize] = font_faces;
    keep[G::Background as usize] = res[G::Background as usize] || background_attr;
    keep[G::Mask as usize] = res[G::Mask as usize];
    keep[G::BorderImage as usize] = res[G::BorderImage as usize];
    keep[G::Cursor as usize] = res[G::Cursor as usize];
    // (`list-style-image` markers.)
    keep[G::ListStyle as usize] = res[G::ListStyle as usize];
    // Generated content is looked at for its images and, with web fonts,
    // its characters; it decides whether `::before` / `::after` (and
    // their backgrounds) exist.
    keep[G::Content as usize] = res[G::Content as usize] || keep[G::Font as usize] || keep[G::Background as usize] || keep[G::Mask as usize] || keep[G::BorderImage as usize] || keep[G::Cursor as usize];
    keep[G::Rendered as usize] = images || keep.iter().any(|&k| k);
    Some(keep)
}

/// `RH_VERIFY_DISCOVERY=1`: check every pruned discovery cascade against
/// the one with every group kept.
fn verify_discovery() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RH_VERIFY_DISCOVERY").is_ok_and(|v| !v.is_empty() && v != "0"))
}

/// What resource discovery reads from `styles` (for [`verify_discovery`]):
/// the rendered image elements, the resources the rendered elements and
/// their `::before` / `::after` reference, and (with web fonts) their
/// font families and generated text.
fn discovered(doc: &Document, styles: &StyledTree) -> Vec<String> {
    let mut out = Vec::new();
    for n in doc.shadow_including_descendants(Document::ROOT) {
        if images::is_image_element(doc, n) {
            out.push(format!("img {n} {}", styles.get(n).is_some()));
        }
    }
    let fonts = !styles.font_faces.is_empty();
    for (kind, list) in [("el", &styles.styles), ("before", &styles.before), ("after", &styles.after)] {
        for (n, s) in list.iter().enumerate() {
            let Some(s) = s else { continue };
            let border = s.border_image.as_deref().map(|b| &b.source);
            let list = s.list_style_image.as_deref().filter(|_| s.display == rabbithole_style::Display::ListItem);
            let cursor = s.cursor_images().into_iter().flat_map(|images| images.iter().map(|c| &c.image));
            let mask = s.mask_border.as_deref().map(|b| &b.image.source);
            let images: Vec<String> = s.background_layers.iter().chain(s.mask_layers.iter()).map(|l| &l.image).chain(border).chain(list).chain(mask).chain(cursor).chain(images::shape_image(s))
                .filter(|i| i.has_url()).map(|i| format!("{i:?}")).collect();
            let mut image_content = false;
            s.content.for_each_url(&mut |_| image_content = true);
            let content = if fonts || image_content { format!("{:?}", s.content) } else { String::new() };
            let families = if fonts { format!("{:?}", s.font_family_list) } else { String::new() };
            if !images.is_empty() || !content.is_empty() || !families.is_empty() {
                out.push(format!("{kind} {n} {images:?} {content} {families}"));
            }
        }
    }
    out.push(format!("faces {}", styles.font_faces.len()));
    out
}

/// `sheets` reduced to the declarations resource discovery needs (see
/// [`discovery_groups`]); custom properties are kept when a kept
/// declaration or a `style` attribute uses `var()`. Rules left without declarations keep only
/// their place in the cascade layer order. `None`: discovery needs no
/// style at all (no image element, nothing that can reference a resource).
fn discovery_sheets(doc: &Document, sheets: &[Stylesheet], prune: bool) -> Option<Vec<Stylesheet>> {
    let groups = if prune { discovery_groups(doc, sheets) } else { None };
    if groups.is_some_and(|g| !g.iter().any(|&k| k)) {
        return None;
    }
    let keep = |name: &str| match discovery_group(name) {
        Some(g) => groups.is_none_or(|k| k[g as usize]),
        // (It says which image of a `light-dark()` is asked for.)
        None => name == "color-scheme",
    };
    fn uses_custom_properties(rules: &[Rule], keep: &dyn Fn(&str) -> bool) -> bool {
        rules.iter().any(|r| match r {
            Rule::Style(sr) => sr.declarations.iter().any(|d| keep(&d.name) && d.value.iter().any(|t| matches!(t, rabbithole_css::Token::Function(f) if f.eq_ignore_ascii_case("var") || f.starts_with("--")))),
            Rule::Media { rules, .. } | Rule::Supports { rules, .. } => uses_custom_properties(rules, keep),
            _ => false,
        })
    }
    fn filter(rules: &[Rule], vars: bool, keep: &dyn Fn(&str) -> bool) -> Vec<Rule> {
        let mut out = Vec::with_capacity(rules.len());
        for r in rules {
            match r {
                Rule::Style(sr) => {
                    let declarations: Vec<rabbithole_css::Declaration> = sr.declarations.iter().filter(|d| keep(&d.name) || (vars && d.name.starts_with("--"))).cloned().collect();
                    if !declarations.is_empty() {
                        out.push(Rule::Style(rabbithole_css::StyleRule { selectors: sr.selectors.clone(), declarations: declarations.into(), layer: sr.layer.clone(), container: sr.container.clone(), scopes: sr.scopes.clone(), flags: sr.flags }));
                    } else if sr.layer.is_some() {
                        out.push(Rule::Style(rabbithole_css::StyleRule { selectors: Default::default(), declarations: Default::default(), layer: sr.layer.clone(), container: None, scopes: None, flags: 0 }));
                    }
                }
                Rule::Media { query, rules, import_base } => out.push(Rule::Media {
                    query: query.clone(), rules: filter(rules, vars, keep), import_base: import_base.clone(),
                }),
                Rule::Supports { matches, rules } => out.push(Rule::Supports { matches: *matches, rules: filter(rules, vars, keep) }),
                Rule::Keyframes { .. } => {}
                other => out.push(other.clone()),
            }
        }
        out
    }
    let vars = sheets.iter().any(|s| uses_custom_properties(&s.rules, &keep)) || (0..doc.node_count()).any(|n| {
        doc.attr(n, "style").is_some_and(|v| v.contains("var(") || (v.contains("--") && v.contains('(')))
    });
    Some(sheets.iter().map(|s| Stylesheet { rules: Arc::new(filter(&s.rules, vars, &keep)), base_url: s.base_url.clone(), shadow_scopes: s.shadow_scopes.clone(), shadow_places: s.shadow_places.clone(), source_id: s.source_id, implicit_scope: s.implicit_scope }).collect())
}

fn wrap_media(sheet: Stylesheet, media: Option<&str>) -> Stylesheet {
    match media.map(str::trim).filter(|m| !m.is_empty()) {
        None => sheet,
        Some(m) => Stylesheet {
            base_url: sheet.base_url.clone(),
            rules: Arc::new(vec![Rule::Media { import_base: None, query: parse_media_query(m), rules: Arc::unwrap_or_clone(sheet.rules) }]),
            shadow_scopes: sheet.shadow_scopes,
            shadow_places: sheet.shadow_places,
            source_id: sheet.source_id,
            implicit_scope: sheet.implicit_scope,
        },
    }
}


/// Does any element carry an inline event handler (`onclick="..."`)?
/// Such pages need a script host even without `<script>` elements.
fn has_inline_handlers(doc: &Document) -> bool {
    doc.descendants(Document::ROOT).any(|n| {
        doc.element(n)
            .map(|e| e.attrs.iter().any(|(k, _)| k.len() > 2 && k.starts_with("on")))
            .unwrap_or(false)
    })
}

/// Does the document hold an `<audio>` or `<video>` element? Playback and
/// the native controls are driven by the media bindings, so such pages need
/// a script host even without scripts of their own.
fn has_media_elements(doc: &Document) -> bool {
    doc.descendants(Document::ROOT).any(|n| doc.element(n).is_some_and(|e| e.tag == "audio" || e.tag == "video"))
}

/// Is the node inside a `<noscript>` element?
pub(crate) fn in_noscript(doc: &rabbithole_dom::Document, mut n: NodeId) -> bool {
    while let Some(p) = doc.parent(n) {
        if doc.element(p).map(|e| e.tag == "noscript").unwrap_or(false) {
            return true;
        }
        n = p;
    }
    false
}

impl Page {
    /// Record the stylesheet elements refused by the last collection:
    /// `doc.blocked_sheets` follows them, and each CSP violation not
    /// reported before for the same element and content is queued.
    pub(crate) fn apply_style_refusals(&mut self, refused: Vec<StyleRefusal>) {
        if refused.is_empty() && self.doc.blocked_sheets.is_empty() {
            return;
        }
        let blocked: HashSet<NodeId> = refused.iter().filter(|r| r.blocked).map(|r| r.node).collect();
        if blocked != self.doc.blocked_sheets {
            self.doc.blocked_sheets = blocked;
            self.doc.bump_sheet_gen();
        }
        for r in refused {
            if r.csp && self.csp_style_reported.insert((r.node, r.key)) {
                self.csp_style_violations.push(StyleViolation { node: r.node, effective: "style-src-elem", url: r.url, source: r.source, found: r.violations });
            }
        }
    }
}

impl Page {
    /// A blank window's document is under the policies of the one that opened
    /// it or sent it there.
    fn inherit_window_policy(&mut self, policy: rabbithole_script::WindowPolicy) {
        if policy.sandboxed {
            let sandbox = frames::csp_sandbox(&policy.csp, &self.base_url);
            self.frame_sandboxed |= sandbox.sandboxed;
            self.frame_scripts_disabled |= sandbox.scripts_disabled;
            self.frame_forms_disabled |= sandbox.forms_disabled;
            self.frame_sandbox_flags |= sandbox.flags;
            if sandbox.flags & rabbithole_script::SANDBOX_KEEP_IN_POPUPS != 0 {
                self.frame_sandbox_flags |= rabbithole_script::SANDBOX_NO_POPUPS;
            }
        }
        self.csp_headers = policy.csp;
        self.referrer_policy = policy.referrer.unwrap_or(self.referrer_policy);
    }

    fn inherit_about_base(&mut self, inherited: Url) {
        self.doc.fallback_base = Some(inherited.to_string());
        self.base_url = inherited;
    }

    fn declarative_refresh_started(&self) -> bool {
        self.script.declarative_refresh_document.as_ref().is_some_and(|doc| doc.is_for(&self.doc))
    }

    fn note_meta_refresh_mutations(&mut self) {
        use rabbithole_dom::Mutation;

        if self.script.meta_refresh_dirty || self.frame_scripts_disabled || self.declarative_refresh_started() {
            return;
        }
        let doc = &self.doc;
        let log = doc.mutations();
        let head = std::cell::OnceCell::new();
        let in_head = |node| {
            head.get_or_init(|| doc.head()).is_some_and(|head| node == head || doc.is_ancestor(head, node))
        };
        self.script.meta_refresh_dirty = log.overflow || log.entries.iter().any(|mutation| match mutation {
            Mutation::Attr { node, name, .. } => {
                matches!(name.as_str(), "content" | "http-equiv") && is_meta_refresh(doc, *node) && in_head(*node)
            }
            Mutation::Children { parent, child } => {
                if doc.parent(*child) != Some(*parent) {
                    return false;
                }
                if is_meta_refresh(doc, *child) {
                    return in_head(*child);
                }
                if doc.is_element(*child, "head") || doc.is_element(*child, "html") {
                    return head.get_or_init(|| doc.head()).is_some_and(|head| {
                        (*child == head || doc.is_ancestor(*child, head)) && doc.descendants(head).any(|node| is_meta_refresh(doc, node))
                    });
                }
                in_head(*parent) && doc.descendants(*child).any(|node| is_meta_refresh(doc, node))
            }
            Mutation::Node { node } => is_meta_refresh(doc, *node) && in_head(*node),
            Mutation::Text { .. } => false,
        });
    }

    pub(crate) fn take_mutated_meta_refresh(&mut self, scripting: bool, initial_blank: bool) -> Option<PendingNavigation> {
        if !self.script.meta_refresh_dirty || !(self.script.load_complete || initial_blank) {
            return None;
        }
        self.take_meta_refresh(scripting, true)
    }

    fn take_meta_refresh(&mut self, scripting: bool, immediate_only: bool) -> Option<PendingNavigation> {
        self.script.meta_refresh_dirty = false;
        if self.frame_scripts_disabled || self.declarative_refresh_started() || self.script.pending_navigation.is_some() {
            return None;
        }
        let target = meta_refresh_target(self, scripting, immediate_only)?;
        self.script.declarative_refresh_document = Some(self.doc.weak_identity());
        if self.refuses_local(&target) {
            return None;
        }
        Some(PendingNavigation {
            reload_srcdoc: false,
            request: Request::get(target).with_referer(self.navigation_source_url()).from_client(self.client()).with_referrer_policy(self.referrer_policy).with_user_activation(false),
            replace: true,
        })
    }
}

fn is_meta_refresh(doc: &Document, node: NodeId) -> bool {
    doc.element(node).is_some_and(|element| {
        element.ns == rabbithole_dom::Namespace::Html && element.tag == "meta"
            && element.attr("http-equiv").is_some_and(|value| value.eq_ignore_ascii_case("refresh"))
    })
}

fn meta_refresh_target(page: &Page, scripting: bool, immediate_only: bool) -> Option<Url> {
    let doc = &page.doc;
    let head = doc.head()?;
    for n in doc.descendants(head) {
        if !is_meta_refresh(doc, n) {
            continue;
        }
        // With scripting on, `<noscript>` content is inert (the HTML parser
        // would treat it as raw text), so its refreshes must not fire.
        if scripting && in_noscript(doc, n) {
            continue;
        }
        let Some(content) = doc.attr(n, "content").map(str::trim) else { continue };
        let (delay, rest) = match content.find(|c: char| c == ';' || c == ',') {
            Some(i) => (&content[..i], content[i + 1..].trim()),
            None => (content, ""),
        };
        let Ok(delay) = delay.trim().parse::<f32>() else { continue };
        let max_delay = if immediate_only { 0.0 } else { 5.0 };
        if !(0.0..=max_delay).contains(&delay) || rest.is_empty() {
            continue;
        }
        let url = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
        let url = if url.get(..4).is_some_and(|prefix| prefix.eq_ignore_ascii_case("url=")) { &url[4..] } else { url };
        let url = url.trim().trim_matches(|c| c == '\'' || c == '"');
        if url.is_empty() {
            continue;
        }
        let resolved = if immediate_only {
            let base = frames::frame_explicit_base(page).unwrap_or_else(|| {
                if page.url.scheme == "about" { page.base_url.clone() } else { page.location_url() }
            });
            base.join(url)
        } else {
            page.resolve(url)
        };
        let Some(target) = resolved else { continue };
        if target.scheme != "javascript" && target.without_fragment() != page.url.without_fragment() {
            return Some(target);
        }
    }
    None
}

/// Hash of every `<style>` text and stylesheet `<link>` (href + media) in
/// document order.
fn stylesheet_signature(doc: &Document) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    doc.adopted_styles.get(&Document::SCRIPT_FONT_FACES).hash(&mut h);
    doc.adopted_styles.get(&Document::SCRIPT_PROPERTIES).hash(&mut h);
    let mut roots = vec![Document::ROOT];
    roots.extend(doc.connected_shadow_roots());
    for root in roots {
    root.hash(&mut h);
    doc.adopted_styles.get(&root).hash(&mut h);
    for n in doc.descendants(root) {
        let Some(el) = doc.element(n) else { continue };
        if let Some(o) = doc.sheet_overrides.get(&n) {
            o.hash(&mut h);
        }
        match el.tag.as_str() {
            "style" => {
                0u8.hash(&mut h);
                el.attr("media").hash(&mut h);
                el.attr("type").hash(&mut h);
                for c in doc.children(n) {
                    if let Some(t) = doc.text(c) {
                        t.hash(&mut h);
                    }
                }
            }
            "link" if el.attr("rel").map(|r| r.to_ascii_lowercase().split_ascii_whitespace().any(|x| x == "stylesheet")).unwrap_or(false) => {
                1u8.hash(&mut h);
                el.attr("href").hash(&mut h);
                el.attr("media").hash(&mut h);
                el.attr("crossorigin").hash(&mut h);
                el.attr("integrity").hash(&mut h);
                el.attr("disabled").is_some().hash(&mut h);
            }
            _ => {}
        }
    }
    }
    h.finish()
}

/// The id `:target` matches for a URL with this fragment.
pub(crate) fn target_id(fragment: Option<&str>) -> Option<std::sync::Arc<str>> {
    fragment.filter(|f| !f.is_empty()).map(|f| rabbithole_net::percent_decode(f).into())
}

/// Whether an error response is a picture all the same: sites send one that
/// says "not found", and browsers show it.
fn shown_error_image(resp: &Response) -> bool {
    !resp.body.is_empty() && resp.content_type.trim_start().get(..6).is_some_and(|t| t.eq_ignore_ascii_case("image/"))
}

fn sheet_has_dynamic_rules(sheet: &Stylesheet) -> bool {
    use rabbithole_css::selector::{Compound, Pseudo};
    fn compound_dynamic(c: &Compound) -> bool {
        c.pseudos.iter().any(|p| match p {
            Pseudo::Hover | Pseudo::Active | Pseudo::Focus | Pseudo::FocusVisible | Pseudo::FocusWithin | Pseudo::Target | Pseudo::ScrollMarker(_) => true,
            Pseudo::Not(l) | Pseudo::Is(l) | Pseudo::Where(l) | Pseudo::NthChildOf(_, _, l) | Pseudo::NthLastChildOf(_, _, l) => l.iter().any(|s| s.compounds.iter().any(compound_dynamic)),
            Pseudo::Nesting(l) => l.iter().any(|s| s.compounds.iter().any(compound_dynamic)),
            Pseudo::Has(l) => l.iter().any(|(_, s)| s.compounds.iter().any(compound_dynamic)),
            _ => false,
        })
    }
    fn walk(rules: &[Rule]) -> bool {
        rules.iter().any(|r| match r {
            Rule::Style(s) => s.selectors.iter().any(|sel| sel.compounds.iter().any(compound_dynamic)),
            Rule::Media { rules, .. } | Rule::Supports { rules, .. } => walk(rules),
            _ => false,
        })
    }
    walk(&sheet.rules)
}

/// The canvas background comes from `html`, or from `body` when `html`
/// has none (CSS 2.1 §14.2).
fn canvas_background(doc: &Document, styles: &StyledTree) -> Color {
    let root = doc.html_element().and_then(|html| styles.get(html));
    if let Some(s) = root {
        // A root with `display: none` renders nothing.
        if s.display == rabbithole_style::Display::None {
            return Color::TRANSPARENT;
        }
        if !s.background_color.is_transparent() {
            return s.background_color;
        }
        if s.background_image.is_some() || s.background_layers.iter().any(|l| !matches!(l.image, rabbithole_style::BackgroundImage::None)) {
            return Color::TRANSPARENT;
        }
    }
    // The body's background propagates unless the root or the body has
    // containment (CSS Contain 2 §3), or the body generates no box.
    if let Some(body) = doc.body() {
        if let Some(s) = styles.get(body) {
            if !s.background_color.is_transparent() && !s.has_containment() && !root.is_some_and(|r| r.has_containment()) && !matches!(s.display, rabbithole_style::Display::None | rabbithole_style::Display::Contents) {
                return s.background_color;
            }
        }
    }
    Color::TRANSPARENT
}

/// Does this XML source have an XHTML-namespace `html` root element? Such a
/// `text/xml` or `application/xml` response is an XHTML document (HTML
/// "Loading XML documents"), also at top level, where other XML is shown as
/// source text.
pub(crate) fn xml_root_is_xhtml(body: &[u8]) -> bool {
    let head = &body[..body.len().min(4096)];
    let text = String::from_utf8_lossy(head);
    let mut rest = text.as_ref();
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if let Some(r) = rest.strip_prefix("<?") {
            let Some(i) = r.find("?>") else { return false };
            rest = &r[i + 2..];
        } else if let Some(r) = rest.strip_prefix("<!--") {
            let Some(i) = r.find("-->") else { return false };
            rest = &r[i + 3..];
        } else if let Some(r) = rest.strip_prefix("<!") {
            // DOCTYPE, possibly with an internal subset.
            let mut depth = 0usize;
            let mut end = None;
            for (i, c) in r.char_indices() {
                match c {
                    '[' => depth += 1,
                    ']' => depth = depth.saturating_sub(1),
                    '>' if depth == 0 => {
                        end = Some(i);
                        break;
                    }
                    _ => {}
                }
            }
            let Some(i) = end else { return false };
            rest = &r[i + 1..];
        } else {
            break;
        }
    }
    let Some(tag) = rest.strip_prefix('<') else { return false };
    let Some(end) = tag.find('>') else { return false };
    let tag = &tag[..end];
    let name = tag.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
    (name == "html" || name.ends_with(":html")) && tag.contains("http://www.w3.org/1999/xhtml")
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

impl Page {
    /// Forget incremental state: the next restyle recomputes everything.
    pub fn invalidate_all(&mut self) {
        self.incr.invalidate_all();
    }

    /// Forget cached layout: the next relayout lays out everything.
    pub fn invalidate_layout(&mut self) {
        self.incr.invalidate_layout();
    }

    /// Should focus moving to `node` match `:focus-visible`? Like
    /// browsers: always for text-entry controls, otherwise only when the
    /// last user input was not a pointer press (keyboard navigation, or
    /// script focus before any click).
    pub fn focus_should_be_visible(&self, node: NodeId) -> bool {
        !self.pointer.pointer_modality || pointer::is_text_entry(&self.doc, node)
    }

    pub fn content_height(&self) -> f32 {
        self.layout.height
    }
    pub fn content_width(&self) -> f32 {
        self.layout.width
    }

    /// The far end of the viewport's scroll range on each axis; the origin
    /// is 0. Negative on x when the document overflows to the left
    /// (`vertical-rl` roots). Clamp with `clamp_scroll`.
    pub fn viewport_scroll_end(&self) -> (f32, f32) {
        let x = if self.layout.scroll_left > 0.0 { -self.layout.scroll_left } else { (self.content_width() - self.viewport.width).max(0.0) };
        (x, (self.content_height() - self.viewport.height).max(0.0))
    }

    /// Element at document coordinates (with the current page scroll, so
    /// fixed boxes are found where they are painted).
    pub fn node_at(&self, x: f32, y: f32) -> Option<NodeId> {
        self.node_at_viewport(x - self.page_scroll.0, y - self.page_scroll.1)
    }

    /// Topmost element at viewport coordinates. Uses the hit regions
    /// recorded with the display list, so stacking order (z-index,
    /// positioned and fixed boxes), transforms, overflow clips,
    /// `visibility` and `pointer-events` match what is painted.
    pub fn node_at_viewport(&self, vx: f32, vy: f32) -> Option<NodeId> {
        if self.vt_suppressed() {
            return self.doc.html_element();
        }
        let node = self.display_list.hits.hit_test(vx, vy, self.page_scroll)?;
        // (Inside an inline `<svg>`, its graphics elements are hit.)
        if self.doc.is_inert(node) || self.incr.svg_trees.contains_key(&node) {
            return self.nodes_at_viewport(vx, vy).into_iter().next();
        }
        Some(node)
    }

    /// All elements under a viewport point, topmost first.
    pub fn nodes_at_viewport(&self, vx: f32, vy: f32) -> Vec<NodeId> {
        if self.vt_suppressed() {
            return self.doc.html_element().into_iter().collect();
        }
        let trees = &self.incr.svg_trees;
        let fonts = &self.fonts;
        let mut svg = |root: NodeId, content: Rect, x: f32, y: f32| match trees.get(&root) {
            Some(svg) => {
                let zoom = self.styles.get(root).map_or(1.0, |style| style.effective_zoom);
                let resized = svg.kind.resized(content, zoom);
                let kind = resized.unwrap_or(svg.kind);
                let as_image = matches!(kind, present::SvgRaster::Viewport(..));
                let (content, x, y) = present::SvgRaster::hit_space(content, zoom, x, y);
                match &svg.tree {
                    Some(tree) if resized.is_none() => tree.hit_test(fonts, content, as_image, x, y),
                    // A script can hit a changed or resized drawing before
                    // presentation. Use the same viewport as its next paint.
                    _ => {
                        let viewport = kind.viewport();
                        build_inline_svg(&self.doc, &self.styles, root, viewport, None)
                            .map_or_else(Vec::new, |t| t.hit_test(fonts, content, as_image, x, y))
                    }
                }
            }
            None => Vec::new(),
        };
        let mut nodes = self.display_list.hits.hit_test_all_in(vx, vy, self.page_scroll, &mut svg);
        nodes.retain(|&node| !self.doc.is_inert(node));
        nodes
    }

    /// Resolved href of the link under the document point, if any.
    pub fn link_at(&self, x: f32, y: f32) -> Option<Url> {
        let node = self.node_at(x, y)?;
        self.link_of(node)
    }

    /// Resolved href of the link under the viewport point, if any.
    pub fn link_at_viewport(&self, vx: f32, vy: f32) -> Option<Url> {
        let node = self.node_at_viewport(vx, vy)?;
        self.link_of(node)
    }

    /// The link (`a[href]` ancestor) of a node.
    pub fn link_of(&self, node: NodeId) -> Option<Url> {
        let a = self.doc.ancestor_or_self(node, |n| {
            self.doc.element(n).map(|e| matches!(e.tag.as_str(), "a" | "area") && e.attr("href").is_some()).unwrap_or(false)
        })?;
        let href = self.doc.attr(a, "href")?;
        self.resolve(href)
    }

    /// The referrer policy the link of a node asks for itself.
    pub fn link_referrer_policy_of(&self, node: NodeId) -> Option<rabbithole_net::ReferrerPolicy> {
        let a = self.doc.ancestor_or_self(node, |n| self.doc.element(n).is_some_and(|e| matches!(e.tag.as_str(), "a" | "area") && e.attr("href").is_some()))?;
        pointer::link_referrer_policy(&self.doc, a)
    }

    /// Resolve a reference against the page's base URL ("encoding-parse a
    /// URL": the query is encoded with the document's encoding).
    pub fn resolve(&self, href: &str) -> Option<Url> {
        let href = href.trim();
        if href.starts_with("javascript:") {
            return None;
        }
        encoding_join(&self.doc, &self.base_url, href)
    }

    /// Vertical scroll position for navigating to `fragment` (HTML "scroll
    /// to the fragment"): the element with that id (or `<a name>`), else the
    /// top of the document for an empty fragment or `top`. Clamped to the
    /// scrollable range. `None` when the fragment names nothing.
    pub fn fragment_scroll(&self, fragment: &str) -> Option<f32> {
        let fragment = fragment.trim_start_matches('#');
        let id = rabbithole_net::percent_decode(fragment);
        // (The screen can show the end of a zoomed page alone.)
        let max = (self.content_height() - self.viewport.height / self.visual.state().0).max(0.0);
        if let Some(target) = self.indicated_node(fragment) {
            // Contents hidden by `content-visibility: hidden` cannot be
            // scrolled to (CSS Contain 2 §4).
            if self.hidden_contents(target) {
                return None;
            }
            if let Some(r) = self.rect_of(target) {
                // Below what the page keeps free at the top, as for
                // `scrollIntoView` (CSS Scroll Snap 1 §4, §5).
                let edges = |node: NodeId| self.styles.get(node).and_then(|s| s.rare.as_ref()?.scroll());
                let margin = edges(target).map_or(0.0, |e| e.margin[0]);
                let padding = self.doc.html_element().and_then(edges)
                    .and_then(|e| e.padding[0].resolve(self.viewport.height)).unwrap_or(0.0).max(0.0);
                return Some((r.y - margin - padding).clamp(0.0, max));
            }
        }
        (id.is_empty() || id.eq_ignore_ascii_case("top")).then_some(0.0)
    }

    /// Is `node` in the contents of a `content-visibility: hidden` element?
    fn hidden_contents(&self, node: NodeId) -> bool {
        std::iter::successors(self.doc.flat_parent(node), |&a| self.doc.flat_parent(a))
            .any(|a| self.styles.get(a).is_some_and(|s| s.skips_contents() && !s.content_visibility_auto))
    }

    /// Document-space rectangle of the element with `id` (or `<a name>`).
    pub fn anchor_rect(&self, id: &str) -> Option<Rect> {
        let id = id.trim_start_matches('#');
        if id.is_empty() {
            return Some(Rect::new(0.0, 0.0, 0.0, 0.0));
        }
        self.anchor_node(id).and_then(|node| self.rect_of(node))
    }

    /// The element a URL's fragment names: as written, then percent-decoded.
    pub(crate) fn indicated_node(&self, fragment: &str) -> Option<NodeId> {
        self.anchor_node(fragment).or_else(|| self.anchor_node(&rabbithole_net::percent_decode(fragment)))
    }

    /// Make the element `fragment` names the `:target`; true when that changed.
    pub(crate) fn set_target(&mut self, fragment: Option<&str>) -> bool {
        let id = fragment.and_then(|f| self.indicated_node(f)).and_then(|n| self.doc.attr(n, "id")).map(std::sync::Arc::from);
        let changed = self.state.target_id != id;
        self.state.target_id = id;
        changed
    }

    pub(crate) fn anchor_node(&self, id: &str) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        self.doc.element_by_id(id).or_else(|| {
            self.doc.descendants(Document::ROOT)
                .find(|&n| self.doc.is_element(n, "a") && self.doc.attr(n, "name") == Some(id))
        })
    }

    /// The box of the innermost block under a viewport point (document
    /// coordinates): what a double tap zooms to.
    pub fn block_at_viewport(&self, x: f32, y: f32) -> Option<Rect> {
        self.block_node_at_viewport(x, y).map(|(_, rect)| rect)
    }

    pub(crate) fn block_node_at_viewport(&self, x: f32, y: f32) -> Option<(NodeId, Rect)> {
        let mut node = Some(self.node_at_viewport(x, y)?);
        while let Some(n) = node {
            if let Some((_, rect)) = self.layout.box_in_document(&self.doc, n).filter(|(b, _)| !b.is_inline_level()) {
                return Some((n, rect));
            }
            node = self.doc.flat_parent(n);
        }
        None
    }

    /// Border-box rect of an element (document coordinates); climbs to a
    /// boxed ancestor for elements without a box.
    pub fn rect_of(&self, node: NodeId) -> Option<Rect> {
        if node >= self.doc.nodes.len() {
            return None;
        }
        if let Some(rect) = self.layout_rect_of(node) {
            return Some(rect);
        }
        let mut cur = self.doc.flat_parent(node);
        while let Some(n) = cur {
            if let Some(b) = self.layout.box_of(&self.doc, n) {
                return Some(b.rect);
            }
            cur = self.doc.flat_parent(n);
        }
        None
    }

    /// Geometry owned by this node: its box or line fragments, without the
    /// visual ancestor fallback of [`Page::rect_of`]. CSSOM queries must not
    /// give an unrendered element its parent's rectangle.
    pub fn layout_rect_of(&self, node: NodeId) -> Option<Rect> {
        if node >= self.doc.nodes.len() || !self.doc.is_connected(node) {
            return None;
        }
        if self.styles.get(node).is_some_and(|s| matches!(s.display, rabbithole_style::Display::None | rabbithole_style::Display::Contents)) {
            return None;
        }
        self.incr.cached_rect(node, || {
            if let Some((_, rect)) = self.layout.box_in_document(&self.doc, node) {
                return Some(rect);
            }
            {
                // Inline elements: the union of their line fragments.
                let mut rect = self.incr.cached_inline_rect(&self.layout, &self.doc, node);
                // Block-level children split out of an inline element (CSS
                // 2.1 §9.2.1.1) are part of it too; an inline wrapping only
                // a block has no fragments of its own at all.
                if self.styles.get(node).is_some_and(|s| s.display == rabbithole_style::Display::Inline) {
                    for child_rect in self.split_block_rects(node) {
                        rect = Some(match rect {
                            // (An empty part of it adds nothing.)
                            Some(r) if r.w > 0.0 || r.h > 0.0 => r.union(&child_rect),
                            _ => child_rect,
                        });
                    }
                }
                if let Some(r) = rect {
                    return Some(r);
                }
            }
            // Text fragments carry their containing element's ID for hit
            // testing, so the inline index may not contain the Text node.
            // Preserve the existing ancestor-geometry approximation for Range
            // callers, taking the first real fragment/box while checking the
            // full ancestor path for suppressed content. Only Text nodes get
            // this approximation; boxless elements never inherit a rectangle.
            if matches!(&self.doc.node(node).data, rabbithole_dom::NodeData::Text(_)) {
                let mut cur = self.doc.flat_parent(node);
                let mut rect = None;
                while let Some(parent) = cur {
                    if self.styles.get(parent).is_some_and(|s| s.display == rabbithole_style::Display::None || s.content_visibility_hidden && !s.content_visibility_auto) {
                        return None;
                    }
                    if rect.is_none() && self.styles.get(parent).is_some_and(|s| s.display == rabbithole_style::Display::Contents) {
                        // Contents owns no element box, but its visible text
                        // may retain fragments indexed by that ID. Otherwise
                        // continue to the nearest ancestor that owns geometry.
                        rect = self.incr.cached_inline_rect(&self.layout, &self.doc, parent);
                    } else if rect.is_none() {
                        rect = self.layout_rect_of(parent);
                    }
                    cur = self.doc.flat_parent(parent);
                }
                return rect;
            }
            // SVG interiors are painted inside the outer SVG's replaced
            // box. Preserve that existing approximation, but never revive
            // a hidden SVG subtree or fall through to an HTML ancestor.
            if self.doc.element(node).is_some_and(|e| e.ns == rabbithole_dom::Namespace::Svg) {
                let mut cur = Some(node);
                while let Some(n) = cur {
                    if self.styles.get(n).is_some_and(|s| s.display == rabbithole_style::Display::None) {
                        return None;
                    }
                    if !self.doc.element(n).is_some_and(|e| e.ns == rabbithole_dom::Namespace::Svg) {
                        break;
                    }
                    if let Some((_, rect)) = self.layout.box_in_document(&self.doc, n) {
                        return Some(rect);
                    }
                    cur = self.doc.flat_parent(n);
                }
            }
            None
        })
    }

    /// CSSOM View `getClientRects()` of an element (document coordinates):
    /// its border box, or for an inline element one rect per line it is on
    /// plus the boxes of block-level children split out of it (CSS 2.1
    /// §9.2.1.1), in tree order. Empty without layout.
    pub fn client_rects_of(&self, node: NodeId) -> Vec<Rect> {
        let mut rects = self.fragment_boxes(node);
        for r in &mut rects {
            *r = self.client_fragment_rect(node, *r);
        }
        rects
    }

    /// The boxes of the block-level elements that split the inline element
    /// `node` (CSS 2.1 §9.2.1.1), those inside its inline descendants too.
    fn split_block_rects(&self, node: NodeId) -> Vec<Rect> {
        let mut rects = Vec::new();
        let mut inlines = vec![node];
        while let Some(n) = inlines.pop() {
            for c in self.doc.flat_child_elements(n) {
                match self.layout.box_in_document(&self.doc, c) {
                    Some((b, rect)) => {
                        if b.flow.is_in_flow() && !b.is_inline_level() {
                            rects.push(rect);
                        }
                    }
                    None if self.styles.get(c).is_some_and(|s| matches!(s.display, rabbithole_style::Display::Inline | rabbithole_style::Display::Contents)) => inlines.push(c),
                    None => {}
                }
            }
        }
        rects
    }

    /// Physical border boxes in layout coordinates, before transforming
    /// them to client rectangles or projecting the individual corners.
    fn fragment_boxes(&self, node: NodeId) -> Vec<Rect> {
        let Some(outer) = self.layout_rect_of(node) else { return Vec::new() };
        if self.layout.box_of(&self.doc, node).is_none()
            && self.styles.get(node).is_some_and(|s| s.display == rabbithole_style::Display::Inline)
        {
            let mut rects = self.layout.inline_client_rects(&self.doc, node);
            rects.extend(self.split_block_rects(node));
            if !rects.is_empty() {
                // Fragments in line order: lines stack in the block direction.
                use rabbithole_style::WritingMode as Wm;
                match self.styles.get(node).map(|s| s.writing_mode) {
                    Some(Wm::VerticalLr | Wm::SidewaysLr) => rects.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y))),
                    Some(Wm::VerticalRl) => rects.sort_by(|a, b| b.x.total_cmp(&a.x).then(a.y.total_cmp(&b.y))),
                    _ => rects.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x))),
                }
                return rects;
            }
        }
        self.layout.fragment_rects(&self.doc, node).unwrap_or_else(|| vec![outer])
    }

    /// The node's layout rectangle with its own and its ancestors' CSS
    /// transforms and sticky displacements applied, in document coordinates.
    pub fn client_rect_of(&self, node: NodeId) -> Option<Rect> {
        Some(self.client_fragment_rect(node, self.layout_rect_of(node)?))
    }

    fn client_fragment_rect(&self, node: NodeId, r: Rect) -> Rect {
        let (r, fixed) = self.client_fragment_placement(node, r);
        if fixed { r.translate(self.page_scroll.0, self.page_scroll.1) } else { r }
    }

    /// The bounds of `r` through the transforms of its ancestors when a 3D
    /// transform is involved: transforms accumulate in a 3D rendering
    /// context (`preserve-3d`), a parent's `perspective` applies to its
    /// children, and a parent that is not `preserve-3d` flattens them.
    /// `None` when every transform in the chain is 2D (or the chain has
    /// sticky or viewport-fixed boxes, which the 2D path handles).
    fn client_rect_3d(&self, node: NodeId, r: Rect) -> Option<Rect> {
        use rabbithole_gfx::mat4;
        let mut maybe_3d = false;
        let mut cur = Some(node);
        while let Some(n) = cur {
            let s = self.styles.get(n);
            if let Some(s) = s {
                if s.position == rabbithole_style::Position::Sticky || s.has_motion_path() {
                    return None;
                }
                maybe_3d |= s.has_transform() && (s.transform3d.is_some() || !s.transform.iter().all(rabbithole_style::TransformOp::is_2d));
            }
            if self.doc.top_layer.contains(&n) {
                return None;
            }
            cur = self.doc.flat_parent(n);
        }
        if !maybe_3d {
            return None;
        }
        let apply = |m: &mat4::Mat4, p: [f64; 4]| -> [f64; 4] {
            let row = |i: usize| m[i * 4] * p[0] + m[i * 4 + 1] * p[1] + m[i * 4 + 2] * p[2] + m[i * 4 + 3] * p[3];
            [row(0), row(1), row(2), row(3)]
        };
        let divide = |p: [f64; 4]| -> [f64; 4] {
            if p[3] != 0.0 && p[3] != 1.0 { [p[0] / p[3], p[1] / p[3], p[2] / p[3], 1.0] } else { p }
        };
        let (x0, y0, x1, y1) = (f64::from(r.x), f64::from(r.y), f64::from(r.x + r.w), f64::from(r.y + r.h));
        let mut pts = [[x0, y0, 0.0, 1.0], [x1, y0, 0.0, 1.0], [x1, y1, 0.0, 1.0], [x0, y1, 0.0, 1.0]];
        let mut any_3d = false;
        let mut cur = Some(node);
        while let Some(n) = cur {
            let layout_box = self.layout.box_of(&self.doc, n);
            if layout_box.is_some_and(|b| b.fixed) {
                return None;
            }
            if let Some(m) = layout_box.and_then(|b| b.transform_matrix_3d()) {
                any_3d |= !mat4::is_2d(&m);
                for p in pts.iter_mut() {
                    *p = apply(&m, *p);
                }
            }
            if let Some(parent) = self.doc.flat_parent(n) {
                if let Some(pb) = self.layout.box_of(&self.doc, parent) {
                    if let Some(persp) = pb.child_perspective() {
                        any_3d |= pts.iter().any(|p| p[2] != 0.0);
                        for p in pts.iter_mut() {
                            *p = divide(apply(&persp, *p));
                        }
                    }
                    if !pb.style.preserves_3d() {
                        for p in pts.iter_mut() {
                            *p = divide(*p);
                            p[2] = 0.0;
                        }
                    }
                }
            }
            cur = self.doc.flat_parent(n);
        }
        if !any_3d {
            return None;
        }
        let xy: Vec<(f64, f64)> = pts.iter().map(|p| { let p = divide(*p); (p[0], p[1]) }).collect();
        if xy.iter().any(|(x, y)| !x.is_finite() || !y.is_finite()) {
            return None;
        }
        let min_x = xy.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let max_x = xy.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        let min_y = xy.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max_y = xy.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        // The f32 matrices leave trigonometric noise (99.9999924 for 100); snap to 1e-4.
        let snap = |v: f64| (v * 1e4).round() / 1e4;
        let (min_x, max_x, min_y, max_y) = (snap(min_x), snap(max_x), snap(min_y), snap(max_y));
        Some(Rect::new(min_x as f32, min_y as f32, (max_x - min_x) as f32, (max_y - min_y) as f32))
    }

    /// Keep viewport coordinates intact for fixed subframes, including
    /// non-interactive ones that have no entry in the hit-test list.
    fn client_fragment_placement(&self, node: NodeId, mut r: Rect) -> (Rect, bool) {
        if let Some(rect) = self.client_rect_3d(node, r) {
            return (rect, false);
        }
        // Accumulate transforms before taking bounds. Applying a second
        // rotation to the first bounding rectangle would retain corners
        // that are not on the original shape.
        let mut matrix = None;
        let mut fixed = false;
        // Only nested sticky boxes allocate this list. Keep translations
        // separate so each CSS transform still acts at the right level.
        let mut sticky = Vec::new();
        let mut cur = Some(node);
        while let Some(n) = cur {
            let style = self.styles.get(n);
            if let Some(s) = style.as_ref().filter(|s| s.has_transform()) {
                let motion = if s.has_motion_path() {
                    self.layout.motion_matrix_in_document(&self.doc, n)
                } else { None };
                let next = motion.or_else(|| {
                    let b = self.layout_rect_of(n)?;
                    let m = rabbithole_style::transform_matrix(&s.transform_ops(), b.w, b.h, s.font_size);
                    let ox = b.x + s.transform_origin.0.resolve_or_zero(b.w);
                    let oy = b.y + s.transform_origin.1.resolve_or_zero(b.h);
                    let full = rabbithole_style::multiply_matrix(rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, ox, oy], m), [1.0, 0.0, 0.0, 1.0, -ox, -oy]);
                    Some(full)
                });
                if let Some(next) = next {
                    matrix = Some(matrix.map_or(next, |m| rabbithole_style::multiply_matrix(next, m)));
                }
            }
            // The painter wraps each sticky subtree outside its own CSS
            // transform. Keep the cached layout rectangles in normal flow.
            if style.is_some_and(|s| s.position == rabbithole_style::Position::Sticky) {
                let (dx, dy) = match sticky.pop() {
                    Some((id, delta)) if id == n => delta,
                    _ => {
                        // The layout and flat trees can differ. Only reuse
                        // an ancestor's translation if its node matches.
                        sticky.clear();
                        self.layout.sticky_offset_with_ancestors(&self.doc, n, self.page_scroll, |id, delta| sticky.push((id, delta)))
                    }
                };
                if let Some(m) = &mut matrix {
                    m[4] += dx;
                    m[5] += dy;
                } else {
                    r = r.translate(dx, dy);
                }
            }
            // Layout stores viewport-fixed boxes in viewport coordinates.
            let top_layer = self.doc.top_layer.contains(&n);
            if style.is_some_and(|s| s.position == rabbithole_style::Position::Fixed)
                && (if top_layer { self.layout.top_layer_box(&self.doc, n) } else { self.layout.box_of(&self.doc, n) }).is_some_and(|b| b.fixed)
            {
                fixed = true;
                break;
            }
            // The top layer is painted outside the DOM ancestors' transforms.
            if top_layer {
                break;
            }
            cur = self.doc.flat_parent(n);
        }
        if let Some(m) = matrix {
            r = rabbithole_gfx::path::transform_rect_bounds(&m, r);
        }
        (r, fixed)
    }

    /// Scroll container under a document point.
    pub fn scroll_container_at(&self, x: f32, y: f32) -> Option<ScrollInfo> {
        self.layout.scroll_container_at(x, y)
    }

    /// All links in document order (hidden ones excluded).
    pub fn links(&self) -> Vec<Link> {
        let mut out = Vec::new();
        for n in self.doc.shadow_including_descendants(Document::ROOT) {
            let Some(el) = self.doc.element(n) else { continue };
            if el.tag != "a" {
                continue;
            }
            if self.styles.get(n).is_none() {
                continue;
            }
            let Some(href) = el.attr("href") else { continue };
            let Some(url) = self.resolve(href) else { continue };
            let mut text: String = self.doc.text_content(n).split_whitespace().collect::<Vec<_>>().join(" ");
            if text.is_empty() {
                text = self
                    .doc
                    .descendants(n)
                    .filter_map(|c| self.doc.attr(c, "alt").or_else(|| self.doc.attr(c, "title")).or_else(|| self.doc.attr(c, "aria-label")))
                    .next()
                    .unwrap_or("")
                    .to_string();
            }
            out.push(Link { text, href: url });
        }
        out
    }

    /// Readable text of the page as Markdown-ish plain text.
    pub fn text(&self) -> String {
        text::extract(&self.doc, &self.styles, &self.base_url)
    }

    pub fn dom_dump(&self) -> String {
        self.doc.dump()
    }

    pub fn layout_dump(&self) -> String {
        self.layout.dump()
    }

    /// Style of a pseudo-element (helper for tooling).
    pub fn pseudo_style(&self, node: NodeId, which: PseudoElement) -> Option<&Rc<rabbithole_style::ComputedStyle>> {
        self.styles.pseudo(node, which)
    }

    /// `<img>` elements that failed to load (diagnostics).
    pub fn missing_images(&self) -> Vec<NodeId> {
        self.doc
            .shadow_including_descendants(Document::ROOT)
            .into_iter()
            .filter(|&n| self.doc.is_element(n, "img") && !self.images.contains_key(&n) && self.styles.get(n).is_some())
            .collect()
    }

    /// Cursor hint for a document point: "pointer" over links/buttons,
    /// "text" over selectable text, else "default".
    pub fn cursor_at(&self, x: f32, y: f32) -> &'static str {
        let Some(node) = self.node_at(x, y) else { return "default" };
        if self.link_of(node).is_some() {
            return "pointer";
        }
        let mut cur = Some(node);
        while let Some(n) = cur {
            if let Some(s) = self.styles.get(n) {
                if s.cursor_pointer() {
                    return "pointer";
                }
                break;
            }
            cur = self.doc.parent(n);
        }
        if self.doc.is_text(node) {
            return "text";
        }
        "default"
    }
}

/// Cache the parse for this text, media and base across sheet changes.
/// Resolve imports separately, with the current document's request options.
fn parsed_sheet_cached(text: &str, media: Option<&str>, base: &str, parse: impl FnOnce() -> Stylesheet) -> Stylesheet {
    type Key = (Box<str>, Option<Box<str>>, Box<str>);
    rabbithole_tls::thread_local! {
        static CACHE: std::cell::RefCell<(usize, HashMap<Key, Stylesheet>)> = std::cell::RefCell::new((0, HashMap::new()));
    }
    let key: Key = (text.into(), media.map(Into::into), base.into());
    if let Some(s) = CACHE.with(|c| c.borrow().1.get(&key).cloned()) {
        return s;
    }
    let sheet = parse();
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        // Bounded by source size; dropped wholesale when full.
        if c.0 + text.len() > 32 << 20 {
            c.0 = 0;
            c.1.clear();
        }
        c.0 += text.len();
        c.1.insert(key, sheet.clone());
    });
    sheet
}

/// The scrolling area of box `b` (`scrollWidth` / `scrollHeight`); see
/// [`rabbithole_layout::scrolling_area`].
pub(crate) fn scrolling_area(b: &rabbithole_layout::LayoutBox) -> (f32, f32) {
    rabbithole_layout::scrolling_area(b)
}

/// Could these mutations add, remove or retarget an `<a>` / `<area>` link?
fn touches_links(doc: &Document, log: &rabbithole_dom::MutationLog, visited: &HashSet<NodeId>) -> bool {
    use rabbithole_dom::Mutation;
    let is_link = |n: NodeId| doc.element(n).is_some_and(|e| matches!(e.tag.as_str(), "a" | "area"));
    let mut checked_removed = false;
    log.overflow
        || log.entries.iter().any(|m| match m {
            Mutation::Attr { node, name, .. } => name == "href" && is_link(*node),
            Mutation::Children { parent, child } => {
                if doc.nodes.get(*child).and_then(|node| node.parent) == Some(*parent) {
                    return doc.element(*child).is_some() && doc.descendants(*child).any(is_link);
                }
                if checked_removed {
                    return false;
                }
                checked_removed = true;
                // Removed subtrees can only invalidate links already in the
                // set. Check those once against the final document tree.
                visited.iter().any(|&link| doc.nodes.get(link).is_none() || doc.tree_root(link) != Document::ROOT)
            }
            Mutation::Text { .. } => false,
            Mutation::Node { .. } => true,
        })
}

#[cfg(test)]
mod sheet_request_tests {
    use super::{may_import, sheet_requests};

    #[test]
    fn a_text_with_an_import_is_never_passed_over() {
        let base = crate::net::Url::parse_absolute("http://a.test/x.css").unwrap();
        for text in [
            "@import 'a.css';", "@IMPORT url(a.css);", "@Import \"a.css\";", "p{}@import url('a.css') print;", "@\\69mport 'a.css';", "@\\000049 mport 'a.css';",
            "@i\\6dport 'a.css';", "@charset 'x';\n@import/**/'a.css';", "@layer a, b;@import 'a.css' layer(b);",
            "@import url('a.css' cross-origin(anonymous) integrity('x')) layer(a) screen;",
        ] {
            assert_eq!(sheet_requests(text, &base, &base).imports.len(), 1, "{text}");
            assert!(may_import(text), "{text}");
        }
        for text in ["", "@", "p { color: red }", "@media print { p { background: url(a.png) } }", "@font-face { src: url(a.woff) }", "a::after { content: 'x@' }"] {
            assert!(sheet_requests(text, &base, &base).imports.is_empty(), "{text}");
            assert!(!may_import(text), "{text}");
        }
    }
}

#[cfg(test)]
mod unbound_cors_tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn a_cors_image_without_a_known_origin_is_asked_for_as_an_opaque_one() {
        const PNG: &[u8] = include_bytes!("../tests/fixtures/images/red_20x10.png");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (seen, requests) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let (mut head, mut buf) = (Vec::new(), [0u8; 1024]);
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    let Ok(n @ 1..) = stream.read(&mut buf) else { break };
                    head.extend_from_slice(&buf[..n]);
                }
                let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
                let allow = if head.starts_with("get /any") { "Access-Control-Allow-Origin: *\r\n" } else { "" };
                let _ = seen.send(head);
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\n{allow}Connection: close\r\n\r\n", PNG.len());
                let _ = stream.write_all(PNG);
            }
        });
        let loader = Loader::new();
        assert!(loader.client_origin().is_none());
        let fetch = |path: &str, cors: Option<bool>| {
            let url = Url::parse_absolute(&format!("{base}{path}")).unwrap();
            let key = loader.image_key(&url.to_string(), cors);
            let caches = loader.fetch_images_with_hints(&[ImageRequest::new(url, cors)], None);
            let loaded = caches.images.get(&key).cloned().flatten().is_some();
            (key.clone(), loaded)
        };
        let (key, loaded) = fetch("/none.png", Some(false));
        assert_eq!(key, format!("{base}/none.png null false"));
        assert!(!loaded, "a response that allows nobody must be refused");
        assert!(requests.recv().unwrap().contains("\r\norigin: null\r\n"));
        assert!(fetch("/any.png", Some(false)).1);
        // An ordinary request has its own entry and sends no `Origin`.
        let _ = requests.recv().unwrap();
        let (key, loaded) = fetch("/none.png", None);
        assert_eq!(key, format!("{base}/none.png"));
        assert!(loaded);
    }
}
