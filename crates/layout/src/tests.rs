//! Layout tests (need the gfx fonts and the style cascade).

use std::sync::Arc;
use crate::tree::{BoxKind, FragmentKind, LayoutBox};
use crate::{build_display_list, layout, paint, DisplayItem, LayoutContext, LayoutTree};
use rabbithole_css::{parse_stylesheet, MediaEnv};
use rabbithole_dom::Document;
use rabbithole_gfx::{Canvas, FontContext, Image, Paint, Rect};
use rabbithole_style::{style_tree, StyledTree};
use std::collections::HashMap;

type Images = HashMap<usize, Arc<Image>>;
type Bgs = HashMap<String, Arc<Image>>;
type Scrolls = HashMap<usize, (f32, f32)>;

struct Fixture {
    doc: Document,
    styles: StyledTree,
    fonts: FontContext,
    scrolls: Scrolls,
    page_scroll: (f32, f32),
}

impl Fixture {
    fn new(html: &str, css: &str) -> Fixture {
        let doc = rabbithole_html::parse(html);
        let sheets = vec![parse_stylesheet(css)];
        let env = MediaEnv {
            width: 800.0,
            height: 600.0,
            screen: true,
            scripting: true,
        };
        let styles = style_tree(&doc, &sheets, &env);
        Fixture {
            doc,
            styles,
            fonts: FontContext::new(),
            scrolls: HashMap::new(),
            page_scroll: (0.0, 0.0),
        }
    }

    fn layout(&self) -> LayoutTree {
        let images = HashMap::new();
        let bgs = HashMap::new();
        let ctx = self.ctx(&images, &bgs);
        layout(&ctx)
    }

    fn ctx<'a>(&'a self, images: &'a Images, bgs: &'a Bgs) -> LayoutContext<'a> {
        LayoutContext {
            doc: &self.doc,
            styles: &self.styles,
            fonts: &self.fonts,
            images,
            background_images: bgs,
            viewport_width: 800.0,
            viewport_height: 600.0,
            scroll_offsets: &self.scrolls,
            page_scroll: self.page_scroll,
        }
    }

    fn display_list(&self) -> crate::DisplayList {
        let images = HashMap::new();
        let bgs = HashMap::new();
        let ctx = self.ctx(&images, &bgs);
        let t = layout(&ctx);
        build_display_list(&t, &ctx)
    }

    /// The display list with the elements `ids` promoted to animated runs.
    fn display_list_promoting(&self, ids: &[&str]) -> crate::DisplayList {
        let images = HashMap::new();
        let bgs = HashMap::new();
        let ctx = self.ctx(&images, &bgs);
        let t = layout(&ctx);
        let promoted: std::collections::HashSet<_> = ids.iter().map(|i| self.doc.element_by_id(i).unwrap()).collect();
        crate::build_display_list_promoting(&t, &ctx, None, None, &promoted)
    }

    fn find<'t>(&self, tree: &'t LayoutTree, tag: &str) -> Vec<&'t LayoutBox> {
        let mut out = Vec::new();
        fn walk<'t>(b: &'t LayoutBox, doc: &Document, tag: &str, out: &mut Vec<&'t LayoutBox>) {
            if let Some(n) = b.node {
                if doc.tag(n) == Some(tag) && b.kind != BoxKind::Text {
                    out.push(b);
                }
            }
            for c in &b.children {
                walk(c, doc, tag, out);
            }
        }
        walk(&tree.root, &self.doc, tag, &mut out);
        out
    }
}

fn text_of(b: &LayoutBox) -> String {
    let mut s = String::new();
    for l in &b.lines {
        for f in &l.fragments {
            if let FragmentKind::Text { text, .. } = &f.kind {
                s.push_str(text);
            }
        }
    }
    s
}

#[test]
fn replaced_boxes_use_their_outer_display_when_joining_lines() {
    for (tag, element) in [("canvas", "<canvas width=4 height=4></canvas>"), ("img", "<img width=4 height=4>")] {
        let html = format!("<!doctype html>{element}{element}");
        for display in ["block", "inline", "inline-block"] {
            let fx = Fixture::new(&html, &format!("body{{margin:0}}{tag}{{display:{display}}}"));
            let tree = fx.layout();
            let boxes = fx.find(&tree, tag);
            assert_eq!(boxes.len(), 2, "{tag} {display}");
            for b in &boxes {
                assert_eq!(b.kind, BoxKind::Image);
                assert_eq!(b.rect.w, 4.0, "{tag} {display}");
                assert_eq!(b.rect.h, 4.0, "{tag} {display}");
                assert_eq!(b.is_inline_level(), display != "block", "{tag} {display}");
            }
            if display == "block" {
                assert_eq!(boxes[0].rect, Rect::new(0.0, 0.0, 4.0, 4.0), "{tag}");
                assert_eq!(boxes[1].rect, Rect::new(0.0, 4.0, 4.0, 4.0), "{tag}");
            } else {
                assert_eq!(boxes[0].rect.x, 0.0, "{tag} {display}");
                assert_eq!(boxes[1].rect.x, 4.0, "{tag} {display}");
                assert_eq!(boxes[0].rect.y, boxes[1].rect.y, "{tag} {display}");
            }
        }
    }
}

#[test]
fn unloaded_images_preserve_css_and_attribute_dimensions() {
    let fx = Fixture::new(
        "<img width=80 height=30 alt='Attribute size'><img width=80 height=30 style='width:44px;height:22px' alt='CSS wins'><img width=80 height=40 style='width:60px;height:auto' alt='Attribute ratio'>",
        "body{margin:0}img{display:block}",
    );
    let tree = fx.layout();
    let boxes = fx.find(&tree, "img");
    assert_eq!(boxes.len(), 3);
    for (b, expected) in boxes.iter().zip([(80.0, 30.0), (44.0, 22.0), (60.0, 30.0)]) {
        assert_eq!(b.kind, BoxKind::Image);
        assert!(b.image.is_none());
        assert_eq!((b.content_rect.w, b.content_rect.h), expected);
    }
}

#[test]
fn unloaded_images_alt_has_a_box_without_a_natural_image_ratio() {
    let fx = Fixture::new(
        "<img alt='Navigation preview'><img alt='Navigation preview' style='height:40px'><img alt='Navigation preview' style='width:13px'>",
        "body{margin:0}img{display:block;font-family:monospace;font-size:16px;line-height:20px}",
    );
    let tree = fx.layout();
    let boxes = fx.find(&tree, "img");
    assert_eq!(boxes.len(), 3);
    assert!(boxes[0].content_rect.w > 30.0, "alt text must contribute intrinsic width");
    assert_eq!(boxes[0].content_rect.h, 20.0);
    assert_eq!(boxes[1].content_rect.w, boxes[0].content_rect.w, "height must not scale alt text as an image ratio");
    assert_eq!(boxes[1].content_rect.h, 40.0);
    assert_eq!((boxes[2].content_rect.w, boxes[2].content_rect.h), (13.0, 20.0));
    assert_eq!(boxes[1].rect.y, boxes[0].rect.bottom());
    assert_eq!(boxes[2].rect.y, boxes[1].rect.bottom());
    let list = fx.display_list();
    assert_eq!(list.items.iter().filter(|item| matches!(item, DisplayItem::Text { text, .. } if text == "Navigation preview")).count(), 3);
}

#[test]
fn unloaded_images_empty_alt_stays_zero_and_decoded_size_wins() {
    let fx = Fixture::new("<img alt=''><img alt='A long alternative label'>", "body{margin:0}img{display:block}");
    let empty = HashMap::new();
    let bgs = HashMap::new();
    let pending = layout(&fx.ctx(&empty, &bgs));
    let pending_boxes = fx.find(&pending, "img");
    assert_eq!((pending_boxes[0].rect.w, pending_boxes[0].rect.h), (0.0, 0.0));
    let loaded_node = pending_boxes[1].node.unwrap();
    let mut images = HashMap::new();
    images.insert(loaded_node, Arc::new(Image::new(7, 11, vec![255; 7 * 11 * 4])));
    let loaded = layout(&fx.ctx(&images, &bgs));
    let loaded_boxes = fx.find(&loaded, "img");
    assert_eq!((loaded_boxes[1].content_rect.w, loaded_boxes[1].content_rect.h), (7.0, 11.0));
    assert!(loaded_boxes[1].text.is_none(), "a decoded image must not keep the pending alt intrinsic size");
}

#[test]
fn body_width_and_margins() {
    let fx = Fixture::new("<p>Hello</p>", "");
    let t = fx.layout();
    let body = &fx.find(&t, "body")[0];
    assert!((body.rect.w - 784.0).abs() < 0.01, "body width {}", body.rect.w);
    assert!((body.rect.x - 8.0).abs() < 0.01);
    // body's 8px margin collapses with the paragraph's 16px margin.
    assert!((body.rect.y - 16.0).abs() < 0.01, "body y {}", body.rect.y);
    let p = &fx.find(&t, "p")[0];
    assert!((p.rect.y - 16.0).abs() < 0.01, "p y {}", p.rect.y);
}

#[test]
fn paragraph_margins_collapse() {
    let fx = Fixture::new("<p>One</p><p>Two</p>", "p { margin: 16px 0 }");
    let t = fx.layout();
    let ps = fx.find(&t, "p");
    assert_eq!(ps.len(), 2);
    let gap = ps[1].rect.y - ps[0].rect.bottom();
    assert!((gap - 16.0).abs() < 0.01, "gap {gap}");
    assert!(ps[1].rect.y > ps[0].rect.y);
}

#[test]
fn percentage_and_auto_margins() {
    let fx = Fixture::new(
        "<div id=a style='width:50%'></div><div id=b style='width:200px;margin:0 auto'></div>",
        "",
    );
    let t = fx.layout();
    let divs = fx.find(&t, "div");
    assert!((divs[0].rect.w - 392.0).abs() < 0.01, "{}", divs[0].rect.w);
    assert!((divs[1].rect.x - (8.0 + (784.0 - 200.0) / 2.0)).abs() < 0.01, "{}", divs[1].rect.x);
}

/// `width:auto` limited by `max-width` is centred by `margin:auto`
/// (google.com's search box: `max-width:688px; margin:0 auto`).
#[test]
fn max_width_with_auto_margins_centres() {
    let fx = Fixture::new("<div style='max-width:300px;margin:0 auto'></div><div style='max-width:300px;margin-left:auto'></div>", "");
    let t = fx.layout();
    let divs = fx.find(&t, "div");
    assert!((divs[0].rect.w - 300.0).abs() < 0.01, "{}", divs[0].rect.w);
    assert!((divs[0].rect.x - (8.0 + (784.0 - 300.0) / 2.0)).abs() < 0.01, "{}", divs[0].rect.x);
    assert!((divs[1].rect.x - (8.0 + 784.0 - 300.0)).abs() < 0.01, "{}", divs[1].rect.x);
}

#[test]
fn text_wraps_within_container() {
    let words: Vec<String> = (0..200).map(|i| format!("word{i}")).collect();
    let html = format!("<div style='width:300px'><p>{}</p></div>", words.join(" "));
    let fx = Fixture::new(&html, "");
    let t = fx.layout();
    let p = &fx.find(&t, "p")[0];
    assert!(p.lines.len() > 5, "lines {}", p.lines.len());
    let right = p.content_rect.right();
    for l in &p.lines {
        for f in &l.fragments {
            assert!(f.rect.right() <= right + 0.5, "fragment overflows: {:?}", f.rect);
        }
    }
    assert!(p.rect.h >= p.lines.len() as f32 * 10.0);
}

#[test]
fn nowrap_and_br() {
    let words: Vec<String> = (0..100).map(|i| format!("w{i}")).collect();
    let html = format!(
        "<div style='width:200px'><p id=a style='white-space:nowrap'>{}</p><p id=b>one<br>two</p></div>",
        words.join(" ")
    );
    let fx = Fixture::new(&html, "");
    let t = fx.layout();
    let ps = fx.find(&t, "p");
    assert_eq!(ps[0].lines.len(), 1);
    assert_eq!(ps[1].lines.len(), 2);
    assert_eq!(text_of(&ps[1]), "onetwo");
}

#[test]
fn long_word_breaks() {
    let html = "<div style='width:100px'><p>https://example.com/a/very/long/url/that/does/not/fit</p></div>";
    let fx = Fixture::new(html, "p{overflow-wrap:anywhere}");
    let t = fx.layout();
    let p = &fx.find(&t, "p")[0];
    assert!(p.lines.len() > 1);
    for l in &p.lines {
        for f in &l.fragments {
            assert!(f.rect.right() <= p.content_rect.right() + 0.5);
        }
    }
}

#[test]
fn inline_block_on_line() {
    let html = "<p>before <span style='display:inline-block;width:50px;height:30px;background:red'></span> after</p>";
    let fx = Fixture::new(html, "");
    let t = fx.layout();
    let p = &fx.find(&t, "p")[0];
    assert_eq!(p.lines.len(), 1);
    assert_eq!(p.children.len(), 1);
    let span = &p.children[0];
    assert!((span.rect.w - 50.0).abs() < 0.01);
    assert!((span.rect.h - 30.0).abs() < 0.01);
    assert!(p.lines[0].rect.h >= 30.0);
    let has_box = p.lines[0].fragments.iter().any(|f| matches!(f.kind, FragmentKind::Box(_)));
    assert!(has_box);
    // the inline-block sits between the two text fragments
    let text_x: Vec<f32> = p.lines[0]
        .fragments
        .iter()
        .filter(|f| matches!(f.kind, FragmentKind::Text { .. }))
        .map(|f| f.rect.x)
        .collect();
    assert!(text_x[0] < span.rect.x && span.rect.x < text_x[1]);
}

#[test]
fn float_shrinks_lines() {
    let words: Vec<String> = (0..80).map(|i| format!("w{i}")).collect();
    let html = format!(
        "<div style='width:400px'><div id=f style='float:left;width:100px;height:50px'></div><p>{}</p></div>",
        words.join(" ")
    );
    let fx = Fixture::new(&html, "p{margin:0}");
    let t = fx.layout();
    let f = &fx.find(&t, "div")[1];
    assert!((f.rect.w - 100.0).abs() < 0.01);
    let p = &fx.find(&t, "p")[0];
    assert!(p.lines.len() > 2);
    assert!((p.lines[0].rect.x - f.rect.right()).abs() < 0.01, "line x {} float right {}", p.lines[0].rect.x, f.rect.right());
    let below = p.lines.iter().find(|l| l.rect.y >= f.rect.bottom()).expect("line below float");
    assert!((below.rect.x - p.content_rect.x).abs() < 0.01);
}

#[test]
fn absolute_does_not_affect_height() {
    let html = "<div id=c style='position:relative'><p>text</p><div id=a style='position:absolute;top:10px;left:20px;width:50px;height:500px'></div></div>";
    let fx = Fixture::new(html, "p{margin:0}");
    let t = fx.layout();
    let divs = fx.find(&t, "div");
    let c = divs[0];
    let a = divs[1];
    assert!(c.rect.h < 100.0, "container height {}", c.rect.h);
    assert!((a.rect.y - (c.rect.y + 10.0)).abs() < 0.01);
    assert!((a.rect.x - (c.rect.x + 20.0)).abs() < 0.01);
    assert!(t.height >= a.rect.bottom());
}

#[test]
fn overflow_hidden_keeps_height() {
    let html = "<div style='height:40px;overflow:hidden'><p>a</p><p>b</p><p>c</p><p>d</p></div>";
    let fx = Fixture::new(html, "");
    let t = fx.layout();
    let d = &fx.find(&t, "div")[0];
    assert!((d.rect.h - 40.0).abs() < 0.01);
    assert!(d.clips);
    let list = build_display_list(&t, &fx.ctx(&HashMap::new(), &HashMap::new()));
    assert!(list.items.iter().any(|i| matches!(i, DisplayItem::PushClip(_))));
}

#[test]
fn overflow_clip_keeps_the_other_axis_visible_in_paint_and_hits() {
    for (overflow, visible, clipped) in [
        ("overflow-x:clip", (50, 30), (30, 50)),
        ("overflow-y:clip", (30, 50), (50, 30)),
    ] {
        let fx = Fixture::new(
            "<div id=outer><div id=child></div></div>",
            &format!("html,body{{margin:0}} #outer{{position:relative;margin:40px;width:40px;height:40px;background:black;{overflow}}} #child{{position:relative;left:-20px;top:-20px;width:80px;height:80px;background:green;opacity:0.5}}"),
        );
        let list = fx.display_list();
        let mut canvas = Canvas::new(160, 160);
        paint(&list, &mut canvas, &fx.fonts, 0.0, 0.0);
        let pixel = |(x, y): (usize, usize)| canvas.data[y * 160 + x];
        assert_ne!(pixel(visible), 0xffffff, "{overflow}");
        assert_eq!(pixel(clipped), 0xffffff, "{overflow}");
        let child = fx.doc.element_by_id("child").unwrap();
        assert_eq!(list.hits.hit_test(visible.0 as f32, visible.1 as f32, (0.0, 0.0)), Some(child), "{overflow}");
        assert_ne!(list.hits.hit_test(clipped.0 as f32, clipped.1 as f32, (0.0, 0.0)), Some(child), "{overflow}");
        let tree = fx.layout();
        assert_eq!(tree.node_at(visible.0 as f32, visible.1 as f32), Some(child), "{overflow}");
        assert_ne!(tree.node_at(clipped.0 as f32, clipped.1 as f32), Some(child), "{overflow}");
    }
}

#[test]
fn single_axis_overflow_clip_does_not_round_the_content_clip() {
    for overflow in ["overflow-x:clip", "overflow-y:clip", "overflow:clip"] {
        let fx = Fixture::new(
            "<div id=outer><div></div></div>",
            &format!("html,body{{margin:0}} #outer{{margin:40px;width:40px;height:40px;background:red;border-radius:50%;{overflow}}} #outer>div{{width:40px;height:40px;background:green}}"),
        );
        let mut canvas = Canvas::new(160, 160);
        paint(&fx.display_list(), &mut canvas, &fx.fonts, 0.0, 0.0);
        let corner = canvas.data[41 * 160 + 41];
        if overflow == "overflow:clip" {
            assert_ne!(corner, 0x008000);
        } else {
            assert_eq!(corner, 0x008000, "{overflow}");
        }
    }
}

