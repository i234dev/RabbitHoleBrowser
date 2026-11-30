//! Writing-mode tests (CSS Writing Modes 3/4): vertical subtrees,
//! orthogonal flows and their painting, checked in physical coordinates.

use crate::tree::{BoxKind, LayoutBox, LayoutTree};
use crate::{build_display_list, layout, DisplayItem, DisplayList, LayoutContext};
use rabbithole_css::{parse_stylesheet, MediaEnv};
use rabbithole_dom::Document;
use rabbithole_gfx::{FontContext, Image, Matrix, Rect};
use rabbithole_style::{style_tree, StyledTree};
use std::collections::HashMap;
use std::sync::Arc;

type Bgs = HashMap<String, Arc<Image>>;

struct Fx {
    doc: Document,
    styles: StyledTree,
    fonts: FontContext,
}

impl Fx {
    fn new(html: &str, css: &str) -> Fx {
        let doc = rabbithole_html::parse(html);
        let env = MediaEnv { width: 800.0, height: 600.0, screen: true, scripting: true };
        let styles = style_tree(&doc, &[parse_stylesheet(css)], &env);
        Fx { doc, styles, fonts: FontContext::new() }
    }

    fn run<R>(&self, bgs: &Bgs, f: impl FnOnce(LayoutTree, &LayoutContext) -> R) -> R {
        let images = HashMap::new();
        let scrolls = HashMap::new();
        let ctx = LayoutContext {
            doc: &self.doc,
            styles: &self.styles,
            fonts: &self.fonts,
            images: &images,
            background_images: bgs,
            viewport_width: 800.0,
            viewport_height: 600.0,
            scroll_offsets: &scrolls,
            page_scroll: (0.0, 0.0),
        };
        let t = layout(&ctx);
        f(t, &ctx)
    }

    fn layout(&self) -> LayoutTree {
        self.run(&HashMap::new(), |t, _| t)
    }

    fn display_list(&self, bgs: &Bgs) -> DisplayList {
        self.run(bgs, |t, ctx| build_display_list(&t, ctx))
    }

    /// Physical border box of the element with `id` (the writing-mode
    /// transforms of its ancestors applied).
    fn rect(&self, tree: &LayoutTree, id: &str) -> Rect {
        let node = self.doc.element_by_id(id).unwrap_or_else(|| panic!("no #{id}"));
        fn find(b: &LayoutBox, n: usize, m: Matrix) -> Option<Rect> {
            if b.node == Some(n) && b.kind != BoxKind::Text && b.pseudo.is_none() {
                return Some(rabbithole_gfx::path::transform_rect_bounds(&m, b.rect));
            }
            let m = match b.wm_transform {
                Some(w) => rabbithole_style::multiply_matrix(m, w),
                None => m,
            };
            b.children.iter().find_map(|c| find(c, n, m))
        }
        find(&tree.root, node, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]).unwrap_or_else(|| panic!("no box for #{id}\n{}", tree.dump()))
    }
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

macro_rules! assert_rect {
    ($r:expr, $x:expr, $y:expr, $w:expr, $h:expr, $tree:expr) => {{
        let r = $r;
        assert!(close(r.x, $x) && close(r.y, $y) && close(r.w, $w) && close(r.h, $h), "{} = {:?} (expected {} {} {} {})\n{}", stringify!($r), r, $x, $y, $w, $h, $tree.dump())
    }};
}

const RESET: &str = "html, body { margin: 0; padding: 0; } div { display: block; }";

fn fake_image(w: u32, h: u32) -> Arc<Image> {
    Arc::new(Image::new(w, h, vec![200u8; (w * h * 4) as usize]))
}

#[test]
fn positioned_vertical_box_paints_its_background_image() {
    // The wrapper paints the image unturned; a positioned inner box is a
    // stacking context of its own and must still receive it.
    let fx = Fx::new("<div style='writing-mode:vertical-rl;position:relative;width:100px;height:50px;background:red url(x.png)'></div>", RESET);
    let mut bgs: Bgs = HashMap::new();
    bgs.insert("x.png".into(), fake_image(10, 10));
    let list = fx.display_list(&bgs);
    assert!(list.items.iter().any(|i| matches!(i, DisplayItem::Image { .. } | DisplayItem::ImageTiled { .. })), "{:#?}", list.items);
}

