//! Custom-property maps (`--*` values per element).
//!
//! Elements mostly inherit their parent's map unchanged, and an element
//! that declares custom properties usually changes only a few of them. A
//! map is therefore a layer of the element's own entries over its parent's
//! (shared) map: deriving one costs O(own entries) instead of a copy of
//! every inherited property, and values are shared token lists.

use rabbithole_css::Token;
use std::rc::Rc;

/// (Looked up by name for every `var()` and compared whole: a quick hash.)
type HashMap<K, V> = crate::cascade::FxMap<K, V>;

/// Layers deeper than this are flattened, which bounds lookups.
const MAX_DEPTH: u16 = 24;

/// A set of custom property names as a filter: an answer "none in common" is certain.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Names([u64; 4]);

impl Names {
    pub(crate) const ALL: Names = Names([u64::MAX; 4]);

    pub(crate) fn add(&mut self, name: &str) {
        self.add_hash(hash(name));
    }

    fn add_hash(&mut self, h: u32) {
        self.0[(h >> 6) as usize & 3] |= 1 << (h & 63);
    }

    /// The names written in a value: in `var()` and its fallbacks, `if()` and `style()`.
    pub(crate) fn add_written(&mut self, value: &[Token]) {
        written(value).for_each(|n| self.add(n));
    }

    pub(crate) fn meets(&self, other: &Names) -> bool {
        self.0.iter().zip(&other.0).any(|(a, b)| a & b != 0)
    }
}

/// The set of names of each node, as its number among the different ones: a document has few of
/// them, and most of its nodes (text, what is not rendered) none.
#[derive(Default)]
pub(crate) struct NodeNames {
    /// 0: not known, or one set too many. It counts as every name.
    of: Vec<u16>,
    sets: Vec<Names>,
    numbers: HashMap<Names, u16>,
}

impl NodeNames {
    pub(crate) fn clear(&mut self, nodes: usize) {
        *self = NodeNames { of: vec![0; nodes], ..Default::default() };
    }

    pub(crate) fn grow(&mut self, nodes: usize) {
        self.of.resize(nodes, 0);
    }

    pub(crate) fn get(&self, node: usize) -> Names {
        self.of[node].checked_sub(1).map_or(Names::ALL, |i| self.sets[i as usize])
    }

    pub(crate) fn set(&mut self, node: usize, names: Names) {
        if self.get(node) == names {
            return;
        }
        let sets = &mut self.sets;
        self.of[node] = match self.numbers.get(&names) {
            Some(&n) => n,
            None if names == Names::ALL || sets.len() >= u16::MAX as usize => 0,
            None => {
                sets.push(names);
                self.numbers.insert(names, sets.len() as u16);
                sets.len() as u16
            }
        };
    }
}

fn written(value: &[Token]) -> impl Iterator<Item = &String> {
    value.iter().filter_map(|t| match t {
        Token::Ident(n) if n.starts_with("--") => Some(n),
        _ => None,
    })
}

