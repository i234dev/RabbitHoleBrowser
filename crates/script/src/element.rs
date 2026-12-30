//! `Element`, `HTMLElement` and the tag-specific subclasses.

use crate::agent::node_read;
use crate::env::{with_env, ScrollBehavior};
use crate::focus::{FocusContext, FocusUpdate};
use rabbithole_js::V;
use crate::host::*;
use crate::node::{self, children_of, insert_node, remove_node, set_inner_html, set_text_content};
use rabbithole_dom::{ControlDirection, Document, DocumentWeak, NodeData, NodeId};
use rabbithole_js::{JsResult, JsStr, ObjectId, PropertyKey, Realm, Value, ALL, CONFIGURABLE, ENUMERABLE};
use std::cell::RefCell;
use std::collections::HashSet;

const ACC: u8 = CONFIGURABLE | ENUMERABLE;

fn pointer_capture_arguments(realm: &mut Realm, this: &Value, args: &[Value], operation: &str) -> JsResult<(NodeRef, i32, bool)> {
    let node = this_node(realm, this, operation)?;
    if !with_doc(node.doc, |doc| doc.element(node.node).is_some()) {
        return Err(realm.throw_type_error("Illegal invocation: expected an Element."));
    }
    let Some(id) = args.first() else {
        return Err(realm.throw_type_error("The pointerId argument is required."));
    };
    let id = rabbithole_js::value::to_int32(realm.to_number(id.clone())?);
    let active = id == crate::events::MOUSE_POINTER_ID || {
        let frame = frame_id_of(node.doc);
        (node.doc == 0 || frame.is_some()) && with_env(|env| env.pointer_active(frame, id))
    };
    Ok((node, id, active))
}

fn set_pointer_capture(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let (node, id, active_pointer) = pointer_capture_arguments(realm, &this, args, "setPointerCapture")?;
    if !active_pointer {
        return Err(crate::misc::dom_exception(realm, "NotFoundError", "There is no active pointer with this id."));
    }
    if !with_doc(node.doc, |doc| doc.is_connected(node.node)) {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", "The capture target is disconnected."));
    }
    let frame = frame_id_of(node.doc);
    if node.doc == 0 || frame.is_some() {
        with_env(|env| env.set_pointer_capture(frame, id, node.node));
    }
    Ok(Value::Undefined)
}

fn release_pointer_capture(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let (node, id, active_pointer) = pointer_capture_arguments(realm, &this, args, "releasePointerCapture")?;
    if !active_pointer {
        return Err(crate::misc::dom_exception(realm, "NotFoundError", "There is no active pointer with this id."));
    }
    let frame = frame_id_of(node.doc);
    if node.doc == 0 || frame.is_some() {
        with_env(|env| env.release_pointer_capture(frame, id, node.node));
    }
    Ok(Value::Undefined)
}

fn has_pointer_capture(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let (node, id, active_pointer) = pointer_capture_arguments(realm, &this, args, "hasPointerCapture")?;
    let frame = frame_id_of(node.doc);
    let captured = active_pointer && (node.doc == 0 || frame.is_some())
        && with_env(|env| env.pending_pointer_capture(frame, id)) == Some(node.node);
    Ok(Value::Bool(captured))
}

// ------------------------------------------------------- attribute reflection

pub(crate) use crate::reflect::{reflect, Reflect};

/// Set/remove an attribute with mutation records and dirtiness.
/// The attribute name to use on `n`: lower-cased for HTML elements in
/// HTML documents (DOM "get an attribute by name").
fn attr_name_for(n: NodeRef, name: &str) -> std::borrow::Cow<'_, str> {
    // (Already lower case: the same name either way, without a lookup.)
    if !name.bytes().any(|b| b.is_ascii_uppercase()) {
        return std::borrow::Cow::Borrowed(name);
    }
    let lower = with_doc(n.doc, |doc| doc.is_html && doc.element(n.node).map(|e| e.ns == rabbithole_dom::Namespace::Html).unwrap_or(true));
    if lower {
        std::borrow::Cow::Owned(name.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(name)
    }
}

pub(crate) fn set_attribute(realm: &mut Realm, n: NodeRef, name: &str, value: Option<&str>) {
    set_attribute_inner(realm, n, name, value, None);
}

pub(crate) fn set_style_declarations(realm: &mut Realm, n: NodeRef, text: &str, style_flags: u8) {
    set_attribute_inner(realm, n, "style", Some(text), Some(style_flags));
}

fn set_attribute_inner(realm: &mut Realm, n: NodeRef, name: &str, value: Option<&str>, style_flags: Option<u8>) {
    let name = attr_name_for(n, name);
    let (old, close_popover, aria, changed_selection) = with_doc(n.doc, |doc| {
        let old = doc.attr(n.node, &name).map(|s| s.to_string());
        let aria = name.starts_with("aria-") && doc.attr_namespace(n.node, &name).is_none();
        let select = if option_selection_attribute(&name) && old.is_some() != value.is_some()
            && matches!(doc.tag(n.node), Some("option" | "optgroup")) {
            doc.option_select(n.node).filter(|&select| doc.attr(select, "multiple").is_none())
        } else {
            None
        };
        let previous_selection = select.and_then(|select| doc.first_selected_option(select));
        let close_popover = name == "popover" && doc.popover_open(n.node)
            && old.as_deref().map(Document::popover_mode) != value.map(Document::popover_mode);
        if close_popover {
            doc.set_popover_attribute(n.node, value);
        } else if let Some(bits) = style_flags {
            // Publish the value types before any attribute reaction can read them.
            doc.set_style_declarations(n.node, value.unwrap_or_default(), bits);
        } else {
            doc.set_attr(n.node, &name, value);
        }
        let changed_selection = select.filter(|&select| doc.first_selected_option(select) != previous_selection);
        (old, close_popover, aria, changed_selection)
    });
    if aria {
        crate::aria::attribute_changed(n, &name);
    }
    crate::shadow::on_attribute(n, &name, old.clone(), value);
    crate::canvas2d::attribute_changed(realm, n, &name);
    if value.is_some() && name == "async" && n.doc == 0 {
        // An added `async` attribute clears "force async".
        if let Some(flag) = state().borrow_mut().force_async_scripts.get_mut(&n.node) {
            *flag = false;
        }
    }
    if value.is_some() && matches!(name.as_ref(), "src" | "href" | "xlink:href") {
        crate::node::script_reference_changed(realm, n, &name);
    }
    crate::media::note_attribute(n, &name);
    if let Some(ty) = name.strip_prefix("on") {
        // A new content attribute value replaces the compiled (or
        // deactivated) handler.
        crate::host::set_inline_handler(realm, n, ty, None);
        if value.is_some() && n.doc == 0 && with_doc(0, |doc| doc.is_connected(n.node)) {
            // Content Security Policy checks (and reports) the handler of a
            // connected element as it is set; others when first used.
            let source = value.unwrap_or_default();
            crate::csp::blocks_inline_handler(realm, n, &name, source);
        }
        crate::events::body_handler_attribute_changed(realm, n, ty);
    }
    node::record_attribute(realm, n, &name, old);
    if matches!(name.as_ref(), "open" | "name") {
        queue_pending_details_toggles(realm, n.doc);
    }
    if let Some(node) = changed_selection {
        update_selectedcontent(realm, NodeRef { doc: n.doc, node });
    }
    if n.doc == 0 {
        mark_dirty();
        // A detached img still fetches its image: the engine only sees the
        // elements of the document tree unless it is told.
        if matches!(name.as_ref(), "src" | "srcset" | "sizes")
            && with_doc(n.doc, |doc| doc.element(n.node).is_some_and(|e| e.tag == "img" && e.ns == rabbithole_dom::Namespace::Html) && !doc.is_connected(n.node))
        {
            with_env(|env| env.image_src_changed(n.node));
        }
        if name == "inert" && value.is_some() {
            let focused = current_script_focus();
            if focused.is_some_and(|node| with_doc(n.doc, |doc| doc.is_inert(node))) {
                set_script_focus(realm, None);
            }
        }
    }
    if close_popover {
        let factory = state().borrow().factories.get("popoverAttributeChanged").cloned();
        if let Some(factory) = factory {
            let element = wrap(realm, n);
            call_logged(realm, &factory, Value::Undefined, &[element], "popover attribute change");
        } else {
            with_doc(n.doc, |doc| doc.set_popover_open(n.node, false));
        }
    }
}

pub(crate) fn get_attribute(n: NodeRef, name: &str) -> Option<String> {
    let name = attr_name_for(n, name);
    with_doc(n.doc, |doc| doc.attr(n.node, &name).map(|s| s.to_string()))
}

pub(crate) fn toggle_details(realm: &mut Realm, n: NodeRef) {
    let open = with_doc(n.doc, |doc| doc.element(n.node).filter(|e| e.ns == rabbithole_dom::Namespace::Html && e.tag == "details")
        .map(|e| e.attr("open").is_some()));
    if let Some(open) = open {
        set_attribute(realm, n, "open", if open { None } else { Some("") });
    }
}

pub(crate) fn queue_pending_details_toggles(realm: &mut Realm, doc: u32) {
    for change in with_doc(doc, Document::take_details_toggles) {
        let node = NodeRef { doc, node: change.node };
        if let Some(old) = change.group_old_value {
            crate::shadow::on_attribute(node, "open", Some(old.clone()), None);
            node::record_attribute(realm, node, "open", Some(old));
        }
        let old = if change.was_open { "open" } else { "closed" };
        let new = if change.open { "open" } else { "closed" };
        queue_element_toggle(realm, node, old, new, None);
    }
}

// ------------------------------------------------------------------ Element

fn e_tag_name(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "tagName")?;
    Ok(Value::str(&node::node_name(n)))
}

fn e_local_name(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "localName")?;
    Ok(Value::str(&tag_of(n).unwrap_or_default()))
}

fn e_namespace_uri(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "namespaceURI")?;
    let ns = with_doc(n.doc, |doc| doc.element(n.node)?.ns.uri().map(|s| s.to_string()));
    Ok(match ns {
        Some(u) => Value::str(&u),
        None => Value::Null,
    })
}

fn e_prefix(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "prefix")?;
    Ok(match with_doc(n.doc, |doc| doc.element(n.node).and_then(|e| e.prefix.clone())) {
        Some(p) => Value::str(&p),
        None => Value::Null,
    })
}

fn e_get_attribute(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "getAttribute")?;
    let name = arg_str(realm, args, 0)?;
    Ok(match get_attribute(n, &name) {
        Some(v) => Value::str(&v),
        None => Value::Null,
    })
}

/// `DOMString? namespace` argument (empty string is null).
fn ns_arg(realm: &mut Realm, args: &[Value], i: usize) -> JsResult<Option<String>> {
    Ok(match args.get(i).map(Value::v) {
        None | Some(V::Null) | Some(V::Undefined) => None,
        Some(v) => Some(realm.to_rust_string(v.to_value())?).filter(|s| !s.is_empty()),
    })
}

/// The stored name of the attribute of `n` with namespace `ns` and local
/// name `local` (DOM "get an attribute by namespace and local name").
pub(crate) fn find_attr_ns(n: NodeRef, ns: Option<&str>, local: &str) -> Option<(String, String)> {
    with_doc(n.doc, |doc| {
        let e = doc.element(n.node)?;
        e.attrs.iter().find_map(|(k, v)| {
            let attr_ns = doc.attr_namespace(n.node, k);
            let attr_local = if attr_ns.is_some() { k.split_once(':').map(|x| x.1).unwrap_or(k) } else { k.as_str() };
            (attr_ns == ns && attr_local == local).then(|| (k.clone(), v.clone()))
        })
    })
}

fn e_get_attribute_ns(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "getAttributeNS")?;
    let ns = ns_arg(realm, args, 0)?;
    let local = arg_str(realm, args, 1)?;
    Ok(match find_attr_ns(n, ns.as_deref(), &local) {
        Some((_, v)) => Value::str(&v),
        None => Value::Null,
    })
}

const XLINK_NS: &str = "http://www.w3.org/1999/xlink";

/// Trusted Types: can (`ns`, `local`) on `n` need a trusted type ("get
/// Trusted Type data for attribute": event handler content attributes,
/// iframe srcdoc, script src, SVG script href)? A cheap filter; the
/// event handler names are checked by script.
/// Can an attribute named `name` (any case) be a Trusted Types sink? No
/// allocation or lookup: the filter in front of the CSP check.
fn trusted_type_name(name: &str) -> bool {
    let b = name.as_bytes();
    (b.len() > 2 && b[..2].eq_ignore_ascii_case(b"on")) || name.eq_ignore_ascii_case("src") || name.eq_ignore_ascii_case("srcdoc") || name.eq_ignore_ascii_case("href")
}

fn trusted_type_attribute(n: NodeRef, ns: Option<&str>, local: &str) -> bool {
    use rabbithole_dom::Namespace;
    with_doc(n.doc, |doc| {
        let Some(el) = doc.element(n.node) else { return false };
        match ns {
            None if local.len() > 2 && local.as_bytes()[..2].eq_ignore_ascii_case(b"on") => matches!(el.ns, Namespace::Html | Namespace::Svg | Namespace::MathMl),
            None => match el.ns {
                Namespace::Html => (el.tag == "iframe" && local == "srcdoc") || (el.tag == "script" && local == "src"),
                Namespace::Svg => el.tag == "script" && local == "href",
                _ => false,
            },
            Some(XLINK_NS) => el.ns == Namespace::Svg && el.tag == "script" && local == "href",
            Some(_) => false,
        }
    })
}

/// An attribute value from script: "get Trusted Type compliant attribute
/// value" when the document requires Trusted Types, else the string.
pub(crate) fn attribute_value_arg(realm: &mut Realm, n: NodeRef, ns: Option<&str>, local: &str, value: Value) -> JsResult<String> {
    if trusted_type_name(local) && crate::csp::trusted_types_required() && trusted_type_attribute(n, ns, local) {
        let global = Value::Object(realm.global());
        let sink = realm.get_str(global.clone(), "__rhTrustedAttributeSink")?;
        if sink.is_object() {
            let element = wrap(realm, n);
            let ns = ns.map(Value::str).unwrap_or(Value::Null);
            let value = realm.call(sink, global, &[element, ns, Value::str(local), value])?;
            return realm.to_rust_string(value);
        }
    }
    realm.to_rust_string(value)
}

/// `__rhNative.setAttributeValue(element, name, value)`: "set an existing
/// attribute value" (Attr.value, nodeValue, textContent) of the attribute
/// `name`, with the Trusted Types check of its namespace and local name.
pub(crate) fn set_attribute_value_native(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &arg(args, 0), "value")?;
    let name = arg_str(realm, args, 1)?;
    let value = if trusted_type_name(name.rsplit(':').next().unwrap_or(&name)) && crate::csp::trusted_types_required() {
        let ns = with_doc(n.doc, |doc| doc.attr_namespace(n.node, &name).map(str::to_owned));
        let local = if ns.is_some() { name.split_once(':').map_or(name.as_str(), |(_, l)| l).to_owned() } else { name.clone() };
        attribute_value_arg(realm, n, ns.as_deref(), &local, arg(args, 2))?
    } else {
        realm.to_rust_string(arg(args, 2))?
    };
    set_attribute(realm, n, &name, Some(&value));
    csp_check_style_attr(realm, n, &name, &value);
    Ok(Value::Undefined)
}

/// After a script wrote attribute `name`: a `style` attribute the CSP
/// `style-src-attr` refuses stays in the DOM but is not applied.
pub(crate) fn csp_check_style_attr(realm: &mut Realm, n: NodeRef, name: &str, value: &str) {
    if !name.eq_ignore_ascii_case("style") || !crate::csp::has_policies() {
        return;
    }
    if !with_doc(n.doc, |doc| doc.element(n.node).is_some_and(|el| matches!(el.ns, rabbithole_dom::Namespace::Html | rabbithole_dom::Namespace::Svg))) {
        return;
    }
    if crate::csp::blocks_inline_style(realm, n, "style-src-attr", value) {
        with_doc(n.doc, |doc| doc.csp_blocked_style_attrs.insert(n.node));
    }
}

fn e_set_attribute(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "setAttribute")?;
    let name = arg_str(realm, args, 0)?;
    if !crate::document::valid_attribute_local_name(&name) {
        return Err(crate::misc::dom_exception(realm, "InvalidCharacterError", &format!("Failed to execute 'setAttribute' on 'Element': '{name}' is not a valid attribute name.")));
    }
    let value = if trusted_type_name(&name) && crate::csp::trusted_types_required() {
        let lower = with_doc(n.doc, |doc| doc.is_html && doc.element(n.node).is_some_and(|el| el.ns == rabbithole_dom::Namespace::Html));
        let local = if lower { name.to_ascii_lowercase() } else { name.clone() };
        attribute_value_arg(realm, n, None, &local, arg(args, 1))?
    } else {
        realm.to_rust_string(arg(args, 1))?
    };
    set_attribute(realm, n, &name, Some(&value));
    csp_check_style_attr(realm, n, &name, &value);
    Ok(Value::Undefined)
}

fn e_set_attribute_ns(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "setAttributeNS")?;
    let ns = ns_arg(realm, args, 0)?;
    let qname = arg_str(realm, args, 1)?;
    let local = match crate::document::validate_and_extract_in(ns.clone(), &qname, true) {
        Ok((_, _, local)) => local,
        Err((err, msg)) => return Err(crate::misc::dom_exception(realm, err, &format!("Failed to execute 'setAttributeNS' on 'Element': {msg}"))),
    };
    let value = attribute_value_arg(realm, n, ns.as_deref(), &local, arg(args, 2))?;
    // An existing attribute with this namespace and local name keeps its
    // qualified name; otherwise the attribute is added under `qname`.
    let name = match find_attr_ns(n, ns.as_deref(), &local) {
        Some((k, _)) => k,
        None => qname.clone(),
    };
    if ns.is_none() && (matches!(name.as_str(), "popover" | "open" | "name") || option_selection_attribute(&name)) {
        set_attribute(realm, n, &name, Some(&value));
        return Ok(Value::Undefined);
    }
    let old = with_doc(n.doc, |doc| {
        let old = doc.attr(n.node, &name).map(|s| s.to_string());
        let lower = doc.is_html;
        // Stored as given (no lower-casing for namespaced attributes).
        doc.is_html = false;
        doc.set_attr(n.node, &name, Some(&value));
        doc.is_html = lower;
        doc.set_attr_namespace(n.node, &name, ns.as_deref());
        old
    });
    if ns.is_none() && name.starts_with("aria-") {
        crate::aria::attribute_changed(n, &name);
    }
    crate::shadow::on_attribute(n, &name, old.clone(), Some(&value));
    crate::canvas2d::attribute_changed(realm, n, &name);
    node::record_attribute(realm, n, &name, old);
    if n.doc == 0 {
        mark_dirty();
    }
    if ns.is_none() {
        csp_check_style_attr(realm, n, &name, &value);
    }
    Ok(Value::Undefined)
}

fn e_remove_attribute(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "removeAttribute")?;
    let name = arg_str(realm, args, 0)?;
    if get_attribute(n, &name).is_some() {
        set_attribute(realm, n, &name, None);
    }
    Ok(Value::Undefined)
}

fn e_has_attribute(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "hasAttribute")?;
    let name = arg_str(realm, args, 0)?;
    Ok(Value::Bool(get_attribute(n, &name).is_some()))
}

fn e_has_attributes(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "hasAttributes")?;
    Ok(Value::Bool(with_doc(n.doc, |doc| doc.element(n.node).map(|e| !e.attrs.is_empty()).unwrap_or(false))))
}

fn e_get_attribute_names(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "getAttributeNames")?;
    let names: Vec<Value> = with_doc(n.doc, |doc| doc.element(n.node).map(|e| e.attrs.iter().map(|(k, _)| Value::str(k)).collect()).unwrap_or_default());
    Ok(array(realm, names))
}

fn e_toggle_attribute(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "toggleAttribute")?;
    let name = arg_str(realm, args, 0)?;
    if !crate::document::valid_attribute_local_name(&name) {
        return Err(crate::misc::dom_exception(realm, "InvalidCharacterError", &format!("Failed to execute 'toggleAttribute' on 'Element': '{name}' is not a valid attribute name.")));
    }
    let has = get_attribute(n, &name).is_some();
    let force = args.get(1).filter(|v| !v.is_undefined()).map(|v| realm.to_boolean(v));
    let want = force.unwrap_or(!has);
    if want && !has {
        set_attribute(realm, n, &name, Some(""));
        csp_check_style_attr(realm, n, &name, "");
    } else if !want && has {
        set_attribute(realm, n, &name, None);
    }
    Ok(Value::Bool(want))
}

fn e_attributes(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "attributes")?;
    let attrs: Vec<(String, String)> = with_doc(n.doc, |doc| doc.element(n.node).map(|e| e.attrs.clone()).unwrap_or_default());
    let mut items = Vec::new();
    for (k, v) in &attrs {
        let a = object_from(realm, vec![("name", Value::str(k)), ("localName", Value::str(k)), ("value", Value::str(v)), ("nodeName", Value::str(k)), ("nodeValue", Value::str(v)), ("specified", Value::Bool(true))]);
        if let V::Object(o) = a.v() {
            let p = proto("Attr");
            realm.obj_mut(o).set_proto(Some(p));
            let owner = wrap(realm, n);
            realm.define_property(o, "ownerElement", owner, CONFIGURABLE);
        }
        items.push(a);
    }
    let arr = realm.new_array(items.clone());
    let p = proto("NamedNodeMap");
    realm.obj_mut(arr).set_proto(Some(p));
    for ((k, _), v) in attrs.iter().zip(items) {
        if !realm.obj(arr).props.contains(&PropertyKey::str(k)) {
            realm.define_property(arr, k.as_str(), v, rabbithole_js::HIDDEN);
        }
    }
    Ok(Value::Object(arr))
}

fn nnm_get_named_item(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?.to_ascii_lowercase();
    let v = realm.get(this, PropertyKey::str(&name))?;
    Ok(if v.is_undefined() { Value::Null } else { v })
}

fn e_id_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "id")?;
    Ok(Value::str(&get_attribute(n, "id").unwrap_or_default()))
}

fn e_class_name_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "className")?;
    let svg = with_doc(n.doc, |doc| doc.ancestor_or_self(n.node, |a| doc.is_element(a, "svg")).is_some());
    let v = get_attribute(n, "class").unwrap_or_default();
    if svg {
        // SVGAnimatedString
        return Ok(object_from(realm, vec![("baseVal", Value::str(&v)), ("animVal", Value::str(&v))]));
    }
    Ok(Value::str(&v))
}

fn e_class_name_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "className")?;
    let v = arg_str(realm, args, 0)?;
    crate::agent::around_foreign_native(realm, &mut |realm| set_attribute(realm, n, "class", Some(&v)));
    Ok(Value::Undefined)
}

// DOMTokenList --------------------------------------------------------------

#[derive(Clone, Copy)]
struct TokenListRef {
    node: NodeRef,
    attr: &'static str,
}

struct TokenList {
    attribute: TokenListRef,
    cache: RefCell<Option<TokenListCache>>,
}

struct TokenListCache {
    document: DocumentWeak,
    epoch: u64,
    tokens: Vec<JsStr>,
}

impl TokenList {
    fn with_tokens<R>(&self, read: impl FnOnce(&[JsStr]) -> R) -> R {
        let TokenListRef { node, attr } = self.attribute;
        with_doc(node.doc, |doc| {
            let mut slot = self.cache.borrow_mut();
            let epoch = doc.epoch();
            if let Some(cache) = slot.as_ref().filter(|c| c.epoch == epoch && c.document.is_for(doc)) {
                return read(&cache.tokens);
            }
            // Array iterators read length and indexed properties at each
            // step. Parse once per DOM epoch so long lists stay linear.
            let value = doc.attr(node.node, attr).unwrap_or_default();
            let mut seen = HashSet::new();
            let tokens = token_words(value).filter(|token| seen.insert(*token)).map(JsStr::new).collect();
            let cache = slot.insert(TokenListCache { document: doc.weak_identity(), epoch, tokens });
            read(&cache.tokens)
        })
    }
}

fn token_words(value: &str) -> impl Iterator<Item = &str> {
    value.split(['\t', '\n', '\u{c}', '\r', ' ']).filter(|token| !token.is_empty())
}

/// The ordered set parser over ASCII whitespace.
fn tokens_of(n: NodeRef, attr: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in token_words(&get_attribute(n, attr).unwrap_or_default()) {
        if !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
    }
    out
}

fn token_list_ref(realm: &mut Realm, this: &Value) -> JsResult<TokenListRef> {
    match this.v() {
        V::Object(o) => match realm.host_data::<TokenList>(o) {
            Some(list) => Ok(list.attribute),
            None => Err(realm.throw_type_error("Illegal invocation")),
        },
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

/// DOMTokenList "update steps": no attribute is created for an empty set.
fn write_tokens(realm: &mut Realm, r: &TokenListRef, tokens: &[String]) {
    if tokens.is_empty() && get_attribute(r.node, r.attr).is_none() {
        return;
    }
    set_attribute(realm, r.node, r.attr, Some(&tokens.join(" ")));
}

fn check_token(realm: &mut Realm, t: &str) -> JsResult<()> {
    if t.is_empty() {
        return Err(crate::misc::dom_exception(realm, "SyntaxError", "The token provided must not be empty."));
    }
    if t.contains(|c: char| matches!(c, '\t' | '\n' | '\u{c}' | '\r' | ' ')) {
        return Err(crate::misc::dom_exception(realm, "InvalidCharacterError", "The token provided contains HTML space characters, which are not valid in tokens."));
    }
    Ok(())
}

fn tl_add(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let r = token_list_ref(realm, &this)?;
    let mut new = Vec::with_capacity(args.len());
    for a in args {
        let t = realm.to_rust_string(a.clone())?;
        check_token(realm, &t)?;
        new.push(t);
    }
    let mut tokens = tokens_of(r.node, r.attr);
    for t in new {
        if !tokens.contains(&t) {
            tokens.push(t);
        }
    }
    write_tokens(realm, &r, &tokens);
    Ok(Value::Undefined)
}

fn tl_remove(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let r = token_list_ref(realm, &this)?;
    let mut gone = Vec::with_capacity(args.len());
    for a in args {
        let t = realm.to_rust_string(a.clone())?;
        check_token(realm, &t)?;
        gone.push(t);
    }
    let mut tokens = tokens_of(r.node, r.attr);
    tokens.retain(|x| !gone.contains(x));
    write_tokens(realm, &r, &tokens);
    Ok(Value::Undefined)
}

fn tl_toggle(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let r = token_list_ref(realm, &this)?;
    let t = arg_str(realm, args, 0)?;
    check_token(realm, &t)?;
    let mut tokens = tokens_of(r.node, r.attr);
    let has = tokens.contains(&t);
    let force = args.get(1).filter(|v| !v.is_undefined()).map(|v| realm.to_boolean(v));
    let want = force.unwrap_or(!has);
    if want && !has {
        tokens.push(t);
        write_tokens(realm, &r, &tokens);
    } else if !want && has {
        tokens.retain(|x| *x != t);
        write_tokens(realm, &r, &tokens);
    }
    Ok(Value::Bool(want))
}

fn tl_contains(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let r = token_list_ref(realm, &this)?;
    let t = arg_str(realm, args, 0)?;
    Ok(Value::Bool(tokens_of(r.node, r.attr).contains(&t)))
}

fn tl_replace(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let r = token_list_ref(realm, &this)?;
    let old = arg_str(realm, args, 0)?;
    let new = arg_str(realm, args, 1)?;
    check_token(realm, &old)?;
    check_token(realm, &new)?;
    let mut tokens = tokens_of(r.node, r.attr);
    let Some(pos) = tokens.iter().position(|x| *x == old) else { return Ok(Value::Bool(false)) };
    tokens[pos] = new.clone();
    let mut seen = Vec::new();
    tokens.retain(|t| {
        if seen.contains(t) {
            false
        } else {
            seen.push(t.clone());
            true
        }
    });
    write_tokens(realm, &r, &tokens);
    Ok(Value::Bool(true))
}

fn tl_item(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let r = token_list_ref(realm, &this)?;
    // `unsigned long`: ToUint32 (so -1 is 4294967295).
    let n = realm.to_number(arg(args, 0))?;
    let i = if n.is_finite() { (n.trunc().rem_euclid(4294967296.0)) as u64 } else { 0 };
    let tokens = tokens_of(r.node, r.attr);
    Ok(tokens.get(i as usize).map(|t| Value::str(t)).unwrap_or(Value::Null))
}

fn tl_length(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(list) = this.as_object().and_then(|id| realm.host_data::<TokenList>(id)) else {
        return Err(realm.throw_type_error("Illegal invocation"));
    };
    Ok(Value::Number(list.with_tokens(|tokens| tokens.len()) as f64))
}

fn tl_value_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = token_list_ref(realm, &this)?;
    Ok(Value::str(&get_attribute(r.node, r.attr).unwrap_or_default()))
}

fn tl_value_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let r = token_list_ref(realm, &this)?;
    let v = arg_str(realm, args, 0)?;
    set_attribute(realm, r.node, r.attr, Some(&v));
    Ok(Value::Undefined)
}

fn tl_to_string(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    tl_value_get(realm, this, &[])
}

fn tl_supports(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = token_list_ref(realm, &this)?;
    if r.attr == "class" {
        return Err(realm.throw_type_error("Failed to execute 'supports' on 'DOMTokenList': DOMTokenList has no supported tokens."));
    }
    Ok(Value::Bool(true))
}

/// The (cached) DOMTokenList for an attribute of a node.
pub(crate) fn token_list(realm: &mut Realm, wrapper: ObjectId, n: NodeRef, attr: &'static str) -> Value {
    let key = format!("__tokens_{attr}");
    let cached = get_hidden(realm, wrapper, &key);
    if cached.is_object() {
        return cached;
    }
    let p = proto("DOMTokenList");
    let o = realm.new_object_with_proto(Some(p));
    // DOMTokenList supports indexed properties: `list[i]` is the i-th
    // token of the current attribute value (read-only, live).
    realm.set_indexed_host_data(o, Box::new(TokenList { attribute: TokenListRef { node: n, attr }, cache: RefCell::new(None) }), rabbithole_js::Holds::Node);
    hold_frame_roots(realm, n.doc, o);
    realm.set_class_name(o, "DOMTokenList");
    set_hidden(realm, wrapper, &key, Value::Object(o));
    Value::Object(o)
}

pub(crate) fn repoint_token_lists(realm: &mut Realm, wrapper: ObjectId, from: NodeRef, to: NodeRef) {
    // These are the lists created by the native and table-driven reflectors.
    for key in ["__tokens_class", "__tokens_part", "__tokens_rel", "__tokens_blocking", "__tokens_for", "__tokens_sandbox", "__tokens_sizes"] {
        let Some(object) = get_hidden(realm, wrapper, key).as_object() else { continue };
        let Some(list) = realm.host_data_mut::<TokenList>(object) else { continue };
        if list.attribute.node == from {
            list.attribute.node = to;
            *list.cache.get_mut() = None;
            move_frame_reference(realm, object, from.doc, to.doc);
        }
    }
}