#[test]
fn user_agent_paragraph_margins_are_flow_relative() {
    // HTML's `p { margin-block: 1em }`: in vertical-rl the block axis is
    // horizontal, so the margins are on the right and left.
    let fx = Fx::new("<div style='writing-mode:vertical-rl;font-size:10px;height:100px'><p id=p style='width:20px'></p></div>", RESET);
    let p = fx.doc.element_by_id("p").unwrap();
    let s = fx.styles.get(p).expect("style");
    assert_eq!((s.margin.top, s.margin.bottom), (rabbithole_style::Length::ZERO, rabbithole_style::Length::ZERO));
    assert_eq!((s.margin.right, s.margin.left), (rabbithole_style::Length::Px(10.0), rabbithole_style::Length::Px(10.0)));
    // And in a right-to-left list the marker side gets the padding.
    let fx = Fx::new("<ul id=u dir=rtl><li>x</ul>", RESET);
    let s = fx.styles.get(fx.doc.element_by_id("u").unwrap()).expect("style");
    assert_eq!((s.padding.left, s.padding.right), (rabbithole_style::Length::ZERO, rabbithole_style::Length::Px(40.0)));
}

#[test]
fn nested_vertical_box_paints_background_images_unturned() {
    // A box inside a vertical subtree: its image is painted under the
    // inverse of the subtree's mapping, onto the box's physical rect.
    let fx = Fx::new("<div style='writing-mode:vertical-rl;width:300px;height:200px'><div id=b style='width:100px;height:50px;background:url(x.png)'></div></div>", RESET);
    let mut bgs: Bgs = HashMap::new();
    bgs.insert("x.png".into(), fake_image(10, 10));
    let list = fx.display_list(&bgs);
    let img = list.items.iter().position(|i| matches!(i, DisplayItem::Image { .. } | DisplayItem::ImageTiled { .. })).expect("image");
    // The innermost open transform is the inverse quarter turn.
    let mut open = Vec::new();
    for it in &list.items[..img] {
        match it {
            DisplayItem::PushTransform(m) => open.push(*m),
            DisplayItem::PopTransform => {
                open.pop();
            }
            _ => {}
        }
    }
    let m = open.last().copied().expect("transform");
    assert!(m[0] == 0.0 && m[1] == -1.0 && m[2] == 1.0, "{m:?}");
    let t = fx.layout();
    assert_rect!(fx.rect(&t, "b"), 200.0, 0.0, 100.0, 50.0, t);
}

#[test]
fn vertical_lines_centre_atomic_inlines_on_the_central_baseline() {
    // A 40px line (physical width): the strut is centred on the central
    // baseline, and so is the 10px inline-block.
    let fx = Fx::new("<div style='writing-mode:vertical-rl;font-size:20px;line-height:40px;height:200px'><span id=i style='display:inline-block;width:10px;height:10px'></span></div>", RESET);
    let t = fx.layout();
    assert_rect!(fx.rect(&t, "i"), 15.0, 0.0, 10.0, 10.0, t);
    // Set sideways, the line keeps the alphabetic baseline: the box sits
    // on it (above it, i.e. to its right), not centred.
    let fx = Fx::new("<div style='writing-mode:vertical-rl;text-orientation:sideways;font-size:20px;line-height:40px;height:200px'><span id=i style='display:inline-block;width:10px;height:10px'></span></div>", RESET);
    let t = fx.layout();
    assert!(!close(fx.rect(&t, "i").x, 15.0), "{}", t.dump());
}

#[test]
fn orthogonal_children_do_not_give_an_inline_block_its_baseline() {
    let fx = Fx::new("<div style='font-size:20px;line-height:20px'>aaa<div id=ib style='display:inline-block'>bbb<div style='writing-mode:vertical-rl'>vvv</div></div></div>", RESET);
    let t = fx.layout();
    // Aligned by its "bbb" line: its top is the line's top.
    assert!(close(fx.rect(&t, "ib").y, 0.0), "{}", t.dump());
}

