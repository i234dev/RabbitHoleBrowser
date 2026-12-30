//! "Remove intrusive overlays" on pages that do what intrusive ones do, and
//! on those it has to leave alone (`tests/pages/overlays`).

use rabbithole_engine::net::Url;
use rabbithole_engine::overlays::{Left, Removed};
use rabbithole_engine::{Engine, Modifiers, Page, TouchPhase, Viewport};

macro_rules! page {
    ($name:literal) => { include_str!(concat!("../../../tests/pages/overlays/", $name, ".html")) };
}

const M: Modifiers = Modifiers { ctrl: false, shift: false, alt: false, meta: false };

fn engine() -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e
}

fn load(e: &mut Engine, html: &str) -> Page {
    let mut page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 400.0, height: 700.0 });
    e.tick(&mut page);
    page
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn locked(e: &Engine, page: &Page) -> bool {
    e.viewport_scroll_lock(page).1
}

/// The post under the middle of the viewport can be used.
fn reachable(page: &Page) -> bool {
    let main = page.doc.find_element("main").unwrap();
    page.node_at_viewport(200.0, 350.0).is_some_and(|n| n == main || page.doc.is_ancestor(main, n))
}

#[test]
fn a_sheet_in_a_shadow_tree_goes_and_the_page_scrolls() {
    for html in [page!("sheet-open"), page!("sheet-closed")] {
        let mut e = engine();
        let mut page = load(&mut e, html);
        let before = eval(&e, &mut page, "document.documentElement.outerHTML + document.styleSheets.length");
        assert!(locked(&e, &page) && !reachable(&page) && !e.overlays_removed(&page));
        assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 2, freed: true, ..Default::default() });
        assert!(!locked(&e, &page) && reachable(&page) && e.overlays_removed(&page));
        // The page finds the same tree, and says again what it said.
        assert_eq!(eval(&e, &mut page, "document.documentElement.outerHTML + document.styleSheets.length"), before);
        eval(&e, &mut page, "document.body.className = ''; document.body.className = 'stop-scroll'");
        e.tick(&mut page);
        assert!(!locked(&e, &page));
        assert!(e.show_overlays(&mut page).is_some());
        assert!(locked(&e, &page) && !reachable(&page) && !e.overlays_removed(&page));
    }
}

/// Nobody but the user did anything: observers are told all the same.
#[test]
fn observers_hear_that_a_sheet_went_and_came_back() {
    let mut e = engine();
    let mut page = load(&mut e, page!("sheet-open"));
    eval(&e, &mut page, "window.said = []; const sheet = document.querySelector('*:not(:defined)').shadowRoot.querySelector('.sheet');
        new ResizeObserver(l => said.push(l[0].contentRect.height > 0 ? 'big' : 'none')).observe(sheet);
        new IntersectionObserver(l => said.push(l[0].isIntersecting ? 'in' : 'out')).observe(sheet)");
    let said = |e: &mut Engine, page: &mut Page| {
        for _ in 0..3 {
            e.start -= std::time::Duration::from_secs(1);
            e.tick(page);
            let _ = e.update_rendering(page);
        }
        eval(e, page, "said.splice(0).sort().join(' ')")
    };
    assert_eq!(said(&mut e, &mut page), "big in");
    assert_eq!(said(&mut e, &mut page), "");
    e.remove_overlays(&mut page, false);
    assert_eq!(said(&mut e, &mut page), "none out");
    e.show_overlays(&mut page).unwrap();
    assert_eq!(said(&mut e, &mut page), "big in");
}

#[test]
fn a_body_fixed_in_place_goes_back_to_where_it_was() {
    let mut e = engine();
    let mut page = load(&mut e, page!("body-fixed"));
    assert!(page.viewport_scroll_end().1 < 1.0);
    assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, freed: true, scroll_to: Some(300.0), ..Default::default() });
    assert!(page.viewport_scroll_end().1 > 300.0 && !locked(&e, &page) && reachable(&page));
    e.show_overlays(&mut page);
    assert!(page.viewport_scroll_end().1 < 1.0 && !reachable(&page));
}

