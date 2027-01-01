//! Smaller platform objects: `DOMException`, `DOMParser`, `XMLSerializer`,
//! `Range`, `TreeWalker`/`NodeIterator`, `Selection`, `AbortController`,
//! `customElements`, `Notification`, form data sets.

use crate::host::*;
use rabbithole_js::V;
use crate::node;
use rabbithole_dom::{Document, NodeData, NodeId};
use rabbithole_js::{JsResult, ObjectId, PropertyKey, Realm, Value, ALL, CONFIGURABLE, ENUMERABLE, HIDDEN};

const ACC: u8 = CONFIGURABLE | ENUMERABLE;

// ----------------------------------------------------------- DOMException

fn dom_exception_code(name: &str) -> u32 {
    match name {
        "IndexSizeError" => 1,
        "DOMStringSizeError" => 2,
        "HierarchyRequestError" => 3,
        "WrongDocumentError" => 4,
        "InvalidCharacterError" => 5,
        "NoDataAllowedError" => 6,
        "NoModificationAllowedError" => 7,
        "NotFoundError" => 8,
        "NotSupportedError" => 9,
        "InUseAttributeError" => 10,
        "InvalidStateError" => 11,
        "SyntaxError" => 12,
        "InvalidModificationError" => 13,
        "NamespaceError" => 14,
        "InvalidAccessError" => 15,
        "ValidationError" => 16,
        "TypeMismatchError" => 17,
        "SecurityError" => 18,
        "NetworkError" => 19,
        "AbortError" => 20,
        "URLMismatchError" => 21,
        "QuotaExceededError" => 22,
        "TimeoutError" => 23,
        "InvalidNodeTypeError" => 24,
        "DataCloneError" => 25,
        _ => 0,
    }
}

/// Build a `DOMException` value (to be returned as `Err`).
pub(crate) fn dom_exception(realm: &mut Realm, name: &str, message: &str) -> Value {
    let p = proto("DOMException");
    let o = realm.new_object_with_proto(Some(p));
    realm.set_class_name(o, "DOMException");
    realm.define_property(o, "name", Value::str(name), HIDDEN);
    realm.define_property(o, "message", Value::str(message), HIDDEN);
    realm.define_property(o, "code", Value::Number(dom_exception_code(name) as f64), HIDDEN);
    let stack = realm.build_stack_string(name, message);
    realm.define_property(o, "stack", Value::str(&stack), HIDDEN);
    Value::Object(o)
}

fn dom_exception_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let message = arg_str_opt(realm, args, 0)?.unwrap_or_default();
    let name = arg_str_opt(realm, args, 1)?.unwrap_or_else(|| "Error".into());
    let v = dom_exception(realm, &name, &message);
    if let V::Object(id) = v.v() {
        let p = realm.proto_from_new_target(proto("DOMException"));
        realm.obj_mut(id).set_proto(Some(p));
    }
    Ok(v)
}

fn dom_exception_to_string(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let name = realm.get_str(this.clone(), "name")?;
    let msg = realm.get_str(this, "message")?;
    let name = realm.to_rust_string(name)?;
    let msg = realm.to_rust_string(msg)?;
    Ok(Value::str(&if msg.is_empty() { name } else { format!("{name}: {msg}") }))
}

// --------------------------------------------------------------- DOMParser

fn dom_parser_ctor(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let p = realm.proto_from_new_target(proto("DOMParser"));
    let o = realm.new_object_with_proto(Some(p));
    Ok(Value::Object(o))
}

fn dom_parser_parse(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let src = arg_str(realm, args, 0)?;
    let ty = arg_str(realm, args, 1)?;
    // The new document's URL is the parser's associated document's.
    let url = Some(crate::window::current_href());
    match ty.as_str() {
        "text/html" => {
            let mut doc = rabbithole_html::parse_with_options(&src, false, false);
            doc.url = url;
            Ok(crate::document::new_aux_document_from(realm, doc))
        }
        "text/xml" | "application/xml" | "application/xhtml+xml" | "image/svg+xml" => {
            let mut doc = rabbithole_html::xml::parse_xml(&src);
            doc.content_type = ty.clone();
            doc.url = url;
            // An XML document with the Document interface (not XMLDocument).
            Ok(crate::document::new_aux_document_from(realm, doc))
        }
        _ => Err(realm.throw_type_error(&format!("Failed to execute 'parseFromString' on 'DOMParser': The provided value '{ty}' is not a valid enum value of type DOMParserSupportedType."))),
    }
}

fn xml_serializer_ctor(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let p = realm.proto_from_new_target(proto("XMLSerializer"));
    Ok(Value::Object(realm.new_object_with_proto(Some(p))))
}

fn xml_serializer_serialize(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let v = arg(args, 0);
    let Some(n) = node_of(realm, &v) else {
        // An Attr serializes as the empty string.
        if v.is_object() {
            let t = realm.get_str(v, "nodeType")?;
            if matches!(t.v(), V::Number(x) if x == 2.0) {
                return Ok(Value::str(""));
            }
        }
        return Err(realm.throw_type_error("Failed to execute 'serializeToString' on 'XMLSerializer': parameter 1 is not of type 'Node'."));
    };
    // XMLSerializer does not require well-formedness.
    let result = crate::serialization::xml(realm, n, false);
    crate::serialization::markup(realm, result)
}

// ------------------------------------------------------------------- Range

struct RangeData {
    doc: u32,
    start: Option<(NodeId, usize)>,
    end: Option<(NodeId, usize)>,
}

