//! Animations a compositor drives (`ToContent::Compositor(true)`): an element
//! whose animation changes only its transform and opacity is rastered once
//! into a layer of its own and each tick sends layer properties instead of
//! tiles; with the compositor off nothing differs from before; and what a
//! compositor draws (a layer moved and faded by its properties, here by the
//! CPU: `Frame::present`) matches rastering the element at every step.
use super::layer_tiles::max_delta;
use super::tiled_base::{present, stats, Dev, DEV1, SWITCH};
use super::*;
use crate::gui::content::tiles::{LayerProps, TileLayerKind};

/// A page with a fixed header, text, and the element `#a` (absolutely placed, 60 x 60, text inside) animated by `css`.
fn page(keyframes: &str, animation: &str) -> String {
    let mut text = String::new();
    for i in 0..30 {
        text += &format!("<p style='margin:0;padding:10px 20px;background:hsl({},40%,88%)'>Post {i} dolor ipsum amet elit adipiscing sit lorem</p>", i * 12);
    }
    format!(
        "<!doctype html><html><head><style>body{{margin:0;font:16px sans-serif}}\
         #bar{{position:fixed;top:0;left:0;right:0;height:40px;background:#223;color:#fff;padding:8px;box-sizing:border-box}}\
         #a{{position:absolute;left:100px;top:300px;width:80px;height:60px;background:#e33;color:#fff;font:bold 20px sans-serif;border-radius:6px;{animation}}}\
         {keyframes}</style></head><body><div id=bar>Header</div><div style='height:48px'></div>{text}<div id=a>Aa Bb</div></body></html>"
    )
}

/// A running tab with the animated page, the compositor on or off.
struct Tab {
    h: ContentHandle,
    rx: Received,
    tab: u64,
    dev: Dev,
    /// What `props_ticks` was as each property message was sent.
    ticks: Arc<Mutex<Vec<u64>>>,
}

impl Tab {
    fn start(html: &str, dev: Dev, compositor: bool) -> Tab {
        Tab::start_with(html, dev, compositor, true)
    }

    fn start_with(html: &str, dev: Dev, compositor: bool, tiles: bool) -> Tab {
        rabbithole_engine::tiles::set_test_override(Some(tiles));
        super::super::tiled_layers::set_layers_test_override(Some(tiles));
        super::super::tiled::set_transport_test_override(Some(tiles));
        let tab = unique_tab();
        let (sink, rx) = sink_raw();
        // (Read here, on the content thread: read by the test it is of another moment than the messages.)
        let ticks: Arc<Mutex<Vec<u64>>> = Arc::default();
        let sent = ticks.clone();
        let sink: Sink = Arc::new(move |tab, epoch, msg| {
            if matches!(msg, FromContent::LayerProps { .. }) { sent.lock().unwrap().push(stats(tab).props_ticks); }
            sink(tab, epoch, msg);
        });
        let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(dev.0, dev.1, dev.2)), sink);
        h.send(ToContent::SetActive(true));
        if compositor {
            h.send(ToContent::Compositor(true));
        }
        load(&h, html);
        Tab { h, rx, tab, dev, ticks }
    }

    /// Everything that arrives for `dur`: frames and layer properties, in order.
    fn collect(&self, dur: Duration) -> Vec<FromContent> {
        let end = Instant::now() + dur;
        let mut out = Vec::new();
        while let Some((_, m)) = wait_for(&self.rx, self.tab, end.saturating_duration_since(Instant::now()), |m| matches!(m, FromContent::Frame(_) | FromContent::LayerProps { .. })) {
            out.push(m);
        }
        out
    }

    /// The same, and longer while fewer than `props` property messages came: a
    /// slow machine has few ticks in `dur`.
    fn collect_props(&self, dur: Duration, props: usize) -> Vec<FromContent> {
        let limit = Instant::now() + Duration::from_secs(60);
        let mut out = self.collect(dur);
        while out.iter().filter(|m| matches!(m, FromContent::LayerProps { .. })).count() < props && Instant::now() < limit {
            out.extend(self.collect(Duration::from_millis(100)));
        }
        out
    }

    /// The last frame after nothing arrives for a while, with every property message that followed it applied.
    fn settled(&self) -> Frame {
        let mut last: Option<Frame> = None;
        let mut wait = Duration::from_secs(60);
        while let Some((_, m)) = wait_for(&self.rx, self.tab, wait, |m| matches!(m, FromContent::Frame(_) | FromContent::LayerProps { .. })) {
            match m {
                FromContent::Frame(f) => last = Some(f),
                FromContent::LayerProps { seq, props } => {
                    if let Some(f) = last.as_mut() {
                        f.apply_layer_props(seq, &props);
                    }
                }
                _ => {}
            }
            wait = Duration::from_millis(700);
        }
        last.expect("a frame")
    }

    fn pixels(&self, f: &Frame) -> Vec<u32> {
        present(f, (0.0, 0.0), self.dev)
    }
}

