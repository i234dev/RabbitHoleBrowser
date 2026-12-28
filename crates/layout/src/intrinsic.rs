//! Min-content / max-content width computation (for shrink-to-fit sizing).

use crate::block::{horizontal_extras, Layouter};
use crate::inline::{inline_edge, item_style, Piece};
use crate::tree::{BoxKind, Flow, Formatting, LayoutBox};
use rabbithole_style::{BoxSizing, Clear, Length};

/// A calc-size() is sized as its innermost basis. The math representation
/// alone does not make a replaced element's min-content contribution zero.
pub(crate) fn compressible_width(width: Length) -> bool {
    use rabbithole_style::{CalcSizeBasis, MathNode};
    let Some(node) = rabbithole_style::calc_size_of(width) else { return width.has_percent() };
    let mut basis = &*node;
    while let MathNode::CalcSize(c) = basis {
        match &c.0 {
            CalcSizeBasis::Nested(n) => basis = n,
            CalcSizeBasis::Length(l) => return l.has_keywords(),
            CalcSizeBasis::Keyword("stretch") => return true,
            _ => return false,
        }
    }
    false
}

#[derive(Default)]
struct FloatWidths {
    left: f32,
    right: f32,
    widest: f32,
}

impl FloatWidths {
    fn add(&mut self, flow: Flow, clear: Clear, width: f32) {
        let clears_left = matches!(clear, Clear::Left | Clear::Both) && self.left > 0.0;
        let clears_right = matches!(clear, Clear::Right | Clear::Both) && self.right > 0.0;
        if clears_left || clears_right {
            self.widest = self.max_width();
            if clears_left {
                self.left = 0.0;
            }
            if clears_right {
                self.right = 0.0;
            }
        }
        if flow == Flow::FloatRight {
            self.right += width;
        } else {
            self.left += width;
        }
    }

    fn max_width(&self) -> f32 {
        self.widest.max(self.left + self.right)
    }
}

/// A length for intrinsic contributions: percentages resolve against zero
/// (`calc(10% + 100px)` counts 100px).
fn px(l: Length) -> f32 {
    match l {
        Length::Px(v) => v,
        Length::Calc(..) | Length::Math(_) => l.resolve(0.0).unwrap_or(0.0),
        _ => 0.0,
    }
}

/// Horizontal margins + padding + border in px (percentages count as 0).
pub(crate) fn extras_px(style: &rabbithole_style::ComputedStyle) -> f32 {
    px(style.margin.left) + px(style.margin.right) + horizontal_extras(style, 0.0)
}

impl<'a> Layouter<'a> {
    /// `contain-intrinsic-width` (or `-height`) of `b` in its layout
    /// space: the last remembered size when the axis has `auto`, the box
    /// skips its contents and a size is recorded (CSS Sizing 4 §6.3), else
    /// the specified length.
    pub(crate) fn contain_intrinsic(&self, b: &LayoutBox, style: &rabbithole_style::ComputedStyle, width: bool) -> Option<f32> {
        let (v, auto) = if width { (style.contain_intrinsic_width, style.contain_intrinsic_width_auto) } else { (style.contain_intrinsic_height, style.contain_intrinsic_height_auto) };
        if !auto || !style.content_visibility_hidden || self.ctx.doc.remembered_sizes.is_empty() {
            return v;
        }
        let Some(&(rw, rh)) = b.node.and_then(|n| self.ctx.doc.remembered_sizes.get(&n)) else { return v };
        // (The map is physical; a transposed space has them swapped.)
        let physical_width = width != style.layout_transposed;
        (if physical_width { rw } else { rh }).or(v)
    }

    /// [`Self::intrinsic`] of a box whose containing block has the content
    /// height `cb_h` (for percentage heights of replaced descendants).
    pub(crate) fn intrinsic_in(&mut self, b: &mut LayoutBox, cb_h: Option<f32>) -> (f32, f32) {
        let saved = std::mem::replace(&mut self.intrinsic_cb_h, cb_h);
        let saved_used = std::mem::replace(&mut self.intrinsic_cb_used, false);
        let r = self.intrinsic(b);
        self.intrinsic_cb_h = saved;
        self.intrinsic_cb_used = saved_used;
        r
    }

    /// (min-content, max-content) widths of the box's content area.
    pub(crate) fn intrinsic(&mut self, b: &mut LayoutBox) -> (f32, f32) {
        let layouts = self.layouts;
        let sizes = self.intrinsic_sizes(b);
        self.forget_disturbed(b, layouts);
        sizes
    }

