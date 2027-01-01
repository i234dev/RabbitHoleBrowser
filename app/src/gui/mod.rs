//! The graphical browser: window, tabs and chrome on the UI thread; every
//! tab's page on a content thread of its own (`content`). The UI thread
//! only handles input, chrome and presenting frames, so a page can never
//! freeze the window. Painting lives in `render.rs`, input handling in
//! `interact.rs`, the internal pages in `pages.rs`, and the window-free
//! logic (tab strip, omnibox, smooth scrolling, PDF) in modules of their
//! own with unit tests.

#[cfg(target_os = "android")]
pub mod android;
#[cfg(any(test, target_os = "android"))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod android_present;
#[cfg(any(test, target_os = "android"))]
mod private_window;
pub(crate) mod gpu;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
mod embedded;
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "android", windows))]
#[path = "embedded/surface.rs"]
mod frame_surface;
mod form_state;
mod field_menu;
#[cfg(any(test, target_os = "android"))]
mod ime;
#[cfg(not(target_os = "android"))]
mod appicon;
pub mod bench;
pub mod session;
pub mod chrome;
pub mod console;
pub mod content;
pub mod crash;
#[cfg(target_os = "android")]
pub mod crash_native;
pub mod browsing_context;
pub mod downloads;
pub mod external;
pub mod input;
pub mod ipc;
mod interact;
mod double_tap;
mod magnify;
mod adblock_ui;
pub(crate) mod app_links;
mod discard;
pub(crate) mod auth;
pub mod shortcut;
pub mod loader;
pub mod omnibox;
mod overlays_ui;
pub mod pages;
pub mod reader_page;
pub mod pdf;
mod render;
mod resting;
mod site_navigation;
mod local_network;
pub mod smooth;
pub mod memlog;
pub mod perfstat;
mod overlay;
mod popup;
mod press;
pub mod scrollstats;
pub(crate) mod present_damage;
pub mod stats;
pub mod tab;
pub mod tabstrip;
pub mod pull;
pub mod touch;
pub mod visual;
mod pinch;
#[cfg(target_os = "android")]
mod two_fingers;

#[cfg(test)]
mod snapshots;

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rabbithole_engine::gfx::{Canvas, Family, FontId, Rect};
use rabbithole_engine::net::Initiator;
use rabbithole_engine::net::{CookieJar, Request, Url};
use rabbithole_engine::{Engine, Viewport};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{MouseButton, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersState;
use winit::window::{CursorIcon, Fullscreen, Window, WindowAttributes, WindowId};

use crate::bookmarks::Bookmarks;
use crate::history::History;
use crate::profile::{clamp_zoom, AdblockSites, EntrySource, Profile, Session, SessionTab, ZoomLevels};
use crate::settings::{Settings, ThemeChoice};
use chrome::{Menu, ToolButton};
use crate::autocookies::{AutoCookies, ConsentEvent, ConsentPolicy, SiteRule};
use ipc::sites;
use content::{ContentConfig, ContentHandle, ContentSettings, FromContent, Sink, ToContent, ViewSize};
use downloads::{DownloadItem, DownloadState, Downloads};
use input::TextBuffer;
use loader::{DownloadEvent, DownloadPrefs};
use omnibox::Suggestion;
use smooth::ScrollAnim;
use stats::UiStats;
use tab::Tab;
use tabstrip::{ClosedTab, ClosedTabs, TabDrag};

/// Which text field receives keyboard input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiFocus {
    Page,
    Url,
    Find,
    Console,
    /// The "save as" prompt bar.
    Prompt,
    /// The question for a user name and password.
    SignIn,
}

/// Devtools panels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Console,
    Elements,
    Network,
}

impl Panel {
    pub const ALL: [Panel; 3] = [Panel::Console, Panel::Elements, Panel::Network];

    pub fn label(self) -> &'static str {
        match self {
            Panel::Console => "Console",
            Panel::Elements => "Elements",
            Panel::Network => "Network",
        }
    }
}

/// A pressed mouse button awaiting release.
pub struct MouseDown {
    pub button: MouseButton,
    pub pos: PhysicalPosition<f64>,
    /// The press went to the page (its moves and release do too).
    pub on_page: bool,
}

/// Shown when anything but a page of the browser asks for an internal action.
const BLOCKED_ACTION: &str = "Blocked an internal action from a web page";
const BLOCKED_DATA: &str = "A page cannot open a data: address as a page of its own";
/// Kinds of text that are files to keep, not pages.
const DATA_FILES: [&str; 7] = ["text/csv", "text/x-csv", "text/comma-separated-values", "text/tab-separated-values", "text/calendar", "text/vcard", "text/x-vcard"];

/// "Save download as" prompt.
pub struct SavePrompt {
    pub url: String,
    pub field: TextBuffer,
    pub reply: Sender<Option<PathBuf>>,
}

/// Events delivered to the UI thread's event loop.
pub enum UserEvent {
    /// A message from a tab's content thread.
    Content { window: i64, tab_id: u64, epoch: u64, msg: FromContent },
    /// Android: another app sent a link to open (see `android::take_pending_urls`).
    Intent,
    /// Android: `onTrimMemory` (see `android::take_pending_trim`).
    Trim,
    /// Android: the activity became visible or hidden (`android::take_pending_visible`).
    Visibility,
    /// Android: the Back gesture or key reached the activity.
    Back,
    #[cfg(target_os = "android")]
    IsolationConfirmed,
    /// Android: the present thread returned a canvas buffer the last
    /// redraw waited for (nothing else changed).
    #[cfg(target_os = "android")]
    PresentDone,
    /// The performance overlay's sampler has a new snapshot.
    Perf(i64, Box<perfstat::Snapshot>),
    /// A background job finished; the closure runs on the UI thread.
    Task(Box<dyn FnOnce(&mut App) + Send>),
}

/// How this window was started.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuiOptions {
    /// Private window: throwaway profile, nothing persisted.
    pub private: bool,
    /// An additional window (does not restore or save the session).
    pub new_window: bool,
    /// Set when the start URLs are links a page offered, not something
    /// typed: who that page is.
    pub from_page: Option<Initiator>,
}

const FROM_PAGE: &str = "--from-page";

/// `--from-page[=ORIGIN]` of a further window's command line. Only an exact
/// http(s) origin names the page; anything else leaves it opaque, as does a
/// private window.
pub fn from_page_arg(arg: &str, private: bool) -> Option<Initiator> {
    let rest = arg.strip_prefix(FROM_PAGE)?;
    let origin = match rest.strip_prefix('=') {
        None if rest.is_empty() => None,
        None => return None,
        Some(value) => Url::parse_absolute(value).filter(|url| !private && url.is_http() && url.origin() == value),
    };
    Some(origin.map_or_else(Initiator::default, |url| Initiator::of(&url)))
}

/// The argument that says `from` offered a further window's URL.
fn from_page_flag(from: &Initiator, private: bool) -> String {
    match from {
        Initiator::Page(url) if url.is_http() && !private => format!("{FROM_PAGE}={}", url.origin()),
        _ => FROM_PAGE.to_string(),
    }
}

/// A busy content thread shows the "not responding" bar after this long.
pub const HANG_AFTER: Duration = Duration::from_millis(2500);
/// The session is saved at most this often (and on exit).
pub const SESSION_SAVE_EVERY: Duration = Duration::from_secs(2);

/// Run the GUI. `start_urls` empty → restore the last session (or open
/// the home page).
pub fn run(start_urls: Vec<String>, options: GuiOptions) -> Result<(), String> {
    eprintln!("rabbithole: renderer processes: {}", ipc::mode_description());
    let mut builder = EventLoop::<UserEvent>::with_user_event();
    #[cfg(target_os = "android")]
    {
        use winit::platform::android::EventLoopBuilderExtAndroid;
        let app = android::app().ok_or("no Android activity")?.clone();
        builder.with_android_app(app);
    }
    let event_loop = match builder.build() {
        Ok(l) => l,
        Err(e) => {
            // winit builds one event loop per process. A recreated
            // activity in the same process cannot get another: end the
            // process (cleanly, status 0) after scheduling a relaunch.
            #[cfg(target_os = "android")]
            if matches!(e, winit::error::EventLoopError::RecreationAttempt) {
                crash::event(format_args!("event loop cannot be recreated: restarting the process"));
                crash_native::persist_events(true);
                android::restart_process();
            }
            return Err(format!("could not create event loop: {e}"));
        }
    };
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    #[cfg(target_os = "android")]
    let launch_url = match android::app() {
        Some(a) => {
            android::set_proxy(proxy.clone());
            android::register_natives(a).then(|| android::take_launch_url(a)).flatten()
        }
        None => None,
    };
    // Keep ownership outside App so cleanup runs after the window, the
    // renderer shutdown and the last use of its temporary profile.
    let private = options.private.then(crate::profile::PrivateProfile::new).transpose()
        .map_err(|e| format!("could not create a private profile ({:?})", e.kind()))?;
    let profile = if let Some(owner) = &private {
        // A throwaway profile that starts with the user's settings and
        // bookmarks (changes made in the private window are not kept).
        let real = Profile::locate();
        let p = owner.profile();
        let _ = std::fs::copy(real.settings_path(), p.settings_path());
        let _ = std::fs::copy(real.bookmarks_path(), p.bookmarks_path());
        let _ = std::fs::copy(real.autocookies_sites_path(), p.autocookies_sites_path());
        let _ = std::fs::copy(real.adblock_sites_path(), p.adblock_sites_path());
        let _ = std::fs::copy(real.autoplay_sites_path(), p.autoplay_sites_path());
        let _ = std::fs::copy(real.overlay_sites_path(), p.overlay_sites_path());
        let _ = std::fs::copy(real.overlay_rules_path(), p.overlay_rules_path());
        p
    } else {
        Profile::locate()
    };
    // Prefer newer downloaded filter lists, even in a private window
    // (which can't update them).
    let lists_dir = if options.private { Profile::locate().dir } else { profile.dir.clone() };
    rabbithole_engine::net::blocker::configure_profile(&lists_dir);
    // What renderer processes read from the profile.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    ipc::host::configure(if options.private { None } else { Some(profile.dir.clone()) }, Some(lists_dir.clone()), options.private);
    let mut app = App::new(start_urls, options, profile, proxy_sink(proxy.clone(), 0));
    app.lists_dir = lists_dir;
    app.proxy = Some(proxy);
    app.apply_perf_overlay();
    #[cfg(target_os = "android")]
    {
        memlog::apply_device_limits(&app.engine.loader);
        memlog::choose_allocator();
        app.launch_url = launch_url;
    }
    let result = event_loop.run_app(&mut app).map_err(|e| format!("event loop error: {e}"));
    #[cfg(windows)]
    {
        app.tabs.clear();
        ipc::host::shutdown_renderers();
    }
    result
}

fn proxy_sink(proxy: EventLoopProxy<UserEvent>, window: i64) -> Sink {
    let proxy = Mutex::new(proxy);
    Arc::new(move |tab_id, epoch, msg| {
        if let Ok(p) = proxy.lock() {
            let _ = p.send_event(UserEvent::Content { window, tab_id, epoch, msg });
        }
    })
}

pub struct App {
    /// UI fonts and the template loader (shared caches and cookies).
    pub(crate) engine: Engine,
    pub(crate) browsing_contexts: Arc<browsing_context::BrowsingContexts>,
    pub(crate) profile: Profile,
    pub(crate) options: GuiOptions,
    pub(crate) cookies: Arc<Mutex<CookieJar>>,
    network_permissions: Arc<local_network::Decisions>,
    network_prompt: Option<local_network::Prompt>,
    pub(crate) history: History,
    pub(crate) bookmarks: Bookmarks,
    pub(crate) zoom_levels: ZoomLevels,
    /// Sites where the ad and tracker blocker is off.
    pub(crate) adblock_sites: AdblockSites,
    /// Sites where video may start without a tap (blocked everywhere else).
    pub(crate) autoplay_sites: AdblockSites,
    /// Where overlays are removed without being asked, and by which rules.
    pub(crate) overlay_keep: overlays_ui::Kept,
    /// Profile directory holding the downloaded filter lists.
    pub(crate) lists_dir: PathBuf,
    /// Wakes the event loop from worker threads.
    pub(crate) proxy: Option<EventLoopProxy<UserEvent>>,
    /// A filter-list update is running.
    pub(crate) adblock_updating: bool,
    pub(crate) downloads: Downloads,
    pub(crate) next_download_id: Arc<AtomicU64>,
    pub(crate) tabs: Vec<Tab>,
    pub(crate) active: usize,
    pub(crate) next_tab_id: u64,
    pub(crate) next_epoch: u64,
    pub(crate) closed: ClosedTabs,
    pub(crate) tab_drag: Option<TabDrag>,
    pub(crate) scrollbar_drag: Option<interact::ScrollbarDrag>,
    /// The tab told that the user's scroll goes on (`ToContent::ScrollHeld`).
    pub(crate) scroll_held: Option<u64>,
    pub(crate) window: Option<Rc<Window>>,
    pub(crate) surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    pub(crate) sink: Sink,
    pub(crate) canvas: Canvas,
    /// The size of the window when there is none (sessions, tests).
    pub(crate) windowless_size: PhysicalSize<u32>,
    /// Pages say with a viewport meta how they are zoomed: on phones.
    pub(crate) viewport_meta: bool,
    /// The unmagnified picture of a zoomed page the CPU shows; empty otherwise.
    pub(crate) zoom_picture: Canvas,
    /// What pages answered to the touch events of a scripted session.
    #[cfg(not(target_os = "android"))]
    pub(crate) touch_answers: Vec<(u32, bool, u8)>,
    /// Android: the present thread and the second canvas buffer.
    #[cfg(target_os = "android")]
    pub(crate) presenter: android_present::Presenter,
    /// What the window showed last, to present only what changed (`RH_TILES`).
    #[cfg(not(target_os = "android"))]
    pub(crate) present_damage: present_damage::DamageTracker,
    /// The desktop GPU presenter (`RH_GPU=1`; macOS and Linux).
    #[cfg(not(target_os = "android"))]
    pub(crate) gpu_desktop: gpu::desktop::Desktop,
    /// Android: window buffer size last set on `surface`.
    #[cfg(target_os = "android")]
    pub(crate) surface_geometry: Option<(std::num::NonZeroU32, std::num::NonZeroU32)>,
    /// Pixels of the mobile toolbar and bottom bar, reused while nothing they show changed.
    pub(crate) toolbar_cache: render::ToolbarCache,
    /// Pixels of the crash or hang notice bar, reused while it shows the same.
    pub(crate) notice_cache: render::ToolbarCache,
    pub(crate) ui_focus: UiFocus,
    /// With the focus on a sign-in dialog (or where one was): what is typed
    /// goes nowhere until the user presses (see `hold_keys`).
    keys_held: bool,
    /// A key or press of the user is being handled: what happens now is their
    /// doing, not a page's.
    by_hand: bool,
    /// The last key written into the page.
    page_key: Option<Instant>,
    pub(crate) url_field: TextBuffer,
    /// The URL field shows user-typed text (not the page URL).
    pub(crate) url_edited: bool,
    /// Byte length of the typed prefix while an inline completion is
    /// appended (and selected) after it.
    pub(crate) url_inline: Option<usize>,
    pub(crate) suggestions: Vec<Suggestion>,
    pub(crate) suggestion_sel: Option<usize>,
    pub(crate) menu: Option<Menu>,
    pub(crate) context_menu: Option<Menu>,
    pub(crate) dropdown: Option<Menu>,
    pub(crate) hover_button: Option<ToolButton>,
    /// Use the touch layout on any platform (tests).
    pub(crate) force_mobile: bool,
    /// A link the app was started with (opened after the session is restored).
    pub(crate) launch_url: Option<String>,
    /// Android: when the app went to the background (see `check_background_memory`).
    pub(crate) suspended_at: Option<Instant>,
    /// Android: the activity is stopped (not visible) even if the native
    /// window still exists (screen off, some window modes).
    pub(crate) hidden: bool,
    /// Android: the background work ran and the foreground work is pending.
    pub(crate) in_background: bool,
    pub(crate) hover_tab: Option<usize>,
    pub(crate) hover_tab_close: bool,
    pub(crate) hover_plus: bool,
    /// The pointer is over the cookie-dialog indicator.
    pub(crate) hover_consent: bool,
    pub(crate) hover_bookmark: Option<usize>,
    pub(crate) status: Option<(String, Instant)>,
    pub(crate) modifiers: ModifiersState,
    pub(crate) cursor: PhysicalPosition<f64>,
    pub(crate) cursor_icon: CursorIcon,
    pub(crate) mouse_down: Option<MouseDown>,
    pub(crate) last_click: Option<(Instant, PhysicalPosition<f64>)>,
    /// Where the next page context menu opens (physical px).
    pub(crate) context_pos: (f32, f32),
    /// The on-screen keyboard and the field it writes in.
    #[cfg(any(test, target_os = "android"))]
    ime: ime::Ime,
    #[cfg(not(target_os = "android"))]
    pub(crate) clipboard: Option<arboard::Clipboard>,
    /// No system clipboard on Android yet: copy and paste stay in the app.
    #[cfg(target_os = "android")]
    pub(crate) clipboard: Option<String>,
    #[cfg(target_os = "android")]
    pub(crate) touch: android::TouchState,
    /// Headless tests observe the central clipboard path without using the OS.
    #[cfg(test)]
    pub(crate) clipboard_test: Option<Result<Vec<String>, ()>>,
    /// The PDF a page is asked for: the page, the file and what came of it.
    pdf: Option<(u64, u64, PathBuf, Vec<u8>)>,
    /// The Downloads folder of a phone.
    #[cfg(test)]
    pub(crate) public_folder_test: Option<PathBuf>,
    pub(crate) start_urls: Vec<String>,
    pub(crate) ui_font: FontId,
    pub(crate) ui_font_bold: FontId,
    pub(crate) mono_font: FontId,
    pub(crate) anim_start: Instant,
    pub(crate) fullscreen: bool,
    /// The active page has a fullscreen element and the window shows it
    /// without toolbars (system bars hidden on Android).
    pub(crate) page_fullscreen: bool,
    /// The orientation applied for the fullscreen page (Android).
    pub(crate) page_orientation: content::OrientationLock,
    /// When Back last asked the page to leave fullscreen.
    pub(crate) fullscreen_exit_sent: Option<Instant>,
    pub(crate) settings: Settings,
    /// The operating system prefers dark colours.
    pub(crate) os_dark: bool,
    pub(crate) dark: bool,
    /// The devtools pane is open, showing `panel`.
    pub(crate) devtools_open: bool,
    pub(crate) panel: Panel,
    /// Transient banners for script dialogs (`alert`, ...).
    pub(crate) toasts: Vec<(String, Instant)>,
    pub(crate) save_prompt: Option<SavePrompt>,
    /// The wording of the report in the bar, longest first.
    crash_words: Vec<String>,
    /// Name of the report selected for the "closed unexpectedly" bar at startup.
    crash_banner: Option<String>,
    /// Where the page was when the window was last painted.
    painted_area: Option<Rect>,
    pub(crate) scroll_anim: Option<ScrollAnim>,
    zoom_anim: Option<double_tap::ZoomAnim>,
    /// The page is pulled down, or on its way back (see `pull.rs`).
    pub(crate) pull: Option<pull::Pulled>,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    rest: embedded::sharp::Rest,
    /// The session changed since it was last saved.
    pub(crate) session_dirty: bool,
    pub(crate) session_saved: Instant,
    /// The previous run did not exit cleanly.
    pub(crate) recovered_crash: bool,
    /// Android: the previous run was last seen in the background; tabs are
    /// restored silently.
    pub(crate) restore_after_background: bool,
    /// The next selection text from the page starts a search.
    pub(crate) pending_search: bool,
    /// Cookie dialogs handled automatically and per-site rules.
    pub(crate) autocookies: AutoCookies,
    /// UI thread frame/stall measurements.
    pub(crate) stats: UiStats,
    /// Show the frame-time overlay (Ctrl+Shift+U).
    pub(crate) show_stats: bool,
    /// What the window says of the downloads has changed since the last paint.
    pub(crate) downloads_moved: bool,
    /// The performance overlay's sampler (running only while the setting is on).
    pub(crate) perf_sampler: Option<overlay::Sampler>,
    /// A tap on the play button of a blocked video that the page has not answered yet.
    pub(crate) button_press: Option<press::ButtonPress>,
    /// The touch target a left press started on (to start `button_press` on release).
    pub(crate) press_candidate: Option<rabbithole_engine::gfx::Rect>,
    pub(crate) perf_snapshot: Option<perfstat::Snapshot>,
    /// Text and place of the box as last drawn (an unchanged box needs no redraw).
    pub(crate) perf_drawn: Option<(Vec<String>, [u32; 4])>,
    /// Overlay boxes measured for the frame being planned (see `overlay::OverlayLayouts`).
    pub(crate) overlay_layouts: overlay::OverlayLayouts,
    /// Frames presented, for the overlay's FPS.
    pub(crate) perf_frames: perfstat::FrameMeter,
    /// A redraw other than the overlay's own was asked for since the last one.
    pub(crate) real_redraw: std::cell::Cell<bool>,
    /// The loading line is due for a step (see `App::only_the_line_moves`).
    pub(crate) line_due: std::cell::Cell<bool>,
    /// A redraw was asked for, for any other reason, since the last one.
    pub(crate) other_redraw: std::cell::Cell<bool>,
    /// The loading line of the last paint and what is under it.
    pub(crate) line_strip: Option<render::LineStrip>,
    /// Counts the paints that may differ in more than the loading line.
    pub(crate) paint_no: u64,
    /// Where the loading line stands in a test.
    #[cfg(test)]
    pub(crate) line_at: Option<f32>,
    /// The last redraw showed the "not responding" bar.
    hang_bar_drawn: bool,
    /// The last redraw showed the notice of a blocked window: when the one
    /// without it is due.
    popup_redraw: Option<Instant>,
    /// The system's other programs.
    pub(crate) programs: std::rc::Rc<dyn app_links::Programs>,
    /// When the redraws of `next_wakeup` are due.
    wake_at: Option<Instant>,
    /// A full site-process pool discards the least recently used background
    /// tab instead of refusing the visible navigation (Android's fixed pool).
    pub(crate) evict_on_full: bool,
    /// Pages may have processes over the limit, and when a tab last gave one up for it.
    pub(crate) places_lent: bool,
    pub(crate) place_freed: Option<Instant>,
    #[cfg(target_os = "android")]
    screen: private_window::Screen,
    #[cfg(target_os = "android")]
    parked: Option<private_window::Parked>,
}

#[cfg(not(target_os = "android"))]
impl App {
    fn window_number(&self) -> i64 { 0 }
    fn in_window(&mut self, _window: i64, run: impl FnOnce(&mut App)) { run(self); }
}

impl UserEvent {
    fn window_task(window: i64, task: impl FnOnce(&mut App) + Send + 'static) -> Self {
        Self::Task(Box::new(move |app| app.in_window(window, task)))
    }
}

/// Is `url` a `data:` address with something to show, not to save?
pub(crate) fn shows_data(url: &Url) -> bool {
    if url.scheme != "data" { return false; }
    let kind = url.path.split(',').next().unwrap_or("").split(';').next().unwrap_or("").trim();
    // (What pages export this way goes on as before: other browsers save it.)
    !rabbithole_engine::is_download(None, kind) && !DATA_FILES.iter().any(|file| kind.eq_ignore_ascii_case(file))
}

/// May a document whose requests are `client`'s send the browser to `url`?
/// The tab it is in does not count: a web frame of a local file or of one of
/// the browser's pages is still the web.
pub(crate) fn client_may_open(client: &Initiator, url: &Url) -> bool {
    // Such an address does not say who made the document: only the user, or a
    // page of the browser's, makes one the page of a tab.
    if shows_data(url) {
        return *client == Initiator::Browser || client.creator().is_some_and(Initiator::is_browser_page);
    }
    let local = *client == Initiator::Browser
        || client.creator().is_some_and(|from| from.scheme == "file" || Initiator::is_browser_page(from));
    local || match url.scheme.as_str() {
        "file" | "rabbithole" => false,
        _ => true,
    }
}

/// Is `page` the reader view of the local file `url`? Only the user gets one.
fn reader_of(page: &Url, url: &Url) -> bool {
    page.scheme == "about" && page.path == "reader"
        && reader_page::source_of(page, &Initiator::Browser)
            .is_some_and(|source| source.scheme == "file" && source.without_fragment() == url.without_fragment())
}

/// Whether the system asks for dark colors. On Android it tells so before
/// there is a window.
fn os_prefers_dark(window: Option<&Window>) -> bool {
    #[cfg(target_os = "android")]
    {
        let _ = window;
        android::night_mode()
    }
    #[cfg(not(target_os = "android"))]
    window.is_some_and(|w| w.theme() == Some(winit::window::Theme::Dark))
}

impl App {
    fn new(start_urls: Vec<String>, options: GuiOptions, profile: Profile, sink: Sink) -> App {
        let settings = Settings::load(&profile.settings_path());
        Self::with_settings(start_urls, options, profile, sink, settings)
    }

