//! Multi-column layout: column geometry, balancing, breaks, spanners and
//! fragments.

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
    fn new(html: &str) -> Fx {
        let doc = rabbithole_html::parse(&format!("<!DOCTYPE html>{html}"));
        let env = MediaEnv { width: 800.0, height: 600.0, screen: true, scripting: true };
        let styles = style_tree(&doc, &[parse_stylesheet("body { margin: 0 }")], &env);
        Fx { doc, styles, fonts: FontContext::new() }
    }

    fn layout(&self) -> LayoutTree {
        let (images, bgs, scrolls) = (HashMap::new(), HashMap::new(), HashMap::new());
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

    fn relayout(&self, prev: LayoutTree, dirty: rabbithole_dom::NodeId) -> LayoutTree {
        let damage = crate::LayoutDamage { full: false, dirty: [dirty].into_iter().collect() };
        let (images, bgs, scrolls) = (HashMap::new(), HashMap::new(), HashMap::new());
        let ctx = LayoutContext {
            doc: &self.doc, styles: &self.styles, fonts: &self.fonts,
            images: &images, background_images: &bgs, scroll_offsets: &scrolls,
            viewport_width: 800., viewport_height: 600., page_scroll: (0., 0.),
        };
        crate::layout_incremental(prev, &ctx, &damage)
    }

    fn find<'t>(&self, tree: &'t LayoutTree, id: &str) -> &'t LayoutBox {
        let node = self.doc.element_by_id(id).unwrap_or_else(|| panic!("no #{id}"));
        fn find(b: &LayoutBox, n: usize) -> Option<&LayoutBox> {
            if b.node == Some(n) && b.kind != BoxKind::Text && b.pseudo.is_none() {
                return Some(b);
            }
            b.children.iter().find_map(|c| find(c, n))
        }
        find(&tree.root, node).unwrap_or_else(|| panic!("no box for #{id}\n{}", tree.dump()))
    }

    fn rect(&self, tree: &LayoutTree, id: &str) -> Rect {
        self.find(tree, id).rect
    }

    fn pieces(&self, tree: &LayoutTree, id: &str) -> Vec<Rect> {
        self.find(tree, id).col_pieces.as_ref().map(|p| p.pieces.iter().map(|p| p.rect).collect()).unwrap_or_default()
    }
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

#[test]
fn blocks_are_balanced_into_columns() {
    let fx = Fx::new(r#"<div id=mc style="columns:3; column-gap:10px; width:320px">
        <div id=a style="height:50px"></div><div id=b style="height:50px"></div><div id=c style="height:50px"></div></div>"#);
    let tree = fx.layout();
    assert!(close(fx.rect(&tree, "mc").h, 50.0), "{}", tree.dump());
    let (a, b, c) = (fx.rect(&tree, "a"), fx.rect(&tree, "b"), fx.rect(&tree, "c"));
    assert!(close(a.x, 0.0) && close(a.y, 0.0) && close(a.w, 100.0));
    assert!(close(b.x, 110.0) && close(b.y, 0.0), "{b:?}");
    assert!(close(c.x, 220.0) && close(c.y, 0.0), "{c:?}");
}

#[test]
fn a_tall_block_is_broken_into_fragments() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; column-gap:0; width:200px; height:100px; column-fill:auto">
        <div id=a style="height:150px; background:green"></div></div>"#);
    let tree = fx.layout();
    let pieces = fx.pieces(&tree, "a");
    assert_eq!(pieces.len(), 2, "{}", tree.dump());
    assert!(close(pieces[0].x, 0.0) && close(pieces[0].y, 0.0) && close(pieces[0].h, 100.0), "{pieces:?}");
    assert!(close(pieces[1].x, 100.0) && close(pieces[1].y, 0.0) && close(pieces[1].h, 50.0), "{pieces:?}");
}

#[test]
fn forced_breaks_and_rtl_columns() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; column-gap:0; width:200px; direction:rtl">
        <div id=a style="height:10px"></div><div id=b style="height:10px; break-before:column"></div></div>"#);
    let tree = fx.layout();
    let (a, b) = (fx.rect(&tree, "a"), fx.rect(&tree, "b"));
    assert!(close(a.x, 100.0) && close(b.x, 0.0) && close(b.y, 0.0), "{a:?} {b:?}");
    assert!(close(fx.rect(&tree, "mc").h, 10.0));
}

#[test]
fn spanners_separate_column_sets() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; column-gap:0; width:200px">
        <div id=a style="height:40px"></div><div id=s style="column-span:all; height:10px"></div>
        <div id=b style="height:20px"></div></div>"#);
    let tree = fx.layout();
    let s = fx.rect(&tree, "s");
    assert!(close(s.w, 200.0) && close(s.y, 20.0), "{s:?}\n{}", tree.dump());
    let b = fx.rect(&tree, "b");
    assert!(close(b.y, 30.0), "{b:?}");
    // 20 (balanced 40px) + 10 + 10 (balanced 20px).
    assert!(close(fx.rect(&tree, "mc").h, 40.0));
}

#[test]
fn column_rules_go_between_used_columns() {
    let fx = Fx::new(r#"<div id=mc style="columns:3; column-gap:10px; width:320px; column-rule:4px solid">
        <div style="height:90px"></div></div>"#);
    let tree = fx.layout();
    let rules: Vec<_> = fx.find(&tree, "mc").col_rules.as_ref().map(|r| r.iter().map(|r| r.rect).collect()).unwrap_or_default();
    assert_eq!(rules.len(), 2, "{rules:?}");
    assert!(close(rules[0].x, 103.0) && close(rules[0].w, 4.0) && close(rules[0].h, 30.0), "{rules:?}");
}

#[test]
fn grid_gap_rules_skip_spanning_items() {
    let fx = Fx::new(r#"<div id=g style="display:grid; grid-template-columns:100px 100px; grid-template-rows:50px 50px; gap:10px; column-rule:4px solid; row-rule:2px solid">
        <div style="grid-column:1/3"></div><div></div><div></div></div>"#);
    let tree = fx.layout();
    let rules: Vec<_> = fx.find(&tree, "g").col_rules.as_ref().map(|r| r.to_vec()).unwrap_or_default();
    // The column rule only runs along the second row; the row rule spans both columns.
    let col: Vec<_> = rules.iter().filter(|r| r.edge == 1).collect();
    let row: Vec<_> = rules.iter().filter(|r| r.edge == 2).collect();
    assert_eq!((col.len(), row.len()), (1, 1), "{rules:?}");
    assert!(close(col[0].rect.x, 103.0) && close(col[0].rect.h, 50.0), "{rules:?}");
    assert!(close(row[0].rect.w, 210.0) && close(row[0].rect.h, 2.0), "{rules:?}");
}

#[test]
fn flex_abspos_static_position_follows_alignment() {
    let fx = Fx::new(r#"<div style="position:relative"><div id=f style="display:flex; width:100px; height:100px; justify-content:flex-end; align-items:center">
        <div id=a style="position:absolute; width:20px; height:20px"></div></div></div>"#);
    let tree = fx.layout();
    let r = fx.rect(&tree, "a");
    assert!(close(r.x, 80.0) && close(r.y, 40.0), "{r:?}");
}

#[test]
fn a_column_flex_container_is_broken_between_its_items() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; column-gap:0; width:200px; height:100px; column-fill:auto">
        <div id=f style="display:flex; flex-direction:column"><div id=a style="height:60px"></div><div id=b style="height:80px"></div></div></div>"#);
    let tree = fx.layout();
    let pieces = fx.pieces(&tree, "f");
    assert_eq!(pieces.len(), 2, "{}", tree.dump());
    assert!(close(pieces[0].x, 0.0) && close(pieces[0].h, 100.0), "{pieces:?}");
    assert!(close(pieces[1].x, 100.0) && close(pieces[1].y, 0.0) && close(pieces[1].h, 40.0), "{pieces:?}");
    let a = fx.rect(&tree, "a");
    assert!(close(a.x, 0.0) && close(a.y, 0.0), "{a:?}");
    // (The second item starts at 60 in the first column and goes on in the second.)
    let b = fx.pieces(&tree, "b");
    assert_eq!(b.len(), 2, "{}", tree.dump());
    assert!(close(b[0].x, 0.0) && close(b[0].y, 60.0) && close(b[0].h, 40.0), "{b:?}");
    assert!(close(b[1].x, 100.0) && close(b[1].y, 0.0) && close(b[1].h, 40.0), "{b:?}");
}

#[test]
fn a_one_column_grid_is_broken_between_its_rows() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; column-gap:0; width:200px; height:100px; column-fill:auto">
        <div id=g style="display:grid"><div id=a style="height:100px"></div><div id=b style="height:50px"></div></div></div>"#);
    let tree = fx.layout();
    let b = fx.rect(&tree, "b");
    assert!(close(b.x, 100.0) && close(b.y, 0.0), "{b:?}\n{}", tree.dump());
}

#[test]
fn side_by_side_flex_items_end_in_their_own_columns() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; column-gap:0; width:200px; height:100px; column-fill:auto">
        <div id=f style="display:flex"><div id=a style="height:150px; width:20px"></div><div id=b style="height:50px; width:20px"></div></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "f"), [Rect::new(0.0, 0.0, 100.0, 100.0), Rect::new(100.0, 0.0, 100.0, 50.0)]);
    assert_eq!(fx.pieces(&tree, "a"), [Rect::new(0.0, 0.0, 20.0, 100.0), Rect::new(100.0, 0.0, 20.0, 50.0)]);
    assert_eq!(fx.rect(&tree, "b"), Rect::new(20.0, 0.0, 20.0, 50.0));
    assert!(fx.pieces(&tree, "b").is_empty());
}

