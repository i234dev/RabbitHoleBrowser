//! An embedded document without an opaque background (its frame has a
//! transparent background in the page that embeds it): every pixel of it is in
//! the premultiplied layers of the frame, over a white canvas, and the layers
//! over white show what the same document shows today.
#![cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
use super::tiled_base::{present, Dev, DEV1, SWITCH};
use super::*;
use crate::gui::content::{Backdrop, Pixels};
use crate::gui::ipc::embedding::Embedding;

struct Tab {
    h: ContentHandle,
    rx: Received,
    tab: u64,
    last: Frame,
}

impl Tab {
    fn new(html: &str, embedded: bool) -> Tab {
        Tab::sized(html, embedded, DEV1)
    }

    fn sized(html: &str, embedded: bool, dev: Dev) -> Tab {
        let tab = unique_tab();
        let mut cfg = config(ViewSize::new(dev.0, dev.1, dev.2));
        if embedded {
            cfg.embedding = Some(Embedding {
                name: String::new(), partition: 0, ancestors: vec!["https://parent.test".to_string()],
                origin_sandboxed: false, sandbox_flags: 0,
                scripts_disabled: false, margins: Default::default(), forms_disabled: false, popups_disabled: false,
                frame_policy: Vec::new(), delegation: Default::default(),
            });
        }
        let (sink, rx) = sink();
        let h = ContentHandle::spawn(tab, 1, cfg, sink.clone());
        h.send(ToContent::SetActive(true));
        load(&h, html);
        let Some((_, FromContent::Frame(first))) = wait_for(&rx, tab, Duration::from_secs(60), is_frame) else { panic!("no first frame") };
        let last = settle(&h, &rx, tab).unwrap_or(first);
        Tab { h, rx, tab, last }
    }

    fn send(&mut self, msg: ToContent) -> Frame {
        self.h.send(msg);
        if let Some(f) = settle(&self.h, &self.rx, self.tab) {
            self.last = f;
        }
        self.last.clone()
    }

    fn scroll(&mut self, y: f32) -> Frame {
        self.send(ToContent::Scroll { x: 0.0, y })
    }
}

/// What the viewport shows of `frame` at the scroll it was painted for, or at `y`.
fn shown(frame: &Frame, y: f32) -> Vec<u32> {
    present(frame, (0.0, y), DEV1)
}

/// The same with a black canvas below the layers: what has no alpha stays black.
fn over_black(frame: &Frame, y: f32) -> Vec<u32> {
    let mut f = frame.clone();
    let (width, height) = (f.canvas.width, f.canvas.height);
    f.canvas = Arc::new(Pixels { width, height, data: vec![0; width as usize * height as usize].into() });
    shown(&f, y)
}

#[track_caller]
fn same_within_one(a: &[u32], b: &[u32], what: &str) { same_within(1, a, b, what); }

#[track_caller]
fn same_within(most: u32, a: &[u32], b: &[u32], what: &str) {
    assert_eq!(a.len(), b.len(), "{what}");
    let far = |x: u32, y: u32| [0, 8, 16].iter().any(|s| (x >> s & 0xff).abs_diff(y >> s & 0xff) > most);
    let bad: Vec<usize> = (0..a.len()).filter(|&i| far(a[i], b[i])).collect();
    if let Some(&i) = bad.first() {
        panic!("{what}: {} pixels differ, the first at ({}, {}): {:08x} and {:08x}", bad.len(), i % DEV1.0 as usize, i / DEV1.0 as usize, a[i], b[i]);
    }
}

#[track_caller]
fn assert_clear(f: &Frame, dark: bool, what: &str) {
    assert_eq!(f.backdrop, Backdrop::Clear { dark }, "{what}");
    assert!(f.canvas.data.iter().all(|&p| p & 0x00ff_ffff == 0x00ff_ffff), "{what}: the canvas holds pixels of the document");
    assert!(f.unders.is_empty(), "{what}");
}

const TEXT_ROWS: &str = "<script>for(var i=0;i<60;i++){var p=document.createElement('p');p.style.cssText='margin:0 0 0 '+(i%7)*20+'px;height:40px;width:300px;background:rgba('+(i*37%255)+',90,200,'+(i%3?1:0.4)+')';p.textContent='row '+i+' of a document without a background';document.getElementById('rows').appendChild(p)}</script>";

/// A document with rows that have opaque and translucent backgrounds, `extra` before them.
fn document(style: &str, extra: &str) -> String {
    format!("<!doctype html><html><head><style>body{{margin:0;font:16px sans-serif}}{style}</style></head><body>{extra}<div id=rows></div>{TEXT_ROWS}</body></html>")
}