#[test]
fn right_to_left_inline_absolutes_end_at_their_static_position() {
    // After a 50px inline-block in a right-to-left line, the hypothetical
    // box would start (on the right) where the inline-block ends.
    let fx = Fx::new("<div style='direction:rtl;width:200px;position:relative'><span style='display:inline-block;width:50px;height:10px'></span><span id=a style='position:absolute;width:10px;height:10px'></span></div>", RESET);
    let t = fx.layout();
    assert_rect!(fx.rect(&t, "a"), 140.0, 0.0, 10.0, 10.0, t);
    // The same in a vertical line (inline axis downwards).
    let fx = Fx::new("<div style='writing-mode:vertical-rl;direction:rtl;height:200px;width:20px;position:relative'><span style='display:inline-block;height:50px;width:10px'></span><span id=a style='position:absolute;width:10px;height:10px'></span></div>", RESET);
    let t = fx.layout();
    let a = fx.rect(&t, "a");
    assert!(close(a.y, 140.0) && close(a.h, 10.0), "{a:?}\n{}", t.dump());
}

#[test]
fn orthogonal_flow_in_an_auto_sized_container_fills_the_icb_inline_size() {
    // The vertical container's width (the horizontal box's inline axis)
    // is indefinite: the available size is the viewport width (800px).
    let fx = Fx::new("<div style='writing-mode:vertical-rl'><div id=h style='writing-mode:horizontal-tb'><span style='display:inline-block;width:500px'></span> <span style='display:inline-block;width:500px'></span></div></div>", RESET);
    let t = fx.layout();
    let h = fx.rect(&t, "h");
    assert!(close(h.w, 800.0), "{h:?}\n{}", t.dump());
}

fn line_texts(t: &LayoutTree) -> Vec<String> {
    fn walk(b: &LayoutBox, out: &mut Vec<String>) {
        for l in &b.lines {
            let mut s = String::new();
            for f in &l.fragments {
                if let crate::tree::FragmentKind::Text { text, .. } = &f.kind {
                    s.push_str(text);
                }
            }
            out.push(s);
        }
        for c in &b.children {
            walk(c, out);
        }
    }
    let mut out = Vec::new();
    walk(&t.root, &mut out);
    out
}

#[test]
fn no_break_spaces_neither_hang_nor_trim() {
    // A run of NBSPs after a space is a word: it moves to the next line
    // rather than hanging at the end of this one.
    let nb = "\u{a0}".repeat(20);
    let fx = Fx::new(&format!("<div style='width:40px'>x {nb}</div>"), RESET);
    let t = fx.layout();
    assert_eq!(line_texts(&t).len(), 2, "{:?}", line_texts(&t));
    // NBSPs ending a line are kept (they paint as spaces).
    let fx = Fx::new("<div style='width:1000px'>a\u{a0}\u{a0} b</div>", RESET);
    let t = fx.layout();
    assert_eq!(line_texts(&t), vec!["a   b".to_string()]);
}

fn find_box<'t>(b: &'t LayoutBox, f: &dyn Fn(&LayoutBox) -> bool) -> Option<&'t LayoutBox> {
    if f(b) {
        return Some(b);
    }
    b.children.iter().find_map(|c| find_box(c, f))
}

#[test]
fn combined_upright_text_is_one_squeezed_em_square() {
    let fx = Fx::new("<div style='writing-mode:vertical-rl;font-size:20px;line-height:1;height:300px'>a<span style='text-combine-upright:all'>12345</span>b</div>", RESET);
    let t = fx.layout();
    let w = find_box(&t.root, &|b| b.wm_tcy).unwrap_or_else(|| panic!("no composition\n{}", t.dump()));
    // 1em along the line (logical width) and across it.
    assert!(close(w.rect.w, 20.0) && close(w.rect.h, 20.0), "{:?}\n{}", w.rect, t.dump());
    // Five digits are wider than 1em: the turn is combined with a squeeze.
    let m = w.wm_transform.expect("mapping");
    assert!(m[1].abs() < 1.0 && m[1] != 0.0 && m[2].abs() == 1.0, "{m:?}");
    // `digits 2` combines only runs of at most two digits.
    assert_eq!(crate::wm::combined_runs_for_test("a12b345c6", 3), vec![(0, 1, false), (1, 3, true), (3, 8, false), (8, 9, true)]);
}

