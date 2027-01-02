//! Native backing of the Canvas 2D API (`js/canvas.js` keeps the context
//! state and records paths; drawing happens here on RGBA surfaces with the
//! anti-aliased rasterizer, stroker and font engine of `rabbithole_gfx`).
//!
//! Surfaces are straight (non-premultiplied) RGBA like `ImageData`;
//! compositing implements the Porter-Duff operators and separable blend
//! modes of Compositing and Blending Level 1.
//!
//! Drawing calls are recorded with everything they read from scripts and
//! fonts, and drawn in order when the pixels are needed: read back
//! (`getImageData`, encoding, use as an image source), or shown by the
//! engine. A `clearRect` over the whole canvas drops the drawing recorded
//! before it.

use crate::env::with_env;
use crate::host::*;
use rabbithole_gfx::path::{flatten, Polylines};
use rabbithole_gfx::raster::{box_blur, rasterize, Mask};
use rabbithole_gfx::{FillRule, FontContext, GlyphBitmap, LineCap, LineJoin, PathSeg, Point, StrokeStyle};
use rabbithole_js::{JsResult, ObjectId, Realm, Value, V};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};
use std::collections::HashMap;
use std::rc::Rc;

mod path;
mod sources;

use path::matrix;
pub(crate) use sources::{account, attribute_changed, canvas_inserted, charged, make_room};
pub(crate) use sources::{canvas_size, surface_id};

pub struct Surface {
    /// The size the canvas was given: the element's attributes, or what a
    /// script set. `width` and `height` are those of the pixel buffer, which
    /// is empty when that size cannot be allocated.
    pub(crate) attr: (u32, u32),
    /// The realm (serial) that made the canvas.
    pub(crate) owner: u64,
    /// The pixels' share of that realm's budget (not for a `<canvas>`).
    charge: Option<Charge>,
    /// HTML "origin-clean" is false. Only ever set; [`Surface::reset`],
    /// which drops every pixel, is what clears it.
    tainted: bool,
    space: sources::Space,
    /// Changes with every reset, which the context state follows.
    generation: u32,
    /// The realm (serial) and the node of its document that show it.
    shown: Option<(u64, rabbithole_dom::NodeId)>,
    pub width: u32,
    pub height: u32,
    /// The pixels once the recorded drawing is done (see [`Surface::flush`]).
    pub rgba: Vec<u8>,
    clips: HashMap<u32, Rc<Vec<u8>>>,
    next_clip: u32,
    /// Drawing recorded and not done yet, in call order.
    queue: Vec<Op>,
    /// About how much memory `queue` holds.
    queued_bytes: usize,
    /// The last clearing path found to cover every pixel completely.
    full_clear: Option<(Vec<PathSeg>, u32, u32)>,
}

/// The largest side and area (in pixels) of a bitmap.
const MAX_SIDE: u32 = 65_535;
const MAX_AREA: u64 = 1 << 28;

/// The most memory the pixels of one realm's `OffscreenCanvas`es,
/// `ImageBitmap`s and patterns take together: 512 MiB on Android, 1 GiB
/// elsewhere. Those are freed when their objects are collected. A `<canvas>`
/// element lives as long as its document, so it has only the limits of one
/// bitmap. A WebGL context's own buffers (several times its canvas's pixels)
/// are not counted.
const MAX_REALM_BYTES: u64 = if cfg!(target_os = "android") { MAX_AREA * 2 } else { MAX_AREA * 4 };

/// Collections start this long before the budget: once the budgeted pixels
/// added since the last one pass this, or half of what was alive then.
const MIN_GROWTH_BYTES: u64 = 64 << 20;
/// Growth this many times the step past which a collection is asked for: it
/// runs at once, whole.
const COLLECT_NOW_STEPS: u64 = 4;

static BUDGET_OVERRIDE: AtomicU64 = AtomicU64::new(0);

/// Test hook: the budget of every realm (0: the platform's).
#[doc(hidden)]
pub fn override_canvas_budget(bytes: u64) {
    BUDGET_OVERRIDE.store(bytes, Ordering::Relaxed);
}

/// Test hook: the pixel bytes of every canvas surface of this thread.
#[doc(hidden)]
pub fn canvas_pixel_bytes() -> u64 {
    // (Not through `store`, which frees what is due: this only looks.)
    CANVASES.with(|st| st.borrow().surfaces.values().map(|s| s.rgba.len() as u64).sum())
}

/// Test hook: the most pixels a realm with little alive holds before a
/// collection runs at once.
#[doc(hidden)]
pub fn canvas_hard_mark() -> u64 {
    MIN_GROWTH_BYTES * COLLECT_NOW_STEPS
}

/// Test hook: how many times since the last call the growth step was passed,
/// and so a collection asked for, on this thread.
#[doc(hidden)]
pub fn take_canvas_growth_requests() -> u64 {
    store_unsynced(|st| std::mem::take(&mut st.requests))
}

/// Test hook: the most budgeted bytes a realm of this thread has held since
/// the last call.
#[doc(hidden)]
pub fn take_canvas_peak() -> u64 {
    store_unsynced(|st| std::mem::take(&mut st.peak))
}

fn budget() -> u64 {
    match BUDGET_OVERRIDE.load(Ordering::Relaxed) {
        0 => MAX_REALM_BYTES,
        bytes => bytes,
    }
}

/// The bytes a `width` × `height` bitmap takes.
fn byte_len(width: u32, height: u32) -> u64 {
    (width as u64 * height as u64).saturating_mul(4)
}

/// A copy of `pixels`, or None when the memory is not to be had.
pub(crate) fn copied(pixels: &[u8]) -> Option<Vec<u8>> {
    if !may_allocate() {
        return None;
    }
    let mut out = Vec::new();
    out.try_reserve_exact(pixels.len()).ok()?;
    out.extend_from_slice(pixels);
    Some(out)
}

/// The transparent pixels of a `width` × `height` bitmap, or None when that
/// is over the limits or the memory is not to be had.
fn zeroed(width: u32, height: u32) -> Option<Vec<u8>> {
    let area = width as u64 * height as u64;
    if area > 0 && (width > MAX_SIDE || height > MAX_SIDE || area > MAX_AREA) {
        return None;
    }
    let len = if area == 0 { 0 } else { area as usize * 4 };
    if len > 0 && !may_allocate() {
        return None;
    }
    zeroed_bytes(len)
}

/// A drawing buffer of `len` zero bytes, or None when the memory is not to be
/// had (the operation that needs it is then left undone).
fn scratch(len: usize) -> Option<Vec<u8>> {
    if len > 0 && !may_allocate() {
        return None;
    }
    zeroed_bytes(len)
}

/// Whether `len` bytes can be had now: asked before pixels a script brought
/// are copied.
fn reservable(len: usize) -> bool {
    may_allocate() && Vec::<u8>::new().try_reserve_exact(len).is_ok()
}

/// The bytes of a buffer a script passes as pixels; a RangeError when there
/// is no memory for the copy.
pub(crate) fn pixel_bytes(realm: &mut Realm, v: &Value) -> JsResult<Vec<u8>> {
    let len = match v.as_object().map(|id| &realm.obj(id).kind) {
        Some(rabbithole_js::ObjectKind::ArrayBuffer(buffer)) => buffer.bytes.borrow().len(),
        Some(rabbithole_js::ObjectKind::TypedArray(view)) => rabbithole_js::builtins::typed_array::typed_array_length(realm, view).saturating_mul(view.kind.element_size()),
        _ => 0,
    };
    if len > 0 && !reservable(len) {
        return Err(realm.throw_range_error("The pixel data could not be allocated."));
    }
    bytes(realm, v)
}

/// `len` zero bytes, in pages the system zeroes as they are first touched (a
/// large bitmap that is barely drawn costs little), or None when the memory
/// is not to be had. (`vec![0; len]` aborts then.)
fn zeroed_bytes(len: usize) -> Option<Vec<u8>> {
    if len == 0 {
        return Some(Vec::new());
    }
    let layout = std::alloc::Layout::array::<u8>(len).ok()?;
    // SAFETY: `layout` has a size above zero.
    let start = unsafe { std::alloc::alloc_zeroed(layout) };
    if start.is_null() {
        return None;
    }
    // SAFETY: the global allocator just gave `len` initialized bytes with the
    // layout a `Vec<u8>` of capacity `len` frees them with.
    Some(unsafe { Vec::from_raw_parts(start, len, len) })
}

rabbithole_tls::thread_local! {
    static FAILING_ALLOCATION: Cell<u32> = const { Cell::new(0) };
}

/// Test hook: the `nth` pixel allocation from now on this thread fails (0:
/// none does).
#[doc(hidden)]
pub fn fail_canvas_allocation(nth: u32) {
    FAILING_ALLOCATION.with(|left| left.set(nth));
}

pub(crate) fn may_allocate() -> bool {
    FAILING_ALLOCATION.with(|left| {
        let now = left.get();
        left.set(now.saturating_sub(1));
        now != 1
    })
}

/// Most memory recorded drawing holds before it is done anyway.
const MAX_QUEUED_BYTES: usize = 32 << 20;

impl Surface {
    /// Bring the budget up to date with the buffer.
    pub(crate) fn recharge(&mut self) {
        if let Some(charge) = self.charge.as_mut() {
            charge.set(self.rgba.len() as u64);
        }
    }

    pub(crate) fn new(width: u32, height: u32) -> Surface {
        let attr = (width, height);
        let (width, height, rgba) = match zeroed(width, height) {
            Some(rgba) => (width, height, rgba),
            None => (0, 0, Vec::new()),
        };
        Surface { owner: 0, charge: None, attr, tainted: false, space: Default::default(), generation: 0, shown: None, width, height, rgba, clips: HashMap::new(), next_clip: 0, queue: Vec::new(), queued_bytes: 0, full_clear: None }
    }

    /// A new, transparent, origin-clean bitmap; recorded drawing is gone.
    fn reset(&mut self, width: u32, height: u32) {
        let (next_clip, space, generation) = (self.next_clip, self.space, self.generation.wrapping_add(1));
        let (owner, charge) = (self.owner, self.charge.take());
        *self = Surface { owner, charge, next_clip, space, generation, ..Surface::new(width, height) };
        self.recharge();
    }

    fn record(&mut self, op: Op) {
        self.queued_bytes += op.bytes();
        self.queue.push(op);
        if self.queued_bytes >= MAX_QUEUED_BYTES {
            self.flush();
        }
    }

    /// Do the recorded drawing.
    pub(crate) fn flush(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        self.queued_bytes = 0;
        for op in std::mem::take(&mut self.queue) {
            draw(self, op);
        }
    }

    /// `clearRect` with device-space path `f` and no clip: when it
    /// clears every pixel completely, the drawing recorded before it
    /// cannot show (clip masks are still made).
    fn clear_all(&mut self, f: &[PathSeg]) -> bool {
        let known = self.full_clear.as_ref().is_some_and(|(k, w, h)| k.as_slice() == f && *w == self.width && *h == self.height);
        if !known {
            if self.width == 0 || self.height == 0 || !rect_covers(f, self.width as f64, self.height as f64) {
                return false;
            }
            let mask = rasterize(&fill_polys(f), FillRule::NonZero, limit(self));
            let all = mask.x0 <= 0 && mask.y0 <= 0 && mask.x0 + mask.width as i32 >= self.width as i32 && mask.y0 + mask.height as i32 >= self.height as i32 && (0..self.height as i32).all(|y| (0..self.width as i32).all(|x| mask.get(x, y) == 255));
            if !all {
                return false;
            }
            self.full_clear = Some((f.to_vec(), self.width, self.height));
        }
        self.queue.retain(|op| matches!(op, Op::Clip { .. } | Op::FreeClip(_)));
        self.queue.push(Op::ClearAll);
        self.queued_bytes = self.queue.iter().map(Op::bytes).sum();
        true
    }
}

