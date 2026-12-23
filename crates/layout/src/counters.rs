//! CSS counters (CSS 2.1 §12.4) and quote nesting state, tracked in tree
//! order while the box tree is built.

/// One counter instance (CSS Lists 3 §4.4): shared by every counters set
/// that contains it, so a change made anywhere in tree order is seen by
/// everything after it.
#[derive(Debug, Clone)]
struct Inst {
    name: String,
    value: i32,
    reversed: bool,
    /// Frame index of the parent of the creating element: the creator is
    /// the current element or one of its previous siblings when this
    /// equals the parent's frame index.
    parent: usize,
    /// An implicit ordinal without a list or CSS reset belongs to the
    /// nearest parent box, not to all of its descendants.
    implicit_ordinal: bool,
}

#[derive(Debug, Clone)]
struct Frame {
    /// The counters set of the element.
    set: Vec<usize>,
    /// The counters set of the last finished child (its previous sibling's
    /// set, for the next child).
    sibling: Option<Vec<usize>>,
    /// Style containment (CSS Contain 2 §3.3) applies to the element.
    contained: bool,
    /// For a style-contained element, the arena length after its own
    /// operations: counters instantiated before it are out of reach of the
    /// counter changes made by its descendants.
    barrier: Option<usize>,
    /// Arena length after the element's own operations.
    mark: usize,
    quote_depth: Option<usize>,
}

/// The CSS counters in effect, tracked in tree order while the box tree is
/// built: each element has a counters set made of its parent's set plus
/// those of its previous sibling that the parent's lacks by name.
#[derive(Debug, Clone)]
pub(crate) struct Counters {
    insts: Vec<Inst>,
    frames: Vec<Frame>,
}

impl PartialEq for Counters {
    fn eq(&self, other: &Self) -> bool {
        let resolve = |c: &Counters, depth: usize, ids: &[usize]| -> Vec<(String, i32, bool, usize, bool, bool)> {
            let barrier = c.barrier_below(depth);
            ids.iter().map(|&i| (c.insts[i].name.clone(), c.insts[i].value, c.insts[i].reversed, c.insts[i].parent, c.insts[i].implicit_ordinal, i >= barrier)).collect()
        };
        self.frames.len() == other.frames.len()
            && self.frames.iter().zip(&other.frames).enumerate().all(|(d, (a, b))| {
                resolve(self, d, &a.set) == resolve(other, d, &b.set)
                    && a.sibling.as_deref().map(|s| resolve(self, d, s)) == b.sibling.as_deref().map(|s| resolve(other, d, s))
            })
    }
}

impl Counters {
    pub fn new() -> Self {
        Counters { insts: Vec::new(), frames: vec![Frame { set: Vec::new(), sibling: None, contained: false, barrier: None, mark: 0, quote_depth: None }] }
    }

    /// Enter an element: its set is its parent's plus the counters its
    /// previous sibling's set holds that the parent's lacks by name (CSS
    /// Lists 3 §4.4.1). Inside a style-contained subtree, a counter the
    /// parent holds from outside the subtree does not count as one.
    pub fn enter(&mut self) {
        let barrier = self.barrier_below(self.frames.len());
        let parent = self.frames.last().expect("root frame");
        let mut set = parent.set.clone();
        if let Some(sib) = &parent.sibling {
            for &id in sib {
                // A sibling may have started a local sequence inside a
                // parent that inherited an outer implicit ordinal.
                let local = self.insts[id].implicit_ordinal && self.insts[id].parent == self.frames.len() - 1;
                if !set.contains(&id) && (local || !set.iter().any(|&s| self.insts[s].name == self.insts[id].name && s >= barrier)) {
                    set.push(id);
                }
            }
        }
        let len = self.insts.len();
        self.frames.push(Frame { set, sibling: None, contained: false, barrier: None, mark: len, quote_depth: None });
    }

    /// Enter a style-contained element (CSS Contain 2 §3.3): once its own
    /// operations are done, counter changes inside it never reach counters
    /// that exist outside, they instantiate new ones.
    pub fn enter_contained(&mut self) {
        self.enter();
        self.frames.last_mut().expect("frame").contained = true;
    }

