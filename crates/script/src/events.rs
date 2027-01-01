//! `EventTarget`, `Event` and its subclasses, listener registration and
//! the dispatch algorithm (capture → target → bubble).

use crate::env::with_env;
use rabbithole_js::V;
use crate::host::*;
use crate::{DefaultAction, DispatchResult, EventDetail, EventInit, NO_BUTTON};
use rabbithole_dom::{Document, NodeId};
use rabbithole_js::{JsResult, ObjectId, PropertyKey, Realm, SymbolId, Value, ALL, CONFIGURABLE, ENUMERABLE, HIDDEN};
use std::cell::RefCell;
use std::rc::Rc;

const ACC: u8 = CONFIGURABLE | ENUMERABLE;

rabbithole_tls::thread_local! {
    /// DOM "legacy-output-did-listeners-throw flag" of the last dispatches
    /// (read and reset by `__rhNative.listenersThrew()`; used by IndexedDB).
    static LISTENER_THREW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `__rhNative.listenersThrew()`: whether a listener threw since the last
/// call (and reset the flag).
pub(crate) fn listeners_threw(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(LISTENER_THREW.with(|c| c.replace(false))))
}

/// Internal state of an Event object (host data).
pub struct EventData {
    pub ty: String,
    pub bubbles: bool,
    pub cancelable: bool,
    pub composed: bool,
    pub default_prevented: bool,
    pub propagation_stopped: bool,
    pub immediate_stopped: bool,
    pub phase: u8,
    pub target: Value,
    pub current_target: Value,
    pub is_trusted: bool,
    pub time_stamp: f64,
    pub dispatching: bool,
    pub path: Vec<Value>,
    /// DOM "initialized flag": false for `document.createEvent()` events
    /// until `initEvent()`.
    pub initialized: bool,
    /// DOM "in passive listener flag": preventDefault() is ignored.
    pub in_passive: bool,
    has_input_ranges: bool,
    error_arguments: Option<SymbolId>,
    focus_view_slot: Option<SymbolId>,
    sourced: Option<Box<SourcedEventData>>,
}

impl EventData {
    /// The objects an event refers to, for the collector.
    pub(crate) fn trace(&self, visit: &mut dyn FnMut(ObjectId)) {
        for value in [&self.target, &self.current_target].into_iter().chain(&self.path) {
            if let Some(id) = value.as_object() { visit(id); }
        }
    }
}

fn event_data<'a>(realm: &'a mut Realm, this: &Value) -> JsResult<&'a mut EventData> {
    match this.v() {
        V::Object(o) if realm.host_data::<EventData>(o).is_some() => Ok(realm.host_data_mut::<EventData>(o).unwrap()),
        _ => Err(realm.throw_type_error("Illegal invocation: not an Event")),
    }
}

pub(crate) const MOUSE_POINTER_ID: i32 = 1;

/// Create an Event object of class `class` (prototype name).
pub(crate) fn create_event(realm: &mut Realm, class: &str, ty: &str, init: &EventInit, trusted: bool) -> ObjectId {
    let p = proto(class);
    let id = realm.new_object_with_proto(Some(p));
    let now = with_env(|env| env.now_ms());
    realm.set_host_data(
        id,
        Box::new(EventData {
            ty: ty.to_string(),
            bubbles: init.bubbles,
            cancelable: init.cancelable,
            composed: false,
            default_prevented: false,
            propagation_stopped: false,
            immediate_stopped: false,
            phase: 0,
            target: Value::Null,
            current_target: Value::Null,
            is_trusted: trusted,
            time_stamp: now,
            dispatching: false,
            path: Vec::new(),
            initialized: true,
            in_passive: false,
            has_input_ranges: false,
            error_arguments: None,
            focus_view_slot: None,
            sourced: None,
        }),
        rabbithole_js::Holds::Objects,
    );
    realm.set_class_name(id, class);
    if class == "InputEvent" {
        set_input_event_transfer(realm, id, Value::Null);
    }
    // Detail fields as own data properties.
    let wheel = match &init.detail {
        Some(EventDetail::Wheel { x, y, dx, dy, ctrl, shift, alt, meta }) => Some((EventDetail::Mouse { x: *x, y: *y, button: 0, buttons: 0, ctrl: *ctrl, shift: *shift, alt: *alt, meta: *meta }, *dx, *dy)),
        _ => None,
    };
    if let Some((_, dx, dy)) = &wheel {
        for (k, v) in [
            ("deltaX", Value::Number(*dx as f64)),
            ("deltaY", Value::Number(*dy as f64)),
            ("deltaZ", Value::Number(0.0)),
            ("deltaMode", Value::Number(0.0)),
        ] {
            realm.define_property(id, k, v, ACC);
        }
    }
    let detail = match &wheel {
        Some((m, _, _)) => Some(m),
        None => init.detail.as_ref(),
    };
    // Mouse, wheel and touch-pointer events share their member set.
    let mouse_like = match detail {
        Some(EventDetail::Mouse { x, y, button, buttons, ctrl, shift, alt, meta })
        | Some(EventDetail::MouseClick { x, y, button, buttons, ctrl, shift, alt, meta, .. }) => Some(MouseFields {
            x: *x, y: *y, button: if *button == NO_BUTTON { -1 } else { i32::from(*button) }, buttons: u32::from(*buttons),
            mods: (*ctrl, *shift, *alt, *meta),
            count: match detail { Some(EventDetail::MouseClick { count, .. }) => f64::from(*count), _ => 1.0 },
            pointer_id: MOUSE_POINTER_ID, pointer_type: "mouse", primary: true,
            pressure: if *buttons != 0 { 0.5 } else { 0.0 }, width: 1.0, height: 1.0,
        }),
        Some(EventDetail::Pointer(p)) => Some(MouseFields {
            x: p.x, y: p.y, button: p.button as i32, buttons: p.buttons as u32,
            mods: (p.ctrl, p.shift, p.alt, p.meta), count: f64::from(p.count), pointer_id: p.pointer_id, pointer_type: p.pointer_type, primary: p.primary, pressure: p.pressure, width: p.width, height: p.height,
        }),
        _ => None,
    };
    if let Some(f) = mouse_like {
        {
            let (sx, sy) = with_env(|env| env.scroll());
            let (ctrl, shift, alt, meta) = f.mods;
            for (k, v) in [
                ("clientX", Value::Number(f.x as f64)),
                ("clientY", Value::Number(f.y as f64)),
                ("pageX", Value::Number((f.x + sx) as f64)),
                ("pageY", Value::Number((f.y + sy) as f64)),
                ("screenX", Value::Number(f.x as f64)),
                ("screenY", Value::Number(f.y as f64)),
                ("x", Value::Number(f.x as f64)),
                ("y", Value::Number(f.y as f64)),
                ("offsetX", Value::Number(0.0)),
                ("offsetY", Value::Number(0.0)),
                ("movementX", Value::Number(0.0)),
                ("movementY", Value::Number(0.0)),
                ("button", Value::Number(f.button as f64)),
                ("buttons", Value::Number(f.buttons as f64)),
                ("ctrlKey", Value::Bool(ctrl)),
                ("shiftKey", Value::Bool(shift)),
                ("altKey", Value::Bool(alt)),
                ("metaKey", Value::Bool(meta)),
                ("relatedTarget", Value::Null),
                ("detail", Value::Number(if wheel.is_some() { 0.0 } else { f.count })),
                ("pointerId", Value::Number(f64::from(f.pointer_id))),
                ("pointerType", Value::str(f.pointer_type)),
                ("isPrimary", Value::Bool(f.primary)),
                ("width", Value::Number(f.width as f64)),
                ("height", Value::Number(f.height as f64)),
                ("pressure", Value::Number(f.pressure as f64)),
            ] {
                realm.define_property(id, k, v, ACC);
            }
            if matches!(detail, Some(EventDetail::MouseClick { count: 0, .. })) && matches!(ty, "click" | "auxclick") {
                mark_not_from_pointer(realm, id);
            }
        }
    }
    match detail {
        Some(EventDetail::Touch(t)) => create_touch_lists(realm, id, t),
        Some(EventDetail::Key { key, code, ctrl, shift, alt, meta, repeat }) => {
            let key_code = key_code_for(key);
            for (k, v) in [
                ("key", Value::str(key)),
                ("code", Value::str(code)),
                ("keyCode", Value::Number(key_code as f64)),
                ("which", Value::Number(key_code as f64)),
                ("charCode", Value::Number(if key.chars().count() == 1 { key.chars().next().unwrap() as u32 as f64 } else { 0.0 })),
                ("ctrlKey", Value::Bool(*ctrl)),
                ("shiftKey", Value::Bool(*shift)),
                ("altKey", Value::Bool(*alt)),
                ("metaKey", Value::Bool(*meta)),
                ("repeat", Value::Bool(*repeat)),
                ("isComposing", Value::Bool(false)),
                ("location", Value::Number(0.0)),
                ("detail", Value::Number(0.0)),
            ] {
                realm.define_property(id, k, v, ACC);
            }
            realm.define_method(id, "getModifierState", 1, key_get_modifier_state);
        }
        Some(EventDetail::ImeKey { composing }) => {
            for (k, v) in [
                ("key", Value::str("Unidentified")), ("code", Value::str("")), ("keyCode", Value::Number(229.0)), ("which", Value::Number(229.0)),
                ("charCode", Value::Number(0.0)), ("ctrlKey", Value::Bool(false)), ("shiftKey", Value::Bool(false)), ("altKey", Value::Bool(false)),
                ("metaKey", Value::Bool(false)), ("repeat", Value::Bool(false)), ("isComposing", Value::Bool(*composing)),
                ("location", Value::Number(0.0)), ("detail", Value::Number(0.0)),
            ] {
                realm.define_property(id, k, v, ACC);
            }
            realm.define_method(id, "getModifierState", 1, key_get_modifier_state);
        }
        Some(EventDetail::Composition { data }) => {
            realm.define_property(id, "data", Value::str(data), ACC);
            realm.define_property(id, "detail", Value::Number(0.0), ACC);
        }
        Some(EventDetail::Input { data, input_type, is_composing, target_range }) => {
            realm.define_property(id, "data", data.as_deref().map(Value::str).unwrap_or(Value::Null), ACC);
            realm.define_property(id, "inputType", Value::str(input_type), ACC);
            realm.define_property(id, "isComposing", Value::Bool(*is_composing), ACC);
            if let Some((a, b)) = target_range {
                let _keep = realm.root_object(id);
                let start = wrap_main(realm, a.node);
                let end = wrap_main(realm, b.node);
                let _ = input_ranges(realm, id, &[start, Value::Number(a.offset as f64), end, Value::Number(b.offset as f64)]);
            }
        }
        Some(EventDetail::Focus { related }) => {
            let _event_root = realm.root_object(id);
            let related = wrap_opt(realm, 0, *related);
            realm.define_property(id, "relatedTarget", related, ACC);
        }
        Some(EventDetail::Snap { block, inline }) => {
            let _event_root = realm.root_object(id);
            let block = wrap_opt(realm, 0, *block);
            realm.define_property(id, "snapTargetBlock", block, ACC);
            let inline = wrap_opt(realm, 0, *inline);
            realm.define_property(id, "snapTargetInline", inline, ACC);
        }
        Some(EventDetail::ContentVisibility { skipped }) => {
            realm.define_property(id, "skipped", Value::Bool(*skipped), ACC);
        }
        Some(EventDetail::Animation { name, elapsed, pseudo, transition }) => {
            // (Read by the prototype getters of AnimationEvent / TransitionEvent.)
            realm.define_property(id, if *transition { "__propertyName" } else { "__animationName" }, Value::str(name), HIDDEN);
            realm.define_property(id, "__elapsedTime", Value::Number(*elapsed as f64), HIDDEN);
            realm.define_property(id, "__pseudoElement", Value::str(pseudo), HIDDEN);
        }
        Some(EventDetail::Wheel { .. }) | Some(EventDetail::Mouse { .. }) | Some(EventDetail::MouseClick { .. }) | Some(EventDetail::Pointer(_)) | Some(EventDetail::None) | None => {}
    }
    id
}

struct MouseFields {
    x: f32,
    y: f32,
    button: i32,
    buttons: u32,
    mods: (bool, bool, bool, bool),
    count: f64,
    pointer_id: i32,
    pointer_type: &'static str,
    primary: bool,
    pressure: f32,
    width: f32,
    height: f32,
}

/// `touches`, `targetTouches`, `changedTouches` and the modifier keys of a
/// native `TouchEvent`; the `Touch` objects come from the JS factory.
fn create_touch_lists(realm: &mut Realm, id: ObjectId, t: &crate::TouchDetail) {
    let _event = realm.root_object(id);
    let (sx, sy) = with_env(|env| env.scroll());
    realm.define_property(id, "detail", Value::Number(0.0), ACC);
    let mut roots = Vec::new();
    let mut lists = Vec::new();
    for list in [&t.touches, &t.target_touches, &t.changed_touches] {
        let mut items = Vec::new();
        for p in list.iter() {
            let target = wrap_opt(realm, 0, Some(p.target));
            let row = vec![
                Value::Number(f64::from(p.id)), target,
                Value::Number(p.x as f64), Value::Number(p.y as f64),
                Value::Number((p.x + sx) as f64), Value::Number((p.y + sy) as f64),
                Value::Number(p.x as f64), Value::Number(p.y as f64),
                Value::Number(p.radius_x as f64), Value::Number(p.radius_y as f64),
                Value::Number(0.0), Value::Number(p.force as f64),
            ];
            let row = realm.new_array(row);
            roots.push(realm.root_object(row));
            items.push(Value::Object(row));
        }
        let array = realm.new_array(items);
        roots.push(realm.root_object(array));
        lists.push(Value::Object(array));
    }
    let mods = realm.new_array(vec![Value::Bool(t.ctrl), Value::Bool(t.shift), Value::Bool(t.alt), Value::Bool(t.meta)]);
    roots.push(realm.root_object(mods));
    lists.push(Value::Object(mods));
    let factory = state().borrow().factories.get("touchEvent").cloned();
    if let Some(factory) = factory {
        let _ = realm.call(factory, Value::Object(id), &lists);
    }
}

fn key_get_modifier_state(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?;
    let prop = match name.as_str() {
        "Control" => "ctrlKey",
        "Shift" => "shiftKey",
        "Alt" => "altKey",
        "Meta" => "metaKey",
        _ => {
            let mods = realm.get_str(this, "__modifiers")?;
            if mods.is_object() {
                let v = realm.get_str(mods, &name)?;
                return Ok(Value::Bool(realm.to_boolean(&v)));
            }
            return Ok(Value::Bool(false));
        }
    };
    realm.get_str(this, prop)
}

/// EventModifierInit's `modifierAltGraph` / `modifierCapsLock`: kept in a
/// hidden `__modifiers` object read by `getModifierState()`.
fn define_extra_modifiers(realm: &mut Realm, id: ObjectId, dict: &Value) -> JsResult<()> {
    let mods = realm.new_object_with_proto(None);
    for (member, key) in [("modifierAltGraph", "AltGraph"), ("modifierCapsLock", "CapsLock")] {
        if dict_bool(realm, dict, member)? == Some(true) {
            realm.define_property(mods, key, Value::Bool(true), ACC);
        }
    }
    realm.define_property(id, "__modifiers", Value::Object(mods), HIDDEN);
    Ok(())
}

/// Legacy `keyCode` for a `key` value.
pub fn key_code_for(key: &str) -> u32 {
    match key {
        "Backspace" => 8,
        "Tab" => 9,
        "Enter" => 13,
        "Shift" => 16,
        "Control" => 17,
        "Alt" => 18,
        "Pause" => 19,
        "CapsLock" => 20,
        "Escape" => 27,
        " " => 32,
        "PageUp" => 33,
        "PageDown" => 34,
        "End" => 35,
        "Home" => 36,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        "Insert" => 45,
        "Delete" => 46,
        "Meta" => 91,
        "ContextMenu" => 93,
        _ => {
            let mut chars = key.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => {
                    if c.is_ascii_alphabetic() {
                        c.to_ascii_uppercase() as u32
                    } else if c.is_ascii_digit() {
                        c as u32
                    } else {
                        match c {
                            ';' => 186,
                            '=' => 187,
                            ',' => 188,
                            '-' => 189,
                            '.' => 190,
                            '/' => 191,
                            '`' => 192,
                            '[' => 219,
                            '\\' => 220,
                            ']' => 221,
                            '\'' => 222,
                            _ => 0,
                        }
                    }
                }
                _ => {
                    if let Some(n) = key.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
                        111 + n
                    } else {
                        0
                    }
                }
            }
        }
    }
}

// ------------------------------------------------------------ Event natives

fn ev_init_from_dict(realm: &mut Realm, dict: &Value) -> JsResult<EventInit> {
    Ok(EventInit {
        bubbles: dict_bool(realm, dict, "bubbles")?.unwrap_or(false),
        cancelable: dict_bool(realm, dict, "cancelable")?.unwrap_or(false),
        detail: None,
    })
}