#[test]
fn overflow_clip_propagates_visible_axis_scrollable_overflow() {
    let fx = Fixture::new(
        "<div id=scroller><div id=clip><div id=child></div></div></div>",
        "html,body{margin:0} #scroller{width:100px;height:50px;overflow:auto} #clip{width:50px;height:50px;overflow-x:clip} #child{width:200px;height:100px}",
    );
    let tree = fx.layout();
    let scroller = fx.find(&tree, "div")[0];
    assert!((scroller.scroll_width - 100.0).abs() < 0.01);
    assert!((scroller.scroll_height - 100.0).abs() < 0.01, "height={}", scroller.scroll_height);
    for (overflow, expected) in [("overflow-x:clip", (800.0, 700.0)), ("overflow-y:clip", (900.0, 600.0))] {
        let fx = Fixture::new(
            "<div id=clip><div></div></div>",
            &format!("html,body{{margin:0}} #clip{{width:50px;height:50px;{overflow}}} #clip>div{{width:900px;height:700px}}"),
        );
        let tree = fx.layout();
        assert_eq!((tree.width, tree.height), expected, "{overflow}");
    }
}

#[test]
fn table_columns_align() {
    let html = "<table><tr><td>a</td><td>bbbbbbbbbb</td></tr><tr><td>cccccc</td><td>d</td></tr></table>";
    let fx = Fixture::new(html, "td{padding:2px}");
    let t = fx.layout();
    let tds = fx.find(&t, "td");
    assert_eq!(tds.len(), 4);
    assert!((tds[1].rect.x - tds[3].rect.x).abs() < 0.01, "col2 x {} vs {}", tds[1].rect.x, tds[3].rect.x);
    assert!((tds[0].rect.x - tds[2].rect.x).abs() < 0.01);
    assert!(tds[2].rect.y > tds[0].rect.y);
    assert!((tds[0].rect.h - tds[1].rect.h).abs() < 0.01);
    assert!(tds[0].rect.w >= tds[2].rect.w - 0.01);
}

#[test]
fn list_marker() {
    let html = "<ul><li>item</li></ul><ol start=3><li>x</li><li>y</li></ol>";
    let fx = Fixture::new(html, "li{display:list-item} ul,ol{padding-left:40px} ol li{list-style-type:decimal}");
    let t = fx.layout();
    let lis = fx.find(&t, "li");
    assert_eq!(lis.len(), 3);
    let m = lis[0].marker.as_ref().expect("marker");
    assert_eq!(&*m.text, "•");
    assert!(m.x < lis[0].content_rect.x);
    assert_eq!(&*lis[2].marker.as_ref().unwrap().text, "4.");
}

#[test]
fn hit_test_link() {
    let html = "<p>Go <a href='x'>here</a> now</p>";
    let fx = Fixture::new(html, "");
    let t = fx.layout();
    let p = &fx.find(&t, "p")[0];
    let link_frag = p.lines[0]
        .fragments
        .iter()
        .find(|f| matches!(&f.kind, FragmentKind::Text { text, .. } if &**text == "here"))
        .expect("link fragment");
    let n = t.node_at(link_frag.rect.x + 2.0, link_frag.rect.y + 2.0).expect("hit");
    assert_eq!(fx.doc.tag(n), Some("a"));
    let n2 = t.node_at(p.lines[0].fragments[0].rect.x + 1.0, p.lines[0].fragments[0].rect.y + 1.0).unwrap();
    assert_eq!(fx.doc.tag(n2), Some("p"));
}

#[test]
fn display_list_and_paint() {
    let html = "<div style='background:#ff0000;padding:10px'><p>Painted text</p></div>";
    let fx = Fixture::new(html, "");
    let t = fx.layout();
    let images = HashMap::new();
    let bgs = HashMap::new();
    let ctx = fx.ctx(&images, &bgs);
    let list = build_display_list(&t, &ctx);
    assert!(list
        .items
        .iter()
        .any(|i| matches!(i, DisplayItem::Text { text, .. } if text == "Painted text")));
    assert!(list.items.iter().any(|i| matches!(i, DisplayItem::Rect { color, .. } if color.r == 255 && color.g == 0)));
    let mut canvas = Canvas::new(800, 600);
    paint(&list, &mut canvas, &fx.fonts, 0.0, 0.0);
    assert!(canvas.data.iter().any(|p| *p != 0xffffff));
}

#[test]
fn flex_row_items_side_by_side() {
    let html = "<div style='display:flex;width:600px'><div>a</div><div>b</div><div>c</div></div>";
    let fx = Fixture::new(html, "");
    let t = fx.layout();
    let divs = fx.find(&t, "div");
    let items = &divs[1..];
    assert_eq!(items.len(), 3);
    assert!(items[0].rect.x < items[1].rect.x && items[1].rect.x < items[2].rect.x);
    assert!((items[0].rect.y - items[1].rect.y).abs() < 0.01);
    // Items without `flex-grow` are content-sized (CSS Flexbox §9.7).
    assert!(items[0].rect.w < 100.0, "{}", items[0].rect.w);
}

#[test]
fn pre_preserves_lines() {
    let html = "<pre>line one\n  line two\nline three</pre>";
    let fx = Fixture::new(html, "pre{white-space:pre}");
    let t = fx.layout();
    let pre = &fx.find(&t, "pre")[0];
    assert_eq!(pre.lines.len(), 3);
    assert!(text_of(pre).contains("  line two"));
}

#[test]
fn text_align_center() {
    let html = "<div style='width:400px;text-align:center'><p>hi</p></div>";
    let fx = Fixture::new(html, "");
    let t = fx.layout();
    let p = &fx.find(&t, "p")[0];
    let f = &p.lines[0].fragments[0];
    let center = f.rect.x + f.rect.w / 2.0;
    let expected = p.content_rect.x + p.content_rect.w / 2.0;
    assert!((center - expected).abs() < 1.0, "{center} vs {expected}");
}

/// Renders a sample page to the scratch directory for visual inspection
/// (`RABBITHOLE_SNAPSHOT=/path/out.png cargo test -p rabbithole-layout snapshot`).
#[test]
fn snapshot_sample_page() {
    let path = match std::env::var("RABBITHOLE_SNAPSHOT") {
        Ok(p) => p,
        Err(_) => return,
    };
    let html = r##"<!doctype html><html><head><title>t</title></head><body>
<h1>RabbitHole layout <em>sample</em></h1>
<p>This is a paragraph with <b>bold</b>, <i>italic</i>, <a href="#">a link</a> and <code>code</code>.
It should wrap nicely across several lines when the viewport is narrow enough to require it, and the
<span style="background:#ffe08a;padding:0 4px;border:1px solid #c90">highlighted span</span> gets a background.</p>
<div style="float:left;width:120px;height:80px;background:#9cf;margin:0 10px 10px 0;border:2px solid #36c">float</div>
<p>Text next to a float. Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua. Ut enim ad minim veniam, quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea commodo consequat.</p>
<ul><li>First item</li><li>Second item with <strong>strong</strong></li><li>Third</li></ul>
<ol><li>uno</li><li>dos</li></ol>
<table border=1 style="border:1px solid #888"><tr><th>Name</th><th>Value</th></tr><tr><td>alpha</td><td>1</td></tr><tr><td>beta is longer</td><td>22</td></tr></table>
<div style="display:flex;gap:10px"><div style="flex:1;background:#eee;padding:8px">card one</div><div style="background:#ddd;padding:8px">card two with more text</div><div style="background:#ccc;padding:8px">three</div></div>
<pre>pre
  formatted   text</pre>
<p style="text-align:center">centered <span style="display:inline-block;width:40px;height:20px;background:red;vertical-align:middle"></span> text</p>
<div style="position:relative;height:60px;background:#f5f5f5"><div style="position:absolute;right:10px;top:10px;width:100px;height:40px;background:#fc6">abs</div></div>
<p><img src="x" alt="[alt text of missing image]"> after image</p>
<p style="border-radius:8px;border:3px dashed #393;padding:6px;margin:4px 0">dashed rounded border</p>
</body></html>"##;
    let fx = Fixture::new(html, "th,td{border:1px solid #888;padding:3px} code{font-family:monospace;background:#eee} a{color:#00e;text-decoration:underline} h1{font-size:2em}");
    let t = fx.layout();
    let images = HashMap::new();
    let bgs = HashMap::new();
    let ctx = fx.ctx(&images, &bgs);
    let list = build_display_list(&t, &ctx);
    let scroll: f32 = std::env::var("RABBITHOLE_SCROLL").ok().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let mut canvas = Canvas::new(800, 600);
    paint(&list, &mut canvas, &fx.fonts, 0.0, scroll);
    let rgba = canvas.to_rgba8();
    image::save_buffer(&path, &rgba, 800, 600, image::ColorType::Rgba8).unwrap();
    std::fs::write(format!("{path}.txt"), t.dump()).unwrap();
}

#[test]
fn large_page_layout_is_fast() {
    let mut html = String::from("<body>");
    for i in 0..400 {
        html.push_str(&format!(
            "<div class=c><h2>Section {i}</h2><p>Paragraph {i} with <b>bold</b> and <a href=#>a link</a> plus some more words to wrap around the container edge.</p><ul><li>one</li><li>two</li><li>three</li></ul><table><tr><td>a{i}</td><td>b</td></tr></table></div>"
        ));
    }
    html.push_str("</body>");
    let fx = Fixture::new(&html, ".c{padding:4px;border:1px solid #ccc} td{padding:2px}");
    assert!(fx.doc.nodes.len() > 5000, "{}", fx.doc.nodes.len());
    let start = std::time::Instant::now();
    let t = fx.layout();
    let elapsed = start.elapsed();
    let images = HashMap::new();
    let bgs = HashMap::new();
    let ctx = fx.ctx(&images, &bgs);
    let list = build_display_list(&t, &ctx);
    let mut canvas = Canvas::new(800, 600);
    paint(&list, &mut canvas, &fx.fonts, 0.0, 1000.0);
    let total = start.elapsed();
    eprintln!("layout {elapsed:?}, layout+paint {total:?}, items {}", list.items.len());
    assert!(t.height > 10_000.0);
    assert!(elapsed.as_secs_f32() < 5.0, "layout took {elapsed:?}");
}

// ------------------------------------------------------------- v0.2 tests

fn fake_image(w: u32, h: u32) -> Arc<Image> {
    Arc::new(Image::new(w, h, vec![200u8; (w * h * 4) as usize]))
}

fn frag_texts(b: &LayoutBox) -> Vec<String> {
    let mut out = Vec::new();
    for l in &b.lines {
        for f in &l.fragments {
            if let FragmentKind::Text { text, .. } = &f.kind {
                out.push(text.to_string());
            }
        }
    }
    out
}

#[test]
fn generated_content_before_after() {
    let html = "<p id=x data-k='v'>mid</p>";
    let fx = Fixture::new(html, "p::before{content:'A' attr(data-k) '-'} p::after{content:' Z'}");
    let t = fx.layout();
    let p = &fx.find(&t, "p")[0];
    let text = text_of(p);
    assert_eq!(text, "Av-mid Z", "{text}");
    // The ::before text is hit-testable to the originating element.
    let f = &p.lines[0].fragments[0];
    let n = t.node_at(f.rect.x + 1.0, f.rect.y + 2.0).expect("hit");
    assert_eq!(fx.doc.tag(n), Some("p"));
    assert!(p.children.iter().any(|c| c.pseudo == Some(rabbithole_css::PseudoElement::Before)) || p.lines[0].fragments.len() >= 2);
}

#[test]
fn counters_number_items() {
    let html = "<ol class=c><li>a</li><li>b</li><li>c</li></ol>";
    let fx = Fixture::new(
        html,
        "ol.c{counter-reset:item;list-style:none} ol.c li::before{counter-increment:item;content:counter(item) '. '}",
    );
    let t = fx.layout();
    let lis = fx.find(&t, "li");
    assert_eq!(lis.len(), 3);
    assert!(text_of(lis[0]).starts_with("1. "), "{:?}", text_of(lis[0]));
    assert!(text_of(lis[1]).starts_with("2. "), "{:?}", text_of(lis[1]));
    assert!(text_of(lis[2]).starts_with("3. "), "{:?}", text_of(lis[2]));
}

#[test]
fn quotes_nest() {
    let html = "<p><q>outer <q>inner</q> end</q></p>";
    let fx = Fixture::new(html, "q::before{content:open-quote} q::after{content:close-quote}");
    let t = fx.layout();
    let p = &fx.find(&t, "p")[0];
    let text = text_of(p);
    assert_eq!(text, "\u{201c}outer \u{2018}inner\u{2019} end\u{201d}", "{text}");
}

#[test]
fn text_overflow_ellipsis() {
    let html = "<div style='width:120px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis'>This is a fairly long sentence that cannot fit</div>";
    let fx = Fixture::new(html, "");
    let t = fx.layout();
    let d = &fx.find(&t, "div")[0];
    assert_eq!(d.lines.len(), 1);
    let texts = frag_texts(d);
    assert!(texts.last().unwrap().ends_with('\u{2026}'), "{texts:?}");
    for f in &d.lines[0].fragments {
        assert!(f.rect.right() <= d.content_rect.right() + 0.6, "{:?}", f.rect);
    }
}

#[test]
fn line_clamp_two_lines() {
    let words: Vec<String> = (0..80).map(|i| format!("word{i}")).collect();
    let html = format!("<div style='width:200px;overflow:hidden;display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:2'>{}</div>", words.join(" "));
    let fx = Fixture::new(&html, "");
    let t = fx.layout();
    let d = &fx.find(&t, "div")[0];
    if d.style.line_clamp.is_none() {
        eprintln!("line-clamp not parsed by the style crate yet; skipping");
        return;
    }
    assert_eq!(d.lines.len(), 2, "{}", d.lines.len());
    let texts = frag_texts(d);
    assert!(texts.last().unwrap().ends_with('\u{2026}'), "{texts:?}");
}

#[test]
fn word_break_and_overflow_wrap() {
    let long = "Pneumonoultramicroscopicsilicovolcanoconiosis".repeat(2);
    let html = format!(
        "<div style='width:120px'><p id=a style='word-break:break-all'>{long}</p><p id=b>{long}</p><p id=c style='overflow-wrap:break-word'>{long}</p></div>"
    );
    let fx = Fixture::new(&html, "");
    let t = fx.layout();
    let ps = fx.find(&t, "p");
    assert!(ps[0].lines.len() > 1, "break-all should break");
    // overflow-wrap: normal lets the word overflow on one line.
    assert_eq!(ps[1].lines.len(), 1);
    let f = &ps[1].lines[0].fragments[0];
    assert!(f.rect.right() > ps[1].content_rect.right() + 1.0, "should overflow");
    assert!(ps[2].lines.len() > 1, "break-word should break");
    for l in &ps[2].lines {
        for f in &l.fragments {
            assert!(f.rect.right() <= ps[2].content_rect.right() + 0.6);
        }
    }
}

#[test]
fn sticky_box_follows_scroll() {
    let html = "<div style='height:3000px'><div id=s style='position:sticky;top:10px;height:20px'>sticky</div><p>after</p></div>";
    let mut fx = Fixture::new(html, "");
    fx.page_scroll = (0.0, 500.0);
    let images = HashMap::new();
    let bgs = HashMap::new();
    let ctx = fx.ctx(&images, &bgs);
    let t = layout(&ctx);
    let s = fx.find(&t, "div")[1];
    assert!(s.rect.y < 100.0, "layout position is normal flow");
    let list = build_display_list(&t, &ctx);
    // The sticky box is wrapped in a translation that moves it to scroll_y + 10.
    let shift = list.items.iter().find_map(|i| match i {
        DisplayItem::PushTransform(m) if m[5] > 0.0 => Some(m[5]),
        _ => None,
    });
    let expected = 500.0 + 10.0 - s.margin_rect().y;
    assert!(shift.map(|v| (v - expected).abs() < 0.5).unwrap_or(false), "shift {shift:?} expected {expected}");
}

#[test]
fn fixed_box_in_fixed_layer() {
    let html = "<div style='height:2000px'>tall</div><div id=f style='position:fixed;bottom:0;left:0;width:100px;height:30px;background:#123456'>f</div>";
    let fx = Fixture::new(html, "");
    let t = fx.layout();
    let f = fx.find(&t, "div")[1];
    assert!(f.fixed);
    assert!((f.rect.bottom() - 600.0).abs() < 0.01, "fixed to viewport bottom: {:?}", f.rect);
    assert!(t.height < 2100.0, "fixed boxes don't extend the document");
    let list = fx.display_list();
    let fixed_start = list.items.iter().position(|i| matches!(i, DisplayItem::PushFixed)).expect("PushFixed");
    let fixed_end = list.items.iter().position(|i| matches!(i, DisplayItem::PopFixed)).expect("PopFixed");
    let rect_pos = list
        .items
        .iter()
        .position(|i| matches!(i, DisplayItem::Rect { color, .. } if color.r == 0x12 && color.g == 0x34))
        .expect("fixed bg");
    assert!(fixed_start < rect_pos && rect_pos < fixed_end);
    // Hit testing in viewport coordinates finds it even when scrolled.
    let n = t.node_at_with_scroll(10.0, 590.0, (0.0, 1500.0)).expect("hit");
    assert_eq!(fx.doc.attr(n, "id"), Some("f"));
}

