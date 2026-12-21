//! Resolve named position-area containing blocks from the laid-out anchor
//! border boxes. The ordinary absolute-position algorithm sizes their targets.
use crate::{LayoutContext, tree::LayoutTree};
use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::{Rect, Matrix};
use rabbithole_style::{ComputedStyle, Position, props::anchor::Region};
use std::collections::HashMap;
use rabbithole_style::{Length, WritingMode, Direction, math_node, props::anchor_length::Dimension};

#[derive(Clone,Copy)]
pub(crate) enum Alignment { Start, End, Center, Anchor }

impl Alignment {
    fn flip(self) -> Self {
        match self { Self::Start => Self::End, Self::End => Self::Start, value => value }
    }

    pub fn offset(self, start: f32, end: f32, center: f32, size: f32) -> f32 {
        match self {
            Self::Start => start,
            Self::End => end - size,
            Self::Center => (start + end - size) * 0.5,
            Self::Anchor => (center - size * 0.5).clamp(start,(end-size).max(start)),
        }
    }
}

#[derive(Clone,Copy)]
pub(crate) struct Placement {
    pub area: Rect,
    /// The area as laid out in the document, before any box-space mapping.
    pub physical: Rect,
    pub center: (f32,f32),
    pub align: [Alignment;2],
    /// Where the target's containing block ends up in the document. A box
    /// inside an absolutely positioned container is laid out before the
    /// container is moved to its position: the area follows that later move.
    pub origin: Option<(f32,f32)>,
}

fn interval(region: Region, start: f32, end: f32, a: f32, b: f32) -> (f32,f32,Alignment) {
    match region {
        Region::Before => (start,a.max(start),Alignment::End),
        Region::After => (b,end.max(b),Alignment::Start),
        Region::SpanBefore => (start,b.max(start),Alignment::End),
        Region::SpanAfter => (a,end.max(a),Alignment::Start),
        Region::Center => (a,b,Alignment::Center),
        Region::All => (start,end,Alignment::Anchor),
    }
}

impl Placement {
    fn in_box_space(self, matrix: Option<Matrix>) -> Self {
        let Some(inverse) = matrix.and_then(crate::tree::invert_matrix) else { return self; };
        let axis = |x: f32,y: f32| {
            let (align,direction) = if x.abs() > y.abs() { (self.align[0],x) } else { (self.align[1],y) };
            if direction < 0. { align.flip() } else { align }
        };
        Self {
            physical: self.physical,
            area: rabbithole_gfx::path::transform_rect_bounds(&inverse,self.area),
            center: crate::tree::map_point(inverse,self.center.0,self.center.1),
            align: [axis(inverse[0],inverse[2]),axis(inverse[1],inverse[3])],
            origin: self.origin,
        }
    }
}

/// Follow the containing-block chain, including in-flow block containers
/// along which anchor positions propagate to an outside query.
fn containing_node(ctx: &LayoutContext, node: NodeId, style: &ComputedStyle) -> Option<NodeId> {
    if ctx.doc.top_layer.contains(&node) { return None; }
    let mut parent = ctx.doc.flat_parent(node);
    while let Some(id) = parent {
        if let Some(s) = ctx.styles.get(id) {
            use rabbithole_style::Display;
            let establishes = match style.position {
                Position::Absolute => s.establishes_abs_containing_block(),
                Position::Fixed => s.establishes_fixed_containing_block(),
                _ => s.display.is_block_level() || s.display.is_atomic_inline() || s.display == Display::TableCell,
            };
            if establishes && !matches!(s.display,Display::None | Display::Contents) { return Some(id); }
        }
        parent = ctx.doc.flat_parent(id);
    }
    None
}

/// Is `cb` inside the multi-column flow that breaks `anchor`: a descendant
/// of the anchor's nearest multi-column container?
fn shares_column_flow(ctx: &LayoutContext, anchor: NodeId, cb: NodeId) -> bool {
    let mut m = ctx.doc.flat_parent(anchor);
    while let Some(n) = m {
        if ctx.styles.get(n).is_some_and(|s| s.column_count.is_some() || s.column_width.is_some()) { break; }
        m = ctx.doc.flat_parent(n);
    }
    m.is_some_and(|m| cb != m && ctx.doc.is_shadow_including_inclusive_ancestor(m,cb))
}

fn container(ctx: &LayoutContext, tree: &LayoutTree, parent: Option<NodeId>) -> (Rect,Writing) {
    // A containing block broken across columns is the box as if it were
    // not, at its first fragment.
    let border_of = |id| tree.box_and_coordinates(ctx.doc,id).map(|(b,coordinates)|
        crate::tree::physical_rect(coordinates,b.unfragmented_rect().unwrap_or(b.rect)));
    if let Some((s, border)) = parent.and_then(|id| Some((ctx.styles.get(id)?,border_of(id)?))) {
        let bounds = Rect::new(border.x+s.border_width.left,border.y+s.border_width.top,
            (border.w-s.border_width.left-s.border_width.right).max(0.),
            (border.h-s.border_width.top-s.border_width.bottom).max(0.));
        return (bounds,(s.writing_mode,s.direction));
    }
    let root = ctx.doc.child_elements(Document::ROOT).next().and_then(|id| ctx.styles.get(id));
    (Rect::new(0.,0.,ctx.viewport_width,ctx.viewport_height),root.map_or(
        (WritingMode::HorizontalTb,Direction::Ltr), |s| (s.writing_mode,s.direction)))
}

