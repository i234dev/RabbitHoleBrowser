//! Painting the window: page, overlays, chrome and popups.

use std::num::NonZeroU32;
use std::time::Duration;

use rabbithole_engine::gfx::{Color, Rect};

use super::chrome::{self, baseline_in, draw_button, draw_centered, draw_field, draw_progress, draw_ring, draw_scrollbar, draw_spinner, ellipsize, pal, FieldView, ToolButton, UI_FONT};
use super::omnibox::{security_of, Security, SuggestionKind};
use super::scrollstats::{self, C as Stat};
use super::{App, UiFocus};

/// What the "not responding" bar says where there is no room for more.
pub(super) const HANG_SHORT: &str = "Not responding";

impl App {
    /// The bytes an on-screen keyboard is composing in the browser's own field
    /// `focus`.
    pub(super) fn composed_in(&self, focus: UiFocus) -> Option<(usize, usize)> {
        #[cfg(any(test, target_os = "android"))]
        return self.ime.composed.filter(|_| self.ui_focus == focus);
        #[cfg(not(any(test, target_os = "android")))]
        {
            let _ = focus;
            None
        }
    }

    /// Paint everything and present the frame. The page is the last frame
    /// from the tab's content thread, shifted to the current scroll.
    pub(crate) fn redraw(&mut self) {
        let size = self.window_size();
        let (w, h) = (size.width, size.height);
        // Android: the surface covers the whole window, the UI only its
        // content rect (below the status bar, above the keyboard).
        #[cfg(target_os = "android")]
        let (full, origin) = {
            let window = self.android_window();
            let (l, t, _, _) = window.rect;
            (window.full, (l as usize, t as usize))
        };
        #[cfg(not(target_os = "android"))]
        let full = size;
        let (Some(nw), Some(nh)) = (NonZeroU32::new(full.width), NonZeroU32::new(full.height)) else { return };
        if w == 0 || h == 0 || self.surface.is_none() || self.hidden {
            return;
        }
        // Android: the geometry is set once per surface and size (the call
        // can wait for the window's lock while a frame is being queued).
        #[cfg(target_os = "android")]
        let resize = self.surface_geometry != Some((nw, nh));
        // Desktop: softbuffer leaves the window to the GPU presenter while that is on.
        #[cfg(not(target_os = "android"))]
        let resize = !self.gpu_desktop.wanted();
                if resize {
            if self.surface.as_mut().map(|s| s.resize(nw, nh).is_err()).unwrap_or(true) {
                return;
            }
            #[cfg(target_os = "android")]
            { self.surface_geometry = Some((nw, nh)); }
        }
        self.drop_expired_toasts(std::time::Instant::now());
        if self.settings.performance_overlay && self.real_redraw.replace(false) {
            self.perf_frames.record(std::time::Instant::now());
        }
        use rabbithole_engine::script::perf::{self, Counter};
        // Android: the present thread copies the canvas into the window
        // buffer. Otherwise (or after it failed) the UI does it below.
        #[cfg(target_os = "android")]
        let threaded = (perf::fast_path() || super::gpu::enabled()) && super::android_present::threaded() && self.presenter.available() && !self.presenter.take_failed();
        #[cfg(target_os = "android")]
        if !self.presenter.begin(&mut self.canvas, threaded, redraw_soon) {
            return;
        }
        perf::add(Counter::Redraws, 1);
        rabbithole_engine::gfx::set_video_fast(perf::fast_path());
        let compose = perf::timer(Counter::ComposeNs);
        // Android with the GPU: the page is drawn from its tiles by the
        // present thread, the canvas holds only the chrome.
        #[cfg(target_os = "android")]
        let scene = if threaded { self.gpu_scene(w, h) } else { None };
        #[cfg(not(target_os = "android"))]
        let scene = if self.gpu_desktop.wanted() { self.gpu_scene(w, h) } else { None };
        let on_gpu = scene.is_some();
        let paint_t = std::time::Instant::now();
        let patches = scene.as_ref().map(|s| s.patches.clone());
        let line = self.line_due.replace(false);
        let line = !self.other_redraw.replace(false) && line && self.line_can_step(w, h);
        if !line { self.paint_no += 1; }
        // Android: a step of the loading line touches its rows only, if the
        // canvas holds the last paint (its buffers take turns).
        #[cfg(target_os = "android")]
        let step = if line && on_gpu && threaded && self.presenter.holds() == self.paint_no { self.step_line() } else { None };
        #[cfg(not(target_os = "android"))]
        let step: Option<std::ops::Range<usize>> = None;
        let mut picture = if step.is_some() { None } else { self.paint_scene(w, h, patches.as_deref()) };
        #[cfg(target_os = "android")]
        self.presenter.set_holds(self.paint_no, step);
        #[cfg(target_os = "android")]
        super::gpu::ui::counters::redraw(paint_t.elapsed().as_micros() as u64);
        drop(compose);
        #[cfg(target_os = "android")]
        if threaded {
            if let Some(window) = self.window.clone() {
                let bg = self.window_bg(on_gpu);
                let size = (full.width as usize, full.height as usize);
                self.presenter.set_scene(scene);
                // The worker may skip a frame, or the surface may disappear.
                // Keep protection until a complete normal post succeeds.
                self.presenter.on_normal_post(self.screen.returning(), super::private_window::Screen::notify_post);
                if self.presenter.finish(&window, &mut self.canvas, size, origin, bg, redraw_soon) {
                    if let Some((timing, path)) = picture { timing.composited(path); }
                    self.log_video_summary();
                    return;
                }
                self.presenter.set_scene(None);
            }
        }
        // Desktop: the GL surface of the window, when the GPU presenter is on.
        #[cfg(not(target_os = "android"))]
        if self.gpu_desktop.wanted() {
            if let Some(window) = self.window.clone() {
                let bg = self.window_bg(on_gpu);
                let size = (w as usize, h as usize);
                let key = [size.0, size.1, bg as usize].iter().fold(0xcbf2_9ce4_8422_2325u64, |acc, &v| (acc ^ v as u64).wrapping_mul(0x100_0000_01b3));
                let dirty = super::gpu::ui::window_damage(&mut self.present_damage, &self.canvas.data, size, key, scene.as_ref(), None);
                let input = super::gpu::desktop::FrameInput { canvas: &self.canvas.data, size, bg, dirty, scene: scene.as_ref() };
                let present = perf::timer(Counter::PresentNs);
                let shown = self.gpu_desktop.present(&window, &input);
                drop(present);
                if shown {
                    if let Some((timing, path)) = picture { timing.composited(path); }
                    self.log_video_summary();
                    return;
                }
                // What the window shows is unknown: the CPU present is whole.
                self.present_damage.reset();
                if !resize {
                    if self.surface.as_mut().map(|s| s.resize(nw, nh).is_err()).unwrap_or(true) {
                        return;
                    }
                }
            }
        }
        // Not queued: the page the GPU would have drawn is painted now.
        if on_gpu {
            picture = self.paint(w, h);
        }
        // Android: one pass from the canvas into the window buffer.
        #[cfg(target_os = "android")]
        if perf::fast_path() {
            if let Some(window) = self.window.clone() {
                let bg = self.window_bg(false);
                let t = perf::timer(Counter::PresentNs);
                let posted = super::android_present::present(&window, &self.canvas.data, w as usize, h as usize, (full.width as usize, full.height as usize), origin, bg);
                drop(t);
                if posted {
                    self.presenter.posted_by_ui();
                    self.screen.full_frame_posted();
                    if let Some((timing, path)) = picture { timing.composited(path); }
                    self.log_video_summary();
                    return;
                }
            }
        }
        let Some(surface) = self.surface.as_mut() else { return };
        if let Ok(mut buffer) = surface.buffer_mut() {
            let copy = perf::timer(Counter::CopyNs);
            #[cfg(target_os = "android")]
            {
                let bg = self.canvas.data.first().copied().unwrap_or(0);
                buffer.fill(bg);
                let (fw, fh) = (full.width as usize, full.height as usize);
                let (cw, ch) = (w as usize, h as usize);
                for row in 0..ch.min(fh.saturating_sub(origin.1)) {
                    let src = &self.canvas.data[row * cw..row * cw + cw];
                    let dst_start = (row + origin.1) * fw + origin.0;
                    let n = cw.min(fw.saturating_sub(origin.0));
                    buffer[dst_start..dst_start + n].copy_from_slice(&src[..n]);
                }
            }
            // Desktop: with `RH_TILES=1` only the rows that changed since the
            // last redraw are copied, when the buffer still holds that redraw.
            #[cfg(not(target_os = "android"))]
            let mut damage_rect = None;
            #[cfg(not(target_os = "android"))]
            {
                let n = buffer.len().min(self.canvas.data.len());
                let (cw, ch) = (w as usize, h as usize);
                let damage = if super::present_damage::enabled() && n == cw * ch && buffer.len() == n {
                    self.present_damage.diff(&self.canvas.data, cw, ch, (full.width as u64) << 32 | full.height as u64)
                } else {
                    self.present_damage.reset();
                    None
                };
                match damage {
                    Some(d) if buffer.age() == 1 => {
                        // An unchanged canvas still presents one pixel.
                        let d = if d.is_empty() { super::present_damage::DRect { x: 0, y: 0, w: 1, h: 1 } } else { d };
                        for y in d.y..d.bottom() {
                            buffer[y * cw + d.x..y * cw + d.right()].copy_from_slice(&self.canvas.data[y * cw + d.x..y * cw + d.right()]);
                        }
                        scrollstats::add(Stat::UiWinBytes, (d.w * d.h * 4) as u64);
                        damage_rect = Some(d);
                    }
                    _ => {
                        buffer[..n].copy_from_slice(&self.canvas.data[..n]);
                        scrollstats::add(Stat::UiWinBytes, (n * 4) as u64);
                    }
                }
            }
            drop(copy);
            let present = perf::timer(Counter::PresentNs);
            #[cfg(not(target_os = "android"))]
            let presented = match damage_rect.and_then(|d| Some(softbuffer::Rect {
                x: d.x as u32,
                y: d.y as u32,
                width: NonZeroU32::new(d.w as u32)?,
                height: NonZeroU32::new(d.h as u32)?,
            })) {
                Some(rect) => buffer.present_with_damage(&[rect]).is_ok(),
                None => buffer.present().is_ok(),
            };
            #[cfg(target_os = "android")]
            let presented = buffer.present().is_ok();
            drop(present);
            #[cfg(not(target_os = "android"))]
            if !presented {
                // What the window shows is unknown: the next present is whole.
                self.present_damage.reset();
            }
            if presented {
                #[cfg(target_os = "android")]
                {
                    self.presenter.posted_by_ui();
                    self.screen.full_frame_posted();
                }
                if let Some((timing, path)) = picture { timing.composited(path); }
            }
        }
        self.log_video_summary();
    }

