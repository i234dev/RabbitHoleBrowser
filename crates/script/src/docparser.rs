//! Script-created parsers: `document.open()` / `write()` / `writeln()` /
//! `close()` (HTML §8.4) with a re-entrant, incremental HTML parser
//! ([`rabbithole_html::Parser`]) working on the live document.
//!
//! Written markup is inserted at the parser's insertion point and parsed
//! right away; a `</script>` pauses the parser, the script runs (its own
//! `document.write` calls nest: they insert at the insertion point just
//! after the script and are parsed before the rest), then parsing goes on.
//! External classic scripts are parser-blocking: when one is reached in a
//! nested write it becomes the pending parsing-blocking script, run by the
//! outermost invocation once the writing script returns. When the end of
//! the stream is reached, "the end" runs: deferred scripts, then
//! `DOMContentLoaded` and `load` as tasks, and a frame's `<iframe>` fires
//! `load` in its parent.
//!
//! Documents of same-origin child frames are written through their own
//! realm (scripts in them run there), see [`crate::FrameCall::Document`].
//!
//! The engine's load-time document is already a parsed snapshot. Its
//! running scripts use a live incremental fragment parser anchored once
//! before the original following sibling. This preserves tokens, open
//! elements and nested insertion points between writes, without replacing
//! the snapshot or firing a second document loading lifecycle.

use std::cell::RefCell;
use std::rc::Rc;

use rabbithole_dom::{Document, NodeData, NodeId};
use rabbithole_html::{ParseStatus, ParsedAdoption, ParsedNode, Parser};
use rabbithole_js::{JsResult, Realm, Value};
use rabbithole_net::Url;

use crate::env::with_env;
use crate::host::{frame_id_of, mark_dirty, state, with_doc, NodeRef};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParserKind {
    ScriptCreated,
    Snapshot,
}

/// The active writing parser of one document of this realm.
pub(crate) struct ActiveParser {
    parser: Parser,
    kind: ParserKind,
    /// The parser's script nesting level.
    nesting: u32,
    /// External parser-blocking script waiting to run (a nested write
    /// reached it).
    pending_blocking: Option<NodeId>,
    /// Scripts that run when parsing finishes (`defer`, modules).
    deferred: Vec<NodeId>,
}

type Shared = Rc<RefCell<ActiveParser>>;

fn parser_of(d: u32) -> Option<Shared> {
    state().borrow().doc_parsers.get(&d).cloned()
}

fn is_html_doc(d: u32) -> bool {
    with_doc(d, |doc| doc.is_html)
}

fn check_dynamic_markup(realm: &mut Realm, d: u32, method: &str) -> JsResult<()> {
    if !is_html_doc(d) {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", &format!("Failed to execute '{method}' on 'Document': Only HTML documents support {method}().")));
    }
    if state().borrow().throw_on_dynamic_markup > 0 {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", &format!("Failed to execute '{method}' on 'Document': {method}() is not allowed while a custom element constructor runs.")));
    }
    Ok(())
}

/// Run `op` on a same-origin frame's document in that frame's realm.
/// None when that realm cannot run it (the caller parses here instead,
/// without running scripts).
fn in_frame(realm: &mut Realm, d: u32, op: crate::DocumentOp) -> Option<JsResult<()>> {
    let id = frame_id_of(d)?;
    match crate::frames::call_frame(id, crate::FrameCall::Document { op })? {
        crate::FrameReply::Error(msg) => {
            let (name, message) = msg.split_once(": ").unwrap_or(("InvalidStateError", msg.as_str()));
            Some(Err(crate::misc::dom_exception(realm, name, message)))
        }
        _ => Some(Ok(())),
    }
}

/// A frame realm's side of [`in_frame`]: errors as "Name: message".
pub(crate) fn foreign_op(realm: &mut Realm, op: crate::DocumentOp) -> crate::FrameReply {
    let r = match op {
        crate::DocumentOp::Open(url) => open_with_url(realm, 0, url),
        crate::DocumentOp::Write(text, url) => write_with_url(realm, 0, &text, url),
        crate::DocumentOp::Close => close(realm, 0),
    };
    match r {
        Ok(()) => {
            crate::shadow::flush(realm);
            crate::FrameReply::Undefined
        }
        Err(ev) => {
            let name = realm.get_str(ev.clone(), "name").ok().map(|v| realm.to_rust_string(v).unwrap_or_default()).unwrap_or_default();
            let message = realm.get_str(ev, "message").ok().map(|v| realm.to_rust_string(v).unwrap_or_default()).unwrap_or_default();
            crate::FrameReply::Error(format!("{}: {message}", if name.is_empty() { "Error" } else { &name }))
        }
    }
}

/// A different entry document supplies its URL without a fragment. Its
/// identity and URL must be captured before a possible realm bridge.
fn entry_url_for_open(realm: &mut Realm, d: u32) -> Option<Url> {
    let identity = crate::host::in_entry_realm(realm, || with_env(|env| env.doc().live_point_identity()));
    if with_doc(d, |doc| identity.is_for_live_points(doc)) {
        return None;
    }
    crate::host::in_entry_realm(realm, || {
        Url::parse_absolute(&crate::window::current_href()).map(|url| url.without_fragment())
    })
}

