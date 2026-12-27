//! `Document`: lookup, creation, `write`, `cookie`, ready state, etc.

use rabbithole_dom::valid_element_local_name;
use crate::env::with_env;
use rabbithole_js::V;
use crate::host::*;
use crate::node::{self, insert_node, DocumentList};
use rabbithole_dom::{Document, Namespace, NodeData, NodeId};
use rabbithole_js::{JsResult, Realm, Value, CONFIGURABLE, ENUMERABLE};

const ACC: u8 = CONFIGURABLE | ENUMERABLE;

fn this_doc(realm: &mut Realm, this: &Value) -> JsResult<u32> {
    let n = this_node(realm, this, "Document")?;
    if n.node != Document::ROOT {
        return Err(realm.throw_type_error("Illegal invocation: not a Document"));
    }
    Ok(n.doc)
}

fn d_document_element(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    // The document's element child, whatever its name (XML documents).
    let h = with_doc(d, |doc| doc.child_elements(Document::ROOT).next());
    Ok(wrap_opt(realm, d, h))
}

fn d_head(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let h = with_doc(d, |doc| doc.head());
    Ok(wrap_opt(realm, d, h))
}

fn d_body(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let b = with_doc(d, |doc| doc.body());
    Ok(wrap_opt(realm, d, b))
}

fn d_body_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let v = arg(args, 0);
    // `HTMLElement? body`: anything else is a TypeError.
    let new = if v.is_null() { None } else {
        let is_html = node_of(realm, &v).is_some_and(|n| with_doc(n.doc, |doc| doc.element(n.node).is_some_and(|e| e.ns == rabbithole_dom::Namespace::Html)));
        if !is_html {
            return Err(realm.throw_type_error("Failed to set the 'body' property on 'Document': The provided value is not of type 'HTMLElement'."));
        }
        node_of(realm, &v)
    };
    let Some(new) = new.filter(|n| with_doc(n.doc, |doc| doc.element(n.node).is_some_and(|e| e.tag == "body" || e.tag == "frameset"))) else {
        return Err(crate::misc::dom_exception(realm, "HierarchyRequestError", "Failed to set the 'body' property on 'Document': The new body element is of type other than 'BODY' or 'FRAMESET'."));
    };
    let (old, html) = with_doc(d, |doc| (doc.body(), doc.html_element()));
    if old == Some(new.node) && new.doc == d {
        return Ok(Value::Undefined);
    }
    match (old, html) {
        (Some(o), _) => {
            let parent = with_doc(d, |doc| doc.parent(o));
            if let Some(p) = parent {
                node::replace_child(realm, NodeRef { doc: d, node: p }, new, NodeRef { doc: d, node: o })?;
            }
        }
        (None, Some(html)) => insert_node(realm, NodeRef { doc: d, node: html }, new, None)?,
        (None, None) => return Err(crate::misc::dom_exception(realm, "HierarchyRequestError", "Failed to set the 'body' property on 'Document': No document element exists.")),
    }
    Ok(Value::Undefined)
}

fn d_title_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    Ok(Value::str(&with_doc(d, |doc| doc.title().unwrap_or_default())))
}

fn d_title_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let v = arg_str(realm, args, 0)?;
    with_doc(d, |doc| {
        let title = match doc.find_element("title") {
            Some(t) => t,
            None => {
                let head = doc.head().or_else(|| doc.html_element()).unwrap_or(Document::ROOT);
                let t = doc.create_element("title", vec![]);
                doc.append_child(head, t);
                t
            }
        };
        doc.clear_children(title);
        let text = doc.create_text(&v);
        doc.append_child(title, text);
    });
    if d == 0 {
        with_env(|env| env.title_changed(&v));
    }
    Ok(Value::Undefined)
}

fn d_url(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    Ok(Value::str(&document_url(d)))
}

pub(crate) fn document_url(d: u32) -> String {
    if let Some(id) = frame_id_of(d) {
        // A same-origin frame's document: the frame's URL.
        if let Some(u) = with_env(|env| env.frame_url(id)) {
            return u;
        }
    }
    if d == 0 && with_env(|env| env.has_browsing_context()) {
        return crate::window::current_href();
    }
    with_doc(d, |doc| doc.url.clone()).unwrap_or_else(|| "about:blank".into())
}

fn d_referrer(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let referrer = match frame_id_of(d) {
        Some(id) => with_env(|env| env.frame_referrer(id)),
        None if d == 0 => Some(with_env(|env| env.document_referrer())),
        None => None,
    };
    Ok(Value::str(&referrer.unwrap_or_default()))
}

/// `document.hidden`: documents of this host are always visible.
fn d_hidden(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = this_doc(realm, &this)?;
    Ok(Value::Bool(crate::document_hidden()))
}

fn d_visibility_state(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = this_doc(realm, &this)?;
    Ok(Value::str(if crate::document_hidden() { "hidden" } else { "visible" }))
}

fn d_domain(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = this_doc(realm, &this)?;
    // A same-origin document wrapper and an initial about:blank document
    // share the caller's effective origin, including an inherited host.
    let origin = with_env(|env| env.security_origin());
    let host = rabbithole_net::Url::parse(&origin).map(|url| url.host).unwrap_or_default();
    Ok(Value::str(&host))
}

fn d_domain_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    this_doc(realm, &this)?;
    let _ = arg_str(realm, args, 0)?;
    if with_env(|env| env.opaque_origin()) {
        return Err(crate::misc::dom_exception(realm, "SecurityError", "The document is sandboxed and lacks the 'allow-same-origin' flag."));
    }
    // Browsing contexts retain their original origin after this legacy setter.
    Ok(Value::Undefined)
}

fn d_cookie_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    if with_env(|env| env.opaque_origin()) {
        return Err(crate::misc::dom_exception(realm, "SecurityError", "The document is sandboxed and lacks the 'allow-same-origin' flag."));
    }
    if d != 0 {
        return Ok(Value::str(""));
    }
    let url = crate::window::cookie_url();
    Ok(Value::str(&with_env(|env| env.cookies(&url))))
}

fn d_cookie_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let v = arg_str(realm, args, 0)?;
    if with_env(|env| env.opaque_origin()) {
        return Err(crate::misc::dom_exception(realm, "SecurityError", "The document is sandboxed and lacks the 'allow-same-origin' flag."));
    }
    if d == 0 {
        let url = crate::window::cookie_url();
        with_env(|env| env.set_cookie(&url, &v));
    }
    Ok(Value::Undefined)
}

fn d_ready_state(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    if d != 0 {
        return Ok(Value::str("complete"));
    }
    Ok(Value::str(state().borrow().ready_state))
}

