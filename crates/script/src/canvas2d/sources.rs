//! Canvas pixels and who may read them.
//!
//! Every pixel buffer of a `<canvas>`, an `OffscreenCanvas`, an
//! `ImageBitmap` or a pattern is held here with its size, color space and
//! HTML "origin-clean" state. A script names one only by the object that
//! owns it: the native looks into that object's [`Realm::slot`], never at a
//! property or a number the page could read or replace. Each native below
//! resolves its source, checks it and uses it in one call, after every
//! conversion of its arguments, so no page code runs in between. Pixels
//! that are not origin-clean never become script values.

use super::{arg_str, copied, materialize, pixel_bytes, dict_value, floats, num, matrix, read_params, store, store_unsynced, with_surface, Charge, Op, Releases, Surface};
use crate::env::with_env;
use crate::webgl::Presented;
use crate::host::*;
use rabbithole_dom::{Namespace, NodeId};
use rabbithole_js::{JsResult, ObjectId, ObjectKind, Realm, Value, V};
use std::rc::Rc;

/// What the slot of a script object holds.
enum Held {
    /// An `ImageData` object: the pixels are the page's own. The slot's
    /// object keeps what it was made with, out of the page's reach.
    ImageData,
    /// A `<canvas>` or `OffscreenCanvas`: its surface.
    Canvas { id: u32, realm: u64, _surface: Releases },
    Bitmap(Bitmap),
    Pattern(Pattern),
}

struct Bitmap {
    pixels: Pixels,
    /// The pixels' share of the realm's budget, given back on close.
    charge: Option<Charge>,
    closed: bool,
    /// `premultiplyAlpha: 'premultiply'`, which texture uploads honor.
    premultiply: bool,
    realm: u64,
}

struct Pattern {
    pixels: Pixels,
    charge: Charge,
}

/// Straight RGBA with its provenance.
#[derive(Clone)]
struct Pixels {
    width: u32,
    height: u32,
    rgba: Rc<Vec<u8>>,
    space: Space,
    tainted: bool,
    /// Data the script passed in (ImageData, a decoded Blob).
    page: bool,
}

#[derive(Clone, Copy, PartialEq, Default)]
pub(crate) struct Space {
    p3: bool,
    linear: bool,
}

impl Space {
    pub(crate) fn parse(name: &str) -> Space {
        Space { p3: name.starts_with("display-p3"), linear: name.ends_with("-linear") }
    }
    fn name(self) -> &'static str {
        match (self.p3, self.linear) {
            (false, false) => "srgb",
            (true, false) => "display-p3",
            (false, true) => "srgb-linear",
            (true, true) => "display-p3-linear",
        }
    }
}

/// Convert straight RGBA pixels between canvas color spaces (through
/// linear-light sRGB; alpha unchanged).
pub(crate) fn convert(px: &mut [u8], from: Space, to: Space) {
    if from == to {
        return;
    }
    const P3_TO_SRGB: [f64; 9] = [1.2249401, -0.2249404, 0.0, -0.0420569, 1.0420571, 0.0, -0.0196376, -0.0786361, 1.0982735];
    const SRGB_TO_P3: [f64; 9] = [0.8224621, 0.177538, 0.0, 0.0331941, 0.9668058, 0.0, 0.0170827, 0.0723974, 0.9105199];
    let mul = |m: &[f64; 9], v: [f64; 3]| [m[0] * v[0] + m[1] * v[1] + m[2] * v[2], m[3] * v[0] + m[4] * v[1] + m[5] * v[2], m[6] * v[0] + m[7] * v[1] + m[8] * v[2]];
    let mut memo: std::collections::HashMap<[u8; 3], [u8; 3]> = Default::default();
    for p in px.chunks_exact_mut(4) {
        let key = [p[0], p[1], p[2]];
        let out = *memo.entry(key).or_insert_with(|| {
            let mut v = key.map(|c| c as f64 / 255.0);
            if !from.linear {
                v = v.map(|c| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) });
            }
            if from.p3 {
                v = mul(&P3_TO_SRGB, v);
            }
            if to.p3 {
                v = mul(&SRGB_TO_P3, v);
            }
            if !to.linear {
                v = v.map(|c| {
                    let c = c.max(0.0);
                    if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
                });
            }
            v.map(|c| (c * 255.0).round().clamp(0.0, 255.0) as u8)
        });
        p[..3].copy_from_slice(&out);
    }
}

// ------------------------------------------------------------------ slots

fn serial() -> u64 {
    crate::agent::active().serial
}

/// The object `v`, unless it is a proxy (a proxy is not a source).
fn object(realm: &Realm, v: &Value) -> Option<ObjectId> {
    let id = v.as_object()?;
    (!matches!(realm.obj(id).kind, ObjectKind::Proxy { .. })).then_some(id)
}

fn held<'a>(realm: &'a Realm, v: &Value) -> Option<&'a Held> {
    let holder = realm.slot(object(realm, v)?)?;
    let held = realm.host_data::<Held>(holder)?;
    let ours = match held {
        // (The realm that made it, and the realm whose document a `<canvas>`
        // has been adopted into.)
        Held::Canvas { realm: maker, .. } => *maker == serial() || element(realm, v).is_some(),
        Held::Bitmap(b) => b.realm == serial(),
        Held::Pattern(_) | Held::ImageData => true,
    };
    ours.then_some(held)
}

fn held_mut<'a>(realm: &'a mut Realm, v: &Value) -> Option<&'a mut Held> {
    held(realm, v)?;
    let holder = realm.slot(v.as_object()?)?;
    realm.host_data_mut::<Held>(holder)
}

/// The node of an element wrapper made by this realm.
fn element(realm: &Realm, v: &Value) -> Option<NodeRef> {
    let id = object(realm, v)?;
    if realm.host_data::<crate::host::HeldNode>(id)?.serial != serial() {
        return None;
    }
    node_of(realm, v)
}

fn is_element(n: NodeRef, tag: &str, ns: Namespace) -> bool {
    with_doc(n.doc, |d| d.element(n.node).is_some_and(|e| e.tag == tag && e.ns == ns))
}

fn canvas_element(realm: &Realm, v: &Value) -> Option<NodeRef> {
    element(realm, v).filter(|n| is_element(*n, "canvas", Namespace::Html))
}

/// A `<canvas>` dimension attribute (HTML "rules for parsing non-negative
/// integers", the reflected `unsigned long` with its default).
fn dimension(value: Option<&str>, default: u32) -> u32 {
    let Some(v) = value else { return default };
    let v = v.trim_start_matches(['\t', '\n', '\x0c', '\r', ' ']);
    let v = v.strip_prefix('+').unwrap_or(v);
    let digits = &v[..v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len())];
    digits.parse::<u32>().ok().filter(|n| *n <= i32::MAX as u32).unwrap_or(default)
}

fn attribute_size(n: NodeRef) -> (u32, u32) {
    with_doc(n.doc, |d| (dimension(d.attr(n.node, "width"), 300), dimension(d.attr(n.node, "height"), 150)))
}

/// The size the attributes of a `<canvas>` ask for now (None: `v` is not one).
pub(crate) fn canvas_size(realm: &Realm, v: &Value) -> Option<(u32, u32)> {
    canvas_element(realm, v).map(attribute_size)
}

/// What the budget gives way by when a collection under script did not free
/// enough: as much again, and a quarter on Android, where memory is short.
pub(super) const INEXACT_LEAVE: u64 = if cfg!(target_os = "android") { 4 } else { 1 };

