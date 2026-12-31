//! Box tree types, the layout entry point, hit testing and debug dumps.

use std::sync::Arc;
use crate::LayoutContext;
use rabbithole_css::PseudoElement;
use rabbithole_dom::NodeId;
use rabbithole_gfx::{Color, FontId, Image, Matrix, Rect};
use rabbithole_style::{
    transform_matrix, ComputedStyle, Edges, PointerEvents, Position, Shadow,
};
use rabbithole_gfx::fxhash::FxHashMap;
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxKind {
    Block,
    AnonymousBlock,
    Inline,
    InlineBlock,
    Text,
    Image,
    LineBreak,
    Table,
    TableRow,
    TableCell,
}

/// How a box participates in the flow of its parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    InFlow,
    FloatLeft,
    FloatRight,
    /// `position: absolute` / `fixed`: laid out against its containing block.
    Absolute,
}

impl Flow {
    pub fn is_float(&self) -> bool {
        matches!(self, Flow::FloatLeft | Flow::FloatRight)
    }
    pub fn is_in_flow(&self) -> bool {
        matches!(self, Flow::InFlow)
    }
}

/// How a container lays out its children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Formatting {
    /// Children are block-level boxes stacked vertically.
    Block,
    /// Children are inline content described by `items`, producing `lines`.
    Inline,
    /// Flex container (`flex.rs`).
    Flex,
    /// Grid container (`grid.rs`).
    Grid,
    /// `display: table` — children are rows / row groups / columns.
    Table,
    /// Table wrapper box (CSS 2.1 §17.4): the table plus its captions.
    TableWrapper,
    /// A table row; children are cells.
    TableRow,
    /// Leaf (text, image, line break).
    None,
}

/// A flattened piece of inline content. Inline *elements* are represented by
/// `Open`/`Close` markers; atomic boxes (inline-blocks, images, floats,
/// absolutes) live in the container's `children` and are referenced by index.
#[derive(Debug, Clone)]
pub enum InlineItem {
    Text {
        text: Rc<str>,
        style: Rc<ComputedStyle>,
        /// The text node.
        node: Option<NodeId>,
        /// Nearest inline element ancestor (or the container) for hit testing.
        elem: Option<NodeId>,
    },
    Open {
        node: Option<NodeId>,
        style: Rc<ComputedStyle>,
    },
    Close,
    Atomic(usize),
    Float(usize),
    Absolute(usize),
    Break,
    /// A line break with `clear` (`<br clear>`): the next line goes below
    /// the floats on that side.
    ClearBreak(rabbithole_style::Clear),
}

/// Emphasis marks over (or under) each typographic character of a text
/// fragment (CSS Text Decoration 3 §3).
#[derive(Debug, Clone, PartialEq)]
pub struct Emphasis {
    pub mark: Rc<str>,
    pub color: Color,
    /// On the logical top side (else the bottom).
    pub over: bool,
}

/// A text outline with the width zoomed and the color resolved on the run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlyphStroke {
    pub width: f32,
    pub color: Color,
    pub first: bool,
}

impl GlyphStroke {
    pub fn for_style(style: &ComputedStyle) -> Option<Self> {
        let stroke = style.text_stroke();
        let width = stroke.width * style.effective_zoom;
        (width > 0.0 && width.is_finite()).then(|| Self {
            width,
            color: stroke.color.unwrap_or(style.color),
            first: style.stroke_first(),
        })
    }

    /// The stroker defaults to a miter limit of four half-widths.
    pub fn outset(self) -> f32 { self.width * 2.0 }
}

/// The painting data for an applied decoration. At this point the font
/// family list and the inset lengths have already been used by layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FragmentDecoration {
    pub lines: rabbithole_style::TextDecoration,
    pub color: Color,
    pub style: rabbithole_style::TextDecorationStyle,
    pub thickness: Option<f32>,
    pub from_font: bool,
    pub underline_offset: Option<f32>,
    pub underline_position: rabbithole_style::UnderlinePosition,
    /// The decorating box's baseline relative to the fragment's and the
    /// ascent and descent of its font.
    pub metrics: (f32, f32, f32),
    /// The line's horizontal extent relative to the fragment's left edge
    /// when the decorating box's insets shorten or extend it.
    pub extent: Option<(f32, f32)>,
}

/// The text decorations drawn over a text fragment.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DecorationInfo {
    /// The decorations in effect (outermost decorating box first).
    pub list: Box<[FragmentDecoration]>,
    /// `font-variation-settings` of the text (variable fonts vary their
    /// decoration metrics).
    pub variations: Box<[([u8; 4], f32)]>,
    /// `text-decoration-skip-ink` of the text: 0 auto, 1 none, 2 all.
    pub skip_ink: u8,
    /// Widths of the spaces starting and ending the line in this fragment
    /// (`text-decoration-skip-spaces`): not decorated.
    pub skip_spaces: (f32, f32),
}

/// Word-separator characters (CSS Text 3 §4.1.1): expanded by
/// `inter-word` justification (NBSP is a space in laid-out text).
pub fn is_word_separator(c: char) -> bool {
    matches!(c, ' ' | '\u{a0}' | '\u{1361}' | '\u{10100}' | '\u{10101}' | '\u{1039f}' | '\u{1091f}')
}

/// The extra justification space (`word_spacing` per separator) before
/// byte `idx` of `text`.
pub fn word_spacing_before(text: &str, idx: usize, word_spacing: f32) -> f32 {
    if word_spacing == 0.0 {
        return 0.0;
    }
    word_spacing * text[..idx.min(text.len())].chars().filter(|c| is_word_separator(*c)).count() as f32
}

/// A painted piece of a line.
#[derive(Debug, Clone)]
pub enum FragmentKind {
    Text {
        text: Rc<str>,
        font: FontId,
        size: f32,
        color: Color,
        letter_spacing: f32,
        /// Extra space after each word separator (justification).
        word_spacing: f32,
        /// Hide text but keep its space (`visibility: hidden`).
        hidden: bool,
        /// Keep decoration metrics and their fixed-size lists out of
        /// undecorated text and every other kind of line fragment.
        decoration_info: Option<Box<DecorationInfo>>,
        /// `text-shadow` list.
        shadows: Box<[Shadow]>,
        // Unlike the on-screen list, every line fragment pays for
        // this variant. Allocate stroke details only for outlined text.
        stroke: Option<Box<GlyphStroke>>,
        /// `font-variant: small-caps` (synthesized).
        small_caps: bool,
        /// Synthetic oblique (italic requested, upright face chosen).
        oblique: bool,
        /// `text-emphasis` marks.
        emphasis: Option<Emphasis>,
        /// The DOM text node the fragment shows, for selections
        /// ([`NO_SRC`]: generated text). A `u32` keeps fragments small.
        src: u32,
    },
    /// Background / border segment of an inline element.
    InlineBox {
        style: Rc<ComputedStyle>,
        /// Whether this fragment carries the element's left / right edge.
        left_edge: bool,
        right_edge: bool,
    },
    /// Index into the container's `children`.
    Box(usize),
}

/// `FragmentKind::Text::src` of text that shows no DOM text node.
pub const NO_SRC: u32 = u32::MAX;

/// The text node of a text fragment's `src`.
pub fn text_src(src: u32) -> Option<NodeId> {
    (src != NO_SRC).then_some(src as NodeId)
}

#[derive(Debug, Clone)]
pub struct Fragment {
    /// For text: the glyph box (ascent+descent tall). For inline boxes: the
    /// border box. For atomic boxes: the margin box.
    pub rect: Rect,
    /// Absolute y of the fragment's baseline.
    pub baseline: f32,
    /// Element this fragment belongs to (for hit testing).
    pub node: Option<NodeId>,
    /// `pointer-events: none` on the fragment's style (not hit-testable).
    pub inert: bool,
    pub kind: FragmentKind,
}

#[derive(Debug, Clone)]
pub struct LineBox {
    pub rect: Rect,
    pub baseline: f32,
    /// Trailing advance excluded from line alignment and
    /// scrollable overflow (CSS Text 3 §8.2).
    pub hanging: f32,
    pub fragments: Vec<Fragment>,
}

impl LineBox {
    /// Preserve the original fragments and advances for painting,
    /// selection and hit testing.
    pub(crate) fn overflow_rects(&self) -> impl Iterator<Item = Rect> + '_ {
        self.fragments.iter().enumerate().map(move |(i, f)| {
            let mut r = f.rect;
            if self.hanging > 0. && i + 1 == self.fragments.len() && matches!(f.kind, FragmentKind::Text { .. }) {
                r.w = (r.w - self.hanging).max(0.);
            }
            r
        })
    }
}

/// A list-item marker.
#[derive(Debug, Clone)]
pub struct Marker {
    pub text: Rc<str>,
    pub font: FontId,
    pub size: f32,
    pub color: Color,
    /// Left edge of the marker text.
    pub x: f32,
    /// Absolute baseline y.
    pub baseline: f32,
    pub width: f32,
    /// Height of an image marker, drawn with its bottom on the baseline.
    pub height: f32,
}

/// The axis permutation and signs of the writing-mode wrappers between
/// an element's layout space and physical document space. Author transforms
/// do not change the direction of CSSOM scroll coordinates.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ScrollAxes {
    turned: bool,
    flip_x: bool,
    flip_y: bool,
}

impl ScrollAxes {
    fn new(coordinates: Option<Matrix>) -> Self {
        let Some(m) = coordinates else { return Self::default() };
        Self { turned: m[1].abs() > m[0].abs(), flip_x: m[0] + m[2] < 0.0, flip_y: m[1] + m[3] < 0.0 }
    }

    /// Swap sizes or axis selectors without applying a direction.
    pub fn pair<T>(self, (x, y): (T, T)) -> (T, T) {
        if self.turned { (y, x) } else { (x, y) }
    }

    fn orient(self, (x, y): (f32, f32)) -> (f32, f32) {
        (if self.flip_x { -x } else { x }, if self.flip_y { -y } else { y })
    }

    pub fn to_physical(self, vector: (f32, f32)) -> (f32, f32) {
        self.orient(self.pair(vector))
    }

    pub fn to_layout(self, vector: (f32, f32)) -> (f32, f32) {
        self.pair(self.orient(vector))
    }
}

/// CSSOM View: a scroll range runs from zero to a signed end offset.
pub fn clamp_scroll(value: f32, end: f32) -> f32 {
    value.clamp(end.min(0.0), end.max(0.0))
}

/// A user-scrollable box found by [`LayoutTree::scroll_container_at`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollInfo {
    pub node: NodeId,
    /// Padding box in document coordinates.
    pub viewport: Rect,
    /// Scrollable content size (≥ the padding box).
    pub content_width: f32,
    pub content_height: f32,
    /// Current and terminal offsets in physical document axes.
    pub offset: (f32, f32),
    pub end: (f32, f32),
    /// Map a physical gesture back into the box's own layout space.
    pub axes: ScrollAxes,
    /// Axes open to user input. An axis with hidden overflow can have a
    /// nonzero offset from script, which a gesture must leave alone.
    pub user_axes: (bool, bool),
}

/// `LayoutBox::flex_baselines` before the box is laid out as a flex
/// container.
pub(crate) const FLEX_BASELINE_UNSET: u32 = u32::MAX;
/// `LayoutBox::flex_baselines`: the container has no such baseline (no
/// child is ever at this index).
pub(crate) const FLEX_BASELINE_NONE: u32 = u32::MAX - 1;

/// A half-border outside the cell at `path` (table child, row group
/// child, cell index) on `side` (0 top, 1 right, 2 bottom, 3 left).
#[derive(Debug, Clone)]
pub(crate) struct CollapsedEdge {
    pub path: (usize, Option<usize>, usize),
    pub side: u8,
    pub width: f32,
    /// Extensions along the side at its start and end, to meet adjoining
    /// borders at a break along the outer table edge.
    pub join: (f32, f32),
    /// Far row of a gap, whose edge bounds the spill from the cell.
    pub gap_boundary: Option<(usize, Option<usize>)>,
    pub style: rabbithole_style::BorderStyle,
    pub color: Color,
}

/// A collapsed grid edge in table-content coordinates, independent of
/// the layout widths of the cells that touch it.
#[derive(Debug)]
pub(crate) struct ProjectedTableBorder {
    pub rect: Rect,
    pub clip: Option<Rect>,
    pub horizontal: bool,
    pub width: f32,
    pub style: rabbithole_style::BorderStyle,
    pub color: Color,
}

#[derive(Debug)]
pub(crate) struct TableColumnBackground {
    pub(crate) path: (usize, Option<usize>),
    /// Cell clips relative to the column or group box's origin.
    pub(crate) clips: Vec<Rect>,
}

#[derive(Debug)]
pub(crate) enum TablePaint {
    CollapsedBorders {
        edges: Vec<CollapsedEdge>,
        projected: Option<Vec<ProjectedTableBorder>>,
    },
    ColumnBackgrounds(Vec<TableColumnBackground>),
}

/// The columns a multi-column container filled.
#[derive(Clone, Debug, Default)]
pub struct ColumnRows {
    /// The distance between the starts of two columns.
    pub step: f32,
    /// Each row of columns: its top and how many columns it holds.
    pub rows: Box<[(f32, u32)]>,
}

impl ColumnRows {
    /// Where each column starts, from the start of the first one.
    pub fn offsets(&self) -> impl Iterator<Item = (f32, f32)> + '_ {
        let first = self.rows.first().map_or(0.0, |r| r.0);
        self.rows.iter().flat_map(move |&(top, used)| (0..used).map(move |i| (i as f32 * self.step, top - first)))
    }
}