fn copy_dict_props(realm: &mut Realm, id: ObjectId, dict: &Value, props: &[(&str, Value)]) -> JsResult<()> {
    for (k, default) in props {
        let v = dict_value(realm, dict, k)?;
        let v = if v.is_undefined() { default.clone() } else { v };
        realm.define_property(id, *k, v, ACC);
    }
    Ok(())
}

fn event_ctor_generic(realm: &mut Realm, class: &str, args: &[Value]) -> JsResult<ObjectId> {
    let ty = arg_str(realm, args, 0)?;
    let dict = arg(args, 1);
    let init = ev_init_from_dict(realm, &dict)?;
    let id = create_event(realm, class, &ty, &init, false);
    if dict.is_object() {
        if let Some(true) = dict_bool(realm, &dict, "composed")? {
            if let Some(d) = realm.host_data_mut::<EventData>(id) {
                d.composed = true;
            }
        }
    }
    // Honour subclassing (`class MyEvent extends Event`).
    let p = realm.proto_from_new_target(proto(class));
    realm.obj_mut(id).set_proto(Some(p));
    Ok(id)
}

fn event_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    Ok(Value::Object(event_ctor_generic(realm, "Event", args)?))
}

fn custom_event_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = event_ctor_generic(realm, "CustomEvent", args)?;
    let dict = arg(args, 1);
    let detail = dict_value(realm, &dict, "detail")?;
    realm.define_property(id, "detail", if detail.is_undefined() { Value::Null } else { detail }, ACC);
    Ok(Value::Object(id))
}

fn ui_event_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = event_ctor_generic(realm, "UIEvent", args)?;
    let dict = arg(args, 1);
    copy_dict_props(realm, id, &dict, &[("detail", Value::Number(0.0)), ("view", Value::Null)])?;
    Ok(Value::Object(id))
}

fn mouse_event_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = event_ctor_generic(realm, "MouseEvent", args)?;
    let dict = arg(args, 1);
    let zero = Value::Number(0.0);
    copy_dict_props(
        realm,
        id,
        &dict,
        &[
            ("clientX", zero.clone()),
            ("clientY", zero.clone()),
            ("screenX", zero.clone()),
            ("screenY", zero.clone()),
            ("movementX", zero.clone()),
            ("movementY", zero.clone()),
            ("button", zero.clone()),
            ("buttons", zero.clone()),
            ("detail", zero.clone()),
            ("ctrlKey", Value::Bool(false)),
            ("shiftKey", Value::Bool(false)),
            ("altKey", Value::Bool(false)),
            ("metaKey", Value::Bool(false)),
            ("relatedTarget", Value::Null),
            ("view", Value::Null),
            ("pointerId", Value::Number(1.0)),
            ("pointerType", Value::str("mouse")),
            ("isPrimary", Value::Bool(true)),
            ("deltaX", zero.clone()),
            ("deltaY", zero.clone()),
            ("deltaZ", zero.clone()),
            ("deltaMode", zero),
        ],
    )?;
    define_extra_modifiers(realm, id, &dict)?;
    Ok(Value::Object(id))
}

fn keyboard_event_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = event_ctor_generic(realm, "KeyboardEvent", args)?;
    let dict = arg(args, 1);
    copy_dict_props(
        realm,
        id,
        &dict,
        &[
            ("view", Value::Null),
            ("key", Value::str("")),
            ("code", Value::str("")),
            ("location", Value::Number(0.0)),
            ("ctrlKey", Value::Bool(false)),
            ("shiftKey", Value::Bool(false)),
            ("altKey", Value::Bool(false)),
            ("metaKey", Value::Bool(false)),
            ("repeat", Value::Bool(false)),
            ("isComposing", Value::Bool(false)),
            ("charCode", Value::Number(0.0)),
        ],
    )?;
    let key = realm.get_str(Value::Object(id), "key")?;
    let key = realm.to_rust_string(key)?;
    let kc = dict_value(realm, &dict, "keyCode")?;
    let kc = if kc.is_undefined() { Value::Number(key_code_for(&key) as f64) } else { kc };
    realm.define_property(id, "keyCode", kc.clone(), ACC);
    let which = dict_value(realm, &dict, "which")?;
    realm.define_property(id, "which", if which.is_undefined() { kc } else { which }, ACC);
    realm.define_method(id, "getModifierState", 1, key_get_modifier_state);
    define_extra_modifiers(realm, id, &dict)?;
    Ok(Value::Object(id))
}

/// StaticRange objects and their node wrappers live in the JS realm.
fn input_ranges(realm: &mut Realm, event: ObjectId, args: &[Value]) -> JsResult<()> {
    let factory = state().borrow().factories.get("inputRanges").cloned();
    if let Some(factory) = factory {
        let result = realm.call(factory, Value::Object(event), args)?;
        let nonempty = realm.to_boolean(&result);
        realm.host_data_mut::<EventData>(event).unwrap().has_input_ranges = nonempty;
    }
    Ok(())
}

fn input_event_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = event_ctor_generic(realm, "InputEvent", args)?;
    let _keep = realm.root_object(id);
    let dict = arg(args, 1);
    copy_dict_props(realm, id, &dict, &[("data", Value::Null), ("inputType", Value::str("")), ("isComposing", Value::Bool(false))])?;
    let transfer = dict_value(realm, &dict, "dataTransfer")?;
    if !transfer.is_undefined() {
        set_input_event_transfer(realm, id, transfer);
    }
    let ranges = dict_value(realm, &dict, "targetRanges")?;
    if !ranges.is_undefined() { input_ranges(realm, id, &[ranges])?; }
    Ok(Value::Object(id))
}

pub(crate) fn set_input_event_transfer(realm: &mut Realm, event: ObjectId, transfer: Value) {
    let slot = state().borrow().input_event_transfer;
    realm.define_property(event, slot, transfer, 0);
}

fn input_event_transfer(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let slot = PropertyKey::Symbol(state().borrow().input_event_transfer);
    let transfer = this.as_object().and_then(|event| {
        realm.obj(event).props.get(&slot).map(|property| property.value.clone())
    });
    transfer.ok_or_else(|| realm.throw_type_error("Illegal invocation: not an InputEvent"))
}

fn focus_event_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = event_ctor_generic(realm, "FocusEvent", args)?;
    let dict = arg(args, 1);
    copy_dict_props(realm, id, &dict, &[("view", Value::Null), ("detail", Value::Number(0.0)), ("relatedTarget", Value::Null)])?;
    Ok(Value::Object(id))
}

fn composition_event_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = event_ctor_generic(realm, "CompositionEvent", args)?;
    let dict = arg(args, 1);
    copy_dict_props(realm, id, &dict, &[("view", Value::Null), ("detail", Value::Number(0.0))])?;
    let data = dict_value(realm, &dict, "data")?;
    let data = if data.is_undefined() { Value::str("") } else { Value::str(&realm.to_rust_string(data)?) };
    realm.define_property(id, "data", data, ACC);
    Ok(Value::Object(id))
}

fn error_event_text(realm: &mut Realm, dict: &Value, name: &str) -> JsResult<Value> {
    let value = dict_value(realm, dict, name)?;
    if value.is_undefined() {
        Ok(Value::str(""))
    } else {
        Ok(Value::String(realm.to_string(value)?))
    }
}

const ERROR_EVENT_MEMBERS: [&str; 5] = ["message", "filename", "lineno", "colno", "error"];

fn error_event_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return Err(realm.throw_type_error("Failed to construct 'ErrorEvent': 1 argument required, but only 0 present."));
    }
    let id = event_ctor_generic(realm, "ErrorEvent", args)?;
    let _event_root = realm.root_object(id);
    let dict = arg(args, 1);
    let colno = dict_value(realm, &dict, "colno")?;
    let colno = realm.to_uint32(colno)?;
    let error = dict_value(realm, &dict, "error")?;
    let error = if error.is_undefined() { Value::Null } else { error };
    let _error_root = error.as_object().map(|obj| realm.root_object(obj));
    let filename = error_event_text(realm, &dict, "filename")?;
    let lineno = dict_value(realm, &dict, "lineno")?;
    let lineno = realm.to_uint32(lineno)?;
    let message = error_event_text(realm, &dict, "message")?;
    let fields = vec![message, filename, Value::Number(lineno as f64), Value::Number(colno as f64), error];

    // Global error handlers read the event's data even if script shadows
    // the public properties. The private slot also traces the thrown value.
    let slot = state().borrow().error_event_arguments;
    let storage = realm.new_array_value(fields);
    realm.define_property(id, PropertyKey::Symbol(slot), storage, 0);
    realm.host_data_mut::<EventData>(id).expect("ErrorEvent data").error_arguments = Some(slot);
    Ok(Value::Object(id))
}

fn error_event_arguments(realm: &Realm, id: ObjectId) -> Option<&[Value]> {
    let slot = realm.host_data::<EventData>(id)?.error_arguments?;
    let storage = realm.obj(id).props.get(&PropertyKey::Symbol(slot))?.value.as_object()?;
    Some(realm.obj(storage).array_elements()?.as_slice())
}

fn error_event_getter(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let index = *native_data::<usize>(realm).expect("ErrorEvent getter index");
    this.as_object()
        .and_then(|id| error_event_arguments(realm, id))
        .and_then(|fields| fields.get(index))
        .cloned()
        .ok_or_else(|| realm.throw_type_error("Illegal invocation"))
}

fn message_event_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = event_ctor_generic(realm, "MessageEvent", args)?;
    let dict = arg(args, 1);
    let ports = realm.new_array_value(vec![]);
    copy_dict_props(realm, id, &dict, &[("data", Value::Null), ("origin", Value::str("")), ("lastEventId", Value::str("")), ("source", Value::Null), ("ports", ports)])?;
    Ok(Value::Object(id))
}

fn popstate_event_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = event_ctor_generic(realm, "PopStateEvent", args)?;
    let dict = arg(args, 1);
    copy_dict_props(realm, id, &dict, &[("state", Value::Null)])?;
    Ok(Value::Object(id))
}

fn hashchange_event_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = event_ctor_generic(realm, "HashChangeEvent", args)?;
    let dict = arg(args, 1);
    copy_dict_props(realm, id, &dict, &[("oldURL", Value::str("")), ("newURL", Value::str(""))])?;
    Ok(Value::Object(id))
}

fn progress_event_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = event_ctor_generic(realm, "ProgressEvent", args)?;
    let dict = arg(args, 1);
    copy_dict_props(realm, id, &dict, &[("lengthComputable", Value::Bool(false)), ("loaded", Value::Number(0.0)), ("total", Value::Number(0.0))])?;
    Ok(Value::Object(id))
}

enum SourcedEventKind {
    Toggle { old_state: String, new_state: String },
    Command(String),
}

struct SourcedEventData {
    kind: SourcedEventKind,
    source: Option<NodeRef>,
}

pub(crate) fn fire_element_toggle(realm: &mut Realm, node: NodeRef, ty: &str, old: &str, new: &str, cancelable: bool, source: Option<NodeRef>) -> bool {
    let target = TargetKey::Node(node);
    if !any_listener_on_path(realm, target, ty) {
        return true;
    }
    let event = create_event(realm, "ToggleEvent", ty, &EventInit::simple(false, cancelable), true);
    realm.host_data_mut::<EventData>(event).unwrap().sourced = Some(Box::new(SourcedEventData {
        kind: SourcedEventKind::Toggle { old_state: old.into(), new_state: new.into() }, source,
    }));
    !dispatch_object(realm, target, event, None).default_prevented
}

fn toggle_event_ctor(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    if realm.new_target().is_undefined() || args.is_empty() {
        return Err(realm.throw_type_error("ToggleEvent requires construction with an event type"));
    }
    let dict = arg(args, 1);
    if !dict.is_nullish() && !dict.is_object() { return Err(realm.throw_type_error("Expected a ToggleEventInit dictionary")); }
    let id = event_ctor_generic(realm, "ToggleEvent", args)?;
    let _root = realm.root_object(id);
    let new_state = dict_str(realm, &dict, "newState")?.unwrap_or_default();
    let old_state = dict_str(realm, &dict, "oldState")?.unwrap_or_default();
    let source = event_source_argument(realm, &dict)?;
    realm.host_data_mut::<EventData>(id).unwrap().sourced = Some(Box::new(SourcedEventData {
        kind: SourcedEventKind::Toggle { old_state, new_state }, source,
    }));
    Ok(Value::Object(id))
}

fn event_source_argument(realm: &mut Realm, dictionary: &Value) -> JsResult<Option<NodeRef>> {
    let value = dict_value(realm, dictionary, "source")?;
    if value.is_nullish() { return Ok(None); }
    let Some(source) = node_of(realm, &value).filter(|node| with_doc(node.doc, |doc| {
        doc.tag(node.node).is_some_and(|tag| !tag.starts_with('#'))
    })) else { return realm.type_error("Event source must be an Element") };
    Ok(Some(source))
}

fn sourced_event_data<'a>(realm: &'a mut Realm, this: &Value) -> JsResult<&'a SourcedEventData> {
    let Some(id) = this.as_object().filter(|&id| realm.host_data::<EventData>(id).is_some_and(|d| d.sourced.is_some())) else {
        return realm.type_error("Expected an event with a source");
    };
    Ok(realm.host_data::<EventData>(id).unwrap().sourced.as_deref().unwrap())
}
fn toggle_old_state(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let SourcedEventKind::Toggle { old_state, .. } = &sourced_event_data(realm, &this)?.kind else {
        return realm.type_error("Expected a ToggleEvent");
    };
    Ok(Value::str(old_state))
}
fn toggle_new_state(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let SourcedEventKind::Toggle { new_state, .. } = &sourced_event_data(realm, &this)?.kind else {
        return realm.type_error("Expected a ToggleEvent");
    };
    Ok(Value::str(new_state))
}
fn toggle_source(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = sourced_event_data(realm, &this)?;
    if !matches!(data.kind, SourcedEventKind::Toggle { .. }) { return realm.type_error("Expected a ToggleEvent"); }
    let source = data.source;
    retarget_event_source(realm, &this, source)
}

fn retarget_event_source(realm: &mut Realm, this: &Value, source: Option<NodeRef>) -> JsResult<Value> {
    let Some(source) = source else { return Ok(Value::Null) };
    let current = event_data(realm, this)?.current_target.clone();
    let against = node_of(realm, &current).filter(|n| n.doc == source.doc).map_or(Document::ROOT, |n| n.node);
    let node = with_doc(source.doc, |doc| {
        (source.node < doc.node_count()).then(|| crate::shadow::retarget(doc, source.node, against))
    });
    Ok(wrap_opt(realm, source.doc, node))
}

fn command_event_ctor(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    if realm.new_target().is_undefined() || args.is_empty() {
        return realm.type_error("CommandEvent requires construction with an event type");
    }
    let dictionary = arg(args, 1);
    if !dictionary.is_nullish() && !dictionary.is_object() {
        return realm.type_error("Expected a CommandEventInit dictionary");
    }
    let event = event_ctor_generic(realm, "CommandEvent", args)?;
    let _root = realm.root_object(event);
    let command = dict_str(realm, &dictionary, "command")?.unwrap_or_default();
    let source = event_source_argument(realm, &dictionary)?;
    realm.host_data_mut::<EventData>(event).unwrap().sourced = Some(Box::new(SourcedEventData {
        kind: SourcedEventKind::Command(command), source,
    }));
    Ok(Value::Object(event))
}

fn command_event_command(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let SourcedEventKind::Command(command) = &sourced_event_data(realm, &this)?.kind else {
        return realm.type_error("Expected a CommandEvent");
    };
    Ok(Value::str(command))
}

fn command_event_source(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = sourced_event_data(realm, &this)?;
    if !matches!(data.kind, SourcedEventKind::Command(_)) { return realm.type_error("Expected a CommandEvent"); }
    let source = data.source;
    retarget_event_source(realm, &this, source)
}

/// `SnapEvent` (CSS Scroll Snap 2): the snap targets are plain members.
fn snap_event_ctor(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    if realm.new_target().is_undefined() || args.is_empty() {
        return realm.type_error("SnapEvent requires construction with an event type");
    }
    let id = event_ctor_generic(realm, "SnapEvent", args)?;
    let dict = arg(args, 1);
    copy_dict_props(realm, id, &dict, &[("snapTargetBlock", Value::Null), ("snapTargetInline", Value::Null)])?;
    Ok(Value::Object(id))
}

fn generic_sub_event_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    // Used for classes whose dictionary members are copied verbatim.
    let id = event_ctor_generic(realm, "Event", args)?;
    let dict = arg(args, 1);
    if dict.is_object() {
        if let V::Object(d) = dict.v() {
            let keys = realm.own_enumerable_string_keys(d)?;
            for k in keys {
                let ks = k.as_str().map(|s| s.to_rust_string()).unwrap_or_default();
                if matches!(ks.as_str(), "bubbles" | "cancelable" | "composed") {
                    continue;
                }
                let v = realm.get(dict.clone(), k.clone())?;
                realm.define_property(id, k, v, ACC);
            }
        }
    }
    let p = realm.proto_from_new_target(proto("Event"));
    realm.obj_mut(id).set_proto(Some(p));
    Ok(Value::Object(id))
}

