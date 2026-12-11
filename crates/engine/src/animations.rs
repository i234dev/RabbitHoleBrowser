//! CSS Transitions and CSS Animations.
//!
//! The style system computes the *base* style of every element. When a
//! restyle changes an animatable property of an element whose
//! `transition-*` covers it, a transition starts from the value shown
//! before the change; `animation-name` starting to match an `@keyframes`
//! rule starts an animation. While effects run, the element's entry in
//! `page.styles` is the base style with the animated values applied (an
//! *overlay*), refreshed by [`Engine::tick`]; the base style is kept here
//! so a later restyle can tell real changes from the overlay.
//! `transitionrun/start/end/cancel` and `animationstart/iteration/end/
//! cancel` events are queued and dispatched from the tick.

mod grid_tracks;

use rabbithole_style::props::motion::{OffsetPosition as MotionPosition, OffsetRotate as MotionRotation};

use grid_tracks::Operation as GridOperation;
use rabbithole_style::{AnimationComposition as Composite, TrackListItem};
use std::collections::HashMap;
use std::rc::Rc;

use rabbithole_dom::NodeId;
use rabbithole_gfx::Color;
use rabbithole_script::{EventDetail, EventInit};
use rabbithole_style::{BorderImageWidth, AlignFlags, ContentDistribution, ItemAlign, BasicShape, ClipPath, ComputedStyle, ControlPoint, FilterOp, Length, ShapeCommand, ShapeRadius, TransformOp, Visibility};

use crate::scripting::ScriptOutcome;
use crate::{Engine, Page};

/// Animatable properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Prop {
    Opacity,
    Color,
    BackgroundColor,
    BorderTopColor,
    BorderRightColor,
    BorderBottomColor,
    BorderLeftColor,
    Width,
    Height,
    MinWidth,
    MaxWidth,
    MinHeight,
    MaxHeight,
    Top,
    Right,
    Bottom,
    Left,
    MarginTop,
    MarginRight,
    MarginBottom,
    MarginLeft,
    PaddingTop,
    PaddingRight,
    PaddingBottom,
    PaddingLeft,
    Transform,
    Translate,
    Rotate,
    Scale,
    Visibility,
    LetterSpacing,
    FontSize,
    Filter,
    BackdropFilter,
    ClipPath,
    ShapeOutside,
    OffsetDistance,
    OffsetRotate,
    OffsetPosition,
    OffsetAnchor,
    OffsetPath,
    ShapeMargin,
    AlignContent,
    JustifyContent,
    AlignSelf,
    JustifySelf,
    AlignItems,
    JustifyItems,
    AnchorName,
    PositionAnchor,
    PositionArea,
    AnchorScope,
    GridTemplateColumns,
    GridTemplateRows,
    GridTemplateAreas,
    GridAutoColumns,
    GridAutoRows,
    GridAutoFlow,
    GridRowStart,
    GridRowEnd,
    GridColumnStart,
    GridColumnEnd,
    FitTolerance,
    ColumnCount,
    ColumnWidth,
    ColumnRuleWidth,
    ColumnRuleColor,
    ColumnRuleStyle,
    ColumnFill,
    BorderSpacing,
    BorderCollapse,
    EmptyCells,
    CaptionSide,
    TableLayout,
    ColumnSpan,
    ColumnHeight,
    ColumnWrap,
    ColumnGap,
    Orphans,
    Widows,
    BreakBefore,
    BreakAfter,
    BreakInside,
    ZIndex,
    Order,
    LineHeight,
    VerticalAlign,
    Perspective,
    BorderTopWidth,
    BorderRightWidth,
    BorderBottomWidth,
    BorderLeftWidth,
    OutlineWidth,
    OutlineOffset,
    WordSpacing,
    TextIndent,
    FlexGrow,
    FlexShrink,
    BorderTopLeftRadius,
    BorderTopRightRadius,
    BorderBottomRightRadius,
    BorderBottomLeftRadius,
    BoxShadow,
    TextShadow,
    MaskBorderSource,
    MaskBorderSlice,
    MaskBorderWidth,
    MaskBorderOutset,
    Cx,
    Cy,
    R,
    Rx,
    Ry,
    X,
    Y,
    /// An SVG painting property (index into [`SVG_PROPS`]).
    Svg(u8),
    MaskPosition,
    MaskImage,
    OutlineColor,
    TabSize,
    ObjectPosition,
    TransformOrigin,
    PerspectiveOrigin,
    FontWeight,
    FontStretch,
    FontSizeAdjust,
    FontVariationSettings,
    RowGap,
    ContainIntrinsicWidth,
    ContainIntrinsicHeight,
    FlexBasis,
    BackgroundPosition,
    AccentColor,
    CaretColor,
    RowRuleWidth,
    RowRuleColor,
    BackgroundSize,
    ShapeImageThreshold,
    FontStyle,
    HyphenateLimitChars,
    HyphenateLimitLines,
    /// A `*-rule-inset-*` longhand: row (else column), and 0 cap-start,
    /// 1 cap-end, 2 junction-start, 3 junction-end.
    RuleInset(bool, u8),
    /// A property that only animates discretely (one of [`DISCRETE`]):
    /// its value is copied from the computed style of a keyframe.
    Discrete(&'static str),
}

/// SVG painting properties the style system keeps as declared tokens:
/// (name, kind, initial value).
const SVG_PROPS: &[(&str, SvgKind, &str)] = &[
    ("stroke-width", SvgKind::Length, "1px"),
    ("stroke-dashoffset", SvgKind::Length, "0px"),
    ("stroke-dasharray", SvgKind::List, "none"),
    ("stroke-miterlimit", SvgKind::Number, "4"),
    ("fill-opacity", SvgKind::Opacity, "1"),
    ("stroke-opacity", SvgKind::Opacity, "1"),
    ("stop-opacity", SvgKind::Opacity, "1"),
    ("flood-opacity", SvgKind::Opacity, "1"),
    ("fill", SvgKind::Paint, "black"),
    ("stroke", SvgKind::Paint, "none"),
    ("stop-color", SvgKind::Paint, "black"),
    ("flood-color", SvgKind::Paint, "black"),
    ("lighting-color", SvgKind::Paint, "white"),
    ("fill-rule", SvgKind::Keyword, "nonzero"),
    ("clip-rule", SvgKind::Keyword, "nonzero"),
    ("stroke-linecap", SvgKind::Keyword, "butt"),
    ("stroke-linejoin", SvgKind::Keyword, "miter"),
    ("text-anchor", SvgKind::Keyword, "start"),
    ("paint-order", SvgKind::Keyword, "normal"),
    ("vector-effect", SvgKind::Keyword, "none"),
    ("color-interpolation-filters", SvgKind::Keyword, "linearRGB"),
    ("color-interpolation", SvgKind::Keyword, "sRGB"),
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum SvgKind {
    Length,
    List,
    Number,
    Opacity,
    Paint,
    Keyword,
}

/// A typed SVG painting property value.
#[derive(Debug, Clone, PartialEq)]
enum SvgVal {
    Len(Length),
    List(Vec<Length>),
    Num(f32),
    Color(Color),
    /// A color outside the legacy sRGB syntax (interpolates in Oklab).
    Wide(rabbithole_style::color_model::Abs),
    /// Values that only animate discretely.
    Tokens(Vec<rabbithole_css::Token>),
}

fn svg_tokens(text: &str) -> Vec<rabbithole_css::Token> {
    rabbithole_css::Tokenizer::tokenize(text)
}

/// The value of SVG property `i` in `s` (declared, else initial).
fn svg_get(s: &ComputedStyle, i: usize) -> SvgVal {
    use rabbithole_style::values;
    let (name, kind, initial) = SVG_PROPS[i];
    let declared = s.svg_props.iter().find(|(n, _)| n == name).map(|(_, t)| t.clone());
    let tokens = match declared {
        Some(t) if !matches!(values::components(&t).as_slice(), [c] if values::ident(c).is_some_and(|k| matches!(k.as_str(), "initial" | "inherit" | "unset" | "revert" | "revert-layer"))) => t,
        _ => svg_tokens(initial),
    };
    let comps = values::components(&tokens);
    let font = s.computed_font_size();
    let len = |c: &[rabbithole_css::Token]| -> Option<Length> {
        if let [rabbithole_css::Token::Number(n)] = c {
            return Some(Length::Px(*n));
        }
        match values::parse_length(c)? {
            values::LengthValue::Px(v) => Some(Length::Px(v)),
            values::LengthValue::Em(v) => Some(Length::Px(v * font)),
            values::LengthValue::Percent(p) => Some(Length::Percent(p)),
            _ => None,
        }
    };
    let typed = match (kind, comps.as_slice()) {
        (SvgKind::Length, [c]) => len(c).map(SvgVal::Len),
        (SvgKind::List, [c]) if values::is_ident(c, "none") => Some(SvgVal::List(Vec::new())),
        (SvgKind::List, list) => list.iter().filter(|c| !matches!(c, [rabbithole_css::Token::Comma])).map(|c| len(c)).collect::<Option<Vec<_>>>().map(SvgVal::List),
        (SvgKind::Number, [[rabbithole_css::Token::Number(n)]]) => Some(SvgVal::Num(*n)),
        (SvgKind::Opacity, [[rabbithole_css::Token::Number(n)]]) => Some(SvgVal::Num(n.clamp(0.0, 1.0))),
        (SvgKind::Opacity, [[rabbithole_css::Token::Percentage(p)]]) => Some(SvgVal::Num((p / 100.0).clamp(0.0, 1.0))),
        (SvgKind::Paint, [c]) => rabbithole_style::color_model::Spec::parse(c)
            .and_then(|spec| spec.resolve(Some(&rabbithole_style::color_model::Abs::from_gfx(s.color))))
            .map(|abs| if abs.legacy { SvgVal::Color(abs.to_gfx()) } else { SvgVal::Wide(abs) }),
        _ => None,
    };
    typed.unwrap_or(SvgVal::Tokens(tokens))
}

/// Set SVG property `i` of `s` to `v`.
fn svg_set(s: &mut ComputedStyle, i: usize, v: &SvgVal) {
    let (name, kind, _) = SVG_PROPS[i];
    let num = |v: f32| { let r = (v as f64 * 1e6).round() / 1e6; format!("{r}") };
    let len = |l: &Length, clamp: bool| match *l {
        Length::Px(v) => format!("{}px", num(if clamp { v.max(0.0) } else { v })),
        Length::Percent(p) => format!("{}%", num(if clamp { p.max(0.0) } else { p })),
        Length::Calc(v, p) => format!("calc({}% + {}px)", num(p), num(v)),
        other => format!("{}px", num(other.resolve_or_zero(0.0))),
    };
    let text = match v {
        SvgVal::Len(l) => len(l, name == "stroke-width"),
        SvgVal::List(l) if l.is_empty() => "none".to_string(),
        SvgVal::List(l) => l.iter().map(|l| len(l, true)).collect::<Vec<_>>().join(", "),
        SvgVal::Num(n) => num(if kind == SvgKind::Opacity { n.clamp(0.0, 1.0) } else if name == "stroke-miterlimit" { n.max(1.0) } else { *n }),
        SvgVal::Color(c) => format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, num(f32::from(c.a) / 255.0)),
        SvgVal::Wide(a) => a.to_css(),
        SvgVal::Tokens(t) => {
            let t = t.clone();
            match s.svg_props.iter_mut().find(|(n, _)| n == name) {
                Some(slot) => slot.1 = t,
                None => s.svg_props.push((name.to_string(), t)),
            }
            return;
        }
    };
    let t = svg_tokens(&text);
    match s.svg_props.iter_mut().find(|(n, _)| n == name) {
        Some(slot) => slot.1 = t,
        None => s.svg_props.push((name.to_string(), t)),
    }
}

/// Dash arrays interpolate after repeating both to the least common
/// multiple of their lengths (SVG 2 §13.5.7).
fn lerp_dashes(a: &[Length], b: &[Length], t: f32) -> Option<Vec<Length>> {
    if a.is_empty() || b.is_empty() {
        return None;
    }
    let gcd = |mut x: usize, mut y: usize| { while y != 0 { (x, y) = (y, x % y); } x };
    let n = a.len() / gcd(a.len(), b.len()) * b.len();
    if n > 1000 {
        return None;
    }
    (0..n).map(|i| lerp_lp(&a[i % a.len()], &b[i % b.len()], t)).collect()
}

/// Position lists interpolate pairwise after repeating both to the least
/// common multiple of their lengths.
fn lerp_positions(a: &[(Length, Length)], b: &[(Length, Length)], t: f32) -> Option<Vec<(Length, Length)>> {
    if a.is_empty() || b.is_empty() {
        return None;
    }
    let gcd = |mut x: usize, mut y: usize| { while y != 0 { (x, y) = (y, x % y); } x };
    let n = a.len() / gcd(a.len(), b.len()) * b.len();
    if n > 1000 {
        return None;
    }
    // (The ends keep their own form: `0%` stays a percentage.)
    (0..n).map(|i| match t {
        0.0 => Some(a[i % a.len()]),
        1.0 => Some(b[i % b.len()]),
        _ => lerp_pair(&a[i % a.len()], &b[i % b.len()], t),
    }).collect()
}

fn lerp_svg(a: &SvgVal, b: &SvgVal, t: f32) -> Option<SvgVal> {
    Some(match (a, b) {
        (SvgVal::Len(x), SvgVal::Len(y)) => SvgVal::Len(lerp_lp(x, y, t)?),
        (SvgVal::List(x), SvgVal::List(y)) => SvgVal::List(lerp_dashes(x, y, t)?),
        (SvgVal::Num(x), SvgVal::Num(y)) => SvgVal::Num(lerp(*x, *y, t)),
        (SvgVal::Color(_) | SvgVal::Wide(_), SvgVal::Color(_) | SvgVal::Wide(_)) => {
            let val = |v: &SvgVal| match v { SvgVal::Color(c) => Val::C(*c), SvgVal::Wide(a) => Val::Cw(*a), _ => Val::C(Color::TRANSPARENT) };
            match interpolate_colors(&val(a), &val(b), t) {
                Val::C(c) => SvgVal::Color(c),
                Val::Cw(a) => SvgVal::Wide(a),
                _ => return None,
            }
        }
        _ => return None,
    })
}

/// Discretely animated properties without a dedicated [`Prop`]. They take
/// part in transitions only with `transition-behavior: allow-discrete`.
/// [`discrete_name`] looks a name up with one `match`.
macro_rules! discrete_props {
    ($($n:literal),* $(,)?) => {
        const DISCRETE: &[&str] = &[$($n),*];
        /// The [`DISCRETE`] entry equal to `name` (lowercase).
        fn discrete_name(name: &str) -> Option<&'static str> {
            match name {
                $($n => Some($n),)*
                _ => None,
            }
        }
    };
}
discrete_props![
    "clear", "object-fit", "resize", "user-select", "flex-wrap", "list-style-position", "text-overflow",
    "word-break", "overflow-wrap", "text-decoration-style", "overscroll-behavior-x", "overscroll-behavior-y",
    "isolation", "mix-blend-mode", "image-rendering", "outline-style", "hyphens", "text-justify", "text-align-last",
    "float", "position", "flex-direction", "box-sizing", "text-align", "white-space", "text-transform",
    "list-style-type", "overflow-x", "overflow-y", "pointer-events", "table-layout", "border-collapse",
    "caption-side", "empty-cells", "font-variant-caps", "font-variant-ligatures", "font-variant-position",
    "font-variant-numeric", "font-variant-east-asian", "font-variant-alternates", "font-kerning", "font-feature-settings",
    "font-language-override", "counter-reset", "counter-increment", "image-orientation", "quotes",
    "font-synthesis-weight", "font-synthesis-style", "font-synthesis-small-caps", "font-synthesis-position",
    "text-underline-position", "text-emphasis-position", "hyphenate-character", "text-decoration-skip-ink", "line-break",
    "text-wrap-style", "row-rule-style", "column-rule-break", "row-rule-break", "column-rule-visibility-items",
    "row-rule-visibility-items", "rule-overlap", "font-palette",
    "border-top-style", "border-right-style", "border-bottom-style", "border-left-style", "backface-visibility",
    "background-image", "background-clip", "background-origin", "cursor", "font-family", "text-decoration-line",
    "mask-composite", "mask-mode", "mask-repeat", "position-try-fallbacks", "position-try-order", "transform-box",
    "transform-style",
    // (rabbithole_style::props::keyword_props.)
    "alignment-baseline", "block-step-align", "block-step-insert", "block-step-round", "block-step-size",
    "buffered-rendering", "dominant-baseline", "field-sizing", "font-variant-emoji", "hanging-punctuation", "ime-mode",
    "initial-letter", "math-shift", "math-style", "mask-type", "print-color-adjust", "ruby-align", "scroll-snap-align",
    "scroll-snap-stop", "scroll-snap-type", "scrollbar-gutter", "scrollbar-width", "shape-rendering", "text-box-edge",
    "text-box-trim", "text-decoration-skip", "text-group-align", "text-rendering", "text-spacing-trim", "touch-action",
    "view-transition-class", "view-transition-name",
];

/// The properties a declaration of `name` animates.
fn props_declared(name: &str, out: &mut Vec<Prop>) {
    let before = out.len();
    for &p in ALL {
        if !out.contains(&p) && p.covered_by(name) {
            out.push(p);
        }
    }
    const VARIANT: &[&str] = &["font-variant-caps", "font-variant-ligatures", "font-variant-position", "font-variant-numeric", "font-variant-east-asian", "font-variant-alternates"];
    let lower = name.trim().to_ascii_lowercase();
    let discrete: &[&str] = match lower.as_str() {
        "word-wrap" => &["overflow-wrap"],
        "overflow" => &["overflow-x", "overflow-y"],
        "overscroll-behavior" => &["overscroll-behavior-x", "overscroll-behavior-y"],
        "font-variant" => VARIANT,
        "font" => &["font-variant-caps", "font-variant-ligatures", "font-variant-position", "font-variant-numeric", "font-variant-east-asian", "font-variant-alternates", "font-kerning", "font-language-override"],
        "flex-flow" => &["flex-direction", "flex-wrap"],
        "text-decoration" => &["text-decoration-line", "text-decoration-style"],
        "font-synthesis" => &["font-synthesis-weight", "font-synthesis-style", "font-synthesis-small-caps", "font-synthesis-position"],
        "border-style" | "border" => &["border-top-style", "border-right-style", "border-bottom-style", "border-left-style"],
        "border-top" => &["border-top-style"],
        "border-right" => &["border-right-style"],
        "border-bottom" => &["border-bottom-style"],
        "border-left" => &["border-left-style"],
        "outline" => &["outline-style"],
        "position-try" => &["position-try-order", "position-try-fallbacks"],
        "list-style" => &["list-style-type", "list-style-position"],
        "background" => &["background-image", "background-clip", "background-origin"],
        "mask" => &["mask-mode", "mask-repeat", "mask-composite"],
        "color-adjust" => &["print-color-adjust"],
        _ => &[],
    };
    let single = if discrete.is_empty() && out.len() == before { discrete_name(lower.as_str()) } else { None };
    if let Some(n) = single {
        if !out.contains(&Prop::Discrete(n)) {
            out.push(Prop::Discrete(n));
        }
    }
    for &n in discrete {
        if !out.contains(&Prop::Discrete(n)) {
            out.push(Prop::Discrete(n));
        }
    }
}

/// A discretely animated value: its serialization (which decides
/// equality) and the style it comes from.
#[derive(Debug, Clone)]
struct DiscreteValue {
    css: String,
    style: Rc<ComputedStyle>,
}

impl PartialEq for DiscreteValue {
    fn eq(&self, other: &Self) -> bool {
        self.css == other.css
    }
}

const ALL: &[Prop] = &[
    Prop::Opacity,
    Prop::Color,
    Prop::BackgroundColor,
    Prop::BorderTopColor,
    Prop::BorderRightColor,
    Prop::BorderBottomColor,
    Prop::BorderLeftColor,
    Prop::Width,
    Prop::Height,
    Prop::MinWidth,
    Prop::MaxWidth,
    Prop::MinHeight,
    Prop::MaxHeight,
    Prop::Top,
    Prop::Right,
    Prop::Bottom,
    Prop::Left,
    Prop::MarginTop,
    Prop::MarginRight,
    Prop::MarginBottom,
    Prop::MarginLeft,
    Prop::PaddingTop,
    Prop::PaddingRight,
    Prop::PaddingBottom,
    Prop::PaddingLeft,
    Prop::Transform,
    Prop::Translate,
    Prop::Rotate,
    Prop::Scale,
    Prop::Visibility,
    Prop::LetterSpacing,
    Prop::FontSize,
    Prop::Filter,
    Prop::BackdropFilter,
    Prop::ClipPath,
    Prop::ShapeOutside,
    Prop::OffsetDistance,
    Prop::OffsetRotate,
    Prop::OffsetPosition,
    Prop::OffsetAnchor,
    Prop::OffsetPath,
    Prop::ShapeMargin,
    Prop::AlignContent,
    Prop::JustifyContent,
    Prop::AlignSelf,
    Prop::JustifySelf,
    Prop::AlignItems,
    Prop::JustifyItems,
    Prop::AnchorName,
    Prop::PositionAnchor,
    Prop::PositionArea,
    Prop::AnchorScope,
    Prop::GridTemplateColumns,
    Prop::GridTemplateRows,
    Prop::GridTemplateAreas,
    Prop::GridAutoColumns,
    Prop::GridAutoRows,
    Prop::GridAutoFlow,
    Prop::GridRowStart,
    Prop::GridRowEnd,
    Prop::GridColumnStart,
    Prop::GridColumnEnd,
    Prop::FitTolerance,
    Prop::ColumnCount,
    Prop::ColumnWidth,
    Prop::ColumnRuleWidth,
    Prop::ColumnRuleColor,
    Prop::RowRuleWidth,
    Prop::RowRuleColor,
    Prop::BackgroundSize,
    Prop::ShapeImageThreshold,
    Prop::FontStyle,
    Prop::HyphenateLimitChars,
    Prop::HyphenateLimitLines,
    Prop::RuleInset(false, 0),
    Prop::RuleInset(false, 1),
    Prop::RuleInset(false, 2),
    Prop::RuleInset(false, 3),
    Prop::RuleInset(true, 0),
    Prop::RuleInset(true, 1),
    Prop::RuleInset(true, 2),
    Prop::RuleInset(true, 3),
    Prop::ColumnRuleStyle,
    Prop::ColumnFill,
    Prop::BorderSpacing,
    Prop::BorderCollapse,
    Prop::EmptyCells,
    Prop::CaptionSide,
    Prop::TableLayout,
    Prop::ColumnSpan,
    Prop::ColumnHeight,
    Prop::ColumnWrap,
    Prop::ColumnGap,
    Prop::Orphans,
    Prop::Widows,
    Prop::BreakBefore,
    Prop::BreakAfter,
    Prop::BreakInside,
    Prop::ZIndex,
    Prop::Order,
    Prop::LineHeight,
    Prop::VerticalAlign,
    Prop::Perspective,
    Prop::BorderTopWidth,
    Prop::BorderRightWidth,
    Prop::BorderBottomWidth,
    Prop::BorderLeftWidth,
    Prop::OutlineWidth,
    Prop::OutlineOffset,
    Prop::WordSpacing,
    Prop::TextIndent,
    Prop::FlexGrow,
    Prop::FlexShrink,
    Prop::BorderTopLeftRadius,
    Prop::BorderTopRightRadius,
    Prop::BorderBottomRightRadius,
    Prop::BorderBottomLeftRadius,
    Prop::BoxShadow,
    Prop::TextShadow,
    Prop::MaskBorderSource,
    Prop::MaskBorderSlice,
    Prop::MaskBorderWidth,
    Prop::MaskBorderOutset,
    Prop::Cx,
    Prop::Cy,
    Prop::R,
    Prop::Rx,
    Prop::Ry,
    Prop::X,
    Prop::Y,
    Prop::Svg(0), Prop::Svg(1), Prop::Svg(2), Prop::Svg(3), Prop::Svg(4), Prop::Svg(5), Prop::Svg(6),
    Prop::Svg(7), Prop::Svg(8), Prop::Svg(9), Prop::Svg(10), Prop::Svg(11), Prop::Svg(12), Prop::Svg(13),
    Prop::Svg(14), Prop::Svg(15), Prop::Svg(16), Prop::Svg(17), Prop::Svg(18), Prop::Svg(19), Prop::Svg(20),
    Prop::Svg(21),
    Prop::MaskPosition,
    Prop::MaskImage,
    Prop::OutlineColor,
    Prop::TabSize,
    Prop::ObjectPosition,
    Prop::TransformOrigin,
    Prop::PerspectiveOrigin,
    Prop::FontWeight,
    Prop::FontStretch,
    Prop::FontSizeAdjust,
    Prop::FontVariationSettings,
    Prop::RowGap,
    Prop::ContainIntrinsicWidth,
    Prop::ContainIntrinsicHeight,
    Prop::FlexBasis,
    Prop::BackgroundPosition,
    Prop::AccentColor,
    Prop::CaretColor,
];