#[derive(Debug)]
pub struct LayoutBox {
    /// The space of classic scrollbars (an internal setting, off by default).
    pub(crate) gutter: Option<Box<crate::scrollbars::Gutter>>,
    pub kind: BoxKind,
    pub node: Option<NodeId>,
    pub style: Rc<ComputedStyle>,
    /// Border box in document coordinates.
    pub rect: Rect,
    /// Content box in document coordinates.
    pub content_rect: Rect,
    pub children: Vec<LayoutBox>,
    pub flow: Flow,
    pub formatting: Formatting,
    /// Inline content (when `formatting == Inline`).
    pub items: Vec<InlineItem>,
    /// Line boxes (when `formatting == Inline`).
    pub lines: Vec<LineBox>,
    /// Text of a `Text` box (also used for `alt` text of missing images).
    pub text: Option<Rc<str>>,
    /// Decoded image for `Image` boxes.
    pub image: Option<Arc<Image>>,
    /// Intrinsic (attribute) size for replaced boxes without an image.
    pub attr_size: (Option<f32>, Option<f32>),
    /// Replaced box with an intrinsic ratio but no intrinsic size (inline
    /// `<svg>` without width/height attributes).
    pub ratio_only: bool,
    pub marker: Option<Marker>,
    /// Marker text computed at build time (before positioning).
    pub marker_text: Option<Rc<str>>,
    /// The marker text is exact (`::marker { content }` or a string
    /// `list-style-type`): no gap or space is added after it.
    pub marker_raw: bool,
    /// Concrete CSS size of an outside `list-style-image` marker.
    pub marker_image: Option<(f32, f32)>,
    /// Baseline offset from `rect.y` (for inline-block alignment), if known.
    pub baseline: Option<f32>,
    /// The children whose baselines are a flex or grid container's (first,
    /// last) baselines, set by its layout (CSS Flexbox §8.5, CSS Grid 2
    /// §10.7).
    /// ([`FLEX_BASELINE_UNSET`] until then, [`FLEX_BASELINE_NONE`] for
    /// none.)
    pub(crate) flex_baselines: [u32; 2],
    /// A flex item's measuring layout, kept while the box is reused. The
    /// item is laid out again with its used height anyway, so the measure
    /// need not run. (Boxed: few boxes have one.)
    pub(crate) flex_measure: Option<Box<crate::flex::Measured>>,
    /// A table's maximum width comes from the width around it (its columns
    /// ask for 100% and more): set with its intrinsic sizes.
    pub(crate) width_from_outside: bool,
    /// Memo of `flex::depends_on_definite_height` (0 unknown, 1 no,
    /// 2 yes), valid while the box is reused.
    pub(crate) pct_dependent: std::cell::Cell<u8>,
    /// Memo of the element's form-control tag (see
    /// `Layouter::control_kind`; 0 = not looked up yet).
    pub(crate) control: std::cell::Cell<u8>,
    /// Resolved margins (px) after layout.
    pub margin: Edges<f32>,
    /// Effective bottom margin after collapsing with descendants.
    pub collapsed_bottom_margin: f32,
    /// The set of adjoining margins collapsed into the bottom margin, as
    /// (largest positive, most negative) — needed to keep collapsing it with
    /// the following sibling's margins (CSS 2.1 §8.3.1).
    pub(crate) bottom_margins: (f32, f32),
    /// Static position hint for absolutely positioned boxes.
    pub static_pos: (f32, f32),
    /// Self-alignment within a static-position rectangle whose start corner
    /// is `static_pos` (CSS Align 3 §A; children of grid containers).
    pub static_align: Option<StaticAlign>,
    /// A grid container whose items' areas overlap: its items then paint
    /// atomically (as inline blocks) so later items cover earlier ones.
    pub grid_items_overlap: bool,
    pub colspan: u32,
    /// Whether this box establishes a block formatting context.
    pub bfc_root: bool,
    /// Whether the box clips its overflow (paint pushes a clip).
    pub clips: bool,
    /// A table with collapsed rows, or a cell intersecting such a row.
    pub(crate) table_tracks_collapsed: bool,
    /// The table draws this part's ordinary borders on its visible grid.
    pub(crate) projected_table_border: bool,
    /// `overflow: auto | scroll` — user scrollable.
    pub scroll_container: bool,
    /// Scrollable content size (padding-box relative) of clipping boxes.
    pub scroll_width: f32,
    pub scroll_height: f32,
    /// Scroll offset applied to the contents (from the context).
    pub scroll_offset: (f32, f32),
    /// `position: fixed` (painted in the fixed layer).
    pub fixed: bool,
    /// Generated content box (`::before` / `::after`); `node` is the
    /// originating element.
    pub pseudo: Option<PseudoElement>,
    /// After the clamp point of a `line-clamp` container: not painted.
    pub clamped: bool,
    pub(crate) pieces: Option<Box<[crate::inline::Piece]>>,
    /// Only overflowing inline formatting contexts need trailing margin
    /// data or a paint-time text marker.
    pub(crate) inline_overflow: Option<Box<crate::ellipsis::InlineOverflow>>,
    /// The empty inline elements that no line of the box holds: each has a
    /// box without size where it would be, in the coordinates of its lines.
    pub(crate) empty_inlines: Option<Box<[(NodeId, f32, f32)]>>,
    pub(crate) intrinsic_cache: Option<(f32, f32)>,
    /// A flex item's row-axis content sizes measured without its own
    /// width and min/max-width (see `flex_content_sizes`), cached like
    /// `intrinsic_cache`.
    pub(crate) flex_content_cache: Option<(f32, f32)>,
    /// Inputs and results of the box's last content layout, so a box kept
    /// from the previous frame can be translated instead of laid out.
    pub(crate) layout_cache: Option<crate::incremental::LayoutCache>,
    /// Memoized fingerprint of the contents' geometry relative to the
    /// unscrolled content origin (see `incremental::contents_fingerprint`).
    /// Cleared whenever the contents are laid out again or moved relative
    /// to the box.
    pub(crate) contents_fp: crate::incremental::CachedFingerprint,
    /// Memoized `block::quirk_percent_inside` (quirks mode only). The answer
    /// depends only on the subtree's kinds and styles, which a reused box
    /// keeps.
    pub(crate) quirk_percent: std::cell::Cell<Option<bool>>,
    /// Used per-axis subgrid inputs. Computed styles retain the CSS request.
    pub(crate) grid_columns: Option<crate::grid::subgrid::AxisInheritance>,
    pub(crate) grid_rows: Option<crate::grid::subgrid::AxisInheritance>,
    /// Baseline-sharing descendants which participate in the parent grid's
    /// groups along a shared axis (Grid2 §9). Set by the subgrid's layout.
    pub(crate) subgrid_baselines: Option<Box<Vec<crate::grid::subgrid::SharedBaseline>>>,
    /// Per-cell clips or edge borders for the table's border model.
    pub(crate) table_paint: Option<Box<TablePaint>>,
    /// CSSOM data from final layout, in this Grid box's own logical axes.
    pub(crate) used_grid_tracks: [Option<Rc<rabbithole_style::UsedGridTrackList>>; 2],
    /// `position: relative` offset currently applied to the box.
    pub(crate) rel_applied: (f32, f32),
    /// A sticky box in a right-to-left containing block: its left inset is
    /// the end one.
    pub(crate) sticky_end_left: bool,
    /// The width and height of the grid area a grid item is placed in: the
    /// containing block of its relative offsets (CSS Grid §6.1).
    pub(crate) rel_basis: Option<(f32, f32)>,
    /// Whether the box's height was definite when relative offsets were last
    /// applied inside it.
    pub(crate) rel_definite: bool,
    /// The last layout translated the contents from the cache (descendants
    /// are as they were: relative offsets need no update below).
    pub(crate) reused_layout: bool,
    /// No absolutely positioned box is reachable through static descendants
    /// (valid while the subtree is unchanged).
    pub(crate) no_abs_below: bool,
    /// How far right and down it and what is below it reach, kept for the
    /// next layout of the page (see `block::bounds`). Forgotten when the box
    /// moves and when its parent's contents are laid out.
    pub(crate) extent: std::cell::Cell<Option<(f32, f32)>>,
    /// No vertical writing mode was found below it (see `wm::prepare`):
    /// holds as long as the box is not built again.
    pub(crate) all_horizontal: bool,
    /// Building the box's subtree used CSS counters / quotes.
    pub(crate) counter_touch: bool,
    /// The box holds content of others (the letter an ancestor's
    /// `::first-letter` took) or is one of several boxes of its element: it is
    /// built again each time, whatever the counters say.
    pub(crate) never_reuse: bool,
    /// A run-in became this box's first inline box (the box is rebuilt
    /// rather than reused: the run-in depends on its siblings).
    pub(crate) run_in_host: bool,
    /// Computed style of the element this box was built for (the box's own
    /// style may differ); identifies reusable boxes.
    pub(crate) built_from: Option<Rc<ComputedStyle>>,
    /// Counter/quote state before and after building the subtree (only
    /// recorded when the document uses counters), so the box can be reused
    /// when it would see the same state.
    pub(crate) counter_io: Option<Rc<crate::build::CounterIo>>,
    /// Anonymous wrapper of a vertical writing-mode subtree (its only
    /// child, laid out in logical space; see `wm.rs`).
    pub(crate) wm_wrapper: bool,
    /// A wrapper holding a horizontal-in-vertical composition
    /// (`text-combine-upright`): squeezed into 1em.
    pub(crate) wm_tcy: bool,
    /// A wrapper holding the contents of a table cell whose writing mode
    /// is orthogonal to its table's (the cell stays a table part).
    pub(crate) wm_cell: bool,
    /// An inline box in this content has non-baseline vertical
    /// alignment (set with the pieces).
    pub(crate) aligned_inline: bool,
    /// Font fallback draws some of its inline content's text with
    /// `line-height: normal` (set with the pieces): those fonts' metrics
    /// count in its lines.
    pub(crate) fallback_text: bool,
    /// Logical → physical mapping of a wrapper's contents.
    pub(crate) wm_transform: Option<Matrix>,
    pub(crate) motion_transform: std::cell::Cell<Option<Matrix>>,
    /// How a wrapper's contents are turned (see `wm.rs`).
    pub(crate) wm_kind: WmKind,
    /// A wrapper's physical background layers (images and gradients of the
    /// box it wraps, painted unturned).
    pub(crate) wm_background: Option<Rc<ComputedStyle>>,
    /// Ruby layout role: 1 = a base/annotation pair box, 2 = its base.
    pub(crate) ruby: u8,
    /// A fieldset's rendered legend: it sits on the border and gives the
    /// fieldset no baseline (HTML §15.3.12).
    pub(crate) rendered_legend: bool,
    /// A table whose baselines are cell edges, none of its rows having a
    /// baseline-aligned cell: only the table's own container uses them.
    pub(crate) edge_baselines: bool,
    /// A box of a multi-column flow broken across columns: its fragments
    /// (`rect` is then their union; see `multicol.rs`).
    pub(crate) col_pieces: Option<Box<crate::multicol::ColPieces>>,
    /// A multi-column container's column rules (line boxes).
    pub(crate) col_rules: Option<Box<Vec<crate::gap_rules::RulePaint>>>,
    /// Break data for the enclosing column flow (column rows, grid
    /// lanes or breaks propagated from flex lines).
    pub(crate) column_groups: Option<Box<crate::multicol::ColumnGroups>>,
    /// The columns a multi-column container filled and the distance between
    /// their starts (its `::column`s).
    pub columns: ColumnRows,
}

/// Orientation of a writing-mode wrapper's contents relative to the space
/// it sits in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum WmKind {
    /// 90° clockwise (`vertical-rl` in horizontal).
    #[default]
    Cw,
    /// Reflection about the diagonal (`vertical-lr` in horizontal, and
    /// horizontal in `vertical-lr`).
    Reflect,
    /// 90° counter-clockwise (horizontal in `vertical-rl`).
    Ccw,
    /// The block axis reversed, the inline axis kept (`vertical-rl` in
    /// `vertical-lr` and the reverse): no transposition.
    Flip,
}

