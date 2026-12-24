//! A canvas that is on screen shows its picture, however it got there: the
//! engine may only put off the work for a canvas nobody can see.
use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

#[derive(Clone, Copy, Debug)]
enum Kind {
    WebGl,
    TwoD,
}

/// `body` holds (or `setup` creates) a canvas with id `c`; `reveal` is run
/// after the drawing ended.
struct Case {
    name: &'static str,
    body: &'static str,
    setup: &'static str,
    reveal: &'static str,
}

const PLAIN: &str = "<canvas id=c width=50 height=50></canvas>";

const fn case(name: &'static str, body: &'static str, reveal: &'static str) -> Case {
    Case { name, body, setup: "const c = document.getElementById('c');", reveal }
}

const CASES: &[Case] = &[
    case("plain", PLAIN, ""),
    case("in a fixed parent", "<div style='position:fixed;left:0;top:0'><canvas id=c width=50 height=50></canvas></div>", ""),
    case("fixed, under a page that does not scroll", "<style>html,body{height:100%;overflow:hidden}#c{position:fixed;inset:0}</style><canvas id=c width=50 height=50></canvas>", ""),
    case("in a transformed parent", "<div style='height:5000px'></div><div style='transform:translateY(-5000px)'><canvas id=c width=50 height=50></canvas></div>", ""),
    case("absolute inside a zero-height clipper that does not contain it", "<div style='height:0;overflow:hidden;margin-top:100px'><canvas id=c width=50 height=50 style='position:absolute;left:0;top:0'></canvas></div>", ""),
    case("absolute, two boxes inside a clipper that does not contain it", "<div style='height:0;overflow:hidden;margin-top:100px'><div style='overflow:hidden;height:0;margin-top:20px'><canvas id=c width=50 height=50 style='position:absolute;left:0;top:0'></canvas></div></div>", ""),
    case("fixed inside a zero-height clipper", "<div style='height:0;overflow:hidden'><canvas id=c width=50 height=50 style='position:fixed;left:0;top:0'></canvas></div>", ""),
    case("fixed inside a transformed box far down", "<div style='height:5000px'></div><div style='transform:translateY(-5000px);height:60px'><canvas id=c width=50 height=50 style='position:fixed;left:0;top:0'></canvas></div>", ""),
    case("static under a body of no height", "<style>body{height:0;overflow:hidden}</style><canvas id=c width=50 height=50></canvas>", ""),
    case("shown by display", "<canvas id=c width=50 height=50 style='display:none'></canvas>", "c.style.display = 'block'"),
    case("shown by an ancestor's display", "<div id=w style='display:none'><canvas id=c width=50 height=50></canvas></div>", "document.getElementById('w').style.display = 'block'"),
    case("shown by visibility", "<canvas id=c width=50 height=50 style='visibility:hidden'></canvas>", "c.style.visibility = 'visible'"),
    case("shown by an ancestor's visibility", "<div id=w style='visibility:hidden'><canvas id=c width=50 height=50></canvas></div>", "document.getElementById('w').style.visibility = 'visible'"),
    case("shown by an ancestor's content-visibility", "<div id=w style='content-visibility:hidden'><canvas id=c width=50 height=50></canvas></div>", "document.getElementById('w').style.contentVisibility = 'visible'"),
    case("in skipped content that comes near", "<div id=w style='position:relative;top:9000px;content-visibility:auto;contain-intrinsic-size:50px'><canvas id=c width=50 height=50></canvas></div>", "document.getElementById('w').style.top = '0'"),
    case("of no size at first", "<canvas id=c width=50 height=50 style='width:0;height:0'></canvas>", "c.style.width = c.style.height = '50px'"),
    case("in a clipper of no height that grows", "<div id=w style='height:0;overflow:hidden'><canvas id=c width=50 height=50></canvas></div>", "document.getElementById('w').style.height = '60px'"),
    case("brought back from far away", "<div id=w style='position:relative;left:9000px'><canvas id=c width=50 height=50></canvas></div>", "document.getElementById('w').style.left = '0'"),
];

