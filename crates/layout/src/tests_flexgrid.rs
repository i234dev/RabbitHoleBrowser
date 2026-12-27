//! Flexbox and grid layout tests. Properties the cascade may not parse yet
//! are set directly on the computed styles via `patch`.

use crate::tree::{BoxKind, LayoutBox};
use crate::{layout, LayoutContext, LayoutTree};
use rabbithole_css::{parse_stylesheet, MediaEnv};
use rabbithole_dom::Document;
use rabbithole_gfx::FontContext;
use rabbithole_style::{
    style_tree, ComputedStyle, ContentDistribution, FlexDirection, FlexWrap, GridAutoFlow, GridLine, ItemAlign, Length, StyledTree,
    TrackListItem, TrackSize,
};
use std::collections::HashMap;
use std::rc::Rc;

struct Fx {
    doc: Document,
    styles: StyledTree,
    fonts: FontContext,
}

impl Fx {
    fn new(html: &str, css: &str) -> Fx {
        let doc = rabbithole_html::parse(html);
        let sheets = vec![parse_stylesheet(css)];
        let env = MediaEnv {
            width: 800.0,
            height: 600.0,
            screen: true,
            scripting: true,
        };
        let styles = style_tree(&doc, &sheets, &env);
        Fx {
            doc,
            styles,
            fonts: FontContext::new(),
        }
    }

    /// Mutate the computed style of the element with `id`.
    fn patch(&mut self, id: &str, f: impl FnOnce(&mut ComputedStyle)) {
        let node = self.doc.element_by_id(id).unwrap_or_else(|| panic!("no element #{id}"));
        let slot = self.styles.styles[node].as_mut().expect("styled");
        f(Rc::make_mut(slot));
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
            scroll_offsets: &scrolls,
            page_scroll: (0.0, 0.0),
            viewport_width: 800.0,
            viewport_height: 600.0,
        };
        layout(&ctx)
    }

    fn by_id<'t>(&self, tree: &'t LayoutTree, id: &str) -> &'t LayoutBox {
        let node = self.doc.element_by_id(id).unwrap_or_else(|| panic!("no element #{id}"));
        fn walk<'t>(b: &'t LayoutBox, node: usize) -> Option<&'t LayoutBox> {
            if b.node == Some(node) && b.kind != BoxKind::Text {
                return Some(b);
            }
            b.children.iter().find_map(|c| walk(c, node))
        }
        walk(&tree.root, node).unwrap_or_else(|| panic!("no box for #{id}"))
    }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.6
}

macro_rules! assert_near {
    ($a:expr, $b:expr) => {
        let (a, b) = ($a, $b);
        assert!(near(a, b), "expected {} ≈ {} ({})", a, b, stringify!($a));
    };
}

fn px(v: f32) -> TrackListItem {
    TrackListItem::Track {
        names: vec![],
        size: TrackSize::Length(Length::Px(v)),
    }
}
fn fr(v: f32) -> TrackListItem {
    TrackListItem::Track {
        names: vec![],
        size: TrackSize::Fr(v),
    }
}
fn tr(size: TrackSize) -> TrackListItem {
    TrackListItem::Track { names: vec![], size }
}

const FLEX3: &str = "<div id=c><div id=a>A</div><div id=b>B</div><div id=d>D</div></div>";
const FLEX_CSS: &str = "#c { display: flex; width: 600px; } #c > div { height: 20px; width: 0 }";

fn grow_all(fx: &mut Fx, ids: &[&str], g: f32) {
    for id in ids {
        fx.patch(id, |s| s.flex_grow = g);
    }
}

// ------------------------------------------------------------------ flexbox

#[test]
fn flex_equal_share() {
    let mut fx = Fx::new(FLEX3, FLEX_CSS);
    grow_all(&mut fx, &["a", "b", "d"], 1.0);
    let t = fx.layout();
    let (a, b, d) = (fx.by_id(&t, "a"), fx.by_id(&t, "b"), fx.by_id(&t, "d"));
    assert_near!(a.rect.w, 200.0);
    assert_near!(b.rect.w, 200.0);
    assert_near!(d.rect.w, 200.0);
    assert_near!(b.rect.x, a.rect.x + 200.0);
    assert_near!(d.rect.x, a.rect.x + 400.0);
    assert_near!(a.rect.y, b.rect.y);
}

#[test]
fn flex_grow_1_vs_2() {
    let mut fx = Fx::new("<div id=c><div id=a>A</div><div id=b>B</div></div>", "#c { display: flex; width: 600px } #c > div { width: 0 }");
    fx.patch("a", |s| s.flex_grow = 1.0);
    fx.patch("b", |s| s.flex_grow = 2.0);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.w, 200.0);
    assert_near!(fx.by_id(&t, "b").rect.w, 400.0);
}

#[test]
fn flex_shrink_proportional() {
    let mut fx = Fx::new("<div id=c><div id=a></div><div id=b></div></div>", "#c { display: flex; width: 600px } #a { width: 400px; height: 10px } #b { width: 400px; height: 10px }");
    fx.patch("a", |s| s.min_width = Length::Px(0.0));
    fx.patch("b", |s| s.min_width = Length::Px(0.0));
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.w, 300.0);
    assert_near!(fx.by_id(&t, "b").rect.w, 300.0);
    // shrink factor 3 vs 1: deficit 200 split 150 / 50
    fx.patch("a", |s| s.flex_shrink = 3.0);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.w, 250.0);
    assert_near!(fx.by_id(&t, "b").rect.w, 350.0);
}

#[test]
fn flex_wrap_two_lines() {
    let mut fx = Fx::new(FLEX3, "#c { display: flex; width: 300px } #c > div { width: 150px; height: 20px }");
    fx.patch("c", |s| s.flex_wrap = FlexWrap::Wrap);
    let t = fx.layout();
    let (a, b, d) = (fx.by_id(&t, "a"), fx.by_id(&t, "b"), fx.by_id(&t, "d"));
    assert_near!(a.rect.y, b.rect.y);
    assert_near!(d.rect.y, a.rect.y + 20.0);
    assert_near!(d.rect.x, a.rect.x);
    assert_near!(fx.by_id(&t, "c").rect.h, 40.0);
}

#[test]
fn flex_justify_content() {
    let html = "<div id=c><div id=a>A</div><div id=b>B</div></div>";
    let css = "#c { display: flex; width: 600px } #c > div { width: 100px; height: 10px }";
    let mut fx = Fx::new(html, css);
    fx.patch("c", |s| s.justify_content = ContentDistribution::SpaceBetween);
    let t = fx.layout();
    let cx = fx.by_id(&t, "c").content_rect.x;
    assert_near!(fx.by_id(&t, "a").rect.x, cx);
    assert_near!(fx.by_id(&t, "b").rect.x, cx + 500.0);

    fx.patch("c", |s| s.justify_content = ContentDistribution::Center);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.x, cx + 200.0);
    assert_near!(fx.by_id(&t, "b").rect.x, cx + 300.0);

    fx.patch("c", |s| s.justify_content = ContentDistribution::SpaceEvenly);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.x, cx + 400.0 / 3.0);
    assert_near!(fx.by_id(&t, "b").rect.x, cx + 800.0 / 3.0 + 100.0);

    fx.patch("c", |s| s.justify_content = ContentDistribution::FlexEnd);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "b").rect.x, cx + 500.0);
}

#[test]
fn flex_align_items() {
    let html = "<div id=c><div id=a>A</div></div>";
    let css = "#c { display: flex; width: 600px; height: 200px } #a { width: 100px; height: 50px }";
    let mut fx = Fx::new(html, css);
    fx.patch("c", |s| s.align_items = ItemAlign::Center);
    let t = fx.layout();
    let cy = fx.by_id(&t, "c").content_rect.y;
    assert_near!(fx.by_id(&t, "a").rect.y, cy + 75.0);
    fx.patch("c", |s| s.align_items = ItemAlign::FlexEnd);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.y, cy + 150.0);
    // stretch with auto height
    let mut fx = Fx::new(html, "#c { display: flex; width: 600px; height: 200px } #a { width: 100px }");
    fx.patch("c", |s| s.align_items = ItemAlign::Stretch);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.h, 200.0);
}

#[test]
fn flex_column_splits_height() {
    let mut fx = Fx::new(FLEX3, "#c { display: flex; width: 600px; height: 300px }");
    fx.patch("c", |s| s.flex_direction = FlexDirection::Column);
    grow_all(&mut fx, &["a", "b", "d"], 1.0);
    let t = fx.layout();
    let (a, b, d) = (fx.by_id(&t, "a"), fx.by_id(&t, "b"), fx.by_id(&t, "d"));
    assert_near!(a.rect.h, 100.0);
    assert_near!(b.rect.h, 100.0);
    assert_near!(d.rect.h, 100.0);
    assert_near!(b.rect.y, a.rect.y + 100.0);
    assert_near!(d.rect.y, a.rect.y + 200.0);
    // Column items stretch to the container width.
    assert_near!(a.rect.w, 600.0);
}

#[test]
fn flex_column_reverse() {
    let mut fx = Fx::new(FLEX3, "#c { display: flex; width: 600px; height: 300px } #c > div { height: 50px }");
    fx.patch("c", |s| s.flex_direction = FlexDirection::ColumnReverse);
    let t = fx.layout();
    let (a, d) = (fx.by_id(&t, "a"), fx.by_id(&t, "d"));
    let cb = fx.by_id(&t, "c").content_rect.bottom();
    assert_near!(a.rect.bottom(), cb);
    assert!(d.rect.y < a.rect.y);
}

#[test]
fn flex_order() {
    let mut fx = Fx::new(FLEX3, "#c { display: flex; width: 600px } #c > div { width: 100px; height: 20px }");
    fx.patch("b", |s| s.order = -1);
    let t = fx.layout();
    assert!(fx.by_id(&t, "b").rect.x < fx.by_id(&t, "a").rect.x);
    assert!(fx.by_id(&t, "a").rect.x < fx.by_id(&t, "d").rect.x);
}

#[test]
fn flex_auto_margin() {
    let html = "<div id=c><div id=a>A</div><div id=b>B</div></div>";
    let css = "#c { display: flex; width: 600px } #c > div { width: 100px; height: 10px } #b { margin-left: auto }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    let c = fx.by_id(&t, "c");
    assert_near!(fx.by_id(&t, "b").rect.right(), c.content_rect.right());
    assert_near!(fx.by_id(&t, "a").rect.x, c.content_rect.x);
}

#[test]
fn flex_gap() {
    let html = "<div id=c><div id=a>A</div><div id=b>B</div></div>";
    let css = "#c { display: flex; width: 600px } #c > div { width: 100px; height: 10px }";
    let mut fx = Fx::new(html, css);
    fx.patch("c", |s| s.column_gap = Length::Px(20.0));
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "b").rect.x, fx.by_id(&t, "a").rect.x + 120.0);
}