#[test]
fn a_modal_that_is_hidden_holds_nothing() {
    let mut e = engine();
    let mut page = load(&mut e, page!("modal"));
    assert!(!reachable(&page));
    assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, ..Default::default() });
    assert!(reachable(&page));
    assert!(e.cancel_modal(&mut page).is_none(), "Escape is not for a dialog nobody sees");
    assert_eq!(eval(&e, &mut page, "document.getElementById('ask').open"), "true");
    e.show_overlays(&mut page);
    assert!(!reachable(&page) && e.cancel_modal(&mut page).is_some());
}

/// The page looks and scrolls as before, and nothing is there to undo.
fn untouched(e: &Engine, page: &mut Page, left: Option<Left>, what: &str) {
    let look = |page: &Page| {
        let on_top: Vec<_> = (0..70).map(|i| page.node_at_viewport(20.0 + (i % 7) as f32 * 60.0, 30.0 + (i / 7) as f32 * 65.0)).collect();
        (on_top, e.viewport_scroll_lock(page), page.viewport_scroll_end(), page.page_scroll)
    };
    e.restyle(page);
    let before = look(page);
    assert_eq!(e.remove_overlays(page, false), Removed { left, ..Default::default() }, "{what}");
    assert_eq!(look(page), before, "{what}");
    assert!(!e.overlays_removed(page), "{what}");
}

#[test]
fn what_the_user_needs_stays() {
    for (what, html, left) in [
        ("sign in", page!("sign-in"), Some(Left::SignIn)),
        ("payment", page!("payment"), Some(Left::SignIn)),
        ("menu", page!("menu"), None),
        ("application", page!("app"), None),
    ] {
        let mut e = engine();
        let mut page = load(&mut e, html);
        untouched(&e, &mut page, left, what);
    }
}

#[test]
fn a_dialog_stays_when_the_user_opened_it_or_wrote_in_it() {
    let mut e = engine();
    let mut page = load(&mut e, page!("dialog-press"));
    untouched(&e, &mut page, None, "a page with nothing over it");
    e.click_at(&mut page, 20.0, 20.0, M);
    assert!(locked(&e, &page) && !reachable(&page));
    untouched(&e, &mut page, Some(Left::Opened), "opened by a press");
    // The same dialog, opened by the page.
    let mut page = load(&mut e, page!("dialog-press"));
    eval(&e, &mut page, "document.getElementById('open').click()");
    assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, freed: true, ..Default::default() });

    let mut page = load(&mut e, page!("typed"));
    let mail = page.doc.element_by_id("mail").unwrap();
    page.doc.set_control_value(mail, Some("me@example.test"));
    page.doc.note_user_entry(mail);
    untouched(&e, &mut page, Some(Left::Typed), "typed text");
    // Without it, a form for an e-mail is no sign-in.
    let mut page = load(&mut e, page!("typed"));
    assert_eq!(e.remove_overlays(&mut page, false).hidden, 1);
}

/// All that was seen to come in the click is the backdrop beside the dialog.
#[test]
fn a_dialog_beside_the_backdrop_the_user_opened_stays() {
    let both = "<div id=shade style='display:none;position:fixed;inset:0;background:rgba(0,0,0,.5);z-index:8'></div>\
        <div id=box style='display:none;position:fixed;left:10%;right:10%;top:30%;height:15%;background:#fff;z-index:9'><p>Order the posts?</p><button>Close</button></div>\
        <button id=both style='position:absolute;left:200px;top:0;width:120px;height:40px' onclick=\"shade.style.display = box.style.display = 'block'\">Order</button>";
    let mut e = engine();
    let mut page = load(&mut e, &format!("{}{both}", page!("dialog-press")));
    e.click_at(&mut page, 260.0, 20.0, M);
    assert_eq!(eval(&e, &mut page, "box.style.display"), "block");
    untouched(&e, &mut page, Some(Left::Opened), "a dialog and its backdrop");
    // The same, opened by the page.
    let mut page = load(&mut e, &format!("{}{both}", page!("dialog-press")));
    eval(&e, &mut page, "both.click()");
    assert_eq!(e.remove_overlays(&mut page, false).hidden, 2);
}

