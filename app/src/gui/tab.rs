//! Per-tab state on the UI thread. The page itself lives on the tab's
//! content thread; the UI keeps what it needs to draw and route input.

use crate::profile::EntrySource;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::gui::content::{ContentHandle, DomRow, Frame, NodeDetails, PageState, ToContent, ViewSize};
use crate::gui::input::TextBuffer;
use crate::gui::popup::Presses;
use crate::scripting::ConsoleLog;
use rabbithole_engine::gfx::Image;
use rabbithole_engine::net::Url;

/// How long input counts as a user activation.
pub(super) const ACTIVATION: Duration = Duration::from_secs(5);

/// How long after a press a page may cover the window. The renderer holds the
/// page to `ACTIVATION`; its word of it may take longer on a busy page.
const COVER_ACTIVATION: Duration = Duration::from_secs(10);
/// How many times in a row a page may take Back at most.
const MAX_CLOSES: u8 = 4;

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

/// Requests kept per tab for the devtools Network view.
pub const MAX_NETWORK: usize = 1000;

/// The picture of a page that was left: what the user sees until the next
/// page has one. It is not what the address stands for, so not for long.
pub struct Leaving {
    pub until: Instant,
    scroll: (f32, f32),
    visual: super::visual::Visual,
}

/// How long it stays while the next document has not come.
const LEAVING_LOADS: Duration = Duration::from_secs(3);
/// And once that document is here, with its address on show.
const LEAVING_COMMITTED: Duration = Duration::from_millis(500);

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
    /// The last press that has not opened a tab yet.
    pub presses: Arc<Presses>,
    /// Windows of the document that were blocked.
    pub popup_notice: Option<super::popup::Notice>,
    /// What the user had taken away from over the document.
    pub(super) overlays: super::overlays_ui::Overlays,
    /// The press that led to the document shown, or to the one on its way:
    /// a redirect to another program is that press's.
    pub led: Option<Instant>,
    /// The question about a link to another program.
    pub(super) app_ask: Option<super::app_links::Ask>,
    /// When the last press was that has not let the page cover the window.
    pressed: Cell<Option<Instant>>,
    /// How many times in a row the page may still take Back to close
    /// something of its own (see `close_in_page`).
    closes: Cell<u8>,
    /// What the browser makes of the page's wish to cover the window.
    cover: Cover,
    /// The tab whose page opened this one in front of it: shown again when
    /// this one is closed.
    pub return_to: Option<u64>,
    /// Opened for a link or by a page: it closes when only a download comes.
    pub for_link: bool,
    /// The only history entry is the empty document a window opened by a
    /// script starts with: the first page takes its place.
    pub initial_blank: bool,
    /// Servers that ask who the user is.
    pub(super) sign_ins: super::auth::SignIns,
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
    /// That is of a history entry gone back to: the page can say it scrolls
    /// itself.
    pub restores_entry: bool,
    /// Where the page last scrolled itself to.
    pub(super) page_scroll: Option<(f32, f32)>,
    /// What the user put in the forms of the history entries.
    pub forms: super::form_state::FormStates,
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
    /// `frame` is the last picture of a page that has left for another
    /// renderer's, which has not sent one yet.
    pub leaving: Option<Leaving>,
    /// `frame` has only the picture of the visible part, kept while the app
    /// is out of view and shown until the page has painted again.
    pub kept: bool,
    /// That picture, packed: the tab is behind another (`resting`).
    pub(super) packed: Option<super::resting::Packed>,
    /// When a tab out of view is packed.
    pub(super) rest_at: Option<std::time::Instant>,
    /// When the tab was last brought to the front, until its page paints.
    pub(super) shown_at: Option<std::time::Instant>,
    /// `frame` is of a document that has gone: the one in its place has not
    /// painted yet. Such a picture is never kept.
    pub outlived: bool,
    /// `frame` is from before the tab was last out of view, or was painted
    /// then (the app hidden, or another tab in front). Out of view the next
    /// document does not paint: this picture goes as soon as its own does.
    pub stale: bool,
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
    /// What part of the layout viewport the screen shows (pinch zoom).
    pub visual: super::visual::Visual,
    /// Two fingers are changing `visual`.
    pub pinching: bool,
    /// The document point of a double tap the page is asked about, and the
    /// scale the last one led to.
    pub double_tapped: Option<(f32, f32)>,
    pub double_tap_scale: Option<f32>,
    /// The user zoomed this document: its own scale no longer counts.
    pub zoomed_by_hand: bool,
    /// The scale the document asked to open with, once applied.
    pub opened_at: Option<f32>,
    /// What was on screen of the entry being loaded again.
    pub restore_visual: Option<super::visual::SavedVisual>,
    /// The entries of `history` left zoomed or scrolled: address, screen and
    /// page scroll.
    views: Vec<Option<(Url, Option<super::visual::SavedVisual>, (f32, f32))>>,
    /// The entry whose document is shown.
    shown_entry: Option<usize>,
    /// Navigation requested, document not committed yet.
    pub loading: Option<Url>,
    /// The browser's own request for the page `loading` names, while the page
    /// on show stays (see `ipc::host::early`).
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub(super) early: Option<super::ipc::host::early::Early>,
    /// The page on show started that load: the address stays the page's own
    /// until another document takes its place.
    pub by_page: bool,
    /// The request about to be made is one of the page on show.
    pub page_asks: bool,
    /// The history entry on show, while the load of another one (`index`) has
    /// brought no document yet.
    pub traversed_from: Option<usize>,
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
    /// The text field of the page that has the keyboard.
    pub text_field: Option<Box<super::content::FieldText>>,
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