    /// Android: whether a redraw can paint now. False while both canvas
    /// buffers are with the present thread, which asks for the redraw
    /// again when one comes back (so animations do not spin meanwhile).
    pub(crate) fn frame_ready(&mut self) -> bool {
        #[cfg(target_os = "android")]
        {
            use rabbithole_engine::script::perf;
            if (perf::fast_path() || super::gpu::enabled()) && super::android_present::threaded() && self.presenter.available() {
                return self.presenter.begin(&mut self.canvas, true, redraw_soon);
            }
        }
        true
    }

    /// See [`window_bg`].
    fn window_bg(&self, on_gpu: bool) -> u32 {
        let area = self.chrome().page_area();
        window_bg(self.canvas.data.first().copied(), on_gpu, area.x <= 0.0 && area.y <= 0.0)
    }

    /// The ten-second video pipeline line (logcat tag RabbitHole).
    fn log_video_summary(&self) {
        if let Some(line) = rabbithole_engine::script::perf::summary(std::time::Duration::from_secs(10)) {
            super::memlog::log_line(&format!("video {line}"));
        }
    }

    /// Paint the whole window into `self.canvas` (`w × h` device px).
    pub(crate) fn paint(&mut self, w: u32, h: u32) -> Option<(rabbithole_engine::script::FrameTiming, &'static str)> {
        self.paint_scene(w, h, None)
    }