    fn with_settings(start_urls: Vec<String>, options: GuiOptions, profile: Profile, sink: Sink, settings: Settings) -> App {
        let cookies = if options.private { Arc::new(Mutex::new(CookieJar::default())) } else { profile.load_cookies() };
        let mut engine = Engine::new();
        if options.private {
            // Memory-only HTTP cache and connections of its own, and no host
            // known from other windows.
            engine.loader.fetcher = rabbithole_engine::net::Fetcher::isolated();
        } else {
            engine.loader.fetcher.hsts = Arc::new(rabbithole_engine::net::HstsStore::load(&profile.hsts_path()));
        }
        engine.loader.fetcher.cookies = Some(cookies.clone());
        // Before anything paints: the tiles switch reads this.
        rabbithole_engine::tiles::set_setting(settings.tiled_rendering);
        gpu::set_setting(settings.gpu_compositing);
        if !options.private {
            profile.configure_web_storage(&mut engine);
        }
        // A loader without a tab cannot speak for any web origin.
        engine.loader.fetcher.local_network = Some(Default::default());
        // The brand interface face (Inter); the DejaVu sans if it cannot load.
        let brand = |weight: u16| {
            let f = engine.fonts.select_ui(weight);
            if engine.fonts.is_face_available(f) {
                f
            } else {
                engine.fonts.select(Family::Sans, weight, false)
            }
        };
        let ui_font = brand(400);
        let ui_font_bold = brand(700);
        let mono_font = engine.fonts.select(Family::Mono, 400, false);
        let history = if options.private { History::default() } else { History::load(&profile.history_path()) };
        let bookmarks = Bookmarks::load(&profile.bookmarks_path());
        // Finished and failed downloads survive restarts.
        let downloads = if options.private { Downloads::default() } else { Downloads::load(&profile.downloads_path()) };
        let next_download_id = downloads.next_id();
        let zoom_levels = if options.private { ZoomLevels::default() } else { ZoomLevels::load(&profile.zoom_path()) };
        let adblock_sites = AdblockSites::load(&profile.adblock_sites_path());
        let autoplay_sites = AdblockSites::load(&profile.autoplay_sites_path());
        let overlay_keep = overlays_ui::Kept::load(&profile);
        let profile_dir_copy = profile.dir.clone();
        let mut autocookies = AutoCookies::load(&profile.autocookies_path(), &profile.autocookies_sites_path());
        if options.private {
            // The log is not kept for private windows (rules apply).
            autocookies.log.clear();
        }
        let main_window = !options.private && !options.new_window;
        let previous = if main_window { profile.running_marker().exists().then(|| std::fs::read_to_string(profile.running_marker()).unwrap_or_default()) } else { None };
        let previous = crate::profile::Profile::previous_run(previous.as_deref());
        // Android: a reinstall or update ended the previous run, not a crash.
        let recovered_crash = previous == crate::profile::PreviousRun::Unclean && !crash::updated_since_last_run();
        let restore_after_background = previous == crate::profile::PreviousRun::Background;
        if main_window {
            let _ = std::fs::write(profile.running_marker(), std::process::id().to_string());
        }
        let browsing_contexts = browsing_context::BrowsingContexts::new(sink.clone());
        let network_permissions = Arc::new(local_network::Decisions::new(&profile, options.private));
        let mut app = App {
            engine,
            network_permissions,
            network_prompt: None,
            browsing_contexts,
            profile,
            options,
            cookies,
            history,
            bookmarks,
            zoom_levels,
            adblock_sites,
            autoplay_sites,
            overlay_keep,
            lists_dir: profile_dir_copy,
            proxy: None,
            adblock_updating: false,
            downloads,
            next_download_id: Arc::new(AtomicU64::new(next_download_id)),
            tabs: Vec::new(),
            active: 0,
            next_tab_id: 1,
            next_epoch: 1,
            closed: ClosedTabs::default(),
            tab_drag: None,
            scrollbar_drag: None,
            scroll_held: None,
            window: None,
            surface: None,
            sink,
            canvas: Canvas::new(1, 1),
            windowless_size: PhysicalSize::new(1200, 800),
            viewport_meta: cfg!(target_os = "android"),
            zoom_picture: Canvas::new(0, 0),
            #[cfg(not(target_os = "android"))]
            touch_answers: Vec::new(),
            #[cfg(target_os = "android")]
            presenter: Default::default(),
            #[cfg(not(target_os = "android"))]
            present_damage: Default::default(),
            #[cfg(not(target_os = "android"))]
            gpu_desktop: Default::default(),
            #[cfg(target_os = "android")]
            surface_geometry: None,
            toolbar_cache: Default::default(),
            notice_cache: Default::default(),
            ui_focus: UiFocus::Page,
            keys_held: false,
            by_hand: false,
            page_key: None,
            url_field: TextBuffer::default(),
            url_edited: false,
            url_inline: None,
            suggestions: Vec::new(),
            suggestion_sel: None,
            menu: None,
            context_menu: None,
            dropdown: None,
            hover_button: None,
            force_mobile: false,
            launch_url: None,
            suspended_at: None,
            hidden: false,
            in_background: false,
            hover_tab: None,
            hover_tab_close: false,
            hover_plus: false,
            hover_consent: false,
            hover_bookmark: None,
            status: None,
            modifiers: ModifiersState::empty(),
            cursor: PhysicalPosition::new(0.0, 0.0),
            cursor_icon: CursorIcon::Default,
            mouse_down: None,
            last_click: None,
            context_pos: (0.0, 0.0),
            #[cfg(any(test, target_os = "android"))]
            ime: Default::default(),
            clipboard: None,
            #[cfg(target_os = "android")]
            touch: android::TouchState::default(),
            #[cfg(test)]
            clipboard_test: None,
            #[cfg(test)]
            public_folder_test: None,
            pdf: None,
            start_urls,
            ui_font,
            ui_font_bold,
            mono_font,
            anim_start: Instant::now(),
            fullscreen: false,
            page_fullscreen: false,
            page_orientation: content::OrientationLock::None,
            fullscreen_exit_sent: None,
            settings,
            os_dark: os_prefers_dark(None),
            dark: false,
            devtools_open: false,
            panel: Panel::Console,
            toasts: Vec::new(),
            save_prompt: None,
            crash_banner: crash::global_dir().and_then(|d| d.banner_report(crash::unix_now())),
            crash_words: crash::global_dir()
                .and_then(|d| d.banner_report(crash::unix_now()).map(|n| crash::report_words(crash::name_kind(&n), &d.read(&n).unwrap_or_default())))
                .unwrap_or_else(|| crash::report_words("unexpected", "")),
            painted_area: None,
            scroll_anim: None,
            zoom_anim: None,
            pull: None,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            rest: Default::default(),
            session_dirty: false,
            session_saved: Instant::now(),
            recovered_crash,
            restore_after_background,
            pending_search: false,
            autocookies,
            stats: UiStats::new(std::env::var_os("RH_UI_STATS").is_some()),
            show_stats: false,
            downloads_moved: false,
            perf_sampler: None,
            button_press: None,
            press_candidate: None,
            perf_snapshot: None,
            perf_drawn: None,
            overlay_layouts: Default::default(),
            perf_frames: Default::default(),
            real_redraw: std::cell::Cell::new(false),
            line_due: std::cell::Cell::new(false),
            other_redraw: std::cell::Cell::new(false),
            line_strip: None,
            paint_no: 0,
            #[cfg(test)]
            line_at: None,
            hang_bar_drawn: false,
            popup_redraw: None,
            programs: app_links::system(),
            wake_at: None,
            evict_on_full: cfg!(target_os = "android"),
            places_lent: false,
            place_freed: None,
            #[cfg(target_os = "android")]
            screen: Default::default(),
            #[cfg(target_os = "android")]
            parked: None,
        };
        app.apply_engine_settings();
        app.apply_theme();
        app
    }

    fn clear_profile_storage(&mut self, host: Option<&str>) -> std::io::Result<()> {
        self.dismiss_network_prompt();
        let permissions = self.network_permissions.clear(host);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        self.clear_embedded_storage(host);
        let cache = self.engine.service_workers.cache_storage();
        let indexed_db = &self.engine.indexed_db;
        let mut local = self.engine.local_storage.lock().map_err(|_| std::io::Error::other("localStorage unavailable"))?;
        let mut origins = local.origins();
        origins.extend(indexed_db.origins());
        origins.extend(cache.origins());
        if let Some(host) = host {
            origins.retain(|origin| Url::parse(origin).is_some_and(|url| url.host == host));
        }
        origins.sort_unstable();
        origins.dedup();

        let db_saved = indexed_db.clear_origins(&origins);
        let caches_saved = cache.clear_origins(&origins);
        if host.is_some() {
            for origin in &origins { local.clear_origin(origin); }
        } else {
            local.clear_all();
        }
        // Renderers ask again for what they had cached.
        for tab in &mut self.tabs {
            tab.forms.clear();
            tab.send(ToContent::ForgetStorage);
        }
        let local_saved = local.save();
        for area in self.browsing_contexts.sessions() {
            let Ok(mut area) = area.lock() else { continue };
            match host {
                Some(_) => for origin in area.origins() {
                    if Url::parse(&origin).is_some_and(|url| Some(url.host.as_str()) == host) { area.clear_origin(&origin); }
                },
                None => area.clear_all(),
            }
        }
        db_saved.and(caches_saved).and(local_saved).and(permissions)
    }

    /// The main window owns the session and the crash marker.
    pub(crate) fn is_main_window(&self) -> bool {
        !self.options.private && !self.options.new_window
    }

    // ------------------------------------------------------------ geometry

    pub(crate) fn window_size(&self) -> PhysicalSize<u32> {
        #[cfg(target_os = "android")]
        if self.window.is_some() {
            let (l, t, r, b) = self.android_window().rect;
            return PhysicalSize::new((r - l) as u32, (b - t) as u32);
        }
        touch::native_size(self.window.as_ref().map(|w| w.inner_size()).unwrap_or(self.windowless_size).into()).into()
    }

    /// UI scale (device pixels per logical pixel).
    pub(crate) fn ui_scale(&self) -> f32 {
        self.window.as_ref().map(|w| w.scale_factor() as f32).unwrap_or(1.0).max(0.5)
    }

    pub(crate) fn chrome(&self) -> chrome::Chrome {
        let size = self.window_size();
        chrome::Chrome {
            s: self.ui_scale(),
            width: size.width.max(1) as f32,
            height: size.height.max(1) as f32,
            find_open: self.tabs.get(self.active).map(|t| t.find.open).unwrap_or(false),
            fullscreen: self.fullscreen || self.page_fullscreen,
            devtools_open: self.devtools_open,
            bookmarks_bar: self.settings.show_bookmarks_bar,
            prompt_open: self.save_prompt.is_some(),
            consent_icon: self.tabs.get(self.active).map(|t| t.consent.is_some()).unwrap_or(false),
            mobile: cfg!(target_os = "android") || self.force_mobile,
        }
    }

    pub(crate) fn pinned_flags(&self) -> Vec<bool> {
        self.tabs.iter().map(|t| t.pinned).collect()
    }

    /// Device pixels per CSS pixel for the active tab.
    /// Device px of the viewport the last frame does not paint (scroll stats).
    fn missing_page_px(&self) -> f32 {
        let Some(tab) = self.tabs.get(self.active) else { return 0.0 };
        let Some(frame) = tab.frame.as_ref() else { return 0.0 };
        frame.missing_px(self.css_viewport().height, tab.scroll.1, self.page_scale())
    }

    /// Share of the viewport's area the last frame does not paint (scroll stats).
    fn missing_page_share(&self) -> (f32, f32) {
        let Some(tab) = self.tabs.get(self.active) else { return (0.0, 0.0) };
        let Some(frame) = tab.frame.as_ref() else { return (0.0, 0.0) };
        frame.missing_share(self.css_viewport().height, tab.scroll.1, self.page_scale())
    }

    pub(crate) fn page_scale(&self) -> f32 {
        let Some(tab) = self.tabs.get(self.active) else { return self.ui_scale() };
        let scale = self.ui_scale() * tab.zoom;
        if !self.viewport_meta { return scale; }
        if tab.state.wide_viewport { return self.view_for(self.active).scale; }
        scale * content::layout_zoom_at(tab.layout_zoom(), scale)
    }

    /// CSS viewport of the active tab.
    pub(crate) fn css_viewport(&self) -> Viewport {
        self.view_for(self.active).viewport
    }

    /// Page area size and scale of a tab.
    pub(crate) fn view_for(&self, idx: usize) -> ViewSize {
        let area = self.chrome().page_area();
        let zoom = self.tabs.get(idx).map(|t| t.zoom).unwrap_or(1.0);
        let view = ViewSize::new(area.w.max(1.0) as u32, area.h.max(1.0) as u32, self.ui_scale() * zoom);
        let view = match self.screen_pixels() {
            Some((w, h)) => view.with_screen(w, h),
            None => view,
        };
        if !self.viewport_meta {
            return view;
        }
        if self.tabs.get(idx).is_some_and(|tab| tab.state.wide_viewport) {
            return view.with_wide_viewport();
        }
        view.with_viewport_meta(self.tabs.get(idx).map_or(1.0, Tab::layout_zoom))
    }

    /// The whole display in device pixels: the full Android window
    /// (system bars included), or the monitor on desktop.
    fn screen_pixels(&self) -> Option<(u32, u32)> {
        #[cfg(target_os = "android")]
        if self.window.is_some() {
            let full = self.android_window().full;
            return (full.width > 0 && full.height > 0).then_some((full.width, full.height));
        }
        let size = self.window.as_ref()?.current_monitor()?.size();
        (size.width > 0 && size.height > 0).then_some((size.width, size.height))
    }

    /// Tell a tab's content thread about its view size when it changed.
    pub(crate) fn sync_view(&mut self, idx: usize) {
        #[cfg(target_os = "android")]
        if self.hidden && self.window.is_none() { return; }
        let view = self.view_for(idx);
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        if tab.view != Some(view) {
            if idx == self.active { self.scrollbar_drag = None; }
            #[cfg(target_os = "android")]
            let reveal = tab.view.filter(|_| idx == self.active && self.ui_focus == UiFocus::Page && !tab.state.scroll_lock_y)
                .and_then(|old| {
                    let hit_y = tab.embeds.editor_y(tab.scroll)?;
                    let y = content::embedded_keyboard_scroll(old, view, tab.scroll.1, hit_y)?;
                    Some((tab.scroll.0, y))
                });
            let before = tab.view.replace(view);
            if before.is_some_and(|old| old.viewport.width != view.viewport.width || old.viewport_meta != view.viewport_meta) {
                tab.double_tapped = None;
                tab.double_tap_scale = None;
                if idx == self.active && self.zoom_anim.is_some() {
                    self.zoom_anim = None;
                    tab.pinching = false;
                    let visual::Visual { scale, x, y } = tab.visual;
                    tab.send(ToContent::VisualViewport { scale, x, y, pinching: false });
                }
            }
            tab.send(ToContent::Resize(view));
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            self.with_embeds(idx, |tree, app| tree.sync_scale(app, idx));
            #[cfg(target_os = "android")]
            if let Some((x, y)) = reveal { self.set_scroll(x, y); }
            self.fit_visual(idx, before);
        }
    }

    /// Physical window position → CSS viewport coordinates (if over the page).
    pub(crate) fn to_css(&self, pos: PhysicalPosition<f64>) -> Option<(f32, f32)> {
        let area = self.chrome().page_area();
        let (x, y) = (pos.x as f32, pos.y as f32);
        if !area.contains(x, y) || self.network_prompt.is_some() || self.dialog_covers(x, y) {
            return None;
        }
        let s = self.page_scale();
        let y = y - self.pull_offset_for_press();
        if y < area.y {
            return None; // The gap over a page that comes back from a pull.
        }
        Some(self.visual().to_layout(((x - area.x) / s, (y - area.y) / s)))
    }

    /// CSS coordinates of a window position, clamped into the page area
    /// (drags that leave the page).
    pub(crate) fn to_css_clamped(&self, pos: PhysicalPosition<f64>) -> (f32, f32) {
        let area = self.chrome().page_area();
        let s = self.page_scale();
        let x = (pos.x as f32).clamp(area.x, area.right() - 1.0);
        let y = (pos.y as f32 - self.pull_offset_for_press()).clamp(area.y, area.bottom() - 1.0);
        self.visual().to_layout(((x - area.x) / s, (y - area.y) / s))
    }

    /// Document rect → physical window rect.
    pub(crate) fn doc_to_screen(&self, r: Rect) -> Rect {
        let area = self.picture_area();
        let s = self.page_scale();
        let scroll = self.tabs.get(self.active).map(|t| t.scroll).unwrap_or((0.0, 0.0));
        let visual = self.visual();
        let (x, y) = visual.to_screen((r.x - scroll.0, r.y - scroll.1));
        let zoomed = s * visual.scale;
        Rect::new(area.x + x * s, area.y + y * s, r.w * zoomed, r.h * zoomed)
    }

    pub(crate) fn tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub(crate) fn tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    /// Send a message to the active tab's content thread.
    pub(crate) fn send_active(&self, msg: ToContent) {
        if let Some(t) = self.tab() {
            t.send(msg);
        }
    }

