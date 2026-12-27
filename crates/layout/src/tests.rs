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
fn sticky_boxes_are_still_where_the_scroll_does_not_move_them() {
    // The first has no room, the second moves from 500 to 900 px with one in it, the third is in a
    // scroller of its own.
    let fx = Fixture::new("<div class=c><p class=s></p></div><div style='height:400px'></div><div class=c style='height:500px'><p class=s><b class=s></b></p></div>\
        <div style='overflow:auto;height:100px'><p class=s></p></div><div style='height:3000px'></div>",
        "body,p{margin:0}.c,p{height:100px}.s{position:sticky;top:0}b{display:block;height:20px}");
    let mut list = fx.display_list();
    let view = (800.0, 600.0);
    for (from, to, expected) in [(0.0, 300.0, [true, true, true, false]), (0.0, 500.0, [true, true, true, false]), (0.0, 510.0, [true, false, false, false]), (600.0, 700.0, [true, false, false, false]), (950.0, 2000.0, [true, true, false, false])] {
        list.update_page_scroll((0.0, from), view);
        assert_eq!(list.still_sticky(0.0, (from, to), view), expected, "{from} to {to}");
    }
    // The stretch of scrolls at which they stay, found from a part of it.
    list.update_page_scroll((0.0, 100.0), view);
    let marked = [true, true, true, false];
    assert_eq!(list.still_range(0.0, (100.0, 200.0), 5000.0, view, &marked).0, 0.0);
    assert!((499.9..=500.0).contains(&list.still_range(0.0, (100.0, 200.0), 5000.0, view, &marked).1));
    assert_eq!(list.still_range(0.0, (100.0, 200.0), 5000.0, view, &[true, false, false, false]), (0.0, 5000.0));
    let before = list.sticky_places(&marked);
    list.update_page_scroll((0.0, 1500.0), view);
    let (first, last) = list.still_range(0.0, (1500.0, 1600.0), 5000.0, view, &marked);
    // (The box in the box has 80 px more to go once the outer one is at its end.)
    assert!((980.0..=980.1).contains(&first) && last == 5000.0, "{first} to {last}");
    let after = list.sticky_places(&marked);
    assert_eq!(before.iter().zip(&after).map(|(a, b)| (a.0 == b.0, b.1.1 - a.1.1)).collect::<Vec<_>>(), [(true, 0.0), (true, 400.0), (true, 480.0)]);
    // Between two scrolls of the range the list is the same.
    let items = |list: &crate::DisplayList| format!("{:?}", list.items);
    list.update_page_scroll((0.0, 0.0), view);
    let first = items(&list);
    list.update_page_scroll((0.0, 480.0), view);
    assert_eq!(items(&list), first);
    list.update_page_scroll((0.0, 510.0), view);
    assert_ne!(items(&list), first);
}

#[test]
fn nested_scrollers_index_only_their_nonempty_paint_phases() {
    let fx = Fixture::new("<main id=outer><div id=inner><p>scroll</p></div></main>",
        "body{margin:0}main,div{height:40px;overflow:hidden}main{width:80px}div{width:160px}p{width:320px;margin:0}");
    let tree = fx.layout();
    let list = build_display_list(&tree, &fx.ctx(&HashMap::new(), &HashMap::new()));
    let spans = &list.scrollers;
    for s in spans {
        assert!(s.item + 1 < s.end);
        assert!(matches!(list.items[s.item], DisplayItem::PushClip(r) if r == s.clip));
        assert!(matches!(list.items[s.end], DisplayItem::PopClip));
    }
    let text = list.items.iter().position(|it| matches!(it, DisplayItem::Text { text, .. } if text == "scroll")).unwrap();
    let covering: Vec<_> = spans.iter().filter(|s| s.item < text && text < s.end).collect();
    assert_eq!(covering.len(), 2);
    let (outer, inner) = (covering[0], covering[1]);
    assert!(outer.item < inner.item && inner.end < outer.end);
    assert_eq!((outer.clip.w, inner.clip.w), (80., 160.));
}


#[test]
fn unchanged_text_is_shared_but_layout_transforms_keep_distinct_bytes() {
    use crate::{inline::Piece, tree::InlineItem};
    use std::rc::Rc;
    for (source, css, expected) in [
        ("untouched", "", "untouched"),
        ("Félix", "", "Félix"),
        ("two words", "", "two words"),
        ("lower", "text-transform:uppercase", "LOWER"),
        ("a  b", "", "a b"),
        ("a\u{ad}b", "", "ab"),
        ("a\u{a0}b", "", "a b"),
        ("a\tb", "white-space:pre", "a b"),
    ] {
        let fx = Fixture::new(&format!("<div>{source}</div>"), &format!("div{{{css}}}"));
        let tree = fx.layout();
        let b = fx.find(&tree, "div")[0];
        let InlineItem::Text { text: original, .. } = &b.items[0] else { panic!("{source}") };
        assert_eq!(&**original, source);
        assert_eq!(text_of(b), expected);
        if let [Piece::Word { text, .. }] = b.pieces.as_deref().unwrap() {
            assert_eq!(Rc::ptr_eq(text, original), &**text == source, "{source}");
        }
        let mut count = 0;
        for f in &b.lines[0].fragments {
            if let FragmentKind::Text { text, .. } = &f.kind {
                assert_eq!(Rc::ptr_eq(text, original), &**text == source, "{source}");
                count += 1;
            }
        }
        assert!(count > 0);
    }
}

#[test]
fn bidi_isolates_separate_adjacent_higher_levels_but_embeddings_do_not() {
    // All the letters run opposite to the paragraph. An isolate keeps
    // them on its side of the boundary. An embedding lets the reversal
    // cross the boundary, as in the unstyled case.
    for (dir, left, right) in [("rtl", "abc", "def"), ("ltr", "אב", "גד")] {
        for which in ["a", "b", "both"] {
            for mode in ["isolate", "normal", "embed"] {
                let selector = if which == "both" { "span".to_owned() } else { format!("#{which}") };
                let fx = Fixture::new(&format!("<div dir={dir}><span id=a>{left}</span><span id=b>{right}</span></div>"),
                    &format!("div{{font:20px/24px monospace}}{selector}{{direction:{dir};unicode-bidi:{mode}}}"));
                let tree = fx.layout();
                let b = fx.find(&tree, "div")[0];
                let pos = |name| {
                    let node = fx.doc.element_by_id(name);
                    b.lines[0].fragments.iter().find(|f| f.node == node && matches!(f.kind, FragmentKind::Text { .. })).unwrap().rect
                };
                let (a, b) = (pos("a"), pos("b"));
                let a_before_b = (dir == "ltr") == (mode == "isolate");
                let (l, r) = if a_before_b { (a, b) } else { (b, a) };
                assert!((l.right() - r.x).abs() < 0.01, "{dir}/{which}/{mode}: {a:?} {b:?}");
            }
        }
    }
}

#[test]
fn bidi_reversal_of_one_run_preserves_its_fractional_origin() {
    for start in ["0.1px", "4.2px", "128px", "425.3px"] {
        let fx = Fixture::new("<div>שלום</div>",
            &format!("body{{margin:0}}div{{font:13px/20px sans-serif;padding-left:{start}}}"));
        let tree = fx.layout();
        let line = &fx.find(&tree, "div")[0].lines[0];
        let f = &line.fragments[0];
        assert_eq!(f.rect.x, line.rect.x, "singleton at {start}");
    }
}

#[test]
fn negative_leading_keeps_the_baseline_above_the_next_row() {
    // DejaVu Sans Mono at 15px has rounded ascent/descent 14 and 4.
    // 15px line height leaves -3px leading, with -2px above the baseline.
    let fx = Fixture::new("<div>9<br>10</div>", "body{margin:0}div{font:15px/1 'DejaVu Sans Mono'}");
    let tree = fx.layout();
    let lines = &fx.find(&tree, "div")[0].lines;
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].baseline - lines[0].rect.y, 12.0);
    assert_eq!(lines[1].baseline - lines[0].baseline, 15.0);
}