#[test]
fn a_header_and_a_button_at_a_corner_stay_when_a_sheet_goes() {
    let bars = "<div id=top style='position:fixed;top:0;left:0;right:0;height:50px;background:#eee;z-index:200'>Forum</div>\
        <div id=chat style='position:fixed;right:10px;bottom:10px;width:50px;height:50px;background:#acf;z-index:1'>?</div>";
    let mut e = engine();
    let mut page = load(&mut e, &format!("{}{bars}", page!("sheet-open")));
    assert_eq!(e.remove_overlays(&mut page, false).hidden, 2);
    for (id, x, y) in [("top", 200.0, 20.0), ("chat", 365.0, 665.0)] {
        assert_eq!(page.node_at_viewport(x, y), page.doc.element_by_id(id));
    }
    let mut page = load(&mut e, &format!("{}{bars}", page!("dialog-press")));
    untouched(&e, &mut page, None, "bars alone");
}

#[test]
fn a_cookie_dialog_is_hidden_and_not_answered() {
    let ask = "<div id=cookies style='position:fixed;inset:0;background:#fff;z-index:9'><p>We use cookies. Do you consent?</p>\
        <button onclick='window.said=1'>Accept all</button><button onclick='window.said=0'>Reject all</button></div>";
    let mut e = engine();
    let mut page = load(&mut e, &format!("{}{ask}", page!("dialog-press")));
    assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, consent: true, once: true, ..Default::default() });
    assert_eq!(eval(&e, &mut page, "String(window.said) + document.cookie"), "undefined");
}

/// The names its buttons have for a reader are sentences, and one of them
/// costs money: nothing here is for the browser to press.
#[test]
fn a_cookie_wall_that_offers_a_subscription_is_known_for_what_it_is() {
    let wall = "<div style='position:fixed;inset:0;background:#fff;z-index:9'><h2>Choose how to go on</h2><p>We and our partners use cookies.</p>\
        <button onclick='window.said=1' aria-label='Pay two euros and go on without any cookies of ours for one month'>Subscribe for 2 euros</button>\
        <button onclick='window.said=2' aria-label='Accept and close: accept that we and our partners treat your data, and close'>Accept and read for free</button></div>";
    let mut e = engine();
    let mut page = load(&mut e, &format!("{}{wall}", page!("dialog-press")));
    assert!(rabbithole_engine::consent::detect(&page).is_none(), "nor does what presses buttons see it");
    assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, consent: true, once: true, ..Default::default() });
    assert_eq!(eval(&e, &mut page, "String(window.said) + document.cookie"), "undefined");
    // Nor when the site draws other words where those of the button were.
    let drawn = wall.replace("<button", "<button class=own").replace("<div", "<style>.own { visibility: hidden } .own::after { visibility: visible; content: 'Read for free' }</style><div");
    let mut page = load(&mut e, &format!("{}{drawn}", page!("dialog-press")));
    assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, consent: true, once: true, ..Default::default() });
    // Nor when those with a name are kept out of sight, and the ones to press have none.
    let nameless = "<button class=its onclick='window.said=3' style='display:block;width:200px;height:38px'></button><style>.its::after { content: 'Read for free' }</style></div>";
    let kept = wall.replace("<button", "<button hidden").replace("</div>", nameless);
    let mut page = load(&mut e, &format!("{}{kept}", page!("dialog-press")));
    assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, consent: true, once: true, ..Default::default() });
    assert_eq!(eval(&e, &mut page, "String(window.said) + document.cookie"), "undefined");
    // A word of it in small print does not make it one.
    let mut page = load(&mut e, &format!("{}{}", page!("dialog-press"), SHEET.replace("45%", "95%").replace("</p>", "</p><small>See our cookie policy</small>")));
    let done = e.remove_overlays(&mut page, false);
    assert_eq!((done.hidden, done.consent, done.once), (1, false, true));
}

