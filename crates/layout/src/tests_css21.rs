//! CSS 2.1 conformance tests with minimal fixtures: margin collapsing,
//! percentage heights, clearance and tables.

use crate::tree::{BoxKind, LayoutBox, LayoutTree};
use crate::{layout, LayoutContext};
use rabbithole_css::{parse_stylesheet, MediaEnv};
use rabbithole_dom::Document;
use rabbithole_gfx::{FontContext, Rect};
use rabbithole_style::{style_tree, StyledTree};
use std::collections::HashMap;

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

    fn layout(&self) -> LayoutTree {
        let images = HashMap::new();
        let bgs = HashMap::new();
        let scrolls = HashMap::new();
        let ctx = LayoutContext {
            doc: &self.doc,
            styles: &self.styles,
            fonts: &self.fonts,
            images: &images,
            background_images: &bgs,
            viewport_width: 800.0,
            viewport_height: 600.0,
            scroll_offsets: &scrolls,
            page_scroll: (0.0, 0.0),
        };
        layout(&ctx)
    }

    /// Border box of the element with `id`.
    fn rect(&self, tree: &LayoutTree, id: &str) -> Rect {
        let node = self.doc.element_by_id(id).unwrap_or_else(|| panic!("no #{id}"));
        fn find(b: &LayoutBox, n: usize) -> Option<&LayoutBox> {
            if b.node == Some(n) && b.kind != BoxKind::Text && b.pseudo.is_none() {
                return Some(b);
            }
            b.children.iter().find_map(|c| find(c, n))
        }
        find(&tree.root, node).unwrap_or_else(|| panic!("no box for #{id}\n{}", tree.dump())).rect
    }
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

macro_rules! assert_px {
    ($a:expr, $b:expr) => {
        assert!(close($a, $b), "{} = {} (expected {})", stringify!($a), $a, $b)
    };
    ($a:expr, $b:expr, $tree:expr) => {
        assert!(close($a, $b), "{} = {} (expected {})\n{}", stringify!($a), $a, $b, $tree.dump())
    };
}

const RESET: &str = "html, body { margin: 0; padding: 0; } div { display: block; }";

#[test]
fn sibling_margins_collapse_with_mixed_signs() {
    // Max of the positives plus min of the negatives, not pairwise.
    let fx = Fx::new(
        "<div id=a style='height:10px;margin-bottom:10px'></div><div id=e style='margin:-5px 0 8px'></div><div id=b style='height:10px'></div>",
        RESET,
    );
    let t = fx.layout();
    // Adjoining: 10, -5, 8 (empty #e collapses through) → 10 - 5 = 5.
    assert_px!(fx.rect(&t, "b").y, 15.0, t);
}

#[test]
fn empty_block_collapses_through_with_children() {
    let fx = Fx::new(
        "<!DOCTYPE html><div id=a style='height:10px;margin-bottom:48px'></div><div class=empty><div></div></div><div id=b style='height:10px;margin-top:20px'></div>",
        &format!("{RESET} .empty {{ margin: 75px; height: 10%; }} .empty div {{ margin: 0 24px -72px 48px; }}"),
    );
    let t = fx.layout();
    // 48, 75, 75, 0, -72, 20 all adjoin → 75 - 72 = 3.
    assert_px!(fx.rect(&t, "b").y, 13.0, t);
}