impl LayoutBox {
    /// The empty inline elements of [`LayoutBox::empty_inlines`] and their boxes.
    pub(crate) fn empty_inline_points(&self) -> impl Iterator<Item = (NodeId, Rect)> + '_ {
        self.empty_inlines.iter().flat_map(|e| e.iter()).map(|&(n, x, y)| (n, Rect::new(x, y, 0.0, 0.0)))
    }

    /// They move as the lines do.
    pub(crate) fn move_empty_inlines(&mut self, mut by: impl FnMut(f32) -> (f32, f32)) {
        for (_, x, y) in self.empty_inlines.iter_mut().flat_map(|e| e.iter_mut()) {
            let (dx, dy) = by(*y);
            *x += dx;
            *y += dy;
        }
    }

    /// The positioned box that owns the element's top-layer geometry.
    pub(crate) fn is_top_layer_root(&self) -> bool {
        self.style.overlay && self.flow == Flow::Absolute && self.pseudo.is_none()
    }

    pub(crate) fn new(kind: BoxKind, node: Option<NodeId>, style: Rc<ComputedStyle>) -> LayoutBox {
        LayoutBox {
            kind,
            node,
            style,
            rect: Rect::default(),
            content_rect: Rect::default(),
            children: Vec::new(),
            flow: Flow::InFlow,
            formatting: Formatting::None,
            items: Vec::new(),
            lines: Vec::new(),
            text: None,
            image: None,
            attr_size: (None, None),
            ratio_only: false,
            marker: None,
            marker_text: None,
            marker_raw: false,
            marker_image: None,
            baseline: None,
            flex_baselines: [FLEX_BASELINE_UNSET; 2],
            flex_measure: None,
            width_from_outside: false,
            pct_dependent: std::cell::Cell::new(0),
            control: std::cell::Cell::new(0),
            margin: Edges::all(0.0),
            collapsed_bottom_margin: 0.0,
            bottom_margins: (0.0, 0.0),
            static_pos: (0.0, 0.0),
            static_align: None,
            grid_items_overlap: false,
            colspan: 1,
            bfc_root: false,
            gutter: None,
            clips: false,
            table_tracks_collapsed: false,
            projected_table_border: false,
            scroll_container: false,
            scroll_width: 0.0,
            scroll_height: 0.0,
            scroll_offset: (0.0, 0.0),
            fixed: false,
            pseudo: None,
            clamped: false,
            pieces: None,
            inline_overflow: None,
            empty_inlines: None,
            intrinsic_cache: None,
            flex_content_cache: None,
            layout_cache: None,
            contents_fp: Default::default(),
            quirk_percent: std::cell::Cell::new(None),
            grid_columns: None,
            grid_rows: None,
            subgrid_baselines: None,
            table_paint: None,
            used_grid_tracks: [None, None],
            rel_applied: (0.0, 0.0),
            sticky_end_left: false,
            rel_basis: None,
            rel_definite: false,
            reused_layout: false,
            no_abs_below: false,
            extent: Default::default(),
            all_horizontal: false,
            counter_touch: false,
            never_reuse: false,
            run_in_host: false,
            built_from: None,
            counter_io: None,
            wm_wrapper: false,
            wm_tcy: false,
            wm_cell: false,
            aligned_inline: false,
            fallback_text: false,
            ruby: 0,
            rendered_legend: false,
            edge_baselines: false,
            wm_transform: None,
            motion_transform: std::cell::Cell::new(None),
            wm_kind: WmKind::Cw,
            wm_background: None,
            col_pieces: None,
            column_groups: None,
            columns: ColumnRows::default(),
            col_rules: None,
        }
    }

    /// The border box of a box broken across columns as if it were not,
    /// at its first fragment (`None` when unbroken).
    pub fn unfragmented_rect(&self) -> Option<Rect> {
        let p = self.col_pieces.as_ref()?;
        let first = p.pieces.first()?.rect;
        Some(Rect::new(first.x, first.y, p.border.w, p.border.h))
    }

    /// The scrolling area size of a box broken across columns, as if it
    /// were not: its unbroken padding box united with its descendants
    /// mapped back from their columns into the flow (`None` when unbroken).
    pub fn unfragmented_scroll_size(&self) -> Option<(f32, f32)> {
        use rabbithole_style::{Direction, WritingMode};
        let p = self.col_pieces.as_deref()?;
        let pad = p.padding;
        let mut u = (pad.x, pad.y, pad.right(), pad.bottom());
        fn walk(b: &LayoutBox, pieces: &crate::multicol::ColPieces, u: &mut (f32, f32, f32, f32)) {
            for c in &b.children {
                if c.fixed {
                    continue;
                }
                let flow = match &c.col_pieces {
                    Some(cp) => cp.border,
                    None => {
                        let Some(piece) = pieces.pieces.iter().find(|q| q.rect.contains(c.rect.x, c.rect.y)).or(pieces.pieces.first()) else { continue };
                        c.rect.translate(-piece.dx, -piece.dy)
                    }
                };
                if flow.w > 0.0 || flow.h > 0.0 {
                    u.0 = u.0.min(flow.x);
                    u.1 = u.1.min(flow.y);
                    u.2 = u.2.max(flow.right());
                    u.3 = u.3.max(flow.bottom());
                }
                if !c.clips_painted_contents() && c.col_pieces.is_none() {
                    walk(c, pieces, u);
                }
            }
        }
        if !self.clips_painted_contents() {
            walk(self, p, &mut u);
        }
        let s = &self.style;
        let vertical = matches!(s.writing_mode, WritingMode::VerticalRl | WritingMode::VerticalLr | WritingMode::SidewaysLr);
        let from_right = (!vertical && s.direction == Direction::Rtl) || s.writing_mode == WritingMode::VerticalRl;
        let from_bottom = vertical && s.direction == Direction::Rtl;
        let w = if from_right { pad.right() - u.0 } else { u.2 - pad.x };
        let h = if from_bottom { pad.bottom() - u.1 } else { u.3 - pad.y };
        Some((w.max(pad.w), h.max(pad.h)))
    }

    /// Is this an inline-level box (participates in a line)?
    pub fn is_inline_level(&self) -> bool {
        self.flow.is_in_flow() && match self.kind {
            BoxKind::Image => self.style.display.is_inline_level(),
            BoxKind::Inline | BoxKind::InlineBlock | BoxKind::Text | BoxKind::LineBreak => true,
            _ => false,
        }
    }

    /// Whether the box is block-level inside an inline: it splits that inline
    /// (CSS 2.1 §9.2.1.1). Replaced elements with `display: block` too.
    pub(crate) fn splits_inline(&self) -> bool {
        self.flow.is_in_flow() && match self.kind {
            BoxKind::Block | BoxKind::Table => true,
            BoxKind::Image => !self.is_inline_level(),
            _ => false,
        }
    }

    /// Does this box contribute to its parent's height?
    pub fn is_in_flow(&self) -> bool {
        self.flow.is_in_flow()
    }

    /// Margin box rectangle.
    pub fn margin_rect(&self) -> Rect {
        Rect::new(
            self.rect.x - self.margin.left,
            self.rect.y - self.margin.top,
            self.rect.w + self.margin.horizontal(),
            self.rect.h + self.margin.vertical(),
        )
    }

    /// Anonymous blocks and unpositioned table rows and row groups pass
    /// through the containing block for sticky boxes in normal flow.
    fn passes_containing_block(&self) -> bool {
        let table_part = self.formatting == Formatting::TableRow
            || matches!(self.style.display, rabbithole_style::Display::TableRowGroup | rabbithole_style::Display::TableHeaderGroup | rabbithole_style::Display::TableFooterGroup);
        self.kind == BoxKind::AnonymousBlock || (table_part && !self.is_positioned())
    }

    /// The area a sticky box in the flow of this one keeps to.
    pub(crate) fn flow_containing_block(&self, inherited: Rect) -> Rect {
        if self.passes_containing_block() {
            return inherited;
        }
        let mut cb = self.content_rect;
        if self.scroll_container && self.scroll_height > 0.0 {
            // A scroll container's scrollable overflow is part of the area
            // its sticky children can reach (contents are already shifted by
            // the scroll offset here).
            // (Only the in-flow contents: positioned boxes elsewhere do not
            // stretch the area a sticky box may move in.)
            let (mut bottom, mut right) = (cb.bottom(), cb.right());
            for c in self.children.iter().filter(|c| c.is_in_flow()) {
                let m = c.margin_rect();
                bottom = bottom.max(m.bottom());
                right = right.max(m.right());
            }
            cb.h = bottom - cb.y;
            cb.w = right - cb.x;
        }
        cb
    }

    /// The margin box a sticky box keeps within its containing block:
    /// auto margins (resolved to absorb free space) count as zero.
    pub fn sticky_margin_rect(&self) -> Rect {
        self.sticky_margin_rect_for(self.margin_rect().w)
    }

    pub(crate) fn sticky_margin_rect_for(&self, cb_width: f32) -> Rect {
        let m = &self.style.margin;
        // Block width resolution can assign the unused space to the end
        // margin (the left one in RTL). That space is available for sticky
        // movement. Only the CSS margins constrain the sticky position.
        let l = m.left.resolve_or_zero(cb_width);
        let r = m.right.resolve_or_zero(cb_width);
        let t = if m.top.is_auto() { 0.0 } else { self.margin.top };
        let b = if m.bottom.is_auto() { 0.0 } else { self.margin.bottom };
        Rect::new(self.rect.x - l, self.rect.y - t, self.rect.w + l + r, self.rect.h + t + b)
    }

    /// Compose the layout-only writing-mode mappings along a box path.
    /// Author transforms are applied later for viewport-relative geometry.
    pub(crate) fn child_coordinates(&self, parent: Option<Matrix>) -> Option<Matrix> {
        match (parent, self.wm_transform) {
            (Some(outer), Some(inner)) => Some(rabbithole_style::multiply_matrix(outer, inner)),
            (outer, inner) => outer.or(inner),
        }
    }

    /// A point in the coordinates of this box, in those of its contents
    /// (which a writing mode wrapper turns).
    pub fn to_contents(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let Some(m) = &self.wm_transform else { return (x, y) };
        let p = rabbithole_gfx::path::transform_point(&rabbithole_gfx::path::invert(m), rabbithole_gfx::Point::new(x, y));
        (p.x, p.y)
    }

    /// The space classic scrollbars take in this box, per side (top,
    /// right, bottom, left), and in the viewport for the root (beside,
    /// below).
    pub fn scrollbar_space(&self) -> ([f32; 4], (f32, f32)) {
        self.gutter.as_ref().map(|g| ([g.top, g.right, g.bottom, g.left], g.viewport)).unwrap_or_default()
    }

    /// Padding box rectangle.
    pub fn padding_rect(&self) -> Rect {
        let mut b = self.style.border_width;
        if let Some(g) = &self.gutter {
            b.left += g.left;
            b.right += g.right;
            b.top += g.top;
            b.bottom += g.bottom;
        }
        Rect::new(
            self.rect.x + b.left,
            self.rect.y + b.top,
            (self.rect.w - b.left - b.right).max(0.0),
            (self.rect.h - b.top - b.bottom).max(0.0),
        )
    }

    /// Axes constrained by this box's overflow clip. Unlike scrollable
    /// overflow, `clip` can leave the other axis visibly overflowing.
    pub(crate) fn overflow_clip_axes(&self) -> (bool, bool) {
        use rabbithole_style::Overflow::{Clip, Visible};
        if self.clips_collapsed_table_cell() {
            (true, true)
        } else if !self.clips {
            (false, false)
        } else if self.style.contain_paint {
            (true, true)
        } else {
            match (self.style.overflow_x, self.style.overflow_y) {
                (Clip, Visible) => (true, false),
                (Visible, Clip) => (false, true),
                _ => (true, true),
            }
        }
    }

    /// Borders with their own shape, image, or fragment geometry cannot
    /// be painted as straight grid edges.
    pub(crate) fn has_straight_table_border(&self) -> bool {
        self.style.border_image.is_none()
            && self.style.border_shape.is_none()
            && self.style.corner_shape.iter().all(|corner| *corner == rabbithole_style::CornerShape::Round)
            && self.col_pieces.is_none()
    }

    pub(crate) fn clips_collapsed_table_cell(&self) -> bool {
        self.table_tracks_collapsed && self.kind == BoxKind::TableCell
    }

    pub(crate) fn is_fully_collapsed_table_cell(&self) -> bool {
        self.clips_collapsed_table_cell() && self.rect.is_empty()
    }

    pub(crate) fn clips_painted_contents(&self) -> bool {
        self.clips || self.clips_collapsed_table_cell()
    }

    /// `r` (document coordinates of this box's subtree) as seen through the
    /// box's CSS transform: the bounding box of the transformed corners
    /// (scrollable overflow follows transforms, CSS Overflow 3 §2.2).
    pub fn transformed_bounds(&self, r: Rect) -> Rect {
        if !self.style.has_transform() || self.wm_transform.is_some() {
            return r;
        }
        let Some(m) = self.transform_matrix() else { return r };
        Self::mapped_bounds(m, r)
    }

    pub(crate) fn mapped_bounds(m: Matrix, r: Rect) -> Rect {
        let pts = [(r.x, r.y), (r.right(), r.y), (r.x, r.bottom()), (r.right(), r.bottom())].map(|(x, y)| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]));
        let (x0, x1) = pts.iter().fold((f32::MAX, f32::MIN), |a, p| (a.0.min(p.0), a.1.max(p.0)));
        let (y0, y1) = pts.iter().fold((f32::MAX, f32::MIN), |a, p| (a.0.min(p.1), a.1.max(p.1)));
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return r;
        }
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// End of the scroll range in the box's layout space. Match the
    /// start edges used when measuring the scrolling area, including
    /// reversed flex and right-to-left flow.
    pub fn scroll_end(&self, size: (f32, f32)) -> (f32, f32) {
        let p = self.padding_rect();
        // CSS Overflow §3: clip keeps the content extent, but has no
        // scroll range even when the other axis scrolls. Hidden still
        // permits script scrolling, unlike wheel or keyboard input.
        use rabbithole_style::Overflow::Clip;
        let x = if self.style.overflow_x == Clip { 0.0 } else { (size.0 - p.w).max(0.0) };
        let y = if self.style.overflow_y == Clip { 0.0 } else { (size.1 - p.h).max(0.0) };
        let (right, bottom) = crate::block::scroll_origin_far_sides(&self.style);
        (if right { -x } else { x }, if bottom { -y } else { y })
    }

    pub fn clamp_scroll_offset(&self, offset: (f32, f32)) -> (f32, f32) {
        let end = self.scroll_end((self.scroll_width, self.scroll_height));
        (clamp_scroll(offset.0, end.0), clamp_scroll(offset.1, end.1))
    }

    /// Do its `rect` and those below differ from where they are painted
    /// (a transform, or a turned writing mode)?
    pub fn moves_contents(&self) -> bool {
        self.wm_transform.is_some() || self.style.has_transform()
    }

    /// Is the box broken across columns?
    pub fn is_fragmented(&self) -> bool {
        self.col_pieces.is_some()
    }

    /// CSS overflow permissions for wheel, keyboard and touch input.
    /// The caller still needs to check how much the content overflows.
    pub fn user_scroll_axes(&self) -> (bool, bool) {
        // A visible axis can belong to a scroll container only if
        // the other axis is scrollable. In that case it computes to
        // auto (CSS Overflow §3). Hidden and clip never accept input.
        use rabbithole_style::Overflow::{Auto, Scroll, Visible};
        (self.scroll_container && matches!(self.style.overflow_x, Auto | Scroll | Visible),
         self.scroll_container && matches!(self.style.overflow_y, Auto | Scroll | Visible))
    }

    pub fn user_scrollable(&self) -> bool {
        let (x, y) = self.user_scroll_axes();
        x || y
    }

    /// Visit the routes used by wheel and touch input in document
    /// coordinates. A false result stops the walk, e.g. at the UI's cap.
    /// Containers no input can reach are left out: hidden ones, those that let
    /// the pointer through, and those their ancestors clip away. The last
    /// argument of `visit` is where the container can be seen: the part its
    /// ancestors show, where their transforms put it and, in a sticky box, all
    /// the way that box can go (the page scrolls without a new layout).
    pub fn visit_user_scroll_containers(&self, mut visit: impl FnMut(ScrollInfo, bool, Rect) -> bool) {
        /// What a box is reached through.
        #[derive(Clone, Copy)]
        struct Way<'a> {
            /// The clips of the boxes in the flow, of the absolutely
            /// positioned ones and of the fixed ones.
            clips: [Option<Rect>; 3],
            /// The layout-only turns of writing modes.
            coordinates: Option<Matrix>,
            /// Those and the transforms, up to the document.
            map: Option<Matrix>,
            /// How far sticky boxes can carry it: left, up, right, down.
            slack: [f32; 4],
            /// The box whose contents a sticky child keeps to.
            around: &'a LayoutBox,
            fixed: bool,
        }
        // Does the box, or anything in it, take the pointer?
        fn reachable(b: &LayoutBox) -> bool {
            (b.style.pointer_events != PointerEvents::None && b.style.visibility != rabbithole_style::Visibility::Hidden)
                || b.children.iter().any(reachable)
        }
        fn walk<'a>(b: &'a LayoutBox, way: &Way<'a>, visit: &mut impl FnMut(ScrollInfo, bool, Rect) -> bool) -> bool {
            // (Most boxes are neither, and hold nothing.)
            if b.children.is_empty() && !b.scroll_container {
                return true;
            }
            let mut way = *way;
            let kind = match (b.flow, b.style.position) {
                (Flow::Absolute, Position::Fixed) => 2,
                (Flow::Absolute, _) => 1,
                _ => 0,
            };
            let mut clip = if b.is_top_layer_root() { None } else { way.clips[kind] };
            if b.fixed {
                // (Laid out in the viewport: nothing sticky carries it.)
                way.slack = [0.0; 4];
                way.fixed = true;
            }
            if b.style.position == Position::Sticky {
                let cb = way.around.flow_containing_block(Rect::default());
                let (inset, m) = (&b.style.inset, b.sticky_margin_rect_for(cb.w));
                let to = |set: bool, by: f32| if set { by.max(0.0) } else { 0.0 };
                way.slack[0] += to(!inset.right.is_auto(), m.x - cb.x);
                way.slack[1] += to(!inset.bottom.is_auto(), m.y - cb.y);
                way.slack[2] += to(!inset.left.is_auto(), cb.right() - m.right());
                way.slack[3] += to(!inset.top.is_auto(), cb.bottom() - m.bottom());
            }
            // (A writing mode wrapper gives its turn as its transform.)
            if let Some(own) = b.style.has_transform().then(|| b.transform_matrix()).flatten().filter(|_| b.wm_transform.is_none()) {
                way.map = Some(way.map.map_or(own, |outer| rabbithole_style::multiply_matrix(outer, own)));
            }
            let slack = way.slack;
            let place = |map: Option<Matrix>, r: Rect| {
                physical_rect(map, Rect::new(r.x - slack[0], r.y - slack[1], r.w + slack[0] + slack[2], r.h + slack[1] + slack[3]))
            };
            if b.scroll_container {
                if let Some(info) = b.node.and_then(|n| b.user_scroll_info(n, (true, true), way.coordinates)) {
                    let port = place(way.map, b.padding_rect());
                    let seen = clip.map_or(port, |c| port.intersect(&c));
                    let finite = [seen.x, seen.y, seen.w, seen.h].iter().all(|v| v.is_finite());
                    if finite && !seen.is_empty() && reachable(b) && !visit(info, way.fixed, seen) {
                        return false;
                    }
                }
            }
            if b.overflow_clip_axes() == (true, true) {
                let edge = place(way.map, crate::background::overflow_clip_edge(b).0);
                clip = Some(clip.map_or(edge, |c| c.intersect(&edge)));
            }
            way.clips[0] = clip;
            // (Of what is positioned, a box clips what it contains.)
            if way.clips[1] != clip && crate::block::contains_absolutes(&b.style) { way.clips[1] = clip; }
            if way.clips[2] != clip && b.style.establishes_fixed_containing_block() { way.clips[2] = clip; }
            if b.wm_transform.is_some() {
                way.coordinates = b.child_coordinates(way.coordinates);
                way.map = b.child_coordinates(way.map);
            }
            if !b.passes_containing_block() { way.around = b; }
            b.children.iter().all(|c| walk(c, &way, visit))
        }
        let way = Way { clips: [None; 3], coordinates: None, map: None, slack: [0.0; 4], around: self, fixed: false };
        walk(self, &way, &mut visit);
    }

    fn user_scroll_info(&self, node: NodeId, axes: (bool, bool), coordinates: Option<Matrix>) -> Option<ScrollInfo> {
        if !self.scroll_container { return None; }
        let mapping = ScrollAxes::new(coordinates);
        let axes = mapping.pair(axes);
        let (x, y) = self.user_scroll_axes();
        if !(axes.0 && x || axes.1 && y) { return None; }
        let pr = self.padding_rect();
        if !(axes.0 && x && self.scroll_width > pr.w + 0.5 || axes.1 && y && self.scroll_height > pr.h + 0.5) {
            return None;
        }
        let size = (self.scroll_width.max(pr.w), self.scroll_height.max(pr.h));
        let (content_width, content_height) = mapping.pair(size);
        Some(ScrollInfo {
            node,
            viewport: physical_rect(coordinates, pr),
            content_width,
            content_height,
            offset: mapping.to_physical(self.scroll_offset),
            end: mapping.to_physical(self.scroll_end(size)),
            axes: mapping,
            user_axes: mapping.pair((x, y)),
        })
    }

    fn border_contains(&self, x: f32, y: f32) -> bool {
        if !self.rect.contains(x, y) {
            return false;
        }
        if self.style.border_shape.is_some() || self.col_pieces.is_some() {
            return true;
        }
        crate::background::inside_border(&self.style, self.rect, crate::background::box_radii(self), x, y)
    }

    fn overflow_contains(&self, x: f32, y: f32) -> bool {
        let (clip_x, clip_y) = self.overflow_clip_axes();
        if !clip_x && !clip_y {
            return true;
        }
        let (edge, radii) = crate::background::overflow_clip_edge(self);
        (!clip_x || (x >= edge.x && x < edge.right()))
            && (!clip_y || (y >= edge.y && y < edge.bottom()))
            && (!clip_x || !clip_y || self.col_pieces.is_some() || !crate::background::has_radii(&radii)
                || crate::background::inside_corners(edge, rabbithole_gfx::path::clamp_radii(edge, radii), x, y))
    }

    /// Does this box establish a stacking context (CSS 2.1 Appendix E)?
    pub fn is_stacking_context(&self) -> bool {
        self.style.is_stacking_context() || self.fixed || self.wm_transform.is_some()
    }

    /// Is the box positioned (any value other than `static`)?
    pub fn is_positioned(&self) -> bool {
        self.style.position != Position::Static || self.style.will_change_abs_cb
    }

    fn used_transform_ops(&self) -> std::borrow::Cow<'_, [rabbithole_style::TransformOp]> {
        let mut ops = self.style.transform_ops();
        if let Some(m) = self.motion_transform.get().filter(|_| self.style.has_motion_path()) {
            let i = ops.len() - self.style.transform.len();
            ops.to_mut().insert(i,rabbithole_style::TransformOp::Matrix(m));
        }
        ops
    }

    /// CSS transforms and their origins use physical axes, including
    /// inside a vertical writing-mode wrapper. Resolve percentages in
    /// the physical reference box and carry the resulting transform
    /// back to the logical coordinates used for layout, paint and hits.
    fn transform_space(&self, r: Rect) -> (Rect, Option<Matrix>) {
        use rabbithole_style::WritingMode;
        if !self.style.layout_transposed || self.style.has_motion_path() {
            return (r, None);
        }
        // Map the logical reference rectangle to (0, 0, height, width).
        let axes = match self.style.writing_mode {
            WritingMode::VerticalRl => [0., 1., -1., 0., r.bottom(), -r.x],
            WritingMode::VerticalLr => [0., 1., 1., 0., -r.y, -r.x],
            WritingMode::SidewaysLr => [0., -1., 1., 0., -r.y, r.right()],
            _ => return (r, None),
        };
        (Rect::new(0., 0., r.h, r.w), Some(axes))
    }

    /// Transform matrix of this box (document coordinates), if any.
    pub fn transform_matrix(&self) -> Option<Matrix> {
        if let Some(m) = self.wm_transform {
            // Quarter turns map the pixel grid onto itself: keep the
            // contents on whole pixels (not a squeezed composition's).
            if m[..4].iter().any(|v| *v != 0.0 && v.abs() != 1.0) {
                return Some(m);
            }
            // A return to horizontal flow maps the surrounding inline axis
            // onto device y. Keep that offset until the glyph baseline is
            // snapped. The perpendicular box edges keep their pixel snap.
            let horizontal = self.style.writing_mode.is_vertical()
                && self.children.first().is_some_and(|inner| !inner.style.writing_mode.is_vertical());
            let x = if horizontal { m[4] } else { m[4].round() };
            return Some([m[0], m[1], m[2], m[3], x, m[5].round()]);
        }
        if !self.style.has_transform() {
            return None;
        }
        let ops = self.used_transform_ops();
        if !ops.iter().all(rabbithole_style::TransformOp::is_2d) || self.style.transform3d.as_ref().is_some_and(|t| t.origin_z != 0.0) {
            return self.transform_matrix_3d().map(|m| rabbithole_gfx::mat4::flatten_2d(&m));
        }
        let (r, axes) = self.transform_space(self.transform_reference_box());
        let m = transform_matrix(&ops, r.w, r.h, self.style.font_size);
        let ox = r.x + self.style.transform_origin.0.resolve_or_zero(r.w);
        let oy = r.y + self.style.transform_origin.1.resolve_or_zero(r.h);
        // T(origin) × M × T(-origin)
        let t1 = [1.0, 0.0, 0.0, 1.0, ox, oy];
        let t2 = [1.0, 0.0, 0.0, 1.0, -ox, -oy];
        use rabbithole_style::multiply_matrix as mul;
        let m = mul(mul(t1, m), t2);
        Some(match axes {
            Some(a) => mul(invert_matrix(a)?, mul(m, a)),
            None => m,
        })
    }

    /// The transform reference box (`transform-box`; CSS boxes map
    /// `fill-box` to the content box and `stroke-box` / `view-box` to the
    /// border box).
    pub fn transform_reference_box(&self) -> Rect {
        match self.style.transform3d.as_ref().map(|t| t.transform_box) {
            Some(rabbithole_style::TransformBox::ContentBox | rabbithole_style::TransformBox::FillBox) => self.content_rect,
            _ => self.rect,
        }
    }

    /// The 3D transform of this box (document coordinates, origin
    /// applied), without any perspective from its containing block.
    /// `None` without a transform (or for writing-mode wrappers).
    pub fn transform_matrix_3d(&self) -> Option<rabbithole_gfx::mat4::Mat4> {
        use rabbithole_gfx::mat4;
        if self.wm_transform.is_some() || !self.style.has_transform() {
            return None;
        }
        let (r, axes) = self.transform_space(self.transform_reference_box());
        let m = rabbithole_style::transform_matrix_3d(&self.used_transform_ops(), r.w, r.h);
        let ox = r.x + self.style.transform_origin.0.resolve_or_zero(r.w);
        let oy = r.y + self.style.transform_origin.1.resolve_or_zero(r.h);
        let oz = self.style.transform3d.as_ref().map_or(0.0, |t| t.origin_z);
        let m = mat4::mul(&mat4::mul(&mat4::translate(ox, oy, oz), &m), &mat4::translate(-ox, -oy, -oz));
        Self::logical_transform_3d(m, axes)
    }

    fn logical_transform_3d(m: rabbithole_gfx::mat4::Mat4, axes: Option<Matrix>) -> Option<rabbithole_gfx::mat4::Mat4> {
        use rabbithole_gfx::mat4;
        let Some(a) = axes else { return Some(m) };
        let inverse = mat4::from_2d(&invert_matrix(a)?);
        Some(mat4::mul(&inverse, &mat4::mul(&m, &mat4::from_2d(&a))))
    }

    /// The perspective this box applies to its children (`perspective`,
    /// about `perspective-origin`), document coordinates.
    pub fn child_perspective(&self) -> Option<rabbithole_gfx::mat4::Mat4> {
        use rabbithole_gfx::mat4;
        let t = self.style.transform3d.as_deref()?;
        let d = t.perspective?;
        let (r, axes) = self.transform_space(self.rect);
        let ox = r.x + t.perspective_origin.0.resolve_or_zero(r.w);
        let oy = r.y + t.perspective_origin.1.resolve_or_zero(r.h);
        let m = mat4::mul(&mat4::mul(&mat4::translate(ox, oy, 0.0), &mat4::perspective(Some(d))), &mat4::translate(-ox, -oy, 0.0));
        Self::logical_transform_3d(m, axes)
    }

    /// `position: sticky` offset for the box given the nearest scrollport
    /// (document coordinates) and its containing block's content rect.
    pub fn sticky_offset(&self, scrollport: Rect, cb: Rect) -> (f32, f32) {
        if self.style.position != Position::Sticky {
            return (0.0, 0.0);
        }
        sticky_offset_for(&self.sticky_inset(scrollport.w), self.rect, self.sticky_margin_rect_for(cb.w), scrollport, cb)
    }

    /// The insets of a sticky box: in a right-to-left containing block, a
    /// left inset that with the right one leaves less room than the box
    /// gives way (CSS Position 3 §3.4).
    pub(crate) fn sticky_inset(&self, port_width: f32) -> Edges<rabbithole_style::Length> {
        let mut inset = self.style.inset;
        if self.sticky_end_left {
            if let (Some(left), Some(right)) = (inset.left.resolve(port_width), inset.right.resolve(port_width)) {
                inset.left = rabbithole_style::Length::Px(left.min(port_width - right - self.rect.w));
            }
        }
        inset
    }
}