/// The place of the top-layer element `node` is, or is inside, in the top layer.
fn top_layer_slot(ctx: &LayoutContext, node: NodeId) -> Option<usize> {
    if ctx.doc.top_layer.is_empty() { return None; }
    let mut current = Some(node);
    while let Some(n) = current {
        if let Some(slot) = ctx.doc.top_layer.iter().position(|&t| t == n) { return Some(slot); }
        current = ctx.doc.flat_parent(n);
    }
    None
}

fn acceptable(ctx: &LayoutContext, mut anchor: NodeId, target: NodeId, cb: Option<NodeId>, order: usize,
              orders: &HashMap<NodeId,usize>) -> bool {
    // A box outside the top layer cannot anchor to the top layer, and one in
    // it only to what is below or before it there.
    if let Some(slot) = top_layer_slot(ctx,anchor) {
        if !top_layer_slot(ctx,target).is_some_and(|own| slot <= own) { return false; }
    }
    loop {
        let Some(style) = ctx.styles.get(anchor) else { return false; };
        let parent = containing_node(ctx,anchor,style);
        if parent == cb {
            return !matches!(style.position,Position::Absolute | Position::Fixed) ||
                orders.get(&anchor).is_some_and(|i| *i < order);
        }
        let Some(next) = parent else { return false; };
        anchor = next;
    }
}

/// `rect` (in document coordinates, untransformed) mapped through the CSS
/// transforms of `node` and of its containing blocks up to, excluding, `cb`.
fn through_transforms(ctx: &LayoutContext, tree: &LayoutTree, node: NodeId, cb: Option<NodeId>, mut rect: Rect) -> Rect {
    let mut current = Some(node);
    let mut guard = 0;
    while let Some(n) = current.filter(|n| Some(*n) != cb) {
        guard += 1;
        if guard > 4096 { break; }
        let Some(style) = ctx.styles.get(n) else { break; };
        let flat = style.transform_ops().iter().all(rabbithole_style::TransformOp::is_2d)
            && !style.transform3d.as_ref().is_some_and(|t| t.origin_z != 0.0);
        if style.has_transform() && flat {
            if let Some(b) = tree.box_of(ctx.doc,n).filter(|b| b.wm_transform.is_none()) {
                if let Some(m) = b.transform_matrix() { rect = rabbithole_gfx::path::transform_rect_bounds(&m,rect); }
            }
        }
        current = containing_node(ctx,n,style);
    }
    rect
}

/// The scroll offsets that move a box whose containing block is `cb` after
/// layout: those of `cb` and of the scroll containers around it, following
/// containing blocks (out-of-flow boxes escape the scrollers between them
/// and their containing block). Returns the total and `cb`'s own share.
fn scroll_frame(ctx: &LayoutContext, tree: &LayoutTree, cb: Option<NodeId>) -> ((f32,f32),(f32,f32)) {
    let (mut total, mut own) = ((0.,0.),(0.,0.));
    let mut current = cb;
    let mut guard = 0;
    while let Some(n) = current {
        guard += 1;
        if guard > 4096 { break; }
        if let Some((b,coordinates)) = tree.box_and_coordinates(ctx.doc,n) {
            if b.scroll_container && b.scroll_offset != (0.,0.) {
                let (x,y) = crate::tree::physical_vector(coordinates,b.scroll_offset);
                total = (total.0+x,total.1+y);
                if Some(n) == cb { own = (x,y); }
            }
        }
        let Some(style) = ctx.styles.get(n) else { break; };
        current = containing_node(ctx,n,style);
    }
    (total,own)
}

/// The scroll containers between `anchor` and the containing block `cb`
/// (following containing blocks), with the axes each scrolls and its
/// physical scroll offset.
fn scrollers_around(ctx: &LayoutContext, tree: &LayoutTree, anchor: NodeId, cb: Option<NodeId>) -> Vec<(NodeId,bool,bool,(f32,f32))> {
    use rabbithole_style::Overflow::{Clip,Visible};
    let mut out = Vec::new();
    let Some(style) = ctx.styles.get(anchor) else { return out; };
    let mut current = containing_node(ctx,anchor,style);
    let mut guard = 0;
    while let Some(n) = current.filter(|n| Some(*n) != cb) {
        guard += 1;
        if guard > 4096 { break; }
        if let Some((b,coordinates)) = tree.box_and_coordinates(ctx.doc,n) {
            if b.scroll_container {
                let sx = !matches!(b.style.overflow_x,Visible|Clip);
                let sy = !matches!(b.style.overflow_y,Visible|Clip);
                if sx || sy { out.push((n,sx,sy,crate::tree::physical_vector(coordinates,b.scroll_offset))); }
            }
        }
        let Some(s) = ctx.styles.get(n) else { break; };
        current = containing_node(ctx,n,s);
    }
    out
}