impl Op {
    /// About how much memory the call holds.
    fn bytes(&self) -> usize {
        let segs = |s: &Vec<PathSeg>| s.len() * std::mem::size_of::<PathSeg>();
        let src = |s: &Src| match s {
            Src::Pattern { rgba, .. } => rgba.len(),
            Src::Linear { stops, .. } | Src::Radial { stops, .. } | Src::Conic { stops, .. } => stops.len() * 24,
            Src::Solid(_) => 0,
        };
        std::mem::size_of::<Op>()
            + match self {
                Op::Fill { segs: g, src: c, .. } | Op::Stroke { segs: g, src: c, .. } => segs(g) + src(c),
                Op::Clip { segs: g, .. } | Op::Clear { segs: g, .. } => segs(g),
                Op::Put { data, .. } => data.len(),
                Op::DrawImage { data, .. } => data.len(),
                Op::Text { glyphs, src: c, .. } => glyphs.len() * 24 + src(c),
                Op::FreeClip(_) | Op::ClearAll => 0,
            }
    }
}

/// The path `segs` is one axis-aligned rectangle containing
/// [0, w] × [0, h].
fn rect_covers(segs: &[PathSeg], w: f64, h: f64) -> bool {
    let mut pts: Vec<(f64, f64)> = Vec::new();
    for (i, sg) in segs.iter().enumerate() {
        match sg {
            PathSeg::MoveTo(p) if i == 0 => pts.push((p.x as f64, p.y as f64)),
            PathSeg::LineTo(p) if i > 0 => pts.push((p.x as f64, p.y as f64)),
            PathSeg::Close if i + 1 == segs.len() => {}
            _ => return false,
        }
    }
    if pts.len() == 5 && pts[4] == pts[0] {
        pts.pop();
    }
    if pts.len() != 4 {
        return false;
    }
    let aligned = (0..4).all(|i| {
        let (a, b) = (pts[i], pts[(i + 1) % 4]);
        (a.0 == b.0) != (a.1 == b.1)
    });
    let (x0, x1) = pts.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| (lo.min(p.0), hi.max(p.0)));
    let (y0, y1) = pts.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| (lo.min(p.1), hi.max(p.1)));
    aligned && x0 <= 0.0 && y0 <= 0.0 && x1 >= w && y1 >= h
}

/// A drawing call as recorded.
enum Op {
    Fill { segs: Vec<PathSeg>, even: bool, src: Src, p: Params },
    Stroke { segs: Vec<PathSeg>, style: StrokeStyle, m: [f64; 6], src: Src, p: Params },
    Clip { id: u32, segs: Vec<PathSeg>, even: bool, prev: Option<u32> },
    FreeClip(u32),
    Clear { segs: Vec<PathSeg>, p: Params },
    /// Every pixel cleared to transparent black.
    ClearAll,
    Put { data: Vec<u8>, v: [i64; 8] },
    DrawImage { data: Rc<Vec<u8>>, iw: i64, ih: i64, sr: [f64; 4], dr: [f64; 4], m: [f64; 6], smooth: bool, p: Params },
    /// Glyph coverage at device pixel positions (left, top); strokeText
    /// dilates the coverage by `stroke` pixels.
    Text { glyphs: Vec<(std::sync::Arc<GlyphBitmap>, i32, i32)>, stroke: Option<i32>, src: Src, p: Params },
}

#[derive(Default)]
pub struct CanvasStore {
    pub(crate) surfaces: HashMap<u32, Surface>,
    pub(crate) webgl: crate::webgl::WebGlStore,
    next: u32,
    /// The pixel bytes each realm holds in bitmaps and patterns.
    held: HashMap<u64, Rc<Cell<u64>>>,
    /// Bytes the budget gives way by for the running operation, at most as
    /// many as it has: no collection was possible, or one under script kept
    /// too much, so what is charged may be garbage.
    leave: u64,
    /// How each realm's pixels grew since the last collection it saw.
    growth: HashMap<u64, Growth>,
    /// The most budgeted bytes a realm has held (for tests).
    peak: u64,
    /// The growth steps passed (for tests).
    requests: u64,
    /// Pixel bytes of `<canvas>` elements of documents that are gone, since a
    /// collection was last asked for on their account.
    orphaned: u64,
    /// Surfaces whose canvas object was collected, not yet freed.
    dead: Rc<RefCell<Vec<u32>>>,
}

/// Frees a surface once the canvas object holding this is collected. (The
/// collector must not reach into the host state: it only leaves a note.)
pub(crate) struct Releases {
    id: u32,
    dead: Rc<RefCell<Vec<u32>>>,
}

impl Drop for Releases {
    fn drop(&mut self) {
        // At once, so that the pixels of a page that was left do not wait for
        // the next canvas call; noted down if the store is in use.
        let freed = CANVASES.try_with(|st| st.try_borrow_mut().map(|mut st| st.remove(self.id)).is_ok());
        if !matches!(freed, Ok(true)) {
            self.dead.borrow_mut().push(self.id);
        }
    }
}

/// A realm's budgeted bytes added since the last collection it saw, how many
/// collections had started by then, and whether passing the growth step has
/// been counted since.
#[derive(Default)]
struct Growth {
    grown: u64,
    collections: i64,
    requested: bool,
}

/// Bytes counted against a realm's budget for as long as this lives.
pub(crate) struct Charge {
    bytes: u64,
    total: Rc<Cell<u64>>,
}

impl Charge {
    fn set(&mut self, bytes: u64) {
        self.total.set(self.total.get().saturating_sub(self.bytes) + bytes);
        self.bytes = bytes;
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.total.set(self.total.get().saturating_sub(self.bytes));
    }
}

impl CanvasStore {
    pub(crate) fn releases(&self, id: u32) -> Releases {
        Releases { id, dead: self.dead.clone() }
    }

    /// Free the surfaces of collected canvases.
    fn reap(&mut self) {
        let dead = std::mem::take(&mut *self.dead.borrow_mut());
        for id in dead {
            self.remove(id);
        }
    }

    fn remove(&mut self, id: u32) {
        self.surfaces.remove(&id);
        self.webgl.remove(id);
    }

    /// The bytes realm `owner` has charged.
    pub(crate) fn charged(&self, owner: u64) -> u64 {
        self.held.get(&owner).map_or(0, |t| t.get())
    }

    /// The bytes realm `owner` may still take, not counting surface `except`
    /// (the one about to be replaced).
    pub(crate) fn room(&self, owner: u64, except: Option<u32>) -> u64 {
        let replaced = except.and_then(|id| self.surfaces.get(&id)).and_then(|s| s.charge.as_ref()).map_or(0, |c| c.bytes);
        let limit = budget().saturating_add(self.leave);
        limit.saturating_sub(self.charged(owner).saturating_sub(replaced))
    }

    /// Let the budget be passed by so many bytes.
    pub(crate) fn set_leave(&mut self, bytes: u64) {
        self.leave = bytes;
    }

    /// Before `bytes` more for realm `owner`, `collections` having started
    /// so far: how far growth is past the point where a collection is due
    /// (0: not yet; 1: ask for one; 2: collect now).
    pub(crate) fn pressure(&mut self, owner: u64, bytes: u64, collections: i64) -> u8 {
        let charged = self.charged(owner);
        let growth = self.growth.entry(owner).or_default();
        if collections != growth.collections {
            *growth = Growth { collections, ..Growth::default() };
        }
        let due = (charged.saturating_sub(growth.grown) / 2).max(MIN_GROWTH_BYTES);
        let grown = growth.grown.saturating_add(bytes);
        let level = u8::from(grown > due) + u8::from(grown > due.saturating_mul(COLLECT_NOW_STEPS));
        if level == 1 && !std::mem::replace(&mut growth.requested, true) {
            self.requests += 1;
        }
        level
    }

    /// Note what an operation added to (or gave back of) the budgeted bytes.
    pub(crate) fn grew(&mut self, owner: u64, before: u64, now: u64) {
        let growth = self.growth.entry(owner).or_default();
        growth.grown = if now > before { growth.grown.saturating_add(now - before) } else { growth.grown.saturating_sub(before - now) };
        self.peak = self.peak.max(now);
    }

    /// Count `bytes` for realm `owner`, if it has the room.
    fn charge(&mut self, owner: u64, bytes: u64) -> Option<Charge> {
        if bytes > self.room(owner, None) {
            return None;
        }
        let total = self.held.entry(owner).or_default().clone();
        total.set(total.get() + bytes);
        Some(Charge { bytes, total })
    }

    /// The surface of a new canvas, empty when its size cannot be had: a
    /// `budgeted` one (not a `<canvas>`) also when the realm lacks the room.
    fn canvas_surface(&mut self, owner: u64, budgeted: bool, width: u32, height: u32) -> Surface {
        let charge = if budgeted { self.charge(owner, 0) } else { None };
        let fits = !budgeted || byte_len(width, height) <= self.room(owner, None);
        let made = if fits { Surface::new(width, height) } else { Surface::new(0, 0) };
        let mut surface = Surface { owner, charge, attr: (width, height), ..made };
        surface.recharge();
        surface
    }

    /// Give surface `id` a new, clean bitmap of this size.
    fn reset_surface(&mut self, id: u32, width: u32, height: u32) {
        let fits = self.has_room(id, width, height);
        if let Some(s) = self.surfaces.get_mut(&id) {
            if fits {
                s.reset(width, height);
            } else {
                s.reset(0, 0);
                s.attr = (width, height);
            }
        }
    }

    /// Whether surface `id` counts against a budget (not a `<canvas>`).
    pub(crate) fn is_budgeted(&self, id: u32) -> bool {
        self.surfaces.get(&id).is_some_and(|s| s.charge.is_some())
    }

    /// Whether surface `id` may be given a buffer of this size.
    pub(crate) fn has_room(&self, id: u32, width: u32, height: u32) -> bool {
        self.surfaces.get(&id).is_some_and(|s| s.charge.is_none() || byte_len(width, height) <= self.room(s.owner, Some(id)))
    }
}

rabbithole_tls::thread_local! {
    static FALLBACK_FONTS: RefCell<Option<Rc<FontContext>>> = const { RefCell::new(None) };
}

fn fonts() -> Rc<FontContext> {
    if let Some(f) = with_env(|env| env.font_context()) {
        return f;
    }
    FALLBACK_FONTS.with(|f| f.borrow_mut().get_or_insert_with(|| Rc::new(FontContext::new())).clone())
}

/// Access to the canvas store. WebGL canvases whose drawing buffer changed since their
/// surface was last copied are brought up to date first, so every reader sees the
/// current image; the copy is made once however many draws came before.
pub(crate) fn store<R>(f: impl FnOnce(&mut CanvasStore) -> R) -> R {
    store_unsynced(|c| {
        c.webgl.sync_dirty(&mut c.surfaces);
        f(c)
    })
}

/// Rasterises what WebGL deferred for surface `id`, which is about to be read.
fn materialize(id: u32, page_read: bool) {
    store_unsynced(|c| c.webgl.materialize(id, &mut c.surfaces, page_read));
}

/// Access to the canvas store without copying pending WebGL drawing into the surfaces.
/// For the WebGL bridge itself, which is the writer, and for accounts that look at no
/// pixels: an operation on one canvas must not copy the buffers of all the others.
pub(crate) fn store_unsynced<R>(f: impl FnOnce(&mut CanvasStore) -> R) -> R {
    CANVASES.with(|st| {
        let mut st = st.borrow_mut();
        st.reap();
        f(&mut st)
    })
}

