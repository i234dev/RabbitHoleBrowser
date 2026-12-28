//! Block layout: width/height resolution, margin collapsing, floats,
//! absolute/relative positioning and the document entry point.

use crate::build::Builder;
use crate::float::Bfc;
use crate::incremental::ColumnOffsets;
use crate::text::Measurer;
use crate::tree::{BoxKind, Flow, Formatting, FragmentKind, LayoutBox, LayoutTree, Marker};
use crate::LayoutContext;
use rabbithole_gfx::{FontId, Rect};
use rabbithole_style::{BoxSizing, Clear, ComputedStyle, Edges, ItemAlign, Length, Position};
use std::collections::HashMap;
use std::rc::Rc;

// `LayoutBox::control` values.
pub(crate) const CONTROL_NONE: u8 = 1;
const CONTROL_TEXTAREA: u8 = 2;
pub(crate) const CONTROL_INPUT: u8 = 3;
const CONTROL_SELECT: u8 = 4;
const CONTROL_BUTTON: u8 = 5;

/// Containing block information passed down during layout.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Cb {
    /// Left edge of the containing block's content box.
    pub x: f32,
    /// Content width.
    pub width: f32,
    /// Content height when definite (for percentage heights).
    pub height: Option<f32>,
}

/// How to resolve `width: auto`.
#[derive(Debug, Clone, Copy)]
pub(crate) enum WidthMode {
    /// Fill the containing block (normal block-level boxes).
    Fill,
    /// Shrink-to-fit (floats, inline-blocks, absolutes).
    ShrinkToFit,
    /// Use this content width (table cells, flex items).
    Fixed(f32),
    /// Fill the table wrapper, with the caption minimum as a border-box floor.
    TableGrid(f32),
}


/// Line clamping in progress (CSS Overflow 4 §4.4: `line-clamp`).
#[derive(Debug, Clone, Default)]
pub(crate) struct ClampState {
    /// Lines that may still be shown.
    pub remaining: usize,
    /// Bottom of the last line shown, once the clamp point is reached.
    pub bottom: Option<f32>,
    /// The clamp point ended a paragraph without an ellipsis.
    pub final_hit: bool,
    /// Something follows the clamp point (it needs the block ellipsis).
    pub content_after: bool,
    /// Second pass: put the ellipsis on the clamp line even when it ends
    /// its paragraph.
    pub ellipsize_last: bool,
    /// Record line bottoms (first pass of `line-clamp: auto`).
    pub record: bool,
    pub bottoms: Vec<f32>,
    /// The bottom margin still open (collapsing) after each recorded line
    /// bottom: it collapses through the boxes that end with the line.
    pub open_margins: Vec<Margins>,
    /// `line-clamp: auto`: independent formatting contexts in the clamped
    /// flow are clamp points of their own (one unit each).
    pub auto: bool,
}

impl ClampState {
    pub fn lines(n: usize) -> Self {
        ClampState { remaining: n, ..Default::default() }
    }

    /// The clamp point was reached: what follows is hidden.
    pub fn hit(&self) -> bool {
        self.remaining == 0
    }
}

pub(crate) struct Layouter<'a> {
    pub ctx: &'a LayoutContext<'a>,
    clamped_scroll: bool,
    pub measurer: Measurer<'a>,
    /// grid/flex hook: when set, the next `layout_block` call uses this
    /// content-box height as the box's definite height (stretched flex
    /// items, grid items, definite flex main sizes in column flex).
    pub forced_content_height: Option<f32>,
    /// The boxes being laid out are in-flow children of a block container
    /// (a `stretch` height then ignores their block-axis margins).
    pub stretch_ignores_margins: (bool, bool),
    /// `text-box-trim` (CSS Inline 3 §6.1): set by a block container just
    /// before it lays out the first and the last in-flow child that is the
    /// first and the last formatted line host of a trimming ancestor.
    trim_for_child: (bool, bool),
    /// Classic scrollbars take space (off by default).
    classic_scrollbars: bool,
    /// The box being laid out again with the bars its contents need.
    fitting_scrollbars: Option<rabbithole_dom::NodeId>,
    /// The inherited trim of the box whose contents are about to be laid out.
    trim_active: (bool, bool),
    /// The trim that applies to the first and last formatted line of the
    /// block container whose contents are being laid out (its own trim and
    /// the one inherited through its block-start and block-end edges).
    pub(crate) trim_eff: (bool, bool),
    /// Flex hook: the content-box (min, max) heights of the flex container
    /// whose contents are about to be laid out with an indefinite height
    /// (single-line cross-size clamping, column main size).
    pub(crate) flex_limits: Option<(f32, f32)>,
    /// Flex hook: the `forced_content_height` of the next box is its used
    /// height but not a definite base for its children's percentages (a
    /// column item flexed in a container with an indefinite height).
    pub(crate) forced_height_indefinite: bool,
    /// Orthogonal flows (CSS Writing Modes 4 §7.3.1): the content block
    /// size of the nearest ancestor scroll container, when it has a fixed
    /// height or max-height (raised by its min-height), the available
    /// space of orthogonal boxes whose containing block size is indefinite.
    pub(crate) ortho_scroller: Option<f32>,
    /// The same from the containing block of the boxes being laid out: its
    /// max-height (raised by its min-height) when its height is indefinite.
    pub(crate) ortho_cb_max: Option<f32>,
    /// The prepared box tree contains an orthogonal flow.
    has_orthogonal_flow: bool,
    /// Flex: same-size relayouts of stretched items (for definite
    /// percentage bases) in progress.
    pub(crate) definite_relayouts: u32,
    /// Intrinsic sizing: the definite content height of the containing
    /// block of the box being measured (percentage heights of replaced
    /// elements and aspect-ratio boxes resolve against it).
    pub(crate) intrinsic_cb_h: Option<f32>,
    /// Intrinsic sizing: the containing block width of the box whose width
    /// is being computed (taken by the next measured box: the percentage
    /// min/max widths of a grid container count its automatic repetitions).
    pub(crate) intrinsic_cb_w: Option<f32>,
    /// The containing block (width, height) of the grid container whose
    /// tracks are being built, when known (percentage min/max sizes).
    pub(crate) repeat_cb: (Option<f32>, Option<f32>),
    /// The (min, max)-content widths of the box whose width is being
    /// computed, when its min/max-width uses intrinsic sizes.
    pub(crate) width_intrinsic: Option<(f32, f32)>,
    /// Intrinsic sizing: a measured box read `intrinsic_cb_h` (or a forced
    /// height); such results are not cached.
    pub(crate) intrinsic_cb_used: bool,
    /// Measuring the contents of a float (see `passthrough` in `intrinsic`).
    pub(crate) intrinsic_in_float: bool,
    /// The document is in quirks mode (percentage height calculation quirk,
    /// `html` and `body` filling the viewport).
    pub(crate) quirks: bool,
    /// Intrinsic sizing: the stretched definite height of the next box
    /// measured (a flex item in a container with a definite height).
    pub(crate) intrinsic_forced_h: Option<f32>,
    /// Floats: the height of the band beside floats that the next
    /// auto-height formatting context laid out must fit (a retry after its
    /// first layout came out taller than the space it was given).
    float_band: Option<f32>,
    /// A box is being refitted beside floats (nested layouts do not refit).
    refitting: bool,
    /// Inside the flow of a multi-column container whose columns have a
    /// known height: (flow position where its columns start, their
    /// height, their count). Nested multi-column containers break at its
    /// column ends.
    pub(crate) column_frame: Option<(f32, f32, u32)>,
    /// Recording a flow to break into columns, including balanced ones.
    pub(crate) in_column_flow: bool,
    /// The number of this layout (see `LayoutCache::pass`).
    pub(crate) pass: u32,
    /// Some content was laid out in columns.
    pub(crate) saw_columns: bool,
    /// Boxes laid out so far (measured ones included).
    pub(crate) layouts: u64,
    /// How many absolutely positioned boxes had their contents laid out (not
    /// reused): the boxes around them have relative offsets to apply again.
    abs_layouts: u64,
    /// The space really left for the first row of nested multi-column
    /// containers (by element), and whether such a correcting layout is
    /// in progress.
    pub(crate) column_rooms: Vec<(rabbithole_dom::NodeId, f32)>,
    pub(crate) column_retry: bool,
    /// Pooled working storage of flex layout.
    pub(crate) flex_scratch: Vec<crate::flex::FlexScratch>,
    /// Some absolutely positioned box has an inline element as its
    /// containing block (computed on first use; see
    /// [`Self::needs_inline_cbs`]).
    inline_cbs_needed: Option<bool>,
    /// Whether `FontContext::select_family` & co. are implemented.
    pub font_ext: bool,
    /// Cache of family-list lookups: (families joined, generic, weight, italic, stretch) → font.
    font_cache: HashMap<(String, rabbithole_gfx::Family, u16, bool, u16), FontId>,
    /// The last `font_cache` lookup: (families, generic, weight, italic, stretch) → font.
    last_font: Option<(Vec<String>, rabbithole_gfx::Family, u16, bool, u16, FontId)>,
    /// (face, feature props by address, inter-character) → feature variant
    /// (the computed styles outlive a layout pass).
    feature_cache: HashMap<(usize, usize, bool, bool), FontId>,
    /// Containing blocks of absolutely positioned grid children placed by
    /// grid lines (their grid area), set by the grid layout.
    pub(crate) abs_cb: HashMap<rabbithole_dom::NodeId, Rect>,
    /// The absolutely positioned boxes being laid out belong to a
    /// transformed containing block, which also contains fixed boxes.
    fixed_cb: bool,
    /// The viewport in the coordinates of the vertical subtree the
    /// positioned pass is in (`None`: physical, no wrapper above).
    fixed_viewport: Option<Rect>,
    anchor_areas: crate::anchor::AnchoredLayout,
    /// The margin-box width a replaced box with only an intrinsic ratio
    /// fills, while an absolutely positioned one is laid out.
    abs_fill_width: std::cell::Cell<Option<f32>>,
    /// The block children being laid out have a `-webkit-center` parent.
    center_blocks: bool,
    /// The containing block of the block children being laid out is
    /// right-to-left (over-constrained margins resolve by its direction).
    pub(crate) cb_rtl: bool,
    /// The containing block of the absolutely positioned boxes being laid
    /// out is right-to-left (over-constrained insets resolve by it).
    abs_cb_rtl: bool,
    /// The containing block of the absolutely positioned boxes being laid
    /// out is a scroll container (its scrollable overflow extends past
    /// its end edges).
    abs_cb_scroll: bool,
    /// The padding box and scrollable overflow area of the scroll container
    /// whose absolutely positioned descendants are being laid out.
    abs_cb_scrollable: Option<(Rect, Rect)>,
    /// The containing block of the absolutely positioned boxes being laid
    /// out is the initial containing block, whose scrollable overflow only
    /// extends toward the end edges of the root's writing mode.
    abs_cb_icb: bool,
    /// Size of the document that fixed boxes are positioned against: they
    /// may overflow toward the end edges only where the viewport scrolls.
    doc_extent: (f32, f32),
    /// Line clamping of a block container in progress (`line-clamp`
    /// counts the lines of its block descendants in the same formatting
    /// context).
    pub(crate) clamp: Option<ClampState>,
    /// Bounds only the new recursive subgrid contribution/transport work.
    pub(crate) grid_work: crate::grid::subgrid::WorkBudget,
    pub(crate) grid_publication: crate::grid::resolved::Publication,
    /// Grid containers laid out, plus layouts reused from entries made
    /// while grid tracks were not published: a layout that saw neither
    /// publishes nothing, so its cache entry serves both modes.
    pub(crate) grid_layouts: u64,
}

pub(crate) fn resolve_edges(e: &Edges<Length>, base: f32) -> Edges<f32> {
    Edges {
        top: e.top.resolve_or_zero(base),
        right: e.right.resolve_or_zero(base),
        bottom: e.bottom.resolve_or_zero(base),
        left: e.left.resolve_or_zero(base),
    }
}

/// Horizontal padding + border in px (percentages against `cbw`).
pub(crate) fn horizontal_extras(style: &ComputedStyle, cbw: f32) -> f32 {
    let p = resolve_edges(&style.padding, cbw);
    p.left + p.right + style.border_width.left + style.border_width.right
}

/// Vertical padding + border in px (percentages count as 0, as in
/// intrinsic sizing).
pub(crate) fn vertical_extras(style: &ComputedStyle) -> f32 {
    let p = resolve_edges(&style.padding, 0.0);
    p.top + p.bottom + style.border_width.top + style.border_width.bottom
}

/// Whether a min/max size is one of the intrinsic keywords.
#[inline]
fn keyword_limit(l: Length) -> bool {
    matches!(l, Length::MinContent | Length::MaxContent | Length::FitContent)
}

/// Whether a min/max size is an intrinsic keyword, `fit-content()` or
/// `stretch` (sizes that need more than a percentage base).
#[inline]
fn sizing_keyword(l: Length) -> bool {
    match l {
        Length::MinContent | Length::MaxContent | Length::FitContent => true,
        Length::Math(_) => rabbithole_style::is_stretch(l) || rabbithole_style::is_fit_content_fn(l) || calc_size_basis_is_intrinsic(l),
        _ => false,
    }
}

/// A `calc-size()` whose basis is a sizing keyword (or a nested calc-size
/// with one): its `size` is a content size of the box.
#[inline]
pub(crate) fn calc_size_basis_is_intrinsic(l: Length) -> bool {
    rabbithole_style::is_calc_size(l) && rabbithole_style::calc_size_needs_intrinsic(l, None)
}

/// A `calc-size()` whose `size` is the box's automatic size: it stretches
/// where an automatic size does.
#[inline]
pub(crate) fn is_auto_calc_size(l: Length) -> bool {
    rabbithole_style::is_calc_size(l) && matches!(rabbithole_style::calc_size_of(l).as_deref(), Some(rabbithole_style::MathNode::CalcSize(c)) if innermost_keyword(&c.0) == Some("auto"))
}

/// The inner size a `calc-size()` gives when the inner size its keyword
/// stands for is `inner`; `inner` itself for any other length.
#[inline]
pub(crate) fn calc_size_of_inner(l: Length, base: Option<f32>, inner: f32, border_box: bool, pb: f32) -> f32 {
    if !rabbithole_style::is_calc_size(l) {
        return inner;
    }
    let extra = if border_box { pb } else { 0.0 };
    rabbithole_style::resolve_calc_size(l, base, Some(inner + extra)).map_or(inner, |v| (v - extra).max(0.0))
}

/// Quirks mode: whether a percentage (or other containing-block relative)
/// height in `b`'s subtree resolves through `b`: on a child, or on a
/// descendant reached through automatic-height blocks and inlines that pass
/// the containing block's height on (the percentage height calculation
/// quirk). Conservative: it may answer `true` for a box that ends up not
/// passing its height. Memoized per box.
fn quirk_percent_inside(b: &LayoutBox) -> bool {
    if let Some(v) = b.quirk_percent.get() {
        return v;
    }
    let v = b.children.iter().any(|c| {
        c.style.height.has_percent()
            || c.style.min_height.has_percent()
            || c.style.max_height.has_percent()
            || (c.flow != Flow::Absolute
                && !c.wm_wrapper
                && c.style.height.is_auto()
                && (c.kind == BoxKind::Inline
                    || (matches!(c.kind, BoxKind::Block | BoxKind::InlineBlock | BoxKind::AnonymousBlock)
                        && matches!(c.formatting, Formatting::Block | Formatting::Inline)))
                && quirk_percent_inside(c))
    });
    b.quirk_percent.set(Some(v));
    v
}

