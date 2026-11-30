//! Ownership of built-in form controls in the DOM tree.
use super::{Document, Namespace, NodeId};

impl Document {
    fn is_form(&self, node: NodeId) -> bool {
        self.element(node).is_some_and(|e| e.ns == Namespace::Html && e.tag == "form")
    }

    pub fn is_listed_form_control(&self, node: NodeId) -> bool {
        self.element(node).is_some_and(|e| e.ns == Namespace::Html
            && matches!(e.tag.as_str(), "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea"))
    }

    fn first_form_id_match(&self, root: NodeId, id: &str) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        self.descendants(root).find(|&node| self.attr(node, "id") == Some(id))
            .filter(|&node| self.is_form(node))
    }

    fn nearest_form_ancestor(&self, control: NodeId) -> Option<NodeId> {
        self.parent(control).and_then(|parent| self.ancestor_or_self(parent, |n| self.is_form(n)))
    }

    /// A connected control with a form attribute uses the first matching ID
    /// in its own tree. Otherwise it uses its closest form ancestor.
    pub fn form_owner(&self, control: NodeId) -> Option<NodeId> {
        if let Some(id) = self.attr(control, "form").filter(|_| self.is_connected(control)) {
            return self.first_form_id_match(self.tree_root(control), id);
        }
        self.nearest_form_ancestor(control)
    }

    /// Built-in listed controls of the form in tree order, including controls
    /// outside the form explicitly associated by ID.
    pub fn form_controls(&self, form: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let root = self.tree_root(form);
        let connected = self.is_connected(form);
        let explicit = self.attr(form, "id")
            .filter(|id| connected && self.first_form_id_match(root, id) == Some(form));
        let start = if explicit.is_some() { root } else { form };
        self.descendants(start).filter(move |&node| {
            self.is_listed_form_control(node)
                && match self.attr(node, "form").filter(|_| connected) {
                    Some(id) => explicit == Some(id),
                    None => self.nearest_form_ancestor(node) == Some(form),
                }
        })
    }
}