#[test]
fn fragmented_auto_flex_sizes_stop_at_the_used_maximum() {
    for mode in ["horizontal-tb", "vertical-lr", "vertical-rl"] {
        for flow in ["row wrap", "column nowrap"] {
            for (sizing, expected) in [
                ("max-block-size:0", &[][..]),
                ("max-block-size:100px", &[100.][..]),
                ("max-block-size:150px", &[100., 50.][..]),
                ("max-block-size:200px", &[100., 100.][..]),
                ("max-block-size:700px", &[100., 100., 20.][..]),
                ("min-block-size:250px;max-block-size:100px", &[100., 100., 50.][..]),
                ("block-size:150px;max-block-size:700px", &[100., 50.][..]),
            ] {
                let item = "flex:none;inline-size:100px;block-size:20px";
                let fx = Fx::new(&format!(r#"<div style="columns:1;column-fill:auto;column-gap:0;inline-size:100px;block-size:100px;writing-mode:{mode}">
                    <div id=f style="display:flex;flex-flow:{flow};align-items:start;align-content:start;{sizing}">
                        <div style="{item};break-after:column"></div><div style="{item};break-after:column"></div><div id=end style="{item}"></div>
                    </div></div>"#));
                let tree = fx.layout();
                let id = fx.doc.element_by_id("f").unwrap();
                let parts = tree.fragment_rects(&fx.doc, id).unwrap_or_else(|| vec![tree.box_in_document(&fx.doc, id).unwrap().1]);
                let sizes: Vec<_> = parts.iter().map(|r| if mode == "horizontal-tb" { r.h } else { r.w }).filter(|&s| s > 0.0).collect();
                assert_eq!(sizes, expected, "{mode} {flow} {sizing}\n{}", tree.dump());
                // Overflowing items still honor their own forced breaks.
                let end = fx.rect(&tree, "end");
                assert!(close(end.x, 200.) && close(end.y, 0.), "{mode} {flow} {sizing} {end:?}");
            }
        }
    }
}

#[test]
fn fragmented_flex_limits_include_padding_and_adjust_the_next_sibling() {
    for (sizing, expected) in [("", 60.), ("box-sizing:border-box", 50.)] {
        let fx = Fx::new(&format!(r#"<div style="columns:1;column-fill:auto;column-gap:0;width:100px;height:100px">
            <div id=f style="display:flex;flex-direction:column;max-height:150px;padding:5px 0;{sizing}">
                <div style="height:20px;break-after:column"></div>
                <div style="height:20px;break-after:column"></div>
                <div id=end style="height:20px"></div>
            </div><div id=next style="height:10px"></div></div>"#));
        let tree = fx.layout();
        let parts = fx.pieces(&tree, "f");
        assert_eq!(parts, [Rect::new(0., 0., 100., 100.), Rect::new(100., 0., 100., expected)], "{sizing}\n{}", tree.dump());
        assert_eq!(fx.rect(&tree, "next"), Rect::new(100., expected, 100., 10.));
        assert_eq!(fx.rect(&tree, "end"), Rect::new(200., 0., 100., 20.));
    }
}

#[test]
fn fixed_height_flex_rows_keep_their_height_across_columns() {
    let fx = Fx::new(r#"<div style="columns:2; column-gap:0; width:200px; height:100px; column-fill:auto">
        <div id=f style="display:flex; height:150px"><div id=a style="height:140px"></div></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "f"), [Rect::new(0.0, 0.0, 100.0, 100.0), Rect::new(100.0, 0.0, 100.0, 50.0)]);
    let a = fx.pieces(&tree, "a");
    assert_eq!(a.len(), 2);
    assert!(close(a[0].h, 100.0) && close(a[1].h, 40.0));
}

#[test]
fn wrapped_flex_columns_fragment_without_reordering_their_items() {
    let fx = Fx::new(r#"<div style="columns:2; column-gap:10px; width:210px; height:100px; column-fill:auto">
        <div style="display:flex; flex-flow:column wrap; height:180px">
            <div id=a style="width:50px; height:110px"></div><div id=b style="width:50px; height:70px"></div>
            <div id=c style="width:50px; height:60px"></div><div id=d style="width:50px; height:120px"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "a"), [Rect::new(0.0, 0.0, 50.0, 100.0), Rect::new(110.0, 0.0, 50.0, 10.0)]);
    assert_eq!(fx.rect(&tree, "b"), Rect::new(110.0, 10.0, 50.0, 70.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(50.0, 0.0, 50.0, 60.0));
    assert_eq!(fx.pieces(&tree, "d"), [Rect::new(50.0, 60.0, 50.0, 40.0), Rect::new(160.0, 0.0, 50.0, 80.0)]);
}

#[test]
fn flex_and_grid_containers_that_cannot_be_split_cleanly_stay_whole() {
    let cases = [
        // a flex container with size containment
        r#"<div id=f style="display:flex; height:150px; contain:size"><div style="height:140px"></div></div>"#,
        // an item that is a multicol container
        r#"<div id=f style="display:grid"><div style="columns:2; height:60px"></div><div style="height:80px"></div></div>"#,
        // a forced break at the start propagates to the container
        r#"<div id=f style="display:flex; flex-direction:column"><div><div style="height:60px; break-before:column"></div></div><div style="height:80px"></div></div>"#,
    ];
    for c in cases {
        let fx = Fx::new(&format!(r#"<div id=mc style="columns:2; column-gap:0; width:200px; height:100px; column-fill:auto">{c}</div>"#));
        let tree = fx.layout();
        assert!(fx.pieces(&tree, "f").is_empty(), "{c}\n{}", tree.dump());
    }
}

#[test]
fn table_rows_of_one_cell_break_across_columns() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; column-gap:0; width:200px; height:100px; column-fill:auto">
        <table id=t style="border-spacing:0; width:100%"><tr><td id=c1 style="padding:0"><div style="height:70px"></div></td></tr>
        <tr><td id=c2 style="padding:0"><div id=d style="height:60px; break-inside:avoid"></div></td></tr></table></div>"#);
    let tree = fx.layout();
    let d = fx.rect(&tree, "d");
    assert!(close(d.x, 100.0) && close(d.y, 0.0), "{d:?}\n{}", tree.dump());
}

#[test]
fn table_rows_of_several_cells_stay_whole() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; column-gap:0; width:200px; height:100px; column-fill:auto">
        <table id=t style="border-spacing:0; width:100%"><tr><td style="padding:0"><div style="height:70px"></div></td><td style="padding:0"><div id=d style="height:60px"></div></td></tr></table></div>"#);
    let tree = fx.layout();
    assert!(fx.pieces(&tree, "t").is_empty(), "{}", tree.dump());
}

#[test]
fn a_box_with_height_supplies_a_break_before_its_next_sibling() {
    let fx = Fx::new(r#"<div style="columns:2; column-gap:10px; width:210px; height:200px; column-fill:auto">
        <div style="height:70px"></div><div id=next style="break-before:column; height:20px"></div>
        </div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "next"), Rect::new(110.0, 0.0, 100.0, 20.0));
}

#[test]
fn an_exact_column_end_neither_creates_a_fragment_nor_skips_a_column() {
    let fx = Fx::new(r#"<div style="columns:2; column-gap:10px; width:210px; height:200px; column-fill:auto">
        <div id=first style="height:200px"></div><div id=next style="break-before:column; height:20px"></div>
        </div>"#);
    let tree = fx.layout();
    assert!(fx.pieces(&tree, "first").is_empty(), "{}", tree.dump());
    assert_eq!(fx.rect(&tree, "first"), Rect::new(0.0, 0.0, 100.0, 200.0));
    assert_eq!(fx.rect(&tree, "next"), Rect::new(110.0, 0.0, 100.0, 20.0));
}

#[test]
fn nested_column_overflow_moves_positioned_boxes_without_growing_the_inner_box() {
    let fx = Fx::new(r#"<div style="columns:2; column-gap:0; width:200px; height:150px; column-fill:auto">
        <div id=inner style="columns:2; column-gap:0; column-fill:auto; position:relative">
            <div style="position:relative; height:300px">
                <div id=tall style="position:absolute; top:0; width:50px; height:600px"></div>
            </div>
            <div id=direct style="position:absolute; top:150px; left:0; width:100px; height:20px"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert!(fx.pieces(&tree, "inner").is_empty(), "{}", tree.dump());
    assert_eq!(fx.rect(&tree, "inner"), Rect::new(0.0, 0.0, 100.0, 150.0));
    assert_eq!(fx.rect(&tree, "direct"), Rect::new(100.0, 0.0, 100.0, 20.0));
    assert_eq!(fx.pieces(&tree, "tall"), [
        Rect::new(0.0, 0.0, 50.0, 150.0),
        Rect::new(50.0, 0.0, 50.0, 150.0),
        Rect::new(100.0, 0.0, 50.0, 150.0),
        Rect::new(150.0, 0.0, 50.0, 150.0),
    ]);
}

#[test]
fn the_inner_column_container_can_position_a_box_past_its_last_row() {
    let fx = Fx::new(r#"<div style="columns:2; column-gap:0; width:200px; height:150px; column-fill:auto">
        <div id=inner style="columns:2; column-gap:0; column-fill:auto; position:relative">
            <div id=direct style="position:absolute; top:160px; left:0; width:100px; height:20px"></div>
            <div style="height:300px"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert!(fx.pieces(&tree, "inner").is_empty(), "{}", tree.dump());
    assert_eq!(fx.rect(&tree, "direct"), Rect::new(100.0, 10.0, 100.0, 20.0));
}

#[test]
fn an_aligned_flex_item_can_force_a_break_before_its_entire_row() {
    // The aligned item starts lower and is not the first in tree order.
    // Its descendant requests a break despite the container's avoid.
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="height:25px"></div>
        <div id=f style="display:flex; flex-wrap:wrap; break-before:avoid">
            <div style="width:60px; height:50px"></div>
            <div style="align-self:end"><div id=a style="width:40px; height:20px; break-before:column"></div></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "f"), Rect::new(100.0, 0.0, 100.0, 50.0));
    assert_eq!(fx.rect(&tree, "a"), Rect::new(160.0, 30.0, 40.0, 20.0));
}

#[test]
fn each_reversed_flex_column_contributes_to_the_trailing_break() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div id=f style="display:flex; flex-flow:column-reverse wrap; height:50px">
            <div style="height:50px; width:50px; break-after:avoid"></div>
            <div id=a style="height:20px; width:50px; break-after:column"></div>
            <div style="height:30px; width:50px"></div>
        </div><div id=b style="height:10px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(50.0, 30.0, 50.0, 20.0));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 0.0, 100.0, 10.0));
}

#[test]
fn interior_breaks_do_not_propagate_to_the_edges_of_a_flex_container() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="height:25px"></div>
        <div style="display:flex; flex-wrap:wrap">
            <div id=a style="height:30px; width:100px; break-after:column"></div>
            <div id=b style="height:20px; width:100px; break-before:column"></div>
        </div><div id=c style="height:15px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(0.0, 25.0, 100.0, 30.0));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 0.0, 100.0, 20.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 20.0, 100.0, 15.0));
}

#[test]
fn an_avoided_natural_column_boundary_moves_the_preceding_sibling() {
    // At 100px there is no overflow to trigger a break, but either of
    // the two siblings can ask to keep the pair in the same column.
    for (after, before) in [("auto", "avoid"), ("avoid-column", "auto")] {
        let fx = Fx::new(&format!(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
            <div style="height:25px"></div>
            <div id=a style="height:75px; break-after:{after}"></div>
            <div style="display:flex"><div id=b style="height:25px; width:100px; break-before:{before}"></div></div></div>"#));
        let tree = fx.layout();
        assert_eq!(fx.rect(&tree, "a"), Rect::new(100.0, 0.0, 100.0, 75.0));
        assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 75.0, 100.0, 25.0));
    }
}

#[test]
fn a_balanced_column_can_grow_to_avoid_a_natural_break() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; width:200px; column-gap:0">
        <div style="height:25px"></div><div style="height:50px"></div>
        <div id=b style="height:25px; break-before:avoid"></div>
        <div id=c style="height:50px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "mc").h, 100.0);
    assert_eq!(fx.rect(&tree, "b"), Rect::new(0.0, 75.0, 100.0, 25.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 0.0, 100.0, 50.0));
}

