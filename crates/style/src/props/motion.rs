//! CSS Motion Path longhands. The offset transform is resolved after layout.
use super::{clip_path, len_no_auto};
use crate::computed::{ClipPath, ComputedStyle, Length, ShapeBox};
use crate::values::{self, LengthContext};
use rabbithole_css::Token;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OffsetPosition {
    Auto,
    Normal,
    Coordinates(Length, Length),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OffsetRotate {
    pub follows_path: bool,
    pub degrees: f32,
}

/// `ray()` (Motion Path 1 §2.1.1): a straight path from the offset
/// position (or its own `at`) at an angle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ray {
    /// Degrees, clockwise from up.
    pub angle: f32,
    /// 0 `closest-side`, 1 `closest-corner`, 2 `farthest-side`,
    /// 3 `farthest-corner`, 4 `sides`.
    pub size: u8,
    pub contain: bool,
    pub at: Option<(Length, Length)>,
}

pub const RAY_SIZES: [&str; 5] = ["closest-side", "closest-corner", "farthest-side", "farthest-corner", "sides"];

impl Ray {
    /// Parse the arguments of `ray()`.
    pub fn parse(args: &[&[Token]], ctx: &LengthContext) -> Option<Ray> {
        let (mut angle, mut size, mut contain, mut at) = (None, None, false, None);
        let mut i = 0;
        while i < args.len() {
            let a = args[i];
            if let Some(k) = values::ident(a) {
                if let Some(n) = RAY_SIZES.iter().position(|s| *s == k) {
                    if size.replace(n as u8).is_some() { return None; }
                } else if k == "contain" {
                    if contain { return None; }
                    contain = true;
                } else if k == "at" {
                    if at.is_some() { return None; }
                    // The longest run of position parts that parses.
                    let mut end = i + 1;
                    while end < args.len() && end < i + 5 && values::ident(args[end]).is_none_or(|k| matches!(k.as_str(), "left" | "right" | "top" | "bottom" | "center")) && !super::angle(args[end]).is_some_and(|_| matches!(args[end], [Token::Dimension(..)])) {
                        end += 1;
                    }
                    let mut found = None;
                    for e in (i + 2..=end).rev() {
                        if let Some(p) = clip_path::parse_position(&args[i + 1..e], ctx) {
                            found = Some((p, e));
                            break;
                        }
                    }
                    let (p, e) = found?;
                    at = Some(p);
                    i = e;
                    continue;
                } else {
                    return None;
                }
            } else {
                // (A unitless zero is not an angle here.)
                if matches!(a, [Token::Number(..)]) { return None; }
                let deg = super::angle_degrees(a)?;
                if angle.replace(deg).is_some() { return None; }
            }
            i += 1;
        }
        Some(Ray { angle: angle?, size: size.unwrap_or(0), contain, at })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Motion {
    pub path: Option<Arc<ClipPath>>,
    /// The path is a `ray()` in the reference box of `path` (a `Box`).
    pub ray: Option<Ray>,
    pub explicit_center: bool,
    pub distance: Length,
    pub rotate: OffsetRotate,
    pub anchor: OffsetPosition,
    pub position: OffsetPosition,
}

pub static INITIAL: Motion = Motion {
    path: None, ray: None, explicit_center: false, distance: Length::Px(0.0),
    rotate: OffsetRotate { follows_path: true, degrees: 0.0 },
    anchor: OffsetPosition::Auto, position: OffsetPosition::Normal,
};

impl ComputedStyle {
    pub fn motion(&self) -> &Motion { self.motion.as_deref().unwrap_or(&INITIAL) }
    pub fn motion_mut(&mut self) -> &mut Motion { self.motion.get_or_insert_with(|| Box::new(INITIAL.clone())) }
    pub fn has_motion_path(&self) -> bool { self.motion.as_ref().is_some_and(|m| m.path.is_some()) }
}

impl OffsetPosition {
    fn parse(parts: &[&[Token]], ctx: &LengthContext, normal: bool) -> Option<Self> {
        match parts {
            [p] if values::is_ident(p,"auto") => Some(Self::Auto),
            [p] if normal && values::is_ident(p,"normal") => Some(Self::Normal),
            // (The three-value `<position>` form is gone from the grammar.)
            _ if parts.len() == 3 => None,
            _ => clip_path::parse_position(parts,ctx).map(|(x,y)| Self::Coordinates(x,y)),
        }
    }
}

impl OffsetRotate {
    fn parse(parts: &[&[Token]]) -> Option<Self> {
        if parts.is_empty() || parts.len() > 2 { return None; }
        let mut facing = None;
        let mut degrees = None;
        for part in parts {
            if let Some(direction) = values::ident(part) {
                let reverse = match direction.as_str() { "auto" => false, "reverse" => true, _ => return None };
                if facing.replace(reverse).is_some() { return None; }
            } else {
                // The angle grammar requires units, even for zero.
                if matches!(**part,[Token::Number(..)]) { return None; }
                let angle = super::angle_degrees(part)?;
                if degrees.replace(angle).is_some() { return None; }
            }
        }
        Some(Self { follows_path: facing.is_some(), degrees: degrees.unwrap_or(0.0) + if facing == Some(true) { 180.0 } else { 0.0 } })
    }
}

pub fn property(name: &str) -> bool {
    matches!(name, "offset" | "offset-path" | "offset-distance" | "offset-rotate" | "offset-position" | "offset-anchor")
}

/// The longhands of the `offset` shorthand, in serialization order, with
/// their initial values.
pub const OFFSET_LONGHANDS: [(&str, &str); 5] = [
    ("offset-position", "normal"), ("offset-path", "none"), ("offset-distance", "0px"), ("offset-rotate", "auto"), ("offset-anchor", "auto"),
];

/// The components of an `offset` shorthand, by longhand.
#[derive(Debug, Default)]
pub struct OffsetSplit<'a, 'b> {
    pub position: &'a [&'b [Token]],
    pub path: &'a [&'b [Token]],
    pub distance: &'a [&'b [Token]],
    pub rotate: &'a [&'b [Token]],
    pub anchor: &'a [&'b [Token]],
}

