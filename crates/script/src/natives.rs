//! `__rhNative`: internal helpers the JavaScript-implemented Web APIs (the
//! `js/*.js` files) use to reach the DOM / engine. The global is removed
//! once those files have captured it.

use crate::env::with_env;
use rabbithole_js::V;
use crate::host::*;
use rabbithole_dom::Document;
use rabbithole_js::{JsResult, Realm, Value};

/// Why the rendering hook should run again.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum RenderDirt {
    #[default]
    None,
    /// Only the DOM changed: whether that moved anything is known once
    /// layout is up to date (see `HostEnv::rendered_stamp`).
    Mutated,
    Invalid,
}

/// State of the "update the rendering" hook (Intersection/Resize observers).
#[derive(Default)]
pub struct RenderState {
    pub sheets_pending: bool,
    pub hook: Option<Value>,
    pub active: bool,
    pub dirty: RenderDirt,
    /// What the hook saw at its last run.
    last_stamp: Option<u64>,
    pub last_run: f64,
    pub last_scroll: (f32, f32),
    pub last_viewport: (f32, f32),
    /// Refresh the index from the live wrappers on the next delivery.
    targets_changed: bool,
    /// Sorted targets and explicit roots, without retaining JS wrappers.
    /// None means the whole page can matter (visibility or foreign nodes).
    pub transform_targets: Option<Vec<rabbithole_dom::NodeId>>,
    pub(crate) observed: crate::observed::Observed,
}

impl RenderState {
    /// Observers must look again.
    pub(crate) fn invalidate(&mut self) {
        self.dirty = RenderDirt::Invalid;
    }

    /// The DOM changed.
    pub(crate) fn mutated(&mut self) {
        self.dirty = self.dirty.max(RenderDirt::Mutated);
    }

    /// Adoption repoints an existing wrapper to a different arena slot.
    /// Drop the old index immediately, even for an out-and-back move in
    /// the same task. Foreign targets can also become local again.
    pub(crate) fn node_adopted(&mut self, from: NodeRef) {
        if !self.active || self.targets_changed {
            return;
        }
        if let Some(targets) = &self.transform_targets {
            if from.doc != 0 || targets.binary_search(&from.node).is_err() {
                return;
            }
        }
        self.transform_targets = None;
        self.targets_changed = true;
        self.invalidate();
    }
}

fn next_close_sequence(_: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    let order = with_env(|env| env.doc().next_close_sequence());
    Ok(Value::Number(order as f64))
}

/// Run the rendering hook if observers are active and something changed
/// (DOM, scroll, viewport) at most once per frame (`frame`: a frame is
/// about to be painted, the hook runs whatever the time since the last
/// run). Returns whether it ran.
pub(crate) fn update_rendering(realm: &mut Realm, now: f64, frame: bool) -> bool {
    let (hook, due) = {
        let st = state();
        let st = st.borrow();
        let r = &st.render;
        (r.hook.clone(), r.active && (frame || now - r.last_run >= 16.0))
    };
    let Some(hook) = hook else { return false };
    if !due {
        return false;
    }
    let (scroll, viewport) = with_env(|env| (env.scroll(), env.viewport()));
    let (dirty, moved) = {
        let st = state();
        let st = st.borrow();
        let r = &st.render;
        (r.dirty, scroll != r.last_scroll || viewport != r.last_viewport || r.targets_changed)
    };
    if dirty == RenderDirt::None && !moved {
        return false;
    }
    // Pages keep changing what is not on the screen (links added to the
    // head, attributes no rule reads): with the same boxes and styles as
    // at the last run the observers would find what they found then.
    let stamp = with_env(|env| env.rendered_stamp());
    let unmoved;
    let targets_changed = {
        let st = state();
        let mut st = st.borrow_mut();
        let r = &mut st.render;
        r.dirty = RenderDirt::None;
        unmoved = dirty == RenderDirt::Mutated && !moved && stamp.is_some() && stamp == r.last_stamp;
        if unmoved && !verify_observers() {
            return false;
        }
        r.last_stamp = stamp;
        r.last_run = now;
        r.last_scroll = scroll;
        r.last_viewport = viewport;
        std::mem::take(&mut r.targets_changed)
    };
    call_logged(realm, &hook, Value::Undefined, &[Value::Bool(targets_changed), Value::Bool(unmoved)], "update the rendering");
    !unmoved
}

/// Debug builds, and runs with `RH_VERIFY_OBSERVERS=1`, measure also when
/// nothing moved and stop if an observer had something to report.
fn verify_observers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| cfg!(debug_assertions) || std::env::var("RH_VERIFY_OBSERVERS").is_ok_and(|v| v == "1"))
}

fn o_verify(realm: &mut Realm, o: rabbithole_js::ObjectId) {
    realm.define_property(o, "verifyObservers", Value::Bool(verify_observers()), rabbithole_js::ALL);
}

/// `missedObservation(kind, target)`: see [`verify_observers`].
fn missed_observation(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let kind = match args.first() {
        Some(v) => realm.to_rust_string(v.clone())?,
        None => String::new(),
    };
    let target = args.get(1).and_then(|v| node_of(realm, v)).map(|n| with_doc(n.doc, |d| format!("<{}> #{:?}", d.tag(n.node).unwrap_or("?"), d.attr(n.node, "id"))));
    eprintln!("RH_VERIFY_OBSERVERS: a skipped rendering update missed a change ({kind}) of {target:?}");
    // (A panic would be caught at the script boundary.)
    std::process::abort()
}

/// When the rendering hook will next want to run (if pending).
pub(crate) fn render_due(st: &HostState) -> Option<f64> {
    let r = &st.render;
    (r.active && r.hook.is_some() && r.dirty != RenderDirt::None).then(|| r.last_run + 16.0)
}

/// The DOM node a `Document` / `ShadowRoot` / element argument refers to.
fn target_node(realm: &mut Realm, v: &Value) -> JsResult<NodeRef> {
    match node_of(realm, v) {
        Some(n) => Ok(n),
        None => Err(realm.throw_type_error("expected a node")),
    }
}

fn string_list(realm: &mut Realm, v: &Value) -> JsResult<Vec<String>> {
    let mut out = Vec::new();
    if !v.is_object() {
        return Ok(out);
    }
    let len = realm.get_str(v.clone(), "length")?;
    let len = realm.to_number(len)? as usize;
    for i in 0..len.min(100_000) {
        let s = realm.get_str(v.clone(), &i.to_string())?;
        match s.v() {
            V::String(js) if js.len() >= CACHED_TEXT_MIN => out.push(cached_text(js)),
            _ => out.push(realm.to_rust_string(s)?),
        }
    }
    Ok(out)
}

/// Strings at least this long go through [`cached_text`].
const CACHED_TEXT_MIN: usize = 1024;

rabbithole_tls::thread_local! {
    /// Recently converted large strings (stylesheet texts handed over by
    /// `adoptedStyleSheets` again and again), most recent last.
    static TEXT_CACHE: std::cell::RefCell<Vec<(rabbithole_js::JsStr, std::rc::Rc<str>)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The Rust form of a large string, converting each distinct JS string
/// (by identity, then by contents) from UTF-16 only once.
fn cached_text(js: &rabbithole_js::JsStr) -> String {
    const MAX_ENTRIES: usize = 64;
    const MAX_UNITS: usize = 16 << 20;
    TEXT_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let hit = c.iter().rposition(|(k, _)| k.ptr_eq(js)).or_else(|| {
            let units = js.as_units();
            c.iter().rposition(|(k, _)| k.len() == units.len() && k.as_units() == units)
        });
        if let Some(i) = hit {
            let e = c.remove(i);
            let text = e.1.to_string();
            c.push((js.clone(), e.1));
            return text;
        }
        let text = js.to_rust_string();
        c.push((js.clone(), std::rc::Rc::from(text.as_str())));
        let mut total: usize = c.iter().map(|(k, _)| k.len()).sum();
        while c.len() > MAX_ENTRIES || (total > MAX_UNITS && c.len() > 1) {
            total -= c[0].0.len();
            c.remove(0);
        }
        text
    })
}

