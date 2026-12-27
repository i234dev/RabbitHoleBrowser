//! CSS Scroll Snap 1 for scrolls made by script (`scrollTo`, `scrollBy`,
//! `scrollTop = ...`, `scrollIntoView`): the position asked for moves to
//! the closest snap position of the scroll container. User scrolling
//! (wheel, touch, keys) keeps its own paths.

use std::collections::HashMap;
use crate::{scrolling_area, Page};
use rabbithole_dom::NodeId;
use rabbithole_layout::tree::clamp_scroll;
use std::hash::{Hash, Hasher};
use rabbithole_style::props::keyword_props;
use rabbithole_style::{ComputedStyle, Direction, Position, WritingMode};

/// A proximity container snaps only when the closest snap position is
/// within this share of the snapport (as Chromium does).
const PROXIMITY: f32 = 1.0 / 3.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Align {
    None,
    Start,
    End,
    Center,
}

/// One snap area on one axis, in scroll content coordinates: its
/// (margin-expanded) edges and alignment.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AreaAxis {
    pub lo: f32,
    pub hi: f32,
    pub align: Align,
    /// `scroll-snap-stop: always`.
    pub stop: bool,
    /// The area intersects the requested snapport on the other axis.
    pub in_corridor: bool,
}

impl AreaAxis {
    fn touches(self, start: f32, size: f32) -> bool {
        self.hi >= start && self.lo <= start + size
    }

    fn aligned(self, pad: f32, port: f32) -> f32 {
        match self.align {
            Align::None | Align::Start => self.lo - pad,
            Align::End => self.hi - pad - port,
            Align::Center => (self.lo + self.hi - port) / 2.0 - pad,
        }
    }
}

/// The last geometry checked for an active snap container. A script
/// can observe one container before the next page-wide check at paint.
/// Entries are sorted by node so unrelated offset reads never scan them all.
#[derive(Clone)]
pub(crate) struct SnapSignature {
    node: Option<NodeId>,
    hash: u64,
    layout: u64,
    /// The areas aligned on each axis (x, y) where the container was last
    /// snapped: a re-snap follows one of them (CSS Scroll Snap 1 §5.3).
    aligned: [Vec<NodeId>; 2],
}

/// What [`crate::Engine::snap_compute`] found.
struct Snapped {
    hash: u64,
    /// Where the scroll lands, in layout axes.
    pos: (f32, f32),
    /// The areas aligned there on each physical axis.
    aligned: [Vec<NodeId>; 2],
    mandatory: bool,
}

/// A queued `scrollsnapchanging` / `scrollsnapchange` (CSS Scroll Snap 2):
/// the container (`None`: the viewport) and the selected (block, inline)
/// targets.
pub(crate) struct SnapChange {
    pub node: Option<NodeId>,
    pub block: Option<NodeId>,
    pub inline: Option<NodeId>,
}

/// The selected snap target among the areas aligned at one position: the
/// focused one (or the one containing focus), then the targeted one, then
/// the innermost, then one aligned on both axes, then the first in tree
/// order (CSS Scroll Snap 2 §3).
fn selected_target(page: &Page, aligned: &[NodeId], other: &[NodeId]) -> Option<NodeId> {
    if aligned.len() < 2 {
        return aligned.first().copied();
    }
    let doc = &page.doc;
    let inside = |inner: NodeId, outer: NodeId| std::iter::successors(Some(inner), |&n| doc.flat_parent(n)).any(|n| n == outer);
    let target = page.state.target_id.as_deref().and_then(|id| doc.element_by_id(id));
    let mut best = aligned[0];
    let rank = |n: NodeId| {
        (
            page.state.focused.is_some_and(|f| inside(f, n)),
            target.is_some_and(|t| inside(t, n)),
            !aligned.iter().any(|&m| m != n && inside(m, n)),
            other.contains(&n),
        )
    };
    let mut best_rank = rank(best);
    for &n in &aligned[1..] {
        let r = rank(n);
        if r > best_rank {
            best = n;
            best_rank = r;
        }
    }
    Some(best)
}

/// The viewport's `scroll-snap-type`, the root element's.
pub(crate) fn root_snap_type(page: &Page) -> Option<(bool, bool, bool)> {
    page.doc.html_element().and_then(|h| page.styles.get(h)).and_then(|s| snap_type(s))
}

/// `scroll-snap-type` of a style: (snaps x, snaps y, mandatory).
pub(crate) fn snap_type(style: &ComputedStyle) -> Option<(bool, bool, bool)> {
    let text = keyword_props::declared(style, "scroll-snap-type")?;
    let mut words = text.split_whitespace();
    let axis = words.next()?;
    if axis == "none" {
        return None;
    }
    let mandatory = words.next() == Some("mandatory");
    let vertical = style.writing_mode.is_vertical();
    let (x, y) = match axis {
        "x" => (true, false),
        "y" => (false, true),
        "both" => (true, true),
        "inline" => (!vertical, vertical),
        "block" => (vertical, !vertical),
        _ => return None,
    };
    Some((x, y, mandatory))
}

fn align_word(w: &str) -> Align {
    match w {
        "start" => Align::Start,
        "end" => Align::End,
        "center" => Align::Center,
        _ => Align::None,
    }
}

/// The two keywords select the container's block and inline axes.
/// Start and end are resolved only once the snap area's size is known.
fn snap_align(style: &ComputedStyle, vertical: bool) -> (Align, Align) {
    let Some(text) = keyword_props::declared(style, "scroll-snap-align") else { return (Align::None, Align::None) };
    let mut words = text.split_whitespace();
    let block = align_word(words.next().unwrap_or("none"));
    let inline = words.next().map_or(block, align_word);
    if vertical { (block, inline) } else { (inline, block) }
}