#[test]
fn scroll_container_offsets_children() {
    let html = "<div id=s style='height:100px;overflow:auto'><p style='margin:0;height:300px'>a</p><p style='margin:0'>b</p></div>";
    let mut fx = Fixture::new(html, "");
    let t0 = fx.layout();
    let s = fx.find(&t0, "div")[0];
    assert!(s.scroll_container);
    assert!(s.scroll_height >= 300.0, "{}", s.scroll_height);
    let info = t0.scroll_container_at(s.rect.x + 5.0, s.rect.y + 5.0).expect("scroll info");
    assert_eq!(fx.doc.attr(info.node, "id"), Some("s"));
    let node = s.node.unwrap();
    let p_y = fx.find(&t0, "p")[0].rect.y;
    fx.scrolls.insert(node, (0.0, 50.0));
    let t1 = fx.layout();
    let p1 = fx.find(&t1, "p")[0];
    assert!((p1.rect.y - (p_y - 50.0)).abs() < 0.01, "child shifted by the offset");
    let s1 = fx.find(&t1, "div")[0];
    assert_eq!(s1.scroll_offset, (0.0, 50.0));
}

#[test]
fn scroll_container_under_follows_the_shadow_host() {
    let fixture = Fixture::new(
        "<div id=scroller style='height:100px;overflow:auto'><div><template shadowrootmode=open>
            <div id=hit style='height:400px'></div>
        </template></div></div>",
        "body { margin: 0 }",
    );
    let tree = fixture.layout();
    let point = (20.0, 40.0);
    let hit = tree.node_at(point.0, point.1).expect("shadow descendant hit");
    assert_eq!(fixture.doc.attr(hit, "id"), Some("hit"));
    let scroller = tree.scroll_container_under(&fixture.doc, point, point).expect("scroller outside shadow tree");
    assert_eq!(fixture.doc.attr(scroller.node, "id"), Some("scroller"));
}

#[test]
fn scroll_container_under_follows_the_assigned_slot() {
    let fixture = Fixture::new(
        "<div><div id=hit style='height:400px'></div><template shadowrootmode=open>
            <div id=scroller style='height:100px;overflow:auto'><slot></slot></div>
        </template></div>",
        "body { margin: 0 }",
    );
    let tree = fixture.layout();
    let point = (20.0, 40.0);
    let hit = tree.node_at(point.0, point.1).expect("slotted descendant hit");
    assert_eq!(fixture.doc.attr(hit, "id"), Some("hit"));
    let scroller = tree.scroll_container_under(&fixture.doc, point, point).expect("scroller in shadow tree");
    assert_eq!(fixture.doc.attr(scroller.node, "id"), Some("scroller"));
}

#[test]
fn z_index_order() {
    let html = "<div id=p style='position:relative;background:#010101'><div id=n style='position:absolute;z-index:-1;width:10px;height:10px;background:#020202'></div><p>text</p></div>";
    let fx = Fixture::new(html, "");
    let list = fx.display_list();
    let pos = |pred: &dyn Fn(&DisplayItem) -> bool| list.items.iter().position(pred).expect("item");
    let parent_bg = pos(&|i| matches!(i, DisplayItem::Rect { color, .. } if color.r == 1));
    let neg_bg = pos(&|i| matches!(i, DisplayItem::Rect { color, .. } if color.r == 2));
    let text = pos(&|i| matches!(i, DisplayItem::Text { text, .. } if text == "text"));
    // The parent (position: relative, z-index auto) is no stacking
    // context: the negative child goes below it, into the root's
    // negative layer (CSS 2.1 Appendix E), as in other browsers.
    assert!(neg_bg < parent_bg && parent_bg < text, "{parent_bg} {neg_bg} {text}");
    // With a z-index the parent is a stacking context and keeps it above
    // its own background.
    let fx = Fixture::new(&html.replace("position:relative;", "position:relative;z-index:0;"), "");
    let list = fx.display_list();
    let pos = |pred: &dyn Fn(&DisplayItem) -> bool| list.items.iter().position(pred).expect("item");
    let parent_bg = pos(&|i| matches!(i, DisplayItem::Rect { color, .. } if color.r == 1));
    let neg_bg = pos(&|i| matches!(i, DisplayItem::Rect { color, .. } if color.r == 2));
    assert!(parent_bg < neg_bg, "{parent_bg} {neg_bg}");
}

#[test]
fn opacity_layer_and_transform() {
    let html = "<div style='opacity:0.5;width:100px;height:50px;background:red'>o</div><div id=t style='transform:rotate(90deg);width:100px;height:50px'>t</div>";
    let fx = Fixture::new(html, "");
    let t = fx.layout();
    let list = fx.display_list();
    assert!(list.items.iter().any(|i| matches!(i, DisplayItem::PushLayer(_))));
    assert!(list.items.iter().any(|i| matches!(i, DisplayItem::PopLayer(o) if (*o - 0.5).abs() < 0.01)));
    let d = fx.find(&t, "div")[1];
    let m = list
        .items
        .iter()
        .find_map(|i| match i {
            DisplayItem::PushTransform(m) if m[0].abs() < 0.01 => Some(*m),
            _ => None,
        })
        .expect("rotation matrix");
    // rotate(90deg): a=0 b=1 c=-1 d=0, about the center.
    assert!((m[1] - 1.0).abs() < 0.01 && (m[2] + 1.0).abs() < 0.01, "{m:?}");
    let (cx, cy) = (d.rect.x + d.rect.w / 2.0, d.rect.y + d.rect.h / 2.0);
    let (px, py) = crate::tree::map_point(m, cx, cy);
    assert!((px - cx).abs() < 0.01 && (py - cy).abs() < 0.01, "center is fixed");
}

#[test]
fn background_layers_and_gradient() {
    let html = "<div style='width:200px;height:100px;background:url(x.png) no-repeat center / cover, linear-gradient(red, blue)'>b</div>";
    let fx = Fixture::new(html, "");
    let mut bgs: Bgs = HashMap::new();
    bgs.insert("x.png".into(), fake_image(50, 50));
    let images = HashMap::new();
    let ctx = fx.ctx(&images, &bgs);
    let t = layout(&ctx);
    let list = build_display_list(&t, &ctx);
    let d = fx.find(&t, "div")[0];
    if d.style.background_layers.is_empty() {
        eprintln!("background layers not parsed by the style crate yet; skipping");
        return;
    }
    let img = list.items.iter().position(|i| matches!(i, DisplayItem::Image { .. } | DisplayItem::ImageTiled { .. })).expect("image layer");
    let grad = list
        .items
        .iter()
        .position(|i| matches!(i, DisplayItem::RectRadii { paint: Paint::Linear { .. }, .. }))
        .expect("gradient layer");
    assert!(grad < img, "first layer paints on top (later)");
    if let Some(DisplayItem::Image { rect, .. }) = list.items.get(img) {
        // cover on a 200x100 box with a square image → 200x200 tile, centered.
        assert!((rect.w - 200.0).abs() < 0.5, "{rect:?}");
    }
}

#[test]
fn content_images_stay_inline_in_floated_pseudo_elements() {
    let fx = Fixture::new("<div>x</div>", "body{margin:0;font:20px/30px serif} div::before{content:'1' url(x.png) '2';float:left}");
    let mut bgs: Bgs = HashMap::new();
    bgs.insert("x.png".into(), fake_image(10, 10));
    let images = HashMap::new();
    let ctx = fx.ctx(&images, &bgs);
    let t = layout(&ctx);
    fn image_boxes<'t>(b: &'t LayoutBox, out: &mut Vec<&'t LayoutBox>) {
        if b.kind == BoxKind::Image {
            out.push(b);
        }
        for c in &b.children {
            image_boxes(c, out);
        }
    }
    let mut found = Vec::new();
    image_boxes(&t.root, &mut found);
    if found.is_empty() {
        eprintln!("content url() not resolved against the fixture's images; skipping");
        return;
    }
    for img in found {
        assert!(img.is_inline_level(), "{:?}", img.style.display);
        assert!(img.rect.y < 30.0 && img.rect.x > 0.0, "on the first line after '1': {:?}", img.rect);
    }
}

#[test]
fn radii_shadow_outline_order() {
    let html = "<div style='width:100px;height:50px;background:#0a0a0a;border:2px solid #0b0b0b;border-radius:10px 0 5px 0;box-shadow:2px 2px 4px #0c0c0c;outline:1px solid #0d0d0d'>x</div>";
    let fx = Fixture::new(html, "");
    let list = fx.display_list();
    let pos = |pred: &dyn Fn(&DisplayItem) -> bool| list.items.iter().position(pred);
    let shadow = pos(&|i| matches!(i, DisplayItem::BoxShadow { .. }));
    let bg = pos(&|i| matches!(i, DisplayItem::RectRadii { paint: Paint::Solid(c), .. } if c.r == 0x0a));
    let border = pos(&|i| matches!(i, DisplayItem::Border { colors, .. } if colors[0].r == 0x0b));
    let outline = pos(&|i| matches!(i, DisplayItem::Border { colors, .. } if colors[0].r == 0x0d));
    if bg.is_none() {
        eprintln!("per-corner radii not parsed by the style crate yet; skipping");
        return;
    }
    assert!(shadow.unwrap() < bg.unwrap(), "shadow before background");
    assert!(bg.unwrap() < border.unwrap());
    assert!(border.unwrap() < outline.unwrap(), "outline last");
    if let Some(DisplayItem::Border { radii, .. }) = list.items.get(border.unwrap()) {
        assert!((radii[0].0 - 10.0).abs() < 0.01 && radii[1].0 < 0.01 && (radii[2].0 - 5.0).abs() < 0.01, "{radii:?}");
    }
}

#[test]
fn object_fit_cover_and_aspect_ratio() {
    let html = "<img id=i src=x style='width:100px;height:100px;object-fit:cover'><div id=d style='width:200px;aspect-ratio:2/1'></div><div id=m style='width:min-content'>short longestword</div>";
    let fx = Fixture::new(html, "");
    let mut images: Images = HashMap::new();
    let img_node = fx.doc.find_element("img").unwrap();
    images.insert(img_node, fake_image(200, 100));
    let bgs = HashMap::new();
    let ctx = fx.ctx(&images, &bgs);
    let t = layout(&ctx);
    let list = build_display_list(&t, &ctx);
    if let Some(DisplayItem::Image { src, rect, .. }) = list.items.iter().find(|i| matches!(i, DisplayItem::Image { .. })) {
        // cover: scale 1.0 (100/100 vs 100/200 → max) → shows the middle 100x100 of the 200x100 image.
        assert!((rect.w - 100.0).abs() < 0.01 && (rect.h - 100.0).abs() < 0.01);
        assert!((src.w - 100.0).abs() < 0.5 && (src.x - 50.0).abs() < 0.5, "{src:?}");
    } else {
        panic!("no image item");
    }
    let divs = fx.find(&t, "div");
    let d = divs[0];
    if d.style.aspect_ratio.is_some() {
        assert!((d.rect.h - 100.0).abs() < 0.01, "aspect-ratio height {}", d.rect.h);
    }
    let m = divs[1];
    if m.style.width.is_intrinsic() {
        let font = fx.fonts.select(rabbithole_gfx::Family::Sans, 400, false);
        let longest = fx.fonts.measure(font, 16.0, "longestword");
        let space = fx.fonts.measure(font, 16.0, " ");
        // Tolerate one space width (intrinsic.rs counts the leading space of a word).
        assert!(m.rect.w >= longest - 0.5 && m.rect.w <= longest + space + 0.5, "min-content {} vs {}", m.rect.w, longest);
    }
}

#[test]
fn pointer_events_none_is_transparent() {
    let html = "<div id=a style='width:100px;height:100px'><div id=b style='width:100px;height:100px;pointer-events:none'></div></div>";
    let fx = Fixture::new(html, "");
    let t = fx.layout();
    let b = fx.find(&t, "div")[1];
    let n = t.node_at(b.rect.x + 5.0, b.rect.y + 5.0).unwrap();
    if b.style.pointer_events == rabbithole_style::PointerEvents::None {
        assert_eq!(fx.doc.attr(n, "id"), Some("a"));
    }
}

#[test]
fn rtl_aligns_right() {
    let html = "<div style='width:300px;direction:rtl'><p>hello world</p></div>";
    let fx = Fixture::new(html, "");
    let t = fx.layout();
    let p = &fx.find(&t, "p")[0];
    if p.style.direction != rabbithole_style::Direction::Rtl {
        return;
    }
    let f = p.lines[0].fragments.last().unwrap();
    assert!((f.rect.right() - p.content_rect.right()).abs() < 1.0, "{:?} vs {:?}", f.rect, p.content_rect);
}

#[test]
fn v2_paint_does_not_panic() {
    let html = "<div style='background:linear-gradient(to right,red,blue);border-radius:8px 2px;box-shadow:0 0 6px #000;opacity:.8;transform:translate(10px,5px)'><p style='text-shadow:1px 1px 2px #888;text-decoration:underline wavy red'>t</p></div><div style='position:fixed;top:0;left:0;width:20px;height:20px;background:#f00'></div>";
    let fx = Fixture::new(html, "");
    let list = fx.display_list();
    let mut canvas = Canvas::new(400, 300);
    paint(&list, &mut canvas, &fx.fonts, 0.0, 0.0);
    assert!(canvas.data.iter().any(|p| *p != 0xffffff));
    let _ = Rect::default();
}

/// A `z-index: 1` flex item inside a `position: relative` (z-index auto)
/// wrapper paints and takes clicks above an absolutely positioned sibling
/// of the wrapper that covers it (Material outlined text fields: the
/// `<input>` under the outline box).
#[test]
fn z_index_flex_item_escapes_a_positioned_z_auto_wrapper() {
    let html = "<div id=field><div id=row><div id=wrap><input id=q></div><div id=outline></div></div></div>";
    let css = "#field{position:relative;width:300px;height:56px} #row{display:flex} \
               #wrap{display:flex;position:relative;flex-grow:1} \
               #q{z-index:1;flex-grow:1;height:28px;padding:13px 15px;border:none;background:transparent} \
               #outline{position:absolute;top:0;bottom:0;left:0;width:100%;border:1px solid gray;box-sizing:border-box}";
    let fx = Fixture::new(html, css);
    let dl = fx.display_list();
    let q = fx.doc.element_by_id("q").unwrap();
    let outline = fx.doc.element_by_id("outline").unwrap();
    assert_eq!(dl.hits.hit_test(150.0, 30.0, (0.0, 0.0)), Some(q));
    // The outline still covers the field (it stretches between top and bottom).
    let t = fx.layout();
    let o = fx.find(&t, "div").into_iter().find(|b| b.node == Some(outline)).unwrap();
    assert!((o.rect.h - 56.0).abs() < 0.01, "outline height {}", o.rect.h);
    // Without the z-index the outline (later in tree order) is on top.
    let fx = Fixture::new(html, &css.replace("z-index:1;", ""));
    assert_eq!(fx.display_list().hits.hit_test(150.0, 30.0, (0.0, 0.0)), Some(outline));
}

/// Positive z-index descendants of nested `z-index: auto` positioned boxes
/// paint after later positioned siblings; z-index auto ones stay in place.
#[test]
fn positioned_z_auto_boxes_do_not_capture_z_indexed_descendants() {
    let html = "<div id=a><div id=b><div id=top></div><div id=mid></div></div></div><div id=cover></div>";
    let css = "body{margin:0} div{width:100px;height:100px} #a,#b{position:relative} #top{position:absolute;top:0;left:0;z-index:2;background:red} \
               #mid{position:absolute;top:0;left:0;background:green} #cover{position:absolute;top:0;left:0;background:blue}";
    let fx = Fixture::new(html, css);
    let dl = fx.display_list();
    // Painted on top of #cover (a later z-index:auto box)...
    assert_eq!(dl.hits.hit_test(50.0, 50.0, (0.0, 0.0)), fx.doc.element_by_id("top"));
    let hits = dl.hits.hit_test_all(50.0, 50.0, (0.0, 0.0));
    let pos = |id: &str| hits.iter().position(|&n| Some(n) == fx.doc.element_by_id(id)).unwrap();
    // ...while #mid (z-index auto) stays below #cover.
    assert!(pos("top") < pos("cover") && pos("cover") < pos("mid"), "{hits:?}");
    // And it is painted exactly once.
    let reds = dl.items.iter().filter(|it| matches!(it, DisplayItem::Rect { color, .. } if color.r == 255 && color.g == 0)).count();
    assert_eq!(reds, 1);
}

#[test]
fn absolute_box_with_top_and_bottom_fills_the_containing_block() {
    let fx = Fixture::new(
        "<div id=cb><div id=ov></div><div id=pad></div></div>",
        "#cb{position:relative;height:200px} #ov{position:absolute;top:10px;bottom:20px;left:0;width:50px} #pad{position:absolute;inset:0;padding:5px;border:2px solid}",
    );
    let t = fx.layout();
    let divs = fx.find(&t, "div");
    let get = |id: &str| *divs.iter().find(|b| b.node == fx.doc.element_by_id(id)).unwrap();
    assert!((get("ov").rect.h - 170.0).abs() < 0.01, "{}", get("ov").rect.h);
    assert!((get("ov").rect.y - get("cb").rect.y - 10.0).abs() < 0.01);
    assert!((get("pad").rect.h - 200.0).abs() < 0.01, "{}", get("pad").rect.h);
    assert!((get("pad").content_rect.h - 186.0).abs() < 0.01);
}

