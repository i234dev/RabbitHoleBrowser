//! A press in an editor leaves the caret inside it, so that typing lands there.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn engine() -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e
}

/// The editor's content after a click at (150, `y`) and typing "hi".
fn typed(inner: &str, y: f32) -> String {
    let mut engine = engine();
    let mut page: Page = engine.load_html(
        &format!("<!doctype html><body style='margin:0;font:16px/20px sans-serif'><div style='height:20px'>before text</div><div id=h contenteditable style='width:300px;height:60px'>{inner}</div><div>after</div>"),
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    engine.click_at(&mut page, 150.0, y, Default::default());
    for key in ["h", "i"] {
        engine.key_input(&mut page, key, key, true, Default::default());
    }
    engine.eval_in_page(&mut page, "h.innerHTML").trim_matches(|c| c == '\'' || c == '"').to_string()
}

#[test]
fn an_empty_editor_takes_the_typing() {
    for (inner, expected) in [
        ("", "hi"),
        ("<br>", "hi"),
        ("<p><br></p>", "<p>hi</p>"),
        ("<div><br></div>", "<div>hi</div>"),
        ("<ul><li><br></li></ul>", "<ul><li>hi</li></ul>"),
    ] {
        assert_eq!(typed(inner, 50.0), expected, "{inner:?}");
    }
}

#[test]
fn an_empty_line_below_text_takes_the_press() {
    let inner = "<p style='margin:0'>one</p><p style='margin:0'><br></p>";
    let expected = "<p style=\"margin:0\">one</p><p style=\"margin:0\">hi</p>";
    // On the line, and below the last one.
    assert_eq!(typed(inner, 50.0), expected);
    assert_eq!(typed(inner, 75.0), expected);
}