/// The shift that undoes, per axis, the scrolling of `anchor`'s containers
/// when its nearest scroll container in that axis is not the default
/// anchor's: scroll compensation applies in an axis only to anchors sharing
/// it (CSS Anchor Positioning, "compensate for scroll").
fn uncompensated_scroll(ctx: &LayoutContext, tree: &LayoutTree, default: Option<NodeId>, anchor: NodeId, cb: Option<NodeId>) -> (f32,f32) {
    let Some(default) = default.filter(|d| *d != anchor) else { return (0.,0.); };
    let (own,theirs) = (scrollers_around(ctx,tree,anchor,cb),scrollers_around(ctx,tree,default,cb));
    let nearest_x = |v: &[(NodeId,bool,bool,(f32,f32))]| v.iter().find(|c| c.1).map(|c| c.0);
    let nearest_y = |v: &[(NodeId,bool,bool,(f32,f32))]| v.iter().find(|c| c.2).map(|c| c.0);
    let mut shift = (0.,0.);
    if nearest_x(&own) != nearest_x(&theirs) { shift.0 = own.iter().filter(|c| c.1).map(|c| c.3.0).sum(); }
    if nearest_y(&own) != nearest_y(&theirs) { shift.1 = own.iter().filter(|c| c.2).map(|c| c.3.1).sum(); }
    shift
}

/// Is `node` laid out in viewport coordinates, inside a fixed box?
fn in_viewport_frame(ctx: &LayoutContext, tree: &LayoutTree, node: NodeId) -> bool {
    let mut current = Some(node);
    let mut guard = 0;
    while let Some(n) = current {
        guard += 1;
        if guard > 4096 { break; }
        if tree.box_of(ctx.doc,n).is_some_and(|b| b.fixed) { return true; }
        current = ctx.doc.flat_parent(n);
    }
    false
}

fn name_scope(ctx: &LayoutContext, mut node: NodeId, name: &str) -> Option<NodeId> {
    let root = ctx.doc.tree_root(node);
    loop {
        if ctx.styles.get(node).is_some_and(|style| style.anchor_scope.includes(name))
            && ctx.doc.tree_root(node) == root {
            return Some(node);
        }
        node = ctx.doc.flat_parent(node)?;
    }
}

/// Where `anchor-center` aligns a box: the center of its default anchor in
/// each physical axis the keyword applies to.
#[derive(Clone, Copy, Default)]
pub(crate) struct AnchorCenter { pub x: Option<f32>, pub y: Option<f32>, pub origin: Option<(f32,f32)> }

#[derive(Default)]
pub(crate) struct AnchoredLayout {
    pub areas: HashMap<NodeId, Placement>,
    pub centers: HashMap<NodeId, AnchorCenter>,
    pub fallback_targets: Vec<NodeId>,
    pub available_space: HashMap<NodeId,f32>,
    pub lengths: HashMap<NodeId, std::rc::Rc<ComputedStyle>>,
    pub viewport_anchored: bool,
    /// Some target is anchored to another anchored box: a later pass places
    /// it where the first pass moved its anchor.
    pub chained: bool,
    /// Targets with a valid default anchor: where their containing block is a
    /// scroll container, it is that box's scrollable overflow area.
    pub scrollable: std::collections::HashSet<NodeId>,
}

impl AnchoredLayout {
    fn record_space(&mut self, id: NodeId, style: &ComputedStyle, cb: Rect, writing: Writing) {
        use rabbithole_style::props::anchor::TryOrder;
        let horizontal = match style.position_try_order {
            TryOrder::Normal => return,
            TryOrder::Width => true, TryOrder::Height => false,
            TryOrder::Block => writing.0.is_vertical(), TryOrder::Inline => !writing.0.is_vertical(),
        };
        let (size,start,end) = if horizontal { (cb.w,style.inset.left,style.inset.right) }
                               else { (cb.h,style.inset.top,style.inset.bottom) };
        self.available_space.insert(id,(size-start.resolve_or_zero(size)-end.resolve_or_zero(size)).max(0.0));
    }

    pub fn is_empty(&self) -> bool { self.areas.is_empty() && self.lengths.is_empty() && self.centers.is_empty() && self.scrollable.is_empty() }

    /// Apply physical values before the writing-mode layout converts them
    /// into the local logical coordinate system.
    pub fn apply_lengths(&self, node: &mut crate::tree::LayoutBox) {
        if self.lengths.is_empty() { return; }
        if let Some(style) = node.node.and_then(|id| self.lengths.get(&id)) {
            if node.style.has_anchor_lengths() || node.style.position_try_fallbacks.is_some() { node.style = style.clone(); }
        }
        for child in &mut node.children { self.apply_lengths(child); }
    }
}

type Writing = (WritingMode,Direction);

fn reversed(horizontal: bool, (mode,dir): Writing) -> bool {
    if horizontal == mode.is_vertical() {
        mode == WritingMode::VerticalRl
    } else {
        (dir == Direction::Rtl) != (mode == WritingMode::SidewaysLr)
    }
}

/// Physical destination of the four source sides (left, right, top, bottom).
/// Composing this permutation also handles flip-start in RTL and vertical text.
#[derive(Clone, Copy)]
struct AxisMap([usize;4]);

impl AxisMap {
    fn new(flips: &[rabbithole_style::props::anchor::Flip], writing: Writing) -> Self {
        use rabbithole_style::props::anchor::Flip;
        let mut sides = [0,1,2,3];
        for flip in flips {
            for side in &mut sides {
                let horizontal = *side < 2;
                if *flip == Flip::Start {
                    *side ^= 2;
                    if reversed(true,writing) != reversed(false,writing) { *side ^= 1; }
                } else {
                    let block = horizontal == writing.0.is_vertical();
                    let reflected = match flip { Flip::X => horizontal, Flip::Y => !horizontal,
                        Flip::Block => block, Flip::Inline => !block, Flip::Start => unreachable!() };
                    if reflected { *side ^= 1; }
                }
            }
        }
        Self(sides)
    }

