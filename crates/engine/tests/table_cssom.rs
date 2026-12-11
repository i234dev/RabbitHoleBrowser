use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

#[test]
fn table_properties_serialize_computed_spacing_and_inheritance() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    let mut page = engine.load_html(
        "<!doctype html><div id=parent style='font-size:40px;table-layout:fixed;border-collapse:collapse;\
         border-spacing:calc(10px - 0.5em) 2.25px;caption-side:bottom;empty-cells:hide'><div id=child></div></div>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    let result = engine.eval_in_page(
        &mut page,
        "['parent', 'child'].map(id => { const s = getComputedStyle(document.getElementById(id));\
         return [s.tableLayout, s.borderCollapse, s.borderSpacing, s.captionSide, s.emptyCells].join('|'); }).join(';')",
    );
    assert_eq!(result.trim_matches(|c| c == '\'' || c == '"'), "fixed|collapse|0px 2.25px|bottom|hide;auto|collapse|0px 2.25px|bottom|hide");
}

#[test]
fn table_properties_inherit_after_independent_style_changes() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    let mut page = engine.load_html(
        "<!doctype html><div id=parent><div id=child></div></div>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    let result = engine.eval_in_page(
        &mut page,
        "const container = document.getElementById('parent');\
         const item = document.getElementById('child');\
         const read = () => { const s = getComputedStyle(item); return s.captionSide + '/' + s.emptyCells; };\
         const initial = read();\
         container.style.captionSide = 'bottom';\
         const afterCaption = read();\
         container.style.emptyCells = 'hide';\
         [initial, afterCaption, read()].join('|')",
    );
    assert_eq!(result.trim_matches(|c| c == '\'' || c == '"'), "top/show|bottom/show|bottom/hide");
}