macro_rules! ev_getter {
    ($name:ident, $field:ident, $conv:expr) => {
        fn $name(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
            let d = event_data(realm, &this)?;
            #[allow(clippy::redundant_closure_call)]
            Ok(($conv)(&d.$field))
        }
    };
}
ev_getter!(ev_type, ty, |t: &String| Value::str(t));
ev_getter!(ev_bubbles, bubbles, |b: &bool| Value::Bool(*b));
ev_getter!(ev_cancelable, cancelable, |b: &bool| Value::Bool(*b));
ev_getter!(ev_composed, composed, |b: &bool| Value::Bool(*b));
ev_getter!(ev_default_prevented, default_prevented, |b: &bool| Value::Bool(*b));
ev_getter!(ev_is_trusted, is_trusted, |b: &bool| Value::Bool(*b));
ev_getter!(ev_time_stamp, time_stamp, |t: &f64| Value::Number(*t));
ev_getter!(ev_phase, phase, |p: &u8| Value::Number(*p as f64));
ev_getter!(ev_cancel_bubble, propagation_stopped, |b: &bool| Value::Bool(*b));

fn ev_target(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let value = event_data(realm, &this)?.target.clone();
    crate::frames::expose_window(realm, value, None)
}

fn ev_current_target(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let value = event_data(realm, &this)?.current_target.clone();
    crate::frames::expose_window(realm, value, None)
}

fn ev_focus_view(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let slot = event_data(realm, &this)?.focus_view_slot;
    let value = slot.and_then(|slot| {
        let id = this.as_object()?;
        realm.obj(id).props.get(&PropertyKey::Symbol(slot)).map(|view| view.value.clone())
    }).unwrap_or(Value::Null);
    crate::frames::expose_window(realm, value, None)
}

fn ev_return_value(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = event_data(realm, &this)?;
    Ok(Value::Bool(!d.default_prevented))
}

fn ev_return_value_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let v = realm.to_boolean(&arg(args, 0));
    let d = event_data(realm, &this)?;
    if !v && d.cancelable && !d.in_passive {
        d.default_prevented = true;
    }
    Ok(Value::Undefined)
}

fn ev_cancel_bubble_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let v = realm.to_boolean(&arg(args, 0));
    let d = event_data(realm, &this)?;
    if v {
        d.propagation_stopped = true;
    }
    Ok(Value::Undefined)
}

fn ev_prevent_default(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = event_data(realm, &this)?;
    if d.cancelable && !d.in_passive {
        d.default_prevented = true;
    }
    Ok(Value::Undefined)
}

fn ev_stop_propagation(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    event_data(realm, &this)?.propagation_stopped = true;
    Ok(Value::Undefined)
}

fn ev_stop_immediate(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = event_data(realm, &this)?;
    d.propagation_stopped = true;
    d.immediate_stopped = true;
    Ok(Value::Undefined)
}

/// (root of a closed shadow tree, slot in a closed shadow tree) for a
/// path entry.
fn closed_tree_flags(realm: &Realm, v: &Value) -> (bool, bool) {
    let Some(n) = node_of(realm, v) else { return (false, false) };
    with_doc(n.doc, |doc| {
        let closed = |root: NodeId| doc.shadow_host(root).is_some() && doc.shadow_info.get(&root).is_some_and(|i| !i.open);
        (closed(n.node), doc.is_element(n.node, "slot") && closed(doc.tree_root(n.node)))
    })
}

/// DOM `composedPath()`: the path as seen from the current target, without
/// the nodes of closed shadow trees it cannot see.
fn ev_composed_path(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let (path, current) = {
        let d = event_data(realm, &this)?;
        (d.path.clone(), d.current_target.clone())
    };
    if path.is_empty() || current.is_null() || current.is_undefined() {
        return Ok(realm.new_array_value(Vec::new()));
    }
    let flags: Vec<(bool, bool)> = path.iter().map(|v| closed_tree_flags(realm, v)).collect();
    let same = |a: &Value, b: &Value| matches!((a.v(), b.v()), (V::Object(x), V::Object(y)) if x == y);
    let mut current_index = 0usize;
    let mut level: i32 = 0;
    for index in (0..path.len()).rev() {
        if flags[index].0 {
            level += 1;
        }
        if same(&path[index], &current) {
            current_index = index;
            break;
        }
        if flags[index].1 {
            level -= 1;
        }
    }
    let mut before = Vec::new();
    let (mut cur, mut max) = (level, level);
    for index in (0..current_index).rev() {
        if flags[index].0 {
            cur += 1;
        }
        if cur <= max {
            before.push(path[index].clone());
        }
        if flags[index].1 {
            cur -= 1;
        }
        max = max.min(cur);
    }
    before.reverse();
    let mut out = before;
    out.push(current);
    let (mut cur, mut max) = (level, level);
    for index in current_index + 1..path.len() {
        if flags[index].1 {
            cur += 1;
        }
        if cur <= max {
            out.push(path[index].clone());
        }
        if flags[index].0 {
            cur -= 1;
        }
        max = max.min(cur);
    }
    if crate::agent::multi_realm(realm) {
        out = out.into_iter().map(|value| crate::frames::expose_window(realm, value, None)).collect::<JsResult<Vec<_>>>()?;
    }
    Ok(realm.new_array_value(out))
}

fn ev_init_event(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let ty = arg_str(realm, args, 0)?;
    let bubbles = realm.to_boolean(&arg(args, 1));
    let cancelable = realm.to_boolean(&arg(args, 2));
    let d = event_data(realm, &this)?;
    // DOM "initialize an event" (ignored while dispatching).
    if !d.dispatching {
        d.initialized = true;
        d.propagation_stopped = false;
        d.immediate_stopped = false;
        d.default_prevented = false;
        d.is_trusted = false;
        d.target = Value::Null;
        d.ty = ty;
        d.bubbles = bubbles;
        d.cancelable = cancelable;
    }
    Ok(Value::Undefined)
}

fn ev_init_custom_event(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    ev_init_event(realm, this.clone(), args)?;
    if let V::Object(id) = this.v() {
        realm.define_property(id, "detail", arg(args, 3), ACC);
    }
    Ok(Value::Undefined)
}

fn ev_init_mouse_event(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    ev_init_event(realm, this.clone(), args)?;
    if let V::Object(id) = this.v() {
        let names = ["view", "detail", "screenX", "screenY", "clientX", "clientY", "ctrlKey", "altKey", "shiftKey", "metaKey", "button", "relatedTarget"];
        for (i, n) in names.iter().enumerate() {
            realm.define_property(id, *n, arg(args, 3 + i), ACC);
        }
    }
    Ok(Value::Undefined)
}

// -------------------------------------------------------------- EventTarget

/// `hasEventListener(target, type)`: whether any listener (or IDL handler)
/// for `type` is registered on `target`.
pub(crate) fn has_event_listener(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(key) = target_key(realm, &arg(args, 0)) else { return Ok(Value::Bool(false)) };
    let ty = arg_str(realm, args, 1)?;
    let st = state();
    let st = st.borrow();
    Ok(Value::Bool(st.listeners.get(&key).is_some_and(|list| list.iter().any(|l| l.ty == ty))))
}

/// Whether `target` has any listener or event handler at all.
pub(crate) fn has_any_listener(target: ObjectId) -> bool {
    state().borrow().listeners.get(&TargetKey::Object(target)).is_some_and(|list| !list.is_empty())
}

/// Resolve `this` of an EventTarget method to a key.
pub(crate) fn target_key(realm: &Realm, this: &Value) -> Option<TargetKey> {
    match this.v() {
        V::Object(o) => {
            if let Some(n) = crate::host::node_data(realm, o) {
                return Some(TargetKey::Node(n));
            }
            if matches!(realm.obj(o).kind, rabbithole_js::ObjectKind::Proxy { .. }) {
                if let Some(n) = node_of(realm, this) { return Some(TargetKey::Node(n)); }
            }
            if o == realm.global() || Some(o) == state().borrow().protos.get("__window").copied() {
                return Some(TargetKey::Window);
            }
            Some(TargetKey::Object(o))
        }
        V::Undefined | V::Null => Some(TargetKey::Window),
        _ => None,
    }
}

/// [`target_key`] for the EventTarget operations: plain objects that do not
/// inherit from `EventTarget.prototype` are not event targets.
fn event_target_key(realm: &Realm, this: &Value) -> Option<TargetKey> {
    let key = target_key(realm, this)?;
    if let TargetKey::Object(o) = key {
        let et = proto("EventTarget");
        let mut p = realm.obj(o).proto;
        while let Some(q) = p {
            if q == et {
                return Some(key);
            }
            p = realm.obj(q).proto;
        }
        // (Objects from other parts of the engine with their own target
        // semantics, e.g. a WindowProxy's target, keep working.)
        if matches!(&realm.obj(o).kind, rabbithole_js::ObjectKind::Proxy { .. }) {
            return Some(key);
        }
        return None;
    }
    Some(key)
}

fn listener_capture(realm: &mut Realm, options: &Value) -> JsResult<bool> {
    if options.is_object() {
        Ok(dict_bool(realm, options, "capture")?.unwrap_or(false))
    } else {
        Ok(realm.to_boolean(options))
    }
}

/// (capture, once, passive if given, signal) of an options argument.
fn listener_options_raw(realm: &mut Realm, v: &Value) -> JsResult<(bool, bool, Option<bool>, Option<ObjectId>)> {
    let capture = listener_capture(realm, v)?;
    if !v.is_object() {
        return Ok((capture, false, None, None));
    }
    let once = dict_bool(realm, v, "once")?.unwrap_or(false);
    let passive = dict_bool(realm, v, "passive")?;
    let signal = dict_value(realm, v, "signal")?;
    let signal = match signal.v() {
        V::Undefined => None,
        V::Object(o) => Some(o),
        _ => return Err(realm.throw_type_error("Failed to read the 'signal' property from 'AddEventListenerOptions': Failed to convert value to 'AbortSignal'.")),
    };
    Ok((capture, once, passive, signal))
}

/// DOM "default passive value": touch and wheel listeners on the window,
/// the document, the document element and the body are passive.
fn default_passive(key: TargetKey, ty: &str) -> bool {
    if !matches!(ty, "touchstart" | "touchmove" | "wheel" | "mousewheel") {
        return false;
    }
    match key {
        TargetKey::Window => true,
        TargetKey::Node(n) => with_doc(n.doc, |doc| n.node == Document::ROOT || doc.html_element() == Some(n.node) || doc.body() == Some(n.node)),
        _ => false,
    }
}