fn orient(align: Align, style: &ComputedStyle, horizontal: bool) -> Align {
    let rtl = style.direction == Direction::Rtl;
    let reversed = match (style.writing_mode, horizontal) {
        (WritingMode::HorizontalTb, true) => rtl,
        (WritingMode::VerticalRl, true) => true,
        (_, true) | (WritingMode::HorizontalTb, false) => false,
        (WritingMode::SidewaysLr, false) => !rtl,
        _ => rtl,
    };
    match align {
        Align::Start if reversed => Align::End,
        Align::End if reversed => Align::Start,
        a => a,
    }
}

/// CSS Scroll Snap §5.2.2: a large area permits free scrolling only
/// where smaller areas do not interrupt it. Find the gaps around the
/// requested port once per axis, even for many nested covering areas.
fn covering_gaps(areas: &[AreaAxis], start: f32, end: f32) -> [(f32, f32); 2] {
    let (mut before, mut after) = (f32::NEG_INFINITY, f32::INFINITY);
    let (mut first, mut last) = (f32::INFINITY, f32::NEG_INFINITY);
    let (mut left, mut right) = (before, after);
    let mut contains_area = false;
    for a in areas {
        if a.align == Align::None || a.lo > a.hi || (a.lo <= start && a.hi >= end) { continue; }
        if a.hi < start {
            before = before.max(a.hi);
        } else if a.lo > end {
            after = after.min(a.lo);
        } else {
            first = first.min(a.lo);
            last = last.max(a.hi);
            if a.lo < start {
                left = left.max(a.hi);
            } else if a.hi > end {
                right = right.min(a.lo);
            } else {
                contains_area = true;
            }
        }
    }
    if contains_area {
        // A whole area intervenes. Compare both adjacent gaps with
        // that area's own snap position.
        [(before, first), (last, after)]
    } else {
        // Only the edges of the port may be occluded.
        [(left.max(before), right.min(after)), (0., 0.)]
    }
}

/// The snap position on one axis closest to `desired`, or `desired` when
/// nothing applies. `port` is the snapport's size on the axis, `pad` its
/// start inset, `max` the signed end offset. `from` is the offset a
/// relative scroll (`scrollBy`) starts at: it has an intended direction,
/// and does not pass an area with `scroll-snap-stop: always`.
pub(crate) fn snap_axis(desired: f32, max: f32, port: f32, pad_start: f32, areas: &[AreaAxis], mandatory: bool, from: Option<f32>) -> f32 {
    // (position, distance to `desired`, stops a scroll passing it)
    let mut cands: Vec<(f32, f32, bool)> = Vec::new();
    let mut gaps = None;
    for a in areas {
        if a.align == Align::None { continue; }
        let start = a.lo - pad_start;
        let end = a.hi - pad_start - port;
        let mut pos = a.aligned(pad_start, port);
        if end > start + 0.01 && (a.in_corridor || a.touches(desired + pad_start, port)) {
            if desired < start || desired > end || areas.len() == 1 {
                pos = desired.clamp(start, end);
            } else {
                let edge = desired + pad_start;
                let ranges = gaps.get_or_insert_with(|| covering_gaps(areas, edge, edge + port));
                for (lo, hi) in *ranges {
                    let gap = AreaAxis { lo: lo.max(a.lo), hi: hi.min(a.hi), ..*a };
                    if gap.lo >= gap.hi { continue; }
                    // If the gap is too narrow, align it as part of the
                    // containing area. Its own ideal position also competes.
                    let free = if gap.hi - port > gap.lo {
                        (edge.clamp(gap.lo, gap.hi - port) - pad_start).clamp(start, end)
                    } else {
                        gap.aligned(pad_start, port).clamp(start, end)
                    };
                    if (free - desired).abs() < (pos - desired).abs() {
                        pos = free;
                    }
                }
            }
        }
        let pos = clamp_scroll(pos, max);
        let dist = (pos - desired).abs();
        cands.push((pos, dist, a.stop));
    }
    let dir = from.map_or(0.0, |f| if (desired - f).abs() > 0.01 { (desired - f).signum() } else { 0.0 });
    let ahead = |c: &(f32, f32, bool)| (c.0 - from.unwrap_or(0.0)) * dir >= -0.01;
    let pool: Vec<(f32, f32, bool)> = if dir != 0.0 && cands.iter().any(ahead) { cands.iter().copied().filter(ahead).collect() } else { cands.clone() };
    let mut best: Option<(f32, f32)> = None;
    for &(pos, dist, _) in &pool {
        if best.is_none_or(|(_, d)| dist < d - 0.001) {
            best = Some((pos, dist));
        }
    }
    if let (Some((pos, dist)), Some(f)) = (best, from) {
        if dir != 0.0 {
            // The closest `always` area between the start and the target.
            let stop = cands
                .iter()
                .filter(|c| c.2 && (c.0 - f) * dir > 0.01 && (pos - c.0) * dir > 0.01)
                .min_by(|p, q| (p.0 - f).abs().total_cmp(&(q.0 - f).abs()));
            if let Some(c) = stop {
                best = Some((c.0, dist));
            }
        }
    }
    match best {
        Some((pos, dist)) if mandatory || dist <= port * PROXIMITY => pos,
        _ => desired,
    }
}

impl crate::Engine {
    /// Where a script scroll of `node` (`None`: the viewport) to `to`
    /// lands once snapped.
    /// `from` is the offset of a relative scroll (`scrollBy`).
    pub(crate) fn snap_position(&self, page: &Page, node: Option<NodeId>, to: (f32, f32), from: Option<(f32, f32)>) -> (f32, f32) {
        self.snap_compute(page, node, to, from, None).map_or(to, |s| s.pos)
    }

