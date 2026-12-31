//! Rows painted without the page's thread (`content::far`).

use super::*;
use crate::gui::content::tiles::{LayerProps, TileData, TileKey, TileLayerKind};
use std::collections::HashMap;
use std::thread::ThreadId;

/// Tile frames of a tab that runs in this process.
struct Tab { h: ContentHandle, rx: Received, id: u64, gens: HashMap<TileKey, u64>, frames: u32, props: Option<LayerProps>, canvases: bool, _tiles: Tiles }

/// The tiles stay on while the test runs. (Others switch them off for the whole program.)
pub(in crate::gui) struct Tiles(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

/// The test that has them.
static OWNER: std::sync::Mutex<Option<ThreadId>> = std::sync::Mutex::new(None);

fn owner() -> std::sync::MutexGuard<'static, Option<ThreadId>> {
    OWNER.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tests take turns, and each ends in a minute or two even on a busy machine.
const TURN: Duration = Duration::from_secs(900);

impl Tiles {
    pub(in crate::gui) fn on() -> Tiles {
        let me = std::thread::current().id();
        // (A lock taken twice by one thread is never given.)
        assert!(*owner() != Some(me), "this test has the tiles already: let go of them first");
        let end = Instant::now() + TURN;
        let guard = loop {
            match super::tiled_base::SWITCH.try_lock() {
                Ok(guard) => break guard,
                Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {}
            }
            assert!(Instant::now() < end, "no turn with the tiles in {TURN:?}: another test keeps them");
            std::thread::sleep(Duration::from_millis(20));
        };
        *owner() = Some(me);
        rabbithole_engine::tiles::set_test_override(Some(true));
        super::super::tiled::set_transport_test_override(Some(true));
        Tiles(guard)
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        *owner() = None;
        super::super::tiled::set_transport_test_override(None);
        rabbithole_engine::tiles::set_test_override(None);
    }
}

fn row_color(i: u32) -> u32 { 0x0040_4040 + ((i * 7) % 120) * 0x0001_0000 + ((i * 13) % 120) * 0x0100 + (i * 29) % 120 }

fn page(head: &str, body: &str) -> String {
    let rows: String = (0..400).map(|i| format!("<div class=r style='background:#{:06x}'>row {i}</div>", row_color(i))).collect();
    format!("<!doctype html><style>body{{margin:0}} .r{{height:40px;color:#000}} {head}</style><body>{body}{rows}</body>")
}

impl Tab {
    fn open(html: &str) -> Tab {
        Tab::open_with(html, false)
    }

    fn open_with(html: &str, compositor: bool) -> Tab {
        let tiles = Tiles::on();
        let (sink, rx) = sink_raw();
        let id = unique_tab();
        let mut t = Tab { h: spawn(id, &sink), rx, id, gens: HashMap::new(), frames: 0, props: None, canvases: false, _tiles: tiles };
        if compositor { t.h.send(ToContent::Compositor(true)); }
        load(&t.h, html);
        t.frame(Duration::from_secs(20), |f| f.content.1 > 10_000.0).expect("the page");
        t.drain(Duration::from_millis(400));
        t
    }

    /// The next frame that satisfies `pred`. Of every frame: tiles (or a canvas, with `canvases`), well formed, and no
    /// tile goes back to an older generation (the browser would end the renderer).
    fn frame(&mut self, time: Duration, mut pred: impl FnMut(&Frame) -> bool) -> Option<(Instant, Frame)> {
        let end = Instant::now() + time;
        while let Ok((at, id, msg)) = self.rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            if let FromContent::LayerProps { props, .. } = &msg { self.props = Some(props[0].1); }
            let FromContent::Frame(f) = msg else { continue };
            if id != self.id { continue; }
            if f.tiles.is_none() && self.canvases {
                self.gens.clear();
                if pred(&f) { return Some((at, f)); }
                continue;
            }
            let t = f.tiles.as_ref().expect("a tile frame");
            assert!(t.valid(), "a frame the browser refuses");
            for u in &t.updates {
                if let Some(old) = self.gens.get(&u.key) { assert!(u.gen >= *old, "{:?} went back from {old} to {}", u.key, u.gen); }
                assert!(!matches!(u.data, TileData::Unchanged));
            }
            self.gens = t.updates.iter().map(|u| (u.key, u.gen)).collect();
            self.frames += 1;
            if pred(&f) { return Some((at, f)); }
        }
        None
    }

    fn drain(&mut self, quiet: Duration) -> Option<Frame> {
        let mut last = None;
        while let Some((_, f)) = self.frame(quiet, |_| true) { last = Some(f); }
        last
    }

    fn block(&self, ms: u32) -> Instant {
        self.h.send(ToContent::Eval(format!("{{ let t = performance.now(); while (performance.now() - t < {ms}); }}")));
        Instant::now()
    }
}