fn range_data(realm: &mut Realm, this: &Value) -> JsResult<ObjectId> {
    match this.v() {
        V::Object(o) if realm.host_data::<RangeData>(o).is_some() => Ok(o),
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

pub(crate) fn new_range(realm: &mut Realm, doc: u32) -> JsResult<Value> {
    let p = proto("Range");
    let o = realm.new_object_with_proto(Some(p));
    realm.set_host_data(o, Box::new(RangeData { doc, start: None, end: None }), rabbithole_js::Holds::Node);
    realm.set_class_name(o, "Range");
    Ok(Value::Object(o))
}

fn range_ctor(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    new_range(realm, 0)
}

fn range_set_start(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    let n = node_of(realm, &arg(args, 0));
    let off = realm.to_number(arg(args, 1)).unwrap_or(0.0).max(0.0) as usize;
    if let Some(n) = n {
        realm.host_data_mut::<RangeData>(o).unwrap().start = Some((n.node, off));
    }
    Ok(Value::Undefined)
}

fn range_set_end(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    let n = node_of(realm, &arg(args, 0));
    let off = realm.to_number(arg(args, 1)).unwrap_or(0.0).max(0.0) as usize;
    if let Some(n) = n {
        realm.host_data_mut::<RangeData>(o).unwrap().end = Some((n.node, off));
    }
    Ok(Value::Undefined)
}

fn range_select_node_contents(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    if let Some(n) = node_of(realm, &arg(args, 0)) {
        let count = with_doc(n.doc, |doc| doc.children(n.node).count());
        let d = realm.host_data_mut::<RangeData>(o).unwrap();
        d.start = Some((n.node, 0));
        d.end = Some((n.node, count));
    }
    Ok(Value::Undefined)
}

fn range_select_node(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    if let Some(n) = node_of(realm, &arg(args, 0)) {
        let (parent, idx) = with_doc(n.doc, |doc| {
            let p = doc.parent(n.node);
            let idx = p.map(|p| doc.children(p).position(|c| c == n.node).unwrap_or(0)).unwrap_or(0);
            (p, idx)
        });
        if let Some(p) = parent {
            let d = realm.host_data_mut::<RangeData>(o).unwrap();
            d.start = Some((p, idx));
            d.end = Some((p, idx + 1));
        }
    }
    Ok(Value::Undefined)
}

fn range_nodes(realm: &Realm, o: ObjectId) -> (u32, Vec<NodeId>) {
    let d = realm.host_data::<RangeData>(o).unwrap();
    let doc = d.doc;
    let (Some((sn, so)), Some((en, eo))) = (d.start, d.end) else { return (doc, Vec::new()) };
    if sn == en {
        return (doc, with_doc(doc, |d| d.children(sn).skip(so).take(eo.saturating_sub(so)).collect()));
    }
    (doc, with_doc(doc, |d| d.children(sn).skip(so).collect()))
}

fn range_clone_contents(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    let (doc, nodes) = range_nodes(realm, o);
    let frag = with_doc(doc, |d| d.create_element("#fragment", vec![]));
    for node in nodes {
        let copied = crate::templates::clone_node(realm, NodeRef { doc, node }, doc, true)?;
        with_doc(doc, |d| d.append_child(frag, copied.node));
    }
    Ok(wrap(realm, NodeRef { doc, node: frag }))
}

#[cfg(test)]
#[test]
fn legacy_range_clone_follows_an_adopted_template_fragment() {
    let (mut env, mut host) = crate::tests::setup("<div><template id=t><mark>content</mark></template></div>");
    crate::tests::run(&mut env, &mut host, r#"
        const target = document.implementation.createHTMLDocument('');
        target.adoptNode(document.getElementById('t').content);
    "#);
    let node = env.doc.element_by_id("t").unwrap();
    let markup = host.enter(&mut env, |realm| {
        let template = wrap(realm, NodeRef::main(node));
        let range = new_range(realm, 0).unwrap();
        range_select_node(realm, range.clone(), &[template]).unwrap();
        let copy = range_clone_contents(realm, range, &[]).unwrap();
        crate::serialization::html(realm, node_of(realm, &copy).unwrap(), false)
    }).unwrap();
    assert_eq!(markup, "<template id=\"t\"><mark>content</mark></template>");
}

fn range_extract_contents(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    let (doc, nodes) = range_nodes(realm, o);
    let frag = with_doc(doc, |d| {
        let f = d.create_element("#fragment", vec![]);
        for n in nodes {
            d.detach(n);
            d.append_child(f, n);
        }
        f
    });
    if doc == 0 {
        mark_dirty();
    }
    Ok(wrap(realm, NodeRef { doc, node: frag }))
}

fn range_delete_contents(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    let (doc, nodes) = range_nodes(realm, o);
    for n in nodes {
        node::remove_node(realm, NodeRef { doc, node: n });
    }
    Ok(Value::Undefined)
}

fn range_to_string(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    let d = realm.host_data::<RangeData>(o).unwrap();
    let doc = d.doc;
    let s = match (d.start, d.end) {
        (Some((sn, so)), Some((en, eo))) if sn == en => with_doc(doc, |d| match &d.node(sn).data {
            NodeData::Text(t) => {
                let units: Vec<u16> = t.encode_utf16().collect();
                String::from_utf16_lossy(&units[so.min(units.len())..eo.min(units.len()).max(so.min(units.len()))])
            }
            _ => d.children(sn).skip(so).take(eo.saturating_sub(so)).map(|c| d.text_content(c)).collect::<String>(),
        }),
        (Some((sn, _)), _) => with_doc(doc, |d| d.text_content(sn)),
        _ => String::new(),
    };
    Ok(Value::str(&s))
}

fn range_get_bounding_client_rect(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    let d = realm.host_data::<RangeData>(o).unwrap();
    let doc = d.doc;
    let start = d.start.map(|(n, _)| n);
    let r = match start {
        Some(n) => crate::element::node_rect(NodeRef { doc, node: n }),
        None => rabbithole_gfx::Rect::default(),
    };
    Ok(crate::element::dom_rect(realm, r.x, r.y, r.w, r.h))
}

fn range_get_client_rects(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let r = range_get_bounding_client_rect(realm, this, &[])?;
    Ok(realm.new_array_value(vec![r]))
}

/// `__rhNative.contextualFragment(startNode, markup)`: the fragment of
/// `Range.createContextualFragment()` for a range starting in `startNode`.
pub(crate) fn contextual_fragment_native(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else {
        return Err(realm.throw_type_error("contextualFragment: node expected"));
    };
    contextual_fragment(realm, n.doc, Some(n.node), &args[1..])
}

fn range_create_contextual_fragment(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    let d = realm.host_data::<RangeData>(o).unwrap();
    let doc = d.doc;
    let start = d.start.map(|(n, _)| n);
    contextual_fragment(realm, doc, start, args)
}

fn contextual_fragment(realm: &mut Realm, doc: u32, start: Option<NodeId>, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return Err(realm.throw_type_error("Failed to execute 'createContextualFragment' on 'Range': 1 argument required, but only 0 present."));
    }
    let html = crate::csp::trusted_string(realm, "TrustedHTML", arg(args, 0), "Range createContextualFragment")?;
    // The context: the start node if it is an element, else its parent
    // element; none (or an HTML document's <html>) parses as <body>.
    let ctx = with_doc(doc, |d| {
        let el = start.and_then(|s| if d.element(s).map(|e| !e.tag.starts_with('#')).unwrap_or(false) { Some(s) } else { d.parent(s).filter(|&p| d.element(p).map(|e| !e.tag.starts_with('#')).unwrap_or(false)) });
        match el {
            Some(e) if !(d.is_html && d.element(e).map(|x| x.tag == "html" && x.ns == rabbithole_dom::Namespace::Html).unwrap_or(false)) => e,
            _ => d.create_element("body", vec![]),
        }
    });
    let nodes = match node::try_parse_html_into(NodeRef { doc, node: ctx }, &html) {
        Ok(n) => n,
        Err(msg) => return Err(dom_exception(realm, "SyntaxError", &format!("Failed to execute 'createContextualFragment' on 'Range': The provided markup is invalid XML ({msg})."))),
    };
    let frag = with_doc(doc, |d| {
        let f = d.create_element("#fragment", vec![]);
        // XML fragments: HTML <html>, <head> and <body> are replaced by
        // their children (the HTML fragment parser never makes them).
        fn strip(d: &mut Document, n: NodeId, f: NodeId) {
            let special = !d.is_html && d.element(n).map(|e| e.ns == rabbithole_dom::Namespace::Html && matches!(e.tag.as_str(), "html" | "head" | "body")).unwrap_or(false);
            if special {
                let kids: Vec<NodeId> = d.children(n).collect();
                for k in kids {
                    d.detach(k);
                    strip(d, k, f);
                }
            } else {
                d.append_child(f, n);
            }
        }
        for n in nodes {
            strip(d, n.node, f);
        }
        // Its scripts run when inserted (not "already started").
        let scripts: Vec<NodeId> = d.descendants(f).filter(|&s| d.tag(s) == Some("script")).collect();
        for s in scripts {
            d.script_started.remove(&s);
        }
        f
    });
    let fragment = NodeRef { doc, node: frag };
    if with_doc(doc, |doc| doc.has_pending_details_toggles()) {
        crate::element::queue_pending_details_toggles(realm, doc);
    }
    crate::shadow::queue_upgrades(realm, fragment);
    crate::shadow::flush(realm);
    Ok(wrap(realm, fragment))
}

fn range_collapsed(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    let d = realm.host_data::<RangeData>(o).unwrap();
    Ok(Value::Bool(d.start == d.end))
}

fn range_start_container(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    let d = realm.host_data::<RangeData>(o).unwrap();
    let (doc, n) = (d.doc, d.start.map(|(n, _)| n));
    Ok(wrap_opt(realm, doc, n))
}

fn range_end_container(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    let d = realm.host_data::<RangeData>(o).unwrap();
    let (doc, n) = (d.doc, d.end.map(|(n, _)| n));
    Ok(wrap_opt(realm, doc, n))
}

fn range_start_offset(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    Ok(Value::Number(realm.host_data::<RangeData>(o).unwrap().start.map(|(_, o)| o).unwrap_or(0) as f64))
}

fn range_end_offset(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    Ok(Value::Number(realm.host_data::<RangeData>(o).unwrap().end.map(|(_, o)| o).unwrap_or(0) as f64))
}

fn range_noop(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Undefined)
}

fn range_insert_node(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = range_data(realm, &this)?;
    let d = realm.host_data::<RangeData>(o).unwrap();
    let doc = d.doc;
    let Some((sn, so)) = d.start else { return Ok(Value::Undefined) };
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Undefined) };
    let before = with_doc(doc, |d| d.children(sn).nth(so));
    node::insert_node(realm, NodeRef { doc, node: sn }, n, before)?;
    Ok(Value::Undefined)
}

