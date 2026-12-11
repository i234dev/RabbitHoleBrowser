//! On-demand memory census of a page (diagnostics only).
//!
//! The JS part is exact shallow accounting (see `rabbithole_js::heap::HeapCensus`).
//! The non-JS parts are estimates; each field says how it is computed.

use super::*;
use rabbithole_layout::{DisplayItem, InlineItem, LayoutBox, LineBox};
use rabbithole_script::js::heap::HeapCensus;
use std::mem::size_of;

/// Result of [`Page::memory_census`].
#[derive(Debug, Default, Clone)]
pub struct PageCensus {
    /// JS heap census of each distinct script heap (main realm first, then
    /// frames that have their own heap), labelled.
    pub js: Vec<(String, HeapCensus)>,
    /// DOM nodes (all documents of the page and its frames).
    pub dom_nodes: usize,
    /// `nodes.capacity() * size_of::<Node>()` plus element tag / attribute
    /// strings and text node strings, measured by their `capacity()`.
    pub dom_bytes: usize,
    /// Of `dom_bytes`: text and comment string capacities.
    pub dom_text_bytes: usize,
    /// Of `dom_bytes`: tag + attribute strings and attribute vectors.
    pub dom_attr_bytes: usize,
    /// Distinct `Rc<ComputedStyle>` (by pointer) and their bytes
    /// (`size_of::<ComputedStyle>()` each, shallow: heap data owned by a
    /// style, e.g. font family lists, is not followed) plus the per-node
    /// pointer vectors of the styled tree (capacity * 8 each).
    pub styles: usize,
    pub style_bytes: usize,
    /// Layout boxes (recursive count) and bytes: `size_of::<LayoutBox>()`
    /// per box + children / items / lines / fragments vector capacities
    /// (shallow; text strings are `Rc<str>` shared with nodes and not
    /// followed).
    pub layout_boxes: usize,
    pub layout_bytes: usize,
    pub layout_items: usize,
    pub layout_lines: usize,
    /// Display list: items, `items.capacity() * size_of::<DisplayItem>()`,
    /// plus hit-test entries / scopes capacities.
    pub display_items: usize,
    pub display_bytes: usize,
    pub display_hit_bytes: usize,
    pub size_layout_box: usize,
    pub size_display_item: usize,
    pub size_dom_node: usize,
    pub size_computed_style: usize,
    /// Images (existing accounting, see `PageMemory`).
    pub memory: PageMemory,
}

impl PageCensus {
    /// Non-JS bytes accounted for.
    pub fn non_js_bytes(&self) -> usize {
        self.dom_bytes + self.style_bytes + self.layout_bytes + self.display_bytes + self.display_hit_bytes + self.memory.image_bytes + self.memory.anim_bytes
    }

    /// Readable lines (one per part).
    pub fn lines(&self) -> Vec<String> {
        let mut v = Vec::new();
        for (label, c) in &self.js {
            v.push(format!("js[{label}] {}", c.one_line()));
            for l in c.detail_lines() {
                v.push(format!("js[{label}]   {l}"));
            }
        }
        v.push(format!("dom nodes={} bytes={} text={} attrs={} (Node={}B)", self.dom_nodes, self.dom_bytes, self.dom_text_bytes, self.dom_attr_bytes, self.size_dom_node));
        v.push(format!("style unique={} bytes={} (ComputedStyle={}B)", self.styles, self.style_bytes, self.size_computed_style));
        v.push(format!("layout boxes={} bytes={} items={} lines={} (LayoutBox={}B)", self.layout_boxes, self.layout_bytes, self.layout_items, self.layout_lines, self.size_layout_box));
        v.push(format!("display items={} bytes={} hit_bytes={} (DisplayItem={}B)", self.display_items, self.display_bytes, self.display_hit_bytes, self.size_display_item));
        v.push(format!("images n={} pixel_bytes={} anim_bytes={}", self.memory.images, self.memory.image_bytes, self.memory.anim_bytes));
        v
    }