#[test]
fn vertical_tables_turn_and_resolve_colour_ties_towards_the_start() {
    // The table (no wrapper box) is laid out vertically, and the cells'
    // conflicting borders, equal but for colour, go to the earlier cell.
    let fx = Fx::new(
        "<table id=t style='writing-mode:vertical-rl;border-collapse:collapse'><tr><td id=a style='padding:0;border-bottom:10px solid lime;height:20px;width:20px'></td><td style='padding:0;border-top:10px solid red;width:20px;height:20px'></td></tr></table>",
        RESET,
    );
    let t = fx.layout();
    assert!(find_box(&t.root, &|b| b.wm_wrapper).is_some(), "{}", t.dump());
    let red = rabbithole_gfx::Color::rgb(255, 0, 0);
    let list = fx.display_list(&HashMap::new());
    for it in &list.items {
        if let DisplayItem::Border { colors, widths, .. } = it {
            for (c, w) in colors.iter().zip(widths) {
                assert!(*w == 0.0 || *c != red, "{:#?}", list.items);
            }
        }
    }
}

#[test]
fn min_content_lines_do_not_start_with_the_breaking_space() {
    let fx = Fx::new("<div id=a style='width:min-content'>x x x</div><div id=b style='width:min-content'>x</div>", RESET);
    let t = fx.layout();
    assert!(close(fx.rect(&t, "a").w, fx.rect(&t, "b").w), "{}", t.dump());
}

#[test]
fn flexed_vertical_items_take_their_flex_basis() {
    // The content size suggestion of an orthogonal item ignores its own
    // width: flex: 0 0 100px wins over width: 500px (empty contents).
    let fx = Fx::new("<div style='display:flex;height:100px'><div id=t style='display:table;writing-mode:vertical-lr;width:500px;flex:0 0 100px'></div><div id=b style='writing-mode:vertical-lr;width:500px;flex:0 0 100px'></div></div>", RESET);
    let t = fx.layout();
    for id in ["t", "b"] {
        let r = fx.rect(&t, id);
        assert!(close(r.w, 100.0) && close(r.h, 100.0), "#{id} {r:?}\n{}", t.dump());
    }
}

#[test]
fn right_to_left_tables_order_columns_from_the_right() {
    let fx = Fx::new("<table dir=rtl style='border-spacing:0'><tr><td id=a style='width:10px;padding:0'></td><td id=b style='width:20px;padding:0'></td></tr></table>", RESET);
    let t = fx.layout();
    let (a, b) = (fx.rect(&t, "a"), fx.rect(&t, "b"));
    assert!(close(b.x, 0.0) && close(a.x, 20.0), "{a:?} {b:?}\n{}", t.dump());
    // Upright vertical text is laid out left to right whatever `direction`.
    let fx = Fx::new("<div dir=rtl style='writing-mode:vertical-rl;text-orientation:upright;height:100px'><span id=s style='display:inline-block;width:10px;height:10px'></span></div>", RESET);
    let t = fx.layout();
    assert!(close(fx.rect(&t, "s").y, 0.0), "{}", t.dump());
}

#[test]
fn right_to_left_numbers_among_spaces_read_right_to_left() {
    // "1 2" in a right-to-left paragraph shows as "2 1".
    let fx = Fx::new("<div dir=rtl style='width:300px'>1 2</div>", RESET);
    let t = fx.layout();
    let mut xs = Vec::new();
    fn walk(b: &LayoutBox, xs: &mut Vec<(String, f32)>) {
        for l in &b.lines {
            for f in &l.fragments {
                if let crate::tree::FragmentKind::Text { text, .. } = &f.kind {
                    xs.push((text.to_string(), f.rect.x));
                }
            }
        }
        b.children.iter().for_each(|c| walk(c, xs));
    }
    walk(&t.root, &mut xs);
    let x_of = |d: &str| xs.iter().find(|(t, _)| t.trim() == d).map(|p| p.1);
    assert!(x_of("1").zip(x_of("2")).is_some_and(|(a, b)| a > b), "{xs:?}");
}

#[test]
fn top_aligned_inline_text_sits_at_the_line_top() {
    // The 60px inline-block makes the line tall; the top-aligned span's
    // text goes to the line's top, the baseline text stays at the bottom.
    let fx = Fx::new("<div style='font-size:20px;line-height:20px'>A<span style='vertical-align:top;font-size:10px;line-height:10px'>b</span><span style='display:inline-block;height:60px;width:1px'></span></div>", RESET);
    let t = fx.layout();
    let mut ys = Vec::new();
    fn walk(b: &LayoutBox, ys: &mut Vec<(String, f32)>) {
        for l in &b.lines {
            for f in &l.fragments {
                if let crate::tree::FragmentKind::Text { text, .. } = &f.kind {
                    ys.push((text.to_string(), f.rect.y));
                }
            }
        }
        b.children.iter().for_each(|c| walk(c, ys));
    }
    walk(&t.root, &mut ys);
    let y_of = |d: &str| ys.iter().find(|(t, _)| t == d).map(|p| p.1).unwrap_or(f32::NAN);
    assert!(y_of("b") < 5.0 && y_of("A") > 30.0, "{ys:?}");
}