// ------------------------------------------------------- TreeWalker/Iterator

pub(crate) struct WalkerData {
    doc: u32,
    root: NodeId,
    /// TreeWalker: currentNode. NodeIterator: the reference node.
    current: NodeId,
    what: u32,
    filter: Value,
    /// NodeIterator "pointer before reference" flag.
    before: bool,
}

impl WalkerData {
    pub(crate) fn trace(&self, visit: &mut dyn FnMut(ObjectId)) {
        if let Some(id) = self.filter.as_object() { visit(id); }
    }
}

fn walker_data(realm: &mut Realm, this: &Value) -> JsResult<ObjectId> {
    match this.v() {
        V::Object(o) if realm.host_data::<WalkerData>(o).is_some() => Ok(o),
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

pub(crate) fn new_tree_walker(realm: &mut Realm, args: &[Value], iterator: bool) -> JsResult<Value> {
    let Some(root) = node_of(realm, &arg(args, 0)) else {
        return Err(realm.throw_type_error("parameter 1 is not of type 'Node'"));
    };
    let what = match (args.get(1)).map(Value::v) {
        None | Some(V::Undefined) => 0xFFFF_FFFF,
        Some(v) => realm.to_number(v.to_value())? as u32,
    };
    let filter = arg(args, 2);
    let p = proto(if iterator { "NodeIterator" } else { "TreeWalker" });
    let o = realm.new_object_with_proto(Some(p));
    realm.set_host_data(o, Box::new(WalkerData { doc: root.doc, root: root.node, current: root.node, what, filter, before: true }), rabbithole_js::Holds::NodeAndObjects);
    let rv = wrap(realm, root);
    realm.define_property(o, "root", rv, ACC);
    realm.define_property(o, "whatToShow", Value::Number(what as f64), ACC);
    realm.define_property(o, "filter", filter_value(realm, o), ACC);
    Ok(Value::Object(o))
}

fn filter_value(realm: &Realm, o: ObjectId) -> Value {
    realm.host_data::<WalkerData>(o).map(|d| d.filter.clone()).unwrap_or(Value::Null)
}

/// FILTER_ACCEPT=1, REJECT=2, SKIP=3
fn walker_accept(realm: &mut Realm, o: ObjectId, node: NodeId) -> JsResult<u32> {
    let (doc, what, filter) = {
        let d = realm.host_data::<WalkerData>(o).unwrap();
        (d.doc, d.what, d.filter.clone())
    };
    let ty = node::node_type(NodeRef { doc, node }) as u32;
    let bit = 1u32 << (ty - 1);
    if what & bit == 0 {
        return Ok(3);
    }
    if filter.is_nullish() {
        return Ok(1);
    }
    let w = wrap(realm, NodeRef { doc, node });
    let r = if realm.is_callable(&filter) {
        realm.call(filter, Value::Undefined, &[w])?
    } else {
        let f = realm.get_str(filter.clone(), "acceptNode")?;
        if realm.is_callable(&f) {
            realm.call(f, filter, &[w])?
        } else {
            Value::Number(1.0)
        }
    };
    Ok(realm.to_number(r)? as u32)
}

/// Next node in document order within root (exclusive of ancestors above root).
fn doc_order_next(doc: &Document, root: NodeId, cur: NodeId, skip_children: bool) -> Option<NodeId> {
    if !skip_children {
        if let Some(c) = doc.first_child(cur) {
            return Some(c);
        }
    }
    let mut n = cur;
    loop {
        if n == root {
            return None;
        }
        if let Some(s) = doc.next_sibling(n) {
            return Some(s);
        }
        n = doc.parent(n)?;
    }
}

fn doc_order_prev(doc: &Document, root: NodeId, cur: NodeId) -> Option<NodeId> {
    if cur == root {
        return None;
    }
    match doc.prev_sibling(cur) {
        Some(mut s) => {
            while let Some(l) = doc.last_child(s) {
                s = l;
            }
            Some(s)
        }
        None => doc.parent(cur),
    }
}

fn walker_next_node(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = walker_data(realm, &this)?;
    let (doc, root, mut cur) = {
        let d = realm.host_data::<WalkerData>(o).unwrap();
        (d.doc, d.root, d.current)
    };
    let mut skip = false;
    loop {
        let next = with_doc(doc, |d| doc_order_next(d, root, cur, skip));
        let Some(n) = next else { return Ok(Value::Null) };
        cur = n;
        let r = walker_accept(realm, o, n)?;
        skip = r == 2;
        if r == 1 {
            realm.host_data_mut::<WalkerData>(o).unwrap().current = n;
            return Ok(wrap(realm, NodeRef { doc, node: n }));
        }
    }
}

/// NodeIterator.nextNode / previousNode (DOM §6.1 "traverse"): the
/// reference node itself is a candidate when the pointer is on the other
/// side of it, and FILTER_REJECT does not skip descendants.
fn iterator_traverse(realm: &mut Realm, this: Value, forward: bool) -> JsResult<Value> {
    let o = walker_data(realm, &this)?;
    let (doc, root, mut node, mut before) = {
        let d = realm.host_data::<WalkerData>(o).unwrap();
        (d.doc, d.root, d.current, d.before)
    };
    loop {
        if forward {
            if before {
                before = false;
            } else {
                match with_doc(doc, |d| doc_order_next(d, root, node, false)) {
                    Some(n) => node = n,
                    None => return Ok(Value::Null),
                }
            }
        } else if !before {
            before = true;
        } else {
            match with_doc(doc, |d| doc_order_prev(d, root, node)) {
                Some(n) => node = n,
                None => return Ok(Value::Null),
            }
        }
        if walker_accept(realm, o, node)? == 1 {
            let d = realm.host_data_mut::<WalkerData>(o).unwrap();
            d.current = node;
            d.before = before;
            return Ok(wrap(realm, NodeRef { doc, node }));
        }
    }
}

fn iterator_next_node(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    iterator_traverse(realm, this, true)
}

fn iterator_previous_node(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    iterator_traverse(realm, this, false)
}

fn walker_previous_node(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = walker_data(realm, &this)?;
    let (doc, root, mut cur) = {
        let d = realm.host_data::<WalkerData>(o).unwrap();
        (d.doc, d.root, d.current)
    };
    loop {
        let prev = with_doc(doc, |d| doc_order_prev(d, root, cur));
        let Some(n) = prev else { return Ok(Value::Null) };
        cur = n;
        if walker_accept(realm, o, n)? == 1 {
            realm.host_data_mut::<WalkerData>(o).unwrap().current = n;
            return Ok(wrap(realm, NodeRef { doc, node: n }));
        }
    }
}

fn walker_step_sibling(realm: &mut Realm, this: Value, forward: bool) -> JsResult<Value> {
    let o = walker_data(realm, &this)?;
    let (doc, root, mut cur) = {
        let d = realm.host_data::<WalkerData>(o).unwrap();
        (d.doc, d.root, d.current)
    };
    if cur == root {
        return Ok(Value::Null);
    }
    loop {
        let s = with_doc(doc, |d| if forward { d.next_sibling(cur) } else { d.prev_sibling(cur) });
        let Some(s) = s else { return Ok(Value::Null) };
        cur = s;
        if walker_accept(realm, o, s)? == 1 {
            realm.host_data_mut::<WalkerData>(o).unwrap().current = s;
            return Ok(wrap(realm, NodeRef { doc, node: s }));
        }
    }
}

fn walker_next_sibling(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    walker_step_sibling(realm, this, true)
}

fn walker_previous_sibling(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    walker_step_sibling(realm, this, false)
}

fn walker_parent_node(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = walker_data(realm, &this)?;
    let (doc, root, mut cur) = {
        let d = realm.host_data::<WalkerData>(o).unwrap();
        (d.doc, d.root, d.current)
    };
    loop {
        if cur == root {
            return Ok(Value::Null);
        }
        let p = with_doc(doc, |d| d.parent(cur));
        let Some(p) = p else { return Ok(Value::Null) };
        cur = p;
        if walker_accept(realm, o, p)? == 1 {
            realm.host_data_mut::<WalkerData>(o).unwrap().current = p;
            return Ok(wrap(realm, NodeRef { doc, node: p }));
        }
    }
}

fn walker_first_child(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = walker_data(realm, &this)?;
    let (doc, cur) = {
        let d = realm.host_data::<WalkerData>(o).unwrap();
        (d.doc, d.current)
    };
    let mut c = with_doc(doc, |d| d.first_child(cur));
    while let Some(n) = c {
        if walker_accept(realm, o, n)? == 1 {
            realm.host_data_mut::<WalkerData>(o).unwrap().current = n;
            return Ok(wrap(realm, NodeRef { doc, node: n }));
        }
        c = with_doc(doc, |d| d.next_sibling(n));
    }
    Ok(Value::Null)
}

fn walker_last_child(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = walker_data(realm, &this)?;
    let (doc, cur) = {
        let d = realm.host_data::<WalkerData>(o).unwrap();
        (d.doc, d.current)
    };
    let mut c = with_doc(doc, |d| d.last_child(cur));
    while let Some(n) = c {
        if walker_accept(realm, o, n)? == 1 {
            realm.host_data_mut::<WalkerData>(o).unwrap().current = n;
            return Ok(wrap(realm, NodeRef { doc, node: n }));
        }
        c = with_doc(doc, |d| d.prev_sibling(n));
    }
    Ok(Value::Null)
}

fn walker_current_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = walker_data(realm, &this)?;
    let d = realm.host_data::<WalkerData>(o).unwrap();
    let (doc, cur) = (d.doc, d.current);
    Ok(wrap(realm, NodeRef { doc, node: cur }))
}

fn walker_current_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = walker_data(realm, &this)?;
    if let Some(n) = node_of(realm, &arg(args, 0)) {
        realm.host_data_mut::<WalkerData>(o).unwrap().current = n.node;
    }
    Ok(Value::Undefined)
}

