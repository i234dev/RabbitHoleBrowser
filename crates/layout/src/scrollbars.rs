//! Classic scrollbars: bars that take layout space, as desktop browsers
//! draw them (CSS Overflow 3 §3.1, CSS Scrollbars 1). An internal
//! setting, off by default: the browser's scrollbars are overlay ones,
//! which take none. With it off no box ever gets a [`Gutter`].
//!
//! A reserved bar is extra padding of the box, taken out of its content
//! box, so that sizing needs nothing new; [`LayoutBox::padding_rect`]
//! leaves it out, as the padding box ends where the bar begins.

use crate::tree::{BoxKind, LayoutBox};
use crate::DisplayItem;
use rabbithole_css::Tokenizer;
use rabbithole_gfx::{Color, Rect};
use rabbithole_style::props::keyword_props::declared;
use rabbithole_style::values::{parse_color, ColorValue};
use rabbithole_style::{BoxSizing, ComputedStyle, Direction, Length, Overflow};
use std::cell::Cell;
use std::rc::Rc;

/// Widths of `scrollbar-width: auto` and `thin`.
const WIDE: f32 = 15.0;
const THIN: f32 = 11.0;
const TRACK: Color = Color::rgb(241, 241, 241);
const THUMB: Color = Color::rgb(193, 193, 193);