impl Prop {
    fn name(self) -> &'static str {
        match self {
            Prop::Opacity => "opacity",
            Prop::Color => "color",
            Prop::BackgroundColor => "background-color",
            Prop::BorderTopColor => "border-top-color",
            Prop::BorderRightColor => "border-right-color",
            Prop::BorderBottomColor => "border-bottom-color",
            Prop::BorderLeftColor => "border-left-color",
            Prop::Width => "width",
            Prop::Height => "height",
            Prop::MinWidth => "min-width",
            Prop::MaxWidth => "max-width",
            Prop::MinHeight => "min-height",
            Prop::MaxHeight => "max-height",
            Prop::Top => "top",
            Prop::Right => "right",
            Prop::Bottom => "bottom",
            Prop::Left => "left",
            Prop::MarginTop => "margin-top",
            Prop::MarginRight => "margin-right",
            Prop::MarginBottom => "margin-bottom",
            Prop::MarginLeft => "margin-left",
            Prop::PaddingTop => "padding-top",
            Prop::PaddingRight => "padding-right",
            Prop::PaddingBottom => "padding-bottom",
            Prop::PaddingLeft => "padding-left",
            Prop::Transform => "transform",
            Prop::Translate => "translate",
            Prop::Rotate => "rotate",
            Prop::Scale => "scale",
            Prop::Visibility => "visibility",
            Prop::LetterSpacing => "letter-spacing",
            Prop::FontSize => "font-size",
            Prop::Filter => "filter",
            Prop::BackdropFilter => "backdrop-filter",
            Prop::ClipPath => "clip-path",
            Prop::ShapeOutside => "shape-outside",
            Prop::OffsetDistance => "offset-distance",
            Prop::OffsetRotate => "offset-rotate",
            Prop::OffsetPosition => "offset-position",
            Prop::OffsetAnchor => "offset-anchor",
            Prop::OffsetPath => "offset-path",
            Prop::ShapeMargin => "shape-margin",
            Prop::AlignContent => "align-content",
            Prop::JustifyContent => "justify-content",
            Prop::AlignSelf => "align-self",
            Prop::JustifySelf => "justify-self",
            Prop::AlignItems => "align-items",
            Prop::JustifyItems => "justify-items",
            Prop::AnchorName => "anchor-name",
            Prop::PositionAnchor => "position-anchor",
            Prop::PositionArea => "position-area",
            Prop::AnchorScope => "anchor-scope",
            Prop::GridTemplateRows => "grid-template-rows",
            Prop::GridTemplateColumns => "grid-template-columns",
            Prop::GridTemplateAreas => "grid-template-areas",
            Prop::GridAutoColumns => "grid-auto-columns",
            Prop::GridAutoRows => "grid-auto-rows",
            Prop::GridAutoFlow => "grid-auto-flow",
            Prop::GridRowStart => "grid-row-start",
            Prop::GridRowEnd => "grid-row-end",
            Prop::GridColumnStart => "grid-column-start",
            Prop::GridColumnEnd => "grid-column-end",
            Prop::FitTolerance => "fit-tolerance",
            Prop::ColumnCount => "column-count",
            Prop::ColumnWidth => "column-width",
            Prop::ColumnRuleWidth => "column-rule-width",
            Prop::ColumnRuleColor => "column-rule-color",
            Prop::ColumnRuleStyle => "column-rule-style",
            Prop::ColumnFill => "column-fill",
            Prop::BorderSpacing => "border-spacing",
            Prop::BorderCollapse => "border-collapse",
            Prop::EmptyCells => "empty-cells",
            Prop::CaptionSide => "caption-side",
            Prop::TableLayout => "table-layout",
            Prop::ColumnSpan => "column-span",
            Prop::ColumnHeight => "column-height",
            Prop::ColumnWrap => "column-wrap",
            Prop::ColumnGap => "column-gap",
            Prop::Orphans => "orphans",
            Prop::Widows => "widows",
            Prop::BreakBefore => "break-before",
            Prop::BreakAfter => "break-after",
            Prop::BreakInside => "break-inside",
            Prop::ZIndex => "z-index",
            Prop::Order => "order",
            Prop::LineHeight => "line-height",
            Prop::VerticalAlign => "vertical-align",
            Prop::Perspective => "perspective",
            Prop::BorderTopWidth => "border-top-width",
            Prop::BorderRightWidth => "border-right-width",
            Prop::BorderBottomWidth => "border-bottom-width",
            Prop::BorderLeftWidth => "border-left-width",
            Prop::OutlineWidth => "outline-width",
            Prop::OutlineOffset => "outline-offset",
            Prop::WordSpacing => "word-spacing",
            Prop::TextIndent => "text-indent",
            Prop::FlexGrow => "flex-grow",
            Prop::FlexShrink => "flex-shrink",
            Prop::BorderTopLeftRadius => "border-top-left-radius",
            Prop::BorderTopRightRadius => "border-top-right-radius",
            Prop::BorderBottomRightRadius => "border-bottom-right-radius",
            Prop::BorderBottomLeftRadius => "border-bottom-left-radius",
            Prop::BoxShadow => "box-shadow",
            Prop::TextShadow => "text-shadow",
            Prop::MaskBorderSource => "mask-border-source",
            Prop::MaskBorderSlice => "mask-border-slice",
            Prop::MaskBorderWidth => "mask-border-width",
            Prop::MaskBorderOutset => "mask-border-outset",
            Prop::Cx => "cx",
            Prop::Cy => "cy",
            Prop::R => "r",
            Prop::Rx => "rx",
            Prop::Ry => "ry",
            Prop::X => "x",
            Prop::Y => "y",
            Prop::Svg(i) => SVG_PROPS[i as usize].0,
            Prop::MaskPosition => "mask-position",
            Prop::MaskImage => "mask-image",
            Prop::OutlineColor => "outline-color",
            Prop::TabSize => "tab-size",
            Prop::ObjectPosition => "object-position",
            Prop::TransformOrigin => "transform-origin",
            Prop::PerspectiveOrigin => "perspective-origin",
            Prop::FontWeight => "font-weight",
            Prop::FontStretch => "font-stretch",
            Prop::FontSizeAdjust => "font-size-adjust",
            Prop::FontVariationSettings => "font-variation-settings",
            Prop::RowGap => "row-gap",
            Prop::ContainIntrinsicWidth => "contain-intrinsic-width",
            Prop::ContainIntrinsicHeight => "contain-intrinsic-height",
            Prop::FlexBasis => "flex-basis",
            Prop::BackgroundPosition => "background-position",
            Prop::AccentColor => "accent-color",
            Prop::CaretColor => "caret-color",
            Prop::RowRuleWidth => "row-rule-width",
            Prop::BackgroundSize => "background-size",
            Prop::ShapeImageThreshold => "shape-image-threshold",
            Prop::FontStyle => "font-style",
            Prop::HyphenateLimitChars => "hyphenate-limit-chars",
            Prop::HyphenateLimitLines => "hyphenate-limit-lines",
            Prop::RowRuleColor => "row-rule-color",
            Prop::RuleInset(row, i) => {
                const NAMES: [&str; 8] = ["column-rule-inset-cap-start", "column-rule-inset-cap-end", "column-rule-inset-junction-start", "column-rule-inset-junction-end",
                    "row-rule-inset-cap-start", "row-rule-inset-cap-end", "row-rule-inset-junction-start", "row-rule-inset-junction-end"];
                NAMES[row as usize * 4 + (i as usize & 3)]
            }
            Prop::Discrete(name) => name,
        }
    }

    /// Does the `transition-property` value `name` cover this property?
    fn covered_by(self, name: &str) -> bool {
        let name = name.trim();
        if name.eq_ignore_ascii_case("all") || name.eq_ignore_ascii_case(self.name()) {
            return true;
        }
        self.covered_by_lower(&name.to_ascii_lowercase())
    }

    /// [`Prop::covered_by`] for a trimmed, lowercase name.
    fn covered_by_lower(self, n: &str) -> bool {
        if n == "all" || n == self.name() {
            return true;
        }
        let n = n.strip_prefix("-webkit-").unwrap_or(n);
        if n == self.name() {
            return true;
        }
        use Prop::*;
        match n {
            "offset" => matches!(self, OffsetPath | OffsetDistance | OffsetPosition | OffsetRotate | OffsetAnchor),
            "grid-template" => matches!(self, GridTemplateRows | GridTemplateColumns | GridTemplateAreas),
            "grid" => matches!(self, GridTemplateRows | GridTemplateColumns | GridTemplateAreas | GridAutoColumns | GridAutoRows | GridAutoFlow),
            "grid-area" => matches!(self, GridRowStart | GridRowEnd | GridColumnStart | GridColumnEnd),
            "grid-row" => matches!(self, GridRowStart | GridRowEnd),
            "grid-column" => matches!(self, GridColumnStart | GridColumnEnd),
            "place-content" => matches!(self, AlignContent | JustifyContent),
            "place-items" => matches!(self, AlignItems | JustifyItems),
            "place-self" => matches!(self, AlignSelf | JustifySelf),
            "margin" => matches!(self, MarginTop | MarginRight | MarginBottom | MarginLeft),
            "padding" => matches!(self, PaddingTop | PaddingRight | PaddingBottom | PaddingLeft),
            "border-color" => matches!(self, BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor),
            "border" => matches!(self, BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor | BorderTopWidth | BorderRightWidth | BorderBottomWidth | BorderLeftWidth),
            "border-width" => matches!(self, BorderTopWidth | BorderRightWidth | BorderBottomWidth | BorderLeftWidth),
            "border-top" => matches!(self, BorderTopColor | BorderTopWidth),
            "border-right" => matches!(self, BorderRightColor | BorderRightWidth),
            "border-bottom" => matches!(self, BorderBottomColor | BorderBottomWidth),
            "border-left" => matches!(self, BorderLeftColor | BorderLeftWidth),
            "border-radius" => matches!(self, BorderTopLeftRadius | BorderTopRightRadius | BorderBottomRightRadius | BorderBottomLeftRadius),
            "outline" => matches!(self, OutlineWidth | OutlineColor),
            "-moz-tab-size" => self == TabSize,
            "flex" => matches!(self, FlexGrow | FlexShrink | FlexBasis),
            "-webkit-flex-basis" => self == FlexBasis,
            "mask" => matches!(self, MaskPosition | MaskImage),
            "mask-position-x" | "mask-position-y" => self == MaskPosition,
            "mask-border" => matches!(self, MaskBorderSource | MaskBorderSlice | MaskBorderWidth | MaskBorderOutset),
            "inset" => matches!(self, Top | Right | Bottom | Left),
            "background" => matches!(self, BackgroundColor | BackgroundPosition | BackgroundSize),
            "background-position-x" | "background-position-y" => self == BackgroundPosition,
            "font" => matches!(self, FontSize | LineHeight | FontWeight | FontStretch | FontSizeAdjust | FontVariationSettings | FontStyle),
            "font-width" => self == FontStretch,
            "columns" => matches!(self, ColumnCount | ColumnWidth | ColumnHeight | ColumnWrap),
            "gap" | "grid-gap" => matches!(self, ColumnGap | RowGap),
            "grid-column-gap" => self == ColumnGap,
            "grid-row-gap" => self == RowGap,
            "contain-intrinsic-size" => matches!(self, ContainIntrinsicWidth | ContainIntrinsicHeight),
            "contain-intrinsic-inline-size" => self == ContainIntrinsicWidth,
            "contain-intrinsic-block-size" => self == ContainIntrinsicHeight,
            "page-break-before" => self == BreakBefore,
            "page-break-after" => self == BreakAfter,
            "page-break-inside" => self == BreakInside,
            "column-rule" => matches!(self, ColumnRuleWidth | ColumnRuleColor | ColumnRuleStyle),
            n if matches!(self, ColumnRuleWidth | ColumnRuleColor | ColumnRuleStyle | RowRuleWidth | RowRuleColor | RuleInset(..)) && rabbithole_style::props::gaps::property(n).is_some() => {
                rabbithole_style::props::gaps::longhands(n).is_some_and(|l| l.contains(&self.name()))
            }
            // Flow-relative properties, as in horizontal-tb, ltr text.
            "inline-size" => self == Width,
            "block-size" => self == Height,
            "min-inline-size" => self == MinWidth,
            "min-block-size" => self == MinHeight,
            "max-inline-size" => self == MaxWidth,
            "max-block-size" => self == MaxHeight,
            "margin-block-start" => self == MarginTop,
            "margin-block-end" => self == MarginBottom,
            "margin-inline-start" => self == MarginLeft,
            "margin-inline-end" => self == MarginRight,
            "margin-block" => matches!(self, MarginTop | MarginBottom),
            "margin-inline" => matches!(self, MarginLeft | MarginRight),
            "padding-block-start" => self == PaddingTop,
            "padding-block-end" => self == PaddingBottom,
            "padding-inline-start" => self == PaddingLeft,
            "padding-inline-end" => self == PaddingRight,
            "padding-block" => matches!(self, PaddingTop | PaddingBottom),
            "padding-inline" => matches!(self, PaddingLeft | PaddingRight),
            "inset-block-start" => self == Top,
            "inset-block-end" => self == Bottom,
            "inset-inline-start" => self == Left,
            "inset-inline-end" => self == Right,
            "inset-block" => matches!(self, Top | Bottom),
            "inset-inline" => matches!(self, Left | Right),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Val {
    MotionPosition(MotionPosition),
    MotionRotation(MotionRotation),
    AnchorName(Option<Rc<[String]>>),
    PositionAnchor(Option<Rc<str>>),
    PositionArea(rabbithole_style::props::anchor::PositionArea),
    AnchorScope(rabbithole_style::props::anchor::AnchorScope),
    Tracks(Vec<TrackListItem>),
    /// Values that only animate discretely.
    AutoTracks(Vec<rabbithole_style::TrackSize>),
    AutoFlow(rabbithole_style::GridAutoFlow),
    Line(rabbithole_style::GridLine),
    Areas(Vec<Vec<String>>),
    /// `fit-tolerance`: `normal` (None) or a length-percentage.
    Tolerance(Option<Length>),
    /// `contain-intrinsic-width` / `-height`: a length or `none`, and `auto`.
    Cis(Option<f32>, bool),
    Distribution(ContentDistribution, AlignFlags),
    ItemAlignment(ItemAlign, AlignFlags),
    F(f32),
    C(Color),
    /// A color that is not a legacy sRGB color (CSS Color 4 §12.1).
    Cw(rabbithole_style::color_model::Abs),
    /// The sum of composited sRGB colors, premultiplied (r, g, b in byte
    /// units, alpha 0..1), not clamped yet: keyframes added to their
    /// underlying value interpolate before clamping (CSS Color 4 §12.4).
    Csum([f32; 4]),
    L(Length),
    /// `text-indent`: the length and its `each-line` / `hanging` flags
    /// (which only interpolate when equal).
    Indent(Length, u8),
    T(Vec<TransformOp>),
    /// `visibility`, and whether it is `collapse` (then `Hidden`).
    V(Visibility, bool),
    Fl(Vec<FilterOp>),
    Cp(Option<std::sync::Arc<ClipPath>>, bool),
    /// `column-count` (`None` = `auto`, discrete).
    Count(Option<u32>),
    /// `column-width` (`None` = `auto`, discrete).
    OptPx(Option<f32>),
    /// Values that only animate discretely (keyword indices).
    Keyword(u8),
    /// An `<integer>` that may be negative (`None` = `auto`, discrete).
    Int(Option<i32>),
    /// `line-height`: `normal` (None), a length (px) or a number (the
    /// multiplier); lengths and numbers do not interpolate together.
    LineHeight(Option<f32>, Option<f32>),
    VerticalAlign(rabbithole_style::VerticalAlign),
    /// A corner radius (horizontal, vertical).
    Radius((Length, Length)),
    /// `box-shadow` / `text-shadow`.
    Sh(Vec<rabbithole_style::Shadow>),
    /// An image (discrete).
    Img(rabbithole_style::BackgroundImage),
    /// A border image slice: (top, right, bottom, left) numbers (`Px`) or
    /// percentages, and `fill`.
    Slice([Length; 4], bool),
    /// Border image widths or outsets (top, right, bottom, left).
    Biw([BorderImageWidth; 4]),
    /// An SVG painting property.
    Svg(SvgVal),
    /// A list of layer positions (`mask-position`, `background-position`).
    Positions(Vec<(Length, Length)>),
    /// Layer images (`mask-image`, discrete).
    Imgs(Vec<rabbithole_style::BackgroundImage>),
    Discrete(DiscreteValue),
    /// `tab-size`: a number of spaces, or a length (px) when `true`.
    Tab(f32, bool),
    /// A position (`object-position`, `transform-origin` without its z,
    /// `perspective-origin`).
    Pair((Length, Length)),
    /// `transform-origin`: x, y and z (px).
    Origin((Length, Length), f32),
    /// `font-size-adjust` (`None` = `none`; a `None` value is `from-font`).
    Adjust(Option<(rabbithole_style::FontSizeAdjust, Option<f32>)>),
    /// `font-variation-settings`, sorted by tag (one value per tag).
    Axes(Vec<([u8; 4], f32)>),
    /// `flex-basis`: a length or keyword, or `content` (when `true`).
    Basis(Length, bool),
    /// A color or `auto` (`None`, discrete).
    OptColor(Option<Color>),
    /// `font-style`: kind (0 normal, 1 italic, 2 `oblique`, 3 an oblique
    /// angle) and angle in degrees.
    FontStyle(u8, f32),
    /// `hyphenate-limit-chars` (`HYPHENATE_AUTO` = `auto`).
    Chars([i32; 3]),
    /// Layer sizes (`background-size`).
    Sizes(Vec<rabbithole_style::BackgroundSize>),
    /// An `offset-path: ray()` in its reference box.
    Ray(rabbithole_style::props::motion::Ray, rabbithole_style::ShapeBox),
    /// A gap decoration width list (CSS Gaps 1).
    GapW(Vec<rabbithole_style::GapEntry<f32>>),
    /// A gap decoration color list.
    GapC(Vec<rabbithole_style::GapEntry<Color>>),
    /// A `*-rule-inset-*` value.
    Inset(rabbithole_style::GapInset),
}

/// A `font-style` value as it was (an endpoint keeps its form).
fn a_val(angle: &f32, kind: &u8) -> Val {
    Val::FontStyle(*kind, *angle)
}

/// [`get_as`] for the rarely animated properties (out of its common path).
#[cold]
#[inline(never)]
fn get_rare(s: &ComputedStyle, p: Prop) -> Val {
    use Prop::*;
    match p {
        ColumnRuleWidth => Val::GapW(rabbithole_style::props::gaps::column_lists(s).0),
        ColumnRuleColor => Val::GapC(gap_colors(s, &rabbithole_style::props::gaps::column_lists(s).2)),
        RowRuleWidth => match rabbithole_style::props::gaps::row_width(s) {
            None => Val::F(3.0),
            Some([rabbithole_style::GapEntry::One(w)]) => Val::F(*w),
            Some(list) => Val::GapW(list.to_vec()),
        },
        RowRuleColor => match rabbithole_style::props::gaps::row_color(s) {
            None => Val::C(s.color),
            Some([rabbithole_style::GapEntry::One(c)]) => Val::C(c.unwrap_or(s.color)),
            Some(list) => Val::GapC(gap_colors(s, list)),
        },
        RuleInset(row, i) => Val::Inset(rabbithole_style::props::gaps::inset_of(s, !row, i as usize)),
        ShapeImageThreshold => Val::F(s.rare.as_ref().map_or(0.0, |r| r.shape_image_threshold())),
        // (normal 0, italic 1, `oblique` 2, `oblique <angle>` 3.)
        FontStyle => match (s.is_italic(), s.rare.as_ref().and_then(|r| r.font_oblique())) {
            (false, _) => Val::FontStyle(0, 0.0),
            (true, None) => Val::FontStyle(1, 0.0),
            (true, Some(None)) => Val::FontStyle(2, 14.0),
            (true, Some(Some(a))) => Val::FontStyle(3, a),
        },
        HyphenateLimitChars => Val::Chars(s.rare.as_ref().map_or([rabbithole_style::HYPHENATE_AUTO; 3], |r| r.hyphenate_limit_chars())),
        HyphenateLimitLines => Val::Int(s.rare.as_ref().and_then(|r| r.hyphenate_limit_lines()).map(|n| n.min(i32::MAX as u32) as i32)),
        BackgroundSize => Val::Sizes(if s.background_layers.is_empty() {
            vec![rabbithole_style::BackgroundSize::Auto]
        } else {
            s.background_layers.iter().map(|l| l.size).collect()
        }),
        _ => unreachable!("not a rare property"),
    }
}

/// Layer sizes interpolate component by component (`auto` only with
/// `auto`, keywords discretely); results are not negative.
fn lerp_bg_size(a: &rabbithole_style::BackgroundSize, b: &rabbithole_style::BackgroundSize, t: f32) -> Option<rabbithole_style::BackgroundSize> {
    use rabbithole_style::BackgroundSize as S;
    let auto = |s: &S| match s { S::Auto => S::Explicit(Length::Auto, Length::Auto), other => *other };
    match (auto(a), auto(b)) {
        (S::Explicit(w, h), S::Explicit(x, y)) => {
            let one = |p: &Length, q: &Length| -> Option<Length> {
                if p.is_auto() && q.is_auto() { return Some(Length::Auto); }
                if p.is_auto() || q.is_auto() { return None; }
                Some(match lerp_lp(p, q, t)? {
                    Length::Px(v) => Length::Px(v.max(0.0)),
                    Length::Percent(v) => Length::Percent(v.max(0.0)),
                    l => l,
                })
            };
            Some(match (one(&w, &x)?, one(&h, &y)?) {
                (Length::Auto, Length::Auto) => S::Auto,
                (w, h) => S::Explicit(w, h),
            })
        }
        (p, q) if p == q => Some(p),
        _ => None,
    }
}

/// Rays interpolate their angles (and positions) when their size and
/// `contain` match and both or neither have a position.
fn lerp_ray(a: &rabbithole_style::props::motion::Ray, b: &rabbithole_style::props::motion::Ray, t: f32) -> Option<rabbithole_style::props::motion::Ray> {
    if a.size != b.size || a.contain != b.contain {
        return None;
    }
    let at = match (&a.at, &b.at) {
        (None, None) => None,
        (Some(p), Some(q)) => Some(lerp_pair(p, q, t)?),
        _ => return None,
    };
    Some(rabbithole_style::props::motion::Ray { angle: lerp(a.angle, b.angle, t), at, ..*a })
}

/// A color list with currentcolor resolved.
fn gap_colors(s: &ComputedStyle, list: &[rabbithole_style::GapEntry<Option<Color>>]) -> Vec<rabbithole_style::GapEntry<Color>> {
    rabbithole_style::props::gaps::map_list(list, |c| c.unwrap_or(s.color))
}

/// Expand the integer repeats of gap list entries.
fn expand_gap_entries<T: Clone>(list: &[rabbithole_style::GapEntry<T>]) -> Option<Vec<T>> {
    use rabbithole_style::GapEntry;
    let mut out = Vec::new();
    for e in list {
        match e {
            GapEntry::One(v) => out.push(v.clone()),
            GapEntry::Repeat(Some(n), v) => {
                if out.len() + *n as usize * v.len() > 1000 {
                    return None;
                }
                for _ in 0..*n {
                    out.extend(v.iter().cloned());
                }
            }
            GapEntry::Repeat(None, _) => return None,
        }
    }
    Some(out)
}

/// Combine two gap lists value by value (CSS Gaps 1 §4.3): integer
/// repeats expand; with an auto repeat in both, the values before it and
/// after it must pair up, and the auto repeats combine to their least
/// common length.
fn combine_gap_lists<T: Clone>(a: &[rabbithole_style::GapEntry<T>], b: &[rabbithole_style::GapEntry<T>], f: impl Fn(&T, &T) -> Option<T>) -> Option<Vec<rabbithole_style::GapEntry<T>>> {
    use rabbithole_style::GapEntry;
    let auto = |l: &[GapEntry<T>]| l.iter().position(|e| matches!(e, GapEntry::Repeat(None, _)));
    match (auto(a), auto(b)) {
        (None, None) => Some(zip_lists(&expand_gap_entries(a)?, &expand_gap_entries(b)?, f)?.into_iter().map(GapEntry::One).collect()),
        (Some(i), Some(j)) => {
            let (la, lb) = (expand_gap_entries(&a[..i])?, expand_gap_entries(&b[..j])?);
            let (ta, tb) = (expand_gap_entries(&a[i + 1..])?, expand_gap_entries(&b[j + 1..])?);
            if la.len() != lb.len() || ta.len() != tb.len() {
                return None;
            }
            let (GapEntry::Repeat(None, ra), GapEntry::Repeat(None, rb)) = (&a[i], &b[j]) else { return None };
            let mut out: Vec<GapEntry<T>> = la.iter().zip(&lb).map(|(x, y)| f(x, y).map(GapEntry::One)).collect::<Option<_>>()?;
            out.push(GapEntry::Repeat(None, zip_lists(ra, rb, &f)?));
            for (x, y) in ta.iter().zip(&tb) {
                out.push(GapEntry::One(f(x, y)?));
            }
            Some(out)
        }
        _ => None,
    }
}

/// A gap width list of a value.
fn gap_widths(v: &Val) -> Option<std::borrow::Cow<'_, [rabbithole_style::GapEntry<f32>]>> {
    match v {
        Val::GapW(l) => Some(std::borrow::Cow::Borrowed(l)),
        Val::F(w) => Some(std::borrow::Cow::Owned(vec![rabbithole_style::GapEntry::One(*w)])),
        _ => None,
    }
}

/// A gap color list of a value.
fn gap_color_list(v: &Val) -> Option<std::borrow::Cow<'_, [rabbithole_style::GapEntry<Color>]>> {
    match v {
        Val::GapC(l) => Some(std::borrow::Cow::Borrowed(l)),
        Val::C(c) => Some(std::borrow::Cow::Owned(vec![rabbithole_style::GapEntry::One(*c)])),
        Val::Cw(c) => Some(std::borrow::Cow::Owned(vec![rabbithole_style::GapEntry::One(c.to_gfx())])),
        _ => None,
    }
}

/// Gap widths snap down to whole pixels and are never negative.
fn snap_gap_width(v: f32) -> f32 {
    let v = v.max(0.0);
    if v > 0.0 && v < 1.0 { 1.0 } else { (v + 0.001).floor() }
}

/// Combine two lists repeated to their least common length (CSS Values 4
/// §3.2: repeatable lists).
fn zip_lists<T, R>(a: &[T], b: &[T], f: impl Fn(&T, &T) -> Option<R>) -> Option<Vec<R>> {
    if a.is_empty() || b.is_empty() {
        return None;
    }
    let gcd = |mut x: usize, mut y: usize| { while y != 0 { (x, y) = (y, x % y); } x };
    let n = a.len() / gcd(a.len(), b.len()) * b.len();
    if n > 256 {
        return None;
    }
    (0..n).map(|i| f(&a[i % a.len()], &b[i % b.len()])).collect()
}

