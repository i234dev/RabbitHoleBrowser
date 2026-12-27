//! The geometry an IntersectionObserver looks at, for a target and its
//! containing blocks in the main document: what `compute` in observers.js
//! works out through the CSSOM, without a declaration or a rectangle object
//! per step. The answers are the same (runs with `RH_VERIFY_OBSERVERS=1`
//! compare them); what is out of the ordinary is left to the script.

use crate::cssom::{arg_float_view, float_view_is, in_skipped_contents, resolved_value};
use crate::element::padding_box;
use crate::env::with_env;
use crate::host::{arg, node_of, state, with_doc, NodeRef};
use rabbithole_dom::{Document, NodeId};
use rabbithole_js::{JsResult, Realm, Value};
use rabbithole_style::ComputedStyle;
use std::collections::HashMap;
use std::rc::Rc;

/// What the walk reads of an element's style.
#[derive(Clone, Copy, Default)]
struct Digest {
    out_of_flow: bool,
    fixed: bool,
    positioned: bool,
    /// Contains absolutely positioned and fixed boxes.
    contains_all: bool,
    clip_path: bool,
    clips: (bool, bool),
    contains_paint: bool,
    contents: bool,
    /// Does not clip at its padding box (`overflow-clip-margin`, an <svg>).
    other_edge: bool,
}

/// One step up: the containing block and the rectangle it clips to.
#[derive(Clone, Copy)]
struct Step {
    parent: Option<NodeId>,
    clip: Option<[f64; 4]>,
    /// Left to the script.
    special: bool,
}

#[derive(Default)]
pub struct Observed {
    pass: u32,
    /// Kept as long as the element has the same style and is looked at.
    digests: HashMap<NodeId, (u32, Rc<ComputedStyle>, Digest)>,
    /// Of one pass: nothing moves while the targets are gone through.
    steps: HashMap<NodeId, Step>,
}

impl Observed {
    fn start(&mut self) {
        let last = self.pass;
        self.steps.clear();
        self.digests.retain(|_, d| d.0 == last);
        self.pass = last.wrapping_add(1);
    }
}

fn names(value: &str, words: &[&str]) -> bool {
    value.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).any(|w| words.contains(&w))
}

fn read(n: NodeRef) -> Digest {
    let value = |p: &str| resolved_value(n, p).unwrap_or_default();
    let effect = |p: &str| { let v = value(p); !v.is_empty() && v != "none" };
    let position = value("position");
    let (contain, overflow) = (value("contain"), value("overflow"));
    let some = !overflow.is_empty() && overflow != "visible";
    let edge = |p: &str| matches!(value(p).as_str(), "hidden" | "clip");
    let edges = some && (edge("overflow-x") || edge("overflow-y"));
    let svg = with_doc(0, |doc| doc.element(n.node).is_some_and(|e| e.ns == rabbithole_dom::Namespace::Svg && e.tag == "svg"));
    Digest {
        out_of_flow: matches!(position.as_str(), "fixed" | "absolute"),
        fixed: position == "fixed",
        positioned: position != "static",
        contains_all: effect("transform") || effect("perspective") || effect("filter") || effect("backdrop-filter")
            || names(&value("will-change"), &["transform", "perspective", "filter"])
            || names(&contain, &["paint", "layout", "strict", "content"]),
        clip_path: effect("clip-path"),
        clips: (some && !overflow.starts_with("visible "), some && !overflow.ends_with(" visible")),
        contains_paint: names(&contain, &["paint", "strict", "content"]),
        contents: value("display") == "contents",
        other_edge: edges && (svg || !matches!(value("overflow-clip-margin").as_str(), "" | "0px")),
    }
}

fn digest(node: NodeId) -> Option<Digest> {
    let style = with_env(|env| env.computed_style(node))?;
    let st = state();
    {
        let mut st = st.borrow_mut();
        let o = &mut st.render.observed;
        let pass = o.pass;
        if let Some(d) = o.digests.get_mut(&node).filter(|d| Rc::ptr_eq(&d.1, &style)) {
            d.0 = pass;
            return Some(d.2);
        }
    }
    let d = read(NodeRef { doc: 0, node });
    let mut st = st.borrow_mut();
    let o = &mut st.render.observed;
    let pass = o.pass;
    o.digests.insert(node, (pass, style, d));
    Some(d)
}

/// The parent element in the flat tree. `Err`: the script cannot see it
/// (a slot of a closed shadow tree).
fn parent_element(node: NodeId) -> Result<Option<NodeId>, ()> {
    with_doc(0, |doc| {
        let Some(p) = doc.flat_parent(node) else {
            // (A child of a host that no slot shows has no box.)
            return if doc.parent(node).is_some_and(|p| p != Document::ROOT) { Err(()) } else { Ok(None) };
        };
        if p == Document::ROOT || doc.element(p).is_none() {
            return Ok(None);
        }
        if doc.in_closed_slot(node, p) { Err(()) } else { Ok(Some(p)) }
    })
}

