//! CSS Containment 2/3: size containment, `content-visibility` and the
//! events and animations that depend on them.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

const SIZES: &str = "[...document.querySelectorAll('.t')].map(t => t.offsetWidth + 'x' + t.offsetHeight).join(' ')";

#[test]
fn a_size_contained_grid_keeps_the_size_of_its_explicit_tracks() {
    let (e, mut page) = load(
        "<!doctype html><style>.t { display: inline-grid; contain: size; grid: 50px / 100px; vertical-align: top } i { width: 300px; height: 70px }</style>\
         <div class=t></div><div class=t><i></i></div><div class=t style='grid: auto / auto'><i></i></div>\
         <div class=t style='width: min-content; grid: minmax(40px, 60px) / minmax(50px, 100px)'><i></i></div>\
         <div class=t style='display: grid; width: 200px; grid: 20px 30px / 100px; padding: 2px'><i></i></div>",
    );
    assert_eq!(eval(&e, &mut page, SIZES), "100x50 100x50 0x0 50x60 204x54");
}

#[test]
fn inline_size_containment_applies_to_replaced_elements_in_every_writing_mode() {
    let (e, mut page) = load(
        "<!doctype html><style>.t { contain: inline-size; border: 0; vertical-align: top }</style>\
         <div><canvas class=t></canvas><object class=t data=\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='100' height='100'/%3E\"></object></div>\
         <div style='writing-mode: vertical-rl'><canvas class=t></canvas><iframe class=t></iframe></div>",
    );
    assert_eq!(eval(&e, &mut page, SIZES), "0x150 0x100 300x0 300x0");
}

#[test]
fn content_visibility_animates_as_visible_next_to_hidden() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t');\
        const at = (from, to, ms) => { const a = t.animate({contentVisibility: [from, to]}, {duration: 100, fill: 'both'}); a.pause(); a.currentTime = ms;\
          const v = getComputedStyle(t).contentVisibility; a.cancel(); return v; };\
        [at('visible', 'hidden', 90), at('visible', 'hidden', 100), at('hidden', 'visible', 10), at('hidden', 'hidden', 50), at('auto', 'visible', 30), at('auto', 'hidden', 90)].join()";
    assert_eq!(eval(&e, &mut page, js), "visible,hidden,visible,hidden,auto,auto");
}

#[test]
fn style_containment_scopes_the_quote_depth() {
    let (e, mut page) = load(
        "<!doctype html><style>div { quotes: 'A' 'Z' '1' '9'; font: 20px/1 monospace; width: max-content } div::before, span::before { content: open-quote } div::after { content: close-quote } span { contain: style }</style>\
         <div id=a><span></span></div><div id=b>A1Z</div><style>#b::before, #b::after { content: none }</style>",
    );
    assert_eq!(eval(&e, &mut page, "a.offsetWidth === b.offsetWidth ? 'same' : a.offsetWidth + ' ' + b.offsetWidth"), "same");
}
