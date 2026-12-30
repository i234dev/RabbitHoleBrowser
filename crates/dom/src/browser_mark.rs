//! What the user had the browser do to elements of the page, without a trace
//! in the tree: no attribute, class or event. The style engine applies the
//! marks after the cascade, over anything the page says.
use super::{Document, Mutation, NodeId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserMark {
    /// Not rendered, and out of the way: as a modal it holds nothing inert,
    /// and a close request passes it by.
    Hide,
    /// The root or the body: what it does to keep the page from scrolling
    /// does not count.
    Free,
    /// The box the page scrolls in, when that is not the viewport: it
    /// scrolls up and down again.
    Scroll,
    /// The root or the body: its `pointer-events: none` does not count.
    Press,
    /// Its `inert` attribute does not count.
    Reach,
    /// It is rendered even if a rule of the user's hides it.
    Keep,
}

impl Document {
    /// (Asked for every element that is styled: one test without marks.)
    #[inline]
    pub fn browser_mark(&self, node: NodeId) -> Option<BrowserMark> {
        if self.browser_marks.is_empty() { None } else { self.browser_marks.get(&node).copied() }
    }

    /// Put or take away the mark of an element, which is styled again.
    pub fn set_browser_mark(&mut self, node: NodeId, mark: Option<BrowserMark>) {
        let old = match mark {
            Some(mark) => self.browser_marks.insert(node, mark),
            None => self.browser_marks.remove(&node),
        };
        if old != mark { self.record(Mutation::Node { node }); }
    }

    /// The elements with this mark.
    pub fn browser_marked(&self, mark: BrowserMark) -> Vec<NodeId> {
        self.browser_marks.iter().filter(|(_, m)| **m == mark).map(|(&n, _)| n).collect()
    }

    /// The document gives way to another in its place (`document.open()`).
    pub(crate) fn forget_browser_marks(&mut self) {
        self.browser_marks.clear();
    }

    pub fn hidden_by_browser(&self, node: NodeId) -> bool {
        self.browser_mark(node) == Some(BrowserMark::Hide)
    }

    /// The controls and editing hosts that hold something the user entered.
    pub fn user_entry_nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.user_entries.iter().copied().filter(|&n| self.is_connected(n) && self.keeps_entry(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hidden_modal_holds_nothing_and_a_mark_is_no_change_of_the_tree() {
        let mut doc = Document::new();
        let html = doc.create_element("html", Vec::new());
        doc.append_child(Document::ROOT, html);
        let (page, dialog) = (doc.create_element("main", vec![("inert".into(), String::new())]), doc.create_element("dialog", vec![("open".into(), String::new())]));
        doc.append_child(html, page);
        doc.append_child(html, dialog);
        doc.top_layer.push(dialog);
        let before = doc.serialize(Document::ROOT, false);
        assert!(doc.is_inert(html) && doc.is_inert(page) && !doc.is_inert(dialog));
        assert_eq!(doc.last_open_dialog().map(|d| d.0), Some(dialog));
        doc.set_browser_mark(dialog, Some(BrowserMark::Hide));
        assert!(!doc.is_inert(html) && doc.is_inert(page) && doc.last_open_dialog().is_none());
        doc.set_browser_mark(page, Some(BrowserMark::Reach));
        assert!(!doc.is_inert(page));
        assert_eq!(doc.serialize(Document::ROOT, false), before);
        doc.set_browser_mark(dialog, None);
        assert!(doc.is_inert(html) && doc.browser_mark(dialog).is_none());
    }
}