/// The host of the document whose nodes have the wrappers `nodes` is gone
/// (a canvas adopted elsewhere is no longer among them). `alone`, its realm
/// (serial `owner`) goes with it, and so does everything it made. A frame's
/// realm stays while something can still run it, and its objects stay usable:
/// the pixels of its `<canvas>` elements wait for the collector, which is
/// asked for once enough of them have piled up.
pub(crate) fn document_gone(realm: &mut Realm, owner: u64, nodes: &[ObjectId], alone: bool) {
    let ids: Vec<u32> = nodes.iter().filter_map(|&n| sources::element_surface(realm, n)).collect();
    let due = store(|st| {
        if alone {
            let gone: Vec<u32> = st.surfaces.iter().filter(|(id, s)| s.owner == owner || ids.contains(id)).map(|(&id, _)| id).collect();
            for id in gone {
                st.remove(id);
            }
            st.held.remove(&owner);
            st.growth.remove(&owner);
            return false;
        }
        st.orphaned += ids.iter().filter_map(|id| st.surfaces.get(id)).map(|s| s.rgba.len() as u64).sum::<u64>();
        let due = st.orphaned >= MIN_GROWTH_BYTES;
        if due {
            st.orphaned = 0;
        }
        due
    });
    if due {
        realm.request_collection();
    }
}

/// Free the surfaces whose canvases have been collected.
pub(crate) fn reap() {
    store_unsynced(|_| ());
}

rabbithole_tls::thread_local! {
    /// One store for all the realms of a thread, with ids that are unique in
    /// it: a canvas adopted into another realm's document keeps its surface.
    static CANVASES: RefCell<CanvasStore> = RefCell::new(CanvasStore::default());
}

fn dnum(realm: &mut Realm, v: &Value, k: &str) -> JsResult<f64> {
    let x = dict_value(realm, v, k)?;
    realm.to_number(x)
}

fn num(realm: &mut Realm, args: &[Value], i: usize) -> JsResult<f64> {
    realm.to_number(arg(args, i))
}

fn bytes(realm: &mut Realm, v: &Value) -> JsResult<Vec<u8>> {
    Ok(crate::fetch::body_bytes_from_value(realm, v)?.0)
}

/// The numbers of an array canvas.js made.
fn array_numbers(realm: &mut Realm, list: ObjectId) -> JsResult<Vec<f64>> {
    if let Some(e) = realm.obj(list).array_elements().filter(|e| !e.is_empty()) {
        return Ok(e.iter().map(|v| v.as_number().unwrap_or(f64::NAN)).collect());
    }
    // (A frozen one keeps its elements as properties.)
    let len = realm.get_str(Value::Object(list), "length")?.as_number().unwrap_or(0.0) as usize;
    (0..len).map(|i| Ok(realm.get_str(Value::Object(list), &i.to_string())?.as_number().unwrap_or(f64::NAN))).collect()
}

/// Numbers of a Float64Array / array argument.
fn floats(realm: &mut Realm, v: &Value) -> JsResult<Vec<f64>> {
    if let Some(list) = v.as_object().filter(|&o| realm.obj(o).is_array()) {
        return array_numbers(realm, list);
    }
    let b = bytes(realm, v)?;
    Ok(b.chunks_exact(8).map(|c| f64::from_le_bytes(c.try_into().unwrap())).collect())
}

// ------------------------------------------------------------------ paths

/// Decode recorded path ops: 0 move(x,y) 1 line(x,y) 2 quad(4) 3 cubic(6) 4 close.
fn decode_path(f: &[f64]) -> Vec<PathSeg> {
    let mut out = Vec::new();
    let mut i = 0;
    let p = |j: usize| Point { x: f[j] as f32, y: f[j + 1] as f32 };
    while i < f.len() {
        match f[i] as u32 {
            0 if i + 2 < f.len() => {
                out.push(PathSeg::MoveTo(p(i + 1)));
                i += 3;
            }
            1 if i + 2 < f.len() => {
                out.push(PathSeg::LineTo(p(i + 1)));
                i += 3;
            }
            2 if i + 4 < f.len() => {
                out.push(PathSeg::QuadTo(p(i + 1), p(i + 3)));
                i += 5;
            }
            3 if i + 6 < f.len() => {
                out.push(PathSeg::CubicTo(p(i + 1), p(i + 3), p(i + 5)));
                i += 7;
            }
            4 => {
                out.push(PathSeg::Close);
                i += 1;
            }
            _ => break,
        }
    }
    out
}

/// Drop the subpath at `from` if it never leaves its first point: it has no line
/// to stroke, so no caps either (HTML "trace a path").
fn drop_point(segs: &mut Vec<PathSeg>, from: usize) {
    let Some(PathSeg::MoveTo(first)) = segs.get(from) else { return };
    let here = |p: &Point| (p.x, p.y) == (first.x, first.y);
    let point = segs[from..].iter().all(|sg| match sg {
        PathSeg::MoveTo(a) | PathSeg::LineTo(a) => here(a),
        PathSeg::QuadTo(a, b) => here(a) && here(b),
        PathSeg::CubicTo(a, b, c) => here(a) && here(b) && here(c),
        PathSeg::Close => true,
        PathSeg::ArcTo { .. } => false,
    });
    if point {
        segs.truncate(from);
    }
}

fn fill_polys(segs: &[PathSeg]) -> Polylines {
    let mut poly = flatten(segs, &rabbithole_gfx::IDENTITY, 0.2);
    // Fills close every subpath.
    for c in &mut poly.contours {
        c.closed = true;
    }
    poly
}

// ------------------------------------------------------------------ paint

/// How source colour is computed per device pixel.
enum Src {
    Solid([f32; 4]),
    Linear { inv: [f64; 6], x0: f64, y0: f64, x1: f64, y1: f64, stops: Vec<(f64, [f32; 4])> },
    Radial { inv: [f64; 6], x0: f64, y0: f64, r0: f64, x1: f64, y1: f64, r1: f64, stops: Vec<(f64, [f32; 4])> },
    Conic { inv: [f64; 6], x: f64, y: f64, angle: f64, stops: Vec<(f64, [f32; 4])> },
    Pattern { inv: [f64; 6], w: u32, h: u32, rgba: Rc<Vec<u8>>, rx: bool, ry: bool },
}

fn invert(m: [f64; 6]) -> [f64; 6] {
    let det = m[0] * m[3] - m[1] * m[2];
    if det == 0.0 {
        return [0.0; 6];
    }
    [m[3] / det, -m[1] / det, -m[2] / det, m[0] / det, (m[2] * m[5] - m[3] * m[4]) / det, (m[1] * m[4] - m[0] * m[5]) / det]
}