#[test]
fn percentage_height_in_auto_parent_is_auto() {
    let fx = Fx::new(
        "<!DOCTYPE html><div id=p><div id=c style='height:50%'><div style='height:30px'></div></div></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "c").h, 30.0, t);
    // ...but resolves against a definite parent height.
    let fx = Fx::new("<div style='height:200px'><div id=c style='height:50%'></div></div>", RESET);
    let t = fx.layout();
    assert_px!(fx.rect(&t, "c").h, 100.0, t);
}

#[test]
fn parent_and_first_child_margins_collapse_unless_separated() {
    let fx = Fx::new(
        "<div id=p style='margin-top:10px'><div id=c style='margin-top:30px;height:5px'></div></div>\
         <div id=q style='margin-top:10px;padding-top:1px'><div id=d style='margin-top:30px;height:5px'></div></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "p").y, 30.0, t);
    assert_px!(fx.rect(&t, "c").y, 30.0, t);
    // Parent bottom margin (0) collapses with the child's (0): p ends at 35.
    let q = fx.rect(&t, "q");
    assert_px!(q.y, 45.0, t);
    assert_px!(fx.rect(&t, "d").y, 45.0 + 1.0 + 30.0, t);
}

#[test]
fn last_child_bottom_margin_collapses_through_parent() {
    let fx = Fx::new(
        "<div id=p><div style='height:5px;margin-bottom:20px'></div></div><div id=n style='margin-top:-5px'></div><div id=m style='height:1px'></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "p").h, 5.0, t);
    // 20 and -5 collapse → 15.
    assert_px!(fx.rect(&t, "m").y, 20.0, t);
}

#[test]
fn bfc_root_does_not_collapse_with_children() {
    let fx = Fx::new(
        "<div id=p style='overflow:hidden'><div id=c style='margin-top:20px;height:5px'></div></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "p").y, 0.0, t);
    assert_px!(fx.rect(&t, "c").y, 20.0, t);
    assert_px!(fx.rect(&t, "p").h, 25.0, t);
}

#[test]
fn negative_clearance_acid2_smile() {
    // The Acid2 "nose / empty / smile" sequence: the float is placed after
    // the previous sibling's margin, the empty block's margins collapse
    // through, and the cleared block's border edge sits on the float's
    // bottom margin edge (clearance is negative).
    let css = format!(
        "{RESET} body {{ font-size: 12px }} .forehead {{ margin: 4em; height: 1em }} \
         .nose {{ float: left; margin: -2em 2em -1em; height: 3em; width: 2em; border-bottom: 1em solid }} \
         .empty {{ margin: 6.25em; height: 10%; }} .empty div {{ margin: 0 2em -6em 4em; }} \
         .smile {{ margin: 5em 3em; clear: both; }} .smile div {{ margin-top: 0.25em; height: 2em }}"
    );
    let fx = Fx::new(
        "<!DOCTYPE html><div style='border-top:12px solid'><div class=forehead id=f></div><div class=nose id=n></div><div class=empty><div></div></div><div class=smile id=s><div id=sd></div></div></div>",
        &css,
    );
    let t = fx.layout();
    let f = fx.rect(&t, "f");
    assert_px!(f.y, 12.0 + 48.0, t);
    let n = fx.rect(&t, "n");
    // Float margin-box top = forehead bottom + 4em; border box 2em higher.
    assert_px!(n.y, f.bottom() + 48.0 - 24.0, t);
    let s = fx.rect(&t, "s");
    // Float margin-box bottom = border bottom - 1em.
    assert_px!(s.y, n.bottom() - 12.0, t);
    assert_px!(fx.rect(&t, "sd").y, s.y, t);
}

// ------------------------------------------------------------------ tables

#[test]
fn acid2_list_as_table_lays_cells_out_horizontally() {
    let css = format!(
        "{RESET} body {{ font-size: 12px }} ul {{ display: table; padding: 0; margin: 0; background: red; list-style: disc }} \
         ul li {{ padding: 0; margin: 0; }} \
         ul li.first-part {{ display: table-cell; height: 1em; width: 1em; background: black; }} \
         ul li.second-part {{ display: table; height: 1em; width: 1em; background: black; }} \
         ul li.third-part {{ display: table-cell; height: 0.5em; width: 1em; background: black; }} \
         ul li.fourth-part {{ list-style: none; height: 1em; width: 1em; background: black; }}"
    );
    let fx = Fx::new(
        "<ul id=ul>\n <li id=a class=first-part></li>\n <li id=b class=second-part></li>\n <li id=c class=third-part></li>\n <li id=d class=fourth-part></li>\n</ul>",
        &css,
    );
    let t = fx.layout();
    let ul = fx.rect(&t, "ul");
    assert_px!(ul.w, 48.0, t);
    assert_px!(ul.h, 12.0, t);
    for (id, x) in [("a", 0.0), ("b", 12.0), ("c", 24.0), ("d", 36.0)] {
        let r = fx.rect(&t, id);
        assert_px!(r.x, x, t);
        assert_px!(r.y, 0.0, t);
        assert_px!(r.h, if id == "c" { 12.0 } else { 12.0 }, t);
    }
}

#[test]
fn colspan_rowspan_and_border_spacing() {
    let fx = Fx::new(
        "<table style='border-spacing:4px 2px'><tr><td id=a colspan=2><div style='width:50px;height:10px'></div></td><td id=b rowspan=2><div style='width:20px;height:40px'></div></td></tr>\
         <tr><td id=c><div style='width:10px;height:10px'></div></td><td id=d><div style='width:30px;height:10px'></div></td></tr></table>",
        &format!("{RESET} td {{ padding: 0 }} table {{ box-sizing: content-box }}"),
    );
    let t = fx.layout();
    let (a, b, c, d) = (fx.rect(&t, "a"), fx.rect(&t, "b"), fx.rect(&t, "c"), fx.rect(&t, "d"));
    assert_px!(c.x, 4.0, t);
    assert_px!(d.x, c.right() + 4.0, t);
    assert_px!(a.x, 4.0, t);
    assert_px!(a.right(), d.right(), t);
    assert_px!(a.y, 2.0, t);
    assert_px!(c.y, a.bottom() + 2.0, t);
    assert_px!(b.x, a.right() + 4.0, t);
    // The row-spanning cell covers both rows (and makes them tall enough).
    assert_px!(b.y, 2.0, t);
    assert_px!(b.bottom(), c.bottom(), t);
    assert!(b.h >= 40.0);
    assert!(a.w >= 50.0 - 0.01, "{}", t.dump());
}

#[test]
fn collapsed_borders_share_grid_lines() {
    let fx = Fx::new(
        "<table id=t><tr><td id=a>x</td><td id=b>y</td></tr></table>",
        &format!("{RESET} table {{ border-collapse: collapse; border: 4px solid black; padding: 10px }} td {{ border: 2px solid red; padding: 0; width: 20px }}"),
    );
    let t = fx.layout();
    let (tb, a, b) = (fx.rect(&t, "t"), fx.rect(&t, "a"), fx.rect(&t, "b"));
    // Table border 4px wins at the outer edge: 2px outside the cells.
    assert_px!(a.x - tb.x, 2.0, t);
    // Cells touch: no spacing, the line between them is shared.
    assert_px!(b.x, a.right(), t);
    // Table padding is ignored in the collapsing model.
    assert_px!(a.y - tb.y, 2.0, t);
}

#[test]
fn fixed_table_layout_uses_first_row() {
    let fx = Fx::new(
        "<table style='table-layout:fixed;width:300px'><tr><td id=a style='width:100px'>x</td><td id=b>a-very-long-unbreakable-word-that-would-widen-an-auto-column-a-lot-more-than-two-hundred-pixels</td></tr></table>",
        &format!("{RESET} table {{ border-spacing: 0 }} td {{ padding: 0 }}"),
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "a").w, 100.0, t);
    assert_px!(fx.rect(&t, "b").w, 200.0, t);
}

#[test]
fn captions_sit_outside_the_table_box() {
    let fx = Fx::new(
        "<table id=t><caption id=c>Cap</caption><tr><td id=a style='height:20px'>x</td></tr></table><table id=u><caption id=d style='caption-side:bottom'>Bottom</caption><tr><td id=e>x</td></tr></table>",
        &format!("{RESET} table {{ border: 3px solid; margin: 5px }} td {{ padding: 0 }}"),
    );
    let t = fx.layout();
    let (c, a) = (fx.rect(&t, "c"), fx.rect(&t, "a"));
    assert!(c.h > 0.0);
    // The wrapper carries the margins; the caption is above the table box.
    assert_px!(c.y, 5.0, t);
    fn find(b: &LayoutBox) -> Option<&LayoutBox> {
        if b.formatting == crate::tree::Formatting::Table {
            return Some(b);
        }
        b.children.iter().find_map(find)
    }
    let table_box = find(&t.root).unwrap().rect;
    assert_px!(table_box.y, c.bottom(), t);
    assert!(a.y >= table_box.y + 3.0);
    let (d, e) = (fx.rect(&t, "d"), fx.rect(&t, "e"));
    assert!(d.y > e.bottom(), "bottom caption below the cells\n{}", t.dump());
}

#[test]
fn a_collapsed_table_with_a_caption_applies_its_margins_once() {
    // A thumbnail of an encyclopedia: the figure is the table, and its
    // picture makes an anonymous cell.
    for side in ["top", "bottom"] {
        for float in ["none", "right"] {
            let fx = Fx::new(
                "<div id=box><figure id=f><b id=picture></b><figcaption id=c>Cap</figcaption></figure></div>",
                &format!(
                    "{RESET} #box {{ width: 600px }} b {{ display: block; width: 200px; height: 50px }}
                     figure {{ display: table; border-collapse: collapse; margin: 8px 0 20px 22px; float: {float} }}
                     figcaption {{ display: table-caption; caption-side: {side}; height: 20px }}"
                ),
            );
            let t = fx.layout();
            let (picture, caption) = (fx.rect(&t, "picture"), fx.rect(&t, "c"));
            let left = if float == "right" { 400.0 } else { 22.0 };
            assert_px!(picture.x, left, t);
            assert_px!(caption.x, left, t);
            let (first, second, height) = if side == "top" { (caption, picture, 20.0) } else { (picture, caption, 50.0) };
            assert_px!(second.y - first.y, height, t);
        }
    }
}

#[test]
fn a_collapsed_table_with_a_caption_leaves_its_effects_to_the_wrapper() {
    for rows in ["<tr><td>x</td></tr>", ""] {
        let fx = Fx::new(
            &format!("<table id=t><caption>Cap</caption>{rows}</table>"),
            &format!("{RESET} table {{ border-collapse: collapse; opacity: .5; position: relative; left: 10px; transform: translate(5px); z-index: 2 }}"),
        );
        let t = fx.layout();
        fn walk<'t>(b: &'t LayoutBox, node: Option<usize>, out: &mut Vec<&'t LayoutBox>) {
            if b.node == node {
                out.push(b);
            }
            b.children.iter().for_each(|c| walk(c, node, out));
        }
        let mut boxes = Vec::new();
        walk(&t.root, fx.doc.element_by_id("t"), &mut boxes);
        assert_eq!(boxes.len(), 2, "the wrapper and the table\n{}", t.dump());
        assert_eq!(boxes.iter().filter(|b| b.style.opacity != 1.0).count(), 1, "{}", t.dump());
        assert_eq!(boxes.iter().filter(|b| !b.style.transform.is_empty()).count(), 1, "{}", t.dump());
        assert_eq!(boxes.iter().filter(|b| b.style.z_index.is_some()).count(), 1, "{}", t.dump());
    }
}

#[test]
fn caption_min_content_sets_the_table_width_floor() {
    let fx = Fx::new(
        r#"<table>
             <caption><span style='width:50px'></span> <span style='width:30px'></span></caption>
             <tr><td id=auto_cell></td></tr>
           </table>
           <table style='width:20px;max-width:40px;border:3px solid'>
             <caption style='width:100px;box-sizing:border-box;padding:5px;margin:0 7px'>
               <div style='width:200px'></div>
             </caption>
             <tr><td id=fixed_cell></td></tr>
           </table>
           <table id=empty style='border:4px solid'>
             <caption><div style='width:100px'></div></caption>
           </table>
           <table style='width:200px'>
             <caption id=percent_caption style='width:50%'><div style='width:200px'></div></caption>
             <tr><td id=wide_cell></td></tr>
           </table>"#,
        &format!("{RESET} table {{ border-spacing: 0 }} td {{ padding: 0 }} caption span {{ display: inline-block }}"),
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "auto_cell").w, 50.0, t);
    assert_px!(fx.rect(&t, "fixed_cell").w, 108.0, t);
    assert_px!(fx.rect(&t, "empty").w, 100.0, t);
    assert_px!(fx.rect(&t, "percent_caption").w, 100.0, t);
    assert_px!(fx.rect(&t, "wide_cell").w, 200.0, t);
}

#[test]
fn saturated_table_percentages_use_available_width_in_block_layout() {
    let fx = Fx::new(
        r#"<div class=container>
             <table id=block_table><tr><td class=percent><div></div></td><td class=auto><div></div></td></tr></table>
             <table id=captioned_table><caption>Caption</caption>
               <tr><td class=percent><div></div></td><td class=auto><div></div></td></tr>
             </table>
             <table id=empty_auto_column><tr><td class=percent><div></div></td><td></td></tr></table>
           </div>
           <div class=container>
             <table id=float_table style='float:left'>
               <tr><td class=percent><div></div></td><td class=auto><div></div></td></tr>
             </table>
           </div>
           <div class=container style='display:flex;clear:both'>
             <table id=flex_table style='flex:0 0 auto'>
               <tr><td class=percent><div></div></td><td class=auto><div></div></td></tr>
             </table>
           </div>"#,
        &format!("{RESET} .container {{ width:590px }} table {{ border-spacing:10px }} td {{ padding:0 }} .percent {{ width:100% }} .percent div {{ width:30px }} .auto div {{ width:100px }}"),
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "block_table").w, 590.0, t);
    assert_px!(fx.rect(&t, "captioned_table").w, 590.0, t);
    assert_px!(fx.rect(&t, "float_table").w, 590.0, t);
    assert_px!(fx.rect(&t, "flex_table").w, 160.0, t);
    assert_px!(fx.rect(&t, "empty_auto_column").w, 60.0, t);
}

#[test]
fn vertical_align_in_cells() {
    let fx = Fx::new(
        "<table><tr><td id=tall style='height:100px'></td><td id=top style='vertical-align:top'><div id=t1 style='height:10px'></div></td>\
         <td style='vertical-align:middle'><div id=m1 style='height:10px'></div></td><td style='vertical-align:bottom'><div id=b1 style='height:10px'></div></td></tr></table>",
        &format!("{RESET} table {{ border-spacing: 0 }} td {{ padding: 0; width: 10px }}"),
    );
    let t = fx.layout();
    let tall = fx.rect(&t, "tall");
    assert_px!(tall.h, 100.0, t);
    assert_px!(fx.rect(&t, "t1").y, tall.y, t);
    assert_px!(fx.rect(&t, "m1").y, tall.y + 45.0, t);
    assert_px!(fx.rect(&t, "b1").y, tall.y + 90.0, t);
}