impl Drop for Tab {
    fn drop(&mut self) {
        rabbithole_engine::tiles::set_test_override(None);
        super::super::tiled_layers::set_layers_test_override(None);
        super::super::tiled::set_transport_test_override(None);
    }
}

fn animated_layers(f: &Frame) -> Vec<(u16, LayerProps)> {
    f.tiles.as_ref().map_or_else(Vec::new, |t| t.tree.layers.iter().filter(|l| l.kind == TileLayerKind::Animated).map(|l| (l.id, l.props.expect("props"))).collect())
}

/// A paused animation shows one fixed step: the same page without and with the compositor, drawn on the CPU.
/// Returns (max channel delta, differing pixels, tiles of the animated layer, props).
fn paused_vs_raster(name: &str, keyframes: &str, dev: Dev) -> (u32, usize, LayerProps) {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let html = page(keyframes, "animation:k 10s linear -3s infinite paused;");
    let plain = Tab::start(&html, dev, false);
    let want = plain.settled();
    assert!(animated_layers(&want).is_empty(), "{name}: the compositor is off");
    let px_want = plain.pixels(&want);
    drop(plain);
    let comp = Tab::start(&html, dev, true);
    let got = comp.settled();
    let layers = animated_layers(&got);
    assert_eq!(layers.len(), 1, "{name}: one animated layer: {:?}", got.tiles.as_ref().map(|t| t.tree.layers.iter().map(|l| l.kind).collect::<Vec<_>>()));
    let px_got = comp.pixels(&got);
    let (m, n) = max_delta(&px_want, &px_got);
    eprintln!("gpu_anim {name}: {n} px differ, max delta {m}, props {:?}", layers[0].1);
    (m, n, layers[0].1)
}

const SLIDE: &str = "@keyframes k{from{transform:translateX(0)}to{transform:translateX(300px)}}";
const FADE: &str = "@keyframes k{from{opacity:1}to{opacity:.2}}";
const SLIDE_FADE: &str = "@keyframes k{from{transform:translate(0,0);opacity:1}to{transform:translate(200px,50px);opacity:.3}}";
const ROTATE: &str = "@keyframes k{from{transform:rotate(0)}to{transform:rotate(90deg)}}";
const SCALE: &str = "@keyframes k{from{transform:scale(1)}to{transform:scale(2.5)}}";
const SLIDE_FRAC: &str = "@keyframes k{from{transform:translateX(0)}to{transform:translateX(100.5px)}}";

#[test]
fn compose_matches_rastering_each_tick_exact_cases() {
    // A translation by whole pixels, an opacity: copies, so the same pixels up to the tile layers' own rounding.
    let (m, n, p) = paused_vs_raster("slide", SLIDE, DEV1);
    assert_eq!(p.transform, [1.0, 0.0, 0.0, 1.0, 90.0, 0.0]);
    assert!(m <= 1, "slide: {n} px differ by up to {m}");
    let (m, n, p) = paused_vs_raster("fade", FADE, DEV1);
    assert!((p.opacity - 0.76).abs() < 0.01, "{p:?}");
    assert!(m <= 2, "fade: {n} px differ by up to {m}");
    let (m, n, _) = paused_vs_raster("slide+fade", SLIDE_FADE, DEV1);
    assert!(m <= 2, "slide+fade: {n} px differ by up to {m}");
}

