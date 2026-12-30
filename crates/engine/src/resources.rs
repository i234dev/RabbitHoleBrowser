//! Stylesheets and web fonts added after the page was first rendered
//! (scripts inserting `<link rel=stylesheet>`, `@font-face` rules or text
//! needing a font not loaded yet) load in the background instead of
//! blocking the restyle that found them on the network.
//!
//! * A stylesheet applies when it arrives (script-inserted sheets are not
//!   render-blocking); its `<link>` gets its `load` / `error` event then.
//! * A web font follows its `font-display` (CSS Fonts 4 §4.9): during the
//!   block period the text this very face is to draw is laid out with the
//!   fallback font but painted invisible (not that of the other weights,
//!   styles and `unicode-range` subsets of the family); when the font arrives within the
//!   swap period it replaces the fallback, after it (`fallback`,
//!   `optional`) the page keeps the fallback.
//!
//! A progressive loader (`Loader::defer_scripts`) does not hold the first
//! paint for web fonts either: what is still on its way then is handed to
//! the page (`PendingFonts`), and those fonts delay its `load` event.

use crate::{face_key, sources::Sources, CssRequest, Engine, FontFetch, LoadedFont, Loader, Page};
use rabbithole_dom::Document;
use rabbithole_gfx::AwaitedFace;
use rabbithole_style::{FontFace, StyledTree};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the first paint of a progressive loader waits for web fonts:
/// enough for those in the HTTP cache, so a repeated visit does not flash.
const FONT_FIRST_PAINT_WAIT: Duration = Duration::from_millis(100);

/// Background fetches finished: stylesheet or font keys now in the cache.
enum Done {
    Css(Vec<String>),
    Fonts(Vec<String>),
    /// One font the first paint did not wait for (`None`: it failed).
    FirstPaint(String, Option<Arc<Vec<u8>>>),
    /// A document that `<use>` elements take content from.
    Used(crate::svg_filters::UsedArrival),
}

/// Web fonts still on their way when the first paint stopped waiting. The
/// threads fetching them report to the page that takes this.
pub(crate) struct PendingFonts {
    tx: Sender<Done>,
    rx: Receiver<Done>,
    faces: Vec<(FontFace, String)>,
}

impl PendingFonts {
    pub(crate) fn faces(&self) -> &[(FontFace, String)] {
        &self.faces
    }
}

impl Loader {
    /// The fonts of a document about to be painted, waiting at most
    /// [`FONT_FIRST_PAINT_WAIT`] for the network: those here by then, and
    /// the fetches of the others, which go on.
    pub(crate) fn fonts_for_first_paint(&self, doc: &Document, styles: &StyledTree, sources: &Sources) -> (Vec<LoadedFont>, Option<PendingFonts>) {
        if styles.font_faces.is_empty() {
            return (Vec::new(), None);
        }
        let picked = self.pick_fonts(doc, styles, None, &|_| false, sources);
        let (_, fetch) = self.cached_fonts(&picked, sources);
        let csp = Arc::new(sources.csp.to_vec());
        let (tx, rx) = channel();
        let mut pending: HashSet<String> = HashSet::new();
        // A thread each: a slow font must not hold back the others.
        for request in fetch.requests {
            let key = request.key.clone();
            pending.insert(key.clone());
            let loader = self.clone();
            let one = FontFetch { requests: vec![request], ..FontFetch::default() };
            let csp = csp.clone();
            let tx = tx.clone();
            std::thread::spawn(move || {
                loader.fetch_fonts_into_cache(&one);
                let data = loader.caches.lock().unwrap().font(&one.requests[0], &Sources::new(&csp)).flatten();
                let _ = tx.send(Done::FirstPaint(key, data));
                loader.notify_arrival();
            });
        }
        let deadline = Instant::now() + FONT_FIRST_PAINT_WAIT;
        while !pending.is_empty() {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Done::FirstPaint(key, _)) => {
                    pending.remove(&key);
                }
                _ => break,
            }
        }
        let loaded = {
            let caches = self.caches.lock().unwrap();
            picked
                .iter()
                .filter(|(_, request)| !pending.contains(&request.key))
                .filter_map(|(face, request)| caches.font(request, sources).flatten().map(|data| LoadedFont { face: face.clone(), data }))
                .collect()
        };
        let faces: Vec<_> = fetch.faces.into_iter().filter(|(_, key)| pending.contains(key)).collect();
        (loaded, (!faces.is_empty()).then(|| PendingFonts { tx, rx, faces }))
    }
}

