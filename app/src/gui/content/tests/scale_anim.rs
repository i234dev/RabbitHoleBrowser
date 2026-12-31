//! An image whose drawn size is animated is drawn with quicker scaling while the size changes, and
//! at full quality again (pixel-identical to a static page) once it has settled.
use super::*;
use rabbithole_engine::gfx::Canvas;

const VIEW: (u32, u32) = (800, 600);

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

pub(super) fn picture() -> String {
    let (w, h) = (200u32, 200u32);
    let mut s = 0x2468_ace1u32;
    let mut rgba = Vec::new();
    for y in 0..h {
        for x in 0..w {
            s ^= s << 13; s ^= s >> 17; s ^= s << 5;
            rgba.extend_from_slice(&[((x * 255 / w) as u8) ^ (s as u8 & 63), ((y * 255 / h) as u8) ^ ((s >> 8) as u8 & 63), (s >> 16) as u8, 255]);
        }
    }
    format!("data:image/png;base64,{}", base64(&rabbithole_engine::gfx::diff::encode_png(&rgba, w, h).unwrap()))
}

fn page(animated: bool) -> String {
    // A background image whose size animates inside a clipped, rounded box (the shape of a real
    // embedded deal tile).
    let anim = if animated { "animation:grow 2s linear forwards" } else { "" };
    format!(
        "<!doctype html><html><head><style>@keyframes grow{{from{{background-size:140% 140%}}to{{background-size:100% 100%}}}}\
         .t{{width:100px;height:100px;margin:20px;overflow:hidden;background:url({}) no-repeat top left;background-size:100% 100%;{anim}}}\
         .c{{border-radius:10px;overflow:hidden;width:300px}}</style></head><body style='margin:0'><div class=c><div class=t></div></div></body></html>",
        picture()
    )
}

fn frames_for(rx: &Received, tab: u64, span: Duration) -> Vec<Frame> {
    let mut out = Vec::new();
    let end = Instant::now() + span;
    while let Some((_, FromContent::Frame(f))) = wait_for(rx, tab, end.saturating_duration_since(Instant::now()), is_frame) { out.push(f); }
    out
}

fn shown(f: &Frame) -> Vec<u32> {
    let mut dst = Canvas::new(VIEW.0, VIEW.1);
    f.present(&mut dst, rabbithole_engine::gfx::Rect::new(0.0, 0.0, VIEW.0 as f32, VIEW.1 as f32), (0.0, 0.0), 1.0);
    dst.data
}

#[test]
fn an_animated_image_size_settles_to_the_exact_static_picture() {
    let tab = 860;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &page(true));
    let mut frames = Vec::new();
    if let Some((_, FromContent::Frame(f))) = wait_for(&rx, tab, Duration::from_secs(30), is_frame) { frames.push(f); }
    // (Until the size has settled and no frame comes for a while.)
    let limit = Instant::now() + Duration::from_secs(60);
    loop {
        let more = frames_for(&rx, tab, Duration::from_millis(700));
        let quiet = more.is_empty();
        frames.extend(more);
        if (quiet && stats(tab).scale_cache_drops >= 1) || Instant::now() > limit { break; }
    }
    assert!(frames.len() >= 5, "only {} frames for a 2 s size animation", frames.len());
    // (A rounded clip is active, as on real pages: the quicker scaling must still be used.)
    let stats = stats(tab);
    assert!(stats.fast_scale_paints > 0, "the animated image was never drawn with the quicker scaling: {stats:?}");
    assert!(stats.scale_cache_drops >= 1, "a full-quality repaint when the size settled: {stats:?}");
    let last = frames.last().unwrap();
    let (sink2, rx2) = self::sink();
    let r = spawn(tab + 1000, &sink2);
    load(&r, &page(false));
    let Some((_, FromContent::Frame(mut want))) = wait_for(&rx2, tab + 1000, Duration::from_secs(30), is_frame) else { panic!("reference frame") };
    if let Some(f) = frames_for(&rx2, tab + 1000, Duration::from_millis(800)).pop() { want = f; }
    let bad = mismatches(&shown(last), &shown(&want));
    assert_eq!(bad, 0, "{bad} pixels differ from a static page once the animation has settled");
}

fn stats(tab: u64) -> super::super::worker::PaintStats {
    super::super::worker::TEST_PAINT_STATS.lock().unwrap().iter().find(|e| e.0 == tab).map(|e| e.1).unwrap_or_default()
}

fn turns(tab: u64) -> u64 {
    super::super::worker::TEST_LOOP_TURNS.lock().unwrap().iter().find(|e| e.0 == tab).map(|e| e.1).unwrap_or(0)
}

/// Static images whose layout shifts (an element inserted above them, another image removed) are not
/// an animated scale: no quick mode, no pixel-cache drops.
#[test]
fn layout_shifts_with_static_images_do_not_look_like_a_scale_animation() {
    let tab = 861;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    let pic = picture();
    let html = format!(
        "<!doctype html><html><body style='margin:0'><div id=top style='height:10px'></div>\
         <img id=a src='{pic}' style='width:100px;height:100px'><img id=b src='{pic}' style='width:60px;height:60px'><img id=c src='{pic}' style='width:100px;height:100px'>\
         <script>setTimeout(function(){{document.getElementById('top').style.height='50px'}},600);\
         setTimeout(function(){{document.getElementById('b').remove()}},1200);\
         setTimeout(function(){{document.getElementById('top').style.height='20px'}},1800);</script></body></html>"
    );
    load(&h, &html);
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    frames_for(&rx, tab, Duration::from_millis(2600));
    let s = stats(tab);
    assert_eq!((s.fast_scale_paints, s.scale_cache_drops), (0, 0), "static images were treated as an animated scale: {s:?}");
}

/// A hidden tab in the middle of an animated scale does not spin waiting for the settle.
#[test]
fn a_hidden_tab_does_not_spin_during_the_settle_window() {
    let tab = 862;
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &page(true).replace("grow 2s linear", "grow 4s linear"));
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    frames_for(&rx, tab, Duration::from_millis(500));
    h.send(ToContent::SetActive(false));
    std::thread::sleep(Duration::from_millis(100));
    let before = turns(tab);
    std::thread::sleep(Duration::from_millis(1000));
    let spun = turns(tab) - before;
    assert!(spun < 400, "{spun} main-loop turns in 1 s of a hidden tab");
}