/// Variation settings sorted by tag, the last value of a tag winning.
fn axes_of(list: &[([u8; 4], f32)]) -> Vec<([u8; 4], f32)> {
    let mut out: Vec<([u8; 4], f32)> = Vec::with_capacity(list.len());
    for &(t, v) in list {
        out.retain(|(u, _)| *u != t);
        out.push((t, v));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Combine variation settings of the same axes value by value.
fn zip_axes(a: &[([u8; 4], f32)], b: &[([u8; 4], f32)], f: impl Fn(f32, f32) -> f32) -> Option<Vec<([u8; 4], f32)>> {
    (a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.0 == y.0)).then(|| a.iter().zip(b).map(|(x, y)| (x.0, f(x.1, y.1))).collect())
}

fn get(s: &ComputedStyle, p: Prop) -> Val {
    get_as(s, p, s.interpolate_size_keywords)
}

/// The value of `p` in `s`, sizing keywords interpolating as with
/// `interpolate-size: allow-keywords` when `keywords` (the value of the
/// element's own style: keyframes and before-change styles do not
/// decide).
fn get_as(s: &ComputedStyle, p: Prop, keywords: bool) -> Val {
    use Prop::*;
    match p {
        Opacity => Val::F(s.opacity),
        Color => s.color_components.as_ref().filter(|c| !c.0.legacy).map_or(Val::C(s.color), |c| Val::Cw(c.0)),
        BackgroundColor => s.background_color_components.as_ref().filter(|c| !c.0.legacy).map_or(Val::C(s.background_color), |c| Val::Cw(c.0)),
        BorderTopColor => Val::C(s.border_color.top),
        BorderRightColor => Val::C(s.border_color.right),
        BorderBottomColor => Val::C(s.border_color.bottom),
        BorderLeftColor => Val::C(s.border_color.left),
        Width => Val::L(keyword_size(keywords, s.width, false)),
        Height => Val::L(keyword_size(keywords, s.height, false)),
        MinWidth => Val::L(keyword_size(keywords, s.min_width, false)),
        MaxWidth => Val::L(keyword_size(keywords, s.max_width, true)),
        MinHeight => Val::L(keyword_size(keywords, s.min_height, false)),
        MaxHeight => Val::L(keyword_size(keywords, s.max_height, true)),
        Top => Val::L(s.inset.top),
        Right => Val::L(s.inset.right),
        Bottom => Val::L(s.inset.bottom),
        Left => Val::L(s.inset.left),
        MarginTop => Val::L(s.margin.top),
        MarginRight => Val::L(s.margin.right),
        MarginBottom => Val::L(s.margin.bottom),
        MarginLeft => Val::L(s.margin.left),
        PaddingTop => Val::L(s.padding.top),
        PaddingRight => Val::L(s.padding.right),
        PaddingBottom => Val::L(s.padding.bottom),
        PaddingLeft => Val::L(s.padding.left),
        Transform => Val::T(s.transform.clone()),
        Translate => Val::T(s.transform3d.as_ref().and_then(|t| t.translate.clone()).into_iter().collect()),
        Rotate => Val::T(s.transform3d.as_ref().and_then(|t| t.rotate.clone()).into_iter().collect()),
        Scale => Val::T(s.transform3d.as_ref().and_then(|t| t.scale.clone()).into_iter().collect()),
        Visibility => Val::V(s.visibility, s.visibility_collapse),
        LetterSpacing => Val::F(s.letter_spacing),
        FontSize => Val::F(s.font_size),
        Filter => Val::Fl(s.filters.clone()),
        BackdropFilter => Val::Fl(s.backdrop_filters.clone()),
        ClipPath => Val::Cp(s.clip_path.clone(), false),
        ShapeOutside => Val::Cp(s.shape_outside.clone(), s.shape_outside_position_explicit),
        ShapeMargin => Val::L(s.shape_margin),
        OffsetDistance => Val::L(s.motion().distance),
        OffsetRotate => Val::MotionRotation(s.motion().rotate),
        OffsetPosition => Val::MotionPosition(s.motion().position),
        OffsetAnchor => Val::MotionPosition(s.motion().anchor),
        OffsetPath => match (s.motion().ray, s.motion().path.as_deref()) {
            (Some(r), Some(rabbithole_style::ClipPath::Box(b))) => Val::Ray(r, *b),
            _ => Val::Cp(s.motion().path.clone(), s.motion().explicit_center),
        },
        AlignContent => Val::Distribution(s.align_content, s.align_content_flags),
        JustifyContent => Val::Distribution(s.justify_content, s.justify_content_flags),
        AlignSelf => Val::ItemAlignment(s.align_self, s.align_self_flags),
        JustifySelf => Val::ItemAlignment(s.justify_self, s.justify_self_flags),
        AlignItems => Val::ItemAlignment(s.align_items, s.align_items_flags),
        AnchorName => Val::AnchorName(s.anchor_names.clone()),
        PositionAnchor => Val::PositionAnchor(s.position_anchor.clone()),
        PositionArea => Val::PositionArea(s.position_area),
        AnchorScope => Val::AnchorScope(s.anchor_scope.clone()),
        GridTemplateRows => Val::Tracks(s.grid_template_rows.clone()),
        GridTemplateColumns => Val::Tracks(s.grid_template_columns.clone()),
        GridTemplateAreas => Val::Areas(s.grid_template_areas.clone()),
        GridAutoColumns => Val::AutoTracks(s.grid_auto_columns.clone()),
        GridAutoRows => Val::AutoTracks(s.grid_auto_rows.clone()),
        GridAutoFlow => Val::AutoFlow(s.grid_auto_flow),
        GridRowStart => Val::Line(s.grid_row_start.clone()),
        GridRowEnd => Val::Line(s.grid_row_end.clone()),
        GridColumnStart => Val::Line(s.grid_column_start.clone()),
        GridColumnEnd => Val::Line(s.grid_column_end.clone()),
        FitTolerance => Val::Tolerance(s.fit_tolerance),
        ColumnCount => Val::Count(s.column_count),
        ColumnWidth => Val::OptPx(s.column_width),
        ColumnRuleWidth if s.column_rule_list & 1 != 0 => get_rare(s, p),
        ColumnRuleColor if s.column_rule_list & 4 != 0 => get_rare(s, p),
        ColumnRuleWidth => Val::F(s.column_rule_width),
        ColumnRuleColor => Val::C(s.column_rule_color.unwrap_or(s.color)),
        RowRuleWidth | RowRuleColor | RuleInset(..) | ShapeImageThreshold | FontStyle | HyphenateLimitChars | HyphenateLimitLines | BackgroundSize => get_rare(s, p),
        ColumnRuleStyle => Val::Keyword(s.column_rule_style_kw),
        ColumnFill => Val::Keyword(s.column_fill_auto as u8),
        // (Horizontal and vertical spacing interpolate as a pair.)
        BorderSpacing => Val::Radius((Length::Px(s.border_spacing.0), Length::Px(s.border_spacing.1))),
        BorderCollapse => Val::Keyword(s.border_collapse as u8),
        EmptyCells => Val::Keyword(s.empty_cells_hide as u8),
        CaptionSide => Val::Keyword(s.caption_side_bottom as u8),
        TableLayout => Val::Keyword(s.table_layout_fixed as u8),
        ColumnSpan => Val::Keyword(s.column_span_all as u8),
        ColumnHeight => Val::OptPx(s.column_height),
        ColumnWrap => Val::Keyword(s.column_wrap),
        ColumnGap => Val::Tolerance((!s.column_gap_normal).then_some(s.column_gap)),
        Orphans => Val::Count(Some(s.orphans as u32)),
        Widows => Val::Count(Some(s.widows as u32)),
        BreakBefore => Val::Keyword(s.break_before),
        BreakAfter => Val::Keyword(s.break_after),
        BreakInside => Val::Keyword(s.break_inside),
        JustifyItems => Val::ItemAlignment(s.justify_items, s.justify_items_flags),
        ZIndex => Val::Int(s.z_index),
        Order => Val::Int(Some(s.order)),
        LineHeight => Val::LineHeight(s.line_height, s.line_height_number),
        VerticalAlign => Val::VerticalAlign(s.vertical_align),
        Perspective => Val::OptPx(s.perspective()),
        BorderTopWidth => Val::F(s.border_width.top),
        BorderRightWidth => Val::F(s.border_width.right),
        BorderBottomWidth => Val::F(s.border_width.bottom),
        BorderLeftWidth => Val::F(s.border_width.left),
        OutlineWidth => Val::F(s.outline_width),
        OutlineOffset => Val::F(s.outline_offset),
        WordSpacing => Val::F(s.word_spacing),
        TextIndent => Val::Indent(s.text_indent, s.text_indent_flags),
        FlexGrow => Val::F(s.flex_grow),
        FlexShrink => Val::F(s.flex_shrink),
        BorderTopLeftRadius => Val::Radius(s.border_radii[0]),
        BorderTopRightRadius => Val::Radius(s.border_radii[1]),
        BorderBottomRightRadius => Val::Radius(s.border_radii[2]),
        BorderBottomLeftRadius => Val::Radius(s.border_radii[3]),
        BoxShadow => Val::Sh(s.box_shadow.clone()),
        TextShadow => Val::Sh(s.text_shadow.clone()),
        MaskBorderSource | MaskBorderSlice | MaskBorderWidth | MaskBorderOutset => {
            let mb = s.mask_border.as_deref().cloned().unwrap_or_default();
            match p {
                MaskBorderSource => Val::Img(mb.image.source),
                MaskBorderSlice => Val::Slice(mb.image.slice, mb.image.fill),
                MaskBorderWidth => Val::Biw(mb.image.width),
                _ => Val::Biw(mb.image.outset),
            }
        }
        Svg(i) => Val::Svg(svg_get(s, i as usize)),
        MaskImage => Val::Imgs(s.mask_layers.iter().map(|l| l.image.clone()).collect()),
        MaskPosition => Val::Positions(if s.mask_layers.is_empty() { vec![(Length::Percent(0.0), Length::Percent(0.0))] } else { s.mask_layers.iter().map(|l| l.position).collect() }),
        Cx | Cy | R | Rx | Ry | X | Y => Val::L(s.svg_geometry.as_deref().copied().unwrap_or_default().get(p.name()).unwrap_or(Length::Px(0.0))),
        OutlineColor => Val::C(s.outline_color.unwrap_or(s.color)),
        TabSize => Val::Tab(s.tab_size, s.tab_size_length),
        ObjectPosition => Val::Pair(s.object_position),
        TransformOrigin => Val::Origin(s.transform_origin, s.transform3d.as_ref().map_or(0.0, |t| t.origin_z)),
        PerspectiveOrigin => Val::Pair(s.transform3d.as_ref().map_or((Length::Percent(50.0), Length::Percent(50.0)), |t| t.perspective_origin)),
        FontWeight => Val::F(f32::from(s.font_weight)),
        FontStretch => Val::F(s.font_stretch),
        FontSizeAdjust => Val::Adjust(s.font_size_adjust),
        FontVariationSettings => Val::Axes(axes_of(&s.font_variation_settings)),
        RowGap => Val::Tolerance((!s.row_gap_normal).then_some(s.row_gap)),
        ContainIntrinsicWidth => Val::Cis(s.contain_intrinsic_width, s.contain_intrinsic_width_auto),
        ContainIntrinsicHeight => Val::Cis(s.contain_intrinsic_height, s.contain_intrinsic_height_auto),
        FlexBasis => Val::Basis(s.flex_basis, s.flex_basis_content),
        AccentColor => Val::OptColor(s.accent_color),
        CaretColor => Val::OptColor(s.rare.as_ref().and_then(|r| r.caret_color)),
        BackgroundPosition => Val::Positions(if s.background_layers.is_empty() {
            vec![(Length::Percent(0.0), Length::Percent(0.0))]
        } else {
            s.background_layers.iter().map(|l| l.position).collect()
        }),
        Discrete(name) => Val::Discrete(DiscreteValue { css: rabbithole_script::computed_style_value(s, name), style: Rc::new(s.clone()) }),
    }
}

/// A used border / outline width: whole pixels, at least 1px when not
/// zero (as the cascade computes them).
fn snap_line_width(w: f32) -> f32 {
    if w <= 0.0 {
        0.0
    } else if w < 1.0 {
        1.0
    } else {
        (w + 0.01).floor()
    }
}

fn border_side(p: Prop) -> usize {
    use Prop::*;
    match p {
        BorderTopWidth | BorderTopColor => 0,
        BorderRightWidth | BorderRightColor => 1,
        BorderBottomWidth | BorderBottomColor => 2,
        BorderLeftWidth | BorderLeftColor => 3,
        _ => unreachable!(),
    }
}

fn set(s: &mut ComputedStyle, p: Prop, v: &Val) {
    use Prop::*;
    if let Val::Csum(c) = v {
        return set(s, p, &Val::C(clamp_sum(*c)));
    }
    match (p, v) {
        (AnchorName, Val::AnchorName(value)) => s.anchor_names.clone_from(value),
        (PositionAnchor, Val::PositionAnchor(value)) => s.position_anchor.clone_from(value),
        (PositionArea, Val::PositionArea(value)) => s.position_area.clone_from(value),
        (AnchorScope, Val::AnchorScope(value)) => s.anchor_scope.clone_from(value),
        (GridTemplateRows, Val::Tracks(tracks)) => s.grid_template_rows.clone_from(tracks),
        (GridTemplateColumns, Val::Tracks(tracks)) => s.grid_template_columns.clone_from(tracks),
        (GridTemplateAreas, Val::Areas(a)) => s.grid_template_areas.clone_from(a),
        (GridAutoColumns, Val::AutoTracks(t)) => s.grid_auto_columns.clone_from(t),
        (GridAutoRows, Val::AutoTracks(t)) => s.grid_auto_rows.clone_from(t),
        (GridAutoFlow, Val::AutoFlow(f)) => s.grid_auto_flow = *f,
        (GridRowStart, Val::Line(l)) => s.grid_row_start.clone_from(l),
        (GridRowEnd, Val::Line(l)) => s.grid_row_end.clone_from(l),
        (GridColumnStart, Val::Line(l)) => s.grid_column_start.clone_from(l),
        (GridColumnEnd, Val::Line(l)) => s.grid_column_end.clone_from(l),
        (FitTolerance, Val::Tolerance(l)) => s.fit_tolerance = *l,
        (ColumnCount, Val::Count(n)) => {
            s.column_count = *n;
            s.multicol = s.column_count.is_some() || s.column_width.is_some() || s.column_height.is_some();
        }
        (ColumnWidth, Val::OptPx(w)) => {
            s.column_width = w.map(|w| w.max(0.0));
            s.multicol = s.column_count.is_some() || s.column_width.is_some() || s.column_height.is_some();
        }
        (ColumnRuleWidth, Val::F(w)) => {
            if s.column_rule_list & 1 != 0 {
                rabbithole_style::props::gaps::set_width_list(s, true, vec![rabbithole_style::GapEntry::One(w.max(0.0))]);
            }
            s.column_rule_width = w.max(0.0)
        }
        (ColumnRuleWidth, Val::GapW(l)) => rabbithole_style::props::gaps::set_width_list(s, true, l.clone()),
        (RowRuleWidth, Val::F(w)) => rabbithole_style::props::gaps::set_width_list(s, false, vec![rabbithole_style::GapEntry::One(w.max(0.0))]),
        (RowRuleWidth, Val::GapW(l)) => rabbithole_style::props::gaps::set_width_list(s, false, l.clone()),
        (ColumnRuleColor | RowRuleColor, Val::GapC(l)) => {
            let list = rabbithole_style::props::gaps::map_list(l, |c| Some(*c));
            rabbithole_style::props::gaps::set_color_list(s, p == ColumnRuleColor, list);
        }
        (RowRuleColor, Val::C(c)) => rabbithole_style::props::gaps::set_color_list(s, false, vec![rabbithole_style::GapEntry::One(Some(*c))]),
        (RowRuleColor, Val::Cw(c)) => rabbithole_style::props::gaps::set_color_list(s, false, vec![rabbithole_style::GapEntry::One(Some(c.to_gfx()))]),
        (RuleInset(row, i), Val::Inset(v)) => rabbithole_style::props::gaps::set_inset(s, !row, i as usize, *v),
        (ColumnRuleColor, Val::C(c)) => s.column_rule_color = Some(*c),
        (ColumnRuleColor, Val::Cw(c)) => s.column_rule_color = Some(c.to_gfx()),
        (ColumnRuleStyle, Val::Keyword(k)) => {
            s.column_rule_style_kw = *k;
            s.column_rule_style = match rabbithole_style::props::multicol::rule_style_css(*k) {
                "none" => rabbithole_style::BorderStyle::None,
                "hidden" => rabbithole_style::BorderStyle::Hidden,
                "dotted" => rabbithole_style::BorderStyle::Dotted,
                "dashed" => rabbithole_style::BorderStyle::Dashed,
                "double" => rabbithole_style::BorderStyle::Double,
                _ => rabbithole_style::BorderStyle::Solid,
            };
        }
        (ColumnFill, Val::Keyword(k)) => s.column_fill_auto = *k != 0,
        (BorderSpacing, Val::Radius((h, v))) => {
            let px = |l: &Length| if let Length::Px(x) = l { x.max(0.0) } else { 0.0 };
            s.border_spacing = (px(h), px(v));
        }
        (BorderCollapse, Val::Keyword(k)) => s.border_collapse = *k != 0,
        (EmptyCells, Val::Keyword(k)) => s.empty_cells_hide = *k != 0,
        (CaptionSide, Val::Keyword(k)) => s.caption_side_bottom = *k != 0,
        (TableLayout, Val::Keyword(k)) => s.table_layout_fixed = *k != 0,
        (ColumnSpan, Val::Keyword(k)) => s.column_span_all = *k != 0,
        (ColumnHeight, Val::OptPx(h)) => {
            s.column_height = h.map(|h| h.max(0.0));
            s.multicol = s.column_count.is_some() || s.column_width.is_some() || s.column_height.is_some();
        }
        (ColumnWrap, Val::Keyword(k)) => s.column_wrap = *k,
        (ColumnGap, Val::Tolerance(l)) => {
            s.column_gap_normal = l.is_none();
            s.column_gap = match l.unwrap_or(Length::ZERO) {
                Length::Px(v) => Length::Px(v.max(0.0)),
                Length::Percent(v) => Length::Percent(v.max(0.0)),
                other => other,
            };
        }
        (RowGap, Val::Tolerance(l)) => {
            s.row_gap_normal = l.is_none();
            s.row_gap = match l.unwrap_or(Length::ZERO) {
                Length::Px(v) => Length::Px(v.max(0.0)),
                Length::Percent(v) => Length::Percent(v.max(0.0)),
                other => other,
            };
        }
        (ContainIntrinsicWidth, Val::Cis(l, auto)) => (s.contain_intrinsic_width, s.contain_intrinsic_width_auto) = (*l, *auto),
        (ContainIntrinsicHeight, Val::Cis(l, auto)) => (s.contain_intrinsic_height, s.contain_intrinsic_height_auto) = (*l, *auto),
        (AccentColor, Val::OptColor(c)) => s.accent_color = *c,
        (CaretColor, Val::OptColor(c)) => {
            if c.is_some() || s.rare.is_some() {
                s.rare_mut().caret_color = *c;
            }
        }
        (FontStyle, Val::FontStyle(kind, angle)) => {
            let oblique = match (*kind, *angle) {
                (0, _) => None,
                (3, a) if a == 0.0 => None,
                (1, _) => Some(None),
                (2, _) => Some(Some(None)),
                (_, a) => Some(Some(Some(a))),
            };
            s.font_style = if oblique.is_some() { rabbithole_style::FontStyle::Italic } else { rabbithole_style::FontStyle::Normal };
            let angle = oblique.flatten();
            if angle.is_some() || s.rare.as_ref().is_some_and(|r| r.font_oblique().is_some()) {
                s.rare_mut().set_more(|m| m.font_oblique = angle);
            }
        }
        (ShapeImageThreshold, Val::F(v)) => {
            if *v != 0.0 || s.rare.is_some() {
                s.rare_mut().set_own(|o| o.shape_image_threshold = v.clamp(0.0, 1.0));
            }
        }
        (HyphenateLimitChars, Val::Chars(v)) => {
            if *v != [rabbithole_style::HYPHENATE_AUTO; 3] || s.rare.is_some() {
                s.rare_mut().set_more(|m| m.hyphenate_limit_chars = *v);
            }
        }
        (HyphenateLimitLines, Val::Int(v)) => {
            if v.is_some() || s.rare.is_some() {
                s.rare_mut().set_more(|m| m.hyphenate_limit_lines = v.map(|n| n.max(0) as u32));
            }
        }
        (BackgroundSize, Val::Sizes(list)) if !list.is_empty() => {
            if s.background_layers.is_empty() {
                s.background_layers.push(rabbithole_style::BackgroundLayer::default());
            }
            for (i, layer) in s.background_layers.iter_mut().enumerate() {
                layer.size = list[i % list.len()];
            }
        }
        (BackgroundPosition, Val::Positions(list)) if !list.is_empty() => {
            if s.background_layers.is_empty() {
                s.background_layers.push(rabbithole_style::BackgroundLayer::default());
            }
            for (i, layer) in s.background_layers.iter_mut().enumerate() {
                layer.position = list[i % list.len()];
            }
        }
        (FlexBasis, Val::Basis(l, content)) => {
            s.flex_basis_content = *content;
            s.flex_basis = match *l {
                Length::Px(v) => Length::Px(v.max(0.0)),
                Length::Percent(v) => Length::Percent(v.max(0.0)),
                other => other,
            };
        }
        (Orphans, Val::Count(Some(n))) => s.orphans = (*n).clamp(1, u16::MAX as u32) as u16,
        (Widows, Val::Count(Some(n))) => s.widows = (*n).clamp(1, u16::MAX as u32) as u16,
        (BreakBefore, Val::Keyword(k)) => s.break_before = *k,
        (BreakAfter, Val::Keyword(k)) => s.break_after = *k,
        (BreakInside, Val::Keyword(k)) => s.break_inside = *k,
        (AlignContent, Val::Distribution(value, flags)) => (s.align_content, s.align_content_flags) = (*value, *flags),
        (JustifyContent, Val::Distribution(value, flags)) => (s.justify_content, s.justify_content_flags) = (*value, *flags),
        (AlignSelf, Val::ItemAlignment(value, flags)) => (s.align_self, s.align_self_flags) = (*value, *flags),
        (JustifySelf, Val::ItemAlignment(value, flags)) => (s.justify_self, s.justify_self_flags) = (*value, *flags),
        (AlignItems, Val::ItemAlignment(value, flags)) => (s.align_items, s.align_items_flags) = (*value, *flags),
        (JustifyItems, Val::ItemAlignment(value, flags)) => (s.justify_items, s.justify_items_flags) = (*value, *flags),
        (Opacity, Val::F(f)) => s.opacity = f.clamp(0.0, 1.0),
        (Color, Val::C(c)) => {
            s.color = *c;
            s.color_components = None;
        }
        (BackgroundColor, Val::C(c)) => {
            s.background_color = *c;
            s.background_color_components = None;
        }
        (Color, Val::Cw(c)) => {
            s.color = c.to_gfx();
            s.color_components = Some(std::rc::Rc::new(rabbithole_style::ComputedColor(*c)));
        }
        (BackgroundColor, Val::Cw(c)) => {
            s.background_color = c.to_gfx();
            s.background_color_components = Some(std::rc::Rc::new(rabbithole_style::ComputedColor(*c)));
        }
        (BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor, Val::Cw(c)) => {
            rabbithole_style::cascade::apply_animated_border_color(s, border_side(p), c.to_gfx());
        }
        (BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor, Val::C(c)) => {
            rabbithole_style::cascade::apply_animated_border_color(s, border_side(p), *c);
        }
        (Width, Val::L(l)) => s.width = unkeyword_size(*l),
        (Height, Val::L(l)) => s.height = unkeyword_size(*l),
        (MinWidth, Val::L(l)) => s.min_width = unkeyword_size(*l),
        (MaxWidth, Val::L(l)) => s.max_width = unkeyword_size(*l),
        (MinHeight, Val::L(l)) => s.min_height = unkeyword_size(*l),
        (MaxHeight, Val::L(l)) => s.max_height = unkeyword_size(*l),
        (Top, Val::L(l)) => s.inset.top = *l,
        (Right, Val::L(l)) => s.inset.right = *l,
        (Bottom, Val::L(l)) => s.inset.bottom = *l,
        (Left, Val::L(l)) => s.inset.left = *l,
        (MarginTop, Val::L(l)) => s.margin.top = *l,
        (MarginRight, Val::L(l)) => s.margin.right = *l,
        (MarginBottom, Val::L(l)) => s.margin.bottom = *l,
        (MarginLeft, Val::L(l)) => s.margin.left = *l,
        (PaddingTop, Val::L(l)) => s.padding.top = *l,
        (PaddingRight, Val::L(l)) => s.padding.right = *l,
        (PaddingBottom, Val::L(l)) => s.padding.bottom = *l,
        (PaddingLeft, Val::L(l)) => s.padding.left = *l,
        (Transform, Val::T(t)) => s.transform = t.clone(),
        (Translate | Rotate | Scale, Val::T(t)) => {
            let v = t.first().cloned();
            if v.is_some() || s.transform3d.is_some() {
                let t3 = s.transform3d_mut();
                match p {
                    Translate => t3.translate = v,
                    Rotate => t3.rotate = v,
                    _ => t3.scale = v,
                }
            }
        }
        (Visibility, Val::V(v, collapse)) => {
            s.visibility = *v;
            s.visibility_collapse = *collapse && *v == rabbithole_style::Visibility::Hidden;
        }
        (LetterSpacing, Val::F(f)) => s.letter_spacing = *f,
        (FontSize, Val::F(f)) => {
            s.font_size = f.max(0.0);
            s.resolve_spacing_pct();
        }
        (BorderTopLeftRadius | BorderTopRightRadius | BorderBottomRightRadius | BorderBottomLeftRadius, Val::Radius((h, v))) => {
            let clamp = |l: Length| match l {
                Length::Px(x) => Length::Px(x.max(0.0)),
                Length::Percent(x) => Length::Percent(x.max(0.0)),
                other => other,
            };
            let i = match p {
                BorderTopLeftRadius => 0,
                BorderTopRightRadius => 1,
                BorderBottomRightRadius => 2,
                _ => 3,
            };
            s.border_radii[i] = (clamp(*h), clamp(*v));
            // The legacy single radius: the largest px corner.
            s.border_radius = s.border_radii.iter().flat_map(|(h, v)| [*h, *v]).map(|l| if let Length::Px(x) = l { x } else { 0.0 }).fold(0.0, f32::max);
        }
        (ZIndex, Val::Int(z)) => s.z_index = *z,
        (Order, Val::Int(Some(o))) => s.order = *o,
        (LineHeight, Val::LineHeight(px, number)) => {
            s.line_height_number = number.map(|n| n.max(0.0));
            s.line_height = match s.line_height_number {
                Some(n) => Some(n * s.font_size),
                None => px.map(|v| v.max(0.0)),
            };
        }
        (VerticalAlign, Val::VerticalAlign(v)) => s.vertical_align = *v,
        (Perspective, Val::OptPx(d)) => {
            let d = d.map(|d| d.max(0.0));
            if d.is_some() || s.transform3d.is_some() {
                s.transform3d_mut().perspective = d;
            }
        }
        (BorderTopWidth | BorderRightWidth | BorderBottomWidth | BorderLeftWidth, Val::F(w)) => {
            rabbithole_style::cascade::apply_animated_border_width(s, border_side(p), snap_line_width(*w));
        }
        (OutlineWidth, Val::F(w)) => s.outline_width = snap_line_width(*w),
        (BoxShadow, Val::Sh(v)) => s.box_shadow = v.clone(),
        (TextShadow, Val::Sh(v)) => s.text_shadow = v.clone(),
        (OutlineColor, Val::C(c)) => s.outline_color = Some(*c),
        (OutlineColor, Val::Cw(c)) => s.outline_color = Some(c.to_gfx()),
        (TabSize, Val::Tab(v, length)) => (s.tab_size, s.tab_size_length) = (v.max(0.0), *length),
        (ObjectPosition, Val::Pair(p)) => s.object_position = *p,
        (TransformOrigin, Val::Origin(p, z)) => {
            s.transform_origin = *p;
            if *z != 0.0 || s.transform3d.is_some() {
                s.transform3d_mut().origin_z = *z;
            }
        }
        (PerspectiveOrigin, Val::Pair(p)) => {
            if s.transform3d.is_some() || *p != (Length::Percent(50.0), Length::Percent(50.0)) {
                s.transform3d_mut().perspective_origin = *p;
            }
        }
        (FontWeight, Val::F(w)) => s.font_weight = w.round().clamp(1.0, 1000.0) as u16,
        (FontStretch, Val::F(w)) => s.font_stretch = w.max(0.0),
        (FontSizeAdjust, Val::Adjust(a)) => s.font_size_adjust = a.map(|(m, v)| (m, v.map(|v| v.max(0.0)))),
        (FontVariationSettings, Val::Axes(a)) => s.font_variation_settings.clone_from(a),
        (Discrete(name), Val::Discrete(d)) => rabbithole_style::cascade::copy_computed_property(name, &d.style, s),
        (OutlineOffset, Val::F(o)) => s.outline_offset = *o,
        (WordSpacing, Val::F(w)) => s.word_spacing = *w,
        (TextIndent, Val::Indent(l, flags)) => {
            s.text_indent = *l;
            s.text_indent_flags = *flags;
        }
        (FlexGrow, Val::F(g)) => s.flex_grow = g.max(0.0),
        (Svg(i), Val::Svg(v)) => svg_set(s, i as usize, v),
        (MaskImage, Val::Imgs(v)) => {
            // One layer per image: existing layers keep their other values.
            let mut layers = std::mem::take(&mut s.mask_layers);
            layers.resize_with(v.len(), || rabbithole_style::BackgroundLayer { origin: rabbithole_style::BoxArea::BorderBox, ..Default::default() });
            for (l, img) in layers.iter_mut().zip(v) {
                l.image = img.clone();
            }
            s.mask_layers = layers;
        }
        (MaskPosition, Val::Positions(v)) if !v.is_empty() => {
            if s.mask_layers.is_empty() {
                s.mask_layers.push(rabbithole_style::BackgroundLayer::default());
            }
            for (i, l) in s.mask_layers.iter_mut().enumerate() {
                l.position = v[i % v.len()];
            }
        }
        (Cx | Cy | R | Rx | Ry | X | Y, Val::L(l)) => {
            let mut g = s.svg_geometry.as_deref().copied().unwrap_or_default();
            // (Radii are not negative.)
            g.set(p.name(), if matches!(p, R | Rx | Ry) { clamp_lp(*l) } else { *l });
            s.svg_geometry = if g == rabbithole_style::SvgGeometry::default() { None } else { Some(Box::new(g)) };
        }
        (MaskBorderSource | MaskBorderSlice | MaskBorderWidth | MaskBorderOutset, v) => {
            let mut mb = s.mask_border.as_deref().cloned().unwrap_or_default();
            // (Slices, widths and outsets are not negative.)
            let clamp = |w: &[BorderImageWidth; 4]| w.map(|w| match w {
                BorderImageWidth::Number(n) => BorderImageWidth::Number(n.max(0.0)),
                BorderImageWidth::Length(l) => BorderImageWidth::Length(clamp_lp(l)),
                BorderImageWidth::Auto => BorderImageWidth::Auto,
            });
            match (p, v) {
                (MaskBorderSource, Val::Img(i)) => mb.image.source = i.clone(),
                (MaskBorderSlice, Val::Slice(v, fill)) => {
                    mb.image.slice = v.map(clamp_lp);
                    mb.image.fill = *fill;
                }
                (MaskBorderWidth, Val::Biw(w)) => mb.image.width = clamp(w),
                (MaskBorderOutset, Val::Biw(w)) => mb.image.outset = clamp(w),
                _ => return,
            }
            s.mask_border = if mb == rabbithole_style::MaskBorder::default() { None } else { Some(Box::new(mb)) };
        }
        (FlexShrink, Val::F(g)) => s.flex_shrink = g.max(0.0),
        (Filter, Val::Fl(f)) => {
            s.filters = f.iter().cloned().map(clamp_filter).collect();
            if !f.is_empty() {
                s.creates_stacking_context = true;
            }
        }
        (OffsetDistance, Val::L(v)) => s.motion_mut().distance = *v,
        (OffsetPosition, Val::MotionPosition(v)) => s.motion_mut().position = *v,
        (OffsetAnchor, Val::MotionPosition(v)) => s.motion_mut().anchor = *v,
        (OffsetRotate, Val::MotionRotation(v)) => s.motion_mut().rotate = *v,
        (OffsetPath, Val::Cp(path, explicit)) => {
            let m = s.motion_mut();
            m.path.clone_from(path);
            m.ray = None;
            m.explicit_center = *explicit;
        }
        (OffsetPath, Val::Ray(r, b)) => {
            let m = s.motion_mut();
            m.path = Some(std::sync::Arc::new(rabbithole_style::ClipPath::Box(*b)));
            m.ray = Some(*r);
            m.explicit_center = r.at.is_some();
        }
        (ShapeOutside, Val::Cp(c, explicit)) => {
            s.shape_outside = c.clone();
            s.shape_outside_position_explicit = *explicit;
        }
        (ShapeMargin, Val::L(l)) => s.shape_margin = match *l {
            Length::Px(px) => Length::Px(px.max(0.0)),
            Length::Percent(pct) => Length::Percent(pct.max(0.0)),
            other => other,
        },
        (ClipPath, Val::Cp(c, _)) => {
            s.clip_path = c.clone();
            if c.is_some() {
                s.creates_stacking_context = true;
            }
        }
        (BackdropFilter, Val::Fl(f)) => {
            s.backdrop_filters = f.iter().cloned().map(clamp_filter).collect();
            s.backdrop = !f.is_empty();
            if !f.is_empty() {
                s.creates_stacking_context = true;
            }
        }
        _ => {}
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_len(a: &Length, b: &Length, t: f32) -> Option<Length> {
    match (a, b) {
        (Length::Px(x), Length::Px(y)) => Some(Length::Px(lerp(*x, *y, t))),
        (Length::Percent(x), Length::Percent(y)) => Some(Length::Percent(lerp(*x, *y, t))),
        _ => None,
    }
}

/// A sizing keyword as `calc-size(<keyword>, size)`, so that it can
/// interpolate with `calc-size()`s of that basis. Without
/// `interpolate-size: allow-keywords` the keyword is "soft" (`~auto`):
/// it does not interpolate with plain lengths. (`none` of max sizes is
/// not a sizing keyword.)
fn keyword_size(keywords: bool, l: Length, max: bool) -> Length {
    let keyword = match l {
        Length::Auto if !max => 0,
        Length::MinContent => 1,
        Length::MaxContent => 2,
        Length::FitContent => 3,
        l if rabbithole_style::is_stretch(l) => 4,
        _ => return l,
    };
    const HARD: [&str; 5] = ["auto", "min-content", "max-content", "fit-content", "stretch"];
    const SOFT: [&str; 5] = ["~auto", "~min-content", "~max-content", "~fit-content", "~stretch"];
    rabbithole_tls::thread_local! {
        static CACHE: std::cell::RefCell<[Option<Length>; 10]> = const { std::cell::RefCell::new([None; 10]) };
    }
    let slot = keyword + if keywords { 0 } else { 5 };
    CACHE.with(|c| {
        *c.borrow_mut()[slot].get_or_insert_with(|| {
            let name = if slot < 5 { HARD[keyword] } else { SOFT[keyword] };
            let node = rabbithole_style::MathNode::CalcSize(Box::new((rabbithole_style::CalcSizeBasis::Keyword(name), rabbithole_style::color_calc::Calc::Key("size".into()))));
            Length::Math(rabbithole_style::intern_math(node))
        })
    })
}

/// `calc-size(<keyword>, size)` back as the keyword (the ends of an
/// interpolation and discrete steps keep their keywords).
fn unkeyword_size(l: Length) -> Length {
    let Some(node) = rabbithole_style::calc_size_of(l) else { return l };
    let rabbithole_style::MathNode::CalcSize(c) = &*node else { return l };
    if !matches!(&c.1, rabbithole_style::color_calc::Calc::Key(k) if k == "size") {
        return l;
    }
    match c.0 {
        rabbithole_style::CalcSizeBasis::Keyword("auto" | "~auto") => Length::Auto,
        rabbithole_style::CalcSizeBasis::Keyword("min-content" | "~min-content") => Length::MinContent,
        rabbithole_style::CalcSizeBasis::Keyword("max-content" | "~max-content") => Length::MaxContent,
        rabbithole_style::CalcSizeBasis::Keyword("fit-content" | "~fit-content") => Length::FitContent,
        rabbithole_style::CalcSizeBasis::Keyword("stretch" | "~stretch") => rabbithole_style::stretch_length(),
        _ => l,
    }
}

/// A length as the basis and expression of a `calc-size()` (other
/// lengths as `calc-size(any, <length>)`).
fn calc_size_parts(l: &Length) -> Option<(rabbithole_style::CalcSizeBasis, rabbithole_style::color_calc::Calc)> {
    use rabbithole_style::color_calc::Calc;
    if let Some(node) = rabbithole_style::calc_size_of(*l) {
        return match &*node {
            rabbithole_style::MathNode::CalcSize(c) => Some((**c).clone()),
            _ => None,
        };
    }
    let (px, pct) = len_parts(l)?;
    let expr = Calc::Sum(vec![Calc::Dim(f64::from(px), "px".into()), Calc::Prod(vec![Calc::Num(f64::from(pct) / 100.0), Calc::Key("%".into())])]);
    Some((rabbithole_style::CalcSizeBasis::Any, expr))
}

/// Interpolate lengths of which one at least is a `calc-size()`: their
/// bases must agree (`any` takes the other's).
fn lerp_calc_size(a: &Length, b: &Length, t: f32) -> Option<Length> {
    combine_calc_size(a, b, Some(t))
}

/// Interpolate (`Some(progress)`) or add (`None`) lengths of which one at
/// least is a `calc-size()`.
fn combine_calc_size(a: &Length, b: &Length, t: Option<f32>) -> Option<Length> {
    use rabbithole_style::color_calc::Calc;
    use rabbithole_style::CalcSizeBasis;
    if !rabbithole_style::is_calc_size(*a) && !rabbithole_style::is_calc_size(*b) {
        return None;
    }
    let ((ba, ea), (bb, eb)) = (calc_size_parts(a)?, calc_size_parts(b)?);
    // Length bases and nested calc-size()s fold into the expression (the
    // basis' `size` substituted), so that only keyword bases must agree.
    fn nodes(c: &Calc) -> usize {
        match c {
            Calc::Sum(v) | Calc::Prod(v) | Calc::Func(_, v) => 1 + v.iter().map(nodes).sum::<usize>(),
            Calc::Neg(x) | Calc::Inv(x) => 1 + nodes(x),
            _ => 1,
        }
    }
    fn flatten(basis: CalcSizeBasis, expr: Calc) -> Option<(CalcSizeBasis, Calc)> {
        // (Kept linear and flat when possible: nested bases would multiply
        // the `size` terms, and give up when they grow too much.)
        let substitute = |expr: &Calc, size: &Calc| -> Option<Calc> {
            let size = flat_linear(size).unwrap_or_else(|| size.clone());
            fn refs(c: &Calc) -> usize {
                match c {
                    Calc::Key(k) if k == "size" => 1,
                    Calc::Sum(v) | Calc::Prod(v) | Calc::Func(_, v) => v.iter().map(refs).sum(),
                    Calc::Neg(x) | Calc::Inv(x) => refs(x),
                    _ => 0,
                }
            }
            if nodes(expr) + refs(expr) * nodes(&size) > 4096 {
                return None;
            }
            let out = expr.map_leaves(&|leaf| matches!(leaf, Calc::Key(k) if k == "size").then(|| size.clone()));
            let out = flat_linear(&out).unwrap_or(out);
            (nodes(&out) <= 4096).then_some(out)
        };
        Some(match basis {
            CalcSizeBasis::Length(l) => (CalcSizeBasis::Any, substitute(&expr, &l)?),
            CalcSizeBasis::Nested(n) => match *n {
                rabbithole_style::MathNode::CalcSize(inner) => {
                    let (ib, ie) = flatten(inner.0, inner.1)?;
                    (ib, substitute(&expr, &ie)?)
                }
                other => (CalcSizeBasis::Nested(Box::new(other)), expr),
            },
            b => (b, expr),
        })
    }
    let ((ba, ea), (bb, eb)) = (flatten(ba, ea)?, flatten(bb, eb)?);
    // (Non-linear expressions of nested bases can grow exponentially.)
    if nodes(&ea) + nodes(&eb) > 4096 {
        return None;
    }
    // A soft keyword (no `interpolate-size: allow-keywords`) only
    // combines with an authored calc-size() of its basis.
    let soft = |b: &CalcSizeBasis| matches!(b, CalcSizeBasis::Keyword(k) if k.starts_with('~'));
    let harden = |b: CalcSizeBasis| match b {
        CalcSizeBasis::Keyword(k) => CalcSizeBasis::Keyword(k.trim_start_matches('~')),
        b => b,
    };
    let authored = |l: &Length, b: &CalcSizeBasis| rabbithole_style::is_calc_size(*l) && !soft(b);
    if (soft(&ba) && !authored(b, &bb)) || (soft(&bb) && !authored(a, &ba)) {
        return None;
    }
    let (ba, bb) = (harden(ba), harden(bb));
    let basis = match (ba, bb) {
        (CalcSizeBasis::Any, x) | (x, CalcSizeBasis::Any) => x,
        (x, y) if x == y => x,
        _ => return None,
    };
    let expr = match t {
        Some(t) => {
            // (The progress is quantized: interned expressions are kept.)
            let t = (f64::from(t) * 1e4).round() / 1e4;
            Calc::Sum(vec![Calc::Prod(vec![Calc::Num(1.0 - t), ea]), Calc::Prod(vec![Calc::Num(t), eb])])
        }
        None => Calc::Sum(vec![ea, eb]),
    };
    // Keep linear expressions flat: values interpolated from interpolated
    // values must not nest without bound.
    let expr = flat_linear(&expr).unwrap_or(expr);
    Some(Length::Math(rabbithole_style::intern_math(rabbithole_style::MathNode::CalcSize(Box::new((basis, expr))))))
}

/// A calculation linear in `size` and `%` (with px lengths) as
/// `a * size + b * % + c px`; None for other calculations.
fn flat_linear(c: &rabbithole_style::color_calc::Calc) -> Option<rabbithole_style::color_calc::Calc> {
    use rabbithole_style::color_calc::Calc;
    // (number, size, percent, px)
    fn terms(c: &Calc) -> Option<[f64; 4]> {
        Some(match c {
            Calc::Num(n) => [*n, 0.0, 0.0, 0.0],
            Calc::Key(k) if k == "size" => [0.0, 1.0, 0.0, 0.0],
            Calc::Key(k) if k == "%" => [0.0, 0.0, 1.0, 0.0],
            Calc::Dim(v, u) if u == "px" => [0.0, 0.0, 0.0, *v],
            Calc::Neg(x) => terms(x)?.map(|v| -v),
            Calc::Inv(x) => {
                let t = terms(x)?;
                if t[1..].iter().any(|v| *v != 0.0) {
                    return None;
                }
                [1.0 / t[0], 0.0, 0.0, 0.0]
            }
            Calc::Sum(v) => v.iter().try_fold([0.0; 4], |acc, x| {
                let t = terms(x)?;
                Some([acc[0] + t[0], acc[1] + t[1], acc[2] + t[2], acc[3] + t[3]])
            })?,
            Calc::Prod(v) => {
                let mut acc = [1.0, 0.0, 0.0, 0.0];
                for x in v {
                    let t = terms(x)?;
                    let a_const = acc[1..].iter().all(|v| *v == 0.0);
                    let t_const = t[1..].iter().all(|v| *v == 0.0);
                    acc = if t_const {
                        acc.map(|v| v * t[0])
                    } else if a_const {
                        t.map(|v| v * acc[0])
                    } else {
                        return None;
                    };
                }
                acc
            }
            _ => return None,
        })
    }
    let [n, size, pct, px] = terms(c)?;
    if n != 0.0 {
        return None;
    }
    let mut out = Vec::new();
    if size != 0.0 {
        out.push(Calc::Prod(vec![Calc::Num(size), Calc::Key("size".into())]));
    }
    if pct != 0.0 {
        out.push(Calc::Prod(vec![Calc::Num(pct), Calc::Key("%".into())]));
    }
    if px != 0.0 || out.is_empty() {
        out.push(Calc::Dim(px, "px".into()));
    }
    Some(if out.len() == 1 { out.pop()? } else { Calc::Sum(out) })
}

/// A length-percentage as (px, percent), for interpolating mixed units.
fn len_parts(l: &Length) -> Option<(f32, f32)> {
    match *l {
        Length::Px(v) => Some((v, 0.0)),
        Length::Percent(p) => Some((0.0, p)),
        Length::Calc(v, p) => Some((v, p)),
        _ => None,
    }
}

/// Interpolate two length-percentages (mixed units give `calc()`).
fn lerp_lp(a: &Length, b: &Length, t: f32) -> Option<Length> {
    if let Some(l) = lerp_len(a, b, t) {
        return Some(l);
    }
    if matches!(a, Length::Math(_)) || matches!(b, Length::Math(_)) {
        return lerp_calc_size(a, b, t);
    }
    let ((ax, ap), (bx, bp)) = (len_parts(a)?, len_parts(b)?);
    Some(Length::Calc(lerp(ax, bx, t), lerp(ap, bp, t)))
}

fn lerp_pair(a: &(Length, Length), b: &(Length, Length), t: f32) -> Option<(Length, Length)> {
    Some((lerp_lp(&a.0, &b.0, t)?, lerp_lp(&a.1, &b.1, t)?))
}

/// A length-percentage kept non-negative (radii).
fn non_negative(l: Length) -> Length {
    match l {
        Length::Px(v) => Length::Px(v.max(0.0)),
        Length::Percent(v) => Length::Percent(v.max(0.0)),
        other => other,
    }
}

fn lerp_radii(a: &[(Length, Length); 4], b: &[(Length, Length); 4], t: f32) -> Option<[(Length, Length); 4]> {
    let corner = |i: usize| lerp_pair(&a[i], &b[i], t).map(|(x, y)| (non_negative(x), non_negative(y)));
    Some([corner(0)?, corner(1)?, corner(2)?, corner(3)?])
}

fn add_radii(a: &[(Length, Length); 4], b: &[(Length, Length); 4]) -> Option<[(Length, Length); 4]> {
    let corner = |i: usize| Some((add_lp(a[i].0, b[i].0)?, add_lp(a[i].1, b[i].1)?));
    Some([corner(0)?, corner(1)?, corner(2)?, corner(3)?])
}

/// A basic shape added to another of the same kind, component by
/// component (CSS Shapes 1 §4.1: shapes are added as their lists of
/// values).
fn add_shape(a: &BasicShape, b: &BasicShape) -> Option<BasicShape> {
    use BasicShape::*;
    let pair = |p: &(Length, Length), q: &(Length, Length)| Some((add_lp(p.0, q.0)?, add_lp(p.1, q.1)?));
    let radius = |p: &ShapeRadius, q: &ShapeRadius| match (p, q) {
        (ShapeRadius::Len(x), ShapeRadius::Len(y)) => Some(ShapeRadius::Len(add_lp(*x, *y)?)),
        _ => None,
    };
    Some(match (a, b) {
        (Inset { insets: ai, radii: ar }, Inset { insets: bi, radii: br }) => Inset {
            insets: [add_lp(ai[0], bi[0])?, add_lp(ai[1], bi[1])?, add_lp(ai[2], bi[2])?, add_lp(ai[3], bi[3])?],
            radii: add_radii(ar, br)?,
        },
        (Circle { r: ar, at: aa }, Circle { r: br, at: ba }) => Circle { r: radius(ar, br)?, at: pair(aa, ba)? },
        (Ellipse { rx: ax, ry: ay, at: aa }, Ellipse { rx: bx, ry: by, at: ba }) => Ellipse { rx: radius(ax, bx)?, ry: radius(ay, by)?, at: pair(aa, ba)? },
        (Polygon { evenodd: ae, points: ap, round: ar }, Polygon { evenodd: be, points: bp, round: br }) if ae == be && ap.len() == bp.len() => {
            Polygon { evenodd: *ae, points: ap.iter().zip(bp).map(|(p, q)| pair(p, q)).collect::<Option<Vec<_>>>()?, round: ar + br }
        }
        _ => return None,
    })
}

fn lerp_radius(a: &ShapeRadius, b: &ShapeRadius, t: f32) -> Option<ShapeRadius> {
    match (a, b) {
        (ShapeRadius::Len(x), ShapeRadius::Len(y)) => Some(ShapeRadius::Len(non_negative(lerp_lp(x, y, t)?))),
        // (Radius keywords only animate discretely.)
        _ => None,
    }
}

fn lerp_point(a: rabbithole_gfx::Point, b: rabbithole_gfx::Point, t: f32) -> rabbithole_gfx::Point {
    rabbithole_gfx::Point::new(lerp(a.x, b.x, t), lerp(a.y, b.y, t))
}

fn lerp_seg(a: &rabbithole_gfx::PathSeg, b: &rabbithole_gfx::PathSeg, t: f32) -> Option<rabbithole_gfx::PathSeg> {
    use rabbithole_gfx::PathSeg::*;
    Some(match (a, b) {
        (MoveTo(p), MoveTo(q)) => MoveTo(lerp_point(*p, *q, t)),
        (LineTo(p), LineTo(q)) => LineTo(lerp_point(*p, *q, t)),
        (QuadTo(p1, p), QuadTo(q1, q)) => QuadTo(lerp_point(*p1, *q1, t), lerp_point(*p, *q, t)),
        (CubicTo(p1, p2, p), CubicTo(q1, q2, q)) => CubicTo(lerp_point(*p1, *q1, t), lerp_point(*p2, *q2, t), lerp_point(*p, *q, t)),
        (ArcTo { rx: arx, ry: ary, rotation: ar, large_arc: al, sweep: asw, to: at }, ArcTo { rx: brx, ry: bry, rotation: br, large_arc: bl, sweep: bsw, to: bt }) => {
            // Arc flags are set in between when either end sets them (as
            // engines blend them); outside, the nearer end's flags.
            let pick = |x: bool, y: bool| if t <= 0.0 { x } else if t >= 1.0 { y } else { x || y };
            ArcTo { rx: lerp(*arx, *brx, t), ry: lerp(*ary, *bry, t), rotation: lerp(*ar, *br, t), large_arc: pick(*al, *bl), sweep: pick(*asw, *bsw), to: lerp_point(*at, *bt, t) }
        }
        (Close, Close) => Close,
        _ => return None,
    })
}

fn lerp_control(a: &ControlPoint, b: &ControlPoint, t: f32) -> Option<ControlPoint> {
    (a.anchor == b.anchor).then_some(())?;
    Some(ControlPoint { x: lerp_end(&a.x, &b.x, t)?, y: lerp_end(&a.y, &b.y, t)?, anchor: a.anchor })
}

/// [`lerp_lp`], with the ends exactly as given (`0%` stays a percentage
/// where mixed units would make it `0px`).
fn lerp_end(a: &Length, b: &Length, t: f32) -> Option<Length> {
    if t == 0.0 && len_parts(b).is_some() {
        return Some(*a);
    }
    if t == 1.0 && len_parts(a).is_some() {
        return Some(*b);
    }
    lerp_lp(a, b, t)
}

fn lerp_command(a: &ShapeCommand, b: &ShapeCommand, t: f32) -> Option<ShapeCommand> {
    use ShapeCommand::*;
    let l = |x: &Length, y: &Length| lerp_end(x, y, t);
    Some(match (a, b) {
        (Move { by: ab, x: ax, y: ay }, Move { by: bb, x: bx, y: by }) if ab == bb => Move { by: *ab, x: l(ax, bx)?, y: l(ay, by)? },
        (Line { by: ab, x: ax, y: ay }, Line { by: bb, x: bx, y: by }) if ab == bb => Line { by: *ab, x: l(ax, bx)?, y: l(ay, by)? },
        (HLine { by: ab, x: ax }, HLine { by: bb, x: bx }) if ab == bb => HLine { by: *ab, x: l(ax, bx)? },
        (VLine { by: ab, y: ay }, VLine { by: bb, y: by }) if ab == bb => VLine { by: *ab, y: l(ay, by)? },
        (Curve { by: ab, x: ax, y: ay, c1: a1, c2: a2 }, Curve { by: bb, x: bx, y: by, c1: b1, c2: b2 }) if ab == bb => {
            let c2 = match (a2, b2) {
                (Some(p), Some(q)) => Some(lerp_control(p, q, t)?),
                (None, None) => None,
                _ => return None,
            };
            Curve { by: *ab, x: l(ax, bx)?, y: l(ay, by)?, c1: lerp_control(a1, b1, t)?, c2 }
        }
        (Smooth { by: ab, x: ax, y: ay, c: ac }, Smooth { by: bb, x: bx, y: by, c: bc }) if ab == bb => {
            let c = match (ac, bc) {
                (Some(p), Some(q)) => Some(lerp_control(p, q, t)?),
                (None, None) => None,
                _ => return None,
            };
            Smooth { by: *ab, x: l(ax, bx)?, y: l(ay, by)?, c }
        }
        (Arc { by: ab, x: ax, y: ay, rx: arx, ry: ary, cw: acw, large: al, rotation: ar }, Arc { by: bb, x: bx, y: by, rx: brx, ry: bry, cw: bcw, large: bl, rotation: br }) if ab == bb => {
            let ry = match (ary, bry) {
                (Some(p), Some(q)) => Some(l(p, q)?),
                (None, None) => None,
                _ => return None,
            };
            // Arc flags are set in between when either end sets them (as
            // engines blend them); outside, the nearer end's flags.
            let pick = |x: bool, y: bool| if t <= 0.0 { x } else if t >= 1.0 { y } else { x || y };
            Arc { by: *ab, x: l(ax, bx)?, y: l(ay, by)?, rx: l(arx, brx)?, ry, cw: pick(*acw, *bcw), large: pick(*al, *bl), rotation: lerp(*ar, *br, t) }
        }
        (Close, Close) => Close,
        _ => return None,
    })
}

/// Interpolate two shapes of the same kind (CSS Shapes 1 §4); `None`
/// when they do not interpolate (the animation is then discrete).
fn lerp_shape(a: &BasicShape, b: &BasicShape, t: f32) -> Option<BasicShape> {
    use BasicShape::*;
    let l = |x: &Length, y: &Length| lerp_lp(x, y, t);
    Some(match (a, b) {
        (Inset { insets: ai, radii: ar }, Inset { insets: bi, radii: br }) => {
            Inset { insets: [l(&ai[0], &bi[0])?, l(&ai[1], &bi[1])?, l(&ai[2], &bi[2])?, l(&ai[3], &bi[3])?], radii: lerp_radii(ar, br, t)? }
        }
        (Xywh { x: ax, y: ay, w: aw, h: ah, radii: ar }, Xywh { x: bx, y: by, w: bw, h: bh, radii: br }) => {
            Xywh { x: l(ax, bx)?, y: l(ay, by)?, w: l(aw, bw)?, h: l(ah, bh)?, radii: lerp_radii(ar, br, t)? }
        }
        (Rect { edges: ae, radii: ar }, Rect { edges: be, radii: br }) => {
            let e = |i: usize| if ae[i].is_auto() && be[i].is_auto() { Some(Length::Auto) } else { l(&ae[i], &be[i]) };
            Rect { edges: [e(0)?, e(1)?, e(2)?, e(3)?], radii: lerp_radii(ar, br, t)? }
        }
        (Circle { r: ar, at: aa }, Circle { r: br, at: ba }) => Circle { r: lerp_radius(ar, br, t)?, at: lerp_pair(aa, ba, t)? },
        (Ellipse { rx: ax, ry: ay, at: aa }, Ellipse { rx: bx, ry: by, at: ba }) => {
            Ellipse { rx: lerp_radius(ax, bx, t)?, ry: lerp_radius(ay, by, t)?, at: lerp_pair(aa, ba, t)? }
        }
        (Polygon { evenodd: ae, points: ap, round: ar }, Polygon { evenodd: be, points: bp, round: br }) if ae == be && ap.len() == bp.len() => {
            let points: Option<Vec<(Length, Length)>> = ap.iter().zip(bp).map(|(p, q)| lerp_pair(p, q, t)).collect();
            Polygon { evenodd: *ae, points: points?, round: lerp(*ar, *br, t).max(0.0) }
        }
        (Path { evenodd: ae, path: ap, .. }, Path { evenodd: be, path: bp, .. }) if ae == be && ap.len() == bp.len() => {
            let path: Option<Vec<rabbithole_gfx::PathSeg>> = ap.iter().zip(bp).map(|(p, q)| lerp_seg(p, q, t)).collect();
            Path { evenodd: *ae, path: path?, source: None }
        }
        (Shape { evenodd: ae, from: af, cmds: ac }, Shape { evenodd: be, from: bf, cmds: bc }) if ae == be && ac.len() == bc.len() => {
            let direct: Option<Vec<ShapeCommand>> = ac.iter().zip(bc).map(|(p, q)| lerp_command(p, q, t)).collect();
            let cmds = match direct {
                Some(c) => c,
                None => {
                    // CSS Shapes 2 §4.2.1: mismatched `by` / `to` (and
                    // `hline` / `vline` against `line`) interpolate in
                    // absolute form.
                    let (x, y) = (absolute_commands(*af, ac)?, absolute_commands(*bf, bc)?);
                    let (x, y) = unify_lines(x, *af, y, *bf)?;
                    x.iter().zip(&y).map(|(p, q)| lerp_command(p, q, t)).collect::<Option<Vec<_>>>()?
                }
            };
            Shape { evenodd: *ae, from: lerp_pair(af, bf, t)?, cmds }
        }
        // `path()` interpolates with `shape()` as its equivalent shape.
        // (Their commands must then agree as written, `by` with `by`.)
        (Path { .. }, Shape { .. }) | (Shape { .. }, Path { .. }) => {
            let (x, y) = if matches!(a, Path { .. }) { (path_as_shape(a)?, b.clone()) } else { (a.clone(), path_as_shape(b)?) };
            let (Shape { evenodd: ae, from: af, cmds: ac }, Shape { evenodd: be, from: bf, cmds: bc }) = (&x, &y) else { return None };
            if ae != be || ac.len() != bc.len() {
                return None;
            }
            let cmds = ac.iter().zip(bc).map(|(p, q)| lerp_command(p, q, t)).collect::<Option<Vec<_>>>()?;
            Shape { evenodd: *ae, from: (lerp_end(&af.0, &bf.0, t)?, lerp_end(&af.1, &bf.1, t)?), cmds }
        }
        _ => return None,
    })
}

fn add_lp(a: Length, b: Length) -> Option<Length> {
    let ((ax, ap), (bx, bp)) = (len_parts(&a)?, len_parts(&b)?);
    Some(if ap + bp == 0.0 { Length::Px(ax + bx) } else { Length::Calc(ax + bx, ap + bp) })
}

/// `shape()` commands with every end point made absolute (`to`).
fn absolute_commands(from: (Length, Length), cmds: &[ShapeCommand]) -> Option<Vec<ShapeCommand>> {
    use ShapeCommand::*;
    let (mut cx, mut cy) = from;
    let (mut sx, mut sy) = from;
    let mut out = Vec::with_capacity(cmds.len());
    for c in cmds {
        let end = |by: bool, x: Length, y: Length| -> Option<(Length, Length)> { if by { Some((add_lp(cx, x)?, add_lp(cy, y)?)) } else { Some((x, y)) } };
        let cmd = match c {
            Move { by, x, y } => {
                (cx, cy) = end(*by, *x, *y)?;
                (sx, sy) = (cx, cy);
                Move { by: false, x: cx, y: cy }
            }
            Line { by, x, y } => {
                (cx, cy) = end(*by, *x, *y)?;
                Line { by: false, x: cx, y: cy }
            }
            HLine { by, x } => {
                cx = if *by { add_lp(cx, *x)? } else { *x };
                HLine { by: false, x: cx }
            }
            VLine { by, y } => {
                cy = if *by { add_lp(cy, *y)? } else { *y };
                VLine { by: false, y: cy }
            }
            Arc { by, x, y, rx, ry, cw, large, rotation } => {
                (cx, cy) = end(*by, *x, *y)?;
                Arc { by: false, x: cx, y: cy, rx: *rx, ry: *ry, cw: *cw, large: *large, rotation: *rotation }
            }
            Close => {
                (cx, cy) = (sx, sy);
                Close
            }
            // Control points relative to the start of a `by` segment do
            // not survive the conversion: keep curves as they are.
            Curve { by: false, .. } | Smooth { by: false, .. } => c.clone(),
            _ => return None,
        };
        out.push(cmd);
    }
    Some(out)
}

/// Make `hline` / `vline` paired with `line` (absolute commands) a `line`.
fn unify_lines(mut a: Vec<ShapeCommand>, af: (Length, Length), mut b: Vec<ShapeCommand>, bf: (Length, Length)) -> Option<(Vec<ShapeCommand>, Vec<ShapeCommand>)> {
    use ShapeCommand::*;
    fn as_lines(cmds: &[ShapeCommand], from: (Length, Length)) -> Vec<Option<ShapeCommand>> {
        // The current point before each command.
        let mut cur: Option<(Length, Length)> = Some(from);
        let mut start = cur;
        let mut out = Vec::with_capacity(cmds.len());
        for c in cmds {
            let line = match (c, cur) {
                (HLine { x, .. }, Some((_, y))) => Some(Line { by: false, x: *x, y }),
                (VLine { y, .. }, Some((x, _))) => Some(Line { by: false, x, y: *y }),
                (Line { .. }, _) => Some(c.clone()),
                _ => None,
            };
            cur = match c {
                Move { x, y, .. } => {
                    start = Some((*x, *y));
                    start
                }
                Line { x, y, .. } | Arc { x, y, .. } | Curve { x, y, .. } | Smooth { x, y, .. } => Some((*x, *y)),
                HLine { x, .. } => cur.map(|(_, y)| (*x, y)),
                VLine { y, .. } => cur.map(|(x, _)| (x, *y)),
                Close => start,
            };
            out.push(line);
        }
        out
    }
    let (la, lb) = (as_lines(&a, af), as_lines(&b, bf));
    for i in 0..a.len() {
        if std::mem::discriminant(&a[i]) != std::mem::discriminant(&b[i]) {
            a[i] = la[i].clone()?;
            b[i] = lb[i].clone()?;
        }
    }
    Some((a, b))
}

/// The `shape()` equivalent of a `path()` (absolute px commands).
fn path_as_shape(p: &BasicShape) -> Option<BasicShape> {
    use rabbithole_gfx::PathSeg;
    use rabbithole_style::ControlAnchor;
    let BasicShape::Path { evenodd, path, source } = p else { return None };
    if let Some(shape) = source.as_deref().and_then(|d| path_data_as_shape(*evenodd, d)) {
        return Some(shape);
    }
    let px = |v: f32| Length::Px(v);
    let ctl = |q: rabbithole_gfx::Point| ControlPoint { x: px(q.x), y: px(q.y), anchor: ControlAnchor::Origin };
    let (first, rest) = path.split_first()?;
    let PathSeg::MoveTo(f) = first else { return None };
    let cmds = rest
        .iter()
        .map(|s| match *s {
            PathSeg::MoveTo(q) => ShapeCommand::Move { by: false, x: px(q.x), y: px(q.y) },
            PathSeg::LineTo(q) => ShapeCommand::Line { by: false, x: px(q.x), y: px(q.y) },
            PathSeg::QuadTo(c, q) => ShapeCommand::Curve { by: false, x: px(q.x), y: px(q.y), c1: ctl(c), c2: None },
            PathSeg::CubicTo(c1, c2, q) => ShapeCommand::Curve { by: false, x: px(q.x), y: px(q.y), c1: ctl(c1), c2: Some(ctl(c2)) },
            PathSeg::ArcTo { rx, ry, rotation, large_arc, sweep, to } => {
                ShapeCommand::Arc { by: false, x: px(to.x), y: px(to.y), rx: px(rx), ry: Some(px(ry)), cw: sweep, large: large_arc, rotation }
            }
            PathSeg::Close => ShapeCommand::Close,
        })
        .collect();
    Some(BasicShape::Shape { evenodd: *evenodd, from: (px(f.x), px(f.y)), cmds })
}

/// SVG path data as the equivalent `shape()`, keeping its relative and
/// horizontal / vertical commands (CSS Shapes 2 §4.2.1).
fn path_data_as_shape(evenodd: bool, d: &str) -> Option<BasicShape> {
    // Tokens: command letters and numbers (flags may be packed: "0,0" / "01").
    let bytes = d.as_bytes();
    let mut i = 0;
    let skip = |i: &mut usize| while *i < bytes.len() && (bytes[*i].is_ascii_whitespace() || bytes[*i] == b',') { *i += 1 };
    let number = |i: &mut usize| -> Option<f32> {
        skip(i);
        let start = *i;
        if *i < bytes.len() && (bytes[*i] == b'+' || bytes[*i] == b'-') { *i += 1; }
        let mut dot = false;
        while *i < bytes.len() && (bytes[*i].is_ascii_digit() || (bytes[*i] == b'.' && !dot)) {
            dot |= bytes[*i] == b'.';
            *i += 1;
        }
        if *i < bytes.len() && (bytes[*i] == b'e' || bytes[*i] == b'E') {
            *i += 1;
            if *i < bytes.len() && (bytes[*i] == b'+' || bytes[*i] == b'-') { *i += 1; }
            while *i < bytes.len() && bytes[*i].is_ascii_digit() { *i += 1; }
        }
        d.get(start..*i)?.parse().ok()
    };
    let flag = |i: &mut usize| -> Option<bool> {
        skip(i);
        let f = match bytes.get(*i)? { b'0' => false, b'1' => true, _ => return None };
        *i += 1;
        Some(f)
    };
    let px = Length::Px;
    let mut from = None;
    let mut cmds = Vec::new();
    let mut cmd = 0u8;
    loop {
        skip(&mut i);
        if i >= bytes.len() {
            break;
        }
        if bytes[i].is_ascii_alphabetic() {
            cmd = bytes[i];
            i += 1;
        } else if cmd == 0 {
            return None;
        }
        let by = cmd.is_ascii_lowercase();
        let anchor = if by { rabbithole_style::ControlAnchor::Start } else { rabbithole_style::ControlAnchor::Origin };
        let ctl = |x: f32, y: f32| ControlPoint { x: px(x), y: px(y), anchor };
        let c = match cmd.to_ascii_uppercase() {
            b'M' => {
                let (x, y) = (number(&mut i)?, number(&mut i)?);
                // Further pairs are lines.
                cmd = if by { b'l' } else { b'L' };
                if from.is_none() {
                    from = Some((px(x), px(y)));
                    continue;
                }
                ShapeCommand::Move { by, x: px(x), y: px(y) }
            }
            b'L' => ShapeCommand::Line { by, x: px(number(&mut i)?), y: px(number(&mut i)?) },
            b'H' => ShapeCommand::HLine { by, x: px(number(&mut i)?) },
            b'V' => ShapeCommand::VLine { by, y: px(number(&mut i)?) },
            b'C' => {
                let (x1, y1, x2, y2, x, y) = (number(&mut i)?, number(&mut i)?, number(&mut i)?, number(&mut i)?, number(&mut i)?, number(&mut i)?);
                ShapeCommand::Curve { by, x: px(x), y: px(y), c1: ctl(x1, y1), c2: Some(ctl(x2, y2)) }
            }
            b'Q' => {
                let (x1, y1, x, y) = (number(&mut i)?, number(&mut i)?, number(&mut i)?, number(&mut i)?);
                ShapeCommand::Curve { by, x: px(x), y: px(y), c1: ctl(x1, y1), c2: None }
            }
            b'S' => {
                let (x2, y2, x, y) = (number(&mut i)?, number(&mut i)?, number(&mut i)?, number(&mut i)?);
                ShapeCommand::Smooth { by, x: px(x), y: px(y), c: Some(ctl(x2, y2)) }
            }
            b'T' => ShapeCommand::Smooth { by, x: px(number(&mut i)?), y: px(number(&mut i)?), c: None },
            b'A' => {
                let (rx, ry, rotation) = (number(&mut i)?, number(&mut i)?, number(&mut i)?);
                let (large, cw) = (flag(&mut i)?, flag(&mut i)?);
                let (x, y) = (number(&mut i)?, number(&mut i)?);
                ShapeCommand::Arc { by, x: px(x), y: px(y), rx: px(rx), ry: Some(px(ry)), cw, large, rotation: rotation.to_radians() }
            }
            b'Z' => {
                cmd = 0;
                ShapeCommand::Close
            }
            _ => return None,
        };
        if from.is_none() {
            return None;
        }
        cmds.push(c);
    }
    Some(BasicShape::Shape { evenodd, from: from?, cmds })
}

fn lerp_clip(a: &ClipPath, b: &ClipPath, t: f32) -> Option<ClipPath> {
    match (a, b) {
        (ClipPath::Shape(x, bx), ClipPath::Shape(y, by)) if bx == by => Some(ClipPath::Shape(lerp_shape(x, y, t)?, *bx)),
        _ => None,
    }
}

/// Identity transform function of the same kind as `op`.
fn identity_of(op: &TransformOp) -> TransformOp {
    match op {
        TransformOp::Translate(..) => TransformOp::Translate(Length::Px(0.0), Length::Px(0.0)),
        TransformOp::Scale(..) => TransformOp::Scale(1.0, 1.0),
        TransformOp::Rotate(_) => TransformOp::Rotate(0.0),
        TransformOp::Skew(..) => TransformOp::Skew(0.0, 0.0),
        TransformOp::SkewX(_) => TransformOp::SkewX(0.0),
        TransformOp::SkewY(_) => TransformOp::SkewY(0.0),
        TransformOp::Matrix(_) => TransformOp::Matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
        TransformOp::Translate3d(..) => TransformOp::Translate3d(Length::Px(0.0), Length::Px(0.0), 0.0),
        TransformOp::Scale3d(..) => TransformOp::Scale3d(1.0, 1.0, 1.0),
        TransformOp::Rotate3d(x, y, z, _) => TransformOp::Rotate3d(*x, *y, *z, 0.0),
        TransformOp::Perspective(_) => TransformOp::Perspective(None),
        TransformOp::Matrix3d(_) => TransformOp::Matrix3d(Box::new(rabbithole_gfx::mat4::to_css(&rabbithole_gfx::mat4::IDENTITY4))),
    }
}

/// A rotation as (normalized axis, angle); a zero axis is about z.
fn rotation_of(op: &TransformOp) -> Option<([f64; 3], f64)> {
    let (x, y, z, a) = match op {
        TransformOp::Rotate(a) => (0.0, 0.0, 1.0, *a),
        TransformOp::Rotate3d(x, y, z, a) => (*x, *y, *z, *a),
        _ => return None,
    };
    let (x, y, z) = (x as f64, y as f64, z as f64);
    let len = (x * x + y * y + z * z).sqrt();
    if len == 0.0 {
        return Some(([0.0, 0.0, 1.0], a as f64));
    }
    Some(([x / len, y / len, z / len], a as f64))
}

/// Interpolate two rotations (CSS Transforms 2 §interpolation of
/// primitives): the angle when the axes agree, else the quaternions by
/// spherical linear interpolation.
fn lerp_rotation(a: &TransformOp, b: &TransformOp, t: f32) -> Option<TransformOp> {
    let (aa, ang_a) = rotation_of(a)?;
    let (ab, ang_b) = rotation_of(b)?;
    let same = (aa[0] - ab[0]).abs() < 1e-6 && (aa[1] - ab[1]).abs() < 1e-6 && (aa[2] - ab[2]).abs() < 1e-6;
    if same || ang_a == 0.0 || ang_b == 0.0 {
        let axis = if !same && ang_a == 0.0 { ab } else { aa };
        let ang = ang_a + (ang_b - ang_a) * t as f64;
        if let (TransformOp::Rotate(_), TransformOp::Rotate(_)) = (a, b) {
            return Some(TransformOp::Rotate(ang as f32));
        }
        return Some(TransformOp::Rotate3d(axis[0] as f32, axis[1] as f32, axis[2] as f32, ang as f32));
    }
    // The quaternions of the rotation matrices (whole turns vanish), as
    // matrix interpolation would find them.
    let q = |axis: [f64; 3], ang: f64| {
        let m = rabbithole_gfx::mat4::rotate(axis[0] as f32, axis[1] as f32, axis[2] as f32, ang as f32);
        rabbithole_gfx::mat4::decompose(&m).map_or([0.0, 0.0, 0.0, 1.0], |d| d.quaternion)
    };
    let r = rabbithole_gfx::mat4::slerp(q(aa, ang_a), q(ab, ang_b), t as f64);
    let w = r[3].clamp(-1.0, 1.0);
    let ang = 2.0 * w.acos();
    let s = (1.0 - w * w).sqrt();
    let axis = if s < 1e-9 { [0.0, 0.0, 1.0] } else { [r[0] / s, r[1] / s, r[2] / s] };
    Some(TransformOp::Rotate3d(axis[0] as f32, axis[1] as f32, axis[2] as f32, ang as f32))
}

fn lerp_op(a: &TransformOp, b: &TransformOp, t: f32) -> Option<TransformOp> {
    use TransformOp::*;
    Some(match (a, b) {
        (Translate(ax, ay), Translate(bx, by)) => Translate(lerp_lp(ax, bx, t)?, lerp_lp(ay, by, t)?),
        (Scale(ax, ay), Scale(bx, by)) => Scale(lerp(*ax, *bx, t), lerp(*ay, *by, t)),
        (Rotate(x), Rotate(y)) => Rotate(lerp(*x, *y, t)),
        (Skew(ax, ay), Skew(bx, by)) => Skew(lerp(*ax, *bx, t), lerp(*ay, *by, t)),
        (SkewX(x), SkewX(y)) => SkewX(lerp(*x, *y, t)),
        (SkewY(x), SkewY(y)) => SkewY(lerp(*x, *y, t)),
        (Matrix(m), Matrix(n)) => {
            let mut o = [0.0; 6];
            for i in 0..6 {
                o[i] = lerp(m[i], n[i], t);
            }
            Matrix(o)
        }
        (Translate(ax, ay) | Translate3d(ax, ay, _), Translate(bx, by) | Translate3d(bx, by, _)) => {
            let z = |o: &TransformOp| if let Translate3d(_, _, z) = o { *z } else { 0.0 };
            Translate3d(lerp_lp(ax, bx, t)?, lerp_lp(ay, by, t)?, lerp(z(a), z(b), t))
        }
        (Scale(ax, ay) | Scale3d(ax, ay, _), Scale(bx, by) | Scale3d(bx, by, _)) => {
            let z = |o: &TransformOp| if let Scale3d(_, _, z) = o { *z } else { 1.0 };
            Scale3d(lerp(*ax, *bx, t), lerp(*ay, *by, t), lerp(z(a), z(b), t))
        }
        (Rotate(_) | Rotate3d(..), Rotate(_) | Rotate3d(..)) => return lerp_rotation(a, b, t),
        (Perspective(x), Perspective(y)) => {
            // Interpolate the inverse distances (`none` is 0).
            let inv = |d: &Option<f32>| d.map_or(0.0, |d| 1.0 / d.max(1.0));
            let v = lerp(inv(x), inv(y), t);
            Perspective((v > 0.0).then(|| 1.0 / v))
        }
        _ => return None,
    })
}

/// The initial (identity) value of a filter function.
fn filter_identity(op: &FilterOp) -> FilterOp {
    match op {
        FilterOp::Blur(_) => FilterOp::Blur(0.0),
        FilterOp::Brightness(_) => FilterOp::Brightness(1.0),
        FilterOp::Contrast(_) => FilterOp::Contrast(1.0),
        FilterOp::Grayscale(_) => FilterOp::Grayscale(0.0),
        FilterOp::Sepia(_) => FilterOp::Sepia(0.0),
        FilterOp::Saturate(_) => FilterOp::Saturate(1.0),
        FilterOp::HueRotate(_) => FilterOp::HueRotate(0.0),
        FilterOp::Invert(_) => FilterOp::Invert(0.0),
        FilterOp::Opacity(_) => FilterOp::Opacity(1.0),
        FilterOp::DropShadow { color, current, .. } => FilterOp::DropShadow { x: 0.0, y: 0.0, blur: 0.0, color: Color { a: 0, ..*color }, current: *current },
        FilterOp::Url(id) => FilterOp::Url(id.clone()),
    }
}

/// A filter function's amount kept in its range (Filter Effects §5: the
/// result of interpolation and accumulation is clamped).
fn clamp_filter(op: FilterOp) -> FilterOp {
    use FilterOp::*;
    match op {
        Blur(v) => Blur(v.max(0.0)),
        Brightness(v) => Brightness(v.max(0.0)),
        Contrast(v) => Contrast(v.max(0.0)),
        Saturate(v) => Saturate(v.max(0.0)),
        Grayscale(v) => Grayscale(v.clamp(0.0, 1.0)),
        Sepia(v) => Sepia(v.clamp(0.0, 1.0)),
        Invert(v) => Invert(v.clamp(0.0, 1.0)),
        Opacity(v) => Opacity(v.clamp(0.0, 1.0)),
        DropShadow { x, y, blur, color, current } => DropShadow { x, y, blur: blur.max(0.0), color, current },
        other => other,
    }
}

fn lerp_filter(a: &FilterOp, b: &FilterOp, t: f32) -> Option<FilterOp> {
    use FilterOp::*;
    Some(match (a, b) {
        (Blur(x), Blur(y)) => Blur(lerp(*x, *y, t)),
        (Brightness(x), Brightness(y)) => Brightness(lerp(*x, *y, t)),
        (Contrast(x), Contrast(y)) => Contrast(lerp(*x, *y, t)),
        (Grayscale(x), Grayscale(y)) => Grayscale(lerp(*x, *y, t)),
        (Sepia(x), Sepia(y)) => Sepia(lerp(*x, *y, t)),
        (Saturate(x), Saturate(y)) => Saturate(lerp(*x, *y, t)),
        (HueRotate(x), HueRotate(y)) => HueRotate(lerp(*x, *y, t)),
        (Invert(x), Invert(y)) => Invert(lerp(*x, *y, t)),
        (Opacity(x), Opacity(y)) => Opacity(lerp(*x, *y, t)),
        (DropShadow { x: ax, y: ay, blur: ab, color: ac, current: cur_a }, DropShadow { x: bx, y: by, blur: bb, color: bc, current: cur_b }) => {
            // (Colors in premultiplied sRGB, as other colors.)
            let color = match interpolate_colors(&Val::C(*ac), &Val::C(*bc), t) {
                Val::C(c) => c,
                _ => *bc,
            };
            DropShadow { x: lerp(*ax, *bx, t), y: lerp(*ay, *by, t), blur: lerp(*ab, *bb, t), color, current: *cur_a || *cur_b }
        }
        _ => return None,
    })
}

/// Interpolate filter lists (Filter Effects §8): a missing list is the
/// identity of the other, and the shorter list is padded with the
/// identities of the longer one's remaining functions; the functions must
/// then agree pairwise.
fn lerp_filters(x: &[FilterOp], y: &[FilterOp], t: f32) -> Option<Vec<FilterOp>> {
    let n = x.len().max(y.len());
    (0..n).map(|i| {
        let p = x.get(i).cloned().unwrap_or_else(|| filter_identity(&y[i]));
        let q = y.get(i).cloned().unwrap_or_else(|| filter_identity(&x[i]));
        lerp_filter(&p, &q, t)
    }).collect()
}

/// Accumulate filter lists of the same functions (Filter Effects §8.3):
/// amounts add, those whose identity is 1 as `a + b - 1`.
fn accumulate_filters(x: &[FilterOp], y: &[FilterOp]) -> Option<Vec<FilterOp>> {
    use FilterOp::*;
    let n = x.len().max(y.len());
    (0..n).map(|i| {
        let p = x.get(i).cloned().unwrap_or_else(|| filter_identity(&y[i]));
        let q = y.get(i).cloned().unwrap_or_else(|| filter_identity(&x[i]));
        Some(match (p, q) {
            (Blur(a), Blur(b)) => Blur(a + b),
            (Brightness(a), Brightness(b)) => Brightness(a + b - 1.0),
            (Contrast(a), Contrast(b)) => Contrast(a + b - 1.0),
            (Saturate(a), Saturate(b)) => Saturate(a + b - 1.0),
            (Opacity(a), Opacity(b)) => Opacity(a + b - 1.0),
            (Grayscale(a), Grayscale(b)) => Grayscale(a + b),
            (Sepia(a), Sepia(b)) => Sepia(a + b),
            (Invert(a), Invert(b)) => Invert(a + b),
            (HueRotate(a), HueRotate(b)) => HueRotate(a + b),
            (DropShadow { x: ax, y: ay, blur: ab, color: ac, current: ca }, DropShadow { x: bx, y: by, blur: bb, color: bc, current: cb }) => {
                let ch = |p: u8, q: u8| (p as u16 + q as u16).min(255) as u8;
                DropShadow { x: ax + bx, y: ay + by, blur: ab + bb, color: Color { r: ch(ac.r, bc.r), g: ch(ac.g, bc.g), b: ch(ac.b, bc.b), a: ch(ac.a, bc.a) }, current: ca || cb }
            }
            _ => return None,
        })
    }).collect()
}

/// Interpolate two transform lists (CSS Transforms 2 §interpolation):
/// lists of the same functions pairwise (the shorter padded with
/// identities), anything else as decomposed 2D matrices.
fn lerp_transforms(x: &[TransformOp], y: &[TransformOp], t: f32) -> Option<Vec<TransformOp>> {
    let n = x.len().max(y.len());
    let pad = |l: &[TransformOp], other: &[TransformOp]| -> Vec<TransformOp> {
        let mut v = l.to_vec();
        v.extend(other[l.len().min(other.len())..].iter().map(identity_of));
        v
    };
    let (px, py) = (pad(x, y), pad(y, x));
    if px.len() == n && py.len() == n {
        let ops: Option<Vec<TransformOp>> = px.iter().zip(py.iter()).map(|(p, q)| lerp_op(p, q, t)).collect();
        if let Some(ops) = ops {
            return Some(ops);
        }
    }
    if !x.iter().chain(y.iter()).all(TransformOp::is_2d) {
        let ma = matrix3d_of(x)?;
        let mb = matrix3d_of(y)?;
        let m = rabbithole_gfx::mat4::interpolate(&ma, &mb, t)?;
        if rabbithole_gfx::mat4::is_2d(&m) {
            return Some(vec![TransformOp::Matrix(rabbithole_gfx::mat4::flatten_2d(&m))]);
        }
        return Some(vec![TransformOp::Matrix3d(Box::new(rabbithole_gfx::mat4::to_css(&m)))]);
    }
    let ma = matrix_of(x)?;
    let mb = matrix_of(y)?;
    Some(vec![TransformOp::Matrix(lerp_matrix(ma, mb, t))])
}

/// The 3D matrix of a transform list (None when it needs the box size).
fn matrix3d_of(ops: &[TransformOp]) -> Option<rabbithole_gfx::mat4::Mat4> {
    if ops.iter().any(|o| matches!(o, TransformOp::Translate(x, y) | TransformOp::Translate3d(x, y, _) if !matches!(x, Length::Px(_)) || !matches!(y, Length::Px(_)))) {
        return None;
    }
    Some(rabbithole_style::transform_matrix_3d(ops, 0.0, 0.0))
}

/// The 2D matrix of a transform list (None when it needs the box size).
fn matrix_of(ops: &[TransformOp]) -> Option<[f32; 6]> {
    if ops.iter().any(|o| matches!(o, TransformOp::Translate(x, y) if !matches!(x, Length::Px(_)) || !matches!(y, Length::Px(_)))) {
        return None;
    }
    Some(rabbithole_style::transform_matrix(ops, 0.0, 0.0, 0.0))
}

/// Decomposed 2D matrix: translate, scale, angle (degrees), 2x2 rest.
struct Decomposed2d {
    translate: [f64; 2],
    scale: [f64; 2],
    angle: f64,
    m: [f64; 4],
}

fn decompose_2d(m: [f32; 6]) -> Decomposed2d {
    let (mut r0x, mut r0y, mut r1x, mut r1y) = (m[0] as f64, m[1] as f64, m[2] as f64, m[3] as f64);
    let mut scale = [(r0x * r0x + r0y * r0y).sqrt(), (r1x * r1x + r1y * r1y).sqrt()];
    if r0x * r1y - r0y * r1x < 0.0 {
        if r0x < r1y {
            scale[0] = -scale[0];
        } else {
            scale[1] = -scale[1];
        }
    }
    if scale[0] != 0.0 {
        r0x /= scale[0];
        r0y /= scale[0];
    }
    if scale[1] != 0.0 {
        r1x /= scale[1];
        r1y /= scale[1];
    }
    let angle = r0y.atan2(r0x);
    if angle != 0.0 {
        let (sn, cs) = (-r0y, r0x);
        let (m11, m12, m21, m22) = (r0x, r0y, r1x, r1y);
        r0x = cs * m11 + sn * m21;
        r0y = cs * m12 + sn * m22;
        r1x = -sn * m11 + cs * m21;
        r1y = -sn * m12 + cs * m22;
    }
    Decomposed2d { translate: [m[4] as f64, m[5] as f64], scale, angle: angle.to_degrees(), m: [r0x, r0y, r1x, r1y] }
}

fn lerp_matrix(a: [f32; 6], b: [f32; 6], t: f32) -> [f32; 6] {
    let (mut da, mut db) = (decompose_2d(a), decompose_2d(b));
    if (da.scale[0] < 0.0 && db.scale[1] < 0.0) || (da.scale[1] < 0.0 && db.scale[0] < 0.0) {
        da.scale = [-da.scale[0], -da.scale[1]];
        da.angle += if da.angle < 0.0 { 180.0 } else { -180.0 };
    }
    // Don't rotate the long way around.
    if da.angle == 0.0 {
        da.angle = 360.0;
    }
    if db.angle == 0.0 {
        db.angle = 360.0;
    }
    if (da.angle - db.angle).abs() > 180.0 {
        if da.angle > db.angle {
            da.angle -= 360.0;
        } else {
            db.angle -= 360.0;
        }
    }
    let t = t as f64;
    let l = |x: f64, y: f64| x + (y - x) * t;
    let tr = [l(da.translate[0], db.translate[0]), l(da.translate[1], db.translate[1])];
    let sc = [l(da.scale[0], db.scale[0]), l(da.scale[1], db.scale[1])];
    let angle = l(da.angle, db.angle).to_radians();
    let mm = [l(da.m[0], db.m[0]), l(da.m[1], db.m[1]), l(da.m[2], db.m[2]), l(da.m[3], db.m[3])];
    // Recompose: rotate × m, then scale the rows.
    let (c, s) = (angle.cos(), angle.sin());
    let r0x = c * mm[0] + s * mm[2];
    let r0y = c * mm[1] + s * mm[3];
    let r1x = -s * mm[0] + c * mm[2];
    let r1y = -s * mm[1] + c * mm[3];
    [(r0x * sc[0]) as f32, (r0y * sc[0]) as f32, (r1x * sc[1]) as f32, (r1y * sc[1]) as f32, tr[0] as f32, tr[1] as f32]
}

/// CSS Color 4 §12.1: legacy sRGB colors interpolate in premultiplied
/// sRGB; once either is not legacy, in Oklab, and the result keeps its
/// Oklab components.
/// Shadow lists interpolate pairwise, the shorter one padded with
/// transparent zero shadows of the other's kind (CSS Backgrounds 3 §7.3);
/// inset and outset shadows do not interpolate together.
fn lerp_shadows(a: &[rabbithole_style::Shadow], b: &[rabbithole_style::Shadow], t: f32) -> Option<Vec<rabbithole_style::Shadow>> {
    let blank = |s: &rabbithole_style::Shadow| rabbithole_style::Shadow { x: 0.0, y: 0.0, blur: 0.0, spread: 0.0, color: rabbithole_gfx::Color::TRANSPARENT, inset: s.inset, wide: false };
    let n = a.len().max(b.len());
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let p = a.get(i).copied().unwrap_or_else(|| blank(&b[i]));
        let q = b.get(i).copied().unwrap_or_else(|| blank(&a[i]));
        if p.inset != q.inset {
            return None;
        }
        // (Colors in Oklab when either is not a legacy color.)
        if p.wide || q.wide {
            let abs = |c: rabbithole_gfx::Color| Val::Cw(rabbithole_style::color_model::Abs::from_gfx(c));
            let color = match interpolate_colors(&abs(p.color), &abs(q.color), t) {
                Val::Cw(c) => c.to_gfx(),
                Val::C(c) => c,
                _ => q.color,
            };
            out.push(rabbithole_style::Shadow { x: lerp(p.x, q.x, t), y: lerp(p.y, q.y, t), blur: lerp(p.blur, q.blur, t).max(0.0), spread: lerp(p.spread, q.spread, t), color, inset: p.inset, wide: true });
            continue;
        }
        // (Colors in premultiplied sRGB.)
        let pa = p.color.a as f32 / 255.0;
        let qa = q.color.a as f32 / 255.0;
        let alpha = lerp(pa, qa, t).clamp(0.0, 1.0);
        let ch = |x: u8, y: u8| if alpha <= 0.0 { 0 } else { ((lerp(x as f32 * pa, y as f32 * qa, t) / alpha).round().clamp(0.0, 255.0)) as u8 };
        out.push(rabbithole_style::Shadow {
            x: lerp(p.x, q.x, t),
            y: lerp(p.y, q.y, t),
            blur: lerp(p.blur, q.blur, t).max(0.0),
            spread: lerp(p.spread, q.spread, t),
            color: rabbithole_gfx::Color { r: ch(p.color.r, q.color.r), g: ch(p.color.g, q.color.g), b: ch(p.color.b, q.color.b), a: (alpha * 255.0).round().clamp(0.0, 255.0) as u8 },
            inset: p.inset,
            wide: false,
        });
    }
    Some(out)
}

fn interpolate_colors(a: &Val, b: &Val, t: f32) -> Val {
    use rabbithole_style::color_model::{interpolate, Abs, Space};
    let abs = |v: &Val| match v {
        Val::Cw(c) => (*c, true),
        Val::C(c) => (Abs::from_gfx(*c), false),
        _ => (Abs::from_gfx(Color::TRANSPARENT), false),
    };
    if let (Val::C(p), Val::C(q)) = (a, b) {
        // Premultiplied, in byte units as engines do.
        let (pa, qa) = (f32::from(p.a) / 255.0, f32::from(q.a) / 255.0);
        let alpha = lerp(pa, qa, t).clamp(0.0, 1.0);
        let ch = |x: u8, y: u8| {
            let v = lerp(f32::from(x) * pa, f32::from(y) * qa, t);
            (if alpha > 0.0 { v / alpha } else { 0.0 }).round().clamp(0.0, 255.0) as u8
        };
        return Val::C(Color { r: ch(p.r, q.r), g: ch(p.g, q.g), b: ch(p.b, q.b), a: (alpha * 255.0).round() as u8 });
    }
    let ((x, _), (y, _)) = (abs(a), abs(b));
    let t = f64::from(t);
    let mut mixed = interpolate(&x.convert(Space::Oklab), &y.convert(Space::Oklab), t, rabbithole_style::HueMethod::Shorter);
    mixed.c[0] = mixed.c[0].clamp(0.0, 1.0);
    Val::Cw(mixed)
}

/// A length-percentage clamped at zero.
fn clamp_lp(l: Length) -> Length {
    match l {
        Length::Px(v) => Length::Px(v.max(0.0)),
        Length::Percent(v) => Length::Percent(v.max(0.0)),
        l => l,
    }
}

/// Border image slices interpolate side by side when each side keeps its
/// type (number or percentage).
fn lerp_slices(a: &[Length; 4], b: &[Length; 4], t: f32) -> Option<[Length; 4]> {
    let mut out = *a;
    for i in 0..4 {
        out[i] = match (a[i], b[i]) {
            (Length::Px(x), Length::Px(y)) => Length::Px(lerp(x, y, t)),
            (Length::Percent(x), Length::Percent(y)) => Length::Percent(lerp(x, y, t)),
            _ => return None,
        };
    }
    Some(out)
}

/// Border image widths / outsets interpolate side by side: numbers with
/// numbers, length-percentages with length-percentages, `auto` with
/// `auto` (unchanged).
fn lerp_widths(a: &[BorderImageWidth; 4], b: &[BorderImageWidth; 4], t: f32) -> Option<[BorderImageWidth; 4]> {
    let mut out = *a;
    for i in 0..4 {
        out[i] = match (a[i], b[i]) {
            (BorderImageWidth::Number(x), BorderImageWidth::Number(y)) => BorderImageWidth::Number(lerp(x, y, t)),
            (BorderImageWidth::Length(x), BorderImageWidth::Length(y)) => BorderImageWidth::Length(lerp_lp(&x, &y, t)?),
            (BorderImageWidth::Auto, BorderImageWidth::Auto) => BorderImageWidth::Auto,
            _ => return None,
        };
    }
    Some(out)
}

fn interpolate(a: &Val, b: &Val, t: f32) -> Val {
    let discrete = || if t < 0.5 { a.clone() } else { b.clone() };
    if matches!(a, Val::Csum(_)) || matches!(b, Val::Csum(_)) {
        return match (premultiplied(a), premultiplied(b)) {
            (Some(x), Some(y)) => Val::Csum([lerp(x[0], y[0], t), lerp(x[1], y[1], t), lerp(x[2], y[2], t), lerp(x[3], y[3], t)]),
            _ => resolve_sum(discrete()),
        };
    }
    match (a, b) {
        (Val::GapW(_), Val::GapW(_) | Val::F(_)) | (Val::F(_), Val::GapW(_)) => match (gap_widths(a), gap_widths(b)) {
            (Some(x), Some(y)) => combine_gap_lists(&x, &y, |p, q| Some(snap_gap_width(lerp(*p, *q, t)))).map(Val::GapW).unwrap_or_else(discrete),
            _ => discrete(),
        },
        (Val::GapC(_), Val::GapC(_) | Val::C(_) | Val::Cw(_)) | (Val::C(_) | Val::Cw(_), Val::GapC(_)) => match (gap_color_list(a), gap_color_list(b)) {
            (Some(x), Some(y)) => combine_gap_lists(&x, &y, |p, q| match interpolate_colors(&Val::C(*p), &Val::C(*q), t) {
                Val::C(c) => Some(c),
                Val::Cw(c) => Some(c.to_gfx()),
                _ => None,
            }).map(Val::GapC).unwrap_or_else(discrete),
            _ => discrete(),
        },
        (Val::Inset(rabbithole_style::GapInset::Len(x)), Val::Inset(rabbithole_style::GapInset::Len(y))) => {
            lerp_lp(x, y, t).map(|l| Val::Inset(rabbithole_style::GapInset::Len(l))).unwrap_or_else(discrete)
        }
        (Val::Ray(x, bx), Val::Ray(y, by)) => lerp_ray(x, y, t).filter(|_| bx == by).map(|r| Val::Ray(r, *bx)).unwrap_or_else(discrete),
        (Val::Tracks(x), Val::Tracks(y)) => GridOperation::Interpolate(t).tracks(x, y).map(Val::Tracks).unwrap_or_else(discrete),
        // Lengths with the same `auto` flag interpolate (never below 0).
        (Val::Cis(Some(x), a), Val::Cis(Some(y), b)) if a == b => Val::Cis(Some(lerp(*x, *y, t).max(0.0)), *a),
        // Finite tolerances interpolate as non-negative lengths.
        (Val::Tolerance(Some(x)), Val::Tolerance(Some(y))) if !matches!(x, Length::Px(v) if v.is_infinite()) && !matches!(y, Length::Px(v) if v.is_infinite()) => {
            match lerp_lp(x, y, t) {
                Some(Length::Px(v)) => Val::Tolerance(Some(Length::Px(v.max(0.0)))),
                Some(Length::Percent(v)) => Val::Tolerance(Some(Length::Percent(v.max(0.0)))),
                Some(l) => Val::Tolerance(Some(l)),
                None => discrete(),
            }
        }
        (Val::MotionPosition(MotionPosition::Coordinates(x,y)), Val::MotionPosition(MotionPosition::Coordinates(u,v))) =>
            lerp_pair(&(*x,*y),&(*u,*v),t).map(|(x,y)| Val::MotionPosition(MotionPosition::Coordinates(x,y))).unwrap_or_else(discrete),
        (Val::MotionRotation(a), Val::MotionRotation(b)) if a.follows_path == b.follows_path =>
            Val::MotionRotation(MotionRotation { follows_path: a.follows_path, degrees: lerp(a.degrees,b.degrees,t) }),
        (Val::F(x), Val::F(y)) => Val::F(lerp(*x, *y, t)),
        // Integers round to the nearest, halves towards positive infinity.
        (Val::Int(Some(x)), Val::Int(Some(y))) => Val::Int(Some((lerp(*x as f32, *y as f32, t) + 0.5).floor() as i32)),
        (Val::LineHeight(Some(x), None), Val::LineHeight(Some(y), None)) => Val::LineHeight(Some(lerp(*x, *y, t).max(0.0)), None),
        (Val::LineHeight(_, Some(x)), Val::LineHeight(_, Some(y))) => Val::LineHeight(None, Some(lerp(*x, *y, t).max(0.0))),
        (Val::VerticalAlign(rabbithole_style::VerticalAlign::Length(x)), Val::VerticalAlign(rabbithole_style::VerticalAlign::Length(y))) => {
            Val::VerticalAlign(rabbithole_style::VerticalAlign::Length(lerp(*x, *y, t)))
        }
        (Val::Radius(x), Val::Radius(y)) => lerp_pair(x, y, t).map(Val::Radius).unwrap_or_else(discrete),
        (Val::Pair(x), Val::Pair(y)) => lerp_pair(x, y, t).map(Val::Pair).unwrap_or_else(discrete),
        (Val::Basis(x, false), Val::Basis(y, false)) => lerp_lp(x, y, t).map(|l| Val::Basis(l, false)).unwrap_or_else(discrete),
        (Val::OptColor(Some(x)), Val::OptColor(Some(y))) => match interpolate_colors(&Val::C(*x), &Val::C(*y), t) {
            Val::C(c) => Val::OptColor(Some(c)),
            Val::Cw(c) => Val::OptColor(Some(c.to_gfx())),
            _ => discrete(),
        },
        (Val::Adjust(Some((m, Some(x)))), Val::Adjust(Some((n, Some(y))))) if m == n => Val::Adjust(Some((*m, Some(lerp(*x, *y, t))))),
        (Val::Axes(x), Val::Axes(y)) => zip_axes(x, y, |p, q| lerp(p, q, t)).map(Val::Axes).unwrap_or_else(discrete),
        (Val::Origin(x, xz), Val::Origin(y, yz)) => lerp_pair(x, y, t).map(|p| Val::Origin(p, lerp(*xz, *yz, t))).unwrap_or_else(discrete),
        (Val::Tab(x, f), Val::Tab(y, g)) if f == g => Val::Tab(lerp(*x, *y, t).max(0.0), *f),
        (Val::Sh(x), Val::Sh(y)) => lerp_shadows(x, y, t).map(Val::Sh).unwrap_or_else(discrete),
        (Val::Slice(x, f), Val::Slice(y, g)) if f == g => lerp_slices(x, y, t).map(|v| Val::Slice(v, *f)).unwrap_or_else(discrete),
        (Val::Biw(x), Val::Biw(y)) => lerp_widths(x, y, t).map(Val::Biw).unwrap_or_else(discrete),
        (Val::Svg(x), Val::Svg(y)) => lerp_svg(x, y, t).map(Val::Svg).unwrap_or_else(discrete),
        (Val::Positions(x), Val::Positions(y)) => lerp_positions(x, y, t).map(Val::Positions).unwrap_or_else(discrete),
        (Val::Sizes(x), Val::Sizes(y)) => zip_lists(x, y, |p, q| lerp_bg_size(p, q, t)).map(Val::Sizes).unwrap_or_else(discrete),
        // (Oblique angles interpolate, `normal` as 0deg; `italic` is discrete.)
        (Val::FontStyle(k, a), Val::FontStyle(l, b)) if *k != 1 && *l != 1 => {
            if t == 0.0 { a_val(a, k) } else if t == 1.0 { a_val(b, l) } else { Val::FontStyle(3, lerp(*a, *b, t)) }
        }
        (Val::Chars(x), Val::Chars(y)) => {
            // (Integers interpolate; `auto` only with `auto`.)
            let auto = rabbithole_style::HYPHENATE_AUTO;
            if (0..3).any(|i| (x[i] == auto) != (y[i] == auto)) {
                discrete()
            } else {
                Val::Chars([0, 1, 2].map(|i| if x[i] == auto { auto } else { (lerp(x[i] as f32, y[i] as f32, t) + 0.5).floor() as i32 }))
            }
        }
        // Integers interpolate rounded to the nearest (CSS Values 4 §3.1).
        (Val::Count(Some(x)), Val::Count(Some(y))) => Val::Count(Some((lerp(*x as f32, *y as f32, t) + 0.5 + 1e-4).floor().max(1.0) as u32)),
        (Val::OptPx(Some(x)), Val::OptPx(Some(y))) => Val::OptPx(Some(lerp(*x, *y, t).max(0.0))),
        (Val::C(_) | Val::Cw(_), Val::C(_) | Val::Cw(_)) => interpolate_colors(a, b, t),
        (Val::L(x), Val::L(y)) => lerp_lp(x, y, t).map(Val::L).unwrap_or_else(discrete),
        (Val::Indent(x, f), Val::Indent(y, g)) if f == g => lerp_lp(x, y, t).map(|l| Val::Indent(l, *f)).unwrap_or_else(discrete),
        (Val::T(x), Val::T(y)) => lerp_transforms(x, y, t).map(Val::T).unwrap_or_else(discrete),
        (Val::Fl(x), Val::Fl(y)) => lerp_filters(x, y, t).map(Val::Fl).unwrap_or_else(discrete),
        (Val::Cp(Some(x), a_at), Val::Cp(Some(y), b_at)) => match lerp_clip(x, y, t) {
            Some(c) => Val::Cp(Some(std::sync::Arc::new(c)), *a_at || *b_at),
            None => discrete(),
        },
        (Val::V(x, xc), Val::V(y, yc)) => {
            // Visible in between when either end is visible; `hidden` and
            // `collapse` otherwise swap discretely.
            if t <= 0.0 {
                Val::V(*x, *xc)
            } else if t >= 1.0 {
                Val::V(*y, *yc)
            } else if *x == Visibility::Visible || *y == Visibility::Visible {
                Val::V(Visibility::Visible, false)
            } else if t < 0.5 {
                Val::V(*x, *xc)
            } else {
                Val::V(*y, *yc)
            }
        }
        _ => discrete(),
    }
}

// ---------------------------------------------------------------- timing

#[derive(Debug, Clone, PartialEq)]
enum Easing {
    Linear,
    Bezier(f32, f32, f32, f32),
    /// steps(n, position): (n, jump at start, extra jumps: -1 for
    /// `jump-none`, 1 for `jump-both`).
    Steps(u32, bool, i8),
}

fn parse_easing(s: &str) -> Easing {
    let s = s.trim().to_ascii_lowercase();
    match s.as_str() {
        "linear" => return Easing::Linear,
        "ease" => return Easing::Bezier(0.25, 0.1, 0.25, 1.0),
        "ease-in" => return Easing::Bezier(0.42, 0.0, 1.0, 1.0),
        "ease-out" => return Easing::Bezier(0.0, 0.0, 0.58, 1.0),
        "ease-in-out" => return Easing::Bezier(0.42, 0.0, 0.58, 1.0),
        "step-start" => return Easing::Steps(1, true, 0),
        "step-end" => return Easing::Steps(1, false, 0),
        _ => {}
    }
    let args = |prefix: &str| -> Option<Vec<String>> {
        let inner = s.strip_prefix(prefix)?.strip_prefix('(')?.strip_suffix(')')?;
        Some(inner.split(',').map(|a| a.trim().to_string()).collect())
    };
    if let Some(a) = args("cubic-bezier") {
        let n: Vec<f32> = a.iter().filter_map(|x| x.parse().ok()).collect();
        if n.len() == 4 {
            return Easing::Bezier(n[0].clamp(0.0, 1.0), n[1], n[2].clamp(0.0, 1.0), n[3]);
        }
    }
    if let Some(a) = args("steps") {
        let n = a.first().and_then(|x| x.parse::<u32>().ok()).unwrap_or(1).max(1);
        let pos = a.get(1).map(|p| p.as_str()).unwrap_or("end");
        return match pos {
            "start" | "jump-start" => Easing::Steps(n, true, 0),
            "jump-both" => Easing::Steps(n, true, 1),
            "jump-none" if n >= 2 => Easing::Steps(n, false, -1),
            _ => Easing::Steps(n, false, 0),
        };
    }
    if s.starts_with("linear(") {
        // linear() stop lists are approximated by a straight line.
        return Easing::Linear;
    }
    Easing::Bezier(0.25, 0.1, 0.25, 1.0)
}

fn bezier64(p1: f64, p2: f64, t: f64) -> f64 {
    let u = 1.0 - t;
    3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t
}

fn ease(e: &Easing, x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    match *e {
        Easing::Linear => x,
        Easing::Steps(n, start, extra) => {
            let jumps = (n as i64 + extra as i64).max(1) as f32;
            let n = n as f32;
            let s = if start { (x * n).floor() + 1.0 } else { (x * n).floor() };
            (s.min(jumps) / jumps).clamp(0.0, 1.0)
        }
        Easing::Bezier(x1, y1, x2, y2) => {
            if x <= 0.0 || x >= 1.0 {
                return x;
            }
            // Solve bezier_x(t) = x (monotonic in t): Newton steps, then
            // bisection.
            let (x, x1, y1, x2, y2) = (x as f64, x1 as f64, y1 as f64, x2 as f64, y2 as f64);
            let bx = |t: f64| bezier64(x1, x2, t);
            let mut t = x;
            let mut solved = false;
            for _ in 0..8 {
                let e = bx(t) - x;
                if e.abs() < 1e-9 {
                    solved = true;
                    break;
                }
                let u = 1.0 - t;
                let d = 3.0 * u * u * x1 + 6.0 * u * t * (x2 - x1) + 3.0 * t * t * (1.0 - x2);
                if d.abs() < 1e-9 {
                    break;
                }
                t = (t - e / d).clamp(0.0, 1.0);
            }
            if !solved {
                let (mut lo, mut hi) = (0.0f64, 1.0f64);
                t = x;
                for _ in 0..60 {
                    let v = bx(t);
                    if (v - x).abs() < 1e-9 {
                        break;
                    }
                    if v < x {
                        lo = t;
                    } else {
                        hi = t;
                    }
                    t = (lo + hi) / 2.0;
                }
            }
            bezier64(y1, y2, t) as f32
        }
    }
}

// ---------------------------------------------------------------- state

/// Playback of a transition or animation, as a Web Animations animation:
/// start time (engine ms), hold time (local ms) and playback rate. CSS
/// starts it running; scripts may pause, seek, reverse or cancel it
/// through its `CSSAnimation` / `CSSTransition` object.
#[derive(Debug, Clone, PartialEq)]
struct Clock {
    start: Option<f64>,
    hold: Option<f64>,
    rate: f64,
    /// A script controls the playback: `animation-play-state` no longer
    /// applies.
    api: bool,
    /// Just created: held at 0 until the next animation frame starts it
    /// (as a pending Web Animations play).
    pending: bool,
}

impl Clock {
    fn pending() -> Clock {
        Clock { start: None, hold: Some(0.0), rate: 1.0, api: false, pending: true }
    }

    /// Local time (ms since the start), None when idle (cancelled).
    fn local(&self, now: f64) -> Option<f64> {
        self.hold.or_else(|| self.start.map(|s| (now - s) * self.rate))
    }

    fn idle(&self) -> bool {
        self.start.is_none() && self.hold.is_none()
    }
}

#[derive(Debug, Clone)]
struct Transition {
    id: u64,
    node: NodeId,
    prop: Prop,
    from: Val,
    to: Val,
    clock: Clock,
    /// Style change (restyle) that created it (composite order).
    generation: u64,
    delay: f64,
    duration: f64,
    easing: Easing,
    timing: String,
    started: bool,
}

impl Transition {
    fn value_at(&self, now: f64) -> Val {
        let local = self.clock.local(now).unwrap_or(0.0);
        let t = ((local - self.delay) / self.duration.max(1e-9)).clamp(0.0, 1.0) as f32;
        interpolate(&self.from, &self.to, ease(&self.easing, t))
    }
}

#[derive(Debug, Clone)]
struct Keyframe {
    composite: Option<Composite>,
    offset: f32,
    values: Vec<(Prop, Val)>,
}

#[derive(Debug, Clone)]
struct Animation {
    id: u64,
    node: NodeId,
    name: String,
    name_scope: Option<NodeId>,
    frames: Vec<Keyframe>,
    animates_transform: bool,
    clock: Clock,
    /// Position in the element's `animation-name` list.
    index: usize,
    timing: String,
    delay: f64,
    duration: f64,
    /// None = infinite
    iterations: Option<f64>,
    direction: String,
    fill: String,
    easing: Easing,
    started: bool,
    iteration: i64,
    finished: bool,
}

impl Animation {
    fn active_duration(&self) -> f64 {
        self.iterations.map_or(f64::INFINITY, |n| self.duration * n)
    }

    fn keeps_transform_context(&self, now: f64) -> bool {
        self.animates_transform && self.clock.local(now).is_some_and(|local| {
            let finished = if self.clock.rate < 0.0 {
                local <= 0.0
            } else {
                self.clock.rate > 0.0 && local >= (self.delay + self.active_duration()).max(0.0)
            };
            !finished || matches!(self.fill.as_str(), "forwards" | "both")
        })
    }

    /// Follow `animation-play-state` (unless a script took control).
    fn set_paused(&mut self, paused: bool, now: f64) {
        let c = &mut self.clock;
        if c.api {
            return;
        }
        if c.pending {
            // Paused before it started: stays held at 0.
            if paused {
                c.pending = false;
            }
            return;
        }
        match (paused, c.hold, c.start) {
            (true, None, Some(_)) => {
                c.hold = c.local(now);
                c.start = None;
            }
            (false, Some(h), None) => {
                c.start = Some(now - h / c.rate);
                c.hold = None;
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone)]
struct QueuedEvent {
    node: NodeId,
    ty: &'static str,
    name: String,
    elapsed: f32,
    transition: bool,
}

/// Running transitions and animations of one page.
#[derive(Debug, Default)]
pub struct AnimationState {
    transitions: Vec<Transition>,
    animations: Vec<Animation>,
    /// Base (un-animated) style of elements with effects.
    base: HashMap<NodeId, Rc<ComputedStyle>>,
    events: Vec<QueuedEvent>,
    /// Engine time (ms) of the next frame needed.
    next_due: Option<f64>,
    /// Elements whose computed style declares transitions: their styles
    /// are snapshotted before a restyle so a full restyle (which reports
    /// no per-element changes) can still start transitions.
    pub(crate) with_transitions: std::collections::HashSet<NodeId>,
    /// Effects of script animations (Web Animations), shared with the
    /// page's script host once a script animates something.
    pub(crate) script: Option<rabbithole_script::WebAnimations>,
    /// Registry generation last applied.
    script_gen: u64,
    /// Elements with script effects in effect (as last applied).
    script_nodes: std::collections::HashSet<NodeId>,
    /// Keyframes of script effects resolved against their element's style.
    script_frames: HashMap<u64, ScriptFrames>,
    /// Indices of the registry's effects in effect, per element, valid
    /// for registry generation `script_index_gen`.
    script_index: HashMap<NodeId, Vec<usize>>,
    script_index_gen: u64,
    /// A compositor moves and fades promotable elements by itself: their
    /// display lists keep a stable shape (see
    /// [`rabbithole_layout::display_list::build_promoting`]). Off by default.
    pub promote_layers: bool,
    /// Last id given to a transition or animation.
    next_id: u64,
    /// Style changes seen (transition generations).
    generation: u64,
    /// Transitions / animations that ran to their end and were dropped
    /// (their script objects report them finished).
    ended: std::collections::HashSet<u64>,
}

/// A script effect's keyframes as computed values.
#[derive(Debug)]
struct ScriptFrames {
    version: u64,
    /// Style the values were computed from (pointer identity).
    base: usize,
    /// The parent's style they inherit from (pointer identity).
    parent: usize,
    frames: Vec<ScriptKeyframe>,
}

#[derive(Debug)]
struct ScriptKeyframe {
    offset: f32,
    easing: Easing,
    /// None = the effect's composite operation.
    composite: Option<Composite>,
    values: Vec<(Prop, Val)>,
}

impl AnimationState {
    /// When the page needs the next animation frame (engine ms).
    pub fn next_due(&self) -> Option<f64> {
        if self.active() {
            self.next_due.or(Some(0.0))
        } else {
            None
        }
    }

    /// Anything running (or events to deliver)?
    pub fn active(&self) -> bool {
        !self.transitions.is_empty() || self.animations.iter().any(|a| !a.finished) || !self.events.is_empty()
    }

    /// No effects and no element with a transition or animation seen.
    pub fn is_idle(&self) -> bool {
        self.transitions.is_empty() && self.animations.is_empty() && self.base.is_empty() && self.events.is_empty() && self.with_transitions.is_empty() && self.script_nodes.is_empty()
    }

    /// Current (base) styles of the elements with transitions, before a
    /// restyle.
    pub(crate) fn snapshot(&self, styles: &rabbithole_style::StyledTree) -> Vec<(NodeId, Rc<ComputedStyle>)> {
        self.with_transitions.iter().filter_map(|n| self.base.get(n).cloned().or_else(|| styles.get(*n).cloned()).map(|s| (*n, s))).collect()
    }

    /// The style of `node` without animation effects, when it has any.
    pub(crate) fn base_style(&self, node: NodeId) -> Option<Rc<ComputedStyle>> {
        self.base.get(&node).cloned()
    }

    /// Elements whose running effects change only `transform`, `translate`,
    /// `rotate`, `scale` or `opacity`, at most [`Self::MAX_PROMOTED`] of them.
    /// Script (Web Animations) effects are never included.
    pub(crate) fn compositor_nodes(&self) -> std::collections::HashSet<NodeId> {
        let cheap = |p: &Prop| matches!(p, Prop::Opacity | Prop::Transform | Prop::Translate | Prop::Rotate | Prop::Scale);
        let mut ok: HashMap<NodeId, bool> = HashMap::new();
        for t in &self.transitions {
            let e = ok.entry(t.node).or_insert(true);
            *e &= cheap(&t.prop);
        }
        for a in self.animations.iter().filter(|a| !a.finished) {
            let e = ok.entry(a.node).or_insert(true);
            *e &= a.frames.iter().all(|f| f.values.iter().all(|(p, _)| cheap(p)));
        }
        for n in &self.script_nodes {
            ok.insert(*n, false);
        }
        let mut nodes: Vec<NodeId> = ok.into_iter().filter(|(_, v)| *v).map(|(n, _)| n).collect();
        nodes.sort_unstable();
        nodes.truncate(Self::MAX_PROMOTED);
        nodes.into_iter().collect()
    }

    /// Most elements promoted to layers at once (each costs a layer).
    pub const MAX_PROMOTED: usize = 6;

    pub(crate) fn has_effects(&self, node: NodeId) -> bool {
        self.transitions.iter().any(|t| t.node == node) || self.animations.iter().any(|a| a.node == node) || self.script_nodes.contains(&node)
    }
}

/// One style change seen by a restyle: (element, before, after).
pub(crate) type Change = (NodeId, Option<Rc<ComputedStyle>>, Option<Rc<ComputedStyle>>);

fn now_ms(engine: &Engine) -> f64 {
    engine.start.elapsed().as_secs_f64() * 1000.0
}

/// The transition entry (duration s, delay s, easing) covering `p`.
/// The transition of the property at index `i` of [`ALL`], if any.
fn transition_for(style: &ComputedStyle, i: usize) -> Option<&rabbithole_style::Transition> {
    style.transitions.iter().rev().find(|t| covered_props(&t.property)[i])
}

rabbithole_tls::thread_local! {
    /// Which properties of [`ALL`] each `transition-property` name covers.
    static COVERED: std::cell::RefCell<HashMap<String, Rc<[bool]>>> = std::cell::RefCell::new(HashMap::new());
}

/// Which properties (by index in [`ALL`]) the `transition-property` name
/// covers.
fn covered_props(name: &str) -> Rc<[bool]> {
    COVERED.with(|c| {
        if let Some(v) = c.borrow().get(name) {
            return v.clone();
        }
        let v: Rc<[bool]> = ALL.iter().map(|p| p.covered_by(name)).collect();
        let mut c = c.borrow_mut();
        if c.len() > 4096 {
            c.clear();
        }
        c.insert(name.to_string(), v.clone());
        v
    })
}

impl Engine {
    /// Start / cancel effects after a restyle. `changes` lists the
    /// elements whose computed style changed (incremental restyle);
    /// `full` means every style was recomputed from scratch.
    pub(crate) fn animations_after_style(&self, page: &mut Page, changes: Vec<Change>, full: bool) {
        if changes.is_empty() && !full && page.anim.base.is_empty() {
            return;
        }
        let now = now_ms(self);
        page.anim.generation += 1;
        let mut touched: Vec<NodeId> = Vec::new();
        if full {
            // Overlays were dropped: take the new styles as bases, and pick
            // up animations on elements styled for the first time. (Changed
            // elements are handled with the changes below.)
            let changed: std::collections::HashSet<NodeId> = changes.iter().map(|c| c.0).collect();
            let nodes: Vec<NodeId> = page.anim.base.keys().copied().filter(|n| !changed.contains(n)).collect();
            for n in nodes {
                match page.styles.get(n).cloned() {
                    Some(s) => {
                        page.anim.base.insert(n, s);
                    }
                    None => self.cancel_effects(page, n, false),
                }
                touched.push(n);
            }
            let count = page.styles.styles.len();
            page.anim.with_transitions.clear();
            for i in 0..count {
                let Some(Some(s)) = page.styles.styles.get(i) else { continue };
                if !s.transitions.is_empty() {
                    page.anim.with_transitions.insert(i);
                }
                if s.animations.is_empty() || changed.contains(&i) || s.display.is_none() {
                    continue;
                }
                let node: NodeId = i;
                let s = s.clone();
                let base = page.anim.base.get(&node).cloned().unwrap_or(s);
                self.sync_animations(page, node, None, &base, now);
                // The overlay is applied over the base style.
                if page.anim.has_effects(node) {
                    page.anim.base.entry(node).or_insert(base);
                }
                touched.push(node);
            }
        }
        for (node, old, new) in changes {
            match &new {
                Some(s) if !s.transitions.is_empty() => {
                    page.anim.with_transitions.insert(node);
                }
                _ => {
                    page.anim.with_transitions.remove(&node);
                }
            }
            // `display: none` (or no box) cancels transitions and animations.
            let new = match new {
                // (Unless `display` itself transitions: allow-discrete.)
                Some(s) if !s.display.is_none() || s.transitions.iter().any(|t| t.property.trim().eq_ignore_ascii_case("display")) => s,
                _ => {
                    if page.anim.has_effects(node) {
                        self.cancel_effects(page, node, true);
                    }
                    continue;
                }
            };
            let before = page.anim.base.get(&node).cloned().or(old.clone());
            // A recomputation that only dropped our overlay is not a change.
            if let Some(b) = &before {
                if Rc::ptr_eq(b, &new) || **b == *new {
                    if page.anim.has_effects(node) {
                        page.anim.base.insert(node, new);
                        touched.push(node);
                    }
                    continue;
                }
            }
            if let Some(before) = &before {
                if !new.transitions.is_empty() || page.anim.transitions.iter().any(|t| t.node == node) {
                    self.sync_transitions(page, node, before, &new, now);
                }
            }
            if !new.animations.is_empty() || page.anim.animations.iter().any(|a| a.node == node) {
                self.sync_animations(page, node, before.as_deref(), &new, now);
            }
            if page.anim.has_effects(node) {
                page.anim.base.insert(node, new);
                touched.push(node);
            } else {
                page.anim.base.remove(&node);
            }
        }
        for n in touched {
            self.apply_overlay(page, n, now);
        }
        if page.anim.active() {
            page.anim.next_due = Some(now);
        }
    }

    fn sync_transitions(&self, page: &mut Page, node: NodeId, before: &ComputedStyle, after: &ComputedStyle, now: f64) {
        let scripted = self.script_animated(page, node);
        // Only the transitioned properties and those with a running
        // transition on the node can start or cancel one.
        let mut wanted = vec![false; ALL.len()];
        for t in &after.transitions {
            for (w, c) in wanted.iter_mut().zip(covered_props(&t.property).iter()) {
                *w |= *c;
            }
        }
        for t in page.anim.transitions.iter().filter(|t| t.node == node) {
            if let Some(i) = ALL.iter().position(|q| *q == t.prop) {
                wanted[i] = true;
            }
        }
        // Discrete properties transition only with `allow-discrete`.
        let mut discrete: Vec<Prop> = page.anim.transitions.iter().filter(|t| t.node == node && matches!(t.prop, Prop::Discrete(_))).map(|t| t.prop).collect();
        for t in after.transitions.iter().filter(|t| t.allow_discrete) {
            if t.property.trim().eq_ignore_ascii_case("all") {
                discrete.extend(DISCRETE.iter().map(|n| Prop::Discrete(n)));
            } else {
                let mut declared = Vec::new();
                props_declared(&t.property, &mut declared);
                discrete.extend(declared.into_iter().filter(|p| matches!(p, Prop::Discrete(_))));
            }
        }
        let mut seen = Vec::with_capacity(discrete.len());
        discrete.retain(|p| if seen.contains(p) { false } else { seen.push(*p); true });
        // (`transition-property` names lowercased once, and only when a discrete
        // property needs them.)
        let names: Vec<String> = if discrete.is_empty() { Vec::new() } else { after.transitions.iter().map(|t| t.property.trim().to_ascii_lowercase()).collect() };
        let candidates = ALL.iter().copied().enumerate().filter(|(i, _)| wanted[*i]).map(|(i, p)| (Some(i), p)).chain(discrete.into_iter().map(|p| (None, p)));
        for (pi, p) in candidates {
            // A script animation overrides both the before- and the
            // after-change value: no transition.
            if scripted.contains(&p) {
                continue;
            }
            let running = page.anim.transitions.iter().position(|t| t.node == node && t.prop == p);
            let spec = match pi {
                Some(pi) => transition_for(after, pi),
                None => names.iter().rposition(|n| p.covered_by_lower(n)).map(|i| &after.transitions[i]),
            }
            .filter(|t| t.duration.max(0.0) + t.delay > 0.0);
            if running.is_none() && spec.is_none() { continue; }
            let to = get(after, p);
            let from = match running {
                Some(i) if !page.anim.transitions[i].clock.idle() => page.anim.transitions[i].value_at(now),
                _ => get_as(before, p, after.interpolate_size_keywords),
            };
            if let Some(i) = running {
                if page.anim.transitions[i].to == to {
                    continue; // still heading to the same value
                }
            }
            if let Some(i) = running {
                // Replaced or no longer transitioned: cancel.
                let t = page.anim.transitions.remove(i);
                page.anim.events.push(QueuedEvent { node, ty: "transitioncancel", name: p.name().into(), elapsed: ((t.clock.local(now).unwrap_or(0.0) - t.delay).max(0.0) / 1000.0) as f32, transition: true });
            }
            let Some(spec) = spec else { continue };
            if from == to {
                continue;
            }
            // Normally only interpolable pairs start a transition.
            if !spec.allow_discrete && !interpolable(&from, &to) {
                continue;
            }
            page.anim.events.push(QueuedEvent { node, ty: "transitionrun", name: p.name().into(), elapsed: 0.0, transition: true });
            page.anim.next_id += 1;
            page.anim.transitions.push(Transition {
                id: page.anim.next_id,
                node,
                prop: p,
                from,
                to,
                clock: Clock::pending(),
                generation: page.anim.generation,
                delay: spec.delay as f64 * 1000.0,
                duration: spec.duration as f64 * 1000.0,
                easing: parse_easing(&spec.timing),
                timing: spec.timing.clone(),
                started: false,
            });
        }
    }

    fn sync_animations(&self, page: &mut Page, node: NodeId, before: Option<&ComputedStyle>, after: &ComputedStyle, now: f64) {
        let _font_units = rabbithole_style::values::scope_unit_fonts(Some(page.fonts.clone()), rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
        let old_names: Vec<_> = before.map(|b| b.animations.iter().map(|a| (a.name.as_str(), a.name_scope)).collect()).unwrap_or_default();
        let mut i = 0;
        while i < page.anim.animations.len() {
            let a = &page.anim.animations[i];
            let present = a.node != node || after.animations.iter().any(|spec| {
                spec.name == a.name && (spec.name_scope == a.name_scope
                    || page.styles.keyframes_for(&page.doc, spec.name_scope, &spec.name).is_some())
            });
            if !present {
                let a = page.anim.animations.remove(i);
                if !a.finished {
                    page.anim.events.push(QueuedEvent { node, ty: "animationcancel", name: a.name, elapsed: 0.0, transition: false });
                }
            } else {
                i += 1;
            }
        }
        for (index, spec) in after.animations.iter().enumerate() {
            if spec.name.is_empty() || spec.name == "none" {
                continue;
            }
            let existing = page.anim.animations.iter().position(|a| a.node == node && a.name == spec.name);
            let name_scope = spec.name_scope;
            if let Some(a) = existing.map(|i| &mut page.anim.animations[i]).filter(|a| a.name_scope == name_scope) {
                a.set_paused(spec.paused, now);
                a.index = index;
                continue;
            }
            if existing.is_none() && old_names.contains(&(spec.name.as_str(), name_scope)) && page.anim.base.contains_key(&node) {
                continue;
            }
            let Some((definition_scope, raw)) = page.styles.keyframes_for(&page.doc, name_scope, &spec.name) else { continue };
            let parent = page.doc.parent(node).and_then(|p| page.styles.get(p).cloned()).unwrap_or_else(|| Rc::new(ComputedStyle::initial()));
            let viewport = (page.viewport.width, page.viewport.height);
            let root_fs = page.styles.root_font_size;
            let mut frames: Vec<Keyframe> = Vec::new();
            let mut animates_transform = false;
            for (offsets, decls) in raw {
                let decls = page.incr.style_engine().map_or_else(
                    || std::borrow::Cow::Borrowed(decls.as_slice()),
                    |style| style.resolve_keyframe_functions(&page.doc, &page.styles, node, definition_scope, decls),
                );
                let styled = rabbithole_style::cascade::apply_over(after, &parent, &decls, root_fs, viewport);
                let mut declared: Vec<Prop> = Vec::new();
                for d in decls.iter() {
                    props_declared(&d.name, &mut declared);
                }
                animates_transform |= declared.iter().any(|p| matches!(p, Prop::Transform | Prop::Translate | Prop::Rotate | Prop::Scale));
                let values: Vec<(Prop, Val)> = declared.into_iter().map(|p| (p, get_as(&styled, p, after.interpolate_size_keywords))).collect();
                for &o in offsets {
                    let composite = decls.iter().any(|d| !d.important && d.name == "animation-composition")
                        .then(|| styled.animation_composition.as_deref().and_then(|ops| ops.first().copied()))
                        .flatten();
                    frames.push(Keyframe { composite, offset: o.clamp(0.0, 1.0), values: values.clone() });
                }
            }
            frames.sort_by(|a, b| a.offset.partial_cmp(&b.offset).unwrap_or(std::cmp::Ordering::Equal));
            // A move into a shadow tree can change the matching keyframes
            // while the same animation name keeps its identity and time.
            let (id, clock, started, iteration, finished) = if let Some(i) = existing {
                let a = &mut page.anim.animations[i];
                a.set_paused(spec.paused, now);
                (a.id, a.clock.clone(), a.started, a.iteration, a.finished)
            } else {
                page.anim.next_id += 1;
                let mut clock = Clock::pending();
                if spec.paused {
                    clock.pending = false;
                }
                (page.anim.next_id, clock, false, 0, false)
            };
            let animation = Animation {
                id,
                node,
                name: spec.name.clone(),
                name_scope,
                frames,
                animates_transform,
                clock,
                index,
                timing: spec.timing.clone(),
                delay: spec.delay as f64 * 1000.0,
                duration: spec.duration as f64 * 1000.0,
                iterations: spec.iterations.map(|n| n as f64),
                direction: spec.direction.clone(),
                fill: spec.fill_mode.clone(),
                easing: parse_easing(&spec.timing),
                started,
                iteration,
                finished,
            };
            if let Some(i) = existing {
                page.anim.animations[i] = animation;
            } else {
                page.anim.animations.push(animation);
            }
        }
    }

    fn cancel_effects(&self, page: &mut Page, node: NodeId, events: bool) {
        let now = now_ms(self);
        let a = &mut page.anim;
        let mut ev = Vec::new();
        a.transitions.retain(|t| {
            if t.node == node {
                let elapsed = ((t.clock.local(now).unwrap_or(0.0) - t.delay).max(0.0) / 1000.0) as f32;
                ev.push(QueuedEvent { node, ty: "transitioncancel", name: t.prop.name().into(), elapsed, transition: true });
                false
            } else {
                true
            }
        });
        a.animations.retain(|x| {
            if x.node == node {
                if !x.finished {
                    ev.push(QueuedEvent { node, ty: "animationcancel", name: x.name.clone(), elapsed: 0.0, transition: false });
                }
                false
            } else {
                true
            }
        });
        a.base.remove(&node);
        if events {
            a.events.extend(ev);
        }
    }

    fn css_animation_style(&self, page: &Page, node: NodeId, base: &ComputedStyle, now: f64) -> ComputedStyle {
        let mut style = base.clone();
        for t in page.anim.transitions.iter().filter(|t| t.node == node && !t.clock.idle()) {
            set(&mut style, t.prop, &t.value_at(now));
        }
        // Composite order: position in `animation-name`.
        let mut anims: Vec<&Animation> = page.anim.animations.iter().filter(|a| a.node == node).collect();
        anims.sort_by_key(|a| a.index);
        for a in anims {
            // CSS Animations §2 applies the will-change stacking hint even
            // during the delay, when the transform has no sampled value.
            style.creates_stacking_context |= a.keeps_transform_context(now);
            for (p, v) in animation_values(a, &style, now) {
                // `!important` declarations override animations.
                if base.important.as_ref().is_some_and(|names| names.iter().any(|n| p.covered_by(n))) {
                    continue;
                }
                set(&mut style, p, &v);
            }
        }
        style
    }

    /// Write base + animated values into `page.styles` for `node`.
    fn apply_overlay(&self, page: &mut Page, node: NodeId, now: f64) {
        let Some(base) = page.anim.base.get(&node).cloned() else { return };
        let mut style = self.css_animation_style(page, node, &base, now);
        if page.anim.script_nodes.contains(&node) {
            self.apply_script_effects(page, node, &base, &mut style, None);
        }
        let changed = page.styles.get(node).map(|s| **s != style).unwrap_or(true);
        if changed {
            page.styles.any_position_area |= style.needs_anchor_layout();
            page.styles.any_motion_path |= style.has_motion_path();
            if let Some(slot) = page.styles.styles.get_mut(node) {
                *slot = Some(Rc::new(style));
                page.incr.style_patched(node);
            }
        }
    }

    /// Apply the script effects in effect on `node` (composite order up to
    /// `upto`) over `style` (the base style with CSS effects applied).
    fn apply_script_effects(&self, page: &mut Page, node: NodeId, base: &Rc<ComputedStyle>, style: &mut ComputedStyle, upto: Option<u64>) {
        let Some(reg) = page.anim.script.clone() else { return };
        let reg = reg.borrow();
        let base_key = Rc::as_ptr(base) as usize;
        let parent_key = page.doc.parent(node).and_then(|p| page.styles.get(p)).map_or(0, |s| Rc::as_ptr(s) as usize);
        // The per-element index (linear scan when the registry changed
        // since it was built).
        let indexed: Vec<usize> = if page.anim.script_index_gen == reg.generation {
            page.anim.script_index.get(&node).cloned().unwrap_or_default()
        } else {
            reg.effects.iter().enumerate().filter(|(_, e)| e.node == node && e.progress.is_some()).map(|(i, _)| i).collect()
        };
        for e in indexed.into_iter().filter_map(|i| reg.effects.get(i)) {
            if upto.is_some_and(|o| e.order > o) {
                break;
            }
            let Some(progress) = e.progress else { continue };
            let fresh = page.anim.script_frames.get(&e.id).is_some_and(|f| f.version == e.frames_version && f.base == base_key && f.parent == parent_key);
            if !fresh {
                let frames = self.resolve_script_frames(page, node, base, &e.frames);
                page.anim.script_frames.insert(e.id, ScriptFrames { version: e.frames_version, base: base_key, parent: parent_key, frames });
            }
            let Some(sf) = page.anim.script_frames.get(&e.id) else { continue };
            // (`composite`, then ` accumulate` for an accumulating
            // iteration composite.)
            let (comp, iter_comp) = e.composite.split_once(' ').unwrap_or((e.composite.as_str(), ""));
            let effect_composite = Composite::parse(comp).unwrap_or(Composite::Replace);
            let iterations = if iter_comp == "accumulate" && e.iteration >= 1.0 { e.iteration.min(1e9) as u64 } else { 0 };
            for (p, v) in script_effect_values(&sf.frames, progress, effect_composite, style, iterations) {
                if base.important.as_ref().is_some_and(|names| names.iter().any(|n| p.covered_by(n))) {
                    continue;
                }
                set(style, p, &v);
            }
        }
    }

    /// Computed values of script keyframes, as `@keyframes` frames are
    /// computed for CSS animations.
    fn resolve_script_frames(&self, page: &Page, node: NodeId, base: &ComputedStyle, frames: &[rabbithole_script::WebAnimKeyframe]) -> Vec<ScriptKeyframe> {
        let _font_units = rabbithole_style::values::scope_unit_fonts(Some(page.fonts.clone()), rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
        let parent = page.doc.parent(node).and_then(|p| page.styles.get(p).cloned()).unwrap_or_else(|| Rc::new(ComputedStyle::initial()));
        let viewport = (page.viewport.width, page.viewport.height);
        let root_fs = page.styles.root_font_size;
        frames
            .iter()
            .map(|f| {
                let text: String = f.decls.iter().filter(|(p, _)| !p.starts_with("--")).map(|(p, v)| format!("{p}: {v};")).collect();
                let decls = rabbithole_css::parse_declaration_list(&text);
                let styled = rabbithole_style::cascade::apply_over(base, &parent, &decls, root_fs, viewport);
                let mut declared: Vec<Prop> = Vec::new();
                for d in decls.iter() {
                    props_declared(&d.name, &mut declared);
                }
                let values = declared.into_iter().map(|p| (p, get_as(&styled, p, base.interpolate_size_keywords))).collect();
                ScriptKeyframe { offset: f.offset as f32, easing: parse_easing(&f.easing), composite: Composite::parse(&f.composite), values }
            })
            .collect()
    }

    /// Apply changes of the script animations' effects (Web Animations) to
    /// the page's styles. Returns whether a style changed.
    pub(crate) fn sync_script_animations(&self, page: &mut Page) -> bool {
        let Some(reg) = page.anim.script.clone() else { return false };
        let (generation, nodes) = {
            let r = reg.borrow();
            if r.generation == page.anim.script_gen {
                return false;
            }
            let nodes: std::collections::HashSet<NodeId> = r.effects.iter().filter(|e| e.progress.is_some()).map(|e| e.node).collect();
            let mut index: HashMap<NodeId, Vec<usize>> = HashMap::new();
            for (i, e) in r.effects.iter().enumerate() {
                if e.progress.is_some() {
                    index.entry(e.node).or_default().push(i);
                }
            }
            page.anim.script_index = index;
            page.anim.script_index_gen = r.generation;
            (r.generation, nodes)
        };
        {
            let r = reg.borrow();
            page.anim.script_frames.retain(|id, _| r.effects.iter().any(|e| e.id == *id));
        }
        let connected: Vec<NodeId> = nodes.into_iter().filter(|n| page.doc.is_connected(*n)).collect();
        // Elements not styled yet (inserted since the last restyle) get
        // their effects once styled: apply this generation again then.
        let unstyled = connected.iter().any(|n| page.styles.get(*n).is_none());
        page.anim.script_gen = if unstyled { generation.wrapping_sub(1) } else { generation };
        let nodes: std::collections::HashSet<NodeId> = connected.into_iter().filter(|n| page.styles.get(*n).is_some()).collect();
        let old = std::mem::replace(&mut page.anim.script_nodes, nodes);
        let mut all: Vec<NodeId> = old.union(&page.anim.script_nodes).copied().collect();
        all.sort_unstable();
        let before = page.incr.generation();
        let now = now_ms(self);
        for n in all {
            if !page.anim.has_effects(n) {
                if let Some(base) = page.anim.base.remove(&n) {
                    if let Some(slot) = page.styles.styles.get_mut(n) {
                        *slot = Some(base);
                        page.incr.style_patched(n);
                    }
                }
                continue;
            }
            if !page.anim.base.contains_key(&n) {
                let Some(s) = page.styles.get(n).cloned() else { continue };
                page.anim.base.insert(n, s);
            }
            self.apply_overlay(page, n, now);
        }
        page.incr.generation() != before
    }

    /// Style of `node` with its CSS effects and the script effects up to
    /// composite order `order` applied (`commitStyles`).
    pub(crate) fn script_animation_style(&self, page: &mut Page, node: NodeId, order: u64) -> Option<Rc<ComputedStyle>> {
        self.sync_script_animations(page);
        let base = page.anim.base.get(&node).cloned().or_else(|| page.styles.get(node).cloned())?;
        let now = now_ms(self);
        let mut style = self.css_animation_style(page, node, &base, now);
        self.apply_script_effects(page, node, &base, &mut style, Some(order));
        Some(Rc::new(style))
    }

    /// `nodes` were restyled without a reported change: their current
    /// style (equal to the animated one) is their new base style.
    pub(crate) fn refresh_animation_bases(&self, page: &mut Page, nodes: &[NodeId]) {
        let now = now_ms(self);
        for &n in nodes {
            if !page.anim.base.contains_key(&n) {
                continue;
            }
            let Some(s) = page.styles.get(n).cloned() else { continue };
            page.anim.base.insert(n, s);
            self.apply_overlay(page, n, now);
        }
    }

    /// Properties script effects in effect animate on `node`.
    fn script_animated(&self, page: &Page, node: NodeId) -> Vec<Prop> {
        let Some(reg) = &page.anim.script else { return Vec::new() };
        let reg = reg.borrow();
        let mut out = Vec::new();
        for e in reg.effects_of(node) {
            for f in e.frames.iter() {
                for (name, _) in &f.decls {
                    props_declared(name, &mut out);
                }
            }
        }
        out
    }

    /// Script view of a CSS transition / animation.
    fn css_info_of(&self, page: &Page, id: u64) -> Option<rabbithole_script::CssAnimationInfo> {
        use rabbithole_script::CssAnimationInfo;
        if let Some(t) = page.anim.transitions.iter().find(|t| t.id == id) {
            return Some(CssAnimationInfo {
                id,
                node: t.node,
                transition: true,
                name: t.prop.name().to_string(),
                start_time: t.clock.start,
                hold_time: t.clock.hold,
                pending: t.clock.pending,
                rate: t.clock.rate,
                delay: t.delay,
                duration: t.duration,
                iterations: 1.0,
                direction: "normal".into(),
                fill: "backwards".into(),
                easing: t.timing.clone(),
                keyframe_easing: "linear".into(),
                order: t.generation,
                ended: false,
                keyframes: Vec::new(),
            });
        }
        if let Some(a) = page.anim.animations.iter().find(|a| a.id == id) {
            let keyframes = page
                .styles
                .keyframes_for(&page.doc, a.name_scope, &a.name)
                .map(|(scope, raw)| {
                    let mut out: Vec<(f64, Vec<rabbithole_css::Declaration>)> = Vec::new();
                    for (offsets, decls) in raw {
                        let decls = page.incr.style_engine().map_or_else(
                            || std::borrow::Cow::Borrowed(decls.as_slice()),
                            |style| style.resolve_keyframe_functions(&page.doc, &page.styles, a.node, scope, decls),
                        );
                        for o in offsets {
                            out.push((o.clamp(0.0, 1.0) as f64, decls.to_vec()));
                        }
                    }
                    out.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
                    out
                })
                .unwrap_or_default();
            return Some(CssAnimationInfo {
                id,
                node: a.node,
                transition: false,
                name: a.name.clone(),
                start_time: a.clock.start,
                hold_time: a.clock.hold,
                pending: a.clock.pending,
                rate: a.clock.rate,
                delay: a.delay,
                duration: a.duration,
                iterations: a.iterations.unwrap_or(f64::INFINITY),
                direction: a.direction.clone(),
                fill: a.fill.clone(),
                easing: "linear".into(),
                keyframe_easing: a.timing.clone(),
                order: a.index as u64,
                ended: false,
                keyframes,
            });
        }
        page.anim.ended.contains(&id).then(|| CssAnimationInfo { id, ended: true, ..Default::default() })
    }

    /// The page's CSS transitions and animations (connected elements).
    pub(crate) fn css_animation_infos(&self, page: &Page) -> Vec<rabbithole_script::CssAnimationInfo> {
        let ids: Vec<u64> = page
            .anim
            .transitions
            .iter()
            .filter(|t| rendered(page, t.node))
            .map(|t| t.id)
            .chain(page.anim.animations.iter().filter(|a| rendered(page, a.node)).map(|a| a.id))
            .collect();
        ids.into_iter().filter_map(|id| self.css_info_of(page, id)).collect()
    }

    pub(crate) fn css_animation_info(&self, page: &Page, id: u64) -> Option<rabbithole_script::CssAnimationInfo> {
        self.css_info_of(page, id)
    }

    /// A script set a CSS transition / animation's playback. Returns
    /// whether a style changed.
    pub(crate) fn set_css_animation(&self, page: &mut Page, id: u64, start: Option<f64>, hold: Option<f64>, rate: f64) -> bool {
        let now = now_ms(self);
        let clock = Clock { start, hold, rate, api: true, pending: false };
        let mut node = None;
        if let Some(t) = page.anim.transitions.iter_mut().find(|t| t.id == id) {
            if !t.clock.idle() && clock.idle() {
                page.anim.events.push(QueuedEvent { node: t.node, ty: "transitioncancel", name: t.prop.name().into(), elapsed: 0.0, transition: true });
            }
            t.clock = clock;
            node = Some(t.node);
        } else if let Some(a) = page.anim.animations.iter_mut().find(|a| a.id == id) {
            if !a.clock.idle() && clock.idle() && !a.finished {
                page.anim.events.push(QueuedEvent { node: a.node, ty: "animationcancel", name: a.name.clone(), elapsed: 0.0, transition: false });
            }
            a.clock = clock;
            // Seeking back before the end runs it again.
            let active = a.active_duration();
            if let Some(local) = a.clock.local(now) {
                if local - a.delay < active && (a.clock.rate >= 0.0 || local > 0.0) {
                    a.finished = false;
                }
            }
            node = Some(a.node);
        }
        let Some(node) = node else { return false };
        if !page.anim.base.contains_key(&node) {
            let Some(s) = page.styles.get(node).cloned() else { return false };
            page.anim.base.insert(node, s);
        }
        let before = page.incr.generation();
        self.apply_overlay(page, node, now);
        page.anim.next_due = Some(now);
        page.incr.generation() != before
    }

    /// Advance transitions and animations; queue their events. Returns
    /// whether a style changed (relayout / repaint needed).
    pub(crate) fn advance_css_animations(&self, page: &mut Page) -> bool {
        if !page.anim.active() {
            return false;
        }
        let now = now_ms(self);
        let mut nodes: Vec<NodeId> = Vec::new();
        // Effects created since the last frame start now.
        for c in page.anim.transitions.iter_mut().map(|t| &mut t.clock).chain(page.anim.animations.iter_mut().map(|a| &mut a.clock)) {
            if c.pending {
                c.pending = false;
                c.start = Some(now - c.hold.unwrap_or(0.0) / c.rate);
                c.hold = None;
            }
        }
        // Transitions: start / end.
        let mut i = 0;
        while i < page.anim.transitions.len() {
            let t = &mut page.anim.transitions[i];
            nodes.push(t.node);
            let Some(local) = t.clock.local(now) else {
                i += 1;
                continue;
            };
            if !t.started && local >= t.delay {
                t.started = true;
                let (node, name) = (t.node, t.prop.name().to_string());
                page.anim.events.push(QueuedEvent { node, ty: "transitionstart", name, elapsed: 0.0, transition: true });
            }
            let t = &page.anim.transitions[i];
            if local >= t.delay + t.duration && t.clock.rate > 0.0 {
                let t = page.anim.transitions.remove(i);
                page.anim.ended.insert(t.id);
                page.anim.events.push(QueuedEvent { node: t.node, ty: "transitionend", name: t.prop.name().into(), elapsed: (t.duration / 1000.0) as f32, transition: true });
            } else {
                i += 1;
            }
        }
        // Animations: start / iteration / end.
        for a in page.anim.animations.iter_mut() {
            nodes.push(a.node);
            if a.finished {
                continue;
            }
            let Some(local) = a.clock.local(now) else { continue };
            let local = local - a.delay;
            if !a.started && local >= 0.0 {
                a.started = true;
                page.anim.events.push(QueuedEvent { node: a.node, ty: "animationstart", name: a.name.clone(), elapsed: 0.0, transition: false });
            }
            if local < 0.0 {
                continue;
            }
            let active = a.active_duration();
            if local >= active || (a.clock.rate < 0.0 && local + a.delay <= 0.0 && a.started) {
                a.finished = true;
                page.anim.events.push(QueuedEvent { node: a.node, ty: "animationend", name: a.name.clone(), elapsed: (active / 1000.0) as f32, transition: false });
            } else if a.duration > 0.0 {
                let it = (local / a.duration).floor() as i64;
                if it > a.iteration {
                    a.iteration = it;
                    page.anim.events.push(QueuedEvent { node: a.node, ty: "animationiteration", name: a.name.clone(), elapsed: (it as f64 * a.duration / 1000.0) as f32, transition: false });
                }
            }
        }
        // Finished animations without forwards fill stop affecting style.
        let ended = &mut page.anim.ended;
        page.anim.animations.retain(|a| {
            let keep = !(a.finished && !(a.fill == "forwards" || a.fill == "both"));
            if !keep {
                ended.insert(a.id);
            }
            keep
        });
        if ended.len() > 100_000 {
            ended.clear();
        }
        nodes.sort_unstable();
        nodes.dedup();
        let before = page.incr.generation();
        for n in &nodes {
            if !page.anim.has_effects(*n) {
                // Last effect ended: back to the base style.
                if let Some(base) = page.anim.base.remove(n) {
                    if let Some(slot) = page.styles.styles.get_mut(*n) {
                        *slot = Some(base);
                        page.incr.style_patched(*n);
                    }
                }
            } else {
                self.apply_overlay(page, *n, now);
            }
        }
        page.anim.next_due = Some(now + 16.0);
        page.incr.generation() != before
    }

    /// Deliver queued transition/animation events.
    pub(crate) fn dispatch_animation_events(&self, page: &mut Page) -> ScriptOutcome {
        let events = std::mem::take(&mut page.anim.events);
        let mut out = ScriptOutcome::default();
        for e in events {
            if !page.doc.is_connected(e.node) {
                continue;
            }
            let init = EventInit {
                bubbles: true,
                cancelable: matches!(e.ty, "transitionrun" | "transitionstart" | "transitionend" | "transitioncancel") && false,
                detail: Some(EventDetail::Animation { name: e.name, elapsed: e.elapsed, pseudo: String::new(), transition: e.transition }),
            };
            let o = self.dispatch_event(page, e.node, e.ty, init);
            out.merge(o);
        }
        out
    }
}

/// Is `node` connected and rendered (not `display: none`)?
fn rendered(page: &Page, node: NodeId) -> bool {
    page.doc.is_connected(node) && page.styles.get(node).is_some_and(|s| !s.display.is_none())
}

/// `under` accumulated with `v`: as `add`, except that lists combine
/// their items pairwise.
fn accumulate_values(under: &Val, v: &Val) -> Val {
    match (under, v) {
        (Val::T(a), Val::T(b)) if a.len() == b.len() && !a.is_empty() => match a.iter().zip(b).map(|(x, y)| accumulate_transform(x, y)).collect::<Option<Vec<_>>>() {
            Some(list) => Val::T(list),
            None => add_values(under, v),
        },
        (Val::Fl(a), Val::Fl(b)) => accumulate_filters(a, b).map(Val::Fl).unwrap_or_else(|| v.clone()),
        _ => add_values(under, v),
    }
}

/// Two transform functions of the same kind accumulated (CSS Transforms
/// 2 §16: translations and rotations add, scale factors add their
/// differences from one).
fn accumulate_transform(a: &TransformOp, b: &TransformOp) -> Option<TransformOp> {
    use TransformOp::*;
    let sc = |p: f32, q: f32| p + q - 1.0;
    Some(match (a, b) {
        (Translate(x, y), Translate(u, v)) => Translate(add_lp(*x, *u)?, add_lp(*y, *v)?),
        (Translate3d(x, y, z), Translate3d(u, v, w)) => Translate3d(add_lp(*x, *u)?, add_lp(*y, *v)?, z + w),
        (Scale(x, y), Scale(u, v)) => Scale(sc(*x, *u), sc(*y, *v)),
        (Scale3d(x, y, z), Scale3d(u, v, w)) => Scale3d(sc(*x, *u), sc(*y, *v), sc(*z, *w)),
        (Rotate(r), Rotate(q)) => Rotate(r + q),
        (Rotate3d(x, y, z, r), Rotate3d(u, v, w, q)) if (x, y, z) == (u, v, w) => Rotate3d(*x, *y, *z, r + q),
        (Skew(x, y), Skew(u, v)) => Skew(x + u, y + v),
        (SkewX(x), SkewX(u)) => SkewX(x + u),
        (SkewY(y), SkewY(v)) => SkewY(y + v),
        _ => return None,
    })
}

/// `under` composited with `v` for property `p` (`add`, or `accumulate`).
/// The individual transform properties combine into one function
/// (CSS Transforms 2 §6: translations add, scales multiply, rotations
/// compose).
fn compose_values(p: Prop, under: &Val, v: &Val, accumulate: bool) -> Val {
    if let (Prop::Translate | Prop::Rotate | Prop::Scale, Val::T(a), Val::T(b)) = (p, under, v) {
        if let Some(op) = compose_individual(p, a.first(), b.first()) {
            return Val::T(op.into_iter().collect());
        }
        return v.clone();
    }
    if accumulate { accumulate_values(under, v) } else { add_values(under, v) }
}

/// One individual transform function added to another (`None` = `none`).
fn compose_individual(p: Prop, a: Option<&TransformOp>, b: Option<&TransformOp>) -> Option<Option<TransformOp>> {
    let (Some(a), Some(b)) = (a, b) else { return Some(a.or(b).cloned()) };
    Some(Some(match p {
        Prop::Translate => {
            let parts = |t: &TransformOp| match *t {
                TransformOp::Translate(x, y) => Some((x, y, 0.0, false)),
                TransformOp::Translate3d(x, y, z) => Some((x, y, z, true)),
                _ => None,
            };
            let ((x1, y1, z1, d1), (x2, y2, z2, d2)) = (parts(a)?, parts(b)?);
            let (x, y) = (add_lp(x1, x2)?, add_lp(y1, y2)?);
            if d1 || d2 { TransformOp::Translate3d(x, y, z1 + z2) } else { TransformOp::Translate(x, y) }
        }
        Prop::Scale => {
            let parts = |t: &TransformOp| match *t {
                TransformOp::Scale(x, y) => Some((x, y, 1.0, false)),
                TransformOp::Scale3d(x, y, z) => Some((x, y, z, true)),
                _ => None,
            };
            let ((x1, y1, z1, d1), (x2, y2, z2, d2)) = (parts(a)?, parts(b)?);
            if d1 || d2 { TransformOp::Scale3d(x1 * x2, y1 * y2, z1 * z2) } else { TransformOp::Scale(x1 * x2, y1 * y2) }
        }
        _ => {
            let parts = |t: &TransformOp| match *t {
                TransformOp::Rotate(r) => Some((0.0, 0.0, 1.0, r, false)),
                TransformOp::Rotate3d(x, y, z, r) => Some((x, y, z, r, true)),
                _ => None,
            };
            let ((x1, y1, z1, r1, d1), (x2, y2, z2, r2, d2)) = (parts(a)?, parts(b)?);
            let n1 = (x1 * x1 + y1 * y1 + z1 * z1).sqrt();
            let n2 = (x2 * x2 + y2 * y2 + z2 * z2).sqrt();
            if n1 == 0.0 || n2 == 0.0 {
                return Some(Some(b.clone()));
            }
            let (u1, u2) = ((x1 / n1, y1 / n1, z1 / n1), (x2 / n2, y2 / n2, z2 / n2));
            let same = (u1.0 - u2.0).abs() < 1e-5 && (u1.1 - u2.1).abs() < 1e-5 && (u1.2 - u2.2).abs() < 1e-5;
            if same {
                if d1 || d2 { TransformOp::Rotate3d(x1, y1, z1, r1 + r2) } else { TransformOp::Rotate(r1 + r2) }
            } else {
                // Quaternion product: the second rotation after the first.
                let q = |(x, y, z): (f32, f32, f32), r: f32| {
                    let (s, c) = (r / 2.0).sin_cos();
                    (c, x * s, y * s, z * s)
                };
                let (w1, a1, b1, c1) = q(u1, r1);
                let (w2, a2, b2, c2) = q(u2, r2);
                let w = w2 * w1 - a2 * a1 - b2 * b1 - c2 * c1;
                let x = w2 * a1 + a2 * w1 + b2 * c1 - c2 * b1;
                let y = w2 * b1 - a2 * c1 + b2 * w1 + c2 * a1;
                let z = w2 * c1 + a2 * b1 - b2 * a1 + c2 * w1;
                let angle = 2.0 * w.clamp(-1.0, 1.0).acos();
                let n = (x * x + y * y + z * z).sqrt();
                if n < 1e-6 { TransformOp::Rotate3d(0.0, 0.0, 1.0, 0.0) } else { TransformOp::Rotate3d(x / n, y / n, z / n, angle) }
            }
        }
    }))
}

/// `under` composited with `v` (`add`).
/// A legacy sRGB color (or color sum) premultiplied: r, g, b in byte
/// units and alpha 0..1.
fn premultiplied(v: &Val) -> Option<[f32; 4]> {
    match v {
        Val::Csum(c) => Some(*c),
        Val::C(c) => {
            let a = f32::from(c.a) / 255.0;
            Some([f32::from(c.r) * a, f32::from(c.g) * a, f32::from(c.b) * a, a])
        }
        Val::Cw(c) => premultiplied(&Val::C(c.to_gfx())),
        _ => None,
    }
}

/// A premultiplied color sum clamped back to a color.
fn clamp_sum(c: [f32; 4]) -> Color {
    let alpha = c[3].clamp(0.0, 1.0);
    let ch = |x: f32| (if alpha > 0.0 { x / alpha } else { 0.0 }).round().clamp(0.0, 255.0) as u8;
    Color { r: ch(c[0]), g: ch(c[1]), b: ch(c[2]), a: (alpha * 255.0).round() as u8 }
}

/// `v` with a color sum clamped to a color.
fn resolve_sum(v: Val) -> Val {
    match v {
        Val::Csum(c) => Val::C(clamp_sum(c)),
        v => v,
    }
}

fn add_values(under: &Val, v: &Val) -> Val {
    match (under, v) {
        // (Angles add when both follow the path or neither does.)
        (Val::MotionRotation(a), Val::MotionRotation(b)) if a.follows_path == b.follows_path => Val::MotionRotation(rabbithole_style::props::motion::OffsetRotate {
            follows_path: a.follows_path,
            degrees: a.degrees + b.degrees,
        }),
        (Val::GapW(_), Val::GapW(_) | Val::F(_)) | (Val::F(_), Val::GapW(_)) => match (gap_widths(under), gap_widths(v)) {
            (Some(x), Some(y)) => combine_gap_lists(&x, &y, |p, q| Some(p + q)).map(Val::GapW).unwrap_or_else(|| v.clone()),
            _ => v.clone(),
        },
        (Val::GapC(_), Val::GapC(_) | Val::C(_) | Val::Cw(_)) | (Val::C(_) | Val::Cw(_), Val::GapC(_)) => match (gap_color_list(under), gap_color_list(v)) {
            (Some(x), Some(y)) => combine_gap_lists(&x, &y, |p, q| match resolve_sum(add_values(&Val::C(*p), &Val::C(*q))) {
                Val::C(c) => Some(c),
                _ => None,
            }).map(Val::GapC).unwrap_or_else(|| v.clone()),
            _ => v.clone(),
        },
        (Val::Inset(rabbithole_style::GapInset::Len(a)), Val::Inset(rabbithole_style::GapInset::Len(b))) => {
            add_lp(*a, *b).map(|l| Val::Inset(rabbithole_style::GapInset::Len(l))).unwrap_or_else(|| v.clone())
        }
        (Val::Tracks(a), Val::Tracks(b)) => GridOperation::Add.tracks(a, b).map(Val::Tracks).unwrap_or_else(|| v.clone()),
        (Val::F(a), Val::F(b)) => Val::F(a + b),
        (Val::Count(Some(a)), Val::Count(Some(b))) => Val::Count(Some(a + b)),
        (Val::Int(Some(a)), Val::Int(Some(b))) => Val::Int(Some(a.saturating_add(*b))),
        (Val::LineHeight(Some(a), None), Val::LineHeight(Some(b), None)) => Val::LineHeight(Some(a + b), None),
        (Val::LineHeight(_, Some(a)), Val::LineHeight(_, Some(b))) => Val::LineHeight(None, Some(a + b)),
        (Val::VerticalAlign(rabbithole_style::VerticalAlign::Length(a)), Val::VerticalAlign(rabbithole_style::VerticalAlign::Length(b))) => {
            Val::VerticalAlign(rabbithole_style::VerticalAlign::Length(a + b))
        }
        (Val::Radius(a), Val::Radius(b)) => match (add_lp(a.0, b.0), add_lp(a.1, b.1)) {
            (Some(h), Some(v)) => Val::Radius((h, v)),
            _ => v.clone(),
        },
        (Val::Cis(Some(a), f), Val::Cis(Some(b), g)) if f == g => Val::Cis(Some(a + b), *f),
        (Val::Tolerance(Some(a)), Val::Tolerance(Some(b))) => add_lp(*a, *b).map(|l| Val::Tolerance(Some(l))).unwrap_or_else(|| v.clone()),
        (Val::OptPx(Some(a)), Val::OptPx(Some(b))) => Val::OptPx(Some(a + b)),
        (Val::L(a), Val::L(b)) => add_lp(*a, *b).or_else(|| combine_calc_size(a, b, None)).map(Val::L).unwrap_or_else(|| v.clone()),
        (Val::Indent(a, f), Val::Indent(b, g)) if f == g => add_lp(*a, *b).map(|l| Val::Indent(l, *f)).unwrap_or_else(|| v.clone()),
        (Val::T(a), Val::T(b)) => Val::T(a.iter().chain(b.iter()).cloned().collect()),
        (Val::C(_) | Val::Cw(_) | Val::Csum(_), Val::C(_) | Val::Cw(_) | Val::Csum(_)) => match (premultiplied(under), premultiplied(v)) {
            // Channels add unclamped until the end; opacity cannot exceed 1.
            (Some(a), Some(b)) => Val::Csum([a[0] + b[0], a[1] + b[1], a[2] + b[2], (a[3] + b[3]).min(1.0)]),
            _ => v.clone(),
        },
        (Val::Fl(a), Val::Fl(b)) => Val::Fl(a.iter().chain(b.iter()).cloned().collect()),
        (Val::Slice(a, f), Val::Slice(b, _)) => {
            let sum: Option<Vec<Length>> = a.iter().zip(b).map(|(a, b)| match (a, b) {
                (Length::Px(x), Length::Px(y)) => Some(Length::Px(x + y)),
                (Length::Percent(x), Length::Percent(y)) => Some(Length::Percent(x + y)),
                _ => None,
            }).collect();
            sum.map_or_else(|| v.clone(), |s| Val::Slice([s[0], s[1], s[2], s[3]], *f))
        }
        (Val::Svg(SvgVal::Len(a)), Val::Svg(SvgVal::Len(b))) => add_lp(*a, *b).map(|l| Val::Svg(SvgVal::Len(l))).unwrap_or_else(|| v.clone()),
        (Val::Svg(SvgVal::Num(a)), Val::Svg(SvgVal::Num(b))) => Val::Svg(SvgVal::Num(a + b)),
        (Val::Svg(SvgVal::Color(_)), Val::Svg(SvgVal::Color(_))) => match resolve_sum(add_values(&match under { Val::Svg(SvgVal::Color(c)) => Val::C(*c), _ => Val::C(Color::TRANSPARENT) }, &match v { Val::Svg(SvgVal::Color(c)) => Val::C(*c), _ => Val::C(Color::TRANSPARENT) })) {
            Val::C(c) => Val::Svg(SvgVal::Color(c)),
            _ => v.clone(),
        },
        (Val::Biw(a), Val::Biw(b)) => {
            let sum: Option<Vec<BorderImageWidth>> = a.iter().zip(b).map(|(a, b)| match (a, b) {
                (BorderImageWidth::Number(x), BorderImageWidth::Number(y)) => Some(BorderImageWidth::Number(x + y)),
                (BorderImageWidth::Length(x), BorderImageWidth::Length(y)) => add_lp(*x, *y).map(BorderImageWidth::Length),
                _ => None,
            }).collect();
            sum.map_or_else(|| v.clone(), |s| Val::Biw([s[0], s[1], s[2], s[3]]))
        }
        (Val::Sh(a), Val::Sh(b)) => Val::Sh(a.iter().chain(b.iter()).copied().collect()),
        (Val::Cp(Some(a), ae), Val::Cp(Some(b), be)) => match (&**a, &**b) {
            (ClipPath::Shape(x, xb), ClipPath::Shape(y, yb)) if xb == yb => match add_shape(x, y) {
                Some(s) => Val::Cp(Some(std::sync::Arc::new(ClipPath::Shape(s, *xb))), *ae || *be),
                None => v.clone(),
            },
            _ => v.clone(),
        },
        (Val::Pair(a), Val::Pair(b)) => match (add_lp(a.0, b.0), add_lp(a.1, b.1)) {
            (Some(x), Some(y)) => Val::Pair((x, y)),
            _ => v.clone(),
        },
        (Val::Tab(a, f), Val::Tab(b, g)) if f == g => Val::Tab(a + b, *f),
        (Val::Basis(a, false), Val::Basis(b, false)) => add_lp(*a, *b).map(|l| Val::Basis(l, false)).unwrap_or_else(|| v.clone()),
        (Val::OptColor(Some(a)), Val::OptColor(Some(b))) => match resolve_sum(add_values(&Val::C(*a), &Val::C(*b))) {
            Val::C(c) => Val::OptColor(Some(c)),
            _ => v.clone(),
        },
        (Val::Positions(a), Val::Positions(b)) => zip_lists(a, b, |p, q| Some((add_lp(p.0, q.0)?, add_lp(p.1, q.1)?))).map(Val::Positions).unwrap_or_else(|| v.clone()),
        (Val::Sizes(a), Val::Sizes(b)) => zip_lists(a, b, |p, q| match (p, q) {
            (rabbithole_style::BackgroundSize::Explicit(w, h), rabbithole_style::BackgroundSize::Explicit(x, y)) => {
                let one = |a: &Length, b: &Length| if a.is_auto() && b.is_auto() { Some(Length::Auto) } else if a.is_auto() || b.is_auto() { None } else { add_lp(*a, *b) };
                Some(rabbithole_style::BackgroundSize::Explicit(one(w, x)?, one(h, y)?))
            }
            _ => None,
        }).map(Val::Sizes).unwrap_or_else(|| v.clone()),
        (Val::Adjust(Some((m, Some(a)))), Val::Adjust(Some((n, Some(b))))) if m == n => Val::Adjust(Some((*m, Some(a + b)))),
        (Val::Axes(a), Val::Axes(b)) => zip_axes(a, b, |p, q| p + q).map(Val::Axes).unwrap_or_else(|| v.clone()),
        (Val::Origin(a, az), Val::Origin(b, bz)) => match (add_lp(a.0, b.0), add_lp(a.1, b.1)) {
            (Some(x), Some(y)) => Val::Origin((x, y), az + bz),
            _ => v.clone(),
        },
        _ => v.clone(),
    }
}

/// Keyframe easing, extrapolating cubic Béziers linearly outside [0, 1]
/// (the timing function's output may overshoot).
fn ease_ext(e: &Easing, x: f32) -> f32 {
    if (0.0..=1.0).contains(&x) {
        return ease(e, x);
    }
    match e {
        Easing::Steps(..) => ease(e, x),
        _ => x,
    }
}

/// Values of a script keyframe effect at (eased) iteration `progress`
/// over the underlying style `under` (Web Animations §5.3).
/// `v` accumulated `n` times onto itself (by doubling); `None` for `n = 0`.
fn accumulate_times(v: &Val, mut n: u64) -> Option<Val> {
    let mut out: Option<Val> = None;
    let mut pow = v.clone();
    while n > 0 {
        if n & 1 == 1 {
            out = Some(match out {
                Some(o) => accumulate_values(&o, &pow),
                None => pow.clone(),
            });
        }
        n >>= 1;
        if n > 0 {
            pow = accumulate_values(&pow, &pow);
        }
    }
    out
}

/// Values of a script keyframe effect at `progress`. `iterations` is the
/// current iteration when the iteration composite is `accumulate` (else
/// 0): the final keyframe's value accumulates that many times onto each
/// keyframe value.
fn script_effect_values(frames: &[ScriptKeyframe], progress: f64, composite: Composite, under: &ComputedStyle, iterations: u64) -> Vec<(Prop, Val)> {
    let p = progress as f32;
    let mut props: Vec<Prop> = Vec::new();
    for f in frames {
        for (pr, _) in &f.values {
            if !props.contains(pr) {
                props.push(*pr);
            }
        }
    }
    let mut out = Vec::with_capacity(props.len());
    for pr in props {
        let underlying = get(under, pr);
        // Property-specific keyframes, composited with the underlying value;
        // neutral keyframes at 0 / 1 where missing.
        let mut ks: Vec<(f32, &Easing, Val)> = Vec::new();
        // (The final keyframe's value, or the underlying value when no
        // keyframe at offset 1 sets the property, times the iteration.)
        let extra = if iterations > 0 {
            let last = frames.iter().rev().find(|f| f.offset == 1.0 && f.values.iter().any(|(q, _)| *q == pr)).and_then(|f| f.values.iter().find(|(q, _)| *q == pr)).map(|(_, v)| v);
            let last = match last { Some(v) => v.clone(), None => underlying.clone() };
            accumulate_times(&last, iterations)
        } else {
            None
        };
        for f in frames {
            let Some((_, v)) = f.values.iter().find(|(q, _)| *q == pr) else { continue };
            let accumulated;
            let v = match &extra {
                Some(x) => { accumulated = accumulate_values(x, v); &accumulated }
                None => v,
            };
            let v = match f.composite.unwrap_or(composite) {
                Composite::Replace => v.clone(),
                Composite::Add => compose_values(pr, &underlying, v, false),
                Composite::Accumulate => compose_values(pr, &underlying, v, true),
            };
            ks.push((f.offset, &f.easing, v));
        }
        if ks.is_empty() {
            continue;
        }
        if ks[0].0 != 0.0 {
            ks.insert(0, (0.0, &Easing::Linear, underlying.clone()));
        }
        if ks[ks.len() - 1].0 != 1.0 {
            ks.push((1.0, &Easing::Linear, underlying.clone()));
        }
        let n = ks.len();
        let value = if p < 0.0 && ks.iter().filter(|k| k.0 == 0.0).count() > 1 {
            ks[0].2.clone()
        } else if p >= 1.0 && ks.iter().filter(|k| k.0 == 1.0).count() > 1 {
            ks[n - 1].2.clone()
        } else if n == 1 {
            ks[0].2.clone()
        } else {
            let i = if p < 0.0 {
                0
            } else if p >= 1.0 {
                n - 2
            } else {
                ks.iter().rposition(|k| k.0 <= p && k.0 < 1.0).unwrap_or(0).min(n - 2)
            };
            let (o0, e0, v0) = &ks[i];
            let (o1, _, v1) = &ks[i + 1];
            let span = o1 - o0;
            let t = if span.abs() < 1e-9 { 0.0 } else { (p - o0) / span };
            interpolate(v0, v1, ease_ext(e0, t))
        };
        out.push((pr, value));
    }
    out
}

/// Can `a` and `b` be interpolated (not just swapped at 50%)?
fn interpolable(a: &Val, b: &Val) -> bool {
    match (a, b) {
        // (`visibility` interpolates when one end is visible; `hidden` and
        // `collapse` are discrete.)
        (Val::V(x, _), Val::V(y, _)) => *x == rabbithole_style::Visibility::Visible || *y == rabbithole_style::Visibility::Visible,
        (Val::F(_), Val::F(_)) | (Val::C(_) | Val::Cw(_) | Val::Csum(_), Val::C(_) | Val::Cw(_) | Val::Csum(_)) => true,
        (Val::GapW(_), Val::GapW(_) | Val::F(_)) | (Val::F(_), Val::GapW(_)) => {
            matches!((gap_widths(a), gap_widths(b)), (Some(x), Some(y)) if combine_gap_lists(&x, &y, |p, _| Some(*p)).is_some())
        }
        (Val::GapC(_), Val::GapC(_) | Val::C(_) | Val::Cw(_)) | (Val::C(_) | Val::Cw(_), Val::GapC(_)) => {
            matches!((gap_color_list(a), gap_color_list(b)), (Some(x), Some(y)) if combine_gap_lists(&x, &y, |p, _| Some(*p)).is_some())
        }
        (Val::Inset(rabbithole_style::GapInset::Len(x)), Val::Inset(rabbithole_style::GapInset::Len(y))) => lerp_lp(x, y, 0.5).is_some(),
        (Val::Ray(x, bx), Val::Ray(y, by)) => bx == by && lerp_ray(x, y, 0.5).is_some(),
        (Val::Count(Some(_)), Val::Count(Some(_))) | (Val::OptPx(Some(_)), Val::OptPx(Some(_))) | (Val::Int(Some(_)), Val::Int(Some(_))) => true,
        (Val::LineHeight(Some(_), None), Val::LineHeight(Some(_), None)) | (Val::LineHeight(_, Some(_)), Val::LineHeight(_, Some(_))) => true,
        (Val::VerticalAlign(rabbithole_style::VerticalAlign::Length(_)), Val::VerticalAlign(rabbithole_style::VerticalAlign::Length(_))) => true,
        (Val::Radius(x), Val::Radius(y)) | (Val::Pair(x), Val::Pair(y)) => lerp_pair(x, y, 0.5).is_some(),
        (Val::Tab(_, f), Val::Tab(_, g)) => f == g,
        (Val::Basis(x, false), Val::Basis(y, false)) => lerp_lp(x, y, 0.5).is_some(),
        (Val::OptColor(Some(_)), Val::OptColor(Some(_))) => true,
        (Val::Adjust(Some((m, Some(_)))), Val::Adjust(Some((n, Some(_))))) => m == n,
        (Val::Axes(x), Val::Axes(y)) => zip_axes(x, y, |p, _| p).is_some(),
        (Val::Origin(x, _), Val::Origin(y, _)) => lerp_pair(x, y, 0.5).is_some(),
        (Val::MotionPosition(MotionPosition::Coordinates(x,y)), Val::MotionPosition(MotionPosition::Coordinates(u,v))) =>
            lerp_pair(&(*x,*y),&(*u,*v),0.5).is_some(),
        (Val::MotionRotation(a), Val::MotionRotation(b)) => a.follows_path == b.follows_path,
        (Val::Tracks(x), Val::Tracks(y)) => GridOperation::Interpolate(0.5).tracks(x, y).is_some(),
        (Val::Cis(Some(_), a), Val::Cis(Some(_), b)) => a == b,
        (Val::Tolerance(Some(x)), Val::Tolerance(Some(y))) => lerp_lp(x, y, 0.5).is_some() && !matches!(x, Length::Px(v) if v.is_infinite()) && !matches!(y, Length::Px(v) if v.is_infinite()),
        (Val::L(x), Val::L(y)) => lerp_lp(x, y, 0.5).is_some(),
        (Val::Indent(x, f), Val::Indent(y, g)) => f == g && lerp_lp(x, y, 0.5).is_some(),
        (Val::T(x), Val::T(y)) => lerp_transforms(x, y, 0.5).is_some(),
        (Val::Cp(Some(x), _), Val::Cp(Some(y), _)) => lerp_clip(x, y, 0.5).is_some(),
        (Val::Slice(x, f), Val::Slice(y, g)) => f == g && lerp_slices(x, y, 0.5).is_some(),
        (Val::Biw(x), Val::Biw(y)) => lerp_widths(x, y, 0.5).is_some(),
        (Val::Svg(x), Val::Svg(y)) => lerp_svg(x, y, 0.5).is_some(),
        (Val::Positions(x), Val::Positions(y)) => lerp_positions(x, y, 0.5).is_some(),
        (Val::Sizes(x), Val::Sizes(y)) => zip_lists(x, y, |p, q| lerp_bg_size(p, q, 0.5)).is_some(),
        (Val::FontStyle(k, _), Val::FontStyle(l, _)) => *k != 1 && *l != 1,
        (Val::Chars(x), Val::Chars(y)) => (0..3).all(|i| (x[i] == rabbithole_style::HYPHENATE_AUTO) == (y[i] == rabbithole_style::HYPHENATE_AUTO)),
        (Val::Fl(x), Val::Fl(y)) => lerp_filters(x, y, 0.5).is_some(),
        (Val::Sh(x), Val::Sh(y)) => lerp_shadows(x, y, 0.5).is_some(),
        _ => false,
    }
}

/// Values of animation `a` at time `now` (base values fill keyframes that
/// do not declare a property).
fn animation_values(a: &Animation, base: &ComputedStyle, now: f64) -> Vec<(Prop, Val)> {
    let Some(local) = a.clock.local(now) else { return Vec::new() };
    let local = local - a.delay;
    let active = a.active_duration();
    let fill_back = a.fill == "backwards" || a.fill == "both";
    let fill_fwd = a.fill == "forwards" || a.fill == "both";
    let (iter, progress) = if local < 0.0 {
        if !fill_back {
            return Vec::new();
        }
        (0i64, 0.0f64)
    } else if local >= active {
        if !fill_fwd {
            return Vec::new();
        }
        let n = a.iterations.unwrap_or(1.0);
        let whole = n.floor();
        if n > whole {
            (whole as i64, n - whole)
        } else {
            ((whole as i64 - 1).max(0), 1.0)
        }
    } else if a.duration <= 0.0 {
        (0, 1.0)
    } else {
        ((local / a.duration).floor() as i64, (local % a.duration) / a.duration)
    };
    let reverse = match a.direction.as_str() {
        "reverse" => true,
        "alternate" => iter % 2 == 1,
        "alternate-reverse" => iter % 2 == 0,
        _ => false,
    };
    let p = if reverse { 1.0 - progress } else { progress } as f32;
    // Properties any keyframe animates.
    let mut props: Vec<Prop> = Vec::new();
    for f in &a.frames {
        for (pr, _) in &f.values {
            if !props.contains(pr) {
                props.push(*pr);
            }
        }
    }
    let mut out = Vec::new();
    for pr in props {
        // Keyframes declaring pr, with implicit 0% / 100% from the base.
        let ops = base.animation_composition.as_deref().unwrap_or_default();
        let default = if ops.is_empty() { Composite::Replace } else { ops[a.index % ops.len()] };
        let underlying = get(base, pr);
        let mut ks: Vec<(f32, Val)> = a.frames.iter().filter_map(|f| {
            let (_, value) = f.values.iter().find(|(q, _)| *q == pr)?;
            let composed = match f.composite.unwrap_or(default) {
                Composite::Replace => value.clone(),
                Composite::Add => compose_values(pr, &underlying, value, false),
                Composite::Accumulate => compose_values(pr, &underlying, value, true),
            };
            Some((f.offset, composed))
        }).collect();
        if ks.first().map(|k| k.0 > 0.0).unwrap_or(true) {
            ks.insert(0, (0.0, underlying.clone()));
        }
        if ks.last().map(|k| k.0 < 1.0).unwrap_or(true) {
            ks.push((1.0, underlying));
        }
        let mut j = 0;
        while j + 1 < ks.len() - 1 && p > ks[j + 1].0 {
            j += 1;
        }
        let (o0, v0) = &ks[j];
        let (o1, v1) = &ks[(j + 1).min(ks.len() - 1)];
        let span = (o1 - o0).max(1e-6);
        let local_t = ((p - o0) / span).clamp(0.0, 1.0);
        out.push((pr, interpolate(v0, v1, ease(&a.easing, local_t))));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contain_intrinsic_size_interpolates_only_with_matching_auto() {
        let v = interpolate(&Val::Cis(Some(50.0), false), &Val::Cis(Some(20.0), false), 0.3);
        assert!(matches!(v, Val::Cis(Some(x), false) if (x - 41.0).abs() < 1e-4), "{v:?}");
        let v = interpolate(&Val::Cis(Some(0.0), true), &Val::Cis(Some(10.0), true), 0.5);
        assert!(matches!(v, Val::Cis(Some(x), true) if (x - 5.0).abs() < 1e-4), "{v:?}");
        let v = interpolate(&Val::Cis(Some(5.0), false), &Val::Cis(Some(0.0), false), 2.0);
        assert!(matches!(v, Val::Cis(Some(x), false) if x == 0.0), "{v:?}");
        assert!(!interpolable(&Val::Cis(None, false), &Val::Cis(Some(20.0), false)));
        assert!(!interpolable(&Val::Cis(Some(1.0), true), &Val::Cis(Some(2.0), false)));
    }

    #[test]
    fn easing_curves() {
        assert!((ease(&parse_easing("linear"), 0.3) - 0.3).abs() < 1e-6);
        let e = parse_easing("ease-in-out");
        assert!((ease(&e, 0.5) - 0.5).abs() < 1e-3);
        assert!(ease(&e, 0.1) < 0.1);
        assert_eq!(parse_easing("cubic-bezier(0.4, 0, 0.2, 1)"), Easing::Bezier(0.4, 0.0, 0.2, 1.0));
        assert_eq!(ease(&parse_easing("steps(4, end)"), 0.3), 0.25);
        assert_eq!(ease(&parse_easing("step-start"), 0.01), 1.0);
        assert_eq!(ease(&parse_easing("steps(3, jump-none)"), 0.5), 0.5);
        assert_eq!(ease(&parse_easing("steps(1, jump-both)"), 0.5), 0.5);
        // Linear-equivalent Béziers stay linear.
        assert!((ease(&parse_easing("cubic-bezier(0, 0, 0, 0)"), 0.25) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn rotations_interpolate_3d() {
        let deg = |d: f32| d.to_radians();
        // Same axis: the angle.
        let t = interpolate(&Val::T(vec![TransformOp::Rotate3d(1.0, 0.0, 0.0, 0.0)]), &Val::T(vec![TransformOp::Rotate3d(2.0, 0.0, 0.0, deg(90.0))]), 0.5);
        let Val::T(ops) = t else { panic!() };
        let TransformOp::Rotate3d(x, y, z, a) = ops[0] else { panic!("{ops:?}") };
        assert!((x - 1.0).abs() < 1e-5 && y == 0.0 && z == 0.0 && (a - deg(45.0)).abs() < 1e-5, "{ops:?}");
        // Different axes: quaternion slerp (CSS Transforms 2 example).
        let t = interpolate(&Val::T(vec![TransformOp::Rotate3d(1.0, 1.0, 0.0, deg(90.0))]), &Val::T(vec![TransformOp::Rotate3d(0.0, 1.0, 1.0, deg(180.0))]), 0.5);
        let Val::T(ops) = t else { panic!() };
        let TransformOp::Rotate3d(x, y, z, a) = ops[0] else { panic!("{ops:?}") };
        let n = (x * x + y * y + z * z).sqrt();
        assert!((x / n - 0.3365568).abs() < 1e-3 && (y / n - 0.8125199).abs() < 1e-3 && (z / n - 0.4759632).abs() < 1e-3, "{ops:?}");
        assert!((a - deg(129.094547)).abs() < 1e-3, "{ops:?}");
        // A whole turn about x is no rotation: rotateX(360deg) → rotateZ(90deg)
        // passes through rotateZ(45deg).
        let t = interpolate(&Val::T(vec![TransformOp::Rotate3d(1.0, 0.0, 0.0, deg(360.0))]), &Val::T(vec![TransformOp::Rotate(deg(90.0))]), 0.5);
        let Val::T(ops) = t else { panic!() };
        let TransformOp::Rotate3d(x, y, z, a) = ops[0] else { panic!("{ops:?}") };
        assert!(x.abs() < 1e-5 && y.abs() < 1e-5 && (z - 1.0).abs() < 1e-5 && (a - deg(45.0)).abs() < 1e-4, "{ops:?}");
    }

    #[test]
    fn matrix3d_interpolates_by_decomposition() {
        let m = |ops: &[TransformOp]| rabbithole_style::transform_matrix_3d(ops, 0.0, 0.0);
        let a = vec![TransformOp::Perspective(Some(100.0)), TransformOp::Translate3d(Length::Px(0.0), Length::Px(0.0), 10.0)];
        let b = vec![TransformOp::Scale3d(2.0, 2.0, 2.0)];
        let Val::T(ops) = interpolate(&Val::T(a), &Val::T(b), 0.0) else { panic!() };
        // Equal up to the homogeneous scale.
        let (r, e) = (m(&ops), m(&[TransformOp::Perspective(Some(100.0)), TransformOp::Translate3d(Length::Px(0.0), Length::Px(0.0), 10.0)]));
        assert!(r.iter().zip(e.iter()).all(|(p, q)| (p / r[15] - q / e[15]).abs() < 1e-4), "{r:?} {e:?}");
    }

    #[test]
    fn discrete_properties_copy_keyframe_values() {
        let mut declared = Vec::new();
        props_declared("overflow", &mut declared);
        props_declared("float", &mut declared);
        props_declared("Float", &mut declared);
        assert_eq!(declared, vec![Prop::Discrete("overflow-x"), Prop::Discrete("overflow-y"), Prop::Discrete("float")]);
        let mut right = ComputedStyle::initial();
        right.float = rabbithole_style::Float::Right;
        let (a, b) = (get(&ComputedStyle::initial(), Prop::Discrete("float")), get(&right, Prop::Discrete("float")));
        assert!(!interpolable(&a, &b));
        let mut s = ComputedStyle::initial();
        set(&mut s, Prop::Discrete("float"), &interpolate(&a, &b, 0.6));
        assert_eq!(s.float, rabbithole_style::Float::Right);
        set(&mut s, Prop::Discrete("float"), &interpolate(&a, &b, 0.4));
        assert_eq!(s.float, rabbithole_style::Float::None);
    }

    #[test]
    fn path_data_keeps_its_commands() {
        use rabbithole_style::{BasicShape, ShapeCommand};
        let Some(BasicShape::Shape { from, cmds, .. }) = path_data_as_shape(false, "M10 10 h 5 L 1,2 a 30,30 30 1,1 15,-5 z") else { panic!() };
        assert_eq!(from, (Length::Px(10.0), Length::Px(10.0)));
        assert_eq!(cmds[0], ShapeCommand::HLine { by: true, x: Length::Px(5.0) });
        assert_eq!(cmds[1], ShapeCommand::Line { by: false, x: Length::Px(1.0), y: Length::Px(2.0) });
        assert!(matches!(cmds[2], ShapeCommand::Arc { by: true, cw: true, large: true, .. }));
        assert_eq!(cmds[3], ShapeCommand::Close);
        assert!(path_data_as_shape(false, "M 0 0 z 5").is_none());
    }

    #[test]
    fn font_values_interpolate() {
        let mut s = ComputedStyle::initial();
        set(&mut s, Prop::FontWeight, &interpolate(&Val::F(100.0), &Val::F(900.0), 0.3));
        assert_eq!(s.font_weight, 340);
        set(&mut s, Prop::FontStretch, &interpolate(&Val::F(100.0), &Val::F(200.0), -2.0));
        assert_eq!(s.font_stretch, 0.0);
        let axes = |v: &[([u8; 4], f32)]| Val::Axes(axes_of(v));
        assert_eq!(interpolate(&axes(&[(*b"wght", 100.0), (*b"wdth", 50.0)]), &axes(&[(*b"wdth", 150.0), (*b"wght", 300.0)]), 0.5), axes(&[(*b"wdth", 100.0), (*b"wght", 200.0)]));
        assert!(!interpolable(&axes(&[(*b"wght", 1.0)]), &axes(&[(*b"wdth", 1.0)])));
        let mut declared = Vec::new();
        props_declared("font", &mut declared);
        assert!(declared.contains(&Prop::FontWeight) && declared.contains(&Prop::Discrete("font-variant-caps")));
    }

    #[test]
    fn filters_pad_accumulate_and_clamp() {
        use rabbithole_style::FilterOp::*;
        // The shorter list takes the identities of the longer one's tail.
        assert_eq!(lerp_filters(&[Brightness(0.5)], &[Brightness(0.0), Brightness(1.5)], 0.25), Some(vec![Brightness(0.375), Brightness(1.125)]));
        assert_eq!(lerp_filters(&[Blur(1.0)], &[Sepia(1.0)], 0.5), None);
        assert!(interpolable(&Val::Fl(vec![]), &Val::Fl(vec![HueRotate(1.0)])));
        // Amounts whose identity is 1 accumulate as a + b - 1; the result is
        // clamped only when applied.
        assert_eq!(accumulate_values(&Val::Fl(vec![Brightness(0.25)]), &Val::Fl(vec![Brightness(0.5)])), Val::Fl(vec![Brightness(-0.25)]));
        assert_eq!(add_values(&Val::Fl(vec![Blur(1.0)]), &Val::Fl(vec![Blur(2.0)])), Val::Fl(vec![Blur(1.0), Blur(2.0)]));
        let mut s = ComputedStyle::initial();
        set(&mut s, Prop::Filter, &Val::Fl(vec![Sepia(-1.0), Brightness(-0.25), Blur(-2.0)]));
        assert_eq!(s.filters, vec![Sepia(0.0), Brightness(0.0), Blur(0.0)]);
    }

    #[test]
    fn shadows_interpolate_pairwise() {
        use rabbithole_style::Shadow;
        let black = Shadow { x: 100.0, y: 0.0, blur: 0.0, spread: 0.0, color: rabbithole_gfx::Color::BLACK, inset: false, wide: false };
        let lime = Shadow { color: rabbithole_gfx::Color::rgb(0, 255, 0), ..black };
        let mid = lerp_shadows(&[black], &[lime], 0.5).unwrap();
        assert_eq!(mid[0].color, rabbithole_gfx::Color::rgb(0, 128, 0));
        let fade = lerp_shadows(&[], &[lime], 0.5).unwrap();
        assert_eq!((fade[0].x, fade[0].color.a), (50.0, 128));
        let inset = Shadow { inset: true, ..lime };
        assert!(lerp_shadows(&[black], &[inset], 0.5).is_none());
        // Premultiplied channels divide by the clamped alpha.
        let out = lerp_shadows(&[lime], &[], -0.3).unwrap();
        assert_eq!(out[0].color, rabbithole_gfx::Color::rgb(0, 255, 0));
        // A color that is not legacy interpolates in Oklab.
        let wide = Shadow { color: rabbithole_gfx::Color::WHITE, wide: true, ..black };
        let mid = lerp_shadows(&[black], &[wide], 0.6).unwrap();
        assert_eq!(mid[0].color, rabbithole_gfx::Color::rgb(128, 128, 128));
        // Adding shadows appends them.
        assert_eq!(add_values(&Val::Sh(vec![black]), &Val::Sh(vec![lime])), Val::Sh(vec![black, lime]));
    }

    #[test]
    fn interpolation() {
        assert_eq!(interpolate(&Val::F(0.0), &Val::F(1.0), 0.25), Val::F(0.25));
        assert_eq!(interpolate(&Val::L(Length::Px(0.0)), &Val::L(Length::Px(100.0)), 0.5), Val::L(Length::Px(50.0)));
        assert_eq!(interpolate(&Val::L(Length::Auto), &Val::L(Length::Px(100.0)), 0.4), Val::L(Length::Auto));
        let t = interpolate(&Val::T(vec![]), &Val::T(vec![TransformOp::Rotate(1.0)]), 0.5);
        assert_eq!(t, Val::T(vec![TransformOp::Rotate(0.5)]));
        assert_eq!(interpolate(&Val::V(Visibility::Visible, false), &Val::V(Visibility::Hidden, false), 0.9), Val::V(Visibility::Visible, false));
        assert_eq!(interpolate(&Val::V(Visibility::Hidden, true), &Val::V(Visibility::Visible, false), 0.1), Val::V(Visibility::Visible, false));
        assert_eq!(interpolate(&Val::V(Visibility::Hidden, true), &Val::V(Visibility::Hidden, false), 0.4), Val::V(Visibility::Hidden, true));
        // Mixed units interpolate through calc().
        let t = interpolate(&Val::T(vec![TransformOp::Translate(Length::Px(50.0), Length::Px(0.0))]), &Val::T(vec![TransformOp::Translate(Length::Percent(50.0), Length::Px(0.0))]), 0.5);
        assert_eq!(t, Val::T(vec![TransformOp::Translate(Length::Calc(25.0, 25.0), Length::Px(0.0))]));
        // Different functions: decomposed matrices, the short way around.
        let Val::T(ops) = interpolate(&Val::T(vec![TransformOp::Matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0])]), &Val::T(vec![TransformOp::Rotate(std::f32::consts::FRAC_PI_2)]), 0.5) else { panic!() };
        let TransformOp::Matrix(m) = ops[0] else { panic!("{ops:?}") };
        let h = std::f32::consts::FRAC_1_SQRT_2;
        for (x, y) in m.iter().zip([h, h, -h, h, 0.0, 0.0]) {
            assert!((x - y).abs() < 1e-5, "{m:?}");
        }
        // Lists padded with identity functions.
        let t = interpolate(&Val::T(vec![TransformOp::Scale(2.0, 2.0)]), &Val::T(vec![TransformOp::Scale(4.0, 4.0), TransformOp::Rotate(1.0)]), 0.5);
        assert_eq!(t, Val::T(vec![TransformOp::Scale(3.0, 3.0), TransformOp::Rotate(0.5)]));
        // Progress outside [0, 1] extrapolates; integers round, halves up.
        assert_eq!(interpolate(&Val::Int(Some(-2)), &Val::Int(Some(4)), 1.5), Val::Int(Some(7)));
        assert_eq!(interpolate(&Val::Int(Some(0)), &Val::Int(Some(5)), -0.3), Val::Int(Some(-1)));
        assert_eq!(interpolate(&Val::Int(None), &Val::Int(Some(5)), 0.3), Val::Int(None));
        assert_eq!(interpolate(&Val::LineHeight(None, Some(1.0)), &Val::LineHeight(None, Some(2.0)), -2.0), Val::LineHeight(None, Some(0.0)));
        assert_eq!(interpolate(&Val::LineHeight(Some(10.0), None), &Val::LineHeight(None, Some(2.0)), 0.6), Val::LineHeight(None, Some(2.0)));
        let r = |h: f32, v: f32| Val::Radius((Length::Px(h), Length::Px(v)));
        assert_eq!(interpolate(&r(10.0, 20.0), &r(20.0, 40.0), 2.0), r(30.0, 60.0));
        assert_eq!(snap_line_width(0.4), 1.0);
        assert_eq!(snap_line_width(2.98), 2.0);
    }

    #[test]
    fn script_keyframe_intervals_and_composite() {
        let base = ComputedStyle::initial();
        let kf = |offset: f32, v: f32, easing: Easing, composite: Option<Composite>| ScriptKeyframe { offset, easing, composite, values: vec![(Prop::Opacity, Val::F(v))] };
        let frames = vec![kf(0.0, 0.0, Easing::Linear, None), kf(0.5, 1.0, Easing::Steps(1, false, 0), None), kf(1.0, 0.0, Easing::Linear, None)];
        let at = |p: f64, c: Composite| script_effect_values(&frames, p, c, &base, 0)[0].1.clone();
        assert_eq!(at(0.25, Composite::Replace), Val::F(0.5));
        // steps(1) on the second interval holds its start value.
        assert_eq!(at(0.75, Composite::Replace), Val::F(1.0));
        assert_eq!(at(1.0, Composite::Replace), Val::F(0.0));
        // Extrapolated below 0 from the first interval.
        assert_eq!(at(-0.5, Composite::Replace), Val::F(-1.0));
        // add: composited with the underlying value (opacity 1).
        assert_eq!(at(0.25, Composite::Add), Val::F(1.5));
        // A missing 0% keyframe takes the underlying value.
        let single = vec![kf(1.0, 0.0, Easing::Linear, None)];
        assert_eq!(script_effect_values(&single, 0.5, Composite::Replace, &base, 0)[0].1, Val::F(0.5));
    }
}