/// Block and swap periods (ms) of a `font-display` value; `None`: the
/// swap period never ends.
fn display_periods(display: &str) -> (f64, Option<f64>) {
    match display.trim().to_ascii_lowercase().as_str() {
        "swap" => (0.0, None),
        "fallback" => (100.0, Some(3000.0)),
        "optional" => (100.0, Some(100.0)),
        // `auto` and `block`.
        _ => (3000.0, None),
    }
}

/// A face whose font is loading.
struct Waiting {
    face: AwaitedFace,
    started: f64,
    block: f64,
    swap: Option<f64>,
}

/// Background stylesheet / font loads of one page.
pub struct ResourceLoads {
    tx: Sender<Done>,
    rx: Receiver<Done>,
    css_in_flight: HashSet<String>,
    /// Font request key → faces ([`face_key`]) waiting for it.
    fonts_in_flight: HashMap<String, Vec<String>>,
    /// Font request keys a background fetch is loading.
    fonts_fetching: HashSet<String>,
    /// Faces the first paint did not wait for, still loading: they delay
    /// `load`.
    pub(crate) first_paint: Vec<(FontFace, String)>,
    /// `load` may be waiting for `first_paint`: it needs a tick once they
    /// are all here, however they were noticed.
    pub(crate) holds_load: bool,
    /// Documents of `<use>` elements being fetched.
    used_in_flight: usize,
    /// By [`face_key`].
    waiting: HashMap<String, Waiting>,
    /// Faces ([`face_key`]) whose swap period ended before their font arrived: the
    /// page keeps their fallback.
    pub(crate) given_up: HashSet<String>,
    /// Faces currently in their block period (as given to the fonts).
    blocked: Vec<AwaitedFace>,
    /// Stylesheets arrived: collect the sheets again on the next flush.
    pub(crate) sheets_arrived: bool,
    /// Engine clock origin (for due times).
    clock: Option<Instant>,
    /// When the finished loads were last looked for (engine clock, ms).
    polled: f64,
    look: rabbithole_net::wake::Look,
    /// The window `load` event was dispatched: stylesheets and fonts the
    /// page needs from now on load in the background. (Before, they load
    /// at once: resources requested during loading delay `load`, which
    /// scripts and tests wait for to measure.)
    pub(crate) background: bool,
    /// The page of a progressive loader: they do before that too, and delay
    /// `load`. (Its thread answers the user meanwhile.)
    pub(crate) progressive: bool,
    /// Families `document.fonts.load()` asked for: their faces load even
    /// when no text uses them.
    pub(crate) requested: HashSet<String>,
}

impl Default for ResourceLoads {
    fn default() -> Self {
        let (tx, rx) = channel();
        ResourceLoads {
            tx,
            rx,
            css_in_flight: HashSet::new(),
            fonts_in_flight: HashMap::new(),
            fonts_fetching: HashSet::new(),
            first_paint: Vec::new(),
            holds_load: false,
            used_in_flight: 0,
            waiting: HashMap::new(),
            given_up: HashSet::new(),
            blocked: Vec::new(),
            sheets_arrived: false,
            clock: None,
            polled: 0.0,
            look: Default::default(),
            background: false,
            progressive: false,
            requested: HashSet::new(),
        }
    }
}

impl ResourceLoads {
    /// Stylesheets, fonts or documents of `<use>` elements are being fetched.
    pub fn in_flight(&self) -> bool {
        !self.css_in_flight.is_empty() || !self.fonts_fetching.is_empty() || self.used_in_flight != 0
    }