#[test]
fn compose_matches_rastering_each_tick_resampled_cases() {
    // Anything else is resampled bilinearly: the edges of shapes and glyphs differ from exact coverage.
    // Bound: at most 6% of the element's pixels (80 x 60, a rotation or scale covers more) differ by more than 2 levels and
    // none by more than 200 (a glyph edge); the rest of the page is untouched.
    for (name, kf, tol_px) in [("slide-frac", SLIDE_FRAC, 700usize), ("rotate", ROTATE, 3000), ("scale", SCALE, 5000)] {
        let (m, n, _) = paused_vs_raster(name, kf, DEV1);
        assert!(m <= 230, "{name}: max delta {m}");
        assert!(n <= tol_px, "{name}: {n} px differ");
    }
}

#[test]
fn compose_at_a_fractional_device_scale() {
    // 2.625 device px per CSS px: the properties are in device px.
    let (m, n, p) = paused_vs_raster("slide@2.625", SLIDE, super::tiled_base::DEV2);
    assert!((p.transform[4] - 90.0 * 2.625).abs() < 1e-3, "{p:?}");
    assert!(m <= 230 && n < 8000, "{n} px differ by up to {m}");
}

#[test]
fn compositor_off_never_makes_layers_or_properties() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let html = page(SLIDE, "animation:k 2s linear infinite alternate;");
    let t = Tab::start(&html, DEV1, false);
    let got = t.collect(Duration::from_millis(1800));
    let frames = got.iter().filter(|m| matches!(m, FromContent::Frame(_))).count();
    assert!(frames >= 10, "{frames} frames");
    assert!(got.iter().all(|m| match m { FromContent::Frame(f) => animated_layers(f).is_empty(), _ => false }));
    let s = stats(t.tab);
    assert_eq!((s.props_ticks, s.props_unchanged, s.raster_ticks), (0, 0, 0));
}

#[test]
fn a_compositor_without_tiles_changes_nothing() {
    // The animated layers are tile layers: with the tiles off the page paints as it always did.
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let html = page(SLIDE_FADE, "animation:k 2s linear infinite alternate;");
    let t = Tab::start_with(&html, DEV1, true, false);
    let got = t.collect(Duration::from_millis(1800));
    let frames = got.iter().filter(|m| matches!(m, FromContent::Frame(_))).count();
    assert!(frames >= 10, "{frames} frames");
    assert!(got.iter().all(|m| match m { FromContent::Frame(f) => f.tiles.is_none(), _ => false }), "plain frames only");
    let s = stats(t.tab);
    assert_eq!((s.props_ticks, s.raster_ticks), (0, 0));
}

