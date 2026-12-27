//! CSS error handling: invalid declarations are dropped as a whole, rules
//! with invalid selectors are dropped, and the parser recovers from
//! malformed blocks (CSS 2.1 §4.2, CSS Syntax 3). Cases from Acid2.

use crate::computed::*;
use crate::{style_tree, MediaEnv, StyledTree};
use rabbithole_css::parse_stylesheet;
use rabbithole_dom::Document;
use rabbithole_gfx::Color;

fn styled(html: &str, css: &str) -> (Document, StyledTree) {
    let doc = rabbithole_html::parse(html);
    let env = MediaEnv { width: 1000.0, height: 800.0, screen: true, scripting: true };
    let tree = style_tree(&doc, &[parse_stylesheet(css)], &env);
    (doc, tree)
}

fn div(css: &str) -> ComputedStyle {
    let (doc, t) = styled("<div class=parser>x</div>", css);
    (**t.get(doc.find_element("div").unwrap()).unwrap()).clone()
}

const YELLOW: Color = Color { r: 255, g: 255, b: 0, a: 255 };

#[test]
fn acid2_parser_rules() {
    let css = r".parser { margin: 0 5em 1em; padding: 0 1em; width: 2em; height: 1em; error: \}; background: yellow; }
        * html .parser { background: gray; }
        \.parser { padding: 2em; }
        .parser { m\argin: 2em; };
        .parser { height: 3em; }
        .parser { width: 200; }
        .parser { border: 5em solid red ! error; }
        .parser { background: red pink; }";
    let s = div(&format!("div {{ font-size: 12px }} {css}"));
    assert_eq!(s.background_color, YELLOW);
    assert_eq!(s.width, Length::Px(24.0));
    // `.parser { height: 3em }` follows a stray `;`: its selector is invalid.
    assert_eq!(s.height, Length::Px(12.0));
    assert_eq!(s.margin.top, Length::Px(0.0));
    assert_eq!(s.margin.right, Length::Px(60.0));
    assert_eq!(s.padding.left, Length::Px(12.0));
    assert_eq!(s.border_width.top, 0.0);
}

#[test]
fn invalid_values_drop_the_whole_declaration() {
    let s = div("div { color: blue; color: blue green; width: 10px; width: 10px 20px; border: 1px solid; border: 2px 3px solid; overflow: hidden; overflow: auto bogus; z-index: 3; z-index: 1.5; display: block; display: bogus }");
    assert_eq!(s.color, Color { r: 0, g: 0, b: 255, a: 255 });
    assert_eq!(s.width, Length::Px(10.0));
    assert_eq!(s.border_width.top, 1.0);
    assert_eq!(s.overflow_x, Overflow::Hidden);
    assert_eq!(s.z_index, Some(3));
    assert_eq!(s.display, Display::Block);
}

#[test]
fn background_shorthand_components_at_most_once() {
    let s = div("div { background: yellow; background: url(a.png) url(b.png); background: red pink; background: red, blue }");
    assert_eq!(s.background_color, YELLOW);
    assert!(s.background_layers.is_empty());
}

#[test]
fn important_with_whitespace_and_comment() {
    let (doc, t) = styled("<p id=x class=y>t</p>", "#x { color: red } .y { color: blue ! important } p { width: 5px !/**/important } #x { width: 1px }");
    let s = t.get(doc.find_element("p").unwrap()).unwrap();
    assert_eq!(s.color, Color { r: 0, g: 0, b: 255, a: 255 });
    assert_eq!(s.width, Length::Px(5.0));
}

#[test]
fn current_color_uses_the_final_color() {
    // `color` declared after `border`: the border is still the final color,
    // and an unset border color is currentcolor too.
    let s = div("div { color: maroon; border: solid; color: orange; }");
    assert_eq!(s.border_color.top, Color { r: 255, g: 165, b: 0, a: 255 });
    let s = div("div { color: orange; border-width: 1px; border-style: solid }");
    assert_eq!(s.border_color.left, Color { r: 255, g: 165, b: 0, a: 255 });
}