#[test]
fn an_outside_containing_block_uses_the_fragmented_static_position() {
    // The width and height are definite. Each inset pair can independently
    // use either the containing block or the placeholder in the next column.
    let fx = Fx::new(r#"<div style="columns:2; width:210px; height:100px; column-gap:10px; column-fill:auto; position:relative">
        <div style="height:25px"></div>
        <div style="height:20px; break-before:column"></div>
        <div id=a style="position:absolute; width:20px; height:10px"></div>
        <div id=b style="position:absolute; top:5px; width:20px; height:10px"></div>
        <div id=c style="position:absolute; left:5px; width:20px; height:10px"></div>
        <div id=d style="position:absolute; left:5px; top:5px; width:20px; height:10px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(110.0, 20.0, 20.0, 10.0));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(110.0, 5.0, 20.0, 10.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(5.0, 20.0, 20.0, 10.0));
    assert_eq!(fx.rect(&tree, "d"), Rect::new(5.0, 5.0, 20.0, 10.0));
}

#[test]
fn a_placeholder_after_a_monolithic_overflow_stays_in_its_column() {
    let fx = Fx::new(r#"<div style="columns:2; width:210px; height:100px; column-gap:10px; column-fill:auto; position:relative">
        <div style="height:150px; contain:size"></div>
        <div id=a style="position:absolute; top:5px; width:20px; height:10px"></div>
        <div id=b style="height:25px"></div>
        <div id=c style="position:absolute; top:5px; width:20px; height:10px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(0.0, 5.0, 20.0, 10.0));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(110.0, 0.0, 100.0, 25.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(110.0, 5.0, 20.0, 10.0));
}

#[test]
fn a_wrapped_row_gap_is_truncated_once_for_all_of_its_items() {
    // At 80px only the first 20px of a gap larger than a column fit.
    // The aligned item starts lower and must not consume the gap again.
    let fx = Fx::new(r#"<div style="columns:2; width:210px; height:100px; column-gap:10px; column-fill:auto">
        <div id=f style="display:flex; flex-wrap:wrap; row-gap:175px">
            <div style="width:60px; height:80px"></div><div style="width:40px"></div>
            <div id=a style="width:40px; height:20px; align-self:end"></div><div id=b style="width:60px; height:50px"></div>
        </div><div id=c style="height:25px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "f"), [Rect::new(0.0, 0.0, 100.0, 100.0), Rect::new(110.0, 0.0, 100.0, 50.0)]);
    assert_eq!(fx.rect(&tree, "a"), Rect::new(110.0, 30.0, 40.0, 20.0));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(150.0, 0.0, 60.0, 50.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(110.0, 50.0, 100.0, 25.0));
}

#[test]
fn column_flex_gaps_follow_flex_order_and_keep_space_in_the_same_column() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-direction:column-reverse; gap:20px">
            <div id=c style="height:25px"></div>
            <div id=b style="height:20px"></div>
            <div id=a style="height:50px"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(0.0, 0.0, 100.0, 50.0));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(0.0, 70.0, 100.0, 20.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 0.0, 100.0, 25.0));
}

#[test]
fn a_gap_starting_at_a_column_end_is_entirely_discarded() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-direction:column; row-gap:15px">
            <div style="height:100px"></div>
            <div id=b style="height:40px; break-before:column"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 0.0, 100.0, 40.0));
}

#[test]
fn a_flex_rule_survives_only_between_rows_in_the_same_column() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div id=f style="display:flex; flex-wrap:wrap; row-gap:20px; row-rule:2px solid">
            <div style="height:90px; width:100px"></div>
            <div style="height:20px; width:100px"></div>
            <div style="height:30px; width:100px"></div>
        </div></div>"#);
    let tree = fx.layout();
    // In the flow thread the preserved rule is centred at 130px.
    let f = fx.find(&tree, "f");
    let rules = f.col_rules.as_deref().unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].rect, Rect::new(0.0, 129.0, 100.0, 2.0));
    let piece = &f.col_pieces.as_deref().unwrap().pieces[1];
    assert_eq!(rules[0].rect.translate(piece.dx, piece.dy), Rect::new(100.0, 29.0, 100.0, 2.0));
}

#[test]
fn a_forced_break_only_moves_its_own_flex_column() {
    // The first flex column overflows the declared height. Neither
    // the second one nor the box after the flex container moves.
    let fx = Fx::new(r#"<div style="columns:3; width:300px; height:100px; column-gap:0; column-fill:auto">
        <div id=f style="display:flex; flex-flow:column wrap; height:200px">
            <div id=d style="order:1; height:20px; width:50px"></div>
            <div style="height:40px; width:50px"></div>
            <div id=b style="height:100px; width:50px; break-before:column"></div>
            <div id=c style="height:60px; width:50px"></div>
            <div id=e style="order:1; height:180px; width:50px"></div>
        </div><div id=next style="height:10px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "f"), [Rect::new(0.0, 0.0, 100.0, 100.0), Rect::new(100.0, 0.0, 100.0, 100.0)]);
    assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 0.0, 50.0, 100.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(200.0, 0.0, 50.0, 60.0));
    assert_eq!(fx.rect(&tree, "d"), Rect::new(50.0, 0.0, 50.0, 20.0));
    assert_eq!(fx.pieces(&tree, "e"), [Rect::new(50.0, 20.0, 50.0, 80.0), Rect::new(150.0, 0.0, 50.0, 100.0)]);
    assert_eq!(fx.rect(&tree, "next"), Rect::new(200.0, 0.0, 100.0, 10.0));
}

#[test]
fn avoiding_a_break_in_the_second_flex_column_cannot_rewind_the_first() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-flow:column wrap; height:200px">
            <div id=a style="height:200px; width:50px"></div>
            <div style="height:50px; width:50px"></div>
            <div id=b style="height:50px; width:50px; break-after:avoid"></div>
            <div id=c style="height:50px; width:50px"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "a"), [Rect::new(0.0, 0.0, 50.0, 100.0), Rect::new(100.0, 0.0, 50.0, 100.0)]);
    assert_eq!(fx.rect(&tree, "b"), Rect::new(150.0, 0.0, 50.0, 50.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(150.0, 50.0, 50.0, 50.0));
}

#[test]
fn a_leading_flex_break_is_consumed_once_even_with_padding() {
    // At the start of the set there is no previous content. With a
    // preceding block the whole flex box advances exactly one column.
    for (prior, x) in [("", 0.0), ("<div style='height:20px'></div>", 100.0)] {
        let fx = Fx::new(&format!(r#"<div style="columns:3; width:300px; height:100px; column-gap:0; column-fill:auto">
            {prior}<div id=f style="display:flex; flex-direction:column; padding-top:10px">
                <div id=a style="height:40px; break-before:column"></div>
                <div id=b style="height:50px; break-before:column"></div>
            </div></div>"#));
        let tree = fx.layout();
        assert_eq!(fx.rect(&tree, "a"), Rect::new(x, 10.0, 100.0, 40.0));
        assert_eq!(fx.rect(&tree, "b"), Rect::new(x + 100.0, 0.0, 100.0, 50.0));
        assert_eq!(fx.pieces(&tree, "f").len(), 2);
    }
}

#[test]
fn an_inner_break_on_one_flex_item_advances_its_whole_row() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-wrap:wrap">
            <div style="width:100px; height:40px; break-after:avoid"></div>
            <div id=a style="width:60px; height:20px; align-self:end"></div>
            <div id=b style="width:40px; height:60px"><div style="break-before:column"></div></div>
        </div><div id=next style="height:25px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(100.0, 40.0, 60.0, 20.0));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(160.0, 0.0, 40.0, 60.0));
    assert_eq!(fx.rect(&tree, "next"), Rect::new(100.0, 60.0, 100.0, 25.0));
}

#[test]
fn parallel_row_items_contribute_only_the_largest_expansion() {
    // The two items expand by 20px and 30px, respectively.
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-wrap:wrap; align-items:start">
            <div id=a style="width:50px"><div style="contain:size; height:80px"></div><div style="contain:size; height:30px"></div></div>
            <div id=b style="width:50px"><div style="contain:size; height:70px"></div><div style="contain:size; height:40px"></div></div>
            <div id=c style="width:100px; height:35px"></div>
        </div><div id=next style="height:10px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "a")[1], Rect::new(100.0, 0.0, 50.0, 30.0));
    assert_eq!(fx.pieces(&tree, "b")[1], Rect::new(150.0, 0.0, 50.0, 40.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 40.0, 100.0, 35.0));
    assert_eq!(fx.rect(&tree, "next"), Rect::new(100.0, 75.0, 100.0, 10.0));
}

#[test]
fn an_avoided_flex_item_does_not_lock_a_taller_peer() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="height:60px"></div>
        <div style="display:flex">
            <div id=a style="width:50px; height:20px; break-inside:avoid"></div>
            <div id=b style="width:50px; height:60px"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(0.0, 60.0, 50.0, 20.0));
    assert_eq!(fx.pieces(&tree, "b"), [Rect::new(50.0, 60.0, 50.0, 40.0), Rect::new(150.0, 0.0, 50.0, 20.0)]);
}

#[test]
fn a_break_in_a_fixed_height_item_overflows_without_moving_its_sibling() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-direction:column">
            <div id=a style="height:110px">
                <div style="height:80px; contain:size"></div>
                <div id=b style="height:30px; contain:size"></div>
            </div><div id=c style="height:90px"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "a")[1], Rect::new(100.0, 0.0, 100.0, 10.0));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 0.0, 100.0, 30.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 10.0, 100.0, 90.0));
}

#[test]
fn trimming_a_gutter_cannot_shrink_a_definite_flex_container() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div id=f style="display:flex; flex-direction:column; height:160px; row-gap:40px">
            <div style="height:80px"></div><div id=b style="height:40px"></div>
        </div><div id=next style="height:10px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "f")[1], Rect::new(100.0, 0.0, 100.0, 60.0));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 0.0, 100.0, 40.0));
    assert_eq!(fx.rect(&tree, "next"), Rect::new(100.0, 60.0, 100.0, 10.0));
}

#[test]
fn a_content_basis_can_expand_despite_a_specified_item_height() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-direction:column">
            <div id=a style="height:10px; flex-basis:content">
                <div style="height:50px; contain:size"></div>
                <div style="height:100px; contain:size"></div>
            </div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "a"), [Rect::new(0.0, 0.0, 100.0, 100.0), Rect::new(100.0, 0.0, 100.0, 100.0)]);
}

#[test]
fn a_late_aligned_item_does_not_drag_earlier_container_fragments_along() {
    let fx = Fx::new(r#"<div style="columns:4; width:400px; height:100px; column-gap:0; column-fill:auto">
        <div style="height:50px"></div>
        <div id=f style="display:flex; flex-direction:column; height:345px; justify-content:end">
            <div id=a style="height:50px; contain:size"></div>
            <div id=b style="height:50px; contain:size"></div>
        </div><div id=next style="height:5px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "f")[0], Rect::new(0.0, 50.0, 100.0, 50.0));
    assert_eq!(fx.rect(&tree, "a"), Rect::new(300.0, 0.0, 100.0, 50.0));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(300.0, 50.0, 100.0, 50.0));
    assert_eq!(fx.rect(&tree, "next"), Rect::new(300.0, 95.0, 100.0, 5.0));
}