fn tl_index(data: &dyn std::any::Any, i: u32) -> Option<Value> {
    let list = data.downcast_ref::<TokenList>()?;
    list.with_tokens(|tokens| tokens.get(i as usize).cloned().map(Value::String))
}

fn tl_count(data: &dyn std::any::Any) -> u32 {
    data.downcast_ref::<TokenList>().map_or(0, |list| list.with_tokens(|tokens| tokens.len() as u32))
}

pub(crate) fn reflected_token_list(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let wrapper = arg(args, 0);
    let node = this_node(realm, &wrapper, "DOMTokenList")?;
    let attr = match arg_str(realm, args, 1)?.as_str() {
        "blocking" => "blocking",
        "for" => "for",
        "rel" => "rel",
        "sandbox" => "sandbox",
        "sizes" => "sizes",
        _ => return Err(realm.throw_type_error("Unknown reflected token list attribute")),
    };
    Ok(token_list(realm, wrapper.as_object().unwrap(), node, attr))
}

fn e_class_list(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "classList")?;
    let V::Object(w) = this.v() else { unreachable!() };
    Ok(token_list(realm, w, n, "class"))
}

fn e_rel_list(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "relList")?;
    let V::Object(w) = this.v() else { unreachable!() };
    Ok(token_list(realm, w, n, "rel"))
}

fn e_part(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "part")?;
    let V::Object(w) = this.v() else { unreachable!() };
    Ok(token_list(realm, w, n, "part"))
}

// `[PutForwards=value]`: assigning a string to `classList` / `relList` /
// `part` sets the attribute (and must not throw in strict code).
fn e_class_list_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    put_forward(realm, this, args, "classList", "class")
}

fn e_rel_list_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    put_forward(realm, this, args, "relList", "rel")
}

fn e_part_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    put_forward(realm, this, args, "part", "part")
}

fn put_forward(realm: &mut Realm, this: Value, args: &[Value], what: &str, attr: &str) -> JsResult<Value> {
    let n = this_node(realm, &this, what)?;
    let v = arg_str(realm, args, 0)?;
    set_attribute(realm, n, attr, Some(&v));
    Ok(Value::Undefined)
}

// dataset -------------------------------------------------------------------

fn camel_to_data(name: &str) -> String {
    let mut out = String::from("data-");
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The DOMStringMap name of a `data-*` attribute: "-" followed by an ASCII
/// lowercase letter becomes that letter uppercased; None for attributes
/// that have no name (not `data-*`, or with ASCII uppercase letters).
fn data_to_camel(attr: &str) -> Option<String> {
    let rest = attr.strip_prefix("data-")?;
    if rest.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    let mut out = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '-' && chars.peek().is_some_and(|n| n.is_ascii_lowercase()) {
            out.push(chars.next().unwrap().to_ascii_uppercase());
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// The value of the `data-*` attribute whose DOMStringMap name is `name`.
fn dataset_lookup(n: NodeRef, name: &str) -> Option<String> {
    with_doc(n.doc, |doc| {
        doc.element(n.node)?.attrs.iter().find(|(k, _)| data_to_camel(k).as_deref() == Some(name)).map(|(_, v)| v.clone())
    })
}

fn proxy_target_node(realm: &mut Realm, args: &[Value]) -> JsResult<NodeRef> {
    match node_of(realm, &arg(args, 0)) {
        Some(n) => Ok(n),
        None => Err(realm.throw_type_error("Illegal invocation")),
    }
}

fn dataset_get(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = proxy_target_node(realm, args)?;
    let key = arg(args, 1);
    if let V::String(k) = key.v() {
        if let Some(v) = dataset_lookup(n, &k.to_rust_string()) {
            return Ok(Value::str(&v));
        }
    }
    // Not a named property: the ordinary lookup (Object.prototype members
    // such as hasOwnProperty, symbols).
    let key = realm.to_property_key(key)?;
    realm.get(arg(args, 0), key)
}

fn dataset_set(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = proxy_target_node(realm, args)?;
    let k = realm.to_rust_string(arg(args, 1))?;
    if k.as_bytes().windows(2).any(|w| w[0] == b'-' && w[1].is_ascii_lowercase()) {
        return Err(crate::misc::dom_exception(realm, "SyntaxError", &format!("Failed to set a named property on 'DOMStringMap': '{k}' is not a valid property name.")));
    }
    let v = realm.to_rust_string(arg(args, 2))?;
    let attr = camel_to_data(&k);
    if !crate::document::valid_attribute_local_name(&attr) {
        return Err(crate::misc::dom_exception(realm, "InvalidCharacterError", &format!("Failed to set a named property on 'DOMStringMap': '{attr}' is not a valid attribute name.")));
    }
    set_attribute(realm, n, &attr, Some(&v));
    Ok(Value::Bool(true))
}

fn dataset_has(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = proxy_target_node(realm, args)?;
    let k = realm.to_rust_string(arg(args, 1))?;
    Ok(Value::Bool(dataset_lookup(n, &k).is_some()))
}

fn dataset_delete(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = proxy_target_node(realm, args)?;
    let k = realm.to_rust_string(arg(args, 1))?;
    if dataset_lookup(n, &k).is_some() {
        set_attribute(realm, n, &camel_to_data(&k), None);
    }
    Ok(Value::Bool(true))
}

fn dataset_own_keys(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = proxy_target_node(realm, args)?;
    let keys: Vec<Value> = with_doc(n.doc, |doc| {
        doc.element(n.node)
            .map(|e| e.attrs.iter().filter_map(|(k, _)| data_to_camel(k)).map(|k| Value::str(&k)).collect())
            .unwrap_or_default()
    });
    Ok(array(realm, keys))
}

fn dataset_gopd(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = proxy_target_node(realm, args)?;
    let k = realm.to_rust_string(arg(args, 1))?;
    match dataset_lookup(n, &k) {
        Some(v) => Ok(object_from(realm, vec![("value", Value::str(&v)), ("writable", Value::Bool(true)), ("enumerable", Value::Bool(true)), ("configurable", Value::Bool(true))])),
        None => Ok(Value::Undefined),
    }
}

/// Create a Proxy whose traps are native functions; `target` carries host data.
pub(crate) fn make_proxy(realm: &mut Realm, target: ObjectId, traps: &[(&str, rabbithole_js::NativeFn)]) -> Value {
    let handler = realm.new_object();
    for (name, f) in traps {
        realm.define_method(handler, name, 3, *f);
    }
    let id = realm.alloc(rabbithole_js::heap::Object::new(None, rabbithole_js::ObjectKind::Proxy { target, handler, revoked: false }));
    Value::Object(id)
}

fn e_dataset(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "dataset")?;
    let V::Object(w) = this.v() else { unreachable!() };
    let cached = get_hidden(realm, w, "__dataset");
    if cached.is_object() {
        return Ok(cached);
    }
    let target = realm.new_object();
    crate::host::hold_node(realm, target, n);
    realm.set_class_name(target, "DOMStringMap");
    let p = make_proxy(realm, target, &[("get", dataset_get), ("set", dataset_set), ("has", dataset_has), ("deleteProperty", dataset_delete), ("ownKeys", dataset_own_keys), ("getOwnPropertyDescriptor", dataset_gopd)]);
    set_hidden(realm, w, "__dataset", p.clone());
    Ok(p)
}

// innerHTML & co --------------------------------------------------------------

/// The fragment serializing algorithm: HTML serialization in HTML
/// documents, well-formed XML serialization otherwise (InvalidStateError
/// when the subtree cannot be serialized as XML).
pub(crate) fn fragment_serialize(realm: &mut Realm, n: NodeRef, include_self: bool) -> JsResult<Value> {
    let markup = crate::serialization::fragment(realm, n, include_self, None);
    crate::serialization::markup(realm, markup)
}

/// `getHTML({serializableShadowRoots, shadowRoots})` on an element or a
/// shadow root: the HTML fragment serialization of its children with the
/// chosen shadow roots as declarative `<template shadowrootmode>`.
pub(crate) fn get_html(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(mut n) = node_of(realm, &this) else { return Err(realm.throw_type_error("Illegal invocation")) };
    let opts = arg(args, 0);
    let mut serializable = false;
    let mut listed = Vec::new();
    if opts.is_object() {
        let v = realm.get_str(opts.clone(), "serializableShadowRoots")?;
        serializable = realm.to_boolean(&v);
        let roots = realm.get_str(opts, "shadowRoots")?;
        if roots.is_object() {
            let len = realm.get_str(roots.clone(), "length")?;
            let len = realm.to_number(len)? as usize;
            for i in 0..len {
                let r = realm.get_str(roots.clone(), &i.to_string())?;
                let listed_root = node_of(realm, &r).and_then(|root| with_doc(root.doc, |doc| {
                    doc.is_shadow_root(root.node).then(|| doc.stable_node(root.node))
                }));
                let Some(root) = listed_root else {
                    return Err(realm.throw_type_error("Failed to execute 'getHTML': shadowRoots must contain ShadowRoot objects."));
                };
                listed.push(root);
            }
        }
        // Reading options can run script that adopts the receiver or roots.
        n = node_of(realm, &this).ok_or_else(|| realm.throw_type_error("Illegal invocation"))?;
    }
    let listed: Vec<_> = listed.iter().map(rabbithole_dom::StableNode::location).collect();
    let choose = |doc: &Document, host: NodeRef| {
        let root = doc.shadow_root(host.node)?;
        let info = doc.shadow_info.get(&root)?;
        if !(serializable && info.serializable)
            && !listed.iter().any(|entry| entry.node == root && entry.document.is_for_live_points(doc))
        {
            return None;
        }
        let mut open = format!("<template shadowrootmode=\"{}\"", if info.open { "open" } else { "closed" });
        if info.delegates_focus {
            open.push_str(" shadowrootdelegatesfocus=\"\"");
        }
        if info.serializable {
            open.push_str(" shadowrootserializable=\"\"");
        }
        if info.manual {
            open.push_str(" shadowrootslotassignment=\"manual\"");
        }
        if info.clonable {
            open.push_str(" shadowrootclonable=\"\"");
        }
        open.push('>');
        Some((root, open))
    };
    let shadows = (serializable || !listed.is_empty()).then_some(&choose as &dyn Fn(&Document, NodeRef) -> _);
    let result = crate::serialization::fragment(realm, n, false, shadows);
    crate::serialization::markup(realm, result)
}

/// A `[LegacyNullToEmptyString] DOMString` argument.
/// A `[LegacyNullToEmptyString] (TrustedHTML or DOMString)` argument of
/// the HTML sink `sink`.
pub(crate) fn html_sink_arg(realm: &mut Realm, args: &[Value], i: usize, sink: &str) -> JsResult<String> {
    match args.get(i).map(Value::v) {
        Some(V::Null) => crate::csp::trusted_string(realm, "TrustedHTML", Value::str(""), sink),
        Some(v) => crate::csp::trusted_string(realm, "TrustedHTML", v.to_value(), sink),
        None => crate::csp::trusted_string(realm, "TrustedHTML", Value::Undefined, sink),
    }
}

pub(crate) fn arg_null_to_empty(realm: &mut Realm, args: &[Value], i: usize) -> JsResult<String> {
    match args.get(i).map(Value::v) {
        Some(V::Null) => Ok(String::new()),
        Some(v) => realm.to_rust_string(v.to_value()),
        None => Ok("undefined".to_string()),
    }
}

fn e_inner_html_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "innerHTML")?;
    fragment_serialize(realm, n, false)
}

fn e_inner_html_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "innerHTML")?;
    let html = html_sink_arg(realm, args, 0, "Element innerHTML")?;
    crate::agent::around_foreign_native(realm, &mut |realm| {
        set_inner_html(realm, n, &html)?;
        // [CEReactions]: the new elements' reactions run before returning.
        crate::shadow::drain_ce_reactions(realm);
        Ok(Value::Undefined)
    })
}

fn e_outer_html_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "outerHTML")?;
    fragment_serialize(realm, n, true)
}

fn e_outer_html_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "outerHTML")?;
    let html = html_sink_arg(realm, args, 0, "Element outerHTML")?;
    let parent = with_doc(n.doc, |doc| doc.parent(n.node));
    let Some(p) = parent else { return Ok(Value::Undefined) };
    if p == rabbithole_dom::Document::ROOT {
        return Err(crate::misc::dom_exception(realm, "NoModificationAllowedError", "Failed to set the 'outerHTML' property on 'Element': This element's parent is of type '#document', which is not an element node."));
    }
    let pref = NodeRef { doc: n.doc, node: p };
    // A fragment parent parses in the context of a <body>.
    let is_fragment = with_doc(n.doc, |doc| doc.element(p).map(|e| e.tag == "#fragment").unwrap_or(false));
    let context = if is_fragment {
        let body = with_doc(n.doc, |doc| doc.create_element("body", vec![]));
        NodeRef { doc: n.doc, node: body }
    } else {
        pref
    };
    let nodes = node::try_parse_html_into(context, &html).map_err(|msg| {
        crate::misc::dom_exception(realm, "SyntaxError", &format!("Failed to set the 'outerHTML' property on 'Element': The provided markup is invalid XML ({msg})."))
    })?;
    let replacement = parsed_nodes_for_insertion(n.doc, nodes);
    let next = with_doc(n.doc, |doc| doc.next_sibling(n.node));
    remove_node(realm, n);
    if let Some(replacement) = replacement {
        insert_node(realm, pref, replacement, next)?;
    } else if crate::shadow::has_pending_reactions() {
        rabbithole_js::request_post_native();
    }
    Ok(Value::Undefined)
}

fn e_inner_text_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "innerText")?;
    if n.doc == 0 {
        with_env(|env| env.settle_content_relevancy());
    }
    Ok(Value::str(&crate::inner_text::inner_text(n)))
}

/// `a.text`: the descendant text content.
fn a_text_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "text")?;
    Ok(Value::str(&with_doc(n.doc, |doc| doc.text_content(n.node))))
}

/// The rendered text fragment of `text`: text runs and a `<br>` for each
/// line break (CR LF, CR or LF), as new detached nodes.
fn rendered_text_fragment(doc: u32, text: &str) -> Vec<NodeRef> {
    with_doc(doc, |d| {
        let mut out = Vec::new();
        let mut run = String::new();
        let mut chars = text.chars().peekable();
        let flush = |run: &mut String, d: &mut Document, out: &mut Vec<NodeRef>| {
            if !run.is_empty() {
                let t = d.create_text(run);
                out.push(NodeRef { doc, node: t });
                run.clear();
            }
        };
        while let Some(c) = chars.next() {
            if c == '\r' || c == '\n' {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                flush(&mut run, d, &mut out);
                let br = d.create_element("br", vec![]);
                out.push(NodeRef { doc, node: br });
            } else {
                run.push(c);
            }
        }
        flush(&mut run, d, &mut out);
        out
    })
}

fn e_inner_text_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "innerText")?;
    // Only checked when the CSP list requires Trusted Types.
    let script = crate::csp::trusted_types_required() && with_doc(n.doc, |doc| doc.element(n.node).is_some_and(|el| el.ns == rabbithole_dom::Namespace::Html && el.tag == "script"));
    let text = if script {
        // [LegacyNullToEmptyString] (TrustedScript or DOMString).
        let v = if matches!(arg(args, 0).v(), V::Null) { Value::str("") } else { arg(args, 0) };
        crate::csp::trusted_string(realm, "TrustedScript", v, "HTMLScriptElement innerText")?
    } else {
        arg_null_to_empty(realm, args, 0)?
    };
    crate::agent::around_foreign_native(realm, &mut |realm| {
        let old = children_of(n);
        let added = rendered_text_fragment(n.doc, &text);
        with_doc(n.doc, |doc| {
            doc.clear_children(n.node);
            for a in &added {
                doc.append_child(n.node, a.node);
            }
        });
        node::record_child_list(realm, n, added, old);
        if n.doc == 0 {
            mark_dirty();
        }
        if crate::shadow::has_pending_reactions() {
            rabbithole_js::request_post_native();
        }
    });
    Ok(Value::Undefined)
}

/// Merge `text` with its next sibling when both are Text nodes.
fn merge_with_next_text(realm: &mut Realm, n: NodeRef) {
    let next = with_doc(n.doc, |doc| {
        let next = doc.next_sibling(n.node)?;
        match (&doc.node(n.node).data, &doc.node(next).data) {
            (NodeData::Text(a), NodeData::Text(b)) if !doc.is_cdata(n.node) && !doc.is_cdata(next) => Some((next, format!("{a}{b}"))),
            _ => None,
        }
    });
    if let Some((next, data)) = next {
        node::set_character_data(realm, n, &data);
        remove_node(realm, NodeRef { doc: n.doc, node: next });
    }
}

fn e_outer_text_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "outerText")?;
    let text = arg_null_to_empty(realm, args, 0)?;
    let parent = with_doc(n.doc, |doc| doc.parent(n.node));
    let Some(p) = parent else {
        return Err(crate::misc::dom_exception(realm, "NoModificationAllowedError", "Failed to set the 'outerText' property on 'HTMLElement': The element has no parent."));
    };
    let (next, previous) = with_doc(n.doc, |doc| (doc.next_sibling(n.node), doc.prev_sibling(n.node)));
    let mut nodes = rendered_text_fragment(n.doc, &text);
    if nodes.is_empty() {
        nodes.push(with_doc(n.doc, |d| NodeRef { doc: n.doc, node: d.create_text("") }));
    }
    let pref = NodeRef { doc: n.doc, node: p };
    for nn in nodes {
        insert_node(realm, pref, nn, Some(n.node))?;
    }
    remove_node(realm, n);
    if let Some(next) = next {
        if let Some(prev_of_next) = with_doc(n.doc, |doc| doc.prev_sibling(next)) {
            merge_with_next_text(realm, NodeRef { doc: n.doc, node: prev_of_next });
        }
    }
    if let Some(previous) = previous {
        merge_with_next_text(realm, NodeRef { doc: n.doc, node: previous });
    }
    if crate::shadow::has_pending_reactions() {
        rabbithole_js::request_post_native();
    }
    Ok(Value::Undefined)
}

fn e_insert_adjacent_html(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "insertAdjacentHTML")?;
    let pos = arg_str(realm, args, 0)?.to_ascii_lowercase();
    let html = crate::csp::trusted_string(realm, "TrustedHTML", arg(args, 1), "Element insertAdjacentHTML")?;
    // The context: the parent for beforebegin / afterend (which needs an
    // element-like parent), else the element; <html> parses as <body>.
    let context = match pos.as_str() {
        "beforebegin" | "afterend" => {
            let parent = with_doc(n.doc, |doc| doc.parent(n.node));
            match parent {
                Some(p) if p != Document::ROOT => NodeRef { doc: n.doc, node: p },
                _ => return Err(crate::misc::dom_exception(realm, "NoModificationAllowedError", "Failed to execute 'insertAdjacentHTML' on 'Element': The element has no parent.")),
            }
        }
        "afterbegin" | "beforeend" => n,
        _ => return Err(crate::misc::dom_exception(realm, "SyntaxError", "The value provided is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'.")),
    };
    let use_body = with_doc(n.doc, |doc| match doc.element(context.node) {
        Some(e) => e.tag.starts_with('#') || (doc.is_html && e.tag == "html" && e.ns == rabbithole_dom::Namespace::Html),
        None => true,
    });
    let context = if use_body { NodeRef { doc: n.doc, node: with_doc(n.doc, |doc| doc.create_element("body", vec![])) } } else { context };
    let nodes = match node::try_parse_html_into(context, &html) {
        Ok(n) => n,
        Err(msg) => return Err(crate::misc::dom_exception(realm, "SyntaxError", &format!("Failed to execute 'insertAdjacentHTML' on 'Element': The provided markup is invalid XML ({msg})."))),
    };
    if let Some(inserted) = parsed_nodes_for_insertion(n.doc, nodes) {
        insert_adjacent(realm, n, &pos, inserted)?;
    }
    Ok(Value::Undefined)
}

// Insert a parsed fragment in one operation so the CE reactions observe
// all of its siblings in the tree.
fn parsed_nodes_for_insertion(doc: u32, nodes: Vec<NodeRef>) -> Option<NodeRef> {
    if nodes.len() <= 1 {
        return nodes.into_iter().next();
    }
    let node = with_doc(doc, |doc| {
        let fragment = doc.create_element("#fragment", vec![]);
        for child in nodes {
            doc.append_child(fragment, child.node);
        }
        fragment
    });
    Some(NodeRef { doc, node })
}

fn insert_adjacent(realm: &mut Realm, n: NodeRef, pos: &str, inserted: NodeRef) -> JsResult<Value> {
    let (parent, next, first) = with_doc(n.doc, |doc| (doc.parent(n.node), doc.next_sibling(n.node), doc.first_child(n.node)));
    match pos {
        "beforebegin" => {
            if let Some(p) = parent {
                insert_node(realm, NodeRef { doc: n.doc, node: p }, inserted, Some(n.node))?;
            }
        }
        "afterbegin" => {
            insert_node(realm, n, inserted, first)?;
        }
        "beforeend" => {
            insert_node(realm, n, inserted, None)?;
        }
        "afterend" => {
            if let Some(p) = parent {
                insert_node(realm, NodeRef { doc: n.doc, node: p }, inserted, next)?;
            }
        }
        _ => return Err(crate::misc::dom_exception(realm, "SyntaxError", "The value provided is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'.")),
    }
    Ok(Value::Undefined)
}

fn e_insert_adjacent_element(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "insertAdjacentElement")?;
    let pos = arg_str(realm, args, 0)?.to_ascii_lowercase();
    let Some(el) = node_of(realm, &arg(args, 1)) else {
        return Err(realm.throw_type_error("parameter 2 is not of type 'Element'"));
    };
    insert_adjacent(realm, n, &pos, el)?;
    Ok(arg(args, 1))
}

fn e_insert_adjacent_text(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "insertAdjacentText")?;
    let pos = arg_str(realm, args, 0)?.to_ascii_lowercase();
    let text = arg_str(realm, args, 1)?;
    let t = with_doc(n.doc, |doc| NodeRef { doc: n.doc, node: doc.create_text(&text) });
    insert_adjacent(realm, n, &pos, t)
}

fn e_matches(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "matches")?;
    if args.is_empty() {
        return Err(realm.throw_type_error("Failed to execute 'matches': 1 argument required, but only 0 present."));
    }
    let selectors = realm.to_string(arg(args, 0))?;
    Ok(Value::Bool(node::element_matches(realm, n, selectors)?))
}

fn e_closest(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "closest")?;
    if args.is_empty() {
        return Err(realm.throw_type_error("Failed to execute 'closest': 1 argument required, but only 0 present."));
    }
    let selectors = realm.to_string(arg(args, 0))?;
    let list = node::parse_selectors(realm, selectors)?;
    let found = node::with_selector_scope(n, |doc, state| {
        let matcher = rabbithole_css::selector::SelectorMatcher::new(doc, state);
        let mut cur = Some(n.node);
        while let Some(c) = cur {
            match doc.element(c) {
                // Inclusive ancestor *elements* only: a fragment or shadow
                // root ends the walk.
                Some(e) if e.tag == "#fragment" || e.tag == "#shadow-root" => break,
                Some(_) if list.iter().any(|sel| matcher.matches(sel, c)) => return Some(c),
                _ => {}
            }
            cur = doc.parent(c);
        }
        None
    });
    Ok(wrap_opt(realm, n.doc, found))
}

// geometry ---------------------------------------------------------------------

pub(crate) fn node_rect(n: NodeRef) -> rabbithole_gfx::Rect {
    node_layout_rect(n, frame_id_of(n.doc)).unwrap_or_default()
}

fn node_layout_rect(n: NodeRef, frame: Option<u64>) -> Option<rabbithole_gfx::Rect> {
    if let Some(frame) = frame {
        return with_env(|env| env.frame_node_rect(frame, n.node));
    }
    if n.doc != 0 {
        return None;
    }
    with_env(|env| {
        env.ensure_layout();
        env.node_rect(n.node)
    })
}

pub(crate) fn dom_rect(realm: &mut Realm, x: f32, y: f32, w: f32, h: f32) -> Value {
    let factory = state().borrow().factories.get("rect").cloned();
    if let Some(f) = factory {
        if let Ok(v) = realm.call(f, Value::Undefined, &[Value::Number(x as f64), Value::Number(y as f64), Value::Number(w as f64), Value::Number(h as f64)]) {
            return v;
        }
    }
    let o = object_from(realm, vec![
        ("x", Value::Number(x as f64)),
        ("y", Value::Number(y as f64)),
        ("width", Value::Number(w as f64)),
        ("height", Value::Number(h as f64)),
        ("top", Value::Number(y.min(y + h) as f64)),
        ("left", Value::Number(x.min(x + w) as f64)),
        ("right", Value::Number(x.max(x + w) as f64)),
        ("bottom", Value::Number(y.max(y + h) as f64)),
    ]);
    if let V::Object(id) = o.v() {
        let p = proto("DOMRect");
        realm.obj_mut(id).set_proto(Some(p));
    }
    o
}

fn dom_rect_to_json(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = realm.new_object();
    for k in ["x", "y", "width", "height", "top", "left", "right", "bottom"] {
        let v = realm.get_str(this.clone(), k)?;
        realm.define_property(o, k, v, ALL);
    }
    Ok(Value::Object(o))
}

fn dom_rect_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let x = realm.to_number(arg(args, 0)).unwrap_or(0.0);
    let y = realm.to_number(arg(args, 1)).unwrap_or(0.0);
    let w = realm.to_number(arg(args, 2)).unwrap_or(0.0);
    let h = realm.to_number(arg(args, 3)).unwrap_or(0.0);
    Ok(dom_rect(realm, x as f32, y as f32, w as f32, h as f32))
}

fn e_get_bounding_client_rect(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "getBoundingClientRect")?;
    let r = if n.doc == 0 {
        with_env(|env| {
            env.ensure_layout();
            let rect = env.node_client_rect(n.node)?;
            let (sx, sy) = env.scroll();
            Some(rect.translate(-sx, -sy))
        })
    } else if let Some(frame) = frame_id_of(n.doc) {
        with_env(|env| env.frame_node_client_rect(frame, n.node))
    } else {
        None
    };
    // A boxless element returns the origin, including on a scrolled page.
    // Applying the viewport offset to a default document rect would instead
    // expose (-scrollX, -scrollY) for display:none and detached elements.
    let Some(r) = r else { return Ok(dom_rect(realm, 0.0, 0.0, 0.0, 0.0)); };
    Ok(dom_rect(realm, r.x, r.y, r.w, r.h))
}

fn e_get_client_rects(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "getClientRects")?;
    // No box (display:none, detached): an empty list. An inline element has
    // one rect per line, plus the blocks split out of it.
    let boxes = if n.doc == 0 {
        with_env(|env| {
            env.ensure_layout();
            let mut rects = env.node_client_rects(n.node);
            let (sx, sy) = env.scroll();
            for rect in &mut rects { *rect = rect.translate(-sx, -sy); }
            rects
        })
    } else if let Some(frame) = frame_id_of(n.doc) {
        with_env(|env| env.frame_node_client_rects(frame, n.node))
    } else {
        Vec::new()
    };
    let rects = boxes.into_iter().map(|r| dom_rect(realm, r.x, r.y, r.w, r.h)).collect();
    rect_list(realm, rects)
}

/// A `DOMRectList` of the given rects.
pub(crate) fn rect_list(realm: &mut Realm, rects: Vec<Value>) -> JsResult<Value> {
    let arr = realm.new_array_value(rects);
    let factory = state().borrow().factories.get("rectList").cloned();
    match factory {
        Some(f) => realm.call(f, Value::Undefined, &[arr]),
        None => Ok(arr),
    }
}

/// The effective `zoom` of an element: the CSSOM View lengths of an element
/// (offset*, client*, scroll*) are in its own unzoomed pixels.
fn element_zoom(n: NodeRef) -> f32 {
    if n.doc != 0 {
        return 1.0;
    }
    with_env(|env| env.computed_style(n.node)).map_or(1.0, |s| if s.effective_zoom > 0.0 { s.effective_zoom } else { 1.0 })
}

/// A length of the layout in the element's own pixels, whole. An element
/// that is not rendered measures zero: its zoom, which would take the styles
/// of all its ancestors, does not matter.
fn unzoomed_length(n: NodeRef, value: f32) -> f64 {
    if value == 0.0 { 0.0 } else { (value / element_zoom(n)).round() as f64 }
}

fn offset_size(n: NodeRef) -> (f32, f32) {
    let fragments = if n.doc == 0 { with_env(|env| env.node_fragments_size(n.node)) } else { None };
    fragments.unwrap_or_else(|| {
        let r = node_rect(n);
        (r.w, r.h)
    })
}

fn e_offset_width(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "offsetWidth")?;
    Ok(Value::Number(unzoomed_length(n, offset_size(n).0)))
}

fn e_offset_height(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "offsetHeight")?;
    Ok(Value::Number(unzoomed_length(n, offset_size(n).1)))
}

/// Report the offset parent in a tree scope reachable from the original
/// element. A slotted element's layout can still use the foreign scope.
fn offset_parent_of(n: NodeRef) -> Option<NodeId> {
    if n.doc != 0 {
        // Script-created / frame documents: no styles here, the body.
        return with_doc(n.doc, |doc| {
            let mut cur = doc.parent(n.node);
            while let Some(p) = cur {
                if doc.is_element(p, "body") {
                    return Some(p);
                }
                cur = doc.parent(p);
            }
            None
        });
    }
    let mut parent = layout_offset_parent(n.node);
    while let Some(p) = parent {
        let visible = with_doc(0, |doc| doc.containing_shadow_root(p).is_none_or(|root| {
            doc.is_shadow_including_inclusive_ancestor(root, n.node)
        }));
        if visible {
            return Some(p);
        }
        parent = layout_offset_parent(p);
    }
    None
}