fn path_valid(parts: &[&[Token]], ctx: &LengthContext) -> bool {
    if parts.len() == 1 && values::is_ident(parts[0], "none") {
        return true;
    }
    if parts.iter().any(|p| super::fn_name(p).as_deref() == Some("ray")) {
        ray(parts, ctx).is_some()
    } else {
        matches!(path(parts, ctx), Some(Some(_)))
    }
}

/// `[ <'offset-position'>? [ <'offset-path'> [ <'offset-distance'> || <'offset-rotate'> ]? ]? ]! [ / <'offset-anchor'> ]?`
pub fn split_offset<'a, 'b>(comps: &'a [&'b [Token]], ctx: &LengthContext) -> Option<OffsetSplit<'a, 'b>> {
    let slash = comps.iter().position(|c| matches!(c, [Token::Delim('/')]));
    let (left, anchor): (&[&[Token]], &[&[Token]]) = match slash {
        Some(i) => (&comps[..i], &comps[i + 1..]),
        None => (comps, &[]),
    };
    if slash.is_some() && OffsetPosition::parse(anchor, ctx, false).is_none() {
        return None;
    }
    let box_kw = |c: &[Token]| values::ident(c).is_some_and(|k| clip_path::shape_box_keyword(&k).is_some());
    for k in (0..=left.len().min(4)).rev() {
        let position = &left[..k];
        if k > 0 && OffsetPosition::parse(position, ctx, true).is_none() {
            continue;
        }
        let rest = &left[k..];
        if rest.is_empty() {
            if k == 0 {
                return None;
            }
            return Some(OffsetSplit { position, anchor, ..Default::default() });
        }
        // The path: `none`, or one shape / ray / url with a reference box.
        let mut n = 1;
        if !values::is_ident(rest[0], "none") {
            while n < rest.len() && n < 2 && (box_kw(rest[n]) || box_kw(rest[0])) && !matches!(rest[n], [Token::Number(..)] | [Token::Percentage(_)] | [Token::Dimension(..)]) {
                n += 1;
            }
        }
        let (path_parts, tail) = rest.split_at(n.min(rest.len()));
        if !path_valid(path_parts, ctx) {
            continue;
        }
        let lengthish = |c: &[Token]| len_no_auto(c, ctx).is_some() || matches!(c, [Token::Number(n, _)] if *n == 0.0);
        let rotate_ok = |r: &[&[Token]]| OffsetRotate::parse(r).is_some();
        let split = match tail.len() {
            0 => Some((&tail[..0], &tail[..0])),
            1 if lengthish(tail[0]) => Some((tail, &tail[..0])),
            1 if rotate_ok(tail) => Some((&tail[..0], tail)),
            2 if lengthish(tail[0]) && rotate_ok(&tail[1..]) => Some((&tail[..1], &tail[1..])),
            2 if lengthish(tail[1]) && rotate_ok(&tail[..1]) => Some((&tail[1..], &tail[..1])),
            2 if rotate_ok(tail) => Some((&tail[..0], tail)),
            3 if lengthish(tail[0]) && rotate_ok(&tail[1..]) => Some((&tail[..1], &tail[1..])),
            3 if lengthish(tail[2]) && rotate_ok(&tail[..2]) => Some((&tail[2..], &tail[..2])),
            _ => None,
        };
        let Some((distance, rotate)) = split else { continue };
        return Some(OffsetSplit { position, path: path_parts, distance, rotate, anchor });
    }
    None
}