#[test]
fn each_flex_fragment_covers_its_own_monolithic_overflow() {
    for height in ["auto", "200px"] {
        let fx = Fx::new(&format!(r#"<div style="columns:2; width:210px; height:60px; column-gap:10px; column-fill:auto">
            <div id=f style="display:flex; flex-direction:column; height:{height}">
                <div id=a style="contain:size; height:100px"></div>
                <div id=b style="contain:size; height:100px"></div>
            </div></div>"#));
        let tree = fx.layout();
        let a = Rect::new(0.0, 0.0, 100.0, 100.0);
        let b = Rect::new(110.0, 0.0, 100.0, 100.0);
        assert_eq!(fx.rect(&tree, "a"), a);
        assert_eq!(fx.rect(&tree, "b"), b);
        assert_eq!(fx.pieces(&tree, "f"), [a, b]);
    }
}

#[test]
fn a_tall_monolithic_child_does_not_enlarge_a_clipped_flex_box() {
    let fx = Fx::new(r#"<div style="columns:2; width:210px; height:100px; column-gap:10px; column-fill:auto">
        <div id=f style="display:flex; flex-direction:column; height:200px; overflow:clip">
            <div style="contain:size; flex:none; height:50px"></div>
            <div id=b style="contain:size; flex:none; height:150px"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "b"), Rect::new(110.0, 0.0, 100.0, 150.0));
    assert_eq!(fx.pieces(&tree, "f"), [Rect::new(0.0, 0.0, 100.0, 100.0), Rect::new(110.0, 0.0, 100.0, 100.0)]);
}

#[test]
fn absolute_insets_are_relative_to_the_owning_fragment_origin() {
    // Interior flow moves down by 20px. An explicit inset is relative
    // to the containing block, whereas the auto position follows flow.
    let fx = Fx::new(r#"<div style="columns:2; width:210px; height:100px; column-gap:10px; column-fill:auto">
        <div style="position:relative">
            <div id=c style="position:absolute; bottom:0; height:20px; width:20px"></div>
            <div style="height:80px"></div>
            <div style="height:40px; contain:size"></div>
            <div id=a style="position:absolute; top:10px; height:20px; width:20px"></div>
            <div id=b style="position:absolute; height:20px; width:20px"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(0.0, 10.0, 20.0, 20.0));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(110.0, 40.0, 20.0, 20.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(110.0, 20.0, 20.0, 20.0));
}

#[test]
fn a_locked_intervening_box_does_not_lock_an_absolute_descendant() {
    let fx = Fx::new(r#"<div style="columns:2; width:210px; height:100px; column-gap:10px; column-fill:auto">
        <div style="position:relative; height:200px">
            <div style="height:20px; break-inside:avoid">
                <div id=a style="position:absolute; top:0; bottom:0; width:20px"></div>
            </div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "a"), [Rect::new(0.0, 0.0, 20.0, 100.0), Rect::new(110.0, 0.0, 20.0, 100.0)]);
}

#[test]
fn a_flex_static_position_uses_the_expanded_content_height() {
    let fx = Fx::new(r#"<div style="columns:2; width:210px; height:100px; column-gap:10px; column-fill:auto">
        <div style="display:flex; flex-direction:column; position:relative; justify-content:center">
            <div id=a style="position:absolute; width:20px; height:20px"></div>
            <div style="height:50px"></div><div style="height:60px; break-before:column"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(0.0, 70.0, 20.0, 20.0));
}

#[test]
fn stretched_peers_share_the_largest_fragmentation_growth() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-wrap:wrap">
            <div id=a style="width:50px; position:relative"><div id=bottom style="position:absolute; bottom:0; width:10px; height:10px"></div><div style="contain:size; height:80px"></div><div style="contain:size; height:30px"></div></div>
            <div id=b style="width:50px"><div style="contain:size; height:70px"></div><div style="contain:size; height:40px"></div></div>
            <div id=c style="width:100px; height:35px"></div>
        </div><div id=next style="height:10px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "a")[1], Rect::new(100.0, 0.0, 50.0, 40.0));
    assert_eq!(fx.rect(&tree, "bottom"), Rect::new(100.0, 30.0, 10.0, 10.0));
    assert_eq!(fx.pieces(&tree, "b")[1], Rect::new(150.0, 0.0, 50.0, 40.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 40.0, 100.0, 35.0));
    assert_eq!(fx.rect(&tree, "next"), Rect::new(100.0, 75.0, 100.0, 10.0));
}

#[test]
fn stretching_can_absorb_the_displacement_of_an_inner_break() {
    let fx = Fx::new(r#"<div style="columns:3; width:300px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex">
            <div style="width:50px; height:200px"></div>
            <div id=a style="width:50px"><div style="contain:size; height:80px"></div><div id=b style="contain:size; height:30px"></div></div>
        </div><div id=next style="height:10px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "b"), Rect::new(150.0, 0.0, 50.0, 30.0));
    assert_eq!(fx.pieces(&tree, "a"), [Rect::new(50.0, 0.0, 50.0, 100.0), Rect::new(150.0, 0.0, 50.0, 100.0)]);
    assert_eq!(fx.rect(&tree, "next"), Rect::new(200.0, 0.0, 100.0, 10.0));
}

#[test]
fn the_last_flex_item_can_travel_with_the_following_sibling() {
    // At a natural column boundary, avoid the break immediately
    // after the flex box by taking its final child to the next column.
    for prefix in [0, 50] {
        let fx = Fx::new(&format!(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
            <div style="height:{prefix}px"></div>
            <div style="display:flex; flex-direction:column">
                <div id=a style="height:{}px"></div>
                <div id=b style="height:25px; break-after:avoid"></div>
            </div><div id=c style="height:50px"></div></div>"#, 75 - prefix));
        let tree = fx.layout();
        assert_eq!(fx.rect(&tree, "a"), Rect::new(0.0, prefix as f32, 100.0, (75 - prefix) as f32));
        assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 0.0, 100.0, 25.0));
        assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 25.0, 100.0, 50.0));
    }
}

#[test]
fn avoid_can_propagate_between_single_item_rows() {
    for (after, before) in [("avoid", "auto"), ("auto", "avoid")] {
        let fx = Fx::new(&format!(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
            <div style="height:50px"></div>
            <div style="display:flex; flex-wrap:wrap">
                <div id=a style="width:100px; height:25px"></div>
                <div id=b style="width:100px"><div style="height:25px; break-after:{after}"></div></div>
                <div id=c style="width:100px"><div style="height:75px; break-before:{before}"></div></div>
            </div></div>"#));
        let tree = fx.layout();
        assert_eq!(fx.rect(&tree, "a"), Rect::new(0.0, 50.0, 100.0, 25.0));
        assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 0.0, 100.0, 25.0));
        assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 25.0, 100.0, 75.0));
    }
}

#[test]
fn the_previous_siblings_avoid_inside_is_respected() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="height:50px"></div>
        <div style="display:flex; flex-direction:column; break-inside:avoid">
            <div id=a style="height:25px"></div>
            <div id=b style="height:25px; break-after:avoid"></div>
        </div><div id=c style="height:50px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(100.0, 0.0, 100.0, 25.0));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 25.0, 100.0, 25.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 50.0, 100.0, 50.0));
}

#[test]
fn padding_stays_with_a_last_child_that_avoids_fragmentation() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:160px; column-gap:0; column-fill:auto">
        <div style="height:40px"></div>
        <div id=f style="display:flex; flex-direction:column; padding-bottom:40px">
            <div style="height:60px; break-inside:avoid"></div><div id=b style="height:60px; break-inside:avoid"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 0.0, 100.0, 60.0));
    assert_eq!(fx.pieces(&tree, "f")[1], Rect::new(100.0, 0.0, 100.0, 100.0));
}

#[test]
fn an_oversized_item_avoids_a_break_before_using_its_next_column() {
    let fx = Fx::new(r#"<div style="columns:3; width:300px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-direction:column">
            <div style="height:50px"></div><div id=b style="height:150px; break-inside:avoid"></div>
            <div id=c style="height:50px"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "b"), [Rect::new(100.0, 0.0, 100.0, 100.0), Rect::new(200.0, 0.0, 100.0, 50.0)]);
    assert_eq!(fx.rect(&tree, "c"), Rect::new(200.0, 50.0, 100.0, 50.0));
}

#[test]
fn the_margin_after_a_forced_break_is_counted_once() {
    for (first, margin, x, y) in [(50, 100, 200.0, 0.0), (100, 10, 100.0, 10.0)] {
        let fx = Fx::new(&format!(r#"<div style="columns:3; width:300px; height:100px; column-gap:0; column-fill:auto">
            <div style="display:flex; flex-direction:column">
                <div style="height:{first}px"></div>
                <div id=b style="height:25px; margin-top:{margin}px; break-before:column"></div>
            </div></div>"#));
        let tree = fx.layout();
        assert_eq!(fx.rect(&tree, "b"), Rect::new(x, y, 100.0, 25.0));
    }
}

#[test]
fn balancing_includes_overflow_after_a_forced_break() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; width:200px; column-gap:0">
        <div style="display:flex; flex-direction:column; height:50px">
            <div style="height:5px"></div>
            <div id=b style="height:10px; break-before:column"></div>
            <div style="height:5px"><div id=c style="height:90px"></div></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "mc").h, 100.0);
    assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 0.0, 100.0, 10.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 10.0, 100.0, 90.0));
}

#[test]
fn balancing_gives_spare_columns_to_the_longer_forced_segment() {
    let fx = Fx::new(r#"<div id=mc style="columns:3; width:300px; column-gap:0">
        <div style="height:10px"></div><div id=b style="height:150px; break-before:column"></div>
    </div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "mc").h, 75.0);
    assert_eq!(fx.pieces(&tree, "b"), [Rect::new(100.0, 0.0, 100.0, 75.0), Rect::new(200.0, 0.0, 100.0, 75.0)]);
}

#[test]
fn balancing_respects_the_height_limit_when_forced_segments_do_not_fit() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; width:200px; column-gap:0; max-height:70px">
        <div style="height:5px"></div><div id=b style="height:100px; break-before:column"></div>
    </div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "mc").h, 70.0);
    assert_eq!(fx.pieces(&tree, "b"), [Rect::new(100.0, 0.0, 100.0, 70.0), Rect::new(200.0, 0.0, 100.0, 30.0)]);
}

#[test]
fn forced_balance_preserves_a_fractional_height() {
    let fx = Fx::new(r#"<div id=mc style="columns:3; width:300px; column-gap:0">
        <div style="height:12px"></div><div id=b style="height:141.5px; break-before:column"></div>
    </div>"#);
    let tree = fx.layout();
    assert!(close(fx.rect(&tree, "mc").h, 70.75));
    assert_eq!(fx.pieces(&tree, "b").len(), 2);
}

#[test]
fn an_enclosed_auto_margin_preserves_alignment_across_columns() {
    for direction in ["column", "row"] {
        let fx = Fx::new(&format!(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; position:relative">
            <div style="display:flex; flex-direction:{direction}; height:200px">
                <div id=a style="height:100px; width:100px; margin:auto 0"></div>
            </div><div id=b style="position:absolute; bottom:0; width:30px; height:20px"></div></div>"#));
        let tree = fx.layout();
        assert_eq!(fx.pieces(&tree, "a"), [Rect::new(0.0, 50.0, 100.0, 50.0), Rect::new(100.0, 0.0, 100.0, 50.0)]);
        assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 80.0, 30.0, 20.0));
    }
}

#[test]
fn an_empty_flex_item_at_the_end_does_not_add_a_column_rule() {
    let fx = Fx::new(r#"<div id=mc style="columns:1; width:100px; height:100px; column-gap:10px; column-fill:auto; column-rule:2px solid">
        <div style="height:100px"></div><div style="display:flex"><div></div></div></div>"#);
    let tree = fx.layout();
    assert!(fx.find(&tree, "mc").col_rules.is_none());
}

#[test]
fn an_enclosed_trailing_margin_moves_with_the_last_flex_item() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-direction:column">
            <div style="height:50px"></div><div id=b style="height:60px; margin-bottom:20px; break-inside:avoid"></div>
        </div><div id=c style="height:20px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 0.0, 100.0, 60.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 80.0, 100.0, 20.0));
}

#[test]
fn an_auto_height_flex_box_fragments_with_its_final_margin() {
    // The second item crosses the column boundary. Its remaining
    // 40px and the 50px margin both fit in the second fragment.
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div id=f style="display:flex; flex-direction:column">
            <div style="height:60px"></div><div id=b style="height:80px; margin-bottom:50px"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "f"), [Rect::new(0.0, 0.0, 100.0, 100.0), Rect::new(100.0, 0.0, 100.0, 90.0)]);
    assert_eq!(fx.pieces(&tree, "b"), [Rect::new(0.0, 60.0, 100.0, 40.0), Rect::new(100.0, 0.0, 100.0, 40.0)]);
}

