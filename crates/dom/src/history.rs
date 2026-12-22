//! Document-owned editing history. Entries contain arena indices, never
//! references to a document, a script wrapper, or another realm.
use crate::{ControlSelection, Document, NodeId, SelectionRange};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

const MAX_STEPS: usize = 100;
const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_NODES: usize = 4096;

#[derive(Default)]
pub(super) struct History {
    pub(super) pending: Option<Box<Entry>>,
    stacks: Option<Box<Stacks>>,
}

// A cloned document is a different editing session, even if its arena
// initially has the same layout.
impl Clone for History {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl History {
    pub(super) fn has_stacks(&self) -> bool {
        self.stacks.is_some()
    }

    // Assigning a pristine control's current value still sets its dirty
    // flag. The adjacent undo/redo steps must agree with that state.
    pub(super) fn mark_control_dirty(&mut self, host: NodeId) {
        let Some(stacks) = &mut self.stacks else { return };
        for (stack, redo) in [(&mut stacks.undo, false), (&mut stacks.redo, true)] {
            let change = stack.iter_mut().rev().filter(|entry| entry.host == host).find_map(|entry| {
                let same_control = |change: &&mut Change| matches!(change, Change::Control { node, .. } if *node == host);
                if redo {
                    entry.changes.iter_mut().find(same_control)
                } else {
                    entry.changes.iter_mut().rev().find(same_control)
                }
            });
            if let Some(Change::Control { was_dirty, is_dirty, .. }) = change {
                *(if redo { was_dirty } else { is_dirty }) = true;
            }
        }
    }

    // A mutation the history ignores moved the epoch from `before` to
    // `after`: the adjacent steps keep their typing group and replay check.
    pub(super) fn carry_epoch(&mut self, before: u64, after: u64) {
        let Some(stacks) = &mut self.stacks else { return };
        for entry in [stacks.undo.back_mut(), stacks.redo.back_mut()].into_iter().flatten() {
            if entry.epoch == before {
                entry.epoch = after;
            }
        }
    }

    pub(super) fn forget_control(&mut self, host: NodeId) {
        if let Some(stacks) = &mut self.stacks {
            stacks.undo.retain(|entry| entry.host != host);
            stacks.redo.retain(|entry| entry.host != host);
        }
    }
}

#[derive(Default)]
struct Stacks {
    undo: VecDeque<Box<Entry>>,
    redo: VecDeque<Box<Entry>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    Control(ControlSelection),
    Dom(Option<SelectionRange>),
}

impl Selection {
    fn read(doc: &Document, host: NodeId) -> Self {
        if matches!(doc.tag(host), Some("input" | "textarea")) {
            Self::Control(doc.control_selection(host))
        } else {
            Self::Dom(doc.selection())
        }
    }

    fn restore(self, doc: &mut Document, host: NodeId) {
        match self {
            Self::Control(s) => doc.set_control_selection(host, s.start, s.end, s.direction),
            Self::Dom(Some(s)) => {
                let bound = |mut point: crate::BoundaryPoint| {
                    if point.node != host && !doc.is_ancestor(host, point.node) {
                        // Script may have removed a selection endpoint that
                        // the edit itself did not touch.
                        return crate::BoundaryPoint { node: host, offset: 0 };
                    }
                    point.offset = point.offset.min(doc.node_length(point.node));
                    point
                };
                let (anchor, focus) = (bound(s.anchor()), bound(s.focus()));
                doc.set_selection(anchor, focus);
            }
            Self::Dom(None) => doc.clear_selection(),
        }
    }
}

// Keep only the changed span, including when a caller replaced the entire
// string. Work at scalar boundaries so both directions are valid UTF-8.
struct Replacement {
    start: usize,
    old_hash: u64,
    new_hash: u64,
    old: String,
    new: String,
}

impl Replacement {
    fn fingerprint(text: &str) -> u64 {
        let mut hash = DefaultHasher::new();
        text.hash(&mut hash);
        hash.finish()
    }

    fn between(a: &str, b: &str, limit: usize) -> Option<Self> {
        let mut start = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
        while !a.is_char_boundary(start) || !b.is_char_boundary(start) {
            start -= 1;
        }
        let (original_a, original_b) = (a, b);
        let (a, b) = (&a[start..], &b[start..]);
        let mut suffix = a.bytes().rev().zip(b.bytes().rev()).take_while(|(x, y)| x == y).count();
        while !a.is_char_boundary(a.len() - suffix) || !b.is_char_boundary(b.len() - suffix) {
            suffix -= 1;
        }
        let (old, new) = (&a[..a.len() - suffix], &b[..b.len() - suffix]);
        (old.len() + new.len() <= limit).then(|| Self {
            start,
            old_hash: Self::fingerprint(original_a),
            new_hash: Self::fingerprint(original_b),
            old: old.into(),
            new: new.into(),
        })
    }