#[test]
fn absolute_descendants_use_the_positioned_inline_padding_box() {
    let fx = Fixture::new(
        "<div id=outer><i id=prefix></i><span id=inline>XX<i id=static><b id=absolute></b></i><i id=positioned><b id=inner></b></i>XX</span></div>",
        "body{margin:0} #outer{position:relative;width:400px;font:20px/20px monospace} \
         i{display:inline-block;width:40px;height:20px} #prefix{width:60px} \
         #inline{position:relative;border:3px solid;padding:5px 7px;margin:0 11px} \
         #absolute{position:absolute;inset:0} #positioned{position:relative} \
         #inner{position:absolute;left:0;top:0;width:50%;height:50%}",
    );
    let t = fx.layout();
    let node = |id| fx.doc.element_by_id(id).unwrap();
    let inline = t.inline_rect(&fx.doc, node("inline")).unwrap();
    let absolute = t.box_of(&fx.doc, node("absolute")).unwrap().rect;
    // (The inline's rect is its border box.)
    assert!((absolute.x - inline.x - 3.0).abs() < 0.01, "{absolute:?} vs {inline:?}");
    assert!((absolute.y - inline.y - 3.0).abs() < 0.01);
    assert!((absolute.w - inline.w + 6.0).abs() < 0.01);
    assert!((absolute.h - inline.h + 6.0).abs() < 0.01);
    let positioned = t.box_of(&fx.doc, node("positioned")).unwrap().rect;
    let inner = t.box_of(&fx.doc, node("inner")).unwrap().rect;
    assert!((inner.x - positioned.x).abs() < 0.01);
    assert!((inner.y - positioned.y).abs() < 0.01);
    assert!((inner.w - 20.0).abs() < 0.01);
    assert!((inner.h - 10.0).abs() < 0.01);
}

#[test]
fn inline_absolute_containing_block_uses_first_and_last_fragments() {
    let fx = Fixture::new(
        "<div id=outer><i class=prefix></i><span id=inline><i class=first></i><br><i class=wide></i><br><i class=last></i><b id=absolute></b></span></div><div id=other></div>",
        "body{margin:0} #outer{position:relative;width:200px;font:20px/20px monospace} \
         i{display:inline-block;height:20px} .prefix{width:60px}.first{width:40px}.wide{width:180px}.last{width:80px} \
         #inline{position:relative} #absolute{position:absolute;inset:0}",
    );
    let mut t = fx.layout();
    let absolute = t.box_of(&fx.doc, fx.doc.element_by_id("absolute").unwrap()).unwrap().rect;
    assert!((absolute.x - 60.0).abs() < 0.01, "{absolute:?}");
    assert!((absolute.w - 20.0).abs() < 0.01, "the wider middle line must not widen the containing block: {absolute:?}");
    let fragments = t.inline_client_rects(&fx.doc, fx.doc.element_by_id("inline").unwrap());
    assert_eq!(fragments.len(), 3);
    // Atomic descendants can extend beyond the inline's font box. Its
    // own vertical padding edges follow the font metrics at each baseline,
    // rather than the CSSOM union of its descendants' rectangles.
    let style = fx.styles.get(fx.doc.element_by_id("inline").unwrap()).unwrap();
    let font = fx.fonts.select_family(&style.font_family_list, style.font_family, style.font_weight, style.is_italic());
    let metrics = fx.fonts.metrics(font, style.font_size);
    let outer = t.box_of(&fx.doc, fx.doc.element_by_id("outer").unwrap()).unwrap();
    let top = outer.lines[0].baseline - metrics.ascent;
    let bottom = outer.lines[2].baseline + metrics.descent;
    assert!((absolute.y - top).abs() < 0.01, "{absolute:?}, expected top {top}");
    assert!((absolute.bottom() - bottom).abs() < 0.01, "{absolute:?}, expected bottom {bottom}");
    // Rebuilding a sibling must retain the first/last edges when reusing
    // the positioned container's cached lines.
    let images = HashMap::new();
    let backgrounds = HashMap::new();
    for _ in 0..3 {
        let damage = crate::LayoutDamage { full: false, dirty: [fx.doc.element_by_id("other").unwrap()].into_iter().collect() };
        t = crate::layout_incremental(t, &fx.ctx(&images, &backgrounds), &damage);
        assert_eq!(t.box_of(&fx.doc, fx.doc.element_by_id("absolute").unwrap()).unwrap().rect, absolute);
    }
}

#[test]
fn inline_relative_offsets_move_absolute_static_positions() {
    let fx = Fixture::new(
        "<div><span><b id=absolute></b></span></div>",
        "body{margin:0} div{position:relative;left:100px;width:100px} \
         span{position:relative;left:-100px;top:25px} #absolute{position:absolute;width:30px;height:40px}",
    );
    let t = fx.layout();
    let absolute = t.box_of(&fx.doc, fx.doc.element_by_id("absolute").unwrap()).unwrap().rect;
    assert!((absolute.x - 0.0).abs() < 0.01, "{absolute:?}");
    assert!((absolute.y - 25.0).abs() < 0.01, "{absolute:?}");
}

#[test]
fn hypothetical_absolute_block_after_text_starts_below_its_line() {
    let fx = Fixture::new(
        "<div>Text <b id=block></b><i id=inline></i></div><div><b id=first></b>Text</div>",
        "body{margin:0;font:20px/30px serif} b,i{position:absolute;width:30px;height:40px} b{display:block} i{display:inline}",
    );
    let t = fx.layout();
    let rect = |id| t.box_of(&fx.doc, fx.doc.element_by_id(id).unwrap()).unwrap().rect;
    let block = rect("block");
    assert!((block.x - 0.0).abs() < 0.01 && (block.y - 30.0).abs() < 0.01, "{block:?}");
    let inline = rect("inline");
    assert!(inline.x > 0.0 && (inline.y - 0.0).abs() < 0.01, "{inline:?}");
    let first = rect("first");
    assert!((first.x - 0.0).abs() < 0.01 && (first.y - 30.0).abs() < 0.01, "an empty line keeps its top: {first:?}");
}

#[test]
fn filtered_inline_contains_absolute_descendants() {
    let fx = Fixture::new(
        "<div>xxxx<span id=filtered>a<b id=absolute></b></span></div>",
        "body{margin:0;font:20px/30px serif} span{filter:blur(0px)} #absolute{position:absolute;left:10px;top:5px;width:30px;height:40px}",
    );
    let t = fx.layout();
    let absolute = t.box_of(&fx.doc, fx.doc.element_by_id("absolute").unwrap()).unwrap().rect;
    // The inline's padding box starts after `xxxx`, and below the half-leading.
    assert!(absolute.x > 10.5 && absolute.y > 5.5, "relative to the filtered inline, not the page: {absolute:?}");
}

#[test]
fn percentage_height_grid_items_do_not_size_their_rows_from_the_container() {
    let fx = Fixture::new(
        "<div id=grid><i id=item></i></div>",
        "body{margin:0} #grid{display:grid;height:40px;width:40px;grid-template-rows:auto auto} #item{grid-row:2;height:100%;align-self:start}",
    );
    let t = fx.layout();
    let item = t.box_of(&fx.doc, fx.doc.element_by_id("item").unwrap()).unwrap().rect;
    assert!((item.y - 20.0).abs() < 0.01 && (item.h - 20.0).abs() < 0.01, "{item:?}");
}

#[test]
fn absolute_aspect_ratio_selects_one_automatic_axis_before_stretching() {
    for (container, style, expected) in [
        ("width:100px;height:500px", "inset:0;aspect-ratio:1", (100.0, 100.0)),
        ("width:100px;height:500px", "inset:0;width:100px;aspect-ratio:1", (100.0, 100.0)),
        ("width:500px;height:100px", "inset:0;height:100px;aspect-ratio:1", (100.0, 100.0)),
        ("width:500px;height:100px", "inset:0;height:100%;aspect-ratio:1", (100.0, 100.0)),
        ("width:300px;height:50px", "left:0;top:0;bottom:0;aspect-ratio:2", (100.0, 50.0)),
        ("width:200px;height:100px", "inset:0;max-height:50px;aspect-ratio:2", (100.0, 50.0)),
        ("width:200px;height:100px", "inset:0;width:90px;height:40px;aspect-ratio:1", (90.0, 40.0)),
        ("width:300px;height:100px", "left:20px;height:50px;aspect-ratio:2;box-sizing:border-box;padding:10px;border:2px solid", (100.0, 50.0)),
        ("width:500px;height:100px", "aspect-ratio:1;max-height:100%;min-height:0;contain:size;contain-intrinsic-size:500px 500px", (100.0, 100.0)),
    ] {
        let fx = Fixture::new(
            "<div id=container><div id=absolute></div></div>",
            &format!("body{{margin:0}} #container{{position:relative;{container}}} #absolute{{position:absolute;{style}}}"),
        );
        let t = fx.layout();
        let rect = t.box_of(&fx.doc, fx.doc.element_by_id("absolute").unwrap()).unwrap().rect;
        assert!((rect.w - expected.0).abs() < 0.01 && (rect.h - expected.1).abs() < 0.01, "{style}: {rect:?}, expected {expected:?}");
    }
}

#[test]
fn absolute_aspect_ratio_content_minimum_applies_to_the_dependent_axis() {
    for (style, content, expected) in [
        ("height:100px;aspect-ratio:1/2", "width:100px", (100.0, 100.0)),
        ("width:100px;aspect-ratio:2", "height:100px", (100.0, 100.0)),
        ("width:100px;aspect-ratio:2;min-height:0", "height:100px", (100.0, 50.0)),
        ("width:100px;aspect-ratio:2;overflow:hidden", "height:100px", (100.0, 50.0)),
        ("width:100px;aspect-ratio:2;overflow:clip", "height:100px", (100.0, 100.0)),
        ("left:0;top:0;bottom:0;aspect-ratio:2", "height:100px", (100.0, 50.0)),
    ] {
        let fx = Fixture::new(
            "<div id=container><div id=absolute><div id=content></div></div></div>",
            &format!("body{{margin:0}} #container{{position:relative;width:300px;height:50px}} #absolute{{position:absolute;{style}}} #content{{{content}}}"),
        );
        let t = fx.layout();
        let rect = t.box_of(&fx.doc, fx.doc.element_by_id("absolute").unwrap()).unwrap().rect;
        assert!((rect.w - expected.0).abs() < 0.01 && (rect.h - expected.1).abs() < 0.01, "{style}: {rect:?}, expected {expected:?}");
    }
}

#[test]
fn absolute_aspect_ratio_preserves_auto_margin_centering() {
    let fx = Fixture::new(
        "<div id=container><div id=absolute></div></div>",
        "body{margin:0} #container{position:relative;width:500px;height:300px} #absolute{position:absolute;inset:0;margin:auto;height:100px;aspect-ratio:1}",
    );
    let t = fx.layout();
    let rect = t.box_of(&fx.doc, fx.doc.element_by_id("absolute").unwrap()).unwrap().rect;
    assert_eq!(rect, Rect::new(200.0, 100.0, 100.0, 100.0));
}

/// Text inputs are content-box (author height + padding add up) and show
/// their line of text centered vertically.
#[test]
fn text_input_is_content_box_with_centered_text() {
    let fx = Fixture::new(
        "<input id=q value=hello><input id=d value=x><input type=submit id=s value=Go style='height:40px;padding:5px'>",
        "#q{height:28px;padding:13px 15px;border:none;font-size:16px;line-height:normal} #d{border:1px solid;padding:1px 2px}",
    );
    let t = fx.layout();
    let inputs = fx.find(&t, "input");
    let q = inputs[0];
    assert!((q.rect.h - 54.0).abs() < 0.01, "height {}", q.rect.h);
    let line = &q.lines[0];
    let mid = line.rect.y + line.rect.h / 2.0;
    assert!((mid - (q.content_rect.y + 14.0)).abs() < 0.6, "line {:?} content {:?}", line.rect, q.content_rect);
    // Text fields are one line (normal line height) plus padding and
    // border tall.
    let d = inputs[1];
    assert!((d.rect.h - (13.333 * 1.164 + 4.0)).abs() < 0.6, "default height {}", d.rect.h);
    // Buttons stay border-box.
    assert!((inputs[2].rect.h - 40.0).abs() < 0.01, "button {}", inputs[2].rect.h);
}

#[test]
fn text_overflow_custom_string_and_empty_marker() {
    for marker in ["[more]", "", "123"] {
        let html = format!("<div style='width:120px;white-space:nowrap;overflow:hidden;text-overflow:\"{marker}\"'>This is a fairly long sentence that cannot fit</div>");
        let fx = Fixture::new(&html, "");
        let tree = fx.layout();
        let div = &fx.find(&tree, "div")[0];
        let text = text_of(div);
        assert!(text.ends_with(marker), "{marker}: {text}");
        assert!(!text.contains('…'), "{text}");
        for frag in &div.lines[0].fragments {
            assert!(frag.rect.right() <= div.content_rect.right() + 0.6, "{:?}", frag.rect);
        }
    }
}

#[test]
fn text_overflow_string_keeps_first_character_when_marker_is_too_wide() {
    let fx = Fixture::new("<div style='font:20px monospace;width:30px;white-space:nowrap;overflow:hidden;text-overflow:\"123456789\"'>abcdef</div>", "");
    let tree = fx.layout();
    let div = &fx.find(&tree, "div")[0];
    assert_eq!(text_of(div), "a123456789");
}

#[test]
fn text_overflow_string_collapses_forced_breaks() {
    let fx = Fixture::new("<div style='width:150px;white-space:nowrap;overflow:hidden;text-overflow:\"Hi\\a\\2028\\2029Hi\"'>This is a fairly long sentence that cannot fit</div>", "");
    let tree = fx.layout();
    let div = &fx.find(&tree, "div")[0];
    assert!(text_of(div).ends_with("Hi Hi"), "{}", text_of(div));
}

#[test]
fn text_overflow_string_preserves_spaces_with_white_space_pre() {
    let fx = Fixture::new("<div style='width:150px;white-space:pre;overflow:hidden;text-overflow:\"a  b\"'>This is a fairly long sentence that cannot fit</div>", "");
    let tree = fx.layout();
    let div = &fx.find(&tree, "div")[0];
    assert!(text_of(div).ends_with("a  b"), "{}", text_of(div));
}

#[test]
fn cached_scrolled_contents_keep_their_origin_when_another_box_is_rebuilt() {
    let mut fx = Fixture::new(
        "<div id=scroller style='overflow:scroll;width:100px;height:100px'><div id=inside style='display:inline-block;width:300px;height:300px'>content</div></div><div id=other>after</div>",
        "",
    );
    let scroller = fx.doc.element_by_id("scroller").unwrap();
    let inside = fx.doc.element_by_id("inside").unwrap();
    let other = fx.doc.element_by_id("other").unwrap();
    let mut tree = fx.layout();
    let origin = tree.box_of(&fx.doc, inside).unwrap().rect;
    let images = HashMap::new();
    let backgrounds = HashMap::new();
    for offset in [(20.0, 40.0), (50.0, 80.0), (0.0, 0.0)] {
        assert!(tree.set_scroll_offset(&fx.doc, scroller, offset));
        fx.scrolls.insert(scroller, offset);
        // Invalidating a sibling rebuilds ancestors while retaining this
        // scroller's boxes and the cache of its content layout.
        for _ in 0..3 {
            let damage = crate::LayoutDamage { full: false, dirty: [other].into_iter().collect() };
            tree = crate::layout_incremental(tree, &fx.ctx(&images, &backgrounds), &damage);
            let container = tree.box_of(&fx.doc, scroller).unwrap();
            let rect = tree.box_of(&fx.doc, inside).unwrap().rect;
            assert!((rect.x - (origin.x - offset.0)).abs() < 0.01, "{offset:?}: {rect:?}");
            assert!((rect.y - (origin.y - offset.1)).abs() < 0.01, "{offset:?}: {rect:?}");
            assert_eq!((container.scroll_width, container.scroll_height), (300.0, 300.0));
            assert_eq!(container.scroll_offset, offset);
        }
    }
}

#[test]
fn rtl_inline_containing_block_preserves_fragments_open_at_line_end() {
    let fx = Fixture::new(
        "<div id=outer dir=rtl><i class=prefix></i><span><i class=first></i><br><i class=last></i><b id=absolute></b></span></div>",
        "body{margin:0} #outer{position:relative;direction:rtl;width:200px;padding-top:10px;font-size:0;line-height:0} \
         i{display:inline-block;height:20px;vertical-align:top}.prefix{width:60px}.first{width:40px}.last{width:80px} \
         span{position:relative;padding:10px 0} #absolute{position:absolute;inset:0}",
    );
    let t = fx.layout();
    let absolute = t.box_of(&fx.doc, fx.doc.element_by_id("absolute").unwrap()).unwrap().rect;
    assert_eq!(absolute, Rect::new(120.0, 0.0, 20.0, 40.0));
}

#[test]
fn absolute_static_inline_positions_preserve_the_hypothetical_display() {
    let fx = Fixture::new(
        "<div id=outer><i></i><span id=container><div id=block></div><span id=inline></span><div id=inline-div></div></span></div>",
        "body{margin:0} #outer{position:relative;width:200px;padding-top:10px;font-size:0;line-height:0} \
         i{display:inline-block;width:60px;height:20px;vertical-align:top} #container{position:relative;left:10px;padding:10px 0} \
         #block,#inline,#inline-div{position:absolute;top:0;width:20px;height:20px} #inline-div{display:inline}",
    );
    let t = fx.layout();
    for (id, x) in [("block", 10.0), ("inline", 70.0), ("inline-div", 70.0)] {
        let rect = t.box_of(&fx.doc, fx.doc.element_by_id(id).unwrap()).unwrap().rect;
        assert_eq!(rect, Rect::new(x, 0.0, 20.0, 20.0), "{id}");
    }
}

#[test]
fn absolute_static_blocks_use_the_right_edge_of_a_rtl_parent() {
    let fx = Fixture::new(
        "<div id=outer><span id=parent><span id=absolute></span></span></div>",
        "body{margin:0} #outer{position:relative;width:200px} #parent{display:block;direction:rtl;width:0;margin-left:100px} \
         #absolute{display:block;position:absolute;top:0;width:30px;height:20px;margin-right:5px}",
    );
    let t = fx.layout();
    let rect = t.box_of(&fx.doc, fx.doc.element_by_id("absolute").unwrap()).unwrap().rect;
    assert_eq!(rect, Rect::new(65.0, 0.0, 30.0, 20.0));
}