#[test]
fn element_color_scheme_resolves_system_colors_and_light_dark() {
    let (doc, t) = styled(
        "<dialog open id=dark><p id=inherited></p><p id=light></p></dialog><dialog open id=default></dialog>",
        r#"
        dialog { color: CanvasText; background-color: Canvas; }
        #dark { color-scheme: dark; }
        #inherited { background-color: light-dark(Bisque, Field); }
        #light { color-scheme: light; background-color: light-dark(Bisque, Field); }
        "#,
    );
    let style = |id| t.get(doc.element_by_id(id).unwrap()).unwrap();
    assert_eq!(style("dark").color, Color::rgb(255, 255, 255));
    assert_eq!(style("dark").background_color, Color::rgb(18, 18, 18));
    assert_eq!(style("inherited").background_color, Color::rgb(59, 59, 59));
    assert_eq!(style("light").background_color, Color::rgb(255, 228, 196));
    assert_eq!(style("light").color, Color::rgb(255, 255, 255));
    assert_eq!(style("default").color, Color::rgb(0, 0, 0));
    assert_eq!(style("default").background_color, Color::rgb(255, 255, 255));
    assert!(!crate::values::scheme_dark());
}

#[test]
fn the_initial_color_is_the_text_color_of_the_scheme() {
    let (doc, t) = styled("<div><p id=a><p id=b><p id=c></div><p id=d>", "div { color-scheme: dark; color: red; } #a, #d { color: initial; } #b { all: initial; color-scheme: dark; } #c { all: initial; }");
    let color = |id| t.get(doc.element_by_id(id).unwrap()).unwrap().color;
    assert_eq!(["a", "b", "c", "d"].map(color), [Color::rgb(255, 255, 255), Color::rgb(255, 255, 255), Color::rgb(0, 0, 0), Color::rgb(0, 0, 0)]);
}

#[test]
fn a_page_that_offers_light_is_light_in_whatever_order() {
    let (doc, t) = styled("<p id=a style='color-scheme:dark light'><p id=b style='color-scheme:light dark'><p id=c style='color-scheme:only dark'><p id=d style='color-scheme:dark'><p id=e>", "");
    let dark = |id| t.get(doc.element_by_id(id).unwrap()).unwrap().color_scheme_dark;
    assert_eq!(["a", "b", "c", "d", "e"].map(dark), [false, false, true, true, false]);
}

#[test]
fn frameborder_zero_or_no_number_takes_the_border_of_a_frame_away() {
    for (value, width) in [("0", 0.), (" 0px", 0.), ("no", 0.), ("", 0.), ("-0", 0.), ("1", 2.), ("+10", 2.)] {
        let (doc, t) = styled(&format!("<iframe id=f frameborder='{value}'></iframe><iframe id=g></iframe><iframe id=h frameborder=0 style='border-width:3px'></iframe>"), "");
        let border = |id| t.get(doc.element_by_id(id).unwrap()).unwrap().border_width;
        assert_eq!([border("f").top, border("f").left, border("g").top, border("h").right], [width, width, 2., 3.], "{value:?}");
    }
}

#[test]
fn color_scheme_cascades_before_color_and_respects_all() {
    let (doc, t) = styled(
        "<div><p id=reset></p><p id=override></p><p id=adapted></p></div>",
        r#"
        div { color: green; color-scheme: dark; }
        #reset { color-scheme: dark; all: initial; color: CanvasText; }
        #override { all: initial; color: CanvasText; color-scheme: dark; }
        #adapted { color: light-dark(red, currentColor); background-color: light-dark(blue, currentColor); }
        "#,
    );
    let style = |id| t.get(doc.element_by_id(id).unwrap()).unwrap();
    assert_eq!(style("reset").color, Color::rgb(0, 0, 0));
    assert!(!style("reset").color_scheme_dark);
    assert_eq!(style("override").color, Color::rgb(255, 255, 255));
    assert!(style("override").color_scheme_dark);
    assert_eq!(style("adapted").color, Color::rgb(0, 128, 0));
    assert_eq!(style("adapted").background_color, Color::rgb(0, 128, 0));
}

#[test]
fn malformed_rules_and_at_rules_recover() {
    let css = "@media screen { div { color: red } p } div { width: 7px } @bogus foo { div { width: 1px } } div { height: 3px } div { ; width: 8px } [class=second two] { height: 9px }";
    let s = div(css);
    assert_eq!(s.height, Length::Px(3.0));
    assert_eq!(s.width, Length::Px(8.0));
}