/// Resolve the layout offset parent before filtering out a foreign shadow
/// tree. Viewport-fixed ancestors end the chain at the document origin.
fn layout_offset_parent(node: NodeId) -> Option<NodeId> {
    use rabbithole_style::Position;
    let style = |id: NodeId| with_env(|env| env.computed_style(id));
    let me = style(node)?;
    let fixed = me.position == Position::Fixed;
    let (no_parent, mut cur) = with_doc(0, |doc| {
        let no_parent = doc.child_elements(Document::ROOT).next() == Some(node) || doc.is_element(node, "body")
            || (fixed && doc.top_layer.contains(&node));
        (no_parent, doc.flat_parent(node))
    });
    if no_parent || me.display.is_none() {
        return None;
    }
    let positioned = me.position != Position::Static;
    let mut fixed_zoom_parent = None;
    while let Some(p) = cur {
        let (tag, next, top_layer_boundary) = with_doc(0, |doc| {
            (doc.tag(p).map(|t| t.to_ascii_lowercase()), doc.flat_parent(p), fixed && doc.top_layer.contains(&p))
        });
        let Some(tag) = tag else {
            cur = next;
            continue;
        };
        if fixed {
            if let Some(s) = style(p).filter(|s| s.display != rabbithole_style::Display::Contents) {
                if s.establishes_fixed_containing_block() {
                    return Some(fixed_zoom_parent.unwrap_or(p));
                }
                // A fixed box with no fixed containing block still has no
                // offset parent. Defer the zoom result until we find one.
                if s.effective_zoom != me.effective_zoom {
                    fixed_zoom_parent.get_or_insert(p);
                }
            }
            if top_layer_boundary {
                return None;
            }
        } else if tag == "body" || style(p).is_some_and(|s| s.display != rabbithole_style::Display::Contents
            && (s.establishes_abs_containing_block() || s.effective_zoom != me.effective_zoom))
            || (!positioned && matches!(tag.as_str(), "td" | "th" | "table"))
        {
            return Some(p);
        }
        cur = next;
    }
    None
}

/// `offsetLeft` / `offsetTop` origin: the offsetParent's padding edge, or
/// the document origin for no offsetParent and for a static body (as in
/// browsers: an element in the body is offset from the page, body margin
/// included).
fn offset_origin(n: NodeRef, parent: Option<NodeId>) -> (f32, f32) {
    let Some(p) = parent else { return (0.0, 0.0) };
    let pr = NodeRef { doc: n.doc, node: p };
    if n.doc != 0 {
        let r = node_rect(pr);
        return (r.x, r.y);
    }
    let style = with_env(|env| env.computed_style(p));
    let is_body = with_doc(0, |doc| doc.is_element(p, "body"));
    match style {
        Some(s) if is_body && s.position == rabbithole_style::Position::Static => (0.0, 0.0),
        Some(s) => {
            // CSSOM View describes a padding edge. For a positioned,
            // non-atomic inline, browsers use its first outer border edge.
            if s.display == rabbithole_style::Display::Inline {
                if let Some(r) = with_env(|env| env.first_inline_box(p)) {
                    return (r.x, r.y);
                }
            }
            let r = node_rect(pr);
            (r.x + s.border_width.left, r.y + s.border_width.top)
        }
        None => (0.0, 0.0),
    }
}

fn is_body(n: NodeRef) -> bool {
    with_doc(n.doc, |doc| doc.is_element(n.node, "body"))
}

/// CSSOM offsets include positioning but ignore CSS transforms and the
/// translation of a scroll container's contents. Sizes still use node_rect.
fn offset_position(n: NodeRef) -> (f32, f32) {
    // A missing box must stay at zero even inside a scrolled or positioned
    // container. A real box with zero width and height still has a position.
    let frame = frame_id_of(n.doc);
    let Some(mut r) = node_layout_rect(n, frame) else { return (0.0, 0.0) };
    // A sticky box is where the scroll position puts it: apply a pending
    // scroll anchoring adjustment first, as reading that position does.
    if n.doc == 0 && with_env(|env| env.computed_style(n.node)).is_some_and(|s| s.position == rabbithole_style::Position::Sticky) {
        with_env(|env| env.scroll_settled());
        r = node_layout_rect(n, frame).unwrap_or(r);
    }
    let parent = offset_parent_of(n);
    let (ox, oy) = offset_origin(n, parent);
    let (dx, dy) = with_env(|env| env.offset_adjustment(frame, n.node, parent));
    (r.x - ox + dx, r.y - oy + dy)
}

fn e_offset_top(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "offsetTop")?;
    if is_body(n) {
        return Ok(Value::Number(0.0));
    }
    Ok(Value::Number(unzoomed_length(n, offset_position(n).1)))
}

fn e_offset_left(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "offsetLeft")?;
    if is_body(n) {
        return Ok(Value::Number(0.0));
    }
    Ok(Value::Number(unzoomed_length(n, offset_position(n).0)))
}

fn e_offset_parent(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "offsetParent")?;
    let frame = frame_id_of(n.doc);
    if (n.doc != 0 && frame.is_none()) || !with_env(|env| env.has_offset_box(frame, n.node)) {
        return Ok(Value::Null);
    }
    let p = offset_parent_of(n);
    Ok(wrap_opt(realm, n.doc, p))
}

fn client_size(n: NodeRef) -> (f32, f32) {
    let r = node_rect(n);
    if r.w == 0.0 && r.h == 0.0 {
        return (0.0, 0.0); // (Also an element without a box: no styles needed.)
    }
    let (bw, bh) = if n.doc == 0 {
        with_env(|env| {
            let bars = env.scrollbar_space(n.node);
            env.computed_style(n.node)
                // A table's box is its wrapper: it has no border of its own.
                .filter(|s| !matches!(s.display, rabbithole_style::Display::Table | rabbithole_style::Display::InlineTable))
                .map(|s| (s.border_width.left + s.border_width.right + bars.0, s.border_width.top + s.border_width.bottom + bars.1))
                .unwrap_or((0.0, 0.0))
        })
    } else {
        (0.0, 0.0)
    };
    ((r.w - bw).max(0.0), (r.h - bh).max(0.0))
}

/// `document.scrollingElement` (CSSOM View): `<html>` in standards mode; in
/// quirks mode `<body>`, unless that is potentially scrollable (it and the
/// root both have an overflow other than `visible`: its own overflow is then
/// not the viewport's), when there is none.
pub(crate) fn scrolling_element(d: u32) -> Option<NodeId> {
    let (root, body, quirks) = with_doc(d, |doc| (doc.child_elements(Document::ROOT).next(), doc.body(), doc.quirks_mode == rabbithole_dom::QuirksMode::Quirks));
    if !quirks {
        return root;
    }
    let body = body?;
    let style_of = |id: NodeId| with_env(|env| match d {
        0 => env.computed_style(id),
        _ => frame_id_of(d).and_then(|f| env.frame_computed_style(f, id)),
    });
    use rabbithole_style::Overflow;
    // The body's overflow is the viewport's unless the root's is not
    // `visible` (CSS Overflow 3 "overflow propagation"); then the body is
    // potentially scrollable when it is a scroll container (`clip` is not).
    let root_not_visible = root.and_then(style_of).is_some_and(|s| s.overflow_x != Overflow::Visible || s.overflow_y != Overflow::Visible);
    let body_scrolls = style_of(body).is_some_and(|s| {
        let container = |o: Overflow| !matches!(o, Overflow::Visible | Overflow::Clip);
        container(s.overflow_x) || container(s.overflow_y)
    });
    if root_not_visible && body_scrolls {
        return None;
    }
    Some(body)
}

/// The element whose `scrollTop`/`scrollLeft` are the document's scroll
/// position (CSSOM View `scrollingElement`).
fn is_document_scroller(n: NodeRef) -> bool {
    n.doc == 0 && scrolling_element(0) == Some(n.node)
}

/// Does `clientWidth` / `clientHeight` of `n` report the viewport (CSSOM
/// View: the root element, or the body in quirks mode)?
fn is_viewport_client(n: NodeRef) -> bool {
    n.doc == 0
        && with_doc(0, |doc| {
            if doc.quirks_mode == rabbithole_dom::QuirksMode::Quirks {
                doc.is_element(n.node, "body")
            } else {
                doc.is_element(n.node, "html")
            }
        })
}

/// A non-replaced `display: inline` element: its CSS layout box is an
/// inline box, for which `clientWidth` / `clientHeight` are zero (CSSOM
/// View).
fn is_plain_inline_box(n: NodeRef) -> bool {
    n.doc == 0
        && with_env(|env| env.computed_style(n.node)).is_some_and(|s| {
            matches!(s.display, rabbithole_style::Display::Inline)
                || s.display_text().is_some_and(|(_, text)| text == "inline list-item")
        })
        && with_doc(0, |doc| {
            !["img", "video", "canvas", "iframe", "embed", "object", "svg", "audio", "input", "textarea", "select", "button", "meter", "progress", "br", "wbr", "image"]
                .iter()
                .any(|t| doc.is_element(n.node, t))
        })
}

fn e_client_width(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "clientWidth")?;
    Ok(Value::Number(client_length(n, false)))
}

/// `clientWidth` / `clientHeight` (`vertical`).
fn client_length(n: NodeRef, vertical: bool) -> f64 {
    let pick = |(w, h): (f32, f32)| if vertical { h } else { w };
    if is_viewport_client(n) {
        return pick(with_env(|env| {
            let ((w, h), bars) = (env.viewport(), env.scrollbar_space(Document::ROOT));
            (w - bars.0, h - bars.1)
        })).round() as f64;
    }
    let size = pick(client_size(n));
    if size == 0.0 || is_plain_inline_box(n) {
        return 0.0;
    }
    unzoomed_length(n, size)
}

/// The padding box in viewport coordinates, as observers.js works it out:
/// the painted border box less the borders, scaled as it is. Main document.
pub(crate) fn padding_box(n: NodeRef) -> [f64; 4] {
    let r = with_env(|env| {
        env.ensure_layout();
        let (sx, sy) = env.scroll();
        env.node_client_rect(n.node).map(|r| r.translate(-sx, -sy)).unwrap_or_default()
    });
    let (x, y, w, h) = (r.x as f64, r.y as f64, r.w as f64, r.h as f64);
    let size = offset_size(n);
    let (ow, oh) = (unzoomed_length(n, size.0), unzoomed_length(n, size.1));
    let scale = |painted: f64, own: f64| if own > 0.0 && painted > 0.0 { painted / own } else { 1.0 };
    let (sx, sy) = (scale(w, ow), scale(h, oh));
    let (cl, ct) = (border_length(n, false), border_length(n, true));
    let or = |v: f64, other: f64| if v != 0.0 { v } else { other };
    let (cw, ch) = (or(client_length(n, false), ow - 2.0 * cl), or(client_length(n, true), oh - 2.0 * ct));
    [x + cl * sx, y + ct * sy, x + (cl + cw) * sx, y + (ct + ch) * sy]
}

fn e_client_height(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "clientHeight")?;
    Ok(Value::Number(client_length(n, true)))
}

/// `__rhNative.layoutSize(el)`: the untransformed border-box size of the
/// element's first box in CSS pixels as `[width, height]`, or `null` when it
/// has no box (ResizeObserver measures layout, not painted, sizes).
pub(crate) fn layout_size_native(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Null) };
    let frame = frame_id_of(n.doc);
    match node_layout_rect(n, frame) {
        Some(r) => Ok(realm.new_array_value(vec![Value::Number(r.w as f64), Value::Number(r.h as f64)])),
        None => Ok(Value::Null),
    }
}

/// `clientLeft` / `clientTop`: the width of the left / top border (zero for
/// boxes that generate none, inline boxes and the document's scrolling element).
fn client_border(realm: &mut Realm, this: &Value, name: &str, top: bool) -> JsResult<Value> {
    let n = this_node(realm, this, name)?;
    Ok(Value::Number(border_length(n, top)))
}

fn border_length(n: NodeRef, top: bool) -> f64 {
    if n.doc != 0 || is_document_scroller(n) {
        return 0.0;
    }
    let width = with_env(|env| {
        env.computed_style(n.node)
            .filter(|s| !matches!(s.display, rabbithole_style::Display::Inline | rabbithole_style::Display::None | rabbithole_style::Display::Contents | rabbithole_style::Display::Table | rabbithole_style::Display::InlineTable))
            .map(|s| if top { s.border_width.top } else { s.border_width.left })
            .unwrap_or(0.0)
    });
    width.floor() as f64
}

fn e_client_top(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    client_border(realm, &this, "clientTop", true)
}

fn e_client_left(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    client_border(realm, &this, "clientLeft", false)
}

/// Scroll size of an element: the document's for `<html>` (infinite
/// scroll checks `scrollTop + clientHeight >= scrollHeight`), the
/// scrollable overflow for scroll containers, else the padding box.
fn scroll_size(n: NodeRef) -> (f32, f32) {
    if n.doc == 0 {
        let is_html = is_document_scroller(n);
        let size = with_env(|env| if is_html { env.document_scroll_size() } else { env.element_scroll(n.node).map(|(_, s)| s) });
        if let Some(s) = size {
            // A table's box is its wrapper, whose scrolling area includes
            // the table's own border.
            let table = with_env(|env| env.computed_style(n.node)).is_some_and(|st| matches!(st.display, rabbithole_style::Display::Table | rabbithole_style::Display::InlineTable));
            if table {
                let r = node_rect(n);
                return (s.0.max(r.w), s.1.max(r.h));
            }
            return s;
        }
    }
    let r = node_rect(n);
    (r.w, r.h)
}

/// Scroll offset of an element's scroll container, from layout (what the
/// user scrolled with the wheel too).
fn element_scroll_offset(n: NodeRef) -> Option<(f32, f32)> {
    if n.doc != 0 {
        return None;
    }
    with_env(|env| env.element_scroll_offset(n.node))
}

/// Scroll an element; a moved container re-runs observers (its `scroll`
/// event follows from the embedder's next frame in browsers; observers
/// must see the new position).
fn set_element_scroll(realm: &mut Realm, this: &Value, n: NodeRef, x: Option<f64>, y: Option<f64>) {
    let cur = element_scroll_offset(n);
    let moved = match cur {
        Some((cx, cy)) => with_env(|env| env.set_element_scroll(n.node, x.map(|v| v as f32).unwrap_or(cx), y.map(|v| v as f32).unwrap_or(cy))),
        None => false,
    };
    if moved {
        state().borrow_mut().render.invalidate();
    } else if cur.is_none() {
        // No box (or no layout support): remember the values.
        if let V::Object(w) = this.v() {
            if let Some(x) = x {
                set_hidden(realm, w, "__scrollLeft", Value::Number(x.max(0.0)));
            }
            if let Some(y) = y {
                set_hidden(realm, w, "__scrollTop", Value::Number(y.max(0.0)));
            }
        }
    }
}

fn e_scroll_width(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "scrollWidth")?;
    let size = scroll_size(n).0;
    Ok(Value::Number(if is_document_scroller(n) { size.round() as f64 } else { unzoomed_length(n, size) }))
}

fn e_scroll_height(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "scrollHeight")?;
    let size = scroll_size(n).1;
    Ok(Value::Number(if is_document_scroller(n) { size.round() as f64 } else { unzoomed_length(n, size) }))
}

/// A layout length as the double the author wrote (not its f32 neighbour).
pub(crate) fn exact(v: f32) -> f64 {
    format!("{v}").parse().unwrap_or(v as f64)
}

/// The scroll origin is +0 in CSSOM even on a reversed physical axis.
fn unzoomed_scroll_offset(n: NodeRef, value: f32) -> f64 {
    if value == 0.0 { 0.0 } else { (value / element_zoom(n)) as f64 }
}

fn e_scroll_top_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "scrollTop")?;
    if is_document_scroller(n) {
        return Ok(Value::Number(exact(with_env(|env| env.scroll_settled().1))));
    }
    if let Some((_, y)) = element_scroll_offset(n) {
        return Ok(Value::Number(unzoomed_scroll_offset(n, y)));
    }
    let V::Object(w) = this.v() else { unreachable!() };
    let v = get_hidden(realm, w, "__scrollTop");
    Ok(if v.is_undefined() { Value::Number(0.0) } else { v })
}

/// A scroll position from script: NaN and the infinities are 0 (CSSOM View
/// §3.1, "normalize non-finite values").
fn finite_scroll(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

fn e_scroll_top_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "scrollTop")?;
    let v = finite_scroll(realm.to_number(arg(args, 0))?);
    with_scroll_behavior(ScrollBehavior::Auto, || {
        if is_document_scroller(n) {
            with_env(|env| {
                let (x, _) = env.scroll();
                env.set_scroll(x, v as f32);
            });
        } else {
            set_element_scroll(realm, &this, n, None, Some(v * f64::from(element_zoom(n))));
        }
    });
    Ok(Value::Undefined)
}

fn e_scroll_left_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "scrollLeft")?;
    if is_document_scroller(n) {
        return Ok(Value::Number(exact(with_env(|env| env.scroll_settled().0))));
    }
    if let Some((x, _)) = element_scroll_offset(n) {
        return Ok(Value::Number(unzoomed_scroll_offset(n, x)));
    }
    let V::Object(w) = this.v() else { unreachable!() };
    let v = get_hidden(realm, w, "__scrollLeft");
    Ok(if v.is_undefined() { Value::Number(0.0) } else { v })
}

fn e_scroll_left_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "scrollLeft")?;
    let v = finite_scroll(realm.to_number(arg(args, 0))?);
    with_scroll_behavior(ScrollBehavior::Auto, || {
        if is_document_scroller(n) {
            with_env(|env| {
                let (_, y) = env.scroll();
                env.set_scroll(v as f32, y);
            });
        } else {
            set_element_scroll(realm, &this, n, Some(v * f64::from(element_zoom(n))), None);
        }
    });
    Ok(Value::Undefined)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScrollAncestors {
    All,
    Nearest,
    IfNeeded,
}

fn e_scroll_into_view(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "scrollIntoView")?;
    // ScrollIntoViewOptions: block "start" / inline "nearest" by default;
    // `false` is block "end".
    let (mut block, mut inline) = ("start".to_string(), "nearest".to_string());
    let mut ancestors = ScrollAncestors::All;
    let mut behavior = ScrollBehavior::Auto;
    match args.first().map(Value::v) {
        Some(V::Bool(false)) => block = "end".into(),
        Some(v) if v.is_object() => {
            let o = v.to_value();
            behavior = scroll_behavior_member(realm, &o)?;
            for key in ["block", "container", "inline"] {
                let Some(s) = dict_str(realm, &o, key)? else { continue };
                if key == "container" {
                    ancestors = match s.as_str() {
                        "nearest" => ScrollAncestors::Nearest,
                        "all" => ScrollAncestors::All,
                        _ => return Err(realm.throw_type_error("Invalid ScrollIntoViewContainer")),
                    };
                } else {
                    if !matches!(s.as_str(), "start" | "center" | "end" | "nearest") {
                        return Err(realm.throw_type_error(&format!("Failed to execute 'scrollIntoView' on 'Element': The provided value '{s}' is not a valid enum value of type ScrollLogicalPosition.")));
                    }
                    if key == "block" { block = s } else { inline = s }
                }
            }
        }
        _ => {}
    }
    with_scroll_behavior(behavior, || {
        with_env(|env| env.scroll_preview(true));
        scroll_into_view(n, &block, &inline, ancestors);
        if n.doc == 0 {
            with_env(|env| env.scrolled_into_view(n.node));
        }
        with_env(|env| env.scroll_preview(false));
    });
    Ok(Value::Undefined)
}

/// Contents hidden by `content-visibility: hidden` cannot be scrolled to (CSS
/// Contain 2 §4); those `auto` skips are laid out for it.
pub(crate) fn hidden_contents(node: NodeId) -> bool {
    with_env(|env| {
        let mut cur = env.doc().flat_parent(node);
        while let Some(a) = cur {
            if env.computed_style(a).is_some_and(|s| s.skips_contents() && !s.content_visibility_auto) {
                return true;
            }
            cur = env.doc().flat_parent(a);
        }
        false
    })
}

fn scroll_into_view(n: NodeRef, block: &str, inline: &str, ancestors: ScrollAncestors) {
    let only_if_needed = ancestors == ScrollAncestors::IfNeeded;
    if n.doc != 0 || !with_doc(0, |doc| doc.is_connected(n.node)) {
        return;
    }
    if hidden_contents(n.node) {
        return;
    }
    // The new offset along one axis of a scrollport [lo, hi) for a target
    // [t0, t1) (all in the same coordinates), from the current offset.
    let aligned = |cur: f32, lo: f32, hi: f32, t0: f32, t1: f32, how: &str, flip: bool| {
        if only_if_needed && t0 >= lo && t1 <= hi {
            return cur;
        }
        let how = match (how, flip) {
            ("start", true) => "end",
            ("end", true) => "start",
            (h, _) => h,
        };
        // Layout positions carry float noise: an offset a hair away from a whole pixel is that pixel.
        let unit = |v: f32| if (v - v.round()).abs() < 0.001 { v.round() } else { v };
        match how {
            "start" => unit(cur + (t0 - lo)),
            "end" => unit(cur + (t1 - hi)),
            "center" => unit(cur + ((t0 + t1) / 2.0 - (lo + hi) / 2.0)),
            _ => {
                // nearest: no change when the target is inside; otherwise
                // align the edge it overflows on (the start for a target
                // larger than the scrollport).
                if (t0 >= lo && t1 <= hi) || (t0 < lo && t1 > hi) {
                    cur
                } else if (t0 < lo) == (t1 - t0 <= hi - lo) {
                    unit(cur + (t0 - lo))
                } else {
                    unit(cur + (t1 - hi))
                }
            }
        }
    };
    // Scroll Snap §4 and §5: these insets apply to scrollIntoView
    // even when snapping is disabled.
    let [mt, mr, mb, ml] = with_env(|env| env.computed_style(n.node))
        .and_then(|s| s.rare.as_ref()?.scroll().map(|e| e.margin))
        .unwrap_or_default();
    let viewing_region = |style: Option<&rabbithole_style::ComputedStyle>, x: f32, y: f32, w: f32, h: f32| {
        let edges = style.and_then(|s| s.rare.as_ref()?.scroll());
        let pad = |i: usize, base| edges.and_then(|e| e.padding[i].resolve(base)).unwrap_or(0.0).max(0.0);
        let (lo_x, lo_y) = (x + pad(3, w), y + pad(0, h));
        let hi_x = (x + w - pad(1, w)).max(lo_x);
        let hi_y = (y + h - pad(2, h)).max(lo_y);
        (lo_x, lo_y, hi_x, hi_y)
    };
    // Scrolling boxes from the innermost out, then the viewport.
    let mut cur = with_doc(0, |doc| doc.flat_parent(n.node));
    while let Some(p) = cur {
        if p == rabbithole_dom::Document::ROOT {
            break;
        }
        cur = with_doc(0, |doc| doc.flat_parent(p));
        if with_doc(0, |doc| doc.is_element(p, "html") || doc.is_element(p, "body")) {
            continue;
        }
        let Some(s) = with_env(|env| env.computed_style(p)) else { continue };
        // Query layout only for potential scroll containers. An inline
        // with overflow:hidden need not generate a scrolling box.
        use rabbithole_style::Overflow::{Auto, Hidden, Scroll};
        if matches!(s.overflow_x, Scroll | Auto | Hidden) || matches!(s.overflow_y, Scroll | Auto | Hidden) {
            let Some((pr, (sx, sy))) = with_env(|env| env.element_scrollport(p)) else { continue };
            // A sticky box between the target and this scroller is stuck
            // in view (its layout rect does not show that): leave it.
            let stuck = {
                let mut c = Some(n.node);
                let mut found = false;
                while let Some(x) = c {
                    if x == p {
                        break;
                    }
                    if with_env(|env| env.computed_style(x)).map(|s| s.position == rabbithole_style::Position::Sticky).unwrap_or(false) {
                        found = true;
                        break;
                    }
                    c = with_doc(0, |doc| doc.flat_parent(x));
                }
                found
            };
            if !stuck {
                let t = node_rect(n);
                let (cw, ch) = (pr.w, pr.h);
                let (lo_x, lo_y, hi_x, hi_y) = viewing_region(Some(&s), pr.x, pr.y, cw, ch);
                let vertical = !matches!(s.writing_mode, rabbithole_style::WritingMode::HorizontalTb);
                let rtl = s.direction == rabbithole_style::Direction::Rtl;
                let (bx, by) = if vertical { (block, inline) } else { (inline, block) };
                let flip_x = if vertical { s.writing_mode == rabbithole_style::WritingMode::VerticalRl } else { rtl };
                let flip_y = vertical && (rtl != (s.writing_mode == rabbithole_style::WritingMode::SidewaysLr));
                let nx = aligned(sx, lo_x, hi_x, t.x - ml, t.x + t.w + mr, bx, flip_x);
                let ny = aligned(sy, lo_y, hi_y, t.y - mt, t.y + t.h + mb, by, flip_y);
                with_env(|env| env.set_element_scroll(p, nx, ny));
            }
            if ancestors == ScrollAncestors::Nearest {
                return;
            }
        }
    }
    let t = node_rect(n);
    // Of a page zoomed with two fingers the screen shows a part: that is what
    // the target must be brought into.
    let (scale, ox, oy) = with_env(|env| env.visual_viewport());
    let zoomed = scale > 1.0;
    let mut stuck = false;
    let mut c = Some(n.node);
    while let Some(x) = c {
        // (A fixed box positioned against its default anchor can move with the document.)
        if with_env(|env| env.computed_style(x)).map(|s| s.position == rabbithole_style::Position::Sticky || s.position == rabbithole_style::Position::Fixed && !(s.needs_anchor_layout() && s.references_default_anchor())).unwrap_or(false) {
            // Stuck / fixed in the layout viewport already.
            stuck = true;
            break;
        }
        c = with_doc(0, |doc| doc.flat_parent(x));
    }
    if stuck && !zoomed {
        return;
    }
    // (Where such a box shows, not where the flow has it.)
    let t = if stuck { with_env(|env| env.node_client_rect(n.node)).unwrap_or(t) } else { t };
    // The viewport uses the root element's padding, never the body's.
    let root = with_doc(0, |doc| doc.html_element());
    with_env(|env| {
        let (vw, vh) = env.viewport();
        let (sx, sy) = env.scroll();
        let style = root.and_then(|id| env.computed_style(id));
        // Where the screen is in the document, and its size there.
        let (at_x, at_y) = (sx + ox, sy + oy);
        let (lo_x, lo_y, hi_x, hi_y) = viewing_region(style.as_deref(), at_x, at_y, vw / scale, vh / scale);
        // A vertical root's block axis is x (mirrored in `vertical-rl`).
        let mode = style.as_deref().map(|s| s.writing_mode).filter(|m| m.is_vertical());
        let (bx, by) = if mode.is_some() { (block, inline) } else { (inline, block) };
        let flip_x = mode == Some(rabbithole_style::WritingMode::VerticalRl);
        // Focus on a zoomed page moves the screen no further than it must
        // when it shows a part of the target.
        let how = |given, lo, hi, t0, t1| if zoomed && only_if_needed && t0 < hi && t1 > lo { "nearest" } else { given };
        let (x0, x1, y0, y1) = (t.x - ml, t.x + t.w + mr, t.y - mt, t.y + t.h + mb);
        // (The embedder clamps to the scroll range.)
        let nx = aligned(at_x, lo_x, hi_x, x0, x1, how(bx, lo_x, hi_x, x0, x1), flip_x);
        let ny = aligned(at_y, lo_y, hi_y, y0, y1, how(by, lo_y, hi_y, y0, y1), false);
        let (nx, ny) = env.show_from(nx, ny);
        if stuck {
            return;
        }
        if !only_if_needed || (nx, ny) != (sx, sy) {
            env.set_scroll(nx, ny);
        }
    });
}

/// The arguments of `scroll()` / `scrollTo()` / `scrollBy()`: either one
/// `ScrollToOptions` dictionary or the two numbers x and y (CSSOM View
/// §Extensions to the Element Interface). A single argument that is not
/// undefined, null or an object is not a dictionary: TypeError.
pub(crate) fn scroll_to_args(realm: &mut Realm, args: &[Value]) -> JsResult<(Option<f64>, Option<f64>, ScrollBehavior)> {
    match args.len() {
        0 => Ok((None, None, ScrollBehavior::Auto)),
        1 => {
            let v = &args[0];
            if v.is_nullish() {
                return Ok((None, None, ScrollBehavior::Auto));
            }
            if !v.is_object() {
                return Err(realm.throw_type_error("Failed to execute 'scroll' : parameter 1 ('options') is not of type 'ScrollToOptions'."));
            }
            // Dictionary members are read in lexicographic order.
            let behavior = scroll_behavior_member(realm, v)?;
            let x = realm.get_str(v.clone(), "left")?;
            let y = realm.get_str(v.clone(), "top")?;
            let x = if x.is_undefined() { None } else { Some(finite_scroll(realm.to_number(x)?)) };
            let y = if y.is_undefined() { None } else { Some(finite_scroll(realm.to_number(y)?)) };
            Ok((x, y, behavior))
        }
        _ => {
            let x = realm.to_number(arg(args, 0))?;
            let y = realm.to_number(arg(args, 1))?;
            Ok((Some(finite_scroll(x)), Some(finite_scroll(y)), ScrollBehavior::Auto))
        }
    }
}

/// The `behavior` member of a `ScrollOptions` dictionary: `auto`, `instant`
/// or `smooth`; anything else is a TypeError.
pub(crate) fn scroll_behavior_member(realm: &mut Realm, dict: &Value) -> JsResult<ScrollBehavior> {
    Ok(match dict_str(realm, dict, "behavior")?.as_deref() {
        None | Some("auto") => ScrollBehavior::Auto,
        Some("instant") => ScrollBehavior::Instant,
        Some("smooth") => ScrollBehavior::Smooth,
        Some(other) => {
            return Err(realm.throw_type_error(&format!("The provided value '{other}' is not a valid enum value of type ScrollBehavior.")));
        }
    })
}

/// Run a script scroll with `behavior`, then go back to instant scrolls.
pub(crate) fn with_scroll_behavior<R>(behavior: ScrollBehavior, f: impl FnOnce() -> R) -> R {
    with_env(|env| env.set_scroll_behavior(behavior));
    let r = f();
    with_env(|env| env.set_scroll_behavior(ScrollBehavior::Instant));
    r
}

fn e_scroll_to(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "scrollTo")?;
    let (x, y, behavior) = scroll_to_args(realm, args)?;
    with_scroll_behavior(behavior, || {
        if is_document_scroller(n) {
            with_env(|env| {
                let (cx, cy) = env.scroll();
                env.set_scroll(x.map(|v| v as f32).unwrap_or(cx), y.map(|v| v as f32).unwrap_or(cy));
            });
        } else {
            let z = f64::from(element_zoom(n));
            set_element_scroll(realm, &this, n, x.map(|v| v * z), y.map(|v| v * z));
        }
    });
    Ok(Value::Undefined)
}

fn e_scroll_by(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "scrollBy")?;
    let (x, y, behavior) = scroll_to_args(realm, args)?;
    with_scroll_behavior(behavior, || {
        if is_document_scroller(n) {
            with_env(|env| {
                let (cx, cy) = env.scroll();
                env.set_scroll_relative(true);
                env.set_scroll(cx + x.unwrap_or(0.0) as f32, cy + y.unwrap_or(0.0) as f32);
                env.set_scroll_relative(false);
            });
        } else if let Some((cx, cy)) = element_scroll_offset(n) {
            let z = f64::from(element_zoom(n));
            with_env(|env| env.set_scroll_relative(true));
            set_element_scroll(realm, &this, n, Some(cx as f64 + x.unwrap_or(0.0) * z), Some(cy as f64 + y.unwrap_or(0.0) * z));
            with_env(|env| env.set_scroll_relative(false));
        }
    });
    Ok(Value::Undefined)
}