/// `setAdoptedStyles(documentOrShadowRoot, [cssText...], hasAdoptedSheets)`
fn set_adopted_styles(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = target_node(realm, &arg(args, 0))?;
    let texts = string_list(realm, &arg(args, 1))?;
    let has_adopted_sheets = realm.to_boolean(&arg(args, 2));
    let changed = with_doc(n.doc, |doc| {
        // An empty entry still tracks a shadow root whose disabled sheets
        // must be cleared if the root changes owner document.
        if texts.is_empty() && !(has_adopted_sheets && doc.is_shadow_root(n.node)) {
            doc.adopted_styles.remove(&n.node).is_some()
        } else if doc.adopted_styles.get(&n.node) == Some(&texts) {
            // Same sheets again (frameworks re-adopt on every render):
            // nothing to restyle.
            false
        } else {
            doc.adopted_styles.insert(n.node, texts);
            true
        }
    });
    if n.doc == 0 && changed {
        mark_dirty();
    }
    Ok(Value::Undefined)
}

rabbithole_tls::thread_local! {
    static CSSOM_COUNTS: std::cell::Cell<[u64; 5]> = const { std::cell::Cell::new([0; 5]) };
}

/// `cssomCount(kind)`: the CSSOM shim counts its work here (split calls,
/// parses, flushes, sheet texts sent, rule texts serialized) so tests can
/// observe it; no page-visible surface.
fn cssom_count(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let i = realm.to_number(arg(args, 0))? as usize;
    CSSOM_COUNTS.with(|c| {
        let mut a = c.get();
        if let Some(x) = a.get_mut(i) {
            *x += 1;
        }
        c.set(a);
    });
    Ok(Value::Undefined)
}

/// The CSSOM shim's work counters on this thread: [split calls, parses,
/// flushes, sheet texts sent to the engine, rule texts serialized].
pub fn cssom_counts() -> [u64; 5] {
    CSSOM_COUNTS.with(|c| c.get())
}

pub(crate) fn set_sheets_pending(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    state().borrow_mut().render.sheets_pending = realm.to_boolean(&arg(args, 0));
    Ok(Value::Undefined)
}

/// `setSheetText(styleOrLinkElement, cssText | null)`: the CSSOM of an
/// element's sheet was modified (insertRule, ...): render `cssText` instead
/// of the element's own source while that source is unchanged.
/// Whether the `<style>` / `<link>` element's sheet was refused (Content
/// Security Policy or Subresource Integrity): it then has no sheet.
fn sheet_refused(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = target_node(realm, &arg(args, 0))?;
    Ok(Value::Bool(with_doc(n.doc, |doc| !doc.blocked_sheets.is_empty() && doc.blocked_sheets.contains(&n.node))))
}

/// `sheetGen(node)`: the stylesheet generation of the node's document (see
/// `Document::sheet_gen`); -1 for a non-node.
fn sheet_gen(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Number(-1.0)) };
    Ok(Value::Number(with_doc(n.doc, |doc| doc.sheet_gen()) as f64))
}

fn set_sheet_text(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = target_node(realm, &arg(args, 0))?;
    let text = arg(args, 1);
    let text = if text.is_nullish() { None } else { Some(realm.to_rust_string(text)?) };
    with_doc(n.doc, |doc| {
        let source = doc.text_content(n.node);
        match text {
            Some(t) => {
                doc.sheet_overrides.insert(n.node, (source, t));
            }
            None => {
                doc.sheet_overrides.remove(&n.node);
            }
        }
    });
    if n.doc == 0 {
        mark_dirty();
    }
    Ok(Value::Undefined)
}

/// The sheet of the `<link>` element `v`, as its document may see it.
fn linked_sheet(realm: &mut Realm, v: &Value) -> JsResult<crate::env::LinkedSheet> {
    let n = target_node(realm, v)?;
    let frame = frame_id_of(n.doc);
    Ok(if n.doc == 0 || frame.is_some() { with_env(|env| env.linked_sheet(frame, n.node)) } else { crate::env::LinkedSheet::NotLoaded })
}

/// `linkedSheetLoaded(linkElement)`: whether the element has a sheet.
fn linked_sheet_loaded(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(!matches!(linked_sheet(realm, &arg(args, 0))?, crate::env::LinkedSheet::NotLoaded)))
}

/// `linkedSheetText(linkElement, wantText)`: throws a SecurityError unless
/// the element's document may read the sheet's rules; else its text if
/// `wantText`, and `true` if not. Null while there is no sheet.
fn linked_sheet_text(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let sheet = linked_sheet(realm, &arg(args, 0))?;
    sheet_text(realm, sheet, &arg(args, 1))
}

/// Read the exact stylesheet variant that its parent requested. The
/// author-visible href does not contain its request modifiers.
fn imported_sheet_text(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let owner = arg(args, 0);
    if matches!(owner, Value::Undefined | Value::Null) {
        return Ok(Value::Null);
    }
    let url = arg_str(realm, args, 1)?;
    let suffix = arg_str(realm, args, 3)?;
    let source = arg_str(realm, args, 4)?;
    let modifiers = if suffix.is_empty() {
        rabbithole_css::UrlModifiers::default()
    } else {
        let tokens = rabbithole_css::Tokenizer::tokenize(&format!("url(\"\"{suffix})"));
        let Some((_, modifiers)) = rabbithole_css::urls::parse_url(&tokens) else { return Ok(Value::Null) };
        modifiers
    };
    let n = target_node(realm, &owner)?;
    let frame = frame_id_of(n.doc);
    let sheet = if n.doc == 0 || frame.is_some() {
        with_env(|env| env.imported_sheet(frame, n.node, &url, &modifiers, &source))
    } else {
        crate::env::LinkedSheet::NotLoaded
    };
    sheet_text(realm, sheet, &arg(args, 2))
}

fn sheet_text(realm: &mut Realm, sheet: crate::env::LinkedSheet, want: &Value) -> JsResult<Value> {
    use crate::env::LinkedSheet;
    match sheet {
        LinkedSheet::Text(text) => Ok(if realm.to_boolean(want) { Value::str(&text) } else { Value::Bool(true) }),
        LinkedSheet::NotReadable => Err(crate::misc::dom_exception(realm, "SecurityError", "Failed to read the 'cssRules' property from 'CSSStyleSheet': Cannot access rules")),
        LinkedSheet::NotLoaded => Ok(Value::Null),
    }
}

/// `isShadowRoot(node)`
fn is_shadow_root(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(node_of(realm, &arg(args, 0)).map(crate::shadow::is_shadow_root).unwrap_or(false)))
}

/// `nodeKey(node)`: a stable number identifying a node (for JS maps).
fn node_key(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    Ok(match node_of(realm, &arg(args, 0)) {
        Some(n) => Value::Number((n.doc as f64) * 4294967296.0 + n.node as f64),
        None => Value::Null,
    })
}

/// `rootNode(node)`: the node's tree root (document or shadow root).
fn document_root(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    Ok(wrap_main(realm, Document::ROOT))
}

/// `setRenderHook(fn)`: called during "update the rendering" (observers).
fn set_render_hook(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let f = arg(args, 0);
    root_value(realm, &f);
    state().borrow_mut().render.hook = Some(f);
    Ok(Value::Undefined)
}

/// `setResourceTimingHook(fn)`: receives arrays of subresource timing
/// records (see `ScriptHost::deliver_resource_timings`).
fn set_resource_timing_hook(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let f = arg(args, 0);
    root_value(realm, &f);
    state().borrow_mut().resource_timing_hook = Some(f);
    Ok(Value::Undefined)
}

/// `setLongTaskHook(fn)`: receives `(startTime, duration)` of every task of
/// 50 ms or more (see `ScriptHost::report_long_task`).
fn set_long_task_hook(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let f = arg(args, 0);
    root_value(realm, &f);
    state().borrow_mut().long_task_hook = Some(f);
    Ok(Value::Undefined)
}

/// `setResourceTimingWanted(bool)`: false while perf.js would drop every
/// new resource entry; records are then discarded before any script work.
fn set_resource_timing_wanted(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let wanted = realm.to_boolean(&arg(args, 0));
    state().borrow_mut().resource_timing_wanted = wanted;
    Ok(Value::Undefined)
}

/// `setRenderObservers(active)`: whether any IntersectionObserver /
/// ResizeObserver is observing (the host only runs the hook then).
fn set_render_observers(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let on = realm.to_boolean(&arg(args, 0));
    let st = state();
    let mut st = st.borrow_mut();
    st.render.active = on;
    st.render.targets_changed = on;
    st.render.transform_targets = None;
    Ok(Value::Undefined)
}

