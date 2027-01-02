//! The current default path of a 2D context, and `Path2D` (HTML "CanvasPath").
//!
//! A path is a list of numbers: an operation (0 move, 1 line, 2 quadratic,
//! 3 cubic, 4 close) followed by its points, already mapped by the transform
//! that was current when they were added. The state script would otherwise
//! keep in arrays is held by an object the page never sees.

use super::{decode_path, PathSeg};
use crate::host::*;
use rabbithole_js::{JsResult, ObjectId, Realm, Value};
use std::cell::Cell;
use std::f64::consts::PI;

const TAU: f64 = PI * 2.0;
pub(super) const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
/// A cleared path keeps its buffer up to this many numbers.
const KEPT_NUMBERS: usize = 1 << 12;
/// The longest path, in numbers.
const MAX_NUMBERS: usize = 1 << 23;
/// More numbers than any one operation adds.
const MOST_ADDED: usize = 40;

rabbithole_tls::thread_local! {
    /// The numbers all the paths of the thread have room for.
    static HELD: Cell<usize> = const { Cell::new(0) };
}

/// The room a path has, as counted in [`HELD`].
#[derive(Default)]
struct Room(usize);

impl Drop for Room {
    fn drop(&mut self) {
        let _ = HELD.try_with(|held| held.set(held.get().saturating_sub(self.0)));
    }
}

/// A point of a path: as it was given, in the user space of then, and as it was
/// recorded.
#[derive(Clone, Copy)]
struct Point {
    user: (f64, f64),
    at: (f64, f64),
}

impl Point {
    /// The point in the user space of the transform `m` (HTML: through its
    /// inverse). None: there is no inverse.
    fn under(&self, m: &[f64; 6]) -> Option<(f64, f64)> {
        if apply(m, self.user) == self.at {
            return Some(self.user);
        }
        let det = m[0] * m[3] - m[1] * m[2];
        let (x, y) = (self.at.0 - m[4], self.at.1 - m[5]);
        let p = ((m[3] * x - m[2] * y) / det, (m[0] * y - m[1] * x) / det);
        finite(&[p.0, p.1]).then_some(p)
    }
}

fn apply(m: &[f64; 6], (x, y): (f64, f64)) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

#[derive(Default)]
pub(super) struct Path {
    pub(super) ops: Vec<f64>,
    /// The last point and the first of its subpath.
    last: Option<Point>,
    start: Option<Point>,
    room: Room,
}

fn finite(v: &[f64]) -> bool {
    v.iter().all(|n| n.is_finite())
}

fn hypot(x: f64, y: f64) -> f64 {
    (0.0 + x * x + y * y).sqrt()
}

impl Path {
    fn point(&mut self, m: &[f64; 6], x: f64, y: f64) -> Option<Point> {
        let at = apply(m, (x, y));
        self.ops.extend_from_slice(&[at.0, at.1]);
        Some(Point { user: (x, y), at })
    }

    fn has_room(&self, more: usize) -> bool {
        self.ops.capacity() - self.ops.len() >= more
    }

    /// Make room for `more` numbers. False: that is more than a path, or all
    /// of them together (`limit` bytes), may take.
    fn reserve(&mut self, more: usize, limit: u64) -> bool {
        let (len, capacity) = (self.ops.len(), self.ops.capacity());
        if len + more <= capacity {
            return true;
        }
        let wanted = (len + more).max(capacity * 2).min(MAX_NUMBERS.max(len + more));
        let others = HELD.with(Cell::get) - self.room.0;
        if len + more > MAX_NUMBERS || ((others + wanted) * std::mem::size_of::<f64>()) as u64 > limit || self.ops.try_reserve_exact(wanted - len).is_err() {
            return false;
        }
        self.room.0 = self.ops.capacity();
        HELD.with(|held| held.set(others + self.room.0));
        true
    }

    fn clear(&mut self) {
        if self.ops.capacity() > KEPT_NUMBERS {
            *self = Path::default();
        } else {
            self.ops.clear();
            (self.last, self.start) = (None, None);
        }
    }