#[test]
fn an_enclosed_flex_margin_advances_the_next_sibling() {
    for (first, last, margin, y) in [(60, 80, 50, 90.0), (50, 60, 20, 30.0)] {
        let fx = Fx::new(&format!(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
            <div id=f style="display:flex; flex-direction:column">
                <div style="height:{first}px"></div><div style="height:{last}px; margin-bottom:{margin}px"></div>
            </div><div id=next style="height:10px"></div></div>"#));
        let tree = fx.layout();
        assert_eq!(fx.pieces(&tree, "f"), [Rect::new(0.0, 0.0, 100.0, 100.0), Rect::new(100.0, 0.0, 100.0, y)]);
        assert_eq!(fx.rect(&tree, "next"), Rect::new(100.0, y, 100.0, 10.0));
    }
}

#[test]
fn a_trailing_margin_outside_a_definite_flex_box_does_not_extend_it() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div id=f style="display:flex; flex-direction:column; height:140px">
            <div style="flex:none; height:60px"></div><div id=b style="flex:none; height:80px; margin-bottom:50px"></div>
        </div><div id=next style="height:10px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "f"), [Rect::new(0.0, 0.0, 100.0, 100.0), Rect::new(100.0, 0.0, 100.0, 40.0)]);
    assert_eq!(fx.pieces(&tree, "b"), [Rect::new(0.0, 60.0, 100.0, 40.0), Rect::new(100.0, 0.0, 100.0, 40.0)]);
    assert_eq!(fx.rect(&tree, "next"), Rect::new(100.0, 40.0, 100.0, 10.0));
}

#[test]
fn an_oversized_final_margin_does_not_consume_another_column() {
    for (height, margin) in [(50, 150), (100, 25)] {
        let fx = Fx::new(&format!(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
            <div id=f style="display:flex; flex-direction:column">
                <div style="height:0"></div><div style="height:{height}px; margin-bottom:{margin}px"></div>
            </div><div id=next style="height:10px"></div></div>"#));
        let tree = fx.layout();
        assert_eq!(fx.rect(&tree, "f"), Rect::new(0.0, 0.0, 100.0, (height + margin) as f32));
        assert!(fx.pieces(&tree, "f").is_empty());
        assert_eq!(fx.rect(&tree, "next"), Rect::new(100.0, 0.0, 100.0, 10.0));
    }
}

#[test]
fn an_external_absolute_uses_the_column_of_its_aligned_static_position() {
    // The aligned position depends on the absolute child's used
    // height, which can be known only after layout of the flex box.
    for (justify, x, y) in [("start", 0.0, 0.0), ("center", 50.0, 50.0), ("end", 150.0, 0.0)] {
        let fx = Fx::new(&format!(r#"<div style="columns:4; width:200px; height:100px; column-gap:0; position:relative">
            <div style="display:flex; flex-direction:column; justify-content:{justify}; height:400px">
                <div id=a style="position:absolute; width:20px"><div style="height:100px"></div></div>
                <div id=b style="position:absolute; left:12px; height:100px; width:20px"></div>
                <div id=c style="position:absolute; top:15px; height:20px; width:20px"></div>
                <div style="height:400px"></div>
            </div></div>"#));
        let tree = fx.layout();
        assert_eq!(fx.rect(&tree, "a"), Rect::new(x, y, 20.0, 100.0));
        assert_eq!(fx.rect(&tree, "b"), Rect::new(12.0, y, 20.0, 100.0));
        assert_eq!(fx.rect(&tree, "c"), Rect::new(0.0, 15.0, 20.0, 20.0));
    }
}

#[test]
fn the_first_unbreakable_piece_of_a_flex_item_can_move_the_row() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-wrap:wrap">
            <div style="width:100px; height:40px"></div>
            <div id=a style="width:50px"><div style="height:40px; contain:size"></div></div>
            <div id=b style="width:50px"><div style="height:80px; contain:size"></div></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(100.0, 0.0, 50.0, 80.0));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(150.0, 0.0, 50.0, 80.0));
}

#[test]
fn a_margin_allows_a_local_break_inside_an_already_started_row() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-wrap:wrap">
            <div style="width:100px; height:50px"></div>
            <div id=a style="width:50px; height:60px; margin-top:40px; contain:size"></div>
            <div id=b style="width:50px"></div>
        </div><div id=c style="height:20px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(100.0, 0.0, 50.0, 60.0));
    assert_eq!(fx.pieces(&tree, "b"), [Rect::new(50.0, 50.0, 50.0, 50.0), Rect::new(150.0, 0.0, 50.0, 60.0)]);
    assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 60.0, 100.0, 20.0));
}

#[test]
fn the_space_below_a_short_item_absorbs_a_local_break() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-wrap:wrap">
            <div style="width:100px; height:50px"></div>
            <div style="width:50px; height:150px"></div>
            <div id=a style="width:50px; height:70px; margin-top:40px; contain:size"></div>
        </div><div id=c style="height:20px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(150.0, 0.0, 50.0, 70.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(200.0, 0.0, 100.0, 20.0));
}

#[test]
fn a_spanner_can_move_after_the_columns_of_a_nested_flex_item() {
    for flow in ["column", "row wrap"] {
        let fx = Fx::new(&format!(r#"<div style="columns:2; width:200px; height:100px; column-gap:0; column-fill:auto">
            <div style="display:flex; flex-flow:{flow}">
                <div id=a style="width:100px; columns:2; column-gap:0; column-fill:auto">
                    <div id=b style="height:160px"></div>
                    <div id=c style="column-span:all; height:30px; break-inside:avoid"></div>
                </div>
                <div id=d style="width:100px; height:50px"></div>
            </div></div>"#));
        let tree = fx.layout();
        assert_eq!(fx.pieces(&tree, "b"), [Rect::new(0.0, 0.0, 50.0, 80.0), Rect::new(50.0, 0.0, 50.0, 80.0)]);
        assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 0.0, 100.0, 30.0));
        assert_eq!(fx.rect(&tree, "d"), Rect::new(100.0, 30.0, 100.0, 50.0));
    }
}

#[test]
fn the_next_flex_column_can_start_with_a_forced_margin() {
    let fx = Fx::new(r#"<div style="columns:4; width:400px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-direction:column; flex-wrap:wrap; height:400px">
            <div style="width:50px; height:400px"></div>
            <div id=b style="width:50px; height:50px; margin-top:100px; break-before:column"></div>
            <div id=c style="width:50px; height:50px"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "b"), Rect::new(250.0, 0.0, 50.0, 50.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(250.0, 50.0, 50.0, 50.0));
}

#[test]
fn horizontal_grid_lanes_move_the_complete_track_to_the_next_column() {
    // The third and sixth items form a track despite the intervening siblings.
    let fx = Fx::new(r#"<div style="columns:2; width:200px; column-gap:0; height:40px; column-fill:auto">
          <div id=lanes style="display:grid-lanes; grid:20px 20px 20px / none; gap:0 5px; fit-tolerance:0">
            <div id=a style="width:20px; min-height:10px"></div><div id=b style="width:20px; min-height:10px"></div><div id=c style="width:20px; min-height:10px"></div>
            <div id=d style="width:20px; min-height:10px"></div><div id=e style="width:20px; min-height:10px"></div><div id=f style="width:20px; min-height:10px"></div>
          </div>
          <div id=after style="height:5px"></div>
        </div>"#);
    let tree = fx.layout();
    for (id, x, y) in [("a",0.,0.), ("b",0.,20.), ("c",100.,0.), ("d",25.,0.), ("e",25.,20.), ("f",125.,0.)] {
        assert_eq!(fx.rect(&tree, id), Rect::new(x, y, 20., 20.), "#{id}\n{}", tree.dump());
    }
    assert_eq!(fx.pieces(&tree, "lanes"), [Rect::new(0.,0.,100.,40.), Rect::new(100.,0.,100.,20.)]);
    assert_eq!(fx.rect(&tree, "after"), Rect::new(100.,20.,100.,5.));
}

#[test]
fn horizontal_grid_lanes_use_track_geometry_for_aligned_items() {
    // The aligned boxes fit the space left in the column on their own.
    // The second track starts after a gap and has to move as a unit.
    let fx = Fx::new(r#"<div style="columns:2; width:200px; column-gap:0; height:40px; column-fill:auto">
        <div style="height:5px"></div>
        <div id=g style="display:grid-lanes; grid:20px 20px / none; gap:5px 0">
          <div style="grid-row:1; width:10px"></div>
          <div id=a style="grid-row:2; width:20px; height:5px; align-self:start"></div>
          <div id=b style="grid-row:2; width:20px; height:5px; align-self:end"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(100., 0., 20., 5.), "{}", tree.dump());
    assert_eq!(fx.rect(&tree, "b"), Rect::new(120., 15., 20., 5.));
    assert_eq!(fx.pieces(&tree, "g"), [Rect::new(0., 5., 100., 35.), Rect::new(100., 0., 100., 20.)]);
}

#[test]
fn horizontal_grid_lanes_do_not_detach_spanning_items_or_split_a_scroll_container() {
    for (owner, first) in [("", "grid-row:1 / 3"), ("overflow:scroll", "grid-row:1")] {
        let fx = Fx::new(&format!(r#"<div style="columns:2; width:200px; column-gap:0; height:25px; column-fill:auto">
            <div id=g style="display:grid-lanes; grid:20px 20px / none; {owner}">
                <div style="width:10px; {first}"></div>
                <div style="width:10px; grid-row:1"></div>
                <div id=b style="width:10px; grid-row:2"></div>
            </div></div>"#));
        let tree = fx.layout();
        assert!(fx.pieces(&tree, "g").is_empty(), "{}", tree.dump());
        assert_eq!(fx.rect(&tree, "b").y, 20.0);
    }
}

#[test]
fn the_margin_at_the_bottom_of_a_flow_root_stops_at_the_column_edge() {
    for (owner, height, margin, parent_height) in [
        ("display:flow-root", 70, 50, 100.),
        ("display:flow-root", 70, 40, 100.),
        ("display:flow-root", 50, 20, 70.),
        ("display:flow-root;height:120px", 70, 50, 120.),
        ("display:flow-root;min-height:120px", 70, 50, 120.),
    ] {
        let fx = Fx::new(&format!(r#"<div style="columns:3; column-gap:0; width:300px; height:100px; column-fill:auto">
            <div id=b style="{owner}">
                <div id=a style="height:{height}px; margin-bottom:{margin}px"></div>
            </div>
            <div id=c style="height:25px;break-before:column"></div>
        </div>"#));
        let tree = fx.layout();
        let x = if parent_height > 100. { 200. } else { 100. };
        assert_eq!(fx.rect(&tree, "c"), Rect::new(x, 0., 100., 25.), "{}", tree.dump());
        if parent_height <= 100. {
            assert_eq!(fx.rect(&tree, "b"), Rect::new(0., 0., 100., parent_height));
            assert!(fx.pieces(&tree, "b").is_empty());
        } else {
            assert_eq!(fx.pieces(&tree, "b"), [Rect::new(0., 0., 100., 100.), Rect::new(100., 0., 100., 20.)]);
        }
    }
}

#[test]
fn a_forced_negative_margin_stays_in_the_new_column() {
    let fx = Fx::new(r#"<div style="columns:5; width:500px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-direction:column">
            <div style="height:150px"></div>
            <div id=b style="height:350px; margin-top:-50px; break-before:column">
                <div id=c style="height:20px"></div>
            </div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "b"), [
        Rect::new(200.0, -50.0, 100.0, 150.0),
        Rect::new(300.0, 0.0, 100.0, 100.0),
        Rect::new(400.0, 0.0, 100.0, 100.0),
    ]);
    assert_eq!(fx.rect(&tree, "c"), Rect::new(200.0, -50.0, 100.0, 20.0));
}

#[test]
fn a_forced_box_can_overflow_entirely_above_the_column() {
    let fx = Fx::new(r#"<div style="columns:5; width:500px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-direction:column">
            <div style="height:150px"></div>
            <div id=b style="height:100px; margin-top:-150px; break-before:column"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "b"), Rect::new(200.0, -150.0, 100.0, 100.0));
}

#[test]
fn negative_outer_sizes_still_advance_successive_forced_breaks() {
    let fx = Fx::new(r#"<div style="columns:3; width:300px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-wrap:wrap">
            <div id=a style="width:100px; height:100px; margin-top:-100px; break-before:column"></div>
            <div id=b style="width:100px; height:100px; margin-top:-100px; break-before:column"></div>
            <div id=c style="width:100px; height:100px; margin-top:-100px; break-before:column"></div>
        </div></div>"#);
    let tree = fx.layout();
    for (id, x) in [("a", 0.0), ("b", 100.0), ("c", 200.0)] {
        assert_eq!(fx.rect(&tree, id), Rect::new(x, -100.0, 100.0, 100.0));
    }
}

#[test]
fn the_negative_margin_does_not_move_an_outside_positioned_origin() {
    let fx = Fx::new(r#"<div style="columns:3; width:300px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-direction:column; position:relative">
            <div style="height:150px"></div>
            <div id=b style="height:100px; margin-top:-50px; break-before:column">
                <div id=c style="position:absolute; top:10px; height:20px; width:20px"></div>
            </div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "b"), Rect::new(200.0, -50.0, 100.0, 100.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(0.0, 10.0, 20.0, 20.0));
}

#[test]
fn an_unbreakable_piece_in_a_negative_margin_box_fits_its_actual_column() {
    let fx = Fx::new(r#"<div style="columns:3; width:300px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-direction:column">
            <div style="height:150px"></div>
            <div id=b style="margin-top:-50px; break-before:column">
                <div id=c style="height:80px; break-inside:avoid"></div>
            </div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "b"), Rect::new(200.0, -50.0, 100.0, 80.0), "{}",tree.dump());
    assert_eq!(fx.rect(&tree, "c"), Rect::new(200.0, -50.0, 100.0, 80.0));
}

#[test]
fn negative_margins_after_a_forced_break_carry_whole_tracks_too() {
    let fx = Fx::new(r#"<div style="columns:3; width:300px; height:100px; column-gap:0; column-fill:auto">
        <div style="height:150px"></div>
        <div id=g style="display:grid-lanes; grid:20px 20px / none; margin-top:-50px; break-before:column">
            <div id=a style="width:20px; grid-row:1"></div>
            <div id=b style="width:20px; grid-row:2"></div>
            <div id=c style="width:20px; grid-row:1"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "g"), Rect::new(200., -50., 100., 40.), "{}", tree.dump());
    assert_eq!(fx.rect(&tree, "a"), Rect::new(200., -50., 20., 20.));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(200., -30., 20., 20.));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(220., -50., 20., 20.));
}

