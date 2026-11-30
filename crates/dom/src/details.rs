//! Details name groups and open-attribute notifications.
use super::{Document, Namespace, NodeId};

#[derive(Debug, Clone)]
pub struct DetailsToggle {
    pub node: NodeId,
    pub was_open: bool,
    pub open: bool,
    /// Old attribute value when the group algorithm removed it implicitly.
    pub group_old_value: Option<String>,
}

impl Document {
    fn details_name(&self, node: NodeId) -> Option<&str> {
        let element = self.element(node).filter(|e| e.ns == Namespace::Html && e.tag == "details")?;
        element.attr("name").filter(|name| !name.is_empty() && self.attr_namespace(node, "name").is_none())
    }

    pub(super) fn note_named_details(&mut self, node: NodeId) {
        if !self.has_named_details && self.details_name(node).is_some() {
            self.has_named_details = true;
        }
    }

    pub(super) fn note_details_toggle(&mut self, node: NodeId, open: bool) {
        self.pending_details_toggles.push(DetailsToggle { node, was_open: !open, open, group_old_value: None });
    }

    pub(super) fn copy_parsed_details_toggle(&mut self, source: &Document, original: NodeId, copy: NodeId) {
        let Some(element) = self.element(copy).filter(|e| e.ns == Namespace::Html && e.tag == "details") else { return };
        let open = element.attr("open").is_some();
        if open || source.has_named_details && source.pending_details_toggles.iter().any(|change| change.node == original && change.open) {
            // Exclusivity can close a parsed disclosure before the temporary
            // fragment moves into the destination document.
            self.pending_details_toggles.push(DetailsToggle { node: copy, was_open: false, open, group_old_value: None });
        }
    }

    pub(super) fn open_details_peer(&self, node: NodeId) -> Option<NodeId> {
        let name = self.details_name(node)?;
        self.descendants(self.tree_root(node)).find(|&peer| {
            peer != node && self.details_name(peer) == Some(name) && self.attr(peer, "open").is_some()
        })
    }

    pub(super) fn close_details_group_member(&mut self, node: NodeId) {
        let Some(old) = self.attr(node, "open").map(str::to_owned) else { return };
        self.set_attr(node, "open", None);
        // Removing open cannot trigger another group change.
        if let Some(toggle) = self.pending_details_toggles.last_mut() {
            toggle.group_old_value = Some(old);
        }
    }

    pub(super) fn close_inserted_details_if_needed(&mut self, node: NodeId) {
        if self.attr(node, "open").is_some() && self.open_details_peer(node).is_some() {
            self.close_details_group_member(node);
        }
    }

    pub(super) fn details_inserted(&mut self, subtree: NodeId) {
        if !self.has_named_details { return; }
        let members: Vec<_> = self.descendants(subtree)
            .filter(|&node| self.details_name(node).is_some() && self.attr(node, "open").is_some())
            .collect();
        for node in members {
            self.close_inserted_details_if_needed(node);
        }
    }
}