#[test]
fn flex_nested() {
    let html = "<div id=outer><div id=left>L</div><div id=inner><div id=i1>1</div><div id=i2>2</div></div></div>";
    let css = "#outer { display: flex; width: 600px } #left { width: 200px; height: 10px } #inner { display: flex } #inner > div { height: 10px; width: 0 }";
    let mut fx = Fx::new(html, css);
    fx.patch("inner", |s| s.flex_grow = 1.0);
    fx.patch("i1", |s| s.flex_grow = 1.0);
    fx.patch("i2", |s| s.flex_grow = 1.0);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "inner").rect.w, 400.0);
    assert_near!(fx.by_id(&t, "i1").rect.w, 200.0);
    assert_near!(fx.by_id(&t, "i2").rect.w, 200.0);
    assert_near!(fx.by_id(&t, "i2").rect.x, fx.by_id(&t, "left").rect.x + 400.0);
}

#[test]
fn flex_min_width_auto() {
    let html = "<div id=c><div id=a>Supercalifragilisticexpialidocious</div><div id=b>B</div></div>";
    let css = "#c { display: flex; width: 120px } #c > div { height: 10px }";
    let mut fx = Fx::new(html, css);
    fx.patch("a", |s| s.min_width = Length::Auto);
    fx.patch("b", |s| s.min_width = Length::Px(0.0));
    let t = fx.layout();
    // The long word cannot shrink the item below its min-content width.
    let a = fx.by_id(&t, "a");
    assert!(a.rect.w > 120.0, "a.w = {}", a.rect.w);
    let mut fx2 = Fx::new(html, css);
    fx2.patch("a", |s| s.min_width = Length::Px(0.0));
    fx2.patch("b", |s| s.min_width = Length::Px(0.0));
    let t2 = fx2.layout();
    let (a2, b2) = (fx2.by_id(&t2, "a"), fx2.by_id(&t2, "b"));
    assert!(a2.rect.w < 120.0, "a.w = {}", a2.rect.w);
    assert_near!(a2.rect.w + b2.rect.w, 120.0);
}

#[test]
fn flex_align_self() {
    let html = "<div id=c><div id=a>A</div><div id=b>B</div></div>";
    let css = "#c { display: flex; width: 600px; height: 100px } #c > div { width: 50px; height: 20px }";
    let mut fx = Fx::new(html, css);
    fx.patch("b", |s| s.align_self = ItemAlign::FlexEnd);
    let t = fx.layout();
    let cy = fx.by_id(&t, "c").content_rect.y;
    assert_near!(fx.by_id(&t, "a").rect.y, cy);
    assert_near!(fx.by_id(&t, "b").rect.y, cy + 80.0);
}

#[test]
fn flex_percentage_width() {
    let html = "<div id=c><div id=a>A</div><div id=b>B</div></div>";
    let css = "#c { display: flex; width: 600px } #a { width: 50%; height: 10px } #b { width: 25%; height: 10px }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.w, 300.0);
    assert_near!(fx.by_id(&t, "b").rect.w, 150.0);
}

#[test]
fn flex_baseline_alignment() {
    let html = "<div id=c><div id=a>A</div><div id=b>B</div></div>";
    let css = "#c { display: flex; width: 600px } #a { font-size: 40px } #b { font-size: 12px }";
    let mut fx = Fx::new(html, css);
    fx.patch("c", |s| s.align_items = ItemAlign::Baseline);
    let t = fx.layout();
    let ba = fx.by_id(&t, "a").first_baseline().unwrap();
    let bb = fx.by_id(&t, "b").first_baseline().unwrap();
    assert_near!(ba, bb);
    assert!(fx.by_id(&t, "b").rect.y > fx.by_id(&t, "a").rect.y);
}

#[test]
fn flex_inline_flex_shrinks_to_fit() {
    let html = "<div><span id=c><span id=a>A</span><span id=b>B</span></span></div>";
    let css = "#c { display: inline-flex } #c > span { width: 40px; height: 10px; display: block }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "c").rect.w, 80.0);
}

// --------------------------------------------------------------------- grid

fn grid3(html: &str, css: &str) -> Fx {
    let mut fx = Fx::new(html, css);
    fx.patch("g", |s| s.grid_template_columns = vec![px(100.0), fr(1.0), fr(2.0)]);
    fx
}

#[test]
fn grid_fixed_and_fr_columns() {
    let fx = grid3("<div id=g><div id=a>A</div><div id=b>B</div><div id=c>C</div></div>", "#g { display: grid; width: 700px } #g > div { height: 10px }");
    let t = fx.layout();
    let (a, b, c) = (fx.by_id(&t, "a"), fx.by_id(&t, "b"), fx.by_id(&t, "c"));
    assert_near!(a.rect.w, 100.0);
    assert_near!(b.rect.w, 200.0);
    assert_near!(c.rect.w, 400.0);
    assert_near!(b.rect.x, a.rect.x + 100.0);
    assert_near!(c.rect.x, a.rect.x + 300.0);
    assert_near!(a.rect.y, c.rect.y);
}

#[test]
fn grid_repeat_auto_placement() {
    let html = "<div id=g><div id=i1>1</div><div>2</div><div>3</div><div id=i4>4</div><div>5</div><div>6</div><div id=i7>7</div></div>";
    let mut fx = Fx::new(html, "#g { display: grid; width: 600px } #g > div { height: 20px }");
    fx.patch("g", |s| {
        s.grid_template_columns = vec![TrackListItem::Repeat {
            count: Some(3),
            auto_fit: false,
            tracks: vec![fr(1.0)],
        }]
    });
    let t = fx.layout();
    let (i1, i4, i7) = (fx.by_id(&t, "i1"), fx.by_id(&t, "i4"), fx.by_id(&t, "i7"));
    assert_near!(i1.rect.w, 200.0);
    assert_near!(i4.rect.y, i1.rect.y + 20.0);
    assert_near!(i7.rect.y, i1.rect.y + 40.0);
    assert_near!(i4.rect.x, i1.rect.x);
    assert_near!(fx.by_id(&t, "g").rect.h, 60.0);
}

#[test]
fn grid_template_areas() {
    let html = "<div id=g><div id=main>M</div><div id=head>H</div><div id=nav>N</div></div>";
    let css = "#g { display: grid; width: 600px } #g > div { height: 30px }";
    let mut fx = Fx::new(html, css);
    fx.patch("g", |s| {
        s.grid_template_columns = vec![px(100.0), fr(1.0)];
        s.grid_template_areas = vec![vec!["head".into(), "head".into()], vec!["nav".into(), "main".into()]];
    });
    for id in ["head", "nav", "main"] {
        fx.patch(id, |s| {
            s.grid_row_start = GridLine::Named(id.into(), false);
            s.grid_row_end = GridLine::Named(id.into(), false);
            s.grid_column_start = GridLine::Named(id.into(), false);
            s.grid_column_end = GridLine::Named(id.into(), false);
        });
    }
    let t = fx.layout();
    let (g, head, nav, main) = (fx.by_id(&t, "g"), fx.by_id(&t, "head"), fx.by_id(&t, "nav"), fx.by_id(&t, "main"));
    assert_near!(head.rect.w, 600.0);
    assert_near!(head.rect.y, g.content_rect.y);
    assert_near!(nav.rect.w, 100.0);
    assert_near!(nav.rect.y, g.content_rect.y + 30.0);
    assert_near!(main.rect.x, g.content_rect.x + 100.0);
    assert_near!(main.rect.w, 500.0);
    assert_near!(main.rect.y, nav.rect.y);
}

#[test]
fn grid_explicit_span_and_negative_lines() {
    let html = "<div id=g><div id=a>A</div><div id=b>B</div><div id=c>C</div></div>";
    let mut fx = grid3(html, "#g { display: grid; width: 700px } #g > div { height: 10px }");
    fx.patch("a", |s| {
        s.grid_column_start = GridLine::Line(1);
        s.grid_column_end = GridLine::Line(3);
    });
    fx.patch("c", |s| {
        s.grid_column_start = GridLine::Line(1);
        s.grid_column_end = GridLine::Line(-1);
    });
    let t = fx.layout();
    let (a, b, c) = (fx.by_id(&t, "a"), fx.by_id(&t, "b"), fx.by_id(&t, "c"));
    assert_near!(a.rect.w, 300.0);
    assert_near!(b.rect.x, a.rect.x + 300.0);
    assert_near!(b.rect.w, 400.0);
    assert_near!(c.rect.w, 700.0);
    assert_near!(c.rect.y, a.rect.y + 10.0);
}

#[test]
fn grid_span_auto_placement() {
    let html = "<div id=g><div id=a>A</div><div id=b>B</div><div id=c>C</div></div>";
    let mut fx = Fx::new(html, "#g { display: grid; width: 600px } #g > div { height: 10px }");
    fx.patch("g", |s| s.grid_template_columns = vec![fr(1.0), fr(1.0), fr(1.0)]);
    fx.patch("b", |s| {
        s.grid_column_start = GridLine::Span(2);
    });
    let t = fx.layout();
    let (a, b, c) = (fx.by_id(&t, "a"), fx.by_id(&t, "b"), fx.by_id(&t, "c"));
    assert_near!(a.rect.w, 200.0);
    assert_near!(b.rect.w, 400.0);
    assert_near!(b.rect.x, a.rect.x + 200.0);
    assert_near!(c.rect.y, a.rect.y + 10.0);
    assert_near!(c.rect.x, a.rect.x);
}

#[test]
fn grid_auto_fill_minmax() {
    let html = "<div id=g><div id=a>A</div><div>B</div><div>C</div><div>D</div><div id=e>E</div></div>";
    let mut fx = Fx::new(html, "#g { display: grid; width: 450px } #g > div { height: 10px }");
    fx.patch("g", |s| {
        s.grid_template_columns = vec![TrackListItem::Repeat {
            count: None,
            auto_fit: false,
            tracks: vec![tr(TrackSize::MinMax(
                Box::new(TrackSize::Length(Length::Px(100.0))),
                Box::new(TrackSize::Fr(1.0)),
            ))],
        }]
    });
    let t = fx.layout();
    let (a, e) = (fx.by_id(&t, "a"), fx.by_id(&t, "e"));
    assert_near!(a.rect.w, 112.5);
    assert_near!(e.rect.y, a.rect.y + 10.0);
    assert_near!(e.rect.x, a.rect.x);
}

#[test]
fn grid_auto_fit_collapses_empty_tracks() {
    let html = "<div id=g><div id=a>A</div><div id=b>B</div></div>";
    let mut fx = Fx::new(html, "#g { display: grid; width: 450px } #g > div { height: 10px }");
    fx.patch("g", |s| {
        s.grid_template_columns = vec![TrackListItem::Repeat {
            count: None,
            auto_fit: true,
            tracks: vec![tr(TrackSize::MinMax(
                Box::new(TrackSize::Length(Length::Px(100.0))),
                Box::new(TrackSize::Fr(1.0)),
            ))],
        }]
    });
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.w, 225.0);
    assert_near!(fx.by_id(&t, "b").rect.w, 225.0);
}