    /// Script can read scrollLeft/Top between a layout change and paint.
    /// Check only this element, without measuring its whole scrolling area
    /// on ordinary reads. Repeated reads must not pull back a user scroll.
    pub(crate) fn read_element_offset(&self, page: &mut Page, node: NodeId) -> Option<(f32, f32)> {
        let (b, _, axes) = page.layout.scrollport(&page.doc, node)?;
        let current = b.scroll_offset;
        let offset = if b.scroll_container { axes.to_physical(current) } else { (0.0, 0.0) };
        let layouts = page.incr.stats.layout_full + page.incr.stats.layout_incremental;
        if page.snapping || page.snap_layouts == layouts {
            return Some(offset);
        }
        let key = Some(node);
        let index = page.snap_sigs.binary_search_by_key(&key, |s| s.node);
        let known = index.ok().map(|i| page.snap_sigs[i].clone());
        if known.as_ref().is_some_and(|s| s.layout == layouts) {
            return Some(offset);
        }
        let mandatory = b.scroll_container && b.style.rare.is_some() && snap_type(&b.style).is_some_and(|t| t.2);
        if mandatory && page.hold_snap(key) {
            return Some(offset);
        }
        let follow = known.as_ref().map(|s| &s.aligned);
        let next = if mandatory { self.snap_compute(page, key, current, None, follow) } else { None };
        let Some(Snapped { hash, pos: to, aligned, .. }) = next else {
            // Switching off snap and then enabling it again must re-snap
            // even if the resulting set of positions is unchanged.
            if let Ok(i) = index {
                page.snap_sigs[i].hash = 0;
            }
            return Some(offset);
        };
        let changed = known.as_ref().is_none_or(|s| s.hash != hash);
        let moved = changed && to != current;
        if moved {
            page.snapping = true;
            self.apply_scroll_offset(page, node, to);
            if self.scripting { page.script.queue_element_scroll(&page.doc, node); }
            page.snapping = false;
        }
        let layout = page.incr.stats.layout_full + page.incr.stats.layout_incremental;
        // (An offset the user scrolled to, away from any area, keeps the
        // previous targets.)
        let aligned = match &known {
            Some(s) if !changed => s.aligned.clone(),
            Some(s) => {
                self.queue_snap_change(page, key, &s.aligned, &aligned);
                aligned
            }
            None => aligned,
        };
        let signature = SnapSignature { node: key, hash, layout, aligned };
        match index {
            Ok(i) => page.snap_sigs[i] = signature,
            Err(i) => page.snap_sigs.insert(i, signature),
        }
        if moved {
            let (b, _, axes) = page.layout.scrollport(&page.doc, node)?;
            Some(axes.to_physical(b.scroll_offset))
        } else {
            Some(offset)
        }
    }

    /// Re-snap the mandatory snap containers whose snap positions changed
    /// since the last layout checked (a resize, content added): their
    /// offset moves to the closest new snap position. Scrolling alone does
    /// not change snap positions, so a user scroll is never pulled back.
    pub(crate) fn resnap_after_layout(&self, page: &mut Page) {
        let root_snap = root_snap_type(page);
        if root_snap != page.snap_root {
            page.snap_root = root_snap;
            page.snap_layouts = !0;
        }
        // Moving a container lays out again, which comes back here.
        if page.snapping {
            return;
        }
        page.snapping = true;
        self.resnap_containers(page);
        page.snapping = false;
        page.snap_layouts = page.incr.stats.layout_full + page.incr.stats.layout_incremental;
    }

    fn resnap_containers(&self, page: &mut Page) {
        let layouts = page.incr.stats.layout_full + page.incr.stats.layout_incremental;
        if page.snap_layouts == layouts {
            return;
        }
        page.snap_layouts = layouts;
        let mut containers: Vec<Option<NodeId>> = Vec::new();
        if page.doc.html_element().and_then(|h| page.styles.get(h)).and_then(|s| snap_type(s)).is_some_and(|t| t.2) {
            containers.push(None);
        }
        collect_containers(&page.layout.root, &mut containers);
        let mut seen = Vec::new();
        for c in containers {
            // (A smooth scroll goes on through layout changes.)
            if page.hold_snap(c) {
                if let Ok(i) = page.snap_sigs.binary_search_by_key(&c, |s| s.node) {
                    seen.push(page.snap_sigs[i].clone());
                }
                continue;
            }
            let cur = match c {
                None => page.page_scroll,
                Some(n) => match page.layout.box_of(&page.doc, n) {
                    Some(b) => b.scroll_offset,
                    None => continue,
                },
            };
            let found = page.snap_sigs.binary_search_by_key(&c, |s| s.node).ok().map(|i| page.snap_sigs[i].clone());
            let follow = found.as_ref().map(|s| &s.aligned);
            let Some(Snapped { hash: sig, pos, aligned, .. }) = self.snap_compute(page, c, cur, None, follow) else { continue };
            let changed = found.as_ref().is_none_or(|s| s.hash != sig);
            let aligned = match &found {
                Some(s) if !changed => s.aligned.clone(),
                Some(s) => {
                    self.queue_snap_change(page, c, &s.aligned, &aligned);
                    aligned
                }
                None => aligned,
            };
            seen.push(SnapSignature { node: c, hash: sig, layout: layouts, aligned });
            if !changed || pos == cur {
                continue;
            }
            match c {
                None => {
                    page.page_scroll = pos;
                    page.requested_scroll = Some(pos);
                    page.scroll_anchored = true;
                    page.script.scroll_event_pending = true;
                    page.incr.dl_dirty = true;
                }
                Some(n) => {
                    self.apply_scroll_offset(page, n, pos);
                    if self.scripting { page.script.queue_element_scroll(&page.doc, n); }
                }
            }
        }
        // The others that were noted: proximity containers keep their
        // targets, and one that stopped snapping loses them.
        for mut old in std::mem::take(&mut page.snap_sigs) {
            let style = old.node.or_else(|| page.doc.html_element()).filter(|&n| page.doc.is_connected(n)).and_then(|n| page.styles.get(n));
            let Some(style) = style else { continue };
            if seen.iter().any(|s| s.node == old.node) {
                continue;
            }
            if snap_type(style).is_none() {
                self.queue_snap_change(page, old.node, &old.aligned, &Default::default());
                old.aligned = Default::default();
                old.hash = 0;
            }
            seen.push(old);
        }
        seen.sort_unstable_by_key(|s| s.node);
        page.snap_sigs = seen;
    }

