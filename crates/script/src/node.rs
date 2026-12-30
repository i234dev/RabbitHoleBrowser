//! `Node`, `CharacterData`/`Text`/`Comment`, `DocumentFragment`, the
//! ParentNode/ChildNode mixins, selectors, and the shared mutation helpers.

use crate::agent::node_read;
use crate::env::with_env;
use rabbithole_js::V;
use crate::host::*;
use rabbithole_css::{selector::{SelectorMatcher, SelectorParser}, Selector, Tokenizer};
use rabbithole_dom::{CustomElementRegistry, Document, Namespace, NodeData, NodeId};
use rabbithole_js::{JsResult, JsStr, ObjectId, Realm, Value, ENUMERABLE, HIDDEN};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub const ELEMENT_NODE: f64 = 1.0;
pub const TEXT_NODE: f64 = 3.0;
pub const CDATA_SECTION_NODE: f64 = 4.0;
pub const PROCESSING_INSTRUCTION_NODE: f64 = 7.0;
pub const COMMENT_NODE: f64 = 8.0;
pub const DOCUMENT_NODE: f64 = 9.0;
pub const DOCUMENT_TYPE_NODE: f64 = 10.0;
pub const DOCUMENT_FRAGMENT_NODE: f64 = 11.0;

// ------------------------------------------------------------------ helpers

pub(crate) fn node_type(n: NodeRef) -> f64 {
    with_doc(n.doc, |doc| match &doc.node(n.node).data {
        NodeData::Document => DOCUMENT_NODE,
        NodeData::Element(e) if e.tag == "#fragment" || e.tag == "#shadow-root" => DOCUMENT_FRAGMENT_NODE,
        NodeData::Element(_) => ELEMENT_NODE,
        NodeData::Text(_) if doc.is_cdata(n.node) => CDATA_SECTION_NODE,
        NodeData::Text(_) => TEXT_NODE,
        NodeData::Comment(_) if doc.pi_target(n.node).is_some() => PROCESSING_INSTRUCTION_NODE,
        NodeData::Comment(_) => COMMENT_NODE,
        NodeData::Doctype(_) => DOCUMENT_TYPE_NODE,
    })
}

pub(crate) fn node_name(n: NodeRef) -> String {
    with_doc(n.doc, |doc| match &doc.node(n.node).data {
        NodeData::Document => "#document".into(),
        NodeData::Element(e) if e.tag == "#fragment" || e.tag == "#shadow-root" => "#document-fragment".into(),
        NodeData::Element(e) => {
            // The qualified name, upper-cased for HTML elements in an HTML
            // document.
            let qualified = match &e.prefix {
                Some(p) => format!("{p}:{}", e.tag),
                None => e.tag.clone(),
            };
            let html = e.ns == rabbithole_dom::Namespace::Html && doc.is_html;
            if html {
                qualified.to_ascii_uppercase()
            } else {
                qualified
            }
        }
        NodeData::Text(_) if doc.is_cdata(n.node) => "#cdata-section".into(),
        NodeData::Text(_) => "#text".into(),
        NodeData::Comment(_) => match doc.pi_target(n.node) {
            Some(t) => t.to_string(),
            None => "#comment".into(),
        },
        NodeData::Doctype(d) => d.name.clone(),
    })
}

/// Children as refs.
pub(crate) fn children_of(n: NodeRef) -> Vec<NodeRef> {
    with_doc(n.doc, |doc| doc.children(n.node).map(|c| NodeRef { doc: n.doc, node: c }).collect())
}

pub(crate) fn element_children_of(n: NodeRef) -> Vec<NodeRef> {
    with_doc(n.doc, |doc| doc.child_elements(n.node).map(|c| NodeRef { doc: n.doc, node: c }).collect())
}

/// Build a NodeList (array with the NodeList prototype).
pub(crate) fn node_list(realm: &mut Realm, nodes: Vec<NodeRef>) -> Value {
    let values: Vec<Value> = nodes.into_iter().map(|n| wrap(realm, n)).collect();
    node_list_from_values(realm, values)
}

fn node_list_from_values(realm: &mut Realm, values: Vec<Value>) -> Value {
    let arr = realm.new_array(values);
    let p = proto("NodeList");
    realm.obj_mut(arr).set_proto(Some(p));
    Value::Object(arr)
}

/// What a live HTMLCollection recomputes itself from.
pub(crate) enum CollectionQuery {
    /// "list of elements with class names" (all of them, in any order).
    ClassNames(Vec<String>),
    /// "list of elements with qualified name".
    TagName(String),
    /// "list of elements with namespace and local name".
    TagNameNs(Option<String>, String),
    /// `Element.children`.
    Children,
    /// `document.forms`, `.links` and the like.
    Document(DocumentList),
    /// `document.getElementsByName()`: a NodeList, without named properties.
    Name(String),
}

/// The collections a document keeps, each always the same object.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum DocumentList {
    Forms,
    Images,
    Links,
    Anchors,
    Scripts,
    Embeds,
}

impl DocumentList {
    fn holds(self, doc: &Document, n: NodeId) -> bool {
        let Some(el) = doc.element(n) else { return false };
        match self {
            DocumentList::Forms => el.tag == "form",
            DocumentList::Images => el.tag == "img",
            DocumentList::Links => matches!(el.tag.as_str(), "a" | "area") && el.attr("href").is_some(),
            DocumentList::Anchors => el.tag == "a" && el.attr("name").is_some(),
            DocumentList::Scripts => el.tag == "script",
            DocumentList::Embeds => el.tag == "embed",
        }
    }
}

/// A live collection: the query, its root and the DOM state it was last
/// evaluated at.
struct LiveCollection {
    root: NodeRef,
    query: CollectionQuery,
    /// (document epoch, parser snapshot cursor) of the last evaluation.
    stamp: Cell<(u64, Option<NodeId>)>,
    /// Named own properties (id / name values) currently defined.
    names: RefCell<Vec<String>>,
}

/// Host data of an HTMLCollection object, and of a live NodeList.
struct HtmlCollectionState {
    len: Cell<usize>,
    live: Option<LiveCollection>,
}

/// `length` of NodeList / HTMLCollection. Array-backed lists and the
/// ordinary objects used by native HTMLCollection share this accessor.
fn collection_length(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(object) = this.as_object() else {
        return Err(realm.throw_type_error("Illegal invocation"));
    };
    if let rabbithole_js::ObjectKind::Array { length, .. } = realm.obj(object).kind {
        return Ok(Value::Number(length as f64));
    }
    refresh_collection(realm, object);
    if let Some(state) = realm.host_data::<HtmlCollectionState>(object) {
        return Ok(Value::Number(state.len.get() as f64));
    }
    Err(realm.throw_type_error("Illegal invocation"))
}

fn collection_nodes(live: &LiveCollection) -> Vec<NodeRef> {
    let root = live.root;
    match &live.query {
        CollectionQuery::Children => {
            let mut kids = element_children_of(root);
            if let Some(position) = parser_snapshot_position(root.doc) {
                kids.retain(|child| parser_node_is_visible(Some(position), child.node));
            }
            kids
        }
        CollectionQuery::Document(list) => {
            let position = parser_snapshot_position(root.doc);
            with_doc(root.doc, |doc| {
                doc.descendants(Document::ROOT)
                    .filter(|&n| parser_node_is_visible(position, n) && list.holds(doc, n))
                    .map(|n| NodeRef { doc: root.doc, node: n })
                    .collect()
            })
        }
        CollectionQuery::Name(name) => with_doc(root.doc, |doc| {
            // HTML elements only; through the attribute index when it can tell.
            let named = |doc: &Document, n: NodeId| doc.element(n).is_some_and(|e| e.ns == Namespace::Html && e.attr("name") == Some(name.as_str()));
            let nodes: Vec<NodeId> = match doc.attr_candidates("name", name).map(<[NodeId]>::to_vec) {
                Some(mut nodes) => {
                    nodes.retain(|&n| named(doc, n));
                    doc.retain_descendants_in_order(Document::ROOT, &mut nodes);
                    nodes
                }
                None => doc.descendants(Document::ROOT).filter(|&n| named(doc, n)).collect(),
            };
            nodes.into_iter().map(|n| NodeRef { doc: root.doc, node: n }).collect::<Vec<_>>()
        }),
        CollectionQuery::ClassNames(classes) => with_doc(root.doc, |doc| {
            // Document-wide lookups of a rare class go through the class index.
            if root.node == Document::ROOT && !classes.is_empty() {
                if let Some(c) = doc.class_candidates(&classes[0]) {
                    let mut c = c.to_vec();
                    c.retain(|&d| doc.element(d).map(|e| classes.iter().all(|k| e.has_class(k))).unwrap_or(false));
                    doc.retain_descendants_in_order(Document::ROOT, &mut c);
                    return c.into_iter().map(|d| NodeRef { doc: root.doc, node: d }).collect();
                }
            }
            doc.descendants(root.node)
                .skip(1)
                .filter(|&d| doc.element(d).map(|e| !classes.is_empty() && classes.iter().all(|c| e.has_class(c))).unwrap_or(false))
                .map(|d| NodeRef { doc: root.doc, node: d })
                .collect::<Vec<_>>()
        }),
        CollectionQuery::TagName(name) => {
            // DOM "list of elements with qualified name": in an HTML document,
            // HTML elements match the lower-cased name and other elements the
            // name as given.
            let lower = name.to_ascii_lowercase();
            with_doc(root.doc, |doc| {
                let html_doc = doc.is_html;
                doc.descendants(root.node)
                    .skip(1)
                    .filter(|&d| {
                        let Some(e) = doc.element(d) else { return false };
                        if e.tag.starts_with('#') {
                            return false;
                        }
                        if name == "*" {
                            return true;
                        }
                        let matches = |q: &str| match &e.prefix {
                            Some(p) => q.len() == p.len() + 1 + e.tag.len() && q.starts_with(p.as_str()) && q.as_bytes()[p.len()] == b':' && q.ends_with(e.tag.as_str()),
                            None => q == e.tag,
                        };
                        if html_doc && e.ns == rabbithole_dom::Namespace::Html {
                            matches(&lower)
                        } else {
                            matches(name)
                        }
                    })
                    .map(|d| NodeRef { doc: root.doc, node: d })
                    .collect::<Vec<_>>()
            })
        }
        CollectionQuery::TagNameNs(ns, local) => with_doc(root.doc, |doc| {
            doc.descendants(root.node)
                .skip(1)
                .filter(|&d| {
                    let Some(e) = doc.element(d) else { return false };
                    if e.tag.starts_with('#') {
                        return false;
                    }
                    let ns_ok = ns.as_deref() == Some("*") || e.ns.uri() == ns.as_deref();
                    ns_ok && (local == "*" || e.tag == *local)
                })
                .map(|d| NodeRef { doc: root.doc, node: d })
                .collect::<Vec<_>>()
        }),
    }
}

fn collection_stamp(live: &LiveCollection) -> (u64, Option<NodeId>) {
    let epoch = with_doc(live.root.doc, |doc| doc.epoch());
    // Only these hide nodes the parser has not yet reached.
    let cursor = match live.query {
        CollectionQuery::Children | CollectionQuery::Document(_) => parser_snapshot_position(live.root.doc).map(|(cursor, _)| cursor),
        _ => None,
    };
    (epoch, cursor)
}

/// Write `nodes` into `collection` as indexed and named own properties,
/// replacing the `old_len` indices and `old_names` of the previous state.
/// `by_name`: also as named properties (HTMLCollection, not NodeList).
fn fill_collection(realm: &mut Realm, collection: ObjectId, nodes: &[NodeRef], old_len: usize, old_names: &[String], by_name: bool) -> Vec<String> {
    for name in old_names {
        let _ = realm.delete_property(collection, &rabbithole_js::PropertyKey::str(name));
    }
    for index in nodes.len()..old_len {
        let _ = realm.delete_property(collection, &rabbithole_js::PropertyKey::index(index as u32));
    }
    let mut named = Vec::new();
    // Named access by id / name.
    for (index, n) in nodes.iter().enumerate() {
        let v = wrap(realm, *n);
        let key = rabbithole_js::PropertyKey::index(index as u32);
        realm.define_property(collection, key, v.clone(), rabbithole_js::ALL);
        if !by_name {
            continue;
        }
        let names = with_doc(n.doc, |doc| {
            let mut out = Vec::new();
            if let Some(id) = doc.attr(n.node, "id") {
                out.push(id.to_string());
            }
            if let Some(name) = doc.attr(n.node, "name") {
                out.push(name.to_string());
            }
            out
        });
        for name in names {
            if !name.is_empty() && name != "length" && name.parse::<u32>().is_err()
                && !realm.obj(collection).props.contains(&rabbithole_js::PropertyKey::str(&name)) {
                realm.define_property(collection, name.as_str(), v.clone(), HIDDEN);
                named.push(name);
            }
        }
    }
    named
}

/// Bring a live collection up to date with the DOM. A no-op for static
/// collections, and for live ones whose document did not change since the
/// last evaluation (one epoch comparison).
///
/// Indexed and named own properties are plain data properties rewritten
/// here, so `collection[i]` / `collection.name` read without going through
/// `length`, `item()`, `namedItem()` or iteration see the state of the last
/// refresh; the DOM operations that need the current list refresh first.
pub(crate) fn refresh_collection(realm: &mut Realm, collection: ObjectId) {
    let Some(state) = realm.host_data::<HtmlCollectionState>(collection) else { return };
    let Some(live) = &state.live else { return };
    let stamp = collection_stamp(live);
    if live.stamp.get() == stamp {
        return;
    }
    let nodes = collection_nodes(live);
    let by_name = !matches!(live.query, CollectionQuery::Name(_));
    let old_len = state.len.get();
    let old_names = live.names.replace(Vec::new());
    let named = fill_collection(realm, collection, &nodes, old_len, &old_names, by_name);
    let state = realm.host_data::<HtmlCollectionState>(collection).expect("collection state");
    let live = state.live.as_ref().expect("live collection");
    state.len.set(nodes.len());
    live.stamp.set(stamp);
    *live.names.borrow_mut() = named;
}

pub(crate) fn html_collection(realm: &mut Realm, nodes: Vec<NodeRef>) -> Value {
    new_collection(realm, &nodes, None)
}

/// A live HTMLCollection over `query` evaluated from `root`.
pub(crate) fn live_html_collection(realm: &mut Realm, root: NodeRef, query: CollectionQuery) -> Value {
    let live = LiveCollection { root, query, stamp: Cell::new((0, None)), names: RefCell::new(Vec::new()) };
    let nodes = collection_nodes(&live);
    live.stamp.set(collection_stamp(&live));
    new_collection(realm, &nodes, Some(live))
}

fn new_collection(realm: &mut Realm, nodes: &[NodeRef], live: Option<LiveCollection>) -> Value {
    let is_node_list = matches!(live.as_ref().map(|l| &l.query), Some(CollectionQuery::Name(_)));
    let p = proto(if is_node_list { "NodeList" } else { "HTMLCollection" });
    // An HTMLCollection is a platform object with a prototype accessor,
    // so its length is not subject to Array's non-configurable own slot.
    let collection = realm.new_object_with_proto(Some(p));
    realm.set_host_data(collection, Box::new(HtmlCollectionState { len: Cell::new(nodes.len()), live }), rabbithole_js::Holds::Node);
    let named = fill_collection(realm, collection, nodes, 0, &[], !is_node_list);
    if let Some(live) = realm.host_data::<HtmlCollectionState>(collection).and_then(|s| s.live.as_ref()) {
        *live.names.borrow_mut() = named;
    }
    Value::Object(collection)
}

/// Parse a selector list (SyntaxError DOMException on failure).
pub(crate) fn parse_selectors(realm: &mut Realm, src: JsStr) -> JsResult<Rc<Vec<Selector>>> {
    const MAX_SELECTOR_UNITS: usize = 256;
    const MAX_CACHED_SELECTORS: usize = 64;
    let host = (src.len() <= MAX_SELECTOR_UNITS).then(state);
    if let Some(host) = &host {
        if let Some(list) = host.borrow().parsed_selectors.get(&src) {
            return Ok(Rc::clone(list));
        }
    }

    let text = src.to_rust_string();
    let toks = Tokenizer::tokenize(&text);
    let mut p = SelectorParser::new(&toks);
    let Some(list) = p.parse_list_strict().filter(|list| !list.is_empty()) else {
        return Err(crate::misc::dom_exception(realm, "SyntaxError", &format!("'{text}' is not a valid selector")));
    };
    let list = Rc::new(list);
    if let Some(host) = host {
        let mut host = host.borrow_mut();
        let cache = &mut host.parsed_selectors;
        if cache.len() == MAX_CACHED_SELECTORS {
            cache.clear();
        }
        cache.insert(src, Rc::clone(&list));
    }
    Ok(list)
}

/// `querySelectorAll` over the descendants of `root` (exclusive).
pub(crate) fn query_all(realm: &mut Realm, root: NodeRef, selectors: JsStr, first_only: bool) -> JsResult<Vec<NodeRef>> {
    let list = parse_selectors(realm, selectors)?;
    Ok(with_selector_scope(root, |doc, state| {
        if let Some(found) = indexed_query(doc, root.node, &list, first_only, state) {
            return found.into_iter().map(|node| NodeRef { doc: root.doc, node }).collect();
        }
        let matcher = SelectorMatcher::new(doc, state);
        let mut out = Vec::new();
        for n in doc.descendants(root.node).skip(1) {
            if doc.element(n).is_none() {
                continue;
            }
            if list.iter().any(|s| s.pseudo_element.is_none() && matcher.matches(s, n)) {
                out.push(NodeRef { doc: root.doc, node: n });
                if first_only {
                    break;
                }
            }
        }
        out
    }))
}

/// `querySelector(All)` through the document's lookup indexes, when every
/// selector's subject has an id, an `[attr=value]` or a class to look up
/// and few elements are candidates; `None`: scan the tree instead.
fn indexed_query(doc: &mut Document, root: NodeId, list: &[Selector], first_only: bool, state: &rabbithole_css::MatchState) -> Option<Vec<NodeId>> {
    use rabbithole_css::selector::AttrOp;
    // A scan of a small subtree beats checking many candidates.
    let max = if root == Document::ROOT { 256 } else { 16 };
    let mut found: Vec<NodeId> = Vec::new();
    for s in list {
        if s.pseudo_element.is_some() {
            continue; // matches nothing
        }
        let c = s.compounds.last()?;
        let candidates = if let Some(id) = &c.id {
            doc.attr_candidates("id", id)?
        } else if let Some(a) = c.attrs.iter().find(|a| a.op == AttrOp::Equals && !a.case_insensitive && !a.html_case_insensitive) {
            doc.attr_candidates(&a.name, &a.value)?
        } else if let Some(class) = c.classes.first() {
            doc.class_candidates(class)?
        } else {
            return None;
        };
        if found.len() + candidates.len() > max {
            return None;
        }
        found.extend_from_slice(candidates);
    }
    let doc: &Document = doc;
    doc.retain_descendants_in_order(root, &mut found);
    let matcher = SelectorMatcher::new(doc, state);
    let mut out = Vec::new();
    for n in found {
        if list.iter().any(|s| s.pseudo_element.is_none() && matcher.matches(s, n)) {
            out.push(n);
            if first_only {
                break;
            }
        }
    }
    Some(out)
}