fn d_default_view(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    if let Some(frame) = frame_id_of(d) {
        return crate::frames::window_for(realm, Some(frame));
    }
    if d != 0 || !with_env(|env| env.has_browsing_context()) {
        return Ok(Value::Null);
    }
    let window = crate::events::window_value(realm);
    crate::frames::expose_window(realm, window, None)
}

fn d_custom_element_registry(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let doc = this_doc(realm, &this)?;
    Ok(crate::shadow::custom_element_registry_value(realm, NodeRef { doc, node: Document::ROOT }))
}

fn d_active_element(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let focused = document_focused_node(d);
    let n = with_doc(d, |doc| match focused {
        // Focus inside a shadow tree is seen as its host by the document.
        Some(f) if doc.is_connected(f) => Some(crate::shadow::retarget(doc, f, Document::ROOT)),
        _ => doc.body(),
    });
    Ok(wrap_opt(realm, d, n))
}

fn d_scrolling_element(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    Ok(wrap_opt(realm, d, crate::element::scrolling_element(d)))
}

fn d_current_script(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = this_doc(realm, &this)?;
    let cs = state().borrow().current_script;
    Ok(match cs {
        Some(n) => wrap(realm, n),
        None => Value::Null,
    })
}

fn d_get_element_by_id(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let id = arg_str(realm, args, 0)?;
    let n = with_doc(d, |doc| doc.element_by_id_indexed(&id));
    Ok(wrap_opt(realm, d, n))
}

/// Names whose lists a document keeps at once.
const MAX_NAME_LISTS: usize = 64;

/// The same live NodeList for the same name while the document keeps it.
/// The lists hang from a private object of the document (so the collector
/// sees them); it starts over when full, as any string can be asked for
/// (every global name a script looks up in vain comes here as well).
fn d_get_elements_by_name(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let name = arg_str(realm, args, 0)?;
    let key = rabbithole_js::PropertyKey::str(&name);
    let object = this.as_object();
    let slot = rabbithole_js::PropertyKey::from(state().borrow().name_lists);
    let holder = object.and_then(|o| realm.get_own_property(o, &slot)).and_then(|p| p.value.as_object());
    if let Some(list) = holder.and_then(|h| realm.get_own_property(h, &key)).and_then(|p| p.value.as_object()) {
        node::refresh_collection(realm, list);
        return Ok(Value::Object(list));
    }
    let list = node::live_html_collection(realm, NodeRef { doc: d, node: Document::ROOT }, node::CollectionQuery::Name(name));
    if let Some(o) = object {
        let holder = match holder.filter(|&h| realm.obj(h).props.len() < MAX_NAME_LISTS) {
            Some(holder) => holder,
            None => {
                let holder = realm.new_object_with_proto(None);
                realm.define_property(o, slot, Value::Object(holder), 0);
                holder
            }
        };
        realm.define_property(holder, key, list.clone(), 0);
    }
    Ok(list)
}

/// One of the collections the document keeps: the same live object at each
/// access ([SameObject]), brought up to date when the document changed.
fn document_list(realm: &mut Realm, this: Value, list: DocumentList) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let object = this.as_object();
    let slot = rabbithole_js::PropertyKey::from(state().borrow().document_lists[list as usize]);
    if let Some(collection) = object.and_then(|o| realm.get_own_property(o, &slot)).and_then(|p| p.value.as_object()) {
        node::refresh_collection(realm, collection);
        return Ok(Value::Object(collection));
    }
    let collection = node::live_html_collection(realm, NodeRef { doc: d, node: Document::ROOT }, node::CollectionQuery::Document(list));
    if let Some(o) = object {
        realm.define_property(o, slot, collection.clone(), 0);
    }
    Ok(collection)
}

fn d_forms(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    document_list(realm, this, DocumentList::Forms)
}

fn d_images(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    document_list(realm, this, DocumentList::Images)
}

fn d_links(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    document_list(realm, this, DocumentList::Links)
}

fn d_anchors(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    document_list(realm, this, DocumentList::Anchors)
}

fn d_scripts(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    document_list(realm, this, DocumentList::Scripts)
}

fn d_embeds(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    document_list(realm, this, DocumentList::Embeds)
}

fn d_style_sheets(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let nodes: Vec<NodeRef> = with_doc(d, |doc| {
        doc.descendants(Document::ROOT)
            .filter(|&n| doc.blocked_sheets.is_empty() || !doc.blocked_sheets.contains(&n))
            .filter(|&n| doc.is_element(n, "style") || (doc.is_element(n, "link") && doc.attr(n, "rel").map(|r| r.to_ascii_lowercase().contains("stylesheet")).unwrap_or(false)))
            .map(|n| NodeRef { doc: d, node: n })
            .collect()
    });
    let mut sheets = Vec::new();
    for n in nodes {
        let w = wrap(realm, n);
        let s = realm.get_str(w, "sheet")?;
        sheets.push(s);
    }
    Ok(realm.new_array_value(sheets))
}

/// DOM "valid attribute local name".
pub(crate) fn valid_attribute_local_name(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| matches!(c, '\0' | '\t' | '\n' | '\u{c}' | '\r' | ' ' | '/' | '=' | '>'))
}

/// DOM "valid namespace prefix".
fn valid_namespace_prefix(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| matches!(c, '\0' | '\t' | '\n' | '\u{c}' | '\r' | ' ' | '/' | '>'))
}

#[allow(dead_code)]
fn is_xml_name(s: &str) -> bool {
    let start = |c: char| c.is_ascii_alphabetic() || c == '_' || c == ':' || (c as u32 >= 0xC0 && !matches!(c as u32, 0xD7 | 0xF7 | 0x37E | 0x2000..=0x200B | 0x200E..=0x206F | 0x2190..=0x2BFF | 0x2FF0..=0x3000 | 0xD800..=0xF8FF | 0xFDD0..=0xFDEF | 0xFFFE | 0xFFFF));
    let rest = |c: char| start(c) || c.is_ascii_digit() || c == '-' || c == '.' || c as u32 == 0xB7 || (0x300..=0x36F).contains(&(c as u32)) || (0x203F..=0x2040).contains(&(c as u32));
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if start(c) => chars.all(rest),
        _ => false,
    }
}

fn d_create_element(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let tag = arg_str(realm, args, 0)?;
    if !valid_element_local_name(&tag) {
        return Err(crate::misc::dom_exception(realm, "InvalidCharacterError", &format!("Failed to execute 'createElement' on 'Document': The tag name provided ('{tag}') is not a valid name.")));
    }
    crate::agent::around_foreign_native(realm, &mut |realm| create_element_in_document(realm, d, &tag, args))
}