/// The scrollport and the containing block sticky boxes keep to, on the way
/// from the root of a tree down to a box.
struct StickyPort {
    viewport: Rect,
    port: Rect,
    cb: Rect,
}

impl StickyPort {
    fn new(scroll: (f32, f32), size: (f32, f32)) -> StickyPort {
        let viewport = Rect::new(scroll.0, scroll.1, size.0, size.1);
        StickyPort { viewport, port: viewport, cb: Rect::default() }
    }

    /// The displacement of `b`, a box reached. An inner sticky offset is
    /// relative to its already displaced ancestor.
    fn enter(&mut self, b: &LayoutBox) -> (f32, f32) {
        if b.style.position != Position::Sticky { return (0.0, 0.0); }
        let (x, y) = b.sticky_offset(self.port, self.cb);
        self.port = self.port.translate(-x, -y);
        (x, y)
    }

    /// Go on to the children of `b`.
    fn leave_into(&mut self, b: &LayoutBox, root: bool) {
        self.cb = b.flow_containing_block(self.cb);
        // Scrolling an element already translated its contents in layout.
        // Measure insets inside the scroller's padding. Paint clips
        // without a scroll container do not replace the scrollport.
        if b.scroll_container && !root {
            self.port = b.content_rect;
        }
    }

    /// `b`, a child, is the next box: some are placed by the viewport.
    fn reached(&mut self, b: &LayoutBox) {
        if b.is_top_layer_root() {
            self.port = self.viewport;
        }
        if b.fixed && b.flow == Flow::Absolute {
            self.port = Rect::new(0.0, 0.0, self.viewport.w, self.viewport.h);
        }
    }
}

/// `position: sticky` displacement of a box with border box `br`, margin
/// box `mr` and insets `inset`, for a scrollport and containing block
/// content rect: the border box is kept `inset` inside the scrollport,
/// and the margin box within the containing block (CSS Position 3 §3.4).
pub(crate) fn sticky_offset_for(inset: &Edges<rabbithole_style::Length>, br: Rect, mr: Rect, scrollport: Rect, cb: Rect) -> (f32, f32) {
    // Insets that leave less room than the box give way on the end side
    // (CSS Position 3 §3.4; the start side is taken to be the top left).
    let end = |end: f32, start: Option<f32>, port: f32, size: f32| start.map_or(end, |s| end.min(port - s - size));
    let mut dy = 0.0;
    if let Some(top) = inset.top.resolve(scrollport.h) {
        let want = scrollport.y + top;
        if br.y < want {
            dy = want - br.y;
            // Stay within the containing block.
            let max = (cb.bottom() - mr.bottom()).max(0.0);
            dy = dy.min(max);
        }
    }
    if dy == 0.0 {
        if let Some(bottom) = inset.bottom.resolve(scrollport.h) {
            let bottom = end(bottom, inset.top.resolve(scrollport.h), scrollport.h, br.h);
            let want = scrollport.bottom() - bottom;
            if br.bottom() > want {
                dy = want - br.bottom();
                let min = (cb.y - mr.y).min(0.0);
                dy = dy.max(min);
            }
        }
    }
    let mut dx = 0.0;
    if let Some(left) = inset.left.resolve(scrollport.w) {
        let want = scrollport.x + left;
        if br.x < want {
            dx = want - br.x;
            let max = (cb.right() - mr.right()).max(0.0);
            dx = dx.min(max);
        }
    }
    if dx == 0.0 {
        if let Some(right) = inset.right.resolve(scrollport.w) {
            let right = end(right, inset.left.resolve(scrollport.w), scrollport.w, br.w);
            let want = scrollport.right() - right;
            if br.right() > want {
                dx = want - br.right();
                let min = (cb.x - mr.x).min(0.0);
                dx = dx.max(min);
            }
        }
    }
    (dx, dy)
}

/// A static-position rectangle and the alignment of an absolutely
/// positioned box with auto insets inside it: per axis, the size and the
/// fraction of the free space before the box (0 start, 0.5 center, 1 end).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StaticAlign {
    pub size: (f32, f32),
    pub factor: (f32, f32),
    /// `safe` alignment per axis: an overflowing box goes to the start.
    pub safe: (bool, bool),
}

impl LayoutBox {
    /// The element of an out-of-flow box: its own, or that of the box an
    /// orthogonal writing-mode wrapper contains.
    /// The anchor-pass key of an absolutely positioned box.
    pub(crate) fn anchor_key(&self) -> Option<crate::AnchorKey> {
        match self.node {
            Some(n) => Some((n, self.pseudo)),
            None => self.abs_node().map(|n| (n, self.children.first().and_then(|c| c.pseudo))),
        }
    }

    pub(crate) fn abs_node(&self) -> Option<rabbithole_dom::NodeId> {
        self.node.or_else(|| if self.wm_wrapper { self.children.first().and_then(|c| c.node) } else { None })
    }