    pub(crate) fn tab_index(&self, tab_id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == tab_id)
    }

    pub(crate) fn request_redraw(&self) {
        self.other_redraw.set(true);
        self.ask_for_redraw();
    }

    fn ask_for_redraw(&self) {
        self.real_redraw.set(true);
        // Android: a parked redraw runs when the present thread returns a
        // canvas buffer. Asking again before that would spin the loop.
        #[cfg(target_os = "android")]
        if self.presenter.parked() {
            return;
        }
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    pub(crate) fn set_status(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        // The mobile layout has no status bar: show the message as a toast.
        if self.chrome().mobile && !msg.is_empty() {
            // One status toast at a time: the new message replaces the old.
            if let Some(old) = self.status.as_ref().map(|(m, _)| m.clone()) {
                self.toasts.retain(|(t, _)| *t != old && *t != msg);
            }
            self.push_toast(msg.clone());
        }
        self.status = Some((msg, Instant::now()));
        self.request_redraw();
    }

    // ------------------------------------------------------------- settings

    fn private_mobile(&self) -> bool {
        self.options.private && (cfg!(target_os = "android") || self.force_mobile)
    }

    pub(crate) fn download_dir(&self) -> PathBuf {
        if self.private_mobile() {
            return self.profile.dir.join("downloads");
        }
        let d = self.settings.download_dir.trim();
        if d.is_empty() {
            self.profile.downloads_dir()
        } else {
            let p = PathBuf::from(d);
            let _ = std::fs::create_dir_all(&p);
            p
        }
    }

    /// On Android the folder of the app is out of the user's reach.
    fn hands_files_over(&self) -> bool {
        #[cfg(test)]
        if self.public_folder_test.is_some() { return true; }
        cfg!(target_os = "android")
    }

    /// Move a file the browser wrote to the Downloads folder of the phone, and
    /// say where it is.
    fn hand_over_file(&mut self, file: PathBuf) {
        let name = file.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let said = move |file: &std::path::Path, saved: Result<String, String>| {
            let _ = std::fs::remove_file(file);
            match saved {
                Ok(place) => format!("Saved {name} to {place}"),
                Err(e) => format!("Export failed: {e}"),
            }
        };
        #[cfg(test)]
        if let Some(dir) = &self.public_folder_test {
            let to = dir.join(file.file_name().unwrap());
            let saved = std::fs::copy(&file, &to).map(|_| dir.display().to_string()).map_err(|e| e.to_string());
            let said = said(&file, saved);
            self.set_status(said);
            return;
        }
        #[cfg(target_os = "android")]
        {
            let Some(proxy) = self.proxy.clone() else { return };
            let (id, private) = (self.next_download_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst), self.options.private);
            // (Android 8 and 9 ask the user first; the copy waits for the answer.)
            android::prepare_downloads(private);
            std::thread::spawn(move || {
                let name = file.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                let said = said(&file, android::publish_download(id, &file, &name, private).map(|p| p.location));
                let _ = proxy.send_event(UserEvent::Task(Box::new(move |app: &mut App| app.set_status(said))));
            });
        }
        #[cfg(not(target_os = "android"))]
        let _ = said;
    }

    pub(crate) fn download_prefs(&self) -> DownloadPrefs {
        let ask = self.private_mobile() || (self.settings.ask_download && !cfg!(target_os = "android"));
        DownloadPrefs { dir: self.download_dir(), ask, next_id: self.next_download_id.clone() }
    }

    pub(crate) fn content_settings(&self) -> ContentSettings {
        ContentSettings {
            javascript: self.settings.javascript,
            images: self.settings.images,
            block_trackers: self.settings.block_trackers,
            adblock_allowed: self.adblock_sites.sites.clone(),
            autoplay_allowed: self.autoplay_sites.sites.clone(),
            overlays: self.overlay_keep.told(),
            accept_language: self.settings.accept_language.clone(),
            download_dir: self.download_dir(),
            ask_download: self.private_mobile() || self.settings.ask_download,
            consent: ConsentPolicy { mode: self.settings.cookie_consent, sites: self.autocookies.sites.clone() },
            tiles: self.settings.tiled_rendering,
            dark: self.dark,
        }
    }

    /// Push the settings into the template engine (inherited by new
    /// content threads) and the shared cookie jar.
    fn apply_engine_settings(&mut self) {
        self.engine.scripting = self.settings.javascript;
        self.engine.loader.load_scripts = self.settings.javascript;
        self.engine.loader.load_images = self.settings.images;
        self.engine.loader.fetcher.block_trackers = self.settings.block_trackers;
        if self.settings.block_trackers {
            rabbithole_engine::net::blocker::preload();
        }
        self.engine.loader.fetcher.accept_language = self.settings.accept_language.clone();
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        self.refresh_embedded_cookies();
        if let Ok(mut jar) = self.cookies.lock() {
            jar.block_third_party = self.settings.block_third_party_cookies;
        }
    }

    fn broadcast_settings(&self) {
        let s = self.content_settings();
        for t in &self.tabs {
            t.send(ToContent::Settings(s.clone()));
        }
    }

    /// Choose light or dark chrome (and internal pages).
    pub(crate) fn apply_theme(&mut self) {
        let dark = match self.settings.theme {
            ThemeChoice::System => self.os_dark,
            ThemeChoice::Light => false,
            ThemeChoice::Dark => true,
        };
        self.dark = dark;
        chrome::set_dark(dark);
        pages::set_dark(dark);
        #[cfg(target_os = "android")]
        {
            let p = chrome::pal();
            let private = self.options.private;
            android::set_light_system_bars(!private && !dark, if private { p.private_bg } else { p.chrome_bg });
        }
        if let Some(w) = &self.window {
            w.set_theme(Some(if dark { winit::window::Theme::Dark } else { winit::window::Theme::Light }));
        }
        self.request_redraw();
    }

    /// The system went to its light or dark mode.
    pub(crate) fn set_os_dark(&mut self, dark: bool) {
        if std::mem::replace(&mut self.os_dark, dark) != dark && self.settings.theme == ThemeChoice::System {
            self.change_setting("theme", "system");
        }
    }

    /// The menu's entry for the theme.
    pub(crate) fn cycle_theme(&mut self) {
        let next = self.settings.theme.next();
        self.change_setting("theme", next.id());
        self.set_status(format!("Theme: {}", next.name()));
    }

    /// Change one setting (settings page, menus); returns false for an
    /// invalid value.
    pub(crate) fn change_setting(&mut self, key: &str, value: &str) -> bool {
        if self.private_mobile() && matches!(key, "download_dir" | "ask_download") {
            return false;
        }
        if !self.settings.set(key, value) {
            return false;
        }
        if !self.options.private {
            self.settings.save(&self.profile.settings_path());
        }
        self.apply_engine_settings();
        if key == "theme" {
            self.apply_theme();
        }
        rabbithole_engine::tiles::set_setting(self.settings.tiled_rendering);
        gpu::set_setting(self.settings.gpu_compositing);
        self.broadcast_settings();
        match key {
            "theme" => {
                // Re-render open internal pages in the new colours.
                for i in 0..self.tabs.len() {
                    let about = self.tabs[i].current_url.clone().filter(|u| u.scheme == "about" && u.path != "home" && u.path != "text");
                    if let Some(u) = about {
                        self.show_about_page(i, &u, false);
                    }
                }
            }
            "show_bookmarks_bar" => {
                let i = self.active;
                self.sync_view(i);
            }
            "performance_overlay" => self.apply_perf_overlay(),
            _ => {}
        }
        self.request_redraw();
        true
    }

    // ------------------------------------------------------- content threads

    /// Start a content thread for a tab.
    fn spawn_content(&mut self, tab_id: u64, view: ViewSize) -> ContentHandle {
        let site = self.site_for_new_tab(tab_id, None, None, true);
        self.spawn_context_content(tab_id, view, None, site).expect("normal context reservation")
    }

    /// The site key a new tab's renderer is started for (site process model;
    /// None otherwise). `hint`: the page the tab is about to show, none means
    /// a page of the browser's own. A popup starts with the site inherited
    /// at reservation, even if its opener has since moved to another site.
    /// `evict`: a full pool may discard a background tab to make room.
    fn site_for_new_tab(&mut self, tab_id: u64, reserved: Option<u64>, hint: Option<&Url>, evict: bool) -> Option<String> {
        if !sites::active() {
            return None;
        }
        if let Some(id) = reserved {
            let origin = self.browsing_contexts.info(id).and_then(|info| Url::parse_absolute(&info.origin));
            if let Some(origin) = origin.filter(Url::is_http) {
                return Some(sites::key_for_url(&origin));
            }
            let (opener, epoch) = self.browsing_contexts.creator(id)?;
            return self.tab_index(opener).and_then(|i| self.tabs[i].content.as_ref())
                .filter(|content| content.epoch == epoch).and_then(ContentHandle::site).map(str::to_string);
        }
        // A tab which cannot yet be admitted starts with the browser's
        // internal binding. The navigation is checked before any send.
        let key = hint.map(sites::key_for_url).unwrap_or_else(|| sites::INTERNAL.to_string());
        if sites::can_start(tab_id, self.next_epoch, Some(&key)) || (evict && self.make_room(tab_id, &key)) {
            return Some(key);
        }
        // Make room for the internal binding too before refusing it.
        if evict && key != sites::INTERNAL && !sites::can_start(tab_id, self.next_epoch, Some(sites::INTERNAL)) {
            let _ = self.make_room(tab_id, sites::INTERNAL);
        }
        Some(sites::INTERNAL.to_string())
    }

    /// `site`: the process key (`site_for_new_tab`, or the one a swap needs).
    fn spawn_context_content(&mut self, tab_id: u64, view: ViewSize, reserved: Option<u64>, site: Option<String>) -> Option<ContentHandle> {
        let epoch = self.next_epoch;
        self.next_epoch += 1;
        let binding = match reserved {
            Some(id) => self.browsing_contexts.popup_binding_in(id, tab_id, epoch, site.as_deref())?,
            None => self.browsing_contexts.reserve_tab_in(tab_id, epoch, site.as_deref()),
        };
        let mut config = self.content_config(tab_id, view, Some(binding), site);
        let network = self.network_for_tab(tab_id, epoch);
        let parent = match reserved {
            // The new tab's initial about:blank inherits from its creator,
            // including when noopener hid the opener from script.
            Some(id) => self.browsing_contexts.creator(id).and_then(|(opener, owner)| {
                let origin = self.browsing_contexts.info(id)?.origin;
                self.document_network(opener, owner, &Initiator::page(&origin)?)
            }),
            None => self.tabs.iter().find(|t| t.id == tab_id)
                .and_then(|t| t.content.as_ref()).and_then(|h| h.local_network.as_ref()),
        };
        if let Some(parent) = parent {
            network.inherit(parent);
        }
        config.loader.fetcher.local_network = Some(network);
        Some(ContentHandle::spawn(tab_id, epoch, config, self.sink.clone()))
    }

    /// What a renderer is told to start tab `tab_id` with.
    fn content_config(&self, tab_id: u64, view: ViewSize, window_context: Option<browsing_context::WindowBinding>, site: Option<String>) -> ContentConfig {
        ContentConfig {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            embedding: None,
            window_context,
            loader: self.engine.loader.clone(),
            settings: self.content_settings(),
            local_storage: self.engine.local_storage.clone(),
            session_storage: self.browsing_contexts.session(tab_id),
            indexed_db: self.engine.indexed_db.clone(),
            cache_storage: self.engine.service_workers.cache_storage(),
            next_download_id: self.next_download_id.clone(),
            view,
            system_fonts: true,
            console_to_stderr: self.engine.console_to_stderr,
            download: None,
            site,
        }
    }

    /// Retire the document only after a replacement has been admitted, or
    /// when intentionally dropping its renderer. Browser history and any
    /// pending redirect chain survive, but the new worker has no document
    /// to paint, receive a pointer release or traverse in place.
    fn replace_renderer(&mut self, idx: usize, replacement: Option<(ContentHandle, ViewSize)>) {
        if idx == self.active { self.dismiss_network_prompt(); }
        let tab = &mut self.tabs[idx];
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        { tab.early = None; }
        tab.leaving = None;
        tab.keep_view();
        tab.drop_picture();
        tab.reset_page_state();
        // (The next process answers for another page, maybe of another site.)
        tab.overlays.new_document();
        tab.document = 0;
        tab.history_docs.clear();
        tab.consent = None;
        tab.inspector.network.clear();
        tab.inspector.network_selected = None;
        tab.inspector.network_scroll = 0;
        tab.load_phase = None;
        tab.hang_dismissed = None;
        tab.generated_docs = 0;
        tab.discarded = replacement.is_none();
        if let Some((handle, view)) = replacement {
            tab.content = Some(handle);
            tab.view = Some(view);
            tab.title.clear();
            tab.send(ToContent::SetActive(idx == self.active));
        } else {
            tab.content = None;
            tab.view = None;
            tab.loading = None;
            tab.load_started = None;
        }
        if idx == self.active {
            if self.mouse_down.as_ref().is_some_and(|press| press.on_page) {
                self.mouse_down = None;
            }
            self.last_click = None;
            self.pending_search = false;
            self.context_menu = None;
            self.dropdown = None;
            self.scroll_anim = None;
            self.scrollbar_drag = None;
            self.fullscreen_exit_sent = None;
            if self.page_fullscreen { self.sync_page_fullscreen(); }
            self.toolbar_cache.invalidate();
            self.update_title();
            self.apply_cursor();
        }
        self.request_redraw();
    }

    /// Replace a tab's content thread (it stopped responding): the old
    /// thread is abandoned and exits when its task ends.
    pub(crate) fn restart_content(&mut self, idx: usize, reason: &str) {
        let Some(tab) = self.tabs.get(idx) else { return };
        let pending_url = if tab.nav_not_replayable { None } else { tab.loading.as_ref() };
        let url = tab.current_url.as_ref().or(pending_url).cloned().unwrap_or_else(about_url);
        let tab_id = tab.id;
        let view = self.view_for(idx);
        let mut handle = self.spawn_content(tab_id, view);
        handle.recovery_url = Some(url.clone());
        let active = idx == self.active;
        self.replace_renderer(idx, Some((handle, view)));
        let tab = &mut self.tabs[idx];
        tab.loading = None;
        tab.load_started = None;
        tab.restore_scroll = None;
        tab.restore_visual = None;
        let html = pages::error_page(&url.to_string(), reason);
        tab.generated_docs = 1;
        tab.redirect_swapped = false;
        // (The entry it was going to is not where the error is shown.)
        tab.forget_traversal();
        tab.keep_source = tab.history.get(tab.index) == Some(&url);
        tab.send(ToContent::LoadHtml { html, url, push_history: false });
        if active {
            self.set_status(reason);
        }
    }

    // ---------------------------------------------------------------- tabs

    fn first_unpinned(&self) -> usize {
        self.tabs.iter().take_while(|t| t.pinned).count()
    }

    /// Create a tab at `insert_at` with a content thread (not navigated), for a tab about to show `hint`: with site processes its
    /// renderer starts for that page's site, so loading it needs no swap.
    fn insert_tab_for(&mut self, insert_at: usize, hint: Option<&Url>) -> usize {
        self.insert_context_tab(insert_at, None, hint).expect("normal tab reservation")
    }

    fn insert_context_tab(&mut self, insert_at: usize, context: Option<u64>, hint: Option<&Url>) -> Option<usize> {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut tab = Tab::new(id);
        tab.presses = self.browsing_contexts.presses(id);
        let insert_at = insert_at.min(self.tabs.len());
        // Background tabs load for the active tab's view size.
        let view = self.view_for(self.active.min(self.tabs.len().saturating_sub(1)));
        let site = self.site_for_new_tab(id, context, hint, true);
        tab.content = Some(self.spawn_context_content(id, view, context, site)?);
        tab.initial_blank = context.is_some();
        tab.view = Some(view);
        self.tabs.insert(insert_at, tab);
        if insert_at <= self.active && self.tabs.len() > 1 {
            self.active += 1;
        }
        self.session_dirty = true;
        Some(insert_at)
    }

    fn open_context_tab(&mut self, context: u64) {
        self.browsing_contexts.creation_consumed(context);
        if self.browsing_contexts.info(context).is_none_or(|info| info.closed) { return; }
        let creator = self.browsing_contexts.creator_tab(context).and_then(|id| self.tab_index(id));
        let front = creator == Some(self.active) && self.browsing_contexts.front(context);
        let opener = creator.map(|index| self.tabs[index].id);
        let at = creator.unwrap_or(self.active) + 1;
        if let Some(index) = self.insert_context_tab(at.max(self.first_unpinned()), Some(context), None) {
            self.tabs[index].for_link = true;
            self.tabs[index].led = self.browsing_contexts.press_at(context);
            if front {
                self.bring_to_front(index, opener);
                if let Some(window) = &self.window { window.focus_window(); }
            } else {
                self.toast_new_tab();
            }
        }
    }

    fn context_tab(&self, context: u64) -> Option<usize> {
        let (tab, epoch) = self.browsing_contexts.owner(context)?;
        let index = self.tab_index(tab)?;
        self.tabs[index].content.as_ref().filter(|handle| handle.epoch == epoch && handle.context_id() == Some(context)).map(|_| index)
    }

    /// Open a new tab (optionally in the background) and navigate it.
    /// Tabs opened from the page go right after the active tab; new empty
    /// tabs at the end.
    pub(crate) fn new_tab(&mut self, url: Option<&str>, background: bool) -> usize {
        let after_active = if self.tabs.is_empty() { 0 } else { self.active + 1 };
        let at = if url.is_none() { self.tabs.len() } else { after_active.max(self.first_unpinned()) };
        let target = url.unwrap_or("about:home").to_string();
        let insert_at = self.insert_tab_for(at, Url::parse(&target).as_ref());
        if !background || self.tabs.len() == 1 {
            self.activate_tab(insert_at);
        }
        self.navigate_tab(insert_at, &target, true);
        if !background && !self.keys_held {
            self.focus_url_field();
            if target != "about:home" {
                self.ui_focus = UiFocus::Page;
                self.url_field.clear_selection();
            }
        }
        insert_at
    }

    /// Open what a page asked for in a tab after `from`, keeping who asked:
    /// in the background, unless `front`.
    fn open_link_tab(&mut self, from: usize, request: Request, front: bool) {
        let at = if self.tabs.is_empty() { 0 } else { from + 1 };
        let opener = self.tabs.get(from).map(|tab| tab.id);
        let source = self.tabs.get(from).and_then(|t| t.content.as_ref()).and_then(|h| h.local_network.clone());
        let insert_at = self.insert_tab_for(at.max(self.first_unpinned()), Some(&request.url));
        if let (Some(parent), Some(child)) = (source, self.tabs[insert_at].content.as_ref().and_then(|h| h.local_network.as_ref())) {
            child.inherit(&parent);
        }
        if front {
            self.bring_to_front(insert_at, opener);
        } else if self.tabs.len() == 1 {
            self.activate_tab(insert_at);
        }
        self.tabs[insert_at].for_link = true;
        self.tabs[insert_at].led = Some(Instant::now());
        self.navigate_request(insert_at, request, true);
    }

    /// Open the tab the page of tab `from`, or a frame in it, asked for.
    fn open_page_tab(&mut self, from: usize, request: Request) {
        if app_links::taken(&request.url) { return self.app_link(from, request, app_links::By::Tab); }
        let Some(press) = self.tabs.get(from).and_then(|tab| tab.presses.take(popup::LINK_ACTIVATION)) else {
            let mut blocked = popup::Blocked::default();
            blocked.add(1, Some(request));
            return self.popup_blocked(from, blocked);
        };
        let front = !press.background && press.at.elapsed() < tab::ACTIVATION && from == self.active;
        self.open_link_tab(from, request, front);
        if !front {
            self.toast_new_tab();
        }
    }

    /// May the page of tab `from` bring another tab to the front? Only the
    /// tab on screen may, once per press, and not when the press asked for
    /// the background.
    fn may_take_front(&self, from: usize) -> bool {
        self.tabs.get(from).and_then(|tab| tab.presses.take(tab::ACTIVATION)).is_some_and(|press| !press.background) && from == self.active
    }

    /// Show tab `idx`, which the page of tab `opener` just opened.
    fn bring_to_front(&mut self, idx: usize, opener: Option<u64>) {
        self.tabs[idx].return_to = opener;
        self.activate_tab(idx);
    }

    pub(crate) fn activate_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        let hold = !self.by_hand && self.on_login() && (self.keys_held || idx != self.active);
        self.scrollbar_drag = None;
        if idx != self.active {
            self.dismiss_network_prompt();
            if let Some(old) = self.tabs.get_mut(self.active) {
                old.send(ToContent::SetActive(false));
                old.last_used = tab::next_use_stamp();
                old.turn_away();
                self.rest_tab(self.active);
            }
            self.scroll_anim = None;
            self.tabs[idx].turn_away();
        }
        self.active = idx;
        // The page starts to paint while its last picture is unpacked.
        let live = !self.tabs[idx].discarded && self.tabs[idx].content.is_some();
        #[cfg(target_os = "android")]
        let visible = !self.in_background;
        #[cfg(not(target_os = "android"))]
        let visible = true;
        if live && visible { self.tabs[idx].send(ToContent::SetActive(true)); }
        self.tabs[idx].unpack_picture();
        self.tabs[idx].last_used = tab::next_use_stamp();
        if let Some(notice) = &mut self.tabs[idx].popup_notice { notice.seen(); }
        self.tabs[idx].overlays.seen();
        crash::event(format_args!("tab switch {idx}"));
        self.wake_tab(idx, true);
        self.note_tab_urls();
        if !live && visible { self.tabs[idx].send(ToContent::SetActive(true)); }
        self.sync_view(idx);
        self.close_popups();
        self.ui_focus = UiFocus::Page;
        self.url_edited = false;
        if hold { self.hold_keys(); } else { self.focus_sign_in(); }
        self.sync_url_field();
        self.update_title();
        self.apply_cursor();
        if self.devtools_open && self.panel == Panel::Elements {
            self.send_active(ToContent::InspectTree);
        }
        self.session_dirty = true;
        self.request_redraw();
    }

    /// Memory held by the UI thread for painted frames and its own canvas.
    fn ui_buffer_bytes(&self) -> (usize, usize) {
        let frames: usize = self.tabs.iter().filter_map(|t| t.frame.as_ref()).map(|f| f.pixel_bytes() + f.layers.iter().map(|l| l.approx_bytes()).sum::<usize>()).sum();
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        let frames: usize = frames + self.tabs.iter().map(|t| t.embeds.bytes()).sum::<usize>();
        (self.canvas.data.capacity() * 4, frames + self.packed_bytes())
    }

    /// One `rh-mem` line per tab plus the process (diagnostics).
    pub(crate) fn log_memory(&self, label: &'static str) {
        let (canvas, frames) = self.ui_buffer_bytes();
        let discarded = self.tabs.iter().filter(|t| t.discarded).count();
        memlog::log_line(&format!("{} tabs={} discarded={discarded} ui_canvas={} ui_frames={}", memlog::process_line(label), self.tabs.len(), memlog::fmt_mb(canvas), memlog::fmt_mb(frames)));
        for t in &self.tabs {
            t.send(ToContent::MemReport(label));
        }
    }

    /// Active tab drops its caches (no discard) and the allocator returns
    /// what it freed.
    pub(crate) fn trim_live_tabs(&mut self) {
        if let Some(t) = self.tabs.get(self.active) {
            t.send(ToContent::TrimMemory);
        }
        memlog::purge_later();
    }

    /// The visible part of a tab, one picture of the page area without the
    /// margins around it. The page paints anew when it is shown again, but its
    /// thread may be busy until then. `scale`: a frame painted for another
    /// one is not kept.
    fn keep_picture_of(&mut self, idx: usize, scale: Option<f32>) {
        // (Android may have taken the window already when it says that the app goes.)
        let gone = self.window_size().width == 0;
        let area = self.painted_area.filter(|_| gone).unwrap_or_else(|| self.chrome().page_area());
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        let Some(frame) = tab.frame.as_ref().filter(|_| !tab.kept && !tab.outlived) else { return };
        let scale = scale.unwrap_or(frame.scale);
        let (w, h) = (area.w as u32, area.h as u32);
        if frame.canvas_size().0 == 0 || w == 0 || h == 0 || (frame.scale - scale).abs() >= 1e-3 { return; }
        let mut canvas = Canvas::new(w, h);
        let at = Rect::new(0.0, 0.0, w as f32, h as f32);
        let _filters = content::cpu_filters::picture(at);
        frame.present(&mut canvas, at, tab.scroll, scale);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        tab.embeds.present(frame, &mut canvas, at, tab.scroll, scale);
        tab.keep_picture(content::Pixels::from_canvas(&mut canvas));
    }

    /// App out of view: the UI's own large buffers go; they are rebuilt on
    /// the next redraw or repaint. `keep_front`: but not what the tab in
    /// front shows (the system has not asked for memory).
    pub(crate) fn drop_ui_buffers(&mut self, keep_front: bool) {
        let keep_front = keep_front && !self.options.private;
        if keep_front { self.keep_picture_of(self.active, Some(self.page_scale())); }
        self.canvas.resize(0, 0);
        self.canvas.data.shrink_to_fit();
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            tab.turn_away();
            tab.kept &= keep_front && i == self.active;
            (tab.packed, tab.rest_at) = (None, None);
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            tab.embeds.drop_rasters();
            // The content thread repaints when the tab is shown again.
            if let Some(f) = tab.frame.as_mut().filter(|_| !tab.kept) { f.canvas = Arc::new(content::Pixels::none()); }
            tab.let_tiles_go();
        }
    }

    /// Give memory back under real pressure: background tabs are discarded,
    /// the active tab drops its caches. With `no_surface` (app in the
    /// background) the UI's own large buffers go too.
    pub(crate) fn release_memory(&mut self, no_surface: bool) {
        // Real pressure only: frames far from the viewport go, reload on return.
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        self.evict_far_frames();
        self.discard_for(TrimResponse::DiscardBackground);
        self.trim_live_tabs();
        if no_surface {
            self.drop_ui_buffers(false);
        }
    }

    /// The app went out of view without memory pressure: caches and UI
    /// buffers only. Background tabs stay live; only a pressure signal
    /// (`trim_response`, onLowMemory, the 30 s heap check) discards them.
    pub(crate) fn release_for_background(&mut self) {
        self.trim_live_tabs();
        self.drop_ui_buffers(true);
    }

    #[cfg(test)]
    fn apply_trim(&mut self, level: i32) {
        self.apply_trim_to(level, self.is_backgrounded());
    }

    /// Act on an `onTrimMemory` level (see `trim_response`).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn apply_trim_to(&mut self, level: i32, hidden: bool) {
        let r = trim_response(level, hidden);
        memlog::log_line(&format!("trim level={level} response={r:?}"));
        self.trim_live_tabs();
        if hidden {
            // (Every hide sends a level that is no sign of pressure.)
            self.drop_ui_buffers(r == TrimResponse::Caches);
        }
        if r != TrimResponse::Caches {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            self.evict_far_frames();
            // TRIM_MEMORY_COMPLETE (80) while hidden: the process is next to
            // be killed, so the active tab goes too. Lower levels (screen
            // off, moved to the background) keep it.
            self.discard_for(r);
        }
    }

    /// Android: the app is out of view: no native window or the activity is stopped.
    pub(crate) fn is_backgrounded(&self) -> bool {
        self.surface.is_none() || self.hidden
    }

    /// The app went out of view (window destroyed or activity stopped;
    /// both may report it, in any order): release memory, save state and
    /// stop counting the session as in use. Idempotent until
    /// `enter_foreground` runs.
    #[cfg(target_os = "android")]
    fn enter_background(&mut self, what: &str) {
        // Started with the screen off, Android sends this before there is a
        // window. Nothing is in view to put away: the session on disk is
        // still to be opened, and an empty one must not take its place.
        if self.in_background || self.window.is_none() {
            return;
        }
        self.in_background = true;
        self.pull = None;
        self.dismiss_network_prompt();
        // No sampler wake-ups while the app is not in view.
        self.apply_perf_overlay();
        crash::event(format_args!("{what}"));
        // "suspended" is a label the IPC codec knows (MemReport).
        self.log_memory("suspended");
        self.send_active(ToContent::SetActive(false));
        // Hiding the app is not memory pressure: keep the other tabs live.
        self.release_for_background();
        self.suspended_at = Some(Instant::now());
        self.save_session();
        if !self.options.private {
            self.history.flush(&self.profile.history_path());
            if let Ok(mut ls) = self.engine.local_storage.lock() {
                let _ = ls.save();
            }
        }
        self.save_zoom();
        self.save_cookies();
        // The last memory figures go to disk, then the session no longer
        // counts as in use (a later kill is a background kill).
        crash_native::persist_events(true);
        crash::mark_running(false);
        if self.is_main_window() && !self.options.private {
            let _ = std::fs::write(self.profile.running_marker(), "background");
        }
    }

    /// Back in view with a window: the counterpart of `enter_background`.
    /// Waits until both the window and the activity are back.
    #[cfg(target_os = "android")]
    fn enter_foreground(&mut self) {
        if !self.in_background || self.hidden || self.surface.is_none() {
            return;
        }
        self.in_background = false;
        self.tabs.iter_mut().for_each(Tab::turn_away);
        self.apply_perf_overlay();
        self.suspended_at = None;
        // A discarded active tab reloads; otherwise it repaints (its
        // caches were dropped when the app went away). The canvas is
        // rebuilt by the next redraw.
        let a = self.active;
        if self.tabs.get(a).is_some_and(|t| t.discarded) {
            self.wake_tab(a, true);
        }
        self.send_active(ToContent::SetActive(true));
        if !self.options.private { crash::mark_running(true); }
        if self.is_main_window() && !self.options.private {
            let _ = std::fs::write(self.profile.running_marker(), std::process::id().to_string());
        }
        self.request_redraw();
    }

    /// Back key or gesture: close the open popup or overlay, else go back
    /// in history, else (Android) send the app to the background.
    pub(crate) fn back_action(&mut self) {
        if self.network_prompt.is_some() { return self.put_off_network_prompt(); }
        let step = back_step(
            self.page_fullscreen,
            self.menu.is_some() || self.context_menu.is_some() || self.dropdown.is_some(),
            self.save_prompt.is_some() || self.sign_in().is_some() || self.app_ask().is_some(),
            self.ui_focus,
            self.tab().is_some_and(|t| t.index > 0),
            // On a desktop the key only goes through the history.
            cfg!(target_os = "android") && self.opener_of(self.active).is_some(),
            self.fullscreen_exit_sent.is_some_and(|t| t.elapsed() < FULLSCREEN_BACK_GRACE),
        );
        nav_event(format_args!("back_action {step:?} index={:?} history={:?}", self.tab().map(|t| t.index), self.tab().map(|t| t.history.len())));
        match step {
            // Back leaves a page's fullscreen first (the page sees
            // `fullscreenchange`, as with `document.exitFullscreen()`); the
            // key does not reach the history.
            BackStep::ExitFullscreen => {
                self.leave_page_fullscreen();
            }
            BackStep::ClosePopups => {
                self.close_popups();
                self.request_redraw();
            }
            BackStep::SavePrompt if self.sign_in().is_some() => self.answer_sign_in(false),
            BackStep::SavePrompt if self.app_ask().is_some() => self.answer_app_ask(false),
            BackStep::SavePrompt => self.answer_save_prompt(false),
            BackStep::CloseFind => self.close_find(),
            BackStep::FocusPage => {
                self.ui_focus = UiFocus::Page;
                self.close_popups();
                self.sync_url_field();
                self.request_redraw();
            }
            BackStep::Ignore => {}
            BackStep::History | BackStep::CloseTab | BackStep::Background if cfg!(target_os = "android") && self.tab().is_some_and(|tab| tab.close_in_page()) => {}
            BackStep::History => self.go_history(-1),
            BackStep::CloseTab => self.close_to_opener(),
            BackStep::Background => {
                #[cfg(target_os = "android")]
                android::move_task_to_back();
            }
        }
    }

    /// In the background the active tab is discarded as well (it reloads
    /// and scrolls back when the app returns).
    pub(crate) fn discard_active_in_background(&mut self, why: &str) {
        let a = self.active;
        if !self.is_backgrounded() || self.tabs.get(a).is_none_or(|t| t.discarded || t.holds_user_work()) {
            return;
        }
        crash::event(format_args!("discard active tab: {why}"));
        memlog::log_line(&format!("discard active tab: {why}"));
        self.discard_tab(a);
        memlog::purge_later();
    }

    /// 30 s after going to the background: discard the active tab when the
    /// process still holds a lot (Android).
    fn check_background_memory(&mut self) {
        let Some(t) = self.suspended_at else { return };
        if !self.is_backgrounded() {
            self.suspended_at = None;
            return;
        }
        if t.elapsed() < BACKGROUND_CHECK {
            return;
        }
        self.suspended_at = None;
        let ram = memlog::total_ram_kb().unwrap_or(4 << 20) as usize * 1024;
        let budget = (150usize << 20).max(ram / 24);
        let (used, _) = memlog::heap_in_use();
        memlog::log_line(&format!("background check heap_used={} budget={}", memlog::fmt_mb(used), memlog::fmt_mb(budget)));
        // Over budget, release what can be rebuilt but keep the active
        // tab: turning the screen off and on must not reload the page the
        // user was reading. Only the system's own last warning (trim
        // COMPLETE, onLowMemory) drops it.
        if used > budget {
            self.release_memory(true);
        }
    }

    pub(crate) fn close_tab(&mut self, idx: usize, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "android")]
        if self.parked.is_some() && self.tabs.len() == 1 && idx == 0 {
            self.close_private_window();
            return;
        }
        if self.close_tab_keep_app(idx) {
            self.shutdown(event_loop);
        }
    }

    /// The tab whose page opened tab `idx` in front of it, while it is open.
    fn opener_of(&self, idx: usize) -> Option<usize> {
        self.tabs.get(idx)?.return_to.and_then(|id| self.tab_index(id))
    }

    /// Close the active tab and show the one whose page opened it.
    pub(crate) fn close_to_opener(&mut self) {
        // With an opener it is not the last tab.
        if self.opener_of(self.active).is_some() {
            self.close_tab_keep_app(self.active);
        }
    }

    /// `close_tab` without the event loop: true when the last tab was closed
    /// and the caller must shut the app down (`ui-session` has no event loop).
    pub(crate) fn close_tab_keep_app(&mut self, idx: usize) -> bool {
        if idx == self.active { self.dismiss_network_prompt(); }
        if idx >= self.tabs.len() {
            return false;
        }
        self.scrollbar_drag = None;
        // (Still held when the next tab is shown.)
        if idx == self.active && !self.by_hand && self.on_login() { self.keys_held = true; }
        let opener = self.opener_of(idx).filter(|_| idx == self.active).map(|at| if at > idx { at - 1 } else { at });
        // Dropping the tab's handle shuts its content thread down.
        let tab = self.tabs.remove(idx);
        self.browsing_contexts.end_session(tab.id);
        self.closed.push(ClosedTab { history: tab.history_strings(), sources: tab.sources.clone(), index: tab.index, pinned: tab.pinned, title: tab.title.clone(), position: idx });
        self.session_dirty = true;
        if self.tabs.is_empty() {
            return true;
        }
        let new_active = if idx < self.active || (idx == self.active && idx >= self.tabs.len()) { self.active.saturating_sub(1) } else { self.active };
        self.active = opener.unwrap_or(new_active).min(self.tabs.len() - 1);
        let a = self.active;
        self.activate_tab(a);
        false
    }

    /// Ctrl+Shift+T: reopen the last closed tab with its history.
    pub(crate) fn reopen_closed_tab(&mut self) {
        let Some(c) = self.closed.pop() else {
            self.set_status("No recently closed tabs");
            return;
        };
        let pos = if c.pinned { c.position.min(self.first_unpinned()) } else { c.position.max(self.first_unpinned()) };
        let hint = c.history.get(c.index.min(c.history.len().saturating_sub(1))).and_then(|u| Url::parse(u));
        let idx = self.insert_tab_for(pos, hint.as_ref());
        self.restore_tab_state(idx, &SessionTab { history: c.history, sources: c.sources, index: c.index, pinned: c.pinned, title: c.title });
        self.activate_tab(idx);
    }

    /// Give a fresh tab a saved back/forward list and load its entry.
    fn restore_tab_state(&mut self, idx: usize, st: &SessionTab) {
        self.restore_tab_state_opt(idx, st, true);
    }

    /// `load` false: keep the tab discarded (no content thread, nothing
    /// loads) until it is activated.
    fn restore_tab_state_opt(&mut self, idx: usize, st: &SessionTab, load: bool) {
        let (history, sources): (Vec<Url>, Vec<EntrySource>) = st.history.iter().enumerate()
            .filter_map(|(i, u)| Some((Url::parse(u)?, st.sources.get(i).cloned().unwrap_or_default())))
            .unzip();
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        tab.pinned = st.pinned;
        if !st.title.is_empty() {
            tab.title = st.title.clone();
        }
        let index = st.index.min(history.len().saturating_sub(1));
        let url = history.get(index).map(|u| u.to_string()).unwrap_or_else(|| "about:home".into());
        tab.history = history;
        tab.sources = sources;
        tab.index = index;
        if !load {
            tab.discarded = true;
            tab.current_url = tab.history.get(index).cloned();
            self.session_dirty = true;
            return;
        }
        self.navigate_entry(idx, &url, false);
    }

    /// A discarded tab for restoring a session: no content thread.
    fn insert_discarded_tab(&mut self, insert_at: usize) -> usize {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut tab = Tab::new(id);
        tab.presses = self.browsing_contexts.presses(id);
        tab.discarded = true;
        let insert_at = insert_at.min(self.tabs.len());
        self.tabs.insert(insert_at, tab);
        if insert_at <= self.active && self.tabs.len() > 1 {
            self.active += 1;
        }
        self.session_dirty = true;
        insert_at
    }

    /// Give a discarded tab its content thread back. With `load`, it also
    /// loads its current history entry.
    pub(crate) fn wake_tab(&mut self, idx: usize, load: bool) {
        let Some(tab) = self.tabs.get(idx) else { return };
        if !tab.discarded || (load && tab.isolation_notice.is_some()) {
            return;
        }
        let id = tab.id;
        let view = self.view_for(idx);
        let hint = tab.history.get(tab.index).or(tab.current_url.as_ref()).cloned();
        // A tab stopped by a native isolation notice retries its own address.
        #[cfg(target_os = "android")]
        let hint = if tab.isolation_notice.is_some() { tab.current_url.clone() } else { hint };
        let site = self.site_for_new_tab(id, None, hint.as_ref(), idx == self.active);
        let Some(handle) = self.spawn_context_content(id, view, None, site) else { return };
        let tab = &mut self.tabs[idx];
        tab.discarded = false;
        tab.isolation_notice = None;
        #[cfg(target_os = "android")]
        { tab.embeds = Default::default(); }
        tab.content = Some(handle);
        tab.view = Some(view);
        tab.send(ToContent::SetActive(idx == self.active));
        if load {
            let url = hint.map(|u| u.to_string()).unwrap_or_else(|| "about:home".into());
            let (restore, visual) = (tab.restore_scroll.take(), tab.restore_visual.take());
            tab.forms.show_again(tab.index);
            self.navigate_entry(idx, &url, false);
            (self.tabs[idx].restore_scroll, self.tabs[idx].restore_visual) = (restore, visual);
        }
    }

    /// Free a tab's page, script heap and frame; it reloads its current
    /// history entry when it is shown again.
    pub(crate) fn discard_tab(&mut self, idx: usize) {
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        if tab.discarded || tab.history.is_empty() {
            return;
        }
        crash::event(format_args!("tab discarded {idx}"));
        memlog::log_line(&format!("discard tab {idx} active={}", idx == self.active));
        // Remember where the page was. The tab has no document now, so its
        // scroll is zero (a stale non-zero value would look like a manual
        // scroll and cancel the restore when the page reloads). A discard
        // before an earlier restore finished keeps that restore.
        tab.keep_view();
        let at = std::mem::take(&mut tab.scroll);
        tab.restore_scroll = Some(at).filter(|s| *s != (0.0, 0.0)).or(tab.restore_scroll);
        tab.restores_entry = false;
        if tab.current_url.is_none() {
            tab.current_url = tab.history.get(tab.index).cloned();
        }
        self.replace_renderer(idx, None);
    }

    /// Pin or unpin a tab (pinned tabs move to the front group).
    pub(crate) fn toggle_pin(&mut self, idx: usize) {
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        tab.pinned = !tab.pinned;
        let pinned = tab.pinned;
        // Pinning: last pinned slot; unpinning: first unpinned slot.
        let n_pinned = self.tabs.iter().enumerate().filter(|(i, t)| *i != idx && t.pinned).count();
        let _ = pinned;
        let to = n_pinned.min(self.tabs.len() - 1);
        self.active = tabstrip::move_item(&mut self.tabs, idx, to, self.active);
        self.session_dirty = true;
        self.request_redraw();
    }

    pub(crate) fn duplicate_tab(&mut self, idx: usize) {
        let Some(t) = self.tabs.get(idx) else { return };
        let st = SessionTab { history: t.history_strings(), sources: t.sources.clone(), index: t.index, pinned: false, title: t.title.clone() };
        let at = (idx + 1).max(self.first_unpinned());
        let hint = t.history.get(t.index).cloned();
        let source = self.browsing_contexts.session(t.id);
        let new = self.insert_tab_for(at, hint.as_ref());
        // A duplicate starts with a copy of the session it was made from,
        // before its document runs.
        let copy = source.lock().map(|area| area.copy_all()).unwrap_or_default();
        if let Ok(mut area) = self.browsing_contexts.session(self.tabs[new].id).lock() {
            *area = copy;
        }
        self.restore_tab_state(new, &st);
        self.activate_tab(new);
    }

    /// Close every tab except `keep` and pinned ones.
    pub(crate) fn close_other_tabs(&mut self, keep: usize, only_right: bool, event_loop: &ActiveEventLoop) {
        let Some(keep_id) = self.tabs.get(keep).map(|t| t.id) else { return };
        let ids: Vec<u64> = self.tabs.iter().enumerate().filter(|(i, t)| t.id != keep_id && !t.pinned && (!only_right || *i > keep)).map(|(_, t)| t.id).collect();
        for id in ids {
            if let Some(i) = self.tab_index(id) {
                self.close_tab(i, event_loop);
            }
        }
        if let Some(i) = self.tab_index(keep_id) {
            self.activate_tab(i);
        }
    }

    /// Move a tab within the strip (drag and drop).
    pub(crate) fn move_tab(&mut self, from: usize, to: usize) {
        if from == to || from >= self.tabs.len() || to >= self.tabs.len() || self.tabs[from].pinned != self.tabs[to].pinned {
            return;
        }
        self.active = tabstrip::move_item(&mut self.tabs, from, to, self.active);
        self.session_dirty = true;
        self.request_redraw();
    }

    #[cfg(target_os = "android")]
    pub(crate) fn open_window(&mut self, url: Option<&str>, private: bool, _from_page: Option<Initiator>) {
        if private && url.is_none() && !self.options.private {
            self.request_private_window();
        }
    }

    /// Open a new browser window (a separate process sharing the profile)
    /// or a private window (a throwaway profile).
    #[cfg(not(target_os = "android"))]
    pub(crate) fn open_window(&mut self, url: Option<&str>, private: bool, from_page: Option<Initiator>) {
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(e) => return self.set_status(format!("Could not open a window: {e}")),
        };
        let mut cmd = std::process::Command::new(exe);
        cmd.arg(if private { "--private" } else { "--new-window" });
        if let Some(from) = &from_page {
            cmd.arg(from_page_flag(from, private));
        }
        if let Some(u) = url {
            cmd.arg(u);
        }
        if let Err(e) = cmd.spawn() {
            self.set_status(format!("Could not open a window: {e}"));
        }
    }

    /// Who the page on screen is, for a link of it opened in another window:
    /// its http(s) origin, opaque for anything else.
    pub(crate) fn page_on_screen(&self) -> Initiator {
        let page = self.tabs.get(self.active)
            .filter(|tab| !tab.opaque && !matches!(tab.source_at(tab.index).client, Initiator::Opaque(_)))
            .and_then(|tab| tab.current_url.as_ref())
            .filter(|url| url.is_http())
            .and_then(|url| Url::parse_absolute(&url.origin()));
        page.map_or_else(Initiator::default, |url| Initiator::of(&url))
    }

    pub(crate) fn update_title(&self) {
        if let (Some(w), Some(t)) = (&self.window, self.tab()) {
            let suffix = if self.options.private { "RabbitHole (Private)" } else { "RabbitHole" };
            let title = if t.title.trim().is_empty() || (cfg!(target_os = "android") && self.options.private) { suffix.to_string() } else { format!("{} — {suffix}", t.title.trim()) };
            w.set_title(&title);
        }
    }

    /// Put the active tab's URL in the address bar (unless the user is typing).
    pub(crate) fn sync_url_field(&mut self) {
        if self.ui_focus == UiFocus::Url && self.url_edited {
            return;
        }
        let text = self.tab().map(|t| t.display_url()).unwrap_or_default();
        let text = if text == "about:home" { String::new() } else { text };
        self.url_inline = None;
        if self.ui_focus == UiFocus::Url {
            // Keep the select-all of a just-focused bar across load events.
            self.url_field.replace_keep_select_all(&text);
        } else {
            self.url_field.set_text(&text);
        }
        self.url_edited = false;
    }

    pub(crate) fn focus_url_field(&mut self) {
        self.ui_focus = UiFocus::Url;
        self.url_field.select_all();
        self.url_edited = false;
        self.url_inline = None;
        self.suggestions.clear();
        self.suggestion_sel = None;
        self.request_redraw();
    }

    pub(crate) fn close_popups(&mut self) {
        self.menu = None;
        self.context_menu = None;
        self.dropdown = None;
        self.suggestions.clear();
        self.suggestion_sel = None;
    }

    // ---------------------------------------------------------- navigation

    /// Turn typed text into a URL (search fallback with the configured
    /// engine).
    pub(crate) fn resolve_input(&self, input: &str) -> String {
        omnibox::resolve_input(input, self.settings.search_engine, &self.settings.homepage)
    }

    /// Navigate a tab to a URL string (GET) on the user's behalf (typed
    /// address, bookmark, history, reload): a browser-initiated
    /// navigation, so no Referer and no initiator — the page currently
    /// shown must not make it cross-site (`Sec-Fetch-Site: none`, Strict
    /// cookies sent).
    pub(crate) fn navigate_tab(&mut self, idx: usize, url: &str, push_history: bool) {
        let Some(parsed) = Url::parse(url) else {
            self.wake_tab(idx, false);
            let html = pages::error_page(url, "The address could not be understood.");
            self.show_internal(idx, &html, url, push_history);
            return;
        };
        self.end_sign_ins(idx, auth::SignIns::reset);
        self.navigate_request(idx, Request::get(parsed).from_client(Initiator::Browser), push_history);
    }

    /// Navigate a tab with an arbitrary request (form submissions use
    /// POST). Internal schemes are handled here; documents load on the
    /// tab's content thread.
    pub(crate) fn navigate_request(&mut self, idx: usize, mut req: Request, push_history: bool) {
        if idx == self.active { self.dismiss_network_prompt(); }
        if idx >= self.tabs.len() {
            return;
        }
        if req.url.is_http() {
            // The browser keeps a password written in an address: no renderer,
            // history entry or log gets it. And the process is chosen for the
            // address that will really be asked.
            let fetcher = &self.engine.loader.fetcher;
            if let Some(secure) = fetcher.hsts.upgrade(&req.url) { req.url = secure; }
            req.take_login();
        }
        self.wake_tab(idx, false);
        let url = req.url.clone();
        if url.scheme == "rabbithole" {
            // Only a page of the browser gives these (`FromContent::Navigate`),
            // never an address: history, sessions and links may hold what a
            // web page chose.
            self.set_status(BLOCKED_ACTION);
            return;
        }
        if url.scheme == "about" && url.path == "newtab" {
            return self.navigate_tab(idx, "about:home", push_history);
        }
        if url.scheme == "about" && url.path == "reader" {
            self.show_reader_view(idx, &url, push_history, req.client().clone());
            return;
        }
        if url.is_blank_document() && *req.client() != Initiator::Browser {
            // A page's own blank document is not one of the browser's pages: it
            // stays with the page, or has a process for it alone.
            let site = req.client().creator().filter(|from| from.is_http()).map(sites::key_for_url)
                .filter(|site| self.tabs[idx].content.as_ref().and_then(ContentHandle::site) == Some(site.as_str()));
            let html = self.about_html(&url, None);
            self.show_generated(idx, &html, &url.to_string(), push_history, site.as_deref().unwrap_or(sites::OPAQUE));
            return;
        }
        if url.scheme == "about" && url.path != "home" {
            self.show_about_page(idx, &url, push_history);
            return;
        }
        if app_links::taken(&url) {
            let by = if req.navigation_redirect.is_some() { app_links::By::Redirect }
                else if *req.client() == Initiator::Browser { app_links::By::User }
                else { app_links::By::Page };
            return self.app_link(idx, req, by);
        }
        if url.scheme == "mailto" {
            self.set_status(format!("Mail links are not supported: {url}"));
            return;
        }
        if url.scheme == "javascript" {
            self.tabs[idx].send(ToContent::JavascriptUrl(url));
            return;
        }
        crash::event(format_args!("nav start {url}"));
        // (A redirect goes on with the load it belongs to.)
        if req.navigation_redirect.is_none() {
            let tab = &mut self.tabs[idx];
            // A page that goes on by itself does so for the press before.
            let user = *req.client() == Initiator::Browser && !tab.page_asks;
            tab.led = if user { None } else { tab.presses.last(popup::LINK_ACTIVATION).or(tab.led) };
            if user { tab.app_ask = None; }
            tab.by_page = std::mem::take(&mut tab.page_asks);
            tab.asked_for(&url, push_history);
            if push_history { tab.forms.forget_again(); }
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if sites::active() && self.ask_early(idx, &req, push_history) {
            return;
        }
        // Site processes: a document of another site goes to the renderer of
        // that site (the request, body included, is sent after the swap).
        if sites::active() && !self.prepare_site_navigation(idx, &req, push_history) {
            return;
        }
        self.begin_tab_navigation(idx, url, &req.method);
        self.tabs[idx].send(ToContent::Navigate { request: req, push_history });
    }

    fn begin_tab_navigation(&mut self, idx: usize, url: Url, method: &str) {
        self.end_sign_ins(idx, auth::SignIns::close);
        let tab = &mut self.tabs[idx];
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        { tab.early = None; }
        tab.generated_docs = 0;
        tab.redirect_swapped = false;
        tab.keep_source = false;
        tab.nav_not_replayable = !matches!(method, "GET" | "HEAD");
        tab.restore_scroll = None;
        tab.restore_visual = None;
        tab.loading = Some(url.clone());
        tab.load_phase = None;
        tab.load_started = Some(Instant::now());
        tab.find.count = 0;
        tab.inspector.network.clear();
        tab.inspector.network_selected = None;
        tab.inspector.network_scroll = 0;
        if idx == self.active {
            self.scrollbar_drag = None;
            self.ui_focus = self.page_focus();
            self.url_edited = false;
            let address = self.tabs[idx].display_url();
            self.url_field.set_text(&address);
            self.close_popups();
            self.scroll_anim = None;
        }
        self.anim_start = Instant::now();
        self.request_redraw();
    }

    /// Show generated HTML in a tab as if it were loaded from `url`.
    fn show_internal(&mut self, idx: usize, html: &str, url: &str, push_history: bool) {
        self.show_generated(idx, html, url, push_history, sites::INTERNAL)
    }

    /// The same, in the process of `site`.
    fn show_generated(&mut self, idx: usize, html: &str, url: &str, push_history: bool, site: &str) {
        if sites::active() && !self.ensure_process(idx, Some(site.to_string())) {
            return;
        }
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        let parsed = Url::parse(url).unwrap_or_else(about_url);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        { tab.early = None; }
        tab.asked_for(&parsed, push_history);
        tab.by_page = false;
        tab.loading = tab.current_url.is_none().then(|| parsed.clone());
        tab.generated_docs = tab.generated_docs.saturating_add(1);
        self.tabs[idx].send(ToContent::LoadHtml { html: html.to_string(), url: parsed, push_history });
    }

    fn site_data(&self) -> Vec<pages::SiteData> {
        let mut map: std::collections::BTreeMap<String, pages::SiteData> = std::collections::BTreeMap::new();
        if let Ok(jar) = self.cookies.lock() {
            for (host, n) in jar.by_domain() {
                let h = host.trim_start_matches('.').to_string();
                map.entry(h.clone()).or_insert(pages::SiteData { host: h, ..Default::default() }).cookies += n;
            }
        }
        for (host, z) in &self.zoom_levels.levels {
            map.entry(host.clone()).or_insert(pages::SiteData { host: host.clone(), ..Default::default() }).zoom = Some(*z);
        }
        let decided = self.network_permissions.list().into_iter().map(|(origin, space, allowed)| (origin, space, Some(allowed)));
        let silent = self.network_permissions.silent().into_iter().map(|(origin, space)| (origin, space, None));
        for (origin, space, allowed) in decided.chain(silent) {
            let Some(url) = Url::parse_absolute(&origin) else { continue };
            let site = map.entry(url.host.clone()).or_insert_with(|| pages::SiteData { host: url.host, ..Default::default() });
            site.network.push((origin, space, allowed));
        }
        map.into_values().collect()
    }

    /// Generate an internal page.
    pub(crate) fn about_html(&self, url: &Url, notice: Option<&str>) -> String {
        let q = url.query.as_deref();
        match url.path.as_str() {
            "history" => pages::history_page(&self.history, &pages::query_value(q, "q").unwrap_or_default()),
            "bookmarks" => pages::bookmarks_page(&self.bookmarks, pages::query_value(q, "edit").as_deref(), self.settings.show_bookmarks_bar, notice),
            "downloads" => pages::downloads_page(&self.downloads.rows(), &(if cfg!(target_os = "android") { "the public Downloads folder".to_string() } else { self.download_dir().display().to_string() }), self.settings.ask_download),
            "autocookies" => pages::autocookies_page(&self.autocookies, self.settings.cookie_consent, &pages::query_value(q, "q").unwrap_or_default(), notice, self.options.private),
            "settings" | "preferences" => {
                let folder = if self.private_mobile() { String::new() } else { self.profile.downloads_dir().display().to_string() };
                pages::settings_page(&self.settings, &self.site_data(), &folder, notice, self.options.private, &self.adblock_section(), &self.overlay_section())
            }
            "crashes" => pages::crashes_page(&self.crash_reports(), self.options.private),
            "media" => pages::media_page(&rabbithole_engine::script::perf::about_text()),
            "version" | "about" => pages::version_page(self.engine.fonts.face_count(), &self.profile, self.cookies.lock().map(|j| j.len()).unwrap_or(0)),
            "blank" | "" => pages::blank_page(),
            other => pages::error_page(&format!("about:{other}"), "Unknown internal page."),
        }
    }

    /// The reader view `about` names, asked for by `client`. It is extracted
    /// from the page on its content thread.
    fn show_reader_view(&mut self, idx: usize, about: &Url, push_history: bool, client: Initiator) {
        if idx >= self.tabs.len() {
            return;
        }
        let Some(source) = reader_page::source_of(about, &client) else {
            self.set_status("This link requires an explicit selection.");
            return;
        };
        // The reader fetches the source: in the source site's renderer.
        if sites::active() && !self.ensure_process(idx, Some(sites::key_for_url(&source))) {
            self.set_status(site_navigation::Notice::Full.hint());
            return;
        }
        // Extraction runs on the content thread. Until it commits and
        // sends Loading(None), the tab still shows the previous document.
        if self.tabs[idx].content.is_some() {
            self.tabs[idx].load_phase = Some("Loading");
            self.request_redraw();
        }
        // (An answer still on its way is not wanted any more.)
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        { self.tabs[idx].early = None; }
        self.tabs[idx].asked_for(about, push_history);
        self.tabs[idx].send(ToContent::ShowReader { source, push_history, client });
    }

    pub(crate) fn show_about_page(&mut self, idx: usize, url: &Url, push_history: bool) {
        self.show_about_page_with(idx, url, push_history, None)
    }

    fn show_about_page_with(&mut self, idx: usize, url: &Url, push_history: bool, notice: Option<&str>) {
        if url.path == "reader" {
            // Shown again: for whoever asked the first time.
            let shown = self.tabs.get(idx).filter(|tab| tab.current_url.as_ref() == Some(url)).map(|tab| tab.source_at(tab.index).client);
            self.show_reader_view(idx, url, push_history, shown.unwrap_or_default());
            return;
        }
        if url.path == "text" {
            // Built from the page on its content thread.
            if let Some(t) = self.tabs.get_mut(idx) {
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                { t.early = None; }
                t.asked_for(url, push_history);
                t.send(ToContent::ShowText { push_history });
            }
            return;
        }
        let html = self.about_html(url, notice);
        self.show_internal(idx, &html, &url.to_string(), push_history);
    }

    /// `rabbithole://...` links and forms of the internal pages. The caller has
    /// checked that one of them, and not a web page, asked.
    fn handle_internal_action(&mut self, idx: usize, url: &Url) {
        let path = url.path.trim_start_matches('/').to_string();
        let q = url.query.clone();
        let qv = |k: &str| pages::query_value(q.as_deref(), k);
        let raw_q = q.as_deref().map(rabbithole_engine::net::url::percent_decode);
        match url.host.as_str() {
            "download" => {
                let (verb, id) = path.split_once('/').map(|(v, i)| (v.to_string(), i.parse::<u64>().ok())).unwrap_or((path.clone(), None));
                self.download_action(&verb, id);
                self.show_about_page(idx, &about_page("downloads"), false);
            }
            "crash" => {
                self.crash_action(&path, qv("name").as_deref());
                self.show_about_page(idx, &about_page("crashes"), false);
            }
            "history" => {
                let hp = self.profile.history_path();
                match path.as_str() {
                    "clear" => {
                        if !self.options.private { self.history.clear(&hp); }
                        self.forget_hosts(None);
                    }
                    "delete" if !self.options.private => {
                        if let Some(u) = &raw_q {
                            self.history.remove_url(u, &hp);
                        }
                    }
                    "delete-day" if !self.options.private => {
                        if let Some(d) = raw_q.as_deref().and_then(|d| d.parse::<u64>().ok()) {
                            self.history.remove_day(d, &hp);
                        }
                    }
                    _ => {}
                }
                self.show_about_page(idx, &about_page("history"), false);
            }
            "bookmark" => {
                self.refresh_bookmarks();
                let mut notice: Option<String> = None;
                match path.as_str() {
                    "remove" => {
                        if let Some(u) = &raw_q {
                            self.bookmarks.remove(u);
                        }
                    }
                    "up" | "down" => {
                        if let Some(u) = &raw_q {
                            self.bookmarks.move_by(u, if path == "up" { -1 } else { 1 });
                        }
                    }
                    "save" => {
                        if let Some(u) = qv("url") {
                            self.bookmarks.edit(&u, &qv("title").unwrap_or_default(), &qv("folder").unwrap_or_default());
                        }
                    }
                    "export" => {
                        let dir = self.download_dir();
                        if self.private_mobile() { let _ = std::fs::create_dir(&dir); }
                        let target = downloads::unique_path(&dir, "bookmarks.html");
                        notice = Some(match std::fs::write(&target, self.bookmarks.to_netscape_html()) {
                            Ok(()) if self.hands_files_over() => {
                                self.hand_over_file(target);
                                format!("Exporting {} bookmarks to the Downloads folder", self.bookmarks.items.len())
                            }
                            Ok(()) => format!("Exported {} bookmarks to {}", self.bookmarks.items.len(), target.display()),
                            Err(e) => format!("Export failed: {e}"),
                        });
                    }
                    "import" => {
                        let p = qv("path").unwrap_or_default();
                        let p = p.trim().trim_matches('"');
                        let pasted = qv("text").filter(|t| !t.trim().is_empty());
                        let from = if pasted.is_some() { "the text" } else { p };
                        notice = Some(match pasted.map_or_else(|| std::fs::read_to_string(p), Ok) {
                            Ok(html) => {
                                let n = self.bookmarks.merge(Bookmarks::from_text(&html));
                                format!("Imported {n} new bookmarks from {from}")
                            }
                            Err(e) => format!("Could not read “{p}”: {e}"),
                        });
                    }
                    _ => {}
                }
                self.save_bookmarks();
                self.show_about_page_with(idx, &about_page("bookmarks"), false, notice.as_deref());
            }
            "adblock" => {
                let notice = self.adblock_action(&path, raw_q.as_deref());
                self.show_about_page_with(idx, &about_page("settings"), false, notice.as_deref());
            }
            "overlays" => {
                let notice = self.overlay_action(&path, raw_q.as_deref(), qv("path").as_deref(), qv("rules").as_deref());
                self.show_about_page_with(idx, &about_page("settings"), false, notice.as_deref());
                // (The page stays where it is, and its notice is at the top.)
                if let Some(notice) = notice { self.set_status(notice); }
            }
            "settings" => {
                let key = qv("key").unwrap_or_default();
                let value = qv("value").unwrap_or_default();
                let ok = self.change_setting(&key, &value);
                let back = qv("back").unwrap_or_else(|| "settings".into());
                let notice = if ok { None } else { Some(format!("Invalid value for {key}: “{value}”")) };
                let page = if matches!(back.as_str(), "bookmarks" | "downloads" | "settings") { back } else { "settings".into() };
                self.show_about_page_with(idx, &about_page(&page), false, notice.as_deref());
                if ok {
                    self.set_status("Setting saved");
                }
            }
            "autocookies" => {
                let mut notice: Option<String> = None;
                // Another window may have changed the files.
                if !self.options.private {
                    self.autocookies = AutoCookies::load(&self.profile.autocookies_path(), &self.profile.autocookies_sites_path());
                }
                match path.as_str() {
                    "delete" => {
                        if let Some(id) = raw_q.as_deref().and_then(|v| v.parse::<u64>().ok()) {
                            self.autocookies.remove(id);
                        }
                    }
                    "clear" => {
                        self.autocookies.clear();
                        notice = Some("Log cleared".into());
                    }
                    "site" => {
                        let host = qv("host").unwrap_or_default();
                        let rule = qv("rule").unwrap_or_default();
                        let r = SiteRule::from_id(&rule);
                        if !self.autocookies.set_rule(&host, r) {
                            notice = Some(format!("Invalid site “{host}”"));
                        } else {
                            notice = Some(match r {
                                Some(r) => format!("{}: {}", host.trim(), r.label()),
                                None => format!("{}: follows the global setting", host.trim()),
                            });
                        }
                        self.broadcast_settings();
                    }
                    "mode" => {
                        let v = qv("value").unwrap_or_default();
                        if !self.change_setting("cookie_consent", &v) {
                            notice = Some(format!("Invalid mode “{v}”"));
                        }
                    }
                    _ => {}
                }
                self.save_autocookies();
                let back = match qv("q") {
                    Some(q) if !q.is_empty() => Url::parse(&format!("about:autocookies?q={}", pages::percent_encode(&q))).unwrap_or_else(|| about_page("autocookies")),
                    _ => about_page("autocookies"),
                };
                self.show_about_page_with(idx, &back, false, notice.as_deref());
            }
            "data" => {
                let msg = match path.as_str() {
                    "clear-history" => {
                        if !self.options.private { self.history.clear(&self.profile.history_path()); }
                        self.forget_hosts(None);
                        "History cleared".to_string()
                    }
                    "clear-cookies" => {
                        if let Ok(mut jar) = self.cookies.lock() {
                            jar.clear();
                        }
                        self.forget_hosts(None);
                        self.engine.loader.fetcher.auth.clear();
                        self.engine.loader.fetcher.net.forget_proxy_logins();
                        let cleared = self.clear_profile_storage(None);
                        self.save_cookies();
                        match cleared {
                            Ok(()) => "Cookies and site data cleared".to_string(),
                            Err(error) => format!("Some site data could not be cleared ({error})"),
                        }
                    }
                    "clear-cache" => {
                        self.engine.loader.clear_caches();
                        if let Some(c) = &self.engine.loader.fetcher.net.cache {
                            c.clear();
                        }
                        "Cache cleared".to_string()
                    }
                    "reset-network" => {
                        let origin = qv("origin").unwrap_or_default();
                        let feature = qv("feature").unwrap_or_default();
                        match self.network_permissions.reset(&origin, &feature) {
                            Ok(()) => format!("Network permission reset for {origin}"),
                            Err(error) => format!("Could not reset the network permission ({error})"),
                        }
                    }
                    "allow-network" => {
                        let origin = qv("origin").unwrap_or_default();
                        let feature = qv("feature").unwrap_or_default();
                        match self.network_permissions.allow(&origin, &feature) {
                            Ok(()) => format!("Network permission given to {origin}"),
                            Err(error) => format!("Could not save the network permission ({error})"),
                        }
                    }
                    "clear-site" => {
                        let host = raw_q.clone().unwrap_or_default();
                        if let Ok(mut jar) = self.cookies.lock() {
                            jar.clear_host(&host);
                        }
                        self.forget_hosts(Some(&host));
                        self.engine.loader.fetcher.auth.clear_host(&host);
                        let cleared = self.clear_profile_storage(Some(&host));
                        self.zoom_levels.levels.remove(&host);
                        self.save_zoom();
                        self.save_cookies();
                        match cleared {
                            Ok(()) => format!("Cleared data of {host}"),
                            Err(error) => format!("Some data for {host} could not be cleared ({error})"),
                        }
                    }
                    _ => String::new(),
                };
                self.show_about_page_with(idx, &about_page("settings"), false, Some(&msg));
            }
            _ => self.set_status(format!("Unknown action: {url}")),
        }
    }

    /// Persist the download list (main window only: other windows would
    /// overwrite its entries with their own view).
    pub(crate) fn save_downloads(&self) {
        if self.is_main_window() {
            self.downloads.save(&self.profile.downloads_path());
        }
    }

    fn download_action(&mut self, verb: &str, id: Option<u64>) {
        match (verb, id) {
            ("cancel", Some(id)) => self.downloads.cancel(id),
            ("pause", Some(id)) => self.downloads.pause(id),
            ("resume", Some(id)) => self.resume_download(id),
            ("retry", Some(id)) => {
                if let Some((u, source)) = self.downloads.get(id).and_then(|d| Some((Url::parse(&d.url)?, d.source.clone()))) {
                    self.downloads.remove(id);
                    self.save_downloads();
                    self.spawn_download(source.request(u));
                }
            }
            ("open", Some(id)) => {
                #[cfg(target_os = "android")]
                {
                    let Some((uri, name)) = self.downloads.get(id).map(|d| (d.uri.clone(), d.filename.clone())) else { return };
                    match uri {
                        Some(uri) if android::open_uri(&uri, &name) => {}
                        Some(_) => self.set_status("No app can open this file"),
                        None => self.set_status("This file cannot be opened from here"),
                    }
                }
                #[cfg(not(target_os = "android"))]
                if let Some(p) = self.downloads.get(id).map(|d| d.path.clone()) {
                    if let Err(e) = downloads::open_with_system(&p) {
                        self.set_status(e);
                    }
                }
            }
            ("show", Some(id)) => {
                #[cfg(target_os = "android")]
                if self.downloads.get(id).is_some() && !android::show_downloads() {
                    self.set_status("No app shows the Downloads folder");
                }
                #[cfg(not(target_os = "android"))]
                if let Some(p) = self.downloads.get(id).map(|d| d.path.clone()) {
                    if let Err(e) = downloads::show_in_folder(&p) {
                        self.set_status(e);
                    }
                }
            }
            ("remove", Some(id)) => {
                self.downloads.remove(id);
                self.save_downloads();
            }
            ("clear", _) => {
                self.downloads.clear_finished();
                self.save_downloads();
            }
            ("open-folder", _) => {
                #[cfg(target_os = "android")]
                if !android::show_downloads() {
                    self.set_status("No app shows the Downloads folder");
                }
                #[cfg(not(target_os = "android"))]
                if let Err(e) = downloads::open_with_system(&self.download_dir()) {
                    self.set_status(e);
                }
            }
            _ => {}
        }
    }

    /// Download a URL directly (save link / image as, retry).
    pub(crate) fn start_download(&mut self, url: Url) {
        self.spawn_download(Request::get(url).from_client(Initiator::Browser));
    }

    fn spawn_download(&mut self, request: Request) {
        // The list may hold what a page asked for.
        if !matches!(request.url.scheme.as_str(), "http" | "https" | "data") {
            self.set_status("This download cannot be repeated.");
            return;
        }
        let sink = self.sink.clone();
        loader::spawn_download(self.engine.loader.clone(), request, self.download_prefs(), move |d| sink(0, 0, FromContent::Download(d)));
    }

    fn resume_download(&mut self, id: u64) {
        let Some(d) = self.downloads.get_mut(id) else { return };
        if d.state != DownloadState::Paused {
            return;
        }
        let Some(url) = Url::parse(&d.url) else { return };
        d.control.pause.store(false, std::sync::atomic::Ordering::SeqCst);
        d.state = DownloadState::InProgress;
        d.sample = None;
        let (path, control, source) = (d.path.clone(), d.control.clone(), d.source.clone());
        let sink = self.sink.clone();
        loader::spawn_resume(self.engine.loader.clone(), url, source, path, id, control, move |e| sink(0, 0, FromContent::Download(e)));
    }

    /// A new document was committed on a tab's content thread.
    fn on_committed(&mut self, idx: usize, url: Url, title: String, push_history: bool, source: EntrySource) {
        if idx == self.active { self.scrollbar_drag = None; }
        let host = url.host.clone();
        let url_str = url.to_string();
        let zoom = self.zoom_for_host(&host);
        {
            let tab = &mut self.tabs[idx];
            tab.keep_view();
            tab.reset_page_state();
            #[cfg(target_os = "android")]
            {
                tab.handoffs = 0;
                tab.initial_get = None;
            }
            if let Some(frame) = &mut tab.frame { frame.video.clear(); }
            // A consent click that navigated (consent pages) keeps its
            // indicator on the page it led to.
            if tab.consent.as_ref().map(|(_, t)| t.elapsed() > Duration::from_secs(4)).unwrap_or(false) {
                tab.consent = None;
            }
            tab.handoffs = 0;
            tab.initial_get = None;
            tab.isolation_notice = None;
            tab.title = title.clone();
            tab.current_url = Some(url.clone());
            tab.loading = None;
            tab.traversed_from = None;
            tab.new_document();
            tab.commit_leaving();
            let blank = tab.initial_blank && tab.history.len() == 1;
            if tab.history.is_empty() || push_history && !blank {
                tab.push_history(url.clone());
            } else {
                // Redirects: keep the final URL in the history entry.
                tab.replace_history(url.clone());
                tab.restore_view();
            }
            tab.forms.committed(tab.index, &url);
            if !std::mem::take(&mut tab.keep_source) || push_history {
                tab.set_source(source);
            }
            tab.initial_blank &= url_str == "about:blank";
            tab.zoom = zoom;
        }
        if idx == self.active {
            self.scroll_anim = None;
            self.zoom_anim = None;
        }
        self.sync_view(idx);
        if !self.options.private && !url_str.starts_with("about:") {
            self.history.add(&url_str, &title);
            self.history.flush(&self.profile.history_path());
        }
        self.save_cookies();
        self.session_dirty = true;
        crash::event(format_args!("nav commit tab={idx} {url_str}"));
        self.note_tab_urls();
        if idx == self.active {
            if self.devtools_open && self.panel == Panel::Elements {
                self.send_active(ToContent::InspectTree);
            }
            self.sync_url_field();
            self.update_title();
            self.apply_cursor();
            self.request_redraw();
        }
    }

    fn zoom_for_host(&self, host: &str) -> f32 {
        self.zoom_levels.levels.get(host).copied().unwrap_or(self.settings.default_zoom)
    }

    pub(crate) fn go_history(&mut self, delta: isize) {
        if let Some(tab) = self.tab_mut() { tab.sign_ins.forgive(); }
        self.go_history_tab(self.active, delta);
    }

    /// Move a tab `delta` entries through its history. Entries of the
    /// document shown (fragments, `pushState`) are reached without
    /// reloading it (`popstate`/`hashchange` instead).
    pub(crate) fn go_history_tab(&mut self, idx: usize, delta: isize) {
        if idx == self.active { self.dismiss_network_prompt(); }
        let Some(tab) = self.tabs.get(idx) else { return };
        let target = tab.index as isize + delta;
        nav_event(format_args!("go_history_tab idx={idx} delta={delta} index={} len={}", tab.index, tab.history.len()));
        if target < 0 || target as usize >= tab.history.len() {
            return;
        }
        let target = target as usize;
        let same_document = tab.content.as_ref().is_some_and(|content| content.recovery_url.is_none())
            && tab.same_document_entry(target);
        let url = tab.history[target].clone();
        if !same_document && sites::active() && !sites::can_start(tab.id, self.next_epoch, Some(&sites::key_for_url(&url))) {
            self.set_status(site_navigation::Notice::Full.hint());
            return;
        }
        let tab = &mut self.tabs[idx];
        let from = std::mem::replace(&mut tab.index, target);
        // The current entry is already on show before the first paint. Its
        // picture can also have been dropped while the tab was hidden.
        if !same_document && (tab.document != 0 || tab.frame.is_some()) {
            tab.traversed_from.get_or_insert(from);
        }
        if same_document {
            if let Some(id) = self.tabs[idx].content.as_ref().and_then(ContentHandle::context_id) { self.browsing_contexts.same_document_url(id, url.clone()); }
            let tab = &mut self.tabs[idx];
            tab.current_url = Some(url.clone());
            tab.shown_entry_is(target);
            tab.send(ToContent::TraverseSameDocument(url));
            self.session_dirty = true;
            if idx == self.active {
                self.url_edited = false;
                self.sync_url_field();
                self.request_redraw();
            }
            return;
        }
        self.tabs[idx].forms.show_again(target);
        self.navigate_entry(idx, &url.to_string(), false);
    }

    /// Load the current history entry of a tab again, as whoever asked for
    /// it; any other address is the browser's own load.
    fn navigate_entry(&mut self, idx: usize, url: &str, push_history: bool) {
        let entry = self.tabs.get(idx).and_then(|tab| {
            let current = tab.history.get(tab.index).filter(|u| u.to_string() == url)?;
            Some((current.clone(), tab.source_at(tab.index)))
        });
        match entry {
            Some((url, source)) if source != EntrySource::default() => self.navigate_request(idx, source.request(url), push_history),
            _ => self.navigate_tab(idx, url, push_history),
        }
    }

    pub(crate) fn reload(&mut self, bypass_cache: bool) {
        if bypass_cache {
            self.engine.loader.clear_caches();
        }
        let idx = self.active;
        self.reload_tab(idx);
    }

    pub(crate) fn reload_tab(&mut self, idx: usize) {
        if idx == self.active { self.dismiss_network_prompt(); }
        self.end_sign_ins(idx, auth::SignIns::reset);
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        tab.forms.reload(tab.index);
        let recovering_url = tab.content.as_ref().and_then(|content| content.recovery_url.as_ref());
        if let Some(url) = tab.current_url.as_ref().or(recovering_url) {
            let url = url.to_string();
            let push = tab.isolation_notice.is_some() && tab.retry_push;
            self.navigate_entry(idx, &url, push);
        }
    }

    pub(crate) fn stop_loading(&mut self) {
        self.dismiss_network_prompt();
        let idx = self.active;
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        if !tab.is_loading() {
            return;
        }
        self.end_sign_ins(idx, auth::SignIns::close);
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        // The browser's own request: the page has nothing to stop.
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if tab.early.take().is_some() {
            tab.loading = None;
            tab.load_started = None;
            tab.handoffs = 0;
            tab.initial_get = None;
            tab.nav_not_replayable = false;
            tab.forget_traversal();
            self.sync_url_field();
            self.set_status("Stopped");
            self.request_redraw();
            return;
        }
        tab.forget_traversal();
        tab.drop_leaving();
        tab.loading = None;
        tab.load_phase = None;
        // A content thread stuck in a long task cannot read the request.
        let stuck = tab.content.as_ref().and_then(|c| c.busy_for()).map(|d| d >= Duration::from_secs(1)).unwrap_or(false);
        if stuck {
            self.restart_content(idx, "Stopped: the page was busy and has been stopped.");
        } else {
            tab.send(ToContent::Stop);
        }
        self.sync_url_field();
        self.set_status("Stopped");
    }

    /// May the document of tab `idx` send the browser to `url`? Not for a
    /// frame in another process: see `embedded`.
    pub(crate) fn page_may_open(&self, idx: usize, url: &Url, client: &Initiator, new_tab: bool) -> bool {
        // The reader view of a local file has no client of its own, so the
        // browser's record of the tab's address says what it is.
        let original = client.creator().is_none()
            && self.tabs.get(idx).and_then(|tab| tab.current_url.as_ref()).is_some_and(|page| reader_of(page, url));
        // (One that is shown may load itself again.)
        let again = shows_data(url) && !new_tab && self.tabs.get(idx).and_then(|tab| tab.current_url.as_ref()) == Some(url);
        (original || again || client_may_open(client, url)) && self.accepts_page_link(idx, url, new_tab)
    }

    /// Only browser input can select a local object. A renderer-provided
    /// link can reuse the current selection in this tab, never create one.
    fn accepts_page_link(&self, idx: usize, url: &Url, new_tab: bool) -> bool {
        if !sites::active() {
            let source = self.tabs.get(idx).and_then(|tab| tab.current_url.as_ref());
            let own = source.is_some_and(Initiator::is_browser_page);
            return match url.scheme.as_str() {
                // Only local documents and the browser's own pages link to files.
                "file" => own || source.is_some_and(|s| s.scheme == "file" || reader_of(s, url)),
                "rabbithole" => !new_tab && own,
                _ => true,
            };
        }
        if Url::parse_absolute(&url.to_string()).as_ref() != Some(url) { return false; }
        let source = self.tabs.get(idx).and_then(|tab| tab.content.as_ref());
        match url.scheme.as_str() {
            "file" => !new_tab && source.is_some_and(|c| c.permits_file(url)),
            "rabbithole" => !new_tab && source.and_then(ContentHandle::site) == Some(sites::INTERNAL),
            _ => true,
        }
    }

    /// Open a link of the page in a new window (context menu).
    pub(crate) fn open_link_window(&mut self, link: Url, private: bool) {
        if app_links::taken(&link) { return self.follow_link(link, false); }
        // The new process cannot tell the link from a typed address.
        if link.scheme == "rabbithole" || !self.accepts_page_link(self.active, &link, false) {
            self.set_status("This link requires an explicit selection.");
            return;
        }
        let from = if private { Initiator::default() } else { self.page_on_screen() };
        self.open_window(Some(&link.to_string()), private, Some(from));
    }

    /// Follow a link from the UI (context menu). A new tab stays in the
    /// background unless Shift is held.
    pub(crate) fn follow_link(&mut self, link: Url, new_tab: bool) {
        if !self.accepts_page_link(self.active, &link, new_tab) {
            self.set_status("This link requires an explicit selection.");
            return;
        }
        // A link of the current page: the page is the initiator.
        let idx = self.active;
        let mut req = Request::get(link);
        match self.tabs.get(idx).and_then(|t| t.current_url.clone()) {
            Some(r) if r.is_http() => {
                let client = Initiator::of(&r);
                req = req.with_referer(r);
                if self.tabs[idx].opaque { req.set_client(Initiator::Opaque(client.creator().cloned())); }
            }
            // The browser's own pages (bookmarks, the home page) act for the user.
            Some(r) if !Initiator::is_browser_page(&r) => req.set_client(Initiator::of(&r)),
            _ => req.set_client(Initiator::Browser),
        }
        if app_links::taken(&req.url) { return self.app_link(idx, req, app_links::By::User); }
        if new_tab {
            let front = self.modifiers.shift_key();
            self.open_link_tab(idx, req, front);
            if !front {
                self.toast_new_tab();
            }
            return;
        }
        self.navigate_request(idx, req, true);
    }

    pub(crate) fn submit_url_field(&mut self) {
        let text = match self.suggestion_sel.and_then(|i| self.suggestions.get(i)) {
            Some(s) => s.url.clone(),
            None => self.resolve_input(&self.url_field.text),
        };
        // Typed test triggers (not reachable from links or scripts).
        if self.suggestion_sel.is_none() {
            if let Some(trigger) = crash::trigger_for(self.url_field.text.trim()) {
                self.ui_focus = UiFocus::Page;
                return self.run_crash_trigger(trigger);
            }
        }
        self.ui_focus = UiFocus::Page;
        self.close_popups();
        let idx = self.active;
        // Alt+Enter opens in a new tab.
        if self.modifiers.alt_key() {
            self.new_tab(Some(&text), false);
            return;
        }
        self.navigate_tab(idx, &text, true);
        if let Some(tab) = self.tabs.get_mut(idx) { tab.led = Some(Instant::now()); }
    }

    // ------------------------------------------------------------ scrolling

    /// Scroll the active page (immediately on screen: the last frame is
    /// shifted; the content thread repaints and catches up).
    pub(crate) fn set_scroll(&mut self, x: f32, y: f32) {
        self.scroll_anim = None;
        self.set_scroll_now(x, y);
    }

    fn set_scroll_now(&mut self, x: f32, y: f32) {
        let vp = self.css_viewport();
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let nx = x.clamp(tab.min_scroll_x(), tab.max_scroll_x(vp.width));
        let ny = y.clamp(0.0, tab.max_scroll(vp.height));
        if (nx, ny) != tab.scroll {
            tab.scroll = (nx, ny);
            tab.send(ToContent::Scroll { x: nx, y: ny });
            self.stats.scroll.sent(ny);
            self.request_redraw();
            self.update_hover();
        }
    }

    /// A reloaded tab goes back to where it was: once the document is tall
    /// enough, or when the load ends. Scrolling by hand first cancels it.
    fn apply_restore_scroll(&mut self, idx: usize, last: bool) {
        if idx != self.active {
            return;
        }
        let vp = self.css_viewport();
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        if tab.restores_entry && tab.state.manual_scroll {
            tab.restore_scroll = None;
        }
        let Some((x, y)) = tab.restore_scroll else { return };
        // (The page's own move to the fragment of its address does not count.)
        let to_fragment = tab.page_scroll == Some(tab.scroll) && tab.current_url.as_ref().is_some_and(|u| u.fragment.is_some());
        if tab.scroll != (0.0, 0.0) && !to_fragment {
            memlog::log_line(&format!("restore scroll cancelled: scrolled to {:?}", tab.scroll));
            tab.restore_scroll = None;
            return;
        }
        if last || (y <= tab.max_scroll(vp.height) + 0.5 && x <= tab.max_scroll_x(vp.width) + 0.5 && x >= tab.min_scroll_x() - 0.5) {
            tab.restore_scroll = None;
            memlog::log_line(&format!("restore scroll to ({x}, {y}) last={last}"));
            self.set_scroll_now(x, y);
        }
    }

    /// Scroll by a delta right away (touchpads, drags).
    pub(crate) fn scroll_by(&mut self, dx: f32, dy: f32) {
        let (x, y) = self.scroll_target();
        self.set_scroll(x + dx, y + dy);
    }

    /// Where the page is scrolling to (the animation target, or the
    /// current position).
    fn scroll_target(&self) -> (f32, f32) {
        match &self.scroll_anim {
            Some(a) => a.target,
            None => self.tab().map(|t| t.scroll).unwrap_or((0.0, 0.0)),
        }
    }

    /// Scroll by a delta with the smooth animation (wheel notches, keys).
    pub(crate) fn scroll_by_smooth(&mut self, dx: f32, dy: f32) {
        if !self.settings.smooth_scrolling {
            return self.scroll_by(dx, dy);
        }
        let vp = self.css_viewport();
        let Some(tab) = self.tab() else { return };
        let (min_x, max) = (tab.min_scroll_x(), (tab.max_scroll_x(vp.width), tab.max_scroll(vp.height)));
        let now = Instant::now();
        let from = tab.scroll;
        match self.scroll_anim.as_mut() {
            Some(a) => a.retarget((dx, dy), now),
            None => self.scroll_anim = Some(ScrollAnim::new(from, (from.0 + dx, from.1 + dy), now)),
        }
        if let Some(a) = self.scroll_anim.as_mut() {
            a.clamp_target(min_x, max);
            if a.target == from {
                self.scroll_anim = None;
            }
        }
        self.tick_scroll();
    }

    /// Animated jump to an absolute position (Home / End).
    pub(crate) fn scroll_to_smooth(&mut self, x: f32, y: f32) {
        let (cx, cy) = self.scroll_target();
        let vp = self.css_viewport();
        let (min_x, max) = self.tab().map(|t| (t.min_scroll_x(), (t.max_scroll_x(vp.width), t.max_scroll(vp.height)))).unwrap_or_default();
        self.scroll_by_smooth(x.clamp(min_x, max.0) - cx, y.clamp(0.0, max.1) - cy);
    }

    /// Tell the page when a scroll of the user starts and when it is over:
    /// one message each, none for the steps between.
    pub(crate) fn sync_scroll_held(&mut self) {
        let moving = self.scrollbar_drag.is_some() || self.scroll_anim.is_some() || self.tab().is_some_and(|t| t.pinching);
        #[cfg(target_os = "android")]
        let moving = moving || self.touch.scrolls_page();
        let now = if moving { self.tab().map(|t| t.id) } else { None };
        if now == self.scroll_held {
            return;
        }
        for (id, held) in [(self.scroll_held, false), (now, true)] {
            if let Some(tab) = id.and_then(|id| self.tabs.iter().find(|t| t.id == id)) {
                tab.send(ToContent::ScrollHeld(held));
            }
        }
        self.scroll_held = now;
    }

    /// Advance the scroll animation.
    pub(crate) fn tick_scroll(&mut self) {
        self.tick_zoom();
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        self.tick_frames_rest();
        let Some(a) = self.scroll_anim else { return };
        let now = Instant::now();
        let (x, y) = a.position(now);
        if a.done(now) {
            self.scroll_anim = None;
        }
        self.set_scroll_now(x, y);
        self.request_redraw();
    }

    pub(crate) fn set_zoom(&mut self, zoom: f32) {
        let zoom = clamp_zoom(zoom);
        let default = self.settings.default_zoom;
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        if (tab.zoom - zoom).abs() < 0.001 {
            return;
        }
        tab.zoom = zoom;
        if let Some(host) = tab.current_url.as_ref().map(|u| u.host.clone()).filter(|h| !h.is_empty()) {
            if (zoom - default).abs() < 0.01 {
                self.zoom_levels.levels.remove(&host);
            } else {
                self.zoom_levels.levels.insert(host.clone(), zoom);
            }
            self.save_zoom();
            // Other tabs on the same site follow.
            for i in 0..self.tabs.len() {
                if i != self.active && self.tabs[i].current_url.as_ref().map(|u| u.host == host).unwrap_or(false) {
                    self.tabs[i].zoom = zoom;
                    self.sync_view(i);
                }
            }
        }
        let idx = self.active;
        self.sync_view(idx);
        self.set_status(format!("Zoom {}%", (zoom * 100.0).round()));
    }

    // ------------------------------------------------------ content events

    fn on_context_handoff(&mut self, idx: usize, tab: u64, epoch: u64, site: String, command: ToContent) {
        let ToContent::ContextNavigate { id, ticket, request, .. } = &command else { return };
        let (id, ticket) = (*id, *ticket);
        if !self.browsing_contexts.claim_handoff(id, tab, epoch, ticket) { return; }
        let url = request.url.clone();
        let method = request.method.clone();
        if !self.ensure_process(idx, Some(site)) {
            self.browsing_contexts.cancel_handoff(id, tab, epoch, ticket);
            if idx == self.active {
                self.set_status(sites::FULL);
            }
            return;
        }
        if self.tabs[idx].content.as_ref().is_some_and(|content| {
            self.browsing_contexts.send_handoff(id, tab, content.epoch, command)
        }) {
            let target = &mut self.tabs[idx];
            target.handoffs = 0;
            target.initial_get = (method == "GET").then(|| url.clone());
            target.retry_push = false;
            self.begin_tab_navigation(idx, url, &method);
        } else {
            self.browsing_contexts.cancel_handoff(id, tab, epoch, ticket);
        }
    }

    fn on_content(&mut self, event_loop: Option<&ActiveEventLoop>, tab_id: u64, epoch: u64, msg: FromContent) {
        // Embedded handles use a disjoint namespace, including after detach.
        // Consume them before *any* tab or download side effects.
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if embedded::child_id(tab_id) {
            self.on_embedded(tab_id, epoch, msg);
            return;
        }
        // Reserved contexts may outlive their opener or its renderer epoch.
        if let FromContent::OpenContext(id) = msg { self.open_context_tab(id); return; }
        if let FromContent::FocusContext(id) = msg {
            // A new tab was placed when it was opened.
            let asked_by = self.browsing_contexts.focus_consumed(id).and_then(|tab| self.tab_index(tab));
            let (Some(asker), Some(index)) = (asked_by, self.context_tab(id)) else { return };
            if index != self.active && self.may_take_front(asker) {
                self.activate_tab(index);
                if let Some(window) = &self.window { window.focus_window(); }
            }
            return;
        }
        if let FromContent::CloseContext(id) = msg {
            if let Some(index) = self.context_tab(id) {
                match event_loop {
                    Some(event_loop) => self.close_tab(index, event_loop),
                    None => { self.close_tab_keep_app(index); }
                }
            }
            return;
        }
        // Downloads outlive the tab that started them.
        if let FromContent::Download(d) = msg {
            self.on_download(d);
            return;
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if let FromContent::Arrived(arrived) = msg { return self.on_arrived(tab_id, arrived); }
        if let FromContent::SignIn(message) = msg { return self.on_sign_in(tab_id, epoch, message); }
        if let FromContent::NetworkAccess(message) = msg { return self.on_network_access(tab_id, epoch, message); }
        let Some(idx) = self.tab_index(tab_id) else { return };
        let Some(content) = self.tabs[idx].content.as_ref().filter(|c| c.epoch == epoch) else { return };
        if !content.accept_load(&msg) || matches!(msg, FromContent::LoadSeen(_)) { return; }
        // The page on show goes on while the browser asks for the next one, but
        // the load the tab shows is not that page's.
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if let Some(early) = &self.tabs[idx].early {
            // Nor does the page that is left take the next one's dialog from
            // the user who is filling it in.
            let writing = idx == self.active && self.login_begun();
            match &msg {
                FromContent::Navigate { .. } | FromContent::HistoryGo(_) | FromContent::ReloadEntry(_) if writing => return,
                FromContent::Loading { .. } | FromContent::Status(_) | FromContent::NoDocument { .. } => return,
                // What the user asked for only the user replaces.
                FromContent::Navigate { request, .. } if !early.by_page && !request.user_activation => return,
                FromContent::HistoryGo(_) | FromContent::ReloadEntry(_) if !early.by_page => return,
                // A document or a crash of the page's own changes the page only.
                FromContent::Committed { .. } | FromContent::Crashed(_) => return self.on_own_document(idx, tab_id, epoch, msg),
                _ => {}
            }
        }
        if matches!(msg, FromContent::Committed { .. }) && content.behind() {
            return self.on_own_document(idx, tab_id, epoch, msg);
        }
        self.on_page_message(idx, tab_id, epoch, msg);
    }

    /// The page of tab `idx` gives way to a document that is not the one the
    /// tab waits for (`msg`, or an error after it): the tab goes on waiting.
    fn on_own_document(&mut self, idx: usize, tab_id: u64, epoch: u64, msg: FromContent) {
        let entry = match &msg {
            FromContent::Committed { push_history: false, .. } => self.tabs[idx].content.as_ref().and_then(ContentHandle::entry_seen),
            _ => None,
        };
        let waiting = self.tabs[idx].begin_own_document(entry);
        self.on_page_message(idx, tab_id, epoch, msg);
        let Some(idx) = self.tab_index(tab_id) else { return };
        let gone = self.tabs[idx].end_own_document(waiting);
        if idx == self.active {
            self.sync_url_field();
            if gone { self.stop_loading(); }
        }
    }

    fn on_page_message(&mut self, idx: usize, tab_id: u64, epoch: u64, msg: FromContent) {
        if let FromContent::UrlChanged { url, .. } | FromContent::HistoryTraversed { url, .. } = &msg {
            if !sites::same_document_url(self.tabs[idx].current_url.as_ref(), url) { return; }
        }
        let link = match &msg {
            FromContent::Navigate { request, .. } => Some((&request.url, request.client(), false)),
            FromContent::OpenTab(request) => Some((&request.url, request.client(), true)),
            _ => None,
        };
        if let Some((url, client, new_tab)) = link {
            if !self.page_may_open(idx, url, client, new_tab) {
                if url.scheme == "rabbithole" {
                    self.set_status(BLOCKED_ACTION);
                } else if shows_data(url) {
                    self.set_status(BLOCKED_DATA);
                }
                return;
            }
        }
        let active = idx == self.active;
        match msg {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            FromContent::RemoteFrames(snapshot) => self.on_remote_frames(idx, tab_id, epoch, snapshot),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            FromContent::RemoteMessage(message) => self.on_remote_message(idx, tab_id, epoch, message),
            FromContent::ContextHandoff { site, command } => self.on_context_handoff(idx, tab_id, epoch, site, command),
            FromContent::PressRejected => {
                if self.button_press.as_ref().is_some_and(|p| p.tab_id == tab_id) {
                    self.clear_button_press();
                }
            }
            // (From here on the bar keeps the UI awake, see `next_wakeup`.)
            FromContent::Hanging => {
                if active { self.request_redraw(); }
            }
            FromContent::RasterReleased | FromContent::RasterQuiet => {}
            FromContent::VideoReady => {
                if active {
                    rabbithole_engine::script::perf::add(rabbithole_engine::script::perf::Counter::RedrawsVideo, 1);
                    self.request_redraw();
                }
            }
            FromContent::LayerProps { seq, props } => {
                // Only the properties of animated layers changed: the tiles stay as they are.
                let damage = self.tabs[idx].frame.as_mut().and_then(|f| f.apply_layer_props(seq, &props));
                let applied = damage.is_some();
                if let Some(rects) = damage {
                    self.tabs[idx].tile_damage.add_rects(rects);
                }
                if applied && active {
                    rabbithole_engine::script::perf::add(rabbithole_engine::script::perf::Counter::RedrawsFrame, 1);
                    self.request_redraw();
                }
            }
            FromContent::Frame(mut frame) => {
                #[cfg(target_os = "android")]
                if active && self.tabs[idx].frame.is_none() {
                    if crate::lab::enabled() {
                        log::info!("lab UI received first frame for tab={idx}");
                    } else if crate::lab::preview() {
                        log::info!("preview UI received first frame for tab={idx}");
                    } else if crate::lab::isolated_browser() {
                        log::info!("browser UI received first frame for tab={idx}");
                    }
                }
                if let Some(content) = &mut self.tabs[idx].content {
                    content.recovery_url = None;
                }
                if active {
                    self.stats.scroll.frame_arrived(frame.scroll.1);
                    rabbithole_engine::script::perf::add(rabbithole_engine::script::perf::Counter::RedrawsFrame, 1);
                }
                {
                    let tab = &mut self.tabs[idx];
                    match frame.tiles.as_mut().map(|t| tab.tile_store.apply(t)) {
                        Some(d) => {
                            scrollstats::add(scrollstats::C::TilesSent, d.changed.len() as u64);
                            scrollstats::add(scrollstats::C::TilesSame, d.unchanged as u64);
                            scrollstats::add(scrollstats::C::TileBytes, d.bytes as u64);
                            tab.tile_damage.add(&d);
                            // The window's copy of the page: kept for the tab on show, one copy per redraw.
                            if active && rabbithole_engine::tiles::feature("RETAIN") && !(gpu::enabled() && gpu::ui::tiles_enabled()) {
                                let timer = scrollstats::start();
                                let prev = tab.frame.as_mut().and_then(|f| f.tiles.as_mut());
                                if let Some(t) = frame.tiles.as_mut() {
                                    t.retain_page(prev, &d.changed, d.tree_changed);
                                }
                                scrollstats::end(scrollstats::C::UiRetainUs, timer);
                            }
                        }
                        None => {
                            tab.tile_store.forget();
                            tab.tile_damage.unknown();
                        }
                    }
                }
                self.tabs[idx].frame = Some(frame);
                self.tabs[idx].leaving = None;
                (self.tabs[idx].kept, self.tabs[idx].outlived, self.tabs[idx].packed) = (false, false, None);
                self.tabs[idx].stale = self.in_background || !active;
                if active { self.tabs[idx].note_painted(); } else { self.rest_tab(idx); }
                // Painted before the page heard that the app is hidden: only
                // what is kept of a picture stays in memory.
                if self.in_background { self.drop_ui_buffers(true); }
                self.press_after_frame(tab_id);
                if active {
                    // The document may have shrunk under the scroll position.
                    let vp = self.css_viewport();
                    let tab = &mut self.tabs[idx];
                    let (x, y) = tab.scroll;
                    let (mx, my) = (tab.max_scroll_x(vp.width), tab.max_scroll(vp.height));
                    let min_x = tab.min_scroll_x();
                    if x > mx || x < min_x || y > my {
                        tab.scroll = (x.clamp(min_x, mx), y.min(my));
                        tab.send(ToContent::Scroll { x: tab.scroll.0, y: tab.scroll.1 });
                    }
                    self.request_redraw();
                    self.apply_restore_scroll(idx, false);
                }
            }
            FromContent::Committed { load, url, title, push_history, source, opaque } => {
                self.tabs[idx].overlays.committed(epoch, load);
                // The old picture may stay up: its touch areas are not the
                // new document's.
                if let Some(frame) = self.tabs[idx].frame.as_mut() {
                    frame.touch_areas = Default::default();
                }
                if self.button_press.as_ref().is_some_and(|p| p.tab_id == tab_id) {
                    self.clear_button_press();
                }
                if self.commit_needs_swap(idx, &url, push_history, &source) {
                    return;
                }
                self.on_committed(idx, url, title, push_history, source);
                if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) {
                    tab.opaque = opaque;
                    tab.forget_press();
                }
            }
            FromContent::Loading { phase, .. } => {
                let tab = &mut self.tabs[idx];
                tab.load_phase = phase;
                if phase.is_none() {
                    crash::event(format_args!("nav finish tab={idx}"));
                    if active {
                        self.apply_restore_scroll(idx, true);
                    }
                    #[cfg(target_os = "android")]
                    self.tabs[idx].send(ToContent::Settle);
                    #[cfg(target_os = "android")]
                    self.tabs[idx].send(ToContent::MemReport("nav finish"));
                    #[cfg(target_os = "android")]
                    crash_native::persist_events(true);
                    let tab = &mut self.tabs[idx];
                    tab.loading = None;
                    tab.load_started = None;
                    if active {
                        self.sync_url_field();
                    }
                }
                self.request_redraw();
            }
            FromContent::Title(t) => {
                self.tabs[idx].title = t.clone();
                if let Some(u) = self.tabs[idx].current_url.as_ref().map(|u| u.to_string()) {
                    if !u.starts_with("about:") && !self.options.private {
                        self.history.add(&u, &t);
                    }
                }
                if active {
                    self.update_title();
                }
                self.session_dirty = true;
                self.request_redraw();
            }
            FromContent::UrlChanged { url, push_history } => {
                if let Some(id) = self.tabs[idx].content.as_ref().and_then(ContentHandle::context_id) { self.browsing_contexts.same_document_url(id, url.clone()); }
                let tab = &mut self.tabs[idx];
                tab.current_url = Some(url.clone());
                let gone = tab.own_history(|tab| if push_history { tab.push_history(url) } else { tab.replace_history(url) });
                if gone && active { self.stop_loading(); }
                self.session_dirty = true;
                if active {
                    self.sync_url_field();
                    self.request_redraw();
                }
            }
            FromContent::HistoryGo(delta) => {
                let unanswered = self.tabs[idx].sign_ins.unanswered();
                self.go_history_tab(idx, delta as isize);
                if let Some(idx) = self.tab_index(tab_id) { self.tabs[idx].sign_ins.script_went(unanswered); }
            }
            FromContent::FormState(controls) => self.tabs[idx].keep_form_state(controls),
            FromContent::HistoryTraversed { delta, url } => {
                if let Some(id) = self.tabs[idx].content.as_ref().and_then(ContentHandle::context_id) { self.browsing_contexts.same_document_url(id, url.clone()); }
                self.tabs[idx].own_history(|tab| tab.follow_traversal(delta as isize, url));
                self.session_dirty = true;
                if active {
                    self.sync_url_field();
                    self.request_redraw();
                }
            }
            FromContent::Favicon(f) => {
                self.tabs[idx].favicon = f;
                self.request_redraw();
            }
            FromContent::Hover { cursor, link } => {
                let tab = &mut self.tabs[idx];
                tab.cursor = cursor;
                tab.hover_link = link;
                if active {
                    self.apply_cursor();
                    self.request_redraw();
                }
            }
            FromContent::TextField(field) => self.tabs[idx].text_field = field,
            FromContent::State(mut s) => {
                if !self.viewport_meta {
                    s.leave_zoom();
                }
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                let s = self.tabs[idx].embeds.root_state(s);
                self.tabs[idx].state = s;
                if !s.fullscreen { self.tabs[idx].fullscreen_ended(); }
                self.sync_view(idx);
                self.fit_visual(idx, None);
            }
            FromContent::Reveal(rect) => self.reveal_on_screen(idx, rect),
            FromContent::VisualTo { x, y } => self.move_visual(idx, x, y),
            FromContent::BlockAt(rect) => self.double_tap_block(idx, rect),
            FromContent::TouchAck { seq, prevented, touch_action, listening } => {
                // Only the document that took the finger can answer for it.
                #[cfg(target_os = "android")]
                if active && self.tabs[idx].embeds.accepts_root_touch_ack() {
                    self.touch_ack(seq, prevented, touch_action, listening);
                }
                #[cfg(not(target_os = "android"))]
                if active && self.tabs[idx].embeds.accepts_root_touch_ack() {
                    self.touch_answers.push((seq, prevented, touch_action));
                }
                #[cfg(not(target_os = "android"))]
                let _ = listening;
            }
            FromContent::OverlaysDone { ask, done, rules } => self.overlays_done(idx, (epoch, ask), done, rules),
            FromContent::ShortcutLinks(links) => {
                if let Some(links) = self.asked_shortcut(idx, links) {
                    let network = self.document_network(tab_id, epoch, &Initiator::of(&links.page)).cloned();
                    self.pin_shortcut(links, network);
                }
            }
            FromContent::Console(lines) => {
                self.tabs[idx].console.extend(lines);
                if self.devtools_open && active {
                    self.request_redraw();
                }
            }
            FromContent::EvalResult(r) => {
                let tab = &mut self.tabs[idx];
                tab.console.push("result", r);
                tab.console_scroll = 0;
                self.request_redraw();
            }
            FromContent::ReloadEntry(url) => {
                let tab = &mut self.tabs[idx];
                if tab.history.get(tab.index) == Some(&url) {
                    let unanswered = tab.sign_ins.unanswered();
                    tab.sign_ins.script_went(unanswered);
                    let request = tab.source_at(tab.index).request(url);
                    self.navigate_request(idx, request, false);
                }
            }
            FromContent::Navigate { request, push_history } => {
                // This link is only an invitation to show a native prompt.
                // Keep it out of the omnibox, new-tab and settings/set paths.
                #[cfg(target_os = "android")]
                if request.url.scheme == "rabbithole" && request.url.host == "security" {
                    if active && !self.is_backgrounded() && !self.options.private && crate::lab::regular()
                        && request.method == "GET" && pages::isolation_prompt(self.tabs[idx].current_url.as_ref(), &request.url)
                    {
                        android::confirm_isolation_change();
                    }
                    return;
                }
                if active && self.tabs[idx].state.editing {
                    self.ui_focus = self.page_focus();
                }
                if request.url.scheme == "rabbithole" && *request.client() == Initiator::Browser {
                    self.wake_tab(idx, false);
                    self.handle_internal_action(idx, &request.url);
                    return;
                }
                self.tabs[idx].page_asks = true;
                if request.user_activation { self.tabs[idx].sign_ins.forgive(); }
                self.navigate_request(idx, request, push_history);
                if let Some(idx) = self.tab_index(tab_id) { self.tabs[idx].page_asks = false; }
            }
            FromContent::OpenTab(request) => self.open_page_tab(idx, request),
            // (Only a frame's document has another one above it.)
            FromContent::NavigateTop(_) | FromContent::FrameName(_) => {}
            // (The browser's end of the channel makes a `Navigate` of it.)
            FromContent::Redirected { .. } => {}
            FromContent::NoDocument { .. } => self.no_document(idx),
            FromContent::LoadSeen(_) => {}
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            FromContent::Arrived(_) => {}
            FromContent::SignIn(_) | FromContent::NetworkAccess(_) => {}
            FromContent::PopupBlocked(_) => {
                let blocked = self.browsing_contexts.take_blocked(tab_id);
                self.popup_blocked(idx, blocked);
            }
            FromContent::Dialog(note) => self.push_toast(note),
            FromContent::ScrollTo { x, y } => {
                // Echo it so both sides agree after concurrent scrolls (a
                // no-op for the content thread when nothing else moved).
                let tab = &mut self.tabs[idx];
                tab.scroll = (x, y);
                tab.page_scroll = Some((x, y));
                tab.send(ToContent::Scroll { x, y });
                if active {
                    self.scroll_anim = None;
                    self.request_redraw();
                }
            }
            FromContent::ScrollBy { dx, dy, precise } => {
                // A viewport locked with `overflow: hidden` does not scroll
                // by the user's steps (touch chaining, wheel).
                let st = self.tabs[idx].state;
                let (dx, dy) = (if st.scroll_lock_x { 0.0 } else { dx }, if st.scroll_lock_y { 0.0 } else { dy });
                if active && (dx != 0.0 || dy != 0.0) {
                    #[cfg(target_os = "android")]
                    let chained = self.chain_touch_scroll(dx, dy);
                    #[cfg(not(target_os = "android"))]
                    let chained = false;
                    if !chained {
                        // A trackpad already generates its own easing. Starting
                        // a fresh animation for every reply loses most of the
                        // motion when the next wheel cancels it.
                        if precise { self.scroll_by(dx, dy); } else { self.scroll_by_smooth(dx, dy); }
                    }
                }
            }
            FromContent::History(delta) => {
                if active {
                    self.go_history(delta);
                }
            }
            // (Neither menu comes over the browser's own question.)
            FromContent::ContextMenu { field: Some(menu), .. } => {
                if active { self.open_field_menu(menu, None); }
            }
            FromContent::ContextMenu { link, image, has_selection, field: None } => {
                if active && self.network_prompt.is_none() && self.sign_in().is_none() {
                    #[cfg(target_os = "android")]
                    if !self.accepts_page_popup() { return; }
                    let (x, y) = self.context_pos;
                    self.open_context_menu(link, image, has_selection, x, y);
                }
            }
            FromContent::SelectDropdown { node, options, rect } => {
                if active && self.network_prompt.is_none() && self.sign_in().is_none() {
                    #[cfg(target_os = "android")]
                    if !self.accepts_page_popup() { return; }
                    self.open_select_dropdown(node, options, rect);
                }
            }
            FromContent::Clipboard(text) => {
                if std::mem::take(&mut self.pending_search) {
                    // "Search for the selection" asked for the text.
                    let q: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !q.is_empty() {
                        let url = self.settings.search_engine.url(&omnibox::encode_query(&q));
                        self.new_tab(Some(&url), false);
                    }
                    return;
                }
                self.clipboard_set(&text)
            }
            FromContent::Pdf { bytes, pages } => self.on_pdf(tab_id, epoch, bytes, pages),
            FromContent::Status(s) => {
                if active {
                    self.set_status(s);
                }
            }
            FromContent::FindResult { count, current } => {
                let tab = &mut self.tabs[idx];
                tab.find.count = count;
                tab.find.current = current;
                self.request_redraw();
            }
            FromContent::Network(ev) => {
                self.tabs[idx].log_request(ev);
                if active && self.devtools_open && self.panel == Panel::Network {
                    self.request_redraw();
                }
            }
            FromContent::ElementsHtml(html) => self.copy_elements_result(html),
            FromContent::DomTree(rows) => {
                self.tabs[idx].inspector.dom = rows;
                if active {
                    self.request_redraw();
                }
            }
            FromContent::NodeDetails(d) => {
                let tab = &mut self.tabs[idx];
                if let Some(n) = d.node {
                    if let Some(i) = tab.inspector.dom.iter().position(|r| r.node == n) {
                        tab.inspector.selected = Some(i);
                    }
                }
                tab.inspector.details = d;
                if active {
                    self.ensure_inspector_selection_visible();
                    self.request_redraw();
                }
            }
            FromContent::Download(_) => {}
            FromContent::OpenContext(_) | FromContent::FocusContext(_) | FromContent::CloseContext(_) => {}
            FromContent::Consent(ev) => self.on_consent(idx, ev),
            FromContent::Crashed(reason) => {
                if self.button_press.as_ref().is_some_and(|p| p.tab_id == tab_id) {
                    self.clear_button_press();
                }
                #[cfg(target_os = "android")]
                let report = reason != ipc::recovery::FULL;
                #[cfg(not(target_os = "android"))]
                let report = true;
                if report && !self.options.private {
                    crash::event(format_args!("tab crash tab={idx}: {reason}"));
                    crash::save_tab_crash(&reason);
                }
                // A failed launch queues another crash synchronously. If the
                // error page itself cannot start, wait for a user navigation
                // rather than spawning replacements in an unbounded loop.
                let tab = &mut self.tabs[idx];
                let recovery = tab.content.as_mut().and_then(|c| c.recovery_url.take());
                #[cfg(target_os = "android")]
                if crate::lab::isolated_browser() {
                    let pending = if tab.nav_not_replayable { None } else { tab.loading.clone() };
                    let push = tab.retry_push && pending.is_some() && recovery.is_none();
                    let retry = recovery.or_else(|| pending.map(|url| tab.initial_get.take().unwrap_or(url)));
                    self.stop_site_navigation(idx, site_navigation::Notice::from_reason(&reason), retry, push);
                    return;
                }
                // On Android the browser itself can paint a recovery message.
                // Never start a renderer just to describe a failed binding.
                #[cfg(target_os = "android")]
                let recovery = recovery.or_else(|| crate::lab::isolated().then(|| {
                    let pending = if tab.nav_not_replayable { None } else { tab.loading.as_ref() };
                    pending.or(tab.current_url.as_ref()).cloned().unwrap_or_else(about_url)
                }));
                if let Some(url) = recovery {
                    self.replace_renderer(idx, None);
                    let tab = &mut self.tabs[idx];
                    tab.current_url = Some(url);
                    tab.title = "Renderer unavailable".into();
                    if active {
                        self.sync_url_field();
                        self.update_title();
                        #[cfg(target_os = "android")]
                        self.request_redraw();
                        #[cfg(not(target_os = "android"))]
                        self.set_status(format!("Renderer unavailable. Use Reload to try again. {reason}"));
                    }
                } else {
                    self.restart_content(idx, &format!("Tab crashed: {reason}"));
                }
            }
        }
    }

    /// A content thread handled (or found) a cookie-consent dialog.
    fn on_consent(&mut self, idx: usize, ev: ConsentEvent) {
        self.autocookies.record(&ev, crate::profile::now_secs());
        self.save_autocookies();
        let summary = ev.summary();
        self.tabs[idx].consent = Some((ev, Instant::now()));
        if idx == self.active {
            self.set_status(summary);
        }
        // Refresh an open about:autocookies.
        for i in 0..self.tabs.len() {
            let showing = self.tabs[i].current_url.as_ref().map(|u| u.scheme == "about" && u.path == "autocookies").unwrap_or(false);
            if showing {
                let u = self.tabs[i].current_url.clone().unwrap();
                self.show_about_page(i, &u, false);
            }
        }
        self.request_redraw();
    }

    /// Private windows keep site rules and the cookie-dialog log in memory.
    pub(crate) fn save_autocookies(&self) {
        if !self.options.private {
            self.autocookies.save(&self.profile.autocookies_path(), &self.profile.autocookies_sites_path());
        }
    }

    /// Menu entry: cycle off → auto-reject → auto-accept.
    pub(crate) fn cycle_cookie_consent(&mut self) {
        let next = self.settings.cookie_consent.next();
        self.change_setting("cookie_consent", next.id());
        self.set_status(format!("Cookie dialogs: {}", next.label()));
    }

    fn on_download(&mut self, event: DownloadEvent) {
        match event {
            DownloadEvent::Ask { url, suggested, reply } => {
                if self.private_mobile() && self.save_prompt.is_some() {
                    // A second response must not replace the file under the
                    // user's finger while the first question is visible.
                    let _ = reply.send(None);
                    return;
                }
                let label = if self.private_mobile() {
                    suggested.file_name().unwrap_or_default().to_string_lossy().into_owned()
                } else {
                    suggested.display().to_string()
                };
                let mut field = TextBuffer::new(&label);
                // Select the file name (without extension) for quick renaming.
                let text = field.text.clone();
                let name_start = text.rfind(['/', '\\']).map(|i| i + 1).unwrap_or(0);
                let name_end = text[name_start..].rfind('.').map(|i| name_start + i).filter(|e| *e > name_start).unwrap_or(text.len());
                field.set_caret(name_start, false);
                field.set_caret(name_end, true);
                if let Some(old) = self.save_prompt.replace(SavePrompt { url, field, reply }) {
                    let _ = old.reply.send(None);
                }
                // Do not turn a key intended for the page into consent to
                // keep a private download. Tapping the filename can edit it.
                if !self.private_mobile() && self.ui_focus != UiFocus::SignIn { self.ui_focus = UiFocus::Prompt; }
                let i = self.active;
                self.sync_view(i);
                self.request_redraw();
            }
            DownloadEvent::Started { id, url, filename, path, total, resumable, control, source } => {
                if let Some(d) = self.downloads.get_mut(id) {
                    // A retried / resumed entry.
                    d.total = total;
                    d.state = DownloadState::InProgress;
                } else {
                    let mut item = DownloadItem::new(id, url, filename.clone(), path, total, resumable, control);
                    item.source = source;
                    self.downloads.items.push(item);
                }
                #[cfg(target_os = "android")]
                if !self.options.private {
                    static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !ASKED.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        android::prepare_downloads(false);
                    }
                }
                self.set_status(format!("Downloading {filename}…"));
            }
            DownloadEvent::Progress { id, done, total } => {
                // (Up to hundreds a second on a fast line.)
                let before = self.downloads.shown();
                if let Some(d) = self.downloads.get_mut(id) {
                    d.progress(done, Instant::now());
                    if total.is_some() {
                        d.total = total;
                    }
                    #[cfg(target_os = "android")]
                    if !self.options.private { android::download_progress(id, &d.filename, d.done, d.total); }
                }
                self.refresh_downloads_page(false);
                // The phone layout has neither the button with the ring nor a status bar.
                self.downloads_moved |= !self.chrome().mobile && self.downloads.shown() != before;
            }
            DownloadEvent::Paused { id, done } => {
                if let Some(d) = self.downloads.get_mut(id) {
                    d.done = done;
                    d.state = DownloadState::Paused;
                    d.speed = None;
                }
                self.set_status("Download paused");
                self.refresh_downloads_page(true);
            }
            DownloadEvent::Done { id, error } => {
                let mut msg = String::new();
                #[allow(unused_mut, unused_variables, unused_assignments)]
                let mut publish: Option<(PathBuf, String)> = None;
                if let Some(d) = self.downloads.get_mut(id) {
                    d.state = match error {
                        None => {
                            msg = format!("Download complete: {}", d.path.display());
                            if cfg!(target_os = "android") {
                                publish = Some((d.path.clone(), d.filename.clone()));
                                msg = format!("Saving {} to Downloads…", d.filename);
                                DownloadState::Saving
                            } else {
                                DownloadState::Done
                            }
                        }
                        Some(e) if e.contains("cancelled") => {
                            msg = format!("Download cancelled: {}", d.filename);
                            DownloadState::Cancelled
                        }
                        Some(e) => {
                            msg = format!("Download failed: {e}");
                            DownloadState::Failed(e)
                        }
                    };
                    d.speed = None;
                }
                #[cfg(target_os = "android")]
                match publish {
                    Some((path, name)) => {
                        // The copy can take a while: off the UI thread.
                        let sink = self.sink.clone();
                        let private = self.options.private;
                        std::thread::spawn(move || {
                            let result = android::publish_download(id, &path, &name, private).map(|p| (p.uri, p.location));
                            sink(0, 0, FromContent::Download(DownloadEvent::Published { id, result }));
                        });
                    }
                    None if !self.options.private => android::download_cancel(id),
                    None => {}
                }
                self.save_cookies();
                self.save_downloads();
                self.set_status(msg);
                self.refresh_downloads_page(true);
            }
            DownloadEvent::Published { id, result } => {
                let mut msg = String::new();
                if let Some(d) = self.downloads.get_mut(id) {
                    match result {
                        Ok((uri, location)) => {
                            msg = format!("Saved {} to {location}", d.filename);
                            d.uri = Some(uri).filter(|u| !u.is_empty());
                            d.location = location;
                            d.state = DownloadState::Done;
                        }
                        Err(e) => {
                            msg = format!("Could not save {} to Downloads: {e}", d.filename);
                            d.state = DownloadState::Failed(format!("could not save to Downloads: {e}"));
                        }
                    }
                }
                self.save_downloads();
                self.set_status(msg);
                self.refresh_downloads_page(true);
            }
        }
    }

    /// Re-render an open about:downloads page (throttled for progress).
    fn refresh_downloads_page(&mut self, force: bool) {
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        if !force {
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            if last.map(|t| t.elapsed() < Duration::from_millis(500)).unwrap_or(false) {
                return;
            }
            *last = Some(Instant::now());
        }
        let showing = self.tab().and_then(|t| t.current_url.as_ref()).map(|u| u.scheme == "about" && u.path == "downloads").unwrap_or(false);
        if showing {
            let idx = self.active;
            self.show_about_page(idx, &about_page("downloads"), false);
        }
    }

    /// Answer the "save as" prompt.
    pub(crate) fn answer_save_prompt(&mut self, accept: bool) {
        let Some(p) = self.save_prompt.take() else { return };
        let answer = if !accept {
            None
        } else if self.private_mobile() {
            // Only the browser creates the temporary folder, while it owns
            // this profile. A late worker cannot recreate it after closing.
            let name = p.field.text.trim();
            let dir = self.download_dir();
            if name.is_empty() || rabbithole_engine::net::sanitize_filename(name) != name {
                self.set_status("Enter a file name without a path");
                self.save_prompt = Some(p);
                self.request_redraw();
                return;
            }
            if std::fs::create_dir(&dir).is_err() && !dir.is_dir() {
                self.set_status("Could not prepare the private download");
                None
            } else {
                #[cfg(target_os = "android")]
                android::prepare_downloads(true);
                Some(downloads::unique_path(&dir, name))
            }
        } else {
            let path = PathBuf::from(p.field.text.trim());
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            Some(path)
        };
        let _ = p.reply.send(answer);
        self.ui_focus = self.page_focus();
        let i = self.active;
        self.sync_view(i);
        self.request_redraw();
    }

    /// The window cursor for the pointer position.
    pub(crate) fn apply_cursor(&mut self) {
        let over_scrollbar = self.scrollbar_drag.is_some() || self.page_scrollbar().is_some_and(|bar| bar.track.contains(self.cursor.x as f32, self.cursor.y as f32));
        let over_page = !over_scrollbar && self.to_css(self.cursor).is_some() && self.menu.is_none() && self.context_menu.is_none() && self.dropdown.is_none();
        let chrome_icon = self.chrome_cursor();
        let icon = if over_page && self.hang_bar().map(|(b, _, _)| !b.contains(self.cursor.x as f32, self.cursor.y as f32)).unwrap_or(true) {
            match self.tab().map(|t| t.cursor).unwrap_or("default") {
                "pointer" => CursorIcon::Pointer,
                "text" => CursorIcon::Text,
                _ => CursorIcon::Default,
            }
        } else {
            chrome_icon
        };
        let icon = if self.tab_drag.map(|d| d.dragging).unwrap_or(false) { CursorIcon::Grabbing } else { icon };
        if icon != self.cursor_icon {
            self.cursor_icon = icon;
            if let Some(w) = &self.window {
                w.set_cursor(icon);
            }
        }
    }

    // ------------------------------------------------------ hanging pages

    /// The active tab's content thread has been busy for a long time and
    /// the user has not chosen to wait.
    pub(crate) fn active_hanging(&self) -> bool {
        let Some(tab) = self.tab() else { return false };
        let Some(c) = &tab.content else { return false };
        match (c.busy_for(), c.busy_since()) {
            (Some(d), Some(since)) => d >= HANG_AFTER && tab.hang_dismissed != Some(since),
            _ => false,
        }
    }

    /// Has the page answered since the "not responding" bar was drawn? Said
    /// once, for the redraw without it. (The redraws of a busy page stop with
    /// the first event after its task, which may come before the last one.)
    fn hang_bar_outdated(&mut self) -> bool {
        self.hang_bar_drawn && !self.active_hanging() && std::mem::take(&mut self.hang_bar_drawn)
    }

    /// Geometry of the "not responding" bar: (bar, wait button, stop button).
    pub(crate) fn hang_bar(&self) -> Option<(Rect, Rect, Rect)> {
        if !self.active_hanging() {
            return None;
        }
        let area = self.chrome().page_area();
        let s = self.ui_scale();
        let h = 40.0 * s;
        let bar = Rect::new(area.x, area.y, area.w, h);
        let bw = 76.0 * s;
        let stop = Rect::new(bar.right() - bw - 10.0 * s, bar.y + 6.0 * s, bw, h - 12.0 * s);
        let wait = Rect::new(stop.x - bw - 8.0 * s, stop.y, bw, stop.h);
        Some((bar, wait, stop))
    }

    // ------------------------------------------------------- crash capture

    /// Keep the crash reporter's view of the open tabs and the active URL.
    fn note_tab_urls(&self) {
        if self.options.private { return; }
        let urls: Vec<String> = self.tabs.iter().map(|t| t.current_url.as_ref().map(|u| u.to_string()).unwrap_or_default()).collect();
        crash::set_current_url(urls.get(self.active).map(String::as_str).unwrap_or(""));
        crash::set_tab_urls(urls);
    }

    /// Saved reports for `about:crashes` (name, kind, text), newest first.
    pub(crate) fn crash_reports(&self) -> Vec<(String, &'static str, String)> {
        if self.options.private { return Vec::new(); }
        let Some(dir) = crash::global_dir() else { return Vec::new() };
        dir.list().into_iter().filter_map(|f| dir.read(&f.name).map(|t| (f.name, f.kind, t))).collect()
    }

    /// `rabbithole://crash/...` (from `about:crashes` only).
    fn crash_action(&mut self, verb: &str, name: Option<&str>) {
        if self.options.private { return; }
        let dir = crash::global_dir();
        let text = match verb {
            "copy" => name.and_then(|n| dir.and_then(|d| d.read(n))),
            "copy-session" => Some(crash::session_report(crash::VERSION, crash::revision(), crash::device())),
            "delete-all" => {
                if let Some(d) = dir {
                    d.delete_all();
                }
                self.crash_banner = None;
                None
            }
            _ => None,
        };
        if let Some(text) = text {
            let ok = self.clipboard_write(&text);
            self.set_status(if ok { "Report copied" } else { "Clipboard unavailable" }.to_string());
        }
    }

    /// The Retry button under a native isolation notice (Android).
    #[cfg(target_os = "android")]
    pub(crate) fn isolation_retry_button(&self) -> Option<Rect> {
        self.tab()?.isolation_notice?;
        let area = self.chrome().page_area();
        let s = self.ui_scale();
        let (w, h) = (130.0 * s, 44.0 * s);
        // Two text lines of 26 px sit above the middle of the page.
        Some(Rect::new(area.x + (area.w - w) * 0.5, area.y + area.h * 0.5 + 26.0 * s + 12.0 * s, w, h))
    }

    /// Geometry of the "closed unexpectedly" bar: (bar, copy, dismiss).
    pub(crate) fn crash_bar(&self) -> Option<(Rect, Rect, Rect)> {
        self.crash_banner.as_ref()?;
        let area = self.chrome().page_area();
        let s = self.ui_scale();
        let h = 40.0 * s;
        let bar = Rect::new(area.x, area.y, area.w, h);
        let (bw, dw) = (110.0 * s, 84.0 * s);
        let dismiss = Rect::new(bar.right() - dw - 10.0 * s, bar.y + 6.0 * s, dw, h - 12.0 * s);
        let copy = Rect::new(dismiss.x - bw - 8.0 * s, dismiss.y, bw, dismiss.h);
        Some((bar, copy, dismiss))
    }

    /// Copy the report shown in the banner to the clipboard and mark all read.
    pub(crate) fn crash_copy_report(&mut self) {
        if let Some(dir) = crash::global_dir() {
            self.copy_banner_report(dir);
        }
        self.crash_dismiss();
    }

    fn copy_banner_report(&mut self, dir: &crash::CrashDir) {
        if let Some(text) = self.crash_banner.as_deref().and_then(|name| dir.read(name)) {
            let ok = self.clipboard_write(&text);
            self.set_status(if ok { "Report copied" } else { "Clipboard unavailable" }.to_string());
        }
    }

    pub(crate) fn crash_dismiss(&mut self) {
        if let Some(dir) = crash::global_dir() {
            dir.mark_all_read();
        }
        self.crash_banner = None;
        self.request_redraw();
    }

    /// A typed `about:crashes?...` test trigger.
    fn run_crash_trigger(&mut self, trigger: crash::Trigger) {
        use crash::Trigger;
        crash::event(format_args!("test trigger {trigger:?}"));
        match trigger {
            Trigger::Panic => panic!("deliberate UI thread panic (about:crashes?panic)"),
            Trigger::Segv => {
                // SAFETY: a deliberate invalid write.
                unsafe { std::ptr::write_volatile(8 as *mut u32, 1) };
            }
            Trigger::Abort => std::process::abort(),
            Trigger::TabPanic => self.send_active(ToContent::Crash),
            Trigger::Kill => {
                // SAFETY: SIGKILL on ourselves; nothing runs afterwards.
                #[cfg(target_os = "android")]
                unsafe {
                    libc::kill(libc::getpid(), libc::SIGKILL);
                }
                std::process::abort()
            }
            Trigger::Exit => std::process::exit(3),
        }
    }

    pub(crate) fn hang_wait(&mut self) {
        let idx = self.active;
        if let Some(tab) = self.tabs.get_mut(idx) {
            tab.hang_dismissed = tab.content.as_ref().and_then(|c| c.busy_since());
        }
        self.request_redraw();
    }

    pub(crate) fn hang_stop(&mut self) {
        let idx = self.active;
        self.restart_content(idx, "The page stopped responding and was stopped.");
    }

    // ------------------------------------------------------------- toasts

    pub(crate) fn push_toast(&mut self, text: String) {
        self.toasts.push((text, Instant::now()));
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        self.request_redraw();
    }

    /// Tell the user a link opened in a background tab (once, not stacked).
    pub(crate) fn toast_new_tab(&mut self) {
        const NOTE: &str = "Opened in a new tab";
        self.toasts.retain(|(t, _)| t != NOTE);
        self.push_toast(NOTE.to_string());
    }

    pub(crate) fn expire_toasts(&mut self) {
        if self.drop_expired_toasts(Instant::now()) {
            self.request_redraw();
        }
    }

    /// Remove the toasts shown for `TOAST_LIFE`; whether any went. Also called
    /// by every redraw: while frames keep coming (an animated page) the
    /// event loop never reaches its timer, so the timer alone is not enough.
    pub(crate) fn drop_expired_toasts(&mut self, now: Instant) -> bool {
        let before = self.toasts.len();
        self.toasts.retain(|(_, t)| now.saturating_duration_since(*t) < TOAST_LIFE);
        self.toasts.len() != before
    }

    // ----------------------------------------------------------- devtools

    pub(crate) fn toggle_devtools(&mut self) {
        self.devtools_open = !self.devtools_open;
        if self.devtools_open {
            self.show_panel(self.panel);
        } else {
            self.ui_focus = self.page_focus();
            self.send_active(ToContent::InspectNode(None));
        }
        let i = self.active;
        self.sync_view(i);
        self.request_redraw();
    }

    pub(crate) fn show_panel(&mut self, panel: Panel) {
        self.devtools_open = true;
        self.panel = panel;
        self.ui_focus = if panel == Panel::Console { UiFocus::Console } else { UiFocus::Page };
        if panel == Panel::Elements {
            self.send_active(ToContent::InspectTree);
        } else {
            self.send_active(ToContent::InspectNode(None));
        }
        let i = self.active;
        self.sync_view(i);
        self.request_redraw();
    }

    /// Context menu "Inspect": open Elements on the node at a page point.
    pub(crate) fn inspect_at(&mut self, x: f32, y: f32) {
        self.devtools_open = true;
        self.panel = Panel::Elements;
        self.ui_focus = self.page_focus();
        let i = self.active;
        self.sync_view(i);
        if let Some(css) = self.to_css(PhysicalPosition::new(x as f64, y as f64)) {
            self.send_active(ToContent::InspectAt { x: css.0, y: css.1 });
        } else {
            self.send_active(ToContent::InspectTree);
        }
        self.request_redraw();
    }

    /// Evaluate the console input line in the active page.
    pub(crate) fn console_eval(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let src = tab.console_input.text.trim().to_string();
        if src.is_empty() {
            return;
        }
        tab.console_input.set_text("");
        tab.console.push("input", format!("> {src}"));
        tab.console_scroll = 0;
        tab.send(ToContent::Eval(src));
        self.request_redraw();
    }

    pub(crate) fn toggle_javascript(&mut self) {
        let v = if self.settings.javascript { "0" } else { "1" };
        self.change_setting("javascript", v);
        self.set_status(if self.settings.javascript { "JavaScript enabled (reload to apply)" } else { "JavaScript disabled (reload to apply)" });
    }

    pub(crate) fn toggle_tracker_blocking(&mut self) {
        let v = if self.settings.block_trackers { "0" } else { "1" };
        self.change_setting("block_trackers", v);
        self.set_status(if self.settings.block_trackers { "Ad and tracker blocking on (reload to apply)" } else { "Ad and tracker blocking off (reload to apply)" });
    }

    pub(crate) fn toggle_bookmarks_bar(&mut self) {
        let v = if self.settings.show_bookmarks_bar { "0" } else { "1" };
        self.change_setting("show_bookmarks_bar", v);
    }

    /// Print the active page to a PDF in the downloads folder.
    pub(crate) fn print_pdf(&mut self) {
        let Some(tab) = self.tab() else { return };
        let base = tab.display_title().chars().map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' { c } else { '_' }).collect::<String>();
        let base = base.trim().chars().take(60).collect::<String>();
        let base = if base.is_empty() { "page".to_string() } else { base };
        let dir = self.download_dir();
        if self.private_mobile() { let _ = std::fs::create_dir(&dir); }
        let path = downloads::unique_path(&dir, &format!("{base}.pdf"));
        let Some((id, epoch)) = self.tab().and_then(|t| Some((t.id, t.content.as_ref()?.epoch))) else { return };
        // (One at a time, unless its page is gone.)
        let going = self.pdf.as_ref().is_some_and(|(id, epoch, ..)| self.tab_index(*id).is_some_and(|i| self.tabs[i].content.as_ref().is_some_and(|c| c.epoch == *epoch)));
        if going { return self.set_status("Still saving the PDF before"); }
        let place = if self.hands_files_over() { "the Downloads folder".to_string() } else { path.display().to_string() };
        self.set_status(format!("Saving PDF to {place}…"));
        self.pdf = Some((id, epoch, path, Vec::new()));
        self.send_active(ToContent::PrintPdf);
    }

    /// More of a PDF. A page that was not asked for one has no say.
    fn on_pdf(&mut self, id: u64, epoch: u64, bytes: Vec<u8>, pages: Option<u32>) {
        const MOST: usize = 512 << 20;
        let Some((.., pdf)) = self.pdf.as_mut().filter(|p| (p.0, p.1) == (id, epoch)) else { return };
        let fits = pdf.len() + bytes.len() <= MOST;
        if fits { pdf.extend(bytes); }
        let Some(pages) = pages.or((!fits).then_some(0)) else { return };
        let Some((.., path, pdf)) = self.pdf.take() else { return };
        let saved = match (fits, pages) {
            (false, _) => Err("it is too large".to_string()),
            (_, 0) => Err("the page has nothing yet".to_string()),
            _ => std::fs::write(&path, pdf).map_err(|e| e.to_string()),
        };
        match saved {
            Ok(()) if self.hands_files_over() => self.hand_over_file(path),
            Ok(()) => self.set_status(format!("Saved PDF ({pages} page{}): {}", if pages == 1 { "" } else { "s" }, path.display())),
            Err(e) => self.set_status(format!("Could not save the PDF: {e}")),
        }
    }

    // ------------------------------------------------------------ clipboard

    pub(crate) fn clipboard_set(&mut self, text: &str) {
        let copied = self.clipboard_write(text);
        self.set_status(if copied { "Copied to clipboard" } else { "Clipboard unavailable" });
    }

    fn clipboard_write(&mut self, text: &str) -> bool {
        #[cfg(test)]
        if let Some(sink) = self.clipboard_test.as_mut() {
            return match sink {
                Ok(writes) => {
                    writes.push(text.to_string());
                    true
                }
                Err(()) => false,
            };
        }
        #[cfg(target_os = "android")]
        {
            // The in-process copy serves paste; the system clipboard
            // serves every other app.
            self.clipboard = Some(text.to_string());
            android::app().is_some_and(|app| crash_native::clipboard_set(app, text, self.options.private))
        }
        #[cfg(not(target_os = "android"))]
        {
            if self.clipboard.is_none() {
                self.clipboard = arboard::Clipboard::new().ok();
            }
            self.clipboard.as_mut().is_some_and(|cb| cb.set_text(text.to_string()).is_ok())
        }
    }

    pub(crate) fn clipboard_get(&mut self) -> Option<String> {
        #[cfg(test)]
        if let Some(sink) = &self.clipboard_test {
            return sink.as_ref().ok().and_then(|writes| writes.last().cloned());
        }
        #[cfg(target_os = "android")]
        {
            // The system clipboard (text copied in other apps), then the
            // in-process copy when it is unavailable.
            android::app().and_then(crash_native::clipboard_get).or_else(|| self.clipboard.clone())
        }
        #[cfg(not(target_os = "android"))]
        {
            if self.clipboard.is_none() {
                self.clipboard = arboard::Clipboard::new().ok();
            }
            self.clipboard.as_mut().and_then(|cb| cb.get_text().ok())
        }
    }

    // ------------------------------------------------------------ bookmarks

    fn refresh_bookmarks(&mut self) {
        // Other normal windows can edit the file. Private edits only
        // live in this window's copy.
        if !self.options.private {
            self.bookmarks = Bookmarks::load(&self.profile.bookmarks_path());
        }
    }

    fn save_bookmarks(&self) {
        if !self.options.private {
            self.bookmarks.save(&self.profile.bookmarks_path());
        }
    }

    pub(crate) fn toggle_bookmark(&mut self) {
        let Some((url, title)) = self.tab().and_then(|t| t.current_url.as_ref().map(|u| (u.to_string(), t.title.clone()))) else { return };
        self.refresh_bookmarks();
        let added = self.bookmarks.toggle(&url, &title);
        self.save_bookmarks();
        self.set_status(if added { "Bookmark added — edit it in about:bookmarks" } else { "Bookmark removed" });
    }

    pub(crate) fn is_bookmarked(&self) -> bool {
        self.tab().and_then(|t| t.current_url.as_ref()).map(|u| self.bookmarks.contains(&u.to_string())).unwrap_or(false)
    }

    // ------------------------------------------------------------- session

    pub(crate) fn current_session(&self) -> Session {
        let tabs: Vec<SessionTab> = self
            .tabs
            .iter()
            .filter(|t| !t.history.is_empty())
            .map(|t| SessionTab { history: t.history_strings(), sources: t.sources.clone(), index: t.index, pinned: t.pinned, title: t.title.clone() })
            .collect();
        let active_id = self.tab().map(|t| t.id);
        let active = self.tabs.iter().filter(|t| !t.history.is_empty()).position(|t| Some(t.id) == active_id).unwrap_or(0);
        Session { tabs, active }
    }

    fn save_session(&mut self) {
        self.session_dirty = false;
        self.session_saved = Instant::now();
        if !self.is_main_window() {
            return;
        }
        self.current_session().save(&self.profile.session_path());
    }

    fn save_cookies(&self) {
        if !self.options.private {
            self.profile.save_cookies(&self.cookies);
            let _ = self.engine.loader.fetcher.hsts.sync(&self.profile.hsts_path());
        }
    }

    /// Drop what is remembered of hosts that want HTTPS (all, or one site's):
    /// it says where the user has been.
    fn forget_hosts(&self, host: Option<&str>) {
        let hsts = &self.engine.loader.fetcher.hsts;
        match host {
            Some(host) => hsts.clear_host(host),
            None => hsts.clear(),
        }
        if !self.options.private {
            let _ = hsts.sync(&self.profile.hsts_path());
        }
    }

    fn save_zoom(&self) {
        if !self.options.private {
            self.zoom_levels.save(&self.profile.zoom_path());
        }
    }

    pub(crate) fn shutdown(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "android")]
        if self.parked.is_some() {
            self.close_private_window();
            return;
        }
        crash::mark_running(false);
        self.save_session();
        self.save_downloads();
        if !self.options.private {
            self.history.flush(&self.profile.history_path());
            if let Ok(mut ls) = self.engine.local_storage.lock() {
                let _ = ls.save();
            }
        }
        self.save_zoom();
        self.save_cookies();
        if let Some(p) = self.save_prompt.take() {
            let _ = p.reply.send(None);
        }
        if self.is_main_window() {
            let _ = std::fs::remove_file(self.profile.running_marker());
        }
        // Content threads exit when their handles are dropped.
        self.tabs.clear();
        event_loop.exit();
    }

    #[cfg(target_os = "android")]
    fn open_pending_web_links(&mut self) {
        // Android can dispatch an Intent before the first Resumed event.
        // Leave it queued until the launch link and session are restored.
        if self.window.is_none() { return; }
        if self.options.private {
            self.set_status("Links from other apps will open when you close the private window");
            return;
        }
        for url in android::take_pending_urls() {
            crash::event(format_args!("intent view"));
            let target = self.resolve_input(&url);
            self.new_tab(Some(&target), false);
        }
    }

    fn restore_sleeping_tabs(&mut self, session: &Session) {
        for st in &session.tabs {
            let idx = self.insert_discarded_tab(self.tabs.len());
            self.restore_tab_state_opt(idx, st, false);
        }
    }

    /// The retry itself panicked before the window was usable. Offer a
    /// built-in page and keep every saved entry, even with restore disabled.
    /// No web document runs until the user actually chooses its tab.
    #[cfg(any(test, target_os = "android"))]
    fn park_recovered_session(&mut self, pending: Vec<String>) {
        let mut session = Session::load(&self.profile.session_path());
        for url in self.launch_url.take().into_iter().chain(pending) {
            if let Some(mut url) = Url::parse_absolute(&url).filter(Url::is_http) {
                // A sleeping tab skips navigate_request, which normally
                // removes credentials before putting an address in history.
                url.username.clear();
                url.password.clear();
                session.tabs.push(SessionTab { history: vec![url.to_string()], ..Default::default() });
            }
        }
        self.restore_sleeping_tabs(&session);
        if let Some(home) = self.tabs.iter().position(|tab| tab.display_url() == "about:home") {
            self.activate_tab(home);
            self.focus_url_field();
        } else {
            self.new_tab(None, false);
        }
    }

    fn open_initial_tabs(&mut self) {
        #[cfg(target_os = "android")]
        if self.is_main_window() && self.start_urls.is_empty() {
            use crash::recovery::Start;
            match crash::recovery::start() {
                Start::Ordinary => {}
                Start::Restore => self.recovered_crash = true,
                Start::Park => {
                    self.park_recovered_session(android::take_pending_urls());
                    return;
                }
            }
        }
        let explicit: Vec<String> = std::mem::take(&mut self.start_urls).into_iter().map(|u| self.resolve_input(&u)).collect();
        if !explicit.is_empty() {
            for (i, u) in explicit.iter().enumerate() {
                match self.options.from_page.clone().zip(Url::parse(u)) {
                    Some((from, url)) => self.open_link_tab(self.active, Request::get(url).from_client(from), false),
                    None => { self.new_tab(Some(u), i > 0); }
                }
            }
        } else if self.is_main_window() && (self.settings.restore_session || self.recovered_crash || self.restore_after_background) {
            let session = Session::load(&self.profile.session_path());
            self.restore_sleeping_tabs(&session);
            // Only the active tab loads; the others wait to be shown.
            if !self.tabs.is_empty() {
                let a = session.active.min(self.tabs.len() - 1);
                if self.launch_url.is_some() {
                    // A link opens on top: every restored tab stays discarded.
                    self.active = a;
                } else {
                    self.activate_tab(a);
                }
            }
        }
        if self.tabs.is_empty() && self.launch_url.is_none() {
            let home = self.settings.homepage.clone();
            self.new_tab(Some(&home), false);
        }
        // A link from another app opens as a new active tab, after the
        // restored ones.
        if let Some(url) = self.launch_url.take() {
            let target = self.resolve_input(&url);
            let at = self.tabs.len();
            let idx = self.insert_tab_for(at, Url::parse(&target).as_ref());
            self.activate_tab(idx);
            self.navigate_tab(idx, &target, true);
        }
        if self.active >= self.tabs.len() {
            self.active = 0;
        }
        let a = self.active;
        if self.tabs[a].display_url() == "about:home" {
            self.focus_url_field();
        } else {
            self.ui_focus = UiFocus::Page;
        }
        if self.recovered_crash {
            self.push_toast("RabbitHole did not close properly last time — your tabs have been restored.".into());
        }
        if self.options.private {
            self.push_toast("Private window: history, cookies and site data are forgotten when it closes.".into());
        }
    }

    /// Any tab animating?
    fn animating(&self) -> bool {
        // The line under the toolbar is the active tab's; where there is a tab
        // bar each loading tab turns in it.
        let chrome = self.chrome();
        !chrome.fullscreen
            && if chrome.tab_bar().h > 0.0 { self.tabs.iter().any(|t| t.is_loading()) } else { self.tab().is_some_and(|t| t.is_loading()) }
    }

    /// The timer runs for the loading line under a phone's toolbar and for
    /// nothing else that changes with time.
    pub(crate) fn only_the_line_moves(&self) -> bool {
        let chrome = self.chrome();
        chrome.mobile && chrome.tab_bar().h <= 0.0 && self.animating()
            && !self.downloads_moved && self.toasts.is_empty() && self.scroll_anim.is_none() && self.button_press.is_none() && self.pull.is_none()
            && !self.show_stats && !self.settings.performance_overlay && self.popup_redraw.is_none() && !self.active_hanging()
    }

    /// The time to wake up at, with `wanted` counted from now: one that is
    /// set stays, or the events that come before it would put it off.
    fn arm_wakeup(&mut self, wanted: Option<Instant>) -> Option<Instant> {
        self.wake_at = wanted.map(|at| self.wake_at.map_or(at, |set| set.min(at)));
        self.wake_at
    }

    /// Is it time? Said once.
    fn wake_due(&mut self, now: Instant) -> bool {
        self.wake_at.take_if(|at| *at <= now).is_some()
    }

    /// Wake-up deadline for animations, banners and hang detection.
    fn next_wakeup(&self) -> Option<Instant> {
        if let Some(t) = self.suspended_at {
            return Some(t + Duration::from_secs(30) + Duration::from_millis(50));
        }
        let transient = self.status.as_ref().map(|(_, t)| t.elapsed() < Duration::from_secs(4)).unwrap_or(false) || !self.toasts.is_empty();
        // The "not responding" bar counts the seconds. (`FromContent::Hanging`
        // says when it is due: a page that is only busy needs no redraw.)
        let hanging = self.active_hanging();
        if self.scroll_anim.is_some() || self.zoom_anim.is_some() {
            Some(Instant::now() + Duration::from_millis(8))
        } else if self.show_stats {
            Some(Instant::now() + Duration::from_millis(50))
        } else if self.animating() || self.downloads_moved {
            // (Each step draws the whole window.)
            Some(Instant::now() + Duration::from_millis(100))
        } else if hanging || self.button_press.is_some() {
            // (A pending press moves its ring a step each time.)
            Some(Instant::now() + if self.button_press.is_some() { press::RING_STEP } else { Duration::from_millis(250) })
        } else if transient || self.session_dirty {
            Some(Instant::now() + Duration::from_millis(500))
        } else {
            None
        }
    }
}