/// The content height of a `stretch` box in a containing block of
/// content height `cb_h`: its margin box fills it, except in block flow,
/// where the block-axis margins are ignored for the sizing (CSS Sizing 4).
fn stretch_height(style: &ComputedStyle, cb_h: f32, pb_v: f32, ignore_margins: (bool, bool)) -> f32 {
    let m = if ignore_margins.0 { 0.0 } else { style.margin.top.resolve_or_zero(0.0) } + if ignore_margins.1 { 0.0 } else { style.margin.bottom.resolve_or_zero(0.0) };
    (cb_h - m - pb_v).max(0.0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PositionedDescendants {
    Absolute,
    AbsoluteAndFixed,
    FixedOnly,
}

/// Static-position rectangle of an absolutely positioned box (inline
/// axis) and the alignment defaults of its static parent.
#[derive(Clone, Copy)]
pub(crate) struct StaticRect {
    /// The rectangle applies (a block-level box in a block container).
    block_level: bool,
    x: f32,
    w: f32,
    rtl: bool,
    justify_items: (ItemAlign, rabbithole_style::AlignMods),
    /// The parent's inline axis is horizontal (`justify-self` aligns
    /// horizontally).
    horizontal: bool,
    /// The parent's writing mode (the alignment container's).
    wm: rabbithole_style::WritingMode,
}

/// Where an explicitly aligned absolutely positioned box goes in its free
/// space (0 = physical left/top, 1 = right/bottom); None for `normal`
/// and `stretch`, which keep the CSS 2.1 placement. `rtl` is the
/// direction of the alignment container, `own_rtl` the box's own (for
/// `self-*`); `inline` says whether this is the inline axis.
pub(crate) fn abs_align_fraction(align: ItemAlign, mods: rabbithole_style::AlignMods, rtl: bool, own_rtl: bool, inline: bool) -> Option<f32> {
    use rabbithole_style::AlignPos;
    let start = |reversed: bool| if reversed { 1.0 } else { 0.0 };
    Some(match (mods.pos, align) {
        (AlignPos::Left, _) => 0.0,
        (AlignPos::Right, _) => if inline { 1.0 } else { 0.0 },
        // (`own_rtl`: the box's own start side is the far one on this axis.)
        (AlignPos::SelfStart, _) => start(own_rtl),
        (AlignPos::SelfEnd, _) => 1.0 - start(own_rtl),
        (_, ItemAlign::FlexStart) => start(inline && rtl),
        (_, ItemAlign::FlexEnd) => 1.0 - start(inline && rtl),
        (_, ItemAlign::Center) => 0.5,
        // `last baseline` falls back to (safe) end without a baseline set.
        (_, ItemAlign::Baseline) if mods.last => 1.0 - start(inline && rtl),
        _ => return None,
    })
}

/// [`abs_align_fraction`], with the first `baseline` aligning as start.
fn abs_align_fraction_bl(align: ItemAlign, mods: rabbithole_style::AlignMods, rtl: bool, own_rtl: bool, inline: bool) -> Option<f32> {
    abs_align_fraction(align, mods, rtl, own_rtl, inline).or((align == ItemAlign::Baseline).then_some(if inline && rtl { 1.0 } else { 0.0 }))
}

/// Whether a box's own start side on a physical axis is at the high end
/// of the layout coordinate of its alignment container (for `self-start`
/// / `self-end`). `axis_horizontal`: the physical axis aligned.
pub(crate) fn self_start_is_far(cb_wm: rabbithole_style::WritingMode, item_wm: rabbithole_style::WritingMode, item_rtl: bool, axis_horizontal: bool) -> bool {
    use rabbithole_style::WritingMode as W;
    if axis_horizontal {
        let start_right = match item_wm {
            W::HorizontalTb => item_rtl,
            W::VerticalLr | W::SidewaysLr => false,
            W::VerticalRl => true,
        };
        let high_right = cb_wm != W::VerticalRl;
        start_right == high_right
    } else {
        item_wm != W::HorizontalTb && item_rtl
    }
}

/// The margin-box start of a box of margin-box size `outer` aligned with
/// fraction `f` in the inset-modified containing block `imcb` (start,
/// size), with overflow alignment (CSS Align §4.4): `unsafe` keeps the
/// position; otherwise an overflowing box stays within the union of the
/// containing block and the IMCB (`safe`: at its start edge). A scroll
/// container's scrollable overflow extends that union past its end edge.
#[allow(clippy::too_many_arguments)]
fn overflow_aligned_start(imcb: (f32, f32), cb: (f32, f32), outer: f32, f: f32, safe: bool, unsafe_: bool, start_is_end: bool, scroll: bool) -> f32 {
    let (start, size) = imcb;
    let unsafe_pos = start + (size - outer) * f;
    if unsafe_ || outer <= size {
        return unsafe_pos;
    }
    let (mut rs, mut re) = (cb.0.min(start), cb.1.max(start + size));
    if scroll {
        if start_is_end {
            rs = f32::NEG_INFINITY;
        } else {
            re = f32::INFINITY;
        }
    }
    let at_start = if start_is_end { re - outer } else { rs };
    if safe || outer > re - rs {
        at_start
    } else {
        unsafe_pos.clamp(rs, (re - outer).max(rs))
    }
}

/// A block formatting context root next to floats: its (x, y, content
/// width), narrowed or moved below them.
#[cold]
#[inline(never)]
/// `band_h` is the box's border-box height when known before its layout:
/// it must clear the floats beside all of it.
#[allow(clippy::too_many_arguments)]
fn avoid_floats(style: &ComputedStyle, bfc: &Bfc, cb: &Cb, (mut x, mut y, mut content_w): (f32, f32, f32), pb_h: f32, _ml: f32, _mr: f32, band_h: f32) -> (f32, f32, f32) {
    let cbw = cb.width;
    let mut guard = 0;
    loop {
        let (l, r) = bfc.available(y, band_h.max(1.0), cb.x, cb.width);
        if l <= cb.x && r >= cb.x + cb.width {
            break;
        }
        // The used margins of a sized box absorb the rest of the
        // containing block; next to floats only its own margins count.
        let (sml, smr) = (style.margin.left.resolve(cbw).unwrap_or(0.0), style.margin.right.resolve(cbw).unwrap_or(0.0));
        // A negative margin on the side of a float cannot pull the border
        // box over it: it counts as zero, and sets a lower bound on the
        // border box (it cannot be narrower than the margin is negative)
        // that must fit beside the float.
        let (left_float, right_float) = (l > cb.x, r < cb.x + cb.width);
        let eml = if left_float { sml.max(0.0) } else { sml };
        let emr = if right_float { smr.max(0.0) } else { smr };
        let bound = -((if left_float { sml.min(0.0) } else { 0.0 }) + (if right_float { smr.min(0.0) } else { 0.0 }));
        // The border box sits at its margin from the containing block's
        // edge, but not over a float: a margin that falls within the float's
        // space is absorbed by it (the margin boxes may overlap).
        let left_edge = if left_float { l.max(cb.x + eml) } else { cb.x + eml };
        let right_edge = if right_float { r.min(cb.x + cb.width - emr) } else { cb.x + cb.width - emr };
        let room = right_edge - left_edge;
        let fits = room > 0.0 && room + 0.01 >= bound;
        if (style.width.is_auto() || rabbithole_style::is_stretch(style.width)) && (fits || bfc.next_y(y).is_none()) {
            // (No room at all beside the floats: further down.)
            content_w = (room - pb_h).max(0.0);
            x = left_edge;
            break;
        }
        // A `stretch` minimum or maximum width fills the space beside the floats
        // (CSS Sizing 4 §stretch-fit-sizing), not the whole containing block.
        if (rabbithole_style::is_stretch(style.min_width) || rabbithole_style::is_stretch(style.max_width)) && (fits || bfc.next_y(y).is_none()) {
            if let Some(w) = style.width.resolve(cbw) {
                let mut w = if style.box_sizing == BoxSizing::BorderBox { (w - pb_h).max(0.0) } else { w };
                let space = (room - pb_h).max(0.0);
                let adj = |v: f32| if style.box_sizing == BoxSizing::BorderBox { (v - pb_h).max(0.0) } else { v };
                if rabbithole_style::is_stretch(style.max_width) { w = w.min(space); } else if let Some(m) = style.max_width.resolve(cbw) { w = w.min(adj(m)); }
                if rabbithole_style::is_stretch(style.min_width) { w = w.max(space); } else if let Some(m) = style.min_width.resolve(cbw) { w = w.max(adj(m)); }
                content_w = w;
                x = left_edge;
                break;
            }
        }
        let rtl = style.direction == rabbithole_style::Direction::Rtl;
        let outer = content_w + pb_h;
        let no_auto = !style.margin.left.is_auto() && !style.margin.right.is_auto();
        if no_auto {
            // (The margin at the inline end of a box that fits otherwise does
            // not push it down.)
            let start = if rtl { right_edge - outer } else { left_edge };
            let end = start + outer;
            let fit_right = if right_float { right_edge } else { cb.x + cb.width - smr.min(0.0) };
            if start >= left_edge - 0.01 && end <= fit_right + 0.01 {
                x = start;
                break;
            }
        } else if outer + if rtl { smr } else { sml } <= r - l + 0.01 {
            // Auto margins share the space left beside the floats.
            let free = r - l - outer - sml - smr;
            x = match (style.margin.left.is_auto(), style.margin.right.is_auto()) {
                (true, true) => l + free / 2.0,
                (true, false) => l + free,
                _ => l + sml,
            };
            break;
        }
        match bfc.next_y(y) {
            Some(ny) => y = ny,
            None => break,
        }
        guard += 1;
        if guard > 100 {
            break;
        }
    }
    (x, y, content_w)
}

/// A set of adjoining vertical margins being collapsed (CSS 2.1 §8.3.1):
/// the result is the largest positive margin plus the most negative one.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Margins {
    pos: f32,
    neg: f32,
}

impl Margins {
    pub fn of(m: f32) -> Margins {
        Margins::default().add(m)
    }

    pub fn from_pair((pos, neg): (f32, f32)) -> Margins {
        Margins { pos, neg }
    }

    pub fn pair(self) -> (f32, f32) {
        (self.pos, self.neg)
    }

    pub fn add(self, m: f32) -> Margins {
        Margins {
            pos: self.pos.max(m),
            neg: self.neg.min(m),
        }
    }

    pub fn join(self, o: Margins) -> Margins {
        Margins {
            pos: self.pos.max(o.pos),
            neg: self.neg.min(o.neg),
        }
    }

    pub fn resolve(self) -> f32 {
        self.pos + self.neg
    }
}

/// Floats whose position still depends on the margins adjoining them (no
/// in-flow content separates them from the current position).
#[derive(Debug, Clone, Copy, Default)]
struct AdjFloats {
    /// 1: left floats, 2: right floats.
    sides: u8,
    /// Sum of the floats' known margin-box widths.
    width: f32,
    /// Lowest margin-box bottom.
    bottom: f32,
}

impl AdjFloats {
    fn add(&mut self, f: &LayoutBox, cbw: f32) {
        self.sides |= if f.flow == Flow::FloatLeft { 1 } else { 2 };
        let s = &f.style;
        if let Some(w) = s.width.resolve(cbw) {
            let m = resolve_edges(&s.margin, cbw);
            let w = if s.box_sizing == BoxSizing::BorderBox { w } else { w + horizontal_extras(s, cbw) };
            self.width += w + m.left + m.right;
        }
        self.bottom = self.bottom.max(f.rect.bottom() + f.margin.bottom);
    }

    fn merge(&mut self, o: AdjFloats) {
        self.sides |= o.sides;
        self.width += o.width;
        self.bottom = self.bottom.max(o.bottom);
    }
}

/// Does a length used for `height`/`min-height` resolve to zero or auto
/// (percentages against an indefinite containing block are auto)?
fn zero_or_auto_height(l: Length, cb_h: Option<f32>) -> bool {
    match l {
        Length::Px(v) => v == 0.0,
        Length::Percent(p) => p == 0.0 || cb_h.map(|h| h * p == 0.0).unwrap_or(true),
        Length::Calc(..) | Length::Math(_) => cb_h.map(|h| l.resolve_or_zero(h) == 0.0).unwrap_or(true),
        Length::Auto => true,
        Length::MinContent | Length::MaxContent | Length::FitContent => true,
    }
}

/// Is the height of `b` (a child of a box whose height is definite when
/// `parent_definite`) definite, as a base for its children's percentage
/// offsets? [`item_height_definite`] is for flex and grid items.
fn height_definite(b: &LayoutBox, parent_definite: bool) -> bool {
    if b.kind == BoxKind::AnonymousBlock {
        return parent_definite;
    }
    let s = &b.style;
    match s.height {
        Length::Px(_) => true,
        Length::Auto | Length::MinContent | Length::MaxContent | Length::FitContent => {
            b.flow == Flow::Absolute && !s.inset.top.is_auto() && !s.inset.bottom.is_auto()
                || b.kind == BoxKind::Image
                || s.aspect_ratio().is_some()
                || b.wm_wrapper
        }
        // An absolute box's percentage height is of a padding box already
        // laid out, definite whatever its height was (CSS Position 3 §2.1).
        _ => parent_definite || b.flow == Flow::Absolute,
    }
}

/// [`height_definite`] of an item `c` of the flex or grid container `b`, whose
/// height is definite when `definite` (CSS Flexbox 1 §9.8): stretched items,
/// and those along a column of a definite height or with a definite flex basis,
/// have a definite height besides the items whose own height is. `None`: `b`
/// is no such container.
fn item_height_definite(b: &LayoutBox, c: &LayoutBox, definite: bool) -> Option<bool> {
    let row = match b.formatting {
        // A grid item's percentages are of its grid area.
        Formatting::Grid => return Some(height_definite(c, true) || b.style.writing_mode.is_vertical() || crate::flex::stretches_in_cross(c, &b.style)),
        Formatting::Flex if b.style.writing_mode.is_vertical() => return Some(true),
        Formatting::Flex => matches!(b.style.flex_direction, rabbithole_style::FlexDirection::Row | rabbithole_style::FlexDirection::RowReverse),
        _ => return None,
    };
    let sized = if row { crate::flex::stretches_in_cross(c, &b.style) } else { definite || matches!(c.style.flex_basis, Length::Px(_)) };
    Some(sized || height_definite(c, definite))
}

fn is_zero_len(l: Length) -> bool {
    match l {
        Length::Px(v) => v == 0.0,
        Length::Percent(p) => p == 0.0,
        _ => true,
    }
}

/// Would this inline content produce no line boxes (CSS 2.1 §9.4.2: lines
/// with no text, no preserved white space, no inline boxes with non-zero
/// margins/padding/borders and no other in-flow content are zero-height)?
pub(crate) fn inline_content_is_empty(b: &LayoutBox) -> bool {
    use crate::tree::InlineItem;
    use rabbithole_style::WhiteSpace;
    for it in &b.items {
        match it {
            InlineItem::Text { text, style, .. } => {
                let preserve = matches!(style.white_space, WhiteSpace::Pre | WhiteSpace::PreWrap) || style.white_space.is_break_spaces();
                let preserve_newlines = style.white_space.is_pre_line();
                for ch in text.chars() {
                    let collapsible = matches!(ch, ' ' | '\t' | '\r' | '\x0c') && !preserve || ch == '\n' && !preserve && !preserve_newlines;
                    if !collapsible {
                        return false;
                    }
                }
            }
            InlineItem::Open { style, .. } => {
                let s = style;
                if s.border_width.left > 0.0
                    || s.border_width.right > 0.0
                    || !is_zero_len(s.padding.left)
                    || !is_zero_len(s.padding.right)
                    || !is_zero_len(s.margin.left)
                    || !is_zero_len(s.margin.right)
                {
                    return false;
                }
            }
            InlineItem::Close | InlineItem::Float(_) | InlineItem::Absolute(_) => {}
            InlineItem::Atomic(_) | InlineItem::Break | InlineItem::ClearBreak(_) => return false,
        }
    }
    true
}

pub(crate) fn shrink_to_fit(min: f32, max: f32, avail: f32) -> f32 {
    min.max(avail.min(max))
}

impl<'a> Layouter<'a> {
    pub fn new(ctx: &'a LayoutContext<'a>) -> Self {
        Layouter {
            ctx,
            clamped_scroll: false,
            classic_scrollbars: crate::scrollbars::classic_scrollbars(),
            fitting_scrollbars: None,
            measurer: Measurer::new(ctx.fonts),
            forced_content_height: None,
            stretch_ignores_margins: (false, false),
            trim_for_child: (false, false),
            trim_active: (false, false),
            trim_eff: (false, false),
            flex_limits: None,
            forced_height_indefinite: false,
            ortho_scroller: None,
            ortho_cb_max: None,
            has_orthogonal_flow: false,
            definite_relayouts: 0,
            intrinsic_cb_h: None,
            intrinsic_cb_w: None,
            repeat_cb: (None, None),
            width_intrinsic: None,
            intrinsic_cb_used: false,
            intrinsic_in_float: false,
            quirks: ctx.doc.quirks_mode == rabbithole_dom::QuirksMode::Quirks,
            intrinsic_forced_h: None,
            float_band: None,
            refitting: false,
            column_frame: None,
            in_column_flow: false,
            pass: crate::incremental::next_pass(),
            saw_columns: false,
            layouts: 0,
            abs_layouts: 0,
            column_rooms: Vec::new(),
            column_retry: false,
            flex_scratch: Vec::new(),
            inline_cbs_needed: None,
            font_ext: crate::paint::font_ext_available(ctx.fonts),
            font_cache: HashMap::new(),
            last_font: None,
            feature_cache: HashMap::new(),
            abs_cb: HashMap::new(),
            fixed_cb: false,
            fixed_viewport: None,
            anchor_areas: Default::default(),
            abs_fill_width: Default::default(),
            center_blocks: false,
            cb_rtl: false,
            abs_cb_rtl: false,
            abs_cb_scroll: false,
            abs_cb_scrollable: None,
            abs_cb_icb: true,
            doc_extent: (0.0, 0.0),
            clamp: None,
            grid_work: Default::default(),
            grid_publication: Default::default(),
            grid_layouts: 0,
        }
    }

    /// Form controls that show one line of text (and keep its height when
    /// empty). A `<button>` is not one: without content its box is just its
    /// padding and border (HTML §15.5.4, as Blink and Gecko lay it out).
    fn is_line_control(&self, b: &LayoutBox) -> bool {
        let doc = self.ctx.doc;
        let Some(n) = b.node else { return false };
        match self.control_kind(b) {
            CONTROL_SELECT => doc.attr(n, "multiple").is_none() && doc.attr(n, "size").and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0) <= 1,
            CONTROL_INPUT => !matches!(crate::build::input_type(doc, n).as_str(), "checkbox" | "radio" | "range" | "color" | "image" | "hidden"),
            _ => false,
        }
    }

    /// Which form control the box's element is (`CONTROL_*`), memoized on
    /// the box: layout asks for every box, and the element's tag is
    /// usually not in the cache.
    #[inline]
    pub(crate) fn control_kind(&self, b: &LayoutBox) -> u8 {
        match b.control.get() {
            0 => {
                let k = match b.node.and_then(|n| self.ctx.doc.tag(n)) {
                    Some("textarea") => CONTROL_TEXTAREA,
                    Some("input") => CONTROL_INPUT,
                    Some("select") => CONTROL_SELECT,
                    Some("button") => CONTROL_BUTTON,
                    _ => CONTROL_NONE,
                };
                b.control.set(k);
                k
            }
            k => k,
        }
    }

    /// Font for a style: the first available family of `font-family`
    /// (web fonts / system fonts) or the generic fallback.
    pub fn font_for(&mut self, style: &ComputedStyle) -> FontId {
        self.run_font(style, false)
    }

    pub(crate) fn run_font(&mut self, style: &ComputedStyle, line_start: bool) -> FontId {
        let font = self.font_for_family(style);
        if !self.font_ext || style.font_features.is_none() && style.text_justify != 3 {
            return font;
        }
        let trim = style.font_features.as_ref().and_then(|f| f.punctuation_trim)
            .is_some_and(|(pair, start)| if line_start { start } else { pair });
        let key = (font.0, style.font_features.as_ref().map_or(0, |f| std::rc::Rc::as_ptr(f) as usize), style.text_justify == 3, trim);
        if let Some(&f) = self.feature_cache.get(&key) {
            return f;
        }
        // OpenType features (font-feature-settings, font-variant-*); text
        // justified between characters forms no ligatures (CSS Text 3 §7.3).
        let mut feats = Vec::new();
        if style.text_justify == 3 {
            feats.extend([(*b"liga", 0), (*b"clig", 0), (*b"dlig", 0), (*b"hlig", 0), (*b"calt", 0)]);
        }
        if let Some(f) = &style.font_features {
            for g in f.resolved() {
                feats.retain(|h: &rabbithole_gfx::FontFeature| h.0 != g.0);
                feats.push(g);
            }
        }
        let f = if trim { self.ctx.fonts.with_punctuation_trim(font, &feats) }
            else { self.ctx.fonts.with_features(font, &feats) };
        self.feature_cache.insert(key, f);
        f
    }

    fn font_for_family(&mut self, style: &ComputedStyle) -> FontId {
        if self.font_ext && !style.font_family_list.is_empty() {
            // Consecutive text mostly shares its font: compare with the
            // last lookup before building the cache key.
            if let Some((families, generic, weight, italic, stretch, f)) = &self.last_font {
                if *generic == style.font_family && *weight == style.font_weight && *italic == style.is_italic() && *stretch == style.font_stretch_percent() && *families == style.font_family_list {
                    return *f;
                }
            }
            let key = (style.font_family_list.join(","), style.font_family, style.font_weight, style.is_italic(), style.font_stretch_percent());
            let f = match self.font_cache.get(&key) {
                Some(f) => *f,
                None => {
                    let f = self.ctx.fonts.select_family_stretch(&style.font_family_list, style.font_family, style.font_weight, style.is_italic(), style.font_stretch_percent());
                    self.font_cache.insert(key, f);
                    f
                }
            };
            self.last_font = Some((style.font_family_list.clone(), style.font_family, style.font_weight, style.is_italic(), style.font_stretch_percent(), f));
            return f;
        }
        self.ctx.fonts.select(style.font_family, style.font_weight, style.is_italic())
    }

    /// Does `font` need a synthetic slant for an italic request?
    pub fn synthetic_oblique(&self, font: FontId, style: &ComputedStyle) -> bool {
        style.is_italic() && style.font_synthesis_style && self.font_ext && self.ctx.fonts.needs_synthetic_italic(font, true)
    }

    pub fn layout_document(&mut self) -> LayoutTree {
        self.layout_document_with(None)
    }

    /// Lay out the document, taking unchanged boxes from `reuse`.
    pub(crate) fn layout_document_with(&mut self, reuse: Option<&crate::incremental::Reuse>) -> LayoutTree {
        let initial = self.layout_pass(reuse);
        if self.classic_scrollbars {
            if let Some(tree) = self.with_viewport_scrollbars(&initial) {
                return tree;
            }
        }
        if !self.ctx.styles.any_position_area { return initial; }
        let remembered = crate::anchor::remembered_choices(self.ctx);
        // (Orders other than `normal` choose anew each time.)
        let mut choices: HashMap<_,_> = remembered.iter().filter_map(|(&id,&choice)| Some((id,choice?)))
            .filter(|((node,pseudo),_)| match pseudo {
                None => self.ctx.styles.get(*node),
                Some(p) => self.ctx.styles.pseudo(*node,*p),
            }.is_some_and(|s| s.position_try_order == rabbithole_style::props::anchor::TryOrder::Normal))
            .collect();
        let mut restarted = std::collections::HashSet::new();
        let mut areas = crate::anchor::placements(self.ctx,&initial,&choices);
        let targets = areas.fallback_targets.clone();
        let mut pending = std::mem::take(&mut areas.fallback_targets);
        let mut best = HashMap::new();
        let mut tree = initial;
        loop {
            let mut available = std::mem::take(&mut areas.available_space);
            let mut viewport_anchored = areas.viewport_anchored;
            let mut physical: HashMap<crate::AnchorKey,Rect> = areas.areas.iter().map(|(id,p)| (*id,p.physical)).collect();
            if !areas.is_empty() {
                let mut passes = if areas.chained { 3 } else { 0 };
                loop {
                    let mut positioned = Self::new(self.ctx);
                    positioned.anchor_areas = areas;
                    tree = positioned.layout_pass(None);
                    tree.resolved_anchor_styles = positioned.anchor_areas.lengths;
                    if passes == 0 { break; }
                    passes -= 1;
                    // Anchors that are themselves anchored have moved.
                    areas = crate::anchor::placements(self.ctx,&tree,&choices);
                    available = std::mem::take(&mut areas.available_space);
                    viewport_anchored = areas.viewport_anchored;
                    physical = areas.areas.iter().map(|(id,p)| (*id,p.physical)).collect();
                }
                tree.viewport_anchored = viewport_anchored;
            } else if !choices.is_empty() || !tree.resolved_anchor_styles.is_empty() {
                tree = Self::new(self.ctx).layout_pass(None);
            }
            if !crate::anchor::advance_fallbacks(self.ctx,&tree,&mut pending,&remembered,&mut restarted,&mut choices,&available,&mut best,&physical) {
                crate::anchor::hide_targets(self.ctx,&mut tree,&physical);
                tree.applied_fallbacks = crate::anchor::applied_fallbacks(self.ctx,&choices);
                crate::anchor::remember_choices(self.ctx,&tree,&targets,&choices);
                return tree;
            }
            areas = crate::anchor::placements(self.ctx,&tree,&choices);
        }
    }

    /// Lay the document out again beside the viewport's classic
    /// scrollbars, if it has any: they narrow the initial containing block.
    fn with_viewport_scrollbars(&mut self, first: &LayoutTree) -> Option<LayoutTree> {
        let vp = (self.ctx.viewport_width, self.ctx.viewport_height);
        let body = self.ctx.doc.body().and_then(|n| self.ctx.styles.get(n));
        let base = first.root.gutter.as_ref().map_or(&first.root.style, |g| &g.base);
        let (space, shown) = crate::scrollbars::viewport_bars(base, body.map(|s| &**s), (first.width, first.height), vp);
        if space == (0.0, 0.0) {
            return None;
        }
        let ctx = LayoutContext { viewport_width: vp.0 - space.0, viewport_height: vp.1 - space.1, ..*self.ctx };
        let mut tree = Layouter::new(&ctx).layout_pass(None);
        let style = tree.root.style.clone();
        tree.root.gutter = Some(Box::new(crate::scrollbars::Gutter { base: style, left: 0.0, right: 0.0, top: 0.0, bottom: 0.0, vbar: shown.0, hbar: shown.1, viewport: space }));
        Some(tree)
    }

    fn layout_pass(&mut self, reuse: Option<&crate::incremental::Reuse>) -> LayoutTree {
        let debug = crate::incremental::debug_timing();
        let t0 = std::time::Instant::now();
        let builder = Builder::new(self.ctx, reuse);
        let mut raw_root = builder.build_root();
        self.anchor_areas.apply_lengths(&mut raw_root);
        let (mut root, has_orthogonal_flow) = crate::wm::prepare(raw_root, self.ctx.doc.body());
        self.has_orthogonal_flow = has_orthogonal_flow;
        let t_build = t0.elapsed();
        let uses_counters = builder.uses_counters();
        let vp_w = self.ctx.viewport_width.max(1.0);
        let vp_h = self.ctx.viewport_height.max(1.0);
        let cb = Cb {
            x: 0.0,
            width: vp_w,
            height: Some(vp_h),
        };
        let mut bfc = Bfc::new();
        let top = self.effective_top_margin(&root, cb.width);
        self.layout_block(&mut root, &cb, top, &mut bfc, WidthMode::Fill);
        let t_layout = t0.elapsed();
        let mut doc_h = (root.rect.bottom() + root.collapsed_bottom_margin.max(0.0)).max(vp_h);
        // The initial containing block has the size of the viewport, not of the document.
        let icb = Rect::new(0.0, 0.0, vp_w, vp_h);
        if root.style.position == Position::Static {
            self.doc_extent = (root.rect.right().max(vp_w), doc_h);
            self.layout_abs_descendants(&mut root, icb);
        }
        let root_definite = height_definite(&root, true);
        self.apply_relative(&mut root, vp_w, Some(vp_h), root_definite, false);
        if self.ctx.styles.any_motion_path { crate::motion::apply(&root, Rect::new(0.0, 0.0, vp_w, vp_h)); }
        // Boxes broken into columns or moved along a path are changed in
        // place: nothing is kept then.
        let keep = !self.saw_columns && !self.ctx.styles.any_motion_path;
        if !keep {
            forget_extents(&root);
        }
        let (max_r, max_b) = bounds(&root, keep);
        debug_assert_eq!((max_r, max_b), bounds(&root, false), "kept extents");
        doc_h = doc_h.max(max_b);
        let (mut doc_w, mut scroll_left) = (vp_w.max(max_r.min(100_000.0)), 0.0);
        // A vertical root is one transposed box to `bounds`: measure its
        // contents (CSS Overflow 3 §2: the viewport scrolls the root's
        // overflow, from the origin its writing mode sets).
        if let Some([left, _, right, bottom]) = root.wm_transform.and_then(|_| document_extent(&root)) {
            // (A clockwise turn: `vertical-rl` and `sideways-rl`.)
            if root.wm_kind == crate::tree::WmKind::Cw {
                // Overflow past the right edge is before the origin.
                scroll_left = (-left).clamp(0.0, 100_000.0);
                doc_w = vp_w;
            } else {
                doc_w = vp_w.max(right.min(100_000.0));
            }
            doc_h = doc_h.max(bottom.min(100_000.0));
        }
        if debug {
            let fresh = crate::incremental::BUILD_STATS.with(|c| c.replace(0));
            eprintln!("[layout] build {:?} ({fresh} fresh elements), block layout {:?}, abs+relative+bounds {:?}", t_build, t_layout - t_build, t0.elapsed() - t_layout);
        }
        LayoutTree {
            root,
            width: doc_w,
            height: doc_h,
            viewport: (vp_w, vp_h),
            scroll_left,
            uses_counters,
            resolved_anchor_styles: Default::default(),
            anchor_hidden: Vec::new(),
            applied_fallbacks: Default::default(),
            viewport_anchored: false,
            clamped_scroll: self.clamped_scroll,
            fragmented: Default::default(),
            lookup: Default::default(),
            scroll_backgrounds: Default::default(),
        }
    }

    /// Top margin of a block after collapsing with its first descendants.
    pub fn effective_top_margin(&self, b: &LayoutBox, cbw: f32) -> f32 {
        self.top_margins(b, cbw, None).resolve()
    }

    /// Width of `b`'s content box for resolving its children's percentage
    /// margins ahead of layout (approximate: ignores floats and shrink-to-fit).
    fn inner_width_estimate(&self, b: &LayoutBox, cbw: f32) -> f32 {
        let inner_w = (cbw - horizontal_extras(&b.style, cbw) - b.style.margin.left.resolve_or_zero(cbw) - b.style.margin.right.resolve_or_zero(cbw)).max(0.0);
        if rabbithole_style::is_stretch(b.style.width) {
            return inner_w;
        }
        if matches!(b.style.width, Length::FitContent | Length::MinContent | Length::MaxContent) && Self::has_no_intrinsic_width(b) {
            return 0.0;
        }
        b.style.width.resolve(cbw).unwrap_or(inner_w)
    }

    /// Does `b` hold nothing that gives it an intrinsic width (only empty
    /// blocks without a definite width, and no line content)?
    fn has_no_intrinsic_width(b: &LayoutBox) -> bool {
        match b.formatting {
            Formatting::Inline => inline_content_is_empty(b),
            Formatting::Block => b.children.iter().all(|c| {
                c.is_in_flow()
                    && matches!(c.kind, BoxKind::Block | BoxKind::AnonymousBlock)
                    && matches!(c.style.width, Length::Auto | Length::Percent(_))
                    && (c.style.min_width.is_auto() || matches!(c.style.min_width, Length::Px(v) if v == 0.0))
                    && Self::has_no_intrinsic_width(c)
            }),
            _ => false,
        }
    }

    /// Definite content height of `b` for its children's percentages.
    fn inner_height_estimate(&self, b: &LayoutBox, cb_h: Option<f32>) -> Option<f32> {
        match b.style.height {
            Length::Px(v) => Some(v),
            Length::Percent(p) => cb_h.map(|h| h * p / 100.0),
            l @ (Length::Calc(..) | Length::Math(_)) => cb_h.map(|h| l.resolve_or_zero(h)),
            _ => None,
        }
    }

    /// The margins adjoining `b`'s top margin from the inside: its own top
    /// margin, its first in-flow child's (recursively, while no border,
    /// padding or BFC boundary separates them) and the margins of empty
    /// blocks collapsing through on the way (CSS 2.1 §8.3.1).
    pub(crate) fn top_margins(&self, b: &LayoutBox, cbw: f32, cb_h: Option<f32>) -> Margins {
        self.measure_top_margins(b, cbw, cb_h).0
    }

    /// Measure the adjoining top margins and whether they collapse through
    /// the box together. Computing emptiness separately at every link of
    /// the leading margin chain repeatedly walks the same descendants.
    fn measure_top_margins(&self, b: &LayoutBox, cbw: f32, cb_h: Option<f32>) -> (Margins, bool) {
        use rabbithole_style::{MARGIN_TRIM_BLOCK_END, MARGIN_TRIM_BLOCK_START};

        let top = Margins::of(b.style.margin.top.resolve_or_zero(cbw));
        let through_margins = || top.add(b.style.margin.bottom.resolve_or_zero(cbw));
        let mut through = self.can_collapse_through(b, cbw, cb_h);
        if b.formatting != Formatting::Block {
            let through = through && b.formatting == Formatting::Inline && inline_content_is_empty(b);
            return (if through { through_margins() } else { top }, through);
        }
        let trim = b.style.margin_trim;
        let mut leading = trim & MARGIN_TRIM_BLOCK_START == 0 && b.flow.is_in_flow() && self.top_collapsible(b, cbw);
        if !through && !leading {
            return (top, false);
        }
        let inner_w = self.inner_width_estimate(b, cbw);
        let inner_h = self.inner_height_estimate(b, cb_h);
        let mut empty_children = Margins::default();
        let mut leading_margins = Margins::default();
        let mut adj = AdjFloats::default();
        for child in b.children.iter() {
            if matches!(child.flow, Flow::FloatLeft | Flow::FloatRight) {
                adj.add(child, inner_w);
                continue;
            }
            if !child.is_in_flow() {
                continue;
            }
            leading &= Self::can_adjoin_block_top(child);
            if !through && !leading {
                break;
            }
            if self.separated_from_floats(child, inner_w, adj) {
                // Its margin stays below the floats instead of collapsing
                // with the margins they adjoin.
                through = false;
                leading = false;
                break;
            }
            let (margin, empty) = self.measure_top_margins(child, inner_w, inner_h);
            if empty {
                adj.merge(self.adjoining_floats(child, inner_w));
            }
            if through && empty {
                empty_children = empty_children.join(margin);
            }
            through &= empty;
            if leading {
                if empty && child.style.clear != Clear::None {
                    leading = false;
                } else {
                    leading_margins = leading_margins.join(margin);
                    leading = empty;
                }
            }
        }
        if through {
            let outer = through_margins();
            let trimmed = trim & (MARGIN_TRIM_BLOCK_START | MARGIN_TRIM_BLOCK_END) != 0;
            (if trimmed { outer } else { outer.join(empty_children) }, true)
        } else {
            (top.join(leading_margins), false)
        }
    }

    /// The floats inside the empty block `b` that adjoin its margins.
    fn adjoining_floats(&self, b: &LayoutBox, cbw: f32) -> AdjFloats {
        let mut adj = AdjFloats::default();
        for c in &b.children {
            match c.flow {
                Flow::FloatLeft | Flow::FloatRight => adj.add(c, cbw),
                Flow::InFlow if Self::can_adjoin_block_top(c) => adj.merge(self.adjoining_floats(c, cbw)),
                _ => {}
            }
        }
        adj
    }

    /// Must `child` be separated from the floats `adj` adjoining its top
    /// margin, so that its margin does not pull them down? That is so when
    /// it clears them (CSS 2.1 §9.5.2 clearance) or is a new formatting
    /// context with a margin that cannot fit beside them.
    fn separated_from_floats(&self, child: &LayoutBox, cbw: f32, adj: AdjFloats) -> bool {
        if adj.sides == 0 || !child.is_in_flow() || !Self::can_adjoin_block_top(child) {
            return false;
        }
        if Self::clears_sides(child.style.clear, adj.sides) {
            return true;
        }
        if !child.bfc_root || child.style.margin.top.resolve_or_zero(cbw) == 0.0 {
            return false;
        }
        let s = &child.style;
        let Some(w) = s.width.resolve(cbw) else { return false };
        let m = resolve_edges(&s.margin, cbw);
        let w = if s.box_sizing == BoxSizing::BorderBox { w } else { w + horizontal_extras(s, cbw) };
        w + m.left + m.right + adj.width > cbw + 0.01
    }

    fn clears_sides(clear: Clear, sides: u8) -> bool {
        match clear {
            Clear::None => false,
            Clear::Left => sides & 1 != 0,
            Clear::Right => sides & 2 != 0,
            Clear::Both => sides != 0,
        }
    }

    fn can_adjoin_block_top(b: &LayoutBox) -> bool {
        matches!(b.kind, BoxKind::Block | BoxKind::AnonymousBlock | BoxKind::Table | BoxKind::Image)
    }

    /// Margins of `b`'s leading in-flow children that adjoin its content
    /// top: empty blocks collapsing through, then the first non-empty one's
    /// top margin chain.
    fn leading_child_margins(&self, b: &LayoutBox, inner_w: f32, inner_h: Option<f32>) -> Margins {
        let mut m = Margins::default();
        if b.style.margin_trim & rabbithole_style::MARGIN_TRIM_BLOCK_START != 0 {
            // `margin-trim: block-start`: they are trimmed to zero.
            return m;
        }
        for child in b.children.iter().filter(|child| child.is_in_flow()) {
            if !Self::can_adjoin_block_top(child) {
                break;
            }
            let (margin, empty) = self.measure_top_margins(child, inner_w, inner_h);
            if empty && child.style.clear != Clear::None {
                break;
            }
            m = m.join(margin);
            if !empty {
                break;
            }
        }
        m
    }

    fn can_collapse_through(&self, b: &LayoutBox, cbw: f32, cb_h: Option<f32>) -> bool {
        if !b.flow.is_in_flow() || b.bfc_root || !matches!(b.kind, BoxKind::Block | BoxKind::AnonymousBlock) {
            return false;
        }
        let s = &b.style;
        // (A `stretch` size is zero when the margins fill the containing
        // block; a zero `max-height` makes the used height zero.)
        let stretch_zero = |none: bool| cb_h.map_or(none, |h| stretch_height(s, h, 0.0, self.stretch_ignores_margins) == 0.0);
        let zero = |l: Length| if rabbithole_style::is_stretch(l) { stretch_zero(true) } else { zero_or_auto_height(l, cb_h) };
        let max_zero = match s.max_height {
            Length::Auto => false,
            l if rabbithole_style::is_stretch(l) => stretch_zero(false),
            Length::Px(v) => v == 0.0,
            Length::Percent(p) => cb_h.is_some_and(|h| h * p == 0.0),
            l @ (Length::Calc(..) | Length::Math(_)) => cb_h.is_some_and(|h| l.resolve_or_zero(h) == 0.0),
            _ => false,
        };
        (zero(s.height) || max_zero) && zero(s.min_height)
            && !(s.border_width.top > 0.0 || s.border_width.bottom > 0.0)
            // (A percentage resolves against the containing block's width,
            // so it is zero when that is.)
            && s.padding.top.resolve_or_zero(cbw) == 0.0 && s.padding.bottom.resolve_or_zero(cbw) == 0.0
    }

    /// Is `b` an empty block whose top and bottom margins are adjoining
    /// (zero/auto height, zero min-height, no borders/padding vertically,
    /// no line boxes and only such children; not a BFC root)?
    pub(crate) fn collapses_through(&self, b: &LayoutBox, cbw: f32, cb_h: Option<f32>) -> bool {
        if !self.can_collapse_through(b, cbw, cb_h) {
            return false;
        }
        match b.formatting {
            Formatting::Inline => inline_content_is_empty(b),
            Formatting::Block => {
                let inner_h = self.inner_height_estimate(b, cb_h);
                let inner_w = self.inner_width_estimate(b, cbw);
                b.children.iter().filter(|c| c.is_in_flow()).all(|c| self.collapses_through(c, inner_w, inner_h))
            }
            _ => false,
        }
    }

    /// [`Self::intrinsic_in`] of a box whose width is computed in a
    /// containing block `cbw` wide.
    pub(crate) fn intrinsic_for_width(&mut self, b: &mut LayoutBox, cbw: f32, cb_h: Option<f32>) -> (f32, f32) {
        self.intrinsic_cb_w = Some(cbw);
        let r = self.intrinsic_in(b, cb_h);
        self.intrinsic_cb_w = None;
        r
    }

    /// The root element or the body: their overflow belongs to the viewport.
    fn is_root_or_body(&self, b: &LayoutBox) -> bool {
        b.node.is_some_and(|n| Some(n) == self.ctx.doc.html_element() || Some(n) == self.ctx.doc.body())
    }

    fn top_collapsible(&self, b: &LayoutBox, cbw: f32) -> bool {
        !b.bfc_root
            // A line-clamp container contains the margins of its contents
            // (CSS Overflow 4 §4.4).
            && (b.style.line_clamp.is_none() || b.style.continuation == rabbithole_style::Continuation::Legacy)
            && b.formatting == Formatting::Block
            && b.style.padding.top.resolve_or_zero(cbw) == 0.0
            && b.style.border_width.top == 0.0
    }

    /// Lay out `b` as a block-level box whose border-box top is at `top`.
    #[inline]
    pub fn layout_block(&mut self, b: &mut LayoutBox, cb: &Cb, top: f32, bfc: &mut Bfc, mode: WidthMode) {
        self.layout_block_measuring_content(b, cb, top, bfc, mode);
    }

    /// Return the laid-out content's block extent before enforcing this
    /// box's used height. Table cells use it to place their contents
    /// inside the row without changing the row's height.
    pub(crate) fn layout_block_measuring_content(&mut self, b: &mut LayoutBox, cb: &Cb, top: f32, bfc: &mut Bfc, mode: WidthMode) -> f32 {
        self.layouts += 1;
        // What was done to the box after its last layout is undone by the
        // new one: its relative offset, and its pieces in columns.
        b.rel_applied = (0.0, 0.0);
        b.rel_basis = None;
        b.col_pieces = None;
        if b.wm_wrapper {
            self.forced_height_indefinite = false;
            let forced = self.forced_content_height.take();
            self.layout_wm_wrapper(b, cb, top, mode, forced);
            return b.content_rect.h;
        }
        // An independent formatting context does not take part in an
        // ancestor's line clamping.
        if b.bfc_root && self.clamp.is_some() {
            let saved = self.clamp.take();
            let content_h = self.layout_block_measuring_content(b, cb, top, bfc, mode);
            self.clamp = saved;
            return content_h;
        }
        let forced_h = self.forced_content_height.take(); // grid/flex hook
        let trim_in = std::mem::take(&mut self.trim_for_child);
        // (Only for contents that read percentages against it: a row flex or grid
        // container needs its forced height as its own content height.)
        let forced_indefinite = std::mem::take(&mut self.forced_height_indefinite)
            && forced_h.is_some()
            && !(b.formatting == Formatting::Grid
                || (b.formatting == Formatting::Flex && matches!(b.style.flex_direction, rabbithole_style::FlexDirection::Row | rabbithole_style::FlexDirection::RowReverse)));
        // Where the contents' origin is now (for reuse by translation): the
        // current content box (relative offsets included) minus the scroll
        // offset already applied to the contents. Reuse first translates
        // them back to their unscrolled origin, then applies the new offset.
        let prev_cache = b.layout_cache.take();
        let layouts = self.layouts;
        let prev_origin = (b.content_rect.x - b.scroll_offset.0, b.content_rect.y - b.scroll_offset.1);
        b.scroll_offset = (0.0, 0.0);
        if b.formatting == Formatting::Table && b.style.border_collapse {
            // Collapsed borders change the table's (and cells') border widths.
            self.resolve_collapsed_borders(b);
        }
        let style = b.style.clone();
        // The table cell height box sizing quirk: in quirks mode a cell's
        // `height` always includes its padding and border.
        let hstyle = if self.quirks && b.kind == BoxKind::TableCell && style.box_sizing == BoxSizing::ContentBox {
            let mut st = (*style).clone();
            st.box_sizing = BoxSizing::BorderBox;
            Rc::new(st)
        } else {
            style.clone()
        };
        let cbw = cb.width;
        let pad = resolve_edges(&style.padding, cbw);
        let bw = style.border_width;
        let pb_h = pad.left + pad.right + bw.left + bw.right;
        let pb_v = pad.top + pad.bottom + bw.top + bw.bottom;
        let ml = style.margin.left.resolve(cbw);
        let mr = style.margin.right.resolve(cbw);
        let mt = style.margin.top.resolve_or_zero(cbw);
        let mb = style.margin.bottom.resolve_or_zero(cbw);

        let mut mode = mode;
        let fitted_table = b.formatting == Formatting::Table && matches!(mode, WidthMode::Fill) && style.width.is_auto();
        if fitted_table {
            mode = WidthMode::ShrinkToFit;
        }
        let (mut content_w, ml, mr, mut replaced_h) = if b.formatting == Formatting::TableWrapper {
            // The wrapper is as wide as its table; auto margins center it.
            let avail = cbw - ml.unwrap_or(0.0) - mr.unwrap_or(0.0);
            let w = self.wrapped_table_width(b, avail, mode);
            let rem = cbw - w;
            let (l, r) = match (mode, ml, mr) {
                (WidthMode::Fill, None, None) if rem > 0.0 => (rem / 2.0, rem / 2.0),
                (WidthMode::Fill, None, Some(r)) => ((rem - r).max(0.0), r),
                (WidthMode::Fill, Some(l), _) => (l, rem - l),
                (_, l, r) => (l.unwrap_or(0.0), r.unwrap_or(0.0)),
            };
            (w, l, r, None)
        } else if b.kind == BoxKind::Image {
            let (w, h) = self.replaced_size(b, Some(cbw), cb.height, pb_h);
            let rem = cbw - w - pb_h;
            // Auto margins of a block-level image in normal flow share the
            // remaining space; a floated image's auto margins are zero.
            let in_flow = style.display.is_block_level() && matches!(mode, WidthMode::Fill) && !matches!(b.flow, Flow::FloatLeft | Flow::FloatRight);
            let (l, r) = match (ml, mr) {
                (None, None) if in_flow && rem > 0.0 => (rem / 2.0, rem / 2.0),
                (None, Some(r)) if in_flow => ((rem - r).max(0.0), r),
                (l, r) => (l.unwrap_or(0.0), r.unwrap_or(0.0)),
            };
            (w, l, r, Some(h))
        } else {
            // A height imposed by the parent (an absolutely positioned box
            // between `top` and `bottom`) is definite for the percentage
            // heights of the contents its shrink-to-fit width measures.
            let forced_intrinsic = forced_h.is_some() && matches!(mode, WidthMode::ShrinkToFit);
            if forced_intrinsic {
                self.intrinsic_forced_h = forced_h;
            }
            let (w, l, r) = self.compute_width(b, cbw, cb.height, pb_h, ml, mr, mode);
            if forced_intrinsic {
                self.intrinsic_forced_h = None;
            }
            // A table in normal flow is as wide as its contents, and then is
            // placed as a box of that width (CSS 2.1 §10.3.3, §17.5.2).
            let rem = cbw - w - pb_h;
            let (l, r) = match (ml, mr) {
                _ if !fitted_table => (l, r),
                (Some(l), Some(r)) if self.center_blocks => {
                    let start = ((rem - l - r) / 2.0).max(0.0) + l;
                    (start, rem - start)
                }
                (None, None) if rem > 0.0 => (rem / 2.0, rem / 2.0),
                (None, Some(r)) => ((rem - r).max(0.0), r),
                (Some(_), Some(r)) if self.cb_rtl => (rem - r, r),
                _ => (l, r),
            };
            (w, l, r, None)
        };
        b.margin = Edges {
            top: mt,
            right: mr,
            bottom: mb,
            left: ml,
        };

        let mut x = cb.x + ml;
        let mut y = top;
        if style.clear != Clear::None {
            y = y.max(bfc.clear_y(style.clear));
        }
        // A BFC root placed next to floats narrows (or moves below them).
        // (Block-level tables too: they are as wide as their contents.)
        let table = matches!(b.formatting, Formatting::Table | Formatting::TableWrapper) && b.kind != BoxKind::InlineBlock && style.display.is_block_level();
        // An auto-height formatting context placed beside floats is checked
        // against them again once its height is known.
        let mut recheck_floats = false;
        if b.bfc_root && b.flow.is_in_flow() && (matches!(mode, WidthMode::Fill) || table) && !bfc.is_empty() {
            let known_h = self.resolve_height(&hstyle, cb.height, pb_v);
            recheck_floats = known_h.is_none() && forced_h.is_none() && !self.refitting;
            let band_h = known_h.map(|h| h + pb_v).or(self.float_band.take()).unwrap_or(1.0);
            if table {
                (x, y, content_w) = self.table_beside_floats(b, bfc, cb, (x, y, content_w), pb_h, band_h, mode);
            } else {
                (x, y, content_w) = avoid_floats(&style, bfc, cb, (x, y, content_w), pb_h, ml, mr, band_h);
            }
        }

        // A replaced box stretched to the space beside floats keeps its
        // ratio at the narrower width.
        if b.kind == BoxKind::Image && rabbithole_style::is_stretch(style.width) && replaced_h.is_some() {
            let (w2, h2) = self.replaced_size(b, Some(content_w + pb_h + ml + mr), cb.height, pb_h);
            if (w2 - content_w).abs() < 0.5 {
                replaced_h = Some(h2);
            }
        }
        b.rect = Rect::new(x, y, content_w + pb_h, 0.0);
        b.content_rect = Rect::new(x + bw.left + pad.left, y + bw.top + pad.top, content_w, 0.0);

        // A definite `height` is clamped by `min-height`/`max-height` before
        // the contents resolve percentages against it.
        let mut explicit_h = forced_h.or(replaced_h).or_else(|| self.resolve_height(&hstyle, cb.height, pb_v).map(|h| self.clamp_height(&hstyle, h, cb.height, pb_v))); // grid/flex hook
        // A flex or grid container's contents lay out in the height a
        // keyword `min-height`/`max-height` leaves (CSS Sizing 3 §5.1).
        if forced_h.is_none() && matches!(b.formatting, Formatting::Flex | Formatting::Grid) && (keyword_limit(style.min_height) || keyword_limit(style.max_height)) {
            if let Some(h) = explicit_h {
                explicit_h = Some(self.clamp_to_content_height(b, cb, content_w, h));
            }
        }
        // A `<textarea>` with an auto height is `rows` lines tall (2 by
        // default), whatever its value.
        if explicit_h.is_none() && b.pseudo.is_none() && self.control_kind(b) == CONTROL_TEXTAREA && !style.field_sizing_content() {
            explicit_h = self.textarea_height(b, &style);
        }
        // `aspect-ratio` with an auto height derives it from the width.
        if explicit_h.is_none() && b.kind != BoxKind::Image {
            if let Some(ratio) = style.aspect_ratio() {
                let (w, h_extra) = if style.box_sizing == BoxSizing::BorderBox && !style.aspect_ratio_auto { (content_w + pb_h, pb_v) } else { (content_w, 0.0) };
                let auto_h = (w / ratio - h_extra).max(0.0);
                // `height: calc-size(auto, ...)`: the expression of the height
                // the ratio gives (in the box-sizing box).
                let by_ratio = match rabbithole_style::calc_size_of(style.height).as_deref() {
                    Some(rabbithole_style::MathNode::CalcSize(c)) if innermost_keyword(&c.0) == Some("auto") => {
                        let border_box = style.box_sizing == BoxSizing::BorderBox;
                        let size = if border_box { auto_h + pb_v } else { auto_h };
                        rabbithole_style::resolve_calc_size(style.height, cb.height, Some(size)).map(|v| if border_box { (v - pb_v).max(0.0) } else { v.max(0.0) })
                    }
                    _ => None,
                };
                explicit_h = Some(by_ratio.unwrap_or(auto_h));
            }
        }
        // The base of the contents' percentage heights. Anonymous block
        // boxes are transparent to it (CSS 2.1 §10.5).
        // (Only when a child uses it, so the box's layout cache stays keyed
        // on an indefinite height otherwise.)
        // (Without a containing-block height there is nothing to pass.)
        let anonymous = b.kind == BoxKind::AnonymousBlock
            && cb.height.is_some()
            && matches!(b.formatting, Formatting::Block | Formatting::Inline)
            && b.children.iter().any(|c| c.style.height.has_percent() || c.style.min_height.has_percent() || c.style.max_height.has_percent());
        // Quirks mode: the `html` and `body` elements with an automatic height
        // fill the viewport (HTML quirks §3.x), their contents resolving
        // percentage heights against that; other automatic-height blocks
        // let percentage heights through to the nearest definite height
        // (the percentage height calculation quirk).
        let quirk_fill = if self.quirks
            && explicit_h.is_none()
            && forced_h.is_none()
            && b.kind == BoxKind::Block
            && b.flow.is_in_flow()
            && b.formatting == Formatting::Block
            && style.height.is_auto()
            && self.is_root_or_body(b)
        {
            cb.height.map(|h| (h - mt - mb - pb_v).max(0.0))
        } else {
            None
        };
        let quirk_pass = self.quirks
            && quirk_fill.is_none()
            && cb.height.is_some()
            && explicit_h.is_none()
            && forced_h.is_none()
            && !b.wm_wrapper
            && b.flow != Flow::Absolute
            && style.height.is_auto()
            && matches!(b.formatting, Formatting::Block | Formatting::Inline)
            && matches!(b.kind, BoxKind::Block | BoxKind::InlineBlock | BoxKind::AnonymousBlock)
            // (Only when a percentage height inside uses it, as for anonymous
            // blocks above: otherwise the layout cache stays keyed on an
            // indefinite height, and a measured grid or flex item reuses its
            // stretched layout.)
            && quirk_percent_inside(b);
        let inner_cb = Cb {
            x: b.content_rect.x,
            width: content_w,
            height: if forced_indefinite {
                None
            } else if quirk_fill.is_some() {
                quirk_fill
            } else if explicit_h.is_none() && (anonymous || quirk_pass) {
                cb.height
            } else {
                explicit_h
            },
        };
        let bottom_collapsible = explicit_h.is_none()
            && !b.bfc_root
            && b.formatting == Formatting::Block
            && pad.bottom == 0.0
            && bw.bottom == 0.0;
        let top_collapsible = self.top_collapsible(b, cbw);
        b.collapsed_bottom_margin = mb;
        b.bottom_margins = Margins::of(mb).pair();

        let mut local_bfc = Bfc::new();
        let content_y = b.content_rect.y;
        let origin = (b.content_rect.x, content_y);
        // Floats of the parent BFC that can reach into this box (relative to
        // its content origin): the contents can be reused only next to the
        // same floats.
        let float_env = if b.bfc_root { Vec::new() } else { bfc.relative_from(origin, content_y) };
        let flex_limits = (b.formatting == Formatting::Flex && explicit_h.is_none()).then(|| self.height_limits(&style, cb.height, pb_v));
        let cacheable = !(b.kind == BoxKind::TableCell && self.in_column_flow) && self.clamp.is_none() && self.column_frame.is_none() && b.style.line_clamp.is_none()
            // Percentage min/max heights of a flex container depend on its
            // containing block, which the cache entry does not record.
            && !(flex_limits.is_some() && (style.min_height.has_percent() || style.max_height.has_percent()));
        let had_cache = prev_cache.is_some();
        // (Finding the width can have laid out some of the contents.)
        let prev_cache = prev_cache.filter(|_| self.layouts == layouts);
        let entry_ortho = self.ortho_scroller;
        // Laid out last with only another definite height: remember what the
        // contents were, to prove below whether the height changes them.
        let alt_candidate = prev_cache
            .as_ref()
            .filter(|c| {
                cacheable
                    && c.inner_h != inner_cb.height
                    && c.alt_h != Some(inner_cb.height)
                    && (c.grid_publication || !self.grid_publication.enabled())
                    && c.inner_w == inner_cb.width
                    && c.top_collapsible == top_collapsible
                    && c.bottom_collapsible == bottom_collapsible
                    && c.trim_in == trim_in
                    && c.in_columns == self.in_column_flow
                    && crate::float::same_floats(&c.float_env, &float_env)
            })
            .map(|c| (c.inner_h, crate::incremental::contents_fingerprint(b, prev_origin.0 + c.shift.0, prev_origin.1 + c.shift.1), c.content_h, c.collapsed_bottom_margin, c.bottom_margins, c.float_extent, c.escaped.clone()));
        let reuse = prev_cache.filter(|c| {
            cacheable
                // A measuring layout (grid tracks not published) can use one
                // that also published them: the geometry is the same.
                && (c.grid_publication || !self.grid_publication.enabled())
                && c.inner_w == inner_cb.width
                && c.ortho_scroller == entry_ortho
                && (c.inner_h == inner_cb.height || c.alt_h == Some(inner_cb.height))
                && c.top_collapsible == top_collapsible
                && c.bottom_collapsible == bottom_collapsible
                && c.trim_in == trim_in
                && c.in_columns == self.in_column_flow
                && crate::float::same_floats(&c.float_env, &float_env)
        });
        crate::incremental::count(reuse.is_some(), had_cache);
        // Contents laid out in this very layout (a table measured, then
        // placed) still wait for their relative offsets.
        let hit = reuse.is_some();
        b.reused_layout = reuse.as_ref().is_some_and(|c| c.pass != self.pass);
        let (content_h, float_extent) = if let Some(mut c) = reuse {
            if !c.grid_publication {
                self.grid_layouts += 1;
            }
            // Same constraints as last time: move the old contents.
            // The contents follow their origin: their relative geometry (and
            // its memoized fingerprint) is unchanged.
            let shift = std::mem::take(&mut c.shift);
            let fp = b.contents_fp.get().filter(|_| shift == (0.0, 0.0));
            crate::table::translate_contents(b, b.content_rect.x - prev_origin.0 - shift.0, content_y - prev_origin.1 - shift.1);
            b.contents_fp.set(fp);
            b.collapsed_bottom_margin = c.collapsed_bottom_margin;
            b.bottom_margins = c.bottom_margins;
            // Restore the width change from laying out the contents after
            // sizing the box from its style again above.
            if c.grown_w != 0.0 {
                b.rect.w += c.grown_w;
                b.content_rect.w += c.grown_w;
            }
            // Floats inside that belong to the parent BFC are placed again.
            bfc.extend_relative(origin, &c.escaped);
            let out = (c.content_h, c.float_extent);
            let restore = c.column_offsets == ColumnOffsets::Applied;
            b.layout_cache = Some(c);
            if restore {
                restore_column_flow(b, self.pass);
            }
            out
        } else {
            let floats_before = bfc.len();
            let grid_layouts = self.grid_layouts;
            b.contents_fp.set(None);
            for c in &b.children {
                c.extent.set(None);
            }
            self.flex_limits = flex_limits;
            let saved_ortho = (self.ortho_scroller, self.ortho_cb_max);
            if self.has_orthogonal_flow {
                // Anonymous blocks inherit the containing block's limit.
                if b.kind != BoxKind::AnonymousBlock {
                    self.ortho_cb_max = None;
                }
                if explicit_h.is_none() && !style.max_height.is_auto() {
                    let (mn, mx) = self.height_limits(&style, cb.height, pb_v);
                    self.ortho_cb_max = mx.is_finite().then_some(mx.max(mn));
                }
                if crate::flex::is_scroll_container(&style) && !self.is_root_or_body(b) {
                    self.ortho_scroller = explicit_h.or(self.ortho_cb_max);
                }
            }
            // A grid container's percentage min/max sizes (automatic
            // repetitions, flexible rows) resolve against its containing
            // block (Grid2 §7.2.3.2, §12.7.1).
            let saved_repeat = crate::grid::sized_against_containing_block(b).then(|| std::mem::replace(&mut self.repeat_cb, (Some(cb.width), cb.height)));
            self.trim_active = trim_in;
            let content_h = if b.bfc_root {
                self.layout_contents(b, &inner_cb, &mut local_bfc, top_collapsible, bottom_collapsible)
            } else {
                self.layout_contents(b, &inner_cb, bfc, top_collapsible, bottom_collapsible)
            };
            if let Some(r) = saved_repeat {
                self.repeat_cb = r;
            }
            self.trim_active = (false, false);
            (self.ortho_scroller, self.ortho_cb_max) = saved_ortho;
            let float_extent = if b.bfc_root && !local_bfc.is_empty() { Some(local_bfc.max_bottom() - content_y) } else { None };
            let escaped = bfc.relative_since(floats_before, origin);
            // Same contents and results as with the previous height: either
            // height is served from this entry from now on.
            let alt_h = alt_candidate.and_then(|(h, fp, ch, cbm, bms, fe, esc)| {
                (ch == content_h
                    && cbm == b.collapsed_bottom_margin
                    && bms == b.bottom_margins
                    && fe == float_extent
                    && esc == escaped
                    && fp == crate::incremental::contents_fingerprint(b, origin.0, origin.1))
                .then_some(h)
            });
            b.layout_cache = cacheable.then(|| crate::incremental::LayoutCache {
                grid_publication: self.grid_publication.enabled() || (self.grid_layouts == grid_layouts && !self.grid_publication.in_grid_probe()),
                inner_w: inner_cb.width,
                inner_h: inner_cb.height,
                ortho_scroller: entry_ortho,
                top_collapsible,
                bottom_collapsible,
                trim_in,
                content_h,
                collapsed_bottom_margin: b.collapsed_bottom_margin,
                bottom_margins: b.bottom_margins,
                float_extent,
                float_env,
                escaped,
                alt_h,
                grown_w: b.content_rect.w - inner_cb.width,
                shift: (0.0, 0.0),
                pass: self.pass,
                in_columns: self.in_column_flow,
                column_offsets: ColumnOffsets::None,
            });
            (content_h, float_extent)
        };

        // A table's (or cell's) height is a minimum: content may exceed it.
        let mut h = match explicit_h {
            Some(_) if b.formatting == Formatting::Table && b.table_tracks_collapsed => content_h,
            Some(e) if matches!(b.formatting, Formatting::Table) || b.kind == BoxKind::TableCell => e.max(content_h),
            Some(e) => e,
            // Size containment: laid out as if empty.
            None if (style.contain_size || style.container_size) && b.kind != BoxKind::Inline && crate::intrinsic::size_containment_applies(&style) => {
                // (An empty grid still has its explicit tracks: `layout_grid`
                // already returned their height.)
                self.contain_intrinsic(b, &style, false).unwrap_or(if b.formatting == Formatting::Grid { content_h } else { 0.0 })
            }
            None => content_h,
        };
        // The ratio-dependent automatic block size still has a content
        // minimum, unless the author requested another minimum or scrolling.
        if forced_h.is_none() && b.kind != BoxKind::Image && style.height.is_auto() && style.min_height.is_auto()
            && style.aspect_ratio().is_some_and(|ratio| ratio > 0.0)
            && !matches!(style.overflow_y, rabbithole_style::Overflow::Hidden | rabbithole_style::Overflow::Scroll | rabbithole_style::Overflow::Auto)
        {
            let minimum = if style.contain_size || style.container_size {
                self.contain_intrinsic(b, &style, false).unwrap_or(0.0)
            } else if b.formatting == Formatting::Flex && !style.writing_mode.is_vertical() && matches!(style.flex_direction, rabbithole_style::FlexDirection::Row | rabbithole_style::FlexDirection::RowReverse) {
                // The ratio's height was definite for the lines (they were
                // stretched to it): the items' own cross sizes show the
                // contents' extent.
                b.children.iter().filter(|c| c.is_in_flow()).map(|c| c.rect.h + c.margin.top + c.margin.bottom).fold(content_h, f32::max)
            } else if b.formatting == Formatting::Flex
                && !style.writing_mode.is_vertical()
                && matches!(style.flex_direction, rabbithole_style::FlexDirection::Column | rabbithole_style::FlexDirection::ColumnReverse)
                && style.flex_wrap == rabbithole_style::FlexWrap::NoWrap
            {
                // A single column of items that cannot shrink below their
                // contents: their stacked extent is the content minimum.
                let items: Vec<&LayoutBox> = b.children.iter().filter(|c| c.is_in_flow()).collect();
                let stacked = items.iter().map(|c| c.rect.h + c.margin.top + c.margin.bottom).sum::<f32>() + crate::flex::px_or_zero(style.row_gap) * items.len().saturating_sub(1) as f32;
                content_h.max(stacked)
            } else {
                content_h
            };
            h = h.max(minimum);
        }
        if explicit_h.is_none() {
            if let Some(fe) = float_extent {
                h = h.max(fe);
            }
            // Empty text fields, buttons and menus are one line tall.
            // (A contained control's `contain-intrinsic-height` is its content.)
            if b.pseudo.is_none() && h < 0.5 && self.is_line_control(b) && !((style.contain_size || style.container_size) && style.contain_intrinsic_height.is_some()) {
                let font = self.font_for(&style);
                h = style.line_height.unwrap_or_else(|| self.ctx.fonts.normal_line_height(font, style.font_size));
            }
            // So is an empty list item with an outside marker: the marker
            // makes a line box.
            if h < 0.5 && (b.marker_text.is_some() || b.marker_image.is_some()) && b.lines.is_empty() && style.list_style_position == rabbithole_style::ListStylePosition::Outside && !b.children.iter().any(|c| c.is_in_flow()) {
                let font = self.font_for(&style);
                h = style.line_height.unwrap_or_else(|| self.ctx.fonts.normal_line_height(font, style.font_size));
            }
        }
        // `height: calc-size(<intrinsic>, expression)`: the expression of
        // the content height.
        if explicit_h.is_none() && rabbithole_style::is_calc_size(style.height) {
            let border_box = style.box_sizing == BoxSizing::BorderBox;
            let intrinsic = if border_box { h + pb_v } else { h };
            if let Some(v) = rabbithole_style::resolve_calc_size(style.height, cb.height, Some(intrinsic)) {
                h = if border_box { (v - pb_v).max(0.0) } else { v.max(0.0) };
            }
        }
        // Intrinsic keywords of min/max-height are the automatic height
        // (CSS Sizing 3 §5.1). (A flex or grid container with a definite
        // height took them before laying out.)
        if forced_h.is_none() && b.kind != BoxKind::Image && (keyword_limit(style.min_height) || keyword_limit(style.max_height))
            && !(explicit_h.is_some() && matches!(b.formatting, Formatting::Flex | Formatting::Grid))
        {
            let auto = float_extent.map_or(content_h, |fe| content_h.max(fe));
            if keyword_limit(style.max_height) {
                h = h.min(auto);
            }
            if keyword_limit(style.min_height) {
                h = h.max(auto);
            }
        }
        // `min-height: calc-size(auto, size + 20px)`: the expression of the
        // contents' height (in the box-sizing box).
        if forced_h.is_none() && b.kind != BoxKind::Image
            && (rabbithole_style::is_calc_size(style.min_height) || rabbithole_style::is_calc_size(style.max_height))
        {
            let auto = float_extent.map_or(content_h, |fe| content_h.max(fe));
            let border_box = style.box_sizing == BoxSizing::BorderBox;
            let size = if border_box { auto + pb_v } else { auto };
            let by_content = |l: Length| {
                if rabbithole_style::calc_size_needs_intrinsic(l, cb.height) {
                    rabbithole_style::resolve_calc_size(l, cb.height, Some(size)).map(|v| if border_box { (v - pb_v).max(0.0) } else { v.max(0.0) })
                } else {
                    None
                }
            };
            if let Some(max) = by_content(style.max_height) {
                h = h.min(max);
            }
            if let Some(min) = by_content(style.min_height) {
                h = h.max(min);
            }
        }
        if let Some(fill) = quirk_fill {
            h = h.max(fill);
        }
        // (`min-height` and `max-height` do not apply to table cells.)
        if b.kind != BoxKind::TableCell {
            h = self.clamp_height(&hstyle, h, cb.height, pb_v);
        }
        if b.formatting == Formatting::Table && !b.table_tracks_collapsed {
            // `max-height` cannot shrink a table under its contents
            // (CSS Tables 3 §3.9.2).
            h = h.max(content_h);
        }
        b.rect.h = h + pb_v;
        b.content_rect.h = h;
        // An `<input>` shows its one line of text centered vertically in
        // its content box, whatever its height (Material fields with
        // `height: 28px; padding: 13px 15px`, short boxes with a large
        // line-height, ...). Reused contents were centered already, but
        // are not where `align-content` puts them.
        if (!hit || style.align_content != rabbithole_style::ContentDistribution::Stretch) && b.pseudo.is_none() {
            if style.align_content != rabbithole_style::ContentDistribution::Stretch {
                self.align_block_contents(b, &style, h, float_extent.map_or(content_h, |fe| content_h.max(fe)), hit);
            } else if (h - content_h).abs() > 0.01 {
                self.align_block_contents(b, &style, h, content_h, hit);
            }
        }
        if explicit_h.is_some() || (h - content_h).abs() > 0.01 {
            // A definite or clamped height separates the last child's
            // bottom margin from ours.
            b.collapsed_bottom_margin = mb;
            b.bottom_margins = Margins::of(mb).pair();
        }

        self.place_marker(b, bfc);

        // The baseline only serves inline-level (atomic) boxes; block-level
        // boxes export theirs through `first/last_baseline` when asked.
        if style.display.is_inline_level() || b.kind == BoxKind::InlineBlock {
            self.set_inline_level_baseline(b, &style);
        } else {
            b.baseline = None;
        }

        if contains_positioned(&style) {
            let padding_box = b.padding_rect();
            self.layout_abs_descendants_of(b, padding_box);
        }
        b.fixed = style.position == Position::Fixed;
        self.finish_scroll_container(b);
        // An `overflow: auto` box learns which bars it needs from its
        // contents: then it is laid out once more, with their space.
        if self.classic_scrollbars && b.clips && b.node.is_some() && self.fitting_scrollbars != b.node && crate::scrollbars::fit_auto(b) {
            let saved = std::mem::replace(&mut self.fitting_scrollbars, b.node);
            self.forced_content_height = forced_h;
            self.trim_for_child = trim_in;
            let content_h = self.layout_block_measuring_content(b, cb, top, bfc, mode);
            self.fitting_scrollbars = saved;
            return content_h;
        }
        // (Reused contents carry the first line's colors already.)
        if let Some(fl) = b.node.filter(|_| self.ctx.styles.any_first_line && !hit).and_then(|n| self.ctx.styles.pseudo(n, rabbithole_css::PseudoElement::FirstLine)) {
            crate::first_letter::apply_first_line_color(b, fl);
        }
        if recheck_floats && b.rect.h > 1.0 {
            self.refit_beside_floats(b, cb, bfc, mode);
        }
        content_h.max(float_extent.unwrap_or(0.0))
    }

    /// An auto-height formatting context laid out beside floats must not
    /// overlap the floats beside its whole border box (CSS 2.1 §9.5): lay
    /// it out again in the space left over its height at the same place,
    /// else below the next float edge.
    #[cold]
    #[inline(never)]
    fn refit_beside_floats(&mut self, b: &mut LayoutBox, cb: &Cb, bfc: &mut Bfc, mode: WidthMode) {
        self.refitting = true;
        self.refit_loop(b, cb, bfc, mode);
        self.refitting = false;
    }

    fn refit_loop(&mut self, b: &mut LayoutBox, cb: &Cb, bfc: &mut Bfc, mode: WidthMode) {
        for _ in 0..8 {
            let (y, h) = (b.rect.y, b.rect.h);
            let (l, r) = bfc.available(y, h, cb.x, cb.width);
            if l <= b.rect.x + 0.01 && r >= b.rect.right() - 0.01 {
                return;
            }
            let (ml, mr) = (b.margin.left.max(0.0), b.margin.right.max(0.0));
            let narrower = r - l - ml - mr;
            if narrower > 0.01 && narrower + 0.01 < b.rect.w && b.style.width.is_auto() {
                // Same place, in the space left beside its whole height.
                self.float_band = Some(h);
                self.layout_block(b, cb, y, bfc, mode);
                self.float_band = None;
                continue;
            }
            match bfc.next_y(y).filter(|ny| *ny < y + h) {
                Some(ny) => {
                    self.float_band = None;
                    self.layout_block(b, cb, ny, bfc, mode);
                }
                None => return,
            }
        }
    }

    /// Center a form control's contents in its content box, or apply
    /// `align-content` to a block container's (h: used content height).
    #[inline(never)]
    fn align_block_contents(&mut self, b: &mut LayoutBox, style: &ComputedStyle, h: f32, content_h: f32, hit: bool) {
        // Buttons and drop-down menus center their contents too (when
        // they fit).
        let center = match self.control_kind(b) {
            CONTROL_INPUT => !b.lines.is_empty(),
            CONTROL_SELECT => !b.lines.is_empty() && h > content_h,
            CONTROL_BUTTON => h > content_h && style.display != rabbithole_style::Display::Flex && style.display != rabbithole_style::Display::Grid,
            _ => false,
        };
        if center {
            if !hit {
                crate::table::translate_contents(b, 0.0, (h - content_h) / 2.0);
            }
        } else if style.align_content != rabbithole_style::ContentDistribution::Stretch && matches!(b.formatting, Formatting::Block | Formatting::Inline) && b.kind != BoxKind::TableCell {
            // `align-content` on a block container (CSS Align §5.4):
            // the contents (floats included) as one alignment subject.
            use rabbithole_style::{AlignFlags, ContentDistribution as CD};
            let free = h - content_h;
            let frac = if style.align_content_flags.has(AlignFlags::BASELINE) {
                if style.align_content_flags.has(AlignFlags::LAST) { 1.0 } else { 0.0 }
            } else {
                match style.align_content {
                    CD::Center | CD::SpaceAround | CD::SpaceEvenly => 0.5,
                    CD::FlexEnd => 1.0,
                    _ => 0.0,
                }
            };
            let shift = if free < 0.0 && !style.align_content_flags.has(AlignFlags::UNSAFE) { 0.0 } else { free * frac };
            if shift.abs() > 0.001 {
                crate::table::shift_contents(b, 0.0, shift);
            }
        }
    }

    /// The baseline of an inline-level (atomic) box, for its line.
    #[inline(never)]
    fn set_inline_level_baseline(&mut self, b: &mut LayoutBox, style: &ComputedStyle) {
        // Single-line form controls clip their contents internally but keep
        // the baseline of their text (Blink, Gecko).
        let control_baseline = b.pseudo.is_none() && matches!(self.control_kind(b), CONTROL_INPUT | CONTROL_SELECT | CONTROL_BUTTON);
        // A scroll container's baseline is synthesized from its margin box,
        // except for flex and grid containers (CSS Align §9.1).
        let content_baseline = matches!(b.formatting, Formatting::Flex | Formatting::Grid) && !style.contain_size && !style.container_size;
        // `baseline-source` (CSS Inline 3 §5.3): an explicit `first` or
        // `last` takes the box's baseline from its first or last line, even
        // for a scroll container.
        // (A text area keeps its own rule, unless its first line is asked
        // for: that is at the top of its content box, whatever its value.)
        let textarea = b.style.rare.is_some() && self.control_kind(b) == CONTROL_TEXTAREA;
        if textarea && rabbithole_style::props::keyword_props::declared(style, "baseline-source") == Some("first") {
            let mut above = self.control_line_ascent(style);
            if style.central_baseline() {
                // The central baseline is above the alphabetic one.
                let font = self.font_for(style);
                let m = self.ctx.fonts.line_metrics(font, style.font_size);
                above -= (m.ascent - m.descent) / 2.0;
            }
            // (A scroll container's baseline stays inside its border box.)
            b.baseline = Some((b.content_rect.y + above - b.rect.y).min(b.rect.h));
            return;
        }
        let source = if b.style.rare.is_some() && !textarea { rabbithole_style::props::keyword_props::declared(style, "baseline-source") } else { None };
        b.baseline = if let Some(first) = source.map(|s| s == "first").filter(|_| matches!(source, Some("first" | "last"))) {
            if first { b.first_baseline() } else { b.last_baseline() }.map(|bl| bl - b.rect.y)
        } else if b.clips && !control_baseline && !content_baseline {
            None
        } else if b.ruby == 1 {
            // A ruby pair aligns by its base.
            b.children.iter().find(|c| c.ruby == 2).and_then(|c| c.last_baseline()).map(|bl| bl - b.rect.y)
        } else {
            // Inline-level flex and grid containers and tables align by
            // their first baseline set.
            match b.formatting {
                Formatting::Flex | Formatting::Grid | Formatting::Table | Formatting::TableWrapper => b.first_baseline(),
                _ => b.last_baseline(),
            }
            .map(|bl| bl - b.rect.y)
        };
        // An empty one-line control has the baseline its text would have.
        if control_baseline && b.lines.iter().all(|l| l.fragments.is_empty()) && self.is_line_control(b) {
            let font = self.font_for(style);
            let m = self.ctx.fonts.line_metrics(font, style.font_size);
            let lh = style.line_height.unwrap_or_else(|| rabbithole_gfx::font::normal_line_height(m));
            let above = self.control_line_ascent(style);
            let top = b.content_rect.y + (b.content_rect.h - lh) / 2.0;
            b.baseline = Some(top + above - b.rect.y);
        } else if control_baseline && self.control_kind(b) == CONTROL_BUTTON && !style.contain_size && b.last_baseline().is_none() {
            // A button without a line box aligns by the bottom of its
            // content box.
            b.baseline = Some(b.content_rect.y + b.content_rect.h - b.rect.y);
        }
    }

    /// The distance from the top of a control's line of text to its baseline.
    fn control_line_ascent(&mut self, style: &ComputedStyle) -> f32 {
        let font = self.font_for(style);
        let m = self.ctx.fonts.line_metrics(font, style.font_size);
        crate::inline::line_extents(m, style.line_height, style.central_baseline()).0
    }

    /// The content height of a `<textarea>` with an auto height: `rows`
    /// lines (2 by default), whatever its value.
    #[cold]
    #[inline(never)]
    fn textarea_height(&mut self, b: &LayoutBox, style: &ComputedStyle) -> Option<f32> {
        let n = b.node?;
        let rows = self.ctx.doc.attr(n, "rows").and_then(|r| r.trim().parse::<f32>().ok()).filter(|r| *r >= 1.0).unwrap_or(2.0);
        Some(rows.floor() * self.used_line_height(style))
    }

    /// Record the scrollable content size of clipping boxes and apply the
    /// scroll offset supplied by the engine.
    fn finish_scroll_container(&mut self, b: &mut LayoutBox) {
        if !b.clips {
            return;
        }
        let style = b.style.clone();
        // `overflow: hidden` boxes are scroll containers too: scripts can
        // scroll them (`scrollTop`), users cannot (see `user_scrollable`).
        use rabbithole_style::Overflow::{Auto, Hidden, Scroll};
        b.scroll_container = matches!(style.overflow_x, Auto | Scroll | Hidden) || matches!(style.overflow_y, Auto | Scroll | Hidden);
        (b.scroll_width, b.scroll_height) = scroll_extent(b);
        if !b.scroll_container {
            return;
        }
        let Some(node) = b.node else { return };
        let Some(&(ox, oy)) = self.ctx.scroll_offsets.get(&node) else { return };
        // Scripts may scroll anywhere in the CSSOM scrolling area, which
        // can reach past the overflow measured above: keep such an offset
        // (as `LayoutTree::set_scroll_offset` does) instead of clamping it
        // by a different measure on the next layout.
        extend_to_scrolling_area(b, (ox, oy));
        let to = b.clamp_scroll_offset((ox, oy));
        self.clamped_scroll |= to != (ox, oy);
        let (ox, oy) = to;
        b.scroll_offset = (ox, oy);
        if ox != 0.0 || oy != 0.0 {
            scroll_contents(b, -ox, -oy);
        }
    }

    fn layout_contents(&mut self, b: &mut LayoutBox, cb: &Cb, bfc: &mut Bfc, top_collapsible: bool, bottom_collapsible: bool) -> f32 {
        // Monolithic boxes (and out-of-flow ones) are not broken by the
        // columns around them: nor are multi-column containers inside.
        if self.column_frame.is_some() && !b.style.multicol && !(b.flow == crate::tree::Flow::InFlow && crate::multicol::breaks_inside(b)) {
            let frame = self.column_frame.take();
            let h = self.layout_contents(b, cb, bfc, top_collapsible, bottom_collapsible);
            self.column_frame = frame;
            return h;
        }
        if matches!(b.formatting, Formatting::Inline | Formatting::Block) && (b.style.multicol || b.style.line_clamp.is_some_and(|n| n > 0)) {
            if b.style.multicol {
                let saved = std::mem::replace(&mut self.trim_eff, (false, false));
                let h = self.layout_multicol(b, cb);
                self.trim_eff = saved;
                return h;
            }
            return self.layout_clamped(b, cb, bfc, top_collapsible, bottom_collapsible);
        }
        self.layout_contents_inner(b, cb, bfc, top_collapsible, bottom_collapsible)
    }

    /// Lay out a line-clamp container (CSS Overflow 4 §4.4): its lines and
    /// those of its block descendants in the same formatting context are
    /// counted; the box ends after the clamp line, with a block ellipsis
    /// when content follows, and what follows is hidden.
    fn layout_clamped(&mut self, b: &mut LayoutBox, cb: &Cb, bfc: &mut Bfc, top_collapsible: bool, bottom_collapsible: bool) -> f32 {
        let saved = self.clamp.take();
        let floats = bfc.snapshot();
        // A line-clamp container contains its children's margins.
        let (top_collapsible, bottom_collapsible) = (false, false);
        let mut max_lines = b.style.line_clamp.unwrap_or(0) as usize;
        if b.style.line_clamp_auto {
            // Clamp after the last line that fits in the (max-)height.
            let style = b.style.clone();
            let pad = resolve_edges(&style.padding, cb.width);
            let pb_v = pad.top + pad.bottom + style.border_width.top + style.border_width.bottom;
            let max = self.clamp_height(&style, f32::INFINITY, cb.height, pb_v);
            let limit = self.resolve_height(&style, cb.height, pb_v).map_or(max, |h| h.min(max));
            self.clamp = Some(ClampState { remaining: usize::MAX, record: true, auto: true, ..Default::default() });
            let h = self.layout_contents_inner(b, cb, bfc, top_collapsible, bottom_collapsible);
            let state = self.clamp.take().unwrap_or_default();
            let fit = state.bottoms.iter().zip(&state.open_margins).take_while(|&(&y, open)| y + open.resolve() <= b.content_rect.y + limit + 0.01).count();
            if !limit.is_finite() || fit == state.bottoms.len() {
                self.clamp = saved;
                return h;
            }
            bfc.restore(floats.clone());
            max_lines = fit;
        }
        self.clamp = Some(ClampState { auto: b.style.line_clamp_auto, ..ClampState::lines(max_lines) });
        let mut h = self.layout_contents_inner(b, cb, bfc, top_collapsible, bottom_collapsible);
        let mut state = self.clamp.take().unwrap_or_default();
        if state.final_hit && state.content_after && b.style.block_ellipsis.is_some() {
            // The clamp line ended its paragraph but more content follows:
            // lay out again with the ellipsis on that line.
            bfc.restore(floats);
            self.clamp = Some(ClampState { ellipsize_last: true, auto: b.style.line_clamp_auto, ..ClampState::lines(max_lines) });
            h = self.layout_contents_inner(b, cb, bfc, top_collapsible, bottom_collapsible);
            state = self.clamp.take().unwrap_or_default();
        }
        if state.hit() && b.formatting == Formatting::Inline {
            // The box ends after the last line shown. (Block children after
            // the clamp point were left out of a block container's height,
            // which keeps the end padding and borders of the boxes holding
            // the clamp line.)
            h = state.bottom.map_or(0.0, |bottom| (bottom - b.content_rect.y).max(0.0));
            b.collapsed_bottom_margin = b.margin.bottom;
            b.bottom_margins = Margins::of(b.margin.bottom).pair();
        }
        self.clamp = saved;
        h
    }

    fn layout_contents_inner(&mut self, b: &mut LayoutBox, cb: &Cb, bfc: &mut Bfc, top_collapsible: bool, bottom_collapsible: bool) -> f32 {
        // (Only the margins that would collapse through the container: it is
        // neither a formatting context root nor padded or bordered on that
        // side, CSSWG issue 11044.)
        let ignore = b.formatting == Formatting::Block && !b.bfc_root;
        let edge = |border: f32, padding: rabbithole_style::Length| border + padding.resolve_or_zero(cb.width) == 0.0;
        let ignores = (ignore && edge(b.style.border_width.top, b.style.padding.top), ignore && edge(b.style.border_width.bottom, b.style.padding.bottom));
        let saved = std::mem::replace(&mut self.stretch_ignores_margins, ignores);
        let inherited = std::mem::take(&mut self.trim_active);
        let eff = if matches!(b.formatting, Formatting::Block | Formatting::Inline) && crate::inline::trims_text_box(&b.style) {
            // An inherited trim stops at padding and borders of this box; its
            // own is not obstructed by them.
            let own = crate::inline::own_text_box_trim(&b.style);
            let edge = |border: f32, padding: rabbithole_style::Length| border + padding.resolve_or_zero(cb.width) != 0.0;
            (own.0 || (inherited.0 && !edge(b.style.border_width.top, b.style.padding.top)), own.1 || (inherited.1 && !edge(b.style.border_width.bottom, b.style.padding.bottom)))
        } else {
            (false, false)
        };
        let saved_eff = std::mem::replace(&mut self.trim_eff, eff);
        let h = self.layout_contents_dispatch(b, cb, bfc, top_collapsible, bottom_collapsible);
        self.trim_eff = saved_eff;
        self.stretch_ignores_margins = saved;
        h
    }

    fn layout_contents_dispatch(&mut self, b: &mut LayoutBox, cb: &Cb, bfc: &mut Bfc, top_collapsible: bool, bottom_collapsible: bool) -> f32 {
        match b.formatting {
            Formatting::Inline => self.layout_inline(b, cb, bfc),
            Formatting::Block => self.layout_block_children(b, cb, bfc, top_collapsible, bottom_collapsible),
            Formatting::Flex => self.layout_flex(b, cb), // grid/flex hook
            Formatting::Grid => self.layout_grid(b, cb), // grid/flex hook
            Formatting::Table => self.layout_table(b, cb),
            Formatting::TableWrapper => self.layout_table_wrapper(b, cb),
            Formatting::TableRow => {
                // A row outside a table: lay out cells as blocks.
                self.layout_block_children(b, cb, bfc, false, false)
            }
            Formatting::None => 0.0,
        }
    }

    /// Lay out block-level children; returns the content height.
    ///
    /// Vertical margins collapse per CSS 2.1 §8.3.1: `pending` holds the
    /// margins adjoining the current position (the previous sibling's
    /// collapsed bottom margin plus those of empty blocks in between). While
    /// `at_top`, the parent's top margin chain is still open — those margins
    /// were already applied when the parent was positioned.
    /// Lay out the block-level children of a formatting context root.
    pub(crate) fn layout_block_children_of(&mut self, b: &mut LayoutBox, cb: &Cb, bfc: &mut Bfc) -> f32 {
        self.layout_block_children(b, cb, bfc, false, false)
    }

    fn layout_block_children(&mut self, b: &mut LayoutBox, cb: &Cb, bfc: &mut Bfc, top_collapsible: bool, bottom_collapsible: bool) -> f32 {
        let saved = std::mem::replace(&mut self.center_blocks, b.style.text_align_webkit_center);
        let saved_rtl = std::mem::replace(&mut self.cb_rtl, b.style.direction == rabbithole_style::Direction::Rtl);
        let h = self.layout_block_children_inner(b, cb, bfc, top_collapsible, bottom_collapsible);
        self.center_blocks = saved;
        self.cb_rtl = saved_rtl;
        h
    }

    fn layout_block_children_inner(&mut self, b: &mut LayoutBox, cb: &Cb, bfc: &mut Bfc, top_collapsible: bool, bottom_collapsible: bool) -> f32 {
        let content_y = b.content_rect.y;
        let content_x = b.content_rect.x;
        let mut cursor = content_y;
        let mut pending = Margins::default();
        let mut at_top = top_collapsible;
        let mb = b.margin.bottom;
        // `margin-trim`: the margins of the leading children (empty ones,
        // then the first non-empty one) and of the trailing ones are zero.
        let trim_start = b.style.margin_trim & rabbithole_style::MARGIN_TRIM_BLOCK_START != 0;
        let trim_end = b.style.margin_trim & rabbithole_style::MARGIN_TRIM_BLOCK_END != 0;
        let mut trailing_empty: Vec<usize> = Vec::new();
        let mut leading = true;
        let (trim_first, trim_last) = if self.trim_eff == (false, false) {
            (usize::MAX, usize::MAX)
        } else {
            // (The anonymous boxes around the empty halves of an inline
            // split by a block are not block-level content of their own:
            // the block inside the inline holds the formatted line. Those
            // around white space beside an ordinary block are.)
            let split = b.children.iter().any(|c| c.never_reuse && c.splits_inline());
            let in_flow = |c: &LayoutBox| c.flow == Flow::InFlow && !(split && c.node.is_none() && c.formatting == Formatting::Inline && inline_content_is_empty(c));
            (b.children.iter().position(in_flow).unwrap_or(usize::MAX), b.children.iter().rposition(in_flow).unwrap_or(usize::MAX))
        };
        let trim_eff = self.trim_eff;
        // Floats placed since the last in-flow content: their position
        // depends on the margins adjoining them.
        let mut adj = AdjFloats::default();
        for i in 0..b.children.len() {
            match b.children[i].flow {
                Flow::Absolute => {
                    let off = if at_top { 0.0 } else { pending.resolve() };
                    let block = !b.children[i].style.display_before_blockification.is_inline_level();
                    // (In right-to-left containers the static position is
                    // the box's right edge.)
                    let rtl = b.style.direction == rabbithole_style::Direction::Rtl;
                    let mut x = content_x + if rtl { cb.width } else { 0.0 };
                    if !block {
                        // An inline-level box would start an (empty) line
                        // beside the floats there, aligned by `text-align`.
                        let (l, r) = if bfc.is_empty() { (content_x, content_x + cb.width) } else { bfc.available(cursor + off, 1.0, content_x, cb.width) };
                        use rabbithole_style::TextAlign as T;
                        x = match b.style.text_align {
                            T::Left => l,
                            T::Right => r,
                            T::Center => (l + r) / 2.0,
                            T::End => if rtl { l } else { r },
                            T::Start | T::Justify => if rtl { r } else { l },
                        };
                    }
                    b.children[i].static_pos = (x, cursor + off);
                    b.children[i].static_align = None;
                }
                Flow::FloatLeft | Flow::FloatRight => {
                    let off = if at_top { 0.0 } else { pending.resolve() };
                    let hidden = self.clamp.as_ref().is_some_and(|c| c.hit());
                    b.children[i].clamped = hidden;
                    if hidden {
                        // Floats after the clamp point are not placed.
                        if let Some(c) = self.clamp.as_mut() {
                            c.content_after = true;
                        }
                        let mut scratch = Bfc::new();
                        self.layout_float(&mut b.children[i], cb, cursor + off, &mut scratch);
                    } else {
                        self.layout_float(&mut b.children[i], cb, cursor + off, bfc);
                        adj.add(&b.children[i], cb.width);
                    }
                }
                Flow::InFlow if self.clamp.as_ref().is_some_and(|c| c.hit()) => {
                    // After the clamp point: laid out (for scripts) but
                    // hidden, and not part of the box's height.
                    if !self.collapses_through(&b.children[i], cb.width, cb.height) {
                        if let Some(c) = self.clamp.as_mut() {
                            c.content_after = true;
                        }
                    }
                    self.layout_block(&mut b.children[i], cb, cursor, bfc, WidthMode::Fill);
                    b.children[i].clamped = true;
                }
                Flow::InFlow => {
                    b.children[i].clamped = false;
                    let child = &b.children[i];
                    let (child_top, empty) = if trim_start && leading {
                        (Margins::default(), self.collapses_through(child, cb.width, cb.height))
                    } else {
                        self.measure_top_margins(child, cb.width, cb.height)
                    };
                    // Hypothetical position of the border edge (no clearance).
                    let mut top = if at_top { content_y } else { cursor + pending.join(child_top).resolve() };
                    // A spanner's margins do not collapse with those of
                    // the column content around it (Multicol 1 §6.1).
                    // (Only for the container's own children: a box around
                    // a spanner keeps the margins it has.)
                    let spanner = self.in_column_flow && b.style.multicol && crate::multicol::is_spanner(child);
                    if spanner && !at_top {
                        top = cursor + pending.resolve() + child_top.resolve();
                    }
                    let mut clearance = false;
                    let clear = b.children[i].style.clear;
                    if clear != Clear::None {
                        let cy = bfc.clear_y(clear);
                        if cy > top + 0.001 {
                            // Clearance (CSS 2.1 §9.5.2): the border edge goes
                            // just below the floats; margins above no longer
                            // collapse with the cleared box's top margin.
                            top = cy;
                            clearance = true;
                        }
                    }
                    if at_top && self.separated_from_floats(child, cb.width, adj) {
                        // The floats adjoin the margins above this box: it
                        // goes below them whatever its margin is.
                        let cy = if Self::clears_sides(clear, adj.sides) { bfc.clear_y(clear).max(adj.bottom) } else { adj.bottom };
                        top = cy.max(content_y);
                        clearance = true;
                    }
                    let recorded = self.clamp.as_ref().filter(|c| c.record).map(|c| c.bottoms.len());
                    self.trim_for_child = (trim_eff.0 && i == trim_first, trim_eff.1 && i == trim_last);
                    self.layout_block(&mut b.children[i], cb, top, bfc, WidthMode::Fill);
                    self.trim_for_child = (false, false);
                    let child = &b.children[i];
                    if let (Some(from), Some(c)) = (recorded, self.clamp.as_mut()) {
                        // Clamping inside this box ends it there, with its
                        // end padding, border and margin.
                        // The bottom margins of nested boxes that end together
                        // collapse into one (CSS 2 §8.3.1).
                        let closed = (child.rect.bottom() - child.content_rect.bottom()).max(0.0);
                        let own = Margins::of(child.margin.bottom);
                        for (y, open) in c.bottoms.iter_mut().zip(c.open_margins.iter_mut()).skip(from) {
                            if closed > 0.0 {
                                *y += open.resolve() + closed;
                                *open = own;
                            } else {
                                *open = open.join(own);
                            }
                        }
                    }
                    if child.bfc_root && child.formatting != Formatting::None {
                        if let Some(c) = self.clamp.as_mut().filter(|c| c.auto) {
                            // A clamp point between the lines around it: it
                            // counts as one unit, and clamping after it
                            // needs no ellipsis.
                            if c.record {
                                c.bottoms.push(child.rect.bottom() + child.margin.bottom);
                                c.open_margins.push(Margins::default());
                            } else {
                                c.remaining = c.remaining.saturating_sub(1);
                                if c.remaining == 0 {
                                    c.bottom = Some(child.rect.bottom());
                                }
                            }
                        }
                    }
                    if empty && !clearance && child.rect.h <= 0.001 {
                        // Margins collapse through the empty box.
                        adj.merge(self.adjoining_floats(child, cb.width));
                        // Its position already includes the adjoining end
                        // margin. No separate bottom margin reaches beyond
                        // this empty box for scrolling.
                        b.children[i].collapsed_bottom_margin = 0.;
                        if !at_top {
                            pending = pending.join(child_top);
                        }
                        if trim_end {
                            trailing_empty.push(i);
                        }
                    } else {
                        trailing_empty.clear();
                        adj = AdjFloats::default();
                        at_top = false;
                        leading = false;
                        cursor = child.rect.bottom();
                        pending = if empty { Margins::of(child.margin.bottom) } else { Margins::from_pair(child.bottom_margins) };
                        // (Its end margin stays apart from column content
                        // after it.)
                        if spanner && b.children[i + 1..].iter().find(|c| c.flow == Flow::InFlow)
                            .is_some_and(|c| !crate::multicol::is_spanner(c) && !crate::multicol::has_spanner(c))
                        {
                            cursor += pending.resolve();
                            pending = Margins::default();
                        }
                    }
                }
            }
        }
        if trim_end {
            pending = Margins::default();
            // Trailing boxes the trimmed margins collapsed through sit at
            // the end of the content.
            if !at_top {
                for &i in &trailing_empty {
                    let dy = cursor - b.children[i].rect.y;
                    b.children[i].translate(0.0, dy);
                }
            }
        }
        if at_top {
            // No in-flow content separated the parent's margins.
            b.collapsed_bottom_margin = mb;
            b.bottom_margins = Margins::of(mb).pair();
            return 0.0;
        }
        if bottom_collapsible {
            let m = pending.add(mb);
            b.collapsed_bottom_margin = m.resolve();
            b.bottom_margins = m.pair();
            cursor - content_y
        } else {
            b.collapsed_bottom_margin = mb;
            b.bottom_margins = Margins::of(mb).pair();
            (cursor + pending.resolve() - content_y).max(0.0)
        }
    }

    /// `height` clamped by the keyword limits of a flex or grid container,
    /// whose contents are measured in an automatic height for that.
    #[cold]
    #[inline(never)]
    fn clamp_to_content_height(&mut self, b: &mut LayoutBox, cb: &Cb, content_w: f32, height: f32) -> f32 {
        let original = b.style.clone();
        let mut style = (*original).clone();
        (style.height, style.min_height, style.max_height) = (Length::Auto, Length::Auto, Length::Auto);
        b.style = std::rc::Rc::new(style);
        let rects = (b.rect, b.content_rect);
        let auto = self.layout_block_measuring_content(b, cb, 0.0, &mut Bfc::new(), WidthMode::Fixed(content_w));
        (b.rect, b.content_rect) = rects;
        let mut h = height;
        if keyword_limit(original.max_height) {
            h = h.min(auto);
        }
        if keyword_limit(original.min_height) {
            h = h.max(auto);
        }
        b.style = original;
        h
    }

    /// CSS 2.1 §10.3 width resolution for non-replaced boxes. Returns
    /// (content width, margin-left, margin-right).
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(crate) fn compute_width(&mut self, b: &mut LayoutBox, cbw: f32, cb_h: Option<f32>, pb_h: f32, ml: Option<f32>, mr: Option<f32>, mode: WidthMode) -> (f32, f32, f32) {
        let intrinsic_limit = |l: Length| l.is_intrinsic() || rabbithole_style::is_fit_content_fn(l) || calc_size_basis_is_intrinsic(l);
        if !intrinsic_limit(b.style.min_width) && !intrinsic_limit(b.style.max_width) && !rabbithole_style::is_fit_content_fn(b.style.width) && !rabbithole_style::is_calc_size(b.style.width) {
            return self.compute_width_inner(b, cbw, cb_h, pb_h, ml, mr, mode);
        }
        self.compute_width_with_limits(b, cbw, cb_h, pb_h, ml, mr, mode)
    }

    /// [`Self::compute_width`] when min/max-width or `fit-content()` need
    /// the box's intrinsic widths.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn compute_width_with_limits(&mut self, b: &mut LayoutBox, cbw: f32, cb_h: Option<f32>, pb_h: f32, ml: Option<f32>, mr: Option<f32>, mode: WidthMode) -> (f32, f32, f32) {
        // The limits need the contents' sizes, not the box's own preferred
        // width (a fixed `width` would answer for itself).
        // (A calc-size() width or limit works on the contents' sizes, which
        // the measurement must not already apply.)
        let calc_limits = rabbithole_style::is_calc_size(b.style.width) || rabbithole_style::is_calc_size(b.style.min_width) || rabbithole_style::is_calc_size(b.style.max_width);
        let original = calc_limits.then(|| {
            let original = (b.style.clone(), b.intrinsic_cache.take());
            let mut style = (*b.style).clone();
            // (A calc-size() width is not `auto`: a fixed-layout table keeps
            // measuring in fixed mode, CSS Tables 3 §in-fixed-mode.)
            if rabbithole_style::is_calc_size(style.width) { style.width = if style.table_layout_fixed && b.formatting == Formatting::Table { Length::Px(0.0) } else { Length::Auto }; }
            if rabbithole_style::is_calc_size(style.min_width) { style.min_width = Length::Px(0.0); }
            if rabbithole_style::is_calc_size(style.max_width) { style.max_width = Length::Auto; }
            b.style = std::rc::Rc::new(style);
            original
        });
        let sizes = if matches!(b.style.width, Length::Px(_) | Length::Percent(_) | Length::Calc(..)) && b.kind != BoxKind::Image && b.formatting != Formatting::Table {
            let saved = std::mem::replace(&mut self.intrinsic_cb_h, cb_h);
            let r = self.intrinsic_contents(b, cb_h);
            self.intrinsic_cb_h = saved;
            r
        } else {
            self.intrinsic_for_width(b, cbw, cb_h)
        };
        if let Some((style, cache)) = original {
            b.style = style;
            b.intrinsic_cache = cache;
        }
        let saved = self.width_intrinsic.replace(sizes);
        let r = self.compute_width_inner(b, cbw, cb_h, pb_h, ml, mr, mode);
        self.width_intrinsic = saved;
        r
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn compute_width_inner(&mut self, b: &mut LayoutBox, cbw: f32, cb_h: Option<f32>, pb_h: f32, ml: Option<f32>, mr: Option<f32>, mode: WidthMode) -> (f32, f32, f32) {
        let style = b.style.clone();
        // A width imposed by the parent (flex items, cells): nothing else
        // about the width matters.
        match mode {
            WidthMode::Fixed(w) => {
                return (self.clamp_width(&style, w.max(0.0), cbw, pb_h), ml.unwrap_or(0.0), mr.unwrap_or(0.0));
            }
            WidthMode::TableGrid(caption_min) => {
                let width = self.clamp_width(&style, (cbw - pb_h).max(0.0), cbw, pb_h);
                return (width.max(caption_min - pb_h), ml.unwrap_or(0.0), mr.unwrap_or(0.0));
            }
            _ => {}
        }
        if matches!(style.width, Length::Math(_)) {
            if let Some(r) = self.compute_sizing_keyword_width(&style, cbw, cb_h, pb_h, ml, mr, mode) {
                return r;
            }
        }
        self.compute_width_general(b, &style, cbw, cb_h, pb_h, ml, mr, mode)
    }

    /// `width: stretch` and `width: fit-content(<length-percentage>)`.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn compute_sizing_keyword_width(&mut self, style: &ComputedStyle, cbw: f32, cb_h: Option<f32>, pb_h: f32, ml: Option<f32>, mr: Option<f32>, mode: WidthMode) -> Option<(f32, f32, f32)> {
        // `width: calc-size(basis, expression)`: the expression with the
        // basis' width as its `size` (in the box-sizing box).
        if let Some(node) = rabbithole_style::calc_size_of(style.width) {
            let border_box = style.box_sizing == BoxSizing::BorderBox;
            let (l, r) = (ml.unwrap_or(0.0), mr.unwrap_or(0.0));
            let avail = (cbw - l - r - pb_h).max(0.0);
            let (mn, mx) = self.width_intrinsic.unwrap_or((avail, avail));
            let basis_keyword = match &*node {
                rabbithole_style::MathNode::CalcSize(c) => innermost_keyword(&c.0),
                _ => None,
            };
            let content = match basis_keyword {
                Some("min-content") => mn,
                Some("max-content") => mx,
                Some("fit-content") => mx.min(avail.max(mn)),
                // (`auto` shrinks to fit where an auto width would.)
                Some("auto") if matches!(mode, WidthMode::ShrinkToFit) => mx.min(avail.max(mn)),
                _ => avail,
            };
            // An `auto` basis is the width an auto width would have: with a
            // definite height it transfers through `aspect-ratio`
            // (Sizing 4 §4.1), as for an intrinsic keyword width.
            let content = match (basis_keyword, style.aspect_ratio()) {
                (Some("auto"), Some(ratio)) if !style.height.is_intrinsic() => {
                    let pad = resolve_edges(&style.padding, cbw);
                    let pb_v = pad.top + pad.bottom + style.border_width.top + style.border_width.bottom;
                    match self.resolve_height(style, cb_h, pb_v) {
                        Some(h) => {
                            let (h_min, h_max) = self.height_limits(style, cb_h, pb_v);
                            let h = h.clamp(h_min, h_max);
                            if border_box && !style.aspect_ratio_auto { ((h + pb_v) * ratio - pb_h).max(0.0) } else { h * ratio }
                        }
                        None => content,
                    }
                }
                _ => content,
            };
            let intrinsic = if border_box { content + pb_h } else { content };
            let w = rabbithole_style::resolve_calc_size(style.width, Some(cbw), Some(intrinsic))?;
            let w = if border_box { (w - pb_h).max(0.0) } else { w.max(0.0) };
            let w = self.clamp_width(style, w, cbw, pb_h);
            let rem = cbw - w - pb_h;
            return Some(match (ml, mr) {
                (None, None) if matches!(mode, WidthMode::Fill) && rem > 0.0 => (w, rem / 2.0, rem / 2.0),
                (None, Some(r)) if matches!(mode, WidthMode::Fill) => (w, (rem - r).max(0.0), r),
                (l, r) => (w, l.unwrap_or(0.0), r.unwrap_or(0.0)),
            });
        }
        // `width: stretch`: the margin box fills the containing block
        // (auto margins count as zero).
        if rabbithole_style::is_stretch(style.width) {
            let (l, r) = (ml.unwrap_or(0.0), mr.unwrap_or(0.0));
            let w = self.clamp_width(style, (cbw - l - r - pb_h).max(0.0), cbw, pb_h);
            return Some((w, l, r));
        }
        // `width: fit-content(<length-percentage>)`.
        if let (Some(arg), Some((mn, mx))) = (rabbithole_style::fit_content_arg(style.width), self.width_intrinsic) {
            let a = arg.eval(cbw);
            let a = if style.box_sizing == BoxSizing::BorderBox { (a - pb_h).max(0.0) } else { a.max(0.0) };
            let w = self.clamp_width(style, mx.min(a.max(mn)), cbw, pb_h);
            let rem = cbw - w - pb_h;
            return Some(match (ml, mr) {
                (None, None) if matches!(mode, WidthMode::Fill) && rem > 0.0 => (w, rem / 2.0, rem / 2.0),
                (None, Some(r)) if matches!(mode, WidthMode::Fill) => (w, (rem - r).max(0.0), r),
                (l, r) => (w, l.unwrap_or(0.0), r.unwrap_or(0.0)),
            });
        }
        None
    }

    /// Width of a box that is not given one by its parent.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn compute_width_general(&mut self, b: &mut LayoutBox, style: &std::rc::Rc<ComputedStyle>, cbw: f32, cb_h: Option<f32>, pb_h: f32, ml: Option<f32>, mr: Option<f32>, mode: WidthMode) -> (f32, f32, f32) {
        let style = style.clone();
        let mut specified = style.width.resolve(cbw).map(|w| {
            let w = if style.box_sizing == BoxSizing::BorderBox { w - pb_h } else { w };
            self.clamp_width(&style, w.max(0.0), cbw, pb_h)
        });
        // Widths transferred from min/max-height through `aspect-ratio`.
        let mut ratio_limits: Option<(f32, f32)> = None;
        // Intrinsic sizing keywords.
        if style.width.is_intrinsic() {
            let (min, max) = self.intrinsic_for_width(b, cbw, cb_h);
            let ml0 = ml.unwrap_or(0.0);
            let mr0 = mr.unwrap_or(0.0);
            let avail = (cbw - ml0 - mr0 - pb_h).max(0.0);
            let w = match style.width {
                Length::MinContent => min,
                Length::MaxContent => max,
                _ => shrink_to_fit(min, max, avail),
            };
            // A definite height transfers through `aspect-ratio` to an
            // intrinsic width keyword too (Sizing 4 §4.1).
            let w = match style.aspect_ratio() {
                Some(ratio) if b.kind != BoxKind::Image && !style.height.is_intrinsic() => {
                    let pad = resolve_edges(&style.padding, cbw);
                    let pb_v = pad.top + pad.bottom + style.border_width.top + style.border_width.bottom;
                    let to_w = |h: f32| if style.box_sizing == BoxSizing::BorderBox && !style.aspect_ratio_auto { ((h + pb_v) * ratio - pb_h).max(0.0) } else { h * ratio };
                    let (h_min, h_max) = self.height_limits(&style, cb_h, pb_v);
                    match self.resolve_height(&style, cb_h, pb_v) {
                        Some(h) => {
                            let t = to_w(h.clamp(h_min, h_max));
                            if style.min_width.is_auto() && !crate::flex::is_scroll_container(&style) { t.max(min) } else { t }
                        }
                        // Without a definite height the min/max-height still transfer
                        // to the keyword's width (Sizing 4 §4.1).
                        None => {
                            let hi = if h_max.is_finite() { to_w(h_max) } else { f32::INFINITY };
                            let lo = if h_min > 0.0 { to_w(h_min) } else { 0.0 };
                            w.min(hi).max(lo)
                        }
                    }
                }
                _ => w,
            };
            specified = Some(self.clamp_width(&style, w, cbw, pb_h));
        } else if style.width.is_auto() && b.kind != BoxKind::Image {
            if let Some(ratio) = style.aspect_ratio() {
                let pad = resolve_edges(&style.padding, cbw);
                let pb_v = pad.top + pad.bottom + style.border_width.top + style.border_width.bottom;
                let to_w = |h: f32| if style.box_sizing == BoxSizing::BorderBox && !style.aspect_ratio_auto { ((h + pb_v) * ratio - pb_h).max(0.0) } else { h * ratio };
                let (h_min, h_max) = self.height_limits(&style, cb_h, pb_v);
                if let Some(h) = self.resolve_height(&style, cb_h, pb_v) {
                    // A definite height (clamped by min/max-height)
                    // transfers to the width; the automatic minimum width
                    // keeps the contents' min-content width.
                    let mut w = to_w(h.clamp(h_min, h_max));
                    if style.min_width.is_auto() && !crate::flex::is_scroll_container(&style) {
                        w = w.max(self.intrinsic_for_width(b, cbw, cb_h).0);
                    }
                    specified = Some(self.clamp_width(&style, w, cbw, pb_h));
                } else {
                    // min/max-height transfer to an automatic width.
                    ratio_limits = Some((if h_min > 0.0 { to_w(h_min) } else { 0.0 }, if h_max.is_finite() { to_w(h_max) } else { f32::INFINITY }));
                }
            }
        }
        // An auto-width block aligned by `justify-self` is fit-content
        // sized (CSS Align §6.1, Sizing §3.3).
        if specified.is_none() && matches!(mode, WidthMode::Fill) && style.width.is_auto() && !matches!(style.justify_self, ItemAlign::Auto | ItemAlign::Baseline)
            && b.kind == BoxKind::Block
            && abs_align_fraction(style.justify_self, rabbithole_style::AlignMods::of_item(style.justify_self, style.justify_self_flags), false, false, true).is_some()
        {
            let (min, max) = self.intrinsic_for_width(b, cbw, cb_h);
            let avail = (cbw - ml.unwrap_or(0.0) - mr.unwrap_or(0.0) - pb_h).max(0.0);
            specified = Some(self.clamp_width(&style, shrink_to_fit(min, max, avail), cbw, pb_h));
        }
        match mode {
            WidthMode::Fixed(_) | WidthMode::TableGrid(_) => unreachable!("fixed widths are resolved before general block sizing"),
            WidthMode::ShrinkToFit => {
                let (ml, mr) = (ml.unwrap_or(0.0), mr.unwrap_or(0.0));
                let w = match specified {
                    Some(w) => w,
                    None => {
                        let (min, max) = self.intrinsic_for_width(b, cbw, cb_h);
                        let avail = (cbw - ml - mr - pb_h).max(0.0);
                        let w = shrink_to_fit(min, max, avail);
                        let w = ratio_limits.map(|(lo, hi)| w.min(hi).max(lo)).unwrap_or(w);
                        self.clamp_width(&style, w, cbw, pb_h)
                    }
                };
                (w, ml, mr)
            }
            WidthMode::Fill => match specified.or_else(|| {
                // Auto width fills the line; when min/max-width changes it,
                // the result is used as the specified width so `auto`
                // margins share the remaining space (CSS 2.1 §10.4).
                let w = (cbw - ml.unwrap_or(0.0) - mr.unwrap_or(0.0) - pb_h).max(0.0);
                let limited = ratio_limits.map(|(lo, hi)| w.min(hi).max(lo)).unwrap_or(w);
                let clamped = self.clamp_width(&style, limited, cbw, pb_h);
                if (clamped - w).abs() > 0.01 {
                    Some(clamped)
                } else {
                    None
                }
            }) {
                None => {
                    let (ml, mr) = (ml.unwrap_or(0.0), mr.unwrap_or(0.0));
                    let w = (cbw - ml - mr - pb_h).max(0.0);
                    (w, ml, mr)
                }
                Some(w) => {
                    let rem = cbw - w - pb_h;
                    // `-webkit-center` parents center the margin box of
                    // children with fixed margins (Blink).
                    if let (Some(l), Some(r), true) = (ml, mr, self.center_blocks) {
                        let start = ((rem - l - r) / 2.0).max(0.0) + l;
                        return (w, start, rem - start);
                    }
                    match (ml, mr) {
                        (None, None) => {
                            if rem > 0.0 {
                                (w, rem / 2.0, rem / 2.0)
                            } else {
                                (w, 0.0, rem)
                            }
                        }
                        (None, Some(r)) => (w, (rem - r).max(0.0), r),
                        (Some(l), None) => (w, l, rem - l),
                        // (Baseline self-alignment does not apply to blocks.)
                        (Some(l), Some(r)) if !matches!(style.justify_self, ItemAlign::Auto | ItemAlign::Baseline) => {
                            // `justify-self` aligns a sized block in its
                            // containing block (CSS Align §6.1).
                            let own_rtl = style.direction == rabbithole_style::Direction::Rtl;
                            let mods = rabbithole_style::AlignMods::of_item(style.justify_self, style.justify_self_flags);
                            // `safe`: an overflowing box aligns as `start`.
                            let frac = if mods.safe && rem - l - r < 0.0 { Some(if self.cb_rtl { 1.0 } else { 0.0 }) } else { abs_align_fraction(style.justify_self, mods, self.cb_rtl, own_rtl, true) };
                            match frac {
                                Some(f) => {
                                    let left = l + (rem - l - r) * f;
                                    (w, left, rem - left)
                                }
                                None if self.cb_rtl => (w, rem - r, r),
                                None => (w, l, rem - l),
                            }
                        }
                        (Some(_), Some(r)) if self.cb_rtl => (w, rem - r, r),
                        (Some(l), Some(_)) => (w, l, rem - l),
                    }
                }
            },
        }
    }

    #[inline]
    pub(crate) fn clamp_width(&self, style: &ComputedStyle, w: f32, cbw: f32, pb_h: f32) -> f32 {
        if sizing_keyword(style.max_width) || sizing_keyword(style.min_width) {
            return self.clamp_width_keywords(style, w, cbw, pb_h);
        }
        let adj = |v: f32| if style.box_sizing == BoxSizing::BorderBox { (v - pb_h).max(0.0) } else { v };
        let mut w = w;
        if let Some(max) = style.max_width.resolve(cbw) {
            w = w.min(adj(max));
        }
        if let Some(min) = style.min_width.resolve(cbw) {
            w = w.max(adj(min));
        }
        w.max(0.0)
    }

    /// [`Self::clamp_width`] with intrinsic, `stretch` or `fit-content()`
    /// limits.
    #[cold]
    #[inline(never)]
    fn clamp_width_keywords(&self, style: &ComputedStyle, w: f32, cbw: f32, pb_h: f32) -> f32 {
        let adj = |v: f32| if style.box_sizing == BoxSizing::BorderBox { (v - pb_h).max(0.0) } else { v };
        let mut w = w;
        // Intrinsic keywords and fit-content() need the box's min/max-content
        // widths, which `compute_width` provides.
        let intrinsic = |l: Length, is_min: bool| -> Option<f32> {
            if rabbithole_style::is_stretch(l) {
                let m = style.margin.left.resolve_or_zero(cbw) + style.margin.right.resolve_or_zero(cbw);
                return Some((cbw - m - pb_h).max(0.0));
            }
            let (mn, mx) = self.width_intrinsic?;
            match l {
                // `calc-size(<basis>, ...)`: the expression with the basis'
                // size in the box-sizing box as `size` (CSS Values 5 §calc-size).
                Length::Math(_) if rabbithole_style::is_calc_size(l) => {
                    let m = style.margin.left.resolve_or_zero(cbw) + style.margin.right.resolve_or_zero(cbw);
                    let avail = (cbw - m - pb_h).max(0.0);
                    let kw = match rabbithole_style::calc_size_of(l).as_deref() {
                        Some(rabbithole_style::MathNode::CalcSize(c)) => innermost_keyword(&c.0),
                        _ => None,
                    };
                    // (`auto` is what the property's own `auto` would be: no
                    // minimum outside flex items, which size theirs themselves.)
                    let content = match kw {
                        Some("min-content") => mn,
                        Some("max-content") => mx,
                        Some("fit-content") => mx.min(avail.max(mn)),
                        // (An aspect-ratio box's automatic minimum is its min-content size.)
                        Some("auto") if is_min => if style.aspect_ratio().is_some() { mn } else { 0.0 },
                        // (`max-width` has no `auto` to take the size of.)
                        Some("auto") => return Some(f32::INFINITY),
                        _ => avail,
                    };
                    let size = if style.box_sizing == BoxSizing::BorderBox { content + pb_h } else { content };
                    rabbithole_style::resolve_calc_size(l, Some(cbw), Some(size)).map(|v| adj(v.max(0.0)))
                }
                Length::MinContent => Some(mn),
                Length::MaxContent => Some(mx),
                Length::FitContent => {
                    let m = style.margin.left.resolve_or_zero(cbw) + style.margin.right.resolve_or_zero(cbw);
                    Some(mx.min((cbw - m - pb_h).max(mn)))
                }
                Length::Math(_) => rabbithole_style::fit_content_arg(l).map(|a| mx.min(adj(a.eval(cbw)).max(mn))),
                _ => None,
            }
        };
        if let Some(max) = intrinsic(style.max_width, false).or_else(|| style.max_width.resolve(cbw).map(adj)) {
            w = w.min(max);
        }
        if let Some(min) = intrinsic(style.min_width, true).or_else(|| style.min_width.resolve(cbw).map(adj)) {
            w = w.max(min);
        }
        w.max(0.0)
    }

    #[inline]
    /// Place a block-level table (or table wrapper) beside floats: at the
    /// first position where its width for the space left by the floats
    /// fits there (CSS 2.1 §9.5).
    #[allow(clippy::too_many_arguments)]
    #[cold]
    fn table_beside_floats(&mut self, b: &mut LayoutBox, bfc: &Bfc, cb: &Cb, (x, y, content_w): (f32, f32, f32), pb_h: f32, band_h: f32, mode: WidthMode) -> (f32, f32, f32) {
        let style = b.style.clone();
        let (sml, smr) = (style.margin.left.resolve(cb.width).unwrap_or(0.0), style.margin.right.resolve(cb.width).unwrap_or(0.0));
        let mut yy = y;
        for _ in 0..100 {
            let (l, r) = bfc.available(yy, band_h.max(1.0), cb.x, cb.width);
            if l <= cb.x && r >= cb.x + cb.width {
                return (x, yy, content_w);
            }
            // A margin on the side of a float cannot pull the border box
            // over it (as for other formatting context roots); on the other
            // sides it positions the box from the containing block's edge.
            let (left_float, right_float) = (l > cb.x, r < cb.x + cb.width);
            let eml = if left_float { sml.max(0.0) } else { sml };
            let emr = if right_float { smr.max(0.0) } else { smr };
            let left_edge = if left_float { l.max(cb.x + eml) } else { cb.x + eml };
            let right_edge = if right_float { r.min(cb.x + cb.width - emr) } else { cb.x + cb.width - emr };
            let room = (right_edge - left_edge).max(0.0);
            // Only an auto width depends on the space left (percentages
            // resolve against the containing block).
            let auto = if b.formatting == Formatting::TableWrapper {
                b.children.iter().find(|c| c.formatting == Formatting::Table).is_some_and(|t| t.style.width.is_auto())
            } else {
                style.width.is_auto()
            };
            let w = if !auto {
                content_w
            } else if b.formatting == Formatting::TableWrapper {
                self.wrapped_table_width(b, room, mode)
            } else {
                self.compute_width(b, room, cb.height, pb_h, Some(0.0), Some(0.0), mode).0
            };
            if left_edge + w + pb_h <= right_edge + 0.01 {
                return (left_edge, yy, w);
            }
            match bfc.next_y(yy) {
                Some(ny) => yy = ny,
                None => break,
            }
        }
        (x, y, content_w)
    }

    fn resolve_height(&self, style: &ComputedStyle, cb_h: Option<f32>, pb_v: f32) -> Option<f32> {
        let adj = |v: f32| if style.box_sizing == BoxSizing::BorderBox { (v - pb_v).max(0.0) } else { v };
        if rabbithole_style::is_calc_size(style.height) {
            // (A calc-size() of the intrinsic height waits for the contents.)
            if rabbithole_style::calc_size_needs_intrinsic(style.height, cb_h) {
                return None;
            }
            return rabbithole_style::resolve_calc_size(style.height, cb_h, None).map(|v| adj(v.max(0.0)));
        }
        match style.height {
            Length::Px(v) => Some(adj(v.max(0.0))),
            Length::Percent(p) => cb_h.map(|h| adj(h * p / 100.0)),
            l @ Length::Math(_) if rabbithole_style::is_stretch(l) => cb_h.map(|h| stretch_height(style, h, pb_v, self.stretch_ignores_margins)),
            l @ (Length::Calc(..) | Length::Math(_)) => cb_h.map(|h| adj(l.resolve_or_zero(h).max(0.0))),
            Length::Auto | Length::MinContent | Length::MaxContent | Length::FitContent => None,
        }
    }

    /// Content-box (min, max) heights (`max` is infinite for `none`).
    #[inline]
    pub(crate) fn height_limits(&self, style: &ComputedStyle, cb_h: Option<f32>, pb_v: f32) -> (f32, f32) {
        if style.min_height.is_auto() && style.max_height.is_auto() {
            return (0.0, f32::INFINITY);
        }
        self.height_limits_general(style, cb_h, pb_v)
    }

    #[inline(never)]
    fn height_limits_general(&self, style: &ComputedStyle, cb_h: Option<f32>, pb_v: f32) -> (f32, f32) {
        let adj = |v: f32| if style.box_sizing == BoxSizing::BorderBox { (v - pb_v).max(0.0) } else { v.max(0.0) };
        let limit = |l: Length| if rabbithole_style::is_stretch(l) { cb_h.map(|h| stretch_height(style, h, pb_v, self.stretch_ignores_margins)) } else if rabbithole_style::is_calc_size(l) && rabbithole_style::calc_size_needs_intrinsic(l, cb_h) { None } else { l.resolve_definite(cb_h).map(adj) };
        let max = limit(style.max_height).unwrap_or(f32::INFINITY);
        let min = limit(style.min_height).unwrap_or(0.0);
        (min, max.max(min))
    }

    #[inline]
    pub(crate) fn clamp_height(&self, style: &ComputedStyle, h: f32, cb_h: Option<f32>, pb_v: f32) -> f32 {
        if matches!(style.max_height, Length::Math(_)) || matches!(style.min_height, Length::Math(_)) {
            // (`stretch` limits are math lengths.)
            let (min, max) = self.height_limits(style, cb_h, pb_v);
            return h.min(max).max(min).max(0.0);
        }
        let adj = |v: f32| if style.box_sizing == BoxSizing::BorderBox { (v - pb_v).max(0.0) } else { v };
        let mut h = h;
        let max = match style.max_height {
            Length::Px(v) => Some(v),
            Length::Percent(p) => cb_h.map(|b| b * p / 100.0),
            l @ Length::Calc(..) => cb_h.map(|b| l.resolve_or_zero(b)),
            _ => None,
        };
        if let Some(m) = max {
            h = h.min(adj(m));
        }
        let min = match style.min_height {
            Length::Px(v) => Some(v),
            Length::Percent(p) => cb_h.map(|b| b * p / 100.0),
            l @ Length::Calc(..) => cb_h.map(|b| l.resolve_or_zero(b)),
            _ => None,
        };
        if let Some(m) = min {
            h = h.max(adj(m));
        }
        h.max(0.0)
    }

    /// Size of a replaced box's content area. `cbw == None` means
    /// percentages are treated as auto (intrinsic sizing).
    pub(crate) fn replaced_size(&self, b: &LayoutBox, cbw: Option<f32>, cb_h: Option<f32>, pb_h: f32) -> (f32, f32) {
        self.replaced_size_with(b, cbw, cb_h, pb_h, true)
    }

    /// [`Self::replaced_size`]; `width_limits: false` ignores min/max-width
    /// (a flex item's content size).
    pub(crate) fn replaced_size_with(&self, b: &LayoutBox, cbw: Option<f32>, cb_h: Option<f32>, pb_h: f32, width_limits: bool) -> (f32, f32) {
        self.replaced_size_styled(b, &b.style, cbw, cb_h, pb_h, width_limits)
    }

    /// [`Self::replaced_size_with`] with an explicit style.
    fn replaced_size_styled(&self, b: &LayoutBox, style: &ComputedStyle, cbw: Option<f32>, cb_h: Option<f32>, pb_h: f32, width_limits: bool) -> (f32, f32) {
        // Natural size: the decoded image (in CSS px), else the `width` /
        // `height` attributes (which also give the aspect ratio before the
        // image arrives, so loading causes no layout shift).
        // `object-view-box` makes the shown region the natural size.
        // (`zoom` scales the natural size, and the size attributes.)
        let zoom = style.effective_zoom;
        let attr_size = (b.attr_size.0.map(|v| v * zoom), b.attr_size.1.map(|v| v * zoom));
        // An inline `<svg>` has the natural dimensions of its attributes and
        // `viewBox`: the pixel size of its raster says nothing about them.
        let inline_svg = b.node.filter(|_| b.image.is_some()).filter(|&n| self.ctx.doc.tag(n) == Some("svg") && self.ctx.doc.svg_root() != Some(n));
        // (The ratio of both attributes, else the `viewBox` one.)
        let svg_ratio = inline_svg.and_then(|n| {
            if let Some((w, h)) = attr_size.0.zip(attr_size.1) {
                return (w > 0.0 && h > 0.0).then(|| w / h);
            }
            let view = self.ctx.doc.attr(n, "viewBox").or_else(|| self.ctx.doc.attr(n, "viewbox"))?;
            let mut it = view.split(|c: char| c == ',' || c.is_ascii_whitespace()).filter(|p| !p.is_empty()).skip(2).map(|p| p.parse::<f32>().ok());
            let (w, h) = (it.next()??, it.next()??);
            (w > 0.0 && h > 0.0).then(|| w / h)
        });
        let natural = b.image.as_ref().filter(|i| !i.broken && inline_svg.is_none()).map(|img| {
            let n = img.natural_size();
            let (w, h) = crate::background::object_view_box(style, n).map_or(n, |v| (v.w, v.h));
            (w * zoom, h * zoom)
        });
        let fallback = if let Some(text) = b.text.as_deref().filter(|_| b.image.is_none()) {
            let font = self.ctx.fonts.select_family_stretch(&style.font_family_list, style.font_family, style.font_weight, style.is_italic(), style.font_stretch_percent());
            let width = self.ctx.fonts.shape(font, style.font_size, text, style.letter_spacing).last().map(|g| g.x + g.advance).unwrap_or(0.0);
            let lh = style.line_height.unwrap_or_else(|| self.ctx.fonts.normal_line_height(font, style.font_size));
            (width, lh)
        } else {
            (0.0, 0.0)
        };
        let (mut iw, mut ih) = natural.unwrap_or((attr_size.0.unwrap_or(fallback.0), attr_size.1.unwrap_or(fallback.1)));
        if inline_svg.is_some() {
            (iw, ih) = match (attr_size.0, attr_size.1, svg_ratio) {
                (Some(w), Some(h), _) => (w, h),
                (Some(w), None, r) => (w, r.map_or(150.0 * zoom, |r| w / r)),
                (None, Some(h), r) => (r.map_or(300.0 * zoom, |r| h * r), h),
                (None, None, r) => (300.0 * zoom, r.map_or(150.0 * zoom, |r| 300.0 * zoom / r)),
            };
        }
        // Size containment (CSS Sizing 4 §6): the natural size of the
        // contained axes is `contain-intrinsic-size` (0 for `none`), with
        // no natural aspect ratio.
        // (A replaced element is atomic even when `display: inline`.)
        let contained = (style.contain_size || style.container_size || style.contain_inline_size || style.container_inline)
            && (crate::intrinsic::size_containment_applies(style) || style.display == rabbithole_style::Display::Inline && b.kind == BoxKind::Image);
        if contained {
            let both = style.contain_size || style.container_size;
            // The box's inline axis is this layout space's x axis.
            let inline_x = style.writing_mode.is_vertical() == style.layout_transposed && !style.inline_size_is_height;
            if both || inline_x {
                iw = self.contain_intrinsic(b, style, true).unwrap_or(0.0);
            }
            if both || !inline_x {
                ih = self.contain_intrinsic(b, style, false).unwrap_or(0.0);
            }
        }
        // The shape of an alternative label is not an image aspect ratio.
        // Only decoded dimensions, a pair of attributes or explicit CSS may
        // couple the axes; height:40px must not stretch the label's width.
        // Frames have no natural aspect ratio (their default 300×150 size
        // is only a fallback size).
        // (A `<video>` without media has the same 300x150 fallback size.)
        let frame = contained || b.node.is_some_and(|n| matches!(self.ctx.doc.tag(n), Some("iframe" | "frame")) || (b.image.is_none() && self.ctx.doc.tag(n) == Some("video")));
        let ratio_size = if frame || b.image.as_ref().is_some_and(|i| i.no_ratio) { (0.0, 0.0) } else { natural.unwrap_or((attr_size.0.unwrap_or(0.0), attr_size.1.unwrap_or(0.0))) };
        // An SVG image with a zero width or height keeps that size, but its
        // ratio is the `viewBox` one (CSS Values 4, "degenerate ratio").
        let zero_image = b.image.as_ref().filter(|i| !i.broken && !frame && inline_svg.is_none() && i.has_zero_size());
        let natural_ratio = if inline_svg.is_some() && !frame { svg_ratio } else if let Some(img) = zero_image { img.natural_ratio() } else if ratio_size.0 > 0.0 && ratio_size.1 > 0.0 { Some(ratio_size.0 / ratio_size.1) } else { None };
        let css_ratio = style.aspect_ratio();
        // `auto <ratio>` prefers the natural ratio.
        let ratio = if style.aspect_ratio_auto { natural_ratio.or(css_ratio) } else { css_ratio.or(natural_ratio) };
        // Containment removes the natural ratio; the `width`/`height`
        // attributes' mapped `auto <ratio>` (and CSS ratio) remain.
        let ratio = if contained {
            let attr_ratio = || {
                let n = b.node?;
                if !matches!(self.ctx.doc.tag(n), Some("img" | "canvas" | "video")) {
                    return None;
                }
                let get = |a: &str| self.ctx.doc.attr(n, a).and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| *v > 0.0);
                Some(get("width")? / get("height")?)
            };
            // (A declared `aspect-ratio: auto` overrides the attributes.)
            let declared_auto = style.aspect_ratio().is_none() && style.aspect_ratio_auto;
            css_ratio.or_else(|| attr_ratio().filter(|_| !declared_auto))
        } else {
            ratio
        };
        let adj_w = |v: f32| if style.box_sizing == BoxSizing::BorderBox { (v - pb_h).max(0.0) } else { v };
        // `box-sizing: border-box` heights include the vertical padding and
        // borders too.
        let pb_v = if style.box_sizing == BoxSizing::BorderBox {
            let base = cbw.unwrap_or(0.0);
            style.padding.top.resolve_or_zero(base) + style.padding.bottom.resolve_or_zero(base) + style.border_width.top + style.border_width.bottom
        } else {
            0.0
        };
        let adj_h = |v: f32| (v - pb_v).max(0.0);
        // `stretch`: the margin box fills the containing block (content
        // size = space - margins - padding - borders, auto margins as 0).
        let base_w = cbw.unwrap_or(0.0);
        let stretch_w = |c: f32| (c - style.margin.left.resolve_or_zero(base_w) - style.margin.right.resolve_or_zero(base_w) - pb_h).max(0.0);
        let pb_v_full = style.padding.top.resolve_or_zero(base_w) + style.padding.bottom.resolve_or_zero(base_w) + style.border_width.top + style.border_width.bottom;
        let stretch_h = |c: f32| stretch_height(style, c, pb_v_full, self.stretch_ignores_margins);
        // `width`/`height` attributes arrive as presentational hints in the
        // computed style; an explicit `auto` (e.g. `height: auto`) must
        // keep the ratio instead of falling back to the attribute.
        let mut sw = match style.width {
            Length::Px(v) => Some(adj_w(v)),
            Length::Percent(p) => cbw.map(|c| adj_w(c * p / 100.0)),
            l @ Length::Math(_) if rabbithole_style::is_stretch(l) => cbw.map(stretch_w),
            l if rabbithole_style::is_calc_size(l) => rabbithole_style::resolve_calc_size(l, cbw, None).map(|v| adj_w(v.max(0.0))),
            l @ (Length::Calc(..) | Length::Math(_)) => cbw.map(|c| adj_w(l.resolve_or_zero(c))),
            Length::Auto | Length::MinContent | Length::MaxContent | Length::FitContent => None,
        };
        let mut sh = match style.height {
            Length::Px(v) => Some(adj_h(v)),
            Length::Percent(p) => cb_h.map(|c| adj_h(c * p / 100.0)),
            l @ Length::Math(_) if rabbithole_style::is_stretch(l) => cb_h.map(stretch_h),
            l if rabbithole_style::is_calc_size(l) => rabbithole_style::resolve_calc_size(l, cb_h, None).map(|v| adj_h(v.max(0.0))),
            l @ (Length::Calc(..) | Length::Math(_)) => cb_h.map(|c| adj_h(l.resolve_or_zero(c))),
            Length::Auto | Length::MinContent | Length::MaxContent | Length::FitContent => None,
        };
        let (iw, ih) = match (iw > 0.0, ih > 0.0, ratio.filter(|_| zero_image.is_none())) {
            (true, false, Some(r)) => (iw, iw / r),
            (false, true, Some(r)) => (ih * r, ih),
            _ => (iw, ih),
        };
        // An inline `<svg>` without width/height has only an intrinsic
        // ratio: its auto width fills the containing block (300px when that
        // is unknown, e.g. for intrinsic sizing); the height follows the
        // ratio. (Its raster's pixel size is not its CSS size.)
        // Likewise an `<object>` / `<embed>` showing an SVG document whose
        // width is a percentage or omitted (100%): it fills the containing
        // block like a nested document's viewport.
        // So does an SVG image with only a ratio (no natural width or
        // height): CSS 2.1 §10.3.2's suggested used width.
        let fill_width = !contained && (b.ratio_only
            || b.image.as_ref().and_then(|i| i.vector.as_ref()).is_some_and(|v| v.width.is_none())
                && b.node.and_then(|n| self.ctx.doc.tag(n)).is_some_and(|t| matches!(t, "object" | "embed"))
            || b.image.as_ref().filter(|i| !i.broken).and_then(|i| i.vector.as_ref()).is_some_and(|v| v.width.is_none() && v.height.is_none() && v.ratio.is_some() && v.zero_size == (false, false)));
        let size_for = |sw: Option<f32>, sh: Option<f32>| {
            let sw = match (sw, sh) {
                (None, None) if fill_width => Some(self.abs_fill_width.get().or(cbw).map(|c| (c - pb_h).max(0.0)).unwrap_or(300.0)),
                _ => sw,
            };
            match (sw, sh) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, ratio.map(|r| w / r).unwrap_or(ih)),
                (None, Some(h)) => (ratio.map(|r| h * r).unwrap_or(iw), h),
                // `aspect-ratio` without `auto` replaces the natural ratio: the
                // natural width stays and the height follows (CSS Sizing 4 §2).
                // (With `box-sizing: border-box` the ratio relates border boxes.)
                (None, None) => match css_ratio.filter(|_| !style.aspect_ratio_auto) {
                    Some(r) if iw > 0.0 && style.box_sizing == BoxSizing::BorderBox => (iw, ((iw + pb_h) / r - pb_v).max(0.0)),
                    Some(r) if iw > 0.0 => (iw, iw / r),
                    Some(r) if ih > 0.0 && style.box_sizing == BoxSizing::BorderBox => (((ih + pb_v) * r - pb_h).max(0.0), ih),
                    Some(r) if ih > 0.0 => (ih * r, ih),
                    _ => (iw, ih),
                },
            }
        };
        // An intrinsic calc-size() basis takes the automatic size, including
        // a ratio transferred from a definite opposite axis. When both axes
        // need it, use the same unmodified pair to avoid a sizing cycle.
        let calc_w = sw.is_none() && rabbithole_style::is_calc_size(style.width);
        let calc_h = sh.is_none() && rabbithole_style::is_calc_size(style.height);
        if calc_w || calc_h {
            let (w, h) = size_for(sw, sh);
            if calc_w {
                let basis = if style.box_sizing == BoxSizing::BorderBox { w + pb_h } else { w };
                sw = rabbithole_style::resolve_calc_size(style.width, cbw, Some(basis)).map(|v| adj_w(v.max(0.0)));
            }
            if calc_h {
                sh = rabbithole_style::resolve_calc_size(style.height, cb_h, Some(h + pb_v)).map(adj_h);
            }
        }
        let (mut w, mut h) = size_for(sw, sh);
        let cbw_v = cbw.unwrap_or(0.0);
        // Intrinsic keywords of min/max-width: the width transferred from
        // a definite height, else the natural width (CSS Sizing §5.1).
        let content_w = match (sh, ratio) {
            (Some(h), Some(r)) => h * r,
            _ => iw,
        };
        let max_w = if !width_limits { None } else { match style.max_width {
            Length::Px(v) => Some(adj_w(v)),
            Length::Percent(p) => cbw.map(|c| adj_w(c * p / 100.0)),
            l @ Length::Math(_) if rabbithole_style::is_stretch(l) => cbw.map(stretch_w),
            l @ (Length::Calc(..) | Length::Math(_)) => cbw.map(|c| adj_w(l.resolve_or_zero(c))),
            Length::MinContent | Length::MaxContent | Length::FitContent => Some(content_w),
            Length::Auto => None,
        } };
        let min_w = if !width_limits { None } else { match style.min_width {
            Length::MinContent | Length::MaxContent | Length::FitContent => Some(content_w),
            Length::Px(v) => Some(adj_w(v)),
            l @ Length::Math(_) if rabbithole_style::is_stretch(l) => cbw.map(stretch_w),
            l => l.resolve(cbw_v).filter(|_| cbw.is_some()).map(adj_w),
        } };
        // Intrinsic keywords of min/max-height: the automatic height
        // (without height and height limits, CSS Sizing §5.1).
        let intrinsic_kw = |l: Length| matches!(l, Length::MinContent | Length::MaxContent | Length::FitContent);
        let auto_h = if intrinsic_kw(style.min_height) || intrinsic_kw(style.max_height) {
            let mut st = style.clone();
            st.height = Length::Auto;
            st.min_height = Length::Auto;
            st.max_height = Length::Auto;
            Some(self.replaced_size_styled(b, &st, cbw, cb_h, pb_h, width_limits).1)
        } else {
            None
        };
        let max_h = match style.max_height {
            l if intrinsic_kw(l) => auto_h,
            l if rabbithole_style::is_stretch(l) => cb_h.map(stretch_h),
            l => l.resolve_definite(cb_h).map(adj_h),
        };
        let min_h = match style.min_height {
            l if intrinsic_kw(l) => auto_h,
            l if rabbithole_style::is_stretch(l) => cb_h.map(stretch_h),
            Length::Math(_) => None,
            l => l.resolve_definite(cb_h).map(adj_h).filter(|m| *m > 0.0),
        };
        let clamp_w = |v: f32| min_w.map_or(max_w.map_or(v, |m| v.min(m)), |m| max_w.map_or(v, |x| v.min(x)).max(m));
        let clamp_h = |v: f32| min_h.map_or(max_h.map_or(v, |m| v.min(m)), |m| max_h.map_or(v, |x| v.min(x)).max(m));
        // (A width from the fill fallback is not an author-specified one.)
        match (sw, sh) {
            (Some(_), Some(_)) => {
                w = clamp_w(w);
                h = clamp_h(h);
            }
            // One specified axis: clamped by its own limits, then the
            // other follows the ratio and is clamped by its own.
            (Some(_), None) => {
                w = clamp_w(w);
                h = clamp_h(ratio.map(|r| w / r).unwrap_or(ih));
            }
            (None, Some(_)) => {
                h = clamp_h(h);
                w = clamp_w(ratio.map(|r| h * r).unwrap_or(iw));
            }
            (None, None) if ratio.is_some() && w > 0.0 && h > 0.0 => {
                // CSS 2.1 §10.4 table: the min/max violations of a replaced
                // element with an intrinsic ratio (min wins over max).
                // An `aspect-ratio` of a border box relates border-box sizes, so the table is
                // evaluated on them (the content sizes plus the padding and borders).
                let (ox, oy) = if css_ratio.is_some() && style.box_sizing == BoxSizing::BorderBox && !style.aspect_ratio_auto { (pb_h, pb_v) } else { (0.0, 0.0) };
                let (min_wv, min_hv) = (min_w.map_or(0.0, |m| m + ox), min_h.map_or(0.0, |m| m + oy));
                let max_wv = max_w.map_or(f32::INFINITY, |m| (m + ox).max(min_wv));
                let max_hv = max_h.map_or(f32::INFINITY, |m| (m + oy).max(min_hv));
                let (w0, h0) = (w + ox, h + oy);
                let (wv_hi, wv_lo, hv_hi, hv_lo) = (w0 > max_wv, w0 < min_wv, h0 > max_hv, h0 < min_hv);
                (w, h) = match (wv_hi, wv_lo, hv_hi, hv_lo) {
                    (false, false, false, false) => (w0, h0),
                    (true, _, false, false) => (max_wv, (max_wv * h0 / w0).max(min_hv)),
                    (_, true, false, false) => (min_wv, (min_wv * h0 / w0).min(max_hv)),
                    (false, false, true, _) => ((max_hv * w0 / h0).max(min_wv), max_hv),
                    (false, false, _, true) => ((min_hv * w0 / h0).min(max_wv), min_hv),
                    (true, _, true, _) => {
                        if max_wv / w0 <= max_hv / h0 {
                            (max_wv, (max_wv * h0 / w0).max(min_hv))
                        } else {
                            ((max_hv * w0 / h0).max(min_wv), max_hv)
                        }
                    }
                    (_, true, _, true) => {
                        if min_wv / w0 <= min_hv / h0 {
                            ((min_hv * w0 / h0).min(max_wv), min_hv)
                        } else {
                            (min_wv, (min_wv * h0 / w0).min(max_hv))
                        }
                    }
                    (_, true, true, _) => (min_wv, max_hv),
                    (true, _, _, true) => (max_wv, min_hv),
                };
                (w, h) = ((w - ox).max(0.0), (h - oy).max(0.0));
            }
            (None, None) => {
                // CSS 2.1 §10.4 (a size of 0 takes the other axis from the ratio).
                if let Some(max) = max_w {
                    if w > max {
                        if w > 0.0 && ratio.is_some() {
                            h *= max / w;
                        }
                        w = max;
                    }
                }
                if let Some(min) = min_w {
                    if w < min {
                        if let Some(r) = ratio {
                            h = if w > 0.0 { h * min / w } else { min / r };
                        }
                        w = min;
                    }
                }
                if let Some(max) = max_h {
                    if h > max {
                        if h > 0.0 && ratio.is_some() {
                            w *= max / h;
                        }
                        h = max;
                    }
                }
                if let Some(min) = min_h {
                    if h < min {
                        if let Some(r) = ratio {
                            w = if h > 0.0 { w * min / h } else { min * r };
                            if let Some(mw) = max_w {
                                w = w.min(mw);
                            }
                        }
                        h = min;
                    }
                }
            }
        }
        // A CSS `aspect-ratio` of a border box (`box-sizing: border-box`,
        // not `auto <ratio>`) relates the border-box sizes.
        if let (Some(r), true, false) = (css_ratio, style.box_sizing == BoxSizing::BorderBox, style.aspect_ratio_auto) {
            if pb_v > 0.0 || pb_h > 0.0 {
                if sw.is_some() && sh.is_none() {
                    h = ((w + pb_h) / r - pb_v).max(0.0);
                } else if sw.is_none() {
                    w = ((h + pb_v) * r - pb_h).max(0.0);
                }
            }
        }
        (w.max(0.0), h.max(0.0))
    }

    /// Lay out a float child and place it in the BFC.
    pub(crate) fn layout_float(&mut self, child: &mut LayoutBox, cb: &Cb, y: f32, bfc: &mut Bfc) {
        let y = if child.style.clear != Clear::None { y.max(bfc.float_clear_y(child.style.clear)) } else { y };
        let mut inner = Bfc::new();
        self.layout_block(child, cb, y, &mut inner, WidthMode::ShrinkToFit);
        let m = child.margin;
        let w = child.rect.w + m.horizontal();
        let h = child.rect.h + m.vertical();
        let left = child.flow == Flow::FloatLeft;
        let (fx, fy) = if crate::first_letter::is_initial_letter(child) {
            bfc.place_initial(left, w, h, y, cb.x, cb.width)
        } else {
            bfc.place(left, w, h, y, cb.x, cb.width)
        };
        let dx = fx + m.left - child.rect.x;
        let dy = fy + m.top - child.rect.y;
        child.translate(dx, dy);
        bfc.set_shape(child, cb.width, self.ctx.background_images);
    }

    /// Lay out an atomic inline-level box (inline-block / image) at a
    /// provisional origin; the caller translates it into place.
    pub(crate) fn layout_atomic(&mut self, child: &mut LayoutBox, avail_w: f32, cb_h: Option<f32>) {
        let cb = Cb {
            x: 0.0,
            width: avail_w,
            height: cb_h,
        };
        let full_width = child.attr_size.0 == Some(-1.0) && child.kind != BoxKind::Image;
        let mode = if child.kind == BoxKind::Image {
            WidthMode::Fill
        } else if full_width {
            let m = resolve_edges(&child.style.margin, avail_w);
            WidthMode::Fixed((avail_w - m.left - m.right - horizontal_extras(&child.style, avail_w)).max(0.0))
        } else {
            WidthMode::ShrinkToFit
        };
        let mut inner = Bfc::new();
        self.layout_block(child, &cb, 0.0, &mut inner, mode);
    }

    /// Lay out the absolutely positioned descendants whose containing block
    /// is `b` (padding box `cb`).
    /// Returns whether any such descendant exists.
    /// Lay out the absolutely positioned (and, when transformed, fixed)
    /// descendants `b` is the containing block of.
    pub(crate) fn layout_abs_descendants_of(&mut self, b: &mut LayoutBox, cb: Rect) {
        let saved = std::mem::replace(&mut self.fixed_cb, b.style.establishes_fixed_containing_block());
        let saved_rtl = std::mem::replace(&mut self.abs_cb_rtl, b.style.direction == rabbithole_style::Direction::Rtl);
        let saved_scroll = std::mem::replace(&mut self.abs_cb_scroll, crate::flex::is_scroll_container(&b.style));
        let saved_icb = std::mem::replace(&mut self.abs_cb_icb, false);
        let scrollable = if self.anchor_areas.scrollable.is_empty() || !has_abs_descendants(b) { None } else {
            scrollable_containing_block(b).map(|sc| (cb, Rect::new(cb.x + sc.x - b.padding_rect().x, cb.y + sc.y - b.padding_rect().y, sc.w, sc.h)))
        };
        let saved_scrollable = std::mem::replace(&mut self.abs_cb_scrollable, scrollable);
        self.layout_abs_descendants(b, cb);
        self.abs_cb_scrollable = saved_scrollable;
        self.abs_cb_icb = saved_icb;
        self.fixed_cb = saved;
        self.abs_cb_rtl = saved_rtl;
        self.abs_cb_scroll = saved_scroll;
    }

    pub(crate) fn layout_abs_descendants(&mut self, b: &mut LayoutBox, cb: Rect) -> bool {
        // The common case needs no inline geometry or allocation. Preserve
        // this fact on reused subtrees, just as the recursive walk below does.
        // A positioned descendant stops the normal absolute-position walk.
        // Fixed descendants can still belong to this transformed container.
        let through_positioned = self.fixed_cb && has_contained_fixed(b);
        if b.no_abs_below && !through_positioned {
            return false;
        }
        if !through_positioned && !has_abs_descendants(b) {
            b.no_abs_below = true;
            return false;
        }
        // Walking every line of the containing block for positioned inline
        // fragments is only needed when an inline element is the
        // containing block of some absolutely positioned box.
        let inline_cbs = if self.needs_inline_cbs() { inline_containing_blocks(b) } else { HashMap::new() };
        let mut ancestors = HashMap::new();
        let mode = if through_positioned { PositionedDescendants::AbsoluteAndFixed } else { PositionedDescendants::Absolute };
        let found = self.layout_abs_descendants_with(b, cb, &inline_cbs, &mut ancestors, mode);
        b.no_abs_below = !found;
        found
    }

    /// Does any absolutely positioned or fixed box (element, `::before`,
    /// `::after`) have an inline element as its nearest positioned
    /// ancestor? Computed once per layouter from the styles.
    fn needs_inline_cbs(&mut self) -> bool {
        if let Some(v) = self.inline_cbs_needed {
            return v;
        }
        let ctx = self.ctx;
        let styles = &ctx.styles;
        let doc = ctx.doc;
        let out_of_flow = |s: &rabbithole_style::ComputedStyle| matches!(s.position, Position::Absolute | Position::Fixed);
        let inline_cb = |mut cur: Option<rabbithole_dom::NodeId>| {
            while let Some(n) = cur {
                if let Some(s) = styles.get(n) {
                    if contains_absolutes(s) {
                        return s.display == rabbithole_style::Display::Inline;
                    }
                }
                cur = doc.flat_parent(n);
            }
            false
        };
        let mut needed = false;
        for n in 0..styles.styles.len() {
            let own = styles.styles[n].as_deref().is_some_and(out_of_flow);
            let pseudo = [&styles.before, &styles.after].iter().any(|v| v.get(n).and_then(|s| s.as_deref()).is_some_and(out_of_flow));
            if (own && inline_cb(doc.flat_parent(n))) || (pseudo && inline_cb(Some(n))) {
                needed = true;
                break;
            }
        }
        self.inline_cbs_needed = Some(needed);
        needed
    }

    fn positioned_ancestor(&self, node: rabbithole_dom::NodeId, cache: &mut HashMap<rabbithole_dom::NodeId, Option<rabbithole_dom::NodeId>>) -> Option<rabbithole_dom::NodeId> {
        if let Some(&ancestor) = cache.get(&node) {
            return ancestor;
        }
        let ancestor = if self.ctx.styles.get(node).is_some_and(|s| contains_absolutes(s)) {
            Some(node)
        } else {
            self.ctx.doc.flat_parent(node).and_then(|parent| self.positioned_ancestor(parent, cache))
        };
        cache.insert(node, ancestor);
        ancestor
    }

    /// The viewport rectangle where fixed boxes are being positioned.
    fn viewport_cb(&self) -> Rect {
        self.fixed_viewport.unwrap_or_else(|| Rect::new(0.0, 0.0, self.ctx.viewport_width, self.ctx.viewport_height))
    }

    fn layout_abs_descendants_with(&mut self, b: &mut LayoutBox, cb: Rect, inline_cbs: &HashMap<rabbithole_dom::NodeId, Rect>, ancestors: &mut HashMap<rabbithole_dom::NodeId, Option<rabbithole_dom::NodeId>>, mode: PositionedDescendants) -> bool {
        // Into a vertical subtree's logical space.
        let saved_viewport = self.fixed_viewport;
        if let Some(m) = b.wm_transform {
            self.fixed_viewport = Some(crate::wm::to_logical(m, self.viewport_cb()));
        }
        let logical_cbs;
        let (cb, inline_cbs) = match b.wm_transform {
            Some(m) => {
                logical_cbs = inline_cbs.iter().map(|(&n, &r)| (n, crate::wm::to_logical(m, r))).collect();
                (crate::wm::to_logical(m, cb), &logical_cbs)
            }
            None => (cb, inline_cbs),
        };
        let mut found = false;
        let laid = self.abs_layouts;
        for i in 0..b.children.len() {
            let fixed = b.children[i].style.position == Position::Fixed;
            if b.children[i].flow == Flow::Absolute && (mode != PositionedDescendants::FixedOnly || fixed) {
                let static_pos = b.children[i].static_pos;
                let area = b.children[i].abs_node().and_then(|n| {
                    if mode == PositionedDescendants::FixedOnly { return None; }
                    // An inline containing block without any fragment (no
                    // content on any line) is an empty box where the
                    // absolute box would have been placed statically.
                    let empty_inline = |this: &Self, ancestors: &mut HashMap<rabbithole_dom::NodeId, Option<rabbithole_dom::NodeId>>| {
                        let parent = if b.children[i].pseudo.is_some() { Some(n) } else { this.ctx.doc.flat_parent(n) };
                        let a = parent.and_then(|p| this.positioned_ancestor(p, ancestors))?;
                        // Transform-like properties do not apply to non-atomic inlines, so
                        // only positioning or a filter makes one a containing block.
                        let inline = this.ctx.styles.get(a).is_some_and(|s| s.display == rabbithole_style::Display::Inline
                            && (s.position != Position::Static || s.will_change_abs_cb || !s.filters.is_empty() || !s.backdrop_filters.is_empty()));
                        (inline && !this.abs_cb.contains_key(&n)).then(|| Rect::new(static_pos.0, static_pos.1, 0.0, 0.0))
                    };
                    if inline_cbs.is_empty() {
                        return self.abs_cb.get(&n).copied().or_else(|| empty_inline(self, ancestors));
                    }
                    // Inline elements have no LayoutBox after flattening.
                    // Their first/last fragments still establish the nearest
                    // positioned ancestor's containing block, including for
                    // absolutes nested inside static inline-blocks.
                    let parent = if b.children[i].pseudo.is_some() { Some(n) } else { self.ctx.doc.flat_parent(n) };
                    parent.and_then(|p| self.positioned_ancestor(p, ancestors))
                        .and_then(|a| inline_cbs.get(&a).copied())
                        .or_else(|| self.abs_cb.get(&n).copied())
                        .or_else(|| empty_inline(self, ancestors))
                });
                let block_level = matches!(b.formatting, Formatting::Block | Formatting::Inline) && !b.children[i].style.display_before_blockification.is_inline_level();
                // (Inline-level static positions of right-to-left lines are
                // the hypothetical box's right edge too.)
                let static_right = matches!(b.formatting, Formatting::Block | Formatting::Inline) && b.style.direction == rabbithole_style::Direction::Rtl;
                // The static-position rectangle of a block-level box: the
                // parent's content box in the inline axis, its static
                // position in the block axis (CSS Position §4.1).
                let static_rect = Some(StaticRect {
                    block_level,
                    x: b.content_rect.x,
                    w: b.content_rect.w,
                    rtl: b.style.direction == rabbithole_style::Direction::Rtl,
                    justify_items: (b.style.justify_items, rabbithole_style::AlignMods::of_item(b.style.justify_items, b.style.justify_items_flags)),
                    horizontal: b.style.writing_mode == rabbithole_style::WritingMode::HorizontalTb,
                    wm: b.style.writing_mode,
                });
                let columns = b.col_pieces.as_deref().filter(|_| b.formatting == Formatting::Flex
                    && !contains_positioned(&b.style) && !fixed && b.children[i].static_align.is_some());
                if let Some(cols) = columns.filter(|_| b.style.height.is_auto()) {
                    if let Some(a) = &mut b.children[i].static_align {
                        a.size.1 = cols.content.h;
                    }
                }
                self.layout_absolute(&mut b.children[i], area.unwrap_or(cb), static_right, static_rect, columns);
                let abs = &b.children[i];
                self.abs_layouts += u64::from(!abs.reused_layout && !abs.children.is_empty());
                found = true;
            }
            let child = &mut b.children[i];
            if child.style.establishes_fixed_containing_block() { continue; }
            if mode != PositionedDescendants::FixedOnly && child.style.position == Position::Static && !child.style.will_change_abs_cb &&
                (!child.no_abs_below || mode == PositionedDescendants::AbsoluteAndFixed) {
                let f = self.layout_abs_descendants_with(child, cb, inline_cbs, ancestors, mode);
                child.no_abs_below = !f;
                found |= f;
            } else if mode == PositionedDescendants::FixedOnly ||
                (mode == PositionedDescendants::AbsoluteAndFixed && (child.style.position != Position::Static || child.style.will_change_abs_cb)) {
                // Its absolute descendants have already been positioned by
                // their own containing block. Only fixed boxes escape it.
                found |= self.layout_abs_descendants_with(child, cb, inline_cbs, ancestors, PositionedDescendants::FixedOnly);
            }
        }
        self.fixed_viewport = saved_viewport;
        b.reused_layout &= self.abs_layouts == laid;
        found
    }

    fn layout_absolute(&mut self, c: &mut LayoutBox, cb: Rect, static_right: bool, static_rect: Option<StaticRect>, columns: Option<&crate::multicol::ColPieces>) {
        let fixed_cb = std::mem::take(&mut self.fixed_cb);
        // A top-layer box is positioned as a sibling of the document root.
        let top_layer = c.is_top_layer_root();
        let saved_rtl = self.abs_cb_rtl;
        let saved_scroll = self.abs_cb_scroll;
        let (cb, static_rect) = if top_layer {
            self.abs_cb_scroll = false;
            c.static_pos = (0.0, 0.0);
            c.static_align = None;
            self.abs_cb_rtl = self.ctx.doc.html_element().and_then(|n| self.ctx.styles.get(n))
                .is_some_and(|style| style.direction == rabbithole_style::Direction::Rtl);
            let cb = Rect::new(0.0, 0.0, self.ctx.viewport_width, self.ctx.viewport_height);
            let sr = StaticRect {
                block_level: true,
                x: cb.x,
                w: cb.w,
                rtl: self.abs_cb_rtl,
                justify_items: (ItemAlign::Normal, Default::default()),
                horizontal: true,
                wm: rabbithole_style::WritingMode::HorizontalTb,
            };
            (cb, Some(sr))
        } else {
            (cb, static_rect)
        };
        self.layout_absolute_in(c, cb, static_right && !top_layer, static_rect, fixed_cb && !top_layer, columns);
        self.fixed_cb = fixed_cb;
        self.abs_cb_rtl = saved_rtl;
        self.abs_cb_scroll = saved_scroll;
        if fixed_cb && !top_layer && c.style.position == Position::Fixed {
            // Positioned against a transformed ancestor, not the viewport.
            c.fixed = false;
        }
    }

    fn layout_absolute_in(&mut self, c: &mut LayoutBox, cb: Rect, static_right: bool, static_rect: Option<StaticRect>, fixed_cb: bool, columns: Option<&crate::multicol::ColPieces>) {
        let cb = if c.style.position == Position::Fixed && !fixed_cb {
            if c.is_top_layer_root() { Rect::new(0.0, 0.0, self.ctx.viewport_width, self.ctx.viewport_height) } else { self.viewport_cb() }
        } else {
            cb
        };
        let mut style = c.style.clone();
        let anchored = if self.anchor_areas.is_empty() { None } else {
            c.anchor_key().and_then(|n| self.anchor_areas.areas.get(&n)).copied()
        };
        let containing = cb;
        // The area is in final document coordinates, while this box is laid
        // out with its containing block where it stands during layout: an
        // absolutely positioned container is moved into place afterwards.
        let anchored = anchored.map(|mut a| {
            let (dx,dy) = a.origin.map_or((0.,0.),|o| (containing.x - o.0,containing.y - o.1));
            if dx.abs() > 0.001 || dy.abs() > 0.001 {
                a.area = a.area.translate(dx,dy);
                a.center = (a.center.0 + dx,a.center.1 + dy);
            }
            a
        });
        let scrolled = match self.abs_cb_scrollable {
            Some((padding, scrollable)) if c.anchor_key().is_some_and(|k| self.anchor_areas.scrollable.contains(&k))
                && (padding.x - cb.x).abs() < 0.01 && (padding.y - cb.y).abs() < 0.01 && (padding.w - cb.w).abs() < 0.01 && (padding.h - cb.h).abs() < 0.01 => scrollable,
            _ => cb,
        };
        let cb = anchored.map_or(scrolled,|a| a.area);
        // `anchor-center` aligns in the inset-modified containing block, whose
        // auto insets are zero.
        let centered = if self.anchor_areas.is_empty() || anchored.is_some() { None } else {
            c.anchor_key().and_then(|n| self.anchor_areas.centers.get(&n)).copied().map(|mut k| {
                let (dx,dy) = k.origin.map_or((0.,0.),|o| (containing.x - o.0,containing.y - o.1));
                k.x = k.x.map(|x| x + dx);
                k.y = k.y.map(|y| y + dy);
                k
            })
        };
        // In an `anchor-center` axis auto margins are zero too (CSS Anchor
        // Positioning 1, "anchor-center").
        if let Some(k) = centered {
            let x = k.x.is_some() && (style.margin.left.is_auto() || style.margin.right.is_auto());
            let y = k.y.is_some() && (style.margin.top.is_auto() || style.margin.bottom.is_auto());
            if x || y {
                let margin = &mut std::rc::Rc::make_mut(&mut style).margin;
                let zero = |m: &mut Length| if m.is_auto() { *m = Length::Px(0.0) };
                if x { zero(&mut margin.left); zero(&mut margin.right); }
                if y { zero(&mut margin.top); zero(&mut margin.bottom); }
            }
        }
        let auto = anchored.map(|_| 0.0);
        let auto_x = auto.or(centered.and_then(|k| k.x).map(|_| 0.0));
        let auto_y = auto.or(centered.and_then(|k| k.y).map(|_| 0.0));
        let mut l = style.inset.left.resolve(cb.w).or(auto_x);
        let mut r = style.inset.right.resolve(cb.w).or(auto_x);
        let t = style.inset.top.resolve(cb.h).or(auto_y);
        let mut btm = style.inset.bottom.resolve(cb.h).or(auto_y);
        // Insets that cross leave an inset-modified containing block of no
        // size at the start inset (CSS Position 3, inset-modified containing block).
        if let (Some(start), Some(end)) = (l, r) {
            if start + end > cb.w {
                if self.abs_cb_rtl { l = Some(cb.w - end) } else { r = Some(cb.w - start) }
            }
        }
        if let (Some(start), Some(end)) = (t, btm) {
            if start + end > cb.h { btm = Some(cb.h - start); }
        }
        // A `justify-self` / `align-self` of `stretch` makes the automatic
        // size of a replaced box fill the inset-modified containing block,
        // where `normal` keeps its natural size (CSS Position 3 §4.1).
        let replaced = if c.wm_wrapper { c.children.first().is_some_and(|r| r.kind == BoxKind::Image) } else { c.kind == BoxKind::Image };
        let fill_x = replaced && style.width.is_auto() && style.justify_self == ItemAlign::Stretch && l.is_some() && r.is_some();
        let fill_y = replaced && style.height.is_auto() && style.align_self == ItemAlign::Stretch && t.is_some() && btm.is_some();
        let unfilled = (fill_x || fill_y).then(|| {
            let saved = c.style.clone();
            let stretched = std::rc::Rc::make_mut(&mut style);
            if fill_x { stretched.width = rabbithole_style::stretch_length(); }
            if fill_y { stretched.height = rabbithole_style::stretch_length(); }
            c.style = style.clone();
            // (The image inside a writing-mode wrapper is transposed.)
            let inner = c.wm_wrapper.then(|| c.children.first_mut()).flatten().map(|r| {
                let saved = r.style.clone();
                let turned = std::rc::Rc::make_mut(&mut r.style);
                if turned.layout_transposed {
                    if fill_x { turned.height = rabbithole_style::stretch_length(); }
                    if fill_y { turned.width = rabbithole_style::stretch_length(); }
                } else {
                    if fill_x { turned.width = rabbithole_style::stretch_length(); }
                    if fill_y { turned.height = rabbithole_style::stretch_length(); }
                }
                r.layout_cache = None;
                saved
            });
            c.layout_cache = None;
            (saved, inner)
        });
        let ml = style.margin.left.resolve_or_zero(cb.w);
        let mr = style.margin.right.resolve_or_zero(cb.w);
        let mt = style.margin.top.resolve_or_zero(cb.w);
        let mb = style.margin.bottom.resolve_or_zero(cb.w);
        let pb_h = horizontal_extras(&style, cb.w);
        let p = resolve_edges(&style.padding, cb.w);
        let pb_v = p.top + p.bottom + style.border_width.top + style.border_width.bottom;
        let ratio = style.aspect_ratio().filter(|r| *r > 0.0 && c.kind != BoxKind::Image);
        let mut ratio_stretched_height = None;
        // A table's auto width is shrink-to-fit, even between two insets.
        // (An orthogonal table is inside its writing-mode wrapper.)
        let formatting = if c.wm_wrapper { c.children.first().map_or(c.formatting, |r| r.formatting) } else { c.formatting };
        let table = matches!(formatting, Formatting::Table | Formatting::TableWrapper);
        let limit_stretch_w = rabbithole_style::is_stretch(style.min_width) || rabbithole_style::is_stretch(style.max_width);
        let any_stretch_w = limit_stretch_w || rabbithole_style::is_stretch(style.width);
        let border_box = style.box_sizing == BoxSizing::BorderBox;
        let calc_stretches = ratio.is_none() && c.kind != BoxKind::Image;
        let auto_like = |l: Length| l.is_auto() || calc_stretches && is_auto_calc_size(l);
        let (mut mode, mut avail) = match (l, r, auto_like(style.width)) {
            (Some(l), Some(r), true) if table && style.justify_self != ItemAlign::Stretch || (anchored.is_some() && style.justify_self != ItemAlign::Stretch) => (WidthMode::ShrinkToFit, (cb.w - l - r).max(0.0)),
            // An auto width between two insets is fit-content when
            // `justify-self` aligns the box (CSS Align §6.1, Position §4).
            (Some(l), Some(r), true) if static_rect.is_some()
                && !matches!(style.justify_self, ItemAlign::Auto | ItemAlign::Normal | ItemAlign::Stretch)
                && abs_align_fraction_bl(style.justify_self, rabbithole_style::AlignMods::of_item(style.justify_self, style.justify_self_flags), false, false, true).is_some()
                => (WidthMode::ShrinkToFit, (cb.w - l - r).max(0.0)),
            // (A `stretch` minimum or maximum fills the space between the insets.)
            (Some(l), Some(r), true) => (WidthMode::Fixed(calc_size_of_inner(style.width, Some(cb.w), (cb.w - l - r - ml - mr - pb_h).max(0.0), border_box, pb_h)), if limit_stretch_w { (cb.w - l - r).max(0.0) } else { cb.w }),
            _ => {
                // With both insets auto the box starts at its static
                // position (CSS 2.1 §10.3.7); one left of the containing
                // block (a grid area) widens the space up to its right edge.
                let before = if l.is_none() && r.is_none() && c.static_align.is_none() && !static_right {
                    // (A `stretch` width, minimum or maximum fills the space after the static position.)
                    if any_stretch_w { (c.static_pos.0 - cb.x).max(0.0) } else { (c.static_pos.0 + ml - cb.x).min(0.0) }
                } else {
                    0.0
                };
                let used = if any_stretch_w { l.unwrap_or(before) + r.unwrap_or(0.0) } else { l.or(r).unwrap_or(before) };
                // A specified width resolves against the whole containing
                // block; only shrink-to-fit uses the space past an inset.
                // (`stretch` and other math sizes keep the inset-modified space.)
                // (A replaced element resolves its sizes, percentages
                // included, against the whole containing block.)
                let specified = (matches!(style.width, Length::Px(_) | Length::Percent(_) | Length::Calc(..))
                    && !matches!(style.min_width, Length::Math(_)) && !matches!(style.max_width, Length::Math(_))
                    && c.kind != BoxKind::Image && ratio.is_none() && !table)
                    || (c.kind == BoxKind::Image && !rabbithole_style::is_stretch(style.width));
                (WidthMode::ShrinkToFit, if specified { cb.w } else { (cb.w - used).max(0.0) })
            }
        };
        if let Some(ratio) = ratio {
            // Insets do not make both automatic axes stretch independently:
            // the chosen axis determines the other through the ratio first.
            // Keep percentage lengths based on the complete containing block.
            avail = cb.w;
            if style.width.is_auto() {
                let from_height = |height: f32| {
                    if style.box_sizing == BoxSizing::BorderBox && !style.aspect_ratio_auto { ((height + pb_v) * ratio - pb_h).max(0.0) } else { height * ratio }
                };
                let definite_h = self.resolve_height(&style, Some(cb.h), pb_v);
                // `align-self: stretch` stretches the height whatever the
                // horizontal insets; `justify-self: stretch` keeps the
                // filled width, and a self-position in the inline axis
                // takes the box out of stretching (CSS Position 3 §4).
                let fill_w = style.justify_self == ItemAlign::Stretch && l.is_some() && r.is_some();
                let self_w = !matches!(style.justify_self, ItemAlign::Auto | ItemAlign::Normal | ItemAlign::Stretch);
                let stretched_h = match (t, btm, l, r) {
                    (Some(t), Some(bt), _, _) if style.height.is_auto() && (l.is_none() || r.is_none() || style.align_self == ItemAlign::Stretch) => Some((cb.h - t - bt - mt - mb - pb_v).max(0.0)),
                    _ => None,
                };
                if definite_h.is_none() {
                    ratio_stretched_height = stretched_h;
                }
                let (min_content, max_content) = self.intrinsic(c);
                let mut width = if let (true, Some(left), Some(right)) = (fill_w, l, r) {
                    (cb.w - left - right - ml - mr - pb_h).max(0.0)
                } else if let Some(height) = definite_h.or(stretched_h) {
                    let mut width = from_height(height);
                    if style.min_width.is_auto()
                        && !matches!(style.overflow_x, rabbithole_style::Overflow::Hidden | rabbithole_style::Overflow::Scroll | rabbithole_style::Overflow::Auto)
                    {
                        width = width.max(min_content);
                    }
                    width
                } else if let (false, Some(left), Some(right)) = (self_w, l, r) {
                    (cb.w - left - right - ml - mr - pb_h).max(0.0)
                } else {
                    shrink_to_fit(min_content, max_content, (cb.w - l.unwrap_or(0.0) - r.unwrap_or(0.0) - ml - mr - pb_h).max(0.0))
                };
                // Definite constraints in the opposite axis also constrain
                // an automatic width. A minimum wins over a smaller maximum.
                let adjust_h = |height: f32| if style.box_sizing == BoxSizing::BorderBox { (height - pb_v).max(0.0) } else { height.max(0.0) };
                if let Some(max) = style.max_height.resolve(cb.h) {
                    width = width.min(from_height(adjust_h(max)));
                }
                if let Some(min) = style.min_height.resolve(cb.h) {
                    width = width.max(from_height(adjust_h(min)));
                }
                mode = WidthMode::Fixed(self.clamp_width(&style, width, cb.w, pb_h));
            }
        }
        // A block-axis `align-self` that aligns the box makes an auto height
        // between two insets fit-content (CSS Align §6.2).
        let fit_h = static_rect.is_some()
            && anchored.is_none()
            && auto_like(style.height)
            && !matches!(style.align_self, ItemAlign::Auto | ItemAlign::Normal | ItemAlign::Stretch)
            && abs_align_fraction_bl(style.align_self, rabbithole_style::AlignMods::of_item(style.align_self, style.align_self_flags), false, false, false).is_some();
        // A replaced box's `stretch` height fills the inset-modified block.
        // So does a `stretch` minimum or maximum height of any other box.
        let limit_stretch_h = c.kind != BoxKind::Image && !(style.height.has_percent() && !rabbithole_style::is_stretch(style.height))
            && (rabbithole_style::is_stretch(style.min_height) || rabbithole_style::is_stretch(style.max_height));
        let inner_h = if anchored.is_none() && (limit_stretch_h || c.kind == BoxKind::Image && rabbithole_style::is_stretch(style.height)) {
            let start = t.unwrap_or(if btm.is_none() { (c.static_pos.1 - cb.y).max(0.0) } else { 0.0 });
            cb.h - start - btm.unwrap_or(0.0)
        } else if c.wm_wrapper && anchored.is_none() && style.height.is_auto() && (t.is_some() || btm.is_some()) {
            // The inline size of an orthogonal box fits the space between
            // its insets (CSS Position 3, inset-modified containing block).
            (cb.h - t.unwrap_or(0.0) - btm.unwrap_or(0.0)).max(0.0)
        } else {
            cb.h
        };
        let inner_cb = Cb {
            x: cb.x,
            width: avail,
            height: Some(inner_h),
        };
        // `top` and `bottom` with an auto height: the box fills the space
        // between them (CSS 2.1 §10.6.4; overlays, outlines, `inset: 0`).
        if let Some(height) = ratio_stretched_height {
            self.forced_content_height = Some(height);
        } else if let (Some(t), Some(bt), true) = (t, btm, auto_like(style.height)) {
            if c.kind != BoxKind::Image && ratio.is_none() {
                // (A table is not stretched by the insets either.)
                if (anchored.is_none() && !fit_h && !table) || style.align_self == ItemAlign::Stretch {
                    self.forced_content_height = Some(calc_size_of_inner(style.height, Some(cb.h), (cb.h - t - bt - mt - mb - pb_v).max(0.0), border_box, pb_v));
                }
            }
        } else if rabbithole_style::is_stretch(style.height) && c.kind != BoxKind::Image && anchored.is_none() {
            // `height: stretch` fills the inset-modified containing block;
            // with both insets auto it starts at the static position, with
            // one set the other counts as zero (CSS Sizing 4 §3.1).
            let start = t.unwrap_or(if btm.is_none() { (c.static_pos.1 - cb.y).max(0.0) } else { 0.0 });
            self.forced_content_height = Some((cb.h - start - btm.unwrap_or(0.0) - mt - mb - pb_v).max(0.0));
        }
        let mut bfc = Bfc::new();
        // (An absolutely positioned box's `stretch` height keeps its margins.)
        let saved_ignore = std::mem::replace(&mut self.stretch_ignores_margins, (false, false));
        // (A replaced box with only a ratio fills the space the insets and
        // margins leave, CSS 2.1 §10.3.8; its percentages still resolve
        // against the containing block.)
        let fill = (c.kind == BoxKind::Image).then(|| (cb.w - l.unwrap_or(0.0) - r.unwrap_or(0.0) - ml - mr).max(0.0));
        let saved_fill = self.abs_fill_width.replace(fill);
        // Percentage paddings are of the containing block, not of the
        // space shrink-to-fit is given past an inset (CSS 2.1 §8.4).
        let p = style.padding;
        let unpadded = (avail != cb.w && !c.wm_wrapper && [p.top, p.right, p.bottom, p.left].iter().any(|v| v.has_percent())).then(|| {
            let saved = c.style.clone();
            let mut s = (*saved).clone();
            let px = |v: Length| Length::Px(v.resolve_or_zero(cb.w));
            (s.padding.top, s.padding.right, s.padding.bottom, s.padding.left) = (px(p.top), px(p.right), px(p.bottom), px(p.left));
            c.style = std::rc::Rc::new(s);
            saved
        });
        self.layout_block(c, &inner_cb, cb.y, &mut bfc, mode);
        if let Some(saved) = unpadded {
            c.style = saved;
        }
        self.abs_fill_width.set(saved_fill);
        self.stretch_ignores_margins = saved_ignore;
        self.forced_content_height = None;
        if let Some((saved, inner)) = unfilled {
            c.style = saved;
            c.layout_cache = None;
            if let (Some(saved), Some(r)) = (inner, c.children.first_mut()) {
                r.style = saved;
                r.layout_cache = None;
            }
        }
        // With both insets and a definite size, auto margins share the
        // remaining space (CSS 2.1 §10.3.7 / §10.6.4: centering with
        // `inset: 0; margin: auto`).
        // (An auto width that max-width / min-width changed counts as
        // specified: CSS 2.1 §10.4 recomputes with it.)
        let clamped_w = !table && style.width.is_auto() && matches!((l, r), (Some(l), Some(r)) if (c.rect.w + ml + mr - (cb.w - l - r)).abs() > 0.01);
        // So do the auto margins of a box that fits its content: one a
        // `justify-self` / `align-self` aligns, or a table.
        let fit_w = static_rect.is_some() && anchored.is_none() && style.width.is_auto()
            && !matches!(style.justify_self, ItemAlign::Auto | ItemAlign::Normal | ItemAlign::Stretch)
            && abs_align_fraction_bl(style.justify_self, rabbithole_style::AlignMods::of_item(style.justify_self, style.justify_self_flags), false, false, true).is_some();
        let table_fits = table && anchored.is_none();
        let sized_w = !style.width.is_auto() || c.kind == BoxKind::Image || ratio.is_some() || clamped_w || fit_w
            || table_fits && style.justify_self != ItemAlign::Stretch;
        let sized_h = !style.height.is_auto() || c.kind == BoxKind::Image || ratio.is_some() || fit_h
            || table_fits && style.align_self != ItemAlign::Stretch;
        let x = if let (Some(l), Some(r), true) = (l, r, sized_w) {
            let free = cb.w - l - r - c.rect.w;
            // Over-constrained: `left` is ignored in a right-to-left
            // containing block (CSS 2.1 §10.3.7), as is the margin on the
            // end side that would turn negative.
            let rtl = self.abs_cb_rtl;
            match (style.margin.left.is_auto(), style.margin.right.is_auto()) {
                (true, true) if rtl && free < 0.0 => cb.right() - r - c.rect.w,
                (true, true) => cb.x + l + (free / 2.0).max(0.0),
                (true, false) => cb.x + l + free - mr,
                (false, false) if rtl => cb.right() - r - mr - c.rect.w,
                _ => cb.x + l + ml,
            }
        } else if let Some(l) = l {
            cb.x + l + ml
        } else if let Some(r) = r {
            cb.right() - r - mr - c.rect.w
        } else if let Some(a) = c.static_align {
            {
                // (`safe`: not past the containing block's start edge.)
                let free = a.size.0 - c.rect.w - ml - mr;
                let x = c.static_pos.0 + ml + a.factor.0 * free;
                if a.safe.0 && free < 0.0 && x < cb.x { c.static_pos.0 + ml } else { x }
            }
        } else {
            if static_right { c.static_pos.0 - mr - c.rect.w } else { c.static_pos.0 + ml }
        };
        // (A stretched box too big for its insets also centers.)
        let overflows_h = style.margin.top.is_auto() && style.margin.bottom.is_auto()
            && matches!((t, btm), (Some(t), Some(bt)) if c.rect.h > cb.h - t - bt + 0.01);
        let y = if let (Some(t), Some(bt), true) = (t, btm, sized_h || overflows_h) {
            let free = cb.h - t - bt - c.rect.h;
            match (style.margin.top.is_auto(), style.margin.bottom.is_auto()) {
                (true, true) => cb.y + t + free / 2.0,
                (true, false) => cb.y + t + free - mb,
                _ => cb.y + t + mt,
            }
        } else if let Some(t) = t {
            cb.y + t + mt
        } else if let Some(bt) = btm {
            cb.bottom() - bt - mb - c.rect.h
        } else if let Some(a) = c.static_align {
            {
                let free = a.size.1 - c.rect.h - mt - mb;
                let y = c.static_pos.1 + mt + a.factor.1 * free;
                if a.safe.1 && free < 0.0 && y < cb.y { c.static_pos.1 + mt } else { y }
            }
        } else {
            c.static_pos.1 + mt
        };
        // Box alignment (CSS Align §6, Position §4): `justify-self` /
        // `align-self` align the box in its static-position rectangle, or
        // in the inset-modified containing block when both insets are set.
        let (mut x, mut y) = (x, y);
        if let Some(area) = anchored {
            // A box too big for its area stays within the scrollable area of
            // the initial containing block, which cannot be scrolled toward
            // its start edges.
            let viewport = (c.style.position == Position::Fixed && !fixed_cb) || c.is_top_layer_root();
            let icb = self.abs_cb_icb || viewport;
            let icb_rtl = icb && self.ctx.doc.html_element().and_then(|n| self.ctx.styles.get(n))
                .is_some_and(|s| s.direction == rabbithole_style::Direction::Rtl);
            let (vw,vh) = (self.ctx.viewport_width,self.ctx.viewport_height);
            let scrollable = [!viewport || self.doc_extent.0 > vw + 0.5, !viewport || self.doc_extent.1 > vh + 0.5];
            let within_icb = |pos: f32, outer: f32, (start,end): (f32,f32), (cb_start,cb_end): (f32,f32), start_is_end: bool, axis: usize, flags: rabbithole_style::AlignFlags| {
                // (CSS Align 3 §4.4: an overflowing box stays within the
                // containing block where it can.)
                if outer <= end - start || flags.has(rabbithole_style::AlignFlags::UNSAFE) { return pos; }
                let (mut low, mut high) = (cb_start.min(start), cb_end.max(end));
                if icb && !flags.has(rabbithole_style::AlignFlags::SAFE) && scrollable[axis] {
                    if start_is_end { low = f32::NEG_INFINITY } else { high = f32::INFINITY }
                }
                if outer > high - low { if start_is_end { high - outer } else { low } } else { pos.clamp(low,high - outer) }
            };
            if matches!(style.justify_self,ItemAlign::Auto | ItemAlign::Normal) && !style.margin.left.is_auto() && !style.margin.right.is_auto() {
                let outer = c.rect.w+ml+mr;
                let (start,end) = (cb.x+l.unwrap_or(0.),cb.right()-r.unwrap_or(0.));
                x = within_icb(area.align[0].offset(start,end,area.center.0,outer),outer,(start,end),(containing.x,containing.right()),icb_rtl,0,style.justify_self_flags)+ml;
            }
            if matches!(style.align_self,ItemAlign::Auto | ItemAlign::Normal) && !style.margin.top.is_auto() && !style.margin.bottom.is_auto() {
                let outer = c.rect.h+mt+mb;
                let (start,end) = (cb.y+t.unwrap_or(0.),cb.bottom()-btm.unwrap_or(0.));
                y = within_icb(area.align[1].offset(start,end,area.center.1,outer),outer,(start,end),(containing.y,containing.bottom()),false,1,style.align_self_flags)+mt;
            }
        }
        if let Some(sr) = static_rect {
            // `self-start` / `self-end` follow the box's own writing mode.
            let item_style = if c.wm_wrapper { c.children.first().map_or(&style, |r| &r.style) } else { &style };
            let item_rtl = item_style.direction == rabbithole_style::Direction::Rtl;
            let own_x = self_start_is_far(sr.wm, item_style.writing_mode, item_rtl, sr.wm == rabbithole_style::WritingMode::HorizontalTb);
            let own_y = self_start_is_far(sr.wm, item_style.writing_mode, item_rtl, sr.wm != rabbithole_style::WritingMode::HorizontalTb);
            // `auto` uses the parent's `*-items` for the static position
            // only; it is `normal` in the inset-modified containing block.
            let (js_static, jm_static) = if style.justify_self == ItemAlign::Auto { sr.justify_items } else { (style.justify_self, rabbithole_style::AlignMods::of_item(style.justify_self, style.justify_self_flags)) };
            // (`align-items` does not apply to block containers.)
            let (al_static, am_static) = (style.align_self, rabbithole_style::AlignMods::of_item(style.align_self, style.align_self_flags));
            let (js, jm) = (style.justify_self, rabbithole_style::AlignMods::of_item(style.justify_self, style.justify_self_flags));
            let (al, am) = (style.align_self, rabbithole_style::AlignMods::of_item(style.align_self, style.align_self_flags));
            let outer_w = c.rect.w + ml + mr;
            let outer_h = c.rect.h + mt + mb;
            match (l, r) {
                (None, None) if sr.block_level => {
                    if let Some(f) = abs_align_fraction(js_static, jm_static, sr.rtl, own_x, true) {
                        x = sr.x + (sr.w - outer_w) * f + ml;
                    }
                }
                (Some(l), Some(r)) if sized_w && !style.margin.left.is_auto() && !style.margin.right.is_auto() => {
                    if let Some(f) = abs_align_fraction_bl(js, jm, sr.rtl, own_x, true) {
                        let free = cb.w - l - r - outer_w;
                        let f = centered.and_then(|k| k.x).map_or(f, |center| if free.abs() < 0.001 { f } else { (center - outer_w / 2.0 - (cb.x + l)) / free });
                        let unsafe_ = style.justify_self_flags.0 & rabbithole_style::AlignFlags::UNSAFE != 0;
                        x = overflow_aligned_start((cb.x + l, cb.w - l - r), (cb.x, cb.right()), outer_w, f, jm.safe, unsafe_, sr.rtl, self.abs_cb_scroll);
                        // Centering on an anchor never pushes a box that fits out of the inset-modified containing block.
                        if centered.is_some_and(|k| k.x.is_some()) && !unsafe_ && outer_w <= cb.w - l - r { x = x.clamp(cb.x + l, cb.right() - r - outer_w); }
                        x += ml;
                    }
                }
                _ => {}
            }
            match (t, btm) {
                // A zero-height rectangle at the static position.
                (None, None) if sr.block_level => {
                    if let Some(f) = abs_align_fraction(al_static, am_static, false, own_y, false) {
                        y = c.static_pos.1 - outer_h * f + mt;
                    }
                }
                (Some(t), Some(bt)) if sized_h && !style.margin.top.is_auto() && !style.margin.bottom.is_auto() => {
                    if let Some(f) = abs_align_fraction_bl(al, am, false, own_y, false) {
                        let free = cb.h - t - bt - outer_h;
                        let f = centered.and_then(|k| k.y).map_or(f, |center| if free.abs() < 0.001 { f } else { (center - outer_h / 2.0 - (cb.y + t)) / free });
                        let unsafe_ = style.align_self_flags.0 & rabbithole_style::AlignFlags::UNSAFE != 0;
                        y = overflow_aligned_start((cb.y + t, cb.h - t - bt), (cb.y, cb.bottom()), outer_h, f, am.safe, unsafe_, false, self.abs_cb_scroll);
                        if centered.is_some_and(|k| k.y.is_some()) && !unsafe_ && outer_h <= cb.h - t - bt { y = y.clamp(cb.y + t, cb.bottom() - bt - outer_h); }
                        y += mt;
                    }
                }
                _ => {}
            }
        }
        if let Some(cols) = columns.filter(|_| c.static_align.is_some() && t.is_none() && btm.is_none()) {
            let (dx, dy) = cols.static_shift(c.static_pos, y);
            if l.is_none() && r.is_none() {
                x += dx;
            }
            y += dy;
        }
        // The static position is where the box would have been in flow; it
        // must not move with the box (laying it out again would drift).
        let static_pos = c.static_pos;
        c.translate(x - c.rect.x, y - c.rect.y);
        c.static_pos = static_pos;
    }

    /// Apply `position: relative` offsets after layout. `cbh` is the
    /// containing block's height when definite (percentage `top`/`bottom`
    /// against an indefinite height compute to `auto`, CSS 2.1 §9.3.2);
    /// `definite` says whether `b`'s own height is.
    /// Apply relative offsets (CSS 2.1 §9.4.3) below and at `b`. Returns
    /// whether anything moved. Clipping boxes whose contents moved measure
    /// their scrollable overflow again (relative offsets count in it).
    /// `cb_rtl`: the containing block is right-to-left (`right` wins over
    /// `left`, CSS 2.1 §9.4.3).
    fn apply_relative(&mut self, b: &mut LayoutBox, cbw: f32, cbh: Option<f32>, definite: bool, cb_rtl: bool) -> bool {
        let (iw, ih) = (b.content_rect.w, b.content_rect.h);
        let mut moved = false;
        // (A cell's height is its row's, which can change around contents
        // that did not: a percentage of it does too.)
        // (So can whether the height of an item is definite.)
        let definite_changed = std::mem::replace(&mut b.rel_definite, definite) != definite;
        if !b.reused_layout || b.kind == BoxKind::TableCell || definite_changed {
            // Anonymous blocks are transparent to percentages (CSS 2.1 §10.5).
            // Table parts resolve their children's offsets against their
            // specified height.
            let table_part = matches!(b.formatting, Formatting::Table | Formatting::TableRow) || crate::table::is_row_group(b);
            let inner_h = if b.kind == BoxKind::AnonymousBlock {
                cbh
            } else if table_part {
                match b.style.height {
                    Length::Px(h) => Some(h),
                    _ => None,
                }
            } else {
                // (The areas of a grid are definite, and so is the width of
                // a vertical container, laid out as its height.)
                (definite || b.formatting == Formatting::Grid || b.formatting == Formatting::Flex && b.style.writing_mode.is_vertical()).then_some(ih)
            };
            let rtl = b.style.direction == rabbithole_style::Direction::Rtl;
            for i in 0..b.children.len() {
                let d = item_height_definite(b, &b.children[i], definite).unwrap_or_else(|| height_definite(&b.children[i], definite));
                moved |= self.apply_relative(&mut b.children[i], iw, inner_h, d, rtl);
                // (An anonymous block shows its children the cell's height,
                // also when it is reused itself.)
                let anonymous = &mut b.children[i];
                if b.kind == BoxKind::TableCell && anonymous.kind == BoxKind::AnonymousBlock && anonymous.reused_layout {
                    let (w, rtl) = (anonymous.content_rect.w, anonymous.style.direction == rabbithole_style::Direction::Rtl);
                    let mut inside = false;
                    for c in &mut anonymous.children {
                        if c.style.position == Position::Relative && (c.style.inset.top.has_percent() || c.style.inset.bottom.has_percent()) {
                            let d = height_definite(c, d);
                            inside |= self.apply_relative(c, w, inner_h, d, rtl);
                        }
                    }
                    if inside {
                        anonymous.extent.set(None);
                        moved = true;
                    }
                }
            }
            let undone = b.layout_cache.as_mut().filter(|c| c.column_offsets == ColumnOffsets::Undone)
                .map(|c| c.column_offsets = ColumnOffsets::None).is_some();
            if moved || undone {
                b.extent.set(None);
                if let Some(c) = b.layout_cache.as_mut().filter(|c| moved && c.in_columns) {
                    c.column_offsets = ColumnOffsets::Applied;
                    b.contents_fp.set(None);
                }
                if b.clips {
                    self.refresh_scroll_extent(b);
                }
            }
        }
        if b.style.position == Position::Sticky {
            b.sticky_end_left = cb_rtl;
        }
        let mut want = (0.0, 0.0);
        if b.style.position == Position::Relative {
            let s = &b.style;
            // A grid item's offsets resolve against its grid area.
            let (cbw, cbh) = b.rel_basis.map_or((cbw, cbh), |(w, h)| (w, Some(h)));
            let (left, right) = (s.inset.left.resolve(cbw), s.inset.right.resolve(cbw).map(|v| -v));
            let dx = if cb_rtl { right.or(left) } else { left.or(right) }.unwrap_or(0.0);
            let vertical = |l: Length| match cbh {
                Some(h) => l.resolve(h),
                None if l.has_percent() => None,
                None => l.resolve(0.0),
            };
            let dy = vertical(s.inset.top).or_else(|| vertical(s.inset.bottom).map(|v| -v)).unwrap_or(0.0);
            want = (dx, dy);
        }
        // Boxes reused from the previous layout may carry their offset
        // already: apply only the difference.
        let (ax, ay) = b.rel_applied;
        b.translate(want.0 - ax, want.1 - ay);
        b.rel_applied = want;
        moved || want != (ax, ay)
    }

    /// Measure a clipping box's scrollable overflow again after its
    /// contents moved, keeping its scroll offset within it.
    fn refresh_scroll_extent(&mut self, b: &mut LayoutBox) {
        let size = scroll_extent(b);
        if size == (b.scroll_width, b.scroll_height) {
            return;
        }
        (b.scroll_width, b.scroll_height) = size;
        if !b.scroll_container {
            return;
        }
        let Some(&want) = b.node.and_then(|n| self.ctx.scroll_offsets.get(&n)) else { return };
        // (Offsets are measured in the unscrolled geometry.)
        let now = b.scroll_offset;
        b.scroll_offset = (0.0, 0.0);
        scroll_contents(b, now.0, now.1);
        extend_to_scrolling_area(b, want);
        let to = b.clamp_scroll_offset(want);
        self.clamped_scroll |= to != want;
        b.scroll_offset = to;
        if to != (0.0, 0.0) {
            scroll_contents(b, -to.0, -to.1);
        }
    }

    /// Position an outside list marker next to the first line.
    fn place_marker(&mut self, b: &mut LayoutBox, bfc: &Bfc) {
        // The marker of a previous layout must not place this one (the
        // first baseline of a box without lines is its marker's).
        b.marker = None;
        if let Some(size) = b.marker_image {
            return self.place_image_marker(b, size, bfc);
        }
        let text = match &b.marker_text {
            Some(t) => t.clone(),
            None => return,
        };
        if b.style.list_style_position == rabbithole_style::ListStylePosition::Inside && b.formatting == Formatting::Inline {
            return; // rendered as inline content
        }
        // `::marker` may override the marker's font and color.
        let style = b
            .node
            .and_then(|n| crate::pseudo_style(self.ctx.styles, n, rabbithole_css::PseudoElement::Marker))
            .unwrap_or_else(|| b.style.clone());
        let text: std::rc::Rc<str> = std::rc::Rc::from(self.expand_marker_tabs(&style, &text).as_str());
        let font = self.font_for(&style);
        let size = style.font_size;
        let width = self.measurer.width(font, size, &text);
        let baseline = b.first_baseline().unwrap_or_else(|| {
            let m = self.ctx.fonts.line_metrics(font, size);
            let lh = style.line_height.unwrap_or_else(|| rabbithole_gfx::font::normal_line_height(m));
            b.content_rect.y + (lh - (m.ascent + m.descent)) / 2.0 + m.ascent
        });
        // A built-in outside bullet sits in a gutter. Use the same
        // centre for all three shapes, independent of the advance of the
        // glyph we draw. Text counters end in a space, while author
        // content already includes its own spacing.
        use rabbithole_style::ListStyleType;
        let gap = if b.marker_raw {
            0.0
        } else if matches!(b.style.list_style_type, ListStyleType::Disc | ListStyleType::Circle | ListStyleType::Square) {
            let diameter = self.ctx.fonts.line_metrics(font, size).ascent.round() / 3.0;
            let center = 7.0 + diameter.floor() + diameter.round() / 2.0;
            center - width / 2.0
        } else {
            self.measurer.space_width(font, size)
        };
        // Next to the first line (which may have been pushed by a float).
        // (An indented first line carries its marker along.)
        let indent = if b.lines.is_empty() || b.style.text_indent_flags & 2 != 0 || b.style.direction == rabbithole_style::Direction::Rtl { 0.0 } else { b.style.text_indent.resolve_or_zero(b.content_rect.w).max(0.0) };
        let line_x = b.lines.first().map(|l| l.rect.x).unwrap_or_else(|| marker_line_x(b, bfc, size)) + indent;
        b.marker = Some(Marker {
            text,
            font,
            size,
            color: style.color,
            x: line_x - width - gap,
            baseline,
            width,
            height: 0.0,
        });
    }

    /// An outside `list-style-image` marker: the image at its concrete size
    /// before the first line, its bottom on the first baseline.
    fn place_image_marker(&mut self, b: &mut LayoutBox, (w, h): (f32, f32), bfc: &Bfc) {
        let style = b.style.clone();
        let font = self.font_for(&style);
        let size = style.font_size;
        let baseline = b.first_baseline().unwrap_or_else(|| {
            let m = self.ctx.fonts.line_metrics(font, size);
            let lh = style.line_height.unwrap_or_else(|| rabbithole_gfx::font::normal_line_height(m));
            b.content_rect.y + (lh - (m.ascent + m.descent)) / 2.0 + m.ascent
        });
        let gap = size * 0.45;
        let line_x = b.lines.first().map(|l| l.rect.x).unwrap_or_else(|| marker_line_x(b, bfc, size));
        b.marker = Some(Marker { text: std::rc::Rc::from(""), font, size, color: style.color, x: line_x - w - gap, baseline, width: w, height: h });
    }
}