#[test]
fn ticks_with_the_compositor_send_properties_and_no_tiles() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let html = page(SLIDE_FADE, "animation:k 2s linear infinite alternate;");
    let t = Tab::start(&html, DEV1, true);
    // Wait for the first frame with the animated layer, then watch.
    let first = wait_for(&t.rx, t.tab, Duration::from_secs(60), |m| matches!(m, FromContent::Frame(f) if !animated_layers(f).is_empty())).map(|(_, m)| m);
    let Some(FromContent::Frame(first)) = first else { panic!("no frame with an animated layer") };
    // (Let the page settle: fonts and background tiles make a few frames. On a
    // slow machine that takes longer, so wait for half a second without one.)
    let mut first = first;
    for _ in 0..30 {
        let settle = t.collect(Duration::from_millis(500));
        match settle.iter().rev().find_map(|m| if let FromContent::Frame(f) = m { Some(f.clone()) } else { None }) {
            Some(f) => first = f,
            None => break,
        }
    }
    let seq = first.seq;
    let got = t.collect_props(Duration::from_millis(1800), 15);
    let frames: Vec<&Frame> = got.iter().filter_map(|m| if let FromContent::Frame(f) = m { Some(f) } else { None }).collect();
    let props: Vec<(u64, &Vec<(u16, LayerProps)>)> = got.iter().filter_map(|m| if let FromContent::LayerProps { seq, props } = m { Some((*seq, props)) } else { None }).collect();
    let s = stats(t.tab);
    eprintln!("gpu_anim ticks: {} frames, {} property messages, props_ticks {}, raster_ticks {} from the start", frames.len(), props.len(), s.props_ticks, s.raster_ticks);
    assert!(props.len() >= 15 && props.len() <= 130, "{} property messages", props.len());
    // (A few frames still come: background tiles of the base arrive while the page settles, and on a
    // slow machine (a CI runner) about a third of the ticks still raster. Most ticks are properties.)
    assert!(props.len() > frames.len(), "{} frames for {} property messages", frames.len(), props.len());
    // Every property message is for a frame that was sent, and names its animated layer.
    let mut known = vec![seq];
    for m in &got {
        match m {
            FromContent::Frame(f) => known.push(f.seq),
            FromContent::LayerProps { seq, props } => {
                assert!(known.contains(seq));
                assert!(props.iter().all(|(id, p)| *id >= 1 && p.valid()), "{props:?}");
            }
            _ => {}
        }
    }
    // No frame carries a new tile of the animated layer: it was rastered once.
    let anim_id = animated_layers(&first)[0].0;
    let held = |f: &Frame| f.tiles.as_ref().expect("tiles").updates.iter().filter(|u| u.key.layer == anim_id).map(|u| u.gen).max().unwrap_or(0);
    let gen = held(&first);
    for f in &frames {
        assert_eq!(animated_layers(f).first().map(|l| l.0), Some(anim_id));
        assert_eq!(held(f), gen, "a frame re-rastered the animated layer");
    }
    // Each property message is a tick of its own.
    let ticks = t.ticks.lock().unwrap();
    assert!(ticks.len() >= props.len() && ticks[0] >= 1 && ticks.windows(2).all(|w| w[1] > w[0]), "{} property messages, counted {ticks:?}", props.len());
}

#[test]
fn the_properties_the_ui_applies_follow_the_animation() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    // (Long enough not to turn back while the test looks, however late the first frame is.)
    let html = page(SLIDE, "animation:k 60s linear infinite alternate;");
    let t = Tab::start(&html, DEV1, true);
    let Some((_, FromContent::Frame(mut frame))) = wait_for(&t.rx, t.tab, Duration::from_secs(60), |m| matches!(m, FromContent::Frame(f) if !animated_layers(f).is_empty())) else { panic!("frame") };
    let mut xs = Vec::new();
    // (Ten steps, however long a slow machine takes; the slide turns back after a minute.)
    for m in t.collect_props(Duration::from_millis(1500), 10) {
        match m {
            FromContent::Frame(f) => frame = f,
            FromContent::LayerProps { seq, props } => {
                let damage = frame.apply_layer_props(seq, &props).expect("applies to the frame it follows");
                assert!(!damage.is_empty());
                xs.push(animated_layers(&frame)[0].1.transform[4]);
            }
            _ => {}
        }
    }
    assert!(xs.len() >= 10, "{} steps", xs.len());
    assert!(xs.windows(2).all(|w| w[1] >= w[0]), "the slide moves one way: {xs:?}");
    // The CPU compose of the latest state draws the element where the last properties put it.
    let at = animated_layers(&frame)[0].1.transform[4];
    let px = t.pixels(&frame);
    let x = 100 + at.round() as usize + 10;
    assert_eq!(px[330 * DEV1.0 as usize + x] & 0x00ff_ffff, 0xee3333, "the red box at x {at}");
}