/// How long a toast stays on screen.
pub(crate) const TOAST_LIFE: Duration = Duration::from_secs(5);

/// Page frames, video pictures, hover, scripts' state and scrolling, status
/// text, network events, console lines and embedded frame updates do not
/// change the toolbar. Titles, favicons and the loading state are part of its
/// cache key where it shows them. Any other message may (downloads,
/// settings...) and draws it again.
fn keeps_toolbar(event: &UserEvent) -> bool {
    if matches!(event, UserEvent::Perf(..)) {
        return true;
    }
    let UserEvent::Content { msg, .. } = event else { return false };
    #[cfg(target_os = "android")]
    if matches!(msg, FromContent::RemoteFrames(_) | FromContent::RemoteMessage(_)) {
        return true;
    }
    matches!(msg, FromContent::Frame(_) | FromContent::LayerProps { .. } | FromContent::VideoReady | FromContent::Hanging | FromContent::Hover { .. } | FromContent::State(_) | FromContent::TouchAck { .. } | FromContent::ScrollTo { .. } | FromContent::ScrollBy { .. } | FromContent::Status(_) | FromContent::Network(_) | FromContent::Console(_) | FromContent::Title(_) | FromContent::Favicon(_) | FromContent::Loading { .. } | FromContent::LoadSeen(_))
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "android")]
        self.forget_android_window();
        crash::event(format_args!("app resumed"));
        // Android destroys the native window whenever the app goes to the
        // background: a new surface is made for the same window.
        #[cfg(target_os = "android")]
        if let (Some(window), None) = (self.window.clone(), self.surface.as_ref()) {
            match softbuffer::Context::new(window.clone()).and_then(|c| softbuffer::Surface::new(&c, window.clone())) {
                Ok(s) => { self.surface = Some(s); self.surface_geometry = None; }
                Err(e) => log_error(&format!("could not recreate the surface: {e}")),
            }
            self.enter_foreground();
            self.request_redraw();
            return;
        }
        if self.window.is_some() {
            return;
        }
        let title = if self.options.private { "RabbitHole (Private)" } else { "RabbitHole" };
        let attrs = WindowAttributes::default()
            .with_title(title)
            .with_inner_size(LogicalSize::new(1200.0, 800.0))
            .with_min_inner_size(LogicalSize::new(400.0, 300.0));
        #[cfg(not(target_os = "android"))]
        let attrs = appicon::with_icon(attrs);
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                log_error(&format!("could not create window: {e}"));
                event_loop.exit();
                return;
            }
        };
        #[cfg(not(target_os = "android"))]
        appicon::set_dock_icon();
        let context = match softbuffer::Context::new(window.clone()) {
            Ok(c) => c,
            Err(e) => {
                log_error(&format!("could not create graphics context: {e}"));
                event_loop.exit();
                return;
            }
        };
        match softbuffer::Surface::new(&context, window.clone()) {
            Ok(s) => self.surface = Some(s),
            Err(e) => {
                log_error(&format!("could not create surface: {e}"));
                event_loop.exit();
                return;
            }
        }
        // On Android this would pop the soft keyboard up: it is shown when
        // a text field is tapped instead.
        #[cfg(not(target_os = "android"))]
        window.set_ime_allowed(true);
        self.set_os_dark(os_prefers_dark(Some(&window)));
        self.window = Some(window);
        #[cfg(target_os = "android")]
        self.presenter.cover(android::reveal_content);
        self.apply_theme();
        self.open_initial_tabs();
        #[cfg(target_os = "android")]
        self.open_pending_web_links();
        #[cfg(target_os = "android")]
        if self.hidden { self.enter_background("window made while hidden"); }
        self.request_redraw();
    }

    /// Android: the native window is gone (app in the background). Drop
    /// the surface and save state, since the process may be killed.
    #[cfg(target_os = "android")]
    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        self.forget_android_window();
        self.cancel_touch();
        self.sync_compositor(false);
        // The native window goes away when this returns: let the present
        // thread finish a frame it may still be copying (a queued job keeps
        // its own window reference, so the wait is bounded).
        self.presenter.drain(&mut self.canvas, true, std::time::Duration::from_millis(250));
        self.presenter.cover(android::reveal_content);
        self.surface = None;
        self.surface_geometry = None;
        self.enter_background("app suspended, surface lost");
    }

    /// Android `onLowMemory`: free what can be rebuilt.
    fn memory_warning(&mut self, _event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "android")]
        if android::take_trim_wake() { return; }
        crash::event(format_args!("memory warning"));
        self.log_memory("low memory");
        #[cfg(target_os = "android")]
        crash_native::persist_events(true);
        let no_surface = self.is_backgrounded();
        self.release_memory(no_surface);
        // Turning the screen off must not reload the page: the active tab
        // goes only when the process is still very large after the release
        // (the system kills the biggest process first).
        if no_surface {
            let ram = memlog::total_ram_kb().unwrap_or(4 << 20) as usize * 1024;
            let (used, _) = memlog::heap_in_use();
            if used > ram / 4 {
                self.discard_active_in_background("memory warning");
            } else {
                memlog::log_line(&format!("memory warning: keeping the active tab heap_used={}", memlog::fmt_mb(used)));
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        let t = Instant::now();
        #[cfg(target_os = "android")]
        if matches!(event, UserEvent::PresentDone) {
            self.presenter.unpark();
            self.request_redraw();
            return;
        }
        if !keeps_toolbar(&event) {
            self.toolbar_cache.invalidate();
        }
        match event {
            UserEvent::Content { window, tab_id, epoch, msg } => self.in_window(window, |app| {
                // A background script closing a parked tab cannot exit the activity.
                app.on_content(app.window.is_some().then_some(event_loop), tab_id, epoch, msg);
            }),
            #[cfg(target_os = "android")]
            UserEvent::PresentDone => {}
            UserEvent::Task(f) => f(self),
            UserEvent::Perf(window, snapshot) => {
                if window == self.window_number() { self.on_perf_snapshot(*snapshot); }
            }
            #[cfg(target_os = "android")]
            UserEvent::IsolationConfirmed => {
                if crate::lab::regular() && !self.options.private && !self.is_backgrounded() {
                    if android::save_isolation_change() {
                        self.shutdown(event_loop);
                    } else {
                        self.push_toast("Could not save site isolation. Current mode unchanged.".into());
                    }
                }
            }
            UserEvent::Intent => {
                #[cfg(target_os = "android")]
                self.open_pending_web_links();
            }
            UserEvent::Visibility => {
                #[cfg(target_os = "android")]
                if let Some(visible) = android::take_pending_visible() {
                    self.hidden = !visible;
                    if visible {
                        self.enter_foreground();
                    } else {
                        self.enter_background("app hidden");
                    }
                }
            }
            UserEvent::Back => {
                #[cfg(target_os = "android")]
                if android::take_pending_back() {
                    self.back_action();
                }
            }
            UserEvent::Trim => {
                #[cfg(target_os = "android")]
                if let Some(level) = android::take_pending_trim() {
                    crash::event(format_args!("trim memory level={level}"));
                    self.log_memory("trim");
                    crash_native::persist_events(true);
                    // The event loop sleeps while the app is hidden: a level may have
                    // waited until the user is back, who wants the page as it was.
                    self.apply_trim_to(level, self.is_backgrounded() && !android::coming_back());
                }
            }
        }
        self.stats.record("content message", t.elapsed());
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        #[cfg(target_os = "android")]
        {
            self.forget_android_window();
            self.tick_touch(event_loop);
        }
        #[cfg(not(target_os = "android"))]
        let _ = event_loop;
        if self.wake_due(Instant::now()) || matches!(cause, StartCause::ResumeTimeReached { .. }) {
            let line = self.only_the_line_moves();
            self.expire_toasts();
            self.tick_scroll();
            self.tick_pull();
            // (A hidden window does not paint.)
            self.downloads_moved = false;
            rabbithole_engine::script::perf::add(rabbithole_engine::script::perf::Counter::RedrawsTimer, 1);
            if line {
                self.line_due.set(true);
                self.ask_for_redraw();
            } else {
                self.request_redraw();
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.sync_scroll_held();
        self.sync_page_fullscreen();
        self.stats.report();
        self.check_background_memory();
        #[cfg(target_os = "android")]
        if memlog::debug_release_requested() {
            memlog::log_line("debug release requested (debug.rabbithole.release)");
            self.release_memory(self.is_backgrounded());
        }
        if self.session_dirty && self.session_saved.elapsed() >= SESSION_SAVE_EVERY {
            self.save_session();
        }
        #[cfg(target_os = "android")]
        self.tick_touch(event_loop);
        if self.hang_bar_outdated() {
            self.request_redraw();
        }
        self.expire_popup_notice(Instant::now());
        // (Not in the background, where nothing is painted.)
        let notice = self.popup_redraw.filter(|_| self.suspended_at.is_none() && !self.hidden);
        self.give_places_back();
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        let notice = notice.into_iter().chain(self.frames_rest_at());
        let resting = self.pack_resting_tabs();
        let wakeup = self.next_wakeup().into_iter().chain(notice).chain(resting).chain(self.pull_wakeup()).min();
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        let wakeup = wakeup.into_iter().chain(self.check_embedded_loads()).chain(self.expire_leaving()).min();
        let wakeup = self.arm_wakeup(wakeup);
        // Android waits for whole milliseconds, rounded down: a millisecond
        // more, not to wake just before the time and wait again.
        #[cfg(target_os = "android")]
        let wakeup = wakeup.map(|at| at + Duration::from_millis(1));
        #[cfg(target_os = "android")]
        let wakeup = match (wakeup, self.touch_wakeup()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match wakeup {
            Some(t) => event_loop.set_control_flow(ControlFlow::WaitUntil(t)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let t = Instant::now();
        #[cfg(target_os = "android")]
        if self.is_main_window() && !self.is_backgrounded() && matches!(&event,
            WindowEvent::Touch(winit::event::Touch { phase: winit::event::TouchPhase::Started, .. })
            | WindowEvent::MouseInput { state: winit::event::ElementState::Pressed, .. }
            | WindowEvent::KeyboardInput { is_synthetic: false, event: winit::event::KeyEvent {
                state: winit::event::ElementState::Pressed, repeat: false, ..
            }, .. })
        {
            crash::recovery::user_input();
        }
        // Redraws and touch moves (a drag scrolling the page) leave the chrome as it was.
        if !matches!(&event, WindowEvent::RedrawRequested | WindowEvent::Touch(winit::event::Touch { phase: winit::event::TouchPhase::Moved, .. })) {
            self.toolbar_cache.invalidate();
        }
        let kind = match &event {
            WindowEvent::RedrawRequested => "redraw",
            WindowEvent::KeyboardInput { .. } => "key",
            WindowEvent::MouseWheel { .. } => "wheel",
            WindowEvent::CursorMoved { .. } => "mouse move",
            WindowEvent::MouseInput { .. } => "click",
            WindowEvent::Resized(_) => "resize",
            _ => "window event",
        };
        match event {
            WindowEvent::CloseRequested => self.shutdown(event_loop),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                #[cfg(target_os = "android")]
                {
                    self.forget_android_window();
                    if matches!(event, WindowEvent::ScaleFactorChanged { .. }) {
                        self.dismiss_resized_popup();
                    }
                }
                self.scrollbar_drag = None;
                self.request_redraw();
            }
            WindowEvent::ThemeChanged(theme) => {
                self.set_os_dark(theme == winit::window::Theme::Dark);
            }
            WindowEvent::RedrawRequested => {
                if !self.frame_ready() {
                    return;
                }
                self.tick_scroll();
                self.tick_pull();
                self.redraw();
                if scrollstats::on() {
                    let (missing, share) = (self.missing_page_px(), self.missing_page_share());
                    self.stats.scroll.redraw(t.elapsed().as_secs_f32() * 1000.0, missing, share);
                }
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::KeyboardInput { event, .. } => {
                #[cfg(target_os = "android")]
                let event = {
                    let mut event = event;
                    android::normalize_key(&mut event);
                    event
                };
                self.by_hand = true;
                self.handle_key(&event, event_loop);
                self.by_hand = false;
            }
            WindowEvent::Ime(winit::event::Ime::Commit(text)) => self.handle_text_input(&text),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = position;
                self.handle_cursor_moved();
            }
            WindowEvent::CursorLeft { .. } => {
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                if let Some(tab) = self.tab() {
                    tab.send(ToContent::PointerLeave { mods: self.pointer_modifiers() });
                }
                self.hover_button = None;
                self.hover_tab = None;
                self.hover_plus = false;
                self.hover_bookmark = None;
                if let Some(tab) = self.tab_mut() {
                    if tab.hover_link.take().is_some() {
                        self.request_redraw();
                    }
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.by_hand = true;
                match state {
                    winit::event::ElementState::Pressed => self.handle_mouse_down(button, event_loop),
                    winit::event::ElementState::Released => self.handle_mouse_up(button, event_loop),
                }
                self.by_hand = false;
            }
            WindowEvent::MouseWheel { delta, .. } => self.handle_wheel(delta),
            #[cfg(target_os = "android")]
            WindowEvent::Touch(touch) => {
                self.by_hand = true;
                self.handle_touch(touch, event_loop);
                self.by_hand = false;
            }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            WindowEvent::Focused(true) => {
                if let Some(tab) = self.tab() { tab.embeds.resume_input(); }
            }
            WindowEvent::Focused(false) => {
                self.dismiss_network_prompt();
                #[cfg(target_os = "android")]
                self.cancel_touch();
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                {
                    if self.dropdown.as_ref().and_then(Menu::embedded_select).is_some() {
                        self.dropdown = None;
                        self.request_redraw();
                    }
                    if let Some(tab) = self.tab() { tab.embeds.cancel_input(); }
                }
                self.mouse_down = None;
                self.tab_drag = None;
                self.scrollbar_drag = None;
            }
            WindowEvent::DroppedFile(path) => {
                let url = format!("file://{}", path.display().to_string().replace('\\', "/"));
                let url = if url.starts_with("file:///") { url } else { url.replacen("file://", "file:///", 1) };
                let idx = self.active;
                self.navigate_tab(idx, &url, true);
            }
            _ => {}
        }
        self.stats.record(kind, t.elapsed());
    }
}

impl App {
    /// Follow the active page's fullscreen element: hide the toolbars, the
    /// system bars (Android) and lock the orientation it asked for. A
    /// page left in the background does not keep fullscreen.
    pub(crate) fn sync_page_fullscreen(&mut self) {
        #[cfg(target_os = "android")]
        if self.window.is_none() && self.hidden { return; }
        let active = self.active;
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            if (i != active || self.network_prompt.is_some()) && tab.state.fullscreen {
                tab.uncover();
            }
        }
        let covers = self.tabs.get_mut(active).is_some_and(tab::Tab::covers_window);
        let (on, orientation) = match self.tabs.get(active) {
            Some(t) if covers => {
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                let orientation = match t.state.orientation {
                    content::OrientationLock::None => t.embeds.fullscreen_orientation(),
                    own => own,
                };
                #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
                let orientation = t.state.orientation;
                (true, orientation)
            }
            _ => (false, content::OrientationLock::None),
        };
        if on == self.page_fullscreen && orientation == self.page_orientation {
            return;
        }
        let changed = on != self.page_fullscreen;
        nav_event(format_args!("sync_page_fullscreen on={on} orientation={orientation:?}"));
        self.page_fullscreen = on;
        self.page_orientation = orientation;
        #[cfg(target_os = "android")]
        {
            if changed {
                android::set_immersive(on);
            }
            android::set_orientation(orientation);
        }
        #[cfg(not(target_os = "android"))]
        if changed && !self.fullscreen {
            if let Some(w) = &self.window {
                w.set_fullscreen(if on { Some(Fullscreen::Borderless(None)) } else { None });
            }
        }
        self.ui_focus = self.page_focus();
        self.toolbar_cache.invalidate();
        self.request_redraw();
    }

    /// The user leaves the page's fullscreen: decided here and at once, also
    /// when the page does not answer.
    pub(crate) fn leave_page_fullscreen(&mut self) {
        if let Some(tab) = self.tab_mut() {
            tab.uncover();
        }
        self.fullscreen_exit_sent = Some(Instant::now());
        self.close_popups();
        self.sync_page_fullscreen();
    }

    /// Escape while the page covers the window leaves fullscreen before
    /// anything else sees the key. With a keyboard lock the page gets the
    /// key and holding it leaves.
    pub(crate) fn escape_leaves_fullscreen(&mut self, repeat: bool) -> bool {
        let locked = self.tab().is_some_and(|t| t.keyboard_locked());
        if !self.page_fullscreen || (locked && !repeat) {
            return false;
        }
        self.leave_page_fullscreen();
        true
    }

    pub(crate) fn toggle_fullscreen(&mut self) {
        self.fullscreen = !self.fullscreen;
        if let Some(w) = &self.window {
            w.set_fullscreen(if self.fullscreen { Some(Fullscreen::Borderless(None)) } else { None });
        }
        self.request_redraw();
    }
}

// ------------------------------------------------------------------ helpers

pub(crate) fn about_url() -> Url {
    about_page("blank")
}

pub(crate) fn about_page(name: &str) -> Url {
    Url { scheme: "about".to_string(), path: name.to_string(), opaque_path: true, ..Default::default() }
}

/// Report a fatal GUI error (stderr; logcat on Android).
fn log_error(msg: &str) {
    #[cfg(target_os = "android")]
    log::error!("{msg}");
    eprintln!("rabbithole: {msg}");
}

/// What one Back press does, in order of priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackStep {
    ExitFullscreen,
    ClosePopups,
    SavePrompt,
    CloseFind,
    FocusPage,
    /// The press repeats the one that just left fullscreen.
    Ignore,
    History,
    /// Close a tab a page opened in front of its own: back to that page.
    CloseTab,
    Background,
}

pub(crate) fn back_step(page_fullscreen: bool, popup: bool, save_prompt: bool, focus: UiFocus, can_go_back: bool, has_opener: bool, fullscreen_just_left: bool) -> BackStep {
    if page_fullscreen {
        BackStep::ExitFullscreen
    } else if popup {
        BackStep::ClosePopups
    } else if save_prompt {
        BackStep::SavePrompt
    } else if focus == UiFocus::Find {
        BackStep::CloseFind
    } else if focus != UiFocus::Page {
        BackStep::FocusPage
    } else if fullscreen_just_left {
        BackStep::Ignore
    } else if can_go_back {
        BackStep::History
    } else if has_opener {
        BackStep::CloseTab
    } else {
        BackStep::Background
    }
}

/// A second Back this soon after the one that left fullscreen is the same
/// press arriving twice (key repeat, key plus gesture): it must not also
/// go back in history.
const FULLSCREEN_BACK_GRACE: std::time::Duration = std::time::Duration::from_millis(700);

#[cfg(test)]
mod export_tests {
    use super::*;

    #[test]
    fn bookmarks_are_exported_where_the_user_can_open_them() {
        for phone in [false, true] {
            let mut app = snapshots::headless_app(if phone { "bookmarks-phone" } else { "bookmarks-desktop" });
            let id = app.next_tab_id;
            app.tabs.push(tab::Tab::new(id));
            let idx = app.tabs.len() - 1;
            let (own, public) = (app.profile.dir.join("own"), app.profile.dir.join("public"));
            for dir in [&own, &public] { std::fs::create_dir_all(dir).unwrap(); }
            app.settings.download_dir = own.display().to_string();
            app.public_folder_test = phone.then(|| public.clone());
            app.bookmarks.toggle("https://a.test/", "A page");
            app.save_bookmarks();
            app.handle_internal_action(idx, &Url::parse("rabbithole://bookmark/export").unwrap());
            let (there, not) = if phone { (&public, &own) } else { (&own, &public) };
            assert!(std::fs::read_to_string(there.join("bookmarks.html")).unwrap().contains("https://a.test/"));
            assert_eq!(std::fs::read_dir(not).unwrap().count(), 0, "one copy, phone: {phone}");
            if phone { assert!(app.status.as_ref().unwrap().0.starts_with("Saved bookmarks.html to ")); }
        }
    }

    /// The page may not write files, so its PDF comes to the browser, which
    /// saves it where the user can open it.
    #[test]
    fn the_pdf_of_a_page_is_saved_where_the_user_can_open_it() {
        for phone in [false, true] {
            let mut app = snapshots::headless_app(if phone { "pdf-phone" } else { "pdf-desktop" });
            let (own, public) = (app.profile.dir.join("own"), app.profile.dir.join("public"));
            for dir in [&own, &public] { std::fs::create_dir_all(dir).unwrap(); }
            let files = |dir: &PathBuf| std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().path()).collect::<Vec<_>>();
            app.settings.download_dir = own.display().to_string();
            app.public_folder_test = phone.then(|| public.clone());
            app.pdf = Some((7, 2, own.join("A page.pdf"), Vec::new()));
            // Not from another page, nor from the one that was there before.
            app.on_pdf(8, 2, b"other".to_vec(), Some(1));
            app.on_pdf(7, 1, b"other".to_vec(), Some(1));
            app.on_pdf(7, 2, b"%PDF".to_vec(), None);
            assert!(files(&own).is_empty() && files(&public).is_empty());
            app.on_pdf(7, 2, b"-1.4".to_vec(), Some(2));
            let (there, not) = if phone { (&public, &own) } else { (&own, &public) };
            assert_eq!(std::fs::read(there.join("A page.pdf")).unwrap(), b"%PDF-1.4");
            assert!(files(not).is_empty(), "one copy, phone: {phone}");
            assert!(app.status.as_ref().unwrap().0.starts_with(if phone { "Saved A page.pdf to " } else { "Saved PDF (2 pages): " }));
            // It is asked for each time.
            app.on_pdf(7, 2, b"more".to_vec(), Some(1));
            assert_eq!(files(there).len(), 1);
            app.pdf = Some((7, 2, own.join("Nothing.pdf"), Vec::new()));
            app.on_pdf(7, 2, Vec::new(), Some(0));
            assert!(files(there).len() == 1 && app.pdf.is_none() && app.status.as_ref().unwrap().0.starts_with("Could not save"));
        }
    }

    #[test]
    fn bookmarks_are_imported_from_a_file_or_as_pasted() {
        let mut app = snapshots::headless_app("bookmarks-import");
        let id = app.next_tab_id;
        app.tabs.push(tab::Tab::new(id));
        let idx = app.tabs.len() - 1;
        let html = "<DL><DT><H3>News</H3><DL><DT><A HREF=\"https://a.test/?x=1&amp;y=2\">A &amp; b</A></DL></DL>";
        let file = app.profile.dir.join("mine.html");
        std::fs::write(&file, html.replace("a.test", "file.test")).unwrap();
        let mut import = |name: &str, value: &str| {
            app.handle_internal_action(idx, &Url::parse(&format!("rabbithole://bookmark/import?{name}={}", pages::percent_encode(value))).unwrap());
            app.bookmarks.items.iter().map(|b| (b.url.clone(), b.title.clone(), b.folder.clone())).collect::<Vec<_>>()
        };
        let of = |url: &str, title: &str, folder: &str| (url.to_string(), title.to_string(), folder.to_string());
        import("path", &file.display().to_string());
        import("text", html);
        let all = import("text", "My list\r\nhttps://b.test/ B, of course\r\n  https://a.test/?x=1&y=2\njavascript:alert(1)\nfile:///etc/passwd\n");
        assert_eq!(all, [of("https://file.test/?x=1&y=2", "A & b", "News"), of("https://a.test/?x=1&y=2", "A & b", "News"), of("https://b.test/", "B, of course", "")]);
    }
}

#[cfg(test)]
mod back_step_tests {
    use super::*;

    #[test]
    fn fullscreen_takes_the_back_press_before_anything_else() {
        // Even with history to go back to, a popup or a prompt open.
        assert_eq!(back_step(true, true, true, UiFocus::Page, true, false, false), BackStep::ExitFullscreen);
        assert_eq!(back_step(true, false, false, UiFocus::Page, true, false, false), BackStep::ExitFullscreen);
    }

    #[test]
    fn without_fullscreen_back_goes_through_the_layers() {
        assert_eq!(back_step(false, true, false, UiFocus::Page, true, false, false), BackStep::ClosePopups);
        assert_eq!(back_step(false, false, true, UiFocus::Page, true, false, false), BackStep::SavePrompt);
        assert_eq!(back_step(false, false, false, UiFocus::Find, true, false, false), BackStep::CloseFind);
        assert_eq!(back_step(false, false, false, UiFocus::Page, true, false, false), BackStep::History);
        assert_eq!(back_step(false, false, false, UiFocus::Page, false, false, false), BackStep::Background);
        // A tab a page opened: its own history first, then the page before.
        assert_eq!(back_step(false, false, false, UiFocus::Page, true, true, false), BackStep::History);
        assert_eq!(back_step(false, false, false, UiFocus::Page, false, true, false), BackStep::CloseTab);
        assert_eq!(back_step(false, true, false, UiFocus::Page, false, true, false), BackStep::ClosePopups);
    }

    #[test]
    fn a_second_back_right_after_leaving_fullscreen_does_not_reach_the_history() {
        assert_eq!(back_step(false, false, false, UiFocus::Page, true, false, true), BackStep::Ignore);
        assert_eq!(back_step(false, false, false, UiFocus::Page, false, false, true), BackStep::Ignore);
        // Still fullscreen (the page has not answered yet): the exit is sent again.
        assert_eq!(back_step(true, false, false, UiFocus::Page, true, false, true), BackStep::ExitFullscreen);
    }
}

/// A Back, history or fullscreen step: kept in the crash event ring (and
/// in logcat on Android).
fn nav_event(args: std::fmt::Arguments<'_>) {
    #[cfg(target_os = "android")]
    if !crash::private_window() { log::info!("{args}"); }
    crash::event(args);
}

/// What to do about an `onTrimMemory` level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrimResponse {
    /// Trim caches; UI buffers go too when hidden. No tab is discarded.
    Caches,
    /// Also discard the least recently used background tabs.
    DiscardOldest,
    /// Also discard the background tabs.
    DiscardBackground,
    /// Also discard the active tab (hidden only).
    DiscardAll,
}

/// Levels: RUNNING_MODERATE 5, RUNNING_LOW 10, RUNNING_CRITICAL 15,
/// UI_HIDDEN 20 (sent on every hide, no pressure), BACKGROUND 40,
/// MODERATE 60, COMPLETE 80. Levels are thresholds: 10..20 is running
/// pressure, 20..40 only the UI-hidden notice, 40.. a cached process
/// that the system is trimming because memory is short.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn trim_response(level: i32, hidden: bool) -> TrimResponse {
    match level {
        ..10 | 20..40 => TrimResponse::Caches,
        10..15 => TrimResponse::DiscardOldest,
        15..20 | 40..80 => TrimResponse::DiscardBackground,
        _ if hidden => TrimResponse::DiscardAll,
        _ => TrimResponse::DiscardBackground,
    }
}