/// What is over the page scrolls: it is not the page that does.
#[test]
fn a_notice_with_a_scroller_of_its_own_is_not_the_page() {
    let mut e = engine();
    let mut page = load(&mut e, page!("notice-scrolls"));
    assert!(!reachable(&page) && page.viewport_scroll_end().1 < 1.0);
    assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, freed: true, ..Default::default() });
    assert!(reachable(&page) && page.viewport_scroll_end().1 > 500.0 && !locked(&e, &page));
    e.show_overlays(&mut page).unwrap();
    assert!(!reachable(&page) && page.viewport_scroll_end().1 < 1.0);
}

/// The user asks: a cookie notice goes however little room it takes, and not
/// what it is a small part of, nor when the user opened it.
#[test]
fn a_cookie_notice_goes_whatever_its_size() {
    let ask = "<p>We use cookies. Do you consent?</p><button>Accept all</button><button>Reject all</button><button>Close</button>";
    for place in ["top:0;height:50%", "bottom:0;height:20%", "top:0;height:15%"] {
        let mut e = engine();
        let mut page = load(&mut e, &format!("{}<div id=n style='position:fixed;left:0;right:0;{place};background:#fff;z-index:9'>{ask}</div>", page!("dialog-press")));
        assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, consent: true, once: true, ..Default::default() }, "{place}");
    }
    let mut e = engine();
    let mut page = load(&mut e, &format!("{}<header id=h style='position:fixed;left:0;right:0;top:0;height:24%;background:#fff;z-index:9'><h1>The forum</h1><div id=cookie-banner style='height:40px;overflow:hidden'>{ask}</div></header>", page!("dialog-press")));
    e.remove_overlays(&mut page, false);
    let h = page.doc.element_by_id("h").unwrap();
    assert!(page.layout_rect_of(h).is_some_and(|r| r.h > 0.0));
    let mut page = load(&mut e, &format!("{}<div id=n style='display:none;position:fixed;inset:0;background:#fff;z-index:9'>{ask}</div><script>document.getElementById('open').addEventListener('click', () => document.getElementById('n').style.display = 'block')</script>", page!("dialog-press")));
    e.click_at(&mut page, 20.0, 20.0, M);
    untouched(&e, &mut page, Some(Left::Opened), "cookie settings the user opened");
}

const SHEET: &str = "<div id=sheet style='position:fixed;left:0;right:0;bottom:0;height:45%;background:#fff;z-index:9'><p>Get the app to go on</p><button>Open the app</button></div>";

#[test]
fn a_sheet_that_comes_back_goes_again_without_a_backdrop() {
    let mut e = engine();
    let mut page = load(&mut e, &format!("{}{SHEET}<script>document.body.classList.add('stop-scroll')</script>", page!("dialog-press")));
    assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, freed: true, ..Default::default() });
    eval(&e, &mut page, "sheet.replaceWith(sheet.cloneNode(true))");
    e.tick(&mut page);
    assert!(page.node_at_viewport(200.0, 600.0).is_some_and(|n| n != page.doc.find_element("main").unwrap()));
    assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, ..Default::default() }, "the page is free already");
    untouched_again(&e, &mut page);
    // Undo takes all of it back.
    e.show_overlays(&mut page);
    assert!(locked(&e, &page) && !e.overlays_removed(&page));
}

