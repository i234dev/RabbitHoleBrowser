//! Load and layout time of a text-heavy page (run by hand:
//! `cargo test --test perf_inline_layout -- --ignored`).

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};
use std::time::Instant;

fn page(n: usize) -> String {
    let mut body = String::new();
    for i in 0..n {
        body.push_str(&format!(
            "<div class=a><p>Paragraph {i} with <b>bold</b>, <i>italic</i> and <span class=s>a longer run of ordinary words that wraps over several lines in the narrow column, \
             followed by <a href=#>a link</a> and some more text to break</span>.</p><div><p>Nested block {i} <span>with inline content</span> to lay out.</p></div></div>"
        ));
    }
    format!("<!doctype html><style>body {{ margin: 8px; font: 16px/1.4 sans-serif; width: 480px; }} .a {{ margin: 4px 0; padding: 2px; }} .s {{ color: #333; }}</style>{body}")
}

#[test]
#[ignore]
fn inline_layout_time() {
    let html = page(1500);
    let mut times = Vec::new();
    for _ in 0..7 {
        let mut e = Engine::new_bundled_fonts_only();
        let t = Instant::now();
        let _page = e.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
        times.push(t.elapsed().as_millis());
    }
    times.sort();
    assert_eq!(format!("PERF min {} median {} all {:?}", times[0], times[3], times), "");
}
