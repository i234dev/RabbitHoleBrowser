//! What the user entered and has not submitted. The engine notes where the
//! user edited or chose; whether something is still held there is read from
//! the document, so a value a script emptied or restored no longer counts.
use super::{Document, NodeId};

impl Document {
    /// The user typed into, or chose in, this control or editing host.
    pub fn note_user_entry(&mut self, node: NodeId) {
        if !self.user_entries.contains(&node) {
            self.user_entries.push(node);
        }
    }

    /// The form's data has been sent.
    pub fn forget_user_entries(&mut self, form: NodeId) {
        if self.user_entries.is_empty() {
            return;
        }
        let controls: Vec<NodeId> = self.form_controls(form).collect();
        let mut entries = std::mem::take(&mut self.user_entries);
        entries.retain(|&n| !controls.contains(&n) && !self.is_ancestor(form, n));
        self.user_entries = entries;
    }

    /// The page has been given what this control holds.
    pub fn forget_user_entry(&mut self, node: NodeId) {
        self.user_entries.retain(|&n| n != node);
    }

    /// A one-line field that says it is for searching.
    pub fn is_search_field(&self, node: NodeId) -> bool {
        let is = |n, name, value: &str| self.attr(n, name).is_some_and(|v| v.eq_ignore_ascii_case(value));
        self.tag(node) == Some("input")
            && (is(node, "type", "search") || is(node, "role", "searchbox") || is(node, "enterkeyhint", "search")
                || std::iter::successors(self.parent(node), |&n| self.parent(n)).any(|n| self.tag(n) == Some("search") || is(n, "role", "search")))
    }

    pub fn holds_user_entry(&self) -> bool {
        self.user_entries.iter().any(|&n| self.is_connected(n) && self.keeps_entry(n))
    }

    pub(crate) fn keeps_entry(&self, node: NodeId) -> bool {
        let checkable = || self.attr(node, "type").is_some_and(|t| t.eq_ignore_ascii_case("checkbox") || t.eq_ignore_ascii_case("radio"));
        match self.tag(node) {
            Some("input") if checkable() => self.checkedness.get(&node).is_some_and(|&c| c != self.attr(node, "checked").is_some()),
            // (A framework may copy the value into the default as the user
            // types: any text counts, and so does emptying a filled control.)
            Some("input" | "textarea") => self.control_values.get(&node).is_some_and(|v| !v.is_empty() || *v != self.default_control_text(node)),
            Some("select") => {
                let options = self.select_options(node);
                let any_default = self.attr(node, "multiple").is_some() || options.iter().any(|&o| self.attr(o, "selected").is_some());
                options.iter().enumerate().any(|(i, &o)| {
                    let default = if any_default { self.attr(o, "selected").is_some() } else { i == 0 };
                    self.is_option_selected(o) != default
                })
            }
            _ => self.descendants(node).any(|n| self.text(n).is_some_and(|t| !t.trim().is_empty()) || self.tag(n) == Some("img")),
        }
    }
}
