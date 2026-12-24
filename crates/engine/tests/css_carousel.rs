//! CSS carousels (CSS Overflow 5 §3) and line clamping longhands.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Modifiers, Page, Viewport};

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
    // The scroller, then the button, then the group of two markers.
    let js = "const s = document.getElementById('s'); const c = (x, y) => document.elementFromPoint(x, y)?.id || '-'; \
        const b = getComputedStyle(s, '::scroll-button(down)'), m = i => getComputedStyle(s.children[i], '::scroll-marker').backgroundColor; \
        const out = [s.getBoundingClientRect().top === 0, b.color, m(0), m(1)]; s.scrollTop = 100; out.push(m(0), m(1), getComputedStyle(s, '::scroll-button(down)').color); out.join('|')";
    assert_eq!(
        eval(&e, &mut page, js),
        "true|rgb(0, 0, 0)|rgb(0, 128, 0)|rgb(255, 0, 0)|rgb(255, 0, 0)|rgb(0, 128, 0)|rgba(16, 16, 16, 0.3)"
    );
}

fn click(e: &Engine, page: &mut Page, x: f32, y: f32) {
    e.pointer_down(page, x, y, 0, Modifiers::default());
    e.pointer_up(page, x, y, 0, Modifiers::default());
}

fn tab(e: &Engine, page: &mut Page) -> String {
    e.key_input(page, "Tab", "Tab", true, Modifiers::default());
    e.key_input(page, "Tab", "Tab", false, Modifiers::default());
    eval(e, page, "document.activeElement.id")
}

#[test]
fn activating_a_column_marker_moves_the_sequential_focus_start_to_the_column() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0 } #c { scroll-marker-group: before; overflow: hidden; columns: 3; column-fill: auto; height: 100px; line-height: 20px } \
         #c::scroll-marker-group { display: flex; height: 20px } \
         #c::column::scroll-marker { content: ''; width: 20px; height: 20px; margin-right: 5px; background: blue }</style>\
         <div id=c>\n <!-- 0 --><div tabindex=0 id=a style='height:100px'></div>\n <!-- 1 --><div tabindex=0 id=b style='height:100px'></div>\n <!-- 2 --><div tabindex=0 id=d>d</div></div>",
    );
    click(&e, &mut page, 55.0, 5.0);
    assert_eq!(tab(&e, &mut page), "d");
    click(&e, &mut page, 30.0, 5.0);
    assert_eq!(tab(&e, &mut page), "b");
}

#[test]
fn a_scrolled_into_view_target_keeps_its_column_marker_current() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0 } #c { width: 400px; height: 100px; columns: 2; column-gap: 0; overflow-x: auto; scroll-marker-group: after } \
         #c::scroll-marker-group { display: flex; height: 20px } \
         #c::column::scroll-marker { content: ''; width: 20px; height: 20px; background: rgb(255, 0, 0) } \
         #c::column::scroll-marker:target-current { background: rgb(0, 128, 0) }</style>\
         <div id=c><div style='height:100px'></div><div id=t style='height:100px; scroll-snap-align: center'></div><div style='height:100px'></div><div style='height:100px'></div></div>",
    );
    // The second column is within the scrollport already: scrolling to its
    // content moves nothing, yet makes its marker the current one.
    eval(&e, &mut page, "document.getElementById('t').scrollIntoView(); ''");
    let mut canvas = rabbithole_engine::gfx::Canvas::new(800, 600);
    e.render(&mut page, &mut canvas, 0.0, 0.0);
    let at = |x: usize| canvas.data[110 * 800 + x] & 0xffffff;
    assert_eq!((at(10), at(30)), (0xff0000, 0x008000));
}

#[test]
fn scroll_markers_follow_the_eventual_position_of_a_smooth_scroll() {
    let (e, mut page) = load(
        "<!doctype html><style>#s { height: 100px; width: 100px; overflow: auto; scroll-marker-group: before; scroll-behavior: smooth } \
         #s::scroll-marker-group { display: flex; height: 20px } #s > div { height: 100px } \
         #s > div::scroll-marker { content: ''; width: 10px; height: 10px; background: rgb(255, 0, 0) } \
         #s > div::scroll-marker:target-current { background: rgb(0, 128, 0) }</style><div id=s><div></div><div></div><div></div><div></div><div></div></div>",
    );
    // Nothing has moved yet: the markers already show where the scroll ends.
    let js = "const s = document.getElementById('s'); s.scrollTo({ top: 400 }); \
        [0, 3, 4].map(i => getComputedStyle(s.children[i], '::scroll-marker').backgroundColor).join('|')";
    assert_eq!(eval(&e, &mut page, js), "rgb(255, 0, 0)|rgb(255, 0, 0)|rgb(0, 128, 0)");
}