    /// Some contents can only be measured by laying them out, where they
    /// are: then those of `b` are not any more as its last layout left them.
    fn forget_disturbed(&self, b: &mut LayoutBox, layouts: u64) {
        if self.layouts != layouts {
            b.layout_cache = None;
            b.contents_fp.set(None);
        }
    }

    fn intrinsic_sizes(&mut self, b: &mut LayoutBox) -> (f32, f32) {
        let _probe = self.grid_publication.probe();
        let forced_h = self.intrinsic_forced_h.take();
        let cb_w = self.intrinsic_cb_w.take();
        // A grid container whose automatic repetitions count percentage
        // min/max sizes of its containing block (Grid2 §7.2.3.2).
        let pct = |l: Length| l.has_percent();
        let repeat_pct = b.formatting == Formatting::Grid
            && (pct(b.style.min_width) || pct(b.style.max_width) || pct(b.style.min_height) || pct(b.style.max_height))
            && b.style.grid_template_columns.iter().chain(b.style.grid_template_rows.iter()).any(|t| matches!(t, rabbithole_style::TrackListItem::Repeat { count: None, .. }));
        let flex_limit_pct = b.formatting == Formatting::Flex
            && crate::flex::wraps_columns(&b.style)
            && (pct(b.style.min_height) || pct(b.style.max_height));
        let table_available = cb_w.filter(|_| b.formatting == Formatting::Table && b.style.width.is_auto());
        // (Few tables look at the width around them.)
        if forced_h.is_none() && !repeat_pct && !flex_limit_pct && (table_available.is_none() || !b.width_from_outside) {
            if let Some(c) = b.intrinsic_cache {
                return c;
            }
        }
        if b.wm_wrapper {
            let r = self.wm_wrapper_intrinsic(b);
            b.intrinsic_cache = Some(r);
            return r;
        }
        if b.formatting == Formatting::Table && b.style.border_collapse {
            self.resolve_collapsed_borders(b);
        }
        let style = b.style.clone();
        let table_available = table_available.map(|width| {
            (width - horizontal_extras(&style, width)
                - style.margin.left.resolve_or_zero(width) - style.margin.right.resolve_or_zero(width)).max(0.0)
        });
        let pb = horizontal_extras(&style, 0.0);
        let adj = |v: f32| if style.box_sizing == BoxSizing::BorderBox { (v - pb).max(0.0) } else { v };
        // The box's own definite content height, against which its
        // contents resolve percentage heights (CSS Sizing §5.2.1).
        let outer_h = self.intrinsic_cb_h;
        let pb_v = crate::block::vertical_extras(&style);
        let adj_v = |v: f32| if style.box_sizing == BoxSizing::BorderBox { (v - pb_v).max(0.0) } else { v.max(0.0) };
        // A replaced box's percentage height contributes through auto-height
        // blocks as if against the nearest definite height (the tests of
        // CSS Sizing 3 §5.2.1 shrink-wrap such a float to its ratio width).
        let in_float = self.intrinsic_in_float || b.flow.is_float();
        let passes_height = in_float || self.quirks;
        let passthrough = forced_h.is_none()
            && passes_height
            && style.aspect_ratio().is_none()
            && outer_h.is_some()
            && style.height.is_auto()
            && matches!(b.kind, BoxKind::Block | BoxKind::InlineBlock)
            && matches!(b.formatting, Formatting::Block | Formatting::Inline)
            && !b.wm_wrapper;
        let own_h = forced_h.or_else(|| match style.height {
            // (Anonymous blocks are skipped: their contents resolve
            // against the containing block.)
            _ if b.kind == BoxKind::AnonymousBlock || passthrough => outer_h,
            Length::Px(v) => Some(adj_v(v)),
            l if l.has_percent() => l.resolve_definite(outer_h).map(adj_v),
            _ => None,
        });
        // Whether this result depends on the containing block's height.
        let mut reads_outer = forced_h.is_some() || repeat_pct || flex_limit_pct;
        let saved_cb = std::mem::replace(&mut self.intrinsic_cb_h, own_h);
        let saved_in_float = std::mem::replace(&mut self.intrinsic_in_float, in_float);
        let saved_used = std::mem::replace(&mut self.intrinsic_cb_used, false);
        let saved_repeat = repeat_pct.then(|| std::mem::replace(&mut self.repeat_cb, (cb_w, outer_h)));
        // The contents' sizes a `min-width: min-content | max-content` floors the
        // contributions at, even above a `max-width` (CSS Sizing 3 §5.1: min wins).
        let mut kw_floor: Option<(f32, f32)> = None;
        let mut result = if b.formatting == Formatting::Table {
            // A table is never narrower than its columns.
            let (min, max) = self.table_intrinsic(b, table_available);
            match style.width {
                Length::Px(w) => {
                    let w = adj(w).max(min);
                    (w, w)
                }
                _ => (min, max),
            }
        } else if let Length::Px(w) = style.width {
            let w = adj(w);
            // An intrinsic minimum width contributes the contents' sizes
            // (`fit-content` as min-content / max-content).
            let kw_min = style.min_width.is_intrinsic() || rabbithole_style::is_fit_content_fn(style.min_width);
            let fit_max = fit_content_fixed(style.max_width);
            if fit_max.is_some() && !kw_min && b.kind != BoxKind::Image && b.formatting != Formatting::Table {
                // `max-width: fit-content(..)` clamps to the contents' range;
                // a percentage argument is cyclic and acts as max-content.
                let (cmin, cmax) = self.intrinsic_contents(b, outer_h);
                let m = match fit_max {
                    Some(Some(a)) => cmax.min(adj(a).max(cmin)),
                    _ => cmax,
                };
                (w.min(m), w.min(m))
            } else if matches!(style.max_width, Length::MinContent | Length::MaxContent | Length::FitContent) && !kw_min && b.kind != BoxKind::Image && b.formatting != Formatting::Table {
                // `max-width: min-content` / `max-content` cap the box at
                // the contents' size (the shrink-to-fit of a float around it);
                // `fit-content` caps each contribution at its own.
                let (cmin, cmax) = self.intrinsic_contents(b, outer_h);
                match style.max_width {
                    Length::MinContent => (w.min(cmin), w.min(cmin)),
                    Length::MaxContent => (w.min(cmax), w.min(cmax)),
                    _ => (w.min(cmin), w.min(cmax)),
                }
            } else if kw_min && b.kind != BoxKind::Image && b.formatting != Formatting::Table {
                let (cmin, cmax) = self.intrinsic_contents(b, outer_h);
                let (lo, hi) = match style.min_width {
                    Length::MinContent => (cmin, cmin),
                    Length::MaxContent => (cmax, cmax),
                    // `fit-content(<length>)` is that length clamped to the
                    // contents' range, in both contributions.
                    m => match fit_content_fixed(m) {
                        Some(Some(a)) => {
                            let v = cmax.min(adj(a).max(cmin));
                            (v, v)
                        }
                        _ => (cmin, cmax),
                    },
                };
                kw_floor = Some((lo, hi));
                (w.max(lo), w.max(hi))
            } else if b.kind == BoxKind::Image && compressible_width(style.max_width) && !kw_min && !style.writing_mode.is_vertical() {
                // A replaced element with a percentage maximum is compressible
                // whatever its width: `width: 250px; max-width: 100%`
                // (CSS Sizing 3 §5.2.2).
                (0.0, w)
            } else {
                (w, w)
            }
        } else if (style.contain_size || style.container_size || ((style.contain_inline_size || style.container_inline) && style.writing_mode.is_vertical() == style.layout_transposed))
            && size_containment_applies(&style)
            && b.kind != BoxKind::Image
        {
            let cis_w = self.contain_intrinsic(b, &style, true);
            let w = cis_w.unwrap_or(0.0);
            if style.multicol && cis_w.is_none() {
                // Columns of nothing: their widths and gaps still count.
                crate::multicol::intrinsic(&style, (0.0, 0.0), false)
            } else if b.formatting == Formatting::Grid && cis_w.is_none() {
                // The explicit tracks of an empty grid still have a size.
                let children = std::mem::take(&mut b.children);
                let empty = self.intrinsic_contents(b, outer_h);
                b.children = children;
                empty
            } else {
                (w, w)
            }
        } else if b.kind == BoxKind::Image {
            let pct = style.height.has_percent() || style.max_height.has_percent() || style.min_height.has_percent();
            reads_outer |= pct;
            // A ratio without any natural or specified size contributes
            // nothing (CSS Sizing 3 §5.2.1).
            let sizeless = b.ratio_only && style.width.is_auto() && style.height.is_auto() && forced_h.is_none()
                && !(style.contain_size || style.container_size || style.contain_inline_size || style.container_inline);
            let (w, _) = match forced_h {
                // A stretched image's width follows its ratio.
                Some(h) if style.width.is_auto() => match crate::flex::item_ratio(b) {
                    Some(r) => (h * r, h),
                    None => self.replaced_size(b, None, None, pb),
                },
                _ if sizeless => (0.0, 0.0),
                _ => self.replaced_size(b, None, if pct { outer_h } else { None }, pb),
            };
            // A percentage width makes a replaced element compressible: no
            // min-content contribution (CSS Sizing 3 §5.2.2).
            // (Not for a vertical one, whose width is its block size.)
            // (An intrinsic min-width, the element's own content size, stays.)
            if (compressible_width(style.width) || compressible_width(style.max_width)) && !style.writing_mode.is_vertical() && !style.min_width.is_intrinsic() {
                (0.0, w)
            } else {
                (w, w)
            }
        } else if rabbithole_style::is_calc_size(style.width) && b.kind != BoxKind::Image && b.formatting != Formatting::Table && {
            // (Not when it depends on a percentage of the containing block.)
            let w = |base: f32| rabbithole_style::resolve_calc_size(style.width, Some(base), Some(0.0));
            w(0.0) == w(1000.0)
        } {
            // `width: calc-size(<basis>, ...)` contributes the expression
            // with the basis' contribution (in the box-sizing box) as `size`.
            let (cmin, cmax) = self.intrinsic_contents(b, outer_h);
            let kw = match rabbithole_style::calc_size_of(style.width).as_deref() {
                Some(rabbithole_style::MathNode::CalcSize(c)) => crate::block::innermost_keyword(&c.0),
                _ => None,
            };
            let extra = if style.box_sizing == BoxSizing::BorderBox { pb } else { 0.0 };
            let at = |c: f32| rabbithole_style::resolve_calc_size(style.width, None, Some(c + extra)).map_or(c, |v| adj(v.max(0.0)));
            match kw {
                Some("min-content") => (at(cmin), at(cmin)),
                Some("max-content") => (at(cmax), at(cmax)),
                _ => (at(cmin), at(cmax)),
            }
        } else if matches!(style.width, Length::MinContent | Length::MaxContent) && b.kind != BoxKind::Image && b.formatting != Formatting::Table {
            // An intrinsic keyword width contributes that size to both
            // contributions (CSS Sizing 3 §5.1).
            let (cmin, cmax) = self.intrinsic_contents(b, outer_h);
            let mut w = if style.width == Length::MinContent { cmin } else { cmax.max(cmin) };
            // A definite height transfers through `aspect-ratio` instead.
            if let (Some(ratio), Some(h)) = (style.aspect_ratio(), own_h) {
                reads_outer |= style.height.has_percent() || style.min_height.has_percent() || style.max_height.has_percent();
                let h_min = style.min_height.resolve_definite(outer_h).map(adj_v).unwrap_or(0.0);
                let h_max = style.max_height.resolve_definite(outer_h).map(adj_v).unwrap_or(f32::INFINITY).max(h_min);
                let h = h.clamp(h_min, h_max);
                let t = if style.box_sizing == BoxSizing::BorderBox && !style.aspect_ratio_auto { ((h + pb_v) * ratio - pb).max(0.0) } else { h * ratio };
                w = if style.min_width.is_auto() { t.max(cmin) } else { t };
            }
            (w, w)
        } else if let (Some(Some(a)), true) = (fit_content_fixed(style.width), b.kind != BoxKind::Image) {
            // `width: fit-content(<length>)` contributes its clamped size
            // (a percentage argument is cyclic: the width acts as auto).
            let (cmin, cmax) = self.intrinsic_contents(b, outer_h);
            let w = cmax.min(adj(a).max(cmin));
            (w, w)
        } else if let (Some(ratio), true) = (style.aspect_ratio(), b.kind != BoxKind::Image && (style.width.is_auto()
            // (A percentage of the width being measured acts as `auto`, CSS Sizing 3 §5.2.1.)
            || own_h.is_some() && (compressible_width(style.width) || rabbithole_style::is_stretch(style.width)) && !self.compressible(b)))
        {
            // A definite height (clamped by min/max-height) transfers
            // through `aspect-ratio`; the contents still set a minimum.
            // Without one, min/max-height transfer as limits.
            reads_outer |= style.height.has_percent() || style.min_height.has_percent() || style.max_height.has_percent();
            let to_w = |h: f32| if style.box_sizing == BoxSizing::BorderBox && !style.aspect_ratio_auto { ((h + pb_v) * ratio - pb).max(0.0) } else { h * ratio };
            let h_min = style.min_height.resolve_definite(outer_h).map(adj_v).unwrap_or(0.0);
            let h_max = style.max_height.resolve_definite(outer_h).map(adj_v).unwrap_or(f32::INFINITY).max(h_min);
            let (cmin, cmax) = self.intrinsic_contents(b, outer_h);
            match own_h {
                Some(h) => {
                    let w = to_w(h.clamp(h_min, h_max)).max(cmin);
                    (w, w)
                }
                None => {
                    let (lo, hi) = (if h_min > 0.0 { to_w(h_min) } else { 0.0 }, if h_max.is_finite() { to_w(h_max) } else { f32::INFINITY });
                    (cmin.min(hi).max(lo), cmax.min(hi).max(lo))
                }
            }
        } else {
            let contents = self.intrinsic_contents(b, outer_h);
            match style.min_width {
                Length::MinContent if b.kind != BoxKind::Image && b.formatting != Formatting::Table => kw_floor = Some((contents.0, contents.0)),
                Length::MaxContent if b.kind != BoxKind::Image && b.formatting != Formatting::Table => kw_floor = Some((contents.1, contents.1)),
                _ => {}
            }
            // Fields with a percentage width are compressible too (CSS Sizing 3
            // §5.2.2; as in browsers, a percentage maximum does not count).
            if compressible_width(style.width) && !style.writing_mode.is_vertical() && self.compressible(b) {
                (0.0, contents.1)
            } else {
                contents
            }
        };
        let children_read = self.intrinsic_cb_used;
        self.intrinsic_in_float = saved_in_float;
        self.intrinsic_cb_h = saved_cb;
        if let Some(r) = saved_repeat {
            self.repeat_cb = r;
        }
        // Contents that read this box's height depend on the outer height
        // only through a percentage height.
        reads_outer |= children_read && (style.height.has_percent() || b.kind == BoxKind::AnonymousBlock || passthrough);
        self.intrinsic_cb_used = saved_used || reads_outer;
        // A table's own available width does not belong in its intrinsic
        // contribution to other formatting contexts.
        let cacheable = !reads_outer && (table_available.is_none() || !b.width_from_outside);
        result = self.finish_intrinsic(&style, result, adj);
        // `min-width` / `max-width: calc-size(<basis>, ...)` limit the
        // contributions with the contents' sizes as `size`.
        if (rabbithole_style::is_calc_size(style.min_width) || rabbithole_style::is_calc_size(style.max_width))
            && b.kind != BoxKind::Image
            && b.formatting != Formatting::Table
        {
            let (cmin, cmax) = self.intrinsic_contents(b, outer_h);
            let extra = if style.box_sizing == BoxSizing::BorderBox { pb } else { 0.0 };
            let limit = |l: Length| -> Option<(f32, f32)> {
                if !rabbithole_style::calc_size_needs_intrinsic(l, None) {
                    return None;
                }
                let kw = match rabbithole_style::calc_size_of(l).as_deref() {
                    Some(rabbithole_style::MathNode::CalcSize(c)) => crate::block::innermost_keyword(&c.0),
                    _ => return None,
                };
                let at = |c: f32| rabbithole_style::resolve_calc_size(l, None, Some(c + extra)).map(|v| adj(v.max(0.0)));
                match kw {
                    Some("min-content") => Some((at(cmin)?, at(cmin)?)),
                    Some("max-content") => Some((at(cmax)?, at(cmax)?)),
                    _ => Some((at(cmin)?, at(cmax)?)),
                }
            };
            if let Some((lo, hi)) = limit(style.max_width) {
                result = (result.0.min(lo), result.1.min(hi));
            }
            if let Some((lo, hi)) = limit(style.min_width) {
                result = (result.0.max(lo), result.1.max(hi));
            }
        }
        if let Some((lo, hi)) = kw_floor {
            result = (result.0.max(lo), result.1.max(hi));
        }
        if cacheable {
            b.intrinsic_cache = Some(result);
        }
        result
    }