fn hash(name: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in name.bytes() {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    h ^ (h >> 15)
}

/// The entries of a layer whose values refer to custom properties, each with one it refers to:
/// their hashes (two names with the same one only make more elements be computed again).
type References = Box<[(u32, u32)]>;

#[derive(Clone, Default)]
pub(crate) struct Vars {
    /// This layer's entries (`None`: the property is removed here).
    own: HashMap<Rc<str>, Option<Rc<[Token]>>>,
    parent: Option<Rc<Vars>>,
    /// Number of layers below this one.
    depth: u16,
    /// An inherited untyped value can still contain unevaluated math.
    pub(crate) has_random: bool,
    /// Sparse, shared set of custom properties derived from attr(). Equal
    /// token text does not imply equal provenance during incremental restyle.
    attrs: Option<Rc<std::collections::HashSet<Rc<str>>>>,
    /// Of the entries of this layer, once asked for (see [`Vars::changed_names`]).
    references: std::cell::OnceCell<References>,
}

impl Vars {
    /// The shared empty map (the root's inherited custom properties): a
    /// stable address lets per-element memos hit across restyles.
    pub(crate) fn empty() -> Rc<Vars> {
        rabbithole_tls::thread_local! {
            static EMPTY: Rc<Vars> = Rc::new(Vars::default());
        }
        EMPTY.with(|e| e.clone())
    }

    /// An empty layer over `parent`.
    pub(crate) fn child_of(parent: &Rc<Vars>) -> Self {
        if parent.own.is_empty() && parent.parent.is_none() {
            return Self::default();
        }
        if parent.depth >= MAX_DEPTH {
            return Vars { own: parent.flatten(), parent: None, depth: 0, has_random: parent.has_random, attrs: parent.attrs.clone(), references: Default::default() };
        }
        Vars { own: HashMap::default(), parent: Some(parent.clone()), depth: parent.depth + 1, has_random: parent.has_random, attrs: parent.attrs.clone(), references: Default::default() }
    }

    pub(crate) fn get(&self, name: &str) -> Option<&[Token]> {
        let mut cur = self;
        loop {
            if !cur.own.is_empty() {
                if let Some(v) = cur.own.get(name) {
                    return v.as_deref();
                }
            }
            cur = cur.parent.as_deref()?;
        }
    }

    pub(crate) fn from_attr(&self, name: &str) -> bool {
        self.attrs.as_ref().is_some_and(|set| set.contains(name))
    }

    fn set_attr(&mut self, name: &str, marked: bool) {
        if self.from_attr(name) == marked { return; }
        let set = Rc::make_mut(self.attrs.get_or_insert_with(Default::default));
        if marked {
            set.insert(Rc::from(name));
        } else {
            set.remove(name);
            if set.is_empty() { self.attrs = None; }
        }
    }

    pub(crate) fn insert(&mut self, name: &str, value: Rc<[Token]>) {
        self.insert_with_origin(name, value, false);
    }

    pub(crate) fn insert_with_origin(&mut self, name: &str, value: Rc<[Token]>, from_attr: bool) {
        self.set_attr(name, from_attr);
        self.has_random |= value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("random")));
        self.references = Default::default();
        self.own.insert(Rc::from(name), Some(value));
    }

    pub(crate) fn remove(&mut self, name: &str) {
        self.set_attr(name, false);
        self.references = Default::default();
        if self.parent.as_ref().map(|p| p.get(name).is_some()).unwrap_or(false) {
            self.own.insert(Rc::from(name), None);
        } else {
            self.own.remove(name);
        }
    }

    fn layers(&self) -> impl Iterator<Item = &Vars> {
        std::iter::successors(Some(self), |v| v.parent.as_deref())
    }

    fn references(&self) -> &References {
        self.references.get_or_init(|| {
            self.own.iter().filter_map(|(k, v)| Some((k, v.as_deref()?)))
                .flat_map(|(k, v)| written(v).map(|n| (hash(k), hash(n)))).collect()
        })
    }

    /// The names whose value is not the same in `new`, those that refer to them (directly or
    /// through others) included. `None`: the maps are equal.
    pub(crate) fn changed_names(&self, new: &Vars) -> Option<Names> {
        if self.attrs != new.attrs {
            return Some(Names::ALL);
        }
        if same_layers(self, new) {
            return None;
        }
        let mine: Vec<*const Vars> = self.layers().map(|l| l as *const Vars).collect();
        let theirs: Vec<*const Vars> = new.layers().map(|l| l as *const Vars).collect();
        let alone = self.layers().take_while(|l| !theirs.contains(&(*l as *const Vars)))
            .chain(new.layers().take_while(|l| !mine.contains(&(*l as *const Vars))));
        let mut changed: HashMap<u32, ()> = HashMap::default();
        for name in alone.flat_map(|l| l.own.keys()) {
            if !same_value(self.get(name), new.get(name)) {
                changed.insert(hash(name), ());
            }
        }
        if changed.is_empty() {
            return None;
        }
        loop {
            let before = changed.len();
            for (name, to) in new.layers().flat_map(|l| l.references().iter()) {
                if changed.contains_key(to) {
                    changed.insert(*name, ());
                }
            }
            if changed.len() == before {
                break;
            }
        }
        let mut names = Names::default();
        changed.keys().for_each(|&h| names.add_hash(h));
        Some(names)
    }

    /// Is all the difference between `self` and `new` that of the maps they are layers over,
    /// `old_base` and `new_base`, where `names` changed? Then those are the changed names here,
    /// too: what the layers above set is the same and refers to none of them.
    pub(crate) fn changed_only_below(&self, new: &Vars, old_base: &Rc<Vars>, new_base: &Rc<Vars>, names: &Names) -> bool {
        let above = |v: &Vars, base: &Rc<Vars>, other: &Vars| {
            let mut cur = Some(v);
            while let Some(l) = cur.filter(|l| !std::ptr::eq(*l, &**base)) {
                let refers = l.references().iter().any(|&(_, to)| { let mut one = Names::default(); one.add_hash(to); one.meets(names) });
                if refers || !l.own.keys().all(|k| same_value(v.get(k), other.get(k))) {
                    return false;
                }
                cur = l.parent.as_deref();
            }
            cur.is_some()
        };
        self.attrs == new.attrs && above(self, old_base, new) && above(new, new_base, self)
    }

    /// The names of every defined property, in no particular order.
    pub(crate) fn names(&self) -> Vec<Rc<str>> {
        self.flatten().into_keys().collect()
    }

    /// Every defined property, with this layer's entries overriding.
    pub(crate) fn flatten(&self) -> HashMap<Rc<str>, Option<Rc<[Token]>>> {
        let mut layers = Vec::new();
        let mut cur = Some(self);
        while let Some(l) = cur {
            layers.push(l);
            cur = l.parent.as_deref();
        }
        let mut out: HashMap<Rc<str>, Option<Rc<[Token]>>> = HashMap::default();
        for l in layers.into_iter().rev() {
            for (k, v) in &l.own {
                match v {
                    Some(v) => {
                        out.insert(k.clone(), Some(v.clone()));
                    }
                    None => {
                        out.remove(k);
                    }
                }
            }
        }
        out
    }
}

