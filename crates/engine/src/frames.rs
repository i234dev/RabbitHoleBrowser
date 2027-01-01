//! Nested browsing contexts: `<iframe>` elements host child [`Page`]s with
//! their own document, styles, layout and script realm.
//!
//! * Child documents load on a background thread and are built (scripts
//!   included) on the owner's thread when they arrive ([`Engine::tick`]).
//! * A child page is laid out for the iframe's content box and painted
//!   into an image that the parent lays out and paints like any replaced
//!   element, so stacking, clipping and transforms of the parent apply.
//! * Pointer input over an iframe, wheel scrolling and key presses while
//!   it has focus are routed into the child page.
//! * Scripts see the frame tree through [`FrameRegistry`] (`parent`,
//!   `top`, `frames[i]`, `iframe.contentWindow`) and talk across realms
//!   with `postMessage`, which the engine routes after script activity.

use rabbithole_net::Initiator;
use crate::scripting::{EngineEnv, PendingNavigation, ScriptOutcome};
use crate::{Engine, Loaded, Page, Viewport};
use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::{Canvas, Color, Image, Rect};
use rabbithole_layout::LayoutBox;
use rabbithole_net::{Destination, ReferrerPolicy, Request, Url};
use rabbithole_script::EventInit;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;

mod remote;
mod matte;
mod under;
pub use under::{RemoteUnder, UnderCanvas, UnderItems, UnderPiece, UnderRun, MAX_UNDER_BYTES, MAX_UNDER_FRAMES, MAX_UNDER_PIECES, UNDER_PIECE};
pub(crate) use remote::refuses_embedding;
pub use remote::{allows_embedded_headers, allows_frame_response, allows_frame_target, remote_frame_color, MAX_REMOTE_NAME, MAX_POLICIES, MAX_SOURCE_LIST, frame_policy_fits, RemoteAnchor, RemoteMatte, MatteThrough, MatteBuilder, MattePixels, RemoteFrame, RemoteMessage, RemoteSibling, MAX_REMOTE_MESSAGE, REMOTE_FRAME_REDIRECT};
pub(crate) use remote::{embedding_headers, FrameIsolation, InheritedPolicy};

/// Most frames one document hosts, and deepest nesting.
const MAX_FRAMES_PER_PAGE: usize = 16;
const MAX_DEPTH: u32 = 4;
/// Largest frame raster (device pixels per side).
const MAX_RASTER: f32 = 4096.0;
/// Begin loading before the frame enters the viewport or an inner scroller.
const LAZY_FRAME_MARGIN: f32 = 1250.0;
/// Frames this small or smaller (CSS px per side) are never started late.
const AUTO_LAZY_MIN_SIZE: f32 = 16.0;
/// Messages kept for a frame that is starting because of one of them.
const MAX_HELD_MESSAGES: usize = 16;

static NEXT_FRAME_ID: AtomicU64 = AtomicU64::new(1);

rabbithole_tls::thread_local! {
    /// Cross-frame messages or navigations are queued on this thread's
    /// engines (pages report a timer due now so they get delivered).
    static MAIL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

rabbithole_tls::thread_local! {
    /// Frames whose realm a parent's script called into since the parent's
    /// last microtask checkpoint (see [`Engine::frame_microtasks`]).
    static TOUCHED: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

rabbithole_tls::thread_local! {
    /// Pages whose child frame is running scripts right now, outermost
    /// first. The running child is detached from its owner (see
    /// [`Engine::with_child`]), so the owner can be reached here without
    /// aliasing: `parent.document`, `top.document`, `frameElement`.
    static ANCESTORS: std::cell::RefCell<Vec<*mut Page>> = const { std::cell::RefCell::new(Vec::new()) };
}

rabbithole_tls::thread_local! {
    /// Child pages detached from their owner while they run (see
    /// [`Engine::with_child`]), innermost last: a realm sharing the agent
    /// of such a page reaches its document here.
    static DETACHED: std::cell::RefCell<Vec<(u64, *mut Page)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A page detached while it runs (or a frame below one) with frame id `id`.
///
/// # Safety
/// As for [`ancestor_page`]: the pointers are live while their page runs
/// detached; the returned borrow is used within the current host call.
pub(crate) fn detached_page(id: u64) -> Option<&'static mut Page> {
    let pages: Vec<*mut Page> = DETACHED.with(|d| d.borrow().iter().rev().map(|&(_, page)| page).collect());
    for p in pages {
        // SAFETY: see above.
        let page = unsafe { &mut *p };
        if page.frame_id == id {
            return Some(page);
        }
        if let Some(found) = find_frame_page_mut(page, id) {
            return Some(found);
        }
    }
    None
}

/// Exposes the current child while its Page is out of the owner's slot.
struct DetachedFrameGuard;

impl DetachedFrameGuard {
    fn push(page: &mut Page) -> Self {
        DETACHED.with(|d| d.borrow_mut().push((page.frame_id, page as *mut Page)));
        Self
    }
}

impl Drop for DetachedFrameGuard {
    fn drop(&mut self) {
        DETACHED.with(|d| {
            d.borrow_mut().pop();
        });
    }
}

/// Keeps a page on the ancestor stack while one of its child frames runs.
pub(crate) struct AncestorGuard;

impl AncestorGuard {
    pub(crate) fn push(page: &mut Page) -> AncestorGuard {
        ANCESTORS.with(|a| a.borrow_mut().push(page as *mut Page));
        AncestorGuard
    }
}

impl Drop for AncestorGuard {
    fn drop(&mut self) {
        ANCESTORS.with(|a| {
            a.borrow_mut().pop();
        });
    }
}

/// The ancestor pages of the running child, nearest first.
pub(crate) fn ancestors() -> Vec<*mut Page> {
    ANCESTORS.with(|a| a.borrow().iter().rev().copied().collect())
}

/// A pending lazy navigation has not replaced the child's initial document.
pub(crate) fn initial_lazy_navigation_pending(frame: u64) -> bool {
    ancestors().into_iter().any(|parent| {
        // SAFETY: ancestors are live for the duration of the child's call.
        let parent = unsafe { &*parent };
        parent.frames.children.iter().any(|child| {
            child.id == frame && child.lazy_load && (child.stale || child.pending.is_some())
        })
    })
}

/// An ancestor page (or a frame below one, e.g. a sibling) with frame id
/// `id`.
///
/// # Safety
/// The pointers on the stack are live for the duration of the child's
/// script run: each owner is only reachable through this stack while its
/// child runs detached.
pub(crate) fn ancestor_page(id: u64) -> Option<&'static mut Page> {
    for p in ancestors() {
        // SAFETY: see above; the returned borrow is used within the
        // current host call and never stored.
        let page = unsafe { &mut *p };
        if page.frame_id == id {
            return Some(page);
        }
        if let Some(found) = find_frame_page_mut(page, id) {
            return Some(found);
        }
    }
    None
}

/// An owner already kept alive by an ancestor guard. A page resident
/// below one of these owners must instead be taken out through `with_frame`
/// before running code that can edit the owner's frame tree.
pub(crate) fn active_frame_ancestor(id: u64) -> Option<&'static mut Page> {
    for ptr in ancestors() {
        // SAFETY: the ancestor guard outlives the callback. Borrow only
        // the owner itself, whose running descendant was taken out.
        let page = unsafe { &mut *ptr };
        if page.frame_id == id {
            return Some(page);
        }
    }
    None
}

pub(crate) fn mail_pending() -> bool {
    MAIL.with(|m| m.get())
}

pub(crate) fn set_mail_pending() {
    MAIL.with(|m| m.set(true));
}

/// A fresh engine-wide frame id.
pub(crate) fn new_frame_id() -> u64 {
    NEXT_FRAME_ID.fetch_add(1, Ordering::Relaxed)
}

/// Pointer feedback for the embedder (see [`Page::hover_info`]).
#[derive(Debug, Clone, PartialEq)]
pub struct HoverInfo {
    /// `"default"`, `"pointer"` or `"text"`.
    pub cursor: &'static str,
    /// The link under the pointer (status bar).
    pub link: Option<Url>,
}

/// What an iframe displays.
#[derive(Debug, Clone, PartialEq)]
pub enum FrameSource {
    Blank,
    Url(Url),
    Srcdoc(String),
}

struct LazyFrameNavigation {
    /// The author-supplied attribute, before URL resolution.
    src: Option<String>,
    base: Url,
    referrer_policy: ReferrerPolicy,
}

type FrameResponse = Result<Loaded, String>;
type FrameLoad = Box<dyn FnOnce(&Engine) -> FrameFetch>;

enum FrameFetch {
    Remote(Box<Request>),
    Document { response: Receiver<FrameResponse>, client: Option<rabbithole_script::ServiceWorkerClient> },
    ServiceWorker { navigation: Box<crate::PendingServiceWorkerNavigation>, loader: Box<crate::Loader>, viewport: Viewport },
}

impl FrameFetch {
    fn document(response: Receiver<FrameResponse>) -> Self {
        Self::Document { response, client: None }
    }
}

enum PendingFrameDocument {
    BeforeUnload(FrameLoad),
    /// Retained while the callback can start a different navigation.
    DispatchingBeforeUnload,
    /// `next`: when to look for the response.
    Fetching { response: FrameFetch, since: std::time::Instant, next: std::time::Instant, look: rabbithole_net::wake::Look },
}

/// `Canvas` in the dark color scheme.
pub const DARK_CANVAS: [u8; 3] = [18, 18, 18];

/// Whether the style of an element uses the dark color scheme.
pub(crate) fn is_dark(style: Option<&Rc<rabbithole_style::ComputedStyle>>) -> bool {
    style.is_some_and(|s| s.color_scheme_dark)
}

impl Page {
    /// What the document is styled for now.
    pub(crate) fn color_scheme(&self) -> rabbithole_css::media::ColorScheme {
        rabbithole_css::media::ColorScheme::new(self.prefers_dark, self.color_scheme_meta.as_deref())
    }

    /// Takes effect on the next restyle. Scripts hear of it with the next
    /// `resize` steps.
    pub(crate) fn set_prefers_dark(&mut self, dark: bool) {
        self.script.media_changed |= self.prefers_dark != dark && self.script.host.is_some();
        self.prefers_dark = dark;
    }
}

impl Engine {
    /// The preference the document of the frame `node` sees: the used color
    /// scheme of its element (CSS Color Adjustment 1 §2.3). A window has no
    /// element around it.
    fn frame_prefers_dark(&self, page: &Page, node: NodeId, popup: bool) -> bool {
        if popup { self.prefers_dark } else { is_dark(page.styles.get(node)) }
    }
}

/// How the picture of a frame's document is made.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Backdrop {
    /// Over this color, which gives an opaque picture.
    Solid(Color),
    /// The same but for the pixels at its edges, which are as in `Clear`: the
    /// page may blend those with what is around the frame.
    Rimmed(Color),
    /// The page shows where the document paints nothing: painted over white
    /// and over black, and what differs between the two is transparent.
    Clear,
}

impl Backdrop {
    const WHITE: Backdrop = Backdrop::Solid(Color::WHITE);

    /// For the frame of `element`, whose document is `child` and whose last
    /// picture is `image`, in the page that paints `list` at `scale`. Without
    /// a list it is not looked for a color.
    fn of(element: Option<&Rc<rabbithole_style::ComputedStyle>>, child: &Page, image: Option<&Arc<Image>>, list: Option<&rabbithole_layout::DisplayList>, scale: f32) -> Backdrop {
        if child.background.a == 255 { return Backdrop::WHITE; }
        // A document of another color scheme than the element's is opaque, on
        // the canvas of its own scheme (CSS Color Adjustment 1); but a blank
        // one, until a script opens it, which gives it another address.
        let dark = is_dark(child.doc.html_element().and_then(|html| child.styles.get(html)));
        if is_dark(element) != dark && !child.url.is_blank_document() {
            let [r, g, b] = DARK_CANVAS;
            return if dark { Backdrop::Solid(Color::rgb(r, g, b)) } else { Backdrop::WHITE };
        }
        // The element's own background is all that shows: the document can be
        // painted over it at once.
        let (Some(element), Some(image), Some(list)) = (element, image, list) else { return Backdrop::Clear };
        let color = element.background_color;
        if color.a < 255 {
            return Backdrop::Clear;
        }
        let made = [(false, Backdrop::Solid(color)), (true, Backdrop::Rimmed(color))].into_iter().find(|&(rim, _)| painted_on(&list.items, image, color, scale, rim));
        match made {
            Some((_, backdrop)) if !reads_backdrop(&child.display_list.items) => backdrop,
            _ => Backdrop::Clear,
        }
    }
}

/// Whether `items` paint `image` straight onto a rectangle of the opaque
/// `color` that covers all of it: in the same scope, with nothing that meets
/// the image in between. Whatever happens to that scope then (it moves, fades,
/// is captured) happens to both; only a clip with soft edges works on each
/// item by itself, so it must not cut them, but along the very edges of an
/// `image` with a `rim` (see [`Backdrop::Rimmed`]). `false` whenever that is not
/// certain.
fn painted_on(items: &[rabbithole_layout::DisplayItem], image: &Arc<Image>, color: Color, scale: f32, rim: bool) -> bool {
    use rabbithole_layout::DisplayItem as D;
    let mut found = items.iter().enumerate().filter(|(_, it)| matches!(it, D::Image { image: i, .. } if Arc::ptr_eq(i, image)));
    // (More than one: the box is in several columns or pages.)
    let (Some((at, D::Image { rect, opacity, .. })), None) = (found.next(), found.next()) else { return false };
    if *opacity != 1.0 {
        return false;
    }
    let holds = |outer: &Rect, by: f32| outer.x + by <= rect.x && outer.y + by <= rect.y && outer.right() - by >= rect.right() && outer.bottom() - by >= rect.bottom();
    // An edge that both could blend with must lie a pixel away from the image,
    // unless boxes snap to device pixels: at scale 1, moved by whole pixels.
    // With a rim it may lie on the image's own edge (as near as sums of lengths
    // come to it).
    let (away, snaps) = (if rim { -0.02 } else { (1.0 / scale).max(1.0) }, |shift: &Option<(f32, f32)>| scale == 1.0 && shift.is_some_and(|(x, y)| x.fract() == 0.0 && y.fract() == 0.0));
    // The scopes open before `items[under]`: how far the transforms move it
    // (`None`: they do more than that), and the clips.
    let scopes = |under: usize| {
        let (mut shifts, mut clips) = (vec![Some((0.0f32, 0.0f32))], Vec::new());
        for it in &items[..under] {
            let shift = *shifts.last().unwrap_or(&None);
            match it {
                D::PushTransform(m) => shifts.push(shift.filter(|_| m[..4] == [1.0, 0.0, 0.0, 1.0]).map(|(x, y)| (x + m[4], y + m[5]))),
                D::PopTransform => { shifts.pop(); }
                D::PushClip(r) => clips.push(shift.map(|(x, y)| (r.translate(x, y), snaps(&shift)))),
                D::PushClipRounded(r, radii) => clips.push(shift.filter(|_| radii.iter().all(|&(h, v)| h == 0.0 && v == 0.0)).map(|(x, y)| (r.translate(x, y), false))),
                D::PushClipPath { .. } => clips.push(None),
                D::PopClip => { clips.pop(); }
                _ => {}
            }
        }
        (*shifts.last().unwrap_or(&None), clips)
    };
    let (shift, clips) = scopes(at);
    let Some((x, y)) = shift else { return false };
    let near = if snaps(&shift) { away.min(0.0) } else { away };
    // What clips the background clips the image too (a box paints its
    // backgrounds and its content under a clip each), and never softly.
    let cut_hard = |under: usize| scopes(under).1.iter().all(|clip| clips.contains(clip) && clip.is_some_and(|(r, hard)| hard || holds(&r.translate(-x, -y), away)));
    for (i, it) in items[..at].iter().enumerate().rev() {
        match it {
            D::Rect { rect: r, color: c, radius } if !r.intersect(rect).is_empty() => return *radius == 0.0 && *c == color && holds(r, near) && cut_hard(i),
            // A border around the image.
            D::Border { rect: r, widths: [top, right, bottom, left], radii, .. } if radii.iter().all(|&(h, v)| h == 0.0 && v == 0.0) && holds(&r.inset(*top, *right, *bottom, *left), near) => {}
            // The image's own clip: what it lets through is the image over
            // the background either way.
            D::PushClip(_) | D::PushClipRounded(..) | D::PopClip => {}
            // Another scope begins or ends.
            D::PushClipPath { .. } | D::PushTransform(_) | D::PopTransform | D::PushLayer(_) | D::PopLayer(_) | D::LayerMask(_) | D::MaskComposite(_) | D::LayerBlend(_) | D::PushFixed | D::PopFixed => return false,
            _ => if rabbithole_layout::display_item_bounds(it).is_none_or(|b| !b.intersect(rect).is_empty()) { return false },
        }
    }
    false
}

/// Whether some item takes its colors from what is below it. Over a color it
/// would mix with that; in a frame that shows the page it has always been
/// painted over white and black. (A blur is an average, which comes out
/// the same either way.)
fn reads_backdrop(items: &[rabbithole_layout::DisplayItem]) -> bool {
    use rabbithole_layout::DisplayItem as D;
    items.iter().any(|it| match it {
        D::BackdropFilter { filters, .. } => !filters.iter().all(|f| matches!(f, rabbithole_style::FilterOp::Blur(_))),
        D::Blended { .. } | D::LayerBlend(_) => true,
        D::Filtered { items, .. } | D::Isolated { items, .. } | D::LayerMask(items) => reads_backdrop(items),
        D::MaskComposite(layers) => layers.iter().any(|l| reads_backdrop(&l.0)),
        D::Transform3d(group) => group.blend != 0 || reads_backdrop(&group.items),
        _ => false,
    })
}

/// RGBA pixels of a frame painted into `canvas` and, if the page shows
/// through it, over `black`.
fn frame_pixels(canvas: &Canvas, black: Option<&Canvas>) -> Vec<u8> {
    let Some(black) = black else { return canvas.to_rgba8() };
    let mut out = vec![0; canvas.data.len() * 4];
    canvas.write_unmatted_region(black, &mut out, (0, 0, canvas.width, canvas.height));
    out
}

/// The edges of a picture of this size that [`Backdrop::Rimmed`] keeps clear,
/// as [x0, x1) × [y0, y1). (Two pixels: where the picture lies between the
/// page's pixels, the outermost of those takes from both.)
fn rim((pw, ph): (u32, u32)) -> [(u32, u32, u32, u32); 4] {
    const WIDTH: u32 = 2;
    let (left, top) = (WIDTH.min(pw), WIDTH.min(ph));
    let (right, bottom) = (pw.saturating_sub(WIDTH).max(left), ph.saturating_sub(WIDTH).max(top));
    [(0, 0, pw, top), (0, bottom, pw, ph), (0, top, left, bottom), (right, top, pw, bottom)]
}

/// Paint `regions` (device pixels) of a frame's document the clear way and
/// write them into its picture `rgba`. `white` and `black` are canvases of
/// its size; what they hold is no matter.
fn paint_clear_regions(child: &Page, list: &rabbithole_layout::DisplayList, scale: f32, regions: &[(u32, u32, u32, u32)], [white, black]: [&mut Canvas; 2], rgba: &mut [u8]) {
    let (sx, sy) = child.page_scroll;
    for &(x0, y0, x1, y1) in regions.iter().filter(|r| r.0 < r.2 && r.1 < r.3) {
        let r = Rect::new(x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32);
        let paint = |canvas: &mut Canvas, backdrop: Color| {
            canvas.push_clip(r);
            canvas.fill_rect(r, backdrop);
            if child.background.a == 255 {
                canvas.fill_rect(r, child.background);
            }
            canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            rabbithole_layout::paint_region(list, canvas, &child.fonts, sx, sy, Rect::new(r.x / scale, r.y / scale, r.w / scale, r.h / scale));
            canvas.pop_transform();
            canvas.pop_clip();
        };
        rabbithole_layout::painting_twice(|| {
            paint(white, Color::WHITE);
            paint(black, Color::BLACK);
        });
        white.write_unmatted_region(black, rgba, (x0, y0, x1, y1));
    }
}

/// A rectangle of one color drawn over the raster of a frame (left, top,
/// right and bottom, in its pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
struct FrameMark {
    area: (u32, u32, u32, u32),
    color: Color,
}

impl FrameMark {
    fn rect(&self) -> Rect {
        let (x0, y0, x1, y1) = self.area;
        Rect::new(x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32)
    }
}

/// Over the selected text of a control. (As the browser's own window has it.)
const SELECTED: Color = Color::rgba(0x1a, 0x73, 0xe8, 70);

/// Draw `marks` over the straight-alpha pixels of a picture `width` wide.
fn draw_marks(marks: &[FrameMark], rgba: &mut [u8], width: u32) {
    for FrameMark { area: (x0, y0, x1, y1), color } in marks {
        let a = color.a as u32;
        if a == 0 { continue; }
        for y in *y0..*y1 {
            let row = (y * width) as usize * 4;
            for px in rgba[row + *x0 as usize * 4..row + *x1 as usize * 4].chunks_exact_mut(4) {
                let under = px[3] as u32 * (255 - a) / 255;
                let all = a + under;
                for (p, c) in px.iter_mut().zip([color.r, color.g, color.b]) {
                    *p = ((c as u32 * a + *p as u32 * under + all / 2) / all) as u8;
                }
                px[3] = all as u8;
            }
        }
    }
}

/// Whole pixels covering each region of `damage` in a picture of this size
/// (as `repaint_regions` paints them): [x0, x1) × [y0, y1).
fn damage_pixels(damage: &[Rect], (pw, ph): (u32, u32)) -> Vec<(u32, u32, u32, u32)> {
    damage
        .iter()
        .map(|r| {
            let x0 = r.x.floor().clamp(0.0, pw as f32) as u32;
            let y0 = r.y.floor().clamp(0.0, ph as f32) as u32;
            let x1 = r.right().ceil().clamp(0.0, pw as f32) as u32;
            let y1 = r.bottom().ceil().clamp(0.0, ph as f32) as u32;
            (x0, y0, x1, y1)
        })
        .filter(|&(x0, y0, x1, y1)| x1 > x0 && y1 > y0)
        .collect()
}

/// The whole of a frame's document as RGBA pixels.
fn paint_frame(child: &Page, list: &rabbithole_layout::DisplayList, (pw, ph): (u32, u32), scale: f32, backdrop: Backdrop) -> Vec<u8> {
    let over = |backdrop: Color| {
        let mut canvas = Canvas::new(pw, ph);
        canvas.clear(backdrop);
        if child.background.a == 255 {
            canvas.fill_rect(Rect::new(0.0, 0.0, pw as f32, ph as f32), child.background);
        }
        let (sx, sy) = child.page_scroll;
        canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
        rabbithole_layout::paint(list, &mut canvas, &child.fonts, sx, sy);
        canvas.pop_transform();
        canvas
    };
    match backdrop {
        Backdrop::Solid(color) => frame_pixels(&over(color), None),
        Backdrop::Rimmed(color) => {
            let mut rgba = frame_pixels(&over(color), None);
            paint_clear_regions(child, list, scale, &rim((pw, ph)), [&mut Canvas::new(pw, ph), &mut Canvas::new(pw, ph)], &mut rgba);
            rgba
        }
        Backdrop::Clear => frame_pixels(&over(Color::WHITE), Some(&over(Color::BLACK))),
    }
}

impl PendingFrameDocument {
    fn fetching(response: FrameFetch) -> Self {
        let since = std::time::Instant::now();
        Self::Fetching { response, since, next: since + FRAME_POLL_YOUNG, look: Default::default() }
    }
}

/// How soon after a look for a frame's response the next one is, in the first
/// second (a nearby or cached document arrives within a few milliseconds;
/// waiting for a slow poll would dominate) and later. With a signal of its
/// arrival it only spaces out the looks at what else arrives.
const FRAME_POLL_YOUNG: std::time::Duration = std::time::Duration::from_millis(4);
const FRAME_POLL: std::time::Duration = std::time::Duration::from_millis(25);

fn fetch_frame_document(signal: Option<&rabbithole_net::wake::NetworkSignal>, load: impl FnOnce() -> FrameResponse + Send + 'static) -> Receiver<FrameResponse> {
    let (tx, rx) = rabbithole_net::wake::wake_channel(signal);
    std::thread::spawn(move || {
        let _ = tx.send(load());
    });
    rx
}

/// `document.referrer` of an `about:blank` frame or window, as Chrome gives
/// it: its creator's address, whatever the policy. One with an opaque origin,
/// which cannot read that address, gets no more than a request would.
fn blank_referrer(creator: Url, source: &Url, opaque: bool) -> String {
    if creator.scheme == "about" && creator.path == "srcdoc" {
        return creator.without_fragment().to_string();
    }
    if opaque {
        return srcdoc_referrer(source, ReferrerPolicy::default());
    }
    rabbithole_net::cors::referrer_for(source, source, ReferrerPolicy::UnsafeUrl).unwrap_or_default()
}

/// That of an `about:srcdoc` document: the creator under its policy, as for
/// another origin.
fn srcdoc_referrer(source: &Url, policy: ReferrerPolicy) -> String {
    Url::parse_absolute("https://elsewhere.invalid/").and_then(|elsewhere| rabbithole_net::cors::referrer_for(source, &elsewhere, policy)).unwrap_or_default()
}

fn loaded_frame_document(result: FrameResponse) -> Receiver<FrameResponse> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = tx.send(result);
    rx
}

