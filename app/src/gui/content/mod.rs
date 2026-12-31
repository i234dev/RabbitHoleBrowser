//! Content threads: every tab's engine and page live on a thread of their
//! own for the tab's whole life, so nothing a page does (parsing, style,
//! layout, scripts, timers) can freeze the window.
//!
//! The UI thread talks to a tab through a [`ContentHandle`]: it sends
//! [`ToContent`] messages (navigation, input, scrolling, resizing, console
//! evaluation, ...) and receives [`FromContent`] messages through a sink
//! callback (rasterized [`Frame`]s, title, URL, cursor, console lines,
//! navigation requests, dialogs, ...). Nothing here depends on the window
//! system, so the protocol is tested headlessly (see `tests.rs`).
//!
//! Frames are painted taller than the viewport (an overscan margin above
//! and below), so the UI can scroll the last frame immediately while the
//! content thread is busy and catch up later.

mod detail;
pub(in crate::gui) mod far;
pub(crate) mod cpu_filters;
mod frame;
pub(in crate::gui) mod hang;
mod numbers;
mod tile_store;
mod tiled;
pub(crate) use tiled::note_still;
mod tiled_layers;
mod tiled_scrollers;
pub(crate) mod tiles;
pub(crate) mod animated;
mod worker;
#[cfg(target_os = "android")]
pub(in crate::gui) use worker::embedded_keyboard_scroll;

#[cfg(test)]
pub(in crate::gui) mod tests;

/// This process sends frames to another one that cannot take tiles.
#[allow(dead_code)]
pub(crate) fn disable_tile_transport() {
    tiled::disable_transport();
}

pub use tile_store::{Delta as TileDelta, TileDamage, TileStore};
pub use tiles::{LayerInfo, LayerTree, TileBuf, TileData, TileKey, TileLayerKind, TileUpdate, TiledFrame};
pub(crate) use frame::clip_ints;
pub use frame::{container_covers, Backdrop, Frame, PictureSource, PixelData, PixelSource, Pixels, RemoteVideo, VideoLayer};

#[cfg(any(test, target_os = "android"))]
pub(super) use frame::MobileLayerBudget;
#[cfg(test)]
pub(crate) use frame::MOBILE_LAYER_BYTES;

use rabbithole_js::StopSignal;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rabbithole_engine::dom::NodeId;
use rabbithole_engine::field_menu::{FieldEdit, FieldMenu};
use rabbithole_engine::ime::{ImeEdit, TextInput};
use rabbithole_engine::gfx::{Image, Rect};
use rabbithole_engine::net::{Request, Url};
use rabbithole_engine::{LocalStorage, Loader, Modifiers, PhoneLayout, PhoneViewport, Viewport};
use super::browsing_context::{BlankOrigin, WindowBinding};
use crate::profile::EntrySource;

use crate::gui::loader::{DownloadEvent, LoadResult};

/// Size of a tab's page area.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewSize {
    /// CSS viewport.
    pub viewport: Viewport,
    /// Device pixels per CSS pixel, as reported to the document.
    pub device_scale: f32,
    /// Raster pixels per CSS pixel. A large embedded document may use
    /// a smaller surface while retaining its CSS viewport and density.
    pub scale: f32,
    /// Raster size in pixels.
    pub width: u32,
    pub height: u32,
    /// The whole display in device pixels, when the embedder knows it
    /// (`screen.width`, `device-width`); `None` = the page area stands for it.
    pub screen: Option<(u32, u32)>,
    /// Layout scale relative to the device density. Only top-level mobile
    /// views have one. A wide document can start below one.
    pub viewport_meta: Option<f32>,
}

/// Limit explicit viewport magnification to what the raster supports.
pub fn layout_zoom_at(zoom: f32, scale: f32) -> f32 {
    PhoneViewport::layout_zoom_at(zoom, scale)
}

impl ViewSize {
    /// View of `width × height` device pixels at `scale`.
    pub fn new(width: u32, height: u32, scale: f32) -> ViewSize {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let (width, height) = (width.max(1), height.max(1));
        ViewSize { viewport: Viewport { width: (width as f32 / scale).max(1.0), height: (height as f32 / scale).max(1.0) }, device_scale: scale, scale, width, height, screen: None, viewport_meta: None }
    }

    /// The same view on a display of `width × height` device pixels.
    pub fn with_screen(mut self, width: u32, height: u32) -> ViewSize {
        self.screen = (width > 0 && height > 0).then_some((width, height));
        self
    }

    /// Unscaled area of a top-level mobile page. Frames use their own box.
    fn phone_area(self) -> PhoneViewport {
        PhoneViewport {
            width: self.width, height: self.height, device_scale: self.device_scale,
            screen: self.screen_css(),
        }
    }

    fn phone(self) -> Option<PhoneViewport> {
        self.viewport_meta.map(|_| self.phone_area())
    }

    fn with_phone_layout(mut self, layout: PhoneLayout) -> ViewSize {
        self.scale = layout.scale;
        self.viewport = layout.viewport;
        self.viewport_meta = Some(layout.zoom);
        self
    }

    /// The page's explicit layout scale, for example initial-scale=2.
    pub fn with_viewport_meta(self, zoom: f32) -> ViewSize {
        self.with_phone_layout(self.phone_area().layout(false, zoom))
    }

    /// How far a relative gesture can zoom in from the reduced picture.
    /// The compositor accepts at most ten times the base raster scale.
    pub fn relative_max(self, max: f32) -> f32 {
        (max / self.viewport_meta.unwrap_or(1.0).min(1.0)).min(10.0)
    }

    pub fn with_wide_viewport(self) -> ViewSize {
        self.with_phone_layout(self.phone_area().layout(true, 1.0))
    }

    /// A navigation starts at the device width even if the previous page
    /// was magnified or shown at a reduction.
    fn for_navigation(self) -> ViewSize {
        if self.viewport_meta.is_some() { self.with_viewport_meta(1.0) } else { self }
    }

    fn for_page(self, page: &rabbithole_engine::Page) -> ViewSize {
        if let Some(layout) = page.phone_layout() {
            self.with_phone_layout(layout)
        } else if self.viewport_meta.is_some_and(|zoom| zoom < 1.0) {
            // An old resize message must not shrink a generated document.
            self.for_navigation()
        } else {
            self
        }
    }

    /// The display in CSS pixels, rounded up as Chrome reports it.
    pub fn screen_css(&self) -> Option<(f32, f32)> {
        self.screen.map(|(w, h)| ((w as f32 / self.device_scale - 1e-3).ceil().max(1.0), (h as f32 / self.device_scale - 1e-3).ceil().max(1.0)))
    }
}

