//! CSSOM serialization of float exclusion shapes. Specified positions retain
//! their authored units. Computed positions resolve to length-percentage pairs.
use super::{position_css, quad, tokens_to_css};
use rabbithole_css::Token;
use rabbithole_style::{BasicShape, ClipPath, ControlAnchor, ControlPoint, Length, ShapeBox, ShapeCommand, ShapeRadius};
use rabbithole_style::values::{components, ident};

/// A computed length: pixels keep six significant digits.
fn length(l: &Length) -> String {
    match l {
        Length::Px(v) => super::precise_px(*v),
        other => position_css(other),
    }
}

fn corner_values(x: &[String], y: &[String]) -> String {
    let x = quad(x);
    let y = quad(y);
    if x == y { x } else { format!("{x} / {y}") }
}

/// One specified argument: unitless zero is `0px` and math functions take
/// their canonical form.
fn arg(c: &[Token]) -> String {
    match c {
        [Token::Number(n, _)] if *n == 0.0 => "0px".into(),
        [Token::Function(_), ..] => match rabbithole_style::specified_math::specified("shape-margin", c, &tokens_to_css) {
            Some(Some(v)) => v,
            _ => tokens_to_css(c),
        },
        _ => tokens_to_css(c),
    }
}

pub(super) fn specified_position(parts: &[&[Token]]) -> String {
    let keyword = |part: &[Token]| ident(part).unwrap_or_default();
    let mut values: Vec<String> = parts.iter().map(|p| ident(p).unwrap_or_else(|| arg(p))).collect();
    let vertical = |s: &str| matches!(s, "top" | "bottom" | "y-start" | "y-end");
    let horizontal = |s: &str| matches!(s, "left" | "right" | "x-start" | "x-end");
    match parts {
        [a] if vertical(&keyword(a)) => values.insert(0, "center".into()),
        [_] => values.push("center".into()),
        [a,b] if vertical(&keyword(a)) || horizontal(&keyword(b)) => values.swap(0,1),
        [a,_,_,_] if vertical(&keyword(a)) => values.rotate_left(2),
        _ => {}
    }
    values.join(" ")
}

pub(super) fn specified(tokens: &[Token], default_box: &str) -> String {
    if tokens.iter().any(|t| matches!(t, Token::Function(name) if ["var","env","attr"].iter().any(|n| name.eq_ignore_ascii_case(n)))) {
        return tokens_to_css(tokens);
    }
    let mut value = None;
    let mut which = None;
    for comp in components(tokens) {
        let Some(Token::Function(name)) = comp.first() else {
            which = Some(tokens_to_css(comp));
            continue;
        };
        if !matches!(comp.last(), Some(Token::CloseParen)) { return tokens_to_css(tokens); }
        let args = components(&comp[1..comp.len()-1]);
        let name = name.to_ascii_lowercase();
        let inner = match name.as_str() {
            "circle" | "ellipse" => {
                let at = args.iter().position(|v| ident(v).as_deref() == Some("at"));
                let radii = &args[..at.unwrap_or(args.len())];
                let mut out: Vec<String> = if radii.iter().all(|r| ident(r).as_deref() == Some("closest-side")) {
                    Vec::new()
                } else {
                    radii.iter().map(|r| arg(r)).collect()
                };
                if let Some(i) = at { out.push(format!("at {}",specified_position(&args[i+1..]))); }
                out.join(" ")
            }
            "inset" => {
                let round = args.iter().position(|v| ident(v).as_deref() == Some("round"));
                let mut out = quad(&args[..round.unwrap_or(args.len())].iter().map(|v| arg(v)).collect::<Vec<_>>());
                if let Some(i) = round {
                    let radii = &args[i+1..];
                    let cut = radii.iter().position(|v| matches!(*v, [Token::Delim('/')]));
                    let x: Vec<_> = radii[..cut.unwrap_or(radii.len())].iter().map(|v| arg(v)).collect();
                    let y: Vec<_> = cut.map_or_else(|| x.clone(), |j| radii[j+1..].iter().map(|v| arg(v)).collect());
                    out.push_str(" round ");
                    out.push_str(&corner_values(&x,&y));
                }
                out
            }
            "rect" | "xywh" => args.iter().map(|a| arg(a)).collect::<Vec<_>>().join(" "),
            "shape" => shape_arguments(&args),
            "polygon" => {
                let mut groups = rabbithole_style::values::split_commas(&args);
                // `nonzero` is the default fill rule.
                if matches!(groups.first().map(Vec::as_slice), Some([r]) if ident(r).as_deref() == Some("nonzero")) {
                    groups.remove(0);
                }
                groups.iter().map(|g| g.iter().map(|a| arg(a)).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join(", ")
            }
            "ray" => {
                // Angle, size (not the default), contain, then the position.
                let ctx = rabbithole_style::values::LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 800.0, viewport_h: 600.0, ch: 8.0, ex: 8.0, ic: 16.0, lh: 19.2 };
                if rabbithole_style::props::motion::Ray::parse(&args, &ctx).is_none() { return tokens_to_css(tokens); }
                let mut angle = None;
                let mut size = None;
                let mut contain = false;
                let mut at = None;
                let mut i = 0;
                while i < args.len() {
                    match ident(args[i]).as_deref() {
                        Some("contain") => contain = true,
                        Some("at") => {
                            let mut end = i + 1;
                            while end < args.len() && !matches!(ident(args[end]).as_deref(), Some("contain" | "closest-side" | "closest-corner" | "farthest-side" | "farthest-corner" | "sides"))
                                && !matches!(args[end], [Token::Dimension(_, u)] if ["deg", "rad", "grad", "turn"].contains(&u.to_ascii_lowercase().as_str()))
                                && !matches!(args[end].first(), Some(Token::Function(_))) {
                                end += 1;
                            }
                            at = Some(specified_position(&args[i + 1..end]));
                            i = end;
                            continue;
                        }
                        Some(k) if k != "closest-side" && rabbithole_style::props::motion::RAY_SIZES.contains(&k) => size = Some(k.to_string()),
                        Some(_) => {}
                        None => {
                            let t = tokens_to_css(args[i]);
                            // (A math function keeps its canonical form.)
                            angle = Some(match rabbithole_style::specified_math::specified("rotate", args[i], &tokens_to_css) {
                                Some(Some(v)) => v,
                                _ => t,
                            });
                        }
                    }
                    i += 1;
                }
                let mut out: Vec<String> = angle.into_iter().collect();
                out.extend(size);
                if contain { out.push("contain".into()); }
                if let Some(p) = at { out.push(format!("at {p}")); }
                out.join(" ")
            }
            "path" => {
                // One path string: its data in the canonical form.
                if let [[Token::String(text)]] = args.as_slice() {
                    if let Some(data) = normalize_path_data(text) {
                        value = Some(format!("path(\"{data}\")"));
                        continue;
                    }
                }
                value = Some(tokens_to_css(comp));
                continue;
            }
            _ => { value = Some(tokens_to_css(comp)); continue; }
        };
        value = Some(format!("{name}({inner})"));
    }
    match (value, which) {
        (Some(s), Some(b)) if b != default_box => format!("{s} {b}"),
        (Some(s), _) | (None,Some(s)) => s,
        _ => tokens_to_css(tokens),
    }
}