#[test]
fn a_borderless_block_fieldset_keeps_the_last_margin_in_its_own_flow() {
    let fx = Fx::new(r#"<div style="columns:3; width:300px; height:100px; column-gap:0; column-fill:auto">
        <fieldset id=b style="padding:0; border:0; margin:0">
            <div id=a style="height:70px; margin-bottom:50px"></div>
        </fieldset>
        <div id=c style="height:40px; break-before:column"></div>
    </div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "b"), Rect::new(0., 0., 100., 100.), "{}", tree.dump());
    assert_eq!(fx.rect(&tree, "c"), Rect::new(100., 0., 100., 40.));
}

#[test]
fn a_block_fieldset_encloses_its_floats_without_changing_the_computed_display() {
    for tag in ["div", "fieldset"] {
        let fx = Fx::new(&format!(r#"<div style="width:160px">
            <{tag} id=b style="padding:0; margin:0; border:none; display:block">
                <div style="float:left; height:40px; width:25px"></div>
            </{tag}>
            <div id=c style="height:10px"></div>
        </div>"#));
        let tree = fx.layout();
        let h = if tag == "fieldset" { 40. } else { 0. };
        assert_eq!(fx.find(&tree, "b").style.display, rabbithole_style::Display::Block);
        assert_eq!(fx.rect(&tree, "b").h, h, "{}", tree.dump());
        assert_eq!(fx.rect(&tree, "c").y, h);
    }
}

#[test]
fn a_boxless_or_flex_fieldset_keeps_its_child_layout() {
    for display in ["contents", "flex"] {
        let fx = Fx::new(&format!(r#"<div style="width:160px">
            <fieldset style="border:0; margin:0; padding:0; display:{display}">
                <div style="width:25px; height:40px"></div>
                <div id=b style="width:25px; height:30px"></div>
            </fieldset>
        </div>"#));
        let tree = fx.layout();
        let (x, y) = if display == "flex" { (25., 0.) } else { (0., 40.) };
        assert_eq!(fx.rect(&tree, "b"), Rect::new(x, y, 25., 30.), "{display}\n{}", tree.dump());
    }
}

#[test]
fn consecutive_avoided_breaks_can_move_a_group_of_items() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; height:150px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-direction:column">
            <div style="height:100px"></div>
            <div id=a style="height:25px"></div>
            <div id=b style="height:25px; break-before:avoid"></div>
            <div id=c style="height:55px; break-before:avoid; break-inside:avoid"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(100.0, 0.0, 100.0, 25.0));
    assert_eq!(fx.rect(&tree, "b"), Rect::new(100.0, 25.0, 100.0, 25.0));
    assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 50.0, 100.0, 55.0));
}

#[test]
fn an_avoided_boundary_cannot_move_a_sibling_off_a_forced_margin() {
    let fx = Fx::new(r#"<div style="columns:3; width:300px; height:100px; column-gap:0; column-fill:auto">
        <div style="display:flex; flex-direction:column">
            <div style="height:20px"></div>
            <div id=a style="height:15px; break-before:column; margin-top:20px"></div>
            <div id=b style="height:75px; break-before:avoid; break-inside:avoid"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "a"), Rect::new(100., 20., 100., 15.), "{}", tree.dump());
    assert_eq!(fx.rect(&tree, "b"), Rect::new(200., 0., 100., 75.));
}

