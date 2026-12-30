//! Mouse and keyboard handling on the UI thread. Chrome input is handled
//! here; page input is forwarded to the tab's content thread.

use std::time::{Duration, Instant};

use rabbithole_engine::dom::NodeId;
use rabbithole_engine::gfx::Rect;
use rabbithole_engine::net::Url;
use rabbithole_engine::Modifiers;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, NamedKey};
use winit::window::CursorIcon;

use super::chrome::{field_shift, Action, FieldView, Menu, MenuItem, PageScrollbar, ToolButton};
use super::content::{KeyInput, ToContent, ViewSize};
use super::crash;
use super::external;
use super::input::TextBuffer;
use super::omnibox;
use super::tabstrip::{self, TabDrag};
use super::{App, MouseDown, Panel, UiFocus};
#[cfg(not(target_os = "android"))]
use super::UserEvent;

const LINE_SCROLL: f32 = 40.0;

/// A press owned by the page scrollbar, not by page DOM input. The tab and
/// view identity prevent a resize, zoom or tab switch from reusing the grab.
#[derive(Clone, Copy)]
pub(crate) struct ScrollbarDrag {
    tab_id: u64,
    epoch: Option<u64>,
    view: ViewSize,
    area: Rect,
    /// Thumb grab offset; a track press pages once and only captures release.
    grab: Option<f32>,
}

fn button_code(button: MouseButton) -> u8 {
    match button {
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        _ => 0,
    }
}

impl App {
    // ---------------------------------------------------------------- mouse

    pub(crate) fn page_scrollbar(&self) -> Option<PageScrollbar> {
        let tab = self.tab()?;
        let visual = tab.visual;
        PageScrollbar::new(self.picture_area(), self.ui_scale(), tab.content_size().1, self.css_viewport().height / visual.scale, tab.scroll.1 + visual.y)
    }

    /// Called before forwarding a page press. The whole track owns input,
    /// including non-primary clicks, so it cannot activate an element below it.
    fn press_page_scrollbar(&mut self, button: MouseButton, x: f32, y: f32) -> bool {
        let Some(bar) = self.page_scrollbar().filter(|bar| bar.track.contains(x, y)) else { return false };
        if button == MouseButton::Left {
            let tab = self.tab().unwrap();
            let drag = ScrollbarDrag {
                tab_id: tab.id,
                epoch: tab.content.as_ref().map(|content| content.epoch),
                view: self.view_for(self.active),
                area: self.chrome().page_area(),
                grab: bar.thumb.contains(x, y).then_some(y - bar.thumb.y),
            };
            let (sx, sy) = tab.scroll;
            self.scrollbar_drag = Some(drag);
            self.mouse_down = None;
            self.scroll_anim = None;
            if drag.grab.is_none() {
                let step = self.css_viewport().height * if y < bar.thumb.y { -1.0 } else { 1.0 };
                self.set_scroll(sx, sy + step);
            }
            self.apply_cursor();
        }
        true
    }

    /// A logical pointer capture: CursorLeft does not release it. Winit's
    /// pressed-button stream keeps delivering motion/release outside the page.
    fn move_page_scrollbar(&mut self) -> bool {
        let Some(drag) = self.scrollbar_drag else { return false };
        let same_tab = self.tab().is_some_and(|tab| tab.id == drag.tab_id && tab.content.as_ref().map(|content| content.epoch) == drag.epoch);
        if !same_tab || self.view_for(self.active) != drag.view || self.chrome().page_area() != drag.area {
            self.scrollbar_drag = None;
            return true;
        }
        let Some(bar) = self.page_scrollbar() else {
            self.scrollbar_drag = None;
            return true;
        };
        if let Some(grab) = drag.grab {
            let x = self.tab().unwrap().scroll.0;
            let y = bar.scroll_at(self.cursor.y as f32 - grab) - self.visual().y;
            self.set_scroll(x, y);
        }
        self.apply_cursor();
        true
    }

    fn release_page_scrollbar(&mut self, button: MouseButton) -> bool {
        if button != MouseButton::Left || self.scrollbar_drag.is_none() { return false; }
        self.move_page_scrollbar();
        self.scrollbar_drag = None;
        self.update_hover();
        true
    }

    pub(crate) fn handle_cursor_moved(&mut self) {
        if self.move_page_scrollbar() { return; }
        let (x, y) = (self.cursor.x as f32, self.cursor.y as f32);
        // Popup hover.
        let mut popup_hover_changed = false;
        for menu in [&mut self.menu, &mut self.context_menu, &mut self.dropdown].into_iter().flatten() {
            let h = menu.item_at(x, y);
            if h != menu.hover && (h.is_some() || menu.contains(x, y)) {
                menu.hover = h;
                popup_hover_changed = true;
            }
        }
        if popup_hover_changed {
            self.request_redraw();
        }
        // Dragging a tab.
        if let Some(mut d) = self.tab_drag {
            let s = self.ui_scale();
            if d.moved(x, s) {
                let chrome = self.chrome();
                let pinned = self.pinned_flags();
                let (rects, _) = chrome.tab_rects(&pinned);
                if let Some(r) = rects.get(d.index) {
                    let ghost = d.ghost(*r, chrome.tab_bar());
                    let to = tabstrip::drop_index(&rects, &pinned, d.index, ghost.x + ghost.w / 2.0);
                    if to != d.index {
                        self.move_tab(d.index, to);
                        // Keep the grab point under the pointer in the new slot.
                        let (rects, _) = self.chrome().tab_rects(&self.pinned_flags());
                        d.index = to;
                        let _ = rects;
                    }
                }
                self.request_redraw();
            }
            self.tab_drag = Some(d);
            self.apply_cursor();
            return;
        }
        // A press on the page: the page follows the pointer (drag selection).
        if self.mouse_down.as_ref().map(|m| m.on_page).unwrap_or(false) {
            let css = self.to_css_clamped(self.cursor);
            let mods = self.pointer_modifiers();
            self.send_active(ToContent::PointerMove { x: css.0, y: css.1, mods });
            return;
        }
        self.update_hover();
    }

    /// The cursor shape for the chrome under the pointer.
    pub(crate) fn chrome_cursor(&self) -> CursorIcon {
        let (x, y) = (self.cursor.x as f32, self.cursor.y as f32);
        let chrome = self.chrome();
        let over_button = ToolButton::ALL.into_iter().any(|b| chrome.button_rect(b).contains(x, y)) || (chrome.consent_icon && chrome.consent_icon_rect().contains(x, y));
        let (tab_rects, plus) = chrome.tab_rects(&self.pinned_flags());
        let over_tab = tab_rects.iter().any(|r| r.contains(x, y)) || plus.contains(x, y);
        let over_hang_button = self.hang_bar().map(|(_, w, s)| w.contains(x, y) || s.contains(x, y)).unwrap_or(false)
            || self.crash_bar().map(|(_, c, d)| c.contains(x, y) || d.contains(x, y)).unwrap_or(false)
            || self.popup_bar(chrome.page_area()).and_then(|(_, open)| open).is_some_and(|r| r.contains(x, y))
            || self.overlay_bar(chrome.page_area()).is_some_and(|b| b.buttons.iter().any(|(r, _)| r.contains(x, y)));
        let over_bookmark = self.bookmark_at(x, y).is_some();
        let (pf, _, _) = chrome.prompt_controls();
        if chrome.url_text().contains(x, y) || (chrome.find_open && chrome.find_field().contains(x, y)) || (chrome.prompt_open && pf.contains(x, y)) {
            CursorIcon::Text
        } else if over_button || over_tab || over_hang_button || over_bookmark {
            CursorIcon::Pointer
        } else {
            CursorIcon::Default
        }
    }

    /// Bookmark bar item under a point: Some(Some(i)) = a bookmark,
    /// Some(None) = the overflow button.
    pub(crate) fn bookmark_at(&self, x: f32, y: f32) -> Option<Option<usize>> {
        let (items, more) = self.bookmark_bar_items();
        if let Some((i, _)) = items.iter().find(|(_, r)| r.contains(x, y)) {
            return Some(Some(*i));
        }
        if more.map(|m| m.contains(x, y)).unwrap_or(false) {
            return Some(None);
        }
        None
    }

    /// Whether the page may be hovered now: always on desktop, only by a
    /// finger that is down and not scrolling on Android.
    fn page_hover_allowed(&self) -> bool {
        #[cfg(target_os = "android")]
        {
            self.touch_hover_allowed()
        }
        #[cfg(not(target_os = "android"))]
        {
            true
        }
    }

    /// Recompute hover state: toolbar buttons, tabs, bookmarks; the page
    /// hover is computed on the content thread (its answer sets the cursor).
    pub(crate) fn update_hover(&mut self) {
        let (x, y) = (self.cursor.x as f32, self.cursor.y as f32);
        let chrome = self.chrome();
        let mut redraw = false;
        let button = ToolButton::ALL.into_iter().find(|b| chrome.button_rect(*b).contains(x, y));
        if button != self.hover_button {
            self.hover_button = button;
            redraw = true;
        }
        let over_consent = chrome.consent_icon && chrome.consent_icon_rect().contains(x, y);
        if over_consent != self.hover_consent {
            self.hover_consent = over_consent;
            redraw = true;
        }
        let (tab_rects, plus) = chrome.tab_rects(&self.pinned_flags());
        let hover_tab = tab_rects.iter().position(|r| r.contains(x, y));
        let hover_close = hover_tab.filter(|i| !self.tabs[*i].pinned).map(|i| chrome.tab_close_rect(tab_rects[i]).contains(x, y)).unwrap_or(false);
        let hover_plus = plus.contains(x, y);
        if hover_tab != self.hover_tab || hover_close != self.hover_tab_close || hover_plus != self.hover_plus {
            self.hover_tab = hover_tab;
            self.hover_tab_close = hover_close;
            self.hover_plus = hover_plus;
            redraw = true;
        }
        let hb = self.bookmark_at(x, y).flatten();
        if hb != self.hover_bookmark {
            self.hover_bookmark = hb;
            redraw = true;
        }
        let popup_open = self.menu.is_some() || self.context_menu.is_some() || self.dropdown.is_some();
        let over_hang = self.hang_bar().map(|(b, _, _)| b.contains(x, y)).unwrap_or(false) || self.crash_bar().map(|(b, _, _)| b.contains(x, y)).unwrap_or(false)
            || self.popup_bar(self.chrome().page_area()).is_some_and(|(b, _)| b.contains(x, y))
            || self.overlay_bar(self.chrome().page_area()).is_some_and(|b| b.bar.contains(x, y));
        match self.to_css(self.cursor) {
            Some(css) if !popup_open && !over_hang && self.page_hover_allowed() && self.scrollbar_drag.is_none() && !self.page_scrollbar().is_some_and(|bar| bar.track.contains(x, y)) => {
                let mods = self.pointer_modifiers();
                self.send_active(ToContent::PointerMove { x: css.0, y: css.1, mods });
            }
            _ => {
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                self.send_active(ToContent::PointerLeave { mods: self.pointer_modifiers() });
                if let Some(tab) = self.tab_mut() {
                    if tab.hover_link.take().is_some() {
                        redraw = true;
                    }
                }
            }
        }
        self.apply_cursor();
        if redraw {
            self.request_redraw();
        }
    }

