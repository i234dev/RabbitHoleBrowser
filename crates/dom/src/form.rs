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

    pub fn is_image_submit_button(&self, node: NodeId) -> bool {
        self.is_element(node, "input") && self.form_attribute(node, "type")
            .is_some_and(|value| value.eq_ignore_ascii_case("image"))
    }

    pub fn image_submit_coordinates(&self, node: NodeId) -> (i32, i32) {
        self.image_submit_coordinates.get(&node).copied().unwrap_or_default()
    }

    pub fn set_image_submit_coordinates(&mut self, node: NodeId, coordinates: (i32, i32)) {
        self.image_submit_coordinates.insert(node, coordinates);
    }

    pub fn submission_uses_dialog(&self, form: NodeId, submitter: Option<NodeId>) -> bool {
        submitter.and_then(|node| self.form_attribute(node, "formmethod"))
            .or_else(|| self.form_attribute(form, "method"))
            .is_some_and(|value| value.eq_ignore_ascii_case("dialog"))
    }

    pub fn submission_dialog(&self, form: NodeId) -> Option<NodeId> {
        self.parent(form).and_then(|parent| self.ancestor_or_self(parent, |node| self.is_element(node, "dialog")))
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

    pub fn button_type(&self, node: NodeId) -> &'static str {
        let ty = self.form_attribute(node, "type");
        if ty.is_some_and(|ty| ty.eq_ignore_ascii_case("reset")) {
            "reset"
        } else if self.is_submit_button(node) {
            "submit"
        } else {
            "button"
        }
    }

    pub fn button_command(&self, node: NodeId) -> &str {
        let value = self.form_attribute(node, "command").unwrap_or_default();
        if value.starts_with("--") { return value; }
        ["toggle-popover", "show-popover", "hide-popover", "close", "request-close", "show-modal"]
            .into_iter().find(|keyword| value.eq_ignore_ascii_case(keyword)).unwrap_or_default()
    }

    pub fn button_command_target(&self, source: NodeId) -> Option<NodeId> {
        if let Some(&target) = self.explicit_command_targets.get(&source) {
            return self.is_shadow_including_inclusive_ancestor(self.tree_root(target), source).then_some(target);
        }
        let id = self.form_attribute(source, "commandfor")?;
        self.first_id_match(self.tree_root(source), id)
    }

    pub fn set_button_command_target(&mut self, source: NodeId, target: NodeId) {
        self.explicit_command_targets.insert(source, target);
    }

    pub fn button_can_invoke_command(&self, node: NodeId) -> bool {
        self.is_element(node, "button") && self.is_connected(node) && !self.form_control_disabled(node)
            && (self.form_attribute(node, "type").is_some_and(|ty| ty.eq_ignore_ascii_case("button"))
                || self.form_owner(node).is_none())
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

    fn first_id_match(&self, root: NodeId, id: &str) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        if let Some(known) = self.known_attr_candidates("id", id) {
            let mut found = known.iter().copied().filter(|&n| self.form_attribute(n, "id") == Some(id) && (n == root || self.is_ancestor(root, n)));
            let first = found.next();
            // (Which of several comes first is seen in the tree.)
            if found.all(|n| Some(n) == first) {
                return first;
            }
        }
        self.descendants(root).find(|&node| self.form_attribute(node, "id") == Some(id))
    }

    fn form_attribute(&self, node: NodeId, name: &str) -> Option<&str> {
        self.attr(node, name).filter(|_| self.attr_namespace(node, name).is_none())
    }

    fn follow_shadow_reference(&self, mut element: NodeId) -> Option<NodeId> {
        while let Some(root) = self.shadow_root(element) {
            let Some(id) = self.shadow_reference_target(root) else { break };
            element = self.first_id_match(root, id)?;
        }
        Some(element)
    }

    fn nearest_form_ancestor(&self, control: NodeId) -> Option<NodeId> {
        self.parent(control).and_then(|parent| self.ancestor_or_self(parent, |n| self.is_form(n)))
    }

    /// A connected control with a form attribute uses the first matching ID
    /// in its own tree. Otherwise it uses its closest form ancestor.
    pub fn form_owner(&self, control: NodeId) -> Option<NodeId> {
        self.form_association(control).map(|(owner, _)| owner)
    }

    /// The form as seen from the control's tree, without exposing a target
    /// hidden by a shadow root.
    pub fn reflected_form_owner(&self, control: NodeId) -> Option<NodeId> {
        self.form_association(control).map(|(_, exposed)| exposed)
    }

    /// The suggestions source, reflected without exposing a shadow descendant.
    pub fn reflected_input_list(&self, input: NodeId) -> Option<NodeId> {
        let id = self.form_attribute(input, "list")?;
        if self.form_attribute(input, "type").is_some_and(|ty| {
            ["hidden", "password", "checkbox", "radio", "file", "submit", "image", "reset", "button"]
                .iter().any(|state| ty.eq_ignore_ascii_case(state))
        }) {
            return None;
        }
        let exposed = self.first_id_match(self.tree_root(input), id)?;
        let source = self.follow_shadow_reference(exposed)?;
        self.element(source).is_some_and(|el| el.ns == Namespace::Html && el.tag == "datalist")
            .then_some(exposed)
    }

    fn form_association(&self, control: NodeId) -> Option<(NodeId, NodeId)> {
        if let Some(id) = self.form_attribute(control, "form").filter(|_| self.is_connected(control)) {
            let exposed = self.first_id_match(self.tree_root(control), id)?;
            let owner = self.follow_shadow_reference(exposed)?;
            return self.is_form(owner).then_some((owner, exposed));
        }
        self.nearest_form_ancestor(control).map(|form| (form, form))
    }

    /// Built-in listed controls of the form in tree order, including controls
    /// outside the form explicitly associated by ID.
    pub fn form_controls(&self, form: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.form_controls_with(form, |_| false)
    }

    /// The matching controls also include caller-supplied custom controls.
    pub fn form_controls_with<'a>(
        &'a self, form: NodeId, custom_control: impl Fn(NodeId) -> bool + Copy + 'a,
    ) -> impl Iterator<Item = NodeId> + 'a {
        let listed = move |node| self.is_listed_form_control(node) || custom_control(node);
        let root = self.tree_root(form);
        let connected = self.is_connected(form);
        let referenced = connected && self.shadow_host(root).is_some_and(|host| self.follow_shadow_reference(host) == Some(form));
        let explicit = self.form_attribute(form, "id")
            .filter(|id| connected && self.first_id_match(root, id) == Some(form));
        let start = if explicit.is_some() { root } else { form };
        let in_tree = (!referenced).then(|| self.descendants(start)).into_iter().flatten().filter(move |&node| {
            listed(node)
                && match self.form_attribute(node, "form").filter(|_| connected) {
                    Some(id) => explicit == Some(id),
                    None => self.nearest_form_ancestor(node) == Some(form),
                }
        });
        let cross_tree = referenced.then(|| self.shadow_including_descendants(Self::ROOT)).into_iter().flatten()
            .filter(move |&node| listed(node) && self.form_owner(node) == Some(form));
        in_tree.chain(cross_tree)
    }
}