    /// The element's own counter operations are done: what follows belongs
    /// to its descendants.
    pub fn seal(&mut self) {
        let len = self.insts.len();
        if let Some(f) = self.frames.last_mut() {
            f.mark = len;
            if f.contained {
                f.barrier = Some(len);
            }
        }
    }

    /// The quote depth to return to when the current element is left: its
    /// quotes are scoped to it (CSS Contain 2 §3.4).
    pub fn scope_quotes(&mut self, depth: usize) {
        if let Some(f) = self.frames.last_mut() {
            f.quote_depth = Some(depth);
        }
    }

    /// Returns the quote depth [`Self::scope_quotes`] recorded.
    pub fn leave(&mut self) -> Option<usize> {
        let mut quote_depth = None;
        if self.frames.len() > 1 {
            let f = self.frames.pop().expect("frame");
            quote_depth = f.quote_depth;
            self.insts.truncate(f.mark);
            if let Some(p) = self.frames.last_mut() {
                p.sibling = Some(f.set);
            }
        }
        quote_depth
    }

    fn top(&self) -> &Frame {
        self.frames.last().expect("frame")
    }

    /// Lowest instance id the frame at `depth` may change: the innermost
    /// barrier of its ancestors.
    fn barrier_below(&self, depth: usize) -> usize {
        self.frames[..depth].iter().rev().find_map(|f| f.barrier).unwrap_or(0)
    }

    fn innermost(&self, name: &str) -> Option<usize> {
        self.top().set.iter().rposition(|&i| self.insts[i].name == name)
    }

    /// The innermost counter `name` the current element may change.
    fn changeable(&self, name: &str) -> Option<usize> {
        let barrier = self.barrier_below(self.frames.len() - 1);
        self.top().set.iter().rposition(|&i| self.insts[i].name == name).filter(|&p| self.top().set[p] >= barrier)
    }

    /// Instantiate a counter on the current element (CSS Lists 3 §4.4.2).
    pub fn reset(&mut self, name: &str, value: i32, reversed: bool) {
        let parent = self.frames.len().saturating_sub(2);
        let barrier = self.barrier_below(self.frames.len() - 1);
        if let Some(pos) = self.innermost(name) {
            let id = self.top().set[pos];
            if self.insts[id].parent == parent && id >= barrier {
                self.frames.last_mut().expect("frame").set.remove(pos);
            }
        }
        self.insts.push(Inst { name: name.to_string(), value, reversed, parent, implicit_ordinal: false });
        let id = self.insts.len() - 1;
        self.frames.last_mut().expect("frame").set.push(id);
    }

    fn ensure(&mut self, name: &str) -> usize {
        if self.changeable(name).is_none() {
            self.reset(name, 0, false);
        }
        let pos = self.changeable(name).expect("instantiated");
        self.top().set[pos]
    }

    /// HTML list owners. Lists establish a normal `list-item` counter in
    /// the UA sheet. Without one, or an author-defined counter, numbering
    /// is shared by the items of the same parent box. Elements with
    /// display:contents introduce no counter frame here.
    pub fn increment_list_item(&mut self) {
        let parent = self.frames.len().saturating_sub(2);
        let fresh = self.changeable("list-item").is_none_or(|p| {
            let inst = &self.insts[self.top().set[p]];
            inst.implicit_ordinal && inst.parent != parent
        });
        if fresh {
            self.reset("list-item", 0, false);
            self.insts.last_mut().expect("new list counter").implicit_ordinal = true;
        }
        let by = if self.is_reversed("list-item") { -1 } else { 1 };
        self.increment("list-item", by);
    }

    /// `counter-increment: name by`.
    pub fn increment(&mut self, name: &str, by: i32) {
        let id = self.ensure(name);
        // An increment that would overflow is not applied.
        if let Some(v) = self.insts[id].value.checked_add(by) {
            self.insts[id].value = v;
        }
    }

    /// `counter-set: name value`.
    pub fn set(&mut self, name: &str, value: i32) {
        let id = self.ensure(name);
        self.insts[id].value = value;
    }