#[test]
fn a_compositor_that_goes_away_gets_ordinary_frames() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let html = page(SLIDE, "animation:k 2s linear infinite alternate;");
    let t = Tab::start(&html, DEV1, true);
    wait_for(&t.rx, t.tab, Duration::from_secs(60), |m| matches!(m, FromContent::Frame(f) if !animated_layers(f).is_empty())).expect("animated frame");
    assert!(t.collect(Duration::from_millis(500)).iter().any(|m| matches!(m, FromContent::LayerProps { .. })));
    t.h.send(ToContent::Compositor(false));
    // A frame without the layer arrives; after it no property message does.
    let mut plain = None;
    let end = Instant::now() + Duration::from_secs(10);
    while let Some((_, m)) = wait_for(&t.rx, t.tab, end.saturating_duration_since(Instant::now()), |m| matches!(m, FromContent::Frame(_))) {
        if let FromContent::Frame(f) = m {
            if animated_layers(&f).is_empty() {
                plain = Some(f);
                break;
            }
        }
    }
    let plain = plain.expect("a frame without animated layers");
    assert!(plain.tiles.is_some());
    let after = t.collect(Duration::from_millis(800));
    assert!(after.iter().all(|m| matches!(m, FromContent::Frame(f) if animated_layers(f).is_empty())), "frames keep coming, with no layer or properties");
    assert!(after.iter().any(|m| matches!(m, FromContent::Frame(_))));
}

#[test]
fn a_finished_animation_leaves_the_final_state_in_ordinary_tiles() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let html = page(SLIDE_FADE, "animation:k 0.5s linear forwards;");
    let plain = Tab::start(&html, DEV1, false);
    let want = plain.settled();
    let px_want = plain.pixels(&want);
    drop(plain);
    let t = Tab::start(&html, DEV1, true);
    let got = t.settled();
    assert!(animated_layers(&got).is_empty(), "the finished animation is no layer");
    let px = t.pixels(&got);
    assert_eq!(max_delta(&px_want, &px).1, 0, "the end state is painted as without a compositor");
}

/// CPU seconds (user + system) the whole process has used.
#[cfg(unix)]
fn process_cpu() -> f64 {
    // SAFETY: getrusage fills a plain struct we own.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) } != 0 {
        return 0.0;
    }
    let t = |v: libc::timeval| v.tv_sec as f64 + v.tv_usec as f64 / 1e6;
    t(ru.ru_utime) + t(ru.ru_stime)
}

/// Not measured off Unix (the benchmark only prints CPU time there).
#[cfg(not(unix))]
fn process_cpu() -> f64 {
    0.0
}

/// Measurement (not a test): the content side's work per animation tick with the compositor off and on,
/// on the pages of `tests/pages/gpu`. `cargo test --profile ci --features jit -p rabbithole bench_animation_ticks -- --ignored --nocapture`.
/// A tick is a frame or a property message. CPU time is the whole process's (the content thread and the raster pool;
/// the fake UI only waits). `RH_BENCH_SECS` sets the length of a run (default 6).
#[test]
#[ignore]
fn bench_animation_ticks() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let secs: u64 = std::env::var("RH_BENCH_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(6);
    let pages = [
        ("anim-transform", include_str!("../../../../../tests/pages/gpu/anim-transform.html")),
        ("anim-opacity", include_str!("../../../../../tests/pages/gpu/anim-opacity.html")),
        ("anim-both", include_str!("../../../../../tests/pages/gpu/anim-both.html")),
    ];
    for (name, html) in pages {
        for run in 0..3 {
            for &compositor in if run % 2 == 0 { &[false, true] } else { &[true, false] } {
                let t = Tab::start(html, DEV1, compositor);
                wait_for(&t.rx, t.tab, Duration::from_secs(60), is_frame).expect("first frame");
                // Let the page settle (tiles, fonts), then measure.
                let _ = t.collect(Duration::from_millis(1500));
                let (cpu0, s0, t0) = (process_cpu(), stats(t.tab), Instant::now());
                let got = t.collect(Duration::from_secs(secs));
                let (cpu, s1, wall) = (process_cpu() - cpu0, stats(t.tab), t0.elapsed().as_secs_f64());
                let frames: Vec<&Frame> = got.iter().filter_map(|m| if let FromContent::Frame(f) = m { Some(f) } else { None }).collect();
                let props = got.iter().filter(|m| matches!(m, FromContent::LayerProps { .. })).count();
                let tiles: usize = frames.iter().map(|f| f.tiles.as_ref().map_or(0, |t| t.updates.iter().filter(|u| matches!(u.data, crate::gui::content::tiles::TileData::Pixels(_))).count())).sum();
                let ticks = (frames.len() + props).max(1);
                eprintln!(
                    "BENCH {name} compositor={} run={run}: wall {wall:.2}s ticks {ticks} (frames {} props {props}) | cpu {:.2} ms/tick ({:.1}% of a core) | tiles sent/tick {:.2} | paints {} rastered tiles {} layer tiles {} props_ticks {} raster_ticks {}",
                    compositor as u8, frames.len(), cpu / ticks as f64 * 1000.0, cpu / wall * 100.0, tiles as f64 / ticks as f64,
                    s1.tiled_paints - s0.tiled_paints, s1.tiles_rastered - s0.tiles_rastered, s1.layer_tiles_rastered - s0.layer_tiles_rastered, s1.props_ticks - s0.props_ticks, s1.raster_ticks - s0.raster_ticks,
                );
            }
        }
    }
}