#[test]
fn legacy_clip_of_a_turned_absolute_box_is_physical() {
    // An absolutely positioned box in a vertical-rl page: its `clip`
    // keeps clipping its physical top-left quarter.
    let fx = Fx::new("<html style='writing-mode:vertical-rl'><body><div><div style='position:absolute;clip:rect(0px,50px,50px,0px);width:100px;height:100px;background:green'></div></div></body></html>", "html, body { margin: 0; }");
    let list = fx.display_list(&HashMap::new());
    let mut stack: Vec<Matrix> = vec![[1.0, 0.0, 0.0, 1.0, 0.0, 0.0]];
    let mut clips = Vec::new();
    for it in &list.items {
        match it {
            DisplayItem::PushTransform(m) => {
                let top = *stack.last().unwrap();
                stack.push(rabbithole_style::multiply_matrix(top, *m));
            }
            DisplayItem::PopTransform => {
                stack.pop();
            }
            DisplayItem::PushClip(r) => clips.push(rabbithole_gfx::path::transform_rect_bounds(stack.last().unwrap(), *r)),
            _ => {}
        }
    }
    assert!(clips.iter().any(|c| close(c.w, 50.0) && close(c.h, 50.0)), "{clips:?}\n{:#?}", list.items);
}

const SPANS5: &str = "<span style='display:inline-block;vertical-align:top;width:10px;height:30px'></span><span style='display:inline-block;vertical-align:top;width:10px;height:30px'></span><span style='display:inline-block;vertical-align:top;width:10px;height:30px'></span><span style='display:inline-block;vertical-align:top;width:10px;height:30px'></span><span style='display:inline-block;vertical-align:top;width:10px;height:30px'></span>";

#[test]
fn orthogonal_flow_takes_the_scroll_containers_max_height() {
    // CSS Writing Modes 4 §7.3.1: with an indefinite containing block
    // height, the nearest scroll container's fixed max-height (content box)
    // stands in for the initial containing block.
    let html = format!("<div style='max-height:100px;overflow:hidden;padding:5px 0'><div><div id=v style='writing-mode:vertical-rl;line-height:0'>{SPANS5}</div></div></div>");
    let fx = Fx::new(&html, "body { margin: 0 }");
    let t = fx.layout();
    let r = fx.rect(&t, "v");
    assert!(close(r.h, 100.0), "{r:?}\n{}", t.dump());
    // Without a scroll container: the initial containing block.
    let html = format!("<div style='max-height:100px;padding:5px 0'><div><div id=v style='writing-mode:vertical-rl;line-height:0'>{SPANS5}</div></div></div>");
    let fx = Fx::new(&html, "body { margin: 0 }");
    let t = fx.layout();
    assert!(close(fx.rect(&t, "v").h, 150.0), "{}", t.dump());
}

#[test]
fn orthogonal_flow_takes_the_containing_blocks_max_height() {
    let html = format!("<div style='max-height:100px'><div id=v style='writing-mode:vertical-rl;line-height:0'>{SPANS5}</div></div>");
    let fx = Fx::new(&html, "body { margin: 0 }");
    let t = fx.layout();
    assert!(close(fx.rect(&t, "v").h, 100.0), "{}", t.dump());
}

#[test]
fn vertical_root_percentage_padding_uses_the_outer_width() {
    let fx = Fx::new("<div style='width:200px'><div id=v style='writing-mode:vertical-rl;height:50px;padding-left:50%;padding-top:10%'></div></div>", "body { margin: 0 }");
    let t = fx.layout();
    let r = fx.rect(&t, "v");
    // 50% and 10% of the containing block's 200px width.
    assert!(close(r.w, 100.0) && close(r.h, 70.0), "{r:?}\n{}", t.dump());
}