/// Where the line of a list item without lines starts: its marker still
/// makes one line, which floats beside the item shorten.
fn marker_line_x(b: &LayoutBox, bfc: &Bfc, size: f32) -> f32 {
    if bfc.is_empty() {
        return b.content_rect.x;
    }
    bfc.inline_available(b.content_rect.y, b.style.line_height.unwrap_or(size).max(1.0), b.content_rect.x, b.content_rect.w).0
}

/// Does an element whose inline fragments are flattened into lines contain
/// its absolutely positioned descendants? Positioned inlines do, and so do
/// filtered ones (Filter Effects §5: `filter` / `backdrop-filter` other than
/// `none` establish a containing block for absolute descendants).
pub(crate) fn contains_absolutes(style: &rabbithole_style::ComputedStyle) -> bool {
    style.establishes_abs_containing_block()
        || (style.display == rabbithole_style::Display::Inline && (!style.filters.is_empty() || !style.backdrop_filters.is_empty()))
}

/// Is the box the containing block of its absolutely positioned
/// descendants (positioned or transformed)?
pub(crate) fn contains_positioned(style: &rabbithole_style::ComputedStyle) -> bool {
    style.establishes_abs_containing_block()
}

fn has_contained_fixed(b: &LayoutBox) -> bool {
    b.children.iter().any(|child| {
        child.style.position == Position::Fixed ||
            (!child.style.establishes_fixed_containing_block() && has_contained_fixed(child))
    })
}