    fn side(self, horizontal: bool, end: bool) -> (bool,bool) {
        let side = self.0[2*usize::from(!horizontal) + usize::from(end)];
        (side < 2,side%2 == 1)
    }

    fn edges(self, edges: &mut rabbithole_style::Edges<Length>) {
        let mut v = [Length::Auto;4];
        for (to, value) in self.0.into_iter().zip([edges.left,edges.right,edges.top,edges.bottom]) { v[to] = value; }
        [edges.left,edges.right,edges.top,edges.bottom] = v;
    }

    fn alignment(self, style: &mut ComputedStyle, writing: Writing) {
        use rabbithole_style::{AlignFlags,ItemAlign};
        let inline_horizontal = !writing.0.is_vertical();
        let own = (style.writing_mode,style.direction);
        for (source,mut value,mut flags) in [
            (inline_horizontal,style.justify_self,style.justify_self_flags),
            (!inline_horizontal,style.align_self,style.align_self_flags),
        ] {
            let (destination,_) = self.side(source,false);
            if matches!(value,ItemAlign::FlexStart | ItemAlign::FlexEnd) {
                let physical = flags.has(AlignFlags::LEFT | AlignFlags::RIGHT);
                let axes = if flags.has(AlignFlags::SELF) { own } else { writing };
                let end = if physical { flags.has(AlignFlags::RIGHT) } else { (value == ItemAlign::FlexEnd) != reversed(source,axes) };
                let (_, end) = self.side(source,end);
                let logical_end = if physical && destination == inline_horizontal {
                    flags.0 &= !(AlignFlags::LEFT | AlignFlags::RIGHT);
                    flags.0 |= if end { AlignFlags::RIGHT } else { AlignFlags::LEFT };
                    end
                } else if physical {
                    flags.0 = (flags.0 & !(AlignFlags::LEFT | AlignFlags::RIGHT)) | AlignFlags::SELF;
                    end != reversed(destination,own)
                } else {
                    end != reversed(destination,axes)
                };
                value = if logical_end { ItemAlign::FlexEnd } else { ItemAlign::FlexStart };
            }
            if destination == inline_horizontal { (style.justify_self,style.justify_self_flags) = (value,flags); }
            else { (style.align_self,style.align_self_flags) = (value,flags); }
        }
    }

    fn regions(self, source: [Region;2]) -> [Region;2] {
        let mut regions = [Region::All;2];
        for (i,region) in source.into_iter().enumerate() {
            let (horizontal,flip) = self.side(i==0,false);
            regions[usize::from(!horizontal)] = if flip { match region {
                Region::Before => Region::After, Region::After => Region::Before,
                Region::SpanBefore => Region::SpanAfter, Region::SpanAfter => Region::SpanBefore,
                r => r,
            } } else { region };
        }
        regions
    }
}

struct QueryBox {
    axes: AxisMap,
    cb: Rect,
    writing: Writing,
    own: Writing,
}

impl QueryBox {
    fn pixels(&self, dim: &Dimension, anchor: Rect, horizontal: bool, end: bool) -> Option<f32> {
        let (destination, far_edge) = self.axes.side(horizontal,end);
        let axis = |rect: Rect| if destination { (rect.x,rect.w) } else { (rect.y,rect.h) };
        let (start,len) = axis(anchor);
        let ratio = match *dim {
            Dimension::Size(name) => {
                let width = match name {
                    Some("width") => true,
                    Some("height") => false,
                    Some("block") => self.writing.0.is_vertical(),
                    Some("inline") => !self.writing.0.is_vertical(),
                    Some("self-block") => self.own.0.is_vertical(),
                    Some("self-inline") => !self.own.0.is_vertical(),
                    _ => horizontal,
                };
                return Some(if self.axes.side(width,false).0 {anchor.w} else {anchor.h});
            }
            Dimension::Percentage(p) => if reversed(horizontal,self.writing) { 1.-p/100. } else { p/100. },
            Dimension::Side("center") => 0.5,
            Dimension::Side(side) => {
                let far = match side {
                    "left" | "right" if horizontal => side == "right",
                    "top" | "bottom" if !horizontal => side == "bottom",
                    "inside" => end,
                    "outside" => !end,
                    "start" | "end" => reversed(horizontal,self.writing) != (side == "end"),
                    "self-start" | "self-end" => reversed(horizontal,self.own) != (side == "self-end"),
                    _ => return None,
                };
                if far { 1. } else { 0. }
            }
        };
        let (origin,extent) = axis(self.cb);
        let ratio = if end != far_edge { 1.-ratio } else { ratio };
        let offset = start + len*ratio - origin;
        Some(if far_edge { extent-offset } else { offset })
    }

    fn length(&self, length: Length, horizontal: bool, end: bool, base: f32,
              lookup: &impl Fn(Option<&str>) -> Option<Rect>) -> Length {
        if !length.is_anchor_query() { return length; }
        let Length::Math(id) = length else { return length };
        let Some(node) = math_node(id) else { return Length::Auto; };
        node.eval_anchors(base, &|q| {
            lookup(q.name.as_deref()).and_then(|a| self.pixels(&q.dimension,a,horizontal,end))
                .or_else(|| self.length(q.fallback?,horizontal,end,base,lookup).resolve(base))
        }).map_or(Length::Auto,Length::Px)
    }

