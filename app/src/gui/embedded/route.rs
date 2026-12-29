//! postMessage routing between renderers of one tab's frame tree. Pure
//! functions over the browser's own record of each remote frame: nothing
//! here trusts a renderer for an endpoint's identity or origin. A renderer
//! only names a position (an ancestor index, or a level and a token) that
//! this module resolves against the tree and then validates.
//!
//! Each remote frame lists its ancestors, nearest first. The first ones are
//! frames of its owner's renderer (the owner itself, then its local
//! ancestors up to the owner's root), the rest repeat the owner's own list.

use super::{Route, CHILD};

/// What routing needs to know about one remote frame.
pub(super) struct Link<'a> {
    pub owner: Route,
    /// The frame's committed document renderer, when it has one.
    pub route: Option<Route>,
    pub id: u64,
    pub navigation: u64,
    pub ancestors: &'a [String],
    /// Origin of the committed document.
    pub origin: Option<String>,
}

/// Messages one renderer may send in a burst, and per second after that.
pub(super) const BURST: f64 = 2048.0;
const REFILL_PER_SECOND: f64 = 2048.0;

/// A token bucket per sending renderer.
pub(super) struct Bucket { tokens: f64, at: std::time::Instant }

impl Bucket {
    pub(super) fn new(now: std::time::Instant) -> Self { Self { tokens: BURST, at: now } }

    pub(super) fn take(&mut self, now: std::time::Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        self.at = self.at.max(now);
        self.tokens = (self.tokens + elapsed * REFILL_PER_SECOND).min(BURST);
        if self.tokens < 1.0 { return false; }
        self.tokens -= 1.0;
        true
    }
}

/// One validated hop through the browser.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Plan {
    /// The renderer that receives the message.
    pub dest: Route,
    /// Message addressing as delivered (see `RemoteMessage`).
    pub id: u64,
    pub navigation: u64,
    pub hop: u32,
    pub desc: u64,
    pub proof: u64,
    /// Sender and receiver origins for the targetOrigin check.
    pub from: String,
    pub to: String,
}

fn owner_link<'a, 'b>(links: &'b [Link<'a>], pos: usize) -> Option<usize> {
    let owner = links[pos].owner;
    if owner.tab & CHILD == 0 { return None; }
    links.iter().position(|l| l.route == Some(owner))
}

/// Ancestors of `pos` that live in its owner's renderer.
fn local_count(links: &[Link], pos: usize) -> Option<usize> {
    let inherited = owner_link(links, pos).map_or(0, |o| links[o].ancestors.len());
    links[pos].ancestors.len().checked_sub(inherited)
}

/// Is `pos` the frame `head` or one of its descendants?
fn within(links: &[Link], mut pos: usize, head: usize) -> bool {
    for _ in 0..=links.len() {
        if pos == head { return true; }
        let Some(next) = owner_link(links, pos) else { return false };
        pos = next;
    }
    false
}

/// `sender` (a frame's own renderer) posts to its ancestor `hop`. The
/// sender's origin is the committed document's, from the browser's own
/// record; the renderer cannot name it. When the receiving renderer is not
/// the parent's, `issue` hands out the browser-held handle (bound to the
/// receiving renderer and this exact document) it will use to reply: the
/// descendant's epoch plus `mac(receiver, document)`, a keyed proof that is
/// recomputed, never stored.
pub(super) fn upwards(links: &[Link], sender: Route, hop: u32, mac: &dyn Fn(Route, Route) -> u64, mask: &dyn Fn(Route) -> u64) -> Option<Plan> {
    let pos = links.iter().position(|l| l.route == Some(sender))?;
    let level = hop as usize;
    let to = links[pos].ancestors.get(level)?.clone();
    let from = links[pos].origin.clone()?;
    let (mut head, mut rest) = (pos, level);
    let mut found = false;
    for _ in 0..=links.len() {
        let local = local_count(links, head)?;
        if rest < local { found = true; break; }
        rest -= local;
        head = owner_link(links, head)?;
    }
    if !found { return None; }
    // The handle is the document's epoch masked per receiving renderer, so
    // it neither exposes the browser-wide launch counter nor means anything
    // to another renderer.
    let (desc, proof) = if head == pos { (0, 0) } else { (sender.epoch ^ mask(links[head].owner), mac(links[head].owner, sender)) };
    if head != pos && desc == 0 { return None; }
    Some(Plan {
        dest: links[head].owner, id: links[head].id, navigation: links[head].navigation,
        hop: rest as u32, desc, proof, from, to,
    })
}

