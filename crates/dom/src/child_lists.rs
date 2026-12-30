//! Which nodes have a list of children in script (`childNodes`), and what
//! changed in them that their lists do not show yet.

use crate::{Document, NodeId};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// What happened to the children of a node with a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildChange {
    /// `child` came after `prev` (first of all when None).
    Added { child: NodeId, prev: Option<NodeId> },
    /// The child after `prev` (the first one when None) went.
    Removed { prev: Option<NodeId> },
    /// Too much to tell one by one.
    Many,
}

/// More changes than this are not told one by one.
const MOST: u32 = 16;

struct Watched {
    /// The number that the owner of the list gave it.
    list: u64,
    /// How many of its changes the queue has, if it is the queue of `turn`.
    waiting: u32,
    turn: u32,
}

/// The changes of all documents of the thread that nobody took yet.
struct Queue {
    /// By list, in order.
    changes: RefCell<Vec<(u64, ChildChange)>>,
    waiting: Cell<bool>,
    /// How often it was emptied.
    turn: Cell<u32>,
    tell: Cell<Option<fn()>>,
}

impl Queue {
    #[inline]
    fn push(&self, list: u64, change: ChildChange) {
        self.changes.borrow_mut().push((list, change));
        if !self.waiting.replace(true) {
            if let Some(tell) = self.tell.get() { tell(); }
        }
    }
}

rabbithole_tls::thread_local! {
    static QUEUE: Queue = const { Queue { changes: RefCell::new(Vec::new()), waiting: Cell::new(false), turn: Cell::new(0), tell: Cell::new(None) } };
}

/// Call `tell` on this thread when the first change waits.
pub fn on_change(tell: fn()) {
    QUEUE.with(|queue| queue.tell.set(Some(tell)));
}

/// Swap the changes since the last call into `changes`, which is empty; `false`: there are none.
#[inline]
pub fn take_changes(changes: &mut Vec<(u64, ChildChange)>) -> bool {
    QUEUE.with(|queue| {
        if !queue.waiting.replace(false) { return false; }
        queue.turn.set(queue.turn.get().wrapping_add(1));
        std::mem::swap(&mut *queue.changes.borrow_mut(), changes);
        true
    })
}

/// Does a change wait?
#[inline]
pub fn changes_wait() -> bool {
    QUEUE.with(|queue| queue.waiting.get())
}

/// Tell of `change` later (it is not one of the document's own).
pub fn queue_change(list: u64, change: ChildChange) {
    QUEUE.with(|queue| queue.push(list, change));
}

/// Drop what waits for `list`.
pub fn drop_changes(list: u64) {
    QUEUE.with(|queue| queue.changes.borrow_mut().retain(|&(of, _)| of != list));
}

/// Most documents have no list for as long as they live: then this is one
/// pointer in them, and all that a change has to look at.
#[derive(Default)]
pub(super) struct ChildLists {
    watched: Option<Box<HashMap<NodeId, Watched, BuildHasherDefault<NodeHasher>>>>,
}

/// Nodes are small numbers: spread them.
#[derive(Default)]
struct NodeHasher(u64);

impl Hasher for NodeHasher {
    fn write(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|&byte| self.write_usize(byte as usize));
    }
    fn write_usize(&mut self, node: usize) {
        self.0 = (self.0 ^ node as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(26);
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

// The lists are those of the nodes of the original.
impl Clone for ChildLists {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Document {
    /// From now on take note of the changes of `parent`'s children for `list`.
    pub fn watch_children(&mut self, parent: NodeId, list: u64) {
        self.child_lists.watched.get_or_insert_default().insert(parent, Watched { list, waiting: 0, turn: 0 });
    }

    #[inline]
    pub fn has_child_lists(&self) -> bool {
        self.child_lists.watched.is_some()
    }

    /// The list that changes of `parent`'s children are noted for.
    #[inline]
    pub fn child_list(&self, parent: NodeId) -> Option<u64> {
        self.child_lists.watched.as_ref()?.get(&parent).map(|watched| watched.list)
    }

    /// `parent` has no list any more: the one it had.
    pub fn unwatch_children(&mut self, parent: NodeId) -> Option<u64> {
        self.child_lists.watched.as_mut()?.remove(&parent).map(|watched| watched.list)
    }

    #[inline]
    pub(super) fn note_child_change(&mut self, parent: NodeId, change: ChildChange) {
        if self.child_lists.watched.is_some() {
            self.note_watched_child(parent, change);
        }
    }

    #[inline(never)]
    fn note_watched_child(&mut self, parent: NodeId, change: ChildChange) {
        let Some(watched) = self.child_lists.watched.as_mut().and_then(|watched| watched.get_mut(&parent)) else { return };
        QUEUE.with(|queue| {
            let turn = queue.turn.get();
            if watched.turn != turn { (watched.turn, watched.waiting) = (turn, 0); }
            watched.waiting = watched.waiting.saturating_add(1);
            match watched.waiting {
                0..=MOST => queue.push(watched.list, change),
                n if n == MOST + 1 => queue.push(watched.list, ChildChange::Many),
                _ => {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn taken() -> Vec<(u64, ChildChange)> {
        let mut changes = Vec::new();
        take_changes(&mut changes);
        changes
    }

    #[test]
    fn only_watched_children_are_noted() {
        let mut doc = Document::new();
        let [list, other, a, b, c] = [(); 5].map(|_| doc.create_element("p", Vec::new()));
        doc.append_child(list, a);
        doc.watch_children(list, 7);
        doc.append_child(other, b);
        assert!(!changes_wait());
        doc.insert_before(list, b, Some(a));
        doc.append_child(list, c);
        doc.detach(a);
        assert_eq!(taken(), [
            (7, ChildChange::Added { child: b, prev: None }),
            (7, ChildChange::Added { child: c, prev: Some(a) }),
            (7, ChildChange::Removed { prev: Some(b) }),
        ]);
        for _ in 0..40 {
            doc.detach(c);
            doc.append_child(list, c);
        }
        let changes = taken();
        assert_eq!((changes.len(), changes.last()), (MOST as usize + 1, Some(&(7, ChildChange::Many))));
        doc.unwatch_children(list);
        doc.detach(b);
        assert!(!changes_wait());
    }
}
