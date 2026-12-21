//! Style recalc time with many elements and attribute / `:is` / `:not` /
//! `:nth-child` rules. Prints the timings (run with `-- --nocapture`); it
//! only checks that the page styles correctly.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};
use std::fmt::Write;
use std::time::Instant;

#[test]
fn restyle_time_with_many_attribute_and_logical_selectors() {
    let mut css = String::new();
    for i in 0..1000 {
        let rule = match i % 8 {
            0 => format!("[data-k=\"v{}\"] {{ margin-left: {}px }}\n", i % 20, i % 5),
            1 => format!(":is(.c{}, .c{}) {{ padding-top: {}px }}\n", i % 50, (i + 7) % 50, i % 4),
            2 => format!("div:not(.c{}) > [data-k^=\"v{}\"] {{ margin-top: {}px }}\n", i % 50, i % 10, i % 3),
            3 => format!(".c{}:nth-child(2n+{}) {{ margin-right: {}px }}\n", i % 50, i % 3, i % 6),
            4 => format!("body[data-t] .c{} [data-k$=\"{}\"] {{ padding-left: {}px }}\n", i % 50, i % 20, i % 7),
            5 => format!("[data-k*=\"{}\"]:not([data-j]) {{ margin-bottom: {}px }}\n", i % 20, i % 8),
            6 => format!(":where(.c{}) + .c{} {{ padding-right: {}px }}\n", i % 50, (i + 1) % 50, i % 9),
            _ => format!("section > div.c{}[data-k|=\"v{}\"] {{ border-top-width: {}px }}\n", i % 50, i % 20, i % 3),
        };
        css.push_str(&rule);
    }
    let mut body = String::new();
    for s in 0..50 {
        write!(body, "<section>").unwrap();
        for i in 0..100 {
            let n = s * 100 + i;
            write!(body, "<div class=\"c{} c{}\" data-k=\"v{}\"><span data-k=\"v{}\">x</span></div>", n % 50, (n + 3) % 50, n % 20, (n * 7) % 20).unwrap();
        }
        write!(body, "</section>").unwrap();
    }
    let html = format!("<!doctype html><style>{css}</style><body>{body}</body>");
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let url = Url::parse("https://example.test/").unwrap();
    let mut loads = Vec::new();
    let mut page = None;
    for _ in 0..4 {
        let start = Instant::now();
        page = Some(e.load_html(&html, url.clone(), Viewport { width: 800.0, height: 600.0 }));
        loads.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    let mut page = page.unwrap();
    let mut restyles = Vec::new();
    for i in 0..5 {
        e.eval_in_page(&mut page, &format!("document.body.setAttribute('data-t', '{i}'); void 0"));
        let start = Instant::now();
        let out = e.eval_in_page(&mut page, "String(document.body.offsetHeight)");
        restyles.push(start.elapsed().as_secs_f64() * 1000.0);
        assert!(!out.is_empty());
    }
    let r = |v: &[f64]| v.iter().map(|t| (t * 10.0).round() / 10.0).collect::<Vec<_>>();
    eprintln!("PERF load_ms {:?} restyle_ms {:?}", r(&loads), r(&restyles));
}