    pub(crate) fn handle_mouse_down(&mut self, button: MouseButton, event_loop: &ActiveEventLoop) {
        self.free_keys();
        let (x, y) = (self.cursor.x as f32, self.cursor.y as f32);
        if self.press_network_prompt(x, y, button == MouseButton::Left) { return; }
        let chrome = self.chrome();

        // Popups take precedence.
        if let Some(menu) = self.dropdown.take() {
            if let Some(i) = menu.item_at(x, y) {
                let action = menu.items[i].action.clone();
                if menu.items[i].enabled {
                    self.perform(action, event_loop);
                }
            }
            self.request_redraw();
            return;
        }
        for which in 0..2 {
            let menu = if which == 0 { self.menu.take() } else { self.context_menu.take() };
            if let Some(menu) = menu {
                if let Some(i) = menu.item_at(x, y) {
                    if menu.items[i].enabled {
                        let action = menu.items[i].action.clone();
                        self.perform(action, event_loop);
                    }
                } else if menu.contains(x, y) {
                    // Separator / padding: keep the menu open.
                    if which == 0 {
                        self.menu = Some(menu);
                    } else {
                        self.context_menu = Some(menu);
                    }
                }
                self.request_redraw();
                return;
            }
        }
        if !self.suggestions.is_empty() {
            if let Some(i) = self.suggestion_at(x, y) {
                let url = self.suggestions[i].url.clone();
                self.close_popups();
                self.ui_focus = UiFocus::Page;
                let idx = self.active;
                if button == MouseButton::Middle {
                    self.new_tab(Some(&url), true);
                    self.sync_url_field();
                } else {
                    self.navigate_tab(idx, &url, true);
                }
                return;
            }
        }

        match button {
            MouseButton::Back => {
                self.go_history(-1);
                return;
            }
            MouseButton::Forward => {
                self.go_history(1);
                return;
            }
            _ => {}
        }

        // Tab bar.
        if chrome.tab_bar().contains(x, y) {
            let pinned = self.pinned_flags();
            let (rects, plus) = chrome.tab_rects(&pinned);
            if plus.contains(x, y) {
                if button == MouseButton::Left {
                    self.new_tab(None, false);
                } else if button == MouseButton::Right {
                    self.open_tab_menu(None, x, y);
                }
                return;
            }
            if let Some(i) = rects.iter().position(|r| r.contains(x, y)) {
                let on_close = !self.tabs[i].pinned && chrome.tab_close_rect(rects[i]).contains(x, y);
                match button {
                    MouseButton::Middle => self.close_tab(i, event_loop),
                    MouseButton::Left if on_close => self.close_tab(i, event_loop),
                    MouseButton::Left => {
                        self.activate_tab(i);
                        self.tab_drag = Some(TabDrag::new(i, x, rects[i]));
                    }
                    MouseButton::Right => self.open_tab_menu(Some(i), x, y),
                    _ => {}
                }
            } else if button == MouseButton::Left {
                // Double-click on the empty strip: new tab.
                let now = Instant::now();
                let double = self.last_click.map(|(t, p)| now.duration_since(t) < Duration::from_millis(400) && (p.x - self.cursor.x).abs() < 5.0).unwrap_or(false);
                self.last_click = Some((now, self.cursor));
                if double {
                    self.new_tab(None, false);
                }
            }
            return;
        }

        // Toolbar.
        if chrome.toolbar().contains(x, y) || chrome.bottom_bar().contains(x, y) {
            if chrome.consent_icon && chrome.consent_icon_rect().contains(x, y) && button == MouseButton::Left {
                self.blur_url_field();
                self.new_tab(Some("about:autocookies"), false);
                return;
            }
            if chrome.mobile && button == MouseButton::Left && chrome.star_rect().contains(x, y) {
                self.blur_url_field();
                self.toggle_bookmark();
                return;
            }
            if chrome.url_field().contains(x, y) {
                if button == MouseButton::Right {
                    self.open_url_menu(x, y);
                    return;
                }
                if button != MouseButton::Left {
                    return;
                }
                if self.ui_focus != UiFocus::Url {
                    self.focus_url_field();
                } else {
                    let idx = self.url_index_at(x);
                    self.url_field.set_caret(idx, self.modifiers.shift_key());
                    self.mouse_down = Some(MouseDown { button, pos: self.cursor, on_page: false });
                }
                self.request_redraw();
                return;
            }
            self.blur_url_field();
            let hit = ToolButton::ALL.into_iter().find(|b| chrome.button_rect(*b).contains(x, y));
            let middle = button == MouseButton::Middle;
            if button != MouseButton::Left && !middle {
                return;
            }
            match hit {
                Some(ToolButton::Back) => self.history_button(-1, middle),
                Some(ToolButton::Forward) => self.history_button(1, middle),
                Some(ToolButton::Reload) => {
                    if self.tab().map(|t| t.is_loading()).unwrap_or(false) {
                        self.stop_loading();
                    } else if middle {
                        let i = self.active;
                        self.duplicate_tab(i);
                    } else {
                        self.reload(self.modifiers.shift_key());
                    }
                }
                Some(ToolButton::Home) => {
                    let home = self.settings.homepage.clone();
                    if middle {
                        self.new_tab(Some(&home), true);
                    } else {
                        let idx = self.active;
                        self.navigate_tab(idx, &home, true);
                    }
                }
                Some(ToolButton::Star) => self.toggle_bookmark(),
                Some(ToolButton::Downloads) => {
                    let idx = self.active;
                    self.navigate_tab(idx, "about:downloads", true);
                }
                Some(ToolButton::Menu) => self.open_main_menu(),
                Some(ToolButton::Tabs) => self.open_tabs_menu(),
                None => {}
            }
            return;
        }

        // Bookmarks bar.
        if chrome.bookmarks_bar().contains(x, y) {
            match self.bookmark_at(x, y) {
                Some(Some(i)) => {
                    let url = self.bookmarks.items[i].url.clone();
                    match button {
                        MouseButton::Left if !self.modifiers.control_key() => {
                            let idx = self.active;
                            self.navigate_tab(idx, &url, true);
                        }
                        MouseButton::Left | MouseButton::Middle => {
                            self.new_tab(Some(&url), true);
                        }
                        MouseButton::Right => {
                            let items = vec![
                                MenuItem::new("Open", Action::OpenBookmark(url.clone(), false)),
                                MenuItem::new("Open in new tab", Action::OpenBookmark(url.clone(), true)),
                                MenuItem::new("Open in new window", Action::OpenInNewWindow(Url::parse(&url).unwrap_or_else(super::about_url))),
                                MenuItem::new("Remove", Action::RemoveBookmark(url.clone())).sep(),
                                MenuItem::new("Manage bookmarks…", Action::Bookmarks).key("Ctrl+Shift+O").sep(),
                                MenuItem::new("Hide bookmarks bar", Action::ToggleBookmarksBar).key("Ctrl+Shift+B"),
                            ];
                            self.show_context_menu(items, x, y);
                        }
                        _ => {}
                    }
                }
                Some(None) => {
                    let (shown, more) = self.bookmark_bar_items();
                    let first_hidden = shown.len();
                    let items: Vec<MenuItem> = self.bookmarks.items.iter().skip(first_hidden).take(40).map(|b| MenuItem::new(&b.label().chars().take(50).collect::<String>(), Action::OpenBookmark(b.url.clone(), false))).collect();
                    if let (Some(m), false) = (more, items.is_empty()) {
                        self.show_context_menu(items, m.x, m.bottom());
                    }
                }
                None => {
                    if button == MouseButton::Right {
                        let items = vec![MenuItem::new("Manage bookmarks…", Action::Bookmarks), MenuItem::new("Hide bookmarks bar", Action::ToggleBookmarksBar).key("Ctrl+Shift+B")];
                        self.show_context_menu(items, x, y);
                    }
                }
            }
            return;
        }

        // Find bar.
        if chrome.find_open && chrome.find_bar().contains(x, y) {
            if button != MouseButton::Left {
                return;
            }
            if chrome.find_field().contains(x, y) {
                self.ui_focus = UiFocus::Find;
            } else if chrome.find_button(0).contains(x, y) {
                self.find_step(-1);
            } else if chrome.find_button(1).contains(x, y) {
                self.find_step(1);
            } else if chrome.find_close().contains(x, y) {
                self.close_find();
            }
            self.request_redraw();
            return;
        }

        // "Save as" prompt.
        if chrome.prompt_open && chrome.prompt_bar().contains(x, y) {
            let (field, ok, cancel) = chrome.prompt_controls();
            if ok.contains(x, y) {
                self.answer_save_prompt(true);
            } else if cancel.contains(x, y) {
                self.answer_save_prompt(false);
            } else if field.contains(x, y) {
                self.ui_focus = UiFocus::Prompt;
            }
            self.request_redraw();
            return;
        }

        if self.press_sign_in(x, y, button == MouseButton::Left) || self.press_app_ask(x, y, button == MouseButton::Left) {
            return;
        }

        // Devtools pane.
        if chrome.devtools_open && chrome.devtools_pane().contains(x, y) {
            self.blur_url_field();
            if button == MouseButton::Left {
                self.devtools_click(x, y);
            }
            return;
        }

        // "Pop-up blocked" and "Overlay removed", with their buttons.
        if self.press_popup_bar(x, y, button == MouseButton::Left) || self.press_overlay_bar(x, y, button == MouseButton::Left) {
            return;
        }

        // "Closed unexpectedly" bar.
        if let Some((bar, copy, dismiss)) = self.crash_bar() {
            if bar.contains(x, y) {
                if button == MouseButton::Left {
                    if copy.contains(x, y) {
                        self.crash_copy_report();
                    } else if dismiss.contains(x, y) {
                        self.crash_dismiss();
                    }
                }
                return;
            }
        }

        // "Not responding" bar.
        if let Some((bar, wait, stop)) = self.hang_bar() {
            if bar.contains(x, y) {
                if button == MouseButton::Left {
                    if wait.contains(x, y) {
                        self.hang_wait();
                    } else if stop.contains(x, y) {
                        self.hang_stop();
                    }
                }
                return;
            }
        }

        #[cfg(target_os = "android")]
        if self.isolation_retry_button().is_some_and(|r| r.contains(x, y)) {
            if button == MouseButton::Left {
                self.blur_url_field();
                self.reload_tab(self.active);
                self.request_redraw();
            }
            return;
        }

        if self.press_page_scrollbar(button, x, y) { return; }

        // Page.
        #[cfg(target_os = "android")]
        if self.page_press_blocked() { return; }
        self.blur_url_field();
        if matches!(self.ui_focus, UiFocus::Console | UiFocus::Find | UiFocus::Prompt | UiFocus::SignIn) {
            self.ui_focus = UiFocus::Page;
        }
        let Some(css) = self.to_css(self.cursor) else { return };
        if !matches!(button, MouseButton::Left | MouseButton::Middle | MouseButton::Right) {
            return;
        }
        self.scroll_anim = None;
        // Double click → word selection (click + dblclick on release).
        let mut click_count = 1;
        if button == MouseButton::Left {
            let now = Instant::now();
            let double = self
                .last_click
                .map(|(t, p)| now.duration_since(t) < Duration::from_millis(400) && (p.x - self.cursor.x).abs() < 5.0 && (p.y - self.cursor.y).abs() < 5.0)
                .unwrap_or(false);
            self.last_click = Some((now, self.cursor));
            if double {
                click_count = 2;
            }
        }
        if button == MouseButton::Right {
            self.context_pos = (x, y);
        }
        let mods = self.pointer_modifiers();
        // The play button of a blocked video: a second press while the first
        // waits for the page is not sent (it would queue a second click).
        self.press_candidate = None;
        if button == MouseButton::Left {
            if let Some(target) = self.blocked_button_at(css) {
                if self.press_pending_at(target) {
                    return;
                }
                self.press_candidate = Some(target);
            }
        }
        self.send_active(ToContent::PointerDown { x: css.0, y: css.1, button: button_code(button), mods, click_count });
        // A remote worker may prevent the context menu and need the release.
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if let Some(tab) = self.tab_mut() {
            tab.embeds.update_focus(&mut tab.state);
        }
        if button != MouseButton::Right || cfg!(any(target_os = "linux", target_os = "macos", target_os = "android", windows)) {
            self.mouse_down = Some(MouseDown { button, pos: self.cursor, on_page: true });
        }
    }

    /// Back / forward buttons: middle click opens the entry in a new tab.
    fn history_button(&mut self, delta: isize, new_tab: bool) {
        if !new_tab {
            return self.go_history(delta);
        }
        let Some(t) = self.tab() else { return };
        let target = t.index as isize + delta;
        if let Some(u) = (target >= 0).then(|| t.history.get(target as usize)).flatten().map(|u| u.to_string()) {
            self.new_tab(Some(&u), true);
        }
    }

    /// Byte index in the URL text under window x.
    fn url_index_at(&self, x: f32) -> usize {
        let chrome = self.chrome();
        let s = chrome.s;
        let focused = self.ui_focus == UiFocus::Url;
        let view = FieldView { text_rect: Some(chrome.url_text()), ..FieldView::new(chrome.url_field(), &self.url_field.text, self.url_field.caret, None, focused, "") };
        let shift = field_shift(&self.engine.fonts, self.ui_font, s, &view);
        let fonts = &self.engine.fonts;
        let size = super::chrome::UI_FONT * s;
        let font = self.ui_font;
        super::input::index_for_x(&self.url_field.text, x - chrome.url_text().x + shift, |t| fonts.measure(font, size, t))
    }