    /// Paint the window canvas. With `gpu` the page area is left out (the
    /// present thread draws it from the tiles, and the scrollbar over it),
    /// except the rectangles it lists: those get the page, video and
    /// cross-site children composed by the CPU. Only valid when
    /// [`App::gpu_scene`] proved nothing else is painted over the page area.
    pub(crate) fn paint_scene(&mut self, w: u32, h: u32, gpu: Option<&[super::gpu::scene::IRect]>) -> Option<(rabbithole_engine::script::FrameTiming, &'static str)> {
        self.downloads_moved = false;
        self.line_strip = None;
        if self.canvas.width != w || self.canvas.height != h {
            // With the GPU the page area is never painted: do not make it resident.
            #[cfg(any(test, target_os = "android"))]
            super::android_present::resize_canvas(&mut self.canvas, w, h, gpu.is_some());
            #[cfg(not(any(test, target_os = "android")))]
            self.canvas.resize(w, h);
        }
        let idx = self.active;
        // Only the tab on show keeps the window's copy of its page.
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            if i != idx {
                if let Some(t) = tab.frame.as_mut().and_then(|f| f.tiles.as_mut()) {
                    t.page = None;
                }
            }
        }
        let (patches, gpu) = (gpu.unwrap_or(&[]), gpu.is_some());
        self.sync_view(idx);
        let chrome = self.chrome();
        let (whole, area) = (chrome.page_area(), self.picture_area());
        self.painted_area = Some(whole);
        // A kept picture is shown only as it was: not in a window of another size (a turned phone) or zoom.
        let zoomed = self.page_scale();
        if let Some(tab) = self.tabs.get_mut(idx).filter(|t| t.kept) {
            if tab.frame.as_ref().is_some_and(|f| f.canvas_size() != (whole.w as u32, whole.h as u32) || (f.scale - zoomed).abs() >= 1e-3) { tab.drop_kept(); }
        }
        let st = scrollstats::start();
        let covered = self.tabs.get(self.active).and_then(|t| t.frame.as_ref().map(|f| f.covers_area(w, h, area, t.shown_scroll(), self.page_scale()))).unwrap_or(false);
        clear_outside_page(&mut self.canvas, area, pal().chrome_bg, covered || gpu);
        scrollstats::end(Stat::UiClearUs, st);
        let st = scrollstats::start();
        let scale = self.page_scale();
        // A zoomed page is composed as ever, on a canvas of its own, and drawn
        // magnified from there (with the GPU: from a texture).
        let magnify = self.magnify(w, h);
        if let Some(m) = magnify.filter(|_| !gpu) {
            if (self.zoom_picture.width, self.zoom_picture.height) != (w, h) {
                self.zoom_picture = rabbithole_engine::gfx::Canvas::new(w, h);
            }
            std::mem::swap(&mut self.canvas, &mut self.zoom_picture);
            if !covered {
                let a = m.area;
                self.canvas.fill_rect(Rect::new(a.x as f32, a.y as f32, a.w as f32, a.h as f32), pal().chrome_bg);
            }
        } else if self.zoom_picture.width > 0 {
            self.zoom_picture = rabbithole_engine::gfx::Canvas::new(0, 0);
        }
        // (Until the frames in it are drawn too.)
        let _filters = super::content::cpu_filters::picture(area);
        let picture = match self.tabs.get(self.active).and_then(|t| t.frame.as_ref().map(|f| (f, t.shown_scroll()))) {
            Some((frame, scroll)) if gpu => {
                let rects: Vec<Rect> = patches.iter().map(|r| Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32)).collect();
                if rects.is_empty() { None } else { frame.present_patches(&mut self.canvas, area, &rects, scroll, scale) }
            }
            _ if gpu => None,
            Some((frame, scroll)) => frame.present(&mut self.canvas, area, scroll, scale),
            // (Behind a question about another app no page is on its way.)
            None if self.app_ask().is_some() => { self.canvas.fill_rect(area, pal().page_bg); None }
            None => { self.canvas.fill_rect(area, chrome::unpainted_page_bg(pal(), cfg!(target_os = "android"))); None }
        };
        // The damage the page's tiles give since the last redraw (diagnostic:
        // the window diff above still decides what is copied).
        if let Some(tab) = self.tabs.get_mut(idx) {
            if tab.frame.as_ref().is_some_and(|f| f.tiles.is_some()) {
                let full = (area.w * area.h) as u64;
                let px = match tab.tile_damage.take_window(tab.shown_scroll(), scale, (area.x as i32, area.y as i32)) {
                    None => full,
                    Some(rects) => rects.iter().map(|&(l, t, r, b)| ((r.min((area.x + area.w) as i32) - l.max(area.x as i32)).max(0) as u64) * ((b.min((area.y + area.h) as i32) - t.max(area.y as i32)).max(0) as u64)).sum::<u64>().min(full),
                };
                scrollstats::add(Stat::TileDamagePx, px);
            } else {
                tab.tile_damage.unknown();
            }
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if let Some(tab) = self.tabs.get_mut(idx) {
            let scroll = tab.shown_scroll();
            if let Some(frame) = &tab.frame {
                let t = scrollstats::start();
                tab.embeds.present(frame, &mut self.canvas, area, scroll, scale);
                scrollstats::end(Stat::UiEmbedUs, t);
                tab.finish_fullscreen_press();
                tab.embeds.update_focus(&mut tab.state);
            }
        }
        // With the GPU these are drawn too: the frame is only on the GPU path
        // when the patches cover them (`App::overlay_rects`).
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        {
            self.draw_embedded_placeholders(chrome.s);
            self.draw_embedded_select(chrome.s);
        }
        if let Some(m) = magnify.filter(|_| !gpu) {
            std::mem::swap(&mut self.canvas, &mut self.zoom_picture);
            let picture = std::mem::replace(&mut self.zoom_picture, rabbithole_engine::gfx::Canvas::new(0, 0));
            self.draw_magnified(&m, &picture);
            self.zoom_picture = picture;
        }
        scrollstats::end(Stat::UiFrameUs, st);
        let st = scrollstats::start();
        // With the GPU the thumb is drawn here too: it shows only inside the patches,
        // where the CPU order (page, thumb, overlays) must hold.
        if let Some(tab) = self.tabs.get(self.active).filter(|_| !gpu || (!patches.is_empty() && magnify.is_none())) {
            let (vp, visual) = (self.css_viewport(), tab.visual);
            draw_scrollbar(&mut self.canvas, area, chrome.s, tab.content_size().1, vp.height / visual.scale, tab.scroll.1 + visual.y, chrome::scroll_thumb(tab.frame.as_ref().map(|f| f.background)));
        }
        self.draw_pull(area);
        if let Some(message) = self.tab().and_then(|tab| tab.isolation_notice) {
            // This state has no content process. Use only native chrome and
            // the normal Reload button, including on the very first launch.
            let s = chrome.s;
            let line = 26.0 * s;
            let top = area.y + area.h * 0.5 - line;
            let title = Rect::new(area.x, top, area.w, line);
            let hint = Rect::new(area.x, top + line, area.w, line);
            self.canvas.push_clip(area);
            // (Not the color a page waits in, which on Android is always dark.)
            self.canvas.fill_rect(area, pal().chrome_bg);
            draw_centered(&mut self.canvas, &self.engine.fonts, self.ui_font_bold, 17.0 * s, message.title(), title, pal().text);
            draw_centered(&mut self.canvas, &self.engine.fonts, self.ui_font, 14.0 * s, message.hint(), hint, pal().text_muted);
            #[cfg(target_os = "android")]
            if let Some(r) = self.isolation_retry_button() {
                let p = pal();
                self.canvas.fill_rounded_rect(r, 6.0 * s, p.field_bg);
                self.canvas.stroke_rect(r, [1.0; 4], [p.separator; 4], [0; 4], 6.0 * s);
                draw_centered(&mut self.canvas, &self.engine.fonts, self.ui_font_bold, 15.0 * s, "Retry", r, p.accent);
            }
            self.canvas.pop_clip();
        }
        self.draw_button_press(area);
        self.draw_hang_bar();
        self.draw_crash_bar();
        let t = scrollstats::start();
        self.draw_tab_bar();
        scrollstats::end(Stat::UiTabBarUs, t);
        let t = scrollstats::start();
        self.draw_toolbar();
        scrollstats::end(Stat::UiToolbarUs, t);
        self.draw_bookmarks_bar();
        self.draw_find_bar();
        self.draw_prompt_bar();
        self.draw_devtools();
        self.draw_popup_bar(area);
        self.draw_toasts(area);
        self.draw_app_ask();
        self.draw_sign_in();
        self.draw_status_bar();
        self.draw_stats(area);
        self.draw_perf_overlay(area);
        self.draw_popups();
        self.draw_network_prompt();
        scrollstats::end(Stat::UiChromeUs, st);
        // Whatever was drawn over the line would be lost in a step of it.
        let (canvas, w) = (&self.canvas, w as usize);
        self.line_strip = self.line_strip.take().filter(|s| canvas.data[s.rows.start * w..s.rows.end * w] == s.drawn[..]);
        picture
    }

    /// "This page is not responding" with Wait / Stop buttons.
    fn draw_hang_bar(&mut self) {
        let shown = self.hang_bar();
        self.hang_bar_drawn = shown.is_some();
        let Some((bar, wait, stop)) = shown else { return };
        let p = pal();
        let secs = self.tab().and_then(|t| t.content.as_ref()).and_then(|c| c.busy_for()).map(|d| d.as_secs()).unwrap_or(0);
        let text = format!("This page is not responding ({secs} s). You can wait for it or stop it.");
        // Shorter texts on narrow (phone) bars.
        let short = format!("Page not responding ({secs} s)");
        self.draw_notice_bar(bar, &[&text, &short, "Page not responding", HANG_SHORT], [(wait, "Wait", p.text), (stop, "Stop", p.accent)]);
    }

    /// The report's wording with Copy report / Dismiss buttons.
    fn draw_crash_bar(&mut self) {
        let Some((bar, copy, dismiss)) = self.crash_bar() else { return };
        let p = pal();
        // Shorter texts on narrow (phone) bars.
        let words = self.crash_words.clone();
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        self.draw_notice_bar(bar, &words, [(copy, "Copy report", p.accent), (dismiss, "Dismiss", p.text)]);
    }

    /// A notice bar over the top of the page: the first of `texts` that
    /// fits (ellipsized otherwise) and two buttons. The pixel rows are
    /// reused while nothing they show changed (text is slow to draw).
    fn draw_notice_bar(&mut self, bar: Rect, texts: &[&str], buttons: [(Rect, &str, Color); 2]) {
        use std::hash::{Hash, Hasher};
        let p = pal();
        let s = self.chrome().s;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        texts.hash(&mut h);
        for r in std::iter::once(bar).chain(buttons.iter().map(|b| b.0)) {
            [r.x, r.y, r.w, r.h].map(f32::to_bits).hash(&mut h);
        }
        for (_, label, color) in &buttons {
            (label, color.to_u32()).hash(&mut h);
        }
        [p.notice_bg, p.separator, p.field_bg, p.text].map(|c| c.to_u32()).hash(&mut h);
        (s.to_bits(), self.canvas.width, self.canvas.height).hash(&mut h);
        // Saved rows span the canvas: only a full-width bar can use them.
        let key = (bar.x <= 0.0 && bar.right() >= self.canvas.width as f32).then(|| h.finish());
        let background = |canvas: &mut rabbithole_engine::gfx::Canvas| {
            canvas.fill_rect(bar, p.notice_bg);
            canvas.fill_rect(Rect::new(bar.x, bar.bottom() - 1.0, bar.w, 1.0), p.separator);
        };
        if key.is_some_and(|key| self.notice_cache.restore(&mut self.canvas, key)) {
            // The partly covered edge rows blend with the page below.
            for y in [bar.y, bar.bottom()] {
                let strip = Rect::new(bar.x, y.floor(), bar.w, y.ceil() - y.floor());
                if !strip.is_empty() {
                    self.canvas.push_clip(strip);
                    background(&mut self.canvas);
                    self.canvas.pop_clip();
                }
            }
            return;
        }
        let fonts = self.engine.fonts.clone();
        let size = UI_FONT * s;
        background(&mut self.canvas);
        let baseline = baseline_in(&fonts, self.ui_font, size, bar);
        let room = (buttons[0].0.x - bar.x - 24.0 * s).max(10.0);
        let text = texts.iter().copied().find(|t| fonts.measure(self.ui_font, size, t) <= room).or(texts.last().copied()).unwrap_or("");
        let label = ellipsize(&fonts, self.ui_font, size, text, room);
        self.canvas.draw_text(&fonts, self.ui_font, size, &label, bar.x + 12.0 * s, baseline, p.text);
        for (r, label, color) in buttons {
            self.canvas.fill_rounded_rect(r, 4.0 * s, p.field_bg);
            self.canvas.stroke_rect(r, [1.0; 4], [p.separator; 4], [0; 4], 4.0 * s);
            draw_centered(&mut self.canvas, &fonts, self.ui_font, size, label, r, color);
        }
        if let Some(key) = key {
            self.notice_cache.store(&self.canvas, key, &[bar]);
        }
    }

    /// Where the frame-time overlay goes and what it says; None while off.
    /// The text holds the page's busy time, which moves between calls: the
    /// GPU path measures once per frame ([`OverlayLayouts`]).
    pub(crate) fn stats_layout(&mut self, area: Rect) -> Option<(Rect, String)> {
        if !self.show_stats {
            return None;
        }
        let s = self.chrome().s;
        let fonts = self.engine.fonts.clone();
        let size = 12.0 * s;
        let mut text = self.stats.overlay_text();
        if let Some(d) = self.tab().and_then(|t| t.content.as_ref()).and_then(|c| c.busy_for()) {
            text.push_str(&format!(" · page busy {} ms", d.as_millis()));
        }
        let w = (fonts.measure(self.ui_font, size, &text) + 16.0 * s).min(area.w);
        let r = Rect::new(area.right() - w - 8.0 * s, area.bottom() - 30.0 * s, w, 22.0 * s);
        Some((r, text))
    }

    /// Frame-time overlay (Ctrl+Shift+U).
    fn draw_stats(&mut self, area: Rect) {
        let Some((r, text)) = self.overlay_layouts.stats.take().or_else(|| self.stats_layout(area)) else { return };
        let s = self.chrome().s;
        let fonts = self.engine.fonts.clone();
        let size = 12.0 * s;
        self.canvas.fill_rounded_rect(r, 4.0 * s, Color::rgba(0x09, 0x0f, 0x19, 225));
        let baseline = baseline_in(&fonts, self.ui_font, size, r);
        let label = ellipsize(&fonts, self.ui_font, size, &text, r.w - 16.0 * s);
        self.canvas.draw_text(&fonts, self.ui_font, size, &label, r.x + 8.0 * s, baseline, Color::rgb(0xf0, 0xf7, 0xf9));
    }

    fn draw_tab_bar(&mut self) {
        let chrome = self.chrome();
        if chrome.fullscreen || chrome.tab_bar().h <= 0.0 {
            return;
        }
        let p = *pal();
        let bar = chrome.tab_bar();
        let s = chrome.s;
        self.canvas.fill_rect(bar, if self.options.private { p.private_bg } else { p.tab_bar_bg });
        let (rects, plus) = chrome.tab_rects(&self.pinned_flags());
        let fonts = self.engine.fonts.clone();
        let drag = self.tab_drag.filter(|d| d.dragging);
        // The dragged tab is drawn last, on top, following the pointer.
        let mut order: Vec<usize> = (0..rects.len()).collect();
        if let Some(d) = drag {
            order.retain(|i| *i != d.index);
            order.push(d.index);
        }
        let private_text = if self.options.private { Some(pal().private_fg) } else { None };
        for i in order {
            let mut r = rects[i];
            if let Some(d) = drag.filter(|d| d.index == i) {
                r = d.ghost(r, bar);
            }
            let active = i == self.active;
            let hovered = self.hover_tab == Some(i) && drag.is_none();
            let bg = if active { p.chrome_bg } else if hovered { p.tab_hover_bg } else if self.options.private { p.private_bg } else { p.tab_bar_bg };
            let shape = Rect::new(r.x, r.y, r.w, r.h + 8.0 * s);
            self.canvas.push_clip(bar);
            self.canvas.fill_rounded_rect(shape, 8.0 * s, bg);
            self.canvas.pop_clip();
            if !active && i + 1 != self.active && i + 1 < rects.len() && drag.is_none() {
                self.canvas.fill_rect(Rect::new(r.right(), r.y + 8.0 * s, 1.0, r.h - 16.0 * s), p.separator);
            }
            let tab = &self.tabs[i];
            let close = chrome.tab_close_rect(r);
            let icon_d = 16.0 * s;
            let icon_x = if tab.pinned { r.x + (r.w - icon_d) / 2.0 } else { r.x + 10.0 * s };
            let icon = Rect::new(icon_x, r.y + (r.h - icon_d) / 2.0, icon_d, icon_d);
            let mut text_x = r.x + 10.0 * s;
            if tab.is_loading() {
                let t = tab.load_started.map(|t| t.elapsed().as_secs_f32()).unwrap_or(0.0);
                draw_spinner(&mut self.canvas, (icon.x + icon.w / 2.0, icon.y + icon.h / 2.0), icon.w / 2.0, t * 1.2, p.accent);
                text_x = icon.right() + 6.0 * s;
            } else if let Some(img) = tab.favicon.clone() {
                self.canvas.draw_image(&img, icon, 1.0);
                text_x = icon.right() + 6.0 * s;
            } else if tab.pinned || tab.current_url.is_some() {
                // A neutral globe-ish placeholder.
                self.canvas.fill_rounded_rect(icon, icon.w / 2.0, p.text_muted.with_alpha(70));
                let letter = tab.current_url.as_ref().and_then(|u| u.host.trim_start_matches("www.").chars().next()).unwrap_or('•').to_ascii_uppercase().to_string();
                draw_centered(&mut self.canvas, &fonts, self.ui_font_bold, 10.0 * s, &letter, icon, p.text);
                text_x = icon.right() + 6.0 * s;
            }
            if tab.pinned {
                continue;
            }
            let show_close = active || hovered || rects.len() == 1;
            let max_w = (if show_close { close.x } else { r.right() - 4.0 * s } - text_x - 6.0 * s).max(10.0);
            let size = UI_FONT * s;
            let baseline = baseline_in(&fonts, self.ui_font, size, r);
            let color = private_text.filter(|_| !active).unwrap_or(if active { p.text } else { p.text_muted });
            let font = if active { self.ui_font_bold } else { self.ui_font };
            let label = ellipsize(&fonts, font, size, tab.display_title(), max_w);
            self.canvas.draw_text(&fonts, font, size, &label, text_x, baseline, color);
            if show_close {
                if hovered && self.hover_tab_close {
                    self.canvas.fill_rounded_rect(close, close.w / 2.0, p.hover_bg);
                }
                draw_centered(&mut self.canvas, &fonts, self.ui_font, 13.0 * s, "×", close, p.text_muted);
            }
        }
        if self.hover_plus {
            self.canvas.fill_rounded_rect(plus, 6.0 * s, p.hover_bg);
        }
        draw_centered(&mut self.canvas, &fonts, self.ui_font, 18.0 * s, "+", plus, private_text.unwrap_or(p.text_muted));
        if self.options.private {
            let label = "Private";
            let size = 12.0 * s;
            let w = fonts.measure(self.ui_font_bold, size, label);
            let x = bar.right() - w - 12.0 * s;
            if x > plus.right() + 8.0 * s {
                let baseline = baseline_in(&fonts, self.ui_font_bold, size, bar);
                self.canvas.draw_text(&fonts, self.ui_font_bold, size, label, x, baseline, pal().private_fg);
            }
        }
    }

    /// Background and separator lines of the toolbar (and the bottom bar).
    fn draw_toolbar_background(&mut self, t: Rect, bottom_bar: Option<Rect>) {
        let p = *pal();
        let bg = if self.options.private && bottom_bar.is_some() { p.private_bg } else { p.chrome_bg };
        self.canvas.fill_rect(t, bg);
        self.canvas.fill_rect(Rect::new(0.0, t.bottom() - 1.0, t.w, 1.0), p.separator);
        if let Some(bb) = bottom_bar {
            self.canvas.fill_rect(bb, bg);
            self.canvas.fill_rect(Rect::new(0.0, bb.y, bb.w, 1.0), p.separator);
        }
    }

    fn draw_toolbar(&mut self) {
        let chrome = self.chrome();
        if chrome.fullscreen {
            return;
        }
        let p = *pal();
        let t = chrome.toolbar();
        let s = chrome.s;
        // The edge rows blend with what is beside the bars, so they are drawn
        // every time (clipped to those rows when the saved rows are reused);
        // the saved rows only hold what is entirely inside.
        let key = self.toolbar_key();
        if let Some(key) = key {
            if self.toolbar_cache.restore(&mut self.canvas, key) {
                scrollstats::count(Stat::UiToolbarHits);
                let bb = chrome.mobile.then(|| chrome.bottom_bar());
                for bar in std::iter::once(t).chain(bb) {
                    for y in [bar.y, bar.bottom()] {
                        let strip = Rect::new(0.0, y.floor(), bar.w.max(t.w), y.ceil() - y.floor());
                        if !strip.is_empty() {
                            self.canvas.push_clip(strip);
                            self.draw_toolbar_background(t, bb);
                            self.canvas.pop_clip();
                        }
                    }
                }
                self.draw_toolbar_progress();
                return;
            }
        }
        self.draw_toolbar_background(t, chrome.mobile.then(|| chrome.bottom_bar()));
        let (back, fwd, loading) = self.tab().map(|t| (t.can_go_back(), t.can_go_forward(), t.is_loading())).unwrap_or((false, false, false));
        let bookmarked = self.is_bookmarked();
        let fonts = self.engine.fonts.clone();
        let private = self.options.private && chrome.mobile;
        for b in ToolButton::ALL {
            let enabled = match b {
                ToolButton::Back => back,
                ToolButton::Forward => fwd,
                _ => true,
            };
            let rect = chrome.button_rect(b);
            if rect.w <= 0.0 || rect.h <= 0.0 {
                continue;
            }
            let hovered = self.hover_button == Some(b);
            if b == ToolButton::Tabs {
                let side = 22.0 * s;
                let fg = if private && !hovered { p.private_fg } else { p.text };
                let top = rect.y + (rect.h - side) / 2.0 - if private { 7.0 * s } else { 0.0 };
                let sq = Rect::new(rect.x + (rect.w - side) / 2.0, top, side, side);
                if hovered {
                    self.canvas.fill_rounded_rect(rect, chrome::RADIUS * s, p.hover_bg);
                }
                self.canvas.stroke_rect(sq, [1.8 * s; 4], [fg; 4], [0; 4], 4.0 * s);
                let n = self.tabs.len().to_string();
                draw_centered(&mut self.canvas, &fonts, self.ui_font, 12.0 * s, &n, sq, fg);
                if private {
                    // Android has no tab strip. Keep the label visible even
                    // while editing the URL or showing the keyboard.
                    let label = "Private";
                    let area = Rect::new(rect.x, sq.bottom(), rect.w, rect.bottom() - sq.bottom());
                    let width = fonts.measure(self.ui_font_bold, 11.0 * s, label).max(1.0);
                    let size = 11.0 * s * ((area.w - 2.0 * s) / width).clamp(0.1, 1.0);
                    draw_centered(&mut self.canvas, &fonts, self.ui_font_bold, size, label, area, fg);
                }
                continue;
            }
            if b == ToolButton::Downloads {
                if let Some(f) = self.downloads.overall_progress() {
                    if self.hover_button == Some(b) {
                        self.canvas.fill_rounded_rect(rect, chrome::RADIUS * s, p.hover_bg);
                    }
                    let c = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
                    draw_ring(&mut self.canvas, c, 10.0 * s, f, 2.0 * s, p.accent, p.separator);
                    draw_centered(&mut self.canvas, &fonts, self.ui_font, 11.0 * s, "↓", rect, p.accent);
                    continue;
                }
            }
            let color = if b == ToolButton::Star && bookmarked {
                Some(chrome::STAR)
            } else if b == ToolButton::Downloads && self.downloads.active().next().is_some() {
                Some(p.accent)
            } else if private && !(enabled && hovered) {
                Some(if enabled { p.private_fg } else { p.private_fg.with_alpha(105) })
            } else {
                None
            };
            draw_button(&mut self.canvas, &fonts, self.ui_font, s, rect, b.glyph(loading, bookmarked), enabled, hovered, color);
        }
        let focused = self.ui_focus == UiFocus::Url;
        let host = if focused { None } else { chrome::host_range(&self.url_field.text) };
        let view = FieldView {
            rect: chrome.url_field(),
            text_rect: Some(chrome.url_text()),
            text: &self.url_field.text,
            caret: self.url_field.caret,
            selection: if focused { self.url_field.selection() } else { None },
            focused,
            placeholder: "Search or enter address",
            emphasis: host,
            composed: self.composed_in(UiFocus::Url),
        };
        draw_field(&mut self.canvas, &fonts, self.ui_font, s, &view);
        self.draw_security_icon();
        self.draw_consent_icon();
        if chrome.mobile {
            // The bookmark star inside the right end of the URL field.
            let star = chrome.star_rect();
            let color = if bookmarked { Some(chrome::STAR) } else { Some(p.text_muted) };
            draw_button(&mut self.canvas, &fonts, self.ui_font, s, star, ToolButton::Star.glyph(false, bookmarked), true, false, color);
        }
        // The saved rows never hold the moving progress bar.
        if let Some(key) = key {
            self.toolbar_cache.store(&self.canvas, key, &[chrome.toolbar(), chrome.bottom_bar()]);
        }
        self.draw_toolbar_progress();
    }

    /// The loading animation along the bottom of the toolbar.
    fn draw_toolbar_progress(&mut self) {
        if self.tab().is_some_and(|t| t.is_loading()) {
            let (bar, phase) = (self.chrome().progress_bar(), self.line_phase());
            let (w, h) = (self.canvas.width as usize, self.canvas.height as usize);
            let row = |y: f32| (y.max(0.0) as usize).min(h);
            let rows = row(bar.y.floor())..row(bar.bottom().ceil());
            let under = self.canvas.data[rows.start * w..rows.end * w].to_vec();
            draw_progress(&mut self.canvas, bar, phase);
            let drawn = self.canvas.data[rows.start * w..rows.end * w].to_vec();
            self.line_strip = Some(LineStrip { rows, width: w, under, drawn });
        }
    }

    /// Where the loading line is, in passes along the bar.
    fn line_phase(&self) -> f32 {
        #[cfg(test)]
        if let Some(t) = self.line_at { return t; }
        self.anim_start.elapsed().as_secs_f32() / 1.4
    }

    /// Is the last paint good for all but the line?
    pub(crate) fn line_can_step(&self, w: u32, h: u32) -> bool {
        (self.canvas.width, self.canvas.height) == (w, h)
            && self.line_strip.as_ref().is_some_and(|s| s.width == w as usize)
            && self.toolbar_cache.key.is_some() && self.toolbar_cache.key == self.toolbar_key()
    }

    /// Move the loading line on the canvas, which holds the last paint.
    /// Returns the rows it touched.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn step_line(&mut self) -> Option<std::ops::Range<usize>> {
        let (bar, phase) = (self.chrome().progress_bar(), self.line_phase());
        let LineStrip { rows, width, under, .. } = self.line_strip.as_ref()?;
        self.canvas.data[rows.start * width..rows.end * width].copy_from_slice(under);
        draw_progress(&mut self.canvas, bar, phase);
        Some(rows.clone())
    }

    /// Hash of everything the mobile toolbar and bottom bar show apart from
    /// the loading animation (drawn over them each time), or None when they
    /// must be drawn every time (desktop, text caret blinking, a bar
    /// overlapping them).
    fn toolbar_key(&self) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        let chrome = self.chrome();
        if !chrome.mobile || self.ui_focus == UiFocus::Url {
            return None;
        }
        // The notice bars sit over the page, below the toolbar: only one
        // reaching into the bars' rows makes them draw every time.
        let bars = [chrome.toolbar(), chrome.bottom_bar()];
        let notices = [self.hang_bar(), self.crash_bar()];
        if notices.iter().flatten().any(|(n, _, _)| bars.iter().any(|b| !b.intersect(n).is_empty())) {
            return None;
        }
        let tab = self.tab();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for r in [chrome.toolbar(), chrome.bottom_bar(), chrome.url_field(), chrome.url_text(), chrome.star_rect(), chrome.security_icon(), chrome.consent_icon_rect()] {
            [r.x, r.y, r.w, r.h].map(f32::to_bits).hash(&mut h);
        }
        chrome.s.to_bits().hash(&mut h);
        chrome.consent_icon.hash(&mut h);
        self.options.private.hash(&mut h);
        let p = pal();
        [p.chrome_bg, p.text, p.text_muted, p.field_bg].map(|c| c.to_u32()).hash(&mut h);
        (self.canvas.width, self.canvas.height).hash(&mut h);
        tab.map(|t| (t.can_go_back(), t.can_go_forward(), t.is_loading(), t.isolation_notice.is_some())).hash(&mut h);
        self.is_bookmarked().hash(&mut h);
        self.hover_button.map(|b| ToolButton::ALL.iter().position(|x| *x == b)).hash(&mut h);
        self.tabs.len().hash(&mut h);
        self.url_field.text.hash(&mut h);
        (self.url_field.caret, self.url_field.selection(), self.composed_in(UiFocus::Url)).hash(&mut h);
        self.url_edited.hash(&mut h);
        tab.and_then(|t| t.current_url.as_ref()).map(|u| u.to_string()).hash(&mut h);
        let consent = tab.and_then(|t| t.consent.as_ref()).map(|(e, _)| std::mem::discriminant(&e.outcome));
        consent.hash(&mut h);
        chrome.consent_icon_rect().contains(self.cursor.x as f32, self.cursor.y as f32).hash(&mut h);
        Some(h.finish())
    }

    /// Lock (https), warning (http) or info (internal) at the left of the
    /// address bar.
    fn draw_security_icon(&mut self) {
        let chrome = self.chrome();
        let s = chrome.s;
        let p = *pal();
        let r = chrome.security_icon();
        let editing = self.ui_focus == UiFocus::Url && self.url_edited;
        let sec = if editing || self.tab().is_some_and(|t| t.isolation_notice.is_some()) {
            Security::None
        } else {
            security_of(self.tab().and_then(|t| t.current_url.as_ref()))
        };
        let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        match sec {
            Security::Secure => {
                // Shackle + body.
                let body = Rect::new(cx - 5.0 * s, cy - 1.0 * s, 10.0 * s, 8.0 * s);
                let shackle = Rect::new(cx - 3.5 * s, cy - 7.0 * s, 7.0 * s, 9.0 * s);
                self.canvas.stroke_rect(shackle, [1.6 * s; 4], [p.secure; 4], [0; 4], 3.5 * s);
                self.canvas.fill_rounded_rect(body, 1.5 * s, p.secure);
            }
            Security::Insecure => {
                let fonts = self.engine.fonts.clone();
                draw_centered(&mut self.canvas, &fonts, self.ui_font_bold, 13.0 * s, "⚠", r, p.insecure);
            }
            Security::Local => {
                let fonts = self.engine.fonts.clone();
                let c = Rect::new(cx - 6.0 * s, cy - 6.0 * s, 12.0 * s, 12.0 * s);
                self.canvas.stroke_rect(c, [1.4 * s; 4], [p.text_muted; 4], [0; 4], 6.0 * s);
                draw_centered(&mut self.canvas, &fonts, self.ui_font_bold, 9.0 * s, "i", c, p.text_muted);
            }
            Security::None => {
                let fonts = self.engine.fonts.clone();
                draw_centered(&mut self.canvas, &fonts, self.ui_font, 13.0 * s, "⌕", r, p.text_muted);
            }
        }
    }

    /// The cookie indicator at the right of the address bar: a cookie
    /// with a check (accepted), a cross (rejected) or a question mark
    /// (dialog left for the user).
    fn draw_consent_icon(&mut self) {
        let chrome = self.chrome();
        if !chrome.consent_icon {
            return;
        }
        let Some(outcome) = self.tab().and_then(|t| t.consent.as_ref()).map(|(e, _)| e.outcome) else { return };
        let s = chrome.s;
        let p = *pal();
        let r = chrome.consent_icon_rect();
        let (x, y) = (self.cursor.x as f32, self.cursor.y as f32);
        if r.contains(x, y) {
            self.canvas.fill_rounded_rect(Rect::new(r.x, r.y + 3.0 * s, r.w, r.h - 6.0 * s), chrome::RADIUS * s, p.hover_bg);
        }
        let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let rad = 7.5 * s;
        let dough = Color::rgb(0xd4, 0x9a, 0x4f);
        let crumb = Color::rgb(0x6b, 0x3e, 0x1a);
        self.canvas.fill_rounded_rect(Rect::new(cx - rad, cy - rad, rad * 2.0, rad * 2.0), rad, dough);
        for (dx, dy) in [(-3.0, -3.0), (2.5, -2.0), (-1.0, 2.5), (3.5, 3.0), (-4.0, 1.0)] {
            let d = 1.6 * s;
            self.canvas.fill_rounded_rect(Rect::new(cx + dx * s - d / 2.0, cy + dy * s - d / 2.0, d, d), d / 2.0, crumb);
        }
        // Badge at the bottom right.
        let (badge, glyph) = match outcome {
            rabbithole_engine::consent::ConsentOutcome::Rejected => (p.secure, "✕"),
            rabbithole_engine::consent::ConsentOutcome::Accepted => (p.accent, "✓"),
            _ => (p.insecure, "?"),
        };
        let b = Rect::new(cx + 2.0 * s, cy + 1.0 * s, 9.0 * s, 9.0 * s);
        self.canvas.fill_rounded_rect(Rect::new(b.x - 1.0 * s, b.y - 1.0 * s, b.w + 2.0 * s, b.h + 2.0 * s), 5.5 * s, p.field_bg);
        self.canvas.fill_rounded_rect(b, 4.5 * s, badge);
        let fonts = self.engine.fonts.clone();
        draw_centered(&mut self.canvas, &fonts, self.ui_font_bold, 7.0 * s, glyph, b, p.on_accent);
    }

    /// Tooltip of the cookie indicator (status bar) when hovered.
    pub(crate) fn consent_tooltip(&self) -> Option<String> {
        let chrome = self.chrome();
        if !chrome.consent_icon || !chrome.consent_icon_rect().contains(self.cursor.x as f32, self.cursor.y as f32) {
            return None;
        }
        let (e, _) = self.tab()?.consent.as_ref()?;
        Some(format!("{} — click to see about:autocookies", e.summary()))
    }

    /// Bookmark buttons for the bookmarks bar: (index, rect) that fit,
    /// and the overflow button rect when some do not.
    pub(crate) fn bookmark_bar_items(&self) -> (Vec<(usize, Rect)>, Option<Rect>) {
        let chrome = self.chrome();
        let bar = chrome.bookmarks_bar();
        if bar.h <= 0.0 {
            return (Vec::new(), None);
        }
        let s = chrome.s;
        let size = 12.0 * s;
        let fonts = &self.engine.fonts;
        let more_w = 28.0 * s;
        let mut x = 8.0 * s;
        let mut out = Vec::new();
        for (i, b) in self.bookmarks.items.iter().enumerate() {
            let label: String = b.label().chars().take(28).collect();
            let w = (fonts.measure(self.ui_font, size, &label) + 34.0 * s).min(200.0 * s);
            if x + w > bar.right() - more_w - 8.0 * s {
                return (out, Some(Rect::new(bar.right() - more_w - 6.0 * s, bar.y + 3.0 * s, more_w, bar.h - 6.0 * s)));
            }
            out.push((i, Rect::new(x, bar.y + 3.0 * s, w, bar.h - 6.0 * s)));
            x += w + 4.0 * s;
        }
        (out, None)
    }

    fn draw_bookmarks_bar(&mut self) {
        let chrome = self.chrome();
        let bar = chrome.bookmarks_bar();
        if bar.h <= 0.0 {
            return;
        }
        let p = *pal();
        let s = chrome.s;
        self.canvas.fill_rect(bar, p.chrome_bg);
        self.canvas.fill_rect(Rect::new(0.0, bar.bottom() - 1.0, bar.w, 1.0), p.separator);
        let fonts = self.engine.fonts.clone();
        let size = 12.0 * s;
        let (items, more) = self.bookmark_bar_items();
        if items.is_empty() && more.is_none() {
            let baseline = baseline_in(&fonts, self.ui_font, size, bar);
            self.canvas.draw_text(&fonts, self.ui_font, size, "Bookmarks appear here — press Ctrl+D on a page to add one.", 12.0 * s, baseline, p.text_muted);
            return;
        }
        for (i, r) in items {
            let b = &self.bookmarks.items[i];
            if self.hover_bookmark == Some(i) {
                self.canvas.fill_rounded_rect(r, 4.0 * s, p.hover_bg);
            }
            let icon = Rect::new(r.x + 6.0 * s, r.y + (r.h - 14.0 * s) / 2.0, 14.0 * s, 14.0 * s);
            self.canvas.fill_rounded_rect(icon, 7.0 * s, p.text_muted.with_alpha(60));
            let host = rabbithole_engine::net::Url::parse(&b.url).map(|u| u.host).unwrap_or_default();
            let letter = host.trim_start_matches("www.").chars().next().unwrap_or('★').to_ascii_uppercase().to_string();
            draw_centered(&mut self.canvas, &fonts, self.ui_font_bold, 8.5 * s, &letter, icon, p.text);
            let baseline = baseline_in(&fonts, self.ui_font, size, r);
            let label = ellipsize(&fonts, self.ui_font, size, b.label(), r.w - 30.0 * s);
            self.canvas.draw_text(&fonts, self.ui_font, size, &label, icon.right() + 6.0 * s, baseline, p.text);
        }
        if let Some(m) = more {
            draw_centered(&mut self.canvas, &fonts, self.ui_font, 14.0 * s, "»", m, p.text_muted);
        }
    }

    fn draw_find_bar(&mut self) {
        let chrome = self.chrome();
        if !chrome.find_open {
            return;
        }
        let p = *pal();
        let bar = chrome.find_bar();
        let s = chrome.s;
        self.canvas.fill_rect(bar, p.chrome_bg);
        self.canvas.fill_rect(Rect::new(0.0, bar.bottom() - 1.0, bar.w, 1.0), p.separator);
        let fonts = self.engine.fonts.clone();
        let (text, caret, sel, n, cur) = self
            .tab()
            .map(|t| (t.find.field.text.clone(), t.find.field.caret, t.find.field.selection(), t.find.count, t.find.current))
            .unwrap_or_default();
        let focused = self.ui_focus == UiFocus::Find;
        let view = FieldView { composed: self.composed_in(UiFocus::Find), ..FieldView::new(chrome.find_field(), &text, caret, if focused { sel } else { None }, focused, "Find in page") };
        draw_field(&mut self.canvas, &fonts, self.ui_font, s, &view);
        if !text.is_empty() && n == 0 {
            // No match: a red border makes it obvious.
            self.canvas.stroke_rect(chrome.find_field(), [2.0; 4], [p.insecure; 4], [0; 4], chrome::RADIUS * s);
        }
        draw_button(&mut self.canvas, &fonts, self.ui_font, s, chrome.find_button(0), "▲", n > 0, false, None);
        draw_button(&mut self.canvas, &fonts, self.ui_font, s, chrome.find_button(1), "▼", n > 0, false, None);
        let (count, color) = if text.is_empty() {
            (if chrome.mobile { String::new() } else { "Enter: next   Shift+Enter: previous   Esc: close".to_string() }, p.text_muted)
        } else if n == 0 {
            ("No matches".to_string(), p.insecure)
        } else {
            (format!("{} of {}", cur + 1, n), p.text_muted)
        };
        let size = UI_FONT * s;
        let bx = chrome.find_count_x();
        let baseline = baseline_in(&fonts, self.ui_font, size, chrome.find_field());
        self.canvas.draw_text(&fonts, self.ui_font, size, &count, bx, baseline, color);
        draw_button(&mut self.canvas, &fonts, self.ui_font, s, chrome.find_close(), "×", true, false, None);
    }

    /// "Save as" prompt for a download.
    fn draw_prompt_bar(&mut self) {
        let chrome = self.chrome();
        if !chrome.prompt_open {
            return;
        }
        let p = *pal();
        let bar = chrome.prompt_bar();
        let s = chrome.s;
        self.canvas.fill_rect(bar, p.notice_bg);
        self.canvas.fill_rect(Rect::new(0.0, bar.bottom() - 1.0, bar.w, 1.0), p.separator);
        let fonts = self.engine.fonts.clone();
        let (field, ok, cancel) = chrome.prompt_controls();
        let size = UI_FONT * s;
        let label_area = if chrome.mobile { Rect::new(bar.x, bar.y, bar.w, field.y - bar.y) } else { bar };
        let baseline = baseline_in(&fonts, self.ui_font_bold, size, label_area);
        let from = self.save_prompt.as_ref().and_then(|pr| rabbithole_engine::net::Url::parse(&pr.url)).map(|u| u.host).unwrap_or_default();
        let label = if self.private_mobile() {
            format!("Keep in public Downloads?  {from}")
        } else {
            format!("Save from {from} as:")
        };
        let width = if chrome.mobile { bar.w - 24.0 * s } else { field.x - 20.0 * s };
        let title = ellipsize(&fonts, self.ui_font_bold, size, &label, width);
        self.canvas.draw_text(&fonts, self.ui_font_bold, size, &title, 12.0 * s, baseline, p.text);
        if let Some(pr) = &self.save_prompt {
            let focused = self.ui_focus == UiFocus::Prompt;
            let text = pr.field.text.clone();
            let view = FieldView { composed: self.composed_in(UiFocus::Prompt), ..FieldView::new(field, &text, pr.field.caret, if focused { pr.field.selection() } else { None }, focused, "") };
            draw_field(&mut self.canvas, &fonts, self.ui_font, s, &view);
        }
        for (r, label, primary) in [(ok, "Save", true), (cancel, "Cancel", false)] {
            self.canvas.fill_rounded_rect(r, 4.0 * s, if primary { p.accent } else { p.field_bg });
            self.canvas.stroke_rect(r, [1.0; 4], [p.separator; 4], [0; 4], 4.0 * s);
            draw_centered(&mut self.canvas, &fonts, self.ui_font, size, label, r, if primary { p.on_accent } else { p.text });
        }
    }

    /// Script dialogs (`alert`/`confirm`/`prompt`) and notices shown as
    /// banners at the top of the page area.
    /// The boxes of the toasts, top to bottom, at the top of the page area.
    pub(crate) fn toast_rects(&self, area: Rect) -> Vec<Rect> {
        let s = self.chrome().s;
        let h = chrome::TOAST_H * s;
        let w = (area.w - 32.0 * s).min(640.0 * s);
        let notice = self.overlay_bar(area).map(|b| b.bar).or_else(|| self.popup_bar(area).map(|b| b.0));
        let top = notice.map_or(area.y + 8.0 * s, |bar| bar.bottom() + 6.0 * s);
        (0..self.toasts.len()).map(|i| Rect::new(area.x + (area.w - w) / 2.0, top + i as f32 * (h + 6.0 * s), w, h)).collect()
    }

    fn draw_popup_bar(&mut self, area: Rect) {
        self.popup_notice_painted();
        if let Some(((bar, open), text)) = self.popup_bar(area).zip(self.popup_notice().map(|n| n.text())) {
            self.draw_notice(bar, bar, &text, open.map(|r| (r, "Open")).as_slice());
        }
        if let Some(notice) = self.overlay_bar(area) {
            let buttons: Vec<(Rect, &str)> = notice.buttons.iter().map(|(r, b)| (*r, b.label())).collect();
            self.draw_notice(notice.bar, notice.line, notice.text, &buttons);
        }
    }

    /// A notice over the page: its text in `line`, before the buttons there.
    fn draw_notice(&mut self, bar: Rect, line: Rect, text: &str, buttons: &[(Rect, &str)]) {
        let (s, p, size) = (self.chrome().s, *pal(), 13.0 * self.chrome().s);
        let fonts = self.engine.fonts.clone();
        self.canvas.fill_rounded_rect(Rect::new(bar.x + 1.0 * s, bar.y + 2.0 * s, bar.w, bar.h), 6.0 * s, p.shadow);
        self.canvas.fill_rounded_rect(bar, 6.0 * s, p.toast_bg);
        let end = buttons.iter().filter(|(r, _)| r.y < line.bottom()).map(|(r, _)| r.x).fold(line.right(), f32::min);
        let label = ellipsize(&fonts, self.ui_font, size, text, end - line.x - 20.0 * s);
        self.canvas.draw_text(&fonts, self.ui_font, size, &label, line.x + 12.0 * s, baseline_in(&fonts, self.ui_font, size, line), p.toast_fg);
        for &(r, action) in buttons {
            if r.x > bar.x { self.canvas.fill_rect(Rect::new(r.x, r.y + 7.0 * s, 1.0 * s, r.h - 14.0 * s), p.text_muted); }
            draw_centered(&mut self.canvas, &fonts, self.ui_font_bold, size, action, r, p.toast_fg);
        }
    }

    fn draw_toasts(&mut self, area: Rect) {
        if self.toasts.is_empty() {
            return;
        }
        let s = self.chrome().s;
        let fonts = self.engine.fonts.clone();
        let size = 13.0 * s;
        let texts: Vec<String> = self.toasts.iter().map(|(t, _)| t.clone()).collect();
        for (text, r) in texts.into_iter().zip(self.toast_rects(area)) {
            let w = r.w;
            self.canvas.fill_rounded_rect(Rect::new(r.x + 1.0 * s, r.y + 2.0 * s, r.w, r.h), 6.0 * s, pal().shadow);
            self.canvas.fill_rounded_rect(r, 6.0 * s, pal().toast_bg);
            let baseline = baseline_in(&fonts, self.ui_font, size, r);
            let label = ellipsize(&fonts, self.ui_font, size, &text, w - 24.0 * s);
            self.canvas.draw_text(&fonts, self.ui_font, size, &label, r.x + 12.0 * s, baseline, pal().toast_fg);
        }
    }

    fn draw_status_bar(&mut self) {
        let chrome = self.chrome();
        if chrome.fullscreen || chrome.status_bar().h <= 0.0 {
            return;
        }
        let p = *pal();
        let bar = chrome.status_bar();
        let s = chrome.s;
        self.canvas.fill_rect(bar, p.chrome_bg);
        self.canvas.fill_rect(Rect::new(0.0, bar.y, bar.w, 1.0), p.separator);
        let transient = self.status.as_ref().filter(|(_, t)| t.elapsed() < Duration::from_secs(4)).map(|(m, _)| m.clone());
        let loading = self.tab().and_then(|t| match (&t.loading, t.load_phase) {
            (Some(u), _) => Some(format!("Loading {u}…")),
            (None, Some(phase)) => Some(format!("{phase}…")),
            _ => None,
        });
        let hover_link = self.tab().and_then(|t| t.hover_link.as_ref()).map(|u| u.to_string());
        let tooltip = self.consent_tooltip().or_else(|| self.hover_button.map(|b| b.tooltip().to_string()));
        let hover_tab = self.hover_tab.and_then(|i| self.tabs.get(i)).filter(|_| self.tab_drag.is_none()).map(|t| match &t.current_url {
            Some(u) => format!("{} — {}", t.display_title(), u),
            None => t.display_title().to_string(),
        });
        let text = transient
            .or(hover_link)
            .or(tooltip)
            .or(hover_tab)
            .or_else(|| self.downloads.status_text())
            .or(loading)
            .or_else(|| (!self.settings.javascript).then(|| "JavaScript disabled".to_string()))
            .unwrap_or_default();
        let size = 12.0 * s;
        let fonts = self.engine.fonts.clone();
        let baseline = baseline_in(&fonts, self.ui_font, size, bar);
        // Right side: zoom level.
        let mut right = bar.right() - 8.0 * s;
        if let Some(z) = self.tab().map(|t| t.zoom).filter(|z| (z - 1.0).abs() > 0.01) {
            let label = format!("{}%", (z * 100.0).round());
            let w = fonts.measure(self.ui_font, size, &label);
            right -= w;
            self.canvas.draw_text(&fonts, self.ui_font, size, &label, right, baseline, p.text_muted);
            right -= 12.0 * s;
        }
        if text.is_empty() {
            return;
        }
        let label = ellipsize(&fonts, self.ui_font, size, &text, right - 16.0 * s);
        self.canvas.draw_text(&fonts, self.ui_font, size, &label, 8.0 * s, baseline, p.text);
    }

    /// The suggestion list's box (without its shadow).
    pub(crate) fn suggestions_box(&self) -> Option<Rect> {
        let s = self.chrome().s;
        let rects = self.suggestion_rects();
        let (first, last) = (rects.first()?, rects.last()?);
        Some(Rect::new(first.x, first.y - 4.0 * s, first.w, last.bottom() - first.y + 8.0 * s))
    }

    /// Every pixel the popups (suggestions, menus, dropdown, context menu)
    /// can touch right now, shadows included.
    pub(crate) fn popup_rects(&self) -> Vec<Rect> {
        let s = self.chrome().s;
        let mut out = Vec::new();
        if self.ui_focus == UiFocus::Url && !self.suggestions.is_empty() {
            if let Some(bg) = self.suggestions_box() {
                let sh = chrome::popup_shadow(bg, s);
                let (x, y) = (bg.x.min(sh.x), bg.y.min(sh.y));
                out.push(Rect::new(x, y, bg.right().max(sh.right()) - x, bg.bottom().max(sh.bottom()) - y));
            }
        }
        if let Some(m) = &self.dropdown {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            let embedded = m.embedded_select().is_some();
            #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
            let embedded = false;
            // An embedded select is drawn clipped to its box.
            out.push(if embedded { m.rect } else { m.paint_bounds(s) });
        }
        out.extend(self.menu.iter().chain(self.context_menu.iter()).map(|m| m.paint_bounds(s)));
        out
    }

    fn draw_popups(&mut self) {
        let chrome = self.chrome();
        let s = chrome.s;
        let p = *pal();
        let fonts = self.engine.fonts.clone();
        if self.ui_focus == UiFocus::Url && !self.suggestions.is_empty() {
            let rects = self.suggestion_rects();
            if let Some(bg) = self.suggestions_box() {
                self.canvas.fill_rounded_rect(chrome::popup_shadow(bg, s), 6.0 * s, p.shadow);
                self.canvas.fill_rounded_rect(bg, 6.0 * s, p.menu_bg);
                self.canvas.stroke_rect(bg, [1.0; 4], [p.separator; 4], [0; 4], 6.0 * s);
            }
            let size = UI_FONT * s;
            for (i, r) in rects.iter().enumerate() {
                if self.suggestion_sel == Some(i) {
                    self.canvas.fill_rounded_rect(Rect::new(r.x + 4.0 * s, r.y, r.w - 8.0 * s, r.h), 4.0 * s, p.hover_bg);
                }
                let sug = &self.suggestions[i];
                let baseline = baseline_in(&fonts, self.ui_font, size, *r);
                let icon = match sug.kind {
                    SuggestionKind::Search => "⌕",
                    SuggestionKind::Url => "→",
                    SuggestionKind::Bookmark => "★",
                    SuggestionKind::History => "◷",
                };
                let icon_color = if sug.kind == SuggestionKind::Bookmark { chrome::STAR } else { p.text_muted };
                let icon_rect = Rect::new(r.x + 8.0 * s, r.y, 22.0 * s, r.h);
                draw_centered(&mut self.canvas, &fonts, self.ui_font, 14.0 * s, icon, icon_rect, icon_color);
                let x0 = icon_rect.right() + 6.0 * s;
                self.canvas.push_clip(*r);
                match sug.kind {
                    SuggestionKind::Search | SuggestionKind::Url => {
                        let text = if sug.kind == SuggestionKind::Url { sug.url.clone() } else { sug.title.clone() };
                        let t = ellipsize(&fonts, self.ui_font, size, &text, r.right() - x0 - 8.0 * s);
                        self.canvas.draw_text(&fonts, self.ui_font, size, &t, x0, baseline, p.text);
                    }
                    _ => {
                        let title = if sug.title.trim().is_empty() { sug.url.clone() } else { sug.title.clone() };
                        let max_title = (r.w * 0.45).max(60.0);
                        let t = ellipsize(&fonts, self.ui_font, size, &title, max_title);
                        let tw = fonts.measure(self.ui_font, size, &t);
                        self.canvas.draw_text(&fonts, self.ui_font, size, &t, x0, baseline, p.text);
                        let ux = x0 + tw + 10.0 * s;
                        let u = ellipsize(&fonts, self.ui_font, size, &format!("— {}", sug.url), r.right() - ux - 8.0 * s);
                        self.canvas.draw_text(&fonts, self.ui_font, size, &u, ux, baseline, p.accent);
                    }
                }
                self.canvas.pop_clip();
            }
        }
        if let Some(m) = &self.dropdown {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            let native = m.embedded_select().is_none();
            #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
            let native = true;
            if native { m.draw(&mut self.canvas, &fonts, self.ui_font, self.ui_font_bold, s); }
        }
        if let Some(m) = &self.menu {
            m.draw(&mut self.canvas, &fonts, self.ui_font, self.ui_font_bold, s);
        }
        if let Some(m) = &self.context_menu {
            m.draw(&mut self.canvas, &fonts, self.ui_font, self.ui_font_bold, s);
        }
    }
}

