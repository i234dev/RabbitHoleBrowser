//! The viewport scrolls the overflow of a root in a vertical writing mode,
//! from the origin that mode sets (CSS Overflow 3 §2, CSSOM View §2):
//! `vertical-rl` documents scroll to negative `scrollX`.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(mode: &str) -> (Engine, Page) {
    let html = format!(
        r#"<!doctype html><html style="writing-mode: {mode}"><head><style>
body {{ margin: 0; width: 2000px; height: 1500px }}
#far {{ position: absolute; left: -300px; top: -300px; width: 50px; height: 50px }}
#mark, #end {{ width: 100px; height: 100px }}
#end {{ margin-block-start: 1800px }}
</style></head><body><div id=mark></div><div id=end></div><div id=far></div></body></html>"#
    );
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e.loader.load_images = false;
    let page = e.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

const SIZE: &str = "[document.documentElement.scrollWidth, document.documentElement.scrollHeight].join()";

fn scroll_to(e: &Engine, page: &mut Page, x: i32, y: i32) -> String {
    eval(e, page, &format!("scrollTo({x}, {y}); [scrollX, scrollY].join()"))
}

#[test]
fn vertical_rl_root_scrolls_leftwards() {
    let (e, mut page) = load("vertical-rl");
    assert_eq!(eval(&e, &mut page, SIZE), "2000,1500");
    assert_eq!(scroll_to(&e, &mut page, 100, 0), "0,0");
    assert_eq!(scroll_to(&e, &mut page, -500, 200), "-500,200");
    // The first box is at the right edge: scrolling left moves it right.
    let left = "document.getElementById('mark').getBoundingClientRect().left";
    assert_eq!(eval(&e, &mut page, left), "1200");
    assert_eq!(scroll_to(&e, &mut page, -5000, 5000), "-1200,900");
    assert_eq!(eval(&e, &mut page, "document.documentElement.scrollLeft = -40; scrollX"), "-40");
    assert_eq!(eval(&e, &mut page, "scrollBy(-10, 0); scrollX"), "-50");
    assert_eq!(eval(&e, &mut page, "document.getElementById('end').scrollIntoView(); scrollX"), "-1200");
}

#[test]
fn vertical_lr_root_scrolls_rightwards_and_down() {
    let (e, mut page) = load("vertical-lr");
    assert_eq!(eval(&e, &mut page, SIZE), "2000,1500");
    assert_eq!(scroll_to(&e, &mut page, -100, -100), "0,0");
    assert_eq!(scroll_to(&e, &mut page, 5000, 5000), "1200,900");
}

#[test]
fn horizontal_root_keeps_its_origin_at_the_top_left() {
    let (e, mut page) = load("horizontal-tb");
    assert_eq!(eval(&e, &mut page, SIZE), "2000,2000");
    assert_eq!(scroll_to(&e, &mut page, -500, -500), "0,0");
    assert_eq!(scroll_to(&e, &mut page, 5000, 5000), "1200,1400");
    assert_eq!(eval(&e, &mut page, "document.documentElement.scrollLeft = -40; scrollX"), "0");
}

#[test]
fn an_abspos_escaping_a_clipping_box_leftwards_can_be_scrolled_to() {
    let html = "<!doctype html><style>html { writing-mode: vertical-rl } body { margin: 0 }</style><div style='overflow: hidden; width: 100px; height: 100px'><div style='position: absolute; left: -2000px; top: 0; width: 50px; height: 50px'></div></div>";
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    let mut page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    assert_eq!(scroll_to(&e, &mut page, -100000, 0), "-2000,0");
}