    /// Keyboard modifiers in the engine's form.
    pub(crate) fn pointer_modifiers(&self) -> Modifiers {
        let m = self.modifiers;
        Modifiers { ctrl: m.control_key(), shift: m.shift_key(), alt: m.alt_key(), meta: m.super_key() }
    }

    pub(crate) fn handle_mouse_up(&mut self, button: MouseButton, _event_loop: &ActiveEventLoop) {
        if self.release_page_scrollbar(button) { return; }
        if button == MouseButton::Left {
            if let Some(d) = self.tab_drag.take() {
                if d.dragging {
                    self.request_redraw();
                }
                self.apply_cursor();
                return;
            }
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.mouse_down.as_ref().is_some_and(|md| md.button != button) { return; }
        let Some(md) = self.mouse_down.take() else { return };
        if md.button != button || !md.on_page {
            return;
        }
        let inside = self.to_css(self.cursor).is_some();
        let css = self.to_css_clamped(self.cursor);
        let mods = self.pointer_modifiers();
        let _ = md.pos;
        // A tap that started and ended on the play button of a blocked video:
        // show at once that it was received.
        if let Some(target) = self.press_candidate.take() {
            if button == MouseButton::Left && inside && self.blocked_button_at(css) == Some(target) {
                self.begin_button_press(target);
            }
        }
        self.send_active(ToContent::PointerUp { x: css.0, y: css.1, button: button_code(button), mods, inside });
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        self.run_embedded_retry();
    }

    pub(crate) fn handle_wheel(&mut self, delta: MouseScrollDelta) {
        let (x, y) = (self.cursor.x as f32, self.cursor.y as f32);
        let (dx, dy, lines) = match delta {
            MouseScrollDelta::LineDelta(h, v) => (-h * LINE_SCROLL, -v * LINE_SCROLL, true),
            MouseScrollDelta::PixelDelta(p) => (-(p.x as f32) / self.page_scale(), -(p.y as f32) / self.page_scale(), false),
        };
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if !dx.is_finite() || !dy.is_finite() { return; }
        // Shift+wheel scrolls horizontally.
        let (dx, dy) = if self.modifiers.shift_key() && dx == 0.0 { (dy, 0.0) } else { (dx, dy) };
        if let Some(menu) = self.dropdown.as_mut().or(self.menu.as_mut()).or(self.context_menu.as_mut()) {
            if menu.contains(x, y) {
                menu.scroll(if dy > 0.0 { 3 } else { -3 });
                self.request_redraw();
                return;
            }
        }
        let chrome = self.chrome();
        if chrome.devtools_open && chrome.devtools_pane().contains(x, y) {
            self.scroll_devtools(dy);
            return;
        }
        if chrome.tab_bar().contains(x, y) && !self.tabs.is_empty() {
            // Wheel over the strip switches tabs.
            let n = self.tabs.len();
            let next = if dy > 0.0 { (self.active + 1).min(n - 1) } else { self.active.saturating_sub(1) };
            self.activate_tab(next);
            return;
        }
        if self.modifiers.control_key() {
            let z = self.tab().map(|t| t.zoom).unwrap_or(1.0);
            self.set_zoom(z + if dy < 0.0 { 0.1 } else { -0.1 });
            return;
        }
        let (mut dx, mut dy) = (dx, dy);
        if let Some(css) = self.to_css(self.cursor) {
            // Inner scroll containers scroll on the content thread, and so
            // does the page when a script may cancel the wheel; otherwise
            // the page scrolls right here (passive listeners are told).
            let over_container = self.tab().is_some_and(|t| t.frame.as_ref().is_some_and(|f| {
                if dx != 0.0 && dy != 0.0 {
                    f.scroll_container_at(css, t.scroll)
                } else {
                    f.scroll_container_at_axis(css, t.scroll, dy != 0.0)
                }
            }));
            // The child gets the first chance to cancel the wheel or move an
            // inner container, regardless of listeners in the root document.
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            let over_container = self.tab().is_some_and(|t| t.embeds.captures_wheel(css, t.scroll)) || over_container;
            let state = self.tab().map(|t| t.state).unwrap_or_default();
            let mods = self.pointer_modifiers();
            if over_container || state.wheel_blocking {
                crash::event(format_args!("wheel to content {dx:.0},{dy:.0}"));
                // Keep the remaining target of consecutive wheel notches
                // while the document decides whether to consume this one.
                if !lines { self.scroll_anim = None; }
                self.send_active(ToContent::Wheel { x: css.0, y: css.1, dx, dy, mods, scrolled: false, precise: !lines });
                return;
            }
            if state.wheel_listeners {
                self.send_active(ToContent::Wheel { x: css.0, y: css.1, dx, dy, mods, scrolled: true, precise: !lines });
            }
            if state.scroll_lock_x { dx = 0.0; }
            if state.scroll_lock_y { dy = 0.0; }
            if dx == 0.0 && dy == 0.0 { return; }
        }
        if lines {
            self.scroll_by_smooth(dx, dy);
        } else {
            self.scroll_by(dx, dy);
        }
    }

    pub(crate) fn blur_url_field(&mut self) {
        if self.ui_focus == UiFocus::Url {
            self.ui_focus = UiFocus::Page;
            self.url_edited = false;
            self.sync_url_field();
            self.suggestions.clear();
            self.suggestion_sel = None;
            self.request_redraw();
        }
    }

    pub(crate) fn suggestion_rects(&self) -> Vec<Rect> {
        let chrome = self.chrome();
        let field = chrome.url_field();
        let h = (if chrome.mobile { 48.0 } else { 30.0 }) * chrome.s;
        (0..self.suggestions.len()).map(|i| Rect::new(field.x, field.bottom() + 8.0 * chrome.s + i as f32 * h, field.w, h)).collect()
    }

    fn suggestion_at(&self, x: f32, y: f32) -> Option<usize> {
        self.suggestion_rects().iter().position(|r| r.contains(x, y))
    }

    fn show_menu_at(&mut self, items: Vec<MenuItem>, x: f32, y: f32) -> Menu {
        let chrome = self.chrome();
        let win = self.window_size();
        Menu::new(x, y, items, chrome.s, &self.engine.fonts, self.ui_font, win.width as f32, win.height as f32, chrome.mobile)
    }

    pub(crate) fn show_context_menu(&mut self, items: Vec<MenuItem>, x: f32, y: f32) {
        let m = self.show_menu_at(items, x, y);
        self.context_menu = Some(m);
        self.apply_cursor();
        self.request_redraw();
    }

    pub(crate) fn open_main_menu(&mut self) {
        let chrome = self.chrome();
        let r = chrome.button_rect(ToolButton::Menu);
        let zoom = self.tab().map(|t| t.zoom).unwrap_or(1.0);
        let page_external = self.tab().and_then(|t| t.current_url.as_ref()).and_then(|u| external::external_url(&u.to_string())).is_some();
        let mut items = vec![
            MenuItem::new("New tab", Action::NewTab).key("Ctrl+T"),
            MenuItem::new("New window", Action::NewWindow).key("Ctrl+N"),
            MenuItem::new("New private window", Action::NewPrivateWindow).key("Ctrl+Shift+N"),
            MenuItem::new("Reopen closed tab", Action::ReopenClosedTab).key("Ctrl+Shift+T").disabled(self.closed.len() == 0),
            MenuItem::new("History", Action::History).key("Ctrl+H").sep(),
            MenuItem::new("Downloads", Action::Downloads).key("Ctrl+J"),
            MenuItem::new("Bookmarks", Action::Bookmarks).key("Ctrl+Shift+O"),
            MenuItem::new(if self.settings.show_bookmarks_bar { "Hide bookmarks bar" } else { "Show bookmarks bar" }, Action::ToggleBookmarksBar).key("Ctrl+Shift+B"),
            MenuItem::new(&format!("Zoom in ({}%)", (zoom * 100.0).round()), Action::ZoomIn).key("Ctrl++").sep(),
            MenuItem::new("Zoom out", Action::ZoomOut).key("Ctrl+-"),
            MenuItem::new("Reset zoom", Action::ZoomReset).key("Ctrl+0"),
            MenuItem::new("Find in page", Action::Find).key("Ctrl+F").sep(),
            MenuItem::new("Save page as PDF…", Action::PrintPdf).key("Ctrl+P"),
            MenuItem::new("Reader view", Action::ReaderView).key("F9").disabled(!self.reader_available()),
            MenuItem::new("Page text", Action::ViewText),
            MenuItem::new("Open in default browser", Action::OpenInDefaultBrowser).key("Ctrl+Shift+X").disabled(!page_external),
            MenuItem::new("Developer tools", Action::ToggleDevtools).key("F12"),
            MenuItem::new(if self.settings.javascript { "Disable JavaScript" } else { "Enable JavaScript" }, Action::ToggleJavaScript).sep(),
            self.ads_menu_item(),
            self.autoplay_menu_item(),
        ];
        items.extend(self.overlay_menu_items());
        items.extend([
            MenuItem::new(&format!("Cookie dialogs: {}", self.settings.cookie_consent.label()), Action::CycleCookieConsent).key("click to change").sep(),
            MenuItem::new("Handled cookie dialogs…", Action::AutoCookies),
            MenuItem::new(&format!("Theme: {}", self.settings.theme.name()), Action::CycleTheme).key("click to change").sep(),
            MenuItem::new("Settings", Action::Settings).key("Ctrl+,"),
            MenuItem::new("About RabbitHole", Action::About),
            MenuItem::new("Quit", Action::Quit).key("Ctrl+Q").sep(),
        ]);
        if chrome.mobile {
            // On a phone the end of the menu is a long way down.
            if let Some(at) = items.iter().position(|i| i.action == Action::CycleTheme) {
                let theme = items.remove(at);
                items.insert(4, theme.sep());
                if let Some(history) = items.iter_mut().find(|i| i.action == Action::History) { history.separator_before = false; }
                if let Some(next) = items.iter_mut().find(|i| i.action == Action::Settings) { next.separator_before = true; }
            }
            let label = if self.is_bookmarked() { "Remove bookmark" } else { "Bookmark this page" };
            items.insert(6, MenuItem::new(label, Action::ToggleBookmark));
            if cfg!(target_os = "android") {
                items.insert(7, MenuItem::new("Share…", Action::SharePage));
                items.insert(8, MenuItem::new("Open with…", Action::OpenWith));
                if !self.options.private {
                    items.insert(9, MenuItem::new("Add to home screen", Action::AddToHomeScreen).disabled(self.active_web_site().is_none()));
                }
                android_window_items(&mut items, self.options.private);
            }
            overlays_near_the_top(&mut items);
        }
        let m = if chrome.mobile {
            let mut m = self.show_menu_at(items, r.right() - 280.0 * chrome.s, r.y);
            m.rect.y = (chrome.bottom_bar().y - m.rect.h).max(0.0);
            m
        } else {
            self.show_menu_at(items, r.right() - 280.0 * chrome.s, r.bottom() + 4.0 * chrome.s)
        };
        self.menu = Some(m);
        self.request_redraw();
    }

    /// Android: the system share sheet for the current page (URL as the
    /// text, the title as the subject).
    fn share_page(&mut self) {
        let Some((url, title)) = self.tab().and_then(|t| t.current_url.as_ref().map(|u| (u.to_string(), t.title.clone()))) else { return };
        self.share_text(&title, &url);
    }

    fn share_text(&mut self, subject: &str, text: &str) {
        #[cfg(target_os = "android")]
        super::android::share_text(subject, text);
        #[cfg(not(target_os = "android"))]
        {
            // No share sheet on desktop: copy the address.
            let _ = subject;
            self.clipboard_set(text);
        }
    }

    /// Android: let the user open the current page in another browser or app.
    fn open_page_with(&mut self) {
        let Some(url) = self.tab().and_then(|t| t.current_url.as_ref()).map(|u| u.to_string()) else { return };
        if url.starts_with("about:") || url.starts_with("rabbithole:") {
            self.set_status("Internal pages cannot be opened elsewhere");
            return;
        }
        #[cfg(target_os = "android")]
        super::android::open_with(&url);
        #[cfg(not(target_os = "android"))]
        self.clipboard_set(&url);
    }

    /// Send `url` (the page or a link) to the system's default browser.
    /// Only http(s) goes out. On desktop, when RabbitHole itself is the
    /// default browser the address is copied instead of launched; Android
    /// excludes this app on the Java side.
    fn open_in_default_browser(&mut self, url: &str) {
        let Some(url) = external::external_url(url) else {
            self.set_status("Only http and https pages can be opened in another browser");
            return;
        };
        #[cfg(target_os = "android")]
        {
            super::android::open_in_default_browser(&url);
        }
        #[cfg(not(target_os = "android"))]
        {
            let Some(proxy) = self.proxy.clone() else {
                self.set_status("Cannot open another browser right now");
                return;
            };
            // Detecting the default browser and spawning run processes: off the UI thread.
            let spawned = std::thread::Builder::new().name("open-default-browser".into()).spawn(move || {
                let default_is_us = external::rabbithole_is_default() == Some(true);
                let result = if default_is_us { Ok(()) } else { external::open_in_default_browser(&url) };
                let _ = proxy.send_event(UserEvent::Task(Box::new(move |app: &mut App| {
                    if default_is_us {
                        app.clipboard_set(&url);
                        app.set_status("RabbitHole is the default browser; the address was copied instead");
                    } else {
                        match result {
                            Ok(()) => app.set_status("Opened in the default browser"),
                            Err(e) => app.set_status(e),
                        }
                    }
                })));
            });
            if spawned.is_err() {
                self.set_status("Could not start the default browser");
            }
        }
    }

    /// Mobile tab switcher: every tab, then New tab / Close tab.
    pub(crate) fn open_tabs_menu(&mut self) {
        let chrome = self.chrome();
        let r = chrome.button_rect(ToolButton::Tabs);
        let mut items: Vec<MenuItem> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let title: String = t.display_title().chars().take(40).collect();
                MenuItem::new(&format!("{}{}", if i == self.active { "• " } else { "  " }, title), Action::SelectTab(i))
            })
            .collect();
        items.push(MenuItem::new("New tab", Action::NewTab).sep());
        items.push(MenuItem::new("Close tab", Action::CloseTabAt(self.active)));
        items.push(MenuItem::new("Close other tabs", Action::CloseOtherTabs(self.active)).disabled(self.tabs.len() < 2));
        let mut m = self.show_menu_at(items, r.x, r.y);
        m.rect.y = (chrome.bottom_bar().y - m.rect.h).max(0.0);
        self.menu = Some(m);
        self.request_redraw();
    }

    /// Right-click on a tab (or the "+" button).
    fn open_tab_menu(&mut self, tab: Option<usize>, x: f32, y: f32) {
        let mut items = vec![MenuItem::new("New tab", Action::NewTab).key("Ctrl+T")];
        if let Some(i) = tab {
            let pinned = self.tabs[i].pinned;
            items.push(MenuItem::new("Reload", Action::ReloadTab(i)).sep());
            items.push(MenuItem::new("Duplicate", Action::DuplicateTab));
            items.push(MenuItem::new(if pinned { "Unpin tab" } else { "Pin tab" }, Action::PinTab(i)));
            items.push(MenuItem::new("Close tab", Action::CloseTabAt(i)).key("Ctrl+W").sep());
            items.push(MenuItem::new("Close other tabs", Action::CloseOtherTabs(i)).disabled(self.tabs.len() < 2));
            items.push(MenuItem::new("Close tabs to the right", Action::CloseTabsToRight(i)).disabled(i + 1 >= self.tabs.len()));
            if i != self.active {
                self.activate_tab(i);
            }
        }
        items.push(MenuItem::new("Reopen closed tab", Action::ReopenClosedTab).key("Ctrl+Shift+T").disabled(self.closed.len() == 0).sep());
        self.show_context_menu(items, x, y);
    }

    /// Right-click on the address bar.
    fn open_url_menu(&mut self, x: f32, y: f32) {
        if self.ui_focus != UiFocus::Url {
            self.focus_url_field();
        }
        let has_sel = self.url_field.selection().is_some();
        let items = vec![
            MenuItem::new("Cut", Action::UrlCut).key("Ctrl+X").disabled(!has_sel),
            MenuItem::new("Copy", Action::UrlCopy).key("Ctrl+C").disabled(!has_sel),
            MenuItem::new("Paste", Action::UrlPaste).key("Ctrl+V"),
            MenuItem::new("Paste and go", Action::UrlPasteAndGo).key("Ctrl+Shift+V"),
            MenuItem::new("Select all", Action::UrlSelectAll).key("Ctrl+A").sep(),
        ];
        self.show_context_menu(items, x, y);
    }

    pub(crate) fn open_context_menu(&mut self, link: Option<Url>, image: Option<Url>, has_sel: bool, x: f32, y: f32) {
        let (back, fwd) = self.tab().map(|t| (t.can_go_back(), t.can_go_forward())).unwrap_or((false, false));
        let mut items = Vec::new();
        if let Some(l) = &link {
            items.extend(link_menu_items(l, cfg!(target_os = "android")));
        }
        if let Some(img) = &image {
            items.push(MenuItem::new("Open image in new tab", Action::OpenInNewTab(img.clone())).sep());
            items.push(MenuItem::new("Save image as…", Action::SaveUrl(img.clone())));
            items.push(MenuItem::new("Copy image address", Action::CopyLink(img.clone())));
        }
        if has_sel {
            items.push(MenuItem::new("Copy", Action::CopySelection).key("Ctrl+C").sep());
            items.push(MenuItem::new(&format!("Search {} for the selection", self.settings.search_engine.name()), Action::SearchSelection));
        }
        let first_nav = items.len();
        items.push(MenuItem::new("Back", Action::Back).key("Alt+Left").disabled(!back));
        items.push(MenuItem::new("Forward", Action::Forward).key("Alt+Right").disabled(!fwd));
        items.push(MenuItem::new("Reload", Action::Reload).key("F5"));
        if first_nav > 0 {
            items[first_nav] = items[first_nav].clone().sep();
        }
        items.push(MenuItem::new("Bookmark this page", Action::ToggleBookmark).key("Ctrl+D").sep());
        items.push(MenuItem::new("Save page as PDF…", Action::PrintPdf).key("Ctrl+P"));
        items.push(MenuItem::new("Copy page address", Action::CopyPageUrl));
        items.push(MenuItem::new("Reader view", Action::ReaderView).key("F9").disabled(!self.reader_available()));
        items.push(MenuItem::new("View page text", Action::ViewText));
        items.push(MenuItem::new("Inspect", Action::Inspect(x, y)).key("Ctrl+Shift+C").sep());
        self.show_context_menu(items, x, y);
    }

    /// Show a `<select>` popup for the page (`rect` in document px).
    pub(crate) fn open_select_dropdown(&mut self, select: NodeId, options: Vec<(String, bool, bool)>, rect: Rect) {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.tab().is_some_and(|tab| tab.embeds.captures_keyboard()) { return; }
        let chrome = self.chrome();
        let rect = if rect.w > 0.0 || rect.h > 0.0 { self.doc_to_screen(rect) } else { Rect::new(self.cursor.x as f32, self.cursor.y as f32, 0.0, 0.0) };
        let mut selected = None;
        let items: Vec<MenuItem> = options
            .iter()
            .enumerate()
            .map(|(i, (label, sel, disabled))| {
                if *sel {
                    selected = Some(i);
                }
                let text = if *sel { format!("✓ {label}") } else { format!("   {label}") };
                MenuItem::new(&text, Action::SelectOption(select, i)).disabled(*disabled)
            })
            .collect();
        if items.is_empty() {
            return;
        }
        let win = self.window_size();
        let mut menu = Menu::new(rect.x, rect.bottom(), items, chrome.s, &self.engine.fonts, self.ui_font, win.width as f32, win.height as f32, chrome.mobile);
        menu.rect.w = menu.rect.w.max(rect.w);
        if chrome.mobile {
            menu.rect.w = menu.rect.w.min(win.width as f32);
            menu.rect.x = menu.rect.x.min(win.width as f32 - menu.rect.w);
        }
        menu.hover = selected;
        if let Some(sel) = selected {
            menu.reveal(sel);
        }
        self.dropdown = Some(menu);
        self.apply_cursor();
        self.request_redraw();
    }

    /// Execute a menu action.
    pub(crate) fn perform(&mut self, action: Action, event_loop: &ActiveEventLoop) {
        let idx = self.active;
        match action {
            Action::NewTab => {
                self.new_tab(None, false);
            }
            Action::NewWindow => self.open_window(None, false, None),
            Action::NewPrivateWindow => self.open_window(None, true, None),
            Action::ClosePrivateWindow => {
                #[cfg(target_os = "android")]
                self.close_private_window();
            }
            Action::CloseTabAt(i) => self.close_tab(i, event_loop),
            Action::SelectTab(i) => {
                if i < self.tabs.len() {
                    self.activate_tab(i);
                }
            }
            Action::ReopenClosedTab => self.reopen_closed_tab(),
            Action::DuplicateTab => self.duplicate_tab(idx),
            Action::PinTab(i) => self.toggle_pin(i),
            Action::CloseOtherTabs(i) => self.close_other_tabs(i, false, event_loop),
            Action::CloseTabsToRight(i) => self.close_other_tabs(i, true, event_loop),
            Action::ReloadTab(i) => self.reload_tab(i),
            Action::Back => self.go_history(-1),
            Action::Forward => self.go_history(1),
            Action::Reload => self.reload(false),
            Action::Bookmarks => self.navigate_tab(idx, "about:bookmarks", true),
            Action::History => self.navigate_tab(idx, "about:history", true),
            Action::Downloads => self.navigate_tab(idx, "about:downloads", true),
            Action::CycleTheme => self.cycle_theme(),
            Action::Settings => self.navigate_tab(idx, "about:settings", true),
            Action::About => self.navigate_tab(idx, "about:version", true),
            Action::ZoomIn => self.set_zoom(self.tab().map(|t| t.zoom).unwrap_or(1.0) + 0.1),
            Action::ZoomOut => self.set_zoom(self.tab().map(|t| t.zoom).unwrap_or(1.0) - 0.1),
            Action::ZoomReset => self.set_zoom(self.settings.default_zoom),
            Action::Find => self.open_find(),
            Action::PrintPdf => self.print_pdf(),
            Action::Quit => self.shutdown(event_loop),
            Action::OpenInNewTab(u) => self.follow_link(u, true),
            // A bookmark is the user's own choice; a page's link is not.
            Action::OpenInNewWindow(u) => self.open_window(Some(&u.to_string()), false, None),
            Action::OpenLinkInWindow(u, private) => self.open_link_window(u, private),
            Action::CopyLink(u) => self.clipboard_set(&u.to_string()),
            Action::SaveUrl(u) => self.send_active(ToContent::SaveUrl(u)),
            Action::CopySelection => self.send_active(ToContent::CopySelection),
            Action::SearchSelection => {
                self.pending_search = true;
                self.send_active(ToContent::CopySelection);
            }
            Action::ViewText => self.navigate_tab(idx, "about:text", true),
            Action::ReaderView => self.open_reader(idx),
            Action::CopyPageUrl => {
                if let Some(u) = self.tab().and_then(|t| t.current_url.as_ref()).map(|u| u.to_string()) {
                    self.clipboard_set(&u);
                }
            }
            Action::SharePage => self.share_page(),
            Action::ShareLink(u) => self.share_text("", &u.to_string()),
            Action::OpenWith => self.open_page_with(),
            Action::OpenInDefaultBrowser => {
                let url = self.tab().and_then(|t| t.current_url.as_ref()).map(|u| u.to_string()).unwrap_or_default();
                self.open_in_default_browser(&url);
            }
            Action::OpenLinkInDefaultBrowser(u) => self.open_in_default_browser(&u.to_string()),
            Action::SelectOption(node, index) => self.send_active(ToContent::SelectOption { node, index }),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            Action::EmbeddedOption(target, index) => self.choose_embedded_option(target, index),
            Action::EditField(owner, what) => self.edit_field(owner, what),
            Action::ToggleBookmark => self.toggle_bookmark(),
            Action::ToggleBookmarksBar => self.toggle_bookmarks_bar(),
            Action::ToggleJavaScript => self.toggle_javascript(),
            Action::ToggleTrackerBlocking => self.toggle_tracker_blocking(),
            Action::ToggleSiteAds => self.toggle_site_ads(),
            Action::ToggleSiteAutoplay => self.toggle_site_autoplay(),
            Action::RemoveOverlays => self.remove_overlays(false),
            Action::ShowOverlays => self.show_overlays(),
            Action::ToggleSiteOverlays => self.toggle_site_overlays(),
            Action::AddToHomeScreen => self.add_to_home_screen(),
            Action::CycleCookieConsent => self.cycle_cookie_consent(),
            Action::AutoCookies => self.navigate_tab(idx, "about:autocookies", true),
            Action::ToggleDevtools => self.toggle_devtools(),
            Action::Inspect(x, y) => self.inspect_at(x, y),
            Action::UrlCut => {
                if let Some(t) = self.url_field.selected_text().map(|s| s.to_string()) {
                    self.clipboard_set(&t);
                    self.url_field.delete_selection();
                    self.on_url_text_changed(false);
                }
            }
            Action::UrlCopy => {
                if let Some(t) = self.url_field.selected_text().map(|s| s.to_string()) {
                    self.clipboard_set(&t);
                }
            }
            Action::UrlPaste => {
                if let Some(t) = self.clipboard_get() {
                    self.ui_focus = UiFocus::Url;
                    self.url_field.insert(&single_line(&t), None);
                    self.on_url_text_changed(false);
                }
            }
            Action::UrlPasteAndGo => self.paste_and_go(),
            Action::UrlSelectAll => {
                self.ui_focus = UiFocus::Url;
                self.url_field.select_all();
            }
            Action::OpenBookmark(url, new_tab) => {
                if new_tab {
                    self.new_tab(Some(&url), true);
                } else {
                    self.navigate_tab(idx, &url, true);
                }
            }
            Action::RemoveBookmark(url) => {
                self.refresh_bookmarks();
                self.bookmarks.remove(&url);
                self.save_bookmarks();
                self.request_redraw();
            }
        }
    }

    /// Navigate to the clipboard contents (URL or search).
    pub(crate) fn paste_and_go(&mut self) {
        let Some(t) = self.clipboard_get() else { return };
        let target = self.resolve_input(&single_line(&t));
        self.ui_focus = UiFocus::Page;
        self.close_popups();
        let idx = self.active;
        self.navigate_tab(idx, &target, true);
    }

    // ------------------------------------------------------------- keyboard

    /// The key event in the content thread's form.
    fn key_input(&mut self, event: &KeyEvent) -> KeyInput {
        let m = self.modifiers;
        let ctrl = m.control_key() || m.super_key();
        let key = key_name(&event.logical_key);
        // A paste reads the clipboard here (it belongs to the UI thread).
        let paste = ctrl && event.state == ElementState::Pressed && key.eq_ignore_ascii_case("v");
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        let paste = paste && !self.tab().is_some_and(|tab| tab.embeds.captures_keyboard());
        let clipboard = if paste { self.clipboard_get() } else { None };
        KeyInput {
            key,
            code: format!("{:?}", event.physical_key).trim_start_matches("Code(").trim_end_matches(')').to_string(),
            text: event.text.as_ref().map(|t| t.to_string()),
            mods: self.pointer_modifiers(),
            repeat: event.repeat,
            pressed: event.state == ElementState::Pressed,
            clipboard,
        }
    }

    /// On macOS Option goes by words where text is written, not through the history.
    fn alt_moves_the_caret(&self) -> bool {
        if !cfg!(target_os = "macos") || self.ui_focus != UiFocus::Page { return false; }
        let Some(tab) = self.tab() else { return false };
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if tab.embeds.captures_keyboard() { return true; }
        tab.state.editing || tab.state.focused
    }

    /// Scroll keys handled on the UI thread when the page cannot react
    /// to them (no key listeners, nothing focused): instant even while
    /// the page is busy, and animated.
    fn ui_scroll_key(&mut self, event: &KeyEvent) -> bool {
        let Some(tab) = self.tab() else { return false };
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if tab.embeds.captures_keyboard() { return false; }
        let st = tab.state;
        let m = self.modifiers;
        if st.editing || st.key_listeners || st.focused || st.inner_scroll_target || m.alt_key() || m.super_key() {
            return false;
        }
        let ctrl = m.control_key();
        let vp = self.css_viewport();
        let page_step = (vp.height * 0.875).max(LINE_SCROLL);
        let shift = m.shift_key();
        match &event.logical_key {
            Key::Named(NamedKey::ArrowDown) if !ctrl => self.scroll_by_smooth(0.0, LINE_SCROLL),
            Key::Named(NamedKey::ArrowUp) if !ctrl => self.scroll_by_smooth(0.0, -LINE_SCROLL),
            Key::Named(NamedKey::ArrowLeft) if !ctrl => self.scroll_by_smooth(-LINE_SCROLL, 0.0),
            Key::Named(NamedKey::ArrowRight) if !ctrl => self.scroll_by_smooth(LINE_SCROLL, 0.0),
            Key::Named(NamedKey::PageDown) if !ctrl => self.scroll_by_smooth(0.0, page_step),
            Key::Named(NamedKey::PageUp) if !ctrl => self.scroll_by_smooth(0.0, -page_step),
            Key::Named(NamedKey::Space) if !ctrl => self.scroll_by_smooth(0.0, if shift { -page_step } else { page_step }),
            Key::Named(NamedKey::Home) => self.scroll_to_smooth(0.0, 0.0),
            Key::Named(NamedKey::End) => self.scroll_to_smooth(0.0, f32::MAX),
            _ => return false,
        }
        true
    }

    pub(crate) fn handle_key(&mut self, event: &KeyEvent, event_loop: &ActiveEventLoop) {
        if self.network_prompt.is_some() {
            if event.state == ElementState::Pressed && !event.repeat {
                let key = match &event.logical_key { Key::Named(key) => Some(*key), _ => None };
                self.network_key(key, self.modifiers.shift_key());
            }
            return;
        }
        let page_focus = self.ui_focus == UiFocus::Page && self.menu.is_none() && self.context_menu.is_none() && self.dropdown.is_none();
        if event.state != ElementState::Pressed {
            if page_focus {
                let k = self.key_input(event);
                self.send_active(ToContent::Key(k));
            }
            return;
        }
        if page_focus { self.page_key = Some(Instant::now()); }
        let ctrl = self.modifiers.control_key() || self.modifiers.super_key();
        let alt = self.modifiers.alt_key();
        let shift = self.modifiers.shift_key();
        let idx = self.active;

        if matches!(event.logical_key, Key::Named(NamedKey::Escape)) && self.escape_leaves_fullscreen(event.repeat) {
            return;
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.embedded_select_key(match &event.logical_key { Key::Named(key) => Some(*key), _ => None }) {
            return;
        }
        // Popups: Esc closes; arrows navigate menus.
        if self.menu.is_some() || self.context_menu.is_some() || self.dropdown.is_some() {
            match &event.logical_key {
                Key::Named(NamedKey::Escape) | Key::Named(NamedKey::BrowserBack) => {
                    self.menu = None;
                    self.context_menu = None;
                    self.dropdown = None;
                    self.request_redraw();
                }
                Key::Named(NamedKey::ArrowDown) | Key::Named(NamedKey::ArrowUp) => {
                    let down = matches!(event.logical_key, Key::Named(NamedKey::ArrowDown));
                    if let Some(menu) = self.dropdown.as_mut().or(self.menu.as_mut()).or(self.context_menu.as_mut()) {
                        menu.step(down);
                    }
                    self.request_redraw();
                }
                Key::Named(NamedKey::Enter) | Key::Named(NamedKey::Space) => {
                    let action = self
                        .dropdown
                        .as_ref()
                        .or(self.menu.as_ref())
                        .or(self.context_menu.as_ref())
                        .and_then(|m| m.hover.and_then(|h| m.items.get(h)).filter(|i| i.enabled).map(|i| i.action.clone()));
                    self.menu = None;
                    self.context_menu = None;
                    self.dropdown = None;
                    if let Some(a) = action {
                        self.perform(a, event_loop);
                    }
                    self.request_redraw();
                }
                _ => {}
            }
            return;
        }

        // Browser shortcuts (handled here, never by the page).
        if ctrl {
            if let Key::Character(c) = &event.logical_key {
                match c.to_lowercase().as_str() {
                    "q" => return self.shutdown(event_loop),
                    "w" if shift => return self.shutdown(event_loop),
                    "w" => return self.close_tab(idx, event_loop),
                    "x" if shift => {
                        let url = self.tab().and_then(|t| t.current_url.as_ref()).map(|u| u.to_string()).unwrap_or_default();
                        return self.open_in_default_browser(&url);
                    }
                    "t" if shift => return self.reopen_closed_tab(),
                    "t" => {
                        self.new_tab(None, false);
                        return;
                    }
                    "n" => return self.open_window(None, shift, None),
                    "l" if self.ui_focus != UiFocus::Console => return self.focus_url_field(),
                    "k" | "e" if !shift => {
                        // Focus the address bar for a search.
                        self.focus_url_field();
                        self.url_field.set_text("? ");
                        self.url_inline = None;
                        self.url_edited = true;
                        return;
                    }
                    "r" => return self.reload(shift),
                    "f" => return self.open_find(),
                    "g" => return self.find_step(if shift { -1 } else { 1 }),
                    "d" => return self.toggle_bookmark(),
                    "p" => return self.print_pdf(),
                    "s" => return self.print_pdf(),
                    "h" => return self.navigate_tab(idx, "about:history", true),
                    "," => return self.navigate_tab(idx, "about:settings", true),
                    "b" if shift => return self.toggle_bookmarks_bar(),
                    "j" if shift => return self.show_panel(Panel::Console),
                    "i" if shift => return self.toggle_devtools(),
                    "c" if shift => return self.show_panel(Panel::Elements),
                    "e" if shift => return self.show_panel(Panel::Network),
                    "j" => return self.navigate_tab(idx, "about:downloads", true),
                    "o" if shift => return self.navigate_tab(idx, "about:bookmarks", true),
                    "v" if shift && self.ui_focus == UiFocus::Url => return self.paste_and_go(),
                    "u" if shift => {
                        self.show_stats = !self.show_stats;
                        self.request_redraw();
                        return;
                    }
                    "+" | "=" => return self.set_zoom(self.tab().map(|t| t.zoom).unwrap_or(1.0) + 0.1),
                    "-" | "_" => return self.set_zoom(self.tab().map(|t| t.zoom).unwrap_or(1.0) - 0.1),
                    "0" => return self.set_zoom(self.settings.default_zoom),
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" if !shift => {
                        let n: usize = c.parse().unwrap_or(1);
                        let target = if n == 9 { self.tabs.len().saturating_sub(1) } else { n - 1 };
                        if target < self.tabs.len() {
                            self.activate_tab(target);
                        }
                        return;
                    }
                    _ => {}
                }
            }
            match &event.logical_key {
                Key::Named(NamedKey::Tab) => {
                    if !self.tabs.is_empty() {
                        let n = self.tabs.len();
                        let next = if shift { (idx + n - 1) % n } else { (idx + 1) % n };
                        self.activate_tab(next);
                    }
                    return;
                }
                Key::Named(NamedKey::PageDown) | Key::Named(NamedKey::PageUp) => {
                    let n = self.tabs.len();
                    let down = matches!(event.logical_key, Key::Named(NamedKey::PageDown));
                    if shift {
                        // Move the tab.
                        let to = if down { (idx + 1).min(n - 1) } else { idx.saturating_sub(1) };
                        self.move_tab(idx, to);
                    } else if n > 0 {
                        self.activate_tab(if down { (idx + 1) % n } else { (idx + n - 1) % n });
                    }
                    return;
                }
                Key::Named(NamedKey::F4) => return self.close_tab(idx, event_loop),
                _ => {}
            }
        }
        match &event.logical_key {
            Key::Named(NamedKey::F5) => return self.reload(ctrl || shift),
            Key::Named(NamedKey::F6) => return self.focus_url_field(),
            Key::Named(NamedKey::F9) => return self.open_reader(self.active),
            Key::Named(NamedKey::F11) => return self.toggle_fullscreen(),
            Key::Named(NamedKey::F12) => return self.toggle_devtools(),
            Key::Named(NamedKey::F3) => {
                if self.tab().map(|t| t.find.open).unwrap_or(false) {
                    self.find_step(if shift { -1 } else { 1 });
                } else {
                    self.open_find();
                }
                return;
            }
            Key::Named(NamedKey::ArrowLeft) if alt && !self.alt_moves_the_caret() => return self.go_history(-1),
            Key::Named(NamedKey::ArrowRight) if alt && !self.alt_moves_the_caret() => return self.go_history(1),
            Key::Named(NamedKey::Home) if alt => {
                let home = self.settings.homepage.clone();
                return self.navigate_tab(idx, &home, true);
            }
            // A held Back key repeats: one press leaves one step (fullscreen,
            // popup or history entry), never two.
            Key::Named(NamedKey::BrowserBack) => {
                if event.repeat {
                    return;
                }
                return self.back_action();
            }
            Key::Named(NamedKey::BrowserForward) => return self.go_history(1),
            Key::Named(NamedKey::BrowserRefresh) => return self.reload(false),
            Key::Character(c) if alt && c.to_lowercase() == "d" => return self.focus_url_field(),
            _ => {}
        }

        match self.ui_focus {
            UiFocus::Url => self.handle_url_key(event, ctrl, shift),
            UiFocus::Find => self.handle_find_key(event, ctrl, shift),
            UiFocus::Console => self.handle_console_key(event, ctrl, shift),
            UiFocus::Prompt => self.handle_prompt_key(event, ctrl, shift),
            UiFocus::SignIn => self.handle_sign_in_key(event, ctrl, shift),
            UiFocus::Page => {
                if matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
                    self.status = None;
                    if self.tab().map(|t| t.is_loading()).unwrap_or(false) {
                        self.stop_loading();
                        return;
                    }
                    if self.devtools_open && self.panel != Panel::Console {
                        self.send_active(ToContent::InspectNode(None));
                    }
                }
                if matches!(event.logical_key, Key::Named(NamedKey::ArrowDown) | Key::Named(NamedKey::ArrowUp)) && self.elements_key(matches!(event.logical_key, Key::Named(NamedKey::ArrowDown))) {
                    return;
                }
                if self.ui_scroll_key(event) {
                    return;
                }
                self.scroll_anim = None;
                let k = self.key_input(event);
                self.send_active(ToContent::Key(k));
            }
        }
    }

    /// IME / text commit events.
    pub(crate) fn handle_text_input(&mut self, text: &str) {
        if self.network_prompt.is_some() { return; }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.dropdown.as_ref().and_then(Menu::embedded_select).is_some() { return; }
        match self.ui_focus {
            UiFocus::Url => {
                self.url_field.insert(text, None);
                self.on_url_text_changed(true);
            }
            UiFocus::Find => {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.find.field.insert(text, None);
                }
                self.refresh_find();
            }
            UiFocus::Console => {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.console_selected = None;
                    tab.console_input.insert(text, None);
                }
                self.request_redraw();
            }
            UiFocus::Prompt => {
                if let Some(p) = self.save_prompt.as_mut() {
                    p.field.insert(text, None);
                }
            }
            UiFocus::SignIn if self.keys_held => {}
            UiFocus::SignIn => {
                let text: String = text.chars().filter(|c| !c.is_control()).collect();
                if let Some(d) = self.sign_in_dialog() {
                    d.field().insert(&text, None);
                }
            }
            UiFocus::Page => {
                self.page_key = Some(Instant::now());
                self.send_active(ToContent::Text(text.to_string()));
            }
        }
        self.request_redraw();
    }

    /// The typed text changed: refresh suggestions and (when `typed`, i.e.
    /// characters were added at the end) complete inline.
    pub(super) fn on_url_text_changed(&mut self, typed: bool) {
        self.url_edited = true;
        let q = self.url_field.text.clone();
        self.suggestions = omnibox::suggest(&q, &self.history, &self.bookmarks, self.settings.search_engine, 8);
        self.suggestion_sel = None;
        self.url_inline = None;
        if typed && self.url_field.caret == self.url_field.text.len() && self.url_field.selection().is_none() {
            if let Some(rest) = omnibox::inline_completion(&q, &self.suggestions) {
                let start = self.url_field.text.len();
                self.url_field.text.push_str(&rest);
                self.url_field.anchor = Some(start);
                self.url_field.caret = self.url_field.text.len();
                self.url_inline = Some(start);
                // Enter goes where the completed text points.
                if let Some(first) = self.suggestions.first_mut() {
                    if first.kind != omnibox::SuggestionKind::Bookmark && first.kind != omnibox::SuggestionKind::History {
                        first.kind = omnibox::SuggestionKind::Url;
                        first.url = self.url_field.text.clone();
                        first.title.clear();
                    }
                }
            }
        }
        self.request_redraw();
    }

    /// Accept the inline completion only while it is still selected exactly;
    /// otherwise submit what was typed.
    pub(super) fn accept_url_completion(&mut self) {
        if self.suggestion_sel.is_some() { return; }
        let t = omnibox::enter_text(&self.url_field.text, self.url_field.selection(), self.url_inline);
        if t.len() != self.url_field.text.len() {
            self.url_field.set_text(&t);
        } else if self.url_inline.is_some() {
            self.url_field.clear_selection();
        }
        self.url_inline = None;
    }

    fn handle_url_key(&mut self, event: &KeyEvent, ctrl: bool, shift: bool) {
        match &event.logical_key {
            Key::Named(NamedKey::Enter) => {
                // Ctrl+Enter: www.<text>.com
                if ctrl && !self.url_field.text.contains(['.', ':', '/', ' ']) && !self.url_field.text.is_empty() {
                    let t = format!("www.{}.com", self.url_field.text.trim());
                    self.url_field.set_text(&t);
                    self.url_inline = None;
                    self.suggestion_sel = None;
                } else if self.suggestion_sel.is_none() {
                    self.accept_url_completion();
                }
                return self.submit_url_field();
            }
            Key::Named(NamedKey::Escape) => {
                // First Esc closes the suggestions, the second restores the URL.
                if !self.suggestions.is_empty() {
                    self.suggestions.clear();
                    self.suggestion_sel = None;
                } else if self.url_edited {
                    self.url_edited = false;
                    self.sync_url_field();
                    self.url_field.select_all();
                } else {
                    self.ui_focus = UiFocus::Page;
                    self.close_popups();
                    self.sync_url_field();
                }
            }
            Key::Named(NamedKey::ArrowDown) if !self.suggestions.is_empty() => {
                let n = self.suggestions.len();
                self.suggestion_sel = Some(self.suggestion_sel.map(|i| (i + 1) % n).unwrap_or(0));
                self.preview_suggestion();
            }
            Key::Named(NamedKey::ArrowUp) if !self.suggestions.is_empty() => {
                let n = self.suggestions.len();
                self.suggestion_sel = Some(self.suggestion_sel.map(|i| (i + n - 1) % n).unwrap_or(n - 1));
                self.preview_suggestion();
            }
            Key::Named(NamedKey::Delete) if shift && self.suggestion_sel.is_some() => {
                // Shift+Delete removes a history suggestion.
                if let Some(s) = self.suggestion_sel.and_then(|i| self.suggestions.get(i)).filter(|s| s.kind == omnibox::SuggestionKind::History).cloned() {
                    self.history.remove_url(&s.url, &self.profile.history_path());
                    self.suggestions.retain(|x| x.url != s.url);
                    self.suggestion_sel = None;
                }
            }
            Key::Named(NamedKey::Backspace) => {
                // With an inline completion selected, Backspace removes just it.
                self.url_field.backspace(ctrl);
                self.on_url_text_changed(false);
            }
            Key::Named(NamedKey::Delete) => {
                self.url_field.delete(ctrl);
                self.on_url_text_changed(false);
            }
            Key::Named(NamedKey::ArrowLeft) => self.url_field.move_left(shift, ctrl),
            Key::Named(NamedKey::ArrowRight) => self.url_field.move_right(shift, ctrl),
            Key::Named(NamedKey::Home) => self.url_field.home(shift),
            Key::Named(NamedKey::End) => self.url_field.end(shift),
            Key::Named(NamedKey::Tab) => {
                // Tab accepts the inline completion.
                if self.url_field.selection().map(|(_, e)| e) == Some(self.url_field.text.len()) {
                    self.url_field.clear_selection();
                    self.on_url_text_changed(false);
                }
            }
            Key::Named(NamedKey::Space) => {
                self.url_field.insert(" ", None);
                self.on_url_text_changed(true);
            }
            Key::Character(c) if ctrl => match c.to_lowercase().as_str() {
                "a" => self.url_field.select_all(),
                "c" => {
                    if let Some(t) = self.url_field.selected_text().map(|s| s.to_string()).or_else(|| Some(self.url_field.text.clone())) {
                        self.clipboard_set(&t);
                    }
                }
                "x" => {
                    if let Some(t) = self.url_field.selected_text().map(|s| s.to_string()) {
                        self.clipboard_set(&t);
                        self.url_field.delete_selection();
                        self.on_url_text_changed(false);
                    }
                }
                "v" => {
                    if let Some(t) = self.clipboard_get() {
                        self.url_field.insert(&single_line(&t), None);
                        self.on_url_text_changed(false);
                    }
                }
                _ => {}
            },
            _ => {
                if let Some(text) = event.text.as_ref() {
                    if !ctrl && !text.chars().any(|c| c.is_control()) {
                        self.url_field.insert(text, None);
                        self.on_url_text_changed(true);
                    }
                }
            }
        }
        self.request_redraw();
    }

    /// Show the highlighted suggestion's URL in the field.
    fn preview_suggestion(&mut self) {
        if let Some(s) = self.suggestion_sel.and_then(|i| self.suggestions.get(i)) {
            let text = if s.kind == omnibox::SuggestionKind::Search { s.title.split(" — ").next().unwrap_or("").to_string() } else { s.url.clone() };
            self.url_field.set_text(&text);
        }
    }

    fn handle_find_key(&mut self, event: &KeyEvent, ctrl: bool, shift: bool) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let mut changed = false;
        match &event.logical_key {
            Key::Named(NamedKey::Enter) => {
                self.find_step(if shift { -1 } else { 1 });
                return;
            }
            Key::Named(NamedKey::Escape) => return self.close_find(),
            Key::Named(NamedKey::Backspace) => {
                tab.find.field.backspace(ctrl);
                changed = true;
            }
            Key::Named(NamedKey::Delete) => {
                tab.find.field.delete(ctrl);
                changed = true;
            }
            Key::Named(NamedKey::ArrowLeft) => tab.find.field.move_left(shift, ctrl),
            Key::Named(NamedKey::ArrowRight) => tab.find.field.move_right(shift, ctrl),
            Key::Named(NamedKey::Home) => tab.find.field.home(shift),
            Key::Named(NamedKey::End) => tab.find.field.end(shift),
            Key::Named(NamedKey::Space) => {
                tab.find.field.insert(" ", None);
                changed = true;
            }
            Key::Character(c) if ctrl => match c.to_lowercase().as_str() {
                "a" => tab.find.field.select_all(),
                "v" => {
                    if let Some(t) = self.clipboard_get() {
                        if let Some(tab) = self.tabs.get_mut(self.active) {
                            tab.find.field.insert(&single_line(&t), None);
                        }
                        changed = true;
                    }
                }
                _ => {}
            },
            _ => {
                if let Some(text) = event.text.as_ref() {
                    if !ctrl && !text.chars().any(|c| c.is_control()) {
                        tab.find.field.insert(text, None);
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.refresh_find();
        }
        self.request_redraw();
    }

    fn handle_prompt_key(&mut self, event: &KeyEvent, ctrl: bool, shift: bool) {
        match &event.logical_key {
            Key::Named(NamedKey::Enter) => return self.answer_save_prompt(true),
            Key::Named(NamedKey::Escape) => return self.answer_save_prompt(false),
            _ => {}
        }
        let clip = if ctrl && matches!(&event.logical_key, Key::Character(c) if c.to_lowercase() == "v") { self.clipboard_get() } else { None };
        let Some(p) = self.save_prompt.as_mut() else { return };
        edit_key(&mut p.field, event, ctrl, shift, clip.map(|text| single_line(&text)));
        self.request_redraw();
    }

    fn handle_sign_in_key(&mut self, event: &KeyEvent, ctrl: bool, shift: bool) {
        if self.keys_held { return; }
        match &event.logical_key {
            Key::Named(NamedKey::Enter) if event.repeat => return,
            Key::Named(NamedKey::Enter) => return self.sign_in_enter(),
            Key::Named(NamedKey::Escape) => return self.answer_sign_in(false),
            Key::Named(NamedKey::Tab | NamedKey::ArrowUp | NamedKey::ArrowDown) => return self.sign_in_switch(None),
            _ => {}
        }
        let clip = if ctrl && matches!(&event.logical_key, Key::Character(c) if c.to_lowercase() == "v") { self.clipboard_get() } else { None };
        if let Some(d) = self.sign_in_dialog() {
            // (The spaces of a password count.)
            edit_key(d.field(), event, ctrl, shift, clip.map(|text| text.chars().filter(|c| !c.is_control()).collect()));
        }
        self.request_redraw();
    }

    // ----------------------------------------------------------------- find

    pub(crate) fn open_find(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let was_open = tab.find.open;
        tab.find.open = true;
        tab.find.field.select_all();
        self.ui_focus = UiFocus::Find;
        // Reopening searches again for the remembered text.
        if !was_open && !tab.find.field.text.is_empty() {
            self.refresh_find();
        }
        let i = self.active;
        self.sync_view(i);
        self.request_redraw();
    }

    pub(crate) fn close_find(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.find.open = false;
            tab.find.count = 0;
            tab.send(ToContent::FindClose);
        }
        self.ui_focus = self.page_focus();
        let i = self.active;
        self.sync_view(i);
        self.request_redraw();
    }

    /// Search the page for the find field's text (on the content thread).
    pub(crate) fn refresh_find(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let query = tab.find.field.text.clone();
        if query.is_empty() {
            tab.find.count = 0;
            tab.send(ToContent::FindClose);
        } else {
            tab.send(ToContent::Find(query));
        }
        self.request_redraw();
    }

    pub(crate) fn find_step(&mut self, delta: isize) {
        if !self.tab().map(|t| t.find.open).unwrap_or(false) {
            return self.open_find();
        }
        self.send_active(ToContent::FindStep(delta));
    }
}