#[test]
fn grid_gaps() {
    let html = "<div id=g><div id=a>A</div><div id=b>B</div><div id=c>C</div></div>";
    let mut fx = Fx::new(html, "#g { display: grid; width: 500px } #g > div { height: 10px }");
    fx.patch("g", |s| {
        s.grid_template_columns = vec![fr(1.0), fr(1.0)];
        s.column_gap = Length::Px(20.0);
        s.row_gap = Length::Px(30.0);
    });
    let t = fx.layout();
    let (a, b, c) = (fx.by_id(&t, "a"), fx.by_id(&t, "b"), fx.by_id(&t, "c"));
    assert_near!(a.rect.w, 240.0);
    assert_near!(b.rect.x, a.rect.x + 260.0);
    assert_near!(c.rect.y, a.rect.y + 40.0);
    assert_near!(fx.by_id(&t, "g").rect.h, 50.0);
}

#[test]
fn grid_auto_rows_implicit() {
    let html = "<div id=g><div id=a>A</div><div>B</div><div id=c>C</div><div>D</div></div>";
    let mut fx = Fx::new(html, "#g { display: grid; width: 400px }");
    fx.patch("g", |s| {
        s.grid_template_columns = vec![fr(1.0), fr(1.0)];
        s.grid_auto_rows = vec![TrackSize::Length(Length::Px(50.0))];
    });
    let t = fx.layout();
    let (a, c) = (fx.by_id(&t, "a"), fx.by_id(&t, "c"));
    assert_near!(a.rect.h, 50.0);
    assert_near!(c.rect.y, a.rect.y + 50.0);
    assert_near!(fx.by_id(&t, "g").rect.h, 100.0);
}

#[test]
fn grid_align_items_center() {
    let html = "<div id=g><div id=a>A</div><div id=b>B</div></div>";
    let mut fx = Fx::new(html, "#g { display: grid; width: 400px } #a { height: 100px } #b { height: 20px }");
    fx.patch("g", |s| {
        s.grid_template_columns = vec![fr(1.0), fr(1.0)];
        s.align_items = ItemAlign::Center;
    });
    let t = fx.layout();
    let (a, b) = (fx.by_id(&t, "a"), fx.by_id(&t, "b"));
    assert_near!(b.rect.y, a.rect.y + 40.0);
    // justify-self end
    fx.patch("b", |s| {
        s.justify_self = ItemAlign::FlexEnd;
        s.width = Length::Px(50.0);
    });
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "b").rect.right(), fx.by_id(&t, "g").content_rect.right());
}

#[test]
fn grid_dense_packing() {
    let html = "<div id=g><div id=a>A</div><div id=b>B</div><div id=c>C</div></div>";
    let css = "#g { display: grid; width: 600px } #g > div { height: 10px }";
    let mk = |dense: bool| {
        let mut fx = Fx::new(html, css);
        fx.patch("g", |s| {
            s.grid_template_columns = vec![fr(1.0), fr(1.0), fr(1.0)];
            s.grid_auto_flow = if dense { GridAutoFlow::RowDense } else { GridAutoFlow::Row };
        });
        fx.patch("a", |s| s.grid_column_start = GridLine::Span(2));
        fx.patch("b", |s| s.grid_column_start = GridLine::Span(2));
        fx
    };
    let fx = mk(false);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "c").rect.y, fx.by_id(&t, "b").rect.y);
    let fx = mk(true);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "c").rect.y, fx.by_id(&t, "a").rect.y);
    assert_near!(fx.by_id(&t, "c").rect.x, fx.by_id(&t, "a").rect.x + 400.0);
}

#[test]
fn grid_justify_content_center() {
    let html = "<div id=g><div id=a>A</div><div id=b>B</div></div>";
    let mut fx = Fx::new(html, "#g { display: grid; width: 500px } #g > div { height: 10px }");
    fx.patch("g", |s| {
        s.grid_template_columns = vec![px(100.0), px(100.0)];
        s.justify_content = ContentDistribution::Center;
    });
    let t = fx.layout();
    let g = fx.by_id(&t, "g");
    assert_near!(fx.by_id(&t, "a").rect.x, g.content_rect.x + 150.0);
    assert_near!(fx.by_id(&t, "b").rect.x, g.content_rect.x + 250.0);
}

#[test]
fn grid_intrinsic_tracks() {
    let html = "<div id=g><div id=a>Hello</div><div id=b>B</div></div>";
    let mut fx = Fx::new(html, "#g { display: grid; width: 600px } #g > div { height: 10px }");
    fx.patch("g", |s| s.grid_template_columns = vec![tr(TrackSize::Length(Length::MaxContent)), fr(1.0)]);
    let t = fx.layout();
    let (a, b) = (fx.by_id(&t, "a"), fx.by_id(&t, "b"));
    assert!(a.rect.w > 20.0 && a.rect.w < 100.0, "a.w = {}", a.rect.w);
    assert_near!(b.rect.w, 600.0 - a.rect.w);
    // auto track without fr: sized to content, remaining space stretches it.
    fx.patch("g", |s| s.grid_template_columns = vec![tr(TrackSize::Length(Length::Auto)), px(100.0)]);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.w, 500.0);
}

#[test]
fn grid_in_flex() {
    let html = "<div id=f><div id=left>L</div><div id=g><div id=a>A</div><div id=b>B</div></div></div>";
    let css = "#f { display: flex; width: 600px } #left { width: 100px; height: 10px } #g { display: grid } #g > div { height: 10px }";
    let mut fx = Fx::new(html, css);
    fx.patch("g", |s| {
        s.flex_grow = 1.0;
        s.grid_template_columns = vec![fr(1.0), fr(3.0)];
    });
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "g").rect.w, 500.0);
    assert_near!(fx.by_id(&t, "a").rect.w, 125.0);
    assert_near!(fx.by_id(&t, "b").rect.w, 375.0);
}

#[test]
fn grid_inline_grid_shrinks_to_fit() {
    let html = "<div><span id=g><span id=a>A</span><span id=b>B</span></span></div>";
    let css = "#g { display: inline-grid } #g > span { display: block; width: 40px; height: 10px }";
    let mut fx = Fx::new(html, css);
    fx.patch("g", |s| s.grid_template_columns = vec![px(50.0), px(60.0)]);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "g").rect.w, 110.0);
}

#[test]
fn inline_grids_align_by_their_first_row_baseline() {
    let html = "<div><span id=a><span></span><span></span></span><span id=b><span></span><span></span></span></div>";
    let css = "#a, #b { display: inline-grid; grid-template-columns: 30px } \
               #a { grid-template-rows: 8px 74px } \
               #b { grid-template-rows: 8px 66px }";
    let mut fx = Fx::new(html, css);
    let t = fx.layout();
    let a = fx.by_id(&t, "a");
    let b = fx.by_id(&t, "b");
    assert_near!(a.rect.h, 82.0);
    assert_near!(b.rect.h, 74.0);
    assert_near!(a.rect.y, b.rect.y);
    assert_near!(a.baseline.unwrap(), 8.0);
    assert_near!(b.baseline.unwrap(), 8.0);
}

#[test]
fn inline_column_lanes_use_the_highest_baseline_of_all_track_starts() {
    let html = "<div><span id=a><span class=tall></span><span></span></span>\
               <span id=b><span></span><span class=tall></span></span></div>";
    let css = "#a, #b { display: inline grid-lanes; grid-template-columns: 20px 20px; \
               width: 40px; fit-tolerance: 0 } \
               #a > span, #b > span { height: 15px } \
               #a > .tall, #b > .tall { height: 45px }";
    let mut fx = Fx::new(html, css);
    let t = fx.layout();
    let a = fx.by_id(&t, "a");
    let b = fx.by_id(&t, "b");
    assert_near!(a.rect.h, 45.0);
    assert_near!(b.rect.h, 45.0);
    assert_near!(a.rect.y, b.rect.y);
    assert_near!(a.baseline.unwrap(), 15.0);
    assert_near!(b.baseline.unwrap(), 15.0);
}

#[test]
fn subgrid_block_percentages_use_the_local_area_after_edge_adjustments() {
    let html = "<div id=grid><div id=subgrid><div id=percent></div><div id=fixed></div></div></div>";
    let css = "#grid { display: grid; grid-template: auto auto / 200px; height: 300px; row-gap: 60px } \
               #subgrid { display: grid; grid-template-rows: subgrid; grid-row: span 2; \
               row-gap: 40px; padding: 5px 10px 10px } \
               #percent, #fixed { align-self: start; width: 100px } \
               #percent { height: 100%; margin-bottom: -20px } #fixed { height: 100px }";
    let fx = Fx::new(html, css);
    let tree = fx.layout();
    let grid = fx.by_id(&tree, "grid");
    let percent = fx.by_id(&tree, "percent");
    let fixed = fx.by_id(&tree, "fixed");
    assert_near!(percent.rect.y, grid.content_rect.y + 5.0);
    assert_near!(percent.rect.h, 77.5);
    assert_near!(fixed.rect.y, grid.content_rect.y + 122.5);
    assert_near!(fixed.rect.h, 100.0);
}

#[test]
fn subgrid_places_named_area_over_its_intersecting_tracks() {
    let html = "<div id=grid><div id=subgrid><div id=nested><div id=item></div></div></div></div>";
    let css = "#grid { display: grid; width: 350px; grid-template-columns: repeat(7, 50px); \
               grid-template-areas: 'area area area area area area area' } \
               #subgrid, #nested { display: grid; grid-template-columns: subgrid; \
               grid-column: 2 / -2 } \
               #item { grid-column: area; height: 20px }";
    let mut fx = Fx::new(html, css);
    let t = fx.layout();
    let grid = fx.by_id(&t, "grid");
    let item = fx.by_id(&t, "item");
    assert_near!(item.rect.x, grid.content_rect.x + 100.0);
    assert_near!(item.rect.w, 150.0);
}

#[test]
fn nested_subgrid_projects_track_positions_and_sizes_across_directions() {
    let html = "<div id=grid><div id=subgrid><div id=nested><div id=item></div></div></div></div>";
    let css = "#grid { display: grid; direction: rtl; width: max-content; \
               grid-template-columns: 30px auto 50px } \
               #subgrid, #nested { display: grid; grid-template-columns: subgrid } \
               #subgrid { grid-column: 2 / 4 } \
               #nested { direction: ltr; grid-column: 1 / -1 } \
               #item { grid-column: 2; width: 70px; height: 20px }";
    let mut fx = Fx::new(html, css);
    let t = fx.layout();
    let grid = fx.by_id(&t, "grid");
    let subgrid = fx.by_id(&t, "subgrid");
    let item = fx.by_id(&t, "item");
    assert_near!(grid.content_rect.w, 150.0);
    assert_near!(subgrid.content_rect.x, grid.content_rect.x);
    assert_near!(subgrid.content_rect.w, 120.0);
    assert_near!(item.rect.x, grid.content_rect.x + 50.0);
}