// ---------------------------------------------------------------- Selection

fn sel_to_string(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::str(""))
}

fn sel_noop(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Undefined)
}

fn sel_get_range(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    new_range(realm, 0)
}

pub(crate) fn selection_object(realm: &mut Realm) -> JsResult<Value> {
    let o = object_from(realm, vec![("anchorNode", Value::Null), ("focusNode", Value::Null), ("anchorOffset", Value::Number(0.0)), ("focusOffset", Value::Number(0.0)), ("isCollapsed", Value::Bool(true)), ("rangeCount", Value::Number(0.0)), ("type", Value::str("None"))]);
    if let V::Object(id) = o.v() {
        realm.set_class_name(id, "Selection");
        realm.define_method(id, "toString", 0, sel_to_string);
        realm.define_method(id, "getRangeAt", 1, sel_get_range);
        realm.define_method(id, "addRange", 1, sel_noop);
        realm.define_method(id, "removeAllRanges", 0, sel_noop);
        realm.define_method(id, "removeRange", 1, sel_noop);
        realm.define_method(id, "collapse", 2, sel_noop);
        realm.define_method(id, "collapseToStart", 0, sel_noop);
        realm.define_method(id, "collapseToEnd", 0, sel_noop);
        realm.define_method(id, "selectAllChildren", 1, sel_noop);
        realm.define_method(id, "extend", 2, sel_noop);
        realm.define_method(id, "setBaseAndExtent", 4, sel_noop);
        realm.define_method(id, "empty", 0, sel_noop);
        realm.define_method(id, "containsNode", 2, sel_false);
    }
    Ok(o)
}