    /// Is the counter `name` an increment would change reversed?
    pub fn is_reversed(&self, name: &str) -> bool {
        self.changeable(name).is_some_and(|p| self.insts[self.top().set[p]].reversed)
    }

    /// Innermost value of `name` (0 when none).
    pub fn value(&self, name: &str) -> i32 {
        self.innermost(name).map_or(0, |p| self.insts[self.top().set[p]].value)
    }

    /// All instances of `name` in scope, outermost first (for `counters()`).
    pub fn values(&self, name: &str) -> Vec<i32> {
        let v: Vec<i32> = self.top().set.iter().filter(|&&i| self.insts[i].name == name).map(|&i| self.insts[i].value).collect();
        if v.is_empty() {
            vec![0]
        } else {
            v
        }
    }
}

/// Quote nesting depth for `open-quote` / `close-quote`.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct Quotes {
    pub depth: usize,
}

const DEFAULT_QUOTES: [(&str, &str); 2] = [("\u{201c}", "\u{201d}"), ("\u{2018}", "\u{2019}")];

impl Quotes {
    fn pair(pairs: &[(String, String)], depth: usize) -> (String, String) {
        if pairs.is_empty() {
            let (o, c) = DEFAULT_QUOTES[depth.min(DEFAULT_QUOTES.len() - 1)];
            (o.to_string(), c.to_string())
        } else {
            pairs[depth.min(pairs.len() - 1)].clone()
        }
    }

    pub fn open(&mut self, pairs: &[(String, String)]) -> String {
        let (o, _) = Self::pair(pairs, self.depth);
        self.depth += 1;
        o
    }

    pub fn close(&mut self, pairs: &[(String, String)]) -> String {
        self.depth = self.depth.saturating_sub(1);
        let (_, c) = Self::pair(pairs, self.depth);
        c
    }

    pub fn no_open(&mut self) {
        self.depth += 1;
    }

    pub fn no_close(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_scopes() {
        let mut c = Counters::new();
        c.enter(); // body
        c.reset("s", 0, false);
        c.seal();
        c.enter();
        c.increment("s", 1);
        c.seal();
        assert_eq!(c.value("s"), 1);
        c.leave();
        c.enter(); // nested element with its own reset
        c.reset("s", 10, false);
        c.increment("s", 1);
        c.seal();
        assert_eq!(c.value("s"), 11);
        assert_eq!(c.values("s"), vec![1, 11]);
        c.leave();
        c.enter();
        c.increment("s", 1);
        c.seal();
        assert_eq!(c.value("s"), 2);
        c.leave();
    }

    #[test]
    fn nested_reset_is_not_passed_to_siblings() {
        let mut c = Counters::new();
        c.enter();
        c.reset("c", 0, false);
        c.seal();
        c.enter();
        c.increment("c", 1);
        c.seal();
        c.leave();
        c.enter();
        c.reset("c", 98, false);
        c.increment("c", 1);
        c.seal();
        assert_eq!(c.value("c"), 99);
        c.leave();
        c.enter();
        c.increment("c", 1);
        c.seal();
        assert_eq!(c.value("c"), 2);
        c.leave();
    }

    #[test]
    fn style_containment_scopes_descendant_changes() {
        let mut c = Counters::new();
        c.enter(); // list
        c.reset("n", 0, false);
        c.seal();
        c.enter();
        c.increment("n", 1);
        c.seal();
        c.leave();
        c.enter_contained();
        c.seal();
        for expect in [1, 2] {
            c.enter();
            c.increment("n", 1);
            c.seal();
            assert_eq!(c.value("n"), expect);
            c.leave();
        }
        c.leave();
        c.enter();
        c.increment("n", 1);
        c.seal();
        assert_eq!(c.value("n"), 2);
        c.leave();
    }

    #[test]
    fn quotes_nest() {
        let mut q = Quotes::default();
        assert_eq!(q.open(&[]), "\u{201c}");
        assert_eq!(q.open(&[]), "\u{2018}");
        assert_eq!(q.close(&[]), "\u{2019}");
        assert_eq!(q.close(&[]), "\u{201d}");
    }
}
