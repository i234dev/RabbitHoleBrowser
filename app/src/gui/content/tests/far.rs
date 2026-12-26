//! Rows painted without the page's thread (`content::far`).

use super::*;
use crate::gui::content::tiles::{TileData, TileKey};
use std::collections::HashMap;

/// Tile frames of a tab that runs in this process.
struct Tab { h: ContentHandle, rx: Received, id: u64, gens: HashMap<TileKey, u64>, frames: u32, _tiles: Tiles }

/// The tiles stay on while the test runs.
struct Tiles(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl Tiles {
    fn on() -> Tiles {
        let guard = super::tiled_base::SWITCH.lock().unwrap_or_else(|e| e.into_inner());
        rabbithole_engine::tiles::set_test_override(Some(true));
        super::super::tiled::set_transport_test_override(Some(true));
        Tiles(guard)
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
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
        let tiles = Tiles::on();
        let (sink, rx) = sink_raw();
        let id = unique_tab();
        let mut t = Tab { h: spawn(id, &sink), rx, id, gens: HashMap::new(), frames: 0, _tiles: tiles };
        load(&t.h, html);
        t.frame(Duration::from_secs(20), |f| f.content.1 > 10_000.0).expect("the page");
        t.drain(Duration::from_millis(400));
        t
    }

    /// The next frame that satisfies `pred`. Of every frame: well formed, and no
    /// tile goes back to an older generation (the browser would end the renderer).
    fn frame(&mut self, time: Duration, mut pred: impl FnMut(&Frame) -> bool) -> Option<(Instant, Frame)> {
        let end = Instant::now() + time;
        while let Ok((at, id, msg)) = self.rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            let FromContent::Frame(f) = msg else { continue };
            if id != self.id { continue; }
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
    assert_eq!(shown(&f, 0.0)[10 * 800 + 400], 0x00_ff00, "what lies above the bar, at the top of the page");
    let own = { t.frame(Duration::from_secs(8), |f| f.scroll.1 == y); t.drain(Duration::from_millis(700)) };
    if let Some(own) = own { assert!(shown(&own, y) == px, "not the pixels the page paints"); }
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