#[test]
fn orthogonal_table_cell_contents_flow_in_the_cells_writing_mode() {
    let html = format!("<table style='border-spacing:0'><tr><td id=c style='writing-mode:vertical-rl;height:100px;padding:0;line-height:0'>{SPANS5}</td></tr></table>");
    let fx = Fx::new(&html, "body { margin: 0 }");
    let t = fx.layout();
    let r = fx.rect(&t, "c");
    // Two vertical lines of three and two 30px tall boxes, 10px wide each.
    assert!(close(r.w, 20.0) && close(r.h, 100.0), "{r:?}\n{}", t.dump());
}

#[test]
fn over_constrained_insets_follow_the_containing_blocks_direction() {
    let fx = Fx::new(
        "<div id=cb style='position:relative;width:300px;height:100px;direction:rtl'><div id=a style='position:absolute;left:10px;right:20px;width:50px;height:10px'></div></div>\
         <div id=p style='direction:rtl;width:300px'><div id=r style='position:relative;left:10px;right:20px;height:10px'></div></div>",
        "body { margin: 0 }",
    );
    let t = fx.layout();
    let (cb, a) = (fx.rect(&t, "cb"), fx.rect(&t, "a"));
    assert!(close(a.x - cb.x, 230.0), "{a:?}\n{}", t.dump());
    let (p, r) = (fx.rect(&t, "p"), fx.rect(&t, "r"));
    assert!(close(r.x - p.x, -20.0), "{r:?}\n{}", t.dump());
}

#[test]
fn first_line_line_height_sizes_the_first_line() {
    let fx = Fx::new("<div id=d style='width:100px'>X</div>", "body { margin: 0 } #d::first-line { line-height: 100px }");
    let t = fx.layout();
    assert!(close(fx.rect(&t, "d").h, 100.0), "{}", t.dump());
}

#[test]
fn nested_column_subgrids_measure_contents_against_definite_standalone_rows() {
    let fx = Fx::new(
        "<div id=grid><div id=outer><div id=inner><div id=item>\
         <span></span> <span></span> <span></span> <span></span></div></div></div></div>",
        "body { margin: 0 } #grid, #outer, #inner { display: grid } \
         #grid { width: min-content; height: 100px } \
         #outer { grid-template: 100px / subgrid } #inner { grid-template: repeat(4, 1fr) / subgrid } \
         #item { writing-mode: vertical-lr; font-size: 0; line-height: 25px } \
         #item span { display: inline-block; width: 25px; height: 25px }",
    );
    let tree = fx.layout();
    assert_rect!(fx.rect(&tree, "grid"), 0.0, 0.0, 100.0, 100.0, tree);
}

#[test]
fn orthogonal_row_subgrids_fit_independent_inline_tracks_to_the_actual_bound() {
    let html = "<div id=grid><div id=sub><div><span></span> <span></span></div></div></div>";
    let css = "body { margin: 0 } #grid { width: max-content; place-content: start; \
               grid-template-columns: auto; TRACKS } \
               #sub { display: grid; writing-mode: vertical-rl; grid-template-rows: subgrid; \
                      font-size: 0; line-height: 0 } \
               span { display: inline-block; width: 10px; height: 20px; vertical-align: top }";
    for (tracks, width, height) in [
        ("display: grid; grid-template-rows: auto", 10.0, 40.0),
        ("display: grid; grid-template-rows: 25px", 20.0, 25.0),
        ("display: grid", 20.0, 20.0),
        ("display: grid-lanes", 20.0, 20.0),
    ] {
        let fx = Fx::new(html, &css.replace("TRACKS", tracks));
        let tree = fx.layout();
        assert_rect!(fx.rect(&tree, "sub"), 0.0, 0.0, width, height, tree);
        assert!(close(fx.rect(&tree, "grid").h, height), "{}\n{}", tracks, tree.dump());
    }
}

#[test]
fn opposite_vertical_grid_subgrid_shares_and_reverses_parent_rows() {
    let fx = Fx::new(
        "<div id=grid><div id=sub><div id=item></div></div></div>",
        "body { margin: 0 } \
         #grid { display: grid; writing-mode: vertical-lr; width: 150px; height: 80px; \
                 grid-template: 50px 100px / 30px 50px } \
         #sub { display: grid; writing-mode: vertical-rl; grid-template: subgrid / 80px; \
                grid-area: span 2 / span 2 }",
    );
    let tree = fx.layout();
    assert_rect!(fx.rect(&tree, "item"), 50.0, 0.0, 100.0, 80.0, tree);
}