    /// Move this box and everything inside it.
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.translate_inside(dx, dy, false);
    }

    /// [`LayoutBox::translate`]; `inside`: a box of the moved subtree above
    /// this one contains fixed-position boxes (they move with it).
    fn translate_inside(&mut self, dx: f32, dy: f32, inside: bool) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        self.extent.set(None);
        self.rect = self.rect.translate(dx, dy);
        self.content_rect = self.content_rect.translate(dx, dy);
        self.static_pos = (self.static_pos.0 + dx, self.static_pos.1 + dy);
        if let Some(p) = &mut self.col_pieces {
            p.translate(dx, dy);
        }
        if let Some(r) = &mut self.col_rules {
            for r in r.iter_mut() {
                *r = r.translate(dx, dy);
            }
        }
        if let Some(crate::multicol::ColumnGroups::Rows(rows)) = self.column_groups.as_deref_mut() {
            for r in rows.rows.iter_mut() {
                r.0 += dy;
            }
        }
        if let Some(m) = &mut self.wm_transform {
            // The contents stay in their logical space.
            m[4] += dx;
            m[5] += dy;
            return;
        }
        for line in &mut self.lines {
            line.rect = line.rect.translate(dx, dy);
            line.baseline += dy;
            for f in &mut line.fragments {
                f.rect = f.rect.translate(dx, dy);
                f.baseline += dy;
            }
        }
        self.move_empty_inlines(|_| (dx, dy));
        if let Some(m) = &mut self.marker {
            m.x += dx;
            m.baseline += dy;
        }
        let inside = inside || self.style.establishes_fixed_containing_block();
        for c in &mut self.children {
            c.translate_with_parent(dx, dy, inside);
        }
    }

    /// Forget the geometry of a box that a line clamp left without a place:
    /// an empty box at `x`, `y`, whatever an earlier layout made of it.
    pub(crate) fn unplace(&mut self, x: f32, y: f32) {
        let at = Rect { x, y, w: 0.0, h: 0.0 };
        self.extent.set(None);
        self.rect = at;
        self.content_rect = at;
        self.static_pos = (x, y);
        self.rel_applied = (0.0, 0.0);
        self.rel_basis = None;
        self.col_pieces = None;
        self.col_rules = None;
        self.column_groups = None;
        self.wm_transform = None;
        self.layout_cache = None;
        self.contents_fp.set(None);
        self.lines = Vec::new();
        self.marker = None;
        self.inline_overflow = None;
        self.empty_inlines = None;
        self.scroll_container = false;
        (self.scroll_width, self.scroll_height) = (0.0, 0.0);
        self.scroll_offset = (0.0, 0.0);
        for c in &mut self.children {
            c.unplace(x, y);
        }
    }

    /// Move a child along with its parent's contents. A fixed-position box
    /// whose containing block is not in the moved subtree (`inside`: a
    /// box of it contains fixed boxes) stays where its insets put it: it
    /// moves only in axes where both insets are `auto` (placed at its
    /// static position). An ancestor's relative offset, scroll offset or
    /// reuse by translation does not move it.
    pub(crate) fn translate_with_parent(&mut self, dx: f32, dy: f32, inside: bool) {
        if self.is_top_layer_root() {
            return;
        }
        if !inside && self.flow == Flow::Absolute && self.style.position == Position::Fixed {
            let inset = &self.style.inset;
            let dx = if inset.left.is_auto() && inset.right.is_auto() { dx } else { 0.0 };
            let dy = if inset.top.is_auto() && inset.bottom.is_auto() { dy } else { 0.0 };
            self.translate_inside(dx, dy, false);
        } else {
            self.translate_inside(dx, dy, inside);
        }
    }

    /// Baseline of the box's first line (absolute y), searching descendants.
    /// (Baselines are found as if every scroll container were at its
    /// initial scroll position, CSS Align 3 §9.1: contents moved by a
    /// scroll offset are measured back from it.)
    pub fn first_baseline(&self) -> Option<f32> {
        self.baseline_set(false)
    }

    /// Baseline of the last line (absolute y).
    pub fn last_baseline(&self) -> Option<f32> {
        self.baseline_set(true)
    }

    fn baseline_set(&self, last: bool) -> Option<f32> {
        self.baseline_of(last, false)
    }

    /// The baseline a box gives its parent. A relative offset does not move
    /// it (CSS 2.1 §9.4.3), and only a box reused from the previous layout
    /// carries one while its container is laid out.
    fn baseline_in_parent(&self, last: bool, nested: bool) -> Option<f32> {
        self.baseline_of(last, nested).map(|v| v - self.rel_applied.1)
    }

    /// `nested`: asked on behalf of an ancestor of the box's parent.
    fn baseline_of(&self, last: bool, nested: bool) -> Option<f32> {
        // Layout containment suppresses the baselines (CSS Contain 2 §3.2):
        // one is synthesized.
        if self.wm_wrapper || self.style.contain_layout {
            // An orthogonal flow has no baseline in its parent's axis (its
            // lines are in its own, logical, space): one is synthesized.
            return None;
        }
        let dy = self.scroll_offset.1;
        let set = usize::from(last);
        match self.formatting {
            // A table's baselines are those of its first and last rows
            // (CSS 2.1 §17.5.3); its wrapper's captions have no say.
            Formatting::Table if self.flex_baselines[set] != FLEX_BASELINE_UNSET && !(nested && self.edge_baselines) => return Some(self.rect.y + f32::from_bits(self.flex_baselines[set])),
            Formatting::TableWrapper => {
                if let Some(table) = self.children.iter().find(|c| c.formatting == Formatting::Table) {
                    return table.baseline_in_parent(last, nested);
                }
            }
            Formatting::Flex | Formatting::Grid if self.flex_baselines[set] != FLEX_BASELINE_UNSET => {
                // An item without a baseline has one synthesized from its
                // border box's bottom edge.
                return self.children.get(self.flex_baselines[set] as usize).map(|c| self.clamped_to_scroll_border_box(c.baseline_in_parent(last, false).unwrap_or(self.synthesized_baseline_of(c))) + dy);
            }
            _ => {}
        }
        let found = if self.style.multicol {
            self.column_baseline(last)
        } else {
            let line = if last { self.lines.last() } else { self.lines.first() };
            line.map(|l| l.baseline).or_else(|| {
                let of = |c: &LayoutBox| if c.is_in_flow() && !c.rendered_legend { c.baseline_in_parent(last, true) } else { None };
                if last { self.children.iter().rev().find_map(of) } else { self.children.iter().find_map(of) }
            })
        };
        found
            // An outside marker's line.
            .or_else(|| self.marker.as_ref().map(|m| m.baseline))
            .or_else(|| self.synthesized_item_baseline(last))
            // A scroll container's baseline stays inside its border box
            // (CSS Align 3 §9.1).
            .map(|v| self.clamped_to_scroll_border_box(v + dy))
    }

    /// A multi-column container takes the highest first (lowest last)
    /// baseline among the columns of its first (last) row, a spanner
    /// making a row of its own (CSS Align 3 §9.1).
    fn column_baseline(&self, last: bool) -> Option<f32> {
        let pick = |a: f32, b: f32| if last { a.max(b) } else { a.min(b) };
        if !self.lines.is_empty() {
            return self.lines.iter().map(|l| l.baseline).reduce(pick);
        }
        // Each column has the baseline of its first (last) box, wherever
        // its margins put the later ones.
        let mut columns: Vec<f32> = Vec::new();
        let mut found: Option<f32> = None;
        let mut row = |c: &LayoutBox| {
            if !c.is_in_flow() || c.rendered_legend {
                return false;
            }
            let spanner = c.style.column_span_all;
            if spanner && found.is_some() {
                return true;
            }
            let column = c.rect.x - c.margin.left;
            if columns.iter().all(|x| (x - column).abs() > 0.5) {
                if let Some(v) = c.baseline_in_parent(last, false) {
                    columns.push(column);
                    found = Some(found.map_or(v, |w| pick(w, v)));
                }
            }
            spanner && found.is_some()
        };
        if last {
            self.children.iter().rev().any(&mut row);
        } else {
            self.children.iter().any(&mut row);
        }
        found
    }

    /// A scroll container's baseline stays inside its border box (a tall
    /// centered item must not push it out).
    fn clamped_to_scroll_border_box(&self, baseline: f32) -> f32 {
        let scrolls = |o| matches!(o, rabbithole_style::Overflow::Hidden | rabbithole_style::Overflow::Scroll | rabbithole_style::Overflow::Auto);
        if scrolls(self.style.overflow_y) {
            baseline.clamp(self.rect.y, self.rect.bottom().max(self.rect.y))
        } else {
            baseline
        }
    }

    /// The baseline synthesized from an item's border box: its bottom
    /// edge, or its middle in a vertical container (central baseline).
    pub(crate) fn synthesized_baseline_of(&self, c: &LayoutBox) -> f32 {
        if self.style.central_baseline() {
            c.rect.y + c.rect.h / 2.0 - c.rel_applied.1
        } else {
            c.rect.bottom() - c.rel_applied.1
        }
    }

    /// A grid container whose items have no baseline synthesizes one from
    /// the first (last) item's border box (CSS Align §9.1).
    fn synthesized_item_baseline(&self, last: bool) -> Option<f32> {
        if self.formatting != Formatting::Grid {
            return None;
        }
        let mut items = self.children.iter().filter(|c| c.is_in_flow());
        let item = if last { items.last() } else { items.next() };
        // (Orthogonal items keep the margin-box fallback of the container.)
        item.filter(|c| !c.wm_wrapper).map(|c| c.rect.bottom() - c.rel_applied.1)
    }

    /// Visit every absolutely positioned descendant whose containing block is
    /// this box (does not enter other positioned descendants).
    pub fn for_each_abs_child<'s, F: FnMut(&'s LayoutBox)>(&'s self, f: &mut F) {
        for c in &self.children {
            if c.flow == Flow::Absolute {
                f(c);
            } else if !c.children.is_empty() && !crate::block::contains_absolutes(&c.style) {
                c.for_each_abs_child(f);
            }
        }
    }

    /// Union of the border boxes / fragments of the subtree (ignores clips).
    pub fn subtree_bounds(&self) -> Rect {
        let mut r = self.rect;
        for line in &self.lines {
            for f in &line.fragments {
                r = r.union(&f.rect);
            }
        }
        for c in &self.children {
            r = r.union(&c.subtree_bounds());
        }
        r
    }

    fn tag<'a>(&self, ctx_doc: Option<&'a rabbithole_dom::Document>) -> String {
        match (self.node, ctx_doc) {
            (Some(n), Some(doc)) => doc.tag(n).map(|t| format!("<{t}>")).unwrap_or_else(|| "#text".into()),
            (Some(n), None) => format!("node{n}"),
            _ => String::new(),
        }
    }

    fn dump_into(&self, depth: usize, out: &mut String) {
        use std::fmt::Write;
        let pad = "  ".repeat(depth);
        let r = self.rect;
        let flow = match self.flow {
            Flow::InFlow => "",
            Flow::FloatLeft => " float:left",
            Flow::FloatRight => " float:right",
            Flow::Absolute => " abs",
        };
        let _ = write!(
            out,
            "{pad}{:?}{}{} {} [{:.1},{:.1} {:.1}x{:.1}]{}",
            self.kind,
            match self.pseudo {
                Some(PseudoElement::Before) => "::before",
                Some(PseudoElement::After) => "::after",
                Some(_) => "::pseudo",
                None => "",
            },
            self.tag(None),
            match self.formatting {
                Formatting::Inline => "(inline)",
                Formatting::Flex => "(flex)",
                Formatting::Grid => "(grid)",
                Formatting::Table => "(table)",
                Formatting::TableWrapper => "(table-wrapper)",
                Formatting::TableRow => "(row)",
                _ => "",
            },
            r.x,
            r.y,
            r.w,
            r.h,
            flow
        );
        if self.fixed {
            let _ = write!(out, " fixed");
        }
        if self.scroll_container {
            let _ = write!(out, " scroll[{:.1}x{:.1} @{:.1},{:.1}]", self.scroll_width, self.scroll_height, self.scroll_offset.0, self.scroll_offset.1);
        }
        if let Some(m) = self.transform_matrix() {
            let _ = write!(out, " transform[{:.2} {:.2} {:.2} {:.2} {:.1} {:.1}]", m[0], m[1], m[2], m[3], m[4], m[5]);
        }
        if self.style.position == Position::Sticky {
            let _ = write!(out, " sticky");
        }
        if let Some(p) = &self.col_pieces {
            let _ = write!(out, " pieces[{}]", p.pieces.iter().map(|p| format!("{:.1},{:.1} {:.1}x{:.1}", p.rect.x, p.rect.y, p.rect.w, p.rect.h)).collect::<Vec<_>>().join("; "));
        }
        let _ = writeln!(out);
        if let Some(m) = &self.marker {
            let _ = writeln!(out, "{pad}  marker {:?} @ {:.1},{:.1}", m.text, m.x, m.baseline);
        }
        for (i, line) in self.lines.iter().enumerate() {
            let _ = writeln!(
                out,
                "{pad}  line {i} [{:.1},{:.1} {:.1}x{:.1}] baseline {:.1}",
                line.rect.x, line.rect.y, line.rect.w, line.rect.h, line.baseline
            );
            for f in &line.fragments {
                match &f.kind {
                    FragmentKind::Text { text, .. } => {
                        let short: String = text.chars().take(40).collect();
                        let _ = writeln!(out, "{pad}    text [{:.1},{:.1} {:.1}x{:.1}] {:?}", f.rect.x, f.rect.y, f.rect.w, f.rect.h, short);
                    }
                    FragmentKind::InlineBox { .. } => {
                        let _ = writeln!(out, "{pad}    inlinebox [{:.1},{:.1} {:.1}x{:.1}]", f.rect.x, f.rect.y, f.rect.w, f.rect.h);
                    }
                    FragmentKind::Box(i) => {
                        let _ = writeln!(out, "{pad}    box #{i}");
                    }
                }
            }
        }
        for c in &self.children {
            c.dump_into(depth + 1, out);
        }
    }
}

#[derive(Debug)]
pub struct LayoutTree {
    /// Anchor query results in physical CSS axes, before writing-mode normalization.
    pub resolved_anchor_styles: std::collections::HashMap<crate::AnchorKey,Rc<ComputedStyle>>,
    /// Elements with a box `position-visibility` hid.
    pub(crate) anchor_hidden: Vec<NodeId>,
    /// The `position-try-fallbacks` option each anchor-positioned box uses, as canonical text
    /// (boxes at their base position are absent): what `anchored(fallback)` queries see.
    pub applied_fallbacks: std::collections::HashMap<crate::AnchorKey,String>,
    /// Some anchor-positioned box and its anchor sit in different scrolling
    /// frames of reference (viewport versus document), so the page scroll
    /// position changes where the box goes.
    pub viewport_anchored: bool,
    /// A requested scroll offset was out of range during layout. The
    /// final positions can differ again once all descendants are placed.
    pub clamped_scroll: bool,
    pub root: LayoutBox,
    /// Total document width/height (max of viewport and content).
    pub width: f32,
    pub height: f32,
    /// Viewport size used for layout (for fixed boxes and sticky).
    pub viewport: (f32, f32),
    /// How far the document's scrollable overflow reaches left of the
    /// initial containing block: the page scrolls to negative offsets when
    /// the root's block axis runs right to left (`vertical-rl`).
    pub scroll_left: f32,
    /// Box construction used CSS counters or quotes (document-order
    /// state), so boxes cannot be rebuilt piecemeal.
    pub(crate) uses_counters: bool,
    /// Some box is broken across columns (computed when first asked).
    pub(crate) fragmented: std::cell::OnceCell<bool>,
    /// Boxes by element (see `box_index.rs`).
    pub(crate) lookup: crate::box_index::BoxLookup,
    /// [`LayoutTree::depends_on_page_scroll`], until a style is replaced.
    pub(crate) scroll_backgrounds: std::cell::OnceCell<bool>,
}

impl LayoutTree {
    /// Final Grid template value for the element's actual box. Anonymous
    /// writing-mode wrappers do not own it; box_of follows their inner node.
    pub fn used_grid_tracks(&self, doc: &rabbithole_dom::Document, node: NodeId, rows: bool) -> Option<Rc<rabbithole_style::UsedGridTrackList>> {
        self.box_of(doc, node)?.used_grid_tracks[usize::from(rows)].clone()
    }

    /// An empty tree (placeholder before the first layout).
    pub fn empty() -> LayoutTree {
        LayoutTree {
            root: LayoutBox::new(BoxKind::Block, None, Rc::new(ComputedStyle::initial())),
            width: 0.0,
            height: 0.0,
            viewport: (0.0, 0.0),
            scroll_left: 0.0,
            uses_counters: true,
            resolved_anchor_styles: Default::default(),
            anchor_hidden: Vec::new(),
            applied_fallbacks: Default::default(),
            viewport_anchored: false,
            clamped_scroll: false,
            fragmented: Default::default(),
            lookup: Default::default(),
            scroll_backgrounds: Default::default(),
        }
    }

    /// Does the tree contain sticky or fixed boxes, inner scroll offsets or
    /// fixed backgrounds (i.e. does scrolling change the display list)?
    pub fn has_sticky_or_fixed(&self) -> bool {
        fn walk(b: &LayoutBox) -> bool {
            if b.fixed
                || b.style.position == rabbithole_style::Position::Sticky
                || b.style.background_layers.iter().any(LayoutTree::follows_viewport)
                || b.user_scrollable()
                || b.scroll_container && b.scroll_offset != (0.0, 0.0)
            {
                return true;
            }
            b.children.iter().any(walk)
        }
        walk(&self.root)
    }