fn has_abs_descendants(b: &LayoutBox) -> bool {
    b.children.iter().any(|child| {
        child.flow == Flow::Absolute
            || (child.style.position == Position::Static && !child.style.will_change_abs_cb && !child.no_abs_below && !child.style.establishes_fixed_containing_block() && has_abs_descendants(child))
    })
}

/// Positioned inlines are flattened into line fragments. Keep the first and
/// last padding edges, rather than their union: a wider intervening line must
/// not widen the absolute containing block (CSS Positioned Layout §2.1).
fn inline_containing_blocks(b: &LayoutBox) -> HashMap<rabbithole_dom::NodeId, Rect> {
    struct Edges {
        first: Rect,
        last: Rect,
        rtl: bool,
        transform: rabbithole_gfx::Matrix,
    }
    fn collect(b: &LayoutBox, transform: rabbithole_gfx::Matrix, out: &mut HashMap<rabbithole_dom::NodeId, Edges>) {
        for line in &b.lines {
            for fragment in &line.fragments {
                let (Some(node), FragmentKind::InlineBox { style, left_edge, right_edge }) = (fragment.node, &fragment.kind) else { continue };
                if !contains_absolutes(style) {
                    continue;
                }
                // Inline fragments are border boxes; the containing block
                // starts at the padding edge.
                let left = if *left_edge { style.border_width.left } else { 0.0 };
                let right = if *right_edge { style.border_width.right } else { 0.0 };
                let rect = Rect::new(
                    fragment.rect.x + left,
                    fragment.rect.y + style.border_width.top,
                    (fragment.rect.w - left - right).max(0.0),
                    (fragment.rect.h - style.border_width.top - style.border_width.bottom).max(0.0),
                );
                out.entry(node).and_modify(|edges| edges.last = rect).or_insert(Edges {
                    first: rect,
                    last: rect,
                    rtl: style.direction == rabbithole_style::Direction::Rtl,
                    transform,
                });
            }
        }
        let transform = b.wm_transform.map(|m| rabbithole_style::multiply_matrix(transform, m)).unwrap_or(transform);
        for child in &b.children {
            if child.flow != Flow::Absolute && child.style.position == Position::Static && !child.style.will_change_abs_cb {
                collect(child, transform, out);
            }
        }
    }
    let mut fragments = HashMap::new();
    collect(b, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], &mut fragments);
    fragments.into_iter().map(|(node, edges)| {
        let (left, right) = if edges.rtl { (edges.last.x, edges.first.right()) } else { (edges.first.x, edges.last.right()) };
        let rect = Rect::new(left, edges.first.y, (right - left).max(0.0), (edges.last.bottom() - edges.first.y).max(0.0));
        (node, rabbithole_gfx::path::transform_rect_bounds(&edges.transform, rect))
    }).collect()
}