fn sel_false(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(false))
}

// ---------------------------------------------------- AbortController/Signal

fn abort_controller_ctor(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let p = realm.proto_from_new_target(proto("AbortController"));
    let o = realm.new_object_with_proto(Some(p));
    let sig = new_abort_signal(realm);
    realm.define_property(o, "signal", Value::Object(sig), ACC);
    Ok(Value::Object(o))
}

pub(crate) fn new_abort_signal(realm: &mut Realm) -> ObjectId {
    let p = proto("AbortSignal");
    let s = realm.new_object_with_proto(Some(p));
    realm.set_class_name(s, "AbortSignal");
    set_hidden(realm, s, "__aborted", Value::Bool(false));
    set_hidden(realm, s, "__reason", Value::Undefined);
    s
}

fn signal_aborted(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let V::Object(o) = this.v() else { return Ok(Value::Bool(false)) };
    Ok(Value::Bool(get_hidden(realm, o, "__aborted").truthy()))
}

fn signal_reason(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let V::Object(o) = this.v() else { return Ok(Value::Undefined) };
    Ok(get_hidden(realm, o, "__reason"))
}

fn signal_throw_if_aborted(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let V::Object(o) = this.v() else { return Ok(Value::Undefined) };
    if get_hidden(realm, o, "__aborted").truthy() {
        return Err(get_hidden(realm, o, "__reason"));
    }
    Ok(Value::Undefined)
}

/// DOM "signal abort": the signal and its dependent signals (those of
/// `AbortSignal.any()`) are all marked aborted, with the same reason,
/// before any of their abort steps run.
pub(crate) fn abort_signal(realm: &mut Realm, sig: ObjectId, reason: Option<Value>) {
    if get_hidden(realm, sig, "__aborted").truthy() {
        return;
    }
    let reason = match reason {
        Some(r) if !r.is_undefined() => r,
        _ => dom_exception(realm, "AbortError", "signal is aborted without reason"),
    };
    set_hidden(realm, sig, "__aborted", Value::Bool(true));
    set_hidden(realm, sig, "__reason", reason.clone());
    let mut dependents = Vec::new();
    for d in signal_list(realm, sig, "__dependents").iter().filter_map(rabbithole_js::Root::object) {
        if !get_hidden(realm, d, "__aborted").truthy() {
            set_hidden(realm, d, "__aborted", Value::Bool(true));
            set_hidden(realm, d, "__reason", reason.clone());
            dependents.push(d);
        }
    }
    let _roots: Vec<rabbithole_js::Root> = dependents.iter().map(|&d| realm.root_object(d)).collect();
    run_abort_steps(realm, sig);
    for d in dependents {
        run_abort_steps(realm, d);
    }
}

/// The signals held (weakly, for dependents) in hidden list `key` of `sig`.
/// Rooted: `deref` of the next one can be a function of the page.
fn signal_list(realm: &mut Realm, sig: ObjectId, key: &str) -> Vec<rabbithole_js::Root> {
    let list = get_hidden(realm, sig, key);
    let V::Object(a) = list.v() else { return Vec::new() };
    let items: Vec<Value> = realm.obj(a).array_elements().cloned().unwrap_or_default();
    let mut out = Vec::new();
    for item in items {
        let target = if key == "__dependents" {
            // WeakRef: a dependent signal nobody holds can go.
            match realm.get_str(item.clone(), "deref").and_then(|f| realm.call(f, item, &[])) {
                Ok(v) => v,
                Err(_) => Value::Undefined,
            }
        } else {
            item
        };
        if let V::Object(o) = target.v() {
            out.push(realm.root_object(o));
        }
    }
    out
}