/// A script element made by a script has its "force async" flag set.
fn note_script_created(n: NodeRef, tag: &str) {
    if n.doc == 0 && tag.eq_ignore_ascii_case("script") {
        state().borrow_mut().force_async_scripts.insert(n.node, true);
    }
}

fn create_element_in_document(realm: &mut Realm, d: u32, tag: &str, args: &[Value]) -> JsResult<Value> {
    // XML documents keep the name as given (null namespace, or HTML for
    // application/xhtml+xml documents).
    let xml = with_doc(d, |doc| (!doc.is_html).then(|| doc.content_type == "application/xhtml+xml"));
    if let Some(xhtml) = xml {
        let ns = if xhtml { Namespace::Html } else { Namespace::None };
        let registry = crate::shadow::registry_creation_option(realm, d, &arg(args, 1), false)?;
        let node = with_doc(d, |doc| {
            let node = doc.create_element_ns(ns, None, tag, vec![]);
            doc.set_custom_element_registry(node, registry);
            node
        });
        let n = NodeRef { doc: d, node };
        note_script_created(n, tag);
        if xhtml && matches!(registry, rabbithole_dom::CustomElementRegistry::Scoped(_)) {
            if let Some(def) = crate::shadow::definition_for(n) {
                let element = crate::host::upgrade_custom_element(realm, n, &def, true);
                crate::shadow::flush(realm);
                return Ok(element);
            }
        }
        return Ok(wrap(realm, n));
    }
    let options = arg(args, 1);
    let is_attr = dict_str(realm, &options, "is")?;
    let registry = crate::shadow::registry_creation_option(realm, d, &options, is_attr.is_some())?;
    let node = with_doc(d, |doc| {
        let mut attrs = Vec::new();
        if let Some(isv) = is_attr {
            attrs.push(("is".to_string(), isv));
        }
        let node = doc.create_element(&tag.to_ascii_lowercase(), attrs);
        doc.set_custom_element_registry(node, registry);
        node
    });
    note_script_created(NodeRef { doc: d, node }, tag);
    // Defined custom elements are created by running their constructor.
    if let Some(def) = (d == 0 || matches!(registry, rabbithole_dom::CustomElementRegistry::Scoped(_)))
        .then(|| crate::shadow::definition_for(NodeRef { doc: d, node })).flatten() {
        let el = crate::host::upgrade_custom_element(realm, NodeRef { doc: d, node }, &def, true);
        crate::shadow::flush(realm);
        return Ok(el);
    }
    Ok(wrap(realm, NodeRef { doc: d, node }))
}

/// DOM "validate and extract" (DOM §1.4): a namespace and qualified name
/// → (namespace, prefix, local name), or the DOMException to throw.
pub(crate) fn validate_and_extract(ns: Option<String>, qname: &str) -> Result<(Namespace, Option<String>, String), (&'static str, String)> {
    validate_and_extract_in(ns, qname, false)
}

/// "validate and extract" for an element (`attribute` false) or an
/// attribute qualified name.
pub(crate) fn validate_and_extract_in(ns: Option<String>, qname: &str, attribute: bool) -> Result<(Namespace, Option<String>, String), (&'static str, String)> {
    const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
    const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";
    let ns = ns.filter(|s| !s.is_empty());
    let (prefix, local) = match qname.split_once(':') {
        Some((p, l)) => {
            if !valid_namespace_prefix(p) {
                return Err(("InvalidCharacterError", format!("'{qname}' is not a valid qualified name.")));
            }
            (Some(p.to_string()), l.to_string())
        }
        None => (None, qname.to_string()),
    };
    let ok = if attribute { valid_attribute_local_name(&local) } else { valid_element_local_name(&local) };
    if !ok {
        return Err(("InvalidCharacterError", format!("'{qname}' is not a valid name.")));
    }
    let ns_err = || Err(("NamespaceError", format!("'{qname}' is not a valid qualified name for this namespace.")));
    if prefix.is_some() && ns.is_none() {
        return ns_err();
    }
    if prefix.as_deref() == Some("xml") && ns.as_deref() != Some(XML_NS) {
        return ns_err();
    }
    let is_xmlns = qname == "xmlns" || prefix.as_deref() == Some("xmlns");
    if is_xmlns != (ns.as_deref() == Some(XMLNS_NS)) {
        return ns_err();
    }
    Ok((Namespace::from_uri(ns.as_deref()), prefix, local))
}

fn d_create_element_ns(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    // `DOMString? namespace`: null and undefined are no namespace.
    let ns = match args.first().map(Value::v) {
        None | Some(V::Null) | Some(V::Undefined) => None,
        Some(v) => Some(realm.to_rust_string(v.to_value())?),
    };
    let qname = arg_str(realm, args, 1)?;
    let (ns, prefix, local) = match validate_and_extract(ns, &qname) {
        Ok(v) => v,
        Err((name, msg)) => return Err(crate::misc::dom_exception(realm, name, &msg)),
    };
    let svg = ns == Namespace::Svg;
    let html = ns == Namespace::Html;
    let mut attrs = Vec::new();
    let options = arg(args, 2);
    if html {
        if let Some(is) = dict_str(realm, &options, "is")? {
            attrs.push(("is".to_string(), is));
        }
    }
    let registry = crate::shadow::registry_creation_option(realm, d, &options, !attrs.is_empty())?;
    let node_id = with_doc(d, |doc| {
        let node = doc.create_element_ns(ns, prefix, &local, attrs);
        doc.set_custom_element_registry(node, registry);
        node
    });
    let node = NodeRef { doc: d, node: node_id };
    if html {
        note_script_created(node, &local);
    }
    if html && (d == 0 || matches!(registry, rabbithole_dom::CustomElementRegistry::Scoped(_))) {
        if let Some(def) = crate::shadow::definition_for(node) {
            let el = crate::host::upgrade_custom_element(realm, node, &def, true);
            crate::shadow::flush(realm);
            return Ok(el);
        }
    }
    let v = wrap(realm, node);
    if svg {
        if let V::Object(id) = v.v() {
            let class = crate::host::svg_class(&local);
            let p = proto(class);
            realm.obj_mut(id).set_proto(Some(p));
            realm.set_class_name(id, class);
        }
    }
    Ok(v)
}

fn d_create_text_node(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let text = arg_str(realm, args, 0)?;
    let node = with_doc(d, |doc| doc.create_text(&text));
    Ok(wrap(realm, NodeRef { doc: d, node }))
}