    /// A fetch of a document for `<use>` elements starts; what to call with
    /// its result, from any thread.
    pub(crate) fn used_document_started(&mut self, clock: Instant) -> impl FnOnce(crate::svg_filters::UsedArrival) + Send + 'static {
        self.clock.get_or_insert(clock);
        self.used_in_flight += 1;
        let tx = self.tx.clone();
        move |arrival| drop(tx.send(Done::Used(arrival)))
    }

    pub(crate) fn in_background(&self) -> bool {
        self.background || self.progressive
    }

    /// Whether this face's selected request is already in flight.
    pub(crate) fn is_fetching(&self, face: &FontFace, loader: &Loader, sources: &Sources) -> bool {
        !self.fonts_fetching.is_empty() && loader.font_source(face, sources).is_some_and(|r| self.fonts_fetching.contains(&r.key))
    }

    fn font_done(&mut self, key: &str) {
        self.fonts_fetching.remove(key);
        if let Some(faces) = self.fonts_in_flight.remove(key) {
            for f in faces {
                if !self.fonts_in_flight.values().any(|v| v.contains(&f)) {
                    self.waiting.remove(&f);
                }
            }
        }
    }

    /// Families waiting for their fonts (to keep picking their faces).
    pub(crate) fn waiting_families(&self) -> impl Iterator<Item = &String> {
        self.waiting.values().map(|w| &w.face.family)
    }

    /// When the page must be polled next (engine clock, ms).
    pub(crate) fn due(&self) -> Option<f64> {
        let origin = self.clock?;
        // (Asked at every step of the page: the clock is read only for a font that waits.)
        let now = if self.waiting.is_empty() { 0.0 } else { Instant::now().saturating_duration_since(origin).as_secs_f64() * 1000.0 };
        let mut due: Option<f64> = None;
        let mut at = |t: f64| due = Some(due.map_or(t, |d: f64| d.min(t)));
        if self.in_flight() && self.look.stale() {
            // (Counted from the last look: a time that moves with the clock
            // never comes, and a frame is only run once its time has come.)
            at(self.polled + 10.0);
        }
        for w in self.waiting.values() {
            if now < w.started + w.block {
                at(w.started + w.block);
            }
            if let Some(s) = w.swap {
                at(w.started + s);
            }
        }
        due
    }
}

impl Engine {
    fn resource_loader(&self, page: &Page) -> Loader {
        self.loader.bound_to(page)
    }

    fn now_ms(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }

    /// Fetch stylesheets (and their imports) in the background.
    pub(crate) fn start_css_loads(&self, page: &mut Page, urls: Vec<CssRequest>) {
        let loader = self.resource_loader(page);
        let res = &mut page.resources;
        let mut fresh = Vec::new();
        for u in urls {
            if res.css_in_flight.insert(loader.css_request_key(&u)) {
                fresh.push(u);
            }
        }
        if fresh.is_empty() {
            return;
        }
        res.clock.get_or_insert(self.start);
        let tx = page.resources.tx.clone();
        let env = crate::page_media_env(page, self.scripting, self.device_pixel_ratio);
        let csp = crate::page_csp(page);
        std::thread::spawn(move || {
            loader.fetch_css_with_imports(&fresh, env, &csp);
            let _ = tx.send(Done::Css(fresh.iter().map(|r| loader.css_request_key(r)).collect()));
            loader.notify_arrival();
        });
    }

    /// Fetch fonts in the background; their faces enter their
    /// `font-display` block period.
    pub(crate) fn start_font_loads(&self, page: &mut Page, mut fetch: FontFetch) {
        let now = self.now_ms();
        let res = &mut page.resources;
        res.clock.get_or_insert(self.start);
        for (face, key) in &fetch.faces {
            let id = face_key(face);
            if res.given_up.contains(&id) {
                continue;
            }
            let faces = res.fonts_in_flight.entry(key.clone()).or_default();
            if !faces.contains(&id) {
                faces.push(id.clone());
            }
            res.waiting.entry(id).or_insert_with(|| {
                let (block, swap) = display_periods(&face.display);
                let face = AwaitedFace {
                    family: face.family.to_ascii_lowercase(),
                    weight: face.weight,
                    italic: face.italic,
                    stretch: face.stretch,
                    unicode_range: face.unicode_range.clone(),
                };
                Waiting { face, started: now, block, swap }
            });
        }
        // Only variants no earlier fetch is loading.
        fetch.requests.retain(|r| res.fonts_fetching.insert(r.key.clone()));
        self.update_font_blocks(page);
        if fetch.requests.is_empty() {
            return;
        }
        let loader = self.resource_loader(page);
        let tx = page.resources.tx.clone();
        std::thread::spawn(move || {
            loader.fetch_fonts_into_cache(&fetch);
            let _ = tx.send(Done::Fonts(fetch.requests.into_iter().map(|r| r.key).collect()));
            loader.notify_arrival();
        });
    }