/// Append `value` to hidden array `key` of `sig`.
fn push_hidden(realm: &mut Realm, sig: ObjectId, key: &str, value: Value) {
    let list = get_hidden(realm, sig, key);
    let arr = match list.v() {
        V::Object(a) => a,
        _ => {
            let a = realm.new_array(Vec::new());
            set_hidden(realm, sig, key, Value::Object(a));
            a
        }
    };
    if let rabbithole_js::ObjectKind::Array { elements, length } = &mut realm.obj_mut(arr).kind {
        elements.push(value);
        *length = elements.len() as u32;
    }
}

/// The abort steps of a signal: listeners registered with it are removed
/// and `abort` fires.
fn run_abort_steps(realm: &mut Realm, sig: ObjectId) {
    // Remove listeners registered with this signal.
    let list = get_hidden(realm, sig, "__listeners");
    if let V::Object(a) = list.v() {
        let recs: Vec<Value> = realm.obj(a).array_elements().cloned().unwrap_or_default();
        for r in recs {
            let ty = realm.get_str(r.clone(), "type").ok().map(|t| realm.to_rust_string(t).unwrap_or_default()).unwrap_or_default();
            let cb = realm.get_str(r.clone(), "callback").unwrap_or(Value::Undefined);
            let capture = realm.get_str(r, "capture").map(|c| realm.to_boolean(&c)).unwrap_or(false);
            let keys: Vec<TargetKey> = state().borrow().listeners.keys().copied().collect();
            for k in keys {
                crate::events::remove_listener(realm, k, &ty, &cb, capture, None);
            }
        }
    }
    crate::events::dispatch(realm, TargetKey::Object(sig), "abort", crate::EventInit::simple(false, false), true);
}

/// Must not become `gc_safe` (see `NativeFunction::gc_safe`) before `abort_signal` roots all it holds.
fn abort_controller_abort(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let sig = realm.get_str(this, "signal")?;
    if let V::Object(s) = sig.v() {
        abort_signal(realm, s, Some(arg(args, 0)));
    }
    Ok(Value::Undefined)
}

/// Must not become `gc_safe` (see `NativeFunction::gc_safe`) before `abort_signal` roots all it holds.
fn abort_signal_abort_static(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let s = new_abort_signal(realm);
    abort_signal(realm, s, Some(arg(args, 0)));
    Ok(Value::Object(s))
}

struct AbortTimeoutOwner {
    frame: u64,
    scope: std::rc::Weak<()>,
}

impl AbortTimeoutOwner {
    fn is_active(&self) -> bool {
        crate::env::with_env(|env| env.active_frame_task_scope(self.frame))
            .is_some_and(|scope| scope.ptr_eq(&self.scope))
    }
}

/// Expose the caller's AbortSignal wrapper with a timeout bound to the
/// owning frame's current script scope. A saved function stays bound to
/// that scope even if the WindowProxy now points at a new document.
pub(crate) fn frame_abort_signal(realm: &mut Realm, frame: u64, cached: Value) -> Value {
    let Some(scope) = crate::env::with_env(|env| env.active_frame_task_scope(frame)) else {
        return cached;
    };
    if cached.as_object().and_then(|c| realm.native_data::<AbortTimeoutOwner>(c))
        .is_some_and(|owner| owner.scope.ptr_eq(&scope))
    {
        return cached;
    }
    let owner = std::rc::Rc::new(AbortTimeoutOwner { frame, scope });
    let ctor = realm.new_native_function_full("AbortSignal", 0, illegal_ctor, Some(owner.clone()), Vec::new(), true);
    realm.define_property(ctor, "prototype", Value::Object(proto("AbortSignal")), 0);
    realm.define_method(ctor, "abort", 1, abort_signal_abort_static);
    realm.define_method(ctor, "any", 1, abort_signal_any);
    let timeout = realm.new_native_function_full("timeout", 1, abort_signal_timeout_static, Some(owner), Vec::new(), false);
    realm.define_property(ctor, "timeout", Value::Object(timeout), HIDDEN);
    Value::Object(ctor)
}

fn abort_signal_timeout_static(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let s = new_abort_signal(realm);
    let ms = realm.to_number(arg(args, 0)).unwrap_or(0.0);
    let owner = native_data::<AbortTimeoutOwner>(realm);
    if owner.as_ref().is_some_and(|owner| !owner.is_active()) {
        return Ok(Value::Object(s));
    }
    let f = realm.new_native_function_full("abortTimeout", 0, abort_timeout_fire,
        owner.map(|o| o as std::rc::Rc<dyn std::any::Any>), vec![Value::Object(s)], false);
    // The engine's own timer: a page that replaced `setTimeout` must not
    // see (or delay) the signal's timeout task.
    crate::window::add_timer(realm, Value::Object(f), ms, Vec::new(), false);
    Ok(Value::Object(s))
}

/// Must not become `gc_safe` (see `NativeFunction::gc_safe`) before `abort_signal` roots all it holds.
fn abort_timeout_fire(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    if native_data::<AbortTimeoutOwner>(realm).is_some_and(|owner| !owner.is_active()) {
        return Ok(Value::Undefined);
    }
    let caps = native_captures(realm);
    if let Some(V::Object(s)) = caps.first().map(Value::v) {
        let e = dom_exception(realm, "TimeoutError", "signal timed out");
        abort_signal(realm, s, Some(e));
    }
    Ok(Value::Undefined)
}

/// `AbortSignal.any(signals)`: DOM "create a dependent abort signal".
fn abort_signal_any(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return Err(realm.throw_type_error("Failed to execute 'any' on 'AbortSignal': 1 argument required, but only 0 present."));
    }
    let items = realm.iterate_to_vec(arg(args, 0))?;
    let signal_proto = proto("AbortSignal");
    let mut signals = Vec::new();
    for v in items {
        let ok = matches!(v.v(), V::Object(o) if {
            let mut p = realm.obj(o).proto;
            let mut found = false;
            while let Some(q) = p {
                if q == signal_proto { found = true; break; }
                p = realm.obj(q).proto;
            }
            found
        });
        let V::Object(o) = v.v() else { return Err(realm.throw_type_error("Failed to execute 'any' on 'AbortSignal': Failed to convert value to 'AbortSignal'.")) };
        if !ok {
            return Err(realm.throw_type_error("Failed to execute 'any' on 'AbortSignal': Failed to convert value to 'AbortSignal'."));
        }
        signals.push(o);
    }
    dependent_abort_signal(realm, &signals).map(Value::Object)
}