/// The pixel rows of the loading line in the last paint, without and with it.
pub(crate) struct LineStrip {
    rows: std::ops::Range<usize>,
    width: usize,
    under: Vec<u32>,
    drawn: Vec<u32>,
}

/// Pixel rows of the bars drawn by `draw_toolbar`, kept between frames.
#[derive(Default)]
pub(crate) struct ToolbarCache {
    key: Option<u64>,
    bands: Vec<(usize, Vec<u32>)>,
}

impl ToolbarCache {
    /// Something other than the page changed: draw the bars again.
    pub(crate) fn invalidate(&mut self) {
        self.key = None;
    }

    /// Rows are saved (for tests).
    #[cfg(test)]
    pub(crate) fn holds(&self) -> bool {
        self.key.is_some()
    }

    /// Copy the saved rows back when they were drawn for `key`.
    fn restore(&self, canvas: &mut rabbithole_engine::gfx::Canvas, key: u64) -> bool {
        let w = canvas.width as usize;
        if self.key != Some(key) || self.bands.iter().any(|(y, rows)| (y * w + rows.len()) > canvas.data.len()) {
            return false;
        }
        for (y, rows) in &self.bands {
            canvas.data[y * w..y * w + rows.len()].copy_from_slice(rows);
        }
        true
    }

