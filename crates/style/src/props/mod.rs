//! Property handlers beyond the core set in `cascade.rs`: flexbox, grid,
//! backgrounds, effects (radii/shadows/outline/transform), text, generated
//! content/counters and miscellaneous properties.

pub mod anchor;
pub mod anim_valid;
pub mod anchor_length;
pub mod background;
pub mod clip_path;
pub mod content;
pub mod corners;
pub mod dynamic_range;
pub mod effects;
pub mod flex;
pub mod gaps;
pub mod grammar;
pub mod grid;
pub mod grid_css;
pub mod keyword_props;
pub mod misc;
pub mod motion;
pub mod multicol;
pub mod palette_mix;
pub mod text;
pub mod timeline;
pub mod trigger;

use crate::computed::*;
use crate::values::{self, LengthContext};
use rabbithole_css::Token;
use std::ops::Deref;

/// Context for applying one declaration.
pub struct ApplyCtx<'a> {
    pub len: LengthContext,
    /// True when styling a pseudo-element (`content` is only honoured then).
    pub pseudo: bool,
    /// Base URL of the stylesheet the declaration came from.
    pub base: Option<&'a str>,
    pub document_base: &'a str,
    pub resolve: &'a dyn Fn(&str, &str) -> Option<String>,
}

impl Deref for ApplyCtx<'_> {
    type Target = LengthContext;
    fn deref(&self) -> &LengthContext {
        &self.len
    }
}

impl ApplyCtx<'_> {
    /// Resolve a `url()` value against the declaration's base.
    pub fn url(&self, raw: &str) -> String {
        let base = self.base.unwrap_or(self.document_base);
        (self.resolve)(base, raw).unwrap_or_else(|| raw.to_string())
    }

    pub fn image_url(&self, block: &[Token]) -> Option<ImageUrl> {
        let (raw, modifiers) = rabbithole_css::urls::parse_url(block)?;
        let url = if raw.is_empty() || raw.starts_with('#') { raw.to_owned() } else { self.url(raw) };
        let source = self.base.filter(|base| *base != self.document_base);
        let options = rabbithole_css::urls::UrlRequest::new(modifiers, source);
        Some(ImageUrl::new(url, options))
    }
}

/// Try the extended property handlers. Returns true when `name` was
/// recognised (even if the value was invalid and ignored).
pub fn apply(name: &str, comps: &[&[Token]], value: &[Token], style: &mut ComputedStyle, parent: &ComputedStyle, ctx: &ApplyCtx) -> bool {
    flex::apply(name, comps, style, parent, ctx)
        || grid::apply(name, comps, value, style, ctx)
        || background::apply(name, comps, style, ctx)
        || motion::apply(name, comps, style, ctx)
        || effects::apply(name, comps, style, ctx)
        || text::apply(name, comps, value, style, parent, ctx)
        || content::apply(name, comps, style, ctx)
        || misc::apply(name, comps, style, ctx)
        // (Last: other properties do not pay for its name match.)
        || multicol::apply(name, comps, style, ctx)
        || apply_rare(name, comps, style, ctx)
}

/// The rarely used properties (CSS Gaps, scroll padding and margins,
/// font palettes, hyphenation limits, corner shorthands...), out of the
/// common path.
#[cold]
#[inline(never)]
fn apply_rare(name: &str, comps: &[&[Token]], style: &mut ComputedStyle, ctx: &ApplyCtx) -> bool {
    gaps::apply(name, comps, style, ctx) || misc::apply_rare(name, comps, style, ctx) || effects::apply_corners(name, comps, style)
        || corners::apply(name, comps, style, ctx)
        || trigger::apply(name, comps, style, ctx)
        || keyword_props::apply(name, comps, style, &|c| px(c, ctx)) || timeline::apply(name, comps, style, ctx)
}

// ------------------------------------------------------------ shared helpers

/// A length that may be a percentage; `auto` rejected.
pub fn len_no_auto(c: &[Token], ctx: &LengthContext) -> Option<Length> {
    let l = values::parse_length(c)?;
    if l.is_auto() {
        return None;
    }
    Some(l.resolve(ctx))
}

/// A px length (percentages rejected), non-negative.
pub fn px(c: &[Token], ctx: &LengthContext) -> Option<f32> {
    match len_no_auto(c, ctx)? {
        Length::Px(v) => Some(v),
        _ => None,
    }
}

/// A px length allowing negatives (shadow offsets).
pub fn px_signed(c: &[Token], ctx: &LengthContext) -> Option<f32> {
    px(c, ctx)
}

