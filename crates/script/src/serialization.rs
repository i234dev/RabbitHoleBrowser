use crate::host::{resolve_node_location, with_doc, NodeRef};
use rabbithole_dom::{Document, NodeId, NodeLocation, SerializationSource};
use rabbithole_js::{JsResult, Realm, Value};

type ShadowSelector<'a> = dyn Fn(&Document, NodeRef) -> Option<(NodeId, String)> + 'a;

struct Source<'a> {
    realm: &'a Realm,
    local_document: Option<(u32, &'a Document)>,
}

impl SerializationSource for Source<'_> {
    type Address = NodeRef;

    fn read<R>(
        &self,
        at: NodeRef,
        read: impl FnOnce(&Document, NodeId) -> R,
    ) -> Result<R, String> {
        let read_node = |doc: &Document| (at.node < doc.node_count()).then(|| read(doc, at.node));
        if let Some((id, doc)) = self.local_document {
            debug_assert_eq!(id, at.doc);
            return read_node(doc).ok_or_else(|| "the node is unavailable".into());
        }
        with_doc(at.doc, |doc| read_node(doc)).ok_or_else(|| "the node is unavailable".into())
    }

    fn local(&self, at: NodeRef, node: NodeId) -> NodeRef {
        NodeRef { node, ..at }
    }

    fn resolve(&self, location: &NodeLocation) -> Option<NodeRef> {
        debug_assert!(self.local_document.is_none());
        resolve_node_location(self.realm, location)
    }
}

fn with_source<R>(realm: &Realm, at: NodeRef, serialize: impl Fn(&Source<'_>) -> R) -> R {
    // Keep the ordinary single-arena serialization under one borrow.
    // Cross-arena reads release every borrow before resolving attachments.
    let local = with_doc(at.doc, |doc| {
        (!doc.has_remote_template_contents()).then(|| serialize(&Source {
            realm,
            local_document: Some((at.doc, doc)),
        }))
    });
    local.unwrap_or_else(|| serialize(&Source { realm, local_document: None }))
}

pub(crate) fn html(
    realm: &Realm,
    at: NodeRef,
    include_self: bool,
) -> Result<String, String> {
    with_source(realm, at, |source| rabbithole_dom::serialize_html(source, at, include_self, None))
}

pub(crate) fn fragment(
    realm: &Realm,
    at: NodeRef,
    include_self: bool,
    shadows: Option<&ShadowSelector<'_>>,
) -> Result<String, String> {
    with_source(realm, at, |source| {
        if source.read(at, |doc, _| doc.is_html)? {
            rabbithole_dom::serialize_html(source, at, include_self, shadows)
        } else if include_self {
            rabbithole_dom::serialize_xml(source, at, true)
        } else {
            rabbithole_dom::serialize_xml_children(source, at, true)
        }
    })
}

pub(crate) fn xml(realm: &Realm, at: NodeRef, require_well_formed: bool) -> Result<String, String> {
    with_source(realm, at, |source| rabbithole_dom::serialize_xml(source, at, require_well_formed))
}

pub(crate) fn markup(realm: &mut Realm, result: Result<String, String>) -> JsResult<Value> {
    match result {
        Ok(markup) => Ok(Value::str(&markup)),
        Err(msg) => Err(crate::misc::dom_exception(realm, "InvalidStateError", &format!("Failed to serialize the node: {msg}."))),
    }
}
