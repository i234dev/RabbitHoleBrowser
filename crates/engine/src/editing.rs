//! Keyboard default actions shared by the GUI, frame routing and automation.
use crate::scripting::{input_event_init, EngineEnv, ScriptOutcome};
use crate::{Engine, Modifiers, Page};
use rabbithole_dom::BoundaryPoint;
use rabbithole_script::EventDetail;

#[derive(Default)]
pub(crate) struct EditClipboard {
    serial: u64,
    platform_copy: String,
    /// What a script copied with the user's activation, until the embedder
    /// takes it.
    pub(crate) script_copy: Option<String>,
    pub(crate) text: String,
    pub(crate) html: Option<String>,
}

impl Engine {
    /// Selection defaults after an uncancelled keydown. Native text
    /// controls keep their own selection and caret behavior.
    pub fn document_selection_key_default(&self, page: &mut Page, key: &str, mods: Modifiers) -> Option<ScriptOutcome> {
        let shortcut = mods.ctrl || mods.meta;
        let extend = mods.shift && matches!(key, "ArrowLeft" | "ArrowRight");
        let all = shortcut && matches!(key, "a" | "A");
        let native_control = page.state.focused.is_some_and(|node| {
            matches!(page.doc.tag(node), Some("input" | "textarea"))
                && crate::pointer::is_text_entry(&page.doc, node)
        });
        if !(extend || all) || mods.alt || native_control {
            return None;
        }
        let host = page.state.focused.and_then(|node| page.doc.editing_host(node));
        let mut out = ScriptOutcome::default();
        if extend {
            let focus = page.doc.selection()?.focus();
            let to = page.moved_position(focus, key == "ArrowRight", shortcut);
            if host.is_none() || page.doc.editing_host(to.node) == host {
                self.change_document_selection(page, &mut out, |doc| doc.extend_selection(to));
            }
        } else {
            let root = host.or_else(|| page.doc.body()).or_else(|| page.doc.html_element())?;
            let start = BoundaryPoint { node: root, offset: 0 };
            let end = BoundaryPoint { node: root, offset: page.doc.node_length(root) };
            self.change_document_selection(page, &mut out, |doc| doc.set_selection(start, end));
        }
        Some(out)
    }

    pub fn clipboard_serial(&self) -> u64 { self.edit_clipboard.borrow().serial }

    /// What a page's script copied for the user (a "Copy" button) since the
    /// last call, for the clipboard of the system.
    pub fn take_script_copy(&self) -> Option<String> {
        self.edit_clipboard.borrow_mut().script_copy.take()
    }

    pub fn copied_text_since(&self, serial: u64) -> Option<String> {
        let clip = self.edit_clipboard.borrow();
        (clip.serial != serial).then(|| clip.platform_copy.clone())
    }

    /// Keyboard default after an uncancelled keydown. GUI paste supplies its
    /// own text for this gesture. Headless input uses this Engine's clipboard.
    pub fn clipboard_key_default(&self, page: &mut Page, key: &str, mods: Modifiers, platform_text: Option<&str>) -> Option<ScriptOutcome> {
        if !(mods.ctrl || mods.meta) || mods.alt { return None; }
        let command = match key {
            "c" | "C" if !mods.shift => "copy",
            "x" | "X" if !mods.shift => "cut",
            "v" | "V" => "paste",
            _ => return None,
        };
        let (text, html) = match (command, platform_text) {
            ("paste", Some(text)) => (text.to_owned(), None),
            ("paste", None) => {
                let clip = self.edit_clipboard.borrow();
                (clip.text.clone(), if mods.shift { None } else { clip.html.clone() })
            }
            _ => (String::new(), None),
        };
        self.ensure_script_host(page);
        let mut host = page.script.host.take()?;
        let mut env = EngineEnv { engine: self, page };
        host.realm().begin_task();
        let handled = host.clipboard_gesture(&mut env, command, &text, html.as_deref());
        host.run_jobs(&mut env);
        host.realm().set_deadline(None);
        page.script.host = Some(host);
        match handled {
            rabbithole_script::ClipboardGesture::Ignored => return None,
            rabbithole_script::ClipboardGesture::Copied(text) if platform_text.is_some() && command != "paste" => {
                let mut clip = self.edit_clipboard.borrow_mut();
                clip.platform_copy = text;
                // (The gesture's own copy, which `copied_text_since` tells.)
                clip.script_copy = None;
                clip.serial = clip.serial.wrapping_add(1);
            }
            _ => {}
        }
        // Paste and cut change the text without an `input` event of the engine.
        if command != "copy" {
            if let Some(node) = page.state.focused.or_else(|| page.doc.selection().map(|s| s.focus().node)) {
                let target = if matches!(page.doc.tag(node), Some("input" | "textarea")) { Some(node) } else { page.doc.editing_host(node) };
                if let Some(target) = target { page.doc.note_user_entry(target); }
            }
        }
        Some(self.settle(page, false))
    }