/// The viewport at `y`, composed as the UI shows it.
fn shown(f: &Frame, y: f32) -> Vec<u32> {
    let mut c = rabbithole_engine::gfx::Canvas::new(800, 600);
    f.present(&mut c, Rect::new(0.0, 0.0, 800.0, 600.0), (0.0, y), 1.0);
    c.data.iter().map(|p| p & 0xff_ffff).collect()
}

/// A script holds the page's thread and the UI scrolls far beyond what is painted:
/// the rows arrive while the script runs, and they are the ones the page paints itself later.
#[test]
fn a_scroll_during_a_long_script_shows_the_page() {
    let mut t = Tab::open(&page("", ""));
    let began = t.block(4000);
    std::thread::sleep(Duration::from_millis(200));
    for y in [3000.0f32, 9000.0, 400.0] {
        t.h.send(ToContent::Scroll { x: 0.0, y });
        let (at, f) = t.frame(Duration::from_secs(3), |f| f.missing_px(600.0, y, 1.0) == 0.0).unwrap_or_else(|| panic!("nothing painted at {y}"));
        assert!(at - began < Duration::from_millis(3900), "only after the script, at {y}");
        let px = shown(&f, y);
        let row = (y as u32 + 300) / 40;
        assert_eq!(px[300 * 800 + 700], row_color(row), "row {row}");
        t.h.send(ToContent::Scroll { x: 0.0, y: y + 1.0 });
        t.h.send(ToContent::Scroll { x: 0.0, y });
    }
    let (_, far) = t.frame(Duration::from_millis(600), |_| false).map_or_else(|| (0, None), |f| (1, Some(f.1)));
    assert!(far.is_none());
    let end = Duration::from_secs(8);
    t.frame(end, |f| f.scroll.1 == 400.0).expect("the page's own frame");
    let own = t.drain(Duration::from_millis(500));
    // A second script, the same place reached without and with the page's thread.
    t.h.send(ToContent::Scroll { x: 0.0, y: 6000.0 });
    let own = t.drain(Duration::from_millis(700)).or(own).expect("a frame");
    let want = shown(&own, 6000.0);
    t.h.send(ToContent::Scroll { x: 0.0, y: 0.0 });
    t.drain(Duration::from_millis(700));
    t.block(2500);
    std::thread::sleep(Duration::from_millis(200));
    t.h.send(ToContent::Scroll { x: 0.0, y: 6000.0 });
    let (_, f) = t.frame(Duration::from_secs(2), |f| f.missing_px(600.0, 6000.0, 1.0) == 0.0).expect("painted during the script");
    assert!(shown(&f, 6000.0) == want, "not the pixels the page paints");
}

/// What is fixed stays, and content above it keeps its place on the page.
#[test]
fn fixed_and_later_content_keep_their_places() {
    let mut t = Tab::open(&page("#f{position:fixed;top:0;left:0;width:100%;height:50px;background:#f00} #s{position:relative;z-index:9;top:0;height:30px;background:#0f0}", "<div id=s></div><div id=f></div>"));
    let y = 2500.0;
    t.block(2500);
    std::thread::sleep(Duration::from_millis(200));
    t.h.send(ToContent::Scroll { x: 0.0, y });
    let (_, f) = t.frame(Duration::from_secs(2), |f| f.missing_px(600.0, y, 1.0) == 0.0).expect("painted during the script");
    let px = shown(&f, y);
    assert_eq!(px[20 * 800 + 400], 0xff_0000, "the fixed bar");
    assert_eq!(px[300 * 800 + 700], row_color((y as u32 + 300 - 30) / 40), "the page under it");
    let own = { t.frame(Duration::from_secs(8), |f| f.scroll.1 == y); t.drain(Duration::from_millis(700)) };
    if let Some(own) = own { assert!(shown(&own, y) == px, "not the pixels the page paints"); }
}