fn frame_destination(doc: &Document, node: NodeId, isolated: bool) -> Destination {
    match doc.tag(node) {
        Some("frame") => Destination::Frame,
        Some("iframe") => Destination::IFrame,
        // A document embedded by <object> needs the broker's nested
        // redirect and cookie handling too. CSP still uses object-src.
        Some("object") if isolated => Destination::IFrame,
        _ => Destination::Document,
    }
}

fn frame_service_worker_allowed(sandboxed_ancestor: bool, doc: &Document, node: NodeId) -> bool {
    matches!(doc.tag(node), Some("frame" | "iframe"))
        && !sandboxed_ancestor
        && !lacks_frame_sandbox_permission(doc, node, "allow-same-origin")
}

/// One `<iframe>` of a page and the document inside it.
pub struct ChildFrame {
    /// The iframe element in the owner's document.
    pub node: NodeId,
    /// Frame id (stable across navigations of the frame).
    pub id: u64,
    pub source: FrameSource,
    pub page: Option<Box<Page>>,
    remote: Option<Box<remote::RemoteNavigation>>,
    sandbox: remote::Sandbox,
    requested_policy: Vec<String>,
    /// The `name` attribute when the last document was created, and the name
    /// that one left if it was another.
    name_given: Option<String>,
    name_kept: Option<String>,
    pending: Option<PendingFrameDocument>,
    /// A location navigation superseded the child resource that delayed
    /// the owner. Its replacement has its own navigation lifecycle.
    replaced_load: bool,
    /// The page shows a previous source; the current one must be loaded.
    stale: bool,
    /// No navigation has replaced the initial about:blank document.
    initial_document: bool,
    /// The initial about:blank load event was deferred with a nonblank source.
    deferred_initial_load: bool,
    /// This navigation was initiated with `loading=lazy` and does not delay its owner.
    lazy_load: bool,
    lazy_navigation: Option<LazyFrameNavigation>,
    /// Automatic lazy start (no `loading` attribute): decided once, at the
    /// first sync. `Some(true)` while the far-away frame has not started.
    auto_lazy: Option<bool>,
    /// Messages posted to the frame while it was deferred; delivered once
    /// its document has loaded (see [`Engine::hold_for_deferred_frame`]).
    held: Vec<FrameMessage>,
    /// Messages are being held until the started frame has loaded.
    holding: bool,
    /// Content box size (CSS px) the child is laid out for.
    pub size: (f32, f32),
    /// The owner (an `<object>` showing an SVG image) paints its image:
    /// the document is only there for scripts, never painted or hit.
    script_only: bool,
    /// The element is fullscreen because a document in the frame is (one of
    /// another process): it ends with that document.
    implied_fullscreen: bool,
    /// The child changed: [`Engine::paint_frames`] must look at it.
    pub(crate) dirty: bool,
    /// The child changed since `image` was painted (it is painted again
    /// when the page is presented).
    unpainted: bool,
    /// What `image` was painted over.
    pub(crate) backdrop: Backdrop,
    pub(crate) image: Option<Arc<Image>>,
    /// The child painted at device scale 1, kept to repaint only what
    /// changed (like the top-level page) instead of everything.
    canvas: Option<Canvas>,
    /// The caret and the like drawn on `image` (never on `canvas`).
    marks: Vec<FrameMark>,
    /// Where the owner draws `image` (see [`Page::frame_plane_candidates`]).
    plane: Option<FramePlane>,
    /// An auxiliary browsing context (a popup from `window.open`). Its
    /// `node` is a detached iframe element that only carries the name; it is
    /// never laid out, painted or removed with the DOM, and does not delay
    /// its opener's load event.
    pub(crate) popup: bool,
}

impl ChildFrame {
    /// Its document cannot be read here: another process has it, or it is
    /// still to come.
    pub(crate) fn is_elsewhere(&self) -> bool {
        self.remote.is_some() || self.page.is_none()
    }

    /// Whether the frame's browsing context is still attached to its owner
    /// (a popup stays attached until it is closed).
    pub(crate) fn attached(&self, doc: &Document) -> bool {
        self.popup || doc.is_connected(self.node)
    }

    /// The frame's page changed (a script did not tell): it is painted again.
    pub(crate) fn mark_changed(&mut self, changed: bool) {
        self.dirty |= changed;
    }

    /// The browsing context keeps its current document while its script runs.
    pub(crate) fn has_document(&self) -> bool {
        self.remote.is_some() || self.page.is_some() || DETACHED.with(|d| d.borrow().iter().any(|&(id, _)| id == self.id))
    }

    fn start_load(&mut self, engine: &Engine, load: impl FnOnce(&Engine) -> FrameFetch + 'static) {
        // A running old child may be temporarily detached from this slot.
        let notify = !self.initial_document && self.page.as_ref().is_none_or(|page| page.has_scripts());
        self.pending = Some(if notify {
            PendingFrameDocument::BeforeUnload(Box::new(load))
        } else {
            PendingFrameDocument::fetching(load(engine))
        });
    }

    fn take_mutated_meta_refresh(&mut self, scripting: bool) -> Option<crate::PendingNavigation> {
        let page = self.page.as_mut()?;
        page.take_mutated_meta_refresh(scripting, self.initial_document)
    }

    fn needs_load(&self) -> bool {
        self.pending.is_none() && (self.stale || (!self.has_document() && !self.image.as_ref().is_some_and(|image| image.broken)))
    }

    fn same_source(&self, source: &FrameSource, src: Option<&str>) -> bool {
        self.source == *source || self.lazy_navigation.as_ref().is_some_and(|navigation| {
            match (&self.source, source) {
                (FrameSource::Srcdoc(_), _) | (_, FrameSource::Srcdoc(_)) => false,
                _ => navigation.src.as_deref() == src,
            }
        })
    }
}

/// Child frames of a page.
#[derive(Default)]
pub struct Frames {
    pub children: Vec<ChildFrame>,
    pub(crate) isolated_opaque: bool,
    pub(crate) inherited_policy: Option<Box<InheritedPolicy>>,
    parser_frontier: Option<Box<ParserFrameFrontier>>,
    lazy_history_base: Option<Box<Url>>,
    /// The frame elements of the document and their sources, as last
    /// found by [`Engine::sync_frames`] (see [`FrameScan`]).
    scan: Option<FrameScan>,
    /// When deferred frames were last checked for a new load handler.
    observe_checked: Option<std::time::Instant>,
    /// The last `remote_frame_mattes` answer and what it was computed for.
    matte_cache: Option<matte::MatteCache>,
    /// An index of the display list (for the band rasters of mattes) and the list it indexes.
    matte_index: Option<((u64, u64), rabbithole_layout::ItemIndex)>,
    /// Regions of the display list rastered for mattes so far (tests and benchmarks).
    matte_rasters: u64,
    /// The last `remote_frame_unders` answers, and how many were rastered.
    under_cache: under::UnderCache,
    under_rasters: u64,
    /// Rasters of local children with their remote frame painted black or white, for nested mattes.
    nested_stand_ins: Vec<(matte::StandInKey, Arc<Image>)>,
}

/// The `<iframe>` / `<frame>` elements of a document in tree order with
/// their sources, valid while the document has the same incarnation and
/// mutation count, the base URL is the same (sources resolve against it)
/// and scripting is still on or off (`<noscript>` content).
struct FrameScan {
    doc: rabbithole_dom::DocumentWeak,
    epoch: u64,
    base: Url,
    uses_fallback_base: bool,
    fallback_base: Url,
    scripting: bool,
    nodes: Vec<NodeId>,
    sources: Vec<FrameSource>,
}

/// Before the parser's next blocking script, initial lazy navigations
/// beyond that script have no insertion-time request yet.
struct ParserFrameFrontier {
    doc: rabbithole_dom::DocumentWeak,
    original_nodes: usize,
    next_script: NodeId,
    first_waiting: Option<NodeId>,
}

impl Frames {
    pub(crate) fn child_page_mut(&mut self, index: usize) -> Option<&mut Page> {
        self.children.get_mut(index)?.page.as_deref_mut()
    }

    pub fn get(&self, node: NodeId) -> Option<&ChildFrame> {
        self.children.iter().find(|f| f.node == node)
    }

    pub(crate) fn index_after_callback(&self, index: usize, id: u64) -> Option<usize> {
        if self.children.get(index).is_some_and(|frame| frame.id == id) {
            return Some(index);
        }
        self.children.iter().position(|frame| frame.id == id)
    }

    pub(crate) fn begin_parser_lazy_frames(&mut self, doc: &Document, next_script: NodeId) {
        self.parser_frontier = Some(Box::new(ParserFrameFrontier {
            doc: doc.weak_identity(),
            original_nodes: doc.node_count(),
            next_script,
            first_waiting: None,
        }));
    }

    pub(crate) fn advance_parser_lazy_frames(&mut self, next_script: Option<NodeId>) -> bool {
        let Some(frontier) = self.parser_frontier.as_mut() else { return false };
        let cutoff = next_script.unwrap_or(frontier.original_nodes);
        let crossed_frame = frontier.first_waiting.is_some_and(|node| node < cutoff);
        frontier.next_script = cutoff;
        if next_script.is_none() {
            self.parser_frontier = None;
        }
        crossed_frame
    }

    pub(crate) fn set_lazy_history_base(&mut self, base: Url) {
        if self.lazy_history_base.as_deref() != Some(&base) {
            self.lazy_history_base = Some(Box::new(base));
            self.scan = None;
        }
    }
}

/// A message posted to another frame, waiting to be delivered.
#[derive(Debug, Clone)]
pub(crate) struct FrameMessage {
    remote: bool,
    pub from: u64,
    pub from_origin: String,
    pub to: u64,
    pub data: String,
    pub target_origin: String,
}

/// A storage area changed in document `from` (see
/// [`Engine::route_frame_messages`]).
pub(crate) struct StorageNotice {
    pub from: u64,
    pub origin: String,
    pub local: bool,
    pub key: Option<String>,
    pub old: Option<String>,
    pub new: Option<String>,
    pub url: String,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct FrameEntry {
    parent: Option<u64>,
    owner: Option<NodeId>,
    local_focus: Option<NodeId>,
    children: Vec<u64>,
    url: String,
    /// `name` attribute of the hosting iframe (named frame access).
    name: Option<String>,
    /// Only live JavaScript WindowProxies own this binding.
    proxy_documents: HashMap<Option<String>, Weak<rabbithole_script::FrameProxyDocument>>,
    /// An auxiliary browsing context: `parent` and `children` still link it
    /// to the page that holds it (for same-agent scripting), but scripts see
    /// a top-level context with an opener.
    aux: bool,
    /// An auxiliary context opened with popup window features (no toolbars).
    popup_window: bool,
    /// Screen position of an auxiliary context's window.
    screen: (i32, i32),
    opener: Option<u64>,
    /// `window.close()` ran; the context is removed at the next mail run.
    closed: bool,
}

/// A document that left its frame and still has to unload.
pub(crate) struct LeavingDocument {
    page: Box<Page>,
    entries: Vec<(u64, FrameEntry)>,
    roots: Vec<u64>,
}

#[derive(Clone)]
pub(crate) enum FrameNavigation {
    Navigate(Url),
    ReloadSrcdoc(Url),
    /// A navigation of an auxiliary context by another document: the
    /// source's URL is the referrer and its origin the initiator.
    /// A prepared request (a form submission) into an auxiliary context.
    Load(Box<Request>),
    NavigateFrom { url: Url, referrer: Option<Url>, referrer_policy: ReferrerPolicy, initiator: Initiator, user_activation: bool },
}

impl From<PendingNavigation> for FrameNavigation {
    fn from(nav: PendingNavigation) -> Self {
        if nav.reload_srcdoc {
            Self::ReloadSrcdoc(nav.request.url)
        } else if nav.request.url.scheme == "javascript" {
            Self::Navigate(nav.request.url)
        } else {
            Self::Load(Box::new(nav.request))
        }
    }
}

#[derive(Clone, Copy)]
enum FocusSelection {
    Legacy(u64),
    Shared(Option<u64>),
}

impl FocusSelection {
    fn context(self) -> Option<u64> {
        match self {
            Self::Legacy(frame) => Some(frame),
            Self::Shared(frame) => frame,
        }
    }
}

/// The frame tree of every page of an engine (what scripts can see of
/// other frames), plus queued cross-frame messages and navigations.
#[derive(Default)]
pub struct FrameRegistry {
    entries: HashMap<u64, FrameEntry>,
    /// The selected browsing context, keyed by top-level context.
    focused: HashMap<u64, FocusSelection>,
    pub(crate) outbox: Vec<FrameMessage>,
    pub(crate) navigations: Vec<(u64, FrameNavigation)>,
    pub(crate) storage: Vec<StorageNotice>,
    /// `sessionStorage` of each auxiliary context, a session of its own.
    aux_sessions: HashMap<u64, std::sync::Arc<std::sync::Mutex<crate::LocalStorage>>>,
    /// Auxiliary contexts whose script called `window.close()`.
    pub(crate) closing: Vec<u64>,
}

impl FrameRegistry {
    pub(crate) fn observe_frame_document(&mut self, frame: u64, origin: Option<String>) -> Option<Rc<rabbithole_script::FrameProxyDocument>> {
        let entry = self.entries.get_mut(&frame)?;
        entry.proxy_documents.retain(|_, binding| binding.strong_count() != 0);
        if let Some(binding) = entry.proxy_documents.get(&origin).and_then(Weak::upgrade) {
            return Some(binding);
        }
        let binding = Rc::new(rabbithole_script::FrameProxyDocument::new(frame, origin.clone()));
        entry.proxy_documents.insert(origin, Rc::downgrade(&binding));
        Some(binding)
    }

    fn focus_root(&self, mut frame: u64) -> u64 {
        while let Some(parent) = self.parent(frame) {
            frame = parent;
        }
        frame
    }

    fn child_towards(&self, ancestor: u64, mut frame: u64) -> Option<u64> {
        while let Some(parent) = self.parent(frame) {
            if parent == ancestor {
                return Some(frame);
            }
            frame = parent;
        }
        None
    }

    pub(crate) fn common_frame_ancestor(&self, mut source: u64, target: u64) -> Option<u64> {
        loop {
            if source == target || self.child_towards(source, target).is_some() {
                return Some(source);
            }
            source = self.parent(source)?;
        }
    }

    pub(crate) fn focused_context(&self, frame: u64) -> Option<u64> {
        let root = self.focus_root(frame);
        self.focused.get(&root).copied().unwrap_or(FocusSelection::Legacy(root)).context()
    }

    pub(crate) fn focus_is_in_descendant(&self, frame: u64) -> bool {
        self.focused_context(frame).and_then(|selected| self.child_towards(frame, selected)).is_some()
    }

    pub(crate) fn document_has_focus(&self, frame: u64) -> bool {
        self.focused_context(frame).is_some_and(|selected| frame == selected || self.child_towards(frame, selected).is_some())
    }

    /// An ancestor exposes the iframe leading to the selected context.
    /// Each document can also have its own focused element.
    pub(crate) fn focused_node(&self, frame: u64) -> Option<Option<NodeId>> {
        let root = self.focus_root(frame);
        let Some(&selected) = self.focused.get(&root) else {
            return (frame != root).then_some(None);
        };
        let local = self.entries.get(&frame)?.local_focus;
        let owner = selected.context().and_then(|context| self.child_towards(frame, context))
            .and_then(|child| self.frame_owner(child));
        Some(match selected {
            FocusSelection::Legacy(_) => owner.or(local),
            FocusSelection::Shared(_) => local.or(owner),
        })
    }

    pub(crate) fn local_focused_node(&self, frame: u64) -> Option<NodeId> {
        self.entries.get(&frame)?.local_focus
    }

    pub(crate) fn select_shared_focus(&mut self, frame: u64, selected: bool) {
        if self.entries.contains_key(&frame) {
            self.focused.insert(self.focus_root(frame), FocusSelection::Shared(selected.then_some(frame)));
        }
    }

    /// The child on the selected shared-realm focus chain, independently
    /// of the element each ancestor exposes through activeElement.
    fn shared_focused_child(&self, frame: u64) -> Option<u64> {
        let FocusSelection::Shared(Some(selected)) = self.focused.get(&self.focus_root(frame)).copied()? else {
            return None;
        };
        self.child_towards(frame, selected)
    }

    pub(crate) fn forget_disconnected_focus(&mut self, frame: u64, document: &Document) {
        if let Some(owner) = self.shared_focused_child(frame).and_then(|child| self.frame_owner(child)) {
            if !document.is_connected(owner) {
                self.select_shared_focus(frame, false);
            }
        }
    }

    pub(crate) fn frame_owner(&self, frame: u64) -> Option<NodeId> {
        self.entries.get(&frame)?.owner
    }

    pub(crate) fn update_focus(&mut self, frame: u64, node: Option<NodeId>, update: rabbithole_script::focus::FocusUpdate) {
        use rabbithole_script::focus::FocusUpdate;

        let root = self.focus_root(frame);
        let selection = self.focused.get(&root).copied().unwrap_or(FocusSelection::Legacy(root));
        let selected = selection.context();
        let activate = match update {
            FocusUpdate::ClearElement => matches!(selection, FocusSelection::Legacy(selected)
                if frame == selected || self.child_towards(frame, selected).is_some()),
            FocusUpdate::ActivateContext => true,
            FocusUpdate::KeepContext => false,
        };
        let Some(entry) = self.entries.get_mut(&frame) else { return };
        entry.local_focus = node;
        if activate {
            if selected != Some(frame) {
                if let Some(previous) = selected.and_then(|selected| self.entries.get_mut(&selected)) {
                    previous.local_focus = None;
                }
            }
            let selection = match selection {
                FocusSelection::Shared(Some(selected)) if selected == frame => selection,
                _ => FocusSelection::Legacy(frame),
            };
            self.focused.insert(root, selection);
        }
    }

    fn reset_document_focus(&mut self, frame: u64) {
        if let Some(entry) = self.entries.get_mut(&frame) {
            entry.local_focus = None;
        }
    }

    pub(crate) fn history_url_changed(&mut self, id: u64, url: &str) {
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.url = url.to_owned();
        }
    }

    pub fn parent(&self, id: u64) -> Option<u64> {
        self.entries.get(&id).and_then(|e| e.parent)
    }
    pub fn children(&self, id: u64) -> Vec<u64> {
        self.entries.get(&id).map(|e| e.children.iter().copied().filter(|c| !self.is_aux(*c)).collect()).unwrap_or_default()
    }
    pub fn exists(&self, id: u64) -> bool {
        self.entries.get(&id).is_some_and(|e| !e.closed)
    }
    pub fn is_aux(&self, id: u64) -> bool {
        self.entries.get(&id).is_some_and(|e| e.aux)
    }
    /// The opener of auxiliary context `id` while both are open.
    pub fn opener(&self, id: u64) -> Option<u64> {
        let e = self.entries.get(&id)?;
        e.opener.filter(|&o| e.aux && !e.closed && self.exists(o))
    }
    /// Mark auxiliary context `id` closed and queue its removal.
    pub(crate) fn close_aux(&mut self, id: u64) -> bool {
        let Some(entry) = self.entries.get_mut(&id).filter(|e| e.aux && !e.closed) else { return false };
        entry.closed = true;
        self.closing.push(id);
        true
    }
    /// The auxiliary context `id` is in, itself included; none: the engine's
    /// own top-level context.
    fn aux_top(&self, mut id: u64) -> Option<u64> {
        for _ in 0..64 {
            let entry = self.entries.get(&id)?;
            if entry.aux {
                return Some(id);
            }
            id = entry.parent?;
        }
        None
    }
    pub(crate) fn window_bars_visible(&self, id: u64) -> bool {
        !self.entries.get(&id).is_some_and(|e| e.aux && e.popup_window)
    }
    pub(crate) fn window_screen_position(&self, id: u64) -> (i32, i32) {
        self.entries.get(&id).filter(|e| e.aux).map_or((0, 0), |e| e.screen)
    }
    pub(crate) fn set_aux_name(&mut self, id: u64, name: &str) {
        if let Some(entry) = self.entries.get_mut(&id).filter(|e| e.aux) {
            entry.name = Some(name.to_owned());
        }
    }
    pub(crate) fn disown_aux(&mut self, id: u64) {
        if let Some(entry) = self.entries.get_mut(&id).filter(|e| e.aux) {
            entry.opener = None;
        }
    }
    /// The open auxiliary context named `name` (not `_blank`).
    pub fn named_aux(&self, name: &str) -> Option<u64> {
        let mut found: Option<u64> = None;
        for (&id, e) in &self.entries {
            if e.aux && !e.closed && e.name.as_deref() == Some(name) && found.is_none_or(|f| id < f) {
                found = Some(id);
            }
        }
        found
    }
    pub fn url(&self, id: u64) -> Option<String> {
        self.entries.get(&id).map(|e| e.url.clone())
    }
    /// The `name` of the iframe hosting frame `id`.
    pub fn name(&self, id: u64) -> Option<String> {
        self.entries.get(&id)?.name.clone()
    }
    /// The child of frame `id` whose iframe is named `name`.
    pub fn named_child(&self, id: u64, name: &str) -> Option<u64> {
        self.entries.get(&id)?.children.iter().copied().find(|c| self.entries.get(c).is_some_and(|e| !e.aux && e.name.as_deref() == Some(name)))
    }
    /// Copies of the registry entries of frame `id` and the frames below it.
    fn snapshot_tree(&self, id: u64) -> Vec<(u64, FrameEntry)> {
        let mut out = Vec::new();
        let mut pending = vec![id];
        while let Some(id) = pending.pop() {
            if let Some(entry) = self.entries.get(&id) {
                pending.extend(entry.children.iter().copied());
                out.push((id, entry.clone()));
            }
        }
        out
    }

    fn remove_tree(&mut self, id: u64) {
        if !self.focused.is_empty() {
            let root = self.focus_root(id);
            if id == root {
                self.focused.remove(&root);
            } else if let Some(selection) = self.focused.get(&root).copied() {
                if selection.context().is_some_and(|selected| selected == id || self.child_towards(id, selected).is_some()) {
                    match selection {
                        FocusSelection::Legacy(_) => {
                            let parent = self.parent(id).expect("non-root frame has a parent");
                            self.reset_document_focus(parent);
                            self.focused.insert(root, FocusSelection::Legacy(parent));
                        }
                        FocusSelection::Shared(_) => self.select_shared_focus(id, false),
                    }
                }
            }
        }
        if let Some(e) = self.entries.remove(&id) {
            for binding in e.proxy_documents.values().filter_map(Weak::upgrade) {
                binding.detach();
            }
            for c in e.children {
                self.remove_tree(c);
            }
        }
        self.outbox.retain(|m| m.to != id);
    }
}

/// Origin used for messages and `targetOrigin` checks. Documents without
/// a network origin (about:blank, srcdoc) inherit their parent's.
/// Is frame `id` `page` or one of its descendants?
fn find_frame_page(page: &Page, id: u64) -> bool {
    page.frame_id == id || page.frames.children.iter().any(|c| c.id == id || c.page.as_ref().map(|p| find_frame_page(p, id)).unwrap_or(false))
}

fn origin_of(page: &Page) -> String {
    page.frame_origin.clone().unwrap_or_else(|| page.url.origin())
}

pub(crate) fn page_origin(page: &Page) -> String {
    origin_of(page)
}

/// The web address standing for a blank or `srcdoc` document where only its
/// origin's will do (cookies, a policy's `'self'`): its URL says nothing of
/// that origin. None for other documents and for opaque origins.
pub(crate) fn inherited_url(page: &Page) -> Option<Url> {
    if !page.url.is_inherited_document() {
        return None;
    }
    let origin = serialize_origin(&page_origin(page));
    let root = Url::parse(&format!("{origin}/")).filter(Url::is_http)?;
    let descends_from = page.srcdoc.as_ref().map(|s| s.fallback_base.clone()).or_else(|| page.doc.fallback_base.as_deref().and_then(Url::parse_absolute));
    Some(descends_from.into_iter().chain([page.base_url.clone()]).find(|url| url.origin() == origin).unwrap_or(root))
}

/// The origin a permissions policy compares: an opaque one that has no
/// identity of its own yet gets the document's.
pub(crate) fn policy_origin(page: &Page) -> String {
    let origin = origin_of(page);
    if origin == "null" { opaque_origin_of(page.frame_id) } else { origin }
}

/// The origin the frame element at `node` names for its document (`'src'` in
/// its `allow` attribute): that of `src` against the parent's base URL, the
/// parent's own for `srcdoc`, `about:blank` and no `src`, opaque ("null")
/// when sandboxed into one and for URLs that have none.
pub(crate) fn declared_frame_origin(parent: &Page, node: NodeId) -> String {
    if parent.frame_origin_sandboxed || lacks_frame_sandbox_permission(&parent.doc, node, "allow-same-origin") {
        return "null".to_string();
    }
    match frame_source(&parent.doc, node, &parent.base_url, false) {
        FrameSource::Url(url) if url.scheme != "about" => url.origin(),
        _ => policy_origin(parent),
    }
}

/// The key of the `localStorage` and `sessionStorage` area of a document,
/// `None` for an opaque origin. `file:` documents have no tuple origin:
/// they, and the documents that inherit theirs, share one named area.
pub(crate) fn storage_origin(page: &Page) -> Option<String> {
    if page.frame_origin_sandboxed {
        return None;
    }
    let origin = origin_of(page);
    if !is_opaque_origin(&origin) {
        return Some(origin);
    }
    (origin == "null" && page.file_origin).then(|| "file://".to_string())
}

