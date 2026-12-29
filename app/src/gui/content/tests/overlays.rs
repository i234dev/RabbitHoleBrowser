//! The user takes away what lies over the page, and brings it back: what the
//! UI is told, so that the wheel and the finger scroll the page.
use super::*;
use rabbithole_engine::overlays::Left;

macro_rules! page {
    ($name:literal) => { include_str!(concat!("../../../../../tests/pages/overlays/", $name, ".html")) };
}

/// The page, its answers and the number of the document.
fn open(html: &str) -> (ContentHandle, Received, u32) {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, html);
    let number = committed(&rx);
    wait_for(&rx, 1, Duration::from_secs(20), is_frame).expect("first frame");
    (h, rx, number)
}

fn committed(rx: &Received) -> u32 {
    let (_, m) = wait_for(rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::Committed { .. })).expect("a document");
    let FromContent::Committed { load, .. } = m else { unreachable!() };
    load
}

fn remove(h: &ContentHandle, rx: &Received, load: u32, ask: u32) -> OverlaysDone {
    h.send(ToContent::RemoveOverlays { ask, load, anyway: false });
    let answer = |m: &FromContent| matches!(m, FromContent::OverlaysDone { ask: a, .. } if *a == ask);
    let (_, m) = wait_for(rx, 1, Duration::from_secs(20), answer).expect("an answer");
    let FromContent::OverlaysDone { done, .. } = m else { unreachable!() };
    done
}

fn told_lock(rx: &Received, locked: bool) {
    wait_for(rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::State(s) if s.scroll_lock_y == locked)).expect("the state of the lock");
}

#[test]
fn the_page_under_a_sheet_scrolls_until_the_sheet_is_back() {
    let (h, rx, load) = open(page!("sheet-closed"));
    assert_eq!(remove(&h, &rx, load, 3), OverlaysDone { hidden: true, freed: true, ..Default::default() });
    told_lock(&rx, false);
    h.send(ToContent::ShowOverlays { load });
    told_lock(&rx, true);
}

#[test]
fn a_page_fixed_in_place_is_scrolled_to_its_place() {
    let (h, rx, load) = open(page!("body-fixed"));
    h.send(ToContent::RemoveOverlays { ask: 1, load, anyway: false });
    wait_for(&rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::ScrollTo { y, .. } if *y == 300.0)).expect("the old place");
}

#[test]
fn what_stays_is_said() {
    let (h, rx, load) = open(page!("sign-in"));
    assert_eq!(remove(&h, &rx, load, 1), OverlaysDone { left: Some(Left::SignIn), ..Default::default() });
    let (h, rx, load) = open("<p>plain</p>");
    assert_eq!(remove(&h, &rx, load, 2), OverlaysDone::default());
}

/// What the user said of one page is not done to the next.
#[test]
fn a_wish_for_the_last_document_leaves_this_one_alone() {
    let (h, rx, load) = open(page!("sheet-open"));
    h.send(ToContent::RemoveOverlays { ask: 1, load: load.wrapping_add(1), anyway: false });
    assert_eq!(remove(&h, &rx, load, 2), OverlaysDone { hidden: true, freed: true, ..Default::default() }, "untouched until then");
    h.send(ToContent::ShowOverlays { load: load.wrapping_add(1) });
    h.send(ToContent::Eval("getComputedStyle(document.querySelector('app-sheet').shadowRoot.querySelector('.sheet')).display".into()));
    let (_, m) = wait_for(&rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::EvalResult(_))).expect("an answer");
    assert!(matches!(m, FromContent::EvalResult(r) if r.contains("none")), "nor is it undone");
}