#[test]
fn a_split_float_is_laid_out_again_even_if_its_parent_was_not_split() {
    // The final block, if present, wraps the inline in an anonymous box.
    for tail in ["", "<div style='height:0'></div>"] {
        let mut fx = Fx::new(&format!(r#"<div style="columns:2;column-gap:0;width:200px;height:100px;font:10px/10px monospace">
            <div id=pad style="height:85px"></div>
            <div id=wrap style="height:10px"><div id=inner><div id=f style="float:right;width:20px;height:20px">X</div>Y{tail}</div></div>
            <div style="height:100px;break-before:column"></div></div>"#));
        let mut tree = fx.layout();
        let split = [Rect::new(80., 85., 20., 15.), Rect::new(180., 0., 20., 5.)];
        assert_eq!(fx.pieces(&tree, "f"), split);
        assert!(fx.pieces(&tree, "inner").is_empty());
        let pad = fx.doc.element_by_id("pad").unwrap();
        for y in [20., 30., 85., 20.] {
            std::rc::Rc::make_mut(fx.styles.styles[pad].as_mut().unwrap()).height = rabbithole_style::Length::Px(y);
            tree = fx.relayout(tree, pad);
            if y == 85. {
                assert_eq!(fx.pieces(&tree, "f"), split);
            } else {
                assert!(fx.pieces(&tree, "f").is_empty());
                assert_eq!(fx.rect(&tree, "f"), Rect::new(80., y, 20., 20.), "{}", tree.dump());
            }
            if y == 30. {
                // Both the previous and current positions fit in one column.
                assert!(fx.find(&tree, "wrap").reused_layout || fx.find(&tree, "inner").reused_layout);
            }
        }
    }
}

// Reduced from layout_keep seed 503. Changing the table makes the
// columns balance again, with the grid still available for reuse.
#[test]
fn a_kept_grid_balances_before_its_items_move() {
    let mut fx = Fx::new(r#"<div id=mc style="position:absolute;columns:2;column-gap:0;width:200px">
        <table style="border-spacing:0"><tr><td id=cell style="height:100px;padding:0"></td></tr></table>
        <div id=grid style="display:grid;grid-template-columns:1fr 1fr">
            <div id=item style="height:100px;position:relative;top:50%"></div>
            <div style="height:100px"></div>
        </div></div>"#);
    let mut tree = fx.layout();
    let cell = fx.doc.element_by_id("cell").unwrap();
    let tracks = fx.find(&tree, "grid").used_grid_tracks[0].clone().unwrap();
    for width in [30., 70., 30.] {
        std::rc::Rc::make_mut(fx.styles.styles[cell].as_mut().unwrap()).width = rabbithole_style::Length::Px(width);
        tree = fx.relayout(tree, cell);
        assert_eq!(tree.dump(), fx.layout().dump());
        assert_eq!(fx.rect(&tree, "mc").h, 100.);
        assert_eq!(fx.rect(&tree, "item").y - fx.rect(&tree, "grid").y, 50.);
        assert!(std::rc::Rc::ptr_eq(&tracks, fx.find(&tree, "grid").used_grid_tracks[0].as_ref().unwrap()));
    }
}

// Reduced from layout_keep seed 611. A change before the columns moves
// the whole set. The absolute box uses the outer block as its container,
// but its coordinates inside the turned wrapper are local to the wrapper.
#[test]
fn moving_columns_keeps_positioned_vertical_contents_in_their_own_axes() {
    for mode in ["vertical-rl", "vertical-lr", "sideways-lr"] {
        let mut fx = Fx::new(&format!(r#"<div id=pad style="height:0"></div>
            <div style="columns:2;width:200px;height:100px;column-gap:0;column-fill:auto">
                <div style="height:100px"></div>
                <div id=cb style="position:relative">
                    <div style="writing-mode:{mode};width:100px;height:80px">
                        <b id=a style="position:absolute;right:2px;bottom:1px;width:10px;height:20px"></b>
                    </div>
                </div>
            </div>"#));
        let pad = fx.doc.element_by_id("pad").unwrap();
        let a = fx.doc.element_by_id("a").unwrap();
        let mut tree = fx.layout();
        for y in [200., 30., 0.] {
            std::rc::Rc::make_mut(fx.styles.styles[pad].as_mut().unwrap()).height = rabbithole_style::Length::Px(y);
            tree = fx.relayout(tree, pad);
            assert_eq!(tree.dump(), fx.layout().dump(), "{mode}");
            assert_eq!(fx.rect(&tree, "cb"), Rect::new(100., y, 100., 80.), "{mode}");
            let (_, rect) = tree.box_in_document(&fx.doc, a).unwrap();
            assert_eq!(rect, Rect::new(188., y + 59., 10., 20.), "{mode}");
        }
    }
}

#[test]
fn the_logical_height_of_a_positioned_box_cannot_extend_the_outer_columns() {
    // The 200px are horizontal in the columns' coordinate system.
    let fx = Fx::new(r#"<div id=mc style="columns:2;width:600px;column-gap:0">
        <div style="position:relative">
            <div style="writing-mode:vertical-rl;width:300px;height:40px">
                <b style="position:absolute;right:4px;bottom:2px;width:200px;height:8px"></b>
            </div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "mc").h, 40., "{}", tree.dump());
}

#[test]
fn the_contents_of_a_positioned_box_break_with_it() {
    // Its containing block is in the flow, so the abspos box is a parallel
    // flow that breaks at the same column boundaries (CSS Fragmentation 3).
    let fx = Fx::new(r#"<div style="columns:2; width:50px; height:100px; column-gap:0; column-fill:auto">
        <div style="position:relative; width:30px">
            <div style="position:absolute; top:0; width:5px">
                <div style="width:25px; height:150px"></div>
                <div id=b style="width:25px; height:100px"></div>
                <div style="width:25px; height:30px"></div>
                <div id=m style="width:25px; height:40px; overflow:hidden"></div>
            </div></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "b"), [Rect::new(25.0, 50.0, 25.0, 50.0), Rect::new(50.0, 0.0, 25.0, 50.0)]);
    // A monolithic box that would cross the column end moves past it.
    assert_eq!(fx.rect(&tree, "m"), Rect::new(75.0, 0.0, 25.0, 40.0));
}

#[test]
fn what_overflows_a_positioned_box_breaks_too() {
    // A short positioned box with taller contents is a parallel flow all
    // the same (CSS Fragmentation 3 §4).
    let fx = Fx::new(r#"<div style="columns:2; width:50px; height:100px; column-gap:0; column-fill:auto">
        <div style="position:relative; width:30px">
            <div style="position:absolute; top:0; width:5px; height:10px">
                <div id=b style="width:25px; height:200px"></div>
            </div></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "b"), [Rect::new(0.0, 0.0, 25.0, 100.0), Rect::new(25.0, 0.0, 25.0, 100.0)]);
}

#[test]
fn a_fixed_box_of_a_transformed_box_in_columns_breaks_with_it() {
    let fx = Fx::new(r#"<div style="columns:2; width:100px; height:100px; column-gap:0; column-fill:auto">
        <div style="transform:translateX(0)">
            <div id=f style="position:fixed; top:0; width:50px; height:200px"></div>
        </div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "f"), [Rect::new(0.0, 0.0, 50.0, 100.0), Rect::new(50.0, 0.0, 50.0, 100.0)]);
}

#[test]
fn a_spanner_shares_the_column_height_row_with_the_columns_around_it() {
    // CSS Multicol 2 §7: the columns before the spanner are balanced, and
    // those after it take what is left of the row.
    let fx = Fx::new(r#"<div style="columns:3; width:200px; column-gap:10px; row-gap:10px; column-height:60px; column-wrap:wrap; column-fill:auto">
        <div style="height:60px"></div><div style="height:60px"></div>
        <div id=s style="column-span:all; height:18px"></div>
        <div id=c style="height:90px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "s"), Rect::new(0.0, 40.0, 200.0, 18.0));
    // Two pixels of the first row, then columns of the next one.
    assert_eq!(fx.pieces(&tree, "c")[..3], [Rect::new(0.0, 58.0, 60.0, 2.0), Rect::new(70.0, 58.0, 60.0, 2.0), Rect::new(140.0, 58.0, 60.0, 2.0)]);
    assert_eq!(fx.pieces(&tree, "c")[3], Rect::new(0.0, 70.0, 60.0, 60.0));
}

#[test]
fn the_last_row_of_wrapped_columns_is_balanced_even_inside_one_box() {
    let fx = Fx::new(r#"<div style="columns:2; width:100px; height:50px; column-gap:0; row-gap:10px; column-wrap:wrap">
        <div id=c style="height:180px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "c"), [Rect::new(0.0, 0.0, 50.0, 50.0), Rect::new(50.0, 0.0, 50.0, 50.0), Rect::new(0.0, 60.0, 50.0, 40.0), Rect::new(50.0, 60.0, 50.0, 40.0)]);
}

#[test]
fn rows_of_column_height_keep_it_after_forced_breaks() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; width:100px; column-height:25px; column-wrap:wrap; gap:0">
        <div style="height:1px; break-after:column"></div><div style="height:1px; break-after:column"></div>
        <div style="height:1px; break-after:column"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "mc").h, 50.0);
}

#[test]
fn the_cells_of_a_table_row_break_as_parallel_flows() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; column-gap:0; height:70px; column-fill:auto">
        <div style="display:table; border-spacing:0"><div style="display:table-row">
            <div id=a style="display:table-cell; width:40px; padding:0"><div style="height:100px"></div></div>
            <div id=b style="display:table-cell; width:40px; padding:0"><div style="height:50px"></div></div>
        </div></div></div>"#);
    let tree = fx.layout();
    for id in ["a", "b"] {
        let pieces = fx.pieces(&tree, id);
        assert_eq!(pieces.len(), 2, "{id}: {pieces:?}");
        assert_eq!((pieces[0].y, pieces[0].h, pieces[1].y, pieces[1].h), (0.0, 70.0, 0.0, 30.0), "{id}");
    }
}

#[test]
fn what_overflows_a_definite_height_does_not_move_what_follows() {
    // The overflow is a parallel flow (CSS Fragmentation 3 §4): the next
    // box starts where the short one ends, not after the pushed content.
    let fx = Fx::new(r#"<div style="columns:2; width:100px; height:100px; column-gap:0; column-fill:auto">
        <div style="height:70px"><div style="height:50px"></div><div style="height:80px; overflow:hidden"></div></div>
        <div id=n style="height:20px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "n"), Rect::new(0.0, 70.0, 50.0, 20.0));
}

#[test]
fn balancing_grows_the_columns_to_honour_widows() {
    // Four one-line columns would break both paragraphs against their
    // widows (CSS Fragmentation 3 §4.4).
    let fx = Fx::new(r#"<div id=mc style="columns:4; width:200px; column-gap:0; widows:2; orphans:1; line-height:20px">
        <div>x<br>x</div><div>x<br>x</div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "mc").h, 40.0);
}

#[test]
fn the_items_of_a_grid_row_break_as_parallel_flows() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; column-gap:0; height:70px; column-fill:auto">
        <div style="display:grid; grid-template-columns:40px 40px; row-gap:10px">
            <div id=a><div style="height:100px"></div></div><div id=b><div style="height:50px"></div></div>
            <div id=c style="height:10px"></div><div style="height:10px"></div></div></div>"#);
    let tree = fx.layout();
    let a = fx.pieces(&tree, "a");
    assert_eq!(a.iter().map(|r| (r.x, r.y, r.h)).collect::<Vec<_>>(), [(0.0, 0.0, 70.0), (100.0, 0.0, 30.0)]);
    assert_eq!(fx.rect(&tree, "c"), Rect::new(100.0, 40.0, 40.0, 10.0));
}