/// Is `n` a focusable area (HTML "focusable area"; rendering aside)?
fn focusable_element(doc: &rabbithole_dom::Document, n: NodeId) -> bool {
    use rabbithole_dom::Namespace;
    let Some(el) = doc.element(n) else { return false };
    if doc.is_inert(n) || el.ns == Namespace::Html
        && matches!(el.tag.as_str(), "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset")
        && doc.form_control_disabled(n) {
        return false;
    }
    // Non-rendered SVG containers (and their content) never get focus.
    if el.ns == Namespace::Svg {
        let mut cur = Some(n);
        while let Some(a) = cur {
            let Some(e) = doc.element(a).filter(|e| e.ns == Namespace::Svg) else { break };
            if matches!(e.tag.as_str(), "defs" | "symbol" | "clipPath" | "clippath" | "mask" | "marker" | "pattern" | "linearGradient" | "lineargradient" | "radialGradient" | "radialgradient" | "filter") {
                return false;
            }
            cur = doc.parent(a);
        }
    }
    // (Editable content keeps focus() working for editing: in design mode
    // and inside editing hosts the editing code places the caret.)
    if doc.explicit_tab_index(n).is_some() || doc.design_mode {
        return true;
    }
    let mut cur = doc.parent(n);
    while let Some(a) = cur {
        if let Some(v) = doc.attr(a, "contenteditable") {
            if v.eq_ignore_ascii_case("false") {
                break;
            }
            return true;
        }
        cur = doc.parent(a);
    }
    match (&el.ns, el.tag.as_str()) {
        (Namespace::Html, "a" | "area") => el.attr("href").is_some(),
        (Namespace::Html, "button" | "select" | "textarea" | "iframe" | "frame" | "embed" | "object") => true,
        (Namespace::Html, "input") => !el.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")),
        (Namespace::Html, "summary") => doc.parent(n).is_some_and(|p| doc.is_element(p, "details") && doc.child_elements(p).find(|&c| doc.is_element(c, "summary")) == Some(n)),
        (Namespace::Html, "audio" | "video") => el.attr("controls").is_some(),
        (Namespace::Svg, "a") => el.attr("href").is_some() || el.attr("xlink:href").is_some(),
        _ => el.attr("contenteditable").is_some_and(|v| !v.eq_ignore_ascii_case("false")),
    }
}

/// The shadow root of `n` when it delegates focus.
fn delegating_root(doc: &rabbithole_dom::Document, n: NodeId) -> Option<NodeId> {
    let root = doc.shadow_root(n)?;
    doc.shadow_info.get(&root).filter(|i| i.delegates_focus).map(|_| root)
}

/// Is `n` a shadow-including ancestor of `of`?
fn shadow_including_ancestor(doc: &rabbithole_dom::Document, n: NodeId, of: NodeId) -> bool {
    let mut cur = Some(of);
    while let Some(c) = cur {
        if c == n {
            return true;
        }
        cur = doc.parent(c).or_else(|| doc.shadow_host(c));
    }
    false
}

/// HTML focusing steps also accept an element's scrollable region. This
/// is independent of its tab index and of focusable children. A script-
/// only scroll range (overflow: hidden) does not take keyboard input.
fn focusable_scroll_region(node: NodeId) -> bool {
    use rabbithole_style::{Display, Overflow, Visibility};
    with_env(|env| {
        let doc = env.doc();
        let Some(el) = doc.element(node) else { return false };
        if el.ns != rabbithole_dom::Namespace::Html || delegating_root(doc, node).is_some()
            || matches!(el.tag.as_str(), "html" | "fieldset" | "button" | "input" | "select" | "textarea" | "optgroup" | "option") {
            return false;
        }
        // Preserve the cheap path for ordinary non-focusable elements:
        // only ask for layout when style allows user scrolling.
        let style = match env.style_chain_without_flush(node) {
            Some(mut chain) => chain.pop().filter(|(n, _)| *n == node).map(|(_, style)| style),
            None => env.computed_style(node),
        };
        let Some(s) = style else { return false };
        if matches!(s.display, Display::None | Display::Contents | Display::Inline) || s.visibility != Visibility::Visible {
            return false;
        }
        let allows = |axis, other| matches!(axis, Overflow::Auto | Overflow::Scroll)
            || axis == Overflow::Visible && other == Overflow::Hidden;
        (allows(s.overflow_x, s.overflow_y) || allows(s.overflow_y, s.overflow_x)) && env.has_scrollable_region(node)
    })
}

fn focus_target_is_rendered(node: NodeId) -> bool {
    use rabbithole_style::{Display, Visibility};
    with_env(|env| {
        // Pending DOM changes are resolved along the ancestor chain alone
        // when they can be: focus() does not flush the document's styles.
        if let Some(chain) = env.style_chain_without_flush(node) {
            let Some(((last, style), ancestors)) = chain.split_last() else { return false };
            if *last != node || style.display == Display::None || style.visibility != Visibility::Visible {
                return false;
            }
            if ancestors.iter().any(|(_, s)| s.display == Display::None || s.content_visibility_hidden && !s.content_visibility_auto) {
                return false;
            }
            let doc = env.doc();
            return !ancestors.iter().any(|&(parent, _)| {
                doc.is_element(parent, "details") && doc.attr(parent, "open").is_none() && {
                    let summary = doc.child_elements(parent).find(|&child| doc.is_element(child, "summary"));
                    !summary.is_some_and(|summary| doc.is_shadow_including_inclusive_ancestor(summary, node))
                }
            });
        }
        if env.computed_style(node).is_some_and(|style| {
            style.display == Display::None || style.visibility != Visibility::Visible
        }) {
            return false;
        }
        let mut ancestor = env.doc().flat_parent(node);
        while let Some(parent) = ancestor {
            if parent == Document::ROOT { return true; }
            if env.computed_style(parent).is_some_and(|style| style.display == Display::None || style.content_visibility_hidden && !style.content_visibility_auto) {
                return false;
            }
            let doc = env.doc();
            if doc.is_element(parent, "details") && doc.attr(parent, "open").is_none() {
                let summary = doc.child_elements(parent).find(|&child| doc.is_element(child, "summary"));
                if !summary.is_some_and(|summary| doc.is_shadow_including_inclusive_ancestor(summary, node)) {
                    return false;
                }
            }
            ancestor = doc.flat_parent(parent);
        }
        false
    })
}

pub(crate) fn e_focus(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_node_realm(realm, &this, args, e_focus) {
        return result;
    }
    let n = this_node(realm, &this, "focus")?;
    let prevent_scroll = dict_bool(realm, &arg(args, 0), "preventScroll")?.unwrap_or(false);
    if forward_to_frame(n, |node| crate::FrameCall::Focus { node, prevent_scroll }) {
        return Ok(Value::Undefined);
    }
    if n.doc != 0 {
        return Ok(Value::Undefined);
    }
    let Some((inert, label, shown_dialog)) = with_doc(n.doc, |doc| doc.is_connected(n.node).then(|| {
        let tag = doc.element(n.node).filter(|element| element.ns == rabbithole_dom::Namespace::Html)
            .map(|element| element.tag.as_str());
        let shown_dialog = tag == Some("dialog") && (doc.attr(n.node, "open").is_some() || doc.popover_open(n.node));
        (doc.is_inert(n.node), tag == Some("label"), shown_dialog)
    })) else { return Ok(Value::Undefined) };
    if inert && !label {
        return Ok(Value::Undefined);
    }
    // HTML focusing steps: a host that delegates focus passes it to its
    // focus delegate (unless focus already is inside it); other elements
    // must be focusable areas.
    let focused = current_script_focus();
    let target = if inert {
        None
    } else {
        with_doc(n.doc, |doc| {
            if delegating_root(doc, n.node).is_some() {
                if focused.is_some_and(|f| f != n.node && shadow_including_ancestor(doc, n.node, f)) {
                    return None;
                }
                return doc.shadow_focus_delegate(n.node, &|node| focusable_element(doc, node));
            }
            focusable_element(doc, n.node).then_some(n.node)
        }).or_else(|| state().borrow().implicitly_focusable.contains(&n).then_some(n.node))
            .or_else(|| focusable_scroll_region(n.node).then_some(n.node))
    };
    let target = if label {
        target.filter(|&node| focus_target_is_rendered(node)).or_else(|| {
            let control = with_doc(n.doc, |doc| crate::events::labeled_control(doc, n.node)
                .filter(|&node| doc.is_connected(node) && focusable_element(doc, node)));
            control.filter(|&node| focus_target_is_rendered(node))
        })
    } else if shown_dialog {
        target.or(Some(n.node)).filter(|&node| focus_target_is_rendered(node))
    } else {
        // A focusable area is being rendered (or is relevant fallback
        // content of a rendered canvas). Focusing the focused element does
        // nothing either way: it needs no style lookup.
        target.filter(|&node| focused == Some(node) || focus_target_is_rendered(node))
    };
    let Some(target) = target else {
        // Focusing the document element moves focus to the viewport.
        let is_root = with_doc(n.doc, |doc| doc.child_elements(Document::ROOT).next() == Some(n.node));
        if is_root {
            set_script_focus(realm, None);
        }
        return Ok(Value::Undefined);
    };
    let applied = set_script_focus(realm, Some(target));
    if applied && !prevent_scroll && current_script_focus() == Some(target) {
        scroll_into_view(NodeRef::main(target), "center", "center", ScrollAncestors::IfNeeded);
    }
    Ok(Value::Undefined)
}

fn current_script_focus() -> Option<NodeId> {
    with_env(|env| env.focused_node(None)).unwrap_or_else(|| state().borrow().focused)
}

impl crate::focus::FocusContext for Realm {
    fn focused(&mut self) -> Option<NodeId> {
        current_script_focus()
    }

    fn focused_context(&mut self) -> Option<u64> {
        with_env(|env| env.focused_context(None))
    }

    fn focus_is_in_descendant(&mut self) -> bool {
        with_env(|env| env.focus_is_in_descendant())
    }

    fn set_focused(&mut self, target: Option<NodeId>, update: crate::focus::FocusUpdate) {
        state().borrow_mut().focused = target;
        with_env(|env| env.update_focus(target, update));
    }

    fn dispatch_focus_event(&mut self, node: NodeId, related: Option<NodeId>, event_type: &str) {
        let target = TargetKey::Node(NodeRef::main(node));
        if event_type == "blur" {
            if let Some(data) = with_env(|env| env.take_composition(node)) {
                let init = crate::EventInit { bubbles: true, cancelable: false, detail: Some(crate::EventDetail::Composition { data }) };
                crate::events::dispatch(self, target.clone(), "compositionend", init, true);
            }
            // Leaving a control the user edited gives it user validity.
            with_doc(0, |doc| {
                if doc.attr(node, rabbithole_css::selector::USER_EDITED_ATTR).is_some() {
                    doc.set_state_attr(node, rabbithole_css::selector::USER_EDITED_ATTR, None);
                    doc.set_state_attr(node, rabbithole_css::selector::USER_VALIDITY_ATTR, Some(""));
                }
            });
        }
        crate::events::dispatch(self, target, event_type, crate::EventInit::focus(event_type, related), true);
    }

    fn can_focus(&mut self, node: NodeId) -> bool {
        with_doc(0, |doc| doc.is_connected(node) && !doc.is_inert(node))
    }
}

fn set_script_focus(realm: &mut Realm, target: Option<NodeId>) -> bool {
    if crate::agent::multi_realm(realm) && with_env(|env| env.shared_frame_agents()) {
        if let Some(focused) = shared_script_focus(realm, target) {
            return focused;
        }
    }
    crate::focus::transition(realm, target)
}

/// One document incarnation. A frame's id and WindowProxy survive
/// navigation, so neither alone can identify the receiver of an event.
struct FocusDocument {
    frame: u64,
    serial: u64,
    document: DocumentWeak,
}

impl FocusDocument {
    fn for_frame(realm: &mut Realm, frame: u64) -> Option<Self> {
        if crate::agent::active().frame == frame {
            return Self::current(realm);
        }
        let index = crate::frames::shared_realm(realm, frame)?;
        realm.in_realm(index, Self::current)
    }

    fn current(realm: &mut Realm) -> Option<Self> {
        let active = crate::agent::active();
        crate::agent::with_active_frame(realm, &mut |_| with_env(|env| {
            let document = env.doc().weak_identity();
            env.is_active_focus_document(active.serial, &document).then_some(Self {
                frame: active.frame,
                serial: active.serial,
                document,
            })
        })).flatten()
    }

    fn is_current(&self) -> bool {
        with_env(|env| env.is_active_focus_document(self.serial, &self.document))
    }

    fn run<R>(&self, realm: &mut Realm, run: impl FnOnce(&mut Realm) -> R) -> Option<R> {
        let index = crate::agent::entry_index(realm, self.serial)?;
        if !crate::agent::realm_attached(realm, self.serial) {
            return None;
        }
        let mut run = Some(run);
        realm.in_realm(index, |realm| crate::agent::with_active_frame(realm, &mut |realm| {
            if !self.is_current() {
                return None;
            }
            let result = (run.take()?)(realm);
            self.is_current().then_some(result)
        })).flatten()
    }
}

/// A Window focus/blur callback may update a document's element focus while
/// the surrounding transition retains control of the selected frame.
struct WindowFocusPhase(u64);

rabbithole_tls::thread_local! {
    static WINDOW_FOCUS_PHASES: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

impl WindowFocusPhase {
    fn enter(root: u64) -> Self {
        WINDOW_FOCUS_PHASES.with(|phases| phases.borrow_mut().push(root));
        Self(root)
    }

    fn active(root: u64) -> bool {
        WINDOW_FOCUS_PHASES.with(|phases| phases.borrow().contains(&root))
    }
}

impl Drop for WindowFocusPhase {
    fn drop(&mut self) {
        let root = WINDOW_FOCUS_PHASES.with(|phases| phases.borrow_mut().pop());
        debug_assert_eq!(root, Some(self.0));
    }
}

struct DocumentFocus<'a> {
    realm: &'a mut Realm,
    document: &'a FocusDocument,
}

impl FocusContext for DocumentFocus<'_> {
    fn focused(&mut self) -> Option<NodeId> {
        with_env(|env| env.local_focused_node())
    }

    fn focused_context(&mut self) -> Option<u64> {
        self.realm.focused_context()
    }

    fn focus_is_in_descendant(&mut self) -> bool {
        false
    }

    fn set_focused(&mut self, node: Option<NodeId>, _: FocusUpdate) {
        self.realm.set_focused(node, FocusUpdate::KeepContext);
    }

    fn dispatch_focus_event(&mut self, node: NodeId, related: Option<NodeId>, event_type: &str) {
        if self.document.is_current() {
            self.realm.dispatch_focus_event(node, related, event_type);
        }
    }

    fn can_focus(&mut self, node: NodeId) -> bool {
        self.document.is_current() && self.realm.can_focus(node)
    }
}

fn dispatch_window_focus(realm: &mut Realm, event_type: &str) {
    crate::events::dispatch(realm, TargetKey::Window, event_type, crate::EventInit::focus(event_type, None), true);
}

fn shared_script_focus(realm: &mut Realm, target: Option<NodeId>) -> Option<bool> {
    let frame = crate::agent::active().frame;
    let (root, selected) = with_env(|env| {
        let mut root = frame;
        while let Some(parent) = env.frame_parent(root) {
            root = parent;
        }
        (root, env.focused_context(None))
    });
    if WindowFocusPhase::active(root) {
        let Some(document) = FocusDocument::current(realm) else { return Some(false) };
        return Some(crate::focus::transition(&mut DocumentFocus { realm, document: &document }, target));
    }
    let target = target?;
    if selected == Some(frame) {
        return None;
    }
    let Some(incoming) = FocusDocument::current(realm) else { return Some(false) };
    if with_env(|env| env.local_focused_node()) == Some(target) {
        return Some(false);
    }
    if let Some(old) = selected {
        // A transfer across separate agents still uses the embedder's
        // existing focus path.
        let outgoing = FocusDocument::for_frame(realm, old)?;
        let previous = outgoing.run(realm, |realm| {
            with_env(|env| env.select_focus_context(true));
            let previous = with_env(|env| env.local_focused_node());
            if let Some(node) = previous {
                realm.set_focused(None, FocusUpdate::KeepContext);
                realm.dispatch_focus_event(node, None, "blur");
            }
            previous
        }).flatten();
        if let Some(previous) = previous {
            outgoing.run(realm, |realm| realm.dispatch_focus_event(previous, None, "focusout"));
        }
    }

    // Element listeners may have selected a different browsing context.
    // The destination may be gone. Read the selection from the original
    // frame tree to finish the outgoing events in the surviving context.
    let selected = with_env(|env| env.focused_context(Some(root)));
    if selected != Some(frame) {
        let leaving = selected.and_then(|selected| FocusDocument::for_frame(realm, selected));
        let entered = incoming.run(realm, |_| with_env(|env| env.select_focus_context(true))).is_some();
        let _phase = WindowFocusPhase::enter(root);
        if let Some(leaving) = leaving {
            leaving.run(realm, |realm| {
                if !entered {
                    with_env(|env| env.select_focus_context(false));
                }
                dispatch_window_focus(realm, "blur");
            });
        }
        if !entered {
            return Some(false);
        }
        incoming.run(realm, |realm| {
            if with_env(|env| env.focused_context(None)) == Some(frame) {
                dispatch_window_focus(realm, "focus");
            }
        });
    }

    Some(incoming.run(realm, |realm| {
        if with_env(|env| env.focused_context(None)) != Some(frame) {
            return false;
        }
        crate::focus::transition(&mut DocumentFocus { realm, document: &incoming }, Some(target))
    }).unwrap_or(false))
}

fn e_blur(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_node_realm(realm, &this, args, e_blur) {
        return result;
    }
    let n = this_node(realm, &this, "blur")?;
    if forward_to_frame(n, |node| crate::FrameCall::Method { node, name: "blur".into() }) {
        return Ok(Value::Undefined);
    }
    let focused = current_script_focus();
    // (A host that delegates focus blurs the focused element inside it.)
    if n.doc == 0 && focused.is_some_and(|f| f == n.node || with_doc(0, |doc| {
        delegating_root(doc, n.node).is_some_and(|root| shadow_including_ancestor(doc, root, f))
    })) {
        set_script_focus(realm, None);
    }
    Ok(Value::Undefined)
}

/// `click()` / `focus()` / `blur()` on a node of a same-origin child
/// frame run in the frame's realm (its listeners and default actions).
fn forward_to_frame(n: NodeRef, call: impl FnOnce(NodeId) -> crate::FrameCall) -> bool {
    let Some(frame) = frame_id_of(n.doc) else { return false };
    match crate::frames::call_frame(frame, call(n.node)) {
        Some(crate::FrameReply::Error(m)) => {
            crate::host::log("error", &format!("Uncaught {m}"));
            true
        }
        Some(_) => true,
        None => false,
    }
}

/// `element.click()`: dispatch a synthetic click and run the default action.
fn e_click(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "click")?;
    if forward_to_frame(n, |node| crate::FrameCall::Method { node, name: "click".into() }) {
        return Ok(Value::Undefined);
    }
    crate::events::synthetic_click(realm, n);
    Ok(Value::Undefined)
}

fn e_hidden_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "hidden")?;
    Ok(Value::Bool(get_attribute(n, "hidden").is_some()))
}

fn e_hidden_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "hidden")?;
    let b = realm.to_boolean(&arg(args, 0));
    set_attribute(realm, n, "hidden", if b { Some("") } else { None });
    Ok(Value::Undefined)
}

fn e_tab_index_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "tabIndex")?;
    Ok(Value::Number(with_doc(n.doc, |doc| doc.tab_index(n.node)) as f64))
}

fn e_tab_index_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "tabIndex")?;
    let v = realm.to_int32(arg(args, 0))?;
    set_attribute(realm, n, "tabindex", Some(&v.to_string()));
    Ok(Value::Undefined)
}

/// The `contenteditable` state of an attribute value: Some(true / false)
/// for a valid keyword, None for `inherit` (missing or invalid).
fn content_editable_state(v: Option<&str>) -> Option<(bool, &'static str)> {
    match v?.to_ascii_lowercase().as_str() {
        "" | "true" => Some((true, "true")),
        "plaintext-only" => Some((true, "plaintext-only")),
        "false" => Some((false, "false")),
        _ => None,
    }
}

fn e_content_editable_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "contentEditable")?;
    let v = get_attribute(n, "contenteditable");
    Ok(Value::str(content_editable_state(v.as_deref()).map(|(_, k)| k).unwrap_or("inherit")))
}

/// `contentEditable = "true" | "false" | "plaintext-only" | "inherit"`
/// (ASCII case-insensitive; anything else is a SyntaxError).
fn e_content_editable_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "contentEditable")?;
    let v = arg_str(realm, args, 0)?.to_ascii_lowercase();
    match v.as_str() {
        "inherit" => set_attribute(realm, n, "contenteditable", None),
        "true" | "false" | "plaintext-only" => set_attribute(realm, n, "contenteditable", Some(&v)),
        _ => return Err(crate::misc::dom_exception(realm, "SyntaxError", &format!("Failed to set the 'contentEditable' property on 'HTMLElement': The value provided ('{v}') is not one of 'true', 'false', 'plaintext-only', or 'inherit'."))),
    }
    Ok(Value::Undefined)
}

/// Editable when the nearest ancestor-or-self with a valid
/// `contenteditable` value says so.
fn e_is_content_editable(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "isContentEditable")?;
    let editable = with_doc(n.doc, |doc| doc.editing_host(n.node).is_some());
    Ok(Value::Bool(editable))
}

fn e_animate(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = this_node(realm, &this, "animate")?;
    let (p, resolve, _) = realm.new_promise();
    let anim = object_from(realm, vec![("finished", Value::Object(p)), ("playState", Value::str("finished")), ("currentTime", Value::Number(0.0)), ("playbackRate", Value::Number(1.0))]);
    if let V::Object(a) = anim.v() {
        realm.define_method(a, "cancel", 0, e_noop);
        realm.define_method(a, "finish", 0, e_noop);
        realm.define_method(a, "pause", 0, e_noop);
        realm.define_method(a, "play", 0, e_noop);
        realm.define_method(a, "reverse", 0, e_noop);
        realm.define_method(a, "addEventListener", 2, e_noop);
    }
    realm.call(Value::Object(resolve), Value::Undefined, &[anim.clone()])?;
    Ok(anim)
}

fn e_noop(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Undefined)
}

fn e_get_animations(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(array(realm, vec![]))
}

fn e_style(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    this_node(realm, &this, "style")?;
    let V::Object(w) = this.v() else { unreachable!() };
    Ok(crate::cssom::style_object(realm, w))
}

fn e_style_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "style")?;
    let v = arg_str(realm, args, 0)?;
    set_attribute(realm, n, "style", Some(&v));
    Ok(Value::Undefined)
}

// -------------------------------------------------------------- subclasses

/// The element's `href` parsed against the base URL with the document's
/// encoding for the query (HTML "parse a URL").
fn anchor_url(n: NodeRef) -> Option<rabbithole_net::Url> {
    let href = get_attribute(n, "href")?;
    let enc = with_doc(n.doc, |doc| rabbithole_net::encoding::Encoding::for_label(&doc.character_set)).unwrap_or(rabbithole_net::encoding::Encoding::UTF_8);
    rabbithole_net::url::parse_with_encoding(href.trim(), Some(&crate::node::node_base_url(n)), enc)
}

fn a_href_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "href")?;
    Ok(Value::str(&anchor_url(n).map(|u| u.to_string()).or_else(|| get_attribute(n, "href")).unwrap_or_default()))
}

fn a_href_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "href")?;
    let v = arg_str(realm, args, 0)?;
    set_attribute(realm, n, "href", Some(&v));
    Ok(Value::Undefined)
}

fn url_part(realm: &mut Realm, this: &Value, which: &str) -> JsResult<Value> {
    let n = this_node(realm, this, which)?;
    // A null URL reads as ":" for protocol and "" for the other parts.
    let Some(u) = anchor_url(n) else { return Ok(Value::str(if which == "protocol" { ":" } else { "" })) };
    Ok(Value::str(&crate::fetch::url_component(&u, which)))
}

macro_rules! url_getter {
    ($name:ident, $part:expr) => {
        fn $name(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
            url_part(realm, &this, $part)
        }
    };
}
url_getter!(a_protocol, "protocol");
url_getter!(a_host, "host");
url_getter!(a_hostname, "hostname");
url_getter!(a_port, "port");
url_getter!(a_pathname, "pathname");
url_getter!(a_search, "search");
url_getter!(a_hash, "hash");
url_getter!(a_origin, "origin");

fn a_to_string(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    a_href_get(realm, this, &[])
}

// input ---------------------------------------------------------------------

/// Does `value` of this `<input>` use the "value" mode (a dirty value
/// separate from the `value` attribute)? Other modes reflect the attribute
/// (HTML §4.10.5.4).
fn input_value_mode_is_value(n: NodeRef) -> bool {
    let ty = with_doc(n.doc, |doc| crate::input_value::input_type_keyword(doc.attr(n.node, "type")));
    crate::input_value::value_mode(ty) == crate::input_value::ValueMode::Value
}

/// The current value of a text-like control (dirty value, else default).
pub(crate) fn control_value(n: NodeRef) -> Option<String> {
    with_doc(n.doc, |doc| doc.control_value(n.node).map(|s| s.to_string()))
}

fn input_value_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "value")?;
    let tag = tag_of(n).unwrap_or_default();
    Ok(Value::str(&match tag.as_str() {
        "textarea" => control_value(n).unwrap_or_else(|| with_doc(n.doc, |doc| doc.text_content(n.node))),
        "select" => select_value(n),
        "option" => with_doc(n.doc, |doc| doc.option_value(n.node)),
        "button" => get_attribute(n, "value").unwrap_or_default(),
        "input" if input_value_mode_is_value(n) => crate::input_value::current_value(n),
        _ => {
            let ty = get_attribute(n, "type").map(|t| t.to_ascii_lowercase()).unwrap_or_default();
            if ty == "file" {
                // "filename" mode: C:\fakepath\ and the first file's name.
                return Ok(Value::str(state().borrow().file_input_values.get(&n).map(String::as_str).unwrap_or("")));
            }
            let v = get_attribute(n, "value").unwrap_or_default();
            if matches!(ty.as_str(), "checkbox" | "radio") && v.is_empty() {
                "on".into()
            } else {
                v
            }
        }
    }))
}

fn input_value_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "value")?;
    let v = match args.first().map(Value::v) {
        None | Some(V::Null) | Some(V::Undefined) => String::new(),
        Some(v) => realm.to_rust_string(v.to_value())?,
    };
    let tag = tag_of(n).unwrap_or_default();
    if tag == "select" {
        set_select_value(realm, n, &v);
    } else if tag == "textarea" || (tag == "input" && input_value_mode_is_value(n)) {
        // A text area keeps its line breaks as LF.
        let v = if tag == "textarea" && v.contains('\r') { v.replace("\r\n", "\n").replace('\r', "\n") } else { v };
        // "value" mode: set the dirty value (sanitized for the type); the
        // attribute is the default.
        let v = if tag == "input" {
            with_doc(n.doc, |doc| {
                let ty = crate::input_value::input_type_keyword(doc.attr(n.node, "type"));
                let attr = |name: &str| doc.attr(n.node, name).map(str::to_string);
                crate::input_value::sanitize(ty, &v, &attr)
            })
        } else {
            v
        };
        // (The input's current value reads the document itself: not inside
        // the borrow below.)
        let old_input = (tag == "input").then(|| crate::input_value::current_value(n));
        with_doc(n.doc, |doc| {
            let old = match old_input {
                Some(old) => old,
                None => doc.control_value(n.node).map(str::to_string).unwrap_or_else(|| doc.text_content(n.node)),
            };
            doc.set_control_value(n.node, Some(&v));
            if old != v {
                let end = v.encode_utf16().count();
                doc.set_control_selection(n.node, end, end, ControlDirection::None);
            }
        });
        if n.doc == 0 {
            mark_dirty();
        }
    } else if tag == "input" && get_attribute(n, "type").is_some_and(|t| t.eq_ignore_ascii_case("file")) {
        // "filename" mode: only the empty string (which empties the list).
        if !v.is_empty() {
            return Err(crate::misc::dom_exception(realm, "InvalidStateError", "Failed to set the 'value' property on 'HTMLInputElement': This input element accepts a filename, which may only be programmatically set to the empty string."));
        }
        state().borrow_mut().file_input_values.remove(&n);
        let clear = realm.get_str(this.clone(), "__rhClearFiles")?;
        if realm.is_callable(&clear) {
            realm.call(clear, this, &[])?;
        }
    } else {
        set_attribute(realm, n, "value", Some(&v));
    }
    Ok(Value::Undefined)
}

/// `markFocusable(element)`: a platform-provided behavior makes it focusable.
pub(crate) fn mark_focusable(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(n) = node_of(realm, &arg(args, 0)) {
        state().borrow_mut().implicitly_focusable.insert(n);
    }
    Ok(Value::Undefined)
}

/// `setCustomStates(element, states)`: the custom states of a custom element
/// (`ElementInternals.states`), joined by U+001F, for `:state()`.
pub(crate) fn set_custom_states(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Undefined) };
    let states = arg_str(realm, args, 1)?;
    with_doc(n.doc, |doc| doc.set_attr(n.node, rabbithole_css::selector::STATES_ATTR, (!states.is_empty()).then_some(states.as_str())));
    if n.doc == 0 {
        mark_dirty();
    }
    Ok(Value::Undefined)
}

/// `setFileInputValue(input, name)`: the selected files of a file input
/// changed (`name`: the first file's name, or null for none).
pub(crate) fn set_file_input_value(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Undefined) };
    let name = match arg(args, 1).v() {
        V::Null | V::Undefined => None,
        _ => Some(arg_str(realm, args, 1)?),
    };
    let st = state();
    let mut st = st.borrow_mut();
    match name {
        Some(f) => st.file_input_values.insert(n, format!("C:\\fakepath\\{f}")),
        None => st.file_input_values.remove(&n),
    };
    Ok(Value::Undefined)
}

fn input_default_value_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "defaultValue")?;
    let tag = tag_of(n).unwrap_or_default();
    Ok(Value::str(&if tag == "textarea" {
        with_doc(n.doc, |doc| doc.text_content(n.node))
    } else {
        get_attribute(n, "value").unwrap_or_default()
    }))
}

/// `input.defaultValue = v` sets the `value` content attribute; the
/// current value follows it only while the control is not dirty (React
/// writes `defaultValue` while restoring an uncontrolled input after an
/// `input` event: the typed text must survive).
fn input_default_value_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "defaultValue")?;
    let v = arg_str(realm, args, 0)?;
    set_attribute(realm, n, "value", Some(&v));
    Ok(Value::Undefined)
}

fn input_checked_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "checked")?;
    Ok(Value::Bool(with_doc(n.doc, |doc| doc.is_checked(n.node))))
}