/// What a tab waits for, kept while its page gives way to another document
/// (see [`Tab::begin_own_document`]).
pub struct Waiting {
    /// The history entry it goes to.
    to: Option<usize>,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    early: Option<super::ipc::host::early::Early>,
    loading: Option<Url>,
    load_phase: Option<&'static str>,
    load_started: Option<Instant>,
    by_page: bool,
    nav_not_replayable: bool,
    initial_get: Option<Url>,
    retry_push: bool,
    handoffs: u8,
}

impl Tab {
    pub fn new(id: u64) -> Tab {
        Tab {
            id,
            pinned: false,
            presses: super::popup::own(),
            popup_notice: None,
            overlays: Default::default(),
            led: None,
            app_ask: None,
            pressed: Cell::new(None),
            closes: Cell::new(1),
            cover: Cover::default(),
            return_to: None,
            for_link: false,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            early: None,
            leaving: None,
            by_page: false,
            page_asks: false,
            traversed_from: None,
            initial_blank: false,
            sign_ins: Default::default(),
            content: None,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            embeds: Default::default(),
            discarded: false,
            restore_scroll: None,
            restores_entry: false,
            page_scroll: None,
            forms: Default::default(),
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
            kept: false,
            packed: None,
            rest_at: None,
            shown_at: None,
            outlived: false,
            stale: false,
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
            visual: Default::default(),
            pinching: false,
            double_tapped: None,
            double_tap_scale: None,
            zoomed_by_hand: false,
            opened_at: None,
            restore_visual: None,
            views: Vec::new(),
            shown_entry: None,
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
            text_field: None,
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
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.embeds.hold_fullscreen_press(&msg, self.scroll, self.content.as_ref(), self.document) { return; }
        self.dispatch(msg, None);
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub(super) fn finish_fullscreen_press(&self) {
        if let Some(press) = self.embeds.take_fullscreen_press(self.scroll, self.content.as_ref(), self.document) {
            press.deliver(|msg, at| self.dispatch(msg, Some(at)));
        }
    }

    fn dispatch(&self, msg: ToContent, at: Option<Instant>) {
        if let Some(press) = self.presses.note_at(&msg, at) {
            self.pressed.set(Some(press.at));
            self.closes.set((self.closes.get() + 1).min(MAX_CLOSES));
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.embeds.route(&msg, self.scroll, self.content.as_ref()) { return; }
        if let ToContent::Navigate { request, push_history: false } = &msg {
            if let Some(controls) = self.forms.due(self.index, &request.url) {
                self.send(ToContent::RestoreForm { url: request.url.clone(), controls: controls.to_vec() });
            }
        }
        if let Some(c) = &self.content {
            c.send_to(msg, self.traversed_from.map(|_| self.index));
        }
    }

    /// Another document is shown: the press was not for it.
    pub fn forget_press(&self) {
        self.presses.forget();
        self.pressed.set(None);
        self.closes.set(1);
    }

    /// Back closes a dialog, a popover or what a script watches in the page
    /// first. The page says what it has open, so it could hold Back for ever:
    /// it has it once, and once more for each press of the user in it.
    pub fn close_in_page(&self) -> bool {
        let Some(left) = self.closes.get().checked_sub(1) else { return false };
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.embeds.close_request() { self.closes.set(left); return true; }
        if !self.state.closable { return false; }
        self.closes.set(left);
        if let Some(content) = &self.content { content.send(ToContent::CloseRequest); }
        true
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

    /// The page has no fullscreen element any more: the next one asks anew,
    /// also when it comes before the window looks at the state again.
    pub fn fullscreen_ended(&mut self) {
        self.cover = Cover::None;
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
            // (Or a page could show itself under another's address.)
            (Some(_), Some(u)) if self.by_page => u.to_string(),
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

    /// From now on the frame shows this picture of the page area at the
    /// current scroll, and nothing else.
    pub(crate) fn keep_picture(&mut self, picture: super::content::Pixels) {
        let Some(f) = &mut self.frame else { return };
        // (What does not scroll with the page is part of the picture.)
        #[cfg(target_os = "android")]
        { f.hold_scroll |= f.has_moving_layers(); }
        f.canvas = Arc::new(picture);
        (f.origin, f.scroll) = (self.scroll, self.scroll);
        self.kept = true;
    }

    /// Nothing of the last frame is left but its canvas.
    pub(crate) fn let_tiles_go(&mut self) {
        if let Some(f) = &mut self.frame {
            f.tiles = None;
            f.layers.clear();
            f.video.clear();
        }
        self.tile_store.forget();
        self.tile_damage.unknown();
    }

    /// The kept picture is of another page, or of another size.
    pub(crate) fn drop_kept(&mut self) {
        self.packed = None;
        if std::mem::take(&mut self.kept) {
            if let Some(f) = &mut self.frame { f.canvas = Arc::new(super::content::Pixels::none()); }
        }
    }

    /// Show nothing until the page paints: no pixels, layers or color of the
    /// last frame are left.
    pub(crate) fn drop_picture(&mut self) {
        (self.frame, self.leaving, self.kept, self.packed) = (None, None, false, None);
    }

    /// The tab goes out of view, or is back in it: from here on its picture
    /// is `stale`, and one that has outlived its document is gone.
    pub(crate) fn turn_away(&mut self) {
        self.stale = true;
        if self.outlived { self.drop_picture(); }
    }

    /// Document size (CSS px) of the last frame.
    pub fn content_size(&self) -> (f32, f32) {
        self.frame.as_ref().map(|f| f.content).unwrap_or((0.0, 0.0))
    }

    /// How far the page may be zoomed out and in: the same when it forbids a
    /// pinch. The numbers come from the content process, which is not trusted.
    pub fn zoom_limits(&self) -> (f32, f32) {
        let or = |v: f32, default: f32| if v.is_finite() && v >= 1.0 { v.min(10.0) } else { default };
        let min = or(self.state.zoom_min, 1.0);
        let max = or(self.state.zoom_max, super::visual::MAX_SCALE);
        let max = self.view.filter(|_| self.state.wide_viewport).map_or(max, |v| v.relative_max(max));
        (min, max.max(min))
    }

    /// How much narrower than the screen the page is laid out, and how much
    /// larger it is shown for that.
    pub fn layout_zoom(&self) -> f32 {
        let v = self.state.zoom_layout;
        if v.is_finite() { v.clamp(1.0, 10.0) } else { 1.0 }
    }

    pub fn can_pinch(&self) -> bool {
        let (min, max) = self.zoom_limits();
        max > min
    }

    /// The document shown goes away: remember what was on screen, for when
    /// its entry is loaded again.
    pub fn keep_view(&mut self) {
        let Some(i) = self.shown_entry.take().filter(|&i| i < self.history.len()) else { return };
        self.views.resize(self.history.len(), None);
        let url = self.current_url.clone().unwrap_or_else(|| self.history[i].clone());
        // (Its scroll is the page's own business when it says so.)
        let scroll = if self.state.manual_scroll { (0.0, 0.0) } else { self.scroll };
        let visual = (self.visual.zoomed() || self.zoomed_by_hand)
            .then(|| super::visual::SavedVisual::new(self.visual, self.view));
        self.views[i] = (visual.is_some() || scroll != (0.0, 0.0)).then_some((url, visual, scroll));
    }

    /// The current entry was loaded again: show what was on screen of it.
    pub fn restore_view(&mut self) {
        let Some(Some((url, visual, scroll))) = self.views.get(self.index) else { return };
        if self.history.get(self.index) == Some(url) {
            self.restore_visual = *visual;
            self.restore_scroll = Some(*scroll).filter(|s| *s != (0.0, 0.0));
            self.restores_entry = self.restore_scroll.is_some();
        }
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
            self.views.truncate(self.index + 1);
            self.forms.truncate(self.history.len());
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
        self.shown_entry = Some(i);
    }

    /// The document shown moved to its entry `i`.
    pub fn shown_entry_is(&mut self, i: usize) {
        self.shown_entry = Some(i);
    }

    /// The document moved itself `delta` entries through its own history,
    /// now showing `url`. Entries the list does not have for this document
    /// become a replacement of the current one.
    pub fn follow_traversal(&mut self, delta: isize, url: Url) {
        let target = self.index as isize + delta;
        if target >= 0 && self.same_document_entry(target as usize) {
            self.index = target as usize;
            self.shown_entry = Some(self.index);
            self.history[self.index] = url.clone();
        } else {
            self.replace_history(url.clone());
        }
        self.current_url = Some(url);
    }

    /// The page on show says what its forms hold: that is the state of the
    /// entry it is shown at, by the browser's own record of its address.
    pub(super) fn keep_form_state(&mut self, controls: Vec<rabbithole_engine::SavedControl>) {
        let entry = self.traversed_from.unwrap_or(self.index);
        let (Some(at), Some(shown)) = (self.history.get(entry), &self.current_url) else { return };
        let ours = self.document != 0 && self.history_docs.get(entry) == Some(&self.document);
        if ours && !self.opaque && (shown.is_http() || shown.scheme == "file")
            && super::form_state::address(at) == super::form_state::address(shown)
        {
            self.forms.store(entry, shown, controls);
        }
    }

    /// A new document was committed.
    pub fn new_document(&mut self) {
        self.document += 1;
        self.popup_notice = None;
        self.overlays.new_document();
        // A page starts unzoomed; what was still on its way to the content
        // thread about the last one must not zoom this one.
        self.pinching = false;
        self.zoomed_by_hand = false;
        self.opened_at = None;
        (self.double_tapped, self.double_tap_scale) = (None, None);
        if std::mem::take(&mut self.visual).zoomed() {
            let super::visual::Visual { scale, x, y } = self.visual;
            self.send(ToContent::VisualViewport { scale, x, y, pinching: false });
        }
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

    /// No picture follows: the one of the page that left goes too.
    pub fn drop_leaving(&mut self) {
        if self.leaving.is_some() { self.drop_picture(); }
    }

    /// Go on showing `picture`, scrolled to `scroll`: its page has been left
    /// for another renderer's.
    pub fn keep_leaving(&mut self, picture: Frame, scroll: (f32, f32)) {
        self.frame = Some(picture);
        self.leaving = Some(Leaving { until: Instant::now() + LEAVING_LOADS, scroll, visual: self.visual });
    }

    /// The next document is here, and its address is on show.
    pub fn commit_leaving(&mut self) {
        if let Some(l) = &mut self.leaving { l.until = l.until.min(Instant::now() + LEAVING_COMMITTED); }
    }

    /// Where `frame` is shown: the next page's scroll is not that of the
    /// picture of the last one.
    pub fn shown_scroll(&self) -> (f32, f32) {
        self.leaving.as_ref().map_or(self.scroll, |l| l.scroll)
    }

    /// The pinch zoom `frame` is shown with (as above).
    pub fn shown_visual(&self) -> super::visual::Visual {
        self.leaving.as_ref().map_or(self.visual, |l| l.visual)
    }

    /// The load of another history entry ended without a document, or another
    /// load takes its place: the entry on show is the current one again.
    pub fn forget_traversal(&mut self) {
        if let Some(from) = self.traversed_from.take() {
            self.index = from.min(self.history.len().saturating_sub(1));
        }
    }

    /// `url` is asked for in this tab. On the way to another history entry
    /// that ends the way there, unless `url` is what that entry shows.
    pub fn asked_for(&mut self, url: &Url, push_history: bool) {
        if push_history || self.history.get(self.index) != Some(url) { self.forget_traversal(); }
    }

    /// The page on show gives way to a document or an error of its own while
    /// the tab waits for something else. `entry` is the history entry that document
    /// was asked for from, if it was.
    pub fn begin_own_document(&mut self, entry: Option<usize>) -> Waiting {
        let from = self.traversed_from.take();
        let to = from.map(|_| self.index);
        let last = self.history.len().saturating_sub(1);
        self.index = entry.or(from).unwrap_or(self.index).min(last);
        Waiting {
            to,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            early: self.early.take(),
            loading: self.loading.take(),
            load_phase: self.load_phase,
            load_started: self.load_started,
            by_page: self.by_page,
            nav_not_replayable: self.nav_not_replayable,
            initial_get: self.initial_get.take(),
            retry_push: self.retry_push,
            handoffs: self.handoffs,
        }
    }

    /// The tab goes on waiting. True when the entry it was going to is gone
    /// from the list.
    pub fn end_own_document(&mut self, waiting: Waiting) -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        { self.early = waiting.early; }
        (self.loading, self.load_phase, self.load_started) = (waiting.loading, waiting.load_phase, waiting.load_started);
        (self.by_page, self.nav_not_replayable, self.handoffs) = (waiting.by_page, waiting.nav_not_replayable, waiting.handoffs);
        (self.initial_get, self.retry_push) = (waiting.initial_get, waiting.retry_push);
        let Some(to) = waiting.to else { return false };
        if to >= self.history.len() { return true; }
        if to != self.index { self.traversed_from = Some(std::mem::replace(&mut self.index, to)); }
        false
    }

    /// The page on show changes its own history (`change`) while another entry
    /// may be loading. True when that one is gone from the list.
    pub fn own_history(&mut self, change: impl FnOnce(&mut Tab)) -> bool {
        let Some(from) = self.traversed_from else { change(self); return false };
        let target = self.index;
        self.index = from.min(self.history.len().saturating_sub(1));
        change(self);
        if target >= self.history.len() || target == self.index {
            self.traversed_from = None;
            return true;
        }
        self.traversed_from = Some(std::mem::replace(&mut self.index, target));
        false
    }

    /// Clear per-page UI state when a new document replaces the old one.
    pub fn reset_page_state(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        { self.embeds = Default::default(); }
        // The picture on show is of the page that goes.
        if self.stale { self.drop_picture(); }
        self.outlived = true;
        self.find.count = 0;
        self.find.current = 0;
        self.scroll = (0.0, 0.0);
        self.page_scroll = None;
        self.clear_console();
        self.favicon = None;
        self.state = PageState::default();
        self.text_field = None;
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