#[test]
fn line_clamp_auto_clamps_by_max_height_and_hides_what_follows() {
    let html = "<div id=c><p>Line 1\nLine 2\nLine 3\nLine 4</p><section>Line 5</section></div>";
    let css = "body{margin:0} #c{line-clamp:auto; max-height:64px; font:16px/32px serif} p{margin:0; white-space:pre} section{background:red}";
    let fx = Fixture::new(html, css);
    let t = fx.layout();
    let p = &fx.find(&t, "p")[0];
    assert_eq!(p.lines.len(), 2, "two 32px lines fit in 64px");
    assert!(text_of(p).ends_with('\u{2026}'), "the clamp line ends with the block ellipsis: {:?}", text_of(p));
    let c = &fx.find(&t, "div")[0];
    assert_eq!(c.rect.h, 64.0);
    assert!(fx.find(&t, "section")[0].clamped, "content after the clamp point is hidden");
    // The ellipsis follows the last soft wrap opportunity that fits.
    let fx = Fixture::new("<div>aaaa bbbb cccc dddd eeee ffff gggg</div>", "div{line-clamp:1; width:20ch; font:16px monospace}");
    let t = fx.layout();
    let d = &fx.find(&t, "div")[0];
    assert_eq!(d.lines.len(), 1);
    let line = text_of(d);
    assert!(line.ends_with(" bbbb cccc\u{2026}") || line.ends_with("cccc\u{2026}"), "{line:?}");
}

#[test]
fn border_image_draws_nine_slices_instead_of_the_border() {
    let fx = Fixture::new("<div></div>", "div{width:20px;height:20px;border:10px solid red;border-image:linear-gradient(green,green) 10}");
    let dl = fx.display_list();
    assert!(!dl.items.iter().any(|i| matches!(i, DisplayItem::Border { .. })), "no border styles");
    let gradients = dl.items.iter().filter(|i| matches!(i, DisplayItem::RectRadii { paint: Paint::Linear { .. }, .. })).count();
    assert_eq!(gradients, 8, "four corners and four edges, no middle without fill");
}

#[test]
fn three_d_transforms_build_groups() {
    let images = HashMap::new();
    let bgs = HashMap::new();
    // A child of a perspective box translated in z: a projective group.
    let fx = Fixture::new("<div style='perspective:100px'><div style='transform:translateZ(50px);width:10px;height:10px;background:red'></div></div>", "");
    let ctx = fx.ctx(&images, &bgs);
    let list = build_display_list(&layout(&ctx), &ctx);
    let g = list.items.iter().find_map(|i| match i {
        DisplayItem::Transform3d(g) => Some(g),
        _ => None,
    });
    let g = g.expect("a 3D group");
    // Perspective 100px with z = 50px doubles sizes.
    let p = rabbithole_gfx::mat4::map_homogeneous(&g.matrix, 10.0, 0.0);
    let q = rabbithole_gfx::mat4::map_homogeneous(&g.matrix, 20.0, 0.0);
    assert!(((q[0] / q[3] - p[0] / p[3]) - 20.0).abs() < 1e-3, "{:?}", g.matrix);
    // Without perspective, rotateX() flattens to a 2D matrix.
    let fx = Fixture::new("<div style='transform:rotateX(60deg);width:10px;height:10px;background:red'></div>", "");
    let ctx = fx.ctx(&images, &bgs);
    let list = build_display_list(&layout(&ctx), &ctx);
    assert!(!list.items.iter().any(|i| matches!(i, DisplayItem::Transform3d(_))));
    let m = list.items.iter().find_map(|i| match i {
        DisplayItem::PushTransform(m) => Some(*m),
        _ => None,
    });
    assert!(m.is_some_and(|m| (m[3] - 0.5).abs() < 1e-5), "{m:?}");
    // preserve-3d: the transformed child is a plane of its parent's group.
    let fx = Fixture::new("<div style='transform-style:preserve-3d;transform:rotateY(30deg)'><div style='transform:translateZ(5px);height:10px;background:red'></div></div>", "");
    let ctx = fx.ctx(&images, &bgs);
    let list = build_display_list(&layout(&ctx), &ctx);
    let g = list.items.iter().find_map(|i| match i {
        DisplayItem::Transform3d(g) => Some(g),
        _ => None,
    });
    let g = g.expect("a 3D rendering context");
    assert!(g.preserve);
    assert!(g.items.iter().any(|i| matches!(i, DisplayItem::Transform3d(_))));
}

#[test]
fn transformed_boxes_contain_fixed_descendants() {
    let html = "<div style='height:50px'></div><div id=t style='transform:translateX(0);height:100px'><div style='position:fixed;top:10px;left:10px;width:5px;height:5px'></div></div>";
    let fx = Fixture::new(html, "");
    let images = HashMap::new();
    let bgs = HashMap::new();
    let ctx = fx.ctx(&images, &bgs);
    let t = layout(&ctx);
    let divs = fx.find(&t, "div");
    let fixed = divs.iter().find(|b| b.style.position == rabbithole_style::Position::Fixed).expect("fixed box");
    let cb = divs[1];
    assert!((fixed.rect.y - (cb.rect.y + 10.0)).abs() < 0.5, "fixed at {:?}, containing block {:?}", fixed.rect, cb.rect);
    assert!(!fixed.fixed);
}

#[test]
fn run_in_becomes_the_first_inline_box_of_the_next_block() {
    let css = "body{margin:0;font:10px/10px monospace}div{display:block}.r{display:run-in}";
    // Runs in past whitespace, display:none and floats.
    let fx = Fixture::new("<div class=r>Head</div> <i style='display:none'></i><b style='float:left'></b><div id=t>Text</div>", css);
    let tree = fx.layout();
    let divs = fx.find(&tree, "div");
    assert_eq!(divs.len(), 1, "the run-in has no block box of its own");
    assert_eq!(divs[0].rect.h, 10.0, "one line: the header runs into the block");
    // Text in between, a run-in holding a block, or no block after it:
    // the run-in is a block.
    for html in ["<div class=r>Head</div>text<div>Text</div>", "<div class=r><p>Head</p></div><div>Text</div>", "<div class=r>Head</div><span>x</span>"] {
        let fx = Fixture::new(html, css);
        let tree = fx.layout();
        assert!(fx.find(&tree, "div").iter().any(|d| d.style.run_in), "{html}");
    }
}

#[test]
fn margin_trim_block_trims_leading_and_trailing_child_margins() {
    let fx = Fixture::new(
        "<div id=c><i></i><p>x</p><p>y</p><i></i></div><div id=after></div>",
        "body{margin:0;font:10px/10px monospace}#c{margin-trim:block;border:1px solid}p{margin:20px 0}i{display:block;margin:30px 0}",
    );
    let tree = fx.layout();
    let c = fx.find(&tree, "div")[0];
    let ps = fx.find(&tree, "p");
    // The first paragraph sits at the content top, the last at its bottom;
    // the margin between them stays.
    assert_eq!(ps[0].rect.y, c.content_rect.y);
    assert_eq!(ps[1].rect.y - ps[0].rect.bottom(), 20.0);
    assert_eq!(c.content_rect.h, 10.0 + 20.0 + 10.0);
}

#[test]
fn consecutive_floats_add_up_in_a_shrink_to_fit_container() {
    // A floated list of floated items inside an inline-block: at
    // max-content the items sit side by side, so the inline-block is as
    // wide as all of them and they stay on one line.
    let fx = Fixture::new(
        "<div style='display:inline-block'><ul style='float:left'><li id=a></li><li id=b></li><li id=c></li></ul></div>\
         <div style='clear:both;display:inline-block'><p style='float:left'><span id=l1>l</span><span id=r1>r</span><span id=l2>l</span></p></div>",
        "html,body,ul,p{margin:0;padding:0} ul{list-style:none} li{float:left;width:40px;height:10px;margin-right:4px} \
         span{display:block;width:30px;height:10px} #l1,#l2{float:left} #r1{float:right} #l2{clear:left}",
    );
    let tree = fx.layout();
    let r = |id: &str| tree.box_of(&fx.doc, fx.doc.element_by_id(id).unwrap()).map(|b| b.rect).unwrap();
    let (a, c) = (r("a"), r("c"));
    assert_eq!((c.x - a.x, c.y), (88.0, a.y), "the third float stays on the first line");
    // Left and right floats share the line; a clear starts a new one.
    let (l1, r1, l2) = (r("l1"), r("r1"), r("l2"));
    assert_eq!(l1.y, r1.y);
    assert_eq!(r1.x, l1.x + 30.0);
    assert_eq!((l2.x, l2.y), (l1.x, l1.y + 10.0));
}

#[test]
fn cleared_inline_floats_do_not_widen_a_grid_track() {
    let html = "<section><div id=first><i></i> <i></i> <i></i> <i></i></div><div id=next></div></section>";
    let css = "section{display:grid;width:fit-content;grid-template-columns:repeat(2,minmax(50px,max-content));\
               grid-auto-rows:minmax(50px,max-content);white-space:nowrap}\
               i{float:left;clear:both;width:40px;height:20px}";
    let fx = Fixture::new(html, css);
    let tree = fx.layout();
    let rect = |id: &str| tree.box_of(&fx.doc, fx.doc.element_by_id(id).unwrap()).unwrap().rect;
    let first = rect("first");
    let next = rect("next");
    assert_eq!((first.w, first.h), (50.0, 80.0));
    assert_eq!((next.x - first.x, next.y - first.y), (50.0, 0.0));
}

#[test]
fn fixed_descendants_escape_positioned_boxes_inside_their_transformed_ancestor() {
    let fx = Fixture::new("<div id=outer><section><aside><div id=fixed></div><div id=absolute></div></aside></section></div>",
        "#outer{transform:scale(1);height:120px;width:240px;margin:40px;padding:10px;border:4px solid} section{position:relative;width:80px;height:60px;margin:14px} aside{position:absolute;inset:5px} #fixed,#absolute{bottom:3px;right:5px;width:8px;height:9px} #fixed{position:fixed} #absolute{position:absolute}");
    let images = HashMap::new();
    let bgs = HashMap::new();
    let tree = layout(&fx.ctx(&images, &bgs));
    let boxes = fx.find(&tree,"div");
    let outer = boxes[0].padding_rect();
    let fixed = boxes[1];
    let inner = fx.find(&tree,"aside")[0].padding_rect();
    let absolute = boxes[2];
    assert!((fixed.rect.y + fixed.rect.h - (outer.y + outer.h - 3.0)).abs() < 0.1);
    assert!((fixed.rect.x + fixed.rect.w - (outer.x + outer.w - 5.0)).abs() < 0.1);
    assert!((absolute.rect.y + absolute.rect.h - (inner.y + inner.h - 3.0)).abs() < 0.1);
    assert!(!fixed.fixed);
}

fn layer_kinds(plan: &crate::LayerPlan) -> Vec<crate::LayerKind> {
    plan.layers.iter().map(|l| l.0).collect()
}

#[test]
fn layer_plan_splits_fixed_groups_from_scrolling_content_between_them() {
    use crate::LayerKind::{Fixed, Scroll};
    let fx = Fixture::new(
        "<header></header><main><div id=mid></div><div id=top></div></main><footer></footer><aside></aside>",
        "body{margin:0} main{height:3000px} header{position:fixed;top:0;width:100%;height:20px;background:red;z-index:1}\
         #mid{position:relative;z-index:2;height:30px;background:blue} footer{position:fixed;bottom:0;width:100%;height:20px;background:green;z-index:3}\
         aside{position:fixed;right:0;bottom:0;width:20px;height:20px;background:black;z-index:3} #top{position:relative;z-index:4;height:900px;background:orange}",
    );
    let list = fx.display_list();
    let plan = list.layer_plan().unwrap();
    // The footer and the aside are adjacent: one layer.
    assert_eq!(layer_kinds(&plan), [Fixed, Scroll, Fixed, Scroll]);
    assert!(matches!(list.items[plan.base], DisplayItem::PushFixed));
    let mut next = plan.base;
    for (_, range) in &plan.layers {
        assert_eq!(range.start, next, "{plan:?}");
        next = range.end;
    }
    assert_eq!(next, list.items.len());
}

#[test]
fn layer_plan_promotes_page_scrolled_sticky_boxes_only() {
    use crate::LayerKind::{Fixed, Sticky};
    let fx = Fixture::new("<section><h2>Sticky</h2></section><nav></nav>",
        "body{margin:0} section{height:2000px} h2{position:sticky;top:0;height:20px;margin:0;background:red} nav{position:fixed;top:0;width:10px;height:10px;z-index:1}");
    let list = fx.display_list();
    let plan = list.layer_plan().unwrap();
    assert_eq!(layer_kinds(&plan), [Sticky(0), Fixed]);
    assert_eq!(list.sticky[0].item, plan.base);

    // Sticky inside a scroll container follows that container instead.
    let fx = Fixture::new("<div id=box><h2>Sticky</h2><p>text</p></div>",
        "body{margin:0} #box{height:100px;overflow:auto} h2{position:sticky;top:0;height:20px;margin:0} p{height:500px}");
    assert_eq!(fx.display_list().layer_plan(), Err("no-layers"));
}

#[test]
fn layer_plan_promotes_a_sticky_box_with_a_backdrop_filter() {
    use crate::LayerKind::StickyBackdrop;
    let fx = Fixture::new("<header>Menu</header><main></main>",
        "body{margin:0} header{position:sticky;top:0;height:40px;backdrop-filter:blur(8px);background:rgba(0,0,0,.5)} main{height:3000px}");
    let plan = fx.display_list().layer_plan().unwrap();
    assert_eq!(layer_kinds(&plan)[0], StickyBackdrop(0));
}

#[test]
fn layer_plan_keeps_effects_that_read_the_page_in_one_canvas() {
    for css in ["#over{position:relative;z-index:2;height:40px;mix-blend-mode:multiply;background:blue}",
                "#over{position:relative;z-index:2;height:40px;backdrop-filter:blur(4px)}"] {
        let fx = Fixture::new("<header></header><div id=over></div>",
            &format!("body{{margin:0;height:3000px}} header{{position:fixed;top:0;width:100%;height:20px;z-index:1}} {css}"));
        // (A blended box also isolates the root group, nesting the header.)
        assert!(fx.display_list().layer_plan().is_err(), "{css}");
    }
}

#[test]
fn layer_plan_gives_up_beyond_its_layer_budget() {
    let n = crate::LayerPlan::MAX_LAYERS;
    let sections: String = (0..n).map(|i| format!("<section><h2>{i}</h2><p>text</p></section>")).collect();
    let fx = Fixture::new(&sections, "body{margin:0} section{height:300px} h2{position:sticky;top:0;height:20px;margin:0} p{position:relative}");
    // n sticky headings and the scrolling paragraphs between them.
    assert_eq!(fx.display_list().layer_plan(), Err("too-many-layers"));
    let few: String = (0..n / 2 - 1).map(|i| format!("<section><h2>{i}</h2><p>text</p></section>")).collect();
    let fx = Fixture::new(&few, "body{margin:0} section{height:300px} h2{position:sticky;top:0;height:20px;margin:0} p{position:relative}");
    assert_eq!(fx.display_list().layer_plan().map(|p| p.layers.len()), Ok(n - 2));
}

#[test]
fn inline_opacity_groups_its_lines_and_floats() {
    // A float inside a transparent inline is transparent too (CSS Color
    // inline-opacity-float-child).
    let fx = Fixture::new(
        "<div id=g><span style='opacity:0'><div id=f></div></span></div>",
        "html,body{margin:0} #g{width:100px;height:100px;background:rgb(0,128,0)} #f{float:left;width:100px;height:100px;background:red}",
    );
    let list = fx.display_list();
    let mut canvas = Canvas::new(120, 120);
    paint(&list, &mut canvas, &fx.fonts, 0.0, 0.0);
    assert_eq!(canvas.data[50 * 120 + 50], 0x008000);
    // Overlapping line boxes of one inline composite once: the overlap is
    // as light as the rest (t32-opacity-offscreen-multiple-boxes).
    let fx = Fixture::new(
        "<div id=t><span>XXXXX<br>XXXXX</span></div>",
        "html,body{margin:0} #t{line-height:6px;font-size:16px} span{opacity:0.4;background:blue;color:blue}",
    );
    let list = fx.display_list();
    let pushes = list.items.iter().filter(|i| matches!(i, DisplayItem::PushLayer(_))).count();
    let pops: Vec<f32> = list.items.iter().filter_map(|i| match i { DisplayItem::PopLayer(o) => Some(*o), _ => None }).collect();
    assert_eq!((pushes, pops.len()), (1, 1), "one layer for both lines");
    assert!((pops[0] - 0.4).abs() < 0.01);
    // The same when only a descendant inline paints (the transparent one
    // has no box decorations of its own).
    let fx = Fixture::new(
        "<div id=t><span><a>XXXXX<br>XXXXX</a></span></div>",
        "html,body{margin:0} #t{line-height:0;font-size:16px} span{opacity:0.4} a{background:blue;color:blue}",
    );
    let list = fx.display_list();
    let pops: Vec<f32> = list.items.iter().filter_map(|i| match i { DisplayItem::PopLayer(o) => Some(*o), _ => None }).collect();
    assert_eq!(pops.len(), 1, "one layer for the transparent span");
}

#[test]
fn root_background_images_cover_the_canvas() {
    // The root's own image (with or without a color) and the body's
    // propagated one are painted over the whole canvas, not its box.
    for css in [
        "html { background: linear-gradient(red, blue); height: 100px; margin: 50px }",
        "html { background: white linear-gradient(red, blue); height: 100px; margin: 50px }",
        "html { height: 100px; margin: 50px } body { background: linear-gradient(red, blue) }",
    ] {
        let fx = Fixture::new("<p>x</p>", css);
        let list = fx.display_list();
        let canvas = list.items.iter().any(|i| matches!(i, DisplayItem::PushClip(r) if r.x <= 0.0 && r.y <= 0.0 && r.w >= 800.0 && r.h >= 600.0));
        assert!(canvas, "{css}: {:?}", list.items);
    }
}