/// Match state whose `:scope` is `root` when it is an element (`:scope`
/// in `el.querySelectorAll(':scope > div')` is `el`); for a document or a
/// fragment it stays the root element.
pub(crate) fn with_selector_scope<R>(root: NodeRef, f: impl FnOnce(&mut Document, &rabbithole_css::MatchState) -> R) -> R {
    let mut state = if root.doc == 0 {
        with_env(|env| env.selector_state(None))
    } else if let Some(frame) = frame_id_of(root.doc) {
        with_env(|env| env.selector_state(Some(frame)))
    } else {
        Default::default()
    };
    with_doc(root.doc, |doc| {
        state.scope = doc.element(root.node).filter(|e| e.tag != "#fragment" && e.tag != "#shadow-root").map(|_| root.node);
        f(doc, &state)
    })
}

pub(crate) fn element_matches(realm: &mut Realm, n: NodeRef, selectors: JsStr) -> JsResult<bool> {
    let list = parse_selectors(realm, selectors)?;
    Ok(with_selector_scope(n, |doc, state| {
        let matcher = SelectorMatcher::new(doc, state);
        doc.element(n.node).is_some() && list.iter().any(|s| s.pseudo_element.is_none() && matcher.matches(s, n.node))
    }))
}

// ---------------------------------------------------------------- mutation

fn is_connected(n: NodeRef) -> bool {
    (n.doc == 0 || frame_id_of(n.doc).is_some()) && with_doc(n.doc, |doc| doc.is_connected(n.node))
}

/// Adopt `child` into `target_doc` (DOM "adopt"): it is removed from its
/// parent and, when the documents differ, its subtree moves to the arena of
/// the target document. Existing wrappers (and their listeners) follow the
/// moved nodes, so script references stay valid.
pub(crate) fn adopt(realm: &mut Realm, child: NodeRef, target_doc: u32) -> NodeRef {
    adopt_with_removal(realm, child, target_doc, false)
}

fn adopt_with_removal(realm: &mut Realm, child: NodeRef, target_doc: u32, already_removed_from_connected_tree: bool) -> NodeRef {
    if child.doc == target_doc {
        return child;
    }
    // Repointing the last wrapper must leave the source document alive
    // through the remaining adoption steps.
    let _source_frame = FrameDocument::lookup(child.doc);
    let removed_from_connected_tree = crate::agent::multi_realm(realm)
        && frame_id_of(child.doc).is_some()
        && (already_removed_from_connected_tree
            || with_doc(child.doc, |d| d.parent(child.node).is_some_and(|parent| d.is_connected(parent))));
    remove_node(realm, child);
    let auxiliary = if target_doc == 0 { AuxiliaryDocument::lookup(child.doc) } else { None };
    let adopted = auxiliary.and_then(|source| {
        // A DOMParser or template arena is independent of the browsing
        // document. Borrow both once and copy directly into the destination.
        source.try_write(|source| with_doc(0, |target| target.adopt_detached_from(source, child.node)))
    }).unwrap_or_else(|| {
        let snapshot = with_doc(child.doc, |doc| doc.snapshot_adoption(child.node));
        with_doc(target_doc, |doc| doc.receive_adoption(snapshot))
    });
    finish_adoption(realm, child, target_doc, adopted, removed_from_connected_tree)
}

pub(crate) fn finish_adoption(realm: &mut Realm, child: NodeRef, target_doc: u32, adopted: rabbithole_dom::AdoptedTree, removed_from_connected_tree: bool) -> NodeRef {
    let source_has_global = crate::shadow::document_registry_binding(realm, child.doc) == rabbithole_dom::CustomElementRegistry::Global;
    let destination_registry = crate::shadow::document_registry_binding(realm, target_doc);
    let scopes = with_doc(target_doc, |doc| {
        if source_has_global && destination_registry == rabbithole_dom::CustomElementRegistry::Global
            && !doc.has_custom_element_registry_associations() {
            return std::collections::HashSet::new();
        }
        let nodes: Vec<_> = adopted.nodes.iter().map(|&(_, new)| new).collect();
        doc.retarget_custom_element_registries(&nodes, source_has_global, destination_registry);
        nodes.into_iter().filter_map(|node| match doc.custom_element_registry(node) {
            rabbithole_dom::CustomElementRegistry::Scoped(id) => Some(id),
            _ => None,
        }).collect::<std::collections::HashSet<_>>()
    });
    for id in scopes {
        crate::shadow::retain_registry_in_document(realm, target_doc, rabbithole_dom::CustomElementRegistry::Scoped(id));
    }
    let copied = adopted.root;
    let moves: Vec<_> = adopted.nodes.into_iter().map(|(old, new)| (
        NodeRef { doc: child.doc, node: old },
        NodeRef { doc: target_doc, node: new },
    )).collect();
    crate::live::adopt_live_points(&moves);
    repoint_wrappers(realm, &moves, removed_from_connected_tree);
    if let Some(host) = &adopted.host {
        let adopted = NodeRef { doc: target_doc, node: copied };
        let fragment = with_doc(target_doc, |doc| doc.stable_node(copied));
        crate::templates::retain_adopted_contents(realm, host, fragment, adopted);
    }
    crate::shadow::repoint_manual_slots(&moves);
    if !adopted.sheet_roots.is_empty() {
        crate::cssom::clear_adopted_style_sheets(realm, adopted.sheet_roots.into_iter().map(|node| NodeRef { doc: target_doc, node }));
    }
    // The old arena keeps the unused node slots, but only the new fragment
    // retains the adopted children.
    if is_fragment(child) {
        with_doc(child.doc, |d| d.clear_children(child.node));
    }
    {
        let st = state();
        let mut st = st.borrow_mut();
        for (from, to) in &moves {
            if st.ce_upgraded.remove(from) {
                st.ce_upgraded.insert(*to);
                if let Some(definition) = st.shadow.instances.remove(from) {
                    st.shadow.instances.insert(*to, definition);
                }
            }
            if st.ce_failed.remove(from) {
                st.ce_failed.insert(*to);
            }
        }
    }
    // adoptedCallback runs before the insertion's connectedCallback.
    crate::shadow::queue_adopted(&moves);
    for (node, contents) in adopted.templates {
        crate::templates::adopt_contents(realm, NodeRef { doc: target_doc, node }, contents);
    }
    NodeRef { doc: target_doc, node: copied }
}

/// Make the wrappers, listeners and inline handlers of nodes that moved to
/// another document's arena refer to their new identity.
fn repoint_wrappers(realm: &mut Realm, moves: &[(NodeRef, NodeRef)], removed_from_connected_tree: bool) {
    let shared = crate::agent::multi_realm(realm);
    let st = state();
    let mut st = st.borrow_mut();
    // (All the moves leave one document for another.) Building a list from
    // parsed documents in one task adopts thousands of nodes while thousands
    // of records wait: only look through them when they can hold one.
    let documents = moves.first().map(|(from, to)| (from.doc, to.doc));
    if let Some((_, to)) = documents.filter(|(from, _)| !st.observers.is_empty() && (st.recorded_docs.contains(from) || st.observers.iter().any(|reg| reg.target.doc == *from))) {
        st.recorded_docs.insert(to);
        let identities: HashMap<_, _> = moves.iter().copied().collect();
        let remap = |n: &mut NodeRef| { if let Some(&new) = identities.get(n) { *n = new; } };
        for reg in &mut st.observers {
            remap(&mut reg.target);
            for (from, to) in moves {
                if reg.transient_targets.remove(from) { reg.transient_targets.insert(*to); }
            }
        }
        for rec in st.mutation_records.values_mut().flatten() {
            remap(&mut rec.target);
            rec.added.iter_mut().chain(&mut rec.removed).for_each(&remap);
            rec.previous_sibling.iter_mut().chain(&mut rec.next_sibling).for_each(&remap);
        }
    }
    if shared {
        drop(st);
        crate::agent::repoint_shared(realm, moves, removed_from_connected_tree);
        return;
    }
    let mut moved_roots = Vec::new();
    for &(from, to) in moves {
        st.render.node_adopted(from);
        let move_roots = is_bridged_doc(from.doc) || is_bridged_doc(to.doc);
        let mut moved_handlers = Vec::new();
        let wrapper = st.wrappers.remove(&from);
        st.child_lists.remove(&from);
        if let Some(obj) = wrapper {
            let target = host_obj(realm, &Value::Object(obj)).unwrap_or(obj);
            if let Some(h) = realm.host_data_mut::<crate::host::HeldNode>(target) {
                h.move_to(to, h.serial);
            }
            if !move_roots {
                crate::element::repoint_token_lists(realm, obj, from, to);
            }
            st.wrappers.insert(to, obj);
        }
        if let Some(l) = st.listeners.remove(&TargetKey::Node(from)) {
            if move_roots {
                moved_handlers.extend(l.iter().filter(|l| l.callback.is_object()).map(|l| l.callback.clone()));
            }
            for listener in &l {
                if let Some(((_, ty), count)) = st.listener_counts.remove_entry(&(TargetKey::Node(from), listener.ty.clone())) {
                    st.listener_counts.insert((TargetKey::Node(to), ty), count);
                }
            }
            st.listeners.insert(TargetKey::Node(to), l);
        }
        let handlers: Vec<(NodeRef, String)> = st.inline_handlers.keys().filter(|(k, _)| *k == from).cloned().collect();
        for key in handlers {
            if let Some(h) = st.inline_handlers.remove(&key) {
                if move_roots && h.is_object() {
                    moved_handlers.push(h.clone());
                }
                st.inline_handlers.insert((to, key.1), h);
            }
        }
        if move_roots {
            moved_roots.push((from, to, wrapper, moved_handlers));
        }
    }
    drop(st);
    for (from, to, wrapper, handlers) in moved_roots {
        move_frame_roots(realm, from, to, wrapper, &handlers);
        if let Some(wrapper) = wrapper {
            crate::element::repoint_token_lists(realm, wrapper, from, to);
        }
    }
}

/// What kind of node `n` is, for the pre-insertion checks.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Document,
    Doctype,
    Fragment,
    Element,
    Text,
    Other,
}

fn kind_of(doc: &Document, id: NodeId) -> Kind {
    match &doc.node(id).data {
        NodeData::Document => Kind::Document,
        NodeData::Doctype(_) => Kind::Doctype,
        NodeData::Element(e) if e.tag == "#fragment" || e.tag == "#shadow-root" => Kind::Fragment,
        NodeData::Element(_) => Kind::Element,
        NodeData::Text(_) => Kind::Text,
        NodeData::Comment(_) => Kind::Other,
    }
}

/// The first steps of "ensure pre-insertion validity": `parent` can have
/// children and `node` is not an inclusive ancestor of it. Returns the
/// parent's kind.
fn insert_pre_checks(realm: &mut Realm, parent: NodeRef, node: NodeRef) -> JsResult<Kind> {
    let parent_kind = with_doc(parent.doc, |doc| kind_of(doc, parent.node));
    if !matches!(parent_kind, Kind::Document | Kind::Fragment | Kind::Element) {
        return Err(crate::misc::dom_exception(realm, "HierarchyRequestError", "This node type does not support this method."));
    }
    if crate::templates::contains_for_insertion(realm, node, parent) {
        return Err(crate::misc::dom_exception(realm, "HierarchyRequestError", "The new child element contains the parent."));
    }
    Ok(parent_kind)
}

/// A reference child of another document: never a child of `parent`
/// (NotFoundError, after the checks that come first).
fn foreign_child_error(realm: &mut Realm, parent: NodeRef, node: NodeRef, replacing: bool) -> JsResult<()> {
    insert_pre_checks(realm, parent, node)?;
    Err(crate::misc::dom_exception(realm, "NotFoundError", if replacing { "The node to be replaced is not a child of this node." } else { "The node before which the new node is to be inserted is not a child of this node." }))
}

/// DOM "ensure pre-insertion validity" (and the matching checks of
/// "replace" when `replacing`): `child` is the reference child (insert) or
/// the child being replaced.
pub(crate) fn ensure_insert_validity(realm: &mut Realm, parent: NodeRef, node: NodeRef, child: Option<NodeId>, replacing: bool) -> JsResult<()> {
    insert_validity(realm, parent, node, child, replacing, false)
}

/// "Ensure pre-replace-all validity": as pre-insertion validity, with
/// the parent's current children ignored (they are all replaced).
pub(crate) fn ensure_replace_all_validity(realm: &mut Realm, parent: NodeRef, node: NodeRef) -> JsResult<()> {
    insert_validity(realm, parent, node, None, false, true)
}

fn insert_validity(realm: &mut Realm, parent: NodeRef, node: NodeRef, child: Option<NodeId>, replacing: bool, replace_all: bool) -> JsResult<()> {
    let parent_kind = insert_pre_checks(realm, parent, node)?;
    if let Some(c) = child {
        if with_doc(parent.doc, |doc| doc.parent(c)) != Some(parent.node) {
            return Err(crate::misc::dom_exception(realm, "NotFoundError", if replacing { "The node to be replaced is not a child of this node." } else { "The node before which the new node is to be inserted is not a child of this node." }));
        }
    }
    let (node_kind, frag_elements, frag_text) = with_doc(node.doc, |doc| {
        let k = kind_of(doc, node.node);
        let (mut elements, mut text) = (0, false);
        if k == Kind::Fragment {
            for c in doc.children(node.node) {
                match kind_of(doc, c) {
                    Kind::Element => elements += 1,
                    Kind::Text => text = true,
                    _ => {}
                }
            }
        }
        (k, elements, text)
    });
    let err = |realm: &mut Realm, msg: &str| Err(crate::misc::dom_exception(realm, "HierarchyRequestError", msg));
    match node_kind {
        Kind::Document => return err(realm, "Nodes of type '#document' may not be inserted inside nodes."),
        Kind::Text if parent_kind == Kind::Document => return err(realm, "Nodes of type '#text' may not be inserted inside nodes of type '#document'."),
        Kind::Doctype if parent_kind != Kind::Document => return err(realm, "Nodes of type 'DocumentType' may only be inserted inside a Document."),
        _ => {}
    }
    if parent_kind != Kind::Document {
        return Ok(());
    }
    let bad = with_doc(parent.doc, |doc| {
        let kids: Vec<NodeId> = if replace_all { Vec::new() } else { doc.children(parent.node).collect() };
        let others = |k: Kind| kids.iter().any(|&c| kind_of(doc, c) == k && (!replacing || Some(c) != child));
        let pos = child.and_then(|c| kids.iter().position(|&k| k == c));
        let doctype_after = pos.map(|i| kids[i + 1..].iter().any(|&c| kind_of(doc, c) == Kind::Doctype) || (!replacing && kind_of(doc, kids[i]) == Kind::Doctype)).unwrap_or(false);
        let element_before = pos.map(|i| kids[..i].iter().any(|&c| kind_of(doc, c) == Kind::Element)).unwrap_or(false);
        match node_kind {
            Kind::Fragment => frag_elements > 1 || frag_text || (frag_elements == 1 && (others(Kind::Element) || doctype_after)),
            Kind::Element => others(Kind::Element) || doctype_after,
            Kind::Doctype => others(Kind::Doctype) || element_before || (child.is_none() && others(Kind::Element)),
            _ => false,
        }
    });
    if bad {
        return err(realm, "Only one element and one doctype are allowed as children of a Document, in that order.");
    }
    Ok(())
}

impl ObserverReg {
    fn covers(&self, st: &HostState, node: NodeRef) -> bool {
        if self.target == node { return true; }
        if !self.subtree || (self.target.doc != node.doc && self.transient_targets.is_empty()) {
            return false;
        }
        with_doc_in_state(st, node.doc, |doc| {
            if self.target.doc == node.doc && doc.is_ancestor(self.target.node, node.node) { return true; }
            // (There can be thousands of these: a list built again and again
            // in one task.)
            !self.transient_targets.is_empty() && std::iter::successors(Some(node.node), |&n| doc.parent(n))
                .any(|n| self.transient_targets.contains(&NodeRef { doc: node.doc, node: n }))
        })
    }
}

impl HostState {
    fn notify_observer(&mut self, realm: &mut Realm, observer: ObjectId) {
        if !self.pending_observers.iter().any(|r| r.object() == Some(observer)) { self.pending_observers.push(realm.root_object(observer)); }
        self.schedule_mutation_job(realm);
    }

    pub(crate) fn schedule_mutation_job(&mut self, realm: &mut Realm) {
        if !self.mutation_job_queued {
            let root_array = self.root_array;
            let job = *self.mutation_job.get_or_insert_with(|| {
                let f = realm.new_native_function("", 0, crate::observers::notify_mutations);
                // The job keeps its observers rooted and the records as Rust values (node ids and strings)
                // until they are turned into the arguments of the callback: the collector may run in the callbacks.
                realm.set_gc_safe(f);
                add_root(realm, root_array, &Value::Object(f));
                f
            });
            let job = Value::Object(job);
            realm.heap.shade_value(&job);
            realm.enqueue_callback(job, Value::Undefined, Vec::new());
            self.mutation_job_queued = true;
        }
    }

    fn queue_record(&mut self, realm: &mut Realm, observer: ObjectId, record: MutationRecord) {
        self.notify_observer(realm, observer);
        let siblings = record.previous_sibling.iter().chain(&record.next_sibling);
        self.recorded_docs.extend(std::iter::once(&record.target).chain(&record.added).chain(&record.removed).chain(siblings).map(|n| n.doc));
        self.mutation_records.entry(observer).or_default().push(record);
    }
}

/// Record a childList mutation for observers watching `parent`. The
/// siblings of an insertion are read from the tree; removals report none
/// (see [`record_child_list_at`]).
pub(crate) fn record_child_list(realm: &mut Realm, parent: NodeRef, added: Vec<NodeRef>, removed: Vec<NodeRef>) {
    record_child_list_at(realm, parent, added, removed, None)
}