/// An ordinary transform can only move a box in its own subtree. A
/// visibility observer or a node in another document keeps the full check.
fn set_render_targets(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let targets = arg(args, 0).as_object().and_then(|id| realm.obj(id).array_elements()).and_then(|values| {
        values.iter().map(|value| node_of(realm, value).filter(|n| n.doc == 0).map(|n| n.node)).collect::<Option<Vec<_>>>()
    });
    state().borrow_mut().render.transform_targets = targets.filter(|v| !v.is_empty()).map(|mut ids| {
        ids.sort_unstable();
        ids.dedup();
        ids
    });
    Ok(Value::Undefined)
}

/// `requestRenderUpdate()`: run the hook at the next rendering opportunity.
fn request_render_update(_realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    state().borrow_mut().render.invalidate();
    Ok(Value::Undefined)
}

/// `frameVisibility()`: see `HostEnv::frame_visible_in_top`; `null` in a
/// top-level document.
fn frame_visibility(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    match with_env(|env| env.frame_visible_in_top()) {
        Some(v) => Ok(realm.new_array_value(v.iter().map(|n| Value::Number(*n as f64)).collect())),
        None => Ok(Value::Null),
    }
}

/// `setFactory(name, fn)`: JS constructors the natives use to build
/// objects (e.g. "rect" for DOMRect).
/// `editingImpl(spec)`: the lazily compiled editing implementation
/// (editing_impl.js) or, with `spec`, the editing specification algorithms
/// (editing_spec.js); each evaluates to a factory.
fn editing_impl(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if realm.to_boolean(&arg(args, 0)) {
        realm.eval_builtin(include_str!("js/editing_spec.js"), "rabbithole:editing_spec.js")
    } else {
        realm.eval_builtin(include_str!("js/editing_impl.js"), "rabbithole:editing_impl.js")
    }
}

/// A same-origin iframe's Document wrapper can address a new DOM arena
/// after navigation. Editing state belongs to the actual document.
fn editing_document_identity(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let target = arg(args, 0);
    let Some(node) = node_of(realm, &target) else {
        return Err(realm.throw_type_error("Expected Document"));
    };
    let previous = arg(args, 1);
    if let Some(identity) = previous.as_object().and_then(|object| realm.host_data::<rabbithole_dom::DocumentWeak>(object)) {
        if with_doc(node.doc, |doc| identity.is_for_live_points(doc)) {
            return Ok(previous);
        }
    }
    let identity = with_doc(node.doc, |doc| doc.live_point_identity());
    let token = realm.new_object();
    realm.set_host_data(token, Box::new(identity), rabbithole_js::Holds::Nothing);
    Ok(Value::Object(token))
}

pub(crate) fn editing_store_clipboard(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    let html = match arg(args, 1).v() { V::String(s) => Some(s.to_rust_string()), _ => None };
    let stored = (Value::str(&text), html.as_deref().map_or(Value::Null, Value::str));
    let active = crate::element::has_transient_activation(realm, Value::Undefined, &[])?;
    if realm.to_boolean(&active) {
        with_env(|env| env.copy_to_system(&text));
    }
    with_env(|env| env.write_edit_clipboard(text, html));
    // Tell the page's Clipboard (clipboardchange).
    let hook = state().borrow().factories.get("clipboardStored").cloned();
    if let Some(hook) = hook {
        let _ = realm.call(hook, Value::Undefined, &[stored.0, stored.1]);
    }
    Ok(Value::Undefined)
}

/// The private editing implementation attaches the operation's DataTransfer
/// to clipboard/input events. Script-created events retain their own trust.
fn editing_clipboard_event(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let target = this_node(realm, &arg(args, 0), "editingClipboardEvent")?;
    let ty = arg_str(realm, args, 1)?;
    let op = arg_str(realm, args, 2)?;
    let editing = matches!(ty.as_str(), "beforeinput" | "input");
    if !(editing && matches!(op.as_str(), "insertFromPaste" | "deleteByCut") ||
        matches!(ty.as_str(), "copy" | "cut" | "paste") && op.is_empty()) {
        return Ok(Value::Bool(false));
    }
    let transfer = arg(args, 3);
    let data = match arg(args, 4).v() { V::String(s) => Some(s.to_rust_string()), _ => None };
    let target_range = if editing && ty == "beforeinput" && !matches!(with_doc(target.doc, |d| d.tag(target.node).map(str::to_owned)).as_deref(), Some("input" | "textarea")) {
        with_doc(target.doc, |d| d.selection().map(|s| (s.start, s.end)))
    } else { None };
    let detail = editing.then_some(crate::EventDetail::Input { data, input_type: op, is_composing: false, target_range });
    let init = crate::EventInit { bubbles: true, cancelable: ty != "input", detail };
    let class = if editing { "InputEvent" } else { "ClipboardEvent" };
    let id = crate::events::create_event(realm, class, &ty, &init, true);
    if editing {
        crate::events::set_input_event_transfer(realm, id, transfer);
    } else {
        realm.define_property(id, "clipboardData", transfer, rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    }
    if let Some(e) = realm.host_data_mut::<crate::events::EventData>(id) { e.composed = true; }
    let result = crate::events::dispatch_object(realm, TargetKey::Node(target), id, None);
    Ok(Value::Bool(!result.default_prevented))
}

fn editing_plaintext(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let html = arg_str(realm, args, 0)?;
    let (w, h) = with_env(|env| env.viewport());
    Ok(Value::str(&crate::inner_text::text_from_html(&html, w, h)))
}

fn editing_author_white_space(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &arg(args, 0), "editingAuthorWhiteSpace")?;
    let frame = frame_id_of(n.doc);
    Ok(Value::Bool((n.doc == 0 || frame.is_some()) && with_env(|env| env.author_white_space(frame, n.node))))
}

/// The lazy editor brackets only its default DOM action. Input listeners run
/// after commit and can start later edits without joining this transaction.
fn editing_history(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let host = this_node(realm, &arg(args, 0), "editingHistory")?;
    let operation = arg_str(realm, args, 1)?;
    let flag = realm.to_boolean(&arg(args, 2));
    let paragraph_split = realm.to_boolean(&arg(args, 3));
    if operation == "target" {
        let node = with_doc(host.doc, |doc| doc.edit_history_step(flag).map(|(node, _)| node));
        return Ok(wrap_opt(realm, host.doc, node));
    }
    if operation == "replay" { return Ok(Value::Bool(replay_edit(realm, host, flag))); }
    Ok(Value::Bool(with_doc(host.doc, |doc| match operation.as_str() {
        "begin" if paragraph_split => doc.begin_paragraph_split(host.node),
        "begin" => doc.begin_edit(host.node, flag),
        "end" => { doc.end_edit(); true }
        "break" => { doc.break_edit_group(); true }
        _ => false,
    })))
}

pub(crate) fn replay_edit(realm: &mut Realm, host: NodeRef, redo: bool) -> bool {
    use rabbithole_dom::EditMutation;
    let Some(mut replay) = with_doc(host.doc, |d| d.prepare_edit_replay(host.node, redo)) else { return false };
    let reference = |node| NodeRef { doc: host.doc, node };
    while let Some(change) = with_doc(host.doc, |d| replay.advance(d)) {
        match change {
            EditMutation::Children { parent, child, added, siblings } => {
                let child = vec![reference(child)];
                let (added, removed) = if added { (child, vec![]) } else { (vec![], child) };
                crate::node::record_child_list_at(realm, reference(parent), added, removed, siblings);
            }
            EditMutation::Text { node, old } => crate::node::record_character_data(realm, reference(node), Some(old)),
            EditMutation::Attribute { node, name, old, new } => {
                crate::shadow::on_attribute(reference(node), &name, old.clone(), new.as_deref());
                crate::node::record_attribute(realm, reference(node), &name, old);
            }
            EditMutation::Other => {}
        }
    }
    if host.doc == 0 { mark_dirty(); }
    let completed = with_doc(host.doc, |doc| replay.finish(doc));
    if completed {
        let element = wrap(realm, host);
        let _ = crate::element::e_focus(realm, element, &[]);
    }
    completed
}

/// Notify the editing host after execCommand actually changed its contents.
fn editing_input(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let target = this_node(realm, &arg(args, 0), "editingInput")?;
    let input_type = arg_str(realm, args, 1)?;
    let data = match arg(args, 2).v() {
        V::String(s) => Some(s.to_rust_string()),
        _ => None,
    };
    let detail = crate::EventDetail::Input { data, input_type, is_composing: false, target_range: None };
    let init = crate::EventInit { bubbles: true, cancelable: false, detail: Some(detail) };
    crate::events::dispatch(realm, TargetKey::Node(target), "input", init, true);
    Ok(Value::Undefined)
}