/// `document.open()` (HTML §8.4.1 "document open steps").
pub(crate) fn open(realm: &mut Realm, d: u32) -> JsResult<()> {
    let url = entry_url_for_open(realm, d);
    open_with_url(realm, d, url)
}

fn open_with_url(realm: &mut Realm, d: u32, url: Option<Url>) -> JsResult<()> {
    let frame = frame_id_of(d);
    if frame.is_some() {
        // Listeners this realm added to the frame's nodes go too (the
        // frame's realm erases its own).
        if check_dynamic_markup(realm, d, "open").is_ok() {
            crate::events::erase_listeners_and_handlers(realm, d);
        }
        if let Some(r) = in_frame(realm, d, crate::DocumentOp::Open(url.clone())) {
            return r;
        }
    }
    check_dynamic_markup(realm, d, "open")?;
    // Called by a script the parser runs: nothing to do.
    if let Some(ap) = parser_of(d) {
        if ap.borrow().nesting > 0 {
            return Ok(());
        }
    }
    // The page's own load-time parse (the engine parses the page before
    // running its scripts): opening it is a no-op.
    if d == 0 && state().borrow().loading {
        return Ok(());
    }
    if let Some(ap) = state().borrow_mut().doc_parsers.remove(&d) {
        ap.borrow_mut().parser.abort();
    }
    crate::events::erase_listeners_and_handlers(realm, d);
    if d == 0 {
        // (What the user freed was the document before.)
        let st = state();
        let mut st = st.borrow_mut();
        st.yielding.clear();
        st.touch_owned = false;
    }
    with_doc(d, |doc| doc.replace_identity());
    let root = NodeRef { doc: d, node: Document::ROOT };
    let removed = crate::node::children_of(root);
    with_doc(d, |doc| doc.clear_children(Document::ROOT));
    crate::node::record_child_list(realm, root, Vec::new(), removed);
    if let Some(url) = url.filter(|_| d == 0 || frame.is_some()) {
        if with_env(|env| env.document_open_url_changed(frame, &url)) && d == 0 {
            crate::window::record_document_open_url(realm, &url);
        }
    }
    let allow_dsd = with_doc(d, |doc| doc.allow_declarative_shadow_roots);
    let mut parser = Parser::new_with_options(scripting(d), allow_dsd);
    parser.set_insertion_point_at_end();
    let ap = Rc::new(RefCell::new(ActiveParser { parser, kind: ParserKind::ScriptCreated, nesting: 0, pending_blocking: None, deferred: Vec::new() }));
    state().borrow_mut().doc_parsers.insert(d, ap);
    if d == 0 {
        state().borrow_mut().ready_state = "loading";
        with_env(|env| env.document_load_started());
        mark_dirty();
    }
    Ok(())
}

fn scripting(d: u32) -> bool {
    d == 0
}

/// Adapt the engine's pre-parsed load-time snapshot to the same live
/// writer used by script-created parsers. In particular, `before` is
/// captured once: recomputing nextSibling after every write prepends the
/// next call before the previous call's nodes.
fn open_snapshot() {
    let current = state().borrow().current_script;
    let context = with_doc(0, |doc| {
        let place = current.filter(|n| n.doc == 0).and_then(|n| {
            doc.parent(n.node).map(|parent| (parent, doc.next_sibling(n.node)))
        }).or_else(|| doc.body().map(|body| (body, None)))?;
        let e = doc.element(place.0)?;
        let form = doc.ancestor_or_self(place.0, |n| doc.element(n).is_some_and(|e| e.tag == "form" && e.ns == rabbithole_dom::Namespace::Html));
        Some((place.0, place.1, e.tag.clone(), e.ns.clone(), form))
    });
    let Some((parent, before, tag, ns, form)) = context else { return };
    // What scripts in the <head> write for the body goes before the content
    // the page has there, in the order of the scripts.
    let in_head = with_doc(0, |doc| doc.head() == Some(parent)).then(|| {
        let known = state().borrow().head_writes_before;
        with_doc(0, |doc| {
            let body = doc.body().filter(|&body| doc.is_element(body, "body"))?;
            let before = known.filter(|at| at.is_none_or(|n| doc.parent(n) == Some(body))).unwrap_or_else(|| doc.first_child(body));
            Some((body, before))
        })
    }).flatten();
    let allow_dsd = with_doc(0, |doc| doc.allow_declarative_shadow_roots);
    let mut parser = Parser::new_fragment(parent, &tag, ns, parent, before, form, true, allow_dsd);
    parser.set_pause_on_scripts(true);
    parser.set_merge_following_text(true);
    if let Some((body, before)) = in_head {
        state().borrow_mut().head_writes_before = Some(before);
        parser.set_written_head(body, before);
    }
    parser.set_insertion_point_at_end();
    // The engine's outer script is already executing. A written external
    // blocking script must wait until that script and its checkpoint end.
    let ap = ActiveParser { parser, kind: ParserKind::Snapshot, nesting: 1, pending_blocking: None, deferred: Vec::new() };
    state().borrow_mut().doc_parsers.insert(0, Rc::new(RefCell::new(ap)));
}

/// `document.write(text)` (HTML §8.4.3 "document write steps").
pub(crate) fn write(realm: &mut Realm, d: u32, text: &str) -> JsResult<()> {
    let url = if frame_id_of(d).is_some() || !has_insertion_point(d) {
        entry_url_for_open(realm, d)
    } else {
        None
    };
    write_with_url(realm, d, text, url)
}

