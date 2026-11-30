//! Ownership of built-in form controls in the DOM tree.
use super::{Document, Namespace, NodeId};

impl Document {
    pub fn is_form(&self, node: NodeId) -> bool {
        self.element(node).is_some_and(|e| e.ns == Namespace::Html && e.tag == "form")
    }

    pub fn is_listed_form_control(&self, node: NodeId) -> bool {
        self.element(node).is_some_and(|e| e.ns == Namespace::Html
            && matches!(e.tag.as_str(), "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea"))
    }

    pub fn is_submit_button(&self, node: NodeId) -> bool {
        let Some(element) = self.element(node).filter(|e| e.ns == Namespace::Html) else { return false };
        let ty = element.attr("type");
        let is_type = |keyword| ty.is_some_and(|ty| ty.eq_ignore_ascii_case(keyword));
        match element.tag.as_str() {
            "input" => is_type("submit") || is_type("image"),
            "button" => is_type("submit") || (!is_type("button") && !is_type("reset")
                && element.attr("command").is_none() && element.attr("commandfor").is_none()
                && self.parent(node).is_none_or(|parent| !self.is_element(parent, "select"))),
            _ => false,
        }
    }

    pub fn form_control_disabled(&self, node: NodeId) -> bool {
        if self.attr(node, "disabled").is_some() {
            return true;
        }
        let mut child = node;
        let mut parent = self.parent(child);
        while let Some(ancestor) = parent {
            if self.is_element(ancestor, "fieldset") && self.attr(ancestor, "disabled").is_some()
                && self.child_elements(ancestor).find(|&n| self.is_element(n, "legend")) != Some(child) {
                return true;
            }
            child = ancestor;
            parent = self.parent(child);
        }
        false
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
