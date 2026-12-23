//! Pages whose picture follows the scroll position (fixed or sticky boxes, a
//! fixed background) keep their pixels while the viewport stays where it is and
//! only the changed regions are painted again. Every settled frame equals a
//! fresh paint of the same state, at rest and scrolled.
use super::*;
use rabbithole_engine::gfx::Canvas;

const VIEW: (u32, u32) = (800, 600);

const SET: &str = "function set(k){document.getElementById('a').textContent='top '+k;document.getElementById('a2').textContent='mid '+k;\
    document.getElementById('a3').textContent='under the bar '+k;document.getElementById('bar').textContent='bar '+k;\
    document.getElementById('c').style.marginLeft=(k*7)+'px';var s=document.getElementById('st');if(s)s.textContent='sticky '+k}";

/// `kind`: "bgfixed", "sticky", "anim" (a paused CSS animation on the fixed bar) or "wrapped".
fn page(kind: &str, script: &str) -> String {
    let bar_extra = if kind == "anim" { "animation:slide 1s linear -0.5s paused;" } else { "" };
    let sticky = if kind == "sticky" { "<h2 id=st style='position:sticky;top:50px;margin:0;height:30px;background:#fc6'>sticky 0</h2>" } else { "" };
    let (open, close, body_bg) = if kind == "wrapped" {
        ("<div style='position:fixed;left:0;top:0;width:100%;height:100%;overflow:hidden;background:linear-gradient(#eee,#9ad)'>", "</div>", "")
    } else {
        ("", "", "background:linear-gradient(#eee,#9ad);background-attachment:fixed;")
    };
    format!(
        "<!doctype html><html><head><style>@keyframes slide{{from{{transform:translateX(0)}}to{{transform:translateX(100px)}}}}</style></head>\
         <body style='margin:0;font:16px sans-serif;{body_bg}'>{open}\
         <div id=bar style='position:fixed;top:0;left:0;right:0;height:40px;background:rgba(51,51,102,.9);color:#fff;z-index:3;{bar_extra}'>bar 0</div>\
         <div style='height:3000px;position:relative'>{sticky}<p id=a style='margin:60px 8px'>top 0</p><div id=c style='width:50px;height:30px;background:#c33'></div>\
         <div id=a3 style='position:absolute;left:8px;top:925px'>under the bar 0</div>\
         <div id=a2 style='position:absolute;left:8px;top:1000px'>mid 0</div></div>{close}\
         <script>{SET};{script}</script></body></html>"
    )
}

fn stats(tab: u64) -> super::super::worker::PaintStats {
    super::super::worker::TEST_PAINT_STATS.lock().unwrap().iter().find(|e| e.0 == tab).map(|e| e.1).unwrap_or_default()
}

fn shown_at(f: &Frame, y: f32) -> Vec<u32> {
    let mut dst = Canvas::new(VIEW.0, VIEW.1);
    f.present(&mut dst, rabbithole_engine::gfx::Rect::new(0.0, 0.0, VIEW.0 as f32, VIEW.1 as f32), (0.0, y), 1.0);
    dst.data
}

/// The frame at rest with the scroll at `y`, then after `start()` (if the page has one)
/// and everything it set going, with the statistics at both moments.
fn settled(tab: u64, html: &str, y: f32) -> (Frame, super::super::worker::PaintStats, super::super::worker::PaintStats) {
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, html);
    let Some((_, FromContent::Frame(mut last))) = wait_for(&rx, tab, Duration::from_secs(30), is_frame) else { panic!("first frame") };
    if y > 0.0 { h.send(ToContent::Scroll { x: 0.0, y }); }
    // (A paused animation keeps an animation frame pending: its timers never run out.)
    if let Some(f) = frames_until(&h, &rx, tab, false).pop() { last = f; }
    let before = stats(tab);
    h.send(ToContent::Eval("window.start&&start()".into()));
    let deadline = Instant::now() + IDLE_LIMIT;
    loop {
        h.send(ToContent::Eval("window.start?k:9".into()));
        let Some((_, FromContent::EvalResult(k))) = wait_for(&rx, tab, IDLE_LIMIT, |m| {
            if let FromContent::Frame(f) = m { last = f.clone(); }
            matches!(m, FromContent::EvalResult(r) if r != "undefined")
        }) else { panic!("no answer from the page") };
        if k == "9" { break; }
        assert!(Instant::now() < deadline, "the churn stopped at {k}");
        std::thread::sleep(Duration::from_millis(20));
    }
    if let Some(f) = frames_until(&h, &rx, tab, false).pop() { last = f; }
    (last, before, stats(tab))
}

/// Churn (k = 1..9, one every 100 ms), then compare with a page that starts in the final state.
fn check(tab: u64, kind: &str, y: f32) -> (super::super::worker::PaintStats, super::super::worker::PaintStats) {
    let churn = "var k=0;function start(){var t=setInterval(function(){set(++k);if(k>=9)clearInterval(t)},100)}";
    let (got, before, after) = settled(tab, &page(kind, churn), y);
    let (want, _, _) = settled(tab + 1000, &page(kind, "set(9)"), y);
    let bad = mismatches(&shown_at(&got, y), &shown_at(&want, y));
    assert_eq!(bad, 0, "{kind} at scroll {y}: {bad} pixels differ from a fresh paint");
    (before, after)
}

#[test]
fn a_fixed_background_page_repaints_only_what_changed() {
    let (before, after) = check(820, "bgfixed", 0.0);
    assert!(after.partial > before.partial, "no partial paints: {before:?} -> {after:?}");
    assert!(after.full <= before.full + 1, "full paints while only text changed: {before:?} -> {after:?}");
}

#[test]
fn fixed_and_normal_content_changing_mid_document() { check(821, "bgfixed", 900.0); }

#[test]
fn a_sticky_header_stuck_and_not_stuck() {
    check(822, "sticky", 0.0);
    check(823, "sticky", 900.0);
}

#[test]
fn a_paused_animation_on_a_fixed_bar() {
    check(824, "anim", 0.0);
    check(825, "anim", 900.0);
}

#[test]
fn a_page_wrapped_in_a_fixed_group() { check(826, "wrapped", 0.0); }