/// The previous and next siblings of `node` (for a removal record, read
/// before the removal), when observers are registered.
pub(crate) fn siblings_for_record(node: NodeRef) -> Option<(Option<NodeId>, Option<NodeId>)> {
    if state().borrow().observers.is_empty() {
        return None;
    }
    Some(with_doc(node.doc, |doc| (doc.prev_sibling(node.node), doc.next_sibling(node.node))))
}

/// [`record_child_list`] with the record's previous / next siblings.
pub(crate) fn record_child_list_at(realm: &mut Realm, parent: NodeRef, added: Vec<NodeRef>, removed: Vec<NodeRef>, siblings: Option<(Option<NodeId>, Option<NodeId>)>) {
    record_child_list_change(realm, parent, added, removed, siblings, ChildListChange::Ordinary);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildListChange {
    Ordinary,
    Move,
    ClonedReplacement,
}

/// A replace-all operation whose new children were just cloned.
pub(crate) fn record_cloned_replacement(realm: &mut Realm, parent: NodeRef, added: Vec<NodeRef>, removed: Vec<NodeRef>) {
    record_child_list_change(realm, parent, added, removed, Some((None, None)), ChildListChange::ClonedReplacement);
}

fn record_child_list_change(realm: &mut Realm, parent: NodeRef, added: Vec<NodeRef>, removed: Vec<NodeRef>, siblings: Option<(Option<NodeId>, Option<NodeId>)>, change: ChildListChange) {
    if change != ChildListChange::Move && !removed.is_empty() {
        let owner_frame = frame_id_of(parent.doc);
        if parent.doc == 0 || owner_frame.is_some() {
            with_env(|env| env.retire_detached_frames(owner_frame));
        }
    }
    if crate::shadow::on_child_list(realm, parent, &added, &removed, change) {
        crate::shadow::schedule_microtask_work(realm);
    }
    crate::media::note_child_list(parent, &added, &removed);
    // HTML script "children changed steps": a connected script that has not
    // started (it was inserted without a source and empty) is prepared
    // when it gets children.
    // (Only scripts that were connected empty: the parser fills its own
    // scripts before preparing them.)
    if parent.doc == 0 && !added.is_empty() && change != ChildListChange::Move && state().borrow_mut().unprepared_scripts.remove(&parent.node)
        && with_doc(0, |doc| doc.is_connected(parent.node) && !doc.script_started.contains(&parent.node))
    {
        // (Its text came from inserted nodes, not a Trusted Types sink.)
        CHILDREN_PREPARED.with(|c| c.set(Some(parent.node)));
        run_script_element(realm, parent);
        CHILDREN_PREPARED.with(|c| c.set(None));
    }
    let st = state();
    if parent.doc == 0 && change != ChildListChange::Move && !removed.is_empty() {
        let focused = document_focused_node(0);
        if focused.is_some_and(|node| with_doc(0, |doc| !doc.is_connected(node))) {
            // A removed focus target does not regain focus when reinserted.
            st.borrow_mut().focused = None;
            with_env(|env| env.focus_node(None));
        }
    }
    let mut st = st.borrow_mut();
    if st.observers.is_empty() || (added.is_empty() && removed.is_empty()) {
        return;
    }
    let mut hits: Vec<ObjectId> = Vec::new();
    for index in 0..st.observers.len() {
        let reg = &st.observers[index];
        if !(reg.child_list || reg.subtree && !removed.is_empty()) || !reg.covers(&st, parent) {
            continue;
        }
        let observer = reg.observer;
        if reg.child_list && !hits.contains(&observer) { hits.push(observer); }
        if reg.subtree && !removed.is_empty() {
            let transient = &mut st.observers[index].transient_targets;
            transient.extend(&removed);
            st.recorded_docs.extend(removed.iter().map(|n| n.doc));
            st.notify_observer(realm, observer);
        }
    }
    if hits.is_empty() {
        return;
    }
    let (previous, next) = match siblings {
        Some(s) => s,
        // The nodes are in place. A transient observer can follow them
        // into an auxiliary document while its host state is borrowed.
        None if removed.is_empty() => with_doc_in_state(&st, parent.doc, |doc| {
            (doc.prev_sibling(added[0].node), added.last().and_then(|l| doc.next_sibling(l.node)))
        }),
        None => (None, None),
    };
    let previous_sibling = previous.map(|node| NodeRef { doc: parent.doc, node });
    let next_sibling = next.map(|node| NodeRef { doc: parent.doc, node });
    for observer in hits {
        st.queue_record(realm, observer, MutationRecord {
            ty: "childList",
            target: parent,
            added: added.clone(),
            removed: removed.clone(),
            attribute_name: None,
            old_value: None,
            previous_sibling,
            next_sibling,
        });
    }
}

pub(crate) fn record_attribute(realm: &mut Realm, target: NodeRef, name: &str, old: Option<String>) {
    let st = state();
    let mut st = st.borrow_mut();
    if st.observers.is_empty() {
        return;
    }
    let mut hits: Vec<(ObjectId, bool)> = Vec::new();
    for reg in &st.observers {
        if !reg.attributes {
            continue;
        }
        if let Some(filter) = &reg.attribute_filter {
            if !filter.iter().any(|f| f == name) {
                continue;
            }
        }
        let ok = reg.covers(&st, target);
        if ok {
            if let Some((_, old)) = hits.iter_mut().find(|(o, _)| *o == reg.observer) {
                *old |= reg.attribute_old_value;
            } else {
                hits.push((reg.observer, reg.attribute_old_value));
            }
        }
    }
    for (observer, want_old) in hits {
        st.queue_record(realm, observer, MutationRecord {
            ty: "attributes",
            target,
            added: Vec::new(),
            removed: Vec::new(),
            attribute_name: Some(name.to_string()),
            old_value: if want_old { old.clone() } else { None },
            previous_sibling: None,
            next_sibling: None,
        });
    }
}

pub(crate) fn record_character_data(realm: &mut Realm, target: NodeRef, old: Option<String>) {
    let st = state();
    let mut st = st.borrow_mut();
    if st.observers.is_empty() {
        return;
    }
    let mut hits: Vec<ObjectId> = Vec::new();
    for reg in &st.observers {
        if !reg.character_data {
            continue;
        }
        let ok = reg.covers(&st, target);
        if ok && !hits.contains(&reg.observer) {
            hits.push(reg.observer);
        }
    }
    for observer in hits {
        st.queue_record(realm, observer, MutationRecord { ty: "characterData", target, added: Vec::new(), removed: Vec::new(), attribute_name: None, old_value: old.clone(), previous_sibling: None, next_sibling: None });
    }
}

/// Insert `child` (or a fragment's children) into `parent` before `before`.
pub(crate) fn insert_node(realm: &mut Realm, parent: NodeRef, child: NodeRef, before: Option<NodeId>) -> JsResult<()> {
    insert_node_checked(realm, parent, child, before, Insertion::PreInsert)
}

enum Insertion {
    PreInsert,
    Replace,
    ReplaceAll(Vec<NodeRef>),
}

fn insert_node_checked(realm: &mut Realm, parent: NodeRef, child: NodeRef, before: Option<NodeId>, insertion: Insertion) -> JsResult<()> {
    let mut insertion = Some(insertion);
    crate::agent::around_foreign_native(realm, &mut |realm| {
        insert_node_in_frame(realm, parent, child, before, insertion.take().expect("one DOM insertion"))
    })
}

fn insert_node_in_frame(realm: &mut Realm, parent: NodeRef, child: NodeRef, before: Option<NodeId>, insertion: Insertion) -> JsResult<()> {
    if matches!(insertion, Insertion::PreInsert) {
        ensure_insert_validity(realm, parent, child, before, false)?;
    }
    let (fragment, shadow_root) = with_doc(child.doc, |doc| match doc.tag(child.node) {
        Some("#fragment") => (true, false),
        Some("#shadow-root") => (true, true),
        _ => (false, false),
    });
    let inserted: Vec<NodeRef> = if fragment {
        // A shadow root stays with its host. Only its children move.
        let child = if !shadow_root && matches!(insertion, Insertion::Replace) {
            adopt(realm, child, parent.doc)
        } else {
            child
        };
        let mut kids = children_of(child);
        let removed_from_connected_tree = shadow_root && child.doc != parent.doc && is_connected(child);
        with_doc(child.doc, |doc| {
            for k in &kids {
                doc.detach(k.node);
            }
        });
        if !kids.is_empty() && (shadow_root || !state().borrow().observers.is_empty()) {
            // The source mutation precedes adoption so its node identities
            // follow the children into the destination document.
            record_child_list(realm, child, Vec::new(), kids.clone());
            if shadow_root && child.doc == 0 && parent.doc != 0 {
                mark_dirty();
            }
        }
        if child.doc != parent.doc {
            for k in &mut kids {
                *k = adopt_with_removal(realm, *k, parent.doc, removed_from_connected_tree);
            }
        }
        with_doc(parent.doc, |doc| {
            for k in &kids {
                doc.insert_before(parent.node, k.node, before);
            }
        });
        kids
    } else {
        let child = adopt(realm, child, parent.doc);
        let old_parent = with_doc(parent.doc, |doc| doc.parent(child.node));
        let old_siblings = old_parent.and_then(|_| siblings_for_record(child));
        with_doc(parent.doc, |doc| doc.insert_before(parent.node, child.node, before));
        if let Some(op) = old_parent {
            record_child_list_at(realm, NodeRef { doc: parent.doc, node: op }, Vec::new(), vec![child], old_siblings);
        }
        vec![child]
    };
    if let Insertion::ReplaceAll(removed) = insertion {
        record_child_list_at(realm, parent, inserted.clone(), removed, Some((None, None)));
    } else {
        record_child_list(realm, parent, inserted.clone(), Vec::new());
    }
    if with_doc(parent.doc, |doc| doc.has_pending_details_toggles()) {
        crate::element::queue_pending_details_toggles(realm, parent.doc);
    }
    if parent.doc == 0 {
        mark_dirty();
        if is_connected(parent) {
            after_insert_connected(realm, &inserted)?;
        }
    } else if let Some(frame) = frame_id_of(parent.doc).filter(|_| is_connected(parent)) {
        // Scripts inserted into a same-origin frame's document run there.
        let scripts: Vec<NodeId> = with_doc(parent.doc, |doc| {
            inserted.iter().flat_map(|n| doc.shadow_including_descendants(n.node)).filter(|&d| doc.is_element(d, "script")).collect()
        });
        if !scripts.is_empty() {
            if let Some(crate::FrameReply::Error(m)) = crate::frames::call_frame(frame, crate::FrameCall::RunScripts { nodes: scripts }) {
                crate::host::log("error", &format!("Uncaught {m}"));
            }
        }
    }
    crate::shadow::flush(realm);
    Ok(())
}

/// Run newly connected scripts and custom-element reactions.
fn after_insert_connected(realm: &mut Realm, inserted: &[NodeRef]) -> JsResult<()> {
    // Post-connection steps in tree order: scripts run and frames are set
    // up one after the other, so a script sees the frames inserted before
    // it (not those after it) with a content window.
    enum Step { Script(NodeId), Frame(NodeId), Canvas(NodeId) }
    let mut steps = Vec::new();
    let canvases;
    {
        let st = state();
        let st = st.borrow();
        // (Registered by canvas.js: without it this realm drew no canvas.)
        canvases = st.protos.contains_key("__canvas_inserted") || crate::agent::multi_realm(realm);
        with_env(|env| {
            let doc = env.doc();
            for n in inserted {
                for d in doc.shadow_including_descendants(n.node) {
                    if doc.is_element(d, "script") && !st.ran_scripts.contains(&d) {
                        steps.push(Step::Script(d));
                    } else if matches!(doc.tag(d), Some("iframe" | "frame")) {
                        steps.push(Step::Frame(d));
                    } else if canvases && doc.tag(d) == Some("canvas") {
                        steps.push(Step::Canvas(d));
                    }
                }
            }
        });
    }
    let has_scripts = steps.iter().any(|s| matches!(s, Step::Script(_)));
    if has_scripts {
        let st = state();
        let mut st = st.borrow_mut();
        for s in &steps {
            if let Step::Frame(f) = s {
                st.frames_pending_setup.push(*f);
            }
        }
    }
    // Custom element reactions (queued by record_child_list) run first:
    // upgrades and connectedCallback in tree order.
    crate::shadow::drain_ce_reactions(realm);
    for s in steps {
        match s {
            Step::Frame(f) => {
                if has_scripts {
                    state().borrow_mut().frames_pending_setup.retain(|&p| p != f);
                }
                connect_initial_blank_frame(realm, f);
            }
            Step::Script(sc) => run_script_element(realm, NodeRef::main(sc)),
            // What was drawn while it was detached is shown from now on.
            Step::Canvas(c) => crate::canvas2d::canvas_inserted(realm, NodeRef::main(c))?,
        }
    }
    Ok(())
}

/// A newly connected frame without a source fires its initial about:blank
/// load during insertion. Check its current attributes because earlier
/// insertion steps can have navigated or removed it.
fn connect_initial_blank_frame(realm: &mut Realm, frame: NodeId) {
    let blank = with_doc(0, |doc| {
        frame < doc.node_count() && doc.element(frame).is_some_and(|element| {
            element.ns == Namespace::Html && matches!(element.tag.as_str(), "iframe" | "frame")
                && element.attr("src").is_none()
                && (element.tag != "iframe" || element.attr("srcdoc").is_none())
        })
    });
    let target = NodeRef::main(frame);
    if blank && with_env(|env| env.ensure_frame(frame)).is_some()
        && is_connected(target) && with_env(|env| env.take_initial_frame_load(frame))
    {
        crate::events::dispatch(realm, TargetKey::Node(target), "load", crate::EventInit::simple(false, false), true);
    }
}

/// Is `ty` a JavaScript MIME type essence (HTML "JavaScript MIME type")?
pub fn is_js_mime(ty: &str) -> bool {
    matches!(
        ty,
        "text/javascript" | "application/javascript" | "text/ecmascript" | "application/ecmascript" | "text/jscript" | "application/x-ecmascript" | "application/x-javascript"
            | "text/javascript1.0" | "text/javascript1.1" | "text/javascript1.2" | "text/javascript1.3" | "text/javascript1.4" | "text/javascript1.5"
            | "text/livescript" | "text/x-ecmascript" | "text/x-javascript"
    )
}

/// The kind of script a `<script>` element's `type` / `language`
/// attributes select (HTML "prepare the script element", steps 7-10).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScriptBlockType {
    Classic,
    Module,
    ImportMap,
    /// Any other type: the element is a data block and does not run.
    Data,
}

/// Determine the script block's type from the raw `type` and `language`
/// attribute values.
pub fn script_block_type(ty: Option<&str>, lang: Option<&str>) -> ScriptBlockType {
    // Like browsers, "module" and "importmap" must match the attribute's
    // value exactly (ignoring case): `type="module "` is a data block.
    if let Some(t) = ty {
        if t.eq_ignore_ascii_case("module") {
            return ScriptBlockType::Module;
        }
        if t.eq_ignore_ascii_case("importmap") {
            return ScriptBlockType::ImportMap;
        }
    }
    let owned;
    let ty: &str = match (ty, lang) {
        (Some(""), _) | (None, Some("")) | (None, None) => return ScriptBlockType::Classic,
        // The type attribute's value with ASCII whitespace stripped; the
        // language attribute's value is used as is.
        (Some(t), _) => t.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')),
        (None, Some(l)) => {
            owned = format!("text/{l}");
            &owned
        }
    };
    if ty.bytes().any(|b| b.is_ascii_uppercase()) {
        let lower = ty.to_ascii_lowercase();
        return script_block_type_lower(&lower);
    }
    script_block_type_lower(ty)
}

fn script_block_type_lower(ty: &str) -> ScriptBlockType {
    if is_js_mime(ty) {
        ScriptBlockType::Classic
    } else {
        ScriptBlockType::Data
    }
}

/// The parser and subsequent DOM insertions must choose the same source.
/// An SVG href takes precedence over its legacy xlink:href even if empty.
pub fn script_reference(element: &rabbithole_dom::ElementData) -> Option<&str> {
    match element.ns {
        Namespace::Svg => element.attr("href").or_else(|| element.attr("xlink:href")),
        Namespace::Html => element.attr("src"),
        _ => None,
    }
}

/// A script element's `src` (HTML) or `href` (SVG) attribute was set: a
/// connected script that has not started yet is prepared now.
pub(crate) fn script_reference_changed(realm: &mut Realm, n: NodeRef, name: &str) {
    if n.doc != 0 {
        return;
    }
    let ready = with_doc(0, |doc| {
        let Some(e) = doc.element(n.node) else { return false };
        let named = match e.ns {
            Namespace::Svg => name == "href" || name == "xlink:href",
            Namespace::Html => name == "src",
            _ => false,
        };
        named && e.tag == "script" && doc.is_connected(n.node) && !doc.script_started.contains(&n.node)
    });
    if ready && !state().borrow().ran_scripts.contains(&n.node) {
        run_script_element(realm, n);
    }
}

/// Execute a `<script>` element (inline or external) now.
pub(crate) fn run_script_element(realm: &mut Realm, n: NodeRef) {
    run_script_element_with(realm, n, false)
}

/// [`run_script_element`] for a parser-blocking script of a
/// script-created parser: an external script is fetched synchronously
/// and runs before parsing goes on.
pub(crate) fn run_script_element_sync(realm: &mut Realm, n: NodeRef) {
    run_script_element_with(realm, n, true)
}

rabbithole_tls::thread_local! {
    /// The script being prepared by its children changed steps.
    static CHILDREN_PREPARED: std::cell::Cell<Option<NodeId>> = const { std::cell::Cell::new(None) };
}

/// [`run_script_element`] for an async script of a script-created parser:
/// still parser-inserted for Content Security Policy (`'strict-dynamic'`
/// trusts only nonced scripts the parser inserts).
pub(crate) fn run_script_element_parser_async(realm: &mut Realm, n: NodeRef) {
    PARSER_INSERTED.with(|f| f.set(true));
    run_script_element_with(realm, n, false);
    PARSER_INSERTED.with(|f| f.set(false));
}

