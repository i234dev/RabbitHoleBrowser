//! CSS Gaps 1 gap decorations: `column-rule-*` lists, `row-rule-*`,
//! `rule-*`, `*-rule-break`, `*-rule-visibility-items`, `*-rule-inset-*`
//! and `rule-overlap`.
//!
//! The values live in `RareProps::gaps`. A `column-rule-*` longhand with a
//! single value stays in the `ComputedStyle::column_rule_*` fields (which
//! multi-column layout paints); its lists live here, flagged by
//! `ComputedStyle::column_rule_list`.

use super::ApplyCtx;
use crate::computed::*;
use crate::values::{self, ColorValue};
use rabbithole_css::Token;

/// The direction(s) a gap property applies to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Axis {
    Column,
    Row,
    Both,
}

/// What a gap decoration property sets, without its axis prefix.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    /// `*-rule` (width, style and color lists).
    Rule,
    Width,
    Style,
    Color,
    Break,
    Visibility,
    /// `*-rule-inset`: cap [/ junction].
    Inset,
    InsetCap,
    InsetJunction,
    /// `*-rule-inset-start` / `-end`: the cap and junction of one side.
    InsetStart,
    InsetEnd,
    /// One inset longhand: 0 cap-start, 1 cap-end, 2 junction-start, 3 junction-end.
    InsetOne(u8),
    Overlap,
}

/// The axis and part of a gap decoration property name.
pub fn property(name: &str) -> Option<(Axis, Part)> {
    if name == "rule-overlap" {
        return Some((Axis::Both, Part::Overlap));
    }
    let (axis, rest) = if let Some(r) = name.strip_prefix("column-rule") {
        (Axis::Column, r)
    } else if let Some(r) = name.strip_prefix("row-rule") {
        (Axis::Row, r)
    } else if let Some(r) = name.strip_prefix("rule") {
        (Axis::Both, r)
    } else {
        return None;
    };
    let part = match rest {
        "" => Part::Rule,
        "-width" => Part::Width,
        "-style" => Part::Style,
        "-color" => Part::Color,
        "-break" => Part::Break,
        "-visibility-items" => Part::Visibility,
        "-inset" => Part::Inset,
        "-inset-cap" => Part::InsetCap,
        "-inset-junction" => Part::InsetJunction,
        "-inset-start" => Part::InsetStart,
        "-inset-end" => Part::InsetEnd,
        "-inset-cap-start" => Part::InsetOne(0),
        "-inset-cap-end" => Part::InsetOne(1),
        "-inset-junction-start" => Part::InsetOne(2),
        "-inset-junction-end" => Part::InsetOne(3),
        _ => return None,
    };
    Some((axis, part))
}

/// The longhands a gap decoration property sets (itself for a longhand).
pub fn longhands(name: &str) -> Option<Vec<&'static str>> {
    const COL: [&str; 9] = ["column-rule-width", "column-rule-style", "column-rule-color", "column-rule-break", "column-rule-visibility-items",
        "column-rule-inset-cap-start", "column-rule-inset-cap-end", "column-rule-inset-junction-start", "column-rule-inset-junction-end"];
    const ROW: [&str; 9] = ["row-rule-width", "row-rule-style", "row-rule-color", "row-rule-break", "row-rule-visibility-items",
        "row-rule-inset-cap-start", "row-rule-inset-cap-end", "row-rule-inset-junction-start", "row-rule-inset-junction-end"];
    let (axis, part) = property(name)?;
    if part == Part::Overlap {
        return Some(vec!["rule-overlap"]);
    }
    let idx: &[usize] = match part {
        Part::Rule => &[0, 1, 2],
        Part::Width => &[0],
        Part::Style => &[1],
        Part::Color => &[2],
        Part::Break => &[3],
        Part::Visibility => &[4],
        Part::Inset => &[5, 6, 7, 8],
        Part::InsetCap => &[5, 6],
        Part::InsetJunction => &[7, 8],
        Part::InsetStart => &[5, 7],
        Part::InsetEnd => &[6, 8],
        Part::InsetOne(i) => std::slice::from_ref(&[5, 6, 7, 8][i as usize]),
        Part::Overlap => &[],
    };
    let mut out = Vec::new();
    if axis != Axis::Row {
        out.extend(idx.iter().map(|&i| COL[i]));
    }
    if axis != Axis::Column {
        out.extend(idx.iter().map(|&i| ROW[i]));
    }
    Some(out)
}

