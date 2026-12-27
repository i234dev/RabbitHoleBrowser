//! Which tabs give up their page when memory is short (they reload when
//! shown). A tab with the user's unsent input or playing sound never does.

use super::tab::Tab;
use super::{memlog, App, TrimResponse};

/// What the choice needs to know about a tab that has a page to give up.
#[derive(Clone, Copy, Debug)]
struct TabUse {
    last_used: u64,
    protected: bool,
    active: bool,
}

/// The positions in `tabs` to discard. None: a tab with nothing to give up.
fn victims(response: TrimResponse, tabs: &[Option<TabUse>]) -> Vec<usize> {
    let mut background: Vec<(usize, TabUse)> = tabs.iter().enumerate()
        .filter_map(|(i, t)| t.filter(|t| !t.active).map(|t| (i, t))).collect();
    // A third of them, protected ones counted, but at least two.
    let count = match response {
        TrimResponse::Caches => return Vec::new(),
        TrimResponse::DiscardOldest => background.len().div_ceil(3).max(2),
        TrimResponse::DiscardBackground | TrimResponse::DiscardAll => background.len(),
    };
    background.retain(|(_, t)| !t.protected);
    background.sort_by_key(|(_, t)| t.last_used);
    let mut out: Vec<usize> = background.into_iter().take(count).map(|(i, _)| i).collect();
    if response == TrimResponse::DiscardAll {
        out.extend(tabs.iter().position(|t| t.is_some_and(|t| t.active && !t.protected)));
    }
    out
}

impl Tab {
    /// The user's unsent input or playing sound is here.
    pub(super) fn holds_user_work(&self) -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.embeds.holds_user_work() {
            return true;
        }
        self.state.holds_user_work()
    }
}

impl App {
    /// Discard the tabs `response` asks for.
    pub(super) fn discard_for(&mut self, response: TrimResponse) {
        let tabs: Vec<Option<TabUse>> = self.tabs.iter().enumerate().map(|(i, t)| {
            (!t.discarded && !t.history.is_empty()).then(|| TabUse { last_used: t.last_used, protected: t.holds_user_work(), active: i == self.active })
        }).collect();
        for i in victims(response, &tabs) {
            if i == self.active {
                self.discard_active_in_background("trim level");
            } else {
                self.discard_tab(i);
            }
        }
        memlog::purge_later();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::trim_response;

    fn tab(last_used: u64) -> Option<TabUse> {
        Some(TabUse { last_used, protected: false, active: false })
    }

    #[test]
    fn each_level_takes_its_share_of_the_oldest_unprotected_tabs() {
        // 0 is the newest background tab, 6 the oldest; 4 and 6 are
        // protected, 7 is active, 8 has no page.
        let mut tabs: Vec<Option<TabUse>> = (0..7).map(|i| tab(70 - i * 10)).collect();
        for i in [4, 6] {
            tabs[i].as_mut().unwrap().protected = true;
        }
        tabs.push(Some(TabUse { last_used: 1, protected: false, active: true }));
        tabs.push(None);
        let at = |level, hidden| victims(trim_response(level, hidden), &tabs);
        for hidden in [false, true] {
            for level in [0, 5, 20] {
                assert!(at(level, hidden).is_empty(), "level {level}");
            }
            // A third of seven, rounded up.
            assert_eq!(at(10, hidden), [5, 3, 2], "level 10");
            for level in [15, 40, 60] {
                assert_eq!(at(level, hidden), [5, 3, 2, 1, 0], "level {level}");
            }
        }
        assert_eq!(at(80, false), [5, 3, 2, 1, 0]);
        assert_eq!(at(80, true), [5, 3, 2, 1, 0, 7]);
        tabs[7].as_mut().unwrap().protected = true;
        assert_eq!(victims(TrimResponse::DiscardAll, &tabs), [5, 3, 2, 1, 0]);
    }

    #[test]
    fn low_memory_takes_at_least_two_tabs() {
        let tabs = [tab(3), tab(1), tab(2)];
        assert_eq!(victims(TrimResponse::DiscardOldest, &tabs), [1, 2]);
        assert_eq!(victims(TrimResponse::DiscardOldest, &tabs[..1]), [0]);
        assert!(victims(TrimResponse::DiscardOldest, &[]).is_empty());
    }
}