rabbithole_tls::thread_local! {
    static PARSER_INSERTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn run_script_element_with(realm: &mut Realm, n: NodeRef, sync: bool) {
    if n.doc != 0 {
        return;
    }
    let parser_inserted = sync || PARSER_INSERTED.with(|f| f.get());
    // HTML "prepare the script element": an element without a source
    // reference and without text is not started (setting its reference
    // later prepares it again).
    let unprepared = with_doc(0, |doc| {
        let svg = doc.element(n.node).is_some_and(|e| e.ns == Namespace::Svg);
        let reference = doc.element(n.node).and_then(script_reference).is_some();
        let text = if svg { doc.child_text_content(n.node) } else { doc.text_content(n.node) };
        !reference && text.is_empty()
    });
    if unprepared {
        if with_doc(0, |doc| doc.is_connected(n.node)) {
            state().borrow_mut().unprepared_scripts.insert(n.node);
        }
        return;
    }
    {
        let st = state();
        let mut st = st.borrow_mut();
        if !st.ran_scripts.insert(n.node) {
            return;
        }
    }
    // "Already started" (fragment-parsed, from a document without
    // scripting, or a clone of a script that ran).
    if !with_doc(0, |doc| doc.script_started.insert(n.node)) {
        return;
    }
    let (ty, src, inline, nomodule, check_svg_text, script_encoding) = with_doc(0, |doc| {
        let ty = script_block_type(doc.attr(n.node, "type"), doc.attr(n.node, "language"));
        let svg = doc.element(n.node).is_some_and(|e| e.ns == Namespace::Svg);
        let src = doc.element(n.node).and_then(script_reference);
        let src = src.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let inline = if svg { doc.child_text_content(n.node) } else { doc.text_content(n.node) };
        let check_svg_text = svg && !inline.is_empty() && !doc.matches_parsed_svg_script_text(n.node, &inline);
        let script_encoding = if !svg && ty == ScriptBlockType::Classic && src.is_some() {
            doc.attr(n.node, "charset").and_then(rabbithole_net::script_encoding)
        } else {
            None
        };
        (ty, src, inline, doc.attr(n.node, "nomodule").is_some(), check_svg_text, script_encoding)
    });
    // Text inserted as nodes into a script prepared by its children changed
    // steps passes the Trusted Types check like SVG script text.
    let check_svg_text = check_svg_text || (!inline.is_empty() && CHILDREN_PREPARED.with(|c| c.get()) == Some(n.node));
    let is_module = ty == ScriptBlockType::Module;
    if !(is_module || ty == ScriptBlockType::Classic) || (nomodule && !is_module) {
        return;
    }
    let external = src.is_some();
    let mut muted = false;
    // A src attribute that is the empty string: an error event (queued).
    if !external && with_doc(0, |doc| doc.attr(n.node, "src").is_some() && doc.element(n.node).is_some_and(|e| e.ns != Namespace::Svg)) {
        state().borrow_mut().pending_script_events.push((n, "error"));
        schedule_script_events(realm);
        return;
    }
    let (source, url) = match src {
        Some(s) => {
            let Some(url) = resolve_url(&s) else {
                state().borrow_mut().pending_script_events.push((n, "error"));
                schedule_script_events(realm);
                return;
            };
            if crate::csp::blocks_script_element(realm, n, &url, parser_inserted, None) {
                state().borrow_mut().pending_script_events.push((n, "error"));
                schedule_script_events(realm);
                return;
            }
            let (referer, document_policy) = with_env(|env| (env.document_url(), env.referrer_policy()));
            let referer = crate::window::referrer_source(referer);
            let attribute = with_doc(0, |doc| doc.attr(n.node, "referrerpolicy").and_then(rabbithole_net::ReferrerPolicy::parse));
            if let Some(p) = attribute {
                state().borrow_mut().script_referrer_policies.insert(url.to_string(), p);
            }
            let policy = attribute.unwrap_or(document_policy);
            let (redirect_check, guard) = script_redirect_check(n, parser_inserted);
            let integrity = script_integrity(n);
            // Object URLs are local, but still need the element's CSP,
            // integrity and module MIME checks before evaluating an entry.
            let resp = if url.scheme == "blob" {
                crate::fetch::blob_url_response(&url.to_string()).ok_or_else(|| "Unknown blob URL".to_string())
            } else {
                let blocking = with_doc(0, |doc| {
                    let implicit = parser_inserted && !is_module && doc.attr(n.node, "async").is_none() && doc.attr(n.node, "defer").is_none();
                    crate::element_render_blocking(doc, n.node, implicit)
                });
                let req = rabbithole_net::Request::get(url.clone()).with_dest(rabbithole_net::Destination::Script)
                    .with_render_blocking(blocking).with_script_encoding(script_encoding).with_referer(referer).with_referrer_policy(policy).with_redirect_check(redirect_check);
                let cors = with_doc(0, |doc| doc.attr(n.node, "crossorigin").map(|v| v.eq_ignore_ascii_case("use-credentials"))).or(is_module.then_some(false));
                let req = match cors {
                    Some(use_credentials) => {
                        if is_module && use_credentials {
                            state().borrow_mut().modules.include_credentials.insert(url.to_string());
                        }
                        let mut req = req;
                        req.cors_from(use_credentials);
                        req
                    }
                    None => req,
                };
                // Like browsers, download injected scripts without blocking the
                // inserting script; they run when the download completes.
                if let Some(rx) = if sync { None } else { with_env(|env| env.fetch_background(req.clone())) } {
                    let ordered = runs_in_order(n);
                    state().borrow_mut().pending_script_fetches.push(PendingScriptFetch {
                        node: n, url: url.to_string(), is_module, script_encoding, rx, guard, integrity, ordered, result: None, entry: None, waited: 0, external: true,
                    });
                    return;
                }
                with_env(|env| env.fetch(req))
            };
            let redirect_blocked = report_redirects(realm, n, &url, parser_inserted, guard.as_ref());
            match resp {
                _ if redirect_blocked == Some(true) => {
                    state().borrow_mut().pending_script_events.push((n, "error"));
                    schedule_script_events(realm);
                    return;
                }
                Ok(r) if redirect_blocked.is_none() && r.status < 400 && r.url.without_fragment() != url.without_fragment() && crate::csp::blocks_script_element(realm, n, &r.url, parser_inserted, Some(&url)) => {
                    state().borrow_mut().pending_script_events.push((n, "error"));
                    schedule_script_events(realm);
                    return;
                }
                Ok(r) if r.status < 400 && !integrity_ok(integrity.as_ref(), &r) => {
                    state().borrow_mut().pending_script_events.push((n, "error"));
                    schedule_script_events(realm);
                    return;
                }
                Ok(r) if r.status < 400 && !is_module => {
                    muted = r.opaque;
                    (rabbithole_net::decode_script(&r.body, r.charset.as_deref(), script_encoding), url.to_string())
                }
                Ok(r) if r.status < 400 && crate::modules::module_script_text(&r).is_some() => {
                    (crate::modules::module_script_text(&r).unwrap_or_default(), url.to_string())
                }
                _ => {
                    state().borrow_mut().pending_script_events.push((n, "error"));
                    schedule_script_events(realm);
                    return;
                }
            }
        }
        None => {
            let url = with_env(|env| env.document_url().to_string());
            let inline = if check_svg_text {
                // SVG uses the generic Node.textContent setter. Check its
                // text here, before executing the script.
                match trusted_script_value(realm, Value::str(&inline), "SVGScriptElement text")
                    .and_then(|value| realm.to_rust_string(value))
                {
                    Ok(source) => source,
                    Err(error) => {
                        report_error(realm, &error, &url);
                        return;
                    }
                }
            } else {
                inline
            };
            if crate::csp::blocks_inline_script(realm, n, &inline, parser_inserted) {
                return;
            }
            (inline, url)
        }
    };
    if let Some(nonce) = crate::reflect::element_nonce(n).filter(|v| !v.is_empty()) {
        crate::csp::note_nonce(realm as *const Realm, realm.current_realm, &url, &nonce);
    }
    // A module that imports what is not here runs when it is, without holding
    // the script that inserted it. (One that does not compile reports below.)
    let entry = if is_module { crate::modules::compile_entry(realm, &source, &url, external).ok() } else { None };
    if let Some(entry) = entry.filter(|_| !sync) {
        if crate::modules::graph_coming(realm, entry) {
            let ordered = runs_in_order(n);
            state().borrow_mut().pending_script_fetches.push(PendingScriptFetch {
                node: n, url, is_module, script_encoding: None, rx: std::sync::mpsc::channel().1, guard: None, integrity: None, ordered, result: None, entry: Some(entry), waited: 0, external,
            });
            return;
        }
    }
    let prev = state().borrow().current_script;
    state().borrow_mut().current_script = current_script_for(n, is_module);
    state().borrow_mut().modules.fetch_failed = false;
    let r = if let Some(entry) = entry {
        crate::modules::evaluate_compiled(realm, entry)
    } else if is_module {
        crate::modules::evaluate_entry(realm, &source, &url, external)
    } else {
        realm.run_loaded_script(&source, &url, true, muted).map_err(|(_, e)| e)
    };
    state().borrow_mut().current_script = prev;
    let event = script_outcome(realm, r, is_module, &url, muted);
    // Only scripts from an external file fire load (any can fire error).
    if external || event == "error" {
        state().borrow_mut().pending_script_events.push((n, event));
        schedule_script_events(realm);
    }
}

/// A script-made script with "force async" cleared and no `async` attribute
/// runs in insertion order.
fn runs_in_order(n: NodeRef) -> bool {
    state().borrow().force_async_scripts.get(&n.node) == Some(&false) && with_doc(0, |doc| doc.attr(n.node, "async").is_none())
}

/// Report a script's exception; a module graph that failed to fetch fires
/// `error` at the element instead. The event to fire.
fn script_outcome(realm: &mut Realm, r: JsResult<Value>, is_module: bool, url: &str, muted: bool) -> &'static str {
    let Err(e) = r else { return "load" };
    if is_module && std::mem::take(&mut state().borrow_mut().modules.fetch_failed) {
        let msg = realm.error_to_string(&e);
        crate::host::log("error", &format!("{msg} ({url})"));
        return "error";
    }
    if muted {
        crate::host::report_muted_error(realm, &e);
    } else {
        report_error(realm, &e, url);
    }
    "load"
}

/// `document.currentScript` while `n` runs: the element, unless it is a
/// module script or in a shadow tree (null then).
fn current_script_for(n: NodeRef, is_module: bool) -> Option<NodeRef> {
    if is_module || with_doc(n.doc, |doc| doc.is_shadow_root(doc.tree_root(n.node))) {
        return None;
    }
    Some(n)
}

/// A script element's integrity metadata and `crossorigin` attribute,
/// read when its request starts.
pub(crate) type ScriptIntegrity = (String, Option<String>);

fn script_integrity(n: NodeRef) -> Option<ScriptIntegrity> {
    with_doc(n.doc, |doc| {
        let integrity = doc.attr(n.node, "integrity").filter(|v| !v.trim().is_empty())?;
        // (A module script is a CORS request with or without the attribute.)
        let module = doc.attr(n.node, "type").is_some_and(|ty| ty.eq_ignore_ascii_case("module"));
        Some((integrity.to_owned(), doc.attr(n.node, "crossorigin").map(str::to_owned).or(module.then(String::new))))
    })
}

/// Subresource Integrity for a script element's response, for inserted
/// scripts.
fn integrity_ok(integrity: Option<&ScriptIntegrity>, resp: &rabbithole_net::Response) -> bool {
    let Some((metadata, crossorigin)) = integrity else { return true };
    script_integrity_allows(metadata, crossorigin.is_some(), &with_env(|env| env.security_origin()), resp)
}

/// Whether a script element's integrity `metadata` lets `resp` run in a
/// document of origin `origin` (SRI §3.3.5): with hashes in it, the response
/// must be CORS-same-origin (same origin, or allowed by
/// Access-Control-Allow-Origin for a `crossorigin` element) and match them.
pub fn script_integrity_allows(metadata: &str, crossorigin: bool, origin: &str, resp: &rabbithole_net::Response) -> bool {
    if !crate::webcrypto::integrity_has_hash(metadata) {
        return true;
    }
    // (A CORS request that was not allowed has already failed. Without
    // CORS the answer is opaque after any hop through another origin.)
    if !crossorigin && (resp.opaque || resp.url.scheme != "data" && resp.url.origin() != origin) {
        return false;
    }
    crate::webcrypto::integrity_matches(metadata, &resp.body)
}

/// A Content Security Policy check of the redirects of script element
/// `n`'s request, when a policy has a directive for scripts.
fn script_redirect_check(n: NodeRef, parser_inserted: bool) -> (Option<rabbithole_net::RedirectCheck>, Option<crate::csp::RedirectGuard>) {
    if !crate::csp::has_policies() {
        return (None, None);
    }
    let nonce = crate::reflect::element_nonce(n);
    let integrity = with_doc(n.doc, |doc| doc.attr(n.node, "integrity").map(str::to_owned));
    match crate::csp::redirect_check(crate::csp::RedirectKind::ScriptElement { nonce, integrity, parser_inserted }) {
        Some((check, guard)) => (Some(check), Some(guard)),
        None => (None, None),
    }
}

/// Report the redirect targets of script element `n`'s request that a
/// policy refused (or reports): `None` when there were none (the final
/// URL is then checked after the fetch), else whether one was blocked.
fn report_redirects(realm: &mut Realm, n: NodeRef, url: &rabbithole_net::Url, parser_inserted: bool, guard: Option<&crate::csp::RedirectGuard>) -> Option<bool> {
    let targets = guard.map(|g| g.take()).unwrap_or_default();
    if targets.is_empty() {
        return None;
    }
    let mut blocked = false;
    for target in targets {
        blocked |= crate::csp::blocks_script_element(realm, n, &target, parser_inserted, Some(url));
    }
    Some(blocked)
}

/// Snapshot the script's policy and fallback when it starts. A later
/// element mutation must not change how broker-checked bytes are decoded.
pub(crate) struct PendingScriptFetch {
    node: NodeRef,
    url: String,
    is_module: bool,
    script_encoding: Option<&'static str>,
    rx: std::sync::mpsc::Receiver<Result<rabbithole_net::Response, String>>,
    guard: Option<crate::csp::RedirectGuard>,
    integrity: Option<ScriptIntegrity>,
    /// In the "list of scripts that will execute in order as soon as possible".
    ordered: bool,
    /// The finished download, kept while earlier ordered scripts are pending.
    result: Option<Result<rabbithole_net::Response, String>>,
    /// A module whose response passed the checks, waiting for what it imports.
    pub(crate) entry: Option<rabbithole_js::ModuleId>,
    /// The calls that ended, their time up, since it could have run.
    waited: u32,
    /// Fires `load` (an inline module does not).
    external: bool,
}

pub(crate) fn poll_script_fetches(fetches: &mut [PendingScriptFetch]) {
    for fetch in fetches.iter_mut().filter(|f| f.result.is_none() && f.entry.is_none()) {
        fetch.result = match fetch.rx.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err("download failed".into())),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
        };
    }
}

/// Run dynamically inserted scripts whose background download finished, a
/// module's imports included. Returns whether any ran.
///
/// Each is a task of its own: after about one time slice the rest wait for
/// the next call (input and rendering get a turn in between).
pub(crate) fn run_ready_script_fetches(realm: &mut Realm) -> bool {
    let started = std::time::Instant::now();
    state().borrow_mut().script_fetches_left = false;
    let mut any = false;
    let mut at = 0;
    // Ordered scripts wait for every earlier ordered script.
    let mut ordered_blocked = false;
    // First those that waited longest: one that came since then does not
    // overtake them, wherever its element was inserted.
    let mut waited = state().borrow().pending_script_fetches.iter().map(|f| f.waited).max().unwrap_or(0);
    loop {
        let mut fetch = {
            let st = state();
            let mut st = st.borrow_mut();
            let Some(f) = st.pending_script_fetches.get(at) else {
                if waited == 0 { break }
                waited = st.pending_script_fetches.iter().map(|f| f.waited).filter(|&w| w < waited).max().unwrap_or(0);
                (at, ordered_blocked) = (0, false);
                continue;
            };
            if f.ordered && ordered_blocked || f.result.is_none() && f.entry.is_none() || f.waited < waited {
                ordered_blocked |= f.ordered;
                at += 1;
                continue;
            }
            st.pending_script_fetches.remove(at)
        };
        let ready = match fetch.entry {
            Some(id) => Some(ReadyScript::Module(id)),
            None => check_script_fetch(realm, &mut fetch),
        };
        if let Some(ReadyScript::Module(id)) = ready {
            if crate::modules::graph_coming(realm, id) {
                ordered_blocked |= fetch.ordered;
                fetch.entry = Some(id);
                state().borrow_mut().pending_script_fetches.insert(at, fetch);
                at += 1;
                continue;
            }
        }
        any = true;
        let PendingScriptFetch { node: n, url, is_module, external, .. } = fetch;
        let event = match ready {
            Some(ready) => {
                let prev = state().borrow().current_script;
                state().borrow_mut().current_script = current_script_for(n, is_module);
                let dbg = std::env::var_os("RH_DEBUG_SCRIPTS").is_some();
                let t = std::time::Instant::now();
                state().borrow_mut().modules.fetch_failed = false;
                let (r, muted) = match ready {
                    ReadyScript::Module(id) => {
                        realm.begin_task();
                        (crate::modules::evaluate_compiled(realm, id), false)
                    }
                    ReadyScript::BadModule(error) => (Err(error), false),
                    ReadyScript::Classic(source, muted) => {
                        if dbg {
                            eprintln!("[script] async start {url} ({} bytes)", source.len());
                        }
                        // A task of its own; large bundles get time to compile.
                        realm.begin_task_with(crate::script_budget(source.len()));
                        (realm.run_loaded_script(&source, &url, true, muted).map_err(|(_, e)| e), muted)
                    }
                };
                if dbg {
                    eprintln!("[script] async done  {url} in {:?}", t.elapsed());
                }
                if is_module {
                    state().borrow_mut().current_script = prev;
                    script_outcome(realm, r, is_module, &url, muted)
                } else {
                    let event = script_outcome(realm, r, is_module, &url, muted);
                    // The checkpoint that ends a classic script still has it
                    // as `document.currentScript`.
                    realm.begin_task();
                    realm.run_jobs();
                    state().borrow_mut().current_script = prev;
                    event
                }
            }
            None => "error",
        };
        if external || event == "error" {
            state().borrow_mut().pending_script_events.push((n, event));
        }
        // HTML's "execute the script element" fires load or error for
        // this element before the next ready script can change its globals.
        schedule_script_events(realm);
        realm.begin_task();
        realm.run_jobs();
        if started.elapsed() >= crate::TICK_SLICE {
            let mut left = false;
            let st = state();
            let mut st = st.borrow_mut();
            // (Any with an answer: whether it may run is for the next call to see, which clears this.)
            for f in st.pending_script_fetches.iter_mut().filter(|f| f.result.is_some() || f.entry.is_some()) {
                f.waited += 1;
                left = true;
            }
            st.script_fetches_left = left;
            break;
        }
    }
    any
}

