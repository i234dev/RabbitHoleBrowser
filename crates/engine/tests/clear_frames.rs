//! A frame whose document has no background of its own shows the page under
//! it, and takes the pointer all the same.

use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

const BLUE_BOX: &str = "<body style='margin:0'><div id=box style='width:40px;height:40px;background:#00f'></div>";

fn load(body: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let html = format!("<!doctype html><style>html{{background:#fe0}}body{{margin:0}}iframe{{display:block;border:0;width:200px;height:100px}}</style>{body}");
    let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 200.0, height: 100.0 });
    settle(&engine, &mut page);
    (engine, page)
}

fn settle(engine: &Engine, page: &mut Page) {
    for _ in 0..500 {
        let busy = page.frames_loading();
        engine.tick(page);
        if !busy { break; }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    for _ in 0..3 { engine.tick(page); }
}

fn framed(inner: &str) -> String {
    format!("<iframe id=f srcdoc=\"{}\"></iframe>", inner.replace('"', "&quot;"))
}

/// The page's pixels at each point, as `#rrggbb`.
fn colors(engine: &Engine, page: &mut Page, points: &[(u32, u32)]) -> Vec<String> {
    let mut canvas = Canvas::new(200, 100);
    engine.present(page);
    engine.render(page, &mut canvas, 0.0, 0.0);
    points.iter().map(|&(x, y)| format!("#{:06x}", canvas.data[(y * 200 + x) as usize] & 0xff_ffff)).collect()
}

#[test]
fn the_page_shows_where_a_frame_paints_nothing() {
    let (inside, beside) = ((20, 20), (120, 60));
    for (body, expected) in [
        (framed(BLUE_BOX), ["#0000ff", "#ffee00"]),
        // The empty document a script fills in.
        ("<iframe id=f></iframe><script>f.contentDocument.body.innerHTML = '<div style=\"position:absolute;left:0;top:0;width:40px;height:40px;background:#00f\"></div>'</script>".into(), ["#0000ff", "#ffee00"]),
        (framed("<body style='margin:0'><div style='width:40px;height:40px;background:rgba(0,0,0,.5)'></div>"), ["#7f7700", "#ffee00"]),
        (framed(&framed(BLUE_BOX).replace("<iframe", "<style>body{margin:0}iframe{border:0;display:block;height:90px}</style><iframe")), ["#0000ff", "#ffee00"]),
        // A background of its own, wherever it is given.
        (framed("<body style='background:#0f0'>"), ["#00ff00", "#00ff00"]),
        (framed("<style>html{background:#0f0}</style>"), ["#00ff00", "#00ff00"]),
        (framed("<body style='background:linear-gradient(#0f0,#0f0)'>"), ["#00ff00", "#00ff00"]),
        // Another color scheme than the element's.
        (format!("<style>iframe{{color-scheme:dark}}</style>{}", framed(BLUE_BOX)), ["#0000ff", "#ffffff"]),
    ] {
        let (engine, mut page) = load(&body);
        let got = colors(&engine, &mut page, &[inside, beside]);
        // (Two passes may round a translucent color by one.)
        let near = |a: &str, b: &str| (1..7).step_by(2).all(|i| {
            let v = |s: &str| i32::from_str_radix(&s[i..i + 2], 16).unwrap();
            (v(a) - v(b)).abs() <= 1
        });
        assert!(got.iter().zip(expected).all(|(a, b)| near(a, b)), "{got:?} for {expected:?}: {body}");
    }
}

#[test]
fn effects_on_the_element_apply_to_what_the_frame_paints() {
    let (engine, mut page) = load(&format!("<style>iframe{{opacity:.5}}</style>{}", framed(BLUE_BOX)));
    let got = colors(&engine, &mut page, &[(20, 20), (120, 60)]);
    assert_eq!(got[1], "#ffee00");
    assert!(got[0] == "#7f777f" || got[0] == "#807780" || got[0] == "#807780" || got[0] == "#7f7780" || got[0] == "#80777f", "{got:?}");
}

#[test]
fn a_change_in_a_clear_frame_repaints_what_a_full_paint_gives() {
    let (engine, mut page) = load(&framed(BLUE_BOX));
    let points: Vec<_> = (0..100).step_by(7).flat_map(|y| (0..200).step_by(9).map(move |x| (x, y))).collect();
    colors(&engine, &mut page, &points);
    for (step, inner) in [
        ("d.getElementById('box').style.cssText += ';margin-left:60px;background:rgba(255,0,0,.4)'", "<body style='margin:0'><div style='width:40px;height:40px;margin-left:60px;background:rgba(255,0,0,.4)'></div>"),
        ("d.body.style.background = '#0f0'", "<body style='margin:0;background:#0f0'><div style='width:40px;height:40px;margin-left:60px;background:rgba(255,0,0,.4)'></div>"),
        ("d.body.style.background = ''", "<body style='margin:0'><div style='width:40px;height:40px;margin-left:60px;background:rgba(255,0,0,.4)'></div>"),
        ("d.getElementById('box').remove()", "<body style='margin:0'>"),
    ] {
        engine.eval_in_page(&mut page, &format!("{{ const d = document.getElementById('f').contentDocument; {step} }}"));
        settle(&engine, &mut page);
        let (fresh_engine, mut fresh) = load(&framed(inner));
        assert_eq!(colors(&engine, &mut page, &points), colors(&fresh_engine, &mut fresh, &points), "{step}");
    }
}

#[test]
fn a_clear_frame_takes_the_pointer_in_its_whole_box() {
    let (engine, mut page) = load(&format!("<div style='position:absolute;left:0;top:0;width:200px;height:100px'>under</div><div style='position:relative'>{}</div>", framed(BLUE_BOX)));
    colors(&engine, &mut page, &[]);
    let frame = page.doc.element_by_id("f").unwrap();
    assert_eq!(page.node_at_viewport(120.0, 60.0), Some(frame));
}