/// Before `bytes` are refused for want of budget (`except` being the surface
/// they replace), collect what garbage holds. `held` are the values still in
/// use.
/// Where no collection is possible (a native such as `Array.prototype.map`
/// is running the caller) the budget gives way until the operation is
/// accounted for: a later safe point collects, and allocation stays fallible.
pub(crate) fn make_room(realm: &mut Realm, bytes: u64, except: Option<u32>, held: &[Value]) -> Room {
    let owner = serial();
    // (What a `<canvas>` holds is not freed by collecting.)
    if except.is_some_and(|id| !store_unsynced(|st| st.is_budgeted(id))) {
        return Room;
    }
    let collections = realm.gc_pacing_report()[3];
    let (short, pressure) = store_unsynced(|st| {
        st.set_leave(0);
        (bytes > st.room(owner, except), st.pressure(owner, bytes, collections))
    });
    if short || pressure > 1 || collect_always() {
        let collected = realm.collect_in_native(held);
        let still = short && store_unsynced(|st| bytes > st.room(owner, except));
        if !collected && short {
            store_unsynced(|st| st.set_leave(super::budget()));
        } else if still {
            // What only looks in use stays until a cycle with exact roots: it
            // follows this task, and the operation does not wait for it.
            let looks = kept_by_stack(realm, owner, held);
            if looks > 0 {
                realm.hasten_exact_cycle();
                store_unsynced(|st| st.set_leave(looks.min(super::budget() / INEXACT_LEAVE)));
            }
        }
    } else if pressure > 0 {
        // (Done in slices at the script's next safe points.)
        realm.request_collection();
    }
    Room
}

/// The bytes charged to `owner` for objects that the last collection kept only
/// for a number on the stack.
fn kept_by_stack(realm: &mut Realm, owner: u64, held: &[Value]) -> u64 {
    let (mut bytes, mut canvases) = (0, Vec::new());
    let Some(total) = store_unsynced(|st| st.held.get(&owner).cloned()) else { return 0 };
    realm.for_each_kept_by_stack(held, &mut |data| match data.downcast_ref::<Held>() {
        Some(Held::Canvas { id, .. }) => canvases.push(*id),
        Some(Held::Bitmap(Bitmap { charge: Some(charge), .. })) if Rc::ptr_eq(&charge.total, &total) => bytes += charge.bytes,
        Some(Held::Pattern(Pattern { charge, .. })) if Rc::ptr_eq(&charge.total, &total) => bytes += charge.bytes,
        _ => {}
    });
    bytes + store_unsynced(|st| canvases.iter().filter_map(|id| st.surfaces.get(id)).filter(|s| s.owner == owner).filter_map(|s| s.charge.as_ref()).map(|c| c.bytes).sum::<u64>())
}

/// Held by the operation [`make_room`] was asked for: a budget that gave way
/// for it holds again when it ends, however it ends.
#[must_use]
pub(crate) struct Room;

impl Drop for Room {
    fn drop(&mut self) {
        store_unsynced(|st| st.set_leave(0));
    }
}

/// Test switch (`RH_CANVAS_COLLECT=1`): collect at every [`make_room`], to
/// find values it is not told about. Only built with the feature
/// `canvas-collect-switch`, which no release enables.
#[cfg(not(feature = "canvas-collect-switch"))]
fn collect_always() -> bool {
    false
}

#[cfg(feature = "canvas-collect-switch")]
fn collect_always() -> bool {
    static ALWAYS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ALWAYS.get_or_init(|| std::env::var_os("RH_CANVAS_COLLECT").is_some_and(|v| v == "1"))
}

/// The budgeted bytes of the realm, for [`account`].
pub(crate) fn charged() -> u64 {
    let owner = serial();
    store_unsynced(|st| st.charged(owner))
}

/// Tell the collector what changed since `before`: only budgeted pixels are
/// freed by collecting.
pub(crate) fn account(realm: &mut Realm, before: u64) {
    let now = charged();
    let owner = serial();
    store_unsynced(|st| st.grew(owner, before, now));
    if now > before {
        realm.note_external_bytes((now - before) as isize);
    } else {
        realm.release_external_bytes((before - now) as isize);
    }
}

fn new_canvas(realm: &mut Realm, obj: ObjectId, w: u32, h: u32) -> u32 {
    let owner = serial();
    let budgeted = canvas_element(realm, &Value::Object(obj)).is_none();
    let _room = (budgeted || collect_always()).then(|| make_room(realm, super::byte_len(w, h), None, &[Value::Object(obj)]));
    let before = charged();
    let (id, surface_life) = store_unsynced(|st| {
        let surface = st.canvas_surface(owner, budgeted, w, h);
        st.next += 1;
        st.surfaces.insert(st.next, surface);
        (st.next, st.releases(st.next))
    });
    account(realm, before);
    realm.set_slot(obj, Box::new(Held::Canvas { id, realm: owner, _surface: surface_life }));
    id
}

/// The surface the object `obj` has as a canvas.
pub(super) fn element_surface(realm: &Realm, obj: ObjectId) -> Option<u32> {
    match realm.host_data::<Held>(realm.slot(obj)?)? {
        Held::Canvas { id, .. } => Some(*id),
        _ => None,
    }
}

/// The surface of the canvas `v`, sized as the element now says.
fn canvas_of(realm: &mut Realm, v: &Value) -> Option<u32> {
    let id = match held(realm, v) {
        Some(Held::Canvas { id, .. }) => Some(*id),
        Some(_) => return None,
        None => None,
    };
    let Some(n) = canvas_element(realm, v) else { return id };
    let (w, h) = attribute_size(n);
    let Some(id) = id else {
        // (An object holds one thing for good.)
        let obj = v.as_object().filter(|&o| realm.slot(o).is_none())?;
        return Some(new_canvas(realm, obj, w, h));
    };
    // (A WebGL drawing buffer is resized by its context.)
    // (No pixels are read, and WebGL asks before every call: the drawing
    // buffer is not copied for this.)
    let stale = store_unsynced(|st| !st.webgl.contexts.contains_key(&id) && st.surfaces.get(&id).is_some_and(|s| s.attr != (w, h)));
    if stale {
        store_unsynced(|st| st.reset_surface(id, w, h));
    }
    Some(id)
}

/// A `width` or `height` attribute was set or removed. A `<canvas>` drops its
/// bitmap at once, not at its next use, and so does its 2D context with its
/// drawing state and path, even if the size stays the same (HTML 4.12.5: what
/// the page sets next is for the new bitmap).
pub(crate) fn attribute_changed(realm: &mut Realm, n: NodeRef, name: &str) {
    if !matches!(name, "width" | "height") || !is_element(n, "canvas", Namespace::Html) {
        return;
    }
    let Some((wrapper, id, maker)) = drawn_canvas(realm, n) else { return };
    let (w, h) = attribute_size(n);
    let generation = store(|st| {
        if st.webgl.contexts.contains_key(&id) {
            return Err(st.surfaces.get(&id).is_some_and(|s| s.attr != (w, h)));
        }
        st.reset_surface(id, w, h);
        Ok(st.surfaces.get(&id).map_or(0, |s| s.generation))
    });
    match generation {
        // (A size the context refuses leaves its buffer as it was.)
        Err(true) => drop(crate::webgl::resize_surface(id, w, h)),
        Err(false) => {}
        Ok(generation) => {
            let args = [Value::Object(wrapper), Value::Number(w as f64), Value::Number(h as f64), Value::Number(generation as f64)];
            let _ = tell_context(realm, maker, "__canvas_resized", &args);
        }
    }
}