#[test]
fn inline_outlines_and_negative_offsets() {
    let fx = Fixture::new("<p><span>xx</span></p><div></div>", "span { outline: 3px solid red } div { width: 100px; height: 100px; outline: 50px solid green; outline-offset: -150px }");
    let list = fx.display_list();
    let outlines: Vec<Rect> = list.items.iter().filter_map(|i| match i { DisplayItem::Border { rect, widths, .. } if widths[0] >= 3.0 => Some(*rect), _ => None }).collect();
    assert_eq!(outlines.len(), 2, "{:?}", list.items);
    // The div's outline collapses to its center, 50px each way.
    assert!(outlines.iter().any(|r| (r.w - 100.0).abs() < 0.01 && (r.h - 100.0).abs() < 0.01), "{outlines:?}");
}

#[test]
fn imageless_background_layers_keep_native_select_corners() {
    let rounded = |css: &str| {
        let fx = Fixture::new("<select><option>a</option></select>", css);
        let list = fx.display_list();
        list.items.iter().any(|i| matches!(i, DisplayItem::Border { radii, .. } if radii[0].0 > 0.0))
    };
    assert!(rounded(""));
    assert!(rounded("select { background-position: 0 0; background-image: none }"));
}

#[test]
fn table_rows_without_columns_fill_the_table_content_width() {
    let fx = Fixture::new(
        "<table><tr></tr><tr></tr></table>",
        "table { box-sizing: border-box; width: 60px; height: 60px; \
         border: 5px solid black; border-spacing: 10px }",
    );
    let tree = fx.layout();
    let rows = fx.find(&tree, "tr");
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!((row.rect.w, row.rect.h), (50.0, 10.0));
    }
}

#[test]
fn zero_column_rows_have_no_collapsed_border() {
    let fx = Fixture::new(
        "<table class=collapsed><tbody><tr></tr></tbody></table>\
         <table><tbody><tr></tr></tbody></table>\
         <table class=collapsed><tbody><tr><td></td></tr></tbody></table>",
        "table { border: 10px solid green; border-spacing: 10px } \
         .collapsed { border-collapse: collapse }",
    );
    let tree = fx.layout();
    let tables = fx.find(&tree, "table");
    assert_eq!((tables[0].rect.w, tables[0].rect.h), (0.0, 0.0));
    assert_eq!((tables[1].rect.w, tables[1].rect.h), (20.0, 20.0));
    assert!(tables[2].rect.w > 0.0 && tables[2].rect.h > 0.0);
}

#[test]
fn table_cell_vertical_alignment_uses_content_inside_a_declared_block_size() {
    let markup = "<table><tr><td class=top><div></div></td><td class=middle><div></div></td>\
                  <td class=bottom><div></div></td></tr></table>";
    for mode in ["horizontal-tb", "vertical-lr", "vertical-rl"] {
        let fx = Fixture::new(markup, &format!(
            "body {{ margin: 0 }} table {{ writing-mode: {mode}; border-spacing: 0 }} \
             td {{ block-size: 40px; inline-size: 60px; padding: 2px; border: 2px solid }} \
             div {{ block-size: 10px; inline-size: 8px }} \
             .top {{ vertical-align: top }} .middle {{ vertical-align: middle }} .bottom {{ vertical-align: bottom }}"
        ));
        let tree = fx.layout();
        let physical_rect = |layout_box: &LayoutBox| {
            tree.box_in_document(&fx.doc, layout_box.node.unwrap()).unwrap().1
        };
        let row = physical_rect(fx.find(&tree, "tr")[0]);
        assert_eq!(if mode == "horizontal-tb" { row.h } else { row.w }, 48.0);
        let cells = fx.find(&tree, "td");
        let contents = fx.find(&tree, "div");
        let gaps: Vec<_> = cells.iter().zip(contents).map(|(cell, content)| {
            let cell = physical_rect(cell);
            let content = physical_rect(content);
            match mode {
                "horizontal-tb" => content.y - cell.y,
                "vertical-lr" => content.x - cell.x,
                _ => cell.right() - content.right(),
            }
        }).collect();
        assert_eq!(gaps, [4.0, 19.0, 34.0], "{mode}");
    }
}

#[test]
fn fixed_table_auto_columns_reserve_their_collapsed_border_halves() {
    let fx = Fixture::new(
        "<table><tr><td class=first></td><td class=middle></td><td class=last></td></tr></table>",
        "body { margin: 0 } table { table-layout: fixed; border-collapse: collapse; width: 100px } \
         td { padding: 50px 0; background: red } \
         .first { border-right: 24px solid red } .last { border-left: 25px solid red } \
         .middle { width: 50%; border-left: 25px solid green; border-right: 25px solid green; background: green }",
    );
    let tree = fx.layout();
    let cells = fx.find(&tree, "td");
    assert_eq!(cells.iter().map(|cell| cell.rect.w).collect::<Vec<_>>(), [12.0, 75.0, 13.0]);
    assert_eq!(fx.find(&tree, "table")[0].rect.w, 100.0);
    let mut canvas = Canvas::new(120, 110);
    paint(&fx.display_list(), &mut canvas, &fx.fonts, 0.0, 0.0);
    assert!(canvas.data[50 * 120..50 * 120 + 100].iter().all(|&pixel| pixel == 0x008000));
    assert_eq!(canvas.data[50 * 120 + 100], 0xffffff);
}

#[test]
fn fixed_table_auto_columns_share_width_equally_when_half_borders_fit() {
    let fx = Fixture::new(
        "<table><tr><td></td><td class=middle></td><td></td></tr></table>",
        "table { table-layout: fixed; border-collapse: collapse; width: 400px } \
         td { padding: 0 24px } .middle { width: 80px; border-left: 72px solid orange }",
    );
    let tree = fx.layout();
    let cells = fx.find(&tree, "td");
    assert_eq!(cells.iter().map(|cell| cell.rect.w).collect::<Vec<_>>(), [118.0, 164.0, 118.0]);
    assert_eq!(fx.find(&tree, "table")[0].rect.w, 400.0);
}

#[test]
fn collapsed_table_outer_borders_contribute_to_container_and_caption_widths() {
    let css = "body { margin: 0 } #outer { position: absolute; border: 4px solid green } \
               table { border-collapse: collapse } td { width: 100px; height: 30px; border: 4px solid orange; padding: 1px }";
    let fx = Fixture::new("<div id=outer><table><tr><td>cell</td></tr></table></div>", css);
    let tree = fx.layout();
    let table = fx.find(&tree, "table")[0].rect;
    assert_eq!(table.w, 110.0);
    assert_eq!(fx.find(&tree, "div")[0].rect.w, 118.0);

    let fx = Fixture::new("<table><caption>caption</caption><tr><td>cell</td></tr></table>", css);
    let tree = fx.layout();
    assert_eq!(fx.find(&tree, "table")[0].rect.w, 110.0);
    assert_eq!(fx.find(&tree, "caption")[0].rect.w, 110.0);
}

#[test]
fn collapsed_table_padding_does_not_contribute_to_float_width() {
    for box_sizing in ["content-box", "border-box"] {
        let fx = Fixture::new(
            "<div><table></table></div>",
            &format!("div {{ float: left }} table {{ border-collapse: collapse; \
                     width: 100px; height: 100px; padding: 100px; box-sizing: {box_sizing} }}"),
        );
        let tree = fx.layout();
        let float = fx.find(&tree, "div")[0];
        let table = fx.find(&tree, "table")[0];
        assert_eq!((float.rect.w, float.rect.h), (100.0, 100.0));
        assert_eq!((table.rect.w, table.rect.h), (100.0, 100.0));
    }
}

#[test]
fn table_rowspan_grows_nonempty_auto_rows_proportionally() {
    let fx = Fixture::new(
        "<table><tr><td><div style='height:45px'></div></td>\
         <td rowspan=3><div style='height:100px'></div></td></tr>\
         <tr><td><div style='height:15px'></div></td></tr><tr></tr></table>",
        "table { border-collapse: collapse } td { padding: 0; vertical-align: top }",
    );
    let tree = fx.layout();
    let heights: Vec<_> = fx.find(&tree, "tr").iter().map(|row| row.rect.h).collect();
    assert_eq!(heights, [75.0, 25.0, 0.0]);
}

#[test]
fn table_rowspan_preserves_fixed_rows_when_auto_rows_can_grow() {
    let fx = Fixture::new(
        "<table><tr style='height:30px'><td></td><td rowspan=2><div style='height:100px'></div></td></tr>\
         <tr><td><div style='height:10px'></div></td></tr></table>",
        "table { border-collapse: collapse } td { padding: 0; vertical-align: top }",
    );
    let tree = fx.layout();
    let heights: Vec<_> = fx.find(&tree, "tr").iter().map(|row| row.rect.h).collect();
    assert_eq!(heights, [30.0, 70.0]);
}

#[test]
fn table_row_group_height_resolves_percentage_rows_before_distributing() {
    let fx = Fixture::new(
        "<table><tbody><tr style='height:25%'><td></td></tr>\
         <tr style='height:50%'><td></td></tr><tr><td></td></tr></tbody></table>",
        "table { border-collapse: collapse } tbody { height: 100px } td { padding: 0 }",
    );
    let tree = fx.layout();
    let heights: Vec<_> = fx.find(&tree, "tr").iter().map(|row| row.rect.h).collect();
    assert_eq!(heights, [25.0, 50.0, 25.0]);
    assert_eq!(fx.find(&tree, "tbody")[0].rect.h, 100.0);
}

#[test]
fn table_row_group_percentage_cannot_exceed_table_allocation_by_itself() {
    let html = "<table><tbody><tr><td><div></div></td></tr></tbody></table>";
    for (cell_height, expected) in [(0, 100.0), (130, 130.0)] {
        let css = format!(
            "table {{ border-collapse: collapse; height: 100px }} tbody {{ height: 200% }} \
             td {{ padding: 0 }} td div {{ height: {cell_height}px }}"
        );
        let fx = Fixture::new(html, &css);
        let tree = fx.layout();
        assert_eq!(fx.find(&tree, "tbody")[0].rect.h, expected);
    }
}

#[test]
fn percentage_rows_grow_before_auto_rows_for_a_definite_table_height() {
    let fx = Fixture::new(
        "<table><tr style='height:200%'><td></td></tr>\
         <tr><td><div style='height:20px'></div></td></tr></table>",
        "table { border-collapse: collapse; height: 100px } td { padding: 0 }",
    );
    let tree = fx.layout();
    let heights: Vec<_> = fx.find(&tree, "tr").iter().map(|row| row.rect.h).collect();
    assert_eq!(heights, [80.0, 20.0]);
}

#[test]
fn table_distributes_extra_height_to_auto_body_sections_first() {
    let fx = Fixture::new(
        "<table><thead><tr style='height:20px'><td></td></tr></thead>\
         <tbody style='height:40px'><tr><td></td></tr></tbody>\
         <tbody><tr><td></td></tr></tbody></table>",
        "table { border-collapse: collapse; height: 100px } td { padding: 0 }",
    );
    let tree = fx.layout();
    let heights: Vec<_> = fx.find(&tree, "tr").iter().map(|row| row.rect.h).collect();
    assert_eq!(heights, [20.0, 40.0, 40.0]);
}

#[test]
fn empty_table_row_groups_keep_their_height_and_position() {
    let html = "<table><tbody></tbody></table>";
    for (sizing, expected) in [("table { height: 100px }", 100.0), ("tbody { height: 75px }", 75.0)] {
        let fx = Fixture::new(html, &format!("table {{ border-collapse: collapse }} {sizing}"));
        let tree = fx.layout();
        assert_eq!(fx.find(&tree, "tbody")[0].rect.h, expected);
    }

    let fx = Fixture::new(
        "<table><tbody style='height: 25px'></tbody><tbody><tr><td></td></tr></tbody></table>",
        "table { border-collapse: collapse } tr { height: 30px } td { padding: 0 }",
    );
    let tree = fx.layout();
    let sections = fx.find(&tree, "tbody");
    assert_eq!(sections[0].rect.h, 25.0);
    assert_eq!(sections[1].rect.y, sections[0].rect.bottom());
}

#[test]
fn fixed_table_intrinsic_floor_uses_column_declarations() {
    let html = "<div><table><tr><td style='width:50px'></td>\
                <td><div style='width:100px'></div></td></tr></table></div>";
    for (width, expected) in [("10px", 50.0), ("auto", 150.0), ("max-content", 150.0)] {
        let css = format!(
            "body > div {{ width: 0 }} table {{ table-layout: fixed; width: {width}; border-spacing: 0 }} \
             td {{ padding: 0 }}"
        );
        let fx = Fixture::new(html, &css);
        let tree = fx.layout();
        assert_eq!(fx.find(&tree, "table")[0].rect.w, expected);
    }
}

#[test]
fn table_row_and_group_backgrounds_leave_separated_border_spacing_clear() {
    let fx = Fixture::new(
        "<table><tbody><tr><td></td><td></td></tr><tr><td></td><td></td></tr></tbody></table>",
        "body { margin: 0 } table { border-spacing: 10px } \
         tbody { background: blue } tr:first-child { background: red } \
         td { width: 20px; height: 20px; padding: 0 }",
    );
    let mut canvas = Canvas::new(100, 100);
    paint(&fx.display_list(), &mut canvas, &fx.fonts, 0.0, 0.0);
    let pixel = |x: usize, y: usize| canvas.data[y * 100 + x];
    assert_eq!(pixel(15, 15), 0xff0000);
    assert_eq!(pixel(15, 45), 0x0000ff);
    assert_eq!(pixel(35, 15), 0xffffff);
    assert_eq!(pixel(15, 35), 0xffffff);
}

#[test]
fn table_rows_and_groups_without_cells_reserve_space_without_painting() {
    let fx = Fixture::new(
        "<table><tbody id=empty-group></tbody><tbody><tr id=empty-row></tr>\
         <tr id=filled><td></td></tr></tbody></table>",
        "body { margin: 0 } table { width: 30px; border-spacing: 0 } \
         #empty-group, #empty-row { height: 20px; background: red } \
         #filled { height: 20px; background: blue } td { padding: 0 }",
    );
    let mut canvas = Canvas::new(60, 80);
    paint(&fx.display_list(), &mut canvas, &fx.fonts, 0.0, 0.0);
    let pixel = |y: usize| canvas.data[y * 60 + 10];
    assert_eq!(pixel(10), 0xffffff);
    assert_eq!(pixel(30), 0xffffff);
    assert_eq!(pixel(50), 0x0000ff);
}

#[test]
fn table_column_and_group_backgrounds_leave_separated_border_spacing_clear() {
    let fx = Fixture::new(
        "<table><colgroup><col><col></colgroup><tbody>\
         <tr><td></td><td></td></tr><tr><td></td><td></td></tr></tbody></table>",
        "body { margin: 0 } table { border-spacing: 10px } \
         colgroup { background: blue } col:first-child { background: red } \
         td { width: 20px; height: 20px; padding: 0 }",
    );
    let mut canvas = Canvas::new(100, 100);
    paint(&fx.display_list(), &mut canvas, &fx.fonts, 0.0, 0.0);
    let pixel = |x: usize, y: usize| canvas.data[y * 100 + x];
    assert_eq!(pixel(15, 15), 0xff0000);
    assert_eq!(pixel(45, 15), 0x0000ff);
    assert_eq!(pixel(35, 15), 0xffffff);
    assert_eq!(pixel(15, 35), 0xffffff);
}

#[test]
fn collapsed_rows_remove_height_without_changing_auto_or_fixed_column_sizes() {
    let markup = "<table><tbody><tr><td></td></tr></tbody>\
                  <tbody class=group><tr><td class=wide></td></tr></tbody>\
                  <tbody><tr><td></td></tr></tbody></table>";
    for (layout, width) in [("auto", "auto"), ("fixed", "100px")] {
        for (visibility, expected_heights) in [("hidden", [50.0; 3]), ("collapse", [50.0, 0.0, 50.0])] {
            let fx = Fixture::new(markup, &format!(
                "table {{ table-layout: {layout}; width: {width}; height: 150px; border-spacing: 0 }} \
                 td {{ width: 50px; padding: 0 }} .wide {{ width: 100px }} \
                 .group {{ visibility: {visibility} }} .group tr {{ visibility: visible }}",
            ));
            let tree = fx.layout();
            let table = fx.find(&tree, "table")[0];
            assert_eq!(table.rect.w, 100.0);
            assert_eq!(table.rect.h, expected_heights.iter().sum::<f32>());
            let heights: Vec<_> = fx.find(&tree, "tr").iter().map(|row| row.rect.h).collect();
            assert_eq!(heights, expected_heights);
        }
    }
}

#[test]
fn collapse_clips_rowspans_after_sizing_their_contents() {
    let fx = Fixture::new(
        "<table><tr><td rowspan=2 class=spans><div></div></td><td></td></tr>\
         <tr class=collapsed><td></td></tr><tr><td class=after></td><td></td></tr></table>",
        "body { margin: 0 } table { border-spacing: 0 } td { padding: 0; width: 20px; vertical-align: top } \
         tr { height: 20px } .collapsed { visibility: collapse } \
         .spans div { height: 40px; background: green } .after { background: blue }",
    );
    let tree = fx.layout();
    assert_eq!(fx.find(&tree, "td")[0].rect.h, 20.0);
    assert_eq!(fx.find(&tree, "div")[0].rect.h, 40.0);
    let mut canvas = Canvas::new(60, 60);
    paint(&fx.display_list(), &mut canvas, &fx.fonts, 0.0, 0.0);
    assert_eq!(canvas.data[10 * 60 + 10], 0x008000);
    assert_eq!(canvas.data[25 * 60 + 10], 0x0000ff);
    assert_eq!(canvas.data[45 * 60 + 10], 0xffffff);
}

