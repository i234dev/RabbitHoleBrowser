//! Repainting only what changed in pages with 3D transforms: the pixels
//! must be those of a fresh paint, and an unchanged 3D box must not turn a
//! change elsewhere into a repaint of the page.

use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let page = engine.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (engine, page)
}

#[test]
fn a_page_with_a_3d_box_repaints_only_what_changed() {
    let (engine, mut page) = load("<!doctype html><body style='margin:0'><div style='width:600px;height:200px;overflow:hidden;perspective:900px'>
        <div style='width:200px;height:180px;background:#48c;transform:rotateY(35deg)'>one</div></div><p id=t style='margin:40px 0 0;height:20px'>text</p></body>");
    let _ = engine.tick(&mut page);
    engine.flush_display_list(&mut page);
    let _ = engine.paint_damage_since(&mut page, (0.0, 0.0));
    engine.mark_painted(&mut page, (0.0, 0.0));
    engine.eval_in_page(&mut page, "document.getElementById('t').textContent = 'other'; 1");
    let _ = engine.tick(&mut page);
    engine.flush_display_list(&mut page);
    let d = engine.paint_damage_since(&mut page, (0.0, 0.0)).expect("bounded");
    assert!(!d.is_empty() && d.iter().all(|r| r.y >= 210.0 && r.bottom() <= 280.0), "{d:?}");
}

struct Rng(u64);
impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn pick<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[self.next(v.len())]
    }
}

const TRANSFORMS: [&str; 10] = ["none", "rotateY(35deg)", "rotateX(-50deg)", "rotateY(160deg)", "translateZ(80px)", "translate3d(20px, 5px, -90px) rotateY(20deg)",
    "rotate3d(1, 1, 0, 40deg)", "scale3d(1.2, .8, 1)", "rotateY(90deg)", "translateZ(700px) rotateY(10deg)"];

fn style(r: &mut Rng) -> String {
    let mut s = format!("transform: {};", r.pick(&TRANSFORMS));
    s += r.pick(&["", "", "opacity: .5;", "filter: blur(2px);", "overflow: hidden;", "border-radius: 20px;", "mix-blend-mode: multiply;"]);
    s += r.pick(&["", "", "backface-visibility: hidden;", "transform-style: preserve-3d;", "transform-origin: 0 0;", "perspective: 200px;", "z-index: 3; position: relative;"]);
    s += r.pick(&["background: #c43;", "background: linear-gradient(#0a0, #00a);", "background: #2c8; box-shadow: 0 0 6px #000;"]);
    s
}

/// Random scenes and changes. After each one the canvas brought up to date
/// by its damage equals the same page painted whole.
#[test]
fn repainting_the_damage_of_random_3d_scenes_equals_a_fresh_paint() {
    let seeds: u64 = std::env::var("RH_FUZZ_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
    let (mut partial, mut steps) = (0, 0);
    for seed in 1..=seeds {
        let mut r = Rng(0x9e37_79b9_7f4a_7c15 ^ seed.wrapping_mul(0x1234_5678_9abc));
        let mut html = String::from("<!doctype html><style>body{margin:0;background:#eee;font:14px sans-serif}.row{height:150px;padding:10px;display:flex;gap:14px}.card{width:120px;height:120px}.in{width:60px;height:40px}</style><body>");
        for row in 0..3 {
            html += &format!("<div class=row id=r{row} style='perspective:{}px;overflow:{}'>", [300, 700, 1200][r.next(3)], r.pick(&["visible", "hidden"]));
            for card in 0..5 {
                html += &format!("<div class=card id=c{row}{card} style='{}'>t{card}<div class=in id=i{row}{card} style='{}'>in</div>", style(&mut r), style(&mut r));
                if card == 2 {
                    html += &format!("<canvas id=v{row} width=30 height=20></canvas>");
                }
                html += "</div>";
            }
            html += "</div>";
        }
        html += "<p id=t>text</p></body>";
        let (engine, mut page) = load(&html);
        let scale = [1.0f32, 1.5, 2.0][(seed % 3) as usize];
        let (w, h) = ((800.0 * scale) as u32, (600.0 * scale) as u32);
        let mut canvas = Canvas::new(w, h);
        engine.render_damage_scaled(&mut page, &mut canvas, scale);
        for step in 0..14 {
            let (row, card) = (r.next(3), r.next(5));
            let at = |k: &str| format!("document.getElementById('{k}{row}{card}')");
            let js = match r.next(9) {
                0 | 1 => format!("{}.style.cssText = \"{}\"", at("c"), style(&mut r)),
                2 => format!("{}.style.cssText = \"{}\"", at("i"), style(&mut r)),
                3 => format!("{}.firstChild.data = 'n{step}'", at("c")),
                4 => format!("document.getElementById('v{row}').getContext('2d').fillRect({}, 2, 9, 9)", r.next(20)),
                5 => format!("document.getElementById('r{row}').style.perspective = '{}px'", [250, 500, 900][r.next(3)]),
                6 => format!("document.getElementById('r{row}').style.perspectiveOrigin = '{}% 20%'", r.next(100)),
                7 => format!("{{ const e = {}; e.parentNode.appendChild(e) }}", at("c")),
                _ => format!("document.getElementById('t').textContent = 'step {step}'; document.getElementById('r{row}').style.paddingLeft = '{}px'", r.next(30)),
            };
            engine.eval_in_page(&mut page, &format!("{js}; 1"));
            let _ = engine.tick(&mut page);
            let damage = engine.render_damage_scaled(&mut page, &mut canvas, scale);
            steps += 1;
            partial += usize::from(!damage.iter().any(|d| d.w >= w as f32 && d.h >= h as f32));
            let mut fresh = Canvas::new(w, h);
            engine.render_scaled(&page, &mut fresh, 0.0, 0.0, scale);
            let differ = canvas.data.iter().zip(&fresh.data).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| (i as u32 % w, i as u32 / w)).collect::<Vec<_>>();
            assert!(differ.is_empty(), "seed {seed} step {step} at {scale}: {} pixels differ, first {:?}, damage {damage:?}\n{js}", differ.len(), &differ[..differ.len().min(3)]);
        }
    }
    // (Without bounds for 3D boxes every step repaints everything; with them
    // only those of scenes that have a plane behind the viewer.)
    assert!(partial * 6 > steps, "only {partial} of {steps} changes were repainted in part");
}
