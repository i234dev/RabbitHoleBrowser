//! Last-resort screen for a returned startup error. A browser panic
//! exits the process instead: winit may already have lost this window.

use std::time::Duration;

use ndk::native_window::NativeWindow;
use rabbithole_gfx::{Canvas, Color, Family, FontContext};
use winit::platform::android::activity::InputStatus;
use winit::platform::android::activity::{AndroidApp, MainEvent, PollEvent};

pub fn show_error(app: &AndroidApp, error: &str) {
    let fonts = FontContext::new();
    let mut quit = false;
    // The failed startup may already have consumed InitWindow.
    let mut redraw = true;
    while !quit {
        let timeout = if redraw { Duration::ZERO } else { Duration::from_millis(500) };
        app.poll_events(Some(timeout), |event| match event {
            PollEvent::Main(MainEvent::Destroy) => quit = true,
            PollEvent::Main(MainEvent::InitWindow { .. })
            | PollEvent::Main(MainEvent::WindowResized { .. })
            | PollEvent::Main(MainEvent::RedrawNeeded { .. })
            | PollEvent::Main(MainEvent::ContentRectChanged { .. }) => redraw = true,
            PollEvent::Main(MainEvent::InputAvailable) => {
                if let Ok(mut iter) = app.input_events_iter() {
                    while iter.next(|_| InputStatus::Unhandled) {}
                }
            }
            _ => {}
        });
        if redraw && !quit {
            redraw = false;
            if let Some(window) = app.native_window() {
                draw(&window, app, &fonts, error);
            }
        }
    }
}

fn draw(window: &NativeWindow, app: &AndroidApp, fonts: &FontContext, error: &str) {
    let (w, h) = (window.width().max(1) as u32, window.height().max(1) as u32);
    let r = app.content_rect();
    let top = if r.bottom - r.top > 64 { r.top.max(0) as f32 } else { 0.0 };
    let scale = (w as f32 / 400.0).clamp(1.0, 4.0);
    let mut canvas = Canvas::new(w, h);
    canvas.clear(Color::rgb(0x20, 0x22, 0x28));
    let font = fonts.select(Family::Sans, 400, false);
    let bold = fonts.select(Family::Sans, 700, false);
    let margin = 16.0 * scale;
    let mut y = top + margin + 20.0 * scale;
    canvas.draw_text(fonts, bold, 20.0 * scale, "RabbitHole", margin, y, Color::rgb(0xff, 0xb0, 0x40));
    y += 32.0 * scale;
    let size = 14.0 * scale;
    let max_w = w as f32 - 2.0 * margin;
    for line in error.lines() {
        for piece in wrap(fonts, font, size, line, max_w) {
            canvas.draw_text(fonts, font, size, &piece, margin, y, Color::WHITE);
            y += size * 1.4;
            if y > h as f32 {
                break;
            }
        }
    }
    y += size;
    canvas.draw_text(fonts, font, size, "Details: adb logcat -s RabbitHole", margin, y, Color::rgb(0xa0, 0xa0, 0xa0));

    let _ = window.set_buffers_geometry(w as i32, h as i32, Some(ndk::hardware_buffer_format::HardwareBufferFormat::R8G8B8X8_UNORM));
    let Ok(mut buffer) = window.lock(None) else { return };
    let bw = buffer.width();
    let Some(lines) = buffer.lines() else { return };
    for (row, out) in lines.enumerate().take(h as usize) {
        let src = &canvas.data[row * w as usize..(row + 1) * w as usize];
        for (i, px) in src.iter().enumerate().take(bw.min(out.len() / 4)) {
            let [b, g, r, _] = px.to_le_bytes();
            out[i * 4].write(r);
            out[i * 4 + 1].write(g);
            out[i * 4 + 2].write(b);
            out[i * 4 + 3].write(255);
        }
    }
    drop(buffer); // post before releasing the launch screen
    crate::gui::android::reveal_content();
}

/// Greedy word wrap (characters when a word is wider than the line).
fn wrap(fonts: &FontContext, font: rabbithole_gfx::FontId, size: f32, text: &str, max_w: f32) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if fonts.measure(font, size, &candidate) <= max_w {
            line = candidate;
            continue;
        }
        if !line.is_empty() {
            out.push(std::mem::take(&mut line));
        }
        let mut chunk = String::new();
        for c in word.chars() {
            chunk.push(c);
            if fonts.measure(font, size, &chunk) > max_w && chunk.chars().count() > 1 {
                chunk.pop();
                out.push(std::mem::take(&mut chunk));
                chunk.push(c);
            }
        }
        line = chunk;
    }
    out.push(line);
    out
}