/// The wrapper of canvas `n`, its surface and the realm (serial) that made
/// that, if it has one. It may be another realm than the wrapper's: an adopted
/// canvas keeps its context.
fn drawn_canvas(realm: &mut Realm, n: NodeRef) -> Option<(ObjectId, u32, u64)> {
    let wrapper = crate::agent::wrapper_of(realm, n)?;
    match realm.host_data::<Held>(realm.slot(wrapper)?)? {
        Held::Canvas { id, realm: maker, .. } => Some((wrapper, *id, *maker)),
        _ => None,
    }
}

/// Call what canvas.js registered as `hook` in the realm `maker`, which has the
/// context. (Without it there is none.)
fn tell_context(realm: &mut Realm, maker: u64, hook: &str, args: &[Value]) -> JsResult<()> {
    let call = |realm: &mut Realm| {
        let hook = state().borrow().protos.get(hook).copied();
        match hook {
            Some(f) => realm.call(Value::Object(f), Value::Undefined, args).map(drop),
            None => Ok(()),
        }
    };
    if maker == serial() {
        return call(realm);
    }
    match crate::agent::entry_index(realm, maker) {
        Some(index) => realm.in_realm(index, call),
        None => Ok(()),
    }
}

/// The canvas `n` was inserted into the running realm's document: what was
/// drawn while it was not shown there is shown from now on.
pub(crate) fn canvas_inserted(realm: &mut Realm, n: NodeRef) -> JsResult<()> {
    match drawn_canvas(realm, n) {
        Some((wrapper, id, maker)) => {
            // (Adoption makes it another node, which has no picture yet.)
            let moved = store_unsynced(|st| st.surfaces.get(&id).and_then(|s| s.shown)).is_some_and(|at| at != (serial(), n.node));
            tell_context(realm, maker, "__canvas_inserted", &[Value::Object(wrapper), Value::Bool(moved)])
        }
        None => Ok(()),
    }
}

/// The surface id of the canvas object `v`, as last sized (what reads an
/// image source or resizes uses `canvas_of`).
pub(crate) fn surface_id(realm: &mut Realm, v: &Value) -> JsResult<u32> {
    let id = match held(realm, v) {
        Some(Held::Canvas { id, .. }) => Some(*id),
        _ => canvas_of(realm, v),
    };
    match id {
        Some(id) => Ok(id),
        None => Err(realm.throw_type_error("canvas surface is gone")),
    }
}

/// The surface's size and origin, with a copy of its pixels when `pixels`.
fn surface_snapshot(id: u32, pixels: bool) -> Option<Pixels> {
    // What WebGL deferred is part of the picture. (The origin was checked
    // when each call was made: replaying changes no flag.)
    if pixels {
        materialize(id, true);
    }
    store(|st| {
        let s = st.surfaces.get_mut(&id)?;
        if pixels {
            s.flush();
        }
        let rgba = if pixels { Rc::new(copied(&s.rgba)?) } else { Rc::default() };
        Some(Pixels { width: s.width, height: s.height, rgba, space: s.space, tainted: s.tainted, page: false })
    })
}

// ---------------------------------------------------------------- sources

/// Natural size of an image whose raster is a decoding detail.
struct Natural {
    width: u32,
    height: u32,
    vector: bool,
}

enum Source {
    Pixels(Pixels, Option<Natural>),
    /// Nothing to draw: not loaded, broken, or without pixels.
    Unavailable,
    Closed,
    /// Not an image source of this realm.
    Not,
}

/// The pixels of the image source `v` and where they are from, taken
/// together. `drawing`: `drawImage` and `createPattern` draw a same-origin
/// image as stored under `image-orientation: none`. Without `pixels` only
/// the size is wanted, and no pixel is copied.
fn resolve(realm: &mut Realm, v: &Value, drawing: bool, pixels: bool) -> JsResult<Source> {
    match held(realm, v) {
        Some(Held::Bitmap(b)) => return Ok(if b.closed { Source::Closed } else { Source::Pixels(b.pixels.clone(), None) }),
        Some(Held::Pattern(_)) => return Ok(Source::Not),
        _ => {}
    }
    if let Some(id) = canvas_of(realm, v) {
        let taken = surface_snapshot(id, pixels);
        crate::webgl::notice_loss(realm, v);
        return Ok(match taken {
            Some(p) if p.width > 0 && p.height > 0 => Source::Pixels(p, None),
            _ => Source::Unavailable,
        });
    }
    if let Some(n) = element(realm, v) {
        let img = is_element(n, "img", Namespace::Html);
        if !(img || is_element(n, "video", Namespace::Html) || is_element(n, "image", Namespace::Svg)) {
            return Ok(Source::Not);
        }
        return Ok(element_pixels(n, img, drawing, pixels));
    }
    // Pixels the script brought itself, in an ImageData (which is also what
    // a decoded Blob arrives as): the values it was made with, not what
    // accessors on the page say now.
    if !matches!(held(realm, v), Some(Held::ImageData)) {
        return Ok(Source::Not);
    }
    let Some(holder) = object(realm, v).and_then(|o| realm.slot(o)).map(Value::Object) else { return Ok(Source::Not) };
    let data = dict_value(realm, &holder, "data")?;
    let width = dict_value(realm, &holder, "width")?;
    let width = realm.to_number(width)? as u32;
    let height = dict_value(realm, &holder, "height")?;
    let height = realm.to_number(height)? as u32;
    let space = dict_value(realm, &holder, "colorSpace")?;
    let space = Space::parse(&realm.to_string(space)?.to_rust_string());
    let rgba = pixel_bytes(realm, &data)?;
    if width == 0 || height == 0 || Some(rgba.len()) != (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4)) {
        return Ok(Source::Unavailable);
    }
    Ok(Source::Pixels(Pixels { width, height, rgba: Rc::new(rgba), space, tainted: false, page: true }, None))
}

fn element_pixels(n: NodeRef, img: bool, drawing: bool, pixels: bool) -> Source {
    if n.doc != 0 {
        return Source::Unavailable;
    }
    let credentials = with_doc(0, |d| d.attr(n.node, "crossorigin").map(|c| c.eq_ignore_ascii_case("use-credentials")));
    // The picture and whether it may be read are taken in this one call.
    let mark = crate::media::video_mark(n.node);
    let readable = with_env(|env| env.image_readable(n.node, credentials, mark));
    let Some(image) = with_env(|env| env.canvas_image(n.node, drawing && img && readable)) else { return Source::Unavailable };
    if image.width == 0 || image.height == 0 {
        return Source::Unavailable;
    }
    let natural = Natural { width: image.natural_width, height: image.natural_height, vector: image.vector.is_some() };
    let rgba = if pixels { copied(image.pixels()) } else { Some(Vec::new()) };
    let Some(rgba) = rgba.map(Rc::new) else { return Source::Unavailable };
    let pixels = Pixels { width: image.width, height: image.height, rgba, space: Space::default(), tainted: !readable, page: false };
    Source::Pixels(pixels, Some(natural))
}