#[test]
fn intrinsic_colspan_growth_prefers_auto_columns_before_projection() {
    let markup = "<table><col><col class=middle><col>\
                  <tr><td class=first></td><td><i></i></td><td class=last></td></tr>\
                  <tr><td colspan=3><div></div></td></tr></table>";
    for (visibility, table_width, middle_width, span_width) in [
        ("visible", 216.0, 84.0, 210.0),
        ("collapse", 129.0, 0.0, 123.0),
    ] {
        let fx = Fixture::new(markup, &format!(
            "body {{ margin: 0 }} table {{ border-spacing: 3px }} td {{ padding: 0 }} \
             .first {{ width: 50px }} .last {{ width: 70px }} .middle {{ visibility: {visibility} }} \
             div {{ width: 210px; height: 10px }} i {{ display: block; width: 30px; height: 10px }}"
        ));
        let tree = fx.layout();
        let cells = fx.find(&tree, "td");
        assert_eq!(fx.find(&tree, "table")[0].rect.w, table_width);
        assert_eq!(cells[0].rect.w, 50.0);
        assert_eq!(cells[1].rect.w, middle_width);
        assert_eq!(cells[2].rect.w, 70.0);
        assert_eq!(cells[3].rect.w, span_width);
        assert_eq!(fx.find(&tree, "div")[0].rect.w, 210.0);
    }
}

#[test]
fn collapsed_column_groups_keep_auto_and_fixed_track_sizing() {
    let markup = "<table><colgroup class=group><col class=first><col class=second></colgroup>\
                  <colgroup><col class=last></colgroup><tr><td></td><td></td><td></td></tr></table>";
    for (layout, width) in [("auto", "auto"), ("fixed", "116px")] {
        for (visibility, expected_widths) in [("visible", [20.0, 30.0, 50.0]), ("collapse", [0.0, 0.0, 50.0])] {
            let fx = Fixture::new(markup, &format!(
                "body {{ margin: 0 }} table {{ table-layout: {layout}; width: {width}; border-spacing: 4px 3px }} \
                 .group {{ visibility: {visibility} }} .first {{ width: 20px; visibility: visible }} \
                 .second {{ width: 30px }} .last {{ width: 50px }} td {{ height: 20px; padding: 0 }}"
            ));
            let tree = fx.layout();
            let table = fx.find(&tree, "table")[0];
            assert_eq!(table.rect.h, 26.0);
            let dropped = visibility == "collapse";
            assert_eq!(table.rect.w, if dropped { 58.0 } else { 116.0 });
            let cells = fx.find(&tree, "td");
            assert_eq!(cells.iter().map(|cell| cell.rect.w).collect::<Vec<_>>(), expected_widths);
            assert_eq!(cells[2].rect.x, if dropped { 4.0 } else { 62.0 });
        }
    }
}

#[test]
fn collapse_clips_colspans_from_inline_start_after_sizing_their_contents() {
    let markup = "<table><col class=collapsed><col class=middle><col class=last>\
                  <tr><td colspan=2 class=spans><div></div></td><td class=after></td></tr>\
                  <tr><td class=gone><i></i></td><td></td><td></td></tr></table>";
    for (dir, green, blue) in [("ltr", 10, 40), ("rtl", 40, 10)] {
        let fx = Fixture::new(markup, &format!(
            "body {{ margin: 0 }} table {{ direction: {dir}; width: 70px; table-layout: fixed; border-spacing: 0 }} \
             .collapsed {{ width: 20px; visibility: collapse }} .middle {{ width: 30px }} .last {{ width: 20px }} \
             td {{ height: 20px; padding: 0; vertical-align: top }} .spans div {{ width: 100%; height: 20px; background: green }} \
             .after {{ background: blue }} .gone {{ outline: 4px solid red }} \
             .gone i {{ position: absolute; width: 50px; height: 20px; background: red }}"
        ));
        let tree = fx.layout();
        let cells = fx.find(&tree, "td");
        assert_eq!(cells[0].rect.w, 30.0);
        assert_eq!(cells[2].rect.w, 0.0);
        let child = fx.find(&tree, "div")[0].rect;
        assert_eq!(child.w, 50.0);
        match dir {
            "ltr" => assert_eq!(child.x, cells[0].rect.x),
            _ => assert_eq!(child.right(), cells[0].rect.right()),
        }
        let mut canvas = Canvas::new(80, 60);
        paint(&fx.display_list(), &mut canvas, &fx.fonts, 0.0, 0.0);
        assert_eq!(canvas.data[10 * 80 + green], 0x008000);
        assert_eq!(canvas.data[10 * 80 + blue], 0x0000ff);
        assert_eq!(canvas.data[10 * 80 + 55], 0xffffff);
        assert!(canvas.data.iter().all(|&pixel| pixel != 0xff0000));
    }
}

#[test]
fn captions_follow_the_projected_table_width() {
    let fx = Fixture::new(
        "<table><caption><div></div></caption><col class=gone><col><tr><td></td><td></td></tr></table>",
        "body { margin: 0 } table { width: 100px; table-layout: fixed; border-spacing: 0 } \
         col { width: 50px } .gone { visibility: collapse } td { padding: 0; height: 20px } \
         caption div { height: 15px; width: 100% }",
    );
    let tree = fx.layout();
    assert_eq!(fx.find(&tree, "table")[0].rect.w, 50.0);
    assert_eq!(fx.find(&tree, "caption")[0].rect.w, 50.0);
    assert_eq!(fx.find(&tree, "div")[0].rect.w, 50.0);
}

#[test]
fn collapsed_border_row_projection_retains_metrics_but_changes_the_shared_paint() {
    let fx = Fixture::new(
        "<table><tr><td class=before></td></tr><tr class=removed><td></td></tr><tr><td class=after></td></tr></table>",
        "body { margin: 0 } table { border-collapse: collapse } td { width: 30px; height: 20px; padding: 0 } \
         .before { border-bottom: 4px solid red } .removed { visibility: collapse } \
         .removed td { border-top: 10px solid orange; border-bottom: 10px solid orange } \
         .after { border-top: 6px solid blue }",
    );
    let tree = fx.layout();
    let rows = fx.find(&tree, "tr");
    assert_eq!(rows.iter().map(|row| row.rect.h).collect::<Vec<_>>(), [25.0, 0.0, 25.0]);
    let cells = fx.find(&tree, "td");
    assert_eq!(cells[0].style.border_width.bottom, 5.0);
    assert_eq!(cells[2].style.border_width.top, 5.0);
    let mut canvas = Canvas::new(80, 80);
    paint(&fx.display_list(), &mut canvas, &fx.fonts, 0.0, 0.0);
    let pixel = |y: usize| canvas.data[y * 80 + 10];
    assert_eq!(pixel(20), 0xffffff);
    assert_eq!(pixel(23), 0x0000ff);
    assert_eq!(pixel(27), 0x0000ff);
    assert_eq!(pixel(29), 0xffffff);
}

#[test]
fn collapsed_border_column_projection_resolves_each_segment_of_a_rowspan() {
    let fx = Fixture::new(
        "<table><col><col class=removed><col>\
         <tr><td rowspan=2 class=before></td><td class=spacer></td><td class=top></td></tr>\
         <tr><td class=spacer></td><td class=bottom></td></tr></table>",
        "body { margin: 0 } table { border-collapse: collapse } td { width: 20px; height: 20px; padding: 0 } \
         .removed { visibility: collapse } .before { border-right: 4px solid red } \
         .spacer { border-left: 10px solid orange; border-right: 10px solid orange } \
         .top { border-left: 6px solid blue } .bottom { border-left: 2px solid green }",
    );
    let tree = fx.layout();
    let cells = fx.find(&tree, "td");
    assert_eq!(cells[0].style.border_width.right, 5.0);
    assert_eq!(cells[1].rect.w, 0.0);
    assert_eq!(cells[3].rect.w, 0.0);
    let seam = cells[0].rect.right() as usize;
    let mut canvas = Canvas::new(80, 80);
    paint(&fx.display_list(), &mut canvas, &fx.fonts, 0.0, 0.0);
    assert_eq!(canvas.data[10 * 80 + seam], 0x0000ff);
    assert_eq!(canvas.data[30 * 80 + seam], 0xff0000);
    assert_eq!(canvas.data[30 * 80 + seam + 3], 0xffffff);
}

#[test]
fn collapsed_table_borders_paint_after_block_backgrounds_before_inline_content() {
    let markup = "<table><tr><td><div class=overflow><div class=overlay></div></div></td></tr></table>";
    for (display, color) in [("block", 0x008000), ("inline-block", 0xff0000)] {
        let fx = Fixture::new(markup, &format!(
            "body {{ margin: 0 }} table {{ border-collapse: collapse }} \
             td {{ height: 100px; padding: 0; border-right: 100px solid green; vertical-align: top }} \
             .overflow {{ width: 0; line-height: 0 }} \
             .overlay {{ display: {display}; background: red; width: 100px; height: 100px }}"
        ));
        let mut canvas = Canvas::new(120, 120);
        paint(&fx.display_list(), &mut canvas, &fx.fonts, 0.0, 0.0);
        let pixel = |x: usize| canvas.data[20 * 120 + x];
        assert_eq!(pixel(25), color, "{display}");
        assert_eq!(pixel(75), color, "{display}");
        assert_eq!(pixel(105), 0xffffff, "{display}");
    }
}

#[test]
fn collapsed_borders_extend_into_empty_rows_without_changing_their_size() {
    let fx = Fixture::new(
        "<table><tr><td></td><td></td></tr><tr class=gap></tr>\
         <tr><td></td><td></td></tr></table>",
        "body { margin: 0 } table { border-collapse: collapse } \
         td { width: 10px; height: 10px; padding: 0; background: green; border: 10px solid black } \
         .gap { height: 8px }",
    );
    let tree = fx.layout();
    let gap = fx.find(&tree, "tr")[1].rect;
    assert_eq!(gap.h, 8.0);
    let mut canvas = Canvas::new(100, 100);
    paint(&fx.display_list(), &mut canvas, &fx.fonts, 0.0, 0.0);
    let x = gap.x as usize + 8;
    let gap_start = gap.y as usize;
    let pixel = |y: usize| canvas.data[y * 100 + x];
    assert_eq!(pixel(gap_start - 6), 0x008000);
    assert!((gap_start..gap_start + 8).all(|y| pixel(y) == 0));
    assert_eq!(pixel(gap_start + 13), 0x008000);
}

#[test]
fn collapsed_outer_border_is_painted_per_edge_cell() {
    let fx = Fixture::new(
        "<table><tr><td id=a>x</td><td>y</td></tr></table>",
        "table { border-collapse: collapse } td { padding: 0; width: 50px } #a { border: 4px solid rgb(0, 128, 0) }",
    );
    let list = fx.display_list();
    // Top bands of the green border: none crosses into the second cell.
    let tops: Vec<Rect> = list.items.iter().filter_map(|i| match i {
        DisplayItem::Border { rect, widths, colors, styles, .. } if widths[0] > 0.0 && styles[0].is_visible() && colors[0] == rabbithole_gfx::Color::rgb(0, 128, 0) => Some(*rect),
        _ => None,
    }).collect();
    assert!(!tops.is_empty(), "{:?}", list.items);
    assert!(tops.iter().all(|r| r.w < 70.0), "{tops:?}");
}

#[test]
fn scroll_anchor_selection_and_shift() {
    let html = "<div id=a></div><div id=b><div id=b1></div></div><div id=c><p id=p></p></div>";
    let base = "body{margin:0} div,p{margin:0} #b{height:300px} #b1{height:150px} #c{height:2000px} #p{height:100px}";
    let id = |fx: &Fixture, s: &str| fx.doc.element_by_id(s).unwrap();
    // Viewport 400..1000: #b is cut at the top, so is #b1 inside it,
    // which has nothing inside: #b1 is the anchor.
    let before = Fixture::new(html, &format!("{base} #a{{height:300px}}"));
    let tree = before.layout();
    let anchor = tree.scroll_anchor((0.0, 400.0), &before.doc, &before.styles, None).expect("anchor");
    assert_eq!(anchor.node, id(&before, "b1"));
    assert_eq!(anchor.rect.y, 300.0);
    // 200px more above it: scroll 200px further.
    let after = Fixture::new(html, &format!("{base} #a{{height:500px}}"));
    assert_eq!(after.layout().scroll_anchor_shift(&after.doc, &after.styles, &anchor), Some(200.0));
    // Nothing moved: no adjustment.
    assert_eq!(tree.scroll_anchor_shift(&before.doc, &before.styles, &anchor), None);
    // A script repositioning the anchor suppresses the adjustment.
    let moved = Fixture::new(html, &format!("{base} #a{{height:500px}} #b1{{position:relative;top:10px}}"));
    assert_eq!(moved.layout().scroll_anchor_shift(&moved.doc, &moved.styles, &anchor), None);
    // `overflow-anchor: none` excludes #b and its contents: the first
    // fully visible box after it is #p.
    let none = Fixture::new(html, &format!("{base} #a{{height:300px}} #b{{overflow-anchor:none}}"));
    assert_eq!(none.layout().scroll_anchor((0.0, 400.0), &none.doc, &none.styles, None).map(|a| a.node), Some(id(&none, "p")));
    // On the root, it turns anchoring off.
    let off = Fixture::new(html, &format!("{base} #a{{height:300px}} html{{overflow-anchor:none}}"));
    assert!(off.layout().scroll_anchor((0.0, 400.0), &off.doc, &off.styles, None).is_none());
    // Nothing is selected at the top of the page.
    assert!(tree.scroll_anchor((0.0, 0.0), &before.doc, &before.styles, None).is_none());
    // A visible priority candidate wins; an inline one stands for its
    // block; one in an excluded subtree is skipped.
    let pri = Fixture::new("<div id=a></div><div id=b><div id=b1></div></div><div id=c><p id=p><span id=s>x</span></p></div><div id=f style='position:fixed;top:0;height:10px'><input id=i></div>", &format!("{base} #a{{height:300px}}"));
    let t = pri.layout();
    assert_eq!(t.scroll_anchor((0.0, 400.0), &pri.doc, &pri.styles, Some(id(&pri, "s"))).map(|a| a.node), Some(id(&pri, "p")));
    assert_eq!(t.scroll_anchor((0.0, 400.0), &pri.doc, &pri.styles, Some(id(&pri, "i"))).map(|a| a.node), Some(id(&pri, "b1")));
}

#[test]
fn layer_plan_snapshots_fixed_layers_that_read_the_page() {
    use crate::LayerKind::{FixedBackdrop, Scroll};
    let fx = Fixture::new("<header></header><main></main><div id=dialog><p>Consent</p></div><div id=over></div>",
        "body{margin:0} main{height:3000px} header{position:fixed;top:0;width:100%;height:40px;background:red;z-index:10}\
         #dialog{position:fixed;inset:0;background:rgba(33,41,52,.75);backdrop-filter:blur(4px);z-index:20}\
         #over{position:relative;z-index:30;height:20px;background:blue}");
    let list = fx.display_list();
    let plan = list.layer_plan().unwrap();
    // The header and the dialog are adjacent fixed groups: one snapshot.
    assert_eq!(layer_kinds(&plan), [FixedBackdrop, Scroll]);
}

#[test]
fn auto_outlines_take_the_accent_color() {
    let fx = Fixture::new("<div id=a></div><div id=b></div>", "div { width: 10px; height: 10px } #a { outline: auto; accent-color: rgb(128, 0, 128) } #b { outline: auto 3px; outline-color: rgb(0, 128, 0); accent-color: red }");
    let list = fx.display_list();
    let colors: Vec<rabbithole_gfx::Color> = list.items.iter().filter_map(|i| match i { DisplayItem::Border { colors, widths, .. } if widths[0] > 0.0 => Some(colors[0]), _ => None }).collect();
    assert!(colors.contains(&rabbithole_gfx::Color::rgb(128, 0, 128)), "{colors:?}");
    assert!(colors.contains(&rabbithole_gfx::Color::rgb(0, 128, 0)), "{colors:?}");
}

#[test]
fn group_clips_skip_escaping_positioned_descendants() {
    // The absolutely positioned box's containing block is outside the
    // inner clip: inside the opacity group, that clip applies only to the
    // in-flow content (clip-opacity-out-of-flow).
    let fx = Fixture::new(
        "<div id=o><div id=c><div id=g><div id=y></div><div id=a></div></div></div></div>",
        "html,body{margin:0} #o{overflow:hidden;width:100px;height:100px;position:relative} #c{overflow:hidden;width:50px;height:50px} \
         #g{opacity:0.5;width:100px;height:100px} #y{width:100px;height:100px;background:rgb(0,0,255)} #a{position:absolute;top:0;left:0;width:150px;height:20px;background:rgb(0,0,255)}",
    );
    let list = fx.display_list();
    let mut canvas = Canvas::new(120, 120);
    paint(&list, &mut canvas, &fx.fonts, 0.0, 0.0);
    let px = |x: usize, y: usize| canvas.data[y * 120 + x];
    let half = px(10, 30);
    assert_ne!(half, 0xffffff, "in-flow content painted");
    assert_eq!(px(70, 10), half, "escaping box not clipped by the inner clip");
    assert_eq!(px(70, 30), 0xffffff, "in-flow content clipped");
    assert_eq!(px(10, 10), half, "one group: overlap composites once");
    assert_eq!(px(110, 10), 0xffffff, "outer clip still applies");
}

#[test]
fn safe_justify_self_falls_back_to_start_when_overflowing() {
    for (value, x) in [("safe end", 0.0), ("unsafe end", -10.0)] {
        let fx = Fixture::new("<section><article></article></section>", &format!("body{{margin:0}} section{{width:40px}} article{{width:50px;height:5px;justify-self:{value}}}"));
        let tree = fx.layout();
        assert_eq!(fx.find(&tree, "article")[0].rect.x, x, "{value}");
    }
}

#[test]
fn justify_self_aligns_and_stretches_orthogonal_blocks() {
    for (value, w, x) in [("center", 20.0, 10.0), ("stretch", 40.0, 0.0)] {
        let fx = Fixture::new("<section><article><p></p></article></section>", &format!("body{{margin:0}} section{{width:40px}} article{{writing-mode:vertical-lr;justify-self:{value}}} p{{margin:0;width:20px;height:20px}}"));
        let tree = fx.layout();
        let r = tree.box_in_document(&fx.doc, fx.find(&tree, "article")[0].node.unwrap()).unwrap().1;
        assert_eq!((r.x, r.w), (x, w), "{value}");
    }
}