/// An inserted script that passed the checks of its response.
enum ReadyScript {
    Module(rabbithole_js::ModuleId),
    /// A module that does not compile: the exception to report.
    BadModule(Value),
    /// Its text, and whether its errors are muted.
    Classic(String, bool),
}

/// The checks of an inserted script's response: its policy after redirects,
/// integrity and type. `None`: it does not run and gets an `error` event.
fn check_script_fetch(realm: &mut Realm, fetch: &mut PendingScriptFetch) -> Option<ReadyScript> {
    let n = fetch.node;
    let requested = rabbithole_net::Url::parse_absolute(&fetch.url)?;
    let redirect_blocked = report_redirects(realm, n, &requested, false, fetch.guard.as_ref());
    let resp = fetch.result.take()?.ok().filter(|resp| resp.status < 400)?;
    let redirected_away = match redirect_blocked {
        Some(blocked) => blocked,
        None => {
            resp.url.without_fragment().to_string() != fetch.url.split('#').next().unwrap_or(&fetch.url)
                && crate::csp::blocks_script_element(realm, n, &resp.url, false, Some(&requested))
        }
    };
    if redirected_away || !integrity_ok(fetch.integrity.as_ref(), &resp) {
        return None;
    }
    let module = if fetch.is_module { Some(crate::modules::module_script_text(&resp)?) } else { None };
    if let Some(nonce) = crate::reflect::element_nonce(n).filter(|v| !v.is_empty()) {
        crate::csp::note_nonce(realm as *const Realm, realm.current_realm, &fetch.url, &nonce);
    }
    Some(match module {
        Some(source) => {
            realm.begin_task_with(crate::script_budget(source.len()));
            match crate::modules::compile_entry(realm, &source, &fetch.url, true) {
                Ok(id) => ReadyScript::Module(id),
                Err(error) => ReadyScript::BadModule(error),
            }
        }
        None => ReadyScript::Classic(rabbithole_net::decode_script(&resp.body, resp.charset.as_deref(), fetch.script_encoding), resp.opaque),
    })
}

fn schedule_script_events(realm: &mut Realm) {
    let f = state().borrow().protos.get("__deliver_script_events").copied();
    if let Some(f) = f {
        realm.enqueue_callback(Value::Object(f), Value::Undefined, Vec::new());
    }
}

/// Job: fire pending load/error events on script elements.
pub(crate) fn deliver_script_events(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let pending = std::mem::take(&mut state().borrow_mut().pending_script_events);
    for (n, ty) in pending {
        crate::events::dispatch(realm, TargetKey::Node(n), ty, crate::EventInit { bubbles: false, cancelable: false, detail: None }, true);
    }
    Ok(Value::Undefined)
}

/// Cloning steps of `<script>`: a copy of an "already started" script is
/// already started too (it never runs). `src` and `copy` have the same
/// shape (a deep or shallow clone). Scripts of this document are started
/// when they ran; those of other documents when they are connected.
pub(crate) fn copy_scripts_started(src: NodeRef, copy: NodeRef) {
    if copy.doc != 0 {
        return;
    }
    let src_scripts: Vec<bool> = {
        let st = state();
        let st = st.borrow();
        with_doc(src.doc, |doc| {
            let connected = doc.is_connected(src.node);
            doc.descendants(src.node).filter(|&d| doc.is_element(d, "script")).map(|d| if src.doc == 0 { st.ran_scripts.contains(&d) } else { connected }).collect()
        })
    };
    if !src_scripts.iter().any(|&b| b) {
        return;
    }
    let copies: Vec<NodeId> = with_doc(copy.doc, |doc| doc.descendants(copy.node).filter(|&d| doc.is_element(d, "script")).collect());
    let st = state();
    let mut st = st.borrow_mut();
    for (started, c) in src_scripts.into_iter().zip(copies) {
        if started {
            st.ran_scripts.insert(c);
        }
    }
}

/// Remove a node from its parent./// Remove a node from its parent.
pub(crate) fn remove_node(realm: &mut Realm, child: NodeRef) {
    let parent = with_doc(child.doc, |doc| doc.parent(child.node));
    let Some(p) = parent else { return };
    let siblings = siblings_for_record(child);
    let changed_selection = with_doc(child.doc, |doc| doc.detach_with_selectedcontent_update(child.node));
    record_child_list_at(realm, NodeRef { doc: child.doc, node: p }, Vec::new(), vec![child], siblings);
    if let Some(node) = changed_selection {
        crate::element::queue_selectedcontent_update(realm, NodeRef { doc: child.doc, node });
    }
    if child.doc == 0 {
        mark_dirty();
    }
}

/// Replace all children with a single text node (or nothing when empty).
pub(crate) fn set_text_content(realm: &mut Realm, n: NodeRef, text: &str) {
    let old: Vec<NodeRef> = children_of(n);
    let added = with_doc(n.doc, |doc| {
        doc.clear_children(n.node);
        if text.is_empty() {
            None
        } else {
            let t = doc.create_text(text);
            doc.append_child(n.node, t);
            Some(NodeRef { doc: n.doc, node: t })
        }
    });
    record_child_list(realm, n, added.into_iter().collect(), old);
    if n.doc == 0 {
        mark_dirty();
    }
}

/// Parse HTML and insert the resulting nodes as children of `n`.
pub(crate) fn set_inner_html(realm: &mut Realm, n: NodeRef, html: &str) -> JsResult<()> {
    let context = tag_of(n).unwrap_or_else(|| "div".into());
    // A template's markup is its content's (the template stays the
    // context element).
    let (is_template, registry) = with_doc(n.doc, |doc| {
        (is_html_template(doc, n.node), fragment_registry(doc, n.node))
    });
    let (mut frag, frag_body) = match parse_fragment_for(n, &context, html) {
        Ok(r) => r,
        Err(msg) => return Err(crate::misc::dom_exception(realm, "SyntaxError", &format!("Failed to set the 'innerHTML' property on 'Element': The provided markup is invalid XML ({msg})."))),
    };
    let n = if is_template { crate::templates::content(realm, n)? } else { n };
    let old = children_of(n);
    let added = with_doc(n.doc, |doc| {
        doc.clear_children(n.node);
        let mut added = Vec::new();
        let associate = registry != rabbithole_dom::CustomElementRegistry::Global || frag.has_custom_element_registry_associations();
        let kids: Vec<rabbithole_dom::NodeId> = frag.children(frag_body).collect();
        for c in kids {
            let copy = doc.import_subtree_taking(&mut frag, c);
            if associate {
                doc.inherit_parsed_custom_element_registry(copy, registry);
            }
            doc.append_child(n.node, copy);
            added.push(NodeRef { doc: n.doc, node: copy });
        }
        added
    });
    crate::element::queue_pending_details_toggles(realm, n.doc);
    // Mark fragment scripts inert and collect frame post-connection steps
    // in the same traversal. Load handlers can mutate the tree.
    let (connected, initial_frames) = if n.doc == 0 {
        let st = state();
        let mut st = st.borrow_mut();
        with_env(|env| {
            let doc = env.doc();
            let connected = doc.is_connected(n.node);
            let mut frames = Vec::new();
            for a in &added {
                for d in doc.descendants(a.node) {
                    match doc.tag(d) {
                        Some("script") => { st.ran_scripts.insert(d); }
                        Some("iframe" | "frame") if connected => frames.push(d),
                        _ => {}
                    }
                }
            }
            (connected, (!frames.is_empty()).then(|| (doc.weak_identity(), frames)))
        })
    } else {
        (false, None)
    };
    if !is_template && n.doc == 0 && !connected {
        for child in &added {
            crate::shadow::queue_upgrades(realm, *child);
        }
    }
    record_child_list(realm, n, added, old);
    if n.doc == 0 {
        mark_dirty();
    }
    if let Some((document, frames)) = initial_frames {
        for frame in frames {
            if !with_doc(0, |doc| document.is_for(doc)) {
                break;
            }
            connect_initial_blank_frame(realm, frame);
        }
    }
    Ok(())
}

fn is_html_template(doc: &Document, node: NodeId) -> bool {
    doc.element(node).is_some_and(|element| element.tag == "template" && element.ns == Namespace::Html)
}

pub(crate) fn fragment_registry(doc: &Document, context: NodeId) -> CustomElementRegistry {
    if is_html_template(doc, context) {
        CustomElementRegistry::Null { keep: false }
    } else {
        doc.custom_element_registry(context)
    }
}

/// The HTML fragment parsing algorithm with `ctx` (local name `context`)
/// as the context element: its namespace and its document's scripting
/// flag and quirks mode. Returns the parsed document and the node whose
/// children are the fragment's nodes.
fn parse_fragment_for(ctx: NodeRef, context: &str, html: &str) -> Result<(Document, rabbithole_dom::NodeId), String> {
    let (ns, quirks, is_html) = with_doc(ctx.doc, |doc| {
        let ns = match doc.element(ctx.node) {
            Some(e) if e.tag != "#fragment" && e.tag != "#shadow-root" => e.ns.clone(),
            _ => rabbithole_dom::Namespace::Html,
        };
        (ns, doc.quirks_mode, doc.is_html)
    });
    if !is_html {
        return parse_xml_fragment(ctx, html);
    }
    Ok(rabbithole_html::parse_fragment_in(html, context, ns, scripting_doc(ctx.doc), quirks))
}

/// The XML fragment parsing algorithm: the markup inside an element that
/// declares the context element's in-scope namespaces (its default
/// namespace and prefixes), parsed by the XML parser.
fn parse_xml_fragment(ctx: NodeRef, markup: &str) -> Result<(Document, rabbithole_dom::NodeId), String> {
    let decls: Vec<(String, String)> = with_doc(ctx.doc, |doc| {
        let mut seen: Vec<(String, String)> = Vec::new();
        let mut cur = Some(ctx.node);
        while let Some(n) = cur {
            if let Some(e) = doc.element(n).filter(|e| !e.tag.starts_with('#')) {
                let own = (e.prefix.clone().unwrap_or_default(), e.ns.uri().unwrap_or("").to_string());
                if !seen.iter().any(|(p, _)| *p == own.0) {
                    seen.push(own);
                }
                for (k, v) in &e.attrs {
                    if doc.attr_namespace(n, k) != Some(rabbithole_dom::XMLNS_NS) {
                        continue;
                    }
                    let p = if k == "xmlns" { String::new() } else { k.strip_prefix("xmlns:").unwrap_or(k).to_string() };
                    if !seen.iter().any(|(q, _)| *q == p) {
                        seen.push((p, v.clone()));
                    }
                }
            }
            cur = doc.parent(n);
        }
        seen
    });
    let esc = |s: &str| s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
    let mut root = String::from("<rh-fragment-root");
    for (p, u) in &decls {
        if p == "xml" || p == "xmlns" {
            continue;
        }
        if p.is_empty() {
            root.push_str(&format!(" xmlns=\"{}\"", esc(u)));
        } else if !u.is_empty() {
            root.push_str(&format!(" xmlns:{p}=\"{}\"", esc(u)));
        }
    }
    root.push('>');
    let src = format!("{root}{markup}</rh-fragment-root>");
    let doc = rabbithole_html::xml::try_parse_xml(&src)?;
    let el = doc.child_elements(Document::ROOT).next().ok_or_else(|| "no root".to_string())?;
    Ok((doc, el))
}

/// Does the document run scripts? The page and its frames do; auxiliary
/// documents (DOMParser, `createHTMLDocument`) have scripting disabled, so
/// `<noscript>` parses as markup there and as raw text here.
fn scripting_doc(doc: u32) -> bool {
    doc == 0 || frame_id_of(doc).is_some()
}

/// Nodes produced by parsing `html` in the context of `ctx`, imported into
/// the document of `ctx` (detached, in order). Invalid XML produces an error.
pub(crate) fn try_parse_html_into(ctx: NodeRef, html: &str) -> Result<Vec<NodeRef>, String> {
    let context = tag_of(ctx).filter(|t| t != "#fragment").unwrap_or_else(|| "div".into());
    let (mut frag, frag_body) = parse_fragment_for(ctx, &context, html)?;
    let children: Vec<_> = frag.children(frag_body).collect();
    Ok(with_doc(ctx.doc, |doc| {
        let mut out = Vec::new();
        let registry = fragment_registry(doc, ctx.node);
        let associate = registry != rabbithole_dom::CustomElementRegistry::Global || frag.has_custom_element_registry_associations();
        for c in children {
            let copy = doc.import_subtree_taking(&mut frag, c);
            if associate {
                doc.inherit_parsed_custom_element_registry(copy, registry);
            }
            out.push(NodeRef { doc: ctx.doc, node: copy });
        }
        out
    }))
}

/// Convert a `Node | string` argument to a node ref (strings become text nodes).
pub(crate) fn node_or_text(realm: &mut Realm, doc: u32, v: &Value) -> JsResult<NodeRef> {
    if let Some(n) = node_of(realm, v) {
        return Ok(n);
    }
    let s = realm.to_rust_string(v.clone())?;
    Ok(with_doc(doc, |d| NodeRef { doc, node: d.create_text(&s) }))
}

// ----------------------------------------------------------------- natives

fn n_node_type(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "nodeType")?;
    Ok(Value::Number(node_type(n)))
}

fn n_node_name(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "nodeName")?;
    Ok(Value::str(&node_name(n)))
}

fn n_node_value_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "nodeValue")?;
    Ok(with_doc(n.doc, |doc| match &doc.node(n.node).data {
        NodeData::Text(t) | NodeData::Comment(t) => Value::str(t),
        _ => Value::Null,
    }))
}

fn n_node_value_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "nodeValue")?;
    let v = match args.first().map(Value::v) {
        None | Some(V::Null) | Some(V::Undefined) => String::new(),
        Some(v) => realm.to_rust_string(v.to_value())?,
    };
    set_character_data(realm, n, &v);
    Ok(Value::Undefined)
}

pub(crate) fn set_character_data(realm: &mut Realm, n: NodeRef, v: &str) {
    let old = with_doc(n.doc, |doc| doc.set_char_data(n.node, v));
    if old.is_some() {
        record_character_data(realm, n, old);
        if n.doc == 0 {
            mark_dirty();
        }
    }
}

fn n_text_content_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "textContent")?;
    Ok(with_doc(n.doc, |doc| match &doc.node(n.node).data {
        NodeData::Document | NodeData::Doctype(_) => Value::Null,
        NodeData::Text(t) | NodeData::Comment(t) => Value::str(t),
        _ => Value::str(&doc.text_content(n.node)),
    }))
}

fn trusted_script_value(realm: &mut Realm, value: Value, sink_name: &str) -> JsResult<Value> {
    let global = Value::Object(realm.global());
    let sink = realm.get_str(global.clone(), "__rhTrustedScriptSink")?;
    if sink.is_object() {
        return realm.call(sink, global, &[value, Value::str(sink_name)]);
    }
    Ok(value)
}

fn n_text_content_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "textContent")?;
    let (is_char, is_leaf, is_html_script) = with_doc(n.doc, |doc| match &doc.node(n.node).data {
        NodeData::Text(_) | NodeData::Comment(_) => (true, false, false),
        NodeData::Document | NodeData::Doctype(_) => (false, true, false),
        NodeData::Element(e) => (false, false, e.ns == Namespace::Html && e.tag == "script"),
    });
    let value = arg(args, 0);
    let value = if is_html_script {
        trusted_script_value(realm, value, "HTMLScriptElement textContent")?
    } else {
        value
    };
    let v = match value.v() {
        V::Null | V::Undefined => String::new(),
        _ => realm.to_rust_string(value)?,
    };
    if is_char {
        set_character_data(realm, n, &v);
    } else if !is_leaf {
        set_text_content(realm, n, &v);
        crate::shadow::flush(realm);
    }
    Ok(Value::Undefined)
}

fn n_parent_node(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_adopted_node_realm(realm, &this, args, &[], n_parent_node) {
        return result;
    }
    let n = this_node(realm, &this, "parentNode")?;
    let p = with_doc(n.doc, |doc| doc.parent(n.node));
    Ok(wrap_opt(realm, n.doc, p))
}

fn n_parent_element(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_adopted_node_realm(realm, &this, args, &[], n_parent_element) {
        return result;
    }
    let n = this_node(realm, &this, "parentElement")?;
    // Fragments and shadow roots are element-shaped internally but are not
    // elements: their children have no parent element.
    let p = with_doc(n.doc, |doc| doc.parent(n.node).filter(|&p| doc.element(p).is_some_and(|e| e.tag != "#fragment" && e.tag != "#shadow-root")));
    Ok(wrap_opt(realm, n.doc, p))
}

fn n_child_nodes(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "childNodes")?;
    let epoch = with_doc(n.doc, |doc| doc.epoch());
    let position = parser_snapshot_position(n.doc);
    let cursor = position.map(|(cursor, _)| cursor);
    let cached = cached_child_list(realm, n);
    if let Some((arr, cached_epoch, cached_cursor)) = cached {
        if cached_epoch == epoch && cached_cursor == cursor {
            return Ok(Value::Object(arr));
        }
    }
    let kids = children_of(n);
    let values: Vec<Value> = kids.into_iter()
        .filter(|k| parser_node_is_visible(position, k.node))
        .map(|k| wrap(realm, k)).collect();
    let arr = match cached {
        Some((arr, ..)) => {
            // The same NodeList object, refreshed.
            if let rabbithole_js::ObjectKind::Array { elements, length } = &mut realm.obj_mut(arr).kind {
                *length = values.len() as u32;
                *elements = values;
            }
            arr
        }
        None => {
            let Some(arr) = node_list_from_values(realm, values).as_object() else { unreachable!() };
            if is_bridged_doc(n.doc) {
                root_frame_wrapper(realm, n.doc, arr);
            } else {
                keep_on_node(realm, n, Some(&this), arr);
                realm.set_host_keyed(arr);
            }
            arr
        }
    };
    state().borrow_mut().child_lists.insert(n, (arr, epoch, cursor));
    Ok(Value::Object(arr))
}

fn n_children(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "children")?;
    Ok(live_html_collection(realm, n, CollectionQuery::Children))
}