/// Union of a box's border box, its fragments and its descendants
/// (respecting clips) — the area it occupies for scroll-size purposes.
pub(crate) fn content_bounds(b: &LayoutBox) -> Rect {
    content_bounds_scoped(b, true, true, true, MarginArea::Exact, OverflowProjection::default())
}

/// The areas a transformed child contributes to CSSOM scrolling bounds
/// and layout's scroll extent. Transforms establish a containing block
/// for absolute and fixed descendants. The two walks account for the
/// margins of deeper boxes differently.
pub(crate) fn transformed_overflow(b: &LayoutBox) -> Rect {
    content_bounds(b).union(&content_bounds_scoped(b, true, true, false, MarginArea::Exact, OverflowProjection::default()))
}

/// Is `c` in flow, or an out-of-flow box whose containing block is inside
/// the scroll container being measured (`abs_in`: some box between them
/// contains absolutely positioned boxes; `fixed_in`: fixed ones)?
#[inline]
fn contained_out_of_flow(c: &LayoutBox, abs_in: bool, fixed_in: bool) -> bool {
    if c.is_top_layer_root() {
        return false;
    }
    if c.flow != Flow::Absolute {
        return true;
    }
    if c.style.position == Position::Fixed {
        // (A box between them with a fixed containing block makes the
        // fixed box absolutely positioned against it, never `c.fixed`.)
        fixed_in
    } else {
        abs_in
    }
}