fn et_add_event_listener(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(r) = crate::agent::in_node_realm(realm, &this, args, et_add_event_listener) {
        return r;
    }
    let Some(key) = event_target_key(realm, &this) else {
        return Err(realm.throw_type_error("Illegal invocation"));
    };
    let ty = arg_str(realm, args, 0)?;
    let cb = arg(args, 1);
    let (capture, once, passive, signal) = listener_options_raw(realm, &arg(args, 2))?;
    if !cb.is_object() {
        return Ok(Value::Undefined);
    }
    let passive = passive.unwrap_or_else(|| default_passive(key, &ty));
    if let Some(sig) = signal {
        if get_hidden(realm, sig, "__aborted").truthy() {
            return Ok(Value::Undefined);
        }
    }
    add_listener(realm, key, &ty, cb, capture, once, passive, signal, &this);
    Ok(Value::Undefined)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn add_listener(realm: &mut Realm, key: TargetKey, ty: &str, cb: Value, capture: bool, once: bool, passive: bool, signal: Option<ObjectId>, this: &Value) {
    if ty == "slotchange" {
        crate::shadow::note_slotchange_listener();
    }
    if let TargetKey::Object(o) = key { realm.set_host_keyed(o); }
    {
        let st = state();
        let mut st = st.borrow_mut();
        if st.listeners.get(&key).is_some_and(|list| list.iter().any(|l| l.ty == ty && l.capture == capture && realm.strict_equals(&l.callback, &cb))) {
            return;
        }
        st.push_listener(key, Listener { ty: ty.to_string(), callback: cb.clone(), capture, once, passive, demoted: false, signal, removed: Rc::new(std::cell::Cell::new(false)), is_handler: false, builtin: false });
    }
    root_listener(realm, key, Some(this), &cb);
    if let Some(sig) = signal {
        // Register for removal on abort.
        let entry = realm.new_array_value(vec![]);
        let existing = get_hidden(realm, sig, "__listeners");
        let arr = if existing.is_object() { existing } else { set_hidden(realm, sig, "__listeners", entry.clone()); entry };
        let rec = object_from(realm, vec![("type", Value::str(ty)), ("callback", cb), ("capture", Value::Bool(capture))]);
        if let (V::Object(a), V::Object(_)) = (arr.v(), rec.v()) {
            if let rabbithole_js::ObjectKind::Array { elements, length } = &mut realm.obj_mut(a).kind {
                elements.push(rec);
                *length = elements.len() as u32;
            }
        }
    }
}

/// HTML "erase all event listeners and handlers" for document `d` (its
/// shadow-including inclusive descendants and, for this realm's own
/// document, the window): every listener is removed at once (also from a
/// dispatch in progress) and event handlers are deactivated.
pub(crate) fn erase_listeners_and_handlers(realm: &mut Realm, d: u32) {
    let mut keys: Vec<TargetKey> = with_doc(d, |doc| doc.shadow_including_descendants(rabbithole_dom::Document::ROOT)).into_iter().map(|node| TargetKey::Node(NodeRef { doc: d, node })).collect();
    if d == 0 {
        keys.push(TargetKey::Window);
    }
    let mut unrooted = Vec::new();
    let mut handler_objects = Vec::new();
    let mut attributes = Vec::new();
    {
        let st = state();
        let mut st = st.borrow_mut();
        for key in &keys {
            if let Some(list) = st.listeners.remove(key) {
                for l in list {
                    l.removed.set(true);
                    if !l.callback.is_null() {
                        unrooted.push((*key, l.callback));
                    }
                }
            }
            match key {
                TargetKey::Node(n) => {
                    if let Some(&o) = st.wrappers.get(n) {
                        handler_objects.push(o);
                    }
                    attributes.push(*n);
                }
                TargetKey::Window => handler_objects.push(realm.global()),
                TargetKey::Object(_) => {}
            }
        }
        st.listener_counts.retain(|(k, _), _| !keys.contains(k));
    }
    for (key, cb) in unrooted {
        unroot_listener(realm, key, None, &cb);
    }
    // IDL handlers (hidden `__on_<type>` properties) become null.
    for o in handler_objects {
        let hidden: Vec<PropertyKey> = realm.obj(o).props.keys().into_iter().filter(|k| matches!(k, PropertyKey::String(s) if s.to_rust_string().starts_with("__on_"))).collect();
        for k in hidden {
            realm.define_property(o, k, Value::Null, rabbithole_js::HIDDEN);
        }
    }
    // Content attribute handlers are deactivated until the attribute is set.
    for n in attributes {
        let types: Vec<String> = with_doc(d, |doc| doc.element(n.node).map(|e| e.attrs.iter().filter_map(|(k, _)| k.strip_prefix("on").map(str::to_string)).collect()).unwrap_or_default());
        for ty in types {
            set_inline_handler(realm, n, &ty, Some(Value::Null));
        }
    }
}

pub(crate) fn remove_listener(realm: &mut Realm, key: TargetKey, ty: &str, cb: &Value, capture: bool, this: Option<&Value>) {
    let removed_cb = {
        let st = state();
        let mut st = st.borrow_mut();
        let Some(list) = st.listeners.get(&key) else { return };
        let pos = list.iter().position(|l| l.ty == ty && l.capture == capture && realm.strict_equals(&l.callback, cb));
        match pos {
            Some(p) => {
                Some(st.take_listener(key, p).callback)
            }
            None => None,
        }
    };
    if let Some(cb) = removed_cb {
        unroot_listener(realm, key, this, &cb);
    }
}

fn et_remove_event_listener(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(r) = crate::agent::in_node_realm(realm, &this, args, et_remove_event_listener) {
        return r;
    }
    let Some(key) = event_target_key(realm, &this) else {
        return Err(realm.throw_type_error("Illegal invocation"));
    };
    let ty = arg_str(realm, args, 0)?;
    let cb = arg(args, 1);
    let capture = listener_capture(realm, &arg(args, 2))?;
    remove_listener(realm, key, &ty, &cb, capture, Some(&this));
    Ok(Value::Undefined)
}

fn et_dispatch_event(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(r) = crate::agent::in_node_realm(realm, &this, args, et_dispatch_event) {
        return r;
    }
    let Some(key) = event_target_key(realm, &this) else {
        return Err(realm.throw_type_error("Illegal invocation"));
    };
    let ev = arg(args, 0);
    let V::Object(eid) = ev.v() else {
        return Err(realm.throw_type_error("parameter 1 is not of type 'Event'."));
    };
    if realm.host_data::<EventData>(eid).is_none() {
        return Err(realm.throw_type_error("parameter 1 is not of type 'Event'."));
    }
    if realm.host_data::<EventData>(eid).map(|d| d.dispatching || !d.initialized).unwrap_or(false) {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", "Failed to execute 'dispatchEvent' on 'EventTarget': The event is already being dispatched or was not initialized."));
    }
    if let Some(d) = realm.host_data_mut::<EventData>(eid) {
        d.is_trusted = false;
    }
    if let TargetKey::Node(n) = key {
        if let Some(frame) = frame_id_of(n.doc).filter(|&frame| with_env(|env| env.frame_fully_active(frame))) {
            // A node of a same-origin frame: its listeners live in the
            // frame's realm, where the event is re-created and dispatched.
            return dispatch_into_frame(realm, frame, n, eid, &ev);
        }
    }
    let r = dispatch_object(realm, key, eid, Some(this));
    Ok(Value::Bool(!r.default_prevented))
}

/// `dispatchEvent` at a node of a same-origin child frame's document.
fn dispatch_into_frame(realm: &mut Realm, frame: u64, n: NodeRef, eid: ObjectId, ev: &Value) -> JsResult<Value> {
    let Some(document) = frame_document_identity(n.doc) else { return Ok(Value::Bool(true)); };
    let document_still_current = || frame_id_of(n.doc) == Some(frame)
        && frame_document_identity(n.doc).as_ref() == Some(&document);
    let can_dispatch_local = || document_still_current() || FrameDocument::lookup(n.doc).is_some();
    let dispatch_local = |realm: &mut Realm| dispatch_object(realm, TargetKey::Node(n), eid, None);
    let api = state().borrow().protos.get("__frames_api").copied();
    let (iface, init) = match api {
        Some(api) => {
            let f = realm.get_str(Value::Object(api), "eventInit")?;
            let pair = realm.call(f, Value::Object(api), &[ev.clone()])?;
            let _pair_root = realm.root(pair.clone());
            let iface = realm.get_str(pair.clone(), "0")?;
            let init = realm.get_str(pair, "1")?;
            (realm.to_rust_string(iface)?, realm.to_rust_string(init)?)
        }
        None => ("Event".to_string(), "{}".to_string()),
    };
    let ty = realm.host_data::<EventData>(eid).map(|d| d.ty.clone()).unwrap_or_default();
    // Listeners this realm added to nodes of that document (a parent
    // script calling `addEventListener` on `iframe.contentDocument`
    // nodes) live here: they run after the frame's own.
    let local_listeners = {
        let st = state();
        let st = st.borrow();
        st.listener_counts.iter().any(|((k, t), c)| *c > 0 && *t == ty && matches!(k, TargetKey::Node(m) if m.doc == n.doc))
    };
    if !document_still_current() || !with_env(|env| env.frame_fully_active(frame)) {
        return Ok(Value::Bool(!can_dispatch_local() || !dispatch_local(realm).default_prevented));
    }
    match crate::frames::call_frame(frame, crate::FrameCall::Dispatch { node: n.node, iface, ty, init }) {
        Some(crate::FrameReply::Bool(not_cancelled)) => {
            if !not_cancelled {
                if let Some(d) = realm.host_data_mut::<EventData>(eid) {
                    d.default_prevented = true;
                }
            }
            if local_listeners && can_dispatch_local() {
                let r = dispatch_object(realm, TargetKey::Node(n), eid, None);
                return Ok(Value::Bool(!r.default_prevented));
            }
            Ok(Value::Bool(not_cancelled))
        }
        Some(crate::FrameReply::Error(m)) => {
            crate::host::log("error", &format!("Uncaught {m}"));
            if local_listeners && can_dispatch_local() {
                let r = dispatch_object(realm, TargetKey::Node(n), eid, None);
                return Ok(Value::Bool(!r.default_prevented));
            }
            Ok(Value::Bool(true))
        }
        // A non-scriptable frame can still have local listeners.
        _ if can_dispatch_local() => {
            let r = dispatch_object(realm, TargetKey::Node(n), eid, None);
            Ok(Value::Bool(!r.default_prevented))
        }
        _ => Ok(Value::Bool(true)),
    }
}

fn et_ctor(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let p = realm.proto_from_new_target(proto("EventTarget"));
    let o = realm.new_object_with_proto(Some(p));
    realm.set_class_name(o, "EventTarget");
    Ok(Value::Object(o))
}

// --------------------------------------------------------------- dispatch

/// DOM "get the parent" for event paths: a slotted node's parent is its
/// assigned slot, a shadow root's parent is its host (unless the event is
/// not composed and the shadow root is the root of the original target).
pub(crate) fn event_parent(doc: &Document, node: NodeId, composed: bool, target_root: NodeId) -> Option<NodeId> {
    if let Some(p) = doc.parent(node) {
        if doc.shadow_root(p).is_some() {
            // Slottables of a shadow host propagate through their slot.
            if let Some(s) = doc.assigned_slot(node) {
                return Some(s);
            }
        }
        return Some(p);
    }
    let host = doc.shadow_host(node)?;
    if !composed && node == target_root {
        return None;
    }
    Some(host)
}

struct EventPathEntry {
    key: TargetKey,
    invocation_target: Value,
    adjusted_target: Value,
    in_shadow_tree: bool,
}

/// The propagation path from the target to the document and window.
fn build_path(realm: &mut Realm, key: TargetKey, composed: bool, event_type: &str, related: Option<NodeRef>, source: Option<NodeRef>) -> Vec<EventPathEntry> {
    let mut path = Vec::new();
    match key {
        TargetKey::Window => {
            let w = window_value(realm);
            path.push(EventPathEntry { key, invocation_target: w.clone(), adjusted_target: w, in_shadow_tree: false });
        }
        TargetKey::Object(o) => path.push(EventPathEntry {
            key, invocation_target: Value::Object(o), adjusted_target: Value::Object(o), in_shadow_tree: false,
        }),
        TargetKey::Node(n) => {
            let mut chain = Vec::new();
            let mut reaches_document = false;
            let related = related.filter(|r| r.doc == n.doc);
            let source = source.filter(|source| source.doc == n.doc);
            with_doc(n.doc, |doc| {
                let source = source.filter(|source| source.node < doc.node_count());
                let target_root = doc.tree_root(n.node);
                let has_shadow_trees = !doc.shadow_hosts.is_empty();
                let mut in_shadow_tree = doc.is_shadow_root(target_root);
                let mut cur = Some(n.node);
                while let Some(c) = cur {
                    let adjusted = if has_shadow_trees { crate::shadow::retarget(doc, n.node, c) } else { n.node };
                    // Across a shadow boundary the adjusted target and
                    // related target can become the same host. The path
                    // ends before that host, rather than only suppressing
                    // its listeners during dispatch.
                    if let Some(r) = related {
                        if (r != n || adjusted != n.node) && crate::shadow::retarget(doc, r.node, c) == adjusted {
                            break;
                        }
                    }
                    // A boundary can merge distinct source and target nodes.
                    // When they were already the same node, a composed event
                    // still reaches that node's shadow hosts.
                    if adjusted != n.node && source.is_some_and(|source| {
                        source != n && crate::shadow::retarget(doc, source.node, c) == adjusted
                    }) {
                        break;
                    }
                    chain.push((c, adjusted, in_shadow_tree));
                    if c == Document::ROOT {
                        reaches_document = true;
                    }
                    cur = event_parent(doc, c, composed, target_root);
                    // Following a DOM parent stays in the same tree. A
                    // slot or shadow host can enter or leave a shadow tree.
                    if let Some(parent) = cur.filter(|&parent| has_shadow_trees && Some(parent) != doc.parent(c)) {
                        in_shadow_tree = doc.is_shadow_root(doc.tree_root(parent));
                    }
                    if chain.len() > 100_000 {
                        break;
                    }
                }
            });
            for (c, adjusted, in_shadow_tree) in chain {
                let r = NodeRef { doc: n.doc, node: c };
                let v = wrap(realm, r);
                let t = if adjusted == c { v.clone() } else { wrap(realm, NodeRef { doc: n.doc, node: adjusted }) };
                path.push(EventPathEntry { key: TargetKey::Node(r), invocation_target: v, adjusted_target: t, in_shadow_tree });
            }
            // DOM Document "get the parent": load has no parent, even in
            // capture and even when a synthetic load is marked bubbling.
            // Resource loads still reach their ancestors and Document; only
            // Window is excluded. A load targeted at Window keeps its path.
            if n.doc == 0 && reaches_document && event_type != "load" {
                let w = window_value(realm);
                let doc_target = path.last().map(|entry| entry.adjusted_target.clone()).unwrap_or(Value::Null);
                path.push(EventPathEntry {
                    key: TargetKey::Window, invocation_target: w, adjusted_target: doc_target, in_shadow_tree: false,
                });
            }
        }
    }
    path
}

/// Trusted UI events are composed (they cross shadow boundaries).
fn is_composed_ui_event(ty: &str) -> bool {
    matches!(
        ty,
        "click" | "auxclick" | "contextmenu" | "dblclick" | "mousedown" | "mouseup" | "mousemove" | "mouseover" | "mouseout" | "wheel"
            | "pointerdown" | "pointerup" | "pointermove" | "pointerover" | "pointerout" | "pointercancel" | "gotpointercapture" | "lostpointercapture"
            | "keydown" | "keyup" | "keypress" | "input" | "beforeinput" | "focus" | "blur" | "focusin" | "focusout"
            | "touchstart" | "touchend" | "touchmove" | "touchcancel" | "compositionstart" | "compositionupdate" | "compositionend" | "select" | "selectionchange"
            | "dragstart" | "drag" | "dragend" | "dragenter" | "dragleave" | "dragover" | "drop" | "copy" | "cut" | "paste"
    )
}

pub(crate) fn window_value(realm: &mut Realm) -> Value {
    let _ = realm;
    Value::Object(state().borrow().window)
}

/// Dispatch a freshly created event of `event_type` to `key`.
pub(crate) fn dispatch(realm: &mut Realm, key: TargetKey, event_type: &str, init: EventInit, trusted: bool) -> DispatchResult {
    // Skip entirely when nobody listens (cheap path for hover/move events).
    if !any_listener_on_path(realm, key, event_type) {
        return DispatchResult { default_prevented: false, handled: false, default_action: default_action_for(realm, key, event_type) };
    }
    let class = match key {
        TargetKey::Node(node) if event_type == "load" && with_doc(node.doc, |doc| {
            doc.element(node.node).is_some_and(|element| {
                element.ns == rabbithole_dom::Namespace::Html && element.tag == "iframe"
            })
        }) => "Event",
        _ => event_class_for(event_type, &init),
    };
    let eid = create_event(realm, class, event_type, &init, trusted);
    if trusted && class == "FocusEvent"
        && (matches!(key, TargetKey::Node(_)) || matches!(&init.detail, Some(EventDetail::Focus { .. })))
    {
        let _event_root = realm.root_object(eid);
        // Keep the creating Window reachable with the event. The getter
        // exposes its WindowProxy when a listener belongs to another realm.
        let slot = state().borrow().focus_event_view;
        let view = window_value(realm);
        realm.define_property(eid, PropertyKey::Symbol(slot), view, 0);
        realm.host_data_mut::<EventData>(eid).expect("focus event data").focus_view_slot = Some(slot);
    }
    set_mouse_offset(realm, key, eid, event_type, &init);
    if trusted && is_composed_ui_event(event_type) {
        if let Some(d) = realm.host_data_mut::<EventData>(eid) {
            d.composed = true;
        }
    }
    dispatch_object(realm, key, eid, None)
}

/// `offsetX`/`offsetY` of a mouse event: the pointer relative to the
/// target's padding edge.
fn set_mouse_offset(realm: &mut Realm, key: TargetKey, eid: ObjectId, event_type: &str, init: &EventInit) {
    let (x, y) = match &init.detail {
        Some(EventDetail::Mouse { x, y, .. }) | Some(EventDetail::MouseClick { x, y, .. }) | Some(EventDetail::Wheel { x, y, .. }) => (x, y),
        Some(EventDetail::Pointer(p)) => (&p.x, &p.y),
        _ => return,
    };
    let TargetKey::Node(n) = key else { return };
    if n.doc != 0 {
        return;
    }
    let geo = with_env(|env| env.mouse_offset(n.node, *x, *y));
    if let Some((mut ox, mut oy)) = geo {
        if event_type == "click" && with_doc(n.doc, |doc| doc.is_image_submit_button(n.node)) {
            (ox, oy) = (ox.trunc(), oy.trunc());
        }
        realm.define_property(eid, "offsetX", Value::Number(ox as f64), ACC);
        realm.define_property(eid, "offsetY", Value::Number(oy as f64), ACC);
    }
}

fn event_class_for(ty: &str, init: &EventInit) -> &'static str {
    match &init.detail {
        Some(EventDetail::Mouse { .. }) | Some(EventDetail::MouseClick { .. }) => {
            if ty.starts_with("pointer") || matches!(ty, "click" | "auxclick" | "contextmenu" | "gotpointercapture" | "lostpointercapture") {
                "PointerEvent"
            } else if ty == "wheel" {
                "WheelEvent"
            } else {
                "MouseEvent"
            }
        }
        Some(EventDetail::Pointer(_)) => "PointerEvent",
        Some(EventDetail::ContentVisibility { .. }) => "ContentVisibilityAutoStateChangeEvent",
        Some(EventDetail::Snap { .. }) => "SnapEvent",
        Some(EventDetail::Touch(_)) => "TouchEvent",
        Some(EventDetail::Wheel { .. }) => "WheelEvent",
        Some(EventDetail::Key { .. } | EventDetail::ImeKey { .. }) => "KeyboardEvent",
        Some(EventDetail::Composition { .. }) => "CompositionEvent",
        Some(EventDetail::Input { .. }) => "InputEvent",
        Some(EventDetail::Animation { transition: true, .. }) => "TransitionEvent",
        Some(EventDetail::Animation { transition: false, .. }) => "AnimationEvent",
        _ => match ty {
            "focus" | "blur" | "focusin" | "focusout" => "FocusEvent",
            "submit" => "SubmitEvent",
            "input" | "beforeinput" => "InputEvent",
            "scroll" | "resize" | "load" | "unload" | "abort" | "error" | "select" => "UIEvent",
            "popstate" => "PopStateEvent",
            "pageshow" | "pagehide" => "PageTransitionEvent",
            "hashchange" => "HashChangeEvent",
            "message" => "MessageEvent",
            _ => "Event",
        },
    }
}

/// Does any target on the path (or an inline handler) listen for `ty`?
fn any_listener_on_path(realm: &mut Realm, key: TargetKey, ty: &str) -> bool {
    let _ = realm;
    let st = state();
    let st = st.borrow();
    let has = |k: TargetKey| st.listener_counts.get(&(k, ty.to_string())).map(|c| *c > 0).unwrap_or(false);
    let handler_key = format!("__on_{ty}");
    match key {
        TargetKey::Window => {
            has(TargetKey::Window)
                || st.protos.get("__window").map(|w| realm.obj(*w).props.get(&PropertyKey::str(&handler_key)).map(|p| p.value.is_object()).unwrap_or(false)).unwrap_or(false)
                || with_doc_in_state(&st, 0, |doc| doc.body().map(|b| doc.attr(b, &format!("on{ty}")).is_some()).unwrap_or(false))
        }
        TargetKey::Object(o) => has(key) || realm.obj(o).props.get(&PropertyKey::str(&handler_key)).map(|p| p.value.is_object()).unwrap_or(false),
        TargetKey::Node(n) => {
            if has(TargetKey::Window) {
                return true;
            }
            let attr = format!("on{ty}");
            // Every node on the (composed, worst case) event path.
            let chain: Vec<NodeId> = with_doc_in_state(&st, n.doc, |doc| {
                let root = doc.tree_root(n.node);
                let mut v = Vec::new();
                let mut cur = Some(n.node);
                while let Some(c) = cur {
                    v.push(c);
                    cur = event_parent(doc, c, true, root);
                }
                v
            });
            let found = with_doc_in_state(&st, n.doc, |doc| chain.iter().any(|&c| has(TargetKey::Node(NodeRef { doc: n.doc, node: c })) || doc.attr(c, &attr).is_some()));
            if found {
                return true;
            }
            // IDL `onX` handlers stored on wrappers.
            for &c in &chain {
                if let Some(w) = st.wrappers.get(&NodeRef { doc: n.doc, node: c }).and_then(|id| realm.heap.try_get_cached(*id)) {
                    if w.props.get(&PropertyKey::str(&handler_key)).map(|p| p.value.is_object()).unwrap_or(false) {
                        return true;
                    }
                }
            }
            if let Some(w) = st.protos.get("__window") {
                if realm.obj(*w).props.get(&PropertyKey::str(&handler_key)).map(|p| p.value.is_object()).unwrap_or(false) {
                    return true;
                }
            }
            false
        }
    }
}