#[test]
fn orthogonal_subgrid_columns_share_the_parents_row_baseline() {
    let html = "<div id=grid><div id=big class=big>A</div><div id=subgrid>\
                <div id=item class=small>A</div></div></div>\
                <div id=control><div id=control-big class=big>A</div>\
                <div id=control-item class=small>A</div></div>";
    let css = "body { margin: 0 } #grid, #control { display: grid; \
               grid-template: auto auto / 50px 50px; align-items: baseline } \
               .big { grid-area: 2 / 1; font: 48px/1 sans-serif } \
               .small { font: 32px/1 sans-serif } #control-item { grid-area: 2 / 2 } \
               #subgrid { display: grid; grid-area: 1 / 2 / 3; \
               grid-template-columns: subgrid; justify-items: baseline; padding-bottom: 20px } \
               #item { grid-column: 2; writing-mode: horizontal-tb }";
    for mode in ["vertical-lr", "vertical-rl"] {
        let css = format!("{css} #subgrid {{ writing-mode: {mode} }}");
        let fx = Fx::new(html, &css);
        let tree = fx.layout();
        let projected = fx.rect(&tree, "item").y - fx.rect(&tree, "big").y;
        let regular = fx.rect(&tree, "control-item").y - fx.rect(&tree, "control-big").y;
        assert!(close(projected, regular), "{mode}: {projected} != {regular}\n{}", tree.dump());
    }
}

#[test]
fn orthogonal_rtl_subgrid_inherits_rows_as_reversed_columns() {
    let fx = Fx::new(
        "<div id=grid><div id=sub><div id=item>x</div></div></div>",
        "body { margin: 0 } \
         #grid { display: grid; width: 300px; height: 500px; \
                 grid-template: 100px 400px / 200px 100px } \
         #sub { display: grid; writing-mode: vertical-lr; direction: rtl; \
                grid-template: 50px / subgrid; grid-area: span 2 / span 2; column-gap: 10% } \
         #item { writing-mode: horizontal-tb; direction: ltr }",
    );
    let tree = fx.layout();
    assert_rect!(fx.rect(&tree, "item"), 0.0, 125.0, 50.0, 375.0, tree);
}

#[test]
fn opposite_block_flow_direction_reverses_the_block_axis() {
    let fx = Fx::new(
        "<div style='writing-mode:vertical-lr;height:100px'><div id=f style='writing-mode:vertical-rl;width:50px'><div id=a style='width:10px'></div><div id=b style='width:10px'></div></div></div>",
        "body { margin: 0 }",
    );
    let t = fx.layout();
    let (f, a, b) = (fx.rect(&t, "f"), fx.rect(&t, "a"), fx.rect(&t, "b"));
    assert!(close(f.x, 0.0) && close(f.w, 50.0) && close(f.h, 100.0), "{f:?}\n{}", t.dump());
    // `vertical-rl`: the first block at the right.
    assert!(close(a.x, 40.0) && close(b.x, 30.0) && close(a.h, 100.0), "{a:?} {b:?}\n{}", t.dump());
}

#[test]
fn root_element_pseudo_elements_generate_boxes() {
    let fx = Fx::new("<body style='margin:0'><div>x</div></body>", "html::before { content: ''; display: block; height: 100px; width: 100px }");
    let t = fx.layout();
    fn find(b: &LayoutBox) -> Option<&LayoutBox> {
        if b.pseudo.is_some() {
            return Some(b);
        }
        b.children.iter().find_map(find)
    }
    let p = find(&t.root).unwrap_or_else(|| panic!("no ::before\n{}", t.dump()));
    assert!(close(p.rect.w, 100.0) && close(p.rect.h, 100.0), "{}", t.dump());
}

#[test]
fn webkit_box_items_shrink_without_an_automatic_minimum() {
    let fx = Fx::new(
        "<div class=b><input id=r type=range></div>",
        "body { margin: 0 } .b { display: -webkit-inline-box; -webkit-box-orient: vertical; width: 50px; height: 50px } \
         .b > * { display: block; -webkit-box-flex: 1; writing-mode: vertical-rl; margin: 0; padding: 0; border: 0 }",
    );
    let t = fx.layout();
    assert!(close(fx.rect(&t, "r").h, 50.0), "{}", t.dump());
}