#[test]
fn rtl_grid_lanes_pass_physical_column_order_to_an_ltr_subgrid() {
    let html = "<div id=grid><div id=subgrid><div id=item></div></div></div>";
    let css = "#grid { display: grid-lanes; direction: rtl; width: 130px; \
               grid-template-columns: 30px 50px; place-content: start } \
               #subgrid { display: grid; direction: ltr; grid-template-columns: subgrid; \
               grid-column: 1 / -1 } \
               #item { grid-column: 1; height: 10px }";
    let mut fx = Fx::new(html, css);
    let t = fx.layout();
    let grid = fx.by_id(&t, "grid");
    let subgrid = fx.by_id(&t, "subgrid");
    let item = fx.by_id(&t, "item");
    assert_near!(subgrid.content_rect.x, grid.content_rect.x + 50.0);
    assert_near!(item.rect.x, subgrid.content_rect.x);
    assert_near!(item.rect.w, 50.0);
}

#[test]
fn grid_perf_1000_items() {
    let mut html = String::from("<div id=g>");
    for i in 0..1000 {
        html.push_str(&format!("<div>item {i}</div>"));
    }
    html.push_str("</div>");
    let mut fx = Fx::new(&html, "#g { display: grid; width: 800px } #g > div { height: 20px }");
    fx.patch("g", |s| {
        s.grid_template_columns = vec![TrackListItem::Repeat {
            count: None,
            auto_fit: false,
            tracks: vec![tr(TrackSize::MinMax(
                Box::new(TrackSize::Length(Length::Px(80.0))),
                Box::new(TrackSize::Fr(1.0)),
            ))],
        }]
    });
    let start = std::time::Instant::now();
    let t = fx.layout();
    let elapsed = start.elapsed();
    assert!(elapsed.as_secs_f32() < 1.0, "took {elapsed:?}");
    // 10 columns of 80px → 100 rows.
    assert_near!(fx.by_id(&t, "g").rect.h, 2000.0);
}

#[test]
fn flex_intrinsic_column_wrap_resolves_percentage_max_height() {
    let html = "<div id=outer><div id=flex><div></div><div></div></div></div>";
    let css = "#outer { width: max-content; height: 200px } \
               #flex { display: flex; flex-direction: column; flex-wrap: wrap; max-height: 100% } \
               #flex > div { min-width: 50px; min-height: 100px }";
    let mut fx = Fx::new(html, css);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "outer").content_rect.w, 50.0);

    fx.patch("outer", |style| style.height = Length::Px(100.0));
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "outer").content_rect.w, 100.0);
}

#[test]
fn flex_intrinsic_row_basis_obeys_border_box_width_limits() {
    let html = "<div id=flex><div id=item></div></div>";
    for (limits, expected) in [("max-width: 100px", 100.0), ("min-width: 110px; max-width: 100px", 110.0)] {
        let css = format!(
            "#flex {{ display: flex; width: max-content }} \
             #item {{ flex: 0 0 200px; border: 10px solid; box-sizing: border-box; {limits} }}"
        );
        let fx = Fx::new(html, &css);
        let t = fx.layout();
        assert_near!(fx.by_id(&t, "flex").content_rect.w, expected);
        assert_near!(fx.by_id(&t, "item").rect.w, expected);
    }
}

// --------------------------------------------------------------- grid lanes

#[test]
fn grid_lanes_columns_fill_shortest_lane() {
    let html = "<div id=g><div id=a style='height:50px'></div><div id=b style='height:20px'></div><div id=c style='height:30px'></div><div id=d style='height:10px'></div></div>";
    let css = "#g { display: grid-lanes; grid-template-columns: 100px 100px; gap: 10px; width: 210px; fit-tolerance: 0 }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    let (a, b, c, d) = (fx.by_id(&t, "a"), fx.by_id(&t, "b"), fx.by_id(&t, "c"), fx.by_id(&t, "d"));
    assert_near!(b.rect.x, a.rect.x + 110.0);
    // c goes under b (the shorter lane), d under a.
    assert_near!(c.rect.x, b.rect.x);
    assert_near!(c.rect.y, b.rect.y + 30.0);
    assert_near!(d.rect.x, a.rect.x);
    assert_near!(d.rect.y, a.rect.y + 60.0);
    assert_near!(fx.by_id(&t, "g").rect.h, 70.0);
}

#[test]
fn grid_lanes_row_fit_tolerance_uses_intrinsic_content_height() {
    let html = "<div id=g><div style='width:60px'></div><div style='width:30px'></div>\
                <div id=third style='width:40px'></div></div>";
    for (sizing, grid_width, third_x, third_y) in [
        ("width: 150px", 150.0, 60.0, 0.0),
        ("width: max-content", 100.0, 60.0, 0.0),
        ("width: max-content; max-height: 100px", 70.0, 30.0, 200.0),
    ] {
        let css = format!(
            "body {{ margin: 0 }} #g {{ display: grid-lanes; grid-template-rows: repeat(2, 200px); \
             fit-tolerance: calc(5% + 20px); {sizing} }}"
        );
        let fx = Fx::new(html, &css);
        let t = fx.layout();
        let grid = fx.by_id(&t, "g");
        let third = fx.by_id(&t, "third");
        assert_near!(grid.content_rect.w, grid_width);
        assert_near!(third.rect.x - grid.content_rect.x, third_x);
        assert_near!(third.rect.y - grid.content_rect.y, third_y);
    }
}

#[test]
fn nested_row_lanes_resolve_block_percentages_after_subgrid_margins() {
    let html = "<div id=grid><div id=outer class=subgrid><div id=middle class=subgrid>\
                <div id=inner class=subgrid><div id=a></div><div id=b></div><div id=c></div>\
                </div></div></div></div>";
    let css = "body { margin: 0 } \
               #grid { display: grid-lanes; grid-template-rows: 100px 200px 300px; width: max-content; border: 2px solid } \
               .subgrid { display: grid-lanes; grid-template-rows: subgrid; border: 2px solid } \
               #outer, #inner { grid-row: 1 / -1 } \
               #middle { grid-row: 2; margin-block-start: 20% } \
               #inner > div { grid-row: 1; width: 84px; height: 100% }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    let outer = fx.by_id(&t, "outer");
    let middle = fx.by_id(&t, "middle");
    let inner = fx.by_id(&t, "inner");
    assert_near!(outer.content_rect.w, 260.0);
    assert_near!(middle.rect.y - outer.rect.y, 152.0);
    assert_near!(inner.content_rect.h, 140.0);
    for id in ["a", "b", "c"] {
        let item = fx.by_id(&t, id);
        assert_near!(item.rect.y, inner.content_rect.y);
        assert_near!(item.rect.h, 140.0);
    }
}

#[test]
fn grid_lanes_row_last_baseline_aligns_with_subgrid_items() {
    let html = "<div id=g><div id=a>X</div><div id=sub><div id=b>X</div><div id=c>X</div></div></div>";
    let css = "#g { display: grid-lanes; grid-template-rows: auto; height: 100px; \
               align-items: last baseline; fit-tolerance: 0 } \
               #sub { display: grid; grid-template-rows: subgrid; grid-auto-flow: column; \
               align-items: last baseline } \
               #a { font: 24px/1 sans-serif } #b { font: 32px/1 sans-serif } \
               #c { font: 16px/1 sans-serif; padding-top: 8px }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    let baseline = fx.by_id(&t, "a").last_baseline().unwrap();
    assert_near!(fx.by_id(&t, "b").last_baseline().unwrap(), baseline);
    assert_near!(fx.by_id(&t, "c").last_baseline().unwrap(), baseline);
}

#[test]
fn grid_lanes_auto_tracks_share_space_with_gaps() {
    let html = "<div id=g><div id=a>Some text here</div><div id=b>More words in this one</div><div id=c>x</div><div id=d style='grid-column: span 2'>A spanning item with some long text in it</div></div>";
    let css = "#g { display: grid-lanes; grid-template-columns: auto auto auto; gap: 20px; width: 340px; padding: 20px } #g > div { padding: 10px }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    let (a, b, c) = (fx.by_id(&t, "a"), fx.by_id(&t, "b"), fx.by_id(&t, "c"));
    assert_near!(c.rect.x + c.rect.w - a.rect.x, 340.0);
    assert_near!(b.rect.x - (a.rect.x + a.rect.w), 20.0);
}


// ------------------------------------------------------------ writing modes

fn find_wrapper(b: &LayoutBox) -> Option<&LayoutBox> {
    if b.wm_wrapper {
        return Some(b);
    }
    b.children.iter().find_map(find_wrapper)
}

#[test]
fn vertical_rl_block_is_sized_from_its_columns() {
    let html = "<body style='margin:0'><div id=v style='writing-mode: vertical-rl; height: 100px'><div style='width: 20px'></div><div style='width: 30px'></div></div><div id=after style='height:10px'></div></body>";
    let fx = Fx::new(html, "");
    let t = fx.layout();
    let w = find_wrapper(&t.root).expect("wrapper");
    assert_near!(w.rect.w, 50.0);
    assert_near!(w.rect.h, 100.0);
    assert_near!(w.rect.x, 0.0);
    // The next block follows below.
    assert_near!(fx.by_id(&t, "after").rect.y, 100.0);
    // The first child (block-start) maps to the right: logical y 0..20.
    let m = w.wm_transform.expect("transform");
    let first = &w.children[0].children[0];
    let (x0, _) = crate::tree::map_point(m, first.rect.x, first.rect.y);
    assert_near!(x0, 50.0);
}

#[test]
fn vertical_lr_root_flows_left_to_right() {
    let html = "<html style='writing-mode: vertical-lr'><body style='margin:0'><div style='width: 20px'></div><div id=b style='width: 30px'></div></body></html>";
    let fx = Fx::new(html, "");
    let t = fx.layout();
    assert!(t.root.wm_wrapper);
    let m = t.root.wm_transform.expect("transform");
    let b = fx.by_id(&t, "b");
    let (x0, y0) = crate::tree::map_point(m, b.rect.x, b.rect.y);
    assert_near!(x0, 20.0);
    assert_near!(y0, 0.0);
    // Inline size: the viewport height.
    assert_near!(b.rect.w, 600.0);
}

// -------------------------------------------------------------------- bidi