/// Whether a property is a longhand of this module.
pub fn is_longhand(name: &str) -> bool {
    matches!(property(name), Some((Axis::Column | Axis::Row, Part::Width | Part::Style | Part::Color | Part::Break | Part::Visibility | Part::InsetOne(_))) | Some((_, Part::Overlap)))
}

// ------------------------------------------------------------------ lists

/// Parse a gap decoration list: comma-separated items or `repeat()`s of
/// items, at most one `repeat(auto, …)`. `item` parses one item from its
/// components.
pub fn parse_list<'a, T>(comps: &[&'a [Token]], item: &impl Fn(&[&'a [Token]]) -> Option<T>) -> Option<Vec<GapEntry<T>>> {
    let mut out = Vec::new();
    let mut autos = 0;
    for part in values::split_commas(comps) {
        if part.is_empty() {
            return None;
        }
        if let [c @ [Token::Function(f), ..]] = part.as_slice() {
            if f.eq_ignore_ascii_case("repeat") {
                let (count, items) = parse_repeat(c, item)?;
                if count.is_none() {
                    autos += 1;
                }
                out.push(GapEntry::Repeat(count, items));
                continue;
            }
        }
        out.push(GapEntry::One(item(&part)?));
    }
    (autos <= 1 && !out.is_empty()).then_some(out)
}

fn parse_repeat<'a, T>(c: &'a [Token], item: &impl Fn(&[&'a [Token]]) -> Option<T>) -> Option<(Option<u32>, Vec<T>)> {
    if !matches!(c.last(), Some(Token::CloseParen)) || c.len() < 2 {
        return None;
    }
    let inner = values::components(&c[1..c.len() - 1]);
    let mut parts = values::split_commas(&inner).into_iter();
    let count = match parts.next()?.as_slice() {
        [n] if values::is_ident(n, "auto") => None,
        [n] => Some(repeat_count(n)?),
        _ => return None,
    };
    let items: Vec<T> = parts.map(|p| if p.is_empty() { None } else { item(&p) }).collect::<Option<_>>()?;
    (!items.is_empty()).then_some((count, items))
}

/// A positive integer repeat count (math functions round).
pub fn repeat_count(c: &[Token]) -> Option<u32> {
    values::integer_at_least(c, 1.0).map(|n| n.min(100_000.0) as u32)
}

/// A gap rule width in px (`<line-width>`, snapped like border widths).
pub fn width(c: &[Token], ctx: &ApplyCtx) -> Option<f32> {
    if let Some(kw) = values::ident(c) {
        return match kw.as_str() {
            "thin" => Some(1.0 * ctx.zoom),
            "medium" => Some(3.0 * ctx.zoom),
            "thick" => Some(5.0 * ctx.zoom),
            _ => None,
        };
    }
    if matches!(c, [Token::Percentage(_)]) {
        return None;
    }
    let v = super::px(c, ctx)?;
    let v = if matches!(c.first(), Some(Token::Function(_))) { v.max(0.0) } else { v };
    if v < 0.0 {
        return None;
    }
    Some(if v > 0.0 && v < 1.0 { 1.0 } else { (v + 0.01).floor() })
}

/// The keyword index of a gap rule style.
pub fn style_kw(c: &[Token]) -> Option<u8> {
    let kw = values::ident(c)?;
    ["none", "hidden", "dotted", "dashed", "solid", "double", "groove", "ridge", "inset", "outset"]
        .iter()
        .position(|n| *n == kw)
        .map(|i| i as u8)
}

/// A gap rule color (`None` = currentcolor).
pub fn color(c: &[Token]) -> Option<Option<Color>> {
    match values::parse_color_component(c)? {
        ColorValue::Color(col) => Some(Some(col)),
        ColorValue::CurrentColor => Some(None),
    }
}

/// One `<gap-rule>`: `<line-width> || <line-style> || <line-color>`, as the
/// components of each part (missing parts `None`).
pub fn rule_parts<'a>(comps: &[&'a [Token]]) -> Option<[Option<&'a [Token]>; 3]> {
    let ctx = probe_ctx();
    let mut out: [Option<&[Token]>; 3] = [None; 3];
    if comps.is_empty() || comps.len() > 3 {
        return None;
    }
    for c in comps {
        let slot = if style_kw(c).is_some() {
            1
        } else if width(c, &ctx).is_some() {
            0
        } else if color(c).is_some() {
            2
        } else {
            return None;
        };
        if out[slot].is_some() {
            return None;
        }
        out[slot] = Some(c);
    }
    Some(out)
}

