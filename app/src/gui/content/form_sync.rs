//! The page's side of the form state its history entry keeps (see
//! `gui::form_state`): it says what its forms hold shortly after the user
//! changes something, when it is hidden and before it is left, and takes back
//! what the browser hands to it.

use std::cell::RefCell;

use rabbithole_engine::{net::Url, Page, SavedControl};

use super::*;
use crate::gui::form_state::address;

/// How long a change may wait to be told.
const SETTLED: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct FormSync {
    /// Came with the `Navigate` that follows.
    pub(super) incoming: Option<(Url, Vec<SavedControl>)>,
    /// For the document being loaded.
    next: Option<(Url, Vec<SavedControl>)>,
    /// The user has pressed or typed in this document.
    pub(super) input: bool,
    seen: u64,
    pub(super) due: Option<Instant>,
    sent: RefCell<Vec<SavedControl>>,
}

impl FormSync {
    pub(super) fn navigating(&mut self) {
        self.next = self.incoming.take();
    }

    /// `page` takes the place of the document: it gets what was kept for its
    /// address, and no other.
    pub(super) fn install(&mut self, page: &mut Page) {
        let kept = self.next.take().filter(|(url, _)| address(url) == address(&page.url));
        page.script.form_restore = kept.map(|(_, controls)| controls).unwrap_or_default();
        *self = FormSync { incoming: self.incoming.take(), ..FormSync::default() };
    }
}

impl Worker {
    /// Tell the browser what the forms hold. `always`: also when that is what
    /// it was last told, as the entry on show may be another by now.
    pub(super) fn send_form_state(&self, always: bool) {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.config.embedding.is_some() { return; }
        // (No control has changed: nothing to look for.)
        let Some(page) = self.page.as_ref().filter(|p| p.doc.control_epoch() != 0) else { return };
        let state = page.form_state();
        // (What is still to be put back is not to be replaced by nothing.)
        if state.is_empty() && (!self.forms.input || !page.script.form_restore.is_empty()) { return; }
        let mut sent = self.forms.sent.borrow_mut();
        if !always && *sent == state { return; }
        sent.clone_from(&state);
        (self.sink)(self.tab_id, self.epoch, FromContent::FormState(state));
    }

    /// Once a turn of the loop.
    pub(super) fn sync_form_state(&mut self) {
        let Some(page) = self.page.as_mut() else { return };
        let restored = std::mem::take(&mut page.script.form_restored);
        let epoch = page.doc.control_epoch();
        if self.forms.input && epoch != self.forms.seen {
            self.forms.seen = epoch;
            self.forms.due.get_or_insert_with(|| Instant::now() + SETTLED);
        }
        if restored {
            self.mutate_page(|_| {});
            self.sync_edit_from_page();
        }
        if self.forms.due.is_some_and(|due| Instant::now() >= due) {
            self.forms.due = None;
            self.send_form_state(false);
        }
    }
}