    fn resolve(&self, style: &ComputedStyle, lookup: &impl Fn(Option<&str>) -> Option<Rect>) -> ComputedStyle {
        let mut s = style.clone();
        for (value,horizontal,end,margin) in [
            (&mut s.inset.left,true,false,false),(&mut s.inset.right,true,true,false),
            (&mut s.inset.top,false,false,false),(&mut s.inset.bottom,false,true,false),
            (&mut s.margin.left,true,false,true),(&mut s.margin.right,true,true,true),
            (&mut s.margin.top,false,false,true),(&mut s.margin.bottom,false,true,true),
            (&mut s.width,true,false,false),(&mut s.min_width,true,false,false),(&mut s.max_width,true,false,false),
            (&mut s.height,false,false,false),(&mut s.min_height,false,false,false),(&mut s.max_height,false,false,false),
        ] {
            let width_base = if margin { !self.writing.0.is_vertical() } else { self.axes.side(horizontal,false).0 };
            *value = self.length(*value,horizontal,end,if width_base {self.cb.w} else {self.cb.h},lookup);
        }
        self.axes.edges(&mut s.inset);
        self.axes.edges(&mut s.margin);
        if !self.axes.side(true,false).0 {
            std::mem::swap(&mut s.width,&mut s.height);
            std::mem::swap(&mut s.min_width,&mut s.min_height);
            std::mem::swap(&mut s.max_width,&mut s.max_height);
        }
        self.axes.alignment(&mut s,self.writing);
        s
    }
}

/// Normal order stops at the first fit. Size ordering considers the base
/// style and every eligible fallback, retaining the earliest fit on ties.
/// The `@position-try` rule `name` as seen from `id`: tree-scoped names resolve in the
/// element's own tree, then in the trees of its shadow-including ancestor hosts.
fn try_rule<'a>(ctx: &'a LayoutContext, id: NodeId, name: &str) -> Option<&'a Vec<rabbithole_css::Declaration>> {
    let mut scope = ctx.doc.tree_root(id);
    loop {
        if let Some(rule) = ctx.styles.position_tries.get(&scope).and_then(|rules| rules.get(name)) { return Some(rule); }
        scope = ctx.doc.tree_root(ctx.doc.shadow_host(scope)?);
    }
}

/// The canonical text of the fallback option each box in `choices` uses.
pub(crate) fn applied_fallbacks(ctx: &LayoutContext, choices: &HashMap<NodeId,usize>) -> HashMap<NodeId,String> {
    choices.iter().filter_map(|(&id,&i)| {
        let option = ctx.styles.get(id)?.position_try_fallbacks.as_deref()?.get(i)?;
        Some((id,rabbithole_style::props::anchor::TryOption::list_css(std::slice::from_ref(option),true)))
    }).collect()
}

pub(crate) fn advance_fallbacks(ctx: &LayoutContext, tree: &LayoutTree, pending: &mut Vec<NodeId>,
                                choices: &mut HashMap<NodeId, usize>, available: &HashMap<NodeId,f32>,
                                best: &mut HashMap<NodeId,(Option<usize>,f32)>, areas: &HashMap<NodeId,Rect>) -> bool {
    let mut changed = false;
    pending.retain(|&id| {
        let Some(style) = ctx.styles.get(id) else { return false; };
        let Some(list) = style.position_try_fallbacks.as_deref() else { return false; };
        let Some((b, matrix)) = tree.box_and_coordinates(ctx.doc,id) else { return false; };
        let rect = b.margin_rect();
        let rect = matrix.map_or(rect, |m| rabbithole_gfx::path::transform_rect_bounds(&m,rect));
        let (cb,_) = container(ctx,tree,containing_node(ctx,id,style));
        // With a `position-area` the box must fit the area, its inset-modified containing block.
        let cb = areas.get(&id).copied().unwrap_or(cb);
        if rect.x >= cb.x-0.01 && rect.y >= cb.y-0.01 && rect.right() <= cb.right()+0.01 && rect.bottom() <= cb.bottom()+0.01 {
            let Some(&space) = available.get(&id) else { return false; };
            if best.get(&id).is_none_or(|(_,previous)| space > *previous) {
                best.insert(id,(choices.get(&id).copied(),space));
            }
        }
        let start = choices.get(&id).map_or(0, |index| index+1);
        for (i, option) in list.iter().enumerate().skip(start) {
            if let rabbithole_style::props::anchor::TryOption::Rule { name: Some(name), .. } = option {
                if try_rule(ctx,id,name).is_none() { continue; }
            }
            choices.insert(id,i);
            changed = true;
            return true;
        }
        let selected = best.remove(&id).and_then(|(choice,_)| choice);
        let previous = choices.remove(&id);
        if let Some(index) = selected { choices.insert(id,index); }
        changed |= previous != selected;
        false
    });
    changed
}

