//! Overflow scrollers as tiled layers (`RH_TILES=1`, off with
//! `RH_TILES_NO_SCROLLERS=1`): the pieces of a plan run and the comparison of
//! a scroller's items between two scroll offsets.
//!
//! A scroll container paints its contents translated by `-offset` inside an
//! overflow clip scope (one per paint phase of its stacking context). To keep
//! its pixels while it scrolls, the run that holds those scopes is cut into
//! pieces painted one above the other: what comes before the scroller, the
//! scroller, and what comes after it. The scopes that enclose the scroller
//! (clips, translations, a fixed group) are opened again around each piece
//! and closed at its end, so each piece paints exactly what it painted inside
//! the run, and source-over composition of the pieces in order gives the same
//! pixels as the run. A piece's items that are not in the scroller's scopes
//! must not overlap the scroller's box (they are moved before it); a scroller
//! whose scopes hold anything but plain drawing and clips (groups, filters,
//! fixed boxes, a sticky or transformed box, animated images), or whose
//! enclosing scopes are not plain clips and translations, stays in its run.

use rabbithole_engine::gfx::{Paint, Rect};
use rabbithole_engine::layout::{items_bounds, DisplayItem, LayerKind, ScrollerSpan};
use std::borrow::Cow;
use std::collections::HashMap;

/// Largest difference of a coordinate (CSS px) still taken for a translation
/// of the same item: layout adds the scroll step to every box.
const SHIFT_TOL: f32 = 2e-3;

/// One layer of tiles: a plan run, or a scroller cut out of one.
pub(super) struct Piece<'a> {
    pub kind: LayerKind,
    pub items: Cow<'a, [DisplayItem]>,
    pub scroller: Option<ScrollerPiece>,
    /// The box a compositor filters below this layer.
    pub live: Option<std::sync::Arc<rabbithole_engine::layout::paint::LiveBackdrop>>,
}

/// What a scroller piece is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ScrollerPiece {
    /// The box the contents are clipped to, in the run's coordinates (CSS px).
    pub clip: Rect,
    /// The scroll offset the items are painted at (CSS px).
    pub offset: (f32, f32),
    /// The scroller's own items inside `Piece::items`: after the scopes that
    /// enclose it, before the ones that close them.
    pub inner: (usize, usize),
}

fn delta(it: &DisplayItem) -> i32 {
    use DisplayItem as D;
    match it {
        D::PushClip(_) | D::PushClipRounded(..) | D::PushClipPath { .. } | D::PushTransform(_) | D::PushLayer(_) | D::PushFixed => 1,
        D::PopClip | D::PopTransform | D::PopLayer(_) | D::PopFixed => -1,
        _ => 0,
    }
}

fn is_scope(it: &DisplayItem) -> bool {
    delta(it) != 0
}

/// Balanced: every scope opened inside is closed inside, none closed that was opened outside.
pub(super) fn balanced(items: &[DisplayItem]) -> bool {
    let mut d = 0;
    for it in items {
        d += delta(it);
        if d < 0 {
            return false;
        }
    }
    d == 0
}

fn is_anchor(it: &DisplayItem) -> bool {
    use DisplayItem as D;
    matches!(it, D::Rect { .. } | D::RectRadii { .. } | D::Border { .. } | D::BoxShadow { .. } | D::Text { .. } | D::Image { .. } | D::ImageTiled { .. } | D::Line { .. })
}

fn is_translation(m: &[f32; 6]) -> bool {
    m.iter().all(|v| v.is_finite()) && m[0] == 1.0 && m[1] == 0.0 && m[2] == 0.0 && m[3] == 1.0
}

/// Items a scroller piece can hold: plain drawing, clips and translations.
fn supported(it: &DisplayItem) -> bool {
    use DisplayItem as D;
    match it {
        D::Rect { .. } | D::RectRadii { .. } | D::Border { .. } | D::BoxShadow { .. } | D::Text { .. } | D::Line { .. } | D::PushClip(_) | D::PushClipRounded(..) | D::PopClip => true,
        D::Image { image, .. } | D::ImageTiled { image, .. } => !image.is_animated(),
        // (A translation inside the scroller is a sticky box or a transformed one: its own offset does
        // not follow the scroll, so the contents are not a translation of the old ones.)
        _ => false,
    }
}

fn near(p: f32, q: f32, d: f32) -> bool {
    (q - (p + d)).abs() <= SHIFT_TOL + 1e-6 * p.abs().max(q.abs())
}