fn relative_node(
    n: NodeRef,
    start: fn(&Document, NodeId) -> Option<NodeId>,
    advance: fn(&Document, NodeId) -> Option<NodeId>,
    elements_only: bool,
) -> Option<NodeId> {
    let position = parser_snapshot_position(n.doc);
    with_doc(n.doc, |doc| {
        let first = start(doc, n.node);
        if position.is_none() && !elements_only {
            return first;
        }
        std::iter::successors(first, |&node| advance(doc, node)).find(|&node| {
            parser_node_is_visible(position, node) && (!elements_only || doc.element(node).is_some())
        })
    })
}

fn n_first_child(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "firstChild")?;
    let c = relative_node(n, Document::first_child, Document::next_sibling, false);
    Ok(wrap_opt(realm, n.doc, c))
}

fn n_last_child(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "lastChild")?;
    let c = relative_node(n, Document::last_child, Document::prev_sibling, false);
    Ok(wrap_opt(realm, n.doc, c))
}

fn n_prev_sibling(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "previousSibling")?;
    let c = relative_node(n, Document::prev_sibling, Document::prev_sibling, false);
    Ok(wrap_opt(realm, n.doc, c))
}

fn n_next_sibling(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "nextSibling")?;
    let c = relative_node(n, Document::next_sibling, Document::next_sibling, false);
    Ok(wrap_opt(realm, n.doc, c))
}

fn n_first_element_child(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "firstElementChild")?;
    let c = relative_node(n, Document::first_child, Document::next_sibling, true);
    Ok(wrap_opt(realm, n.doc, c))
}

fn n_last_element_child(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "lastElementChild")?;
    let c = relative_node(n, Document::last_child, Document::prev_sibling, true);
    Ok(wrap_opt(realm, n.doc, c))
}

fn n_child_element_count(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "childElementCount")?;
    let position = parser_snapshot_position(n.doc);
    Ok(Value::Number(with_doc(n.doc, |doc| doc.child_elements(n.node).filter(|&node| parser_node_is_visible(position, node)).count()) as f64))
}

fn n_prev_element_sibling(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "previousElementSibling")?;
    let c = relative_node(n, Document::prev_sibling, Document::prev_sibling, true);
    Ok(wrap_opt(realm, n.doc, c))
}

fn n_next_element_sibling(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "nextElementSibling")?;
    let c = relative_node(n, Document::next_sibling, Document::next_sibling, true);
    Ok(wrap_opt(realm, n.doc, c))
}

fn n_owner_document(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_adopted_node_realm(realm, &this, args, &[], n_owner_document) {
        return result;
    }
    let n = this_node(realm, &this, "ownerDocument")?;
    if node_type(n) == DOCUMENT_NODE {
        return Ok(Value::Null);
    }
    Ok(wrap(realm, NodeRef { doc: n.doc, node: Document::ROOT }))
}

fn n_is_connected(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_adopted_node_realm(realm, &this, args, &[], n_is_connected) {
        return result;
    }
    let n = this_node(realm, &this, "isConnected")?;
    Ok(Value::Bool(with_doc(n.doc, |doc| doc.is_connected(n.node))))
}

fn n_base_uri(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "baseURI")?;
    Ok(Value::str(&node_base_url(n).to_string()))
}

/// A live page supplies its document's base URL. Auxiliary and retired
/// documents resolve their first `<base href>` against their stored URL
/// or the fallback inherited when an about:blank frame was created.
pub(crate) fn node_base_url(n: NodeRef) -> rabbithole_net::Url {
    if n.doc == 0 {
        if let Some(url) = with_env(|env| env.has_browsing_context().then(|| env.base_url())) {
            return url;
        }
    }
    let url = rabbithole_net::Url::parse_absolute(&crate::document::document_url(n.doc)).unwrap_or_else(base_url);
    with_doc(n.doc, |doc| {
        let fallback = if url.is_inherited_document() {
            doc.fallback_base.as_deref().and_then(rabbithole_net::Url::parse_absolute).unwrap_or(url)
        } else {
            url
        };
        let href = doc.descendants(Document::ROOT).filter_map(|node| doc.element(node))
            .filter(|el| el.tag == "base" && el.ns == rabbithole_dom::Namespace::Html)
            .find_map(|el| el.attr("href"));
        if let Some(href) = href {
            return fallback.join(href.trim()).filter(|url| !matches!(url.scheme.as_str(), "data" | "javascript")).unwrap_or(fallback);
        }
        doc.base_url_override.as_deref().and_then(rabbithole_net::Url::parse_absolute).unwrap_or(fallback)
    })
}

fn n_append_child(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_adopted_node_realm(realm, &this, args, &args[..args.len().min(1)], n_append_child) {
        return result;
    }
    let n = this_node(realm, &this, "appendChild")?;
    let child = match node_of(realm, &arg(args, 0)) {
        Some(c) => c,
        None => return Err(realm.throw_type_error("Failed to execute 'appendChild' on 'Node': parameter 1 is not of type 'Node'.")),
    };
    insert_node(realm, n, child, None)?;
    Ok(arg(args, 0))
}

fn n_insert_before(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_adopted_node_realm(realm, &this, args, &args[..args.len().min(2)], n_insert_before) {
        return result;
    }
    let n = this_node(realm, &this, "insertBefore")?;
    let child = match node_of(realm, &arg(args, 0)) {
        Some(c) => c,
        None => return Err(realm.throw_type_error("Failed to execute 'insertBefore' on 'Node': parameter 1 is not of type 'Node'.")),
    };
    let before = match (args.get(1)).map(Value::v) {
        None => return Err(realm.throw_type_error("Failed to execute 'insertBefore' on 'Node': 2 arguments required, but only 1 present.")),
        Some(V::Null) | Some(V::Undefined) => None,
        Some(v) => match node_of(realm, &v.to_value()) {
            Some(r) if r.doc != n.doc => return foreign_child_error(realm, n, child, false).map(|_| Value::Undefined),
            Some(r) => Some(r.node),
            None => return Err(realm.throw_type_error("Failed to execute 'insertBefore' on 'Node': parameter 2 is not of type 'Node'.")),
        },
    };
    insert_node(realm, n, child, before)?;
    Ok(arg(args, 0))
}

fn n_move_before(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let parent = this_node(realm, &this, "moveBefore")?;
    let Some(node) = node_of(realm, &arg(args, 0)) else {
        return Err(realm.throw_type_error("Failed to execute 'moveBefore': parameter 1 is not of type 'Node'."));
    };
    let before = match args.get(1) {
        None => return Err(realm.throw_type_error("Failed to execute 'moveBefore': 2 arguments required.")),
        Some(value) if value.is_nullish() => None,
        Some(value) => Some(node_of(realm, value).ok_or_else(|| realm.throw_type_error("Failed to execute 'moveBefore': parameter 2 is not of type 'Node'."))?),
    };
    let old_parent = (node.doc == parent.doc).then(|| with_doc(node.doc, |doc| {
        let root = |node| std::iter::successors(Some(node), |&n| doc.shadow_including_parent(n)).last();
        (root(node.node) == root(parent.node)
            && !doc.is_shadow_including_inclusive_ancestor(node.node, parent.node)
            && matches!(kind_of(doc, node.node), Kind::Element | Kind::Text | Kind::Other))
            .then(|| doc.parent(node.node)).flatten()
    })).flatten();
    let Some(old_parent) = old_parent else {
        return Err(crate::misc::dom_exception(realm, "HierarchyRequestError", "Cannot move a node outside its shadow-including tree or into its own descendants."));
    };
    if before.is_some_and(|r| r.doc != parent.doc || with_doc(parent.doc, |doc| doc.parent(r.node)) != Some(parent.node)) {
        return Err(crate::misc::dom_exception(realm, "NotFoundError", "The reference node is not a child of this node."));
    }
    if before == Some(node) {
        return Ok(Value::Undefined);
    }
    let before = before.map(|node| node.node);
    if parent.node == Document::ROOT && old_parent == parent.node {
        let bad = with_doc(parent.doc, |doc| doc.element(node.node).is_some() && before.is_some_and(|before| {
            std::iter::successors(Some(before), |&child| doc.next_sibling(child)).any(|child| kind_of(doc, child) == Kind::Doctype)
        }));
        if bad {
            return Err(crate::misc::dom_exception(realm, "HierarchyRequestError", "The document element cannot be moved before its doctype."));
        }
    } else {
        ensure_insert_validity(realm, parent, node, before, false)?;
    }
    let previous_siblings = siblings_for_record(node);
    with_doc(parent.doc, |doc| doc.move_before(parent.node, node.node, before));
    record_child_list_change(realm, NodeRef { doc: parent.doc, node: old_parent }, Vec::new(), vec![node], previous_siblings, ChildListChange::Move);
    record_child_list_change(realm, parent, vec![node], Vec::new(), None, ChildListChange::Move);
    crate::shadow::queue_moved(node);
    if parent.doc == 0 {
        mark_dirty();
    }
    Ok(Value::Undefined)
}

fn n_remove_child(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_adopted_node_realm(realm, &this, args, &args[..args.len().min(1)], n_remove_child) {
        return result;
    }
    let n = this_node(realm, &this, "removeChild")?;
    let child = match node_of(realm, &arg(args, 0)) {
        Some(c) => c,
        None => return Err(realm.throw_type_error("Failed to execute 'removeChild' on 'Node': parameter 1 is not of type 'Node'.")),
    };
    crate::agent::around_foreign_native(realm, &mut |realm| {
        if child.doc != n.doc || with_doc(n.doc, |doc| doc.parent(child.node)) != Some(n.node) {
            return Err(crate::misc::dom_exception(realm, "NotFoundError", "The node to be removed is not a child of this node."));
        }
        remove_node(realm, child);
        if crate::shadow::has_pending_reactions() {
            rabbithole_js::request_post_native();
        }
        Ok(arg(args, 0))
    })
}

fn n_replace_child(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_adopted_node_realm(realm, &this, args, &args[..args.len().min(2)], n_replace_child) {
        return result;
    }
    let n = this_node(realm, &this, "replaceChild")?;
    let new = node_of(realm, &arg(args, 0));
    let old = node_of(realm, &arg(args, 1));
    let (Some(new), Some(old)) = (new, old) else {
        return Err(realm.throw_type_error("Failed to execute 'replaceChild' on 'Node': parameters must be Nodes."));
    };
    replace_child(realm, n, new, old)?;
    Ok(arg(args, 1))
}

pub(crate) fn replace_child(realm: &mut Realm, parent: NodeRef, new: NodeRef, old: NodeRef) -> JsResult<()> {
    if old.doc != parent.doc {
        return foreign_child_error(realm, parent, new, true);
    }
    ensure_insert_validity(realm, parent, new, Some(old.node), true)?;
    // The reference child: the replaced node's next sibling, or the next
    // sibling of the inserted node when that is it.
    let next = with_doc(parent.doc, |doc| match doc.next_sibling(old.node) {
        Some(nx) if new.doc == parent.doc && nx == new.node => doc.next_sibling(new.node),
        nx => nx,
    });
    remove_node(realm, old);
    insert_node_checked(realm, parent, new, next, Insertion::Replace)
}

fn n_remove(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_adopted_node_realm(realm, &this, args, &[], n_remove) {
        return result;
    }
    let n = this_node(realm, &this, "remove")?;
    remove_node(realm, n);
    if crate::shadow::has_pending_reactions() {
        rabbithole_js::request_post_native();
    }
    Ok(Value::Undefined)
}

/// DOM "convert nodes into a node": the one node (a string becomes a
/// Text node), or a new fragment holding them all in order.
fn convert_nodes(realm: &mut Realm, doc: u32, args: &[Value]) -> JsResult<Option<NodeRef>> {
    match args.len() {
        0 => Ok(None),
        1 => node_or_text(realm, doc, &args[0]).map(Some),
        _ => {
            let frag = NodeRef { doc, node: with_doc(doc, |d| d.create_element("#fragment", vec![])) };
            for a in args {
                let c = node_or_text(realm, doc, a)?;
                insert_node(realm, frag, c, None)?;
            }
            Ok(Some(frag))
        }
    }
}

/// Insert the nodes of `args` (converted into one node) into `parent`
/// before `before`.
fn insert_many(realm: &mut Realm, parent: NodeRef, args: &[Value], before: Option<NodeId>) -> JsResult<()> {
    match convert_nodes(realm, parent.doc, args)? {
        Some(node) => insert_node(realm, parent, node, before),
        None => Ok(()),
    }
}

/// The nodes among `args` (ChildNode methods skip them when looking for a
/// viable sibling).
fn arg_nodes(realm: &Realm, args: &[Value]) -> Vec<NodeId> {
    args.iter().filter_map(|a| node_of(realm, a)).map(|n| n.node).collect()
}

fn n_append(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_adopted_node_realm(realm, &this, args, args, n_append) {
        return result;
    }
    let n = this_node(realm, &this, "append")?;
    insert_many(realm, n, args, None)?;
    Ok(Value::Undefined)
}

fn n_prepend(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_adopted_node_realm(realm, &this, args, args, n_prepend) {
        return result;
    }
    let n = this_node(realm, &this, "prepend")?;
    let Some(node) = convert_nodes(realm, n.doc, args)? else { return Ok(Value::Undefined) };
    let first = with_doc(n.doc, |doc| doc.first_child(n.node));
    insert_node(realm, n, node, first)?;
    Ok(Value::Undefined)
}

fn n_before(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "before")?;
    let Some(p) = with_doc(n.doc, |doc| doc.parent(n.node)) else { return Ok(Value::Undefined) };
    // The viable previous sibling: the first preceding sibling not in
    // the arguments.
    let skip = arg_nodes(realm, args);
    let viable = with_doc(n.doc, |doc| {
        let mut cur = doc.prev_sibling(n.node);
        while let Some(c) = cur.filter(|c| skip.contains(c)) {
            cur = doc.prev_sibling(c);
        }
        cur
    });
    let Some(node) = convert_nodes(realm, n.doc, args)? else { return Ok(Value::Undefined) };
    let before = with_doc(n.doc, |doc| match viable {
        Some(v) => doc.next_sibling(v),
        None => doc.first_child(p),
    });
    insert_node(realm, NodeRef { doc: n.doc, node: p }, node, before)?;
    Ok(Value::Undefined)
}

/// The first following sibling of `n` not among `skip`.
fn viable_next_sibling(n: NodeRef, skip: &[NodeId]) -> Option<NodeId> {
    with_doc(n.doc, |doc| {
        let mut cur = doc.next_sibling(n.node);
        while let Some(c) = cur.filter(|c| skip.contains(c)) {
            cur = doc.next_sibling(c);
        }
        cur
    })
}

fn n_after(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "after")?;
    let Some(p) = with_doc(n.doc, |doc| doc.parent(n.node)) else { return Ok(Value::Undefined) };
    let skip = arg_nodes(realm, args);
    let next = viable_next_sibling(n, &skip);
    let Some(node) = convert_nodes(realm, n.doc, args)? else { return Ok(Value::Undefined) };
    insert_node(realm, NodeRef { doc: n.doc, node: p }, node, next)?;
    Ok(Value::Undefined)
}

fn n_replace_with(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "replaceWith")?;
    let Some(p) = with_doc(n.doc, |doc| doc.parent(n.node)) else { return Ok(Value::Undefined) };
    let parent = NodeRef { doc: n.doc, node: p };
    let skip = arg_nodes(realm, args);
    let next = viable_next_sibling(n, &skip);
    let node = convert_nodes(realm, n.doc, args)?;
    if with_doc(n.doc, |doc| doc.parent(n.node)) == Some(p) {
        // Replace this node with the converted node.
        if let Some(node) = node {
            ensure_insert_validity(realm, parent, node, Some(n.node), true)?;
        }
        remove_node(realm, n);
        if let Some(node) = node {
            insert_node_checked(realm, parent, node, next, Insertion::Replace)?;
        }
    } else if let Some(node) = node {
        insert_node(realm, parent, node, next)?;
    }
    Ok(Value::Undefined)
}

fn n_replace_children(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_adopted_node_realm(realm, &this, args, args, n_replace_children) {
        return result;
    }
    let n = this_node(realm, &this, "replaceChildren")?;
    // "Convert nodes into a node": one node, or a fragment of them all.
    let node = convert_nodes(realm, n.doc, args)?;
    if let Some(node) = node {
        ensure_replace_all_validity(realm, n, node)?;
    }
    // "Replace all": one record for the removed children and the inserted
    // nodes (an argument that already was a child is not reported
    // removed separately).
    let old = children_of(n);
    with_doc(n.doc, |doc| doc.clear_children(n.node));
    if let Some(node) = node {
        if with_doc(node.doc, |doc| doc.parent(node.node)).is_some() && !is_fragment(node) {
            remove_node(realm, node);
        }
        insert_node_checked(realm, n, node, None, Insertion::ReplaceAll(old))?;
    } else {
        record_child_list_at(realm, n, Vec::new(), old, Some((None, None)));
        if n.doc == 0 {
            mark_dirty();
        }
    }
    Ok(Value::Undefined)
}

fn n_clone_node(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "cloneNode")?;
    if with_doc(n.doc, |doc| doc.shadow_host(n.node).is_some()) {
        return Err(crate::misc::dom_exception(realm, "NotSupportedError", "Failed to execute 'cloneNode' on 'Node': ShadowRoot nodes are not clonable."));
    }
    let deep = realm.to_boolean(&arg(args, 0));
    if n.node == Document::ROOT {
        // A document clones into a new document (without a browsing
        // context) of the same type.
        let mut copy = with_doc(n.doc, |src| {
            let mut t = Document::new();
            t.is_html = src.is_html;
            t.content_type = src.content_type.clone();
            t.character_set = src.character_set.clone();
            t.quirks_mode = src.quirks_mode;
            t.allow_declarative_shadow_roots = src.allow_declarative_shadow_roots;
            t.fallback_base = src.fallback_base.clone();
            if deep {
                for c in src.children(Document::ROOT).collect::<Vec<_>>() {
                    let copy = t.import_dom_tree(src, c, true);
                    t.append_child(Document::ROOT, copy);
                }
            }
            t
        });
        copy.url = Some(crate::document::document_url(n.doc));
        // (Its base URL is the source's, <base> included, until a <base> of
        // its own applies.)
        copy.base_url_override = Some(node_base_url(n).to_string());
        let copy = crate::document::new_aux_document_from(realm, copy);
        if deep && with_doc(n.doc, |doc| doc.has_template_contents()) {
            let copy_ref = node_of(realm, &copy).expect("document clone");
            crate::templates::clone_contents(realm, n, copy_ref, true)?;
        }
        return Ok(copy);
    }
    let copy = crate::templates::clone_node(realm, n, n.doc, deep)?;
    crate::shadow::queue_upgrades(realm, copy);
    crate::shadow::drain_ce_reactions(realm);
    Ok(wrap(realm, copy))
}

