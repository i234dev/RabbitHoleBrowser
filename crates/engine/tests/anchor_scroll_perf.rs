//! Layout with many absolutely positioned boxes in scroll containers, with and
//! without a default anchor (scrollable containing block), relaid out in a loop.
//! Run on demand: `cargo test --release --test anchor_scroll_perf -- --ignored --nocapture`.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

fn run(label: &str, anchored: bool) {
    let mut html = String::from(
        "<!doctype html><style>
        .s { overflow:hidden; position:relative; width:200px; height:100px; }
        .a { anchor-name:--a; width:50px; height:20px }
        .t { position:absolute; inset:0; width:30px; height:10px }
        .p { position-anchor:--a }
        </style>",
    );
    for _ in 0..200 {
        html.push_str("<div class=s><div class=a></div>");
        for _ in 0..20 {
            html.push_str(if anchored { "<div class='t p'></div>" } else { "<div class=t></div>" });
        }
        html.push_str("<div style='height:300px;width:400px'></div></div>");
    }
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let mut page = e.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    let js = "const cs = document.querySelectorAll('.s'); const t0 = performance.now(); for (let k = 0; k < 20; k++) { for (const c of cs) { c.style.width = (k % 2 ? 200 : 210) + 'px'; } document.body.offsetHeight; } String(Math.round(performance.now() - t0))";
    let ms = e.eval_in_page(&mut page, js);
    println!("{label}: 20 relayouts {ms} ms");
}

#[test]
#[ignore]
fn scroll_container_abspos_layout_time() {
    run("plain abspos", false);
    run("default anchor", true);
}
