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

const WALL: &str = "<div id=wall class='app-wall' style='position:fixed;inset:0;background:#fff;z-index:9'><p>Get the app to go on</p></div>";

fn until(h: &ContentHandle, rx: &Received, js: &str, wanted: &str) {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        h.send(ToContent::Eval(js.into()));
        let (_, m) = wait_for(rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::EvalResult(_))).expect("an answer");
        if matches!(&m, FromContent::EvalResult(r) if r.contains(wanted)) { return; }
        assert!(Instant::now() < end, "{m:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn shown(h: &ContentHandle, rx: &Received, wanted: &str) {
    until(h, rx, "getComputedStyle(document.querySelector('.app-wall')).display", wanted);
}

/// Nobody asks a second time.
#[test]
fn what_comes_back_goes_by_itself_until_the_user_wants_to_see_it() {
    let (h, rx, load) = open(&format!("{}{WALL}", page!("dialog-press")));
    // (With the wall alone, before a script writes the posts, it is the page.)
    until(&h, &rx, "document.links.length", "60");
    h.send(ToContent::RemoveOverlays { ask: 1, load, anyway: false });
    let (_, m) = wait_for(&rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::OverlaysDone { .. })).expect("an answer");
    let FromContent::OverlaysDone { done, rules, .. } = m else { unreachable!() };
    assert_eq!((done, rules), (OverlaysDone { hidden: true, ..Default::default() }, vec!["#wall".to_string()]));
    h.send(ToContent::Eval("wall.replaceWith(wall.cloneNode(true)); 1".into()));
    wait_for(&rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::EvalResult(_))).unwrap();
    shown(&h, &rx, "none");
    h.send(ToContent::ShowOverlays { load });
    shown(&h, &rx, "block");
}

/// The settings say which sites the user chose, for the page that is open too.
#[test]
fn a_site_the_user_chose_shows_no_wall() {
    let (h, rx, _) = open(&format!("{}{WALL}", page!("dialog-press")));
    shown(&h, &rx, "block");
    let site = |site: &str| {
        let mut s = ContentSettings::new(true, true, false);
        s.overlays.insert(site.into(), format!("{site}##.app-wall\n"));
        s
    };
    h.send(ToContent::Settings(site("other.test")));
    shown(&h, &rx, "block");
    h.send(ToContent::Settings(site("example.test")));
    shown(&h, &rx, "none");
    h.send(ToContent::Settings(ContentSettings::new(true, true, false)));
    shown(&h, &rx, "block");
}