    fn parts(&self, redo: bool) -> (&str, &str) {
        if redo {
            (&self.old, &self.new)
        } else {
            (&self.new, &self.old)
        }
    }
}

enum Change {
    Child {
        parent: NodeId,
        child: NodeId,
        prev: Option<NodeId>,
        next: Option<NodeId>,
        inserted: bool,
    },
    Text {
        node: NodeId,
        delta: Replacement,
    },
    Control {
        node: NodeId,
        delta: Replacement,
        was_dirty: bool,
        is_dirty: bool,
    },
    Attribute {
        node: NodeId,
        name: String,
        old: Option<String>,
        new: Option<String>,
    },
    Namespace {
        node: NodeId,
        name: String,
        old: Option<String>,
        new: Option<String>,
    },
}

pub(super) struct Entry {
    host: NodeId,
    before: Selection,
    after: Selection,
    generation: u64,
    epoch: u64,
    typing: bool,
    paragraph_split_floor: Option<NodeId>,
    bytes: usize,
    nodes: usize,
    overflow: bool,
    changes: Vec<Change>,
    locations: Vec<Location>,
}

impl Entry {
    fn limit(&self) -> usize {
        MAX_BYTES.saturating_sub(self.bytes + (std::mem::size_of::<Change>() + std::mem::size_of::<Location>()))
    }

    fn push(&mut self, change: Change, bytes: usize) {
        self.bytes += bytes + (std::mem::size_of::<Change>() + std::mem::size_of::<Location>());
        if self.bytes <= MAX_BYTES && self.nodes <= MAX_NODES {
            self.changes.push(change);
        } else {
            self.overflow = true;
        }
    }

    pub(super) fn text(&mut self, node: NodeId, old: &str, new: &str, dirty: Option<(bool, bool)>) {
        if self.overflow {
            return;
        }
        let Some(delta) = Replacement::between(old, new, self.limit()) else {
            self.overflow = true;
            return;
        };
        let bytes = delta.old.len() + delta.new.len();
        let change = match dirty {
            Some((was_dirty, is_dirty)) => Change::Control {
                node,
                delta,
                was_dirty,
                is_dirty,
            },
            None => Change::Text { node, delta },
        };
        self.push(change, bytes);
    }

    pub(super) fn attribute(
        &mut self,
        node: NodeId,
        name: &str,
        old: Option<&str>,
        new: Option<&str>,
        namespace: bool,
    ) {
        if self.overflow || old == new {
            return;
        }
        let bytes = name.len() + old.map_or(0, str::len) + new.map_or(0, str::len);
        if bytes > self.limit() {
            self.overflow = true;
            return;
        }
        let (name, old, new) = (name.into(), old.map(str::to_owned), new.map(str::to_owned));
        let change = if namespace {
            Change::Namespace { node, name, old, new }
        } else {
            Change::Attribute { node, name, old, new }
        };
        self.push(change, bytes);
    }
}

impl Document {
    /// Begin after the cancellable default action was accepted. Nested
    /// callers must let the owner close the transaction.
    pub fn begin_edit(&mut self, host: NodeId, typing: bool) -> bool {
        self.begin_edit_record(host, typing, None)
    }

    /// Begin an Enter transaction, identifying the nodes it creates so an
    /// undo can follow an explicitly relocated paragraph within this host.
    pub fn begin_paragraph_split(&mut self, host: NodeId) -> bool {
        self.begin_edit_record(host, false, Some(self.nodes.len()))
    }

    fn begin_edit_record(&mut self, host: NodeId, typing: bool, paragraph_split_floor: Option<NodeId>) -> bool {
        if self.history.pending.is_some() || !self.is_connected(host) {
            return false;
        }
        let before = Selection::read(self, host);
        self.history.pending = Some(Box::new(Entry {
            host,
            before,
            after: before,
            generation: self.selection_generation(),
            epoch: self.epoch(),
            typing,
            paragraph_split_floor,
            bytes: 0,
            nodes: 0,
            overflow: false,
            changes: Vec::new(),
            locations: Vec::new(),
        }));
        true
    }