/// The area of a box that counts as its scrollable overflow.
#[derive(Clone, Copy)]
enum MarginArea {
    /// The border box.
    None,
    /// Relative movement can add ink, but not move collapsed margins
    /// into the overflow a second time. Those count back in flow.
    Shifted,
    /// The margin box united with the border box (a negative margin does not shrink it).
    Union,
    /// The margin box.
    Exact,
}

/// The block's used end margin can include a positive or negative
/// collapsed margin from its last child. An empty block can also have
/// collapsed both margins into its position. Neither changes the CSS
/// margins exposed by geometry APIs.
fn scroll_margin_bottom(b: &LayoutBox, block_flow: bool) -> f32 {
    if b.kind == BoxKind::Block && (block_flow || b.rect.h == 0.) { b.collapsed_bottom_margin } else { b.margin.bottom }
}

impl MarginArea {
    /// The area of the children of a box with `style`: flex and grid items
    /// count with their margin area (laid out turned, in a vertical writing
    /// mode, their margins are not kept per physical side: those use
    /// `otherwise` united with the border box, as the rest do), else `otherwise`.
    fn of_items(style: &rabbithole_style::ComputedStyle, otherwise: MarginArea) -> MarginArea {
        use rabbithole_style::Display;
        let items = matches!(style.display, Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid);
        match (items, style.writing_mode.is_vertical()) {
            (true, false) => MarginArea::Exact,
            (true, true) => MarginArea::Union,
            _ => otherwise,
        }
    }