    /// Add the operations `added`. What follows them begins at their last point,
    /// in a new subpath (HTML "addPath").
    fn add(&mut self, added: &[f64]) {
        self.ops.extend_from_slice(added);
        let (mut i, mut last, mut start) = (0, None, None);
        while i < added.len() {
            let kind = added[i] as usize;
            let to = i + 1 + if kind < 4 { 2 * kind.max(1) } else { 0 };
            match kind {
                4 => last = start,
                _ => last = Some((added[to - 2], added[to - 1])),
            }
            if kind == 0 {
                start = last;
            }
            i = to;
        }
        if let Some((x, y)) = last {
            self.move_to(&IDENTITY, x, y);
        }
    }

    // (Points with a coordinate that is not finite are ignored.)
    fn move_to(&mut self, m: &[f64; 6], x: f64, y: f64) {
        if !finite(&[x, y]) {
            return;
        }
        self.ops.push(0.0);
        self.last = self.point(m, x, y);
        self.start = self.last;
    }

    fn line_to(&mut self, m: &[f64; 6], x: f64, y: f64) {
        if !finite(&[x, y]) {
            return;
        }
        if self.last.is_none() {
            return self.move_to(m, x, y);
        }
        self.ops.push(1.0);
        self.last = self.point(m, x, y);
    }

    fn quad_to(&mut self, m: &[f64; 6], v: [f64; 4]) {
        if !finite(&v) {
            return;
        }
        if self.last.is_none() {
            self.move_to(m, v[0], v[1]);
        }
        self.ops.push(2.0);
        self.point(m, v[0], v[1]);
        self.last = self.point(m, v[2], v[3]);
    }

    fn cubic_to(&mut self, m: &[f64; 6], v: [f64; 6]) {
        if !finite(&v) {
            return;
        }
        if self.last.is_none() {
            self.move_to(m, v[0], v[1]);
        }
        self.ops.push(3.0);
        self.point(m, v[0], v[1]);
        self.point(m, v[2], v[3]);
        self.last = self.point(m, v[4], v[5]);
    }

    fn close(&mut self) {
        if self.last.is_some() {
            self.ops.push(4.0);
            self.last = self.start;
        }
    }

    pub(super) fn rect(&mut self, m: &[f64; 6], [x, y, w, h]: [f64; 4]) {
        if !finite(&[x, y, w, h]) {
            return;
        }
        self.move_to(m, x, y);
        self.line_to(m, x + w, y);
        self.line_to(m, x + w, y + h);
        self.line_to(m, x, y + h);
        self.close();
    }

    /// An arc of the ellipse, as one cubic per quarter turn or part of one
    /// (`rx` and `ry` are not negative).
    fn ellipse(&mut self, m: &[f64; 6], v: [f64; 7], ccw: bool) {
        if !finite(&v) {
            return;
        }
        let [x, y, rx, ry, rot, a0, a1] = v;
        let mut sweep = a1 - a0;
        if !ccw && sweep >= TAU {
            sweep = TAU;
        } else if ccw && -sweep >= TAU {
            sweep = -TAU;
        } else if !ccw && sweep < 0.0 {
            sweep = sweep % TAU + TAU;
        } else if ccw && sweep > 0.0 {
            sweep = sweep % TAU - TAU;
        }
        // (`Math.cos` and `Math.sin`: one call for both, which the compiler
        // would make, can differ from them in the last bit.)
        let turn = |a: f64| (a.cos(), std::hint::black_box(a).sin());
        let (cr, sr) = turn(rot);
        // The point at an angle, and the curve's direction there.
        let at = |a: f64| {
            let (cos, sin) = turn(a);
            let (ex, ey) = (rx * cos, ry * sin);
            let (dx, dy) = (-rx * sin, ry * cos);
            ((x + ex * cr - ey * sr, y + ex * sr + ey * cr), (dx * cr - dy * sr, dx * sr + dy * cr))
        };
        let (p0, _) = at(a0);
        self.line_to(m, p0.0, p0.1);
        let n = (sweep.abs() / (PI / 2.0)).ceil().max(1.0);
        let step = sweep / n;
        let k = (4.0 / 3.0) * (step / 4.0).tan();
        for i in 0..n as u32 {
            let s = a0 + step * i as f64;
            let ((sx, sy), (dsx, dsy)) = at(s);
            let ((ex, ey), (dex, dey)) = at(s + step);
            self.cubic_to(m, [sx + k * dsx, sy + k * dsy, ex - k * dex, ey - k * dey, ex, ey]);
        }
    }

