//! The user takes away what lies over the page, and brings it back: what the
//! UI is told, so that the wheel and the finger scroll the page.
use super::*;
use rabbithole_engine::overlays::Left;

macro_rules! page {
    ($name:literal) => { include_str!(concat!("../../../../../tests/pages/overlays/", $name, ".html")) };
}

fn open(html: &str) -> (ContentHandle, Received) {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, html);
    wait_for(&rx, 1, Duration::from_secs(20), is_frame).expect("first frame");
    (h, rx)
}

fn remove(h: &ContentHandle, rx: &Received, ask: u32) -> OverlaysDone {
    h.send(ToContent::RemoveOverlays { ask });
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
    let (h, rx) = open(page!("sheet-closed"));
    assert_eq!(remove(&h, &rx, 3), OverlaysDone { hidden: true, freed: true, ..Default::default() });
    told_lock(&rx, false);
    h.send(ToContent::ShowOverlays);
    told_lock(&rx, true);
}

#[test]
fn a_page_fixed_in_place_is_scrolled_to_its_place() {
    let (h, rx) = open(page!("body-fixed"));
    h.send(ToContent::RemoveOverlays { ask: 1 });
    wait_for(&rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::ScrollTo { y, .. } if *y == 300.0)).expect("the old place");
}

#[test]
fn what_stays_is_said() {
    let (h, rx) = open(page!("sign-in"));
    assert_eq!(remove(&h, &rx, 1), OverlaysDone { left: Some(Left::SignIn), ..Default::default() });
    let (h, rx) = open("<p>plain</p>");
    assert_eq!(remove(&h, &rx, 2), OverlaysDone::default());
}
