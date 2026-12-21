//! Cost of one animation tick with many animated elements or pseudo-elements
//! (run with --ignored --nocapture). Prints milliseconds per tick.
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};
use std::time::Instant;

fn per_tick(rules: &str, body: &str, idle: usize) -> f64 {
    let mut html = format!("<!doctype html><style>@keyframes pulse{{from{{color:rgb(0,0,0);opacity:.2}}to{{color:rgb(200,100,50);opacity:1}}}}{rules}</style>");
    html += body;
    for i in 0..idle {
        html += &format!("<p style='margin:0'>idle row {i} <b>x</b></p>");
    }
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    for _ in 0..5 {
        engine.tick(&mut page);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let n = 60;
    let start = Instant::now();
    for _ in 0..n {
        engine.tick(&mut page);
        std::thread::sleep(std::time::Duration::from_millis(17));
    }
    (start.elapsed().as_secs_f64() * 1000.0 - n as f64 * 17.0) / n as f64
}

#[test]
#[ignore]
fn animation_tick_cost() {
    let items: String = (0..300).map(|i| format!("<li class=a>item {i}</li>")).collect();
    let idle = per_tick("", &format!("<ul>{items}</ul>"), 600);
    let on_elements = per_tick("li.a{animation:pulse 2s infinite alternate}", &format!("<ul>{items}</ul>"), 600);
    println!("idle {idle:.3} ms/tick, 300 animated elements {on_elements:.3} ms/tick");
    {
        let on_before = per_tick("li.a::before{content:'';display:inline-block;width:6px;height:6px;background:currentcolor;animation:pulse 2s infinite alternate}", &format!("<ul>{items}</ul>"), 600);
        let on_marker = per_tick("li.a::marker{animation:pulse 2s infinite alternate}", &format!("<ul>{items}</ul>"), 600);
        println!("300 animated ::before {on_before:.3} ms/tick, 300 animated ::marker {on_marker:.3} ms/tick");
    }
}