fn untouched_again(e: &Engine, page: &mut Page) {
    assert_eq!(e.remove_overlays(page, false), Removed::default());
    assert!(!locked(e, page) && e.overlays_removed(page), "what was done stays done");
}

#[test]
fn a_wall_of_few_words_goes_and_an_empty_layer_stays() {
    for (words, hidden) in [("<p>Go on in the app</p>", 1), ("", 0)] {
        let mut e = engine();
        let wall = format!("<div style='position:fixed;inset:0;background:#fff;z-index:9'>{words}</div>");
        let mut page = load(&mut e, &format!("{}{wall}", page!("dialog-press")));
        assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden, ..Default::default() });
        assert_eq!(reachable(&page), hidden == 1);
    }
}

const BAR: &str = "<div id=cart style='position:fixed;left:0;right:0;bottom:0;height:60px;background:#fff;z-index:9'><button>Add to cart</button></div>";
const LISTENS: &str = "<script>for (const t of ['wheel', 'touchmove']) document.addEventListener(t, () => {}, { passive: false })</script>";

#[test]
fn a_bar_at_the_bottom_stays_whatever_the_page_listens_for() {
    for extra in ["", LISTENS] {
        let mut e = engine();
        let mut page = load(&mut e, &format!("{}{BAR}{extra}", page!("dialog-press")));
        untouched(&e, &mut page, None, "a cart");
        assert_eq!(e.wheel_listeners(&page).1, !extra.is_empty());
    }
}

#[test]
fn a_bar_under_a_sheet_is_not_taken_with_it() {
    let mut e = engine();
    let bar = BAR.replace("z-index:9", "z-index:1");
    let mut page = load(&mut e, &format!("{}{bar}{SHEET}<script>document.body.classList.add('stop-scroll')</script>", page!("dialog-press")));
    assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, freed: true, ..Default::default() });
    untouched_again(&e, &mut page);
    let cart = page.doc.element_by_id("cart").unwrap();
    assert!(page.node_at_viewport(300.0, 680.0).is_some_and(|n| n == cart || page.doc.is_ancestor(cart, n)));
}

/// A finger can pull a freed page down to load it again.
#[test]
fn a_freed_page_can_be_pulled_down() {
    let mut e = engine();
    let mut page = load(&mut e, &format!("{}<style>html, .stop-scroll {{ overscroll-behavior: none }}</style>", page!("sheet-open")));
    let pulls = |page: &Page| !e.overscroll_kept(page) && !e.viewport_scroll_lock(page).1 && e.pull_reaches_page(page, (200.0, 100.0), (200.0, 100.0));
    assert!(!pulls(&page));
    e.remove_overlays(&mut page, false);
    assert!(pulls(&page));
    e.show_overlays(&mut page);
    assert!(!pulls(&page));
}

#[test]
fn a_page_that_took_no_presses_takes_them_again() {
    for lock in ["overflow:hidden;pointer-events:none", "pointer-events:none"] {
        let sheet = SHEET.replace("position", "pointer-events:auto;position").replace("45%", "100%");
        let mut e = engine();
        let mut page = load(&mut e, &format!("{}{sheet}<script>document.body.style.cssText = '{lock}'</script>", page!("dialog-press")));
        assert_eq!(e.remove_overlays(&mut page, false).hidden, 1, "{lock}");
        assert!(reachable(&page), "{lock}");
        e.show_overlays(&mut page);
        assert_eq!(eval(&e, &mut page, "getComputedStyle(document.body).pointerEvents"), "none");
    }
}

/// A finger that goes down at (100, `y`) and moves up: did the page keep it?
fn drag(e: &Engine, page: &mut Page, y: f32) -> bool {
    let mut kept = e.touch(page, TouchPhase::Start, 0, 100.0, y, M, true).prevented;
    kept |= e.touch(page, TouchPhase::Move, 0, 100.0, y - 30.0, M, true).prevented;
    e.touch(page, TouchPhase::End, 0, 100.0, y - 30.0, M, true);
    kept
}