    fn editable_history_target(&self, page: &Page, target: usize) -> bool {
        if matches!(page.doc.tag(target), Some("input" | "textarea")) {
            return page.doc.supports_control_selection(target)
                && !crate::pointer::is_disabled_control(&page.doc, target)
                && page.doc.attr(target, "readonly").is_none();
        }
        page.doc.editing_host(target) == Some(target)
    }

    fn history_gesture(&self, page: &mut Page, redo: bool) -> Option<ScriptOutcome> {
        let step = page.doc.edit_history_step(redo)?;
        let (target, _) = step;
        if !self.editable_history_target(page, target) { return Some(ScriptOutcome::default()); }
        let identity = page.doc.weak_identity();
        let op = if redo { "historyRedo" } else { "historyUndo" };
        self.ensure_script_host(page);
        let mut out = self.dispatch_event(page, target, "beforeinput", input_event_init(op, None, true));
        if !out.default_prevented && out.navigation.is_none() && identity.is_for(&page.doc)
            && page.doc.edit_history_step(redo) == Some(step) && self.editable_history_target(page, target) {
            if let Some(mut host) = page.script.host.take() {
                host.realm().begin_task();
                let changed = host.replay_edit(&mut EngineEnv { engine: self, page }, target, redo);
                host.realm().set_deadline(None);
                page.script.host = Some(host);
                if changed { out.merge(self.dispatch_event(page, target, "input", input_event_init(op, None, false))); }
            }
        }
        Some(out)
    }

    /// Called after keydown. A handled key consumes the GUI default even
    /// if a beforeinput listener prevents the edit or moves focus away.
    pub fn editable_key_default(&self, page: &mut Page, key: &str, mods: Modifiers) -> Option<ScriptOutcome> {
        if (mods.ctrl || mods.meta) && !mods.alt {
            match key {
                "z" | "Z" => return self.history_gesture(page, mods.shift),
                "y" | "Y" if !mods.shift => return self.history_gesture(page, true),
                _ => {}
            }
        }
        let focused = page.state.focused?;
        if matches!(page.doc.tag(focused), Some("input" | "textarea" | "select" | "button")) { return None; }
        let target = page.doc.editing_host(focused)?;
        let shortcut = mods.ctrl || mods.meta;
        if mods.alt { return None; }
        let (command, input_type, text) = match key {
            "Enter" if !shortcut && (mods.shift || page.doc.attr(target, "contenteditable").is_some_and(|v| v.eq_ignore_ascii_case("plaintext-only"))) => ("insertlinebreak", "insertLineBreak", None),
            "Enter" if !shortcut => ("insertparagraph", "insertParagraph", None),
            "Backspace" if !shortcut => ("delete", "deleteContentBackward", None),
            "Delete" if !shortcut => ("forwarddelete", "deleteContentForward", None),
            "b" | "B" if shortcut => ("bold", "formatBold", None),
            "i" | "I" if shortcut => ("italic", "formatItalic", None),
            "u" | "U" if shortcut => ("underline", "formatUnderline", None),
            k if !shortcut && k.chars().count() == 1 && !k.chars().any(char::is_control) => ("inserttext", "insertText", Some(k)),
            _ => return None,
        };
        self.edit_host_text(page, focused, target, command, input_type, text)
    }

    /// Default typing inside frames and in headless input. The GUI's native
    /// control buffer supplies its own text mutations.
    pub(crate) fn frame_control_key_default(&self, page: &mut Page, target: usize, key: &str) -> Option<ScriptOutcome> {
        if !page.doc.supports_control_selection(target) { return None; }
        let (command, input_type, text) = match key {
            "Backspace" => ("delete", "deleteContentBackward", None),
            "Delete" => ("forwarddelete", "deleteContentForward", None),
            "Enter" if page.doc.is_element(target, "textarea") => ("insertlinebreak", "insertLineBreak", None),
            value if value.chars().count() == 1 && !value.chars().any(char::is_control) => ("inserttext", "insertText", Some(value)),
            _ => return None,
        };
        if !self.editable_history_target(page, target) { return Some(ScriptOutcome::default()); }
        let identity = page.doc.weak_identity();
        self.ensure_script_host(page);
        let mut out = self.dispatch_event(page, target, "beforeinput", input_event_init(input_type, text, true));
        if !out.default_prevented && out.navigation.is_none() && identity.is_for(&page.doc)
            && page.state.focused == Some(target) && self.editable_history_target(page, target) {
            out.merge(self.apply_user_edit(page, target, command, input_type, text));
        }
        Some(out)
    }

