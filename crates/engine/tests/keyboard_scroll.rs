//! Keyboard scrolling: the scroll target (focused or last pressed
//! element), its scroll-container chain with `overscroll-behavior`, the
//! viewport, canceled keys, editable controls and smooth scrolling.

use rabbithole_engine::dom::NodeId;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Modifiers, Page, Viewport};

const PAGE: &str = r#"<!doctype html><html><head><style>
body { margin: 0 }
.outer { height: 400px; width: 1000px }
.content { height: 600px; width: 1200px }
#root { overflow: scroll; height: 600px; width: 800px }
#container { overflow: scroll }
#clip { overflow: clip }
#spacer { height: 3000px }
</style></head><body>
<div id=root>
  <div id=clip class=outer><div class=content></div></div>
  <div id=container class=outer><div class=content></div></div>
</div>
<input id=field value=text>
<div id=spacer></div>
</body></html>"#;

fn load(scripting: bool, html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = scripting;
    e.loader.load_scripts = scripting;
    e.loader.load_images = false;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (e, page)
}

fn id(page: &Page, id: &str) -> NodeId {
    page.doc.element_by_id(id).unwrap_or_else(|| panic!("no #{id}"))
}

fn offset(e: &Engine, page: &Page, node: &str) -> (f32, f32) {
    e.element_scroll(page, id(page, node)).unwrap().0
}

/// The largest vertical scroll offset of `node`.
fn max_y(e: &Engine, page: &Page, node: &str) -> f32 {
    let n = id(page, node);
    let size = e.element_scroll(page, n).unwrap().1;
    size.1 - page.layout.box_of(&page.doc, n).unwrap().padding_rect().h
}

fn press(e: &Engine, page: &mut Page, key: &str, times: usize) {
    for _ in 0..times {
        e.key_input(page, key, key, true, Modifiers::default());
        e.key_input(page, key, key, false, Modifiers::default());
    }
}

fn set(e: &Engine, page: &mut Page, node: &str, at: (f32, f32)) {
    let n = id(page, node);
    e.set_element_scroll(page, n, at.0, at.1);
}

#[test]
fn keys_scroll_the_pressed_container_and_chain_by_overscroll_behavior() {
    let (e, mut page) = load(false, PAGE);
    set(&e, &mut page, "root", (100.0, 100.0));
    // Press inside #container (at 0,0 of its own scroll range).
    e.pointer_down(&mut page, 200.0, 400.0, 0, Modifiers::default());
    e.pointer_up(&mut page, 200.0, 400.0, 0, Modifiers::default());
    // Up: #container cannot move up, so #root does.
    press(&e, &mut page, "ArrowUp", 1);
    assert_eq!(offset(&e, &page, "root"), (100.0, 60.0));
    assert_eq!(offset(&e, &page, "container"), (0.0, 0.0));
    // Down: #container itself scrolls.
    press(&e, &mut page, "ArrowDown", 2);
    assert_eq!(offset(&e, &page, "container"), (0.0, 80.0));
    // overscroll-behavior-y: none on #container stops the chain.
    let c = id(&page, "container");
    page.doc.set_attr(c, "style", Some("overscroll-behavior-y: none"));
    e.restyle(&mut page);
    set(&e, &mut page, "container", (0.0, 0.0));
    press(&e, &mut page, "ArrowUp", 3);
    assert_eq!(offset(&e, &page, "root"), (100.0, 60.0));
    // ...but not on the other axis.
    press(&e, &mut page, "ArrowLeft", 10);
    assert_eq!(offset(&e, &page, "root"), (0.0, 60.0));
    // `contain` stops it too; Home / End go to the edges.
    page.doc.set_attr(c, "style", Some("overscroll-behavior: contain"));
    e.restyle(&mut page);
    press(&e, &mut page, "End", 1);
    assert_eq!(offset(&e, &page, "container").1, max_y(&e, &page, "container"));
    press(&e, &mut page, "End", 1);
    assert_eq!(offset(&e, &page, "root").1, 60.0);
    assert_eq!(page.page_scroll, (0.0, 0.0));
}

