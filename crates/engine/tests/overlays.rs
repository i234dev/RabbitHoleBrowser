//! "Remove intrusive overlays" on pages that do what intrusive ones do, and
//! on those it has to leave alone (`tests/pages/overlays`).

use rabbithole_engine::net::Url;
use rabbithole_engine::overlays::{Left, Removed};
use rabbithole_engine::{Engine, Modifiers, Page, Viewport};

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
        assert_eq!(e.remove_overlays(&mut page), Removed { hidden: 2, freed: true, ..Default::default() });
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

#[test]
fn a_body_fixed_in_place_goes_back_to_where_it_was() {
    let mut e = engine();
    let mut page = load(&mut e, page!("body-fixed"));
    assert!(page.viewport_scroll_end().1 < 1.0);
    assert_eq!(e.remove_overlays(&mut page), Removed { hidden: 1, freed: true, scroll_to: Some(300.0), ..Default::default() });
    assert!(page.viewport_scroll_end().1 > 300.0 && !locked(&e, &page) && reachable(&page));
    e.show_overlays(&mut page);
    assert!(page.viewport_scroll_end().1 < 1.0 && !reachable(&page));
}

#[test]
fn a_modal_that_is_hidden_holds_nothing() {
    let mut e = engine();
    let mut page = load(&mut e, page!("modal"));
    assert!(!reachable(&page));
    assert_eq!(e.remove_overlays(&mut page), Removed { hidden: 1, ..Default::default() });
    assert!(reachable(&page));
    assert!(e.cancel_modal(&mut page).is_none(), "Escape is not for a dialog nobody sees");
    assert_eq!(eval(&e, &mut page, "ask.open"), "true");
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
    assert_eq!(e.remove_overlays(page), Removed { left, ..Default::default() }, "{what}");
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
    assert_eq!(e.remove_overlays(&mut page), Removed { hidden: 1, freed: true, ..Default::default() });

    let mut page = load(&mut e, page!("typed"));
    let mail = page.doc.element_by_id("mail").unwrap();
    page.doc.set_control_value(mail, Some("me@example.test"));
    page.doc.note_user_entry(mail);
    untouched(&e, &mut page, Some(Left::Typed), "typed text");
    // Without it, a form for an e-mail is no sign-in.
    let mut page = load(&mut e, page!("typed"));
    assert_eq!(e.remove_overlays(&mut page).hidden, 1);
}

#[test]
fn a_header_and_a_button_at_a_corner_stay_when_a_sheet_goes() {
    let bars = "<div id=top style='position:fixed;top:0;left:0;right:0;height:50px;background:#eee;z-index:200'>Forum</div>\
        <div id=chat style='position:fixed;right:10px;bottom:10px;width:50px;height:50px;background:#acf;z-index:1'>?</div>";
    let mut e = engine();
    let mut page = load(&mut e, &format!("{}{bars}", page!("sheet-open")));
    assert_eq!(e.remove_overlays(&mut page).hidden, 2);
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
    assert_eq!(e.remove_overlays(&mut page), Removed { hidden: 1, consent: true, ..Default::default() });
    assert_eq!(eval(&e, &mut page, "String(window.said) + document.cookie"), "undefined");
}