#[test]
fn misparented_cells_get_anonymous_table() {
    let fx = Fx::new(
        "<div id=p><div id=a style='display:table-cell;width:30px'>A</div>  <div id=b style='display:table-cell;width:40px'>B</div></div>",
        RESET,
    );
    let t = fx.layout();
    let (a, b) = (fx.rect(&t, "a"), fx.rect(&t, "b"));
    assert_px!(a.y, b.y, t);
    assert_px!(b.x, a.right(), t);
}

#[test]
fn table_height_is_shared_by_rows_and_is_a_minimum() {
    let fx = Fx::new(
        "<table style='height:100px'><tr><td id=a>x</td></tr><tr><td id=b>y</td></tr></table>",
        &format!("{RESET} table {{ border-spacing: 0; box-sizing: content-box }} td {{ padding: 0 }}"),
    );
    let t = fx.layout();
    let (a, b) = (fx.rect(&t, "a"), fx.rect(&t, "b"));
    assert_px!(a.h + b.h, 100.0, t);
    assert_px!(b.y, a.bottom(), t);
}

#[test]
fn inline_table_flows_inline() {
    let fx = Fx::new(
        "<div>before <span id=it style='display:inline-table'><span style='display:table-cell'>c1</span><span style='display:table-cell'>c2</span></span> after</div>",
        RESET,
    );
    let t = fx.layout();
    let it = fx.rect(&t, "it");
    assert!(it.x > 10.0, "{}", t.dump());
    assert!(it.w > 10.0);
}

