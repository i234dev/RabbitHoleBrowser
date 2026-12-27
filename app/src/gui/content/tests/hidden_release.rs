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