pub(crate) fn dependent_abort_signal(realm: &mut Realm, signals: &[ObjectId]) -> JsResult<ObjectId> {
    let result = new_abort_signal(realm);
    let _root = realm.root_object(result);
    for &s in signals {
        if get_hidden(realm, s, "__aborted").truthy() {
            let reason = get_hidden(realm, s, "__reason");
            set_hidden(realm, result, "__aborted", Value::Bool(true));
            set_hidden(realm, result, "__reason", reason);
            return Ok(result);
        }
    }
    set_hidden(realm, result, "__dependent", Value::Bool(true));
    let weak_ctor = realm.get_str(Value::Object(realm.global()), "WeakRef")?;
    let mut sources: Vec<ObjectId> = Vec::new();
    for &s in signals {
        let from = if get_hidden(realm, s, "__dependent").truthy() { signal_list(realm, s, "__sources") } else { vec![realm.root_object(s)] };
        for src in from.iter().filter_map(rabbithole_js::Root::object) {
            if sources.contains(&src) {
                continue;
            }
            sources.push(src);
            push_hidden(realm, result, "__sources", Value::Object(src));
            let weak = if realm.is_callable(&weak_ctor) { realm.construct(weak_ctor.clone(), &[Value::Object(result)], weak_ctor.clone())? } else { Value::Undefined };
            if weak.is_object() {
                push_hidden(realm, src, "__dependents", weak);
            }
        }
    }
    Ok(result)
}

// ----------------------------------------------------------- Notification

fn notification_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let p = realm.proto_from_new_target(proto("Notification"));
    let o = realm.new_object_with_proto(Some(p));
    let title = arg_str_opt(realm, args, 0)?.unwrap_or_default();
    realm.define_property(o, "title", Value::str(&title), ACC);
    realm.define_method(o, "close", 0, sel_noop);
    Ok(Value::Object(o))
}

fn notification_request_permission(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let (p, resolve, _) = realm.new_promise();
    realm.call(Value::Object(resolve), Value::Undefined, &[Value::str("denied")])?;
    Ok(Value::Object(p))
}

// ------------------------------------------------------------ form data set

pub(crate) enum FormEntry {
    Native(crate::FormSubmissionValue),
    Custom(NodeId),
}

pub(crate) fn custom_form_control(doc: &Document, node: NodeId) -> bool {
    doc.defined_custom.contains(&node) && doc.element(node).is_some_and(|el| el.tag.contains('-'))
}

pub(crate) fn form_entry_controls(doc: &Document, form: NodeId, include_custom: bool) -> impl Iterator<Item = NodeId> + '_ {
    doc.form_controls_with(form, move |node| include_custom && custom_form_control(doc, node))
        .filter(move |&node| !doc.form_control_disabled(node)
            && doc.ancestor_or_self(node, |p| doc.is_element(p, "datalist")).is_none())
}

/// Entry list for FormData and scripted submission, in tree order. Custom
/// control values are read from their JS wrappers after the DOM borrow ends.
pub(crate) fn forms_data_set(doc: &Document, form: NodeId, submitter: Option<NodeId>, encoding: &str, include_custom: bool) -> Vec<(String, FormEntry)> {
    use crate::FormSubmissionValue::{File, Text};
    use FormEntry::Native;
    let mut fields = Vec::new();
    for n in form_entry_controls(doc, form, include_custom) {
        let Some(el) = doc.element(n) else { continue };
        let name = el.attr("name").unwrap_or("").to_string();
        if include_custom && custom_form_control(doc, n) {
            fields.push((name, FormEntry::Custom(n)));
            continue;
        }
        if Some(n) == submitter && doc.is_image_submit_button(n) {
            let prefix = if name.is_empty() { String::new() } else { format!("{name}.") };
            let (x, y) = doc.image_submit_coordinates(n);
            fields.push((format!("{prefix}x"), Native(Text(x.to_string()))));
            fields.push((format!("{prefix}y"), Native(Text(y.to_string()))));
            continue;
        }
        if name.is_empty() {
            continue;
        }
        if Some(n) == submitter {
            fields.push((name, Native(Text(el.attr("value").unwrap_or("").to_string()))));
            continue;
        }
        match el.tag.as_str() {
            "input" => {
                let ty = el.attr("type").map(|t| t.to_ascii_lowercase()).unwrap_or_else(|| "text".into());
                match ty.as_str() {
                    "checkbox" | "radio" => {
                        if doc.is_checked(n) {
                            fields.push((name, Native(Text(el.attr("value").unwrap_or("on").to_string()))));
                        }
                    }
                    "submit" | "button" | "reset" | "image" => {}
                    "file" => fields.push((name, Native(File { filename: String::new(), mime: "application/octet-stream".into(), bytes: Vec::new() }))),
                    "hidden" if name.eq_ignore_ascii_case("_charset_") => fields.push((name, Native(Text(encoding.into())))),
                    _ => fields.push((name, Native(Text(doc.control_value(n).unwrap_or("").to_string())))),
                }
            }
            "textarea" => fields.push((name, Native(Text(doc.control_value(n).map(str::to_owned).unwrap_or_else(|| doc.text_content(n)))))),
            "select" => {
                for o in doc.select_options(n) {
                    if doc.is_option_selected(o) && !doc.option_disabled(o) {
                        fields.push((name.clone(), Native(Text(doc.option_value(o)))));
                    }
                }
            }

            _ => {}
        }
    }
    fields
}

// ------------------------------------------------------------------ install