/// Set the checkedness of a control (its "dirty checkedness"; the
/// `checked` attribute stays the default).
pub(crate) fn set_checkedness(n: NodeRef, checked: Option<bool>) {
    with_doc(n.doc, |doc| doc.set_checked(n.node, checked));
    if n.doc == 0 {
        mark_dirty();
    }
}

fn input_checked_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "checked")?;
    let b = realm.to_boolean(&arg(args, 0));
    if b && get_attribute(n, "type").map(|t| t.eq_ignore_ascii_case("radio")).unwrap_or(false) {
        // Uncheck the rest of the group.
        if let Some(name) = get_attribute(n, "name") {
            let form = with_doc(n.doc, |doc| doc.ancestor_or_self(n.node, |a| doc.is_element(a, "form")).unwrap_or(Document::ROOT));
            let group: Vec<NodeId> = with_doc(n.doc, |doc| {
                doc.descendants(form)
                    .filter(|&d| d != n.node && doc.is_element(d, "input") && doc.attr(d, "name") == Some(name.as_str()) && doc.attr(d, "type").map(|t| t.eq_ignore_ascii_case("radio")).unwrap_or(false))
                    .collect()
            });
            for g in group {
                set_checkedness(NodeRef { doc: n.doc, node: g }, Some(false));
            }
        }
    }
    set_checkedness(n, Some(b));
    Ok(Value::Undefined)
}

fn input_type_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "type")?;
    let tag = tag_of(n).unwrap_or_default();
    Ok(Value::str(&match tag.as_str() {
        // Enumerated, limited to known values: unknown types are text
        // (input) and submit (button) controls.
        "input" => {
            let t = get_attribute(n, "type").unwrap_or_default();
            crate::reflect::INPUT_TYPES.iter().find(|k| k.eq_ignore_ascii_case(&t)).unwrap_or(&"text").to_string()
        }
        "button" => {
            with_doc(n.doc, |doc| doc.button_type(n.node)).to_string()
        }
        "select" => if get_attribute(n, "multiple").is_some() { "select-multiple".into() } else { "select-one".into() },
        "textarea" => "textarea".into(),
        _ => get_attribute(n, "type").unwrap_or_default(),
    }))
}

fn input_type_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "type")?;
    let v = arg_str(realm, args, 0)?;
    set_attribute(realm, n, "type", Some(&v));
    Ok(Value::Undefined)
}

fn input_form(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "form")?;
    let f = with_doc(n.doc, |doc| {
        if doc.is_element(n.node, "option") {
            doc.option_select(n.node).and_then(|select| doc.reflected_form_owner(select))
        } else {
            doc.reflected_form_owner(n.node)
        }
    });
    Ok(wrap_opt(realm, n.doc, f))
}

pub(crate) fn form_owner_native(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    input_form(realm, arg(args, 0), &[])
}

fn input_list(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let input = this_node(realm, &this, "list")?;
    let target = with_doc(input.doc, |doc| {
        doc.element(input.node)
            .filter(|el| el.ns == rabbithole_dom::Namespace::Html && el.tag == "input")
            .map(|_| doc.reflected_input_list(input.node))
    }).ok_or_else(|| realm.throw_type_error("Illegal invocation: list called on a non-input"))?;
    Ok(wrap_opt(realm, input.doc, target))
}

pub(crate) fn form_control_disabled(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let node = this_node(realm, &arg(args, 0), "disabled")?;
    Ok(Value::Bool(with_doc(node.doc, |doc| doc.form_control_disabled(node.node))))
}

/// `outputDefault(output[, value])`: the default value an `<output>` kept
/// when its value was set; a form reset brings it back.
pub(crate) fn output_default(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &arg(args, 0), "defaultValue")?;
    if args.len() > 1 {
        let value = arg_str(realm, args, 1)?;
        with_doc(n.doc, |doc| doc.output_defaults.insert(n.node, value));
    }
    Ok(with_doc(n.doc, |doc| doc.output_defaults.get(&n.node).cloned()).map_or(Value::Undefined, |v| Value::str(&v)))
}

fn input_labels(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "labels")?;
    // The labels in the element's tree whose labeled control it is (null
    // for non-labelable elements such as hidden inputs).
    let labels: Option<Vec<NodeRef>> = with_doc(n.doc, |doc| {
        if !is_labelable(doc, n.node) {
            return None;
        }
        let root = tree_root(doc, n.node);
        Some(doc.descendants(root)
            .filter(|&d| doc.element(d).is_some_and(|e| e.tag == "label" && e.ns == rabbithole_dom::Namespace::Html) && labeled_control(doc, d) == Some(n.node))
            .map(|d| NodeRef { doc: n.doc, node: d })
            .collect())
    });
    match labels {
        Some(labels) => Ok(node::node_list(realm, labels)),
        None => Ok(Value::Null),
    }
}

fn input_select(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "select")?;
    if control_selection_applies(n) {
        set_control_selection(realm, n, 0, usize::MAX, ControlDirection::None);
    }
    // Unlike the other selection setters, `select()` also focuses the field,
    // which stays where it is.
    let options = realm.new_object();
    let root = realm.native_root(Value::Object(options));
    realm.define_property(options, "preventScroll", Value::Bool(true), rabbithole_js::ENUMERABLE);
    let focused = e_focus(realm, this, &[Value::Object(options)]);
    realm.native_roots.truncate(root);
    focused
}

fn input_files(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = this_node(realm, &this, "files")?;
    let arr = realm.new_array(vec![]);
    realm.define_method(arr, "item", 1, node::define_hidden_method_item);
    Ok(Value::Object(arr))
}

fn input_validity(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "validity")?;
    let missing = get_attribute(n, "required").is_some() && control_value(n).map(|v| v.is_empty()).unwrap_or(true);
    Ok(object_from(realm, vec![("valid", Value::Bool(!missing)), ("valueMissing", Value::Bool(missing)), ("typeMismatch", Value::Bool(false)), ("patternMismatch", Value::Bool(false)), ("tooLong", Value::Bool(false)), ("tooShort", Value::Bool(false)), ("rangeUnderflow", Value::Bool(false)), ("rangeOverflow", Value::Bool(false)), ("stepMismatch", Value::Bool(false)), ("badInput", Value::Bool(false)), ("customError", Value::Bool(false))]))
}

fn input_check_validity(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "checkValidity")?;
    let missing = get_attribute(n, "required").is_some() && control_value(n).map(|v| v.is_empty()).unwrap_or(true);
    Ok(Value::Bool(!missing))
}

fn control_selection_applies(n: NodeRef) -> bool {
    with_doc(n.doc, |doc| doc.supports_control_selection(n.node))
}

/// Set a text control's selection; a change queues `selectionchange` at
/// the control (HTML "set the selection range").
fn set_control_selection(realm: &mut Realm, n: NodeRef, start: usize, end: usize, direction: ControlDirection) {
    let changed = with_doc(n.doc, |doc| {
        let old = doc.control_selection(n.node);
        doc.set_control_selection(n.node, start, end, direction);
        doc.control_selection(n.node) != old
    });
    if n.doc == 0 { mark_dirty(); }
    if changed {
        // Queue a task to fire `select` at the control.
        state().borrow_mut().select_events.push_back(n);
        crate::window::queue_task(realm, "select", fire_select_event);
        let first = {
            let st = state();
            let mut st = st.borrow_mut();
            if st.selection_changes.contains(&n) {
                return;
            }
            st.selection_changes.push(n);
            st.selection_changes.len() == 1
        };
        if first {
            crate::window::queue_task(realm, "selectionchange", fire_selection_changes);
        }
    }
}

/// Task: `select` (bubbling) at the next text control whose selection was
/// changed through the API.
fn fire_select_event(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let target = state().borrow_mut().select_events.pop_front();
    if let Some(n) = target {
        crate::events::dispatch(realm, crate::host::TargetKey::Node(n), "select", crate::EventInit { bubbles: true, cancelable: false, detail: None }, true);
    }
    Ok(Value::Undefined)
}

/// Task: `selectionchange` (bubbling) at each text control whose selection
/// changed.
fn fire_selection_changes(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let targets = std::mem::take(&mut state().borrow_mut().selection_changes);
    for n in targets {
        crate::events::dispatch(realm, crate::host::TargetKey::Node(n), "selectionchange", crate::EventInit { bubbles: true, cancelable: false, detail: None }, true);
    }
    Ok(Value::Undefined)
}

/// `setRangeText(replacement[, start, end[, selectionMode]])` (HTML §4.10.20).
fn input_set_range_text(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "setRangeText")?;
    if args.is_empty() {
        return Err(realm.throw_type_error("Failed to execute 'setRangeText': 1 argument required, but only 0 present."));
    }
    require_control_selection(realm, n)?;
    let replacement = arg_str(realm, args, 0)?;
    let sel = with_doc(n.doc, |doc| doc.control_selection(n.node));
    let (mut start, mut end) = if args.len() >= 3 || args.len() == 2 {
        let start = unsigned_long(realm, arg(args, 1))?;
        let end = unsigned_long(realm, arg(args, 2))?;
        if start > end {
            return Err(crate::misc::dom_exception(realm, "IndexSizeError", "The provided start value is larger than the end value."));
        }
        (start, end)
    } else {
        (sel.start, sel.end)
    };
    let mode = if args.len() >= 4 { arg_str(realm, args, 3)? } else { "preserve".to_string() };
    if !matches!(mode.as_str(), "select" | "start" | "end" | "preserve") {
        return Err(realm.throw_type_error(&format!("Failed to execute 'setRangeText': The provided value '{mode}' is not a valid enum value of type SelectionMode.")));
    }
    let value: Vec<u16> = with_doc(n.doc, |doc| {
        let v = if doc.is_element(n.node, "textarea") && doc.control_value(n.node).is_none() { doc.text_content(n.node) } else { doc.control_value(n.node).unwrap_or("").to_string() };
        v.encode_utf16().collect()
    });
    start = start.min(value.len());
    end = end.min(value.len());
    let insert: Vec<u16> = replacement.encode_utf16().collect();
    let mut next: Vec<u16> = value[..start].to_vec();
    next.extend_from_slice(&insert);
    next.extend_from_slice(&value[end..]);
    let new_value = String::from_utf16_lossy(&next);
    with_doc(n.doc, |doc| doc.set_control_value(n.node, Some(&new_value)));
    let new_end = start + insert.len();
    let (s, e) = match mode.as_str() {
        "select" => (start, new_end),
        "start" => (start, start),
        "end" => (new_end, new_end),
        _ => {
            let delta = insert.len() as isize - (end - start) as isize;
            let adjust = |p: usize, after: usize| if p > end { (p as isize + delta) as usize } else if p > start { after } else { p };
            (adjust(sel.start, start), adjust(sel.end, new_end))
        }
    };
    set_control_selection(realm, n, s, e, ControlDirection::None);
    Ok(Value::Undefined)
}

fn unsigned_long(realm: &mut Realm, value: Value) -> JsResult<usize> {
    let number = realm.to_number(value)?;
    Ok(if number.is_finite() { number.trunc().rem_euclid(4294967296.0) as usize } else { 0 })
}

fn selection_direction(value: &str) -> ControlDirection {
    match value { "forward" => ControlDirection::Forward, "backward" => ControlDirection::Backward, _ => ControlDirection::None }
}

fn require_control_selection(realm: &mut Realm, n: NodeRef) -> JsResult<()> {
    if control_selection_applies(n) { return Ok(()); }
    Err(crate::misc::dom_exception(realm, "InvalidStateError", "The input type does not support text selection."))
}

fn input_selection_start(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "selectionStart")?;
    if !control_selection_applies(n) { return Ok(Value::Null); }
    Ok(Value::Number(with_doc(n.doc, |doc| doc.control_selection(n.node).start) as f64))
}

fn input_selection_end(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "selectionEnd")?;
    if !control_selection_applies(n) { return Ok(Value::Null); }
    Ok(Value::Number(with_doc(n.doc, |doc| doc.control_selection(n.node).end) as f64))
}

fn input_selection_direction(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "selectionDirection")?;
    if !control_selection_applies(n) { return Ok(Value::Null); }
    let direction = with_doc(n.doc, |doc| doc.control_selection(n.node).direction);
    Ok(Value::str(match direction { ControlDirection::Forward => "forward", ControlDirection::Backward => "backward", ControlDirection::None => "none" }))
}

fn input_selection_start_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "selectionStart")?;
    require_control_selection(realm, n)?;
    let start = unsigned_long(realm, arg(args, 0))?;
    let old = with_doc(n.doc, |doc| doc.control_selection(n.node));
    set_control_selection(realm, n, start, old.end.max(start), old.direction);
    Ok(Value::Undefined)
}

fn input_selection_end_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "selectionEnd")?;
    require_control_selection(realm, n)?;
    let end = unsigned_long(realm, arg(args, 0))?;
    let old = with_doc(n.doc, |doc| doc.control_selection(n.node));
    set_control_selection(realm, n, old.start, end, old.direction);
    Ok(Value::Undefined)
}

fn input_selection_direction_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "selectionDirection")?;
    require_control_selection(realm, n)?;
    let direction = selection_direction(&arg_str(realm, args, 0)?);
    let old = with_doc(n.doc, |doc| doc.control_selection(n.node));
    set_control_selection(realm, n, old.start, old.end, direction);
    Ok(Value::Undefined)
}

fn input_set_selection_range(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "setSelectionRange")?;
    require_control_selection(realm, n)?;
    let start = unsigned_long(realm, arg(args, 0))?;
    let end = unsigned_long(realm, arg(args, 1))?;
    let direction = if args.len() > 2 { selection_direction(&arg_str(realm, args, 2)?) } else { ControlDirection::None };
    set_control_selection(realm, n, start, end, direction);
    Ok(Value::Undefined)
}

fn input_set_custom_validity(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = this_node(realm, &this, "setCustomValidity")?;
    Ok(Value::Undefined)
}

// select / option ---------------------------------------------------------------

fn options_of(n: NodeRef) -> Vec<NodeId> {
    with_doc(n.doc, |doc| doc.select_options(n.node))
}

fn select_value(n: NodeRef) -> String {
    with_doc(n.doc, |doc| {
        doc.first_selected_option(n.node)
            .map(|o| doc.option_value(o))
            .unwrap_or_default()
    })
}

fn set_select_value(realm: &mut Realm, n: NodeRef, v: &str) {
    with_doc(n.doc, |doc| {
        let index = doc.select_options(n.node).into_iter().position(|o| doc.option_value(o) == v);
        doc.set_select_index(n.node, index);
    });
    update_selectedcontent(realm, n);
    if n.doc == 0 { mark_dirty(); }
}

fn option_selection_attribute(name: &str) -> bool {
    matches!(name, "selected" | "disabled")
}

pub(crate) fn queue_selectedcontent_update(realm: &mut Realm, select: NodeRef) {
    let wrapper = wrap(realm, select);
    let object = wrapper.as_object().expect("select wrapper");
    if !state().borrow_mut().pending_selectedcontent_updates.insert(object) {
        return;
    }
    realm.set_host_keyed(object);
    let _root = realm.root(wrapper.clone());
    let job = realm.new_native_function("", 1, run_selectedcontent_update);
    realm.enqueue_callback(Value::Object(job), Value::Undefined, vec![wrapper]);
}

fn run_selectedcontent_update(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let wrapper = arg(args, 0);
    let object = wrapper.as_object().expect("select wrapper in queued job");
    if state().borrow_mut().pending_selectedcontent_updates.remove(&object) {
        if let Some(select) = node_of(realm, &wrapper) {
            update_selectedcontent(realm, select);
            if select.doc == 0 { mark_dirty(); }
        }
    }
    Ok(Value::Undefined)
}

fn update_selectedcontent(realm: &mut Realm, select: NodeRef) {
    {
        let host = state();
        let mut host = host.borrow_mut();
        if !host.pending_selectedcontent_updates.is_empty() {
            if let Some(&wrapper) = host.wrappers.get(&select) {
                host.pending_selectedcontent_updates.remove(&wrapper);
            }
        }
    }
    let changes = with_doc(select.doc, |doc| {
        if doc.attr(select.node, "multiple").is_some() { return Vec::new(); }
        let targets: Vec<_> = doc.selectedcontent_elements(select.node).collect();
        if targets.is_empty() { return Vec::new(); }
        let option = doc.first_selected_option(select.node);
        targets.into_iter().map(|target| (target, doc.replace_selectedcontent(target, option))).collect()
    });
    let nodes = |ids: Vec<NodeId>| ids.into_iter().map(|node| NodeRef { doc: select.doc, node }).collect();
    for (node, (added, removed)) in changes {
        let target = NodeRef { doc: select.doc, node };
        node::record_cloned_replacement(realm, target, nodes(added), nodes(removed));
    }
    if crate::shadow::has_pending_reactions() {
        rabbithole_js::request_post_native();
    }
}

fn select_options(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "options")?;
    let opts: Vec<NodeRef> = options_of(n).into_iter().map(|o| NodeRef { doc: n.doc, node: o }).collect();
    Ok(node::html_collection(realm, opts))
}

fn select_selected_options(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "selectedOptions")?;
    let opts: Vec<NodeRef> = options_of(n).into_iter().map(|o| NodeRef { doc: n.doc, node: o }).filter(|o| with_doc(o.doc, |doc| doc.is_option_selected(o.node))).collect();
    Ok(node::html_collection(realm, opts))
}

fn select_selected_index_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "selectedIndex")?;
    let index = with_doc(n.doc, |doc| doc.select_options(n.node).iter().position(|&o| doc.is_option_selected(o)));
    Ok(Value::Number(index.map(|i| i as f64).unwrap_or(-1.0)))
}

fn select_selected_index_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "selectedIndex")?;
    let value = realm.to_number(arg(args, 0))?;
    // Web IDL long conversion, including NaN/infinity -> 0 and modulo 2^32.
    let i = if value.is_finite() { value.trunc().rem_euclid(4294967296.0) as u32 as i32 } else { 0 };
    with_doc(n.doc, |doc| doc.set_select_index(n.node, usize::try_from(i).ok()));
    update_selectedcontent(realm, n);
    if n.doc == 0 { mark_dirty(); }
    Ok(Value::Undefined)
}

fn select_length(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "length")?;
    Ok(Value::Number(options_of(n).len() as f64))
}

const MAX_OPTIONS_LENGTH: usize = 100_000;

fn append_empty_options(realm: &mut Realm, select: NodeRef, count: usize) {
    let options = with_doc(select.doc, |doc| doc.append_empty_options(select.node, count));
    let added = options.into_iter().map(|node| NodeRef { doc: select.doc, node }).collect();
    node::record_child_list(realm, select, added, Vec::new());
    if select.doc == 0 { mark_dirty(); }
}

fn select_length_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let select = this_node(realm, &this, "length")?;
    let length = unsigned_long(realm, arg(args, 0))?;
    let options = options_of(select);
    if length > options.len() && length <= MAX_OPTIONS_LENGTH {
        append_empty_options(realm, select, length - options.len());
    } else {
        for &node in options.iter().skip(length).rev() {
            remove_node(realm, NodeRef { doc: select.doc, node });
        }
        if crate::shadow::has_pending_reactions() {
            rabbithole_js::request_post_native();
        }
    }
    Ok(Value::Undefined)
}

pub(crate) fn select_option_at_set(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let select = this_node(realm, &arg(args, 0), "select option")?;
    let index = unsigned_long(realm, arg(args, 1))?;
    let value = arg(args, 2);
    let options = options_of(select);
    let existing = options.get(index).copied();
    if value.is_nullish() {
        if let Some(node) = existing {
            remove_node(realm, NodeRef { doc: select.doc, node });
            if crate::shadow::has_pending_reactions() {
                rabbithole_js::request_post_native();
            }
        }
        return Ok(Value::Undefined);
    }
    let Some(option) = node_of(realm, &value).filter(|n| with_doc(n.doc, |doc| {
        doc.element(n.node).is_some_and(|el| el.ns == rabbithole_dom::Namespace::Html && el.tag == "option")
    })) else {
        return realm.type_error("An indexed option must be an HTMLOptionElement");
    };
    if let Some(node) = existing {
        let parent = with_doc(select.doc, |doc| doc.parent(node)).expect("an option in the list has a parent");
        node::replace_child(realm, NodeRef { doc: select.doc, node: parent }, option, NodeRef { doc: select.doc, node })?;
    } else if index < MAX_OPTIONS_LENGTH {
        if index > options.len() {
            append_empty_options(realm, select, index - options.len());
        }
        insert_node(realm, select, option, None)?;
    }
    Ok(Value::Undefined)
}

fn select_add(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let select = this_node(realm, &this, "add")?;
    let Some(option_or_group) = node_of(realm, &arg(args, 0)).filter(|n| with_doc(n.doc, |doc| {
        doc.element(n.node).is_some_and(|el| el.ns == rabbithole_dom::Namespace::Html && matches!(el.tag.as_str(), "option" | "optgroup"))
    })) else {
        return realm.type_error("An option or optgroup is required");
    };
    if option_or_group.doc == select.doc && with_doc(select.doc, |doc| doc.is_ancestor(option_or_group.node, select.node)) {
        return Err(crate::misc::dom_exception(realm, "HierarchyRequestError", "Cannot insert an ancestor of the select."));
    }
    let before = arg(args, 1);
    let reference = if before.is_nullish() {
        None
    } else if let Some(node) = node_of(realm, &before).filter(|n| with_doc(n.doc, |doc| {
        doc.element(n.node).is_some_and(|el| el.ns == rabbithole_dom::Namespace::Html && !el.tag.starts_with('#'))
    })) {
        if node.doc != select.doc || !with_doc(select.doc, |doc| doc.is_ancestor(select.node, node.node)) {
            return Err(crate::misc::dom_exception(realm, "NotFoundError", "The reference is outside this select element."));
        }
        Some(node.node)
    } else {
        let index = unsigned_long(realm, before)? as i32;
        usize::try_from(index).ok().and_then(|index| options_of(select).get(index).copied())
    };
    if option_or_group.doc == select.doc && reference == Some(option_or_group.node) { return Ok(Value::Undefined); }
    let parent = reference.and_then(|node| with_doc(select.doc, |doc| doc.parent(node))).unwrap_or(select.node);
    insert_node(realm, NodeRef { doc: select.doc, node: parent }, option_or_group, reference)?;
    Ok(Value::Undefined)
}

fn select_remove(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "remove")?;
    match args.first() {
        Some(v) => {
            let i = unsigned_long(realm, v.clone())?;
            if let Some(o) = options_of(n).get(i).copied() {
                remove_node(realm, NodeRef { doc: n.doc, node: o });
            }
        }
        _ => remove_node(realm, n),
    }
    if crate::shadow::has_pending_reactions() {
        rabbithole_js::request_post_native();
    }
    Ok(Value::Undefined)
}

fn select_item(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "item")?;
    let index = unsigned_long(realm, arg(args, 0))?;
    let o = options_of(n).get(index).copied();
    Ok(wrap_opt(realm, n.doc, o))
}

fn select_named_item(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let select = this_node(realm, &this, "namedItem")?;
    let name = arg_str(realm, args, 0)?;
    if name.is_empty() { return Ok(Value::Null); }
    let option = with_doc(select.doc, |doc| doc.select_options(select.node).into_iter().find(|&node| {
        ["id", "name"].iter().any(|attr| doc.attr(node, attr) == Some(name.as_str()) && doc.attr_namespace(node, attr).is_none())
    }));
    Ok(wrap_opt(realm, select.doc, option))
}

fn option_text_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "text")?;
    Ok(Value::str(&with_doc(n.doc, |doc| doc.option_text(n.node))))
}

fn option_text_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "text")?;
    let v = arg_str(realm, args, 0)?;
    set_text_content(realm, n, &v);
    crate::shadow::flush(realm);
    Ok(Value::Undefined)
}

/// `option.label`: the label content attribute when present, else the
/// option's text; setting writes the attribute.
fn option_label_get(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "label")?;
    // (The label attribute in no namespace, not a namespaced one.)
    match find_attr_ns(n, None, "label").map(|(_, v)| v) {
        Some(l) => Ok(Value::str(&l)),
        None => option_text_get(realm, this, args),
    }
}

fn option_label_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "label")?;
    let v = arg_str(realm, args, 0)?;
    set_attribute(realm, n, "label", Some(&v));
    Ok(Value::Undefined)
}

fn option_value_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "value")?;
    Ok(Value::str(&with_doc(n.doc, |doc| doc.option_value(n.node))))
}

fn option_selected_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "selected")?;
    Ok(Value::Bool(with_doc(n.doc, |doc| doc.is_option_selected(n.node))))
}

fn option_selected_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "selected")?;
    let selected = realm.to_boolean(&arg(args, 0));
    let select = with_doc(n.doc, |doc| {
        doc.set_option_selected(n.node, selected);
        doc.option_select(n.node)
    });
    if let Some(node) = select { update_selectedcontent(realm, NodeRef { doc: n.doc, node }); }
    if n.doc == 0 { mark_dirty(); }
    Ok(Value::Undefined)
}

fn option_default_selected_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "defaultSelected")?;
    Ok(Value::Bool(get_attribute(n, "selected").is_some()))
}

fn option_default_selected_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "defaultSelected")?;
    let selected = realm.to_boolean(&arg(args, 0));
    set_attribute(realm, n, "selected", if selected { Some("") } else { None });
    Ok(Value::Undefined)
}

fn option_index(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "index")?;
    let sel = with_doc(n.doc, |doc| doc.ancestor_or_self(n.node, |a| doc.is_element(a, "select")));
    let idx = sel.and_then(|s| options_of(NodeRef { doc: n.doc, node: s }).iter().position(|o| *o == n.node)).unwrap_or(0);
    Ok(Value::Number(idx as f64))
}

fn option_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str_opt(realm, args, 0)?.unwrap_or_default();
    let value = arg_str_opt(realm, args, 1)?;
    let default_selected = args.get(2).map(|v| realm.to_boolean(v)).unwrap_or(false);
    let selected = args.get(3).map(|v| realm.to_boolean(v)).unwrap_or(false);
    let node = with_doc(0, |doc| {
        let mut attrs = Vec::new();
        if let Some(v) = &value {
            attrs.push(("value".to_string(), v.clone()));
        }
        if default_selected {
            attrs.push(("selected".to_string(), String::new()));
        }
        let o = doc.create_element("option", attrs);
        doc.initialize_option_selected(o, selected);
        if !text.is_empty() {
            let t = doc.create_text(&text);
            doc.append_child(o, t);
        }
        o
    });
    Ok(wrap_main(realm, node))
}

// form ------------------------------------------------------------------------

fn form_elements(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "elements")?;
    let els: Vec<NodeRef> = with_doc(n.doc, |doc| {
        doc.form_controls(n.node)
            .filter(|&d| !(doc.is_element(d, "input") && doc.attr(d, "type").is_some_and(|t| t.eq_ignore_ascii_case("image"))))
            .map(|d| NodeRef { doc: n.doc, node: d })
            .collect()
    });
    Ok(node::html_collection(realm, els))
}

pub(crate) fn form_elements_stamp(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let node = this_node(realm, &arg(args, 0), "elements")?;
    let epoch = with_doc(node.doc, |doc| doc.epoch());
    Ok(Value::str(&format!("{}:{epoch}", node.doc)))
}

fn form_length(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "length")?;
    let c = with_doc(n.doc, |doc| doc.form_controls(n.node)
        .filter(|&d| !(doc.is_element(d, "input") && doc.attr(d, "type").is_some_and(|t| t.eq_ignore_ascii_case("image"))))
        .count());
    Ok(Value::Number(c as f64))
}

fn form_submit(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "submit")?;
    crate::events::complete_form_submission(realm, n, None);
    Ok(Value::Undefined)
}

fn form_request_submit(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "requestSubmit")?;
    let submitter = checked_submitter(realm, n, arg(args, 0))?;
    crate::events::submit_from_activation(realm, n, submitter);
    Ok(Value::Undefined)
}

pub(crate) fn checked_submitter(realm: &mut Realm, form: NodeRef, value: Value) -> JsResult<Option<NodeId>> {
    if matches!(value.v(), V::Null | V::Undefined) {
        return Ok(None);
    }
    let Some(submitter) = node_of(realm, &value) else {
        return realm.type_error("The submitter is not a submit button.");
    };
    let (button, owner) = with_doc(submitter.doc, |doc| {
        let button = doc.is_submit_button(submitter.node);
        (button, button.then(|| doc.form_owner(submitter.node)).flatten())
    });
    if !button {
        return realm.type_error("The submitter is not a submit button.");
    }
    if submitter.doc != form.doc || owner != Some(form.node) {
        return Err(crate::misc::dom_exception(realm, "NotFoundError", "The submitter is not owned by this form."));
    }
    Ok(Some(submitter.node))
}

pub(crate) fn form_reset(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "reset")?;
    let r = crate::events::dispatch(realm, TargetKey::Node(n), "reset", crate::EventInit::simple(true, true), false);
    if r.default_prevented {
        return Ok(Value::Undefined);
    }
    let controls: Vec<NodeId> = with_doc(n.doc, |doc| doc.form_controls(n.node).filter(|&d| matches!(doc.tag(d), Some("input" | "select" | "textarea"))).collect());
    // Resetting clears the user validity (HTML "reset algorithm").
    with_doc(n.doc, |doc| {
        for &c in &controls {
            if doc.attr(c, rabbithole_css::selector::USER_VALIDITY_ATTR).is_some() {
                doc.set_state_attr(c, rabbithole_css::selector::USER_VALIDITY_ATTR, None);
            }
        }
    });
    let outputs: Vec<(NodeId, String)> = with_doc(n.doc, |doc| {
        let ids: Vec<NodeId> = doc.form_controls(n.node).filter(|&d| doc.is_element(d, "output")).collect();
        ids.into_iter().filter_map(|d| Some((d, doc.output_defaults.remove(&d)?))).collect()
    });
    for (output, default) in outputs {
        crate::node::set_text_content(realm, NodeRef { doc: n.doc, node: output }, &default);
    }
    for c in controls {
        let cr = NodeRef { doc: n.doc, node: c };
        let tag = tag_of(cr).unwrap_or_default();
        match tag.as_str() {
            "select" => {
                let changed = with_doc(cr.doc, |doc| {
                    let previous = doc.first_selected_option(cr.node);
                    doc.reset_select(cr.node);
                    previous != doc.first_selected_option(cr.node)
                });
                if changed {
                    update_selectedcontent(realm, cr);
                }
                if cr.doc == 0 { mark_dirty(); }
            }
            _ => {
                let ty = get_attribute(cr, "type").map(|t| t.to_ascii_lowercase()).unwrap_or_default();
                if matches!(ty.as_str(), "checkbox" | "radio") {
                    // Back to the default checkedness.
                    set_checkedness(cr, None);
                } else {
                    // Back to the default value.
                    with_doc(cr.doc, |doc| doc.set_control_value(cr.node, None));
                    if cr.doc == 0 {
                        mark_dirty();
                    }
                }
            }
        }
    }
    Ok(Value::Undefined)
}

