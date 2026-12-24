//! Per-tab state on the UI thread. The page itself lives on the tab's
//! content thread; the UI keeps what it needs to draw and route input.

use crate::profile::EntrySource;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::gui::content::{ContentHandle, DomRow, Frame, KeyInput, NodeDetails, PageState, ToContent, ViewSize};
use crate::gui::input::TextBuffer;
use crate::scripting::ConsoleLog;
use rabbithole_engine::gfx::Image;
use rabbithole_engine::net::Url;

/// How long input counts as a user activation.
pub(super) const ACTIVATION: Duration = Duration::from_secs(5);

/// How long after a press a page may cover the window. The renderer holds the
/// page to `ACTIVATION`; its word of it may take longer on a busy page.
const COVER_ACTIVATION: Duration = Duration::from_secs(10);

/// A page that has a fullscreen element, as the browser sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Cover {
    #[default]
    None,
    Granted,
    /// Without a press, or the user left: until the page has no fullscreen
    /// element any more.
    Refused,
}

/// Keys that are no user activation: Escape and the bare modifier and lock
/// keys, by the names the window system's keys are given.
pub(super) fn is_passive_key(key: &str) -> bool {
    matches!(key, "Escape" | "Control" | "Shift" | "Alt" | "AltGraph" | "Meta" | "Super" | "Hyper"
        | "CapsLock" | "NumLock" | "ScrollLock" | "Fn" | "FnLock" | "Symbol" | "SymbolLock")
}

/// The user's last press in a tab, over its document or one of its frames.
/// The browser's own record: no page has a say in it.
#[derive(Clone, Copy, Debug)]
struct Press {
    at: Instant,
    /// The middle button, or Ctrl or Cmd held: a tab it opens stays in the
    /// background, unless Shift is held too.
    background: bool,
}

impl Press {
    fn of(msg: &ToContent) -> Option<Press> {
        let (mods, middle) = match msg {
            ToContent::PointerDown { button: button @ (0 | 1), mods, .. } => (mods, *button == 1),
            ToContent::Key(KeyInput { pressed: true, key, mods, .. }) if !is_passive_key(key) => (mods, false),
            _ => return None,
        };
        Some(Press { at: Instant::now(), background: (middle || mods.ctrl || mods.meta) && !mods.shift })
    }
}

/// Requests kept per tab for the devtools Network view.
pub const MAX_NETWORK: usize = 1000;

/// Devtools state of a tab (Elements and Network views).
#[derive(Debug, Default)]
pub struct Inspector {
    pub network: Vec<rabbithole_engine::net::NetEvent>,
    /// When the current page started loading (request times are shown
    /// relative to it).
    pub dom: Vec<DomRow>,
    pub details: NodeDetails,
    /// Selected row in the Elements / Network list.
    pub selected: Option<usize>,
    /// First visible row of the Elements / Network list.
    pub scroll: usize,
    pub network_scroll: usize,
    pub network_selected: Option<usize>,
}

/// Find-in-page state (the matches live on the content thread).
#[derive(Debug, Default)]
pub struct FindState {
    pub open: bool,
    pub field: TextBuffer,
    pub count: usize,
    pub current: usize,
}

