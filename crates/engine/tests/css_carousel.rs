//! CSS carousels (CSS Overflow 5 §3) and line clamping longhands.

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

#[test]
fn carousel_properties_and_selectors_parse() {
    let (e, mut page) = load("<!doctype html><style>#t { scroll-marker-group: before }</style><div id=t></div>");
    let js = "const d = document.getElementById('t'), c = getComputedStyle(d); \
        d.style.maxLines = '0'; d.style.scrollAxisLock = 'both'; d.style.lineClamp = 'no-ellipsis 10'; d.style.continue = 'auto'; \
        [c.scrollMarkerGroup, c.scrollTargetGroup, d.style.maxLines, d.style.scrollAxisLock, d.style.lineClamp, d.style.continue].join('|')";
    assert_eq!(eval(&e, &mut page, js), "before links|none|||10 no-ellipsis|");
    let js = "const ok = s => { try { document.querySelector(s); return 'y' } catch { return 'n' } }; \
        ['::scroll-button( up )', 'div::scroll-marker:target-current', '::column::scroll-marker:focus', '::scroll-button(north)', '::scroll-marker::before'].map(ok).join('') \
        + CSS.supports('selector(::scroll-button(*):disabled)')";
    assert_eq!(eval(&e, &mut page, js), "yyynntrue");
}

#[test]
fn setting_line_clamp_again_resets_its_longhands() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const d = document.getElementById('t'), v = () => getComputedStyle(d)['-webkit-line-clamp']; \
        const set = () => { d.style['-webkit-line-clamp'] = '1'; return v() }; \
        const out = [set()]; d.style['continue'] = 'discard'; out.push(v(), set(), d.style.cssText); out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "1||1|-webkit-line-clamp: 1;");
}

#[test]
fn scroll_markers_and_buttons_generate_boxes_with_states() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0 } #s { width: 100px; height: 100px; overflow: auto; scroll-marker-group: after } \
         #s::scroll-marker-group { display: flex; height: 20px } #s > div { height: 100px } \
         #s > div::scroll-marker { content: ''; width: 20px; height: 20px; background: red } \
         #s > div::scroll-marker:target-current { background: green } \
         #s::scroll-button(down) { content: 'd' }</style><div id=s><div></div><div></div></div>",
    );
    // The button, then the scroller, then the group of two markers.
    let js = "const s = document.getElementById('s'); const c = (x, y) => document.elementFromPoint(x, y)?.id || '-'; \
        const b = getComputedStyle(s, '::scroll-button(down)'), m = i => getComputedStyle(s.children[i], '::scroll-marker').backgroundColor; \
        const out = [s.getBoundingClientRect().top > 0, b.color, m(0), m(1)]; s.scrollTop = 100; out.push(m(0), m(1), getComputedStyle(s, '::scroll-button(down)').color); out.join('|')";
    assert_eq!(
        eval(&e, &mut page, js),
        "true|rgb(0, 0, 0)|rgb(0, 128, 0)|rgb(255, 0, 0)|rgb(255, 0, 0)|rgb(0, 128, 0)|rgba(16, 16, 16, 0.3)"
    );
}