/// The specified `border-shape`: each shape with the box written after it.
pub(super) fn border_specified(tokens: &[Token]) -> String {
    let parts = components(tokens);
    let is_shape = |c: &[Token]| matches!(c.first(), Some(Token::Function(_)));
    if !parts.iter().any(|c| is_shape(c)) {
        return tokens_to_css(tokens);
    }
    let mut out: Vec<String> = Vec::new();
    for part in parts {
        out.push(if is_shape(part) { specified(part, "") } else { tokens_to_css(part) });
    }
    out.join(" ")
}

/// The computed `border-shape`: default boxes are left out, and two equal
/// shapes in equal boxes are one.
pub(super) fn border_computed(value: Option<&rabbithole_style::BorderShape>) -> String {
    let Some(v) = value else { return "none".into() };
    match &v.inner {
        Some(inner) if *inner != v.outer => format!(
            "{} {}",
            computed(Some(&v.outer), v.explicit_at[0], ShapeBox::Border),
            computed(Some(inner), v.explicit_at[1], ShapeBox::Padding)
        ),
        _ => computed(Some(&v.outer), v.explicit_at[0], ShapeBox::HalfBorder),
    }
}

/// `shape()` arguments in canonical form: single spaces, without the
/// defaults (`nonzero`, an arc's `ccw`, `small` and `rotate 0deg`).
fn shape_arguments(args: &[&[Token]]) -> String {
    let groups = rabbithole_style::values::split_commas(args);
    groups.iter().enumerate().map(|(n, group)| {
        let arc = group.first().is_some_and(|c| ident(c).as_deref() == Some("arc"));
        let mut out: Vec<String> = Vec::new();
        let mut i = 0;
        while i < group.len() {
            let word = ident(group[i]);
            if n == 0 && i == 0 && word.as_deref() == Some("nonzero") {
            } else if arc && matches!(word.as_deref(), Some("ccw" | "small")) {
            } else if arc && word.as_deref() == Some("rotate") && matches!(group.get(i + 1), Some([Token::Dimension(v, _)]) if *v == 0.0) {
                i += 1;
            } else {
                out.push(arg(group[i]));
            }
            i += 1;
        }
        out.join(" ")
    }).collect::<Vec<_>>().join(", ")
}