/// The opaque origin of a sandboxed document. It is only equal to itself
/// (and to the documents that inherit it), never to a tuple origin or to
/// another opaque one; `serialize_origin` turns it into `"null"`.
pub(crate) fn opaque_origin_of(frame: u64) -> String {
    format!("null#{frame}")
}

/// The origin as scripts see it: every opaque origin serializes to `"null"`.
pub(crate) fn serialize_origin(origin: &str) -> String {
    match origin.split_once('#') {
        Some(("null", _)) => "null".to_string(),
        _ => origin.to_string(),
    }
}

pub(crate) fn is_opaque_origin(origin: &str) -> bool {
    matches!(origin, "" | "null") || origin.starts_with("null#")
}

/// The origin a new frame document starts with. A document sandboxed
/// without allow-same-origin gets a fresh opaque origin whatever its URL
/// (network, data:, about:srcdoc); an inherited about:blank inside a
/// document that is already opaque shares that one.
fn frame_document_origin(page: &Page, node: NodeId, frame: u64, inherit: bool, origin_sandboxed: bool) -> Option<String> {
    if origin_sandboxed {
        let own = lacks_frame_sandbox_permission(&page.doc, node, "allow-same-origin");
        return Some(if inherit && page.frame_origin_sandboxed && !own { origin_of(page) } else { opaque_origin_of(frame) });
    }
    inherit.then(|| origin_of(page))
}

/// A serialized opaque origin never grants access to a shared realm.
pub(crate) fn frame_access_origin(page: &Page, shared: bool) -> Option<String> {
    if page.frames.isolated_opaque { return None; }
    let origin = origin_of(page);
    (!shared || (!page.frame_origin_sandboxed && !is_opaque_origin(&origin))).then_some(origin)
}

/// The browsing context `name` stands for in the document `source` (HTML
/// "find a navigable by target name"): itself, the frames below it, the rest
/// of its tree (the nearest ancestor's subtree first), then a popup. A
/// sandboxed document gets no further than the frames below it. Outside
/// those, the document needs the origin of the frame or of one of the frame's
/// ancestors.
pub(crate) fn named_target(engine: &Engine, source: &Page, name: &str) -> Option<u64> {
    if source.frame_name.as_deref() == Some(name) {
        return Some(source.frame_id);
    }
    if let Some(id) = named_below(source, name, None, &|_| false, true) {
        return Some(id);
    }
    if source.frame_sandboxed {
        return None;
    }
    // (Under a parent in another process the frames above may be sandboxed
    // without this process knowing: nothing is looked up through them.)
    if !engine.has_remote_parent() {
        let mut ancestors: Vec<&Page> = Vec::new();
        let mut id = source.frame_id;
        for _ in 0..32 {
            let registry = engine.frames.borrow();
            // A popup is the top of its own tree.
            if registry.is_aux(id) { break; }
            let Some(parent) = registry.parent(id) else { break };
            drop(registry);
            let Some(page) = ancestor_page(parent) else { break };
            ancestors.push(page);
            id = parent;
        }
        let origin = frame_access_origin(source, true);
        let same = |page: &Page| origin.is_some() && frame_access_origin(page, true) == origin;
        let mut searched = source.frame_id;
        for (level, page) in ancestors.iter().enumerate() {
            let allowed = ancestors[level..].iter().any(|page| same(page));
            if allowed && page.frame_name.as_deref() == Some(name) {
                return Some(page.frame_id);
            }
            if let Some(id) = named_below(page, name, Some(searched), &same, allowed) {
                return Some(id);
            }
            searched = page.frame_id;
        }
    }
    engine.frames.borrow().named_aux(name)
}

/// The first frame below `page` in tree order that is named `name` and may be
/// reached: `allowed` from here up, or by the `same` origin on the way down.
/// The subtree of frame `skip` is left out.
fn named_below(page: &Page, name: &str, skip: Option<u64>, same: &dyn Fn(&Page) -> bool, allowed: bool) -> Option<u64> {
    for node in page.doc.shadow_including_descendants(Document::ROOT) {
        let Some(child) = page.frames.get(node).filter(|c| !c.popup && Some(c.id) != skip) else { continue };
        // (A frame running detached from its owner is reached from there.)
        let inner: Option<&Page> = match child.page.as_deref() {
            Some(inner) => Some(inner),
            None => detached_page(child.id).map(|inner| &*inner),
        };
        let allowed = allowed || inner.is_some_and(same);
        if allowed && page.doc.attr(node, "name") == Some(name) {
            return Some(child.id);
        }
        if let Some(id) = inner.and_then(|inner| named_below(inner, name, None, same, allowed)) {
            return Some(id);
        }
    }
    None
}

/// The page of frame `id` anywhere below `page`.
pub(crate) fn find_frame_page_mut(page: &mut Page, id: u64) -> Option<&mut Page> {
    for c in page.frames.children.iter_mut() {
        let Some(child) = c.page.as_mut() else { continue };
        if child.frame_id == id {
            c.dirty = true;
            return Some(child);
        }
        if let Some(p) = find_frame_page_mut(child, id) {
            c.dirty = true;
            return Some(p);
        }
    }
    None
}

/// Iframe size from its attributes (the default 300×150 otherwise): the
/// natural size of the frame raster, so layout sizes the box exactly as
/// it would without content.
fn attr_size(doc: &Document, node: NodeId) -> (f32, f32) {
    let parse = |v: Option<&str>| v.and_then(|s| s.trim().trim_end_matches("px").parse::<f32>().ok()).filter(|v| *v >= 0.0);
    (parse(doc.attr(node, "width")).unwrap_or(300.0), parse(doc.attr(node, "height")).unwrap_or(150.0))
}

fn find_box_mut(b: &mut LayoutBox, node: NodeId) -> Option<&mut LayoutBox> {
    if b.node == Some(node) && b.pseudo.is_none() {
        return Some(b);
    }
    b.children.iter_mut().find_map(|c| find_box_mut(c, node))
}

impl Page {
    pub(crate) fn bridged_frame_document(&mut self) -> Option<rabbithole_script::FrameDocument> {
        if self.frame_document_handle.is_none() {
            self.frame_document_handle = rabbithole_script::FrameDocument::new(self.frame_id, &mut self.doc);
        }
        self.frame_document_handle.clone()
    }
}

impl Engine {
    fn frame_proxy_documents(&self, frame: u64) -> Vec<Rc<rabbithole_script::FrameProxyDocument>> {
        self.frames.borrow().entries.get(&frame).map_or_else(Vec::new, |entry| {
            entry.proxy_documents.values().filter_map(Weak::upgrade).collect()
        })
    }

    fn publish_frame_proxy_document(&self, page: &mut Page) -> bool {
        let bindings = self.frame_proxy_documents(page.frame_id);
        if bindings.is_empty() {
            return false;
        }
        let origin = frame_access_origin(page, true);
        let mut observed = false;
        for binding in bindings {
            if origin.as_deref().is_some_and(|origin| binding.observes(origin)) {
                self.initialize_frame_proxy_document(page, &binding);
                observed = true;
            } else if self.shared_frame_agents {
                binding.commit_shared(None);
            } else {
                binding.commit(None);
            }
        }
        observed
    }

    pub(crate) fn initialize_frame_proxy_document(&self, page: &mut Page, binding: &rabbithole_script::FrameProxyDocument) {
        if self.shared_frame_agents {
            let identity = page.doc.live_point_identity();
            binding.commit_shared(Some(identity.clone()));
            if let (Some(serial), Some(agent)) = (page.script.realm_serial, page.script.agent.as_ref()) {
                binding.bind_shared_document(&identity, serial, agent);
            }
        } else {
            binding.commit(page.bridged_frame_document());
        }
    }

    pub(crate) fn bind_shared_frame_proxy_documents(&self, page: &mut Page) {
        if !self.shared_frame_agents {
            return;
        }
        let bindings = self.frame_proxy_documents(page.frame_id);
        if bindings.is_empty() {
            return;
        }
        let (Some(serial), Some(agent)) = (page.script.realm_serial, page.script.agent.as_ref()) else { return };
        let identity = page.doc.live_point_identity();
        for binding in bindings {
            binding.bind_shared_document(&identity, serial, agent);
        }
    }

    fn frame_page_is_active(&self, page: &Page) -> bool {
        page.frame_depth == 0 || self.frames.borrow().exists(page.frame_id)
    }

    pub(crate) fn focused_node(&self, page: &Page) -> Option<NodeId> {
        self.frames.borrow().focused_node(page.frame_id).unwrap_or(page.state.focused)
    }

    fn active_focus_node(&self, page: &Page) -> Option<NodeId> {
        if self.frame_page_is_active(page) && self.frames.borrow().document_has_focus(page.frame_id) {
            self.focused_node(page)
        } else {
            None
        }
    }

    pub(crate) fn sync_page_focus(&self, page: &mut Page) -> Option<NodeId> {
        let focused = self.active_focus_node(page).filter(|&node| page.doc.is_connected(node));
        if self.update_page_focus(page, focused) {
            page.script.dom_dirty |= page.has_dynamic_rules;
            let local = self.focused_node(page);
            if let Some(host) = page.script.host.as_mut() {
                host.set_focused(local);
            }
        }
        focused
    }

    /// Run `f` on the page of child frame `i`, detached from `page` and
    /// with `page` on the ancestor stack (so scripts in the child can reach
    /// their parent's document). The child is put back afterwards.
    pub(crate) fn with_child<R>(&self, page: &mut Page, i: usize, f: impl FnOnce(&mut Page) -> R) -> Option<R> {
        let id = page.frames.children.get(i)?.id;
        let mut child = page.frames.children.get_mut(i)?.page.take()?;
        child.pointer.touch_compat = page.pointer.touch_compat;
        child.pointer.automatic = page.pointer.automatic;
        child.pointer.by_browser = page.pointer.by_browser;
        let r = {
            let _g = AncestorGuard::push(page);
            let _detached = DetachedFrameGuard::push(&mut child);
            f(&mut child)
        };
        if let Some(c) = page.frames.children.iter_mut().find(|c| c.id == id) {
            if c.page.is_none() && c.remote.is_none() {
                c.page = Some(child);
            }
        }
        // The child's scripts may have changed this document or activated
        // its frame owner while this document's script host was in use.
        self.sync_page_focus(page);
        if page.script.dom_dirty && page.script.host.is_some() {
            page.script.dom_dirty = false;
            self.restyle(page);
        }
        Some(r)
    }

    /// Run an embedder operation in the existing browsing context, retaining
    /// the ancestor guard used by normal frame input and script dispatch.
    /// Returns None when the context was removed; no Page pointer is retained.
    pub fn with_browsing_context<R>(&self, page: &mut Page, id: u64, run: impl FnOnce(&mut Page) -> R) -> Option<R> {
        if page.frame_id == id { return Some(run(page)); }
        let mut run = Some(run);
        self.with_frame(page, id, &mut |child| run.take().expect("frame callback runs once")(child))
    }

    /// Install a request already loaded by an embedder into an existing child.
    /// The normal frame installer owns ID/origin/realm and parent load events.
    pub fn install_browsing_context(&self, page: &mut Page, id: u64, loaded: Loaded) -> Option<ScriptOutcome> {
        fn owner(page: &Page, id: u64) -> Option<(u64, NodeId)> {
            for child in &page.frames.children {
                if child.id == id { return Some((page.frame_id, child.node)); }
                if let Some(found) = child.page.as_deref().and_then(|page| owner(page, id)) { return Some(found); }
            }
            None
        }
        let (parent, node) = owner(page, id)?;
        self.with_browsing_context(page, parent, |page| {
            let index=page.frames.children.iter().position(|child|child.id==id && child.node==node)?;
            // An older in-flight request must not overwrite this navigation.
            page.frames.children[index].pending=None;
            page.frames.children[index].stale=false;
            let mut outcome=ScriptOutcome::default();
            self.install_frame(page,index,Ok(loaded),None,&mut outcome);
            Some(outcome)
        }).flatten()
    }

    /// Run `f` on the page of descendant frame `id` of `page` (detached
    /// like [`Engine::with_child`], every page between them on the
    /// ancestor stack).
    pub(crate) fn with_frame<R>(&self, page: &mut Page, id: u64, f: &mut dyn FnMut(&mut Page) -> R) -> Option<R> {
        if let Some(i) = page.frames.children.iter().position(|c| c.id == id) {
            return self.with_child(page, i, |c| f(c));
        }
        let i = page.frames.children.iter().position(|c| c.page.as_ref().map(|p| find_frame_page(p, id)).unwrap_or(false))?;
        self.with_child(page, i, |c| self.with_frame(c, id, f)).flatten()
    }

    fn with_script_frame<R>(&self, page: &mut Page, id: u64, run: &mut dyn FnMut(&mut Page) -> R) -> Option<R> {
        if id == page.frame_id {
            return None;
        }
        let owner = self.frames.borrow().common_frame_ancestor(page.frame_id, id)?;
        let branch = if owner == page.frame_id { page } else { active_frame_ancestor(owner)? };
        if branch.frame_id == id {
            // This ancestor is already guarded. A resident browsing context
            // in another branch must be taken out of its slot before JS.
            Some(run(branch))
        } else {
            self.with_frame(branch, id, run)
        }
    }

    /// Run a same-origin request in the realm of frame `id` (see
    /// [`rabbithole_script::FrameCall`]): a descendant of `page`, or an
    /// ancestor (or a frame below one) of the page whose script is running
    /// (`parent.f()` from a child). None when the frame is cross-origin,
    /// gone, or running script itself.
    pub(crate) fn call_in_frame(&self, page: &mut Page, id: u64, call: rabbithole_script::FrameCall) -> Option<rabbithole_script::FrameReply> {
        let origin = frame_access_origin(page, self.shared_frame_agents)?;
        let mut call = Some(call);
        let mut run = |child: &mut Page| {
            if frame_access_origin(child, self.shared_frame_agents).as_ref() != Some(&origin) {
                return None;
            }
            // A document without scripts of its own (the initial
            // about:blank) gets its realm when a parent first scripts it.
            if child.script.host.is_none() && !child.script.scripts_ran && self.scripting {
                self.ensure_script_host(child);
            }
            let mut host = child.script.host.take()?;
            let reply = {
                let mut env = EngineEnv { engine: self, page: child };
                host.frame_call(&mut env, call.take()?)
            };
            child.script.host = Some(host);
            // Restyled and repainted on the next sync (or layout query).
            child.script.dom_dirty = true;
            Some(reply)
        };
        let r = self.with_script_frame(page, id, &mut run).flatten();
        if r.is_some() {
            TOUCHED.with(|t| {
                let mut t = t.borrow_mut();
                if !t.contains(&id) {
                    t.push(id);
                }
            });
        }
        r
    }

    /// Microtask checkpoint of the frames scripts of `page` called into.
    pub(crate) fn frame_microtasks(&self, page: &mut Page) {
        let ids = TOUCHED.with(|t| std::mem::take(&mut *t.borrow_mut()));
        for id in ids {
            let mut run = |child: &mut Page| {
                if let Some(mut host) = child.script.host.take() {
                    {
                        let mut env = EngineEnv { engine: self, page: child };
                        host.run_jobs(&mut env);
                    }
                    child.script.host = Some(host);
                    child.script.dom_dirty = true;
                }
            };
            self.with_script_frame(page, id, &mut run);
        }
    }

    /// Whether `node` owns a child frame (an `<iframe>`, `<frame>`, ...).
    pub fn is_frame_owner(page: &Page, node: NodeId) -> bool {
        Self::child_index(page, node).is_some()
    }

    pub(crate) fn child_index(page: &Page, node: NodeId) -> Option<usize> {
        page.frames.children.iter().position(|c| c.node == node)
    }
}

impl Page {
    /// Whether the video of a child frame (nested ones included) has a
    /// picture the page has not painted yet.
    pub fn frames_video_pending(&self) -> bool {
        self.frames.children.iter().any(|c| c.page.as_ref().is_some_and(|p| p.incr.video_frame_pending || p.frames_video_pending()))
    }

    /// The child owning the press can hold capture outside its viewport.
    pub(crate) fn captured_pointer_frame(&self) -> Option<NodeId> {
        let node = self.pointer.frame_press?;
        let child = self.frames.get(node)?.page.as_deref()?;
        (child.pointer.tracks_capture(&child.doc) || child.captured_pointer_frame().is_some()).then_some(node)
    }

    /// The loaded child documents with their iframe content boxes
    /// (document coordinates), for the embedder's touch routing.
    pub fn frame_pages(&self) -> Vec<(Rect, &Page)> {
        self.frames.children.iter().filter(|c| !c.script_only).filter_map(|c| Some((self.frame_content_rect(c.node)?, c.page.as_deref()?))).collect()
    }

    /// Content box (document coordinates) of the iframe hosting `frame`.
    pub fn frame_content_rect(&self, node: NodeId) -> Option<Rect> {
        self.layout.box_of(&self.doc, node).map(|b| b.content_rect)
    }

    /// The child frame (iframe element, child page) at viewport point
    /// `(x, y)`, with the point in the child's viewport coordinates.
    pub(crate) fn frame_at_viewport(&self, x: f32, y: f32) -> Option<(NodeId, f32, f32)> {
        self.frame_at_node(self.node_at_viewport(x, y)?, x, y)
    }

    /// [`Self::frame_at_viewport`] where `node` is what is under the point.
    pub(crate) fn frame_at_node(&self, node: NodeId, x: f32, y: f32) -> Option<(NodeId, f32, f32)> {
        let f = self.frames.get(node)?;
        if f.script_only {
            return None;
        }
        f.page.as_ref()?;
        let (cx, cy) = self.frame_viewport_point(node, x, y)?;
        Some((node, cx, cy))
    }

    /// The content box is in layout coordinates, before the enclosing
    /// fixed, sticky and transform scopes recorded by paint.
    pub(crate) fn frame_viewport_point(&self, node: NodeId, x: f32, y: f32) -> Option<(f32, f32)> {
        let r = self.frame_content_rect(node)?;
        // A captured frame may lose its paint scope during the gesture.
        // Keep forwarding the sequence in document coordinates in that case.
        let (dx, dy) = self.display_list.hits.frame_point(node, (x, y), self.page_scroll)
            .unwrap_or((x + self.page_scroll.0, y + self.page_scroll.1));
        Some((dx - r.x, dy - r.y))
    }

    /// Cursor and link under viewport point `(x, y)` for the embedder's
    /// pointer feedback, looking into the frame under the point (nested
    /// frames included).
    pub fn hover_info(&self, x: f32, y: f32) -> HoverInfo {
        if let Some((node, cx, cy)) = self.frame_at_viewport(x, y) {
            if let Some(child) = self.frames.get(node).and_then(|c| c.page.as_deref()) {
                // Each page applies its own scroll during hit testing.
                return child.hover_info(cx, cy);
            }
        }
        let node = self.node_at_viewport(x, y);
        let link = node.and_then(|n| self.link_of(n));
        let mut cursor = match self.cursor_at(x + self.page_scroll.0, y + self.page_scroll.1) {
            "pointer" => "pointer",
            "text" => "text",
            _ => "default",
        };
        if link.is_some() {
            cursor = "pointer";
        }
        if let Some(c) = node.and_then(|n| self.control_of(n)) {
            if matches!(self.control_kind(c), crate::forms::ControlKind::Text | crate::forms::ControlKind::Password | crate::forms::ControlKind::TextArea) {
                cursor = "text";
            }
        }
        HoverInfo { cursor, link }
    }

    pub(crate) fn frame_mut(&mut self, node: NodeId) -> Option<&mut ChildFrame> {
        self.frames.children.iter_mut().find(|f| f.node == node)
    }

    /// Visit this page and every descendant frame page.
    pub fn for_each_frame_page(&self, f: &mut dyn FnMut(&Page)) {
        f(self);
        for c in &self.frames.children {
            if let Some(p) = &c.page {
                p.for_each_frame_page(f);
            }
        }
    }

    /// Lazy embeds do not delay the owner's load event. Eager children
    /// finish after their own load-delaying descendants.
    pub(crate) fn has_load_delaying_frame(&self) -> bool {
        self.frames.children.iter().any(|c| {
            !c.popup && !c.replaced_load && !c.lazy_load
                && (c.pending.is_some() || c.remote_loading() || c.page.as_ref().is_some_and(|p|
                    p.script.waiting_for_load || p.script.frame_initial_load_pending || p.script.frame_load_pending))
        })
    }

    fn lazy_frame_near_viewport(&self, node: NodeId) -> bool {
        let viewport = Rect::new(self.page_scroll.0, self.page_scroll.1, self.viewport.width, self.viewport.height);
        self.layout.near_scrollports(&self.doc, node, viewport, LAZY_FRAME_MARGIN, self.page_scroll)
    }

    /// Any frame load still in progress (this page or below)?
    pub fn frames_loading(&self) -> bool {
        self.frames.children.iter().any(|c| c.pending.is_some() || c.remote_loading() || c.page.as_ref().map(|p| p.script.waiting_for_load || p.script.frame_load_pending || p.script.frame_initial_load_pending || p.frames_loading()).unwrap_or(false))
    }

    /// Whether the document of `frame` has to wait. It is requested as soon as
    /// the text of this one is there, but a parser creates the element only
    /// after the blocking scripts before it have run: until then nobody
    /// listens to what its scripts say. (A service worker's answer is still
    /// gone after.)
    fn holds_frame(&self, frame: &ChildFrame) -> bool {
        !frame.popup && self.parser_not_at(frame.node)
            && matches!(&frame.pending, Some(PendingFrameDocument::Fetching { response, .. }) if !matches!(response, FrameFetch::ServiceWorker { .. }))
    }

    pub(crate) fn frames_next_due(&self) -> Option<f64> {
        let mut due: Option<f64> = None;
        let ms = |at: std::time::Instant| self.image_state.clock.map(|origin| at.saturating_duration_since(origin).as_secs_f64() * 1000.0).unwrap_or(0.0);
        for c in &self.frames.children {
            let d = match &c.pending {
                // (The scripts it waits for wake the page.)
                Some(_) if self.holds_frame(c) => None,
                Some(PendingFrameDocument::Fetching { response: FrameFetch::ServiceWorker { navigation, .. }, next, .. }) => Some(navigation.next_due(ms(std::time::Instant::now())).max(ms(*next))),
                Some(PendingFrameDocument::Fetching { next, look, .. }) => look.stale().then(|| ms(*next)),
                Some(_) => Some(0.0),
                None => c.page.as_ref().and_then(|p| if p.script.frame_load_pending || p.script.frame_initial_load_pending { Some(0.0) } else { p.next_script_due() }),
            };
            if let Some(d) = d {
                due = Some(due.map(|x: f64| x.min(d)).unwrap_or(d));
            }
        }
        due
    }
}

impl Engine {
    pub(crate) fn resume_visible_lazy_frames(&self, page: &mut Page) {
        if page.frames.children.iter().any(|c| c.lazy_navigation.is_some() && c.needs_load() && page.lazy_frame_near_viewport(c.node)) {
            self.sync_frames(page);
        }
    }

    /// Reconcile the page's child frames with its `<iframe>` elements and
    /// their laid-out sizes; start loads, resize and repaint children.
    /// Called after every layout of the page.
    /// Resize the viewport of child frame `id` to its iframe's current
    /// content box (the parent's layout must be up to date), so the
    /// frame's media queries see it before the next frame sync.
    pub(crate) fn update_frame_viewport(&self, page: &mut Page, id: u64) {
        let Some(i) = page.frames.children.iter().position(|c| c.id == id) else { return };
        let node = page.frames.children[i].node;
        let Some(r) = page.frame_content_rect(node) else { return };
        let s = (r.w.max(0.0), r.h.max(0.0));
        let c = &mut page.frames.children[i];
        let vp = Viewport { width: s.0.max(1.0), height: s.1.max(1.0) };
        let size_same = (s.0 - c.size.0).abs() <= 0.01 && (s.1 - c.size.1).abs() <= 0.01;
        // The layout may have recorded the new size before the frame's page
        // took it as its viewport.
        let page_same = c.page.as_ref().is_none_or(|p| p.viewport == vp);
        if size_same && page_same {
            return;
        }
        if !size_same {
            c.size = s;
            c.dirty = true;
        }
        if let Some(p) = c.page.as_mut() {
            if p.viewport != vp {
                p.note_viewport_change();
                p.viewport = vp;
                p.script.dom_dirty = true;
                c.dirty = true;
            }
        }
    }

    /// A document leaves its browsing context (its iframe was removed or it
    /// is being replaced): fire `pagehide` and `unload` at it and at the
    /// documents nested in it. Requests its handlers start with `keepalive`
    /// outlive the document.
    pub(crate) fn unload_document(&self, parent: &mut Page, child: &mut Page) {
        let _ancestor = AncestorGuard::push(parent);
        self.unload_tree(child);
    }