/// A frame of `owner`'s renderer, `hop` levels above the frame that owns
/// the remote child (`id`, `navigation`), posts to that child or, when
/// `desc` is not 0, to the descendant with that epoch, which must carry the
/// browser's `proof` for this very renderer and document. `desc` is that
/// epoch masked for `owner`.
pub(super) fn downwards(links: &[Link], owner: Route, id: u64, navigation: u64, desc: u64, proof: u64, hop: u32, mac: &dyn Fn(Route, Route) -> u64, mask: &dyn Fn(Route) -> u64) -> Option<Plan> {
    let head = links.iter().position(|l| l.owner == owner && l.id == id && l.navigation == navigation)?;
    if hop as usize >= local_count(links, head)? { return None; }
    let from = links[head].ancestors.get(hop as usize)?.clone();
    let target = if desc == 0 { head } else {
        let epoch = desc ^ mask(owner);
        let t = links.iter().position(|l| l.route.is_some_and(|r| r.epoch == epoch))?;
        if proof != mac(owner, links[t].route?) { return None; }
        if !within(links, t, head) { return None; }
        t
    };
    let to = links[target].origin.clone()?;
    let index = links[target].ancestors.len().checked_sub(links[head].ancestors.len())? + hop as usize;
    links[target].ancestors.get(index)?;
    Some(Plan { dest: links[target].route?, id: 0, navigation: 0, hop: index as u32, desc: 0, proof: 0, from, to })
}

/// Peers must have the same direct parent and the same committed origin.
/// A renderer may also host local frames. Sharing that renderer as an owner
/// is insufficient to identify their children as siblings.
pub(super) fn peers(links: &[Link], a: usize, b: usize) -> bool {
    let (x, y) = (&links[a], &links[b]);
    x.owner == y.owner && x.ancestors == y.ancestors
        && x.origin.as_deref().is_some_and(|origin| origin != "null") && x.origin == y.origin
        && local_count(links, a) == Some(1) && local_count(links, b) == Some(1)
}