/// (Values are shared lists: mostly the very same one.)
fn same_value(a: Option<&[Token]>, b: Option<&[Token]>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => std::ptr::eq(a, b) || a == b,
        (None, None) => true,
        _ => false,
    }
}

fn same_own(a: &Vars, b: &Vars) -> bool {
    a.own.len() == b.own.len() && a.own.iter().all(|(k, v)| b.own.get(k).is_some_and(|o| same_value(o.as_deref(), v.as_deref())))
}

/// The same entries layered the same way (layers compared by address
/// first): the usual case when a restyle recomputes an unchanged map.
fn same_layers(a: &Vars, b: &Vars) -> bool {
    let (mut a, mut b) = (a, b);
    loop {
        if std::ptr::eq(a, b) {
            return true;
        }
        if !same_own(a, b) {
            return false;
        }
        match (&a.parent, &b.parent) {
            (None, None) => return true,
            (Some(x), Some(y)) => {
                a = x;
                b = y;
            }
            _ => return false,
        }
    }
}

impl PartialEq for Vars {
    fn eq(&self, other: &Self) -> bool {
        if self.attrs != other.attrs { return false; }
        if same_layers(self, other) {
            return true;
        }
        // Layers over the same map (a restyled element whose own
        // declarations changed): only the names they set can differ.
        let same_base = match (&self.parent, &other.parent) {
            (Some(x), Some(y)) => same_layers(x, y),
            (None, None) => true,
            _ => false,
        };
        if same_base {
            return self.own.keys().chain(other.own.keys()).all(|k| self.get(k) == other.get(k));
        }
        // Only a name that a layer of one alone sets can differ (the first one that does ends it).
        let layers = |v: &Vars| {
            let mut out = vec![v as *const Vars];
            let mut cur = v.parent.as_deref();
            while let Some(l) = cur { out.push(l); cur = l.parent.as_deref(); }
            out
        };
        let (mine, theirs) = (layers(self), layers(other));
        let agree = |from: &Vars, shared: &[*const Vars]| {
            let mut cur = Some(from);
            while let Some(l) = cur.filter(|l| !shared.contains(&(*l as *const Vars))) {
                if !l.own.keys().all(|k| same_value(self.get(k), other.get(k))) { return false; }
                cur = l.parent.as_deref();
            }
            true
        };
        agree(self, &theirs) && agree(other, &mine)
    }
}

