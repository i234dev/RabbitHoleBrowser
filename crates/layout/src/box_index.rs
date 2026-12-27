//! Finding the box of an element without walking the box tree each time.
//!
//! Scripts, frames and pictures ask for boxes by element, often for many
//! after one layout. The walk ([`walk_path`]) goes down the boxes of the
//! element's ancestors and looks at every sibling on the way. Once those
//! walks have cost about as much as one pass over the tree, one pass is
//! made and each later question only climbs.

use crate::tree::{LayoutBox, LayoutTree};
use rabbithole_dom::{Document, NodeId};
use std::cell::{Cell, OnceCell};

const NONE: u32 = u32::MAX;

#[derive(Debug)]
struct Entry {
    /// The entry of the parent box, and which of its children this is.
    parent: u32,
    child: u32,
    node: u32,
    /// Are the elements of the boxes around it ancestors of its element
    /// (the root's is not looked at)?
    inside_ancestors: bool,
}

/// Where the first box of each element is, in tree order. Boxes inside
/// generated ones are left out, as the walk leaves them out.
#[derive(Debug)]
struct Index {
    /// [`Document::epoch`] it was made at.
    epoch: u64,
    entries: Vec<Entry>,
    first: Vec<u32>,
}

/// What a layout tree remembers to answer questions about boxes. It lives
/// as long as the tree: a new layout starts without it.
#[derive(Debug, Default)]
pub(crate) struct BoxLookup {
    /// Boxes looked at by walks so far.
    walked: Cell<usize>,
    index: OnceCell<Index>,
    /// The paths to the `position: fixed` boxes that are in no other one.
    fixed: OnceCell<Vec<Vec<u32>>>,
}

impl Index {
    fn build(root: &LayoutBox, doc: &Document) -> Index {
        /// `around`: the element of the nearest box with one, and whether
        /// that box is itself inside those of its ancestors.
        fn add(ix: &mut Index, doc: &Document, b: &LayoutBox, parent: u32, child: u32, around: (Option<NodeId>, bool)) {
            let at = ix.entries.len() as u32;
            let mut inner = around;
            if let Some(n) = b.node.filter(|_| parent != NONE) {
                let below = |a: NodeId| std::iter::successors(Some(n), |&n| doc.flat_parent(n)).any(|n| n == a);
                inner = (Some(n), around.1 && n < doc.nodes.len() && around.0.is_none_or(below));
            }
            ix.entries.push(Entry { parent, child, node: b.node.map_or(NONE, |n| n as u32), inside_ancestors: inner.1 });
            if let Some(first) = b.node.and_then(|n| ix.first.get_mut(n)).filter(|f| **f == NONE) {
                *first = at;
            }
            for (i, c) in b.children.iter().enumerate() {
                if c.pseudo.is_none() {
                    add(ix, doc, c, at, i as u32, inner);
                }
            }
        }
        let mut ix = Index { epoch: doc.epoch(), entries: Vec::new(), first: vec![NONE; doc.nodes.len()] };
        add(&mut ix, doc, root, NONE, 0, (None, true));
        ix
    }

    /// `Err` when the first box of `node` is inside a box of an element
    /// that is not one of its ancestors: the walk does not enter those, and
    /// may find another one.
    fn path(&self, doc: &Document, node: NodeId) -> Result<Option<Vec<usize>>, ()> {
        let Some(&at) = self.first.get(node) else { return Err(()) };
        if at == NONE {
            return Ok(None);
        }
        let mut path = Vec::new();
        let mut at = &self.entries[at as usize];
        if self.epoch == doc.epoch() {
            if !at.inside_ancestors {
                return Err(());
            }
            while at.parent != NONE {
                path.push(at.child as usize);
                at = &self.entries[at.parent as usize];
            }
            path.reverse();
            return Ok(Some(path));
        }
        // The document changed, but not what is laid out: ask it again.
        // The ancestors come in the order of the boxes: one climb meets all.
        let mut ancestor = doc.flat_parent(node);
        let mut met = NONE;
        while at.parent != NONE {
            path.push(at.child as usize);
            at = &self.entries[at.parent as usize];
            // (The root is never compared.)
            if at.parent == NONE || at.node == NONE || at.node == met {
                continue;
            }
            loop {
                let Some(a) = ancestor else { return Err(()) };
                ancestor = doc.flat_parent(a);
                if a == at.node as usize {
                    met = at.node;
                    break;
                }
            }
        }
        path.reverse();
        Ok(Some(path))
    }
}