/// Default action the embedder should perform after an uncancelled event.
fn default_action_for(realm: &mut Realm, key: TargetKey, ty: &str) -> DefaultAction {
    let _ = realm;
    if ty != "click" {
        return DefaultAction::None;
    }
    let TargetKey::Node(n) = key else { return DefaultAction::None };
    if n.doc != 0 {
        return DefaultAction::None;
    }
    with_doc(0, |doc| {
        let root = doc.tree_root(n.node);
        let mut cur = Some(n.node);
        while let Some(c) = cur {
            if let Some(el) = doc.element(c) {
                match el.tag.as_str() {
                    "a" | "area" => {
                        if let Some(h) = el.attr("href") {
                            if let Some(u) = resolve_url(h) {
                                return DefaultAction::Navigate(u);
                            }
                        }
                        return DefaultAction::None;
                    }
                    "button" | "input" => {
                        let ty = el.attr("type").map(|t| t.to_ascii_lowercase()).unwrap_or_else(|| if el.tag == "button" { "submit".into() } else { "text".into() });
                        if ty == "submit" || ty == "image" {
                            if let Some(f) = doc.ancestor_or_self(c, |a| doc.is_element(a, "form")) {
                                return DefaultAction::SubmitForm(f, Some(c));
                            }
                        }
                        return DefaultAction::None;
                    }
                    "label" => {
                        return DefaultAction::None;
                    }
                    _ => {}
                }
            }
            cur = event_parent(doc, c, true, root);
        }
        DefaultAction::None
    })
}

/// The node an event's own `relatedTarget` names, if any.
fn related_target_of(realm: &mut Realm, eid: ObjectId) -> Option<NodeRef> {
    let p = rabbithole_js::PropertyKey::str("relatedTarget");
    let v = realm.obj(eid).props.get(&p).map(|p| p.value.clone())?;
    node_of(realm, &v)
}

/// Retarget node `a` against `b` (None: a non-node target): up through
/// shadow hosts until `a`'s root is not a shadow root or contains `b`.
fn retarget_ref(a: NodeRef, b: Option<NodeRef>) -> NodeRef {
    with_doc(a.doc, |doc| {
        let mut n = a.node;
        loop {
            let root = doc.tree_root(n);
            if !doc.is_shadow_root(root) || b.map(|b| b.doc == a.doc && doc.is_shadow_including_inclusive_ancestor(root, b.node)).unwrap_or(false) {
                return NodeRef { doc: a.doc, node: n };
            }
            match doc.shadow_host(root) {
                Some(h) => n = h,
                None => return NodeRef { doc: a.doc, node: n },
            }
        }
    })
}

/// Determine the outermost targets and whether they must be cleared while
/// the DOM still matches the dispatch path.
fn post_dispatch_targets(realm: &Realm, path: &[EventPathEntry], related: Option<NodeRef>) -> (bool, Option<NodeRef>) {
    let last_target = path.last().and_then(|entry| node_of(realm, &entry.adjusted_target));
    let rel = related.map(|r| retarget_ref(r, last_target));
    let in_shadow = |n: NodeRef| with_doc(n.doc, |doc| doc.is_shadow_root(doc.tree_root(n.node)));
    let clear = last_target.map(in_shadow).unwrap_or(false) || rel.map(in_shadow).unwrap_or(false);
    (clear, rel)
}

fn finish_dispatch_targets(realm: &mut Realm, eid: ObjectId, clear: bool, related: Option<NodeRef>) {
    if clear {
        if let Some(d) = realm.host_data_mut::<EventData>(eid) {
            d.target = Value::Null;
        }
        if related.is_some() {
            realm.define_property(eid, "relatedTarget", Value::Null, ACC);
        }
    } else if let Some(r) = related {
        let v = wrap(realm, r);
        realm.define_property(eid, "relatedTarget", v, ACC);
    }
}

/// Dispatch an existing Event object.
pub(crate) fn dispatch_object(realm: &mut Realm, key: TargetKey, eid: ObjectId, target_override: Option<Value>) -> DispatchResult {
    dispatch_with_parents(realm, key, eid, target_override, &[], false)
}

fn dispatch_with_parents(realm: &mut Realm, key: TargetKey, eid: ObjectId, target_override: Option<Value>, parents: &[ObjectId], checkpoint: bool) -> DispatchResult {
    let _event_root = realm.root_object(eid);
    let (composed, ty, source) = {
        let d = realm.host_data::<EventData>(eid).expect("event data");
        (d.composed, d.ty.clone(), d.sourced.as_deref().and_then(|data| data.source))
    };
    let related = related_target_of(realm, eid);
    let mut path = build_path(realm, key, composed, &ty, related, source);
    if let TargetKey::Object(target) = key {
        path.extend(parents.iter().map(|&parent| EventPathEntry {
            key: TargetKey::Object(parent), invocation_target: Value::Object(parent),
            adjusted_target: Value::Object(target), in_shadow_tree: false,
        }));
    }
    if let Some(t) = target_override {
        // dispatchEvent on a non-node target object (keep its identity).
        if !matches!(key, TargetKey::Node(_)) {
            for p in path.iter_mut() {
                p.adjusted_target = t.clone();
            }
        }
    }
    let finish_targets = related.is_some() || matches!(key, TargetKey::Node(_));
    let (clear_targets, final_related) = if finish_targets {
        post_dispatch_targets(realm, &path, related)
    } else {
        (false, None)
    };
    // The event may have been marked already: what it is about to refer to
    // (all of it in the path) is marked here.
    for entry in &path {
        realm.heap.shade_value(&entry.invocation_target);
        realm.heap.shade_value(&entry.adjusted_target);
    }
    let target_value = path.first().map(|entry| entry.adjusted_target.clone()).unwrap_or(Value::Null);
    let bubbles = {
        let d = realm.host_data_mut::<EventData>(eid).expect("event data");
        d.dispatching = true;
        d.target = target_value.clone();
        d.path = path.iter().map(|entry| entry.invocation_target.clone()).collect();
        d.bubbles
    };
    let default_action = default_action_for(realm, key, &ty);
    // The path's targets are only held by this Rust frame between the calls
    // into script: keep them alive across the GCs that these trigger.
    let _path_roots: Vec<rabbithole_js::Root> = path.iter().flat_map(|entry| {
        [realm.root(entry.invocation_target.clone()), realm.root(entry.adjusted_target.clone())]
    }).collect();
    // Synthetic clicks: the activation target and its legacy
    // pre-activation behavior (checkboxes / radios change first).
    let synthetic_click = is_synthetic_click(realm, eid);
    let activation = if synthetic_click { pre_activation(&path, bubbles) } else { None };
    let mut handled = false;

    // An entry whose shadow-adjusted target is itself is "at target"
    // (the target, or a shadow host the event was retargeted to).
    let at_target = |entry: &EventPathEntry| match (entry.invocation_target.v(), entry.adjusted_target.v()) {
        (V::Object(a), V::Object(b)) => a == b,
        _ => false,
    };
    // relatedTarget (MouseEvent, FocusEvent, ...): retargeted against each
    // current target; a dispatch whose target is its own retargeted
    // relatedTarget (and not the relatedTarget itself) runs no listeners.
    let target_node = match key {
        TargetKey::Node(n) => Some(n),
        _ => None,
    };
    let skip = match (related, target_node) {
        (Some(r), Some(t)) => retarget_ref(r, Some(t)) == t && t != r,
        _ => false,
    };
    if skip {
        let d = realm.host_data_mut::<EventData>(eid).expect("event data");
        d.dispatching = false;
        d.phase = 0;
        d.current_target = Value::Null;
        d.propagation_stopped = false;
        d.immediate_stopped = false;
        d.path.clear();
        let prevented = d.default_prevented;
        finish_dispatch_targets(realm, eid, clear_targets, final_related);
        return DispatchResult { default_prevented: prevented, handled: false, default_action: DefaultAction::None };
    }
    let set_related = |realm: &mut Realm, k: &TargetKey| {
        if let Some(r) = related {
            let against = match k {
                TargetKey::Node(n) => Some(*n),
                TargetKey::Window => Some(NodeRef { doc: r.doc, node: Document::ROOT }),
                _ => None,
            };
            let v = wrap(realm, retarget_ref(r, against));
            realm.define_property(eid, "relatedTarget", v, ACC);
        }
    };
    // Capture phase: window → … → target.
    for (i, entry) in path.iter().enumerate().rev() {
        if stopped(realm, eid) {
            break;
        }
        let EventPathEntry { key, invocation_target, adjusted_target, .. } = entry;
        set_related(realm, key);
        let phase = if at_target(entry) { 2 } else { 1 };
        if i != 0 && phase == 1 {
            set_phase_target(realm, eid, 1, invocation_target.clone(), adjusted_target.clone());
            handled |= invoke_listeners(realm, entry, eid, &ty, true, checkpoint);
        } else if phase == 2 {
            set_phase_target(realm, eid, 2, invocation_target.clone(), adjusted_target.clone());
            handled |= invoke_listeners(realm, entry, eid, &ty, true, checkpoint);
        }
    }
    // Target / bubble phase: target → … → window.
    for (i, entry) in path.iter().enumerate() {
        if stopped(realm, eid) {
            break;
        }
        let EventPathEntry { key, invocation_target, adjusted_target, .. } = entry;
        set_related(realm, key);
        let is_target = i == 0 || at_target(entry);
        if is_target {
            set_phase_target(realm, eid, 2, invocation_target.clone(), adjusted_target.clone());
            handled |= invoke_listeners(realm, entry, eid, &ty, false, checkpoint);
        } else if bubbles {
            set_phase_target(realm, eid, 3, invocation_target.clone(), adjusted_target.clone());
            handled |= invoke_listeners(realm, entry, eid, &ty, false, checkpoint);
        }
    }
    let d = realm.host_data_mut::<EventData>(eid).expect("event data");
    d.dispatching = false;
    d.phase = 0;
    d.current_target = Value::Null;
    // The stop propagation flags are per dispatch.
    d.propagation_stopped = false;
    d.immediate_stopped = false;
    // The target stays the one seen from the outermost tree.
    if let Some(entry) = path.last() {
        d.target = entry.adjusted_target.clone();
    }
    d.path.clear();
    let default_prevented = d.default_prevented;
    if d.has_input_ranges { let _ = input_ranges(realm, eid, &[]); }
    finish_dispatch_targets(realm, eid, clear_targets, final_related);
    let activation = if synthetic_click && !default_prevented { link_after_click(&path, bubbles, activation) } else { activation };
    if let Some(pre) = activation {
        let target = match key {
            TargetKey::Node(n) => Some(n),
            _ => None,
        };
        post_activation(realm, pre, default_prevented, target);
        return DispatchResult { default_prevented, handled, default_action: DefaultAction::None };
    }
    DispatchResult { default_prevented, handled, default_action: if default_prevented { DefaultAction::None } else { default_action } }
}

/// IndexedDB events propagate along the request, transaction and connection.
pub(crate) fn dispatch_idb_event(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let (Some(target), Some(event)) = (arg(args, 0).as_object(), arg(args, 1).as_object()) else {
        return Err(realm.throw_type_error("Expected a request or transaction and an event"));
    };
    let Some(data) = realm.host_data_mut::<EventData>(event) else {
        return Err(realm.throw_type_error("Expected an event"));
    };
    if data.dispatching || !data.initialized {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", "Cannot dispatch an uninitialized or already dispatching event"));
    }
    data.is_trusted = true;
    let parents: Vec<_> = args.iter().skip(2).take(2).filter_map(Value::as_object).collect();
    let result = dispatch_with_parents(realm, TargetKey::Object(target), event, None, &parents, true);
    Ok(Value::Bool(!result.default_prevented))
}

/// `__rhNative.trustEvent(event)` marks an event the platform itself fires
/// (a MessagePort or BroadcastChannel message, a worker's error) as trusted
/// and returns it.
pub(crate) fn trust_event(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(event) = arg(args, 0).as_object() else {
        return Err(realm.throw_type_error("Expected an event"));
    };
    let Some(data) = realm.host_data_mut::<EventData>(event) else {
        return Err(realm.throw_type_error("Expected an event"));
    };
    data.is_trusted = true;
    Ok(arg(args, 0))
}

fn stopped(realm: &Realm, eid: ObjectId) -> bool {
    realm.host_data::<EventData>(eid).map(|d| d.propagation_stopped).unwrap_or(true)
}

fn immediate_stopped(realm: &Realm, eid: ObjectId) -> bool {
    realm.host_data::<EventData>(eid).map(|d| d.immediate_stopped).unwrap_or(true)
}

fn set_phase_target(realm: &mut Realm, eid: ObjectId, phase: u8, current: Value, target: Value) {
    if let Some(d) = realm.host_data_mut::<EventData>(eid) {
        d.phase = phase;
        d.current_target = current;
        d.target = target;
    }
}

/// The event that `window.event` of a state names, until dropped (also by a panic).
struct CurrentEvent {
    state: Rc<RefCell<HostState>>,
    outer: usize,
}

impl CurrentEvent {
    fn enter(state: Rc<RefCell<HostState>>, event: ObjectId) -> CurrentEvent {
        let outer = state.borrow().event_stack.len();
        state.borrow_mut().event_stack.push(event);
        CurrentEvent { state, outer }
    }
}

impl Drop for CurrentEvent {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.event_stack.truncate(self.outer);
        }
    }
}

/// A shadow-tree listener leaves any surrounding current event in place.
/// Use the path's flag even if an earlier listener reparented this node.
pub(crate) fn with_window_event<R>(realm: &mut Realm, owner: u16, eid: ObjectId, in_shadow_tree: bool, callback: impl FnOnce(&mut Realm) -> R) -> R {
    if in_shadow_tree {
        return callback(realm);
    }
    let state = if owner == realm.current_realm {
        state()
    } else {
        crate::agent::table(realm).and_then(|table| table.entries.get(owner as usize))
            .and_then(Option::as_ref).map(|entry| entry.state.clone()).unwrap_or_else(state)
    };
    let _current = CurrentEvent::enter(state, eid);
    callback(realm)
}

fn call_event_function(realm: &mut Realm, entry: &EventPathEntry, function: Value, arguments: &[Value]) -> JsResult<Value> {
    let current = entry.invocation_target.clone();
    if entry.key == TargetKey::Window && crate::agent::multi_realm(realm) {
        let id = function.as_object().expect("callable event callback");
        let observer = realm.function_realm(id).unwrap_or(realm.current_realm);
        if observer != realm.current_realm {
            // A once listener may already have been removed before resolving
            // the WindowProxy, which can run JavaScript.
            let _callback_root = realm.root_object(id);
            let current = crate::frames::expose_window(realm, current, Some(observer))?;
            return realm.call(function, current, arguments);
        }
    }
    realm.call(function, current, arguments)
}

fn listener_target_fully_active(realm: &Realm, entry: &EventPathEntry) -> bool {
    match entry.key {
        TargetKey::Node(_) => crate::agent::node_document_fully_active(realm, &entry.invocation_target),
        _ => crate::agent::realm_fully_active(realm, realm.current_realm),
    }
}

fn listener_realm(realm: &mut Realm, callback: &Value, shared: bool) -> Option<u16> {
    if !shared { return Some(realm.current_realm); }
    let owner = callback.as_object().map_or(realm.current_realm, |object| crate::agent::object_realm(realm, object));
    crate::agent::realm_fully_active(realm, owner).then_some(owner)
}

fn run_inline_handler(realm: &mut Realm, entry: &EventPathEntry, eid: ObjectId, ty: &str, checkpoint: bool) -> bool {
    let key = entry.key;
    let current = &entry.invocation_target;
    let ev = Value::Object(eid);
    let Some(h) = inline_handler(realm, key, current, ty) else { return false };
    let Some(owner) = listener_realm(realm, &h, crate::agent::multi_realm(realm)) else { return false };
    // Each listener of a top-level dispatch is a watchdog task of its own.
    realm.begin_task();
    // Window and worker globals use the five-argument onerror callback
    // for ErrorEvent. Other event targets use the ordinary event handler.
    let fields = if key == TargetKey::Window && ty == "error" {
        error_event_arguments(realm, eid).map(<[Value]>::to_vec)
    } else {
        None
    };
    let special_error = fields.is_some();
    with_window_event(realm, owner, eid, entry.in_shadow_tree, |realm| {
        match call_event_function(realm, entry, h, fields.as_deref().unwrap_or(&[ev])) {
            Ok(v) => {
                if matches!(v.v(), V::Bool(cancel) if cancel == special_error) && ty != "mouseover" {
                    if let Some(d) = realm.host_data_mut::<EventData>(eid) {
                        if d.cancelable && !d.in_passive {
                            d.default_prevented = true;
                        }
                    }
                }
            }
            Err(e) => {
                LISTENER_THREW.with(|c| c.set(true));
                report_error(realm, &e, &format!("on{ty} handler"))
            }
        }
        if checkpoint { run_listener_checkpoint(realm); }
    });
    true
}

