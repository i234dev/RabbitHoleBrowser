//! Page scrolling to negative x: a `vertical-rl` document overflows to the
//! left of its scroll origin, and the UI and content threads must agree on
//! the position there. Horizontal documents keep the range `[0, max]`.

use super::*;
use crate::gui::content::Frame;
use crate::gui::snapshots::{headless_app, lock};
use crate::gui::tab::Tab;
use crate::gui::App;

fn page(mode: &str) -> String {
    format!("<!doctype html><html style='writing-mode:{mode}'><body style='margin:0;width:2000px;height:400px'>x</body></html>")
}

/// A content thread showing `html`, its first frame, and a UI holding it.
fn open(tag: &str, html: &str) -> (ContentHandle, Received, u64, Frame, App) {
    let (sink, rx) = sink();
    let tab = unique_tab();
    let h = spawn(tab, &sink);
    load(&h, html);
    let (_, m) = wait_for(&rx, tab, Duration::from_secs(10), is_frame).expect("frame");
    let FromContent::Frame(frame) = m else { unreachable!() };
    let mut app = headless_app(tag);
    app.canvas.resize(800, 600);
    app.settings.smooth_scrolling = false;
    let mut t = Tab::new(1);
    t.frame = Some(frame.clone());
    app.tabs.push(t);
    app.active = 0;
    (h, rx, tab, frame, app)
}

/// Run `js` and return where the content thread says the page scrolled to.
fn script_scroll(h: &ContentHandle, rx: &Received, tab: u64, js: &str) -> (f32, f32) {
    h.send(ToContent::Eval(js.into()));
    let (_, m) = wait_for(rx, tab, Duration::from_secs(10), |m| matches!(m, FromContent::ScrollTo { .. })).expect("scroll request");
    match m {
        FromContent::ScrollTo { x, y } => (x, y),
        _ => unreachable!(),
    }
}

#[test]
fn vertical_rl_page_pans_to_negative_x_in_ui_and_content() {
    let _guard = lock();
    let (h, rx, tab, frame, mut app) = open("vertical-rl-scroll", &page("vertical-rl"));
    let min = frame.min_scroll_x;
    assert!(min < -1000.0, "{min}");
    // The user's wheel and pan steps.
    app.scroll_by(-500.0, 0.0);
    assert_eq!(app.tabs[0].scroll, (-500.0, 0.0));
    app.scroll_by(-10_000.0, 0.0);
    assert_eq!(app.tabs[0].scroll, (min, 0.0));
    app.scroll_by(20_000.0, 0.0);
    assert_eq!(app.tabs[0].scroll, (0.0, 0.0));
    // The content thread takes the same position (seen by a relative scroll).
    h.send(ToContent::Scroll { x: -500.0, y: 0.0 });
    assert_eq!(script_scroll(&h, &rx, tab, "scrollBy(-10, 0)"), (-510.0, 0.0));
    // A script's scroll ends at the same x on both sides.
    let at = script_scroll(&h, &rx, tab, "scrollTo(-700, 0)");
    assert_eq!(at, (-700.0, 0.0));
    // (The UI's handling of that message.)
    app.tabs[0].scroll = at;
    app.scroll_by(-10.0, 0.0);
    assert_eq!(app.tabs[0].scroll, (-710.0, 0.0));
}

#[test]
fn horizontal_page_keeps_scroll_x_from_zero() {
    let _guard = lock();
    let (h, rx, tab, frame, mut app) = open("horizontal-scroll", &page("horizontal-tb"));
    assert_eq!(frame.min_scroll_x, 0.0);
    app.scroll_by(-500.0, 0.0);
    assert_eq!(app.tabs[0].scroll, (0.0, 0.0));
    app.scroll_by(10_000.0, 0.0);
    // The far end is the document width less the width the UI shows.
    assert_eq!(frame.content.0, 2000.0);
    assert_eq!(app.tabs[0].scroll, (frame.content.0 - app.css_viewport().width, 0.0));
    h.send(ToContent::Scroll { x: -500.0, y: 0.0 });
    assert_eq!(script_scroll(&h, &rx, tab, "scrollBy(10, 0)"), (10.0, 0.0));
}