    pub fn end_edit(&mut self) {
        let Some(mut entry) = self.history.pending.take() else {
            return;
        };
        if entry.overflow {
            self.history = History::default();
            return;
        }
        if entry.changes.is_empty() {
            if !entry.typing {
                self.break_edit_group();
            }
            return;
        }
        entry.after = Selection::read(self, entry.host);
        // Recover the location of each operation from the finished tree.
        // Only touched links and ancestor chains enter this scratch table.
        let mut view = Preflight::default();
        for change in entry.changes.iter().rev() {
            let location = view.location(self, entry.host, change.target());
            if location.root != entry.host && location.root == Document::ROOT {
                self.history = History::default();
                return;
            }
            entry.locations.push(location);
            if let Change::Child {
                parent,
                child,
                prev,
                next,
                inserted,
            } = change
            {
                if !view.child(self, *parent, *child, *prev, *next, !*inserted) {
                    self.history = History::default();
                    return;
                }
            }
        }
        entry.locations.reverse();
        let generation = self.selection_generation();
        let epoch = self.epoch();
        let stacks = self.history.stacks.get_or_insert_with(Default::default);
        stacks.redo.clear();
        let join = stacks.undo.back_mut().filter(|prev| {
            entry.typing
                && prev.typing
                && prev.host == entry.host
                && prev.after == entry.before
                && prev.generation == entry.generation
                && prev.epoch == entry.epoch
                && prev.bytes + entry.bytes <= MAX_BYTES
                && prev.nodes + entry.nodes <= MAX_NODES
        });
        if let Some(prev) = join {
            prev.changes.append(&mut entry.changes);
            prev.locations.append(&mut entry.locations);
            prev.after = entry.after;
            prev.generation = generation;
            prev.epoch = epoch;
            prev.bytes += entry.bytes;
            prev.nodes += entry.nodes;
        } else {
            entry.generation = generation;
            entry.epoch = epoch;
            stacks.undo.push_back(entry);
        }
        while stacks.undo.len() > MAX_STEPS
            || stacks.undo.iter().map(|e| e.bytes).sum::<usize>() > MAX_BYTES
            || stacks.undo.iter().map(|e| e.nodes).sum::<usize>() > MAX_NODES
        {
            stacks.undo.pop_front();
        }
    }

    pub fn break_edit_group(&mut self) {
        if let Some(e) = self.history.stacks.as_mut().and_then(|s| s.undo.back_mut()) {
            e.typing = false;
        }
    }

    fn history_entry(&self, redo: bool) -> Option<(usize, &Entry)> {
        if self.history.pending.is_some() {
            return None;
        }
        let stacks = self.history.stacks.as_ref()?;
        let stack = if redo { &stacks.redo } else { &stacks.undo };
        stack.iter().enumerate().rev().find_map(|(i, entry)| {
            self.is_connected(entry.host).then_some((i, entry.as_ref()))
        })
    }

    /// The latest connected editing target in document order of operations,
    /// with its transaction epoch to recheck after a cancellable event.
    pub fn edit_history_step(&self, redo: bool) -> Option<(NodeId, u64)> {
        self.history_entry(redo).map(|(_, entry)| (entry.host, entry.epoch))
    }

    #[cfg(test)]
    fn can_replay_edit(&self, host: NodeId, redo: bool) -> bool {
        self.edit_history_step(redo).is_some_and(|(node, _)| node == host)
    }

    /// Validate every operation before applying the first one. The bindings
    /// publish observer records between steps without holding a DOM borrow.
    pub fn prepare_edit_replay(&mut self, host: NodeId, redo: bool) -> Option<EditReplay> {
        let (index, entry) = self.history_entry(redo)?;
        if entry.host != host {
            return None;
        }
        let stacks = self.history.stacks.as_mut()?;
        let stack = if redo { &mut stacks.redo } else { &mut stacks.undo };
        stack.truncate(index + 1);
        let mut entry = stack.pop_back()?;
        let valid = {
            let mut scratch = Preflight::default();
            (0..entry.changes.len()).all(|i| {
                let index = if redo { i } else { entry.changes.len() - 1 - i };
                let change = &entry.changes[index];
                scratch.location(self, host, change.target()) == entry.locations[index] && scratch.check(self, change, redo)
            })
        };
        if !(valid || !redo && entry.rebase_paragraph_undo(self)) {
            let stacks = self.history.stacks.as_mut()?;
            (if redo { &mut stacks.redo } else { &mut stacks.undo }).clear();
            return None;
        }
        Some(EditReplay {
            entry,
            redo,
            pos: 0,
            identity: self.weak_identity(),
        })
    }

    #[cfg(test)]
    fn replay_edit(&mut self, host: NodeId, redo: bool) -> bool {
        let Some(mut replay) = self.prepare_edit_replay(host, redo) else {
            return false;
        };
        while replay.advance(self).is_some() {}
        replay.finish(self)
    }

    pub(super) fn history_child(&mut self, parent: NodeId, child: NodeId, prev: Option<NodeId>, next: Option<NodeId>, inserted: bool) {
        let entry = self.history.pending.as_ref().unwrap();
        if entry.overflow {
            return;
        }
        let retained = self.descendants(child).take(MAX_NODES + 1 - entry.nodes).count();
        let entry = self.history.pending.as_mut().unwrap();
        entry.nodes += retained;
        entry.push(
            Change::Child {
                parent,
                child,
                prev,
                next,
                inserted,
            },
            0,
        );
    }