/// One key in a field of the browser's own prompts. `clip`: the clipboard, for a paste.
fn edit_key(f: &mut TextBuffer, event: &KeyEvent, ctrl: bool, shift: bool, clip: Option<String>) {
    match &event.logical_key {
        Key::Named(NamedKey::Backspace) => f.backspace(ctrl),
        Key::Named(NamedKey::Delete) => f.delete(ctrl),
        Key::Named(NamedKey::ArrowLeft) => f.move_left(shift, ctrl),
        Key::Named(NamedKey::ArrowRight) => f.move_right(shift, ctrl),
        Key::Named(NamedKey::Home) => f.home(shift),
        Key::Named(NamedKey::End) => f.end(shift),
        Key::Named(NamedKey::Space) => f.insert(" ", None),
        Key::Character(c) if ctrl => match c.to_lowercase().as_str() {
            "a" => f.select_all(),
            "v" => {
                if let Some(t) = clip {
                    f.insert(&t, None);
                }
            }
            _ => {}
        },
        _ => {
            if let Some(text) = event.text.as_ref() {
                if !ctrl && !text.chars().any(|c| c.is_control()) {
                    f.insert(text, None);
                }
            }
        }
    }
}

/// Clipboard text for a one-line field.
fn single_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// DOM `KeyboardEvent.key` value for a winit key.
fn key_name(key: &Key) -> String {
    match key {
        Key::Character(c) => c.to_string(),
        Key::Named(n) => match n {
            NamedKey::Space => " ".into(),
            NamedKey::ArrowDown => "ArrowDown".into(),
            NamedKey::ArrowUp => "ArrowUp".into(),
            NamedKey::ArrowLeft => "ArrowLeft".into(),
            NamedKey::ArrowRight => "ArrowRight".into(),
            other => format!("{other:?}"),
        },
        _ => "Unidentified".into(),
    }
}

