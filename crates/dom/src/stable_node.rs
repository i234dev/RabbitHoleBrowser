use crate::{Document, DocumentWeak, NodeId};
use std::collections::HashMap;
use std::sync::{Arc, RwLock, Weak};

/// A node already exposed to a consumer that stores its address across an
/// adoption, such as a persistent template attachment or an open parser.
#[derive(Clone, Debug)]
pub struct StableNode(Arc<RwLock<NodeLocation>>);

pub struct WeakStableNode(Weak<RwLock<NodeLocation>>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeLocation {
    pub document: DocumentWeak,
    pub node: NodeId,
}

impl StableNode {
    pub fn location(&self) -> NodeLocation {
        self.0.read().expect("node location lock poisoned").clone()
    }

    pub fn downgrade(&self) -> WeakStableNode {
        WeakStableNode(Arc::downgrade(&self.0))
    }

    fn move_to(&self, document: DocumentWeak, node: NodeId) {
        *self.0.write().expect("node location lock poisoned") = NodeLocation { document, node };
    }
}

impl WeakStableNode {
    pub fn location(&self) -> Option<NodeLocation> {
        self.0.upgrade().map(|node| StableNode(node).location())
    }
}

#[derive(Default)]
pub(crate) struct StableNodes(HashMap<NodeId, Weak<RwLock<NodeLocation>>>);

impl Clone for StableNodes {
    fn clone(&self) -> Self {
        // A snapshot is a separate arena and cannot relocate original nodes.
        Self::default()
    }
}

impl Document {
    pub fn stable_node(&mut self, node: NodeId) -> StableNode {
        if let Some(location) = self.stable_nodes.0.get(&node).and_then(Weak::upgrade) {
            return StableNode(location);
        }
        let location = NodeLocation { document: self.live_point_identity(), node };
        let stable = Arc::new(RwLock::new(location));
        self.stable_nodes.0.insert(node, Arc::downgrade(&stable));
        StableNode(stable)
    }

    pub fn take_stable_node(&mut self, node: NodeId) -> Option<StableNode> {
        self.stable_nodes.0.remove(&node)?.upgrade().map(StableNode)
    }

    /// Bind existing node identities to the adopted copies in this arena.
    pub fn move_stable_node_here(&mut self, node: NodeId, stable: StableNode) {
        stable.move_to(self.live_point_identity(), node);
        self.stable_nodes.0.insert(node, Arc::downgrade(&stable.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_node_location_follows_the_adoption() {
        let mut source = Document::new();
        let original = source.create_text("moving");
        let tracked = source.stable_node(original);
        let second_reference = source.stable_node(original);
        let mut snapshot = source.clone();
        assert!(snapshot.take_stable_node(original).is_none());
        let mut target = Document::new();
        let copy = target.import_subtree(&source, original);
        target.move_stable_node_here(copy, source.take_stable_node(original).unwrap());
        assert_eq!(tracked.location(), second_reference.location());
        assert!(tracked.location().document.is_for_live_points(&target));
        assert_eq!(tracked.location().node, copy);
        assert!(source.take_stable_node(original).is_none());
    }
}