    /// Take over the fetches the first paint did not wait for. Called
    /// before the first layout, where the block periods start.
    pub(crate) fn adopt_pending_fonts(&self, page: &mut Page, pending: PendingFonts) {
        let PendingFonts { tx, rx, faces } = pending;
        let res = &mut page.resources;
        res.tx = tx;
        res.rx = rx;
        res.holds_load = true;
        res.first_paint = faces.clone();
        // Marked as fetching: nothing below asks for them again.
        res.fonts_fetching.extend(faces.iter().map(|(_, key)| key.clone()));
        self.start_font_loads(page, FontFetch { faces, ..FontFetch::default() });
    }

    /// Recompute which faces are in their block period and which gave
    /// up; repaint when the invisible text changed.
    fn update_font_blocks(&self, page: &mut Page) {
        let now = self.now_ms();
        let res = &mut page.resources;
        let mut given_up = Vec::new();
        for (f, w) in &res.waiting {
            if w.swap.is_some_and(|s| now - w.started >= s) {
                given_up.push(f.clone());
            }
        }
        for f in given_up {
            res.waiting.remove(&f);
            res.given_up.insert(f);
        }
        // (Asked at every poll: the faces are only copied for a change.)
        let mut blocked: Vec<&AwaitedFace> = res.waiting.values().filter(|w| now - w.started < w.block).map(|w| &w.face).collect();
        blocked.sort_unstable();
        if !blocked.iter().copied().eq(&res.blocked) {
            res.blocked = blocked.into_iter().cloned().collect();
            page.fonts.set_awaited_faces(res.blocked.clone());
            page.incr.invalidate_display_list();
        }
    }

    /// Install finished background loads (restyling the page) and advance
    /// the font block periods. Returns whether the page changed.
    pub(crate) fn poll_resources(&self, page: &mut Page) -> bool {
        if !page.resources.in_flight() && page.resources.waiting.is_empty() && page.resources.blocked.is_empty() {
            return false;
        }
        page.resources.polled = self.now_ms();
        page.resources.look.take(self.loader.fetcher.signal.as_ref());
        let mut css = false;
        let mut fonts = false;
        let mut arrived: Vec<LoadedFont> = Vec::new();
        let mut used = false;
        while let Ok(done) = page.resources.rx.try_recv() {
            match done {
                Done::Css(keys) => {
                    for k in keys {
                        page.resources.css_in_flight.remove(&k);
                    }
                    css = true;
                }
                Done::Fonts(keys) => {
                    for key in keys {
                        page.resources.font_done(&key);
                    }
                    fonts = true;
                }
                Done::FirstPaint(key, data) => {
                    page.resources.font_done(&key);
                    page.resources.first_paint.retain(|(face, pending)| {
                        let here = pending == &key;
                        if let Some(data) = data.as_ref().filter(|_| here) {
                            arrived.push(LoadedFont { face: face.clone(), data: data.clone() });
                        }
                        !here
                    });
                    fonts = true;
                }
                Done::Used(arrival) => {
                    page.resources.used_in_flight -= 1;
                    self.used_document_arrived(page, arrival);
                    used = true;
                }
            }
        }
        let gen = page.incr.generation();
        self.update_font_blocks(page);
        let mut changed = used || page.incr.generation() != gen || page.incr.dirty();
        if css || fonts {
            page.resources.sheets_arrived |= css;
            // `font-display: fallback` / `optional` past their swap period:
            // loaded, but the page keeps the fallback.
            let (late, usable): (Vec<_>, Vec<_>) = arrived.into_iter().partition(|f| page.resources.given_up.contains(&face_key(&f.face)));
            for f in late {
                page.incr.note_registered_face(face_key(&f.face));
            }
            self.register_web_fonts(page, &usable);
            if fonts {
                // Register the faces whose fonts arrived (the restyle below
                // need not reach the font step: nothing else may have
                // changed).
                self.load_added_fonts(page, true);
            }
            self.restyle(page);
            changed = true;
        } else if page.incr.dirty() {
            self.relayout_only(page);
        }
        changed
    }
}

impl Page {
    /// Stylesheets or web fonts still loading in the background.
    pub fn resources_in_flight(&self) -> bool {
        self.resources.in_flight()
    }
}