fn apply(m: &[f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn stop_color(stops: &[(f64, [f32; 4])], t: f64) -> [f32; 4] {
    if stops.is_empty() {
        return [0.0; 4];
    }
    if t <= stops[0].0 {
        return stops[0].1;
    }
    for w in stops.windows(2) {
        let (o0, c0) = w[0];
        let (o1, c1) = w[1];
        if t <= o1 {
            let f = if o1 == o0 { 1.0 } else { ((t - o0) / (o1 - o0)) as f32 };
            // Interpolate in premultiplied space.
            let a = c0[3] + (c1[3] - c0[3]) * f;
            if a <= 0.0 {
                return [0.0; 4];
            }
            let mut out = [0.0; 4];
            for k in 0..3 {
                out[k] = (c0[k] * c0[3] + (c1[k] * c1[3] - c0[k] * c0[3]) * f) / a;
            }
            out[3] = a;
            return out;
        }
    }
    stops[stops.len() - 1].1
}

impl Src {
    fn at(&self, x: i32, y: i32) -> [f32; 4] {
        let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
        match self {
            Src::Solid(c) => *c,
            Src::Linear { inv, x0, y0, x1, y1, stops } => {
                let (ux, uy) = apply(inv, px, py);
                let (dx, dy) = (x1 - x0, y1 - y0);
                let len = dx * dx + dy * dy;
                let t = if len == 0.0 { 0.0 } else { ((ux - x0) * dx + (uy - y0) * dy) / len };
                stop_color(stops, t)
            }
            Src::Radial { inv, x0, y0, r0, x1, y1, r1, stops } => {
                let (ux, uy) = apply(inv, px, py);
                // Solve for the largest t with r(t) >= 0 whose circle contains the point.
                let (cdx, cdy, dr) = (x1 - x0, y1 - y0, r1 - r0);
                let (pdx, pdy) = (ux - x0, uy - y0);
                let a = cdx * cdx + cdy * cdy - dr * dr;
                let b = pdx * cdx + pdy * cdy + r0 * dr;
                let c = pdx * pdx + pdy * pdy - r0 * r0;
                let t = if a.abs() < 1e-9 {
                    if b == 0.0 {
                        return [0.0; 4];
                    }
                    c / (2.0 * b)
                } else {
                    let disc = b * b - a * c;
                    if disc < 0.0 {
                        return [0.0; 4];
                    }
                    let s = disc.sqrt();
                    let t1 = (b + s) / a;
                    let t2 = (b - s) / a;
                    if r0 + t1 * dr >= 0.0 {
                        t1.max(if r0 + t2 * dr >= 0.0 { t2 } else { t1 })
                    } else if r0 + t2 * dr >= 0.0 {
                        t2
                    } else {
                        return [0.0; 4];
                    }
                };
                stop_color(stops, t)
            }
            Src::Conic { inv, x, y, angle, stops } => {
                let (ux, uy) = apply(inv, px, py);
                let mut t = ((uy - y).atan2(ux - x) - angle) / (2.0 * std::f64::consts::PI);
                t -= t.floor();
                stop_color(stops, t)
            }
            Src::Pattern { inv, w, h, rgba, rx, ry } => {
                let (ux, uy) = apply(inv, px, py);
                let (mut ix, mut iy) = (ux.floor() as i64, uy.floor() as i64);
                let (w, h) = (*w as i64, *h as i64);
                if *rx {
                    ix = ix.rem_euclid(w);
                }
                if *ry {
                    iy = iy.rem_euclid(h);
                }
                if ix < 0 || iy < 0 || ix >= w || iy >= h {
                    return [0.0; 4];
                }
                let i = ((iy * w + ix) * 4) as usize;
                [rgba[i] as f32 / 255.0, rgba[i + 1] as f32 / 255.0, rgba[i + 2] as f32 / 255.0, rgba[i + 3] as f32 / 255.0]
            }
        }
    }
}

fn read_stops(realm: &mut Realm, v: &Value) -> JsResult<Vec<(f64, [f32; 4])>> {
    let f = floats(realm, v)?;
    Ok(f.chunks_exact(5).map(|c| (c[0], [c[1] as f32 / 255.0, c[2] as f32 / 255.0, c[3] as f32 / 255.0, c[4] as f32])).collect())
}

/// Paint descriptor from JS: a colour's array [r, g, b, a], or
/// { kind, ... } (see canvas.js `paintOf`).
fn read_paint(realm: &mut Realm, p: &Value, matrix: [f64; 6]) -> JsResult<(Src, bool)> {
    if let Some(list) = p.as_object().filter(|&o| realm.obj(o).is_array()) {
        let c = array_numbers(realm, list)?;
        let channel = |i: usize| (c.get(i).copied().unwrap_or(0.0) / 255.0) as f32;
        return Ok((Src::Solid([channel(0), channel(1), channel(2), c.get(3).copied().unwrap_or(1.0) as f32]), false));
    }
    let kind = dict_str(realm, p, "kind")?.unwrap_or_default();
    let n = |realm: &mut Realm, k: &str| -> JsResult<f64> {
        let v = dict_value(realm, p, k)?;
        realm.to_number(v)
    };
    let inv = invert(matrix);
    Ok(match kind.as_str() {
        "linear" => (Src::Linear { inv, x0: n(realm, "x0")?, y0: n(realm, "y0")?, x1: n(realm, "x1")?, y1: n(realm, "y1")?, stops: { let s = dict_value(realm, p, "stops")?; read_stops(realm, &s)? } }, false),
        "radial" => (Src::Radial { inv, x0: n(realm, "x0")?, y0: n(realm, "y0")?, r0: n(realm, "r0")?, x1: n(realm, "x1")?, y1: n(realm, "y1")?, r1: n(realm, "r1")?, stops: { let s = dict_value(realm, p, "stops")?; read_stops(realm, &s)? } }, false),
        "conic" => (Src::Conic { inv, x: n(realm, "x0")?, y: n(realm, "y0")?, angle: n(realm, "angle")?, stops: { let s = dict_value(realm, p, "stops")?; read_stops(realm, &s)? } }, false),
        "pattern" => {
            let pattern = dict_value(realm, p, "pattern")?;
            let rep = dict_str(realm, p, "repetition")?.unwrap_or_else(|| "repeat".into());
            // Pattern space = user space × pattern transform.
            let pm = dict_value(realm, p, "matrix")?;
            let pm = if pm.is_object() { let f = floats(realm, &pm)?; [f[0], f[1], f[2], f[3], f[4], f[5]] } else { [1.0, 0.0, 0.0, 1.0, 0.0, 0.0] };
            let full = [matrix[0] * pm[0] + matrix[2] * pm[1], matrix[1] * pm[0] + matrix[3] * pm[1], matrix[0] * pm[2] + matrix[2] * pm[3], matrix[1] * pm[2] + matrix[3] * pm[3], matrix[0] * pm[4] + matrix[2] * pm[5] + matrix[4], matrix[1] * pm[4] + matrix[3] * pm[5] + matrix[5]];
            match sources::pattern_pixels(realm, &pattern) {
                Some((w, h, rgba, tainted)) if w > 0 && h > 0 => (Src::Pattern { inv: invert(full), w, h, rgba, rx: rep == "repeat" || rep == "repeat-x", ry: rep == "repeat" || rep == "repeat-y" }, tainted),
                _ => (Src::Solid([0.0; 4]), false),
            }
        }
        _ => (Src::Solid([0.0; 4]), false),
    })
}

// ------------------------------------------------------------ compositing

/// [`composite`] for source-over.
#[inline]
fn composite_over(d: &mut [u8], s: [f32; 4], cov: f32) {
    let sa = (s[3] * cov).clamp(0.0, 1.0);
    let da = d[3] as f32 / 255.0;
    let fb = 1.0 - sa;
    let oa = (sa + da * fb).min(1.0);
    if oa <= 0.0 {
        d.fill(0);
        return;
    }
    for k in 0..3 {
        let premul = s[k] * sa + d[k] as f32 / 255.0 * da * fb;
        d[k] = ((premul / oa).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    }
    d[3] = (oa * 255.0 + 0.5) as u8;
}

/// [`composite_over`] of a pixel of a picture drawn as it is, all of it
/// covered. `false`: the two mix, which is for the general way.
fn copy_over(d: &mut [u8], s: [u8; 4]) -> bool {
    match (s[3], d[3]) {
        (0, 0) => d.fill(0),
        (0, _) => {}
        (255, _) | (_, 0) => d.copy_from_slice(&s),
        _ => return false,
    }
    true
}

/// Composite one pixel: source colour `s` (straight) with coverage-scaled
/// alpha onto destination `d` (straight u8).
fn composite(d: &mut [u8], s: [f32; 4], cov: f32, op: &str) {
    let sa = (s[3] * cov).clamp(0.0, 1.0);
    let da = d[3] as f32 / 255.0;
    let dc = [d[0] as f32 / 255.0, d[1] as f32 / 255.0, d[2] as f32 / 255.0];
    // Porter-Duff factors (Fa for source, Fb for destination).
    let (fa, fb, blend): (f32, f32, Option<fn(f32, f32) -> f32>) = match op {
        "source-over" => (1.0, 1.0 - sa, None),
        "source-in" => (da, 0.0, None),
        "source-out" => (1.0 - da, 0.0, None),
        "source-atop" => (da, 1.0 - sa, None),
        "destination-over" => (1.0 - da, 1.0, None),
        "destination-in" => (0.0, sa, None),
        "destination-out" => (0.0, 1.0 - sa, None),
        "destination-atop" => (1.0 - da, sa, None),
        "copy" => (1.0, 0.0, None),
        "clear" => (0.0, 0.0, None),
        "xor" => (1.0 - da, 1.0 - sa, None),
        "lighter" => (1.0, 1.0, None),
        "multiply" => (1.0, 1.0 - sa, Some(|cb, cs| cb * cs)),
        "screen" => (1.0, 1.0 - sa, Some(|cb, cs| cb + cs - cb * cs)),
        "overlay" => (1.0, 1.0 - sa, Some(|cb, cs| if cb <= 0.5 { 2.0 * cb * cs } else { 1.0 - 2.0 * (1.0 - cb) * (1.0 - cs) })),
        "darken" => (1.0, 1.0 - sa, Some(|cb: f32, cs: f32| cb.min(cs))),
        "lighten" => (1.0, 1.0 - sa, Some(|cb: f32, cs: f32| cb.max(cs))),
        "color-dodge" => (1.0, 1.0 - sa, Some(|cb, cs| if cb == 0.0 { 0.0 } else if cs >= 1.0 { 1.0 } else { (cb / (1.0 - cs)).min(1.0) })),
        "color-burn" => (1.0, 1.0 - sa, Some(|cb, cs| if cb >= 1.0 { 1.0 } else if cs <= 0.0 { 0.0 } else { 1.0 - ((1.0 - cb) / cs).min(1.0) })),
        "hard-light" => (1.0, 1.0 - sa, Some(|cb, cs| if cs <= 0.5 { 2.0 * cb * cs } else { 1.0 - 2.0 * (1.0 - cb) * (1.0 - cs) })),
        "soft-light" => (1.0, 1.0 - sa, Some(|cb: f32, cs: f32| {
            if cs <= 0.5 {
                cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
            } else {
                let d = if cb <= 0.25 { ((16.0 * cb - 12.0) * cb + 4.0) * cb } else { cb.sqrt() };
                cb + (2.0 * cs - 1.0) * (d - cb)
            }
        })),
        "difference" => (1.0, 1.0 - sa, Some(|cb: f32, cs: f32| (cb - cs).abs())),
        "exclusion" => (1.0, 1.0 - sa, Some(|cb, cs| cb + cs - 2.0 * cb * cs)),
        // Non-separable modes approximated by normal blending.
        _ => (1.0, 1.0 - sa, None),
    };
    let mut cs = [s[0], s[1], s[2]];
    if let Some(f) = blend {
        // Mix the blended colour by the backdrop alpha (B(Cb, Cs) where backdrop exists).
        for k in 0..3 {
            cs[k] = (1.0 - da) * s[k] + da * f(dc[k], s[k]);
        }
    }
    let oa = (sa * fa + da * fb).min(1.0);
    if oa <= 0.0 {
        d.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    for k in 0..3 {
        let premul = cs[k] * sa * fa + dc[k] * da * fb;
        d[k] = ((premul / oa).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    }
    d[3] = (oa * 255.0 + 0.5) as u8;
}

/// Ops that affect pixels outside the source shape (where coverage is 0).
fn unbounded(op: &str) -> bool {
    matches!(op, "source-in" | "source-out" | "destination-in" | "destination-atop" | "copy")
}

const SOURCE_OVER: &str = "source-over";
/// The values of `globalCompositeOperation`.
const OPERATORS: [&str; 27] = [
    "clear", SOURCE_OVER, "source-in", "source-out", "source-atop", "destination-over", "destination-in", "destination-out", "destination-atop",
    "lighter", "copy", "xor", "multiply", "screen", "overlay", "darken", "lighten", "color-dodge", "color-burn", "hard-light", "soft-light",
    "difference", "exclusion", "hue", "saturation", "color", "luminosity",
];

struct DrawParams {
    alpha: f32,
    op: &'static str,
    clip: Option<Rc<Vec<u8>>>,
    shadow: Option<([f32; 4], f64, f64, f64)>,
}

/// Drawing parameters as recorded (the clip is looked up when drawing).
struct Params {
    alpha: f32,
    op: &'static str,
    clip: Option<u32>,
    shadow: Option<([f32; 4], f64, f64, f64)>,
}

impl Params {
    /// Source-over at full opacity, without clip or shadow.
    fn plain() -> Params {
        Params { alpha: 1.0, op: SOURCE_OVER, clip: None, shadow: None }
    }

    fn resolve(&self, s: &Surface) -> DrawParams {
        DrawParams { alpha: self.alpha, op: self.op, clip: self.clip.and_then(|id| s.clips.get(&id).cloned()), shadow: self.shadow }
    }
}

/// Drawing parameters at `args[at..]`: opacity, compositing operator
/// (none: source-over), clip id, and shadow [r, g, b, a, blur, x, y] (see
/// canvas.js `shadowOf`).
fn read_params(realm: &mut Realm, args: &[Value], at: usize) -> JsResult<Params> {
    let alpha = arg(args, at).as_number().unwrap_or(1.0) as f32;
    let op = match arg(args, at + 1) {
        v if v.is_nullish() => SOURCE_OVER,
        v => {
            let name = realm.to_rust_string(v)?;
            OPERATORS.iter().find(|op| **op == name).copied().unwrap_or(SOURCE_OVER)
        }
    };
    let clip = arg(args, at + 2).as_number().map(|id| id as u32);
    let shadow = arg(args, at + 3);
    let shadow = if shadow.is_object() {
        let c = floats(realm, &shadow)?;
        (c.len() >= 7 && c[3] > 0.0 && (c[4] > 0.0 || c[5] != 0.0 || c[6] != 0.0)).then(|| ([(c[0] / 255.0) as f32, (c[1] / 255.0) as f32, (c[2] / 255.0) as f32, c[3] as f32], c[4], c[5], c[6]))
    } else {
        None
    };
    Ok(Params { alpha, op, clip, shadow })
}

/// Each byte of `out` is the largest of `data` (rows of `w`) up to `r` away on
/// both axes: by rows and then by columns, in a time that does not depend on
/// `r`.
fn dilate(data: &[u8], out: &mut [u8], w: usize, r: usize) {
    let h = data.len() / w;
    // The places of values that may still be the largest, falling.
    let mut falling = std::collections::VecDeque::new();
    let mut line = |from: &[u8], put: &mut dyn FnMut(usize, u8)| {
        falling.clear();
        let mut next = 0;
        for i in 0..from.len() {
            while next < from.len() && next <= i.saturating_add(r) {
                while falling.back().is_some_and(|&b: &usize| from[b] <= from[next]) {
                    falling.pop_back();
                }
                falling.push_back(next);
                next += 1;
            }
            while falling.front().is_some_and(|&f| f.saturating_add(r) < i) {
                falling.pop_front();
            }
            put(i, from[falling[0]]);
        }
    };
    for (from, to) in data.chunks_exact(w).zip(out.chunks_exact_mut(w)) {
        line(from, &mut |x, v| to[x] = v);
    }
    let mut column = vec![0; h];
    for x in 0..w {
        for (y, v) in column.iter_mut().enumerate() {
            *v = out[y * w + x];
        }
        line(&column, &mut |y, v| out[y * w + x] = v);
    }
}

/// Paint `src` through a coverage mask onto the surface.
fn paint_mask(s: &mut Surface, mask: &Mask, src: &Src, p: &DrawParams) {
    let w = s.width as i32;
    let h = s.height as i32;
    if let Some((color, blur, ox, oy)) = p.shadow {
        // Shadow: the mask offset and blurred, in the shadow colour.
        // (One that would take too large a mask is not drawn.)
        let pad = (blur * 1.5).ceil().min(1e9) as i64 + 2;
        let (mw, mh) = (mask.width as i64 + 2 * pad, mask.height as i64 + 2 * pad);
        if mw * mh < 64_000_000 {
            let (pad, mw, mh) = (pad as i32, mw as i32, mh as i32);
            let Some(mut data) = scratch((mw * mh) as usize) else { return };
            // The shadow's opacity is the coverage times the source's alpha
            // (transparent gradients and patterns cast no shadow).
            let solid = matches!(src, Src::Solid(_));
            for y in 0..mask.height as i32 {
                for x in 0..mask.width as i32 {
                    let mut v = mask.data[(y * mask.width as i32 + x) as usize];
                    if !solid && v > 0 {
                        let a = src.at(mask.x0 + x, mask.y0 + y)[3];
                        v = (v as f32 * a.clamp(0.0, 1.0)).round() as u8;
                    }
                    data[((y + pad) * mw + x + pad) as usize] = v;
                }
            }
            let r = rabbithole_gfx::raster::blur_radius_for_sigma((blur / 2.0) as f32);
            box_blur(&mut data, mw as usize, mh as usize, r, 3);
            let at = |from: i32, by: f64| (from as i64 - pad as i64 + (by.round() as i64).clamp(-(1 << 30), 1 << 30)).clamp(-(1 << 30), 1 << 30) as i32;
            let sh = Mask { x0: at(mask.x0, ox), y0: at(mask.y0, oy), width: mw as u32, height: mh as u32, data };
            let sp = DrawParams { alpha: p.alpha, op: p.op, clip: p.clip.clone(), shadow: None };
            paint_mask(s, &sh, &Src::Solid(color), &sp);
        }
    }
    let ub = unbounded(p.op);
    let (x0, y0, x1, y1) = if ub { (0, 0, w, h) } else { (mask.x0.max(0), mask.y0.max(0), (mask.x0 + mask.width as i32).min(w), (mask.y0 + mask.height as i32).min(h)) };
    // One colour straight over the bitmap: most drawing.
    if let (Src::Solid(c), SOURCE_OVER, None) = (src, p.op, &p.clip) {
        if x0 >= x1 {
            return;
        }
        let c = [c[0], c[1], c[2], c[3] * p.alpha];
        let len = (x1 - x0) as usize;
        for y in y0..y1 {
            let from = (y - mask.y0) as usize * mask.width as usize + (x0 - mask.x0) as usize;
            let to = (y * w + x0) as usize * 4;
            for (covs, pixels) in mask.data[from..from + len].chunks(16).zip(s.rgba[to..to + len * 4].chunks_mut(64)) {
                // (Much of the box around a stroke is empty.)
                if covs.iter().fold(0, |any, c| any | c) == 0 {
                    continue;
                }
                for (cov, d) in covs.iter().zip(pixels.chunks_exact_mut(4)) {
                    if *cov != 0 {
                        composite_over(d, c, *cov as f32 / 255.0);
                    }
                }
            }
        }
        return;
    }
    for y in y0..y1 {
        for x in x0..x1 {
            let i = (y * w + x) as usize;
            if let Some(c) = &p.clip {
                if c[i] == 0 {
                    continue;
                }
            }
            let mut cov = mask.get(x, y) as f32 / 255.0;
            if let Some(c) = &p.clip {
                cov *= c[i] as f32 / 255.0;
            }
            if cov <= 0.0 && !ub {
                continue;
            }
            let c = if cov > 0.0 { src.at(x, y) } else { [0.0; 4] };
            let mut c = c;
            c[3] *= p.alpha;
            composite(&mut s.rgba[i * 4..i * 4 + 4], c, cov, p.op);
        }
    }
}

fn limit(s: &Surface) -> (i32, i32, i32, i32) {
    (0, 0, s.width as i32, s.height as i32)
}

/// The area to rasterize a shape in: the canvas, extended to where parts
/// of the shape outside it cast their shadow onto it.
fn limit_with_shadow(s: &Surface, p: &DrawParams) -> (i32, i32, i32, i32) {
    let (x0, y0, x1, y1) = limit(s);
    let Some((_, blur, ox, oy)) = p.shadow else { return (x0, y0, x1, y1) };
    if !(ox.abs() < 16384.0 && oy.abs() < 16384.0 && blur < 1024.0) {
        return (x0, y0, x1, y1);
    }
    let pad = (blur * 1.5).ceil() as i32 + 2;
    let (ox, oy) = (ox.round() as i32, oy.round() as i32);
    (x0.min(x0 - ox - pad), y0.min(y0 - oy - pad), x1.max(x1 - ox + pad), y1.max(y1 - oy + pad))
}

/// Do one recorded drawing call.
fn draw(s: &mut Surface, op: Op) {
    match op {
        Op::Fill { segs, even, src, p } => {
            let p = p.resolve(s);
            let mask = rasterize(&fill_polys(&segs), if even { FillRule::EvenOdd } else { FillRule::NonZero }, limit_with_shadow(s, &p));
            paint_mask(s, &mask, &src, &p);
        }
        Op::Stroke { segs, style, m, src, p } => {
            let p = p.resolve(s);
            let inv = invert(m);
            let mut user = Vec::with_capacity(segs.len());
            let map = |pt: &Point, mm: &[f64; 6]| {
                let (x, y) = apply(mm, pt.x as f64, pt.y as f64);
                Point { x: x as f32, y: y as f32 }
            };
            // Where the last subpath begins.
            let mut from = 0;
            for sg in &segs {
                if let PathSeg::MoveTo(_) = sg {
                    drop_point(&mut user, from);
                    from = user.len();
                }
                user.push(match sg {
                    PathSeg::MoveTo(a) => PathSeg::MoveTo(map(a, &inv)),
                    PathSeg::LineTo(a) => PathSeg::LineTo(map(a, &inv)),
                    PathSeg::QuadTo(a, b) => PathSeg::QuadTo(map(a, &inv), map(b, &inv)),
                    PathSeg::CubicTo(a, b, c) => PathSeg::CubicTo(map(a, &inv), map(b, &inv), map(c, &inv)),
                    other => other.clone(),
                });
            }
            drop_point(&mut user, from);
            let outline = rabbithole_gfx::canvas_ext::stroke_outline(&user, &style);
            let mut dev = Polylines::default();
            for c in outline.contours {
                let pts = c.points.iter().map(|pt| map(pt, &m)).collect();
                dev.contours.push(rabbithole_gfx::path::Contour { points: pts, closed: true });
            }
            let mask = rasterize(&dev, FillRule::NonZero, limit_with_shadow(s, &p));
            paint_mask(s, &mask, &src, &p);
        }
        Op::Clip { id, segs, even, prev } => {
            let mask = rasterize(&fill_polys(&segs), if even { FillRule::EvenOdd } else { FillRule::NonZero }, limit(s));
            let (w, h) = (s.width as i32, s.height as i32);
            let Some(mut full) = scratch((w * h) as usize) else { return };
            let prev = prev.and_then(|id| s.clips.get(&id).cloned());
            for y in mask.y0.max(0)..(mask.y0 + mask.height as i32).min(h) {
                for x in mask.x0.max(0)..(mask.x0 + mask.width as i32).min(w) {
                    let i = (y * w + x) as usize;
                    let mut v = mask.get(x, y);
                    if let Some(p) = &prev {
                        v = ((v as u32 * p[i] as u32) / 255) as u8;
                    }
                    full[i] = v;
                }
            }
            s.clips.insert(id, Rc::new(full));
        }
        Op::FreeClip(id) => {
            s.clips.remove(&id);
        }
        Op::Clear { segs, p } => {
            let p = p.resolve(s);
            let mask = rasterize(&fill_polys(&segs), FillRule::NonZero, limit(s));
            let w = s.width as i32;
            for y in mask.y0.max(0)..(mask.y0 + mask.height as i32).min(s.height as i32) {
                for x in mask.x0.max(0)..(mask.x0 + mask.width as i32).min(w) {
                    let i = (y * w + x) as usize;
                    let mut cov = mask.get(x, y) as f32 / 255.0;
                    if let Some(c) = &p.clip {
                        cov *= c[i] as f32 / 255.0;
                    }
                    if cov <= 0.0 {
                        continue;
                    }
                    let px = &mut s.rgba[i * 4..i * 4 + 4];
                    px[3] = (px[3] as f32 * (1.0 - cov)) as u8;
                    if px[3] == 0 {
                        px.copy_from_slice(&[0, 0, 0, 0]);
                    }
                }
            }
        }
        Op::ClearAll => s.rgba.fill(0),
        Op::Put { data, v } => {
            let [iw, ih, dx, dy, rx, ry, rw, rh] = v;
            for y in ry.max(0)..(ry + rh).min(ih) {
                let yy = dy + y;
                if yy < 0 || yy >= s.height as i64 {
                    continue;
                }
                for x in rx.max(0)..(rx + rw).min(iw) {
                    let xx = dx + x;
                    if xx < 0 || xx >= s.width as i64 {
                        continue;
                    }
                    let si = ((y * iw + x) * 4) as usize;
                    let di = ((yy * s.width as i64 + xx) * 4) as usize;
                    if si + 4 <= data.len() {
                        s.rgba[di..di + 4].copy_from_slice(&data[si..si + 4]);
                    }
                }
            }
        }
        Op::DrawImage { data, iw, ih, sr, dr, m, smooth, p } => {
            let p = p.resolve(s);
            let (dx, dy, dw, dh) = (dr[0], dr[1], dr[2], dr[3]);
            let corners = [(dx, dy), (dx + dw, dy), (dx + dw, dy + dh), (dx, dy + dh)];
            let pts: Vec<Point> = corners.iter().map(|(x, y)| { let (a, b) = apply(&m, *x, *y); Point { x: a as f32, y: b as f32 } }).collect();
            let poly = Polylines { contours: vec![rabbithole_gfx::path::Contour { points: pts, closed: true }] };
            let mask = rasterize(&poly, FillRule::NonZero, limit(s));
            let inv = invert(m);
            let img = data;
            let (sx, sy, sw, sh) = (sr[0], sr[1], sr[2], sr[3]);
            // Map device → user → image space.
            let full = {
                // image coord = (user - d) * s/d + s0
                let ax = sw / dw;
                let ay = sh / dh;
                [inv[0] * ax, inv[1] * ay, inv[2] * ax, inv[3] * ay, (inv[4] - dx) * ax + sx, (inv[5] - dy) * ay + sy]
            };
            let src = ImageSrc { inv: full, w: iw, h: ih, rgba: img, smooth, bounds: (sx, sy, sx + sw, sy + sh) };
            let ub = unbounded(p.op);
            // The image's shadow: its alpha over the destination quad
            // (including parts outside the canvas that cast it inside).
            if p.shadow.is_some() && !ub {
                let shape = rasterize(&poly, FillRule::NonZero, limit_with_shadow(s, &p));
                let mut data = shape.data.clone();
                for yy in 0..shape.height as i32 {
                    for xx in 0..shape.width as i32 {
                        let k = (yy * shape.width as i32 + xx) as usize;
                        if data[k] > 0 {
                            let a = src.at(shape.x0 + xx, shape.y0 + yy)[3];
                            data[k] = (data[k] as f32 * a.clamp(0.0, 1.0)).round() as u8;
                        }
                    }
                }
                let alpha_mask = Mask { x0: shape.x0, y0: shape.y0, width: shape.width, height: shape.height, data };
                paint_mask(s, &alpha_mask, &Src::Solid([0.0, 0.0, 0.0, 0.0]), &p);
            }
            let w = s.width as i32;
            let (x0, y0, x1, y1) = if ub { (0, 0, w, s.height as i32) } else { (mask.x0.max(0), mask.y0.max(0), (mask.x0 + mask.width as i32).min(w), (mask.y0 + mask.height as i32).min(s.height as i32)) };
            let over = p.op == SOURCE_OVER;
            let shift = if over && p.alpha == 1.0 { src.whole_shift() } else { None };
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = (y * w + x) as usize;
                    if let Some((dx, dy)) = shift {
                        if mask.get(x, y) == 255 && p.clip.as_ref().is_none_or(|c| c[i] == 255)
                            && copy_over(&mut s.rgba[i * 4..i * 4 + 4], src.bytes(x as i64 + dx, y as i64 + dy))
                        {
                            continue;
                        }
                    }
                    let mut cov = mask.get(x, y) as f32 / 255.0;
                    if let Some(c) = &p.clip {
                        if c[i] == 0 {
                            continue;
                        }
                        cov *= c[i] as f32 / 255.0;
                    }
                    if cov <= 0.0 && !ub {
                        continue;
                    }
                    // (Unbounded operators clear what the image does not cover.)
                    let mut c = if cov > 0.0 { src.at(x, y) } else { [0.0; 4] };
                    c[3] *= p.alpha;
                    let d = &mut s.rgba[i * 4..i * 4 + 4];
                    if over { composite_over(d, c, cov) } else { composite(d, c, cov, p.op) }
                }
            }
        }
        Op::Text { glyphs, stroke, src, p } => {
            let p = p.resolve(s);
            let w = s.width as i32;
            let h = s.height as i32;
            // The rows of coverage inside the canvas: (x, y, coverage).
            let rows = || {
                glyphs.iter().flat_map(|(bm, left, top)| {
                    let (x0, x1) = ((-*left).max(0), (bm.width as i32).min(w.saturating_sub(*left)));
                    let (y0, y1) = ((-*top).max(0), (bm.height as i32).min(h.saturating_sub(*top)));
                    (y0..if x0 < x1 { y1 } else { y0 }).map(move |y| (left + x0, top + y, &bm.coverage[(y * bm.width as i32 + x0) as usize..][..(x1 - x0) as usize]))
                })
            };
            // The bounds of what is covered.
            let mut bb = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
            for (x, y, row) in rows() {
                if let (Some(a), Some(b)) = (row.iter().position(|&c| c != 0), row.iter().rposition(|&c| c != 0)) {
                    bb = (bb.0.min(x + a as i32), bb.1.min(y), bb.2.max(x + b as i32), bb.3.max(y));
                }
            }
            if bb.0 > bb.2 {
                return;
            }
            let (mw, mh) = ((bb.2 - bb.0 + 1) as u32, (bb.3 - bb.1 + 1) as u32);
            let Some(mut data) = scratch((mw * mh) as usize) else { return };
            for (x, y, row) in rows() {
                // (Outside the bounds there is only zero coverage.)
                let (a, b) = ((bb.0 - x).max(0), (bb.2 + 1 - x).min(row.len() as i32));
                if y < bb.1 || y > bb.3 || a >= b {
                    continue;
                }
                let at = (y - bb.1) as usize * mw as usize + (x + a - bb.0) as usize;
                for (d, &c) in data[at..].iter_mut().zip(&row[a as usize..b as usize]) {
                    *d = (*d).max(c);
                }
            }
            if let Some(r) = stroke {
                // strokeText: outline = dilated coverage minus the glyph interior.
                let Some(mut out) = scratch(data.len()) else { return };
                dilate(&data, &mut out, mw as usize, r as usize);
                for (out, inner) in out.iter_mut().zip(&data) {
                    *out = out.saturating_sub(inner / 2);
                }
                data = out;
            }
            let mask = Mask { x0: bb.0, y0: bb.1, width: mw, height: mh, data };
            paint_mask(s, &mask, &src, &p);
        }
    }
}

// ------------------------------------------------------------- natives

fn with_surface<R>(realm: &mut Realm, id: &Value, f: impl FnOnce(&mut Realm, &mut Surface) -> JsResult<R>) -> JsResult<R> {
    let owner = id;
    let id = sources::surface_id(realm, owner)?;
    materialize(id, true);
    crate::webgl::notice_loss(realm, owner);
    let surface = store(|st| st.surfaces.remove(&id));
    let Some(mut s) = surface else { return Err(realm.throw_type_error("canvas surface is gone")) };
    let r = f(realm, &mut s);
    store(|st| st.surfaces.insert(id, s));
    r
}

/// `canvasFreeClip(id, clipId)`: drop a clip mask no state refers to.
fn canvas_free_clip(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let clip = num(realm, args, 1)? as u32;
    with_surface(realm, &arg(args, 0), |_, s| {
        s.record(Op::FreeClip(clip));
        Ok(Value::Undefined)
    })
}

/// Record a drawing call on the 2D canvas `v`.
fn record(realm: &mut Realm, v: &Value, tainted: bool, op: Op) -> JsResult<Value> {
    let id = sources::surface_id(realm, v)?;
    let done = store(|st| st.surfaces.get_mut(&id).map(|s| {
        s.tainted |= tainted;
        s.record(op);
    }));
    match done {
        Some(()) => Ok(Value::Undefined),
        None => Err(realm.throw_type_error("canvas surface is gone")),
    }
}

/// `canvasCopyState(state)`: an object with the same properties, for `save()`.
fn copy_state(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(state) = arg(args, 0).as_object() else { return Err(realm.throw_type_error("Illegal invocation")) };
    let copy = realm.new_object();
    let props = realm.obj(state).props.clone();
    realm.obj_mut(copy).props = props;
    Ok(Value::Object(copy))
}

/// `canvasFill(canvas, path, pathMatrix, evenOdd, paint, matrix, ...params)`:
/// `pathMatrix` maps a path in user space (a `Path2D`), none for one in
/// device space.
fn canvas_fill(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let segs = path::segments(realm, &arg(args, 1), &arg(args, 2))?;
    let even = realm.to_boolean(&arg(args, 3));
    let m = matrix(realm, &arg(args, 5));
    let (src, tainted) = read_paint(realm, &arg(args, 4), m)?;
    let p = read_params(realm, args, 6)?;
    record(realm, &arg(args, 0), tainted, Op::Fill { segs, even, src, p })
}

fn read_stroke(realm: &mut Realm, v: &Value) -> JsResult<StrokeStyle> {
    let width = dnum(realm, v, "width")? as f32;
    let cap = match dict_str(realm, v, "cap")?.as_deref() {
        Some("round") => LineCap::Round,
        Some("square") => LineCap::Square,
        _ => LineCap::Butt,
    };
    let join = match dict_str(realm, v, "join")?.as_deref() {
        Some("round") => LineJoin::Round,
        Some("bevel") => LineJoin::Bevel,
        _ => LineJoin::Miter,
    };
    let miter_limit = dnum(realm, v, "miter")? as f32;
    let dashes = dict_value(realm, v, "dashes")?;
    let dashes: Vec<f32> = if dashes.is_object() { floats(realm, &dashes)?.into_iter().map(|d| d as f32).collect() } else { Vec::new() };
    let dash_offset = dnum(realm, v, "dashOffset")? as f32;
    Ok(StrokeStyle { width, cap, join, miter_limit, dashes, dash_offset, path_length: None })
}

/// `canvasStroke(canvas, path, pathMatrix, stroke, paint, matrix, ...params)`:
/// the stroke geometry is computed in user space through the inverse
/// transform so line widths follow the transform.
fn canvas_stroke(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let segs = path::segments(realm, &arg(args, 1), &arg(args, 2))?;
    let style = read_stroke(realm, &arg(args, 3))?;
    let m = matrix(realm, &arg(args, 5));
    let (src, tainted) = read_paint(realm, &arg(args, 4), m)?;
    let p = read_params(realm, args, 6)?;
    record(realm, &arg(args, 0), tainted, Op::Stroke { segs, style, m, src, p })
}

/// `canvasClip(canvas, path, pathMatrix, evenOdd, previousClipId|null)` → clip id.
fn canvas_clip(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let segs = path::segments(realm, &arg(args, 1), &arg(args, 2))?;
    let even = realm.to_boolean(&arg(args, 3));
    let prev = arg(args, 4).as_number().map(|id| id as u32);
    with_surface(realm, &arg(args, 0), |_, s| {
        s.next_clip += 1;
        let id = s.next_clip;
        s.record(Op::Clip { id, segs, even, prev });
        Ok(Value::Number(id as f64))
    })
}

/// `canvasClear(canvas, path, clipId|null)`: clear to transparent black
/// within the (device-space) path, honouring the clip.
fn canvas_clear(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let segs = path::segments(realm, &arg(args, 1), &Value::Undefined)?;
    let clip = arg(args, 2).as_number().map(|id| id as u32);
    with_surface(realm, &arg(args, 0), |_, s| {
        if clip.is_some() || !s.clear_all(&segs) {
            s.record(Op::Clear { segs, p: Params { clip, ..Params::plain() } });
        }
        Ok(Value::Undefined)
    })
}

/// `canvasPutImageData(id, data, w, h, dx, dy, dirtyX, dirtyY, dirtyW, dirtyH)`
fn canvas_put(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let data = pixel_bytes(realm, &arg(args, 1))?;
    let v: Vec<i64> = (2..10).map(|i| num(realm, args, i).map(|n| n as i64)).collect::<JsResult<_>>()?;
    let v: [i64; 8] = v.try_into().expect("eight numbers");
    with_surface(realm, &arg(args, 0), |_, s| {
        s.record(Op::Put { data, v });
        Ok(Value::Undefined)
    })
}

struct ImageSrc {
    inv: [f64; 6],
    w: i64,
    h: i64,
    rgba: Rc<Vec<u8>>,
    smooth: bool,
    bounds: (f64, f64, f64, f64),
}

impl ImageSrc {
    /// Where the picture is only moved, by whole pixels: by how many.
    fn whole_shift(&self) -> Option<(i64, i64)> {
        let [a, b, c, d, e, f] = self.inv;
        let whole = |v: f64| v.fract() == 0.0 && v.abs() < 1e9;
        ((a, b, c, d) == (1.0, 0.0, 0.0, 1.0) && whole(e) && whole(f)).then_some((e as i64, f as i64))
    }
    fn texel(&self, x: i64, y: i64) -> [f32; 4] {
        self.bytes(x, y).map(|c| c as f32 / 255.0)
    }
    fn bytes(&self, x: i64, y: i64) -> [u8; 4] {
        let (x0, y0, x1, y1) = self.bounds;
        let x = x.clamp((x0.floor() as i64).max(0), (x1.ceil() as i64 - 1).min(self.w - 1));
        let y = y.clamp((y0.floor() as i64).max(0), (y1.ceil() as i64 - 1).min(self.h - 1));
        let i = ((y * self.w + x) * 4) as usize;
        let r = &self.rgba;
        [r[i], r[i + 1], r[i + 2], r[i + 3]]
    }
    fn at(&self, x: i32, y: i32) -> [f32; 4] {
        let (u, v) = apply(&self.inv, x as f64 + 0.5, y as f64 + 0.5);
        if !self.smooth {
            return self.texel(u.floor() as i64, v.floor() as i64);
        }
        // Bilinear in premultiplied space.
        let (fu, fv) = (u - 0.5, v - 0.5);
        let (x0, y0) = (fu.floor() as i64, fv.floor() as i64);
        let (tx, ty) = ((fu - x0 as f64) as f32, (fv - y0 as f64) as f32);
        let mut acc = [0.0f32; 4];
        for (dx, dy, wgt) in [(0, 0, (1.0 - tx) * (1.0 - ty)), (1, 0, tx * (1.0 - ty)), (0, 1, (1.0 - tx) * ty), (1, 1, tx * ty)] {
            let t = self.texel(x0 + dx, y0 + dy);
            for k in 0..3 {
                acc[k] += t[k] * t[3] * wgt;
            }
            acc[3] += t[3] * wgt;
        }
        if acc[3] > 0.0 {
            for k in 0..3 {
                acc[k] /= acc[3];
            }
        }
        acc
    }
}

/// Parse a CSS `font` shorthand: (size px, family, weight, italic).
fn parse_font(font: &str) -> Option<rabbithole_style::cascade::ResolvedFontShorthand> {
    parse_font_with_base(font, 16.0)
}

/// Parse a CSS font shorthand for canvas with relative sizes (em, %)
/// resolved against `base` px (the canvas element's font size, else the
/// default 10px).
fn parse_font_with_base(font: &str, base: f32) -> Option<rabbithole_style::cascade::ResolvedFontShorthand> {
    // Viewport units have no viewport here. Do not borrow another
    // document's unit TLS.
    let mut parent = rabbithole_style::ComputedStyle::initial();
    parent.font_size = base;
    let context = rabbithole_style::values::LengthContext { zoom: 1.0,
        font_size: base, root_font_size: 16.0, viewport_w: 0.0, viewport_h: 0.0,
        ch: 0.5, ex: 0.5, ic: 1.0, lh: base * 1.2,
    };
    let tokens = rabbithole_css::Tokenizer::tokenize(font);
    rabbithole_style::cascade::resolve_font_shorthand(&tokens, &parent, &context)
}

pub(crate) fn resolve_font(fc: &FontContext, font: &str) -> Option<(f32, rabbithole_gfx::FontId)> {
    use rabbithole_style::cascade::FontFamilyName;
    let parsed = parse_font(font)?;
    for family in &parsed.families {
        let selected = match family {
            FontFamilyName::Named(name) => fc.select_exact_family(name, parsed.weight, parsed.italic),
            FontFamilyName::Generic(name) => Some(fc.select_generic_family(name, parsed.weight, parsed.italic)),
        };
        if let Some(font) = selected { return Some((parsed.size, font)); }
    }
    Some((parsed.size, fc.select(rabbithole_gfx::Family::Sans, parsed.weight, parsed.italic)))
}

/// Fonts resolved for one selection of faces.
struct ResolvedFonts {
    context: std::rc::Weak<FontContext>,
    generation: (u64, u64),
    fonts: HashMap<String, Option<(f32, rabbithole_gfx::FontId)>>,
}

/// [`resolve_font`], remembered while the same faces can be selected: text
/// calls name the same few fonts over and over.
fn resolved_font(fc: &Rc<FontContext>, font: &str) -> Option<(f32, rabbithole_gfx::FontId)> {
    const MOST: usize = 64;
    rabbithole_tls::thread_local! {
        static RESOLVED: RefCell<Option<ResolvedFonts>> = const { RefCell::new(None) };
    }
    let generation = fc.selection_generation();
    let current = |r: &ResolvedFonts| r.generation == generation && std::ptr::eq(r.context.as_ptr(), Rc::as_ptr(fc));
    if let Some(found) = RESOLVED.with(|r| r.borrow().as_ref().filter(|r| current(r)).and_then(|r| r.fonts.get(font).copied())) {
        return found;
    }
    let found = resolve_font(fc, font);
    // (Selecting may have loaded faces.)
    if fc.selection_generation() == generation {
        RESOLVED.with(|r| {
            let mut r = r.borrow_mut();
            let r = match r.take() {
                Some(kept) if current(&kept) && kept.fonts.len() < MOST => r.insert(kept),
                _ => r.insert(ResolvedFonts { context: Rc::downgrade(fc), generation, fonts: HashMap::new() }),
            };
            r.fonts.insert(font.to_string(), found);
        });
    }
    found
}

/// `canvasAddFont(family, weight, italic, bytes)`: a web font for canvas
/// text where no style engine loads them (workers' FontFaceSet).
fn canvas_add_font(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let family = arg_str(realm, args, 0)?;
    let weight = realm.to_number(arg(args, 1))?.clamp(1.0, 1000.0) as u16;
    let italic = realm.to_boolean(&arg(args, 2));
    let bytes = bytes(realm, &arg(args, 3))?;
    Ok(Value::Bool(fonts().add_font_data(&family, weight, italic, &bytes).is_some()))
}

fn canvas_valid_font(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let font = arg_str(realm, args, 0)?;
    Ok(Value::Bool(parse_font(&font).is_some()))
}

/// CSS serialization of a family name: an identifier sequence when it
/// can be one, else a string.
fn serialize_family(name: &str) -> String {
    let ident = |w: &str| {
        let mut chars = w.chars();
        let first_ok = match chars.next() {
            Some(c) if c.is_ascii_alphabetic() || c == '_' || !c.is_ascii() => true,
            Some('-') => w.chars().nth(1).is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '-' || !c.is_ascii()),
            _ => false,
        };
        first_ok && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || !c.is_ascii())
    };
    let generic = ["serif", "sans-serif", "monospace", "cursive", "fantasy", "system-ui", "ui-serif", "ui-sans-serif", "ui-monospace", "ui-rounded", "emoji", "math", "fangsong"];
    let reserved = ["inherit", "initial", "unset", "revert", "revert-layer", "default"];
    let any = |list: &[&str], w: &str| list.iter().any(|k| k.eq_ignore_ascii_case(w));
    let words: Vec<&str> = name.split(' ').collect();
    if !name.is_empty() && words.iter().all(|w| ident(w) && !any(&reserved, w)) && !any(&generic, words[0]) {
        return name.to_string();
    }
    let mut out = String::from("\"");
    for c in name.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\{:x} ", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `canvasSerializeFont(font, basePx)`: the serialized computed font of a
/// valid canvas font shorthand (style, small-caps, weight, width, size in
/// px and families; no line-height), or null when invalid.
/// `canvasInheritedRtl(canvas)`: whether the nearest `dir` attribute on
/// the element or an ancestor says `rtl` (one native call per text
/// operation instead of a script walk over the ancestors).
fn canvas_inherited_rtl(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Bool(false)) };
    let rtl = with_doc(n.doc, |doc| {
        let mut cur = Some(n.node);
        while let Some(node) = cur {
            if let Some(d) = doc.attr(node, "dir") {
                return d.trim_matches(|c: char| c.is_ascii_whitespace()).eq_ignore_ascii_case("rtl");
            }
            cur = doc.parent(node);
        }
        false
    });
    Ok(Value::Bool(rtl))
}