    /// Record where a scroll left a snap container: its selected targets
    /// changing fires the snap events.
    pub(crate) fn note_snap_targets(&self, page: &mut Page, node: Option<NodeId>) {
        if page.snapping || !page.incr.layout_current() {
            return;
        }
        let current = match node {
            None => page.page_scroll,
            Some(n) => match page.layout.box_of(&page.doc, n) {
                Some(b) if b.scroll_container => b.scroll_offset,
                _ => return,
            },
        };
        let Some(Snapped { hash, pos, aligned, mandatory }) = self.snap_compute(page, node, current, None, None) else { return };
        // A position between areas of a mandatory container is on the way
        // to one.
        if mandatory && ((pos.0 - current.0).abs() > 0.5 || (pos.1 - current.1).abs() > 0.5) {
            return;
        }
        let layout = page.incr.stats.layout_full + page.incr.stats.layout_incremental;
        match page.snap_sigs.binary_search_by_key(&node, |s| s.node) {
            Ok(i) => {
                let old = std::mem::replace(&mut page.snap_sigs[i].aligned, aligned.clone());
                page.snap_sigs[i].hash = hash;
                self.queue_snap_change(page, node, &old, &aligned);
            }
            Err(i) => {
                self.queue_snap_change(page, node, &Default::default(), &aligned);
                page.snap_sigs.insert(i, SnapSignature { node, hash, layout, aligned });
            }
        }
    }

    fn queue_snap_change(&self, page: &mut Page, node: Option<NodeId>, old: &[Vec<NodeId>; 2], new: &[Vec<NodeId>; 2]) {
        if !self.scripting || old == new {
            return;
        }
        // (Targets in shadow trees are retargeted to the container's tree.)
        let root = page.doc.tree_root(node.unwrap_or(rabbithole_dom::Document::ROOT));
        let retarget = |mut t: NodeId| {
            while page.doc.tree_root(t) != root {
                let Some(host) = page.doc.shadow_host(page.doc.tree_root(t)) else { break };
                t = host;
            }
            t
        };
        let pick = |a: &[Vec<NodeId>; 2]| (selected_target(page, &a[0], &a[1]), selected_target(page, &a[1], &a[0]));
        let (was, (x, y)) = (pick(old), pick(new));
        if was == (x, y) {
            return;
        }
        let vertical = node.or_else(|| page.doc.html_element()).and_then(|n| page.styles.get(n)).is_some_and(|s| s.writing_mode.is_vertical());
        let (block, inline) = if vertical { (x, y) } else { (y, x) };
        page.snap_changes.retain(|c| c.node != node);
        page.snap_changes.push(SnapChange { node, block: block.map(retarget), inline: inline.map(retarget) });
    }