fn form_check_validity(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "checkValidity")?;
    let ok = with_doc(n.doc, |doc| {
        doc.descendants(n.node).all(|d| {
            !(doc.is_element(d, "input") && doc.attr(d, "required").is_some() && doc.control_value(d).map(|v| v.is_empty()).unwrap_or(true))
        })
    });
    Ok(Value::Bool(ok))
}

// image ---------------------------------------------------------------------

fn img_engine_state(n: NodeRef) -> Option<(u32, u32, bool, String)> {
    if n.doc != 0 {
        return None;
    }
    with_env(|env| env.image_state(n.node))
}

fn img_natural_width(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "naturalWidth")?;
    if let Some((w, _, _, _)) = img_engine_state(n) {
        return Ok(Value::Number(w as f64));
    }
    Ok(Value::Number(node_rect(n).w.round() as f64))
}

fn img_natural_height(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "naturalHeight")?;
    if let Some((_, h, _, _)) = img_engine_state(n) {
        return Ok(Value::Number(h as f64));
    }
    Ok(Value::Number(node_rect(n).h.round() as f64))
}

/// `imageLoadNow(img)`: `decode()` forces a deferred load.
pub(crate) fn image_load_now(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(n) = node_of(realm, &arg(args, 0)).filter(|n| n.doc == 0) {
        with_env(|env| env.image_load_now(n.node));
    }
    Ok(Value::Undefined)
}

fn img_complete(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "complete")?;
    Ok(Value::Bool(img_engine_state(n).map(|s| s.2).unwrap_or(true)))
}

fn img_current_src(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "currentSrc")?;
    match img_engine_state(n) {
        Some((_, _, _, src)) if !src.is_empty() => Ok(Value::str(&src)),
        // No current request: "" for an absent or empty src.
        _ if get_attribute(n, "src").is_none_or(|s| s.is_empty()) => Ok(Value::str("")),
        _ => img_src_get(realm, this, args),
    }
}

/// An img's crossorigin or referrerpolicy attribute changed: a change of
/// its state is a relevant mutation (the image data is updated again).
pub(crate) fn img_fetch_attribute_changed(n: NodeRef, name: &str, old: Option<&str>, new: Option<&str>) {
    // (Lazy images whose load is deferred stay deferred.)
    let is_img = with_doc(n.doc, |doc| doc.element(n.node).is_some_and(|e| {
        e.tag == "img" && e.ns == rabbithole_dom::Namespace::Html && !e.attr("loading").is_some_and(|l| l.eq_ignore_ascii_case("lazy"))
    }));
    if !is_img {
        return;
    }
    let state = |v: Option<&str>| -> String {
        match (name, v) {
            ("crossorigin", None) => "none".into(),
            ("crossorigin", Some(v)) if v.eq_ignore_ascii_case("use-credentials") => "use-credentials".into(),
            ("crossorigin", Some(_)) => "anonymous".into(),
            (_, Some(v)) if ["no-referrer", "no-referrer-when-downgrade", "same-origin", "origin", "strict-origin", "origin-when-cross-origin", "strict-origin-when-cross-origin", "unsafe-url"].iter().any(|k| k.eq_ignore_ascii_case(v)) => v.to_ascii_lowercase(),
            _ => String::new(),
        }
    };
    if state(old) != state(new) {
        with_env(|env| env.image_src_changed(n.node));
    }
}

/// `srcset`/`sizes` setters: reflect, then let the engine reselect.
fn img_srcset_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "srcset")?;
    let v = arg_str(realm, args, 0)?;
    set_attribute(realm, n, "srcset", Some(&v));
    if n.doc == 0 {
        with_env(|env| env.image_src_changed(n.node));
    }
    Ok(Value::Undefined)
}

fn img_srcset_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "srcset")?;
    Ok(Value::str(&get_attribute(n, "srcset").unwrap_or_default()))
}

fn img_decode(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let (p, resolve, _) = realm.new_promise();
    realm.call(Value::Object(resolve), Value::Undefined, &[Value::Undefined])?;
    Ok(Value::Object(p))
}

fn image_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let target = realm.new_target();
    if target.is_undefined() {
        return realm.type_error("Image must be constructed with new");
    }
    let w = args.first().filter(|v| !v.is_undefined()).map(|v| realm.to_uint32(v.clone())).transpose()?;
    let h = args.get(1).filter(|v| !v.is_undefined()).map(|v| realm.to_uint32(v.clone())).transpose()?;
    let prototype = realm.get_str(target, "prototype")?.as_object();
    let node = with_doc(0, |doc| {
        let mut attrs = Vec::new();
        if let Some(w) = w {
            attrs.push(("width".to_string(), w.to_string()));
        }
        if let Some(h) = h {
            attrs.push(("height".to_string(), h.to_string()));
        }
        doc.create_element("img", attrs)
    });
    let image = wrap_main(realm, node);
    if let Some(prototype) = prototype {
        realm.obj_mut(image.as_object().expect("image wrapper")).set_proto(Some(prototype));
    }
    Ok(image)
}

/// Setting `img.src` from script fires `load` asynchronously (we cannot
/// fetch asynchronously; the image appears on the next layout).
fn img_src_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "src")?;
    let v = arg_str(realm, args, 0)?;
    set_attribute(realm, n, "src", Some(&v));
    // The engine fetches the image and fires `load`/`error` when done.
    if n.doc == 0 && with_env(|env| env.image_src_changed(n.node)) {
        return Ok(Value::Undefined);
    }
    state().borrow_mut().pending_script_events.push((n, "load"));
    let f = state().borrow().protos.get("__deliver_script_events").copied();
    if let Some(f) = f {
        realm.enqueue_callback(Value::Object(f), Value::Undefined, Vec::new());
    }
    Ok(Value::Undefined)
}

fn img_src_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "src")?;
    // A reflected URL: absent is "", anything else parses against the base
    // ("" being the document's base URL itself).
    let Some(raw) = get_attribute(n, "src") else { return Ok(Value::str("")) };
    Ok(Value::str(&crate::node::node_base_url(n).join(raw.trim_matches(|c: char| c <= ' ')).map(|u| u.to_string()).unwrap_or(raw)))
}

// script / style / link / template / canvas / media ---------------------------------

fn script_text_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "text")?;
    Ok(Value::str(&with_doc(n.doc, |doc| doc.text_content(n.node))))
}

/// `async`: true while "force async" is set, else the content attribute.
fn script_async_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "async")?;
    let forced = n.doc == 0 && state().borrow().force_async_scripts.get(&n.node) == Some(&true);
    Ok(Value::Bool(forced || get_attribute(n, "async").is_some()))
}

fn script_async_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "async")?;
    let on = realm.to_boolean(&arg(args, 0));
    if n.doc == 0 {
        if let Some(flag) = state().borrow_mut().force_async_scripts.get_mut(&n.node) {
            *flag = false;
        }
    }
    set_attribute(realm, n, "async", on.then_some(""));
    Ok(Value::Undefined)
}

fn script_text_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "text")?;
    let v = crate::csp::trusted_string(realm, "TrustedScript", arg(args, 0), "HTMLScriptElement text")?;
    set_text_content(realm, n, &v);
    Ok(Value::Undefined)
}

fn style_sheet(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "sheet")?;
    let href = get_attribute(n, "href");
    let rules = realm.new_array_value(vec![]);
    let o = object_from(realm, vec![("href", href.map(|h| Value::str(&h)).unwrap_or(Value::Null)), ("cssRules", rules.clone()), ("rules", rules), ("disabled", Value::Bool(false)), ("type", Value::str("text/css"))]);
    if let V::Object(id) = o.v() {
        realm.define_method(id, "insertRule", 2, sheet_insert_rule);
        realm.define_method(id, "deleteRule", 1, e_noop);
        realm.define_method(id, "addRule", 3, sheet_insert_rule);
        realm.define_method(id, "removeRule", 1, e_noop);
        let owner = wrap(realm, n);
        realm.define_property(id, "ownerNode", owner, CONFIGURABLE);
    }
    Ok(o)
}

/// `sheet.insertRule(text)`: append the rule text to the owning `<style>`.
fn sheet_insert_rule(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let owner = realm.get_str(this, "ownerNode")?;
    let rule = arg_str(realm, args, 0)?;
    if let Some(n) = node_of(realm, &owner) {
        if tag_of(n).as_deref() == Some("style") {
            let cur = with_doc(n.doc, |doc| doc.text_content(n.node));
            set_text_content(realm, n, &format!("{cur}\n{rule}"));
        }
    }
    Ok(Value::Number(0.0))
}

fn template_content(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "content")?;
    let fragment = crate::templates::content(realm, n)?;
    Ok(wrap(realm, fragment))
}

/// `canvas.getContext()` returns null: there is no 2D canvas yet.
fn canvas_get_context(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Null)
}

fn canvas_to_data_url(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::str("data:,"))
}

/// Queue media events (fired asynchronously, not bubbling).
fn queue_media_events(realm: &mut Realm, n: NodeRef, events: &[&'static str]) {
    for e in events {
        state().borrow_mut().pending_script_events.push((n, e));
    }
    let f = state().borrow().protos.get("__deliver_script_events").copied();
    if let Some(f) = f {
        realm.enqueue_callback(Value::Object(f), Value::Undefined, Vec::new());
    }
}

fn media_set_state(realm: &mut Realm, this: &Value, key: &str, v: Value) {
    if let V::Object(o) = this.v() {
        realm.define_property(o, key, v, rabbithole_js::HIDDEN | ENUMERABLE);
    }
}

/// `play()`: playback state flips to playing (`play`/`playing` events) and
/// the returned promise resolves. There is no audio/video output; the
/// element shows its poster and native controls.
fn media_play(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let was_paused = realm.get_str(this.clone(), "paused").map(|v| v.truthy()).unwrap_or(true);
    media_set_state(realm, &this, "paused", Value::Bool(false));
    if was_paused {
        if let Some(n) = node_of(realm, &this) {
            queue_media_events(realm, n, &["play", "playing"]);
        }
    }
    let (p, resolve, _) = realm.new_promise();
    realm.call(Value::Object(resolve), Value::Undefined, &[Value::Undefined])?;
    Ok(Value::Object(p))
}

fn media_pause(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let was_paused = realm.get_str(this.clone(), "paused").map(|v| v.truthy()).unwrap_or(true);
    media_set_state(realm, &this, "paused", Value::Bool(true));
    if !was_paused {
        if let Some(n) = node_of(realm, &this) {
            queue_media_events(realm, n, &["pause"]);
        }
    }
    Ok(Value::Undefined)
}

fn media_load(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    media_set_state(realm, &this, "paused", Value::Bool(true));
    if let Some(n) = node_of(realm, &this) {
        queue_media_events(realm, n, &["emptied", "loadstart"]);
    }
    Ok(Value::Undefined)
}

/// No audio/video codecs are available for playback: `""` for everything
/// (scripts then fall back to posters / static content).
fn media_can_play_type(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::str(""))
}

/// A frame of this document whose post-connection setup is still to run.
fn frame_pending_setup(n: NodeRef) -> bool {
    n.doc == 0 && { let st = state(); let st = st.borrow(); !st.frames_pending_setup.is_empty() && st.frames_pending_setup.contains(&n.node) }
}

fn iframe_content_window(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "contentWindow")?;
    if frame_pending_setup(n) {
        return Ok(Value::Null);
    }
    let id = with_env(|env| if n.doc == 0 { env.ensure_frame(n.node) }
        else if let Some(frame) = frame_id_of(n.doc) { env.ensure_frame_in(frame, n.node) }
        else { None });
    crate::frames::window_for_observer(realm, id)
}

/// The frame's document, when it is same-origin (null otherwise).
fn iframe_content_document(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "contentDocument")?;
    if frame_pending_setup(n) {
        return Ok(Value::Null);
    }
    let Some(id) = with_env(|env| if n.doc == 0 { env.ensure_frame(n.node) }
        else if let Some(frame) = frame_id_of(n.doc) { env.ensure_frame_in(frame, n.node) }
        else { None }) else { return Ok(Value::Null) };
    Ok(crate::frames::frame_document_value(realm, id))
}

/// HTML "labelable elements" (form-associated custom elements aside).
fn is_labelable(doc: &Document, n: NodeId) -> bool {
    doc.element(n).is_some_and(|e| {
        e.ns == rabbithole_dom::Namespace::Html
            && match e.tag.as_str() {
                "button" | "meter" | "output" | "progress" | "select" | "textarea" => true,
                "input" => !e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")),
                _ => false,
            }
    })
}

/// The root of `n`'s tree (its document, shadow root or detached subtree).
fn tree_root(doc: &Document, n: NodeId) -> NodeId {
    let mut cur = n;
    while let Some(p) = doc.parent(cur) {
        cur = p;
    }
    cur
}

/// A label's labeled control: the labelable element whose ID is its `for`
/// attribute (first in tree order in its tree), else its first labelable
/// descendant.
fn labeled_control(doc: &Document, label: NodeId) -> Option<NodeId> {
    match doc.attr(label, "for") {
        Some("") => None,
        Some(id) => {
            let root = tree_root(doc, label);
            let target = doc.descendants(root).find(|&d| doc.element(d).is_some_and(|e| e.id() == Some(id)))?;
            is_labelable(doc, target).then_some(target)
        }
        None => doc.descendants(label).skip(1).find(|&d| is_labelable(doc, d)),
    }
}

fn label_control(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "control")?;
    let target = with_doc(n.doc, |doc| labeled_control(doc, n.node));
    Ok(wrap_opt(realm, n.doc, target))
}

fn svg_get_bbox(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "getBBox")?;
    let r = node_rect(n);
    Ok(dom_rect(realm, 0.0, 0.0, r.w, r.h))
}

fn svg_owner(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "ownerSVGElement")?;
    let o = with_doc(n.doc, |doc| doc.ancestor_or_self(n.node, |a| a != n.node && doc.is_element(a, "svg")));
    Ok(wrap_opt(realm, n.doc, o))
}

pub(crate) const EVENT_HANDLER_NAMES: &[&str] = &[
    "click", "dblclick", "mousedown", "mouseup", "mousemove", "mouseover", "mouseout", "mouseenter", "mouseleave", "contextmenu", "wheel",
    "keydown", "keyup", "keypress", "input", "change", "submit", "reset", "focus", "blur", "focusin", "focusout", "load", "error", "abort",
    "scroll", "resize", "touchstart", "touchend", "touchmove", "touchcancel", "pointerdown", "pointerup", "pointermove", "pointerover",
    "pointerout", "pointerenter", "pointerleave", "pointercancel", "drag", "dragstart", "dragend", "dragover", "dragenter", "dragleave", "drop",
    "animationstart", "animationend", "animationiteration", "transitionend", "transitionstart", "select", "invalid", "toggle", "play", "pause",
    "ended", "canplay", "loadeddata", "loadedmetadata", "timeupdate", "volumechange", "cut", "copy", "paste", "beforeinput", "compositionstart",
    "compositionend", "auxclick", "search", "contentvisibilityautostatechange", "scrollsnapchange", "scrollsnapchanging",
];

