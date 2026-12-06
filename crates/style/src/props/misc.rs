//! Interaction, animation, table and sizing properties, plus accepted
//! no-ops for properties that have no effect on this renderer.

use super::ApplyCtx;
use crate::computed::*;
use crate::values;
use rabbithole_css::Token;

const TIMING_KW: &[&str] = &["ease", "linear", "ease-in", "ease-out", "ease-in-out", "step-start", "step-end"];

fn timing_name(c: &[Token]) -> Option<String> {
    if let Some(kw) = values::ident(c) {
        if TIMING_KW.contains(&kw.as_str()) {
            return Some(kw);
        }
        return None;
    }
    // Keep the arguments: `cubic-bezier(0.4, 0, 0.2, 1)`, `steps(4, end)`.
    let name = super::fn_name(c)?;
    if name != "cubic-bezier" && name != "steps" {
        return None;
    }
    let args: Vec<String> = super::fn_args(c)
        .iter()
        .map(|arg| {
            arg.iter()
                .map(|comp| match comp {
                    [Token::Number(n)] => format!("{n}"),
                    [Token::Ident(i)] => i.to_ascii_lowercase(),
                    _ => String::new(),
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    Some(format!("{name}({})", args.join(", ")))
}

fn parse_transitions(comps: &[&[Token]]) -> Vec<Transition> {
    if comps.len() == 1 && values::is_ident(comps[0], "none") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for item in values::split_commas(comps) {
        let mut t = Transition { allow_discrete: false, property: "all".into(), duration: 0.0, delay: 0.0, timing: "ease".into() };
        let mut times = 0;
        for c in item {
            if let Some(s) = super::seconds(c) {
                if times == 0 {
                    t.duration = s;
                } else {
                    t.delay = s;
                }
                times += 1;
            } else if let Some(tn) = timing_name(c) {
                t.timing = tn;
            } else if let Some(kw) = values::ident(c) {
                match kw.as_str() {
                    "normal" => t.allow_discrete = false,
                    "allow-discrete" => t.allow_discrete = true,
                    _ => t.property = kw,
                }
            }
        }
        out.push(t);
    }
    out
}

fn parse_animations(comps: &[&[Token]]) -> Vec<Animation> {
    if comps.len() == 1 && values::is_ident(comps[0], "none") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for item in values::split_commas(comps) {
        let mut a = Animation {
            name: String::new(),
            name_scope: None,
            duration: 0.0,
            delay: 0.0,
            timing: "ease".into(),
            iterations: Some(1.0),
            direction: "normal".into(),
            fill_mode: "none".into(),
            paused: false,
            timeline: "auto".into(),
        };
        let mut times = 0;
        for c in item {
            if let Some(s) = super::seconds(c) {
                if times == 0 {
                    a.duration = s;
                } else {
                    a.delay = s;
                }
                times += 1;
            } else if let Some(n) = values::number(c) {
                a.iterations = Some(n);
            } else if let Some(tn) = timing_name(c) {
                a.timing = tn;
            } else if let Some(kw) = values::ident(c) {
                match kw.as_str() {
                    "infinite" => a.iterations = None,
                    "normal" | "reverse" | "alternate" | "alternate-reverse" => a.direction = kw,
                    "none" | "forwards" | "backwards" | "both" => a.fill_mode = kw,
                    "running" | "paused" => a.paused = kw == "paused",
                    // Keyframes names are case-sensitive.
                    _ => {
                        a.name = match c {
                            [Token::Ident(s)] => s.clone(),
                            _ => kw,
                        }
                    }
                }
            } else if let [Token::String(s)] = c {
                a.name = s.clone();
            }
        }
        if !a.name.is_empty() || a.duration > 0.0 {
            out.push(a);
        }
    }
    out
}

/// Set a field on every transition entry from a comma-separated list,
/// creating entries as needed.
fn each_transition<T: Clone>(style: &mut ComputedStyle, vals: Vec<T>, f: impl Fn(&mut Transition, T)) {
    if vals.is_empty() {
        return;
    }
    if style.transitions.len() < vals.len() {
        style.transitions.resize(vals.len(), Transition { allow_discrete: false, property: "all".into(), duration: 0.0, delay: 0.0, timing: "ease".into() });
    }
    let n = style.transitions.len();
    for i in 0..n {
        f(&mut style.transitions[i], vals[i % vals.len()].clone());
    }
}

fn each_animation<T: Clone>(style: &mut ComputedStyle, vals: Vec<T>, f: impl Fn(&mut Animation, T)) {
    if vals.is_empty() {
        return;
    }
    if style.animations.len() < vals.len() {
        style.animations.resize(
            vals.len(),
            Animation { name: String::new(), name_scope: None, duration: 0.0, delay: 0.0, timing: "ease".into(), iterations: Some(1.0), direction: "normal".into(), fill_mode: "none".into(), paused: false, timeline: "auto".into() },
        );
    }
    let n = style.animations.len();
    for i in 0..n {
        f(&mut style.animations[i], vals[i % vals.len()].clone());
    }
}

fn single_list<'a, T>(comps: &[&'a [Token]], f: impl Fn(&'a [Token]) -> Option<T>) -> Option<Vec<T>> {
    values::split_commas(comps).iter().map(|l| if l.len() == 1 { f(l[0]) } else { None }).collect()
}

pub(crate) fn apply_animation_names(name: &str, comps: &[&[Token]], style: &mut ComputedStyle, scope: Option<rabbithole_dom::NodeId>) {
    if matches!(name, "animation" | "-webkit-animation") {
        style.animations = parse_animations(comps);
        for animation in &mut style.animations {
            animation.name_scope = scope;
        }
    } else if let Some(names) = single_list(comps, |tokens| match tokens {
        [Token::Ident(name) | Token::String(name)] => Some(name.clone()),
        _ => None,
    }) {
        if names.len() == 1 && names[0] == "none" {
            style.animations.clear();
        } else {
            each_animation(style, names, |animation, name| {
                animation.name = name;
                animation.name_scope = scope;
            });
        }
    }
}

thread_local! {
    static CONTAINERS_SEEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn note_container(inline: bool) {
    if inline {
        CONTAINERS_SEEN.with(|c| c.set(true));
    }
}

/// Whether some element was styled as a query container since the last
/// call (the engine then measures containers after layout).
pub fn take_containers_seen() -> bool {
    CONTAINERS_SEEN.with(|c| c.replace(false))
}

/// `container-type`: (size container, query container); `normal` is
/// neither. `scroll-state` queries are not supported.
fn container_type(comps: &[&[Token]]) -> Option<(bool, bool)> {
    match comps {
        [c] if values::is_ident(c, "normal") => Some((false, false)),
        [c] if values::is_ident(c, "size") => Some((true, true)),
        [c] if values::is_ident(c, "inline-size") => Some((false, true)),
        [c] if values::is_ident(c, "scroll-state") => Some((false, false)),
        _ => None,
    }
}

/// `container-name`: `none` or identifiers.
fn container_names(comps: &[&[Token]]) -> Option<Option<std::rc::Rc<Vec<String>>>> {
    if let [c] = comps {
        if values::is_ident(c, "none") {
            return Some(None);
        }
    }
    let mut names = Vec::new();
    for c in comps {
        let n = values::ident(c)?;
        if matches!(n.as_str(), "none" | "and" | "or" | "not" | "initial" | "inherit" | "unset" | "default") {
            return None;
        }
        match c {
            [Token::Ident(raw)] => names.push(raw.clone()),
            _ => return None,
        }
    }
    (!names.is_empty()).then(|| Some(std::rc::Rc::new(names)))
}

pub fn apply(name: &str, comps: &[&[Token]], style: &mut ComputedStyle, ctx: &ApplyCtx) -> bool {
    let name = match name {
        "-webkit-user-select" | "-moz-user-select" | "-ms-user-select" => "user-select",
        "-webkit-appearance" | "-moz-appearance" => "appearance",
        "-webkit-transition" | "-moz-transition" | "-o-transition" => "transition",
        "-webkit-transition-property" => "transition-property",
        "-webkit-transition-duration" => "transition-duration",
        "-webkit-transition-timing-function" => "transition-timing-function",
        "-webkit-transition-delay" => "transition-delay",
        "-webkit-animation" | "-moz-animation" => "animation",
        "-webkit-animation-name" => "animation-name",
        "-webkit-animation-duration" => "animation-duration",
        "-webkit-animation-timing-function" => "animation-timing-function",
        "-webkit-animation-delay" => "animation-delay",
        "-webkit-animation-iteration-count" => "animation-iteration-count",
        "-webkit-animation-direction" => "animation-direction",
        "-webkit-animation-fill-mode" => "animation-fill-mode",
        "-webkit-animation-play-state" => "animation-play-state",
        "-webkit-overflow-scrolling" => "overscroll-behavior",
        n => n,
    };
    let c0 = comps[0];
    match name {
        "pointer-events" => {
            if let Some(kw) = values::ident(c0) {
                if let Some(v) = PointerEvents::parse(&kw) {
                    style.pointer_events = v;
                }
            }
        }
        "user-select" => {
            if let Some(kw) = values::ident(c0) {
                style.user_select = match kw.as_str() {
                    "none" => UserSelect::None,
                    "text" => UserSelect::Text,
                    "all" => UserSelect::All,
                    "contain" | "element" => UserSelect::Contain,
                    _ => UserSelect::Auto,
                };
            }
        }
        "resize" => {
            if let Some(kw) = values::ident(c0) {
                style.resize = match kw.as_str() {
                    "both" => Resize::Both,
                    "horizontal" | "inline" => Resize::Horizontal,
                    "vertical" | "block" => Resize::Vertical,
                    _ => Resize::None,
                };
            }
        }
        "contain-intrinsic-size" | "contain-intrinsic-width" | "contain-intrinsic-height" | "contain-intrinsic-inline-size" | "contain-intrinsic-block-size" => {
            // [ auto? [ none | <length> ] ]{1,2}
            let mut vals: Vec<(Option<f32>, bool)> = Vec::new();
            let mut i = 0;
            while i < comps.len() {
                let auto = values::is_ident(comps[i], "auto");
                if auto {
                    i += 1;
                }
                let Some(c) = comps.get(i) else { return true };
                if values::is_ident(c, "none") {
                    vals.push((None, auto));
                } else {
                    match super::px(c, ctx) {
                        Some(v) if v >= 0.0 => vals.push((Some(v), auto)),
                        _ => return true,
                    }
                }
                i += 1;
            }
            match (name, vals.as_slice()) {
                ("contain-intrinsic-size", [v]) => {
                    (style.contain_intrinsic_width, style.contain_intrinsic_width_auto) = *v;
                    (style.contain_intrinsic_height, style.contain_intrinsic_height_auto) = *v;
                }
                ("contain-intrinsic-size", [w, h]) => {
                    (style.contain_intrinsic_width, style.contain_intrinsic_width_auto) = *w;
                    (style.contain_intrinsic_height, style.contain_intrinsic_height_auto) = *h;
                }
                ("contain-intrinsic-width" | "contain-intrinsic-inline-size", [v]) => (style.contain_intrinsic_width, style.contain_intrinsic_width_auto) = *v,
                ("contain-intrinsic-height" | "contain-intrinsic-block-size", [v]) => (style.contain_intrinsic_height, style.contain_intrinsic_height_auto) = *v,
                _ => {}
            }
        }
        "overscroll-behavior" | "overscroll-behavior-x" | "overscroll-behavior-y" | "overscroll-behavior-inline" | "overscroll-behavior-block" => {
            let kw = |c: &[Token]| match values::ident(c).as_deref() {
                Some("auto") => Some(Overscroll::Auto),
                Some("contain") => Some(Overscroll::Contain),
                Some("none") => Some(Overscroll::None),
                _ => None,
            };
            match name {
                "overscroll-behavior" => {
                    if comps.len() <= 2 {
                        if let (Some(x), Some(y)) = (kw(c0), kw(comps.get(1).copied().unwrap_or(c0))) {
                            style.overscroll_x = x;
                            style.overscroll_y = y;
                        }
                    }
                }
                "overscroll-behavior-x" | "overscroll-behavior-inline" => {
                    if let Some(v) = kw(c0) {
                        style.overscroll_x = v;
                    }
                }
                _ => {
                    if let Some(v) = kw(c0) {
                        style.overscroll_y = v;
                    }
                }
            }
        }
        "scroll-behavior" => {
            if let Some(k) = values::ident(c0).filter(|k| matches!(k.as_str(), "auto" | "smooth")) {
                style.scroll_smooth = k == "smooth";
            }
        }
        "overflow-anchor" => {
            if let Some(kw) = values::ident(c0).filter(|k| matches!(k.as_str(), "auto" | "none")) {
                style.overflow_anchor_none = kw == "none";
            }
        }
        "box-decoration-break" | "-webkit-box-decoration-break" => {
            match values::ident(c0).as_deref() {
                Some("clone") => style.box_decoration_clone = true,
                Some("slice") => style.box_decoration_clone = false,
                _ => {}
            }
        }
        "content-visibility" => {
            if let Some(kw) = values::ident(c0) {
                style.content_visibility_hidden = kw == "hidden";
                if kw == "hidden" {
                    style.cv_contain |= (!style.contain_paint as u8) | ((!style.contain_layout as u8) << 1) | ((!style.contain_size as u8) << 2);
                    style.contain_paint = true;
                    style.contain_layout = true;
                    style.contain_size = true;
                } else {
                    // (An earlier `hidden` declaration lost the cascade:
                    // its layout and paint containment go. Its size
                    // containment is kept, as before.)
                    let cv = std::mem::take(&mut style.cv_contain);
                    style.contain_paint &= cv & 1 == 0;
                    style.contain_layout &= cv & 2 == 0;
                }
                if kw != "visible" {
                    style.creates_stacking_context = true;
                }
            }
        }
        "accent-color" => {
            if values::ident(c0).is_some_and(|k| k == "auto") {
                style.accent_color = None;
            } else if comps.len() == 1 {
                match values::parse_color_component(c0) {
                    Some(values::ColorValue::Color(c)) => style.accent_color = Some(c),
                    Some(values::ColorValue::CurrentColor) => style.accent_color = Some(style.color),
                    None => {}
                }
            }
        }
        "color-scheme" => {
            // The first of `light` / `dark` listed is the preferred scheme
            // (we render light: `dark` alone or first switches controls).
            let kws: Vec<String> = comps.iter().filter_map(|c| values::ident(c)).collect();
            if !kws.is_empty() {
                style.color_scheme_dark = kws.iter().find(|k| *k == "light" || *k == "dark").is_some_and(|k| k == "dark");
            }
        }
        "appearance" => {
            if let Some(kw) = values::ident(c0).filter(|k| appearance_keyword(k)) {
                style.appearance = if kw == "none" { Appearance::None } else { Appearance::Auto };
            }
        }
        "transition" => style.transitions = parse_transitions(comps),
        "transition-property" => {
            if let Some(v) = single_list(comps, |c| values::ident(c)) {
                if v.len() == 1 && v[0] == "none" {
                    style.transitions.clear();
                } else {
                    each_transition(style, v, |t, p| t.property = p);
                }
            }
        }
        "transition-duration" => {
            if let Some(v) = single_list(comps, super::seconds) {
                each_transition(style, v, |t, d| t.duration = d);
            }
        }
        "transition-delay" => {
            if let Some(v) = single_list(comps, super::seconds) {
                each_transition(style, v, |t, d| t.delay = d);
            }
        }
        "transition-timing-function" => {
            if let Some(v) = single_list(comps, timing_name) {
                each_transition(style, v, |t, f| t.timing = f);
            }
        }
        "transition-behavior" => {
            if let Some(v) = single_list(comps, |c| match values::ident(c)?.as_str() {
                "normal" => Some(false),
                "allow-discrete" => Some(true),
                _ => None,
            }) {
                each_transition(style, v, |t, allow| t.allow_discrete = allow);
            }
        }
        "animation" | "animation-name" => apply_animation_names(name, comps, style, None),
        "animation-duration" => {
            if let Some(v) = single_list(comps, super::seconds) {
                each_animation(style, v, |a, d| a.duration = d);
            }
        }
        "animation-delay" => {
            if let Some(v) = single_list(comps, super::seconds) {
                each_animation(style, v, |a, d| a.delay = d);
            }
        }
        "animation-timing-function" => {
            if let Some(v) = single_list(comps, timing_name) {
                each_animation(style, v, |a, f| a.timing = f);
            }
        }
        "animation-iteration-count" => {
            let v = single_list(comps, |c| {
                if values::is_ident(c, "infinite") {
                    Some(None)
                } else {
                    values::number(c).map(Some)
                }
            });
            if let Some(v) = v {
                each_animation(style, v, |a, n| a.iterations = n);
            }
        }
        "animation-direction" => {
            if let Some(v) = single_list(comps, |c| values::ident(c)) {
                each_animation(style, v, |a, d| a.direction = d);
            }
        }
        "animation-fill-mode" => {
            if let Some(v) = single_list(comps, |c| values::ident(c)) {
                each_animation(style, v, |a, f| a.fill_mode = f);
            }
        }
        "animation-play-state" => {
            if let Some(v) = single_list(comps, |c| values::ident(c).filter(|k| k == "paused" || k == "running")) {
                each_animation(style, v, |a, k| a.paused = k == "paused");
            }
        }
        "animation-composition" => {
            if let Some(list) = single_list(comps, |c| AnimationComposition::parse(&values::ident(c)?)) {
                style.animation_composition = Some(list.into());
            }
        }
        "animation-timeline" => {
            let v = single_list(comps, |c| match c {
                [Token::Ident(i)] if i.starts_with("--") => Some(i.clone()),
                [Token::Ident(i)] if i.eq_ignore_ascii_case("auto") || i.eq_ignore_ascii_case("none") => Some(i.to_ascii_lowercase()),
                [Token::Function(f), ..] if f.eq_ignore_ascii_case("scroll") || f.eq_ignore_ascii_case("view") => Some(format!("{}()", f.to_ascii_lowercase())),
                _ => None,
            });
            // (Applied to the animations named; it does not add any.)
            if let Some(v) = v.filter(|v| !v.is_empty()) {
                let n = v.len();
                for (i, a) in style.animations.iter_mut().enumerate() {
                    a.timeline = v[i % n].clone();
                }
            }
        }
        "border-collapse" => match values::ident(c0).as_deref() {
            Some("collapse") => style.border_collapse = true,
            Some("separate") => style.border_collapse = false,
            _ => {}
        },
        "border-spacing" => {
            let spacing = |component: &[Token]| {
                let value = super::px(component, ctx)?;
                // A math expression is range-clamped at computed-value time.
                // A literal negative spacing is invalid.
                (value >= 0.0 || matches!(component.first(), Some(Token::Function(_))))
                    .then_some(value.max(0.0))
            };
            let values = match comps {
                [one] => spacing(one).map(|value| (value, value)),
                [one, two] => spacing(one).zip(spacing(two)),
                _ => None,
            };
            if let Some(values) = values {
                style.border_spacing = values;
            }
        }
        "table-layout" => match values::ident(c0).as_deref() {
            Some("fixed") => style.table_layout_fixed = true,
            Some("auto") => style.table_layout_fixed = false,
            _ => {}
        },
        "caption-side" => match values::ident(c0).as_deref() {
            Some("bottom") | Some("block-end") => style.caption_side_bottom = true,
            Some("top") | Some("block-start") => style.caption_side_bottom = false,
            _ => {}
        },
        "empty-cells" => match values::ident(c0).as_deref() {
            Some("hide") => style.empty_cells_hide = true,
            Some("show") => style.empty_cells_hide = false,
            _ => {}
        },
        "object-fit" => {
            if let Some(kw) = values::ident(c0) {
                style.object_fit = match kw.as_str() {
                    "fill" => ObjectFit::Fill,
                    "contain" => ObjectFit::Contain,
                    "cover" => ObjectFit::Cover,
                    "none" => ObjectFit::None,
                    "scale-down" => ObjectFit::ScaleDown,
                    _ => return true,
                };
            }
        }
        "image-rendering" => {
            if let Some(kw) = values::ident(c0) {
                style.image_rendering_pixelated = matches!(kw.as_str(), "pixelated" | "crisp-edges" | "-webkit-optimize-contrast" | "optimizespeed" | "-moz-crisp-edges");
            }
        }
        "object-position" => {
            if let Some(p) = super::parse_position(comps, ctx) {
                style.object_position = p;
            }
        }
        "aspect-ratio" => {
            // `auto || <ratio>`.
            let auto = comps.iter().any(|c| values::is_ident(c, "auto"));
            if auto && comps.len() == 1 {
                style.aspect_ratio = None;
                style.aspect_ratio_auto = false;
                return true;
            }
            let nums: Vec<f32> = comps.iter().filter_map(|c| values::number(c)).collect();
            let ratio = match nums.len() {
                1 if nums[0] > 0.0 => Some(nums[0]),
                2 if nums[1] > 0.0 && nums[0] > 0.0 => Some(nums[0] / nums[1]),
                _ => None,
            };
            if let Some(r) = ratio {
                style.aspect_ratio = Some(r);
                style.aspect_ratio_auto = auto;
            }
        }
        "inset-inline" | "inset-block" => {
            let vals: Vec<Length> = comps.iter().filter_map(|c| values::parse_length(c).map(|l| l.resolve(ctx))).collect();
            let (a, b) = match vals.len() {
                1 => (vals[0], vals[0]),
                2 => (vals[0], vals[1]),
                _ => return true,
            };
            if name == "inset-inline" {
                style.inset.left = a;
                style.inset.right = b;
            } else {
                style.inset.top = a;
                style.inset.bottom = b;
            }
        }
        "zoom" => {
            // Treat a zoom factor as a font-size multiplier (approximation).
            let f = match c0 {
                [Token::Number(n)] => Some(*n),
                [Token::Percentage(p)] => Some(p / 100.0),
                _ => None,
            };
            if let Some(f) = f {
                if f > 0.0 && f != 1.0 {
                    style.font_size *= f;
                }
            }
        }
        // Only the size containment of size containers matters to layout.
        "container-type" => {
            if let Some((size, inline)) = container_type(comps) {
                style.container_size = size;
                style.container_inline = inline;
                note_container(inline);
            }
        }
        "margin-trim" => {
            // `none | block | inline | [block-start || inline-start ||
            // block-end || inline-end]`
            let kws: Option<Vec<String>> = comps.iter().map(|c| values::ident(c)).collect();
            let Some(kws) = kws else { return true };
            let bits = match kws.as_slice() {
                [k] if k == "none" => Some(0),
                [k] if k == "block" => Some(MARGIN_TRIM_BLOCK_START | MARGIN_TRIM_BLOCK_END),
                [k] if k == "inline" => Some(MARGIN_TRIM_INLINE_START | MARGIN_TRIM_INLINE_END),
                _ => kws.iter().try_fold(0u8, |acc, k| {
                    let bit = match k.as_str() {
                        "block-start" => MARGIN_TRIM_BLOCK_START,
                        "block-end" => MARGIN_TRIM_BLOCK_END,
                        "inline-start" => MARGIN_TRIM_INLINE_START,
                        "inline-end" => MARGIN_TRIM_INLINE_END,
                        _ => return None,
                    };
                    (acc & bit == 0).then_some(acc | bit)
                }),
            };
            if let Some(b) = bits {
                style.margin_trim = b;
            }
        }
        "container-name" => {
            if let Some(names) = container_names(comps) {
                style.container_names = names;
            }
        }
        "container" => {
            // `<container-name> [ / <container-type> ]?`
            let slash = comps.iter().position(|c| matches!(c, [Token::Delim('/')]));
            let (names, ty) = match slash {
                Some(i) => (&comps[..i], Some(&comps[i + 1..])),
                None => (comps, None),
            };
            let (Some(names), Some((size, inline))) = (container_names(names), ty.map_or(Some((false, false)), container_type)) else { return true };
            style.container_names = names;
            style.container_size = size;
            style.container_inline = inline;
            note_container(inline);
        }
        "caret-color" => match comps {
            [c] if values::is_ident(c, "auto") => {
                if style.rare.is_some() {
                    style.rare_mut().caret_color = None;
                }
            }
            [c] => match values::parse_color_component(c) {
                Some(values::ColorValue::Color(col)) => style.rare_mut().caret_color = Some(col),
                Some(values::ColorValue::CurrentColor) => style.rare_mut().caret_color = Some(style.color),
                None => {}
            },
            _ => {}
        },
        "interpolate-size" => {
            if let [c] = comps {
                match values::ident(c).as_deref() {
                    Some("allow-keywords") => style.interpolate_size_keywords = true,
                    Some("numeric-only") => style.interpolate_size_keywords = false,
                    _ => {}
                }
            }
        }
        "scroll-snap-type" | "scroll-snap-align" | "scrollbar-width"
        | "scrollbar-color" | "scrollbar-gutter" | "column-gap-x"
        | "image-orientation" | "print-color-adjust" | "-webkit-print-color-adjust" | "touch-action"
        | "-ms-touch-action" | "speak" | "page" | "size" | "marks" | "quotes-x" | "all-x"
        | "view-transition-name"
        | "anchor-name" | "position-anchor" | "field-sizing" | "forced-color-adjust" | "math-style"
        | "-webkit-box-sizing" | "-moz-box-sizing" | "-webkit-user-drag" | "-webkit-user-modify" | "-webkit-locale"
        | "-webkit-margin-before" | "-webkit-margin-after" | "-webkit-margin-start" | "-webkit-margin-end"
        | "-webkit-padding-start" | "-webkit-padding-end" | "-webkit-border-image" | "border-image" | "border-image-source"
        | "border-image-slice" | "border-image-width" | "border-image-outset" | "border-image-repeat" | "cursor-x"
        | "nav-index" | "ime-mode" | "behavior" | "filter-x" | "-ms-filter"
        | "-ms-interpolation-mode" | "-ms-overflow-style" | "-ms-high-contrast-adjust" | "-moz-force-broken-image-icon" => {}
        _ => return false,
    }
    true
}

/// The rarely used properties of this module (kept out of [`apply`]:
/// reached only after every other handler declined).
pub fn apply_rare(name: &str, comps: &[&[Token]], style: &mut ComputedStyle, ctx: &ApplyCtx) -> bool {
    match name {
        "scroll-margin" | "scroll-margin-top" | "scroll-margin-right" | "scroll-margin-bottom" | "scroll-margin-left"
        | "scroll-padding" | "scroll-padding-top" | "scroll-padding-right" | "scroll-padding-bottom" | "scroll-padding-left" => {
            apply_scroll_edges(name, comps, style, ctx);
        }
        "font-palette" => {
            if let Some(v) = font_palette(comps) {
                if v.is_some() || style.rare.as_ref().is_some_and(|r| r.font_palette().is_some()) {
                    style.rare_mut().set_more(|m| m.font_palette = v.map(std::rc::Rc::from));
                }
            }
        }
        "hyphenate-limit-chars" => {
            if let Some(v) = hyphenate_limit_chars(comps) {
                if v != [HYPHENATE_AUTO; 3] || style.rare.is_some() {
                    style.rare_mut().set_more(|m| m.hyphenate_limit_chars = v);
                }
            }
        }
        "hyphenate-limit-lines" => {
            if let Some(v) = hyphenate_limit_lines(comps) {
                if v.is_some() || style.rare.is_some() {
                    style.rare_mut().set_more(|m| m.hyphenate_limit_lines = v);
                }
            }
        }
        "shape-image-threshold" => {
            if let Some(v) = shape_image_threshold(comps) {
                let v = v.clamp(0.0, 1.0);
                if v != 0.0 || style.rare.as_ref().is_some_and(|r| r.own.is_some()) {
                    style.rare_mut().set_own(|o| o.shape_image_threshold = v);
                }
            }
        }
        _ => return false,
    }
    true
}

/// A valid `appearance` keyword (CSS UI 4 §7.1: `none | auto | base |
/// base-select | <compat-auto> | <compat-special>`).
pub fn appearance_keyword(kw: &str) -> bool {
    matches!(kw, "none" | "auto" | "base" | "base-select" | "textfield" | "menulist-button" | "button" | "checkbox" | "listbox" | "menulist"
        | "meter" | "progress-bar" | "radio" | "searchfield" | "textarea")
}

/// One `scroll-padding` value (`auto` = `Length::Auto`) or `scroll-margin`
/// value (px); None when invalid.
pub fn scroll_edge(padding: bool, c: &[Token], ctx: &ApplyCtx) -> Option<Length> {
    if padding {
        if values::is_ident(c, "auto") {
            return Some(Length::Auto);
        }
        if matches!(c, [Token::Dimension(v, _) | Token::Percentage(v) | Token::Number(v)] if *v < 0.0) {
            return None;
        }
        return match super::len_no_auto(c, ctx)? {
            Length::Px(v) => Some(Length::Px(v.max(0.0))),
            Length::Percent(p) => Some(Length::Percent(p.max(0.0))),
            l @ (Length::Calc(..) | Length::Math(_)) => Some(l),
            _ => None,
        };
    }
    if matches!(c, [Token::Percentage(_)]) {
        return None;
    }
    super::px_signed(c, ctx).map(Length::Px)
}

/// `scroll-padding*` / `scroll-margin*` (physical sides; the cascade maps
/// the flow-relative ones).
fn apply_scroll_edges(name: &str, comps: &[&[Token]], style: &mut ComputedStyle, ctx: &ApplyCtx) {
    let padding = name.starts_with("scroll-padding");
    let side = match name.rsplit('-').next() {
        Some("top") => Some(0),
        Some("right") => Some(1),
        Some("bottom") => Some(2),
        Some("left") => Some(3),
        _ => None,
    };
    let values: Option<Vec<Length>> = comps.iter().map(|c| scroll_edge(padding, c, ctx)).collect();
    let Some(values) = values else { return };
    let sides: [Length; 4] = match (side, values.as_slice()) {
        (Some(_), [v]) => [*v; 4],
        (None, [a]) => [*a; 4],
        (None, [a, b]) => [*a, *b, *a, *b],
        (None, [a, b, c]) => [*a, *b, *c, *b],
        (None, [a, b, c, d]) => [*a, *b, *c, *d],
        _ => return,
    };
    let current = style.rare.as_ref().and_then(|r| r.scroll()).cloned().unwrap_or_default();
    let mut edges = current;
    for i in 0..4 {
        if side.is_some_and(|s| s != i) {
            continue;
        }
        if padding {
            edges.padding[i] = sides[i];
        } else {
            edges.margin[i] = sides[i].resolve_or_zero(0.0);
        }
    }
    style.scroll_margin_top = edges.margin[0];
    if edges == ScrollEdges::default() {
        if style.rare.as_ref().is_some_and(|r| r.scroll().is_some()) {
            style.rare_mut().set_own(|o| o.scroll = None);
        }
    } else {
        style.rare_mut().set_own(|o| o.scroll = Some(Box::new(edges)));
    }
}

/// `font-palette`: `normal` (`Some(None)`), `light`, `dark` or a
/// `<dashed-ident>`.
pub fn font_palette(comps: &[&[Token]]) -> Option<Option<String>> {
    let [[Token::Ident(k)]] = comps else { return None };
    let l = k.to_ascii_lowercase();
    match l.as_str() {
        "normal" => Some(None),
        "light" | "dark" => Some(Some(l)),
        _ if k.starts_with("--") => Some(Some(k.clone())),
        _ => None,
    }
}

/// `hyphenate-limit-chars`: `[auto | <integer>]{1,3}` (a missing second
/// value is `auto`, a missing third one the second).
pub fn hyphenate_limit_chars(comps: &[&[Token]]) -> Option<[i32; 3]> {
    if comps.is_empty() || comps.len() > 3 {
        return None;
    }
    let one = |c: &[Token]| -> Option<i32> {
        if values::is_ident(c, "auto") {
            return Some(HYPHENATE_AUTO);
        }
        match c {
            [Token::Number(n)] if n.fract() == 0.0 => Some(*n as i32),
            [Token::Function(_), ..] => values::number(c).map(|n| n.round() as i32),
            _ => None,
        }
    };
    let v: Vec<i32> = comps.iter().map(|c| one(c)).collect::<Option<_>>()?;
    Some(match v.as_slice() {
        [a] => [*a, HYPHENATE_AUTO, HYPHENATE_AUTO],
        [a, b] => [*a, *b, *b],
        [a, b, c] => [*a, *b, *c],
        _ => return None,
    })
}

/// `hyphenate-limit-lines`: `no-limit` (`Some(None)`) or a non-negative
/// integer.
pub fn hyphenate_limit_lines(comps: &[&[Token]]) -> Option<Option<u32>> {
    let [c] = comps else { return None };
    if values::is_ident(c, "no-limit") {
        return Some(None);
    }
    let n = match c {
        [Token::Number(n)] if n.fract() == 0.0 => *n,
        [Token::Function(_), ..] => values::number(c)?.round(),
        _ => return None,
    };
    (n >= 0.0).then(|| Some(n.min(u32::MAX as f32) as u32))
}

/// `shape-image-threshold`: a number or percentage (unclamped).
pub fn shape_image_threshold(comps: &[&[Token]]) -> Option<f32> {
    let [c] = comps else { return None };
    match c {
        [Token::Number(n)] => Some(*n),
        [Token::Percentage(p)] => Some(*p / 100.0),
        [Token::Function(_), ..] => values::number(c),
        _ => None,
    }
}