    /// Queue a document that left `page`'s frames for its `pagehide` and
    /// `unload` (a document without scripts has nothing to run). `roots` are
    /// the frames it took out of the registry: they are put back while the
    /// handlers run, so these still see their frame tree.
    fn queue_leaving(&self, page: &mut Page, mut child: Box<Page>, entries: Vec<(u64, FrameEntry)>, roots: Vec<u64>) {
        // Only a document with something to run waits for its unload; the
        // others are dropped (retired) at once.
        fn has_unload_work(page: &Page) -> bool {
            page.script.host.as_ref().is_some_and(|host| host.has_unload_work(&page.doc))
                || !page.script.leaving.is_empty()
                || page.frames.children.iter().any(|c| c.page.as_deref().is_some_and(has_unload_work))
        }
        fn retire_tree(page: &mut Page) {
            // An ancestor's handler may itself remove this document.
            // Reuse its original storage in that case, so existing wrappers
            // still see mutations from both rounds of handlers.
            page.unload_arena = match page.unload_arena.take() {
                Some(crate::UnloadArena::Running(arena)) => {
                    arena.swap_for_unload(&mut page.doc);
                    Some(crate::UnloadArena::Queued(arena))
                }
                Some(queued) => Some(queued),
                None => page.retire_document().map(crate::UnloadArena::Queued),
            };
            for child in page.frames.children.iter_mut().filter_map(|c| c.page.as_deref_mut()) {
                retire_tree(child);
            }
        }
        if has_unload_work(&child) {
            retire_tree(&mut child);
            page.script.leaving.push(LeavingDocument { page: child, entries, roots });
        }
    }

    /// `pagehide` and `unload` of the documents that left `page`'s frames,
    /// queued while one of its scripts was still running.
    pub(crate) fn unload_leaving_documents(&self, page: &mut Page) {
        fn resume_tree(page: &mut Page) {
            if let Some(crate::UnloadArena::Queued(arena)) = page.unload_arena.take() {
                arena.swap_for_unload(&mut page.doc);
                page.unload_arena = Some(crate::UnloadArena::Running(arena));
            }
            for child in page.frames.children.iter_mut().filter_map(|c| c.page.as_deref_mut()) {
                resume_tree(child);
            }
        }
        for mut leaving in std::mem::take(&mut page.script.leaving) {
            resume_tree(&mut leaving.page);
            {
                let mut registry = self.frames.borrow_mut();
                for (id, entry) in leaving.entries {
                    registry.entries.insert(id, entry);
                }
            }
            self.unload_document(page, &mut leaving.page);
            let mut registry = self.frames.borrow_mut();
            for id in leaving.roots {
                registry.remove_tree(id);
            }
        }
    }

    /// A top-level document is being left (navigation, close): `pagehide`
    /// and `unload` at it and then at the documents of its frames.
    pub fn unload_page(&self, page: &mut Page) {
        if !page.script.leaving.is_empty() && page.has_scripts() {
            self.unload_leaving_documents(page);
        }
        if page.has_scripts() {
            for event in ["pagehide", "unload"] {
                let _ = self.dispatch_window_event(page, event);
            }
        }
        for i in 0..page.frames.children.len() {
            self.with_child(page, i, |child| self.unload_tree(child));
        }
    }

    fn unload_tree(&self, page: &mut Page) {
        let _detached = DetachedFrameGuard::push(page);
        if !page.script.leaving.is_empty() && page.has_scripts() {
            self.unload_leaving_documents(page);
        }
        if page.has_scripts() {
            for event in ["pagehide", "unload"] {
                let _ = self.dispatch_window_event(page, event);
            }
        }
        for i in 0..page.frames.children.len() {
            self.with_child(page, i, |child| self.unload_tree(child));
        }
    }

    pub(crate) fn retire_detached_frames(&self, page: &mut Page) {
        for node in page.doc.take_detached_frame_owners() {
            let Some(index) = Self::child_index(page, node) else { continue };
            let mut frame = page.frames.children.remove(index);
            {
                let mut registry = self.frames.borrow_mut();
                let entries = registry.snapshot_tree(frame.id);
                registry.remove_tree(frame.id);
                drop(registry);
                if let Some(child) = frame.page.take() {
                    self.queue_leaving(page, child, entries, vec![frame.id]);
                }
                let mut registry = self.frames.borrow_mut();
                if let Some(owner) = registry.entries.get_mut(&page.frame_id) {
                    owner.children.retain(|&id| id != frame.id);
                }
            }
            if frame.image.is_some() {
                page.images.remove(&node);
            }
            if page.pointer.frame_hover == Some(node) {
                page.pointer.frame_hover = None;
            }
            if page.pointer.frame_press == Some(node) {
                page.pointer.frame_press = None;
            }
            page.script.dom_dirty = true;
        }
    }

    pub(crate) fn sync_frames(&self, page: &mut Page) {
        if !self.frame_page_is_active(page) {
            // A callback can outlive removal of its frame. Nothing in that
            // retained document may register new browsing contexts.
            return;
        }
        self.retire_detached_frames(page);
        if page.frames.parser_frontier.as_ref().is_some_and(|frontier| !frontier.doc.is_for(&page.doc)) {
            page.frames.parser_frontier = None;
        }
        let epoch = page.doc.epoch();
        let fallback = frame_fallback_base(page);
        let fresh = page.frames.scan.as_ref().is_some_and(|s| s.epoch == epoch && s.scripting == self.scripting && s.doc.is_for(&page.doc) && &s.fallback_base == fallback);
        if !fresh {
            let nodes: Vec<NodeId> = if self.frame_depth_limit(page) {
                Vec::new()
            } else {
                // With scripting on, `<noscript>` content is inert. Frames
                // in connected shadow trees have browsing contexts too
                // (after the document tree's, which keep their indices):
                // without one, a frame's document was dropped and
                // recreated on every sync while scripts still held nodes
                // of the old one.
                let roots = std::iter::once(Document::ROOT).chain(page.doc.connected_shadow_roots());
                roots
                    .flat_map(|r| page.doc.frame_like_elements(r))
                    .filter(|&n| (matches!(page.doc.tag(n), Some("iframe" | "frame")) || rabbithole_layout::object_shows_document(&page.doc, n) || (self.scripting && rabbithole_layout::object_has_script_document(&page.doc, n))) && !(self.scripting && crate::in_noscript(&page.doc, n)))
                    .take(MAX_FRAMES_PER_PAGE)
                    .collect()
            };
            let explicit_base = if nodes.is_empty() { None } else { frame_explicit_base(page) };
            let uses_fallback_base = explicit_base.is_none();
            let base = explicit_base.unwrap_or_else(|| fallback.clone());
            let lazy_base = if uses_fallback_base {
                page.frames.lazy_history_base.as_deref().unwrap_or(&base)
            } else {
                &base
            };
            let sources = nodes.iter().map(|&node| {
                let source_base = if frame_has_lazy_loading(&page.doc, node) { lazy_base } else { &base };
                frame_source(&page.doc, node, source_base, self.app_links)
            }).collect();
            page.frames.scan = Some(FrameScan { doc: page.doc.weak_identity(), epoch, base, uses_fallback_base, fallback_base: fallback.clone(), scripting: self.scripting, nodes, sources });
        }
        let repeated_srcdoc = std::mem::take(&mut page.doc.pending_srcdoc);
        let changed_src = std::mem::take(&mut page.doc.pending_iframe_src);
        let scan = page.frames.scan.as_ref().expect("frame scan");
        if scan.nodes.is_empty() && page.frames.children.is_empty() {
            page.frames.parser_frontier = None;
            return;
        }
        let base = scan.base.clone();
        let lazy_base = if scan.uses_fallback_base { page.frames.lazy_history_base.as_deref().cloned() } else { None };
        let iframes = scan.nodes.clone();
        let sources = scan.sources.clone();
        // Removed iframes unload and drop their browsing context.
        let mut gone = Vec::new();
        let mut k = 0;
        while k < page.frames.children.len() {
            if page.frames.children[k].popup || iframes.contains(&page.frames.children[k].node) {
                k += 1;
            } else {
                gone.push(page.frames.children.remove(k));
            }
        }
        let mut changed = !gone.is_empty();
        for mut c in gone {
            page.doc.untrack_frame_owner(c.node);
            if c.remote.is_some() && c.image.is_some() { page.images.remove(&c.node); }
            let entries = self.frames.borrow().snapshot_tree(c.id);
            self.frames.borrow_mut().remove_tree(c.id);
            if let Some(child) = c.page.take() {
                self.queue_leaving(page, child, entries, vec![c.id]);
            }
        }
        let mut reg = self.frames.borrow_mut();
        for (&node, source) in iframes.iter().zip(sources) {
            match page.frames.children.iter_mut().find(|c| c.node == node) {
                Some(c) if c.same_source(&source, page.doc.attr(node, "src"))
                    && !repeated_srcdoc.contains(&node)
                    && !((c.lazy_navigation.is_some() || self.frame_isolation.is_some()) && changed_src.contains(&node))
                    // Setting `src` loads a document again, even from the same
                    // address (HTML §4.8.5); about:blank is left as it is.
                    && !(changed_src.contains(&node) && c.has_document()
                        && matches!(&source, FrameSource::Url(url) if url.scheme != "about")) => {}
                Some(c) => {
                    // `src` changed: navigate the frame. The current
                    // document stays until the new one arrives (scripts
                    // keep seeing the initial about:blank document).
                    c.source = source;
                    c.script_only = rabbithole_layout::object_has_script_document(&page.doc, node);
                    c.replaced_load = false;
                    c.pending = None;
                    c.stale = true;
                    c.lazy_load = false;
                    c.lazy_navigation = None;
                    // A script that changes `src` wants the load now.
                    c.auto_lazy = Some(false);
                    if let Some(p) = c.page.as_mut() {
                        p.script.frame_load_pending = false;
                        p.script.frame_initial_load_pending = false;
                    }
                    changed = true;
                }
                None => {
                    let script_only = rabbithole_layout::object_has_script_document(&page.doc, node);
                    page.frames.children.push(ChildFrame { node, id: new_frame_id(), source, page: None, remote: None, sandbox: Default::default(), requested_policy: Vec::new(), name_given: None, name_kept: None, pending: None, replaced_load: false, stale: false, initial_document: true, deferred_initial_load: false, lazy_load: false, lazy_navigation: None, auto_lazy: None, held: Vec::new(), holding: false, size: attr_size(&page.doc, node), script_only, dirty: true, unpainted: false, backdrop: Backdrop::WHITE, image: None, canvas: None, marks: Vec::new(), plane: None, implied_fullscreen: false, popup: false });
                    if matches!(page.doc.tag(node), Some("iframe" | "frame")) {
                        page.doc.track_frame_owner(node);
                    }
                    changed = true;
                }
            }
        }
        if changed {
            // Document order.
            page.frames.children.sort_by_key(|c| iframes.iter().position(|&n| n == c.node).unwrap_or(usize::MAX));
        }
        let id = page.frame_id;
        let entry = reg.entries.entry(id).or_default();
        entry.url = page.url.to_string();
        entry.children = page.frames.children.iter().map(|c| c.id).collect();
        for c in &page.frames.children {
            let e = reg.entries.entry(c.id).or_default();
            e.parent = Some(id);
            e.owner = Some(c.node);
            // A popup's name is the context's own (`window.name`), not an attribute.
            if !c.popup {
                e.name = page.doc.attr(c.node, "name").map(|s| s.to_string());
            }
            e.aux = c.popup;
            if let Some(p) = &c.page {
                e.url = p.script.host.as_ref().and_then(|host| host.location_override()).unwrap_or_else(|| p.url.to_string());
            }
        }
        drop(reg);

        // Sizes from layout; start loads.
        let base_loader = {
            let mut l = self.loader.bound_to_frames_of(page);
            l.defer_scripts = false;
            l.xml_documents = true;
            if page.frames.children.iter().any(ChildFrame::needs_load) {
                l.csp = Arc::new(inherited_policies_of(page));
            }
            l
        };
        let ancestors = ancestor_origins_of(page);
        // A frame without a document and without `src` gets its initial
        // about:blank document now (not through a later load, which would
        // replace a document scripts already wrote into and fire a stray
        // `load`).
        let blank: Vec<NodeId> = page.frames.children.iter().filter(|c| c.pending.is_none() && c.source == FrameSource::Blank && !c.has_document()).map(|c| c.node).collect();
        for node in blank {
            self.create_blank_frame(page, node);
        }
        let mut first_waiting: Option<NodeId> = None;
        for i in 0..page.frames.children.len() {
            let node = page.frames.children[i].node;
            let size = page.frame_content_rect(node).map(|r| (r.w.max(0.0), r.h.max(0.0)));
            let explicit_lazy = page.frames.children[i].needs_load() && self.scripting && !page.frame_scripts_disabled
                && frame_has_lazy_loading(&page.doc, node);
            let lazy = explicit_lazy || self.auto_lazy_frame(page, i, node);
            let waits_for_parser = explicit_lazy && page.frames.children[i].lazy_navigation.is_none()
                && page.frames.parser_frontier.as_ref().is_some_and(|frontier| {
                    node > frontier.next_script && node < frontier.original_nodes
                        && !changed_src.contains(&node) && !repeated_srcdoc.contains(&node)
                });
            let defer = lazy && (waits_for_parser || !page.lazy_frame_near_viewport(node));
            let referrer_source = page.location_url();
            let activation = page.user_activation_active();
            let sandbox = self.frame_sandbox(page, node);
            let frame = &page.frames.children[i];
            let preflight = if frame.needs_load() && !defer {
                let target = match &frame.source {
                    FrameSource::Url(url) => Some(url),
                    _ => None,
                };
                Some(self.frame_preflight(page, node, sandbox, target))
            } else { None };
            let dark = self.frame_prefers_dark(page, node, page.frames.children[i].popup);
            let c = &mut page.frames.children[i];
            if c.pending.is_none() && !c.stale && c.remote_policy_tightened(sandbox) {
                // Revoke the old renderer without replaying its request.
                c.sandbox = sandbox;
                c.block_navigation(self);
                continue;
            }
            let hidden = !c.popup && (page.frame_hidden || size.is_none());
            if let Some(s) = size.filter(|s| (s.0 - c.size.0).abs() > 0.01 || (s.1 - c.size.1).abs() > 0.01) {
                c.size = s;
                c.dirty = true;
            }
            if let Some(p) = c.page.as_mut() {
                let viewport = Viewport { width: c.size.0.max(1.0), height: c.size.1.max(1.0) };
                let visibility_changed = p.frame_hidden != hidden;
                let resized = size.is_some() && p.viewport != viewport;
                if p.script.dom_dirty || p.incr.fonts_changed(&p.fonts) || resized || visibility_changed || p.incr.dpr_differs(self.device_pixel_ratio) || p.prefers_dark != dark {
                    p.script.dom_dirty = false;
                    if resized {
                        p.note_viewport_change();
                        p.viewport = viewport;
                    }
                    p.set_prefers_dark(dark);
                    p.frame_hidden = hidden;
                    self.restyle(p);
                    if visibility_changed && !hidden && self.sync_images(p) {
                        self.relayout_only(p);
                    }
                    c.dirty = true;
                }
            }
            if let Some(refresh) = c.take_mutated_meta_refresh(self.scripting) {
                // Process a child document's refresh before revealing its
                // deferred source. An owner that replaced src in this sync
                // already supplied the navigation for this browsing context.
                if !changed_src.contains(&node) && !repeated_srcdoc.contains(&node) {
                    self.preserve_replaced_frame_source(page, i);
                    self.navigate_frame_request(page, node, refresh.request);
                    continue;
                }
            }
            if c.needs_load() {
                c.lazy_load |= lazy;
                let referrer_policy = page.doc.attr(node, "referrerpolicy").and_then(ReferrerPolicy::parse).unwrap_or(page.referrer_policy);
                if waits_for_parser {
                    first_waiting = Some(first_waiting.map_or(node, |first| first.min(node)));
                } else if lazy && c.lazy_navigation.is_none() {
                    c.lazy_navigation = Some(LazyFrameNavigation {
                        src: page.doc.attr(node, "src").map(str::to_owned),
                        base: lazy_base.as_ref().unwrap_or(&base).clone(),
                        referrer_policy,
                    });
                }
                if defer {
                    c.stale = true;
                    if !c.has_document() {
                        self.create_blank_frame(page, node);
                    }
                    continue;
                }
                c.stale = false;
                let app = match &c.source { FrameSource::Url(url) if self.app_links && url.leaves_browser() => Some(url.clone()), _ => None };
                if let Some(url) = app {
                    let request = Request::get(url).with_referer(referrer_source).from_client(page.client())
                        .with_referrer_policy(referrer_policy).with_user_activation(activation);
                    if !page.frames.children[i].has_document() { self.create_blank_frame(page, node); }
                    self.ask_for_app(page, node, request);
                    continue;
                }
                let Some((sandbox, policy, allowed)) = preflight else { continue };
                c.sandbox = sandbox;
                c.requested_policy = policy;
                let local = match &c.source { FrameSource::Url(url) if url.scheme == "file" => Some(url.clone()), _ => None };
                let allowed = allowed && !local.is_some_and(|url| page.refuses_local(&url));
                let loading = loading_sandbox(page, node, page.frames.children[i].popup);
                let (page_url_for_blank, page_source) = (page.url.clone(), page.navigation_source_url());
                let requester = origin_of(page);
                let mut loader = base_loader.clone();
                loader.frame_network_policy(page, node, page.frames.children[i].popup);
                let c = &mut page.frames.children[i];
                if !allowed {
                    let target = match &c.source { FrameSource::Url(url) => Some(url.clone()), _ => None };
                    c.block_navigation(self);
                    if let Some(url) = target { page.warn_blocked_frame(node, &url); }
                    continue;
                }
                let vp = Viewport { width: c.size.0.max(1.0), height: c.size.1.max(1.0) };
                // A sandboxed iframe without allow-scripts runs no scripts.
                if frame_scripts_disabled(page.frame_scripts_disabled, &page.doc, node) {
                    loader.load_scripts = false;
                }
                loader.sandbox = loading;
                let dest = frame_destination(&page.doc, node, self.frame_isolation.is_some());
                let worker_allowed = frame_service_worker_allowed(page.frame_origin_sandboxed, &page.doc, node)
                    && (self.frame_isolation.is_none() || loader.load_scripts);
                match c.source.clone() {
                    FrameSource::Blank => {
                        refuse_files_if_opaque(&mut loader);
                        let url = Url::parse("about:blank").expect("about:blank");
                        let fallback_base = c.lazy_navigation.as_ref().map(|nav| &nav.base).unwrap_or(&base).clone();
                        let referrer = blank_referrer(page_url_for_blank.clone(), &page_source, loader.sandbox.opaque_origin);
                        c.start_load(self, move |_| {
                            let blank = "<!doctype html><html><head></head><body></body></html>";
                            let mut loaded = loader.load_srcdoc(blank, url, fallback_base, vp);
                            loaded.referrer = referrer;
                            FrameFetch::document(loaded_frame_document(Ok(Loaded::Page(loaded))))
                        });
                    }
                    FrameSource::Srcdoc(html) => {
                        refuse_files_if_opaque(&mut loader);
                        let url = Url::parse("about:srcdoc").unwrap_or_else(|| page.url.clone());
                        let base = c.lazy_navigation.as_ref().map(|nav| &nav.base).unwrap_or(&base).clone();
                        let referrer = srcdoc_referrer(&page_source, c.lazy_navigation.as_ref().map_or(referrer_policy, |nav| nav.referrer_policy));
                        c.start_load(self, move |engine| {
                            FrameFetch::document(fetch_frame_document(engine.loader.fetcher.signal.as_ref(), move || {
                                let mut loaded = loader.load_srcdoc(&html, url, base, vp);
                                loaded.referrer = referrer;
                                Ok(Loaded::Page(loaded))
                            }))
                        });
                    }
                    FrameSource::Url(url) if url.scheme == "blob" => {
                        // Object URLs live in the creating realm's blob URL
                        // store (this page's or an ancestor's).
                        let key = url.to_string();
                        // Only for a container of the creator's origin, which
                        // the new document then has, opaque or not.
                        let mut resp = page.script.host.as_ref().and_then(|h| h.blob_url_response(&key, &requester));
                        if resp.is_none() {
                            for a in crate::frames::ancestors() {
                                // SAFETY: ancestor pages outlive this call (see AncestorGuard).
                                let a = unsafe { &*a };
                                resp = a.script.host.as_ref().and_then(|h| h.blob_url_response(&key, &requester));
                                if resp.is_some() {
                                    break;
                                }
                            }
                        }
                        // Same-origin with its creator, as the target is.
                        let referrer = rabbithole_net::cors::referrer_for(&page_source, &page_source, referrer_policy).unwrap_or_default();
                        c.start_load(self, move |_| {
                            FrameFetch::document(loaded_frame_document(match resp {
                                Some(r) => Ok(Loaded::Page({
                                    let mut loaded = loader.load_response(r, vp);
                                    loaded.referrer = referrer;
                                    loaded
                                })),
                                None => Err("blob URL not found".to_string()),
                            }))
                        });
                    }
                    FrameSource::Url(url) => {
                        let policy = c.lazy_navigation.as_ref().map_or(referrer_policy, |nav| nav.referrer_policy);
                        let req = base_loader.claim(Request::get(url).with_dest(dest).with_referer(referrer_source.clone()).with_referrer_policy(policy).with_user_activation(activation));
                        loader.embedded_in = ancestors.clone();
                        c.start_load(self, move |engine| engine.fetch_frame_request(req, loader, vp, worker_allowed));
                    }
                }
            }
        }
        if first_waiting.is_none() {
            page.frames.parser_frontier = None;
        } else if let Some(frontier) = page.frames.parser_frontier.as_mut() {
            frontier.first_waiting = first_waiting;
        }
        self.paint_frames(page);
    }

    /// Automatic lazy start for a frame without a `loading` attribute. The
    /// decision is taken once, at the first sync with a layout: a frame
    /// stays eager unless it is a cross-origin http(s) document in a real,
    /// visible, scrolling box (not `display: none`, not a tiny, transparent,
    /// fixed or off-document tracker or bridge frame) that is farther than
    /// the lazy margin from the viewport, and nothing observes its load. A
    /// deferred frame follows the explicit `loading=lazy` machinery (it
    /// starts when it comes near) and is promoted when a load handler or
    /// listener appears.
    fn auto_lazy_frame(&self, page: &mut Page, i: usize, node: NodeId) -> bool {
        let c = &page.frames.children[i];
        if let Some(decided) = c.auto_lazy {
            if !(decided && c.needs_load()) { return false; }
            if self.frame_load_observed(page, node) {
                page.frames.children[i].auto_lazy = Some(false);
                return false;
            }
            return true;
        }
        if !self.auto_lazy_frames || !c.needs_load() || c.stale || !c.initial_document || c.lazy_navigation.is_some() {
            return false;
        }
        let decided = self.auto_lazy_candidate(page, i, node);
        page.frames.children[i].auto_lazy = Some(decided);
        decided
    }

    fn auto_lazy_candidate(&self, page: &mut Page, i: usize, node: NodeId) -> bool {
        let c = &page.frames.children[i];
        if !self.scripting || page.frame_scripts_disabled || page.frame_hidden || c.script_only { return false; }
        if !page.doc.is_element(node, "iframe") || page.doc.attr(node, "loading").is_some() { return false; }
        let FrameSource::Url(url) = &c.source else { return false };
        if !url.is_http() || url.origin() == page.url.origin() { return false; }
        // A frame past the parser's blocking script has no final position yet.
        if page.frames.parser_frontier.as_ref().is_some_and(|f| node > f.next_script && node < f.original_nodes) {
            return false;
        }
        let Some(rect) = page.frame_content_rect(node) else { return false };
        if !(rect.w > AUTO_LAZY_MIN_SIZE && rect.h > AUTO_LAZY_MIN_SIZE) { return false; }
        // Plumbing frames hide on purpose: off the document's top or left
        // edge, invisible, transparent, fixed or sticky.
        if rect.right() <= 0.0 || rect.bottom() <= 0.0 { return false; }
        let mut at = Some(node);
        while let Some(n) = at {
            if let Some(style) = page.styles.get(n) {
                if style.opacity <= 0.0 || (n == node && style.visibility != rabbithole_style::Visibility::Visible)
                    || matches!(style.position, rabbithole_style::Position::Fixed | rabbithole_style::Position::Sticky) {
                    return false;
                }
            }
            at = page.doc.flat_parent(n);
        }
        if self.frame_load_observed(page, node) { return false; }
        !page.lazy_frame_near_viewport(node)
    }

    /// The page waits for this frame's load event, or reacts to it: an
    /// `onload` attribute, handler property or any listener on the element.
    fn frame_load_observed(&self, page: &mut Page, node: NodeId) -> bool {
        if page.doc.attr(node, "onload").is_some() { return true; }
        let Some(mut host) = page.script.host.take() else { return false };
        let observed = host.element_has_any_listener(node) || {
            let mut env = EngineEnv { engine: self, page };
            host.has_event_handler(&mut env, node, "load")
        };
        page.script.host = Some(host);
        observed
    }

    /// A message to a frame that has not started because of an automatic
    /// lazy start, or that is starting because of one: start it now and hold
    /// every message, in order, until its document has loaded (an eager frame
    /// would have been listening by then). Returns whether the message was taken.
    pub(crate) fn hold_for_deferred_frame(&self, page: &mut Page, m: &FrameMessage) -> bool {
        if m.remote { return false; }
        if let Some(i) = page.frames.children.iter().position(|c| c.id == m.to) {
            let c = &mut page.frames.children[i];
            let deferred = c.auto_lazy == Some(true) && c.pending.is_none() && c.needs_load();
            // A frame that was deferred and started because it came near has no
            // listening document yet (the browser holds messages for the other
            // frames until they commit).
            let loading = c.auto_lazy == Some(true) && (c.pending.is_some() || c.remote_loading());
            if !deferred && !loading && !c.holding { return false; }
            c.holding = true;
            let held: usize = c.held.iter().map(|h| h.data.len()).sum();
            if held + m.data.len() <= 2 * MAX_REMOTE_MESSAGE && c.held.len() < MAX_HELD_MESSAGES { c.held.push(m.clone()); }
            if deferred {
                // From now on the frame is eager.
                c.auto_lazy = Some(false);
                c.lazy_load = false;
                self.sync_frames(page);
            }
            return true;
        }
        for i in 0..page.frames.children.len() {
            if page.frames.children[i].page.is_none() { continue; }
            if self.with_child(page, i, |child| self.hold_for_deferred_frame(child, m)) == Some(true) {
                return true;
            }
        }
        false
    }