fn write_with_url(realm: &mut Realm, d: u32, text: &str, url: Option<Url>) -> JsResult<()> {
    if frame_id_of(d).is_some() {
        if let Some(r) = in_frame(realm, d, crate::DocumentOp::Write(text.to_string(), url.clone())) {
            return r;
        }
    }
    check_dynamic_markup(realm, d, "write")?;
    let ignore_destructive_write = d == 0 && {
        let host = state();
        let host = host.borrow();
        host.running_module_script || host.running_async_script
    };
    if ignore_destructive_write && !has_insertion_point(d) {
        return Ok(());
    }
    let mut ap = parser_of(d);
    if ap.is_none() && d == 0 && state().borrow().loading {
        open_snapshot();
        ap = parser_of(d);
    }
    if ap.as_ref().map(|a| a.borrow().parser.insertion_point().is_none()).unwrap_or(true) {
        open_with_url(realm, d, url)?;
        ap = parser_of(d);
    }
    let Some(ap) = ap else { return Ok(()) };
    ap.borrow_mut().parser.write(text);
    if ap.borrow().pending_blocking.is_none() {
        pump(realm, d, &ap);
    }
    Ok(())
}

/// `document.close()` (HTML §8.4.2).
pub(crate) fn close(realm: &mut Realm, d: u32) -> JsResult<()> {
    if frame_id_of(d).is_some() {
        if let Some(r) = in_frame(realm, d, crate::DocumentOp::Close) {
            return r;
        }
    }
    check_dynamic_markup(realm, d, "close")?;
    let Some(ap) = parser_of(d) else { return Ok(()) };
    // Only document.open-created parsers are closed by document.close.
    // Closing the snapshot here would discard the running outer script's
    // persistent insertion point before its following write.
    if ap.borrow().kind != ParserKind::ScriptCreated {
        return Ok(());
    }
    ap.borrow_mut().parser.close();
    if ap.borrow().pending_blocking.is_none() {
        pump(realm, d, &ap);
    }
    Ok(())
}

/// Is `d` being written by a script-created parser right now (its
/// insertion point is defined)?
pub(crate) fn has_insertion_point(d: u32) -> bool {
    parser_of(d).map(|a| a.borrow().parser.insertion_point().is_some()).unwrap_or(false)
}

/// The engine's outer script and its microtask checkpoint have ended.
/// Complete only its snapshot writer; document.open streams remain open
/// across checkpoints until their explicit document.close().
pub(crate) fn finish_snapshot(realm: &mut Realm) -> bool {
    let Some(ap) = parser_of(0) else { return false };
    {
        let mut a = ap.borrow_mut();
        if a.kind != ParserKind::Snapshot || a.nesting != 1 {
            return false;
        }
        a.nesting = 0;
        a.parser.close();
    }
    pump(realm, 0, &ap);
    true
}

/// Run the parser until it needs input, or the stream ends.
fn pump(realm: &mut Realm, d: u32, ap: &Shared) {
    loop {
        let pending = {
            let mut a = ap.borrow_mut();
            if a.nesting == 0 { a.pending_blocking.take() } else { None }
        };
        if let Some(node) = pending {
            run_parser_script(realm, d, ap, node);
            continue;
        }
        if ap.borrow().pending_blocking.is_some() {
            break;
        }
        let should_construct: Option<fn(&Document, NodeId) -> bool> =
            (d == 0 && crate::shadow::any_definitions()).then_some(crate::shadow::parser_constructs_element);
        let mut slice = run_slice(realm, d, &mut ap.borrow_mut().parser, should_construct);
        let status = slice.status;
        replay_adoptions(realm, std::mem::take(&mut slice.adoptions));
        if let ParseStatus::CustomElement(node) = status {
            crate::shadow::parser_construct_element(realm, node);
        }
        after_parse_slice(realm, d, &slice);
        match status {
            ParseStatus::CustomElement(_) => crate::shadow::drain_ce_reactions(realm),
            ParseStatus::NeedInput => break,
            ParseStatus::Script(node) => {
                if ap.borrow().kind == ParserKind::Snapshot {
                    // HTML fragment parsing normally marks scripts as
                    // already started. This fragment represents parser
                    // input, so its script is parser-inserted instead.
                    with_doc(d, |doc| doc.script_started.remove(&node));
                }
                let kind = classify(d, node);
                match kind {
                    ScriptKind::Ignore => {
                        state().borrow_mut().ran_scripts.insert(node);
                    }
                    ScriptKind::Deferred => {
                        ap.borrow_mut().deferred.push(node);
                    }
                    ScriptKind::Async => crate::node::run_script_element_parser_async(realm, NodeRef { doc: d, node }),
                    ScriptKind::Blocking if ap.borrow().nesting > 0 => {
                        // Run by the outermost invocation, after the
                        // script that wrote it returns.
                        ap.borrow_mut().pending_blocking = Some(node);
                        break;
                    }
                    ScriptKind::Inline | ScriptKind::Blocking => run_parser_script(realm, d, ap, node),
                }
                // The next iteration either drains a pending blocker
                // at nesting zero, or leaves it for the outer script.
            }
            ParseStatus::Finished => {
                finish(realm, d, ap);
                break;
            }
        }
    }
}