#[cfg(test)]
mod scrollbar_tests {
    use super::*;
    use std::sync::Arc;
    use rabbithole_engine::gfx::Color;
    use super::super::content::{Frame, Pixels};
    use super::super::snapshots::{headless_app, lock};
    use super::super::tab::Tab;

    fn app(tag: &str, zoom: f32) -> App {
        let mut app = headless_app(tag);
        app.canvas.resize(1000, 800);
        app.settings.show_bookmarks_bar = false;
        app.settings.smooth_scrolling = true;
        for id in [1, 2] {
            let mut tab = Tab::new(id);
            tab.zoom = zoom;
            tab.frame = Some(Frame {
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                remote_revision: 0,
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                mattes: Default::default(),
                backdrop: Default::default(),
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                unders: Default::default(),
                seq: 1, canvas: Arc::new(Pixels::default()), tiles: None, origin: (0.0, 0.0),
                scale: zoom, scroll: (0.0, 0.0), content: (3000.0, 5000.0), min_scroll_x: 0.0,
                #[cfg(target_os = "android")]
                hold_scroll: false,
                #[cfg(target_os = "android")]
                remote_revision: 0,
                background: Color::WHITE, layers: Vec::new(), video: Vec::new(), raster_timing: None, scroll_containers: Arc::new(Vec::new()), touch_areas: Default::default(), blocked_buttons: Arc::new(Vec::new()),
            });
            app.tabs.push(tab);
        }
        app.sync_view(0);
        app
    }