    /// A load handler or listener added after the first sync promotes a
    /// deferred automatic-lazy frame (checked at most every 200 ms).
    fn promote_observed_frames(&self, page: &mut Page) {
        let deferred: Vec<(usize, NodeId)> = page.frames.children.iter().enumerate()
            .filter(|(_, c)| c.auto_lazy == Some(true) && c.pending.is_none() && c.needs_load())
            .map(|(i, c)| (i, c.node)).collect();
        if deferred.is_empty() { return; }
        let now = std::time::Instant::now();
        if page.frames.observe_checked.is_some_and(|at| now.duration_since(at) < std::time::Duration::from_millis(200)) { return; }
        page.frames.observe_checked = Some(now);
        let mut promoted = false;
        for (i, node) in deferred {
            if self.frame_load_observed(page, node) {
                page.frames.children[i].auto_lazy = Some(false);
                promoted = true;
            }
        }
        if promoted { self.sync_frames(page); }
    }

    /// Queue the messages held for frame `i` now that it has a document.
    fn release_held_messages(&self, page: &mut Page, i: usize) {
        let c = &mut page.frames.children[i];
        if c.page.is_none() && c.remote.is_none() { return; }
        c.holding = false;
        if c.held.is_empty() { return; }
        let held = std::mem::take(&mut c.held);
        self.frames.borrow_mut().outbox.extend(held);
        set_mail_pending();
    }

    /// Give a connected `<iframe>` without a browsing context its initial
    /// `about:blank` document now (scripts can use `contentDocument` /
    /// `contentWindow` right after inserting it). A `src` still loads on
    /// the next sync.
    pub(crate) fn create_blank_frame(&self, page: &mut Page, node: NodeId) -> Option<u64> {
        self.create_blank_frame_as(page, node, None)
    }

    /// Open an auxiliary browsing context (a popup) held by `page`: a blank
    /// frame whose owner is a detached iframe element named `name`.
    pub(crate) fn create_aux_frame(&self, page: &mut Page, name: &str, opener: Option<u64>, geometry: &rabbithole_script::PopupGeometry) -> Option<u64> {
        let node = page.doc.create_element("iframe", vec![("name".to_string(), name.to_string())]);
        let size = (geometry.width.map_or(page.viewport.width, |w| w as f32), geometry.height.map_or(page.viewport.height, |h| h as f32));
        let id = self.create_blank_frame_as(page, node, Some(size))?;
        // A window with an opener starts with a copy of the opener's area for
        // its origin; one without starts empty.
        let copy = match (opener, storage_origin(page)) {
            (Some(_), Some(origin)) => self.session_storage_of(page.frame_id).lock().unwrap().copy_origin(&origin),
            _ => self.session_storage.lock().unwrap().empty_session(),
        };
        let mut reg = self.frames.borrow_mut();
        reg.aux_sessions.insert(id, std::sync::Arc::new(std::sync::Mutex::new(copy)));
        let entry = reg.entries.entry(id).or_default();
        entry.aux = true;
        entry.opener = opener;
        entry.popup_window = geometry.popup;
        entry.screen = (geometry.left.unwrap_or(0), geometry.top.unwrap_or(0));
        Some(id)
    }

    /// The `sessionStorage` of the top-level context that frame `id` is in.
    pub(crate) fn session_storage_of(&self, id: u64) -> std::sync::Arc<std::sync::Mutex<crate::LocalStorage>> {
        let frames = self.frames.borrow();
        frames.aux_top(id).and_then(|aux| frames.aux_sessions.get(&aux)).unwrap_or(&self.session_storage).clone()
    }

    fn create_blank_frame_as(&self, page: &mut Page, node: NodeId, popup_size: Option<(f32, f32)>) -> Option<u64> {
        let popup = popup_size.is_some();
        if !self.frame_page_is_active(page) {
            return None;
        }
        self.retire_detached_frames(page);
        let existing = page.frames.children.iter().position(|c| c.node == node);
        if let Some(frame) = existing.map(|i| &page.frames.children[i]).filter(|frame| frame.has_document()) {
            return Some(frame.id);
        }
        if existing.is_none() && (!matches!(page.doc.tag(node), Some("iframe" | "frame")) || !(popup || page.doc.is_connected(node)) || self.frame_depth_limit(page) || page.frames.children.len() >= MAX_FRAMES_PER_PAGE) {
            return None;
        }
        let id = existing.map(|i| page.frames.children[i].id).unwrap_or_else(new_frame_id);
        let rect = page.frame_content_rect(node);
        let size = if let Some(size) = popup_size { size } else { rect.map(|r| (r.w, r.h)).unwrap_or_else(|| attr_size(&page.doc, node)) };
        let vp = Viewport { width: size.0.max(1.0), height: size.1.max(1.0) };
        let fallback_base = frame_document_base(page);
        let blank = Url::parse("about:blank").expect("about:blank");
        let mut loader = self.loader.for_files_of(page);
        loader.sandbox = loading_sandbox(page, node, popup);
        loader.frame_network_policy(page, node, popup);
        let mut loaded = loader.load_srcdoc("<!doctype html><html><head></head><body></body></html>", blank, fallback_base.clone(), vp);
        loaded.referrer = blank_referrer(page.url.clone(), &page.navigation_source_url(), loader.sandbox.opaque_origin);
        let name = page.doc.attr(node, "name").map(|s| s.to_string());
        let name_given = name.clone().unwrap_or_default();
        let scripts_disabled = frame_scripts_disabled(page.frame_scripts_disabled, &page.doc, node);
        let escapes = popup_escapes_sandbox(page, popup);
        let origin_sandboxed = !escapes && DocumentSandbox::for_frame(page, node).opaque_origin;
        let hidden = !popup && (page.frame_hidden || rect.is_none());
        let ancestor_origins = if popup { Vec::new() } else { ancestor_origins_of(page) };
        self.frame_context.replace(Some(FrameContext { id, depth: page.frame_depth + 1, name, margins: if popup { Default::default() } else { rabbithole_dom::FrameMargins::of(&page.doc, node) }, origin: frame_document_origin(page, node, id, true, origin_sandboxed), file_origin: page.file_origin, scripts_disabled, forms_disabled: !escapes && (self.frame_sandbox(page, node).forms_disabled || frame_forms_disabled(page, node)), origin_sandboxed, sandboxed: !escapes && DocumentSandbox::for_frame(page, node).sandboxed, sandbox_flags: if escapes { 0 } else { DocumentSandbox::for_frame(page, node).flags }, hidden, dark: self.frame_prefers_dark(page, node, popup), ancestor_origins, inherited_policy: self.inherited_policy(page), inherited_csp: inherited_csp_of(page), overlay_host: page.overlay_host_for_frames().filter(|_| !popup) }));
        let mut child = self.build_page_unscripted(loaded, vp);
        self.frame_context.replace(None);
        // Keep the initial document available synchronously and queue its
        // load. The no-src insertion steps can deliver it synchronously;
        // document.open() replaces it with the new parser's load instead.
        let deferred_initial_load = frame_source(&page.doc, node, &fallback_base, false) != FrameSource::Blank;
        if !deferred_initial_load {
            // This document is what its `src` asks for (`about:blank`): only
            // a later change of the attribute loads another one.
            page.doc.pending_iframe_src.remove(&node);
        }
        child.script.frame_initial_load_pending = !deferred_initial_load && !popup;
        {
            let mut reg = self.frames.borrow_mut();
            let e = reg.entries.entry(id).or_default();
            e.parent = Some(page.frame_id);
            e.owner = Some(node);
            e.url = child.url.to_string();
            e.name = page.doc.attr(node, "name").map(|s| s.to_string());
            let parent = reg.entries.entry(page.frame_id).or_default();
            if !parent.children.contains(&id) {
                parent.children.push(id);
            }
        }
        self.publish_frame_proxy_document(&mut child);
        if let Some(i) = existing {
            // Its document is still loading: show about:blank meanwhile.
            page.frames.children[i].page = Some(Box::new(child));
            page.frames.children[i].initial_document = true;
            page.frames.children[i].deferred_initial_load = deferred_initial_load;
            page.frames.children[i].dirty = true;
            return Some(id);
        }
        // Source Blank: a `src` attribute shows up as a change on the next
        // sync and starts the real load.
        page.frames.children.push(ChildFrame { node, id, source: FrameSource::Blank, page: Some(Box::new(child)), remote: None, sandbox: Default::default(), requested_policy: Vec::new(), name_given: Some(name_given), name_kept: None, pending: None, replaced_load: false, stale: false, initial_document: true, deferred_initial_load, lazy_load: false, lazy_navigation: None, auto_lazy: None, held: Vec::new(), holding: false, size, script_only: false, dirty: true, unpainted: false, backdrop: Backdrop::WHITE, image: None, canvas: None, marks: Vec::new(), plane: None, implied_fullscreen: false, popup });
        if !popup {
            page.doc.track_frame_owner(node);
        }
        Some(id)
    }

    /// Restyle frame documents changed by this page's scripts (same-origin
    /// `contentDocument` access) and repaint them. Returns true when any
    /// frame changed.
    pub(crate) fn sync_dirty_frames(&self, page: &mut Page) -> bool {
        let mut any = false;
        for i in 0..page.frames.children.len() {
            let c = &mut page.frames.children[i];
            let Some(p) = c.page.as_mut() else { continue };
            self.sync_page_focus(p);
            let mut changed = self.sync_dirty_frames(p);
            if p.script.dom_dirty {
                p.script.dom_dirty = false;
                self.restyle(p);
                changed = true;
            }
            // A selection changed by a script of another realm.
            if self.sync_selection(p) {
                changed = true;
            }
            c.dirty |= changed;
            // A foreign native may already have updated the frame's scroll
            // or layout. Its cached image still needs to be repainted.
            any |= c.dirty && !c.script_only;
            if let Some(refresh) = c.take_mutated_meta_refresh(self.scripting) {
                let node = c.node;
                if !page.doc.pending_iframe_src.contains(&node) && !page.doc.pending_srcdoc.contains(&node) {
                    self.preserve_replaced_frame_source(page, i);
                    self.navigate_frame_request(page, node, refresh.request);
                }
            }
        }
        if any {
            self.paint_frames(page);
        }
        any
    }

    /// Note the child frames that changed since they were last painted
    /// and bring their layout up to date. Their rasters are made when the
    /// page is presented
    /// ([`Engine::present`]), not on every script task or tick; a frame
    /// that has never been painted is painted now (its raster is what
    /// layout sees as the iframe's image). Returns true when any frame
    /// changed (the embedder should present a new frame).
    pub(crate) fn paint_frames(&self, page: &mut Page) -> bool {
        let mut any = false;
        let mut first = false;
        for c in page.frames.children.iter_mut() {
            if !c.dirty {
                continue;
            }
            if c.script_only || c.popup {
                c.dirty = false;
                continue;
            }
            let Some(child) = c.page.as_mut() else { continue };
            // Layout and the display list stay as current as the parent's
            // (only rasterizing waits).
            self.flush_display_list(child);
            c.dirty = false;
            c.unpainted = true;
            any = true;
            first |= c.image.is_none();
        }
        if first {
            self.raster_frames(page, true);
        }
        any
    }

    /// Bring the rasters of the child frames up to date, for a view
    /// transition capture: they are otherwise repainted only when presented.
    pub(crate) fn vt_sync_frames(&self, page: &mut Page) {
        if page.frames.children.is_empty() {
            return;
        }
        self.flush_layout(page);
        for c in page.frames.children.iter_mut() {
            let Some(child) = c.page.as_mut().filter(|_| !c.script_only && !c.popup) else { continue };
            self.vt_sync_frames(child);
            self.flush_display_list(child);
            c.dirty = false;
            c.unpainted = true;
        }
        self.raster_frames(page, false);
    }

    /// Repaint the unpainted child frames (only those without a raster
    /// yet when `only_new`) into their images and install them in the
    /// parent's layout and display list (no relayout needed: the raster's
    /// natural size is what the box was sized from).
    pub(crate) fn raster_frames(&self, page: &mut Page, only_new: bool) {
        let mut need_display_list = false;
        let writing = self.frame_caret.and_then(|_| self.keyboard_frame(page));
        for i in 0..page.frames.children.len() {
            let c = &mut page.frames.children[i];
            if c.script_only || c.popup {
                continue;
            }
            let changed = c.unpainted || c.page.as_ref().is_some_and(|p| frames_unpainted(p));
            if !changed || (only_new && c.image.is_some()) {
                continue;
            }
            // Far from the area being painted: keep the last raster (the
            // frame stays unpainted and is rasterized once it comes near).
            if let (Some(area), true) = (page.incr.present_area, c.image.is_some()) {
                if !page.layout.near_scrollports(&page.doc, c.node, area, 0.0, page.page_scroll) {
                    continue;
                }
            }
            let Some(child) = c.page.as_mut() else { continue };
            c.unpainted = false;
            page.incr.frame_rasters += 1;
            let natural = attr_size(&page.doc, c.node);
            let natural = (natural.0.round() as u32, natural.1.round() as u32);
            // (What the document paints now decides, not what it last did.)
            self.flush_display_list(child);
            let list = (!page.incr.clear_frames_only).then_some(&page.display_list);
            let backdrop = Backdrop::of(page.styles.get(c.node), child, c.image.as_ref(), list, self.device_pixel_ratio);
            if std::mem::replace(&mut c.backdrop, backdrop) != backdrop { c.canvas = None; }
            let marks = if writing == Some(c.node) { self.marks_on_frame(child, c.size) } else { Vec::new() };
            let raster = self.render_frame_damage(child, c.size, &mut c.canvas, c.image.as_deref(), natural, backdrop, (&c.marks, &marks));
            c.marks = marks;
            page.incr.frame_raster_px += std::mem::take(&mut child.incr.own_raster_px);
            if raster.is_some() && backdrop == Backdrop::Clear { page.incr.clear_frame_rasters += 1; }
            // A new video picture in the frame is a video update of this
            // page too (paint statistics, video-only damage).
            if std::mem::take(&mut child.incr.video_frame_pending) {
                page.incr.video_frame_pending = true;
            }
            // Nothing changed since the last raster.
            let Some(raster) = raster else { continue };
            let mut raster = raster.with_natural_size(natural.0, natural.1);
            raster.frame_raster = true;
            let img = Arc::new(raster);
            let old = c.image.replace(img.clone());
            let node = c.node;
            page.invalidate_video_foreground();
            // The box is patched below: the same natural size needs no
            // relayout.
            if let Some(old) = page.images.insert(node, img.clone()).filter(|o| (o.natural_width, o.natural_height) == (img.natural_width, img.natural_height)) {
                page.incr.image_replaced(node, &old, &img);
            }
            match find_box_mut(&mut page.layout.root, node) {
                Some(b) => {
                    let had = b.image.is_some();
                    b.image = Some(img.clone());
                    let mut patched = false;
                    // Patch the painted item in place only when the raster
                    // keeps its pixel size (its source rectangle is in raster
                    // pixels); a resized frame needs a new display list.
                    if let Some(old) = old.as_ref().filter(|o| o.width == img.width && o.height == img.height) {
                        let first = page.display_list.items.iter().position(|it| {
                            matches!(it, rabbithole_layout::DisplayItem::Image { image, .. } if Arc::ptr_eq(image, old))
                        });
                        if let Some(first) = first {
                            // The cached canvas still contains the old image.
                            // Save it before patching, once per painted list.
                            page.incr.display_list_will_change(&page.display_list);
                            for it in &mut page.display_list.items[first..] {
                                if let rabbithole_layout::DisplayItem::Image { image, .. } = it {
                                    if Arc::ptr_eq(image, old) {
                                        *image = img.clone();
                                        patched = true;
                                    }
                                }
                            }
                        }
                    }
                    if !had || !patched {
                        need_display_list = true;
                    }
                }
                None => {}
            }
        }
        if need_display_list {
            self.rebuild_display_list(page);
        }
    }