    fn arc_to(&mut self, m: &[f64; 6], [x1, y1, x2, y2, r]: [f64; 5]) {
        if self.last.is_none() {
            self.move_to(m, x1, y1);
        }
        let Some((x0, y0)) = self.last.and_then(|last| last.under(m)) else { return self.line_to(m, x1, y1) };
        let (v1, v2) = ((x0 - x1, y0 - y1), (x2 - x1, y2 - y1));
        let (l1, l2) = (hypot(v1.0, v1.1), hypot(v2.0, v2.1));
        let cross = v1.0 * v2.1 - v1.1 * v2.0;
        if l1 == 0.0 || l2 == 0.0 || r == 0.0 || cross.abs() < 1e-9 {
            return self.line_to(m, x1, y1);
        }
        let ang = ((v1.0 * v2.0 + v1.1 * v2.1) / (l1 * l2)).clamp(-1.0, 1.0).acos();
        let dd = r / (ang / 2.0).tan();
        let t1 = (x1 + (v1.0 / l1) * dd, y1 + (v1.1 / l1) * dd);
        let t2 = (x1 + (v2.0 / l2) * dd, y1 + (v2.1 / l2) * dd);
        let bis = (v1.0 / l1 + v2.0 / l2, v1.1 / l1 + v2.1 / l2);
        let bl = hypot(bis.0, bis.1);
        let dc = r / (ang / 2.0).sin();
        let c = (x1 + (bis.0 / bl) * dc, y1 + (bis.1 / bl) * dc);
        self.line_to(m, t1.0, t1.1);
        let (a0, a1) = ((t1.1 - c.1).atan2(t1.0 - c.0), (t2.1 - c.1).atan2(t2.0 - c.0));
        self.ellipse(m, [c.0, c.1, r, r, 0.0, a0, a1], cross > 0.0);
    }
}

/// The numbers of path operations `ops` mapped by `m`.
fn mapped(ops: &[f64], m: &[f64; 6]) -> Vec<f64> {
    let mut out = Vec::with_capacity(ops.len() + MOST_ADDED);
    let mut i = 0;
    while i < ops.len() {
        let points = match ops[i] as u32 {
            0 | 1 => 1,
            2 => 2,
            3 => 3,
            _ => 0,
        };
        out.push(ops[i]);
        for p in ops[i + 1..i + 1 + 2 * points].chunks_exact(2) {
            let at = apply(m, (p[0], p[1]));
            out.extend_from_slice(&[at.0, at.1]);
        }
        i += 1 + 2 * points;
    }
    out
}

// ------------------------------------------------------------- natives

/// The numeric arguments from `at` on (WebIDL "unrestricted double").
fn numbers<const N: usize>(realm: &mut Realm, args: &[Value], at: usize) -> JsResult<[f64; N]> {
    let mut out = [f64::NAN; N];
    for (i, n) in out.iter_mut().enumerate() {
        *n = match args.get(at + i) {
            Some(v) => match v.as_number() {
                Some(n) => n,
                None => realm.to_number(v.clone())?,
            },
            None => f64::NAN,
        };
    }
    Ok(out)
}

/// The transform in an array of six numbers; the identity for none.
pub(super) fn matrix(realm: &Realm, v: &Value) -> [f64; 6] {
    let mut m = IDENTITY;
    if let Some(e) = v.as_object().and_then(|o| realm.obj(o).array_elements()).filter(|e| e.len() == 6) {
        for (n, v) in m.iter_mut().zip(e) {
            *n = v.as_number().unwrap_or(f64::NAN);
        }
    }
    m
}

fn path_mut<'a>(realm: &'a mut Realm, v: &Value) -> Option<&'a mut Path> {
    realm.host_data_mut::<Path>(v.as_object()?)
}

