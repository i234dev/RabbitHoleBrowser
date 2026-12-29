//! A hidden tab of the isolated Android browser keeps its document but not
//! the pixels it rastered (the browser shows its own snapshot), and showing
//! it again paints the page completely.
use super::tiled_base::{diff, present};
use super::*;

const DEV: (u32, u32, f32) = (800, 600, 1.0);

/// A page taller than the window with colour that changes down the page and an
/// image-free fixed bar, so the base tiles and the layer tiles are both used.
const PAGE: &str = "<!doctype html><body style='margin:0'>\
    <div style='height:3000px;background:linear-gradient(#a33,#33a)'></div>\
    <div style='position:fixed;left:0;top:500px;width:300px;height:60px;background:#2a6;transform:translateZ(0)'>bar</div>\
    <div style='position:absolute;left:100px;top:200px;width:400px;height:300px;background:#fc0;opacity:.8'>text</div></body>";

fn shown(tab: u64, hide: bool) -> (Vec<u32>, usize, usize, usize, usize) {
    rabbithole_engine::tiles::set_test_override(Some(true));
    if hide {
        super::super::worker::TEST_RELEASE_HIDDEN.lock().unwrap().push(tab);
    }
    let (sink, rx) = sink();
    let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(DEV.0, DEV.1, DEV.2)), sink);
    h.send(ToContent::SetActive(true));
    load(&h, PAGE);
    wait_for(&rx, tab, Duration::from_secs(60), is_frame).expect("first frame");
    let first = settle(&h, &rx, tab).expect("settled");
    let before = present(&first, first.scroll, DEV);
    let (mut held_tiles, mut held_layers) = (0, 0);
    if hide {
        h.send(ToContent::SetActive(false));
        h.send(ToContent::Eval("1".into()));
        wait_for(&rx, tab, Duration::from_secs(30), |m| matches!(m, FromContent::EvalResult(_))).expect("hidden");
        let all = super::super::worker::TEST_RETAINED.lock().unwrap();
        let e = all.iter().find(|e| e.0 == tab).expect("the worker released the hidden tab");
        assert!(e.1 > 0, "the tile pool held pixels before the tab was hidden");
        (held_tiles, held_layers) = (e.2, e.3);
        drop(all);
        h.send(ToContent::SetActive(true));
    }
    let again = if hide {
        let Some((_, FromContent::Frame(back))) = wait_for(&rx, tab, Duration::from_secs(30), is_frame) else { panic!("frame after showing") };
        // The screen comes first and is complete, the rows around it follow.
        assert!(present(&back, back.scroll, DEV) == before, "the first frame shows the screen as it was");
        let all = settle(&h, &rx, tab).expect("settled again");
        let rows = |f: &Frame| f.canvas.height;
        assert!(rows(&back) < rows(&all), "{} rows, then {}", rows(&back), rows(&all));
        all
    } else {
        first
    };
    let px = present(&again, again.scroll, DEV);
    rabbithole_engine::tiles::set_test_override(None);
    (px, before.len(), held_tiles, held_layers, before.iter().filter(|&&p| p != before[0]).count())
}

#[test]
fn hiding_releases_the_tile_pool_and_showing_repaints_in_full() {
    let (fresh, _, _, _, _) = shown(unique_tab(), false);
    let (after, n, held_tiles, held_layers, varied) = shown(unique_tab(), true);
    assert!(n > 0 && varied > 0, "the page painted something");
    assert_eq!(held_tiles, 0, "no base tile pixels kept while hidden");
    assert_eq!(held_layers, 0, "no layer tile pixels kept while hidden");
    assert!(after == fresh, "the repaint after showing equals a fresh paint: {}", diff(&after, &fresh, DEV.0));
}

/// Off Android a hidden tab keeps its pixels: a tab switch stays instant.
#[test]
fn a_hidden_tab_off_android_keeps_its_pixels() {
    let tab = unique_tab();
    rabbithole_engine::tiles::set_test_override(Some(true));
    let (sink, rx) = sink();
    let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(DEV.0, DEV.1, DEV.2)), sink);
    h.send(ToContent::SetActive(true));
    load(&h, PAGE);
    wait_for(&rx, tab, Duration::from_secs(60), is_frame).expect("first frame");
    settle(&h, &rx, tab);
    h.send(ToContent::SetActive(false));
    h.send(ToContent::Eval("1".into()));
    wait_for(&rx, tab, Duration::from_secs(30), |m| matches!(m, FromContent::EvalResult(_))).expect("hidden");
    assert!(super::super::worker::TEST_RETAINED.lock().unwrap().iter().all(|e| e.0 != tab), "no release off Android");
    rabbithole_engine::tiles::set_test_override(None);
}

