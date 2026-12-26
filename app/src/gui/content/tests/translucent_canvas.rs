//! A translucent background of the page's canvas is painted once over white,
//! in the tab's own pixels and where the browser has none of them yet.
use super::tiled_base::{present, Dev, DEV1, DEV2, SWITCH};
use super::*;

/// Half red over white, once.
fn once(px: u32) -> bool {
    let (r, g, b) = (px >> 16 & 0xff, px >> 8 & 0xff, px & 0xff);
    r == 0xff && (0x7e..=0x80).contains(&g) && g == b
}

fn frame_of(html: &str, dev: Dev, tiles: bool, then: Option<&str>) -> Frame {
    rabbithole_engine::tiles::set_test_override(Some(tiles));
    super::super::tiled::set_transport_test_override(Some(tiles));
    let tab = unique_tab();
    let (sink, rx) = sink_raw();
    let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(dev.0, dev.1, dev.2)), sink);
    h.send(ToContent::SetActive(true));
    load(&h, html);
    let mut frame = settle(&h, &rx, tab).expect("a frame");
    if let Some(script) = then {
        h.send(ToContent::Eval(script.into()));
        frame = settle(&h, &rx, tab).expect("a frame after the change");
    }
    frame
}

#[test]
fn a_translucent_canvas_background_is_painted_once() {
    let _turn = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let mut wrong = Vec::new();
    for on in ["html", "body"] {
        let html = format!("<!doctype html><style>{on}{{background:rgba(255,0,0,.5)}}body{{margin:0;height:3000px}}#a{{width:20px;height:20px;background:#00f}}</style><div id=a></div>");
        for dev in [DEV1, DEV2] {
            for tiles in [false, true] {
                for then in [None, Some("document.getElementById('a').style.background = '#0f0'")] {
                    let f = frame_of(&html, dev, tiles, then);
                    let px = present(&f, (0.0, 0.0), dev);
                    // The page, away from the box; and past the pixels it sent.
                    let at = |x: u32, y: u32| px[(y * dev.0 + x) as usize] & 0xff_ffff;
                    let below = present(&f, (0.0, 100_000.0), dev)[0] & 0xff_ffff;
                    for (what, color) in [("page", at(dev.0 / 2, dev.1 / 2)), ("beside the change", at(dev.0 / 2, 5)), ("no pixels yet", below)] {
                        if !once(color) { wrong.push(format!("{on}, scale {}, tiles {tiles}, changed {}: {what} {color:06x}", dev.2, then.is_some())); }
                    }
                }
            }
        }
    }
    rabbithole_engine::tiles::set_test_override(None);
    super::super::tiled::set_transport_test_override(None);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
