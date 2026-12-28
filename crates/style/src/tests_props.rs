//! Tests for the extended property coverage, pseudo-elements, dynamic
//! state and `@font-face` collection.

use crate::computed::*;
use crate::{style_tree, style_tree_with, FontFace, MatchState, MediaEnv, PseudoElement, StyleOptions, StyledTree};
use rabbithole_css::parse_stylesheet;
use rabbithole_dom::Document;

fn env() -> MediaEnv {
    MediaEnv { width: 1000.0, height: 800.0, screen: true, scripting: true }
}

fn styled(html: &str, css: &str) -> (Document, StyledTree) {
    let doc = rabbithole_html::parse(html);
    let sheets = vec![parse_stylesheet(css)];
    let tree = style_tree(&doc, &sheets, &env());
    (doc, tree)
}

fn style_of<'a>(doc: &Document, tree: &'a StyledTree, tag: &str) -> &'a ComputedStyle {
    let n = doc.find_element(tag).expect("element");
    tree.get(n).expect("styled")
}

fn one(css_decls: &str) -> ComputedStyle {
    let (doc, t) = styled("<div>x</div>", &format!("div {{ {css_decls} }}"));
    style_of(&doc, &t, "div").clone()
}

#[test]
fn flex_properties() {
    let s = one("display: flex; flex: 1; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: 10px 20px; order: 3");
    assert_eq!(s.display, Display::Flex);
    assert_eq!((s.flex_grow, s.flex_shrink, s.flex_basis), (1.0, 1.0, Length::Percent(0.0)));
    assert_eq!(s.flex_wrap, FlexWrap::Wrap);
    assert_eq!(s.justify_content, ContentDistribution::SpaceBetween);
    assert_eq!(s.align_items, ItemAlign::Center);
    assert_eq!((s.row_gap, s.column_gap), (Length::Px(10.0), Length::Px(20.0)));
    assert_eq!(s.order, 3);
    let s = one("flex: 2 0 100px");
    assert_eq!((s.flex_grow, s.flex_shrink, s.flex_basis), (2.0, 0.0, Length::Px(100.0)));
    let s = one("flex: none");
    assert_eq!((s.flex_grow, s.flex_shrink, s.flex_basis), (0.0, 0.0, Length::Auto));
    let s = one("flex: auto; align-self: flex-end; place-items: center start");
    assert_eq!((s.flex_grow, s.flex_shrink, s.flex_basis), (1.0, 1.0, Length::Auto));
    assert_eq!(s.align_self, ItemAlign::FlexEnd);
    assert_eq!((s.align_items, s.justify_items), (ItemAlign::Center, ItemAlign::FlexStart));
    let s = one("display: -webkit-box; -webkit-box-orient: vertical; -webkit-line-clamp: 3; -webkit-flex: 1");
    // A clamped vertical -webkit-box is laid out as a block of lines.
    assert_eq!(s.display, Display::FlowRoot);
    assert_eq!(s.flex_direction, FlexDirection::Column);
    assert_eq!(s.line_clamp, Some(3));
    assert_eq!(s.flex_grow, 1.0);
    // The legacy box properties are not aliases of the flex ones: they apply
    // only to a -webkit-box, in any declaration order.
    let s = one("display: flex; flex-direction: column; -webkit-box-orient: horizontal !important; -webkit-box-pack: center; -webkit-box-align: end");
    assert_eq!(s.flex_direction, FlexDirection::Column);
    assert_eq!((s.justify_content, s.align_items), (ContentDistribution::FlexStart, ItemAlign::Normal));
    let s = one("-webkit-box-orient: vertical; -webkit-box-pack: center; display: -webkit-box");
    assert_eq!((s.flex_direction, s.justify_content), (FlexDirection::Column, ContentDistribution::Center));
}