fn d_create_cdata_section(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(r) = crate::agent::in_node_realm(realm, &this, args, d_create_cdata_section) {
        return r;
    }
    let d = this_doc(realm, &this)?;
    if args.is_empty() {
        return Err(realm.throw_type_error("Failed to execute 'createCDATASection' on 'Document': 1 argument required, but only 0 present."));
    }
    let text = arg_str(realm, args, 0)?;
    if with_doc(d, |doc| doc.is_html) {
        return Err(crate::misc::dom_exception(realm, "NotSupportedError", "Failed to execute 'createCDATASection' on 'Document': This operation is not supported for HTML documents."));
    }
    if text.contains("]]>") {
        return Err(crate::misc::dom_exception(realm, "InvalidCharacterError", "Failed to execute 'createCDATASection' on 'Document': String cannot contain ']]>' since that is the end delimiter of a CData section."));
    }
    let node = with_doc(d, |doc| doc.create_cdata(&text));
    Ok(wrap(realm, NodeRef { doc: d, node }))
}

fn d_create_processing_instruction(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    if args.len() < 2 {
        return Err(realm.throw_type_error(&format!("Failed to execute 'createProcessingInstruction' on 'Document': 2 arguments required, but only {} present.", args.len())));
    }
    let target = arg_str(realm, args, 0)?;
    let data = arg_str(realm, args, 1)?;
    if !is_xml_name(&target) {
        return Err(crate::misc::dom_exception(realm, "InvalidCharacterError", &format!("Failed to execute 'createProcessingInstruction' on 'Document': The target provided ('{target}') is not a valid name.")));
    }
    if data.contains("?>") {
        return Err(crate::misc::dom_exception(realm, "InvalidCharacterError", &format!("Failed to execute 'createProcessingInstruction' on 'Document': The data provided ('{data}') contains '?>'.")));
    }
    let node = with_doc(d, |doc| doc.create_pi(&target, &data));
    Ok(wrap(realm, NodeRef { doc: d, node }))
}

fn d_create_comment(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let text = arg_str_opt(realm, args, 0)?.unwrap_or_default();
    let node = with_doc(d, |doc| doc.create(NodeData::Comment(text.into())));
    Ok(wrap(realm, NodeRef { doc: d, node }))
}

fn d_create_document_fragment(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_node_realm(realm, &this, args, d_create_document_fragment) {
        return result;
    }
    let d = this_doc(realm, &this)?;
    let node = with_doc(d, |doc| doc.create_element("#fragment", vec![]));
    Ok(wrap(realm, NodeRef { doc: d, node }))
}

fn d_create_event(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = this_doc(realm, &this)?;
    let iface = arg_str(realm, args, 0)?;
    // DOM `createEvent()`: the legacy interface names.
    let class = match iface.to_ascii_lowercase().as_str() {
        "mouseevents" | "mouseevent" => "MouseEvent",
        "keyboardevent" => "KeyboardEvent",
        "customevent" => "CustomEvent",
        "uievents" | "uievent" => "UIEvent",
        "focusevent" => "FocusEvent",
        "compositionevent" => "CompositionEvent",
        "hashchangeevent" => "HashChangeEvent",
        "messageevent" => "MessageEvent",
        "storageevent" => "StorageEvent",
        "dragevent" => "DragEvent",
        "touchevent" => "TouchEvent",
        "textevent" => "TextEvent",
        "beforeunloadevent" => "BeforeUnloadEvent",
        "devicemotionevent" => "DeviceMotionEvent",
        "deviceorientationevent" => "DeviceOrientationEvent",
        "event" | "events" | "htmlevents" | "svgevents" => "Event",
        _ => return Err(crate::misc::dom_exception(realm, "NotSupportedError", &format!("Failed to execute 'createEvent' on 'Document': The provided event type ('{iface}') is invalid."))),
    };
    let known = matches!(class, "Event" | "MouseEvent" | "KeyboardEvent" | "CustomEvent" | "UIEvent" | "FocusEvent");
    let id = crate::events::create_event(realm, if known { class } else { "Event" }, "", &crate::EventInit::simple(false, false), false);
    if !known {
        // Interfaces defined in JS: use their prototype when present.
        let g = Value::Object(realm.global());
        let ctor = realm.get_str(g, class)?;
        if ctor.is_object() {
            let p = realm.get_str(ctor, "prototype")?;
            if let V::Object(p) = p.v() {
                realm.obj_mut(id).set_proto(Some(p));
            }
        }
    }
    if let Some(d) = realm.host_data_mut::<crate::events::EventData>(id) {
        d.initialized = false;
    }
    if class == "CustomEvent" {
        realm.define_property(id, "detail", Value::Null, ACC);
    }
    Ok(Value::Object(id))
}

fn d_create_attribute(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(r) = crate::agent::in_node_realm(realm, &this, args, d_create_attribute) {
        return r;
    }
    let _ = this_doc(realm, &this)?;
    let name = arg_str(realm, args, 0)?.to_ascii_lowercase();
    let a = object_from(realm, vec![("name", Value::str(&name)), ("value", Value::str("")), ("nodeName", Value::str(&name)), ("nodeValue", Value::str("")), ("specified", Value::Bool(true))]);
    if let V::Object(o) = a.v() {
        let p = proto("Attr");
        realm.obj_mut(o).set_proto(Some(p));
    }
    Ok(a)
}

fn d_import_node(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let node = arg(args, 0);
    let Some(mut n) = node_of(realm, &node) else {
        return Err(realm.throw_type_error("parameter 1 is not of type 'Node'"));
    };
    let options = arg(args, 1);
    let registry_option = if options.is_object() || options.is_null() {
        let value = dict_value(realm, &options, "customElementRegistry")?;
        Some(realm.root(value))
    } else {
        None
    };
    let fallback = match registry_option.as_ref().map(|root| root.value()) {
        Some(value) if !value.is_undefined() => Some(crate::shadow::registry_binding_from_value(realm, d, &value)?),
        _ => None,
    };
    let deep = if registry_option.is_some() {
        let self_only = dict_bool(realm, &options, "selfOnly")?.unwrap_or(false);
        // Dictionary getters can adopt the source node while converting options.
        n = node_of(realm, &node).ok_or_else(|| realm.throw_type_error("parameter 1 is not of type 'Node'"))?;
        !self_only
    } else {
        realm.to_boolean(&options)
    };
    if n.node == Document::ROOT || with_doc(n.doc, |doc| doc.shadow_host(n.node).is_some()) {
        return Err(crate::misc::dom_exception(realm, "NotSupportedError", "Failed to execute 'importNode' on 'Document': The node provided is a document or a shadow root, which may not be imported."));
    }
    let destination = crate::shadow::document_registry_binding(realm, d);
    let fallback = fallback.unwrap_or(destination);
    let source = if n.doc == d { destination } else { crate::shadow::document_registry_binding(realm, n.doc) };
    let source_has_global = source == rabbithole_dom::CustomElementRegistry::Global;
    let copy = crate::templates::clone_node(realm, n, d, deep)?;
    let scopes = with_doc(copy.doc, |doc| {
        doc.resolve_imported_custom_element_registries(copy.node, source_has_global, destination, fallback)
    });
    for id in scopes {
        crate::shadow::retain_registry_in_document(realm, copy.doc, rabbithole_dom::CustomElementRegistry::Scoped(id));
    }
    crate::shadow::queue_upgrades(realm, copy);
    crate::shadow::drain_ce_reactions(realm);
    Ok(wrap(realm, copy))
}