    /// (min, max) of a box's contents by formatting context.
    #[inline]
    pub(crate) fn intrinsic_contents(&mut self, b: &mut LayoutBox, outer_h: Option<f32>) -> (f32, f32) {
        let layouts = self.layouts;
        let sizes = self.intrinsic_contents_sizes(b, outer_h);
        self.forget_disturbed(b, layouts);
        sizes
    }

    fn intrinsic_contents_sizes(&mut self, b: &mut LayoutBox, outer_h: Option<f32>) -> (f32, f32) {
        // A text field is as wide as its `size`, not as its value or its
        // placeholder (HTML §15.5.4).
        if self.control_kind(b) == crate::block::CONTROL_INPUT && b.pseudo.is_none() && !b.style.field_sizing_content() && !b.style.writing_mode.is_vertical() {
            if let Some(node) = b.node.filter(|&n| crate::build::is_text_entry(&crate::build::input_type(self.ctx.doc, n))) {
                let w = crate::build::text_entry_width(self.ctx, node, &b.style);
                return (w, w);
            }
        }
        if b.style.multicol && matches!(b.formatting, Formatting::Inline | Formatting::Block) {
            if let Some(r) = crate::multicol::spanner_intrinsic(self, b) {
                return r;
            }
            let r = self.intrinsic_flow(b, outer_h);
            return crate::multicol::intrinsic(&b.style, r, crate::multicol::has_spanner(b));
        }
        self.intrinsic_flow(b, outer_h)
    }