/// Make room for `more` numbers in the path `v`. What the paths no one holds
/// any more take counts until they are collected: that is done before a path
/// is refused.
fn reserve(realm: &mut Realm, v: &Value, more: usize, args: &[Value]) -> JsResult<()> {
    let Some(before) = path_mut(realm, v).map(|p| p.room.0) else { return Err(realm.throw_type_error("Illegal invocation")) };
    let limit = super::budget() / 4;
    let mut fits = path_mut(realm, v).is_some_and(|p| p.reserve(more, limit));
    if !fits && path_mut(realm, v).is_some_and(|p| p.ops.len() + more <= MAX_NUMBERS) {
        // (Where nothing can be collected, as in a comparison function of
        // `sort`, the limit gives way.)
        let held = [args, std::slice::from_ref(v)].concat();
        let collected = realm.collect_in_native(&held);
        fits = path_mut(realm, v).is_some_and(|p| p.reserve(more, if collected { limit } else { limit * 2 }));
        if !fits && collected {
            // (It may have kept paths that only look in use.)
            let mut looks = 0;
            realm.for_each_kept_by_stack(&held, &mut |data| looks += data.downcast_ref::<Path>().map_or(0, |p| (p.room.0 * std::mem::size_of::<f64>()) as u64));
            if looks > 0 {
                realm.hasten_exact_cycle();
                fits = path_mut(realm, v).is_some_and(|p| p.reserve(more, limit + looks.min(limit / super::sources::INEXACT_LEAVE)));
            }
        }
    }
    if !fits {
        return Err(too_long(realm));
    }
    let grown = path_mut(realm, v).map_or(0, |p| p.room.0.saturating_sub(before));
    if grown > 0 {
        realm.note_external_bytes((grown * std::mem::size_of::<f64>()) as isize);
    }
    Ok(())
}

fn too_long(realm: &mut Realm) -> Value {
    realm.throw_range_error("The path is too long")
}

/// Change the path `args[0]` with the transform `args[1]`, adding at most
/// `more` numbers.
fn change(realm: &mut Realm, args: &[Value], more: usize, f: impl FnOnce(&mut Path, &[f64; 6])) -> JsResult<Value> {
    let m = matrix(realm, &arg(args, 1));
    let path = arg(args, 0);
    if let Some(p) = path_mut(realm, &path).filter(|p| p.has_room(more)) {
        f(p, &m);
        return Ok(Value::Undefined);
    }
    reserve(realm, &path, more, args)?;
    if let Some(p) = path_mut(realm, &path) {
        f(p, &m);
    }
    Ok(Value::Undefined)
}

/// The segments of the path `v`, mapped by the transform `m` when given.
pub(super) fn segments(realm: &mut Realm, v: &Value, m: &Value) -> JsResult<Vec<PathSeg>> {
    let by = (!m.is_nullish()).then(|| matrix(realm, m));
    match v.as_object().and_then(|o| realm.host_data::<Path>(o)) {
        Some(p) => Ok(match by {
            Some(m) => decode_path(&mapped(&p.ops, &m)),
            None => decode_path(&p.ops),
        }),
        None => Err(realm.throw_type_error("Illegal invocation")),
    }
}

/// `canvasPath([path])`: a new path, or a copy of one.
fn new_path(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let obj: ObjectId = realm.new_object_with_proto(None);
    realm.set_host_data(obj, Box::new(Path::default()), rabbithole_js::Holds::Nothing);
    let path = Value::Object(obj);
    let given = arg(args, 0);
    if let Some(len) = path_mut(realm, &given).map(|from| from.ops.len()) {
        reserve(realm, &path, len, args)?;
        // (Taken out for the copy: both are in the heap.)
        let Some(mut copy) = path_mut(realm, &path).map(std::mem::take) else { return Ok(path) };
        if let Some(from) = path_mut(realm, &given) {
            copy.ops.extend_from_slice(&from.ops);
            (copy.last, copy.start) = (from.last, from.start);
        }
        if let Some(p) = path_mut(realm, &path) {
            *p = copy;
        }
    }
    Ok(path)
}

/// `canvasPathClear(path)`
fn clear(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(p) = path_mut(realm, &arg(args, 0)) {
        p.clear();
    }
    Ok(Value::Undefined)
}

/// `canvasPathNumbers(path[, matrix])`: its operations, as an array.
fn path_numbers(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let by = args.get(1).filter(|m| !m.is_nullish()).map(|m| matrix(realm, m));
    let Some(p) = arg(args, 0).as_object().and_then(|o| realm.host_data::<Path>(o)) else {
        return Err(realm.throw_type_error("Illegal invocation"));
    };
    let ops = match by {
        Some(m) => mapped(&p.ops, &m),
        None => p.ops.clone(),
    };
    Ok(realm.new_array_value(ops.into_iter().map(Value::Number).collect()))
}

/// `canvasPathAdd(path, other, matrix)`: `Path2D.addPath`.
fn add_path(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let m = matrix(realm, &arg(args, 2));
    let Some(added) = arg(args, 1).as_object().and_then(|o| realm.host_data::<Path>(o)).map(|p| mapped(&p.ops, &m)) else {
        return Err(realm.throw_type_error("Illegal invocation"));
    };
    change(realm, args, added.len() + MOST_ADDED, |p, _| p.add(&added))
}