impl std::fmt::Debug for Vars {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.flatten().iter().filter_map(|(k, v)| v.as_ref().map(|v| (k, v)))).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn val(s: &str) -> Rc<[Token]> {
        Rc::from(vec![Token::Ident(s.to_string())])
    }

    #[test]
    fn layers_shadow_and_remove() {
        let mut root = Vars::default();
        root.insert("--a", val("1"));
        root.insert("--b", val("2"));
        let root = Rc::new(root);
        let mut child = Vars::child_of(&root);
        child.insert("--a", val("3"));
        child.remove("--b");
        assert_eq!(child.get("--a"), Some(&val("3")[..]));
        assert_eq!(child.get("--b"), None);
        assert_eq!(root.get("--b"), Some(&val("2")[..]));
        let child = Rc::new(child);
        let grand = Vars::child_of(&child);
        assert_eq!(grand.get("--a"), Some(&val("3")[..]));
        // Same contents through different layerings compare equal.
        let mut flat = Vars::default();
        flat.insert("--a", val("3"));
        assert!(grand == flat);
        flat.insert("--c", val("4"));
        assert!(grand != flat);
    }

    #[test]
    fn layers_over_the_same_map_compare_by_their_names() {
        let mut root = Vars::default();
        root.insert("--a", val("1"));
        root.insert("--b", val("2"));
        let root = Rc::new(root);
        let layer = |f: &dyn Fn(&mut Vars)| {
            let mut v = Vars::child_of(&root);
            f(&mut v);
            v
        };
        let plain = layer(&|_| {});
        // Redeclaring an inherited value changes nothing.
        assert!(layer(&|v| v.insert("--a", val("1"))) == plain);
        assert!(layer(&|v| v.insert("--a", val("3"))) != plain);
        assert!(layer(&|v| v.remove("--b")) != plain);
        assert!(layer(&|v| v.remove("--b")) == layer(&|v| v.remove("--b")));
        assert!(layer(&|v| v.insert("--c", val("4"))) != layer(&|v| v.insert("--d", val("4"))));
        assert!(layer(&|v| v.insert("--c", val("4"))) == layer(&|v| v.insert("--c", val("4"))));
    }

    /// Maps of random layers, some shared: equal when, and only when, what they define is.
    #[test]
    fn equality_is_that_of_the_flat_maps() {
        let mut state = 7u32;
        let mut r = move |n: u32| { state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345); (state >> 16) % n };
        let mut all: Vec<Rc<Vars>> = vec![Rc::new(Vars::default())];
        for _ in 0..160 {
            let mut v = Vars::child_of(&all[r(all.len() as u32) as usize]);
            for _ in 0..r(3) {
                let name = format!("--{}", r(4));
                if r(4) == 0 { v.remove(&name) } else { v.insert(&name, val(&r(2).to_string())) }
            }
            all.push(Rc::new(v));
        }
        let flat = |v: &Vars| v.flatten().into_iter().map(|(k, v)| (k.to_string(), format!("{v:?}"))).collect::<std::collections::BTreeMap<_, _>>();
        let flats: Vec<_> = all.iter().map(|v| flat(v)).collect();
        let mut equal = 0;
        for (i, a) in all.iter().enumerate() {
            for (j, b) in all.iter().enumerate() {
                assert_eq!(**a == **b, flats[i] == flats[j], "{a:?} {b:?}");
                assert_eq!(a.changed_names(b).is_none(), **a == **b, "{a:?} {b:?}");
                equal += (i != j && **a == **b) as u32;
            }
        }
        assert!(equal > 100);
    }

    /// Every name whose resolved value differs is among the changed ones, through any number of
    /// references, and one that has nothing to do with the change is not.
    #[test]
    fn changed_names_follow_references() {
        let refer = |to: &str| Rc::from(vec![Token::Function("var".into()), Token::Ident(to.into()), Token::CloseParen]);
        let mut base = Vars::default();
        for n in ["--a", "--z"] { base.insert(n, val("1")); }
        base.insert("--b", refer("--a"));
        let map = |a: &str| {
            let mut v = Vars::child_of(&Rc::new(base.clone()));
            v.insert("--a", val(a));
            let mut w = Vars::child_of(&Rc::new(v));
            w.insert("--c", refer("--b"));
            w
        };
        let one = |n: &str| { let mut s = Names::default(); s.add(n); s };
        let names = map("1").changed_names(&map("2")).unwrap();
        for n in ["--a", "--b", "--c"] { assert!(names.meets(&one(n)), "{n}"); }
        assert!(!names.meets(&one("--z")));
        assert!(map("1").changed_names(&map("1")).is_none());
        // A map that is added to forgets what its entries referred to.
        let mut later = map("1");
        later.references();
        later.insert("--z", refer("--a"));
        assert!(later.changed_names(&{ let mut v = map("2"); v.insert("--z", refer("--a")); v }).unwrap().meets(&one("--z")));
    }

    /// Where a layer is said to add nothing to the change below it, nothing else changed.
    #[test]
    fn a_change_below_is_the_change_above() {
        let mut state = 11u32;
        let mut r = move |n: u32| { state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345); (state >> 16) % n };
        let mut fill = |v: &mut Vars, n: u32| for _ in 0..n {
            let name = format!("--{}", r(9));
            let value = match r(3) { 0 => Rc::from(vec![Token::Function("var".into()), Token::Ident(format!("--{}", r(9)).into()), Token::CloseParen]), k => val(&k.to_string()) };
            if r(8) == 0 { v.remove(&name) } else { v.insert(&name, value) }
        };
        let mut below = 0;
        for _ in 0..3000 {
            let mut base = Vars::default();
            fill(&mut base, 6);
            let (a, mut b) = (Rc::new(base.clone()), base);
            fill(&mut b, 1);
            let b = Rc::new(b);
            let Some(names) = a.changed_names(&b) else { continue };
            let (mut x, mut y) = (Vars::child_of(&a), Vars::child_of(&b));
            x.insert("--own", val("1"));
            y.insert("--own", val("1"));
            let set = val("5");
            if names.0[0] & 1 == 0 { x.insert("--3", set.clone()); y.insert("--3", set); }
            if x.changed_only_below(&y, &a, &b, &names) {
                below += 1;
                if let Some(all) = x.changed_names(&y) {
                    assert!(all.0.iter().zip(&names.0).all(|(all, n)| all & !n == 0), "{x:?} {y:?}");
                }
            }
        }
        assert!(below > 500, "{below}");
    }

    #[test]
    fn names_of_nodes() {
        let set = |i: usize| { let mut s = Names::default(); for bit in 0..17 { if i >> bit & 1 == 1 { s.0[bit / 5] |= 1 << bit; } } s };
        let mut all = NodeNames::default();
        all.clear(10);
        assert_eq!(all.get(9), Names::ALL);
        all.grow(70_000);
        for i in 0..70_000 { all.set(i, set(i)); }
        // (The last ones are too many to be told apart.)
        for i in 0..70_000 { assert_eq!(all.get(i), if i < u16::MAX as usize { set(i) } else { Names::ALL }, "{i}"); }
        all.set(5, set(7));
        all.set(6, Names::ALL);
        assert_eq!((all.get(5), all.get(6), all.get(7)), (set(7), Names::ALL, set(7)));
    }

    #[test]
    fn deep_chains_flatten() {
        let mut cur = Rc::new(Vars::default());
        for i in 0..100 {
            let mut v = Vars::child_of(&cur);
            v.insert(&format!("--v{i}"), val(&i.to_string()));
            assert!(v.depth <= MAX_DEPTH);
            cur = Rc::new(v);
        }
        for i in 0..100 {
            assert_eq!(cur.get(&format!("--v{i}")), Some(&val(&i.to_string())[..]));
        }
    }
}