/// Execute a parser-inserted script with the insertion point just after
/// it and the script nesting level raised.
fn run_parser_script(realm: &mut Realm, d: u32, ap: &Shared, node: NodeId) {
    {
        let mut a = ap.borrow_mut();
        a.parser.push_insertion_point_here();
        a.nesting += 1;
    }
    crate::node::run_script_element_sync(realm, NodeRef { doc: d, node });
    let mut a = ap.borrow_mut();
    a.nesting -= 1;
    a.parser.pop_insertion_point();
}

enum ScriptKind {
    Ignore,
    Inline,
    Blocking,
    Async,
    Deferred,
}

fn classify(d: u32, node: NodeId) -> ScriptKind {
    with_doc(d, |doc| {
        let ty = crate::node::script_block_type(doc.attr(node, "type"), doc.attr(node, "language"));
        let module = ty == crate::node::ScriptBlockType::Module;
        let classic = ty == crate::node::ScriptBlockType::Classic;
        if !(module || classic) || (classic && doc.attr(node, "nomodule").is_some()) {
            return ScriptKind::Ignore;
        }
        let src = doc.attr(node, "src").is_some();
        let is_async = doc.attr(node, "async").is_some();
        if module {
            return if is_async { ScriptKind::Async } else { ScriptKind::Deferred };
        }
        if !src {
            return ScriptKind::Inline;
        }
        if is_async {
            ScriptKind::Async
        } else if doc.attr(node, "defer").is_some() {
            ScriptKind::Deferred
        } else {
            ScriptKind::Blocking
        }
    })
}

/// Nodes the parser created in the last slice: custom element reactions
/// and mutation records for the ones it inserted under existing nodes.
fn parse_node_counts(document: u32) -> (usize, usize) {
    let (main, inert) = with_doc(document, |doc| (doc.node_count(), doc.associated_template_document()));
    (main, inert.map(|doc| doc.read(Document::node_count)).unwrap_or(0))
}

/// Parser-created nodes the Sanitizer API looks at: elements, comments and
/// processing instructions (not text).
fn sanitizable(doc: &rabbithole_dom::Document, node: rabbithole_dom::NodeId) -> bool {
    match &doc.node(node).data {
        rabbithole_dom::NodeData::Element(el) => !el.tag.starts_with('#'),
        rabbithole_dom::NodeData::Comment(_) => true,
        _ => false,
    }
}

fn resolve_parsed_nodes(realm: &Realm, document: u32, created: &[ParsedNode]) -> Vec<NodeRef> {
    let inert = created.iter().any(|node| matches!(node, ParsedNode::Template(_))).then(|| {
        let handle = with_doc(document, |doc| doc.associated_template_document()).expect("template parser arena");
        crate::AuxiliaryDocument::from(handle).local_id()
    });
    created.iter().map(|node| match node {
        ParsedNode::Document(node) => NodeRef { doc: document, node: *node },
        ParsedNode::Template(node) => NodeRef { doc: inert.expect("template parser arena"), node: *node },
        ParsedNode::External(node) => crate::host::resolve_node_location(realm, &node.location()).expect("external parser arena"),
    }).collect()
}

struct ParseSlice {
    status: ParseStatus,
    before: (usize, usize),
    after: usize,
    external_floors: Vec<(u32, usize)>,
    created: Vec<ParsedNode>,
    adoptions: Vec<ParsedAdoption>,
}

#[derive(Default)]
struct LentParserDocuments {
    from: Vec<(u32, usize)>,
    documents: Vec<Document>,
}

impl Drop for LentParserDocuments {
    fn drop(&mut self) {
        for ((key, _), document) in self.from.iter().copied().zip(self.documents.drain(..)) {
            with_doc(key, |slot| *slot = document);
        }
    }
}

fn run_slice(realm: &Realm, d: u32, parser: &mut Parser, should_construct: Option<fn(&Document, NodeId) -> bool>) -> ParseSlice {
    let before = parse_node_counts(d);
    let linked: Vec<_> = parser.referenced_locations().collect();
    let mut lent = LentParserDocuments::default();
    if !linked.is_empty() {
        let (primary, inert) = with_doc(d, |doc| (doc.live_point_identity(), doc.associated_template_document()));
        let inert = inert.map(|doc| doc.write(Document::live_point_identity));
        let mut keys = Vec::new();
        for location in linked {
            if location.document == primary || inert.as_ref() == Some(&location.document) {
                continue;
            }
            if let Some(node) = crate::host::resolve_node_location(realm, &location) {
                if !keys.contains(&node.doc) {
                    keys.push(node.doc);
                }
            }
        }
        for key in keys {
            let document = with_doc(key, Document::lend_to_parser);
            lent.from.push((key, document.node_count()));
            lent.documents.push(document);
        }
    }
    parser.track_created_nodes();
    let status = with_doc(d, |doc| parser.run_with_arenas(doc, &mut lent.documents, should_construct));
    let external_floors = lent.from.clone();
    drop(lent);
    let after = with_doc(d, |doc| doc.node_count());
    ParseSlice {
        status, before, after, external_floors,
        created: parser.take_created_nodes(),
        adoptions: parser.take_adoptions(),
    }
}