fn d_adopt_node(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    if let Some(n) = node_of(realm, &arg(args, 0)) {
        if n.node == Document::ROOT {
            return Err(crate::misc::dom_exception(realm, "NotSupportedError", "The node provided is a document, which may not be adopted."));
        }
        if with_doc(n.doc, |doc| doc.shadow_host(n.node).is_some()) {
            return Err(crate::misc::dom_exception(realm, "HierarchyRequestError", "The node provided is a shadow root, which may not be adopted."));
        }
        if n.doc == d {
            node::remove_node(realm, n);
            if crate::shadow::has_pending_reactions() {
                rabbithole_js::request_post_native();
            }
        } else {
            node::adopt(realm, n, d);
        }
    }
    Ok(arg(args, 0))
}

fn d_has_focus(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let doc = this_doc(realm, &this)?;
    if doc == 0 {
        return Ok(Value::Bool(with_env(|env| env.document_has_focus(None))));
    }
    let focused = crate::host::frame_id_of(doc).is_some_and(|frame| {
        with_env(|env| env.document_has_focus(Some(frame)))
    });
    Ok(Value::Bool(focused))
}

fn implementation_has_feature(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(true))
}

fn d_dir_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let value = with_doc(d, |doc| {
        let raw = doc.html_element().and_then(|root| doc.attr(root, "dir")).unwrap_or("");
        ["ltr", "rtl", "auto"].into_iter().find(|keyword| raw.eq_ignore_ascii_case(keyword)).unwrap_or("")
    });
    Ok(Value::str(value))
}

fn d_dir_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let value = arg_str(realm, args, 0)?;
    if let Some(root) = with_doc(d, |doc| doc.html_element()) {
        crate::element::set_attribute(realm, NodeRef { doc: d, node: root }, "dir", Some(&value));
    }
    Ok(Value::Undefined)
}

fn d_design_mode(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    Ok(Value::str(if with_doc(d, |doc| doc.design_mode) { "on" } else { "off" }))
}

fn d_design_mode_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let raw = arg_str(realm, args, 0)?;
    let on = raw.eq_ignore_ascii_case("on");
    if !on && !raw.eq_ignore_ascii_case("off") { return Ok(Value::Undefined); }
    if !with_doc(d, |doc| doc.set_design_mode(on)) {
        return Ok(Value::Undefined);
    }
    if d == 0 { mark_dirty(); }
    let focus = with_doc(d, |doc| {
        if !on { return None; }
        let node = doc.child_elements(Document::ROOT).next()?;
        let point = rabbithole_dom::BoundaryPoint { node, offset: 0 };
        doc.set_selection(point, point);
        Some(node)
    });
    if let Some(node) = focus {
        let element = wrap_opt(realm, d, Some(node));
        crate::element::e_focus(realm, element, &[])?;
    }
    Ok(Value::Undefined)
}

fn d_element_from_point(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let doc = this_doc(realm, &this)?;
    elements_at_point(realm, NodeRef { doc, node: Document::ROOT }, args, false)
}

fn d_elements_from_point(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let doc = this_doc(realm, &this)?;
    elements_at_point(realm, NodeRef { doc, node: Document::ROOT }, args, true)
}

/// Both DocumentOrShadowRoot queries use the same paint-order hit list,
/// retargeted against the receiving document or shadow root.
pub(crate) fn elements_at_point(realm: &mut Realm, context: NodeRef, args: &[Value], multiple: bool) -> JsResult<Value> {
    let method = if multiple { "elementsFromPoint" } else { "elementFromPoint" };
    let interface = if context.node == Document::ROOT { "Document" } else { "ShadowRoot" };
    let count = args.len();
    if count < 2 {
        return Err(realm.throw_type_error(&format!("Failed to execute '{method}' on '{interface}': 2 arguments required, but only {count} present.")));
    }
    let coordinate = |realm: &mut Realm, value| {
        let value = realm.to_number(value)?;
        if !value.is_finite() {
            return Err(realm.throw_type_error(&format!("Failed to execute '{method}' on '{interface}': The provided double value is non-finite.")));
        }
        Ok(value)
    };
    let x = coordinate(realm, arg(args, 0))?;
    let y = coordinate(realm, arg(args, 1))?;
    let (vw, vh) = with_env(|env| env.viewport());
    let mut targets = Vec::new();
    if context.doc == 0 && x >= 0.0 && y >= 0.0 && x <= vw as f64 && y <= vh as f64 {
        let mut hits = hit_test_all(x as f32, y as f32);
        // An image with an image map is hit through its areas.
        for hit in hits.iter_mut() {
            if let Some(area) = image_map_area_at(*hit, x as f32, y as f32) {
                *hit = area;
            }
        }
        targets = with_doc(0, |doc| {
            let mut targets = Vec::new();
            for node in hits {
                let target = crate::shadow::retarget(doc, node, context.node);
                if doc.element(target).is_some_and(|element| !element.tag.starts_with('#')) && !targets.contains(&target) {
                    targets.push(target);
                    if !multiple {
                        return targets;
                    }
                }
            }
            if let Some(root) = doc.child_elements(Document::ROOT).next() {
                if !targets.contains(&root) {
                    targets.push(root);
                }
            }
            targets
        });
    }
    if multiple {
        let values = targets.into_iter().map(|node| wrap_main(realm, node)).collect();
        Ok(realm.new_array_value(values))
    } else {
        Ok(wrap_opt(realm, context.doc, targets.first().copied()))
    }
}