fn documents() -> Vec<(&'static str, String)> {
    vec![
        ("plain", document("", "<p>no fixed or sticky content</p>")),
        ("fixed and sticky", document("",
            "<div style='height:90px;background:rgba(0,160,0,0.3)'>before the split</div>\
             <div style='position:fixed;left:0;top:0;width:500px;height:36px;background:rgba(200,0,0,0.6)'>a fixed bar</div>\
             <div style='position:sticky;top:40px;width:400px;height:30px;background:#3a3'>a sticky bar</div>\
             <div style='position:fixed;right:10px;bottom:10px;width:60px;height:60px;border-radius:30px;background:#06c'></div>")),
        // No plan can split a fixed box inside a group: the page is painted for one scroll.
        ("fixed inside a group", document("",
            "<div style='opacity:0.7'><div style='position:fixed;left:20px;top:100px;width:200px;height:50px;background:#c60'>nested</div></div>")),
        // The list depends on the page scroll.
        ("fixed background", document("",
            "<div style='height:500px;background:linear-gradient(rgba(255,0,0,0.5),rgba(0,0,255,0.5)) fixed'>fixed background</div>")),
        ("empty", "<!doctype html><html><body></body></html>".to_string()),
    ]
}

/// For the whole process: whoever switches holds `SWITCH`, and so does every
/// test whose pictures depend on it.
fn switch_tiles(on: Option<bool>) {
    rabbithole_engine::tiles::set_test_override(on);
    super::super::tiled_layers::set_layers_test_override(on);
    super::super::tiled::set_transport_test_override(on);
}

/// Every document, embedded and not, at the same scroll positions.
fn compare(tiles: bool) {
    let _lock = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    switch_tiles(Some(tiles));
    for (name, html) in documents() {
        let mut top = Tab::new(&html, false);
        let mut embedded = Tab::new(&html, true);
        for y in [0.0, 300.0, 340.0, 1500.0, 0.0] {
            let what = format!("{name}, tiles {tiles}, scroll {y}");
            let want = top.scroll(y);
            let got = embedded.scroll(y);
            assert_eq!(want.backdrop, Backdrop::Opaque, "{what}: a document that is not embedded");
            assert_clear(&got, false, &what);
            let at = if name == "empty" { 0.0 } else { y };
            same_within_one(&shown(&got, at), &shown(&want, at), &what);
            // The margin right of the rows holds nothing: it has no alpha.
            assert_eq!(over_black(&got, at)[500 * DEV1.0 as usize + 700] & 0x00ff_ffff, 0, "{what}");
        }
    }
    switch_tiles(None);
}

#[test]
fn the_layers_of_a_clear_document_over_white_show_it_as_today() {
    compare(false);
}

#[test]
fn the_tiled_layers_of_a_clear_document_over_white_show_it_as_today() {
    compare(true);
}

#[test]
fn a_translucent_background_is_in_the_layers_exactly_once() {
    let _lock = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let tab = Tab::new("<!doctype html><html style='background:rgba(0,0,255,0.5)'><body></body></html>", true);
    let f = &tab.last;
    assert_clear(f, false, "translucent");
    let at = 300 * DEV1.0 as usize + 400;
    same_within_one(&[shown(f, 0.0)[at]], &[0x7f7fff], "over white");
    same_within_one(&[over_black(f, 0.0)[at]], &[0x000080], "over black");
}

#[test]
fn the_color_scheme_of_a_clear_document_goes_with_its_frames() {
    let _lock = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let mut tab = Tab::new("<!doctype html><html style='color-scheme:dark'><body><p>dark</p></body></html>", true);
    assert_clear(&tab.last, true, "dark");
    let f = tab.send(ToContent::Eval("document.documentElement.style.colorScheme='light'".into()));
    assert_clear(&f, false, "light");
}

/// On its own a dark page lies on a dark canvas; embedded it says nothing of it.
#[test]
fn a_dark_page_without_a_background_is_dark_on_its_own() {
    let _lock = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    for (background, own) in [("none", 0x121212), ("rgba(0,128,0,.5)", 0x094909)] {
        let html = format!("<!doctype html><html style='color-scheme:dark;background:{background}'><body style='height:3000px'>");
        let mut top = Tab::new(&html, false);
        for y in [0.0, 300.0, 1500.0] {
            let f = top.scroll(y);
            assert_eq!(f.backdrop, Backdrop::Opaque);
            assert!(shown(&f, y).iter().all(|&p| p & 0x00ff_ffff == own), "{background} at {y}");
        }
        assert_clear(&Tab::new(&html, true).last, true, background);
    }
}