fn replay_adoptions(realm: &mut Realm, adoptions: Vec<ParsedAdoption>) {
    for adoption in adoptions {
        let source = crate::host::resolve_node_location(realm, &adoption.source).expect("source parser arena");
        let parent = crate::host::resolve_node_location(realm, &adoption.target_parent).expect("destination parser arena");
        if let Some((old, previous, next)) = adoption.source_parent {
            crate::node::record_child_list_at(realm, NodeRef { doc: source.doc, node: old }, Vec::new(), vec![source], Some((previous, next)));
        }
        let moved_from_frame = adoption.was_connected && frame_id_of(source.doc).is_some() && crate::agent::multi_realm(realm);
        let inserted = crate::node::finish_adoption(realm, source, parent.doc, adoption.tree, moved_from_frame);
        if with_doc(parent.doc, |doc| doc.parent(inserted.node)) == Some(parent.node) {
            crate::node::record_child_list(realm, parent, vec![inserted], Vec::new());
            if parent.doc == 0 {
                mark_dirty();
            }
        }
    }
}

fn after_parse_slice(realm: &mut Realm, d: u32, slice: &ParseSlice) {
    if slice.created.iter().any(|node| !matches!(node, ParsedNode::Document(_))) {
        let mut groups: Vec<(NodeRef, Vec<NodeRef>)> = Vec::new();
        let inert = slice.created.iter().any(|node| matches!(node, ParsedNode::Template(_))).then(|| {
            let handle = with_doc(d, |doc| doc.associated_template_document()).expect("template parser arena");
            crate::AuxiliaryDocument::from(handle).local_id()
        });
        for node in resolve_parsed_nodes(realm, d, &slice.created) {
            let floor = if node.doc == d {
                slice.before.0
            } else if inert == Some(node.doc) {
                slice.before.1
            } else {
                slice.external_floors.iter().find(|(doc, _)| *doc == node.doc).map(|(_, floor)| *floor).unwrap_or(0)
            };
            let Some(parent) = with_doc(node.doc, |doc| doc.parent(node.node)).filter(|&parent| parent < floor) else { continue };
            let parent = NodeRef { doc: node.doc, node: parent };
            match groups.last_mut() {
                Some((p, children)) if *p == parent => children.push(node),
                _ => groups.push((parent, vec![node])),
            }
        }
        if groups.iter().any(|(parent, _)| parent.doc == 0) {
            mark_dirty();
        }
        for (parent, children) in groups {
            crate::node::record_child_list(realm, parent, children, Vec::new());
        }
        return;
    }
    let before = slice.before.0;
    let after = slice.after;
    let groups: Vec<(NodeId, Vec<NodeId>)> = with_doc(d, |doc| {
        let mut groups: Vec<(NodeId, Vec<NodeId>)> = Vec::new();
        for n in before..after {
            if matches!(doc.node(n).data, NodeData::Document) {
                continue;
            }
            let Some(p) = doc.parent(n) else { continue };
            if p >= before {
                continue;
            }
            match groups.last_mut() {
                Some((gp, kids)) if *gp == p => kids.push(n),
                _ => groups.push((p, vec![n])),
            }
        }
        groups
    });
    if groups.is_empty() {
        return;
    }
    for (p, kids) in groups {
        let added = kids.into_iter().map(|node| NodeRef { doc: d, node }).collect();
        crate::node::record_child_list(realm, NodeRef { doc: d, node: p }, added, Vec::new());
    }
    if d == 0 {
        mark_dirty();
    }
}

/// "The end" (HTML §13.2.7) for a script-created parser.
fn finish(realm: &mut Realm, d: u32, ap: &Shared) {
    let kind = ap.borrow().kind;
    let deferred = std::mem::take(&mut ap.borrow_mut().deferred);
    {
        let st = state();
        let mut st = st.borrow_mut();
        if st.doc_parsers.get(&d).map(|a| Rc::ptr_eq(a, ap)).unwrap_or(false) {
            st.doc_parsers.remove(&d);
        }
    }
    if d != 0 {
        return;
    }
    if kind == ParserKind::ScriptCreated {
        state().borrow_mut().ready_state = "interactive";
        crate::events::dispatch(realm, crate::host::TargetKey::Node(NodeRef::main(Document::ROOT)), "readystatechange", crate::EventInit::simple(false, false), true);
    }
    for s in deferred {
        crate::node::run_script_element_sync(realm, NodeRef { doc: d, node: s });
    }
    if kind == ParserKind::ScriptCreated {
        crate::window::queue_task(realm, "DOMContentLoaded", task_dom_content_loaded);
    }
}

fn task_dom_content_loaded(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    crate::events::dispatch(realm, crate::host::TargetKey::Node(NodeRef::main(Document::ROOT)), "DOMContentLoaded", crate::EventInit::simple(true, false), true);
    crate::window::queue_task(realm, "load", task_load);
    Ok(Value::Undefined)
}

fn task_load(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    state().borrow_mut().ready_state = "complete";
    crate::events::dispatch(realm, crate::host::TargetKey::Node(NodeRef::main(Document::ROOT)), "readystatechange", crate::EventInit::simple(false, false), true);
    crate::events::dispatch(realm, crate::host::TargetKey::Window, "load", crate::EventInit::simple(false, false), true);
    with_env(|env| env.document_load_complete());
    Ok(Value::Undefined)
}

// ------------------------------------------------------ streaming methods