/// Browser settings that affect pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentSettings {
    pub javascript: bool,
    pub images: bool,
    pub block_trackers: bool,
    /// Sites where blocking is off (registrable domains).
    pub adblock_allowed: std::collections::BTreeSet<String>,
    /// Sites where video may start without a tap (registrable domains).
    pub autoplay_allowed: std::collections::BTreeSet<String>,
    /// Sites whose overlays are removed without being asked, with the rules
    /// of each.
    pub overlays: std::collections::BTreeMap<String, String>,
    /// `Accept-Language` header.
    pub accept_language: String,
    /// Where downloads go.
    pub download_dir: PathBuf,
    /// Ask where to save each download.
    pub ask_download: bool,
    /// Automatic handling of cookie-consent dialogs.
    pub consent: crate::autocookies::ConsentPolicy,
    /// The "Tiled rendering (experimental)" setting.
    pub tiles: bool,
    /// Pages see that the reader prefers dark (not those in a frame, which
    /// follow their element: [`ToContent::Theme`]).
    pub dark: bool,
}

impl ContentSettings {
    pub fn new(javascript: bool, images: bool, block_trackers: bool) -> ContentSettings {
        ContentSettings {
            javascript,
            images,
            block_trackers,
            adblock_allowed: Default::default(),
            autoplay_allowed: Default::default(),
            overlays: Default::default(),
            accept_language: "es-ES,es;q=0.9,en;q=0.8".into(),
            download_dir: std::env::temp_dir(),
            ask_download: false,
            consent: crate::autocookies::ConsentPolicy::default(),
            tiles: true,
            dark: false,
        }
    }
}

/// A node of the DOM tree shown in the devtools Elements view.
#[derive(Debug, Clone, PartialEq)]
pub struct DomRow {
    pub node: NodeId,
    pub depth: usize,
    /// `<div id="a" class="b">` or `"text…"`.
    pub label: String,
    pub is_text: bool,
}

/// Details of the inspected element.
#[derive(Debug, Clone, Default)]
pub struct NodeDetails {
    pub node: Option<NodeId>,
    /// Computed style (property, value).
    pub styles: Vec<(String, String)>,
    /// Attributes.
    pub attrs: Vec<(String, String)>,
}

/// A key press or release for the page (`key` uses DOM `KeyboardEvent.key`
/// names: "a", "Enter", "ArrowDown", " ", ...).
#[derive(Debug, Clone, Default)]
pub struct KeyInput {
    pub key: String,
    pub code: String,
    /// Text the key types (None for named keys and shortcuts).
    pub text: Option<String>,
    pub mods: Modifiers,
    pub repeat: bool,
    pub pressed: bool,
    /// Clipboard contents for a paste shortcut (read on the UI thread).
    pub clipboard: Option<String>,
}

/// The text field of a document that has the keyboard.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldText {
    /// Another number for each field that gets it.
    pub field: u64,
    /// The last edit of the on-screen keyboard that `input` includes.
    pub session: u64,
    pub n: u32,
    pub input: TextInput,
}