/// Box-filters a raster (an SVG image drawn at device resolution) to its
/// natural size, which is the size bitmaps and texture uploads see.
fn resampled(p: Pixels, natural: Option<&Natural>) -> Pixels {
    let Some(n) = natural.filter(|n| n.width > 0 && n.height > 0 && (n.width, n.height) != (p.width, p.height)) else { return p };
    let (w, h) = (n.width, n.height);
    let Some(mut out) = super::zeroed(w, h) else { return p };
    let (pw, ph) = (p.width as usize, p.height as usize);
    for y in 0..h as usize {
        let y0 = y * ph / h as usize;
        let y1 = (y0 + 1).max((y + 1) * ph / h as usize);
        for x in 0..w as usize {
            let x0 = x * pw / w as usize;
            let x1 = (x0 + 1).max((x + 1) * pw / w as usize);
            // (One output pixel can cover more than a u32 of them adds up to.)
            let mut sum = [0u64; 4];
            let mut count = 0u64;
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let i = (sy * pw + sx) * 4;
                    for k in 0..4 {
                        sum[k] += p.rgba[i + k] as u64;
                    }
                    count += 1;
                }
            }
            for k in 0..4 {
                out[(y * w as usize + x) * 4 + k] = ((sum[k] + count / 2) / count) as u8;
            }
        }
    }
    Pixels { width: w, height: h, rgba: Rc::new(out), ..p }
}

/// `p` in the color space `to`; None when the memory for that is not to be had.
fn converted(mut p: Pixels, to: Space) -> Option<Pixels> {
    if p.space != to {
        if Rc::get_mut(&mut p.rgba).is_none() {
            p.rgba = Rc::new(copied(&p.rgba)?);
        }
        convert(Rc::get_mut(&mut p.rgba)?.as_mut_slice(), p.space, to);
        p.space = to;
    }
    Some(p)
}

/// The answer for a source with no pixels to use: `false` when it is not an
/// image source, `null` when there is nothing to draw.
fn refused(source: &Source) -> Value {
    match source {
        Source::Not => Value::Bool(false),
        Source::Closed => Value::str("closed"),
        _ => Value::Null,
    }
}

fn size_object(realm: &mut Realm, p: &Pixels, natural: Option<&Natural>) -> Value {
    let mut fields = vec![("width", Value::Number(p.width as f64)), ("height", Value::Number(p.height as f64))];
    if let Some(n) = natural {
        fields.push(("naturalWidth", Value::Number(n.width as f64)));
        fields.push(("naturalHeight", Value::Number(n.height as f64)));
        fields.push(("vector", Value::Bool(n.vector)));
    }
    object_from(realm, fields)
}

/// A coordinate or length from a script, in a range whose sums, negations
/// and products by a side cannot overflow.
fn coordinate(v: f64) -> i64 {
    (v as i64).clamp(i32::MIN as i64, i32::MAX as i64)
}

// ----------------------------------------------------------------- canvas

/// `canvasAttach(offscreen, w, h)`
fn attach(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let w = num(realm, args, 1)?.max(0.0) as u32;
    let h = num(realm, args, 2)?.max(0.0) as u32;
    if let Some(obj) = object(realm, &arg(args, 0)).filter(|o| realm.slot(*o).is_none()) {
        new_canvas(realm, obj, w, h);
    }
    Ok(Value::Undefined)
}

/// `canvasSync(canvas)`: bring the surface up to the element's size.
/// Returns its generation, which changes with every reset.
fn sync(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(id) = canvas_of(realm, &arg(args, 0)) else { return Err(realm.throw_type_error("canvas surface is gone")) };
    Ok(Value::Number(store_unsynced(|st| st.surfaces.get(&id).map_or(0, |s| s.generation)) as f64))
}

/// `canvasResize(canvas[, w, h])`: a new, clean, transparent bitmap.
fn resize(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let given = match arg(args, 1).v() {
        V::Undefined => None,
        _ => Some((num(realm, args, 1)?.max(0.0) as u32, num(realm, args, 2)?.max(0.0) as u32)),
    };
    let id = surface_id(realm, &arg(args, 0))?;
    let attributes = canvas_element(realm, &arg(args, 0)).map(attribute_size);
    let Some((w, h)) = given.or(attributes).or_else(|| store(|st| st.surfaces.get(&id).map(|s| s.attr))) else { return Ok(Value::Undefined) };
    let _room = make_room(realm, super::byte_len(w, h), Some(id), &[arg(args, 0)]);
    let before = charged();
    if store(|st| st.webgl.contexts.contains_key(&id)) {
        // (A context lost by the GPU process takes no size, and that is no error.)
        if crate::webgl::resize_surface(id, w, h).is_err_and(|e| e != rabbithole_webgl::gl::CONTEXT_LOST_WEBGL) {
            return Err(realm.throw_range_error("Canvas drawing buffer is too large"));
        }
        store(|st| st.surfaces.get_mut(&id).map(|s| s.attr = (w, h)));
        account(realm, before);
        return Ok(Value::Undefined);
    }
    store(|st| st.reset_surface(id, w, h));
    account(realm, before);
    Ok(Value::Undefined)
}

/// `canvasFree(canvas)`
fn free(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(Held::Canvas { id, .. }) = held(realm, &arg(args, 0)) {
        let id = *id;
        let before = charged();
        store(|st| {
            st.webgl.remove(id);
            st.surfaces.remove(&id)
        });
        account(realm, before);
    }
    Ok(Value::Undefined)
}

/// `canvasOriginClean(canvas)`
fn origin_clean(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = surface_id(realm, &arg(args, 0))?;
    Ok(Value::Bool(!store(|st| st.surfaces.get(&id).is_some_and(|s| s.tainted))))
}

/// `canvasTaint(canvas, pattern)`: a pattern that is not origin-clean
/// became a style of the canvas.
fn taint(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = surface_id(realm, &arg(args, 0))?;
    if matches!(held(realm, &arg(args, 1)), Some(Held::Pattern(p)) if p.pixels.tainted) {
        store(|st| st.surfaces.get_mut(&id).map(|s| s.tainted = true));
    }
    Ok(Value::Undefined)
}

/// `canvasGetImageData(canvas, x, y, w, h, space)` → ArrayBuffer (RGBA),
/// or `false` for a canvas that is not origin-clean.
fn get_image_data(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let (sx, sy) = (coordinate(num(realm, args, 1)?), coordinate(num(realm, args, 2)?));
    let (sw, sh) = (coordinate(num(realm, args, 3)?).max(0), coordinate(num(realm, args, 4)?).max(0));
    let space = Space::parse(&arg_str(realm, args, 5)?);
    let id = surface_id(realm, &arg(args, 0))?;
    if store(|st| st.surfaces.get(&id).is_some_and(|s| s.tainted)) {
        return Ok(Value::Bool(false));
    }
    let Some(mut out) = u32::try_from(sw).ok().zip(u32::try_from(sh).ok()).and_then(|(w, h)| super::zeroed(w, h)) else {
        return Err(realm.throw_range_error("The ImageData could not be allocated."));
    };
    with_surface(realm, &arg(args, 0), |_, s| {
        s.flush();
        let (x0, x1) = (sx.max(0), (sx + sw).min(s.width as i64));
        for y in sy.max(0)..(sy + sh).min(s.height as i64) {
            if x0 >= x1 {
                break;
            }
            let si = ((y * s.width as i64 + x0) * 4) as usize;
            let di = (((y - sy) * sw + x0 - sx) * 4) as usize;
            let n = ((x1 - x0) * 4) as usize;
            out[di..di + n].copy_from_slice(&s.rgba[si..si + n]);
        }
        convert(&mut out, s.space, space);
        Ok(())
    })?;
    Ok(crate::fetch::make_array_buffer(realm, out))
}