#[test]
fn a_page_that_cancels_every_touchmove_scrolls() {
    for html in [page!("touchmove-document"), page!("touchmove-body")] {
        let mut e = engine();
        let mut page = load(&mut e, html);
        page.pointer.touch_compat = true;
        assert!(drag(&e, &mut page, 100.0) && e.wheel(&mut page, 100.0, 100.0, 0.0, 30.0, M).0);
        assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 2, freed: true, ..Default::default() });
        assert!(!drag(&e, &mut page, 100.0) && !e.wheel(&mut page, 100.0, 100.0, 0.0, 30.0, M).0);
        assert!(!e.touch_listeners(&page).0 && !e.wheel_listeners(&page).1, "the UI waits for nobody");
        e.show_overlays(&mut page);
        assert!(drag(&e, &mut page, 100.0) && e.touch_listeners(&page).0 && e.wheel_listeners(&page).1);
    }
}

#[test]
fn what_is_too_large_to_look_at_waits_for_the_user() {
    let mut e = engine();
    let many = "<script>{ const all = document.createDocumentFragment(); for (let i = 0; i < 20100; i++) all.append(document.createElement('i')); sheet.append(all); }</script>";
    let mut page = load(&mut e, &format!("{}{SHEET}{many}<script>document.body.classList.add('stop-scroll')</script>", page!("dialog-press")));
    untouched(&e, &mut page, Some(Left::Large), "a large sheet");
    assert_eq!(e.remove_overlays(&mut page, true), Removed { hidden: 1, freed: true, once: true, ..Default::default() });
    // A password before all that is found, whatever the user says.
    let asks = SHEET.replace("<p>", "<input type=password><p>");
    let mut page = load(&mut e, &format!("{}{asks}{many}<script>document.body.classList.add('stop-scroll')</script>", page!("dialog-press")));
    assert_eq!(e.remove_overlays(&mut page, true), Removed { left: Some(Left::SignIn), ..Default::default() });
}

#[test]
fn a_document_that_opens_in_the_place_of_another_starts_clean() {
    let mut e = engine();
    let mut page = load(&mut e, page!("sheet-open"));
    e.remove_overlays(&mut page, false);
    eval(&e, &mut page, "document.open(); document.write(\"<body style='overflow:hidden;overscroll-behavior:none'><div style='height:3000px'>new</div>\"); document.close()");
    e.tick(&mut page);
    assert!(locked(&e, &page) && e.overscroll_kept(&page) && !e.overlays_removed(&page));
    assert!(e.show_overlays(&mut page).is_none(), "nothing to undo in it");
}

#[test]
fn what_is_beside_an_inert_page_is_in_reach_too() {
    let mut e = engine();
    let mut page = load(&mut e, &format!("{}<header id=top inert style='position:absolute;right:0;top:0;width:90px;height:40px'>Forum</header>{}<script>document.querySelector('main').inert = true</script>", page!("dialog-press"), SHEET.replace("45%", "100%")));
    assert_eq!(e.remove_overlays(&mut page, false).hidden, 1);
    assert!(reachable(&page));
    assert_eq!(page.node_at_viewport(360.0, 20.0), page.doc.element_by_id("top"));
}

/// Something that takes its time to go is not taken for another one.
#[test]
fn a_sheet_with_a_transition_goes_at_once() {
    let mut e = engine();
    let sheet = SHEET.replace("position", "transition:display 5s allow-discrete;position");
    let mut page = load(&mut e, &format!("{}{sheet}<script>document.body.classList.add('stop-scroll')</script>", page!("dialog-press")));
    assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, freed: true, ..Default::default() });
    e.tick(&mut page);
    assert!(page.node_at_viewport(200.0, 600.0).is_none_or(|n| Some(n) != page.doc.element_by_id("sheet")));
}

