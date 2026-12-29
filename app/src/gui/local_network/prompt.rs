//! A browser-owned question for the visible tab. Only an explicit answer
//! to a live question can create or change a stored permission.

use super::{decisions::origin_url, AddressSpace, Decisions, LocalNetwork};
use crate::gui::chrome::{draw_centered, pal};
use crate::gui::content::{FromContent, Sink};
use crate::gui::App;
use rabbithole_engine::gfx::Rect;
use rabbithole_engine::net::local_network::{Permission, PermissionScope};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::keyboard::NamedKey;

const WAIT: Duration = Duration::from_secs(12);
const GUARD: Duration = Duration::from_millis(500);
const MAX_WAITERS: usize = 32;

#[derive(Clone, Debug)]
pub struct Question {
    token: u64,
    origin: String,
    space: AddressSpace,
    started: Instant,
    scope: PermissionScope,
    reply: Sender<bool>,
}

impl Question {
    fn live(&self) -> bool {
        self.started.elapsed() < WAIT && !self.scope.is_cancelled()
    }
}

/// Goes directly to the UI, never through the renderer's codec.
#[derive(Clone, Debug)]
pub enum Message {
    Ask(Question),
    Gone(u64),
}

struct Asker {
    tab: u64,
    epoch: u64,
    decisions: Arc<Decisions>,
    sink: Sink,
    private: bool,
}

impl Permission for Asker {
    fn decision(&self, origin: &str, space: AddressSpace) -> Option<bool> {
        self.decisions.get(origin, space).or_else(|| self.decisions.is_silent(origin).then_some(false))
    }

    /// From a private window nothing connects before the user says so.
    fn may_probe(&self) -> bool { !self.private }