fn paint_shifted(a: &Paint, b: &Paint, dx: f32, dy: f32) -> bool {
    let pt = |p: &rabbithole_engine::gfx::Point, q: &rabbithole_engine::gfx::Point| near(p.x, q.x, dx) && near(p.y, q.y, dy);
    match (a, b) {
        (Paint::Solid(c1), Paint::Solid(c2)) => c1 == c2,
        (Paint::Linear { start: s1, end: e1, stops: t1, repeat: r1 }, Paint::Linear { start: s2, end: e2, stops: t2, repeat: r2 }) => pt(s1, s2) && pt(e1, e2) && t1 == t2 && r1 == r2,
        (Paint::Radial { center: c1, rx: x1, ry: y1, stops: t1, repeat: r1 }, Paint::Radial { center: c2, rx: x2, ry: y2, stops: t2, repeat: r2 }) => pt(c1, c2) && near(*x1, *x2, 0.0) && near(*y1, *y2, 0.0) && t1 == t2 && r1 == r2,
        (Paint::Conic { center: c1, angle: a1, stops: t1, repeat: r1 }, Paint::Conic { center: c2, angle: a2, stops: t2, repeat: r2 }) => pt(c1, c2) && a1 == a2 && t1 == t2 && r1 == r2,
        _ => false,
    }
}

/// Does `b` paint what `a` paints moved by (`dx`, `dy`) CSS px? Only the
/// items a scroller piece can hold are ever equal.
pub(super) fn shifted_eq(a: &DisplayItem, b: &DisplayItem, dx: f32, dy: f32) -> bool {
    use DisplayItem as D;
    let same = |p: f32, q: f32| near(p, q, 0.0);
    let rect = |r: &Rect, s: &Rect| near(r.x, s.x, dx) && near(r.y, s.y, dy) && same(r.w, s.w) && same(r.h, s.h);
    match (a, b) {
        (D::Rect { rect: r1, color: c1, radius: q1 }, D::Rect { rect: r2, color: c2, radius: q2 }) => rect(r1, r2) && c1 == c2 && same(*q1, *q2),
        (D::RectRadii { rect: r1, radii: q1, paint: p1 }, D::RectRadii { rect: r2, radii: q2, paint: p2 }) => rect(r1, r2) && q1 == q2 && paint_shifted(p1, p2, dx, dy),
        (D::Border { rect: r1, widths: w1, colors: c1, styles: s1, radii: q1 }, D::Border { rect: r2, widths: w2, colors: c2, styles: s2, radii: q2 }) => {
            rect(r1, r2) && w1.iter().zip(w2).all(|(p, q)| same(*p, *q)) && c1 == c2 && s1 == s2 && q1 == q2
        }
        (
            D::BoxShadow { rect: r1, radii: q1, offset: o1, blur: b1, spread: s1, color: c1, inset: i1 },
            D::BoxShadow { rect: r2, radii: q2, offset: o2, blur: b2, spread: s2, color: c2, inset: i2 },
        ) => rect(r1, r2) && q1 == q2 && o1 == o2 && same(*b1, *b2) && same(*s1, *s2) && c1 == c2 && i1 == i2,
        (
            D::Text { x: x1, y: y1, font: f1, size: z1, color: c1, text: t1, letter_spacing: l1, word_spacing: w1, shadows: h1, stroke: g1, small_caps: s1, oblique: o1 },
            D::Text { x: x2, y: y2, font: f2, size: z2, color: c2, text: t2, letter_spacing: l2, word_spacing: w2, shadows: h2, stroke: g2, small_caps: s2, oblique: o2 },
        ) => near(*x1, *x2, dx) && near(*y1, *y2, dy) && f1 == f2 && z1 == z2 && c1 == c2 && t1 == t2 && l1 == l2 && w1 == w2 && h1 == h2 && g1 == g2 && s1 == s2 && o1 == o2,
        (D::Image { rect: r1, src: s1, image: i1, opacity: o1, zoom: z1, pixelated: p1 }, D::Image { rect: r2, src: s2, image: i2, opacity: o2, zoom: z2, pixelated: p2 }) => {
            rect(r1, r2) && s1 == s2 && D::same_image_pixels(i1, *z1, i2, *z2) && o1 == o2 && p1 == p2
        }
        (
            D::ImageTiled { image: i1, area: a1, origin: g1, tile: t1, repeat_x: x1, repeat_y: y1, opacity: o1, zoom: z1, pixelated: p1 },
            D::ImageTiled { image: i2, area: a2, origin: g2, tile: t2, repeat_x: x2, repeat_y: y2, opacity: o2, zoom: z2, pixelated: p2 },
        ) => D::same_image_pixels(i1, *z1, i2, *z2) && rect(a1, a2) && near(g1.x, g2.x, dx) && near(g1.y, g2.y, dy) && t1 == t2 && x1 == x2 && y1 == y2 && o1 == o2 && p1 == p2,
        (D::Line { x0: a0, y0: b0, x1: a1, y1: b1, width: w1, color: c1, style: s1 }, D::Line { x0: a2, y0: b2, x1: a3, y1: b3, width: w2, color: c2, style: s2 }) => {
            near(*a0, *a2, dx) && near(*b0, *b2, dy) && near(*a1, *a3, dx) && near(*b1, *b3, dy) && same(*w1, *w2) && c1 == c2 && s1 == s2
        }
        (D::PushClip(r1), D::PushClip(r2)) => rect(r1, r2),
        (D::PushClipRounded(r1, q1), D::PushClipRounded(r2, q2)) => rect(r1, r2) && q1 == q2,
        (D::PopClip, D::PopClip) => true,
        _ => false,
    }
}