pub(crate) fn install(realm: &mut Realm) {
    let de = define_class(realm, "DOMException", None, dom_exception_ctor);
    let error_proto = realm.intrinsics.error_proto;
    realm.obj_mut(de).set_proto(Some(error_proto));
    realm.define_method(de, "toString", 0, dom_exception_to_string);
    for (k, v) in [("INDEX_SIZE_ERR", 1.0), ("HIERARCHY_REQUEST_ERR", 3.0), ("NOT_FOUND_ERR", 8.0), ("NOT_SUPPORTED_ERR", 9.0), ("INVALID_STATE_ERR", 11.0), ("SYNTAX_ERR", 12.0), ("ABORT_ERR", 20.0)] {
        // WebIDL constants: read-only, enumerable, non-configurable.
        realm.define_property(de, k, Value::Number(v), rabbithole_js::ENUMERABLE);
    }
    let dp = define_class(realm, "DOMParser", None, dom_parser_ctor);
    realm.define_method(dp, "parseFromString", 2, dom_parser_parse);
    let xs = define_class(realm, "XMLSerializer", None, xml_serializer_ctor);
    realm.define_method(xs, "serializeToString", 1, xml_serializer_serialize);

    let range = define_class(realm, "Range", None, range_ctor);
    realm.define_method(range, "setStart", 2, range_set_start);
    realm.define_method(range, "setEnd", 2, range_set_end);
    realm.define_method(range, "setStartBefore", 1, range_set_start);
    realm.define_method(range, "setStartAfter", 1, range_set_start);
    realm.define_method(range, "setEndBefore", 1, range_set_end);
    realm.define_method(range, "setEndAfter", 1, range_set_end);
    realm.define_method(range, "selectNode", 1, range_select_node);
    realm.define_method(range, "selectNodeContents", 1, range_select_node_contents);
    realm.define_method(range, "cloneContents", 0, range_clone_contents);
    realm.define_method(range, "extractContents", 0, range_extract_contents);
    realm.define_method(range, "deleteContents", 0, range_delete_contents);
    realm.define_method(range, "insertNode", 1, range_insert_node);
    realm.define_method(range, "collapse", 1, range_noop);
    realm.define_method(range, "detach", 0, range_noop);
    realm.define_method(range, "cloneRange", 0, range_ctor);
    realm.define_method(range, "toString", 0, range_to_string);
    realm.define_method(range, "getBoundingClientRect", 0, range_get_bounding_client_rect);
    realm.define_method(range, "getClientRects", 0, range_get_client_rects);
    realm.define_method(range, "createContextualFragment", 1, range_create_contextual_fragment);
    realm.define_accessor(range, "collapsed", Some(range_collapsed), None, ACC);
    realm.define_accessor(range, "startContainer", Some(range_start_container), None, ACC);
    realm.define_accessor(range, "endContainer", Some(range_end_container), None, ACC);
    realm.define_accessor(range, "commonAncestorContainer", Some(range_start_container), None, ACC);
    realm.define_accessor(range, "startOffset", Some(range_start_offset), None, ACC);
    realm.define_accessor(range, "endOffset", Some(range_end_offset), None, ACC);

    for name in ["TreeWalker", "NodeIterator"] {
        let w = define_class(realm, name, None, illegal_ctor);
        if name == "TreeWalker" {
            realm.define_method(w, "nextNode", 0, walker_next_node);
            realm.define_method(w, "previousNode", 0, walker_previous_node);
        } else {
            realm.define_method(w, "nextNode", 0, iterator_next_node);
            realm.define_method(w, "previousNode", 0, iterator_previous_node);
        }
        if name == "TreeWalker" {
            realm.define_method(w, "nextSibling", 0, walker_next_sibling);
            realm.define_method(w, "previousSibling", 0, walker_previous_sibling);
            realm.define_method(w, "parentNode", 0, walker_parent_node);
            realm.define_method(w, "firstChild", 0, walker_first_child);
            realm.define_method(w, "lastChild", 0, walker_last_child);
            realm.define_accessor(w, "currentNode", Some(walker_current_get), Some(walker_current_set), ACC);
        } else {
            realm.define_method(w, "detach", 0, range_noop);
        }
    }
    let nf = realm.new_object();
    // The NodeFilter callback interface object and its constants.
    for (k, v) in [("FILTER_ACCEPT", 1.0), ("FILTER_REJECT", 2.0), ("FILTER_SKIP", 3.0), ("SHOW_ALL", 4294967295.0), ("SHOW_ELEMENT", 1.0), ("SHOW_ATTRIBUTE", 2.0),
        ("SHOW_TEXT", 4.0), ("SHOW_CDATA_SECTION", 8.0), ("SHOW_ENTITY_REFERENCE", 16.0), ("SHOW_ENTITY", 32.0), ("SHOW_PROCESSING_INSTRUCTION", 64.0),
        ("SHOW_COMMENT", 128.0), ("SHOW_DOCUMENT", 256.0), ("SHOW_DOCUMENT_TYPE", 512.0), ("SHOW_DOCUMENT_FRAGMENT", 1024.0), ("SHOW_NOTATION", 2048.0)] {
        realm.define_property(nf, k, Value::Number(v), ENUMERABLE);
    }
    realm.define_global("NodeFilter", Value::Object(nf));
    define_class(realm, "Selection", None, illegal_ctor);

    let ac = define_class(realm, "AbortController", None, abort_controller_ctor);
    realm.define_method(ac, "abort", 1, abort_controller_abort);
    let asig = define_class(realm, "AbortSignal", Some("EventTarget"), illegal_ctor);
    realm.define_accessor(asig, "aborted", Some(signal_aborted), None, ACC);
    realm.define_accessor(asig, "reason", Some(signal_reason), None, ACC);
    realm.define_method(asig, "throwIfAborted", 0, signal_throw_if_aborted);
    crate::events::install_handler_props(realm, asig, &["abort"]);
    let asig_ctor = realm.obj(asig).props.get(&PropertyKey::str("constructor")).map(|p| p.value.clone());
    if let Some(V::Object(c)) = asig_ctor.as_ref().map(Value::v) {
        realm.define_method(c, "abort", 1, abort_signal_abort_static);
        realm.define_method(c, "timeout", 1, abort_signal_timeout_static);
        realm.define_method(c, "any", 1, abort_signal_any);
    }


    let notif = define_class(realm, "Notification", Some("EventTarget"), notification_ctor);
    let notif_ctor = realm.obj(notif).props.get(&PropertyKey::str("constructor")).map(|p| p.value.clone());
    if let Some(V::Object(c)) = notif_ctor.as_ref().map(Value::v) {
        realm.define_property(c, "permission", Value::str("denied"), ACC);
        realm.define_method(c, "requestPermission", 0, notification_request_permission);
    }
    let _ = ALL;
}