/// The page's rows lie above the base (an animated or sticky box before them cuts the list): that layer
/// is painted ahead too. A fixed box that reads what is below it does not keep the page from moving.
#[test]
fn rows_in_a_layer_above_a_fixed_box_are_painted_too() {
    for effect in ["", "backdrop-filter:blur(6px);"] {
        let head = format!("#f{{position:fixed;top:0;left:0;width:100%;height:50px;background:rgba(255,0,0,.5);{effect}}} .r{{position:relative;z-index:1;margin-left:40px}} #g{{position:fixed;z-index:2;bottom:0;right:0;width:60px;height:60px;background:#00f}}");
        let mut t = Tab::open(&page(&head, "<div id=f></div><div id=g></div>"));
        t.block(2500);
        std::thread::sleep(Duration::from_millis(200));
        let y = 7000.0;
        t.h.send(ToContent::Scroll { x: 0.0, y });
        let want = row_color((y as u32 + 300) / 40);
        let (at, f) = t.frame(Duration::from_secs(2), |f| f.missing_px(600.0, y, 1.0) == 0.0).expect("painted during the script");
        assert!(f.tiles.as_ref().unwrap().tree.layers.len() >= 4, "{effect}: {:?}", f.tiles.as_ref().unwrap().tree.layers);
        let mut px = shown(&f, y);
        // (The rows of the layer come with those of the base, or right after.)
        while px[300 * 800 + 700] != want {
            assert!(at.elapsed() < Duration::from_millis(1500), "{effect}: the rows are missing");
            px = shown(&t.frame(Duration::from_secs(1), |_| true).expect("another frame").1, y);
        }
        assert_eq!(px[570 * 800 + 770], 0x00_00ff, "{effect}: the box above the rows");
        t.frame(Duration::from_secs(8), |f| f.scroll.1 == y).expect("the page's own frame");
        if let Some(own) = t.drain(Duration::from_millis(700)) {
            let own = shown(&own, y);
            assert!(own[100 * 800..] == px[100 * 800..], "{effect}: not the pixels the page paints");
        }
    }
}

/// A sticky box in a clip is content of the page while it does not move. Where it does, only the page's
/// thread knows its place: nothing shows it in the wrong one while a script runs.
#[test]
fn a_sticky_box_painted_as_content_is_not_shown_where_it_would_have_moved() {
    let head = "#c{overflow:clip} #t{height:700px;background:#efe} #s{position:sticky;top:60px;height:100px;background:#fc8} #s i{position:sticky;top:70px;display:block;height:20px;background:#8cf}";
    let body = "<div id=c><div style='height:3200px;background:#ddd'></div><div id=t><div id=s><i></i></div></div></div>";
    let mut t = Tab::open(&page(head, body));
    // (The page paints a canvas for the scrolls at which the box moves.)
    t.canvases = true;
    // Up to there it is where it was painted.
    for (y, must) in [(2000.0f32, true), (3500.0, false), (3300.0, false)] {
        t.h.send(ToContent::Scroll { x: 0.0, y: 0.0 });
        t.drain(Duration::from_millis(700));
        t.block(2500);
        std::thread::sleep(Duration::from_millis(200));
        t.h.send(ToContent::Scroll { x: 0.0, y });
        let early = t.frame(Duration::from_millis(1500), |f| f.tiles.is_some() && f.missing_px(600.0, y, 1.0) == 0.0);
        assert!(early.is_some() || !must, "nothing painted at {y} during the script");
        let own = t.frame(Duration::from_secs(8), |f| f.scroll.1 == y);
        let own = t.drain(Duration::from_millis(700)).or(own.map(|o| o.1)).or(early.as_ref().map(|e| e.1.clone())).expect("the page's own frame");
        if let Some((_, f)) = early { assert!(shown(&f, y) == shown(&own, y), "at {y}: not the pixels the page paints"); }
    }
}