    fn overlay_app(tag: &str) -> App {
        let mut app = app(tag, 1.0);
        app.settings.performance_overlay = true;
        app.perf_snapshot = Some(Default::default());
        app
    }

    #[test]
    fn wheel_routing_keeps_pixel_steps_immediate_and_accumulates_notches_after_dispatch() {
        use super::super::content::FromContent;
        use winit::dpi::PhysicalPosition;
        use winit::event::MouseScrollDelta;

        let _guard = lock();
        let mut a = app("wheel-chain", 1.0);
        let frame = a.tabs[0].frame.take();
        a.next_tab_id = 3; // The fixture above already assigned ids 1 and 2.
        let idx = a.new_tab(Some("data:text/html,x"), false);
        a.active = idx;
        a.tabs[idx].frame = frame;
        let id = a.tabs[idx].id;
        let epoch = a.tabs[idx].content.as_ref().unwrap().epoch;
        let area = a.chrome().page_area();
        a.cursor = PhysicalPosition::new((area.x + 70.) as f64, (area.y + 70.) as f64);
        a.tabs[idx].state.wheel_blocking = true;
        for i in 1..=12 {
            a.handle_wheel(MouseScrollDelta::PixelDelta(PhysicalPosition::new(0., -12.5)));
            assert_eq!(a.tabs[idx].scroll.1, (i - 1) as f32 * 12.5, "listener can still cancel");
            a.on_content(None, id, epoch, FromContent::ScrollBy { dx: 0., dy: 12.5, precise: true });
            assert_eq!(a.tabs[idx].scroll.1, i as f32 * 12.5);
            assert!(a.scroll_anim.is_none());
        }
        for i in 1..=4 {
            a.handle_wheel(MouseScrollDelta::LineDelta(0., -1.));
            a.on_content(None, id, epoch, FromContent::ScrollBy { dx: 0., dy: LINE_SCROLL, precise: false });
            assert_eq!(a.scroll_target().1, 150. + i as f32 * LINE_SCROLL);
        }
    }

