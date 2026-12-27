//! A canvas drawn while it is out of the document shows that drawing once it is
//! inserted.
use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

const WEBGL: &str = "const g = c.getContext('webgl'); g.clearColor(1, 0, 0, 1); g.clear(g.COLOR_BUFFER_BIT);";
const TWO_D: &str = "const g = c.getContext('2d'); g.fillStyle = 'red'; g.fillRect(0, 0, 50, 50);";

/// The pixel in the middle of a canvas that `paint` drew before `insert` put it
/// into the document.
fn shown(paint: &str, insert: &str) -> (u32, u32, u32) {
    let html = format!(
        "<!doctype html><style>body{{margin:0}}canvas{{display:block}}</style><body><script>\
         const c = document.createElement('canvas'); c.width = c.height = 50; {paint} window.done = false; {insert}</script>"
    );
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 400., height: 600. });
    let mut screen = Canvas::new(400, 600);
    engine.render_damage(&mut page, &mut screen);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut after = 0;
    while after < 25 {
        assert!(std::time::Instant::now() < deadline, "the canvas was not inserted");
        if engine.eval_in_page(&mut page, "done") == "true" {
            after += 1;
        }
        if engine.tick(&mut page).relayout {
            engine.render_damage(&mut page, &mut screen);
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    engine.render_damage(&mut page, &mut screen);
    let p = screen.data[25 * 400 + 25];
    (p >> 16 & 255, p >> 8 & 255, p & 255)
}

const AT_ONCE: &str = "document.body.appendChild(c); done = true;";
const LATER: &str = "setTimeout(() => { document.body.appendChild(c); done = true; }, 20);";

#[test]
fn a_canvas_inserted_in_the_task_that_drew_it_shows_its_picture() {
    for paint in [TWO_D, WEBGL] {
        assert_eq!(shown(paint, AT_ONCE), (255, 0, 0), "{paint}");
    }
}

#[test]
fn a_canvas_inserted_after_the_task_that_drew_it_shows_its_picture() {
    let pixels = [TWO_D, WEBGL].map(|paint| shown(paint, LATER));
    assert_eq!(pixels, [(255, 0, 0); 2], "2D and WebGL");
}

/// Red at the start, and `again` paints the same canvas green.
fn repaint(context: &str) -> (&'static str, &'static str) {
    if context == "2d" {
        (TWO_D, "{ const g = c.getContext('2d'); g.fillStyle = 'lime'; g.fillRect(0, 0, 50, 50); }")
    } else {
        (WEBGL, "{ const g = c.getContext('webgl'); g.clearColor(0, 1, 0, 1); g.clear(g.COLOR_BUFFER_BIT); }")
    }
}

#[test]
fn a_canvas_in_a_detached_subtree_shows_its_picture_once_the_subtree_is_inserted() {
    let trees = [
        "const top = document.createElement('div'); top.appendChild(document.createElement('div')).appendChild(c);",
        "const top = document.createElement('div'); top.attachShadow({mode: 'open'}).appendChild(c);",
        "const top = document.createDocumentFragment(); top.appendChild(c);",
    ];
    for context in ["2d", "webgl"] {
        let (paint, _) = repaint(context);
        for tree in trees {
            let script = format!("c.style.display = 'block'; {tree} setTimeout(() => {{ document.body.appendChild(top); done = true; }}, 20);");
            assert_eq!(shown(&format!("{{ {paint} }}"), &script), (255, 0, 0), "{context} {tree}");
        }
    }
}

#[test]
fn a_canvas_drawn_again_after_its_removal_shows_the_new_picture_once_inserted_again() {
    let pixels = ["2d", "webgl"].map(|context| {
        let (paint, again) = repaint(context);
        let script = format!(
            "setTimeout(() => {{ document.body.appendChild(c); \
             setTimeout(() => {{ c.remove(); \
             setTimeout(() => {{ {again} \
             setTimeout(() => {{ document.body.appendChild(c); done = true; }}, 20); }}, 20); }}, 20); }}, 20);"
        );
        shown(&format!("{{ {paint} }}"), &script)
    });
    assert_eq!(pixels, [(0, 255, 0); 2], "2D and WebGL");
}

#[test]
fn a_canvas_drawn_in_another_document_shows_its_picture_once_adopted() {
    let script = "const other = document.implementation.createHTMLDocument(''); other.body.appendChild(c); \
                  setTimeout(() => { document.body.appendChild(c); done = true; }, 20);";
    let pixels = ["2d", "webgl"].map(|context| shown(&format!("{{ {} }}", repaint(context).0), script));
    assert_eq!(pixels, [(255, 0, 0); 2], "2D and WebGL");
}

#[test]
fn a_drawn_canvas_that_is_never_inserted_stays_out_of_the_page() {
    for context in ["2d", "webgl"] {
        let (paint, _) = repaint(context);
        let script = "const kept = c; const box = document.createElement('div'); box.appendChild(c); \
                      setTimeout(() => { const other = document.createElement('canvas'); other.width = other.height = 50; document.body.appendChild(other); done = true; }, 20);";
        assert_eq!(shown(&format!("{{ {paint} }}"), script), (255, 255, 255), "{context}");
    }
}

/// `script` runs with `f`, a same-origin frame at the top left of the page, and
/// `c`, red, made by the page: the pixel in the middle of `c`'s 50 by 50.
fn in_a_frame(paint: &str, script: &str) -> (u32, u32, u32) {
    let frame = "const f = document.createElement('iframe'); f.style = 'border:0;display:block;width:100px;height:100px'; document.body.appendChild(f); \
                 const d = f.contentDocument; d.body.style.margin = 0; c.style.display = 'block';";
    shown(paint, &format!("{frame} setTimeout(() => {{ {script} }}, 20);"))
}

#[test]
fn a_canvas_adopted_into_the_document_of_a_frame_is_shown_there() {
    for context in ["2d", "webgl"] {
        let (paint, again) = repaint(context);
        let paint = format!("{{ {paint} }}");
        assert_eq!(in_a_frame(&paint, "d.body.appendChild(c); done = true;"), (255, 0, 0), "{context}, drawn before");
        assert_eq!(in_a_frame(&paint, &format!("d.body.appendChild(c); setTimeout(() => {{ {again} done = true; }}, 20);")), (0, 255, 0), "{context}, drawn after");
    }
    let moved = "document.body.insertBefore(c, f); setTimeout(() => { d.body.appendChild(c); done = true; }, 20);";
    assert_eq!(in_a_frame(&format!("{{ {TWO_D} }}"), moved), (255, 0, 0), "shown in the page before");
}

#[test]
fn a_canvas_a_frame_drew_is_shown_in_the_page_that_adopts_it() {
    for context in ["2d", "webgl"] {
        let (paint, again) = repaint(context);
        let made = format!("{{ const c = f.contentDocument.createElement('canvas'); c.width = c.height = 50; c.style.display = 'block'; {{ {paint} }}");
        assert_eq!(in_a_frame("", &format!("{made} document.body.insertBefore(c, f); done = true; }}")), (255, 0, 0), "{context}, drawn before");
        assert_eq!(in_a_frame("", &format!("{made} document.body.insertBefore(c, f); setTimeout(() => {{ {again} done = true; }}, 20); }}")), (0, 255, 0), "{context}, drawn after");
    }
}