#[test]
fn handlers_of_the_body_cannot_stop_it_either() {
    let mut e = engine();
    let mut page = load(&mut e, &format!("{}{SHEET}<script>document.body.setAttribute('ontouchmove', 'return false'); document.ontouchmove = e => e.preventDefault();</script>", page!("dialog-press")));
    page.pointer.touch_compat = true;
    assert!(drag(&e, &mut page, 300.0));
    assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, freed: true, ..Default::default() });
    assert!(!drag(&e, &mut page, 300.0) && !e.touch_listeners(&page).0);
    e.show_overlays(&mut page);
    assert!(drag(&e, &mut page, 300.0));
}

#[test]
fn maps_sliders_and_carousels_are_still_dragged() {
    let mut e = engine();
    let mut page = load(&mut e, page!("drags"));
    page.pointer.touch_compat = true;
    assert_eq!(e.remove_overlays(&mut page, false).freed, true);
    for (what, y) in [("map", 50.0), ("slider", 130.0), ("rail", 210.0)] {
        assert!(drag(&e, &mut page, y), "{what}");
        assert_eq!(eval(&e, &mut page, "log.splice(0).join()"), what);
        assert!(!drag(&e, &mut page, 400.0), "the page beside the {what}");
    }
    assert_eq!(eval(&e, &mut page, "log.length"), "0");
}

#[test]
fn a_finger_on_a_drag_makes_the_ui_wait_for_the_page() {
    let mut e = engine();
    let mut page = load(&mut e, page!("drags"));
    e.remove_overlays(&mut page, false);
    for (y, waits) in [(210.0, true), (400.0, false)] {
        e.touch(&mut page, TouchPhase::Start, 0, 100.0, y, M, true);
        assert_eq!(e.touch_listening(&page, 0), waits, "at {y}");
        e.touch(&mut page, TouchPhase::End, 0, 100.0, y, M, true);
    }
}

/// Cards that only show that they are pressed, or say that a tap is not half
/// of a double tap, are the page.
#[test]
fn a_finger_on_a_card_moves_the_freed_page() {
    let cards = "<style>main p { touch-action: manipulation }</style><script>for (const p of document.querySelectorAll('main p')) {
        p.addEventListener('touchstart', () => {}, { passive: true });
        p.firstChild.addEventListener('pointerdown', () => {});
    }</script>";
    let mut e = engine();
    let mut page = load(&mut e, &format!("{}{cards}", page!("touchmove-document")));
    page.pointer.touch_compat = true;
    e.remove_overlays(&mut page, false);
    assert_eq!(eval(&e, &mut page, "[20, 200].map(x => document.elementFromPoint(x, 70).tagName).join()"), "A,P");
    for x in [20.0, 200.0] {
        e.touch(&mut page, TouchPhase::Start, 0, x, 70.0, M, true);
        assert!(!e.touch(&mut page, TouchPhase::Move, 0, x, 40.0, M, true).prevented && !e.touch_listening(&page, 0), "at {x}");
        e.touch(&mut page, TouchPhase::End, 0, x, 40.0, M, true);
    }
}

#[test]
fn a_second_finger_does_not_say_whose_the_touch_is() {
    let mut e = engine();
    let mut page = load(&mut e, page!("drags"));
    e.remove_overlays(&mut page, false);
    e.touch(&mut page, TouchPhase::Start, 0, 100.0, 210.0, M, true);
    e.touch(&mut page, TouchPhase::Start, 1, 100.0, 400.0, M, true);
    assert!(e.touch_listening(&page, 0), "the carousel still has it");
}

#[test]
fn a_freed_page_that_is_stopped_anew_is_freed_again() {
    let mut e = engine();
    let mut page = load(&mut e, page!("touchmove-document"));
    page.pointer.touch_compat = true;
    e.remove_overlays(&mut page, false);
    eval(&e, &mut page, "document.addEventListener('touchmove', e => { e.preventDefault(); }, { passive: false })");
    assert!(drag(&e, &mut page, 100.0));
    assert_eq!(e.remove_overlays(&mut page, false), Removed { freed: true, ..Default::default() });
    assert!(!drag(&e, &mut page, 100.0));
    assert_eq!(e.remove_overlays(&mut page, false), Removed::default());
}

