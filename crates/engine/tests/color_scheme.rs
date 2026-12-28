//! The reader's preference for dark pages: media queries, `color-scheme`, its
//! `<meta>`, images and frames, and a change of it while the page is there.

use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(dark: bool, html: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    engine.set_prefers_dark(dark);
    let mut page = engine.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 200.0, height: 100.0 });
    settle(&engine, &mut page);
    (engine, page)
}

fn settle(engine: &Engine, page: &mut Page) {
    for _ in 0..500 {
        let busy = page.frames_loading() || page.images_in_flight() > 0;
        engine.tick(page);
        if !busy { break; }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    for _ in 0..3 { engine.tick(page); }
}

fn prefer(engine: &mut Engine, page: &mut Page, dark: bool) {
    engine.set_prefers_dark(dark);
    assert!(engine.update_color_scheme(page));
    assert!(!engine.update_color_scheme(page), "nothing left to change");
    settle(engine, page);
}

fn color(engine: &Engine, page: &mut Page, x: u32, y: u32) -> String {
    let mut canvas = Canvas::new(200, 100);
    engine.present(page);
    engine.render(page, &mut canvas, 0.0, 0.0);
    format!("#{:06x}", canvas.data[(y * 200 + x) as usize] & 0xff_ffff)
}

fn title(page: &Page) -> String {
    page.doc.title().unwrap_or_default()
}

#[test]
fn a_page_without_dark_support_stays_as_it_is() {
    for html in ["<!doctype html><p>text", "<!doctype html><meta name=color-scheme content=light><p>text", "<!doctype html><style>:root{color-scheme:light}</style><p>text",
        "<!doctype html><meta name=color-scheme content='light,dark'><p>text", "<!doctype html><style>:root{color-scheme:normal}</style>"] {
        let (engine, mut page) = load(true, html);
        assert_eq!(color(&engine, &mut page, 150, 80), "#ffffff", "{html}");
    }
}

#[test]
fn a_page_that_supports_both_takes_the_preferred_one() {
    for html in [
        "<!doctype html><meta name=color-scheme content='light dark'>",
        "<!doctype html><meta name=color-scheme content='dark light'>",
        "<!doctype html><meta name=color-scheme content='1 x'><meta name=Color-Scheme content='light dark'><meta name=color-scheme content=light>",
        "<!doctype html><style>:root{color-scheme:light dark}</style>",
        "<!doctype html><meta name=color-scheme content=light><style>:root{color-scheme:dark light}</style>",
        "<!doctype html><meta name=color-scheme content='light dark'><style>:root{all:initial}</style>",
    ] {
        for (dark, canvas) in [(false, "#ffffff"), (true, "#121212")] {
            let (engine, mut page) = load(dark, html);
            assert_eq!(color(&engine, &mut page, 150, 80), canvas, "{dark} {html}");
        }
    }
    let (engine, mut page) = load(false, "<!doctype html><meta name=color-scheme content=dark>");
    assert_eq!(color(&engine, &mut page, 150, 80), "#121212", "dark only");
}

#[test]
fn a_script_sets_the_meta() {
    let (engine, mut page) = load(true, "<!doctype html><head></head><body></body>");
    for (script, canvas) in [
        ("m = document.createElement('meta'); m.name = 'color-scheme'; m.content = 'light dark'; document.head.append(m)", "#121212"),
        ("m.content = 'light'", "#ffffff"),
        ("m.content = 'dark'", "#121212"),
        ("m.remove()", "#ffffff"),
    ] {
        engine.eval_in_page(&mut page, script);
        settle(&engine, &mut page);
        assert_eq!(color(&engine, &mut page, 150, 80), canvas, "{script}");
        engine.check_incremental(&mut page).unwrap();
    }
}

#[test]
fn a_change_reaches_styles_and_media_query_lists() {
    let html = "<!doctype html><style>body{background:#ffeedd}@media (prefers-color-scheme:dark){body{background:#112233}}</style><body><script>\
        var log = [], m = matchMedia('(prefers-color-scheme: dark)'), l = matchMedia('(prefers-color-scheme: light)');\
        function said(e) { log.push(e.matches); document.title = log.join() + ' ' + m.matches + ' ' + l.matches; }\
        addEventListener('resize', () => log.push('resize'));\
        m.addEventListener('change', said); l.onchange = said; document.title = m.matches + ' ' + l.matches;</script>";
    let (mut engine, mut page) = load(false, html);
    assert_eq!((title(&page).as_str(), color(&engine, &mut page, 150, 80).as_str()), ("false true", "#ffeedd"));
    prefer(&mut engine, &mut page, true);
    assert_eq!(color(&engine, &mut page, 150, 80), "#112233");
    let said = title(&page);
    assert!(said == "false,true true false" || said == "true,false true false", "{said}");
    engine.check_incremental(&mut page).unwrap();
    prefer(&mut engine, &mut page, false);
    assert_eq!(color(&engine, &mut page, 150, 80), "#ffeedd");
    assert!(title(&page).ends_with("false true"), "{}", title(&page));
}

/// The document of a frame sees the used scheme of its element, not what the
/// reader prefers: one in a light page stays light.
#[test]
fn a_frame_follows_its_element() {
    let inner = "<style>body{background:#ffeedd}@media (prefers-color-scheme:dark){body{background:#112233}}</style><body><script>\
        const m = matchMedia('(prefers-color-scheme: dark)'), say = () => parent.document.title += m.matches + ','; m.onchange = say; say()</script>";
    let page = |outer: &str| format!("<!doctype html><title></title><style>body{{margin:0}}iframe{{display:block;border:0;width:200px;height:100px}}{outer}</style><iframe id=f srcdoc=\"{inner}\"></iframe>");
    for (dark, outer, seen, expected) in [
        (true, "", "false", "#ffeedd"),
        (true, ":root{color-scheme:light dark}", "true", "#112233"),
        (false, ":root{color-scheme:light dark}", "false", "#ffeedd"),
        (false, "iframe{color-scheme:dark}", "true", "#112233"),
        (true, ":root{color-scheme:light dark}iframe{color-scheme:light}", "false", "#ffeedd"),
    ] {
        let (engine, mut page) = load(dark, &page(outer));
        assert_eq!((title(&page).trim_end_matches(','), color(&engine, &mut page, 150, 80).as_str()), (seen, expected), "{dark} {outer}");
    }
    let (mut engine, mut page) = load(false, &page(":root{color-scheme:light dark}"));
    prefer(&mut engine, &mut page, true);
    assert_eq!((title(&page).trim_end_matches(','), color(&engine, &mut page, 150, 80).as_str()), ("false,true", "#112233"));
    engine.eval_in_page(&mut page, "f.style.colorScheme = 'light'");
    settle(&engine, &mut page);
    assert_eq!((title(&page).trim_end_matches(','), color(&engine, &mut page, 150, 80).as_str()), ("false,true,false", "#ffeedd"));
}

#[test]
fn images_follow_the_preference_and_the_element() {
    let svg = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='50' height='50'%3E%3Cstyle%3Erect%7Bfill:%23ffeedd%7D@media (prefers-color-scheme:dark)%7Brect%7Bfill:%23112233%7D%7D%3C/style%3E%3Crect width='50' height='50'/%3E%3C/svg%3E";
    let plain = |fill: &str| format!("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='50' height='50'%3E%3Crect width='50' height='50' fill='%23{fill}'/%3E%3C/svg%3E");
    let html = format!("<!doctype html><style>:root{{color-scheme:light dark}}body{{margin:0}}img,div{{float:left;width:50px;height:50px}}</style>\
        <img src=\"{svg}\"><img src=\"{svg}\" style='color-scheme:light'><div style=\"background:url(&quot;{svg}&quot;)\"></div>\
        <picture><source media='(prefers-color-scheme: dark)' srcset=\"{}\"><img src=\"{}\"></picture>", plain("000088").replace(' ', "%20"), plain("ddddff"));
    let see = |engine: &Engine, page: &mut Page| [25, 75, 125, 175].map(|x| color(engine, page, x, 25));
    let (mut engine, mut page) = load(false, &html);
    assert_eq!(see(&engine, &mut page), ["#ffeedd", "#ffeedd", "#ffeedd", "#ddddff"]);
    prefer(&mut engine, &mut page, true);
    assert_eq!(see(&engine, &mut page), ["#112233", "#ffeedd", "#112233", "#000088"]);
    prefer(&mut engine, &mut page, false);
    assert_eq!(see(&engine, &mut page), ["#ffeedd", "#ffeedd", "#ffeedd", "#ddddff"]);
}

#[test]
fn native_controls_have_dark_colors() {
    let html = "<!doctype html><meta name=color-scheme content='light dark'><style>body{margin:0}*{border-radius:0}input,button{position:absolute;top:0;width:40px;height:40px;margin:0}</style>\
        <input style='left:0'><button style='left:50px'></button><input type=checkbox style='left:100px'><a href='#' style='position:absolute;top:60px'>x</a>";
    let see = |dark| {
        let (engine, mut page) = load(dark, html);
        let link = page.doc.descendants(rabbithole_engine::dom::Document::ROOT).find(|&n| page.doc.is_element(n, "a")).unwrap();
        let link = page.styles.get(link).unwrap().color;
        ([20, 70, 120].map(|x| color(&engine, &mut page, x, 20)), (link.r, link.g, link.b))
    };
    assert_eq!(see(false), (["#ffffff".into(), "#efefef".into(), "#ffffff".into()], (0, 0, 238)));
    assert_eq!(see(true), (["#3b3b3b".into(), "#6b6b6b".into(), "#3b3b3b".into()], (158, 158, 255)));
}

#[test]
fn the_initial_color_follows_the_meta_of_the_page() {
    let (_, page) = load(true, "<!doctype html><meta id=m name=color-scheme><p id=r style='color:CanvasText'><p id=i style='color:initial'><script>\
        const c = id => getComputedStyle(document.getElementById(id)).color, out = []; \
        for (const v of ['light', 'dark', 'light dark', 'light']) { m.setAttribute('content', v); out.push(c('i') == c('r') ? c('i').slice(4, 7) : 'differ'); } \
        document.title = out.join('|')</script>");
    assert_eq!(title(&page), "0, |255|255|0,");
}

/// (As in Chrome.) A document of another scheme than its frame is opaque, but
/// not the blank one a frame starts with, whatever scripts put in it.
#[test]
fn a_blank_frame_shows_the_page_whatever_its_scheme() {
    for (frame, script, expected) in [
        ("<iframe>", "", "#0000ff"),
        ("<iframe src=about:blank>", "", "#0000ff"),
        ("<iframe style='color-scheme:light'>", "", "#0000ff"),
        ("<iframe>", "d.body.textContent = 'x'", "#0000ff"),
        ("<iframe>", "d.write('x'); d.close()", "#ffffff"),
        ("<iframe>", "d.open(); d.close()", "#ffffff"),
        ("<iframe srcdoc=x>", "", "#ffffff"),
    ] {
        let (engine, mut page) = load(false, &format!("<!doctype html><style>:root{{color-scheme:dark}}body{{margin:0;background:#00f}}iframe{{display:block;border:0;width:200px;height:100px}}</style>\
            {frame}</iframe><script>const d = document.querySelector('iframe').contentDocument; {script}</script>"));
        assert_eq!(color(&engine, &mut page, 150, 80), expected, "{frame} {script}");
    }
}
