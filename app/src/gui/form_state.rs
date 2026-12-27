//! The form state of a tab's history entries: kept by the browser process, in
//! memory only, and handed back to the document at the address that gave it
//! when its entry is gone back or forward to, or loaded again after the tab
//! was discarded.

use std::sync::Arc;

use rabbithole_engine::{bounded_form_state, net::Url, SavedControl};

type Controls = Arc<Vec<SavedControl>>;

/// The most entries of a tab that keep a state: the oldest give theirs up.
const MAX_ENTRIES: usize = 32;

/// The address an entry's state is bound to: the document's without fragment.
pub(crate) fn address(url: &Url) -> String {
    url.without_fragment().to_string()
}

#[derive(Default)]
pub struct FormStates {
    /// (history entry, address, state).
    entries: Vec<(usize, String, Controls)>,
    /// The entry the navigation under way shows again.
    again: Option<usize>,
}

impl FormStates {
    pub(crate) fn store(&mut self, entry: usize, url: &Url, controls: Vec<SavedControl>) {
        self.remove(entry);
        let controls = bounded_form_state(controls);
        if !controls.is_empty() {
            self.entries.push((entry, address(url), Arc::new(controls)));
            if self.entries.len() > MAX_ENTRIES { self.entries.remove(0); }
        }
    }

    fn remove(&mut self, entry: usize) {
        self.entries.retain(|e| e.0 != entry);
    }

    /// The history list now ends before `len`.
    pub(crate) fn truncate(&mut self, len: usize) {
        self.entries.retain(|e| e.0 < len);
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    /// Entry `entry` is about to be shown again.
    pub(crate) fn show_again(&mut self, entry: usize) {
        self.again = Some(entry);
    }

    /// A navigation that is not one back to an entry: nothing is put back.
    pub(crate) fn forget_again(&mut self) {
        self.again = None;
    }

    /// The user reloads the entry: what was typed in it is gone.
    pub(crate) fn reload(&mut self, entry: usize) {
        self.again = None;
        self.remove(entry);
    }

    /// What to give the document that is asked for at `url` for entry `entry`.
    pub(crate) fn due(&self, entry: usize, url: &Url) -> Option<Controls> {
        self.again.filter(|&e| e == entry)?;
        let url = address(url);
        self.entries.iter().find(|e| e.0 == entry && e.1 == url).map(|e| e.2.clone())
    }

    /// A document at `url` was committed as entry `entry`. It keeps the
    /// entry's state only if that is what was being shown again.
    pub(crate) fn committed(&mut self, entry: usize, url: &Url) {
        if self.due(entry, url).is_none() {
            self.remove(entry);
        }
        self.again = None;
    }

    #[cfg(test)]
    pub(crate) fn entries(&self) -> Vec<(usize, &str, &[SavedControl])> {
        self.entries.iter().map(|e| (e.0, e.1.as_str(), e.2.as_slice())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_engine::SavedState;

    #[test]
    fn form_state_is_only_for_its_entry_and_address() {
        let url = |s: &str| Url::parse(s).unwrap();
        let typed = || vec![SavedControl {
            form: String::new(), name: "q".into(), kind: "text".into(), value: String::new(), index: 0, count: 1,
            state: SavedState::Text("typed".into()),
        }];
        let mut forms = FormStates::default();
        forms.store(1, &url("https://a.example/form#top"), typed());
        assert!(forms.due(1, &url("https://a.example/form")).is_none(), "not a traversal");
        forms.show_again(1);
        assert!(forms.due(1, &url("https://b.example/form")).is_none(), "another origin");
        assert!(forms.due(1, &url("http://a.example/form")).is_none(), "another scheme");
        assert!(forms.due(0, &url("https://a.example/form")).is_none(), "another entry");
        assert!(forms.due(1, &url("https://a.example/form#end")).is_some());
        forms.committed(1, &url("https://a.example/form"));
        assert_eq!(forms.entries().len(), 1);
        forms.show_again(1);
        forms.committed(1, &url("https://b.example/elsewhere"));
        assert!(forms.entries().is_empty(), "redirected away");
        forms.store(1, &url("https://a.example/form"), typed());
        forms.truncate(1);
        assert!(forms.entries().is_empty());
        forms.store(0, &url("https://a.example/form"), typed());
        forms.reload(0);
        assert!(forms.entries().is_empty());
        for entry in 0..MAX_ENTRIES + 1 {
            forms.store(entry, &url("https://a.example/form"), typed());
        }
        assert_eq!(forms.entries().len(), MAX_ENTRIES);
        assert_eq!(forms.entries()[0].0, 1);
    }
}