pub(crate) fn placements(ctx: &LayoutContext, tree: &LayoutTree, choices: &HashMap<NodeId,usize>) -> AnchoredLayout {
    let mut named: HashMap<(NodeId,Option<NodeId>,&str),Vec<NodeId>> = HashMap::new();
    let mut targets = Vec::new();
    let mut orders = HashMap::new();
    for (order,id) in ctx.doc.shadow_including_descendants(Document::ROOT).into_iter().enumerate() {
        let Some(s) = ctx.styles.get(id) else { continue };
        if matches!(s.position, Position::Absolute | Position::Fixed) { orders.insert(id,order); }
        if let Some(names) = &s.anchor_names {
            let scope = ctx.doc.tree_root(id);
            for name in names.iter() { named.entry((scope,name_scope(ctx,id,name),name.as_str())).or_default().push(id); }
        }
        if s.needs_anchor_layout() {
            targets.push((order,id,s));
        }
    }
    let mut result = AnchoredLayout::default();
    let viewport_shift = std::cell::Cell::new(false);
    let chained = std::cell::Cell::new(false);
    for (order,id,base) in targets {
        let option = base.position_try_fallbacks.as_ref().and_then(|v| v.get(*choices.get(&id)?));
        if base.position_try_fallbacks.is_some() { result.fallback_targets.push(id); }
        let trial = option.and_then(|option| {
            use rabbithole_style::props::anchor::TryOption;
            match option {
                TryOption::Area(area) => {
                    let mut style = (**base).clone();
                    style.position_area = *area;
                    Some(style)
                }
                TryOption::Rule { name: None, .. } => Some((**base).clone()),
                TryOption::Rule { name: Some(name), .. } => {
                    let rule = try_rule(ctx,id,name)?;
                    let parent = ctx.doc.flat_parent(id).and_then(|n| ctx.styles.get(n)).unwrap_or(base);
                    Some(rabbithole_style::cascade::apply_over(base,parent,rule,
                        ctx.styles.root_font_size,(ctx.viewport_width,ctx.viewport_height)))
                }
            }
        });
        let s = trial.as_ref().unwrap_or(base);
        let cb_node = containing_node(ctx,id,s);
        // The fragments of a containing block broken across columns: its
        // anchors are then placed in its unfragmented flow, translated to
        // its first fragment (as `container` places it).
        let cb_pieces = cb_node.and_then(|n| tree.box_of(ctx.doc,n)).and_then(|b| b.col_pieces.as_deref());
        let untransformed = |a| {
            if ctx.doc.is_shadow_including_inclusive_ancestor(id,a) { return None; }
            if let Some(cb_pieces) = cb_pieces {
                if let Some((b,coordinates)) = tree.box_and_coordinates(ctx.doc,a) {
                    let first = cb_pieces.pieces.first()?;
                    let flow = match &b.col_pieces {
                        Some(p) => p.border,
                        None => {
                            let piece = cb_pieces.pieces.iter().find(|p| p.rect.contains(b.rect.x,b.rect.y)).unwrap_or(first);
                            b.rect.translate(-piece.dx,-piece.dy)
                        }
                    };
                    return Some(crate::tree::physical_rect(coordinates,flow.translate(first.dx,first.dy)));
                }
            }
            // An anchor broken across columns, seen from a containing block
            // in the same multi-column flow: the box as if unbroken, at its
            // first fragment (from outside the flow: its fragments' bounds).
            if let (Some((b,coordinates)),Some(cb)) = (tree.box_and_coordinates(ctx.doc,a),cb_node) {
                if b.col_pieces.is_some() && shares_column_flow(ctx,a,cb) {
                    if let Some(r) = b.unfragmented_rect() { return Some(crate::tree::physical_rect(coordinates,r)); }
                }
            }
            tree.box_in_document(ctx.doc,a).map(|(_,r)| r).or_else(|| tree.inline_rect(ctx.doc,a))
        };
        // The anchor's border box as the target's containing block sees it:
        // through the CSS transforms of the anchor and of its ancestors
        // below that containing block.
        let target_in_viewport = cb_node.is_none() && (s.position == Position::Fixed || ctx.doc.top_layer.contains(&id));
        // Boxes are laid out before the scroll containers around their
        // containing block shift them: place them in that unshifted frame.
        let (frame,own_scroll) = scroll_frame(ctx,tree,cb_node);
        let default_anchor = s.position_anchor.as_deref().and_then(|name| {
            named.get(&(ctx.doc.tree_root(id),name_scope(ctx,id,name),name)).and_then(|candidates| {
                candidates.iter().rev().copied().find(|&a| acceptable(ctx,a,id,cb_node,order,&orders))
            })
        });
        if default_anchor.is_some() { result.scrollable.insert(id); }
        let bounds = |a| untransformed(a).map(|r| {
            let r = through_transforms(ctx,tree,a,cb_node,r);
            // Fixed boxes are laid out in viewport coordinates, the rest in
            // document coordinates.
            let anchor_in_viewport = in_viewport_frame(ctx,tree,a);
            let r = if anchor_in_viewport == target_in_viewport { r } else {
                viewport_shift.set(true);
                let (x,y) = ctx.page_scroll;
                if anchor_in_viewport { r.translate(x,y) } else { r.translate(-x,-y) }
            };
            let r = r.translate(frame.0,frame.1);
            let (ux,uy) = uncompensated_scroll(ctx,tree,default_anchor,a,cb_node);
            r.translate(ux,uy)
        });
        // `position-anchor` keywords are stored undashed: `none` has no
        // default anchor, not even the implicit one; the others use it.
        let dashed_default = s.position_anchor.as_deref().filter(|n| n.starts_with("--"));
        let no_default = s.position_anchor.as_deref() == Some("none");
        let lookup = |name: Option<&str>| if let Some(name) = name.or(dashed_default) {
            named.get(&(ctx.doc.tree_root(id), name_scope(ctx,id,name), name)).and_then(|candidates| {
                candidates.iter().rev().find_map(|&a| {
                    acceptable(ctx,a,id,cb_node,order,&orders).then(|| {
                        // An anchor that is itself anchored moves once placed.
                        if ctx.styles.get(a).is_some_and(|s| s.needs_anchor_layout()) { chained.set(true); }
                        bounds(a)
                    }).flatten()
                })
            })
        } else if no_default { None } else {
            ctx.doc.popover_invoker(id).and_then(bounds)
        };
        let (cb,writing) = container(ctx,tree,cb_node);
        // Only an absolutely positioned container is moved after its contents
        // are laid out (not one that is fragmented or in another writing mode).
        let origin = cb_node.filter(|&n| ctx.styles.get(n).is_some_and(|c| matches!(c.position,Position::Absolute | Position::Fixed)
            && !c.writing_mode.is_vertical()) && cb_pieces.is_none()).map(|_| (cb.x,cb.y));
        // With a valid default anchor, a scroll container's scrollable overflow
        // area replaces its padding box (CSS Position 4, scrollable containing block).
        let cb = match cb_node.filter(|_| default_anchor.is_some()).and_then(|n| tree.box_of(ctx.doc,n)).filter(|b| b.wm_transform.is_none()) {
            Some(b) => match crate::block::scrollable_containing_block(b) {
                Some(sc) => { let pr = b.padding_rect(); Rect::new(cb.x+sc.x-pr.x,cb.y+sc.y-pr.y,sc.w,sc.h) }
                None => cb,
            },
            None => cb,
        };
        let cb = cb.translate(frame.0-own_scroll.0,frame.1-own_scroll.1);
        let flips = match option { Some(rabbithole_style::props::anchor::TryOption::Rule { flips, .. }) => flips.as_slice(), _ => &[] };
        let axes = AxisMap::new(flips,writing);
        if trial.is_some() || s.has_anchor_lengths() {
            let geometry = QueryBox { axes, cb, writing, own:(s.writing_mode,s.direction) };
            result.lengths.insert(id,std::rc::Rc::new(geometry.resolve(s,&lookup)));
        }
        let resolved = result.lengths.get(&id).cloned();
        let inset_style = resolved.as_deref().unwrap_or(s);
        result.record_space(id,inset_style,cb,writing);
        let centered = |flags: rabbithole_style::AlignFlags| flags.has(rabbithole_style::AlignFlags::ANCHOR_CENTER);
        if s.position_area.is_none() {
            if centered(s.justify_self_flags) || centered(s.align_self_flags) {
                if let Some(anchor) = lookup(None) {
                    let (cx,cy) = (anchor.x+anchor.w/2.,anchor.y+anchor.h/2.);
                    // `justify-self` aligns along the containing block's inline axis.
                    let inline_horizontal = !writing.0.is_vertical();
                    let mut center = AnchorCenter { origin, ..Default::default() };
                    for (flagged,horizontal) in [(centered(s.justify_self_flags),inline_horizontal),(centered(s.align_self_flags),!inline_horizontal)] {
                        if !flagged { continue; }
                        if horizontal { center.x = Some(cx) } else { center.y = Some(cy) }
                    }
                    result.centers.insert(id,center);
                }
            }
            continue;
        }
        let Some(anchor) = lookup(None) else { continue };
        let Some((_,coordinates)) = tree.box_and_placed_coordinates(ctx.doc,id) else { continue };
        let Some(regions) = s.position_area.physical(writing,(s.writing_mode,s.direction)) else { continue };
        let [x,y] = axes.regions(regions);
        let (left,right,ax) = interval(x,cb.x,cb.right(),anchor.x,anchor.right());
        let (top,bottom,ay) = interval(y,cb.y,cb.bottom(),anchor.y,anchor.bottom());
        let area = Rect::new(left,top,right-left,bottom-top);
        result.record_space(id,inset_style,area,writing);
        result.areas.insert(id,Placement { area, physical: area,
            center:(anchor.x+anchor.w/2.,anchor.y+anchor.h/2.),align:[ax,ay],origin }.in_box_space(coordinates));
    }
    result.viewport_anchored = viewport_shift.get();
    result.chained = chained.get();
    result
}