/// Angle in radians from `deg`/`rad`/`grad`/`turn` dimensions (or `0`).
pub fn angle(c: &[Token]) -> Option<f32> {
    if let Some(Token::Function(_)) = c.first() {
        if let Some(deg) = values::math(c, crate::color_calc::Ty::ANGLE) {
            // (A NaN or infinite angle is a zero angle: it has no direction.)
            return Some(if !deg.is_finite() { 0.0 } else { deg.to_radians() as f32 });
        }
        return math_value(c, &|t| angle_unit(t, None));
    }
    angle_unit(c.first()?, None).filter(|_| c.len() == 1)
}

/// An `<angle>` in degrees, without a round trip through radians.
pub fn angle_degrees(c: &[Token]) -> Option<f32> {
    match c {
        [Token::Dimension(v, unit)] => crate::color_calc::angle_deg(f64::from(*v), &unit.to_ascii_lowercase()).map(|d| d as f32),
        [Token::Function(_), ..] => match values::math(c, crate::color_calc::Ty::ANGLE) {
            Some(deg) => Some(if deg.is_finite() { deg as f32 } else { 0.0 }),
            None => angle(c).map(f32::to_degrees),
        },
        _ => angle(c).map(f32::to_degrees),
    }
}

/// An `<angle-percentage>` (conic gradient stops): percentages are
/// fractions of a full turn. Returns radians.
pub fn angle_percentage(c: &[Token]) -> Option<f32> {
    if let Some(Token::Function(_)) = c.first() {
        return math_value(c, &|t| angle_unit(t, Some(std::f32::consts::TAU)));
    }
    angle_unit(c.first()?, Some(std::f32::consts::TAU)).filter(|_| c.len() == 1)
}

fn angle_unit(t: &Token, percent_of: Option<f32>) -> Option<f32> {
    match t {
        Token::Dimension(v, u) => Some(match u.to_ascii_lowercase().as_str() {
            "deg" => v.to_radians(),
            "rad" => *v,
            "grad" => v * std::f32::consts::PI / 200.0,
            "turn" => v * std::f32::consts::TAU,
            _ => return None,
        }),
        Token::Percentage(p) => percent_of.map(|b| p / 100.0 * b),
        Token::Number(n, _) if *n == 0.0 => Some(0.0),
        _ => None,
    }
}

/// Evaluate a math function (`calc()`, `min()`, `max()`, `clamp()`) whose
/// leaves all convert to one unit through `leaf` (angles, times...).
pub fn math_value(c: &[Token], leaf: &dyn Fn(&Token) -> Option<f32>) -> Option<f32> {
    #[derive(Clone, Copy)]
    enum V {
        Num(f32),
        Dim(f32),
    }
    fn unit(comps: &[&[Token]], i: &mut usize, leaf: &dyn Fn(&Token) -> Option<f32>) -> Option<V> {
        let c = *comps.get(*i)?;
        *i += 1;
        match c {
            [Token::Number(n, _)] => Some(V::Num(*n as f32)),
            [Token::Ident(k)] => match k.to_ascii_lowercase().as_str() {
                "infinity" => Some(V::Num(f32::INFINITY)),
                "-infinity" => Some(V::Num(f32::NEG_INFINITY)),
                "nan" => Some(V::Num(f32::NAN)),
                "pi" => Some(V::Num(std::f32::consts::PI)),
                "e" => Some(V::Num(std::f32::consts::E)),
                _ => None,
            },
            [Token::Delim('-')] => match unit(comps, i, leaf)? {
                V::Num(n) => Some(V::Num(-n)),
                V::Dim(d) => Some(V::Dim(-d)),
            },
            [Token::OpenParen, ..] => sum(&values::components(&c[1..c.len().saturating_sub(1).max(1)]), leaf),
            [Token::Function(f), ..] => {
                let inner = if matches!(c.last(), Some(Token::CloseParen)) { &c[1..c.len() - 1] } else { &c[1..] };
                let comps = values::components(inner);
                match f.to_ascii_lowercase().as_str() {
                    "calc" | "-webkit-calc" => sum(&comps, leaf),
                    name @ ("min" | "max" | "clamp") => {
                        let args: Option<Vec<V>> = values::split_commas(&comps).iter().map(|a| sum(a, leaf)).collect();
                        let args = args?;
                        let vals: Vec<f32> = args.iter().map(|v| match v { V::Num(n) => *n, V::Dim(d) => *d }).collect();
                        let all_num = args.iter().all(|v| matches!(v, V::Num(_)));
                        let r = match name {
                            "min" => vals.iter().copied().fold(f32::INFINITY, f32::min),
                            "max" => vals.iter().copied().fold(f32::NEG_INFINITY, f32::max),
                            _ if vals.len() == 3 => vals[1].min(vals[2]).max(vals[0]),
                            _ => return None,
                        };
                        Some(if all_num { V::Num(r) } else { V::Dim(r) })
                    }
                    _ => None,
                }
            }
            [t] => leaf(t).map(V::Dim),
            _ => None,
        }
    }
    fn product(comps: &[&[Token]], i: &mut usize, leaf: &dyn Fn(&Token) -> Option<f32>) -> Option<V> {
        let mut acc = unit(comps, i, leaf)?;
        while *i < comps.len() {
            match comps[*i] {
                [Token::Delim('*')] => {
                    *i += 1;
                    let r = unit(comps, i, leaf)?;
                    acc = match (acc, r) {
                        (V::Num(a), V::Num(b)) => V::Num(a * b),
                        (V::Dim(a), V::Num(b)) | (V::Num(b), V::Dim(a)) => V::Dim(a * b),
                        _ => return None,
                    };
                }
                [Token::Delim('/')] => {
                    *i += 1;
                    let V::Num(d) = unit(comps, i, leaf)? else { return None };
                    acc = match acc {
                        V::Num(a) => V::Num(a / d),
                        V::Dim(a) => V::Dim(a / d),
                    };
                }
                _ => break,
            }
        }
        Some(acc)
    }
    fn sum(comps: &[&[Token]], leaf: &dyn Fn(&Token) -> Option<f32>) -> Option<V> {
        let mut i = 0;
        let mut acc = product(comps, &mut i, leaf)?;
        while i < comps.len() {
            let sign = match comps[i] {
                [Token::Delim('+')] => 1.0,
                [Token::Delim('-')] => -1.0,
                _ => return None,
            };
            i += 1;
            let r = product(comps, &mut i, leaf)?;
            acc = match (acc, r) {
                (V::Num(a), V::Num(b)) => V::Num(a + sign * b),
                (V::Dim(a), V::Dim(b)) => V::Dim(a + sign * b),
                // A bare 0 mixes with dimensions.
                (V::Num(a), V::Dim(b)) if a == 0.0 => V::Dim(sign * b),
                (V::Dim(a), V::Num(b)) if b == 0.0 => V::Dim(a),
                _ => return None,
            };
        }
        Some(acc)
    }
    let comps = [c];
    let mut i = 0;
    match unit(&comps, &mut i, leaf)? {
        V::Dim(d) => Some(if d.is_nan() { 0.0 } else { d }),
        V::Num(n) if n == 0.0 => Some(0.0),
        V::Num(_) => None,
    }
}