    #[test]
    fn wheel_routing_respects_the_viewport_lock_and_the_requested_axis() {
        use winit::dpi::PhysicalPosition;
        use winit::event::MouseScrollDelta;

        let _guard = lock();
        let mut a = app("wheel-axis", 1.0);
        let area = a.chrome().page_area();
        a.cursor = PhysicalPosition::new((area.x + 70.) as f64, (area.y + 70.) as f64);
        let idx = a.active;
        a.tabs[idx].frame.as_mut().unwrap().scroll_containers = Arc::new(vec![(Rect::new(0., 0., 500., 500.), false, true, false)]);
        let step = |x, y| MouseScrollDelta::PixelDelta(PhysicalPosition::new(x, y));
        a.handle_wheel(step(0., -80.));
        assert_eq!(a.tabs[idx].scroll, (0., 80.));
        a.handle_wheel(step(-50., 0.));
        assert_eq!(a.tabs[idx].scroll, (0., 80.), "the horizontal rail receives this wheel");
        a.tabs[idx].state.scroll_lock_y = true;
        a.handle_wheel(step(0., -80.));
        assert_eq!(a.tabs[idx].scroll, (0., 80.), "modal viewport lock");
    }

    #[test]
    fn performance_overlay_lets_scrolling_through_and_sits_below_the_banner() {
        let _guard = lock();
        let mut plain = app("overlay-input-off", 1.0);
        let mut on = overlay_app("overlay-input-on");
        let area = on.chrome().page_area();
        let (rect, _, _) = on.perf_overlay_layout(area).expect("box laid out");
        assert!(rect.x >= area.x && rect.right() <= area.right() && rect.y >= area.y && rect.bottom() <= area.bottom(), "inside the page area");
        // The pointer is over the box: the wheel scrolls the page exactly as without the box.
        let (x, y) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
        for a in [&mut plain, &mut on] {
            a.cursor = winit::dpi::PhysicalPosition::new(x as f64, y as f64);
            a.handle_wheel(winit::event::MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -120.0)));
        }
        assert!(on.tabs[0].scroll.1 > 0.0);
        assert_eq!(on.tabs[0].scroll, plain.tabs[0].scroll, "the box takes no scrolling");
        // The scrollbar track under the box's row is still the page's.
        let track = |a: &App| a.page_scrollbar().map(|b| (b.track.x, b.track.y, b.track.w, b.track.h));
        assert_eq!(track(&on), track(&plain));
        // A crash banner has buttons: the box goes below it.
        on.crash_banner = Some("report".into());
        let bar = on.crash_bar().expect("banner").0;
        let (below, _, _) = on.perf_overlay_layout(area).unwrap();
        assert!(below.y >= bar.bottom(), "the banner's buttons stay visible");
    }

    fn move_to(app: &mut App, x: f32, y: f32) {
        app.cursor = winit::dpi::PhysicalPosition::new(x as f64, y as f64);
        app.handle_cursor_moved();
    }

    fn grab_thumb(app: &mut App) -> (PageScrollbar, f32) {
        let bar = app.page_scrollbar().unwrap();
        let grab = bar.thumb.h / 3.0;
        let (x, y) = (bar.thumb.x + bar.thumb.w / 2.0, bar.thumb.y + grab);
        app.cursor = winit::dpi::PhysicalPosition::new(x as f64, y as f64);
        assert!(app.press_page_scrollbar(MouseButton::Left, x, y));
        assert!(app.scrollbar_drag.is_some());
        assert!(app.mouse_down.is_none(), "the press cannot become page selection/click input");
        (bar, grab)
    }

    #[test]
    fn page_scrollbar_drag_maps_device_pixels_to_css_and_clamps_outside_page() {
        let _guard = lock();
        for zoom in [0.75, 1.0, 2.0] {
            let mut app = app("scrollbar-drag", zoom);
            app.set_scroll(37.0, 500.0);
            app.scroll_by_smooth(0.0, 100.0);
            assert!(app.scroll_anim.is_some());
            let (bar, grab) = grab_thumb(&mut app);
            assert!(app.scroll_anim.is_none(), "drag must cancel a pending smooth target");
            let quarter = bar.track.y + (bar.track.h - bar.thumb.h) / 4.0 + grab;
            move_to(&mut app, -150.0, quarter);
            assert!((app.tabs[0].scroll.1 - bar.max_scroll / 4.0).abs() < 0.01);
            assert_eq!(app.tabs[0].scroll.0, 37.0);
            assert!(app.scrollbar_drag.is_some(), "leaving the page must retain the grab");
            move_to(&mut app, 1400.0, -100.0);
            assert_eq!(app.tabs[0].scroll.1, 0.0);
            move_to(&mut app, -150.0, bar.track.bottom() + 300.0);
            assert_eq!(app.tabs[0].scroll.1, bar.max_scroll);
            // Another button's release must not end the primary-button drag.
            assert!(!app.release_page_scrollbar(MouseButton::Right));
            assert!(app.scrollbar_drag.is_some());
            assert!(app.release_page_scrollbar(MouseButton::Left));
            assert!(app.scrollbar_drag.is_none());
            move_to(&mut app, bar.thumb.x, bar.track.y);
            assert_eq!(app.tabs[0].scroll.1, bar.max_scroll, "release ends capture");
        }
    }

    #[test]
    fn page_scrollbar_track_pages_once_without_sending_a_page_press() {
        let _guard = lock();
        let mut app = app("scrollbar-track", 1.5);
        let viewport = app.css_viewport().height;
        let bar = app.page_scrollbar().unwrap();
        let x = bar.thumb.x + bar.thumb.w / 2.0;
        assert!(!app.press_page_scrollbar(MouseButton::Left, bar.track.x - 1.0, bar.track.y));
        assert!(app.press_page_scrollbar(MouseButton::Right, x, bar.track.y));
        assert!(app.scrollbar_drag.is_none());
        assert_eq!(app.tabs[0].scroll.1, 0.0);
        app.cursor = winit::dpi::PhysicalPosition::new(x as f64, (bar.track.bottom() - 1.0) as f64);
        assert!(app.press_page_scrollbar(MouseButton::Left, x, bar.track.bottom() - 1.0));
        assert_eq!(app.tabs[0].scroll.1, viewport);
        assert!(app.mouse_down.is_none());
        move_to(&mut app, x, bar.track.bottom() + 100.0);
        assert_eq!(app.tabs[0].scroll.1, viewport, "track press pages once, it is not a thumb drag");
        app.release_page_scrollbar(MouseButton::Left);
        assert!(app.press_page_scrollbar(MouseButton::Left, x, bar.track.y));
        assert_eq!(app.tabs[0].scroll.1, 0.0);
        app.release_page_scrollbar(MouseButton::Left);
        app.set_scroll(0.0, bar.max_scroll - 10.0);
        let y = bar.track.bottom() - 0.01;
        assert!(!app.page_scrollbar().unwrap().thumb.contains(x, y), "fixture must hit the track below the thumb");
        assert!(app.press_page_scrollbar(MouseButton::Left, x, y));
        assert_eq!(app.tabs[0].scroll.1, bar.max_scroll, "last page is clamped");
    }

    #[test]
    fn page_scrollbar_capture_cancels_on_resize_tab_document_or_missing_overflow() {
        let _guard = lock();
        let mut app = app("scrollbar-cancel", 1.0);
        app.set_scroll(0.0, 500.0);
        grab_thumb(&mut app);
        // Opening Find resizes the CSS viewport through the same sync_view
        // path as a window resize, without constructing a native window.
        app.tabs[0].find.open = true;
        app.sync_view(0);
        assert!(app.scrollbar_drag.is_none(), "viewport resize invalidates the old thumb geometry");
        move_to(&mut app, 0.0, 0.0);
        assert_eq!(app.tabs[0].scroll.1, 500.0);
        grab_thumb(&mut app);
        app.activate_tab(1);
        assert!(app.scrollbar_drag.is_none());
        move_to(&mut app, 0.0, 2000.0);
        assert_eq!(app.tabs[1].scroll.1, 0.0, "a captured drag must not scroll the new tab");
        assert_eq!(app.tabs[0].scroll.1, 500.0);
        grab_thumb(&mut app);
        app.on_committed(1, super::super::about_url(), "replacement".into(), true, Default::default());
        assert!(app.scrollbar_drag.is_none(), "committing a document cancels capture");
        app.activate_tab(0);
        grab_thumb(&mut app);
        app.tabs[0].frame.as_mut().unwrap().content.1 = app.css_viewport().height;
        move_to(&mut app, 0.0, 2000.0);
        assert!(app.scrollbar_drag.is_none(), "content no longer overflows");
        assert!(app.page_scrollbar().is_none());
        assert!(!app.press_page_scrollbar(MouseButton::Left, 995.0, 200.0));
    }
}