fn set_factory(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?;
    let f = arg(args, 1);
    root_value(realm, &f);
    state().borrow_mut().factories.insert(name, f);
    Ok(Value::Undefined)
}

/// `installHandlers(prototype, ["click", ...])`: `onclick`-style IDL
/// event handler attributes (shared with the native ones).
fn install_handlers(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let V::Object(target) = (arg(args, 0)).v() else {
        return Err(realm.throw_type_error("installHandlers: object expected"));
    };
    let names = string_list(realm, &arg(args, 1))?;
    // Names are interned: every realm installs the same ones.
    rabbithole_tls::thread_local! {
        static HANDLER_NAMES: std::cell::RefCell<std::collections::HashSet<&'static str>> = Default::default();
    }
    let interned: Vec<&'static str> = HANDLER_NAMES.with(|set| {
        let mut set = set.borrow_mut();
        names
            .into_iter()
            .map(|n| match set.get(n.as_str()) {
                Some(&s) => s,
                None => {
                    let s: &'static str = Box::leak(n.into_boxed_str());
                    set.insert(s);
                    s
                }
            })
            .collect()
    });
    crate::events::install_handler_props(realm, target, &interned);
    Ok(Value::Undefined)
}

/// `idl(fn, brand, required, length, name, iface)`: a WebIDL operation or
/// attribute accessor of interface `iface` calling `fn`, which throws a
/// TypeError for receivers without `brand` (an interface prototype, a
/// symbol they own, or undefined for none) and for fewer than `required`
/// arguments (see `Realm::new_idl_function`: no JavaScript wrapper frame).
fn idl_function(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let target = arg(args, 0);
    let Some(t) = target.as_object().filter(|_| realm.is_callable(&target)) else {
        return Err(realm.throw_type_error("idl: function expected"));
    };
    let brand = arg(args, 1);
    let required = realm.to_number(arg(args, 2))?.max(0.0) as u32;
    let length = realm.to_number(arg(args, 3))?.max(0.0) as u32;
    let name = arg_str(realm, args, 4)?;
    let iface = arg_str(realm, args, 5)?;
    Ok(Value::Object(realm.new_idl_function(t, brand, required, length, &name, &iface)))
}

/// `scrollPromise()`: a mark before a scroll method. `scrollPromise(mark)`:
/// the smooth scrolls it started, or `null`. `scrollPromise(undefined, ids)`:
/// `null` while one of them runs, else whether one was interrupted.
fn scroll_promise_op(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(ids) = arg(args, 1).as_object() {
        let len = realm.get_str(Value::Object(ids), "length")?;
        let len = realm.to_number(len)? as u32;
        let mut interrupted = false;
        for i in 0..len {
            let id = realm.get_str(Value::Object(ids), &i.to_string())?;
            let id = realm.to_number(id)? as u64;
            match with_env(|env| env.scroll_outcome(id)) {
                None => return Ok(Value::Null),
                Some(cut) => interrupted |= cut,
            }
        }
        return Ok(Value::Bool(interrupted));
    }
    let mark = arg(args, 0);
    if mark.is_undefined() {
        return Ok(Value::Number(with_env(|env| env.scroll_mark()) as f64));
    }
    let mark = realm.to_number(mark)? as u64;
    let ids: Vec<Value> = with_env(|env| env.scrolls_since(mark)).into_iter().map(|id| Value::Number(id as f64)).collect();
    Ok(if ids.is_empty() { Value::Null } else { Value::Object(realm.new_array(ids)) })
}

/// `markHTMLDDA(object)`: give it [[IsHTMLDDA]] (`document.all`).
fn mark_htmldda(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(o) = arg(args, 0).as_object() {
        realm.make_htmldda(o);
    }
    Ok(Value::Undefined)
}

/// `registerProto(name, prototype)`: make a JS-defined interface the
/// prototype natives use for `name` (wrappers, events).
fn register_proto(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?;
    let V::Object(p) = (arg(args, 1)).v() else {
        return Err(realm.throw_type_error("registerProto: object expected"));
    };
    realm.extra_roots.push(Value::Object(p));
    state().borrow_mut().protos.insert(Box::leak(name.into_boxed_str()), p);
    Ok(Value::Undefined)
}

/// `setCanvasImage(canvas, width, height, rgbaBytes | null)`: the bitmap
/// to render for a `<canvas>`.
fn set_canvas_image(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = target_node(realm, &arg(args, 0))?;
    if n.doc != 0 {
        return Ok(Value::Undefined);
    }
    let w = realm.to_number(arg(args, 1))? as u32;
    let h = realm.to_number(arg(args, 2))? as u32;
    let data = arg(args, 3);
    let rgba = if data.is_nullish() { None } else { Some(crate::fetch::body_bytes_from_value(realm, &data)?.0) };
    let rgba = rgba.filter(|b| b.len() == (w as usize) * (h as usize) * 4 && w > 0 && h > 0);
    with_env(|env| env.set_canvas_image(n.node, w, h, rgba));
    Ok(Value::Undefined)
}

/// `agentSymbol(name)`: the symbol `name` shared by the agent's realms
/// (a new symbol in a realm outside a page agent, such as a worker's).
fn agent_symbol(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?;
    if let Some(id) = crate::agent::table(realm).and_then(|t| t.agent_symbols.get(&name).copied()) {
        return Ok(Value::Symbol(id));
    }
    let id = realm.new_symbol(Some(rabbithole_js::JsStr::new(&name)));
    if let Some(t) = crate::agent::table_mut(realm) {
        t.agent_symbols.insert(name, id);
    }
    Ok(Value::Symbol(id))
}

/// `setScriptFontFaces(cssText)`: @font-face rules of `document.fonts`.
fn set_script_font_faces(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    with_doc(0, |doc| {
        if text.is_empty() {
            doc.adopted_styles.remove(&Document::SCRIPT_FONT_FACES);
        } else {
            doc.adopted_styles.insert(Document::SCRIPT_FONT_FACES, vec![text]);
        }
    });
    mark_dirty();
    Ok(Value::Undefined)
}

/// `cssFontFaces()`: the document's CSS-connected font faces as
/// `{family, style, weight, stretch, unicodeRange, display, url, status}`.
/// Bring styles and layout up to date (style sheets added by scripts load
/// their `@font-face` fonts then).
fn flush_styles(_realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    with_env(|env| env.ensure_layout());
    Ok(Value::Undefined)
}

/// `viewTransition(op)`: forward a view transition operation to the host.
/// Returns a boolean (the `running` answer), or the error message string.
fn view_transition_op(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let op = arg_str(realm, args, 0)?;
    Ok(match with_env(|env| env.view_transition(&op)) {
        Ok(running) => Value::Bool(running),
        Err(message) => Value::str(&message),
    })
}

/// `viewTransitionSuppress(on)`: suppress rendering (no animation frames)
/// while a view transition waits for its update callback.
fn view_transition_suppress(_realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let on = matches!(arg(args, 0).v(), V::Bool(true));
    state().borrow_mut().render_suppressed = on;
    Ok(Value::Undefined)
}

/// `setViewTransitionHook(fn)`: the frame step of view transitions, called
/// after the animation frame callbacks of a frame while `viewTransitionPending(true)`.
fn set_view_transition_hook(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let f = arg(args, 0);
    root_value(realm, &f);
    state().borrow_mut().vt_hook = Some(f);
    Ok(Value::Undefined)
}

/// `viewTransitionPending(on)`: a view transition wants the frame step.
fn view_transition_pending(_realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    state().borrow_mut().vt_pending = matches!(arg(args, 0).v(), V::Bool(true));
    Ok(Value::Undefined)
}

/// `viewTransitionTypes(types | null)`: set the types of the active view
/// transition (null: none is active) for `:active-view-transition`.
fn view_transition_types(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let arg0 = arg(args, 0);
    let types = if arg0.is_object() { Some(string_list(realm, &arg0)?) } else { None };
    with_doc(0, |doc| doc.set_view_transition_types(types));
    mark_dirty();
    Ok(Value::Undefined)
}

/// `afterNetwork(f)`: call `f` once, when a stylesheet or font may have
/// arrived since now.
fn after_network(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let f = arg(args, 0);
    crate::host::root_value(realm, &f);
    state().borrow_mut().network_waiters.push(f);
    Ok(Value::Undefined)
}