impl LayoutTree {
    /// Child-index path from the root to the box of `node`: what
    /// [`walk_path`] finds.
    pub(crate) fn box_path(&self, doc: &Document, node: NodeId) -> Option<Vec<usize>> {
        let lookup = &self.lookup;
        // (A document has about as many boxes as nodes, or fewer.)
        let index = match lookup.index.get() {
            None if lookup.walked.get() > doc.nodes.len() => Some(lookup.index.get_or_init(|| Index::build(&self.root, doc))),
            index => index,
        };
        if let Some(Ok(path)) = index.map(|ix| ix.path(doc, node)) {
            debug_assert_eq!(path, walk_path(&self.root, doc, node, &mut 0));
            return path;
        }
        let mut looked = 0;
        let path = walk_path(&self.root, doc, node, &mut looked);
        lookup.walked.set(lookup.walked.get() + looked);
        path
    }

    /// The `position: fixed` boxes that are in no other one, in tree order. Every point asked
    /// about looks at them first: the tree is walked for them once per layout.
    pub(crate) fn fixed_boxes(&self) -> Vec<&LayoutBox> {
        fn add(b: &LayoutBox, path: &mut Vec<u32>, out: &mut Vec<Vec<u32>>) {
            if b.fixed {
                out.push(path.clone());
                return;
            }
            for (i, c) in b.children.iter().enumerate() {
                path.push(i as u32);
                add(c, path, out);
                path.pop();
            }
        }
        let paths = self.lookup.fixed.get_or_init(|| {
            #[cfg(test)]
            FIXED_WALKS.with(|w| w.set(w.get() + 1));
            let mut out = Vec::new();
            add(&self.root, &mut Vec::new(), &mut out);
            out
        });
        paths.iter().map(|path| path.iter().fold(&self.root, |b, &i| &b.children[i as usize])).collect()
    }

    /// Make the index now (tests).
    #[cfg(test)]
    pub(crate) fn index_boxes(&self, doc: &Document) {
        self.lookup.walked.set(doc.nodes.len() + 1);
    }
}

#[cfg(test)]
rabbithole_tls::thread_local! {
    /// Walks for the fixed boxes on this thread.
    pub(crate) static FIXED_WALKS: Cell<usize> = const { Cell::new(0) };
}

/// The path to the box of `node`, descending only into anonymous boxes and
/// boxes of `node`'s DOM ancestors.
pub(crate) fn walk_path(root: &LayoutBox, doc: &Document, node: NodeId, looked: &mut usize) -> Option<Vec<usize>> {
    if node >= doc.nodes.len() {
        return None;
    }
    if root.node == Some(node) {
        return Some(Vec::new());
    }
    // Boxes follow the flat tree (shadow trees under their host, slotted
    // nodes under their slot).
    let mut ancestors = crate::tree::flat_ancestors(doc, node);
    *looked += ancestors.len();
    ancestors.sort_unstable();
    fn walk(b: &LayoutBox, node: NodeId, anc: &[NodeId], path: &mut Vec<usize>, looked: &mut usize) -> bool {
        for (i, c) in b.children.iter().enumerate() {
            *looked += 1;
            if c.pseudo.is_some() {
                continue;
            }
            match c.node {
                Some(n) if n == node => {
                    path.push(i);
                    return true;
                }
                Some(n) if anc.binary_search(&n).is_err() => continue,
                _ => {}
            }
            path.push(i);
            if walk(c, node, anc, path, looked) {
                return true;
            }
            path.pop();
        }
        false
    }
    let mut path = Vec::new();
    walk(root, node, &ancestors, &mut path, looked).then_some(path)
}