#[test]
fn what_overflows_a_clamped_height_does_not_move_what_follows() {
    let fx = Fx::new(r#"<div style="columns:2; width:100px; height:100px; column-gap:0; column-fill:auto">
        <div style="max-height:70px"><div style="height:50px"></div><div style="height:80px; overflow:hidden"></div></div>
        <div id=n style="height:20px"></div></div>"#);
    let tree = fx.layout();
    assert_eq!(fx.rect(&tree, "n"), Rect::new(0.0, 70.0, 50.0, 20.0));
}

#[test]
fn the_last_row_of_a_broken_nested_multicol_keeps_the_full_height() {
    let fx = Fx::new(r#"<div style="columns:4; width:400px; column-gap:0; height:100px; column-fill:auto">
        <div id=inner style="columns:2; column-gap:4px; column-rule:4px solid; height:300px">
            <div style="height:220px"></div><div style="height:150px"></div></div></div>"#);
    let tree = fx.layout();
    let rules = fx.find(&tree, "inner").col_rules.as_deref().unwrap();
    assert_eq!(rules.iter().map(|r| r.rect.h).collect::<Vec<_>>(), [100.0, 100.0]);
}

#[test]
fn cloned_decorations_take_room_in_every_column() {
    // CSS Fragmentation 3 §5.4: each fragment has its own 10px borders
    // and 5px padding, so a column holds 70px of the 140px content.
    let fx = Fx::new(r#"<div style="columns:2; width:200px; column-gap:0; height:100px; column-fill:auto">
        <div id=c style="box-decoration-break:clone; border:solid; border-width:10px 0; padding:5px 0">
            <div id=child style="height:140px"></div></div></div>
        <div id=after></div>"#);
    let tree = fx.layout();
    let parts = |id| fx.pieces(&tree, id).iter().map(|r| (r.x, r.y, r.h)).collect::<Vec<_>>();
    assert_eq!(parts("c"), [(0.0, 0.0, 100.0), (100.0, 0.0, 100.0)]);
    assert_eq!(parts("child"), [(0.0, 15.0, 70.0), (100.0, 15.0, 70.0)]);
}

#[test]
fn lines_break_inside_cloned_decorations() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; column-gap:0; line-height:20px">
        <div id=c style="box-decoration-break:clone; border:solid; border-width:10px 0">
            x<br>x<br>x<br>x</div></div>"#);
    let tree = fx.layout();
    // Two lines in each column, between its own two borders.
    let parts: Vec<_> = fx.pieces(&tree, "c").iter().map(|r| (r.x, r.y, r.h)).collect();
    assert_eq!(parts, [(0.0, 0.0, 60.0), (100.0, 0.0, 60.0)]);
}

#[test]
fn nothing_is_repeated_for_what_overflows_a_cloning_box() {
    let fx = Fx::new(r#"<div style="columns:2; width:200px; column-gap:0; height:100px; column-fill:auto">
        <div style="box-decoration-break:clone; border:solid; border-width:15px 0; height:70px">
            <div id=child style="height:185px"></div></div></div>"#);
    let tree = fx.layout();
    let parts: Vec<_> = fx.pieces(&tree, "child").iter().map(|r| (r.x, r.y, r.h)).collect();
    assert_eq!(parts, [(0.0, 15.0, 85.0), (100.0, 0.0, 100.0)]);
}

#[test]
fn a_flex_item_grows_by_the_repeated_decorations() {
    let fx = Fx::new(r#"<div style="columns:4; width:400px; column-gap:0; height:100px; column-fill:auto">
        <div id=c style="display:flex; border:solid; border-width:10px 0; box-decoration-break:clone">
            <div id=item style="height:320px; width:5px"></div></div></div>"#);
    let tree = fx.layout();
    let parts = |id| fx.pieces(&tree, id).iter().map(|r| (r.y, r.h)).collect::<Vec<_>>();
    assert_eq!(parts("c"), [(0.0, 100.0); 4]);
    assert_eq!(parts("item"), [(10.0, 80.0); 4]);
}

#[test]
fn wrapped_rows_of_columns_carry_both_gap_decorations() {
    // CSS Gaps 1 §3: column rules break at the row gaps, row rules run
    // across the column gaps, inset from their own ends.
    let fx = Fx::new(r#"<div id=mc style="columns:2; width:210px; column-height:40px; column-wrap:wrap; column-gap:10px; row-gap:10px; column-rule:2px solid; row-rule:2px solid; row-rule-inset:5px">
        <div style="height:40px"></div><div style="height:40px"></div><div style="height:40px"></div><div style="height:40px"></div></div>"#);
    let tree = fx.layout();
    let rules: Vec<_> = fx.find(&tree, "mc").col_rules.as_deref().unwrap().iter().map(|r| r.rect).collect();
    assert_eq!(rules, [Rect::new(104.0, 0.0, 2.0, 40.0), Rect::new(104.0, 50.0, 2.0, 40.0), Rect::new(5.0, 44.0, 200.0, 2.0)]);
}

#[test]
fn gap_decorations_follow_a_grid_across_columns() {
    // The row gap falls at the column end: it is truncated with its rule,
    // and the column rule stretches to the pushed second row.
    let fx = Fx::new(r#"<div style="columns:2; width:200px; column-gap:0; height:70px; column-fill:auto">
        <div id=g style="display:grid; grid-template-columns:40px 40px; grid-template-rows:60px 60px; row-gap:20px; row-rule:10px solid; column-rule:2px solid">
            <div></div><div></div><div></div><div></div></div></div>"#);
    let tree = fx.layout();
    let rules: Vec<_> = fx.find(&tree, "g").col_rules.as_deref().unwrap().iter().map(|r| r.rect).collect();
    assert_eq!(rules, [Rect::new(39.0, 0.0, 2.0, 130.0)]);
}

#[test]
fn gap_rules_of_many_tracks_are_painted_in_linear_time() {
    let fx = Fx::new(r#"<div id=mc style="columns:1; width:10px; height:10px; column-gap:2px; column-fill:auto; column-rule:2px solid">
        <div style="height:200000px"></div></div>
        <div id=g style="display:grid; grid-template-columns:repeat(4, 10px); grid-auto-rows:10px; gap:2px; column-rule:2px solid; row-rule:2px solid"></div>"#);
    let tree = fx.layout();
    let style = |id: &str| fx.find(&tree, id).style.clone();
    let tracks = |n: usize| -> Vec<(f32, f32)> { (0..n).map(|k| (k as f32 * 12.0, 10.0)).collect() };

    let t = std::time::Instant::now();
    let columns = crate::gap_rules::multicol(&style("mc"), &tracks(20000), &tracks(1), &[20000], (0.0, 0.0), 10.0, false);
    let multicol = t.elapsed();
    let areas: Vec<_> = (0..5000).flat_map(|r| (0..4).map(move |c| (c, c + 1, r, r + 1))).collect();
    let t = std::time::Instant::now();
    let grid = crate::gap_rules::grid(&style("g"), &tracks(4), &tracks(5000), &areas, (0.0, 0.0), 46.0, false);
    let grid_time = t.elapsed();

    assert_eq!(columns.len(), 19999);
    // Three column rules over all the rows and 4999 row rules.
    assert_eq!(grid.len(), 3 + 4999);
    // (A scan of every item for every cell takes seconds for either.)
    let limit = std::time::Duration::from_millis(500);
    assert!(multicol < limit && grid_time < limit, "{multicol:?} {grid_time:?}");
}

#[test]
fn positioned_boxes_take_part_in_balancing_columns() {
    // Nothing but a 400px positioned box: four columns of 100px.
    let fx = Fx::new(r#"<div id=mc style="columns:4; column-gap:0; width:100px">
        <div style="position:relative"><div id=a style="position:absolute; width:25px; height:400px"></div></div></div>"#);
    let tree = fx.layout();
    assert!(close(fx.rect(&tree, "mc").h, 100.0), "{:?}", fx.rect(&tree, "mc"));
    let a = fx.find(&tree, "a").col_pieces.as_deref().expect("broken");
    assert_eq!(a.pieces.len(), 4);
    assert!(close(a.pieces[3].rect.x - a.pieces[0].rect.x, 75.0));
}

#[test]
fn positioned_boxes_after_a_spanner_break_in_the_columns_after_it() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; column-gap:0; width:100px; height:105px; column-fill:auto">
        <div style="position:relative"><div style="column-span:all; height:5px"></div>
        <div id=a style="position:absolute; width:50px; height:200px"></div></div></div>"#);
    let tree = fx.layout();
    let mc = fx.rect(&tree, "mc");
    let a = fx.find(&tree, "a").col_pieces.as_deref().expect("broken");
    assert_eq!(a.pieces.len(), 2, "{:?}", a.pieces);
    assert!(close(a.pieces[0].rect.y, mc.y + 5.0) && close(a.pieces[1].rect.y, mc.y + 5.0), "{:?}", a.pieces);
    assert!(close(a.pieces[1].rect.x, mc.x + 50.0));
}

#[test]
fn positioned_boxes_of_nested_columns_follow_the_outer_columns() {
    let fx = Fx::new(r#"<div id=o style="columns:2; column-gap:0; width:100px; height:100px; column-fill:auto">
        <div style="columns:2; column-gap:0; column-fill:auto"><div style="position:relative">
        <div id=a style="position:absolute; width:25px; height:400px"></div></div></div></div>"#);
    let tree = fx.layout();
    let o = fx.rect(&tree, "o");
    let a = fx.find(&tree, "a").col_pieces.as_deref().expect("broken");
    let union = a.pieces.iter().fold(a.pieces[0].rect, |u, p| u.union(&p.rect));
    assert!(close(union.x, o.x) && close(union.w, 100.0) && close(union.h, 100.0), "{:?}", a.pieces);
}

#[test]
fn a_margin_a_column_ends_in_is_truncated() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; column-gap:0; width:100px; height:100px; column-fill:auto">
        <div style="height:100px; margin-bottom:50px"></div><div id=b style="height:20px"></div></div>"#);
    let tree = fx.layout();
    let (mc, b) = (fx.rect(&tree, "mc"), fx.rect(&tree, "b"));
    assert!(close(b.y, mc.y) && close(b.x, mc.x + 50.0), "{b:?}");
}

#[test]
fn a_start_border_that_does_not_fit_moves_the_box_to_the_next_column() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; column-gap:0; width:100px; height:100px; column-fill:auto">
        <div style="height:95px"></div><div id=b style="height:40px; border-top:10px solid"></div></div>"#);
    let tree = fx.layout();
    let (mc, b) = (fx.rect(&tree, "mc"), fx.rect(&tree, "b"));
    assert!(close(b.y, mc.y) && close(b.x, mc.x + 50.0) && close(b.h, 50.0), "{b:?}");
}

#[test]
fn column_fill_auto_without_a_height_fills_one_column() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; column-gap:0; width:200px; column-fill:auto">
        <div style="height:50px"></div><div id=b style="height:50px"></div></div>"#);
    let tree = fx.layout();
    assert!(close(fx.rect(&tree, "mc").h, 100.0), "{}", tree.dump());
    let b = fx.rect(&tree, "b");
    assert!(close(b.x, 0.0) && close(b.y, 50.0), "{b:?}");
}

#[test]
fn margins_and_gaps_between_flex_and_grid_lines_end_with_the_column() {
    for (display, item, peers) in [("flex;flex-wrap:wrap", "width:100px", 0), ("grid;grid-template-columns:1fr 1fr", "", 1), ("flex;flex-direction:column", "", 0)] {
        let item = format!("height:90px; margin-bottom:10px; break-inside:avoid; {item}");
        let peer = format!(r#"<div style="{item}"></div>"#).repeat(peers);
        let fx = Fx::new(&format!(r#"<div style="columns:2; column-gap:0; width:200px; height:100px; column-fill:auto">
            <div style="display:{display}; row-gap:6px"><div style="{item}"></div>{peer}<div id=b style="{item}"></div>{peer}</div></div>"#));
        let tree = fx.layout();
        let b = fx.rect(&tree, "b");
        assert!(close(b.x, 100.0) && close(b.y, 0.0), "{display}: {b:?}\n{}", tree.dump());
    }
}

#[test]
fn the_margin_before_a_spanner_stays_in_the_columns_above_it() {
    let fx = Fx::new(r#"<div style="columns:2; column-gap:0; width:200px">
        <div style="height:40px"></div><div style="height:40px; margin-bottom:10px"></div>
        <div id=s style="column-span:all; height:10px; margin-top:12px"></div></div>"#);
    let tree = fx.layout();
    let s = fx.rect(&tree, "s");
    // Columns of 45px (90px balanced), then the spanner's own margin.
    assert!(close(s.y, 57.0), "{s:?}\n{}", tree.dump());
}

#[test]
fn a_float_after_a_truncated_margin_starts_the_column() {
    let fx = Fx::new(r#"<div style="columns:2; column-gap:0; width:200px; height:100px; column-fill:auto">
        <div style="height:100px; margin-bottom:10px"></div><div id=f style="float:left; width:20px; height:20px"></div></div>"#);
    let tree = fx.layout();
    let f = fx.rect(&tree, "f");
    assert!(close(f.x, 100.0) && close(f.y, 0.0), "{f:?}\n{}", tree.dump());
}

#[test]
fn a_collapsed_border_table_with_cell_borders_breaks_between_rows() {
    let (row, cell) = ("<tr style='break-inside:avoid'>", "padding:0; height:40px");
    let fx = Fx::new(&format!(r#"<div style="columns:2; column-gap:0; width:200px; height:100px; column-fill:auto">
        <table id=t style="border-collapse:collapse; width:100%">{row}<th style="{cell}"></th></tr>{row}<td style="{cell}; border-bottom:1px solid"></td></tr>
        {row}<td id=c style="{cell}; border-bottom:1px solid"></td></tr></table></div>"#));
    let tree = fx.layout();
    assert_eq!(fx.pieces(&tree, "t").len(), 2, "{}", tree.dump());
    assert!(close(fx.rect(&tree, "c").x, 100.0), "{}", tree.dump());
}

#[test]
fn min_content_width_counts_every_column() {
    let fx = Fx::new(r#"<div id=mc style="columns:2; column-gap:10px; width:min-content">
        <div style="width:100px; height:10px"></div><div style="column-span:all; height:10px"></div></div>"#);
    let tree = fx.layout();
    assert!(close(fx.rect(&tree, "mc").w, 210.0), "{}", tree.dump());
}

#[test]
fn a_sliced_box_keeps_the_corners_of_the_whole_box() {
    let fx = Fx::new(r#"<div style="columns:3; column-gap:0; width:600px; height:100px; column-fill:auto">
        <div style="height:300px; border-radius:80px; background:green"></div></div>"#);
    let (images, bgs, scrolls) = (HashMap::new(), HashMap::new(), HashMap::new());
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
    let list = format!("{:?}", crate::build_display_list(&layout(&ctx), &ctx).items);
    // (By the height of a slice they would be 50px.)
    assert!(list.contains("radius: 80.0"), "{list}");
}