    /// The signature of a container's snap positions and where `to` lands.
    /// `follow` are the areas aligned before a layout change: the preferred
    /// one that still exists decides the position of its axis.
    fn snap_compute(&self, page: &Page, node: Option<NodeId>, to: (f32, f32), from: Option<(f32, f32)>, follow: Option<&[Vec<NodeId>; 2]>) -> Option<Snapped> {
        let html = page.doc.html_element()?;
        let style = page.styles.get(node.unwrap_or(html))?;
        let (snap_x, snap_y, mandatory) = snap_type(style)?;
        // Compare everything in the same physical axes as the area rects.
        let (port, origin, offset, max, axes, scan_root) = match node {
            None => {
                let vp = page.viewport;
                let max = page.viewport_scroll_end();
                ((vp.width, vp.height), (0.0, 0.0), (0.0, 0.0), max, Default::default(), rabbithole_dom::Document::ROOT)
            }
            Some(n) => {
                let (b, p, axes) = page.layout.scrollport(&page.doc, n)?;
                // Areas fragmented into columns are not placed on the scrolling axis yet.
                if !b.scroll_container || b.style.column_count.is_some() || b.style.column_width.is_some() {
                    return None;
                }
                let area = scrolling_area(b);
                let max = b.scroll_end((b.scroll_width.max(area.0), b.scroll_height.max(area.1)));
                ((p.w, p.h), (p.x, p.y), axes.to_physical(b.scroll_offset), axes.to_physical(max), axes, n)
            }
        };
        let to = axes.to_physical(to);
        let from = from.map(|p| axes.to_physical(p));
        let edges = style.rare.as_ref().and_then(|r| r.scroll()).cloned().unwrap_or_default();
        let pad = |i: usize, base: f32| edges.padding[i].resolve(base).unwrap_or(0.0);
        // Percentages of scroll-padding are of the scrollport.
        let (pt, pr, pb, pl) = (pad(0, port.1), pad(1, port.0), pad(2, port.1), pad(3, port.0));
        let (port_w, port_h) = ((port.0 - pl - pr).max(0.0), (port.1 - pt - pb).max(0.0));
        let vertical = style.writing_mode.is_vertical();
        let shift = (offset.0 - origin.0, offset.1 - origin.1);

        let dx = clamp_scroll(to.0, max.0);
        let dy = clamp_scroll(to.1, max.1);
        let mut areas: Vec<(AreaAxis, AreaAxis)> = Vec::new();
        let mut nodes = Vec::new();
        for d in page.doc.shadow_including_descendants(scan_root) {
            if d == html {
                continue;
            }
            let Some(st) = page.styles.get(d) else { continue };
            if st.position == Position::Fixed {
                continue;
            }
            let (ax, ay) = snap_align(st, vertical);
            if ax == Align::None && ay == Align::None {
                continue;
            }
            let Some(r) = snap_area(page, html, node, d, st) else { continue };
            let stop = keyword_props::declared(st, "scroll-snap-stop") == Some("always");
            let m = st.rare.as_ref().and_then(|r| r.scroll()).map(|e| e.margin).unwrap_or([0.0; 4]);
            // CSS Scroll Snap §5.2: resolve oversized areas in their
            // own writing mode, independently on each axis.
            let ax = orient(ax, if r.w + m[3] + m[1] > port_w { st } else { style }, true);
            let ay = orient(ay, if r.h + m[0] + m[2] > port_h { st } else { style }, false);
            // (Taking the scroll offset out again leaves float noise, which
            // would move the snap position with every offset.)
            let (x, y) = crate::keyscroll::snap_to_layout_units((r.x + shift.0, r.y + shift.1));
            let mut x = AreaAxis { lo: x - m[3], hi: x + r.w + m[1], align: ax, stop, in_corridor: false };
            let y = AreaAxis { lo: y - m[0], hi: y + r.h + m[2], align: ay, stop, in_corridor: x.touches(dx + pl, port_w) };
            x.in_corridor = y.touches(dy + pt, port_h);
            areas.push((x, y));
            nodes.push(d);
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (snap_x, snap_y).hash(&mut hasher);
        for v in [port_w, port_h, pl, pt, max.0, max.1] {
            v.to_bits().hash(&mut hasher);
        }
        for (ax, ay) in &areas {
            for a in [ax, ay] {
                (a.lo.to_bits(), a.hi.to_bits(), a.align as u8).hash(&mut hasher);
            }
        }
        let sig = hasher.finish();
        // The areas of one axis; with a position on the other axis, only the
        // areas visible in the snapport there.
        let axis_list = |on_x: bool, cross: Option<f32>| -> Vec<AreaAxis> {
            // On the first pass an area outside the scroll corridor
            // needs both alignments to move into view. Once the other
            // axis is known, do not snap to an off-screen area (§5.2.1).
            let all = || areas.iter().filter_map(|(ax, ay)| {
                let (a, other) = if on_x { (*ax, *ay) } else { (*ay, *ax) };
                let both = snap_x && snap_y && other.align != Align::None;
                (both || (cross.is_none() && a.in_corridor)).then_some(a)
            }).collect::<Vec<_>>();
            let Some(p) = cross else { return all() };
            let seen: Vec<AreaAxis> = areas
                .iter()
                .filter(|(ax, ay)| if on_x { ay.touches(p + pt, port_h) } else { ax.touches(p + pl, port_w) })
                .map(|(ax, ay)| if on_x { *ax } else { *ay })
                .collect();
            if seen.iter().any(|a| a.align != Align::None) { seen } else { all() }
        };
        let (nx, ny) = if snap_x && snap_y {
            let x1 = snap_axis(dx, max.0, port_w, pl, &axis_list(true, None), mandatory, from.map(|f| f.0));
            let y1 = snap_axis(dy, max.1, port_h, pt, &axis_list(false, Some(x1)), mandatory, from.map(|f| f.1));
            let x2 = snap_axis(dx, max.0, port_w, pl, &axis_list(true, Some(y1)), mandatory, from.map(|f| f.0));
            (x2, y1)
        } else {
            (
                if snap_x { snap_axis(dx, max.0, port_w, pl, &axis_list(true, None), mandatory, from.map(|f| f.0)) } else { dx },
                if snap_y { snap_axis(dy, max.1, port_h, pt, &axis_list(false, None), mandatory, from.map(|f| f.1)) } else { dy },
            )
        };
        let port = (port_w, port_h);
        let pad = (pl, pt);
        let mut pos = (nx, ny);
        if let Some(old) = follow {
            let followed = |on_x: bool| {
                let (old, other) = if on_x { (&old[0], &old[1]) } else { (&old[1], &old[0]) };
                let present: Vec<NodeId> = old.iter().copied().filter(|n| nodes.iter().position(|m| m == n).is_some_and(|i| if on_x { areas[i].0.align } else { areas[i].1.align } != Align::None)).collect();
                let chosen = selected_target(page, &present, other)?;
                let i = nodes.iter().position(|&m| m == chosen)?;
                let (a, pad, port, at, max) = if on_x { (areas[i].0, pad.0, port.0, dx, max.0) } else { (areas[i].1, pad.1, port.1, dy, max.1) };
                // Any position covering an area larger than the snapport
                // keeps it snapped: move as little as that needs.
                if a.hi - a.lo > port {
                    // (One still covered is left to the usual rules, where
                    // the areas inside it interrupt the coverage.)
                    if a.lo - pad <= at && a.hi - pad - port >= at {
                        return None;
                    }
                    return Some((clamp_scroll(at.clamp(a.lo - pad, a.hi - pad - port), max), i));
                }
                Some((clamp_scroll(a.aligned(pad, port), max), i))
            };
            let x = if snap_x { followed(true) } else { None };
            let mut y = if snap_y { followed(false) } else { None };
            // Both cannot be followed when one would leave the other's
            // area out of view: the second axis is snapped again.
            if let (Some((x, i)), Some((at_y, j))) = (x, y) {
                if !areas[i].1.touches(at_y + pad.1, port.1) || !areas[j].0.touches(x + pad.0, port.0) {
                    y = None;
                    pos.1 = snap_axis(dy, max.1, port.1, pad.1, &axis_list(false, Some(x)), mandatory, None);
                }
            }
            pos.0 = x.map_or(pos.0, |x| x.0);
            pos.1 = y.map_or(pos.1, |y| y.0);
        }
        let aligned_at = |on_x: bool| -> Vec<NodeId> {
            if !(if on_x { snap_x } else { snap_y }) {
                return Vec::new();
            }
            areas.iter().zip(&nodes).filter(|((ax, ay), _)| {
                let (a, b, pad, port, at, max, cross, cross_pad, cross_port) = if on_x {
                    (ax, ay, pad.0, port.0, pos.0, max.0, pos.1, pad.1, port.1)
                } else {
                    (ay, ax, pad.1, port.1, pos.1, max.1, pos.0, pad.0, port.0)
                };
                let covers = a.hi - a.lo > port && a.lo - pad <= at + 0.5 && a.hi - pad - port >= at - 0.5;
                a.align != Align::None && b.touches(cross + cross_pad, cross_port) && (covers || (clamp_scroll(a.aligned(pad, port), max) - at).abs() < 0.5)
            }).map(|(_, &n)| n).collect()
        };
        let aligned = [aligned_at(true), aligned_at(false)];
        Some(Snapped { hash: sig, pos: axes.to_layout(pos), aligned, mandatory })
    }
}

/// The scroll containers under `b` with a mandatory `scroll-snap-type`.
fn collect_containers(b: &rabbithole_layout::LayoutBox, out: &mut Vec<Option<NodeId>>) {
    if b.scroll_container && b.node.is_some() && snap_type(&b.style).is_some_and(|t| t.2) {
        out.push(b.node);
    }
    for c in &b.children {
        collect_containers(c, out);
    }
}

/// A snap target belongs to its nearest scrolling ancestor, skipping
/// boxes escaped by absolute positioning. Check for transforms on this
/// walk so an ordinary target needs no matrix work or extra traversal.
/// The scroll container whose snap area `d` is (`None`: the viewport), and
/// whether a transform stands between them.
fn area_container(page: &Page, html: NodeId, d: NodeId, style: &ComputedStyle) -> (Option<NodeId>, bool) {
    let mut escaping = style.position == Position::Absolute;
    let mut transformed = style.has_transform();
    let mut container = None;
    let mut cur = page.doc.flat_parent(d);
    while let Some(a) = cur {
        if let Some(st) = page.styles.get(a) {
            transformed |= st.transform3d.is_some();
            if escaping && st.establishes_abs_containing_block() {
                escaping = false;
            }
            if a != html && !escaping && page.layout.box_of(&page.doc, a).is_some_and(|b| b.scroll_container) {
                container = Some(a);
                break;
            }
            transformed |= st.has_transform();
        }
        if a == html {
            break;
        }
        cur = page.doc.flat_parent(a);
    }
    (container, transformed)
}

fn snap_area(page: &Page, html: NodeId, port: Option<NodeId>, d: NodeId, style: &ComputedStyle) -> Option<rabbithole_gfx::Rect> {
    let (container, transformed) = area_container(page, html, d, style);
    if container != port {
        return None;
    }
    let r = page.layout_rect_of(d)?;
    if transformed { crate::geometry::transformed_snap_area(page, d, port, r) } else { Some(r) }
}

/// What `scroll-state()` queries see of a container that its own box does
/// not say, as of the last rendering update.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(crate) struct ScrollSnapshot {
    /// Physical sides a sticky container is stuck to.
    pub(crate) stuck: [bool; 4],
    /// Selected as the horizontal / vertical snap target.
    pub(crate) snapped: [bool; 2],
    /// The viewport's scrollable sides, for the root element.
    pub(crate) root_scrollable: Option<[bool; 4]>,
}