/// The `<map>` an image's `usemap` names (HTML "rules for parsing a
/// hash-name reference"): the first map in tree order whose id or name is
/// the part after the first `#`.
fn image_map_of(doc: &Document, img: NodeId) -> Option<NodeId> {
    let usemap = doc.attr(img, "usemap")?;
    let (_, name) = usemap.split_once('#')?;
    if name.is_empty() {
        return None;
    }
    let root = doc.containing_shadow_root(img).unwrap_or(Document::ROOT);
    doc.descendants(root).find(|&n| {
        doc.element(n).is_some_and(|e| e.tag == "map" && e.ns == rabbithole_dom::Namespace::Html)
            && (doc.attr(n, "id") == Some(name) || doc.attr(n, "name") == Some(name))
    })
}

/// HTML "rules for parsing a list of floating-point numbers" (coords).
fn parse_coords(s: &str) -> Vec<f32> {
    let sep = |c: char| matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r' | ',' | ';');
    s.split(sep).filter(|t| !t.is_empty()).map(|t| {
        // Leading number of the token (garbage after it is ignored).
        let end = t.char_indices().find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || (i == 0 && c == '-') || c == 'e' || c == 'E')).map(|(i, _)| i).unwrap_or(t.len());
        t[..end].parse::<f32>().unwrap_or(0.0)
    }).collect()
}

/// Does `area`'s shape contain the point (in the image's coordinates)?
fn area_contains(doc: &Document, area: NodeId, px: f32, py: f32) -> bool {
    let shape = doc.attr(area, "shape").map(|s| s.trim().to_ascii_lowercase()).unwrap_or_else(|| "rect".into());
    let c = parse_coords(doc.attr(area, "coords").unwrap_or(""));
    match shape.as_str() {
        "default" => true,
        "circle" | "circ" => c.len() >= 3 && c[2] > 0.0 && (px - c[0]).powi(2) + (py - c[1]).powi(2) <= c[2] * c[2],
        "poly" | "polygon" => {
            if c.len() < 6 {
                return false;
            }
            let pts: Vec<(f32, f32)> = c.chunks_exact(2).map(|p| (p[0], p[1])).collect();
            let mut inside = false;
            let mut j = pts.len() - 1;
            for i in 0..pts.len() {
                let (xi, yi) = pts[i];
                let (xj, yj) = pts[j];
                if (yi > py) != (yj > py) && px < (xj - xi) * (py - yi) / (yj - yi) + xi {
                    inside = !inside;
                }
                j = i;
            }
            inside
        }
        "rect" | "rectangle" => {
            if c.len() < 4 {
                return false;
            }
            let (x0, x1) = (c[0].min(c[2]), c[0].max(c[2]));
            let (y0, y1) = (c[1].min(c[3]), c[1].max(c[3]));
            px >= x0 && px < x1 && py >= y0 && py < y1
        }
        _ => false,
    }
}

/// The `<area>` of an `<img usemap>` at viewport point (x, y), if any.
fn image_map_area_at(node: NodeId, x: f32, y: f32) -> Option<NodeId> {
    let map = with_doc(0, |doc| {
        if !doc.element(node).is_some_and(|e| e.tag == "img" && e.ns == rabbithole_dom::Namespace::Html) {
            return None;
        }
        image_map_of(doc, node)
    })?;
    // The point relative to the image's content box.
    let (px, py) = with_env(|env| {
        env.ensure_layout();
        let rect = env.node_rect(node)?;
        let (sx, sy) = env.scroll();
        let style = env.computed_style(node)?;
        let pad = env.used_box_edges(node).map(|(_, p)| (p[3], p[0])).unwrap_or((0.0, 0.0));
        Some((x + sx - rect.x - style.border_width.left - pad.0, y + sy - rect.y - style.border_width.top - pad.1))
    })?;
    with_doc(0, |doc| {
        doc.descendants(map).find(|&a| doc.element(a).is_some_and(|e| e.tag == "area" && e.ns == rabbithole_dom::Namespace::Html) && area_contains(doc, a, px, py))
    })
}

fn hit_test_all(x: f32, y: f32) -> Vec<NodeId> {
    if let Some(hits) = with_env(|env| env.elements_from_point(x, y)) {
        return hits;
    }
    // Embedders without a paint-order hit test use reverse tree order
    // and still include every element whose box contains the point.
    let candidates: Vec<NodeId> = with_doc(0, |doc| doc.shadow_including_descendants(Document::ROOT).into_iter()
        .filter(|&node| doc.element(node).is_some_and(|element| !element.tag.starts_with('#')) && !doc.is_inert(node)).collect());
    with_env(|env| {
        env.ensure_layout();
        let (sx, sy) = env.scroll();
        candidates.into_iter().rev()
            .filter(|&node| env.node_rect(node).is_some_and(|rect| rect.contains(x + sx, y + sy))).collect()
    })
}

/// `document.write(...)` (HTML §8.4.3): markup goes to the document's
/// script-created parser at its insertion point (see `docparser`).
/// The text of `document.write(...text)`: the concatenated strings, or
/// with Trusted Types required, all TrustedHTML or one compliant string.
fn write_text(realm: &mut Realm, args: &[Value], sink: &str) -> JsResult<String> {
    if crate::csp::trusted_types_required() {
        let global = Value::Object(realm.global());
        let f = realm.get_str(global.clone(), "__rhTrustedWriteSink")?;
        if f.is_object() {
            let list = realm.new_array_value(args.to_vec());
            let v = realm.call(f, global, &[list, Value::str(sink)])?;
            return realm.to_rust_string(v);
        }
    }
    let mut text = String::new();
    for a in args {
        text.push_str(&realm.to_rust_string(a.clone())?);
    }
    Ok(text)
}

fn d_write(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let text = write_text(realm, args, "Document write")?;
    write_html(realm, d, &text)
}

fn d_writeln(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let mut text = write_text(realm, args, "Document writeln")?;
    text.push('\n');
    write_html(realm, d, &text)
}

fn write_html(realm: &mut Realm, d: u32, html: &str) -> JsResult<Value> {
    // Snapshot loading and document.open writers share docparser's live
    // insertion point, including partial tokens and nested script writes.
    let (loading, current) = {
        let st = state();
        let st = st.borrow();
        (st.loading, st.current_script)
    };
    // Like browsers: an external script that is not parser-inserted (async
    // or injected) cannot write into a document it did not open.
    if d == 0 && !loading && !crate::docparser::has_insertion_point(0) {
        if let Some(cs) = current {
            if with_doc(0, |doc| doc.attr(cs.node, "src").is_some()) {
                crate::host::log("warn", "Failed to execute 'write' on 'Document': It isn't possible to write into a document from an asynchronously-loaded external script unless it is explicitly opened.");
                return Ok(Value::Undefined);
            }
        }
    }
    crate::docparser::write(realm, d, html)?;
    crate::shadow::flush(realm);
    Ok(Value::Undefined)
}