/// Messages from the UI thread to a content thread.
#[derive(Debug, Clone)]
pub enum ToContent {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    RemoteLoaded { id: u64, navigation: u64, document: u64 },
    /// A redirect ended the navigation of a form of this page: report it.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    FormRefused(rabbithole_engine::net::csp::RefusedForm),
    /// The browser's answer to which policy features this embedded document
    /// got from the frames above; sent before its response.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    FrameGrant(rabbithole_engine::FeatureSet),
    /// The document in this remote frame is (or no longer is) fullscreen:
    /// its element here follows.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    RemoteFullscreen { id: u64, navigation: u64, on: bool },
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    RemoteMessage { message: rabbithole_engine::RemoteMessage, origin: String },
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    RemoteSiblings { origin: String, peers: Vec<rabbithole_engine::RemoteSibling> },
    /// An embedded document far from the viewport (or in a background tab):
    /// no animation ticks, timers in one-second batches. Unlike `SetActive`,
    /// an empty clip does not throttle.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    Throttle(bool),
    /// The UI shows pages through a compositor (the GPU one, `RH_GPU`) that
    /// moves and fades animated layers by itself: the content thread may
    /// rasterize an element whose animation changes only its transform and
    /// opacity once, into a layer of its own, and send
    /// [`FromContent::LayerProps`] on each tick instead of frames. Off by
    /// default; off again, the content repaints such elements normally.
    Compositor(bool),
    /// Load a URL (already checked by the UI: no internal schemes).
    Navigate { request: Request, push_history: bool },
    /// A real top-level proxy command; only its owning context may consume it.
    ContextNavigate { id: u64, ticket: u64, request: Request, replace: bool, blank: Option<BlankOrigin>, javascript_origin: Option<String> },
    ContextMessage { id: u64, ticket: u64, message: rabbithole_engine::script::WindowMessage },
    /// Show generated HTML (internal pages) as if loaded from `url`.
    LoadHtml { html: String, url: Url, push_history: bool },
    /// Back/forward to another session history entry of the current
    /// document (fragment or `pushState` entry): no reload.
    TraverseSameDocument(Url),
    /// Cancel the load in progress.
    Stop,
    /// Browsing data was cleared: drop what this document cached of it.
    ForgetStorage,
    /// The form state of the history entry about to be loaded from `url`,
    /// sent before its `Navigate`.
    RestoreForm { url: Url, controls: Vec<rabbithole_engine::SavedControl> },
    /// The UI leaves fullscreen (Back, system gesture): the page's
    /// fullscreen elements are unfullscreened and `fullscreenchange` fires.
    ExitFullscreen,
    /// Back on a phone: close the dialog, popover or close watcher on top.
    CloseRequest,
    /// The system is short of memory (or the app went to the background):
    /// drop paint caches and unreferenced shared images, collect script
    /// garbage. The next paint rebuilds what was dropped.
    TrimMemory,
    /// A load finished: collect script garbage, give free allocator chunks
    /// back (Android).
    Settle,
    /// Log what this tab holds (diagnostics, `rh-mem` lines).
    MemReport(&'static str),
    Resize(ViewSize),
    /// The tab became visible (frames are only painted while active).
    SetActive(bool),
    /// The page scroll position (CSS px) set by the UI.
    Scroll { x: f32, y: f32 },
    /// The part of the layout viewport the screen shows, changed by two
    /// fingers or by moving over a zoomed page: a scale of 1 or more and an
    /// offset in CSS px. While `pinching` the UI scales the picture it has;
    /// after it a sharp one is painted.
    VisualViewport { scale: f32, x: f32, y: f32, pinching: bool },
    /// To a frame of another process on a zoomed page: how much the page is
    /// magnified (1: not) and what is on screen of this frame's viewport (CSS px).
    Sharpen { scale: f32, seen: Rect },
    /// A double tap at a viewport point (CSS px): what block is there?
    BlockAt { x: f32, y: f32 },
    /// Pointer at viewport CSS coordinates (may be outside the page area
    /// during a drag, clamped by the UI).
    PointerMove { x: f32, y: f32, mods: Modifiers },
    /// The pointer left the page (touch lifted or turned into a scroll):
    /// clears the hover state.
    PointerLeave { mods: Modifiers },
    PointerDown { x: f32, y: f32, button: u8, mods: Modifiers, click_count: u8 },
    /// `inside` = released over the page area.
    PointerUp { x: f32, y: f32, button: u8, mods: Modifiers, inside: bool },
    /// Wheel over a scroll container, or over a page with `wheel`
    /// listeners: a `wheel` event first; unless cancelled the container
    /// scrolls (or the page: `ScrollBy` back to the UI). `scrolled`: the UI
    /// already scrolled the page (only passive listeners: just notify).
    /// `precise`: a device pixel step that must remain immediate when
    /// passed back to the page, including trackpad momentum.
    Wheel { x: f32, y: f32, dx: f32, dy: f32, mods: Modifiers, scrolled: bool, precise: bool },
    /// A touch drag or fling step over an inner scroll container (touch
    /// scrolling never dispatches `wheel` events): the container under
    /// (x, y) scrolls by (dx, dy) CSS px, or `ScrollBy` goes back to the
    /// UI when it cannot move.
    TouchScroll { x: f32, y: f32, dx: f32, dy: f32 },
    /// One finger event at viewport CSS point (x, y): the page sees pointer
    /// and touch events. `seq` numbers the finger's messages; a cancelable
    /// `Start` or `Move` is answered with `FromContent::TouchAck`.
    Touch { seq: u32, phase: TouchPhase, id: u32, x: f32, y: f32, mods: Modifiers, cancelable: bool },
    /// Something drives the user's scroll (a finger, a grabbed scrollbar, a
    /// fling, a wheel animation), or no longer does: only then do scrollers
    /// snap and fire `scrollend`.
    ScrollHeld(bool),
    /// The finger let go of an inner scroller with a flick that carries it
    /// (dx, dy) CSS px further: one that snaps goes to its position by itself
    /// and leaves out the steps that follow. Zero: a finger stops the flick.
    ScrollFling { dx: f32, dy: f32 },
    /// The browser took the finger's gesture (a pan): the page sees
    /// `pointercancel`; touch events go on without a way to cancel them.
    TouchPointerCancel { id: u32, mods: Modifiers },
    Key(KeyInput),
    /// Text typed through the IME.
    Text(String),
    Find(String),
    FindStep(isize),
    FindClose,
    SelectOption { node: NodeId, index: usize },
    CopySelection,
    /// What the user chose in the menu of a text field.
    EditField(FieldEdit),
    /// An edit of the on-screen keyboard, the `n`th since it began to write
    /// (`session`), for the field the page told of as `field`.
    Ime { field: u64, session: u64, n: u32, edit: ImeEdit },
    /// Evaluate a console line.
    Eval(String),
    JavascriptUrl(Url),
    /// Show the page's readable text (about:text).
    ShowText { push_history: bool },
    /// Read the manifest and icon links ("Add to home screen").
    ShortcutLinks,
    /// The user wants what lies over the page away from it, answered with
    /// `FromContent::OverlaysDone` under the same number. `load`: the document
    /// it is said of, by the number of its `FromContent::Committed`; another
    /// is left alone, without an answer. `anyway`: also what cannot be looked
    /// at whole.
    RemoveOverlays { ask: u32, load: u32, anyway: bool },
    /// The user wants it back, in document `load`.
    ShowOverlays { load: u32 },
    /// Show the reader view (about:reader?url=source) of the page at `source`.
    /// `client`: who asked, the user only when the browser's own UI did.
    ShowReader { source: Url, push_history: bool, client: rabbithole_engine::net::Initiator },
    Settings(ContentSettings),
    /// The color scheme of the element that embeds this document.
    Theme(bool),
    /// Render the page to a PDF file.
    PrintPdf,
    /// Send the DOM tree (devtools Elements view).
    InspectTree,
    /// Snapshot the complete current document as HTML for Elements Copy all.
    CopyElements,
    /// Send the details of a node (and outline it on the page).
    InspectNode(Option<NodeId>),
    /// Inspect the element at a viewport point (context menu "Inspect").
    InspectAt { x: f32, y: f32 },
    /// Save the URL to disk (save link / image as).
    SaveUrl(Url),
    Shutdown,
    /// Panic on the content thread (tests of the crash recovery, and the
    /// typed `about:crashes?tabpanic` trigger).
    Crash,
    /// Tests: paint at every scroll message, as before pixel reuse, to
    /// compare what the UI shows ahead of a repaint with the repaint.
    #[cfg(test)]
    RepaintEveryScroll,
    /// Tests: answer `Ok` once everything sent before has been handled and
    /// nothing that would change the frame is left to do; after every turn
    /// that is not there yet, answer `Err` with what is left. With `timers`
    /// false, pending timers and animation frames do not count.
    #[cfg(test)]
    TestIdle { reply: std::sync::mpsc::Sender<Result<(), &'static str>>, timers: bool },
    /// Tests: the page takes touch input as on Android (`touch_compat`).
    #[cfg(test)]
    TestTouchCompat,
    /// Tests: hand a picture to the video with this id (in the first frame
    /// when `in_frame`), as a decoder would.
    #[cfg(test)]
    TestVideoFrame { id: String, in_frame: bool, phase: u8 },
}

/// The step of a finger a `ToContent::Touch` message reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchPhase {
    Start,
    Move,
    End,
    Cancel,
}

/// What the UI should know about the page to route input.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PageState {
    /// A text control is being edited (keys type into it).
    pub editing: bool,
    /// Scripts listen to key events (keys must go through the page).
    pub key_listeners: bool,
    /// An element has keyboard focus.
    pub focused: bool,
    /// A focused control whose own layout box is visible in an embedded
    /// document. The browser independently checks its composed surface.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub focus_control: Option<(NodeId, Rect)>,
    /// Scripts listen for `wheel` (`wheel_blocking`: with a listener that
    /// may cancel it, so the UI must let the page decide before scrolling).
    pub wheel_listeners: bool,
    pub wheel_blocking: bool,
    /// A touch listener that may cancel (or a `touch-action` other than
    /// `auto`) decides who owns a gesture, so the UI waits for the page's
    /// answer (`FromContent::TouchAck`) before it scrolls.
    pub touch_blocking: bool,
    /// Scripts listen for touch or pointer events: a browser-owned pan still
    /// reports its moves.
    pub touch_listeners: bool,
    /// The root or body has `overflow: hidden` (or `clip`) along x / y:
    /// the user cannot scroll the page that way (scripts still can).
    pub scroll_lock_x: bool,
    pub scroll_lock_y: bool,
    /// `overscroll-behavior-y` of the root or body keeps a pull past the top
    /// of the page from reloading it.
    pub overscroll_kept: bool,
    pub has_selection: bool,
    /// Keyboard scrolling would start in an inner scroll container (the
    /// last pressed element is inside one): scroll keys go to the page.
    pub inner_scroll_target: bool,
    /// Requests the blocker refused in this tab since its last navigation.
    pub blocked: u64,
    /// An element of the page (or of a frame in it) is fullscreen: the UI
    /// hides its toolbars and the system bars.
    pub fullscreen: bool,
    /// A media player is live in the document or a frame in it.
    pub media: bool,
    /// The screen orientation the fullscreen page locked.
    pub orientation: OrientationLock,
    /// The fullscreen page asked for the keyboard (`keyboardLock`): Escape
    /// goes to it, holding it leaves fullscreen.
    pub keyboard_lock: bool,
    /// A control or editable element of the document (or of a frame in it)
    /// holds what the user entered and has not submitted.
    pub typed: bool,
    /// Sound may be coming out of the document or a frame in it.
    pub audible: bool,
    /// The largest pinch zoom the page's `viewport` meta allows (0: the
    /// default). See `Tab::max_zoom`.
    pub zoom_max: f32,
    /// The smallest scale, and the one the page opens with (0 = not known yet).
    pub zoom_min: f32,
    pub zoom_initial: f32,
    /// So much narrower than the screen the page wants to be laid out.
    pub zoom_layout: f32,
    /// Top-level phone HTML with no viewport tag. The browser fits this
    /// layout to its own page area, including after a rotation.
    pub wide_viewport: bool,
    /// The page scrolls itself when it is gone back to
    /// (`history.scrollRestoration`).
    pub manual_scroll: bool,
    /// Something the page has is not shown (`overlays`).
    pub overlays_removed: bool,
    /// The viewport meta does not rule out double-tap zoom.
    pub double_tap: bool,
    /// Something in the page closes when the user asks (`CloseRequest`).
    pub closable: bool,
}