    /// Save the pixel rows entirely inside `rects`.
    fn store(&mut self, canvas: &rabbithole_engine::gfx::Canvas, key: u64, rects: &[Rect]) {
        let (w, h) = (canvas.width as usize, canvas.height as usize);
        self.bands.clear();
        for r in rects.iter().filter(|r| !r.is_empty()) {
            let y0 = (r.y.ceil().max(0.0) as usize).min(h);
            let y1 = (r.bottom().floor().max(0.0) as usize).min(h);
            if y1 > y0 {
                self.bands.push((y0, canvas.data[y0 * w..y1 * w].to_vec()));
            }
        }
        self.key = Some(key);
    }
}

/// Ask the UI thread for a redraw (from the present thread).
#[cfg(target_os = "android")]
fn redraw_soon() {
    super::android::wake(super::UserEvent::PresentDone);
}

/// The colour around the canvas in the window: the canvas' first pixel. With
/// the GPU the page area is not painted, so where it reaches the corner (a
/// fullscreen page) that pixel is an untouched one: use the page white.
fn window_bg(first: Option<u32>, on_gpu: bool, page_at_corner: bool) -> u32 {
    match first {
        Some(_) if on_gpu && page_at_corner => 0x00ff_ffff,
        Some(v) => v,
        None => 0,
    }
}

