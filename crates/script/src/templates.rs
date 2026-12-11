use crate::env::with_env;
use crate::host::{frame_id_of, resolve_node_location, with_doc, AuxiliaryDocument, FrameDocument, NodeRef};
use rabbithole_dom::{CustomElementRegistry, Document, DocumentWeak, StableNode, TemplateEndpoint, WeakStableNode};
use rabbithole_js::{JsResult, Realm};

/// Native frame arenas needed by template attachments of this realm.
/// The destination document does not own this entry or its source realm.
#[derive(Default)]
pub(crate) struct FrameRetentions(Vec<FrameRetention>);

struct FrameRetention {
    fragment: WeakStableNode,
    document: DocumentWeak,
    arena: RetainedArena,
}

enum RetainedArena {
    Bridged { _frame: FrameDocument },
    SharedActive,
    SharedRetired(AuxiliaryDocument),
}

impl FrameRetentions {
    fn prune(&mut self) {
        self.0.retain(|entry| {
            entry.fragment.location().is_some_and(|location| location.document == entry.document)
        });
    }

    pub(crate) fn retire(&mut self, identity: &DocumentWeak, document: &AuxiliaryDocument) {
        self.prune();
        for entry in &mut self.0 {
            if &entry.document == identity && matches!(entry.arena, RetainedArena::SharedActive) {
                entry.arena = RetainedArena::SharedRetired(document.clone());
            }
        }
    }

    pub(crate) fn retired(&mut self, identity: &DocumentWeak) -> Option<AuxiliaryDocument> {
        self.prune();
        self.0.iter().find_map(|entry| match &entry.arena {
            RetainedArena::SharedRetired(document) if &entry.document == identity => Some(document.clone()),
            _ => None,
        })
    }
}

/// Keep an explicitly adopted content fragment usable once its new frame
/// goes away, including when script kept only the template and never kept
/// a wrapper for the destination document.
pub(crate) fn retain_adopted_contents(realm: &mut Realm, host: &StableNode, fragment: StableNode, adopted: NodeRef) {
    crate::agent::update_template_fragment_document(realm, adopted);
    let Some(table) = crate::agent::table(realm) else { return };
    for realm_entry in table.entries.iter().flatten() {
        realm_entry.template_frames.borrow_mut().prune();
    }

    let document = fragment.location().document;
    let host = host.location();
    if host.document == document {
        return;
    }
    let target_doc = adopted.doc;
    let arena = if let Some(frame) = FrameDocument::lookup(target_doc) {
        RetainedArena::Bridged { _frame: frame }
    } else if target_doc == 0 {
        let frame = with_env(|env| {
            if !env.has_browsing_context() {
                return None;
            }
            let id = env.frame_id();
            Some(env.frame_document_handle(id))
        });
        match frame {
            Some(Some(frame)) => RetainedArena::Bridged { _frame: frame },
            Some(None) => RetainedArena::SharedActive,
            None => {
                let Some(document) = crate::agent::retired_document(crate::agent::active()) else { return };
                RetainedArena::SharedRetired(document)
            }
        }
    } else if frame_id_of(target_doc).is_some() {
        RetainedArena::SharedActive
    } else if !document.is_active_frame_document() {
        let Some(document) = AuxiliaryDocument::lookup(target_doc) else { return };
        RetainedArena::SharedRetired(document)
    } else {
        return;
    };
    let Some(host) = resolve_node_location(realm, &host) else { return };
    let Some(owner) = crate::agent::template_attachment_owner(realm, host) else { return };
    owner.template_frames.borrow_mut().0.push(FrameRetention {
        fragment: fragment.downgrade(),
        document,
        arena,
    });
}

pub(crate) fn owner_document(document: u32) -> u32 {
    let inert = with_doc(document, Document::template_owner_document);
    inert.map(|inert| AuxiliaryDocument::from(inert).local_id()).unwrap_or(document)
}

pub(crate) fn content(realm: &mut Realm, template: NodeRef) -> JsResult<NodeRef> {
    let attachment = with_doc(template.doc, |doc| doc.template_content_endpoint(template.node).cloned());
    match attachment {
        Some(TemplateEndpoint::Local(node)) => return Ok(NodeRef { doc: template.doc, node }),
        Some(TemplateEndpoint::Remote(fragment)) => {
            return resolve_node_location(realm, &fragment.location())
                .ok_or_else(|| realm.throw_type_error("Template contents document is unavailable"));
        }
        None => {}
    }

    let owner = owner_document(template.doc);
    if owner == template.doc {
        let node = with_doc(owner, |doc| doc.template_content(template.node));
        return Ok(NodeRef { doc: owner, node });
    }
    let host = with_doc(template.doc, |doc| doc.stable_node(template.node));
    let (node, fragment) = with_doc(owner, |doc| {
        let fragment = doc.create_element("#fragment", Vec::new());
        doc.attach_template_host(fragment, TemplateEndpoint::Remote(host));
        (fragment, doc.stable_node(fragment))
    });
    with_doc(template.doc, |doc| {
        doc.attach_template_content(template.node, TemplateEndpoint::Remote(fragment));
    });
    Ok(NodeRef { doc: owner, node })
}