/// SVG path data as the serialization of `path()`: commands as written
/// (`z` as `Z`), numbers in their shortest form, single spaces. None when
/// the data does not scan.
pub(super) fn normalize_path_data(data: &str) -> Option<String> {
    let b = data.as_bytes();
    let mut i = 0;
    let mut out = String::with_capacity(data.len());
    let mut cmd: Option<u8> = None;
    let mut index = 0usize;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() || c == b',' {
            i += 1;
            continue;
        }
        if !out.is_empty() { out.push(' '); }
        if c.is_ascii_alphabetic() {
            if !b"MmLlHhVvCcSsQqTtAaZz".contains(&c) {
                return None;
            }
            cmd = Some(c);
            index = 0;
            out.push(if c == b'z' { 'Z' } else { c as char });
            i += 1;
        } else {
            let command = cmd?;
            if matches!(command, b'Z' | b'z') {
                return None;
            }
            if matches!(command, b'A' | b'a') && matches!(index % 7, 3 | 4) {
                // Arc flags are a single digit and need no separator.
                if c != b'0' && c != b'1' {
                    return None;
                }
                out.push(c as char);
                i += 1;
            } else {
                let start = i;
                if matches!(b[i], b'+' | b'-') {
                    i += 1;
                }
                let digits = i;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                if i < b.len() && b[i] == b'.' {
                    i += 1;
                    while i < b.len() && b[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if i == digits || (i == digits + 1 && b[digits] == b'.') {
                    return None;
                }
                if i < b.len() && matches!(b[i], b'e' | b'E') {
                    let mut j = i + 1;
                    if j < b.len() && matches!(b[j], b'+' | b'-') {
                        j += 1;
                    }
                    let exp = j;
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j > exp {
                        i = j;
                    }
                }
                let n: f64 = data[start..i].parse().ok()?;
                out.push_str(&rabbithole_style::color_calc::fmt_number(n));
            }
            index += 1;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn pair(x: &Length, y: &Length) -> String { format!("{} {}", length(x), length(y)) }

fn radius(r: &ShapeRadius) -> String {
    match r {
        ShapeRadius::Len(v) => length(v),
        ShapeRadius::ClosestSide => "closest-side".into(),
        ShapeRadius::FarthestSide => "farthest-side".into(),
        ShapeRadius::ClosestCorner => "closest-corner".into(),
        ShapeRadius::FarthestCorner => "farthest-corner".into(),
    }
}

fn round(out: &mut String, radii: &[(Length, Length);4]) {
    if radii.iter().all(|(x,y)| *x == Length::Px(0.0) && *y == Length::Px(0.0)) { return; }
    out.push_str(" round ");
    out.push_str(&corner_values(&radii.map(|(x,_)| length(&x)),&radii.map(|(_,y)| length(&y))));
}

fn radial(name: &str, radii: &[&ShapeRadius], at: &(Length,Length), explicit: bool) -> String {
    let mut out = Vec::new();
    if !radii.iter().all(|r| **r == ShapeRadius::ClosestSide) {
        out.extend(radii.iter().map(|r| radius(r)));
    }
    if explicit { out.push(format!("at {}",pair(&at.0,&at.1))); }
    format!("{name}({})",out.join(" "))
}

/// Raw attributes retain every complete segment before a syntax error.
pub(super) fn computed_path(data: &str) -> String {
    let mut out = String::new();
    let _ = rabbithole_gfx::path::visit_svg_path(data, |cmd| {
        if out.is_empty() { out.push_str("path(\""); } else { out.push(' '); }
        cmd.append_absolute(&mut out);
    });
    if out.is_empty() { return "none".into(); }
    out.push_str("\")");
    out
}

fn control(c: &ControlPoint, by: bool) -> String {
    let suffix = match (c.anchor,by) {
        (ControlAnchor::Origin,false) | (ControlAnchor::Start,true) => "",
        (ControlAnchor::Origin,_) => " from origin",
        (ControlAnchor::Start,_) => " from start",
        (ControlAnchor::End,_) => " from end",
    };
    format!("{}{suffix}",pair(&c.x,&c.y))
}

fn command(cmd: &ShapeCommand) -> String {
    use ShapeCommand::*;
    let dir = |by: bool| if by { "by" } else { "to" };
    match cmd {
        Move{by,x,y} => format!("move {} {}",dir(*by),pair(x,y)),
        Line{by,x,y} => format!("line {} {}",dir(*by),pair(x,y)),
        HLine{by,x} => format!("hline {} {}",dir(*by),length(x)),
        VLine{by,y} => format!("vline {} {}",dir(*by),length(y)),
        Curve{by,x,y,c1,c2} => {
            let mut s = format!("curve {} {} with {}",dir(*by),pair(x,y),control(c1,*by));
            if let Some(c) = c2 { s.push_str(&format!(" / {}",control(c,*by))); }
            s
        }
        Smooth{by,x,y,c} => {
            let mut s = format!("smooth {} {}",dir(*by),pair(x,y));
            if let Some(c) = c { s.push_str(&format!(" with {}",control(c,*by))); }
            s
        }
        Arc{by,x,y,rx,ry,cw,large,rotation} => {
            let mut s = format!("arc {} {} of {}",dir(*by),pair(x,y),length(rx));
            if let Some(ry) = ry { s.push(' '); s.push_str(&length(ry)); }
            if *cw { s.push_str(" cw"); }
            if *large { s.push_str(" large"); }
            if *rotation != 0.0 { s.push_str(&format!(" rotate {}deg",rotation.to_degrees())); }
            s
        }
        Close => "close".into(),
    }
}

fn basic(shape: &BasicShape, explicit: bool) -> String {
    use BasicShape::*;
    match shape {
        Circle{r,at} => radial("circle",&[r],at,explicit),
        Ellipse{rx,ry,at} => radial("ellipse",&[rx,ry],at,explicit),
        Inset{insets,radii} => {
            let mut s = quad(&insets.map(|v| length(&v)));
            round(&mut s,radii);
            format!("inset({s})")
        }
        Rect{edges,radii} => {
            let mut s = edges.map(|v| length(&v)).join(" ");
            round(&mut s,radii);
            format!("rect({s})")
        }
        Xywh{x,y,w,h,radii} => {
            let mut s = format!("{} {}",pair(x,y),pair(w,h));
            round(&mut s,radii);
            format!("xywh({s})")
        }
        Polygon{evenodd,round,points} => {
            let mut prefix = Vec::new();
            if *evenodd { prefix.push("evenodd".into()); }
            if *round != 0.0 { prefix.push(format!("round {}",super::px(*round))); }
            let mut s = Vec::new();
            if !prefix.is_empty() { s.push(prefix.join(" ")); }
            s.extend(points.iter().map(|(x,y)| pair(x,y)));
            format!("polygon({})",s.join(", "))
        }
        Path{evenodd,path,..} => {
            let rule = if *evenodd { "evenodd, " } else { "" };
            let mut out = format!("path({rule}\"");
            for (i, segment) in path.iter().enumerate() {
                if i != 0 { out.push(' '); }
                rabbithole_gfx::path::append_svg_segment(&mut out, segment);
            }
            out.push_str("\")");
            out
        }
        Shape{evenodd,from,cmds} => {
            let rule = if *evenodd { "evenodd " } else { "" };
            let mut s = vec![format!("{rule}from {}",pair(&from.0,&from.1))];
            s.extend(cmds.iter().map(command));
            format!("shape({})",s.join(", "))
        }
    }
}

pub(super) fn computed(value: Option<&ClipPath>, explicit: bool, default_box: ShapeBox) -> String {
    let (shape,which) = match value {
        Some(ClipPath::Shape(shape,which)) => (Some(shape),which),
        Some(ClipPath::Box(which)) => (None,which),
        _ => return "none".into(),
    };
    let name = match which {
        ShapeBox::Margin => "margin-box", ShapeBox::Border => "border-box",
        ShapeBox::Padding => "padding-box", ShapeBox::Content => "content-box",
        ShapeBox::Fill => "fill-box", ShapeBox::Stroke => "stroke-box", ShapeBox::View => "view-box",
        ShapeBox::HalfBorder => "half-border-box",
    };
    match shape {
        Some(s) if *which != default_box => format!("{} {name}",basic(s,explicit)),
        Some(s) => basic(s,explicit),
        None => name.into(),
    }
}

/// The computed `ray()` of an `offset-path`.
pub(super) fn ray(r: &rabbithole_style::props::motion::Ray, reference: ShapeBox) -> String {
    let deg = (r.angle * 1000.0).round() / 1000.0 + 0.0;
    let mut out = vec![format!("{deg}deg")];
    if r.size != 0 {
        out.push(rabbithole_style::props::motion::RAY_SIZES[r.size as usize % 5].into());
    }
    if r.contain {
        out.push("contain".into());
    }
    if let Some((x, y)) = &r.at {
        out.push(format!("at {}", pair(x, y)));
    }
    let b = match reference {
        ShapeBox::Content => " content-box", ShapeBox::Padding => " padding-box", ShapeBox::Fill => " fill-box",
        ShapeBox::Stroke => " stroke-box", ShapeBox::View => " view-box", _ => "",
    };
    format!("ray({}){b}", out.join(" "))
}
