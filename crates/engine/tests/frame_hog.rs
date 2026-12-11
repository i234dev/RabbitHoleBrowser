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

fn timer_gaps(engine: &Engine, page: &mut Page) -> (f64, f64) {
    let gaps = engine.eval_in_page(page, "String(maxGap(beats)) + ',' + String(maxGap(grandchildBeats))");
    let (parent, grandchild) = gaps.trim_matches(['\'', '"']).split_once(',').unwrap();
    (parent.parse().unwrap(), grandchild.parse().unwrap())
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
        const beats = [];
        const grandchildBeats = [];
        setInterval(() => beats.push(performance.now()), 20);
        addEventListener("message", event => {{
            if (event.data === "beat") grandchildBeats.push(performance.now());
        }});
        function maxGap(times) {{
            let previous = window.measureFrom;
            let largest = 0;
            for (const time of times) {{
                if (time < window.measureFrom || time > window.measureUntil) continue;
                largest = Math.max(largest, time - previous);
                previous = time;
            }}
            // Count silence at both edges. An empty stream spans the entire window.
            return Math.max(largest, window.measureUntil - previous);
        }}
        </script>"#
    );
    let mut page = load(&mut engine, &html);
    let warmup = Duration::from_secs(10);
    let measurement = Duration::from_secs(4);
    let _ = engine.eval_in_page(&mut page, &format!(
        "window.measureFrom = performance.now() + {}; window.measureUntil = window.measureFrom + {};",
        warmup.as_millis(),
        measurement.as_millis()
    ));
    let start = Instant::now();
    let end = start + warmup + measurement;
    let mut late_worst = Duration::ZERO;
    let mut worst = Duration::ZERO;
    let mut ticks = 0;
    while let Some(remaining) = end.checked_duration_since(Instant::now()) {
        let due = page.next_script_due().expect("the page has repeating timers");
        let wait_ms = due - engine.start.elapsed().as_secs_f64() * 1000.0;
        if wait_ms > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(wait_ms / 1000.0).min(remaining));
        }
        if Instant::now() >= end {
            break;
        }
        let t = Instant::now();
        engine.tick(&mut page);
        ticks += 1;
        let spent = t.elapsed();
        worst = worst.max(spent);
        if start.elapsed() >= warmup {
            late_worst = late_worst.max(spent);
        }
    }
    let (parent_gap, grandchild_gap) = timer_gaps(&engine, &mut page);
    eprintln!("parent longest pause={parent_gap:.1} ms grandchild longest pause={grandchild_gap:.1} ms ticks={ticks} worst tick={worst:?} late worst tick={late_worst:?}");
    // Both streams should keep progressing after the iframe has been throttled.
    let limit = Duration::from_millis(900);
    assert!(parent_gap < limit.as_millis() as f64, "the parent's timers starved for {parent_gap:.1} ms");
    assert!(grandchild_gap < limit.as_millis() as f64, "the grandchild's timers or messages starved for {grandchild_gap:.1} ms");
    assert!(ticks < 1500, "an overdue task caused repeated wakeups: {ticks} ticks");
    assert!(late_worst < limit, "a tick still blocked for {late_worst:?}");
}