    /// [`Engine::render_frame`] into the frame's kept
    /// canvas, repainting only the regions whose display items changed
    /// since the last paint (the same pixels as a full repaint). `old`,
    /// the previous raster, gives the pixels outside those regions; None
    /// when nothing changed and `old` can stay. `marks`: those drawn on
    /// `old`, and those to draw now.
    #[allow(clippy::too_many_arguments)]
    fn render_frame_damage(&self, child: &mut Page, size: (f32, f32), kept: &mut Option<Canvas>, old: Option<&Image>, natural: (u32, u32), backdrop: Backdrop, marks: (&[FrameMark], &[FrameMark])) -> Option<Image> {
        if backdrop != Backdrop::Clear {
            return self.paint_frame_damage(child, size, kept, old, natural, backdrop, marks);
        }
        rabbithole_layout::painting_twice(|| self.paint_frame_damage(child, size, kept, old, natural, backdrop, marks))
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_frame_damage(&self, child: &mut Page, size: (f32, f32), kept: &mut Option<Canvas>, old: Option<&Image>, natural: (u32, u32), backdrop: Backdrop, marks: (&[FrameMark], &[FrameMark])) -> Option<Image> {
        let scale = self.device_pixel_ratio.max(1.0);
        let pw = (size.0 * scale).ceil().clamp(1.0, MAX_RASTER) as u32;
        let ph = (size.1 * scale).ceil().clamp(1.0, MAX_RASTER) as u32;
        let mut fresh = false;
        if kept.as_ref().is_none_or(|c| c.width != pw || c.height != ph) {
            *kept = Some(Canvas::new(pw, ph));
            child.incr.forget_canvas();
            fresh = true;
        }
        let canvas = kept.as_mut().expect("kept frame canvas");
        let (color, clear) = match backdrop {
            Backdrop::Solid(color) | Backdrop::Rimmed(color) => (color, false),
            Backdrop::Clear => (Color::WHITE, true),
        };
        let mut damage = self.render_damage_scaled_over(child, canvas, scale, color);
        // The canvas has no marks: where they change, or something under them does, their
        // places are taken from it and they are drawn again.
        let (before, marks) = marks;
        let redraw = before != marks || marks.iter().map(|m| m.rect()).any(|m| {
            let around = Rect::new(m.x - 1.0, m.y - 1.0, m.w + 2.0, m.h + 2.0);
            damage.iter().any(|d| !d.intersect(&around).is_empty())
        });
        if redraw {
            damage.extend(before.iter().chain(marks).map(|m| m.rect()));
        }
        child.incr.own_raster_px = damage.iter().map(|r| (r.w * r.h) as u64).sum();
        // The previous raster holds this canvas' pixels before the repaint.
        let old = old.filter(|o| !fresh && o.width == pw && o.height == ph && o.anim.is_none() && o.vector.is_none());
        // The canvas has no transparency: a frame that shows the page under it
        // is painted over black too, and the two give it.
        let mut black = (clear && !(old.is_some() && damage.is_empty())).then(|| self.frame_black.take().filter(|c| (c.width, c.height) == (pw, ph)).unwrap_or_else(|| Canvas::new(pw, ph)));
        if let Some(black) = &mut black {
            match old {
                Some(_) => self.repaint_regions(child, black, &damage, scale, Color::BLACK),
                None => self.render_scaled_over(child, black, child.page_scroll, scale, Color::BLACK),
            }
        }
        if let Backdrop::Rimmed(_) = backdrop {
            let renewed = damage_pixels(&damage, (pw, ph));
            let page: &Page = child;
            return self.frame_image(canvas, None, damage, old, natural, |rgba, whole| {
                let mut edges = rim((pw, ph)).to_vec();
                if !whole {
                    edges = edges.iter().flat_map(|e| renewed.iter().map(move |d| (d.0.max(e.0), d.1.max(e.1), d.2.min(e.2), d.3.min(e.3)))).filter(|r| r.0 < r.2 && r.1 < r.3).collect();
                }
                if !edges.is_empty() {
                    let mut white = Canvas::new(pw, ph);
                    let mut black = self.frame_black.take().filter(|c| (c.width, c.height) == (pw, ph)).unwrap_or_else(|| Canvas::new(pw, ph));
                    paint_clear_regions(page, &page.display_list, scale, &edges, [&mut white, &mut black], rgba);
                    self.frame_black.replace(Some(black));
                }
                if whole || redraw { draw_marks(marks, rgba, pw); }
            });
        }
        let image = self.frame_image(canvas, black.as_ref(), damage, old, natural, |rgba, whole| if whole || redraw { draw_marks(marks, rgba, pw); });
        if black.is_some() { self.frame_black.replace(black); }
        image
    }

    /// The picture of a frame from its canvas, and from the one over `black`
    /// when the page under it shows: `old` with the `damage` renewed. `finish`
    /// gets the pixels of a new one, and whether all of them are new.
    fn frame_image(&self, canvas: &Canvas, black: Option<&Canvas>, damage: Vec<Rect>, old: Option<&Image>, natural: (u32, u32), finish: impl FnOnce(&mut Vec<u8>, bool)) -> Option<Image> {
        let (pw, ph) = (canvas.width, canvas.height);
        let image = |mut rgba: Vec<u8>, all: bool| {
            finish(&mut rgba, all);
            Image::new(pw, ph, rgba)
        };
        let whole = || frame_pixels(canvas, black);
        let Some(old) = old else { return Some(image(whole(), true)) };
        if damage.is_empty() {
            return ((old.natural_width, old.natural_height) != natural).then(|| old.clone().with_natural_size(natural.0, natural.1));
        }
        let regions = damage_pixels(&damage, (pw, ph));
        let area: u64 = regions.iter().map(|&(x0, y0, x1, y1)| (x1 - x0) as u64 * (y1 - y0) as u64).sum();
        if area * 2 > pw as u64 * ph as u64 {
            return Some(match black {
                // (Only the damage is painted over black.)
                Some(black) if area < pw as u64 * ph as u64 => {
                    let mut rgba = old.rgba.as_ref().clone();
                    for region in regions { canvas.write_unmatted_region(black, &mut rgba, region); }
                    image(rgba, false)
                }
                _ => image(whole(), true),
            });
        }
        // The parent can still display the previous frame during a patch.
        let mut rgba = old.rgba.as_ref().clone();
        for (x0, y0, x1, y1) in regions {
            match black {
                Some(black) => canvas.write_unmatted_region(black, &mut rgba, (x0, y0, x1, y1)),
                None => canvas.write_rgba8_region(&mut rgba, x0, y0, x1, y1),
            }
        }
        Some(image(rgba, false))
    }

    /// Paint a child page's display list `list` at its scroll position
    /// into an image of the frame's size (device pixels).
    pub(crate) fn render_frame(&self, child: &Page, list: &rabbithole_layout::DisplayList, size: (f32, f32), backdrop: Backdrop) -> Image {
        let scale = self.device_pixel_ratio.max(1.0);
        let pw = (size.0 * scale).ceil().clamp(1.0, MAX_RASTER) as u32;
        let ph = (size.1 * scale).ceil().clamp(1.0, MAX_RASTER) as u32;
        Image::new(pw, ph, paint_frame(child, list, (pw, ph), scale, backdrop))
    }

    /// What the picture of the frame `c` is to be painted over, as `page`
    /// paints the last one now.
    fn backdrop_now(&self, page: &Page, c: &ChildFrame) -> Backdrop {
        let list = (!page.incr.clear_frames_only).then_some(&page.display_list);
        match &c.page {
            Some(child) if c.image.is_some() && !c.script_only && !c.popup => Backdrop::of(page.styles.get(c.node), child, c.image.as_ref(), list, self.device_pixel_ratio),
            _ => c.backdrop,
        }
    }

    /// The page can come to show another color under a frame while nothing
    /// changes in the frame: such frames are to be painted again.
    pub(crate) fn check_backdrops(&self, page: &mut Page) {
        for i in 0..page.frames.children.len() {
            let c = &page.frames.children[i];
            if !c.unpainted && self.backdrop_now(page, c) != c.backdrop {
                page.frames.children[i].unpainted = true;
            }
        }
    }

    /// The caret of a frame moves without a change of its document: such
    /// frames are to be painted again, at the place of the caret alone.
    pub(crate) fn check_frame_marks(&self, page: &mut Page) {
        if page.frames.children.is_empty() { return; }
        // (Without a color none is drawn, and those drawn before go.)
        let writing = self.frame_caret.and_then(|_| self.keyboard_frame(page));
        for c in &mut page.frames.children {
            if c.script_only || c.popup { continue; }
            let Some(child) = c.page.as_mut() else { continue };
            self.check_frame_marks(child);
            if c.unpainted || c.image.is_none() || (writing != Some(c.node) && c.marks.is_empty()) { continue; }
            let now = if writing == Some(c.node) { self.marks_on_frame(child, c.size) } else { Vec::new() };
            c.unpainted = now != c.marks;
        }
    }

    /// The caret and the line under the composed word of `child`, the frame
    /// that has the keyboard, in the pixels of its raster. A frame inside it
    /// draws its own.
    fn marks_on_frame(&self, child: &Page, size: (f32, f32)) -> Vec<FrameMark> {
        let Some(ink) = self.frame_caret else { return Vec::new() };
        let Some(marks) = self.own_field_marks(child) else { return Vec::new() };
        let scale = self.device_pixel_ratio.max(1.0);
        let (pw, ph) = ((size.0 * scale).ceil().clamp(1.0, MAX_RASTER), (size.1 * scale).ceil().clamp(1.0, MAX_RASTER));
        let place = |r: Rect, color: Color| {
            let (x, y) = (((r.x - child.page_scroll.0) * scale).round(), ((r.y - child.page_scroll.1) * scale).round());
            let (right, bottom) = (x + (r.w * scale).round().max(1.0), y + (r.h * scale).round().max(1.0));
            let area = (x.clamp(0.0, pw) as u32, y.clamp(0.0, ph) as u32, right.clamp(0.0, pw) as u32, bottom.clamp(0.0, ph) as u32);
            (area.0 < area.2 && area.1 < area.3).then_some(FrameMark { area, color })
        };
        let selected = marks.selected.iter().filter_map(|&r| place(r, SELECTED));
        selected.chain(marks.composed.iter().filter_map(|&r| place(r, marks.color))).chain(marks.caret.and_then(|r| place(r, ink))).collect()
    }

    /// (old, new) images of the frames of `page` changed since they were
    /// last rasterized, painted now from their current content.
    pub(crate) fn frame_swaps(&self, page: &Page) -> Vec<(Arc<Image>, Arc<Image>)> {
        let mut swaps = Vec::new();
        for c in &page.frames.children {
            let (Some(old), Some(child)) = (c.image.as_ref(), c.page.as_ref()) else { continue };
            let backdrop = self.backdrop_now(page, c);
            if backdrop == c.backdrop && !c.unpainted && !frames_unpainted(child) {
                continue;
            }
            let list = self.display_list_to_paint(child, None);
            let natural = attr_size(&page.doc, c.node);
            let img = self.render_frame(child, &list, c.size, backdrop).with_natural_size(natural.0.round() as u32, natural.1.round() as u32);
            swaps.push((old.clone(), Arc::new(img)));
        }
        swaps
    }

    /// Frame work for one tick: build arrived documents, tick children,
    /// route messages (top-level page only), repaint changed frames.
    pub(crate) fn tick_frames(&self, page: &mut Page) -> ScriptOutcome {
        let mut out = ScriptOutcome::default();
        if page.frames.children.is_empty() && page.frame_depth > 0 {
            return out;
        }
        self.promote_observed_frames(page);
        // Advance at most one navigation per tick. The old document can
        // post messages while leaving, and the root delivers them before
        // the next tick can install the new one.
        let mut advanced_navigation = false;
        // Scripts run while installing or ticking a frame can add or remove
        // frames: re-check the bound on every step.
        let mut i = 0;
        while let Some(frame) = page.frames.children.get(i) {
            let id = frame.id;
            if !advanced_navigation && self.advance_frame_navigation(page, i, &mut out) {
                advanced_navigation = true;
                let Some(index) = page.frames.index_after_callback(i, id) else { continue };
                i = index;
            }
            let now = self.start.elapsed().as_secs_f64() * 1000.0 + 0.5;
            let run = page.frames.children[i].page.as_ref().map(|child| child.next_script_due().map(|d| d <= now).unwrap_or(false) || !child.frames.children.is_empty()
                // Its Resource Timing records are delivered by its own tick.
                || (child.script.host.is_some() && !child.resource_timings.lock().unwrap().is_empty())).unwrap_or(false);
            if run {
                if let Some(o) = self.with_child(page, i, |child| self.tick(child)) {
                    let Some(index) = page.frames.index_after_callback(i, id) else { continue };
                    i = index;
                    let frame = &mut page.frames.children[i];
                    frame.dirty |= o.relayout;
                    let node = frame.node;
                    self.frame_side_effects(page, node, o, &mut out);
                    let Some(index) = page.frames.index_after_callback(i, id) else { continue };
                    i = index;
                }
            }
            // The frame's document finished loading again (document.open /
            // close): the iframe fires `load` in this document.
            let reloaded = page.frames.children.get_mut(i).and_then(|c| c.page.as_mut()).map(|p| {
                let initial = std::mem::take(&mut p.script.frame_initial_load_pending);
                std::mem::take(&mut p.script.frame_load_pending) || initial
            }).unwrap_or(false);
            if reloaded && page.script.host.is_some() {
                let node = page.frames.children[i].node;
                page.frames.children[i].dirty = true;
                self.deliver_resource_timings(page);
                let o = self.dispatch_event(page, node, "load", EventInit::simple(false, false));
                out.merge(o);
                out.relayout = true;
            }
            i += 1;
        }
        if page.frame_depth == 0 {
            self.route_frame_messages(page, &mut out);
        }
        // Frame console output shows in the page's console, tagged with
        // the frame's URL.
        for c in page.frames.children.iter_mut() {
            if let Some(child) = c.page.as_mut() {
                if !child.script.console.is_empty() {
                    let url = child.url.to_string();
                    let short: String = url.chars().take(80).collect();
                    for (level, msg) in std::mem::take(&mut child.script.console) {
                        page.script.console.push((level, format!("[frame {short}] {msg}")));
                    }
                }
            }
        }
        if self.paint_frames(page) {
            out.relayout = true;
        }
        out
    }

    fn advance_frame_navigation(&self, page: &mut Page, i: usize, out: &mut ScriptOutcome) -> bool {
        if page.holds_frame(&page.frames.children[i]) {
            return false;
        }
        let page_client = page.client();
        let frame = &mut page.frames.children[i];
        match frame.pending.as_mut() {
            Some(PendingFrameDocument::BeforeUnload(_)) => {
                let Some(PendingFrameDocument::BeforeUnload(load)) =
                    frame.pending.replace(PendingFrameDocument::DispatchingBeforeUnload)
                else {
                    unreachable!();
                };
                let id = frame.id;
                let node = frame.node;
                if let Some(outcome) = self.with_child(page, i, |old| {
                    self.dispatch_window_event(old, "beforeunload")
                }) {
                    // A location change by the leaving document itself
                    // cannot navigate the frame during its beforeunload.
                    out.new_windows.extend(outcome.new_windows);
                    out.dialogs.extend(outcome.dialogs);
                    out.relayout = true;
                }
                if let Some(frame) = page.frames.children.iter_mut().find(|f| f.id == id) {
                    if matches!(frame.pending, Some(PendingFrameDocument::DispatchingBeforeUnload)) {
                        let attached = frame.attached(&page.doc);
                        frame.pending = attached.then(|| PendingFrameDocument::fetching(load(self)));
                    }
                }
                true
            }
            Some(PendingFrameDocument::Fetching { response, since, next, look }) => {
                let now = std::time::Instant::now();
                *next = now + if now.saturating_duration_since(*since) < std::time::Duration::from_secs(1) { FRAME_POLL_YOUNG } else { FRAME_POLL };
                look.take(self.loader.fetcher.signal.as_ref());
                if matches!(response, FrameFetch::Remote(_)) {
                    let Some(PendingFrameDocument::Fetching { response: FrameFetch::Remote(request), .. }) = frame.pending.take() else { unreachable!() };
                    self.install_remote_frame(page, i, *request, false, out);
                    return true;
                }
                if let FrameFetch::ServiceWorker { navigation, loader, viewport } = response {
                    let result = match self.poll_service_worker_navigation(navigation) {
                        std::task::Poll::Ready(result) => result,
                        std::task::Poll::Pending => {
                            let remote = navigation.redirected().map(|(url, _)| url.clone())
                                .filter(|url| self.requires_remote_frame(url, loader.sandbox.opaque_origin) || url.leaves_browser());
                            if let Some(url) = remote {
                                page.script.console.extend(navigation.take_console());
                                // As when the browser stops at the redirect.
                                *response = FrameFetch::document(loaded_frame_document(Err(format!("{REMOTE_FRAME_REDIRECT}{url}"))));
                                look.again();
                            }
                            return false;
                        }
                    };
                    page.script.console.extend(navigation.take_console());
                    // (What comes next may be here already.)
                    look.again();
                    *response = match result {
                        Ok(controlled) => {
                            let rabbithole_script::ServiceWorkerNavigation { response, client } = controlled;
                            if let Some(timing) = &loader.fetcher.timing {
                                navigation.report_to(&response, timing);
                            }
                            if self.frame_isolation.is_some() && !response.url.is_http() {
                                FrameFetch::document(loaded_frame_document(Err("Unsupported frame response URL".into())))
                            } else if self.requires_remote_frame(&response.url, loader.sandbox.opaque_origin) {
                                FrameFetch::Remote(Box::new(Request::get(response.url).from_client(page_client.clone())))
                            } else {
                                let loader = loader.clone();
                                let viewport = *viewport;
                                let response = fetch_frame_document(self.loader.fetcher.signal.as_ref(), move || {
                                    let attachment = response.header("content-disposition").is_some_and(|value| value.trim_start().to_ascii_lowercase().starts_with("attachment"));
                                    if attachment || !crate::is_displayable(&response.content_type) {
                                        return Err("Service worker response cannot be displayed in a frame".into());
                                    }
                                    Ok(Loaded::Page(loader.load_response(response, viewport)))
                                });
                                FrameFetch::Document { response, client: Some(client) }
                            }
                        }
                        Err(error) => FrameFetch::document(loaded_frame_document(Err(error.to_string()))),
                    };
                    return false;
                }
                let FrameFetch::Document { response, client } = response else { unreachable!() };
                let result = match response.try_recv() {
                    Ok(result) => result,
                    Err(TryRecvError::Disconnected) => Err("load failed".to_string()),
                    Err(TryRecvError::Empty) => return false,
                };
                let client = client.take();
                frame.pending = None;
                self.install_frame(page, i, result, client, out);
                if i < page.frames.children.len() { self.release_held_messages(page, i); }
                true
            }
            _ => false,
        }
    }

    /// Report a `frame-ancestors` violation of the response at `url`, in the
    /// background: to the `Reporting-Endpoints` endpoint a `report-to`
    /// directive names (`application/reports+json`), else to the
    /// `report-uri` endpoints of the policy (`application/csp-report`).
    /// `referrer_policy` is the response's.
    fn send_frame_ancestors_report(&self, url: &Url, referrer_policy: rabbithole_net::ReferrerPolicy, violation: &rabbithole_net::csp::Violation, endpoints: &[String], group: Option<&str>, named: &[(String, String)], restrictions: rabbithole_net::local_network::Restrictions) {
        // CSP3 "strip URL for use in reports".
        let mut url = url.without_fragment();
        url.username.clear();
        url.password.clear();
        let status = if url.is_http() { 200 } else { 0 };
        let mut requests = Vec::new();
        if let Some(group) = group {
            let Some(target) = named.iter().find(|(name, _)| name == group).and_then(|(_, u)| Url::parse_absolute(u)).filter(Url::is_http) else { return };
            let payload = rabbithole_net::reporting::csp_violation_report_json(violation, &url.to_string(), &url.to_string(), "", status, &self.loader.fetcher.user_agent);
            let mut request = rabbithole_net::Request::post(target, rabbithole_net::Body { content_type: "application/reports+json".into(), data: payload.into_bytes() })
                .with_referer(url.clone())
                .with_referrer_policy(referrer_policy)
                .with_mode(rabbithole_net::RequestMode::Cors, rabbithole_net::CredentialsMode::SameOrigin);
            request.redirect = rabbithole_net::RedirectMode::Error;
            requests.push(request);
        } else {
            let body = rabbithole_net::csp::csp_report_body(violation, &url.to_string(), &url.to_string(), "", status);
            for endpoint in endpoints {
                let Some(target) = url.join(endpoint).filter(|u| u.is_http()) else { continue };
                requests.push(
                    rabbithole_net::Request::post(target, rabbithole_net::Body { content_type: "application/csp-report".into(), data: body.clone().into_bytes() })
                        .with_referer(url.clone())
                        .with_referrer_policy(referrer_policy)
                        .with_mode(rabbithole_net::RequestMode::NoCors, rabbithole_net::CredentialsMode::SameOrigin)
                        .refusing_redirects(),
                );
            }
        }
        for mut request in requests {
            request.dest = rabbithole_net::Destination::Empty;
            let mut fetcher = self.loader.fetcher.clone();
            fetcher.restrict_local_network(restrictions);
            // A report never writes to or reads from the filesystem.
            fetcher.local_files = rabbithole_net::LocalFiles::Refused;
            std::thread::spawn(move || {
                let _ = fetcher.request(&request);
            });
        }
    }

    /// A child document arrived: build it (running its scripts) and fire
    /// `load` on the iframe.
    fn install_frame(&self, page: &mut Page, i: usize, result: Result<Loaded, String>, client: Option<rabbithole_script::ServiceWorkerClient>, out: &mut ScriptOutcome) {
        // Downloading a response leaves the current document in place, and
        // so does one without content.
        // An initial download still needs the empty fallback below.
        // So does a form's navigation that a redirect ended.
        let refused = result.as_ref().err().and_then(|error| rabbithole_net::csp::RefusedForm::parse(error));
        if let Some(refused) = &refused {
            let id = page.frames.children[i].id;
            self.note_refused_form(page, refused);
            out.relayout = true;
            if page.frames.children.get(i).is_none_or(|frame| frame.id != id) { return; }
        }
        let frame = &page.frames.children[i];
        if (refused.is_some() || matches!(result, Ok(Loaded::Download(_) | Loaded::NoContent))) && !frame.initial_document && frame.page.is_some() {
            return;
        }
        // (Stopped at a redirect to another program.)
        let app = result.as_ref().err().filter(|_| self.app_links)
            .and_then(|error| error.strip_prefix("fetch failed: ").unwrap_or(error).strip_prefix(REMOTE_FRAME_REDIRECT))
            .and_then(Url::parse_absolute).filter(Url::leaves_browser);
        if let Some(url) = app {
            let node = frame.node;
            let request = Request::get(url).from_client(page.client()).with_user_activation(false);
            if !frame.has_document() { self.create_blank_frame(page, node); }
            self.ask_for_app(page, node, request);
            return;
        }
        if self.frame_isolation.is_some() {
            // Guard synthetic responses and explicit context installation too.
            let redirected = match &result {
                Err(error) => error.strip_prefix("fetch failed: ").unwrap_or(error)
                    .strip_prefix(REMOTE_FRAME_REDIRECT).and_then(Url::parse_absolute).filter(Url::is_http),
                Ok(Loaded::Page(p)) => Some(p.url.clone()),
                _ => None,
            };
            if let Some(target) = redirected.filter(|url| self.requires_remote_frame(url, frame.sandbox.opaque)) {
                self.install_remote_frame(page, i, Request::get(target), true, out);
                return;
            }
        }
        let (node, id, size) = {
            let c = &page.frames.children[i];
            (c.node, c.id, c.size)
        };
        let vp = Viewport { width: size.0.max(1.0), height: size.1.max(1.0) };
        let mut sandbox = page.frames.children[i].sandbox.with(self.frame_sandbox(page, node));
        let mut result = result;
        if let Ok(Loaded::Page(p)) = &result {
            sandbox.opaque |= !self.frame_target_supported(page, &p.url);
            sandbox.opaque |= self.frame_isolation.is_some() && p.sandbox.opaque_origin;
            if self.frame_isolation.is_some() && p.url.is_http()
                && !allows_frame_target(&page.frames.children[i].requested_policy, &origin_of(page), &p.url, true) {
                result = Err("Blocked by Content Security Policy".into());
            }
        }
        if sandbox.opaque { result = Err("Opaque frame blocked".into()); }
        // About:srcdoc only exists inside an iframe: a top-level context asked
        // for it shows an error page with an opaque origin.
        if page.frames.children[i].popup && matches!(&result, Ok(Loaded::Page(p)) if p.url.scheme == "about" && p.url.path == "srcdoc") {
            result = Err("about:srcdoc cannot load in a top-level context".into());
        }
        // An `<object>` whose document fails to load (or is an HTTP error)
        // keeps showing its fallback content (HTML §4.8.7).
        let script_only = page.frames.children[i].script_only;
        let popup = page.frames.children[i].popup;
        if page.doc.is_element(node, "object") && !matches!(&result, Ok(Loaded::Page(p)) if (200..300).contains(&p.status) || p.status == 0) {
            let broken = Arc::new(rabbithole_gfx::Image::broken());
            if self.frame_isolation.is_some() {
                self.discard_frame_document(page, i);
                // Show fallback until the object source actually changes.
                page.frames.children[i].image = Some(broken.clone());
                out.relayout = true;
            }
            if script_only {
                // The image load reports the object's success or failure.
                return;
            }
            page.images.insert(node, broken);
            page.incr.style_patched(node);
            return;
        }
        let client = client.filter(|_| matches!(&result, Ok(Loaded::Page(_))));
        let loaded = match result {
            Ok(Loaded::Page(p)) if !popup && p.url.is_http() && (!p.csp_headers.is_empty() || p.x_frame_options.is_some()) => {
                let ancestors = ancestor_origins_of(page);
                let (blocked, reports) = frame_response_blocked(&p.csp_headers, p.x_frame_options.as_deref(), &p.url, &ancestors);
                for (violation, endpoints, group) in &reports {
                    self.send_frame_ancestors_report(&p.url, p.referrer_policy.unwrap_or_default(), violation, endpoints, group.as_deref(), &p.reporting_endpoints, p.network_restrictions);
                }
                if blocked {
                    // An empty document with an opaque origin: the parent
                    // cannot reach it and none of the response's scripts run.
                    self.loader.load_html("<!doctype html><html><head></head><body></body></html>", Url::parse("data:text/html,").expect("data URL"), vp)
                } else {
                    p
                }
            }
            Ok(Loaded::Page(p)) => p,
            // A failed load shows an empty error document with an opaque
            // origin, which the embedder cannot reach (`contentDocument` is null).
            Err(_) => self.loader.load_html("<!doctype html><html><head></head><body></body></html>", Url::parse("data:text/html,").expect("data URL"), vp),
            // Downloads and responses without content show an empty frame.
            _ => self.loader.for_files_of(page).load_html("<!doctype html><html><head></head><body></body></html>", Url::parse("about:blank").expect("about:blank"), vp),
        };
        let about_or_javascript = matches!(loaded.url.scheme.as_str(), "about" | "javascript");
        // A blob: document also takes the creator's origin, which was
        // matched with its container's above.
        let takes_creator_origin = about_or_javascript || loaded.url.scheme == "blob";
        let name = if popup { self.frames.borrow().name(id) } else { page.next_frame_name(i) };
        let scripts_disabled = sandbox.scripts_disabled || frame_scripts_disabled(page.frame_scripts_disabled, &page.doc, node);
        let escapes = popup_escapes_sandbox(page, popup);
        let origin_sandboxed = !escapes && (sandbox.opaque || DocumentSandbox::for_frame(page, node).opaque_origin);
        let hidden = !popup && (page.frame_hidden || page.frame_content_rect(node).is_none());
        let ancestor_origins = if popup { Vec::new() } else { ancestor_origins_of(page) };
        let ctx = FrameContext { id, depth: page.frame_depth + 1, name, margins: if popup { Default::default() } else { rabbithole_dom::FrameMargins::of(&page.doc, node) }, origin: frame_document_origin(page, node, id, takes_creator_origin, origin_sandboxed), file_origin: takes_creator_origin && page.file_origin, scripts_disabled, forms_disabled: !escapes && (sandbox.forms_disabled || frame_forms_disabled(page, node)), origin_sandboxed, sandboxed: !escapes && DocumentSandbox::for_frame(page, node).sandboxed, sandbox_flags: if escapes { 0 } else { DocumentSandbox::for_frame(page, node).flags }, hidden, dark: self.frame_prefers_dark(page, node, popup), ancestor_origins, inherited_policy: if takes_creator_origin { self.inherited_policy(page) } else { None }, inherited_csp: inherited_csp_of(page), overlay_host: page.overlay_host_for_frames().filter(|_| !popup) };
        self.frame_context.replace(Some(ctx));
        let mut child = self.build_page_unscripted(loaded, vp);
        self.frame_context.replace(None);
        if child.url.is_blank_document()
            && child.base_url == child.url && child.doc.fallback_base.is_none() {
            child.inherit_about_base(frame_document_base(page));
        }
        // A mature response commits the document before its first parser
        // script. While that script calls back into its parent, lookups
        // reach this Page through DETACHED instead of the previous Page.
        let was_initial = page.frames.children[i].initial_document;
        self.leave_frame_fullscreen(page, i);
        if let Some(old) = page.frames.children[i].page.take() {
            let roots: Vec<u64> = old.frames.children.iter().map(|d| d.id).collect();
            let mut entries = Vec::new();
            let mut reg = self.frames.borrow_mut();
            for &descendant in &roots {
                entries.extend(reg.snapshot_tree(descendant));
                reg.remove_tree(descendant);
            }
            drop(reg);
            if let Some(host) = page.script.host.as_mut() {
                host.forget_frame_document(id);
            }
            if !was_initial {
                // The old document unloads once no script of this page runs.
                self.queue_leaving(page, old, entries, roots);
            }
        }
        {
            let mut registry = self.frames.borrow_mut();
            registry.reset_document_focus(id);
            if let Some(entry) = registry.entries.get_mut(&id) {
                entry.url = child.url.to_string();
            }
        }
        let observed_document = self.publish_frame_proxy_document(&mut child);
        {
            let _ancestor = AncestorGuard::push(page);
            let _detached = DetachedFrameGuard::push(&mut child);
            if let Some(client) = client.filter(|_| !origin_sandboxed) {
                self.bind_service_worker_navigation_client(&mut child, client);
            }
            self.finish_page_load(&mut child);
            if observed_document && self.shared_frame_agents && self.scripting && self.frame_page_is_active(&child) {
                // A scriptless document still needs the realm that an
                // already exposed WindowProxy will retain after removal.
                self.ensure_script_host(&mut child);
            }
        }
        let nav = child.script.pending_navigation.take();
        // Scripts can remove this container, or install a newer Page.
        // The committed document can only return to its own vacant slot.
        let Some(i) = page.frames.children.iter().position(|frame| frame.id == id) else { return };
        let frame = &mut page.frames.children[i];
        if frame.page.is_some() || !frame.attached(&page.doc) {
            return;
        }
        frame.initial_document = false;
        frame.deferred_initial_load = false;
        if frame.remote.take().is_some() && frame.image.take().is_some() {
            page.images.remove(&node);
            if let Some(b) = find_box_mut(&mut page.layout.root, node) { b.image = None; }
        }
        frame.page = Some(Box::new(child));
        page.frames.children[i].dirty = true;
        if let Some(nav) = nav {
            self.apply_frame_navigation(page, node, nav);
        }
        // Nested eager frames may still delay this document's window load.
        // (A script-only document's owner fires `load` for its image.)
        if !script_only && page.script.host.is_some() && !page.frames.children[i].page.as_ref().is_some_and(|p| p.script.waiting_for_load) {
            self.deliver_resource_timings(page);
            let o = self.dispatch_event(page, node, "load", EventInit::simple(false, false));
            out.merge(o);
        }
        out.relayout = true;
    }

    /// Apply a synthetic click's effects to the same context that handled it.
    pub(crate) fn frame_click_done(&self, page: &mut Page, node: NodeId, id: u64, mut o: ScriptOutcome, out: &mut ScriptOutcome) {
        if let Some(c) = page.frames.children.iter_mut().find(|frame| frame.id == id) {
            c.dirty = true;
        } else {
            o.navigation = None;
        }
        self.frame_side_effects(page, node, o, out);
        if self.paint_frames(page) {
            out.relayout = true;
        }
    }

    /// Apply what a child frame's scripts asked for: navigations load in
    /// the frame, new windows and dialogs go to the embedder.
    pub(crate) fn frame_side_effects(&self, page: &mut Page, node: NodeId, o: ScriptOutcome, out: &mut ScriptOutcome) {
        out.new_windows.extend(o.new_windows);
        out.dialogs.extend(o.dialogs);
        if let Some(nav) = o.navigation {
            self.apply_frame_navigation(page, node, nav);
        }
    }

    fn apply_frame_navigation(&self, page: &mut Page, node: NodeId, nav: PendingNavigation) {
        if nav.reload_srcdoc {
            self.reload_frame_srcdoc(page, node, nav.request.url);
        } else {
            self.navigate_frame_request(page, node, nav.request);
        }
    }

    fn navigate_frame_action(&self, page: &mut Page, node: NodeId, navigation: FrameNavigation) {
        match navigation {
            FrameNavigation::Navigate(url) => self.navigate_frame_node(page, node, url, None, false),
            FrameNavigation::ReloadSrcdoc(url) => self.reload_frame_srcdoc(page, node, url),
            FrameNavigation::Load(request) => self.navigate_frame_request(page, node, *request),
            FrameNavigation::NavigateFrom { url, referrer, referrer_policy, initiator, user_activation } => {
                let mut request = Request::get(url).with_referrer_policy(referrer_policy).with_user_activation(user_activation);
                if let Some(referrer) = referrer { request = request.with_referer(referrer); }
                let request = request.from_client(initiator);
                self.navigate_frame_request(page, node, request);
            }
        }
    }

    fn reload_frame_srcdoc(&self, page: &mut Page, node: NodeId, url: Url) {
        let scripts_disabled = frame_scripts_disabled(page.frame_scripts_disabled, &page.doc, node);
        let sandbox = self.frame_sandbox(page, node);
        let mut loader = self.loader.for_files_of(page);
        loader.sandbox = loading_sandbox(page, node, false);
        loader.frame_network_policy(page, node, false);
        refuse_files_if_opaque(&mut loader);
        loader.csp = Arc::new(inherited_policies_of(page));
        let Some(frame) = page.frame_mut(node) else { return };
        let Some(srcdoc) = frame.page.as_ref().and_then(|child| child.srcdoc.clone()) else { return };
        frame.sandbox = sandbox;
        frame.requested_policy.clear();
        if sandbox.opaque {
            frame.stale = false;
            frame.block_navigation(self);
            return;
        }
        loader.defer_scripts = false;
        loader.xml_documents = true;
        loader.load_scripts &= !scripts_disabled;
        let viewport = Viewport { width: frame.size.0.max(1.0), height: frame.size.1.max(1.0) };
        frame.stale = false;
        let referrer = frame.page.as_ref().map(|child| child.referrer.clone()).unwrap_or_default();
        // Parse the committed inline resource again. The owner could have
        // since changed its base or started a different attribute navigation.
        frame.start_load(self, move |engine| {
            FrameFetch::document(fetch_frame_document(engine.loader.fetcher.signal.as_ref(), move || {
                let mut loaded = loader.load_srcdoc(&srcdoc.html, url, srcdoc.fallback_base.clone(), viewport);
                loaded.referrer = referrer;
                Ok(Loaded::Page(loaded))
            }))
        });
    }

    /// Apply a navigation before frame synchronization can install the
    /// request it supersedes, or before a later `src` change overtakes it.
    pub(crate) fn replace_pending_frame_navigation(&self, page: &mut Page, id: u64, navigation: &FrameNavigation) -> bool {
        if matches!(navigation, FrameNavigation::Navigate(url) if url.scheme == "javascript") { return false; }
        let Some(i) = page.frames.children.iter().position(|c| c.id == id) else { return false };
        let c = &page.frames.children[i];
        let node = c.node;
        if c.pending.is_none() && !(c.lazy_load && c.stale) {
            let blank_lazy_frame = c.source == FrameSource::Blank && frame_has_lazy_loading(&page.doc, node);
            if !blank_lazy_frame {
                return false;
            }
        }
        self.preserve_replaced_frame_source(page, i);
        self.navigate_frame_action(page, node, navigation.clone());
        true
    }

    fn preserve_replaced_frame_source(&self, page: &mut Page, i: usize) {
        let c = &page.frames.children[i];
        let node = c.node;
        if c.lazy_load && c.stale && c.lazy_navigation.is_none() {
            // An explicit navigation can reach a placeholder while the
            // parser is still before its source. Preserve that source's
            // identity so a later base change cannot reinstate it.
            let base = frame_explicit_base(page).unwrap_or_else(|| {
                page.frames.lazy_history_base.as_deref().unwrap_or_else(|| frame_fallback_base(page)).clone()
            });
            let referrer_policy = page.doc.attr(node, "referrerpolicy").and_then(ReferrerPolicy::parse).unwrap_or(page.referrer_policy);
            page.frames.children[i].lazy_navigation = Some(LazyFrameNavigation {
                src: page.doc.attr(node, "src").map(str::to_owned), base, referrer_policy,
            });
        }
        page.frames.children[i].replaced_load = true;
    }

    /// Load `url` in the frame hosted by `node`; `pressed`: the user clicked for it.
    pub(crate) fn navigate_frame_node(&self, page: &mut Page, node: NodeId, url: Url, policy: Option<rabbithole_net::ReferrerPolicy>, pressed: bool) {
        let mut request = Request::get(url).with_user_activation(pressed);
        if let Some(child) = page.frames.get(node).and_then(|frame| frame.page.as_ref()) {
            request = request.with_referer(child.navigation_source_url()).from_client(child.client()).with_referrer_policy(policy.unwrap_or(child.referrer_policy));
        }
        self.navigate_frame_request(page, node, request);
    }

    fn navigate_frame_request(&self, page: &mut Page, node: NodeId, request: Request) {
        let url = &request.url;
        if url.scheme == "javascript" {
            return;
        }
        // A navigation to a fragment of the frame's current document (a
        // hash router setting `location = '#/'` while it loads) stays in
        // that document: no new fetch. If it was the initial blank
        // document, deliver the load delayed by the now canceled source.
        if let Some(i) = Self::child_index(page, node) {
            let c = &page.frames.children[i];
            let id = c.id;
            let same_document = url.fragment.is_some() && c.pending.is_none()
                && c.page.as_ref().is_some_and(|p| p.location_url().without_fragment() == url.without_fragment());
            if same_document {
                if let Some(Some(o)) = self.with_child(page, i, |child| self.navigate_fragment(child, url.clone(), true, false)) {
                    if let Some(c) = page.frames.children.iter_mut().find(|c| c.id == id) {
                        c.dirty |= o.relayout;
                        if c.lazy_load && c.stale {
                            c.stale = false;
                            if std::mem::take(&mut c.deferred_initial_load) {
                                if let Some(child) = c.page.as_mut() {
                                    child.script.frame_initial_load_pending = true;
                                }
                            }
                        }
                        if let Some(child) = c.page.as_ref() {
                            if let Some(entry) = self.frames.borrow_mut().entries.get_mut(&c.id) {
                                entry.url = child.location_url().to_string();
                            }
                        }
                    }
                    return;
                }
            }
        }
        // Keep the iframe's `src` as the author set it; the frame shows
        // the new document.
        self.load_frame_request(page, node, request);
    }

    /// Deliver queued `postMessage`s and frame navigations anywhere in the
    /// tree below (and including) the top-level `page`.
    /// Remove the closed auxiliary context `id` held below `page`.
    fn close_aux_in_tree(&self, page: &mut Page, id: u64) -> bool {
        if let Some(i) = page.frames.children.iter().position(|c| c.id == id && c.popup) {
            let frame = page.frames.children.remove(i);
            let mut registry = self.frames.borrow_mut();
            registry.remove_tree(frame.id);
            if let Some(owner) = registry.entries.get_mut(&page.frame_id) {
                owner.children.retain(|&c| c != frame.id);
            }
            return true;
        }
        for c in page.frames.children.iter_mut() {
            if let Some(child) = c.page.as_mut() {
                if self.close_aux_in_tree(child, id) {
                    return true;
                }
            }
        }
        false
    }

    fn route_frame_messages(&self, page: &mut Page, out: &mut ScriptOutcome) {
        for _ in 0..8 {
            let (msgs, navs, storage, closing) = {
                let mut reg = self.frames.borrow_mut();
                MAIL.with(|m| m.set(false));
                (std::mem::take(&mut reg.outbox), std::mem::take(&mut reg.navigations), std::mem::take(&mut reg.storage), std::mem::take(&mut reg.closing))
            };
            if msgs.is_empty() && navs.is_empty() && storage.is_empty() && closing.is_empty() {
                break;
            }
            for id in closing {
                self.close_aux_in_tree(page, id);
                out.relayout = true;
            }
            for n in &storage {
                let o = storage_in_tree(self, page, n);
                out.merge(o);
            }
            for (id, navigation) in navs {
                // A frame that cannot script the top page still navigates it
                // when its sandbox and the page's origin policy allow it.
                if id == page.frame_id {
                    if let FrameNavigation::Load(request) = navigation {
                        out.navigation = Some(crate::scripting::PendingNavigation { request: *request, replace: false, reload_srcdoc: false });
                    }
                    continue;
                }
                navigate_in_tree(self, page, id, navigation);
            }
            for m in msgs {
                if self.hold_for_deferred_frame(page, &m) {
                    continue;
                }
                if self.route_remote_message(page, &m) {
                    continue;
                }
                if let Some(o) = deliver_in_tree(self, page, &m) {
                    out.merge(o);
                }
            }
        }
    }

    // ------------------------------------------------------------ input

    /// Route a pointer move into the frame under the point (and out of
    /// the one the pointer left). Returns true when the point is over a
    /// frame (the child handled it).
    pub(crate) fn frame_pointer_move(&self, page: &mut Page, x: f32, y: f32, m: crate::Modifiers, captured: Option<NodeId>, out: &mut ScriptOutcome) -> bool {
        let hit = captured.and_then(|node| {
            let (cx, cy) = page.frame_viewport_point(node, x, y)?;
            Some((node, cx, cy))
        }).or_else(|| page.frame_at_viewport(x, y));
        let prev = page.pointer.frame_hover;
        if prev.is_some() && prev != hit.map(|h| h.0) {
            if let Some(i) = prev.and_then(|n| Self::child_index(page, n)) {
                let id = page.frames.children[i].id;
                if let Some(o) = self.with_child(page, i, |child| self.pointer_move(child, -1.0, -1.0, m)) {
                    if let Some(index) = page.frames.index_after_callback(i, id) {
                        page.frames.children[index].dirty |= o.relayout;
                    }
                }
            }
        }
        page.pointer.frame_hover = hit.map(|h| h.0);
        let Some((node, cx, cy)) = hit else { return false };
        if let Some(i) = Self::child_index(page, node) {
            let id = page.frames.children[i].id;
            if let Some(mut o) = self.with_child(page, i, |child| self.pointer_move(child, cx, cy, m)) {
                if let Some(index) = page.frames.index_after_callback(i, id) {
                    page.frames.children[index].dirty |= o.relayout;
                } else {
                    o.navigation = None;
                }
                self.frame_side_effects(page, node, o, out);
            }
        }
        if self.paint_frames(page) {
            out.relayout = true;
        }
        true
    }

    /// A press over a frame: focus the iframe and press inside the child.
    pub(crate) fn frame_pointer_down(&self, page: &mut Page, x: f32, y: f32, button: u8, m: crate::Modifiers, count: u8) -> Option<crate::pointer::PointerDown> {
        let (node, cx, cy) = page.frame_at_viewport(x, y)?;
        let mut out = ScriptOutcome::default();
        page.pointer.pointer_modality = true;
        if button == crate::pointer::BUTTON_PRIMARY {
            out.merge(self.focus_element(page, Some(node)));
        }
        page.pointer.frame_press = Some(node);
        page.pointer.down = None;
        page.pointer.pressed = false;
        let i = Self::child_index(page, node)?;
        let id = page.frames.children[i].id;
        let mut d = self.with_child(page, i, |child| self.pointer_down_counted(child, cx, cy, button, m, count))?;
        let mut o = std::mem::take(&mut d.outcome);
        let live = page.frames.index_after_callback(i, id);
        if let Some(index) = live {
            page.frames.children[index].dirty = true;
        } else {
            o.navigation = None;
        }
        self.frame_side_effects(page, node, o, &mut out);
        if self.paint_frames(page) {
            out.relayout = true;
        }
        let navigating = button == crate::pointer::BUTTON_SECONDARY && out.navigation.is_some();
        Some(crate::pointer::PointerDown {
            target: (live.is_some() && !navigating).then_some(node),
            prevented: true,
            context_menu_prevented: navigating || d.context_menu_prevented,
            outcome: out,
        })
    }

    /// Release after a press that started in a frame: released in the
    /// child (activation behaviour runs there).
    pub(crate) fn frame_pointer_up(&self, page: &mut Page, x: f32, y: f32, button: u8, m: crate::Modifiers, count: u8, dispatch_double_click: bool) -> Option<crate::pointer::PointerUp> {
        let node = page.pointer.frame_press.take()?;
        let (cx, cy) = page.frame_viewport_point(node, x, y)?;
        let mut out = ScriptOutcome::default();
        let i = Self::child_index(page, node)?;
        let id = page.frames.children[i].id;
        // (What is pressed in a frame can open something in any of them.)
        page.overlays_pressed(node);
        let mut up = self.with_child(page, i, |child| self.finish_pointer_up(child, cx, cy, button, m, count, dispatch_double_click))?;
        let o = std::mem::take(&mut up.outcome);
        let Some(index) = page.frames.index_after_callback(i, id) else {
            self.frame_side_effects(page, node, ScriptOutcome { navigation: None, ..o }, &mut out);
            out.relayout = true;
            return Some(crate::pointer::PointerUp { target: None, clicked: None, action: crate::ClickAction::None, outcome: out });
        };
        page.frames.children[index].dirty = true;
        // (Not when the browser clicks a consent dialog by itself.)
        let pressed = !page.pointer.automatic;
        let action = match up.action {
            crate::ClickAction::Navigate { url, new_tab: false, referrer_policy } => {
                self.navigate_frame_node(page, node, url, referrer_policy, pressed);
                crate::ClickAction::Changed
            }
            crate::ClickAction::Submit { form, submitter } => {
                let req = page.frame_mut(node).and_then(|c| c.page.as_ref()).and_then(|p| p.submit_request(form, submitter, &|_| Vec::new()));
                if let Some(req) = req {
                    self.load_frame_request(page, node, req.with_user_activation(pressed));
                }
                crate::ClickAction::Changed
            }
            // A new tab is asked for by the document that has the link.
            crate::ClickAction::Navigate { url, referrer_policy, .. } => {
                if let Some(child) = page.frames.children[index].page.as_ref().filter(|_| !page.pointer.automatic) {
                    out.new_windows.push(Request::get(url).with_referer(child.navigation_source_url()).from_client(child.client())
                        .with_referrer_policy(referrer_policy.unwrap_or(child.referrer_policy)));
                }
                crate::ClickAction::Changed
            }
            _ => crate::ClickAction::Changed,
        };
        self.frame_side_effects(page, node, o, &mut out);
        if self.paint_frames(page) {
            out.relayout = true;
        }
        Some(crate::pointer::PointerUp { target: Some(node), clicked: None, action, outcome: out })
    }

    /// The frame at `node` goes to an address for another program: its
    /// document stays, and the embedder hears of it if the sandbox allows it.
    fn ask_for_app(&self, page: &mut Page, node: NodeId, mut request: Request) {
        let flags = DocumentSandbox::for_frame(page, node).flags;
        // A sandbox that opens no tabs of its own opens none instead either.
        if flags & (rabbithole_script::SANDBOX_NO_POPUPS | rabbithole_script::SANDBOX_KEEP_IN_POPUPS) != 0 {
            request.redirect = rabbithole_net::RedirectMode::Error;
        }
        if sandbox_opens_apps(flags, request.user_activation) {
            page.script.new_windows.push(request);
        }
    }

    pub(crate) fn load_frame_request(&self, page: &mut Page, node: NodeId, req: Request) {
        if self.app_links && req.url.leaves_browser() { return self.ask_for_app(page, node, req); }
        let (sandbox, policy, allowed) = self.frame_preflight(page, node, self.frame_sandbox(page, node), Some(&req.url));
        let popup = page.frame_mut(node).is_some_and(|frame| frame.popup);
        let dest = if popup { Destination::Document } else { frame_destination(&page.doc, node, self.frame_isolation.is_some()) };
        let scripts_disabled = frame_scripts_disabled(page.frame_scripts_disabled, &page.doc, node);
        let worker_allowed = frame_service_worker_allowed(page.frame_origin_sandboxed, &page.doc, node)
            && (self.frame_isolation.is_none() || !scripts_disabled);
        let Some(frame) = page.frame_mut(node) else { return };
        frame.sandbox = sandbox;
        frame.requested_policy = policy;
        if page.refuses_local(&req.url) {
            if let Some(frame) = page.frame_mut(node) {
                frame.stale = false;
                frame.block_navigation(self);
            }
            return;
        }
        // Only the navigation its container starts (the `src` attribute)
        // is in the container's Resource Timing, not one made later.
        let mut loader = self.loader.for_files_of(page);
        loader.sandbox = loading_sandbox(page, node, popup);
        loader.fetcher.timing = None;
        loader.frame_network_policy(page, node, popup);
        if !req.url.is_http() {
            loader.csp = Arc::new(inherited_policies_of(page));
        }
        let ancestors = if popup { Vec::new() } else { ancestor_origins_of(page) };
        if req.url.scheme == "about" {
            refuse_files_if_opaque(&mut loader);
        }
        let Some(frame) = page.frame_mut(node) else { return };
        if !allowed || sandbox.forms_disabled && req.method != "GET"
            || self.requires_remote_frame(&req.url, sandbox.opaque) && !remote::allowed_remote_payload(&req) {
            frame.stale = false;
            frame.block_navigation(self);
            if !allowed { page.warn_blocked_frame(node, &req.url); }
            return;
        }
        let viewport = Viewport { width: frame.size.0.max(1.0), height: frame.size.1.max(1.0) };
        loader.defer_scripts = false;
        loader.xml_documents = true;
        if scripts_disabled { loader.load_scripts = false; }
        frame.stale = false;
        loader.embedded_in = ancestors;
        frame.start_load(self, move |engine| engine.fetch_frame_request(req.with_dest(dest), loader, viewport, worker_allowed));
    }

    fn fetch_frame_request(&self, request: Request, loader: crate::Loader, viewport: Viewport, worker_allowed: bool) -> FrameFetch {
        if self.requires_remote_frame(&request.url, loader.sandbox.opaque_origin) {
            return FrameFetch::Remote(Box::new(request));
        }
        if worker_allowed && self.service_workers.controls_navigation(&request.url) {
            match self.begin_service_worker_navigation(request.clone(), viewport) {
                Ok(Some(mut navigation)) => {
                    navigation.network_restrictions = loader.network_policy.restrictions;
                    return FrameFetch::ServiceWorker { navigation: Box::new(navigation), loader: Box::new(loader), viewport };
                }
                Err(error) => return FrameFetch::document(loaded_frame_document(Err(error.to_string()))),
                Ok(None) => {}
            }
        }
        let site = self.frame_isolation.as_ref().map(|state| state.site.clone());
        FrameFetch::document(fetch_frame_document(self.loader.fetcher.signal.as_ref(), move || loader.load_request_in_site(&request, viewport, site.as_deref()).map_err(|error| error.to_string())))
    }

    /// A key press while an iframe has focus: `keydown`/`keyup` go to the
    /// child's focused element (or body), and printable keys / Backspace
    /// edit a focused text control there. None when no frame has focus.
    pub fn frame_key_event(&self, page: &mut Page, key: &str, code: &str, pressed: bool, m: crate::Modifiers) -> Option<ScriptOutcome> {
        self.frame_key_event_with_paste(page, key, code, pressed, m, None)
    }

    /// Whether keyboard input goes into a child frame (the same routing
    /// as [`Engine::frame_key_event_with_paste`]): the embedder must then
    /// forward keys instead of using them for its own shortcuts.
    pub fn keyboard_goes_to_frame(&self, page: &Page) -> bool {
        let shared = self.frames.borrow().shared_focused_child(page.frame_id).is_some();
        shared || self.active_focus_node(page).filter(|&node| page.doc.is_connected(node)).and_then(|node| Self::child_index(page, node)).is_some()
    }

    /// The frame of `page` whose document has the keyboard.
    pub(crate) fn keyboard_frame(&self, page: &Page) -> Option<NodeId> {
        let shared_owner = {
            let registry = self.frames.borrow();
            registry.shared_focused_child(page.frame_id).and_then(|frame| registry.frame_owner(frame))
        };
        let node = shared_owner.or_else(|| self.active_focus_node(page)).filter(|&node| page.doc.is_connected(node))?;
        page.frames.children[Self::child_index(page, node)?].page.as_ref().map(|_| node)
    }

    pub fn frame_key_event_with_paste(&self, page: &mut Page, key: &str, code: &str, pressed: bool, m: crate::Modifiers, paste: Option<&str>) -> Option<ScriptOutcome> {
        let node = self.keyboard_frame(page)?;
        self.in_child(page, node, |child| match self.frame_key_event_with_paste(child, key, code, pressed, m, paste) {
            Some(o) => o,
            None => key_into_page(self, child, key, code, pressed, m, paste),
        })
    }

    /// Let the user act in the document of the frame `node` with `f`, and
    /// take over what comes of it.
    pub(crate) fn in_child(&self, page: &mut Page, node: NodeId, f: impl FnOnce(&mut Page) -> ScriptOutcome) -> Option<ScriptOutcome> {
        let i = Self::child_index(page, node)?;
        let id = page.frames.children[i].id;
        let mut o = self.with_child(page, i, f)?;
        let mut out = ScriptOutcome { default_prevented: o.default_prevented, ..Default::default() };
        out.new_windows = std::mem::take(&mut o.new_windows);
        out.dialogs = std::mem::take(&mut o.dialogs);
        if let Some(index) = page.frames.index_after_callback(i, id) {
            page.frames.children[index].dirty |= o.relayout;
            if let Some(nav) = o.navigation {
                self.navigate_frame_action(page, node, nav.into());
            }
        }
        c_dirty_paint(self, page);
        out.relayout = true;
        Some(out)
    }
}

fn c_dirty_paint(engine: &Engine, page: &mut Page) {
    engine.paint_frames(page);
}

/// Some frame below `page` changed since it was last rasterized.
pub(crate) fn frames_unpainted(page: &Page) -> bool {
    page.frames.children.iter().any(|c| c.unpainted || c.page.as_ref().is_some_and(|p| frames_unpainted(p)))
}


impl Engine {
    /// Keyboard input for a page without an embedder's editing machinery
    /// (WebDriver-style test automation): route through focused frames to
    /// the element receiving `keydown`/`keyup` and simple text editing.
    pub fn key_input(&self, page: &mut Page, key: &str, code: &str, pressed: bool, m: crate::Modifiers) -> ScriptOutcome {
        page.pointer.modifiers = m;
        let ordinary_key_press = pressed && !m.ctrl && !m.alt && !m.meta;
        if ordinary_key_press {
            page.pointer.pointer_modality = false;
        }
        // Using the keyboard makes the focused element :focus-visible at
        // once, also when the focus came from the pointer or a script
        // (Selectors 4 "the :focus-visible pseudo-class"). A modifier alone
        // does not count.
        let mut restyled = false;
        if ordinary_key_press && !matches!(key, "Shift" | "Control" | "Alt" | "Meta" | "AltGraph" | "CapsLock" | "Fn" | "OS") {
            if let Some(focused) = page.state.focused {
                let visible = page.focus_should_be_visible(focused);
                if page.state.focus_visible != visible {
                    page.state.focus_visible = visible;
                    if page.has_dynamic_rules {
                        self.restyle(page);
                        restyled = true;
                    }
                }
            }
        }
        let mut outcome = match self.frame_key_event(page, key, code, pressed, m) {
            Some(outcome) => outcome,
            None => key_into_page(self, page, key, code, pressed, m, None),
        };
        outcome.relayout |= restyled;
        outcome
    }
}

/// Keyboard input for a page without the embedder's editing machinery
/// (a frame): key events to the focused element, simple text editing.
fn key_into_page(engine: &Engine, page: &mut Page, key: &str, code: &str, pressed: bool, m: crate::Modifiers, paste: Option<&str>) -> ScriptOutcome {
    let focused = engine.sync_page_focus(page);
    let target = focused.or_else(|| page.doc.body());
    let Some(target) = target else { return ScriptOutcome::default() };
    let init = crate::scripting::key_init(key, code, m.ctrl, m.shift, m.alt, m.meta, false);
    let mut out = engine.dispatch_event(page, target, if pressed { "keydown" } else { "keyup" }, init);
    if pressed && !out.default_prevented && out.navigation.is_none() && crate::scripting::key_fires_keypress(key, m.ctrl, m.meta) {
        let init = crate::scripting::key_init(key, code, m.ctrl, m.shift, m.alt, m.meta, false);
        let press = engine.dispatch_event(page, target, "keypress", init);
        // A canceled keypress suppresses the character's insertion.
        out.default_prevented |= press.default_prevented;
        out.merge(press);
    }
    if let Some(summary) = engine.summary_key_default(page, key, pressed, out.default_prevented || out.navigation.is_some(), m) {
        out.merge(summary);
        return out;
    }
    if !pressed || out.default_prevented || out.navigation.is_some() {
        return out;
    }
    if key == "Escape" {
        if let Some(close) = engine.cancel_modal(page) {
            out.merge(close);
            return out;
        }
    }
    if key == "Tab" && !m.ctrl && !m.alt && !m.meta {
        if let Some(next) = page.next_sequential_focus(page.state.focused, !m.shift) {
            out.merge(engine.focus_element(page, Some(next)));
        }
        return out;
    }
    if let Some(edit) = engine.clipboard_key_default(page, key, m, paste)
        .or_else(|| engine.editable_key_default(page, key, m))
        .or_else(|| engine.caret_key_default(page, key, m))
        .or_else(|| engine.document_selection_key_default(page, key, m)) {
        out.merge(edit);
        return out;
    }
    if let Some(crate::ControlKey::Done(o)) = focused.and_then(|node| engine.control_key_default(page, node, key, m)) {
        out.merge(o);
        return out;
    }
    let (scrolled, o) = engine.keyboard_scroll(page, key, m);
    if scrolled {
        out.merge(o);
        return out;
    }
    if m.ctrl || m.alt || m.meta { return out; }
    let Some(focused) = page.state.focused else { return out };
    if key == "Enter" {
        if let Some(activation) = engine.button_enter_default(page, focused, m) {
            out.merge(activation);
            return out;
        }
        if page.doc.is_element(focused, "input") {
            out.merge(engine.implicit_form_submit(page, focused));
            return out;
        }
    }
    if !crate::pointer::is_text_entry(&page.doc, focused) || page.doc.attr(focused, "contenteditable").is_some() {
        return out;
    }
    if let Some(edit) = engine.frame_control_key_default(page, focused, key) {
        out.merge(edit);
        return out;
    }
    // (The kinds of input whose selection scripts cannot see.)
    if page.doc.attr(focused, "readonly").is_some() { return out; }
    let mut text = page.control_text(focused);
    let selection = page.doc.control_selection(focused);
    let (mut from, mut to) = (crate::ime::byte_at(&text, selection.start), crate::ime::byte_at(&text, selection.end));
    let data = match key {
        "Backspace" => {
            if from == to { from = rabbithole_layout::selection::letter_before(&text, from); }
            None
        }
        "Delete" => {
            if from == to { to = rabbithole_layout::selection::letter_after(&text, to); }
            None
        }
        k if k.chars().count() == 1 => Some(k.to_string()),
        _ => return out,
    };
    if data.is_none() && from == to { return out; }
    let new = data.as_deref().unwrap_or("");
    text.replace_range(from..to, new);
    page.set_control_text(focused, &text);
    let caret = crate::ime::units(&text[..from + new.len()]);
    page.doc.set_control_selection(focused, caret, caret, rabbithole_dom::ControlDirection::None);
    engine.restyle(page);
    out.relayout = true;
    let o = engine.dispatch_event(page, focused, "input", crate::scripting::input_init(data.as_deref()));
    out.merge(o);
    out
}

/// Context for the page being built as a frame (consumed by
/// [`Engine::build_page_unscripted`]).
#[derive(Debug, Clone)]
pub(crate) struct FrameContext {
    pub id: u64,
    pub depth: u32,
    pub name: Option<String>,
    pub origin: Option<String>,
    /// What the frame element sets for the document's body.
    pub margins: rabbithole_dom::FrameMargins,
    pub scripts_disabled: bool,
    pub forms_disabled: bool,
    /// [`DocumentSandbox::sandboxed`] of the container.
    pub sandboxed: bool,
    pub origin_sandboxed: bool,
    /// The inherited origin is a `file:` document's.
    pub file_origin: bool,
    /// `rabbithole_script::SANDBOX_*` bits.
    pub sandbox_flags: u32,
    pub hidden: bool,
    /// See [`Page::prefers_dark`].
    pub dark: bool,
    /// Ancestor origins, nearest first.
    pub ancestor_origins: Vec<String>,
    pub inherited_policy: Option<Box<InheritedPolicy>>,
    /// The creator's Content Security Policy list, which a document with a
    /// local scheme (about:blank, about:srcdoc, blob:, data:) inherits.
    pub inherited_csp: Vec<(String, bool)>,
    /// See [`Page::overlay_host`]: the creator's.
    pub overlay_host: Option<String>,
}

/// The policies of `page` as `(serialized policy, report-only)` pairs: what
/// a local-scheme frame it creates inherits (CSP3 §4.2.2).
fn inherited_csp_of(page: &Page) -> Vec<(String, bool)> {
    inherited_policies_of(page).into_iter().map(|p| (p.serialized, p.report_only)).collect()
}

/// [`inherited_csp_of`], parsed for the origin of `page`.
fn inherited_policies_of(page: &Page) -> Vec<rabbithole_net::csp::Policy> {
    if page.csp_headers.is_empty() && page.doc.child_elements(Document::ROOT).next().is_none() {
        return Vec::new();
    }
    crate::page_csp(page)
}

/// The origins of the ancestors of a frame hosted by `page`: its own
/// (`"null"` when sandboxed) then its ancestors'.
fn ancestor_origins_of(page: &Page) -> Vec<String> {
    let own = if page.frame_origin_sandboxed { "null".to_string() } else { origin_of(page) };
    let mut out = Vec::with_capacity(1 + page.frame_ancestor_origins.len());
    out.push(own);
    out.extend(page.frame_ancestor_origins.iter().cloned());
    out
}

/// Whether a framed response must be refused: its `frame-ancestors`
/// policies (header policies only) and `X-Frame-Options` against the
/// ancestors. Returns the verdict and the violations to report.
fn frame_response_blocked(csp_headers: &[(String, bool)], x_frame_options: Option<&str>, url: &Url, ancestors: &[String]) -> (bool, Vec<(rabbithole_net::csp::Violation, Vec<String>, Option<String>)>) {
    use rabbithole_net::csp;
    let policies: Vec<csp::Policy> = csp_headers.iter().flat_map(|(value, report_only)| csp::parse_header(value, url, *report_only)).collect();
    let violations = csp::check_frame_ancestors(&policies, ancestors);
    let mut blocked = violations.iter().any(|v| !v.report_only);
    if !blocked && !policies.iter().any(|p| !p.report_only && p.directive("frame-ancestors").is_some()) {
        if let Some(xfo) = x_frame_options {
            blocked = csp::x_frame_options_blocks(xfo, &url.origin(), ancestors);
        }
    }
    let reports = violations
        .into_iter()
        .map(|v| {
            let policy = policies.iter().find(|p| p.serialized == v.original_policy && p.report_only == v.report_only);
            let endpoints = policy.and_then(|p| p.directive("report-uri")).map(|e| e.to_vec()).unwrap_or_default();
            // `report-to` (the Reporting API) replaces `report-uri`.
            let group = policy.and_then(|p| p.directive("report-to")).map(|g| g.first().cloned().unwrap_or_default());
            (v, endpoints, group)
        })
        .collect();
    (blocked, reports)
}

fn frame_scripts_disabled(inherited: bool, doc: &Document, node: NodeId) -> bool {
    inherited || lacks_frame_sandbox_permission(doc, node, "allow-scripts")
}

fn frame_forms_disabled(page: &Page, node: NodeId) -> bool {
    page.frame_forms_disabled || lacks_frame_sandbox_permission(&page.doc, node, "allow-forms")
}

/// What sandboxing takes from a document. `Default` takes nothing.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DocumentSandbox {
    /// An iframe `sandbox` attribute or a CSP `sandbox` directive applies,
    /// whatever it allows.
    pub sandboxed: bool,
    pub opaque_origin: bool,
    pub scripts_disabled: bool,
    pub forms_disabled: bool,
    /// `rabbithole_script::SANDBOX_*` bits.
    pub flags: u32,
}

