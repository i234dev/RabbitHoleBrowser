//! CSSOM computed values of keyword properties and plain colors.
use super::{color_css, escape_css_identifier};
use rabbithole_style::{ComputedStyle, Continuation, TextAlign};

/// A unit variant name in kebab case (`ScaleDown` → `scale-down`).
fn kebab<T: std::fmt::Debug>(v: T) -> String {
    let name = format!("{v:?}");
    let mut out = String::with_capacity(name.len() + 4);
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

pub(super) const BLEND_MODES: [&str; 18] = [
    "normal", "multiply", "screen", "overlay", "darken", "lighten", "color-dodge", "color-burn", "hard-light",
    "soft-light", "difference", "exclusion", "hue", "saturation", "color", "luminosity", "plus-lighter", "plus-darker",
];

fn text_align(a: TextAlign) -> &'static str {
    match a {
        TextAlign::Start => "start",
        TextAlign::End => "end",
        TextAlign::Left => "left",
        TextAlign::Right => "right",
        TextAlign::Center => "center",
        TextAlign::Justify => "justify",
    }
}

fn decoration_lines(s: &ComputedStyle) -> String {
    let d = s.text_decoration;
    match d.error {
        1 => return "spelling-error".into(),
        2 => return "grammar-error".into(),
        _ => {}
    }
    let parts: Vec<&str> = [(d.underline, "underline"), (d.overline, "overline"), (d.line_through, "line-through"), (d.blink, "blink")]
        .into_iter().filter(|p| p.0).map(|p| p.1).collect();
    if parts.is_empty() { "none".into() } else { parts.join(" ") }
}

fn emphasis_style(s: &ComputedStyle) -> String {
    use rabbithole_style::EmphasisStyle;
    match &s.text_emphasis_style {
        EmphasisStyle::None => "none".into(),
        EmphasisStyle::Custom(t) => format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\"")),
        EmphasisStyle::Shape { open, shape } => {
            let vertical = matches!(s.writing_mode, rabbithole_style::WritingMode::VerticalRl | rabbithole_style::WritingMode::VerticalLr);
            let shape = if *shape == 0 { if vertical { 5 } else { 2 } } else { *shape };
            let name = ["", "dot", "circle", "double-circle", "triangle", "sesame"][usize::from(shape.min(5))];
            if *open { format!("open {name}") } else { name.into() }
        }
    }
}