pub(crate) fn host(realm: &Realm, fragment: NodeRef) -> Option<NodeRef> {
    let host = with_doc(fragment.doc, |doc| doc.template_host_endpoint(fragment.node).cloned())?;
    match host {
        TemplateEndpoint::Local(node) => Some(NodeRef { doc: fragment.doc, node }),
        TemplateEndpoint::Remote(host) => resolve_node_location(realm, &host.location()),
    }
}

pub(crate) fn adopt_contents(realm: &mut Realm, host: NodeRef, contents: StableNode) {
    let fragment = resolve_node_location(realm, &contents.location());
    with_doc(host.doc, |doc| doc.attach_template_content(host.node, TemplateEndpoint::Remote(contents)));
    if let Some(fragment) = fragment {
        let owner = owner_document(host.doc);
        crate::node::adopt(realm, fragment, owner);
    }
}

pub(crate) fn clone_node(realm: &mut Realm, source: NodeRef, owner: u32, deep: bool) -> JsResult<NodeRef> {
    let node = if source.doc == owner {
        with_doc(owner, |doc| doc.clone_dom_tree(source.node, deep))
    } else {
        let (snapshot, root) = with_doc(source.doc, |doc| {
            let mut snapshot = Document::new();
            let root = snapshot.import_dom_tree(doc, source.node, deep);
            (snapshot, root)
        });
        with_doc(owner, |doc| doc.import_dom_tree(&snapshot, root, deep))
    };
    let copy = NodeRef { doc: owner, node };
    if source.doc != owner {
        // A cloned template's contents can belong to a different inert
        // document than its host. Keep copied scoped bindings in that arena.
        let scopes = with_doc(owner, |doc| {
            if !doc.has_custom_element_registry_associations() {
                return std::collections::HashSet::new();
            }
            doc.shadow_including_descendants(node).into_iter().filter_map(|node| match doc.custom_element_registry(node) {
                CustomElementRegistry::Scoped(id) => Some(id),
                _ => None,
            }).collect::<std::collections::HashSet<_>>()
        });
        for id in scopes {
            crate::shadow::retain_registry_in_document(realm, owner, CustomElementRegistry::Scoped(id));
        }
    }
    if with_doc(source.doc, |doc| doc.has_template_contents()) {
        clone_contents(realm, source, copy, deep)?;
    }
    crate::node::copy_scripts_started(source, copy);
    Ok(copy)
}

pub(crate) fn clone_contents(realm: &mut Realm, source: NodeRef, copy: NodeRef, deep: bool) -> JsResult<()> {
    let (source_has_contents, source_shadow) = with_doc(source.doc, |doc| {
        (doc.template_content_endpoint(source.node).is_some(), doc.shadow_root(source.node))
    });
    if deep {
        if source_has_contents {
            let source_content = content(realm, source)?;
            let copy_content = content(realm, copy)?;
            for child in crate::node::children_of(source_content) {
                let cloned = clone_node(realm, child, copy_content.doc, true)?;
                with_doc(copy_content.doc, |doc| doc.append_child(copy_content.node, cloned.node));
            }
        }
        for (from, to) in crate::node::children_of(source).into_iter().zip(crate::node::children_of(copy)) {
            clone_contents(realm, from, to, true)?;
        }
    }
    if let Some(from) = source_shadow {
        if let Some(to) = with_doc(copy.doc, |doc| doc.shadow_root(copy.node)) {
            clone_contents(realm, NodeRef { doc: source.doc, node: from }, NodeRef { doc: copy.doc, node: to }, true)?;
        }
    }
    Ok(())
}