/// `fontLoadsPending()`: whether the engine still loads web fonts or
/// stylesheets in the background.
fn font_loads_pending(_realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(with_env(|env| env.font_loads_pending())))
}

/// `loadFontFamilies(families)`: load the fonts of these families' faces.
fn load_font_families(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let families = string_list(realm, &arg(args, 0))?;
    with_env(|env| env.load_font_families(families.into_iter().map(|f| f.to_ascii_lowercase()).collect()));
    Ok(Value::Undefined)
}

fn css_font_faces(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let faces = with_doc(0, |doc| doc.css_font_faces.clone());
    let mut out = Vec::with_capacity(faces.len());
    for f in faces {
        out.push(object_from(realm, vec![
            ("family", Value::str(&f.family)),
            ("style", Value::str(&f.style)),
            ("weight", Value::str(&f.weight)),
            ("stretch", Value::str(&f.stretch)),
            ("unicodeRange", Value::str(&f.unicode_range)),
            ("display", Value::str(&f.display)),
            ("hasUrl", Value::Bool(f.has_url)),
            ("status", Value::str(f.status)),
        ]));
    }
    Ok(realm.new_array_value(out))
}

/// Compression formats of `CompressionStream` / `DecompressionStream`.
fn compression_format(realm: &mut Realm, v: &Value) -> JsResult<u8> {
    match realm.to_rust_string(v.clone())?.as_str() {
        "gzip" => Ok(0),
        "deflate" => Ok(1),
        "deflate-raw" => Ok(2),
        f => Err(realm.throw_type_error(&format!("Unsupported compression format: '{f}'"))),
    }
}

/// `__rhNative.realmGlobalOf(v)`: the global object of the realm `v` was
/// created in, as far as its prototype chain tells (a function's own realm;
/// an object whose chain reaches a realm's `Object.prototype` or
/// `Function.prototype`), else the running realm's.
fn realm_global_of(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let r = match crate::host::arg(args, 0).v() {
        rabbithole_js::V::Object(o) => crate::agent::object_realm(realm, o),
        _ => realm.current_realm,
    };
    Ok(Value::Object(realm.realm_global(r)))
}

fn callback_inactive(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let callback = arg(args, 0);
    let inactive = crate::agent::multi_realm(realm) && crate::agent::callback_inactive(realm, &callback);
    Ok(Value::Bool(inactive))
}

fn live_range_states(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    use rabbithole_js::heap::{MapData, Object, ObjectKind};
    if let Some(map) = crate::agent::table(realm).and_then(|table| table.live_range_states) {
        return Ok(Value::Object(map));
    }
    // The map belongs to the agent. Its prototype must not keep the first
    // document's realm alive after that document is removed.
    let map = realm.alloc(Object::new(None, ObjectKind::WeakMap(Box::new(MapData::default()))));
    realm.extra_roots.push(Value::Object(map));
    crate::agent::table_mut(realm).expect("script agent").live_range_states = Some(map);
    Ok(Value::Object(map))
}

fn revoked_proxy(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let revoked = arg(args, 0).as_object().is_some_and(|id| {
        matches!(realm.obj(id).kind, rabbithole_js::ObjectKind::Proxy { revoked: true, .. })
    });
    Ok(Value::Bool(revoked))
}

/// `__rhNative.fullyActive()`: is the running realm's document fully active
/// (always, unless it is a removed frame's realm sharing an agent)?
fn fully_active(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(!crate::agent::multi_realm(realm) || crate::agent::realm_fully_active(realm, realm.current_realm)))
}

/// `__rhNative.nodeKind(v)`: the node type of `v` when it is a node of any
/// realm of this agent (a realm-independent `instanceof Node`), else 0.
fn node_kind(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    Ok(Value::Number(crate::host::node_of(realm, &crate::host::arg(args, 0)).map_or(0.0, crate::node::node_type)))
}

/// `__rhNative.incumbentWindow()`, called directly by a JavaScript-implemented
/// API: the global of the realm that called that API (another realm of a
/// shared agent, e.g. a parent calling `frame.postMessage`), or this one.
fn incumbent_window(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let caller = realm.frame_realm(1).unwrap_or(realm.current_realm);
    Ok(Value::Object(realm.realm_global(caller)))
}

/// `__rhNative.postFromIncumbent(message, targetOrigin, transfer)`, called
/// by this window's `postMessage` when another realm of the agent called
/// it: post from that realm to this window's frame.
fn post_from_incumbent(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    // 0: postMessage, 1: its caller.
    let Some(caller) = realm.frame_realm(1) else { return Ok(Value::Undefined) };
    let frame = crate::agent::active().frame;
    let args: Vec<Value> = std::iter::once(Value::Number(frame as f64)).chain((0..3).map(|i| crate::host::arg(args, i))).collect();
    realm.in_realm(caller, |r| crate::frames::post_to_frame(r, &args))
}

/// `__rhNative.inflate(bytes, format)`: the decompressed bytes as an
/// ArrayBuffer (TypeError on corrupt or truncated data).
fn native_inflate(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    use std::io::Read;
    let (data, _) = crate::fetch::body_bytes_from_value(realm, &arg(args, 0))?;
    let format = compression_format(realm, &arg(args, 1))?;
    let mut out = Vec::new();
    let r = match format {
        0 => flate2::read::MultiGzDecoder::new(&data[..]).read_to_end(&mut out),
        1 => flate2::read::ZlibDecoder::new(&data[..]).read_to_end(&mut out),
        _ => flate2::read::DeflateDecoder::new(&data[..]).read_to_end(&mut out),
    };
    if let Err(e) = r {
        return Err(realm.throw_type_error(&format!("Failed to decompress data: {e}")));
    }
    Ok(crate::fetch::make_array_buffer(realm, out))
}

/// `__rhNative.deflate(bytes, format)`: the compressed bytes as an
/// ArrayBuffer.
fn native_deflate(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    use std::io::Write;
    let (data, _) = crate::fetch::body_bytes_from_value(realm, &arg(args, 0))?;
    let format = compression_format(realm, &arg(args, 1))?;
    let level = flate2::Compression::default();
    let out = match format {
        0 => {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), level);
            e.write_all(&data).and_then(|_| e.finish())
        }
        1 => {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), level);
            e.write_all(&data).and_then(|_| e.finish())
        }
        _ => {
            let mut e = flate2::write::DeflateEncoder::new(Vec::new(), level);
            e.write_all(&data).and_then(|_| e.finish())
        }
    };
    match out {
        Ok(bytes) => Ok(crate::fetch::make_array_buffer(realm, bytes)),
        Err(e) => Err(realm.throw_type_error(&format!("Failed to compress data: {e}"))),
    }
}

