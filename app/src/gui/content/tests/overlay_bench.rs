//! Timing of scroll steps over a page under a viewport-sized blurred overlay, on the canvas path:
//! `RH_BENCH_DIR=<dir with index.html and img/> RH_NO_PAGE_LAYERS=1 RH_PAINT_PROF=2 cargo test
//! overlay_bench -- --ignored --nocapture`.
use super::tiled_base::stats;
use super::*;

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() { out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char); } else { out.push('='); }
        }
    }
    out
}

#[test]
#[ignore]
fn overlay_bench() {
    let Some(dir) = std::env::var_os("RH_BENCH_DIR") else { return };
    let dir = std::path::PathBuf::from(dir);
    let mut html = std::fs::read_to_string(dir.join("index.html")).unwrap();
    let mut names: Vec<_> = std::fs::read_dir(dir.join("img")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    // Longest first: `p1.jpg` is a prefix of nothing, but keep the order stable.
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    for n in names {
        let kind = if n.ends_with(".png") { "png" } else { "jpeg" };
        let data = std::fs::read(dir.join("img").join(&n)).unwrap();
        html = html.replace(&format!("img/{n}"), &format!("data:image/{kind};base64,{}", base64(&data)));
    }
    let tab = 33_900;
    let (sink, rx) = sink();
    let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(1080, 2220, 3.0)), sink.clone());
    h.send(ToContent::SetActive(true));
    load(&h, &html);
    wait_for(&rx, tab, Duration::from_secs(120), is_frame).expect("first frame");
    // (The page animates for ever: it is never quiet.)
    std::thread::sleep(Duration::from_secs(4));
    while rx.try_recv().is_ok() {}
    let before = stats(tab);
    let mut y = 0.0f32;
    let t0 = Instant::now();
    // A fling's paints: the finger has moved this far by the time the next one starts.
    for d in (0..30).map(|_| 200.0f32).chain((0..15).map(|_| -200.0)) {
        y = (y + d).max(0.0);
        h.send(ToContent::Scroll { x: 0.0, y });
        wait_for(&rx, tab, Duration::from_secs(30), |m| matches!(m, FromContent::Frame(f) if f.scroll.1 == y)).expect("frame at the step");
    }
    let after = stats(tab);
    let (full, partial) = (after.full - before.full, after.partial - before.partial);
    let ms = (after.nanos - before.nanos) as f64 / 1e6;
    eprintln!("BENCH wall_s={:.2} paints={} full={full} partial={partial} paint_ms_mean={:.1}", t0.elapsed().as_secs_f64(), full + partial, ms / (full + partial).max(1) as f64);
}