fn line_texts(b: &LayoutBox) -> Vec<(f32, String)> {
    let mut out: Vec<(f32, String)> = b
        .lines
        .iter()
        .flat_map(|l| l.fragments.iter())
        .filter_map(|f| match &f.kind {
            crate::tree::FragmentKind::Text { text, .. } => Some((f.rect.x, text.to_string())),
            _ => None,
        })
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

#[test]
fn bidi_ltr_words_keep_their_order_in_rtl_paragraphs() {
    // Hebrew, a number and English in a right-to-left paragraph: the
    // Hebrew word is rightmost, the English run reads left to right.
    let fx = Fx::new("<p id=p dir=rtl>\u{5E9}\u{5DC}\u{5D5}\u{5DD} 12 abc def</p>", "p { width: 600px; margin: 0 }");
    let t = fx.layout();
    let texts = line_texts(fx.by_id(&t, "p"));
    let words: Vec<String> = texts.iter().map(|(_, s)| s.trim_start_matches(['\u{202E}', '\u{202D}']).trim().to_string()).filter(|s| !s.is_empty()).collect();
    assert_eq!(words, vec!["abc def", "12", "\u{5E9}\u{5DC}\u{5D5}\u{5DD}"], "{texts:?}");
}

#[test]
fn bidi_override_reverses_latin() {
    let fx = Fx::new("<p id=p><bdo dir=rtl>abc</bdo></p>", "p { margin: 0 }");
    let t = fx.layout();
    let texts = line_texts(fx.by_id(&t, "p"));
    // The run is shaped right to left (RLO prefix for the shaper).
    assert!(texts.iter().any(|(_, s)| s == "\u{202E}abc"), "{texts:?}");
}

#[test]
fn horizontal_block_inside_vertical_rl_keeps_its_physical_size() {
    let html = "<body style='margin:0'><div style='writing-mode: vertical-rl; height: 200px'><div id=h style='writing-mode: horizontal-tb; width: 50px; height: 30px'></div></div></body>";
    let fx = Fx::new(html, "");
    let t = fx.layout();
    let w1 = find_wrapper(&t.root).expect("outer wrapper");
    let m1 = w1.wm_transform.expect("outer transform");
    let w2 = find_wrapper(&w1.children[0]).expect("inner wrapper");
    let m2 = w2.wm_transform.expect("inner transform");
    let h = fx.by_id(&t, "h");
    let map = |x: f32, y: f32| {
        let (a, b) = crate::tree::map_point(m2, x, y);
        crate::tree::map_point(m1, a, b)
    };
    let (ax, ay) = map(h.rect.x, h.rect.y);
    let (bx, by) = map(h.rect.x + h.rect.w, h.rect.y + h.rect.h);
    let (x0, x1, y0, y1) = (ax.min(bx), ax.max(bx), ay.min(by), ay.max(by));
    assert_near!(x1 - x0, 50.0);
    assert_near!(y1 - y0, 30.0);
    assert_near!(y0, 0.0);
    assert_near!(w1.rect.w, 50.0);
    // Upright: the box's own top-left maps to the physical top-left.
    assert_near!(ax, x0);
    assert_near!(ay, y0);
}

#[test]
fn grid_items_share_a_baseline() {
    let html = "<div id=g><div id=a style='font-size: 10px; padding-top: 15px'>a</div><div id=b style='font-size: 30px'>b</div></div>";
    let css = "#g { display: grid; grid-template-columns: 100px 100px; align-items: baseline }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    let (a, b) = (fx.by_id(&t, "a"), fx.by_id(&t, "b"));
    let (ba, bb) = (a.first_baseline().unwrap(), b.first_baseline().unwrap());
    assert_near!(ba, bb);
    // The row grows to hold the shifted item.
    let g = fx.by_id(&t, "g");
    assert!(g.rect.bottom() + 0.5 >= a.rect.bottom().max(b.rect.bottom()));
}

#[test]
fn subgrid_abspos_outer_lines_follow_content_edges_in_both_directions() {
    let html = "<div id=grid><div id=sub><div id=end></div><div id=start></div></div></div>";
    for (direction, end_x, end_width, start_x, start_width) in [
        ("ltr", 60.0, 144.0, 3.0, 10.0),
        ("rtl", 13.0, 167.0, 204.0, 33.0),
    ] {
        let css = format!(
            "body {{ margin: 0 }} #grid {{ display: grid; width: 240px; grid-template-columns: repeat(8, 30px) }} \
             #sub {{ display: grid; position: relative; direction: {direction}; grid-template-columns: subgrid; \
             grid-column: 1 / -1; height: 40px; padding: 0 33px 0 10px; border: 3px solid }} \
             #sub > div {{ position: absolute; inset: 0 }} \
             #end {{ grid-column: 3 / -1 }} #start {{ grid-column: auto / 1 }}"
        );
        let fx = Fx::new(html, &css);
        let t = fx.layout();
        let sub = fx.by_id(&t, "sub");
        let end = fx.by_id(&t, "end");
        let start = fx.by_id(&t, "start");
        assert_near!(end.rect.x - sub.rect.x, end_x);
        assert_near!(end.rect.w, end_width);
        assert_near!(start.rect.x - sub.rect.x, start_x);
        assert_near!(start.rect.w, start_width);
    }
}

#[test]
fn grid_last_baseline_groups_align_at_the_row_end() {
    let html = "<div id=g><div id=a style='font-size: 10px'>a</div><div id=b style='font-size: 30px'>b</div></div>";
    let css = "#g { display: grid; grid-template-columns: 100px 100px; grid-template-rows: 100px; align-items: last baseline }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    let (a, b, g) = (fx.by_id(&t, "a"), fx.by_id(&t, "b"), fx.by_id(&t, "g"));
    assert_near!(a.last_baseline().unwrap(), b.last_baseline().unwrap());
    // The group sits at the end of the row: its deepest item ends there.
    assert_near!(a.rect.bottom().max(b.rect.bottom()), g.content_rect.bottom());
}

#[test]
fn reversed_flex_row_takes_its_first_baseline_from_its_physically_first_item() {
    let html = "<div id=f><div id=a style='font-size: 10px'>a</div><div id=b style='font-size: 30px; padding-top: 20px'>b</div></div>";
    let css = "#f { display: flex; flex-direction: row-reverse; align-items: flex-start }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    let (f, b) = (fx.by_id(&t, "f"), fx.by_id(&t, "b"));
    assert_near!(f.first_baseline().unwrap(), b.first_baseline().unwrap());
}

#[test]
fn flex_column_min_height_flexes_items() {
    // `min-height` sizes an indefinite column container; its items flex in it.
    let html = "<div id=c><div id=a></div><div id=b></div></div>";
    let css = "#c { display: flex; flex-direction: column; min-height: 300px; width: 100px } #a { height: 50px } #b { flex: 1 }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "c").rect.h, 300.0);
    assert_near!(fx.by_id(&t, "b").rect.h, 250.0);
}

#[test]
fn flex_single_line_clamped_by_min_height_stretches() {
    let html = "<div id=c><div id=a></div></div>";
    let css = "#c { display: flex; min-height: 120px; width: 100px } #a { width: 50px }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.h, 120.0);
}

#[test]
fn flex_justify_start_follows_writing_mode_in_row_reverse() {
    let html = "<div id=c><div id=a></div><div id=b></div></div>";
    let css = "#c { display: flex; flex-direction: row-reverse; justify-content: start; width: 600px } #c > div { width: 100px; height: 10px }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    let cx = fx.by_id(&t, "c").content_rect.x;
    // `start` is the left edge; row-reverse puts the first item last.
    assert_near!(fx.by_id(&t, "b").rect.x, cx);
    assert_near!(fx.by_id(&t, "a").rect.x, cx + 100.0);
}

#[test]
fn flex_rtl_row_starts_at_the_right() {
    let html = "<div id=c><div id=a></div></div>";
    let css = "#c { display: flex; direction: rtl; width: 600px } #a { width: 100px; height: 10px }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    let c = fx.by_id(&t, "c").content_rect;
    assert_near!(fx.by_id(&t, "a").rect.right(), c.right());
}

#[test]
fn flex_aspect_ratio_item_takes_its_width_from_a_definite_height() {
    let html = "<div id=c><div id=a></div></div>";
    let css = "#c { display: flex } #a { height: 100px; aspect-ratio: 2 / 1; min-width: 0 }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.w, 200.0);
}

#[test]
fn flex_balance_evens_out_lines() {
    let html = "<div id=c><div id=a></div><div id=b></div><div id=d></div><div id=e></div></div>";
    let css = "#c { display: flex; flex-wrap: balance; width: 300px } #c > div { width: 100px; height: 10px }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    // Greedy breaking gives 3 + 1 items; balanced lines hold 2 + 2.
    let (a, d) = (fx.by_id(&t, "a"), fx.by_id(&t, "d"));
    assert_near!(d.rect.x, a.rect.x);
    assert_near!(d.rect.y, a.rect.y + 10.0);
}

#[test]
fn fit_content_function_clamps_the_width() {
    let html = "<div id=a><span style='display:inline-block;width:150px'></span></div>";
    let css = "#a { width: fit-content(100px); height: 10px }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.w, 150.0);
}

#[test]
fn stretch_height_fills_the_containing_block() {
    let html = "<div id=c><div id=a></div></div>";
    let css = "#c { height: 200px } #a { height: stretch; margin: 10px 0; padding: 5px 0 }";
    let fx = Fx::new(html, css);
    let t = fx.layout();
    // In block flow the block-axis margins are ignored for the sizing (CSS
    // Sizing 4): the border box fills the 200px.
    assert_near!(fx.by_id(&t, "a").rect.h, 200.0);
}

#[test]
fn stretch_height_keeps_margins_that_do_not_collapse_through_the_container() {
    let css = "#c { height: 200px } #a { height: stretch; margin: 10px 0 }";
    // A bordered container, or a formatting context root: the margins count.
    for container in ["#c { border: 1px solid }", "#c { display: flow-root }"] {
        let fx = Fx::new("<div id=c><div id=a></div></div>", &format!("{css} {container}"));
        let t = fx.layout();
        assert_near!(fx.by_id(&t, "a").rect.h, 180.0);
    }
}

#[test]
fn margins_collapse_through_a_box_whose_stretch_or_max_size_is_zero() {
    // The used height is zero, so the margins collapse through: the second
    // block sits 50px below the first, not 100px.
    for style in ["height: stretch", "min-height: stretch", "height: 1px; max-height: stretch", "height: 1px; max-height: 0"] {
        let css = format!("#c {{ height: 100px; border: 1px solid }} #a {{ margin: 50px 0; {style} }} #p, #q {{ height: 10px }}");
        let fx = Fx::new("<div id=c><div id=p></div><div id=a></div><div id=q></div></div>", &css);
        let t = fx.layout();
        assert_near!(fx.by_id(&t, "q").rect.y - fx.by_id(&t, "p").rect.y - 10.0, 50.0);
    }
}

#[test]
fn grid_lanes_negative_margin_does_not_regress_the_running_position() {
    let fx = Fx::new(
        "<div id=g><div style='height:50px'></div><div style='height:50px'></div><div style='height:50px'></div><div id=a style='height:50px;margin-top:-100px'></div><div id=b style='height:50px'></div></div>",
        "body { margin: 0 } #g { display: grid-lanes; grid-template-columns: 50px; fit-tolerance: 0 }",
    );
    let t = fx.layout();
    let g = fx.by_id(&t, "g").content_rect.y;
    assert_near!(fx.by_id(&t, "a").rect.y - g, 50.0);
    assert_near!(fx.by_id(&t, "b").rect.y - g, 150.0);
}

#[test]
fn grid_auto_repeat_counts_a_percentage_minimum_of_the_containing_block() {
    // Grid2 §7.2.3.2: with an indefinite size, as few repetitions as fill
    // the minimum size, here 60% of the containing block's 100px.
    let fx = Fx::new(
        "<div style='width:100px;height:100px'><div id=g></div></div>",
        "body { margin: 0 } #g { display: inline-grid; height: 100px; min-width: 60%; grid-template-columns: repeat(auto-fill, 50px) }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "g").rect.w, 100.0);
}

#[test]
fn grid_item_with_aspect_ratio_does_not_stretch_into_its_area() {
    // `normal` alignment: a definite height transfers to the width, and an
    // automatic height follows the stretched width instead of the row.
    let fx = Fx::new(
        "<div id=g><div id=a style='height:100px;aspect-ratio:1'></div></div><div id=h><div id=b style='aspect-ratio:1'></div></div>",
        "body { margin: 0 } #g { display: grid; grid-template-columns: 200px } #h { display: grid; grid-template: 50px / 100px }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.w, 100.0);
    assert_near!(fx.by_id(&t, "b").rect.w, 100.0);
    assert_near!(fx.by_id(&t, "b").rect.h, 100.0);
}

#[test]
fn flex_container_with_aspect_ratio_grows_to_its_items() {
    // The automatic minimum height is the contents': a 2:1 box 100px wide
    // holding a 100px tall item is 100px tall, not 50px.
    let fx = Fx::new(
        "<div id=f><div style='width:100%;height:100px'></div></div>",
        "body { margin: 0 } #f { display: flex; width: 100px; aspect-ratio: 2 / 1 }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "f").rect.h, 100.0);
}

#[test]
fn flex_column_wrap_items_are_fit_content_wide_and_stretch_to_their_line() {
    // Two lines in a short column container: the auto-width item measures
    // fit-content (30px) for line sizing, then takes the line's stretched size.
    let fx = Fx::new(
        "<div id=c><div id=a></div><div id=b><div style='width:30px;height:5px'></div></div></div>",
        "body { margin: 0 } #c { display: flex; flex-direction: column; flex-wrap: wrap; width: 200px; height: 10px }
         #a { width: 10px; height: 10px; flex: none } #b { height: 10px; flex: none }",
    );
    let t = fx.layout();
    // Free space 160 is shared between the two lines (10 + 30 content).
    assert_near!(fx.by_id(&t, "b").rect.x, 90.0);
    assert_near!(fx.by_id(&t, "b").rect.w, 110.0);
}

#[test]
fn flex_wrap_reverse_places_fixed_size_items_at_the_far_edge_of_a_stretched_line() {
    let fx = Fx::new(
        "<div id=c><div id=a></div></div>",
        "body { margin: 0 } #c { display: flex; flex-wrap: wrap-reverse; width: 200px; height: 100px }
         #a { width: 20px; height: 10px; flex: none }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.y, 90.0);
}

fn border_box_image_size(item_css: &str) -> (f32, f32) {
    let css = format!(
        "body {{ margin: 0 }} #c {{ display: flex; width: 40px; height: 40px; align-items: flex-start }}
         #a {{ box-sizing: border-box; padding: 1px 2px 3px 4px; min-width: 0; min-height: 0; {item_css} }}"
    );
    let fx = Fx::new("<div id=c><img id=a src=x></div>", &css);
    let mut images = HashMap::new();
    images.insert(fx.doc.element_by_id("a").unwrap(), std::sync::Arc::new(rabbithole_gfx::Image::new(16, 16, vec![200u8; 16 * 16 * 4])));
    let bgs = HashMap::new();
    let scrolls = HashMap::new();
    let ctx = LayoutContext {
        doc: &fx.doc,
        styles: &fx.styles,
        fonts: &fx.fonts,
        images: &images,
        background_images: &bgs,
        scroll_offsets: &scrolls,
        page_scroll: (0.0, 0.0),
        viewport_width: 800.0,
        viewport_height: 600.0,
    };
    let t = layout(&ctx);
    let a = fx.by_id(&t, "a");
    (a.rect.w, a.rect.h)
}

#[test]
fn flex_border_box_image_keeps_its_border_box_sizes() {
    // 1:1 image with 6px horizontal and 4px vertical padding.
    let (w, h) = border_box_image_size("height: 30px");
    assert_near!(w, 32.0);
    assert_near!(h, 30.0);
    let (w, h) = border_box_image_size("min-width: 34px");
    assert_near!(w, 34.0);
    assert_near!(h, 32.0);
}

#[test]
fn flex_intrinsic_width_uses_the_flex_fraction_of_zero_basis_items() {
    // Both items have a zero flex basis and equal grow factors: the
    // container is as wide as twice the largest contribution.
    let fx = Fx::new(
        "<div id=c><div id=a></div><div id=b></div></div>",
        "body { margin: 0 } #c { display: inline-flex }
         #a { width: 100px; flex: 1 1 0px; height: 10px } #b { width: 40px; flex: 1 1 0px; height: 10px }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "c").rect.w, 200.0);
    assert_near!(fx.by_id(&t, "a").rect.w, 100.0);
    assert_near!(fx.by_id(&t, "b").rect.w, 100.0);
}

#[test]
fn flex_min_content_width_scales_fractions_by_small_grow_factors() {
    let fx = Fx::new(
        "<div id=c><div id=a><div style='width:100px'></div></div><div id=b><div style='width:100px'></div></div></div>",
        "body { margin: 0 } #c { display: flex; width: min-content; height: 20px }
         #a { flex: 0.1 1 200px; width: 500px } #b { flex: 0.1 0 100px; width: 200px }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "c").rect.w, 330.0);
    assert_near!(fx.by_id(&t, "a").rect.w, 203.0);
    assert_near!(fx.by_id(&t, "b").rect.w, 103.0);
}

#[test]
fn flex_wrap_reverse_puts_the_baseline_group_against_the_far_edge() {
    let fx = Fx::new(
        "<div id=c><div id=a></div><div id=b></div></div>",
        "body { margin: 0 } #c { display: flex; flex-wrap: wrap-reverse; align-items: baseline; width: 100px; height: 60px }
         #a { width: 10px; height: 10px } #b { width: 10px; height: 30px }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "b").rect.y, 30.0);
    assert_near!(fx.by_id(&t, "a").rect.y, 50.0);
}

#[test]
fn flex_scroll_container_baseline_stays_inside_its_border_box() {
    let fx = Fx::new(
        "<div id=c><div style='width:10px;height:100px'></div></div>",
        "body { margin: 0 } #c { display: inline-flex; overflow: hidden; height: 40px; align-items: center }",
    );
    let t = fx.layout();
    let c = fx.by_id(&t, "c");
    let baseline = c.first_baseline().expect("baseline");
    assert!(baseline >= c.rect.y - 0.01 && baseline <= c.rect.bottom() + 0.01, "{baseline} outside {:?}", c.rect);
}

#[test]
fn flex_item_min_content_min_width_wins_over_a_smaller_max_width() {
    let fx = Fx::new(
        "<div id=c><div id=a><div style='width:100px;height:10px'></div></div></div>",
        "body { margin: 0 } #c { display: flex; width: 200px } #a { min-width: min-content; max-width: 50px }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.w, 100.0);
}

#[test]
fn flex_column_item_min_content_min_height_wins_over_a_smaller_max_height() {
    let fx = Fx::new(
        "<div id=c><div id=a><div style='height:30px'></div></div></div>",
        "body { margin: 0 } #c { display: flex; flex-direction: column; width: 100px } #a { min-height: min-content; max-height: 10px }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.h, 30.0);
}

#[test]
fn grid_safe_center_keeps_an_overflowing_item_at_the_start() {
    let fx = Fx::new(
        "<div id=g><div id=a></div></div><div id=h><div id=b></div></div>",
        "body { margin: 0 } #g, #h { display: grid; grid-template-columns: 150px; grid-template-rows: 50px; justify-items: safe center; align-items: safe center }
         #h { justify-items: unsafe center; align-items: center }
         #a, #b { width: 180px; height: 80px }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.x, 0.0);
    assert_near!(fx.by_id(&t, "a").rect.y, 0.0);
    assert_near!(fx.by_id(&t, "b").rect.x, -15.0);
    assert_near!(fx.by_id(&t, "b").rect.y - fx.by_id(&t, "h").rect.y, -15.0);
}

#[test]
fn flex_percent_height_in_a_nested_auto_height_column_container_is_auto() {
    let fx = Fx::new(
        "<div class=c><div class=c><div id=a></div><div id=b></div></div></div>",
        "body { margin: 0 } .c { display: flex; flex-direction: column } #a { height: 100px; width: 100px } #b { height: 50% }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "b").rect.h, 0.0);
}

#[test]
fn flex_intrinsic_width_of_zero_basis_non_growing_items_keeps_their_min_content() {
    let fx = Fx::new(
        "<div id=c><div id=a><div style='width:30px;height:10px'></div></div></div>",
        "body { margin: 0 } #c { display: inline-flex } #a { flex: 0 1 0px }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "c").rect.w, 30.0);
}

#[test]
fn flex_column_container_with_aspect_ratio_grows_to_its_items() {
    let fx = Fx::new(
        "<div id=f><div style='width:100%;height:100px;flex:none'></div></div>",
        "body { margin: 0 } #f { display: flex; flex-direction: column; width: 100px; aspect-ratio: 2 / 1 }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "f").rect.h, 100.0);
}

#[test]
fn flex_container_keeps_no_break_spaces_as_anonymous_items() {
    let fx = Fx::new(
        "<div id=c><div id=a style='width:50px'></div>&nbsp;<div id=b style='width:50px'></div></div>",
        "body { margin: 0 } #c { display: flex; width: 300px; justify-content: flex-end }",
    );
    let t = fx.layout();
    let (a, b) = (fx.by_id(&t, "a"), fx.by_id(&t, "b"));
    // The space between the two boxes is an item of its own.
    assert!(b.rect.x - (a.rect.x + a.rect.w) > 1.0, "gap {}", b.rect.x - (a.rect.x + a.rect.w));
    assert_near!(b.rect.x + b.rect.w, 300.0);
}

#[test]
fn row_flex_item_of_an_indefinite_column_container_centers_in_its_minimum_height() {
    let fx = Fx::new(
        "<div class=c><div id=r><span id=s>hi</span></div></div>",
        "body { margin: 0 } .c { display: flex; flex-direction: column } #r { display: flex; align-items: center; min-height: 100px; width: max-content } #s { height: 20px }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "r").rect.h, 100.0);
    assert_near!(fx.by_id(&t, "s").rect.y - fx.by_id(&t, "r").rect.y, 40.0);
}

#[test]
fn grid_lanes_safe_center_keeps_an_overflowing_item_at_the_start() {
    let fx = Fx::new(
        "<div id=g><div id=a></div></div>",
        "body { margin: 0 } #g { display: grid-lanes; grid-template-columns: 50px; width: 50px } #a { width: 80px; height: 10px; justify-self: safe end }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.x, 0.0);
}

#[test]
fn flex_min_content_width_of_shrinking_items_is_the_sum_of_their_contributions() {
    let fx = Fx::new(
        "<div id=p><div id=c><div id=a></div><div id=b></div></div></div>",
        "body { margin: 0 } #p { width: 0 } #c { display: flex; float: left; height: 10px }
         #a { flex: 0 10 300px; width: 200px } #b { flex: 0 1 1000px; width: 500px }",
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "c").rect.w, 700.0);
}

#[test]
fn abspos_static_position_falls_back_from_baseline_to_flex_start_and_last_baseline_to_flex_end() {
    // CSS Align 3 section 9.3 fallback alignment, applied to the static
    // position of an absolutely positioned child of a flex container.
    let css = "body { margin: 0 } div[id] { display: flex; position: relative; width: 16px; height: 10px } div[id] > div[id] { position: absolute; width: 8px; height: 6px }
         #r { flex-direction: column; direction: rtl } #w { flex-wrap: wrap-reverse }";
    let fx = Fx::new("<div id=c><div id=f style='align-self: baseline'></div></div>
         <div id=d><div id=l style='align-self: last baseline'></div></div>
         <div id=r>
           <div id=rf style='align-self: baseline'></div><div id=rl style='align-self: last baseline'></div></div>
         <div id=w><div id=wf style='align-self: baseline'></div><div id=wl style='align-self: last baseline'></div></div>", css);
    let t = fx.layout();
    let (c, f) = (fx.by_id(&t, "c"), fx.by_id(&t, "f"));
    assert_near!(f.rect.y - c.rect.y, 0.0);
    let (d, l) = (fx.by_id(&t, "d"), fx.by_id(&t, "l"));
    assert_near!(l.rect.y - d.rect.y, 4.0);
    let (r, rf, rl) = (fx.by_id(&t, "r"), fx.by_id(&t, "rf"), fx.by_id(&t, "rl"));
    // Right-to-left column: the cross start is the right edge.
    assert_near!(rf.rect.x - r.rect.x, 8.0);
    assert_near!(rl.rect.x - r.rect.x, 0.0);
    // Wrap-reverse does not turn them: they follow the writing mode.
    let (w, wf, wl) = (fx.by_id(&t, "w"), fx.by_id(&t, "wf"), fx.by_id(&t, "wl"));
    assert_near!(wf.rect.y - w.rect.y, 0.0);
    assert_near!(wl.rect.y - w.rect.y, 4.0);
}

#[test]
fn row_container_intrinsic_width_uses_item_contents_when_the_flex_basis_is_definite() {
    // CSS Flexbox 1 section 9.9.1 and 4.5: with a definite flex basis the
    // item's `width` is not its preferred size, so the container's min-content
    // size comes from the items' contents (each 100px wide here).
    let css = "body { margin: 0 } .z { width: 0 } .c { display: flex; float: left } .c > div > div { width: 100px; height: 10px }";
    let fx = Fx::new(
        "<div class=z><div id=a class=c><div style='flex: 1 1 200px; width: 50px; min-width: 0'><div></div></div>
             <div style='flex: 1 1 400px; width: 50px'><div></div></div></div></div>
         <div class=z><div id=b class=c><div style='flex: 0 0 50px; width: 200px'><div></div></div>
             <div style='flex: 0 0 50px; width: 200px'><div></div></div></div></div>
         <div class=z><div id=w class=c style='flex-wrap: wrap'><div style='flex: 0 0 50px; width: 200px'><div></div></div>
             <div style='flex: 0 0 50px; width: 50px'><div></div></div></div></div>",
        css,
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.w, 200.0);
    assert_near!(fx.by_id(&t, "b").rect.w, 200.0);
    assert_near!(fx.by_id(&t, "w").rect.w, 100.0);
}

#[test]
fn column_flex_items_align_by_baseline_at_their_line_left_border_edge() {
    // CSS Flexbox 1 section 8.3 and Box Alignment 3 section 9: across a
    // column the baselines are synthesized, so baseline-aligned items line
    // their line-left border edges up, the one with the largest line-left
    // margin leading, in both directions.
    let css = "body { margin: 0 } .c { display: flex; flex-direction: column; align-items: baseline; width: 100px }
         .c > div { height: 10px } #r { direction: rtl }";
    let fx = Fx::new("<div class=c id=l><div id=la style='width: 10px'></div><div id=lb style='width: 20px; margin-left: 5px'></div></div>
         <div class=c id=r><div id=ra style='width: 10px'></div><div id=rb style='width: 20px; margin-right: 5px'></div></div>", css);
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "la").rect.x, 5.0);
    assert_near!(fx.by_id(&t, "lb").rect.x, 5.0);
    assert_near!(fx.by_id(&t, "ra").rect.x, 75.0);
    assert_near!(fx.by_id(&t, "rb").rect.x, 75.0);
}

#[test]
fn flex_item_radio_button_does_not_shrink_below_its_default_size() {
    // CSS Flexbox 1 section 4.5: the automatic minimum size of a replaced-like
    // control is its default size.
    let fx = Fx::new(
        "<div id=c><input type=radio id=r><div id=w>Text</div></div>",
        "body { margin: 0 } #c { display: flex; width: 500px } #w { width: 600px; flex: none }",
    );
    let t = fx.layout();
    let w = fx.by_id(&t, "r").rect.w;
    assert!(w > 8.0, "radio shrank to {w}");
}

#[test]
fn flex_item_checkbox_with_a_percentage_width_still_shrinks_to_make_room() {
    // Only its default size bounds a control from below: the 100% width is the
    // specified size, which caps the automatic minimum size (section 4.5).
    let fx = Fx::new(
        "<div id=c><input type=checkbox id=k style='width: 100%'><div id=s style='width: 40px; height: 20px'></div></div>",
        "body { margin: 0 } #c { display: flex; width: 200px }",
    );
    let t = fx.layout();
    assert!(fx.by_id(&t, "k").rect.w < 200.0 && fx.by_id(&t, "s").rect.w > 0.0);
}

#[test]
fn column_flex_baseline_group_stays_on_the_line_left_side_in_a_vertical_rtl_container() {
    // The cross axis of a column in a vertical writing mode is vertical; the
    // synthesized baseline is the line-left (top) border edge and, unlike in a
    // horizontal right-to-left column, the group is not mirrored.
    let fx = Fx::new(
        "<div id=c><div id=a style='height: 10px; width: 10px'></div><div id=b style='height: 10px; width: 10px; margin-top: 5px'></div></div>",
        "body { margin: 0 } #c { display: flex; flex-direction: column; align-items: baseline; writing-mode: vertical-rl; direction: rtl; height: 40px; width: 40px }",
    );
    let t = fx.layout();
    // (The subtree is laid out in its own logical space: x is the inline axis,
    // which is the page's vertical one.)
    assert_near!(fx.by_id(&t, "a").rect.x, 5.0);
    assert_near!(fx.by_id(&t, "b").rect.x, 5.0);
}

#[test]
fn column_flex_container_intrinsic_width_counts_the_baseline_alignment_of_its_items() {
    // Baseline-aligned items of a column share their line-left border edge, so
    // opposite margins widen the line: 20 + max(10, 10 + 20).
    let css = "body { margin: 0 } .f { display: flex; flex-flow: column wrap; height: 100px; width: max-content; align-items: baseline; position: relative }
         .f > div { width: 10px; min-height: 0 } #d { height: auto }";
    let fx = Fx::new(
        "<div class=f id=a><div style='flex: 0 0 40px; margin-left: 20px' id=a1></div><div style='flex: 0 0 40px; margin-right: 20px' id=a2></div><div style='flex: 0 0 100px' id=a3></div></div>
         <div class=f id=d><div style='flex: 0 0 40px; margin-left: 20px'></div><div style='flex: 0 0 40px; margin-right: 20px'></div></div>",
        css,
    );
    let t = fx.layout();
    assert_near!(fx.by_id(&t, "a").rect.w, 60.0);
    assert_near!(fx.by_id(&t, "a1").rect.x, 20.0);
    assert_near!(fx.by_id(&t, "a2").rect.x, 20.0);
    assert_near!(fx.by_id(&t, "a3").rect.x, 50.0);
    assert_near!(fx.by_id(&t, "d").rect.w, 50.0);
}

fn boxes(html: &str, css: &str) -> (Fx, LayoutTree) {
    let fx = Fx::new(html, &format!("body {{ margin: 0 }} {css}"));
    let tree = fx.layout();
    (fx, tree)
}

#[test]
fn absolute_vertical_table_with_auto_margins_is_as_wide_as_its_content() {
    let (fx, t) = boxes(
        "<div id=c><div id=t><div style='width: 30px; height: 20px'></div></div></div>",
        "#c { position: relative; width: 200px; height: 100px } #t { display: table; position: absolute; left: 0; right: 0; margin: auto; writing-mode: vertical-rl }",
    );
    // (The vertical box's physical geometry is its wrapper's.)
    let wrapper = &fx.by_id(&t, "c").children[0];
    assert_near!(wrapper.rect.w, 30.0);
    assert_near!(wrapper.rect.x, 85.0);
}

#[test]
fn absolute_tables_shrink_to_fit_unless_justify_self_stretches_them() {
    let (fx, t) = boxes(
        "<div id=c><div id=t><div style='width: 30px; height: 20px'></div></div></div>",
        "#c { position: relative; width: 200px; height: 100px } #t { display: table; position: absolute; left: 0; right: 0 }",
    );
    assert_near!(fx.by_id(&t, "t").rect.w, 30.0);
    let (fx, t) = boxes(
        "<div id=c><div id=t><div style='width: 30px; height: 20px'></div></div></div>",
        "#c { position: relative; width: 200px; height: 100px } #t { display: table; position: absolute; left: 0; right: 0; justify-self: stretch }",
    );
    assert_near!(fx.by_id(&t, "t").rect.w, 200.0);
}

#[test]
fn absolute_aspect_ratio_boxes_stretch_only_where_alignment_says() {
    let css = "#c { position: relative; width: 60px; height: 60px } #c > div { position: absolute; inset: 5px 10px; aspect-ratio: 1; min-width: 20px; min-height: 20px }";
    for (align, w, h) in [
        ("justify-self: start; align-self: start", 20.0, 20.0),
        ("justify-self: stretch; align-self: start", 40.0, 40.0),
        ("justify-self: start; align-self: stretch", 50.0, 50.0),
        ("justify-self: stretch; align-self: stretch", 40.0, 50.0),
    ] {
        let (fx, t) = boxes(&format!("<div id=c><div id=a style='{align}'></div></div>"), css);
        assert_near!(fx.by_id(&t, "a").rect.w, w);
        assert_near!(fx.by_id(&t, "a").rect.h, h);
    }
}

#[test]
fn percentage_height_items_stay_out_of_row_baselines_of_intrinsic_rows() {
    let (fx, t) = boxes(
        "<div id=c><div id=a></div><div id=b></div></div>",
        "#c { display: grid; grid-template-columns: 50px 50px; align-items: baseline } #a { height: 50px } #b { height: 200% }",
    );
    assert_near!(fx.by_id(&t, "a").rect.y, 0.0);
    assert_near!(fx.by_id(&t, "b").rect.y, 0.0);
    // A baseline of its own contents does not depend on the height.
    let (fx, t) = boxes(
        "<div id=c><div id=a style='padding-top: 20px'>x</div><div id=b>x</div></div>",
        "#c { display: grid; grid-template-columns: 50px 50px; align-items: baseline; line-height: 10px } #b { height: 50% }",
    );
    assert_near!(fx.by_id(&t, "b").rect.y, 20.0);
}

#[test]
fn absolute_flex_children_of_another_writing_mode_take_their_own_start() {
    // `vertical-lr` with `rtl`: the child's inline start is the bottom.
    let (fx, t) = boxes(
        "<div id=c><div id=a></div></div>",
        "#c { display: flex; flex-flow: column; writing-mode: vertical-rl; width: 100px; height: 100px; position: relative }
         #a { position: absolute; width: 20px; height: 20px; writing-mode: vertical-lr; direction: rtl; align-self: self-start }",
    );
    // (Logical space: x is the page's vertical axis.)
    assert_near!(fx.by_id(&t, "c").children[0].rect.x, 80.0);
}

#[test]
fn absolute_grid_children_self_end_follows_their_own_direction() {
    // `vertical-lr` with `rtl`: the item's inline end is the top.
    let (fx, t) = boxes(
        "<div id=c><div id=a></div></div>",
        "#c { display: grid; position: relative; width: 100px; height: 100px }
         #a { position: absolute; width: 20px; height: 20px; writing-mode: vertical-lr; direction: rtl; align-self: self-end }",
    );
    // (The vertical box's physical geometry is its wrapper's.)
    assert_near!(fx.by_id(&t, "c").children[0].rect.y, 0.0);
}

#[test]
fn an_orthogonal_items_min_content_row_contribution_is_its_min_content_height() {
    // The row of a 50px grid takes the two 25px inline blocks on two
    // vertical lines' height, not their max-content 50px sum.
    let (fx, t) = boxes(
        "<div id=c><div id=a><span></span> <span></span></div></div>",
        "#c { display: grid; width: 100px; height: 30px; font-size: 0 } #a { writing-mode: vertical-lr } span { display: inline-block; width: 25px; height: 25px }",
    );
    let wrapper = &fx.by_id(&t, "c").children[0];
    assert_near!(wrapper.rect.h, 30.0);
}

#[test]
fn an_orthogonal_item_of_row_lanes_is_as_wide_as_its_lines_in_the_row() {
    let (fx, t) = boxes(
        "<div id=c><div id=a><span></span> <span></span></div></div>",
        "#c { display: grid-lanes; grid-lanes-direction: row; width: 100px; height: 30px; font-size: 0 } #a { writing-mode: vertical-lr } span { display: inline-block; width: 25px; height: 25px }",
    );
    let wrapper = &fx.by_id(&t, "c").children[0];
    assert_near!(wrapper.rect.h, 30.0);
    assert_near!(wrapper.rect.w, 50.0);
}

#[test]
fn auto_repeat_in_a_border_box_counts_percentage_padding_of_the_containing_block() {
    let (fx, t) = boxes(
        "<div id=p><div id=c></div></div>",
        "#p { width: 300px } #c { display: grid; box-sizing: border-box; padding: 10%; width: 200px; max-height: 200px; grid-template-rows: repeat(auto-fill, 50px) }",
    );
    assert_near!(fx.by_id(&t, "c").rect.h, 160.0);
}

#[test]
fn intrinsic_cross_limits_of_replaced_flex_items_are_their_natural_size() {
    let (fx, t) = boxes(
        "<div id=c><canvas id=a width=50 height=50 style='height: 0; min-height: max-content'></canvas></div>",
        "#c { display: flex; width: 300px } canvas { display: block }",
    );
    assert_near!(fx.by_id(&t, "a").rect.w, 50.0);
    assert_near!(fx.by_id(&t, "a").rect.h, 50.0);
}

#[test]
fn nested_stretched_flex_containers_keep_definite_percentage_heights() {
    let (fx, t) = boxes(
        "<div id=c><div><div><div id=a><div style='height: 50px'></div></div></div></div></div>",
        "#c { display: flex; width: 100px; height: 50px } #c > div { display: flex } #c div { min-width: 0; min-height: 0 } #a { height: 50%; overflow: hidden }",
    );
    assert_near!(fx.by_id(&t, "a").rect.h, 25.0);
}

#[test]
fn a_contained_drop_down_takes_its_contain_intrinsic_size() {
    let (fx, t) = boxes(
        "<select id=a><option>a rather long option label</option></select>",
        "select { contain: size; contain-intrinsic-size: 40px 0px; padding: 0; border: 0 }",
    );
    assert_near!(fx.by_id(&t, "a").rect.h, 0.0);
    assert!(fx.by_id(&t, "a").rect.w < 70.0);
}

#[test]
fn auto_layout_merges_columns_that_no_cell_starts_in() {
    let (fx, t) = boxes(
        "<table id=t><tr><td id=a colspan=10></td></tr></table>",
        "table { border-spacing: 10px } td { width: 50px; padding: 0; height: 10px }",
    );
    assert_near!(fx.by_id(&t, "t").rect.w, 70.0);
    // Two `col` elements keep the columns their cell spans.
    let (fx, t) = boxes(
        "<table id=t><col><col><tr><td id=a colspan=2 style='width: auto'></td></tr></table>",
        "table { border-spacing: 10px } td { padding: 0; height: 10px }",
    );
    assert_near!(fx.by_id(&t, "t").rect.w, 30.0);
}

#[test]
fn stretch_aligned_absolute_replaced_boxes_fill_the_inset_space() {
    let (fx, t) = boxes(
        "<div id=c><canvas id=a width=10 height=10></canvas></div>",
        "#c { position: relative; width: 60px; height: 60px } #a { position: absolute; inset: 5px 10px; justify-self: stretch; align-self: start }",
    );
    assert_near!(fx.by_id(&t, "a").rect.w, 40.0);
    assert_near!(fx.by_id(&t, "a").rect.h, 40.0);
}

#[test]
fn justify_content_right_is_line_right_along_a_vertical_main_axis() {
    let (fx, t) = boxes(
        "<div id=c><div id=a></div></div>",
        "#c { display: flex; writing-mode: vertical-rl; justify-content: right; width: 20px; height: 100px } #a { width: 20px; height: 10px }",
    );
    // (Logical space: x is the inline axis, the page's vertical one.)
    assert_near!(fx.by_id(&t, "a").rect.x, 90.0);
}

#[test]
fn baseline_of_a_block_flipped_item_is_measured_from_its_own_side() {
    let (fx, t) = boxes(
        "<div id=c><div id=a><span></span></div><div id=b><span></span><br><span></span></div></div>",
        "#c { display: flex; writing-mode: vertical-lr; align-items: baseline; width: 200px; height: 200px; font-size: 0; line-height: 40px }
         #b { writing-mode: vertical-rl } span { display: inline-block; width: 10px; height: 10px }",
    );
    // It aligns with the last-baseline group, at the far side of the line
    // (logical y is the page's x here).
    let c = fx.by_id(&t, "c");
    assert_near!(c.children[0].rect.y, 0.0);
    assert_near!(c.children[1].rect.y, 120.0);
}

#[test]
fn fixed_layout_columns_share_a_spanned_width_without_the_spacing() {
    let (fx, t) = boxes(
        "<table><tr><td colspan=2 style='width: 110px'></td><td></td></tr><tr><td id=c></td><td></td><td></td></tr></table>",
        "table { table-layout: fixed; width: 300px; border-spacing: 10px } td { padding: 0; height: 10px }",
    );
    assert_near!(fx.by_id(&t, "c").rect.w, 50.0);
}

#[test]
fn a_spanning_percentage_is_shared_by_the_columns_it_spans() {
    let (fx, t) = boxes(
        "<table><tr><td colspan=2 style='width: 40%'></td><td></td></tr><tr><td id=a><div style='width: 10px'></div></td><td id=b><div style='width: 30px'></div></td><td></td></tr></table>",
        "table { width: 400px; border-spacing: 0 } td { padding: 0; height: 10px }",
    );
    assert_near!(fx.by_id(&t, "a").rect.w, 40.0);
    assert_near!(fx.by_id(&t, "b").rect.w, 120.0);
}

#[test]
fn a_spanning_cells_width_does_not_constrain_its_merged_column() {
    let (fx, t) = boxes(
        "<table><tr><td id=a colspan=10></td><td id=b></td></tr></table>",
        "table { width: 400px; border-spacing: 20px } td { width: 50px; padding: 0; height: 10px }",
    );
    assert_near!(fx.by_id(&t, "a").rect.w, 290.0);
    assert_near!(fx.by_id(&t, "b").rect.w, 50.0);
}

#[test]
fn a_first_row_without_cells_gives_the_table_the_baseline_of_its_top() {
    let (fx, t) = boxes(
        "<table id=t><tr></tr><tr><td><div style='height: 20px'></div></td></tr></table>",
        "table { border-spacing: 10px } td { padding: 0 }",
    );
    let table = fx.by_id(&t, "t");
    assert_near!(table.first_baseline().expect("a table has a baseline") - table.rect.y, 10.0);
}

#[test]
fn an_orthogonal_flex_item_is_as_wide_as_its_lines_at_the_stretched_height() {
    let (fx, t) = boxes(
        "<div id=c><div id=a><span></span> <span></span></div><div id=b></div></div>",
        "#c { display: flex; width: 200px; height: 30px; font-size: 0 } #a { writing-mode: vertical-lr } #b { width: 10px } span { display: inline-block; width: 25px; height: 25px }",
    );
    let c = fx.by_id(&t, "c");
    assert_near!(c.children[0].rect.w, 50.0);
    assert_near!(c.children[0].rect.h, 30.0);
    assert_near!(c.children[1].rect.x, 50.0);
}

#[test]
fn a_shrink_to_fit_row_counts_the_lines_of_its_orthogonal_items_at_its_height() {
    let (fx, t) = boxes(
        "<div id=c><div id=a><span></span> <span></span></div></div>",
        "#c { display: inline-flex; height: 30px; font-size: 0 } #a { writing-mode: vertical-lr } span { display: inline-block; width: 25px; height: 25px }",
    );
    assert_near!(fx.by_id(&t, "c").rect.w, 50.0);
}

#[test]
fn a_max_content_row_in_a_grid_counts_the_lines_at_its_stretched_height() {
    let (fx, t) = boxes(
        "<div id=g><div id=c><div id=a><span></span> <span></span></div></div></div>",
        "#g { display: grid; grid-template: 30px / 200px; font-size: 0 } #c { display: flex; width: max-content } #a { writing-mode: vertical-lr } span { display: inline-block; width: 25px; height: 25px }",
    );
    assert_near!(fx.by_id(&t, "c").rect.w, 50.0);
}