/// A header that sticks only until its box ends has gone away with the page: when the page comes back to
/// the top during a script, the header is there, with what it blurs too.
#[test]
fn a_header_scrolled_away_is_there_when_the_page_comes_back() {
    for effect in ["", "backdrop-filter:blur(6px);"] {
        let head = format!("#w{{height:900px;background:#fff}} #h{{position:sticky;top:0;height:120px;z-index:3;background:rgba(0,0,255,.5);{effect}}}");
        let mut t = Tab::open(&page(&head, "<div id=w><div id=h></div></div>"));
        for (away, wait) in [(1500.0, 300), (9000.0, 700)] {
            t.h.send(ToContent::Scroll { x: 0.0, y: away });
            t.drain(Duration::from_millis(wait)).expect("the page further down");
            t.block(1500);
            std::thread::sleep(Duration::from_millis(200));
            t.h.send(ToContent::Scroll { x: 0.0, y: 0.0 });
            let (_, f) = t.frame(Duration::from_secs(1), |f| f.missing_px(600.0, 0.0, 1.0) == 0.0).expect("painted during the script");
            let px = shown(&f, 0.0);
            assert_eq!(px[60 * 800 + 400], 0x7f_7fff, "{effect} from {away}: the header");
            assert_eq!(px[300 * 800 + 400], 0xff_ffff, "{effect} from {away}: the page below it");
            t.drain(Duration::from_millis(2200));
        }
    }
}

/// While the page scrolls its frames have no live video layers (nobody would see them: they show at the
/// scroll a frame was painted at); once it rests they are back.
#[test]
fn videos_get_their_layers_when_the_page_rests() {
    let mut t = Tab::open(&page("video{display:block;width:320px;height:180px}", "<video id=v></video>"));
    for phase in [1u8, 2, 3] {
        t.h.send(ToContent::TestVideoFrame { id: "v".into(), in_frame: false, phase });
        std::thread::sleep(Duration::from_millis(150));
    }
    assert_eq!(t.drain(Duration::from_millis(700)).expect("a frame").video.len(), 1, "the video is a layer");
    let (mut moving, mut seen) = (0, None);
    for i in 0..12 {
        let sent = Instant::now();
        t.h.send(ToContent::Scroll { x: 0.0, y: 5.0 * i as f32 });
        // (Something else changes too: every scroll is painted.)
        t.h.send(ToContent::Eval(format!("document.body.style.color = 'rgb({i},0,0)'")));
        while let Some((_, f)) = t.frame(Duration::from_millis(40), |_| true) {
            // (On a slow machine the steps are so far apart that the page rests between them: only a
            // frame of this step that came before it could rest is in the middle of a scroll.)
            let rested = f.scroll.1 != 5.0 * i as f32 || sent.elapsed() >= Duration::from_millis(150);
            assert!(i == 0 || f.video.is_empty() || rested, "step {i}: a layer in the middle of a scroll");
            moving += 1;
            seen = Some(f);
        }
    }
    assert!(moving > 3, "{moving} frames during the scroll");
    // (It may have rested in the last step already.)
    let last = t.drain(Duration::from_millis(900)).or(seen).expect("a frame once the page rests");
    assert_eq!((last.video.len(), last.scroll.1), (1, 55.0), "the layer is back");
}

/// Changes one after the other: what is painted ahead is the last of them.
#[test]
fn rows_painted_ahead_show_the_last_change() {
    let mut t = Tab::open(&page("", ""));
    t.h.send(ToContent::Eval("document.querySelectorAll('.r').forEach(r => r.style.background = '#112233')".into()));
    t.frame(Duration::from_secs(5), |_| true).expect("the first change");
    t.h.send(ToContent::Eval("document.querySelectorAll('.r').forEach(r => r.style.background = '#445566')".into()));
    t.drain(Duration::from_millis(700));
    t.block(2500);
    std::thread::sleep(Duration::from_millis(200));
    t.h.send(ToContent::Scroll { x: 0.0, y: 6000.0 });
    let (_, f) = t.frame(Duration::from_secs(2), |f| f.missing_px(600.0, 6000.0, 1.0) == 0.0).expect("painted during the script");
    assert_eq!(shown(&f, 6000.0)[300 * 800 + 700], 0x44_5566);
}