pub(crate) fn contains_for_insertion(realm: &Realm, node: NodeRef, mut parent: NodeRef) -> bool {
    loop {
        let (found, remote) = with_doc(parent.doc, |doc| {
            if !doc.has_template_hosts() {
                let found = node.doc == parent.doc && if doc.shadow_hosts.is_empty() {
                    node.node == parent.node || doc.is_ancestor(node.node, parent.node)
                } else {
                    doc.is_shadow_including_inclusive_ancestor(node.node, parent.node)
                };
                return (found, None);
            }
            let mut here = parent.node;
            loop {
                if parent.doc == node.doc && here == node.node {
                    return (true, None);
                }
                if let Some(next) = doc.parent(here).or_else(|| doc.shadow_host(here)) {
                    here = next;
                    continue;
                }
                match doc.template_host_endpoint(here) {
                    Some(TemplateEndpoint::Local(host)) => here = *host,
                    Some(TemplateEndpoint::Remote(host)) => return (false, Some(host.location())),
                    None => return (false, None),
                }
            }
        });
        if found {
            return true;
        }
        let Some(next) = remote.and_then(|location| resolve_node_location(realm, &location)) else {
            return false;
        };
        parent = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{run, MockEnv};

    #[test]
    fn bridged_template_contents_pin_the_frame_while_they_remain_in_its_document() {
        let mut old = Document::new();
        let frame = FrameDocument::new(1, &mut old).unwrap();
        let fragment = old.create_element("#fragment", Vec::new());
        let stable = old.stable_node(fragment);
        let old_identity = stable.location().document;
        let mut retentions = FrameRetentions(vec![FrameRetention {
            fragment: stable.downgrade(),
            document: old_identity.clone(),
            arena: RetainedArena::Bridged { _frame: frame.clone() },
        }]);
        old.retire_frame_document();
        frame.retire(&mut old, "https://example.test/old".into(), "https://example.test/".into());
        let RetainedArena::Bridged { _frame: retired } = &retentions.0[0].arena else { unreachable!() };
        assert!(retired.retired().is_some());
        let id = retired.local_doc();

        let mut destination = Document::new();
        let copy = destination.create_element("#fragment", Vec::new());
        destination.move_stable_node_here(copy, stable.clone());
        retentions.prune();
        assert!(retentions.0.is_empty());
        assert!(stable.location().document.is_for_live_points(&destination));
        assert!(FrameDocument::lookup(id).is_none());
    }

    #[test]
    fn template_contents_remain_usable_after_their_shared_frame_realm_is_retired() {
        for keep_wrappers in [false, true] {
            let mut env = MockEnv::new("<body>");
            let mut parent = crate::ScriptHost::new(&mut env);
            run(&mut env, &mut parent, r#"
                const source = document.implementation.createHTMLDocument('');
                globalThis.keep = source.createElement('template');
                keep.content.append('payload');
            "#);
            let (source, fragment) = parent.enter(&mut env, |realm| {
                let keep = realm.eval("keep", "template-retention.js").unwrap();
                let template = crate::host::node_of(realm, &keep).unwrap();
                let fragment = content(realm, template).unwrap();
                Ok((AuxiliaryDocument::lookup(fragment.doc).unwrap(), fragment.node))
            }).unwrap();

            let mut frame_env = MockEnv::new("<head><base href='../assets/'></head><body><p>old frame</p>");
            let mut frame = crate::ScriptHost::new_in_agent(&mut frame_env, &parent.agent());
            let frame_realm = frame.index;
            let wrappers = frame.enter(&mut frame_env, |realm| {
                let adopted = crate::node::adopt(realm, NodeRef { doc: source.local_id(), node: fragment }, 0);
                Ok(keep_wrappers.then(|| crate::host::wrap(realm, adopted)))
            }).unwrap();
            if let Some(fragment) = wrappers {
                parent.enter(&mut env, |realm| {
                    realm.define_global("savedFragment", fragment);
                });
            }

            frame_env.doc.url = Some("https://example.test/loaded/old.html".into());
            frame_env.doc.retire_frame_document();
            frame.retire_document(std::mem::replace(&mut frame_env.doc, Document::new()));
            drop(frame);
            parent.gc();
            let collected = crate::agent::table(parent.realm()).unwrap().entries[frame_realm as usize].is_none();
            assert_eq!(collected, !keep_wrappers);

            let mut next_env = MockEnv::new("<p>replacement frame</p>");
            let _replacement = crate::ScriptHost::new_in_agent(&mut next_env, &parent.agent());
            let out = run(&mut env, &mut parent, r#"
                console.log(keep.content.textContent, keep.outerHTML,
                            keep.content.ownerDocument.defaultView === null,
                            keep.content.ownerDocument.body.textContent);
                console.log(keep.content.ownerDocument.URL, keep.content.baseURI);
            "#);
            assert_eq!(out, ["payload <template>payload</template> true old frame",
                             "https://example.test/loaded/old.html https://example.test/assets/"]);
            if keep_wrappers {
                let out = run(&mut env, &mut parent, r#"
                    console.log(keep.content === savedFragment,
                                keep.content.ownerDocument === savedFragment.ownerDocument);
                "#);
                assert_eq!(out, ["true true"]);
            }
        }
    }
}