/// Is `math` the size of the shorthand `font`, and not its family?
fn math_size(font: &str) -> bool {
    use rabbithole_css::Token;
    let mut tokens = rabbithole_css::Tokenizer::tokenize(font).into_iter().filter(|t| *t != Token::Whitespace).peekable();
    while let Some(token) = tokens.next() {
        if matches!(&token, Token::Ident(k) if k.eq_ignore_ascii_case("math")) {
            return matches!(tokens.peek(), Some(Token::Ident(_) | Token::String(_) | Token::Delim('/')));
        }
    }
    false
}

fn canvas_serialize_font(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    use rabbithole_style::cascade::FontFamilyName;
    let font = arg_str(realm, args, 0)?;
    let base = match arg(args, 1).v() {
        // (Without a document, the size `math` is `medium`.)
        V::Undefined if math_size(&font) => 16.0,
        V::Undefined => 10.0,
        _ => realm.to_number(arg(args, 1))? as f32,
    };
    let base = if base.is_finite() && base > 0.0 { base } else { 10.0 };
    let Some(f) = parse_font_with_base(font.trim(), base) else { return Ok(Value::Null) };
    let mut parts: Vec<String> = Vec::new();
    if f.italic {
        parts.push("italic".into());
    }
    if f.small_caps {
        parts.push("small-caps".into());
    }
    if f.weight != 400 {
        parts.push(f.weight.to_string());
    }
    if let Some(stretch) = f.stretch.filter(|s| *s != 100) {
        let kw = match stretch {
            50 => "ultra-condensed", 62 => "extra-condensed", 75 => "condensed", 87 => "semi-condensed",
            112 => "semi-expanded", 125 => "expanded", 150 => "extra-expanded", 200 => "ultra-expanded",
            _ => "",
        };
        if !kw.is_empty() {
            parts.push(kw.into());
        }
    }
    parts.push(format!("{}px", rabbithole_js::value::number_to_string(f.size as f64)));
    let families: Vec<String> = f.families.iter().map(|fam| match fam {
        FontFamilyName::Named(n) => serialize_family(n),
        FontFamilyName::Generic(g) => g.to_ascii_lowercase(),
    }).collect();
    Ok(Value::str(&format!("{} {}", parts.join(" "), families.join(", "))))
}