pub(crate) fn install(realm: &mut Realm) {
    let el = define_class(realm, "Element", Some("Node"), illegal_ctor);
    crate::node::install_parent_node(realm, el);
    crate::node::install_get_elements_by(realm, el);
    crate::node::install_child_node(realm, el);
    crate::node::install_non_document_type_child_node(realm, el);
    let acc = |realm: &mut Realm, name: &str, g: rabbithole_js::NativeFn, s: Option<rabbithole_js::NativeFn>| realm.define_accessor(el, name, Some(g), s, ACC);
    acc(realm, "tagName", node_read!(e_tag_name), None);
    acc(realm, "localName", node_read!(e_local_name), None);
    acc(realm, "namespaceURI", node_read!(e_namespace_uri), None);
    acc(realm, "prefix", node_read!(e_prefix), None);
    acc(realm, "id", node_read!(e_id_get), Some(node_read!(id_set)));
    acc(realm, "className", node_read!(e_class_name_get), Some(node_read!(e_class_name_set)));
    acc(realm, "classList", e_class_list, Some(e_class_list_set));
    acc(realm, "part", e_part, Some(e_part_set));
    acc(realm, "attributes", node_read!(e_attributes), None);
    acc(realm, "innerHTML", e_inner_html_get, Some(e_inner_html_set));
    acc(realm, "outerHTML", e_outer_html_get, Some(e_outer_html_set));
    acc(realm, "clientWidth", e_client_width, None);
    acc(realm, "clientHeight", e_client_height, None);
    acc(realm, "clientTop", e_client_top, None);
    acc(realm, "clientLeft", e_client_left, None);
    acc(realm, "scrollWidth", e_scroll_width, None);
    acc(realm, "scrollHeight", e_scroll_height, None);
    acc(realm, "scrollTop", e_scroll_top_get, Some(e_scroll_top_set));
    acc(realm, "scrollLeft", e_scroll_left_get, Some(e_scroll_left_set));
    reflect(realm, el, "slot", "slot", Reflect::Str);
    let m = |realm: &mut Realm, name: &str, arity: u32, f: rabbithole_js::NativeFn| {
        realm.define_method(el, name, arity, f);
    };
    m(realm, "getAttribute", 1, node_read!(e_get_attribute));
    m(realm, "getAttributeNS", 2, node_read!(e_get_attribute_ns));
    m(realm, "setAttribute", 2, node_read!(e_set_attribute));
    m(realm, "setAttributeNS", 3, node_read!(e_set_attribute_ns));
    m(realm, "removeAttribute", 1, node_read!(e_remove_attribute));
    m(realm, "removeAttributeNS", 2, node_read!(e_remove_attribute_ns));
    m(realm, "hasAttribute", 1, node_read!(e_has_attribute));
    m(realm, "hasAttributeNS", 2, node_read!(e_has_attribute_ns));
    m(realm, "hasAttributes", 0, node_read!(e_has_attributes));
    m(realm, "getAttributeNames", 0, node_read!(e_get_attribute_names));
    m(realm, "toggleAttribute", 1, node_read!(e_toggle_attribute));
    m(realm, "getAttributeNode", 1, node_read!(e_get_attribute_node));
    m(realm, "setAttributeNode", 1, node_read!(e_set_attribute_node));
    m(realm, "matches", 1, e_matches);
    m(realm, "webkitMatchesSelector", 1, e_matches);
    m(realm, "msMatchesSelector", 1, e_matches);
    m(realm, "closest", 1, e_closest);
    m(realm, "insertAdjacentHTML", 2, e_insert_adjacent_html);
    m(realm, "getHTML", 0, get_html);
    m(realm, "insertAdjacentElement", 2, e_insert_adjacent_element);
    m(realm, "insertAdjacentText", 2, e_insert_adjacent_text);
    m(realm, "getBoundingClientRect", 0, e_get_bounding_client_rect);
    m(realm, "getClientRects", 0, e_get_client_rects);
    m(realm, "scrollIntoView", 1, e_scroll_into_view);
    m(realm, "scrollIntoViewIfNeeded", 1, e_scroll_into_view);
    m(realm, "scrollTo", 2, e_scroll_to);
    m(realm, "scroll", 2, e_scroll_to);
    m(realm, "scrollBy", 2, e_scroll_by);
    m(realm, "animate", 2, e_animate);
    m(realm, "getAnimations", 0, e_get_animations);
    m(realm, "requestFullscreen", 0, e_rejected_promise);
    m(realm, "setPointerCapture", 1, set_pointer_capture);
    m(realm, "releasePointerCapture", 1, release_pointer_capture);
    m(realm, "hasPointerCapture", 1, has_pointer_capture);
    m(realm, "checkVisibility", 0, node_true);
    for (prop, attr) in [
        ("role", "role"),
        ("ariaAtomic", "aria-atomic"),
        ("ariaAutoComplete", "aria-autocomplete"),
        ("ariaBrailleLabel", "aria-braillelabel"),
        ("ariaBrailleRoleDescription", "aria-brailleroledescription"),
        ("ariaBusy", "aria-busy"),
        ("ariaChecked", "aria-checked"),
        ("ariaColCount", "aria-colcount"),
        ("ariaColIndex", "aria-colindex"),
        ("ariaColIndexText", "aria-colindextext"),
        ("ariaColSpan", "aria-colspan"),
        ("ariaCurrent", "aria-current"),
        ("ariaDescription", "aria-description"),
        ("ariaDisabled", "aria-disabled"),
        ("ariaExpanded", "aria-expanded"),
        ("ariaHasPopup", "aria-haspopup"),
        ("ariaHidden", "aria-hidden"),
        ("ariaInvalid", "aria-invalid"),
        ("ariaKeyShortcuts", "aria-keyshortcuts"),
        ("ariaLabel", "aria-label"),
        ("ariaLevel", "aria-level"),
        ("ariaLive", "aria-live"),
        ("ariaModal", "aria-modal"),
        ("ariaMultiLine", "aria-multiline"),
        ("ariaMultiSelectable", "aria-multiselectable"),
        ("ariaOrientation", "aria-orientation"),
        ("ariaPlaceholder", "aria-placeholder"),
        ("ariaPosInSet", "aria-posinset"),
        ("ariaPressed", "aria-pressed"),
        ("ariaReadOnly", "aria-readonly"),
        ("ariaRelevant", "aria-relevant"),
        ("ariaRequired", "aria-required"),
        ("ariaRoleDescription", "aria-roledescription"),
        ("ariaRowCount", "aria-rowcount"),
        ("ariaRowIndex", "aria-rowindex"),
        ("ariaRowIndexText", "aria-rowindextext"),
        ("ariaRowSpan", "aria-rowspan"),
        ("ariaSelected", "aria-selected"),
        ("ariaSetSize", "aria-setsize"),
        ("ariaSort", "aria-sort"),
        ("ariaValueMax", "aria-valuemax"),
        ("ariaValueMin", "aria-valuemin"),
        ("ariaValueNow", "aria-valuenow"),
        ("ariaValueText", "aria-valuetext"),
    ] {
        reflect(realm, el, prop, attr, Reflect::NullableStr);
    }
    crate::aria::install(realm, el);

    let html = define_class(realm, "HTMLElement", Some("Element"), crate::host::html_element_ctor);
    let hacc = |realm: &mut Realm, name: &str, g: rabbithole_js::NativeFn, s: Option<rabbithole_js::NativeFn>| realm.define_accessor(html, name, Some(g), s, ACC);
    hacc(realm, "innerText", e_inner_text_get, Some(e_inner_text_set));
    hacc(realm, "outerText", e_inner_text_get, Some(e_outer_text_set));
    hacc(realm, "dataset", e_dataset, None);
    hacc(realm, "style", node_read!(e_style), Some(node_read!(e_style_set)));
    hacc(realm, "hidden", e_hidden_get, Some(e_hidden_set));
    hacc(realm, "tabIndex", e_tab_index_get, Some(e_tab_index_set));
    hacc(realm, "contentEditable", e_content_editable_get, Some(e_content_editable_set));
    hacc(realm, "isContentEditable", e_is_content_editable, None);
    hacc(realm, "offsetWidth", e_offset_width, None);
    hacc(realm, "offsetHeight", e_offset_height, None);
    hacc(realm, "offsetTop", e_offset_top, None);
    hacc(realm, "offsetLeft", e_offset_left, None);
    hacc(realm, "offsetParent", e_offset_parent, None);
    for (prop, attr) in [("title", "title"), ("lang", "lang"), ("accessKey", "accesskey"), ("autocapitalize", "autocapitalize")] {
        reflect(realm, html, prop, attr, Reflect::Str);
    }
    reflect(realm, html, "popover", "popover", Reflect::Popover);
    reflect(realm, html, "draggable", "draggable", Reflect::Draggable);
    reflect(realm, html, "spellcheck", "spellcheck", Reflect::Spellcheck);
    reflect(realm, html, "inert", "inert", Reflect::Bool);
    reflect(realm, html, "translate", "translate", Reflect::Bool);
    realm.define_method(html, "focus", 0, e_focus);
    realm.define_method(html, "blur", 0, e_blur);
    realm.define_method(html, "click", 0, e_click);
    // Dispatches like the host's own clicks (see `dispatchEvent`).
    realm.mark_gc_safe(html, "click");
    realm.define_method(html, "showPopover", 0, e_noop);
    realm.define_method(html, "hidePopover", 0, e_noop);
    realm.define_method(html, "togglePopover", 0, e_noop);

    for name in [
        "HTMLDivElement", "HTMLSpanElement", "HTMLParagraphElement", "HTMLUListElement", "HTMLOListElement", "HTMLLIElement", "HTMLBodyElement", "HTMLHtmlElement", "HTMLHeadElement", "HTMLTableElement", "HTMLTableRowElement", "HTMLTableCellElement", "HTMLTableSectionElement", "HTMLHeadingElement", "HTMLBRElement", "HTMLHRElement", "HTMLPreElement", "HTMLMetaElement", "HTMLTitleElement", "HTMLDListElement", "HTMLFieldSetElement", "HTMLLegendElement", "HTMLDetailsElement", "HTMLDialogElement", "HTMLSourceElement", "HTMLPictureElement", "HTMLObjectElement", "HTMLBaseElement", "HTMLAreaElement", "HTMLProgressElement", "HTMLTimeElement", "HTMLDataElement", "HTMLSlotElement", "HTMLMenuElement", "HTMLQuoteElement", "HTMLFontElement", "HTMLFrameElement", "HTMLModElement", "HTMLTableCaptionElement", "HTMLTableColElement", "HTMLOptGroupElement", "HTMLDataListElement", "HTMLTrackElement", "HTMLParamElement", "HTMLMarqueeElement", "HTMLUnknownElement",
        "HTMLEmbedElement", "HTMLFrameSetElement", "HTMLMapElement", "HTMLMeterElement", "HTMLOutputElement", "HTMLDirectoryElement", "HTMLSelectedContentElement",
    ] {
        define_class(realm, name, Some("HTMLElement"), crate::host::html_element_ctor);
    }
    // Reflected attributes of common elements.
    let meta = proto("HTMLMetaElement");
    reflect(realm, meta, "name", "name", Reflect::Str);
    reflect(realm, meta, "content", "content", Reflect::Str);
    reflect(realm, meta, "httpEquiv", "http-equiv", Reflect::Str);
    reflect(realm, meta, "media", "media", Reflect::Str);
    let base = proto("HTMLBaseElement");
    reflect(realm, base, "href", "href", Reflect::Url);
    reflect(realm, base, "target", "target", Reflect::Str);
    let object = proto("HTMLObjectElement");
    realm.define_accessor(object, "contentWindow", Some(iframe_content_window), None, ACC);
    realm.define_accessor(object, "contentDocument", Some(iframe_content_document), None, ACC);
    reflect(realm, object, "data", "data", Reflect::Url);
    reflect(realm, object, "type", "type", Reflect::Str);
    reflect(realm, object, "name", "name", Reflect::Str);
    reflect(realm, object, "useMap", "usemap", Reflect::Str);
    let source = proto("HTMLSourceElement");
    reflect(realm, source, "src", "src", Reflect::Url);
    reflect(realm, source, "srcset", "srcset", Reflect::Str);
    reflect(realm, source, "sizes", "sizes", Reflect::Str);
    reflect(realm, source, "media", "media", Reflect::Str);
    reflect(realm, source, "type", "type", Reflect::Str);
    let time = proto("HTMLTimeElement");
    reflect(realm, time, "dateTime", "datetime", Reflect::Str);
    let data = proto("HTMLDataElement");
    reflect(realm, data, "value", "value", Reflect::Str);
    let cell = proto("HTMLTableCellElement");
    reflect(realm, cell, "headers", "headers", Reflect::Str);
    let ol = proto("HTMLOListElement");
    reflect(realm, ol, "reversed", "reversed", Reflect::Bool);
    let quote = proto("HTMLQuoteElement");
    reflect(realm, quote, "cite", "cite", Reflect::Url);
    let details = proto("HTMLDetailsElement");
    reflect(realm, details, "open", "open", Reflect::Bool);
    let dialog = proto("HTMLDialogElement");
    reflect(realm, dialog, "open", "open", Reflect::Bool);
    realm.define_method(dialog, "show", 0, dialog_show);
    realm.define_method(dialog, "showModal", 0, dialog_show_modal);
    realm.define_method(dialog, "close", 0, dialog_close);
    realm.define_method(dialog, "requestClose", 0, dialog_request_close);
    let tsec = proto("HTMLTableSectionElement");
    realm.define_method(tsec, "insertRow", 1, table_insert_row);
    let table = proto("HTMLTableElement");
    realm.define_method(table, "insertRow", 1, table_insert_row);
    realm.define_accessor(table, "rows", Some(table_rows), None, ACC);
    realm.define_accessor(table, "tBodies", Some(table_bodies), None, ACC);
    let trow = proto("HTMLTableRowElement");
    realm.define_method(trow, "insertCell", 1, row_insert_cell);
    realm.define_accessor(trow, "cells", Some(n_children_alias), None, ACC);
    realm.define_accessor(trow, "rowIndex", Some(row_index), None, ACC);
    let base = proto("HTMLBaseElement");
    reflect(realm, base, "href", "href", Reflect::Url);
    let source = proto("HTMLSourceElement");
    reflect(realm, source, "src", "src", Reflect::Url);
    reflect(realm, source, "srcset", "srcset", Reflect::Str);
    reflect(realm, source, "type", "type", Reflect::Str);
    reflect(realm, source, "media", "media", Reflect::Str);
    let time = proto("HTMLTimeElement");
    reflect(realm, time, "dateTime", "datetime", Reflect::Str);
    let area = proto("HTMLAreaElement");
    realm.define_accessor(area, "href", Some(a_href_get), Some(a_href_set), ACC);

    // --- HTMLAnchorElement
    let a = define_class(realm, "HTMLAnchorElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_accessor(a, "href", Some(a_href_get), Some(a_href_set), ACC);
    for (name, g) in [("protocol", a_protocol as rabbithole_js::NativeFn), ("host", a_host), ("hostname", a_hostname), ("port", a_port), ("pathname", a_pathname), ("search", a_search), ("hash", a_hash), ("origin", a_origin)] {
        realm.define_accessor(a, name, Some(g), None, ACC);
    }
    realm.define_method(a, "toString", 0, a_to_string);
    for (p, at) in [("target", "target"), ("rel", "rel"), ("download", "download"), ("hreflang", "hreflang"), ("type", "type"), ("ping", "ping"), ("name", "name")] {
        reflect(realm, a, p, at, Reflect::Str);
    }
    realm.define_accessor(a, "relList", Some(e_rel_list), Some(e_rel_list_set), ACC);
    realm.define_accessor(a, "text", Some(a_text_get), Some(n_text_set_alias), ACC);

    // --- HTMLInputElement
    let input = define_class(realm, "HTMLInputElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_accessor(input, "popoverTargetElement", Some(popover_target_get), Some(popover_target_set), ACC);
    realm.define_accessor(input, "value", Some(input_value_get), Some(input_value_set), ACC);
    realm.define_accessor(input, "defaultValue", Some(input_default_value_get), Some(input_default_value_set), ACC);
    realm.define_accessor(input, "checked", Some(input_checked_get), Some(input_checked_set), ACC);
    reflect(realm, input, "defaultChecked", "checked", Reflect::Bool);
    realm.define_accessor(input, "type", Some(input_type_get), Some(input_type_set), ACC);
    realm.define_accessor(input, "form", Some(input_form), None, ACC);
    realm.define_accessor(input, "labels", Some(input_labels), None, ACC);
    realm.define_accessor(input, "files", Some(input_files), None, ACC);
    realm.define_accessor(input, "validity", Some(input_validity), None, ACC);
    realm.define_accessor(input, "validationMessage", Some(empty_string), None, ACC);
    realm.define_accessor(input, "willValidate", Some(node_true), None, ACC);
    realm.define_accessor(input, "selectionStart", Some(input_selection_start), Some(input_selection_start_set), ACC);
    realm.define_accessor(input, "selectionEnd", Some(input_selection_end), Some(input_selection_end_set), ACC);
    realm.define_accessor(input, "selectionDirection", Some(input_selection_direction), Some(input_selection_direction_set), ACC);
    realm.define_accessor(input, "valueAsNumber", Some(input_value_as_number), Some(input_value_as_number_set), ACC);
    realm.define_accessor(input, "list", Some(input_list), None, ACC);
    realm.define_method(input, "select", 0, input_select);
    realm.define_method(input, "setSelectionRange", 2, input_set_selection_range);
    realm.define_method(input, "setRangeText", 1, input_set_range_text);
    realm.define_method(input, "checkValidity", 0, input_check_validity);
    realm.define_method(input, "reportValidity", 0, input_check_validity);
    realm.define_method(input, "setCustomValidity", 1, input_set_custom_validity);
    realm.define_method(input, "stepUp", 0, input_step_up);
    realm.define_method(input, "stepDown", 0, input_step_down);
    realm.define_method(input, "showPicker", 0, e_noop);
    for (p, at) in [("name", "name"), ("placeholder", "placeholder"), ("min", "min"), ("max", "max"), ("step", "step"), ("pattern", "pattern"), ("accept", "accept"), ("alt", "alt"), ("dirName", "dirname")] {
        reflect(realm, input, p, at, Reflect::Str);
    }
    for (p, at) in [("disabled", "disabled"), ("required", "required"), ("readOnly", "readonly"), ("multiple", "multiple"), ("autofocus", "autofocus"), ("indeterminate", "data-rh-indeterminate")] {
        reflect(realm, input, p, at, Reflect::Bool);
    }

    // --- HTMLTextAreaElement
    let ta = define_class(realm, "HTMLTextAreaElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_accessor(ta, "value", Some(input_value_get), Some(input_value_set), ACC);
    realm.define_accessor(ta, "defaultValue", Some(input_default_value_get), Some(n_text_set_alias), ACC);
    realm.define_accessor(ta, "type", Some(input_type_get), None, ACC);
    realm.define_accessor(ta, "form", Some(input_form), None, ACC);
    realm.define_accessor(ta, "labels", Some(input_labels), None, ACC);
    realm.define_accessor(ta, "validity", Some(input_validity), None, ACC);
    realm.define_accessor(ta, "selectionStart", Some(input_selection_start), Some(input_selection_start_set), ACC);
    realm.define_accessor(ta, "selectionEnd", Some(input_selection_end), Some(input_selection_end_set), ACC);
    realm.define_accessor(ta, "selectionDirection", Some(input_selection_direction), Some(input_selection_direction_set), ACC);
    realm.define_accessor(ta, "textLength", Some(ta_text_length), None, ACC);
    realm.define_method(ta, "select", 0, input_select);
    realm.define_method(ta, "setSelectionRange", 2, input_set_selection_range);
    realm.define_method(ta, "setRangeText", 1, input_set_range_text);
    realm.define_method(ta, "checkValidity", 0, input_check_validity);
    realm.define_method(ta, "reportValidity", 0, input_check_validity);
    realm.define_method(ta, "setCustomValidity", 1, input_set_custom_validity);
    for (p, at) in [("name", "name"), ("placeholder", "placeholder"), ("wrap", "wrap")] {
        reflect(realm, ta, p, at, Reflect::Str);
    }
    for (p, at) in [("disabled", "disabled"), ("required", "required"), ("readOnly", "readonly"), ("autofocus", "autofocus")] {
        reflect(realm, ta, p, at, Reflect::Bool);
    }

    // --- HTMLSelectElement / HTMLOptionElement
    let sel = define_class(realm, "HTMLSelectElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_accessor(sel, "value", Some(input_value_get), Some(input_value_set), ACC);
    realm.define_accessor(sel, "type", Some(input_type_get), None, ACC);
    realm.define_accessor(sel, "options", Some(select_options), None, ACC);
    realm.define_accessor(sel, "selectedOptions", Some(select_selected_options), None, ACC);
    realm.define_accessor(sel, "selectedIndex", Some(select_selected_index_get), Some(select_selected_index_set), ACC);
    realm.define_accessor(sel, "length", Some(select_length), Some(select_length_set), ACC);
    realm.define_accessor(sel, "form", Some(input_form), None, ACC);
    realm.define_accessor(sel, "labels", Some(input_labels), None, ACC);
    realm.define_accessor(sel, "validity", Some(input_validity), None, ACC);
    realm.define_method(sel, "add", 2, select_add);
    realm.define_method(sel, "remove", 1, select_remove);
    realm.define_method(sel, "item", 1, select_item);
    realm.define_method(sel, "namedItem", 1, select_named_item);
    realm.define_method(sel, "checkValidity", 0, node_true);
    realm.define_method(sel, "reportValidity", 0, node_true);
    realm.define_method(sel, "setCustomValidity", 1, e_noop);
    reflect(realm, sel, "name", "name", Reflect::Str);
    for (p, at) in [("disabled", "disabled"), ("required", "required"), ("multiple", "multiple"), ("autofocus", "autofocus")] {
        reflect(realm, sel, p, at, Reflect::Bool);
    }
    let opt = define_class(realm, "HTMLOptionElement", Some("HTMLElement"), option_ctor);
    realm.define_accessor(opt, "value", Some(option_value_get), Some(input_value_set), ACC);
    realm.define_accessor(opt, "text", Some(option_text_get), Some(option_text_set), ACC);
    realm.define_accessor(opt, "label", Some(option_label_get), Some(option_label_set), ACC);
    realm.define_accessor(opt, "selected", Some(option_selected_get), Some(option_selected_set), ACC);
    realm.define_accessor(opt, "defaultSelected", Some(option_default_selected_get), Some(option_default_selected_set), ACC);
    realm.define_accessor(opt, "index", Some(option_index), None, ACC);
    realm.define_accessor(opt, "form", Some(input_form), None, ACC);
    reflect(realm, opt, "disabled", "disabled", Reflect::Bool);
    let opt_ctor = realm.obj(opt).props.get(&PropertyKey::str("constructor")).map(|p| p.value.clone()).unwrap_or(Value::Undefined);
    realm.define_global("Option", opt_ctor);

    // --- HTMLFormElement
    let form = define_class(realm, "HTMLFormElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_accessor(form, "elements", Some(form_elements), None, ACC);
    realm.define_accessor(form, "length", Some(form_length), None, ACC);
    realm.define_method(form, "submit", 0, form_submit);
    realm.define_method(form, "requestSubmit", 1, form_request_submit);
    realm.define_method(form, "reset", 0, form_reset);
    realm.define_method(form, "checkValidity", 0, form_check_validity);
    realm.define_method(form, "reportValidity", 0, form_check_validity);
    for (p, at) in [("name", "name"), ("target", "target"), ("acceptCharset", "accept-charset")] {
        reflect(realm, form, p, at, Reflect::Str);
    }
    reflect(realm, form, "noValidate", "novalidate", Reflect::Bool);

    // --- HTMLImageElement
    let img = define_class(realm, "HTMLImageElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_accessor(img, "src", Some(img_src_get), Some(img_src_set), ACC);
    realm.define_accessor(img, "currentSrc", Some(img_current_src), None, ACC);
    realm.define_accessor(img, "srcset", Some(img_srcset_get), Some(img_srcset_set), ACC);
    realm.define_accessor(img, "naturalWidth", Some(img_natural_width), None, ACC);
    realm.define_accessor(img, "naturalHeight", Some(img_natural_height), None, ACC);
    realm.define_accessor(img, "complete", Some(img_complete), None, ACC);
    realm.define_accessor(img, "width", Some(img_width_get), Some(img_width_set), ACC);
    realm.define_accessor(img, "height", Some(img_height_get), Some(img_height_set), ACC);
    realm.define_method(img, "decode", 0, img_decode);
    for (p, at) in [("alt", "alt"), ("sizes", "sizes"), ("useMap", "usemap")] {
        reflect(realm, img, p, at, Reflect::Str);
    }
    reflect(realm, img, "isMap", "ismap", Reflect::Bool);
    let legacy_image = realm.new_native_function_full("Image", 0, image_ctor, None, Vec::new(), true);
    realm.define_property(legacy_image, "prototype", Value::Object(img), 0);
    realm.define_global("Image", Value::Object(legacy_image));

    // --- HTMLScriptElement
    let script = define_class(realm, "HTMLScriptElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_accessor(script, "text", Some(script_text_get), Some(script_text_set), ACC);
    for (p, at) in [("type", "type"), ("charset", "charset"), ("integrity", "integrity")] {
        reflect(realm, script, p, at, Reflect::Str);
    }
    crate::reflect::reflect_trusted(realm, script, "src", "src", Reflect::Url);
    for (p, at) in [("defer", "defer"), ("noModule", "nomodule")] {
        reflect(realm, script, p, at, Reflect::Bool);
    }
    realm.define_accessor(script, "async", Some(script_async_get), Some(script_async_set), ACC);
    // --- HTMLStyleElement / HTMLLinkElement
    let style = define_class(realm, "HTMLStyleElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_accessor(style, "sheet", Some(style_sheet), None, ACC);
    reflect(realm, style, "media", "media", Reflect::Str);
    reflect(realm, style, "disabled", "disabled", Reflect::Bool);
    let link = define_class(realm, "HTMLLinkElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_accessor(link, "sheet", Some(style_sheet), None, ACC);
    realm.define_accessor(link, "relList", Some(e_rel_list), Some(e_rel_list_set), ACC);
    reflect(realm, link, "href", "href", Reflect::Url);
    for (p, at) in [("rel", "rel"), ("type", "type"), ("media", "media"), ("integrity", "integrity"), ("hreflang", "hreflang"), ("imageSrcset", "imagesrcset")] {
        // (`sizes` is a DOMTokenList, reflected from the table in html.js.)
        reflect(realm, link, p, at, Reflect::Str);
    }
    reflect(realm, link, "disabled", "disabled", Reflect::Bool);
    // --- HTMLIFrameElement
    let iframe = define_class(realm, "HTMLIFrameElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_accessor(iframe, "contentWindow", Some(iframe_content_window), None, ACC);
    realm.define_accessor(iframe, "contentDocument", Some(iframe_content_document), None, ACC);
    reflect(realm, iframe, "src", "src", Reflect::Url);
    // (`sandbox` is a DOMTokenList, reflected from the table in html.js.)
    for (p, at) in [("name", "name"), ("allow", "allow"), ("width", "width"), ("height", "height"), ("title", "title")] {
        reflect(realm, iframe, p, at, Reflect::Str);
    }
    crate::reflect::reflect_trusted(realm, iframe, "srcdoc", "srcdoc", Reflect::Str);
    reflect(realm, iframe, "allowFullscreen", "allowfullscreen", Reflect::Bool);
    let frame = { state().borrow().protos.get("HTMLFrameElement").copied() };
    if let Some(frame) = frame {
        realm.define_accessor(frame, "contentWindow", Some(iframe_content_window), None, ACC);
        realm.define_accessor(frame, "contentDocument", Some(iframe_content_document), None, ACC);
        reflect(realm, frame, "src", "src", Reflect::Url);
        for (property, attribute) in [("name","name"),("scrolling","scrolling"),("frameBorder","frameborder")] {
            reflect(realm, frame, property, attribute, Reflect::Str);
        }
        reflect(realm, frame, "noResize", "noresize", Reflect::Bool);
    }
    let frameset = { state().borrow().protos.get("HTMLFrameSetElement").copied() };
    if let Some(frameset) = frameset {
        reflect(realm, frameset, "rows", "rows", Reflect::Str);
        reflect(realm, frameset, "cols", "cols", Reflect::Str);
    }
    // --- HTMLCanvasElement
    let canvas = define_class(realm, "HTMLCanvasElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_method(canvas, "getContext", 1, canvas_get_context);
    realm.define_method(canvas, "toDataURL", 0, canvas_to_data_url);
    realm.define_method(canvas, "toBlob", 1, e_noop);
    realm.define_method(canvas, "captureStream", 0, node_null);
    // --- HTMLButtonElement
    let button = define_class(realm, "HTMLButtonElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_accessor(button, "popoverTargetElement", Some(popover_target_get), Some(popover_target_set), ACC);
    realm.define_accessor(button, "commandForElement", Some(command_target_get), Some(command_target_set), ACC);
    realm.define_accessor(button, "command", Some(button_command_get), Some(button_command_set), ACC);
    realm.define_accessor(button, "type", Some(input_type_get), Some(input_type_set), ACC);
    reflect(realm, button, "value", "value", Reflect::Str);
    realm.define_accessor(button, "form", Some(input_form), None, ACC);
    realm.define_accessor(button, "labels", Some(input_labels), None, ACC);
    realm.define_accessor(button, "validity", Some(input_validity), None, ACC);
    realm.define_method(button, "checkValidity", 0, node_true);
    realm.define_method(button, "reportValidity", 0, node_true);
    realm.define_method(button, "setCustomValidity", 1, e_noop);
    for (p, at) in [("name", "name"), ("formTarget", "formtarget")] {
        reflect(realm, button, p, at, Reflect::Str);
    }
    for (p, at) in [("disabled", "disabled"), ("autofocus", "autofocus"), ("formNoValidate", "formnovalidate")] {
        reflect(realm, button, p, at, Reflect::Bool);
    }
    // --- HTMLLabelElement
    let label = define_class(realm, "HTMLLabelElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_accessor(label, "control", Some(label_control), None, ACC);
    reflect(realm, label, "htmlFor", "for", Reflect::Str);
    // --- HTMLTemplateElement
    let template = define_class(realm, "HTMLTemplateElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_accessor(template, "content", Some(template_content), None, ACC);
    // --- HTMLMediaElement
    let media = define_class(realm, "HTMLMediaElement", Some("HTMLElement"), crate::host::html_element_ctor);
    realm.define_method(media, "play", 0, media_play);
    realm.define_method(media, "pause", 0, media_pause);
    realm.define_method(media, "load", 0, media_load);
    realm.define_method(media, "fastSeek", 1, e_noop);
    realm.define_method(media, "canPlayType", 1, media_can_play_type);
    realm.define_method(media, "addTextTrack", 1, node_null);
    reflect(realm, media, "src", "src", Reflect::Url);
    reflect(realm, media, "currentSrc", "src", Reflect::Url);
    reflect(realm, media, "poster", "poster", Reflect::Url);
    for (p, at) in [("autoplay", "autoplay"), ("controls", "controls"), ("loop", "loop"), ("muted", "muted"), ("playsInline", "playsinline")] {
        reflect(realm, media, p, at, Reflect::Bool);
    }
    for (p, v) in [("paused", Value::Bool(true)), ("ended", Value::Bool(false)), ("duration", Value::Number(f64::NAN)), ("currentTime", Value::Number(0.0)), ("volume", Value::Number(1.0)), ("playbackRate", Value::Number(1.0)), ("readyState", Value::Number(0.0)), ("networkState", Value::Number(0.0)), ("seeking", Value::Bool(false)), ("videoWidth", Value::Number(0.0)), ("videoHeight", Value::Number(0.0)), ("error", Value::Null)] {
        realm.define_property(media, p, v, rabbithole_js::HIDDEN | ENUMERABLE);
    }
    let _ = media;
    define_class(realm, "HTMLVideoElement", Some("HTMLMediaElement"), crate::host::html_element_ctor);
    define_class(realm, "HTMLAudioElement", Some("HTMLMediaElement"), crate::host::html_element_ctor);
    // --- SVGElement
    // MathML elements (MathML Core): GlobalEventHandlers (html.js),
    // HTMLOrSVGElement and ElementCSSInlineStyle.
    let mathml = define_class(realm, "MathMLElement", Some("Element"), illegal_ctor);
    realm.define_accessor(mathml, "tabIndex", Some(e_tab_index_get), Some(e_tab_index_set), ACC);
    realm.define_accessor(mathml, "style", Some(node_read!(e_style)), Some(node_read!(e_style_set)), ACC);
    realm.define_accessor(mathml, "dataset", Some(e_dataset), None, ACC);
    realm.define_method(mathml, "focus", 0, e_focus);
    realm.define_method(mathml, "blur", 0, e_blur);
    // MathML <a> (MathML Core): href, target and HyperlinkElementUtils.
    let ma = define_class(realm, "MathMLAnchorElement", Some("MathMLElement"), illegal_ctor);
    realm.define_accessor(ma, "href", Some(a_href_get), Some(a_href_set), ACC);
    for (name, g) in [("protocol", a_protocol as rabbithole_js::NativeFn), ("host", a_host), ("hostname", a_hostname), ("port", a_port), ("pathname", a_pathname), ("search", a_search), ("hash", a_hash), ("origin", a_origin)] {
        realm.define_accessor(ma, name, Some(g), None, ACC);
    }
    reflect(realm, ma, "target", "target", Reflect::Str);
    reflect(realm, ma, "rel", "rel", Reflect::Str);
    realm.define_accessor(ma, "relList", Some(e_rel_list), Some(e_rel_list_set), ACC);
    realm.define_method(ma, "toString", 0, a_to_string);
    let svg = define_class(realm, "SVGElement", Some("Element"), illegal_ctor);
    // GlobalEventHandlers: on HTML, SVG and MathML elements (not Element).
    for p in [html, mathml, svg] {
        crate::events::install_handler_props(realm, p, EVENT_HANDLER_NAMES);
    }
    realm.define_accessor(svg, "tabIndex", Some(e_tab_index_get), Some(e_tab_index_set), ACC);
    realm.define_accessor(svg, "ownerSVGElement", Some(svg_owner), None, ACC);
    realm.define_accessor(svg, "style", Some(node_read!(e_style)), Some(node_read!(e_style_set)), ACC);
    realm.define_accessor(svg, "dataset", Some(e_dataset), None, ACC);
    realm.define_method(svg, "getBBox", 0, svg_get_bbox);
    realm.define_method(svg, "getScreenCTM", 0, node_null);
    realm.define_method(svg, "getCTM", 0, node_null);
    realm.define_method(svg, "focus", 0, e_focus);
    realm.define_method(svg, "blur", 0, e_blur);
    // SVG element interfaces (SVG 2, CSS Masking, Filter Effects).
    for (name, parent) in [
        ("SVGGraphicsElement", "SVGElement"),
        ("SVGGeometryElement", "SVGGraphicsElement"),
        ("SVGPathElement", "SVGGeometryElement"),
        ("SVGRectElement", "SVGGeometryElement"),
        ("SVGCircleElement", "SVGGeometryElement"),
        ("SVGEllipseElement", "SVGGeometryElement"),
        ("SVGLineElement", "SVGGeometryElement"),
        ("SVGPolylineElement", "SVGGeometryElement"),
        ("SVGPolygonElement", "SVGGeometryElement"),
        ("SVGGElement", "SVGGraphicsElement"),
        ("SVGDefsElement", "SVGGraphicsElement"),
        ("SVGUseElement", "SVGGraphicsElement"),
        ("SVGImageElement", "SVGGraphicsElement"),
        ("SVGForeignObjectElement", "SVGGraphicsElement"),
        ("SVGSwitchElement", "SVGGraphicsElement"),
        ("SVGAElement", "SVGGraphicsElement"),
        ("SVGTextContentElement", "SVGGraphicsElement"),
        ("SVGTextPositioningElement", "SVGTextContentElement"),
        ("SVGTextElement", "SVGTextPositioningElement"),
        ("SVGTSpanElement", "SVGTextPositioningElement"),
        ("SVGTextPathElement", "SVGTextContentElement"),
        ("SVGGradientElement", "SVGElement"),
        ("SVGLinearGradientElement", "SVGGradientElement"),
        ("SVGRadialGradientElement", "SVGGradientElement"),
        ("SVGStopElement", "SVGElement"),
        ("SVGDescElement", "SVGElement"),
        ("SVGTitleElement", "SVGElement"),
        ("SVGMetadataElement", "SVGElement"),
        ("SVGMarkerElement", "SVGElement"),
        ("SVGPatternElement", "SVGElement"),
        ("SVGStyleElement", "SVGElement"),
        ("SVGScriptElement", "SVGElement"),
        ("SVGSymbolElement", "SVGElement"),
        ("SVGViewElement", "SVGElement"),
        ("SVGClipPathElement", "SVGElement"),
        ("SVGMaskElement", "SVGElement"),
        ("SVGFilterElement", "SVGElement"),
        ("SVGFEBlendElement", "SVGElement"),
        ("SVGFEColorMatrixElement", "SVGElement"),
        ("SVGFEComponentTransferElement", "SVGElement"),
        ("SVGFECompositeElement", "SVGElement"),
        ("SVGFEConvolveMatrixElement", "SVGElement"),
        ("SVGFEDiffuseLightingElement", "SVGElement"),
        ("SVGFEDisplacementMapElement", "SVGElement"),
        ("SVGFEDistantLightElement", "SVGElement"),
        ("SVGFEDropShadowElement", "SVGElement"),
        ("SVGFEFloodElement", "SVGElement"),
        ("SVGFEGaussianBlurElement", "SVGElement"),
        ("SVGFEImageElement", "SVGElement"),
        ("SVGFEMergeElement", "SVGElement"),
        ("SVGFEMergeNodeElement", "SVGElement"),
        ("SVGFEMorphologyElement", "SVGElement"),
        ("SVGFEOffsetElement", "SVGElement"),
        ("SVGFEPointLightElement", "SVGElement"),
        ("SVGFESpecularLightingElement", "SVGElement"),
        ("SVGFESpotLightElement", "SVGElement"),
        ("SVGFETileElement", "SVGElement"),
        ("SVGFETurbulenceElement", "SVGElement"),
        ("SVGComponentTransferFunctionElement", "SVGElement"),
        ("SVGFEFuncRElement", "SVGComponentTransferFunctionElement"),
        ("SVGFEFuncGElement", "SVGComponentTransferFunctionElement"),
        ("SVGFEFuncBElement", "SVGComponentTransferFunctionElement"),
        ("SVGFEFuncAElement", "SVGComponentTransferFunctionElement"),
        ("SVGAnimationElement", "SVGElement"),
        ("SVGAnimateElement", "SVGAnimationElement"),
        ("SVGSetElement", "SVGAnimationElement"),
        ("SVGAnimateMotionElement", "SVGAnimationElement"),
        ("SVGAnimateTransformElement", "SVGAnimationElement"),
        ("SVGMPathElement", "SVGElement"),
    ] {
        define_class(realm, name, Some(parent), illegal_ctor);
    }
    let svg_svg = define_class(realm, "SVGSVGElement", Some("SVGGraphicsElement"), illegal_ctor);
    realm.define_method(svg_svg, "createSVGPoint", 0, svg_create_point);
    realm.define_method(svg_svg, "createSVGMatrix", 0, svg_create_point);
    realm.define_method(svg_svg, "getBBox", 0, svg_get_bbox);
    state().borrow_mut().protos.insert("SVGElement", svg);

    // Misc support classes.
    let tl = define_class(realm, "DOMTokenList", None, illegal_ctor);
    rabbithole_js::heap::set_indexed_host_hook(rabbithole_js::heap::IndexedHostHook { get: tl_index, len: tl_count });
    realm.define_method(tl, "add", 1, tl_add);
    realm.define_method(tl, "remove", 1, tl_remove);
    realm.define_method(tl, "toggle", 1, tl_toggle);
    realm.define_method(tl, "contains", 1, tl_contains);
    realm.define_method(tl, "replace", 2, tl_replace);
    realm.define_method(tl, "item", 1, tl_item);
    realm.define_method(tl, "supports", 1, tl_supports);
    realm.define_method(tl, "toString", 0, tl_to_string);
    let array_proto = realm.intrinsics.array_proto;
    for key in ["entries", "keys", "values", "forEach"].map(PropertyKey::str)
        .into_iter().chain([PropertyKey::Symbol(rabbithole_js::realm::SYM_ITERATOR)])
    {
        let method = realm.get_own_property(array_proto, &key).expect("Array prototype iterator method").value;
        realm.define_property(tl, key, method, rabbithole_js::HIDDEN);
    }
    realm.define_accessor(tl, "length", Some(tl_length), None, ACC);
    realm.define_accessor(tl, "value", Some(tl_value_get), Some(tl_value_set), ACC);
    let nnm = realm.new_object_with_proto(Some(realm.intrinsics.array_proto));
    realm.define_method(nnm, "getNamedItem", 1, nnm_get_named_item);
    realm.define_method(nnm, "item", 1, node::define_hidden_method_item);
    state().borrow_mut().protos.insert("NamedNodeMap", nnm);
    define_class(realm, "Attr", Some("Node"), illegal_ctor);
    // DOMRect / DOMRectReadOnly are defined in prelude.js; this native
    // class is only the fallback before it runs.
    let rect = define_class(realm, "DOMRect", None, dom_rect_ctor);
    realm.define_method(rect, "toJSON", 0, dom_rect_to_json);
}

/// Opening a dialog closes auto and hint popovers above its highest
/// popover ancestor. Dismiss through the normal event path, outside the
/// document borrow, because beforetoggle can synchronously modify the DOM.
fn dismiss_popovers_for_dialog(realm: &mut Realm, dialog: NodeRef) {
    let popovers: Vec<_> = with_doc(dialog.doc, |doc| {
        doc.popovers_to_dismiss(doc.topmost_popover_ancestor(dialog.node, None)).collect()
    });
    for node in popovers {
        if with_doc(dialog.doc, |doc| doc.popover_open(node)) {
            crate::events::popover_action(realm, NodeRef { doc: dialog.doc, node }, true, false);
        }
    }
}

fn dialog_show(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    show_dialog(realm, this, false, None)
}

/// `showModal()`: open the dialog in the top layer (painted above the
/// page over its `::backdrop`, `:modal`).
fn dialog_show_modal(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    show_dialog(realm, this, true, None)
}

fn dialog_document_is_active(doc: u32) -> bool {
    with_env(|env| {
        if doc == 0 {
            env.has_browsing_context()
        } else {
            frame_id_of(doc).is_some_and(|frame| env.frame_fully_active(frame))
        }
    })
}

fn show_dialog(realm: &mut Realm, this: Value, modal: bool, source: Option<NodeRef>) -> JsResult<Value> {
    let n = this_node(realm, &this, if modal { "showModal" } else { "show" })?;
    let (open, was_modal, connected, popover) = with_doc(n.doc, |doc| {
        (doc.attr(n.node, "open").is_some(), doc.is_modal(n.node), doc.is_connected(n.node), doc.popover_open(n.node))
    });
    if open {
        if modal == was_modal { return Ok(Value::Undefined); }
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", "The dialog is already open in a different mode."));
    }
    if modal && (!connected || popover || !dialog_document_is_active(n.doc)) {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", "The dialog cannot be opened as modal."));
    }
    let host = state();
    if !host.borrow_mut().dialog_transitions.insert(n) {
        return Ok(Value::Undefined);
    }
    let allowed = crate::events::fire_element_toggle(realm, n, "beforetoggle", "closed", "open", true, source);
    host.borrow_mut().dialog_transitions.remove(&n);
    if !allowed || node_of(realm, &this) != Some(n) || with_doc(n.doc, |doc| {
        doc.attr(n.node, "open").is_some() || modal && (!doc.is_connected(n.node) || doc.popover_open(n.node))
    }) {
        return Ok(Value::Undefined);
    }
    queue_element_toggle(realm, n, "closed", "open", source);
    if modal {
        with_doc(n.doc, |doc| doc.top_layer.push(n.node));
    }
    set_attribute(realm, n, "open", Some(""));
    if n.doc == 0 {
        let focused = current_script_focus();
        let mut state = host.borrow_mut();
        if let Some(focused) = focused {
            state.dialog_previous_focus.insert(n, focused);
        } else {
            state.dialog_previous_focus.remove(&n);
        }
    }
    dismiss_popovers_for_dialog(realm, n);
    if n.doc == 0 {
        focus_open_top_layer_element(realm, n);
    }
    Ok(Value::Undefined)
}

fn focus_open_top_layer_element(realm: &mut Realm, element: NodeRef) {
    let candidates = with_doc(element.doc, |doc| {
        let dialog = doc.is_element(element.node, "dialog");
        if !doc.is_connected(element.node) || !doc.popover_open(element.node) && (!dialog || doc.attr(element.node, "open").is_none()) {
            return None;
        }
        let autofocus = doc.attr(element.node, "autofocus").is_some();
        // Traverse this tree in order. A shadow host contributes its focus
        // delegate at the host's position when its shadow root delegates.
        let candidates: Vec<_> = doc.descendants(element.node).skip(1)
            .filter_map(|node| {
                let autofocus = doc.attr(node, "autofocus").is_some();
                if !autofocus && (!dialog || doc.explicit_tab_index(node).is_some_and(|index| index < 0)) {
                    return None;
                }
                let mut ancestor = Some(node);
                while let Some(node) = ancestor {
                    if node == element.node { break; }
                    if doc.is_element(node, "dialog") || doc.attr(node, "hidden").is_some() {
                        return None;
                    }
                    ancestor = doc.flat_parent(node);
                }
                if ancestor.is_none() { return None; }
                let focus = doc.shadow_focus_delegate(node, &|child| focusable_element(doc, child)).or_else(|| focusable_element(doc, node).then_some(node))?;
                Some((focus, autofocus))
            })
            .collect();
        let own_focus = if dialog {
            Some(element.node)
        } else {
            doc.shadow_focus_delegate(element.node, &|child| focusable_element(doc, child)).or_else(|| focusable_element(doc, element.node).then_some(element.node))
        };
        Some((dialog, autofocus, own_focus, candidates))
    });
    let Some((dialog, autofocus, own_focus, candidates)) = candidates else { return };
    if !dialog && !autofocus && candidates.is_empty() { return; }
    with_env(|env| env.ensure_layout());
    let visible = |node| with_env(|env| env.computed_style(node).is_none_or(|style| {
        style.display != rabbithole_style::Display::None && style.visibility == rabbithole_style::Visibility::Visible
    }));
    let target = if autofocus {
        own_focus
    } else {
        candidates.iter().find(|&&(node, autofocus)| autofocus && visible(node))
            .or_else(|| candidates.iter().find(|&&(node, _)| visible(node)))
            .map(|&(node, _)| node).or_else(|| if dialog { own_focus } else { None })
    };
    if let Some(target) = target.filter(|&node| visible(node) && with_doc(element.doc, |doc| !doc.is_inert(node))) {
        set_script_focus(realm, Some(target));
    } else if with_doc(element.doc, |doc| doc.is_modal(element.node)) {
        let focused = current_script_focus();
        if focused.is_some_and(|node| with_doc(element.doc, |doc| doc.is_inert(node))) {
            set_script_focus(realm, None);
        }
    }
    if dialog || autofocus || target.is_some() {
        with_doc(element.doc, |doc| doc.stop_document_autofocus());
    }
}

fn focus_inside_top_layer(doc: &Document, element: NodeId, focus: NodeId) -> bool {
    shadow_including_ancestor(doc, element, focus)
        || std::iter::successors(Some(focus), |&node| doc.flat_parent(node)).any(|node| node == element)
}

pub(crate) fn update_popover_focus(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let element = this_node(realm, &arg(args, 0), "popover focus")?;
    if element.doc == 0 {
        if realm.to_boolean(&arg(args, 1)) {
            focus_open_top_layer_element(realm, element);
        } else {
            let focused = current_script_focus();
            if focused.is_some_and(|focus| with_doc(element.doc, |doc| focus_inside_top_layer(doc, element.node, focus))) {
                let previous = node_of(realm, &arg(args, 2)).filter(|n| n.doc == element.doc)
                    .map(|n| n.node).filter(|&node| with_doc(element.doc, |doc| {
                        doc.is_connected(node) && !doc.is_inert(node) && !focus_inside_top_layer(doc, element.node, node)
                    }));
                set_script_focus(realm, previous);
            }
        }
    }
    Ok(Value::Undefined)
}

pub(crate) fn top_layer_focused_element(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let element = this_node(realm, &arg(args, 0), "popover focus")?;
    let focused = (element.doc == 0).then(current_script_focus).flatten();
    Ok(wrap_opt(realm, element.doc, focused))
}

fn dialog_close(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "close")?;
    let value = arg_str_opt(realm, args, 0)?;
    close_dialog(realm, n, value, None)?;
    Ok(Value::Undefined)
}

fn dialog_request_close(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "requestClose")?;
    let value = arg_str_opt(realm, args, 0)?;
    request_dialog_close(realm, n, value, None, false)?;
    Ok(Value::Undefined)
}

/// `by_user`: the user asks, not a script.
pub(crate) fn request_dialog_close(realm: &mut Realm, node: NodeRef, value: Option<String>, source: Option<NodeRef>, by_user: bool) -> JsResult<()> {
    if !dialog_document_is_active(node.doc)
        || with_doc(node.doc, |doc| !doc.is_connected(node.node) || doc.attr(node.node, "open").is_none())
    {
        return Ok(());
    }
    let host = state();
    if !host.borrow_mut().dialog_close_requests.insert(node) {
        return Ok(());
    }
    let cancelable = !by_user || host.borrow().may_keep_open;
    let canceled = crate::events::dispatch(realm, TargetKey::Node(node), "cancel", crate::EventInit::simple(false, cancelable), true).default_prevented;
    host.borrow_mut().dialog_close_requests.remove(&node);
    if canceled && by_user { host.borrow_mut().may_keep_open = false; }
    if !canceled {
        close_dialog(realm, node, value, source)?;
    }
    Ok(())
}

pub(crate) fn close_dialog(realm: &mut Realm, n: NodeRef, value: Option<String>, source: Option<NodeRef>) -> JsResult<()> {
    if with_doc(n.doc, |doc| doc.attr(n.node, "open").is_none()) {
        return Ok(());
    }
    let host = state();
    if !host.borrow_mut().dialog_transitions.insert(n) {
        return Ok(());
    }
    crate::events::fire_element_toggle(realm, n, "beforetoggle", "open", "closed", false, source);
    host.borrow_mut().dialog_transitions.remove(&n);
    if with_doc(n.doc, |doc| doc.attr(n.node, "open").is_none()) {
        return Ok(());
    }
    let was_modal = with_doc(n.doc, |doc| doc.is_modal(n.node));
    queue_element_toggle(realm, n, "open", "closed", source);
    with_doc(n.doc, |doc| doc.top_layer.retain(|&t| t != n.node));
    set_attribute(realm, n, "open", None);
    let dialog = wrap(realm, n);
    let _root = realm.root(dialog.clone());
    if let Some(value) = value {
        let callback = state().borrow().factories.get("dialogReturnValue").cloned();
        if let Some(callback) = callback {
            call_logged(realm, &callback, Value::Undefined, &[dialog.clone(), Value::str(&value)], "dialog return value");
        }
    }
    let previous = host.borrow_mut().dialog_previous_focus.remove(&n);
    let focused = current_script_focus();
    if n.doc == 0 && (was_modal || focused.is_some_and(|focus| with_doc(n.doc, |doc| focus_inside_top_layer(doc, n.node, focus)))) {
        let previous = previous.filter(|&node| with_doc(n.doc, |doc| doc.is_connected(node) && !doc.is_inert(node)));
        set_script_focus(realm, previous);
    }
    let close = realm.new_native_function("closeDialogEvent", 1, fire_dialog_close);
    crate::window::add_timer(realm, Value::Object(close), 0.0, vec![dialog], false);
    Ok(())
}

pub(crate) fn activate_dialog_command(realm: &mut Realm, target: NodeRef, source: NodeRef, command: &str) {
    let (open, popover) = with_doc(target.doc, |doc| (doc.attr(target.node, "open").is_some(), doc.popover_open(target.node)));
    if popover { return; }
    match command {
        "show-modal" if !open => {
            let dialog = wrap(realm, target);
            let _ = show_dialog(realm, dialog, true, Some(source));
        }
        "close" | "request-close" if open => {
            let value = get_attribute(source, "value");
            if command == "close" {
                let _ = close_dialog(realm, target, value, Some(source));
            } else {
                let _ = request_dialog_close(realm, target, value, Some(source), false);
            }
        }
        _ => {}
    }
}

fn queue_element_toggle(realm: &mut Realm, node: NodeRef, old: &'static str, new: &'static str, source: Option<NodeRef>) {
    let wrapper = wrap(realm, node);
    let _root = realm.root(wrapper.clone());
    let object = wrapper.as_object().unwrap();
    let host = state();
    let pending = host.borrow_mut().element_toggle_tasks.remove(&object);
    let old = if let Some((timer, previous)) = pending {
        crate::window::clear_timer(realm, timer);
        previous
    } else {
        old
    };
    let source = source.map(|source| wrap(realm, source)).unwrap_or(Value::Null);
    let toggle = realm.new_native_function("toggleElementEvent", 4, fire_element_toggle);
    let timer = crate::window::add_timer(realm, Value::Object(toggle), 0.0, vec![wrapper, Value::str(old), Value::str(new), source], false);
    // (The timer keeps the wrapper, but a page can clear it by its number.)
    realm.set_host_keyed(object);
    host.borrow_mut().element_toggle_tasks.insert(object, (timer, old));
}

fn fire_element_toggle(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let wrapper = arg(args, 0);
    let Some(node) = node_of(realm, &wrapper) else {
        return Ok(Value::Undefined);
    };
    state().borrow_mut().element_toggle_tasks.remove(&wrapper.as_object().unwrap());
    let old = arg_str(realm, args, 1)?;
    let new = arg_str(realm, args, 2)?;
    let source = node_of(realm, &arg(args, 3));
    crate::events::fire_element_toggle(realm, node, "toggle", &old, &new, false, source);
    Ok(Value::Undefined)
}

fn fire_dialog_close(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(node) = node_of(realm, &arg(args, 0)) {
        crate::events::dispatch(realm, TargetKey::Node(node), "close", crate::EventInit::simple(false, false), true);
    }
    Ok(Value::Undefined)
}

fn table_insert_row(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "insertRow")?;
    let idx = args.first().filter(|v| !v.is_undefined()).map(|v| realm.to_number(v.clone())).transpose()?.unwrap_or(-1.0);
    let tag = tag_of(n).unwrap_or_default();
    let (container, rows) = with_doc(n.doc, |doc| {
        let container = if tag == "table" {
            doc.child_elements(n.node).find(|&c| doc.is_element(c, "tbody")).unwrap_or(n.node)
        } else {
            n.node
        };
        let rows: Vec<NodeId> = doc.child_elements(container).filter(|&c| doc.is_element(c, "tr")).collect();
        (container, rows)
    });
    let tr = with_doc(n.doc, |doc| doc.create_element("tr", vec![]));
    let before = if idx < 0.0 || idx as usize >= rows.len() { None } else { Some(rows[idx as usize]) };
    insert_node(realm, NodeRef { doc: n.doc, node: container }, NodeRef { doc: n.doc, node: tr }, before)?;
    Ok(wrap(realm, NodeRef { doc: n.doc, node: tr }))
}

fn row_insert_cell(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "insertCell")?;
    let idx = args.first().filter(|v| !v.is_undefined()).map(|v| realm.to_number(v.clone())).transpose()?.unwrap_or(-1.0);
    let cells: Vec<NodeId> = with_doc(n.doc, |doc| doc.child_elements(n.node).collect());
    let td = with_doc(n.doc, |doc| doc.create_element("td", vec![]));
    let before = if idx < 0.0 || idx as usize >= cells.len() { None } else { Some(cells[idx as usize]) };
    insert_node(realm, n, NodeRef { doc: n.doc, node: td }, before)?;
    Ok(wrap(realm, NodeRef { doc: n.doc, node: td }))
}

fn table_rows(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "rows")?;
    let rows: Vec<NodeRef> = with_doc(n.doc, |doc| doc.descendants(n.node).skip(1).filter(|&d| doc.is_element(d, "tr")).map(|d| NodeRef { doc: n.doc, node: d }).collect());
    Ok(node::html_collection(realm, rows))
}

fn table_bodies(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "tBodies")?;
    let rows: Vec<NodeRef> = with_doc(n.doc, |doc| doc.child_elements(n.node).filter(|&d| doc.is_element(d, "tbody")).map(|d| NodeRef { doc: n.doc, node: d }).collect());
    Ok(node::html_collection(realm, rows))
}

fn n_children_alias(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "cells")?;
    let kids = node::element_children_of(n);
    Ok(node::html_collection(realm, kids))
}

fn row_index(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "rowIndex")?;
    let idx = with_doc(n.doc, |doc| {
        let table = doc.ancestor_or_self(n.node, |a| doc.is_element(a, "table"));
        table.and_then(|t| doc.descendants(t).filter(|&d| doc.is_element(d, "tr")).position(|d| d == n.node)).map(|i| i as f64).unwrap_or(-1.0)
    });
    Ok(Value::Number(idx))
}

fn svg_create_point(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let o = object_from(realm, vec![("x", Value::Number(0.0)), ("y", Value::Number(0.0)), ("a", Value::Number(1.0)), ("b", Value::Number(0.0)), ("c", Value::Number(0.0)), ("d", Value::Number(1.0)), ("e", Value::Number(0.0)), ("f", Value::Number(0.0))]);
    if let V::Object(id) = o.v() {
        realm.define_method(id, "matrixTransform", 1, svg_identity);
        realm.define_method(id, "inverse", 0, svg_identity);
        realm.define_method(id, "multiply", 1, svg_identity);
        realm.define_method(id, "translate", 2, svg_identity);
        realm.define_method(id, "scale", 1, svg_identity);
    }
    Ok(o)
}

fn svg_identity(_realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(this)
}

fn id_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "id")?;
    let v = arg_str(realm, args, 0)?;
    set_attribute(realm, n, "id", Some(&v));
    Ok(Value::Undefined)
}


fn node_null(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Null)
}

fn node_true(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(true))
}

fn empty_string(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::str(""))
}

fn n_text_set_alias(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "text")?;
    let v = arg_str(realm, args, 0)?;
    set_text_content(realm, n, &v);
    crate::shadow::flush(realm);
    Ok(Value::Undefined)
}