/// `canvasEncode(canvas, type, quality)` → ArrayBuffer of PNG / JPEG bytes,
/// `null` without pixels, `false` if not origin-clean.
fn encode(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let ty = arg_str(realm, args, 1).unwrap_or_default();
    let quality = num(realm, args, 2).ok().filter(|q| (0.0..=1.0).contains(q)).unwrap_or(0.92);
    let out = with_surface(realm, &arg(args, 0), |_, s| {
        if s.tainted {
            return Ok(None);
        }
        s.flush();
        Ok(Some((s.width > 0 && s.height > 0).then(|| rabbithole_gfx::image::encode(s.width, s.height, &s.rgba, &ty, quality as f32)).flatten()))
    })?;
    Ok(match out {
        None => Value::Bool(false),
        Some(None) => Value::Null,
        Some(Some(b)) => crate::fetch::make_array_buffer(realm, b),
    })
}

/// `canvasSourceInfo(source, drawing)`: the size of an image source (never
/// its pixels).
fn source_info(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let drawing = realm.to_boolean(&arg(args, 1));
    Ok(match resolve(realm, &arg(args, 0), drawing, false)? {
        Source::Pixels(p, natural) => size_object(realm, &p, natural.as_ref()),
        other => refused(&other),
    })
}

/// `canvasSourceRead(source)` → { width, height, data } in the source's own
/// space for a texture upload, or `"tainted"`.
fn source_read(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let bitmap = match held(realm, &arg(args, 0)) {
        Some(Held::Bitmap(b)) => Some(b.premultiply),
        _ => None,
    };
    Ok(match resolve(realm, &arg(args, 0), false, true)? {
        Source::Pixels(p, _) if p.tainted => Value::str("tainted"),
        // (The script's own data: it uses what it has.)
        Source::Pixels(p, _) if p.page => Value::Bool(true),
        Source::Pixels(p, natural) => {
            let p = resampled(p, natural.as_ref());
            let Some(bytes) = copied(&p.rgba) else { return Ok(Value::Null) };
            let data = crate::fetch::make_array_buffer(realm, bytes);
            object_from(realm, vec![("width", Value::Number(p.width as f64)), ("height", Value::Number(p.height as f64)), ("data", data), ("bitmap", Value::Bool(bitmap.is_some())), ("premultiply", Value::Bool(bitmap == Some(true)))])
        }
        other => refused(&other),
    })
}

/// `canvasDrawImage(canvas, source, [sx, sy, sw, sh], [dx, dy, dw, dh],
/// matrix, smoothing, ...params)`; the source rectangle is in raster pixels.
fn draw_image(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let sr = floats(realm, &arg(args, 2))?;
    let dr = floats(realm, &arg(args, 3))?;
    let m = matrix(realm, &arg(args, 4));
    let smooth = realm.to_boolean(&arg(args, 5));
    let p = read_params(realm, args, 6)?;
    let id = surface_id(realm, &arg(args, 0))?;
    let Source::Pixels(source, _) = resolve(realm, &arg(args, 1), true, true)? else { return Ok(Value::Undefined) };
    if sr.len() < 4 || dr.len() < 4 {
        return Ok(Value::Undefined);
    }
    store(|st| {
        let Some(s) = st.surfaces.get_mut(&id) else { return };
        s.tainted |= source.tainted;
        let Some(source) = converted(source, s.space) else { return };
        let (iw, ih) = (source.width as i64, source.height as i64);
        // (The source may have changed since its size was asked for.)
        let (sx, sy) = (sr[0].clamp(0.0, (iw - 1).max(0) as f64), sr[1].clamp(0.0, (ih - 1).max(0) as f64));
        let sr = [sx, sy, sr[2].min(iw as f64 - sx), sr[3].min(ih as f64 - sy)];
        if iw == 0 || ih == 0 || !(sr[2] > 0.0 && sr[3] > 0.0) {
            return;
        }
        s.record(Op::DrawImage { data: source.rgba, iw, ih, sr, dr: [dr[0], dr[1], dr[2], dr[3]], m, smooth, p });
    });
    Ok(Value::Undefined)
}

/// `canvasImageData(o, data, width, height, colorSpace)`: `o` is an
/// `ImageData` being constructed with these.
fn image_data_new(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(obj) = object(realm, &arg(args, 0)) {
        if let Some(holder) = realm.set_slot(obj, Box::new(Held::ImageData)) {
            for (at, name) in ["data", "width", "height", "colorSpace"].into_iter().enumerate() {
                realm.define_property(holder, name, arg(args, at + 1), 0);
            }
        }
    }
    Ok(Value::Undefined)
}

// --------------------------------------------------------------- patterns

/// `canvasPatternNew(pattern, source, canvas)`: the source's pixels as they
/// are now, in the canvas's color space. Answers like `canvasSourceInfo`.
fn pattern_new(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = surface_id(realm, &arg(args, 2))?;
    let (pixels, natural) = match resolve(realm, &arg(args, 1), true, true)? {
        Source::Pixels(p, natural) => (p, natural),
        other => return Ok(refused(&other)),
    };
    let space = store(|st| st.surfaces.get(&id).map(|s| s.space)).unwrap_or_default();
    let Some(pixels) = converted(pixels, space) else { return Ok(Value::Null) };
    let shape = Pixels { rgba: Rc::default(), width: pixels.width, height: pixels.height, space: pixels.space, tainted: pixels.tainted, page: pixels.page };
    if let Some(obj) = object(realm, &arg(args, 0)).filter(|o| realm.slot(*o).is_none()) {
        let owner = serial();
        let _room = make_room(realm, pixels.rgba.len() as u64, None, args);
        let before = charged();
        let Some(charge) = store(|st| st.charge(owner, pixels.rgba.len() as u64)) else { return Ok(Value::Null) };
        account(realm, before);
        realm.set_slot(obj, Box::new(Held::Pattern(Pattern { pixels, charge })));
    }
    // (Made last: a collection above would free it.)
    Ok(size_object(realm, &shape, natural.as_ref()))
}

/// The pixels of the pattern object `v`: (width, height, RGBA, tainted).
pub(crate) fn pattern_pixels(realm: &Realm, v: &Value) -> Option<(u32, u32, Rc<Vec<u8>>, bool)> {
    match held(realm, v)? {
        Held::Pattern(p) => Some((p.pixels.width, p.pixels.height, p.pixels.rgba.clone(), p.pixels.tainted)),
        _ => None,
    }
}

// ---------------------------------------------------------------- bitmaps

/// Make `target` the ImageBitmap of `pixels`; false when the realm has no
/// room for them.
fn hold_bitmap(realm: &mut Realm, target: &Value, pixels: Pixels, premultiply: bool, held: &[Value]) -> bool {
    let Some(obj) = object(realm, target).filter(|o| realm.slot(*o).is_none()) else { return true };
    let owner = serial();
    let _room = make_room(realm, pixels.rgba.len() as u64, None, held);
    let before = charged();
    let Some(charge) = store(|st| st.charge(owner, pixels.rgba.len() as u64)) else { return false };
    account(realm, before);
    realm.set_slot(obj, Box::new(Held::Bitmap(Bitmap { pixels, charge: Some(charge), closed: false, premultiply, realm: owner })));
    true
}

