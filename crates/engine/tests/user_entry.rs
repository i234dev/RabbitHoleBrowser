//! What the user entered and has not submitted keeps a tab from being
//! discarded: typing and choosing count, script changes do not.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Modifiers, Page, Viewport};

fn load(e: &mut Engine, body: &str) -> Page {
    e.scripting = true;
    e.loader.load_scripts = true;
    let html = format!("<!doctype html><html><body>{body}</body></html>");
    let mut page = e.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut quiet = 0;
    while std::time::Instant::now() < deadline && quiet < 5 {
        quiet = if page.frames_loading() { 0 } else { quiet + 1 };
        e.tick(&mut page);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    page
}

fn eval(e: &Engine, page: &mut Page, js: &str) {
    e.eval_in_page(page, js);
}

fn type_key(e: &Engine, page: &mut Page, key: &str) {
    e.key_input(page, key, "KeyX", true, Modifiers::default());
    e.key_input(page, key, "KeyX", false, Modifiers::default());
}

#[test]
fn typing_counts_until_the_text_is_gone_or_sent() {
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = load(&mut e, "<form id=f action=/s><input id=i name=q></form>");
    eval(&e, &mut page, "var i = document.getElementById('i'); i.value = 'by script'; i.dispatchEvent(new Event('input'));");
    assert!(!page.holds_user_entry(), "a script is not the user");
    eval(&e, &mut page, "i.value = ''; i.focus();");
    type_key(&e, &mut page, "a");
    assert!(page.holds_user_entry());
    // A framework that copies the value into the default.
    eval(&e, &mut page, "i.setAttribute('value', i.value)");
    assert!(page.holds_user_entry());
    eval(&e, &mut page, "i.value = ''; i.removeAttribute('value')");
    assert!(!page.holds_user_entry(), "the page took the text");
    type_key(&e, &mut page, "b");
    eval(&e, &mut page, "f.addEventListener('submit', e => e.preventDefault(), { once: true }); f.requestSubmit()");
    assert!(page.holds_user_entry(), "a cancelled submission sends nothing");
    eval(&e, &mut page, "f.requestSubmit()");
    assert!(!page.holds_user_entry(), "submitted");
}

#[test]
fn enter_hands_over_a_search_but_no_other_text() {
    let mut e = Engine::new_bundled_fonts_only();
    for (html, sent) in [
        ("<input id=i type=search>", true),
        ("<div role=search><input id=i></div>", true),
        ("<input id=i>", false),
        ("<div role=search><textarea id=i></textarea></div>", false),
    ] {
        let mut page = load(&mut e, html);
        eval(&e, &mut page, "document.getElementById('i').focus()");
        type_key(&e, &mut page, "a");
        assert!(page.holds_user_entry(), "{html}");
        type_key(&e, &mut page, "Enter");
        assert_eq!(page.holds_user_entry(), !sent, "{html}");
        type_key(&e, &mut page, "b");
        assert!(page.holds_user_entry(), "{html}: typed after it");
    }
}

#[test]
fn a_reset_and_a_removed_control_hold_nothing() {
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = load(&mut e, "<form id=f><textarea id=i>old</textarea></form>");
    eval(&e, &mut page, "var i = document.getElementById('i'); i.focus();");
    type_key(&e, &mut page, "a");
    assert!(page.holds_user_entry());
    eval(&e, &mut page, "f.reset()");
    assert!(!page.holds_user_entry());
    type_key(&e, &mut page, "a");
    eval(&e, &mut page, "i.remove()");
    assert!(!page.holds_user_entry());
}

#[test]
fn a_clicked_checkbox_counts_while_it_differs_from_its_default() {
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = load(&mut e, "<input id=c type=checkbox>");
    eval(&e, &mut page, "document.getElementById('c').click()");
    assert!(!page.holds_user_entry(), "a script click is not the user");
    let c = page.doc.element_by_id("c").unwrap();
    e.click_element(&mut page, c, None, Modifiers::default());
    assert!(!page.holds_user_entry(), "back at its default");
    e.click_element(&mut page, c, None, Modifiers::default());
    assert!(page.holds_user_entry());
}

#[test]
fn what_the_browser_ticks_in_a_consent_dialog_is_not_the_users() {
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = load(&mut e, "<input id=c type=checkbox checked><input id=d type=checkbox>");
    let [c, d] = ["c", "d"].map(|id| page.doc.element_by_id(id).unwrap());
    let _ = e.consent_click(&mut page, &[], c);
    eval(&e, &mut page, "if (document.getElementById('c').checked) throw 'the click did nothing'; document.title = 'off'");
    assert!(!page.holds_user_entry());
    e.click_element(&mut page, d, None, Modifiers::default());
    assert!(page.holds_user_entry(), "the user's own still count");
}

#[test]
fn an_editor_that_writes_the_text_itself_counts() {
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = load(&mut e, "<div id=d contenteditable></div>");
    eval(&e, &mut page, "d.addEventListener('beforeinput', e => { e.preventDefault(); d.append(e.data) }); d.textContent = 'script'; d.textContent = '';");
    assert!(!page.holds_user_entry());
    eval(&e, &mut page, "d.focus()");
    type_key(&e, &mut page, "a");
    assert!(page.holds_user_entry());
    eval(&e, &mut page, "d.textContent = ''");
    assert!(!page.holds_user_entry(), "sent and cleared by the page");
}

#[test]
fn typing_in_a_frame_counts_for_the_page() {
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = load(&mut e, r#"<iframe id=f srcdoc="<input id=i>"></iframe>"#);
    eval(&e, &mut page, "var w = f.contentWindow; w.document.getElementById('i').value = ''; w.focus(); w.document.getElementById('i').focus();");
    assert!(!page.holds_user_entry());
    type_key(&e, &mut page, "a");
    assert!(page.holds_user_entry());
}