    /// Does painting depend on the page scroll position (sticky boxes or
    /// `background-attachment: fixed`)? Fixed boxes and inner scroll
    /// containers do not: they are painted in viewport / own coordinates.
    ///
    /// Sticky boxes alone can be handled by patching the display list
    /// ([`crate::DisplayList::update_page_scroll`]); this reports only what
    /// needs a rebuild (fixed backgrounds).
    pub fn depends_on_page_scroll(&self) -> bool {
        fn walk(b: &LayoutBox) -> bool {
            b.style.background_layers.iter().any(LayoutTree::follows_viewport)
                || b.items.iter().any(|item| matches!(item, InlineItem::Open { style, .. } if style.background_layers.iter().any(LayoutTree::follows_viewport)))
                || b.children.iter().any(walk)
        }
        *self.scroll_backgrounds.get_or_init(|| walk(&self.root))
    }

    /// Is the picture of this background layer placed by the viewport? (`background-attachment: fixed`
    /// without a picture, as forum software gives the body, places nothing: the colour is the box's.)
    fn follows_viewport(layer: &rabbithole_style::BackgroundLayer) -> bool {
        layer.fixed && !matches!(layer.image, rabbithole_style::BackgroundImage::None)
    }

    /// Border-box union of the line fragments of an element that lives in
    /// inline content (an inline element or a text node: no box of its
    /// own), in document coordinates. None when it has no fragment (not
    /// rendered, or it generates a box: see [`LayoutTree::box_of`]).
    pub fn inline_rect(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<Rect> {
        self.inline_rect_in(doc, node, false)
    }

    /// [`LayoutTree::inline_rect`]; with `physical`, mapped out of the
    /// writing mode wrappers around the line boxes.
    fn inline_rect_in(&self, doc: &rabbithole_dom::Document, node: NodeId, physical: bool) -> Option<Rect> {
        // The nearest ancestor with a box holds the line boxes (possibly in
        // anonymous block boxes below it).
        let mut cur = doc.flat_parent(node);
        let container = loop {
            let c = cur?;
            if let Some(b) = self.box_of(doc, c) {
                break b;
            }
            cur = doc.flat_parent(c);
        };
        let stop = container.node;
        let mut coordinates = None;
        if physical {
            let (mut b, mut m) = self.box_and_coordinates(doc, stop?)?;
            while b.wm_wrapper {
                m = b.child_coordinates(m);
                b = b.children.first()?;
            }
            coordinates = m;
        }
        let inside = |n: NodeId| {
            let mut c = Some(n);
            while let Some(x) = c {
                if x == node {
                    return true;
                }
                if Some(x) == stop {
                    return false;
                }
                c = doc.flat_parent(x);
            }
            false
        };
        fn walk(b: &LayoutBox, inside: &dyn Fn(NodeId) -> bool, coordinates: Option<Matrix>, physical: bool, acc: &mut Option<Rect>) {
            // (Lines and children share the box's inner space.)
            let inner = if physical { b.child_coordinates(coordinates) } else { None };
            for line in &b.lines {
                for f in &line.fragments {
                    let hit = match &f.kind {
                        FragmentKind::Box(i) => b.children.get(*i).and_then(|c| c.node).map(inside).unwrap_or(false) || f.node.map(inside).unwrap_or(false),
                        _ => f.node.map(inside).unwrap_or(false),
                    };
                    if hit && (f.rect.w > 0.0 || f.rect.h > 0.0) {
                        let rect = physical_rect(inner, f.rect);
                        *acc = Some(match acc {
                            Some(r) => r.union(&rect),
                            None => rect,
                        });
                    }
                }
            }
            for c in &b.children {
                // Descend into anonymous boxes and boxes of the element's
                // own descendants (inline-blocks inside it).
                if c.node.is_none() || c.node.map(inside).unwrap_or(false) {
                    walk(c, inside, inner, physical, acc);
                }
            }
        }
        let mut acc = None;
        walk(container, &inside, coordinates, physical, &mut acc);
        acc
    }

    /// The anonymous block containing an inline can retain the opening
    /// item even when its line is empty and omitted (CSS 2 §9.4.2).
    fn inline_container(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<(&LayoutBox, Option<Matrix>)> {
        fn find(b: &LayoutBox, node: NodeId, coordinates: Option<Matrix>) -> Option<(&LayoutBox, Option<Matrix>)> {
            if b.items.iter().any(|i| matches!(i, InlineItem::Open { node: Some(n), .. } if *n == node)) {
                return Some((b, coordinates));
            }
            let inner = b.child_coordinates(coordinates);
            b.children.iter().filter(|c| c.node.is_none()).find_map(|c| find(c, node, inner))
        }
        let mut cur = doc.flat_parent(node);
        while let Some(parent) = cur {
            if let Some((b, coordinates)) = self.box_and_coordinates(doc, parent) {
                return find(b, node, coordinates);
            }
            cur = doc.flat_parent(parent);
        }
        None
    }

    /// Does a non-atomic inline generate a box, regardless of line breaks?
    pub fn has_inline_box(&self, doc: &rabbithole_dom::Document, node: NodeId) -> bool {
        self.inline_container(doc, node).is_some()
    }

    /// First line box of a positioned inline. Its own border edge
    /// stays put when a child overflows it or a later line is wider.
    pub fn first_inline_box(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<Rect> {
        let (b, coordinates) = self.inline_container(doc, node)?;
        let frag = b.lines.iter().flat_map(|line| &line.fragments)
            .find(|f| f.node == Some(node) && matches!(f.kind, FragmentKind::InlineBox { .. }))?;
        Some(physical_rect(coordinates, frag.rect))
    }

    /// [`LayoutTree::inline_rect`] for every element at once: one pass over
    /// the line fragments, adding each fragment to its element and that
    /// element's inline ancestors up to the box that holds the lines.
    pub fn inline_rect_index(&self, doc: &rabbithole_dom::Document) -> std::collections::HashMap<NodeId, Rect> {
        let mut out = std::collections::HashMap::new();
        index_lines(&self.root, None, None, doc, &|_| true, &mut out);
        out
    }

    /// The element whose box holds the lines of `node`, which has no box of
    /// its own: its nearest ancestor with one.
    pub fn line_container(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<NodeId> {
        std::iter::successors(doc.flat_parent(node), |&n| doc.flat_parent(n)).find(|&n| self.box_path(doc, n).is_some())
    }

    /// The part of [`LayoutTree::inline_rect_index`] for the elements whose
    /// lines the box of `container` holds.
    pub fn inline_rects_of_container(&self, doc: &rabbithole_dom::Document, container: NodeId) -> std::collections::HashMap<NodeId, Rect> {
        let mut out = std::collections::HashMap::new();
        if let Some((b, coordinates)) = self.box_and_coordinates(doc, container) {
            // (In the box of another element the lines are of that one.)
            index_lines(b, None, coordinates, doc, &|c| c.node.is_none_or(|n| n == container), &mut out);
        }
        out
    }

    /// The client rects of inline element `node` (CSSOM View
    /// `getClientRects()`): one rect per line box it has fragments on, each
    /// the union of the fragments of `node` and its inline descendants there.
    pub fn inline_client_rects(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Vec<Rect> {
        self.inline_rects(doc, node, false)
    }

    pub(crate) fn inline_rects(&self, doc: &rabbithole_dom::Document, node: NodeId, every_box: bool) -> Vec<Rect> {
        fn within(doc: &rabbithole_dom::Document, from: NodeId, node: NodeId, stop: Option<NodeId>) -> bool {
            let mut cur = Some(from);
            let mut guard = 0;
            while let Some(n) = cur {
                if n == node {
                    return true;
                }
                if Some(n) == stop || guard > 64 {
                    return false;
                }
                cur = doc.flat_parent(n);
                guard += 1;
            }
            false
        }
        // The container of a fragment of `node` is one of its ancestors, and
        // so are the boxes around it: no other box is entered (`None`: every
        // box is).
        fn walk(b: &LayoutBox, container: Option<NodeId>, coordinates: Option<Matrix>, doc: &rabbithole_dom::Document, node: NodeId, ancestors: Option<&[NodeId]>, out: &mut Vec<Rect>) {
            let coordinates = if b.is_top_layer_root() { None } else { coordinates };
            let container = b.node.or(container);
            for line in &b.lines {
                let mut acc: Option<Rect> = None;
                for f in &line.fragments {
                    if f.rect.w <= 0.0 && f.rect.h <= 0.0 {
                        continue;
                    }
                    let n = match &f.kind {
                        FragmentKind::Box(i) => b.children.get(*i).and_then(|c| c.node).or(f.node),
                        _ => f.node,
                    };
                    if let Some(n) = n.filter(|&n| Some(n) != container && within(doc, n, node, container)) {
                        let _ = n;
                        acc = Some(acc.map_or(f.rect, |a| a.union(&f.rect)));
                    }
                }
                out.extend(acc.map(|r| physical_rect(coordinates, r)));
            }
            out.extend(b.empty_inline_points().filter(|&(n, _)| n == node).map(|(_, r)| physical_rect(coordinates, r)));
            let coordinates = b.child_coordinates(coordinates);
            for c in &b.children {
                if c.node.is_none_or(|n| ancestors.is_none_or(|a| a.binary_search(&n).is_ok())) {
                    walk(c, container, coordinates, doc, node, ancestors, out);
                }
            }
        }
        let ancestors = (!every_box).then(|| {
            let mut v = flat_ancestors(doc, node);
            v.sort_unstable();
            v
        });
        let mut out = Vec::new();
        walk(&self.root, None, None, doc, node, ancestors.as_deref(), &mut out);
        out
    }

    /// The box generated by element `node`, found by following its DOM
    /// ancestors down the box tree (no full-tree scan).
    pub fn box_of(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<&LayoutBox> {
        let path = self.box_path(doc, node)?;
        let mut b = &self.root;
        for i in path {
            b = &b.children[i];
        }
        Some(b)
    }

    /// Where the painting of `node` falls in the paint order of the page
    /// (CSS 2.1 Appendix E): a key to compare with the key of another node,
    /// the smaller one painting first. One entry per positioned or stacking
    /// ancestor (and the node itself): negative `z-index` first, then
    /// in-flow content, then positioned and `z-index: 0` boxes in tree
    /// order, then positive `z-index`.
    pub fn paint_order_key(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<Vec<(u8, i32, Vec<usize>)>> {
        let path = self.box_path(doc, node)?;
        let mut key = Vec::new();
        let mut parent = &self.root;
        for (depth, &i) in path.iter().enumerate() {
            let c = &parent.children[i];
            let z = if c.is_positioned() || matches!(parent.formatting, Formatting::Flex | Formatting::Grid) { c.style.z_index.unwrap_or(0) } else { 0 };
            let last = depth + 1 == path.len();
            if c.is_positioned() || c.is_stacking_context() || z != 0 {
                let layer = if z < 0 { 0 } else if z > 0 { 3 } else { 2 };
                key.push((layer, z, path[..=depth].to_vec()));
            } else if last {
                key.push((1, 0, path.clone()));
            }
            parent = c;
        }
        Some(key)
    }

    /// Padding box in document coordinates and mapping of scroll vectors.
    pub fn scrollport(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<(&LayoutBox, Rect, ScrollAxes)> {
        let (b, coordinates) = self.box_and_coordinates(doc, node)?;
        Some((b, physical_rect(coordinates, b.padding_rect()), ScrollAxes::new(coordinates)))
    }

    /// The physical top-layer box, including its writing-mode wrapper.
    pub fn top_layer_box(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<&LayoutBox> {
        let path = self.box_path(doc, node)?;
        let mut b = &self.root;
        if b.is_top_layer_root() && b.abs_node() == Some(node) {
            return Some(b);
        }
        for i in path {
            b = &b.children[i];
            if b.is_top_layer_root() && b.abs_node() == Some(node) {
                return Some(b);
            }
        }
        None
    }

    /// Whether the box intersects the viewport and its ancestor scrollports,
    /// allowing the given distance ahead of scrollable edges for lazy loads.
    /// Sticky boxes are where they stick with the page scrolled to `scroll`.
    pub fn near_scrollports(&self, doc: &rabbithole_dom::Document, node: NodeId, viewport: Rect, margin: f32, scroll: (f32, f32)) -> bool {
        let Some(path) = self.box_path(doc, node) else { return false };
        // The ancestors, each with its displacement (outermost first).
        let mut ancestor_boxes = Vec::with_capacity(path.len());
        let mut b = &self.root;
        let mut port = StickyPort::new(scroll, self.viewport);
        for i in path {
            let moved = port.enter(b);
            ancestor_boxes.push((b, moved));
            port.leave_into(b, std::ptr::eq(b, &self.root));
            b = &b.children[i];
            port.reached(b);
        }
        let moved = port.enter(b);
        if b.clamped {
            return false;
        }
        let mut bounds = b.transformed_bounds(b.rect).translate(moved.0, moved.1);
        let mut fixed = b.fixed;
        for (ancestor, moved) in ancestor_boxes.into_iter().rev() {
            if ancestor.clamped {
                return false;
            }
            if !fixed && ancestor.clips_painted_contents() {
                let padding = if ancestor.clips_collapsed_table_cell() { ancestor.rect } else { ancestor.padding_rect() };
                let distance = if ancestor.scroll_container { margin } else { 0.0 };
                let (clip_x, clip_y) = ancestor.overflow_clip_axes();
                let left = if clip_x { bounds.x.max(padding.x - distance) } else { bounds.x };
                let right = if clip_x { bounds.right().min(padding.right() + distance) } else { bounds.right() };
                let top = if clip_y { bounds.y.max(padding.y - distance) } else { bounds.y };
                let bottom = if clip_y { bounds.bottom().min(padding.bottom() + distance) } else { bounds.bottom() };
                if right < left || bottom < top {
                    return false;
                }
                bounds = Rect::new(left, top, right - left, bottom - top);
            }
            bounds = ancestor.transformed_bounds(bounds).translate(moved.0, moved.1);
            fixed |= ancestor.fixed;
        }
        if fixed {
            bounds = bounds.translate(viewport.x, viewport.y);
        }
        bounds.right() >= viewport.x - margin && bounds.x <= viewport.right() + margin
            && bounds.bottom() >= viewport.y - margin && bounds.y <= viewport.bottom() + margin
    }

    /// How far the layout rectangles tell where the box of `node` is painted:
    /// `None` when it has no box; `Some(true)` when the box or an ancestor may
    /// be painted elsewhere (sticky offsets are applied at paint time,
    /// animations can move it without a new layout, 3D and writing-mode
    /// transforms and filters are not followed by [`Self::near_scrollports`]).
    pub fn moved_at_paint(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<bool> {
        let path = self.box_path(doc, node)?;
        let moves = |b: &LayoutBox| {
            b.style.position == rabbithole_style::Position::Sticky
                || !b.style.animations.is_empty()
                || !b.style.filters.is_empty()
                || b.wm_transform.is_some()
                || b.style.has_transform() && b.transform_matrix().is_none()
        };
        let mut b = &self.root;
        let mut moved = moves(b);
        for i in path {
            b = &b.children[i];
            moved |= moves(b);
        }
        Some(moved)
    }

    /// A generated box and its physical border rectangle in document coordinates.
    pub fn box_in_document(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<(&LayoutBox, Rect)> {
        let (b,coordinates) = self.box_and_coordinates(doc,node)?;
        Some((b,physical_rect(coordinates,b.rect)))
    }

    /// The border box of the generated box of `pseudo` (`::before` or
    /// `::after`) of `node`, in document coordinates. Generated content
    /// that makes no box of its own (plain inline text) has none.
    pub fn pseudo_box_rect(&self, node: NodeId, pseudo: PseudoElement) -> Option<Rect> {
        self.pseudo_box(node, pseudo).map(|(_, rect)| rect)
    }

    /// That box and its physical border rectangle in document coordinates.
    pub fn pseudo_box(&self, node: NodeId, pseudo: PseudoElement) -> Option<(&LayoutBox, Rect)> {
        fn walk(b: &LayoutBox, coordinates: Option<Matrix>, node: NodeId, pseudo: PseudoElement) -> Option<(&LayoutBox, Rect)> {
            let inner = b.child_coordinates(coordinates);
            for child in &b.children {
                let c = if child.is_top_layer_root() { None } else { inner };
                if child.node == Some(node) && child.pseudo == Some(pseudo) {
                    return Some((child, physical_rect(c, child.rect)));
                }
                if let Some(r) = walk(child, c, node, pseudo) {
                    return Some(r);
                }
            }
            None
        }
        walk(&self.root, None, node, pseudo)
    }

    /// The border boxes of the fragments of `node`'s box when it is broken
    /// across columns, in document coordinates (`None` when unbroken).
    pub fn fragment_rects(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<Vec<Rect>> {
        if !self.has_fragments() {
            return None;
        }
        let (b, coordinates) = self.box_and_coordinates(doc, node)?;
        let p = b.col_pieces.as_deref()?;
        Some(p.pieces.iter().map(|p| physical_rect(coordinates, p.rect)).collect())
    }

    /// Is some box broken across columns?
    pub fn has_fragments(&self) -> bool {
        fn any(b: &LayoutBox) -> bool {
            b.col_pieces.is_some() || b.children.iter().any(any)
        }
        *self.fragmented.get_or_init(|| any(&self.root))
    }

    /// The border box of `node`'s box broken across columns as if it were
    /// not (its unfragmented size, at its first fragment), which CSSOM
    /// offset, client and scroll sizes report; `None` when unbroken.
    pub fn unfragmented_rect(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<Rect> {
        if !self.has_fragments() {
            return None;
        }
        let (b, coordinates) = self.box_and_coordinates(doc, node)?;
        let p = b.col_pieces.as_deref()?;
        let first = p.pieces.first()?.rect;
        Some(physical_rect(coordinates, Rect::new(first.x, first.y, p.border.w, p.border.h)))
    }

    /// Recover the position relative to the offset parent's padding edge.
    /// Its own movement cancels, but scrolling its contents moves only the
    /// descendant. Ignore CSS transforms throughout this calculation.
    pub fn offset_adjustment(&self, doc: &rabbithole_dom::Document, styles: &rabbithole_style::StyledTree, node: NodeId, parent: Option<NodeId>, scroll: (f32, f32)) -> (f32, f32) {
        let (mut dx, mut dy) = (0.0, 0.0);
        let mut current = Some(node);
        let mut escaping = None;
        while let Some(n) = current {
            current = doc.flat_parent(n);
            let Some(style) = styles.get(n) else { continue };
            if n != node {
                // Out-of-flow boxes escape scroll containers between the
                // box and its containing block (see block::scroll_contents).
                if escaping.is_some_and(|position| match position {
                    Position::Fixed => style.establishes_fixed_containing_block(),
                    _ => crate::block::contains_absolutes(style),
                }) {
                    escaping = None;
                }
                if escaping.is_none() && (style.overflow_x.clips() || style.overflow_y.clips()) {
                    if let Some((b, coordinates)) = self.box_and_coordinates(doc, n) {
                        let (x, y) = physical_vector(coordinates, b.scroll_offset);
                        dx += x;
                        dy += y;
                    }
                }
                if Some(n) == parent {
                    break;
                }
            }
            if escaping.is_none() && style.position == Position::Sticky {
                let (x, y) = self.sticky_offset_in_document(doc, n, scroll);
                dx += x;
                dy += y;
            }
            if doc.top_layer.contains(&n) {
                break;
            }
            if escaping.is_none() && matches!(style.position, Position::Absolute | Position::Fixed) {
                escaping = Some(style.position);
            }
        }
        (dx, dy)
    }

    /// Displacement of this sticky box in physical document coordinates.
    /// A CSSOM read can follow layout before a display list has been built.
    pub fn sticky_offset_in_document(&self, doc: &rabbithole_dom::Document, node: NodeId, scroll: (f32, f32)) -> (f32, f32) {
        self.sticky_offset_with_ancestors(doc, node, scroll, |_, _| {})
    }

    /// Return the box's own translation and report the sticky ancestor
    /// translations encountered on the same path, outermost first.
    pub fn sticky_offset_with_ancestors(
        &self, doc: &rabbithole_dom::Document, node: NodeId, scroll: (f32, f32),
        mut visit: impl FnMut(NodeId, (f32, f32)),
    ) -> (f32, f32) {
        let Some(path) = self.box_path(doc, node) else { return (0.0, 0.0) };
        let mut port = StickyPort::new(scroll, self.viewport);
        let mut coordinates = None;
        let mut b = &self.root;
        for index in path {
            let moved = port.enter(b);
            if let (Position::Sticky, Some(id)) = (b.style.position, b.node) {
                visit(id, physical_vector(coordinates, moved));
            }
            port.leave_into(b, std::ptr::eq(b, &self.root));
            coordinates = b.child_coordinates(coordinates);
            b = &b.children[index];
            if b.is_top_layer_root() {
                coordinates = None;
            }
            port.reached(b);
        }
        physical_vector(coordinates, port.enter(b))
    }

    /// The used motion-path transform, including the element's other CSS
    /// transforms, expressed in physical document coordinates.
    pub fn motion_matrix_in_document(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<Matrix> {
        let (b, coordinates) = self.box_and_coordinates(doc, node)?;
        b.motion_transform.get()?;
        let used = b.transform_matrix()?;
        Some(match coordinates {
            Some(m) => rabbithole_style::multiply_matrix(
                rabbithole_style::multiply_matrix(m, used),
                rabbithole_gfx::path::invert(&m),
            ),
            None => used,
        })
    }

    pub(crate) fn box_and_coordinates(&self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<(&LayoutBox, Option<Matrix>)> {
        let path = self.box_path(doc, node)?;
        let mut b = &self.root;
        let mut coordinates = None;
        for index in path {
            coordinates = b.child_coordinates(coordinates);
            b = &b.children[index];
            if b.is_top_layer_root() {
                coordinates = None;
            }
        }
        Some((b, coordinates))
    }

    /// Like [`LayoutTree::box_and_coordinates`], but a box inside the wrapper of an
    /// orthogonal writing mode comes with the coordinates of the wrapper itself:
    /// the wrapper, not the box inside it, is what an absolutely positioned
    /// target lays out in its containing block.
    pub(crate) fn anchor_box_and_placed_coordinates(&self, doc: &rabbithole_dom::Document, key: crate::AnchorKey) -> Option<(&LayoutBox, Option<Matrix>)> {
        let path = self.anchor_path(doc, key)?;
        let mut b = &self.root;
        let mut coordinates = None;
        let mut before = None;
        let mut wrapped = false;
        for index in path {
            before = coordinates;
            coordinates = b.child_coordinates(coordinates);
            wrapped = b.wm_wrapper;
            b = &b.children[index];
            if b.is_top_layer_root() {
                coordinates = None;
                before = None;
                wrapped = false;
            }
        }
        Some((b, if wrapped { before } else { coordinates }))
    }

    /// Whether `node`'s box is laid out turned a quarter (inside a
    /// vertical writing-mode wrapper): its width and height are the
    /// physical height and width.
    pub fn box_turned(&self, doc: &rabbithole_dom::Document, node: NodeId) -> bool {
        self.box_and_coordinates(doc, node).and_then(|(_, m)| m).is_some_and(|m| m[0].abs() < 0.5 && m[1].abs() > 0.5)
    }

    /// Update a 2D transform or opacity in place when the box keeps its
    /// containing block and stacking context and its motion cannot change
    /// scrollable overflow. Return true when only a repaint is needed.
    /// On failure the tree is untouched and the caller runs normal layout.
    pub fn patch_paint_style(&mut self, doc: &rabbithole_dom::Document, node: NodeId, new: &Rc<ComputedStyle>) -> bool {
        /// Boxes of a subtree checked at most (a large animated subtree lays out).
        const MAX_SUBTREE: usize = 512;
        fn can_move(b: &LayoutBox, left: &mut usize) -> bool {
            // Anchor queries use the transformed bounds of the anchor,
            // including transforms on its ancestors. A dependent box may
            // live outside this subtree even when no overflow changes.
            if b.style.anchor_names.is_some() {
                return false;
            }
            for c in &b.children {
                if *left == 0 {
                    return false;
                }
                *left -= 1;
                if !can_move(c, left) {
                    return false;
                }
            }
            true
        }
        let Some(path) = self.box_path(doc, node) else { return false };
        if path.is_empty() {
            return false;
        }
        let mut parent = &self.root;
        let mut b = parent;
        for &i in &path {
            if b.style.has_transform() || b.wm_transform.is_some() {
                return false;
            }
            parent = b;
            b = &b.children[i];
        }
        let old = b.style.clone();
        if b.node != Some(node) || b.wm_transform.is_some() || b.pseudo.is_some() {
            return false;
        }
        if old.has_motion_path() || new.has_motion_path() || old.has_transform() != new.has_transform() || (old.opacity < 1.0) != (new.opacity < 1.0) {
            return false;
        }
        if !old.transform.iter().chain(new.transform.iter()).all(rabbithole_style::TransformOp::is_2d) || old.transform3d != new.transform3d {
            return false;
        }
        let mut same = (**new).clone();
        same.transform = old.transform.clone();
        same.opacity = old.opacity;
        if same != *old {
            return false;
        }
        // A higher ancestor can be empty or viewport-sized even when the
        // child is inside its parent. The parent already contributes its
        // padding box to the scrolling area, except where a negative margin
        // cuts it short. Check the actual overflow before and after the
        // change, including line fragments and transformed descendants.
        let area = parent.padding_rect().intersect(&parent.margin_rect());
        let covered = |b: &LayoutBox| {
            let r = crate::block::transformed_overflow(b);
            r.x >= area.x && r.y >= area.y && r.right() <= area.right() && r.bottom() <= area.bottom()
        };
        let transform_changed = old.transform != new.transform;
        let mut left = MAX_SUBTREE;
        if transform_changed && (!old.has_transform() || parent.scroll_offset != (0.0, 0.0)
            || area.is_empty() || !can_move(b, &mut left) || !covered(b))
        {
            return false;
        }
        self.scroll_backgrounds.take();
        let mut b = &mut self.root;
        for &i in &path {
            b = &mut b.children[i];
            b.extent.set(None);
        }
        if b.gutter.is_some() {
            return false;
        }
        b.style = new.clone();
        if transform_changed && !covered(b) {
            b.style = old;
            return false;
        }
        true
    }

    /// Give what `node` and the elements below it draw another `color`, in place. False: something of it is
    /// not simply drawn in the color of its element's style, and nothing was changed.
    pub fn recolor(&mut self, doc: &rabbithole_dom::Document, node: NodeId, to: &Recolor) -> bool {
        if !self.resolved_anchor_styles.is_empty() { return false; }
        // (An inline element is drawn by the box around it.)
        let mut top = Some(node);
        let path = loop {
            let Some(n) = top else { return false };
            if let Some(path) = self.box_path(doc, n) { break path; }
            top = doc.flat_parent(n);
        };
        let b = path.iter().fold(&mut self.root, |b, &i| &mut b.children[i]);
        if !b.recolor(doc, to, None, true, false) { return false; }
        self.scroll_backgrounds.take();
        let b = path.iter().fold(&mut self.root, |b, &i| &mut b.children[i]);
        b.recolor(doc, to, None, true, true)
    }

    /// Mutable [`LayoutTree::box_of`].
    /// The child indices down to the box of an element or of one of its
    /// generated boxes.
    fn anchor_path(&self, doc: &rabbithole_dom::Document, (node, pseudo): crate::AnchorKey) -> Option<Vec<usize>> {
        let Some(pseudo) = pseudo else { return self.box_path(doc, node) };
        // A generated box is inside its element's box or, for an element
        // without one (an inline), inside an ancestor's.
        let mut base = node;
        let mut path = loop {
            if let Some(path) = self.box_path(doc, base) { break path; }
            base = doc.flat_parent(base)?;
        };
        let mut ancestors = std::collections::HashSet::new();
        let mut cur = Some(node);
        while let Some(n) = cur {
            ancestors.insert(n);
            cur = doc.flat_parent(n);
        }
        fn walk(b: &LayoutBox, node: NodeId, pseudo: PseudoElement, anc: &std::collections::HashSet<NodeId>, path: &mut Vec<usize>) -> bool {
            for (i, c) in b.children.iter().enumerate() {
                let own = c.node == Some(node) && c.pseudo == Some(pseudo);
                if !own && (c.pseudo.is_some() || c.node.is_some_and(|n| !anc.contains(&n))) {
                    continue;
                }
                path.push(i);
                if own || walk(c, node, pseudo, anc, path) {
                    return true;
                }
                path.pop();
            }
            false
        }
        let start = path.iter().fold(&self.root, |b, &i| &b.children[i]);
        walk(start, node, pseudo, &ancestors, &mut path).then_some(path)
    }

    pub(crate) fn anchor_box(&self, doc: &rabbithole_dom::Document, key: crate::AnchorKey) -> Option<&LayoutBox> {
        Some(self.anchor_path(doc, key)?.into_iter().fold(&self.root, |b, i| &b.children[i]))
    }

    pub(crate) fn anchor_box_mut(&mut self, doc: &rabbithole_dom::Document, key: crate::AnchorKey) -> Option<&mut LayoutBox> {
        let path = self.anchor_path(doc, key)?;
        Some(path.into_iter().fold(&mut self.root, |b, i| &mut b.children[i]))
    }

    pub(crate) fn anchor_box_and_coordinates(&self, doc: &rabbithole_dom::Document, key: crate::AnchorKey) -> Option<(&LayoutBox, Option<Matrix>)> {
        let path = self.anchor_path(doc, key)?;
        let mut b = &self.root;
        let mut coordinates = None;
        for index in path {
            coordinates = b.child_coordinates(coordinates);
            b = &b.children[index];
            if b.is_top_layer_root() {
                coordinates = None;
            }
        }
        Some((b, coordinates))
    }

    /// The border box of an anchor, in document coordinates.
    pub(crate) fn anchor_rect(&self, doc: &rabbithole_dom::Document, key: crate::AnchorKey) -> Option<Rect> {
        self.anchor_box_and_coordinates(doc, key)
            .map(|(b, coordinates)| physical_rect(coordinates, b.rect))
            .or_else(|| key.1.is_none().then(|| self.inline_rect_in(doc, key.0, true)).flatten())
    }

    pub fn box_of_mut(&mut self, doc: &rabbithole_dom::Document, node: NodeId) -> Option<&mut LayoutBox> {
        self.scroll_backgrounds.take();
        let path = self.box_path(doc, node)?;
        let mut b = &mut self.root;
        for i in path {
            b = &mut b.children[i];
        }
        Some(b)
    }

    /// Scroll the contents of the scroll container generated by `node` to
    /// `offset` by translating them (no layout). Returns false when the
    /// box is not a laid out scroll container.
    pub fn set_scroll_offset(&mut self, doc: &rabbithole_dom::Document, node: NodeId, offset: (f32, f32)) -> bool {
        let Some(b) = self.box_of_mut(doc, node) else { return false };
        if !b.scroll_container {
            return false;
        }
        crate::block::extend_to_scrolling_area(b, offset);
        let (ox, oy) = b.clamp_scroll_offset(offset);
        let (dx, dy) = (b.scroll_offset.0 - ox, b.scroll_offset.1 - oy);
        crate::block::scroll_contents(b, dx, dy);
        b.scroll_offset = (ox, oy);
        true
    }

    /// Deepest element box containing the point (document coordinates).
    /// Fixed boxes are tested at their layout position (scroll 0).
    pub fn node_at(&self, x: f32, y: f32) -> Option<NodeId> {
        let mut h = Hit {
            page_scroll: (0.0, 0.0),
            skip_fixed: false,
            viewport: self.viewport,
        };
        h.hit(&self.root, x, y)
    }

    /// Hit test with `(x, y)` in *viewport* coordinates: fixed boxes are
    /// tested first (they do not scroll), then the document at
    /// `(x + scroll_x, y + scroll_y)`.
    pub fn node_at_with_scroll(&self, x: f32, y: f32, page_scroll: (f32, f32)) -> Option<NodeId> {
        let mut fixed = self.fixed_boxes();
        // Later fixed boxes / higher z-index are on top.
        fixed.sort_by_key(|b| b.style.z_index.unwrap_or(0));
        let mut h = Hit {
            page_scroll,
            skip_fixed: false,
            viewport: self.viewport,
        };
        for b in fixed.iter().rev() {
            if let Some(n) = h.hit(b, x, y) {
                return Some(n);
            }
        }
        h.skip_fixed = true;
        h.hit(&self.root, x + page_scroll.0, y + page_scroll.1)
    }

    /// Innermost user-scrollable box containing the point (document
    /// coordinates) whose content exceeds its padding box.
    pub fn scroll_container_at(&self, x: f32, y: f32) -> Option<ScrollInfo> {
        self.scroll_container_at_view((x, y), (x, y))
    }

    /// Like [`Self::scroll_container_at`], for a point given both in
    /// document coordinates (`doc`) and in viewport coordinates (`view`):
    /// boxes inside a fixed box are laid out in the viewport, so they are
    /// tested against `view`, which does not move when the page scrolls.
    pub fn scroll_container_at_view(&self, doc: (f32, f32), view: (f32, f32)) -> Option<ScrollInfo> {
        fn walk(b: &LayoutBox, p: (f32, f32), view: (f32, f32), coordinates: Option<Matrix>) -> Option<ScrollInfo> {
            let (x, y) = if b.fixed { view } else { p };
            if b.overflow_contains(x, y) {
                let child = b.child_coordinates(coordinates);
                let point = match b.wm_transform {
                    Some(m) => map_point(invert_matrix(m)?, x, y),
                    None => (x, y),
                };
                for c in b.children.iter().rev() {
                    if let Some(s) = walk(c, point, view, child) {
                        return Some(s);
                    }
                }
            }
            if b.scroll_container && b.border_contains(x, y) {
                return b.user_scroll_info(b.node?, (true, true), coordinates);
            }
            None
        }
        walk(&self.root, doc, view, None)
    }

    /// The scroller `node` generates, if the user can scroll it along one of
    /// `axes`. (What is under a point is for the display list to say, in
    /// paint order.)
    pub fn user_scroller(&self, document: &rabbithole_dom::Document, node: NodeId, axes: (bool, bool)) -> Option<ScrollInfo> {
        let (b, coordinates) = self.box_and_coordinates(document, node)?;
        b.user_scroll_info(node, axes, coordinates)
    }

    /// Human readable dump for debugging (`rabbithole dump --layout`).
    pub fn dump(&self) -> String {
        let mut s = String::new();
        s.push_str(&format!("document {:.0}x{:.0}\n", self.width, self.height));
        self.root.dump_into(0, &mut s);
        s
    }
}

/// Styles that change in `color` alone (see [`LayoutTree::recolor`]).
pub struct Recolor {
    /// The new style for each old one.
    styles: FxHashMap<*const ComputedStyle, Rc<ComputedStyle>>,
    /// The elements, with the style each had.
    nodes: FxHashMap<NodeId, Rc<ComputedStyle>>,
    /// The colors, before and after, of the `::marker`s that change (all elements have a style for it).
    markers: FxHashMap<NodeId, (Color, Color)>,
    /// The style anonymous boxes had and get in a box that had this one (kept: its address is the key).
    anonymous: std::cell::RefCell<FxHashMap<(*const ComputedStyle, std::mem::Discriminant<rabbithole_style::Display>), [Rc<ComputedStyle>; 3]>>,
}

impl Recolor {
    pub fn new(styles: FxHashMap<*const ComputedStyle, Rc<ComputedStyle>>, nodes: FxHashMap<NodeId, Rc<ComputedStyle>>, markers: FxHashMap<NodeId, (Color, Color)>) -> Self {
        Self { styles, nodes, markers, anonymous: Default::default() }
    }

    /// The new style of an anonymous box in one that had `old` and gets `new`. None: it is not simply that of its parent.
    fn anonymous(&self, style: &Rc<ComputedStyle>, old: &Rc<ComputedStyle>, new: &Rc<ComputedStyle>) -> Option<Rc<ComputedStyle>> {
        let mut known = self.anonymous.borrow_mut();
        let [_, had, get] = known.entry((Rc::as_ptr(old), std::mem::discriminant(&style.display))).or_insert_with(|| {
            let inherited = |from: &ComputedStyle| { let mut s = ComputedStyle::inherit_from(from); s.display = style.display; Rc::new(s) };
            [old.clone(), inherited(old), inherited(new)]
        });
        // (Boxes that share theirs are compared once.)
        if !Rc::ptr_eq(had, style) {
            if **had != **style { return None; }
            *had = style.clone();
        }
        Some(get.clone())
    }

    fn new_style(&self, old: &Rc<ComputedStyle>) -> Option<&Rc<ComputedStyle>> {
        self.styles.get(&Rc::as_ptr(old))
    }

    /// Replace `style`, of something that `node` draws. False: it is one made from the element's.
    fn swap(&self, style: &mut Rc<ComputedStyle>, node: Option<NodeId>, write: bool) -> bool {
        match self.new_style(style) {
            Some(new) => { if write { *style = new.clone(); } true }
            None => !node.is_some_and(|n| self.nodes.contains_key(&n)),
        }
    }
}

impl LayoutBox {
    /// `around`: the old and new style of the box an anonymous one takes its style from, if they changed.
    fn recolor(&mut self, doc: &rabbithole_dom::Document, to: &Recolor, around: Option<(&Rc<ComputedStyle>, &Rc<ComputedStyle>)>, top: bool, write: bool) -> bool {
        let own = self.node.and_then(|n| to.nodes.get(&n));
        // (What is in an element that keeps its color does too.)
        if self.node.is_some() && own.is_none() && !top { return true; }
        if own.is_some() && (self.gutter.is_some() || self.pseudo.is_some() || self.table_paint.is_some() || self.col_rules.is_some())
            || self.wm_wrapper || self.wm_background.is_some() || self.inline_overflow.as_ref().is_some_and(|o| o.marker.is_some()) {
            return false;
        }
        let was = self.style.clone();
        if self.node.is_none() && !to.styles.contains_key(&Rc::as_ptr(&self.style)) {
            // An anonymous box.
            if let Some((old, new)) = around.filter(|(old, _)| old.color == self.style.color) {
                let Some(made) = to.anonymous(&self.style, old, new) else { return false };
                if write { self.style = made; }
            }
        } else if !to.swap(&mut self.style, self.node, write) {
            return false;
        }
        if let Some(built) = &mut self.built_from {
            if !to.swap(built, None, write) { return false; }
        }
        if let (Some(marker), Some((old, new))) = (&mut self.marker, self.node.and_then(|n| to.markers.get(&n))) {
            // (That of a picture has the element's color, and shows none.)
            if marker.color != *old && !marker.text.is_empty() { return false; }
            if write { marker.color = *new; }
        }
        for item in &mut self.items {
            let fine = match item {
                InlineItem::Text { style, elem, .. } => to.swap(style, *elem, write),
                InlineItem::Open { node, style } => to.swap(style, *node, write),
                _ => true,
            };
            if !fine { return false; }
        }
        for f in self.lines.iter_mut().flat_map(|l| &mut l.fragments) {
            match &mut f.kind {
                FragmentKind::Text { src, color, decoration_info, stroke, emphasis, .. } => {
                    // (Generated text says only which element it is in.)
                    let text = text_src(*src);
                    let owner = match text { Some(t) => doc.flat_parent(t), None => f.node };
                    let Some(old) = owner.and_then(|n| to.nodes.get(&n)) else { continue };
                    if text.is_none() || decoration_info.is_some() || stroke.is_some() || emphasis.is_some() || *color != old.text_fill_color.unwrap_or(old.color) { return false; }
                    if write { if let Some(new) = to.new_style(old) { *color = new.text_fill_color.unwrap_or(new.color); } }
                }
                FragmentKind::InlineBox { style, .. } => if !to.swap(style, f.node, write) { return false; },
                FragmentKind::Box(_) => {}
            }
        }
        let below = if self.node.is_none() { around } else { to.new_style(&was).map(|new| (&was, new)) };
        self.children.iter_mut().all(|c| c.recolor(doc, to, below, false, write))
    }
}

/// Invert an affine matrix (returns None when singular).
pub fn invert_matrix(m: Matrix) -> Option<Matrix> {
    let det = m[0] * m[3] - m[1] * m[2];
    if det.abs() < 1e-9 {
        return None;
    }
    let inv_det = 1.0 / det;
    let a = m[3] * inv_det;
    let b = -m[1] * inv_det;
    let c = -m[2] * inv_det;
    let d = m[0] * inv_det;
    let e = -(a * m[4] + c * m[5]);
    let f = -(b * m[4] + d * m[5]);
    Some([a, b, c, d, e, f])
}

/// Apply a matrix to a point.
pub fn map_point(m: Matrix, x: f32, y: f32) -> (f32, f32) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

struct Hit {
    page_scroll: (f32, f32),
    skip_fixed: bool,
    viewport: (f32, f32),
}

impl Hit {
    fn hit(&mut self, b: &LayoutBox, x: f32, y: f32) -> Option<NodeId> {
        if b.is_fully_collapsed_table_cell() {
            return None;
        }
        if b.fixed && self.skip_fixed && b.flow == Flow::Absolute {
            // Tested separately in viewport coordinates.
            return None;
        }
        // Map the point into the box's local space when it is transformed.
        let (x, y) = match b.transform_matrix() {
            Some(m) => {
                let inv = invert_matrix(m)?;
                map_point(inv, x, y)
            }
            None => (x, y),
        };
        // Sticky boxes are displaced at paint time; undo that displacement.
        let (x, y) = if b.style.position == Position::Sticky {
            let scrollport = Rect::new(self.page_scroll.0, self.page_scroll.1, self.viewport.0, self.viewport.1);
            // The containing block is unknown here; use the document.
            let cb = Rect::new(f32::MIN / 4.0, f32::MIN / 4.0, f32::MAX / 2.0, f32::MAX / 2.0);
            let (dx, dy) = b.sticky_offset(scrollport, cb);
            (x - dx, y - dy)
        } else {
            (x, y)
        };
        let transparent = b.style.pointer_events == PointerEvents::None;
        let own = || if !transparent && b.border_contains(x, y) { b.node } else { None };
        if !b.overflow_contains(x, y) {
            return own();
        }
        // Absolutely positioned descendants are painted last → tested first.
        let mut found = None;
        b.for_each_abs_child(&mut |abs| {
            if found.is_none() {
                found = self.hit(abs, x, y);
            }
        });
        if found.is_some() {
            return found;
        }
        if b.formatting == Formatting::Inline {
            for line in b.lines.iter().rev() {
                for f in line.fragments.iter().rev() {
                    if !f.rect.contains(x, y) {
                        continue;
                    }
                    match &f.kind {
                        FragmentKind::Box(i) => {
                            if let Some(n) = self.hit(&b.children[*i], x, y) {
                                return Some(n);
                            }
                        }
                        FragmentKind::InlineBox { style, left_edge, right_edge } => {
                            let radii = crate::background::inline_radii(style, f.rect, *left_edge, *right_edge);
                            if f.node.is_some() && !transparent && crate::background::inside_border(style, f.rect, radii, x, y) {
                                return f.node;
                            }
                        }
                        _ => {
                            if f.node.is_some() && !transparent {
                                return f.node;
                            }
                        }
                    }
                }
            }
            for c in b.children.iter().rev().filter(|c| c.flow.is_float()) {
                if let Some(n) = self.hit(c, x, y) {
                    return Some(n);
                }
            }
        } else {
            for c in b.children.iter().rev().filter(|c| c.flow != Flow::Absolute) {
                if let Some(n) = self.hit(c, x, y) {
                    return Some(n);
                }
            }
        }
        own()
    }
}

pub fn layout_document(ctx: &LayoutContext) -> LayoutTree {
    let mut layouter = crate::block::Layouter::new(ctx);
    layouter.layout_document()
}

// Only the linear part of the writing-mode mapping applies to a displacement.
pub(crate) fn physical_vector(coordinates: Option<Matrix>, (dx, dy): (f32, f32)) -> (f32, f32) {
    match coordinates {
        Some(m) => (m[0] * dx + m[2] * dy, m[1] * dx + m[3] * dy),
        None => (dx, dy),
    }
}

pub(crate) fn physical_rect(coordinates: Option<Matrix>, rect: Rect) -> Rect {
    coordinates.map_or(rect, |matrix| rabbithole_gfx::path::transform_rect_bounds(&matrix, rect))
}

/// The flat-tree ancestors of `node`, nearest first.
pub(crate) fn flat_ancestors(doc: &rabbithole_dom::Document, node: NodeId) -> Vec<NodeId> {
    std::iter::successors(doc.flat_parent(node), |&n| doc.flat_parent(n)).collect()
}

/// Add the line fragments of `b`, and of the boxes below it that `enter`
/// accepts, to the rectangles of their elements.
fn index_lines(b: &LayoutBox, container: Option<NodeId>, coordinates: Option<Matrix>, doc: &rabbithole_dom::Document, enter: &dyn Fn(&LayoutBox) -> bool, out: &mut std::collections::HashMap<NodeId, Rect>) {
    let coordinates = if b.is_top_layer_root() { None } else { coordinates };
    let container = b.node.or(container);
    for line in &b.lines {
        for f in &line.fragments {
            if f.rect.w <= 0.0 && f.rect.h <= 0.0 {
                continue;
            }
            let n = match &f.kind {
                FragmentKind::Box(i) => b.children.get(*i).and_then(|c| c.node).or(f.node),
                _ => f.node,
            };
            let rect = physical_rect(coordinates, f.rect);
            let mut cur = n;
            let mut guard = 0;
            while let Some(n) = cur {
                if Some(n) == container || guard > 64 {
                    break;
                }
                out.entry(n).and_modify(|e| *e = e.union(&rect)).or_insert(rect);
                cur = doc.flat_parent(n);
                guard += 1;
            }
        }
    }
    for (n, r) in b.empty_inline_points() {
        out.entry(n).or_insert_with(|| physical_rect(coordinates, r));
    }
    let coordinates = b.child_coordinates(coordinates);
    for c in b.children.iter().filter(|c| enter(c)) {
        index_lines(c, container, coordinates, doc, enter, out);
    }
}