#[test]
fn animated_layers_over_the_layer_pixel_budget_paint_as_ordinary_layers_with_the_same_pixels() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let html = page(SLIDE_FADE, "animation:k 10s linear -3s infinite paused;");
    let plain = Tab::start(&html, DEV1, false);
    let want = plain.pixels(&plain.settled());
    drop(plain);
    // Room for no tile of pixels at all: every layer of the page is declined.
    super::super::tiled_layers::set_pixel_limit_test_override(Some(1));
    let over = Tab::start(&html, DEV1, true);
    let got = over.settled();
    super::super::tiled_layers::set_pixel_limit_test_override(None);
    assert!(animated_layers(&got).is_empty(), "no animated layer over the budget");
    let (m, n) = max_delta(&want, &over.pixels(&got));
    assert_eq!((m, n), (0, 0), "the layers painted the old way show the animation's current step");
}

/// A fixed box with a scroller in it is cut into three layers: the animation after it is still found.
#[test]
fn an_animation_after_a_layer_cut_in_pieces_keeps_its_place() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    struct Scrollers;
    impl Drop for Scrollers { fn drop(&mut self) { super::super::tiled_layers::set_scrollers_test_override(None); } }
    super::super::tiled_layers::set_scrollers_test_override(Some(true));
    let _scrollers = Scrollers;
    let fixed = "<div style='position:fixed;left:400px;top:100px;width:300px;height:300px;background:#fff;z-index:3'><div style='height:50px;background:#8f8'>top</div>\
        <div style='height:200px;overflow:auto;background:#ffc'><div style='height:900px'>rows</div></div><div style='height:50px;background:#88f'>end</div></div>";
    for after in ["", "<div style='position:fixed;left:0;bottom:0;width:200px;height:30px;background:#a0a;z-index:7'></div><div style='position:relative;z-index:8;height:30px;background:#0aa'></div>"] {
        let html = page(SLIDE_FADE, "z-index:5;animation:k 10s linear -3s infinite paused;").replace("<div id=a>", &format!("{fixed}<div id=a>")).replace("</body>", &format!("{after}</body>"));
        let plain = Tab::start(&html, DEV1, false);
        let want = plain.pixels(&plain.settled());
        drop(plain);
        let comp = Tab::start(&html, DEV1, true);
        let got = comp.settled();
        let layers = got.tiles.as_ref().map(|t| t.tree.layers.iter().map(|l| l.kind).collect::<Vec<_>>());
        assert!(layers.as_ref().is_some_and(|l| l.len() > 4), "the box is one layer: {layers:?}");
        assert_eq!(animated_layers(&got).len(), 1, "{layers:?}");
        let (m, n) = max_delta(&want, &comp.pixels(&got));
        assert!(m <= 2, "{n} px differ by up to {m}: {layers:?}");
    }
}