// `(path, matrix, ...the operation's own arguments)`:

fn move_to(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let [x, y] = numbers(realm, args, 2)?;
    change(realm, args, MOST_ADDED, |p, m| p.move_to(m, x, y))
}

fn line_to(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let [x, y] = numbers(realm, args, 2)?;
    change(realm, args, MOST_ADDED, |p, m| p.line_to(m, x, y))
}

fn quad_to(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let v = numbers(realm, args, 2)?;
    change(realm, args, MOST_ADDED, |p, m| p.quad_to(m, v))
}

fn cubic_to(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let v = numbers(realm, args, 2)?;
    change(realm, args, MOST_ADDED, |p, m| p.cubic_to(m, v))
}

fn close(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    change(realm, args, MOST_ADDED, |p, _| p.close())
}

fn rect(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let v = numbers(realm, args, 2)?;
    change(realm, args, MOST_ADDED, |p, m| p.rect(m, v))
}

/// `canvasOnlyRect(path, matrix, x, y, w, h)`: the path becomes that
/// rectangle. False: a number is not finite.
fn only_rect(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let v: [f64; 4] = numbers(realm, args, 2)?;
    if !finite(&v) {
        return Ok(Value::Bool(false));
    }
    change(realm, args, MOST_ADDED, |p, m| {
        p.clear();
        p.rect(m, v);
    })?;
    Ok(Value::Bool(true))
}

/// The error for a radius below zero.
fn negative(realm: &mut Realm, what: &str, r: f64) -> JsResult<Value> {
    let r = realm.to_rust_string(Value::Number(r))?;
    Err(crate::misc::dom_exception(realm, "IndexSizeError", &format!("The {what} provided ({r}) is negative.")))
}

/// `arc(x, y, radius, startAngle, endAngle, counterclockwise)`
fn arc(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let v: [f64; 5] = numbers(realm, args, 2)?;
    let ccw = realm.to_boolean(&arg(args, 7));
    if !finite(&v) {
        return Ok(Value::Undefined);
    }
    let [x, y, r, a0, a1] = v;
    if r < 0.0 {
        return negative(realm, "radius", r);
    }
    change(realm, args, MOST_ADDED, |p, m| p.ellipse(m, [x, y, r, r, 0.0, a0, a1], ccw))
}

fn ellipse(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let v: [f64; 7] = numbers(realm, args, 2)?;
    let ccw = realm.to_boolean(&arg(args, 9));
    if !finite(&v) {
        return Ok(Value::Undefined);
    }
    for (r, what) in [(v[2], "major-axis radius"), (v[3], "minor-axis radius")] {
        if r < 0.0 {
            return negative(realm, what, r);
        }
    }
    change(realm, args, MOST_ADDED, |p, m| p.ellipse(m, v, ccw))
}

fn arc_to(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let v: [f64; 5] = numbers(realm, args, 2)?;
    if !finite(&v) {
        return Ok(Value::Undefined);
    }
    if v[4] < 0.0 {
        return negative(realm, "radius", v[4]);
    }
    change(realm, args, MOST_ADDED, |p, m| p.arc_to(m, v))
}

pub(super) fn install(realm: &mut Realm, o: ObjectId) {
    realm.define_method(o, "canvasPath", 1, new_path);
    realm.define_method(o, "canvasPathClear", 1, clear);
    realm.define_method(o, "canvasPathNumbers", 2, path_numbers);
    realm.define_method(o, "canvasPathAdd", 3, add_path);
    realm.define_method(o, "canvasMoveTo", 4, move_to);
    realm.define_method(o, "canvasLineTo", 4, line_to);
    realm.define_method(o, "canvasQuadTo", 6, quad_to);
    realm.define_method(o, "canvasCubicTo", 8, cubic_to);
    realm.define_method(o, "canvasClose", 1, close);
    realm.define_method(o, "canvasRect", 6, rect);
    realm.define_method(o, "canvasOnlyRect", 6, only_rect);
    realm.define_method(o, "canvasArc", 8, arc);
    realm.define_method(o, "canvasEllipse", 10, ellipse);
    realm.define_method(o, "canvasArcTo", 7, arc_to);
}

#[cfg(test)]
#[path = "path_tests.rs"]
mod tests;