/// Parse a complete replacement off-tree. Sanitization and parsing finish
/// before observers, scripts and custom elements can see the new children.
pub(crate) fn set_fragment_html(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    use crate::host::{arg, arg_str, this_node, wrap};
    let target = this_node(realm, &arg(args, 0), "setHTML")?;
    if !with_doc(target.doc, |doc| {
        doc.is_shadow_root(target.node) || doc.element(target.node).is_some_and(|el| !el.tag.starts_with('#'))
    }) {
        return Err(realm.throw_type_error("Expected an Element or ShadowRoot"));
    }
    let html = arg_str(realm, args, 1)?;
    let run_scripts = realm.to_boolean(&arg(args, 2));
    let sanitize = arg(args, 3);
    let (context, tag, ns, attrs, form, template, registry) = with_doc(target.doc, |doc| {
        let ctx = doc.shadow_host(target.node).unwrap_or(target.node);
        let el = doc.element(ctx).expect("fragment context element");
        let form = doc.ancestor_or_self(ctx, |node| doc.is_element(node, "form"));
        let template = target.node == ctx && el.tag == "template" && el.ns == rabbithole_dom::Namespace::Html;
        (ctx, el.tag.clone(), el.ns.clone(), el.attrs.clone(), form, template, crate::node::fragment_registry(doc, target.node))
    });
    let parent = if template { crate::templates::content(realm, target)? } else { target };
    let d = parent.doc;
    let container = parent.node;
    let same_document = d == target.doc;
    let context = same_document.then_some(context);
    let form = same_document.then_some(form).flatten();
    let sanitize_elements = realm.is_callable(&sanitize);
    let template_contents = (template && sanitize_elements).then(|| with_doc(d, |doc| doc.stable_node(container)));
    let (staging, existing_shadow, created) = with_doc(d, |doc| {
        let staging = match context {
            Some(id) => doc.copy_single_node(id),
            None => doc.create_element_ns(ns.clone(), None, &tag, attrs),
        };
        doc.set_custom_element_registry(staging, registry);
        let existing_shadow = context.and_then(|id| doc.shadow_root(id)).is_some();
        if existing_shadow {
            doc.attach_shadow(staging);
        }
        let mut parser = Parser::new_fragment(staging, &tag, ns, staging, None, form, target.doc == 0 || frame_id_of(target.doc).is_some(), true);
        if sanitize_elements {
            parser.track_created_nodes();
        }
        parser.append(&html);
        parser.close();
        while parser.run(doc) != ParseStatus::Finished {}
        (staging, existing_shadow, parser.take_created_nodes())
    });
    // Include template contents and closed shadow roots in the sanitizer's
    // input. All of these nodes still belong to the detached fragment.
    if sanitize_elements {
        let nodes = resolve_parsed_nodes(realm, d, &created).into_iter()
            .filter(|n| with_doc(n.doc, |doc| sanitizable(doc, n.node)))
            .map(|node| wrap(realm, node)).collect();
        let nodes = realm.new_array_value(nodes);
        realm.call(sanitize, Value::Undefined, &[nodes])?;
    }
    if let Some(contents) = template_contents {
        let current = crate::host::resolve_node_location(realm, &contents.location()).ok_or_else(||
            hierarchy_error(realm, "The template contents document is unavailable."))?;
        if current != parent {
            let children = crate::node::children_of(NodeRef { doc: d, node: staging });
            let removed = crate::node::children_of(current);
            with_doc(current.doc, |doc| doc.clear_children(current.node));
            let added: Vec<_> = children.into_iter().map(|child| crate::node::adopt(realm, child, current.doc)).collect();
            with_doc(current.doc, |doc| {
                for child in &added {
                    doc.insert_before(current.node, child.node, None);
                }
                fragment_scripts(doc, added.iter().map(|node| node.node), run_scripts);
            });
            crate::node::record_child_list(realm, current, added, removed);
            crate::shadow::flush(realm);
            return Ok(Value::Undefined);
        }
    }
    let removed = crate::node::children_of(parent);
    let (added, scripts, shadow_children) = with_doc(d, |doc| {
        let children: Vec<_> = doc.children(staging).collect();
        doc.clear_children(container);
        for &child in &children {
            doc.insert_before(container, child, None);
        }
        let mut shadow_children = Vec::new();
        if let Some(context) = context {
            if !existing_shadow && doc.shadow_root(context).is_none() {
                if let Some(root) = doc.shadow_roots.remove(&staging) {
                    doc.shadow_roots.insert(context, root);
                    doc.shadow_hosts.insert(root, context);
                    shadow_children.extend(doc.children(root));
                }
            }
        }
        let scripts = fragment_scripts(doc, shadow_children.iter().chain(&children).copied(), run_scripts);
        (
            children.into_iter().map(|node| NodeRef { doc: d, node }).collect(),
            scripts,
            shadow_children,
        )
    });
    crate::node::record_child_list(realm, parent, added, removed);
    if !shadow_children.is_empty() {
        if let Some(root) = context.and_then(|context| with_doc(d, |doc| doc.shadow_root(context))) {
            crate::node::record_child_list(
                realm,
                NodeRef { doc: d, node: root },
                shadow_children.into_iter().map(|node| NodeRef { doc: d, node }).collect(),
                Vec::new(),
            );
        }
    }
    if d == 0 {
        mark_dirty();
        if run_scripts {
            for node in scripts {
                if with_doc(d, |doc| doc.is_connected(node)) {
                    crate::node::run_script_element(realm, NodeRef { doc: d, node });
                }
            }
        }
    }
    crate::shadow::flush(realm);
    Ok(Value::Undefined)
}