/// Clear the canvas to `bg` except the pixels `area` reaches when the page
/// paint is about to overwrite all of them (`covered`); otherwise clear
/// everything.
fn clear_outside_page(canvas: &mut rabbithole_engine::gfx::Canvas, area: Rect, bg: Color, covered: bool) {
    if !covered || area.is_empty() {
        canvas.clear(bg);
        return;
    }
    let (w, h) = (canvas.width as usize, canvas.height as usize);
    let v = bg.to_u32();
    let x0 = (area.x.floor().max(0.0) as usize).min(w);
    let y0 = (area.y.floor().max(0.0) as usize).min(h);
    let x1 = (area.right().ceil().max(0.0) as usize).min(w).max(x0);
    let y1 = (area.bottom().ceil().max(0.0) as usize).min(h).max(y0);
    canvas.data[..y0 * w].fill(v);
    for y in y0..y1 {
        canvas.data[y * w..y * w + x0].fill(v);
        canvas.data[y * w + x1..(y + 1) * w].fill(v);
    }
    canvas.data[y1 * w..h * w].fill(v);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_engine::gfx::Canvas;

    #[test]
    fn clear_keeps_only_the_covered_page_area() {
        let bg = Color::rgb(10, 20, 30);
        let mut c = Canvas::new(6, 8);
        c.data.fill(0x00ff_ffff);
        clear_outside_page(&mut c, Rect::new(1.0, 2.4, 3.0, 3.2), bg, true);
        let at = |x: usize, y: usize| c.data[y * 6 + x];
        // Rows 2..6 and columns 1..4 are the whole pixels the area reaches.
        assert_eq!(at(2, 2), 0x00ff_ffff);
        assert_eq!(at(3, 5), 0x00ff_ffff);
        assert_eq!(at(0, 3), bg.to_u32());
        assert_eq!(at(4, 3), bg.to_u32());
        assert_eq!(at(2, 1), bg.to_u32());
        assert_eq!(at(2, 6), bg.to_u32());
        // Not covered: everything is cleared.
        clear_outside_page(&mut c, Rect::new(1.0, 2.0, 3.0, 3.0), bg, false);
        assert!(c.data.iter().all(|p| *p == bg.to_u32()));
    }

    #[test]
    fn the_window_colour_is_not_taken_from_an_unpainted_page_corner() {
        // Chrome in the corner: its colour, with or without the GPU.
        assert_eq!(window_bg(Some(0x0012_3456), true, false), 0x0012_3456);
        assert_eq!(window_bg(Some(0x0012_3456), false, false), 0x0012_3456);
        // A fullscreen page in the corner: painted by the CPU it is read, left to the GPU it is white.
        assert_eq!(window_bg(Some(0x0012_3456), false, true), 0x0012_3456);
        assert_eq!(window_bg(Some(0), true, true), 0x00ff_ffff);
        assert_eq!(window_bg(None, true, true), 0);
    }

    #[test]
    fn toasts_expire_after_their_life_and_only_then() {
        let mut app = crate::gui::snapshots::headless_app("toast-expiry");
        app.push_toast("first".into());
        let t0 = std::time::Instant::now();
        app.push_toast("second".into());
        assert!(!app.drop_expired_toasts(t0 + super::super::TOAST_LIFE / 2), "still showing");
        assert_eq!(app.toasts.len(), 2);
        // Both were pushed before `t0 + life`; the first is the older one.
        app.toasts[0].1 = t0 - std::time::Duration::from_secs(1);
        assert!(app.drop_expired_toasts(t0 + super::super::TOAST_LIFE - std::time::Duration::from_millis(500)));
        assert_eq!(app.toasts.len(), 1, "only the one past its life went");
        assert!(app.drop_expired_toasts(t0 + super::super::TOAST_LIFE + std::time::Duration::from_secs(1)));
        assert!(app.toasts.is_empty());
        assert!(!app.drop_expired_toasts(t0), "nothing left to drop");
    }

    #[test]
    fn private_mobile_bars_survive_toolbar_reuse() {
        let _guard = crate::gui::snapshots::lock();
        let mut app = crate::gui::snapshots::headless_app("private-mobile-bars");
        app.force_mobile = true;
        app.windowless_size = winit::dpi::PhysicalSize::new(320, 480);
        app.canvas.resize(320, 480);
        app.ui_focus = UiFocus::Page;
        app.draw_toolbar();
        let normal = app.toolbar_key().unwrap();
        app.options.private = true;
        assert_ne!(app.toolbar_key(), Some(normal));
        for _ in 0..2 {
            app.canvas.data.fill(0);
            app.draw_toolbar();
            for y in [2, 478] {
                assert_eq!(app.canvas.data[320 * y], pal().private_bg.to_u32());
            }
            // The label beneath the tab counter is part of the cached bar.
            let r = app.chrome().button_rect(ToolButton::Tabs);
            let area = (r.bottom() as usize - 18)..(r.bottom() as usize - 2);
            assert!(area.into_iter().any(|y| {
                let row = &app.canvas.data[y * 320..][r.x.ceil() as usize..r.right().floor() as usize];
                row.iter().any(|&pixel| pixel != pal().private_bg.to_u32())
            }));
        }
    }

    #[test]
    fn toolbar_cache_restores_inner_rows_for_the_same_key_only() {
        let mut c = Canvas::new(4, 10);
        let mut cache = ToolbarCache::default();
        c.data.fill(7);
        // Rows 2.5..6.5: rows 3, 4, 5 are entirely inside.
        cache.store(&c, 11, &[Rect::new(0.0, 2.5, 4.0, 4.0), Rect::new(0.0, 0.0, 0.0, 0.0)]);
        c.data.fill(1);
        assert!(!cache.restore(&mut c, 12), "another key draws again");
        assert!(c.data.iter().all(|p| *p == 1));
        assert!(cache.restore(&mut c, 11));
        let at = |c: &Canvas, y: usize| c.data[y * 4];
        assert_eq!((at(&c, 2), at(&c, 3), at(&c, 5), at(&c, 6)), (1, 7, 7, 1));
        cache.invalidate();
        assert!(!cache.restore(&mut c, 11));
    }
}