#[test]
fn clearfix_div_contains_floats() {
    let fx = Fx::new(
        "<div id=p><div style='float:left;width:50px;height:80px'></div><div id=c style='clear:both'></div></div><div id=n style='height:5px'></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "p").h, 80.0, t);
    assert_px!(fx.rect(&t, "n").y, 80.0, t);
}

#[test]
fn min_height_parent_keeps_child_bottom_margin_inside() {
    let fx = Fx::new(
        "<div id=p style='min-height:50px'><div style='height:10px;margin-bottom:30px'></div></div><div id=n style='height:5px'></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "p").h, 50.0, t);
    assert_px!(fx.rect(&t, "n").y, 50.0, t);
}

#[test]
fn whitespace_only_block_collapses_through() {
    let fx = Fx::new(
        "<div style='height:10px;margin-bottom:20px'></div><div id=e style='margin:15px 0'>   </div><div id=n style='height:5px;margin-top:10px'></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "n").y, 30.0, t);
}

#[test]
fn fixed_box_paints_in_tree_order_with_positioned_siblings() {
    // Acid2's `p.bad`: a fixed box earlier in the tree is covered by a
    // later absolutely positioned one (same stacking level).
    let fx = Fx::new(
        "<div style='position:fixed;top:0;left:0;width:50px;height:50px;background:#f00'></div><div style='position:absolute;top:0;left:0;width:50px;height:50px;background:#0f0'></div>",
        RESET,
    );
    let images = HashMap::new();
    let bgs = HashMap::new();
    let scrolls = HashMap::new();
    let ctx = LayoutContext {
        doc: &fx.doc,
        styles: &fx.styles,
        fonts: &fx.fonts,
        images: &images,
        background_images: &bgs,
        viewport_width: 800.0,
        viewport_height: 600.0,
        scroll_offsets: &scrolls,
        page_scroll: (0.0, 0.0),
    };
    let t = layout(&ctx);
    let list = crate::build_display_list(&t, &ctx);
    let pos = |c: rabbithole_gfx::Color| {
        list.items
            .iter()
            .position(|i| matches!(i, crate::DisplayItem::Rect { color, .. } if *color == c))
            .expect("rect")
    };
    let red = pos(rabbithole_gfx::Color::rgb(255, 0, 0));
    let green = pos(rabbithole_gfx::Color::rgb(0, 255, 0));
    assert!(red < green, "fixed box must paint below the later positioned box");
    let fixed = list.items.iter().position(|i| matches!(i, crate::DisplayItem::PushFixed)).expect("fixed scope");
    assert!(fixed < red);
}

/// `::first-letter` wraps the first letter and its punctuation, inside a
/// nested block, in an inline box (or a float when floated).
#[test]
fn first_letter_wraps_letter_in_nested_block() {
    use crate::tree::{Flow, InlineItem};
    let fx = Fx::new("<div id=d><p id=p>  \"Txy</p></div>", "div::first-letter { font-size: 40px } p { margin: 0 }");
    let tree = fx.layout();
    let node = fx.doc.element_by_id("p").unwrap();
    fn find(b: &LayoutBox, n: usize) -> Option<&LayoutBox> {
        if b.node == Some(n) && b.kind == BoxKind::Block {
            return Some(b);
        }
        b.children.iter().find_map(|c| find(c, n))
    }
    let p = find(&tree.root, node).unwrap();
    let texts: Vec<(String, f32)> = p.items.iter().filter_map(|i| match i {
        InlineItem::Text { text, style, .. } => Some((text.to_string(), style.font_size)),
        _ => None,
    }).collect();
    assert!(texts.iter().any(|(t, s)| t == "\"T" && *s == 40.0), "{texts:?}");
    assert!(texts.iter().any(|(t, s)| t == "xy" && *s == 16.0), "{texts:?}");

    let fx = Fx::new("<div id=d>Drop cap</div>", "div::first-letter { float: left; font-size: 50px }");
    let tree = fx.layout();
    let node = fx.doc.element_by_id("d").unwrap();
    let d = find(&tree.root, node).unwrap();
    assert!(d.children.iter().any(|c| c.flow == Flow::FloatLeft && c.rect.h > 40.0), "{}", tree.dump());
}

/// Percentage `top` against an indefinite containing block height is
/// `auto`; against a definite one it resolves.
#[test]
fn relative_percent_top_needs_definite_height() {
    let fx = Fx::new(
        "<div style='min-height:100px'><div id=a style='height:10px;position:relative;top:50%'></div></div>\
         <div style='height:100px'><div id=b style='height:10px;position:relative;top:50%'></div></div>",
        "body { margin: 0 }",
    );
    let tree = fx.layout();
    assert!(close(fx.rect(&tree, "a").y, 0.0));
    assert!(close(fx.rect(&tree, "b").y, 150.0));
}

/// A block inside a relatively positioned inline moves with it.
#[test]
fn block_in_relative_inline_is_offset() {
    let fx = Fx::new("<div style='height:100px'><span style='position:relative;left:30px;top:20px'><div id=b style='height:10px'></div></span></div>", "body { margin: 0 }");
    let tree = fx.layout();
    let r = fx.rect(&tree, "b");
    assert!(close(r.x, 30.0) && close(r.y, 20.0), "{r:?}");
}

fn box_of<'t>(fx: &Fx, tree: &'t LayoutTree, id: &str) -> &'t LayoutBox {
    let node = fx.doc.element_by_id(id).unwrap();
    fn find(b: &LayoutBox, n: usize) -> Option<&LayoutBox> {
        if b.node == Some(n) && b.kind != BoxKind::Text && b.pseudo.is_none() {
            return Some(b);
        }
        b.children.iter().find_map(|c| find(c, n))
    }
    find(&tree.root, node).unwrap()
}

/// Column-group borders take part in collapsed border resolution.
#[test]
fn collapsed_borders_include_column_groups() {
    let fx = Fx::new(
        "<table style='border-collapse:collapse'><colgroup style='border:4px solid green'><col><col></colgroup><tr><td id=a>x</td><td id=b>y</td></tr></table>",
        "",
    );
    let tree = fx.layout();
    let a = box_of(&fx, &tree, "a");
    assert!(a.style.border_width.left > 0.0 && a.style.border_width.top > 0.0, "{:?}", a.style.border_width);
    // No border between the two columns of the group.
    assert_eq!(a.style.border_width.right, 0.0);
}

/// A table with an auto width goes beside a float, narrowed to the space
/// left; an atomic inline starting a line clears floats over its height.
#[test]
fn tables_and_atomics_beside_floats() {
    let fx = Fx::new(
        "<div style='width:300px'><div style='float:left;width:100px;height:50px'></div>\
         <table id=t style='border-spacing:0'><tr><td style='padding:0'><span style='display:inline-block;width:150px;height:10px'></span> <span style='display:inline-block;width:150px;height:10px'></span></td></tr></table></div>",
        "body { margin: 0 }",
    );
    let tree = fx.layout();
    let t = fx.rect(&tree, "t");
    assert!(close(t.x, 100.0) && t.w <= 200.01, "{t:?}");

    let fx = Fx::new(
        "<div style='width:400px'><div style='float:left;clear:left;width:50px;height:75px'></div><div style='float:left;clear:left;width:100px;height:75px'></div>\
         <span style='display:inline-block;vertical-align:top;width:200px;height:50px'></span><span id=s style='display:inline-block;vertical-align:top;width:200px;height:50px'></span></div>",
        "body { margin: 0 }",
    );
    let tree = fx.layout();
    let s = fx.rect(&tree, "s");
    assert!(close(s.x, 100.0) && close(s.y, 50.0), "{s:?}");
}

/// An absolutely positioned table between two insets keeps its
/// shrink-to-fit width.
#[test]
fn absolute_table_between_insets_shrinks_to_fit() {
    let fx = Fx::new(
        "<div style='position:relative;width:400px;height:100px'><table id=t style='position:absolute;left:1px;right:1px;border-spacing:0'><tr><td style='padding:0'><div style='width:50px;height:10px'></div></td></tr></table></div>",
        "body { margin: 0 }",
    );
    let tree = fx.layout();
    let t = fx.rect(&tree, "t");
    assert!(close(t.x, 1.0) && close(t.w, 50.0), "{t:?}");
}

/// `::first-line` colors the text of the first formatted line only.
#[test]
fn first_line_color_applies_to_first_line() {
    use crate::tree::FragmentKind;
    let fx = Fx::new(
        "<div id=d style='width:60px'><p id=p>aaa bbb ccc ddd eee fff</p></div>",
        "body { margin: 0 } p { margin: 0; color: rgb(255, 0, 0) } div::first-line { color: rgb(0, 128, 0) }",
    );
    let tree = fx.layout();
    let p = box_of(&fx, &tree, "p");
    assert!(p.lines.len() > 1);
    let colors = |i: usize| -> Vec<rabbithole_gfx::Color> {
        p.lines[i].fragments.iter().filter_map(|f| match &f.kind { FragmentKind::Text { color, .. } => Some(*color), _ => None }).collect()
    };
    // The paragraph sets its own color: the div's first line does not
    // override it.
    assert!(colors(0).iter().all(|c| *c == rabbithole_gfx::Color::rgb(255, 0, 0)));

    let fx = Fx::new(
        "<p id=p style='width:60px'>aaa bbb ccc ddd eee fff</p>",
        "body { margin: 0 } p { margin: 0; color: rgb(255, 0, 0) } p::first-line { color: rgb(0, 128, 0) }",
    );
    let tree = fx.layout();
    let p = box_of(&fx, &tree, "p");
    let first: Vec<_> = p.lines[0].fragments.iter().filter_map(|f| match &f.kind { FragmentKind::Text { color, .. } => Some(*color), _ => None }).collect();
    let second: Vec<_> = p.lines[1].fragments.iter().filter_map(|f| match &f.kind { FragmentKind::Text { color, .. } => Some(*color), _ => None }).collect();
    assert!(!first.is_empty() && first.iter().all(|c| *c == rabbithole_gfx::Color::rgb(0, 128, 0)));
    assert!(second.iter().all(|c| *c == rabbithole_gfx::Color::rgb(255, 0, 0)));
}

/// An auto width between two insets limited by max-width is recomputed
/// as specified: auto margins then center the box (CSS 2.1 §10.4).
#[test]
fn absolute_max_width_between_insets_centers_with_auto_margins() {
    let fx = Fx::new(
        "<div style='position:relative;width:400px;height:100px'><div id=a style='position:absolute;left:0;right:0;max-width:100px;margin:0 auto;height:10px'></div></div>",
        "body { margin: 0 }",
    );
    let tree = fx.layout();
    let a = fx.rect(&tree, "a");
    assert!(close(a.x, 150.0) && close(a.w, 100.0), "{a:?}");
}

#[test]
fn inline_box_fragments_exclude_margins_and_preceding_space() {
    let fx = Fx::new(r#"<body><p><span id=a style="margin-left:50px;margin-right:30px;background:red">x</span> <span id=b style="background:black">y</span></p></body>"#, "");
    let t = fx.layout();
    let boxes: Vec<Rect> = t.root.children[0].children[0].lines[0]
        .fragments
        .iter()
        .filter(|f| matches!(f.kind, crate::tree::FragmentKind::InlineBox { .. }))
        .map(|f| f.rect)
        .collect();
    let texts: Vec<Rect> = t.root.children[0].children[0].lines[0]
        .fragments
        .iter()
        .filter(|f| matches!(f.kind, crate::tree::FragmentKind::Text { .. }))
        .map(|f| f.rect)
        .collect();
    assert_eq!(boxes.len(), 2, "{}", t.dump());
    // The first box starts after its left margin, at its text.
    assert!(close(boxes[0].x, 58.0) && close(boxes[0].right(), texts[0].right()), "{}", t.dump());
    // The second starts at its own text, after the right margin and the space.
    let y = texts.last().unwrap();
    assert!(close(boxes[1].x, y.x) && close(boxes[1].right(), y.right()), "{}", t.dump());
    assert!(boxes[1].x > boxes[0].right() + 30.0, "{}", t.dump());
}

#[test]
fn table_height_goes_to_rows_without_specified_height() {
    let fx = Fx::new(
        "<table id=t><tr><td id=a>x</td><td>x</td></tr><tr><td id=b>x</td><td>x</td></tr></table>",
        "body { margin: 0 } table { height: 100px; border-collapse: collapse } td { padding: 0 } tr:first-child td { height: 30px }",
    );
    let t = fx.layout();
    let (a, b) = (fx.rect(&t, "a"), fx.rect(&t, "b"));
    assert!(close(a.h, 30.0), "{a:?}");
    assert!(close(b.h, 70.0), "{b:?}");
}

#[test]
fn empty_list_item_is_one_marker_line_tall() {
    let fx = Fx::new("<ul><li id=a></li><li id=b style='list-style:none'></li></ul>", "body { margin: 0 } li { line-height: 20px }");
    let t = fx.layout();
    assert!(close(fx.rect(&t, "a").h, 20.0), "{}", t.dump());
    assert!(close(fx.rect(&t, "b").h, 0.0), "{}", t.dump());
}

#[test]
fn empty_list_item_marker_sits_beside_a_float() {
    let fx = Fx::new(
        "<div style='float: left; width: 100px; height: 100px'></div><div id=a style='display: list-item; list-style: square'></div>",
        "body { margin: 0 }",
    );
    let t = fx.layout();
    fn find(b: &LayoutBox, n: usize) -> Option<&LayoutBox> {
        if b.node == Some(n) && b.kind == BoxKind::Block {
            return Some(b);
        }
        b.children.iter().find_map(|c| find(c, n))
    }
    let a = find(&t.root, fx.doc.element_by_id("a").unwrap()).expect("box");
    let m = a.marker.as_ref().expect("marker");
    assert!(m.x + m.width <= 100.0 && m.x + m.width > 80.0, "{} {}", m.x, m.width);
}

#[test]
fn calc_margins_resolve_against_zero_in_content_sizes() {
    let fx = Fx::new("<div id=a><div style='margin-left: calc(10% + 100px)'></div></div>", "body { margin: 0 } #a { width: min-content; height: 10px }");
    let t = fx.layout();
    assert!(close(fx.rect(&t, "a").w, 100.0), "{}", t.dump());
}

#[test]
fn percentage_height_replaced_in_anonymous_block_sizes_max_content() {
    let fx = Fx::new(
        "<div id=f><div id=i><div></div><canvas width=400 height=400 style='height:100%'></canvas></div></div>",
        "body { margin: 0 } #f { display: flex; flex-direction: column } #i { width: max-content; height: 200px }",
    );
    let t = fx.layout();
    assert!(close(fx.rect(&t, "i").w, 200.0), "{}", t.dump());
}

#[test]
fn border_box_replaced_heights_keep_the_ratio() {
    let fx = Fx::new(
        "<img id=a width=100 height=100><img id=b width=100 height=100>",
        "body { margin: 0 } img { box-sizing: border-box; padding-bottom: 30px; width: auto; height: auto } #a { max-height: 100px } #b { height: 100px }",
    );
    let t = fx.layout();
    let (a, b) = (fx.rect(&t, "a"), fx.rect(&t, "b"));
    assert!(close(a.w, 70.0) && close(a.h, 100.0), "{a:?}");
    assert!(close(b.w, 70.0) && close(b.h, 100.0), "{b:?}");
}

#[test]
fn layout_and_paint_containment_contain_absolute_boxes() {
    for c in ["layout", "paint", "content"] {
        let fx = Fx::new("<div id=c><div id=a></div></div>", &format!("body {{ margin: 0 }} #c {{ contain: {c}; width: 100px; height: 100px; margin: 50px }} #a {{ position: absolute; right: 0; bottom: 0; width: 10px; height: 10px }}"));
        let t = fx.layout();
        let a = fx.rect(&t, "a");
        assert!(close(a.x, 140.0) && close(a.y, 140.0), "{c}: {a:?}");
    }
}

#[test]
fn empty_inline_with_padding_makes_a_line() {
    let fx = Fx::new("<div id=a><span style='padding: 10px'></span></div><div id=b><span></span></div>", "body { margin: 0 } div { line-height: 20px }");
    let t = fx.layout();
    assert!(close(fx.rect(&t, "a").h, 20.0), "{}", t.dump());
    assert!(close(fx.rect(&t, "b").h, 0.0), "{}", t.dump());
}

#[test]
fn inline_box_start_edge_wraps_with_its_content() {
    let fx = Fx::new("<div><span style='font-size: 16px'>aa <span id=s style='border-left: 20px solid'>b</span></span></div>", "body { margin: 0 } div { width: 40px; font: 16px monospace }");
    let t = fx.layout();
    let lines = &t.root.children[0].children[0].lines;
    assert_eq!(lines.len(), 2, "{}", t.dump());
    let boxes = |l: usize| lines[l].fragments.iter().filter(|f| matches!(&f.kind, crate::tree::FragmentKind::InlineBox { style, .. } if style.border_width.left > 0.0)).map(|f| f.rect).collect::<Vec<_>>();
    // The bordered box starts on the second line, at its start.
    assert!(boxes(0).is_empty(), "{}", t.dump());
    assert!(boxes(1).iter().any(|r| close(r.x, 0.0)), "{}", t.dump());
}

#[test]
fn stretched_table_item_shares_its_height_with_captions() {
    let fx = Fx::new(
        "<div id=f><table id=t><caption style='height: 10px'></caption><tr><td id=c></td></tr></table></div>",
        "body { margin: 0 } #f { display: flex; width: 100px; height: 100px } table { border-spacing: 0; flex-grow: 1 } td { padding: 0 }",
    );
    let t = fx.layout();
    assert!(close(fx.rect(&t, "c").h, 90.0), "{}", t.dump());
}

#[test]
fn body_keeps_its_overflow_when_the_root_does_not_propagate_it() {
    let clips = |css: &str| {
        let fx = Fx::new("<body><div></div></body>", css);
        let t = fx.layout();
        t.root.children.iter().find(|c| c.node == fx.doc.body()).map(|b| b.clips).unwrap()
    };
    assert!(clips("html { overflow: hidden } body { overflow: hidden }"));
    assert!(!clips("body { overflow: hidden }"));
}

#[test]
fn word_too_wide_beside_a_float_moves_below_it() {
    let fx = Fx::new("<div id=c><div id=f></div><span id=w>xxxxxxxx</span></div>", "body { margin: 0 } #c { width: 100px; font: 20px monospace } #f { float: left; width: 30px; height: 10px }");
    let t = fx.layout();
    let line = &t.root.children[0].children[0];
    let text_y = line.children.iter().chain(std::iter::once(line)).flat_map(|b| b.lines.iter()).flat_map(|l| l.fragments.iter()).filter(|f| matches!(f.kind, crate::tree::FragmentKind::Text { .. })).map(|f| (f.rect.x, f.rect.y)).next().unwrap();
    assert!(text_y.1 >= 10.0 - 0.01 && close(text_y.0, 0.0), "{text_y:?} {}", t.dump());
}

#[test]
fn border_box_aspect_ratio_relates_border_boxes() {
    let fx = Fx::new("<img id=a width=20 height=50 style='width: auto; max-height: 20px'><img id=b width=20 height=50 style='width: 50px; height: auto'>", "body { margin: 0 } img { box-sizing: border-box; border: 20px solid blue; aspect-ratio: 2 / 1 }");
    let t = fx.layout();
    let (a, b) = (fx.rect(&t, "a"), fx.rect(&t, "b"));
    assert!(close(a.w, 80.0) && close(a.h, 40.0), "{a:?}");
    assert!(close(b.w, 50.0) && close(b.h, 40.0), "{b:?}");
}

#[test]
fn intrinsic_min_width_beats_a_fixed_width() {
    let fx = Fx::new("<div id=a style='width: 10px; min-width: fit-content(100px); height: 10px'><div style='display:inline-block;width:60px'></div> <div style='display:inline-block;width:60px'></div></div><div id=b style='width: fit-content'><div id=c style='min-width: fit-content; width: 10px'><span style='display:inline-block;width:50px'></span><span style='display:inline-block;width:50px'></span></div></div>", "body { margin: 0 }");
    let t = fx.layout();
    assert!(close(fx.rect(&t, "a").w, 100.0), "{}", t.dump());
    assert!(close(fx.rect(&t, "b").w, 100.0) && close(fx.rect(&t, "c").w, 100.0), "{}", t.dump());
}

#[test]
fn first_line_color_reaches_currentcolor_of_inline_boxes() {
    let fx = Fx::new("<div><span>a<br>b</span></div>", "div { color: red } div::first-line { color: lime } span { background-color: currentColor; border: 1px solid currentColor }");
    let t = fx.layout();
    let div = &t.root.children[0].children[0];
    let bg = |l: usize| div.lines[l].fragments.iter().find_map(|f| match &f.kind { crate::tree::FragmentKind::InlineBox { style, .. } => Some((style.background_color, style.border_color.top)), _ => None }).unwrap();
    let lime = rabbithole_gfx::Color::rgb(0, 255, 0);
    assert_eq!(bg(0), (lime, lime), "{}", t.dump());
    assert_eq!(bg(1).0, rabbithole_gfx::Color::rgb(255, 0, 0));
}

#[test]
fn cloned_inline_boxes_get_their_edges_on_every_line() {
    let fx = Fx::new("<div><span style='border: 5px solid; box-decoration-break: clone'>a<br>b</span></div>", "body { margin: 0 }");
    let t = fx.layout();
    let div = &t.root.children[0].children[0];
    for l in 0..2 {
        let edges = div.lines[l].fragments.iter().find_map(|f| match &f.kind { crate::tree::FragmentKind::InlineBox { left_edge, right_edge, .. } => Some((*left_edge, *right_edge, f.rect.x)), _ => None }).unwrap();
        assert!(edges.0 && edges.1 && close(edges.2, 0.0), "line {l}: {edges:?} {}", t.dump());
    }
}

#[test]
fn cloned_inline_padding_widens_every_line_and_sliced_does_not() {
    let width = |css: &str| {
        let fx = Fx::new("<div><span>a<br>b</span></div>", &format!("body {{ margin: 0 }} span {{ padding: 0 10px; background: red; {css} }}"));
        let t = fx.layout();
        let div = &t.root.children[0].children[0];
        (0..2).map(|l| div.lines[l].fragments.iter().find_map(|f| match &f.kind { crate::tree::FragmentKind::InlineBox { .. } => Some(f.rect.w), _ => None }).unwrap()).collect::<Vec<_>>()
    };
    let sliced = width("");
    let cloned = width("box-decoration-break: clone");
    let webkit = width("-webkit-box-decoration-break: clone");
    assert!(close(cloned[0] - sliced[0], 10.0) && close(cloned[1] - sliced[1], 10.0), "{sliced:?} {cloned:?}");
    assert_eq!(cloned, webkit);
}

#[test]
fn cloned_inline_breaks_lines_with_its_end_edge_reserved() {
    let lines = |css: &str| {
        let fx = Fx::new("<div id=d><span>aaa bbb ccc ddd</span></div>", &format!("body {{ margin: 0 }} #d {{ width: 200px }} span {{ border-right: 150px solid blue; {css} }}"));
        let t = fx.layout();
        box_of(&fx, &t, "d").lines.iter().map(|line| {
            use crate::tree::FragmentKind;
            let (border, end) = line.fragments.iter().find_map(|f| match &f.kind {
                FragmentKind::InlineBox { right_edge, .. } => Some((f.rect.right(), *right_edge)),
                _ => None,
            }).unwrap();
            let text = line.fragments.iter().rev().find(|f| matches!(f.kind, FragmentKind::Text { .. })).unwrap();
            assert!(close(border - text.rect.right(), if end { 150. } else { 0. }), "{css}: {}", t.dump());
            end
        }).collect::<Vec<_>>()
    };
    // A sliced border travels with the final word, while every cloned
    // fragment contributes its own border.
    assert_eq!(lines(""), [false, true]);
    let cloned = lines("box-decoration-break: clone");
    assert!(cloned.len() > 1 && cloned.iter().all(|edge| *edge));
    assert_eq!(lines("white-space: nowrap"), [true]);
    assert_eq!(lines("white-space: nowrap; box-decoration-break: clone"), [true]);
}

#[test]
fn first_line_background_wraps_the_first_line() {
    let fx = Fx::new("<div id=d style='width:60px'>aaa bbb ccc ddd</div>", "body { margin: 0 } div::first-line { background: rgb(255, 192, 203) }");
    let t = fx.layout();
    let d = box_of(&fx, &t, "d");
    assert!(d.lines.len() > 1, "{}", t.dump());
    let bg = |l: usize| d.lines[l].fragments.iter().find_map(|f| match &f.kind { crate::tree::FragmentKind::InlineBox { style, .. } => Some((style.background_color, f.rect)), _ => None });
    let (color, rect) = bg(0).expect("a first-line background");
    assert_eq!(color, rabbithole_gfx::Color::rgb(255, 192, 203));
    assert!(rect.w > 0.0 && rect.h > 0.0, "{rect:?}");
    assert!(bg(1).is_none());
}

#[test]
fn ltr_text_ending_in_a_neutral_reorders_in_rtl_paragraphs() {
    let fx = Fx::new("<div id=d dir=rtl style='width:300px;text-align:left'>abc.</div>", "body { margin: 0 }");
    let t = fx.layout();
    let d = box_of(&fx, &t, "d");
    let texts: Vec<(String, f32)> = d.lines[0].fragments.iter().filter_map(|f| match &f.kind { crate::tree::FragmentKind::Text { text, .. } => Some((text.trim_start_matches(['\u{202D}', '\u{202E}']).to_string(), f.rect.x)), _ => None }).collect();
    let dot = texts.iter().find(|(s, _)| s == ".").expect("the period apart");
    let abc = texts.iter().find(|(s, _)| s == "abc").expect("the letters apart");
    assert!(dot.1 < abc.1, "{texts:?}");
}

#[test]
fn vertical_align_does_not_move_a_blocks_own_text() {
    let fx = Fx::new("<div id=a style='vertical-align: 30px'>x</div><div id=b>x</div>", "body { margin: 0 }");
    let t = fx.layout();
    assert!(close(fx.rect(&t, "a").h, fx.rect(&t, "b").h), "{}", t.dump());
}

#[test]
fn collapsed_flex_items_are_struts() {
    // The collapsed item takes no main size (nor gaps) but keeps its line
    // as tall as it.
    let fx = Fx::new(
        "<div id=f style='display:flex;gap:10px;align-items:flex-start'><div id=a style='width:20px;height:10px'></div><div id=c style='visibility:collapse;width:30px;height:40px'></div><div id=b style='width:20px;height:10px'></div></div>",
        "body { margin: 0 }",
    );
    let t = fx.layout();
    assert!(close(fx.rect(&t, "b").x, 30.0), "{}", t.dump());
    assert!(close(fx.rect(&t, "f").h, 40.0), "{}", t.dump());
}

#[test]
fn clearance_separates_margin_from_adjoining_float() {
    // The cleared box's large margin must not pull the adjoining float down.
    let fx = Fx::new(
        "<div id=w><div><div id=f style='float:left;width:100px;height:50px'></div><div id=c style='margin-top:400px;clear:left;height:50px'></div></div></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "f").y, 0.0, t);
    assert_px!(fx.rect(&t, "c").y, 50.0, t);
}

#[test]
fn new_context_not_fitting_beside_float_separates_margin() {
    let fx = Fx::new(
        "<div id=w style='width:200px;overflow:hidden'><div><div><div id=f style='float:left;width:200px;height:150px'></div></div>\
         <div id=c style='margin-top:500px;overflow:hidden;width:200px;height:10px'></div></div></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "f").y, 0.0, t);
    assert_px!(fx.rect(&t, "c").y, 150.0, t);
}

#[test]
fn text_fields_stretch_in_column_flex_and_grid_unless_sized_by_the_author() {
    let fx = Fx::new(
        "<div id=f><input id=a><input id=b style='width:50px;box-sizing:border-box'><textarea id=c></textarea></div><div id=g><input id=d></div>",
        "body { margin: 0 } #f { display: flex; flex-direction: column; width: 300px } #g { display: grid; width: 300px }",
    );
    let t = fx.layout();
    assert!(close(fx.rect(&t, "a").w, 300.0), "{}", t.dump());
    assert!(close(fx.rect(&t, "b").w, 50.0), "{}", t.dump());
    assert!(close(fx.rect(&t, "c").w, 300.0), "{}", t.dump());
    assert!(close(fx.rect(&t, "d").w, 300.0), "{}", t.dump());
}

#[test]
fn absolute_box_in_empty_relative_inline_starts_at_its_static_position() {
    let fx = Fx::new(
        "<div style='margin-top:40px'><span style='position:relative'><span id=c style='position:absolute;top:0;left:0;width:50px;height:50px'></span></span></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "c").y, 40.0, t);
}

#[test]
fn float_with_definite_height_wraps_a_percent_height_replaced_ratio() {
    // The image's `height: 100%` contributes through the auto-height block
    // as 100px, so the shrink-to-fit float is 100px wide (CSS Sizing 3 §5.2.1).
    let fx = Fx::new(
        "<div id=f style='float:left;height:100px'><div><canvas width=10 height=10 style='height:100%'></canvas></div></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "f").w, 100.0, t);
}

#[test]
fn fit_content_length_width_contributes_its_clamped_size() {
    // `fit-content(100px)` over two 60px atoms: clamp(60, 100, 120) = 100.
    let fx = Fx::new(
        "<div id=o style='float:left;width:min-content'><div style='width:fit-content(100px)'><span style='display:inline-block;width:60px'></span> <span style='display:inline-block;width:60px'></span></div></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "o").w, 100.0, t);
}

#[test]
fn replaced_min_width_and_max_height_violations_follow_the_css21_table() {
    // 100x50 natural size, min-width 150 and max-height 30: both limits
    // win (w < min-width, h > max-height).
    let fx = Fx::new("<canvas id=c width=100 height=50 style='min-width:150px;max-height:30px'></canvas>", RESET);
    let t = fx.layout();
    assert_px!(fx.rect(&t, "c").w, 150.0, t);
    assert_px!(fx.rect(&t, "c").h, 30.0, t);
}

#[test]
fn quirks_percentage_height_resolves_through_auto_height_blocks() {
    // No doctype: the image's `height: 100%` skips the auto-height float and
    // block and resolves against the 100px container.
    let fx = Fx::new(
        "<div style='height:100px'><div style='float:left'><div><canvas id=c width=10 height=10 style='height:100%'></canvas></div></div></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "c").h, 100.0, t);
    // Standards mode keeps the percentage indefinite (auto height).
    let fx = Fx::new(
        "<!DOCTYPE html><div style='height:100px'><div style='float:left'><div><canvas id=c width=10 height=10 style='height:100%'></canvas></div></div></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "c").h, 10.0, t);
}

#[test]
fn quirks_body_fills_the_viewport() {
    let fx = Fx::new("<body style='margin:10px'><div id=d style='height:50%'></div></body>", RESET);
    let t = fx.layout();
    assert_px!(fx.rect(&t, "d").h, 290.0, t);
}

#[test]
fn percentage_padding_of_zero_width_does_not_stop_margin_collapsing() {
    // The stretched box is 0px wide, so its child's `padding-top: 100%` is
    // zero and the child's margins collapse through it.
    let fx = Fx::new(
        "<!DOCTYPE html><div style='height:10px'></div><div id=a style='width:100px'><div style='width:stretch;padding-left:150px'><div style='padding-top:100%;margin-bottom:30px'></div></div></div><div id=b style='height:10px'></div>",
        RESET,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "b").y, 40.0, t);
}

#[test]
fn fixed_table_calc_widths_are_auto_and_excess_skips_percentages() {
    // A `calc()` column width counts as auto in a fixed table.
    let fx = Fx::new(
        "<table style='width:200px;table-layout:fixed;border-spacing:0'><col style='width:calc(20% + 80px)'><tr><td id=a></td><td id=b></td></tr></table>",
        &format!("{RESET} td {{ padding: 0 }} table {{ box-sizing: content-box }}"),
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "a").w, 100.0, t);
    assert_px!(fx.rect(&t, "b").w, 100.0, t);
    // Excess width goes to the non-percentage columns only.
    let fx = Fx::new(
        "<table style='width:300px;table-layout:fixed;border-spacing:0'><tr><td id=a style='width:20px'></td><td id=b style='width:10px'></td><td id=c style='width:10%'></td></tr></table>",
        &format!("{RESET} td {{ padding: 0 }} table {{ box-sizing: content-box }}"),
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "a").w, 180.0, t);
    assert_px!(fx.rect(&t, "b").w, 90.0, t);
    assert_px!(fx.rect(&t, "c").w, 30.0, t);
}

#[test]
fn max_height_cannot_shrink_a_table_under_its_contents() {
    let fx = Fx::new(
        "<table id=t style='max-height:0;border-spacing:0'><tr><td style='padding:0'><div style='width:5px;height:5px'></div></td></tr></table>",
        &format!("{RESET} table {{ box-sizing: content-box }}"),
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "t").h, 5.0, t);
}

#[test]
fn th_is_centred_unless_the_parent_aligns_otherwise() {
    let fx = Fx::new(
        "<table><tr id=r1><th id=a>A</th></tr></table><table style='text-align:end'><tr><th id=b>A</th></tr></table><table style='text-align:left'><tr><th id=c>A</th></tr></table><table><tr><th id=d style='text-align:inherit'>A</th></tr></table>",
        RESET,
    );
    let al = |id: &str| fx.styles.get(fx.doc.element_by_id(id).unwrap()).unwrap().text_align;
    use rabbithole_style::TextAlign;
    assert_eq!(al("a"), TextAlign::Center);
    assert_eq!(al("b"), TextAlign::End);
    assert_eq!(al("c"), TextAlign::Left);
    assert_eq!(al("d"), TextAlign::Start);
}

#[test]
fn a_cell_width_is_not_its_minimum_content_width() {
    let css = format!("{RESET} td {{ padding: 0 }} table {{ border-spacing: 0 }}");
    // The table is squeezed to its minimum: the cell shrinks to its contents.
    let fx = Fx::new("<table style='width:1px'><tr><td id=a style='width:50px'><div style='width:10px'></div></td></tr></table>", &css);
    let t = fx.layout();
    assert_px!(fx.rect(&t, "a").w, 10.0, t);
    // Contents wider than the width win; the cell is as wide as they are.
    let fx = Fx::new("<table><tr><td id=a style='width:200px'><div style='width:50px'></div><div style='width:250px'></div></td></tr></table>", &css);
    let t = fx.layout();
    assert_px!(fx.rect(&t, "a").w, 250.0, t);
    // With room, the width is honoured.
    let fx = Fx::new("<table><tr><td id=a style='width:200px'><div style='width:50px'></div></td></tr></table>", &css);
    let t = fx.layout();
    assert_px!(fx.rect(&t, "a").w, 200.0, t);
}

#[test]
fn quirks_cell_height_includes_padding_and_border() {
    let cell = "<table style='border-spacing:0'><tr><td id=a style='height:100px;padding:20px;box-sizing:content-box;width:50px'></td></tr></table>";
    // Standards mode: a content-box height.
    let fx = Fx::new(&format!("<!DOCTYPE html>{cell}"), RESET);
    let t = fx.layout();
    assert_px!(fx.rect(&t, "a").h, 140.0, t);
    // Quirks mode (no doctype): the border box's height; the width is not.
    let fx = Fx::new(cell, RESET);
    let t = fx.layout();
    assert_px!(fx.rect(&t, "a").h, 100.0, t);
    assert_px!(fx.rect(&t, "a").w, 90.0, t);
}

#[test]
fn a_cell_max_width_still_clamps_its_declared_width() {
    let css = format!("{RESET} td {{ padding: 0 }} table {{ border-collapse: collapse }}");
    let fx = Fx::new(
        "<!DOCTYPE html><table style='width:100px;height:20px'><tr><td>&nbsp;</td><td id=a style='width:50px;max-width:1px'>&nbsp;</td></tr></table>",
        &css,
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "a").w, 1.0, t);
}

#[test]
fn a_spanning_cell_widens_columns_with_declared_widths_in_proportion() {
    let fx = Fx::new(
        "<!DOCTYPE html><table style='border-spacing:0'><col style='width:10px'><col style='width:20px'><tr><td id=a style='width:1px'></td><td style='width:2px'></td></tr><tr><td colspan=2 style='width:51px'></td></tr></table>",
        &format!("{RESET} td {{ padding: 0 }}"),
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "a").w, 17.0, t);
}

#[test]
fn wide_contents_of_a_spanning_cell_do_not_widen_declared_columns() {
    let fx = Fx::new(
        "<!DOCTYPE html><table style='border-spacing:0'><col style='width:50px'><col style='width:50px'><tr><td>50</td><td>50</td></tr><tr><td id=a colspan=2><div style='display:inline-block;width:50px'>a</div> <div style='display:inline-block;width:50px'>b</div> <div style='display:inline-block;width:50px'>c</div> <div style='display:inline-block;width:50px'>d</div></td></tr></table>",
        &format!("{RESET} td {{ padding: 0 }}"),
    );
    let t = fx.layout();
    assert_px!(fx.rect(&t, "a").w, 100.0, t);
}

#[test]
fn calc_size_with_a_calc_basis_is_not_auto() {
    let fx = Fx::new("<!DOCTYPE html><table id=t style='width:calc-size(calc(10px + 100%), size)'><tr><td></td></tr></table>", RESET);
    let w = fx.styles.get(fx.doc.element_by_id("t").unwrap()).unwrap().width;
    assert!(!w.is_auto(), "{w:?}");
}

#[test]
fn calc_size_uses_intrinsic_replaced_sizes_on_both_axes() {
    let fx = Fx::new(
        "<!doctype html><div id=shrink><img id=a width=60 height=20></div>
        <div id=minimum><img id=g width=60 height=20></div>
        <img id=b width=60 height=20><img id=c width=60 height=20>
        <img id=d width=60 height=20><img id=e width=60 height=20><img id=f width=60 height=20>",
        "body { margin: 0 }
         img { display: block; width: auto; height: auto }
         #shrink { width: max-content }
         #minimum { width: min-content }
         #g { width: calc-size(max-content, size * 2) }
         #a { width: calc-size(calc-size(min-content, size * 2), size + 5px) }
         #b { height: calc-size(auto, size + 5px) }
         #c { width: calc-size(max-content, size * 2); box-sizing: border-box; padding: 0 6px }
         #d { width: calc-size(auto, size / 2); height: 60px }
         #e { width: calc-size(any, 30px); height: calc-size(40px, size + 5px) }
         #f { width: calc-size(auto, size * 3); height: calc-size(auto, size * 2) }",
    );
    let t = fx.layout();
    for (id, w, h) in [
        ("a", 125.0, 125.0 / 3.0),
        ("b", 75.0, 25.0),
        ("c", 144.0, 44.0),
        ("d", 90.0, 60.0),
        ("e", 30.0, 45.0),
        ("f", 180.0, 40.0),
    ] {
        let r = fx.rect(&t, id);
        assert!(close(r.w, w) && close(r.h, h), "{id}: {r:?}");
    }
    assert!(close(fx.rect(&t, "shrink").w, 125.0), "{}", t.dump());
    assert!(close(fx.rect(&t, "minimum").w, 120.0), "{}", t.dump());
}

/// CSS Values 5 calc-size(): a shrink-to-fit container sees the calc-size()
/// width of its child, and a calc-size() min/max-width limits the box with
/// the box's content size as `size`, in the box-sizing box.
#[test]
fn calc_size_widths_contribute_to_shrink_to_fit_and_limit_the_box() {
    let css = "body { margin: 0 } #c { display: inline-block; font-size: 20px }
        #t { display: inline-block; height: 123px; border-style: solid; border-width: 20px 1px 20px 3px;
             padding: 20px 3px 20px 5px; margin: 20px 2px 20px 1px }
        #k { height: 20px; width: 7px }";
    let cases = [
        ("width: calc-size(auto, size * 2)", 29.0, 26.0),
        ("width: calc-size(auto, size * 2); box-sizing: border-box", 41.0, 38.0),
        ("width: calc-size(min-content, size * 2)", 29.0, 26.0),
        ("width: calc-size(fit-content, size * 2); box-sizing: border-box", 41.0, 38.0),
        ("width: calc-size(11px, size * 2)", 37.0, 34.0),
        ("width: calc-size(11px, size * 2); box-sizing: border-box", 25.0, 22.0),
        ("min-width: calc-size(min-content, size * 2)", 29.0, 26.0),
        ("min-width: calc-size(max-content, size * 2); box-sizing: border-box", 41.0, 38.0),
        ("width: 200px; max-width: calc-size(max-content, size * 2)", 29.0, 26.0),
        ("width: 200px; max-width: calc-size(min-content, size * 2); box-sizing: border-box", 41.0, 38.0),
    ];
    for (style, container, target) in cases {
        let html = format!("<!DOCTYPE html><div id=c><div id=t style='{style}'><div id=k></div></div></div>");
        let fx = Fx::new(&html, &format!("{RESET} {css}"));
        let t = fx.layout();
        let (c, tg) = (fx.rect(&t, "c"), fx.rect(&t, "t"));
        assert!(close(tg.w, target) && close(c.w, container), "{style}: container {} target {}", c.w, tg.w);
    }
}

#[test]
fn calc_size_auto_basis_follows_the_aspect_ratio_width() {
    // The `auto` basis is the width an auto width would have: 50px through the 1/2 ratio.
    let fx = Fx::new(
        "<!DOCTYPE html><div id=a style='aspect-ratio: 1/2; height: 100px; width: calc-size(auto, size + 50px)'></div>
         <div id=b style='aspect-ratio: 1/2; height: 100px; width: calc-size(auto, size + 50px); box-sizing: border-box; padding: 0 10px'></div>",
        RESET,
    );
    let t = fx.layout();
    assert!(close(fx.rect(&t, "a").w, 100.0), "{}", t.dump());
    assert!(close(fx.rect(&t, "b").w, 100.0), "{}", t.dump());
}

#[test]
fn calc_size_min_size_of_a_flex_item_uses_the_content_minimum() {
    // The automatic minimum is 80px, 100px through calc-size() (CSS Values 5 calc-size()).
    let fx = Fx::new(
        "<!DOCTYPE html>
         <div style='display:flex;width:0;height:100px'><div id=r style='min-width: calc-size(auto, size + 20px)'><div style='width:80px;height:10px'></div></div></div>
         <div style='display:flex;flex-direction:column;width:100px;height:0'><div id=c style='min-height: calc-size(auto, size + 20px)'><div style='height:80px'></div></div></div>",
        RESET,
    );
    let t = fx.layout();
    assert!(close(fx.rect(&t, "r").w, 100.0), "{}", t.dump());
    assert!(close(fx.rect(&t, "c").h, 100.0), "{}", t.dump());
}

#[test]
fn calc_size_min_and_max_height_use_the_content_height() {
    let fx = Fx::new(
        "<!DOCTYPE html>
         <div id=a style='min-height: calc-size(auto, size + 20px)'><div style='height:80px'></div></div>
         <div id=b style='max-height: calc-size(max-content, size / 2)'><div style='height:80px'></div></div>",
        RESET,
    );
    let t = fx.layout();
    assert!(close(fx.rect(&t, "a").h, 100.0), "{}", t.dump());
    assert!(close(fx.rect(&t, "b").h, 40.0), "{}", t.dump());
}

#[test]
fn calc_size_auto_height_follows_the_aspect_ratio_height() {
    // The `auto` basis of a height is 50px through the 2/1 ratio.
    let fx = Fx::new(
        "<!DOCTYPE html><div id=a style='aspect-ratio: 2/1; width: 100px; height: calc-size(auto, size + 50px)'></div>",
        RESET,
    );
    let t = fx.layout();
    assert!(close(fx.rect(&t, "a").h, 100.0), "{}", t.dump());
}

#[test]
fn calc_size_auto_minimum_and_maximum_widths_do_not_limit_a_block() {
    // `auto` is no minimum outside flex items (so size is 0) and max-width has no auto at all.
    let fx = Fx::new(
        "<!DOCTYPE html><div id=a style='width: 100px; min-width: calc-size(auto, size + 20px)'></div>
         <div id=b style='width: 100px; max-width: calc-size(auto, size / 2)'></div>",
        RESET,
    );
    let t = fx.layout();
    assert!(close(fx.rect(&t, "a").w, 100.0), "{}", t.dump());
    assert!(close(fx.rect(&t, "b").w, 100.0), "{}", t.dump());
}

#[test]
fn calc_size_max_height_limits_a_definite_height_by_the_content_height() {
    // size is the contents' height (7px), not the 200px height.
    let fx = Fx::new(
        "<!DOCTYPE html><div id=a style='height: 200px; max-height: calc-size(min-content, size * 2)'><div style='height:7px'></div></div>",
        RESET,
    );
    let t = fx.layout();
    assert!(close(fx.rect(&t, "a").h, 14.0), "{}", t.dump());
}

#[test]
fn calc_size_auto_minimum_of_an_aspect_ratio_box_is_its_content_minimum() {
    // The ratio gives 50px, the automatic minimum is the 150px contents: 150 - 50 = 100px.
    let fx = Fx::new(
        "<!DOCTYPE html><div id=a style='aspect-ratio: 1/2; height: 100px; min-width: calc-size(auto, size - 50px)'><div style='width:150px'></div></div>",
        RESET,
    );
    let t = fx.layout();
    assert!(close(fx.rect(&t, "a").w, 100.0), "{}", t.dump());
}

/// An automatic `calc-size()` stretches where an automatic size does: grid
/// and flex items, and boxes between two insets (what browsers show for the
/// usual `width: calc-size(auto, size)` of an animated panel).
#[test]
fn automatic_calc_sizes_stretch_like_automatic_sizes() {
    let css = "body { margin: 0; width: 400px } section { height: 60px; width: 400px; position: relative } .g { display: grid } .f { display: flex }
        .c { display: flex; flex-direction: column } i { display: block; font-style: normal } b { display: block; width: 19px; height: 20px } .a { position: absolute; inset: 0 }";
    let cases = [
        ("g", "", "width: calc-size(auto, size)", [0.0, 0.0, 400.0, 60.0]),
        ("g", "", "width: calc-size(auto, size - 10px)", [0.0, 0.0, 390.0, 60.0]),
        ("g", "", "width: calc-size(auto, size - 10px); padding: 0 5px", [0.0, 0.0, 390.0, 60.0]),
        ("g", "", "width: calc-size(auto, size); max-width: 50px", [0.0, 0.0, 50.0, 60.0]),
        ("g", "", "width: calc-size(max-content, size)", [0.0, 0.0, 19.0, 60.0]),
        ("g", "", "width: calc-size(stretch, size); justify-self: end", [0.0, 0.0, 400.0, 60.0]),
        ("g", "", "width: calc-size(fit-content, size + 5px)", [0.0, 0.0, 24.0, 60.0]),
        ("g", "", "height: calc-size(auto, size)", [0.0, 0.0, 400.0, 60.0]),
        ("g", "", "height: calc-size(auto, size / 2)", [0.0, 0.0, 400.0, 30.0]),
        ("g", "", "width: calc-size(auto, size); justify-self: end; align-self: end", [381.0, 40.0, 19.0, 20.0]),
        ("f", "", "width: calc-size(auto, size)", [0.0, 0.0, 19.0, 60.0]),
        ("f", "", "height: calc-size(auto, size)", [0.0, 0.0, 19.0, 60.0]),
        ("f", "", "height: calc-size(auto, size - 10px)", [0.0, 0.0, 19.0, 50.0]),
        ("c", "", "width: calc-size(auto, size)", [0.0, 0.0, 400.0, 20.0]),
        ("c", "", "width: calc-size(auto, size - 10px)", [0.0, 0.0, 390.0, 20.0]),
        ("c", "", "width: calc-size(auto, size); align-self: center", [190.5, 0.0, 19.0, 20.0]),
        ("c", "", "height: calc-size(auto, size)", [0.0, 0.0, 400.0, 20.0]),
        ("", "a", "width: calc-size(auto, size)", [0.0, 0.0, 400.0, 60.0]),
        ("", "a", "height: calc-size(auto, size)", [0.0, 0.0, 400.0, 60.0]),
        ("", "a", "width: calc-size(auto, size - 10px); height: calc-size(auto, size / 2)", [0.0, 0.0, 390.0, 30.0]),
    ];
    for (outer, inner, style, want) in cases {
        let extra = if style.contains("padding") { "; box-sizing: border-box" } else { "" };
        let html = format!("<!DOCTYPE html><section class='{outer}'><i id=t class='{inner}' style='{style}{extra}'><b></b></i></section>");
        let fx = Fx::new(&html, &format!("{RESET} {css}"));
        let r = fx.rect(&fx.layout(), "t");
        assert!(close(r.x, want[0]) && close(r.y, want[1]) && close(r.w, want[2]) && close(r.h, want[3]), ".{outer} {style}: {r:?}, not {want:?}");
    }
}

/// A heading with tight tracking fits the box that its own width gives.
#[test]
fn negative_letter_spacing_does_not_cut_a_text_that_fits() {
    let css = "span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; letter-spacing: -.8px; font-size: 32px }
        section { display: flex; width: 320px } p { display: inline-block; margin: 0; letter-spacing: -.8px }";
    let fx = Fx::new("<!DOCTYPE html><section><span id=s>react</span><b>x</b></section><p id=p>react react</p>", &format!("{RESET} {css}"));
    let t = fx.layout();
    let dump = t.dump();
    assert!(dump.contains("react") && !dump.contains('\u{2026}'), "{dump}");
    assert!(fx.rect(&t, "p").h < 30.0, "one line: {dump}");
}

/// A relative offset in percent of an automatic height is `auto`; which flex
/// and grid items have a definite height is CSS Flexbox 1 §9.8. (The offsets
/// are those of Chrome.)
#[test]
fn relative_percentages_in_flex_and_grid_items_need_a_definite_height() {
    let (inside, itself) = ("<div><p id=t></p></div>", "<p id=t></p>");
    for (container, inner, offset) in [
        // Items across a row: definite when stretched or sized.
        ("display:flex", inside, 10.0),
        ("display:flex;height:200px", inside, 100.0),
        ("display:flex;min-height:200px", inside, 100.0),
        ("display:flex;align-items:flex-start", inside, 0.0),
        ("display:flex;align-items:center;height:200px", inside, 0.0),
        ("display:flex;height:200px", "<div style='margin:auto 0'><p id=t></p></div>", 0.0),
        ("display:flex;height:200px", "<div style='height:100%;align-self:center'><p id=t></p></div>", 100.0),
        // Along a column: with the container, or by the flex basis.
        ("display:flex;flex-direction:column", inside, 0.0),
        ("display:flex;flex-direction:column;height:200px", inside, 10.0),
        ("display:flex;flex-direction:column;min-height:200px", "<div style='flex:1'><p id=t></p></div>", 0.0),
        ("display:flex;flex-direction:column;height:200px", "<div style='flex:1'><p id=t></p></div>", 100.0),
        ("display:flex;flex-direction:column", "<div style='flex-basis:60px'><p id=t></p></div>", 30.0),
        ("display:flex;flex-direction:column", "<div style='height:100%'><p id=t></p></div>", 0.0),
        ("display:flex", "<div style='display:flex;flex-direction:column'><div><p id=t></p></div></div>", 10.0),
        // The items' own offsets are of the container's height.
        ("display:flex", itself, 0.0),
        ("display:flex;height:200px", itself, 100.0),
        ("display:flex;flex-direction:column;min-height:200px", itself, 0.0),
        // Grid areas are definite.
        ("display:grid", itself, 10.0),
        ("display:grid", inside, 10.0),
        ("display:grid;align-items:start;height:200px", inside, 0.0),
        ("display:grid", "<div style='height:100%'><p id=t></p></div>", 10.0),
    ] {
        let top = |top: &str| {
            let css = format!("body {{ margin: 0 }} p {{ margin: 0; width: 20px; height: 20px; position: relative; top: {top} }}");
            let fx = Fx::new(&format!("<div style='{container}'>{inner}</div>"), &css);
            let tree = fx.layout();
            fx.rect(&tree, "t").y
        };
        assert_eq!(top("50%") - top("0"), offset, "{container} {inner}");
    }
}