fn e_rejected_promise(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let (p, _, reject) = realm.new_promise();
    let err = realm.new_error("TypeError", "Not supported");
    realm.call(Value::Object(reject), Value::Undefined, &[err])?;
    Ok(Value::Object(p))
}

fn e_remove_attribute_ns(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "removeAttributeNS")?;
    let ns = ns_arg(realm, args, 0)?;
    let local = arg_str(realm, args, 1)?;
    if let Some((k, _)) = find_attr_ns(n, ns.as_deref(), &local) {
        if ns.is_none() && (matches!(k.as_str(), "popover" | "open" | "name") || option_selection_attribute(&k)) {
            set_attribute(realm, n, &k, None);
            return Ok(Value::Undefined);
        }
        let old = with_doc(n.doc, |doc| {
            let old = doc.attr(n.node, &k).map(|s| s.to_string());
            let lower = doc.is_html;
            doc.is_html = false;
            doc.set_attr(n.node, &k, None);
            doc.is_html = lower;
            old
        });
        if ns.is_none() && k.starts_with("aria-") {
            crate::aria::attribute_changed(n, &k);
        }
        crate::shadow::on_attribute(n, &k, old.clone(), None);
        crate::canvas2d::attribute_changed(realm, n, &k);
        node::record_attribute(realm, n, &k, old);
        if n.doc == 0 {
            mark_dirty();
        }
    }
    Ok(Value::Undefined)
}

fn e_has_attribute_ns(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "hasAttributeNS")?;
    let ns = ns_arg(realm, args, 0)?;
    let local = arg_str(realm, args, 1)?;
    Ok(Value::Bool(find_attr_ns(n, ns.as_deref(), &local).is_some()))
}

fn popover_target_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "popoverTargetElement")?;
    let target = with_doc(n.doc, |doc| doc.popover_target(n.node));
    Ok(target.map(|node| wrap(realm, NodeRef { doc: n.doc, node })).unwrap_or(Value::Null))
}

fn command_target_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = this_node(realm, &this, "commandForElement")?;
    let target = with_doc(node.doc, |doc| doc.button_command_target(node.node));
    Ok(wrap_opt(realm, node.doc, target))
}

fn command_target_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let source = this_node(realm, &this, "commandForElement")?;
    let target = arg(args, 0);
    if target.is_nullish() {
        set_attribute(realm, source, "commandfor", None);
    } else {
        let Some(target) = node_of(realm, &target).filter(|node| with_doc(node.doc, |doc| {
            doc.tag(node.node).is_some_and(|tag| !tag.starts_with('#'))
        })) else {
            return realm.type_error("commandForElement must be an Element");
        };
        set_attribute(realm, source, "commandfor", Some(""));
        if source.doc == target.doc {
            with_doc(source.doc, |doc| doc.set_button_command_target(source.node, target.node));
        }
    }
    Ok(Value::Undefined)
}

fn button_command_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = this_node(realm, &this, "command")?;
    Ok(with_doc(node.doc, |doc| Value::str(doc.button_command(node.node))))
}

fn button_command_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = this_node(realm, &this, "command")?;
    let command = arg_str(realm, args, 0)?;
    set_attribute(realm, node, "command", Some(&command));
    Ok(Value::Undefined)
}

fn popover_target_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "popoverTargetElement")?;
    let value = arg(args, 0);
    if value.is_nullish() {
        set_attribute(realm, n, "popovertarget", None);
    } else {
        let target = node_of(realm, &value).filter(|t| with_doc(t.doc, |doc| doc.element(t.node).is_some()))
            .ok_or_else(|| realm.throw_type_error("Expected an Element"))?;
        set_attribute(realm, n, "popovertarget", Some(""));
        if n.doc == target.doc { with_doc(n.doc, |doc| doc.explicit_popover_targets.insert(n.node, target.node)); }
    }
    Ok(Value::Undefined)
}

pub(crate) fn popover_state(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &arg(args, 0), "popover")?;
    if let Some(value) = args.get(1) {
        let open = realm.to_boolean(value);
        let source = args.get(2).and_then(|v| node_of(realm, v)).filter(|s| s.doc == n.doc).map(|s| s.node);
        let ancestor = args.get(3).and_then(|v| node_of(realm, v)).filter(|s| s.doc == n.doc).map(|s| s.node);
        with_doc(n.doc, |doc| {
            if !open || doc.is_connected(n.node) && !doc.is_modal(n.node)
                && doc.element(n.node).is_some_and(|el| el.ns == rabbithole_dom::Namespace::Html && el.attr("popover").is_some()) {
                doc.set_popover_open_with_ancestor(n.node, open, source, ancestor);
            }
        });
        if n.doc == 0 { mark_dirty(); }
    }
    Ok(Value::Bool(with_doc(n.doc, |doc| doc.popover_open(n.node))))
}

/// `N.fullscreenState(element[, on])`: set (when `on` is given) and return
/// the element's fullscreen flag. Setting it requires a connected element.
pub(crate) fn fullscreen_state(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &arg(args, 0), "fullscreen")?;
    if let Some(value) = args.get(1) {
        let on = realm.to_boolean(value);
        with_doc(n.doc, |doc| if !on || doc.is_connected(n.node) { doc.set_fullscreen(n.node, on) });
        mark_dirty();
    }
    Ok(Value::Bool(with_doc(n.doc, |doc| doc.is_fullscreen(n.node))))
}

/// `N.fullscreenElements(node)`: the elements of `node`'s document whose
/// fullscreen flag is set, bottom to top of the top layer.
pub(crate) fn fullscreen_elements(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &arg(args, 0), "fullscreen")?;
    let nodes: Vec<_> = with_doc(n.doc, |doc| doc.top_layer.iter().copied().filter(|&id| doc.is_fullscreen(id)).collect());
    let values = nodes.into_iter().map(|node| wrap(realm, NodeRef { doc: n.doc, node })).collect();
    Ok(realm.new_array_value(values))
}

rabbithole_tls::thread_local! {
    /// Screen orientation the page asked for while it is fullscreen
    /// (`screen.orientation.lock`), as the API's keyword; read by the
    /// embedder (Android turns it into the activity's orientation).
    static ORIENTATION_LOCK: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// The fullscreen element was asked for with a keyboard lock.
    static KEYBOARD_LOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The embedder can rotate the screen (Android).
    static ORIENTATION_SUPPORTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the fullscreen page on this thread asked for the keyboard: Escape
/// is then its own unless it is held.
pub fn keyboard_lock() -> bool {
    KEYBOARD_LOCK.with(|l| l.get())
}

/// Forget the keyboard lock (fullscreen ended).
pub fn clear_keyboard_lock() {
    KEYBOARD_LOCK.with(|l| l.set(false));
}

/// `N.keyboardLock(on)`: what the last fullscreen request asked for.
pub(crate) fn keyboard_lock_native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let on = realm.to_boolean(&arg(args, 0));
    KEYBOARD_LOCK.with(|l| l.set(on));
    Ok(Value::Undefined)
}

/// The orientation a fullscreen page locked on this thread, if any.
pub fn orientation_lock() -> Option<String> {
    ORIENTATION_LOCK.with(|l| l.borrow().clone())
}

/// Forget the locked orientation (fullscreen ended); true when one was set.
pub fn clear_orientation_lock() -> bool {
    ORIENTATION_LOCK.with(|l| l.borrow_mut().take().is_some())
}

/// Tell the scripts whether `screen.orientation.lock` can work here.
pub fn set_orientation_supported(on: bool) {
    ORIENTATION_SUPPORTED.with(|s| s.set(on));
}

/// `N.orientationLock([keyword])`: lock (or, without a keyword, unlock)
/// the orientation; false when the embedder cannot rotate the screen.
pub(crate) fn orientation_lock_native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    if !ORIENTATION_SUPPORTED.with(|s| s.get()) { return Ok(Value::Bool(false)); }
    let value = arg_str_opt(realm, args, 0)?;
    ORIENTATION_LOCK.with(|l| *l.borrow_mut() = value);
    Ok(Value::Bool(true))
}

/// `N.barsVisible()`: `locationbar.visible` and the other bars (false in a popup window).
pub(crate) fn bars_visible(_realm: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(with_env(|env| env.window_bars_visible())))
}

/// `N.setUserActivation(ms)`: the document's transient user activation
/// lasts `ms` more milliseconds (0 consumes it).
pub(crate) fn set_user_activation(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let ms = realm.to_number(arg(args, 0))?;
    let ms = if ms.is_finite() { ms.max(0.0) } else { 0.0 };
    if ms > 0.0 {
        let until = with_env(|env| env.now_ms()) + ms;
        let state = state();
        let mut st = state.borrow_mut();
        st.activation_until = until;
        st.has_been_active = true;
        st.may_keep_open = true;
    } else {
        // Spending it takes it from every document.
        state().borrow_mut().activation_until = 0.0;
        for entry in crate::agent::table(realm).iter().flat_map(|table| table.entries.iter().flatten()) {
            entry.state.borrow_mut().activation_until = 0.0;
        }
    }
    with_env(|env| env.set_user_activation(ms));
    Ok(Value::Undefined)
}

/// `N.hasTransientActivation()`, from what was recorded here: the objects
/// the page sees are not consulted.
pub(crate) fn has_transient_activation(realm: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    let now = with_env(|env| env.now_ms());
    if state().borrow().activation_until > now {
        return Ok(Value::Bool(true));
    }
    // A gesture also activates the ancestors of its document and its
    // same-origin descendants (the agent's documents), not its siblings.
    let activated: Vec<(u64, bool)> = crate::agent::table(realm).iter().flat_map(|table| table.entries.iter().flatten())
        .filter(|entry| entry.state.borrow().activation_until > now)
        .map(|entry| (entry.frame, entry.attached))
        .collect();
    let active = with_env(|env| {
        let own = env.frame_id();
        let below = |mut frame: u64, ancestor: u64| {
            while let Some(parent) = env.frame_parent(frame) {
                if parent == ancestor {
                    return true;
                }
                frame = parent;
            }
            false
        };
        // (A document its frame has left no longer passes it downwards.)
        activated.iter().any(|&(frame, attached)| below(frame, own) || attached && below(own, frame))
    });
    Ok(Value::Bool(active))
}

/// `N.hasStickyActivation()`: the document has had a user activation.
pub(crate) fn has_sticky_activation(_: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(state().borrow().has_been_active))
}

/// `N.fullscreenAllowed()`: the "fullscreen" permissions-policy feature
/// is enabled in this document.
pub(crate) fn fullscreen_allowed(_realm: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(with_env(|env| env.fullscreen_allowed())))
}

/// `N.closeWatchers(n)`: how many are active now.
pub(crate) fn close_watchers(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let n = realm.to_number(arg(args, 0))?;
    state().borrow_mut().close_watchers = n as u32;
    Ok(Value::Undefined)
}

/// `N.mayKeepOpen(spend)`: may a page that cancels keep open what the user
/// asks to close? (`spend`: it did.)
pub(crate) fn may_keep_open(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let spend = realm.to_boolean(&arg(args, 0));
    let host = state();
    let may = host.borrow().may_keep_open;
    if spend { host.borrow_mut().may_keep_open = false; }
    Ok(Value::Bool(may))
}

pub(crate) fn open_popovers(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &arg(args, 0), "popover")?;
    let mode = arg_str(realm, args, 1)?;
    let nodes: Vec<_> = with_doc(n.doc, |doc| doc.popover_stack(&mode).collect());
    let values = nodes.into_iter().map(|node| wrap(realm, NodeRef { doc: n.doc, node })).collect();
    Ok(realm.new_array_value(values))
}

pub(crate) fn popover_open_mode(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &arg(args, 0), "popover")?;
    Ok(with_doc(n.doc, |doc| doc.popover_open_mode(n.node)).map(Value::str).unwrap_or(Value::Null))
}

pub(crate) fn popover_ancestor(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &arg(args, 0), "popover")?;
    let source = args.get(1).and_then(|v| node_of(realm, v)).filter(|s| s.doc == n.doc).map(|s| s.node);
    let ancestor = with_doc(n.doc, |doc| doc.topmost_popover_ancestor(n.node, source));
    Ok(ancestor.map(|node| wrap(realm, NodeRef { doc: n.doc, node })).unwrap_or(Value::Null))
}

pub(crate) fn popover_hint_parent(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &arg(args, 0), "popover")?;
    let parent = with_doc(n.doc, |doc| doc.popover_hint_parent());
    Ok(parent.map(|node| wrap(realm, NodeRef { doc: n.doc, node })).unwrap_or(Value::Null))
}

/// `__rhNative.attrNamespace(element, storedName)`: the attribute's
/// namespace URI or null.
pub(crate) fn attr_namespace_native(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Null) };
    let name = arg_str(realm, args, 1)?;
    Ok(with_doc(n.doc, |doc| doc.attr_namespace(n.node, &name).map(Value::str)).unwrap_or(Value::Null))
}

fn e_get_attribute_node(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "getAttributeNode")?;
    let name = arg_str(realm, args, 0)?.to_ascii_lowercase();
    match get_attribute(n, &name) {
        Some(v) => {
            let a = object_from(realm, vec![("name", Value::str(&name)), ("value", Value::str(&v)), ("nodeName", Value::str(&name)), ("nodeValue", Value::str(&v)), ("specified", Value::Bool(true))]);
            if let V::Object(o) = a.v() {
                let p = proto("Attr");
                realm.obj_mut(o).set_proto(Some(p));
            }
            Ok(a)
        }
        None => Ok(Value::Null),
    }
}

fn e_set_attribute_node(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "setAttributeNode")?;
    let a = arg(args, 0);
    let name = realm.get_str(a.clone(), "name")?;
    let value = realm.get_str(a, "value")?;
    let name = realm.to_rust_string(name)?;
    let value = realm.to_rust_string(value)?;
    set_attribute(realm, n, &name, Some(&value));
    Ok(Value::Null)
}

fn input_type_of(n: NodeRef) -> &'static str {
    with_doc(n.doc, |doc| crate::input_value::input_type_keyword(doc.attr(n.node, "type")))
}

fn input_value_as_number(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "valueAsNumber")?;
    let ty = input_type_of(n);
    if !crate::input_value::has_numeric_value(ty) {
        return Ok(Value::Number(f64::NAN));
    }
    let v = crate::input_value::current_value(n);
    Ok(Value::Number(crate::input_value::string_to_number(ty, &v).unwrap_or(f64::NAN)))
}

fn input_value_as_number_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "valueAsNumber")?;
    let x = realm.to_number(arg(args, 0))?;
    if x.is_infinite() {
        return Err(realm.throw_type_error("Failed to set the 'valueAsNumber' property on 'HTMLInputElement': The value provided is infinite."));
    }
    let ty = input_type_of(n);
    if !crate::input_value::has_numeric_value(ty) {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", "Failed to set the 'valueAsNumber' property on 'HTMLInputElement': This input element does not support Number values."));
    }
    let s = if x.is_nan() { String::new() } else { crate::input_value::number_to_string(ty, x).unwrap_or_default() };
    input_value_set(realm, this, &[Value::str(&s)])
}

fn input_step(realm: &mut Realm, this: Value, args: &[Value], up: bool) -> JsResult<Value> {
    let name = if up { "stepUp" } else { "stepDown" };
    let n = this_node(realm, &this, name)?;
    let count = match arg(args, 0).v() {
        V::Undefined => 1.0,
        _ => {
            let x = realm.to_number(arg(args, 0))?;
            // `long`: ToInt32.
            if x.is_finite() { (x.trunc() as i64 as i32) as f64 } else { 0.0 }
        }
    };
    let ty = input_type_of(n);
    let value = crate::input_value::current_value(n);
    let r = with_doc(n.doc, |doc| {
        let attr = |a: &str| doc.attr(n.node, a).map(str::to_string);
        crate::input_value::step(ty, &value, count, up, &attr)
    });
    match r {
        Err(crate::input_value::StepError::InvalidState(msg)) => {
            Err(crate::misc::dom_exception(realm, "InvalidStateError", &format!("Failed to execute '{name}' on 'HTMLInputElement': {msg}")))
        }
        Ok(None) => Ok(Value::Undefined),
        Ok(Some(s)) => {
            input_value_set(realm, this, &[Value::str(&s)])?;
            Ok(Value::Undefined)
        }
    }
}

fn input_step_up(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    input_step(realm, this, args, true)
}

fn input_step_down(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    input_step(realm, this, args, false)
}

fn ta_text_length(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let v = input_value_get(realm, this, &[])?;
    let s = realm.to_rust_string(v)?;
    Ok(Value::Number(s.encode_utf16().count() as f64))
}

/// `img.width` / `img.height`: the rendered content-box size when the
/// image is being rendered; otherwise the `width` / `height` attribute when
/// it is a valid dimension, else the (density-corrected) natural size, else 0.
fn img_dimension(n: NodeRef, horizontal: bool) -> f64 {
    let attr = if horizontal { "width" } else { "height" };
    if n.doc == 0 {
        let rendered = with_env(|env| {
            env.ensure_layout();
            let rect = env.node_rect(n.node)?;
            let style = env.computed_style(n.node)?;
            let (border, padding) = if horizontal {
                (style.border_width.left + style.border_width.right, (style.padding.left.resolve(0.0).unwrap_or(0.0), style.padding.right.resolve(0.0).unwrap_or(0.0)))
            } else {
                (style.border_width.top + style.border_width.bottom, (style.padding.top.resolve(0.0).unwrap_or(0.0), style.padding.bottom.resolve(0.0).unwrap_or(0.0)))
            };
            let outer = if horizontal { rect.w } else { rect.h };
            let used = env.used_box_edges(n.node).map(|(_, p)| if horizontal { p[1] + p[3] } else { p[0] + p[2] });
            Some((outer - border - used.unwrap_or(padding.0 + padding.1)).max(0.0))
        });
        if let Some(v) = rendered {
            return v.round() as f64;
        }
    }
    if let Some(v) = get_attribute(n, attr).and_then(|v| crate::reflect::parse_integer(&v).filter(|v| *v >= 0)) {
        return v as f64;
    }
    match img_engine_state(n) {
        Some((w, h, _, _)) => if horizontal { w as f64 } else { h as f64 },
        None => 0.0,
    }
}

fn img_width_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "width")?;
    Ok(Value::Number(img_dimension(n, true)))
}

fn img_height_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "height")?;
    Ok(Value::Number(img_dimension(n, false)))
}

fn img_width_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "width")?;
    // unsigned long: out-of-range values set the default, 0.
    let v = realm.to_uint32(arg(args, 0))?;
    set_attribute(realm, n, "width", Some(&(if v > 2147483647 { 0 } else { v }).to_string()));
    Ok(Value::Undefined)
}

fn img_height_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "height")?;
    // unsigned long: out-of-range values set the default, 0.
    let v = realm.to_uint32(arg(args, 0))?;
    set_attribute(realm, n, "height", Some(&(if v > 2147483647 { 0 } else { v }).to_string()));
    Ok(Value::Undefined)
}

/// Keep `NodeData` import used (serialization helpers use it indirectly).
#[allow(dead_code)]
fn _unused(_: NodeData) {}
