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
        _ => return None,
    })
}