/// What was painted from an older state is painted again once the page's thread is free, without another scroll.
#[test]
fn rows_painted_ahead_give_way_to_the_page() {
    let mut t = Tab::open(&page("", ""));
    t.h.send(ToContent::Eval("{ document.querySelectorAll('.r').forEach(r => r.style.background = '#112233'); let t = performance.now(); while (performance.now() - t < 1500); }".into()));
    std::thread::sleep(Duration::from_millis(200));
    t.h.send(ToContent::Scroll { x: 0.0, y: 6000.0 });
    let (_, f) = t.frame(Duration::from_millis(1200), |f| f.missing_px(600.0, 6000.0, 1.0) == 0.0).expect("painted during the script");
    assert_eq!(shown(&f, 6000.0)[300 * 800 + 700], row_color(157), "the page as it was");
    // (However long the page takes to lay out and paint its change; and nothing older comes after it.)
    let now = |f: &Frame| shown(f, 6000.0)[300 * 800 + 700] == 0x11_2233;
    let (_, own) = t.frame(Duration::from_secs(20), now).expect("the page's own frame");
    let last = t.drain(Duration::from_millis(700)).unwrap_or(own);
    assert!(now(&last), "rows from before the change came back");
}

/// A layer a compositor moves stays where the last step put it.
#[test]
fn an_animated_layer_does_not_jump_back() {
    let head = "#a{position:absolute;left:0;top:200px;width:60px;height:60px;background:#00f;animation:k 20s linear} @keyframes k{from{transform:translateX(0)}to{transform:translateX(600px)}}";
    let mut t = Tab::open_with(&page(head, "<div id=a></div>"), true);
    t.frame(Duration::from_millis(900), |_| false);
    let before = t.props.expect("the animation runs as layer properties").transform[4];
    assert!(before > 15.0, "{before}");
    t.block(2500);
    std::thread::sleep(Duration::from_millis(200));
    t.h.send(ToContent::Scroll { x: 0.0, y: 6000.0 });
    let (_, f) = t.frame(Duration::from_secs(2), |f| f.missing_px(600.0, 6000.0, 1.0) == 0.0).expect("painted during the script");
    let now = t.props.unwrap().transform[4];
    let sent = f.tiles.as_ref().unwrap().tree.layers.iter().find(|l| l.kind == TileLayerKind::Animated).expect("the layer").props.unwrap().transform[4];
    assert!(sent >= before && sent == now, "sent at {sent}, last shown at {now}");
}

/// The two senders at once: changes, short and long tasks, scrolls anywhere. (The
/// checks are in `Tab::frame`.) At rest the page's own picture is what is shown.
#[test]
fn both_senders_keep_tiles_in_order() {
    let mut t = Tab::open(&page("", ""));
    t.h.send(ToContent::Eval("var n = 0; var timer = setInterval(() => { let r = document.querySelectorAll('.r'); for (let i = n++ % 5; i < r.length; i += 5) r[i].style.color = n % 2 ? '#fff' : '#000'; let t = performance.now(); while (performance.now() - t < (n % 4) * 40); }, 15)".into()));
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut y = 0.0;
    for _ in 0..150 {
        seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17;
        y = if seed % 5 == 0 { (seed >> 8) as f32 % 15_000.0 } else { (y + (seed >> 8) as f32 % 900.0 - 300.0).clamp(0.0, 15_000.0) }.floor();
        t.h.send(ToContent::Scroll { x: 0.0, y });
        t.frame(Duration::from_millis(5 + seed % 40), |_| false);
    }
    assert!(t.frames > 50, "{} frames", t.frames);
    t.h.send(ToContent::Eval("clearInterval(timer); document.querySelectorAll('.r').forEach(r => r.style.color = r.style.backgroundColor)".into()));
    let last = t.drain(Duration::from_millis(1500)).expect("frames");
    let px = shown(&last, y);
    for at in [5u32, 300, 590] { assert_eq!(px[at as usize * 800 + 700], row_color((y as u32 + at) / 40), "at {at} of {y}"); }
}

fn detail(f: &Frame) -> bool {
    f.tiles.as_ref().unwrap().tree.layers.last().is_some_and(|l| matches!(l.kind, TileLayerKind::Detail { .. }))
}

/// A zoomed page: the sharp picture is on a grid of its own and stays out of the frames painted here; the
/// page's thread brings it back.
#[test]
fn a_zoomed_page_is_painted_ahead_without_its_sharp_picture() {
    let mut t = Tab::open(&page("", ""));
    t.h.send(ToContent::VisualViewport { scale: 3.0, x: 100.0, y: 100.0, pinching: false });
    t.frame(Duration::from_secs(5), detail).expect("a sharp picture");
    t.drain(Duration::from_millis(700));
    t.block(2500);
    std::thread::sleep(Duration::from_millis(200));
    let y = 6000.0;
    t.h.send(ToContent::Scroll { x: 0.0, y });
    let (_, f) = t.frame(Duration::from_secs(2), |f| f.missing_px(600.0, y, 1.0) == 0.0).expect("painted during the script");
    assert!(!detail(&f), "{:?}", f.tiles.as_ref().unwrap().tree.layers);
    assert_eq!(shown(&f, y)[300 * 800 + 700], row_color((y as u32 + 300) / 40));
    t.frame(Duration::from_secs(8), |f| f.scroll.1 == y && detail(f)).expect("sharp again");
}