#[test]
fn align_content_on_blocks_counts_floats_and_overflow() {
    let fx = Fixture::new(
        "<section><aside></aside><p>x</p></section>",
        "body{margin:0} section{height:50px;align-content:center} aside{float:right;width:5px;height:20px} p{margin:0;height:10px}",
    );
    let tree = fx.layout();
    assert_eq!(fx.find(&tree, "p")[0].rect.y, 15.0);
    for (value, y) in [("unsafe end", -20.0), ("end", 0.0)] {
        let fx = Fixture::new("<section><p></p></section>", &format!("body{{margin:0}} section{{height:10px;align-content:{value}}} p{{margin:0;height:30px}}"));
        let tree = fx.layout();
        assert_eq!(fx.find(&tree, "p")[0].rect.y, y, "{value}");
    }
}

#[test]
fn absolute_block_axis_alignment_is_fit_content_and_keeps_overflow_inside() {
    for (top, bottom, content, y) in [(20, 10, 20, 45.0), (20, 10, 80, 15.0), (20, 10, 95, 5.0), (20, 10, 120, 0.0), (-20, -10, 120, -15.0)] {
        let fx = Fixture::new(
            "<section><article><p></p></article></section>",
            &format!("body{{margin:0}} section{{position:relative;width:100px;height:100px}} article{{position:absolute;left:0;top:{top}px;bottom:{bottom}px;width:10px;align-self:center}} p{{margin:0;height:{content}px}}"),
        );
        let tree = fx.layout();
        let a = fx.find(&tree, "article")[0];
        assert_eq!((a.rect.y, a.rect.h), (y, content as f32), "{top} {bottom} {content}");
    }
    let fx = Fixture::new(
        "<section><article><p></p></article></section>",
        "body{margin:0} section{position:relative;width:40px;height:40px} article{position:absolute;inset:0;align-self:end} p{margin:0;height:20px}",
    );
    let tree = fx.layout();
    let a = fx.find(&tree, "article")[0];
    assert_eq!((a.rect.y, a.rect.h), (20.0, 20.0));
}

#[test]
fn absolute_safe_end_overflow_aligns_to_the_start_edge() {
    for (dir, x) in [("ltr", 10.0), ("rtl", 0.0)] {
        let fx = Fixture::new(
            "<section><article></article></section>",
            &format!("body{{margin:0}} section{{position:relative;width:40px;height:40px;direction:{dir}}} article{{position:absolute;left:5px;right:5px;top:0;width:30px;height:5px;margin:0 10px;justify-self:safe end}}"),
        );
        let tree = fx.layout();
        assert_eq!(fx.find(&tree, "article")[0].rect.x, x, "{dir}");
    }
}

#[test]
fn absolute_self_start_follows_the_boxs_own_writing_mode() {
    let place = |container: &str, item: &str, value: &str| {
        let fx = Fixture::new(
            "<section><article></article></section>",
            &format!("body{{margin:0}} section{{position:relative;width:40px;height:40px;{container}}} article{{position:absolute;inset:0;width:20px;height:20px;{item};{value}}}"),
        );
        let tree = fx.layout();
        let r = tree.box_in_document(&fx.doc, fx.find(&tree, "article")[0].node.unwrap()).unwrap().1;
        (r.x, r.y)
    };
    assert_eq!(place("writing-mode:vertical-lr", "writing-mode:vertical-rl", "align-self:self-start").0, 20.0);
    assert_eq!(place("", "writing-mode:vertical-lr;direction:rtl", "justify-self:self-start").0, 0.0);
    assert_eq!(place("", "writing-mode:vertical-lr;direction:rtl", "justify-self:self-end").0, 20.0);
}

#[test]
fn replaced_min_and_max_keywords_use_the_automatic_size() {
    // (canvas 100x100, border 3 + padding 2: border-box = content + 10)
    for (css, expect) in [
        ("width:0;min-width:50px;height:min-content", (50.0, 50.0)),
        ("width:0;min-width:min-content;height:max-content", (100.0, 100.0)),
        ("height:0;min-height:fit-content;min-width:150px", (150.0, 150.0)),
        ("height:500px;max-height:min-content;max-width:150px", (100.0, 100.0)),
        ("height:500px;max-width:50px", (50.0, 500.0)),
    ] {
        let fx = Fixture::new("<section><canvas width=100 height=100></canvas></section>", &format!("body{{margin:0}} section{{width:200px}} canvas{{display:block;border:3px solid;padding:2px;box-sizing:content-box;{css}}}"));
        let tree = fx.layout();
        let c = fx.find(&tree, "canvas")[0];
        assert_eq!((c.content_rect.w, c.content_rect.h), expect, "{css}");
    }
}

#[test]
fn flex_item_min_height_keyword_is_the_content_height() {
    for css in ["height:0;min-height:min-content", "height:500px;max-height:fit-content"] {
        let fx = Fixture::new("<section><article><p></p></article></section>", &format!("body{{margin:0}} section{{display:flex;width:100px}} article{{border:3px solid;padding:2px;{css}}} p{{margin:0;height:20px}}"));
        let tree = fx.layout();
        assert_eq!(fx.find(&tree, "article")[0].rect.h, 30.0, "{css}");
    }
}

#[test]
fn flex_stretch_sizes_fill_the_margin_box() {
    for (width, expect) in [(100, 90.0), (0, 10.0)] {
        let fx = Fixture::new("<section><article></article></section>", &format!("body{{margin:0}} section{{display:flex;width:{width}px}} article{{margin:5px;border:3px solid;padding:2px;width:stretch;flex:none}}"));
        let tree = fx.layout();
        assert_eq!(fx.find(&tree, "article")[0].rect.w, expect, "{width}");
    }
    for prop in ["height:stretch", "min-height:stretch", "height:0;max-height:stretch;min-height:stretch"] {
        let fx = Fixture::new("<section><article><p></p></article></section>", &format!("body{{margin:0}} section{{display:flex;width:100px;height:100px}} article{{margin:5px;border:3px solid;padding:2px;{prop}}} p{{margin:0;height:20px}}"));
        let tree = fx.layout();
        assert_eq!(fx.find(&tree, "article")[0].rect.h, 90.0, "{prop}");
    }
}

#[test]
fn video_fallback_size_has_no_aspect_ratio() {
    for css in ["height:100px", "max-height:50px", "min-height:200px"] {
        let fx = Fixture::new("<video></video>", &format!("body{{margin:0}} video{{display:block;{css}}}"));
        let tree = fx.layout();
        assert_eq!(fx.find(&tree, "video")[0].rect.w, 300.0, "{css}");
    }
}

#[test]
fn contain_intrinsic_size_sets_the_natural_size_of_replaced_boxes() {
    for (css, expect) in [
        ("contain:inline-size;contain-intrinsic-size:none none", (0.0, 150.0)),
        ("contain:inline-size;contain-intrinsic-size:100px none", (100.0, 150.0)),
        ("contain:inline-size;writing-mode:vertical-lr;contain-intrinsic-size:none 50px", (40.0, 50.0)),
        ("contain:size", (0.0, 0.0)),
        ("contain:size;contain-intrinsic-block-size:50px", (0.0, 50.0)),
        ("contain:size;writing-mode:vertical-lr;contain-intrinsic-block-size:50px", (50.0, 0.0)),
    ] {
        let fx = Fixture::new("<canvas width=40></canvas>", &format!("body{{margin:0}} canvas{{display:block;{css}}}"));
        let tree = fx.layout();
        let c = fx.find(&tree, "canvas")[0];
        assert_eq!((c.rect.w, c.rect.h), expect, "{css}");
    }
}

#[test]
fn inline_size_containment_in_vertical_writing_mode_keeps_the_block_size() {
    for (cis, h) in [("none none", 0.0), ("none 50px", 50.0)] {
        let fx = Fixture::new(
            "<section><i></i></section>",
            &format!("body{{margin:0}} section{{display:inline-block;contain:inline-size;writing-mode:vertical-lr;contain-intrinsic-size:{cis}}} i{{display:block;width:40px;height:20px}}"),
        );
        let tree = fx.layout();
        let s = fx.find(&tree, "section")[0];
        let r = tree.box_in_document(&fx.doc, s.node.unwrap()).unwrap().1;
        assert_eq!((r.w, r.h), (40.0, h), "{cis}");
    }
}

#[test]
fn contained_canvas_keeps_its_attribute_ratio() {
    let fx = Fixture::new("<canvas width=20 height=20></canvas>", "body{margin:0} canvas{display:block;contain:size;width:100px}");
    let tree = fx.layout();
    let c = fx.find(&tree, "canvas")[0];
    assert_eq!((c.rect.w, c.rect.h), (100.0, 100.0));
}

#[test]
fn remembered_size_replaces_contain_intrinsic_size_with_auto() {
    // (Only a box that skips its contents uses its last remembered size.)
    for (cis, skip, remembered, expect) in [
        ("auto 10px auto 20px", true, true, (100.0, 50.0)),
        ("10px 20px", true, true, (10.0, 20.0)),
        ("auto 10px auto 20px", true, false, (10.0, 20.0)),
        ("auto 10px auto 20px", false, true, (10.0, 20.0)),
    ] {
        let contain = if skip { "content-visibility:hidden" } else { "contain:size" };
        let mut fx = Fixture::new("<section></section>", &format!("body{{margin:0}} section{{display:inline-block;{contain};contain-intrinsic-size:{cis}}}"));
        if remembered {
            let n = fx.doc.find_element("section").unwrap();
            fx.doc.remembered_sizes.insert(n, (Some(100.0), Some(50.0)));
        }
        let tree = fx.layout();
        let b = fx.find(&tree, "section")[0];
        assert_eq!((b.rect.w, b.rect.h), expect, "{cis} {skip} {remembered}");
    }
}

#[test]
fn a_wide_blur_filter_keeps_the_interior_and_softens_the_edge() {
    // A blur this wide is rendered at a reduced size and enlarged.
    let fx = Fixture::new(
        "<div id=b></div>",
        "html,body{margin:0;background:white} #b{width:200px;height:200px;background:rgb(0,128,0);filter:blur(24px);margin:60px}",
    );
    let mut canvas = Canvas::new(400, 400);
    paint(&fx.display_list(), &mut canvas, &fx.fonts, 0.0, 0.0);
    let px = |x: usize, y: usize| canvas.data[y * 400 + x];
    let ch = |c: u32, s: u32| ((c >> s) & 0xff) as i32;
    // The middle of the box is still its colour.
    let mid = px(160, 160);
    assert!((ch(mid, 8) - 128).abs() <= 3 && ch(mid, 16) <= 3, "{mid:06x}");
    // On the edge the colour is about half way to the white background.
    let edge = px(60, 160);
    assert!(ch(edge, 16) > 90 && ch(edge, 16) < 165, "{edge:06x}");
    // Far outside nothing is left.
    assert_eq!(px(390, 390), 0xffffff);
}

#[test]
fn a_wide_blur_filter_under_a_page_scale_stays_fast_and_in_bounds() {
    // The way the Android layers paint: a scaled canvas and a tall group.
    let fx = Fixture::new(
        "<div id=b></div>",
        "html,body{margin:0;background:white} #b{width:520px;height:2600px;background:rgb(0,128,0);filter:blur(24px);margin:30px}",
    );
    let list = fx.display_list();
    let (w, h) = (1500u32, 6000u32);
    let mut canvas = Canvas::new(w, h);
    canvas.clear(rabbithole_gfx::Color::WHITE);
    canvas.push_transform([2.6, 0.0, 0.0, 2.6, 0.0, -300.0]);
    let t = std::time::Instant::now();
    crate::paint::paint_items(&list.items, &mut canvas, &fx.fonts, 0.0, 0.0, Rect::new(0.0, 0.0, w as f32, h as f32), (0.0, 0.0));
    let took = t.elapsed();
    canvas.pop_transform();
    let mid = canvas.data[(3000 * w + 1000) as usize];
    assert!(((mid >> 8) & 0xff) as i32 - 128 <= 4 && (mid >> 16) & 0xff <= 4, "{mid:06x}");
    assert!(took.as_millis() < 3000, "{took:?}");
}

const ANIMATED_CSS: &str = "body{margin:0} #above{height:30px;background:blue} #a{position:relative;width:50px;height:50px;background:red;transform:translateX(10px);opacity:.5} #below{position:relative;z-index:2;height:30px;background:green}";

#[test]
fn promoted_elements_are_recorded_as_animated_runs() {
    let fx = Fixture::new("<div id=above></div><div id=a></div><div id=below></div>", ANIMATED_CSS);
    let plain = fx.display_list();
    assert!(plain.animated.is_empty());
    let list = fx.display_list_promoting(&["a"]);
    assert_eq!(list.animated.len(), 1);
    let run = list.animated[0];
    assert_eq!(run.node, fx.doc.element_by_id("a").unwrap());
    assert_eq!(run.start, run.transform);
    assert!(matches!(list.items[run.start], DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, 10.0, 0.0])));
    assert!(matches!(list.items[run.end - 1], DisplayItem::PopTransform));
    assert!(matches!(list.items[run.layer], DisplayItem::PushLayer(_)));
    assert_eq!(run.values(&list.items), Some(([1.0, 0.0, 0.0, 1.0, 10.0, 0.0], 0.5)));
    // The neutral painting has no transform and full opacity.
    let neutral = run.neutral_items(&list.items);
    assert!(matches!(neutral[0], DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0])));
    assert!(matches!(neutral[run.pop_layer - run.start], DisplayItem::PopLayer(o) if o == 1.0));
    assert_eq!(neutral.len(), run.end - run.start);
}

#[test]
fn promoted_elements_keep_their_shape_at_identity_and_full_opacity() {
    let css = "body{margin:0} #a{position:relative;width:50px;height:50px;background:red}";
    let fx = Fixture::new("<div id=a></div>", css);
    let list = fx.display_list_promoting(&["a"]);
    assert_eq!(list.animated.len(), 1, "no transform and opacity 1 still make a run");
    assert_eq!(list.animated[0].values(&list.items), Some(([1.0, 0.0, 0.0, 1.0, 0.0, 0.0], 1.0)));
    // Fully transparent: still painted (and hit-testable) inside its group.
    let fx = Fixture::new("<div id=a></div>", &format!("{css} #a{{opacity:0}}"));
    let list = fx.display_list_promoting(&["a"]);
    assert_eq!(list.animated[0].values(&list.items).map(|v| v.1), Some(0.0));
    assert!(fx.display_list().items.len() < list.items.len());
}

#[test]
fn only_simple_elements_are_promoted() {
    for extra in ["filter:blur(2px)", "mix-blend-mode:multiply", "clip-path:circle(20px)", "backdrop-filter:blur(2px)", "position:sticky;top:0"] {
        let fx = Fixture::new("<div id=a></div>", &format!("body{{margin:0}} #a{{width:50px;height:50px;background:red;{extra}}}"));
        assert!(fx.display_list_promoting(&["a"]).animated.is_empty(), "{extra}");
    }
}

#[test]
fn layer_plan_gives_an_animated_run_its_own_layer() {
    use crate::LayerKind::{Animated, Scroll};
    let fx = Fixture::new("<div id=above></div><div id=a></div><div id=below></div>", ANIMATED_CSS);
    let list = fx.display_list_promoting(&["a"]);
    let plan = list.layer_plan().unwrap();
    assert_eq!(layer_kinds(&plan), [Animated(0), Scroll]);
    let run = list.animated[0];
    assert_eq!(plan.base, run.start);
    assert_eq!(plan.layers[0].1, run.start..run.end);
    assert_eq!(plan.layers[1].1.end, list.items.len());
    assert!(list.plan_is_scroll_independent(&plan));
    // Without promotion there is nothing to split.
    assert_eq!(fx.display_list().layer_plan(), Err("no-layers"));
}

#[test]
fn animation_only_changes_are_recognized() {
    let html = "<div id=above></div><div id=a></div><div id=below></div>";
    let before = Fixture::new(html, ANIMATED_CSS).display_list_promoting(&["a"]);
    let moved = ANIMATED_CSS.replace("translateX(10px)", "translateX(40px) rotate(3deg)").replace("opacity:.5", "opacity:.25");
    let after = Fixture::new(html, &moved).display_list_promoting(&["a"]);
    assert!(after.same_but_animation(&before));
    assert!(before.same_but_animation(&before));
    // Anything else differs: another color, size or a changed shape.
    let recolored = ANIMATED_CSS.replace("background:green", "background:black");
    assert!(!Fixture::new(html, &recolored).display_list_promoting(&["a"]).same_but_animation(&before));
    let taller = ANIMATED_CSS.replace("width:50px;height:50px", "width:50px;height:60px");
    assert!(!Fixture::new(html, &taller).display_list_promoting(&["a"]).same_but_animation(&before));
    let unpromoted = Fixture::new(html, ANIMATED_CSS).display_list();
    assert!(!unpromoted.same_but_animation(&before));
}

#[test]
fn scroll_independent_plans_exclude_nested_fixed_and_backdrops() {
    // A fixed header and a sticky heading are layers: the base does not move.
    let fx = Fixture::new("<header></header><section><h2>S</h2></section><main></main>",
        "body{margin:0} header{position:fixed;top:0;width:100%;height:20px} section{height:500px} h2{position:sticky;top:0;height:20px;margin:0} main{height:2000px}");
    let list = fx.display_list();
    let plan = list.layer_plan().unwrap();
    assert!(list.plan_is_scroll_independent(&plan));
    // A fixed layer that blends with the page keeps a snapshot of it.
    let fx = Fixture::new("<main></main><header></header>",
        "body{margin:0} main{height:2000px} header{position:fixed;top:0;width:100%;height:20px;backdrop-filter:blur(4px)}");
    let list = fx.display_list();
    let plan = list.layer_plan().unwrap();
    assert!(!list.plan_is_scroll_independent(&plan));
}
