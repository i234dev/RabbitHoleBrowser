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