fn n_contains(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "contains")?;
    let other = node_of(realm, &arg(args, 0));
    Ok(Value::Bool(match other {
        Some(o) if o.doc == n.doc => o.node == n.node || with_doc(n.doc, |doc| doc.is_ancestor(n.node, o.node)),
        _ => false,
    }))
}

fn n_compare_document_position(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "compareDocumentPosition")?;
    let Some(o) = node_of(realm, &arg(args, 0)) else {
        return Err(realm.throw_type_error("parameter 1 is not of type 'Node'"));
    };
    if o == n {
        return Ok(Value::Number(0.0));
    }
    // Different trees: DISCONNECTED | IMPLEMENTATION_SPECIFIC plus a
    // consistent (anticommutative) PRECEDING / FOLLOWING.
    let rn = with_doc(n.doc, |doc| doc.tree_root(n.node));
    let ro = with_doc(o.doc, |doc| doc.tree_root(o.node));
    if o.doc != n.doc || rn != ro {
        let following = (n.doc, rn) < (o.doc, ro);
        return Ok(Value::Number(1.0 + 32.0 + if following { 4.0 } else { 2.0 }));
    }
    let r = with_doc(n.doc, |doc| {
        if doc.is_ancestor(o.node, n.node) {
            return 8.0 + 2.0; // CONTAINS | PRECEDING
        }
        if doc.is_ancestor(n.node, o.node) {
            return 16.0 + 4.0; // CONTAINED_BY | FOLLOWING
        }
        // Tree order comparison.
        let mut seen_n = false;
        let mut seen_o = false;
        for d in doc.descendants(rn) {
            if d == n.node {
                seen_n = true;
            }
            if d == o.node {
                seen_o = true;
            }
            if seen_n && !seen_o {
                return 4.0;
            }
            if seen_o && !seen_n {
                return 2.0;
            }
        }
        1.0 + 32.0 + 4.0
    });
    Ok(Value::Number(r))
}

fn n_is_equal_node(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "isEqualNode")?;
    let Some(o) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Bool(false)) };
    let a = crate::serialization::html(realm, n, true);
    let b = crate::serialization::html(realm, o, true);
    Ok(Value::Bool(matches!((a, b), (Ok(a), Ok(b)) if a == b)))
}

fn n_is_same_node(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "isSameNode")?;
    Ok(Value::Bool(node_of(realm, &arg(args, 0)) == Some(n)))
}

fn n_has_child_nodes(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "hasChildNodes")?;
    Ok(Value::Bool(with_doc(n.doc, |doc| doc.first_child(n.node).is_some())))
}

fn n_normalize(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "normalize")?;
    // Only descendant exclusive Text nodes participate, not the receiver
    // itself or CDATASection nodes. The snapshot may include siblings that
    // a preceding merge removes; skip those when reached.
    let nodes: Vec<NodeId> = with_doc(n.doc, |doc| doc.descendants(n.node).skip(1).collect());
    for id in nodes {
        let group = with_doc(n.doc, |doc| {
            if !doc.is_text(id) || doc.is_cdata(id) || doc.parent(id).is_none() {
                return None;
            }
            let length = doc.text(id).unwrap().encode_utf16().count();
            if length == 0 {
                return Some((0, String::new(), Vec::new()));
            }
            let mut following = Vec::new();
            let mut data = String::new();
            let mut next = doc.next_sibling(id);
            while let Some(sibling) = next {
                if !doc.is_text(sibling) || doc.is_cdata(sibling) {
                    break;
                }
                let text = doc.text(sibling).unwrap();
                following.push((sibling, text.encode_utf16().count()));
                data.push_str(text);
                next = doc.next_sibling(sibling);
            }
            Some((length, data, following))
        });
        let Some((mut length, data, following)) = group else { continue };
        let text = NodeRef { doc: n.doc, node: id };
        if length == 0 {
            remove_node(realm, text);
            continue;
        }
        // Appending preserves boundaries already in the surviving node and
        // queues the single characterData record required for this group.
        replace_character_data(realm, text, length, 0, &data);
        for &(sibling, added) in &following {
            with_doc(n.doc, |doc| doc.live_before_merge_text(id, sibling, length));
            length += added;
        }
        for (sibling, _) in following {
            remove_node(realm, NodeRef { doc: n.doc, node: sibling });
        }
    }
    Ok(Value::Undefined)
}

fn n_get_root_node(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "getRootNode")?;
    let composed = dict_bool(realm, &arg(args, 0), "composed")?.unwrap_or(false);
    let root = with_doc(n.doc, |doc| {
        let mut cur = n.node;
        loop {
            while let Some(p) = doc.parent(cur) {
                cur = p;
            }
            match doc.shadow_host(cur) {
                Some(h) if composed => cur = h,
                _ => break,
            }
        }
        cur
    });
    Ok(wrap(realm, NodeRef { doc: n.doc, node: root }))
}

fn n_query_selector(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(result) = crate::agent::in_adopted_node_realm(realm, &this, args, &[], n_query_selector) {
        return result;
    }
    let n = this_node(realm, &this, "querySelector")?;
    if args.is_empty() {
        return Err(realm.throw_type_error("Failed to execute 'querySelector': 1 argument required, but only 0 present."));
    }
    let selectors = realm.to_string(arg(args, 0))?;
    let found = query_all(realm, n, selectors, true)?;
    Ok(match found.first() {
        Some(f) => wrap(realm, *f),
        None => Value::Null,
    })
}

fn n_query_selector_all(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "querySelectorAll")?;
    if args.is_empty() {
        return Err(realm.throw_type_error("Failed to execute 'querySelectorAll': 1 argument required, but only 0 present."));
    }
    let selectors = realm.to_string(arg(args, 0))?;
    let found = query_all(realm, n, selectors, false)?;
    Ok(node_list(realm, found))
}

fn n_get_elements_by_tag_name(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "getElementsByTagName")?;
    let name = arg_str(realm, args, 0)?;
    Ok(live_html_collection(realm, n, CollectionQuery::TagName(name)))
}

/// DOM "list of elements with namespace and local name": `*` matches any
/// namespace / local name; the empty string is the null namespace.
fn n_get_elements_by_tag_name_ns(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "getElementsByTagNameNS")?;
    if args.len() < 2 {
        return Err(realm.throw_type_error(&format!("Failed to execute 'getElementsByTagNameNS' on 'Document': 2 arguments required, but only {} present.", args.len())));
    }
    let ns = match arg(args, 0).v() {
        V::Null | V::Undefined => None,
        _ => Some(arg_str(realm, args, 0)?).filter(|s| !s.is_empty()),
    };
    let local = arg_str(realm, args, 1)?;
    Ok(live_html_collection(realm, n, CollectionQuery::TagNameNs(ns, local)))
}

fn n_get_elements_by_class_name(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "getElementsByClassName")?;
    let classes: Vec<String> = arg_str(realm, args, 0)?.split_ascii_whitespace().map(|s| s.to_string()).collect();
    Ok(live_html_collection(realm, n, CollectionQuery::ClassNames(classes)))
}

// CharacterData

fn this_character_data(realm: &mut Realm, this: &Value, method: &str) -> JsResult<NodeRef> {
    let n = this_node(realm, this, method)?;
    if !with_doc(n.doc, |doc| doc.char_data(n.node).is_some()) {
        return Err(realm.throw_type_error("Illegal invocation"));
    }
    Ok(n)
}

fn character_data_arguments(realm: &mut Realm, args: &[Value], required: usize, method: &str) -> JsResult<()> {
    if args.len() < required {
        return Err(realm.throw_type_error(&format!("Failed to execute '{method}' on 'CharacterData': {required} arguments required, but only {} present.", args.len())));
    }
    Ok(())
}

fn cd_data_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_character_data(realm, &this, "data")?;
    Ok(with_doc(n.doc, |doc| match &doc.node(n.node).data {
        NodeData::Text(t) | NodeData::Comment(t) => Value::str(t),
        _ => Value::str(""),
    }))
}

fn cd_data_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_character_data(realm, &this, "data")?;
    // CharacterData.data has [LegacyNullToEmptyString], unlike method
    // DOMString arguments, where null is converted to the string "null".
    let v = if matches!(arg(args, 0).v(), V::Null) { String::new() } else { arg_str(realm, args, 0)? };
    set_character_data(realm, n, &v);
    Ok(Value::Undefined)
}

fn cd_length(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_character_data(realm, &this, "length")?;
    Ok(Value::Number(with_doc(n.doc, |doc| doc.char_data(n.node).map(|t| t.encode_utf16().count()).unwrap_or(0)) as f64))
}

fn cd_append_data(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_character_data(realm, &this, "appendData")?;
    character_data_arguments(realm, args, 1, "appendData")?;
    let v = arg_str(realm, args, 0)?;
    let len = with_doc(n.doc, |doc| doc.char_data(n.node).map(|t| t.encode_utf16().count()).unwrap_or(0));
    replace_character_data(realm, n, len, 0, &v);
    Ok(Value::Undefined)
}

/// DOM "replace data" (live ranges follow); offsets in UTF-16 code units.
pub(crate) fn replace_character_data(realm: &mut Realm, n: NodeRef, offset: usize, count: usize, data: &str) {
    let old = with_doc(n.doc, |doc| doc.replace_data(n.node, offset, count, data));
    if old.is_some() {
        record_character_data(realm, n, old);
        if n.doc == 0 {
            mark_dirty();
        }
    }
}

/// `CharacterData.replaceData(offset, count, data)`.
fn cd_replace_data(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_character_data(realm, &this, "replaceData")?;
    character_data_arguments(realm, args, 3, "replaceData")?;
    let off = realm.to_uint32(arg(args, 0))? as usize;
    let count = realm.to_uint32(arg(args, 1))? as usize;
    let data = arg_str(realm, args, 2)?;
    let len = with_doc(n.doc, |doc| doc.char_data(n.node).map(|t| t.encode_utf16().count()).unwrap_or(0));
    if off > len {
        return Err(crate::misc::dom_exception(realm, "IndexSizeError", &format!("The offset {off} is greater than the node's length ({len}).")));
    }
    replace_character_data(realm, n, off, count, &data);
    Ok(Value::Undefined)
}

fn cd_insert_data(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    this_character_data(realm, &this, "insertData")?;
    character_data_arguments(realm, args, 2, "insertData")?;
    cd_replace_data(realm, this, &[arg(args, 0), Value::Number(0.0), arg(args, 1)])
}

fn cd_delete_data(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    this_character_data(realm, &this, "deleteData")?;
    character_data_arguments(realm, args, 2, "deleteData")?;
    cd_replace_data(realm, this, &[arg(args, 0), arg(args, 1), Value::str("")])
}

fn cd_substring_data(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_character_data(realm, &this, "substringData")?;
    character_data_arguments(realm, args, 2, "substringData")?;
    let off = realm.to_uint32(arg(args, 0))? as usize;
    let count = realm.to_uint32(arg(args, 1))? as usize;
    let cur = with_doc(n.doc, |doc| doc.char_data(n.node).unwrap_or("").to_string());
    let units: Vec<u16> = cur.encode_utf16().collect();
    if off > units.len() {
        return Err(crate::misc::dom_exception(realm, "IndexSizeError", &format!("The offset {off} is greater than the node's length ({}).", units.len())));
    }
    let end = off + count.min(units.len() - off);
    // A DOMString slice may end between a surrogate pair. Keep its code
    // units in the JS string instead of replacing unpaired units with U+FFFD.
    Ok(Value::String(rabbithole_js::JsStr::from_units(units[off..end].to_vec())))
}

fn text_split(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "splitText")?;
    if !with_doc(n.doc, |doc| doc.is_text(n.node)) {
        return Err(realm.throw_type_error("Illegal invocation"));
    }
    if args.is_empty() {
        return Err(realm.throw_type_error("Failed to execute 'splitText' on 'Text': 1 argument required, but only 0 present."));
    }
    let off = realm.to_uint32(arg(args, 0))? as usize;
    let (old, len, parent) = with_doc(n.doc, |doc| {
        let t = doc.char_data(n.node).unwrap_or("").to_string();
        let len = t.encode_utf16().count();
        (t, len, doc.parent(n.node))
    });
    if off > len {
        return Err(crate::misc::dom_exception(realm, "IndexSizeError", &format!("The offset {off} is larger than the Text node's length.")));
    }
    let new = with_doc(n.doc, |doc| doc.split_text(n.node, off));
    let new = NodeRef { doc: n.doc, node: new };
    if let Some(p) = parent {
        record_child_list(realm, NodeRef { doc: n.doc, node: p }, vec![new], Vec::new());
    }
    record_character_data(realm, n, Some(old));
    if n.doc == 0 {
        mark_dirty();
    }
    Ok(wrap(realm, new))
}

fn text_whole(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "wholeText")?;
    let s = with_doc(n.doc, |doc| {
        let mut first = n.node;
        while let Some(p) = doc.prev_sibling(first) {
            if !doc.is_text(p) {
                break;
            }
            first = p;
        }
        let mut out = String::new();
        let mut cur = Some(first);
        while let Some(c) = cur {
            if !doc.is_text(c) {
                break;
            }
            out.push_str(doc.text(c).unwrap_or(""));
            cur = doc.next_sibling(c);
        }
        out
    });
    Ok(Value::str(&s))
}

// DocumentType

fn doctype_field(realm: &mut Realm, this: &Value, f: fn(&rabbithole_dom::DoctypeData) -> &str) -> JsResult<Value> {
    let n = this_node(realm, this, "DocumentType")?;
    Ok(Value::str(&with_doc(n.doc, |doc| match &doc.node(n.node).data {
        NodeData::Doctype(d) => f(d).to_string(),
        _ => String::new(),
    })))
}

fn pi_target(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "ProcessingInstruction")?;
    match with_doc(n.doc, |doc| doc.pi_target(n.node).map(|s| s.to_string())) {
        Some(t) => Ok(Value::str(&t)),
        None => Err(realm.throw_type_error("Illegal invocation")),
    }
}

fn doctype_name(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    doctype_field(realm, &this, |d| &d.name)
}

fn doctype_public_id(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    doctype_field(realm, &this, |d| &d.public_id)
}

fn doctype_system_id(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    doctype_field(realm, &this, |d| &d.system_id)
}

fn text_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let s = arg_str_opt(realm, args, 0)?.unwrap_or_default();
    let node = with_doc(0, |doc| doc.create_text(&s));
    Ok(wrap_main(realm, node))
}

fn comment_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let s = arg_str_opt(realm, args, 0)?.unwrap_or_default();
    let node = with_doc(0, |doc| doc.create(NodeData::Comment(s.into())));
    Ok(wrap_main(realm, node))
}

fn fragment_ctor(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let node = with_doc(0, |doc| doc.create_element("#fragment", vec![]));
    Ok(wrap_main(realm, node))
}

fn fragment_get_element_by_id(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = this_node(realm, &this, "getElementById")?;
    let id = arg_str(realm, args, 0)?;
    let found = with_doc(n.doc, |doc| doc.descendants(n.node).skip(1).find(|&d| doc.attr(d, "id") == Some(id.as_str())));
    Ok(wrap_opt(realm, n.doc, found))
}

pub(crate) fn define_hidden_method_item(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(object) = this.as_object() {
        refresh_collection(realm, object);
    }
    let i = realm.to_number(arg(args, 0))?;
    if i < 0.0 || i.is_nan() {
        return Ok(Value::Null);
    }
    let v = realm.get(this, rabbithole_js::PropertyKey::index(i as u32))?;
    Ok(if v.is_undefined() { Value::Null } else { v })
}

fn collection_named_item(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(object) = this.as_object() {
        refresh_collection(realm, object);
    }
    let name = arg_str(realm, args, 0)?;
    let v = realm.get(this, rabbithole_js::PropertyKey::str(&name))?;
    Ok(if v.is_undefined() { Value::Null } else { v })
}