fn scroll_snapshots(page: &Page) -> HashMap<NodeId, ScrollSnapshot> {
    let html = page.doc.html_element();
    let targets: Vec<(Option<NodeId>, Option<NodeId>)> = page.snap_sigs.iter()
        .map(|s| (selected_target(page, &s.aligned[0], &s.aligned[1]), selected_target(page, &s.aligned[1], &s.aligned[0])))
        .collect();
    let mut out = HashMap::new();
    for (&n, _) in page.state.containers.iter().filter(|(_, c)| c.scroll_state.is_some()) {
        let mut s = ScrollSnapshot::default();
        if page.styles.get(n).is_some_and(|st| st.position == Position::Sticky) {
            let (dx, dy) = page.layout.sticky_offset_in_document(&page.doc, n, page.page_scroll);
            s.stuck = [dy > 0.01, dx < -0.01, dy < -0.01, dx > 0.01];
        }
        s.snapped = [targets.iter().any(|t| t.0 == Some(n)), targets.iter().any(|t| t.1 == Some(n))];
        if Some(n) == html {
            // (The horizontal end is negative when the page extends to the left.)
            let (end, (x, y)) = (page.viewport_scroll_end(), page.page_scroll);
            s.root_scrollable = Some([y > 0.5, x < end.0.max(0.0) - 0.5, y < end.1 - 0.5, x > end.0.min(0.0) + 0.5]);
        }
        out.insert(n, s);
    }
    out
}