/// The restrictions of a sandboxed document given the `allow-*` `tokens`
/// (of an iframe's `sandbox` attribute or a CSP `sandbox` directive).
pub(crate) fn parse_sandbox(tokens: &str) -> DocumentSandbox {
    use rabbithole_script::{SANDBOX_KEEP_IN_POPUPS, SANDBOX_NO_CUSTOM_PROTOCOLS, SANDBOX_NO_DOWNLOADS, SANDBOX_NO_MODALS, SANDBOX_NO_POPUPS, SANDBOX_NO_TOP_NAVIGATION, SANDBOX_NO_TOP_NAVIGATION_UNACTIVATED};
    let lacks = |permission: &str| !tokens.split_ascii_whitespace().any(|token| token.eq_ignore_ascii_case(permission));
    let mut flags = 0;
    if lacks("allow-popups-to-escape-sandbox") { flags |= SANDBOX_KEEP_IN_POPUPS; }
    if lacks("allow-popups") { flags |= SANDBOX_NO_POPUPS; }
    if lacks("allow-modals") { flags |= SANDBOX_NO_MODALS; }
    if lacks("allow-downloads") { flags |= SANDBOX_NO_DOWNLOADS; }
    // `allow-top-navigation` lifts both restrictions, its by-user-activation
    // variant only the one on an activated document.
    if lacks("allow-top-navigation") {
        flags |= SANDBOX_NO_TOP_NAVIGATION_UNACTIVATED;
        if lacks("allow-top-navigation-by-user-activation") { flags |= SANDBOX_NO_TOP_NAVIGATION; }
    }
    if lacks("allow-popups") && lacks("allow-top-navigation") && lacks("allow-top-navigation-to-custom-protocols") {
        flags |= SANDBOX_NO_CUSTOM_PROTOCOLS;
    }
    DocumentSandbox { sandboxed: true, opaque_origin: lacks("allow-same-origin"), scripts_disabled: lacks("allow-scripts"), forms_disabled: lacks("allow-forms"), flags }
}