rabbithole_tls::thread_local! {
    static FORCED: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Override the setting for this thread (`None`: the process's own).
pub fn set_classic_scrollbars(on: Option<bool>) {
    FORCED.with(|f| f.set(on));
}

/// Do scrollbars take layout space? `RH_CLASSIC_SCROLLBARS=1` turns that
/// on for a whole process (test runners).
pub fn classic_scrollbars() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    FORCED.with(Cell::get).unwrap_or_else(|| *ENV.get_or_init(|| std::env::var_os("RH_CLASSIC_SCROLLBARS").is_some_and(|v| v == "1")))
}

/// The scrollbar space of a box.
#[derive(Clone, Debug)]
pub(crate) struct Gutter {
    /// The box's style without the reserved space.
    pub base: Rc<ComputedStyle>,
    /// The space between the padding box and the border, per side.
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
    /// Which bars are there to draw (a stable gutter can be empty).
    pub vbar: bool,
    pub hbar: bool,
    /// The viewport's bars, on the root box: they take no space of it.
    pub viewport: (f32, f32),
}

fn bar_width(s: &ComputedStyle) -> f32 {
    match declared(s, "scrollbar-width") {
        Some("none") => 0.0,
        Some("thin") => THIN,
        _ => WIDE,
    }
}

fn eligible(b: &LayoutBox) -> bool {
    // (Table boxes have kinds of their own.)
    b.clips && matches!(b.kind, BoxKind::Block | BoxKind::InlineBlock)
}

fn scrolls(o: Overflow) -> bool {
    matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
}

/// `padding + d`.
fn grow(l: Length, d: f32) -> Length {
    match l {
        _ if d == 0.0 => l,
        Length::Px(p) => Length::Px(p + d),
        Length::Percent(p) => Length::Calc(d, p),
        Length::Calc(a, p) => Length::Calc(a + d, p),
        other => other,
    }
}

/// A content-box size minus `d`.
fn shrink(l: Length, d: f32) -> Length {
    match l {
        _ if d == 0.0 => l,
        Length::Px(p) => Length::Px((p - d).max(0.0)),
        Length::Percent(p) => Length::Calc(-d, p),
        Length::Calc(a, p) => Length::Calc(a - d, p),
        other => other,
    }
}

/// Give `b` the space of the bars wanted: `v` beside the content, `h`
/// below it. `gutter` also keeps an unused stable gutter.
fn apply(b: &mut LayoutBox, v: bool, h: bool) {
    let base = b.gutter.take().map_or_else(|| b.style.clone(), |g| g.base);
    b.style = base.clone();
    let w = bar_width(&base);
    if w == 0.0 {
        return;
    }
    let vertical = base.writing_mode.is_vertical();
    let gutter = declared(&base, "scrollbar-gutter").unwrap_or("auto");
    let stable = gutter.starts_with("stable") && (scrolls(base.overflow_x) || scrolls(base.overflow_y));
    let both = stable && gutter.ends_with("both-edges");
    let (mut left, mut right, mut top, mut bottom) = (0.0, 0.0, 0.0, 0.0);
    if v || stable && !vertical {
        if base.direction == Direction::Rtl && !vertical { left = w } else { right = w }
        if both && !vertical { (left, right) = (w, w) }
    }
    if h || stable && vertical {
        bottom = w;
        if both && vertical { top = w }
    }
    if left + right + top + bottom == 0.0 {
        return;
    }
    let mut s = (*base).clone();
    s.padding.left = grow(s.padding.left, left);
    s.padding.right = grow(s.padding.right, right);
    s.padding.top = grow(s.padding.top, top);
    s.padding.bottom = grow(s.padding.bottom, bottom);
    if s.box_sizing == BoxSizing::ContentBox {
        s.width = shrink(s.width, left + right);
        s.min_width = shrink(s.min_width, left + right);
        s.max_width = shrink(s.max_width, left + right);
        s.height = shrink(s.height, top + bottom);
        s.min_height = shrink(s.min_height, top + bottom);
        s.max_height = shrink(s.max_height, top + bottom);
    }
    b.style = Rc::new(s);
    b.gutter = Some(Box::new(Gutter { base, left, right, top, bottom, vbar: v, hbar: h, viewport: (0.0, 0.0) }));
}

/// The space a box takes before its contents are known: `overflow:
/// scroll` and `scrollbar-gutter: stable`.
pub(crate) fn reserve_static(b: &mut LayoutBox) {
    if eligible(b) {
        let (v, h) = (b.style.overflow_y == Overflow::Scroll, b.style.overflow_x == Overflow::Scroll);
        apply(b, v, h);
    }
}

/// After a layout: change the bars of an `overflow: auto` box to those its
/// contents need. True if the box must be laid out again.
pub(crate) fn fit_auto(b: &mut LayoutBox) -> bool {
    // (A box of a vertical subtree is laid out in its logical space.)
    if !eligible(b) || b.style.layout_transposed {
        return false;
    }
    let base = b.gutter.as_ref().map_or(&b.style, |g| &g.base);
    let (ox, oy) = (base.overflow_x, base.overflow_y);
    if ox != Overflow::Auto && oy != Overflow::Auto {
        return false;
    }
    let pr = b.padding_rect();
    let v = oy == Overflow::Scroll || oy == Overflow::Auto && b.scroll_height > pr.h + 0.5;
    let h = ox == Overflow::Scroll || ox == Overflow::Auto && b.scroll_width > pr.w + 0.5;
    if (v, h) == b.gutter.as_ref().map_or((false, false), |g| (g.vbar, g.hbar)) {
        return false;
    }
    let before = b.style.padding;
    apply(b, v, h);
    before != b.style.padding
}

/// The viewport's bars for a document of size `doc` in a viewport of size
/// `vp`, from the overflow that propagated to it: the space beside and
/// below the initial containing block, and which bars are drawn.
pub(crate) fn viewport_bars(root: &ComputedStyle, body: Option<&ComputedStyle>, doc: (f32, f32), vp: (f32, f32)) -> ((f32, f32), (bool, bool)) {
    let w = bar_width(root);
    if w == 0.0 {
        return ((0.0, 0.0), (false, false));
    }
    let visible = root.overflow_x == Overflow::Visible && root.overflow_y == Overflow::Visible;
    let from = body.filter(|_| visible && !root.has_containment()).filter(|s| !s.has_containment()).unwrap_or(root);
    let stable = declared(root, "scrollbar-gutter").is_some_and(|g| g.starts_with("stable"));
    let v = from.overflow_y == Overflow::Scroll || !matches!(from.overflow_y, Overflow::Hidden | Overflow::Clip) && doc.1 > vp.1 + 0.5;
    let beside = if v || stable { w } else { 0.0 };
    let h = from.overflow_x == Overflow::Scroll || !matches!(from.overflow_x, Overflow::Hidden | Overflow::Clip) && doc.0 > vp.0 + 0.5;
    ((beside, if h { w } else { 0.0 }), (v, h))
}

/// `scrollbar-color`: the thumb and the track.
fn colors(s: &ComputedStyle) -> (Color, Color) {
    let parsed = declared(s, "scrollbar-color").and_then(|v| {
        let cut = v.find(") ")? + 1;
        let color = |t: &str| match parse_color(&Tokenizer::tokenize(t)) {
            Some(ColorValue::Color(c)) => Some(c),
            _ => None,
        };
        Some((color(&v[..cut])?, color(v[cut..].trim())?))
    });
    parsed.unwrap_or((THUMB, TRACK))
}

/// The thumb along a track of length `len`: start and length.
fn thumb(len: f32, client: f32, scroll: f32, offset: f32) -> (f32, f32) {
    if scroll <= client + 0.5 || len <= 0.0 {
        return (0.0, len.max(0.0));
    }
    let size = (len * client / scroll).max(20.0).min(len);
    let at = (offset.abs() / (scroll - client)).clamp(0.0, 1.0) * (len - size);
    (at, size)
}

fn rect(out: &mut Vec<DisplayItem>, r: Rect, color: Color) {
    if r.w > 0.0 && r.h > 0.0 && color.a > 0 {
        out.push(DisplayItem::Rect { rect: r, color, radius: 0.0 });
    }
}

/// Track, thumb and corner of the bars around the scrollport `port`.
#[allow(clippy::too_many_arguments)]
fn bars(out: &mut Vec<DisplayItem>, style: &ComputedStyle, port: Rect, (vw, hh): (f32, f32), left_side: bool, scroll: (f32, f32), offset: (f32, f32)) {
    let (thumb_color, track) = colors(style);
    if vw > 0.0 {
        let x = if left_side { port.x - vw } else { port.right() };
        rect(out, Rect::new(x, port.y, vw, port.h), track);
        let (at, len) = thumb(port.h, port.h, scroll.1, offset.1);
        if scroll.1 > port.h + 0.5 {
            rect(out, Rect::new(x + 2.0, port.y + at, vw - 4.0, len), thumb_color);
        }
    }
    if hh > 0.0 {
        rect(out, Rect::new(port.x, port.bottom(), port.w, hh), track);
        let (at, len) = thumb(port.w, port.w, scroll.0, offset.0);
        if scroll.0 > port.w + 0.5 {
            rect(out, Rect::new(port.x + at, port.bottom() + 2.0, len, hh - 4.0), thumb_color);
        }
    }
    if vw > 0.0 && hh > 0.0 {
        let x = if left_side { port.x - vw } else { port.right() };
        rect(out, Rect::new(x, port.bottom(), vw, hh), track);
    }
}

/// The bars of a scrolling box.
pub(crate) fn paint(b: &LayoutBox, out: &mut Vec<DisplayItem>) {
    let Some(g) = b.gutter.as_deref() else { return };
    let left_side = g.left > 0.0 && g.right == 0.0;
    let vw = if !g.vbar { 0.0 } else if left_side { g.left } else { g.right };
    let hh = if g.hbar { g.bottom } else { 0.0 };
    bars(out, &b.style, b.padding_rect(), (vw, hh), left_side, (b.scroll_width, b.scroll_height), b.scroll_offset);
}

/// The viewport's bars, in viewport coordinates.
pub(crate) fn paint_viewport(root: &LayoutBox, out: &mut Vec<DisplayItem>, vp: (f32, f32), doc: (f32, f32), scroll: (f32, f32)) {
    let Some(g) = root.gutter.as_deref() else { return };
    let (beside, below) = g.viewport;
    let port = Rect::new(0.0, 0.0, vp.0 - beside, vp.1 - below);
    let bar = (if g.vbar { beside } else { 0.0 }, if g.hbar { below } else { 0.0 });
    if bar != (0.0, 0.0) {
        out.push(DisplayItem::PushFixed);
        bars(out, &g.base, port, bar, false, doc, scroll);
        out.push(DisplayItem::PopFixed);
    }
}