/// [`run_inline_handler`]; with `yields`, one that cannot cancel the event.
fn run_handler(realm: &mut Realm, entry: &EventPathEntry, eid: ObjectId, ty: &str, checkpoint: bool, yields: bool) -> bool {
    if yields {
        if let Some(d) = realm.host_data_mut::<EventData>(eid) { d.in_passive = true; }
    }
    let ran = run_inline_handler(realm, entry, eid, ty, checkpoint);
    if yields {
        if let Some(d) = realm.host_data_mut::<EventData>(eid) { d.in_passive = false; }
    }
    ran
}

/// Run the listeners of one target for the event type in the given phase.
/// Returns whether any ran.
fn invoke_listeners(realm: &mut Realm, entry: &EventPathEntry, eid: ObjectId, ty: &str, capture: bool, checkpoint: bool) -> bool {
    // (A native function can change children and then tell of it.)
    crate::child_lists::follow(realm);
    let key = entry.key;
    let mut ran = false;
    let ev = Value::Object(eid);
    let (snapshot, yields, owned): (Vec<Listener>, bool, bool) = {
        let st = state();
        let st = st.borrow();
        let listeners = match st.listeners.get(&key) {
            Some(list) => list.iter().filter(|l| l.ty == ty && l.capture == capture).cloned().collect(),
            None => Vec::new(),
        };
        let owned = st.touch_owned && ty.starts_with("touch");
        (listeners, !owned && st.yields(key, ty), owned)
    };
    // A previous listener can move the current target to another document.
    // Resolve its owner each time while keeping the original listener list.
    let shared = (!snapshot.is_empty() || !capture) && crate::agent::multi_realm(realm);
    // Content-attribute handlers (`onclick="..."`) come first when no IDL
    // handler marker has been registered yet.
    if !capture && !snapshot.iter().any(|l| l.is_handler)
        && (!shared || listener_target_fully_active(realm, entry))
    {
        ran |= run_handler(realm, entry, eid, ty, checkpoint, yields);
    }
    for l in snapshot {
        if l.removed.get() {
            continue;
        }
        if immediate_stopped(realm, eid) {
            break;
        }
        if shared && !listener_target_fully_active(realm, entry) {
            continue;
        }
        if l.is_handler {
            ran |= run_handler(realm, entry, eid, ty, checkpoint, yields);
            continue;
        }
        let Some(owner) = listener_realm(realm, &l.callback, shared) else { continue };
        if l.once {
            remove_listener(realm, key, ty, &l.callback, l.capture, None);
        }
        ran = true;
        let cb = l.callback.clone();
        if l.passive || l.demoted && !owned {
            if let Some(d) = realm.host_data_mut::<EventData>(eid) {
                d.in_passive = true;
            }
        }
        realm.begin_task();
        with_window_event(realm, owner, eid, entry.in_shadow_tree, |realm| {
            let r = if realm.is_callable(&cb) {
                call_event_function(realm, entry, cb, &[ev.clone()])
            } else {
                // (A `once` listener has left the list already.)
                let _callback_root = realm.root(cb.clone());
                match realm.get_str(cb.clone(), "handleEvent") {
                    Ok(h) if realm.is_callable(&h) => realm.call(h, cb, &[ev.clone()]),
                    Ok(_) => Err(realm.throw_type_error("The listener's handleEvent is not callable.")),
                    Err(e) => Err(e),
                }
            };
            if let Some(d) = realm.host_data_mut::<EventData>(eid) {
                d.in_passive = false;
            }
            if let Err(e) = r {
                LISTENER_THREW.with(|c| c.set(true));
                report_error(realm, &e, &format!("{ty} listener"));
            }
            if checkpoint { run_listener_checkpoint(realm); }
        });
    }
    ran
}

fn run_listener_checkpoint(realm: &mut Realm) {
    realm.begin_task();
    realm.run_jobs();
}

/// A `<body>` / `<frameset>` event handler content attribute of a Window-
/// reflecting handler changed: it replaces the window's handler set from
/// script (the last one set wins).
pub(crate) fn body_handler_attribute_changed(realm: &mut Realm, n: NodeRef, ty: &str) {
    if n.doc != 0 || !matches!(ty, "load" | "unload" | "beforeunload" | "resize" | "scroll" | "hashchange" | "popstate" | "message" | "pageshow" | "pagehide" | "storage" | "online" | "offline" | "focus" | "blur" | "error" | "afterprint" | "beforeprint" | "languagechange" | "messageerror" | "rejectionhandled" | "unhandledrejection") {
        return;
    }
    let is_body = with_doc(0, |doc| doc.body() == Some(n.node) && matches!(doc.tag(n.node), Some("body" | "frameset")));
    if !is_body {
        return;
    }
    let global = realm.global();
    crate::host::set_hidden(realm, global, &format!("__on_{ty}"), Value::Undefined);
}

/// The `onX` handler of a target: IDL property, else compiled attribute.
fn inline_handler(realm: &mut Realm, key: TargetKey, current: &Value, ty: &str) -> Option<Value> {
    let hidden = format!("__on_{ty}");
    if let V::Object(o) = current.v() {
        let v = get_hidden(realm, o, &hidden);
        if realm.is_callable(&v) {
            return Some(v);
        }
        if !v.is_undefined() {
            return None; // explicitly set to null
        }
    }
    // The window's onerror takes five arguments (OnErrorEventHandler).
    let window_error = key == TargetKey::Window && ty == "error";
    // `<body onload=...>` & co. are the window's handlers (HTML: "Window-
    // reflecting body element event handler set").
    let reflects_window = key == TargetKey::Window;
    let key = match key {
        TargetKey::Window
            if matches!(
                ty,
                "load" | "unload" | "beforeunload" | "resize" | "scroll" | "hashchange" | "popstate" | "message" | "pageshow" | "pagehide" | "storage" | "online" | "offline" | "focus" | "blur"
                    | "error" | "afterprint" | "beforeprint" | "languagechange" | "messageerror" | "rejectionhandled" | "unhandledrejection"
            ) =>
        {
            let body = with_doc(0, |doc| doc.body())?;
            TargetKey::Node(NodeRef { doc: 0, node: body })
        }
        k => k,
    };
    let TargetKey::Node(n) = key else { return None };
    // Documents without a browsing context (DOMParser, createHTMLDocument,
    // ...) have scripting disabled: their handlers are never compiled.
    if n.doc != 0 && crate::host::frame_id_of(n.doc).is_none() {
        return None;
    }
    if n.doc == 0 && crate::env::with_env(|env| env.author_scripts_disabled()) {
        return None;
    }
    let attr = format!("on{ty}");
    let body = with_doc(n.doc, |doc| doc.attr(n.node, &attr).map(|s| s.to_string()))?;
    let cached = state().borrow().inline_handlers.get(&(n, ty.to_string())).cloned();
    if let Some(c) = cached {
        // Null: deactivated by document.open until the attribute changes.
        return (!c.is_null()).then_some(c);
    }
    if crate::csp::blocks_inline_handler(realm, n, &attr, &body) {
        // Blocked handlers stay uncompiled (and unreported again) until
        // the attribute changes.
        set_inline_handler(realm, n, ty, Some(Value::Null));
        return None;
    }
    let compiled = if reflects_window {
        let params = if window_error { "event, source, lineno, colno, error" } else { "event" };
        realm.eval(&format!("(function({params}) {{\n{body}\n}})"), "inline-handler")
    } else {
        // The scope of an element's handler: the document, the element's
        // form and the element (HTML §8.1.8.1, "getting the current value of
        // the event handler"), so `onload="media = 'all'"` is the element's.
        // (`arguments`: no name of ours is left for the handler to see.)
        let element = wrap(realm, n);
        let custom = element.as_object().is_some_and(|o| crate::shadow::instance_is_form_associated(realm, o));
        let form = with_doc(n.doc, |doc| {
            (custom || doc.is_listed_form_control(n.node) || doc.is_element(n.node, "img")).then(|| doc.reflected_form_owner(n.node)).flatten()
        });
        let mut scopes = vec![wrap(realm, NodeRef { doc: n.doc, node: Document::ROOT })];
        scopes.extend(form.map(|node| wrap(realm, NodeRef { doc: n.doc, node })));
        scopes.push(element);
        let with: String = (0..scopes.len()).map(|i| format!("with(arguments[{i}])")).collect();
        realm.eval(&format!("(function(){{{with}return function(event) {{\n{body}\n}}}})"), "inline-handler").and_then(|make| realm.call(make, Value::Undefined, &scopes))
    };
    match compiled {
        Ok(f) => {
            set_inline_handler(realm, n, ty, Some(f.clone()));
            Some(f)
        }
        Err(e) => {
            report_error(realm, &e, &attr);
            None
        }
    }
}

// ---------------------------------------------------- onX IDL attributes

struct HandlerSpec {
    ty: &'static str,
    /// The hidden property holding the handler (`__on_<type>`), built once.
    key: PropertyKey,
    /// The object the accessor is defined on (an interface prototype or
    /// the global): receivers must inherit from it.
    holder: ObjectId,
}

/// WebIDL's receiver check for the event handler accessors: the window,
/// a node or another object inheriting from the accessor's holder; never
/// an interface prototype object itself (None: no receiver, a no-op).
fn handler_receiver(realm: &mut Realm, spec: &HandlerSpec, this: &Value) -> JsResult<Option<ObjectId>> {
    let o = match this.v() {
        V::Object(o) => o,
        V::Undefined | V::Null => return Ok(None),
        _ => return realm.type_error("Illegal invocation"),
    };
    // (WindowProxy objects of other windows forward to their global.)
    // (Nodes first: the common receivers, checked without a map lookup.)
    if node_of(realm, this).is_some() || o == realm.global() || Some(o) == state().borrow().protos.get("__window").copied() || realm.obj(o).class_name() == Some("Proxy") {
        return Ok(Some(o));
    }
    let mut p = realm.obj(o).proto;
    let mut inherits = false;
    for _ in 0..64 {
        match p {
            Some(x) if x == spec.holder => {
                inherits = true;
                break;
            }
            Some(x) => p = realm.obj(x).proto,
            None => break,
        }
    }
    let is_prototype = realm.obj(o).props.get(&PropertyKey::str("constructor")).is_some();
    if !inherits || is_prototype {
        return realm.type_error("Illegal invocation");
    }
    Ok(Some(o))
}

fn handler_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let spec = native_data::<HandlerSpec>(realm).expect("handler spec");
    let Some(o) = handler_receiver(realm, &spec, &this)? else { return Ok(Value::Null) };
    let v = realm.obj(o).props.get(&spec.key).map(|p| p.value.clone()).unwrap_or(Value::Undefined);
    if !v.is_undefined() {
        return Ok(v);
    }
    // Fall back to the compiled content attribute.
    if let Some(n) = node_of(realm, &this) {
        if let Some(f) = inline_handler(realm, TargetKey::Node(n), &this, spec.ty) {
            return Ok(f);
        }
    }
    Ok(Value::Null)
}

fn handler_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let spec = native_data::<HandlerSpec>(realm).expect("handler spec");
    let Some(o) = handler_receiver(realm, &spec, &this)? else { return Ok(Value::Undefined) };
    let v = arg(args, 0);
    let v = if realm.is_callable(&v) { v } else { Value::Null };
    if spec.ty == "slotchange" && v.is_object() {
        crate::shadow::note_slotchange_listener();
    }
    realm.define_property(o, spec.key.clone(), v.clone(), rabbithole_js::HIDDEN);
    if v.is_object() {
        if let Some(key) = target_key(realm, &this) {
            if let TargetKey::Object(o) = key { realm.set_host_keyed(o); }
            let st = state();
            let mut st = st.borrow_mut();
            if !st.listeners.get(&key).is_some_and(|list| list.iter().any(|l| l.is_handler && l.ty == spec.ty)) {
                st.push_listener(key, Listener { ty: spec.ty.to_string(), callback: Value::Null, capture: false, once: false, passive: false, demoted: false, signal: None, removed: Rc::new(std::cell::Cell::new(false)), is_handler: true, builtin: false });
            }
        }
    }
    // Remove a content attribute so it doesn't run twice.
    if let Some(n) = node_of(realm, &this) {
        let attr = format!("on{}", spec.ty);
        if crate::element::get_attribute(n, &attr).is_some() {
            with_doc(n.doc, |doc| doc.set_attr(n.node, &attr, None));
            set_inline_handler(realm, n, spec.ty, None);
        }
    }
    Ok(Value::Undefined)
}

/// Define `onclick`-style accessors on `obj`.
pub(crate) fn install_handler_props(realm: &mut Realm, obj: ObjectId, names: &[&'static str]) {
    for ty in names {
        let data: Rc<dyn std::any::Any> = Rc::new(HandlerSpec { ty, key: PropertyKey::str(&format!("__on_{ty}")), holder: obj });
        let g = realm.new_native_function_full(&format!("get on{ty}"), 0, handler_get, Some(data.clone()), vec![], false);
        let s = realm.new_native_function_full(&format!("set on{ty}"), 1, handler_set, Some(data), vec![], false);
        realm.define_accessor_values(obj, format!("on{ty}").as_str(), Some(Value::Object(g)), Some(Value::Object(s)), ACC);
    }
}

// ------------------------------------------------------------ installation

pub(crate) fn install(realm: &mut Realm) {
    rabbithole_js::heap::set_host_trace_hook(crate::host::trace_host_data);
    let et = define_class(realm, "EventTarget", None, et_ctor);
    realm.define_method(et, "addEventListener", 2, et_add_event_listener);
    realm.define_method(et, "removeEventListener", 2, et_remove_event_listener);
    realm.define_method(et, "dispatchEvent", 1, et_dispatch_event);
    // Listeners may run whole applications (a framework's scheduler posts
    // its work loop through a MessageChannel): the dispatch roots the
    // event and its path (as for events the host dispatches), so the
    // collector may run inside it.
    realm.mark_gc_safe(et, "dispatchEvent");

    let ev = define_class(realm, "Event", None, event_ctor);
    let acc = |realm: &mut Realm, name: &str, g: rabbithole_js::NativeFn| realm.define_accessor(ev, name, Some(g), None, ACC);
    acc(realm, "type", ev_type);
    acc(realm, "bubbles", ev_bubbles);
    acc(realm, "cancelable", ev_cancelable);
    acc(realm, "composed", ev_composed);
    acc(realm, "defaultPrevented", ev_default_prevented);
    acc(realm, "target", ev_target);
    acc(realm, "srcElement", ev_target);
    acc(realm, "currentTarget", ev_current_target);
    acc(realm, "isTrusted", ev_is_trusted);
    acc(realm, "timeStamp", ev_time_stamp);
    acc(realm, "eventPhase", ev_phase);
    realm.define_accessor(ev, "returnValue", Some(ev_return_value), Some(ev_return_value_set), ACC);
    realm.define_accessor(ev, "cancelBubble", Some(ev_cancel_bubble), Some(ev_cancel_bubble_set), ACC);
    realm.define_method(ev, "preventDefault", 0, ev_prevent_default);
    realm.define_method(ev, "stopPropagation", 0, ev_stop_propagation);
    realm.define_method(ev, "stopImmediatePropagation", 0, ev_stop_immediate);
    realm.define_method(ev, "composedPath", 0, ev_composed_path);
    realm.define_method(ev, "initEvent", 3, ev_init_event);
    for (k, v) in [("NONE", 0.0), ("CAPTURING_PHASE", 1.0), ("AT_TARGET", 2.0), ("BUBBLING_PHASE", 3.0)] {
        realm.define_property(ev, k, Value::Number(v), 0);
    }
    let ce = define_class(realm, "CustomEvent", Some("Event"), custom_event_ctor);
    realm.define_method(ce, "initCustomEvent", 4, ev_init_custom_event);
    realm.define_property(ce, "detail", Value::Null, HIDDEN);
    define_class(realm, "UIEvent", Some("Event"), ui_event_ctor);
    let me = define_class(realm, "MouseEvent", Some("UIEvent"), mouse_event_ctor);
    realm.define_method(me, "initMouseEvent", 15, ev_init_mouse_event);
    define_class(realm, "PointerEvent", Some("MouseEvent"), mouse_event_ctor);
    define_class(realm, "WheelEvent", Some("MouseEvent"), mouse_event_ctor);
    define_class(realm, "DragEvent", Some("MouseEvent"), mouse_event_ctor);
    define_class(realm, "KeyboardEvent", Some("UIEvent"), keyboard_event_ctor);
    let input = define_class(realm, "InputEvent", Some("UIEvent"), input_event_ctor);
    realm.define_accessor(input, "dataTransfer", Some(input_event_transfer), None, ACC);
    let focus_event = define_class(realm, "FocusEvent", Some("UIEvent"), focus_event_ctor);
    realm.define_accessor(focus_event, "view", Some(ev_focus_view), None, ACC);
    define_class(realm, "CompositionEvent", Some("UIEvent"), composition_event_ctor);
    define_class(realm, "TouchEvent", Some("UIEvent"), generic_sub_event_ctor);
    let error = define_class(realm, "ErrorEvent", Some("Event"), error_event_ctor);
    let ctor = realm.obj(error).props.get(&PropertyKey::str("constructor"))
        .and_then(|property| property.value.as_object()).expect("ErrorEvent constructor");
    realm.define_property(ctor, "length", Value::Number(1.0), CONFIGURABLE);
    for (index, name) in ERROR_EVENT_MEMBERS.into_iter().enumerate() {
        let getter = realm.new_native_function_full(&format!("get {name}"), 0, error_event_getter, Some(Rc::new(index)), vec![], false);
        realm.define_accessor_values(error, name, Some(Value::Object(getter)), None, ACC);
    }
    define_class(realm, "MessageEvent", Some("Event"), message_event_ctor);
    define_class(realm, "PopStateEvent", Some("Event"), popstate_event_ctor);
    define_class(realm, "HashChangeEvent", Some("Event"), hashchange_event_ctor);
    define_class(realm, "ProgressEvent", Some("Event"), progress_event_ctor);
    define_class(realm, "SubmitEvent", Some("Event"), generic_sub_event_ctor);
    define_class(realm, "TransitionEvent", Some("Event"), generic_sub_event_ctor);
    define_class(realm, "AnimationEvent", Some("Event"), generic_sub_event_ctor);
    define_class(realm, "BeforeUnloadEvent", Some("Event"), generic_sub_event_ctor);
    define_class(realm, "PageTransitionEvent", Some("Event"), generic_sub_event_ctor);
    define_class(realm, "StorageEvent", Some("Event"), generic_sub_event_ctor);
    define_class(realm, "ClipboardEvent", Some("Event"), generic_sub_event_ctor);
    define_class(realm, "PromiseRejectionEvent", Some("Event"), generic_sub_event_ctor);
    define_class(realm, "SecurityPolicyViolationEvent", Some("Event"), generic_sub_event_ctor);
    define_class(realm, "SnapEvent", Some("Event"), snap_event_ctor);
    let toggle = define_class(realm, "ToggleEvent", Some("Event"), toggle_event_ctor);
    realm.define_accessor(toggle, "oldState", Some(toggle_old_state), None, ACC);
    realm.define_accessor(toggle, "newState", Some(toggle_new_state), None, ACC);
    realm.define_accessor(toggle, "source", Some(toggle_source), None, ACC);
    let command = define_class(realm, "CommandEvent", Some("Event"), command_event_ctor);
    realm.define_accessor(command, "command", Some(command_event_command), None, ACC);
    realm.define_accessor(command, "source", Some(command_event_source), None, ACC);
    let _ = ALL;
}

// --------------------------------------------------- activation behavior

/// The activation behavior of an element (DOM "activation behavior"; HTML
/// defines it for links, form controls, labels and summaries).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Activation {
    Checkbox,
    Radio,
    Submit,
    Reset,
    Button,
    Link,
    Summary,
    Label,
}

