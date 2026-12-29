//! The menu a long press opens on a text field of a page. The clipboard is
//! read when the user chooses Paste, never before, and its text goes to the
//! document whose field was pressed and to no other.

use rabbithole_engine::field_menu::{FieldEdit, FieldMenu};

use super::chrome::{Action, MenuItem};
use super::content::ToContent;
use super::App;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FieldAction {
    Cut,
    Copy,
    Paste,
    SelectAll,
}

/// The document whose field was pressed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FieldOwner {
    tab: u64,
    epoch: u64,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    frame: Option<super::embedded::FieldFrame>,
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
pub(crate) type FrameOwner = super::embedded::FieldFrame;
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
pub(crate) type FrameOwner = std::convert::Infallible;

fn items(menu: FieldMenu, owner: FieldOwner) -> Vec<MenuItem> {
    [(menu.cut, "Cut", FieldAction::Cut), (menu.copy, "Copy", FieldAction::Copy), (menu.paste, "Paste", FieldAction::Paste), (menu.select_all, "Select all", FieldAction::SelectAll)]
        .into_iter()
        .filter(|(offered, ..)| *offered)
        .map(|(_, label, what)| MenuItem::new(label, Action::EditField(owner, what)))
        .collect()
}

impl App {
    /// `frame`: the field is in a frame of another process.
    pub(crate) fn open_field_menu(&mut self, menu: FieldMenu, frame: Option<FrameOwner>) {
        // (It does not come over the browser's own question.)
        if self.network_prompt.is_some() || self.sign_in().is_some() {
            return;
        }
        #[cfg(target_os = "android")]
        if !self.accepts_page_popup() { return; }
        let Some((tab, epoch)) = self.tab().and_then(|t| Some((t.id, t.content.as_ref()?.epoch))) else { return };
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
        let _ = frame;
        let owner = FieldOwner {
            tab,
            epoch,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            frame,
        };
        let items = items(menu, owner);
        if !items.is_empty() {
            let (x, y) = self.context_pos;
            self.show_context_menu(items, x, y);
        }
    }

    pub(crate) fn edit_field(&mut self, owner: FieldOwner, what: FieldAction) {
        if !self.owns_field(owner) {
            return;
        }
        let edit = match what {
            FieldAction::Cut => FieldEdit::Cut,
            FieldAction::Copy => FieldEdit::Copy,
            FieldAction::SelectAll => FieldEdit::SelectAll,
            FieldAction::Paste => match self.clipboard_get().filter(|text| !text.is_empty()) {
                Some(text) => FieldEdit::Paste(text),
                None => {
                    self.set_status("There is no text to paste");
                    return;
                }
            },
        };
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if let Some(frame) = owner.frame {
            if let Some(tab) = self.tab() { tab.embeds.edit_field(frame, edit, tab.scroll); }
            return;
        }
        self.send_active(ToContent::EditField(edit));
    }

    /// Is the page still there, with the keyboard where it was?
    fn owns_field(&self, owner: FieldOwner) -> bool {
        let Some(tab) = self.tab() else { return false };
        if tab.id != owner.tab || tab.content.as_ref().is_none_or(|c| c.epoch != owner.epoch) {
            return false;
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        return match owner.frame {
            Some(frame) => tab.embeds.has_field(frame, tab.scroll),
            None => !tab.embeds.captures_keyboard(),
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_shows_only_what_applies() {
        let owner = FieldOwner {
            tab: 1,
            epoch: 1,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            frame: None,
        };
        let labels = |cut, copy, paste, select_all| items(FieldMenu { cut, copy, paste, select_all }, owner).into_iter().map(|i| i.label).collect::<Vec<_>>().join(", ");
        assert_eq!(labels(false, false, true, false), "Paste");
        assert_eq!(labels(true, true, true, true), "Cut, Copy, Paste, Select all");
        assert_eq!(labels(false, true, false, false), "Copy");
        assert_eq!(labels(false, false, false, false), "");
    }
}