impl PageState {
    /// Discarding the page would lose what the user typed or stop its sound.
    pub fn holds_user_work(&self) -> bool {
        self.typed || self.audible
    }

    /// The window does not heed viewport metas: the page says nothing of its zoom.
    pub fn leave_zoom(&mut self) {
        self.wide_viewport = false;
        (self.zoom_max, self.zoom_min, self.zoom_initial, self.zoom_layout) = (0.0, 0.0, 0.0, 0.0);
    }
}

/// `screen.orientation.lock()` keywords.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OrientationLock {
    #[default]
    None,
    Any,
    Natural,
    Landscape,
    LandscapePrimary,
    LandscapeSecondary,
    Portrait,
    PortraitPrimary,
    PortraitSecondary,
}

impl OrientationLock {
    const ALL: [OrientationLock; 9] = [Self::None, Self::Any, Self::Natural, Self::Landscape, Self::LandscapePrimary, Self::LandscapeSecondary, Self::Portrait, Self::PortraitPrimary, Self::PortraitSecondary];

    /// Wire code (position in `ALL`).
    pub fn code(self) -> u8 {
        Self::ALL.iter().position(|&o| o == self).unwrap_or(0) as u8
    }

    pub fn from_code(code: u8) -> Self {
        Self::ALL.get(code as usize).copied().unwrap_or_default()
    }

    pub fn parse(keyword: Option<&str>) -> Self {
        match keyword {
            Some("any") => Self::Any,
            Some("natural") => Self::Natural,
            Some("landscape") => Self::Landscape,
            Some("landscape-primary") => Self::LandscapePrimary,
            Some("landscape-secondary") => Self::LandscapeSecondary,
            Some("portrait") => Self::Portrait,
            Some("portrait-primary") => Self::PortraitPrimary,
            Some("portrait-secondary") => Self::PortraitSecondary,
            _ => Self::None,
        }
    }
}

/// What came of a wish to remove what lies over the page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverlaysDone {
    pub hidden: bool,
    /// The page could not be scrolled and now can.
    pub freed: bool,
    /// A cookie dialog was hidden, without an answer to it.
    pub consent: bool,
    /// What was hidden is to be asked about each time.
    pub once: bool,
    /// Why nothing was done, when there is something.
    pub left: Option<rabbithole_engine::overlays::Left>,
}