/// Does the anchor still show through the clipping ancestors between it and
/// the target's containing block?
fn anchor_shows(ctx: &LayoutContext, tree: &LayoutTree, anchor: NodeId, cb: Option<NodeId>) -> bool {
    let Some(style) = ctx.styles.get(anchor) else { return false; };
    if style.visibility != rabbithole_style::Visibility::Visible { return false; }
    let rect = tree.box_in_document(ctx.doc,anchor).map(|(_,r)| r).or_else(|| tree.inline_rect(ctx.doc,anchor));
    let Some(rect) = rect else { return false; };
    let mut current = containing_node(ctx,anchor,style);
    let mut guard = 0;
    while let Some(node) = current.filter(|n| Some(*n) != cb) {
        guard += 1;
        if guard > 4096 { break; }
        if let Some((b,coordinates)) = tree.box_and_coordinates(ctx.doc,node) {
            let (clip_x,clip_y) = b.overflow_clip_axes();
            if clip_x || clip_y {
                let clip = crate::tree::physical_rect(coordinates,b.padding_rect());
                let outside_x = clip_x && (rect.right() < clip.x || rect.x > clip.right()
                    || (rect.w > 0. && (rect.right() <= clip.x || rect.x >= clip.right())));
                let outside_y = clip_y && (rect.bottom() < clip.y || rect.y > clip.bottom()
                    || (rect.h > 0. && (rect.bottom() <= clip.y || rect.y >= clip.bottom())));
                if outside_x || outside_y { return false; }
            }
        }
        let Some(s) = ctx.styles.get(node) else { break; };
        current = containing_node(ctx,node,s);
    }
    true
}

