//! Site grants never change after process creation. Budget pressure may
//! defer a navigation, but cannot give an existing renderer another site.

use super::sites;

/// The sole occupant can move while the old renderer drains. A slot never
/// transfers to a tab from another window or to a different embedding tree.
#[derive(Clone, Copy, Debug)]
pub(super) struct Slot<'a> {
    pub site: Option<&'a str>,
    pub partition: Option<u64>,
    pub sole: Option<(u64, u64)>,
    pub retiring: bool,
    /// The browser dropped the only document of this frame process, which is
    /// about to go.
    pub left: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Choice {
    New,
    Reuse(usize),
    Replace(usize),
    Full,
}

/// Android has a fixed number of isolated services. Its internal pages share
/// the top-level budget there instead of taking one more service.
const RESERVE_INTERNAL: bool = !cfg!(target_os = "android");

/// Does this process count towards the budget of pages (no partition) or of
/// embedded documents?
fn counts(slot: &Slot<'_>, partition: Option<u64>) -> bool {
    slot.partition.is_some() == partition.is_some()
        && (partition.is_some() || !RESERVE_INTERNAL || slot.site != Some(sites::INTERNAL))
}

pub(super) fn used(slots: &[Slot<'_>], partition: Option<u64>) -> usize {
    slots.iter().filter(|s| counts(s, partition)).count()
}

/// Sandboxed frames never share a process, so a page full of them could take
/// every place. They get half of the places of embedded documents.
fn opaque_share(limit: usize) -> usize {
    (limit / 2).max(1)
}

fn opaque_frame(slot: &Slot<'_>) -> bool {
    slot.partition.is_some() && slot.site.is_some_and(sites::is_opaque)
}

/// The process of a frame that has gone or moved to another one.
pub(super) fn leaving(slot: &Slot<'_>) -> bool {
    slot.partition.is_some() && (slot.retiring || slot.left) || opaque_frame(slot) && slot.sole.is_none()
}

/// Top-level pages and embedded documents have independent budgets. Entries
/// from other embedding trees count towards the latter but cannot be joined.
/// Reserve one internal process so a full browser can still show its own UI.
pub(super) fn choose(
    slots: &[Slot<'_>],
    site: Option<&str>,
    partition: Option<u64>,
    limit: usize,
    tab: u64,
    epoch: u64,
) -> Choice {
    if let Some(key) = site.filter(|k| !sites::is_opaque(k) && *k != sites::FILE) {
        if let Some(i) = slots.iter().position(|s| !s.retiring && s.partition == partition && s.site == Some(key)) {
            return Choice::Reuse(i);
        }
        if RESERVE_INTERNAL && key == sites::INTERNAL && partition.is_none() {
            return Choice::New;
        }
    }
    let used = used(slots, partition);
    // There is room for at most one temporary replacement per pool.
    // Count its predecessor until Shutdown actually removes it.
    let replace = |among: fn(&Slot<'_>) -> bool| {
        slots.iter().position(|s| {
            counts(s, partition) && among(s) && !s.retiring && s.partition == partition
                && s.sole.is_some_and(|(id, old)| id == tab && old < epoch)
        }).map_or(Choice::Full, Choice::Replace)
    };
    if partition.is_some() && site.is_some_and(sites::is_opaque) {
        let (opaque, share) = (slots.iter().filter(|s| opaque_frame(s)).count(), opaque_share(limit));
        if opaque >= share {
            return if opaque == share && used <= limit { replace(opaque_frame) } else { Choice::Full };
        }
    }
    match used {
        n if n < limit => Choice::New,
        n if n == limit => replace(|_| true),
        _ => Choice::Full,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "https://a.test";
    const B: &str = "https://b.test";

    fn slot(site: &str, tab: u64) -> Slot<'_> {
        Slot { site: Some(site), partition: None, sole: Some((tab, 1)), retiring: false, left: false }
    }

    #[test]
    fn renderer_limit_keeps_internal_opaque_and_keyless_tabs_out_of_web_processes() {
        let slots = [slot(A, 1)];
        for key in [None, Some(sites::OPAQUE), Some("opaque:1"), Some("file://"), Some(B)] {
            assert_eq!(choose(&slots, key, None, 1, 2, 1), Choice::Full);
            assert_eq!(choose(&slots, key, None, 2, 2, 1), Choice::New);
        }
        assert_eq!(choose(&slots, Some(A), None, 1, 2, 1), Choice::Reuse(0));
        assert_eq!(choose(&[slot(sites::OPAQUE, 1)], Some(sites::OPAQUE), None, 1, 2, 1), Choice::Full);
        let files = [slot(sites::FILE, 1)];
        assert_eq!(choose(&files, Some(sites::FILE), None, 1, 2, 1), Choice::Full);
        assert_eq!(choose(&files, Some(sites::FILE), None, 2, 2, 1), Choice::New);
        assert_eq!(choose(&files, Some(sites::FILE), None, 1, 1, 2), Choice::Replace(0));
    }

    #[test]
    fn renderer_limit_preserves_the_dedicated_internal_process() {
        let slots = [slot(A, 1), slot(sites::INTERNAL, 2)];
        assert_eq!(choose(&slots[..1], Some(sites::INTERNAL), None, 1, 2, 1), Choice::New);
        assert_eq!(choose(&slots, Some(sites::INTERNAL), None, 1, 3, 1), Choice::Reuse(1));
        assert_eq!(choose(&slots, Some(B), None, 1, 2, 2), Choice::Full);
        assert_eq!(choose(&slots, Some(B), None, 2, 2, 2), Choice::New);
    }

    #[test]
    fn only_a_departing_sole_tab_can_borrow_one_replacement() {
        let a = slot(A, 7);
        let full = |s: &[Slot<'_>], tab, epoch| choose(s, Some(B), None, 1, tab, epoch);
        assert_eq!(full(&[a], 7, 2), Choice::Replace(0));
        assert_eq!(full(&[a], 7, 1), Choice::Full);
        assert_eq!(full(&[a], 8, 2), Choice::Full);
        assert_eq!(full(&[Slot { sole: None, ..a }], 7, 2), Choice::Full);
        let retiring = Slot { retiring: true, ..a };
        assert_eq!(full(&[retiring], 7, 2), Choice::Full);
        assert_eq!(full(&[retiring, slot(A, 8)], 8, 2), Choice::Full);
        assert_eq!(choose(&[retiring], Some(A), None, 1, 8, 1), Choice::Full);
    }

    #[test]
    fn each_opaque_frame_uses_its_own_slot_but_can_replace_it_on_navigation() {
        let slots = [
            Slot { partition: Some(3), ..slot(A, 10) },
            Slot { partition: Some(3), ..slot(sites::OPAQUE, 11) },
        ];
        let pick = |limit, tab| choose(&slots, Some(sites::OPAQUE), Some(3), limit, tab, 2);
        assert_eq!(pick(4, 12), Choice::New);
        assert_eq!(pick(2, 12), Choice::Full);
        assert_eq!(pick(2, 11), Choice::Replace(1));
        assert_eq!(choose(&slots[1..], Some(A), Some(3), 1, 12, 2), Choice::Full);
    }

    #[test]
    fn sandboxed_frames_take_half_of_the_places_and_the_others_all() {
        fn of(site: &str, tab: u64) -> Slot<'_> {
            Slot { partition: Some(3), ..slot(site, tab) }
        }
        let pick = |slots: &[Slot<'_>], site: &str, limit, tab| choose(slots, Some(site), Some(3), limit, tab, 2);
        for limit in [4, 12] {
            let half = limit as u64 / 2;
            let mut slots: Vec<_> = (0..half).map(|n| of(sites::OPAQUE, 10 + n)).collect();
            assert_eq!(pick(&slots[1..], sites::OPAQUE, limit, 90), Choice::New);
            assert_eq!(pick(&slots, sites::OPAQUE, limit, 90), Choice::Full);
            // Another page's sandboxed frames count too.
            assert_eq!(choose(&slots, Some(sites::OPAQUE), Some(4), limit, 90, 2), Choice::Full);
            // One that navigates replaces its own process, once at a time.
            assert_eq!(pick(&slots, sites::OPAQUE, limit, 10), Choice::Replace(0));
            let mut moving = slots.clone();
            moving[0].retiring = true;
            moving.push(of(sites::OPAQUE, 10));
            assert_eq!(pick(&moving, sites::OPAQUE, limit, 11), Choice::Full);
            moving.retain(|s| !leaving(s));
            assert!(matches!(pick(&moving, sites::OPAQUE, limit, 11), Choice::Replace(_)));
            // One the browser has dropped counts until it goes, and is known to go.
            let mut going = slots.clone();
            going[0].left = true;
            assert_eq!(pick(&going, sites::OPAQUE, limit, 90), Choice::Full);
            going.retain(|s| !leaving(s));
            assert_eq!(pick(&going, sites::OPAQUE, limit, 90), Choice::New);
            // The rest of the places are for frames with a site.
            let sites: Vec<_> = (0..half).map(|n| format!("https://s{n}.test")).collect();
            for (n, site) in sites.iter().enumerate() {
                assert_eq!(pick(&slots, site, limit, 50 + n as u64), Choice::New);
                slots.push(of(site, 50 + n as u64));
            }
            assert_eq!(pick(&slots, B, limit, 90), Choice::Full);
            // A frame that becomes sandboxed does not take a place over the share.
            assert_eq!(pick(&slots, sites::OPAQUE, limit, 50), Choice::Full);
        }
        // Without sandboxed frames the others use every place.
        let names: Vec<_> = (0..4).map(|n| format!("https://s{n}.test")).collect();
        let slots: Vec<_> = names.iter().zip(10..).map(|(s, tab)| of(s.as_str(), tab)).collect();
        assert_eq!(pick(&slots[..3], B, 4, 90), Choice::New);
        assert_eq!(pick(&slots, B, 4, 90), Choice::Full);
    }

    #[test]
    fn embedded_sites_never_borrow_a_top_or_another_pages_grant() {
        let slots = [
            Slot { partition: Some(3), ..slot(A, 10) },
            slot(A, 1),
            Slot { partition: Some(4), ..slot(A, 11) },
        ];
        let pick = |part, k, tab| choose(&slots, Some(k), part, 2, tab, 2);
        assert_eq!(pick(None, A, 3), Choice::Reuse(1));
        assert_eq!(pick(None, B, 3), Choice::New);
        assert_eq!(pick(Some(3), A, 3), Choice::Reuse(0));
        assert_eq!(pick(Some(4), A, 3), Choice::Reuse(2));
        assert_eq!(pick(Some(5), A, 10), Choice::Full);
        assert_eq!(pick(Some(4), B, 10), Choice::Full);
        assert_eq!(pick(Some(4), B, 11), Choice::Replace(2));
    }
}