/// What `scroll-initial-target` keeps: the containers something else has
/// scrolled, which it leaves alone from then on (`None`: the viewport).
#[derive(Default)]
pub(crate) struct InitialScroll {
    layouts: u64,
    scrolled: std::collections::HashSet<Option<NodeId>>,
}

impl InitialScroll {
    pub(crate) fn note_scroll(&mut self, node: Option<NodeId>) {
        self.scrolled.insert(node);
    }
}

/// Where `node` is scrolled to show the area of its descendant `d`, in
/// layout axes: aligned as `scroll-snap-align` says, `start` without it,
/// within `scroll-margin` and `scroll-padding`.
fn initial_position(page: &Page, html: NodeId, node: Option<NodeId>, d: NodeId, st: &ComputedStyle) -> Option<(f32, f32)> {
    let style = page.styles.get(node.unwrap_or(html))?;
    let (port, origin, offset, max, axes) = match node {
        None => {
            let vp = page.viewport;
            ((vp.width, vp.height), (0.0, 0.0), (0.0, 0.0), page.viewport_scroll_end(), rabbithole_layout::tree::ScrollAxes::default())
        }
        Some(n) => {
            let (b, p, axes) = page.layout.scrollport(&page.doc, n)?;
            if !b.scroll_container {
                return None;
            }
            let area = scrolling_area(b);
            let max = b.scroll_end((b.scroll_width.max(area.0), b.scroll_height.max(area.1)));
            ((p.w, p.h), (p.x, p.y), axes.to_physical(b.scroll_offset), axes.to_physical(max), axes)
        }
    };
    let r = snap_area(page, html, node, d, st)?;
    let edges = style.rare.as_ref().and_then(|r| r.scroll()).cloned().unwrap_or_default();
    let pad = |i: usize, base: f32| edges.padding[i].resolve(base).unwrap_or(0.0);
    let (pt, pr, pb, pl) = (pad(0, port.1), pad(1, port.0), pad(2, port.1), pad(3, port.0));
    let (port_w, port_h) = ((port.0 - pl - pr).max(0.0), (port.1 - pt - pb).max(0.0));
    let m = st.rare.as_ref().and_then(|r| r.scroll()).map(|e| e.margin).unwrap_or([0.0; 4]);
    let (ax, ay) = snap_align(st, style.writing_mode.is_vertical());
    let start = |a: Align| if a == Align::None { Align::Start } else { a };
    let ax = orient(start(ax), if r.w + m[3] + m[1] > port_w { st } else { style }, true);
    let ay = orient(start(ay), if r.h + m[0] + m[2] > port_h { st } else { style }, false);
    let (x, y) = (r.x + offset.0 - origin.0, r.y + offset.1 - origin.1);
    let x = AreaAxis { lo: x - m[3], hi: x + r.w + m[1], align: ax, stop: false, in_corridor: false };
    let y = AreaAxis { lo: y - m[0], hi: y + r.h + m[2], align: ay, stop: false, in_corridor: false };
    Some(axes.to_layout((clamp_scroll(x.aligned(pl, port_w), max.0), clamp_scroll(y.aligned(pt, port_h), max.1))))
}

impl crate::Engine {
    /// CSS Conditional 5: the scroll state queried is a snapshot taken as
    /// the rendering updates; one that changed restyles its container.
    pub(crate) fn update_scroll_states(&self, page: &mut Page) {
        // (The containers of the last layout: other pages do no work here.)
        if !page.incr.has_containers || !page.state.containers.values().any(|c| c.scroll_state.is_some()) {
            return;
        }
        self.flush_layout(page);
        self.resnap_after_layout(page);
        let found = scroll_snapshots(page);
        if found != page.scroll_snapshots {
            page.scroll_snapshots = found;
            page.incr.invalidate_layout();
            self.flush_layout(page);
        }
    }