/// `canvasBitmapNew(bitmap, source, crop | null, resizeWidth, resizeHeight,
/// flip, smooth, premultiply)` → `true`, `"allocation"`, or what `canvasSourceInfo`
/// answers for a source without pixels. The pixels and their origin are
/// taken during the call.
fn bitmap_new(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let crop = if arg(args, 2).is_nullish() { None } else { Some(floats(realm, &arg(args, 2))?) };
    let size = |realm: &mut Realm, i: usize| -> JsResult<Option<u32>> {
        Ok(if arg(args, i).is_nullish() { None } else { Some(num(realm, args, i)? as u32) })
    };
    let (rw, rh) = (size(realm, 3)?, size(realm, 4)?);
    let flip = realm.to_boolean(&arg(args, 5));
    let smooth = realm.to_boolean(&arg(args, 6));
    let premultiply = realm.to_boolean(&arg(args, 7));
    let (source, natural) = match resolve(realm, &arg(args, 1), false, true)? {
        Source::Pixels(p, natural) => (p, natural),
        other => return Ok(refused(&other)),
    };
    let source = resampled(source, natural.as_ref());
    let [mut sx, mut sy, mut sw, mut sh] = match crop.as_deref() {
        Some(c) if c.len() >= 4 => [c[0], c[1], c[2], c[3]].map(coordinate),
        _ => [0, 0, source.width as i64, source.height as i64],
    };
    if sw < 0 {
        sx += sw;
        sw = -sw;
    }
    if sh < 0 {
        sy += sh;
        sh = -sh;
    }
    // Output size: both resize sizes, or one with the crop's aspect ratio.
    let ratio = |a: i64, b: u32, c: i64| (a as f64 * b as f64 / c as f64).ceil() as i64;
    let (ow, oh) = match (rw, rh) {
        (Some(w), Some(h)) => (w as i64, h as i64),
        (Some(w), None) => (w as i64, ratio(sh, w, sw)),
        (None, Some(h)) => (ratio(sw, h, sh), h as i64),
        (None, None) => (sw, sh),
    };
    let Some(mut out) = u32::try_from(ow).ok().zip(u32::try_from(oh).ok()).and_then(|(w, h)| super::zeroed(w, h)) else { return Ok(Value::str("allocation")) };
    let (iw, ih) = (source.width as i64, source.height as i64);
    if (ow, oh) == (sw, sh) {
        // Unscaled: copy the pixels exactly, so colors of transparent
        // pixels survive.
        let (x0, x1) = (sx.max(0), (sx + sw).min(iw));
        for y in 0..oh {
            let from = sy + if flip { oh - 1 - y } else { y };
            if from < 0 || from >= ih || x0 >= x1 {
                continue;
            }
            let si = ((from * iw + x0) * 4) as usize;
            let di = ((y * ow + x0 - sx) * 4) as usize;
            let n = ((x1 - x0) * 4) as usize;
            out[di..di + n].copy_from_slice(&source.rgba[si..si + n]);
        }
    } else {
        // Pixels outside the source are transparent black.
        let (x0, y0, x1, y1) = (sx.max(0), sy.max(0), (sx + sw).min(iw), (sy + sh).min(ih));
        if x1 > x0 && y1 > y0 {
            let (fx, fy) = (ow as f64 / sw as f64, oh as f64 / sh as f64);
            let mut surface = Surface::new(ow as u32, oh as u32);
            surface.record(Op::DrawImage {
                data: source.rgba.clone(),
                iw,
                ih,
                sr: [x0 as f64, y0 as f64, (x1 - x0) as f64, (y1 - y0) as f64],
                dr: [(x0 - sx) as f64 * fx, (y0 - sy) as f64 * fy, (x1 - x0) as f64 * fx, (y1 - y0) as f64 * fy],
                m: if flip { [1.0, 0.0, 0.0, -1.0, 0.0, oh as f64] } else { [1.0, 0.0, 0.0, 1.0, 0.0, 0.0] },
                smooth,
                p: super::Params::plain(),
            });
            surface.flush();
            if surface.rgba.len() != out.len() {
                return Ok(Value::str("allocation"));
            }
            out = surface.rgba;
        }
    }
    let pixels = Pixels { width: ow as u32, height: oh as u32, rgba: Rc::new(out), space: source.space, tainted: source.tainted, page: false };
    Ok(if hold_bitmap(realm, &arg(args, 0), pixels, premultiply, args) { Value::Bool(true) } else { Value::str("allocation") })
}

/// `canvasBitmapSize(bitmap)` → [width, height, closed], or `null` for what
/// is not an ImageBitmap.
fn bitmap_size(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(Held::Bitmap(b)) = held(realm, &arg(args, 0)) else { return Ok(Value::Null) };
    let (w, h, closed) = (b.pixels.width, b.pixels.height, b.closed);
    let size = if closed { (0, 0) } else { (w, h) };
    Ok(realm.new_array_value(vec![Value::Number(size.0 as f64), Value::Number(size.1 as f64), Value::Bool(closed)]))
}

/// `canvasBitmapClose(bitmap)` → `false` for what is not an ImageBitmap.
fn bitmap_close(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let before = charged();
    let Some(Held::Bitmap(b)) = held_mut(realm, &arg(args, 0)) else { return Ok(Value::Bool(false)) };
    b.closed = true;
    b.pixels.rgba = Rc::default();
    b.charge = None;
    account(realm, before);
    Ok(Value::Bool(true))
}

/// `canvasBitmapFrom(bitmap, canvas)` (`transferToImageBitmap`): the
/// canvas's pixels and their origin move to the bitmap.
fn bitmap_from(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = surface_id(realm, &arg(args, 1))?;
    let taken = surface_snapshot(id, true);
    crate::webgl::notice_loss(realm, &arg(args, 1));
    let Some(pixels) = taken else { return Ok(Value::Bool(false)) };
    // A canvas over the size limits has no bitmap to hand over.
    if store(|st| st.surfaces.get(&id).is_some_and(|s| s.width == 0 && s.attr.0 > 0 && s.attr.1 > 0)) {
        return Ok(Value::Bool(false));
    }
    // (Nor has one for which the realm has no room left.)
    let owner = serial();
    let _room = make_room(realm, pixels.rgba.len() as u64, None, args);
    if store(|st| pixels.rgba.len() as u64 > st.room(owner, None)) {
        return Ok(Value::Bool(false));
    }
    let before = charged();
    // What is left behind is blank, the drawing buffer of a WebGL canvas too.
    let drawing = store(|st| {
        if st.webgl.contexts.contains_key(&id) {
            return st.surfaces.get(&id).map(|s| s.attr);
        }
        if let Some((w, h)) = st.surfaces.get(&id).map(|s| s.attr) {
            st.reset_surface(id, w, h);
        }
        None
    });
    if let Some((w, h)) = drawing {
        if crate::webgl::resize_surface(id, w, h).is_err_and(|e| e != rabbithole_webgl::gl::CONTEXT_LOST_WEBGL) {
            return Err(realm.throw_type_error("canvas surface is gone"));
        }
    }
    account(realm, before);
    hold_bitmap(realm, &arg(args, 0), pixels, false, args);
    Ok(Value::Undefined)
}