#[test]
fn keys_scroll_the_viewport_without_a_target_and_spare_controls() {
    let (e, mut page) = load(false, PAGE);
    // Nothing pressed or focused: the viewport.
    press(&e, &mut page, "ArrowDown", 1);
    assert_eq!(page.page_scroll, (0.0, 40.0));
    press(&e, &mut page, "PageDown", 1);
    assert_eq!(page.page_scroll, (0.0, 40.0 + 560.0));
    press(&e, &mut page, " ", 1);
    assert_eq!(page.page_scroll.1, 40.0 + 2.0 * 560.0);
    e.key_input(&mut page, " ", "Space", true, Modifiers { shift: true, ..Default::default() });
    assert_eq!(page.page_scroll.1, 40.0 + 560.0);
    press(&e, &mut page, "End", 1);
    let max = page.content_height() - 600.0;
    assert_eq!(page.page_scroll.1, max);
    press(&e, &mut page, "Home", 1);
    assert_eq!(page.page_scroll.1, 0.0);
    // Pressing in an element that does not scroll (overflow: clip) also
    // reaches the viewport... after #root, which scrolls.
    e.pointer_down(&mut page, 100.0, 100.0, 0, Modifiers::default());
    press(&e, &mut page, "ArrowDown", 1);
    assert_eq!(offset(&e, &page, "root").1, 40.0);
    assert_eq!(page.page_scroll.1, 0.0);
    // A focused text field keeps its keys.
    let f = id(&page, "field");
    e.focus_element(&mut page, Some(f));
    press(&e, &mut page, "ArrowDown", 1);
    press(&e, &mut page, "End", 1);
    assert_eq!(offset(&e, &page, "root").1, 40.0);
    assert_eq!(page.page_scroll.1, 0.0);
}

#[test]
fn canceled_keydown_does_not_scroll_and_smooth_scrolls_animate() {
    let html = PAGE.replace("<div id=spacer></div>", "<div id=spacer></div><script>addEventListener('keydown', e => { if (e.key == 'PageDown') e.preventDefault(); });</script>")
        .replace("#root { overflow: scroll;", "#root { scroll-behavior: smooth; overflow: scroll;");
    let (e, mut page) = load(true, &html);
    press(&e, &mut page, "PageDown", 1);
    assert_eq!(page.page_scroll, (0.0, 0.0));
    press(&e, &mut page, "ArrowDown", 1);
    assert_eq!(page.page_scroll, (0.0, 40.0));
    // #root scrolls smoothly: it gets there over a few frames.
    e.pointer_down(&mut page, 100.0, 100.0 - 40.0, 0, Modifiers::default());
    press(&e, &mut page, "End", 1);
    let first = offset(&e, &page, "root").1;
    let end = max_y(&e, &page, "root");
    assert!(first < end, "{first}");
    let reached_end = |page: &Page| (offset(&e, page, "root").1 - end).abs() < 0.001;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !reached_end(&page) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(16));
        e.tick(&mut page);
    }
    assert!(reached_end(&page), "expected {end}, got {}", offset(&e, &page, "root").1);
}

#[test]
fn a_container_clipping_the_key_axis_passes_the_scroll_on() {
    let html = r#"<!doctype html><html><head><style>
    body { margin: 0 }
    #parent { width: 200px; height: 200px; overflow: scroll }
    #parent > .content { width: 400px; height: 400px; display: flex }
    .scroller { width: 100px; height: 100px; flex-shrink: 0 }
    .content { width: 200px; height: 200px }
    #x { overflow-x: scroll; overflow-y: clip; overscroll-behavior-y: contain }
    </style></head><body>
    <div id=parent><div class=content><div id=x class=scroller><div class=content></div></div></div></div>
    </body></html>"#;
    let (e, mut page) = load(false, html);
    e.pointer_down(&mut page, 50.0, 50.0, 0, Modifiers::default());
    press(&e, &mut page, "ArrowDown", 1);
    assert_eq!(offset(&e, &page, "x"), (0.0, 0.0));
    assert_eq!(offset(&e, &page, "parent").1, 40.0);
    press(&e, &mut page, "ArrowRight", 1);
    assert_eq!(offset(&e, &page, "x").0, 40.0);
}