fn step(node: NodeId) -> Option<Step> {
    if let Some(s) = state().borrow().render.observed.steps.get(&node) {
        return Some(*s);
    }
    let special = Step { parent: None, clip: None, special: true };
    let d = digest(node)?;
    let found = (|| {
        if d.clip_path {
            return Err(());
        }
        let mut parent = parent_element(node)?;
        if d.out_of_flow {
            while let Some(p) = parent {
                let s = digest(p).ok_or(())?;
                if s.contains_all || (!d.fixed && s.positioned) {
                    break;
                }
                parent = parent_element(p)?;
            }
        }
        let Some(p) = parent else { return Ok(Step { parent, clip: None, special: false }) };
        let s = digest(p).ok_or(())?;
        let clips = (s.clips.0 || s.contains_paint, s.clips.1 || s.contains_paint);
        let clip = if (clips.0 || clips.1) && !s.contents {
            if s.other_edge && !s.contains_paint {
                return Err(());
            }
            let b = padding_box(NodeRef { doc: 0, node: p }).map(snap);
            let (low, high) = (f64::NEG_INFINITY, f64::INFINITY);
            Some([if clips.0 { b[0] } else { low }, if clips.1 { b[1] } else { low }, if clips.0 { b[2] } else { high }, if clips.1 { b[3] } else { high }])
        } else {
            None
        };
        Ok(Step { parent, clip, special: false })
    })()
    .unwrap_or(special);
    state().borrow_mut().render.observed.steps.insert(node, found);
    Some(found)
}

/// (As observers.js rounds edges.)
fn snap(v: f64) -> f64 {
    (v * 64.0 + 0.5).floor() / 64.0
}

const TO_SCRIPT: f64 = 0.0;
const NOT_RENDERED: f64 = 1.0;
const TO_VIEWPORT: f64 = 2.0;
const TO_ROOT: f64 = 3.0;
const SAME: f64 = 4.0;

fn look(target: NodeRef, root: Option<NodeRef>, out: &mut [f64; 9]) -> f64 {
    if target.doc != 0 || root.is_some_and(|r| r.doc != 0) || state().borrow().render.sheets_pending {
        return TO_SCRIPT;
    }
    let rect = with_env(|env| {
        env.ensure_layout();
        let r = env.node_client_rect(target.node).unwrap_or_default();
        if r.w == 0.0 && r.h == 0.0 && env.node_client_rects(target.node).is_empty() {
            return None;
        }
        let (sx, sy) = env.scroll();
        Some(r.translate(-sx, -sy))
    });
    let Some(r) = rect.filter(|_| !in_skipped_contents(target.node)) else { return NOT_RENDERED };
    let (x, y) = (r.x as f64, r.y as f64);
    let mut clip = [f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY];
    let mut cur = target.node;
    let mut end = TO_SCRIPT;
    for _ in 0..4096 {
        let Some(s) = step(cur).filter(|s| !s.special) else { return TO_SCRIPT };
        let Some(p) = s.parent else {
            end = TO_VIEWPORT;
            break;
        };
        if root.is_some_and(|r| r.node == p) {
            end = TO_ROOT;
            break;
        }
        if let Some(c) = s.clip {
            clip = [clip[0].max(c[0]), clip[1].max(c[1]), clip[2].min(c[2]), clip[3].min(c[3])];
        }
        cur = p;
    }
    *out = [x, y, x + r.w as f64, y + r.h as f64, clip[0], clip[1], clip[2], clip[3], 0.0];
    end
}

/// `observedGeometry(target, root, out)`: the edges of the target and of
/// what clips it up to `root` (an element or null) in `out`, and how the
/// walk ended (the constants above), also last in `out`. [`SAME`]: all is as
/// `out` already had it. Without arguments: a pass starts.
pub(crate) fn observed_geometry_native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        state().borrow_mut().render.observed.start();
        return Ok(Value::Undefined);
    }
    let Some(target) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Number(TO_SCRIPT)) };
    let root = arg(args, 1);
    let root = if root.is_object() {
        let Some(r) = node_of(realm, &root) else { return Ok(Value::Number(TO_SCRIPT)) };
        Some(r)
    } else {
        None
    };
    let mut out = [0.0; 9];
    let end = look(target, root, &mut out);
    out[8] = end;
    let array = arg(args, 2);
    if end != TO_SCRIPT && float_view_is(realm, &array, &out) {
        return Ok(Value::Number(SAME));
    }
    if !arg_float_view(realm, &array, &out) {
        return Ok(Value::Number(TO_SCRIPT));
    }
    Ok(Value::Number(end))
}
