//! An embedded select can only consume a recent interaction with its own
//! visible control. Its actions never use the active tab's content handle.

use super::{App, Document, Route, ToContent, Tree};
use crate::gui::chrome::{Action, Menu, MenuItem};
use crate::gui::UiFocus;
use rabbithole_engine::dom::NodeId;
use rabbithole_engine::gfx::Rect;
use winit::keyboard::NamedKey;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Select {
    route: Route,
    node: NodeId,
    control: Rect,
    anchor: Rect,
    bounds: Rect,
}

fn options_ok(options: &[(String, bool, bool)]) -> bool {
    !options.is_empty() && options.len() <= 1024
        && options.iter().all(|(label, _, _)| label.len() <= 1024)
        && options.iter().map(|(label, _, _)| label.len()).sum::<usize>() <= 64 * 1024
}

fn fit_menu(menu: Rect, control: Rect, clip: Rect) -> Option<Rect> {
    let (left, top) = (clip.x.ceil(), clip.y.ceil());
    let (right, bottom) = (clip.right().floor(), clip.bottom().floor());
    let w = menu.w.max(control.w).ceil().min(right - left);
    let h = menu.h.ceil();
    if w < menu.w || h > bottom - top || w <= 0.0 || h <= 0.0 { return None; }
    let x = control.x.round().clamp(left, right - w);
    let y = if control.bottom() + h <= bottom { control.bottom().ceil() } else { control.y.floor() - h };
    Some(Rect::new(x, y.clamp(top, bottom - h), w, h))
}

impl Tree {
    pub(super) fn open_select(&self, app: &mut App, route: Route, node: NodeId, options: Vec<(String, bool, bool)>, rect: Rect) {
        let Some(tab) = app.tab() else { return };
        if !self.take_select_intent(route, rect, tab.scroll) || !app.select_allowed()
            || app.dropdown.is_some() || !options_ok(&options) {
            return;
        }
        // (Below that zoom the page cannot be shown: see `App::select_document`.)
        if app.viewport_meta && tab.zoom_limits().0 > 1.0 { return; }
        let Some((anchor, clip)) = self.display.control(route, rect) else { return };
        // The list is placed in the unmagnified picture of the page.
        app.set_visual(Default::default(), false);
        let chrome = app.chrome();
        let target = Select { route, node, control: rect, anchor, bounds: Rect::default() };
        let mut selected = None;
        let items = options.into_iter().enumerate().map(|(i, (label, checked, disabled))| {
            if checked { selected = Some(i); }
            let prefix = if checked { "✓ " } else { "   " };
            MenuItem::new(&format!("{prefix}{label}"), Action::EmbeddedOption(target, i)).disabled(disabled)
        }).collect();
        let mut menu = Menu::new(0.0, 0.0, items, chrome.s, &app.engine.fonts, app.ui_font, clip.w, clip.h, chrome.mobile);
        let Some(bounds) = fit_menu(menu.rect, anchor, clip) else { return };
        if !self.display.owns(route, bounds) { return; }
        menu.rect = bounds;
        for item in &mut menu.items {
            if let Action::EmbeddedOption(select, _) = &mut item.action {
                select.bounds = bounds;
            }
        }
        menu.hover = selected;
        if let Some(i) = selected {
            menu.first_visible = (i + 1).saturating_sub(menu.max_visible);
        }
        app.dropdown = Some(menu);
        app.apply_cursor();
        app.request_redraw();
    }
}

impl Menu {
    pub(in crate::gui) fn embedded_select(&self) -> Option<Select> {
        match self.items.first()?.action {
            Action::EmbeddedOption(select, _) => Some(select),
            _ => None,
        }
    }
}

impl App {
    fn select_allowed(&self) -> bool {
        !self.in_background && self.ui_focus == UiFocus::Page && self.menu.is_none() && self.context_menu.is_none()
            && self.window.as_ref().is_none_or(|w| w.has_focus())
            && self.hang_bar().is_none() && self.crash_bar().is_none()
    }

    fn select_document(&self, target: Select) -> Option<&Document> {
        let tab = self.tab()?;
        if tab.frame.is_none() || !self.select_allowed() { return None; }
        // The list is part of the picture that is magnified, while a press
        // looks for its rows where they were: a zoom ends it.
        if tab.visual.zoomed() || tab.shown_visual().zoomed() { return None; }
        let tree = &tab.embeds;
        let doc = tree.focused(target.route, tab.scroll)?;
        if doc.state.focus_control != Some((target.node, target.control))
            || tree.display.control(target.route, target.control)?.0 != target.anchor
            || !tree.display.owns(target.route, target.bounds) {
            return None;
        }
        Some(doc)
    }

    pub(in crate::gui) fn choose_embedded_option(&self, target: Select, index: usize) {
        if let Some(doc) = self.select_document(target) {
            doc.handle.send(ToContent::SelectOption { node: target.node, index });
        }
    }

    /// Draw under browser chrome. Clipping also contains long labels, glyph
    /// overhang and shadows, independently of text measurement.
    pub(in crate::gui) fn draw_embedded_select(&mut self, scale: f32) {
        let Some(menu) = &self.dropdown else { return };
        let Some(target) = menu.embedded_select() else { return };
        if target.bounds != menu.rect || self.select_document(target).is_none() {
            self.dropdown = None;
            return;
        }
        self.canvas.push_clip(menu.rect);
        menu.draw(&mut self.canvas, &self.engine.fonts, self.ui_font, self.ui_font_bold, scale);
        self.canvas.pop_clip();
    }

    /// Shared by the native event loop and the windowless session driver.
    pub(in crate::gui) fn embedded_select_key(&mut self, key: Option<NamedKey>) -> bool {
        let Some(menu) = self.dropdown.as_mut().filter(|m| m.embedded_select().is_some()) else { return false };
        match key {
            Some(NamedKey::ArrowUp | NamedKey::ArrowDown) => menu.step(key == Some(NamedKey::ArrowDown)),
            Some(NamedKey::Enter | NamedKey::Space) => {
                let action = menu.hover.filter(|&i| i >= menu.first_visible && i < menu.first_visible + menu.max_visible)
                    .and_then(|i| menu.items.get(i)).filter(|item| item.enabled).map(|item| item.action.clone());
                self.dropdown = None;
                if let Some(Action::EmbeddedOption(target, index)) = action {
                    self.choose_embedded_option(target, index);
                }
            }
            Some(NamedKey::Escape | NamedKey::BrowserBack) => self.dropdown = None,
            _ => {}
        }
        self.request_redraw();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropdown_fits_whole_pixels_or_is_refused() {
        let clip = Rect::new(100.2, 20.1, 200.6, 90.5);
        let control = Rect::new(160.0, 88.0, 120.0, 20.0);
        let menu = Rect::new(0.0, 0.0, 178.0, 64.0);
        assert_eq!(fit_menu(menu, control, clip), Some(Rect::new(122.0, 24.0, 178.0, 64.0)));
        assert!(fit_menu(Rect { w: 200.0, ..menu }, control, clip).is_none());
        assert!(fit_menu(Rect { h: 90.0, ..menu }, control, clip).is_none());
    }

    #[test]
    fn dropdown_limits_count_and_total_label_bytes_before_measuring() {
        let option = ("x".repeat(1024), false, false);
        assert!(options_ok(&vec![option.clone(); 64]));
        assert!(!options_ok(&vec![option; 65]));
        assert!(!options_ok(&vec![(String::new(), false, false); 1025]));
        assert!(!options_ok(&[("x".repeat(1025), false, false)]));
        assert!(!options_ok(&[]));
    }
}