/// The hyperlink target of a link element: `href`, or SVG's `xlink:href`.
fn link_href(doc: &Document, n: NodeId) -> Option<&str> {
    let svg = doc.element(n).is_some_and(|e| e.ns == rabbithole_dom::Namespace::Svg);
    doc.attr(n, "href").or_else(|| if svg { doc.attr(n, "xlink:href") } else { None })
}

fn activation_of(doc: &Document, n: NodeId) -> Option<Activation> {
    let e = doc.element(n)?;
    match e.ns {
        rabbithole_dom::Namespace::Html => {}
        // SVG <a> and MathML elements with href are links too.
        rabbithole_dom::Namespace::Svg if e.tag == "a" => return link_href(doc, n).map(|_| Activation::Link),
        rabbithole_dom::Namespace::MathMl => return e.attr("href").map(|_| Activation::Link),
        _ => return None,
    }
    let ty = || e.attr("type").map(|t| t.trim().to_ascii_lowercase()).unwrap_or_default();
    match e.tag.as_str() {
        "a" | "area" => e.attr("href").map(|_| Activation::Link),
        "input" => match ty().as_str() {
            "checkbox" => Some(Activation::Checkbox),
            "radio" => Some(Activation::Radio),
            "submit" | "image" => Some(Activation::Submit),
            "reset" => Some(Activation::Reset),
            "button" => Some(Activation::Button),
            _ => None,
        },
        "button" => Some(match ty().as_str() {
            "reset" => Activation::Reset,
            "button" => Activation::Button,
            _ => Activation::Submit,
        }),
        "label" => Some(Activation::Label),
        "summary" => {
            let p = doc.parent(n)?;
            let first = doc.child_elements(p).find(|&c| doc.element(c).map(|ce| ce.tag == "summary" && ce.ns == rabbithole_dom::Namespace::Html).unwrap_or(false));
            (doc.is_element(p, "details") && first == Some(n)).then_some(Activation::Summary)
        }
        _ => None,
    }
}

/// Interactive content (HTML §3.2.5.2.7) for the label activation rule.
fn is_interactive(doc: &Document, n: NodeId) -> bool {
    let Some(e) = doc.element(n) else { return false };
    if e.ns != rabbithole_dom::Namespace::Html {
        return false;
    }
    match e.tag.as_str() {
        "a" => e.attr("href").is_some(),
        "input" => !e.attr("type").map(|t| t.eq_ignore_ascii_case("hidden")).unwrap_or(false),
        "img" | "video" | "audio" => e.attr("usemap").is_some() || (e.tag != "img" && e.attr("controls").is_some()),
        "button" | "details" | "embed" | "iframe" | "label" | "select" | "textarea" => true,
        _ => false,
    }
}

/// State saved by the legacy-pre-activation behavior (restored by the
/// legacy-canceled-activation behavior).
struct PreActivation {
    node: NodeRef,
    kind: Activation,
    /// Checkedness before (checkbox), or the radios of the group that were
    /// checked (radio).
    was_checked: bool,
    was_indeterminate: bool,
    group_checked: Vec<NodeRef>,
}

rabbithole_tls::thread_local! {
    /// Elements whose `click()` is running ("click in progress flag").
    static CLICK_IN_PROGRESS: std::cell::RefCell<Vec<NodeRef>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Does event `eid` trigger activation behavior (a synthetic `click`
/// MouseEvent; trusted clicks are activated by the embedder)?
fn is_synthetic_click(realm: &mut Realm, eid: ObjectId) -> bool {
    let (ty, trusted) = match realm.host_data::<EventData>(eid) {
        Some(d) => (d.ty.clone(), d.is_trusted),
        None => return false,
    };
    if ty != "click" || trusted {
        return false;
    }
    let g = Value::Object(realm.global());
    let Ok(me) = realm.get_str(g, "MouseEvent") else { return false };
    realm.instance_of(Value::Object(eid), me).unwrap_or(false)
}

fn radio_group(n: NodeRef) -> Vec<NodeRef> {
    with_doc(n.doc, |doc| {
        let Some(name) = doc.attr(n.node, "name").filter(|s| !s.is_empty()).map(|s| s.to_string()) else { return Vec::new() };
        let form = doc.ancestor_or_self(n.node, |a| doc.is_element(a, "form"));
        let scope = form.unwrap_or_else(|| doc.tree_root(n.node));
        doc.descendants(scope)
            .filter(|&c| c != n.node && doc.is_element(c, "input") && doc.attr(c, "type").map(|t| t.eq_ignore_ascii_case("radio")).unwrap_or(false) && doc.attr(c, "name") == Some(name.as_str()))
            .filter(|&c| doc.ancestor_or_self(c, |a| doc.is_element(a, "form")) == form)
            .map(|node| NodeRef { doc: n.doc, node })
            .collect()
    })
}

/// Pick the activation target on `path` (target first) and run its
/// legacy-pre-activation behavior.
fn pre_activation(path: &[EventPathEntry], bubbles: bool) -> Option<PreActivation> {
    let mut found = None;
    for (i, entry) in path.iter().enumerate() {
        if i > 0 && !bubbles {
            break;
        }
        let TargetKey::Node(n) = entry.key else { continue };
        let kind = with_doc(n.doc, |doc| {
            // Disabled controls have no activation behavior.
            let disabled = doc.element(n.node).map(|e| matches!(e.tag.as_str(), "input" | "button") && e.attr("disabled").is_some()).unwrap_or(false);
            if disabled { None } else { activation_of(doc, n.node) }
        });
        if let Some(kind) = kind {
            found = Some((n, kind));
            break;
        }
    }
    let (node, kind) = found?;
    let mut pre = PreActivation { node, kind, was_checked: false, was_indeterminate: false, group_checked: Vec::new() };
    match kind {
        Activation::Checkbox => {
            pre.was_checked = with_doc(node.doc, |doc| doc.is_checked(node.node));
            crate::element::set_checkedness(node, Some(!pre.was_checked));
            pre.was_indeterminate = with_doc(node.doc, |doc| doc.attr(node.node, "data-rh-indeterminate").is_some());
            if pre.was_indeterminate {
                with_doc(node.doc, |doc| doc.set_state_attr(node.node, "data-rh-indeterminate", None));
            }
        }
        Activation::Radio => {
            pre.was_checked = with_doc(node.doc, |doc| doc.is_checked(node.node));
            let group = radio_group(node);
            pre.group_checked = group.iter().copied().filter(|g| with_doc(g.doc, |doc| doc.is_checked(g.node))).collect();
            for g in &group {
                crate::element::set_checkedness(*g, Some(false));
            }
            crate::element::set_checkedness(node, Some(true));
        }
        _ => {}
    }
    Some(pre)
}

/// The activation once the listeners have run: a link on the path that has an
/// address now, though it may have got it from a listener, unless another
/// element before it has the click.
fn link_after_click(path: &[EventPathEntry], bubbles: bool, before: Option<PreActivation>) -> Option<PreActivation> {
    for entry in path.iter().take(if bubbles { path.len() } else { 1 }) {
        let TargetKey::Node(node) = entry.key else { continue };
        if with_doc(node.doc, |doc| activation_of(doc, node.node)) == Some(Activation::Link) {
            return Some(PreActivation { node, kind: Activation::Link, was_checked: false, was_indeterminate: false, group_checked: Vec::new() });
        }
        if before.as_ref().is_some_and(|b| b.node == node && b.kind != Activation::Link) {
            break;
        }
    }
    before
}

pub(crate) fn popover_action(realm: &mut Realm, n: NodeRef, dismiss: bool, restore_focus: bool) -> bool {
    let callback = state().borrow().factories.get("popoverAction").cloned();
    let Some(callback) = callback else { return false };
    let target = wrap(realm, n);
    let result = call_logged(realm, &callback, Value::Undefined,
        &[target, Value::Bool(dismiss), Value::Bool(restore_focus)], "popover activation");
    realm.to_boolean(&result)
}

fn activate_popover_from_click(realm: &mut Realm, invoker: NodeRef, target: Option<NodeRef>) {
    let clicked = target.filter(|node| node.doc == invoker.doc).unwrap_or(invoker).node;
    if with_doc(invoker.doc, |doc| doc.popover_click_activates(invoker.node, clicked)) {
        popover_action(realm, invoker, false, true);
    }
}

/// Activate a command button after its click has been allowed. A resolved
/// command target takes precedence over the same button's popover target.
pub(crate) fn activate_button_command(realm: &mut Realm, source: NodeRef) -> bool {
    if source.doc != 0 && frame_id_of(source.doc).is_none() { return false; }
    let command = with_doc(source.doc, |doc| {
        if !doc.button_can_invoke_command(source.node) { return None; }
        let target = doc.button_command_target(source.node)?;
        let command = doc.button_command(source.node);
        let valid = match command {
            "toggle-popover" | "show-popover" | "hide-popover" => {
                doc.element(target).is_some_and(|el| el.ns == rabbithole_dom::Namespace::Html)
            }
            "show-modal" | "close" | "request-close" => doc.is_element(target, "dialog"),
            _ => command.starts_with("--"),
        };
        Some((target, valid.then(|| command.to_owned()), doc.weak_identity()))
    });
    let Some((target, command, document)) = command else { return false };
    let Some(command) = command else { return true };
    let target = NodeRef { doc: source.doc, node: target };
    let target_key = TargetKey::Node(target);
    if any_listener_on_path(realm, target_key, "command") {
        let event = create_event(realm, "CommandEvent", "command", &EventInit::simple(false, true), true);
        let data = realm.host_data_mut::<EventData>(event).unwrap();
        data.composed = true;
        data.sourced = Some(Box::new(SourcedEventData {
            kind: SourcedEventKind::Command(command.clone()), source: Some(source),
        }));
        if dispatch_object(realm, target_key, event, None).default_prevented { return true; }
    }
    if !with_doc(target.doc, |doc| document.is_for(doc) && doc.is_connected(target.node)) { return true; }
    match command.as_str() {
        "show-modal" | "close" | "request-close" => crate::element::activate_dialog_command(realm, target, source, &command),
        "show-popover" | "hide-popover" | "toggle-popover" => {
            let callback = state().borrow().factories.get("popoverCommand").cloned();
            if let Some(callback) = callback {
                let target = wrap(realm, target);
                let _root = realm.root(target.clone());
                let source = wrap(realm, source);
                call_logged(realm, &callback, Value::Undefined, &[target, source, Value::str(&command)], "popover command");
            }
        }
        _ => {}
    }
    true
}

/// The `target` of the first `<base>` element with one: the default
/// browsing context name of links and forms.
fn base_target(doc: &Document) -> Option<String> {
    doc.descendants(Document::ROOT).find(|&n| doc.is_element(n, "base") && doc.attr(n, "target").is_some()).and_then(|n| doc.attr(n, "target")).map(str::to_owned)
}

/// The `target` of link `n` (its own, or the `<base>` one) and whether its
/// `rel` asks for no opener and no referrer.
pub fn link_target(doc: &Document, n: NodeId) -> (Option<String>, bool, bool) {
    let rel = |token: &str| doc.attr(n, "rel").is_some_and(|rel| rel.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case(token)));
    let target = doc.attr(n, "target").map(str::to_owned).or_else(|| base_target(doc));
    let blank = target.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("_blank"));
    // A `_blank` link opens without an opener unless `rel=opener` asks for one.
    let noreferrer = rel("noreferrer");
    let noopener = noreferrer || rel("noopener") || (blank && !rel("opener"));
    (target, noopener, noreferrer)
}

/// The browsing context a link's `target` selects.
pub enum Navigable {
    Current,
    Frame(u64),
    /// A new one: `_blank`, a name nothing answers to, or no opener.
    New,
}

/// HTML "rules for choosing a navigable" for the document `env` hosts: what a
/// script's click and the user's both follow.
pub fn choose_navigable(env: &(impl crate::env::HostEnv + ?Sized), name: &str, noopener: bool) -> Navigable {
    let lower = name.to_ascii_lowercase();
    if name.is_empty() || lower == "_self" {
        return Navigable::Current;
    }
    if lower == "_parent" || lower == "_top" {
        let own = env.frame_id();
        let mut id = own;
        for _ in 0..32 {
            let Some(parent) = env.frame_parent(id) else { break };
            id = parent;
            if lower == "_parent" { break; }
        }
        return if id == own { Navigable::Current } else { Navigable::Frame(id) };
    }
    // (A name starting with `_` names no frame.)
    match (!noopener && !name.starts_with('_')).then(|| env.frame_named_target(name)).flatten() {
        Some(id) if id == env.frame_id() => Navigable::Current,
        Some(id) => Navigable::Frame(id),
        None => Navigable::New,
    }
}

/// Whether the sandbox of `env`'s document lets it navigate the browsing
/// context `target` (HTML "allowed by sandboxing to navigate"): the one check
/// for links, `window.open`, `Location` and forms.
pub fn allowed_by_sandboxing(env: &(impl crate::env::HostEnv + ?Sized), target: u64) -> bool {
    let source = env.frame_id();
    let ancestors = |from: u64| std::iter::successors(Some(from), |&id| env.frame_parent(id)).take(64);
    // Itself, or a descendant of it.
    if ancestors(target).any(|id| id == source) {
        return true;
    }
    if env.frame_parent(target).is_none() {
        if ancestors(source).any(|id| id == target) {
            let denied = if env.has_transient_activation() { crate::env::SANDBOX_NO_TOP_NAVIGATION } else { crate::env::SANDBOX_NO_TOP_NAVIGATION_UNACTIVATED };
            return env.sandbox_flags() & denied == 0;
        }
        // A popup it opened (its "one permitted sandboxed navigator").
        if env.frame_opener(target) == Some(source) {
            return true;
        }
    }
    !env.sandboxed()
}

