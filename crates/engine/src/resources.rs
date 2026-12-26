//! Stylesheets and web fonts added after the page was first rendered
//! (scripts inserting `<link rel=stylesheet>`, `@font-face` rules or text
//! needing a font not loaded yet) load in the background instead of
//! blocking the restyle that found them on the network.
//!
//! * A stylesheet applies when it arrives (script-inserted sheets are not
//!   render-blocking); its `<link>` gets its `load` / `error` event then.
//! * A web font follows its `font-display` (CSS Fonts 4 §4.9): during the
//!   block period text asking for the family first is laid out with the
//!   fallback font but painted invisible; when the font arrives within the
//!   swap period it replaces the fallback, after it (`fallback`,
//!   `optional`) the page keeps the fallback.

use crate::{CssRequest, Engine, FontFetch, Loader, Page};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Instant;

/// Background fetches finished: stylesheet or font URLs now in the cache.
enum Done {
    Css(Vec<String>),
    Fonts(Vec<String>),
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

/// A family whose font is loading.
struct Waiting {
    started: f64,
    block: f64,
    swap: Option<f64>,
}

/// Background stylesheet / font loads of one page.
pub struct ResourceLoads {
    tx: Sender<Done>,
    rx: Receiver<Done>,
    css_in_flight: HashSet<String>,
    /// Font URL → lower-cased families waiting for it.
    fonts_in_flight: HashMap<String, Vec<String>>,
    /// Font URLs a background fetch is loading.
    fonts_fetching: HashSet<String>,
    waiting: HashMap<String, Waiting>,
    /// Families whose swap period ended before their font arrived: the
    /// page keeps their fallback.
    pub(crate) given_up: HashSet<String>,
    /// Families currently in their block period (as given to the fonts).
    blocked: Vec<String>,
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
    /// Stylesheets or fonts are being fetched.
    pub fn in_flight(&self) -> bool {
        !self.css_in_flight.is_empty() || !self.fonts_fetching.is_empty()
    }

    pub(crate) fn in_background(&self) -> bool {
        self.background || self.progressive
    }

    /// Families waiting for their fonts (to keep picking their faces).
    pub(crate) fn waiting_families(&self) -> impl Iterator<Item = &String> {
        self.waiting.keys()
    }

    /// When the page must be polled next (engine clock, ms).
    pub(crate) fn due(&self) -> Option<f64> {
        let origin = self.clock?;
        let now = Instant::now().saturating_duration_since(origin).as_secs_f64() * 1000.0;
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
        std::thread::spawn(move || {
            loader.fetch_css_with_imports(&fresh, env);
            let _ = tx.send(Done::Css(fresh.iter().map(|r| loader.css_request_key(r)).collect()));
            loader.notify_arrival();
        });
    }

    /// Fetch fonts in the background; their families enter their
    /// `font-display` block period.
    pub(crate) fn start_font_loads(&self, page: &mut Page, mut fetch: FontFetch) {
        let now = self.now_ms();
        let res = &mut page.resources;
        res.clock.get_or_insert(self.start);
        for (face, u) in &fetch.faces {
            let family = face.family.to_ascii_lowercase();
            if res.given_up.contains(&family) {
                continue;
            }
            let fams = res.fonts_in_flight.entry(u.to_string()).or_default();
            if !fams.contains(&family) {
                fams.push(family.clone());
            }
            res.waiting.entry(family).or_insert_with(|| {
                let (block, swap) = display_periods(&face.display);
                Waiting { started: now, block, swap }
            });
        }
        // Only URLs no earlier fetch is loading.
        fetch.urls.retain(|u| res.fonts_fetching.insert(u.to_string()));
        self.update_font_blocks(page);
        if fetch.urls.is_empty() {
            return;
        }
        let loader = self.resource_loader(page);
        let tx = page.resources.tx.clone();
        std::thread::spawn(move || {
            loader.fetch_fonts_into_cache(&fetch);
            let _ = tx.send(Done::Fonts(fetch.urls.iter().map(|u| u.to_string()).collect()));
            loader.notify_arrival();
        });
    }

    /// Recompute which families are in their block period and which gave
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
        let mut blocked: Vec<String> = res.waiting.iter().filter(|(_, w)| now - w.started < w.block).map(|(f, _)| f.clone()).collect();
        blocked.sort();
        if blocked != res.blocked {
            res.blocked = blocked.clone();
            page.fonts.set_blocked_families(blocked);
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
        while let Ok(done) = page.resources.rx.try_recv() {
            match done {
                Done::Css(keys) => {
                    for k in keys {
                        page.resources.css_in_flight.remove(&k);
                    }
                    css = true;
                }
                Done::Fonts(urls) => {
                    for u in urls {
                        page.resources.fonts_fetching.remove(&u);
                        if let Some(fams) = page.resources.fonts_in_flight.remove(&u) {
                            for f in fams {
                                if !page.resources.fonts_in_flight.values().any(|v| v.contains(&f)) {
                                    page.resources.waiting.remove(&f);
                                }
                            }
                        }
                    }
                    fonts = true;
                }
            }
        }
        let gen = page.incr.generation();
        self.update_font_blocks(page);
        let mut changed = page.incr.generation() != gen || page.incr.dirty();
        if css || fonts {
            page.resources.sheets_arrived |= css;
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