/// A canvas drawn only while it is out of the document is never handed to the
/// engine (the script does not present a disconnected canvas), so it shows
/// nothing once inserted.
const DETACHED: Case = Case { name: "moved into the document later", body: "", setup: "const c = document.createElement('canvas'); c.id = 'c'; c.width = c.height = 50;", reveal: "document.body.appendChild(c)" };

/// Red at the end, drawn once or over several animation frames.
fn page(case: &Case, kind: Kind, frames: u32) -> String {
    let paint = match kind {
        Kind::WebGl => "const g = c.getContext('webgl'); const paint = v => { g.clearColor(v, 0, 0, 1); g.clear(g.COLOR_BUFFER_BIT); };",
        Kind::TwoD => "const g = c.getContext('2d'); const paint = v => { g.fillStyle = 'rgb(' + Math.round(v * 255) + ',0,0)'; g.fillRect(0, 0, c.width, c.height); };",
    };
    format!(
        "<!doctype html><style>body{{margin:0}}canvas{{display:block}}</style>{}<script>{}{paint}\
         window.frame = 0; const tick = () => {{ paint(++frame / {frames}); if (frame < {frames}) requestAnimationFrame(tick); }};\
         if ({frames} == 1) tick(); else requestAnimationFrame(tick);</script>",
        case.body, case.setup
    )
}

struct Shown {
    engine: Engine,
    page: Page,
    screen: Canvas,
}

impl Shown {
    fn step(&mut self) {
        if self.engine.tick(&mut self.page).relayout {
            self.engine.render_damage(&mut self.page, &mut self.screen);
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    fn pixel(&self) -> (u32, u32, u32) {
        let p = self.screen.data[25 * 400 + 25];
        (p >> 16 & 255, p >> 8 & 255, p & 255)
    }
}

fn failure(case: &Case, kind: Kind, frames: u32) -> Option<String> {
    let mut engine = Engine::new_bundled_fonts_only();
    let loaded = engine.load_html(&page(case, kind, frames), Url::parse("https://example.test/").unwrap(), Viewport { width: 400., height: 600. });
    let mut s = Shown { engine, page: loaded, screen: Canvas::new(400, 600) };
    s.engine.render_damage(&mut s.page, &mut s.screen);
    let want = frames.to_string();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while s.engine.eval_in_page(&mut s.page, "frame") != want {
        assert!(std::time::Instant::now() < deadline, "{}: the drawing did not end", case.name);
        s.step();
    }
    for _ in 0..3 {
        s.step();
    }
    if !case.reveal.is_empty() {
        let outcome = s.engine.eval_with_outcome(&mut s.page, &format!("{}; 0", case.reveal)).1;
        if outcome.relayout {
            s.engine.render_damage(&mut s.page, &mut s.screen);
        }
    }
    for _ in 0..25 {
        s.step();
    }
    let pixel = s.pixel();
    let near = s.page.doc.element_by_id("c").map(|c| s.page.canvas_near_viewport(c));
    (pixel != (255, 0, 0) || near != Some(true)).then(|| format!("{} ({kind:?}, {frames} frames): pixel {pixel:?}, in sight {near:?}", case.name))
}

#[test]
fn a_canvas_on_screen_shows_its_last_picture() {
    let mut failures = Vec::new();
    for case in CASES {
        for kind in [Kind::WebGl, Kind::TwoD] {
            for frames in [1, 10] {
                failures.extend(failure(case, kind, frames));
            }
        }
    }
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

#[test]
#[ignore = "known gap, older than deferred drawing: a canvas drawn only while detached is not presented"]
fn a_canvas_drawn_before_it_is_inserted_shows_its_picture() {
    let failures: Vec<String> = [Kind::WebGl, Kind::TwoD].into_iter().filter_map(|kind| failure(&DETACHED, kind, 1)).collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