/// While text is edited on a zoomed page its frames are one canvas cut into tiles: nothing is painted
/// ahead from tiles that do not hold what that canvas does. Afterwards it is again.
#[test]
fn nothing_is_painted_ahead_of_a_canvas_cut_into_tiles() {
    let mut t = Tab::open(&page("#i{position:absolute;left:300px;top:20px}", "<input id=i>"));
    t.h.send(ToContent::VisualViewport { scale: 3.0, x: 200.0, y: 0.0, pinching: false });
    t.frame(Duration::from_secs(5), detail).expect("a sharp picture");
    let y = 6000.0;
    for edited in [true, false] {
        t.h.send(ToContent::Eval(if edited { "i.focus({ preventScroll: true })" } else { "i.blur()" }.into()));
        t.h.send(ToContent::Scroll { x: 0.0, y: 0.0 });
        t.drain(Duration::from_millis(1000));
        t.block(2000);
        std::thread::sleep(Duration::from_millis(200));
        t.h.send(ToContent::Scroll { x: 0.0, y });
        let ahead = t.frame(Duration::from_millis(1300), |f| f.missing_px(600.0, y, 1.0) == 0.0);
        assert_eq!(ahead.is_none(), edited, "edited: {edited}");
        t.frame(Duration::from_secs(8), |f| f.scroll.1 == y).expect("the page's own frame");
    }
}

/// A second turn asked for by the test that has the first fails at once instead of waiting for ever.
#[test]
fn the_tiles_cannot_be_taken_twice_by_one_test() {
    let tiles = Tiles::on();
    let twice = std::panic::catch_unwind(|| drop(Tiles::on()));
    assert!(twice.is_err());
    drop(tiles);
    drop(Tiles::on());
}

/// A page that changes while nobody scrolls it costs the helper nothing. A scroll is seen again.
#[test]
fn a_paint_without_a_scroll_does_not_wake_the_helper() {
    use super::super::far::looks;
    let mut t = Tab::open(&page("", "<p id=n>0</p>"));
    let before = looks(t.id);
    for i in 1..=20 {
        t.h.send(ToContent::Eval(format!("n.textContent = {i}; n.style.background = 'rgb({i},0,0)'")));
        t.frame(Duration::from_secs(5), |_| true).expect("a frame of the change");
    }
    t.drain(Duration::from_millis(300));
    assert_eq!(looks(t.id) - before, 0, "looks after 20 paints");
    // The first scroll comes during a script.
    t.block(2500);
    std::thread::sleep(Duration::from_millis(200));
    t.h.send(ToContent::Scroll { x: 0.0, y: 5000.0 });
    let (_, f) = t.frame(Duration::from_secs(2), |f| f.missing_px(600.0, 5000.0, 1.0) == 0.0).expect("painted during the script");
    assert!(looks(t.id) > before && f.scroll.1 != 5000.0, "not from the helper");
}

/// A scroll told while the helper is stopped (the view changed) is looked at once the page has painted.
#[test]
fn a_scroll_told_while_the_helper_is_stopped_is_not_forgotten() {
    use super::super::far;
    let mut t = Tab::open(&page("", ""));
    // (Far enough for a frame of its own.)
    t.h.send(ToContent::Scroll { x: 0.0, y: 5000.0 });
    let frame = t.drain(Duration::from_millis(700)).expect("a frame");
    drop(t);
    let _tiles = Tiles::on();
    let tab = unique_tab();
    let helper = far::start(tab, 1, Arc::default(), Arc::new(|_, _, _| {}), Arc::default()).expect("the helper");
    let end_paint = || {
        helper.begin_paint(|_| false);
        helper.end_paint(&frame, false, 600, (0.0, f32::MAX), Vec::new(), None);
        // (Until it has rested for a while: a slow machine takes long over its looks.)
        let end = Instant::now() + Duration::from_secs(20);
        let (mut looked, mut since) = (far::looks(tab), Instant::now());
        while since.elapsed() < Duration::from_millis(400) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
            let now = far::looks(tab);
            if now != looked { (looked, since) = (now, Instant::now()); }
        }
        looked
    };
    helper.moved(frame.scroll);
    assert_eq!(end_paint(), 0, "nobody scrolled");
    far::note(tab, 1, &ToContent::Resize(ViewSize::new(800, 600, 1.0)));
    far::note(tab, 1, &ToContent::Scroll { x: 0.0, y: frame.scroll.1 + 400.0 });
    // (Also when it is no longer a scroll of a moment ago.)
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(far::looks(tab), 0, "stopped");
    let looked = end_paint();
    assert!(looked > 0, "the scroll was forgotten");
    helper.moved(frame.scroll);
    assert_eq!(end_paint(), looked, "the page is where the UI has it");
}