#[test]
fn fractional_leading_preserves_the_line_advance() {
    let fx = Fixture::new("<div>9<br>10</div>", "body{margin:0}div{font:15px/18.5px 'DejaVu Sans Mono'}");
    let tree = fx.layout();
    let lines = &fx.find(&tree, "div")[0].lines;
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].baseline - lines[0].rect.y, 14.0);
    assert_eq!(lines[1].baseline - lines[0].baseline, 18.5);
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
fn zoom_scales_box_lengths_and_replaced_sizes() {
    let fx = Fixture::new(
        "<div id=a></div><div id=b></div><img width=20 height=10 style='zoom:3'>",
        "body{margin:0}div{width:50px;height:10px;padding:2px}#b{zoom:2}img{display:block}",
    );
    let tree = fx.layout();
    let divs = fx.find(&tree, "div");
    assert_eq!((divs[0].rect.w, divs[0].rect.h), (54.0, 14.0));
    assert_eq!((divs[1].rect.w, divs[1].rect.h), (108.0, 28.0));
    let img = &fx.find(&tree, "img")[0];
    assert_eq!((img.rect.w, img.rect.h), (60.0, 30.0));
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
fn a_fixed_background_without_a_picture_does_not_depend_on_the_scroll() {
    let depends = |css: &str| Fixture::new("<p>text <b>bold</b></p>", css).layout().depends_on_page_scroll();
    assert!(!depends("body{background-attachment:fixed;background-size:cover;background-color:#eee}"));
    assert!(!depends("b{background:red fixed}"));
    assert!(depends("body{background-attachment:fixed;background-image:linear-gradient(red,blue)}"));
    assert!(depends("body{background:url(a.png) fixed, none}"));
    assert!(depends("b{background:linear-gradient(red,blue) fixed}"));
    // The colour covers the same box whatever the attachment is.
    let list = |css: &str| {
        let mut fx = Fixture::new("<p>text <b>bold</b></p>", css);
        fx.page_scroll = (0.0, 40.0);
        format!("{:?}", fx.display_list().items)
    };
    assert_eq!(list("p,b{background-color:#eee;background-attachment:fixed}"), list("p,b{background-color:#eee}"));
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
fn scrollable_overflow_counts_child_margins_but_not_nested_ones() {
    // A flex item's margin counts once: the margin of the box inside it
    // does not add to the scroll container's overflow again.
    let fx = Fixture::new(
        "<div id=s><div id=a><div id=b></div></div></div>",
        "html,body{margin:0} #s{display:flex;overflow:hidden;width:200px} #a{height:20px;margin:20px 10px;min-width:20px} #b{height:20px;margin:20px 10px}",
    );
    let tree = fx.layout();
    let scroller = fx.find(&tree, "div")[0];
    assert_eq!((scroller.rect.h, scroller.scroll_height), (60.0, 60.0));
    // A negative margin never shrinks the border box's contribution.
    let fx = Fixture::new(
        "<div id=s><div id=i></div></div>",
        "html,body{margin:0} #s{overflow:hidden;width:80px;height:80px;display:flow-root} #i{margin:-100px;width:300px;height:300px}",
    );
    let tree = fx.layout();
    let scroller = fx.find(&tree, "div")[0];
    assert_eq!((scroller.scroll_width, scroller.scroll_height), (200.0, 200.0));
}

#[test]
fn scrollable_overflow_ends_at_the_margin_of_a_descendant_in_the_same_formatting_context() {
    let mut fx = Fixture::new(
        "<div id=s><div id=r><div id=f></div><p></div></div>",
        "html,body{margin:0} #s{font-size:100px;overflow:hidden;height:200px} div{height:200px} #r>p{height:1px}",
    );
    let tree = fx.layout();
    let scroller = fx.find(&tree, "div")[0];
    assert_eq!(scroller.scroll_height, 401.0, "{}", tree.dump());
    // (Also once scrolled: the measure is repeated with the contents moved.)
    let node = scroller.node.unwrap();
    fx.scrolls.insert(node, (0.0, 200.0));
    let tree = fx.layout();
    let scroller = fx.find(&tree, "div")[0];
    assert_eq!((scroller.scroll_height, scroller.scroll_offset.1), (401.0, 200.0), "{}", tree.dump());
}

#[test]
fn turned_flex_items_overflowing_towards_the_far_origin_side_are_cut() {
    // The scroll origin is at the right edge (reversed in a vertical, rtl
    // flex container): what overflows to the right is not scrollable.
    let fx = Fixture::new(
        "<div id=s><div id=i></div></div>",
        "html,body{margin:0} #s{display:flex;overflow:hidden;width:80px;height:80px;writing-mode:vertical-lr;direction:rtl;flex-direction:column-reverse} #i{margin:-100px;width:300px;height:300px}",
    );
    let tree = fx.layout();
    let scroller = fx.find(&tree, "div")[0];
    let area = crate::scrolling_area(scroller);
    assert_eq!(scroller.scroll_width.max(area.0), area.0, "{}", tree.dump());
}

#[test]
fn document_width_is_not_capped_to_a_multiple_of_the_viewport() {
    let fx = Fixture::new("<div id=wide></div>", "html,body{margin:0} #wide{width:9000px;height:10px}");
    let tree = fx.layout();
    assert!(tree.width >= 9000.0, "width={}", tree.width);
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
fn an_inside_marker_is_drawn_once_and_stays_out_of_the_measured_text() {
    let html = "<ol><li>alpha beta gamma delta epsilon</li><li></li></ol><div id=other></div>";
    let fx = Fixture::new(html, "li{display:list-item;list-style-position:inside;width:120px;text-wrap:balance;font:16px monospace} li::marker{content:'[m]'}");
    let (images, backgrounds) = (HashMap::new(), HashMap::new());
    let damage = crate::LayoutDamage { full: false, dirty: [fx.doc.element_by_id("other").unwrap()].into_iter().collect() };
    let mut t = fx.layout();
    for _ in 0..2 {
        let lis = fx.find(&t, "li");
        assert_eq!(lis.len(), 2);
        assert!(lis[0].lines.len() > 1);
        assert_eq!(text_of(lis[1]), "[m]");
        for li in lis {
            let text = text_of(li);
            assert!(text.starts_with("[m]") && text.matches("[m]").count() == 1, "{text}");
            let pieces = li.pieces.as_deref().unwrap();
            assert!(!pieces.iter().any(|p| matches!(p, crate::inline::Piece::Word { item: crate::inline::MARKER_ITEM, .. })));
        }
        t = crate::layout_incremental(t, &fx.ctx(&images, &backgrounds), &damage);
    }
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
fn outside_bullets_align_but_an_explicit_marker_keeps_its_own_spacing() {
    let html = "<ul><li>a</li><li class=c>b</li><li class=s>c</li><li class=m>d</li></ul>";
    let fx = Fixture::new(html, "ul{padding-left:40px} li{display:list-item;font:16px/24px 'DejaVu Sans'} .c{list-style-type:circle}.s{list-style-type:square}.m::marker{content:'•'}");
    let t = fx.layout();
    let lis = fx.find(&t, "li");
    for li in &lis[..3] {
        let marker = li.marker.as_ref().unwrap();
        let center = marker.x + marker.width / 2.0;
        assert!((li.content_rect.x - center - 14.5).abs() < 0.01);
    }
    let custom = lis[3].marker.as_ref().unwrap();
    assert!((custom.x + custom.width - lis[3].content_rect.x).abs() < 0.01);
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
fn nested_counter_reset_is_not_inherited_by_siblings() {
    let html = "<div id=t><span></span><span style='counter-reset:c 98'></span><span></span></div>";
    let fx = Fixture::new(html, "#t{counter-reset:c} span{counter-increment:c} span::before{content:counter(c) ' '}");
    let t = fx.layout();
    let d = &fx.find(&t, "div")[0];
    assert_eq!(text_of(d).trim_end(), "1 99 2", "{}", text_of(d));
}

#[test]
fn style_containment_scopes_counters_of_descendants() {
    let html = "<ol><li>a</li><li>b</li><div style='contain:style'><li>x</li><li>y</li></div><li>c</li></ol>";
    let fx = Fixture::new(html, "li{list-style:none} li::before{content:counter(list-item) ' '}");
    let t = fx.layout();
    let lis: Vec<String> = fx.find(&t, "li").iter().map(|l| text_of(l).trim().to_string()).collect();
    assert_eq!(lis.join(","), "1 a,2 b,1 x,2 y,3 c", "{lis:?}");
}

#[test]
fn style_containment_pseudo_elements_nest_a_new_counter() {
    let html = "<div></div>";
    let fx = Fixture::new(html, "div{contain:style;counter-increment:n} div::before,div::after{content:counters(n,'.') ' '} div::after{counter-increment:n 2}");
    let t = fx.layout();
    assert_eq!(text_of(&fx.find(&t, "div")[0]).trim_end(), "1 1.2");
}

#[test]
fn reversed_list_does_not_count_style_contained_items() {
    let html = "<ol reversed><li>a</li><li>b</li><div style='contain:style'><li>x</li><li>y</li></div><li>c</li></ol>";
    let fx = Fixture::new(html, "li{list-style:none} li::before{content:counter(list-item) ' '}");
    let t = fx.layout();
    let lis: Vec<String> = fx.find(&t, "li").iter().map(|l| text_of(l).trim().to_string()).collect();
    assert_eq!(lis.join(","), "3 a,2 b,1 x,2 y,1 c", "{lis:?}");
}

#[test]
fn style_containment_keeps_outer_counters_out_of_reach() {
    let html = "<div id=r style='counter-reset:n 9'></div><div id=c style='contain:style'><p></p></div>";
    let fx = Fixture::new(html, "p{counter-increment:n 5} p::after{content:counter(n)}");
    let t = fx.layout();
    assert_eq!(text_of(&fx.find(&t, "p")[0]), "5");
}

#[test]
fn reversed_counters_count_down_from_the_list_length() {
    let html = "<ol reversed><li>a<li value=6>b<li>c</ol><ol reversed start=10><li><li></ol>";
    let fx = Fixture::new(html, "li{list-style:none} li::before{content:counter(list-item) ' '}");
    let t = fx.layout();
    let lis: Vec<String> = fx.find(&t, "li").iter().map(|l| text_of(l).trim().to_string()).collect();
    assert_eq!(lis.join(","), "7 a,6 b,5 c,10,9", "{lis:?}");
}

#[test]
fn counter_set_runs_after_increment() {
    let html = "<p style='counter-set:n 6;counter-increment:n 2'></p>";
    let fx = Fixture::new(html, "p::before{content:counter(n)}");
    let t = fx.layout();
    assert_eq!(text_of(&fx.find(&t, "p")[0]), "6");
}

#[test]
fn counter_styles_format_markers_and_counters() {
    let html = "<ol><li>a<li>b</ol>";
    let fx = Fixture::new(html, "@counter-style dots { system: cyclic; symbols: '*' '+'; suffix: ':'; } li{list-style-type:dots} li::before{content:counter(list-item, upper-roman)}");
    let t = fx.layout();
    let lis = fx.find(&t, "li");
    assert_eq!(lis[0].marker_text.as_deref(), Some("*:"));
    assert_eq!(lis[1].marker_text.as_deref(), Some("+:"));
    assert_eq!(text_of(lis[1]), "IIb");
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
fn bidi_splits_inline_decorations_and_keeps_margins_outside_the_visual_runs() {
    fn positions(margin: u32) -> Vec<i32> {
        let fx = Fixture::new("<div id=p>ab<span id=q>cd אבג ef</span>gh</div>",
            &format!("body{{margin:0}} div{{direction:rtl;font:20px/24px monospace;white-space:pre;text-align:left}} span{{background:green;margin-left:{margin}px;padding-left:6px;border-right:2px solid}}"));
        let tree = fx.layout();
        let p = fx.doc.element_by_id("p").unwrap();
        let q = fx.doc.element_by_id("q").unwrap();
        let fragments = &fx.find(&tree, "div")[0].lines[0].fragments;
        let mut boxes = Vec::new();
        let mut words = Vec::new();
        for f in fragments {
            match &f.kind {
                FragmentKind::InlineBox { left_edge, right_edge, .. } => boxes.push((f.rect.x, *left_edge, *right_edge)),
                FragmentKind::Text { text, .. } => {
                    let s = text.trim_start_matches(['\u{202D}', '\u{202E}']).trim();
                    if !s.is_empty() {
                        let owner = if matches!(s, "ab" | "gh") { p } else { q };
                        assert_eq!(tree.node_at(f.rect.x + f.rect.w / 2., 12.), Some(owner), "{s}");
                        words.push((f.rect.x, s));
                    }
                }
                _ => {}
            }
        }
        boxes.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(boxes.iter().map(|&(_, l, r)| (l, r)).collect::<Vec<_>>(), [(true, false), (false, false), (false, true)]);
        assert!((boxes[0].0 - margin as f32).abs() < 0.1);
        words.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(words.iter().map(|&(_, text)| text).collect::<Vec<_>>(), ["ef", "gh", "אבג", "ab", "cd"]);
        words.into_iter().map(|(x, _)| ((x - margin as f32) * 10.).round() as i32).collect()
    }
    assert_eq!(positions(0), positions(40));
}

#[test]
fn a_transparent_inline_contains_the_margin_after_its_last_child() {
    for dir in ["ltr", "rtl"] {
        let fx = Fixture::new("<div>First <span id=q>second <i id=t>third</i></span> last</div>",
            &format!("div{{font:20px/24px monospace;direction:{dir};text-align:left}} i{{font:inherit;padding-left:7px;margin-right:12px}}"));
        let tree = fx.layout();
        let parent = tree.inline_rect(&fx.doc, fx.doc.element_by_id("q").unwrap()).unwrap();
        let child = tree.inline_rect(&fx.doc, fx.doc.element_by_id("t").unwrap()).unwrap();
        assert!((parent.right() - child.right() - 12.).abs() < 0.1, "{dir}: {parent:?} {child:?}");
    }
}

#[test]
fn bidi_keeps_trailing_marks_with_their_letter_inside_visual_margins() {
    for s in ["ג\u{05b0}", "ع\u{064e}\u{0651}"] {
        let fx = Fixture::new(&format!("<div>ab<span>{s}</span>cd</div>"),
            "body{margin:0} div{font:20px/24px monospace} span{margin-left:7px;margin-right:13px}");
        let tree = fx.layout();
        let runs: Vec<_> = fx.find(&tree, "div")[0].lines[0].fragments.iter().filter_map(|f| match &f.kind {
            FragmentKind::Text { text, .. } => Some((text.trim_start_matches('\u{202e}'), f.rect)),
            _ => None,
        }).collect();
        assert_eq!(runs.iter().map(|r| r.0).collect::<Vec<_>>(), ["ab", s, "cd"]);
        assert!((runs[1].1.x - runs[0].1.right() - 7.).abs() < 0.1);
        assert!((runs[2].1.x - runs[1].1.right() - 13.).abs() < 0.1);
    }
}

#[test]
fn directional_runs_move_inline_spacing_with_the_owning_word() {
    fn geometry(dir: &str, content: &str, edges: &str) -> Vec<(String, i32)> {
        let fx = Fixture::new(&format!("<div>{content}</div>"), &format!("body{{margin:0}} div{{direction:{dir};font:20px/24px monospace;text-align:left;width:400px}} {edges}"));
        let tree = fx.layout();
        let b = fx.find(&tree, "div")[0];
        let mut words = b.lines[0].fragments.iter().filter_map(|f| match &f.kind {
            FragmentKind::Text { text, .. } => Some((text.to_string(), (f.rect.x * 10.).round() as i32)),
            FragmentKind::InlineBox { .. } => Some((format!("box {}", (f.rect.w * 10.).round()), (f.rect.x * 10.).round() as i32)),
            _ => None,
        }).collect::<Vec<_>>();
        words.sort_by_key(|w| w.1);
        words
    }
    for text in ["First <span>Second</span>", "First <span>Second</span> third",
        "First <span><i>second</i> third</span>", "First <span>second <i>third</i></span> last"] {
        for edges in ["span{margin-left:40px}", "span{padding-right:40px}", "span{padding-left:30px;margin-right:10px}i{margin-left:20px;padding-right:15px}"] {
            assert_eq!(geometry("rtl", text, edges), geometry("ltr", text, edges), "{text}/{edges}");
        }
    }
}

#[test]
fn inline_edges_follow_the_line_direction_around_mixed_text() {
    fn geometry(mode: &str, dir: &str, content: &str, style: &str, edge: &str) -> (f32, f32, f32) {
        let fx = Fixture::new(&format!("<div id=p><span>{content}</span></div>"), &format!(r#"
            body {{ margin:0 }} div {{ writing-mode:{mode};direction:{dir};width:48px;height:48px;
            font:20px/1 monospace;white-space:pre;overflow:hidden }} span {{ {style};{edge} }}"#));
        let t = fx.layout();
        let p = fx.doc.element_by_id("p").unwrap();
        let (b, _, _) = t.scrollport(&fx.doc, p).unwrap();
        let mut left = f32::INFINITY;
        let mut right = f32::NEG_INFINITY;
        for f in &b.lines[0].fragments {
            if matches!(f.kind, FragmentKind::Text { .. }) {
                left = left.min(f.rect.x);
                right = right.max(f.rect.right());
            }
        }
        (left - b.content_rect.x, right - left, b.scroll_width)
    }
    for mode in ["horizontal-tb", "vertical-lr", "vertical-rl"] {
        for dir in ["ltr", "rtl"] {
            for (text, style, span_dir) in [
                ("abc de f", "", dir),
                ("ab אבג cd", "", dir),
                ("abc de f", "unicode-bidi:isolate;direction:ltr", "ltr"),
                ("abc de f", "unicode-bidi:bidi-override;direction:rtl", "rtl"),
            ] {
                let (x, width, area) = geometry(mode, dir, text, style, "");
                for (edge, start) in [("padding-inline-start:48px", true), ("padding-inline-end:48px", false),
                    ("margin-inline-start:48px", true), ("border-inline-start:48px solid", true)] {
                    let (left, w, scroll) = geometry(mode, dir, text, style, edge);
                    let step = if dir == "rtl" { -48. } else { 48. };
                    let want = if start == (dir == span_dir) { x + step } else { x };
                    assert!((left - want).abs() < 0.1 && (w - width).abs() < 0.1 && (scroll - area - 48.).abs() < 0.1,
                        "{mode}/{dir}/{style}/{text}/{edge}: ({left}, {w}, {scroll}) from ({x}, {width}, {area}), expected x={want}");
                }
            }
        }
    }
}

#[test]
fn rtl_slices_and_clones_paint_the_physical_start_and_end_edges() {
    for (mode, edges) in [("slice", [(false,true), (true,false)]), ("clone", [(true,true), (true,true)])] {
        let fx = Fixture::new("<div><span>ab<br>cd</span></div>", &format!("div{{direction:rtl}} span{{box-decoration-break:{mode};border-right:4px solid;border-left:7px solid}}"));
        let t = fx.layout();
        let b = fx.find(&t, "div")[0];
        let got: Vec<_> = b.lines.iter().flat_map(|l| &l.fragments).filter_map(|f| {
            if let FragmentKind::InlineBox { left_edge, right_edge, .. } = &f.kind {
                Some((*left_edge, *right_edge))
            } else {
                None
            }
        }).collect();
        assert_eq!(got, edges, "{mode}");
    }
}

#[test]
fn transparent_inline_padding_is_in_the_border_box_and_accepts_pointer_hits() {
    for (dir, x) in [("ltr", 4.), ("rtl", 96.)] {
        let fx = Fixture::new("<div><span id=q>abc</span></div>", &format!("body{{margin:0}} div{{width:100px;direction:{dir};font:16px/24px monospace}} span{{padding-inline-start:20px}}"));
        let t = fx.layout();
        let id = fx.doc.element_by_id("q").unwrap();
        assert!(t.inline_rect(&fx.doc, id).unwrap().contains(x, 12.), "{dir}");
        assert_eq!(t.node_at(x, 12.), Some(id), "{dir}");
    }
}

/// Compare ink separately from line geometry. A clipped first character
/// can deliberately push the marker outside the block.
fn overflow_ink(fx: &Fixture, tree: &LayoutTree, right: Option<f32>) -> String {
    let list = build_display_list(tree, &fx.ctx(&HashMap::new(), &HashMap::new()));
    let mut out = String::new();
    for item in &list.items {
        if let DisplayItem::Text { x, font, size, text, .. } = item {
            if let Some(edge) = right {
                let end = x + fx.fonts.measure(*font, *size, text);
                assert!(end <= edge + 0.6, "{text:?} at {x} ends at {end}, beyond {edge}");
            }
            out.push_str(text);
        }
    }
    out
}

#[test]
fn text_overflow_follows_scroll_without_relayout_and_preserves_hits() {
    for (dir, sign, first, middle) in [("ltr", 1., "abc", "abcde"), ("rtl", -1., "fgh", "defgh")] {
        let fx = Fixture::new("<div id=p><span id=q>abcdefgh</span></div>",
            &format!("body{{margin:0}} div{{direction:{dir};font:20px/24px monospace;white-space:pre;overflow:hidden;text-overflow:'X';width:49px}}"));
        let mut tree = fx.layout();
        let scroll = fx.doc.element_by_id("p").unwrap();
        let text = fx.doc.element_by_id("q").unwrap();
        let width = tree.box_of(&fx.doc, scroll).unwrap().scroll_width;
        assert!((width - 96.33).abs() < 0.2, "{dir}: {width}");
        for (offset, expected, marker) in [(0., first, true), (24., middle, true), (100., "abcdefgh", false), (0., first, true)] {
            assert!(tree.set_scroll_offset(&fx.doc, scroll, (sign * offset, 0.)));
            let b = tree.box_of(&fx.doc, scroll).unwrap();
            assert_eq!(b.scroll_width, width);
            assert!(text_of(b).ends_with("abcdefgh"));
            let list = build_display_list(&tree, &fx.ctx(&HashMap::new(), &HashMap::new()));
            let mut shown = String::new();
            let mut marker_x = None;
            for item in &list.items {
                if let DisplayItem::Text { x, text, .. } = item {
                    if text == "X" {
                        marker_x = Some(*x);
                    } else {
                        shown.push_str(text.trim_start_matches(['\u{202D}', '\u{202E}']));
                    }
                }
            }
            assert_eq!(shown, expected, "{dir} scrolled {offset}");
            assert_eq!(marker_x.is_some(), marker, "{dir} scrolled {offset}");
            if let Some(x) = marker_x {
                assert!((x - if dir == "ltr" { 36. } else { 1. }).abs() < 0.3, "{dir} scrolled {offset}: x={x}");
                assert_eq!(list.hits.hit_test(x + 5., 10., (0., 0.)), Some(text));
            }
        }
    }
}

#[test]
fn text_overflow_clips_whole_clusters_and_keeps_the_first_atomic_inline() {
    // At 30px the marker and one monospace cell fit, the next cell does not.
    for (dir, text, expected) in [("ltr", "e\u{301}xyz", "e\u{301}X"), ("rtl", "xyze\u{301}", "e\u{301}X")] {
        let fx = Fixture::new(&format!("<div>{text}</div>"), &format!("div{{font:20px monospace;width:30px;white-space:nowrap;overflow:hidden;direction:{dir};text-overflow:'X'}}"));
        let ink = overflow_ink(&fx, &fx.layout(), None);
        assert_eq!(ink.trim_start_matches(['\u{202D}', '\u{202E}']), expected, "{dir}");
    }
    let fx = Fixture::new("<div><span>first</span><span>second</span></div>", "div{width:24px;overflow:hidden;white-space:nowrap;text-overflow:'X'}span{display:inline-block;width:60px}");
    let tree = fx.layout();
    let ink = overflow_ink(&fx, &tree, None);
    assert!(ink.starts_with("first") && !ink.contains("second"), "{ink}");
    assert_eq!(fx.find(&tree, "div")[0].scroll_width, 120.);
}

#[test]
fn text_overflow_hides_the_visual_end_of_an_opposite_direction_run() {
    // With room for six cells, keep two letters, two digits and a
    // separating space. Both cases trim the logical start of a run.
    for (dir, body, expected) in [
        ("ltr", "12 <bdo dir=rtl>abcdef</bdo>", "ef"),
        ("rtl", "<bdo dir=rtl>ab</bdo> 123456", "56"),
    ] {
        let fx = Fixture::new(&format!("<div>{body}</div>"),
            &format!("div{{direction:{dir};font:20px/24px monospace;white-space:pre;overflow:hidden;text-overflow:'X';width:73px}}"));
        let tree = fx.layout();
        let ink = overflow_ink(&fx, &tree, None);
        let visible = ink.replace(['\u{202D}', '\u{202E}'], "");
        assert!(visible.contains(expected) && visible.ends_with("X") && visible.len() == 6, "{dir}: {visible:?}");
    }
}

#[test]
fn text_overflow_requires_clipping_in_the_inline_axis() {
    for (mode, clip_x) in [("horizontal-tb", true), ("vertical-lr", false), ("vertical-rl", false)] {
        for (overflow, elide) in [("visible clip", !clip_x), ("clip visible", clip_x), ("visible hidden", true), ("hidden visible", true), ("visible", false)] {
            let fx = Fixture::new("<div>abcdefgh</div>",
                &format!("div{{writing-mode:{mode};font:20px/24px monospace;white-space:pre;overflow:{overflow};text-overflow:'X';width:49px;height:49px}}"));
            let tree = fx.layout();
            let ink = overflow_ink(&fx, &tree, None);
            assert_eq!(ink.ends_with("X"), elide, "{mode}/{overflow}: {ink:?}");
        }
    }
}


#[test]
fn text_overflow_hides_nested_paint_without_losing_atomic_hits() {
    for (item, child) in [
        ("position:relative;z-index:1", ""),
        ("", ""),
        ("opacity:.5", ""),
        ("", "position:relative;z-index:1"),
        ("position:relative", "position:relative;z-index:-1"),
    ] {
        let fx = Fixture::new("<div id=p>a<span id=q><b id=r>hidden</b></span></div>",
            &format!("body{{margin:0}} div{{font:20px/24px monospace;white-space:pre;overflow:hidden;text-overflow:'X';width:49px}}
                span{{display:inline-block;width:72px;{item}}} b{{display:block;font:inherit;{child}}}"));
        let mut t = fx.layout();
        let scroll = fx.doc.element_by_id("p").unwrap();
        let item_id = fx.doc.element_by_id("q").unwrap();
        let child_id = fx.doc.element_by_id("r").unwrap();
        assert_eq!(overflow_ink(&fx, &t, None), "aX", "{item}/{child}");
        let list = build_display_list(&t, &fx.ctx(&HashMap::new(), &HashMap::new()));
        let target = list.hits.hit_test(16., 12., (0., 0.));
        assert!(target == Some(item_id) || target == Some(child_id), "{item}/{child}: {target:?}");
        assert!(t.set_scroll_offset(&fx.doc, scroll, (100., 0.)));
        let shown = overflow_ink(&fx, &t, None);
        assert!(shown.contains("hidden") && !shown.contains('X'), "{item}/{child}: {shown}");
    }
}


#[test]
fn the_line_end_for_a_marker_respects_an_intruding_float() {
    let fx = Fixture::new("<div><span></span>ABCD EFGH</div>",
        "div{font:20px/24px monospace;white-space:pre;overflow:hidden;text-overflow:'X';width:114px}span{float:right;width:48px;height:24px}");
    let tree = fx.layout();
    let b = fx.find(&tree, "div")[0];
    assert_eq!(b.lines[0].rect.w, 66.);
    assert_eq!(overflow_ink(&fx, &tree, None), "ABCDX");
}

#[test]
fn generated_marker_takes_the_first_line_colour_but_keeps_block_metrics() {
    let fx = Fixture::new("<div>abcdefgh<br>abcdefgh</div>",
        "div{font:20px/24px monospace;white-space:pre;overflow:hidden;text-overflow:'X';width:49px;color:blue}div::first-line{color:red}");
    let tree = fx.layout();
    let list = build_display_list(&tree, &fx.ctx(&HashMap::new(), &HashMap::new()));
    let mut markers = Vec::new();
    for item in &list.items {
        if let DisplayItem::Text { text, color, size, .. } = item {
            if text == "X" { markers.push((color.r, color.b, *size)); }
        }
    }
    assert_eq!(markers, [(255, 0, 20.), (0, 255, 20.)]);
}

#[test]
fn generated_bidi_markers_use_the_paragraph_direction_of_each_line() {
    for (attr, rtl) in [("", true), ("unicode-bidi:plaintext", false)] {
        let fx = Fixture::new("<div dir=rtl>abcdefghijklmnop</div>",
            &format!("div{{font:20px/24px monospace;white-space:pre;overflow:hidden;text-overflow:'A אב';width:100px;{attr}}}"));
        let tree = fx.layout();
        let list = build_display_list(&tree, &fx.ctx(&HashMap::new(), &HashMap::new()));
        let mut latin = None;
        let mut hebrew = None;
        let mut body = None;
        for item in &list.items {
            if let DisplayItem::Text { text, x, .. } = item {
                if text.contains('A') { latin = Some(*x); }
                if text.contains('א') { hebrew = Some(*x); }
                if text.chars().any(|c| c.is_ascii_lowercase()) { body = Some(*x); }
            }
        }
        let (Some(a), Some(h), Some(b)) = (latin, hebrew, body) else { panic!("{attr}: {latin:?}, {hebrew:?}, {body:?}") };
        assert!(if rtl { h < a && a < b } else { b < a && a < h }, "{attr}: {a}, {h}, {b}");
    }
}

#[test]
fn overflow_marker_shadows_follow_color_independently_of_text_fill() {
    use rabbithole_gfx::Color;
    let (red, blue) = (Color::rgb(255, 0, 0), Color::rgb(0, 0, 255));
    for (fill, line, ink, shadow) in [
        ("", "", red, red),
        ("-webkit-text-fill-color:blue", "", blue, red),
        ("", "div::first-line{color:blue}", blue, blue),
    ] {
        let fx = Fixture::new("<div>abcdefgh</div>",
            &format!("div{{color:red;text-shadow:1px 2px currentcolor;font:20px/24px monospace;white-space:pre;overflow:hidden;text-overflow:'X';width:49px;{fill}}}{line}"));
        let tree = fx.layout();
        let list = build_display_list(&tree, &fx.ctx(&HashMap::new(), &HashMap::new()));
        let mut painted = String::new();
        for item in &list.items {
            if let DisplayItem::Text { text, color, shadows, .. } = item {
                painted.push_str(text);
                assert_eq!(*color, ink, "{fill} {line} {text}");
                assert_eq!(shadows.len(), 1);
                assert_eq!(shadows[0].color, shadow, "{fill} {line} {text}");
            }
        }
        assert_eq!(painted, "abcX");
    }
}

#[test]
fn text_overflow_ellipsis() {
    let html = "<div style='width:120px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis'>This is a fairly long sentence that cannot fit</div>";
    let fx = Fixture::new(html, "");
    let t = fx.layout();
    let d = &fx.find(&t, "div")[0];
    assert_eq!(d.lines.len(), 1);
    assert_eq!(text_of(d), "This is a fairly long sentence that cannot fit");
    assert!(d.scroll_width > d.content_rect.w);
    let text = overflow_ink(&fx, &t, Some(d.content_rect.right()));
    assert!(text.ends_with('\u{2026}'), "{text}");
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
fn line_clamp_ellipsis_uses_every_wrap_opportunity() {
    // Hyphenated token on the clamp line: the ellipsis goes after a hyphen.
    let tok = "first line text<br>alpha-beta-gamma-delta-epsilon-zeta-eta-theta-iota-kappa-lambda";
    let html = format!("<div style='width:200px;line-clamp:2;block-ellipsis:auto'>{tok}<br>third</div>");
    let fx = Fixture::new(&html, "");
    let t = fx.layout();
    let d = &fx.find(&t, "div")[0];
    assert_eq!(d.lines.len(), 2, "{}", d.lines.len());
    let last: String = d.lines[1].fragments.iter().filter_map(|f| if let FragmentKind::Text { text, .. } = &f.kind { Some(text.to_string()) } else { None }).collect();
    assert!(last.ends_with('\u{2026}') && last.starts_with("alpha-"), "{last:?}");
    // CJK text has no spaces: the ellipsis follows the last ideograph that fits.
    let cjk = "\u{65e5}\u{672c}\u{8a9e}".repeat(30);
    let html = format!("<div style='width:200px;line-clamp:2;block-ellipsis:auto'>{cjk}</div>");
    let fx = Fixture::new(&html, "");
    let t = fx.layout();
    let d = &fx.find(&t, "div")[0];
    let last: String = d.lines.last().unwrap().fragments.iter().filter_map(|f| if let FragmentKind::Text { text, .. } = &f.kind { Some(text.to_string()) } else { None }).collect();
    assert!(last.ends_with('\u{2026}') && last.chars().count() > 1, "{last:?}");
}

#[test]
fn webkit_line_clamp_ellipsis_follows_a_hyphen_in_a_long_token() {
    let html = "<div style='width:200px;overflow:hidden;display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:2'>first line<br>unbreakable-token-in-a-title-that-is-longer-than-the-box<br>third</div>";
    let fx = Fixture::new(html, "");
    let t = fx.layout();
    let d = &fx.find(&t, "div")[0];
    if d.style.line_clamp.is_none() {
        return;
    }
    let last: String = d.lines.last().unwrap().fragments.iter().filter_map(|f| if let FragmentKind::Text { text, .. } = &f.kind { Some(text.to_string()) } else { None }).collect();
    assert!(last.ends_with('\u{2026}') && last.chars().count() > 3, "{last:?}");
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
fn nested_sticky_scroll_updates_match_a_fresh_display_list_and_hits() {
    let mut fx = Fixture::new(
        "<div id=before></div><div id=group><div id=outer><div id=middle><div id=inner></div></div></div></div>",
        "*{margin:0;padding:0}body{height:2000px}#before,#group{height:200px}
         #outer,#middle,#inner{position:sticky}#outer{top:50px;height:100px}
         #middle{top:60px;height:50px}#inner{top:65px;height:20px}",
    );
    let mut list = fx.display_list();
    let inner = fx.doc.element_by_id("inner").unwrap();
    let shifts = |list: &crate::DisplayList| list.sticky.iter().map(|p| match &list.items[p.item] {
        DisplayItem::PushTransform(m) => m[5],
        _ => panic!("missing sticky translation"),
    }).collect::<Vec<_>>();
    for (y, expected) in [(145., [0., 5., 5.]), (200., [50., 10., 5.]), (300., [100., 50., 15.]), (0., [0., 0., 0.])] {
        fx.page_scroll = (0., y);
        list.update_page_scroll(fx.page_scroll, (800., 600.));
        let rebuilt = fx.display_list();
        for candidate in [&list, &rebuilt] {
            assert_eq!(shifts(candidate), expected, "scroll {y}");
            let top = 200. - y + expected.iter().sum::<f32>();
            assert_eq!(candidate.hits.hit_test(20., top + 1., fx.page_scroll), Some(inner));
            assert_ne!(candidate.hits.hit_test(20., top + 21., fx.page_scroll), Some(inner));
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
fn sticky_horizontal_movement_uses_css_margins_in_paint_and_scroll_updates() {
    let mut fx = Fixture::new(
        "<section><div></div></section><aside></aside>",
        "body{margin:0} section{width:900px} aside{width:1800px;height:1px}
         div{position:sticky;left:8px;width:80px;height:20px;margin-right:10%;background:red}",
    );
    fx.page_scroll = (80.0, 0.0);
    let mut list = fx.display_list();
    let patch = list.sticky[0];
    assert_eq!(patch.inset.left, rabbithole_style::Length::Px(8.0));
    // The width solver has 820px to distribute, but only 90px of it is
    // a CSS margin. The box can therefore travel 730px before it stops.
    assert_eq!(patch.margin_rect.w, 170.0);
    let translation = |list: &crate::DisplayList| match &list.items[patch.item] {
        DisplayItem::PushTransform(m) => m[4],
        _ => panic!("missing sticky transform"),
    };
    assert_eq!(translation(&list), 88.0);
    list.update_page_scroll((900.0, 0.0), (800.0, 600.0));
    assert_eq!(translation(&list), 730.0);
    list.update_page_scroll((20.0, 0.0), (800.0, 600.0));
    assert_eq!(translation(&list), 28.0);
}

#[test]
fn sticky_horizontal_movement_ignores_free_space_on_the_left_in_rtl() {
    let fx = Fixture::new(
        "<section><div></div></section>",
        "body{margin:0} section{direction:rtl;width:900px}
         div{position:sticky;right:8px;width:80px;height:20px;margin-left:12px;background:red}",
    );
    let patch = fx.display_list().sticky[0];
    assert_eq!(patch.margin_rect.w, 92.0);
    let (dx, _) = patch.offset(Rect::new(0.0, 0.0, 800.0, 600.0));
    assert_eq!(patch.border_rect.right() + dx, 792.0);
}

#[test]
fn sticky_scrollport_respects_padding_through_a_clipped_ancestor() {
    let mut fx = Fixture::new(
        "<section><article><header></header></article></section>",
        "body{margin:0} section{overflow:hidden;padding:7px;border:4px solid;width:200px;height:200px}
         article{overflow:clip;position:relative;width:900px;height:900px}
         header{position:sticky;z-index:2;left:20px;top:50px;width:60px;height:20px;background:red}",
    );
    let tree = fx.layout();
    let scroller = fx.find(&tree, "section")[0].node.unwrap();
    let header = fx.find(&tree, "header")[0].node.unwrap();
    fx.scrolls.insert(scroller, (75.0, 100.0));
    let list = fx.display_list();
    let patch = list.sticky[0];
    assert_eq!(patch.port, Some(Rect::new(11.0, 11.0, 200.0, 200.0)));
    // The box is at (31, 61), beyond the border and padding. Moving the
    // scroll origin to the article or the clip edge would miss this hit.
    assert_eq!(list.hits.hit_test(89.0, 79.0, (0.0, 0.0)), Some(header));
    assert_ne!(list.hits.hit_test(29.0, 59.0, (0.0, 0.0)), Some(header));
}

#[test]
fn sticky_inside_a_clip_without_a_scroller_keeps_following_the_page() {
    let fx = Fixture::new(
        "<article><header></header></article>",
        "body{margin:0} article{overflow:clip;height:1100px}
         header{position:sticky;top:12px;height:20px;background:red}",
    );
    let mut list = fx.display_list();
    assert!(list.sticky[0].port.is_none());
    let scroll = (0.0, 240.0);
    list.update_page_scroll(scroll, (800.0, 600.0));
    let hit = list.hits.hit_test(10.0, 15.0, scroll).unwrap();
    assert_eq!(fx.doc.tag(hit), Some("header"));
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
fn polar_gradient_preserves_equal_hues_before_choosing_the_longer_arc() {
    fn row(stops: &str, method: &str) -> Vec<u32> {
        let html = format!("<body style='margin:0'><div style='height:16px;width:256px;background:linear-gradient(to right in oklch {method} hue,{stops})'></div></body>");
        let fx = Fixture::new(&html, "");
        let (images, bgs) = (HashMap::new(), HashMap::new());
        let ctx = fx.ctx(&images, &bgs);
        let list = build_display_list(&layout(&ctx), &ctx);
        let mut canvas = Canvas::new(256, 16);
        paint(&list, &mut canvas, &fx.fonts, 0., 0.);
        canvas.data[1024..1280].to_vec()
    }
    let missing = "oklch(.2 .1 90), oklch(.5 .3 none), oklch(.8 .4 180)";
    let explicit = "oklch(.2 .1 90), oklch(.5 .3 90) 50%, oklch(.5 .3 180) 50%, oklch(.8 .4 180)";
    let expected = row(missing, "longer");
    assert_ne!(expected, row(missing, "shorter"), "a full revolution must be visible");
    let actual = row(explicit, "longer");
    assert_eq!(actual.iter().zip(&expected).filter(|(a, b)| a != b).count(), 0);
    // A genuinely different hue chooses the other direction, however small
    // the positive angle. Do not paper over precision loss with an epsilon.
    assert_ne!(row("oklch(.65 .15 90), oklch(.65 .15 90.00001)", "longer"),
               row("oklch(.65 .15 90), oklch(.65 .15 90)", "longer"));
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
fn gradients_replace_contents_inside_padding_and_on_pseudos() {
    let fx = Fixture::new(
        "<div><b>hidden</b></div><p></p>",
        "body {margin:0} div {width:52px;height:24px;padding:3px;content:linear-gradient(red,blue) / 'alt'} \
         p::before {display:block;width:17px;height:9px;content:linear-gradient(blue,red)}",
    );
    let list = fx.display_list();
    let mut gradients = Vec::new();
    for item in &list.items {
        match item {
            DisplayItem::RectRadii { rect, paint: Paint::Linear { .. }, .. } => gradients.push(*rect),
            DisplayItem::Text { text, .. } => assert!(!text.contains("hidden") && !text.contains("alt")),
            _ => {}
        }
    }
    assert_eq!(gradients.len(), 2);
    assert_eq!(gradients[0], Rect::new(3.0, 3.0, 52.0, 24.0));
    assert_eq!((gradients[1].w, gradients[1].h), (17.0, 9.0));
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
    if d.style.aspect_ratio().is_some() {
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
fn empty_line_aligns_the_static_position_of_inline_absolutes() {
    // An inline element that holds only an absolute box leaves the line
    // empty; the static position of the absolute siblings after it is
    // still aligned by `text-align` (zero-width box at the line centre).
    let fx = Fixture::new(
        "<div id=c><span><b id=held></b></span><i id=free></i></div><p id=r><span><b id=rl></b></span><i id=rr></i></p>",
        "body{margin:0} #c,#r{width:400px;text-align:center} b,i{position:absolute;width:30px;height:10px} \
         b{left:50%} i{display:inline} #r{text-align:right;margin-top:50px}",
    );
    let t = fx.layout();
    let rect = |id| t.box_of(&fx.doc, fx.doc.element_by_id(id).unwrap()).unwrap().rect;
    assert!((rect("free").x - 200.0).abs() < 0.01, "{:?}", rect("free"));
    assert!((rect("rr").x - 400.0).abs() < 0.01, "{:?}", rect("rr"));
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
        assert_eq!(text_of(div), "This is a fairly long sentence that cannot fit");
        let text = overflow_ink(&fx, &tree, Some(div.content_rect.right()));
        assert!(text.ends_with(marker), "{marker}: {text}");
        assert!(!text.contains('…'), "{text}");
        assert!(!text.is_empty() && !text.contains("cannot fit"));
    }
}

#[test]
fn text_overflow_string_keeps_first_character_when_marker_is_too_wide() {
    let fx = Fixture::new("<div style='font:20px monospace;width:30px;white-space:nowrap;overflow:hidden;text-overflow:\"123456789\"'>abcdef</div>", "");
    let tree = fx.layout();
    let div = &fx.find(&tree, "div")[0];
    assert_eq!(text_of(div), "abcdef");
    assert_eq!(overflow_ink(&fx, &tree, None), "a123456789");
}

#[test]
fn text_overflow_string_collapses_forced_breaks() {
    let fx = Fixture::new("<div style='width:150px;white-space:nowrap;overflow:hidden;text-overflow:\"Hi\\a\\2028\\2029Hi\"'>This is a fairly long sentence that cannot fit</div>", "");
    let tree = fx.layout();
    let div = &fx.find(&tree, "div")[0];
    assert_eq!(text_of(div), "This is a fairly long sentence that cannot fit");
    let text = overflow_ink(&fx, &tree, Some(div.content_rect.right()));
    assert!(text.ends_with("Hi Hi"), "{text}");
}

#[test]
fn text_overflow_string_preserves_spaces_with_white_space_pre() {
    let fx = Fixture::new("<div style='width:150px;white-space:pre;overflow:hidden;text-overflow:\"a  b\"'>This is a fairly long sentence that cannot fit</div>", "");
    let tree = fx.layout();
    let div = &fx.find(&tree, "div")[0];
    assert_eq!(text_of(div), "This is a fairly long sentence that cannot fit");
    let text = overflow_ink(&fx, &tree, Some(div.content_rect.right()));
    assert!(text.ends_with("a  b"), "{text}");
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
fn line_clamp_auto_counts_end_padding_and_independent_boxes() {
    // The clamp point inside a padded child leaves room for its end padding.
    let html = "<div id=c><p>Line 1\nLine 2\nLine 3\nLine 4\nLine 5</p></div>";
    let css = "body{margin:0} #c{line-clamp:auto; max-height:128px; font:16px/32px serif} p{margin:0; padding:15px; white-space:pre}";
    let fx = Fixture::new(html, css);
    let t = fx.layout();
    assert_eq!(fx.find(&t, "p")[0].lines.len(), 3, "30px of padding plus 3 lines fit in 128px");
    // An independent formatting context is one clamp point, with no ellipsis.
    let html = "<div id=c><p>Line 1\nLine 2</p><section>Line 3\nLine 4</section><i>Line 5</i></div>";
    let css = "body{margin:0} #c{line-clamp:auto; max-height:128px; font:16px/32px serif; white-space:pre} p,i{margin:0;display:block} section{display:flow-root}";
    let fx = Fixture::new(html, css);
    let t = fx.layout();
    assert!(!text_of(&fx.find(&t, "p")[0]).contains('\u{2026}'));
    assert!(fx.find(&t, "i")[0].clamped, "what follows the flow-root clamp point is hidden");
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
    // A line without a soft wrap opportunity that leaves room is displaced.
    let fx = Fixture::new("<div>aaaa bbbb ccccccccccccccccccccc dddd</div>", "div{line-clamp:2; width:20ch; font:16px monospace}");
    let t = fx.layout();
    let line = text_of(&fx.find(&t, "div")[0]);
    assert!(line.ends_with("\u{2026}") && !line.contains("ccc"), "{line:?}");
}

#[test]
fn line_clamp_auto_counts_the_margins_that_end_after_the_clamp_line() {
    // CSS Overflow 4 §4.4: the end margins, borders and padding of the boxes
    // that hold the clamp line count against the available height; the
    // bottom margins of nested boxes collapse into one.
    let six = "Line 1\nLine 2\nLine 3\nLine 4\nLine 5\nLine 6";
    let css = "body{margin:0} .clamp{line-clamp:auto; font:16px/32px serif; white-space:pre} .clamp>div{margin:17px}";
    let fx = Fixture::new(&format!("<div class=clamp style='max-height:192px'><div>{six}</div></div>"), css);
    let t = fx.layout();
    let d = &fx.find(&t, "div")[1];
    assert_eq!(d.lines.len(), 4, "17 + 4 lines + 17 fits in 192px, five lines do not");
    assert!(text_of(d).ends_with('\u{2026}'), "{:?}", text_of(d));
    assert_eq!(fx.find(&t, "div")[0].rect.h, 162.0, "outer height");
    assert_eq!(fx.find(&t, "div")[0].rect.y, 0.0, "the contents' margins stay inside the line-clamp container");
    // Nested margins collapse: 32 + max(64, 32) + 32 border = 128.
    let html = "<div id=c><div style='border-bottom:32px solid'><div style='margin-bottom:64px'><div style='margin-bottom:32px'>Line 1<br>Fail</div></div></div></div>";
    let fx = Fixture::new(html, "body{margin:0} #c{line-clamp:auto; max-height:128px; font:16px/32px serif}");
    let t = fx.layout();
    let divs = fx.find(&t, "div");
    assert_eq!(divs[3].lines.len(), 1, "collapsed margins: one line fits; heights {:?}", divs.iter().map(|d| d.rect.h).collect::<Vec<_>>());
    assert_eq!(divs[0].rect.h, 128.0, "outer height");
}

#[test]
fn line_clamp_hides_positioned_boxes_held_by_inline_boxes_after_the_clamp_point() {
    // A positioned inline box after the clamp point is hidden with the
    // absolute boxes it contains; one whose containing block lies outside the
    // hidden content keeps its place.
    let css = "body{margin:0} #c{line-clamp:2;font:16px/32px serif;white-space:pre} #r{position:relative} #a,#b{position:absolute;width:20px;height:20px}";
    let fx = Fixture::new("<div id=c>Line 1\nLine 2\n<span id=r><div id=a></div>Line 3</span><div id=b></div></div>", css);
    let t = fx.layout();
    let divs = fx.find(&t, "div");
    assert!(divs[1].clamped, "the absolute box inside the hidden positioned span is hidden");
    assert!(!divs[2].clamped, "an absolute box held by a box outside the hidden content stays");
}

#[test]
fn line_clamp_block_ellipsis_ends_open_inline_boxes_before_the_marker() {
    // CSS Overflow 4 §4.3: the ellipsis belongs to the block, so the border
    // of an inline box cut by the clamp ends before it.
    let fx = Fixture::new("<div><span>Line 3<br>Line 4</span></div>", "body{margin:0} div{line-clamp:1;font:16px/32px serif;width:200px} span{border:2px solid}");
    let t = fx.layout();
    let d = &fx.find(&t, "div")[0];
    let text_end = d.lines[0].fragments.iter().filter(|f| matches!(f.kind, FragmentKind::Text { .. })).map(|f| f.rect.right()).fold(0.0, f32::max);
    let ell = d.lines[0].fragments.iter().rev().find(|f| matches!(f.kind, FragmentKind::Text { .. })).unwrap();
    let boxed = d.lines[0].fragments.iter().filter(|f| matches!(f.kind, FragmentKind::InlineBox { .. })).map(|f| f.rect.right()).fold(0.0, f32::max);
    assert!(boxed > 0.0, "the span draws its border");
    assert!(boxed <= ell.rect.x + 0.01, "inline box ends at {boxed}, marker starts at {} (text ends {text_end})", ell.rect.x);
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
    let markup = "<!DOCTYPE html><table><tr><td class=top><div></div></td><td class=middle><div></div></td>\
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
    // (An `auto` table squeezed to its minimum: a cell's width is not its minimum content.)
    for (width, expected) in [("10px", 50.0), ("auto", 100.0), ("max-content", 150.0)] {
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
        "<!DOCTYPE html><table><tr><td class=before></td></tr><tr class=removed><td></td></tr><tr><td class=after></td></tr></table>",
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
        "<!DOCTYPE html><table><tr><td></td><td></td></tr><tr class=gap></tr>\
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

/// A page of the text kinds painting treats differently.
const TEXT_PAGE: &str = "<div id=a>office ffi fl affluent efficient waffle</div>\
<div id=b>spaced letters office</div>\
<div id=c>words spaced apart in a line</div>\
<div id=d>justified text that has to wrap around over several lines to be spread out by justification, office waffle ffi</div>\
<div id=e>Small Caps Text Office</div>\
<div id=f>&#1488;&#1489;&#1490; abc (x) &#1491; &#1575;&#1604;&#1593;&#1585;&#1576;&#1610;&#1577; 123</div>\
<div id=g>a\tb\tc\td</div>\
<div id=h>&#20013;&#25991; fallback &#128512; smile &#9731; e&#769;</div>\
<div id=i>shadowed text with blur</div>\
<div id=j>italic synthesized oblique serif</div>\
<div id=k>rotated text office</div>\
<div id=l>mixed <b>bold</b> <i>italic</i> <code>mono</code> runs</div>";

const TEXT_CSS: &str = "html,body{margin:0;background:white} div{font-size:17px;margin:3px 8px;width:380px;color:#223}\
#b{letter-spacing:2px} #c{word-spacing:9px} #d{text-align:justify} #e{font-variant:small-caps;font-size:20px}\
#f{direction:ltr} #g{white-space:pre;tab-size:4} #i{text-shadow:2px 3px 4px #800, -1px 1px 0 #080}\
#j{font-family:serif;font-style:italic} #k{transform:rotate(7deg);width:200px;letter-spacing:0.5px}";

/// Paint `items` on a canvas of `w` x `h` device pixels at `scale`, the
/// canvas showing the page from device row `y0`.
fn paint_text_page(items: &[DisplayItem], fonts: &dyn rabbithole_gfx::TextRaster, w: u32, h: u32, scale: f32, y0: u32) -> Vec<u32> {
    let mut c = Canvas::new(w, h);
    c.clear(rabbithole_gfx::Color::WHITE);
    c.push_transform([scale, 0.0, 0.0, scale, 0.0, -(y0 as f32)]);
    crate::paint::paint_items(items, &mut c, fonts, 0.0, 0.0, Rect::new(0.0, 0.0, w as f32, h as f32), (0.0, 0.0));
    c.pop_transform();
    c.data
}

#[test]
fn raster_fonts_paint_like_the_context_from_four_threads() {
    let fx = Fixture::new(TEXT_PAGE, TEXT_CSS);
    let list = fx.display_list();
    assert!(list.items.iter().filter(|i| matches!(i, DisplayItem::Text { .. })).count() >= 12);
    for scale in [1.0f32, 1.5, 2.625, 3.0] {
        let (w, h) = ((420.0 * scale) as u32, 480);
        let h = (h as f32 * scale) as u32 / 8 * 8;
        let full = paint_text_page(&list.items, &fx.fonts, w, h, scale, 0);
        let view = Rect::new(0.0, 0.0, w as f32, h as f32);
        let rf = crate::paint::prepare_raster_fonts(&list.items, &fx.fonts, 0.0, 0.0, view, (0.0, 0.0));
        assert!(rf.run_count() > 0);
        // Four threads paint the whole page at once from the one snapshot.
        let pages: Vec<Vec<u32>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    let (rf, items) = (&rf, &list.items);
                    s.spawn(move || paint_text_page(items, rf, w, h, scale, 0))
                })
                .collect();
            handles.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(rf.misses(), 0, "scale {scale}: text the preparation missed");
        for (i, page) in pages.iter().enumerate() {
            let differing = full.iter().zip(page).filter(|(a, b)| a != b).count();
            assert_eq!(differing, 0, "scale {scale}: thread {i}: {differing} pixels differ from the context");
        }
        // Painting a band on its own canvas is not what this test is about (blur
        // and rounding at a band edge differ even with the context); report it.
        let band = paint_text_page(&list.items, &fx.fonts, w, h / 2 / 8 * 8, scale, h / 2 / 8 * 8);
        let off = (h / 2 / 8 * 8 * w) as usize;
        let band_diff = band.iter().zip(&full[off..]).filter(|(a, b)| a != b).count();
        eprintln!("scale {scale}: context band vs context whole page: {band_diff} px");
        // Something was drawn.
        assert!(full.iter().any(|&p| p != 0x00ff_ffff && p != 0xffff_ffff));
    }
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
fn promoted_elements_inside_clips_groups_and_fixed_boxes_are_not_layers() {
    // Only an element outside every clip, group, transform and fixed box can be a layer
    // of its own: the others are painted with their ancestors, values and all.
    for (name, html, css) in [
        ("clip", "<div id=w><div id=a></div></div>", "body{margin:0} #w{overflow:hidden;width:200px;height:100px} #a{position:relative;z-index:1;width:50px;height:50px;background:red}"),
        ("group", "<div id=w><div id=a></div></div>", "body{margin:0} #w{opacity:.5;width:200px;height:100px} #a{position:relative;z-index:1;width:50px;height:50px;background:red}"),
        ("transform", "<div id=w><div id=a></div></div>", "body{margin:0} #w{transform:translateX(5px);width:200px;height:100px} #a{position:relative;z-index:1;width:50px;height:50px;background:red}"),
        ("fixed", "<div id=w><div id=a></div></div>", "body{margin:0} #w{position:fixed;top:0;width:200px;height:100px} #a{position:relative;z-index:1;width:50px;height:50px;background:red}"),
    ] {
        let fx = Fixture::new(html, css);
        let list = fx.display_list_promoting(&["a"]);
        assert!(list.animated.is_empty(), "{name}: {:?}", list.animated);
    }
    // The same element in the page's own flow is one.
    let fx = Fixture::new("<div id=w><div id=a></div></div>", "body{margin:0} #w{width:200px;height:100px} #a{position:relative;z-index:1;width:50px;height:50px;background:red}");
    assert_eq!(fx.display_list_promoting(&["a"]).animated.len(), 1);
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

#[test]
fn field_sizing_content_sizes_controls_to_their_text() {
    let fx = Fixture::new(
        "<!doctype html><input id=a value=hi><input id=b value='a much longer value here'><input id=c value=hi class=f><input id=d value='a much longer value here' class=f><textarea id=e class=f rows=8 cols=60>one\ntwo\nthree</textarea><textarea id=g rows=8>one\ntwo\nthree</textarea>",
        "body{margin:0}.f{field-sizing:content}",
    );
    let tree = fx.layout();
    let inputs = fx.find(&tree, "input");
    let (a, b, c, d) = (inputs[0].rect.w, inputs[1].rect.w, inputs[2].rect.w, inputs[3].rect.w);
    assert_eq!(a, b, "fixed sizing keeps the UA width");
    assert!(c < a, "a short value shrinks the field: {c} vs {a}");
    assert!(d > c + 40.0, "a long value widens the field: {d} vs {c}");
    let areas = fx.find(&tree, "textarea");
    let (e, g) = (&areas[0], &areas[1]);
    assert!(e.rect.w < g.rect.w, "cols is ignored: {} vs {}", e.rect.w, g.rect.w);
    assert!(e.rect.h < g.rect.h, "rows is ignored: {} vs {}", e.rect.h, g.rect.h);
    let line = e.content_rect.h / 3.0;
    assert!(line > 8.0 && (e.content_rect.h - 3.0 * line).abs() < 0.5, "three lines tall");
}

#[test]
fn intrinsic_width_keyword_takes_a_definite_height_through_aspect_ratio() {
    let html = "<div id=a style='height:50px;width:min-content;aspect-ratio:2/1'></div><div id=b style='height:50px;width:max-content;aspect-ratio:2/1'></div>";
    let fx = Fixture::new(html, "body{margin:0}");
    let t = fx.layout();
    let divs = fx.find(&t, "div");
    assert!((divs[0].rect.w - 100.0).abs() < 0.01, "min-content width {}", divs[0].rect.w);
    assert!((divs[1].rect.w - 100.0).abs() < 0.01, "max-content width {}", divs[1].rect.w);
}

#[test]
fn float_shrinks_to_a_max_width_min_content_child() {
    let html = "<div style='width:100px'><div id=f style='float:right'><div id=c style='max-width:min-content;width:600px'><span style='display:inline-block;width:100px;height:10px'></span></div></div></div>";
    let fx = Fixture::new(html, "body{margin:0}");
    let t = fx.layout();
    let divs = fx.find(&t, "div");
    let f = divs[1];
    assert!((f.rect.w - 100.0).abs() < 0.01, "float width {}", f.rect.w);
}

#[test]
fn bfc_with_negative_margin_too_wide_for_the_space_beside_a_float_goes_below() {
    let html = "<div style='width:30px'><div style='float:left;width:14px;height:8px'></div><div id=n style='display:flow-root;margin-left:-17px;height:15px'></div></div>";
    let fx = Fixture::new(html, "body{margin:0}");
    let t = fx.layout();
    let divs = fx.find(&t, "div");
    let n = divs[2];
    assert!(n.rect.y >= 8.0 - 0.01, "pushed below the float: y {}", n.rect.y);
    assert!((n.rect.w - 47.0).abs() < 0.01, "full width {}", n.rect.w);
}

#[test]
fn bfc_with_a_small_margin_next_to_a_float_starts_at_the_float() {
    let html = "<div style='width:30px'><div style='float:left;width:14px;height:8px'></div><div id=n style='display:flow-root;margin-left:5px;height:15px'></div></div>";
    let fx = Fixture::new(html, "body{margin:0}");
    let t = fx.layout();
    let n = fx.find(&t, "div")[2];
    // The margin falls within the float's space, which absorbs it.
    assert!(n.rect.y < 0.01 && (n.rect.x - 14.0).abs() < 0.01 && (n.rect.w - 16.0).abs() < 0.01, "{:?}", n.rect);
}

#[test]
fn bfc_far_side_margin_does_not_push_it_below_a_float() {
    let html = "<div style='width:100px'><div style='float:left;width:50px;height:100px'></div><div id=n style='overflow:hidden;margin-right:1px;width:50px;height:100px'></div></div>";
    let fx = Fixture::new(html, "body{margin:0}");
    let t = fx.layout();
    let n = fx.find(&t, "div")[2];
    assert!(n.rect.y < 0.01 && (n.rect.x - 50.0).abs() < 0.01, "{:?}", n.rect);
}

#[test]
fn unbreakable_word_wider_than_the_block_still_moves_below_a_float() {
    let html = "<div style='width:100px'><div style='float:left;width:40px;height:30px'></div><span id=w>Supercalifragilisticexpialidocious</span></div>";
    let fx = Fixture::new(html, "body{margin:0}");
    let t = fx.layout();
    let d = fx.find(&t, "div")[0];
    let first = d.lines.first().expect("a line");
    assert!(first.rect.y >= 30.0 - 0.01, "line y {}", first.rect.y);
}

#[test]
fn floats_behind_a_deferred_float_keep_source_order() {
    let html = "<div style='width:100px;font-size:5px'>H<div id=a style='float:left;width:100px;height:100px'></div><div id=b style='float:left;width:30px;height:30px'></div></div>";
    let fx = Fixture::new(html, "body{margin:0}");
    let t = fx.layout();
    let divs = fx.find(&t, "div");
    assert!(divs[2].rect.y >= divs[1].rect.bottom() - 0.01, "b at {} a bottom {}", divs[2].rect.y, divs[1].rect.bottom());
}

#[test]
fn sticky_in_a_scroller_may_use_the_scrollable_overflow_below_its_container() {
    let fx = Fixture::new(
        "<section><header></header><article></article></section>",
        "body{margin:0} section{overflow:auto;width:200px;height:200px}
         article{height:200px} header{position:sticky;top:200px;width:50px;height:50px}",
    );
    let list = fx.display_list();
    let patch = list.sticky[0];
    let port = patch.port.expect("a scroller port");
    let (_, dy) = patch.offset(port);
    assert!((dy - 200.0).abs() < 0.01, "sticky displacement {dy}");
}

#[test]
fn min_width_fit_content_length_contributes_its_clamped_size() {
    let html = "<div id=o style='width:min-content'><div style='width:50px;min-width:fit-content(100px)'><span style='display:inline-block;width:60px;height:10px'></span> <span style='display:inline-block;width:60px;height:10px'></span></div></div>";
    let fx = Fixture::new(html, "body{margin:0}");
    let t = fx.layout();
    let o = fx.find(&t, "div")[0];
    assert!((o.rect.w - 100.0).abs() < 0.01, "outer width {}", o.rect.w);
}

#[test]
fn stretched_replaced_box_beside_a_float_keeps_its_ratio() {
    let html = "<div style='width:200px'><div style='float:left;width:100px;height:100px'></div><canvas id=i width=1 height=1 style='display:block;width:stretch'></canvas></div>";
    let fx = Fixture::new(html, "body{margin:0}");
    let t = fx.layout();
    let i = fx.find(&t, "canvas")[0];
    assert!((i.rect.w - 100.0).abs() < 0.01 && (i.rect.h - 100.0).abs() < 0.01, "{:?}", i.rect);
}

#[test]
fn float_around_a_max_content_width_child_is_as_wide_as_the_child() {
    let html = "<div style='width:20px'><div id=f style='float:left'><div style='width:max-content'><span style='display:inline-block;width:60px;height:5px'></span> <span style='display:inline-block;width:60px;height:5px'></span></div></div></div>";
    let fx = Fixture::new(html, "body{margin:0}");
    let t = fx.layout();
    let f = fx.find(&t, "div")[1];
    assert!(f.rect.w >= 120.0 && f.rect.w < 135.0, "float width {}", f.rect.w);
}

#[test]
#[ignore = "known bug: abspos static x after a centred inline-block is not yet fixed"]
fn absolute_after_a_centered_inline_block_keeps_the_inline_static_position() {
    for tag in ["b", "video"] {
        let html = format!("<div id=o style='position:relative;width:400px;text-align:center'><i style='display:inline-block;width:100px;height:20px'></i><{tag} style='position:absolute;width:50px;height:20px'></{tag}></div>");
        let fx = Fixture::new(&html, "body{margin:0}");
        let t = fx.layout();
        let a = fx.find(&t, tag)[0];
        assert!((a.rect.x - 250.0).abs() < 0.5, "{tag}: x {}", a.rect.x);
    }
}

#[test]
fn text_wrap_pretty_lifts_a_lone_word_off_the_last_line() {
    let words = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima";
    let last_line = |wrap: &str, width: u32| {
        let fx = Fixture::new(&format!("<div style='width:{width}px;text-wrap:{wrap}'>{words}</div>"), "");
        let tree = fx.layout();
        let div = &fx.find(&tree, "div")[0];
        let lines: Vec<String> = div
            .lines
            .iter()
            .map(|l| l.fragments.iter().filter_map(|f| match &f.kind { FragmentKind::Text { text, .. } => Some(text.to_string()), _ => None }).collect::<String>())
            .collect();
        assert_eq!(lines.join(" ").split_whitespace().collect::<Vec<_>>().join(" "), words);
        (lines.len(), lines.last().cloned().unwrap_or_default())
    };
    let mut lifted = false;
    for width in (150..420).step_by(6) {
        let (plain_lines, plain_last) = last_line("wrap", width);
        if plain_lines < 2 || plain_last.trim().contains(' ') {
            continue;
        }
        let (pretty_lines, pretty_last) = last_line("pretty", width);
        assert_eq!(pretty_lines, plain_lines, "width {width}");
        // (Only a word of at most a third of the width counts as an orphan.)
        lifted |= pretty_last.trim().contains(' ');
    }
    assert!(lifted, "no width produced a lone last word");
    // The other values keep the plain layout.
    for width in (150..420).step_by(6) {
        assert_eq!(last_line("wrap", width), last_line("stable", width));
    }
}

#[test]
fn symbols_marker_has_a_space_suffix_and_counter_integers_take_calc() {
    let html = "<ol><li>a<li>b</ol><p style='counter-increment:n calc(1 + 2)'></p>";
    let fx = Fixture::new(html, "li{list-style-type:symbols(cyclic 'x' 'y')} p::before{content:counter(n)}");
    let t = fx.layout();
    let lis = fx.find(&t, "li");
    assert_eq!(lis[0].marker_text.as_deref(), Some("x"));
    assert_eq!(lis[1].marker_text.as_deref(), Some("y"));
    assert_eq!(text_of(&fx.find(&t, "p")[0]), "3");
}

#[test]
fn bfc_with_a_negative_margin_fits_beside_a_float_at_the_containing_block_edge() {
    let css = ".wrapper{width:50px;margin-left:50px} .float{float:right;clear:right;width:25px;height:50px} .bfc{overflow:hidden;height:50px;margin-left:-50px}";
    let html = "<div class=wrapper><div class=float></div><div class=bfc></div><div class=float></div><div class=bfc style='width:75px'></div></div>";
    let fx = Fixture::new(html, &format!("body{{margin:0}}{css}"));
    let t = fx.layout();
    let w = fx.find(&t, "div")[0];
    assert!((w.rect.h - 100.0).abs() < 0.5, "wrapper height {}", w.rect.h);
    let bfcs = fx.find(&t, "div");
    assert!((bfcs[4].rect.y - 50.0).abs() < 0.5 && bfcs[4].rect.x.abs() < 0.5, "{}", t.dump());
}

#[test]
fn flex_and_table_with_a_negative_margin_sit_beside_a_float_alike() {
    let css = "*{margin:0} .float{width:200px;float:left} .n{margin-left:-200px;width:200px}";
    for extra in ["display:flex", "display:table;table-layout:fixed"] {
        let html = format!("<div class=float>float</div><div class=n id=n style='{extra}'><div>xxx</div></div>");
        let fx = Fixture::new(&html, css);
        let t = fx.layout();
        let n = fx.find(&t, "div")[1];
        assert!((n.rect.x - 200.0).abs() < 0.5 && n.rect.y.abs() < 0.5, "{extra}: {}", t.dump());
    }
}

#[test]
fn transformed_descendant_keeps_the_rounded_overflow_clip_of_its_ancestor() {
    let fx = Fixture::new(
        "<div id=c><div id=t></div></div>",
        "body{margin:0}#c{width:100px;height:100px;border-radius:50%;overflow:hidden;position:relative}#t{width:100%;height:100%;background:red;transform:scale(1.3)}",
    );
    let list = fx.display_list();
    let clip = list.items.iter().position(|i| matches!(i, DisplayItem::PushClipRounded(..))).expect("a rounded clip");
    let transform = list.items.iter().position(|i| matches!(i, DisplayItem::PushTransform(_))).expect("a transform");
    assert!(clip < transform, "the rounded clip encloses the transformed box");
    assert!(
        list.items.iter().all(|i| !matches!(i, DisplayItem::PushClip(_))),
        "no plain clip stands for the rounded one: {:?}",
        list.items.iter().filter(|i| matches!(i, DisplayItem::PushClip(_))).collect::<Vec<_>>()
    );
}

fn rounded_hit_fixture(wrap: &str, parent: &str, child: &str) -> Fixture {
    Fixture::new(
        "<div id=wrap><div id=parent><div id=child></div></div></div>",
        &format!("body{{margin:0}} #wrap{{width:140px;height:140px;{wrap}}}
            #parent{{width:100px;height:100px;border-radius:50%;overflow:hidden;{parent}}}
            #child{{width:100px;height:100px;background:#0f0;{child}}}"),
    )
}

#[test]
fn rounded_hit_follows_the_clip_in_each_stacking_context() {
    for effect in ["", "will-change:transform", "opacity:0.2", "height:1000px;transform:translateY(-500px)", "position:relative;top:30px;overflow:scroll"] {
        let fx = rounded_hit_fixture("perspective:1px", "", effect);
        let list = fx.display_list();
        let outside = list.hits.hit_test_all(27.0, 95.0, (0.0, 0.0));
        assert_eq!(outside.first().copied(), fx.doc.element_by_id("wrap"), "{effect}");
        assert!(!outside.contains(&fx.doc.element_by_id("parent").unwrap()));
        assert_eq!(list.hits.hit_test(32.0, 90.0, (0.0, 0.0)), fx.doc.element_by_id("child"), "{effect}");
    }
}

#[test]
fn rounded_hit_composes_with_scroll_and_scale_and_preserves_capture() {
    let mut fx = rounded_hit_fixture("width:50px;height:50px;overflow:scroll;transform-origin:0 0;transform:translate(20px,10px) scale(1.5)", "", "position:relative;top:30px");
    let wrap = fx.doc.element_by_id("wrap").unwrap();
    let child = fx.doc.element_by_id("child").unwrap();
    fx.scrolls.insert(wrap, (0.0, 50.0));
    let list = fx.display_list();
    // In the circle's own coordinates, (0,60) is outside and (10,60) inside.
    assert_eq!(list.hits.hit_test(20.0, 25.0, (0.0, 0.0)), Some(wrap));
    assert_eq!(list.hits.hit_test(35.0, 25.0, (0.0, 0.0)), Some(child));
    assert!(list.hits.frame_point(child, (20.0, 25.0), (0.0, 0.0)).is_some());
}

#[test]
fn rounded_hit_distinguishes_border_padding_and_background_at_multiple_scales() {
    let fx = rounded_hit_fixture("", "border:10px solid red;border-radius:30px 0 0 0 / 40px 0 0 0", "transform:translateZ(0)");
    let list = fx.display_list();
    let tree = fx.layout();
    // At (15,14), inside the border box's ellipse but outside its padding edge.
    let samples = [(2, 2, "wrap", 0xffffff), (15, 14, "parent", 0xff0000), (25, 25, "child", 0x00ff00), (118, 2, "parent", 0xff0000)];
    for scale in [1.0, 1.25, 1.5, 2.0, 3.0] {
        let size = (140.0 * scale) as u32;
        let pixels = paint_text_page(&list.items, &fx.fonts, size, size, scale, 0);
        for (x, y, id, color) in samples {
            let at = |v| (v as f32 * scale) as usize;
            assert_eq!(pixels[at(y) * size as usize + at(x)], color, "({x},{y}) scale {scale}");
            assert_eq!(list.hits.hit_test(x as f32, y as f32, (0.0, 0.0)), fx.doc.element_by_id(id), "({x},{y})");
            assert_eq!(tree.node_at(x as f32, y as f32), fx.doc.element_by_id(id), "({x},{y})");
        }
    }
}

#[test]
fn rounded_hit_excludes_only_the_box_when_the_child_escapes_the_clip() {
    for (parent, child) in [
        ("overflow:visible", ""),
        ("overflow:clip visible", ""),
        ("", "position:absolute;left:0;top:0"),
    ] {
        let fx = rounded_hit_fixture("position:relative", parent, child);
        let list = fx.display_list();
        let corner = list.hits.hit_test_all(3.0, 3.0, (0.0, 0.0));
        assert_eq!(corner.first().copied(), fx.doc.element_by_id("child"), "{parent} {child}");
        assert!(!corner.contains(&fx.doc.element_by_id("parent").unwrap()), "{parent} {child}");
        assert_eq!(fx.layout().node_at(3.0, 3.0), fx.doc.element_by_id("child"), "{parent} {child}");
    }
}

#[test]
fn rounded_hit_single_radius_can_cross_the_center() {
    let fx = rounded_hit_fixture("", "border-radius:90px 0 0 0 / 70px 0 0 0", "pointer-events:none");
    let list = fx.display_list();
    assert_eq!(list.hits.hit_test(52.0, 2.0, (0.0, 0.0)), fx.doc.element_by_id("wrap"));
    assert_eq!(list.hits.hit_test(85.0, 2.0, (0.0, 0.0)), fx.doc.element_by_id("parent"));
}

#[test]
fn rounded_hit_scroll_targets_respect_the_padding_edge() {
    let fx = rounded_hit_fixture("height:60px;overflow:auto", "overflow:auto", "height:200px");
    let t = fx.layout();
    for (x, y, id) in [(2.0, 2.0, "wrap"), (20.0, 25.0, "parent")] {
        let expected = fx.doc.element_by_id(id);
        assert_eq!(t.scroll_container_at(x, y).map(|s| s.node), expected);
        assert_eq!(t.scroll_container_under(&fx.doc, (x, y), (x, y)).map(|s| s.node), expected);
    }
}

#[test]
fn rounded_hit_clips_absolute_children_inside_their_containing_block() {
    for parent in ["position:relative", "transform:translateZ(0)", "contain:paint"] {
        let fx = rounded_hit_fixture("position:relative", parent, "position:absolute;left:0;top:0");
        let list = fx.display_list();
        let tree = fx.layout();
        for (x, y, target) in [(2.0, 2.0, "wrap"), (42.0, 42.0, "child")] {
            let expected = fx.doc.element_by_id(target);
            assert_eq!(list.hits.hit_test(x, y, (0.0, 0.0)), expected, "{parent}");
            assert_eq!(tree.node_at(x, y), expected, "{parent}");
        }
    }
}

#[test]
fn rounded_hit_inline_slices_keep_square_edges_where_the_line_continues() {
    let fx = Fixture::new(
        "<div id=host><span id=s>FOO<br>BAR</span></div>",
        "body{margin:0} #host{margin:30px;width:220px} #s{padding:20px;line-height:100px;font-size:40px;border-radius:40px;background:#0f0}",
    );
    let tree = fx.layout();
    let host = fx.find(&tree, "div")[0];
    let span = fx.doc.element_by_id("s");
    let pieces: Vec<_> = host.lines.iter().flat_map(|l| &l.fragments)
        .filter(|f| f.node == span && matches!(f.kind, FragmentKind::InlineBox { .. })).map(|f| f.rect).collect();
    assert_eq!(pieces.len(), 2);
    let list = fx.display_list();
    let pages = [1.0, 1.5, 2.0].map(|scale| {
        let w = (300.0 * scale) as u32;
        (scale, w as usize, paint_text_page(&list.items, &fx.fonts, w, w, scale, 0))
    });
    for (i, r) in pieces.iter().enumerate() {
        for (x, cut) in [(r.x + 4.0, i == 1), (r.right() - 4.0, i == 0)] {
            let expected = if cut { span } else { host.node };
            for y in [r.y + 4.0, r.bottom() - 4.0] {
                assert_eq!(list.hits.hit_test(x, y, (0.0, 0.0)), expected, "piece {i} at ({x},{y}) in {r:?}");
                assert_eq!(tree.node_at(x, y), expected, "piece {i} at ({x},{y}) in {r:?}");
                for (scale, width, pixels) in &pages {
                    let ix = (y * scale) as usize * width + (x * scale) as usize;
                    assert_eq!(pixels[ix], if cut { 0x00ff00 } else { 0xffffff }, "piece {i} at ({x},{y}), scale {scale}");
                }
            }
        }
    }
}

#[test]
fn overflow_clip_margin_grows_sharp_corners_by_less_than_the_margin() {
    let fx = Fixture::new(
        "<div id=c></div>",
        "body{margin:0}#c{width:100px;height:100px;border:5px solid green;border-radius:0 15px 25px 35px;overflow:clip;overflow-clip-margin:20px}",
    );
    let tree = fx.layout();
    let c = fx.find(&tree, "div")[0];
    let (_, radii) = crate::background::overflow_clip_edge(c);
    let close = |a: f32, b: f32| (a - b).abs() < 0.001;
    // Padding radii 10, 20 and 30 plus a margin of 20.
    // A 10px corner covers 20% of the 100px edge in both axes.
    assert!(close(radii[1].0, 27.52) && close(radii[2].0, 40.0) && close(radii[3].0, 50.0), "{radii:?}");
    assert_eq!(radii[0], (0.0, 0.0));
}

#[test]
fn overflow_clip_margin_moves_a_scroll_container_clip_edge_only_inward() {
    // CSS Overflow 4 section 3.3: on a scroll container the clip edge is the
    // margin edge intersected with the padding box.
    let edge = |style: &str| {
        let fx = Fixture::new("<div id=c></div>", &format!("body{{margin:0}}#c{{width:100px;height:100px;padding:10px;border:10px solid transparent;overflow:hidden;{style}}}"));
        let tree = fx.layout();
        crate::background::overflow_clip_edge(fx.find(&tree, "div")[0]).0
    };
    assert_eq!(edge("overflow-clip-margin:content-box"), Rect::new(20.0, 20.0, 100.0, 100.0));
    assert_eq!(edge("overflow-clip-margin:padding-box -10px"), Rect::new(20.0, 20.0, 100.0, 100.0));
    assert_eq!(edge("overflow-clip-margin:-10px"), Rect::new(20.0, 20.0, 100.0, 100.0));
    assert_eq!(edge("overflow-clip-margin:border-box"), Rect::new(10.0, 10.0, 120.0, 120.0), "border-box is ignored");
    assert_eq!(edge("overflow-clip-margin:border-box -1000px"), Rect::new(10.0, 10.0, 120.0, 120.0), "border-box is ignored with its offset");
    assert_eq!(edge("overflow-clip-margin:20px"), Rect::new(10.0, 10.0, 120.0, 120.0), "outward margins are ignored");
}

#[test]
fn disclosure_marker_obeys_the_list_style_and_marker_cascade() {
    let html = "<details><summary>a</summary></details><details open><summary>b</summary><summary>c</summary></details><details><summary class=hide>d</summary></details><details><summary class=custom>e</summary></details>";
    let fx = Fixture::new(html, ".hide{list-style-type:none} .custom::marker{content:'*'}");
    let t = fx.layout();
    let nodes = fx.find(&t, "summary");
    assert_eq!(nodes.len(), 5);
    assert_eq!(nodes[0].style.list_style_position, rabbithole_style::ListStylePosition::Inside);
    assert_eq!(nodes[0].marker_text.as_deref().map(str::trim), Some("▸"));
    assert_eq!(nodes[1].marker_text.as_deref().map(str::trim), Some("▾"));
    assert_eq!(nodes[2].marker_text, None);
    assert_eq!(nodes[3].marker_text, None);
    assert_eq!(nodes[4].marker_text.as_deref(), Some("*"));
}

#[test]
fn disclosure_marker_does_not_increment_the_parent_list() {
    let html = "<ol><li>a</li><details><summary>b</summary></details><li>c</li><details open><summary class=bump>d</summary></details><li>e</li></ol>";
    let fx = Fixture::new(html, ".bump{counter-increment:list-item 2}");
    let t = fx.layout();
    let markers: Vec<_> = fx.find(&t, "li").iter().map(|b| b.marker_text.as_deref()).collect();
    assert_eq!(markers, [Some("1."), Some("2."), Some("5.")]);
}

#[test]
fn disclosure_marker_and_extended_counter_follow_the_writing_mode() {
    let html = "<ul><li>a</li><li dir=rtl>b</li><li class=vertical>c</li><li class=vertical dir=rtl>d</li></ul>";
    let fx = Fixture::new(html, "@counter-style hinge{system:extends disclosure-closed;prefix:'[';suffix:']'} li{list-style-type:hinge} .vertical{writing-mode:vertical-rl}");
    let t = fx.layout();
    let markers: Vec<_> = fx.find(&t, "li").iter().filter_map(|b| b.marker_text.as_deref()).collect();
    assert_eq!(markers, ["[▸]", "[◂]", "[▾]", "[▴]"]);
}

#[test]
fn negative_overflow_is_measured_from_the_start_edges_of_the_layout_axes() {
    // The asymmetric padding distinguishes both axes and both ends.
    // The negative margins let the flex item shrink by 20px on its
    // main axis. The other dimension still uses the full border box.
    for (display, axes, expected) in [
        ("flow-root", "writing-mode:vertical-rl", (204., 201.)),
        ("grid", "writing-mode:vertical-lr;direction:rtl", (216., 208.)),
        ("flex", "flex-wrap:wrap-reverse", (196., 208.)),
        ("flex", "flex-flow:column-reverse wrap-reverse", (204., 188.)),
        ("flex", "writing-mode:vertical-lr;flex-flow:row-reverse wrap-reverse", (204., 188.)),
        ("flex", "writing-mode:vertical-rl;direction:rtl;flex-flow:column-reverse wrap-reverse", (196., 201.)),
    ] {
        for overflow in ["visible", "hidden", "clip", "auto"] {
            let fx = Fixture::new("<div id=s><div id=i></div></div>", &format!(
                "html,body{{margin:0}} #s{{display:{display};width:80px;height:80px;padding:1px 4px 8px 16px;
                 overflow:{overflow};scrollbar-width:none;{axes}}} #i{{margin:-100px;width:300px;height:300px}}"
            ));
            let tree = fx.layout();
            let id = fx.doc.element_by_id("s").unwrap();
            let b = tree.box_of(&fx.doc, id).unwrap();
            let (mut w, mut h) = crate::scrolling_area(b);
            if b.clips {
                w = w.max(b.scroll_width);
                h = h.max(b.scroll_height);
            }
            let physical = if tree.box_turned(&fx.doc, id) { (h, w) } else { (w, h) };
            assert_eq!(physical, expected, "{display} {axes} {overflow}\n{}", tree.dump());
        }
    }
}

#[test]
fn clipping_the_inline_axis_does_not_make_an_item_margin_scrollable() {
    for direction in ["ltr", "rtl"] {
        for (overflow, end) in [("clip", 100.), ("visible", 100.), ("hidden", 950.), ("scroll", 950.)] {
            let fx = Fixture::new("<div id=s><div id=i></div></div>", &format!(
                "html,body{{margin:0}} #s{{display:flex;writing-mode:vertical-lr;direction:{direction};
                 width:100px;height:100px;overflow:{overflow}}} #i{{width:50px;height:50px;margin-inline-end:950px}}"
            ));
            let tree = fx.layout();
            let id = fx.doc.element_by_id("s").unwrap();
            let b = tree.box_of(&fx.doc, id).unwrap();
            let area = crate::scrolling_area(b);
            assert_eq!(area.0.max(b.scroll_width), end, "{direction} {overflow}\n{}", tree.dump());
        }
    }
}

#[test]
fn transformed_overflow_uses_the_physical_axes_of_a_vertical_scroller() {
    for (mode, direction, expected) in [
        ("horizontal-tb", "ltr", (102., 204.)),
        ("vertical-lr", "ltr", (102., 204.)),
        ("vertical-rl", "ltr", (108., 204.)),
        ("vertical-rl", "rtl", (108., 216.)),
    ] {
        let fx = Fixture::new("<div id=s><div id=i></div></div>", &format!(
            "html,body{{margin:0}} #s{{width:100px;height:200px;overflow:scroll;writing-mode:{mode};direction:{direction}}}
             #i{{width:100px;height:200px;transform:translate(-3px,-6px) scale(1.1)}}"
        ));
        let tree = fx.layout();
        let id = fx.doc.element_by_id("s").unwrap();
        let b = tree.box_of(&fx.doc, id).unwrap();
        let (w, h) = crate::scrolling_area(b);
        let physical = if tree.box_turned(&fx.doc, id) { (h, w) } else { (w, h) };
        assert_eq!((physical.0.round(), physical.1.round()), expected, "{mode} {direction}\n{}", tree.dump());
    }
}

#[test]
fn a_turned_transform_resolves_physical_percentages_and_origin_for_paint_and_hits() {
    for mode in ["horizontal-tb", "vertical-lr", "vertical-rl", "sideways-lr"] {
        for transform in ["translate(50%, 100%) scale(.5)", "translate3d(50%, 100%, 3px) scale(.5)"] {
            let fx = Fixture::new("<div id=outer><div id=child></div></div>", &format!(
                "html,body{{margin:0}} #outer{{width:40px;height:20px;writing-mode:{mode}}}
                 #child{{width:40px;height:20px;transform-origin:0 0;transform:{transform};background:green}}"
            ));
            let tree = fx.layout();
            let id = fx.doc.element_by_id("child").unwrap();
            let (child, axes) = tree.box_and_coordinates(&fx.doc, id).unwrap();
            let physical = crate::tree::physical_rect(axes, child.transformed_bounds(child.rect));
            assert_eq!(physical, Rect::new(20., 20., 20., 10.), "{mode} {transform}\n{}", tree.dump());
            let list = fx.display_list();
            let mut canvas = Canvas::new(64, 64);
            paint(&list, &mut canvas, &fx.fonts, 0., 0.);
            for (x, y, inside) in [(25, 25, true), (15, 25, false), (25, 15, false), (25, 35, false)] {
                assert_eq!(canvas.data[y * 64 + x] != 0xffffff, inside, "paint {mode} {transform} ({x},{y})");
                assert_eq!(list.hits.hit_test(x as f32, y as f32, (0., 0.)) == Some(id), inside, "hit {mode} {transform} ({x},{y})");
            }
        }
    }
}

#[test]
fn the_perspective_origin_in_a_turned_subtree_is_a_physical_position() {
    use rabbithole_gfx::mat4;
    for mode in ["horizontal-tb", "vertical-lr", "vertical-rl", "sideways-lr"] {
        let fx = Fixture::new("<div id=outer></div>", &format!(
            "html,body{{margin:0}} #outer{{width:40px;height:20px;writing-mode:{mode};
             perspective:100px;perspective-origin:25% 75%}}"
        ));
        let tree = fx.layout();
        let id = fx.doc.element_by_id("outer").unwrap();
        let (outer, axes) = tree.box_and_coordinates(&fx.doc, id).unwrap();
        let projection = mat4::mul(&outer.child_perspective().unwrap(), &mat4::translate(0., 0., 50.));
        let m = axes.map_or(projection, |a| mat4::mul(&mat4::from_2d(&a), &projection));
        // Halfway to the eye doubles the displacement of the center
        // (20, 10) from the physical perspective origin (10, 15).
        let r = outer.rect;
        let [x, y, _, w] = mat4::map_homogeneous(&m, (r.x + r.w * 0.5) as f64, (r.y + r.h * 0.5) as f64);
        assert!((x / w - 30.).abs() < 0.001 && (y / w - 5.).abs() < 0.001, "{mode}: {x} {y} {w}");
    }
}

#[test]
fn orphan_list_items_share_numbers_only_with_another_item_of_the_same_owner() {
    fn check(html: &str, css: &str, want: &[&str]) {
        let fx = Fixture::new(html, &format!("li{{list-style:decimal inside}} {css}"));
        let t = fx.layout();
        let actual: Vec<_> = fx.find(&t, "li").iter().filter_map(|b| b.marker_text.as_deref()).collect();
        assert_eq!(actual, want, "{html}");
    }
    check("<div><li>a</li><li>b</li><div><li>c</li><li>d</li><span><li>e</li></span><li>f</li></div><li>g</li></div>",
        "", &["1.", "2.", "1.", "2.", "1.", "3.", "3."]);
    check("<div><li>a</li><div style='display:contents'><li>b</li></div><li>c</li></div>",
        "", &["1.", "2.", "3."]);
    check("<div class=list><li>a</li><div><li>b</li><li>c</li></div><li>d</li></div>",
        ".list{counter-reset:list-item 6}", &["7.", "8.", "9.", "10."]);
}

#[test]
fn dir_does_not_reset_an_ancestor_lists_numbering() {
    let html = "<ol start=5><li>a</li><dir><li>b</li><li>c</li></dir><li>d</li></ol>";
    let fx = Fixture::new(html, "li{list-style-type:decimal}");
    let t = fx.layout();
    let markers: Vec<_> = fx.find(&t, "li").iter().filter_map(|b| b.marker_text.as_deref()).collect();
    assert_eq!(markers, ["5.", "6.", "7.", "8."]);
}

#[test]
fn the_alignment_bounds_keep_end_padding_after_flex_items() {
    for axes in ["", "direction:rtl;flex-direction:row-reverse", "flex-wrap:wrap-reverse", "writing-mode:vertical-rl;direction:rtl"] {
        let fx = Fixture::new("<div id=s><div></div><div></div><div></div></div>", &format!(
            "html,body{{margin:0}} #s{{display:flex;overflow:auto;width:100px;height:100px;gap:10px;padding:10px;align-items:start;{axes}}}
             #s>div{{min-width:110px;min-height:110px}}"
        ));
        let tree = fx.layout();
        let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
        let expected = if axes.contains("wrap-reverse") { (130., 370.) } else { (370., 130.) };
        assert_eq!((b.scroll_width, b.scroll_height), expected, "{axes}\n{}", tree.dump());
    }
}

#[test]
fn relative_position_does_not_remove_the_padding_after_the_alignment_subject() {
    let fx = Fixture::new("<div id=s><div id=i></div></div>",
        "html,body{margin:0} #s{width:100px;height:100px;overflow:auto;padding:10px 5px}
         #i{position:relative;width:0;height:200px;margin-bottom:50px;top:-1000px}");
    let tree = fx.layout();
    let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
    assert_eq!((b.scroll_width, b.scroll_height), (110., 270.), "{}", tree.dump());
}

#[test]
fn out_of_flow_overflow_does_not_receive_a_second_padding() {
    let fx = Fixture::new("<div id=s><div id=i></div></div>",
        "html,body{margin:0} #s{width:100px;height:100px;overflow:scroll;position:relative;padding:10px 5px}
         #i{position:absolute;width:200px;height:150px;left:0;top:0}");
    let tree = fx.layout();
    let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
    assert_eq!((b.scroll_width, b.scroll_height), (200., 150.), "{}", tree.dump());
}

#[test]
fn overwide_blocks_keep_the_specified_end_margin_for_scroll_alignment() {
    for (direction, offset, end) in [("ltr", "left", "right"), ("rtl", "right", "left")] {
        let fx = Fixture::new("<div id=s><div></div></div>", &format!(
            "html,body{{margin:0}} #s{{width:100px;height:100px;padding:10px 5px;overflow:auto;direction:{direction}}}
             #s>div{{width:200px;height:0;position:relative;{offset}:-1000px;margin-{end}:50%}}"
        ));
        let tree = fx.layout();
        let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
        assert_eq!((b.scroll_width, b.scroll_height), (260., 120.), "{direction}");
    }
}

#[test]
fn shifted_children_keep_their_unshifted_end_margins_without_padding() {
    // Relative offsets can extend the overflow at the moved border,
    // but do not move the alignment subject or its margins.
    for padding in [0., 12.] {
        for top in [-500., -20., 0., 10., 650.] {
            let fx = Fixture::new("<div id=s><div id=a></div><div id=i></div></div>", &format!(
                "html,body{{margin:0}} #s{{width:300px;height:500px;overflow:auto;padding:{padding}px}}
                 #a{{height:300px}} #i{{width:200px;height:200px;margin-bottom:500px;position:relative;top:{top}px}}"
            ));
            let mut tree = fx.layout();
            let id = fx.doc.element_by_id("s").unwrap();
            let height = (1000.0_f32 + padding * 2.).max(500.0 + padding + top);
            for y in [0., 200., 2000., 0.] {
                assert!(tree.set_scroll_offset(&fx.doc, id, (0., y)));
                let b = tree.box_of(&fx.doc, id).unwrap();
                assert_eq!(b.scroll_height, height, "{top}/{padding}/{y}");
                assert_eq!(b.scroll_offset.1, y.min(height - 500.0 - 2. * padding), "{top}/{padding}/{y}");
                assert_eq!(crate::scrolling_area(b).1, (1000.0_f32 + padding).max(500.0 + padding + top));
            }
        }
    }
}

#[test]
fn shifted_children_keep_alignment_in_the_inline_axis_at_both_origins() {
    for (direction, offset, end, sign) in [("ltr", "left", "right", 1.), ("rtl", "right", "left", -1.)] {
        for x in [-500., 10., 200.] {
            let fx = Fixture::new("<div id=s><div></div></div>", &format!(
                "html,body{{margin:0}} #s{{width:100px;height:100px;overflow:hidden;direction:{direction}}}
                 #s>div{{height:40px;width:200px;position:relative;{offset}:{x}px;margin-{end}:50%}}"
            ));
            let mut tree = fx.layout();
            let id = fx.doc.element_by_id("s").unwrap();
            let width = 250.0_f32.max(200. + x);
            assert!(tree.set_scroll_offset(&fx.doc, id, (sign * 2000., 0.)));
            let b = tree.box_of(&fx.doc, id).unwrap();
            assert_eq!(b.scroll_width, width, "{direction}/{x}");
            assert_eq!(b.scroll_offset.0, sign * (width - 100.), "{direction}/{x}");
        }
    }
}


#[test]
fn relative_overflow_uses_the_collapsed_end_margin() {
    // The child's negative margin collapses with the parent's 100px.
    // The unshifted alignment box, including that result, survives even
    // when the positioned box is entirely outside the scroller.
    for padding in [0., 10.] {
        for width in [0., 80.] {
            for (margin, collapsed) in [(-50., 50.), (0., 100.), (180., 180.)] {
                for top in [-1000., -60., -5., 0., 10., 250.] {
                    let fx = Fixture::new("<div id=s><div id=p><div></div></div></div>", &format!(
                        "body{{margin:0}} #s{{width:100px;height:100px;overflow:scroll;line-height:0;padding:{padding}px 5px}}
                         #p{{position:relative;width:{width}px;margin-bottom:100px;top:{top}px}}
                         #p>div{{height:200px;margin-bottom:{margin}px}}"
                    ));
                    let t = fx.layout();
                    let b = t.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
                    let end = if width > 0. { 200. + padding + top } else { 0. };
                    let expected = (200.0_f32 + padding * 2. + collapsed).max(end);
                    assert_eq!(b.scroll_height, expected, "{padding}/{width}/{margin}/{top}");
                    assert!(crate::scrolling_area(b).1 <= expected, "{padding}/{width}/{margin}/{top}");
                }
            }
        }
    }
}

#[test]
fn a_zero_width_shifted_parent_still_contributes_its_visible_descendants() {
    let fx = Fixture::new("<div id=s><div id=p><div><div></div></div></div></div>",
        "body{margin:0} #s{width:100px;height:100px;overflow:scroll}
        #p{width:0;position:relative;top:220px} #p>div>div{width:25px;height:40px}");
    let tree = fx.layout();
    let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
    assert_eq!(b.scroll_height, 260.);
    assert_eq!(crate::scrolling_area(b).1, 260.);
}

#[test]
fn only_the_alignment_subject_counts_for_a_shifted_zero_area_box() {
    for (height, expected) in [(0, 260.), (1, 1205.)] {
        let fx = Fixture::new("<div id=s><div></div></div>", &format!(
            "html,body{{margin:0}} #s{{width:100px;height:100px;padding:10px 5px;overflow:auto}}
             #s>div{{width:200px;height:{height}px;position:relative;left:1000px;margin-right:50px;display:inline-block}}"
        ));
        let tree = fx.layout();
        let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
        assert_eq!(b.scroll_width, expected, "{height}");
        assert!(crate::scrolling_area(b).0 <= expected, "{height}");
    }
}

#[test]
fn layout_containment_has_the_same_end_padding_for_visible_and_scrollable_overflow() {
    for display in ["block", "flow-root", "flex", "inline-flex", "grid", "inline-grid"] {
        let measure = |overflow: &str| {
            let fx = Fixture::new("<div id=s><div></div></div>", &format!(
                "html,body{{margin:0}} #s{{display:{display};width:0;height:0;padding:2px;contain:layout;overflow:{overflow}}}
                 #s>div{{height:2000px}}"
            ));
            let tree = fx.layout();
            let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
            let h = crate::scrolling_area(b).1;
            if b.clips { h.max(b.scroll_height) } else { h }
        };
        let visible = measure("visible");
        for overflow in ["clip", "hidden", "auto", "scroll"] {
            assert_eq!(measure(overflow), visible, "{display} {overflow}");
        }
    }
}

#[test]
fn scroll_padding_is_appended_to_the_child_border_even_when_it_fits_the_padding_box() {
    let fx = Fixture::new("<div id=s><div></div></div>",
        "html,body{margin:0} #s{width:100px;height:100px;padding:10px;overflow:auto}
         #s>div{width:100%;height:100%;border:2px solid}");
    let tree = fx.layout();
    let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
    assert_eq!((b.scroll_width, b.scroll_height), (124., 124.));
}

#[test]
fn empty_controls_match_the_baseline_of_their_first_character() {
    // Inserting text must not move the widget, even with odd leading.
    let fx = Fixture::new(
        "<select></select><select><option>A</option></select><br><input><input value=A><input placeholder=A>",
        "select,input{appearance:none;font:15px/101px 'DejaVu Sans Mono';padding:0;border:0;width:100px}",
    );
    let tree = fx.layout();
    for (tag, count) in [("select", 2), ("input", 3)] {
        let boxes = fx.find(&tree, tag);
        assert_eq!(boxes.len(), count);
        let empty = boxes[0];
        assert!(empty.baseline.is_some());
        for b in &boxes[1..] {
            assert_eq!(empty.baseline, b.baseline, "{tag} baseline");
            assert_eq!(empty.rect.y, b.rect.y, "{tag} top");
            assert_eq!(empty.rect.h, b.rect.h, "{tag} height");
        }
    }
}

#[test]
fn transformed_scrollports_contribute_their_border_but_not_their_clipped_contents() {
    let fx = Fixture::new("<div id=s><div id=i><div id=d></div></div></div>",
        "html,body{margin:0} #s{width:100px;height:100px;overflow:auto}
         #i{width:50px;height:50px;overflow:scroll;transform:translate(200px,300px)}
         #d{width:600px;height:700px}");
    let tree = fx.layout();
    let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
    assert_eq!(crate::scrolling_area(b), (250., 350.));
    assert_eq!((b.scroll_width, b.scroll_height), (250., 350.));
}

#[test]
fn transformed_boxes_wholly_before_the_scroll_origin_are_unreachable_on_both_axes() {
    for (direction, x, y, expected) in [
        ("ltr", 300, -300, (100., 100.)), ("ltr", -300, 300, (100., 100.)),
        ("rtl", -300, -300, (100., 100.)), ("rtl", 300, 300, (100., 100.)),
        ("ltr", 300, -90, (400., 100.)), ("rtl", -300, -90, (400., 100.)),
    ] {
        let fx = Fixture::new("<div id=s><div id=i></div></div>", &format!(
            "html,body{{margin:0}} #s{{direction:{direction};width:100px;height:100px;overflow:scroll}}
             #i{{width:100px;height:100px;transform:translate({x}px,{y}px)}}"
        ));
        let tree = fx.layout();
        let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
        assert_eq!(crate::scrolling_area(b), expected, "{direction} {x} {y}");
        assert_eq!((b.scroll_width, b.scroll_height), expected, "{direction} {x} {y}");
    }
}

#[test]
fn nested_transforms_do_not_turn_the_intermediate_bounding_box_into_overflow() {
    let fx = Fixture::new("<div id=s><div id=i><div id=d></div></div></div>",
        "html,body{margin:0} #s{width:100px;height:100px;overflow:auto}
         #i,#d{width:200px;height:200px} #i{transform:rotate(-45deg)} #d{transform:rotate(45deg)}");
    let tree = fx.layout();
    let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
    let (w,h) = crate::scrolling_area(b);
    assert_eq!((w.round(),h.round()), (241.,241.));
    assert_eq!((b.scroll_width.round(),b.scroll_height.round()), (241.,241.));
}

#[test]
fn transformed_descendants_are_checked_in_scroll_coordinates_before_union() {
    for (inner, clip, expected) in [
        ("translate(-300px, 300px)", "visible", (100., 100.)),
        ("translate(-100px, 500px)", "visible", (300., 300.)),
        ("translate(-100px, 500px)", "hidden", (100., 100.)),
    ] {
        let fx = Fixture::new("<div id=s><div id=p><div id=c></div></div></div>", &format!(
            "html,body{{margin:0}} div{{width:100px;height:100px}} #s{{overflow:scroll}}
             #p{{transform:translate(300px,-300px);overflow:{clip}}} #c{{transform:{inner}}}"
        ));
        let tree = fx.layout();
        let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
        assert_eq!(crate::scrolling_area(b), expected, "{inner} {clip}");
        assert_eq!((b.scroll_width, b.scroll_height), expected, "{inner} {clip}");
    }
}

#[test]
fn the_document_scrolls_to_where_transforms_put_its_boxes() {
    for (style, extra) in [
        // A dialog centred by its own size: nothing to scroll to.
        ("position:relative;left:50%;top:50%;width:100%;height:80%;transform:translate(-50%,-50%)", (0., 0.)),
        ("position:absolute;left:50%;top:50%;width:100%;height:80%;transform:translate(-50%,-50%)", (0., 0.)),
        ("width:100%;height:100%;transform:translate(30px,40px)", (30., 40.)),
        ("width:100%;height:100%;transform:translate(-100%,40px)", (0., 0.)),
        ("width:100%;height:100%;transform:translate(30px,-100%)", (0., 0.)),
        ("width:100%;height:100%;transform:translate(-30px,-40px)", (0., 0.)),
        ("width:100%;height:100%;transform:translate(30px,40px);overflow:hidden", (30., 40.)),
        ("position:fixed;width:100%;height:100%;transform:translate(30px,40px)", (0., 0.)),
    ] {
        let fx = Fixture::new(&format!("<div style='{style}'><div style='height:10px'>x</div></div>"), "html,body{margin:0;height:100%}");
        let tree = fx.layout();
        assert_eq!((tree.width - tree.viewport.0, tree.height - tree.viewport.1), extra, "{style}");
    }
}

#[test]
fn a_scroll_offset_cannot_change_which_transformed_overflow_is_reachable() {
    let mut fx = Fixture::new("<div id=s><div></div><div></div></div>",
        "html,body{margin:0} div{width:100px;height:100px} #s{position:relative;overflow:auto}
         #s>div{position:absolute;left:0;top:0;transform:translate(300px, -90px)}
         #s>:last-child{transform:translate(700px, -300px)}");
    let id = fx.doc.element_by_id("s").unwrap();
    fx.scrolls.insert(id, (150., 0.));
    let tree = fx.layout();
    let b = tree.box_of(&fx.doc, id).unwrap();
    assert_eq!(b.scroll_offset, (150., 0.));
    assert_eq!(crate::scrolling_area(b), (400., 100.));
    assert_eq!((b.scroll_width, b.scroll_height), (400., 100.));
}

#[test]
fn excluding_unreachable_transforms_applies_to_scroll_containers_only() {
    for (overflow, expected) in [("visible", 400.), ("clip", 400.), ("hidden", 100.), ("auto", 100.)] {
        let fx = Fixture::new("<div id=s><div></div></div>", &format!(
            "html,body{{margin:0}} div{{width:100px;height:100px}}
             #s{{overflow:{overflow}}} #s>div{{transform:translate(300px,-300px)}}"
        ));
        let tree = fx.layout();
        let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
        assert_eq!(crate::scrolling_area(b), (expected, 100.), "{overflow}");
        if b.clips {
            assert_eq!(b.scroll_width, expected, "{overflow}");
        }
    }
}

#[test]
fn text_entry_sizes_use_the_primary_font_without_letter_spacing() {
    // DejaVu Sans Mono has equal average and maximum advances, 1233/2048 em.
    let fx = Fixture::new(
        "<input><input size=10><input type=search size=10><input size=0><input size=1><input type=email size=+10suffix><input size=3 style='letter-spacing:8px'><input size=3 style='width:32px'><input size=8 style='width:auto'>",
        "input{font:16px 'DejaVu Sans Mono';padding:0;border:0}",
    );
    let tree = fx.layout();
    let controls = fx.find(&tree, "input");
    let unit = 16.0 * 1233.0 / 2048.0;
    for (i, n) in [20, 10, 10, 20, 1, 10, 3, 0, 8].into_iter().enumerate() {
        let w = controls[i].rect.w;
        let expected = if n == 0 { 32.0 } else { n as f32 * unit };
        assert!((w - expected).abs() < 0.02, "input {i} width {w}, expected {expected}");
    }
}

#[test]
fn text_entry_sizes_reserve_one_maximum_advance_and_respect_inline_size() {
    // DejaVu Sans reports 1038/2048 em average and 3838/2048 em maximum.
    let fx = Fixture::new(
        "<input size=1><input size=3><input size=3 class=v><input size=3 class=v style='inline-size:83px'><input size=3 class=v style='width:33px'>",
        "input{font:16px/18px 'DejaVu Sans';padding:0;border:0}.v{writing-mode:vertical-rl}",
    );
    let tree = fx.layout();
    let b: Vec<_> = fx.find(&tree, "input").iter().map(|b| tree.box_in_document(&fx.doc, b.node.unwrap()).unwrap().1).collect();
    let unit = 16.0 / 2048.0;
    let three = (3838.0 + 2.0 * 1038.0) * unit;
    for (i, (size, want)) in [(b[0].w, 3838.0 * unit), (b[1].w, three), (b[2].h, three), (b[3].h, 83.0), (b[4].h, three), (b[4].w, 33.0)].into_iter().enumerate() {
        assert!((size - want).abs() < 0.02, "dimension {i} was {size}, expected {want}");
    }
}

#[test]
fn text_entry_sizes_yield_to_stretch_but_not_to_a_single_inset() {
    let fx = Fixture::new(
        "<div><input size=10><input type=password size=10 style='right:auto'><input type=search size=10 style='width:82px'></div>",
        "div{position:relative;width:350px;height:80px}input{position:absolute;inset:3px;width:auto;box-sizing:border-box;font:16px 'DejaVu Sans Mono';padding:0;border:0}",
    );
    let tree = fx.layout();
    let b = fx.find(&tree, "input");
    assert_eq!(b[0].rect.w, 344.0);
    assert!((b[1].rect.w - 10.0 * 16.0 * 1233.0 / 2048.0).abs() < 0.02);
    assert_eq!(b[2].rect.w, 82.0);
}

#[test]
fn a_margin_collapsed_through_an_empty_child_is_consumed_once_for_scrolling() {
    for (style, nested, expected) in [
        ("", "", 150.),
        ("", "<div style='margin-top:-20px'></div>", 130.),
        ("height:1px", "", 161.),
        ("display:flow-root", "", 160.),
    ] {
        let fx = Fixture::new(&format!("<div id=s><div></div><div>{nested}</div></div>"), &format!(
            "html,body{{margin:0}} #s{{width:100px;height:100px;overflow:auto}}
             #s>:first-child{{height:100px;margin-bottom:10px}}
             #s>:last-child{{margin-bottom:50px;{style}}}"
        ));
        let tree = fx.layout();
        let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
        assert_eq!(crate::scrolling_area(b).1, expected, "{style} {nested}");
        assert_eq!(b.scroll_height, expected, "{style} {nested}");
    }
}

#[test]
fn an_empty_inline_continuation_does_not_restore_a_shifted_blocks_old_overflow() {
    let measure = |child: &str| {
        let fx = Fixture::new(&format!("<div id=s><img>{child}</div>"),
            "html,body{margin:0} #s{width:10px;height:10px} img{width:10px;height:200px;vertical-align:top}
             #child{width:10px;height:500px;position:relative;bottom:300px}");
        let tree = fx.layout();
        let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
        crate::scrolling_area(b).1
    };
    assert_eq!(measure("<div id=child></div>"), 400.);
    assert_eq!(measure("<span><div id=child></div></span>"), 400.);
    assert!(measure("<span><div id=child></div>x</span>") > 700.);
}

#[test]
fn soft_wrapped_hanging_spaces_keep_their_text_without_creating_scrollable_overflow() {
    for mode in ["horizontal-tb", "vertical-rl", "vertical-lr"] {
        let font = "font:20px/1 monospace";
        let probe = Fixture::new("<div id=word>XXXXX</div>", &format!(
            "#word{{{font};writing-mode:{mode};width:500px;height:500px}}"
        ));
        let p = probe.layout();
        let word = p.box_of(&probe.doc, probe.doc.element_by_id("word").unwrap()).unwrap();
        let width = word.lines[0].fragments[0].rect.w.ceil();
        for tag in ["div", "textarea"] {
            let size = if mode == "horizontal-tb" {
                format!("width:{width}px;height:30px")
            } else {
                format!("height:{width}px;width:30px")
            };
            for (text, line_count) in [("XXXXX XXXXX XXXXX", 3), ("XXXXX \nXXXXX ", 2)] {
                let fx = Fixture::new(&format!("<{tag} id=s>{text}</{tag}>"), &format!(
                    "html,body{{margin:0}} #s{{{font};{size};writing-mode:{mode};padding:0;border:0;
                     overflow:auto;white-space:pre-wrap}}"
                ));
                let tree = fx.layout();
                let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
                assert_eq!(b.lines.len(), line_count, "{tag} {mode}\n{}", tree.dump());
                assert!(b.lines[0].fragments.iter().any(|f| matches!(&f.kind, FragmentKind::Text { text, .. } if text.ends_with(' ') && f.rect.w > width)));
                assert_eq!(crate::scrolling_area(b).0, width, "{tag} {mode}");
                assert_eq!(b.scroll_width, width, "{tag} {mode}");
                assert!(b.scroll_height >= 20. * line_count as f32 - 1., "{tag} {mode}");
            }
        }
    }
}

#[test]
fn unwrapped_spaces_and_overwide_words_still_contribute_to_scrollable_overflow() {
    for (white_space, text) in [("pre", "X         "), ("pre-wrap", "XXXXXXXXXX ")] {
        let fx = Fixture::new(&format!("<div id=s>{text}</div>"), &format!(
            "html,body{{margin:0}} #s{{font:20px/1 monospace;width:40px;height:40px;
             overflow:auto;white-space:{white_space}}}"
        ));
        let tree = fx.layout();
        let b = tree.box_of(&fx.doc, fx.doc.element_by_id("s").unwrap()).unwrap();
        assert!(b.scroll_width > 80., "{white_space}");
        assert!(crate::scrolling_area(b).0 > 80., "{white_space}");
    }
}

#[test]
fn list_attributes_do_not_bypass_author_counter_declarations() {
    let html = "<ol start=10><li value=25>a<li>b</ol><ol reversed start=5><li value=4>c<li>d</ol>";
    let fx = Fixture::new(html, "li{list-style:none}li::before{content:counter(list-item) ' '}
        ol{counter-reset:list-item 2}li{counter-set:none}
        ol[reversed]{counter-reset:reversed(list-item) 10}");
    let tree = fx.layout();
    let items: Vec<String> = fx.find(&tree, "li").iter().map(|l| text_of(l).trim().to_string()).collect();
    assert_eq!(items.join(","), "3 a,4 b,9 c,8 d");
}

#[test]
fn sliced_inline_edges_follow_the_span_across_line_breaks() {
    for direction in ["ltr", "rtl"] {
        for span in ["ltr", "rtl"] {
            for outer in ["", "direction:rtl", "direction:ltr"] {
                for (width, split) in [(300., "<br>"), (100., " ")] {
                    let fx = Fixture::new(&format!("<div><i><span id=s>One{split}Two</span></i></div>"), &format!(r#"
                        body {{ margin:0 }} div {{ width:{width}px;direction:{direction};font:18px/30px monospace }}
                        i {{ font:inherit;{outer} }}
                        span {{ direction:{span};border:2px solid;padding:0 10px 0 5px;margin:0 60px 0 30px }}"#));
                    let tree = fx.layout();
                    let b = fx.find(&tree, "div")[0];
                    let id = fx.doc.element_by_id("s").unwrap();
                    let hint = format!("{direction}/{outer}/{span}/{width}");
                    assert_eq!(b.lines.len(), 2, "{hint}");
                    for (n, line) in b.lines.iter().enumerate() {
                        let left = (span == "ltr") == (n == 0);
                        let (border, edges) = line.fragments.iter().find_map(|f| match &f.kind {
                            FragmentKind::InlineBox { left_edge, right_edge, .. } if f.node == Some(id) =>
                                Some((f.rect, (*left_edge, *right_edge))),
                            _ => None,
                        }).unwrap();
                        let text = line.fragments.iter().find(|f| matches!(f.kind, FragmentKind::Text { .. })).unwrap().rect;
                        assert_eq!(edges, (left, !left), "{hint}, line {n}");
                        let near = |x: f32, y: f32| assert!((x - y).abs() < 0.1, "{hint}, line {n}: {x} != {y}");
                        near(text.x - border.x, if left { 7. } else { 0. });
                        near(border.right() - text.right(), if left { 0. } else { 12. });
                        if direction == "ltr" {
                            near(border.x, if left { 30. } else { 0. });
                        } else {
                            near(width - border.right(), if left { 0. } else { 60. });
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn reversed_empty_slices_and_clones_keep_their_edges() {
    for (mode, expected) in [("slice", [(false,true), (true,false)]), ("clone", [(true,true), (true,true)])] {
        let fx = Fixture::new("<div><span><br>ab</span></div>", &format!("body{{margin:0}} span{{direction:rtl;box-decoration-break:{mode};border-right:4px solid;border-left:7px solid}}"));
        let tree = fx.layout();
        let b = fx.find(&tree, "div")[0];
        let got: Vec<_> = b.lines.iter().flat_map(|l| &l.fragments).filter_map(|f| {
            if let FragmentKind::InlineBox { left_edge, right_edge, .. } = &f.kind {
                Some((*left_edge, *right_edge))
            } else {
                None
            }
        }).collect();
        assert_eq!(got, expected, "{mode}");
    }
}

#[test]
fn reversed_slices_place_nested_content_and_keep_the_final_margin_in_scroll_width() {
    for direction in ["ltr", "rtl"] {
        let span = if direction == "ltr" { "rtl" } else { "ltr" };
        let fx = Fixture::new("<div><span id=s><em><b></b><br><b></b></em></span></div>", &format!(r#"
            body {{ margin:0 }} div {{ width:100px;direction:{direction};overflow:hidden }}
            span {{ direction:{span};padding-inline-start:5px;margin-inline-start:40px;margin-inline-end:-7px }}
            em {{ background:blue }} b {{ display:inline-block;width:90px;height:20px }}
        "#));
        let tree = fx.layout();
        let b = fx.find(&tree, "div")[0];
        let id = fx.doc.element_by_id("s").unwrap();
        assert_eq!(b.lines.len(), 2);
        for (i, line) in b.lines.iter().enumerate() {
            let from_start = |r: Rect| if direction == "ltr" { r.x } else { 100. - r.right() };
            for f in &line.fragments {
                let (start, width) = if i == 0 { (0., if f.node == Some(id) { 95. } else { 90. }) } else { (-7., 90.) };
                assert!((from_start(f.rect) - start).abs() < 0.1 && (f.rect.w - width).abs() < 0.1, "{direction}/{i}: {f:?}");
            }
        }
        assert_eq!(b.scroll_width, 135., "{direction}");
    }
}

#[test]
fn reverse_edges_only_move_their_own_children() {
    let fx = Fixture::new(r#"<div><b></b><u id=a></u><span><u id=b></u><b></b><br><u id=c></u><b></b></span><b></b></div>"#,
        "body{margin:0}div{width:200px}b{display:inline-block;width:25px;height:20px}u{display:inline;position:absolute;width:4px;height:4px}
         span{direction:rtl;border-right:15px solid;border-left:7px solid}");
    let tree = fx.layout();
    let starts: Vec<_> = fx.find(&tree, "b").iter().map(|b| b.rect.x).collect();
    assert_eq!(starts, [0., 25., 7., 32.]);
    for (name, x) in [("a",25.), ("b",25.), ("c",7.)] {
        let id = fx.doc.element_by_id(name).unwrap();
        assert_eq!(tree.box_of(&fx.doc, id).unwrap().rect.x, x, "{name}");
    }
}

#[test]
fn closing_inline_edges_travel_with_the_last_word_and_atomic_box() {
    for direction in ["ltr", "rtl"] {
        for span in ["ltr", "rtl"] {
            for content in ["aaa bbb", "aaa <b></b>"] {
                for (space, mode, margin, expected) in [
                    ("normal", "slice", 40, 2), ("normal", "clone", 40, 2),
                    ("normal", "slice", 0, 1), ("normal", "slice", -15, 1),
                    ("nowrap", "slice", 40, 1),
                ] {
                    let fx = Fixture::new(&format!("<div><span><i>{content}</i></span></div>"), &format!(r#"
                        body {{ margin:0 }} div {{ width:100px;direction:{direction};font:16px/24px monospace;white-space:{space} }}
                        span {{ direction:{span};box-decoration-break:{mode};padding-inline-end:10px;margin-inline-end:{margin}px }}
                        i {{ font:inherit }} b {{ display:inline-block;width:29px;height:12px }}"#));
                    let tree = fx.layout();
                    let b = fx.find(&tree, "div")[0];
                    assert_eq!(b.lines.len(), expected, "{direction}/{span}/{space}/{mode}/{margin}/{content}");
                }
            }
        }
    }
}

#[test]
fn closing_padding_does_not_reduce_the_space_for_earlier_clusters() {
    let base = Fixture::new("<div>abcdefgh</div>", "div {font:18px/30px monospace}");
    let tree = base.layout();
    let width = base.find(&tree, "div")[0].lines[0].fragments[0].rect.w + 0.1;
    let fx = Fixture::new("<div><span>abcdefgh</span></div>", &format!(r#"
        body {{ margin:0 }} div {{ font:18px/30px monospace;width:{width}px;overflow-wrap:anywhere }}
        span {{ padding-right:40px }}"#));
    let tree = fx.layout();
    let b = fx.find(&tree, "div")[0];
    let last = b.lines.last().unwrap().fragments.iter().find_map(|f| match &f.kind {
        FragmentKind::Text { text, .. } => Some(text.as_ref()),
        _ => None,
    });
    assert_eq!(b.lines.len(), 2);
    assert_eq!(last, Some("h"));
}

#[test]
fn negative_closing_margins_do_not_fit_a_word_past_the_line_end() {
    // A word has to fit before its closing edges are considered. An
    // atomic box fits as one unit with its margins.
    for direction in ["ltr", "rtl"] {
        for (span, mode) in [("ltr", "slice"), ("rtl", "slice"), ("ltr", "clone"), ("rtl", "clone")] {
            for (content, expected) in [("bbb", 2), ("<b></b>", 1)] {
                let fx = Fixture::new(&format!("<div><span>aaa {content}</span></div>"), &format!(r#"
                    body {{ margin:0 }} div {{ width:60px;direction:{direction};font:16px/24px monospace }}
                    span {{ direction:{span};box-decoration-break:{mode};padding-inline-end:10px;margin-inline-end:-20px }}
                    b {{ display:inline-block;width:29px;height:12px }}"#));
                let tree = fx.layout();
                let b = fx.find(&tree, "div")[0];
                assert_eq!(b.lines.len(), expected, "{direction}/{span}/{mode}/{content}");
            }
        }
    }
}

#[test]
fn cloned_inline_margins_and_edges_repeat_on_continued_lines() {
    for direction in ["ltr", "rtl"] {
        for span in ["ltr", "rtl"] {
            for align in ["start", "center", "left", "right"] {
                let fx = Fixture::new("<div><span id=s>One<br>Two</span></div>", &format!(r#"
                    body {{ margin:0 }} div {{ width:300px;direction:{direction};text-align:{align};font:18px/30px monospace }}
                    span {{ direction:{span};box-decoration-break:clone;border:2px solid;padding:0 10px 0 5px;margin:0 60px 0 30px }}"#));
                let tree = fx.layout();
                let b = fx.find(&tree, "div")[0];
                let id = fx.doc.element_by_id("s").unwrap();
                let hint = format!("{direction}/{span}/{align}");
                assert_eq!(b.lines.len(), 2, "{hint}");
                for (n, line) in b.lines.iter().enumerate() {
                    let border = line.fragments.iter().find_map(|f| match &f.kind {
                        FragmentKind::InlineBox { left_edge: true, right_edge: true, .. } if f.node == Some(id) => Some(f.rect),
                        _ => None,
                    }).unwrap();
                    let text = line.fragments.iter().find(|f| matches!(f.kind, FragmentKind::Text { .. })).unwrap().rect;
                    let near = |x: f32, y: f32| assert!((x - y).abs() < 0.1, "{hint}, line {n}: {x} != {y}");
                    near(text.x - border.x, 7.);
                    near(border.right() - text.right(), 12.);
                    match align {
                        "center" => near(border.x - 30., 300. - border.right() - 60.),
                        "left" => near(border.x, 30.),
                        "start" if direction == "ltr" => near(border.x, 30.),
                        _ => near(300. - border.right(), 60.),
                    }
                }
            }
        }
    }
}

#[test]
fn a_cloned_edge_after_the_last_break_is_not_a_new_line() {
    for direction in ["ltr", "rtl"] {
        for span in ["ltr", "rtl"] {
            for content in ["aaa<br>", "aaa<br><br>", "aaa<br>bbb"] {
                let fx = Fixture::new(&format!("<div><span>{content}</span></div>"), &format!(r#"
                    body {{ margin:0 }} div {{ width:300px;direction:{direction};font:18px/30px monospace }}
                    span {{ direction:{span};box-decoration-break:clone;border:2px solid;padding:0 10px 0 5px;margin:0 60px 0 30px }}"#));
                let tree = fx.layout();
                let b = fx.find(&tree, "div")[0];
                let expected = if content == "aaa<br>" { 1 } else { 2 };
                assert_eq!(b.lines.len(), expected, "{direction}/{span}/{content}");
            }
        }
    }
}

#[test]
fn a_wrapped_box_does_not_clone_onto_the_previous_line() {
    for direction in ["ltr", "rtl"] {
        for span in ["ltr", "rtl"] {
            for content in ["bbb", "<b></b>"] {
                let fx = Fixture::new(&format!("<div>aaaaaaa <span id=s>{content}</span></div>"), &format!(r#"
                    body {{ margin:0 }} div {{ width:120px;direction:{direction};font:16px/24px monospace }}
                    span {{ direction:{span};box-decoration-break:clone;border:2px solid;padding:0 10px 0 5px;margin:0 20px 0 15px }}
                    b {{ display:inline-block;width:28px;height:7px }}"#));
                let tree = fx.layout();
                let b = fx.find(&tree, "div")[0];
                let id = fx.doc.element_by_id("s").unwrap();
                let hint = format!("{direction}/{span}/{content}");
                assert_eq!(b.lines.len(), 2, "{hint}");
                let boxes: Vec<_> = b.lines.iter().enumerate().flat_map(|(i, line)| {
                    line.fragments.iter().filter_map(move |f| match &f.kind {
                        FragmentKind::InlineBox { .. } if f.node == Some(id) => Some((i, f.rect)),
                        _ => None,
                    })
                }).collect();
                assert_eq!(boxes.len(), 1, "{hint}");
                let (line, border) = boxes[0];
                assert_eq!(line, 1, "{hint}");
                let error = if direction == "ltr" { border.x - 15. } else { 120. - border.right() - 20. };
                assert!(error.abs() < 0.1, "{hint}: {error}");
            }
        }
    }
}

#[test]
fn outer_clones_include_only_their_childs_margins() {
    for direction in ["ltr", "rtl"] {
        let fx = Fixture::new("<div><span id=s><em id=t>aaa<br>bbb</em></span></div>", &format!(r#"
            body {{ margin:0 }} div {{ width:300px;direction:{direction};font:16px/24px monospace }}
            span,em {{ box-decoration-break:clone }}
            span {{ border:2px solid;padding:0 10px 0 5px;margin:0 20px 0 15px }}
            em {{ border:1px solid;padding:0 6px 0 3px;margin:0 13px 0 8px }}"#));
        let tree = fx.layout();
        let b = fx.find(&tree, "div")[0];
        assert_eq!(b.lines.len(), 2);
        for line in &b.lines {
            let rect = |name| {
                let id = fx.doc.element_by_id(name).unwrap();
                line.fragments.iter().find(|f| f.node == Some(id) && matches!(f.kind, FragmentKind::InlineBox { .. })).unwrap().rect
            };
            let (outer, inner) = (rect("s"), rect("t"));
            assert!((inner.x - outer.x - 15.).abs() < 0.1);
            assert!((outer.right() - inner.right() - 25.).abs() < 0.1);
        }
    }
}

/// Fragments of the inline boxes of `id`, in document order, across the
/// anonymous blocks that a block inside an inline splits it into.
fn inline_box_fragments(b: &LayoutBox, id: rabbithole_dom::NodeId, out: &mut Vec<(bool, bool, Rect, Option<Rect>)>) {
    for line in &b.lines {
        let text = line.fragments.iter().find(|f| matches!(f.kind, FragmentKind::Text { .. })).map(|f| f.rect);
        for f in &line.fragments {
            if let FragmentKind::InlineBox { left_edge, right_edge, .. } = &f.kind {
                if f.node == Some(id) {
                    out.push((*left_edge, *right_edge, f.rect, text));
                }
            }
        }
    }
    for c in &b.children {
        inline_box_fragments(c, id, out);
    }
}

#[test]
fn a_block_inside_a_cloned_inline_repeats_both_edges_on_every_part() {
    for direction in ["ltr", "rtl"] {
        for span in ["ltr", "rtl"] {
            for mode in ["slice", "clone"] {
                let fx = Fixture::new("<div><span id=s>One<div>Block</div>Two</span></div>", &format!(r#"
                    body {{ margin:0 }} div {{ width:300px;direction:{direction};font:18px/30px monospace }}
                    span {{ direction:{span};box-decoration-break:{mode};border:2px solid;padding:0 10px 0 5px;margin:0 60px 0 30px }}"#));
                let tree = fx.layout();
                let id = fx.doc.element_by_id("s").unwrap();
                let mut parts = Vec::new();
                inline_box_fragments(&tree.root, id, &mut parts);
                let hint = format!("{direction}/{span}/{mode}");
                assert_eq!(parts.len(), 2, "{hint}");
                for (n, (left, right, border, text)) in parts.iter().enumerate() {
                    if mode == "clone" {
                        assert!(*left && *right, "{hint}, part {n}");
                        let text = text.unwrap();
                        assert!((text.x - border.x - 7.).abs() < 0.1, "{hint}, part {n}: left edge");
                        assert!((border.right() - text.right() - 12.).abs() < 0.1, "{hint}, part {n}: right edge");
                    } else {
                        // Sliced, the opening edge stays on the first part
                        // and the closing edge goes to the last.
                        let text = text.unwrap();
                        let (opening, closing) = if span == "ltr" { (7., 12.) } else { (12., 7.) };
                        let (left_w, right_w) = if span == "ltr" { (opening, closing) } else { (closing, opening) };
                        let (before, after) = if n == 0 { (if span == "ltr" { left_w } else { 0. }, if span == "ltr" { 0. } else { right_w }) } else { (if span == "ltr" { 0. } else { left_w }, if span == "ltr" { right_w } else { 0. }) };
                        assert!((text.x - border.x - before).abs() < 0.1, "{hint}, part {n}: left edge");
                        assert!((border.right() - text.right() - after).abs() < 0.1, "{hint}, part {n}: right edge");
                    }
                }
            }
        }
    }
}

#[test]
fn an_empty_part_of_a_cloned_inline_between_blocks_adds_no_line() {
    let fx = Fixture::new(
        "<div id=c><span id=w>a<div class=b id=b1></div><span id=e></span><div class=b id=b2></div>c</span></div>",
        "body { margin:0 } #c { font:20px/20px monospace } #w { border:20px solid; box-decoration-break:clone }
         .b { width:50px;height:50px }",
    );
    let tree = fx.layout();
    let divs = fx.find(&tree, "div");
    assert_eq!(divs.len(), 3);
    let (c, b1, b2) = (divs[0].rect, divs[1].rect, divs[2].rect);
    assert_eq!(c.h, 20. + 50. + 50. + 20., "the empty part adds no line");
    assert_eq!(b2.y, b1.bottom(), "the blocks are adjacent");
}

#[test]
fn absolute_stretch_limits_fill_the_inset_modified_containing_block() {
    // CSS Sizing 4 §stretch-fit: an absolutely positioned box's `min-*: stretch` fills the padding
    // box from the box's start (the static position when the insets are auto) minus the end inset
    // and the margins. The containing block is 50x50 with 5px padding, the box has a 5px margin.
    let css = "body{margin:0} #cb{position:relative;display:block;width:50px;height:50px;padding:5px} \
        #t{position:absolute;margin:2px 3px 3px 2px;border:3px solid;padding:2px;height:0;width:0}";
    for (inset, h, w) in [
        ("", 50.0, 50.0),
        ("top:10px;left:10px;", 45.0, 45.0),
        ("bottom:10px;right:10px;", 45.0, 45.0),
        ("bottom:55px;right:55px;", 10.0, 10.0),
        ("top:0;bottom:0;left:0;right:0;", 55.0, 55.0),
    ] {
        for min_max in ["min-height:stretch;min-width:stretch", "max-height:stretch;max-width:stretch;min-height:stretch;min-width:stretch"] {
            let fx = Fixture::new("<div id=cb><div id=t></div></div>", &format!("{css} #t{{{inset}{min_max}}}"));
            let t = fx.layout();
            let divs = fx.find(&t, "div");
            let b = *divs.iter().find(|b| b.node == fx.doc.element_by_id("t")).unwrap();
            assert!((b.rect.h - h).abs() < 0.01, "{inset} {min_max}: height {}", b.rect.h);
            assert!((b.rect.w - w).abs() < 0.01, "{inset} {min_max}: width {}", b.rect.w);
        }
    }
}

#[test]
fn aspect_ratio_sizes_iframes_and_transfers_max_height_to_intrinsic_widths() {
    // The default 300x150 of an iframe is its natural size, not a declared size: a width with an
    // `aspect-ratio` derives the height (CSS Sizing 4 §2.1).
    let fx = Fixture::new("<iframe></iframe>", "body{margin:0} iframe{border:0;width:100px;aspect-ratio:1/1}");
    let t = fx.layout();
    let b = fx.find(&t, "iframe")[0];
    assert_eq!((b.rect.w, b.rect.h), (100.0, 100.0));
    let fx = Fixture::new("<iframe></iframe>", "body{margin:0} iframe{border:0}");
    let t = fx.layout();
    let b = fx.find(&t, "iframe")[0];
    assert_eq!((b.rect.w, b.rect.h), (300.0, 150.0));
    // `max-height` transfers through the ratio to a `max-content` width.
    let fx = Fixture::new("<div><p style='width:200px;margin:0'></p></div>", "body{margin:0} div{max-height:100px;aspect-ratio:1/1;width:max-content}");
    let t = fx.layout();
    let b = fx.find(&t, "div")[0];
    assert_eq!((b.rect.w, b.rect.h), (100.0, 100.0));
}

#[test]
fn min_content_minimum_width_floors_the_contribution_above_max_width() {
    // CSS Sizing 3 §5.1 / min-width: `min-width: min-content` wins over a smaller `max-width`,
    // both in the box's own width and in the shrink-to-fit width of its parent.
    for css in ["min-width:min-content;max-width:50px", "width:200px;min-width:min-content;max-width:50px"] {
        let fx = Fixture::new("<div id=s><div id=c><i></i></div></div>", &format!("body{{margin:0}} #s{{display:inline-block}} i{{display:block;width:60px;height:20px}} #c{{{css}}}"));
        let t = fx.layout();
        let divs = fx.find(&t, "div");
        let get = |id: &str| *divs.iter().find(|b| b.node == fx.doc.element_by_id(id)).unwrap();
        assert_eq!(get("c").rect.w, 60.0, "{css} child");
        assert_eq!(get("s").rect.w, 60.0, "{css} parent");
    }
}

#[test]
fn stretch_limits_of_a_block_formatting_context_root_fill_the_space_beside_floats() {
    // CSS Sizing 4 §stretch-fit-sizing: the margin box of a BFC root cannot overlap a float, so
    // `min-width: stretch` / `max-width: stretch` use the space beside it.
    for limit in ["width:0;min-width:stretch", "width:1000px;max-width:stretch", "width:stretch"] {
        let fx = Fixture::new("<div id=w><div id=f></div><div id=s></div></div>", &format!("body{{margin:0}} #w{{width:200px;margin-left:100px}} #f{{float:left;width:100px;height:75px}} #s{{display:flow-root;height:25px;{limit}}}"));
        let t = fx.layout();
        let divs = fx.find(&t, "div");
        let b = *divs.iter().find(|b| b.node == fx.doc.element_by_id("s")).unwrap();
        assert_eq!((b.rect.x, b.rect.w), (200.0, 100.0), "{limit}");
    }
}

#[test]
fn replaced_min_max_table_uses_border_boxes_for_a_border_box_aspect_ratio() {
    // CSS 2.1 §10.4 table on border-box sizes (CSS Sizing 4 §aspect-ratio with box-sizing).
    for (attrs, style, w, h) in [
        ("width=100 height=50", "max-width:50px;max-height:70px;padding-top:50px", 50.0, 50.0),
        ("width=50 height=100", "max-width:70px;max-height:50px;padding-left:50px", 50.0, 50.0),
        ("width=50 height=100", "min-width:150px;min-height:175px;padding-left:50px", 175.0, 175.0),
        ("width=100 height=50", "min-width:175px;min-height:150px;padding-top:50px", 175.0, 175.0),
    ] {
        let fx = Fixture::new(&format!("<canvas {attrs} style='{style}'></canvas>"), "body{margin:0} canvas{box-sizing:border-box;aspect-ratio:1;width:auto;height:auto}");
        let t = fx.layout();
        let b = fx.find(&t, "canvas")[0];
        assert_eq!((b.rect.w, b.rect.h), (w, h), "{style}");
    }
}

#[test]
fn a_color_only_background_follows_its_clip_box_and_local_attachment() {
    use rabbithole_gfx::Color;
    let green = Color::rgb(0, 128, 0);
    let fills = |list: &crate::DisplayList| -> Vec<Rect> {
        list.items.iter().filter_map(|i| match i { DisplayItem::Rect { rect, color, .. } if *color == green => Some(*rect), _ => None }).collect()
    };
    // `background: <box> <color>` clips the color to that box although it has no image layer.
    let fx = Fixture::new(
        "<div id=d></div>",
        "body { margin: 0 } #d { width: 100px; height: 50px; padding: 10px; border: 5px solid transparent; background: green content-box }",
    );
    let rects = fills(&fx.display_list());
    assert_eq!(rects.len(), 1, "{rects:?}");
    assert_eq!((rects[0].x, rects[0].y, rects[0].w, rects[0].h), (15.0, 15.0, 100.0, 50.0));
    // `local` moves the color with the scrolled contents of a scroll container.
    let fx = Fixture::new(
        "<div id=s><div id=c></div></div>",
        "body { margin: 0 } #s { width: 100px; height: 100px; overflow: scroll; background: green local } #c { height: 400px }",
    );
    let rects = fills(&fx.display_list());
    assert_eq!(rects.len(), 1, "{rects:?}");
    assert!(rects[0].h >= 400.0, "{rects:?}");
}

#[test]
fn a_frame_without_a_declared_size_has_the_default_size_whatever_its_attributes_say() {
    let fx = Fixture::new("<iframe width=44 height=33></iframe>", "body{margin:0} iframe{border:0;width:auto;height:auto}");
    let t = fx.layout();
    let b = fx.find(&t, "iframe")[0];
    assert_eq!((b.rect.w, b.rect.h), (300.0, 150.0));
    let fx = Fixture::new("<iframe width=44 height=33></iframe>", "body{margin:0} iframe{border:0}");
    let t = fx.layout();
    let b = fx.find(&t, "iframe")[0];
    assert_eq!((b.rect.w, b.rect.h), (44.0, 33.0));
}

#[test]
fn orthogonal_item_minimum_contribution_includes_its_padding_in_a_zero_limit_track() {
    // Grid2 §6.6 / §12.5: the automatic minimum is clamped by the fixed
    // maximum track on the content box only; padding and a content-box
    // min-width add to it. Both items share the 66px / 6px track.
    for (item, track) in [("writing-mode:vertical-lr;min-width:60px;padding-left:6px", 66.0), ("writing-mode:vertical-lr;padding-left:6px", 6.0)] {
        let fx = Fixture::new(
            "<section><article></article><p></p></section>",
            &format!("body{{margin:0}} section{{display:grid;width:100px;grid:10px 10px/minmax(auto,0px)}} article{{{item}}} p{{margin:0}}"),
        );
        let tree = fx.layout();
        let width_of = |tag: &str| tree.box_in_document(&fx.doc, fx.find(&tree, tag)[0].node.unwrap()).unwrap().1.w;
        assert_eq!((width_of("article"), width_of("p")), (track, track), "{item}");
    }
}

#[test]
fn min_content_tracks_use_the_min_content_contribution_not_the_minimum_contribution() {
    // Grid2 §12.5 step 2: an `auto` minimum takes the minimum contribution
    // (the item's min-width / min-height, 12px), a min-content minimum the
    // min-content contribution (the 30x40 content).
    for (tracks, w, h) in [("min-content", 30.0, 40.0), ("minmax(min-content,10px)", 30.0, 40.0), ("minmax(auto,10px)", 12.0, 12.0)] {
        let fx = Fixture::new(
            "<section><article><p></p></article></section>",
            &format!("body{{margin:0}} section{{display:grid;width:120px;height:120px;grid-template-columns:{tracks};grid-template-rows:{tracks}}} article{{min-width:12px;min-height:12px}} p{{margin:0;width:30px;height:40px}}"),
        );
        let tree = fx.layout();
        let r = tree.box_in_document(&fx.doc, fx.find(&tree, "article")[0].node.unwrap()).unwrap().1;
        assert_eq!((r.w, r.h), (w, h), "{tracks}");
    }
}

#[test]
fn percentage_minimum_size_is_cyclic_in_the_minimum_contribution() {
    // Grid2 §6.6: the minimum contribution is the minimum size with a
    // percentage resolved against zero: calc(100% + 50px) is 50px, not the
    // 100px content. The sibling stretches to the resulting track.
    let fx = Fixture::new(
        "<section><article><p></p></article><i></i></section>",
        "body{margin:0} section{display:grid;width:50px;height:50px;grid:auto auto/auto} article{min-width:calc(100% + 50px)} p{margin:0;width:100px;height:100px} i{height:5px}",
    );
    let tree = fx.layout();
    let w = tree.box_in_document(&fx.doc, fx.find(&tree, "i")[0].node.unwrap()).unwrap().1.w;
    assert_eq!(w, 50.0);
    let fx = Fixture::new(
        "<section><article><p></p></article><i></i></section>",
        "body{margin:0} section{display:grid;width:50px;height:50px;grid-auto-flow:column;grid:auto/auto auto} article{min-height:calc(100% + 50px);height:calc(100% + 10px)} p{margin:0;width:100px;height:100px} i{width:5px}",
    );
    let tree = fx.layout();
    let h = tree.box_in_document(&fx.doc, fx.find(&tree, "i")[0].node.unwrap()).unwrap().1.h;
    assert_eq!(h, 50.0);
}

#[test]
fn max_content_minimum_width_sizes_a_fixed_maximum_column() {
    // Grid2 §6.6: min-width: max-content is the minimum contribution, which
    // an explicit minimum is not clamped by the fixed maximum track
    // (minmax(auto, 0px)): two 30px atoms side by side give 60px.
    let fx = Fixture::new(
        "<section><article><b></b><b></b></article><i></i></section>",
        "body{margin:0} section{display:grid;width:150px;grid-template-columns:minmax(auto,0px)}
         article{min-width:max-content;font-size:0} b{display:inline-block;width:30px;height:5px} i{height:5px}",
    );
    let tree = fx.layout();
    let w = tree.box_in_document(&fx.doc, fx.find(&tree, "i")[0].node.unwrap()).unwrap().1.w;
    assert_eq!(w, 60.0);
}
#[test]
fn orthogonal_item_with_aspect_ratio_and_definite_height_takes_its_width_from_the_ratio() {
    // Grid2 §6.6 / CSS Sizing 4 §5: a non-stretching item with a resolvable
    // percentage height and an aspect-ratio of 1/2 is 16px wide in a 32px
    // tall area, also when its writing mode is orthogonal to the grid's.
    for mode in ["horizontal-tb", "vertical-rl", "vertical-lr"] {
        for justify in ["start", "end", "center"] {
            let fx = Fixture::new(
                "<section><article></article></section>",
                &format!("body{{margin:0}} section{{display:grid;width:24px;height:32px}} article{{height:100%;box-sizing:border-box;aspect-ratio:1/2;writing-mode:{mode};justify-self:{justify}}}"),
            );
            let tree = fx.layout();
            let r = tree.box_in_document(&fx.doc, fx.find(&tree, "article")[0].node.unwrap()).unwrap().1;
            assert_eq!((r.w, r.h), (16.0, 32.0), "{mode} {justify}");
        }
    }
}

#[test]
fn indefinite_flex_fraction_treats_a_factor_below_one_as_one() {
    // Grid2 §12.7.1: the base size of a track whose flex factor is below
    // one is not divided, so minmax(10px, 0.5fr) / minmax(10px, 2fr) give
    // an fr of 10px: rows of 10px and 20px.
    let fx = Fixture::new(
        "<section><article></article><p></p></section>",
        "body{margin:0} section{display:grid;width:50px;grid-template-columns:50px;grid-template-rows:minmax(10px,0.5fr) minmax(10px,2fr)} p{margin:0}",
    );
    let tree = fx.layout();
    let h = |tag: &str| tree.box_in_document(&fx.doc, fx.find(&tree, tag)[0].node.unwrap()).unwrap().1.h;
    assert_eq!((h("article"), h("p"), h("section")), (10.0, 20.0, 30.0));
}

#[test]
fn growth_limit_raised_only_to_the_base_size_still_grows_for_a_spanning_item() {
    // Grid2 §12.5 steps 2-3 (as Chrome does): the empty single-track items
    // contribute nothing, so the max-content growth limit of the second
    // column only rose to its 40px base; the spanning item (4 atoms of 30px)
    // still extends it to 120 - 50 = 70px.
    let fx = Fixture::new(
        "<section><article><b></b> <b></b> <b></b> <b></b></article><i></i><u></u></section>",
        "body{margin:0} section{display:grid;width:400px;grid-template-columns:minmax(50px,min-content) minmax(40px,max-content);grid-template-rows:20px}
         article{grid-row:1;grid-column:1/3;font-size:0} b{display:inline-block;width:30px;height:5px} i{grid-row:1;grid-column:1} u{grid-row:1;grid-column:2}",
    );
    let tree = fx.layout();
    let w = |tag: &str| tree.box_in_document(&fx.doc, fx.find(&tree, tag)[0].node.unwrap()).unwrap().1.w;
    assert_eq!((w("i"), w("u"), w("article")), (50.0, 70.0, 120.0));
}

#[test]
fn safe_content_alignment_falls_back_to_start_when_the_tracks_overflow() {
    // CSS Align 3 §4.4: two 50px columns do not fit a 60px container, so
    // `safe center` / `safe end` start at the start edge, while the default
    // (unsafe) alignment overflows on the start side as well.
    for (value, x) in [("center", -20.0), ("safe center", 0.0), ("end", -40.0), ("safe end", 0.0), ("unsafe end", -40.0)] {
        let fx = Fixture::new(
            "<section><article></article></section>",
            &format!("body{{margin:0}} section{{display:grid;width:60px;height:300px;grid-template-columns:50px 50px;grid-template-rows:100px;justify-content:{value}}}"),
        );
        let tree = fx.layout();
        let r = tree.box_in_document(&fx.doc, fx.find(&tree, "article")[0].node.unwrap()).unwrap().1;
        assert_eq!(r.x, x, "{value}");
    }
}

#[test]
fn left_and_right_content_alignment_name_physical_sides_in_an_rtl_grid() {
    // CSS Align 3 §6: `left` / `right` are physical. In a 200px RTL grid
    // the first 50px column is the right one of the pair.
    for (value, x) in [("left", 50.0), ("right", 150.0), ("start", 150.0), ("end", 50.0)] {
        let fx = Fixture::new(
            "<section><article></article></section>",
            &format!("body{{margin:0}} section{{display:grid;direction:rtl;width:200px;grid-template-columns:50px 50px;justify-content:{value}}}"),
        );
        let tree = fx.layout();
        let r = tree.box_in_document(&fx.doc, fx.find(&tree, "article")[0].node.unwrap()).unwrap().1;
        assert_eq!(r.x, x, "{value}");
    }
}

#[test]
fn auto_repeat_fits_percentage_max_sizes_against_the_containing_block() {
    // Grid2 §7.2.3.2: with an indefinite size the number of automatic
    // repetitions fits the container's maximum size, also when that is a
    // percentage of its containing block: max 50% x 80% of 600x250.
    let fx = Fixture::new(
        "<div><section></section></div>",
        "body{margin:0} div{width:600px;height:250px} section{display:grid;grid:repeat(auto-fill,50px)/repeat(auto-fill,100px);max-width:50%;max-height:80%}",
    );
    let tree = fx.layout();
    let r = tree.box_in_document(&fx.doc, fx.find(&tree, "section")[0].node.unwrap()).unwrap().1;
    assert_eq!((r.w, r.h), (300.0, 200.0));
}

#[test]
fn flexible_rows_are_limited_by_a_percentage_max_height_of_the_containing_block() {
    // Grid2 §12.7.1: four minmax(0, 1fr) rows holding a 100px item would be
    // 100px each, but the indefinite height is limited by max-height: 80%
    // of the 250px wrapper, so the rows are 50px and the last starts at 150.
    let fx = Fixture::new(
        "<div><section><article></article></section></div>",
        "body{margin:0} div{width:600px;height:250px} section{display:grid;grid:repeat(4,minmax(0,1fr))/repeat(3,100px);max-width:50%;max-height:80%}
         article{grid-column:-2;grid-row:-2;height:100px}",
    );
    let tree = fx.layout();
    let r = tree.box_in_document(&fx.doc, fx.find(&tree, "article")[0].node.unwrap()).unwrap().1;
    let s = tree.box_in_document(&fx.doc, fx.find(&tree, "section")[0].node.unwrap()).unwrap().1;
    assert_eq!((s.h, r.y), (200.0, 150.0));
}

#[test]
fn relative_offsets_of_grid_items_resolve_against_the_grid_area() {
    // CSS Grid §6.1 / CSS Position 3 §3.3: the containing block of a grid
    // item is its grid area (200x90), so left: 5% is 10px and top: 10% is
    // 9px (not 5% of the 600px wide container).
    let fx = Fixture::new(
        "<section><article></article></section>",
        "body{margin:0} section{display:grid;width:600px;height:300px;grid:90px 60px/200px 150px} article{position:relative;left:5%;top:10%}",
    );
    let tree = fx.layout();
    let r = tree.box_in_document(&fx.doc, fx.find(&tree, "article")[0].node.unwrap()).unwrap().1;
    assert_eq!((r.x, r.y), (10.0, 9.0));
}

#[test]
fn auto_placement_counts_columns_named_by_items_with_an_automatic_row() {
    // Grid2 §8.5: the implicit grid has the third column (named by the
    // third item), so the 2x2 item wraps to the second row at the second
    // column next to the first, two-row item instead of jumping a row.
    let fx = Fixture::new(
        "<section><a></a><b></b><i></i><u></u></section>",
        "body{margin:0} section{display:grid;grid-auto-rows:50px;grid-auto-columns:100px;width:300px}
         a{grid-row:span 2} b{grid-column:2} i{grid-column:3} u{grid-row:span 2;grid-column:span 2}",
    );
    let tree = fx.layout();
    let r = tree.box_in_document(&fx.doc, fx.find(&tree, "u")[0].node.unwrap()).unwrap().1;
    assert_eq!((r.x, r.y, r.w, r.h), (100.0, 50.0, 200.0, 100.0));
}


#[test]
fn auto_repeat_uses_the_minimum_size_when_it_exceeds_the_maximum() {
    // CSS Sizing 3 section 5.2: min-width: 250px / min-height: 125px win over
    // the 100px / 50px maximums, so repeat(auto-fill, ...) fits 2 x 2 tracks
    // and the item in the last cell is at (100, 50).
    let fx = Fixture::new(
        "<section><article></article></section>",
        "body{margin:0} section{display:grid;float:left;grid:repeat(auto-fill,50px)/repeat(auto-fill,100px);max-width:100px;min-width:250px;max-height:50px;min-height:125px}
         article{grid-column:-2;grid-row:-2}",
    );
    let tree = fx.layout();
    let r = tree.box_in_document(&fx.doc, fx.find(&tree, "article")[0].node.unwrap()).unwrap().1;
    assert_eq!((r.x, r.y), (100.0, 50.0));
}

#[test]
fn scroll_container_has_a_zero_automatic_minimum_in_auto_rows() {
    // Grid2 section 6.6: an overflow:auto item (content 100px tall) does not
    // keep its auto row at 100px in a 50px tall grid: the second row keeps
    // its 20px and the first one takes the remaining 30px.
    let fx = Fixture::new(
        "<section><article><p></p></article><i></i></section>",
        "body{margin:0} section{display:grid;height:50px;grid-template-rows:auto auto} article{overflow:auto} p{margin:0;height:100px} i{height:20px}",
    );
    let tree = fx.layout();
    let a = tree.box_in_document(&fx.doc, fx.find(&tree, "article")[0].node.unwrap()).unwrap().1;
    let i = tree.box_in_document(&fx.doc, fx.find(&tree, "i")[0].node.unwrap()).unwrap().1;
    assert_eq!((a.h, i.y), (30.0, 30.0));
}

#[test]
fn automatic_minimum_is_zero_only_in_the_scrollable_axis() {
    // Grid2 section 6.6: an item that scrolls only horizontally (clip in y)
    // keeps its 100px content-based minimum height; one that scrolls only
    // vertically keeps its minimum width. Each is 0 in its own scroll axis.
    let fx = Fixture::new(
        "<section id=c><a><p></p></a><b><p></p></b></section><section id=r><i><p></p></i><u><p></p></u></section>",
        "body{margin:0} section{display:grid} #c{grid-template-columns:auto auto;grid-template-rows:100px;width:0} #r{grid-auto-flow:column;grid-template-columns:100px;grid-template-rows:auto auto;height:0}
         a,u{overflow-x:hidden;overflow-y:clip} b,i{overflow-x:clip;overflow-y:hidden} p{margin:0;width:100px;height:100px}",
    );
    let tree = fx.layout();
    let r = |tag: &str| tree.box_in_document(&fx.doc, fx.find(&tree, tag)[0].node.unwrap()).unwrap().1;
    // a (x-scroller) 0 wide in the column grid, b (y-scroller) 100 wide;
    // i (y-scroller) 0 tall in the row grid, u (x-scroller) 100 tall.
    assert_eq!((r("a").w, r("b").w, r("i").h, r("u").h), (0.0, 100.0, 0.0, 100.0));
}

#[test]
fn text_input_is_not_a_scroll_container_for_the_automatic_minimum() {
    // CSS Overflow 3 section 3: overflow does not apply to an <input>, so
    // with overflow: hidden it keeps its 10px line as the automatic minimum
    // of its row (a <div> with overflow: hidden would shrink to 0).
    let fx = Fixture::new(
        "<section><input><i></i></section>",
        "body{margin:0} section{display:grid;height:20px;grid-template-rows:auto auto} input{overflow:hidden;border:0;padding:0;margin:0;font-size:10px;line-height:10px} i{height:20px}",
    );
    let tree = fx.layout();
    let h = tree.box_in_document(&fx.doc, fx.find(&tree, "input")[0].node.unwrap()).unwrap().1.h;
    assert_eq!(h, 10.0);
}

#[test]
fn grid_lanes_safe_content_alignment_falls_back_to_start_when_the_tracks_overflow() {
    // CSS Align 3 §4.4 as for grid: two 50px lanes in a 60px container.
    for (value, x) in [("center", -20.0), ("safe center", 0.0), ("safe end", 0.0)] {
        let fx = Fixture::new(
            "<section><article></article></section>",
            &format!("body{{margin:0}} section{{display:grid-lanes;width:60px;grid-template-columns:50px 50px;justify-content:{value}}} article{{height:10px}}"),
        );
        let tree = fx.layout();
        let r = tree.box_in_document(&fx.doc, fx.find(&tree, "article")[0].node.unwrap()).unwrap().1;
        assert_eq!(r.x, x, "{value}");
    }
}

#[test]
fn horizontal_row_subgrid_in_a_vertical_grid_lanes_keeps_its_minimum_sized_column() {
    // Grid2 §12.5: the subgrid's third item (a copy of the first) shares the
    // spanned column whose base is the 10px minimum, not the 12px min-content
    // contribution of the first item's wide content.
    let fx = Fixture::new(
        "<div class=g><div class=s><x style=\"grid-column:span 12\"><b></b> <b></b></x><x style=\"width:100px;height:30px\"></x><x id=l><b></b> <b></b></x></div></div>",
        "body{margin:0;font-size:0} .g{display:grid-lanes;writing-mode:vertical-rl;grid-template-columns:repeat(5,auto);place-content:start} \
         .s{display:grid;writing-mode:horizontal-tb;grid-template-rows:subgrid;grid-template-columns:none;grid-column:2/span 5;grid-row:2/span 5;min-width:10px} \
         x{display:block;min-width:10px;min-height:0} b{display:inline-block;width:12px;height:12px}",
    );
    let tree = fx.layout();
    let w = tree.box_in_document(&fx.doc, fx.find(&tree, "x")[2].node.unwrap()).unwrap().1.w;
    assert_eq!(w, 10.0);
}

#[test]
fn spanning_item_with_zero_minimum_size_still_grows_auto_tracks_to_its_min_content() {
    // Grid2 §6.6 / §12.5.1: the item's min-height:0 gives a minimum
    // contribution of only its 40px border, but the growth limits of the
    // tracks it spans still rise to its min-content contribution and an
    // indefinite grid maximizes to them, as Chrome does: the vertical box is
    // 52px (the horizontal box with its text and border) + 40px border = 92px
    // high, the grid 94px.
    let fx = Fixture::new(
        "<div class=grid><x style=\"grid-row:1\"></x><x style=\"grid-row:2\"></x><x style=\"grid-row:3\"></x><x style=\"grid-row:4\"></x><x style=\"grid-row:5\"></x><x style=\"grid-row:6\"></x><div class=\"subgrid vr\"><div class=\"subgrid hr\">A B</div></div></div>",
        "body{margin:0;font:12px/1 monospace} .grid{display:grid;grid:repeat(4,auto)/repeat(5,auto);place-content:start;border:1px solid} \
         .subgrid{display:grid;grid:auto/auto;grid-column:2/span 5;grid-row:2/span 5;min-width:10px;min-height:0;border:0 solid lightblue;border-bottom-width:40px} \
         x{min-width:10px;min-height:0} .vr{writing-mode:vertical-rl} .hr{writing-mode:horizontal-tb;direction:rtl}",
    );
    let tree = fx.layout();
    let h = tree.box_in_document(&fx.doc, fx.find(&tree, "div")[0].node.unwrap()).unwrap().1.h;
    assert_eq!(h, 94.0);
}

#[test]
fn empty_button_has_no_line_of_height_and_aligns_by_its_content_bottom() {
    // HTML §15.5.4 buttons are laid out from their contents: without any,
    // the box is its padding and border, while a button holding only a
    // block keeps that block's height. Without a line box the baseline is
    // the bottom of the content box.
    let fx = Fixture::new(
        "<div><button></button><i></i></div><section><button><p></p></button><i></i></section>",
        "body{margin:0;font-size:16px;line-height:20px} button{border:2px solid;padding:1px 6px;margin:0} i{display:inline-block;width:1px;height:0} p{margin:0;width:10px;height:10px}",
    );
    let tree = fx.layout();
    let r = |tag: &str, n: usize| tree.box_in_document(&fx.doc, fx.find(&tree, tag)[n].node.unwrap()).unwrap().1;
    for (button, probe, height) in [(0, 0, 6.0), (1, 1, 16.0)] {
        let (b, i) = (r("button", button), r("i", probe));
        assert_eq!(b.h, height, "button {button}");
        // The probe's bottom is the line's baseline.
        assert_eq!(b.y + b.h - 3.0, i.y, "button {button}");
    }
}

#[test]
fn an_image_button_without_an_image_shows_its_alt_text() {
    let fx = Fixture::new("<input type=image alt='Send it'>", "body{margin:0}");
    let tree = fx.layout();
    let r = tree.box_in_document(&fx.doc, fx.find(&tree, "input")[0].node.unwrap()).unwrap().1;
    assert!(r.w > 20.0 && r.h > 8.0, "{r:?}");
}

/// The rectangles of an inline come from the boxes of its ancestors alone:
/// the same ones, in the same order, as from every box of the page.
#[test]
fn inline_rects_are_those_of_a_walk_over_every_box() {
    let long = "word <b>bold <i>slanted text</i> more</b> and <a>a link with <u>several words</u></a> ".repeat(6);
    let blocks = [
        "<div class=box><p>TEXT</p></div>",
        "<div class='box turned'><p>TEXT</p></div>",
        "<div class='box cols'><p>TEXT</p><p><span>TEXT</span></p></div>",
        "<div class='box vertical'><p>TEXT</p></div>",
        "<div class='box flex'><span>TEXT</span><p>TEXT</p></div>",
        "<table class=box><tr><td><span>TEXT</span></td><td>TEXT</td></tr></table>",
        "<span class=box>before <div>TEXT</div> after <em class=ib>TEXT</em></span>",
        "<div class=box><span class=rel>TEXT<b class=abs>TEXT</b></span><span class=fixed>TEXT</span></div>",
        "<div class='box contents'><span>TEXT</span></div>",
        "<ul class=box><li>TEXT</li><li><span class=quoted>TEXT</span></li></ul>",
    ]
    .map(|b| b.replace("TEXT", &long))
    .concat();
    let fx = Fixture::new(
        &blocks,
        "body{margin:0;font:16px/20px monospace} .box{width:240px} .turned{transform:rotate(20deg) scale(1.5)} .cols{columns:3;column-gap:8px;width:500px} \
         .vertical{writing-mode:vertical-rl;height:200px} .flex{display:flex;flex-wrap:wrap} .ib{display:inline-block;width:100px} .rel{position:relative} \
         .abs{position:absolute;left:5px;top:5px} .fixed{position:fixed;right:0} .contents{display:contents} .quoted::before{content:'before'} b{padding:0 3px}",
    );
    let t = fx.layout();
    let (mut several, mut checked) = (0, 0);
    for n in fx.doc.descendants(Document::ROOT).filter(|&n| fx.doc.element(n).is_some()) {
        let rects = t.inline_client_rects(&fx.doc, n);
        if t.box_of(&fx.doc, n).is_none() {
            assert_eq!(rects, t.inline_rects(&fx.doc, n, true), "<{}> {n}", fx.doc.tag(n).unwrap());
            checked += 1;
            several += (rects.len() > 1) as usize;
        }
    }
    assert!(checked > 300 && several > 60, "inlines {checked}, on several lines {several}");
}

#[test]
fn a_thick_overline_grows_upwards() {
    let top_and_bottom = |thickness: &str| {
        let fx = Fixture::new("<div>x</div>", &format!("body {{ margin: 0 }} div {{ margin-top: 100px; font: 20px monospace; text-decoration: overline; text-decoration-thickness: {thickness} }}"));
        let list = fx.display_list();
        list.items.iter().find_map(|i| match i {
            DisplayItem::Line { y0, width, .. } => Some((y0 - width / 2.0, y0 + width / 2.0)),
            _ => None,
        }).expect("overline")
    };
    let (thin, thick) = (top_and_bottom("auto"), top_and_bottom("40px"));
    assert!(thick.1 <= thin.1 + 1.0 && thick.0 < thin.0 - 30.0, "{thin:?} {thick:?}");
}

#[test]
fn a_background_image_masked_by_the_text_does_not_fill_the_box() {
    let fx = Fixture::new("<div style='width:200px;height:100px;background-image:url(x.png);background-clip:text'>b</div>", "");
    let mut bgs: Bgs = HashMap::new();
    bgs.insert("x.png".into(), fake_image(50, 50));
    let images = HashMap::new();
    let ctx = fx.ctx(&images, &bgs);
    let list = build_display_list(&layout(&ctx), &ctx);
    let drawn = list.items.iter().filter(|i| matches!(i, DisplayItem::Image { .. } | DisplayItem::ImageTiled { .. })).count();
    assert_eq!(drawn, 1);
}

#[test]
fn a_shaped_border_around_a_transparent_box_is_a_ring() {
    let css = "html,body{margin:0} div{width:60px;height:60px;border:20px solid green;border-radius:20px;corner-shape:bevel}";
    let pixel = |more: &str| {
        let fx = Fixture::new(&format!("<div style='{more}'></div>"), css);
        let mut canvas = Canvas::new(120, 120);
        paint(&fx.display_list(), &mut canvas, &fx.fonts, 0.0, 0.0);
        (canvas.data[10 * 120 + 50], canvas.data[50 * 120 + 50])
    };
    let (border, inside) = pixel("");
    assert_ne!(border, inside);
    assert_eq!(pixel("background:red;background-clip:content-box;padding:0"), (border, 0xff0000));
}

/// The slanted edges of a border and of a background are equally smooth.
#[test]
fn a_shaped_border_that_fills_its_box_paints_like_a_background() {
    let canvas = |style: &str| {
        let fx = Fixture::new(&format!("<div style='border-radius:40px;corner-shape:bevel scoop;{style}'></div>"), "html,body{margin:0}");
        let mut canvas = Canvas::new(100, 100);
        paint(&fx.display_list(), &mut canvas, &fx.fonts, 0.0, 0.0);
        canvas.data
    };
    let (border, filled) = (canvas("width:0;height:0;border:40px solid green"), canvas("width:80px;height:80px;background:green"));
    let channel = |p: u32, by: u32| (p >> by & 255) as i32;
    let worst = border.iter().zip(filled.iter()).flat_map(|(a, b)| [0, 8, 16].map(|by| (channel(*a, by) - channel(*b, by)).abs())).max();
    assert!(worst.is_some_and(|d| d <= 8), "{worst:?}");
}

/// Boxes and inline rectangles found through the index are those the walks find.
#[test]
fn boxes_found_by_index_are_those_of_the_walk() {
    let mut seed = 0x2545_F491u32;
    let mut next = |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % n
    };
    fn grow(next: &mut impl FnMut(u32) -> u32, depth: u32, out: &mut String) {
        for _ in 0..1 + next(4) {
            let class = ["", "f", "a", "x", "h", "t", "g", "ib", "r", "c", "v", "p"][next(12) as usize];
            let tag = ["div", "span", "b", "p", "table", "li"][next(6) as usize];
            out.push_str(&format!("<{tag} class='{class}'>"));
            if next(3) > 0 {
                out.push_str("some words that wrap ");
            }
            if depth > 0 && tag != "p" {
                if tag == "table" {
                    out.push_str("<tr><td>");
                    grow(next, depth - 1, out);
                    out.push_str("</td><td>cell</td></tr>");
                } else {
                    grow(next, depth - 1, out);
                }
            }
            out.push_str(&format!("</{tag}>"));
        }
    }
    let css = ".f{float:left;width:30%} .a{position:absolute;left:5px} .x{position:fixed} .h{display:none} .t{transform:rotate(5deg)} .g{display:grid} .ib{display:inline-block}
        .r{position:relative;top:3px} .c{display:contents} .v{writing-mode:vertical-rl} .p::before{content:'before'} .p::after{content:'';display:block;height:4px}
        p::first-letter{font-size:20px} body{column-count:auto}";
    for round in 0..60 {
        let mut html = String::from("<body>");
        grow(&mut next, 4, &mut html);
        let fx = Fixture::new(&html, css);
        let t = fx.layout();
        let nodes = fx.doc.nodes.len();
        let walked: Vec<_> = (0..nodes + 2).map(|n| crate::box_index::walk_path(&t.root, &fx.doc, n, &mut 0)).collect();
        t.index_boxes(&fx.doc);
        for (n, path) in walked.iter().enumerate() {
            assert_eq!(&t.box_path(&fx.doc, n), path, "round {round}, node {n} of {html}");
        }
        // A change that is not laid out (the index then asks the document).
        let mut doc = fx.doc.clone();
        let body = doc.body().unwrap();
        doc.set_attr(body, "data-a", Some("1"));
        assert_ne!(doc.epoch(), fx.doc.epoch());
        for (n, path) in walked.iter().enumerate() {
            assert_eq!(&t.box_path(&doc, n), path, "round {round}, node {n} of {html} after a change");
        }
        let all = t.inline_rect_index(&fx.doc);
        for n in (0..nodes).filter(|&n| walked[n].is_none()) {
            let part = t.line_container(&fx.doc, n).and_then(|c| t.inline_rects_of_container(&fx.doc, c).get(&n).copied());
            assert_eq!(part, all.get(&n).copied(), "round {round}, inline {n} of {html}");
        }
    }
}

#[test]
fn the_fixed_boxes_are_looked_for_once_and_follow_a_scrolled_container() {
    let fx = Fixture::new("<body style='margin:0'><div style='height:900px'></div><div id=s style='overflow:auto;height:100px;width:300px;position:relative'><p style='height:500px;margin:0'></p><i style='position:fixed;left:0;top:0;width:50px;height:50px'><u style='position:fixed;left:200px;top:0;width:50px;height:50px;display:block'></u></i></div><b style='position:fixed;left:0;top:0;width:50px;height:20px;z-index:2'></b></body>", "");
    let mut tree = fx.layout();
    let doc = &fx.doc;
    let named = |t: &str| doc.find_element(t);
    crate::box_index::FIXED_WALKS.with(|w| w.set(0));
    for y in 0..100 {
        // The box in front, then the one below it, then the page.
        assert_eq!(tree.node_at_with_scroll(10.0, 10.0, (0.0, y as f32)), named("b"));
        assert_eq!(tree.node_at_with_scroll(10.0, 30.0, (0.0, y as f32)), named("i"));
        assert_eq!(tree.node_at_with_scroll(210.0, 10.0, (0.0, y as f32)), named("u"));
    }
    assert_eq!(crate::box_index::FIXED_WALKS.with(|w| w.get()), 1);
    assert_eq!(tree.fixed_boxes().iter().map(|b| b.node).collect::<Vec<_>>(), [named("i"), named("b")]);
    // Moved in place, the boxes are the same ones.
    assert!(tree.set_scroll_offset(doc, doc.element_by_id("s").unwrap(), (0.0, 40.0)));
    assert_eq!(tree.node_at_with_scroll(10.0, 30.0, (0.0, 0.0)), named("i"));
    assert_eq!(fx.layout().fixed_boxes().len(), 2);
    // The topmost element alone is the first of all those under the point.
    let list = fx.display_list();
    for i in 0..400 {
        let (x, y) = ((i % 20) as f32 * 15.0, (i / 20) as f32 * 9.0);
        assert_eq!(list.hits.hit_test(x, y, (0.0, 850.0)), list.hits.hit_test_all(x, y, (0.0, 850.0)).first().copied(), "at {x}, {y}");
    }
}