#[test]
fn grid_properties() {
    let s = one("display: grid; grid-template-columns: [full-start] repeat(2, 1fr) minmax(100px, auto) [full-end]; grid-template-rows: 50px auto; gap: 8px");
    assert_eq!(s.display, Display::Grid);
    assert_eq!(s.grid_template_columns.len(), 4, "{:?}", s.grid_template_columns);
    match &s.grid_template_columns[0] {
        TrackListItem::Names(n) => assert_eq!(n, &vec!["full-start".to_string()]),
        other => panic!("{other:?}"),
    }
    match &s.grid_template_columns[1] {
        TrackListItem::Repeat { count: Some(2), auto_fit: false, tracks } => {
            assert_eq!(tracks.len(), 1);
            assert!(matches!(tracks[0], TrackListItem::Track { size: TrackSize::Fr(f), .. } if f == 1.0));
        }
        other => panic!("{other:?}"),
    }
    match &s.grid_template_columns[2] {
        TrackListItem::Track { names, size: TrackSize::MinMax(a, b) } => {
            assert!(names.is_empty());
            assert_eq!(**a, TrackSize::Length(Length::Px(100.0)));
            assert_eq!(**b, TrackSize::Length(Length::Auto));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(s.grid_template_columns[3], TrackListItem::Names(vec!["full-end".to_string()]));
    assert_eq!(s.grid_template_rows.len(), 2);
    assert_eq!(s.row_gap, Length::Px(8.0));

    let s = one("grid-template-columns: repeat(auto-fill, minmax(200px, 1fr)); grid-auto-rows: 100px; grid-auto-flow: column dense");
    assert!(matches!(&s.grid_template_columns[0], TrackListItem::Repeat { count: None, auto_fit: false, .. }));
    assert_eq!(s.grid_auto_rows, vec![TrackSize::Length(Length::Px(100.0))]);
    assert_eq!(s.grid_auto_flow, GridAutoFlow::ColumnDense);

    let s = one("grid-column: 1 / span 2; grid-row: 2 / -1; grid-template-areas: 'a b' 'c d'");
    assert_eq!(s.grid_column_start, GridLine::Line(1));
    assert_eq!(s.grid_column_end, GridLine::Span(2));
    assert_eq!(s.grid_row_start, GridLine::Line(2));
    assert_eq!(s.grid_row_end, GridLine::Line(-1));
    assert_eq!(s.grid_template_areas, vec![vec!["a".to_string(), "b".to_string()], vec!["c".to_string(), "d".to_string()]]);

    let s = one("grid-area: header");
    assert_eq!(s.grid_row_start, GridLine::Named("header".into(), false));
    assert_eq!(s.grid_column_end, GridLine::Named("header".into(), false));

    let s = one("grid-template: 'h h' 40px 'm s' 1fr / 2fr 1fr");
    assert_eq!(s.grid_template_areas.len(), 2);
    assert_eq!(s.grid_template_rows.len(), 2);
    assert!(matches!(&s.grid_template_rows[0], TrackListItem::Track { size: TrackSize::Length(Length::Px(40.0)), .. }));
    assert_eq!(s.grid_template_columns.len(), 2);
}

#[test]
fn background_layers_and_gradients() {
    let s = one("background: url(a.png) no-repeat center / cover, linear-gradient(to right, red, blue 50%) repeat-x, #333");
    assert_eq!(s.background_color, Color::rgb(0x33, 0x33, 0x33));
    assert_eq!(s.background_layers.len(), 2);
    let l0 = &s.background_layers[0];
    assert_eq!(l0.image, BackgroundImage::Url("a.png".into()));
    assert_eq!(l0.repeat, (BackgroundRepeat::NoRepeat, BackgroundRepeat::NoRepeat));
    assert_eq!(l0.position, (Length::Percent(50.0), Length::Percent(50.0)));
    assert_eq!(l0.size, BackgroundSize::Cover);
    let l1 = &s.background_layers[1];
    match &l1.image {
        BackgroundImage::LinearGradient { direction, stops, repeating, .. } => {
            assert_eq!(*direction, GradientDirection::Corner(1, 0));
            assert!(!repeating);
            assert_eq!(stops.len(), 2);
            assert_eq!(stops[0].color, Color::rgb(255, 0, 0));
            assert_eq!(stops[1].position, Some(Length::Percent(50.0)));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(l1.repeat, (BackgroundRepeat::Repeat, BackgroundRepeat::NoRepeat));
    assert_eq!(s.background_image.as_deref(), Some("a.png"));

    let s = one("background-image: linear-gradient(45deg, #000 0%, #fff 100%), radial-gradient(circle at top left, red, transparent)");
    assert_eq!(s.background_layers.len(), 2);
    match &s.background_layers[0].image {
        BackgroundImage::LinearGradient { direction: GradientDirection::Angle(a), .. } => assert!((a - 45f32.to_radians()).abs() < 1e-5),
        other => panic!("{other:?}"),
    }
    match &s.background_layers[1].image {
        BackgroundImage::RadialGradient { shape, position, .. } => {
            assert_eq!(*shape, RadialShape::Circle);
            assert_eq!(*position, (Length::Percent(0.0), Length::Percent(0.0)));
        }
        other => panic!("{other:?}"),
    }

    // longhands cycle over the layers defined by background-image
    let s = one("background-image: url(a.png), url(b.png); background-size: 10px 20px; background-position: right bottom; background-attachment: fixed; background-clip: content-box");
    assert_eq!(s.background_layers.len(), 2);
    for l in &s.background_layers {
        assert_eq!(l.size, BackgroundSize::Explicit(Length::Px(10.0), Length::Px(20.0)));
        assert_eq!(l.position, (Length::Percent(100.0), Length::Percent(100.0)));
        assert!(l.fixed);
        assert_eq!(l.clip, BoxArea::ContentBox);
    }
    let s = one("background: red");
    assert_eq!(s.background_color, Color::rgb(255, 0, 0));
    assert!(s.background_layers.is_empty());
}

#[test]
fn border_radius_and_resolved_radii() {
    let s = one("border-radius: 10px 20px / 5px");
    assert_eq!(s.border_radii[0], (Length::Px(10.0), Length::Px(5.0)));
    assert_eq!(s.border_radii[1], (Length::Px(20.0), Length::Px(5.0)));
    assert_eq!(s.border_radii[2], (Length::Px(10.0), Length::Px(5.0)));
    assert_eq!(s.border_radii[3], (Length::Px(20.0), Length::Px(5.0)));
    assert_eq!(s.border_radius, 20.0);
    let s = one("border-radius: 50%; border-top-left-radius: 4px 8px");
    assert_eq!(s.border_radii[0], (Length::Px(4.0), Length::Px(8.0)));
    assert_eq!(s.border_radii[1], (Length::Percent(50.0), Length::Percent(50.0)));
    let r = s.resolved_radii(100.0, 40.0);
    // 50% of 100 = 50 horizontally on two corners → sum 100 = width, fine;
    // vertically 50% of 40 = 20 per corner: 20+20 = 40 fits.
    assert!((r[1].0 - 50.0).abs() < 0.01 && (r[1].1 - 20.0).abs() < 0.01);
    let s = one("border-radius: 100px");
    let r = s.resolved_radii(50.0, 50.0);
    assert!((r[0].0 - 25.0).abs() < 0.01, "{r:?}");
}

#[test]
fn transforms_and_matrix() {
    let s = one("transform: translate(10px, 20%) rotate(45deg) scale(2); transform-origin: left top");
    assert_eq!(s.transform.len(), 3);
    assert_eq!(s.transform[0], TransformOp::Translate(Length::Px(10.0), Length::Percent(20.0)));
    assert_eq!(s.transform_origin, (Length::Percent(0.0), Length::Percent(0.0)));
    let m = transform_matrix(&s.transform, 100.0, 50.0, 16.0);
    let c = 45f32.to_radians().cos() * 2.0;
    let sn = 45f32.to_radians().sin() * 2.0;
    assert!((m[0] - c).abs() < 1e-4 && (m[1] - sn).abs() < 1e-4 && (m[2] + sn).abs() < 1e-4 && (m[3] - c).abs() < 1e-4);
    assert!((m[4] - 10.0).abs() < 1e-4 && (m[5] - 10.0).abs() < 1e-4);
    assert!(s.is_stacking_context());
    let s = one("-webkit-transform: translateX(5px); transform: none");
    assert!(s.transform.is_empty());
    let s = one("transform: matrix(1, 0, 0, 1, 30, 40)");
    assert_eq!(s.transform[0], TransformOp::Matrix([1.0, 0.0, 0.0, 1.0, 30.0, 40.0]));
    // rotate3d() about the z axis is rotate(); skewX()/skewY() stay distinct.
    let s = one("transform: rotate3d(0, 0, -1, 90deg) skewX(10deg) skewY(20deg)");
    assert!(matches!(s.transform[0], TransformOp::Rotate(a) if (a + std::f32::consts::FRAC_PI_2).abs() < 1e-5), "{:?}", s.transform);
    assert!(matches!(s.transform[1], TransformOp::SkewX(a) if (a - 10f32.to_radians()).abs() < 1e-5), "{:?}", s.transform);
    assert!(matches!(s.transform[2], TransformOp::SkewY(a) if (a - 20f32.to_radians()).abs() < 1e-5), "{:?}", s.transform);
}

#[test]
fn a_non_finite_rotation_angle_is_a_zero_angle() {
    // CSS Values 4 §10.9.1: infinite and NaN angles have no direction.
    for angle in ["calc(infinity * 1deg)", "calc(-infinity * 1turn)", "calc(NaN * 1rad)", "calc(1deg / sign(1em - 16px))"] {
        let s = one(&format!("transform: rotate({angle})"));
        let m = transform_matrix(&s.transform, 100.0, 50.0, 16.0);
        assert!(m.iter().all(|v| v.is_finite()), "{angle}: {m:?}");
        assert!((m[0] - 1.0).abs() < 1e-4 && m[1].abs() < 1e-4, "{angle}: {m:?}");
    }
}

#[test]
fn a_negative_calculation_clamps_tab_size_to_zero() {
    assert_eq!(one("tab-size: calc(2 * -4)").tab_size, 0.0);
    assert_eq!(one("tab-size: calc(2 * 3)").tab_size, 6.0);
    // A negative literal is invalid and leaves the inherited value.
    assert_eq!(one("tab-size: -4").tab_size, ComputedStyle::initial().tab_size);
}

#[test]
fn shadows_outline_filter() {
    let s = one("box-shadow: 0 2px 4px rgba(0,0,0,.5), inset 0 0 0 1px red; text-shadow: 1px 1px 2px black; outline: 2px dashed blue; outline-offset: 3px; opacity: 0.8; filter: opacity(0.5) blur(2px)");
    assert_eq!(s.box_shadow.len(), 2);
    assert_eq!(s.box_shadow[0].blur, 4.0);
    assert_eq!(s.box_shadow[0].color, Color::rgba(0, 0, 0, 128));
    assert!(s.box_shadow[1].inset && s.box_shadow[1].spread == 1.0);
    assert_eq!(s.text_shadow.len(), 1);
    assert_eq!(s.outline_width, 2.0);
    assert_eq!(s.outline_style, BorderStyle::Dashed);
    assert_eq!(s.outline_color, Some(Color::rgb(0, 0, 255)));
    assert_eq!(s.outline_offset, 3.0);
    // opacity() among other filter functions stays in the filter chain.
    assert!((s.opacity - 0.8).abs() < 1e-5);
    assert_eq!(s.filters, vec![FilterOp::Opacity(0.5), FilterOp::Blur(2.0)]);
    // Calculated amounts are clamped and percentages are fractions.
    let s = one("filter: brightness(calc(300%)) contrast(calc(-10)) grayscale(calc(2)) hue-rotate(calc(90deg))");
    assert_eq!(s.filters, vec![FilterOp::Brightness(3.0), FilterOp::Contrast(0.0), FilterOp::Grayscale(1.0), FilterOp::HueRotate(std::f32::consts::FRAC_PI_2)]);
    let s = one("box-shadow: color(srgb 0 0 0) 1px 1px, rgb(0 0 0) 1px 1px");
    assert!(s.box_shadow[0].wide && !s.box_shadow[1].wide);
    for css in ["opacity:0.8;filter:opacity(.5)", "filter:opacity(50%);opacity:0.8"] {
        let s = one(css);
        assert_eq!(s.opacity, 0.8);
        assert_eq!(s.filters, vec![FilterOp::Opacity(0.5)]);
        assert!(s.establishes_fixed_containing_block());
    }
    let s = one("opacity:.8;filter:opacity(.5);filter:none");
    assert_eq!(s.opacity, 0.8);
    assert!(s.filters.is_empty());
    let s = one("outline: none; box-shadow: none");
    assert_eq!(s.outline_style, BorderStyle::None);
    assert!(s.box_shadow.is_empty());
}

#[test]
fn text_properties() {
    let s = one("text-overflow: ellipsis; word-break: break-all; word-wrap: break-word; text-decoration: underline dotted red 2px; direction: rtl; tab-size: 4; font-variant: small-caps");
    assert_eq!(s.text_overflow, TextOverflow::Ellipsis);
    assert_eq!(s.word_break, WordBreak::BreakAll);
    assert_eq!(s.overflow_wrap, OverflowWrap::BreakWord);
    assert!(s.text_decoration.underline);
    assert_eq!(s.text_decoration_style, TextDecorationStyle::Dotted);
    assert_eq!(s.text_decoration_color, Some(Color::rgb(255, 0, 0)));
    assert_eq!(s.text_decoration_thickness, Some(2.0));
    assert_eq!(s.direction, Direction::Rtl);
    assert_eq!(s.tab_size, 4.0);
    assert!(s.font_variant_small_caps);
    let s = one("text-decoration-line: line-through; text-decoration-color: blue");
    assert!(s.text_decoration.line_through && !s.text_decoration.underline);
    assert_eq!(s.text_decoration_color, Some(Color::rgb(0, 0, 255)));
}

#[test]
fn font_family_list_order() {
    let s = one("font-family: 'Fira Sans', Helvetica Neue, Arial, sans-serif");
    assert_eq!(s.font_family_list, vec!["Fira Sans".to_string(), "Helvetica Neue".to_string(), "Arial".to_string()]);
    assert_eq!(s.font_family, Family::Sans);
    let s = one("font: italic small-caps bold 14px/1.4 Georgia, 'Times New Roman', serif");
    assert_eq!(s.font_family_list, vec!["Georgia".to_string(), "Times New Roman".to_string()]);
    assert_eq!(s.font_family, Family::Serif);
    assert!(s.font_variant_small_caps);
    assert_eq!(s.font_size, 14.0);
    // Names after the generic family are marked; system symbol fonts are not kept.
    let s = one("font-family: Arial, sans-serif, 'Apple Color Emoji', \"Segoe UI Symbol\", 'My Icons', serif");
    assert_eq!(s.font_family_list, vec!["Arial".to_string(), format!("{}My Icons", rabbithole_gfx::AFTER_GENERIC)]);
    assert_eq!(s.font_family, Family::Sans);
    // inherited into children
    let (doc, t) = styled("<div><span>x</span></div>", "div { font-family: Roboto, sans-serif }");
    assert_eq!(style_of(&doc, &t, "span").font_family_list, vec!["Roboto".to_string()]);
}

#[test]
fn invalid_font_family_declarations_are_dropped() {
    for bad in ["foo(bar), Arial", "Arial, foo(bar)foo", "\"A\" B", "Arial,, Georgia", "Arial, 12px"] {
        let s = one(&format!("font-family: Roboto; font-family: {bad}"));
        assert_eq!(s.font_family_list, vec!["Roboto".to_string()], "{bad}");
    }
    let s = one("font-family: \"\\\"\", '\\'', Georgia");
    assert_eq!(s.font_family_list.len(), 3);
}

#[test]
fn invalid_list_style_and_weight_are_dropped() {
    let s = one("list-style: square; list-style: none square none");
    assert_eq!(s.list_style_type, ListStyleType::Square);
    let s = one("list-style: square; list-style: square decimal");
    assert_eq!(s.list_style_type, ListStyleType::Square);
    let s = one("list-style: none none");
    assert_eq!(s.list_style_type, ListStyleType::None);
    assert_eq!(one("list-style-type: lower-greek").list_style_type, ListStyleType::LowerGreek);
    // A counter style name the engine does not know is kept by name (layout falls back to decimal
    // when no @counter-style defines it); names are case-sensitive.
    let s = one("list-style-type: Custom-Style");
    assert_eq!(s.list_style_type, ListStyleType::Named);
    assert_eq!(s.list_style_name().map(|n| &**n), Some("Custom-Style"));
    assert_eq!(one("font-weight: 700; font-weight: 9000").font_weight, 700);
    assert_eq!(one("font-weight: 1000").font_weight, 1000);
    assert_eq!(one("font-size: 20px; font-size: -0.5in").font_size, 20.0);
    assert_eq!(one("line-height: 20px; line-height: -1em").line_height, Some(20.0));
}

#[test]
fn sizing_keywords_and_replaced() {
    let s = one("width: min-content; min-height: max-content; max-width: fit-content(200px); object-fit: cover; object-position: 20% bottom; aspect-ratio: 16 / 9");
    assert_eq!(s.width, Length::MinContent);
    assert_eq!(s.min_height, Length::MaxContent);
    // fit-content(<length>) keeps its argument for layout.
    assert_eq!(fit_content_arg(s.max_width).map(|a| a.eval(0.0)), Some(200.0));
    let s2 = one("height: stretch; min-width: -webkit-fill-available");
    assert!(is_stretch(s2.height) && is_stretch(s2.min_width));
    assert_eq!(s.object_fit, ObjectFit::Cover);
    assert_eq!(s.object_position, (Length::Percent(20.0), Length::Percent(100.0)));
    assert!((s.aspect_ratio().unwrap() - 16.0 / 9.0).abs() < 1e-5);
    let s = one("inline-size: 50%; inset-inline: 1px 2px");
    assert_eq!(s.width, Length::Percent(50.0));
    assert_eq!((s.inset.left, s.inset.right), (Length::Px(1.0), Length::Px(2.0)));
}

#[test]
fn counter_reset_reversed_set_and_list_style_names() {
    let (doc, t) = styled(
        "<p>a</p><div>b</div><ol reversed start=3></ol>",
        "p { counter-reset: reversed(c) 4 d; counter-set: x 3 y; list-style-type: myStyle } div { counter-reset: none c; list-style: 'ab' }",
    );
    let p = t.get(doc.find_element("p").unwrap()).unwrap();
    assert_eq!(
        p.counter_reset,
        vec![
            CounterReset { name: "c".into(), value: Some(4), reversed: true },
            CounterReset { name: "d".into(), value: None, reversed: false },
        ]
    );
    assert_eq!(p.counter_set, vec![("x".to_string(), 3), ("y".to_string(), 0)]);
    assert_eq!(p.list_style_type, ListStyleType::Named);
    assert_eq!(p.list_style_name().map(|n| &**n), Some("myStyle"));
    let d = t.get(doc.find_element("div").unwrap()).unwrap();
    assert!(d.counter_reset.is_empty(), "invalid counter-reset is dropped");
    assert_eq!(d.list_style_type, ListStyleType::Str);
    let ol = t.get(doc.find_element("ol").unwrap()).unwrap();
    // A reversed list counts down from one above the explicit start.
    assert_eq!(ol.counter_reset, vec![CounterReset { name: "list-item".into(), value: Some(4), reversed: true }]);
    let (doc, t) = styled("<ol reversed></ol>", "");
    let ol = t.get(doc.find_element("ol").unwrap()).unwrap();
    assert_eq!(ol.counter_reset, vec![CounterReset { name: "list-item".into(), value: None, reversed: true }]);
}

#[test]
fn content_and_counters() {
    let (doc, t) = styled(
        "<ol><li data-x='v'>a</li></ol><p>b</p><q>c</q>",
        "li::before { content: counter(item, upper-roman) '. ' attr(data-x) open-quote url(i.png); counter-increment: item 2 } ol { counter-reset: item 5 } p::before { } p::after { content: none } li { quotes: '«' '»' }",
    );
    let li = doc.find_element("li").unwrap();
    let before = t.pseudo(li, PseudoElement::Before).expect("::before generated");
    match &before.content {
        Content::Items(items) => {
            assert_eq!(items.len(), 5);
            assert_eq!(items[0], ContentItem::Counter("item".into(), CounterStyleRef::Type(ListStyleType::UpperRoman)));
            assert_eq!(items[1], ContentItem::String(". ".into()));
            assert_eq!(items[2], ContentItem::Attr("data-x".into()));
            assert_eq!(items[3], ContentItem::OpenQuote);
            assert_eq!(items[4], ContentItem::Url("i.png".into()));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(before.counter_increment, vec![("item".to_string(), 2)]);
    // pseudo inherits from the originating element
    assert_eq!(before.quotes, vec![("«".to_string(), "»".to_string())]);
    assert_eq!(before.display, Display::Inline);
    let ol = doc.find_element("ol").unwrap();
    assert_eq!(t.get(ol).unwrap().counter_reset, vec![CounterReset { name: "item".to_string(), value: Some(5), reversed: false }]);
    let p = doc.find_element("p").unwrap();
    assert!(t.pseudo(p, PseudoElement::Before).is_none(), "no content → no box");
    assert!(t.pseudo(p, PseudoElement::After).is_none(), "content: none → no box");
    // UA: q::before gets open-quote
    let q = doc.find_element("q").unwrap();
    let qb = t.pseudo(q, PseudoElement::Before).expect("q::before");
    assert_eq!(qb.content, Content::Items(vec![ContentItem::OpenQuote]));
    // `content` is ignored on elements
    let (doc, t) = styled("<div>x</div>", "div { content: 'nope' }");
    assert_eq!(style_of(&doc, &t, "div").content, Content::Normal);
}

#[test]
fn pseudo_element_specificity_and_important() {
    let (doc, t) = styled(
        "<p class=c>x</p>",
        "p::before { content: 'a'; color: red } .c::before { color: blue } p::before { color: green !important } p::marker { color: purple }",
    );
    let p = doc.find_element("p").unwrap();
    let b = t.pseudo(p, PseudoElement::Before).unwrap();
    assert_eq!(b.color, Color::rgb(0, 128, 0));
    assert_eq!(b.content, Content::Items(vec![ContentItem::String("a".into())]));
    let m = t.pseudo(p, PseudoElement::Marker).unwrap();
    assert_eq!(m.color, Color::rgb(128, 0, 128));
    assert!(t.pseudo(p, PseudoElement::After).is_none());
}

#[test]
fn hover_state_matching() {
    let doc = rabbithole_html::parse("<div><a href=x><span>l</span></a><b>o</b></div>");
    let sheets = vec![parse_stylesheet("a:hover { color: red } a:hover span { color: blue } div:hover > b { color: green } #t:target { color: purple }")];
    let span = doc.find_element("span").unwrap();
    let a = doc.find_element("a").unwrap();
    let b = doc.find_element("b").unwrap();
    let state = MatchState { hovered: Some(span), ..Default::default() };
    let opts = StyleOptions { state: &state, resolve_url: &|_, u| Some(u.to_string()), document_base: "" };
    let t = style_tree_with(&doc, &sheets, &env(), &opts);
    assert_eq!(t.get(a).unwrap().color, Color::rgb(255, 0, 0));
    assert_eq!(t.get(span).unwrap().color, Color::rgb(0, 0, 255));
    assert_eq!(t.get(b).unwrap().color, Color::rgb(0, 128, 0));
    let plain = style_tree(&doc, &sheets, &env());
    assert_eq!(plain.get(a).unwrap().color, Color::rgb(0, 0, 0xee));
}

#[test]
fn rare_properties_inherit_except_will_change() {
    let (doc, t) = styled(
        "<div><p>x</p></div><span>y</span>",
        "div { caret-color: red; will-change: Transform, top; quotes: none; font-synthesis: style } span { font-synthesis-position: none }",
    );
    let (div, p, span) = (style_of(&doc, &t, "div"), style_of(&doc, &t, "p"), style_of(&doc, &t, "span"));
    assert_eq!(div.rare().will_change().map(|w| &**w), Some("Transform, top"));
    assert_eq!(p.rare().will_change(), None);
    assert_eq!(p.rare().caret_color, Some(Color::rgb(255, 0, 0)));
    assert_eq!((p.rare().quotes, p.rare().font_synthesis_weight, p.rare().font_synthesis_position), (1, false, false));
    assert!(!span.rare().font_synthesis_position && span.rare().font_synthesis_weight);
    assert!(style_of(&doc, &t, "body").rare.is_none(), "untouched styles keep no rare group");
}

#[test]
fn font_stretch_property_and_shorthand() {
    let (doc, t) = styled(
        "<p>x</p><span>y</span><b>z</b><i>w</i>",
        "p { font-stretch: semi-expanded } span { font-width: 60% } b { font: condensed bold 12px serif } i { font-stretch: 75%; font: 10px serif } body { font-stretch: expanded }",
    );
    assert_eq!(style_of(&doc, &t, "p").font_stretch, 112.5);
    assert_eq!(style_of(&doc, &t, "p").font_stretch_percent(), 112);
    assert_eq!(style_of(&doc, &t, "span").font_stretch, 60.0);
    assert_eq!(style_of(&doc, &t, "b").font_stretch, 75.0);
    assert_eq!(style_of(&doc, &t, "b").font_weight, 700);
    assert_eq!(style_of(&doc, &t, "i").font_stretch, 100.0, "the shorthand resets the width");
    assert_eq!(style_of(&doc, &t, "body").font_stretch, 125.0);
}

#[test]
fn font_faces_collected_and_resolved() {
    let doc = rabbithole_html::parse("<p>x</p>");
    let mut sheet = parse_stylesheet(
        "@font-face { font-family: 'My Font'; src: local('x'), url(fonts/my.woff2) format('woff2'), url('my.woff') format(woff); font-weight: 300 700; font-style: italic; font-stretch: 125% condensed; font-display: swap; unicode-range: U+0000-00FF, U+4??; } \
         @media (min-width: 10px) { @font-face { font-family: Other; src: url(o.ttf) } } @keyframes spin { from { transform: rotate(0) } to { transform: rotate(360deg) } }",
    );
    sheet.base_url = Some("https://cdn.example/css/site.css".into());
    let state = MatchState::default();
    let resolve = |base: &str, raw: &str| -> Option<String> { Some(format!("{}/{raw}", base.rsplit_once('/').map(|(d, _)| d).unwrap_or(base))) };
    let opts = StyleOptions { state: &state, resolve_url: &resolve, document_base: "https://example.com/page" };
    let t = style_tree_with(&doc, &[sheet], &env(), &opts);
    assert_eq!(t.font_faces.len(), 2);
    let f: &FontFace = &t.font_faces[0];
    assert_eq!(f.family, "My Font");
    assert_eq!(f.sources.len(), 2, "local() skipped");
    assert_eq!(f.sources[0].url, "https://cdn.example/css/fonts/my.woff2");
    assert_eq!(f.sources[0].format.as_deref(), Some("woff2"));
    assert_eq!(f.weight, (300, 700));
    assert!(f.italic);
    assert_eq!(f.stretch, (75, 125));
    assert_eq!(f.display, "swap");
    assert_eq!(f.unicode_range, Some(vec![(0, 0xff), (0x400, 0x4ff)]));
    assert_eq!(t.font_faces[1].family, "Other");
    assert_eq!(t.font_faces[1].stretch, (100, 100));
    assert_eq!(t.keyframes_for(&doc, None, "spin").map(|(_, frames)| frames.len()), Some(2));
    assert_eq!(t.keyframe_base(None, "spin"), Some("https://cdn.example/css/site.css"));
    assert_eq!(t.root_font_size, 16.0);
}

#[test]
fn urls_resolved_against_sheet_base() {
    let doc = rabbithole_html::parse("<div>x</div>");
    let mut sheet = parse_stylesheet("div { background: url(img/bg.png) }");
    sheet.base_url = Some("https://cdn.example/css/a.css".into());
    let state = MatchState::default();
    let resolve = |base: &str, raw: &str| -> Option<String> { Some(format!("{}/{raw}", base.rsplit_once('/').map(|(d, _)| d).unwrap_or(base))) };
    let opts = StyleOptions { state: &state, resolve_url: &resolve, document_base: "https://example.com/" };
    let t = style_tree_with(&doc, &[sheet], &env(), &opts);
    let d = t.get(doc.find_element("div").unwrap()).unwrap();
    assert_eq!(d.background_image.as_deref(), Some("https://cdn.example/css/img/bg.png"));
}

#[test]
fn var_in_new_properties_and_wide_keywords() {
    let (doc, t) = styled(
        "<div><p>x</p></div>",
        ":root { --g: 12px; --c: red } div { gap: var(--g); box-shadow: 0 0 2px var(--c); border-collapse: collapse } p { gap: inherit; border-collapse: initial; flex-grow: 2; flex: initial }",
    );
    let d = style_of(&doc, &t, "div");
    assert_eq!(d.row_gap, Length::Px(12.0));
    assert_eq!(d.box_shadow[0].color, Color::rgb(255, 0, 0));
    assert!(d.border_collapse);
    let p = style_of(&doc, &t, "p");
    assert_eq!(p.row_gap, Length::Px(12.0));
    assert!(!p.border_collapse);
    assert_eq!(p.flex_grow, 0.0);
    // border-spacing inherits
    let (doc, t) = styled("<table><tr><td>x</td></tr></table>", "table { border-spacing: 4px 6px }");
    assert_eq!(style_of(&doc, &t, "td").border_spacing, (4.0, 6.0));
}

/// Custom property names are case-sensitive and must keep their case
/// (google.com's `:root{--xhUGwc:#fff}` backgrounds were transparent).
#[test]
fn custom_property_names_keep_case() {
    let (doc, t) = styled(
        "<div>x</div><p>y</p>",
        ":root { --xhUGwc: #fff; --xhugwc: #000 } div { background-color: var(--xhUGwc) } p { background-color: var(--xhugwc) }",
    );
    assert_eq!(style_of(&doc, &t, "div").background_color, Color::rgb(255, 255, 255));
    assert_eq!(style_of(&doc, &t, "p").background_color, Color::rgb(0, 0, 0));
}

#[test]
fn transitions_animations_misc() {
    let s = one("transition: opacity .3s ease-in 1s, transform 200ms; animation: spin 2s linear infinite alternate; pointer-events: none; user-select: none; appearance: none; resize: vertical; scroll-margin-top: 10px");
    assert_eq!(s.transitions.len(), 2);
    assert_eq!(s.transitions[0].property, "opacity");
    assert!((s.transitions[0].duration - 0.3).abs() < 1e-6 && (s.transitions[0].delay - 1.0).abs() < 1e-6);
    assert_eq!(s.transitions[0].timing, "ease-in");
    assert!((s.transitions[1].duration - 0.2).abs() < 1e-6);
    assert_eq!(s.animations.len(), 1);
    assert_eq!(s.animations[0].name, "spin");
    // Keyframes names keep their case in the shorthand.
    assert_eq!(one("animation: moveAnimation 2s").animations[0].name, "moveAnimation");
    assert_eq!(s.animations[0].iterations, None);
    assert_eq!(s.animations[0].direction, "alternate");
    assert_eq!(s.pointer_events, PointerEvents::None);
    assert_eq!(s.user_select, UserSelect::None);
    assert_eq!(s.appearance, Appearance::None);
    assert_eq!(s.resize, Resize::Vertical);
    assert_eq!(s.scroll_margin_top, 10.0);
    let s = one("transition-property: color, background-color; transition-duration: 1s");
    assert_eq!(s.transitions.len(), 2);
    assert_eq!(s.transitions[1].property, "background-color");
    assert_eq!(s.transitions[1].duration, 1.0);
    // The properties (names) set how many transitions (animations) there
    // are, whatever the order; what other lists have beyond them is not one.
    let properties = |css: &str| one(css).transitions.iter().map(|t| (t.property.clone(), t.duration)).collect::<Vec<_>>();
    let t = |p: &str, d: f32| (p.to_string(), d);
    assert_eq!(properties("transition: opacity 2s; transition-delay: 0s, 0s"), [t("opacity", 2.0), t("", 2.0)]);
    assert_eq!(properties("transition-duration: 1s, 2s; transition-property: opacity"), [t("opacity", 1.0), t("", 2.0)]);
    assert_eq!(properties("transition-duration: 1s, 2s"), [t("all", 1.0), t("", 2.0)]);
    assert_eq!(properties("transition-duration: 1s, 2s; transition-property: opacity; transition-property: color, width, left"), [t("color", 1.0), t("width", 2.0), t("left", 1.0)]);
    let names = |css: &str| one(css).animations.iter().map(|a| (a.name.clone(), a.duration)).collect::<Vec<_>>();
    assert_eq!(names("animation: a 1s; animation-delay: 0s, 0s"), [t("a", 1.0), t("", 1.0)]);
    assert_eq!(names("animation-duration: 1s, 2s; animation-name: a"), [t("a", 1.0), t("", 2.0)]);
}

#[test]
fn ua_form_controls_and_placeholder() {
    let ua = parse_stylesheet(crate::ua::UA_CSS);
    let mut rules = Vec::new();
    ua.active_rules(&env(), &mut rules);
    let placeholder = rules.iter().any(|r| {
        r.selectors.iter().any(|s| s.pseudo_element == Some(PseudoElement::Placeholder)) && r.declarations.iter().any(|d| d.name == "color")
    });
    assert!(placeholder, "UA sheet styles ::placeholder");
    let (doc, t) = styled("<input type=checkbox><button>b</button><textarea cols=20 rows=3></textarea><input size=10 id=s>", "");
    let cb = style_of(&doc, &t, "input");
    assert_eq!(cb.width, Length::Px(13.0));
    assert_eq!(cb.appearance, Appearance::Auto);
    let b = style_of(&doc, &t, "button");
    assert_eq!(b.display, Display::InlineBlock);
    assert!(b.cursor_pointer());
    let (cdoc, ct) = styled("<p></p><span></span><em></em>", "p { cursor: url(x.cur), nw-resize } span { cursor: help; cursor: bogus } em { cursor: default }");
    assert_eq!(style_of(&cdoc, &ct, "p").cursor, "nw-resize");
    assert_eq!(style_of(&cdoc, &ct, "span").cursor, "help");
    assert_eq!(style_of(&cdoc, &ct, "em").cursor, "default");
    // Square in CSS: the 2px rounding of the native look is painted by
    // layout while the UA colors are untouched (appearance: none and
    // author-styled buttons are square, like in Blink).
    assert_eq!(b.border_radius, 0.0);
    let ta = style_of(&doc, &t, "textarea");
    assert_eq!(ta.white_space, WhiteSpace::PreWrap);
    assert_eq!(ta.resize, Resize::Both);
    assert!(matches!(ta.width, Length::Px(w) if w > 100.0), "{:?}", ta.width);
    let sized = doc.element_by_id("s").unwrap();
    // The intrinsic character count is resolved in layout against the
    // selected font. It must not synthesize a computed CSS width.
    assert_eq!(t.get(sized).unwrap().width, Length::Auto);
    let (doc, t) = styled("<input size=10 style='width:51px'>", "");
    assert_eq!(style_of(&doc, &t, "input").width, Length::Px(51.0));
}

#[test]
fn presentational_extras() {
    let (doc, t) = styled(
        "<body link=red background=bg.gif><a href=x>a</a><table border=1 cellspacing=0><tr><td>c</td></tr></table><img align=left src=i><ol type=A><li>x</li></ol><hr color=blue size=3></body>",
        "",
    );
    assert_eq!(style_of(&doc, &t, "a").color, Color::rgb(255, 0, 0));
    assert_eq!(style_of(&doc, &t, "body").background_image.as_deref(), Some("bg.gif"));
    let td = style_of(&doc, &t, "td");
    assert_eq!(td.border_width.top, 1.0);
    assert_eq!(style_of(&doc, &t, "table").border_spacing, (0.0, 0.0));
    assert_eq!(style_of(&doc, &t, "img").float, Float::Left);
    assert_eq!(style_of(&doc, &t, "ol").list_style_type, ListStyleType::UpperAlpha);
    let hr = style_of(&doc, &t, "hr");
    assert_eq!(hr.border_color.top, Color::rgb(0, 0, 255));
    assert_eq!(hr.height, Length::Px(3.0));
}

#[test]
fn stacking_context_detection() {
    assert!(one("opacity: .5").is_stacking_context());
    assert!(one("position: relative; z-index: 1").is_stacking_context());
    assert!(!one("position: relative").is_stacking_context());
    assert!(one("isolation: isolate").is_stacking_context());
    assert!(one("will-change: transform").is_stacking_context());
    assert!(one("position: fixed").is_stacking_context());
}

#[test]
fn will_change_creates_contexts_and_containing_blocks() {
    for name in ["translate", "rotate", "scale", "perspective", "transform-style", "view-transition-name", "position", "clip-path", "mask", "mix-blend-mode", "opacity", "contain"] {
        assert!(one(&format!("will-change: {name}")).is_stacking_context(), "{name}");
    }
    assert!(!one("will-change: height").is_stacking_context());
    assert!(!one("will-change: scroll-position, contents").is_stacking_context());
    for name in ["filter", "backdrop-filter", "transform", "perspective", "contain", "translate"] {
        assert!(one(&format!("will-change: {name}")).establishes_fixed_containing_block(), "{name}");
    }
    assert!(!one("will-change: opacity").establishes_fixed_containing_block());
    // `position` contains absolute boxes only.
    let s = one("will-change: position");
    assert!(!s.establishes_fixed_containing_block() && s.establishes_abs_containing_block());
    assert!(one("will-change: opacity, filter").establishes_fixed_containing_block());
    // z-index needs a positioned box or a flex or grid item.
    assert!(!one("will-change: z-index").is_stacking_context());
    assert!(one("position: relative; will-change: z-index").is_stacking_context());
    let (doc, t) = styled("<div><p>x</p></div>", "div { display: flex } p { will-change: z-index }");
    assert!(style_of(&doc, &t, "p").is_stacking_context());
    // The root's filter belongs to the viewport.
    let (doc, t) = styled("<p>x</p>", "html { will-change: filter }");
    let root = doc.find_element("html").unwrap();
    assert!(!t.get(root).unwrap().establishes_fixed_containing_block());
}

#[test]
fn wikipedia_grid_template_shorthand_and_areas() {
    let html = r#"<div class="inner"><div class="notice">n</div><div class="content">c</div></div>"#;
    let css = ".inner{display:grid;column-gap:24px;grid-template:min-content 1fr min-content / 12.25rem minmax(0,1fr);grid-template-areas:'siteNotice siteNotice' 'columnStart pageContent' 'footer footer'} .content{grid-area:pageContent} .notice{grid-area:siteNotice}";
    let doc = rabbithole_html::parse(html);
    let sheet = rabbithole_css::parse_stylesheet(css);
    let env = MediaEnv { width: 1280.0, height: 800.0, screen: true, scripting: true };
    let t = style_tree(&doc, &[sheet], &env);
    let inner = doc.find_element("div").unwrap();
    let s = t.get(inner).unwrap();
    eprintln!("rows={:?}\ncols={:?}\nareas={:?}", s.grid_template_rows, s.grid_template_columns, s.grid_template_areas);
    assert_eq!(s.grid_template_areas.len(), 3);
    assert_eq!(s.grid_template_rows.len(), 3, "rows: {:?}", s.grid_template_rows);
    assert_eq!(s.grid_template_columns.len(), 2, "cols: {:?}", s.grid_template_columns);
    let content = doc.descendants(0).find(|&n| doc.element(n).map(|e| e.has_class("content")).unwrap_or(false)).unwrap();
    let cs = t.get(content).unwrap();
    eprintln!("content: rs={:?} re={:?} cs={:?} ce={:?}", cs.grid_row_start, cs.grid_row_end, cs.grid_column_start, cs.grid_column_end);
    assert_eq!(cs.grid_row_start, GridLine::Named("pageContent".into(), false));
    assert_eq!(cs.grid_column_end, GridLine::Named("pageContent".into(), false));
}

#[test]
fn image_set_picks_supported_1x() {
    let s = one("background-image: image-set(url(a.jxl) type('image/jxl') 1x, url(b.avif) type('image/avif') 1x, url(c.png) 2x)");
    assert_eq!(*s.background_layers[0].image.used(), BackgroundImage::Url("b.avif".into()));
    let s = one("background-image: -webkit-image-set(url(hi.png) 2x, url(lo.png) 1x)");
    assert_eq!(*s.background_layers[0].image.used(), BackgroundImage::Url("lo.png".into()));
}

struct DprRestore(f32);
impl Drop for DprRestore {
    fn drop(&mut self) {
        rabbithole_css::media::set_device_pixel_ratio(self.0);
    }
}

#[test]
fn image_set_follows_the_device_pixel_ratio() {
    let _restore = DprRestore(rabbithole_css::media::device_pixel_ratio());
    let set = "background-image: image-set(url(a.png) 1x, url(b.png) 2x, url(c.png) 3x)";
    let chosen = |dpr: f32, decls: &str| {
        rabbithole_css::media::set_device_pixel_ratio(dpr);
        one(decls).background_layers[0].image.used().clone()
    };
    assert_eq!(chosen(1.0, set), BackgroundImage::Url("a.png".into()));
    assert_eq!(chosen(2.0, set), BackgroundImage::ScaledUrl("b.png".into(), 2.0));
    // Smallest resolution >= the ratio.
    assert_eq!(chosen(2.625, set), BackgroundImage::ScaledUrl("c.png".into(), 3.0));
    assert_eq!(chosen(3.0, set), BackgroundImage::ScaledUrl("c.png".into(), 3.0));
    // Nothing dense enough: the densest one, shown at its own scale.
    assert_eq!(chosen(4.0, set), BackgroundImage::ScaledUrl("c.png".into(), 3.0));
    // Other units, `type()` filtering and the 1x default of a bare url.
    assert_eq!(chosen(2.0, "background-image: image-set(url(a.png), url(b.png) 192dpi)"), BackgroundImage::ScaledUrl("b.png".into(), 2.0));
    assert_eq!(chosen(2.0, "background-image: image-set(url(a.png) 1x, url(b.avif) type('image/xyz') 2x)"), BackgroundImage::Url("a.png".into()));
    assert_eq!(chosen(3.0, "background-image: image-set(url(a.png))"), BackgroundImage::Url("a.png".into()));
    // `content` takes the same choice.
    rabbithole_css::media::set_device_pixel_ratio(2.625);
    let s = one("content: image-set(url(a.png) 1x, url(b.png) 2x)");
    assert_eq!(s.content, Content::Items(vec![ContentItem::ScaledUrl("b.png".into(), 2.0)]));
    rabbithole_css::media::set_device_pixel_ratio(1.0);
    let s = one("content: image-set(url(a.png) 1x, url(b.png) 2x)");
    assert_eq!(s.content, Content::Items(vec![ContentItem::Url("a.png".into())]));
}

#[test]
fn part_rules_reach_named_parts_of_the_hosts_shadow_tree() {
    use rabbithole_gfx::Color;
    let mut doc = rabbithole_html::parse("<html><body><div id=host></div><div id=other></div></body></html>");
    let host = doc.element_by_id("host").unwrap();
    let root = doc.attach_shadow(host);
    let a = doc.create_element("div", vec![("part".into(), "label big".into())]);
    let b = doc.create_element("div", vec![("part".into(), "label".into())]);
    let c = doc.create_element("div", vec![]);
    doc.append_child(root, a);
    doc.append_child(root, b);
    doc.append_child(root, c);
    let doc_sheet = parse_stylesheet("#host::part(label) { color: rgb(0, 128, 0) } #host::part(big label) { margin-left: 4px } #other::part(label) { color: rgb(255, 0, 0) !important }");
    let mut shadow_sheet = parse_stylesheet("div { color: rgb(0, 0, 255); margin-left: 1px }");
    shadow_sheet.shadow_scopes = vec![root];
    let state = MatchState::default();
    let opts = StyleOptions { state: &state, resolve_url: &|_, r| Some(r.to_string()), document_base: "https://t.test/" };
    let tree = style_tree_with(&doc, &[doc_sheet, shadow_sheet], &env(), &opts);
    // The outer rule beats the part's own rules.
    assert_eq!(tree.get(a).unwrap().color, Color::rgb(0, 128, 0));
    assert_eq!(tree.get(a).unwrap().margin.left, Length::Px(4.0));
    assert_eq!(tree.get(b).unwrap().color, Color::rgb(0, 128, 0));
    assert_eq!(tree.get(b).unwrap().margin.left, Length::Px(1.0));
    assert_eq!(tree.get(c).unwrap().color, Color::rgb(0, 0, 255));
    // The host itself is not a part.
    assert_ne!(tree.get(host).unwrap().color, Color::rgb(0, 128, 0));
}

#[test]
fn shadow_tree_scoping_host_and_slotted() {
    use rabbithole_gfx::Color;
    let mut doc = rabbithole_html::parse("<html><body><x-card id=host><span class=t slot=title>T</span><em>body</em></x-card><p class=inner>doc p</p></body></html>");
    let host = doc.element_by_id("host").unwrap();
    let root = doc.attach_shadow(host);
    let h1 = doc.create_element("h1", vec![]);
    let slot_t = doc.create_element("slot", vec![("name".into(), "title".into())]);
    let p = doc.create_element("p", vec![("class".into(), "inner".into())]);
    let slot_d = doc.create_element("slot", vec![]);
    doc.append_child(root, h1);
    doc.append_child(h1, slot_t);
    doc.append_child(root, p);
    doc.append_child(root, slot_d);
    let doc_sheet = parse_stylesheet("p.inner { color: rgb(0, 0, 255) } x-card { color: rgb(0, 128, 0) } span { font-weight: 700 }");
    let mut shadow_sheet = parse_stylesheet(":host { display: block; color: rgb(255, 0, 0); padding-left: 3px } p { color: rgb(1, 2, 3) } ::slotted(em) { color: rgb(9, 9, 9) } h1 ::slotted(.t) { color: rgb(7, 7, 7) } :host(#host) h1 { margin-left: 5px }");
    shadow_sheet.shadow_scopes = vec![root];
    let state = MatchState::default();
    let opts = StyleOptions { state: &state, resolve_url: &|_, r| Some(r.to_string()), document_base: "https://t.test/" };
    let tree = style_tree_with(&doc, &[doc_sheet, shadow_sheet], &env(), &opts);
    let host_s = tree.get(host).unwrap();
    // Outer (document) normal rules beat :host rules; :host still applies.
    assert_eq!(host_s.color, Color::rgb(0, 128, 0));
    assert_eq!(host_s.display, Display::Block);
    assert_eq!(host_s.padding.left, Length::Px(3.0));
    // Document rules don't reach into the shadow tree, and vice versa.
    assert_eq!(tree.get(p).unwrap().color, Color::rgb(1, 2, 3));
    let doc_p = doc.descendants(Document::ROOT).find(|&n| doc.is_element(n, "p")).unwrap();
    assert_eq!(tree.get(doc_p).unwrap().color, Color::rgb(0, 0, 255));
    // ::slotted() with and without a slot-side compound; slotted content
    // inherits through the slot (flat tree) and keeps document rules.
    let span = doc.find_element("span").unwrap();
    let em = doc.find_element("em").unwrap();
    assert_eq!(tree.get(em).unwrap().color, Color::rgb(9, 9, 9));
    assert_eq!(tree.get(span).unwrap().color, Color::rgb(7, 7, 7));
    assert_eq!(tree.get(span).unwrap().font_weight, 700);
    // :host(...) as an ancestor compound.
    assert_eq!(tree.get(h1).unwrap().margin.left, Length::Px(5.0));
    assert_eq!(tree.get(slot_t).unwrap().display, Display::Contents);
}

#[test]
fn nesting_cascade_source_order_and_parent_specificity() {
    let (doc, tree) = styled("<div class=parent><span class=child>x</span></div>",
        ".parent, #absent { & > .child { color:green } } .parent { & {background:red} background:blue; } .parent > .child {color:red}");
    assert_eq!(style_of(&doc, &tree, "span").color, Color::rgb(0, 128, 0));
    assert_eq!(style_of(&doc, &tree, "div").background_color, Color::rgb(0, 0, 255));
}

#[test]
fn nesting_incremental_parent_class_and_dynamic_state() {
    use crate::restyle::StyleEngine;
    let mut doc = rabbithole_html::parse("<div><span>x</span></div>");
    let sheets = vec![parse_stylesheet("span {color:red} .active { > span {color:green} &:hover > span {color:blue} }")];
    let parent = doc.find_element("div").unwrap();
    let child = doc.find_element("span").unwrap();
    let env = env();
    let state = MatchState::default();
    let opts = StyleOptions { state: &state, resolve_url: &|_, s| Some(s.to_string()), document_base: "" };
    let mut engine = StyleEngine::new(&sheets, &env);
    let mut tree = engine.full(&doc, &sheets, &opts);
    assert_eq!(tree.get(child).unwrap().color, Color::rgb(255, 0, 0));
    doc.track_mutations(true);
    doc.set_attr(parent, "class", Some("active"));
    let log = doc.take_mutations();
    engine.update(&doc, &mut tree, &log, &opts, &sheets);
    assert_eq!(tree.get(child).unwrap().color, Color::rgb(0, 128, 0));
    let hovered = MatchState { hovered: Some(parent), ..Default::default() };
    let opts = StyleOptions { state: &hovered, ..opts };
    let log = doc.take_mutations();
    engine.update(&doc, &mut tree, &log, &opts, &sheets);
    assert_eq!(tree.get(child).unwrap().color, Color::rgb(0, 0, 255));
    doc.set_attr(parent, "class", None);
    let log = doc.take_mutations();
    engine.update(&doc, &mut tree, &log, &opts, &sheets);
    assert_eq!(tree.get(child).unwrap().color, Color::rgb(255, 0, 0));
}

#[test]
fn nth_of_membership_changes_restyle_forward_and_reverse_siblings() {
    use crate::restyle::StyleEngine;
    let mut doc = rabbithole_html::parse("<section class=group><i class=item id=a></i><i id=b></i><i class=item id=c></i></section>");
    let sheets = vec![parse_stylesheet("i {color:red; background:white} i:nth-child(2 of .group > .item) {color:green} i:nth-last-child(2 of .item) {background:blue}")];
    let a = doc.element_by_id("a").unwrap(); let b = doc.element_by_id("b").unwrap(); let c = doc.element_by_id("c").unwrap();
    let state = MatchState::default();
    let opts = StyleOptions { state: &state, resolve_url: &|_, s| Some(s.to_string()), document_base: "" };
    let mut engine = StyleEngine::new(&sheets, &env());
    let mut tree = engine.full(&doc, &sheets, &opts);
    assert_eq!(tree.get(c).unwrap().color, Color::rgb(0, 128, 0));
    assert_eq!(tree.get(a).unwrap().background_color, Color::rgb(0, 0, 255));
    doc.track_mutations(true);
    doc.set_attr(b, "class", Some("item"));
    let log = doc.take_mutations(); engine.update(&doc, &mut tree, &log, &opts, &sheets);
    assert_eq!(tree.get(b).unwrap().color, Color::rgb(0, 128, 0));
    assert_eq!(tree.get(c).unwrap().color, Color::rgb(255, 0, 0));
    assert_eq!(tree.get(a).unwrap().background_color, Color::rgb(255, 255, 255));
    assert_eq!(tree.get(b).unwrap().background_color, Color::rgb(0, 0, 255));
    doc.set_attr(a, "class", None);
    let log = doc.take_mutations(); engine.update(&doc, &mut tree, &log, &opts, &sheets);
    assert_eq!(tree.get(c).unwrap().color, Color::rgb(0, 128, 0));
    doc.set_attr(doc.find_element("section").unwrap(), "class", None);
    let log = doc.take_mutations(); engine.update(&doc, &mut tree, &log, &opts, &sheets);
    assert_eq!(tree.get(c).unwrap().color, Color::rgb(255, 0, 0));
}

#[test]
fn incremental_hover_removal_and_reinsertion_keep_old_ancestor_styles_current() {
    let mut doc=rabbithole_html::parse("<section id=left><div id=branch><button id=target>x</button></div><span class=marker>left</span></section><aside id=after></aside><section id=right><span class=marker>right</span></section>");
    let sheets=vec![parse_stylesheet("section{background:green}.marker,aside{color:green}section:hover{background:red}section:hover .marker{color:red}#left:hover+aside{color:red}")];
    let left=doc.element_by_id("left").unwrap();let right=doc.element_by_id("right").unwrap();
    let branch=doc.element_by_id("branch").unwrap();let target=doc.element_by_id("target").unwrap();
    let after=doc.element_by_id("after").unwrap();
    let state=MatchState{hovered:Some(target),..Default::default()};
    let opts=StyleOptions{state:&state,resolve_url:&|_,s|Some(s.to_string()),document_base:""};
    let mut engine=crate::StyleEngine::new(&sheets,&env());
    let mut tree=engine.full(&doc,&sheets,&opts);
    assert_eq!(tree.get(left).unwrap().background_color,Color::rgb(255,0,0));
    assert_eq!(tree.get(after).unwrap().color,Color::rgb(255,0,0));
    doc.track_mutations(true);
    doc.detach(branch);
    let log=doc.take_mutations();
    engine.update(&doc,&mut tree,&log,&opts,&sheets);
    assert_eq!(tree.get(left).unwrap().background_color,Color::rgb(0,128,0));
    assert_eq!(tree.get(after).unwrap().color,Color::rgb(0,128,0));
    let full=style_tree_with(&doc,&sheets,&env(),&opts);
    for node in doc.descendants(Document::ROOT).filter(|&node|doc.element(node).is_some()) {
        assert_eq!(tree.get(node),full.get(node),"after remove node={node}");
    }
    doc.append_child(right,branch);
    let log=doc.take_mutations();
    engine.update(&doc,&mut tree,&log,&opts,&sheets);
    assert_eq!(tree.get(left).unwrap().background_color,Color::rgb(0,128,0));
    assert_eq!(tree.get(right).unwrap().background_color,Color::rgb(255,0,0));
    let full=style_tree_with(&doc,&sheets,&env(),&opts);
    for node in doc.descendants(Document::ROOT).filter(|&node|doc.element(node).is_some()) {
        assert_eq!(tree.get(node),full.get(node),"after reinsert node={node}");
    }
}

#[test]
fn incremental_active_and_focus_within_reparent_without_changing_state_ids() {
    for focus in [false,true] {
        let mut doc=rabbithole_html::parse("<section id=left><input id=target></section><section id=right></section>");
        let sheets=vec![parse_stylesheet("section{background:green}section:active,section:focus-within{background:red}")];
        let left=doc.element_by_id("left").unwrap();let right=doc.element_by_id("right").unwrap();let target=doc.element_by_id("target").unwrap();
        let state=if focus {MatchState{focused:Some(target),..Default::default()}} else {MatchState{active:Some(target),..Default::default()}};
        let opts=StyleOptions{state:&state,resolve_url:&|_,s|Some(s.to_string()),document_base:""};
        let mut engine=crate::StyleEngine::new(&sheets,&env());
        let mut tree=engine.full(&doc,&sheets,&opts);
        assert_eq!(tree.get(left).unwrap().background_color,Color::rgb(255,0,0));
        doc.track_mutations(true);
        doc.append_child(right,target);
        let log=doc.take_mutations();
        engine.update(&doc,&mut tree,&log,&opts,&sheets);
        assert_eq!(tree.get(left).unwrap().background_color,Color::rgb(0,128,0),"focus={focus}");
        assert_eq!(tree.get(right).unwrap().background_color,Color::rgb(255,0,0),"focus={focus}");
        let full=style_tree_with(&doc,&sheets,&env(),&opts);
        for node in doc.descendants(Document::ROOT).filter(|&node|doc.element(node).is_some()) {
            assert_eq!(tree.get(node),full.get(node),"focus={focus} node={node}");
        }
    }
}

fn clip(css: &str) -> Option<ClipPath> {
    one(&format!("clip-path: {css}")).clip_path.map(|c| (*c).clone())
}

#[test]
fn clip_path_basic_shapes() {
    let px = Length::Px;
    let pc = Length::Percent;
    assert_eq!(clip("none"), None);
    assert!(one("clip-path: circle(10px)").creates_stacking_context);
    assert_eq!(clip("circle()"), Some(ClipPath::Shape(BasicShape::Circle { r: ShapeRadius::ClosestSide, at: (pc(50.0), pc(50.0)) }, ShapeBox::Border)));
    assert_eq!(
        clip("circle(farthest-side at right 10px top 5px) padding-box"),
        Some(ClipPath::Shape(BasicShape::Circle { r: ShapeRadius::FarthestSide, at: (Length::Calc(-10.0, 100.0), px(5.0)) }, ShapeBox::Padding))
    );
    // Only `background-position` takes three values (CSS Values 4 §9).
    assert_eq!(clip("circle(farthest-side at right 10px top) padding-box"), None);
    assert_eq!(
        clip("content-box ellipse(20px 50% at 0 0)"),
        Some(ClipPath::Shape(BasicShape::Ellipse { rx: ShapeRadius::Len(px(20.0)), ry: ShapeRadius::Len(pc(50.0)), at: (px(0.0), px(0.0)) }, ShapeBox::Content))
    );
    let zero = (px(0.0), px(0.0));
    assert_eq!(
        clip("inset(10px 20% round 5px)"),
        Some(ClipPath::Shape(BasicShape::Inset { insets: [px(10.0), pc(20.0), px(10.0), pc(20.0)], radii: [(px(5.0), px(5.0)); 4] }, ShapeBox::Border))
    );
    assert_eq!(
        clip("rect(auto 10px 20px auto)"),
        Some(ClipPath::Shape(BasicShape::Inset { insets: [pc(0.0), Length::Calc(-10.0, 100.0), Length::Calc(-20.0, 100.0), pc(0.0)], radii: [zero; 4] }, ShapeBox::Border))
    );
    assert_eq!(
        clip("polygon(evenodd, 0 0, 100% 0, 50% 100%)"),
        Some(ClipPath::Shape(BasicShape::Polygon { evenodd: true, points: vec![(px(0.0), px(0.0)), (pc(100.0), px(0.0)), (pc(50.0), pc(100.0))], round: 0.0 }, ShapeBox::Border))
    );
    assert!(matches!(clip("path(evenodd, 'M0 0 L10 0 L10 10 Z')"), Some(ClipPath::Shape(BasicShape::Path { evenodd: true, .. }, _))));
    // xywh() and rect() compute to inset().
    assert!(matches!(clip("xywh(0 1% 2px 3%)"), Some(ClipPath::Shape(BasicShape::Inset { insets: [Length::Percent(1.0), Length::Calc(-2.0, 100.0), Length::Percent(96.0), Length::Px(0.0)], .. }, _))));
    assert!(matches!(clip("rect(auto 1% auto 2px)"), Some(ClipPath::Shape(BasicShape::Inset { insets: [Length::Percent(0.0), Length::Percent(99.0), Length::Percent(0.0), Length::Px(2.0)], .. }, _))));
    for invalid in ["path('')", "path('M1 2 L3')", "path(evenodd extra, 'M1 2')"] {
        assert!(clip(invalid).is_none(), "{invalid}");
    }
    assert!(matches!(
        clip("shape(from 0 0, line to 100% 0, hline by -50%, curve to 0 100% with 10px 10px, arc by 5px 5px of 10px cw large, close)"),
        Some(ClipPath::Shape(BasicShape::Shape { evenodd: false, .. }, ShapeBox::Border))
    ));
    assert_eq!(clip("margin-box"), Some(ClipPath::Box(ShapeBox::Margin)));
    assert_eq!(clip("url(#c)"), Some(ClipPath::Url("c".into())));
    assert_eq!(clip("url(other.svg#c)"), Some(ClipPath::Url(String::new())));
    // Invalid values are ignored.
    assert_eq!(clip("circle(-10px)"), None);
    assert_eq!(clip("ellipse(10px)"), None);
    assert_eq!(clip("circle(10px) border-box padding-box"), None);
    assert_eq!(clip("xywh(0 0 -1px 10px)"), None);
}

#[test]
fn basic_shape_geometry() {
    use crate::shapes::{basic_shape_path, basic_shape_rounded};
    use rabbithole_gfx::Rect;
    let rb = Rect::new(10.0, 20.0, 200.0, 100.0);
    let shape = |css: &str| match clip(css) {
        Some(ClipPath::Shape(s, _)) => s,
        other => panic!("{other:?}"),
    };
    // inset(): insets scale down when they exceed the box.
    let (r, _) = basic_shape_rounded(&shape("inset(10px 150px 20px 150px)"), rb).unwrap();
    assert_eq!((r.x, r.y, r.w, r.h), (110.0, 30.0, 0.0, 70.0));
    // Radius percentages resolve against the reference box.
    let (_, q) = basic_shape_rounded(&shape("inset(80% 0 0 round 8%)"), rb).unwrap();
    assert!((q[0].0 - 16.0).abs() < 1e-3 && (q[0].1 - 8.0).abs() < 1e-3, "{q:?}");
    // circle(): percentages of the normalized diagonal; side keywords.
    let (r, _) = basic_shape_rounded(&shape("circle(closest-side at 50px 50%)"), rb).unwrap();
    assert_eq!((r.x, r.y, r.w), (10.0, 20.0, 100.0));
    let (r, _) = basic_shape_rounded(&shape("circle(farthest-corner at 0 0)"), rb).unwrap();
    assert!((r.w / 2.0 - 200f32.hypot(100.0)).abs() < 1e-3);
    // xywh() / rect() rectangles.
    let (r, _) = basic_shape_rounded(&shape("xywh(10px 10% 50% 20px)"), rb).unwrap();
    assert_eq!((r.x, r.y, r.w, r.h), (20.0, 30.0, 100.0, 20.0));
    let (r, _) = basic_shape_rounded(&shape("rect(10px auto auto 20%)"), rb).unwrap();
    assert_eq!((r.x, r.y, r.w, r.h), (50.0, 30.0, 160.0, 90.0));
    // polygon() and path() are positioned in the box.
    let (p, rule) = basic_shape_path(&shape("polygon(evenodd, 0 0, 100% 0, 0 100%)"), rb);
    assert_eq!(rule, rabbithole_gfx::FillRule::EvenOdd);
    assert_eq!(p[1], rabbithole_gfx::PathSeg::LineTo(rabbithole_gfx::Point::new(210.0, 20.0)));
    let (p, _) = basic_shape_path(&shape("path('M5 5 L 10 5')"), rb);
    assert_eq!(p[0], rabbithole_gfx::PathSeg::MoveTo(rabbithole_gfx::Point::new(15.0, 25.0)));
    // shape(): relative commands accumulate from the current point.
    let (p, _) = basic_shape_path(&shape("shape(from 10px 10px, hline by 50%, vline to 100%, close)"), rb);
    assert_eq!(p[1], rabbithole_gfx::PathSeg::LineTo(rabbithole_gfx::Point::new(120.0, 30.0)));
    assert_eq!(p[2], rabbithole_gfx::PathSeg::LineTo(rabbithole_gfx::Point::new(120.0, 120.0)));
}

#[test]
fn legacy_clip_rect() {
    let px = Length::Px;
    assert_eq!(one("clip: rect(1px, auto, 3px, 4px)").clip_rect, Some([px(1.0), Length::Auto, px(3.0), px(4.0)]));
    assert_eq!(one("clip: rect(1px auto 3px -4px)").clip_rect, Some([px(1.0), Length::Auto, px(3.0), px(-4.0)]));
    assert_eq!(one("clip: auto").clip_rect, None);
    // Mixed separators and percentages are invalid.
    assert_eq!(one("clip: rect(1px 2px, 3px, 4px)").clip_rect, None);
    assert_eq!(one("clip: rect(1px, 2px, 3px, 10%)").clip_rect, None);
}

#[test]
fn border_shape_and_corner_shape() {
    let shape = |css: &str| one(css).border_shape.map(|s| (*s).clone());
    assert!(matches!(shape("border-shape: circle(50%) padding-box"), Some(BorderShape { outer: ClipPath::Shape(BasicShape::Circle { .. }, ShapeBox::Padding), inner: None, .. })));
    assert!(matches!(shape("border-shape: circle(50%)"), Some(BorderShape { outer: ClipPath::Shape(_, ShapeBox::HalfBorder), inner: None, .. })));
    assert!(matches!(shape("border-shape: circle() inset(2px)"), Some(BorderShape { outer: ClipPath::Shape(_, ShapeBox::Border), inner: Some(ClipPath::Shape(_, ShapeBox::Padding)), .. })));
    assert_eq!(shape("border-shape: circle() padding-box margin-box"), None);
    assert_eq!(one("border-shape: none").border_shape, None);
    assert_eq!(one("corner-shape: bevel").corner_shape, [CornerShape::Bevel; 4]);
    assert_eq!(
        one("corner-shape: notch scoop").corner_shape,
        [CornerShape::Notch, CornerShape::Scoop, CornerShape::Notch, CornerShape::Scoop]
    );
    assert_eq!(one("corner-shape: superellipse(0)").corner_shape, [CornerShape::Bevel; 4]);
    assert_eq!(one("corner-shape: superellipse(1.5)").corner_shape, [CornerShape::Superellipse(1.5); 4]);
    assert_eq!(one("corner-shape: superellipse(-infinity)").corner_shape, [CornerShape::Notch; 4]);
    assert_eq!(one("corner-shape: round; corner-top-left-shape: square").corner_shape[0], CornerShape::Square);
}

#[test]
fn per_side_border_inherit_and_negative_sizes() {
    let (doc, t) = styled("<div><p>x</p></div>", "div { border-left: 7px solid rgb(0, 0, 255); border-top: 2em hidden } p { border-left: inherit; border-top-width: inherit; border-top-style: solid; font-size: 8px }");
    let p = style_of(&doc, &t, "p");
    assert_eq!(p.border_width.left, 7.0);
    assert_eq!(p.border_style.left, BorderStyle::Solid);
    assert_eq!(p.border_color.left, rabbithole_gfx::Color::rgb(0, 0, 255));
    assert_eq!(style_of(&doc, &t, "div").border_width.top, 0.0);
    assert_eq!(p.border_width.top, 32.0);

    let s = one("max-height: 10px; max-height: -1px; height: 5px; height: -5%; min-width: -2px");
    assert_eq!(s.max_height, Length::Px(10.0));
    assert_eq!(s.height, Length::Px(5.0));
    assert_eq!(s.min_width, Length::Auto);
}

#[test]
fn first_letter_style_is_computed() {
    let (doc, t) = styled("<p>Text</p>", "p::first-letter { font-size: 30px; float: left }");
    let n = doc.find_element("p").unwrap();
    let fl = t.pseudo(n, PseudoElement::FirstLetter).expect("::first-letter style");
    assert_eq!(fl.font_size, 30.0);
    assert_eq!(fl.float, Float::Left);
}

#[test]
fn monospace_alone_has_a_13px_medium() {
    let (doc, t) = styled(
        "<div><pre>a</pre><code>b</code><p>c</p><span>d</span></div><section><pre>e</pre></section>",
        "div { font-family: monospace } p { font-family: monospace, monospace } span { font-family: serif } section { font-size: 12px } code { font-size: 2em }",
    );
    assert_eq!(style_of(&doc, &t, "div").font_size, 13.0);
    assert_eq!(style_of(&doc, &t, "pre").font_size, 13.0);
    // A relative size follows the parent's used size.
    assert_eq!(style_of(&doc, &t, "code").font_size, 26.0);
    // Not the generic alone: the ordinary medium.
    assert_eq!(style_of(&doc, &t, "p").font_size, 16.0);
    assert_eq!(style_of(&doc, &t, "span").font_size, 16.0);
    // An explicit size is kept whatever the family.
    let n = doc.find_element("section").unwrap();
    let pre = doc.children(n).find(|&c| doc.is_element(c, "pre")).unwrap();
    assert_eq!(t.get(pre).unwrap().font_size, 12.0);
}

#[test]
fn font_kerning_none_is_inherited_and_reset_by_font() {
    let (doc, t) = styled("<div><p>a</p><span>b</span></div>", "div { font-kerning: none } span { font: 12px serif }");
    let kerning = |tag: &str| style_of(&doc, &t, tag).font_features.as_ref().and_then(|f| f.kerning);
    assert_eq!(kerning("div"), Some(false));
    assert_eq!(kerning("p"), Some(false));
    assert_eq!(kerning("span"), None);
}

#[test]
fn font_synthesis_small_caps() {
    assert!(one("").font_synthesis_small_caps);
    assert!(!one("font-synthesis-small-caps: none").font_synthesis_small_caps);
    assert!(!one("font-synthesis: weight style").font_synthesis_small_caps);
    assert!(one("font-synthesis: small-caps").font_synthesis_small_caps);
}

#[test]
fn paint_and_image_properties() {
    // Gradients: conic with a center, color hints, interpolation methods.
    let s = one("background-image: conic-gradient(from 90deg at 10px 20%, red, 30%, blue 0.5turn)");
    match &s.background_layers[0].image {
        BackgroundImage::ConicGradient { angle, position, stops, .. } => {
            assert!((angle - std::f32::consts::FRAC_PI_2).abs() < 1e-5);
            assert_eq!(*position, (Length::Px(10.0), Length::Percent(20.0)));
            assert_eq!(stops.len(), 3);
            let pct = |l: Option<Length>| match l {
                Some(Length::Percent(p)) => p,
                other => panic!("{other:?}"),
            };
            assert!(stops[1].hint && (pct(stops[1].position) - 30.0).abs() < 1e-3);
            assert!((pct(stops[2].position) - 50.0).abs() < 1e-3);
        }
        other => panic!("{other:?}"),
    }
    let s = one("background-image: linear-gradient(to right in hsl longer hue, red, blue)");
    match &s.background_layers[0].image {
        BackgroundImage::LinearGradient { direction, interp, .. } => {
            assert_eq!(*direction, GradientDirection::Corner(1, 0));
            assert_eq!(*interp, crate::ColorInterp { space: crate::InterpSpace::Hsl, hue: crate::HueMethod::Longer });
        }
        other => panic!("{other:?}"),
    }
    // A hint must sit between two color stops.
    let s = one("background-image: linear-gradient(red, 10%)");
    assert!(s.background_layers.is_empty() || matches!(s.background_layers[0].image, BackgroundImage::None));
    // Edge offsets in positions.
    let s = one("background-position: right 10px bottom 5%");
    assert_eq!(s.background_layers[0].position, (Length::Calc(-10.0, 100.0), Length::Percent(95.0)));
    // Border images.
    let s = one("border-image: linear-gradient(red, blue) 10% 20 fill / 2 auto 3px / 1px round space");
    let bi = s.border_image.as_deref().expect("border image");
    assert!(matches!(bi.source, BackgroundImage::LinearGradient { .. }));
    assert_eq!(bi.slice, [Length::Percent(10.0), Length::Px(20.0), Length::Percent(10.0), Length::Px(20.0)]);
    assert!(bi.fill);
    assert_eq!(bi.width, [BorderImageWidth::Number(2.0), BorderImageWidth::Auto, BorderImageWidth::Length(Length::Px(3.0)), BorderImageWidth::Auto]);
    assert_eq!(bi.outset, [BorderImageWidth::Length(Length::Px(1.0)); 4]);
    assert_eq!(bi.repeat, (BorderImageRepeat::Round, BorderImageRepeat::Space));
    assert!(one("border-image: url(a.png) -1").border_image.is_none(), "negative slices are invalid");
    // Mask borders: the border-image grammar with their own initial values
    // and a mode.
    let s = one("mask-border: url(m.png) 30 / 2 luminance");
    let mb = s.mask_border.as_deref().expect("mask border");
    assert!(mb.luminance);
    assert_eq!(mb.image.slice, [Length::Px(30.0); 4]);
    assert_eq!(mb.image.width, [BorderImageWidth::Number(2.0); 4]);
    assert_eq!(mb.image.outset, [BorderImageWidth::Number(0.0); 4]);
    let s = one("mask-border-width: 10px auto; mask-border-outset: 1 2px");
    let mb = s.mask_border.as_deref().expect("mask border");
    assert_eq!(mb.image.width, [BorderImageWidth::Length(Length::Px(10.0)), BorderImageWidth::Auto, BorderImageWidth::Length(Length::Px(10.0)), BorderImageWidth::Auto]);
    assert_eq!(mb.image.slice, [Length::Px(0.0); 4]);
    assert!(one("mask-border-mode: alpha").mask_border.is_none(), "initial values");
    assert!(one("mask-border-width: 10px; mask: none").mask_border.is_none(), "the mask shorthand resets it");
    // overflow-clip-margin and image-orientation.
    let s = one("overflow-clip-margin: content-box 5px; image-orientation: none");
    assert_eq!(s.overflow_clip_margin, (BoxArea::ContentBox, 5.0));
    assert!(s.image_orientation_none);
    assert_eq!(one("overflow-clip-margin: -10px").overflow_clip_margin, (BoxArea::PaddingBox, -10.0));
}

#[test]
fn line_clamp_shorthand() {
    let s = one("line-clamp: 3 \" (more)\"");
    assert_eq!((s.line_clamp, s.line_clamp_auto, s.block_ellipsis.as_deref()), (Some(3), false, Some(" (more)")));
    let s = one("line-clamp: auto; max-height: 4lh; font: 16px/32px serif");
    assert_eq!((s.line_clamp, s.line_clamp_auto), (Some(u32::MAX), true));
    assert_eq!(s.max_height, Length::Px(128.0));
    let s = one("line-clamp: 2 no-ellipsis");
    assert_eq!((s.line_clamp, s.block_ellipsis.as_deref()), (Some(2), None));
    let s = one("line-clamp: 4 auto");
    assert_eq!((s.line_clamp, s.line_clamp_auto, s.block_ellipsis.as_deref()), (Some(4), false, Some("\u{2026}")));
    let s = one("line-clamp: 2 \"\"");
    assert_eq!((s.line_clamp, s.block_ellipsis.as_deref()), (Some(2), None));
    assert_eq!(one("line-clamp: 0").line_clamp, None);
}

#[test]
fn font_feature_properties() {
    let s = one("font-feature-settings: \"liga\" off, \"ss01\"; font-variant-numeric: tabular-nums slashed-zero; font-kerning: none");
    let f = s.font_features.as_deref().expect("features").resolved();
    assert_eq!(f, vec![(*b"kern", 0), (*b"tnum", 1), (*b"zero", 1), (*b"liga", 0), (*b"ss01", 1)]);
    // Contradictory keywords are invalid.
    assert!(one("font-variant-numeric: lining-nums oldstyle-nums").font_features.is_none());
    // Named alternates resolve through @font-feature-values of the family.
    let (doc, t) = styled(
        "<div>x</div>",
        "@font-feature-values Fancy { @styleset { curly: 2 4; } @swash { flowing: 1; } } div { font-family: Fancy, serif; font-variant-alternates: styleset(curly) swash(flowing) }",
    );
    let f = style_of(&doc, &t, "div").font_features.as_deref().expect("features").resolved();
    assert_eq!(f, vec![(*b"ss02", 1), (*b"ss04", 1), (*b"swsh", 1), (*b"cswh", 1)]);
    let s = one("font-size: 20px; font-size-adjust: ex-height 0.6; width: 1em");
    assert_eq!(s.font_size_adjust, Some((FontSizeAdjust::ExHeight, Some(0.6))));
    // `em` keeps the computed size.
    assert_eq!(s.width, Length::Px(20.0));
}

#[test]
fn object_view_box_and_background_clip_values() {
    assert_eq!(one("object-view-box: inset(10% 20px)").object_view_box, Some([Length::Percent(10.0), Length::Px(20.0), Length::Percent(10.0), Length::Px(20.0)]));
    // xywh(x y w h) → insets from each edge.
    assert_eq!(one("object-view-box: xywh(10px 20px 30% 40%)").object_view_box, Some([Length::Px(20.0), Length::Calc(-10.0, 70.0), Length::Calc(-20.0, 60.0), Length::Px(10.0)]));
    assert_eq!(one("object-view-box: rect(1px 50% 60% 2px)").object_view_box, Some([Length::Px(1.0), Length::Percent(50.0), Length::Percent(40.0), Length::Px(2.0)]));
    assert_eq!(one("object-view-box: xywh(0 0 -1px 5px)").object_view_box, None);
    let s = one("background: red linear-gradient(red, blue) border-area; background-attachment: local");
    let l = &s.background_layers[0];
    assert!(l.clip_border_area && !l.clip_text && l.local);
    // Also without an image: the color shows only through the text.
    let s = one("background: red text");
    assert!(s.background_layers.len() == 1 && s.background_layers[0].clip_text && !s.background_color.is_transparent());
    assert!(one("background: red").background_layers.is_empty());
    let s = one("-webkit-background-clip: text; -webkit-text-fill-color: transparent");
    assert!(s.background_layers[0].clip_text);
    assert_eq!(s.text_fill_color, Some(rabbithole_gfx::Color::TRANSPARENT));
}

#[test]
fn transforms_3d_functions_and_properties() {
    let s = one("transform: translate3d(1px, 2px, 3px) rotateX(90deg) perspective(100px) matrix3d(1,0,0,0, 0,1,0,0, 0,0,1,0, 5,6,7,1)");
    assert_eq!(s.transform[0], TransformOp::Translate3d(Length::Px(1.0), Length::Px(2.0), 3.0));
    assert!(matches!(s.transform[1], TransformOp::Rotate3d(x, y, z, a) if x == 1.0 && y == 0.0 && z == 0.0 && (a - std::f32::consts::FRAC_PI_2).abs() < 1e-6));
    assert_eq!(s.transform[2], TransformOp::Perspective(Some(100.0)));
    assert!(matches!(&s.transform[3], TransformOp::Matrix3d(m) if m[12] == 5.0 && m[14] == 7.0));
    assert!(!s.transform.iter().all(TransformOp::is_2d));
    // translateZ() takes no percentage; perspective() no negative length.
    assert!(one("transform: translateZ(10%)").transform.is_empty());
    assert!(one("transform: perspective(-1px)").transform.is_empty());
    // Individual properties come first, in translate / rotate / scale order.
    let s = one("translate: 10px 20px 30px; rotate: y 90deg; scale: 2 3; transform: translateX(5px)");
    let t = s.transform3d.as_deref().unwrap();
    assert_eq!(t.translate, Some(TransformOp::Translate3d(Length::Px(10.0), Length::Px(20.0), 30.0)));
    assert!(matches!(t.rotate, Some(TransformOp::Rotate3d(x, y, z, _)) if x == 0.0 && y == 1.0 && z == 0.0));
    assert_eq!(t.scale, Some(TransformOp::Scale3d(2.0, 3.0, 1.0)));
    assert!(s.has_transform());
    let ops = s.transform_ops();
    assert_eq!(ops.len(), 4);
    assert!(matches!(ops[3], TransformOp::Translate(..)));
    assert!(one("rotate: 1 2 3 45deg").transform3d.is_some());
    assert!(one("rotate: 45deg x y").transform3d.is_none());
    assert!(one("scale: none").transform3d.is_none());
    // A transform-origin z length.
    let s = one("transform-origin: left top 12px");
    assert_eq!(s.transform3d.as_ref().map(|t| t.origin_z), Some(12.0));
}

#[test]
fn perspective_and_preserve_3d() {
    let s = one("perspective: 500px; perspective-origin: 10px bottom");
    assert_eq!(s.perspective(), Some(500.0));
    assert_eq!(s.transform3d.as_ref().unwrap().perspective_origin, (Length::Px(10.0), Length::Percent(100.0)));
    assert!(s.is_stacking_context());
    let s = one("transform-style: preserve-3d; backface-visibility: hidden");
    assert!(s.preserve_3d() && s.preserves_3d() && s.backface_hidden());
    assert!(s.is_stacking_context());
    // Grouping properties force a flat used value.
    assert!(!one("transform-style: preserve-3d; opacity: 0.5").preserves_3d());
    assert!(!one("transform-style: preserve-3d; overflow: hidden").preserves_3d());
    assert!(!one("transform-style: preserve-3d; isolation: isolate").preserves_3d());
    assert!(!one("perspective: none").is_stacking_context());
}

#[test]
fn supports_prefixed_writing_mode_accepts_horizontal_bt() {
    use crate::cascade::supports_declaration as check;
    let v = |name: &str, value: &str| check(name, &rabbithole_css::Tokenizer::tokenize(value));
    assert_eq!(v("-webkit-writing-mode", "horizontal-bt"), Some(true));
    assert_eq!(v("writing-mode", "horizontal-bt"), Some(false));
}

#[test]
fn supports_declaration_validation() {
    use crate::cascade::supports_declaration as check;
    let v = |name: &str, value: &str| check(name, &rabbithole_css::Tokenizer::tokenize(value));
    // Properties the engine implements are never reported unsupported.
    for (n, val) in [
        ("display", "grid"), ("display", "inline"), ("display", "flex"), ("margin", "0"), ("padding", "0"), ("color", "red"), ("color", "black"),
        ("background", "none"), ("background", "green"), ("background-image", "linear-gradient(red, blue)"), ("border", "1px solid red"),
        ("border-radius", "4px"), ("box-shadow", "none"), ("transform", "rotate(1deg)"), ("transition", "opacity 1s"), ("animation-name", "x"),
        ("animation", "x 1s"), ("opacity", "1"), ("gap", "1rem"), ("grid-template-columns", "1fr 1fr"), ("position", "sticky"),
        ("position", "static"), ("aspect-ratio", "16 / 9"), ("inset", "0"), ("object-fit", "cover"), ("filter", "blur(2px)"),
        ("backdrop-filter", "blur(2px)"), ("-webkit-backdrop-filter", "blur(2px)"), ("mask-image", "none"), ("-webkit-mask-image", "none"),
        ("clip-path", "inset(0)"), ("text-decoration", "underline"), ("text-overflow", "ellipsis"), ("font", "12px serif"),
        ("font-size", "12px"), ("font-family", "serif"), ("font-weight", "bold"), ("font-weight", "400"), ("line-height", "1.5"),
        ("font-variant-numeric", "tabular-nums"), ("font-feature-settings", "'liga' 0"), ("writing-mode", "vertical-rl"),
        ("contain", "paint"), ("content-visibility", "auto"), ("container-type", "inline-size"), ("will-change", "transform"),
        ("touch-action", "none"), ("user-select", "none"), ("-webkit-user-select", "none"), ("appearance", "none"),
        ("scroll-behavior", "smooth"), ("overscroll-behavior", "contain"), ("accent-color", "red"), ("color-scheme", "dark"),
        ("box-decoration-break", "clone"), ("-webkit-box-decoration-break", "slice"), ("isolation", "isolate"), ("mix-blend-mode", "multiply"), ("hyphens", "auto"), ("word-break", "break-all"),
        ("overflow-wrap", "anywhere"), ("text-wrap", "balance"), ("tab-size", "4"), ("caret-color", "red"), ("cursor", "pointer"),
        ("outline", "none"), ("outline-offset", "2px"), ("list-style", "none"), ("counter-reset", "x"), ("content", "'x'"),
        ("quotes", "none"), ("vertical-align", "middle"), ("z-index", "auto"), ("overflow", "clip"), ("visibility", "visible"),
        ("float", "none"), ("clear", "none"), ("width", "auto"), ("width", "fit-content"), ("height", "100dvh"), ("max-width", "none"),
        ("margin-inline", "auto"), ("padding-block", "1em"), ("inset-inline-start", "0"), ("place-items", "center"), ("order", "1"),
        ("flex", "1"), ("flex-basis", "auto"), ("align-self", "end"), ("justify-self", "start"), ("columns", "2"), ("column-gap", "1em"),
        ("table-layout", "fixed"), ("border-collapse", "collapse"), ("text-align", "start"), ("text-indent", "1em"),
        ("letter-spacing", "normal"), ("word-spacing", "1px"), ("white-space", "nowrap"), ("text-transform", "none"),
        ("text-shadow", "1px 1px red"), ("box-sizing", "content-box"), ("resize", "both"), ("pointer-events", "none"),
        ("scrollbar-width", "thin"), ("scrollbar-gutter", "stable"), ("translate", "1px"), ("rotate", "1deg"), ("scale", "2"),
        ("perspective", "100px"), ("transform-origin", "0 0"), ("background-clip", "text"), ("-webkit-background-clip", "text"),
        ("-webkit-line-clamp", "2"), ("line-clamp", "2"), ("-webkit-box-orient", "vertical"), ("text-underline-offset", "2px"),
        ("shape-outside", "none"), ("image-rendering", "pixelated"), ("unicode-bidi", "isolate"), ("direction", "rtl"),
    ] {
        assert_ne!(v(n, val), Some(false), "{n}: {val}");
    }
    assert_eq!(v("yadayada", "x"), Some(false));
    assert_eq!(v("foo", "baz"), Some(false));
    assert_eq!(v("color", "rainbow"), Some(false));
    assert_eq!(v("margin", "0 or padding: 0"), Some(false));
    assert_eq!(v("--foo", "whatever"), Some(true));
}

#[test]
fn view_transition_properties_parse_and_serialize() {
    use crate::props::keyword_props::computed;
    let get = |css: &str, name: &str| computed(&one(css), name).unwrap();
    assert_eq!(get("view-transition-name: foo", "view-transition-name"), "foo");
    assert_eq!(get("view-transition-name: maTch-element", "view-transition-name"), "match-element");
    assert_eq!(get("view-transition-name: default", "view-transition-name"), "none");
    assert_eq!(get("view-transition-name: foo foo", "view-transition-name"), "none");
    assert_eq!(get("view-transition-class: foo bar", "view-transition-class"), "foo bar");
    assert_eq!(get("view-transition-class: foo none", "view-transition-class"), "none");
    assert_eq!(get("view-transition-group: nearest", "view-transition-group"), "nearest");
    assert_eq!(get("view-transition-group: abc", "view-transition-group"), "abc");
    assert_eq!(get("view-transition-group: foo 12px", "view-transition-group"), "normal");
    assert_eq!(get("", "view-transition-group"), "normal");
    let ok = |n: &str, v: &str| crate::cascade::supports_declaration(n, &rabbithole_css::Tokenizer::tokenize(v));
    assert_eq!(ok("view-transition-name", "foo"), Some(true));
    assert_eq!(ok("view-transition-name", "default"), Some(false));
    assert_eq!(ok("view-transition-name", "none none"), Some(false));
    assert_eq!(ok("view-transition-class", "foo none"), Some(false));
    assert_eq!(ok("view-transition-class", "foo 12px"), Some(false));
    assert_eq!(ok("view-transition-group", "#fff"), Some(false));
    assert_eq!(ok("view-transition-group", "contain"), Some(true));
}

#[test]
fn gradients_of_css4_colors_default_to_oklab() {
    let interp = |css: &str| match &one(css).background_layers[0].image {
        BackgroundImage::LinearGradient { interp, stops, .. } => (*interp, stops.iter().any(|s| s.wide.is_some())),
        other => panic!("{other:?}"),
    };
    assert_eq!(interp("background-image: linear-gradient(red, blue)"), (crate::ColorInterp::default(), false));
    let oklab = crate::ColorInterp { space: crate::InterpSpace::Oklab, hue: crate::HueMethod::Shorter };
    assert_eq!(interp("background-image: linear-gradient(red, oklch(50% 0.1 30))"), (oklab, true));
    assert_eq!(interp("background-image: linear-gradient(in srgb, red, color(srgb 0 0 1))").0, crate::ColorInterp::default());
}

#[test]
fn nested_layers_rank_below_the_rules_of_their_parent() {
    let green = rabbithole_gfx::Color::rgb(0, 128, 0);
    let bg = |css: &str| {
        let (doc, t) = styled("<p>x</p>", css);
        style_of(&doc, &t, "p").background_color
    };
    // The outer layer's own rules beat a later nested layer.
    assert_eq!(bg("@layer { p { background-color: green } @layer { p { background-color: red } } }"), green);
    assert_eq!(bg("@layer { @layer { p { background-color: red } } p { background-color: green } }"), green);
    // An earlier-declared layer loses to a later one, whatever the nesting.
    assert_eq!(bg("@layer a.b { p { background-color: red } } @layer a { p { background-color: green } }"), green);
    assert_eq!(bg("@layer a { p { background-color: red } } @layer b.c { p { background-color: green } }"), green);
    // Invalid layer names drop the rule.
    assert_eq!(bg("@layer 123 { p { background-color: red } } p { background-color: green }"), green);
}

#[test]
fn registered_properties_follow_layer_precedence() {
    let (doc, t) = styled("<p>x</p>", "@property --x { syntax: '<color>'; inherits: false; initial-value: green } @layer a { @property --x { syntax: '<color>'; inherits: false; initial-value: red } } p { background-color: var(--x) }");
    assert_eq!(style_of(&doc, &t, "p").background_color, rabbithole_gfx::Color::rgb(0, 128, 0));
}

#[test]
fn declarations_after_all_hold_and_those_before_it_do_not() {
    let html = "<body><h1 dir=rtl>x</h1><code>x</code>";
    let of = |css: &str, tag: &str| {
        let (doc, t) = styled(html, css);
        style_of(&doc, &t, tag).clone()
    };
    let h1 = of("h1 { all: unset; font-size: 30px; width: 2em; writing-mode: vertical-rl }", "h1");
    assert_eq!((h1.font_size, h1.width), (30.0, Length::Px(60.0)));
    assert_eq!(h1.writing_mode, of("h1 { writing-mode: vertical-rl }", "h1").writing_mode);
    assert_eq!(h1.direction, crate::Direction::Rtl);
    let h1 = of("body { font-size: 20px } h1 { font-size: 30px; writing-mode: vertical-rl; all: unset; width: 2em }", "h1");
    assert_eq!((h1.font_size, h1.width), (20.0, Length::Px(40.0)));
    assert!(!h1.writing_mode.is_vertical());
    assert_eq!(of("body { font-size: 20px } h1 { all: initial }", "h1").font_size, 16.0);
    // A monospace family that `all` took away does not scale the size.
    assert_eq!(of("code { all: unset }", "code").font_size, 16.0);
    assert_eq!(of("code { all: unset; font-family: monospace }", "code").font_size, 13.0);
}

#[test]
fn revert_and_revert_layer_roll_back_the_cascade() {
    let green = rabbithole_gfx::Color::rgb(0, 128, 0);
    let bg = |css: &str, html: &str| {
        let (doc, t) = styled(html, css);
        style_of(&doc, &t, "p").background_color
    };
    let p = "<p>x</p>";
    assert_eq!(bg("@layer a { p { background-color: green } } @layer b { p { background-color: red; background-color: revert-layer } }", p), green);
    // !important revert-layer rolls back to earlier layers only.
    assert_eq!(
        bg("@layer a { p { background-color: green } } @layer b { p { background-color: red !important; background-color: revert-layer !important } } @layer c { p { background-color: red !important } }", p),
        green
    );
    // The style attribute is a layer above the style sheets.
    assert_eq!(bg("p { background-color: green }", "<p style='background-color: revert-layer'>x</p>"), green);
    assert_eq!(bg("@layer a { p { background-color: green } } @layer b { p { background-color: red; width: 1px } p { all: revert-layer } }", p), green);
    // revert rolls back to the user-agent origin.
    let (doc, t) = styled("<div>x</div>", "div { display: inline; display: revert }");
    assert_eq!(style_of(&doc, &t, "div").display, Display::Block);
}

#[test]
fn revert_rule_rolls_back_only_the_current_nested_declaration_run() {
    let (doc, tree) = styled(
        "<p></p>",
        ":root { p { color: green; margin-left: 7px; .unused {} color: red; color: revert-rule; margin-left: 8px; margin-left: revert-rule; } }",
    );
    let p = style_of(&doc, &tree, "p");
    assert_eq!(p.color, rabbithole_gfx::Color::rgb(0, 128, 0));
    assert_eq!(p.margin.left, Length::Px(7.0));
}

#[test]
fn scoped_nesting_keeps_root_specificity_and_bounds() {
    let html = "<div class=scope id=root><p class=target id=inside></p><div class=limit><p class=target id=limited></p></div></div><p class=target id=outside></p>";
    let css = "\
        .scope { div:where(&) { width: 7px; } @scope (&) { width: 9px; } }\
        @scope (.scope) to (.limit) { .target { margin-left: 4px; } }";
    let (doc, tree) = styled(html, css);
    let get = |id| tree.get(doc.element_by_id(id).unwrap()).unwrap();
    assert_eq!(get("root").width, Length::Px(7.0));
    assert_eq!(get("inside").margin.left, Length::Px(4.0));
    assert_eq!(get("limited").margin.left, Length::Px(0.0));
    assert_eq!(get("outside").margin.left, Length::Px(0.0));
}

#[test]
fn container_queries_and_units() {
    let css = ".c { container: card / inline-size; --theme: dark } \
               @container card (min-width: 300px) { p { width: 10cqw } } \
               @container (width < 300px) { p { height: 7px } } \
               @container style(--theme: dark) { p { color: green } } \
               @container style(--theme: light) { p { color: red } }";
    let doc = rabbithole_html::parse("<div class=c><p>x</p></div>");
    let sheets = vec![parse_stylesheet(css)];
    let div = doc.find_element("div").unwrap();
    // Before layout measured the container, size queries are unknown.
    let t = style_tree(&doc, &sheets, &env());
    let p = style_of(&doc, &t, "p");
    assert_eq!(p.color, rabbithole_gfx::Color::rgb(0, 128, 0));
    assert!(style_of(&doc, &t, "div").container_inline);
    assert_eq!(p.width, Length::Auto);
    let mut state = MatchState::default();
    let info = rabbithole_css::container::ContainerInfo { width: 400.0, height: 50.0, names: vec!["card".into()], font_size: 16.0, ..Default::default() };
    state.containers = std::sync::Arc::new([(div, info)].into_iter().collect());
    let resolve = |_: &str, raw: &str| Some(raw.to_string());
    let opts = StyleOptions { state: &state, resolve_url: &resolve, document_base: "" };
    let t = style_tree_with(&doc, &sheets, &env(), &opts);
    let p = style_of(&doc, &t, "p");
    assert_eq!(p.width, Length::Px(40.0));
    assert_eq!(p.height, Length::Auto);
}

#[test]
fn part_functions_use_the_rule_scope_and_the_targets_container() {
    let mut doc = rabbithole_html::parse("<div id=host></div>");
    let host = doc.element_by_id("host").unwrap();
    let shadow = doc.attach_shadow(host);
    let container = doc.create_element("div", vec![]);
    let part = doc.create_element("div", vec![("part".into(), "target".into())]);
    doc.append_child(shadow, container);
    doc.append_child(container, part);

    let document_sheet = parse_stylesheet(
        "@function --value() { result: 17px }\
         @function --outer() {\
           --inner: --value();\
           result: 8px;\
           @container card (width = 5px) { result: var(--inner) }\
         }\
         #host::part(target) { --result: --outer(); width: var(--result) }",
    );
    let mut shadow_sheet = parse_stylesheet(
        "@function --value() { result: 30px }\
         @function --outer() { result: --value() }\
         [part] { height: --outer() }",
    );
    shadow_sheet.shadow_scopes.push(shadow);
    let mut state = MatchState::default();
    state.containers = std::sync::Arc::new([(container, rabbithole_css::container::ContainerInfo {
        width: 5.0,
        names: vec!["card".into()],
        ..Default::default()
    })].into_iter().collect());
    let resolve = |_: &str, raw: &str| Some(raw.to_string());
    let opts = StyleOptions { state: &state, resolve_url: &resolve, document_base: "" };
    let tree = style_tree_with(&doc, &[document_sheet, shadow_sheet], &env(), &opts);
    let style = tree.get(part).unwrap();
    assert_eq!(style.width, Length::Px(17.0));
    assert_eq!(style.height, Length::Px(30.0));
}

#[test]
fn typed_custom_functions_resolve_argument_values_and_defaults() {
    let (doc, tree) = styled(
        "<div></div>",
        "@function --add(--x <length>, --by <length>: 2px) returns <length> {\
            result: calc(var(--x) + var(--by));\
         }\
         @function --use(--x <length>: 8px, --y: var(--x)) { --x: 11px; result: var(--y); }\
         @function --numeric(--x <number>: 9) returns <length> { result: calc(var(--x) * 1px); }\
         @function --inherited() { --outer: 99px; result: inherit(--outer); }\
         div { --outer: 51px; width: --add(--add(30px), red); height: --use(); margin-left: --numeric(calc(3px * 2)); margin-right: --inherited(); }",
    );
    let div = style_of(&doc, &tree, "div");
    assert_eq!(div.width, Length::Px(34.0));
    assert_eq!(div.height, Length::Px(8.0));
    assert_eq!(div.margin.left, Length::Px(9.0));
    assert_eq!(div.margin.right, Length::Px(51.0));
}

#[test]
fn custom_function_conditions_use_local_bindings_and_ignore_cyclic_values() {
    let (doc, tree) = styled(
        "<div></div>",
        "@function --value(--x: 5px) {\
           --cycle: var(--cycle, 1px);\
           result: if(style(--x: 5px): var(--cycle, 7px); else: 0px);\
         }\
         div { width: --value(); }",
    );
    assert_eq!(style_of(&doc, &tree, "div").width, Length::Px(7.0));
}

#[test]
fn custom_function_cycles_check_unread_bindings_and_preserve_outer_fallbacks() {
    let (doc, tree) = styled(
        "<div></div>",
        "@function --local() { --unused: --local(); result: 100px; }\
         @function --default(--x, --y: --default(1px)) { result: 100px; }\
         @function --outer() { --a: --inner(); result: var(--a, 11px); }\
         @function --inner() { result: var(--a); }\
         div { --local: --local(); --default: --default(1px);\
            width: var(--local, 7px); height: var(--default, 9px); margin-left: --outer(); }",
    );
    let div = style_of(&doc, &tree, "div");
    assert_eq!(div.width, Length::Px(7.0));
    assert_eq!(div.height, Length::Px(9.0));
    assert_eq!(div.margin.left, Length::Px(11.0));
}

#[test]
fn custom_function_results_apply_rollback_in_the_calling_cascade() {
    let (doc, tree) = styled(
        "<section><div></div></section>",
        "@function --layer() { result: revert-layer; }\
         @function --rule() { result: revert-rule; }\
         @function --origin() { result: revert; }\
         @layer one { div { --width: 10px; } }\
         @layer two { div { --width: 30px; } div { --width: --layer(); } }\
         section { --margin: 9px; }\
         div { --height: 11px; --margin: 30px; }\
         div { --height: 31px; --height: --rule(); --margin: --origin();\
           width: var(--width); height: var(--height); margin-left: var(--margin); }",
    );
    let div = style_of(&doc, &tree, "div");
    assert_eq!(div.width, Length::Px(10.0));
    assert_eq!(div.height, Length::Px(11.0));
    assert_eq!(div.margin.left, Length::Px(9.0));
}

#[test]
fn custom_function_typed_attributes_use_local_bindings() {
    let (doc, tree) = styled(
        "<div data-value='var(--width)' data-call='--indirect()'></div>",
        "@function --width() returns <length> { --width: calc(10px + 2px); result: attr(data-value type(<length>)); }\
         @function --indirect() { result: attr(data-call type(*)); }\
         div { --width: 99px; --cycle: --indirect(); width: --width(); height: var(--cycle, 9px); }",
    );
    let div = style_of(&doc, &tree, "div");
    assert_eq!(div.width, Length::Px(12.0));
    assert_eq!(div.height, Length::Px(9.0));
}

#[test]
fn custom_function_style_queries_use_parent_or_fresh_pseudo_origin() {
    let (doc, tree) = styled(
        "<main><div id=target></div></main>",
        "@function --width() {\
           result: 1px;\
           @container (style(--flag: parent)) { result: 2px; }\
           @container (style(--flag: origin)) { result: 3px; }\
           @container (style(--flag: pseudo)) { result: 4px; }\
         }\
         main { --flag: parent; }\
         #target { --flag: origin; width: --width(); }\
         #target::before { content: 'test'; --flag: pseudo; width: --width(); }",
    );
    let target = doc.element_by_id("target").unwrap();
    assert_eq!(tree.get(target).unwrap().width, Length::Px(2.0));
    assert_eq!(tree.pseudo(target, PseudoElement::Before).unwrap().width, Length::Px(3.0));
}

#[test]
fn custom_function_conditions_compare_typed_bindings_in_the_winning_frame() {
    let (doc, tree) = styled(
        "<div></div>",
        "@function --outer(--color <color>) { result: --query(); }\
         @function --query() { result: if(style(--color: red): 11px; else: 0px); }\
         @function --raw(--color) { result: if(style(--color: red): 0px; style(--color: #f00): 12px; else: 1px); }\
         div { width: --outer(#f00); height: --raw(#f00); }",
    );
    let div = style_of(&doc, &tree, "div");
    assert_eq!(div.width, Length::Px(11.0));
    assert_eq!(div.height, Length::Px(12.0));
}

#[test]
fn unknown_custom_function_is_invalid_at_computed_value_time() {
    assert_eq!(one("width: 20px; width: --missing()").width, Length::Auto);
}

#[test]
fn typed_attr_substitution() {
    let (doc, t) = styled(
        "<div data-c=green data-w=40 data-l='3px'><p data-c=nonsense>x</p><span>y</span></div>",
        "div { background-color: attr(data-c type(<color>)); width: attr(data-w px); height: attr(data-l type(<length>)); --s: attr(data-c) } \
         p { background-color: attr(data-c type(<color>), blue) } \
         span { content: attr(data-missing, 'fb') }",
    );
    let d = style_of(&doc, &t, "div");
    assert_eq!(d.background_color, rabbithole_gfx::Color::rgb(0, 128, 0));
    assert_eq!(d.width, Length::Px(40.0));
    assert_eq!(d.height, Length::Px(3.0));
    assert_eq!(style_of(&doc, &t, "p").background_color, rabbithole_gfx::Color::rgb(0, 0, 255));
}

#[test]
fn attr_takes_var_in_its_descriptor_and_a_braced_fallback() {
    // CSS Values 5 §7.7: var() substitutes in the name and type; a braced
    // fallback may hold bare commas.
    let (doc, t) = styled(
        "<div data-foo=10 style='--x: data-foo type(<number>); --bad: data-foo type(<number>), 10'><p>x</p><span>y</span><i>z</i></div>",
        "div { width: calc(attr(var(--x)) * 1px) } p { height: attr(var(--bad), 9px) } \
         span { background-color: attr(data-missing type(<color>), {rgb(1, 2, 3)}) } \
         i { font-family: attr(data-missing, {Arial, sans-serif}) }",
    );
    assert_eq!(style_of(&doc, &t, "div").width, Length::Px(10.0));
    assert_eq!(style_of(&doc, &t, "span").background_color, rabbithole_gfx::Color::rgb(1, 2, 3));
    assert_eq!(style_of(&doc, &t, "i").font_family_list, vec!["Arial".to_string()]);
    // A substituted descriptor with a top-level comma is invalid.
    assert_eq!(style_of(&doc, &t, "p").height, Length::Auto);
}

#[test]
fn attr_type_keywords_calculations_and_unknown_units() {
    let (doc, t) = styled(
        "<div><a data-w=lighter>x</a><b data-n='calc(3 + 3)'>y</b><i data-u=10>z</i></div>",
        "div a { font-weight: attr(data-w type(<number> | lighter | bold), bold) } \
         div b { z-index: attr(data-n type(<number>), 7); position: relative } \
         div i { width: attr(data-u xx, 3px) }",
    );
    // A keyword alternative of type() matches an identifier of the attribute.
    assert_eq!(style_of(&doc, &t, "a").font_weight, 100);
    // A calculation is a <number>.
    assert_eq!(style_of(&doc, &t, "b").z_index, Some(6));
    // An unknown unit is invalid at computed-value time: the fallback applies.
    assert_eq!(style_of(&doc, &t, "i").width, Length::Px(3.0));
}

#[test]
fn stepped_and_trigonometric_math_functions() {
    assert_eq!(one("width: round(12.4px, 5px)").width, Length::Px(10.0));
    assert_eq!(one("width: round(up, 12.4px, 5px)").width, Length::Px(15.0));
    assert_eq!(one("width: calc(mod(17px, 5px) * 2)").width, Length::Px(4.0));
    assert_eq!(one("margin-left: rem(-7px, 3px)").margin.left, Length::Px(-1.0));
    assert_eq!(one("margin-left: calc(100px * sign(-3px) + abs(-20px))").margin.left, Length::Px(-80.0));
    assert_eq!(one("width: calc(sin(30deg) * 100px)").width, Length::Px(50.0));
    assert_eq!(one("width: calc(pow(2, 3) * 1px + sqrt(16) * 1px)").width, Length::Px(12.0));
    assert_eq!(one("width: hypot(3px, 4px)").width, Length::Px(5.0));
    assert!(matches!(one("opacity: round(0.26, 0.1)").opacity, o if (o - 0.3).abs() < 1e-6));
}

#[test]
fn inherited_currentcolor_values_use_the_childs_color() {
    let (doc, t) = styled(
        "<div id=o><section><p>x</p></section></div>",
        "div { color: red; background-color: lch(from currentColor l c h) } section { background-color: inherit } p { color: rgb(0, 128, 0); background-color: inherit }",
    );
    assert_eq!(style_of(&doc, &t, "section").background_color, rabbithole_gfx::Color::rgb(255, 0, 0));
    assert_eq!(style_of(&doc, &t, "p").background_color, rabbithole_gfx::Color::rgb(0, 128, 0));
    let (doc, t) = styled("<p>x</p>", "p { color: rgb(255, 0, 0); background-color: color-mix(in srgb, currentColor, rgb(0, 0, 255)) }");
    assert_eq!(style_of(&doc, &t, "p").background_color, rabbithole_gfx::Color::rgb(128, 0, 128));
    // The same through the `background` shorthand (CSS Color t44).
    let (doc, t) = styled(
        "<div><section><p>x</p></section></div>",
        "div { color: red; background: currentColor } section { color: rgb(0, 128, 0); background: inherit } p { color: white }",
    );
    assert_eq!(style_of(&doc, &t, "section").background_color, rabbithole_gfx::Color::rgb(0, 128, 0));
    assert_eq!(style_of(&doc, &t, "p").background_color, rabbithole_gfx::Color::TRANSPARENT);
}

#[test]
fn html_headings_list_alignment_and_input_clipping_use_their_ua_defaults() {
    let (doc, tree) = styled("<article><section><h1>Title</h1></section></article><dir><ul dir=rtl><li type=sQuArE>item</li></ul></dir><input type=text>", "");
    let heading = style_of(&doc,&tree,"h1");
    assert_eq!(heading.font_size,32.0);
    assert_eq!(style_of(&doc,&tree,"li").text_align,TextAlign::Right);
    assert_eq!(style_of(&doc,&tree,"li").list_style_type,ListStyleType::Square);
    assert_eq!(style_of(&doc,&tree,"ul").margin.top,Length::Px(0.0));
    let (markers, styles) = styled("<ul type=NoNe><li>marker</li></ul>", "");
    assert_eq!(style_of(&markers,&styles,"li").list_style_type,ListStyleType::None);
    let input = style_of(&doc,&tree,"input");
    assert_eq!((input.overflow_x,input.overflow_y),(Overflow::Clip,Overflow::Clip));
}

#[test]
fn incremental_restyle_resolves_rem_against_unchanged_root_font_size() {
    // Only the span is recomputed: `rem` must still use the root's 10px,
    // not the initial 16px (a 1.8rem title flipped between 18px and 28.8px).
    let mut doc = rabbithole_html::parse("<div id=row><span id=title>x</span></div>");
    let sheets = vec![parse_stylesheet("html {font-size:10px} span {font-size:1.8rem} .active span {color:green}")];
    let row = doc.element_by_id("row").unwrap();
    let title = doc.element_by_id("title").unwrap();
    let state = MatchState::default();
    let opts = StyleOptions { state: &state, resolve_url: &|_, s| Some(s.to_string()), document_base: "" };
    let mut engine = crate::restyle::StyleEngine::new(&sheets, &env());
    let mut tree = engine.full(&doc, &sheets, &opts);
    assert_eq!(tree.get(title).unwrap().font_size, 18.0);
    doc.track_mutations(true);
    doc.set_attr(row, "class", Some("active"));
    let log = doc.take_mutations();
    engine.update(&doc, &mut tree, &log, &opts, &sheets);
    assert_eq!(tree.get(title).unwrap().color, Color::rgb(0, 128, 0));
    assert_eq!(tree.get(title).unwrap().font_size, 18.0);
    let full = style_tree_with(&doc, &sheets, &env(), &opts);
    assert_eq!(tree.get(title), full.get(title));
}

#[test]
fn box_decoration_break_parses_both_spellings() {
    assert!(one("box-decoration-break: clone").box_decoration_clone);
    assert!(one("-webkit-box-decoration-break: clone").box_decoration_clone);
    assert!(!one("box-decoration-break: slice").box_decoration_clone);
    assert!(!one("box-decoration-break: clone; box-decoration-break: bogus; box-decoration-break: slice").box_decoration_clone);
    assert!(one("box-decoration-break: clone; box-decoration-break: bogus").box_decoration_clone);
    // Not inherited.
    let (doc, tree) = styled("<div><p>x</p></div>", "div {box-decoration-break: clone}");
    assert!(style_of(&doc, &tree, "div").box_decoration_clone);
    assert!(!style_of(&doc, &tree, "p").box_decoration_clone);
}

#[test]
fn overflow_anchor_is_a_reset_property() {
    let (doc, tree) = styled("<div><p>x</p></div><section>y</section>", "div {overflow-anchor: none} section {overflow-anchor: none; overflow-anchor: bogus}");
    assert!(style_of(&doc, &tree, "div").overflow_anchor_none);
    assert!(!style_of(&doc, &tree, "p").overflow_anchor_none);
    assert!(style_of(&doc, &tree, "section").overflow_anchor_none);
    assert!(!one("overflow-anchor: auto").overflow_anchor_none);
}

#[test]
fn color_profile_colors_convert_once_loaded() {
    // sRGB with its red and green colorants swapped (the colorants of the
    // standard sRGB profile, adapted to D50) and sRGB's parametric curve.
    let mut para = b"para\0\0\0\0\0\x03\0\0".to_vec();
    for v in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045] {
        para.extend(((v * 65536.0f64).round() as i32).to_be_bytes());
    }
    let icc = crate::color_profile::tests::profile([[0.3851, 0.7169, 0.0971], [0.4361, 0.2225, 0.0139], [0.1431, 0.0606, 0.7141]], &para);
    let doc = rabbithole_html::parse("<p>x</p>");
    let css = "@color-profile --swapped { src: url(swapped-test.icc) } p { color: red; color: color(--swapped 0.6 0 0) }";
    let state = MatchState::default();
    let resolve = |_: &str, raw: &str| -> Option<String> { Some(format!("https://example.com/{raw}")) };
    let opts = StyleOptions { state: &state, resolve_url: &resolve, document_base: "https://example.com/page" };
    let t = style_tree_with(&doc, &[parse_stylesheet(css)], &env(), &opts);
    assert_eq!(t.color_profiles, vec![("--swapped".to_string(), "https://example.com/swapped-test.icc".to_string())]);
    assert_eq!(style_of(&doc, &t, "p").color, rabbithole_gfx::Color::rgb(255, 0, 0), "invalid until the profile is loaded");
    assert!(crate::color_profile::register("https://example.com/swapped-test.icc", Some(&icc)));
    let t = style_tree_with(&doc, &[parse_stylesheet(css)], &env(), &opts);
    let c = style_of(&doc, &t, "p").color;
    assert!(c.r == 0 && c.b == 0 && (152..=154).contains(&c.g), "{c:?}");
}

#[test]
fn outline_offset_inset_is_minus_the_outline_width() {
    let s = one("outline: 5px solid; outline-offset: inset");
    assert!(s.outline_offset_inset);
    assert_eq!(s.used_outline_offset(), -5.0);
    let s = one("outline: 5px solid; outline-offset: inset; outline-offset: 2px");
    assert_eq!(s.used_outline_offset(), 2.0);
}

#[test]
fn overscroll_and_scroll_behavior_are_computed() {
    let s = one("overscroll-behavior: contain none; scroll-behavior: smooth");
    assert_eq!((s.overscroll_x, s.overscroll_y, s.scroll_smooth), (Overscroll::Contain, Overscroll::None, true));
    let s = one("overscroll-behavior: none; overscroll-behavior-x: auto");
    assert_eq!((s.overscroll_x, s.overscroll_y), (Overscroll::Auto, Overscroll::None));
    let (doc, tree) = styled("<div><p>x</p></div>", "div {overscroll-behavior-y: contain; scroll-behavior: smooth}");
    assert_eq!(style_of(&doc, &tree, "p").overscroll_y, Overscroll::Auto);
    assert!(!style_of(&doc, &tree, "p").scroll_smooth);
}

#[test]
fn display_multi_keyword_is_validated_and_order_is_an_integer() {
    assert_eq!(one("display: flex inline-flex").display, Display::Block);
    assert_eq!(one("display: inline flex").display, Display::InlineFlex);
    assert_eq!(one("display: block flow-root").display, Display::FlowRoot);
    assert_eq!(one("display: inline inline").display, Display::Block);
    assert_eq!(one("order: 1.5").order, 0);
    assert_eq!(one("order: 3").order, 3);
    let s = one("visibility: collapse");
    assert!(s.visibility_collapse && s.visibility == Visibility::Hidden);
}

#[test]
fn image_set_accepts_composed_images_but_not_nested_image_sets() {
    let a = "light-dark(url(light-a.png), url(dark-a.png))";
    let b = "light-dark(url(light-b.png), url(dark-b.png))";
    let url = |name: &str| BackgroundImage::Url(name.into());
    for weight in ["25%", "0.25"] {
        let s = one(&format!("color-scheme: dark; background-image: image-set(-webkit-cross-fade({a}, {b}, {weight}) 1x)"));
        assert_eq!(*s.background_layers[0].image.used(), BackgroundImage::CrossFade(vec![
            (url("dark-a.png"), Some(75.0)), (url("dark-b.png"), Some(25.0)),
        ]));
    }
    let s = one(&format!("color-scheme: light; background-image: image-set({a} 2x)"));
    assert_eq!(*s.background_layers[0].image.used(), BackgroundImage::ScaledUrl("light-a.png".into(), 2.0));
    for option in [
        "image-set(url(a.png) 1x)",
        "unknown-image-set(url(a.png) 1x)",
        "light-dark(url(a.png), -webkit-image-set(url(b.png) 1x))",
        "-webkit-cross-fade(url(a.png), url(b.png))",
        "-webkit-cross-fade(url(a.png), url(b.png), 2px)",
        "light-dark(url(a.png), bogus)",
    ] {
        let tokens = rabbithole_css::Tokenizer::tokenize(option);
        assert!(!crate::props::background::valid_image_set_image(&tokens), "{option}");
        let s = one(&format!("background-image: image-set({option} 1x)"));
        assert!(s.background_layers.iter().all(|l| l.image == BackgroundImage::None), "{option}");
    }
}

#[test]
fn nested_images_have_a_depth_limit() {
    // Each wrapper contributes one level. The unquoted URLs are single tokens.
    let mut image = "url(a.png)".to_string();
    for _ in 0..63 {
        image = format!("light-dark({image}, url(a.png))");
    }
    let valid_option = |s: &str| crate::props::background::valid_image_set_image(&rabbithole_css::Tokenizer::tokenize(s));
    assert!(valid_option(&image));
    let image = format!("-webkit-cross-fade({image}, url(b.png), 25%)");
    let s = one(&format!("background-image: {image}"));
    assert!(matches!(s.background_layers[0].image, BackgroundImage::CrossFade(_)));
    assert!(!valid_option(&image), "the containing image-set() adds a level");
    for wrapper in [
        format!("light-dark({image}, url(b.png))"),
        format!("cross-fade({image}, url(b.png))"),
        format!("-webkit-cross-fade(url(b.png), {image}, 25%)"),
        format!("image-set({image} 1x)"),
    ] {
        let s = one(&format!("background-image: {wrapper}"));
        assert!(s.background_layers.iter().all(|l| l.image == BackgroundImage::None));
    }
}

#[test]
fn image_values_keep_resolution_fallbacks_and_cross_fades() {
    let s = one("background-image: image-set(url(a.png) 0.5x)");
    assert_eq!(*s.background_layers[0].image.used(), BackgroundImage::ScaledUrl("a.png".into(), 0.5));
    let s = one("background-image: image-set(url(a.png) 0x)");
    assert_eq!(*s.background_layers[0].image.used(), BackgroundImage::ScaledUrl("a.png".into(), 0.0));
    let s = one("background-image: image(\"a.png\", \"b.png\")");
    assert!(matches!(&s.background_layers[0].image, BackgroundImage::Fallback(l) if l.len() == 2));
    let s = one("background-image: cross-fade(50% red, url(b.png))");
    assert!(matches!(&s.background_layers[0].image, BackgroundImage::CrossFade(l) if l.len() == 2 && l[0].1 == Some(50.0) && l[1].1.is_none()));
    let s = one("width: calc(1px / 0)");
    assert_eq!(s.width, Length::Px(1e9));
}

#[test]
fn gap_decorations() {
    use crate::props::gaps;
    let s = one("row-rule: 4px dotted red, repeat(auto, 2px solid blue); column-rule-width: 1px, 3px; rule-break: none; column-rule-inset: 5px / overlap-join");
    let g = s.rare().gaps().cloned().expect("gap rules");
    assert_eq!(g.row.width, vec![GapEntry::One(4.0), GapEntry::Repeat(None, vec![2.0])]);
    assert_eq!(gaps::column_lists(&s).0, vec![GapEntry::One(1.0), GapEntry::One(3.0)]);
    assert_eq!((g.column.brk, g.row.brk), (0, 0));
    assert_eq!(g.column.inset[1], GapInset::Len(Length::Px(5.0)));
    assert_eq!(g.column.inset[3], GapInset::OverlapJoin);
    // A leading value, then the auto repeat for the remaining gaps.
    assert_eq!(gaps::value_for_gap(&g.row.width, 0, 4), Some(4.0));
    assert_eq!(gaps::value_for_gap(&g.row.width, 3, 4), Some(2.0));
    assert!(!gaps::valid("rule-width", &crate::values::components(&rabbithole_css::Tokenizer::tokenize("repeat(auto, 1px), repeat(auto, 2px)"))));
    assert!(one("rule: medium").rare().gaps().is_none(), "initial rules keep no group");
}

#[test]
fn offset_path_ray() {
    let s = one("offset-path: ray(at 10px 20px 0.25turn sides contain) padding-box");
    let r = s.motion().ray.expect("ray");
    assert_eq!((r.angle, r.size, r.contain, r.at), (90.0, 4, true, Some((Length::Px(10.0), Length::Px(20.0)))));
    assert_eq!(s.motion().path.as_deref(), Some(&ClipPath::Box(ShapeBox::Padding)));
    assert!(one("offset-path: ray(closest-side)").motion().ray.is_none(), "an angle is required");
    assert!(one("offset-path: ray(0deg); offset-path: none").motion().ray.is_none());
}

#[test]
fn contain_intrinsic_size_records_the_auto_keyword_per_axis() {
    let s = one("contain-intrinsic-size: auto 10px");
    assert_eq!((s.contain_intrinsic_width, s.contain_intrinsic_height), (Some(10.0), Some(10.0)));
    assert!(s.contain_intrinsic_width_auto && s.contain_intrinsic_height_auto);
    let s = one("contain-intrinsic-size: 5px auto none");
    assert_eq!((s.contain_intrinsic_width, s.contain_intrinsic_height), (Some(5.0), None));
    assert!(!s.contain_intrinsic_width_auto && s.contain_intrinsic_height_auto);
    let s = one("contain-intrinsic-block-size: auto 7px; contain-intrinsic-inline-size: 3px");
    assert_eq!((s.contain_intrinsic_width, s.contain_intrinsic_height), (Some(3.0), Some(7.0)));
    assert!(!s.contain_intrinsic_width_auto && s.contain_intrinsic_height_auto);
}

#[test]
fn scroll_driven_animation_properties() {
    use crate::props::timeline::*;
    let s = one("animation: a 1s, b 2s; animation-timeline: scroll(root y), view(inline 10% 2em), --t, none; animation-range: entry 10% exit 90%, cover");
    let t = s.timeline_props();
    assert_eq!(t.animation_timeline.len(), 4);
    assert_eq!(t.animation_timeline[0], TimelineSpec::Scroll { scroller: Scroller::Root, axis: TimelineAxis::Y });
    assert_eq!(t.animation_timeline[0].css(), "scroll(root y)");
    assert_eq!(t.animation_timeline[1].css(), "view(inline 10% 32px)");
    assert_eq!(t.animation_timeline[2], TimelineSpec::Named("--t".into()));
    // The entries repeat over the animations.
    assert_eq!(s.animations.len(), 2);
    assert_eq!(s.animations[0].timeline, t.animation_timeline[0]);
    assert_eq!(s.animations[1].timeline, t.animation_timeline[1]);
    assert_eq!(t.animation_range_start[0].css(true), "entry 10%");
    assert_eq!(t.animation_range_end[0].css(false), "exit 90%");
    assert_eq!(t.animation_range_end[1].css(false), "cover");
    assert_eq!(s.animations[1].range_end, t.animation_range_end[1]);
    assert_eq!(range_shorthand_css(&t.animation_range_start[1], &t.animation_range_end[1]), "cover");
    // The `animation` shorthand resets them.
    let s = one("animation-timeline: --t; animation-range-start: 10px; animation: a 1s");
    assert!(animation_reset_initial(&s));
    // Invalid values are ignored.
    let s = one("animation-timeline: scroll(abc); view-timeline-inset: 1px 2px 3px; scroll-timeline-name: auto");
    assert!(s.timelines.is_none());
    let s = one("scroll-timeline: --a y, --b; view-timeline: --c inline 1px 2px; timeline-scope: --a, --b");
    let t = s.timeline_props();
    assert_eq!(computed_css(&s, "scroll-timeline").as_deref(), Some("--a y, --b"));
    assert_eq!(computed_css(&s, "view-timeline").as_deref(), Some("--c inline 1px 2px"));
    assert_eq!(t.timeline_scope.css(), "--a, --b");
}

#[test]
fn transition_and_animation_longhands_are_validated() {
    use crate::cascade::supports_declaration as check;
    let v = |name: &str, value: &str| check(name, &rabbithole_css::Tokenizer::tokenize(value));
    for (n, val) in [
        ("transition-property", "top, initial"), ("transition-property", "none, one"), ("transition-property", "one two"),
        ("transition-timing-function", "auto"), ("transition-timing-function", "cubic-bezier(-0.1, 0.1, 0.5, 0.9)"),
        ("transition-timing-function", "cubic-bezier(1, 2, 3)"), ("transition-timing-function", "steps(0, jump-end)"),
        ("transition-timing-function", "steps(1, jump-none)"), ("transition-timing-function", "steps(2, ())"),
        ("animation-duration", "-1s"), ("animation-duration", "calc(1px * sibling-count())"),
        ("transition-delay", "calc(1deg * sibling-index())"), ("animation-duration", "calc(1s * sibling-count(1))"),
        ("transition-duration", "-500ms"), ("transition-duration", "1s 2s"), ("transition-delay", "0"),
        ("transition", "none top"), ("transition", "initial 1s"), ("transition", "1s 2s 3s"), ("transition", "steps(1) steps(2)"),
        ("animation-iteration-count", "-2"), ("animation-direction", "auto"), ("animation-fill-mode", "forwards backwards"),
        ("animation-name", "12"), ("animation-name", "one, initial"), ("animation-name", "\"\""), ("animation-duration", "0"),
    ] {
        assert_eq!(v(n, val), Some(false), "{n}: {val}");
    }
    for (n, val) in [
        ("transition-property", "none"), ("transition-property", "all, top"), ("transition-timing-function", "cubic-bezier(0, -2, 1, 3)"),
        ("transition-timing-function", "steps(2, jump-none)"), ("transition-timing-function", "linear(0 0%, 1 100%)"),
        ("animation-duration", "calc(1s * sibling-count())"), ("animation-duration", "calc(1s * -infinity)"),
        ("transition-delay", "calc(1ms * sibling-index())"), ("transition-duration", "calc(-1s)"),
        ("transition-duration", "calc(2 * 3s)"), ("transition-delay", "-500ms, 1s"), ("transition", "1s -3s cubic-bezier(0, -2, 1, 3) top"),
        ("transition", "none 1s"), ("transition", "allow-discrete display 3s ease-in-out 1s"), ("animation-name", "\"none\", both"),
        ("animation-name", "NONE"), ("animation-iteration-count", "infinite, 2.5"), ("animation-composition", "add, accumulate"),
    ] {
        assert_eq!(v(n, val), Some(true), "{n}: {val}");
    }
}

#[test]
fn view_transition_ident_resolves_parts_on_the_element() {
    use crate::cascade::supports_declaration as check;
    let valid = |v| check("view-transition-name", &rabbithole_css::Tokenizer::tokenize(v));
    for v in ["ident()", "ident( )", "ident({})", "ident(x, y)"] {
        assert_eq!(valid(v), Some(false), "{v}");
    }
    for v in ["ident(27px)", "ident(rgb(1,2,3))", "ident(abc 1)", "ident(ident(a) b)"] {
        assert_eq!(valid(v), Some(true), "{v}");
    }
    let get = |s: &ComputedStyle| crate::props::keyword_props::computed(s, "view-transition-name").unwrap();
    let (doc, t) = styled("<div><p></p><span></span></div>",
        r#"span { --prefix: ident("item" "-"); view-transition-name: ident(var(--prefix) calc(2 * sibling-index())) }"#);
    assert_eq!(get(style_of(&doc, &t, "span")), "item-4");
    assert_eq!(get(&one(r#"view-transition-name: ident(4 "north")"#)), r"\34 north");
    assert_eq!(get(&one("view-transition-name: ident(a calc(-1.5))")), "a-1");
    assert_eq!(get(&one("view-transition-name: ident(1.25)")), "none");
    assert_eq!(get(&one("view-transition-name: outer; view-transition-name: ident(27px)")), "none");
    assert_eq!(get(&one("view-transition-name: ident(ident(side) bar)")), "sidebar");
    assert_eq!(one("width: 10px; width: ident(wid th)").width, Length::Auto);
    let source = format!("view-transition-name: ident({})", "z".repeat(66_000));
    assert_eq!(get(&one(&source)), "none", "a single identifier cannot bypass the expansion budget");
}

#[test]
fn computed_duration_clamps_calculations_but_delay_keeps_the_sign() {
    let s = one("animation: a 4s; animation-duration: calc(2s - 3s); animation-delay: calc(2s - 3s); transition: opacity 2s; transition-duration: calc(-1s)");
    assert_eq!(s.animations[0].duration, 0.0);
    assert_eq!(s.animations[0].delay, -1.0);
    assert_eq!(s.transitions[0].duration, 0.0);
}

#[test]
fn touch_action_grammar_and_serialization() {
    use crate::cascade::supports_declaration as check;
    use crate::props::keyword_props::touch_action;
    let ser = |css: &str| {
        let toks = rabbithole_css::Tokenizer::tokenize(css);
        touch_action(&crate::values::components(&toks))
    };
    for v in ["auto", "none", "manipulation", "pan-x", "pan-y", "pan-left", "pan-up pan-right", "pinch-zoom", "pan-x pinch-zoom", "pan-y pan-x pinch-zoom"] {
        assert!(ser(v).is_some(), "{v}");
        let toks = rabbithole_css::Tokenizer::tokenize(v);
        assert_eq!(check("touch-action", &toks), Some(true), "{v}");
    }
    assert_eq!(ser("pan-y pan-x").as_deref(), Some("pan-x pan-y"));
    assert_eq!(ser("pinch-zoom pan-x pan-up").as_deref(), Some("pan-x pan-up pinch-zoom"));
    assert_eq!(ser("pan-down pinch-zoom pan-left").as_deref(), Some("pan-left pan-down pinch-zoom"));
    assert_eq!(ser("pinch-zoom pan-x pan-y").as_deref(), Some("manipulation"));
    for v in ["auto none", "manipulation pan-x", "pan-y pan-x pan-y", "pan-x pan-left", "pinch-zoom none", "none pinch-zoom", "pan-x, pan-y", "pan", "", "pan-x 1px"] {
        assert_eq!(ser(v), None, "{v}");
        let toks = rabbithole_css::Tokenizer::tokenize(v);
        assert_ne!(check("touch-action", &toks), Some(true), "{v}");
    }
    // The cascade keeps the canonical form.
    let s = one("touch-action: pan-y pan-x");
    assert_eq!(crate::props::keyword_props::computed(&s, "touch-action").as_deref(), Some("pan-x pan-y"));
    let s = one("touch-action: auto none");
    assert_eq!(crate::props::keyword_props::computed(&s, "touch-action").as_deref(), Some("auto"));
}

#[test]
fn keyword_only_properties_reject_other_values() {
    use crate::cascade::supports_declaration as check;
    let v = |name: &str, value: &str| check(name, &rabbithole_css::Tokenizer::tokenize(value));
    for (n, val) in [
        ("border-collapse", "none"), ("border-collapse", "separate collapse"), ("caption-side", "auto"), ("caption-side", "left"),
        ("caption-side", "top bottom"), ("empty-cells", "auto"), ("table-layout", "none"), ("table-layout", "auto fixed"),
        ("direction", "auto"), ("direction", "ltr rtl"), ("unicode-bidi", "auto"), ("unicode-bidi", "isolate plaintext"),
        ("writing-mode", "auto"), ("writing-mode", "horizontal-tb vertical-rl"), ("text-orientation", "auto"),
        ("text-orientation", "mixed upright"), ("text-combine-upright", "auto"), ("text-combine-upright", "none all"),
        ("text-combine-upright", "digits 5"), ("border-spacing", "10%"), ("border-spacing", "-20px"), ("border-spacing", "30"),
        ("border-spacing", "40px 50px 60px"),
    ] {
        assert_eq!(v(n, val), Some(false), "{n}: {val}");
    }
    for (n, val) in [
        ("border-collapse", "collapse"), ("caption-side", "bottom"), ("empty-cells", "hide"), ("table-layout", "fixed"),
        ("direction", "rtl"), ("unicode-bidi", "plaintext"), ("writing-mode", "sideways-lr"), ("text-orientation", "upright"),
        ("text-combine-upright", "digits 3"), ("text-combine-upright", "all"), ("border-spacing", "5px 0"), ("border-spacing", "0"),
    ] {
        assert_eq!(v(n, val), Some(true), "{n}: {val}");
    }
}

#[test]
fn accent_color_keywords_resolve_against_the_accent_color() {
    let (doc, t) = styled(
        "<div id=a><p></p></div>",
        "div { accent-color: rgb(1, 2, 3) } p { background-color: AccentColor; color: AccentColorText }",
    );
    let p = style_of(&doc, &t, "p");
    assert_eq!(p.background_color, rabbithole_gfx::Color::rgb(1, 2, 3));
    assert_eq!(p.color, rabbithole_gfx::Color::rgb(255, 255, 255));
    let (doc, t) = styled("<p></p>", "p { accent-color: rgb(250, 250, 250); color: AccentColorText }");
    assert_eq!(style_of(&doc, &t, "p").color, rabbithole_gfx::Color::rgb(0, 0, 0));
}

#[test]
fn outline_width_snaps_and_decoration_line_keeps_blink() {
    let s = one("outline: solid 2.75px red");
    assert_eq!(s.outline_width, 2.0);
    assert_eq!(one("outline: solid 0.1px red").outline_width, 1.0);
    assert!(one("text-decoration-line: underline blink").text_decoration.blink);
    assert_eq!(one("text-decoration-line: spelling-error").text_decoration.error, 1);
}

#[test]
fn underline_offset_calc_with_a_zero_length_stays_a_percentage() {
    assert_eq!(one("text-underline-offset: calc(70% + 0em)").text_underline_offset, crate::UnderlineOffset::Percent(70.0));
    assert_eq!(one("text-underline-offset: calc(50% + 4px)").text_underline_offset, crate::UnderlineOffset::Px(12.0));
}

#[test]
fn field_sizing_and_interactivity_are_keyword_properties() {
    assert!(one("field-sizing: content").field_sizing_content());
    assert!(!one("field-sizing: fixed").field_sizing_content());
    let (doc, t) = styled("<div inert><p></p></div><p id=o></p>", "");
    let p = style_of(&doc, &t, "p");
    assert_eq!(crate::props::keyword_props::computed(p, "interactivity").as_deref(), Some("inert"));
    let o = tree_find(&doc, &t, "o");
    assert_eq!(crate::props::keyword_props::computed(o, "interactivity").as_deref(), Some("auto"));
}

fn tree_find<'a>(doc: &Document, tree: &'a StyledTree, id: &str) -> &'a ComputedStyle {
    let n = doc.element_by_id(id).expect("element");
    tree.get(n).expect("styled")
}

#[test]
fn layer_lists_do_not_depend_on_the_order_of_their_declarations() {
    // A value set before the image list reaches every layer of it.
    let s = one("background-position: 10px 0; background-repeat: no-repeat; background-image: url(a.png), url(b.png), url(c.png)");
    assert_eq!(s.background_layers.len(), 3);
    assert!(s.background_layers.iter().all(|l| l.position.0 == Length::Px(10.0)));
    assert!(s.background_layers.iter().all(|l| l.repeat == (BackgroundRepeat::NoRepeat, BackgroundRepeat::NoRepeat)));
    // A clip list set before the image list does not spread over its later layers.
    let s = one("background-clip: padding-box; background-image: url(a.png), url(b.png)");
    assert_eq!(s.background_layers[0].clip, BoxArea::PaddingBox);
    assert_eq!(s.background_layers[1].clip, BoxArea::BorderBox);
    // Mask modes and operators set first reach every layer of the image list.
    let s = one("mask-mode: luminance; mask-composite: intersect; mask-image: url(a.png), url(b.png)");
    assert_eq!(s.mask_layers.len(), 2);
    assert!(s.mask_layers.iter().all(|l| l.mask_mode == 2 && l.mask_composite == 2));
}

#[test]
fn inherit_on_one_background_longhand_keeps_the_other_layer_properties() {
    let (doc, t) = styled(
        "<div id=p><div id=c>x</div></div>",
        "#p { background-size: 20px 20px } #c { background-image: url(a.png); background-size: inherit }",
    );
    let c = doc.element_by_id("c").unwrap();
    let s = t.get(c).unwrap();
    assert_eq!(s.background_layers.len(), 1);
    assert_eq!(s.background_layers[0].image, BackgroundImage::Url("a.png".into()));
    assert_eq!(s.background_layers[0].size, BackgroundSize::Explicit(Length::Px(20.0), Length::Px(20.0)));
}

#[test]
fn negative_background_sizes_are_invalid() {
    let s = one("background-image: url(a.png); background-size: -5px -5px");
    assert_eq!(s.background_layers[0].size, BackgroundSize::Auto);
    let s = one("background-image: url(a.png); background-size: calc(10px - 20px) 5%");
    assert_eq!(s.background_layers[0].size, BackgroundSize::Explicit(Length::Px(0.0), Length::Percent(5.0)));
    let s = one("background-image: url(a.png); background-size: 10px 5%");
    assert_eq!(s.background_layers[0].size, BackgroundSize::Explicit(Length::Px(10.0), Length::Percent(5.0)));
}

#[test]
fn scroll_keyword_properties_validate_their_values() {
    use crate::cascade::supports_declaration;
    let ok = |n: &str, v: &str| supports_declaration(n, &rabbithole_css::Tokenizer::tokenize(v));
    assert_eq!(ok("scroll-snap-type", "x mandatory"), Some(true));
    assert_eq!(ok("scroll-snap-type", "none"), Some(true));
    assert_eq!(ok("scroll-snap-type", "x y"), Some(false));
    assert_eq!(ok("scroll-snap-type", "none both"), Some(false));
    assert_eq!(ok("scrollbar-width", "thin auto"), Some(false));
    assert_eq!(ok("overflow-anchor", "auto none"), Some(false));
    assert_eq!(ok("overflow-anchor", "none"), Some(true));
    assert_eq!(ok("overscroll-behavior", "contain none"), Some(true));
    assert_eq!(ok("overscroll-behavior", "contain contain contain"), Some(false));
    assert_eq!(ok("overscroll-behavior-x", "normal"), Some(false));
    assert_eq!(ok("scroll-behavior", "smooth"), Some(true));
    assert_eq!(ok("scroll-behavior", "normal"), Some(false));
    assert_eq!(ok("scroll-behavior", "auto smooth"), Some(false));
    assert_eq!(ok("scrollbar-color", "red blue"), Some(true));
    assert_eq!(ok("scrollbar-color", "red"), Some(false));
    assert_eq!(ok("scrollbar-color", "auto auto"), Some(false));
    assert_eq!(ok("overscroll-behavior", "chain auto"), Some(true));
    assert_eq!(ok("scroll-snap-stop", "before"), Some(true));
    assert_eq!(ok("scroll-snap-type", "pair mandatory"), Some(true));
}

#[test]
fn scrollbar_color_specified_keeps_color_names() {
    let comps = |v: &str| rabbithole_css::Tokenizer::tokenize(v);
    let spec = |v: &str| {
        let t = comps(v);
        let c = crate::values::components(&t);
        crate::props::keyword_props::specified("scrollbar-color", &c)
    };
    assert_eq!(spec("red green").as_deref(), Some("red green"));
    assert_eq!(spec("#FF0000 #00FF00").as_deref(), Some("rgb(255, 0, 0) rgb(0, 255, 0)"));
}

#[test]
fn scrollbar_color_computes_to_rgb() {
    let s = one("scrollbar-color: #ff0000 rgb(0 255 0)");
    assert_eq!(crate::props::keyword_props::computed(&s, "scrollbar-color").as_deref(), Some("rgb(255, 0, 0) rgb(0, 255, 0)"));
}

#[test]
fn zoom_multiplies_lengths_and_compounds_with_ancestors() {
    let (doc, tree) = styled(
        "<div id=a><p id=b>x</p></div><section>y</section>",
        "div {zoom: 2; width: 50px; font-size: 10px; margin-left: 1em; border: 1px solid; letter-spacing: 3px} p {zoom: 150%; height: 4px}",
    );
    let a = style_of(&doc, &tree, "div");
    assert_eq!((a.zoom, a.effective_zoom), (2.0, 2.0));
    assert_eq!(a.width, Length::Px(100.0));
    assert_eq!(a.font_size, 20.0);
    assert_eq!(a.margin.left, Length::Px(20.0));
    assert_eq!(a.border_width.left, 2.0);
    let p = style_of(&doc, &tree, "p");
    assert_eq!((p.zoom, p.effective_zoom), (1.5, 3.0));
    assert_eq!(p.height, Length::Px(12.0));
    // Inherited lengths keep their unzoomed value across the boundary.
    assert_eq!(p.font_size, 30.0);
    assert_eq!(p.letter_spacing, 9.0);
    let section = style_of(&doc, &tree, "section");
    assert_eq!(section.effective_zoom, 1.0);
}

#[test]
fn zoom_parsing_and_legacy_zero() {
    for (value, zoom) in [("normal", 1.0), ("0", 1.0), ("0%", 1.0), ("2", 2.0), ("50%", 0.5), ("calc(1 + 1)", 2.0), ("-1", 1.0), ("auto", 1.0)] {
        let (doc, tree) = styled("<div>x</div>", &format!("div {{zoom: {value}}}"));
        assert_eq!(style_of(&doc, &tree, "div").zoom, zoom, "zoom: {value}");
    }
}

#[test]
fn writing_mode_and_direction_do_not_apply_to_columns_and_replaced_table_displays() {
    let doc = rabbithole_html::parse("<!DOCTYPE html><table style='writing-mode:vertical-rl'><col id=c style='writing-mode:horizontal-tb;direction:rtl'><tr><td></td></tr></table><img id=i style='display:table-cell'><img id=t style='display:table'>");
    let styles = style_tree(&doc, &[], &env());
    let get = |id: &str| styles.get(doc.element_by_id(id).unwrap()).unwrap().clone();
    let c = get("c");
    assert_eq!(c.writing_mode, crate::WritingMode::VerticalRl);
    assert_eq!(c.direction, crate::Direction::Ltr);
    assert_eq!(get("i").display, crate::Display::Inline);
    assert_eq!(get("t").display, crate::Display::Block);
}

#[test]
fn zoom_scales_rem_viewport_and_border_keywords() {
    let (doc, tree) = styled("<div>x</div>", "html {font-size: 10px} div {zoom: 2; width: 2rem; height: 10vh; border: thick solid}");
    let d = style_of(&doc, &tree, "div");
    assert_eq!(d.width, Length::Px(40.0));
    assert_eq!(d.border_width.top, 10.0);
    assert!(matches!(d.height, Length::Px(h) if h > 0.0));
}

#[test]
fn zoomed_elements_zoom_their_initial_widths_and_keep_zoom_through_all_initial() {
    let (doc, tree) = styled(
        "<div id=a>x</div><p>y</p>",
        "div {zoom: 10; border-style: solid} p {zoom: 2; all: initial}",
    );
    assert_eq!(style_of(&doc, &tree, "div").border_width.top, 30.0);
    let p = style_of(&doc, &tree, "p");
    assert_eq!(p.effective_zoom, 2.0);
    assert_eq!(p.font_size, 32.0);
}

#[test]
fn explicit_inherit_across_zoom_scales_grid_tracks_and_intrinsic_sizes() {
    let (doc, tree) = styled(
        "<div id=a><p>x</p></div>",
        "div {grid-auto-columns: 10px; contain-intrinsic-width: 10px} p {zoom: 2; grid-auto-columns: inherit; contain-intrinsic-width: inherit}",
    );
    let p = style_of(&doc, &tree, "p");
    assert_eq!(p.contain_intrinsic_width, Some(20.0));
    assert!(matches!(p.grid_auto_columns.as_slice(), [TrackSize::Length(Length::Px(v))] if *v == 20.0));
    let _ = doc;
}

#[test]
fn explicit_inherit_across_zoom_keeps_the_unzoomed_length() {
    let (doc, tree) = styled("<div id=a><p>x</p></div>", "div {width: 50px} p {zoom: 2; width: inherit}");
    assert_eq!(style_of(&doc, &tree, "p").width, Length::Px(100.0));
    let _ = doc;
}

#[test]
fn font_family_keeps_generics_for_computed_serialization() {
    let s = one("font-family: Helvetica, 'serif', sans-serif, cursive");
    assert_eq!(s.font_family_list, vec!["Helvetica".to_string(), "\"serif\"".to_string()]);
    assert_eq!(
        s.rare.as_ref().and_then(|r| r.font_generics()),
        Some(&["Helvetica".to_string(), "\"serif\"".to_string(), "sans-serif".to_string(), "cursive".to_string()][..])
    );
    // The `font` shorthand and inheritance carry the list too.
    let (doc, t) = styled("<div><p>x</p></div>", "div { font: 12px Foo, monospace } p { font-size: 20px }");
    let p = style_of(&doc, &t, "p");
    assert_eq!(p.rare.as_ref().and_then(|r| r.font_generics()), Some(&["Foo".to_string(), "monospace".to_string()][..]));
    // A list without generics clears it.
    let (doc, t) = styled("<div><p>x</p></div>", "div { font-family: serif } p { font-family: Bar }");
    assert_eq!(style_of(&doc, &t, "p").rare.as_ref().and_then(|r| r.font_generics()), None);
}

#[test]
fn font_shorthand_resets_longhands_and_accepts_system_fonts() {
    let s = one("font-variant-ligatures: none; font-size-adjust: 0.5; font-variation-settings: 'wght' 700; font-optical-sizing: none; font: 16px serif");
    assert!(s.font_features.is_none());
    assert!(s.font_size_adjust.is_none());
    assert!(s.font_variation_settings.is_empty());
    assert_eq!(crate::props::keyword_props::computed(&s, "font-optical-sizing").as_deref(), Some("auto"));
    let s = one("font: caption");
    assert!((s.font_size - 40.0 / 3.0).abs() < 1e-3);
    assert_eq!(s.font_weight, 400);
}

#[test]
fn bolder_and_lighter_keep_extreme_weights() {
    let (doc, t) = styled("<div><p>x</p></div>", "div { font-weight: 950 } p { font-weight: bolder }");
    assert_eq!(style_of(&doc, &t, "p").font_weight, 950);
    let (doc, t) = styled("<div><p>x</p></div>", "div { font-weight: 1 } p { font-weight: lighter }");
    assert_eq!(style_of(&doc, &t, "p").font_weight, 1);
}

#[test]
fn palette_mix_serializes_normalized_percentages() {
    use crate::props::palette_mix::PaletteMix;
    let css = |text: &str, computed: bool| {
        let tokens = rabbithole_css::Tokenizer::tokenize(text);
        PaletteMix::parse(&tokens).map(|m| m.serialize(computed, &|_| String::new()))
    };
    assert_eq!(css("palette-mix(in oklab, light 30%, dark)", false).as_deref(), Some("palette-mix(light 30%, dark 70%)"));
    assert_eq!(css("palette-mix(in srgb, light 50%, dark 50%)", false).as_deref(), Some("palette-mix(in srgb, light, dark)"));
    assert_eq!(css("palette-mix(in lch shorter hue, dark 50%, light, --foo)", false).as_deref(), Some("palette-mix(in lch, dark 50%, light 25%, --foo 25%)"));
    assert_eq!(css("palette-mix(in xyz longer hue, dark)", false), None);
    assert_eq!(css("palette-mix(in srgb, dark 100%)", false).as_deref(), Some("palette-mix(in srgb, dark)"));
    assert_eq!(css("palette-mix(in oklab, dark -10%, light)", false), None);
    assert_eq!(css("palette-mix(in oklab dark, light)", false), None);
}

#[test]
fn container_and_contain_values_validate_and_serialize() {
    use crate::props::{effects::contain_specified, misc::container_specified};
    let t = |s: &str| rabbithole_css::Tokenizer::tokenize(s);
    assert_eq!(container_specified("container-type", &t("scroll-state inline-size")).as_deref(), Some("inline-size scroll-state"));
    assert_eq!(container_specified("container-type", &t("size")).as_deref(), Some("size"));
    assert!(container_specified("container-type", &t("block-size")).is_none());
    assert!(container_specified("container-type", &t("normal size")).is_none());
    assert_eq!(container_specified("container-type", &t("anchored")).as_deref(), Some("anchored"));
    assert_eq!(container_specified("container-type", &t("size anchored")).as_deref(), Some("size anchored"));
    assert_eq!(container_specified("container-type", &t("anchored inline-size")).as_deref(), Some("inline-size anchored"));
    assert!(container_specified("container-type", &t("anchored anchored")).is_none());
    assert!(container_specified("container-type", &t("normal anchored")).is_none());
    assert!(container_specified("container-type", &t("size inline-size")).is_none());
    assert!(container_specified("container-type", &t("scroll-state scroll-state")).is_none());
    assert_eq!(container_specified("container-name", &t("foo bar")).as_deref(), Some("foo bar"));
    assert!(container_specified("container-name", &t("foo, bar")).is_none());
    assert!(container_specified("container-name", &t("none none")).is_none());
    assert!(container_specified("container-name", &t("\"foo\"")).is_none());
    assert!(container_specified("container-name", &t("DEFAULT")).is_none());
    assert_eq!(container_specified("container-name", &t("\\!escaped")).as_deref(), Some("\\!escaped"));
    assert_eq!(container_specified("container", &t("foo / normal")).as_deref(), Some("foo"));
    assert_eq!(container_specified("container", &t("FOO/size")).as_deref(), Some("FOO / size"));
    assert_eq!(container_specified("container", &t("none / inline-size")).as_deref(), Some("none / inline-size"));
    assert!(container_specified("container", &t("a / b")).is_none());
    assert_eq!(contain_specified(&t("layout paint style size")).as_deref(), Some("size layout style paint"));
    assert_eq!(contain_specified(&t("layout inline-size")).as_deref(), Some("inline-size layout"));
    assert_eq!(contain_specified(&t("strict")).as_deref(), Some("strict"));
    for bad in ["auto", "layout layout", "strict layout", "none strict", "size inline-size", "paint content"] {
        assert!(contain_specified(&t(bad)).is_none(), "{bad}");
    }
    // A scroll-state container is a query container for layout to measure.
    let doc = rabbithole_html::parse("<div style=\"container-type: scroll-state; contain: size layout size\"></div>");
    let sheets: Vec<rabbithole_css::Stylesheet> = Vec::new();
    let tree = style_tree(&doc, &sheets, &env());
    let div = style_of(&doc, &tree, "div");
    assert!(div.container_scroll_state);
    assert!(!div.container_inline);
    // (The invalid `contain` is dropped.)
    assert!(!div.contain_size);
}

#[test]
fn legacy_webkit_aliases_cascade_as_the_standard_property() {
    let s = one("-webkit-padding-before: 3px; -webkit-padding-end: 4px; -webkit-margin-start: 5px; -webkit-margin-after: 6px");
    assert_eq!(s.padding.top, Length::Px(3.0));
    assert_eq!(s.padding.right, Length::Px(4.0));
    assert_eq!(s.margin.left, Length::Px(5.0));
    assert_eq!(s.margin.bottom, Length::Px(6.0));
    let s = one("-webkit-border-before: 2px solid red; -webkit-border-start-width: 7px; -webkit-border-start-style: dashed");
    assert_eq!(s.border_width.top, 2.0);
    assert_eq!(s.border_width.left, 7.0);
    assert_eq!(s.border_style.left, BorderStyle::Dashed);
    let s = one("display: flex; -webkit-flex-direction: column; -webkit-column-gap: 9px; -webkit-logical-width: 30px; -webkit-max-logical-height: 40px");
    assert_eq!(s.flex_direction, FlexDirection::Column);
    assert_eq!(s.column_gap, Length::Px(9.0));
    assert_eq!(s.width, Length::Px(30.0));
    assert_eq!(s.max_height, Length::Px(40.0));
}

#[test]
fn text_wrap_longhands_and_white_space_pairs() {
    let s = one("text-wrap: pretty");
    assert_eq!(s.text_wrap_style, 3);
    assert!(!s.ws_nowrap);
    let s = one("text-wrap: nowrap balance");
    assert_eq!((s.text_wrap_style, s.ws_nowrap, s.white_space), (1, true, WhiteSpace::Nowrap));
    // The shorthand resets what it does not name.
    let s = one("text-wrap-style: stable; text-wrap-mode: nowrap; text-wrap: wrap");
    assert_eq!((s.text_wrap_style, s.ws_nowrap), (0, false));
    let s = one("text-wrap: bogus");
    assert_eq!(s.text_wrap_style, 0);
    // The collapse and wrap axes are independent, whatever the order.
    let s = one("text-wrap-mode: nowrap; white-space-collapse: preserve");
    assert_eq!(s.white_space, WhiteSpace::Pre);
    let s = one("white-space-collapse: preserve; text-wrap-mode: nowrap");
    assert_eq!(s.white_space, WhiteSpace::Pre);
    assert_eq!(one("white-space-collapse: discard").white_space, WhiteSpace::Normal);
    assert_eq!(one("white-space-collapse: preserve-spaces").white_space, WhiteSpace::PreWrap);
    let s = one("white-space: pre; text-wrap-mode: wrap");
    assert_eq!(s.white_space, WhiteSpace::PreWrap);
    let s = one("white-space: wrap");
    assert_eq!(s.white_space, WhiteSpace::Normal);
    let s = one("white-space: preserve nowrap");
    assert_eq!(s.white_space, WhiteSpace::Pre);
    let s = one("white-space: nowrap preserve");
    assert_eq!(s.white_space, WhiteSpace::Pre);
    let s = one("white-space: break-spaces");
    assert_eq!((s.ws_collapse, s.ws_nowrap), (3, false));
    let s = one("white-space: collapse");
    assert_eq!(s.white_space, WhiteSpace::Normal);
    // Invalid pairs are ignored.
    let s = one("white-space: pre; white-space: preserve preserve");
    assert_eq!(s.white_space, WhiteSpace::Pre);
    let s = one("white-space: pre; white-space: normal nowrap");
    assert_eq!(s.white_space, WhiteSpace::Pre);
    let (doc, t) = styled("<div style='white-space: pre-line'><span>x</span></div>", "span { white-space-collapse: inherit } div { text-wrap-mode: nowrap }");
    let span = doc.find_element("span").unwrap();
    assert_eq!(t.get(span).unwrap().ws_collapse, 2);
}

#[test]
fn display_multi_keyword_values_compute_canonically() {
    let t = |v: &str| one(&format!("display: {v}"));
    assert_eq!(t("block flow").display, Display::Block);
    assert_eq!(t("inline flow-root").display, Display::InlineBlock);
    assert_eq!(t("flex inline").display, Display::InlineFlex);
    assert_eq!(t("flow-root list-item block").display_text(), Some((Display::ListItem, "flow-root list-item")));
    assert_eq!(t("list-item inline").display_text(), Some((Display::ListItem, "inline list-item")));
    // An inline flow-root list item is atomic: it computes to an inline-block box
    // and still serializes as written.
    assert_eq!(t("inline flow-root list-item").display, Display::InlineBlock);
    assert_eq!(t("inline flow-root list-item").display_text(), Some((Display::InlineBlock, "inline flow-root list-item")));
    assert_eq!(t("ruby block").display_text(), Some((Display::Block, "block ruby")));
    assert_eq!(t("run-in flex").display, Display::Flex);
    // Invalid combinations leave the UA value (block).
    assert_eq!(t("grid inline-grid").display, Display::Block);
    assert_eq!(t("flex list-item").display, Display::Block);
    assert_eq!(t("block block").display, Display::Block);
    assert_eq!(crate::cascade::display_specified(&rabbithole_css::Tokenizer::tokenize("list-item flow")).as_deref(), Some("list-item"));
    assert_eq!(crate::cascade::display_specified(&rabbithole_css::Tokenizer::tokenize("flow-root inline")).as_deref(), Some("inline-block"));
    assert_eq!(crate::cascade::display_specified(&rabbithole_css::Tokenizer::tokenize("none flow")), None);
    assert_eq!(crate::cascade::display_specified(&rabbithole_css::Tokenizer::tokenize("block math")).as_deref(), Some("block math"));
    assert_eq!(crate::cascade::display_specified(&rabbithole_css::Tokenizer::tokenize("math block")).as_deref(), Some("block math"));
    assert_eq!(crate::cascade::display_specified(&rabbithole_css::Tokenizer::tokenize("inline math")).as_deref(), Some("inline"));
}

#[test]
fn easing_functions_have_canonical_text() {
    let spec = |v: &str| crate::props::misc::timing_list_specified(&rabbithole_css::Tokenizer::tokenize(v));
    assert_eq!(spec("steps(2, end)").as_deref(), Some("steps(2)"));
    assert_eq!(spec("step-start").as_deref(), Some("steps(1, start)"));
    assert_eq!(spec("steps(0, end)"), None);
    assert_eq!(spec("steps(1, jump-none)"), None);
    assert_eq!(spec("cubic-bezier(0.5, 0.1, 1.1, 0.9)"), None);
    assert_eq!(spec("linear(0% 0, 100% 1)").as_deref(), Some("linear(0 0%, 1 100%)"));
    assert_eq!(spec("linear(0)"), None);
    assert_eq!(spec("linear(0%, 100%)"), None);
    let s = one("animation-timing-function: linear(-10 -10%, -5 -5%, 0, 5, 10)");
    assert_eq!(s.animations[0].timing, "linear(-10 -10%, -5 -5%, 0 30%, 5 65%, 10 100%)");
}

#[test]
fn custom_property_cycles_spare_the_variables_that_only_reach_them() {
    let (doc, t) = styled(
        "<div>x</div>",
        "div { --x: var(--y, valid); --y: var(--a, 7px); --a: var(--b, cycle); --b: var(--c, cycle); --c: var(--a, cycle); \
         width: 30px; width: var(--q) }",
    );
    let s = style_of(&doc, &t, "div");
    // `--a` is in a cycle, so `--y` takes its fallback.
    let (doc, t) = styled("<div>x</div>", "div { --y: var(--a, 7px); --a: var(--b, cycle); --b: var(--a, cycle); width: var(--y) }");
    assert_eq!(style_of(&doc, &t, "div").width, Length::Px(7.0));
    // A declaration invalid at computed-value time computes as unset, not as the earlier one.
    assert_eq!(s.width, Length::Auto);
}

#[test]
fn outline_offset_snaps_its_magnitude_and_keeps_the_sign() {
    assert_eq!(one("outline-offset: 0.1px").outline_offset, 1.0);
    assert_eq!(one("outline-offset: -0.5px").outline_offset, -1.0);
    assert_eq!(one("outline-offset: 2.75px").outline_offset, 2.0);
    assert_eq!(one("outline-offset: -2.75px").outline_offset, -2.0);
    assert_eq!(one("outline-offset: 0px").outline_offset, 0.0);
}

#[test]
fn text_emphasis_position_invalid_value_leaves_auto_alone() {
    assert!(one("text-emphasis-position: auto").text_emphasis_auto);
    assert!(!one("text-emphasis-position: under").text_emphasis_auto);
    // An invalid value is ignored: nothing, not even `auto`, changes.
    assert!(one("text-emphasis-position: 0px").text_emphasis_auto);
}

#[test]
fn text_decoration_thickness_percentage_stays_a_percentage() {
    let s = one("font-size: 20px; text-decoration-thickness: 10%");
    assert_eq!(s.text_decoration_thickness, Some(2.0));
    assert_eq!(s.text_decoration_thickness_pct, Some(10.0));
    assert_eq!(one("text-decoration-thickness: 3px").text_decoration_thickness_pct, None);
}

/// A responsive design system chains one custom property per breakpoint,
/// each with a `var()` fallback: the chain stays valid well past a few links.
#[test]
fn long_var_fallback_chain_resolves() {
    let (doc, t) = styled(
        "<p>x</p>",
        "p { --f0: 12px; --f1: var(--a1, var(--f0)); --f2: var(--a2, var(--f1)); --f3: var(--a3, var(--f2)); \
         --f4: var(--a4, var(--f3)); --f5: var(--a5, var(--f4)); --f6: var(--a6, var(--f5)); font-size: var(--f6) }",
    );
    assert_eq!(style_of(&doc, &t, "p").computed_font_size(), 12.0);
}

/// A chain that repeats each reference is bounded instead of exponential.
#[test]
fn doubling_var_chain_is_invalid() {
    let mut css = String::from("p { --v0: 1px;");
    for i in 1..=40 {
        css.push_str(&format!(" --v{i}: var(--v{}) var(--v{});", i - 1, i - 1));
    }
    css.push_str(" font-size: 20px; margin-left: var(--v40) }");
    let (doc, t) = styled("<p>x</p>", &css);
    assert_eq!(style_of(&doc, &t, "p").computed_font_size(), 20.0);
}

#[test]
fn z_index_preserves_adjacent_integers_and_clamps_at_computed_time() {
    for level in [i32::MIN + 1, -2147483645, -16777217, 16777217, 2147483644, 2147483645, i32::MAX] {
        assert_eq!(one(&format!("z-index: {level}")).z_index, Some(level));
        assert_eq!(one(&format!("--level: {level}; z-index: var(--level)")).z_index, Some(level));
    }
    assert_eq!(one("z-index: 2147483648").z_index, Some(i32::MAX));
    assert_eq!(one("z-index: -2147483649").z_index, Some(i32::MIN));
    assert_eq!(one("z-index: 42; z-index: 2147483644.5").z_index, Some(42));
    assert_eq!(one("z-index: 2147483645 !important; z-index: 2147483644").z_index, Some(2147483645));
}

#[test]
fn z_index_rounds_calculations_before_clamping() {
    for (expression, expected) in [
        ("calc(2147483644 + 1)", 2147483645),
        ("calc(-2147483645 + 0.5)", -2147483644),
        ("calc(2147483645 - 2147483644)", 1),
        ("calc(2147483648 - 3)", 2147483645),
        ("calc(2147483647 + 7)", i32::MAX),
        ("calc(-2147483648 - 7)", i32::MIN),
        ("max(-2147483645, -2147483644)", -2147483644),
        ("calc(1.5)", 2),
        ("calc(-1.5)", -1),
    ] {
        assert_eq!(one(&format!("z-index: {expression}")).z_index, Some(expected), "{expression}");
    }
}

#[test]
fn z_index_keeps_integer_precision_through_typed_substitutions() {
    let (doc, tree) = styled(
        "<div></div>",
        "@property --base { syntax: '<integer>'; inherits: false; initial-value: 0 }\
         @function --next(--x <integer>) returns <integer> { result: calc(var(--x) + 1); }\
         div { --base: 2147483644; z-index: --next(var(--base)); }",
    );
    assert_eq!(style_of(&doc, &tree, "div").z_index, Some(2147483645));
}

#[test]
fn integer_properties_distinguish_integer_tokens_from_numbers() {
    for number in ["1e1", "1.1E+1", "10.0", "10.5"] {
        let s = one(&format!(
            "z-index: 3; z-index: {number}; order: 4; order: {number}; \
             reading-order: 5; reading-order: {number}; column-count: 6; column-count: {number}; \
             orphans: 7; orphans: {number}; widows: 8; widows: {number}; \
             counter-reset: n 9; counter-reset: n {number};"
        ));
        assert_eq!((s.z_index, s.order, s.reading_order), (Some(3), 4, 5), "{number}");
        assert_eq!((s.column_count, s.orphans, s.widows), (Some(6), 7, 8), "{number}");
        assert_eq!(s.counter_reset[0].value, Some(9), "{number}");
    }
    assert_eq!(one("z-index: +10").z_index, Some(10));
    assert_eq!(one("--x: 1e1; z-index: var(--x)").z_index, None);
    assert_eq!(one("--x: 1e1; z-index: calc(var(--x))").z_index, Some(10));
    assert_eq!(one("flex-grow: 1e1").flex_grow, 10.0);
}

#[test]
fn integer_properties_round_computed_values_then_clamp() {
    let s = one(
        "z-index: calc(-1.5); order: calc(-1.5); reading-order: calc(-1.5); \
         counter-reset: n calc(-1.5); column-count: calc(0.1); \
         orphans: calc(1.1e1); widows: calc(-3.5); line-clamp: calc(2.5);"
    );
    assert_eq!((s.z_index, s.order, s.reading_order), (Some(-1), -1, -1));
    assert_eq!(s.counter_reset[0].value, Some(-1));
    assert_eq!((s.column_count, s.orphans, s.widows, s.line_clamp), (Some(1), 11, 1, Some(3)));
}

#[test]
fn negative_box_literals_are_invalid_but_calculations_clamp_after_substitution() {
    let literal = one("width:40px; width:-1px; min-height:20%; min-height:-1%; max-width:32px; max-width:-1em; padding:4px; padding:-1%");
    assert_eq!(literal.width, Length::Px(40.0));
    assert_eq!(literal.min_height, Length::Percent(20.0));
    assert_eq!(literal.max_width, Length::Px(32.0));
    assert_eq!(literal.padding.top, Length::Px(4.0));
    let computed = one("--n:-1%; width:calc(1px - 3px); min-height:calc(var(--n)); max-width:min(-1em, 2em); padding:calc(-1%) calc(-1px); margin-left:calc(-4%)");
    assert_eq!(computed.width, Length::Px(0.0));
    assert_eq!(computed.min_height, Length::Percent(0.0));
    assert_eq!(computed.max_width, Length::Px(0.0));
    assert_eq!(computed.padding.top, Length::Percent(0.0));
    assert_eq!(computed.padding.right, Length::Px(0.0));
    assert_eq!(computed.margin.left, Length::Percent(-4.0));
    assert_eq!(one("width:calc(50% - 25px)").width, Length::Calc(-25.0, 50.0));
}

#[test]
fn object_position_axis_offsets_survive_until_the_free_space_is_known() {
    let style = one("object-position:x-start min(25%, 10px) y-end 4px; direction:rtl");
    let (x, y) = style.object_position;
    assert_eq!(x.resolve(100.0), Some(90.0));
    assert_eq!(x.resolve(20.0), Some(15.0));
    assert_eq!(y.resolve(50.0), Some(46.0));
    let physical = one("direction:rtl; object-position:left top; object-position:bottom right 5px");
    assert_eq!(physical.object_position, (Length::Percent(0.0), Length::Percent(0.0)));
}

#[test]
fn explicit_zoom_matches_computing_compound_lengths_at_the_target_scale() {
    // Includes percentages that must not scale and unitless path data.
    for shape in [
        "inset(5px 25% 7px 10px round 2px)",
        "rect(1px auto 80% 6px round 5px)",
        "xywh(2px 3px 4px 5px round 10% 1px)",
        "circle(12px at 10% 5px)",
        "ellipse(25% 10px at 12px 50%)",
        "polygon(1px 5%, 10% 12px, 30px 4px)",
        "shape(from 4px 5px, curve to 10px 20% with 5px 6px / 7px 8px, arc by 10px 12px of 8px 4px cw, close)",
        "path('M0 0 L10 20 L20 0 Z')",
    ] {
        let normal = one(&format!("clip-path: {shape}"));
        let scaled = one(&format!("zoom: 3; clip-path: {shape}"));
        assert!(normal.clip_path.is_some(), "{shape}");
        assert_eq!(normal.zoomed(3.0).clip_path, scaled.clip_path, "{shape}");
    }
    for value in [
        "linear-gradient(red 4px, 25%, blue 12px)",
        "radial-gradient(ellipse 20px 10px at 5px 25%, red 3px, black)",
        "conic-gradient(from 90deg at 12px 25%, red 30deg, black)",
    ] {
        let normal = one(&format!("background-image: {value}"));
        let scaled = one(&format!("zoom: 3; background-image: {value}"));
        assert_eq!(normal.background_layers.len(), 1, "{value}");
        assert_eq!(normal.zoomed(3.0).background_layers[0].image, scaled.background_layers[0].image, "{value}");
    }
}

#[test]
fn inherited_background_images_keep_the_childs_other_longhands() {
    let (doc, t) = styled(
        "<div><p>x</p></div>",
        "div { background-image: url(a.png), url(b.png); background-size: 0 0; background-repeat: no-repeat }
         p { background-size: 16px 8px; background-position: 7px 3px; background-image: inherit }",
    );
    let child = style_of(&doc, &t, "p");
    assert_eq!(child.background_layers.len(), 2);
    assert_eq!(child.background_image.as_deref(), Some("a.png"));
    for (layer, name) in child.background_layers.iter().zip(["a.png", "b.png"]) {
        assert_eq!(layer.image, BackgroundImage::Url(name.into()));
        assert_eq!(layer.size, BackgroundSize::Explicit(Length::Px(16.0), Length::Px(8.0)));
        assert_eq!(layer.position, (Length::Px(7.0), Length::Px(3.0)));
        assert_eq!(layer.repeat, (BackgroundRepeat::Repeat, BackgroundRepeat::Repeat));
    }
    let initial = one("background-size: 20px 10px; background-image: url(x.png); background-image: initial");
    assert_eq!(initial.background_image, None);
    assert_eq!(initial.background_layers[0].image, BackgroundImage::None);
    assert_eq!(initial.background_layers[0].size, BackgroundSize::Explicit(Length::Px(20.0), Length::Px(10.0)));
}

#[test]
fn background_position_edges_and_invalid_pairs() {
    let p = |v: &str| one(&format!("background-position: {v}")).background_layers.first().map(|l| l.position);
    assert_eq!(p("left 10px center"), Some((Length::Px(10.0), Length::Percent(50.0))));
    assert_eq!(p("bottom 16% left"), Some((Length::Percent(0.0), Length::Percent(84.0))));
    assert_eq!(p("center top 8px"), Some((Length::Percent(50.0), Length::Px(8.0))));
    for bad in ["left right", "top bottom", "right 7% 50%", "50% top 8px", "1% center 2px"] {
        assert_eq!(p(bad), None, "{bad}");
    }
}

#[test]
fn shadows_follow_the_shadow_grammar() {
    assert_eq!(one("box-shadow: red 1px 2px 3px 4px inset").box_shadow.len(), 1);
    assert_eq!(one("box-shadow: inset 1px 2px 3px red, 4px 5px").box_shadow.len(), 2);
    for bad in ["red 1px 2px blue", "1px 2px 3px 4px 5px", "inset 4px", "4px inset 5px", "1px 1px -1px", "1% 2%", "red", "inset red 4px", "1px red 2px"] {
        assert!(one(&format!("box-shadow: {bad}")).box_shadow.is_empty(), "{bad}");
    }
    assert!(one("text-shadow: 1px 2px inset").text_shadow.is_empty());
}

#[test]
fn background_value_lists_keep_their_own_length_and_the_clip_of_a_color() {
    // A color-only shorthand keeps no layer, but the clip box still applies to the color.
    let s = one("background: content-box green");
    assert!(s.background_layers.is_empty());
    let spec = s.background_spec.as_deref().expect("lists");
    assert_eq!(spec.clip.as_deref(), Some(&[(BoxArea::ContentBox, false, false)][..]));
    assert_eq!(spec.origin.as_deref(), Some(&[BoxArea::ContentBox][..]));
    let spec = one("background: border-area").background_spec.expect("lists");
    assert_eq!(spec.origin.as_deref(), Some(&[BoxArea::BorderBox][..]));
    assert_eq!(spec.clip.as_deref(), Some(&[(BoxArea::BorderBox, false, true)][..]));
    // Each list keeps the number of values it was given, whatever the images.
    let s = one("background-image: url(a.png), url(b.png), url(c.png); background-attachment: scroll, fixed; background-repeat: round");
    assert_eq!(s.background_layers.len(), 3);
    let spec = s.background_spec.as_deref().expect("lists");
    assert_eq!(spec.attachment.as_deref(), Some(&[(false, false), (true, false)][..]));
    assert!(spec.repeat.is_none(), "a single value lives in the first layer");
    assert_eq!(s.background_layers[0].repeat, (BackgroundRepeat::Round, BackgroundRepeat::Round));
    // The lists repeat over the layers even when they come before the image list.
    let s = one("background-attachment: scroll, fixed; background-image: url(a.png), url(b.png), url(c.png)");
    let fixed: Vec<bool> = s.background_layers.iter().map(|l| l.fixed).collect();
    assert_eq!(fixed, [false, true, false]);
}

#[test]
fn background_repeat_does_not_disable_the_native_appearance_of_a_widget() {
    let (doc, t) = styled("<button>x</button>", "button { background-repeat: repeat; background-blend-mode: multiply; border-shape: none }");
    assert!(!style_of(&doc, &t, "button").author_widget_style);
    let (doc, t) = styled("<button>x</button>", "button { background-position: 1px 1px }");
    assert!(style_of(&doc, &t, "button").author_widget_style);
}

#[test]
fn registered_url_values_resolve_against_the_declaring_sheet() {
    // CSS Properties and Values 1 §2.4.1: a relative URL in a registered
    // <url> property is made absolute against its sheet, also when read
    // through var() by another property.
    let doc = rabbithole_html::parse("<div><p>x</p></div>");
    let mut sheet = parse_stylesheet(
        "@property --u { syntax: '<url>'; inherits: true; initial-value: url(/none.png) } \
         @property --v { syntax: '<url>'; inherits: false; initial-value: url(/none.png) } \
         div { --u: url(a.png); --raw: url(b.png); --v: var(--raw) } p { background-image: var(--u) } div { background-image: var(--v) }",
    );
    sheet.base_url = Some("https://cdn.example/css/site.css".into());
    let state = MatchState::default();
    let resolve = |base: &str, raw: &str| -> Option<String> {
        if raw.contains("://") { return Some(raw.into()); }
        Some(format!("{}/{raw}", base.rsplit_once('/').map_or(base, |(d, _)| d)))
    };
    let opts = StyleOptions { state: &state, resolve_url: &resolve, document_base: "https://example.com/page" };
    let t = style_tree_with(&doc, &[sheet], &env(), &opts);
    for (tag, url) in [("p", "https://cdn.example/css/a.png"), ("div", "https://cdn.example/css/b.png")] {
        let style = style_of(&doc, &t, tag);
        assert!(format!("{:?}", style.background_image).contains(url), "{tag}: {:?}", style.background_image);
    }
}

#[test]
fn a_var_cycle_through_registered_properties_leaves_initial_values() {
    // CSS Variables 2 §2.3: every member of the cycle is invalid at
    // computed-value time, so its fallback is not used either; registered
    // ones take their initial value (and compute transform math).
    let doc = rabbithole_html::parse("<div>x</div>");
    let sheet = parse_stylesheet(
        "@property --a { syntax: '<length>'; inherits: false; initial-value: 1px } \
         @property --b { syntax: '<length>'; inherits: false; initial-value: 2px } \
         @property --s { syntax: '<transform-list>'; inherits: false; initial-value: scale(calc(2 + 2)) } \
         div { --a: var(--b, 10px); --b: var(--a, 20px); width: var(--a, 50px); height: var(--b, 60px) }",
    );
    let state = MatchState::default();
    let opts = StyleOptions { state: &state, resolve_url: &|_, r| Some(r.to_string()), document_base: "https://t.test/" };
    let t = style_tree_with(&doc, &[sheet], &env(), &opts);
    let div = style_of(&doc, &t, "div");
    assert_eq!((div.width, div.height), (Length::Px(1.0), Length::Px(2.0)));
}

#[test]
fn font_shorthand_takes_oblique_angles_and_number_calculations() {
    use crate::cascade::supports_declaration as check;
    let ok = |n: &str, v: &str| check(n, &rabbithole_css::Tokenizer::tokenize(v));
    for v in ["oblique 45deg 24px serif", "calc(200 + 300) oblique 24px serif", "oblique calc(900 + 300) 24px serif", "calc(24px) serif"] {
        assert_eq!(ok("font", v), Some(true), "{v}");
    }
    for v in ["oblique 100deg 24px serif", "0.9 24px serif", "1700.5 24px serif", "-webkit-control"] {
        assert_eq!(ok("font", v), Some(false), "{v}");
    }
    for v in ["wider", "100% 110%", "condensed expanded", "calc(100)", "calc(100px)", "-1%"] {
        assert_eq!(ok("font-stretch", v), Some(false), "{v}");
    }
    assert_eq!(ok("font-stretch", "calc(50%*2 - 20%)"), Some(true));

    let initial = ComputedStyle::initial();
    let apply = |v: &str| {
        let d = rabbithole_css::Declaration { name: "font".into(), value: rabbithole_css::Tokenizer::tokenize(v), important: false };
        crate::cascade::apply_over(&initial, &initial, std::slice::from_ref(&d), 16.0, (800.0, 600.0))
    };
    let s = apply("calc(200 + 300) oblique 45deg 24px serif");
    assert_eq!(s.computed_font_weight(), 500.0);
    assert_eq!(s.font_size, 24.0);
    assert_eq!(s.rare.as_ref().and_then(|r| r.font_oblique()), Some(Some(45.0)));
    let s = apply("oblique 24px serif");
    assert_eq!(s.rare.as_ref().and_then(|r| r.font_oblique()), Some(None));
}

#[test]
fn font_size_adjust_computes_from_font_and_clamps_calculations() {
    let (doc, t) = styled("<p>x</p><div>y</div>", "p { font-size-adjust: from-font } div { font-size-adjust: cap-height calc(-0.5) }");
    let p = style_of(&doc, &t, "p");
    assert!(matches!(p.font_size_adjust, Some((FontSizeAdjust::ExHeight, Some(v))) if v > 0.0));
    let d = style_of(&doc, &t, "div");
    assert_eq!(d.font_size_adjust, Some((FontSizeAdjust::CapHeight, Some(0.0))));
}

#[test]
fn quoted_css_wide_keywords_are_family_names() {
    let (doc, t) = styled("<p>x</p>", "p { font-family: \"inherit\", serif }");
    let list = format!("{:?}", style_of(&doc, &t, "p"));
    assert!(list.contains("\"inherit\""));
}

#[test]
fn combine_digits_calculations_and_percentage_thickness() {
    assert_eq!(one("text-combine-upright: digits calc(1 + 2)").text_combine_upright, 4);
    for v in ["digits calc(2 + 3)", "digits calc(4 - 3)", "digits calc(3 * 1.0)"] {
        assert_eq!(one(&format!("text-combine-upright: {v}")).text_combine_upright, 0, "{v}");
    }
    assert_eq!(one("text-decoration-thickness: calc(200% - 50%)").text_decoration_thickness_pct, Some(150.0));
    assert_eq!(one("line-break: normal").line_break, 4);
}

#[test]
fn flex_wrap_takes_balance_in_either_order_and_the_line_count_is_a_number() {
    for css in ["flex-wrap: balance wrap", "flex-wrap: wrap balance"] {
        assert_eq!(one(css).flex_wrap, FlexWrap::Wrap, "{css}");
    }
    assert_eq!(one("flex-line-count: 3; flex-line-count: auto").flex_line_count, Some(3));
}

/// Utility sheets write the round corners of a pill as the largest number.
#[test]
fn huge_lengths_stay_finite() {
    for radius in ["3.40282e38px", "calc(infinity * 1px)", "9e99px", "1e38em", "9999px"] {
        let s = one(&format!("border-radius: {radius}"));
        for (x, y) in s.resolved_radii(90.0, 40.0) {
            assert!((x - 20.0).abs() < 0.01 && (y - 20.0).abs() < 0.01, "{radius}: {x} {y}");
        }
    }
    assert_eq!(one("width: 1e39px").width, Length::Px(1e9));
    assert_eq!(one("margin-left: -1e39px").margin.left, Length::Px(-1e9));
}

/// The usual reset, `all: unset; display: revert`: `revert` goes back past
/// the `all` of its own origin, which keeps what other properties it set.
#[test]
fn revert_goes_back_past_an_all_of_the_same_origin() {
    let display = |css: &str, html: &str, tag: &str| {
        let (doc, t) = styled(html, css);
        let s = style_of(&doc, &t, tag);
        (s.display, s.margin.top)
    };
    let html = "<p>a</p><style>x</style><b>b</b><ul><li>c</ul>";
    for css in [
        ":where(:not(img)) { all: unset; display: revert }",
        "@layer a, b; @layer a { * { all: unset; display: revert } }",
        "* { all: unset } * { display: flex } * { display: revert }",
        "@layer a { * { all: unset } } @layer b { * { display: revert } }",
    ] {
        assert_eq!(display(css, html, "style"), (Display::None, Length::Px(0.0)), "{css}");
        assert_eq!(display(css, html, "p"), (Display::Block, Length::Px(0.0)), "{css}");
        assert_eq!(display(css, html, "li").0, Display::ListItem, "{css}");
        assert_eq!(display(css, html, "b").0, Display::Inline, "{css}");
    }
    // Only what is rolled back: an `all` of an earlier layer stays.
    assert_eq!(display("@layer a { p { display: flex; all: unset } } @layer b { p { all: initial; display: revert-layer } }", html, "p").0, Display::Inline);
    assert_eq!(display("@layer a { p { all: unset; display: flex } } @layer b { p { all: unset; display: revert-layer } }", html, "p").0, Display::Flex);
    // Declarations after it win as ever, and nothing below means `unset`.
    assert_eq!(display("* { all: unset; display: revert } p { display: grid }", html, "p").0, Display::Grid);
    let (doc, t) = styled("<div><p>a</p></div>", "div { color: rgb(1, 2, 3) } p { all: initial; color: revert }");
    assert_eq!(style_of(&doc, &t, "p").color, rabbithole_gfx::Color::rgb(1, 2, 3));
}

#[test]
fn the_generic_family_of_a_list_is_the_first_generic_keyword() {
    use rabbithole_gfx::Family;
    let of = |list: &str| {
        let s = one(&format!("font-family: {list}"));
        (s.font_family, s.font_family_list)
    };
    let names = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(of("system-ui"), (Family::System, names(&[])));
    assert_eq!(of("Georgia, sans-serif"), (Family::Sans, names(&["Georgia"])));
    assert_eq!(of("Unknown, serif"), (Family::Serif, names(&["Unknown"])));
    // (Marked as standing after the generic: never the font of ordinary text.)
    assert_eq!(of("monospace, Unknown"), (Family::Mono, names(&["\u{1}Unknown"])));
    // Without a generic keyword: what the names are like, else the default.
    assert_eq!(of("Georgia"), (Family::Serif, names(&["Georgia"])));
    assert_eq!(of("Unknown"), (Family::Default, names(&["Unknown"])));
    assert_eq!(of("'serif'"), (Family::Serif, names(&["\"serif\""])));
}

/// The style of an element that is not rendered checks only the rules whose ancestors it has,
/// and is the one it gets when it is rendered.
#[test]
fn rules_for_other_ancestors_are_not_checked_for_unrendered_elements() {
    use crate::restyle::{ChainStyles, StyleEngine};
    let mut css = String::from("#menu.on .t,.seen > ul .t{color:green}.none .t{color:blue}ul:hover .t{top:9px}.t{margin:1px}html .on b{width:7px}");
    for i in 0..300 {
        css.push_str(&format!(".page{i} .t{{width:{i}px}}#page{i} > .box .t{{height:{i}px}}"));
    }
    let doc = rabbithole_html::parse("<div class=seen><div id=menu class=on><ul class=page7><li><b class=t></b></li></ul></div></div>");
    let (menu, target) = (doc.element_by_id("menu").unwrap(), doc.find_element("b").unwrap());
    let state = MatchState::default();
    let opts = StyleOptions { state: &state, resolve_url: &|_, s| Some(s.to_string()), document_base: "" };
    let shown = StyleEngine::new(&[parse_stylesheet(&css)], &env()).full(&doc, &[parse_stylesheet(&css)], &opts).get(target).unwrap().clone();
    css.push_str("#menu{display:none}");
    let sheets = [parse_stylesheet(&css)];
    let mut engine = StyleEngine::new(&sheets, &env());
    let tree = engine.full(&doc, &sheets, &opts);
    assert!(tree.get(menu).is_some() && tree.get(target).is_none());
    crate::cascade::RULES_TRIED.with(|n| n.set(0));
    let style = engine.unrendered_style(&doc, &opts, &tree, target, &mut ChainStyles::default()).unwrap();
    let tried = crate::cascade::RULES_TRIED.with(|n| n.get());
    assert!(tried < 300, "{tried} rules checked of 606 and the browser's own");
    assert_eq!((style.color, &style.width, &style.margin), (shown.color, &shown.width, &shown.margin));
    assert_eq!(style.color, Color::rgb(0, 128, 0));
}