/// `document.open()` (HTML §8.4.1): empty the document and start a
/// script-created parser.
fn d_open(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    // open(url, name, features): window.open.
    if args.len() >= 3 {
        let w = realm.global();
        return realm.invoke(Value::Object(w), "open", args);
    }
    crate::docparser::open(realm, d)?;
    crate::shadow::flush(realm);
    Ok(this)
}

/// `document.close()` (HTML §8.4.2): end the script-created parser's input
/// and parse to the end.
fn d_close(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    crate::docparser::close(realm, d)?;
    crate::shadow::flush(realm);
    Ok(Value::Undefined)
}

fn d_create_range(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    crate::misc::new_range(realm, d)
}

fn d_create_tree_walker(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = this_doc(realm, &this)?;
    crate::misc::new_tree_walker(realm, args, false)
}

fn d_create_node_iterator(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = this_doc(realm, &this)?;
    crate::misc::new_tree_walker(realm, args, true)
}

fn d_get_selection(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = this_doc(realm, &this)?;
    crate::misc::selection_object(realm)
}

fn d_implementation(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = this_doc(realm, &this)?;
    let o = realm.new_object();
    realm.define_method(o, "createHTMLDocument", 1, impl_create_html_document);
    realm.define_method(o, "createDocument", 3, impl_create_html_document);
    realm.define_method(o, "hasFeature", 2, implementation_has_feature);
    realm.define_method(o, "createDocumentType", 3, impl_null);
    Ok(Value::Object(o))
}

fn impl_null(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Null)
}

/// Register a parsed document (no browsing context) and wrap it.
pub(crate) fn new_aux_document_from(realm: &mut Realm, doc: Document) -> Value {
    let key = {
        let st = state();
        let mut st = st.borrow_mut();
        st.extra_docs.push(doc.into());
        st.extra_docs.len() as u32
    };
    crate::element::queue_pending_details_toggles(realm, key);
    wrap(realm, NodeRef { doc: key, node: Document::ROOT })
}

fn impl_create_html_document(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let title = arg_str_opt(realm, args, 0)?.unwrap_or_default();
    let html = format!("<!doctype html><html><head><title>{}</title></head><body></body></html>", title.replace('<', "&lt;"));
    Ok(new_aux_document_from(realm, rabbithole_html::parse_with_options(&html, false, false)))
}

/// Parse an auxiliary HTML document with declarative shadow roots enabled.
pub(crate) fn parse_html_document(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let source = arg_str(realm, args, 0)?;
    let mut doc = rabbithole_html::parse_with_options(&source, false, true);
    doc.url = Some(crate::window::current_href());
    Ok(new_aux_document_from(realm, doc))
}

fn d_null(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Null)
}

fn d_fonts(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let (p, resolve, _) = realm.new_promise();
    realm.call(Value::Object(resolve), Value::Undefined, &[Value::Undefined])?;
    let o = object_from(realm, vec![("ready", Value::Object(p)), ("status", Value::str("loaded")), ("size", Value::Number(0.0))]);
    if let V::Object(id) = o.v() {
        realm.define_method(id, "load", 1, fonts_load);
        realm.define_method(id, "check", 1, d_true);
        realm.define_method(id, "add", 1, d_null);
        realm.define_method(id, "addEventListener", 2, d_null);
        realm.define_method(id, "forEach", 1, d_null);
    }
    Ok(o)
}

fn fonts_load(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let (p, resolve, _) = realm.new_promise();
    let arr = realm.new_array_value(vec![]);
    realm.call(Value::Object(resolve), Value::Undefined, &[arr])?;
    Ok(Value::Object(p))
}

fn d_true(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(true))
}

fn d_doctype(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let dt = with_doc(d, |doc| doc.doctype());
    Ok(wrap_opt(realm, d, dt))
}

/// `document.location`: null for documents without a browsing context
/// (DOMParser, createDocument, createHTMLDocument).
fn d_location(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    if let Some(frame) = frame_id_of(d) {
        let window = crate::frames::window_for(realm, Some(frame))?;
        return realm.get_str(window, "location");
    }
    if d != 0 {
        return Ok(Value::Null);
    }
    crate::window::location_getter(realm, this, args)
}

/// `document.location = url` is `document.location.href = url`
/// ([PutForwards=href]); without a browsing context it does nothing.
fn d_location_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let location = d_location(realm, this, &[])?;
    if location.as_object().is_some() {
        realm.set_str(location, "href", arg(args, 0))?;
    }
    Ok(Value::Undefined)
}

fn d_content_type(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    Ok(Value::str(&with_doc(d, |doc| doc.content_type.clone())))
}

fn d_character_set(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    Ok(Value::str(&with_doc(d, |doc| doc.character_set.clone())))
}

fn d_compat_mode(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &this)?;
    let quirks = with_doc(d, |doc| doc.quirks_mode == rabbithole_dom::QuirksMode::Quirks);
    Ok(Value::str(if quirks { "BackCompat" } else { "CSS1Compat" }))
}

/// `__rhNative.createDoctype(document, name, publicId, systemId)`: a new
/// DocumentType node owned by `document` (DOMImplementation.createDocumentType).
pub(crate) fn create_doctype(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let d = this_doc(realm, &arg(args, 0))?;
    let name = arg_str(realm, args, 1)?;
    let public_id = arg_str_opt(realm, args, 2)?.unwrap_or_default();
    let system_id = arg_str_opt(realm, args, 3)?.unwrap_or_default();
    let node = with_doc(d, |doc| doc.create(NodeData::Doctype(rabbithole_dom::DoctypeData { name, public_id, system_id })));
    Ok(wrap(realm, NodeRef { doc: d, node }))
}

/// `__rhNative.createXMLDocument()`: a new, empty XML document
/// (DOMImplementation.createDocument).
pub(crate) fn create_xml_document(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let mut doc = Document::new();
    doc.is_html = false;
    let ns = arg_str_opt(realm, args, 0)?.unwrap_or_default();
    doc.content_type = match ns.as_str() {
        "http://www.w3.org/1999/xhtml" => "application/xhtml+xml",
        "http://www.w3.org/2000/svg" => "image/svg+xml",
        _ => "application/xml",
    }
    .to_string();
    Ok(new_aux_document_from(realm, doc))
}