/// The link part of the context menu: "Open link in default browser" first
/// and prominent (disabled unless the link is http/https), then the usual
/// link actions.
pub(crate) fn link_menu_items(l: &Url, android: bool) -> Vec<MenuItem> {
    let mut items = vec![
        MenuItem::new("Open link in default browser", Action::OpenLinkInDefaultBrowser(l.clone())).prominent().disabled(external::external_url(&l.to_string()).is_none()),
        MenuItem::new("Open link in new tab", Action::OpenInNewTab(l.clone())).sep(),
        MenuItem::new("Open link in new window", Action::OpenLinkInWindow(l.clone(), false)),
        MenuItem::new("Open link in private window", Action::OpenLinkInWindow(l.clone(), true)),
        MenuItem::new("Save link as…", Action::SaveUrl(l.clone())),
        MenuItem::new("Copy link address", Action::CopyLink(l.clone())),
    ];
    if android {
        // The activity opens private windows from the browser menu only.
        items.retain(|i| !matches!(i.action, Action::OpenLinkInWindow(..)));
        items.push(MenuItem::new("Share link…", Action::ShareLink(l.clone())));
    }
    items
}

/// Android has a single activity. Use the same slot near the top to
/// return to the parked window, even on a short screen.
fn android_window_items(items: &mut Vec<MenuItem>, private: bool) {
    items.retain(|i| i.action != Action::NewWindow && !(private && i.action == Action::Quit));
    if private {
        if let Some(item) = items.iter_mut().find(|i| i.action == Action::NewPrivateWindow) {
            *item = MenuItem::new("Close private window", Action::ClosePrivateWindow).prominent();
        }
    }
}

/// On a phone what is in the way is taken away without scrolling the menu: the
/// entry is with those that are about the page. (To take it back, or for
/// always, stays further down.)
fn overlays_near_the_top(items: &mut Vec<MenuItem>) {
    let Some(at) = items.iter().position(|i| i.action == Action::RemoveOverlays) else { return };
    let item = items.remove(at);
    let after = [Action::OpenWith, Action::ToggleBookmark].into_iter().find_map(|a| items.iter().position(|i| i.action == a));
    items.insert(after.map_or(at, |i| i + 1), item);
}

#[cfg(test)]
mod link_menu_tests {
    use super::*;

    #[test]
    fn android_can_enter_and_leave_a_single_private_window() {
        for private in [false, true] {
            let mut items = vec![
                MenuItem::new("New tab", Action::NewTab),
                MenuItem::new("New window", Action::NewWindow),
                MenuItem::new("New private window", Action::NewPrivateWindow),
                MenuItem::new("Quit", Action::Quit),
            ];
            android_window_items(&mut items, private);
            assert_eq!(items[0].action, Action::NewTab);
            assert!(items[1].enabled);
            if private {
                assert_eq!(items[1].action, Action::ClosePrivateWindow);
                assert!(items[1].prominent);
                assert_eq!(items.len(), 2);
            } else {
                assert_eq!(items[1].action, Action::NewPrivateWindow);
                assert_eq!(items[2].action, Action::Quit);
            }
        }
    }

    #[test]
    fn overlays_go_below_what_opens_the_page_elsewhere() {
        let item = |a: Action| MenuItem::new("", a);
        let mut items = vec![item(Action::ToggleBookmark), item(Action::SharePage), item(Action::OpenWith), item(Action::Downloads), item(Action::RemoveOverlays), item(Action::ShowOverlays), item(Action::ToggleSiteOverlays)];
        overlays_near_the_top(&mut items);
        let order: Vec<Action> = items.into_iter().map(|i| i.action).collect();
        assert_eq!(order, [Action::ToggleBookmark, Action::SharePage, Action::OpenWith, Action::RemoveOverlays, Action::Downloads, Action::ShowOverlays, Action::ToggleSiteOverlays]);
    }

    #[test]
    fn link_menu_order() {
        let l = Url::parse("https://example.test/a").unwrap();
        for android in [false, true] {
            let items = link_menu_items(&l, android);
            assert_eq!(items[0].label, "Open link in default browser");
            assert!(items[0].prominent && items[0].enabled);
            assert_eq!(items[0].action, Action::OpenLinkInDefaultBrowser(l.clone()));
            assert_eq!(items[1].label, "Open link in new tab");
            assert!(items[1].separator_before && !items[1].prominent);
            assert_eq!(items.iter().any(|i| i.label == "Share link…"), android);
            for window in ["Open link in new window", "Open link in private window"] {
                assert_eq!(items.iter().any(|i| i.label == window), !android, "{window}");
            }
            assert_eq!(items.iter().filter(|i| i.prominent).count(), 1);
        }
    }

    #[test]
    fn a_web_page_reaches_no_internal_action_or_local_file() {
        use crate::gui::content::FromContent;
        let _guard = crate::gui::snapshots::lock();
        let mut app = crate::gui::snapshots::headless_app("page-links");
        let idx = app.new_tab(Some("data:text/html,x"), false);
        app.active = idx;
        let u = |s: &str| Url::parse_absolute(s).unwrap();
        let clear = "rabbithole://history/clear";
        use rabbithole_engine::net::{Initiator, Request};
        let navigate_as = |client: Initiator, url: &str| FromContent::Navigate { request: Request::get(u(url)).from_client(client), push_history: true };
        let navigate = |url: &str| navigate_as(Initiator::Browser, url);
        let from = |app: &mut App, source: &str, msg: FromContent| {
            app.tabs[idx].current_url = Some(u(source));
            app.history.add("https://example.test/kept", "kept");
            app.tabs[idx].presses.grant();
            let (id, epoch, tabs) = (app.tabs[idx].id, app.tabs[idx].content.as_ref().unwrap().epoch, app.tabs.len());
            app.on_content(None, id, epoch, msg);
            let kept = app.about_html(&u("about:history"), None).contains("https://example.test/kept");
            (kept, app.tabs.len() - tabs)
        };
        for source in ["https://example.test/", "about:blank", "data:text/html,x"] {
            assert_eq!(from(&mut app, source, FromContent::OpenTab(Request::get(u(clear)))), (true, 0), "{source}");
            assert_eq!(from(&mut app, source, navigate(clear)), (true, 0), "{source}");
            assert_eq!(from(&mut app, source, FromContent::OpenTab(Request::get(u("file:///etc/hosts")))), (true, 0), "{source}");
            // The menu's window entries would start a process: refused before that.
            app.open_link_window(u(clear), false);
            app.open_link_window(u("file:///etc/hosts"), true);
            assert_eq!(app.status.as_ref().unwrap().0, "This link requires an explicit selection.");
        }
        assert_eq!(from(&mut app, "https://example.test/", FromContent::OpenTab(Request::get(u("about:blank")))).1, 1);
        // A data: document is the user's to open, or its own to load again.
        let (data, web) = (u("data:text/html,y"), Initiator::of(&u("https://example.test/")));
        assert_eq!(from(&mut app, "https://example.test/", FromContent::OpenTab(Request::get(data.clone()).from_client(web.clone()))).1, 0);
        for (page, client, may) in [("https://example.test/", web.clone(), false), ("data:text/html,x", Initiator::default(), false),
            ("data:text/html,y", Initiator::default(), true), ("about:history", Initiator::Browser, true)] {
            app.tabs[idx].current_url = Some(u(page));
            assert_eq!(app.page_may_open(idx, &data, &client, false), may, "{page}");
        }
        app.tabs[idx].current_url = Some(u("https://example.test/"));
        assert!(app.page_may_open(idx, &u("data:application/zip,x"), &web, false), "something to save");
        if !crate::gui::ipc::sites::active() {
            assert_eq!(from(&mut app, "about:history", navigate(clear)), (false, 0), "the browser's own page");
        }
        // The browser's page shown, but somebody else asking.
        assert_eq!(from(&mut app, "about:history", navigate_as(Initiator::default(), clear)), (true, 0));
        // An address a page left in the history is only an address.
        app.history.add("https://example.test/kept", "kept");
        app.tabs[idx].current_url = Some(u(clear));
        app.reload_tab(idx);
        app.new_tab(Some(clear), true);
        assert!(app.about_html(&u("about:history"), None).contains("https://example.test/kept"));
        app.start_download(u("file:///etc/hosts"));
        assert_eq!(app.status.as_ref().unwrap().0, "This download cannot be repeated.");
    }

    #[test]
    fn non_http_links_disable_the_default_browser_entry() {
        for bad in ["file:///etc/hosts", "javascript:void(0)", "mailto:a@example.test", "about:blank"] {
            let items = link_menu_items(&Url::parse(bad).unwrap(), false);
            assert_eq!(items[0].label, "Open link in default browser");
            assert!(!items[0].enabled, "{bad}");
        }
    }
}
