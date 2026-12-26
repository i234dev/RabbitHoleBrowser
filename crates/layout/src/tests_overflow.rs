//! CSS Overflow tests: ellipsis, scrollable overflow, line clamping,
//! scrollbars.

use crate::tree::{BoxKind, FragmentKind, LayoutBox, LayoutTree};
use crate::{build_display_list, layout, DisplayItem, LayoutContext};
use rabbithole_css::{parse_stylesheet, MediaEnv};
use rabbithole_dom::Document;
use rabbithole_gfx::FontContext;
use rabbithole_style::{style_tree, StyledTree};
use std::collections::HashMap;

struct Fx {
    doc: Document,
    styles: StyledTree,
    fonts: FontContext,
}

impl Fx {
    fn new(html: &str) -> Fx {
        let doc = rabbithole_html::parse(html);
        let env = MediaEnv { width: 800.0, height: 600.0, screen: true, scripting: true };
        let css = "html, body { margin: 0; padding: 0; } body { font: 20px/20px monospace; }";
        let styles = style_tree(&doc, &[parse_stylesheet(css)], &env);
        Fx { doc, styles, fonts: FontContext::new() }
    }

    fn run<R>(&self, f: impl FnOnce(LayoutTree, &LayoutContext) -> R) -> R {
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
        f(layout(&ctx), &ctx)
    }

    fn layout(&self) -> LayoutTree {
        self.run(|tree, _| tree)
    }

    fn block<'t>(&self, tree: &'t LayoutTree, id: &str) -> &'t LayoutBox {
        let node = self.doc.element_by_id(id).unwrap_or_else(|| panic!("no #{id}"));
        fn find(b: &LayoutBox, n: usize) -> Option<&LayoutBox> {
            if b.node == Some(n) && b.kind != BoxKind::Text && b.pseudo.is_none() {
                return Some(b);
            }
            b.children.iter().find_map(|c| find(c, n))
        }
        find(&tree.root, node).unwrap_or_else(|| panic!("no box for #{id}"))
    }

    /// The text painted, in display list order.
    fn painted(&self) -> String {
        self.run(|tree, ctx| {
            let list = build_display_list(&tree, ctx);
            list.items.iter().filter_map(|i| match i {
                DisplayItem::Text { text, .. } => Some(text.to_string()),
                _ => None,
            }).collect()
        })
    }
}


#[test]
fn text_overflow_reaches_the_lines_of_anonymous_blocks() {
    let fx = Fx::new("<div style='width:100px;overflow:hidden;white-space:pre;text-overflow:ellipsis'>this text is much too long<div></div></div>");
    let text = fx.painted();
    assert!(text.contains('\u{2026}') && !text.contains("long"), "{text}");
}

#[test]
fn boxes_before_the_scroll_origin_add_no_scrollable_overflow() {
    let fx = Fx::new("<div id=s style='position:relative;width:200px;height:200px;overflow:auto'>\
        <div style='position:absolute;top:-1000px;width:1000px;height:1000px'></div>\
        <div style='position:absolute;left:-999px;width:50px;height:900px'></div></div>");
    let tree = fx.layout();
    let s = fx.block(&tree, "s");
    assert_eq!((s.scroll_width, s.scroll_height), (200.0, 200.0));
}

#[test]
fn inline_content_wider_than_the_scroller_keeps_the_end_padding() {
    let fx = Fx::new("<div id=s style='box-sizing:border-box;width:100px;padding-right:30px;overflow:auto;white-space:nowrap'>\
        <span style='display:inline-block;width:90px;height:10px'></span></div>");
    let tree = fx.layout();
    assert_eq!(fx.block(&tree, "s").scroll_width, 120.0);
}

#[test]
fn an_empty_inline_after_the_last_clamped_line_cuts_nothing() {
    let fx = Fx::new("<div style='line-clamp:2'>one<br>two<br>\n  <span></span>\n</div>");
    let text = fx.painted();
    assert!(text.contains("two") && !text.contains('\u{2026}'), "{text}");
    let fx = Fx::new("<div style='line-clamp:2'>one<br>two<br><span>three</span></div>");
    let text = fx.painted();
    assert!(text.contains('\u{2026}') && !text.contains("three"), "{text}");
}

/// Runs `f` with classic scrollbars, restoring the setting.
fn classic<R>(f: impl FnOnce() -> R) -> R {
    crate::set_classic_scrollbars(Some(true));
    let r = f();
    crate::set_classic_scrollbars(None);
    r
}

#[test]
fn classic_scrollbars_take_space_only_when_the_setting_is_on() {
    let fx = Fx::new("<div id=s style='width:200px;height:100px;overflow:scroll'><div id=c style='height:10px'></div></div>");
    let tree = fx.layout();
    assert_eq!(fx.block(&tree, "c").rect.w, 200.0);
    assert_eq!(fx.block(&tree, "s").padding_rect().h, 100.0);
    classic(|| {
        let tree = fx.layout();
        let s = fx.block(&tree, "s");
        assert_eq!((s.rect.w, s.rect.h), (200.0, 100.0));
        assert_eq!((s.padding_rect().w, s.padding_rect().h), (185.0, 85.0));
        assert_eq!(fx.block(&tree, "c").rect.w, 185.0);
    });
}

#[test]
fn classic_scrollbars_of_auto_boxes_appear_with_overflow() {
    let fx = Fx::new("<div id=a style='width:200px;height:100px;overflow:auto'><div id=c style='height:500px'></div></div>\
        <div id=b style='width:200px;height:100px;overflow:auto'><div id=d style='height:50px'></div></div>\
        <div id=g style='width:200px;overflow:auto;scrollbar-gutter:stable;scrollbar-width:thin'><div id=e style='height:5px'></div></div>\
        <div id=n style='width:200px;height:100px;overflow:scroll;scrollbar-width:none'><div id=f style='height:5px'></div></div>");
    classic(|| {
        let tree = fx.layout();
        assert_eq!(fx.block(&tree, "c").rect.w, 185.0);
        assert_eq!(fx.block(&tree, "d").rect.w, 200.0);
        assert_eq!(fx.block(&tree, "e").rect.w, 189.0);
        assert_eq!(fx.block(&tree, "f").rect.w, 200.0);
    });
}

#[test]
fn the_viewport_scrollbar_narrows_the_initial_containing_block() {
    let fx = Fx::new("<div id=c style='height:2000px'></div>");
    classic(|| {
        let tree = fx.layout();
        assert_eq!(fx.block(&tree, "c").rect.w, 785.0);
    });
}

#[test]
fn relative_percentages_resolve_in_an_absolute_box_of_percentage_height() {
    let fx = Fx::new("<div style='position:relative'>x<div style='position:absolute;top:0;height:100%'>\
        <div id=t style='position:relative;top:50%;height:4px;width:4px'></div></div></div>");
    let tree = fx.layout();
    assert_eq!(fx.block(&tree, "t").rect.y, 10.0);
}

#[test]
fn percentage_padding_of_a_shrink_to_fit_absolute_box_is_of_its_containing_block() {
    let fx = Fx::new("<div style='position:relative;padding:10px;width:30px;height:80px'>\
        <div id=t style='position:absolute;left:50px;top:0;padding:0 50%'></div></div>");
    let tree = fx.layout();
    assert_eq!(fx.block(&tree, "t").rect.w, 50.0);
}