    fn history_control_text(&self, node: NodeId) -> String {
        self.control_values.get(&node).cloned().unwrap_or_else(|| self.default_control_text(node))
    }
}

impl Entry {
    fn rebase_paragraph_undo(&mut self, doc: &Document) -> bool {
        let Some(floor) = self.paragraph_split_floor else { return false };
        let host = self.host;
        let inserted: HashSet<_> = self.changes.iter().filter_map(|change| match change {
            Change::Child { child, inserted: true, .. } if *child >= floor
                && doc.element(*child).is_some() && doc.editing_host(*child) == Some(host) => Some(*child),
            _ => None,
        }).collect();
        if inserted.is_empty() {
            return false;
        }

        let mut scratch = Preflight::default();
        let mut rebased = Vec::new();
        for (index, change) in self.changes.iter().enumerate().rev() {
            // Only a node created by this split can be removed from a
            // different parent. Preserve its live anchors for a later redo.
            let relocated = match change {
                Change::Child { parent, child, inserted: true, .. } if inserted.contains(child) => {
                    let links = *scratch.links(doc, *child);
                    links.parent.filter(|p| p != parent && doc.editing_host(*p) == Some(host))
                        .map(|p| (p, *child, links.prev, links.next))
                }
                _ => None,
            };
            let target = relocated.map_or_else(|| change.target(), |(parent, ..)| parent);
            let location = scratch.location(doc, host, target);
            if location != self.locations[index] && relocated.is_none() {
                // A split can contain its former sibling after script moves
                // it. Undo keeps that subtree intact even if it is detached
                // by an earlier operation in this replay.
                let moves_with_split = doc.editing_host(target) == Some(host)
                    && doc.ancestor_or_self(target, |node| inserted.contains(&node)).is_some()
                    && (location.root == host || inserted.contains(&location.root));
                if !moves_with_split {
                    return false;
                }
            }
            let valid = match relocated {
                Some((parent, child, prev, next)) => scratch.child(doc, parent, child, prev, next, false),
                None => scratch.check(doc, change, false),
            };
            if !valid {
                return false;
            }
            rebased.push((index, location, relocated));
        }
        drop(scratch);

        for (index, location, relocated) in rebased {
            self.locations[index] = location;
            if let Some((parent, child, prev, next)) = relocated {
                self.changes[index] = Change::Child { parent, child, prev, next, inserted: true };
            }
        }
        true
    }
}

/// Mutations produced by a replay step. The bindings use the same observer
/// and custom-element notification functions as a direct DOM operation.
pub enum EditMutation {
    Children {
        parent: NodeId,
        child: NodeId,
        added: bool,
        siblings: Option<(Option<NodeId>, Option<NodeId>)>,
    },
    Text {
        node: NodeId,
        old: String,
    },
    Attribute {
        node: NodeId,
        name: String,
        old: Option<String>,
        new: Option<String>,
    },
    Other,
}

pub struct EditReplay {
    entry: Box<Entry>,
    redo: bool,
    pos: usize,
    identity: crate::DocumentWeak,
}

impl EditReplay {
    pub fn advance(&mut self, doc: &mut Document) -> Option<EditMutation> {
        if self.pos >= self.entry.changes.len() || !self.identity.is_for(doc) {
            return None;
        }
        let i = if self.redo {
            self.pos
        } else {
            self.entry.changes.len() - 1 - self.pos
        };
        self.pos += 1;
        Some(self.entry.changes[i].apply(doc, self.redo))
    }

    pub fn finish(mut self, doc: &mut Document) -> bool {
        if self.pos != self.entry.changes.len() || !self.identity.is_for(doc) {
            return false;
        }
        let sel = if self.redo { self.entry.after } else { self.entry.before };
        sel.restore(doc, self.entry.host);
        self.entry.typing = false;
        let stacks = doc.history.stacks.get_or_insert_with(Default::default);
        (if self.redo { &mut stacks.undo } else { &mut stacks.redo }).push_back(self.entry);
        true
    }
}

impl Change {
    fn target(&self) -> NodeId {
        match self {
            Self::Child { parent, .. } => *parent,
            Self::Text { node, .. }
            | Self::Control { node, .. }
            | Self::Attribute { node, .. }
            | Self::Namespace { node, .. } => *node,
        }
    }