/// `webidlEnumerable(esNames)` (webidl.js): make the regular operations
/// and attributes of the platform interfaces enumerable, on their
/// prototype objects and constructors — the global's capitalised
/// constructors outside `esNames` whose prototype has an own
/// @@toStringTag. Same steps as the script loop it replaces, without
/// building a descriptor object per property. Returns false (nothing
/// done) when a proxy is involved: the script does it then.
fn webidl_enumerable(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    use rabbithole_js::value::PropertyKey;
    let mut skip: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Some(V::Object(list)) = args.first().map(|a| a.v()) {
        let n = realm.get(Value::Object(list), PropertyKey::str("length"))?;
        let n = match n.v() { V::Number(n) => n as u32, _ => 0 };
        for i in 0..n {
            let v = realm.get(Value::Object(list), PropertyKey::index(i))?;
            if let V::String(s) = v.v() {
                skip.insert(s.to_rust_string());
            }
        }
    }
    let is_proxy = |realm: &Realm, id| matches!(realm.obj(id).kind, rabbithole_js::ObjectKind::Proxy { .. });
    let g = args.get(1).and_then(Value::as_object).unwrap_or_else(|| realm.global());
    if is_proxy(realm, g) {
        return Ok(Value::Bool(false));
    }
    let mut targets = Vec::new();
    // Read own properties straight from the property maps: the objects
    // involved are ordinary (proxies are refused).
    if realm.obj(g).props.is_lazy_fn() {
        realm.own_keys(g)?;
    }
    let candidates: Vec<(rabbithole_js::JsStr, Value)> = realm
        .obj(g)
        .props
        .iter()
        .filter_map(|(key, d)| {
            let PropertyKey::String(name) = key else { return None };
            let units = name.as_units();
            if units.first().is_none_or(|&c| !(u16::from(b'A')..=u16::from(b'Z')).contains(&c)) || units.starts_with(&[95, 95]) || d.is_accessor() {
                return None;
            }
            Some((name.clone(), d.value.clone()))
        })
        .collect();
    for (name, c) in candidates {
        if !skip.is_empty() && skip.contains(&name.to_rust_string()) {
            continue;
        }
        let V::Object(cid) = c.v() else { continue };
        if !realm.is_callable(&c) || realm.obj(cid).htmldda() || is_proxy(realm, cid) {
            if is_proxy(realm, cid) {
                return Ok(Value::Bool(false));
            }
            continue;
        }
        let p = realm.get(c.clone(), PropertyKey::str("prototype"))?;
        let V::Object(pid) = p.v() else { continue };
        if is_proxy(realm, pid) {
            return Ok(Value::Bool(false));
        }
        if realm.is_callable(&p) || realm.obj(pid).htmldda() {
            continue;
        }
        if realm.get_own_property(pid, &PropertyKey::Symbol(rabbithole_js::realm::SYM_TO_STRING_TAG)).is_none() {
            continue;
        }
        targets.push(pid);
        targets.push(cid);
    }
    // Flip the flag in place: an attribute change keeps the object's
    // shape, so only cached prototype lookups need invalidating.
    let mut wanted_slots: Vec<usize> = Vec::new();
    for o in targets {
        // (`length` and `name` of an interface object are the function's.)
        let callable = realm.is_callable(&Value::Object(o));
        if realm.obj(o).props.is_lazy_fn() {
            realm.own_keys(o)?;
        }
        wanted_slots.clear();
        for (i, (key, p)) in realm.obj(o).props.iter().enumerate() {
            let PropertyKey::String(k) = key else { continue };
            if p.enumerable() || !p.configurable() {
                continue;
            }
            if k.eq_str("constructor") || k.eq_str("prototype") || (callable && (k.eq_str("length") || k.eq_str("name"))) || k.as_units().starts_with(&[95, 95]) {
                continue;
            }
            let wanted = if p.is_accessor() {
                p.getter().is_some_and(|v| !v.is_undefined()) || p.setter().is_some_and(|v| !v.is_undefined())
            } else {
                matches!(p.value.v(), V::Object(f) if !realm.obj(f).htmldda()) && realm.is_callable(&p.value)
            };
            if wanted {
                wanted_slots.push(i);
            }
        }
        if wanted_slots.is_empty() {
            continue;
        }
        let mut next = wanted_slots.iter().copied().peekable();
        for (i, p) in realm.obj_mut(o).props.values_mut().enumerate() {
            if next.peek() == Some(&i) {
                p.flags |= rabbithole_js::heap::ENUMERABLE;
                next.next();
            }
        }
    }
    rabbithole_js::shape::bump_proto_epoch();
    Ok(Value::Bool(true))
}

/// Return the module factory to its JS caller. Its invocation and every
/// live binding across that call are traced by the ordinary VM frames.
fn lazy_initializer(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(V::String(name)) = args.first().map(Value::v) else {
        return realm.type_error("Expected a built-in API name");
    };
    let (src, file) = match name.to_rust_string().as_str() {
        "streams" => (include_str!("js/streams.js"), "rabbithole:streams.js"),
        "observable" => (include_str!("js/observable.js"), "rabbithole:observable.js"),
        "view_transitions" => (include_str!("js/view_transitions.js"), "rabbithole:view_transitions.js"),
        "animations" => (include_str!("js/animations.js"), "rabbithole:animations.js"),
        "idb" => (include_str!("js/idb.js"), "rabbithole:idb.js"),
        "webgl" => (include_str!("js/webgl.js"), "rabbithole:webgl.js"),
        "webaudio" => (include_str!("js/webaudio.js"), "rabbithole:webaudio.js"),
        "webrtc" => (include_str!("js/webrtc.js"), "rabbithole:webrtc.js"),
        "urlpattern" => (include_str!("js/urlpattern.js"), "rabbithole:urlpattern.js"),
        "reporting" => (include_str!("js/reporting.js"), "rabbithole:reporting.js"),
        "websocketstream" => (include_str!("js/websocketstream.js"), "rabbithole:websocketstream.js"),
        "resourcetiming" => (include_str!("js/resource_timing.js"), "rabbithole:resource_timing.js"),
        "typedom" => (include_str!("js/typedom.js"), "rabbithole:typedom.js"),
        "canvas" => (include_str!("js/canvas.js"), "rabbithole:canvas.js"),
        "sanitizer" => (include_str!("js/sanitizer.js"), "rabbithole:sanitizer.js"),
        "trustedtypes" => (include_str!("js/trustedtypes.js"), "rabbithole:trustedtypes.js"),
        _ => return realm.type_error("Unknown built-in API"),
    };
    realm.eval_builtin(src, file)
}

fn buffer_source_detached(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(V::Object(object)) = args.first().map(Value::v) else {
        return Ok(Value::Bool(false));
    };
    use rabbithole_js::ObjectKind;
    let buffer = match &realm.obj(object).kind {
        ObjectKind::TypedArray(view) | ObjectKind::DataView(view) => view.buffer,
        _ => object,
    };
    Ok(Value::Bool(rabbithole_js::builtins::typed_array::is_detached_buffer(realm, buffer)))
}

/// A non-shared `ArrayBuffer` of any realm, which `instanceof` is not.
fn is_array_buffer(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(V::Object(object)) = args.first().map(Value::v) else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(matches!(&realm.obj(object).kind, rabbithole_js::ObjectKind::ArrayBuffer(b) if !b.shared)))
}

fn is_proxy(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(V::Object(object)) = args.first().map(Value::v) else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(matches!(realm.obj(object).kind, rabbithole_js::ObjectKind::Proxy { .. })))
}

fn file_read_completion(realm: &mut Realm, _: Value, callbacks: &[Value]) -> JsResult<Value> {
    realm.call(arg(callbacks, 0), Value::Undefined, &[])?;
    // `load` and conditional `loadend` belong to the same task. Schedule
    // slotchange and reactions as at a host checkpoint, including changes
    // made by jobs queued by the load listener.
    for _ in 0..16 {
        if realm.timed_out() {
            break;
        }
        crate::shadow::flush(realm);
        realm.run_jobs();
        if !crate::shadow::has_pending_reactions() && !crate::shadow::has_pending_slot_checks() {
            break;
        }
    }
    realm.call(arg(callbacks, 1), Value::Undefined, &[])?;
    Ok(Value::Undefined)
}