/// `canvasBitmapTransfer(canvas, bitmap | null)`: the canvas's bitmap is
/// replaced, size and all, by the ImageBitmap's (or by a blank one).
fn bitmap_transfer(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = surface_id(realm, &arg(args, 0))?;
    let attributes = canvas_element(realm, &arg(args, 0)).map(attribute_size);
    let before = charged();
    if arg(args, 1).is_nullish() {
        store(|st| {
            if let Some((w, h)) = attributes.or_else(|| st.surfaces.get(&id).map(|s| s.attr)) {
                st.reset_surface(id, w, h);
            }
        });
        account(realm, before);
        return Ok(Value::Bool(true));
    }
    let pixels = match held_mut(realm, &arg(args, 1)) {
        Some(Held::Bitmap(b)) if b.closed => return Ok(Value::str("closed")),
        Some(Held::Bitmap(b)) => {
            b.closed = true;
            let pixels = b.pixels.clone();
            b.pixels.rgba = Rc::default();
            b.charge = None;
            pixels
        }
        _ => return Ok(Value::Bool(false)),
    };
    let (width, height, tainted) = (pixels.width, pixels.height, pixels.tainted);
    let (fits, space) = store(|st| (st.has_room(id, width, height), st.surfaces.get(&id).map(|s| s.space).unwrap_or_default()));
    // (Without room, or memory, the canvas is left without a bitmap.)
    let rgba = fits.then(|| converted(pixels, space)).flatten().and_then(|p| match Rc::try_unwrap(p.rgba) {
        Ok(rgba) => Some(rgba),
        Err(shared) => copied(&shared),
    });
    store(|st| {
        if let Some(s) = st.surfaces.get_mut(&id) {
            s.reset(0, 0);
            s.attr = attributes.unwrap_or((width, height));
            s.tainted = tainted;
            if let Some(rgba) = rgba {
                (s.width, s.height, s.rgba) = (width, height, rgba);
            }
            s.recharge();
        }
    });
    account(realm, before);
    Ok(Value::Bool(true))
}

/// The record a clone of an ImageData or ImageBitmap carries: `{ w, h, d,
/// cs }`, with the pixels in a plain array made here.
fn clone_record(realm: &mut Realm, width: u32, height: u32, rgba: &[u8], space: Value) -> JsResult<Value> {
    let mut values = Vec::new();
    if values.try_reserve_exact(rgba.len()).is_err() {
        return Err(realm.throw_range_error("The pixel data could not be allocated."));
    }
    values.extend(rgba.iter().map(|&b| Value::Number(b as f64)));
    let data = realm.new_array_value(values);
    Ok(object_from(realm, vec![("w", Value::Number(width as f64)), ("h", Value::Number(height as f64)), ("d", data), ("cs", space)]))
}

fn not_cloned(realm: &mut Realm, message: &str) -> Value {
    crate::misc::dom_exception(realm, "DataCloneError", message)
}

/// `canvasBitmapClone(bitmap)` → the record of an ImageBitmap, `"closed"`,
/// `"tainted"` (not serializable), or `null` for what is not one.
fn bitmap_clone(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let pixels = match held(realm, &arg(args, 0)) {
        Some(Held::Bitmap(b)) if b.closed => return Ok(Value::str("closed")),
        Some(Held::Bitmap(b)) if b.pixels.tainted => return Ok(Value::str("tainted")),
        Some(Held::Bitmap(b)) => b.pixels.clone(),
        _ => return Ok(Value::Null),
    };
    clone_record(realm, pixels.width, pixels.height, &pixels.rgba, Value::str(pixels.space.name()))
}

/// `canvasImageDataClone(o)` → the record of an ImageData (what it was made
/// with), or `null` for what is not one.
fn image_data_clone(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let v = arg(args, 0);
    if !matches!(held(realm, &v), Some(Held::ImageData)) {
        return Ok(Value::Null);
    }
    let Some(holder) = object(realm, &v).and_then(|o| realm.slot(o)).map(Value::Object) else { return Ok(Value::Null) };
    let data = dict_value(realm, &holder, "data")?;
    let width = dict_value(realm, &holder, "width")?;
    let width = realm.to_number(width)? as u32;
    let height = dict_value(realm, &holder, "height")?;
    let height = realm.to_number(height)? as u32;
    let space = dict_value(realm, &holder, "colorSpace")?;
    // (A buffer that was transferred away has no bytes left to read.)
    let length = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4));
    let Some(rgba) = pixel_bytes(realm, &data).ok().filter(|rgba| Some(rgba.len()) == length) else {
        return Err(not_cloned(realm, "An ImageData whose buffer is detached could not be cloned."));
    };
    clone_record(realm, width, height, &rgba, space)
}

/// The pixels of a clone record: its `d`, a plain array or a
/// Uint8ClampedArray, of exactly `w` by `h` pixels.
fn record_pixels(realm: &mut Realm, record: &Value) -> JsResult<Option<(u32, u32, Vec<u8>)>> {
    let width = dict_value(realm, record, "w")?;
    let width = realm.to_number(width)? as u32;
    let height = dict_value(realm, record, "h")?;
    let height = realm.to_number(height)? as u32;
    let data = dict_value(realm, record, "d")?;
    let len = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4)).filter(|&n| n > 0);
    let array = match data.as_object().map(|id| &realm.obj(id).kind) {
        Some(ObjectKind::Array { elements, length }) if Some(*length as usize) == len && elements.len() == *length as usize => {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(elements.len()).ok().map(|()| {
                bytes.extend(elements.iter().map(|v| match v.v() {
                    V::Number(n) => n.round_ties_even() as u8,
                    _ => 0,
                }));
                bytes
            })
        }
        Some(ObjectKind::TypedArray(_)) => Some(pixel_bytes(realm, &data)?),
        _ => None,
    };
    Ok(array.filter(|bytes| Some(bytes.len()) == len).map(|bytes| (width, height, bytes)))
}

const MISMATCH: &str = "The pixels of a clone do not match its size.";

/// `canvasRecordBytes(record)` → the pixels of a clone record as an
/// ArrayBuffer.
fn record_bytes(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some((_, _, bytes)) = record_pixels(realm, &arg(args, 0))? else { return Err(not_cloned(realm, MISMATCH)) };
    Ok(crate::fetch::make_array_buffer(realm, bytes))
}

/// `canvasBitmapRestore(bitmap, record)`: `bitmap` is the ImageBitmap the
/// record was made from (origin-clean: no other is serialized).
fn bitmap_restore(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let record = arg(args, 1);
    let Some((width, height, bytes)) = record_pixels(realm, &record)? else { return Err(not_cloned(realm, MISMATCH)) };
    let space = dict_value(realm, &record, "cs")?;
    let space = Space::parse(&realm.to_string(space)?.to_rust_string());
    let pixels = Pixels { width, height, rgba: Rc::new(bytes), space, tainted: false, page: false };
    if !hold_bitmap(realm, &arg(args, 0), pixels, false, args) {
        return Err(not_cloned(realm, "The ImageBitmap could not be allocated."));
    }
    Ok(Value::Undefined)
}

// ----------------------------------------------------------- presentation