    fn apply(&self, doc: &mut Document, redo: bool) -> EditMutation {
        match self {
            Self::Child {
                parent,
                child,
                prev,
                next,
                inserted,
            } => {
                let added = *inserted == redo;
                let siblings = if added {
                    let anchor = match next {
                        Some(node) if doc.parent(*node) != Some(*parent) => prev.and_then(|p| doc.next_sibling(p)),
                        _ => *next,
                    };
                    doc.insert_before(*parent, *child, anchor);
                    None
                } else {
                    let siblings = (doc.prev_sibling(*child), doc.next_sibling(*child));
                    doc.detach(*child);
                    Some(siblings)
                };
                EditMutation::Children { parent: *parent, child: *child, added, siblings }
            }
            Self::Text { node, delta } => {
                let current = doc.char_data(*node).unwrap();
                let offset = current[..delta.start].encode_utf16().count();
                let (from, to) = delta.parts(redo);
                let old = doc
                    .replace_data(*node, offset, from.encode_utf16().count(), to)
                    .unwrap();
                EditMutation::Text { node: *node, old }
            }
            Self::Control {
                node,
                delta,
                was_dirty,
                is_dirty,
            } => {
                let dirty = if redo { is_dirty } else { was_dirty };
                if *dirty {
                    let (from, to) = delta.parts(redo);
                    let mut text = doc.history_control_text(*node);
                    text.replace_range(delta.start..delta.start + from.len(), to);
                    doc.write_control_value(*node, Some(&text), false);
                } else {
                    doc.write_control_value(*node, None, false);
                }
                EditMutation::Other
            }
            Self::Attribute { node, name, old, new } => {
                let html = doc.is_html;
                doc.is_html = false; // name already has its stored case
                doc.set_attr(*node, name, if redo { new } else { old }.as_deref());
                doc.is_html = html;
                let (old, new) = if redo { (old, new) } else { (new, old) };
                EditMutation::Attribute {
                    node: *node,
                    name: name.clone(),
                    old: old.clone(),
                    new: new.clone(),
                }
            }
            Self::Namespace { node, name, old, new } => {
                doc.set_attr_namespace(*node, name, if redo { new } else { old }.as_deref());
                EditMutation::Other
            }
        }
    }
}

// Simulate touched fields before the first real mutation. Script can have
// removed an anchor or edited text since the entry was made.
#[derive(Default)]
struct Preflight<'a> {
    links: HashMap<NodeId, Links>,
    strings: HashMap<(NodeId, bool), String>,
    dirty: HashMap<NodeId, bool>,
    attrs: HashMap<(NodeId, &'a str, bool), Option<&'a str>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Location {
    parent: Option<NodeId>,
    root: NodeId,
}

#[derive(Clone, Copy)]
struct Links {
    parent: Option<NodeId>,
    prev: Option<NodeId>,
    next: Option<NodeId>,
    last: Option<NodeId>,
}

impl<'a> Preflight<'a> {
    fn links(&mut self, doc: &Document, node: NodeId) -> &mut Links {
        self.links.entry(node).or_insert_with(|| {
            let n = doc.node(node);
            Links {
                parent: n.parent,
                prev: n.prev_sibling,
                next: n.next_sibling,
                last: n.last_child,
            }
        })
    }

    fn location(&self, doc: &Document, host: NodeId, node: NodeId) -> Location {
        let parent_of = |n: NodeId| self.links.get(&n).map_or_else(|| doc.parent(n), |link| link.parent);
        let mut root = node;
        while root != host {
            let Some(parent) = parent_of(root) else { break };
            root = parent;
        }
        Location {
            parent: parent_of(node),
            root,
        }
    }

    fn child(&mut self, doc: &Document, parent: NodeId, child: NodeId, prev: Option<NodeId>, mut next: Option<NodeId>, inserting: bool) -> bool {
        let c = *self.links(doc, child);
        let prev = if inserting {
            if c.parent.is_some() {
                return false;
            }
            if next.is_some_and(|n| self.links(doc, n).parent != Some(parent)) {
                // A removed right-hand sibling must not invalidate a
                // position still anchored by its left-hand sibling.
                let Some(prev) = prev.filter(|p| self.links(doc, *p).parent == Some(parent)) else { return false };
                next = self.links(doc, prev).next;
            }
            let mut p = Some(parent);
            while let Some(n) = p {
                if n == child {
                    return false;
                }
                p = self.links(doc, n).parent;
            }
            match next {
                Some(n) => self.links(doc, n).prev,
                None => self.links(doc, parent).last,
            }
        } else {
            if c.parent != Some(parent) {
                return false;
            }
            // Removing the same child is still valid after script has
            // reordered its siblings inside the same parent.
            next = c.next;
            c.prev
        };
        if let Some(n) = prev {
            self.links(doc, n).next = if inserting { Some(child) } else { next };
        }
        let left = if inserting { Some(child) } else { prev };
        if let Some(n) = next {
            self.links(doc, n).prev = left;
        } else {
            self.links(doc, parent).last = left;
        }
        let c = self.links(doc, child);
        c.parent = inserting.then_some(parent);
        c.prev = if inserting { prev } else { None };
        c.next = if inserting { next } else { None };
        true
    }

    fn check(&mut self, doc: &'a Document, change: &'a Change, redo: bool) -> bool {
        match change {
            Change::Child {
                parent,
                child,
                prev,
                next,
                inserted,
            } => self.child(doc, *parent, *child, *prev, *next, *inserted == redo),
            Change::Text { node, delta } | Change::Control { node, delta, .. } => {
                let control = matches!(change, Change::Control { .. });
                if let Change::Control {
                    was_dirty, is_dirty, ..
                } = change
                {
                    let dirty = self
                        .dirty
                        .entry(*node)
                        .or_insert_with(|| doc.control_values.contains_key(node));
                    if *dirty != if redo { *was_dirty } else { *is_dirty } {
                        return false;
                    }
                    *dirty = if redo { *is_dirty } else { *was_dirty };
                    // Clearing the dirty value reveals the current default.
                    // A script may have changed it independently of the edit.
                    let result_hash = if redo { delta.new_hash } else { delta.old_hash };
                    if !*dirty && Replacement::fingerprint(&doc.default_control_text(*node)) != result_hash {
                        return false;
                    }
                }
                let text = self.strings.entry((*node, control)).or_insert_with(|| {
                    if control {
                        doc.history_control_text(*node)
                    } else {
                        doc.char_data(*node).unwrap_or_default().into()
                    }
                });
                let (from, to) = delta.parts(redo);
                if Replacement::fingerprint(text) != if redo { delta.old_hash } else { delta.new_hash } {
                    return false;
                }
                let range = delta.start..delta.start + from.len();
                if text.get(range.clone()) != Some(from) {
                    return false;
                }
                text.replace_range(range, to);
                true
            }
            Change::Attribute { node, name, old, new } | Change::Namespace { node, name, old, new } => {
                let ns = matches!(change, Change::Namespace { .. });
                let v = self.attrs.entry((*node, name, ns)).or_insert_with(|| {
                    if ns {
                        doc.attr_namespace(*node, name)
                    } else {
                        doc.attr(*node, name)
                    }
                });
                let (from, to) = if redo { (old, new) } else { (new, old) };
                if *v != from.as_deref() {
                    return false;
                }
                *v = to.as_deref();
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BoundaryPoint, ControlDirection, Mutation};

    fn editor() -> (Document, NodeId, NodeId) {
        let mut doc = Document::new();
        let host = doc.create_element("div", vec![]);
        doc.append_child(Document::ROOT, host);
        let node = doc.create_text("a😀b");
        doc.append_child(host, node);
        let caret = BoundaryPoint { node, offset: 3 };
        doc.set_selection(caret, caret);
        (doc, host, node)
    }

    #[test]
    fn undo_and_redo_restore_nodes_selection_attributes_and_restyle_log() {
        let (mut doc, host, node) = editor();
        let link = doc.create_element("a", vec![]);
        doc.append_child(host, link);
        doc.set_attr(link, "x:href", Some("old"));
        doc.set_attr_namespace(link, "x:href", Some("urn:x"));
        doc.track_mutations(true);
        assert!(doc.begin_edit(host, false));
        doc.set_attr(link, "x:href", None);
        doc.replace_data(node, 1, 2, "ē");
        doc.insert_before(link, node, None);
        let caret = BoundaryPoint { node, offset: 2 };
        doc.set_selection(caret, caret);
        doc.end_edit();
        doc.take_mutations();
        assert!(doc.replay_edit(host, false));
        assert_eq!(doc.parent(node), Some(host));
        assert_eq!(doc.next_sibling(node), Some(link));
        assert_eq!(doc.char_data(node), Some("a😀b"));
        assert_eq!(doc.selection().unwrap().anchor().offset, 3);
        assert_eq!(doc.attr(link, "x:href"), Some("old"));
        assert_eq!(doc.attr_namespace(link, "x:href"), Some("urn:x"));
        assert!(doc.take_mutations().entries.contains(&Mutation::Text { node }));
        assert!(doc.replay_edit(host, true));
        assert_eq!(doc.parent(node), Some(link));
        assert_eq!(doc.char_data(node), Some("aēb"));
        assert_eq!(doc.selection().unwrap().anchor(), caret);
        assert_eq!(doc.attr(link, "x:href"), None);
    }

    #[test]
    fn invalidated_earlier_operation_never_partially_undoes_a_later_one() {
        let (mut doc, host, node) = editor();
        doc.begin_edit(host, false);
        doc.set_text(node, "changed");
        doc.set_attr(host, "class", Some("edited"));
        doc.end_edit();
        doc.set_text(node, "external");
        doc.track_mutations(true);
        assert!(!doc.replay_edit(host, false));
        assert!(!doc.has_mutations());
        assert_eq!(doc.attr(host, "class"), Some("edited"));
    }

    #[test]
    fn control_dirty_state_grouping_and_session_lifetime() {
        let mut doc = Document::new();
        let host = doc.create_element("textarea", vec![]);
        let initial = doc.create_text("a");
        doc.append_child(Document::ROOT, host);
        doc.append_child(host, initial);
        for (i, text) in ["ab", "abc"].iter().enumerate() {
            doc.begin_edit(host, true);
            doc.set_control_value(host, Some(text));
            doc.set_control_selection(host, i + 2, i + 2, ControlDirection::None);
            doc.end_edit();
        }
        assert!(!doc.clone().can_replay_edit(host, false));
        assert!(doc.replay_edit(host, false));
        assert!(!doc.control_values.contains_key(&host));
        assert_eq!(doc.text_content(host), "a");
        assert!(!doc.can_replay_edit(host, false));
        assert!(doc.replay_edit(host, true));
        assert_eq!(doc.control_value(host), Some("abc"));
        assert_eq!(doc.control_selection(host).start, 3);
        doc.replace_identity();
        assert!(!doc.can_replay_edit(host, false));
    }

    #[test]
    fn state_attributes_keep_typing_in_one_undo_step() {
        let mut doc = Document::new();
        let host = doc.create_element("textarea", vec![]);
        doc.append_child(Document::ROOT, host);
        for (i, text) in ["a", "ab"].iter().enumerate() {
            doc.begin_edit(host, true);
            doc.set_control_value(host, Some(text));
            doc.set_control_selection(host, i + 1, i + 1, ControlDirection::None);
            doc.end_edit();
            doc.set_state_attr(host, "data-rh-user-edited", Some(""));
        }
        assert!(doc.replay_edit(host, false));
        assert_eq!(doc.text_content(host), "");
        assert!(!doc.can_replay_edit(host, false));
        assert_eq!(doc.attr(host, "data-rh-user-edited"), Some(""));
    }

    #[test]
    fn script_value_replacement_discards_only_that_controls_history() {
        let mut doc = Document::new();
        let first = doc.create_element("input", vec![]);
        let second = doc.create_element("textarea", vec![]);
        for control in [first, second] {
            doc.append_child(Document::ROOT, control);
            assert!(doc.begin_edit(control, false));
            doc.set_control_value(control, Some("typed"));
            doc.end_edit();
        }
        assert!(doc.replay_edit(second, false));
        doc.set_control_value(second, Some("script"));
        assert!(!doc.can_replay_edit(second, true));
        assert!(doc.replay_edit(first, false));
        assert!(doc.replay_edit(first, true));
        doc.set_control_value(first, Some("typed"));
        assert!(doc.can_replay_edit(first, false));
        doc.set_control_value(first, Some("script"));
        assert!(!doc.can_replay_edit(first, false));
        assert_eq!(doc.control_value(second), Some("script"));
    }

    #[test]
    fn assigning_the_original_value_after_undo_preserves_redo_and_dirty_state() {
        let mut doc = Document::new();
        let control = doc.create_element("input", vec![("value".into(), "initial".into())]);
        doc.append_child(Document::ROOT, control);
        assert!(doc.begin_edit(control, true));
        doc.set_control_value(control, Some("typed"));
        doc.end_edit();
        assert!(doc.replay_edit(control, false));
        doc.set_control_value(control, Some("initial"));
        assert!(doc.replay_edit(control, true));
        assert_eq!(doc.control_value(control), Some("typed"));
        assert!(doc.replay_edit(control, false));
        doc.set_attr(control, "value", Some("new default"));
        assert_eq!(doc.control_value(control), Some("initial"));
    }

    #[test]
    fn undo_clamps_a_saved_selection_after_unrelated_text_shrinks() {
        let (mut doc, host, node) = editor();
        let other = doc.create_text("long");
        doc.append_child(host, other);
        let caret = BoundaryPoint { node: other, offset: 4 };
        doc.set_selection(caret, caret);
        assert!(doc.begin_edit(host, false));
        doc.set_text(node, "changed");
        doc.end_edit();
        doc.set_text(other, "x");
        assert!(doc.replay_edit(host, false));
        assert_eq!(doc.selection().unwrap().anchor(), BoundaryPoint { node: other, offset: 1 });
    }

    #[test]
    fn changing_a_controls_default_invalidates_undo_to_the_pristine_value() {
        let mut doc = Document::new();
        let host = doc.create_element("input", vec![("value".into(), "initial".into())]);
        doc.append_child(Document::ROOT, host);
        assert!(doc.begin_edit(host, true));
        doc.set_control_value(host, Some("typed"));
        doc.end_edit();
        doc.set_attr(host, "value", Some("external"));
        assert!(!doc.replay_edit(host, false));
        assert_eq!(doc.control_value(host), Some("typed"));
    }

    #[test]
    fn moving_an_edited_node_to_another_host_invalidates_replay() {
        let (mut doc, host, node) = editor();
        doc.begin_edit(host, true);
        doc.set_text(node, "change");
        doc.end_edit();
        let other = doc.create_element("section", vec![]);
        doc.append_child(Document::ROOT, other);
        doc.insert_before(other, node, None);
        assert!(!doc.replay_edit(host, false));
        assert_eq!(doc.char_data(node), Some("change"));
    }

    #[test]
    fn redo_uses_the_remaining_left_anchor_after_the_right_is_removed() {
        let (mut doc, host, left) = editor();
        let right = doc.create_element("i", vec![]);
        let line_break = doc.create_element("br", vec![]);
        doc.append_child(host, right);
        doc.begin_edit(host, false);
        doc.insert_before(host, line_break, Some(right));
        doc.end_edit();
        assert!(doc.replay_edit(host, false));

        doc.detach(right);
        let unrelated = doc.create_element("em", vec![]);
        doc.append_child(host, unrelated);
        assert!(doc.replay_edit(host, true));
        assert_eq!(doc.children(host).collect::<Vec<_>>(), [left, line_break, unrelated]);
        assert!(doc.replay_edit(host, false));
        assert_eq!(doc.children(host).collect::<Vec<_>>(), [left, unrelated]);
    }

    #[test]
    fn undo_removes_an_inserted_child_reordered_within_its_parent() {
        let (mut doc, host, text) = editor();
        let next_paragraph = doc.create_element("p", vec![]);
        let inserted_paragraph = doc.create_element("div", vec![]);
        doc.append_child(host, next_paragraph);
        doc.begin_edit(host, false);
        doc.set_text(text, "change");
        doc.insert_before(host, inserted_paragraph, Some(next_paragraph));
        doc.end_edit();

        doc.insert_before(host, inserted_paragraph, None);
        assert!(doc.replay_edit(host, false));
        assert_eq!(doc.children(host).collect::<Vec<_>>(), [text, next_paragraph]);
        assert_eq!(doc.char_data(text), Some("a😀b"));
        assert!(doc.replay_edit(host, true));
        assert_eq!(doc.children(host).collect::<Vec<_>>(), [text, inserted_paragraph, next_paragraph]);
    }

    #[test]
    fn paragraph_undo_and_redo_preserve_nested_split_relocations() {
        for move_left in [false, true] {
            let mut doc = Document::new();
            let host = doc.create_element("div", vec![("contenteditable".into(), "true".into())]);
            let left = doc.create_element("div", vec![]);
            let prefix = doc.create_text("abcdef");
            doc.append_child(Document::ROOT, host);
            doc.append_child(host, left);
            doc.append_child(left, prefix);
            assert!(doc.begin_paragraph_split(host));
            doc.set_text(prefix, "abc");
            let right = doc.create_element("div", vec![]);
            let suffix = doc.create_text("def");
            doc.append_child(host, right);
            doc.append_child(right, suffix);
            doc.end_edit();

            if move_left {
                doc.insert_before(right, left, None);
            } else {
                doc.insert_before(left, right, Some(prefix));
            }
            assert!(doc.replay_edit(host, false));
            assert_eq!(doc.text_content(left), "abcdef");
            assert!(!doc.is_connected(right));
            assert_eq!(doc.is_connected(left), !move_left);
            assert!(doc.replay_edit(host, true));
            assert_eq!(doc.char_data(prefix), Some("abc"));
            assert_eq!(doc.char_data(suffix), Some("def"));
            if move_left {
                assert_eq!(doc.parent(left), Some(right));
            } else {
                assert_eq!(doc.parent(right), Some(left));
            }
        }
    }

    #[test]
    fn dropping_pages_releases_detached_node_histories_each_cycle() {
        for _ in 0..128 {
            let (mut doc, host, node) = editor();
            let identity = doc.weak_identity();
            doc.begin_edit(host, false);
            doc.detach(node);
            doc.end_edit();
            assert!(doc.can_replay_edit(host, false));
            drop(doc);
            assert!(identity.0.upgrade().is_none());
        }
    }

    #[test]
    fn new_edits_drop_redo_and_oversize_edits_release_history() {
        let (mut doc, host, node) = editor();
        for value in ["a", "b"] {
            doc.begin_edit(host, false);
            doc.set_text(node, value);
            doc.end_edit();
        }
        assert!(doc.replay_edit(host, false));
        doc.begin_edit(host, false);
        doc.set_text(node, "c");
        doc.end_edit();
        assert!(!doc.can_replay_edit(host, true));
        doc.begin_edit(host, false);
        doc.set_text(node, &"x".repeat(MAX_BYTES + 1));
        doc.end_edit();
        assert!(!doc.can_replay_edit(host, false));
    }
}