/// Time in seconds from `s`/`ms` dimensions.
pub fn seconds(c: &[Token]) -> Option<f32> {
    match c {
        // (Infinite times clamp to a large finite one.)
        [Token::Function(_), ..] => values::math(c, crate::color_calc::Ty::TIME).map(|s| if s.is_nan() { 0.0 } else { s.clamp(-1e9, 1e9) as f32 }),
        [Token::Dimension(v, u)] => match u.as_str() {
            "s" => Some(*v),
            "ms" => Some(v / 1000.0),
            _ => None,
        },
        [Token::Number(n, _)] if *n == 0.0 => Some(0.0),
        _ => None,
    }
}

/// Arguments of a function component split on commas (whitespace dropped).
pub fn fn_args(c: &[Token]) -> Vec<Vec<&[Token]>> {
    if c.len() < 2 {
        return Vec::new();
    }
    let inner = if matches!(c.last(), Some(Token::CloseParen)) { &c[1..c.len() - 1] } else { &c[1..] };
    values::split_commas(&values::components(inner))
}

/// Name of a function component, lower-cased.
pub fn fn_name(c: &[Token]) -> Option<String> {
    match c.first() {
        Some(Token::Function(f)) => Some(f.to_ascii_lowercase()),
        _ => None,
    }
}

/// Parse a CSS `<position>` (1–4 values) into (x, y) lengths/percentages.
/// Edge offsets such as `right 10px` become `calc(100% - 10px)`.
pub fn parse_position(comps: &[&[Token]], ctx: &LengthContext) -> Option<(Length, Length)> {
    // The logical keywords belong to the `background-position-x/y` longhands
    // only, not to `<position>`.
    let logical = |c: &&[Token]| matches!(c, [Token::Ident(k)] if k.len() > 2 && k.is_char_boundary(2) && (k[..2].eq_ignore_ascii_case("x-") || k[..2].eq_ignore_ascii_case("y-")));
    if comps.iter().any(logical) {
        return None;
    }
    clip_path::parse_position(comps, ctx)
}

/// Expand 1–4 values to (top-left, top-right, bottom-right, bottom-left).
pub fn four_corners<T: Copy>(v: &[T]) -> Option<[T; 4]> {
    Some(match v.len() {
        1 => [v[0]; 4],
        2 => [v[0], v[1], v[0], v[1]],
        3 => [v[0], v[1], v[2], v[1]],
        4 => [v[0], v[1], v[2], v[3]],
        _ => return None,
    })
}
