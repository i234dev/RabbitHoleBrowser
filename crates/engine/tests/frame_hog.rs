//! A frame whose scripts hog the content thread must not starve its parent:
//! after the first long tasks the frame's watchdog budget shrinks and its
//! ticks are spaced out, so the parent keeps running its own tasks (and the
//! embedder keeps getting turns for painting and input between ticks).

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::time::{Duration, Instant};

fn engine() -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e
}

fn load(engine: &Engine, html: &str) -> Page {
    let url = Url::parse("https://example.test/").unwrap();
    engine.load_html(html, url, Viewport { width: 800.0, height: 600.0 })
}

fn beats(engine: &Engine, page: &mut Page) -> u32 {
    engine.eval_in_page(page, "String(window.beats)").trim_matches(|c| c == '\'' || c == '"').parse().unwrap_or(0)
}

/// A sandboxed (opaque origin) frame busy-waits 3 s in an interval timer.
#[test]
fn a_hogging_cross_origin_frame_does_not_starve_the_parent() {
    let engine = engine();
    let child = r#"<script>setInterval(function () { var t = Date.now(); while (Date.now() - t < 3000); }, 10);</script>"#.replace('"', "&quot;");
    let html = format!(
        r#"<!doctype html><iframe sandbox="allow-scripts" srcdoc="{child}"></iframe>
        <script>window.beats = 0; setInterval(function () {{ window.beats++; }}, 20);</script>"#
    );
    let mut page = load(&engine, &html);
    let start = Instant::now();
    let mut late_worst = Duration::ZERO;
    let mut worst = Duration::ZERO;
    while start.elapsed() < Duration::from_secs(14) {
        let t = Instant::now();
        engine.tick(&mut page);
        let spent = t.elapsed();
        worst = worst.max(spent);
        if start.elapsed() > Duration::from_secs(10) {
            late_worst = late_worst.max(spent);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let beats = beats(&engine, &mut page);
    eprintln!("beats={beats} worst tick={worst:?} late worst tick={late_worst:?}");
    // Unthrottled, the frame's 3 s tasks leave the parent a handful of
    // timer runs in 14 s.
    assert!(beats >= 150, "the parent's timers starved: {beats} runs");
    // Once the frame's budget has shrunk, no tick holds the thread long.
    assert!(late_worst < Duration::from_millis(900), "a tick still blocked for {late_worst:?}");
}