/// The page's next frame has every tile the helper showed around the viewport, as it was where it has not been
/// rastered again: the UI may be there already. In the end all of them are the page's.
#[test]
fn the_page_keeps_what_was_painted_ahead_until_it_has_its_own() {
    let mut t = Tab::open(&page("", "<style id=s></style>"));
    t.h.send(ToContent::Eval("{ const t0 = Date.now(); while (Date.now() - t0 < 2500); s.textContent = '.r { color: #fff }' }".into()));
    std::thread::sleep(Duration::from_millis(200));
    t.h.send(ToContent::Scroll { x: 0.0, y: 5000.0 });
    let mut ahead = None;
    let (_, own) = t.frame(Duration::from_secs(10), |f| {
        if f.scroll.1 != 5000.0 { ahead = Some(f.clone()); }
        f.scroll.1 == 5000.0
    }).expect("the page's own frame");
    let ahead = ahead.expect("painted during the script");
    assert_eq!(ahead.missing_px(600.0, 5000.0, 1.0), 0.0);
    let (ahead, now) = (ahead.tiles.unwrap(), own.tiles.as_ref().unwrap());
    let (_, _, r0, r1) = now.tree.layers[0].grid();
    let shown: Vec<TileKey> = ahead.updates.iter().map(|u| u.key).filter(|k| k.layer == 0 && (r0..=r1).contains(&k.row)).collect();
    assert!(shown.iter().any(|k| k.row * 256 >= 5600), "nothing beside the viewport: {shown:?}");
    let lost: Vec<&TileKey> = shown.iter().filter(|k| now.tile(**k).is_none()).collect();
    assert!(lost.is_empty(), "lost: {lost:?}");
    let last = t.drain(Duration::from_millis(800)).unwrap_or(own).tiles.unwrap();
    for k in shown.iter().filter(|k| last.tile(**k).is_some()) {
        assert!(last.tile(*k).unwrap().gen > ahead.tile(*k).unwrap().gen, "{k:?} is still the helper's");
    }
}

/// A picture changes its size and is drawn exactly again once that has settled: no tile of the window is
/// missing meanwhile, and in the end all are new.
#[test]
fn a_settled_picture_size_leaves_no_gap_beside_the_viewport() {
    let mut t = Tab::open(&page("", &format!("<div style='height:200px;overflow:hidden'><img id=i style='width:100px;height:100px' src='{}'></div>", super::scale_anim::picture())));
    t.h.send(ToContent::Eval("i.style.width = '120px'".into()));
    let gaps = |f: &Frame| -> usize {
        let tiles = f.tiles.as_ref().unwrap();
        let (c0, c1, r0, r1) = tiles.tree.layers[0].grid();
        (r0..=r1).flat_map(|row| (c0..=c1).map(move |col| TileKey { layer: 0, col, row })).filter(|k| tiles.tile(*k).is_none()).count()
    };
    let (_, first) = t.frame(Duration::from_secs(5), |_| true).expect("the new size");
    assert_eq!(gaps(&first), 0);
    let before = first.tiles.as_ref().unwrap().updates.iter().filter(|u| u.key.layer == 0).map(|u| u.gen).max().unwrap();
    let mut last = first;
    while let Some((_, f)) = t.frame(Duration::from_millis(900), |_| true) {
        assert_eq!(gaps(&f), 0);
        last = f;
    }
    assert!(last.tiles.unwrap().updates.iter().filter(|u| u.key.layer == 0).all(|u| u.gen > before), "a tile of the quicker scaling is left");
}