/// The computed value of `prop` when it is one of these properties.
pub(super) fn computed(s: &ComputedStyle, prop: &str) -> Option<String> {
    use rabbithole_style::{FlexWrap, ListStylePosition, Overscroll, TextOverflow, WritingMode};
    let overscroll = |o: Overscroll| kebab(o);
    Some(match prop {
        "contain-intrinsic-width" | "contain-intrinsic-height" | "contain-intrinsic-inline-size" | "contain-intrinsic-block-size" | "contain-intrinsic-size" => {
            let width = (s.contain_intrinsic_width, s.contain_intrinsic_width_auto);
            let height = (s.contain_intrinsic_height, s.contain_intrinsic_height_auto);
            let one = |(v, auto): (Option<f32>, bool)| {
                let value = v.map_or_else(|| "none".to_string(), super::px);
                if auto { format!("auto {value}") } else { value }
            };
            let vertical = s.writing_mode.is_vertical();
            match prop {
                "contain-intrinsic-width" => one(width),
                "contain-intrinsic-height" => one(height),
                "contain-intrinsic-inline-size" => one(if vertical { height } else { width }),
                "contain-intrinsic-block-size" => one(if vertical { width } else { height }),
                _ if width == height => one(width),
                _ => format!("{} {}", one(width), one(height)),
            }
        }
        "margin-trim" => {
            use rabbithole_style::{MARGIN_TRIM_BLOCK_END as END, MARGIN_TRIM_BLOCK_START as START};
            match (s.margin_trim & START != 0, s.margin_trim & END != 0) {
                (true, true) => "block".into(),
                (true, false) => "block-start".into(),
                (false, true) => "block-end".into(),
                (false, false) => "none".into(),
            }
        }
        "clear" if s.clear_logical && s.clear != rabbithole_style::Clear::Both => (if s.clear == rabbithole_style::Clear::Left { "inline-start" } else { "inline-end" }).into(),
        "clear" => kebab(s.clear),
        "object-fit" if s.object_fit == rabbithole_style::ObjectFit::CoverScaleDown => "cover scale-down".into(),
        "object-fit" => kebab(s.object_fit),
        "resize" => kebab(s.resize),
        "unicode-bidi" => kebab(s.unicode_bidi),
        "user-select" => kebab(s.user_select),
        "flex-wrap" => match s.flex_wrap {
            FlexWrap::NoWrap => "nowrap".into(),
            // (`balance` implies `wrap`, which is left out.)
            FlexWrap::Wrap if s.flex_wrap_balance => "balance".into(),
            FlexWrap::Wrap => "wrap".into(),
            FlexWrap::WrapReverse if s.flex_wrap_balance => "wrap-reverse balance".into(),
            FlexWrap::WrapReverse => "wrap-reverse".into(),
        },
        "flex-line-count" => s.flex_line_count.unwrap_or(1).to_string(),
        "list-style-position" => if s.list_style_position == ListStylePosition::Inside { "inside" } else { "outside" }.into(),
        "text-overflow" => match &s.text_overflow {
            TextOverflow::Clip => "clip".into(),
            TextOverflow::Ellipsis => "ellipsis".into(),
            TextOverflow::String(t) => format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\"")),
        },
        "max-lines" => super::textprops::max_lines_text(s.max_lines, s.max_lines_auto),
        "continue" => match s.continuation {
            Continuation::Normal => "normal",
            Continuation::Discard => "discard",
            Continuation::Collapse => "collapse",
            Continuation::Legacy => "-webkit-legacy",
        }
        .into(),
        "block-ellipsis" => match &s.block_ellipsis {
            None => "no-ellipsis".into(),
            Some(e) if **e == *"\u{2026}" => "ellipsis".into(),
            Some(e) => format!("\"{}\"", e.replace('\\', "\\\\").replace('"', "\\\"")),
        },
        // The shorthand has a value only for what it can set.
        "-webkit-line-clamp" => {
            let default = s.block_ellipsis.as_deref() == Some("\u{2026}");
            match (s.max_lines, s.max_lines_auto, s.continuation) {
                (None, false, Continuation::Normal) if default => "none".into(),
                (Some(n), false, Continuation::Legacy) if default => n.to_string(),
                _ => String::new(),
            }
        }
        "word-break" => kebab(s.word_break),
        "overflow-wrap" | "word-wrap" => kebab(s.overflow_wrap),
        "text-decoration-style" => kebab(s.text_decoration_style),
        "text-orientation" => kebab(s.text_orientation),
        "writing-mode" => match s.writing_mode {
            WritingMode::HorizontalTb => "horizontal-tb",
            WritingMode::VerticalRl if s.writing_sideways => "sideways-rl",
            WritingMode::VerticalRl => "vertical-rl",
            WritingMode::VerticalLr => "vertical-lr",
            WritingMode::SidewaysLr => "sideways-lr",
        }.into(),
        "scroll-behavior" => if s.scroll_smooth { "smooth" } else { "auto" }.into(),
        "overflow-anchor" => if s.overflow_anchor_none { "none" } else { "auto" }.into(),
        "overscroll-behavior-inline" => overscroll(if s.writing_mode.is_vertical() { s.overscroll_y } else { s.overscroll_x }),
        "overscroll-behavior-block" => overscroll(if s.writing_mode.is_vertical() { s.overscroll_x } else { s.overscroll_y }),
        "overscroll-behavior-x" => overscroll(s.overscroll_x),
        "overscroll-behavior-y" => overscroll(s.overscroll_y),
        "overscroll-behavior" => {
            let (x, y) = (overscroll(s.overscroll_x), overscroll(s.overscroll_y));
            if x == y { x } else { format!("{x} {y}") }
        }
        "box-decoration-break" | "-webkit-box-decoration-break" => if s.box_decoration_clone { "clone" } else { "slice" }.into(),
        "isolation" => if s.isolate { "isolate" } else { "auto" }.into(),
        "interpolate-size" => if s.interpolate_size_keywords { "allow-keywords" } else { "numeric-only" }.into(),
        "mix-blend-mode" => BLEND_MODES.get(usize::from(s.mix_blend_mode)).copied().unwrap_or("normal").into(),
        "image-rendering" => rabbithole_style::IMAGE_RENDERING[usize::from(s.image_rendering) % 5].into(),
        "text-decoration-color" => color_css(s.text_decoration_color.unwrap_or(s.color)),
        "outline" => format!(
            "{} {} {}",
            super::px(s.outline_width),
            if s.outline_auto { "auto" } else { super::border_style_css(s.outline_style) },
            color_css(s.outline_color.unwrap_or(s.color))
        ),
        "outline-style" => if s.outline_auto { "auto".into() } else { super::border_style_css(s.outline_style).into() },
        "hyphens" => ["none", "manual", "auto"].get(usize::from(s.hyphens)).copied().unwrap_or("manual").into(),
        "text-justify" => ["auto", "none", "inter-word", "inter-character"].get(usize::from(s.text_justify)).copied().unwrap_or("auto").into(),
        "text-align-last" => s.text_align_last.map_or("auto", text_align).into(),
        "caret-color" => color_css(s.rare().caret_color.unwrap_or(s.color)),
        "will-change" => s.rare().will_change().map_or("auto", |w| &**w).into(),
        "quotes" => match s.rare().quotes {
            1 => "none".into(),
            2 => "match-parent".into(),
            3 => s.quotes.iter().flat_map(|(a, b)| [a, b]).map(|q| super::css_string(q)).collect::<Vec<_>>().join(" "),
            _ => "auto".into(),
        },
        "font-synthesis" => {
            let r = s.rare();
            let parts: Vec<&str> = [(r.font_synthesis_weight, "weight"), (s.font_synthesis_style, "style"), (s.font_synthesis_small_caps, "small-caps"), (r.font_synthesis_position, "position")]
                .into_iter().filter(|p| p.0).map(|p| p.1).collect();
            if parts.is_empty() { "none".into() } else { parts.join(" ") }
        }
        "font-synthesis-weight" => if s.rare().font_synthesis_weight { "auto" } else { "none" }.into(),
        "font-synthesis-style" => if s.font_synthesis_style { "auto" } else { "none" }.into(),
        "font-synthesis-small-caps" => if s.font_synthesis_small_caps { "auto" } else { "none" }.into(),
        "font-synthesis-position" => if s.rare().font_synthesis_position { "auto" } else { "none" }.into(),
        "text-underline-position" => {
            let u = s.text_underline_position;
            let parts: Vec<&str> = [(u.from_font, "from-font"), (u.under, "under"), (u.left, "left"), (u.right, "right")]
                .into_iter().filter(|p| p.0).map(|p| p.1).collect();
            if parts.is_empty() { "auto".into() } else { parts.join(" ") }
        }
        "text-emphasis-position" if s.text_emphasis_auto => "auto".into(),
        "text-emphasis-position" => format!("{}{}", if s.text_emphasis_over { "over" } else { "under" }, if s.text_emphasis_right { "" } else { " left" }),
        "text-emphasis-style" => emphasis_style(s),
        "text-emphasis-color" => color_css(s.text_emphasis_color.unwrap_or(s.color)),
        "text-emphasis" => format!("{} {}", emphasis_style(s), color_css(s.text_emphasis_color.unwrap_or(s.color))),
        "text-decoration-line" => decoration_lines(s),
        "text-decoration" => {
            let mut parts = Vec::new();
            let lines = decoration_lines(s);
            if lines != "none" {
                parts.push(lines);
            }
            let style = kebab(s.text_decoration_style);
            if style != "solid" {
                parts.push(style);
            }
            if s.text_decoration_thickness_from_font {
                parts.push("from-font".into());
            } else if let Some(p) = s.text_decoration_thickness_pct {
                parts.push(format!("{}%", super::fmt_num(p)));
            } else if let Some(t) = s.text_decoration_thickness {
                parts.push(super::px(t));
            }
            if let Some(c) = s.text_decoration_color {
                parts.push(color_css(c));
            }
            if parts.is_empty() { "none".into() } else { parts.join(" ") }
        }
        "text-decoration-thickness" => if s.text_decoration_thickness_from_font {
            "from-font".into()
        } else if let Some(p) = s.text_decoration_thickness_pct {
            format!("{}%", super::fmt_num(p))
        } else {
            s.text_decoration_thickness.map_or_else(|| "auto".into(), super::px)
        },
        "text-underline-offset" => match s.text_underline_offset {
            rabbithole_style::UnderlineOffset::Auto => "auto".into(),
            rabbithole_style::UnderlineOffset::Px(v) => super::px(v),
            rabbithole_style::UnderlineOffset::Percent(p) => format!("{p}%"),
        },
        "text-decoration-inset" if s.text_decoration_inset_auto => "auto".into(),
        "text-decoration-inset" => {
            let (a, b) = (super::position_css(&s.text_decoration_inset.0), super::position_css(&s.text_decoration_inset.1));
            if a == b { a } else { format!("{a} {b}") }
        }
        "hyphenate-character" => s.hyphenate_character.as_deref().map_or_else(|| "auto".into(), |c| format!("\"{}\"", c.replace('\\', "\\\\").replace('"', "\\\""))),
        "text-decoration-skip-ink" => ["auto", "none", "all"].get(usize::from(s.text_decoration_skip_ink)).copied().unwrap_or("auto").into(),
        "line-break" => ["auto", "loose", "strict", "anywhere", "normal"].get(usize::from(s.line_break)).copied().unwrap_or("auto").into(),
        "text-wrap-style" => ["auto", "balance", "stable", "pretty"].get(usize::from(s.text_wrap_style)).copied().unwrap_or("auto").into(),
        "text-wrap-mode" => if s.ws_nowrap { "nowrap" } else { "wrap" }.into(),
        "text-wrap" => {
            let style = ["auto", "balance", "stable", "pretty"].get(usize::from(s.text_wrap_style)).copied().unwrap_or("auto");
            match (s.ws_nowrap, style) {
                (false, "auto") => "wrap".into(),
                (true, "auto") => "nowrap".into(),
                (false, style) => style.into(),
                (true, style) => format!("nowrap {style}"),
            }
        }
        "white-space-collapse" => ["collapse", "preserve", "preserve-breaks", "break-spaces", "discard", "preserve-spaces"].get(usize::from(s.ws_collapse)).copied().unwrap_or("collapse").into(),
        "accent-color" => s.accent_color.map_or_else(|| "auto".into(), color_css),
        "overflow-clip-margin" => {
            let (area, offset) = s.overflow_clip_margin;
            let name = match area {
                rabbithole_style::BoxArea::BorderBox => "border-box",
                rabbithole_style::BoxArea::ContentBox => "content-box",
                rabbithole_style::BoxArea::PaddingBox => "",
            };
            match (name, offset == 0.0) {
                ("", _) => super::px(offset),
                (n, true) => n.into(),
                (n, false) => format!("{n} {}", super::px(offset)),
            }
        }
        "image-orientation" => if s.image_orientation_none { "none" } else { "from-image" }.into(),
        "flex-flow" => {
            let wrap = computed(s, "flex-wrap").unwrap_or_default();
            let dir = match s.flex_direction {
                rabbithole_style::FlexDirection::Row => "row",
                rabbithole_style::FlexDirection::RowReverse => "row-reverse",
                rabbithole_style::FlexDirection::Column => "column",
                rabbithole_style::FlexDirection::ColumnReverse => "column-reverse",
            };
            if wrap == "nowrap" { dir.into() } else if dir == "row" { wrap } else { format!("{dir} {wrap}") }
        }
        "contain" => {
            // (Not the containment `content-visibility` applies.)
            let own = |flag: bool, bit: u8| flag && s.cv_contain & bit == 0;
            let (size, layout, style, paint) = (own(s.contain_size, 4), own(s.contain_layout, 2), own(s.contain_style, 8), own(s.contain_paint, 1));
            if size && layout && style && paint { "strict".into() }
            else if !size && !s.contain_inline_size && layout && style && paint { "content".into() }
            else {
                let parts: Vec<&str> = [(size, "size"), (s.contain_inline_size && !size, "inline-size"), (layout, "layout"), (style, "style"), (paint, "paint")]
                    .into_iter().filter(|p| p.0).map(|p| p.1).collect();
                if parts.is_empty() { "none".into() } else { parts.join(" ") }
            }
        }
        "counter-reset" => {
            if s.counter_reset.is_empty() { "none".into() } else {
                s.counter_reset.iter().map(|c| match (c.reversed, c.value) {
                    (true, None) => format!("reversed({})", escape_css_identifier(&c.name)),
                    (true, Some(v)) => format!("reversed({}) {v}", escape_css_identifier(&c.name)),
                    (false, v) => format!("{} {}", escape_css_identifier(&c.name), v.unwrap_or(0)),
                }).collect::<Vec<_>>().join(" ")
            }
        }
        "counter-increment" | "counter-set" => {
            let list = if prop == "counter-set" { &s.counter_set } else { &s.counter_increment };
            if list.is_empty() { "none".into() } else { list.iter().map(|(n, v)| format!("{} {v}", escape_css_identifier(n))).collect::<Vec<_>>().join(" ") }
        }
        _ => return None,
    })
}