/// Apply the `offset` shorthand: the longhands it names take their
/// values, the rest their initial values.
fn apply_offset(parts: &[&[Token]], style: &mut ComputedStyle, ctx: &LengthContext) {
    let Some(split) = split_offset(parts, ctx) else { return };
    for (name, initial) in OFFSET_LONGHANDS {
        let given = match name {
            "offset-position" => split.position,
            "offset-path" => split.path,
            "offset-distance" => split.distance,
            "offset-rotate" => split.rotate,
            _ => split.anchor,
        };
        if given.is_empty() {
            let tokens = rabbithole_css::Tokenizer::tokenize(initial);
            let comps = values::components(&tokens);
            apply(name, &comps, style, ctx);
        } else {
            apply(name, given, style, ctx);
        }
    }
}

/// A `ray()` with its optional reference box.
fn ray(parts: &[&[Token]], ctx: &LengthContext) -> Option<(Ray, ShapeBox)> {
    let mut ray = None;
    let mut reference = None;
    for p in parts {
        if super::fn_name(p).as_deref() == Some("ray") {
            if !matches!(p.last(), Some(Token::CloseParen)) { return None; }
            let args = values::components(&p[1..p.len() - 1]);
            if ray.replace(Ray::parse(&args, ctx)?).is_some() { return None; }
        } else {
            let b = values::ident(p).and_then(|k| clip_path::shape_box_keyword(&k))?;
            if reference.replace(b).is_some() { return None; }
        }
    }
    Some((ray?, reference.unwrap_or(ShapeBox::Border)))
}

fn path(parts: &[&[Token]], ctx: &LengthContext) -> Option<Option<ClipPath>> {
    for part in parts {
        // (Only `path()` takes no fill rule here: Motion Path 1 §2.1.)
        if super::fn_name(part).as_deref() == Some("path") && part.iter().any(|t| matches!(t, Token::Ident(k) if k.eq_ignore_ascii_case("evenodd") || k.eq_ignore_ascii_case("nonzero"))) {
            return None;
        }
    }
    // A `url()` keeps its text; it stands alone.
    if let [c] = parts {
        if let Some(url) = crate::cascade::url_of(c) {
            return Some(Some(ClipPath::Url(url)));
        }
    }
    let path = clip_path::parse_shape_value(parts, ctx, ShapeBox::Border)?;
    match &path {
        Some(ClipPath::Url(_) | ClipPath::Image(_) | ClipPath::Box(ShapeBox::Margin | ShapeBox::HalfBorder) |
            ClipPath::Shape(_, ShapeBox::Margin | ShapeBox::HalfBorder)) => None,
        _ => Some(path),
    }
}

pub fn apply(name: &str, parts: &[&[Token]], style: &mut ComputedStyle, ctx: &LengthContext) -> bool {
    match name {
        "offset" => apply_offset(parts, style, ctx),
        "offset-path" => {
            if parts.iter().any(|p| super::fn_name(p).as_deref() == Some("ray")) {
                if let Some((r, b)) = ray(parts, ctx) {
                    let m = style.motion_mut();
                    m.path = Some(Arc::new(ClipPath::Box(b)));
                    m.ray = Some(r);
                    m.explicit_center = r.at.is_some();
                }
            } else if let Some(path) = path(parts,ctx) {
                let m = style.motion_mut();
                m.ray = None;
                m.path = path.map(Arc::new);
                m.explicit_center = parts.iter().any(|p| p.iter().any(|t| matches!(t,Token::Ident(s) if s.eq_ignore_ascii_case("at"))));
            }
        }
        "offset-distance" => {
            if let [p] = parts {
                if let Some(v) = len_no_auto(p,ctx) { style.motion_mut().distance = v; }
            }
        }
        "offset-rotate" => {
            if let Some(v) = OffsetRotate::parse(parts) { style.motion_mut().rotate = v; }
        }
        "offset-anchor" | "offset-position" => {
            if let Some(v) = OffsetPosition::parse(parts,ctx,name == "offset-position") {
                if name == "offset-anchor" { style.motion_mut().anchor = v; } else { style.motion_mut().position = v; }
            }
        }
        _ => return false,
    }
    true
}

pub fn copy(name: &str, from: &ComputedStyle, to: &mut ComputedStyle) {
    if from.motion.is_none() && to.motion.is_none() { return; }
    let src = from.motion();
    let dest = to.motion_mut();
    match name {
        "offset-path" => { dest.path = src.path.clone(); dest.ray = src.ray; dest.explicit_center = src.explicit_center; }
        "offset-distance" => dest.distance = src.distance,
        "offset-anchor" => dest.anchor = src.anchor,
        "offset-position" => dest.position = src.position,
        "offset-rotate" => dest.rotate = src.rotate,
        "offset" => {
            dest.path = src.path.clone();
            dest.ray = src.ray;
            dest.explicit_center = src.explicit_center;
            dest.distance = src.distance;
            dest.anchor = src.anchor;
            dest.position = src.position;
            dest.rotate = src.rotate;
        }
        _ => unreachable!(),
    }
}