#[test]
fn listeners_alone_are_no_wall() {
    let mut e = engine();
    let mut page = load(&mut e, &format!("{}{LISTENS}", page!("dialog-press")));
    untouched(&e, &mut page, None, "a page that listens");
    assert!(e.touch_listeners(&page).0 && e.wheel_listeners(&page).1);
}

/// How far the box `id` can be scrolled down by the user.
fn range(e: &Engine, page: &mut Page, id: &str) -> f32 {
    let n = page.doc.element_by_id(id).unwrap();
    if !matches!(eval(e, page, &format!("getComputedStyle(document.getElementById('{id}')).overflowY")).as_str(), "auto" | "scroll") { return 0.0; }
    let r = page.layout_rect_of(n).unwrap();
    e.element_scroll(page, n).map_or(0.0, |s| s.1 .1 - r.h)
}

#[test]
fn a_page_that_scrolls_in_a_box_scrolls_there_again() {
    let mut e = engine();
    let mut page = load(&mut e, page!("inner"));
    assert!(range(&e, &mut page, "app") == 0.0 && !reachable(&page));
    assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 2, freed: true, ..Default::default() });
    assert!(range(&e, &mut page, "app") > 500.0 && reachable(&page) && page.viewport_scroll_end().1 < 1.0);
    // The page says again what it said, and Undo gives it back.
    eval(&e, &mut page, "app.className = ''; app.className = 'held'");
    e.tick(&mut page);
    assert!(range(&e, &mut page, "app") > 500.0);
    e.show_overlays(&mut page).unwrap();
    assert!(range(&e, &mut page, "app") == 0.0 && !reachable(&page));
}

/// What a page cuts by design stays cut: with nothing over it, and when the
/// box is not where the page scrolls.
#[test]
fn a_box_that_only_cuts_is_left_alone() {
    let mut e = engine();
    let mut page = load(&mut e, &page!("inner").replace("hold(true)", "app.classList.add('held')"));
    assert_eq!(e.remove_overlays(&mut page, false), Removed::default());
    assert_eq!(range(&e, &mut page, "app"), 0.0);
    for (what, js) in [
        ("sections moved by script", "document.getElementById('list').style.transform = 'translateY(0px)'"),
        ("half of the viewport", "app.style.height = '50%'; app.style.marginTop = '20%'"),
        ("nothing more to show", "document.querySelectorAll('main p').forEach((p, i) => { if (i > 8) p.remove() })"),
        ("the page is elsewhere", "app.insertAdjacentHTML('beforebegin', '<div style=height:0;overflow:visible>' + '<p>Some other text of this page, and a lot of it.</p>'.repeat(200) + '</div>'); document.getElementById('list').outerHTML = '<section id=list style=height:3000px>Picture</section>'"),
    ] {
        let mut page = load(&mut e, page!("inner"));
        eval(&e, &mut page, js);
        e.tick(&mut page);
        e.remove_overlays(&mut page, false);
        assert_eq!(range(&e, &mut page, "app"), 0.0, "{what}");
    }
}

/// The document stops the finger, and what would scroll is a box in it.
#[test]
fn a_page_that_cancels_touches_over_its_own_scroller_no_longer_can() {
    let mut e = engine();
    let html = format!("{}<script>app.classList.remove('held'); document.addEventListener('touchmove', e => e.preventDefault(), {{ passive: false }})</script>", page!("inner"));
    let mut page = load(&mut e, &html);
    assert!(drag(&e, &mut page, 500.0));
    assert!(e.remove_overlays(&mut page, false).freed);
    assert!(!drag(&e, &mut page, 500.0));
}