/// The first paint of a tab shown again has no rows around the screen: it serves one scroll
/// position, where no sticky box moves, so its layers are others than those of the next paint.
#[test]
fn a_page_with_sticky_boxes_comes_back_as_it_was_and_scrolls_on() {
    let html = super::layer_tiles::columns_page(4);
    let _turn = super::tiled_base::SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    rabbithole_engine::tiles::set_test_override(Some(true));
    let open = |hides: bool| {
        let tab = unique_tab();
        if hides { super::super::worker::TEST_RELEASE_HIDDEN.lock().unwrap().push(tab); }
        let (sink, rx) = sink();
        let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(DEV.0, DEV.1, DEV.2)), sink);
        h.send(ToContent::SetActive(true));
        load(&h, &html);
        let Some((_, FromContent::Frame(first))) = wait_for(&rx, tab, Duration::from_secs(60), is_frame) else { panic!("first frame") };
        let last = settle(&h, &rx, tab).unwrap_or(first);
        (tab, h, rx, last)
    };
    // (No new frame: the last one holds the new place too.)
    let at = |(tab, h, rx, last): &mut (u64, ContentHandle, Received, Frame), y: f32| {
        h.send(ToContent::Scroll { x: 0.0, y });
        if let Some(f) = settle(h, rx, *tab) { *last = f; }
        present(last, (0.0, y), DEV)
    };
    // Boxes as tall as their column; one that is stuck, and moves in its column.
    for (y, next) in [(420.0, 900.0), (3250.0, 3400.0)] {
        let mut page = open(true);
        let before = at(&mut page, y);
        let (tab, h, rx, last) = &mut page;
        h.send(ToContent::SetActive(false));
        settle(h, rx, *tab);
        h.send(ToContent::SetActive(true));
        let Some((_, FromContent::Frame(back))) = wait_for(rx, *tab, Duration::from_secs(30), is_frame) else { panic!("frame after showing") };
        let px = present(&back, (0.0, y), DEV);
        assert!(px == before, "at {y}, the screen first: {}", diff(&px, &before, DEV.0));
        *last = settle(h, rx, *tab).expect("the rows around it");
        let px = present(last, (0.0, y), DEV);
        assert!(px == before, "at {y}, with the rows around it: {}", diff(&px, &before, DEV.0));
        let (px, fresh) = (at(&mut page, next), at(&mut open(false), next));
        assert!(px == fresh, "from {y} to {next}: {}", diff(&px, &fresh, DEV.0));
    }
    rabbithole_engine::tiles::set_test_override(None);
}

/// The app comes back with a memory warning while another tab of the process
/// reclaims memory: the page in front answers and paints meanwhile, and its
/// own reclaim follows without a further message.
#[cfg(not(windows))]
#[test]
fn a_page_shown_again_does_not_wait_for_the_reclaim_of_another_tab() {
    let tab = unique_tab();
    let (sink, rx) = sink();
    let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(DEV.0, DEV.1, DEV.2)), sink);
    h.send(ToContent::SetActive(true));
    load(&h, PAGE);
    wait_for(&rx, tab, Duration::from_secs(60), is_frame).expect("first frame");
    settle(&h, &rx, tab).expect("settled");
    h.send(ToContent::SetActive(false));
    h.send(ToContent::Eval("1".into()));
    wait_for(&rx, tab, Duration::from_secs(30), |m| matches!(m, FromContent::EvalResult(_))).expect("hidden");

    let reclaimed = || super::super::worker::TEST_RECLAIMED.lock().unwrap().iter().filter(|(t, what)| *t == tab && *what == "trim").count();
    let other = rabbithole_js::alloc::HeldReclaim::new().expect("no reclaim runs");
    // It waited three seconds each time. (On a busy machine one of these may
    // take as long for other reasons.)
    let quick = (0..5).any(|i| {
        h.send(ToContent::SetActive(false));
        // The order of Android: the warning, then the page is in front.
        let start = std::time::Instant::now();
        h.send(ToContent::TrimMemory);
        h.send(ToContent::SetActive(true));
        h.send(ToContent::Eval(format!("document.body.style.background = '#12345{i}'; {i}")));
        wait_for(&rx, tab, Duration::from_secs(60), |m| matches!(m, FromContent::EvalResult(_))).expect("an answer");
        wait_for(&rx, tab, Duration::from_secs(60), is_frame).expect("a frame");
        start.elapsed() < Duration::from_millis(2500)
    });
    assert!(quick, "the page in front stood still");
    // It looks for its turn less and less often: a page at rest stays so.
    let turns = || super::super::worker::TEST_LOOP_TURNS.lock().unwrap().iter().find(|e| e.0 == tab).map_or(0, |e| e.1);
    std::thread::sleep(Duration::from_secs(2));
    let before = turns();
    std::thread::sleep(Duration::from_secs(4));
    assert!(turns() - before <= 8, "{} turns in four seconds", turns() - before);
    assert_eq!(reclaimed(), 0, "the other one still runs");
    drop(other);
    let end = std::time::Instant::now() + Duration::from_secs(60);
    while reclaimed() == 0 {
        assert!(std::time::Instant::now() < end, "its own never ran");
        std::thread::sleep(Duration::from_millis(10));
    }
}