    fn of(self, b: &LayoutBox, transformed: bool) -> Rect {
        if transformed || matches!(self, MarginArea::None | MarginArea::Shifted) {
            return b.rect;
        }
        let mut r = b.margin_rect();
        r.h += scroll_margin_bottom(b, matches!(self, MarginArea::Union)) - b.margin.bottom;
        if matches!(self, MarginArea::Union) { b.rect.union(&r) } else { r }
    }
}

/// Keep transformed boxes in the coordinate space where their bounds
/// are needed. Bounding a rotated subtree before the next rotation would
/// turn the empty corners of its bounding rectangle into extra overflow.
#[derive(Clone, Copy, Default)]
struct OverflowProjection<'a> {
    transform: Option<&'a rabbithole_gfx::Matrix>,
    scroller: Option<&'a ScrollBounds>,
}

impl<'a> OverflowProjection<'a> {
    fn into_scroller(s: &'a ScrollBounds) -> Self {
        Self { transform: None, scroller: s.scroll_container.then_some(s) }
    }

    fn map(self, r: Rect) -> Rect {
        let Some(m) = self.transform else { return r };
        let r = LayoutBox::mapped_bounds(*m, r);
        if self.scroller.is_some_and(|s| !s.reachable(r)) { Rect::default() } else { r }
    }
}