    fn allows(&self, origin: &str, space: AddressSpace, may_prompt: bool, scope: &PermissionScope) -> bool {
        if space == AddressSpace::Public || origin_url(origin).is_none() || scope.is_cancelled() {
            return false;
        }
        if let Some(known) = self.decision(origin, space) { return known; }
        if !may_prompt { return false; }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = channel();
        let started = Instant::now();
        let question = Question { token, origin: origin.to_owned(), space, started, scope: scope.clone(), reply };
        let send = |m| (self.sink)(self.tab, self.epoch, FromContent::NetworkAccess(m));
        send(Message::Ask(question));
        loop {
            let left = WAIT.saturating_sub(started.elapsed());
            if left.is_zero() || scope.is_cancelled() {
                send(Message::Gone(token));
                return false;
            }
            match answer.recv_timeout(left.min(Duration::from_millis(100))) {
                Ok(allowed) => return allowed && !scope.is_cancelled(),
                Err(RecvTimeoutError::Disconnected) => return false,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

pub(in crate::gui) struct Prompt {
    tab: u64,
    epoch: u64,
    origin: String,
    space: AddressSpace,
    waiters: Vec<Question>,
    painted: Option<Instant>,
    selected: Option<usize>,
}

impl Prompt {
    fn settled(&self) -> bool {
        self.painted.is_some_and(|at| at.elapsed() >= GUARD)
    }
}

struct Layout {
    area: Rect,
    panel: Rect,
    title: Rect,
    origin: Rect,
    note: Rect,
    buttons: [Rect; 3],
    scale: f32,
}

fn layout(area: Rect, scale: f32, touch: bool) -> Layout {
    let s = scale.min(area.w / 316.0).min(area.h / 158.0).max(0.01);
    let w = area.w.min(464.0 * s);
    let x = area.x + (area.w - w) / 2.0;
    let h = if touch { 46.0 } else { 36.0 } * s;
    let panel = Rect::new(x, area.y, w, 109.0 * s + h);
    let row = |y: f32, height: f32| Rect::new(x + 14.0 * s, area.y + y * s, w - 28.0 * s, height * s);
    let title = row(10.0, 25.0);
    let origin = row(35.0, 23.0);
    let note = row(58.0, 24.0);
    let bw = (title.w - 16.0 * s) / 3.0;
    let buttons = std::array::from_fn(|i| Rect::new(title.x + i as f32 * (bw + 8.0 * s), area.y + 94.0 * s, bw, h));
    Layout { area, panel, title, origin, note, buttons, scale: s }
}

impl App {
    pub(in crate::gui) fn network_for_tab(&self, tab: u64, epoch: u64) -> LocalNetwork {
        LocalNetwork::new(Arc::new(Asker {
            tab, epoch, decisions: self.network_permissions.clone(), sink: self.sink.clone(), private: self.options.private,
        }))
    }

    fn network_owner(&self, tab: u64, epoch: u64) -> bool {
        !self.in_background && !self.hidden && self.tab().is_some_and(|t| {
            t.id == tab && t.content.as_ref().is_some_and(|h| h.epoch == epoch)
        })
    }

    pub(in crate::gui) fn on_network_access(&mut self, tab: u64, epoch: u64, message: Message) {
        let q = match message {
            Message::Ask(q) => q,
            Message::Gone(token) => {
                if let Some(p) = &mut self.network_prompt {
                    p.waiters.retain(|w| w.token != token && w.live());
                    if p.waiters.is_empty() { self.dismiss_network_prompt(); }
                }
                return;
            }
        };
        // Dropping the sender denies the request, without storing a refusal.
        if !self.network_owner(tab, epoch) || !q.live() || self.sign_in().is_some() || self.app_ask().is_some() || self.save_prompt.is_some() {
            return;
        }
        if let Some(answer) = self.network_permissions.get(&q.origin, q.space) {
            let _ = q.reply.send(answer);
            return;
        }
        // (It was on its way when the user put the one before off.)
        if q.scope.is_put_off(q.space) || self.network_permissions.is_silent(&q.origin) { return; }
        if let Some(p) = &mut self.network_prompt {
            if (p.tab, p.epoch, p.space) == (tab, epoch, q.space) && p.origin == q.origin && p.waiters.len() < MAX_WAITERS {
                p.waiters.push(q);
            }
            return;
        }
        if self.page_fullscreen { self.leave_page_fullscreen(); }
        self.close_popups();
        self.mouse_down = None;
        self.scrollbar_drag = None;
        #[cfg(target_os = "android")]
        self.cancel_touch();
        self.network_prompt = Some(Prompt {
            tab, epoch, origin: q.origin.clone(), space: q.space, waiters: vec![q], painted: None, selected: None,
        });
        self.request_redraw();
    }

    pub(in crate::gui) fn dismiss_network_prompt(&mut self) -> bool {
        let closed = self.network_prompt.take().is_some();
        if closed { self.request_redraw(); }
        closed
    }

    /// The user puts the question off: no to these requests, and the document
    /// does not ask it again. (One they never saw is only taken away.)
    pub(in crate::gui) fn put_off_network_prompt(&mut self) {
        if let Some(p) = self.network_prompt.as_ref().filter(|p| p.painted.is_some()) {
            let live: Vec<_> = p.waiters.iter().filter(|w| w.live()).collect();
            for waiter in &live { waiter.scope.put_off(p.space); }
            if !live.is_empty() { self.network_permissions.put_off(&p.origin, p.space); }
        }
        self.dismiss_network_prompt();
    }

    fn choose_network(&mut self, button: usize) {
        if button == 0 { return self.put_off_network_prompt(); }
        let Some(p) = &self.network_prompt else { return };
        if !p.settled() || button > 2 { return; }
        let Some(mut p) = self.network_prompt.take() else { return };
        self.request_redraw();
        p.waiters.retain(Question::live);
        if p.waiters.is_empty() || !self.network_owner(p.tab, p.epoch) { return; }
        let allow = button == 2;
        if self.network_permissions.remember(&p.origin, p.space, allow).is_err() {
            self.set_status("Could not save this permission. Connection blocked.");
            return;
        }
        for q in p.waiters {
            let _ = q.reply.send(allow && q.live());
        }
    }

    fn network_layout(&self) -> Layout {
        let chrome = self.chrome();
        layout(chrome.page_area(), chrome.s, chrome.mobile)
    }

    pub(in crate::gui) fn press_network_prompt(&mut self, x: f32, y: f32, left: bool) -> bool {
        if self.network_prompt.is_none() { return false; }
        let l = self.network_layout();
        if !l.area.contains(x, y) {
            self.dismiss_network_prompt();
            return false;
        }
        // A press meant for the page must not answer.
        if left && self.network_prompt.as_ref().is_some_and(Prompt::settled) {
            if let Some(i) = l.buttons.iter().position(|b| b.contains(x, y)) {
                self.choose_network(i);
            } else if !l.panel.contains(x, y) {
                self.put_off_network_prompt();
            }
        }
        true
    }

    /// The first Enter can never grant access while the user is typing.
    pub(in crate::gui) fn network_key(&mut self, key: Option<NamedKey>, shift: bool) {
        let Some(p) = &mut self.network_prompt else { return };
        match key {
            Some(NamedKey::Escape | NamedKey::BrowserBack) => self.put_off_network_prompt(),
            Some(NamedKey::Tab) => {
                p.selected = Some(p.selected.map_or(0, |i| (i + if shift { 2 } else { 1 }) % 3));
                self.request_redraw();
            }
            Some(NamedKey::Enter | NamedKey::Space) => {
                if let Some(i) = p.selected { self.choose_network(i); }
            }
            _ => {}
        }
    }

    pub(in crate::gui) fn draw_network_prompt(&mut self) {
        let Some(p) = &self.network_prompt else { return };
        if !self.network_owner(p.tab, p.epoch) || !p.waiters.iter().any(Question::live) {
            self.dismiss_network_prompt();
            return;
        }
        let l = self.network_layout();
        let s = l.scale;
        let theme = *pal();
        let title = if p.space == AddressSpace::Local { "Connect to your local network?" } else { "Connect to apps on this device?" };
        let note = if self.options.private { "Remember only in this private window." } else { "Allow and Block are saved for this site." };
        let fonts = self.engine.fonts.clone();
        let origin = crate::gui::auth::keep_end(&p.origin, |t| fonts.measure(self.ui_font_bold, 14.0 * s, t) <= l.origin.w);
        let canvas = &mut self.canvas;
        canvas.push_clip(l.area);
        canvas.fill_rect(l.area, theme.shadow.with_alpha(105));
        canvas.fill_rounded_rect(l.panel, 8.0 * s, theme.panel_bg);
        canvas.stroke_rect(l.panel, [1.0; 4], [theme.separator; 4], [0; 4], 8.0 * s);
        draw_centered(canvas, &fonts, self.ui_font_bold, 16.0 * s, title, l.title, theme.text);
        draw_centered(canvas, &fonts, self.ui_font_bold, 14.0 * s, &origin, l.origin, theme.text);
        draw_centered(canvas, &fonts, self.ui_font, 13.0 * s, note, l.note, theme.text_muted);
        for (i, label) in ["Not now", "Block", "Allow"].into_iter().enumerate() {
            let b = l.buttons[i];
            let focused = p.selected == Some(i);
            canvas.fill_rounded_rect(b, 5.0 * s, if focused { theme.accent } else { theme.field_bg });
            canvas.stroke_rect(b, [1.0; 4], [theme.field_border; 4], [0; 4], 5.0 * s);
            draw_centered(canvas, &fonts, self.ui_font_bold, 14.0 * s, label, b, if focused { theme.on_accent } else { theme.text });
        }
        canvas.pop_clip();
        if let Some(p) = &mut self.network_prompt {
            p.painted.get_or_insert_with(Instant::now);
        }
    }
}

#[cfg(test)]
mod tests;