/// `canvasMeasureText(text, font, letterSpacing, wordSpacing, noKerning)` →
/// [width, ascent, descent, fontAscent, fontDescent, inkLeft, inkRight, size].
fn canvas_measure(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    let font = arg_str(realm, args, 1)?;
    let (letter, word) = (num(realm, args, 2).unwrap_or(0.0) as f32, num(realm, args, 3).unwrap_or(0.0) as f32);
    let fc = fonts();
    let (size, fid) = resolved_font(&fc, &font).ok_or_else(|| realm.throw_type_error("invalid Canvas font shorthand"))?;
    let no_kern = num(realm, args, 4).unwrap_or(0.0) != 0.0;
    let glyphs = spaced_glyphs(&fc, fid, size, &text, letter, word, no_kern);
    let width = glyphs.last().map(|g| g.x + g.advance).unwrap_or(0.0);
    let lm = fc.metrics(fid, size);
    let (mut asc, mut desc) = (0.0f32, 0.0f32);
    // Horizontal ink extent (glyphs without ink, like spaces, have none).
    let (mut left, mut right) = (f32::INFINITY, f32::NEG_INFINITY);
    for g in &glyphs {
        let b = fc.rasterize(g.font, g.glyph, size);
        if b.width == 0 || b.height == 0 {
            continue;
        }
        asc = asc.max(b.top as f32 + g.dy);
        desc = desc.max(b.height as f32 - b.top as f32 - g.dy);
        left = left.min(g.x + g.dx + b.left as f32);
        right = right.max(g.x + g.dx + b.left as f32 + b.width as f32);
    }
    if !left.is_finite() {
        (left, right) = (0.0, 0.0);
    }
    Ok(realm.new_array_value([width, asc, desc, lm.ascent, lm.descent, left, right, size].into_iter().map(|n| Value::Number(n as f64)).collect()))
}