#[test]
fn skipped_contents_have_no_scroll_markers() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0 } #s { height: 100px; width: 100px; overflow: auto; scroll-marker-group: after } \
         #s::scroll-marker-group { display: flex; height: 20px } .i::scroll-marker { content: ''; width: 20px; height: 20px; background: blue }</style>\
         <div id=s><div style='content-visibility: hidden'><div class=i></div></div><div class=i></div></div>",
    );
    let mut canvas = rabbithole_engine::gfx::Canvas::new(800, 600);
    e.render(&mut page, &mut canvas, 0.0, 0.0);
    assert_eq!(canvas.data.iter().filter(|p| **p & 0xffffff == 0x0000ff).count(), 400);
}

#[test]
fn the_links_of_a_scroll_target_group_follow_the_scroll_position() {
    let (e, mut page) = load(
        "<!doctype html><style>nav { scroll-target-group: auto } a { color: rgb(255, 0, 0) } a:target-current { color: rgb(0, 128, 0) } \
         #s { height: 100px; overflow: auto } #s > div { height: 100px }</style>\
         <nav><a href=#x>x</a><a href=#y>y</a><a href=#z>z</a></nav><div id=s><div id=x></div><div id=y></div><div id=z></div></div>",
    );
    let js = "const s = document.getElementById('s'), l = [...document.querySelectorAll('a')]; \
        const v = () => (document.body.offsetHeight, l.map(a => getComputedStyle(a).color === 'rgb(0, 128, 0)' ? 'c' : a.matches(':target-before') ? 'b' : a.matches(':target-after') ? 'a' : '-').join('')); \
        const out = [v()]; s.scrollTop = 100; out.push(v()); \
        document.getElementById('z').scrollIntoView(); out.push(v()); l[0].href = '#z'; l[2].href = '#x'; out.push(v()); out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "caa|bca|bbc|caa");
}

#[test]
fn the_links_of_a_scroll_target_group_follow_a_page_that_scrolls_leftwards() {
    let (e, mut page) = load(
        "<!doctype html><style>html { writing-mode: vertical-rl } body { margin: 0 } nav { position: fixed; scroll-target-group: auto } a { color: rgb(255, 0, 0) } a:target-current { color: rgb(0, 128, 0) } \
         section { width: 800px; height: 100px }</style>\
         <nav><a href=#x>x</a><a href=#y>y</a><a href=#z>z</a></nav><section id=x></section><section id=y></section><section id=z></section>",
    );
    let js = "const l = [...document.querySelectorAll('a')]; \
        const v = () => (document.body.offsetHeight, l.map(a => getComputedStyle(a).color === 'rgb(0, 128, 0)' ? 'c' : a.matches(':target-before') ? 'b' : a.matches(':target-after') ? 'a' : '-').join('')); \
        const out = [v()]; scrollTo(-800, 0); out.push(v()); scrollTo(-1600, 0); out.push(v()); out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "caa|bca|bbc");
}

#[test]
fn a_scroll_marker_works_in_a_vertical_writing_mode() {
    let (e, mut page) = load(
        "<!doctype html><style>html { writing-mode: vertical-rl } body { margin: 0 } #s { width: 100px; height: 100px; overflow: auto; scroll-marker-group: after } \
         #s::scroll-marker-group { display: flex } #s > div { width: 100px } #s > div + div { width: 60px } \
         #s > div::scroll-marker { content: ''; width: 20px; height: 20px; background: red } \
         #s > div::scroll-marker:target-current { background: green }</style><div id=s><div id=a></div><div id=b></div><div id=c></div></div>",
    );
    let marker = rabbithole_css::PseudoElement::parse_carousel("::scroll-marker").unwrap();
    let js = "[s.scrollLeft, ...[...s.children].map(d => getComputedStyle(d, '::scroll-marker').backgroundColor === 'rgb(0, 128, 0)' ? 'c' : '-')].join('')";
    assert_eq!(eval(&e, &mut page, js), "0c--");
    let b = page.doc.element_by_id("b").unwrap();
    let r = page.layout.pseudo_box_rect(b, marker).unwrap();
    click(&e, &mut page, r.x + r.w / 2.0, r.y + r.h / 2.0);
    // The right side of the second box is at the right of the scrollport.
    assert_eq!(eval(&e, &mut page, js), "-100-c-");
}