/// Whether a frame with these sandboxing `flags` may ask for another program
/// (HTML "hand-off to external software").
pub(crate) fn sandbox_opens_apps(flags: u32, activated: bool) -> bool {
    use rabbithole_script::{SANDBOX_NO_CUSTOM_PROTOCOLS, SANDBOX_NO_TOP_NAVIGATION};
    flags & SANDBOX_NO_CUSTOM_PROTOCOLS == 0 || activated && flags & SANDBOX_NO_TOP_NAVIGATION == 0
}

/// Whether a response from `url` gives its own document an opaque origin,
/// by the `sandbox` directive of a policy in its `headers`.
pub fn response_is_opaque(headers: &[(String, String)], url: &Url) -> bool {
    response_sandbox(headers, url).opaque_origin
}

/// The restrictions a response places on its own document: those of the
/// `sandbox` directive of every enforced `Content-Security-Policy` header
/// policy (CSP 3 §6.3.2). `<meta>` and report-only policies have none.
pub(crate) fn response_sandbox(headers: &[(String, String)], url: &Url) -> DocumentSandbox {
    csp_sandbox(&embedding_headers(headers).0, url)
}

/// The restrictions of the `sandbox` directives of (policy, report-only) pairs.
pub(crate) fn csp_sandbox(csp: &[(String, bool)], url: &Url) -> DocumentSandbox {
    csp.iter()
        .filter(|(_, report_only)| !report_only)
        .flat_map(|(value, _)| rabbithole_net::csp::parse_header(value, url, false))
        .filter_map(|policy| policy.directive("sandbox").map(|tokens| parse_sandbox(&tokens.join(" "))))
        .fold(DocumentSandbox::default(), DocumentSandbox::restrict)
}

impl DocumentSandbox {
    /// The restrictions of a document in the container `node` of `page`:
    /// those of the page and those of an iframe's `sandbox` attribute.
    pub(crate) fn for_frame(page: &Page, node: NodeId) -> DocumentSandbox {
        let own = DocumentSandbox {
            sandboxed: page.frame_sandboxed,
            opaque_origin: page.frame_origin_sandboxed,
            scripts_disabled: page.frame_scripts_disabled,
            forms_disabled: page.frame_forms_disabled,
            flags: page.frame_sandbox_flags,
        };
        match page.doc.attr(node, "sandbox").filter(|_| page.doc.is_element(node, "iframe")) {
            Some(tokens) => own.restrict(parse_sandbox(tokens)),
            None => own,
        }
    }

    /// Both sets of restrictions.
    pub(crate) fn restrict(self, other: DocumentSandbox) -> DocumentSandbox {
        DocumentSandbox {
            sandboxed: self.sandboxed || other.sandboxed,
            opaque_origin: self.opaque_origin || other.opaque_origin,
            scripts_disabled: self.scripts_disabled || other.scripts_disabled,
            forms_disabled: self.forms_disabled || other.forms_disabled,
            flags: self.flags | other.flags,
        }
    }
}

/// The restrictions a document about to be loaded in the context `node` of
/// `page` starts with, for its loader.
fn loading_sandbox(page: &Page, node: NodeId, popup: bool) -> DocumentSandbox {
    if popup_escapes_sandbox(page, popup) { DocumentSandbox::default() } else { DocumentSandbox::for_frame(page, node) }
}

/// A popup opened from a sandboxed document escapes the sandbox only when
/// the framing iframe carried allow-popups-to-escape-sandbox.
fn popup_escapes_sandbox(page: &Page, popup: bool) -> bool {
    popup && !page.frames.isolated_opaque && page.frame_sandbox_flags & rabbithole_script::SANDBOX_KEEP_IN_POPUPS == 0
}

/// An inline or blank frame document that sandboxing gives an opaque origin
/// has no use of its creator's files.
fn refuse_files_if_opaque(loader: &mut crate::Loader) {
    if loader.sandbox.opaque_origin {
        loader.fetcher.local_files = rabbithole_net::LocalFiles::Refused;
    }
}

fn lacks_frame_sandbox_permission(doc: &Document, node: NodeId, permission: &str) -> bool {
    doc.is_element(node, "iframe") && doc.attr(node, "sandbox").is_some_and(|sandbox| {
        !sandbox.split_ascii_whitespace().any(|token| token.eq_ignore_ascii_case(permission))
    })
}

fn frame_fallback_base(page: &Page) -> &Url {
    if page.url.scheme == "about" { &page.base_url } else { &page.url }
}

fn frame_document_base(page: &Page) -> Url {
    frame_explicit_base(page).unwrap_or_else(|| frame_fallback_base(page).clone())
}

pub(crate) fn frame_explicit_base(page: &Page) -> Option<Url> {
    let fallback = frame_fallback_base(page);
    let base = page.doc.head().and_then(|head| {
        page.doc.children(head).find(|&node| page.doc.is_element(node, "base") && page.doc.attr(node, "href").is_some())
    });
    base.and_then(|node| page.doc.attr(node, "href"))
        .and_then(|href| fallback.join(href.trim()))
        .filter(|url| !matches!(url.scheme.as_str(), "data" | "javascript"))
}

fn frame_has_lazy_loading(doc: &Document, node: NodeId) -> bool {
    doc.is_element(node, "iframe") && doc.attr(node, "loading").is_some_and(|value| value.eq_ignore_ascii_case("lazy"))
}

/// `app_links`: an address for another program is told apart (see
/// [`Engine::ask_for_app`]) instead of counting as none.
fn frame_source(doc: &Document, node: NodeId, base: &Url, app_links: bool) -> FrameSource {
    if doc.is_element(node, "iframe") {
        if let Some(s) = doc.attr(node, "srcdoc") { return FrameSource::Srcdoc(s.to_string()); }
    }
    // (An `<object>` showing a document names it with `data`.)
    let src = doc.attr(node, if doc.is_element(node, "object") { "data" } else { "src" }).map(str::trim).unwrap_or("");
    if src.is_empty() || src.eq_ignore_ascii_case("about:blank") {
        return FrameSource::Blank;
    }
    if src.get(..11).is_some_and(|prefix| prefix.eq_ignore_ascii_case("javascript:")) {
        return FrameSource::Blank;
    }
    match crate::encoding_join(doc, base, src) {
        Some(u) if matches!(u.scheme.as_str(), "http" | "https" | "data" | "file" | "about" | "blob") => FrameSource::Url(u),
        Some(u) if app_links && u.leaves_browser() && matches!(doc.tag(node), Some("iframe" | "frame")) => FrameSource::Url(u),
        _ => FrameSource::Blank,
    }
}

fn target_origin_ok(target: &Page, m: &FrameMessage) -> bool {
    if m.remote {
        // A serialized opaque origin is not an identity. In particular,
        // the default "/" must never authorize two "null" origins.
        if m.target_origin == "*" { return true; }
        let origin = origin_of(target);
        if target.frame_origin_sandboxed || is_opaque_origin(&origin) { return false; }
        return match m.target_origin.as_str() {
            "/" => origin == m.from_origin,
            value => Url::parse_absolute(value).is_some_and(|url| url.origin() == origin),
        };
    }
    match m.target_origin.trim() {
        "*" => true,
        "/" => origin_of(target) == m.from_origin,
        o => match Url::parse(o) {
            Some(u) => u.origin() == origin_of(target),
            None => false,
        },
    }
}

/// Deliver `m` to the page with frame id `m.to` in the tree under `page`;
/// marks the frames on the way dirty when the target changed.
/// Fire `storage` in every document of the tree under `page` that shares
/// the changed area: same origin, not the one that changed it.
fn storage_in_tree(engine: &Engine, page: &mut Page, n: &StorageNotice) -> ScriptOutcome {
    let mut out = ScriptOutcome::default();
    // `sessionStorage` events stay within the changing document's tab.
    let same_session = n.local || std::sync::Arc::ptr_eq(&engine.session_storage_of(page.frame_id), &engine.session_storage_of(n.from));
    if page.frame_id != n.from && same_session && storage_origin(page).as_ref() == Some(&n.origin) {
        if let Some(mut host) = page.script.host.take() {
            {
                let mut env = EngineEnv { engine, page };
                host.realm().begin_task();
                host.deliver_storage_event(&mut env, n.key.as_deref(), n.old.as_deref(), n.new.as_deref(), &n.url, n.local);
                host.run_jobs(&mut env);
                host.realm().set_deadline(None);
            }
            page.script.host = Some(host);
            out.merge(engine.settle(page, false));
        }
    }
    let children: Vec<u64> = page.frames.children.iter().map(|frame| frame.id).collect();
    for id in children {
        let Some(i) = page.frames.children.iter().position(|frame| frame.id == id) else { continue };
        if let Some(mut o) = engine.with_child(page, i, |child| storage_in_tree(engine, child, n)) {
            let navigation = o.navigation.take();
            if let Some(index) = page.frames.index_after_callback(i, id) {
                let frame = &mut page.frames.children[index];
                frame.dirty |= o.relayout;
                if let Some(nav) = navigation {
                    let node = frame.node;
                    engine.navigate_frame_action(page, node, nav.into());
                }
            }
            out.merge(o);
        }
    }
    out
}

fn deliver_in_tree(engine: &Engine, page: &mut Page, m: &FrameMessage) -> Option<ScriptOutcome> {
    if page.frame_id == m.to {
        if !target_origin_ok(page, m) || page.script.host.is_none() {
            return Some(ScriptOutcome::default());
        }
        let mut host = page.script.host.take()?;
        {
            let mut env = EngineEnv { engine, page };
            host.realm().begin_task();
            if m.remote {
                host.deliver_remote_message(&mut env, &m.data, &serialize_origin(&m.from_origin), m.from);
            } else {
                host.deliver_message(&mut env, &m.data, &serialize_origin(&m.from_origin), m.from);
            }
            host.run_jobs(&mut env);
            host.realm().set_deadline(None);
        }
        page.script.host = Some(host);
        return Some(engine.settle(page, false));
    }
    for i in 0..page.frames.children.len() {
        let frame = &page.frames.children[i];
        if frame.page.is_none() {
            continue;
        }
        let id = frame.id;
        if let Some(mut o) = engine.with_child(page, i, |child| deliver_in_tree(engine, child, m)).flatten() {
            let navigation = o.navigation.take();
            if let Some(index) = page.frames.index_after_callback(i, id) {
                let frame = &mut page.frames.children[index];
                frame.dirty |= o.relayout;
                if id == m.to {
                    if let Some(nav) = navigation {
                        let node = frame.node;
                        engine.navigate_frame_action(page, node, nav.into());
                    }
                }
            }
            engine.paint_frames(page);
            o.relayout = true;
            return Some(o);
        }
    }
    None
}

fn navigate_in_tree(engine: &Engine, page: &mut Page, id: u64, navigation: FrameNavigation) -> bool {
    if let Some(node) = page.frames.children.iter().find(|c| c.id == id).map(|c| c.node) {
        engine.navigate_frame_action(page, node, navigation);
        return true;
    }
    for c in page.frames.children.iter_mut() {
        if let Some(child) = c.page.as_mut() {
            if navigate_in_tree(engine, child, id, navigation.clone()) {
                return true;
            }
        }
    }
    false
}

impl EngineEnv<'_> {
    pub(crate) fn queue_frame_navigation(&mut self, id: u64, navigation: FrameNavigation) {
        if !self.engine.replace_pending_frame_navigation(self.page, id, &navigation) {
            self.engine.frames.borrow_mut().navigations.push((id, navigation));
            set_mail_pending();
        }
    }

    /// Load a prepared request in auxiliary context `id`.
    pub(crate) fn load_aux_request(&mut self, id: u64, mut request: Request) {
        request.set_client(self.page.client());
        if self.engine.is_remote_ancestor(id) { return self.engine.ask_for_top(id, request); }
        self.queue_frame_navigation(id, FrameNavigation::Load(Box::new(request)));
    }

    /// Navigate auxiliary context `id` from this document: the request's
    /// initiator is this document's origin, its referrer this document's URL.
    pub(crate) fn navigate_aux(&mut self, id: u64, url: Url, referrer: Option<Url>, referrer_policy: ReferrerPolicy) {
        let initiator = self.page.client();
        let user_activation = self.page.user_activation_active();
        self.queue_frame_navigation(id, FrameNavigation::NavigateFrom { url, referrer, referrer_policy, initiator, user_activation });
    }

    pub(crate) fn queue_message(&mut self, target: u64, data: String, target_origin: String) {
        let from_origin = origin_of(self.page);
        self.engine.frames.borrow_mut().outbox.push(FrameMessage { remote: false, from: self.page.frame_id, from_origin, to: target, data, target_origin });
        set_mail_pending();
    }
}

/// Where a frame's raster is drawn in its owner, as last placed (the
/// owner's display list is walked again only when one of these changes).
struct FramePlane {
    generation: u64,
    viewport: Rect,
    canvas_y: f32,
    scale: f32,
    image: Arc<Image>,
    plane: Result<rabbithole_layout::paint::VideoPlane, &'static str>,
}

fn contains_rect(outer: Rect, inner: Rect) -> bool {
    inner.x >= outer.x - 1e-3 && inner.y >= outer.y - 1e-3 && inner.right() <= outer.right() + 1e-3 && inner.bottom() <= outer.bottom() + 1e-3
}

impl Page {
    pub(crate) fn forget_frame_planes(&mut self) {
        for c in &mut self.frames.children { c.plane = None; }
    }

    /// Videos of child frames no longer have layers.
    pub(crate) fn clear_frame_video_layers(&mut self) {
        for c in &mut self.frames.children {
            if let Some(child) = c.page.as_mut() { child.clear_video_layers(); }
        }
    }

    /// Add the planes of the videos in child frames (nested ones too) to
    /// `out`, in this page's raster coordinates (`viewport` and `canvas_y`
    /// as for [`Page::video_planes_in_raster`]).
    ///
    /// A frame's picture is an image of its raster in this page's display
    /// list. When it is drawn 1:1, its video is placed against the frame's
    /// own display list (its scroll and size, the same device scale) and
    /// moved by where the picture lands on this page's device grid
    /// (`at`, whole device pixels): device pixel (x, y) of the frame's
    /// raster is pixel (at.x + x, at.y + y) of this one, which is how the
    /// owner paints the picture. The result is the same pixels as copying
    /// the picture into the frame and painting everything again, so a new
    /// picture needs neither a copy, a frame raster nor an owner repaint.
    /// Cases it cannot place stay unlayered (the reason is noted):
    /// a scaled, cropped or transformed picture, ink over the video or an
    /// irregular clip touching it, and a video clipped by the frame
    /// itself or one of its owner's clips (not by the viewport).
    pub(crate) fn frame_plane_candidates(&mut self, viewport: Rect, scale: f32, canvas_y: f32, out: &mut Vec<crate::present::PlaneCandidate>) {
        use rabbithole_script::perf::note_layer_reject as reject;
        if !self.frames.children.iter().any(|c| c.page.as_ref().is_some_and(|p| p.has_video_sources())) {
            return;
        }
        let generation = self.incr.generation();
        let Page { frames, display_list, fonts, background, .. } = self;
        for (index, c) in frames.children.iter_mut().enumerate() {
            let (Some(child), Some(image)) = (c.page.as_mut(), c.image.clone()) else { continue };
            if c.script_only || !child.has_video_sources() { continue; }
            // The picture must show what the frame's display list says.
            if c.unpainted || frames_unpainted(child) { reject("frame-unpainted"); continue; }
            let (sx, sy) = child.page_scroll;
            let inner = Rect::new(sx, sy, image.width as f32 / scale, image.height as f32 / scale);
            let found = child.plane_candidates(inner, scale, sy);
            if found.is_empty() { continue; }
            let owner = match &c.plane {
                Some(p) if p.generation == generation && p.viewport == viewport && p.canvas_y == canvas_y && p.scale == scale && Arc::ptr_eq(&p.image, &image) => p.plane.clone(),
                _ => {
                    let plane = rabbithole_layout::paint::video_plane_checked(display_list, &image, viewport, scale, fonts, *background, canvas_y);
                    c.plane = Some(FramePlane { generation, viewport, canvas_y, scale, image: image.clone(), plane: plane.clone() });
                    plane
                }
            };
            let owner = match owner {
                Ok(p) => p,
                Err(why) => {
                    reject(match why {
                        "outside-viewport" => "frame-outside-viewport",
                        "transformed-video" => "frame-transformed",
                        "no-top-level-image" => "frame-not-drawn",
                        "video-opacity-group" => "frame-opacity",
                        _ => "frame-unplaceable",
                    });
                    continue;
                }
            };
            // Drawn at its size, whole, with nothing cropped.
            let (src, dest) = (owner.src, owner.dest);
            // (the last row or column of a fractional size is left out: the raster has ceil(size) pixels)
            let short = |s: f32, full: u32| s <= full as f32 + 0.01 && s >= full as f32 - 1.01;
            if !short(src.w, image.width) || !short(src.h, image.height) || src.x.abs() > 0.01 || src.y.abs() > 0.01
                || (dest.w * scale - src.w).abs() > 0.01 || (dest.h * scale - src.h).abs() > 0.01 {
                reject("frame-scaled");
                continue;
            }
            let raster_y = viewport.y + owner.raster_offset_y();
            let at = (((dest.x - viewport.x) * scale).round(), ((dest.y - raster_y) * scale).round());
            let seen_area = Rect::new(0.0, 0.0, viewport.w * scale, viewport.h * scale);
            for mut cand in found {
                let plane = cand.plane.in_frame((sx, sy), at, (viewport.x, raster_y), owner.raster_offset_y(), scale);
                let seen = plane.device_clip().intersect(&seen_area);
                if seen.is_empty() { reject("frame-outside-viewport"); continue; }
                // What is outside the owner's visible part of the picture
                // (the frame's edge, an owner's clip) would still show.
                if !contains_rect(owner.device_clip(), seen) { reject("frame-clipped-video"); continue; }
                if let Some(why) = owner.obstructs(seen) { reject(why); continue; }
                cand.path.insert(0, index);
                cand.plane = plane;
                out.push(cand);
            }
        }
    }
}
