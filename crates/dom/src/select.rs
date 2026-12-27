//! HTML option selectedness/dirtiness. Attributes represent defaults only.
use super::{Document, Mutation, Namespace, NodeData, NodeId};

#[derive(Clone, Copy)]
pub(super) struct OptionState {
    selected: bool,
    dirty: bool,
}

impl Document {
    /// The option's HTML-aware text, used by its IDL text and fallback value.
    pub fn option_text(&self, option: NodeId) -> String {
        let mut text = String::new();
        let mut pending = vec![self.children(option)];
        while let Some(children) = pending.last_mut() {
            let Some(node) = children.next() else {
                pending.pop();
                continue;
            };
            match &self.node(node).data {
                NodeData::Text(value) => text.push_str(value),
                NodeData::Element(element)
                    if (element.tag == "script" && matches!(element.ns, Namespace::Html | Namespace::Svg))
                        || (element.tag == "img" && element.ns == Namespace::Html) => {}
                _ if self.first_child(node).is_some() => pending.push(self.children(node)),
                _ => {}
            }
        }
        text.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// An explicit value is used verbatim. Only an attribute in no namespace
    /// supplies the value, even when a namespaced attribute has the same name.
    pub fn option_value(&self, option: NodeId) -> String {
        self.attr(option, "value")
            .filter(|_| self.attr_namespace(option, "value").is_none())
            .map(str::to_owned)
            .unwrap_or_else(|| self.option_text(option))
    }

    /// The HTML list of options excludes nested select/datalist/option subtrees.
    pub fn select_options(&self, select: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack: Vec<_> = self.children(select).collect();
        stack.reverse();
        while let Some(n) = stack.pop() {
            match self.tag(n) {
                Some("option") => out.push(n),
                Some("select" | "datalist" | "hr") => continue,
                _ => {
                    let mut children: Vec<_> = self.children(n).collect();
                    children.reverse();
                    stack.extend(children);
                }
            }
        }
        out
    }

    pub fn option_select(&self, option: NodeId) -> Option<NodeId> {
        let mut p = self.parent(option);
        while let Some(n) = p {
            match self.tag(n) {
                Some("select") => return Some(n),
                Some("option" | "datalist" | "hr") => return None,
                _ => p = self.parent(n),
            }
        }
        None
    }

    /// Append blank options as one fragment insertion and normalize the
    /// select once, after all options are linked.
    pub fn append_empty_options(&mut self, select: NodeId, count: usize) -> Vec<NodeId> {
        let mut options = Vec::with_capacity(count);
        for _ in 0..count {
            let option = self.create_element("option", vec![]);
            self.append_child_inner(select, option);
            options.push(option);
        }
        self.normalize_select(select);
        options
    }

    /// The select a selectedcontent can mirror, excluding nested selects
    /// and selectedcontent in an option or another selectedcontent.
    pub fn selectedcontent_select(&self, selectedcontent: NodeId) -> Option<NodeId> {
        let mut select = None;
        let mut parent = self.parent(selectedcontent);
        while let Some(node) = parent {
            if let Some(element) = self.element(node).filter(|el| el.ns == Namespace::Html) {
                match element.tag.as_str() {
                    "select" if select.is_none() => select = Some(node),
                    "select" | "option" | "selectedcontent" => return None,
                    _ => {}
                }
            }
            parent = self.parent(node);
        }
        select
    }

    /// Display copies that reflect this select's current option.
    pub fn selectedcontent_elements(&self, select: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.descendants(select).filter(move |&node| {
            self.element(node).is_some_and(|el| el.ns == Namespace::Html && el.tag == "selectedcontent")
                && self.selectedcontent_select(node) == Some(select)
        })
    }

    /// Replace the display copy and return added and removed child nodes
    /// for the caller's mutation and custom-element notifications.
    pub fn replace_selectedcontent(&mut self, target: NodeId, option: Option<NodeId>) -> (Vec<NodeId>, Vec<NodeId>) {
        fn excluded(doc: &Document, node: NodeId) -> bool {
            doc.element(node).is_some_and(|el| match el.ns {
                Namespace::Html => matches!(el.tag.as_str(), "script" | "frame" | "iframe" | "embed" | "object"),
                Namespace::Svg => el.tag == "script",
                _ => false,
            })
        }
        let source: Vec<_> = option.into_iter().flat_map(|node| self.children(node)).collect();
        let mut added = Vec::new();
        for node in source {
            if excluded(self, node) { continue; }
            let copy = self.clone_subtree(node, true);
            for descendant in self.shadow_including_descendants(copy) {
                if excluded(self, descendant) { self.detach(descendant); }
            }
            added.push(copy);
        }
        let removed = self.children(target).collect();
        self.clear_children(target);
        for &node in &added { self.append_child(target, node); }
        (added, removed)
    }

    pub fn is_option_selected(&self, option: NodeId) -> bool {
        self.option_states.get(&option).map_or_else(|| self.attr(option, "selected").is_some(), |s| s.selected)
    }

    pub fn first_selected_option(&self, select: NodeId) -> Option<NodeId> {
        self.select_options(select).into_iter().find(|&node| self.is_option_selected(node))
    }

    pub fn option_disabled(&self, option: NodeId) -> bool {
        self.attr(option, "disabled").is_some()
            || self.parent(option).is_some_and(|p| self.is_element(p, "optgroup") && self.attr(p, "disabled").is_some())
    }

    fn write_option_selected(&mut self, option: NodeId, selected: bool, dirty: bool) {
        let old = self.is_option_selected(option);
        let state = self.option_states.entry(option).or_insert(OptionState { selected: old, dirty: false });
        state.selected = selected;
        state.dirty |= dirty;
        if old != selected {
            self.control_epoch += 1;
            // Same invalidation signal as checkedness; no attribute is changed.
            self.record(Mutation::Attr { node: option, name: "selected".into(), old: old.then(String::new) });
        }
    }

    /// Option() overrides initial selectedness without setting dirtiness.
    pub fn initialize_option_selected(&mut self, option: NodeId, selected: bool) {
        self.write_option_selected(option, selected, false);
    }

    fn deselect_other_options(&mut self, select: NodeId, chosen: NodeId) {
        if self.attr(select, "multiple").is_none() {
            for n in self.select_options(select) {
                if n != chosen { self.write_option_selected(n, false, false); }
            }
        }
    }

    /// The option.selected setter (also used by native multiple-selection UI).
    pub fn set_option_selected(&mut self, option: NodeId, selected: bool) {
        self.write_option_selected(option, selected, true);
        if let Some(select) = self.option_select(option) {
            if selected { self.deselect_other_options(select, option); }
            self.normalize_select(select);
        }
    }

    /// select.value/selectedIndex select only the first match, even on multiple.
    /// A missing match leaves no selection; automatic fallback must not run here.
    pub fn set_select_index(&mut self, select: NodeId, index: Option<usize>) {
        for (i, n) in self.select_options(select).into_iter().enumerate() {
            let chosen = Some(i) == index;
            self.write_option_selected(n, chosen, chosen);
        }
    }

    pub fn reset_select(&mut self, select: NodeId) {
        for n in self.select_options(select) {
            let selected = self.attr(n, "selected").is_some();
            self.write_option_selected(n, selected, false);
            self.option_states.get_mut(&n).unwrap().dirty = false;
        }
        self.normalize_select(select);
    }

    pub(super) fn normalize_select(&mut self, select: NodeId) {
        if self.attr(select, "multiple").is_some() { return; }
        let options = self.select_options(select);
        let mut last = None;
        for &n in &options {
            if self.is_option_selected(n) {
                if let Some(previous) = last { self.write_option_selected(previous, false, false); }
                last = Some(n);
            }
        }
        let size = self.attr(select, "size").and_then(|s| s.parse::<u32>().ok()).filter(|&s| s > 0).unwrap_or(1);
        if last.is_none() && size == 1 {
            if let Some(n) = options.into_iter().find(|&n| !self.option_disabled(n)) {
                self.write_option_selected(n, true, false);
            }
        }
    }

    pub(super) fn select_for_option_change(&self, parent: NodeId, child: NodeId) -> Option<NodeId> {
        let select = if self.is_element(parent, "select") { Some(parent) } else { self.option_select(parent) };
        select.filter(|_| self.descendants(child).any(|n| self.is_element(n, "option")))
    }

    pub(super) fn select_options_inserted(&mut self, parent: NodeId, child: NodeId) {
        if let Some(select) = self.select_for_option_change(parent, child) {
            let selected: Vec<_> = self.select_options(select).into_iter()
                .filter(|&n| (n == child || self.is_ancestor(child, n)) && self.is_option_selected(n)).collect();
            for n in selected { self.deselect_other_options(select, n); }
            self.normalize_select(select);
        }
    }

    pub(super) fn select_attribute_changed(&mut self, node: NodeId, name: &str, had: bool, has: bool) {
        if self.is_element(node, "option") && name == "selected" && had != has {
            let dirty = self.option_states.get(&node).is_some_and(|s| s.dirty);
            if !dirty {
                self.write_option_selected(node, has, false);
                if has {
                    if let Some(select) = self.option_select(node) { self.deselect_other_options(select, node); }
                }
            }
            if let Some(select) = self.option_select(node) { self.normalize_select(select); }
        } else if self.is_element(node, "select") && matches!(name, "multiple" | "size") {
            self.normalize_select(node);
        } else if matches!(self.tag(node), Some("option" | "optgroup")) && name == "disabled" {
            if let Some(select) = self.option_select(node) { self.normalize_select(select); }
        }
    }
}
