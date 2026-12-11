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

fn load(engine: &mut Engine, html: &str) -> Page {
    let url = Url::parse("https://example.test/").unwrap();
    engine.load_html(html, url, Viewport { width: 800.0, height: 600.0 })
}

fn counter(engine: &Engine, page: &mut Page, name: &str) -> u32 {
    engine.eval_in_page(page, name).trim_matches(['\'', '"']).parse().unwrap()
}

fn escape_attr(src: &str) -> String {
    src.replace('&', "&amp;").replace('"', "&quot;")
}

/// A sandboxed (opaque origin) frame busy-waits 3 s in an interval timer.
#[test]
fn a_hogging_cross_origin_frame_does_not_starve_the_parent() {
    let mut engine = engine();
    let grandchild = escape_attr(r#"<script>setInterval(() => top.postMessage("beat", "*"), 40);</script>"#);
    let child = escape_attr(&format!(
        r#"<iframe srcdoc="{grandchild}"></iframe>
        <script>setInterval(function () {{ var t = Date.now(); while (Date.now() - t < 3000); }}, 10);</script>"#
    ));
    let html = format!(
        r#"<!doctype html><iframe sandbox="allow-scripts" srcdoc="{child}"></iframe>
        <script>
        window.beats = 0;
        window.grandchildBeats = 0;
        setInterval(() => window.beats++, 20);
        addEventListener("message", event => {{ if (event.data === "beat") window.grandchildBeats++; }});
        </script>"#
    );
    let mut page = load(&mut engine, &html);
    let start = Instant::now();
    let mut late_worst = Duration::ZERO;
    let mut worst = Duration::ZERO;
    let mut ticks = 0;
    while start.elapsed() < Duration::from_secs(14) {
        let due = page.next_script_due().expect("the page has repeating timers");
        let wait_ms = due - engine.start.elapsed().as_secs_f64() * 1000.0;
        if wait_ms > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(wait_ms / 1000.0));
        }
        let t = Instant::now();
        engine.tick(&mut page);
        ticks += 1;
        let spent = t.elapsed();
        worst = worst.max(spent);
        if start.elapsed() > Duration::from_secs(10) {
            late_worst = late_worst.max(spent);
        }
    }
    let beats = counter(&engine, &mut page, "window.beats");
    let grandchild_beats = counter(&engine, &mut page, "window.grandchildBeats");
    eprintln!("beats={beats} grandchild beats={grandchild_beats} ticks={ticks} worst tick={worst:?} late worst tick={late_worst:?}");
    // Unthrottled, the frame's 3 s tasks leave the parent a handful of
    // timer runs in 14 s.
    assert!(beats >= 150, "the parent's timers starved: {beats} runs");
    assert!(grandchild_beats >= 80, "the grandchild's timers or messages starved: {grandchild_beats} runs");
    assert!(ticks < 1500, "an overdue task caused repeated wakeups: {ticks} ticks");
    // Once the frame's budget has shrunk, no tick holds the thread long.
    assert!(late_worst < Duration::from_millis(900), "a tick still blocked for {late_worst:?}");
}