    #[inline]
    fn intrinsic_flow(&mut self, b: &mut LayoutBox, outer_h: Option<f32>) -> (f32, f32) {
        {
            match b.formatting {
                Formatting::Inline => self.inline_intrinsic(b),
                Formatting::Block | Formatting::TableRow => {
                    let mut min: f32 = 0.0;
                    let mut max: f32 = 0.0;
                    let is_row = b.formatting == Formatting::TableRow;
                    let mut floats = FloatWidths::default();
                    for c in &mut b.children {
                        let is_float = c.flow.is_float();
                        if !(c.is_in_flow() || is_float) {
                            continue;
                        }
                        // A block-level orthogonal flow is laid out in the
                        // definite height of its containing block when
                        // there is one (CSS Writing Modes 4 §7.3.1); such a
                        // result is not cached.
                        let (cmin, mut cmax) = match self.intrinsic_cb_h.filter(|_| c.wm_wrapper) {
                            Some(cb_h) => {
                                self.intrinsic_cb_used = true;
                                self.wm_wrapper_intrinsic_in(c, Some(cb_h))
                            }
                            None => self.intrinsic(c),
                        };
                        // Intrinsic table measurement resolves the outer
                        // halves of its collapsed cell borders.
                        let ex = extras_px(&c.style);
                        if c.style.display == rabbithole_style::Display::TableCaption {
                            // Captions wrap to the table's width: only their
                            // min-content contributes to the container.
                            cmax = cmin;
                        }
                        if is_row {
                            min += cmin + ex;
                            max += cmax + ex;
                            continue;
                        }
                        min = min.max(cmin + ex);
                        if is_float {
                            floats.add(c.flow, c.style.clear, cmax + ex);
                        } else {
                            max = max.max(floats.max_width()).max(cmax + ex);
                            floats = FloatWidths::default();
                        }
                    }
                    (min, max.max(floats.max_width()))
                }
                Formatting::Flex => self.flex_intrinsic(b, outer_h),
                Formatting::Grid => self.grid_intrinsic(b),
                Formatting::Table => {
                    if b.style.border_collapse {
                        self.resolve_collapsed_borders(b);
                    }
                    self.table_intrinsic(b, None)
                }
                Formatting::TableWrapper => {
                    let caption_min = self.table_caption_min_width(b);
                    if let Some(table) = b.children.iter_mut().find(|c| c.formatting == Formatting::Table) {
                        let (min, max) = self.intrinsic(table);
                        let extras = horizontal_extras(&table.style, 0.0);
                        (caption_min.max(min + extras), caption_min.max(max + extras))
                    } else {
                        (caption_min, caption_min)
                    }
                }
                Formatting::None => (0.0, 0.0),
            }
        }
    }