    /// CSS Scroll Snap 2 §scroll-initial-target: until something else
    /// scrolls a container, it shows the first of its targets in tree order.
    pub(crate) fn scroll_to_initial_targets(&self, page: &mut Page) {
        if !page.incr.has_initial_target {
            return;
        }
        let layouts = page.incr.stats.layout_full + page.incr.stats.layout_incremental;
        if page.initial_scroll.layouts == layouts {
            return;
        }
        page.initial_scroll.layouts = layouts;
        let Some(html) = page.doc.html_element() else { return };
        let targets: Vec<NodeId> = page.doc.shadow_including_descendants(rabbithole_dom::Document::ROOT).into_iter()
            .filter(|&d| d != html && page.styles.get(d).is_some_and(|s| keyword_props::declared(s, "scroll-initial-target") == Some("nearest")))
            .collect();
        let mut done: Vec<Option<NodeId>> = Vec::new();
        for d in targets {
            // Moving an outer container lays out again: read afresh.
            let Some(st) = page.styles.get(d) else { continue };
            if page.layout_rect_of(d).is_none() {
                continue;
            }
            let container = area_container(page, html, d, st).0;
            if done.contains(&container) || page.initial_scroll.scrolled.contains(&container) {
                continue;
            }
            let current = match container {
                None => page.page_scroll,
                Some(n) => match page.layout.box_of(&page.doc, n) {
                    Some(b) => b.scroll_offset,
                    None => continue,
                },
            };
            let Some(pos) = initial_position(page, html, container, d, st) else { continue };
            done.push(container);
            if pos == current {
                continue;
            }
            match container {
                None => {
                    page.page_scroll = pos;
                    page.requested_scroll = Some(pos);
                    page.scroll_anchored = true;
                    page.script.scroll_event_pending = true;
                    page.incr.dl_dirty = true;
                }
                Some(n) => {
                    self.apply_scroll_offset(page, n, pos);
                    if self.scripting { page.script.queue_element_scroll(&page.doc, n); }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(lo: f32, hi: f32, align: Align) -> AreaAxis {
        AreaAxis { lo, hi, align, stop: false, in_corridor: false }
    }

    #[test]
    fn mandatory_snaps_to_the_closest_start() {
        let areas = [area(0.0, 600.0, Align::Start), area(1000.0, 1600.0, Align::Start)];
        assert_eq!(snap_axis(800.0, 3200.0, 800.0, 0.0, &areas, true, None), 1000.0);
        assert_eq!(snap_axis(300.0, 3200.0, 800.0, 0.0, &areas, true, None), 0.0);
    }

    #[test]
    fn a_reversed_range_keeps_covering_positions_and_stops_before_passing_an_area() {
        let covers = [area(-350., 100., Align::End)];
        assert_eq!(snap_axis(-120., -300., 100., 0., &covers, true, None), -120.);
        let steps = [AreaAxis { stop: true, ..area(-100., 0., Align::End) }, area(-250., -150., Align::End)];
        assert_eq!(snap_axis(-225., -300., 100., 0., &steps, true, Some(0.)), -100.);
        assert_eq!(snap_axis(-225., -300., 100., 0., &steps, true, None), -250.);
        assert_eq!(snap_axis(-225., -210., 100., 0., &steps, true, None), -210.);
    }

    #[test]
    fn touching_an_oversized_area_uses_the_closest_covering_edge() {
        let seek = |x, align| snap_axis(x, 300., 60., 0., &[area(100., 180., align)], true, None);
        assert_eq!(seek(39., Align::End), 120.);
        assert_eq!(seek(40., Align::End), 100.);
        assert_eq!(seek(110., Align::End), 110.);
        assert_eq!(seek(180., Align::Start), 120.);
        assert_eq!(seek(181., Align::Start), 100.);
        let reverse = |x| snap_axis(x, -300., 60., 0., &[area(-180., -100., Align::Start)], true, None);
        assert_eq!(reverse(-99.), -180.);
        assert_eq!(reverse(-100.), -160.);
        assert_eq!(reverse(-175.), -175.);
    }

    #[test]
    fn inner_snap_areas_interrupt_coverage_on_either_side_of_the_origin() {
        let mut areas = [
            area(200., 3200., Align::Start),
            area(400., 600., Align::Start),
            area(800., 1000., Align::Start),
            area(1400., 1600., Align::Start),
        ];
        let seek = |x, items: &[AreaAxis]| snap_axis(x, 3500., 500., 0., items, true, None);
        assert_eq!(seek(450., &areas), 400.);
        assert_eq!(seek(950., &areas), 1000.);
        assert_eq!(seek(1650., &areas), 1650.);
        areas[0].align = Align::Center;
        assert_eq!(seek(960., &areas), 950.);
        areas[0].align = Align::End;
        assert_eq!(seek(960., &areas), 900.);
        areas[0].align = Align::Start;
        let reversed = areas.map(|a| area(500. - a.hi, 500. - a.lo, Align::End));
        assert_eq!(snap_axis(-450., -3500., 500., 0., &reversed, true, None), -400.);
        assert_eq!(snap_axis(-950., -3500., 500., 0., &reversed, true, None), -1000.);
        areas[2].align = Align::None;
        assert_eq!(seek(850., &areas), 850.);
    }

    #[test]
    fn proximity_only_snaps_when_close() {
        let areas = [area(1000.0, 1200.0, Align::Start)];
        assert_eq!(snap_axis(100.0, 3000.0, 600.0, 0.0, &areas, false, None), 100.0);
        assert_eq!(snap_axis(900.0, 3000.0, 600.0, 0.0, &areas, false, None), 1000.0);
    }

    #[test]
    fn padding_and_alignment_move_the_position() {
        let areas = [area(500.0, 700.0, Align::End), area(1000.0, 1200.0, Align::Center)];
        // End: 700 - pad(50) - port(400) = 250.
        assert_eq!(snap_axis(240.0, 2000.0, 400.0, 50.0, &areas[..1], true, None), 250.0);
        // Center: 1100 - 50 - 200 = 850.
        assert_eq!(snap_axis(900.0, 2000.0, 400.0, 50.0, &areas[1..], true, None), 850.0);
    }

    #[test]
    fn positions_clamp_to_the_scroll_range_and_covering_areas_do_not_pull() {
        let areas = [area(3000.0, 3200.0, Align::Start)];
        assert_eq!(snap_axis(0.0, 500.0, 400.0, 0.0, &areas, true, None), 500.0);
        let big = [area(0.0, 2000.0, Align::Start)];
        assert_eq!(snap_axis(700.0, 2000.0, 400.0, 0.0, &big, true, None), 700.0);
    }

    #[test]
    fn a_relative_scroll_does_not_pass_an_always_area() {
        let mut stop = area(100.0, 150.0, Align::Start);
        stop.stop = true;
        let areas = [area(0.0, 50.0, Align::Start), stop, area(200.0, 250.0, Align::Start)];
        assert_eq!(snap_axis(300.0, 2000.0, 400.0, 0.0, &areas, true, Some(0.0)), 100.0);
        // An absolute scroll takes the closest position whatever it passes.
        assert_eq!(snap_axis(300.0, 2000.0, 400.0, 0.0, &areas, true, None), 200.0);
    }
}