/// [`content_bounds`] of a descendant of a scroll container, leaving out
/// out-of-flow boxes whose containing block is outside the container.
///
/// `margin`: which area of the box counts (the margin areas of flex and grid
/// items do, as written; the children of a scroll container add theirs
/// without ever shrinking their border box; those of deeper boxes collapse
/// or stay inside their parent, unless `nested`).
fn content_bounds_scoped(
    b: &LayoutBox, abs_in: bool, fixed_in: bool, nested: bool, margin: MarginArea, space: OverflowProjection<'_>,
) -> Rect {
    // A transformed box contributes its transformed border box (its auto
    // margins, turned, must not extend the overflow).
    let transformed = b.style.has_transform();
    let empty_border = empty_scroll_border(b, matches!(margin, MarginArea::Shifted));
    let mut r = if empty_border { Rect::default() } else { margin.of(b, transformed) };
    // The bottom margin collapsed through the box (its last child's) ends the scrolling area too.
    if !empty_border && !transformed && matches!(margin, MarginArea::Exact | MarginArea::Union) && b.collapsed_bottom_margin > 0.0 && b.rect.bottom() + b.collapsed_bottom_margin > r.bottom() {
        r.h = b.rect.bottom() + b.collapsed_bottom_margin - r.y;
    }
    if b.flow == Flow::Absolute && b.fixed || b.wm_transform.is_some() {
        return space.map(r);
    }
    let matrix = if transformed {
        b.transform_matrix().map(|m| space.transform.map_or(m, |outer| rabbithole_style::multiply_matrix(*outer, m)))
    } else {
        None
    };
    let projected = OverflowProjection { transform: matrix.as_ref().or(space.transform), ..space };
    let (clip_x, clip_y) = b.overflow_clip_axes();
    if clip_x && clip_y {
        // The clip stops descendants, not the box's own transform.
        return projected.map(r);
    }
    let clamp = b.style.line_clamp.is_some() && b.children.iter().any(|c| c.clamped);
    // A clip has to be applied in its own local space.
    let local_clip = clip_x || clip_y || clamp;
    let contents = if local_clip { OverflowProjection::default() } else { projected };
    r = contents.map(r);
    for line in &b.lines {
        // Empty fragments (an empty inline, `content: ""`) add no overflow.
        for rect in line.overflow_rects().filter(|r| r.w > 0.) {
            r = r.union(&contents.map(rect));
        }
    }
    let abs_in = abs_in || contains_absolutes(&b.style);
    let fixed_in = fixed_in || b.style.establishes_fixed_containing_block();
    for c in b.children.iter().filter(|c| !c.clamped && contained_out_of_flow(c, abs_in, fixed_in)) {
        // (A box that starts a new block formatting context keeps its descendants' margins inside.)
        let area = if nested {
            MarginArea::Exact
        } else {
            let flow = if matches!(margin, MarginArea::Shifted) {
                MarginArea::Shifted
            } else if b.bfc_root {
                MarginArea::None
            } else {
                MarginArea::Union
            };
            MarginArea::of_items(&b.style, flow)
        };
        let cr = content_bounds_scoped(c, abs_in, fixed_in, nested, area, contents);
        // A transformed empty box (nothing to draw) adds no overflow.
        if cr.w <= 0.0 && cr.h <= 0.0 || c.style.has_transform() && (cr.w <= 0.0 || cr.h <= 0.0) {
            continue;
        }
        r = r.union(&cr);
    }
    if !local_clip {
        return r;
    }
    let outer = margin.of(b, transformed);
    // A clamped line-clamp container cuts its content's overflow at its
    // bottom edge (what is left after the clamp point is hidden).
    if clamp && r.bottom() > outer.bottom() {
        r.h = (outer.bottom() - r.y).max(0.0);
    }
    if clip_x {
        r.x = outer.x;
        r.w = outer.w;
    }
    if clip_y {
        r.y = outer.y;
        r.h = outer.h;
    }
    projected.map(r)
}

/// Keep the block-end margin of the last in-flow child reachable in
/// a block scroller. The scroller establishes a formatting context, so
/// this margin does not collapse through it.
fn last_child_margin_end(b: &LayoutBox) -> Option<f32> {
    use rabbithole_style::{Display, WritingMode};
    if !crate::flex::is_scroll_container(&b.style) || b.style.writing_mode != WritingMode::HorizontalTb || !matches!(b.style.display, Display::Block | Display::FlowRoot | Display::ListItem) {
        return None;
    }
    let c = b.children.iter().rev().find(|c| c.flow.is_in_flow() && !c.clamped)?;
    let margin = scroll_margin_bottom(c, true);
    if margin <= 0.0 || matches!(c.style.display, Display::Inline | Display::InlineBlock) || c.rect.w <= 0.0 && c.rect.h <= 0.0 {
        return None;
    }
    // A relative offset moves the border, not the space left in flow.
    Some(c.rect.bottom() - c.rel_applied.1 + margin)
}

/// A zero-area border adds no shifted overflow of its own. An
/// anonymous continuation left after a block-in-inline split can also
/// be empty, with no line at its otherwise hypothetical position.
fn empty_scroll_border(b: &LayoutBox, shifted: bool) -> bool {
    b.rect.is_empty() && (shifted || b.rel_applied != (0., 0.) || b.kind == BoxKind::AnonymousBlock && b.lines.is_empty())
}

/// Both the CSSOM walk and the cached scroll extent measure distances
/// into the same reachable quadrant of the unscrolled padding box.
struct ScrollBounds {
    x: f32,
    y: f32,
    right: bool,
    bottom: bool,
    scroll_container: bool,
    size: (f32, f32),
}

impl ScrollBounds {
    fn new(b: &LayoutBox, p: Rect) -> Self {
        let (right, bottom) = scroll_origin_far_sides(&b.style);
        // The children have already moved by the negative scroll offset.
        let x = (if right { p.right() } else { p.x }) - b.scroll_offset.0;
        let y = (if bottom { p.bottom() } else { p.y }) - b.scroll_offset.1;
        Self { x, y, right, bottom, scroll_container: b.scroll_container, size: (p.w, p.h) }
    }

    fn extent(&self, r: Rect) -> (f32, f32) {
        let w = if self.right { self.x - r.x } else { r.right() - self.x };
        let h = if self.bottom { self.y - r.y } else { r.bottom() - self.y };
        (w, h)
    }

    // A transformed box wholly before either start edge cannot
    // become visible by scrolling, even along the other axis.
    fn reachable(&self, r: Rect) -> bool {
        let (w, h) = self.extent(r);
        w > 0. && h > 0.
    }

    fn add(&mut self, r: Rect, extra: (f32, f32)) {
        if r.w <= 0. && r.h <= 0. {
            return;
        }
        let (w, h) = self.extent(r);
        // A box wholly before a start edge is unreachable, and adds nothing
        // along the other axis either (CSS Overflow 3 §2.2): off-screen
        // labels at `top: -1000px` or `left: -9999px`.
        if self.scroll_container && (w < 0. || h < 0. || w == 0. && r.w > 0. || h == 0. && r.h > 0.) {
            return;
        }
        self.size.0 = self.size.0.max(w + extra.0);
        self.size.1 = self.size.1.max(h + extra.1);
    }

    fn finish(mut self, b: &LayoutBox) -> (f32, f32) {
        if let Some(end) = last_child_margin_end(b) {
            self.size.1 = self.size.1.max(end - self.y);
        }
        self.size
    }
}

/// The scrolling area of box `b` (CSSOM View "scrolling area"): its padding
/// box united with the border boxes and line fragments of its content (the
/// content of nested clipping boxes is clipped by them; fixed boxes do not
/// count, nor do out-of-flow boxes whose containing block is outside
/// `b`), cut at the edges the scroll origin is at (block start and
/// inline start, mirrored for `*-reverse` flex containers). Returns the
/// (width, height) — `scrollWidth` / `scrollHeight`.
pub fn scrolling_area(b: &LayoutBox) -> (f32, f32) {
    fn walk(bx: &LayoutBox, u: &mut ScrollBounds, columns: bool, abs_in: bool, fixed_in: bool, shifted: bool) {
        let abs_in = abs_in || contains_absolutes(&bx.style);
        let fixed_in = fixed_in || bx.style.establishes_fixed_containing_block();
        for line in &bx.lines {
            for rect in line.overflow_rects() {
                u.add(rect, (0., 0.));
            }
        }
        for c in &bx.children {
            // Fixed boxes, and boxes hidden after a line-clamp point, add no
            // scrollable overflow; a clamped container cuts its content.
            if c.fixed || c.clamped || !contained_out_of_flow(c, abs_in, fixed_in) {
                continue;
            }
            // A transformed box counts with its transformed bounds.
            if c.style.has_transform() {
                let r = content_bounds_scoped(c, true, true, true, MarginArea::Exact, OverflowProjection::into_scroller(u));
                u.add(r, (0., 0.));
                continue;
            }
            // Inside a box (not the multi-column container itself), a
            // descendant broken across columns counts unbroken.
            if let Some(r) = c.unfragmented_rect().filter(|_| !columns) {
                u.add(r, (0., 0.));
                continue;
            }
            if !empty_scroll_border(c, shifted) {
                u.add(c.rect, (0., 0.));
            }
            let clamp_cut = c.style.line_clamp.is_some() && c.children.iter().any(|x| x.clamped);
            if !c.clips_painted_contents() && !clamp_cut {
                walk(c, u, columns || c.style.multicol, abs_in, fixed_in, shifted || c.rel_applied != (0., 0.));
            }
        }
    }
    let mut bounds = ScrollBounds::new(b, b.padding_rect());
    walk(b, &mut bounds, b.style.multicol, false, false, false);
    bounds.finish(b)
}

/// The origin sides in the coordinates of the laid-out box. A turned
/// subtree is already in logical space: x is inline, y is block, and
/// its wrapper maps both axes to the physical writing mode.
pub(crate) fn scroll_origin_far_sides(s: &rabbithole_style::ComputedStyle) -> (bool, bool) {
    use rabbithole_style::{Direction, Display, FlexDirection, FlexWrap, WritingMode};
    let vertical = s.writing_mode.is_vertical() && !s.layout_transposed;
    let rtl = s.direction == Direction::Rtl;
    let (mut right, mut bottom) = if vertical {
        (s.writing_mode == WritingMode::VerticalRl, rtl ^ (s.writing_mode == WritingMode::SidewaysLr))
    } else {
        (rtl, false)
    };
    if matches!(s.display, Display::Flex | Display::InlineFlex) {
        let main_vertical = matches!(s.flex_direction, FlexDirection::Row | FlexDirection::RowReverse) == vertical;
        let main_reverse = matches!(s.flex_direction, FlexDirection::RowReverse | FlexDirection::ColumnReverse);
        let cross_reverse = s.flex_wrap == FlexWrap::WrapReverse;
        right ^= if main_vertical { cross_reverse } else { main_reverse };
        bottom ^= if main_vertical { main_reverse } else { cross_reverse };
    }
    (right, bottom)
}

/// Grow the recorded scroll size of a scroll container to its CSSOM
/// scrolling area when `offset` reaches past it (computed only then).
pub(crate) fn extend_to_scrolling_area(b: &mut LayoutBox, offset: (f32, f32)) {
    let pr = b.padding_rect();
    if offset.0.abs() <= b.scroll_width - pr.w && offset.1.abs() <= b.scroll_height - pr.h {
        return;
    }
    let area = scrolling_area(b);
    b.scroll_width = b.scroll_width.max(area.0);
    b.scroll_height = b.scroll_height.max(area.1);
}

/// The scrollable overflow size of a clipping box (its padding box united
/// with its contents' bounds and end padding), measured with its contents
/// at their unscrolled position.
fn scroll_extent(b: &LayoutBox) -> (f32, f32) {
    scroll_extent_with(b, true, b.scroll_container)
}

/// The scrollable containing block of a scroll container's abspos descendants
/// with a valid default anchor (CSS Position 4): the padding box united with
/// the in-flow content's scrollable overflow, which can extend to the left or
/// above for reversed flows and right-to-left. `None` when `b` does not scroll.
pub(crate) fn scrollable_containing_block(b: &LayoutBox) -> Option<Rect> {
    // (Vertical writing modes lay their contents out in a transposed space;
    // they keep the padding box for now.)
    if !crate::flex::is_scroll_container(&b.style) || b.wm_transform.is_some() || b.style.writing_mode.is_vertical() {
        return None;
    }
    let pr = b.padding_rect();
    let (w, h) = scroll_extent_with(b, false, true);
    let (right, bottom) = scroll_origin_far_sides(&b.style);
    let (w, h) = (w.max(pr.w), h.max(pr.h));
    Some(Rect::new(if right { pr.right() - w } else { pr.x }, if bottom { pr.bottom() - h } else { pr.y }, w, h))
}

fn scroll_extent_with(b: &LayoutBox, include_abs: bool, scroll_container: bool) -> (f32, f32) {
    let style = &b.style;
    let pr = b.padding_rect();
    let mut bounds = ScrollBounds::new(b, pr);
    bounds.scroll_container = scroll_container;
    // Boxes hidden after a line-clamp point add no scrollable overflow,
    // nor do out-of-flow boxes whose containing block is an ancestor
    // (CSS Overflow 3 §2.2: they are not scrolled by this box; they
    // are also positioned only after it is laid out, so their
    // geometry here would be whatever an earlier layout left).
    let abs_in = include_abs && contains_absolutes(style);
    let fixed_in = include_abs && style.establishes_fixed_containing_block();
    // The alignment subject must be able to reach the end padding
    // (CSS Overflow 3 §2.2). Overflow beyond it, e.g. a positioned
    // descendant, does not get another copy of that padding.
    let pad_x = if bounds.right { b.content_rect.x - pr.x } else { pr.right() - b.content_rect.right() };
    let pad_y = if bounds.bottom { b.content_rect.y - pr.y } else { pr.bottom() - b.content_rect.bottom() };
    let padding = (pad_x.max(0.), pad_y.max(0.));
    let padded = scroll_container && padding != (0., 0.);
    // Overflow:clip may install a paint clip, but does not make the
    // alignment space after the children a scrollable margin.
    let margin = if scroll_container { MarginArea::of_items(style, MarginArea::Union) } else { MarginArea::None };
    for c in b.children.iter().filter(|c| !c.clamped && contained_out_of_flow(c, abs_in, fixed_in)) {
        // Relative offsets move the border box. The alignment margins
        // belong to the unshifted position below.
        let shifted = c.rel_applied != (0., 0.);
        let area = if shifted { MarginArea::Shifted } else { margin };
        let r = content_bounds_scoped(c, abs_in, fixed_in, false, area, OverflowProjection::into_scroller(&bounds));
        // An empty box adds no overflow (as in `content_bounds`), nor do
        // the auto margins of one (moved by a relative offset).
        let empty = c.rect.w <= 0.0 && c.rect.h <= 0.0 && c.children.is_empty() && c.lines.is_empty();
        if empty {
            continue;
        }
        if !(r.w <= 0.0 && r.h <= 0.0 || c.style.has_transform() && r.is_empty()) {
            bounds.add(r, (0., 0.));
        }
        // If both the content and the item are empty there is no
        // alignment rectangle to extend. Its one-dimensional extent
        // still contributes to the normal overflow above.
        let aligns = b.content_rect.w > 0. || b.content_rect.h > 0. || !c.rect.is_empty();
        // The shifted border above can extend the overflow but must
        // not discard the unshifted margin box, even at zero padding.
        let align_item = padded || (scroll_container && shifted);
        if align_item && aligns && c.flow.is_in_flow() && !(c.kind == BoxKind::AnonymousBlock && empty_scroll_border(c, false)) && !matches!(c.kind, BoxKind::Text | BoxKind::LineBreak | BoxKind::Inline) {
            // Use the unshifted margin box, not the transformed ink or
            // the visible overflow of its descendants.
            let mut item = c.margin_rect().translate(-c.rel_applied.0, -c.rel_applied.1);
            if b.formatting == Formatting::Block && c.kind == BoxKind::Block {
                item.h += c.collapsed_bottom_margin - c.margin.bottom;
                // An over-constrained width can replace the inline-end
                // margin by a negative remainder for positioning. The
                // alignment subject still includes the specified margin.
                let extra = if bounds.right {
                    c.style.margin.left.resolve_or_zero(b.content_rect.w) - c.margin.left
                } else {
                    c.style.margin.right.resolve_or_zero(b.content_rect.w) - c.margin.right
                };
                if extra > 0. {
                    item.w += extra;
                    if bounds.right {
                        item.x -= extra;
                    }
                }
            }
            bounds.add(item, padding);
        }
    }
    for line in &b.lines {
        for rect in line.overflow_rects() {
            bounds.add(rect, (0., 0.));
        }
        if padded {
            bounds.add(line.rect, padding);
            // Content wider than its line keeps the inline-end padding
            // reachable after it, as after a block child (CSS Overflow 3
            // §2.2).
            let right = bounds.right;
            for rect in line.overflow_rects().filter(|r| r.w > 0.) {
                if if right { rect.x < line.rect.x - 0.01 } else { rect.right() > line.rect.right() + 0.01 } {
                    bounds.add(rect, (padding.0, 0.));
                }
            }
        }
    }
    if let Some(extra) = b.inline_overflow.as_deref().filter(|v| scroll_container && v.end > 0.0) {
        bounds.size.0 = bounds.size.0.max(pr.w + extra.end);
    }
    bounds.finish(b)
}

/// Move a scroll container's contents by its scroll offset change. Out-of-
/// flow boxes whose containing block is outside the container are not
/// scrolled by it, not even at their static position (the hypothetical
/// box ignores the scroll offset: WPT css-position
/// hypothetical-box-scroll-parent), as when their containing block
/// positions them after the container's layout.
pub(crate) fn scroll_contents(b: &mut LayoutBox, dx: f32, dy: f32) {
    crate::table::translate_contents(b, dx, dy);
    fn unscroll(b: &mut LayoutBox, dx: f32, dy: f32) {
        for c in &mut b.children {
            if c.is_top_layer_root() {
                continue;
            }
            if c.flow == Flow::Absolute {
                // (Fixed-position boxes kept their inset-given position.)
                if c.style.position != Position::Fixed {
                    c.translate(-dx, -dy);
                }
            } else if !contains_absolutes(&c.style) {
                unscroll(c, dx, dy);
            }
        }
    }
    if !contains_absolutes(&b.style) {
        unscroll(b, dx, dy);
    }
}

/// Column breaks use the in-flow geometry, before relative positioning.
/// A cache hit can bring back a whole grid with the offsets of its items
/// still applied. Keep the layout, but let `apply_relative` visit these
/// paths again after fragmentation, even if measured and placed twice.
fn restore_column_flow(b: &mut LayoutBox, pass: u32) {
    if let Some(c) = &mut b.layout_cache {
        if c.column_offsets != ColumnOffsets::Applied {
            return;
        }
        c.column_offsets = ColumnOffsets::Undone;
        c.pass = pass;
    }
    b.reused_layout = false;
    b.extent.set(None);
    b.contents_fp.set(None);
    for child in &mut b.children {
        let (dx, dy) = std::mem::take(&mut child.rel_applied);
        child.translate(-dx, -dy);
        restore_column_flow(child, pass);
    }
}

fn forget_extents(b: &LayoutBox) {
    b.extent.set(None);
    b.children.iter().for_each(forget_extents);
}

/// Max right / bottom extents of the tree (border boxes and lines, where
/// their transforms put them). With `keep`, each box remembers its own, and
/// below a box whose contents were not laid out again those are used:
/// nothing there changed (absolutely positioned boxes, which their containing
/// block lays out from above, are left out by `no_abs_below`).
fn bounds(b: &LayoutBox, keep: bool) -> (f32, f32) {
    if b.is_top_layer_root() || b.fixed && b.flow == Flow::Absolute {
        return (0.0, 0.0);
    }
    if b.style.has_transform() {
        // Where the transform puts it, as in a scroll container (it contains
        // its out-of-flow descendants). What is wholly before the origin
        // cannot be scrolled to.
        let origin = ScrollBounds { x: 0.0, y: 0.0, right: false, bottom: false, scroll_container: true, size: (0.0, 0.0) };
        let r = content_bounds_scoped(b, true, true, false, MarginArea::None, OverflowProjection::into_scroller(&origin));
        return if r.is_empty() || r.right() <= 0.0 || r.bottom() <= 0.0 { (0.0, 0.0) } else { (r.right(), r.bottom()) };
    }
    let mut r = b.rect.right();
    let mut btm = b.rect.bottom();
    let (clip_x, clip_y) = b.overflow_clip_axes();
    if b.wm_transform.is_some() || clip_x && clip_y && (b.no_abs_below || b.style.establishes_abs_containing_block()) {
        return (r, btm);
    }
    if clip_x && clip_y {
        let (er, eb) = escaping_bounds(b);
        return (r.max(er), btm.max(eb));
    }
    for line in &b.lines {
        for f in &line.fragments {
            if !clip_x { r = r.max(f.rect.right()); }
            if !clip_y { btm = btm.max(f.rect.bottom()); }
        }
    }
    let same_below = keep && b.reused_layout && b.no_abs_below;
    for c in &b.children {
        let kept = if same_below { c.extent.get() } else { None };
        let (cr, cb) = kept.unwrap_or_else(|| bounds(c, keep));
        if keep {
            c.extent.set(Some((cr, cb)));
        }
        if !clip_x { r = r.max(cr); }
        if !clip_y { btm = btm.max(cb); }
    }
    // Absolutely positioned descendants whose containing block is above a
    // clipping box are neither clipped nor scrolled by it.
    if (clip_x || clip_y) && !b.no_abs_below && !b.style.establishes_abs_containing_block() {
        let (er, eb) = escaping_bounds(b);
        r = r.max(er);
        btm = btm.max(eb);
    }
    (r, btm)
}

/// The `[left, top, right, bottom]` of everything in `b` that the document
/// can scroll to, in the coordinates `b` lives in: unlike [`bounds`], on all
/// four sides and through vertical writing mode wrappers.
fn document_extent(b: &LayoutBox) -> Option<[f32; 4]> {
    fn add(to: &mut Option<[f32; 4]>, e: [f32; 4]) {
        *to = Some(to.map_or(e, |t| [t[0].min(e[0]), t[1].min(e[1]), t[2].max(e[2]), t[3].max(e[3])]));
    }
    fn of_rect(r: Rect) -> Option<[f32; 4]> {
        (r.w > 0.0 || r.h > 0.0).then(|| [r.x, r.y, r.right(), r.bottom()])
    }
    if b.is_top_layer_root() || b.fixed && b.flow == Flow::Absolute {
        return None;
    }
    let mut out = of_rect(b.rect);
    let (clip_x, clip_y) = b.overflow_clip_axes();
    // Absolutely positioned descendants whose containing block is above a
    // clipping box are neither clipped nor scrolled by it.
    if (clip_x || clip_y) && !b.no_abs_below && !b.style.establishes_abs_containing_block() {
        if let Some(e) = escaping_extent(b) {
            add(&mut out, e);
        }
    }
    if clip_x && clip_y {
        return out;
    }
    let mut inner = None;
    for r in b.lines.iter().flat_map(|l| &l.fragments).filter_map(|f| of_rect(f.rect)) {
        add(&mut inner, r);
    }
    for e in b.children.iter().filter_map(document_extent) {
        add(&mut inner, e);
    }
    if let Some(e) = inner {
        let mut e = out_of_wrapper(b, e);
        if clip_x { (e[0], e[2]) = (e[0].max(b.rect.x), e[2].min(b.rect.right())); }
        if clip_y { (e[1], e[3]) = (e[1].max(b.rect.y), e[3].min(b.rect.bottom())); }
        add(&mut out, e);
    }
    out
}

/// Extent `e` of the contents of `b` in the coordinates `b` lives in (a
/// writing mode wrapper's children are in its transposed space).
fn out_of_wrapper(b: &LayoutBox, e: [f32; 4]) -> [f32; 4] {
    let Some(m) = b.wm_transform else { return e };
    let r = rabbithole_gfx::path::transform_rect_bounds(&m, Rect::new(e[0], e[1], e[2] - e[0], e[3] - e[1]));
    [r.x, r.y, r.right(), r.bottom()]
}

/// The [`document_extent`] of the absolutely positioned boxes under `b` that
/// its boxes do not contain, in the coordinates `b` lives in.
fn escaping_extent(b: &LayoutBox) -> Option<[f32; 4]> {
    b.children
        .iter()
        .filter_map(|c| {
            if c.flow == Flow::Absolute {
                (c.style.position != Position::Fixed).then(|| document_extent(c)).flatten()
            } else if c.no_abs_below || c.style.establishes_abs_containing_block() {
                None
            } else {
                escaping_extent(c)
            }
        })
        .reduce(|a, e| [a[0].min(e[0]), a[1].min(e[1]), a[2].max(e[2]), a[3].max(e[3])])
        .map(|e| out_of_wrapper(b, e))
}

/// The [`bounds`] of the absolutely positioned boxes under `b` that its
/// boxes do not contain.
fn escaping_bounds(b: &LayoutBox) -> (f32, f32) {
    let mut out = (0.0f32, 0.0f32);
    for c in &b.children {
        let (r, btm) = if c.flow == Flow::Absolute {
            if c.style.position == Position::Fixed { continue; }
            bounds(c, false)
        } else if c.no_abs_below || c.style.establishes_abs_containing_block() {
            continue;
        } else {
            escaping_bounds(c)
        };
        out = (out.0.max(r), out.1.max(btm));
    }
    out
}

/// The sizing keyword at the root of a `calc-size()` basis (through
/// nested `calc-size()`s).
pub(crate) fn innermost_keyword(basis: &rabbithole_style::CalcSizeBasis) -> Option<&'static str> {
    match basis {
        rabbithole_style::CalcSizeBasis::Keyword(k) => Some(k),
        rabbithole_style::CalcSizeBasis::Nested(n) => match &**n {
            rabbithole_style::MathNode::CalcSize(c) => innermost_keyword(&c.0),
            _ => None,
        },
        _ => None,
    }
}