    /// Apply min/max-width to intrinsic sizes.
    fn finish_intrinsic(&self, style: &rabbithole_style::ComputedStyle, mut result: (f32, f32), adj: impl Fn(f32) -> f32) -> (f32, f32) {
        if let Length::Px(m) = style.max_width {
            let m = adj(m);
            result.0 = result.0.min(m);
            result.1 = result.1.min(m);
        }
        if let Length::Px(m) = style.min_width {
            let m = adj(m);
            result.0 = result.0.max(m);
            result.1 = result.1.max(m);
        }
        (result.0.max(0.0), result.1.max(result.0.max(0.0)))
    }

    fn inline_intrinsic(&mut self, b: &mut LayoutBox) -> (f32, f32) {
        self.ensure_pieces(b);
        let pieces = b.pieces.as_deref().unwrap_or_default();
        let cstyle = b.style.clone();
        let container_wraps = cstyle.white_space.wraps();
        let mut min: f32 = 0.0;
        let mut max: f32 = 0.0;
        let mut line: f32 = 0.0;
        let mut run: f32 = 0.0;
        let mut pending_space: f32 = 0.0;
        let mut floats = FloatWidths::default();
        // text-indent widens the first line (percentages resolve against
        // a zero base here, as in browsers).
        let indent = cstyle.text_indent.resolve_or_zero(0.0);
        // `hanging` indents all lines but the first; `each-line` the lines
        // after forced breaks too.
        let (each_line, hanging) = (cstyle.text_indent_flags & 1 != 0, cstyle.text_indent_flags & 2 != 0);
        let soft_indent = if hanging { indent } else { 0.0 };
        let forced_indent = if each_line != hanging { indent } else { 0.0 };
        if !hanging {
            line += indent;
            run += indent;
        }
        // Until the first word or atomic, break opportunities keep the
        // indent with the content that follows.
        let mut lead = true;
        let mut after_shy = false;
        // Hanging width at the end of the last word.
        let mut trail: f32 = 0.0;
        // Preserved `pre-wrap` spaces ending the run: they hang at a soft
        // wrap and do not count for min-content.
        let mut space_trail: f32 = 0.0;
        if let Some(mt) = &b.marker_text {
            if cstyle.list_style_position == rabbithole_style::ListStylePosition::Inside {
                let font = self.font_for(&cstyle);
                let w = self.measurer.width(font, cstyle.font_size, &if b.marker_raw { mt.to_string() } else { format!("{mt} ") });
                line += w;
                run += w;
            }
        }
        for p in pieces {
            match p {
                Piece::Word {
                    text, width, item, break_before,
                } => {
                    let st = item_style(&b.items, &cstyle, *item);
                    // `auto-phrase` keeps its words whole in the intrinsic
                    // sizes (soft hyphens are a fallback for overflow).
                    let wraps = st.white_space.wraps() && !(after_shy && st.word_break == rabbithole_style::WordBreak::AutoPhrase);
                    after_shy = text.ends_with('\u{ad}');
                    let tab;
                    let width = if &**text == "\t" {
                        let st = item_style(&b.items, &cstyle, *item).clone();
                        tab = self.tab_width(&cstyle, &st, line + pending_space - indent);
                        &tab
                    } else {
                        width
                    };
                    // With `overflow-wrap: anywhere` / `word-break: break-word`
                    // the edge of an inline element between two grapheme
                    // clusters is a break opportunity too.
                    let brk = *break_before
                        || wraps
                            && (st.overflow_wrap == rabbithole_style::OverflowWrap::Anywhere || st.word_break == rabbithole_style::WordBreak::BreakWord)
                            && !lead
                            && text.chars().next().is_some_and(|c| !matches!(crate::linebreak::class(c), crate::linebreak::Lb::CM | crate::linebreak::Lb::ZWJ));
                    if brk && wraps && !lead {
                        min = min.max(run - trail - space_trail);
                        run = soft_indent;
                    }
                    // The spaces before a word starting a min-content line
                    // are not part of it (they ended the previous one).
                    let run_space = if run == soft_indent && brk && wraps { 0.0 } else { pending_space };
                    lead = false;
                    if st.white_space == rabbithole_style::WhiteSpace::PreWrap && text.bytes().all(|b| b == b' ' || b == b'\t') {
                        space_trail += width;
                    } else {
                        space_trail = 0.0;
                    }
                    line += pending_space + width;
                    // `overflow-wrap: anywhere` / `word-break: break-word`:
                    // every grapheme cluster may end a line (min-content).
                    // `word-break: break-all` / `line-break: anywhere`: the
                    // word's opportunities (kept whole in the pieces).
                    let rules = crate::inline::line_rules(st);
                    let cut_all = wraps && (rules.word_break == 3 || rules.line_break == 3) && text.chars().nth(1).is_some();
                    if cut_all || wraps && (st.overflow_wrap == rabbithole_style::OverflowWrap::Anywhere || st.word_break == rabbithole_style::WordBreak::BreakWord) && text.chars().nth(1).is_some() {
                        let font = self.font_for(st);
                        let mut first = true;
                        let mut start = 0;
                        let mut points = Vec::new();
                        let mut pi = 0;
                        if cut_all {
                            crate::linebreak::split_points(&rules, text, &mut points);
                        }
                        let mut it = text.char_indices().peekable();
                        while it.next().is_some() {
                            let end = it.peek().map_or(text.len(), |n| n.0);
                            if cut_all {
                                while points.get(pi).is_some_and(|p| *p < end) {
                                    pi += 1;
                                }
                                if end != text.len() && points.get(pi) != Some(&end) {
                                    continue;
                                }
                            } else if it.peek().is_some_and(|n| matches!(crate::linebreak::class(n.1), crate::linebreak::Lb::CM | crate::linebreak::Lb::ZWJ)) {
                                continue;
                            }
                            let cw = self.measurer.width(font, st.font_size, &text[start..end]) + st.letter_spacing * rabbithole_gfx::font::letter_spaced_chars(&text[start..end]) as f32;
                            if first {
                                run += run_space + cw;
                                first = false;
                            } else {
                                min = min.max(run);
                                run = cw;
                            }
                            start = end;
                        }
                        pending_space = 0.0;
                        trail = if cstyle.line_height_tight { 0.0 } else { st.letter_spacing.max(0.0) };
                        continue;
                    }
                    run += run_space + width;
                    pending_space = 0.0;
                    // Other space separators ending a line hang; no
                    // letter-spacing at a line end.
                    trail = if cstyle.line_height_tight { 0.0 } else { st.letter_spacing.max(0.0) } + if text.chars().next_back().is_some_and(crate::linebreak::is_space_separator) && !st.white_space.is_break_spaces() {
                        let font = self.font_for(st);
                        let sep: String = text.chars().rev().take_while(|c| crate::linebreak::is_space_separator(*c)).collect();
                        (self.measurer.width(font, st.font_size, &sep) + st.letter_spacing * rabbithole_gfx::font::letter_spaced_chars(&sep) as f32).min(*width)
                    } else {
                        0.0
                    };
                    continue;
                }
                Piece::Space { width, item } => {
                    let wraps = item_style(&b.items, &cstyle, *item).white_space.wraps();
                    if wraps && !lead {
                        min = min.max(run - trail - space_trail);
                        run = soft_indent;
                    }
                    if line > 0.0 && !lead {
                        pending_space += *width;
                    }
                }
                Piece::Open(i) | Piece::Close(i) => {
                    let s = item_style(&b.items, &cstyle, *i);
                    let right = matches!(p, Piece::Open(_)) == crate::inline::opening_right(s);
                    let (margin, decoration) = inline_edge(s, 0.0, right);
                    let e = margin + decoration;
                    line += e;
                    run += e;
                }
                Piece::Atomic(c, before) => {
                    let child = &mut b.children[*c];
                    let (cmin, cmax) = self.intrinsic(child);
                    let ex = extras_px(&child.style);
                    if container_wraps && *before && !lead {
                        min = min.max(run - trail - space_trail);
                        run = soft_indent;
                    }
                    run += cmin + ex;
                    if container_wraps {
                        min = min.max(run);
                    }
                    line += pending_space + cmax + ex;
                    pending_space = 0.0;
                    lead = false;
                    trail = 0.0;
                    space_trail = 0.0;
                }
                Piece::Float(c) => {
                    // A float narrows the line from the side without joining
                    // the text run. Clearance ends the run of floats on the
                    // cleared side, so those widths no longer add together.
                    let child = &mut b.children[*c];
                    let (cmin, cmax) = self.intrinsic(child);
                    let ex = extras_px(&child.style);
                    min = min.max(cmin + ex);
                    floats.add(child.flow, child.style.clear, (cmax + ex).max(0.0));
                }
                Piece::Abs(_) => {}
                Piece::Gap(w) => {
                    run += w;
                    line += w;
                    trail = 0.0;
                    space_trail = 0.0;
                }
                Piece::Break | Piece::ClearBreak(_) => {
                    lead = false;
                    min = min.max(run - trail - space_trail);
                    run = forced_indent;
                    max = max.max(line - trail + floats.max_width());
                    floats = FloatWidths::default();
                    line = forced_indent;
                    pending_space = 0.0;
                    trail = 0.0;
                }
            }
        }
        min = min.max(run - trail - space_trail);
        max = max.max(line - trail + floats.max_width());
        (min, max)
    }
}

/// Does size containment apply to a box of this style? It has no effect on
/// non-atomic inlines, tables and internal table boxes (CSS Contain 2 §3.1).
pub(crate) fn size_containment_applies(style: &rabbithole_style::ComputedStyle) -> bool {
    use rabbithole_style::Display as D;
    !matches!(style.display, D::Inline | D::Table | D::InlineTable | D::TableCell | D::TableRow | D::TableRowGroup | D::TableHeaderGroup | D::TableFooterGroup | D::TableColumn | D::TableColumnGroup)
}

/// `fit-content(<length-percentage>)`: `Some(Some(px))` for a fixed argument,
/// `Some(None)` for one that depends on a percentage, `None` otherwise.
fn fit_content_fixed(l: Length) -> Option<Option<f32>> {
    let arg = rabbithole_style::fit_content_arg(l)?;
    let (a, b) = (arg.eval(0.0), arg.eval(1000.0));
    Some(if a == b { Some(a.max(0.0)) } else { None })
}