/// `__rhNative.validateQName(name)`: throws the DOMException of "validate"
/// for a qualified name (InvalidCharacterError / NamespaceError).
pub(crate) fn validate_qname(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str(realm, args, 0)?;
    // Any namespace: only the name productions are checked.
    let ns = if name == "xmlns" || name.starts_with("xmlns:") { "http://www.w3.org/2000/xmlns/" } else if name.starts_with("xml:") { "http://www.w3.org/XML/1998/namespace" } else { "urn:x" };
    match validate_and_extract(Some(ns.to_string()), &name) {
        Ok(_) => Ok(Value::Undefined),
        Err((n, msg)) => Err(crate::misc::dom_exception(realm, n, &msg)),
    }
}

pub(crate) fn install(realm: &mut Realm) {
    let d = define_class(realm, "Document", Some("Node"), doc_ctor);
    crate::node::install_parent_node(realm, d);
    crate::node::install_get_elements_by(realm, d);
    state().borrow_mut().protos.insert("HTMLDocument", d);
    let acc = |realm: &mut Realm, name: &str, g: rabbithole_js::NativeFn, s: Option<rabbithole_js::NativeFn>| realm.define_accessor(d, name, Some(g), s, ACC);
    acc(realm, "documentElement", d_document_element, None);
    acc(realm, "head", d_head, None);
    acc(realm, "body", d_body, Some(d_body_set));
    acc(realm, "title", d_title_get, Some(d_title_set));
    acc(realm, "URL", d_url, None);
    acc(realm, "documentURI", d_url, None);
    acc(realm, "referrer", d_referrer, None);
    acc(realm, "domain", d_domain, Some(d_domain_set));
    acc(realm, "cookie", d_cookie_get, Some(d_cookie_set));
    acc(realm, "readyState", d_ready_state, None);
    acc(realm, "defaultView", d_default_view, None);
    acc(realm, "customElementRegistry", d_custom_element_registry, None);
    acc(realm, "activeElement", d_active_element, None);
    acc(realm, "scrollingElement", d_scrolling_element, None);
    acc(realm, "currentScript", d_current_script, None);
    acc(realm, "forms", d_forms, None);
    acc(realm, "images", d_images, None);
    acc(realm, "links", d_links, None);
    acc(realm, "anchors", d_anchors, None);
    acc(realm, "scripts", d_scripts, None);
    acc(realm, "embeds", d_embeds, None);
    acc(realm, "plugins", d_embeds, None);
    acc(realm, "styleSheets", d_style_sheets, None);
    acc(realm, "implementation", d_implementation, None);
    acc(realm, "hidden", d_hidden, None);
    acc(realm, "prerendering", d_hidden, None);
    acc(realm, "wasDiscarded", d_hidden, None);
    acc(realm, "pointerLockElement", d_null, None);
    acc(realm, "pictureInPictureElement", d_null, None);
    acc(realm, "fonts", d_fonts, None);
    acc(realm, "doctype", d_doctype, None);
    acc(realm, "compatMode", d_compat_mode, None);
    acc(realm, "location", d_location, Some(d_location_set));
    for name in ["characterSet", "charset", "inputEncoding"] {
        acc(realm, name, d_character_set, None);
    }
    acc(realm, "contentType", d_content_type, None);
    acc(realm, "designMode", d_design_mode, Some(d_design_mode_set));
    acc(realm, "dir", d_dir_get, Some(d_dir_set));
    acc(realm, "visibilityState", d_visibility_state, None);
    let m = |realm: &mut Realm, name: &str, arity: u32, f: rabbithole_js::NativeFn| {
        realm.define_method(d, name, arity, f);
    };
    m(realm, "getElementById", 1, d_get_element_by_id);
    m(realm, "getElementsByName", 1, d_get_elements_by_name);
    m(realm, "createElement", 1, d_create_element);
    m(realm, "createElementNS", 2, d_create_element_ns);
    m(realm, "createTextNode", 1, d_create_text_node);
    m(realm, "createComment", 1, d_create_comment);
    m(realm, "createDocumentFragment", 0, d_create_document_fragment);
    m(realm, "createEvent", 1, d_create_event);
    m(realm, "createAttribute", 1, d_create_attribute);
    m(realm, "createAttributeNS", 2, d_create_attribute);
    m(realm, "createRange", 0, d_create_range);
    m(realm, "createTreeWalker", 2, d_create_tree_walker);
    m(realm, "createNodeIterator", 2, d_create_node_iterator);
    m(realm, "createCDATASection", 1, d_create_cdata_section);
    m(realm, "createProcessingInstruction", 2, d_create_processing_instruction);
    m(realm, "importNode", 2, d_import_node);
    m(realm, "adoptNode", 1, d_adopt_node);
    m(realm, "hasFocus", 0, d_has_focus);
    m(realm, "elementFromPoint", 2, d_element_from_point);
    m(realm, "elementsFromPoint", 2, d_elements_from_point);
    m(realm, "caretRangeFromPoint", 2, d_null);
    // `write` and `writeln` let the collector run while the scripts they write run (see
    // `NativeFunction::gc_safe`): what they hold across those scripts is the document id and the text
    // (Rust values) and their receiver and arguments (rooted by the call); the parser's state is DOM node
    // ids in host state, and the script execution below is the one the host loop runs at top level.
    for (name, f) in [("write", d_write as rabbithole_js::NativeFn), ("writeln", d_writeln as rabbithole_js::NativeFn)] {
        let id = realm.define_method(d, name, 1, f);
        realm.set_gc_safe(id);
    }
    m(realm, "open", 0, d_open);
    m(realm, "close", 0, d_close);
    m(realm, "getSelection", 0, d_get_selection);
    m(realm, "exitFullscreen", 0, fonts_load);
    m(realm, "exitPointerLock", 0, d_null);
    m(realm, "getAnimations", 0, impl_empty_array);
    crate::events::install_handler_props(realm, d, &["readystatechange", "DOMContentLoaded", "visibilitychange", "prerenderingchange", "freeze", "resume", "selectionchange", "fullscreenchange", "pointerlockchange"]);
    crate::events::install_handler_props(realm, d, crate::element::EVENT_HANDLER_NAMES);
}

fn impl_empty_array(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(realm.new_array_value(vec![]))
}

/// `new Document()`: an empty XML document (DOM §4.5).
fn doc_ctor(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let mut doc = Document::new();
    doc.is_html = false;
    doc.content_type = "application/xml".to_string();
    let v = new_aux_document_from(realm, doc);
    if let V::Object(o) = v.v() {
        let p = realm.proto_from_new_target(proto("Document"));
        realm.obj_mut(o).set_proto(Some(p));
    }
    Ok(v)
}
