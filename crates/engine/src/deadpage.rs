//! The passive memory of a page that was replaced (its DOM nodes, styles,
//! layout boxes, display list, ...), freed in slices from the embedder's
//! loop instead of in the navigation (see `rabbithole_js::heap::Passive`).
//!
//! Only parts without side effects move here: everything else of the page
//! (scripts, timers, media, frames' hosts, counters) is dropped by
//! `Page`'s own drop, at the navigation.
use rabbithole_dom::Node;
use rabbithole_layout::{DisplayItem, LayoutBox, LayoutTree};
use rabbithole_script::js::heap::Passive;
use rabbithole_style::{StyledTree, Stylesheet};
use std::time::Instant;

use crate::Page;

/// Elements dropped between two clock reads.
const CHUNK: usize = 64;

pub(crate) struct DeadPage {
    nodes: Vec<Node>,
    boxes: Vec<LayoutBox>,
    items: Vec<DisplayItem>,
    style_vecs: Vec<Vec<Option<std::rc::Rc<rabbithole_style::ComputedStyle>>>>,
    sheets: Vec<Stylesheet>,
    /// Dropped whole, in one step each, after the pieces above.
    rest: Vec<Box<dyn std::any::Any>>,
}

impl DeadPage {
    /// Take the big passive parts out of `page` (leaving cheap empty ones).
    pub(crate) fn take(page: &mut Page) -> DeadPage {
        let nodes = std::mem::take(&mut page.doc.nodes);
        let mut tree = std::mem::replace(&mut page.layout, LayoutTree::empty());
        let root = std::mem::replace(&mut tree.root, LayoutTree::empty().root);
        let mut list = std::mem::take(&mut page.display_list);
        let items = std::mem::take(&mut list.items);
        let mut styled = std::mem::replace(&mut page.styles, StyledTree::empty());
        let style_vecs = vec![
            std::mem::take(&mut styled.styles),
            std::mem::take(&mut styled.before),
            std::mem::take(&mut styled.after),
            std::mem::take(&mut styled.marker),
            std::mem::take(&mut styled.first_letter),
            std::mem::take(&mut styled.first_line),
        ];
        let sheets = std::mem::take(&mut page.sheets);
        let incr = std::mem::take(&mut page.incr);
        let images = std::mem::take(&mut page.images);
        let backgrounds = std::mem::take(&mut page.background_images);
        let rest: Vec<Box<dyn std::any::Any>> = vec![
            Box::new(incr) as Box<dyn std::any::Any>,
            Box::new(images),
            Box::new(backgrounds),
            Box::new((tree, list, styled)),
        ];
        DeadPage { nodes, boxes: vec![root], items, style_vecs, sheets, rest }
    }
}

impl Passive for DeadPage {
    fn step(&mut self, deadline: Instant) -> bool {
        // Layout boxes: one at a time, its children taken out first so that
        // no drop recurses through the tree.
        let mut n = 0usize;
        while let Some(mut b) = self.boxes.pop() {
            self.boxes.append(&mut b.children);
            drop(b);
            n += 1;
            if n % CHUNK == 0 && Instant::now() >= deadline {
                return true;
            }
        }
        macro_rules! chunks {
            ($v:expr) => {
                while !$v.is_empty() {
                    let keep = $v.len().saturating_sub(CHUNK);
                    $v.truncate(keep);
                    if Instant::now() >= deadline {
                        return true;
                    }
                }
            };
        }
        chunks!(self.nodes);
        chunks!(self.items);
        for v in self.style_vecs.iter_mut() {
            chunks!(v);
        }
        chunks!(self.sheets);
        while let Some(r) = self.rest.pop() {
            drop(r);
            if Instant::now() >= deadline {
                return !self.rest.is_empty();
            }
        }
        false
    }
}