/// A monotonic recency stamp: tab eviction on a full renderer pool takes the lowest.
pub(super) fn next_use_stamp() -> u64 {
    static CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    CLOCK.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub struct Tab {
    pub id: u64,
    /// Pinned tabs sit first in the strip, icon-only, and survive "close
    /// other tabs".
    pub pinned: bool,
    /// The last press that has not brought a tab to the front yet.
    press: Cell<Option<Press>>,
    /// When the last press was that has not let the page cover the window.
    pressed: Cell<Option<Instant>>,
    /// What the browser makes of the page's wish to cover the window.
    cover: Cover,
    /// The tab whose page opened this one in front of it: shown again when
    /// this one is closed.
    pub return_to: Option<u64>,
    /// The only history entry is the empty document a window opened by a
    /// script starts with: the first page takes its place.
    pub initial_blank: bool,
    /// The tab's content thread (None only in unit tests).
    pub content: Option<ContentHandle>,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub(super) embeds: super::embedded::Tree,
    /// No content thread on purpose (restored in the background or
    /// dropped to free memory): it starts and loads the current history
    /// entry when the tab is activated.
    pub discarded: bool,
    /// Scroll position to restore once a discarded tab has reloaded.
    pub restore_scroll: Option<(f32, f32)>,
    /// Pages the UI generated (`LoadHtml`) that have not committed yet: their
    /// commits carry the URL they stand for and say nothing about the process
    /// (site process model).
    pub generated_docs: u8,
    /// The user asked for a home screen shortcut and the page's links are due.
    pub shortcut_asked: bool,
    /// The coming commit is the browser's page about the current entry, which
    /// stays as it was asked for.
    pub keep_source: bool,
    /// The renderer was already replaced for the navigation in progress after
    /// it committed on another site (redirect): the loop guard.
    pub redirect_swapped: bool,
    /// The navigation in progress sends a request that must not be repeated
    /// (a POST): the commit backstop never replays it (see
    /// `App::commit_needs_swap`).
    pub nav_not_replayable: bool,
    /// Browser-owned state of one redirect chain. Never retain POST data.
    pub handoffs: u8,
    pub initial_get: Option<Url>,
    pub retry_push: bool,
    /// A native notice has no content process or interactive page beneath it.
    pub(super) isolation_notice: Option<super::site_navigation::Notice>,
    /// When the tab last became or stopped being the active one (`next_use_stamp`).
    pub(super) last_used: u64,
    /// Latest painted frame.
    pub frame: Option<Frame>,
    /// Which tiles of the tab's frames the window has: what changed with each frame.
    pub tile_store: super::content::TileStore,
    /// Window damage the tiles give since the page was last drawn.
    pub tile_damage: super::content::TileDamage,
    /// The content thread was told a compositor presents this tab's frames.
    pub compositor_sent: bool,
    pub title: String,
    /// URL being shown (for the address bar).
    pub current_url: Option<Url>,
    /// The origin of the document shown is opaque, whatever its address.
    pub opaque: bool,
    pub history: Vec<Url>,
    /// Who asked for each entry of `history`.
    pub sources: Vec<EntrySource>,
    pub index: usize,
    /// The document each history entry belongs to (`document` values;
    /// 0 or missing: unknown, e.g. restored entries). Entries of the
    /// current document are traversed without reloading it.
    pub history_docs: Vec<u64>,
    /// The document currently shown (incremented per commit; 0: none).
    pub document: u64,
    /// Scroll position in CSS px (the UI is the authority; the content
    /// thread follows).
    pub scroll: (f32, f32),
    pub zoom: f32,
    /// Navigation requested, document not committed yet.
    pub loading: Option<Url>,
    /// Loading after the commit (scripts, images).
    pub load_phase: Option<&'static str>,
    pub find: FindState,
    /// JavaScript console messages of the current page.
    pub console: ConsoleLog,
    /// Console input line.
    pub console_input: TextBuffer,
    /// Console scroll offset in visual rows from the bottom.
    pub console_scroll: usize,
    /// A selected log message takes keyboard focus from the input field.
    pub console_selected: Option<u64>,
    pub console_expanded: BTreeSet<u64>,
    pub favicon: Option<Arc<Image>>,
    /// Input routing hints from the page.
    pub state: PageState,
    /// Cursor over the page ("default", "pointer", "text").
    pub cursor: &'static str,
    pub hover_link: Option<Url>,
    /// View size last sent to the content thread.
    pub view: Option<ViewSize>,
    /// The "not responding" bar was dismissed for the busy period that
    /// started at this time (content clock, ms).
    pub hang_dismissed: Option<u64>,
    pub inspector: Inspector,
    /// When the last navigation started (spinner animation phase).
    pub load_started: Option<std::time::Instant>,
    /// The page's cookie dialog was handled automatically (URL-bar
    /// indicator), and when.
    pub consent: Option<(crate::autocookies::ConsentEvent, std::time::Instant)>,
}

impl Tab {
    pub fn new(id: u64) -> Tab {
        Tab {
            id,
            pinned: false,
            press: Cell::new(None),
            pressed: Cell::new(None),
            cover: Cover::default(),
            return_to: None,
            initial_blank: false,
            content: None,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            embeds: Default::default(),
            discarded: false,
            restore_scroll: None,
            generated_docs: 0,
            shortcut_asked: false,
            keep_source: false,
            redirect_swapped: false,
            nav_not_replayable: false,
            handoffs: 0,
            initial_get: None,
            retry_push: false,
            isolation_notice: None,
            last_used: next_use_stamp(),
            frame: None,
            tile_store: Default::default(),
            tile_damage: Default::default(),
            compositor_sent: false,
            title: String::from("New tab"),
            current_url: None,
            opaque: false,
            history: Vec::new(),
            index: 0,
            history_docs: Vec::new(),
            sources: Vec::new(),
            document: 0,
            scroll: (0.0, 0.0),
            zoom: 1.0,
            loading: None,
            load_phase: None,
            find: FindState::default(),
            console: ConsoleLog::default(),
            console_input: TextBuffer::default(),
            console_scroll: 0,
            console_selected: None,
            console_expanded: BTreeSet::new(),
            favicon: None,
            state: PageState::default(),
            cursor: "default",
            hover_link: None,
            view: None,
            hang_dismissed: None,
            inspector: Inspector::default(),
            load_started: None,
            consent: None,
        }
    }

    /// Send a message to the content thread.
    pub fn send(&self, msg: ToContent) {
        if let Some(press) = Press::of(&msg) {
            self.press.set(Some(press));
            self.pressed.set(Some(press.at));
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.embeds.route(&msg, self.scroll, self.content.as_ref()) { return; }
        if let Some(c) = &self.content {
            c.send(msg);
        }
    }

    /// Spend the last press: may a tab the page asks for come to the front?
    pub fn take_press(&self) -> bool {
        self.press.take().is_some_and(|press| !press.background && press.at.elapsed() < ACTIVATION)
    }

    /// Another document is shown: the press was not for it.
    pub fn forget_press(&self) {
        self.press.set(None);
        self.pressed.set(None);
    }

    /// Does the page cover the window? The renderer says whether it has a
    /// fullscreen element; to cover the window with it takes a press the
    /// browser saw, and the user takes that back at any time (`uncover`).
    pub fn covers_window(&mut self) -> bool {
        if !self.state.fullscreen {
            self.cover = Cover::None;
        } else if self.cover == Cover::None {
            let pressed = self.pressed.take().is_some_and(|at| at.elapsed() < COVER_ACTIVATION);
            self.cover = if pressed { Cover::Granted } else { Cover::Refused };
            if !pressed {
                self.send(ToContent::ExitFullscreen);
            }
        }
        self.cover == Cover::Granted
    }

    /// Did the page that covers the window ask for the keyboard?
    pub fn keyboard_locked(&self) -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.embeds.fullscreen_keyboard_lock() { return true; }
        self.state.keyboard_lock
    }

    /// Give the window back now, whether or not the page follows: its
    /// element leaves fullscreen when the renderer gets to it.
    pub fn uncover(&mut self) {
        self.cover = Cover::Refused;
        self.pressed.set(None);
        self.send(ToContent::ExitFullscreen);
    }

    pub fn display_url(&self) -> String {
        match (&self.loading, &self.current_url) {
            (Some(u), _) => u.to_string(),
            (None, Some(u)) => u.to_string(),
            _ => String::new(),
        }
    }

    pub fn display_title(&self) -> &str {
        if self.title.trim().is_empty() {
            "New tab"
        } else {
            self.title.trim()
        }
    }

    pub fn can_go_back(&self) -> bool {
        self.index > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.index + 1 < self.history.len()
    }

    pub fn is_loading(&self) -> bool {
        self.loading.is_some() || self.load_phase.is_some()
    }

    /// Document size (CSS px) of the last frame.
    pub fn content_size(&self) -> (f32, f32) {
        self.frame.as_ref().map(|f| f.content).unwrap_or((0.0, 0.0))
    }

    /// Maximum vertical scroll for a CSS viewport height.
    pub fn max_scroll(&self, viewport_h: f32) -> f32 {
        (self.content_size().1 - viewport_h).max(0.0)
    }

    /// Lowest horizontal scroll: negative for `vertical-rl` documents.
    pub fn min_scroll_x(&self) -> f32 {
        self.frame.as_ref().map_or(0.0, |f| f.min_scroll_x())
    }

    pub fn max_scroll_x(&self, viewport_w: f32) -> f32 {
        (self.content_size().0 - viewport_w).max(0.0)
    }

    /// Push a URL onto the history, truncating any forward entries. The
    /// entry belongs to the current document.
    pub fn push_history(&mut self, url: Url) {
        if self.history.get(self.index) == Some(&url) && !self.history.is_empty() {
            self.set_entry_document(self.index);
            return;
        }
        // A new entry of the same document keeps its source; a commit sets it.
        let source = self.source_at(self.index);
        if !self.history.is_empty() {
            self.history.truncate(self.index + 1);
        }
        self.sources.resize(self.history.len(), EntrySource::default());
        self.sources.push(source);
        self.history.push(url);
        self.index = self.history.len() - 1;
        self.set_entry_document(self.index);
    }

    /// Replace the current entry's URL (redirects, `replaceState`); it now
    /// belongs to the current document.
    pub fn replace_history(&mut self, url: Url) {
        if self.history.is_empty() {
            return self.push_history(url);
        }
        let i = self.index.min(self.history.len() - 1);
        self.history[i] = url;
        self.set_entry_document(i);
    }

    pub fn source_at(&self, i: usize) -> EntrySource {
        self.sources.get(i).cloned().unwrap_or_default()
    }

    /// The current entry was asked for by `source`.
    pub fn set_source(&mut self, source: EntrySource) {
        self.sources.resize(self.history.len(), EntrySource::default());
        if let Some(entry) = self.sources.get_mut(self.index) {
            *entry = source;
        }
    }

    fn set_entry_document(&mut self, i: usize) {
        self.history_docs.resize(self.history.len(), 0);
        if let Some(d) = self.history_docs.get_mut(i) {
            *d = self.document;
        }
    }

    /// The document moved itself `delta` entries through its own history,
    /// now showing `url`. Entries the list does not have for this document
    /// become a replacement of the current one.
    pub fn follow_traversal(&mut self, delta: isize, url: Url) {
        let target = self.index as isize + delta;
        if target >= 0 && self.same_document_entry(target as usize) {
            self.index = target as usize;
            self.history[self.index] = url.clone();
        } else {
            self.replace_history(url.clone());
        }
        self.current_url = Some(url);
    }

    /// A new document was committed.
    pub fn new_document(&mut self) {
        self.document += 1;
    }

    /// Whether history entry `target` belongs to the document shown, so
    /// going there is a same-document traversal (no reload).
    pub fn same_document_entry(&self, target: usize) -> bool {
        self.document != 0
            && self.loading.is_none()
            && self.history.len() == self.history_docs.len()
            && self.history_docs.get(target) == Some(&self.document)
            && self.history_docs.get(self.index) == Some(&self.document)
    }

    /// Clear per-page UI state when a new document replaces the old one.
    pub fn reset_page_state(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        { self.embeds = Default::default(); }
        self.find.count = 0;
        self.find.current = 0;
        self.scroll = (0.0, 0.0);
        self.clear_console();
        self.favicon = None;
        self.state = PageState::default();
        self.cursor = "default";
        self.hover_link = None;
        self.inspector.dom.clear();
        self.inspector.details = NodeDetails::default();
        self.inspector.selected = None;
        self.inspector.scroll = 0;
    }

    pub fn clear_console(&mut self) {
        self.console.clear();
        self.console_scroll = 0;
        self.console_selected = None;
        self.console_expanded.clear();
    }

    /// Drop UI references to messages removed by the bounded log or clear.
    pub fn prune_console_state(&mut self) {
        let console = &self.console;
        self.console_expanded.retain(|id| console.get(*id).is_some());
        if self.console_selected.is_some_and(|id| self.console.get(id).is_none()) {
            self.console_selected = None;
        }
        if self.console.is_empty() {
            self.console_scroll = 0;
        }
    }

    /// Copy the original message, including newlines, or the input selection.
    pub fn console_copy_text(&self) -> Option<&str> {
        match self.console_selected {
            Some(id) => self.console.get(id).map(|(_, text)| text.as_str()),
            None => self.console_input.selected_text(),
        }
    }

    /// Snapshot every retained message in order, preserving each raw payload.
    /// A single LF separates messages; existing newlines are not normalized.
    pub fn console_copy_all_text(&self) -> Option<String> {
        if self.console.is_empty() {
            return None;
        }
        Some(self.console.lines().map(|(_, text)| text.as_str()).collect::<Vec<_>>().join("\n"))
    }

    /// Record a network request (oldest dropped past the limit).
    pub fn log_request(&mut self, ev: rabbithole_engine::net::NetEvent) {
        self.inspector.network.push(ev);
        if self.inspector.network.len() > MAX_NETWORK {
            self.inspector.network.remove(0);
        }
    }

    /// The back/forward list as strings (session saving).
    pub fn history_strings(&self) -> Vec<String> {
        self.history.iter().map(|u| u.to_string()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_selection_survives_append_and_clears_after_eviction_or_navigation() {
        let mut t = Tab::new(1);
        t.console.push("error", "original\nstack");
        let id = t.console.entries().next().unwrap().0;
        t.console_selected = Some(id);
        t.console_expanded.insert(id);
        t.console_input.set_text("input selection");
        t.console_input.select_all();
        t.console.push("log", "next");
        t.prune_console_state();
        assert_eq!(t.console_copy_text(), Some("original\nstack"));
        assert!(t.console_expanded.contains(&id));
        for _ in 0..crate::scripting::CONSOLE_CAPACITY {
            t.console.push("log", "duplicate\nmessage");
        }
        t.prune_console_state();
        assert_eq!(t.console_selected, None);
        assert!(t.console_expanded.is_empty());
        assert_eq!(t.console_copy_text(), Some("input selection"));
        let id = t.console.entries().next().unwrap().0;
        t.console_selected = Some(id);
        t.console_expanded.insert(id);
        t.console_scroll = 12;
        t.reset_page_state();
        assert!(t.console.is_empty());
        assert_eq!(t.console_selected, None);
        assert!(t.console_expanded.is_empty());
        assert_eq!(t.console_scroll, 0);
        t.console.push("error", "new document\nstack");
        assert!(t.console.entries().next().unwrap().0 > id);
        t.console_selected = Some(t.console.entries().next().unwrap().0);
        t.console_expanded.insert(t.console_selected.unwrap());
        t.clear_console();
        assert_eq!(t.console_selected, None);
        assert!(t.console_expanded.is_empty());
        assert_eq!(t.console_scroll, 0);
    }

    #[test]
    fn history_push() {
        let mut t = Tab::new(1);
        let a = Url::parse("https://a/").unwrap();
        let b = Url::parse("https://b/").unwrap();
        let c = Url::parse("https://c/").unwrap();
        t.push_history(a.clone());
        t.push_history(b.clone());
        assert!(t.can_go_back() && !t.can_go_forward());
        t.index = 0;
        t.push_history(c.clone());
        assert_eq!(t.history, vec![a, c]);
        assert_eq!(t.index, 1);
        // Pushing the current URL again is a no-op (reload).
        t.push_history(t.history[1].clone());
        assert_eq!(t.history.len(), 2);
    }
}