/// Install Node, CharacterData, Text, Comment, DocumentFragment, NodeList,
/// HTMLCollection. Requires EventTarget to exist.
pub(crate) fn install(realm: &mut Realm) {
    let node = define_class(realm, "Node", Some("EventTarget"), illegal_ctor);
    // WebIDL constants: read-only, enumerable, non-configurable, on both
    // the interface object and its prototype.
    let consts: [(&str, f64); 18] = [
        ("ELEMENT_NODE", 1.0),
        ("ATTRIBUTE_NODE", 2.0),
        ("TEXT_NODE", 3.0),
        ("CDATA_SECTION_NODE", 4.0),
        ("ENTITY_REFERENCE_NODE", 5.0),
        ("ENTITY_NODE", 6.0),
        ("PROCESSING_INSTRUCTION_NODE", 7.0),
        ("COMMENT_NODE", 8.0),
        ("DOCUMENT_NODE", 9.0),
        ("DOCUMENT_TYPE_NODE", 10.0),
        ("DOCUMENT_FRAGMENT_NODE", 11.0),
        ("NOTATION_NODE", 12.0),
        ("DOCUMENT_POSITION_DISCONNECTED", 1.0),
        ("DOCUMENT_POSITION_PRECEDING", 2.0),
        ("DOCUMENT_POSITION_FOLLOWING", 4.0),
        ("DOCUMENT_POSITION_CONTAINS", 8.0),
        ("DOCUMENT_POSITION_CONTAINED_BY", 16.0),
        ("DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC", 32.0),
    ];
    let ctor = realm.obj(node).props.get(&rabbithole_js::PropertyKey::str("constructor")).map(|p| p.value.clone());
    for (k, v) in consts {
        realm.define_property(node, k, Value::Number(v), ENUMERABLE);
        if let Some(V::Object(c)) = ctor.as_ref().map(Value::v) {
            realm.define_property(c, k, Value::Number(v), ENUMERABLE);
        }
    }
    let acc = |realm: &mut Realm, name: &str, g: rabbithole_js::NativeFn| realm.define_accessor(node, name, Some(g), None, rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    acc(realm, "nodeType", node_read!(n_node_type));
    acc(realm, "nodeName", node_read!(n_node_name));
    acc(realm, "parentNode", n_parent_node);
    acc(realm, "parentElement", n_parent_element);
    acc(realm, "childNodes", node_read!(n_child_nodes));
    acc(realm, "firstChild", node_read!(n_first_child));
    acc(realm, "lastChild", node_read!(n_last_child));
    acc(realm, "previousSibling", node_read!(n_prev_sibling));
    acc(realm, "nextSibling", node_read!(n_next_sibling));
    acc(realm, "ownerDocument", n_owner_document);
    acc(realm, "isConnected", n_is_connected);
    acc(realm, "baseURI", node_read!(n_base_uri));
    realm.define_accessor(node, "nodeValue", Some(node_read!(n_node_value_get)), Some(n_node_value_set), rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    realm.define_accessor(node, "textContent", Some(node_read!(n_text_content_get)), Some(n_text_content_set), rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    let m = |realm: &mut Realm, name: &str, arity: u32, f: rabbithole_js::NativeFn| {
        realm.define_method(node, name, arity, f);
    };
    m(realm, "appendChild", 1, n_append_child);
    m(realm, "insertBefore", 2, n_insert_before);
    m(realm, "removeChild", 1, n_remove_child);
    m(realm, "replaceChild", 2, n_replace_child);
    m(realm, "cloneNode", 1, n_clone_node);
    m(realm, "contains", 1, n_contains);
    m(realm, "compareDocumentPosition", 1, n_compare_document_position);
    m(realm, "isEqualNode", 1, n_is_equal_node);
    m(realm, "isSameNode", 1, n_is_same_node);
    m(realm, "hasChildNodes", 0, node_read!(n_has_child_nodes));
    m(realm, "normalize", 0, n_normalize);
    m(realm, "getRootNode", 0, node_read!(n_get_root_node));
    // (lookupNamespaceURI / lookupPrefix / isDefaultNamespace: dom.js.)

    let cd = define_class(realm, "CharacterData", Some("Node"), illegal_ctor);
    install_child_node(realm, cd);
    install_non_document_type_child_node(realm, cd);
    realm.define_accessor(cd, "data", Some(cd_data_get), Some(cd_data_set), rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    realm.define_accessor(cd, "length", Some(cd_length), None, rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    realm.define_method(cd, "appendData", 1, cd_append_data);
    realm.define_method(cd, "insertData", 2, cd_insert_data);
    realm.define_method(cd, "deleteData", 2, cd_delete_data);
    realm.define_method(cd, "replaceData", 3, cd_replace_data);
    realm.define_method(cd, "substringData", 2, cd_substring_data);
    let text = define_class(realm, "Text", Some("CharacterData"), text_ctor);
    realm.define_method(text, "splitText", 1, text_split);
    realm.define_accessor(text, "wholeText", Some(text_whole), None, rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    define_class(realm, "Comment", Some("CharacterData"), comment_ctor);
    define_class(realm, "CDATASection", Some("Text"), illegal_ctor);
    let dt = define_class(realm, "DocumentType", Some("Node"), illegal_ctor);
    install_child_node(realm, dt);
    realm.define_accessor(dt, "name", Some(doctype_name), None, rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    realm.define_accessor(dt, "publicId", Some(doctype_public_id), None, rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    realm.define_accessor(dt, "systemId", Some(doctype_system_id), None, rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    let pi = define_class(realm, "ProcessingInstruction", Some("CharacterData"), illegal_ctor);
    realm.define_accessor(pi, "target", Some(pi_target), None, rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    let frag = define_class(realm, "DocumentFragment", Some("Node"), fragment_ctor);
    install_parent_node(realm, frag);
    realm.define_method(frag, "getElementById", 1, fragment_get_element_by_id);

    // NodeList / HTMLCollection prototypes inherit from Array.prototype so
    // `forEach`, iteration and `length` work; `item()` is added.
    let ap = realm.intrinsics.array_proto;
    let nl = realm.new_object_with_proto(Some(ap));
    realm.define_method(nl, "item", 1, define_hidden_method_item);
    realm.define_accessor(nl, "length", Some(collection_length), None, rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    realm.define_property(nl, rabbithole_js::realm::SYM_TO_STRING_TAG, Value::str("NodeList"), rabbithole_js::CONFIGURABLE);
    let nl_ctor = realm.new_native_constructor("NodeList", 0, illegal_ctor, nl);
    realm.define_global("NodeList", Value::Object(nl_ctor));
    state().borrow_mut().protos.insert("NodeList", nl);
    let hc = realm.new_object_with_proto(Some(ap));
    realm.define_method(hc, "item", 1, define_hidden_method_item);
    realm.define_method(hc, "namedItem", 1, collection_named_item);
    realm.define_accessor(hc, "length", Some(collection_length), None, rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
    realm.define_property(hc, rabbithole_js::realm::SYM_TO_STRING_TAG, Value::str("HTMLCollection"), rabbithole_js::CONFIGURABLE);
    let hc_ctor = realm.new_native_constructor("HTMLCollection", 0, illegal_ctor, hc);
    realm.define_global("HTMLCollection", Value::Object(hc_ctor));
    state().borrow_mut().protos.insert("HTMLCollection", hc);

    let deliver = realm.new_native_function("deliverScriptEvents", 0, deliver_script_events);
    // Only dispatches the queued load and error events (node ids held in Rust): the collector may run in the listeners.
    realm.set_gc_safe(deliver);
    realm.extra_roots.push(Value::Object(deliver));
    state().borrow_mut().protos.insert("__deliver_script_events", deliver);
}

#[cfg(test)]
mod selector_pass_tests {
    use crate::tests::{run, setup};

    #[test]
    fn nested_filtered_queries_share_ranks_and_reset_after_dom_mutation() {
        let mut html = String::from("<ul id=list>");
        for i in 0..2000 { html.push_str(&format!("<li class=item id=i{i}></li>")); }
        html.push_str("</ul>");
        let (mut env, mut host) = setup(&html);
        let out = run(&mut env, &mut host, r#"
            const list=document.getElementById('list');
            console.log(list.querySelectorAll('li:nth-child(odd of :nth-child(odd of .item))').length);
            console.log(list.querySelector('li:nth-child(1 of .item)').id);
            document.getElementById('i0').className='';
            const next=list.querySelector('li:nth-child(1 of .item)');
            console.log(next.id,next.matches('li:nth-child(1 of .item)'),next.closest('ul:nth-child(1 of ul)')===list);
        "#);
        assert_eq!(out, ["500", "i0", "i1 true true"]);
        assert!(env.errors().is_empty(), "{:?}", env.errors());
    }

    #[test]
    fn form_selector_apis_preserve_ordinary_filters_and_closest() {
        let (mut env, mut host) = setup("<form id=form><input id=email type=email required><input type=hidden><input disabled><button disabled></button></form>");
        let out = run(&mut env, &mut host, r#"
            const form=document.getElementById('form');
            const fields=form.querySelectorAll('input:not([type=hidden]):not(:disabled)');
            console.log(fields.length,fields[0].id,fields[0].closest('form')===form);
            console.log(fields[0].matches(':is(input,button):not(:disabled)'));
        "#);
        assert_eq!(out, ["1 email true", "true"]);
        assert!(env.errors().is_empty(), "{:?}", env.errors());
    }

    #[test]
    fn indexed_queries_follow_attribute_and_tree_changes() {
        let mut html = String::from("<ul id=list>");
        for i in 0..50 { html.push_str(&format!("<li data-id={i} class='item c{i}'><input class=toggle></li>")); }
        html.push_str("</ul><template><p id=t data-id=7></p></template><div id=host></div>");
        let (mut env, mut host) = setup(&html);
        let out = run(&mut env, &mut host, r#"
            const q = (s, r = document) => { const e = r.querySelector(s); return e ? (e.id || e.dataset.id || e.tagName) : 'null'; };
            const list = document.getElementById('list');
            console.log(q('[data-id="7"]'), q('li[data-id="7"].c7'), q('li[data-id="7"].c8'), q('.c3'), q('#t'));
            // Attribute changes, removal and insertion.
            const li = document.querySelector('[data-id="7"]');
            li.setAttribute('data-id', 'x');
            console.log(q('[data-id="7"]'), q('[data-id="x"]'));
            li.remove();
            console.log(q('[data-id="x"]'), q('[data-id="x"]', li));
            list.insertBefore(li, list.firstChild);
            console.log(document.querySelectorAll('.item')[0] === li, q('[data-id="x"]'));
            // Elements created later and inserted through innerHTML.
            const n = document.createElement('li'); n.id = 'late'; n.className = 'item fresh';
            console.log(document.getElementById('late'), q('.fresh'));
            list.append(n);
            console.log(document.getElementById('late') === n, q('.fresh'));
            list.insertAdjacentHTML('afterbegin', '<li id=html class=fresh data-id=y></li>');
            console.log(q('.fresh'), q('[data-id="y"]'), document.querySelectorAll('.fresh').length);
            // Duplicate ids: first in tree order.
            n.id = 'html';
            console.log(document.getElementById('html').className, document.querySelectorAll('#html').length);
            document.getElementById('html').removeAttribute('id');
            console.log(document.getElementById('html') === n);
            // Class changes and scoped queries.
            li.className = 'other';
            console.log(q('.other'), q('.other', list), q('.other', n), list.querySelectorAll('.item').length);
            // Shadow trees are not in the document's results.
            const root = document.getElementById('host').attachShadow({mode: 'open'});
            root.innerHTML = '<span id=s class=fresh data-id=z></span>';
            console.log(document.getElementById('s'), q('[data-id="z"]'), q('[data-id="z"]', root), root.querySelectorAll('.fresh').length);
            // Selector lists merge in tree order.
            console.log([...document.querySelectorAll('[data-id="3"], #list > [data-id="1"]')].map(e => e.dataset.id).join());
            console.log(document.getElementsByClassName('fresh').length, document.getElementsByClassName('item c3')[0].dataset.id, document.getElementsByClassName('c3 other').length);
        "#);
        assert_eq!(out, [
            "7 7 null 3 null",
            "null x",
            "null null",
            "true x",
            "null null",
            "true late",
            "html html 2",
            "fresh 2",
            "true",
            "x x null 50",
            "null null s 1",
            "1,3",
            "2 3 0",
        ]);
        assert!(env.errors().is_empty(), "{:?}", env.errors());
    }
}

fn mixin_acc(realm: &mut Realm, p: ObjectId, name: &str, g: rabbithole_js::NativeFn) {
    realm.define_accessor(p, name, Some(g), None, rabbithole_js::CONFIGURABLE | rabbithole_js::ENUMERABLE);
}

/// The ParentNode mixin (DOM §4.2.6): Document, DocumentFragment, Element.
/// Kept off `Node.prototype`, where feature tests such as
/// `Node.prototype.lastElementChild === null` must not hit a getter.
pub(crate) fn install_parent_node(realm: &mut Realm, p: ObjectId) {
    mixin_acc(realm, p, "children", node_read!(n_children));
    mixin_acc(realm, p, "firstElementChild", node_read!(n_first_element_child));
    mixin_acc(realm, p, "lastElementChild", node_read!(n_last_element_child));
    mixin_acc(realm, p, "childElementCount", node_read!(n_child_element_count));
    realm.define_method(p, "prepend", 0, n_prepend);
    realm.define_method(p, "append", 0, n_append);
    realm.define_method(p, "replaceChildren", 0, n_replace_children);
    realm.define_method(p, "moveBefore", 2, n_move_before);
    realm.define_method(p, "querySelector", 1, n_query_selector);
    realm.define_method(p, "querySelectorAll", 1, n_query_selector_all);
}

/// The ChildNode mixin (DOM §4.2.8): DocumentType, Element, CharacterData.
pub(crate) fn install_child_node(realm: &mut Realm, p: ObjectId) {
    realm.define_method(p, "before", 0, n_before);
    realm.define_method(p, "after", 0, n_after);
    realm.define_method(p, "replaceWith", 0, n_replace_with);
    realm.define_method(p, "remove", 0, n_remove);
}

/// NonDocumentTypeChildNode (DOM §4.2.7): Element, CharacterData.
pub(crate) fn install_non_document_type_child_node(realm: &mut Realm, p: ObjectId) {
    mixin_acc(realm, p, "previousElementSibling", node_read!(n_prev_element_sibling));
    mixin_acc(realm, p, "nextElementSibling", node_read!(n_next_element_sibling));
}

/// getElementsByTagName / NS / ClassName: Document and Element.
pub(crate) fn install_get_elements_by(realm: &mut Realm, p: ObjectId) {
    realm.define_method(p, "getElementsByTagName", 1, n_get_elements_by_tag_name);
    realm.define_method(p, "getElementsByTagNameNS", 2, n_get_elements_by_tag_name_ns);
    realm.define_method(p, "getElementsByClassName", 1, n_get_elements_by_class_name);
}

#[cfg(test)]
mod live_collection_tests {
    use crate::tests::{run, setup};

    fn check(html: &str, script: &str, expected: &[&str]) {
        let (mut env, mut host) = setup(html);
        let out = run(&mut env, &mut host, script);
        assert_eq!(out, expected);
        assert!(env.errors().is_empty(), "{:?}", env.errors());
    }

    #[test]
    fn class_name_collection_follows_removal_insertion_and_class_changes() {
        check("", r#"
            const d = document.createElement('div'); document.body.appendChild(d);
            d.innerHTML = '<p class=x></p><p class=x></p>';
            const c = d.getElementsByClassName('x');
            console.log(c.length);
            d.removeChild(d.firstChild);
            console.log(c.length);
            d.appendChild(document.createElement('p')).className = 'x y';
            console.log(c.length, c[1].className);
            c[0].className = '';
            console.log(c.length, c.item(0).className, c.item(5));
            c[0].classList.remove('x');
            console.log(c.length);
            d.firstChild.classList.add('x');
            console.log(c.length);
            d.innerHTML = '<i class=x></i><b class="x"></b><b></b>';
            console.log(c.length, c[0].tagName, c[1].tagName);
            d.innerHTML = '';
            console.log(c.length, c.item(0), c[0]);
        "#, &["2", "1", "2 x y", "1 x y null", "0", "1", "2 I B", "0 null undefined"]);
    }

    #[test]
    fn removal_loop_terminates() {
        check("", r#"
            const d = document.createElement('div'); document.body.appendChild(d);
            d.innerHTML = '<p class=x></p>'.repeat(50);
            const c = d.getElementsByClassName('x');
            let n = 0;
            while (c.length) { c[0].remove(); n++; }
            console.log(n, d.childNodes.length);
            document.body.innerHTML = '<p class=x></p><p class=x></p><p class=x></p>';
            let m = 0;
            for (let b = document.getElementsByClassName('x'); b.length > 0;) { b[0].remove(); m++; }
            console.log(m);
        "#, &["50 0", "3"]);
    }

    #[test]
    fn detached_roots_and_template_content() {
        check("", r#"
            const root = document.createElement('div');
            const c = root.getElementsByTagName('span');
            console.log(c.length);
            root.innerHTML = '<span></span><div><span></span></div>';
            console.log(c.length);
            root.firstChild.remove();
            console.log(c.length);
            const t = document.createElement('template');
            t.innerHTML = '<div><span class=k></span></div>';
            const tr = t.content.firstChild;
            const tc = tr.getElementsByClassName('k');
            console.log(tc.length);
            tr.firstChild.remove();
            console.log(tc.length);
            tr.appendChild(document.createElement('b')).className = 'k';
            console.log(tc.length);
            const other = document.implementation.createHTMLDocument('x');
            const oc = other.getElementsByTagName('em');
            other.body.appendChild(other.createElement('em'));
            console.log(oc.length);
            other.body.innerHTML = '';
            console.log(oc.length);
        "#, &["0", "2", "1", "1", "0", "1", "1", "0"]);
    }

    #[test]
    fn tag_name_and_namespace_variants_are_live() {
        check("", r#"
            const d = document.createElement('div'); document.body.appendChild(d);
            const byTag = d.getElementsByTagName('A');
            const all = d.getElementsByTagName('*');
            const bySvg = d.getElementsByTagNameNS('http://www.w3.org/2000/svg', 'circle');
            const docTag = document.getElementsByTagName('a');
            console.log(byTag.length, all.length, bySvg.length, docTag.length);
            d.innerHTML = '<a></a><svg><circle></circle></svg>';
            console.log(byTag.length, all.length, bySvg.length, docTag.length);
            d.querySelector('circle').remove();
            d.firstChild.remove();
            console.log(byTag.length, all.length, bySvg.length, docTag.length);
        "#, &["0 0 0 0", "1 3 1 1", "0 1 0 0"]);
    }

    #[test]
    fn item_named_item_iteration_and_children_are_live() {
        check("", r#"
            const d = document.createElement('div'); document.body.appendChild(d);
            d.innerHTML = '<p id=a class=x></p><p name=b class=x></p>';
            const c = d.getElementsByClassName('x');
            console.log(c.namedItem('a') === d.firstChild, c.namedItem('b') === d.lastChild, c.a === d.firstChild);
            d.firstChild.remove();
            console.log(c.namedItem('a'), c.namedItem('b') === d.firstChild);
            d.insertAdjacentHTML('beforeend', '<p class=x id=z></p>');
            console.log([...c].map(e => e.id || e.getAttribute('name')).join());
            const ids = [];
            for (const e of c) ids.push(e.id || 'n');
            console.log(ids.join(), Array.from(c).length);
            c.forEach((e, i) => { if (i === 0) e.remove(); });
            console.log(c.item(0).id, c.length);
            const kids = d.children;
            console.log(kids.length);
            d.appendChild(document.createElement('i'));
            console.log(kids.length, kids.item(kids.length - 1).tagName);
            d.textContent = '';
            console.log(kids.length, d.children === d.children);
        "#, &["true true true", "null true", "b,z", "n,z 2", "z 1", "1", "2 I", "0 false"]);
    }

    /// Micro-benchmark, run by hand: `cargo test --release -p rabbithole-script bench_live_collections -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_live_collections() {
        let (mut env, mut host) = setup("<div></div><div></div><div></div><div></div><div></div><span></span>");
        let out = run(&mut env, &mut host, r#"
            let t = Date.now(), x = 0;
            for (let i = 0; i < 100000; i++) { const c = document.getElementsByTagName('div'); x += c.length; x += c[0] ? 1 : 0; }
            console.log('no-mutation ms', Date.now() - t);
            const holder = document.createElement('div'); document.body.appendChild(holder);
            t = Date.now();
            for (let i = 0; i < 100000; i++) { holder.setAttribute('data-i', i); const c = document.getElementsByTagName('div'); x += c.length; x += c[0] ? 1 : 0; }
            console.log('mutation ms', Date.now() - t);
            const held = document.getElementsByTagName('div');
            t = Date.now();
            for (let i = 0; i < 100000; i++) { holder.setAttribute('data-i', i); x += held.length; }
            console.log('held+mutation ms', Date.now() - t);
            t = Date.now();
            for (let i = 0; i < 100000; i++) { x += held.length; }
            console.log('held no-mutation ms', Date.now() - t);
        "#);
        println!("{out:?}");
    }
}