/// Navigate the browsing context a link's `target` selects (HTML "rules for
/// choosing a navigable"): the current one, a frame ancestor, a named frame
/// or popup, or a new popup when the embedder keeps them.
fn follow_hyperlink(realm: &mut Realm, url: rabbithole_net::Url, target: Option<String>, noopener: bool, noreferrer: bool,
    policy: Option<rabbithole_net::ReferrerPolicy>) {
    if with_env(|env| env.refuses_local(&url)) {
        return;
    }
    let name = target.unwrap_or_default();
    match with_env(|env| choose_navigable(env, &name, noopener)) {
        Navigable::Current => return crate::window::navigate_link(realm, url, false, policy),
        Navigable::Frame(id) => return with_env(|env| env.navigate_frame(id, &url.to_string(), policy)),
        Navigable::New => {}
    }
    // A sandbox without allow-popups opens no new browsing context.
    if with_env(|env| env.sandbox_flags()) & crate::env::SANDBOX_NO_POPUPS != 0 {
        return;
    }
    let request = crate::env::AuxWindowOpen { url: Some(url.clone()), name: name.clone(), noopener, noreferrer, referrer_policy: policy, geometry: Default::default() };
    if with_env(|env| env.open_aux_window(request)).is_some() {
        return;
    }
    // The embedder keeps no popups: stay in this context (an embedder
    // handles user clicks on `_blank` links itself).
    crate::window::navigate_link(realm, url, false, policy);
}

/// After the dispatch: the activation behavior, or (canceled) the
/// legacy-canceled-activation behavior.
fn post_activation(realm: &mut Realm, pre: PreActivation, canceled: bool, target: Option<NodeRef>) {
    let n = pre.node;
    if canceled {
        match pre.kind {
            Activation::Checkbox => {
                if pre.was_indeterminate {
                    with_doc(n.doc, |doc| doc.set_state_attr(n.node, "data-rh-indeterminate", Some("")));
                }
                crate::element::set_checkedness(n, Some(pre.was_checked));
            }
            Activation::Radio => {
                crate::element::set_checkedness(n, Some(pre.was_checked));
                for g in pre.group_checked {
                    crate::element::set_checkedness(g, Some(true));
                }
            }
            _ => {}
        }
        return;
    }
    let connected = with_doc(n.doc, |doc| doc.is_connected(n.node));
    // A control disabled by a listener does nothing.
    let disabled = with_doc(n.doc, |doc| doc.element(n.node).is_some_and(|el| matches!(el.tag.as_str(), "input" | "button") && doc.form_control_disabled(n.node)));
    if disabled && matches!(pre.kind, Activation::Submit | Activation::Reset | Activation::Button) {
        return;
    }
    if connected && matches!(pre.kind, Activation::Submit | Activation::Reset | Activation::Button)
        && with_doc(n.doc, |doc| doc.attr(n.node, "commandfor").is_some()) && activate_button_command(realm, n) {
        return;
    }
    match pre.kind {
        Activation::Checkbox | Activation::Radio => {
            if connected && !(pre.kind == Activation::Radio && pre.was_checked) {
                let input = EventInit { bubbles: true, cancelable: false, detail: None };
                dispatch_composed(realm, TargetKey::Node(n), "input", input);
                dispatch(realm, TargetKey::Node(n), "change", EventInit::simple(true, false), true);
                // The user changed the control: it has user validity now.
                with_doc(n.doc, |doc| doc.set_state_attr(n.node, rabbithole_css::selector::USER_VALIDITY_ATTR, Some("")));
            }
        }
        Activation::Submit | Activation::Reset => {
            if !connected {
                return;
            }
            let form = with_doc(n.doc, |doc| doc.form_owner(n.node));
            let Some(f) = form else {
                activate_popover_from_click(realm, n, target);
                return;
            };
            let fw = wrap(realm, NodeRef { doc: n.doc, node: f });
            if pre.kind == Activation::Reset {
                let _ = crate::element::form_reset(realm, fw, &[]);
            } else if with_doc(n.doc, |doc| doc.is_submit_button(n.node)) {
                submit_from_activation(realm, NodeRef { doc: n.doc, node: f }, Some(n.node));
            }
        }
        Activation::Link => {
            if n.doc != 0 {
                return;
            }
            let (href, (target, noopener, noreferrer), download) = with_doc(0, |doc| {
                let href = link_href(doc, n.node).map(str::to_owned);
                let download = doc.attr(n.node, "download").is_some();
                (href, link_target(doc, n.node), download)
            });
            if let Some(href) = href.as_deref().map(str::trim).filter(|h| h.get(..11).is_some_and(|prefix| prefix.eq_ignore_ascii_case("javascript:"))) {
                // A javascript: URL runs in the page, unless a policy refuses it.
                if !crate::csp::blocks_javascript_url(realm, n, href) && target.is_none() {
                    let code = rabbithole_net::url::percent_decode(&href[11..]);
                    if let Err(e) = realm.eval(&code, "javascript-url") {
                        report_error(realm, &e, "javascript-url");
                    }
                }
                return;
            }
            if let Some(url) = href.and_then(|href| resolve_url(&href)) {
                // `rel=noreferrer` first, then the `referrerpolicy` attribute.
                let policy = if noreferrer {
                    Some(rabbithole_net::ReferrerPolicy::NoReferrer)
                } else {
                    with_doc(0, |doc| doc.attr(n.node, "referrerpolicy").and_then(rabbithole_net::ReferrerPolicy::parse))
                };
                // A same-origin download has no target browsing context.
                // Cross-origin HTTP links keep ordinary navigation handling.
                if download && url.is_http() && with_env(|env| env.security_origin() == url.origin()) {
                    with_env(|env| {
                        if env.has_browsing_context() && env.sandbox_flags() & crate::env::SANDBOX_NO_DOWNLOADS == 0 {
                            let policy = policy.unwrap_or_else(|| env.referrer_policy());
                            env.download_link(url, policy);
                        }
                    });
                    return;
                }
                follow_hyperlink(realm, url, target, noopener, noreferrer, policy);
            }
        }
        Activation::Summary => {
            let details = with_doc(n.doc, |doc| doc.parent(n.node));
            if let Some(d) = details {
                crate::element::toggle_details(realm, NodeRef { doc: n.doc, node: d });
            }
        }
        Activation::Label => {
            // Clicks on interactive content inside the label are theirs.
            if let Some(t) = target {
                let inner = with_doc(n.doc, |doc| {
                    let mut cur = Some(t.node);
                    while let Some(c) = cur {
                        if c == n.node {
                            return false;
                        }
                        if is_interactive(doc, c) {
                            return true;
                        }
                        cur = doc.parent(c);
                    }
                    false
                });
                if inner {
                    return;
                }
            }
            let control = with_doc(n.doc, |doc| labeled_control(doc, n.node));
            if let Some(c) = control {
                let cw = wrap(realm, NodeRef { doc: n.doc, node: c });
                if target.map(|t| t.node) != Some(c) {
                    let _ = realm.invoke(cw, "click", &[]);
                }
            }
        }
        Activation::Button => {
            if connected { activate_popover_from_click(realm, n, target); }
        }
    }
}

/// A `composed` event (`input` events cross shadow boundaries).
fn dispatch_composed(realm: &mut Realm, key: TargetKey, ty: &str, init: EventInit) {
    let class = event_class_for(ty, &init);
    let eid = create_event(realm, class, ty, &init, true);
    if let Some(d) = realm.host_data_mut::<EventData>(eid) {
        d.composed = true;
    }
    dispatch_object(realm, key, eid, None);
}

rabbithole_tls::thread_local! {
    /// Forms firing submission events (`invalid`, `submit`): a submission
    /// started from their handlers does nothing (HTML "firing submission
    /// events" flag).
    static FIRING_SUBMISSION: std::cell::RefCell<Vec<(u32, NodeId)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Set the form's firing-submission-events flag; false when it is set.
fn begin_submission_events(form: NodeRef) -> bool {
    FIRING_SUBMISSION.with(|f| {
        let mut f = f.borrow_mut();
        if f.contains(&(form.doc, form.node)) {
            return false;
        }
        f.push((form.doc, form.node));
        true
    })
}

fn end_submission_events(form: NodeRef) {
    FIRING_SUBMISSION.with(|f| f.borrow_mut().retain(|&e| e != (form.doc, form.node)));
}

/// Run the activation/requestSubmit path once for all interactive submissions.
pub(crate) fn submit_from_activation(realm: &mut Realm, form: NodeRef, submitter: Option<NodeId>) -> bool {
    if form.doc != 0 || state().borrow().constructing_form_data.contains(&form) {
        return false;
    }
    let document = with_doc(form.doc, |doc| doc.is_connected(form.node).then(|| doc.weak_identity()));
    let Some(document) = document.filter(|_| begin_submission_events(form)) else { return false };
    let still_active = || with_doc(form.doc, |doc| document.is_for(doc) && doc.is_connected(form.node));
    let ready = prepare_submission(realm, form, submitter) && still_active();
    let cancelled = ready && {
        let target = TargetKey::Node(form);
        if !any_listener_on_path(realm, target, "submit") {
            false
        } else {
            let event = create_event(realm, "SubmitEvent", "submit", &EventInit::simple(true, true), true);
            let _event_root = realm.root_object(event);
            let source = wrap_opt(realm, form.doc, submitter);
            realm.define_property(event, "submitter", source, ACC);
            dispatch_object(realm, target, event, None).default_prevented
        }
    };
    end_submission_events(form);
    if ready && !cancelled && still_active() {
        complete_form_submission(realm, form, submitter);
    }
    cancelled
}

pub(crate) fn complete_form_submission(realm: &mut Realm, form: NodeRef, submitter: Option<NodeId>) {
    if form.doc != 0 || state().borrow().constructing_form_data.contains(&form) {
        return;
    }
    let document = with_doc(form.doc, |doc| doc.is_connected(form.node).then(|| doc.weak_identity()));
    let Some(document) = document else { return };
    // Files chosen by script (input.files = ...) are only known here: the
    // script side builds the entry list for those forms too.
    let chosen: Vec<NodeId> = state().borrow().file_input_values.keys().filter(|n| n.doc == form.doc).map(|n| n.node).collect();
    let script_files = !chosen.is_empty() && with_doc(form.doc, |doc| doc.form_controls(form.node).any(|c| chosen.contains(&c)));
    let entries = if script_files
        || any_listener_on_path(realm, TargetKey::Node(form), "formdata")
        || crate::fetch::has_custom_form_entries(realm, form)
    {
        let Ok(entries) = crate::fetch::submission_entries(realm, form, submitter) else { return };
        Some(entries)
    } else {
        None
    };
    let (active, dialog_method, dialog) = with_doc(form.doc, |doc| {
        let active = document.is_for(doc) && doc.is_connected(form.node);
        let dialog_method = active && doc.submission_uses_dialog(form.node, submitter);
        let dialog = if dialog_method { doc.submission_dialog(form.node) } else { None };
        (active, dialog_method, dialog)
    });
    if !active { return; }
    if dialog_method {
        if let Some(dialog) = dialog {
            let result = submitter.and_then(|node| with_doc(form.doc, |doc| {
                if doc.is_image_submit_button(node) {
                    let (x, y) = doc.image_submit_coordinates(node);
                    Some(format!("{x},{y}"))
                } else if doc.is_submit_button(node) {
                    doc.attr(node, "value").map(str::to_owned)
                } else {
                    None
                }
            }));
            let _ = crate::element::close_dialog(realm, NodeRef { doc: form.doc, node: dialog }, result, None);
        }
        return;
    }
    if crate::csp::has_policies() {
        if let Some(url) = with_env(|env| env.submission_url(form.node, submitter, entries.as_deref())) {
            if crate::csp::blocks(realm, "form-action", &url, None, None) { return; }
        }
    }
    if let Some(entries) = entries {
        with_env(|env| env.submit_form_entries(form.node, submitter, &entries));
    } else {
        with_env(|env| env.submit_form(form.node, submitter));
    }
}

/// The start of form submission from a submit button or `requestSubmit()`
/// (HTML "submit" steps 6.2-6.4): every control of the form gets its user
/// validity set, then, unless the form or submitter opts out, interactive
/// validation fires `invalid` at the invalid controls and stops the
/// submission when there are any. Returns whether to continue.
fn prepare_submission(realm: &mut Realm, form: NodeRef, submitter: Option<NodeId>) -> bool {
    let (controls, novalidate) = with_doc(form.doc, |doc| {
        let controls: Vec<NodeId> = doc
            .form_controls(form.node)
            .filter(|&d| matches!(doc.tag(d), Some("input" | "select" | "textarea" | "button")))
            .collect();
        let novalidate = doc.attr(form.node, "novalidate").is_some() || submitter.is_some_and(|s| doc.attr(s, "formnovalidate").is_some());
        (controls, novalidate)
    });
    let mut changed = false;
    with_doc(form.doc, |doc| {
        for &c in &controls {
            if doc.attr(c, rabbithole_css::selector::USER_VALIDITY_ATTR).is_none() {
                doc.set_attr(c, rabbithole_css::selector::USER_VALIDITY_ATTR, Some(""));
                changed = true;
            }
        }
    });
    if changed && form.doc == 0 {
        mark_dirty();
    }
    if novalidate {
        return true;
    }
    let validate = state().borrow().factories.get("invalidFormControl").cloned();
    let invalid: Vec<NodeId> = controls.into_iter().filter(|&node| {
        let Some(validate) = validate.as_ref() else {
            return with_doc(form.doc, |doc| rabbithole_css::selector::control_is_invalid(doc, node));
        };
        let control = wrap(realm, NodeRef { doc: form.doc, node });
        let result = call_logged(realm, validate, Value::Undefined, &[control], "form validation");
        if result.is_undefined() {
            return with_doc(form.doc, |doc| rabbithole_css::selector::control_is_invalid(doc, node));
        }
        realm.to_boolean(&result)
    }).collect();
    for &c in &invalid {
        dispatch(realm, TargetKey::Node(NodeRef { doc: form.doc, node: c }), "invalid", EventInit::simple(false, true), true);
    }
    invalid.is_empty()
}

/// The labeled control of a label: its `for` target (a labelable
/// element), else its first labelable descendant.
pub(crate) fn labeled_control(doc: &Document, label: NodeId) -> Option<NodeId> {
    let labelable = |c: NodeId| {
        doc.element(c)
            .map(|e| e.ns == rabbithole_dom::Namespace::Html && (matches!(e.tag.as_str(), "button" | "meter" | "output" | "progress" | "select" | "textarea") || (e.tag == "input" && !e.attr("type").map(|t| t.eq_ignore_ascii_case("hidden")).unwrap_or(false))))
            .unwrap_or(false)
    };
    if let Some(id) = doc.attr(label, "for") {
        let root = doc.tree_root(label);
        return doc.descendants(root).find(|&c| doc.attr(c, "id") == Some(id)).filter(|&c| labelable(c));
    }
    doc.descendants(label).find(|&c| c != label && labelable(c))
}

/// `element.click()` (HTML §6.3.3): fire a synthetic click (activation
/// runs in the dispatch) unless the element is a disabled form control or
/// its click is already in progress.
/// A click no pointing device made: reserved pointerId, empty pointerType,
/// no click count.
fn mark_not_from_pointer(realm: &mut Realm, eid: ObjectId) {
    for (k, v) in [
        ("pointerId", Value::Number(-1.0)),
        ("pointerType", Value::str("")),
        ("isPrimary", Value::Bool(false)),
        ("detail", Value::Number(0.0)),
        ("width", Value::Number(0.0)),
        ("height", Value::Number(0.0)),
        ("pressure", Value::Number(0.0)),
    ] {
        realm.define_property(eid, k, v, ACC);
    }
}

pub(crate) fn synthetic_click(realm: &mut Realm, n: NodeRef) {
    let disabled = with_doc(n.doc, |doc| doc.element(n.node).map(|e| matches!(e.tag.as_str(), "input" | "button" | "select" | "textarea" | "fieldset" | "optgroup" | "option") && e.attr("disabled").is_some()).unwrap_or(false));
    if disabled || CLICK_IN_PROGRESS.with(|c| c.borrow().contains(&n)) {
        return;
    }
    CLICK_IN_PROGRESS.with(|c| c.borrow_mut().push(n));
    let init = EventInit { bubbles: true, cancelable: true, detail: Some(EventDetail::Mouse { x: 0.0, y: 0.0, button: 0, buttons: 0, ctrl: false, shift: false, alt: false, meta: false }) };
    let class = event_class_for("click", &init);
    let eid = create_event(realm, class, "click", &init, false);
    if let Some(d) = realm.host_data_mut::<EventData>(eid) {
        d.composed = true;
    }
    mark_not_from_pointer(realm, eid);
    dispatch_object(realm, TargetKey::Node(n), eid, None);
    CLICK_IN_PROGRESS.with(|c| c.borrow_mut().retain(|x| *x != n));
}