    /// One compact line for the logs.
    pub fn one_line(&self) -> String {
        format!(
            "census dom={}K({}) style={}K layout={}K({}) dl={}K({}) img={}K",
            self.dom_bytes / 1024,
            self.dom_nodes,
            self.style_bytes / 1024,
            self.layout_bytes / 1024,
            self.layout_boxes,
            (self.display_bytes + self.display_hit_bytes) / 1024,
            self.display_items,
            (self.memory.image_bytes + self.memory.anim_bytes) / 1024
        )
    }
}

fn layout_box(b: &LayoutBox, c: &mut PageCensus) {
    c.layout_boxes += 1;
    c.layout_bytes += size_of::<LayoutBox>() + b.children.capacity().saturating_sub(b.children.len()) * size_of::<LayoutBox>();
    c.layout_bytes += b.items.capacity() * size_of::<InlineItem>() + b.lines.capacity() * size_of::<LineBox>();
    c.layout_items += b.items.len();
    c.layout_lines += b.lines.len();
    for l in &b.lines {
        c.layout_bytes += l.fragments.capacity() * size_of::<rabbithole_layout::Fragment>();
    }
    for ch in &b.children {
        layout_box(ch, c);
    }
}

impl Page {
    /// Measure what the page holds (see [`PageCensus`]). Walks everything
    /// once; call it on demand only.
    pub fn memory_census(&mut self) -> PageCensus {
        let mut c = PageCensus {
            size_layout_box: size_of::<LayoutBox>(),
            size_display_item: size_of::<DisplayItem>(),
            size_dom_node: size_of::<rabbithole_dom::Node>(),
            size_computed_style: size_of::<rabbithole_style::computed::ComputedStyle>(),
            ..Default::default()
        };
        c.memory = self.memory_report();
        let mut heaps: HashSet<usize> = HashSet::new();
        let mut styles: HashSet<usize> = HashSet::new();
        self.census_into(&mut c, "main".to_string(), &mut heaps, &mut styles);
        c.styles = styles.len();
        c.style_bytes += c.styles * c.size_computed_style;
        c
    }

    fn census_into(&mut self, c: &mut PageCensus, label: String, heaps: &mut HashSet<usize>, styles: &mut HashSet<usize>) {
        use rabbithole_dom::NodeData;
        c.dom_nodes += self.doc.nodes.len();
        c.dom_bytes += self.doc.nodes.capacity() * size_of::<rabbithole_dom::Node>();
        for n in &self.doc.nodes {
            match &n.data {
                NodeData::Element(e) => {
                    let mut b = e.tag.capacity() + e.attrs.capacity() * size_of::<(String, String)>();
                    for (k, v) in &e.attrs {
                        b += k.capacity() + v.capacity();
                    }
                    c.dom_bytes += b;
                    c.dom_attr_bytes += b;
                }
                NodeData::Text(t) | NodeData::Comment(t) => {
                    c.dom_bytes += t.capacity();
                    c.dom_text_bytes += t.capacity();
                }
                _ => {}
            }
        }
        let st = &self.styles;
        for v in [&st.styles, &st.before, &st.after, &st.marker, &st.first_letter, &st.first_line] {
            c.style_bytes += v.capacity() * size_of::<Option<Rc<rabbithole_style::computed::ComputedStyle>>>();
            for s in v.iter().flatten() {
                styles.insert(Rc::as_ptr(s) as usize);
            }
        }
        layout_box(&self.layout.root, c);
        c.display_items += self.display_list.items.len();
        c.display_bytes += self.display_list.items.capacity() * size_of::<DisplayItem>();
        let h = &self.display_list.hits;
        c.display_hit_bytes += h.entries.capacity() * size_of::<rabbithole_layout::HitEntry>() + h.scopes.capacity() * size_of::<rabbithole_layout::HitScopeNode>();
        if let Some(host) = self.script.host.as_mut() {
            let realm = host.realm();
            if heaps.insert(&realm.heap as *const _ as usize) {
                c.js.push((label.clone(), realm.heap_census()));
            }
        }
        for (i, child) in self.frames.children.iter_mut().enumerate() {
            if let Some(p) = child.page.as_mut() {
                p.census_into(c, format!("{label}/frame{i}"), heaps, styles);
            }
        }
    }
}
