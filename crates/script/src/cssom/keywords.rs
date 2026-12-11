//! CSSOM computed values of keyword properties and plain colors.
use super::color_css;
use rabbithole_style::{ComputedStyle, TextAlign};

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

const BLEND_MODES: [&str; 18] = [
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
        "clear" => kebab(s.clear),
        "object-fit" => kebab(s.object_fit),
        "resize" => kebab(s.resize),
        "unicode-bidi" => kebab(s.unicode_bidi),
        "user-select" => kebab(s.user_select),
        "flex-wrap" => match s.flex_wrap {
            FlexWrap::NoWrap => "nowrap".into(),
            FlexWrap::Wrap => "wrap".into(),
            FlexWrap::WrapReverse => "wrap-reverse".into(),
        },
        "list-style-position" => if s.list_style_position == ListStylePosition::Inside { "inside" } else { "outside" }.into(),
        "text-overflow" => match &s.text_overflow {
            TextOverflow::Clip => "clip".into(),
            TextOverflow::Ellipsis => "ellipsis".into(),
            TextOverflow::String(t) => format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\"")),
        },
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
        "overscroll-behavior-x" => overscroll(s.overscroll_x),
        "overscroll-behavior-y" => overscroll(s.overscroll_y),
        "overscroll-behavior" => {
            let (x, y) = (overscroll(s.overscroll_x), overscroll(s.overscroll_y));
            if x == y { x } else { format!("{x} {y}") }
        }
        "isolation" => if s.isolate { "isolate" } else { "auto" }.into(),
        "mix-blend-mode" => BLEND_MODES.get(usize::from(s.mix_blend_mode)).copied().unwrap_or("normal").into(),
        "image-rendering" => if s.image_rendering_pixelated { "pixelated" } else { "auto" }.into(),
        "text-decoration-color" => color_css(s.text_decoration_color.unwrap_or(s.color)),
        "outline-style" => if s.outline_auto { "auto".into() } else { super::border_style_css(s.outline_style).into() },
        "hyphens" => ["none", "manual", "auto"].get(usize::from(s.hyphens)).copied().unwrap_or("manual").into(),
        "text-justify" => ["auto", "none", "inter-word", "inter-character"].get(usize::from(s.text_justify)).copied().unwrap_or("auto").into(),
        "text-align-last" => s.text_align_last.map_or("auto", text_align).into(),
        "caret-color" => color_css(s.rare().caret_color.unwrap_or(s.color)),
        "will-change" => s.rare().will_change().map_or("auto", |w| &**w).into(),
        "quotes" => match s.rare().quotes {
            1 => "none".into(),
            2 => "match-parent".into(),
            3 => s.quotes.iter().flat_map(|(a, b)| [a, b]).map(|q| format!("\"{}\"", q.replace('\\', "\\\\").replace('"', "\\\""))).collect::<Vec<_>>().join(" "),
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
        "text-emphasis-position" => format!("{}{}", if s.text_emphasis_over { "over" } else { "under" }, if s.text_emphasis_right { "" } else { " left" }),
        "hyphenate-character" => s.hyphenate_character.as_deref().map_or_else(|| "auto".into(), |c| format!("\"{}\"", c.replace('\\', "\\\\").replace('"', "\\\""))),
        "text-decoration-skip-ink" => ["auto", "none", "all"].get(usize::from(s.text_decoration_skip_ink)).copied().unwrap_or("auto").into(),
        "line-break" => ["auto", "loose", "strict", "anywhere"].get(usize::from(s.line_break)).copied().unwrap_or("auto").into(),
        "text-wrap-style" => if s.text_wrap_balance { "balance" } else { "auto" }.into(),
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
            let (size, layout, style, paint) = (s.contain_size, s.contain_layout, s.contain_style, s.contain_paint);
            if size && layout && style && paint { "strict".into() }
            else if !size && !s.contain_inline_size && layout && style && paint { "content".into() }
            else {
                let parts: Vec<&str> = [(size, "size"), (s.contain_inline_size && !size, "inline-size"), (layout, "layout"), (style, "style"), (paint, "paint")]
                    .into_iter().filter(|p| p.0).map(|p| p.1).collect();
                if parts.is_empty() { "none".into() } else { parts.join(" ") }
            }
        }
        "counter-reset" | "counter-increment" => {
            let list = if prop == "counter-reset" { &s.counter_reset } else { &s.counter_increment };
            if list.is_empty() { "none".into() } else { list.iter().map(|(n, v)| format!("{n} {v}")).collect::<Vec<_>>().join(" ") }
        }
        _ => return None,
    })
}
