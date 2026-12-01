use crate::{Document, NodeId, StableNode, TemplateEndpoint};

/// The native portion of an adoption. Bindings keep wrappers and live
/// ranges alive while the DOM copies the tree into its new arena.
pub struct AdoptionSnapshot {
    snapshot: Document,
    root: NodeId,
    associations: AdoptionAssociations,
}

struct AdoptionAssociations {
    original: Vec<NodeId>,
    locations: Vec<(usize, StableNode)>,
    templates: Vec<(usize, StableNode)>,
    host: Option<StableNode>,
    sheet_roots: Vec<usize>,
}

pub struct AdoptedTree {
    pub root: NodeId,
    pub nodes: Vec<(NodeId, NodeId)>,
    pub templates: Vec<(NodeId, StableNode)>,
    pub host: Option<StableNode>,
    pub sheet_roots: Vec<NodeId>,
}

impl Document {
    /// Capture the structure and associations of an already detached node.
    pub fn snapshot_adoption(&mut self, root: NodeId) -> AdoptionSnapshot {
        let mut snapshot = Document::new();
        let copied = snapshot.import_adopted_subtree(self, root);
        let associations = self.take_adoption_associations(root);
        AdoptionSnapshot { snapshot, root: copied, associations }
    }

    /// Adopt between two document arenas that are already available together.
    pub fn adopt_detached_from(&mut self, source: &mut Document, root: NodeId) -> AdoptedTree {
        let copied = self.import_adopted_subtree(source, root);
        let associations = source.take_adoption_associations(root);
        self.finish_adopted_subtree(copied, associations)
    }

    fn take_adoption_associations(&mut self, root: NodeId) -> AdoptionAssociations {
        let host = match self.take_template_host(root) {
            Some(TemplateEndpoint::Remote(host)) => Some(host),
            Some(TemplateEndpoint::Local(template)) => {
                let contents = self.stable_node(root);
                self.attach_template_content(template, TemplateEndpoint::Remote(contents));
                Some(self.stable_node(template))
            }
            None => None,
        };
        let original = self.shadow_including_descendants(root);
        let mut templates = Vec::new();
        let mut locations = Vec::new();
        let mut sheet_roots = Vec::new();
        let has_adopted_sheets = !self.adopted_styles.is_empty();
        for (index, &node) in original.iter().enumerate() {
            if has_adopted_sheets && self.is_shadow_root(node) && self.adopted_styles.contains_key(&node) {
                self.adopted_styles.remove(&node);
                sheet_roots.push(index);
            }
            if let Some(contents) = self.take_template_content(node) {
                let contents = match contents {
                    TemplateEndpoint::Remote(contents) => contents,
                    TemplateEndpoint::Local(fragment) => {
                        let host = self.stable_node(node);
                        self.attach_template_host(fragment, TemplateEndpoint::Remote(host));
                        self.stable_node(fragment)
                    }
                };
                templates.push((index, contents));
            }
            if let Some(location) = self.take_stable_node(node) {
                locations.push((index, location));
            }
        }
        AdoptionAssociations { original, locations, templates, host, sheet_roots }
    }

    pub fn receive_adoption(&mut self, adoption: AdoptionSnapshot) -> AdoptedTree {
        let root = self.import_adopted_subtree(&adoption.snapshot, adoption.root);
        self.finish_adopted_subtree(root, adoption.associations)
    }

    fn finish_adopted_subtree(&mut self, root: NodeId, adoption: AdoptionAssociations) -> AdoptedTree {
        let mapped = self.shadow_including_descendants(root);
        assert_eq!(adoption.original.len(), mapped.len(), "adoption changed the node correspondence");
        for (index, location) in adoption.locations {
            self.move_stable_node_here(mapped[index], location);
        }
        if let Some(host) = &adoption.host {
            self.attach_template_host(root, TemplateEndpoint::Remote(host.clone()));
        }
        let templates = adoption.templates.into_iter().map(|(index, contents)| (mapped[index], contents)).collect();
        let sheet_roots = adoption.sheet_roots.into_iter().map(|index| mapped[index]).collect();
        let nodes = adoption.original.into_iter().zip(mapped).collect();
        AdoptedTree { root, nodes, templates, host: adoption.host, sheet_roots }
    }
}