/// The part of the new items' region that the new items paint differently
/// from the old ones moved by (`dx`, `dy`): rectangles in the new items'
/// coordinates, or `None` when the two cannot be lined up (everything is
/// then new). Items that left the list (culled where they moved out of the
/// page) and items that came into it show as rectangles too.
pub(super) fn scroll_diff(old: &[DisplayItem], new: &[DisplayItem], dx: f32, dy: f32) -> Option<Vec<Rect>> {
    const MAX_RECTS: usize = 64;
    // How far a changed run of items may reach before the lists line up again.
    const RESYNC: usize = 48;
    let eq = |a: &DisplayItem, b: &DisplayItem| shifted_eq(a, b, dx, dy);
    if old.len() == new.len() && old.iter().zip(new).all(|(a, b)| eq(a, b)) {
        return Some(Vec::new());
    }
    let first = new.iter().position(is_anchor)?;
    let confirms = |a: usize, b: usize| {
        let n = 6.min(old.len() - a).min(new.len() - b);
        (0..n).all(|t| eq(&old[a + t], &new[b + t]))
    };
    let at = old.iter().enumerate().find(|(k, o)| eq(o, &new[first]) && confirms(*k, first)).map(|(k, _)| k)?;
    let (mut a, mut f) = (at, first);
    while a > 0 && f > 0 && eq(&old[a - 1], &new[f - 1]) {
        a -= 1;
        f -= 1;
    }
    let mut out: Vec<Rect> = Vec::new();
    // `gone`: items of the old list with no counterpart; `came`: of the new list.
    let add = |gone: &[DisplayItem], came: &[DisplayItem], out: &mut Vec<Rect>| -> Option<()> {
        if !gone.is_empty() {
            if !balanced(gone) {
                return None;
            }
            out.push(items_bounds(gone, (0.0, 0.0))?.translate(dx, dy));
        }
        if !came.is_empty() {
            if !balanced(came) {
                return None;
            }
            out.push(items_bounds(came, (0.0, 0.0))?);
        }
        (out.len() <= MAX_RECTS).then_some(())
    };
    add(&old[..a], &new[..f], &mut out)?;
    let (mut i, mut j) = (a, f);
    loop {
        while i < old.len() && j < new.len() && eq(&old[i], &new[j]) {
            i += 1;
            j += 1;
        }
        if i >= old.len() || j >= new.len() {
            break;
        }
        // Mismatch: the smallest (gone, came) pair after which the lists agree again.
        let mut found = None;
        'search: for total in 1..=2 * RESYNC {
            for p in total.saturating_sub(RESYNC)..=total.min(RESYNC) {
                let q = total - p;
                if i + p < old.len() && j + q < new.len() && eq(&old[i + p], &new[j + q]) && is_anchor(&new[j + q]) && confirms(i + p, j + q) {
                    found = Some((p, q));
                    break 'search;
                }
            }
        }
        match found {
            Some((p, q)) => {
                add(&old[i..i + p], &new[j..j + q], &mut out)?;
                i += p;
                j += q;
            }
            None => break,
        }
    }
    add(&old[i.min(old.len())..], &new[j.min(new.len())..], &mut out)?;
    Some(out)
}