fn probe_ctx() -> ApplyCtx<'static> {
    ApplyCtx {
        len: values::LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 8.0, ex: 8.0, ic: 16.0, lh: 19.2 },
        pseudo: false,
        base: None,
        document_base: "",
        resolve: &|_, _| None,
    }
}

/// Map a list's items.
pub fn map_list<T, U>(list: &[GapEntry<T>], f: impl Fn(&T) -> U) -> Vec<GapEntry<U>> {
    list.iter()
        .map(|e| match e {
            GapEntry::One(v) => GapEntry::One(f(v)),
            GapEntry::Repeat(n, v) => GapEntry::Repeat(*n, v.iter().map(&f).collect()),
        })
        .collect()
}

/// Serialize a list with `f` for each value.
pub fn list_css<T>(list: &[GapEntry<T>], f: impl Fn(&T) -> String) -> String {
    list.iter()
        .map(|e| match e {
            GapEntry::One(v) => f(v),
            GapEntry::Repeat(n, v) => format!(
                "repeat({}, {})",
                n.map_or("auto".to_string(), |n| n.to_string()),
                v.iter().map(&f).collect::<Vec<_>>().join(", ")
            ),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether two lists have the same shape (entries and repeat counts).
pub fn same_shape<T, U>(a: &[GapEntry<T>], b: &[GapEntry<U>]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| match (x, y) {
            (GapEntry::One(_), GapEntry::One(_)) => true,
            (GapEntry::Repeat(n, v), GapEntry::Repeat(m, w)) => n == m && v.len() == w.len(),
            _ => false,
        })
}

/// The value used for gap `i` (0-based) of `count` gaps, expanding
/// repeats (CSS Gaps 1 §4.2). `None` for an empty list.
pub fn value_for_gap<T: Clone>(list: &[GapEntry<T>], i: usize, count: usize) -> Option<T> {
    // (The list is indexed as expanded, without expanding it: this runs
    // once per gap, and a repeat can be as long as there are gaps.)
    let auto = list.iter().position(|e| matches!(e, GapEntry::Repeat(None, _)));
    let times = |n: u32| (n as usize).min(count.max(1));
    let len = |entries: &[GapEntry<T>]| -> usize {
        entries.iter().map(|e| match e {
            GapEntry::One(_) => 1,
            GapEntry::Repeat(Some(n), xs) => times(*n) * xs.len(),
            GapEntry::Repeat(None, _) => 0,
        }).sum()
    };
    let nth = |entries: &[GapEntry<T>], mut k: usize| -> Option<T> {
        for e in entries {
            match e {
                GapEntry::One(x) if k == 0 => return Some(x.clone()),
                GapEntry::One(_) => k -= 1,
                GapEntry::Repeat(Some(n), xs) => {
                    let l = times(*n) * xs.len();
                    if k < l {
                        return Some(xs[k % xs.len()].clone());
                    }
                    k -= l;
                }
                GapEntry::Repeat(None, _) => {}
            }
        }
        None
    };
    match auto {
        // (Without an auto repeat, the list cycles.)
        None => match len(list) {
            0 => None,
            n => nth(list, i % n),
        },
        Some(a) => {
            let (before, after) = (&list[..a], &list[a + 1..]);
            let (leading, trailing) = (len(before), len(after));
            let GapEntry::Repeat(None, auto_items) = &list[a] else { return None };
            if i < leading {
                return nth(before, i);
            }
            let from_end = count.saturating_sub(1).saturating_sub(i);
            if from_end < trailing && count >= leading + trailing {
                return nth(after, trailing - 1 - from_end);
            }
            if auto_items.is_empty() {
                return None;
            }
            let k = i - leading;
            if count < leading + trailing {
                // (Not enough gaps: leading then trailing values.)
                return nth(after, k).or_else(|| Some(auto_items[k % auto_items.len()].clone()));
            }
            Some(auto_items[k % auto_items.len()].clone())
        }
    }
}

// ----------------------------------------------------------------- insets

/// One `<inset-value>`.
pub fn inset(c: &[Token], ctx: &ApplyCtx) -> Option<GapInset> {
    if values::is_ident(c, "overlap-join") {
        return Some(GapInset::OverlapJoin);
    }
    if values::ident(c).is_some() {
        return None;
    }
    if let [Token::Number(n, _)] = c {
        return (*n == 0.0).then_some(GapInset::Len(Length::Px(0.0)));
    }
    let l = super::len_no_auto(c, ctx)?;
    matches!(l, Length::Px(_) | Length::Percent(_) | Length::Calc(..)).then_some(GapInset::Len(l))
}

/// `<inset-value> <inset-value>?`: (start, end).
fn inset_pair(comps: &[&[Token]], ctx: &ApplyCtx) -> Option<(GapInset, GapInset)> {
    match comps {
        [a] => {
            let a = inset(a, ctx)?;
            Some((a, a))
        }
        [a, b] => Some((inset(a, ctx)?, inset(b, ctx)?)),
        _ => None,
    }
}

/// The four insets a `*-rule-inset*` shorthand sets, in longhand order of
/// [`longhands`] for one axis (`None` entries are not set).
fn inset_values(part: Part, comps: &[&[Token]], ctx: &ApplyCtx) -> Option<[Option<GapInset>; 4]> {
    Some(match part {
        Part::Inset => {
            let slash = comps.iter().position(|c| matches!(c, [Token::Delim('/')]));
            let (cap, junction) = match slash {
                Some(i) => (&comps[..i], Some(&comps[i + 1..])),
                None => (comps, None),
            };
            let (cs, ce) = inset_pair(cap, ctx)?;
            let (js, je) = match junction {
                Some(j) => inset_pair(j, ctx)?,
                None => (cs, ce),
            };
            [Some(cs), Some(ce), Some(js), Some(je)]
        }
        Part::InsetCap => {
            let (s, e) = inset_pair(comps, ctx)?;
            [Some(s), Some(e), None, None]
        }
        Part::InsetJunction => {
            let (s, e) = inset_pair(comps, ctx)?;
            [None, None, Some(s), Some(e)]
        }
        Part::InsetStart | Part::InsetEnd => {
            let [c] = comps else { return None };
            let v = inset(c, ctx)?;
            if part == Part::InsetStart { [Some(v), None, Some(v), None] } else { [None, Some(v), None, Some(v)] }
        }
        Part::InsetOne(i) => {
            let [c] = comps else { return None };
            let mut out = [None; 4];
            out[i as usize] = Some(inset(c, ctx)?);
            out
        }
        _ => return None,
    })
}

// ------------------------------------------------------------------ apply

fn gaps_mut(style: &mut ComputedStyle) -> &mut GapRules {
    style.rare_mut().own.get_or_insert_with(Default::default).gaps.get_or_insert_with(Default::default)
}

/// Drop an all-initial gap group.
fn tidy(style: &mut ComputedStyle) {
    if style.rare.as_ref().is_some_and(|r| r.gaps().is_some_and(|g| *g == GapRules::default())) {
        style.rare_mut().set_own(|o| o.gaps = None);
    }
}

const BIT_WIDTH: u8 = 1;
const BIT_STYLE: u8 = 2;
const BIT_COLOR: u8 = 4;

/// Set the column width / style / color lists (single values go to the
/// multi-column fields).
fn set_column_width(style: &mut ComputedStyle, list: Vec<GapEntry<f32>>) {
    if let [GapEntry::One(w)] = list.as_slice() {
        style.column_rule_width = *w;
        style.column_rule_list &= !BIT_WIDTH;
        if style.rare.as_ref().is_some_and(|r| r.gaps().is_some()) {
            gaps_mut(style).column.width = GapAxis::default().width;
        }
    } else {
        style.column_rule_width = first(&list).unwrap_or(3.0);
        style.column_rule_list |= BIT_WIDTH;
        gaps_mut(style).column.width = list;
    }
}

fn set_column_style(style: &mut ComputedStyle, list: Vec<GapEntry<u8>>) {
    let kw = first(&list).unwrap_or(0);
    style.column_rule_style_kw = kw;
    style.column_rule_style = border_style_of(kw);
    if list.len() == 1 && matches!(list[0], GapEntry::One(_)) {
        style.column_rule_list &= !BIT_STYLE;
        if style.rare.as_ref().is_some_and(|r| r.gaps().is_some()) {
            gaps_mut(style).column.style = GapAxis::default().style;
        }
    } else {
        style.column_rule_list |= BIT_STYLE;
        gaps_mut(style).column.style = list;
    }
}

fn set_column_color(style: &mut ComputedStyle, list: Vec<GapEntry<Option<Color>>>) {
    style.column_rule_color = first(&list).flatten();
    if list.len() == 1 && matches!(list[0], GapEntry::One(_)) {
        style.column_rule_list &= !BIT_COLOR;
        if style.rare.as_ref().is_some_and(|r| r.gaps().is_some()) {
            gaps_mut(style).column.color = GapAxis::default().color;
        }
    } else {
        style.column_rule_list |= BIT_COLOR;
        gaps_mut(style).column.color = list;
    }
}

/// Keep what a `*-rule-color` value says beyond its sRGB bytes (relative
/// colors and mixes serialize as `color()`, CSS Color 4 §15).
pub(crate) fn set_modern_colors(style: &mut ComputedStyle, comps: &[&[Token]], cols: bool, rows: bool) {
    let modern = parse_list(comps, &|c: &[&[Token]]| match c { [c] => Some(crate::ComputedColor::parse(c)), _ => None })
        .filter(|list| list.iter().any(|e| match e {
            GapEntry::One(c) => c.is_some(),
            GapEntry::Repeat(_, v) => v.iter().any(Option::is_some),
        }));
    if modern.is_none() && style.rare.as_ref().is_none_or(|r| r.gaps().is_none()) {
        return;
    }
    let column = column_lists(style).2;
    let gaps = gaps_mut(style);
    for (axis, list, set) in [(&mut gaps.column, column, cols), (&mut gaps.row, Vec::new(), rows)] {
        if set {
            let list = if list.is_empty() { axis.color.clone() } else { list };
            axis.modern = modern.clone().map(|m| std::rc::Rc::new((list, m)));
        }
    }
}

fn first<T: Clone>(list: &[GapEntry<T>]) -> Option<T> {
    match list.first()? {
        GapEntry::One(v) => Some(v.clone()),
        GapEntry::Repeat(_, v) => v.first().cloned(),
    }
}

/// The painted [`BorderStyle`] of a rule style keyword.
pub fn border_style_of(kw: u8) -> BorderStyle {
    match kw {
        0 => BorderStyle::None,
        1 => BorderStyle::Hidden,
        2 => BorderStyle::Dotted,
        3 => BorderStyle::Dashed,
        5 => BorderStyle::Double,
        // (As in collapsed table borders, `inset` paints as `ridge` and
        // `outset` as `groove`.)
        6 | 9 => BorderStyle::Groove,
        7 | 8 => BorderStyle::Ridge,
        _ => BorderStyle::Solid,
    }
}

/// The width / style / color lists of a `<gap-rule-list>` shorthand value.
#[allow(clippy::type_complexity)]
pub fn parse_rule_shorthand(comps: &[&[Token]], ctx: &ApplyCtx) -> Option<(Vec<GapEntry<f32>>, Vec<GapEntry<u8>>, Vec<GapEntry<Option<Color>>>)> {
    let list = parse_list(comps, &|c: &[&[Token]]| {
        let [w, s, col] = rule_parts(c)?;
        Some((
            w.map_or(Some(3.0), |w| width(w, ctx))?,
            s.map_or(Some(0), style_kw)?,
            col.map_or(Some(None), color)?,
        ))
    })?;
    Some((map_list(&list, |t| t.0), map_list(&list, |t| t.1), map_list(&list, |t| t.2)))
}

/// Apply a gap decoration property. Returns false for other properties
/// (and for single-valued `column-rule-*` longhands and `column-rule`,
/// which the multi-column handler keeps).
pub fn apply(name: &str, comps: &[&[Token]], style: &mut ComputedStyle, ctx: &ApplyCtx) -> bool {
    if property(name).is_none() {
        return false;
    }
    set(name, comps, style, ctx);
    true
}

/// Whether a value is valid for a gap decoration property.
pub fn valid(name: &str, comps: &[&[Token]]) -> bool {
    let mut scratch = ComputedStyle::initial();
    set(name, comps, &mut scratch, &probe_ctx())
}

/// Set a gap property; false when the value is invalid.
fn set(name: &str, comps: &[&[Token]], style: &mut ComputedStyle, ctx: &ApplyCtx) -> bool {
    let Some((axis, part)) = property(name) else { return false };
    if comps.is_empty() {
        return false;
    }
    let cols = axis != Axis::Row;
    let rows = axis != Axis::Column;
    let single = |l: usize| l == 1;
    match part {
        Part::Rule => {
            let Some((w, s, c)) = parse_rule_shorthand(comps, ctx) else { return false };
            if cols {
                set_column_width(style, w.clone());
                set_column_style(style, s.clone());
                set_column_color(style, c.clone());
            }
            if rows {
                let g = gaps_mut(style);
                g.row.width = w;
                g.row.style = s;
                g.row.color = c;
            }
        }
        Part::Width => {
            let Some(list) = parse_list(comps, &|c: &[&[Token]]| match c { [c] => width(c, ctx), _ => None }) else { return false };
            if cols {
                set_column_width(style, list.clone());
            }
            if rows {
                gaps_mut(style).row.width = list;
            }
        }
        Part::Style => {
            let Some(list) = parse_list(comps, &|c: &[&[Token]]| match c { [c] => style_kw(c), _ => None }) else { return false };
            if cols {
                set_column_style(style, list.clone());
            }
            if rows {
                gaps_mut(style).row.style = list;
            }
        }
        Part::Color => {
            let Some(list) = parse_list(comps, &|c: &[&[Token]]| match c { [c] => color(c), _ => None }) else { return false };
            if cols {
                set_column_color(style, list.clone());
            }
            if rows {
                gaps_mut(style).row.color = list;
            }
            set_modern_colors(style, comps, cols, rows);
        }
        Part::Break | Part::Visibility | Part::Overlap => {
            if !single(comps.len()) {
                return false;
            }
            let Some(kw) = values::ident(comps[0]) else { return false };
            let v = match (part, kw.as_str()) {
                (Part::Break, "none") => 0,
                (Part::Break, "normal") => 1,
                (Part::Break, "intersection") => 2,
                (Part::Visibility, "all") => 0,
                (Part::Visibility, "around") => 1,
                (Part::Visibility, "between") => 2,
                (Part::Visibility, "normal") => 3,
                (Part::Overlap, "row-over-column") => 0,
                (Part::Overlap, "column-over-row") => 1,
                _ => return false,
            };
            let g = gaps_mut(style);
            match part {
                Part::Overlap => g.column_over_row = v == 1,
                Part::Break => {
                    if cols { g.column.brk = v; }
                    if rows { g.row.brk = v; }
                }
                _ => {
                    if cols { g.column.visibility = v; }
                    if rows { g.row.visibility = v; }
                }
            }
        }
        _ => {
            let Some(values) = inset_values(part, comps, ctx) else { return false };
            let g = gaps_mut(style);
            for (i, v) in values.iter().enumerate() {
                if let Some(v) = v {
                    if cols { g.column.inset[i] = *v; }
                    if rows { g.row.inset[i] = *v; }
                }
            }
        }
    }
    tidy(style);
    true
}

/// Whether `apply` handles this declaration (the multi-column handler
/// keeps single-valued `column-rule`, `column-rule-width`, `-style` and
/// `-color`).
pub fn handles(name: &str, comps: &[&[Token]]) -> bool {
    match property(name) {
        Some((Axis::Column, Part::Rule | Part::Width | Part::Style | Part::Color)) => comps.iter().any(|c| {
            matches!(c, [Token::Comma]) || matches!(c.first(), Some(Token::Function(f)) if f.eq_ignore_ascii_case("repeat"))
        }),
        Some(_) => true,
        None => false,
    }
}

/// Copy the computed value of a gap property (`inherit`, `initial`,
/// discrete animation), the multi-column `column-rule*` fields included.
/// Returns false for other properties.
pub fn copy(name: &str, from: &ComputedStyle, to: &mut ComputedStyle) -> bool {
    let Some((axis, part)) = property(name) else { return false };
    if axis != Axis::Row {
        let bits = match part {
            Part::Rule => BIT_WIDTH | BIT_STYLE | BIT_COLOR,
            Part::Width => BIT_WIDTH,
            Part::Style => BIT_STYLE,
            Part::Color => BIT_COLOR,
            _ => 0,
        };
        if bits & BIT_WIDTH != 0 {
            to.column_rule_width = from.column_rule_width;
        }
        if bits & BIT_STYLE != 0 {
            to.column_rule_style = from.column_rule_style;
            to.column_rule_style_kw = from.column_rule_style_kw;
        }
        if bits & BIT_COLOR != 0 {
            to.column_rule_color = from.column_rule_color;
        }
        to.column_rule_list = (to.column_rule_list & !bits) | (from.column_rule_list & bits);
    }
    let src = match from.rare.as_ref().and_then(|r| r.gaps()) {
        Some(g) => g.clone(),
        None if to.rare.as_ref().is_none_or(|r| r.gaps().is_none()) => return true,
        None => GapRules::default(),
    };
    let g = gaps_mut(to);
    let both = |g: &mut GapRules, f: &dyn Fn(&mut GapAxis, &GapAxis)| {
        if axis != Axis::Row { f(&mut g.column, &src.column); }
        if axis != Axis::Column { f(&mut g.row, &src.row); }
    };
    match part {
        Part::Rule => both(g, &|t, s| { t.width = s.width.clone(); t.style = s.style.clone(); t.color = s.color.clone(); t.modern = s.modern.clone(); }),
        Part::Width => both(g, &|t, s| t.width = s.width.clone()),
        Part::Style => both(g, &|t, s| t.style = s.style.clone()),
        Part::Color => both(g, &|t, s| { t.color = s.color.clone(); t.modern = s.modern.clone(); }),
        Part::Break => both(g, &|t, s| t.brk = s.brk),
        Part::Visibility => both(g, &|t, s| t.visibility = s.visibility),
        Part::Overlap => g.column_over_row = src.column_over_row,
        Part::Inset => both(g, &|t, s| t.inset = s.inset),
        Part::InsetCap => both(g, &|t, s| t.inset[..2].copy_from_slice(&s.inset[..2])),
        Part::InsetJunction => both(g, &|t, s| t.inset[2..].copy_from_slice(&s.inset[2..])),
        Part::InsetStart => both(g, &|t, s| { t.inset[0] = s.inset[0]; t.inset[2] = s.inset[2]; }),
        Part::InsetEnd => both(g, &|t, s| { t.inset[1] = s.inset[1]; t.inset[3] = s.inset[3]; }),
        Part::InsetOne(i) => both(g, &|t, s| t.inset[i as usize] = s.inset[i as usize]),
    }
    tidy(to);
    true
}

// -------------------------------------------------------------- computed

/// The computed lists of the column rule (from the multi-column fields
/// when single-valued).
pub fn column_lists(s: &ComputedStyle) -> (Vec<GapEntry<f32>>, Vec<GapEntry<u8>>, Vec<GapEntry<Option<Color>>>) {
    let g = s.rare.as_ref().and_then(|r| r.gaps());
    let bits = s.column_rule_list;
    let w = match g { Some(g) if bits & BIT_WIDTH != 0 => g.column.width.clone(), _ => vec![GapEntry::One(s.column_rule_width)] };
    let st = match g { Some(g) if bits & BIT_STYLE != 0 => g.column.style.clone(), _ => vec![GapEntry::One(s.column_rule_style_kw)] };
    let c = match g { Some(g) if bits & BIT_COLOR != 0 => g.column.color.clone(), _ => vec![GapEntry::One(s.column_rule_color)] };
    (w, st, c)
}

/// The computed lists of the row rule.
pub fn row_lists(s: &ComputedStyle) -> (Vec<GapEntry<f32>>, Vec<GapEntry<u8>>, Vec<GapEntry<Option<Color>>>) {
    match s.rare.as_ref().and_then(|r| r.gaps()) {
        Some(g) => (g.row.width.clone(), g.row.style.clone(), g.row.color.clone()),
        None => {
            let d = GapAxis::default();
            (d.width, d.style, d.color)
        }
    }
}

/// The gap rules of a style (all initial when unset).
pub fn rules(s: &ComputedStyle) -> std::borrow::Cow<'_, GapRules> {
    match s.rare.as_ref().and_then(|r| r.gaps()) {
        Some(g) => std::borrow::Cow::Borrowed(g),
        None => std::borrow::Cow::Owned(GapRules::default()),
    }
}

pub const BREAK_CSS: [&str; 3] = ["none", "normal", "intersection"];
pub const VISIBILITY_CSS: [&str; 4] = ["all", "around", "between", "normal"];

// -------------------------------------------------------------- animation

/// Set the width list of one direction (animations).
pub fn set_width_list(style: &mut ComputedStyle, column: bool, list: Vec<GapEntry<f32>>) {
    if column {
        set_column_width(style, list);
    } else {
        gaps_mut(style).row.width = list;
        tidy(style);
    }
}

/// Set the color list of one direction (animations).
pub fn set_color_list(style: &mut ComputedStyle, column: bool, list: Vec<GapEntry<Option<Color>>>) {
    if column {
        set_column_color(style, list);
    } else {
        gaps_mut(style).row.color = list;
        tidy(style);
    }
}

/// Set one inset longhand (0 cap-start … 3 junction-end; animations).
pub fn set_inset(style: &mut ComputedStyle, column: bool, i: usize, v: GapInset) {
    let g = gaps_mut(style);
    if column { g.column.inset[i] = v } else { g.row.inset[i] = v }
    tidy(style);
}

/// One inset longhand.
pub fn inset_of(style: &ComputedStyle, column: bool, i: usize) -> GapInset {
    match style.rare.as_ref().and_then(|r| r.gaps()) {
        Some(g) => if column { g.column.inset[i] } else { g.row.inset[i] },
        None => GapInset::Len(Length::Px(0.0)),
    }
}

/// Whether the column width (1) / color (4) longhand holds a list.
pub fn column_list_bits(style: &ComputedStyle) -> u8 {
    style.column_rule_list
}

/// The row width list, without allocating for the initial value.
pub fn row_width(style: &ComputedStyle) -> Option<&[GapEntry<f32>]> {
    style.rare.as_ref().and_then(|r| r.gaps()).map(|g| g.row.width.as_slice())
}

/// The row color list (`None` when initial).
pub fn row_color(style: &ComputedStyle) -> Option<&[GapEntry<Option<Color>>]> {
    style.rare.as_ref().and_then(|r| r.gaps()).map(|g| g.row.color.as_slice())
}