#[test]
fn an_opaque_embedded_document_is_painted_as_before() {
    let _lock = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    for html in [document("html{background:#fed}", ""), document("body{background:#123}", "<div style='position:fixed;top:0;width:100px;height:30px;background:red'></div>")] {
        let mut top = Tab::new(&html, false);
        let mut embedded = Tab::new(&html, true);
        for y in [0.0, 300.0] {
            let want = top.scroll(y);
            let got = embedded.scroll(y);
            assert_eq!(got.backdrop, Backdrop::Opaque);
            assert_eq!(got.canvas.data[..], want.canvas.data[..]);
            assert_eq!(got.layers.len(), want.layers.len());
        }
    }
}

const EFFECT: &str = "position:fixed;top:20px;left:20px;width:200px;height:60px;background:rgba(255,200,0,0.5)";

#[test]
fn effects_that_read_below_keep_a_frame_opaque() {
    let _lock = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    for (page, style) in [("", "backdrop-filter:blur(4px)"), ("html{background:rgba(0,0,255,0.3)}", "backdrop-filter:blur(4px)"), ("html{background:rgba(0,0,255,0.3)}", "mix-blend-mode:multiply")] {
        let html = document(page, &format!("<div style='{EFFECT};{style}'></div>"));
        let top = Tab::new(&html, false);
        let embedded = Tab::new(&html, true);
        assert_eq!(embedded.last.backdrop, Backdrop::Opaque, "{page} {style}");
        assert_eq!(embedded.last.canvas.data[..], top.last.canvas.data[..], "{page} {style}");
    }
}

/// Without a background of its own the root is a group apart: what blends in
/// it mixes with the document alone, and nothing reads what is below the frame.
#[test]
fn blending_in_a_document_without_a_background_leaves_it_clear() {
    let _lock = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    // The second box is in a group inside the group.
    let html = document("", &format!("<div style='{EFFECT};mix-blend-mode:multiply'></div><div style='isolation:isolate'><div style='position:fixed;top:150px;left:40px;width:90px;height:50px;background:#c60;mix-blend-mode:darken'></div></div>"));
    let mut top = Tab::new(&html, false);
    let mut embedded = Tab::new(&html, true);
    for y in [0.0, 300.0, 340.0] {
        let want = top.scroll(y);
        let got = embedded.scroll(y);
        assert_clear(&got, false, "multiply");
        same_within_one(&shown(&got, y), &shown(&want, y), &format!("multiply at {y}"));
    }
}

#[test]
fn a_background_that_comes_and_goes_changes_what_the_frame_is() {
    let _lock = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let html = document("", "<div style='position:fixed;top:0;width:200px;height:30px;background:rgba(200,0,0,0.6)'></div>");
    let mut top = Tab::new(&html, false);
    let mut embedded = Tab::new(&html, true);
    let first = embedded.scroll(300.0);
    assert_clear(&first, false, "at first");
    top.scroll(300.0);
    for (colour, clear) in [("#cfc", false), ("", true), ("rgba(0,128,0,0.5)", true)] {
        let set = ToContent::Eval(format!("document.documentElement.style.background='{colour}'"));
        let want = top.send(set.clone());
        let got = embedded.send(set);
        if clear { assert_clear(&got, false, colour); } else { assert_eq!(got.backdrop, Backdrop::Opaque); }
        // A layer has one alpha for its three channels, taken from the green
        // one. Each translucent paint rounds each channel by itself: after three
        // (background, row and glyph) another channel can be two levels away.
        let most = if colour.starts_with("rgba") { 2 } else { 1 };
        same_within(most, &shown(&got, 300.0), &shown(&want, 300.0), colour);
    }
}

/// Layers past what a frame message may carry are flattened and sent opaque.
#[test]
fn layers_past_the_message_bound_are_flattened_and_opaque() {
    let _lock = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    switch_tiles(Some(false));
    // (Rows of one colour travel as a few bytes: no two pixels here are alike.)
    let ink = "linear-gradient(45deg,rgba(255,0,0,0.5),rgba(0,0,255,0.5) 40px) 0 0/1000px 1000px";
    let html = format!("<!doctype html><html><body style='margin:0;height:9000px'><div style='height:9000px;background:{ink}'></div><div style='position:fixed;left:0;top:0;width:100%;height:2000px;background:{ink}'></div></body></html>");
    let top = Tab::sized(&html, false, (3000, 2000, 1.0));
    let tab = Tab::sized(&html, true, (3000, 2000, 1.0));
    switch_tiles(None);
    let f = &tab.last;
    assert_eq!(f.backdrop, Backdrop::Opaque);
    assert!(f.layers.is_empty());
    same_within_one(&f.canvas.data[..3000 * 2000], &present(&top.last, (0.0, 0.0), (3000, 2000, 1.0)), "flattened");
}