/// Does no drawing item of `gap` (the items between two clip scopes of one
/// scroller, which stay in the order they are in) reach `guard`? Scopes in
/// it (the enclosing ones closed and opened again between the paint phases)
/// do not move anything, except a translation, which is refused.
fn clear_of(gap: &[DisplayItem], guard: &Rect) -> bool {
    gap.iter().all(|it| match it {
        DisplayItem::PushTransform(_) | DisplayItem::PushFixed | DisplayItem::PushLayer(_) => false,
        it if is_scope(it) => true,
        it => matches!(items_bounds(std::slice::from_ref(it), (0.0, 0.0)), Some(r) if r.intersect(guard).is_empty()),
    })
}

/// The piece of `items` (a run of the plan, `base` the index of its first
/// item in the list `spans` refer to) that holds no scroller, or the pieces
/// the run is cut into around its scrollers. At most `limit` pieces.
pub(super) fn split_run<'a>(kind: LayerKind, items: &'a [DisplayItem], base: usize, spans: &[ScrollerSpan], limit: usize) -> Vec<Piece<'a>> {
    let whole = || vec![Piece { kind, items: Cow::Borrowed(items), scroller: None, live: None }];
    if spans.is_empty() || !matches!(kind, LayerKind::Fixed | LayerKind::Scroll) {
        return whole();
    }
    // The spans that lie in the run and are still the clip scopes they were recorded as.
    let mut valid: Vec<(usize, usize, &ScrollerSpan)> = Vec::new();
    for sp in spans {
        if sp.end == usize::MAX || sp.item < base || sp.end < sp.item {
            continue;
        }
        let (a, b) = (sp.item - base, sp.end - base);
        if b >= items.len() || !matches!(&items[a], DisplayItem::PushClip(r) if *r == sp.clip) || !matches!(&items[b], DisplayItem::PopClip) || !balanced(&items[a..=b]) {
            continue;
        }
        valid.push((a, b, sp));
    }
    if valid.is_empty() {
        return whole();
    }
    valid.sort_by_key(|v| v.0);
    // Group by container, ordered by first span; keep the groups that do not overlap.
    let mut order: Vec<usize> = Vec::new();
    let mut groups: HashMap<usize, Vec<(usize, usize, &ScrollerSpan)>> = HashMap::new();
    for v in &valid {
        let g = groups.entry(v.2.id).or_default();
        if g.is_empty() {
            order.push(v.2.id);
        }
        g.push(*v);
    }
    let mut accepted: Vec<&Vec<(usize, usize, &ScrollerSpan)>> = Vec::new();
    let mut reach = 0usize;
    for id in &order {
        let g = &groups[id];
        // A container that is not scrolled and holds another one (a clipping wrapper a few pixels
        // taller than its box) is not the scroller: what moves is inside it.
        if g.iter().all(|s| s.2.offset == (0.0, 0.0)) && valid.iter().any(|v| v.2.id != *id && g.iter().any(|s| s.0 < v.0 && v.1 < s.1)) {
            continue;
        }
        let (start, end) = (g[0].0, g[g.len() - 1].1);
        // Spans of one container never overlap each other (a later span nested in an earlier one is another container's).
        if (start >= reach || accepted.is_empty()) && g.windows(2).all(|w| w[0].1 < w[1].0) {
            reach = end + 1;
            accepted.push(g);
        }
    }
    // The scopes open at the start of each accepted container's first span.
    let wanted: HashMap<usize, usize> = accepted.iter().enumerate().flat_map(|(k, g)| g.iter().map(move |s| (s.0, k))).collect();
    let mut stacks: Vec<HashMap<usize, Vec<usize>>> = vec![HashMap::new(); accepted.len()];
    let mut stack: Vec<usize> = Vec::new();
    for (i, it) in items.iter().enumerate() {
        if let Some(&k) = wanted.get(&i) {
            stacks[k].insert(i, stack.clone());
        }
        match delta(it) {
            1 => stack.push(i),
            -1 => {
                stack.pop();
            }
            _ => {}
        }
    }
    struct Cut {
        spans: Vec<(usize, usize)>,
        /// The scopes open at the first span, and at the last one.
        stack: Vec<usize>,
        end_stack: Vec<usize>,
        clip: Rect,
        offset: (f32, f32),
    }
    let mut cuts: Vec<Cut> = Vec::new();
    'groups: for (k, g) in accepted.iter().enumerate() {
        let stack = &stacks[k][&g[0].0];
        // Every span sits in the same scopes (opened again for each paint phase).
        let resolve = |st: &Vec<usize>| -> Vec<DisplayItem> { st.iter().map(|&i| items[i].clone()).collect() };
        let first = resolve(stack);
        if g.iter().any(|s| !rabbithole_engine::layout::DisplayList::same_fixed_items(&first, &resolve(&stacks[k][&s.0]))) {
            continue;
        }
        let end_stack = stacks[k][&g[g.len() - 1].0].clone();
        // Enclosing scopes: clips, translations, one fixed group at the top of a fixed run.
        let mut shift = (0.0f32, 0.0f32);
        for (depth, &at) in stack.iter().enumerate() {
            match &items[at] {
                DisplayItem::PushClip(_) | DisplayItem::PushClipRounded(..) | DisplayItem::PushClipPath { .. } => {}
                DisplayItem::PushTransform(m) if is_translation(m) => {
                    shift.0 += m[4];
                    shift.1 += m[5];
                }
                DisplayItem::PushFixed if kind == LayerKind::Fixed && depth == 0 => {}
                _ => continue 'groups,
            }
        }
        let clip = g[0].2.clip.translate(shift.0, shift.1);
        if !(clip.w > 0.0 && clip.h > 0.0 && clip.x.is_finite() && clip.y.is_finite() && clip.w.is_finite() && clip.h.is_finite()) || !shift.0.is_finite() || !shift.1.is_finite() {
            continue;
        }
        // What is inside is plain drawing.
        let mut anchors = 0;
        for s in g.iter() {
            let inner = &items[s.0 + 1..s.1];
            if !inner.iter().all(supported) {
                continue 'groups;
            }
            anchors += inner.iter().filter(|i| is_anchor(i)).count();
        }
        if anchors == 0 {
            continue;
        }
        // What lies between the spans moves before the scroller: it must not touch its box.
        let guard = g[0].2.clip;
        for w in g.windows(2) {
            if !clear_of(&items[w[0].1 + 1..w[1].0], &guard) {
                continue 'groups;
            }
        }
        cuts.push(Cut { spans: g.iter().map(|s| (s.0, s.1)).collect(), stack: stack.clone(), end_stack, clip, offset: g[0].2.offset });
    }
    // Before, scroller, after: two pieces and the scroller per cut at most.
    if cuts.is_empty() || 1 + 2 * cuts.len() > limit {
        return whole();
    }
    let reopen = |stack: &[usize]| -> Vec<DisplayItem> { stack.iter().map(|&i| items[i].clone()).collect() };
    let closers = |stack: &[usize]| -> Vec<DisplayItem> {
        stack.iter().rev().map(|&i| match &items[i] {
            DisplayItem::PushTransform(_) => DisplayItem::PopTransform,
            DisplayItem::PushFixed => DisplayItem::PopFixed,
            _ => DisplayItem::PopClip,
        }).collect()
    };
    let drawing = |v: &[DisplayItem]| v.iter().any(|i| !is_scope(i));
    let mut pieces: Vec<Piece<'a>> = Vec::new();
    let mut cur: Vec<DisplayItem> = Vec::new();
    let mut pos = 0usize;
    for cut in &cuts {
        let (first, last) = (cut.spans[0].0, cut.spans[cut.spans.len() - 1].1);
        cur.extend(items[pos..first].iter().cloned());
        // What lies between the spans stays as it is (scopes closed and opened again included).
        for w in cut.spans.windows(2) {
            cur.extend(items[w[0].1 + 1..w[1].0].iter().cloned());
        }
        cur.extend(closers(&cut.end_stack));
        if drawing(&cur) {
            pieces.push(Piece { kind, items: Cow::Owned(std::mem::take(&mut cur)), scroller: None, live: None });
        }
        let mut inside = reopen(&cut.stack);
        let a = inside.len();
        for s in &cut.spans {
            inside.extend(items[s.0 + 1..s.1].iter().cloned());
        }
        let b = inside.len();
        inside.extend(closers(&cut.stack));
        pieces.push(Piece { kind, items: Cow::Owned(inside), scroller: Some(ScrollerPiece { clip: cut.clip, offset: cut.offset, inner: (a, b) }), live: None });
        cur = reopen(&cut.end_stack);
        pos = last + 1;
    }
    cur.extend(items[pos..].iter().cloned());
    if drawing(&cur) {
        pieces.push(Piece { kind, items: Cow::Owned(cur), scroller: None, live: None });
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_engine::gfx::Color;

    #[test]
    fn shifted_tiles_reuse_static_pixels_but_check_vector_zoom() {
        use rabbithole_engine::gfx::{image::{Vector, VectorRender}, Image, Point};
        use std::sync::Arc;
        struct Probe;
        impl VectorRender for Probe {
            fn render(&self, _: f32, _: f32, _: f32) -> Option<Image> { None }
        }
        let mut image = Image::new(1, 1, vec![0; 4]);
        let raster = Arc::new(image.clone());
        image.vector = Some(Arc::new(Vector::new(None, None, None, Box::new(Probe))));
        let vector = Arc::new(image);
        let items = |image: &Arc<Image>, zoom, y| {
            let rect = Rect::new(10.0, y, 40.0, 20.0);
            let src = Rect::new(0.0, 0.0, 1.0, 1.0);
            [
                DisplayItem::Image { rect, src, image: image.clone(), opacity: 1.0, zoom, pixelated: false },
                DisplayItem::ImageTiled {
                    image: image.clone(), area: rect, origin: Point { x: 10.0, y }, tile: (10.0, 10.0),
                    repeat_x: true, repeat_y: true, opacity: 1.0, zoom, pixelated: false,
                },
            ]
        };
        for (image, zoom, reuse) in [(&vector, 1.0, true), (&vector, 2.0, false), (&raster, 2.0, true)] {
            for (a, b) in items(image, 1.0, 20.0).iter().zip(items(image, zoom, 15.0)) {
                assert_eq!(shifted_eq(a, &b, 0.0, -5.0), reuse);
            }
        }
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> DisplayItem {
        DisplayItem::Rect { rect: Rect::new(x, y, w, h), color: Color::rgb(200, 10, 10), radius: 0.0 }
    }

    fn text(x: f32, y: f32, s: &str) -> DisplayItem {
        DisplayItem::Text { x, y, font: rabbithole_engine::gfx::FontId(0), size: 16.0, color: Color::BLACK, text: s.into(), letter_spacing: 0.0, word_spacing: 0.0, shadows: Box::default(), stroke: None, small_caps: false, oblique: false }
    }

    #[test]
    fn outline_changes_invalidate_scrolled_text() {
        let run = |y, width, color, first| {
            let mut item = text(0.0, y, "M");
            let DisplayItem::Text { stroke, .. } = &mut item else { unreachable!() };
            *stroke = Some(rabbithole_engine::layout::tree::GlyphStroke { width, color, first });
            item
        };
        let old = run(20.0, 2.0, Color::BLACK, false);
        assert!(shifted_eq(&old, &run(15.0, 2.0, Color::BLACK, false), 0.0, -5.0));
        for new in [run(15.0, 1.0, Color::BLACK, false), run(15.0, 2.0, Color::WHITE, false), run(15.0, 2.0, Color::BLACK, true)] {
            assert!(!shifted_eq(&old, &new, 0.0, -5.0));
        }
    }

    fn span(id: usize, item: usize, end: usize, clip: Rect, offset: (f32, f32)) -> ScrollerSpan {
        ScrollerSpan { id, item, end, clip, offset }
    }

    /// A fixed wrapper with a header, a scroller (two clip scopes, a gap between) and a footer.
    fn wrapper(offset: f32) -> (Vec<DisplayItem>, Vec<ScrollerSpan>) {
        let clip = Rect::new(0.0, 50.0, 300.0, 200.0);
        let items = vec![
            DisplayItem::PushFixed,
            rect(0.0, 0.0, 300.0, 300.0),
            rect(0.0, 0.0, 300.0, 50.0),
            DisplayItem::PushClip(clip),
            rect(0.0, 50.0 - offset, 300.0, 400.0),
            DisplayItem::PopClip,
            rect(0.0, 260.0, 300.0, 40.0),
            text(4.0, 20.0, "header"),
            DisplayItem::PushClip(clip),
            text(4.0, 80.0 - offset, "row one"),
            text(4.0, 120.0 - offset, "row two"),
            DisplayItem::PopClip,
            text(4.0, 280.0, "footer"),
            DisplayItem::PopFixed,
        ];
        (items, vec![span(7, 3, 5, clip, (0.0, offset)), span(7, 8, 11, clip, (0.0, offset))])
    }

    #[test]
    fn a_fixed_wrapper_is_cut_into_before_scroller_and_after() {
        let (items, spans) = wrapper(0.0);
        let pieces = split_run(LayerKind::Fixed, &items, 0, &spans, 16);
        assert_eq!(pieces.len(), 3);
        assert!(pieces[0].scroller.is_none() && pieces[2].scroller.is_none());
        let sc = pieces[1].scroller.expect("scroller");
        assert_eq!(sc.clip, Rect::new(0.0, 50.0, 300.0, 200.0));
        // PushFixed, 3 items of the first span... : the scroller's own items sit between the reopened scope and its closer.
        assert!(matches!(pieces[1].items[0], DisplayItem::PushFixed));
        assert_eq!(sc.inner, (1, 4));
        assert!(matches!(pieces[1].items.last(), Some(DisplayItem::PopFixed)));
        for p in &pieces {
            assert!(balanced(&p.items));
        }
        // The gap (a footer background) and the header text moved before the scroller, the footer text is after.
        let count = |p: &Piece, f: fn(&DisplayItem) -> bool| p.items.iter().filter(|i| f(i)).count();
        assert_eq!(count(&pieces[0], |i| matches!(i, DisplayItem::Text { .. })), 1);
        assert_eq!(count(&pieces[2], |i| matches!(i, DisplayItem::Text { .. })), 1);
        assert_eq!(count(&pieces[1], |i| matches!(i, DisplayItem::Text { .. })), 2);
    }

    #[test]
    fn an_unscrolled_clipping_wrapper_around_a_scroller_is_not_the_scroller() {
        let outer = Rect::new(0.0, 0.0, 300.0, 300.0);
        let inner = Rect::new(0.0, 50.0, 300.0, 200.0);
        let items = vec![
            DisplayItem::PushClip(outer),
            rect(0.0, 0.0, 300.0, 50.0),
            DisplayItem::PushClip(inner),
            text(4.0, 60.0 - 40.0, "row"),
            DisplayItem::PopClip,
            DisplayItem::PopClip,
        ];
        let spans = vec![span(1, 0, 5, outer, (0.0, 0.0)), span(2, 2, 4, inner, (0.0, 40.0))];
        let pieces = split_run(LayerKind::Scroll, &items, 0, &spans, 16);
        let sc = pieces.iter().find_map(|p| p.scroller).expect("a scroller");
        assert_eq!(sc.clip, inner);
        assert_eq!(sc.offset, (0.0, 40.0));
        // Scrolled, the outer container is the scroller and the inner one moves with it.
        let spans = vec![span(1, 0, 5, outer, (0.0, 10.0)), span(2, 2, 4, inner, (0.0, 40.0))];
        let pieces = split_run(LayerKind::Scroll, &items, 0, &spans, 16);
        assert!(pieces.iter().all(|p| p.scroller.map_or(true, |s| s.clip == outer)));
    }

    #[test]
    fn a_gap_that_touches_the_scroller_keeps_it_in_its_run() {
        let (mut items, spans) = wrapper(0.0);
        // The footer background now reaches into the scroller's box.
        items[6] = rect(0.0, 200.0, 300.0, 100.0);
        let pieces = split_run(LayerKind::Fixed, &items, 0, &spans, 16);
        assert_eq!(pieces.len(), 1);
        assert!(pieces[0].scroller.is_none());
    }

    #[test]
    fn unsupported_items_and_stale_spans_keep_the_run_whole() {
        let (mut items, spans) = wrapper(0.0);
        items[9] = DisplayItem::PushLayer(Rect::new(0.0, 0.0, 10.0, 10.0));
        items[10] = DisplayItem::PopLayer(0.5);
        assert_eq!(split_run(LayerKind::Fixed, &items, 0, &spans, 16).len(), 1);
        let (items, mut spans) = wrapper(0.0);
        spans[0].item = 2;
        spans[1].item = 9;
        assert_eq!(split_run(LayerKind::Fixed, &items, 0, &spans, 16).len(), 1);
        let (items, spans) = wrapper(0.0);
        assert_eq!(split_run(LayerKind::Fixed, &items, 0, &spans, 2).len(), 1, "limit");
        assert_eq!(split_run(LayerKind::Sticky(0), &items, 0, &spans, 16).len(), 1, "sticky runs stay whole");
    }

    #[test]
    fn a_scroll_run_cut_keeps_the_translations_around_the_scroller() {
        let clip = Rect::new(10.0, 10.0, 100.0, 100.0);
        let items = vec![
            rect(0.0, 0.0, 200.0, 200.0),
            DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, 5.0, 7.0]),
            DisplayItem::PushClip(clip),
            text(12.0, 40.0, "a"),
            text(12.0, 60.0, "b"),
            DisplayItem::PopClip,
            DisplayItem::PopTransform,
        ];
        let pieces = split_run(LayerKind::Scroll, &items, 100, &[span(1, 102, 105, clip, (0.0, 0.0))], 16);
        assert_eq!(pieces.len(), 2, "nothing is left after the scroller");
        let sc = pieces[1].scroller.expect("scroller");
        assert_eq!(sc.clip, Rect::new(15.0, 17.0, 100.0, 100.0), "the box in the run's coordinates");
        assert!(matches!(pieces[1].items[0], DisplayItem::PushTransform(_)));
        assert!(balanced(&pieces[0].items) && balanced(&pieces[1].items));
    }

    #[test]
    fn a_fixed_group_around_a_scroll_run_scroller_is_refused() {
        let clip = Rect::new(10.0, 10.0, 100.0, 100.0);
        let items = vec![DisplayItem::PushFixed, rect(0.0, 0.0, 9.0, 9.0), DisplayItem::PushClip(clip), text(12.0, 40.0, "a"), DisplayItem::PopClip, DisplayItem::PopFixed];
        assert_eq!(split_run(LayerKind::Scroll, &items, 0, &[span(1, 2, 4, clip, (0.0, 0.0))], 16).len(), 1);
        assert_eq!(split_run(LayerKind::Fixed, &items, 0, &[span(1, 2, 4, clip, (0.0, 0.0))], 16).len(), 2);
    }

    fn rows(offset: f32, from: usize, to: usize) -> Vec<DisplayItem> {
        (from..to).map(|n| text(4.0, 20.0 * n as f32 - offset, &format!("row {n}"))).collect()
    }

    #[test]
    fn a_scrolled_list_is_the_old_one_moved() {
        let old = rows(0.0, 0, 40);
        let new = rows(30.0, 0, 40);
        assert_eq!(scroll_diff(&old, &new, 0.0, -30.0), Some(Vec::new()));
        // Not the same move.
        assert!(scroll_diff(&old, &new, 0.0, -29.0).is_none());
    }

    #[test]
    fn rows_that_left_and_came_in_are_the_damage() {
        // Rows above 0 and below 800 are not in the list (culled).
        let all = |off: f32| -> Vec<DisplayItem> { (0..80).map(|n| (n, 20.0 * n as f32 - off)).filter(|(_, y)| *y >= 0.0 && *y <= 800.0).map(|(n, y)| text(4.0, y, &format!("row {n}"))).collect() };
        let (old, new) = (all(0.0), all(100.0));
        let d = scroll_diff(&old, &new, 0.0, -100.0).expect("aligned");
        assert!(!d.is_empty());
        // The rows that came in sit at the bottom: the damage reaches the bottom and nothing above y=700.
        assert!(d.iter().any(|r| r.bottom() > 800.0));
        assert!(d.iter().all(|r| r.bottom() > 690.0 || r.bottom() < 10.0), "{d:?}");
    }

    #[test]
    fn a_changed_row_in_a_scrolled_list_is_damaged_alone() {
        let old = rows(0.0, 0, 40);
        let mut new = rows(60.0, 0, 40);
        new[20] = text(4.0, 20.0 * 20.0 - 60.0, "changed");
        let d = scroll_diff(&old, &new, 0.0, -60.0).expect("aligned");
        assert_eq!(d.len(), 2, "the old row and the new row: {d:?}");
        let y = 20.0 * 20.0 - 60.0;
        assert!(d.iter().all(|r| r.y <= y + 1.0 && r.bottom() >= y - 25.0 && r.h < 60.0), "{d:?}");
    }

    #[test]
    fn a_changed_clip_scope_cannot_be_lined_up_piecewise() {
        let mut old = rows(0.0, 0, 10);
        old.insert(3, DisplayItem::PushClip(Rect::new(0.0, 0.0, 10.0, 10.0)));
        old.insert(5, DisplayItem::PopClip);
        let mut new = old.clone();
        new[3] = DisplayItem::PushClip(Rect::new(0.0, 0.0, 20.0, 10.0));
        assert!(scroll_diff(&old, &new, 0.0, 0.0).is_none());
    }
}