fn fragment_scripts(doc: &mut Document, roots: impl Iterator<Item = NodeId>, run_scripts: bool) -> Vec<NodeId> {
    let scripts: Vec<_> = roots.flat_map(|node| doc.shadow_including_descendants(node))
        .filter(|&node| doc.is_element(node, "script")).collect();
    for &node in &scripts {
        if run_scripts {
            doc.script_started.remove(&node);
        } else {
            doc.script_started.insert(node);
        }
    }
    scripts
}

/// A streaming fragment parser (`streamHTML()`, `streamAppendHTML()`, ...)
/// writing into a live container.
struct StreamParser {
    parser: Parser,
    doc: u32,
    container: rabbithole_dom::StableNode,
    before: Option<rabbithole_dom::StableNode>,
    run_scripts: bool,
    closed: bool,
}

fn hierarchy_error(realm: &mut Realm, msg: &str) -> Value {
    crate::misc::dom_exception(realm, "HierarchyRequestError", msg)
}

/// `__rhNative.streamOpen(node, position, {runScripts, check})`: validate
/// the target and (unless `check`) start a streaming parser; position is
/// "html", "append", "prepend", "before", "after" or "replaceWith".
pub(crate) fn stream_open(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = crate::host::node_of(realm, &crate::host::arg(args, 0)) else {
        return Err(realm.throw_type_error("streamOpen: node expected"));
    };
    let pos = crate::host::arg_str(realm, args, 1)?;
    let opts = crate::host::arg(args, 2);
    let flag = |realm: &mut Realm, k: &str| -> JsResult<bool> {
        if !opts.is_object() {
            return Ok(false);
        }
        let v = realm.get_str(opts.clone(), k)?;
        Ok(realm.to_boolean(&v))
    };
    let run_scripts = flag(realm, "runScripts")?;
    let dsd = flag(realm, "dsd")?;
    let check = flag(realm, "check")?;
    // The container whose children are written, and the context element.
    let positional = matches!(pos.as_str(), "before" | "after" | "replaceWith");
    let container = if positional {
        let parent = with_doc(n.doc, |doc| doc.parent(n.node));
        let Some(p) = parent else { return Err(hierarchy_error(realm, "The node has no parent.")) };
        let ok = with_doc(n.doc, |doc| match doc.element(p) {
            None => false,
            Some(e) if e.tag == "#fragment" => doc.template_host_endpoint(p).is_some(),
            Some(_) => true,
        });
        if !ok {
            return Err(hierarchy_error(realm, "The node's parent is not an element, shadow root or template contents."));
        }
        NodeRef { doc: n.doc, node: p }
    } else {
        if with_doc(n.doc, |doc| doc.element(n.node).is_some_and(|el| el.tag == "template" && el.ns == rabbithole_dom::Namespace::Html)) {
            crate::templates::content(realm, n)?
        } else {
            n
        }
    };
    if check {
        return Ok(Value::Undefined);
    }
    let d = container.doc;
    let context = with_doc(d, |doc| {
        doc.shadow_host(container.node).or_else(||
            doc.element(container.node).filter(|e| !e.tag.starts_with('#')).map(|_| container.node))
    }).map(|node| NodeRef { doc: d, node }).or_else(|| crate::templates::host(realm, container));
    let context_doc = context.map_or(d, |ctx| ctx.doc);
    let scripting = context_doc == 0 || frame_id_of(context_doc).is_some();
    let (context_id, ctx_tag, ctx_ns, form) = if let Some(ctx) = context {
        let (tag, ns, attrs, form) = with_doc(ctx.doc, |doc| {
            let el = doc.element(ctx.node).expect("fragment parser context element");
            let form = doc.ancestor_or_self(ctx.node, |a| doc.element(a).is_some_and(|el| el.tag == "form" && el.ns == rabbithole_dom::Namespace::Html));
            (el.tag.clone(), el.ns.clone(), el.attrs.clone(), form)
        });
        if ctx.doc == d {
            (ctx.node, tag, ns, form)
        } else {
            let replacement = with_doc(d, |doc| doc.create_element_ns(ns.clone(), None, &tag, attrs));
            (replacement, tag, ns, None)
        }
    } else {
        let body = with_doc(d, |doc| doc.create_element("body", Vec::new()));
        (body, "body".into(), rabbithole_dom::Namespace::Html, None)
    };
    let container = container.node;
    let mut removed = Vec::new();
    let before = match pos.as_str() {
        "html" => {
            removed = crate::node::children_of(NodeRef { doc: d, node: container });
            with_doc(d, |doc| doc.clear_children(container));
            None
        }
        "append" => None,
        "prepend" => with_doc(d, |doc| doc.first_child(container)),
        "before" => Some(n.node),
        "after" => with_doc(d, |doc| doc.next_sibling(n.node)),
        "replaceWith" => {
            let next = with_doc(d, |doc| doc.next_sibling(n.node));
            crate::node::remove_node(realm, n);
            next
        }
        _ => return Err(realm.throw_type_error("streamOpen: bad position")),
    };
    if !removed.is_empty() {
        crate::node::record_child_list(realm, NodeRef { doc: d, node: container }, Vec::new(), removed);
    }
    let mut parser = Parser::new_fragment(context_id, &ctx_tag, ctx_ns, container, before, form, scripting, dsd);
    parser.set_pause_on_scripts(run_scripts);
    parser.track_created_nodes();
    let (container, before) = with_doc(d, |doc| {
        parser.track_fragment_anchors(doc);
        (doc.stable_node(container), before.map(|node| doc.stable_node(node)))
    });
    let o = realm.new_object();
    realm.set_host_data(o, Box::new(RefCell::new(StreamParser { parser, doc: d, container, before, run_scripts, closed: false })), rabbithole_js::Holds::Node);
    if d == 0 {
        mark_dirty();
    }
    Ok(Value::Object(o))
}