pub(crate) fn install(realm: &mut Realm) {
    let o = realm.new_object();
    realm.define_method(o, "lazyInitializer", 1, lazy_initializer);
    realm.mark_gc_safe(o, "lazyInitializer");
    realm.define_method(o, "webidlEnumerable", 1, webidl_enumerable);
    realm.define_method(o, "bufferSourceDetached", 1, buffer_source_detached);
    realm.define_method(o, "isArrayBuffer", 1, is_array_buffer);
    realm.define_method(o, "isProxy", 1, is_proxy);
    realm.define_method(o, "dispatchIdbEvent", 4, crate::events::dispatch_idb_event);
    realm.define_method(o, "trustEvent", 1, crate::events::trust_event);
    realm.define_method(o, "listenIdb", 1, crate::indexed_db::listen);
    realm.define_method(o, "deferIdbCleanup", 1, crate::indexed_db::defer_cleanup);
    realm.define_method(o, "idb", 5, crate::indexed_db::operation);
    realm.define_method(o, "idbSplice", 4, crate::indexed_db::splice);
    realm.define_method(o, "inflate", 2, native_inflate);
    realm.define_method(o, "deflate", 2, native_deflate);
    realm.define_method(o, "codecNew", 2, crate::compression::codec_new);
    realm.define_method(o, "codecPush", 2, crate::compression::codec_push);
    realm.define_method(o, "codecFinish", 1, crate::compression::codec_finish);
    realm.define_method(o, "deferTask", 2, crate::window::defer_host_task);
    crate::webcrypto::install(realm, o);
    crate::sockets::install(realm, o);
    crate::rtc::install(realm, o);
    crate::media::install(realm, o);
    crate::canvas2d::install(realm, o);
    crate::webgl::install(realm, o);
    crate::webanim::install(realm, o);
    realm.define_method(o, "agentSymbol", 1, agent_symbol);
    realm.define_method(o, "setScriptFontFaces", 1, set_script_font_faces);
    realm.define_method(o, "cssFontFaces", 0, css_font_faces);
    realm.define_method(o, "flushStyles", 0, flush_styles);
    realm.define_method(o, "viewTransition", 1, view_transition_op);
    realm.define_method(o, "viewTransitionTypes", 1, view_transition_types);
    realm.define_method(o, "viewTransitionSuppress", 1, view_transition_suppress);
    realm.define_method(o, "setViewTransitionHook", 1, set_view_transition_hook);
    realm.define_method(o, "viewTransitionPending", 1, view_transition_pending);
    realm.define_method(o, "fontLoadsPending", 0, font_loads_pending);
    realm.define_method(o, "afterNetwork", 1, after_network);
    realm.define_method(o, "loadFontFamilies", 1, load_font_families);
    realm.define_method(o, "setCanvasImage", 4, set_canvas_image);
    realm.define_method(o, "installHandlers", 2, install_handlers);
    realm.define_method(o, "reflect", 5, crate::reflect::reflect_native);
    realm.define_method(o, "reflectAll", 0, crate::reflect::reflect_all);
    realm.define_method(o, "tokenList", 2, crate::element::reflected_token_list);
    realm.define_method(o, "formOwner", 1, crate::element::form_owner_native);
    realm.define_method(o, "setFormSubmissionValue", 3, crate::fetch::set_form_submission_value);
    realm.define_method(o, "outputDefault", 2, crate::element::output_default);
    realm.define_method(o, "formControlDisabled", 1, crate::element::form_control_disabled);
    realm.define_method(o, "formElementsStamp", 1, crate::element::form_elements_stamp);
    realm.define_method(o, "selectOptionAtSet", 3, crate::element::select_option_at_set);
    realm.define_method(o, "nextCloseSequence", 0, next_close_sequence);
    realm.define_method(o, "historyTraverse", 3, crate::window::history_traverse_native);
    realm.define_method(o, "listenersThrew", 0, crate::events::listeners_threw);
    realm.define_method(o, "markHTMLDDA", 1, mark_htmldda);
    realm.define_method(o, "registerProto", 2, register_proto);
    realm.define_method(o, "idl", 6, idl_function);
    realm.define_method(o, "scrollPromise", 2, scroll_promise_op);
    realm.define_method(o, "setRenderHook", 1, set_render_hook);
    realm.define_method(o, "missedObservation", 2, missed_observation);
    realm.define_method(o, "setResourceTimingHook", 1, set_resource_timing_hook);
    realm.define_method(o, "setResourceTimingWanted", 1, set_resource_timing_wanted);
    realm.define_method(o, "setLongTaskHook", 1, set_long_task_hook);
    realm.define_method(o, "observePresent", 1, crate::observers::observe_present);
    realm.define_method(o, "deferredReserve", 2, crate::deferred::deferred_reserve);
    realm.define_method(o, "deferredRelease", 3, crate::deferred::deferred_release);
    realm.define_method(o, "deferredBodyInfo", 1, crate::deferred::deferred_body_info);
    realm.define_method(o, "setDeferredFlushHook", 1, crate::deferred::set_deferred_flush_hook);
    realm.define_method(o, "hasEventListener", 2, crate::events::has_event_listener);
    realm.define_method(o, "setRenderObservers", 1, set_render_observers);
    realm.define_method(o, "setRenderTargets", 1, set_render_targets);
    realm.define_method(o, "requestRenderUpdate", 0, request_render_update);
    realm.define_method(o, "layoutSize", 1, crate::element::layout_size_native);
    realm.define_method(o, "resizeBox", 2, crate::cssom::resize_box_native);
    realm.define_method(o, "observedGeometry", 3, crate::observed::observed_geometry_native);
    o_verify(realm, o);
    realm.define_method(o, "inSkippedContents", 1, crate::cssom::in_skipped_contents_native);
    realm.define_method(o, "frameVisibility", 0, frame_visibility);
    realm.define_method(o, "setFactory", 2, set_factory);
    realm.define_method(o, "reportMuted", 1, crate::host::report_if_muted);
    realm.define_method(o, "reportCallbackError", 2, crate::host::report_callback_error);
    crate::reporting::install(realm, o);
    realm.define_method(o, "setAdoptedStyles", 3, set_adopted_styles);
    realm.define_method(o, "cssomTryName", 1, crate::cssom::cssom_try_name);
    realm.define_method(o, "cssomCounterDescriptor", 2, crate::cssom::cssom_counter_descriptor);
    realm.define_method(o, "cssomCounterName", 1, crate::cssom::cssom_counter_name);
    realm.define_method(o, "cssomPropertyRule", 2, crate::cssom::cssom_property_rule);
    realm.define_method(o, "cssomTypedValid", 2, crate::cssom::cssom_typed_valid);
    realm.define_method(o, "cssomTypedWrite", 3, crate::cssom::CSSOM_TYPED_WRITE);
    realm.define_method(o, "cssomPaintKeyword", 1, crate::cssom::CSSOM_PAINT_KEYWORD);
    realm.define_method(o, "geometry", 6, crate::geometry::read);
    realm.define_method(o, "cssomRegisteredSyntax", 1, crate::cssom::cssom_registered_syntax);
    realm.define_method(o, "cssomTryDescriptors", 0, crate::cssom::cssom_try_descriptors);
    realm.define_method(o, "cssomSerializeSelector", 3, crate::cssom::cssom_serialize_selector);
    realm.define_method(o, "cssomScope", 2, crate::cssom::cssom_scope);
    realm.define_method(o, "cssomKeyframeSelector", 1, crate::cssom::cssom_keyframe_selector);
    realm.define_method(o, "cssomNamespace", 1, crate::cssom::cssom_namespace);
    realm.define_method(o, "cssomValidSelector", 3, crate::cssom::cssom_valid_selector);
    realm.define_method(o, "cssomTransformList", 1, crate::cssom::cssom_transform_list);
    realm.define_method(o, "cssomFunctionSignature", 1, crate::cssom::cssom_function_signature);
    realm.define_method(o, "cssomFunctionDeclarations", 1, crate::cssom::cssom_function_declarations);
    realm.define_method(o, "cssomCorner", 1, crate::cssom::corners::rule_value);
    realm.define_method(o, "cssomExpandPlace", 2, crate::cssom::cssom_expand_place);
    realm.define_method(o, "cssomSpecifiedValue", 2, crate::cssom::cssom_specified_value);
    realm.define_method(o, "cssomQuirks", 1, crate::cssom::cssom_quirks);
    realm.define_method(o, "cssomQuirkyValue", 2, crate::cssom::cssom_quirky_value);
    realm.define_method(o, "cssomFontFamilies", 1, crate::cssom::cssom_font_families);
    realm.define_method(o, "cssomFontFaceDescriptor", 2, crate::cssom::cssom_font_face_descriptor);
    realm.define_method(o, "cssomPageSelector", 1, crate::cssom::page::page_selector);
    realm.define_method(o, "cssomPageDescriptor", 2, crate::cssom::page::page_descriptor);
    realm.define_method(o, "editingColor", 1, crate::cssom::editing_color);
    realm.define_method(o, "canvasColor", 1, crate::cssom::canvas_color);
    realm.define_method(o, "editingStoreClipboard", 2, editing_store_clipboard);
    realm.define_method(o, "clipboardRefusal", 1, crate::navapi::clipboard_refusal_native);
    realm.define_method(o, "clipboardWrite", 2, crate::navapi::clipboard_write);
    realm.define_method(o, "clipboardText", 0, crate::navapi::clipboard_text);
    realm.define_method(o, "editingClipboardEvent", 5, editing_clipboard_event);
    realm.mark_gc_safe(o, "editingClipboardEvent");
    realm.define_method(o, "editingPlaintext", 1, editing_plaintext);
    realm.mark_gc_safe(o, "editingPlaintext");
    realm.define_method(o, "editingAuthorWhiteSpace", 1, editing_author_white_space);
    realm.mark_gc_safe(o, "editingAuthorWhiteSpace");
    realm.define_method(o, "editingHistory", 3, editing_history);
    realm.mark_gc_safe(o, "editingHistory");
    realm.define_method(o, "editingInput", 3, editing_input);
    realm.mark_gc_safe(o, "editingInput");
    realm.define_method(o, "editingImpl", 1, editing_impl);
    realm.define_method(o, "editingDocumentIdentity", 2, editing_document_identity);
    realm.define_method(o, "computedValue", 2, crate::cssom::computed_value_native);
    realm.define_method(o, "exSize", 1, crate::cssom::ex_size_native);
    realm.define_method(o, "svgStylePath", 1, crate::cssom::svg_style_path);
    realm.define_method(o, "svgTextMetrics", 3, crate::cssom::svg_text_metrics);
    realm.define_method(o, "svgStyleGeometry", 1, crate::cssom::svg_style_geometry);
    realm.define_method(o, "mediaList", 1, crate::cssom::media_list_native);
    realm.define_method(o, "mediaSerialize", 1, crate::cssom::media_serialize_native);
    realm.define_method(o, "containerParse", 1, crate::cssom::container_parse_native);
    realm.define_method(o, "domEpoch", 1, crate::cssom::dom_epoch_native);
    realm.define_method(o, "sheetGen", 1, sheet_gen);
    realm.define_method(o, "setSheetsPending", 1, set_sheets_pending);
    realm.define_method(o, "cssomCount", 1, cssom_count);
    realm.define_method(o, "splitRules", 2, crate::css_split::native);
    realm.define_method(o, "setSheetText", 2, set_sheet_text);
    realm.define_method(o, "sheetRefused", 1, sheet_refused);
    realm.define_method(o, "linkedSheetLoaded", 1, linked_sheet_loaded);
    realm.define_method(o, "linkedSheetText", 2, linked_sheet_text);
    realm.define_method(o, "cssomImportUrl", 1, crate::cssom::cssom_import_url);
    realm.define_method(o, "importedSheetText", 5, imported_sheet_text);
    realm.define_method(o, "isShadowRoot", 1, is_shadow_root);
    realm.define_method(o, "internalsShadowRoot", 1, crate::shadow::internals_shadow_root);
    realm.define_method(o, "nodeKey", 1, node_key);
    realm.define_method(o, "setFileInputValue", 2, crate::element::set_file_input_value);
    realm.define_method(o, "fileReadCompletion", 2, file_read_completion);
    realm.mark_gc_safe(o, "fileReadCompletion");
    realm.define_method(o, "hasFetchBody", 1, crate::fetch::has_fetch_body);
    realm.define_method(o, "fetchBodyUsed", 1, crate::fetch::fetch_body_used);
    realm.define_method(o, "hasNetworkFetchBody", 1, crate::fetch::has_network_fetch_body);
    realm.define_method(o, "fetchClass", 1, crate::fetch::fetch_class);
    realm.define_method(o, "isInterceptedResponse", 1, crate::fetch::is_intercepted_response);
    realm.define_method(o, "takeOpaqueFetchCompletion", 1, crate::fetch::take_opaque_fetch_completion);
    realm.define_method(o, "takeFetchBodyBytes", 1, crate::fetch::fetch_take_body_bytes);
    realm.define_method(o, "readFetchBody", 1, crate::fetch::fetch_read_body);
    realm.define_method(o, "cancelFetchBody", 1, crate::fetch::fetch_cancel_body);
    realm.define_method(o, "markFocusable", 1, crate::element::mark_focusable);
    realm.define_method(o, "setCustomStates", 2, crate::element::set_custom_states);
    realm.define_method(o, "imageLoadNow", 1, crate::element::image_load_now);
    realm.define_method(o, "documentNode", 0, document_root);
    realm.define_method(o, "incumbentWindow", 0, incumbent_window);
    realm.define_method(o, "nodeKind", 1, node_kind);
    realm.define_method(o, "fullyActive", 0, fully_active);
    realm.define_method(o, "realmGlobalOf", 1, realm_global_of);
    realm.define_method(o, "liveRangeStates", 0, live_range_states);
    realm.define_method(o, "callbackInactive", 1, callback_inactive);
    realm.define_method(o, "revokedProxy", 1, revoked_proxy);
    realm.define_method(o, "postFromIncumbent", 3, post_from_incumbent);
    let dedicated_or_shared = {
        let state = state();
        let host = state.borrow();
        host.worker_info.is_some() && !crate::service_worker::is_worker(&host.service_worker)
    };
    if dedicated_or_shared {
        realm.define_method(o, "readBlobBufferSync", 1, crate::fetch::read_blob_buffer_sync);
    }
    crate::workers::install_natives(realm, o);
    crate::live::install(realm, o);
    realm.define_method(o, "createDoctype", 4, crate::document::create_doctype);
    realm.define_method(o, "createXMLDocument", 0, crate::document::create_xml_document);
    realm.define_method(o, "parseHTMLDocument", 1, crate::document::parse_html_document);
    realm.define_method(o, "popoverState", 1, crate::element::popover_state);
    realm.define_method(o, "openPopovers", 2, crate::element::open_popovers);
    realm.define_method(o, "fullscreenState", 1, crate::element::fullscreen_state);
    realm.define_method(o, "fullscreenElements", 1, crate::element::fullscreen_elements);
    realm.define_method(o, "fullscreenAllowed", 0, crate::element::fullscreen_allowed);
    realm.define_method(o, "permissionOverride", 1, crate::navapi::permission_override);
    realm.define_method(o, "asyncContext", 1, crate::navapi::async_context);
    realm.define_method(o, "permissionsPolicy", 1, crate::navapi::permissions_policy);
    realm.define_method(o, "permissionsPolicyFeatures", 0, crate::navapi::permissions_policy_features);
    realm.define_method(o, "documentFullyActive", 0, crate::navapi::document_fully_active);
    realm.define_method(o, "setUserActivation", 1, crate::element::set_user_activation);
    realm.define_method(o, "closeWatchers", 1, crate::element::close_watchers);
    realm.define_method(o, "mayKeepOpen", 1, crate::element::may_keep_open);
    realm.define_method(o, "hasTransientActivation", 0, crate::element::has_transient_activation);
    realm.define_method(o, "hasStickyActivation", 0, crate::element::has_sticky_activation);
    realm.define_method(o, "barsVisible", 0, crate::element::bars_visible);
    realm.define_method(o, "viewportWidth", 0, crate::window::viewport_width);
    realm.define_method(o, "viewportHeight", 0, crate::window::viewport_height);
    realm.define_method(o, "visualViewport", 1, crate::window::visual_viewport);
    realm.define_method(o, "orientationLock", 1, crate::element::orientation_lock_native);
    realm.define_method(o, "keyboardLock", 1, crate::element::keyboard_lock_native);
    realm.define_method(o, "popoverOpenMode", 1, crate::element::popover_open_mode);
    realm.define_method(o, "popoverAncestor", 2, crate::element::popover_ancestor);
    realm.define_method(o, "popoverHintParent", 1, crate::element::popover_hint_parent);
    realm.define_method(o, "updatePopoverFocus", 3, crate::element::update_popover_focus);
    realm.define_method(o, "topLayerFocusedElement", 1, crate::element::top_layer_focused_element);
    realm.define_method(o, "attrNamespace", 2, crate::element::attr_namespace_native);
    realm.define_method(o, "validateQName", 1, crate::document::validate_qname);
    realm.define_method(o, "setFragmentHTML", 4, crate::docparser::set_fragment_html);
    realm.define_method(o, "streamOpen", 3, crate::docparser::stream_open);
    realm.define_method(o, "contextualFragment", 2, crate::misc::contextual_fragment_native);
    realm.define_method(o, "streamWrite", 2, crate::docparser::stream_write);
    realm.define_method(o, "streamClose", 1, crate::docparser::stream_close);
    realm.define_method(o, "ttRequired", 0, crate::csp::tt_required_native);
    realm.define_method(o, "setAttributeValue", 3, crate::element::set_attribute_value_native);
    realm.define_method(o, "cspList", 0, crate::csp::csp_list_native);
    realm.define_method(o, "fetchFont", 1, crate::fetch::fetch_font_native);
    realm.define_method(o, "cspReport", 5, crate::csp::csp_report_native);
    realm.define_method(o, "workletLoad", 1, crate::modules::worklet_load_native);
    realm.define_method(o, "workletFunction", 3, crate::modules::worklet_function_native);
    let g = realm.global();
    realm.define_property(g, "__rhNative", Value::Object(o), rabbithole_js::CONFIGURABLE | rabbithole_js::WRITABLE);
}