/// Messages from a content thread to the UI thread.
#[derive(Debug, Clone)]
pub enum FromContent {
    /// The next bytes of the PDF of the page that was asked for (the page may
    /// not write files); with the last ones, how many pages it has, or none if
    /// there was nothing to print.
    Pdf { bytes: Vec<u8>, pages: Option<u32> },
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    RemoteFrames(crate::gui::ipc::embedding::Snapshot),
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    RemoteMessage(rabbithole_engine::RemoteMessage),
    Frame(Frame),
    /// New compositor properties for the `Animated` layers of frame `seq`
    /// (layer ids of its tile tree). Nothing else changed since that frame.
    LayerProps { seq: u64, props: Vec<(u16, tiles::LayerProps)> },
    VideoReady,
    /// The hidden page let go of its raster memory: its transport may give the
    /// shared buffers back as well (never crosses to the browser).
    RasterReleased,
    /// No frame of tiles for a while: the transport may give back the buffers
    /// it has to spare (never crosses to the browser).
    RasterQuiet,
    /// A release on the play button of a blocked video was handled by the
    /// page without starting the video: the UI drops its pressed state.
    PressRejected,
    /// The page's answer to a cancelable `Touch` `Start` or `Move`:
    /// whether a listener cancelled it, and the effective `touch-action`
    /// bits at the touch point (see `touch::TOUCH_ACTION_*`). `listening`:
    /// a listener that may cancel hears this finger, also one added by the
    /// page while it handled this message.
    TouchAck { seq: u32, prevented: bool, touch_action: u8, listening: bool },
    /// A new document replaced the old one (first paint follows). `opaque`:
    /// its origin is, whatever its address (a sandboxed response).
    Committed { load: u32, url: Url, title: String, push_history: bool, source: EntrySource, opaque: bool },
    /// Load progress after the commit (None = finished).
    Loading { load: u32, phase: Option<&'static str> },
    /// The page has read the message that starts or ends a load with this
    /// number (see [`Loads`]). What it sent before is of an earlier load.
    LoadSeen(u32),
    Title(String),
    /// Same-document navigation (fragment links and fragment navigations
    /// by scripts, `pushState`/`replaceState`): the document stays.
    UrlChanged { url: Url, push_history: bool },
    /// `history.back()`/`forward()`/`go(n)` from the page, to entries of
    /// other documents: the UI traverses its back/forward list.
    HistoryGo(i32),
    /// The page's scripts already moved `delta` entries within its own
    /// document, now at `url`: the UI follows without reloading.
    HistoryTraversed { delta: i32, url: Url },
    Favicon(Option<Arc<Image>>),
    Hover { cursor: &'static str, link: Option<Url> },
    State(PageState),
    Console(Vec<(String, String)>),
    EvalResult(String),
    /// The page asks to navigate (links, forms, scripts); the UI routes it
    /// (internal pages, new tabs) and answers with `ToContent::Navigate`.
    Navigate { request: Request, push_history: bool },
    /// A frame's document of another site changed its `window.name`, which
    /// the next one of the frame gets.
    FrameName(String),
    /// The browser's forwarder stopped a context navigation before IPC.
    ContextHandoff { site: String, command: ToContent },
    /// The tab has been busy with one task for `HANG_AFTER`, said once per
    /// task: the UI may be asleep and has a bar to draw. Browser only.
    Hanging,
    OpenTab(Request),
    /// An embedded document sends the whole tab to another address (a link
    /// with `target=_top`). The browser asks for a press, or the sandbox.
    NavigateTop(Request),
    /// A service worker answered the navigation the browser sent with a
    /// redirect to `url`, a site this process is not for. The browser makes
    /// the request for it (a renderer sends this, and the UI never sees it).
    Redirected { load: u32, url: Url, referrer_policy: rabbithole_engine::net::ReferrerPolicy },
    /// The navigation ended without a document (a download, or a response
    /// without content): what the tab showed stays.
    NoDocument { load: u32 },
    /// A navigation the browser asked for itself has its answer (never sent by
    /// a renderer).
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    Arrived(crate::gui::ipc::host::early::Arrived),
    /// A server asks who the user is (never sent by a renderer).
    SignIn(crate::gui::auth::SignIn),
    /// A browser-side local network permission request. Never on the wire.
    NetworkAccess(crate::gui::local_network::Message),
    /// The browser blocked a window (never sent by a renderer): the request of
    /// a frame, or none when the context registry has the details.
    PopupBlocked(Option<Request>),
    OpenContext(u64),
    FocusContext(u64),
    CloseContext(u64),
    Dialog(String),
    /// The page scrolled itself (scripts, find, focus, keys).
    ScrollTo { x: f32, y: f32 },
    /// The page scrolled to bring this document rectangle into its viewport
    /// for the user (find, focus): a zoomed screen moves to it as well.
    Reveal(Rect),
    /// A script moved the visual viewport of its zoomed page inside the layout
    /// viewport (`scrollIntoView`, `focus`).
    VisualTo { x: f32, y: f32 },
    /// The block `ToContent::BlockAt` asked for (document CSS px).
    BlockAt(Option<Rect>),
    /// A wheel or touch step that no inner container consumed.
    ScrollBy { dx: f32, dy: f32, precise: bool },
    /// Go back (-1) or forward (1) in the tab's history (Backspace).
    History(isize),
    /// `field`: a finger pressed long on a text field, whose menu offers this.
    ContextMenu { link: Option<Url>, image: Option<Url>, has_selection: bool, field: Option<FieldMenu> },
    /// Open a `<select>` popup: (label, selected, disabled) per option;
    /// `rect` in document coordinates.
    SelectDropdown { node: NodeId, options: Vec<(String, bool, bool)>, rect: Rect },
    /// (Only where an on-screen keyboard writes.)
    TextField(Option<Box<FieldText>>),
    Clipboard(String),
    Status(String),
    FindResult { count: usize, current: usize },
    Download(DownloadEvent),
    /// A finished network request of this tab.
    Network(rabbithole_engine::net::NetEvent),
    DomTree(Vec<DomRow>),
    /// A dedicated reply: unlike Clipboard this must not start a selection search.
    ElementsHtml(Option<String>),
    NodeDetails(NodeDetails),
    /// A cookie-consent dialog was handled automatically (or found and
    /// left alone).
    Consent(crate::autocookies::ConsentEvent),
    /// The content thread died from a Rust panic (message and location);
    /// it no longer answers, the UI shows a crash page in a new one.
    Crashed(String),
    /// Answer to `ToContent::ShortcutLinks`.
    ShortcutLinks(crate::gui::shortcut::PageLinks),
    /// Answer to `ToContent::RemoveOverlays`.
    /// `rules` would have done the same: they are offered to the user, for
    /// the site the browser knows this to be.
    OverlaysDone { ask: u32, done: OverlaysDone, rules: Vec<String> },
    /// The history entry the UI is on is another document after all: load
    /// it as the UI recorded it.
    ReloadEntry(Url),
    /// What the document's form controls hold that its markup does not, for
    /// the history entry it is shown at.
    FormState(Vec<rabbithole_engine::SavedControl>),
}

/// Callback receiving a tab's messages: (tab id, epoch, message). Called
/// on content and loader threads.
pub type Sink = Arc<dyn Fn(u64, u64, FromContent) + Send + Sync>;

/// Everything a content thread needs to start.
#[derive(Clone)]
pub struct ContentConfig {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub embedding: Option<crate::gui::ipc::embedding::Embedding>,
    pub window_context: Option<WindowBinding>,
    /// Template loader (shares caches and cookies with the UI's).
    pub loader: Loader,
    pub settings: ContentSettings,
    pub local_storage: Arc<Mutex<LocalStorage>>,
    /// The tab's `sessionStorage`: the same object for every document thread
    /// the tab gets, never written to disk.
    pub session_storage: Arc<Mutex<LocalStorage>>,
    pub indexed_db: rabbithole_engine::script::IndexedDbRegistry,
    pub cache_storage: rabbithole_engine::script::CacheStorage,
    pub next_download_id: Arc<AtomicU64>,
    pub view: ViewSize,
    /// Load the system fonts (false: bundled fonts only, for tests).
    pub system_fonts: bool,
    /// Echo console output to stderr.
    pub console_to_stderr: bool,
    /// Hands a download to another owner (the browser process, when this
    /// content runs in a renderer process) instead of saving it here.
    /// None: the content thread downloads itself.
    pub download: Option<DownloadHook>,
    /// The site key of the renderer process this tab is started in (site
    /// process model, `gui::ipc::sites`). None: no key (thread mode, tests,
    /// or a document that gets a process of its own).
    pub site: Option<String>,
}

/// See [`ContentConfig::download`].
pub type DownloadHook = Arc<dyn Fn(Request) + Send + Sync>;

/// Messages a content thread receives: from the UI or its load workers.
pub(crate) enum Inbox {
    Ui(ToContent),
    /// A browser-approved context command sent to its replacement process.
    ContextHandoff(ToContent),
    Load { generation: u64, result: LoadResult },
    /// A download link activated in the page or one of its frames.
    Download(Request),
    /// A batch of tiles rastered in the background is done (see `tiled`).
    TilesReady,
    /// A result of the network is there for the page (see `rabbithole_net::wake`).
    Network,
}

/// Monotonic clock shared by the busy indicators.
fn clock() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

pub(crate) fn now_ms() -> u64 {
    clock().elapsed().as_millis() as u64 + 1
}

/// Orders on one (tab, epoch) channel are counted at both ends. Zero
/// initially belongs to the page before the first order. Only the browser's
/// own count of orders sent can advance the window of accepted replies.
#[derive(Default)]
pub(in crate::gui) struct LoadSequence {
    sent: u32,
    seen: u32,
}

impl LoadSequence {
    pub(in crate::gui) fn issue(&mut self) {
        self.sent = self.sent.wrapping_add(1);
    }

    pub(in crate::gui) fn seen(&self) -> u32 { self.seen }
    pub(in crate::gui) fn sent(&self) -> u32 { self.sent }

    fn behind(&self) -> bool { self.seen != self.sent }

    pub(in crate::gui) fn accept(&mut self, msg: &FromContent) -> bool {
        match msg {
            FromContent::LoadSeen(n) => {
                let next = self.seen.wrapping_add(1);
                if !self.behind() || *n != next { return false; }
                self.seen = next;
                true
            }
            // A document already installed when the next order was sent is
            // still on show until the page reads that order. The UI keeps
            // waiting for the new load when it handles this document.
            FromContent::Committed { load, .. } => *load == self.seen,
            FromContent::Loading { load, .. } | FromContent::NoDocument { load }
            | FromContent::Redirected { load, .. } => *load == self.seen && !self.behind(),
            _ => true,
        }
    }
}

impl FromContent {
    pub(in crate::gui) fn reports_load(&self) -> bool {
        matches!(self, Self::LoadSeen(_) | Self::Committed { .. } | Self::Loading { .. }
            | Self::NoDocument { .. } | Self::Redirected { .. })
    }
}

#[derive(Default)]
struct Loads {
    sequence: LoadSequence,
    /// The history entry of the last order read and those still on the way.
    entry: Option<usize>,
    entries: std::collections::VecDeque<Option<usize>>,
}

/// Shared only within the browser. A window can navigate another one
/// directly through its registry, without going through ContentHandle.
#[derive(Clone, Default)]
pub(super) struct LoadQueue(Arc<Mutex<Loads>>);

impl LoadQueue {
    fn lock(&self) -> std::sync::MutexGuard<'_, Loads> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Count a context navigation only on the channel that actually gets it,
    /// after the browser has settled any process change. More UI orders may
    /// already be queued behind the command in that inbox.
    pub(super) fn context_sent(&self, before: u32) {
        let mut loads = self.lock();
        let ahead = before.wrapping_sub(loads.sequence.seen()) as usize;
        if ahead > loads.entries.len() { return; }
        loads.entries.insert(ahead, None);
        loads.sequence.issue();
    }
}

impl ToContent {
    pub(super) fn context_load(&self) -> bool {
        matches!(self, ToContent::ContextNavigate { request, .. } if request.url.scheme != "javascript")
    }

    /// Does this message start or end a load?
    pub(super) fn is_load(&self) -> bool {
        self.context_load() || matches!(self, ToContent::Navigate { .. } | ToContent::LoadHtml { .. } | ToContent::ShowReader { .. } | ToContent::ShowText { .. } | ToContent::Stop)
    }
}

/// The UI side of a tab's content thread.
pub struct ContentHandle {
    /// The browser's trusted document cell, independent of the process pool.
    pub(super) local_network: Option<rabbithole_engine::net::local_network::LocalNetwork>,
    loads: LoadQueue,
    #[allow(dead_code)]
    pub tab_id: u64,
    /// Distinguishes this thread's messages from those of a replaced one.
    pub epoch: u64,
    /// The URL of the error page this replacement has not yet painted.
    pub(super) recovery_url: Option<Url>,
    tx: Sender<Inbox>,
    /// When the thread started its current task (`now_ms`), 0 when idle.
    busy: Arc<AtomicU64>,
    /// Stops the scripts of a thread in this process (a renderer process has
    /// its own, used when it is told to close the tab).
    stop: StopSignal,
    window_context: Option<WindowBinding>,
    /// Host lookup key. On Android this remains a binding id for the tab's lifetime.
    renderer_pid: Option<u32>,
    /// The site key the tab was started with (`ContentConfig::site`).
    site: Option<String>,
    /// The renderer could not start because the site process pool was full.
    admission_rejected: bool,
}

/// How long the script a tab is running goes on once the tab is closed (or its
/// page stopped, or replaced by one of another site): as long as the browser
/// waits for the tab to leave its process. Its handlers have as long again.
pub(crate) const CLOSE_GRACE: Duration = Duration::from_secs(5);

/// Start the thread of a content worker (a tab's thread in this process, or
/// in a renderer process).
pub(crate) fn spawn_worker_thread(
    tab_id: u64,
    epoch: u64,
    config: ContentConfig,
    sink: Sink,
    rx: std::sync::mpsc::Receiver<Inbox>,
    tx: Sender<Inbox>,
    busy: Arc<AtomicU64>,
    stop: StopSignal,
    on_exit: impl FnOnce() + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let _ = clock();
    std::thread::Builder::new()
        .name(format!("rabbithole-tab-{tab_id}"))
        // Room for deep script recursion (~12k JS frames re-entering from
        // native code); the JS stack guard throws a RangeError before the
        // reservation runs out.
        .stack_size(256 * 1024 * 1024)
        .spawn(move || {
            stop.install();
            // Media players created here bind browser-side decoders to this tab.
            #[cfg(target_os = "android")]
            {
                rabbithole_engine::script::android_avc::set_thread_owner(tab_id, epoch);
                crate::gui::ipc::gpu_process::connect_this_thread();
            }
            worker::run(tab_id, epoch, config, sink, rx, tx, busy);
            on_exit();
        })
}

impl ContentHandle {
    /// Start a content thread for a tab in the browser or a renderer process,
    /// according to the renderer mode.
    pub fn spawn(tab_id: u64, epoch: u64, config: ContentConfig, sink: Sink) -> ContentHandle {
        #[cfg(test)]
        if STAND_IN_RENDERERS.get() {
            let (mut handle, _) = Self::detached(tab_id, epoch, config.site);
            handle.local_network = config.loader.fetcher.local_network;
            // No such process: only the browser's bookkeeping sees it.
            handle.renderer_pid = Some(i32::MAX as u32);
            return handle;
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if super::ipc::host::enabled() {
            return Self::spawn_remote(tab_id, epoch, config, sink);
        }
        let local_network = config.loader.fetcher.local_network.clone();
        let (tx, rx) = channel();
        let window_context = config.window_context.clone();
        let loads = window_context.as_ref().and_then(|b| b.loads.clone()).unwrap_or_default();
        let site = config.site.clone();
        if let Some(registry) = window_context.as_ref().and_then(|b| b.registry().map(|r| (r, b))) { registry.0.attach(registry.1.id, tab_id, epoch, tx.clone(), false); }
        let failed_sink = sink.clone();
        let busy = Arc::new(AtomicU64::new(0));
        let worker_tx = tx.clone();
        let worker_busy = busy.clone();
        hang::watch(tab_id, epoch, Arc::downgrade(&busy), sink.clone());
        let stop = StopSignal::default();
        let spawned = spawn_worker_thread(tab_id, epoch, config, sink, rx, worker_tx, worker_busy, stop.clone(), || {});
        if let Err(e) = spawned {
            eprintln!("rabbithole: could not spawn content thread: {e}");
            if let Some(binding) = &window_context { binding.renderer_gone(); }
            failed_sink(tab_id, epoch, FromContent::Crashed(format!("Could not start content thread: {e}")));
        }
        ContentHandle { local_network, loads, tab_id, epoch, recovery_url: None, tx, busy, stop, window_context, renderer_pid: None, site, admission_rejected: false }
    }

    /// The tab's content runs in a renderer process.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn spawn_remote(tab_id: u64, epoch: u64, config: ContentConfig, sink: Sink) -> ContentHandle {
        let local_network = config.loader.fetcher.local_network.clone();
        let window_context = config.window_context.clone();
        let loads = window_context.as_ref().and_then(|b| b.loads.clone()).unwrap_or_default();
        let site = config.site.clone();
        let (tx, rx) = channel();
        let busy = Arc::new(AtomicU64::new(0));
        // The renderer is started from this thread (the UI thread in the
        // app): on Linux its parent-death signal is tied to the thread that
        // forked it, which therefore has to outlive the renderer.
        let mut admission_rejected = false;
        let pid = match super::ipc::host::start_tab(tab_id, epoch, config, sink.clone(), rx, busy.clone()) {
            Ok(pid) => {
                if let Some(binding) = &window_context {
                    if let Some(registry) = binding.registry() { registry.attach(binding.id, tab_id, epoch, tx.clone(), super::ipc::host::site_mode()); }
                }
                Some(pid)
            }
            Err(e) => {
                eprintln!("rabbithole: could not start the renderer process: {e}");
                admission_rejected = e.kind() == std::io::ErrorKind::WouldBlock && e.to_string() == super::ipc::sites::FULL;
                if let Some(binding) = &window_context { binding.renderer_gone(); }
                #[cfg(target_os = "android")]
                let reason = if e.kind() == std::io::ErrorKind::WouldBlock && e.to_string() == super::ipc::recovery::FULL {
                    super::ipc::recovery::FULL.to_owned()
                } else {
                    super::ipc::recovery::START.to_owned()
                };
                #[cfg(not(target_os = "android"))]
                let reason = format!("Could not start the renderer process: {e}");
                sink(tab_id, epoch, FromContent::Crashed(reason));
                None
            }
        };
        ContentHandle { local_network, loads, tab_id, epoch, recovery_url: None, tx, busy, stop: StopSignal::default(), window_context, renderer_pid: pid, site, admission_rejected }
    }

    pub fn context_id(&self) -> Option<u64> { self.window_context.as_ref().map(|binding| binding.id) }

    /// The host's identifier for this tab's renderer: the Android service
    /// binding, or the OS process id on desktop.
    pub fn binding_id(&self) -> Option<u32> { self.renderer_pid }

    /// True when the start failed only because the site process limit was reached.
    pub fn admission_rejected(&self) -> bool { self.admission_rejected }

    /// The renderer process hosting this tab, when it has one.
    #[allow(dead_code)]
    pub fn renderer_pid(&self) -> Option<u32> {
        #[cfg(target_os = "android")]
        return self.renderer_pid.and_then(super::ipc::child::os_pid);
        #[cfg(not(target_os = "android"))]
        self.renderer_pid
    }

    /// The OS sandbox layers this tab's renderer reported entering (empty: it
    /// runs without a sandbox; None: not reported yet, or no renderer process).
    #[allow(dead_code)]
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub fn sandbox_layers(&self) -> Option<Vec<String>> {
        self.renderer_pid.and_then(super::ipc::host::process_sandbox)
    }
    #[allow(dead_code)]
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
    pub fn sandbox_layers(&self) -> Option<Vec<String>> { None }

    /// The site key this tab's renderer was started for (site process model).
    pub fn site(&self) -> Option<&str> { self.site.as_deref() }

    /// Links can use an existing local selection but can never widen it.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub fn permits_file(&self, url: &Url) -> bool {
        self.renderer_pid.is_some_and(|pid| super::ipc::host::permits_file(pid, self.tab_id, self.epoch, url))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
    pub fn permits_file(&self, _url: &Url) -> bool { false }

    /// Is this worker still bound to the dedicated renderer for this site?
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub fn process_hosts(&self, key: &str) -> bool {
        self.renderer_pid.is_some_and(|pid| super::ipc::host::process_hosts(pid, self.tab_id, self.epoch, key))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
    pub fn process_hosts(&self, _key: &str) -> bool { false }

    pub fn send(&self, msg: ToContent) {
        self.send_to(msg, None);
    }

    /// Send; a load of the history entry `entry`, if of one.
    pub(super) fn send_to(&self, msg: ToContent, entry: Option<usize>) {
        far::note(self.tab_id, self.epoch, &msg);
        // Keep the order of the inbox and that of the entries identical.
        let mut loads = (msg.is_load() && !msg.context_load()).then(|| self.loads.lock());
        if let Some(loads) = &mut loads {
            loads.sequence.issue();
            loads.entries.push_back(entry);
        }
        let _ = self.tx.send(Inbox::Ui(msg));
    }

    /// Apply acknowledgements in order and ignore reports for other loads.
    pub(super) fn accept_load(&self, msg: &FromContent) -> bool {
        if !msg.reports_load() { return true; }
        let mut loads = self.loads.lock();
        if !loads.sequence.accept(msg) { return false; }
        if matches!(msg, FromContent::LoadSeen(_)) {
            loads.entry = loads.entries.pop_front().flatten();
        }
        true
    }

    /// Is the page still to read the last load it was sent?
    pub(super) fn behind(&self) -> bool {
        self.loads.lock().sequence.behind()
    }

    /// The history entry that the load the page read last goes to.
    pub(super) fn entry_seen(&self) -> Option<usize> {
        self.loads.lock().entry
    }

    /// How long the thread has been busy with its current task (None when
    /// it is waiting for work).
    pub fn busy_for(&self) -> Option<Duration> {
        let since = self.busy_since()?;
        Some(Duration::from_millis(now_ms().saturating_sub(since)))
    }

    /// When the current task started (an opaque timestamp identifying the
    /// busy period), None when idle.
    pub fn busy_since(&self) -> Option<u64> {
        let since = self.busy.load(Ordering::Relaxed);
        (since != 0).then_some(since)
    }
}

#[cfg(test)]
rabbithole_tls::thread_local! {
    static STAND_IN_RENDERERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// While this lives, `spawn` on this thread hands out handles that look bound
/// to a renderer and have none, so tests of the browser's own state run on
/// every platform.
#[cfg(test)]
pub(in crate::gui) struct StandInRenderers;

#[cfg(test)]
impl StandInRenderers {
    pub(in crate::gui) fn new() -> Self {
        STAND_IN_RENDERERS.set(true);
        StandInRenderers
    }
}

#[cfg(test)]
impl Drop for StandInRenderers {
    fn drop(&mut self) {
        STAND_IN_RENDERERS.set(false);
    }
}

#[cfg(test)]
impl ContentHandle {
    pub(in crate::gui) fn seen_load(&self) -> u32 { self.loads.lock().sequence.seen() }

    /// Busy since `since`, 0 for idle.
    pub(in crate::gui) fn set_busy(&self, since: u64) { self.busy.store(since, Ordering::Relaxed); }

    /// A handle nothing serves: the test reads what was sent to it.
    pub(in crate::gui) fn detached(tab_id: u64, epoch: u64, site: Option<String>) -> (ContentHandle, impl Fn() -> Vec<ToContent>) {
        let (tx, rx) = channel();
        let handle = ContentHandle { local_network: None, loads: Default::default(), tab_id, epoch, recovery_url: None, tx, busy: Arc::default(), stop: StopSignal::default(), window_context: None, renderer_pid: None, site, admission_rejected: false };
        (handle, move || rx.try_iter().filter_map(|m| match m { Inbox::Ui(msg) => Some(msg), _ => None }).collect())
    }
}

impl Drop for ContentHandle {
    fn drop(&mut self) {
        // A manifest, icon or worker request can outlive the content handle.
        // Invalidate its document even if the request kept a loader clone.
        if let Some(network) = &self.local_network { network.forget_document(); }
        // The thread exits when it next looks at its inbox (a busy one
        // finishes its current task first, its script stopped after
        // `CLOSE_GRACE`; its messages are then ignored).
        // A renderer process is closed by the host (killed if it hangs).
        if let Some(binding) = &self.window_context {
            if let Some(registry) = binding.registry() { registry.detach(binding.id, self.tab_id, self.epoch); }
        }
        self.stop.stop_after(CLOSE_GRACE);
        if self.renderer_pid.is_some() && super::embedded::child_id(self.tab_id) { super::ipc::sites::frame_left(self.tab_id, self.epoch); }
        let _ = self.tx.send(Inbox::Ui(ToContent::Shutdown));
    }
}

/// The computed style properties shown in the devtools Elements view.
pub(crate) fn style_summary(s: &rabbithole_engine::style::ComputedStyle, rect: Option<Rect>) -> Vec<(String, String)> {
    use rabbithole_engine::gfx::Color;
    let color = |c: Color| if c.a == 255 { format!("rgb({}, {}, {})", c.r, c.g, c.b) } else { format!("rgba({}, {}, {}, {:.2})", c.r, c.g, c.b, c.a as f32 / 255.0) };
    // `FlexStart` → `flex-start`
    let kw = |d: &dyn std::fmt::Debug| {
        let raw = format!("{d:?}");
        let mut out = String::new();
        for (i, ch) in raw.chars().enumerate() {
            if ch.is_ascii_uppercase() && i > 0 {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
        }
        out
    };
    // Px(10.0) → 10px, Percent(50.0) → 50%, Auto → auto
    let len = |l: &dyn std::fmt::Debug| {
        let raw = format!("{l:?}");
        if let Some(v) = raw.strip_prefix("Px(").and_then(|r| r.strip_suffix(')')) {
            format!("{}px", v.trim_end_matches(".0"))
        } else if let Some(v) = raw.strip_prefix("Percent(").and_then(|r| r.strip_suffix(')')) {
            format!("{}%", v.trim_end_matches(".0"))
        } else {
            raw.to_ascii_lowercase()
        }
    };
    let edges = |t: String, r: String, b: String, l: String| if t == r && r == b && b == l { t } else { format!("{t} {r} {b} {l}") };
    let px = |v: f32| format!("{}px", (v * 100.0).round() / 100.0);
    let mut out: Vec<(String, String)> = Vec::new();
    let mut push = |k: &str, v: String| out.push((k.to_string(), v));
    if let Some(r) = rect {
        push("box (x, y, w × h)", format!("{}, {}, {} × {}", px(r.x), px(r.y), px(r.w), px(r.h)));
    }
    push("display", kw(&s.display));
    push("position", kw(&s.position));
    push("box-sizing", kw(&s.box_sizing));
    push("width", len(&s.width));
    push("height", len(&s.height));
    push("margin", edges(len(&s.margin.top), len(&s.margin.right), len(&s.margin.bottom), len(&s.margin.left)));
    push("padding", edges(len(&s.padding.top), len(&s.padding.right), len(&s.padding.bottom), len(&s.padding.left)));
    push("border-width", edges(px(s.border_width.top), px(s.border_width.right), px(s.border_width.bottom), px(s.border_width.left)));
    push("border-color", color(s.border_color.top));
    push("border-radius", px(s.border_radius));
    push("color", color(s.color));
    push("background-color", color(s.background_color));
    if let Some(bg) = &s.background_image {
        push("background-image", bg.chars().take(80).collect());
    }
    push("font-family", kw(&s.font_family));
    push("font-size", px(s.font_size));
    push("font-weight", s.font_weight.to_string());
    push("line-height", s.line_height.map(px).unwrap_or_else(|| "normal".into()));
    push("text-align", kw(&s.text_align));
    push("white-space", kw(&s.white_space));
    push("opacity", format!("{}", s.opacity));
    push("visibility", kw(&s.visibility));
    push("overflow", format!("{} {}", kw(&s.overflow_x), kw(&s.overflow_y)));
    push("z-index", s.z_index.map(|z| z.to_string()).unwrap_or_else(|| "auto".into()));
    push("float", kw(&s.float));
    push("flex", format!("{} {} {}", s.flex_grow, s.flex_shrink, len(&s.flex_basis)));
    push("flex-direction", kw(&s.flex_direction));
    push("justify-content", kw(&s.justify_content));
    push("align-items", kw(&s.align_items));
    push("inset", edges(len(&s.inset.top), len(&s.inset.right), len(&s.inset.bottom), len(&s.inset.left)));
    out
}

#[cfg(test)]
mod load_tests {
    use super::*;

    #[test]
    fn another_windows_load_keeps_its_place_between_queued_traversals() {
        let (h, _inbox) = ContentHandle::detached(1, 1, None);
        h.send_to(ToContent::ShowText { push_history: false }, Some(4));
        h.send_to(ToContent::ShowText { push_history: false }, Some(2));
        h.loads.context_sent(1);
        for (n, entry) in [(1, Some(4)), (2, None), (3, Some(2))] {
            assert!(h.accept_load(&FromContent::LoadSeen(n)));
            assert_eq!(h.entry_seen(), entry);
        }
        assert!(!h.behind());
    }

    #[test]
    fn load_numbers_wrap_in_order_with_their_history_entries() {
        let (h, _inbox) = ContentHandle::detached(1, 1, None);
        h.loads.lock().sequence = LoadSequence { sent: u32::MAX, seen: u32::MAX };
        h.send_to(ToContent::ShowText { push_history: false }, Some(4));
        h.send(ToContent::Stop);
        assert!(!h.accept_load(&FromContent::LoadSeen(1)));
        assert!(h.accept_load(&FromContent::LoadSeen(0)));
        assert_eq!(h.entry_seen(), Some(4));
        assert!(h.accept_load(&FromContent::LoadSeen(1)));
        assert_eq!(h.entry_seen(), None);
        assert!(!h.accept_load(&FromContent::LoadSeen(2)));
        assert!(!h.accept_load(&FromContent::Loading { load: 0, phase: None }));
        assert!(h.accept_load(&FromContent::Loading { load: 1, phase: None }));
    }

    #[test]
    fn a_page_is_behind_until_it_has_read_the_last_load() {
        let (h, _) = ContentHandle::detached(1, 1, None);
        assert!(!h.behind());
        h.send_to(ToContent::ShowText { push_history: false }, Some(4));
        h.send(ToContent::TrimMemory);
        h.send(ToContent::Stop);
        h.send_to(ToContent::ShowText { push_history: false }, Some(2));
        // (A page says what it likes.)
        for (seen, entry) in [(9, None), (3, None), (1, Some(4)), (3, Some(4)), (2, None), (1, None), (3, Some(2))] {
            assert!(h.behind());
            h.accept_load(&FromContent::LoadSeen(seen));
            assert_eq!(h.entry_seen(), entry, "after {seen}");
        }
        assert!(!h.behind());
    }
}