fn stream_data(realm: &Realm, v: &Value) -> Option<rabbithole_js::ObjectId> {
    let o = v.as_object()?;
    realm.host_data::<RefCell<StreamParser>>(o).map(|_| o)
}

/// `__rhNative.streamWrite(handle, text)`: parse more markup into the
/// container; returns the elements created.
pub(crate) fn stream_write(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(o) = stream_data(realm, &crate::host::arg(args, 0)) else {
        return Err(realm.throw_type_error("streamWrite: stream expected"));
    };
    let text = crate::host::arg_str(realm, args, 1)?;
    stream_run(realm, o, Some(&text), crate::host::arg(args, 2))
}

/// `__rhNative.streamClose(handle)`: end of input; returns the elements
/// created.
pub(crate) fn stream_close(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(o) = stream_data(realm, &crate::host::arg(args, 0)) else {
        return Err(realm.throw_type_error("streamClose: stream expected"));
    };
    stream_run(realm, o, None, crate::host::arg(args, 1))
}

/// `sanitize`, when callable, gets the created nodes before the custom
/// element reactions of the chunk run (streaming methods are
/// [CEReactions]).
fn stream_run(realm: &mut Realm, o: rabbithole_js::ObjectId, text: Option<&str>, sanitize: Value) -> JsResult<Value> {
    let (d, container, before, run_scripts, closed) = {
        let s = realm.host_data::<RefCell<StreamParser>>(o).expect("stream").borrow();
        (s.doc, s.container.location(), s.before.as_ref().map(|node| node.location()), s.run_scripts, s.closed)
    };
    if closed {
        return Ok(realm.new_array_value(Vec::new()));
    }
    // The reference node must still be a child of the container.
    if let Some(before) = before {
        let kept_parent = crate::host::resolve_node_location(realm, &container).is_some_and(|parent| {
            crate::host::resolve_node_location(realm, &before).is_some_and(|next| {
                parent.doc == next.doc && with_doc(parent.doc, |doc| doc.parent(next.node)) == Some(parent.node)
            })
        });
        if !kept_parent {
            return Err(hierarchy_error(realm, "The reference node is no longer a child of the stream's parent."));
        }
    }
    {
        let s = realm.host_data::<RefCell<StreamParser>>(o).expect("stream");
        let mut s = s.borrow_mut();
        match text {
            Some(t) => s.parser.append(t),
            None => {
                s.parser.close();
                s.closed = true;
            }
        }
    }
    let mut created = Vec::new();
    loop {
        let mut slice = {
            let s = realm.host_data::<RefCell<StreamParser>>(o).expect("stream");
            let mut s = s.borrow_mut();
            run_slice(realm, d, &mut s.parser, None)
        };
        replay_adoptions(realm, std::mem::take(&mut slice.adoptions));
        after_parse_slice(realm, d, &slice);
        created.extend(slice.created);
        match slice.status {
            ParseStatus::Script(node) => {
                let connected = with_doc(d, |doc| doc.is_connected(node));
                if run_scripts {
                    // The runScripts option: not "already started".
                    with_doc(d, |doc| doc.script_started.remove(&node));
                }
                if run_scripts && connected && d == 0 {
                    crate::node::run_script_element_sync(realm, NodeRef { doc: d, node });
                } else if d == 0 {
                    state().borrow_mut().ran_scripts.insert(node);
                }
            }
            _ => break,
        }
    }
    // Scripts of a stream that does not run them never run.
    let created: Vec<_> = resolve_parsed_nodes(realm, d, &created).into_iter()
        .filter(|n| with_doc(n.doc, |doc| sanitizable(doc, n.node)))
        .collect();
    if run_scripts {
        for &n in &created {
            if n.doc == 0 && state().borrow().ran_scripts.contains(&n.node) {
                continue;
            }
            with_doc(n.doc, |doc| {
                if doc.is_element(n.node, "script") {
                    doc.script_started.remove(&n.node);
                }
            });
        }
    }
    if d == 0 && !run_scripts {
        let st = state();
        let mut st = st.borrow_mut();
        with_doc(0, |doc| {
            for &n in &created {
                if n.doc == 0 && doc.is_element(n.node, "script") {
                    st.ran_scripts.insert(n.node);
                }
            }
        });
    }
    let vals: Vec<Value> = created.into_iter().map(|n| crate::host::wrap(realm, n)).collect();
    let nodes = realm.new_array_value(vals);
    if realm.is_callable(&sanitize) {
        realm.call(sanitize, Value::Undefined, &[nodes.clone()])?;
    }
    crate::shadow::flush(realm);
    Ok(nodes)
}
