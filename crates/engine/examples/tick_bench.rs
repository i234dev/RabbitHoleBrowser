//! Content-thread cost of `Engine::tick` with muted looping autoplay
//! videos, in view and far off screen, plus a few timers.
//! `cargo run --release -p rabbithole-engine --example tick_bench -- <video.mp4>`
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};
use std::time::{Duration, Instant};

fn run(video: &str, offscreen: bool) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let mut html = String::from("<!doctype html><body style='margin:0'>");
    if offscreen {
        html.push_str("<div style='height:6000px'></div>");
    }
    for _ in 0..4 {
        html.push_str(&format!("<video muted loop autoplay playsinline width=320 height=240 src='{video}'></video>"));
    }
    html.push_str("<script>var n=0;setInterval(function(){n++},100);setInterval(function(){n++},250);setTimeout(function t(){n++;setTimeout(t,50)},50)</script>");
    let url = Url::parse(&format!("file://{video}")).unwrap();
    let mut page = e.load_html(&html, url, Viewport { width: 412.0, height: 800.0 });
    // Let the videos start.
    for _ in 0..100 {
        e.tick(&mut page);
        e.present(&mut page);
        std::thread::sleep(Duration::from_millis(10));
    }
    let (mut busy, ticks) = (Duration::ZERO, 400);
    for _ in 0..ticks {
        let t = Instant::now();
        e.tick(&mut page);
        busy += t.elapsed();
        e.present(&mut page);
        std::thread::sleep(Duration::from_millis(16));
    }
    let time = e.eval_in_page(&mut page, "document.querySelector('video').currentTime");
    println!("{:<14} tick: {:.3} ms/call, {:.0} ms total for {ticks} ticks; first video currentTime {time}", if offscreen { "videos far away" } else { "videos in view" }, busy.as_secs_f64() * 1000.0 / ticks as f64, busy.as_secs_f64() * 1000.0);
}

fn main() {
    let video = std::env::args().nth(1).expect("video file");
    run(&video, false);
    run(&video, true);
}