    fn edit_host_text(&self, page: &mut Page, focused: usize, target: usize, command: &str, input_type: &str, text: Option<&str>) -> Option<ScriptOutcome> {
        let Some(selection) = page.doc.selection() else { return Some(ScriptOutcome::default()); };
        if [selection.start, selection.end].iter().any(|p| page.doc.editing_host(p.node) != Some(target)) {
            return Some(ScriptOutcome::default());
        }
        self.ensure_script_host(page);
        let mut init = input_event_init(input_type, text, true);
        if let Some(EventDetail::Input { target_range, .. }) = &mut init.detail {
            let (mut start, mut end) = (selection.start, selection.end);
            if start == end && matches!(command, "delete" | "forwarddelete") {
                let forward = command == "forwarddelete";
                let next = page.moved_position(start, forward, false);
                let cell = |n| page.doc.ancestor_or_self(n, |p| matches!(page.doc.tag(p), Some("td" | "th")));
                if page.doc.editing_host(next.node) == Some(target) && cell(next.node) == cell(start.node) {
                    if forward { end = next; } else { start = next; }
                }
            }
            if matches!(command, "delete" | "forwarddelete") {
                self.widen_deletion(page, &mut start, &mut end);
            }
            *target_range = Some((start, end));
        }
        let mut out = self.dispatch_event(page, target, "beforeinput", init);
        if out.default_prevented || out.navigation.is_some() || page.state.focused != Some(focused) || page.doc.editing_host(focused) != Some(target) {
            return Some(out);
        }
        out.merge(self.apply_user_edit(page, target, command, input_type, text));
        Some(out)
    }

    fn apply_user_edit(&self, page: &mut Page, target: usize, command: &str, input_type: &str, text: Option<&str>) -> ScriptOutcome {
        let Some(mut host) = page.script.host.take() else { return ScriptOutcome::default(); };
        let changed = {
            let mut env = EngineEnv { engine: self, page };
            host.realm().begin_task();
            let result = host.user_edit(&mut env, target, command, text.unwrap_or(""));
            host.run_jobs(&mut env);
            host.realm().set_deadline(None);
            result
        };
        page.script.host = Some(host);
        if changed {
            self.dispatch_event(page, target, "input", input_event_init(input_type, text, false))
        } else {
            self.settle(page, false)
        }
    }

    /// Like other browsers, a deletion's target range covers the collapsible
    /// spaces that the edit removes because they end up invisible at the
    /// edge of a block, and a selection that ends before the only line break
    /// of a block covers it.
    fn widen_deletion(&self, page: &mut Page, start: &mut rabbithole_dom::BoundaryPoint, end: &mut rabbithole_dom::BoundaryPoint) {
        let is_space = |u: u16| u == 0x20 || u == 0x09 || u == 0x0a;
        // A text node that starts (or ends) a block with collapsible spaces.
        let at_block_edge = |engine: &Self, page: &mut Page, text: rabbithole_dom::NodeId, leading: bool| -> bool {
            let sibling = if leading { page.doc.prev_sibling(text) } else { page.doc.next_sibling(text) };
            if sibling.is_some() {
                return false;
            }
            let Some(parent) = page.doc.parent(text) else { return false };
            let Some(style) = engine.computed_style_now(page, parent) else { return false };
            style.display.is_block_level() && style.white_space.collapses()
        };
        if let Some(units) = page.doc.text(start.node).map(|t| t.encode_utf16().collect::<Vec<u16>>()) {
            if start.offset > 0 && start.offset <= units.len() && units[..start.offset].iter().all(|&u| is_space(u))
                && at_block_edge(self, page, start.node, true) {
                start.offset = 0;
            }
        }
        if let Some(units) = page.doc.text(end.node).map(|t| t.encode_utf16().collect::<Vec<u16>>()) {
            let len = units.len();
            if end.offset < len && units[end.offset..].iter().all(|&u| is_space(u)) && at_block_edge(self, page, end.node, false) {
                end.offset = len;
            } else if end.offset > 0 && end.offset < len && units[..end.offset].iter().all(|&u| is_space(u))
                && is_space(units[end.offset]) && at_block_edge(self, page, end.node, true) {
                // Leading spaces of a block joined to the previous one.
                let mut offset = end.offset;
                while offset < len && is_space(units[offset]) {
                    offset += 1;
                }
                end.offset = offset;
            }
        } else if page.doc.text(end.node).is_none() {
            let children: Vec<_> = page.doc.children(end.node).collect();
            let joins = *start != *end && start.node != end.node && !page.doc.ancestor_or_self(start.node, |a| a == end.node).is_some();
            if end.offset + 1 == children.len() && page.doc.tag(children[end.offset]) == Some("br") && joins {
                end.offset += 1;
            }
        }
    }
}