/// When an app out of view looks at the memory it holds.
const BACKGROUND_CHECK: Duration = Duration::from_secs(30);

/// Must a memory level wake the event loop of an app `stopped` for so long?
/// Android's sleeps once `BACKGROUND_CHECK` is over; until then that look takes
/// the level with it, and the page of a user who is soon back stays as it was.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn trim_must_wake(level: i32, stopped: Option<Duration>) -> bool {
    // (A second more: the look must be over, not about to start.)
    trim_response(level, true) != TrimResponse::Caches && stopped.is_some_and(|d| d > BACKGROUND_CHECK + Duration::from_secs(1))
}

#[cfg(test)]
mod trim_tests {
    use super::*;
    use TrimResponse::*;

    #[test]
    fn a_memory_level_wakes_the_app_only_after_its_own_look() {
        let s = |n| Some(Duration::from_secs(n));
        for level in [40, 60, 80] {
            assert!(trim_must_wake(level, s(40)), "level {level}");
            // In view, or about to look by itself.
            assert!(!trim_must_wake(level, None) && !trim_must_wake(level, s(5)) && !trim_must_wake(level, s(30)), "level {level}");
        }
        // Every hide sends this one.
        assert!(!trim_must_wake(20, s(40)));
    }

    #[test]
    fn every_android_level_maps_to_its_response() {
        // (level, visible, hidden)
        let table = [
            (5, Caches, Caches),                              // RUNNING_MODERATE
            (10, DiscardOldest, DiscardOldest),               // RUNNING_LOW
            (15, DiscardBackground, DiscardBackground),       // RUNNING_CRITICAL
            (20, Caches, Caches),                             // UI_HIDDEN
            (40, DiscardBackground, DiscardBackground),       // BACKGROUND
            (60, DiscardBackground, DiscardBackground),       // MODERATE
            (80, DiscardBackground, DiscardAll),              // COMPLETE
        ];
        for (level, visible, hidden) in table {
            assert_eq!(trim_response(level, false), visible, "level {level} visible");
            assert_eq!(trim_response(level, true), hidden, "level {level} hidden");
        }
    }

    #[test]
    fn levels_between_the_constants_follow_their_threshold() {
        for hidden in [false, true] {
            assert_eq!(trim_response(0, hidden), Caches);
            assert_eq!(trim_response(9, hidden), Caches);
            assert_eq!(trim_response(14, hidden), DiscardOldest);
            assert_eq!(trim_response(19, hidden), DiscardBackground);
            assert_eq!(trim_response(25, hidden), Caches);
            assert_eq!(trim_response(39, hidden), Caches);
            assert_eq!(trim_response(50, hidden), DiscardBackground);
            assert_eq!(trim_response(79, hidden), DiscardBackground);
        }
        assert_eq!(trim_response(100, true), DiscardAll);
    }
}

#[cfg(test)]
mod new_tab_toast_tests {
    use super::snapshots::{headless_app, lock};

    #[test]
    fn opening_in_a_new_tab_shows_one_toast_even_when_repeated() {
        let _g = lock();
        let mut app = headless_app("newtab-toast");
        app.toast_new_tab();
        app.toast_new_tab();
        let n = app.toasts.iter().filter(|(t, _)| t == "Opened in a new tab").count();
        assert_eq!(n, 1);
    }
}