/// The boxes `position-visibility` strongly hides in the laid-out `tree`.
/// `areas` holds each target's position-area containing block.
fn hidden_targets(ctx: &LayoutContext, tree: &LayoutTree, areas: &HashMap<NodeId,Rect>) -> Vec<NodeId> {
    let mut named: HashMap<(NodeId,Option<NodeId>,&str),Vec<NodeId>> = HashMap::new();
    let mut orders = HashMap::new();
    let mut targets = Vec::new();
    for (order,id) in ctx.doc.shadow_including_descendants(Document::ROOT).into_iter().enumerate() {
        let Some(s) = ctx.styles.get(id) else { continue };
        if matches!(s.position, Position::Absolute | Position::Fixed) { orders.insert(id,order); }
        if let Some(names) = &s.anchor_names {
            let scope = ctx.doc.tree_root(id);
            for name in names.iter() { named.entry((scope,name_scope(ctx,id,name),name.as_str())).or_default().push(id); }
        }
        if s.needs_anchor_layout() && s.position_visibility != rabbithole_style::props::anchor::PositionVisibility::ALWAYS {
            targets.push((order,id,s));
        }
    }
    // Each target's default anchor, and whether it overflows (neither
    // depends on what else is hidden).
    struct Candidate<'a> { id: NodeId, style: &'a ComputedStyle, cb: Option<NodeId>, anchor: Option<NodeId>, overflows: bool }
    let mut candidates = Vec::new();
    for (order,id,s) in targets {
        let cb_node = containing_node(ctx,id,s);
        let visibility = s.position_visibility;
        let anchor = if visibility.anchors_visible || visibility.anchors_valid {
            if let Some(name) = s.position_anchor.as_deref() {
                named.get(&(ctx.doc.tree_root(id),name_scope(ctx,id,name),name)).and_then(|candidates| {
                    candidates.iter().rev().copied().find(|&a|
                        !ctx.doc.is_shadow_including_inclusive_ancestor(id,a) && acceptable(ctx,a,id,cb_node,order,&orders))
                })
            } else {
                ctx.doc.popover_invoker(id)
            }
        } else { None };
        let mut overflows = false;
        if visibility.no_overflow {
            if let Some((b,coordinates)) = tree.box_and_coordinates(ctx.doc,id) {
                let rect = crate::tree::physical_rect(coordinates,b.margin_rect());
                let (frame,_) = scroll_frame(ctx,tree,cb_node);
                let limit = areas.get(&id).map(|a| a.translate(-frame.0,-frame.1)).unwrap_or_else(|| {
                    let (cb,_) = container(ctx,tree,cb_node);
                    let inset = tree.resolved_anchor_styles.get(&id).map_or(&s.inset,|r| &r.inset);
                    let at = |l: Length, base: f32| l.resolve(base).unwrap_or(0.);
                    let (left,right) = (at(inset.left,cb.w),at(inset.right,cb.w));
                    let (top,bottom) = (at(inset.top,cb.h),at(inset.bottom,cb.h));
                    Rect::new(cb.x+left,cb.y+top,(cb.w-left-right).max(0.),(cb.h-top-bottom).max(0.))
                });
                let eps = 0.01;
                overflows = rect.x < limit.x-eps || rect.y < limit.y-eps || rect.right() > limit.right()+eps || rect.bottom() > limit.bottom()+eps;
            }
        }
        candidates.push(Candidate { id, style: s, cb: cb_node, anchor, overflows });
    }
    // An anchor inside a hidden box is hidden with it, so hiding chains
    // from one anchored box to the next.
    let mut hidden: Vec<NodeId> = Vec::new();
    for _ in 0..candidates.len().min(16) {
        let mut changed = false;
        for c in &candidates {
            if hidden.contains(&c.id) { continue; }
            let visibility = c.style.position_visibility;
            let hide = c.overflows
                || (visibility.anchors_valid && c.anchor.is_none() && c.style.references_default_anchor())
                || (visibility.anchors_visible && c.anchor.is_some_and(|a|
                    !anchor_shows(ctx,tree,a,c.cb) || hidden.iter().any(|h| ctx.doc.is_shadow_including_inclusive_ancestor(*h,a))));
            if hide { hidden.push(c.id); changed = true; }
        }
        if !changed { break; }
    }
    hidden
}

/// Apply `position-visibility`: a hidden target and everything inside it is
/// painted as `visibility: hidden`, whatever its descendants declare.
pub(crate) fn hide_targets(ctx: &LayoutContext, tree: &mut LayoutTree, areas: &HashMap<NodeId,Rect>) {
    fn hide(b: &mut crate::tree::LayoutBox) {
        if b.style.visibility != rabbithole_style::Visibility::Hidden {
            let mut style = (*b.style).clone();
            style.visibility = rabbithole_style::Visibility::Hidden;
            b.style = std::rc::Rc::new(style);
        }
        // Never reuse this box in a later layout: its style is not the
        // element's own.
        b.built_from = None;
        for line in &mut b.lines {
            for fragment in &mut line.fragments {
                if let crate::tree::FragmentKind::Text { hidden, .. } = &mut fragment.kind { *hidden = true; }
            }
        }
        for child in &mut b.children { hide(child); }
    }
    for id in hidden_targets(ctx,tree,areas) {
        if let Some(b) = tree.box_of_mut(ctx.doc,id) { hide(b); }
    }
}