/// Resolve a browser-issued peer handle against the live documents again
/// on each message. Neither end can use the other's handle as its own.
pub(super) fn sibling(links: &[Link], sender: Route, token: u64, handle: &dyn Fn(Route, Route) -> u64) -> Option<(Plan, u64)> {
    if token == 0 { return None; }
    let from = links.iter().position(|l| l.route == Some(sender))?;
    let mut matches = links.iter().enumerate().filter_map(|(i, link)| {
        let target = link.route?;
        (target != sender && handle(sender, target) == token && peers(links, from, i)).then_some(target)
    });
    let dest = matches.next()?;
    let reply = handle(dest, sender);
    if reply == 0 || matches.next().is_some() { return None; }
    let origin = links[from].origin.clone()?;
    Some((Plan { dest, id: 0, navigation: 0, hop: 0, desc: 0, proof: 0, from: origin.clone(), to: origin }, reply))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "http://a.test";
    const B: &str = "http://b.test";
    const C: &str = "http://c.test";

    fn top() -> Route { Route { tab: 1, epoch: 1 } }
    fn child(n: u64) -> Route { Route { tab: CHILD | n, epoch: n } }
    fn link<'a>(owner: Route, n: u64, ancestors: &'a [String], origin: &str) -> Link<'a> {
        Link { owner, route: Some(child(n)), id: n * 10, navigation: n * 100, ancestors, origin: Some(origin.into()) }
    }
    fn s(list: &[&str]) -> Vec<String> { list.iter().map(|x| x.to_string()).collect() }

    /// A keyed proof like the tree's (here a toy function of a secret).
    struct Handles(u64);
    impl Handles {
        fn new() -> Self { Self(0x51ed_270b_1d0c_a5e9) }
        fn mac(&self, owner: Route, target: Route) -> u64 {
            [owner.tab, owner.epoch, target.tab, target.epoch].iter()
                .fold(self.0, |h, v| (h ^ v).wrapping_mul(0x100_0000_01b3).rotate_left(23))
        }
        fn mask(&self, owner: Route) -> u64 { self.mac(owner, owner) ^ 0xffff_0000_0000 }
        fn up(&self, links: &[Link], sender: Route, hop: u32) -> Option<Plan> {
            upwards(links, sender, hop, &|o, t| self.mac(o, t), &|o| self.mask(o))
        }
        fn down(&self, links: &[Link], owner: Route, id: u64, nav: u64, desc: u64, proof: u64, hop: u32) -> Option<Plan> {
            downwards(links, owner, id, nav, desc, proof, hop, &|o, t| self.mac(o, t), &|o| self.mask(o))
        }
    }

    #[test]
    fn opaque_frames_have_independent_routes_and_no_same_origin_peers() {
        let ancestors = s(&[A]);
        let mut links = [link(top(), 2, &ancestors, "null"), link(top(), 3, &ancestors, "null"), link(top(), 4, &ancestors, A)];
        let h = Handles::new();
        assert!(!peers(&links, 0, 1));
        assert!(!peers(&links, 0, 2));
        let up = h.up(&links, child(2), 0).unwrap();
        assert_eq!((up.dest, up.from.as_str(), up.to.as_str()), (top(), "null", A));
        let down = h.down(&links, top(), up.id, up.navigation, 0, 0, 0).unwrap();
        assert_eq!((down.dest, down.from.as_str(), down.to.as_str()), (child(2), A, "null"));
        links[0].route = Some(child(5));
        links[0].origin = None;
        assert!(h.up(&links, child(2), 0).is_none());
        assert!(h.down(&links, top(), up.id, up.navigation, 0, 0, 0).is_none());
    }

    // Top document A (renderer top) > B (renderer 2) > C (renderer 3).
    #[test]
    fn a_grandchild_reaches_the_top_and_the_top_replies_to_it() {
        let (ab, bc) = (s(&[A]), s(&[B, A]));
        let links = [link(top(), 2, &ab, B), link(child(2), 3, &bc, C)];
        let h = Handles::new();
        let up = h.up(&links, child(3), 1).unwrap();
        assert_eq!((up.dest, up.id, up.navigation, up.hop, up.desc), (top(), 20, 200, 0, 3 ^ h.mask(top())));
        assert_ne!(up.desc, 3, "the epoch itself is not exposed");
        assert_eq!(up.proof, h.mac(top(), child(3)));
        assert_eq!((up.from.as_str(), up.to.as_str()), (C, A));
        let parent = h.up(&links, child(3), 0).unwrap();
        assert_eq!((parent.dest, parent.id, parent.hop, parent.desc, parent.proof), (child(2), 30, 0, 0, 0));
        assert!(h.up(&links, child(3), 2).is_none());
        let down = h.down(&links, top(), 20, 200, up.desc, up.proof, 0).unwrap();
        assert_eq!((down.dest, down.id, down.hop, down.desc), (child(3), 0, 1, 0));
        assert_eq!((down.from.as_str(), down.to.as_str()), (A, C));
        let direct = h.down(&links, top(), 20, 200, 0, 0, 0).unwrap();
        assert_eq!((direct.dest, direct.hop), (child(2), 0));
        assert!(h.down(&links, top(), 20, 201, 0, 0, 0).is_none());
        assert!(h.down(&links, child(2), 20, 200, 0, 0, 0).is_none());
    }

    #[test]
    fn forged_replayed_and_stale_proofs_and_wild_hops_are_dropped() {
        let (ab, bc, ad) = (s(&[A]), s(&[B, A]), s(&[A]));
        let mut links = vec![link(top(), 2, &ab, B), link(child(2), 3, &bc, C), link(top(), 4, &ad, C)];
        let h = Handles::new();
        let up = h.up(&links, child(3), 1).unwrap();
        let (handle, proof) = (up.desc, up.proof);
        // Each receiving renderer has its own mask, so one handle names nothing in another.
        assert_ne!(h.mask(top()), h.mask(child(2)));
        // Forged or missing proofs, a guessed epoch, another key's proof.
        for forged in [0, 1, proof ^ 1, u64::MAX] {
            assert!(h.down(&links, top(), 20, 200, handle, forged, 0).is_none(), "{forged}");
        }
        assert!(h.down(&links, top(), 20, 200, 4 ^ h.mask(top()), h.mac(top(), child(4)), 0).is_none(), "not under that chain head");
        assert!(h.down(&links, top(), 20, 200, 3, proof, 0).is_none(), "the unmasked epoch is not a handle");
        assert!(Handles(1).down(&links, top(), 20, 200, 3 ^ Handles(1).mask(top()), Handles(1).mac(top(), child(3)), 0).is_some(), "own key is its own proof");
        assert!(Handles(1).down(&links, top(), 20, 200, handle, proof, 0).is_none(), "proof of another key");
        // Replayed by another renderer, or against a chain head the sender does not own.
        assert!(h.down(&links, child(2), 20, 200, handle, proof, 0).is_none());
        assert!(h.down(&links, top(), 40, 400, handle, proof, 0).is_none(), "frame outside the sender's chain");
        // A proof issued to the top renderer is no good for a different sender of the same epoch.
        assert!(h.down(&links, Route { tab: 1, epoch: 2 }, 20, 200, handle, proof, 0).is_none());
        assert!(h.down(&links, top(), 20, 200, handle, proof, 0).is_some());
        // Hops that are negative as i32, overflowing or too deep.
        for hop in [u32::MAX, i32::MAX as u32, 1 << 31, 5, 100] {
            assert!(h.up(&links, child(3), hop).is_none(), "{hop}");
            assert!(h.down(&links, top(), 20, 200, handle, proof, hop).is_none(), "{hop}");
            assert!(h.down(&links, top(), 20, 200, 0, 0, hop).is_none(), "{hop}");
        }
        // The target navigated: a new document has a new route and epoch.
        links[1].route = Some(child(9));
        assert!(h.down(&links, top(), 20, 200, handle, proof, 0).is_none());
        // Its chain head navigated: the old (id, navigation) is gone.
        links[1].route = Some(child(3));
        links[0].navigation = 201;
        assert!(h.down(&links, top(), 20, 200, handle, proof, 0).is_none());
        // The target was removed.
        links.remove(1);
        links[0].navigation = 200;
        assert!(h.down(&links, top(), 20, 200, handle, proof, 0).is_none());
    }

    #[test]
    fn issuing_proofs_is_stateless_so_a_flood_cannot_break_a_legitimate_reply() {
        let (ab, bc) = (s(&[A]), s(&[B, A]));
        let links = [link(top(), 2, &ab, B), link(child(2), 3, &bc, C)];
        let h = Handles::new();
        let first = h.up(&links, child(3), 1).unwrap();
        for _ in 0..100_000 { h.up(&links, child(3), 1).unwrap(); }
        assert!(h.down(&links, top(), 20, 200, first.desc, first.proof, 0).is_some());
    }

    #[test]
    fn a_cyclic_owner_chain_ends_instead_of_looping() {
        // Two frames that claim each other as owners: never terminates without a bound.
        let (x, y) = (s(&[A, A, A, A]), s(&[A, A, A, A]));
        let links = [link(child(2), 1, &x, B), link(child(1), 2, &y, B)];
        let h = Handles::new();
        assert!(h.up(&links, child(1), 3).is_none());
    }

    #[test]
    fn the_sender_origin_comes_from_the_browsers_record_of_the_document() {
        let ab = s(&[A]);
        let links = [link(top(), 2, &ab, "http://www.b.test")];
        let h = Handles::new();
        assert_eq!(h.up(&links, child(2), 0).unwrap().from, "http://www.b.test");
        let mut none = [link(top(), 2, &ab, B)];
        none[0].origin = None;
        assert!(h.up(&none, child(2), 0).is_none());
    }

    // A (top) > A (local) > B (renderer 2) > A (renderer 3, remote of B).
    #[test]
    fn local_ancestors_share_their_renderer_and_a_hop_picks_the_frame() {
        let (ab, ba) = (s(&[A, A]), s(&[B, A, A]));
        let links = [link(top(), 2, &ab, B), link(child(2), 3, &ba, A)];
        let h = Handles::new();
        let p0 = h.up(&links, child(2), 0).unwrap();
        let p1 = h.up(&links, child(2), 1).unwrap();
        assert_eq!((p0.dest, p0.id, p0.hop, p0.desc), (top(), 20, 0, 0));
        assert_eq!((p1.dest, p1.id, p1.hop, p1.desc), (top(), 20, 1, 0));
        assert!(h.up(&links, child(2), 2).is_none());
        let via_b = h.up(&links, child(3), 0).unwrap();
        assert_eq!((via_b.dest, via_b.id, via_b.hop, via_b.desc), (child(2), 30, 0, 0));
        let local = h.up(&links, child(3), 1).unwrap();
        assert_eq!((local.dest, local.id, local.hop), (top(), 20, 0));
        let root = h.up(&links, child(3), 2).unwrap();
        assert_eq!((root.dest, root.hop, root.to.as_str()), (top(), 1, A));
        let down = h.down(&links, top(), 20, 200, root.desc, root.proof, 1).unwrap();
        assert_eq!((down.dest, down.hop, down.from.as_str(), down.to.as_str()), (child(3), 2, A, A));
        assert!(h.down(&links, top(), 20, 200, root.desc, root.proof, 2).is_none());
    }

    #[test]
    fn a_frame_without_a_document_neither_sends_nor_receives() {
        let ab = s(&[A]);
        let mut links = [link(top(), 2, &ab, B)];
        links[0].origin = None;
        let h = Handles::new();
        assert!(h.up(&links, child(2), 0).is_none());
        assert!(h.down(&links, top(), 20, 200, 0, 0, 0).is_none());
        links[0].route = None;
        assert!(h.up(&links, child(2), 0).is_none());
    }

    #[test]
    fn the_budget_refills_and_never_exceeds_its_burst() {
        let t0 = std::time::Instant::now();
        let mut bucket = Bucket::new(t0);
        let mut taken = 0;
        while bucket.take(t0) { taken += 1; }
        assert_eq!(taken, BURST as usize);
        assert!(!bucket.take(t0));
        assert!(bucket.take(t0 + std::time::Duration::from_secs(1)));
        let mut again = 0;
        while bucket.take(t0 + std::time::Duration::from_secs(3600)) { again += 1; }
        assert_eq!(again, BURST as usize);
    }

    #[test]
    fn peers_require_same_direct_parent_origin_and_live_document_pair() {
        let k = Handles::new();
        let (a, aa, ca) = (s(&[A]), s(&[A, A]), s(&[C, A]));
        let trees = [
            link(top(), 1, &a, B), link(top(), 2, &a, B),
            link(top(), 3, &a, C), link(top(), 4, &aa, B),
            link(top(), 5, &aa, B),
            link(child(3), 6, &ca, B), link(child(3), 7, &ca, B),
        ];
        let route = |from, to| sibling(&trees, child(from), k.mac(child(from), child(to)), &|a,b| k.mac(a,b));
        let (plan, ticket) = route(1, 2).unwrap();
        assert_eq!((plan.dest, plan.to.as_str(), ticket), (child(2), B, k.mac(child(2),child(1))));
        assert_eq!(route(6,7).unwrap().0.dest, child(7));
        for (from, to) in [(1,1),(1,3),(1,4),(1,6),(4,5),(2,8),(8,1)] {
            assert!(route(from,to).is_none());
        }
        let current = Route { epoch: 11, ..child(2) };
        let latest = [link(top(), 1, &a, B), Link { route: Some(current), ..link(top(), 2, &a, B) }];
        assert!(sibling(&latest, child(1), k.mac(child(1),child(2)), &|a,b| k.mac(a,b)).is_none());
        assert!(sibling(&trees, child(1), ticket, &|a,b| k.mac(a,b)).is_none());
    }
}