/// Shape `text` with CSS letter-spacing (after every character) and
/// word-spacing (after every space), in px at `size`.
fn spaced_glyphs(fc: &FontContext, fid: rabbithole_gfx::FontId, size: f32, text: &str, letter: f32, word: f32, no_kerning: bool) -> Vec<rabbithole_gfx::ShapedGlyph> {
    let letter = if letter.is_finite() { letter } else { 0.0 };
    let word = if word.is_finite() { word } else { 0.0 };
    let features = rabbithole_gfx::ShapeFeatures { no_ligatures: letter.abs() > 0.001, no_kerning };
    let mut glyphs = fc.shape_with(fid, size, text, letter, features);
    if word != 0.0 {
        let mut extra = 0.0;
        for g in glyphs.iter_mut() {
            g.x += extra;
            if text[g.byte_index..].starts_with(' ') {
                g.advance += word;
                extra += word;
            }
        }
    }
    glyphs
}

/// `canvasFillText(canvas, text, x, y, font, paint, matrix, strokeWidth,
/// letterSpacing, wordSpacing, noKerning, ...params)`
/// (x, y = user-space position of the alphabetic baseline start).
fn canvas_fill_text(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 1)?;
    let (x, y) = (num(realm, args, 2)?, num(realm, args, 3)?);
    let font = arg_str(realm, args, 4)?;
    let m = matrix(realm, &arg(args, 6));
    let (src, tainted) = read_paint(realm, &arg(args, 5), m)?;
    let p = read_params(realm, args, 11)?;
    let stroke_w = num(realm, args, 7).unwrap_or(0.0);
    let fc = fonts();
    let (size, fid) = resolved_font(&fc, &font).ok_or_else(|| realm.throw_type_error("invalid Canvas font shorthand"))?;
    let scale = (m[0] * m[3] - m[1] * m[2]).abs().sqrt().max(0.01);
    let dev_size = (size as f64 * scale) as f32;
    let (letter, word) = (num(realm, args, 8).unwrap_or(0.0) * scale, num(realm, args, 9).unwrap_or(0.0) * scale);
    let no_kern = num(realm, args, 10).unwrap_or(0.0) != 0.0;
    let glyphs = spaced_glyphs(&fc, fid, dev_size, &text, letter as f32, word as f32, no_kern);
    let (ox, oy) = apply(&m, x, y);
    // Glyphs are rasterized axis-aligned at the transformed size and
    // positioned along the transformed baseline (with the fonts of
    // this call).
    let dir = ((m[0] / scale), (m[1] / scale));
    let placed = glyphs
        .iter()
        .map(|g| {
            let bm = fc.rasterize(g.font, g.glyph, dev_size);
            let gx = ox + dir.0 * (g.x + g.dx) as f64;
            let gy = oy + dir.1 * (g.x + g.dx) as f64 - g.dy as f64;
            (gx.round() as i32, gy.round() as i32, bm)
        })
        // (So far away nothing shows, and the sums below stay in range.)
        .filter(|(x, y, _)| [x, y].iter().all(|v| v.unsigned_abs() < 1 << 30))
        .map(|(x, y, bm)| {
            let at = (x + bm.left, y - bm.top);
            (bm, at.0, at.1)
        })
        .collect();
    let stroke = (stroke_w > 0.0).then(|| ((stroke_w * scale) / 2.0).ceil().max(1.0) as i32);
    record(realm, &arg(args, 0), tainted, Op::Text { glyphs: placed, stroke, src, p })
}