/// `canvasPresent(canvas, colorSpace)`: hand the bitmap to the engine.
/// False: the canvas is in another document, which is not shown. True: its
/// picture comes later, see `canvasCollect`.
fn present(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    // (One adopted into the document of another realm is shown there.)
    if let Some(shown) = crate::agent::in_node_realm(realm, &arg(args, 0), args, present) {
        return shown;
    }
    let Some(n) = canvas_element(realm, &arg(args, 0)) else { return Ok(Value::Undefined) };
    if n.doc != 0 {
        return Ok(Value::Bool(false));
    }
    let id = surface_id(realm, &arg(args, 0))?;
    let node: NodeId = n.node;
    store_unsynced(|st| st.surfaces.get_mut(&id).map(|s| s.shown = Some((serial(), node))));
    let webgl = store(|st| st.webgl.contexts.contains_key(&id));
    let presented = if webgl { crate::webgl::present_info(id, node) } else { Presented::Shown };
    if let Presented::Late { news } = presented {
        crate::webgl::notice_loss(realm, &arg(args, 0));
        if news {
            show_surface(id, node);
        }
        return Ok(Value::Bool(true));
    }
    if matches!(presented, Presented::Pending) {
        // The engine takes the pixels when the canvas can be seen, which is
        // when they are rasterised.
        let plain = store_unsynced(|st| st.surfaces.get(&id).filter(|s| s.space == Space::default()).map(|s| (s.width, s.height)));
        if let Some((w, h)) = plain {
            if with_env(|env| env.set_canvas_surface(node, id, w, h)) {
                return Ok(Value::Undefined);
            }
        }
        // (This is presentation, not a read by the page.)
        materialize(id, false);
    }
    with_surface(realm, &arg(args, 0), |_, s| {
        let (w, h) = (s.width, s.height);
        // A canvas in another color space is shown converted to sRGB.
        let other = s.space != Space::default();
        // 2D drawing is done when the engine shows it.
        if !webgl && !other && w > 0 && h > 0 && with_env(|env| env.set_canvas_surface(node, id, w, h)) {
            return Ok(Value::Undefined);
        }
        s.flush();
        let rgba = (w > 0 && h > 0).then(|| copied(&s.rgba)).flatten().map(|mut px| {
            convert(&mut px, s.space, Space::default());
            px
        });
        with_env(|env| env.set_canvas_image(node, w, h, rgba));
        Ok(Value::Undefined)
    })
}

/// Hands the engine the surface's pixels as they are: what WebGL has drawn
/// since is not fetched for them.
fn show_surface(id: u32, node: NodeId) {
    let picture = store_unsynced(|st| {
        st.surfaces.get(&id).map(|s| {
            let rgba = (s.width > 0 && s.height > 0).then(|| copied(&s.rgba)).flatten().map(|mut px| {
                convert(&mut px, s.space, Space::default());
                px
            });
            (s.width, s.height, rgba)
        })
    });
    if let Some((w, h, rgba)) = picture {
        with_env(|env| env.set_canvas_image(node, w, h, rgba));
    }
}

/// `canvasCollect(canvas)`: shows the picture that was on its way, if it is
/// here. True: it is still to come.
fn collect(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    // (One adopted into the document of another realm is shown there.)
    if let Some(coming) = crate::agent::in_node_realm(realm, &arg(args, 0), args, collect) {
        return coming;
    }
    let Some(n) = canvas_element(realm, &arg(args, 0)) else { return Ok(Value::Bool(false)) };
    let id = surface_id(realm, &arg(args, 0))?;
    let (arrived, coming) = crate::webgl::collect_late(id);
    crate::webgl::notice_loss(realm, &arg(args, 0));
    if arrived && n.doc == 0 {
        show_surface(id, n.node);
    }
    Ok(Value::Bool(coming))
}

/// `canvasColorSpace(canvas, space)`: set once, by `getContext`.
fn color_space(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let space = Space::parse(&arg_str(realm, args, 1)?);
    let id = surface_id(realm, &arg(args, 0))?;
    store(|st| st.surfaces.get_mut(&id).map(|s| s.space = space));
    Ok(Value::Undefined)
}

pub(super) fn install(realm: &mut Realm, o: ObjectId) {
    realm.define_method(o, "canvasAttach", 3, attach);
    realm.define_method(o, "canvasSync", 1, sync);
    realm.define_method(o, "canvasResize", 1, resize);
    realm.define_method(o, "canvasFree", 1, free);
    realm.define_method(o, "canvasOriginClean", 1, origin_clean);
    realm.define_method(o, "canvasTaint", 2, taint);
    realm.define_method(o, "canvasColorSpace", 2, color_space);
    realm.define_method(o, "canvasGetImageData", 6, get_image_data);
    realm.define_method(o, "canvasEncode", 3, encode);
    realm.define_method(o, "canvasImageData", 5, image_data_new);
    realm.define_method(o, "canvasSourceInfo", 2, source_info);
    realm.define_method(o, "canvasSourceRead", 1, source_read);
    realm.define_method(o, "canvasDrawImage", 7, draw_image);
    realm.define_method(o, "canvasPatternNew", 3, pattern_new);
    realm.define_method(o, "canvasBitmapNew", 8, bitmap_new);
    realm.define_method(o, "canvasBitmapSize", 1, bitmap_size);
    realm.define_method(o, "canvasBitmapClose", 1, bitmap_close);
    realm.define_method(o, "canvasBitmapFrom", 2, bitmap_from);
    realm.define_method(o, "canvasBitmapTransfer", 2, bitmap_transfer);
    realm.define_method(o, "canvasBitmapClone", 1, bitmap_clone);
    realm.define_method(o, "canvasBitmapRestore", 2, bitmap_restore);
    realm.define_method(o, "canvasImageDataClone", 1, image_data_clone);
    realm.define_method(o, "canvasRecordBytes", 1, record_bytes);
    realm.define_method(o, "canvasPresent", 2, present);
    realm.define_method(o, "canvasCollect", 1, collect);
}

#[cfg(test)]
mod resampled_tests {
    use super::*;

    #[test]
    fn a_large_area_averages_to_its_color() {
        let (width, height) = (4200, 4200);
        let p = Pixels { width, height, rgba: Rc::new(vec![255; width as usize * height as usize * 4]), space: Space::default(), tainted: false, page: false };
        let out = resampled(p, Some(&Natural { width: 1, height: 1, vector: true }));
        assert_eq!(*out.rgba, [255; 4]);
    }
}

#[cfg(test)]
mod record_tests {
    use super::*;

    fn read(realm: &mut Realm, record: &str) -> Option<(u32, u32, Vec<u8>)> {
        let record = realm.eval(record, "record").unwrap();
        record_pixels(realm, &record).unwrap()
    }

    #[test]
    fn a_record_gives_pixels_only_of_its_own_size() {
        let mut realm = Realm::new();
        let pixels = Some((2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]));
        assert_eq!(read(&mut realm, "({ w: 2, h: 1, d: [1, 2, 3, 4, 5, 6, 7, 8] })"), pixels);
        assert_eq!(read(&mut realm, "({ w: 2, h: 1, d: new Uint8ClampedArray([1, 2, 3, 4, 5, 6, 7, 8]) })"), pixels);
        // A view gives its own bytes, none of the buffer around it.
        let view = "({ w: 1, h: 1, d: new Uint8ClampedArray(new Uint8ClampedArray([9, 9, 9, 9, 1, 2, 3, 4, 9]).buffer, 4, 4) })";
        assert_eq!(read(&mut realm, view), Some((1, 1, vec![1, 2, 3, 4])));
        for wrong in [
            "({ w: 2, h: 1, d: [1, 2, 3, 4] })",
            "({ w: 1, h: 1, d: [1, 2, 3, 4, 5, 6, 7, 8] })",
            "({ w: 2, h: 1, d: new Uint8ClampedArray(4) })",
            "({ w: 1, h: 1, d: new Uint8ClampedArray(8) })",
            "({ w: 4294967295, h: 4294967295, d: new Uint8ClampedArray(4) })",
            "({ w: 0, h: 0, d: [] })",
            "({ w: 1, h: 1 })",
            "({ w: 1, h: 1, d: 'abcd' })",
            "({ w: 1, h: 1, d: { length: 4 } })",
        ] {
            assert_eq!(read(&mut realm, wrong), None, "{wrong}");
        }
    }
}
