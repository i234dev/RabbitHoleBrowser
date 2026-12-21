//! `:user-valid` / `:user-invalid` (HTML "selector-user-valid"): a control
//! has user validity once the user edited it and left it, or changed it by a
//! selection; a form reset clears it.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Modifiers, Page, Viewport};

fn load(e: &mut Engine, body: &str) -> Page {
    e.scripting = true;
    e.loader.load_scripts = true;
    let html = format!("<!doctype html><html><body>{body}</body></html>");
    e.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 })
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn type_text(e: &Engine, page: &mut Page, text: &str) {
    for ch in text.chars() {
        let key = ch.to_string();
        e.key_input(page, &key, "KeyX", true, Modifiers::default());
        e.key_input(page, &key, "KeyX", false, Modifiers::default());
    }
}

const STATE: &str = "[i.matches(':user-valid'), i.matches(':user-invalid')].join()";

#[test]
fn typing_in_a_control_gives_user_validity_once_it_loses_focus() {
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = load(&mut e, "<input id=i type=email>");
    eval(&e, &mut page, "var i = document.getElementById('i'); i.focus();");
    type_text(&e, &mut page, "not an email");
    assert_eq!(eval(&e, &mut page, STATE), "false,false", "still focused");
    eval(&e, &mut page, "i.blur()");
    assert_eq!(eval(&e, &mut page, STATE), "false,true");
    eval(&e, &mut page, "i.value = ''; i.focus();");
    type_text(&e, &mut page, "me@example.test");
    eval(&e, &mut page, "i.blur()");
    assert_eq!(eval(&e, &mut page, STATE), "true,false");
}

#[test]
fn a_programmatic_change_does_not_and_a_form_reset_clears_user_validity() {
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = load(&mut e, "<form id=f><input id=i required></form>");
    eval(&e, &mut page, "var i = document.getElementById('i'); i.focus(); i.value = 'x'; i.value = ''; i.blur();");
    assert_eq!(eval(&e, &mut page, STATE), "false,false");
    eval(&e, &mut page, "f.requestSubmit()");
    assert_eq!(eval(&e, &mut page, STATE), "false,true");
    eval(&e, &mut page, "f.reset()");
    assert_eq!(eval(&e, &mut page, STATE), "false,false");
}