/// The pixels of surface `id` with its recorded drawing done: (width,
/// height, straight RGBA), or None (no such surface, or empty).
pub(crate) fn surface_pixels(id: u32) -> Option<(u32, u32, Vec<u8>)> {
    materialize(id, false);
    store(|st| {
        let s = st.surfaces.get_mut(&id)?;
        s.flush();
        (s.width > 0 && s.height > 0).then(|| copied(&s.rgba)).flatten().map(|rgba| (s.width, s.height, rgba))
    })
}

/// `decodeImage(bytes)` → { width, height, data } or null (createImageBitmap(blob)).
fn decode_image(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let data = bytes(realm, &arg(args, 0))?;
    match rabbithole_gfx::Image::decode(&data) {
        Some(img) => {
            let (w, h) = (img.width, img.height);
            let Some(px) = copied(img.pixels()) else { return Ok(Value::Null) };
            let ab = crate::fetch::make_array_buffer(realm, px);
            Ok(object_from(realm, vec![("width", Value::Number(w as f64)), ("height", Value::Number(h as f64)), ("data", ab)]))
        }
        None => Ok(Value::Null),
    }
}

pub(crate) fn install(realm: &mut Realm, o: rabbithole_js::ObjectId) {
    path::install(realm, o);
    sources::install(realm, o);
    realm.define_method(o, "canvasCopyState", 1, copy_state);
    realm.define_method(o, "canvasFill", 10, canvas_fill);
    realm.define_method(o, "canvasStroke", 10, canvas_stroke);
    realm.define_method(o, "canvasClip", 5, canvas_clip);
    realm.define_method(o, "canvasFreeClip", 2, canvas_free_clip);
    realm.define_method(o, "canvasClear", 3, canvas_clear);
    realm.define_method(o, "canvasPutImageData", 10, canvas_put);
    realm.define_method(o, "canvasValidFont", 1, canvas_valid_font);
    realm.define_method(o, "canvasMeasureText", 2, canvas_measure);
    realm.define_method(o, "canvasInheritedRtl", 1, canvas_inherited_rtl);
    realm.define_method(o, "canvasSerializeFont", 2, canvas_serialize_font);
    realm.define_method(o, "canvasAddFont", 4, canvas_add_font);
    realm.define_method(o, "canvasFillText", 15, canvas_fill_text);
    realm.define_method(o, "decodeImage", 1, decode_image);
}

#[cfg(test)]
mod dilate_tests {
    #[test]
    fn the_largest_value_around_each_is_found_for_any_distance() {
        let mut seed = 1u32;
        for (w, h) in [(1, 1), (1, 9), (9, 1), (13, 7)] {
            let data: Vec<u8> = (0..w * h)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    if seed >> 30 == 0 { (seed >> 16) as u8 } else { 0 }
                })
                .collect();
            for r in [0, 1, 2, 5, 12, 13, 1000, i32::MAX as usize] {
                let mut out = vec![0; data.len()];
                super::dilate(&data, &mut out, w, r);
                for (i, &got) in out.iter().enumerate() {
                    let near = |a: usize, b: usize| a.abs_diff(b) <= r;
                    let want = data.iter().enumerate().filter(|(j, _)| near(j % w, i % w) && near(j / w, i / w)).map(|(_, &v)| v).max();
                    assert_eq!(Some(got), want, "{w}x{h}, {r}, {i}");
                }
            }
        }
    }
}

#[cfg(test)]
mod allocation_tests {
    use super::*;

    #[test]
    fn zeroed_bytes_are_zero_and_refusal_is_not_fatal() {
        assert_eq!(zeroed_bytes(0), Some(Vec::new()));
        assert_eq!(zeroed_bytes(3 << 20).map(|v| (v.len(), v.iter().all(|&b| b == 0))), Some((3 << 20, true)));
        assert_eq!(zeroed_bytes(isize::MAX as usize), None);
        assert_eq!(zeroed_bytes(usize::MAX), None);
    }
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn a_budget_that_gave_way_holds_again_when_the_operation_ends() {
        let owner = u64::MAX;
        store(|st| {
            let whole = st.room(owner, None);
            st.set_leave(budget());
            assert_eq!(st.room(owner, None), whole * 2);
        });
        let operation = || -> Result<(), ()> {
            let _room = sources::Room;
            Err(())
        };
        assert!(operation().is_err());
        store(|st| assert_eq!(st.room(owner, None), budget()));
    }

    /// A collection under script may keep a canvas that only looks in use: the next one is had
    /// all the same, and the pixels go with the cycle that follows.
    #[test]
    fn a_canvas_is_had_when_a_number_keeps_the_last_one() {
        use crate::tests::{run, setup};
        let (mut env, mut host) = setup("<body></body>");
        // (Each takes the whole budget; pages that are not written take no memory.)
        let make = "new OffscreenCanvas(16384, 16384).getContext('2d')";
        run(&mut env, &mut host, &format!("var x = {make};"));
        let id = host.realm().eval("x.canvas", "test.js").unwrap().as_object().unwrap();
        let number = std::hint::black_box([id.0 as u64; 3]);
        let drawn = format!("x = null; x = {make}; x.fillRect(0, 0, 1, 1); console.log(x.getImageData(0, 0, 1, 1).data[3]);");
        assert_eq!(run(&mut env, &mut host, &drawn), ["255"]);
        run(&mut env, &mut host, "x = null;");
        if std::env::var_os("RH_GC_SCAN").is_some() {
            // (The stack was not read: no cycle is owed for that.)
            host.realm().gc();
        }
        while host.realm().exact_cycle_pending() {
            host.gc_after_task();
        }
        reap();
        assert_eq!(canvas_pixel_bytes(), 0);
        std::hint::black_box(&number);
    }

    #[test]
    fn each_realm_counts_its_own_growth() {
        store(|st| {
            let (one, other) = (u64::MAX - 1, u64::MAX - 2);
            st.grew(one, 0, MIN_GROWTH_BYTES);
            assert_eq!(st.pressure(one, 1, 0), 1);
            assert_eq!(st.pressure(other, 1, 0), 0);
            // (A collection one realm saw does not clear another's count.)
            assert_eq!(st.pressure(other, 1, 7), 0);
            assert_eq!(st.pressure(one, 1, 0), 1);
        });
    }
}

#[cfg(test)]
mod compositing_tests {
    use super::*;

    #[test]
    fn source_over_has_one_result_in_both_forms() {
        for (alpha, cov) in [(1.0f32, 255u8), (1.0, 1), (0.5, 255), (0.123, 77), (0.0, 255), (1.7, 40), (1.0, 128)] {
            for da in [0u8, 1, 90, 254, 255] {
                for v in (0..=255u8).step_by(3) {
                    let s = [v as f32 / 255.0, 0.2, 1.3 - v as f32 / 200.0, alpha];
                    let (mut one, mut other) = ([v, 255 - v, 7, da], [v, 255 - v, 7, da]);
                    composite(&mut one, s, cov as f32 / 255.0, SOURCE_OVER);
                    composite_over(&mut other, s, cov as f32 / 255.0);
                    assert_eq!(one, other, "{s:?} coverage {cov} over alpha {da}");
                }
            }
        }
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    #[test]
    fn a_picture_drawn_as_it_is_gives_what_the_general_way_does() {
        let colors = [0u8, 1, 77, 128, 254, 255];
        let mut mixed = 0;
        for sa in 0..=255u8 {
            for smooth in [false, true] {
                let rgba: Vec<u8> = colors.iter().flat_map(|&c| [c, 255 - c, c / 2, sa]).collect();
                let src = ImageSrc { inv: [1.0, 0.0, 0.0, 1.0, -3.0, 0.0], w: 6, h: 1, rgba: std::rc::Rc::new(rgba), smooth, bounds: (0.0, 0.0, 6.0, 1.0) };
                assert_eq!(src.whole_shift(), Some((-3, 0)));
                for da in 0..=255u8 {
                    for x in 0..12 {
                        let before = [colors[x as usize % 6], 9, 200, da];
                        let (mut fast, mut slow, mut over) = (before, before, before);
                        composite(&mut slow, src.at(x, 0), 1.0, SOURCE_OVER);
                        composite_over(&mut over, src.at(x, 0), 1.0);
                        assert_eq!(over, slow, "{sa} over {da}");
                        if copy_over(&mut fast, src.bytes(x as i64 - 3, 0)) {
                            assert_eq!(fast, slow, "{sa} over {da}, smooth {smooth}");
                        } else {
                            assert_eq!(fast, before);
                            mixed += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(mixed, 254 * 255 * 12 * 2);
        let moved = |inv| ImageSrc { inv, w: 1, h: 1, rgba: std::rc::Rc::new(vec![0; 4]), smooth: true, bounds: (0.0, 0.0, 1.0, 1.0) }.whole_shift();
        assert_eq!(moved([1.0, 0.0, 0.0, 1.0, 0.5, 0.0]), None);
        assert_eq!(moved([0.5, 0.0, 0.0, 1.0, 0.0, 0.0]), None);
        assert_eq!(moved([1.0, 0.0, 0.0, 1.0, f64::NAN, 0.0]), None);
    }
}
