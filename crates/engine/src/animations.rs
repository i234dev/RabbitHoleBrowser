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
use rabbithole_gfx::fxhash::FxHashMap;
use std::rc::Rc;

use rabbithole_dom::NodeId;
use rabbithole_gfx::{path::SvgPathCommand, Color};
use rabbithole_script::{key_node, key_pseudo, EventDetail, EventInit};
use rabbithole_style::{BorderImageWidth, AlignFlags, ContentDistribution, ItemAlign, BasicShape, ClipPath, ComputedStyle, ControlPoint, FilterOp, Length, ShapeCommand, ShapeRadius, TransformOp, Visibility};

use crate::scripting::ScriptOutcome;
use crate::timelines;
use rabbithole_style::props::timeline::{RangeEdge, TimelineSpec};
use crate::{Engine, Page};

#[path = "animated_variables.rs"]
mod custom;

/// Animatable properties. Only custom property keys own their names.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Prop {
    Custom(Rc<custom::Property>),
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
    BorderShape,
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
    BaselineShift,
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
    Zoom,
    Corner(u8),
    BorderTopLeftRadius,
    BorderTopRightRadius,
    BorderBottomRightRadius,
    BorderBottomLeftRadius,
    BoxShadow,
    TextShadow,
    BorderImageSource,
    BorderImageSlice,
    ImageBorderWidth,
    BorderImageOutset,
    AspectRatio,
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
    TextUnderlineOffset,
    TextDecorationThickness,
    TextDecorationInset,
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
    TextDecorationColor,
    TextEmphasisColor,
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
    ("path-length", SvgKind::Length, "none"),
    ("d", SvgKind::Path, "none"),
    ("stroke-color", SvgKind::Paint, "transparent"),
    ("fill-color", SvgKind::Paint, "black"),
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum SvgKind {
    Length,
    List,
    Number,
    Opacity,
    Paint,
    Path,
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
    /// Command letters distinguish e.g. H and V even when their
    /// resolved graphics segments are both LineTo. Samples share endpoints.
    Path(Rc<Vec<SvgPathCommand>>),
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
    let declared = s.svg_props.iter().find(|(n, _)| n == name).map(|(_, t)| t);
    if kind == SvgKind::Path {
        if let Some(data) = declared.and_then(|t| rabbithole_style::cascade::svg_path_string(t)) {
            let mut path = Vec::new();
            if rabbithole_gfx::path::visit_svg_path(data, |cmd| path.push(cmd)).is_some() {
                return SvgVal::Path(Rc::new(path));
            }
        }
        return SvgVal::Tokens(svg_tokens(initial));
    }
    let tokens = match declared.cloned() {
        Some(t) if !matches!(values::components(&t).as_slice(), [c] if values::ident(c).is_some_and(|k| matches!(k.as_str(), "initial" | "inherit" | "unset" | "revert" | "revert-layer"))) => t,
        None if rabbithole_style::cascade::svg_paint_for_color(name).is_some() => {
            // A color longhand may start at the color supplied by fill
            // or stroke. A paint URL without a fallback has no color.
            let paint = rabbithole_style::cascade::svg_paint_for_color(name).unwrap();
            match s.svg_props.iter().find(|(n, _)| n == paint) {
                Some((_, value)) if !values::is_ident(value, "initial") => {
                    let parts = values::components(value);
                    let color = parts.last().copied().unwrap_or_default();
                    if values::is_ident(color, "none") || rabbithole_style::cascade::svg_paint_url(color).is_some() {
                        svg_tokens("transparent")
                    } else {
                        color.to_vec()
                    }
                }
                _ => svg_tokens(initial),
            }
        }
        _ => svg_tokens(initial),
    };
    let comps = values::components(&tokens);
    let font = s.computed_font_size();
    let len = |c: &[rabbithole_css::Token]| -> Option<Length> {
        if let [rabbithole_css::Token::Number(n, _)] = c {
            return Some(Length::Px(*n as f32));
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
        (SvgKind::Number, [[rabbithole_css::Token::Number(n, _)]]) => Some(SvgVal::Num(*n as f32)),
        (SvgKind::Opacity, [c]) => values::computed_opacity(c).map(SvgVal::Num),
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
        SvgVal::Len(l) => len(l, matches!(name, "stroke-width" | "path-length")),
        SvgVal::List(l) if l.is_empty() => "none".to_string(),
        SvgVal::List(l) => l.iter().map(|l| len(l, true)).collect::<Vec<_>>().join(", "),
        SvgVal::Num(n) => num(if kind == SvgKind::Opacity { n.clamp(0.0, 1.0) } else if name == "stroke-miterlimit" { n.max(1.0) } else { *n }),
        SvgVal::Color(c) => format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, num(f32::from(c.a) / 255.0)),
        SvgVal::Wide(a) => a.to_css(),
        SvgVal::Path(path) => {
            use rabbithole_css::Token;
            let mut d = String::new();
            for cmd in path.iter() {
                if !d.is_empty() { d.push(' '); }
                cmd.append_absolute(&mut d);
            }
            return set_svg_tokens(s, name, vec![Token::Function("path".into()), Token::String(d), Token::CloseParen]);
        }
        SvgVal::Tokens(t) => return set_svg_tokens(s, name, t.clone()),
    };
    set_svg_tokens(s, name, svg_tokens(&text));
}

fn set_svg_tokens(s: &mut ComputedStyle, name: &str, t: Vec<rabbithole_css::Token>) {
    match s.svg_props.iter_mut().find(|(n, _)| n == name) {
        Some(slot) => slot.1 = t,
        None => s.svg_props.push((name.to_string(), t)),
    }
}

/// The number of a computed `<percentage>`.
fn percentage(css: &str) -> Option<f32> {
    css.strip_suffix('%')?.parse().ok()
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

fn compatible_svg_paths(a: &[SvgPathCommand], b: &[SvgPathCommand]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(p, q)| p.letter == q.letter)
}

fn lerp_svg(a: &SvgVal, b: &SvgVal, t: f32) -> Option<SvgVal> {
    Some(match (a, b) {
        (SvgVal::Path(x), SvgVal::Path(y)) if compatible_svg_paths(x, y) => {
            if t == 0.0 { return Some(a.clone()); }
            if t == 1.0 { return Some(b.clone()); }
            let mut path = Vec::with_capacity(x.len());
            for (p, q) in x.iter().zip(y.iter()) {
                path.push(SvgPathCommand {
                    letter: p.letter,
                    segment: lerp_seg(&p.segment, &q.segment, t)?,
                    rotation_degrees: lerp(p.rotation_degrees, q.rotation_degrees, t),
                });
            }
            SvgVal::Path(Rc::new(path))
        }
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
    "clear", "object-fit", "resize", "user-select", "flex-wrap", "list-style-position", "list-style-image", "text-overflow",
    "word-break", "overflow-wrap", "text-decoration-style", "overscroll-behavior-x", "overscroll-behavior-y",
    "box-decoration-break", "isolation", "mix-blend-mode", "image-rendering", "outline-style", "hyphens", "text-justify", "text-align-last",
    "float", "position", "flex-direction", "box-sizing", "text-align", "white-space", "text-transform",
    "list-style-type", "overflow-x", "overflow-y", "pointer-events", "table-layout", "border-collapse",
    "caption-side", "empty-cells", "font-variant-caps", "font-variant-ligatures", "font-variant-position",
    "font-variant-numeric", "font-variant-east-asian", "font-variant-alternates", "font-kerning", "font-feature-settings",
    "font-language-override", "counter-reset", "counter-increment", "counter-set", "image-orientation", "quotes", "content",
    "font-synthesis-weight", "font-synthesis-style", "font-synthesis-small-caps", "font-synthesis-position",
    "text-underline-position", "text-emphasis-position", "text-emphasis-style", "hyphenate-character", "text-decoration-skip-ink", "line-break",
    "text-wrap-style", "row-rule-style", "column-rule-break", "row-rule-break", "column-rule-visibility-items",
    "row-rule-visibility-items", "rule-overlap", "font-palette", "dynamic-range-limit",
    "border-top-style", "border-right-style", "border-bottom-style", "border-left-style", "backface-visibility",
    "background-image", "background-clip", "background-origin", "background-attachment", "background-repeat", "background-blend-mode", "cursor", "font-family", "text-decoration-line",
    "border-image-repeat", "mask-border-repeat", "mask-border-mode",
    "mask-composite", "mask-mode", "mask-repeat", "position-try-fallbacks", "position-try-order", "transform-box",
    "transform-style", "display", "overflow-clip-margin",
    // (rabbithole_style::props::keyword_props.)
    "alignment-baseline", "baseline-source", "block-step-align", "block-step-insert", "block-step-round", "block-step-size",
    "buffered-rendering", "dominant-baseline", "field-sizing", "interactivity", "font-variant-emoji", "font-optical-sizing", "hanging-punctuation", "ime-mode",
    "initial-letter", "math-shift", "math-style", "mask-type", "print-color-adjust", "ruby-align", "scroll-snap-align",
    "scroll-snap-stop", "scroll-snap-type", "scrollbar-gutter", "scrollbar-width", "shape-rendering", "text-box-edge",
    "text-box-trim", "text-decoration-skip", "text-group-align", "text-rendering", "text-spacing-trim", "touch-action",
    "view-transition-class", "view-transition-name", "view-transition-group", "content-visibility",
    "scroll-axis-lock", "scroll-marker-group", "scroll-target-group", "color-scheme", "forced-color-adjust", "text-size-adjust",
];

const FONT_DISCRETE: &[&str] = &["font-family", "font-variant-caps", "font-variant-ligatures", "font-variant-position", "font-variant-numeric", "font-variant-east-asian", "font-variant-alternates", "font-kerning", "font-language-override"];

/// The properties a declaration of `name` animates.
fn props_declared(name: &str, out: &mut Vec<Prop>) {
    let before = out.len();
    for p in ALL {
        if !out.contains(p) && p.covered_by(name) {
            out.push(p.clone());
        }
    }
    const VARIANT: &[&str] = &["font-variant-caps", "font-variant-ligatures", "font-variant-position", "font-variant-numeric", "font-variant-east-asian", "font-variant-alternates"];
    let lower = name.trim().to_ascii_lowercase();
    let discrete: &[&str] = match lower.as_str() {
        "word-wrap" => &["overflow-wrap"],
        "overflow" => &["overflow-x", "overflow-y"],
        "overscroll-behavior" => &["overscroll-behavior-x", "overscroll-behavior-y"],
        "font-variant" => VARIANT,
        "font" => FONT_DISCRETE,
        "flex-flow" => &["flex-direction", "flex-wrap"],
        "text-decoration" => &["text-decoration-line", "text-decoration-style"],
        "text-emphasis" => &["text-emphasis-style"],
        "font-synthesis" => &["font-synthesis-weight", "font-synthesis-style", "font-synthesis-small-caps", "font-synthesis-position"],
        "border-style" | "border" => &["border-top-style", "border-right-style", "border-bottom-style", "border-left-style"],
        "border-top" => &["border-top-style"],
        "border-right" => &["border-right-style"],
        "border-bottom" => &["border-bottom-style"],
        "border-left" => &["border-left-style"],
        "outline" => &["outline-style"],
        "position-try" => &["position-try-order", "position-try-fallbacks"],
        "list-style" => &["list-style-type", "list-style-position", "list-style-image"],
        "background" => &["background-image", "background-clip", "background-origin", "background-attachment", "background-repeat", "background-blend-mode"],
        "mask" => &["mask-mode", "mask-repeat", "mask-composite"],
        "color-adjust" => &["print-color-adjust"],
        "-webkit-text-size-adjust" | "-moz-text-size-adjust" | "-ms-text-size-adjust" => &["text-size-adjust"],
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
    name: &'static str,
    css: String,
    style: Rc<ComputedStyle>,
    /// The value that hides the element (`display: none`,
    /// `content-visibility: hidden`): against another value it flips at any
    /// progress strictly between 0 and 1 (CSS Display 4, CSS Contain 2).
    hiding: Option<&'static str>,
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
    Prop::BorderShape,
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
    Prop::BaselineShift,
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
    Prop::Zoom,
    Prop::Corner(0),
    Prop::Corner(1),
    Prop::Corner(2),
    Prop::Corner(3),
    Prop::BorderTopLeftRadius,
    Prop::BorderTopRightRadius,
    Prop::BorderBottomRightRadius,
    Prop::BorderBottomLeftRadius,
    Prop::BoxShadow,
    Prop::TextShadow,
    Prop::BorderImageSource,
    Prop::BorderImageSlice,
    Prop::ImageBorderWidth,
    Prop::BorderImageOutset,
    Prop::AspectRatio,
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
    Prop::Svg(21), Prop::Svg(22), Prop::Svg(23), Prop::Svg(24), Prop::Svg(25),
    Prop::MaskPosition,
    Prop::MaskImage,
    Prop::OutlineColor,
    Prop::TabSize,
    Prop::TextUnderlineOffset,
    Prop::TextDecorationThickness,
    Prop::TextDecorationInset,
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
    Prop::TextDecorationColor,
    Prop::TextEmphasisColor,
];

impl Prop {
    fn name(&self) -> &str {
        match *self {
            Prop::Custom(ref key) => &key.name,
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
            Prop::BorderShape => "border-shape",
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
            Prop::BaselineShift => "baseline-shift",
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
            Prop::Zoom => "zoom",
            Prop::FlexShrink => "flex-shrink",
            Prop::Corner(i) => ["corner-top-left-shape", "corner-top-right-shape",
                "corner-bottom-right-shape", "corner-bottom-left-shape"][i as usize],
            Prop::BorderTopLeftRadius => "border-top-left-radius",
            Prop::BorderTopRightRadius => "border-top-right-radius",
            Prop::BorderBottomRightRadius => "border-bottom-right-radius",
            Prop::BorderBottomLeftRadius => "border-bottom-left-radius",
            Prop::BoxShadow => "box-shadow",
            Prop::TextShadow => "text-shadow",
            Prop::BorderImageSource => "border-image-source",
            Prop::BorderImageSlice => "border-image-slice",
            Prop::ImageBorderWidth => "border-image-width",
            Prop::BorderImageOutset => "border-image-outset",
            Prop::AspectRatio => "aspect-ratio",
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
            Prop::TextUnderlineOffset => "text-underline-offset",
            Prop::TextDecorationThickness => "text-decoration-thickness",
            Prop::TextDecorationInset => "text-decoration-inset",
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
            Prop::TextDecorationColor => "text-decoration-color",
            Prop::TextEmphasisColor => "text-emphasis-color",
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
    fn covered_by(&self, name: &str) -> bool {
        let name = name.trim();
        if let Prop::Custom(key) = self {
            return name == &*key.name || name.eq_ignore_ascii_case("all");
        }
        if name.eq_ignore_ascii_case("all") || name.eq_ignore_ascii_case(self.name()) {
            return true;
        }
        self.covered_by_lower(&name.to_ascii_lowercase())
    }

    /// [`Prop::covered_by`] for a trimmed, lowercase name.
    fn covered_by_lower(&self, n: &str) -> bool {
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
            "corner-shape" => matches!(self, Corner(_)),
            "corner-top-shape" => matches!(self, Corner(0 | 1)),
            "corner-right-shape" => matches!(self, Corner(1 | 2)),
            "corner-bottom-shape" => matches!(self, Corner(2 | 3)),
            "corner-left-shape" => matches!(self, Corner(0 | 3)),
            "border-radius" => matches!(self, BorderTopLeftRadius | BorderTopRightRadius | BorderBottomRightRadius | BorderBottomLeftRadius),
            "outline" => matches!(self, OutlineWidth | OutlineColor),
            "text-decoration" => *self == TextDecorationColor,
            "text-emphasis" => *self == TextEmphasisColor,
            "-moz-tab-size" => *self == TabSize,
            "flex" => matches!(self, FlexGrow | FlexShrink | FlexBasis),
            "-webkit-flex-basis" => *self == FlexBasis,
            "mask" => matches!(self, MaskPosition | MaskImage),
            "mask-position-x" | "mask-position-y" => *self == MaskPosition,
            "border-image" | "-webkit-border-image" => matches!(self, BorderImageSource | BorderImageSlice | ImageBorderWidth | BorderImageOutset | Discrete("border-image-repeat")),
            "mask-border" => matches!(self, MaskBorderSource | MaskBorderSlice | MaskBorderWidth | MaskBorderOutset | Discrete("mask-border-repeat" | "mask-border-mode")),
            "inset" => matches!(self, Top | Right | Bottom | Left),
            "background" => matches!(self, BackgroundColor | BackgroundPosition | BackgroundSize),
            "background-position-x" | "background-position-y" => *self == BackgroundPosition,
            "font" => matches!(self, FontSize | LineHeight | FontWeight | FontStretch | FontSizeAdjust | FontVariationSettings | FontStyle)
                || matches!(self, Discrete(name) if FONT_DISCRETE.contains(name)),
            "font-width" => *self == FontStretch,
            "columns" => matches!(self, ColumnCount | ColumnWidth | ColumnHeight | ColumnWrap),
            "gap" | "grid-gap" => matches!(self, ColumnGap | RowGap),
            "grid-column-gap" => *self == ColumnGap,
            "grid-row-gap" => *self == RowGap,
            "contain-intrinsic-size" => matches!(self, ContainIntrinsicWidth | ContainIntrinsicHeight),
            "contain-intrinsic-inline-size" => *self == ContainIntrinsicWidth,
            "contain-intrinsic-block-size" => *self == ContainIntrinsicHeight,
            "page-break-before" => *self == BreakBefore,
            "page-break-after" => *self == BreakAfter,
            "page-break-inside" => *self == BreakInside,
            "column-rule" => matches!(self, ColumnRuleWidth | ColumnRuleColor | ColumnRuleStyle),
            n if matches!(self, ColumnRuleWidth | ColumnRuleColor | ColumnRuleStyle | RowRuleWidth | RowRuleColor | RuleInset(..)) && rabbithole_style::props::gaps::property(n).is_some() => {
                rabbithole_style::props::gaps::longhands(n).is_some_and(|l| l.contains(&self.name()))
            }
            // Flow-relative properties, as in horizontal-tb, ltr text.
            "inline-size" => *self == Width,
            "block-size" => *self == Height,
            "min-inline-size" => *self == MinWidth,
            "min-block-size" => *self == MinHeight,
            "max-inline-size" => *self == MaxWidth,
            "max-block-size" => *self == MaxHeight,
            "margin-block-start" => *self == MarginTop,
            "margin-block-end" => *self == MarginBottom,
            "margin-inline-start" => *self == MarginLeft,
            "margin-inline-end" => *self == MarginRight,
            "margin-block" => matches!(self, MarginTop | MarginBottom),
            "margin-inline" => matches!(self, MarginLeft | MarginRight),
            "padding-block-start" => *self == PaddingTop,
            "padding-block-end" => *self == PaddingBottom,
            "padding-inline-start" => *self == PaddingLeft,
            "padding-inline-end" => *self == PaddingRight,
            "padding-block" => matches!(self, PaddingTop | PaddingBottom),
            "padding-inline" => matches!(self, PaddingLeft | PaddingRight),
            "inset-block-start" => *self == Top,
            "inset-block-end" => *self == Bottom,
            "inset-inline-start" => *self == Left,
            "inset-inline-end" => *self == Right,
            "inset-block" => matches!(self, Top | Bottom),
            "inset-inline" => matches!(self, Left | Right),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Val {
    Custom(Rc<custom::Value>),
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
    /// `border-shape` (`None` = `none`).
    Bsh(Option<std::sync::Arc<rabbithole_style::BorderShape>>),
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
    /// `vertical-align`: the value, whose length is the pixel part of the
    /// shift, and the percentage of the line height added to it.
    VerticalAlign(rabbithole_style::VerticalAlign, f32),
    BaselineShift(rabbithole_style::props::keyword_props::BaselineShift),
    Corner(rabbithole_style::CornerShape),
    /// A corner radius (horizontal, vertical).
    Radius((Length, Length)),
    /// `box-shadow` / `text-shadow`.
    Sh(Vec<rabbithole_style::Shadow>),
    /// An image (discrete).
    Img(rabbithole_style::BackgroundImage),
    /// A border image slice: (top, right, bottom, left) numbers (`Px`) or
    /// percentages, and `fill`.
    Ratio(Option<(f32, f32)>, bool),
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
    /// `text-underline-offset` (with the font size its percentage is of).
    Uo(rabbithole_style::UnderlineOffset, f32),
    /// `text-decoration-thickness`: a length, or `auto` / `from-font` (`None`, flag).
    Thick(Option<f32>, bool, Option<f32>),
    /// `text-decoration-inset` (start, end) and whether it is `auto` (the pair
    /// then holds the length `auto` stands for).
    Ins((Length, Length), bool),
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
        // (The lists as written: their length does not follow the image count.)
        BackgroundSize => Val::Sizes(match s.background_spec.as_deref().and_then(|b| b.size.as_ref()).filter(|v| !v.is_empty()) {
            Some(list) => list.clone(),
            None => vec![s.background_layers.first().map_or(rabbithole_style::BackgroundSize::Auto, |l| l.size)],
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

/// Rays combine only when their size and containment agree and both
/// either have a position or omit it. The caller checks the reference box.
fn combine_ray(
    a: &rabbithole_style::props::motion::Ray,
    b: &rabbithole_style::props::motion::Ray,
    progress: Option<f32>,
) -> Option<rabbithole_style::props::motion::Ray> {
    if a.size != b.size || a.contain != b.contain {
        return None;
    }
    let at = match (&a.at, &b.at) {
        (None, None) => None,
        (Some(p), Some(q)) => Some(match progress {
            Some(t) => lerp_pair(p, q, t)?,
            None => add_pair(p, q)?,
        }),
        _ => return None,
    };
    let angle = match progress {
        Some(t) => lerp(a.angle, b.angle, t),
        None => a.angle + b.angle,
    };
    Some(rabbithole_style::props::motion::Ray { angle, at, ..*a })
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
        Custom(key) => custom::get(s, &key),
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
        BorderShape => Val::Bsh(s.border_shape.clone()),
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
        VerticalAlign => match rabbithole_style::props::keyword_props::relative_shift(s) {
            Some((px, percent)) if matches!(s.vertical_align, rabbithole_style::VerticalAlign::Length(_)) => Val::VerticalAlign(rabbithole_style::VerticalAlign::Length(px), percent),
            _ => Val::VerticalAlign(s.vertical_align, 0.0),
        },
        BaselineShift => Val::BaselineShift(rabbithole_style::props::keyword_props::baseline_shift(s).unwrap_or(rabbithole_style::props::keyword_props::BaselineShift::Length(0.0))),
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
        Zoom => Val::F(s.zoom),
        FlexShrink => Val::F(s.flex_shrink),
        Corner(i) => Val::Corner(s.corner_shape[i as usize]),
        BorderTopLeftRadius => Val::Radius(s.border_radii[0]),
        BorderTopRightRadius => Val::Radius(s.border_radii[1]),
        BorderBottomRightRadius => Val::Radius(s.border_radii[2]),
        BorderBottomLeftRadius => Val::Radius(s.border_radii[3]),
        BoxShadow => Val::Sh(s.box_shadow.clone()),
        TextShadow => Val::Sh(s.text_shadow.clone()),
        AspectRatio => Val::Ratio(s.aspect_ratio_terms, s.aspect_ratio_auto),
        BorderImageSource | BorderImageSlice | ImageBorderWidth | BorderImageOutset
        | MaskBorderSource | MaskBorderSlice | MaskBorderWidth | MaskBorderOutset => {
            let default;
            let image = if matches!(p, BorderImageSource | BorderImageSlice | ImageBorderWidth | BorderImageOutset) {
                // Initial slices and widths differ between the two shorthands.
                match s.border_image.as_deref() {
                    Some(border) => border,
                    None => {
                        default = rabbithole_style::BorderImage::default();
                        &default
                    }
                }
            } else {
                match s.mask_border.as_ref() {
                    Some(mask) => &mask.image,
                    None => {
                        default = rabbithole_style::MaskBorder::default().image;
                        &default
                    }
                }
            };
            match p {
                BorderImageSource | MaskBorderSource => Val::Img(image.source.clone()),
                BorderImageSlice | MaskBorderSlice => Val::Slice(image.slice, image.fill),
                ImageBorderWidth | MaskBorderWidth => Val::Biw(image.width),
                _ => Val::Biw(image.outset),
            }
        }
        Svg(i) => Val::Svg(svg_get(s, i as usize)),
        MaskImage => Val::Imgs(s.mask_layers.iter().map(|l| l.image.clone()).collect()),
        MaskPosition => Val::Positions(if s.mask_layers.is_empty() { vec![(Length::Percent(0.0), Length::Percent(0.0))] } else { s.mask_layers.iter().map(|l| l.position).collect() }),
        Cx | Cy | R | Rx | Ry | X | Y => Val::L(s.svg_geometry.as_deref().copied().unwrap_or_default().get(p.name()).unwrap_or(Length::Px(0.0))),
        OutlineColor => Val::C(s.outline_color.unwrap_or(s.color)),
        TabSize => Val::Tab(s.tab_size, s.tab_size_length),
        TextUnderlineOffset => Val::Uo(s.text_underline_offset, s.font_size),
        TextDecorationThickness => Val::Thick(s.text_decoration_thickness, s.text_decoration_thickness_from_font, s.text_decoration_thickness_pct),
        TextDecorationInset => Val::Ins(s.text_decoration_inset, s.text_decoration_inset_auto),
        ObjectPosition => Val::Pair(s.object_position),
        TransformOrigin => Val::Origin(s.transform_origin, s.transform3d.as_ref().map_or(0.0, |t| t.origin_z)),
        PerspectiveOrigin => Val::Pair(s.transform3d.as_ref().map_or((Length::Percent(50.0), Length::Percent(50.0)), |t| t.perspective_origin)),
        FontWeight => Val::F(s.computed_font_weight()),
        FontStretch => Val::F(s.font_stretch),
        FontSizeAdjust => Val::Adjust(s.font_size_adjust),
        FontVariationSettings => Val::Axes(axes_of(&s.font_variation_settings)),
        RowGap => Val::Tolerance((!s.row_gap_normal).then_some(s.row_gap)),
        ContainIntrinsicWidth => Val::Cis(s.contain_intrinsic_width, s.contain_intrinsic_width_auto),
        ContainIntrinsicHeight => Val::Cis(s.contain_intrinsic_height, s.contain_intrinsic_height_auto),
        FlexBasis => Val::Basis(s.computed_flex_basis(), s.flex_basis_content),
        AccentColor => Val::OptColor(s.accent_color),
        TextDecorationColor => Val::OptColor(s.text_decoration_color),
        TextEmphasisColor => Val::OptColor(s.text_emphasis_color),
        CaretColor => Val::OptColor(s.rare.as_ref().and_then(|r| r.caret_color)),
        BackgroundPosition => Val::Positions(match s.background_spec.as_deref().filter(|b| b.pos_x.is_some() || b.pos_y.is_some()) {
            Some(b) => {
                let first = s.background_layers.first().map_or((Length::Percent(0.0), Length::Percent(0.0)), |l| l.position);
                let (fx, fy) = (vec![first.0], vec![first.1]);
                let (x, y) = (b.pos_x.as_ref().filter(|v| !v.is_empty()).unwrap_or(&fx), b.pos_y.as_ref().filter(|v| !v.is_empty()).unwrap_or(&fy));
                (0..x.len().max(y.len())).map(|i| (x[i % x.len()], y[i % y.len()])).collect()
            }
            None => vec![s.background_layers.first().map_or((Length::Percent(0.0), Length::Percent(0.0)), |l| l.position)],
        }),
        Discrete(name) => Val::Discrete(DiscreteValue { name, css: rabbithole_script::computed_style_value(s, name), style: Rc::new(s.clone()), hiding: match name { "display" => Some("none"), "content-visibility" => Some("hidden"), _ => None } }),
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
    match (p.clone(), v) {
        (Custom(key), Val::Custom(value)) => custom::set(s, &key, value),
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
        // (Rule widths are line widths: snapped like border widths.)
        (ColumnRuleWidth, Val::F(w)) => {
            let w = snap_line_width(*w);
            if s.column_rule_list & 1 != 0 {
                rabbithole_style::props::gaps::set_width_list(s, true, vec![rabbithole_style::GapEntry::One(w)]);
            }
            s.column_rule_width = w
        }
        (ColumnRuleWidth, Val::GapW(l)) => rabbithole_style::props::gaps::set_width_list(s, true, l.clone()),
        (RowRuleWidth, Val::F(w)) => rabbithole_style::props::gaps::set_width_list(s, false, vec![rabbithole_style::GapEntry::One(snap_line_width(*w))]),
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
        (TextDecorationColor, Val::OptColor(c)) => s.text_decoration_color = *c,
        (TextEmphasisColor, Val::OptColor(c)) => s.text_emphasis_color = *c,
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
            rabbithole_style::props::background::record_sizes(s, list);
        }
        (BackgroundPosition, Val::Positions(list)) if !list.is_empty() => {
            if s.background_layers.is_empty() {
                s.background_layers.push(rabbithole_style::BackgroundLayer::default());
            }
            for (i, layer) in s.background_layers.iter_mut().enumerate() {
                layer.position = list[i % list.len()];
            }
            rabbithole_style::props::background::record_positions(s, list);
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
            s.color_components = Some(std::sync::Arc::new(rabbithole_style::ComputedColor(*c)));
        }
        (BackgroundColor, Val::Cw(c)) => {
            s.background_color = c.to_gfx();
            s.background_color_components = Some(std::sync::Arc::new(rabbithole_style::ComputedColor(*c)));
        }
        (BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor, Val::Cw(c)) => {
            rabbithole_style::cascade::apply_animated_border_color(s, border_side(p), c.to_gfx());
        }
        (BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor, Val::C(c)) => {
            rabbithole_style::cascade::apply_animated_border_color(s, border_side(p), *c);
        }
        (Width, Val::L(l)) => s.width = clamp_lp(unkeyword_size(*l)),
        (Height, Val::L(l)) => s.height = clamp_lp(unkeyword_size(*l)),
        (MinWidth, Val::L(l)) => s.min_width = clamp_lp(unkeyword_size(*l)),
        (MaxWidth, Val::L(l)) => s.max_width = clamp_lp(unkeyword_size(*l)),
        (MinHeight, Val::L(l)) => s.min_height = clamp_lp(unkeyword_size(*l)),
        (MaxHeight, Val::L(l)) => s.max_height = clamp_lp(unkeyword_size(*l)),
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
            s.font_size_keyword = false;
            s.resolve_spacing_pct();
        }
        (Corner(i), Val::Corner(v)) => s.corner_shape[i as usize] = *v,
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
        (VerticalAlign, Val::VerticalAlign(v, percent)) => rabbithole_style::props::keyword_props::set_animated_vertical_align(s, *v, *percent),
        (BaselineShift, Val::BaselineShift(v)) => rabbithole_style::props::keyword_props::set_baseline_shift(s, *v),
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
        (TextUnderlineOffset, Val::Uo(v, _)) => s.text_underline_offset = *v,
        (TextDecorationInset, Val::Ins(p, auto)) => (s.text_decoration_inset, s.text_decoration_inset_auto) = (*p, *auto),
        (TextDecorationThickness, Val::Thick(v, f, pct)) => {
            (s.text_decoration_thickness, s.text_decoration_thickness_from_font) = (*v, *f);
            s.text_decoration_thickness_pct = *pct;
        }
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
        (FontWeight, Val::F(w)) => s.set_font_weight(*w),
        (FontStretch, Val::F(w)) => s.font_stretch = w.max(0.0),
        (FontSizeAdjust, Val::Adjust(a)) => s.font_size_adjust = a.map(|(m, v)| (m, v.map(|v| v.max(0.0)))),
        (FontVariationSettings, Val::Axes(a)) => s.font_variation_settings.clone_from(a),
        (Discrete(name), Val::Discrete(d)) => {
            rabbithole_style::cascade::copy_computed_property(name, &d.style, s);
            // (A side has its computed width again once it has a style.)
            if name.starts_with("border-") && name.ends_with("-style") {
                let widths = s.computed_border_widths();
                for (side, width) in [widths.top, widths.right, widths.bottom, widths.left].into_iter().enumerate() {
                    rabbithole_style::cascade::apply_animated_border_width(s, side, width);
                }
            }
        }
        (OutlineOffset, Val::F(o)) => s.outline_offset = *o,
        (WordSpacing, Val::F(w)) => s.word_spacing = *w,
        (TextIndent, Val::Indent(l, flags)) => {
            s.text_indent = *l;
            s.text_indent_flags = *flags;
        }
        (FlexGrow, Val::F(g)) => s.flex_grow = g.max(0.0),
        // (Only the reported number: the lengths were computed at the
        // cascaded zoom.)
        (Zoom, Val::F(z)) => s.zoom = if *z <= 0.0 { 1.0 } else { *z },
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
            // Radii are not negative. An animated zero still overrides the attribute.
            let value = if matches!(p, R | Rx | Ry) { clamp_lp(*l) } else { *l };
            s.svg_geometry.get_or_insert_with(Default::default).set(p.name(), value);
        }
        (AspectRatio, Val::Ratio(terms, auto)) => {
            s.aspect_ratio_terms = *terms;
            s.aspect_ratio_auto = *auto;
        }
        (BorderImageSource | BorderImageSlice | ImageBorderWidth | BorderImageOutset
        | MaskBorderSource | MaskBorderSlice | MaskBorderWidth | MaskBorderOutset, v) => {
            let border = matches!(p, BorderImageSource | BorderImageSlice | ImageBorderWidth | BorderImageOutset);
            let image = if border {
                s.border_image.get_or_insert_with(Default::default).as_mut()
            } else {
                &mut s.mask_border.get_or_insert_with(Default::default).image
            };
            // (Slices, widths and outsets are not negative.)
            let clamp = |w: &[BorderImageWidth; 4]| w.map(|w| match w {
                BorderImageWidth::Number(n) => BorderImageWidth::Number(n.max(0.0)),
                BorderImageWidth::Length(l) => BorderImageWidth::Length(clamp_lp(l)),
                BorderImageWidth::Auto => BorderImageWidth::Auto,
            });
            match (p, v) {
                (BorderImageSource | MaskBorderSource, Val::Img(i)) => image.source = i.clone(),
                (BorderImageSlice | MaskBorderSlice, Val::Slice(v, fill)) => {
                    image.slice = v.map(clamp_lp);
                    image.fill = *fill;
                }
                (ImageBorderWidth | MaskBorderWidth, Val::Biw(w)) => image.width = clamp(w),
                (BorderImageOutset | MaskBorderOutset, Val::Biw(w)) => image.outset = clamp(w),
                _ => return,
            }
            if border {
                if *image == rabbithole_style::BorderImage::default() { s.border_image = None; }
            } else if s.mask_border.as_deref() == Some(&rabbithole_style::MaskBorder::default()) {
                s.mask_border = None;
            }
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
        (BorderShape, Val::Bsh(shape)) => s.border_shape = shape.clone(),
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

/// Interpolate an offset from the exact integer base. Preserve the normal
/// precision of progress for small offsets (5 * -0.3 rounds to -1.5).
/// At 2^23 a float no longer represents half steps, so keep larger
/// offsets and the final sum in double precision.
fn lerp_integer(a: i32, b: i32, t: f32) -> i32 {
    let a = f64::from(a);
    let offset = (f64::from(b) - a) * f64::from(t);
    let offset = if offset.abs() < f64::from(1 << 23) { f64::from(offset as f32) } else { offset };
    (a + offset + 0.5).floor() as i32
}

fn lerp_len(a: &Length, b: &Length, t: f32) -> Option<Length> {
    match (a, b) {
        // (Not past the largest length, as in `values`.)
        (Length::Px(x), Length::Px(y)) => Some(Length::Px(lerp(*x, *y, t).clamp(-1e9, 1e9))),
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
    // Bound the *expanded* expression before simplification, even when a
    // linear expression would collapse to just one term at every level.
    const MAX_NODES: usize = 4096;
    fn nodes(c: &Calc, size_cost: usize) -> usize {
        match c {
            Calc::Key(k) if k == "size" => size_cost,
            Calc::Sum(v) | Calc::Prod(v) | Calc::Func(_, v) => {
                v.iter().fold(1usize, |n, child| n.saturating_add(nodes(child, size_cost)))
            }
            Calc::Neg(x) | Calc::Inv(x) => 1usize.saturating_add(nodes(x, size_cost)),
            _ => 1,
        }
    }
    fn flatten(basis: CalcSizeBasis, expr: Calc) -> Option<(CalcSizeBasis, Calc, usize)> {
        let (basis, size, size_cost) = match basis {
            // Only a percentage in the basis establishes a percentage
            // basis. Computed percentages are already fractions times "%".
            CalcSizeBasis::Length(l) if l.has_keywords() => {
                let size = l.map_leaves(&|leaf| {
                    matches!(leaf, Calc::Key(k) if k == "%").then(|| Calc::Key("size".into()))
                });
                (CalcSizeBasis::Length(Calc::Key("%".into())), size, nodes(&l, 1))
            }
            CalcSizeBasis::Length(l) => {
                let cost = nodes(&l, 1);
                (CalcSizeBasis::Any, l, cost)
            }
            CalcSizeBasis::Nested(n) => match *n {
                rabbithole_style::MathNode::CalcSize(inner) => flatten(inner.0, inner.1)?,
                _ => return None,
            },
            b => {
                let cost = nodes(&expr, 1);
                return Some((b, expr, cost));
            }
        };
        let expanded = nodes(&expr, size_cost);
        if expanded > MAX_NODES {
            return None;
        }
        let out = expr.map_leaves(&|leaf| matches!(leaf, Calc::Key(k) if k == "size").then(|| size.clone()));
        let out = flat_linear(&out).unwrap_or(out);
        Some((basis, out, expanded))
    }
    let ((ba, ea, ca), (bb, eb, cb)) = (flatten(ba, ea)?, flatten(bb, eb)?);
    if ca.saturating_add(cb) > MAX_NODES {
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
    let corner = |i: usize| Some((non_negative(lerp_keeping_percent(&a[i].0, &b[i].0, t)?), non_negative(lerp_keeping_percent(&a[i].1, &b[i].1, t)?)));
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
    // (Likewise a `0px` end of a percentage is `0%`.)
    let given = |end: &Length, other: &Length| match (end, other) {
        (Length::Px(v), Length::Percent(_)) if *v == 0.0 => Length::Percent(0.0),
        _ => *end,
    };
    if t == 0.0 && len_parts(b).is_some() {
        return Some(given(a, b));
    }
    if t == 1.0 && len_parts(a).is_some() {
        return Some(given(b, a));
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
/// `path()`s interpolate only with the same command types (`H` is not
/// `L`, nor `S` `C`), whether absolute or relative.
fn same_path_commands(a: Option<&str>, b: Option<&str>) -> bool {
    let (Some(a), Some(b)) = (a, b) else { return true };
    let (Some(BasicShape::Shape { cmds: x, .. }), Some(BasicShape::Shape { cmds: y, .. })) = (path_data_as_shape(false, a), path_data_as_shape(false, b)) else { return true };
    let kind = |c: &ShapeCommand| (std::mem::discriminant(c), matches!(c, ShapeCommand::Curve { c2: Some(_), .. } | ShapeCommand::Smooth { c: Some(_), .. }));
    x.len() == y.len() && x.iter().zip(&y).all(|(p, q)| kind(p) == kind(q))
}

/// `segments` as path data with the command letters of `written`, so an
/// interpolated `path()` keeps its `H`, `V`, `S` and `T`.
fn path_data_with_letters(written: &str, segments: &[rabbithole_gfx::PathSeg]) -> Option<String> {
    let mut out = String::new();
    let mut i = 0;
    rabbithole_gfx::path::visit_svg_path(written, |mut command| {
        if let Some(segment) = segments.get(i) {
            command.segment = segment.clone();
            if let rabbithole_gfx::PathSeg::ArcTo { rotation, .. } = segment {
                command.rotation_degrees = rotation.to_degrees();
            }
            if i > 0 {
                out.push(' ');
            }
            command.append_absolute(&mut out);
        }
        i += 1;
    })?;
    (i == segments.len()).then_some(out)
}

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
        (Path { evenodd: ae, path: ap, source: asrc }, Path { evenodd: be, path: bp, source: bsrc }) if ae == be && ap.len() == bp.len() && same_path_commands(asrc.as_deref(), bsrc.as_deref()) => {
            let path: Option<Vec<rabbithole_gfx::PathSeg>> = ap.iter().zip(bp).map(|(p, q)| lerp_seg(p, q, t)).collect();
            let path = path?;
            let source = asrc.as_deref().and_then(|written| path_data_with_letters(written, &path)).map(Into::into);
            Path { evenodd: *ae, path, source }
        }
        // (Commands must agree as written: `by` against `to`, or `hline`
        // against `line`, is discrete, as in Chrome.)
        (Shape { evenodd: ae, from: af, cmds: ac }, Shape { evenodd: be, from: bf, cmds: bc }) if ae == be && ac.len() == bc.len() => {
            let cmds = ac.iter().zip(bc).map(|(p, q)| lerp_command(p, q, t)).collect::<Option<Vec<_>>>()?;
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

fn add_pair(a: &(Length, Length), b: &(Length, Length)) -> Option<(Length, Length)> {
    Some((add_lp(a.0, b.0)?, add_lp(a.1, b.1)?))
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

/// `border-shape` interpolates shape by shape, in the same boxes. A lone
/// shape stands for two equal ones.
fn lerp_border_shape(a: &rabbithole_style::BorderShape, b: &rabbithole_style::BorderShape, t: f32) -> Option<rabbithole_style::BorderShape> {
    Some(rabbithole_style::BorderShape {
        outer: lerp_clip(&a.outer, &b.outer, t)?,
        inner: match (&a.inner, &b.inner) {
            (None, None) => None,
            (x, y) => Some(lerp_clip(x.as_ref().unwrap_or(&a.outer), y.as_ref().unwrap_or(&b.outer), t)?),
        },
        explicit_at: [0, 1].map(|i| a.explicit_at[i] || b.explicit_at[i]),
    })
}

fn animation_url(page: &Page, stylesheet: Option<&str>, raw: &str) -> Option<String> {
    match stylesheet {
        Some(base) => crate::resolve_url(base, raw),
        None => crate::resolve_url(&page.base_url.to_string(), raw),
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
    let s = (1.0 - w * w).sqrt();
    // (A whole turn held in an `f32` is off by about 2e-7 rad: snap such
    // noise, so that an identity or a rotation about z stays 2D.)
    if s < 1e-6 {
        return Some(TransformOp::Rotate3d(0.0, 0.0, 1.0, 0.0));
    }
    let ang = 2.0 * w.acos();
    let axis = [r[0] / s, r[1] / s, r[2] / s].map(|v| if v.abs() < 1e-6 { 0.0 } else { v });
    Some(TransformOp::Rotate3d(axis[0] as f32, axis[1] as f32, axis[2] as f32, ang as f32))
}

fn lerp_op(a: &TransformOp, b: &TransformOp, t: f32) -> Option<TransformOp> {
    use TransformOp::*;
    Some(match (a, b) {
        (Translate(ax, ay), Translate(bx, by)) => Translate(lerp_keeping_percent(ax, bx, t)?, lerp_keeping_percent(ay, by, t)?),
        (Scale(ax, ay), Scale(bx, by)) => Scale(lerp(*ax, *bx, t), lerp(*ay, *by, t)),
        (Rotate(x), Rotate(y)) => Rotate(lerp(*x, *y, t)),
        (Skew(ax, ay), Skew(bx, by)) => Skew(lerp(*ax, *bx, t), lerp(*ay, *by, t)),
        (SkewX(x), SkewX(y)) => SkewX(lerp(*x, *y, t)),
        (SkewY(x), SkewY(y)) => SkewY(lerp(*x, *y, t)),
        (Matrix(m), Matrix(n)) => {
            if matrix_is_singular(m) || matrix_is_singular(n) {
                return None;
            }
            Matrix(lerp_matrix(*m, *n, t))
        }
        (Matrix3d(_), Matrix3d(_) | Matrix(_)) | (Matrix(_), Matrix3d(_)) => return lerp_as_matrix(std::slice::from_ref(a), std::slice::from_ref(b), t),
        (Translate(ax, ay) | Translate3d(ax, ay, _), Translate(bx, by) | Translate3d(bx, by, _)) => {
            let z = |o: &TransformOp| if let Translate3d(_, _, z) = o { *z } else { 0.0 };
            Translate3d(lerp_keeping_percent(ax, bx, t)?, lerp_keeping_percent(ay, by, t)?, lerp(z(a), z(b), t))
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

/// A length-percentage whose pixel part vanishes stays a percentage, so
/// that the computed `0%` of an endpoint is kept.
fn lerp_keeping_percent(a: &Length, b: &Length, t: f32) -> Option<Length> {
    Some(match lerp_lp(a, b, t)? {
        Length::Calc(px, p) if px == 0.0 && [a, b].iter().any(|l| matches!(l, Length::Percent(v) if *v != 0.0)) => Length::Percent(p),
        other => other,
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
            DropShadow { x: lerp(*ax, *bx, t), y: lerp(*ay, *by, t), blur: lerp(*ab, *bb, t), color, current: *cur_a && *cur_b }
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
                DropShadow { x: ax + bx, y: ay + by, blur: ab + bb, color: Color { r: ch(ac.r, bc.r), g: ch(ac.g, bc.g), b: ch(ac.b, bc.b), a: ch(ac.a, bc.a) }, current: ca && cb }
            }
            _ => return None,
        })
    }).collect()
}

/// Interpolate two transform lists (CSS Transforms 2 §interpolation):
/// lists of the same functions pairwise (the shorter padded with
/// Transform lists interpolate function by function, the shorter one
/// padded with identity functions; from the first pair that does not match
/// on, the rest of both lists is interpolated as one matrix each (CSS
/// Transforms 1 §10).
fn lerp_transforms(x: &[TransformOp], y: &[TransformOp], t: f32) -> Option<Vec<TransformOp>> {
    let (px, py) = (pad_transforms(x, y), pad_transforms(y, x));
    let mut out = Vec::with_capacity(px.len());
    for (i, (p, q)) in px.iter().zip(py.iter()).enumerate() {
        match lerp_op(p, q, t) {
            Some(op) => out.push(op),
            None => {
                out.push(lerp_as_matrix(&px[i..], &py[i..], t)?);
                break;
            }
        }
    }
    Some(out)
}

/// `l` extended with identity functions of the kinds `other` has beyond it.
fn pad_transforms(l: &[TransformOp], other: &[TransformOp]) -> Vec<TransformOp> {
    let mut v = l.to_vec();
    v.extend(other[l.len().min(other.len())..].iter().map(identity_of));
    v
}

/// Two function lists interpolated as the decomposition of their product
/// matrices (2D when both are 2D).
fn lerp_as_matrix(x: &[TransformOp], y: &[TransformOp], t: f32) -> Option<TransformOp> {
    if !x.iter().chain(y.iter()).all(TransformOp::is_2d) {
        let ma = matrix3d_of(x)?;
        let mb = matrix3d_of(y)?;
        return Some(op_of_matrix3d(rabbithole_gfx::mat4::interpolate(&ma, &mb, t)?));
    }
    let ma = matrix_of(x)?;
    let mb = matrix_of(y)?;
    // (A singular matrix cannot be decomposed: discrete animation.)
    if matrix_is_singular(&ma) || matrix_is_singular(&mb) {
        return None;
    }
    Some(TransformOp::Matrix(lerp_matrix(ma, mb, t)))
}

fn op_of_matrix3d(m: rabbithole_gfx::mat4::Mat4) -> TransformOp {
    if rabbithole_gfx::mat4::is_2d(&m) {
        TransformOp::Matrix(rabbithole_gfx::mat4::flatten_2d(&m))
    } else {
        TransformOp::Matrix3d(Box::new(rabbithole_gfx::mat4::to_css(&m)))
    }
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

/// Decomposed 2D matrix: translate, rotate(angle) × [1 skew; 0 1] ×
/// scale (the 2D case of CSS Transforms 2 §decomposing a 3D matrix).
struct Decomposed2d {
    translate: [f64; 2],
    scale: [f64; 2],
    /// degrees
    angle: f64,
    skew: f64,
}

fn decompose_2d(m: [f32; 6]) -> Decomposed2d {
    let [a, b, c, d] = [m[0], m[1], m[2], m[3]].map(f64::from);
    // A reflection flips the axis whose diagonal entry is the smaller.
    let reflected = a * d - b * c < 0.0;
    let (flip_x, flip_y) = (reflected && a < d, reflected && a >= d);
    let mut sx = a.hypot(b);
    if flip_x {
        sx = -sx;
    }
    let (ux, uy) = if sx != 0.0 { (a / sx, b / sx) } else { (1.0, 0.0) };
    let shear = ux * c + uy * d;
    let (vx, vy) = (c - ux * shear, d - uy * shear);
    let mut sy = vx.hypot(vy);
    if flip_y {
        sy = -sy;
    }
    let skew = if sy != 0.0 { shear / sy } else { 0.0 };
    Decomposed2d { translate: [m[4] as f64, m[5] as f64], scale: [sx, sy], angle: uy.atan2(ux).to_degrees(), skew }
}

fn lerp_matrix(a: [f32; 6], b: [f32; 6], t: f32) -> [f32; 6] {
    let (mut da, mut db) = (decompose_2d(a), decompose_2d(b));
    if (da.scale[0] < 0.0 && db.scale[1] < 0.0) || (da.scale[1] < 0.0 && db.scale[0] < 0.0) {
        da.scale = [-da.scale[0], -da.scale[1]];
        da.angle += if da.angle < 0.0 { 180.0 } else { -180.0 };
    }
    // Don't rotate the long way around.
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
    recompose_2d(tr, sc, angle, l(da.skew, db.skew))
}

/// Recompose a decomposed 2D matrix: rotate × skew × scale.
fn recompose_2d(tr: [f64; 2], sc: [f64; 2], angle: f64, skew: f64) -> [f32; 6] {
    let (s, c) = angle.sin_cos();
    [(c * sc[0]) as f32, (s * sc[0]) as f32, ((c * skew - s) * sc[1]) as f32, ((s * skew + c) * sc[1]) as f32, tr[0] as f32, tr[1] as f32]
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

// CSS Values 4 §5.7. Ratios interpolate in logarithmic space, with
// unit denominator in the result. Zero terms make the pair discrete.
fn ratio_log(terms: (f32, f32)) -> Option<f64> {
    let (a, b) = terms;
    (a > 0.0 && b > 0.0 && a.is_finite() && b.is_finite()).then(|| (f64::from(a) / f64::from(b)).ln())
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
            // A zero length against a percentage stays a percentage, also
            // where the progress leaves it at zero.
            let zero = Length::Px(0.0);
            let percent = |l: &Length| if *l == zero { Length::Percent(0.0) } else { *l };
            let (x, y) = if matches!(x, Length::Percent(_)) || matches!(y, Length::Percent(_)) { (percent(x), percent(y)) } else { (*x, *y) };
            lerp_lp(&x, &y, t).map(|l| Val::Inset(rabbithole_style::GapInset::Len(l))).unwrap_or_else(discrete)
        }
        (Val::Ray(x, bx), Val::Ray(y, by)) => combine_ray(x, y, Some(t)).filter(|_| bx == by).map(|r| Val::Ray(r, *bx)).unwrap_or_else(discrete),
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
            lerp_keeping_percent(x,u,t).zip(lerp_keeping_percent(y,v,t)).map(|(x,y)| Val::MotionPosition(MotionPosition::Coordinates(x,y))).unwrap_or_else(discrete),
        (Val::MotionRotation(a), Val::MotionRotation(b)) if a.follows_path == b.follows_path =>
            Val::MotionRotation(MotionRotation { follows_path: a.follows_path, degrees: lerp(a.degrees,b.degrees,t) }),
        (Val::Custom(x), Val::Custom(y)) => custom::interpolate(x, y, t).unwrap_or_else(discrete),
        (Val::F(x), Val::F(y)) => Val::F(lerp(*x, *y, t)),
        // Integers round to the nearest, halves towards positive infinity.
        (Val::Int(Some(x)), Val::Int(Some(y))) => Val::Int(Some(lerp_integer(*x, *y, t))),
        (Val::LineHeight(Some(x), None), Val::LineHeight(Some(y), None)) => Val::LineHeight(Some(lerp(*x, *y, t).max(0.0)), None),
        (Val::LineHeight(_, Some(x)), Val::LineHeight(_, Some(y))) => Val::LineHeight(None, Some(lerp(*x, *y, t).max(0.0))),
        (Val::VerticalAlign(x, p), Val::VerticalAlign(y, q)) if vertical_align_px(x).is_some() && vertical_align_px(y).is_some() => {
            Val::VerticalAlign(rabbithole_style::VerticalAlign::Length(lerp(vertical_align_px(x).unwrap_or(0.0), vertical_align_px(y).unwrap_or(0.0), t)), lerp(*p, *q, t))
        }
        (Val::BaselineShift(x), Val::BaselineShift(y)) => match baseline_shift_lerp(*x, *y, t) {
            Some(v) => Val::BaselineShift(v),
            None => discrete(),
        },
        (Val::Corner(x), Val::Corner(y)) => Val::Corner(x.interpolate(*y, t)),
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
        // (`auto` against `auto` stays `auto`; against a length it is the length it computes to.)
        (Val::Ins(_, true), Val::Ins(_, true)) => a.clone(),
        (Val::Ins(x, _), Val::Ins(y, _)) => lerp_pair(x, y, t).map(|p| Val::Ins(p, false)).unwrap_or_else(discrete),
        (Val::Uo(x, fx), Val::Uo(y, fy)) => {
            use rabbithole_style::UnderlineOffset as U;
            // (A length and a percentage mix as pixels, the percentage of 1em.)
            match (x, y) {
                (U::Px(p), U::Px(q)) => Val::Uo(U::Px(lerp(*p, *q, t)), *fx),
                (U::Percent(p), U::Percent(q)) => Val::Uo(U::Percent(lerp(*p, *q, t)), *fx),
                // (A zero length leaves the percentage alone: `calc(70% + 0px)` is `70%`.)
                (U::Percent(p), U::Px(q)) if *q == 0.0 => Val::Uo(U::Percent(lerp(*p, 0.0, t)), *fx),
                (U::Px(p), U::Percent(q)) if *p == 0.0 => Val::Uo(U::Percent(lerp(0.0, *q, t)), *fx),
                (U::Px(_), U::Percent(_)) | (U::Percent(_), U::Px(_)) if t <= 0.0 => a.clone(),
                (U::Px(_), U::Percent(_)) | (U::Percent(_), U::Px(_)) if t >= 1.0 => b.clone(),
                (U::Px(p), U::Percent(q)) => Val::Uo(U::Px(lerp(*p, q * fy / 100.0, t)), *fx),
                (U::Percent(p), U::Px(q)) => Val::Uo(U::Px(lerp(p * fx / 100.0, *q, t)), *fx),
                _ => discrete(),
            }
        }
        // (Two percentages stay a percentage; anything else mixes as lengths.)
        (Val::Thick(Some(x), false, px), Val::Thick(Some(y), false, py)) => {
            // (A zero length beside a percentage counts as 0%; a length and
            // a percentage otherwise keep each endpoint as written and mix
            // as lengths in between.)
            let pct = match (px, py) {
                (Some(p), Some(q)) => Some(lerp(*p, *q, t)),
                (Some(p), None) if *y == 0.0 => Some(lerp(*p, 0.0, t)),
                (None, Some(q)) if *x == 0.0 => Some(lerp(0.0, *q, t)),
                _ => None,
            };
            if pct.is_none() && (px.is_some() || py.is_some()) && (t <= 0.0 || t >= 1.0) {
                if t <= 0.0 { a.clone() } else { b.clone() }
            } else {
                Val::Thick(Some(lerp(*x, *y, t).max(0.0)), false, pct)
            }
        }
        (Val::Sh(x), Val::Sh(y)) => lerp_shadows(x, y, t).map(Val::Sh).unwrap_or_else(discrete),
        (Val::Ratio(Some(x), f), Val::Ratio(Some(y), g)) if f == g => {
            match (ratio_log(*x), ratio_log(*y)) {
                (Some(a), Some(b)) => {
                    let r = (a + f64::from(t) * (b - a)).exp().min(f64::from(f32::MAX));
                    Val::Ratio(Some((r as f32, 1.0)), *f)
                }
                _ => discrete(),
            }
        }
        (Val::Slice(x, f), Val::Slice(y, g)) if f == g => lerp_slices(x, y, t).map(|v| Val::Slice(v, *f)).unwrap_or_else(discrete),
        (Val::Biw(x), Val::Biw(y)) => lerp_widths(x, y, t).map(Val::Biw).unwrap_or_else(discrete),
        (Val::Svg(x), Val::Svg(y)) => lerp_svg(x, y, t).map(Val::Svg).unwrap_or_else(discrete),
        (Val::Positions(x), Val::Positions(y)) => lerp_positions(x, y, t).map(Val::Positions).unwrap_or_else(discrete),
        (Val::Sizes(x), Val::Sizes(y)) => zip_lists(x, y, |p, q| lerp_bg_size(p, q, t)).map(Val::Sizes).unwrap_or_else(discrete),
        // `font-palette` interpolates as a `palette-mix()` of its endpoints.
        (Val::Discrete(x), Val::Discrete(y)) if x.name == "font-palette" && y.name == "font-palette" && x.css != y.css => {
            if t <= 0.0 { return a.clone(); }
            if t >= 1.0 { return b.clone(); }
            let pct = |v: f32| ((v as f64 * 1e4).round() / 1e4).to_string();
            let text = format!("palette-mix(in oklab, {} {}%, {} {}%)", x.css, pct((1.0 - t) * 100.0), y.css, pct(t * 100.0));
            let tokens = rabbithole_css::Tokenizer::tokenize(&text);
            let mixed = rabbithole_style::props::palette_mix::PaletteMix::parse(&tokens).map(|m| m.serialize(true, &|_| String::new()));
            match mixed {
                Some(css) => {
                    let mut style = (*x.style).clone();
                    style.rare_mut().set_more(|m| m.font_palette = Some(Rc::from(css.as_str())));
                    Val::Discrete(DiscreteValue { name: x.name, css, style: Rc::new(style), hiding: None })
                }
                None => discrete(),
            }
        }
        // `dynamic-range-limit` interpolates as a mix of its endpoints.
        (Val::Discrete(x), Val::Discrete(y)) if x.name == "dynamic-range-limit" && y.name == "dynamic-range-limit" && x.css != y.css => {
            let Some(css) = rabbithole_style::props::dynamic_range::interpolate(&x.css, &y.css, t) else { return discrete() };
            let mut style = (*x.style).clone();
            let tokens = rabbithole_css::Tokenizer::tokenize(&css);
            rabbithole_style::props::keyword_props::apply(x.name, &rabbithole_style::values::components(&tokens), &mut style, &|_| None);
            Val::Discrete(DiscreteValue { name: x.name, css, style: Rc::new(style), hiding: None })
        }
        (Val::Discrete(x), Val::Discrete(y)) if x.name == "text-size-adjust" && y.name == "text-size-adjust" && x.css != y.css => {
            let (Some(p), Some(q)) = (percentage(&x.css), percentage(&y.css)) else { return discrete() };
            let value = lerp(p, q, t).max(0.0);
            let tokens = [rabbithole_css::Token::Percentage((value * 1e3).round() / 1e3)];
            let mut style = (*x.style).clone();
            rabbithole_style::props::keyword_props::apply(x.name, &[&tokens], &mut style, &|_| None);
            let css = rabbithole_script::computed_style_value(&style, x.name);
            Val::Discrete(DiscreteValue { name: x.name, css, style: Rc::new(style), hiding: None })
        }
        // (Oblique angles interpolate, `normal` as 0deg; `italic` is discrete.)
        (Val::FontStyle(k, a), Val::FontStyle(l, b)) if *k != 1 && *l != 1 => {
            if t == 0.0 { a_val(a, k) } else if t == 1.0 { a_val(b, l) } else { Val::FontStyle(3, lerp(*a, *b, t).clamp(-90.0, 90.0)) }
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
        (Val::Bsh(Some(x)), Val::Bsh(Some(y))) => lerp_border_shape(x, y, t).map_or_else(discrete, |s| Val::Bsh(Some(std::sync::Arc::new(s)))),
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
        (Val::Discrete(x), Val::Discrete(y)) if x.hiding.is_some() && x.hiding == y.hiding && (Some(x.css.as_str()) == x.hiding) != (Some(y.css.as_str()) == y.hiding) => {
            // The value other than the hiding one shows for 0 < t < 1.
            if t <= 0.0 {
                a.clone()
            } else if t >= 1.0 {
                b.clone()
            } else if Some(x.css.as_str()) == x.hiding {
                b.clone()
            } else {
                a.clone()
            }
        }
        _ => discrete(),
    }
}

// ---------------------------------------------------------------- timing

#[derive(Debug, Clone, PartialEq)]
enum Easing {
    Linear,
    // Keep keyword curves static. Only a custom cubic has to own its
    // controls, which must retain double precision until evaluation.
    Preset(&'static [f64; 4]),
    Bezier(Rc<[f64; 4]>),
    /// steps(n, position): (n, jump at start, extra jumps: -1 for
    /// `jump-none`, 1 for `jump-both`).
    Steps(u32, bool, i8),
}

fn parse_easing(s: &str) -> Easing {
    let s = s.trim().to_ascii_lowercase();
    match s.as_str() {
        "linear" => return Easing::Linear,
        "ease" => return Easing::Preset(&[0.25, 0.1, 0.25, 1.0]),
        "ease-in" => return Easing::Preset(&[0.42, 0.0, 1.0, 1.0]),
        "ease-out" => return Easing::Preset(&[0.0, 0.0, 0.58, 1.0]),
        "ease-in-out" => return Easing::Preset(&[0.42, 0.0, 0.58, 1.0]),
        "step-start" => return Easing::Steps(1, true, 0),
        "step-end" => return Easing::Steps(1, false, 0),
        _ => {}
    }
    if let Some(inner) = s.strip_prefix("cubic-bezier(").and_then(|v| v.strip_suffix(')')) {
        let mut args = inner.split(',');
        let mut number = || args.next()?.trim().parse::<f64>().ok();
        if let (Some(x1), Some(y1), Some(x2), Some(y2)) = (number(), number(), number(), number()) {
            if args.next().is_none() {
                return Easing::Bezier(Rc::new([x1.clamp(0.0, 1.0), y1, x2.clamp(0.0, 1.0), y2]));
            }
        }
    }
    if let Some(inner) = s.strip_prefix("steps(").and_then(|v| v.strip_suffix(')')) {
        let mut args = inner.split(',').map(str::trim);
        let n = args.next().and_then(|x| x.parse::<u32>().ok()).unwrap_or(1).max(1);
        let pos = args.next().unwrap_or("end");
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
    Easing::Preset(&[0.25, 0.1, 0.25, 1.0])
}

fn bezier64(p1: f64, p2: f64, t: f64) -> f64 {
    let u = 1.0 - t;
    3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t
}

/// The output progress of the timing function `timing` (CSS text) at input progress `x`.
pub(crate) fn timing_progress(timing: &str, x: f32) -> f32 {
    ease(&parse_easing(timing), x)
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
        Easing::Preset(p) => ease_bezier(*p, x),
        Easing::Bezier(ref p) => ease_bezier(**p, x),
    }
}

fn ease_bezier([x1, y1, x2, y2]: [f64; 4], x: f32) -> f32 {
    if x <= 0.0 || x >= 1.0 {
        return x;
    }
    // Solve bezier_x(t) = x (monotonic in t): Newton steps, then
    // bisection.
    let x = f64::from(x);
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
    phase: Phase,
    /// Ran to its end and a script still holds it (`exposed`): it stays so
    /// the script can seek it again.
    finished: bool,
    /// Past its end in skipped contents: it needs no frames until a style
    /// change may have shown them.
    held: bool,
    exposed: std::cell::Cell<bool>,
    /// The longhand a `background-position-x` / `-y` transition was declared
    /// for (the position animates as one value; events name the longhand).
    longhand: Option<&'static str>,
    /// Follows a parent's transition of the same property whose value this
    /// element inherits: it animates the value but fires no events and is not
    /// exposed to scripts.
    hidden: bool,
}

impl Transition {
    fn phase_at(&self, now: f64) -> Phase {
        let Some(t) = self.clock.local(now) else { return Phase::Idle };
        let end = (self.delay + self.duration).max(0.0);
        let before = self.delay.min(end).max(0.0);
        let backwards = self.clock.rate < 0.0;
        if t < before || (backwards && t == before) {
            Phase::Before
        } else if t > end || (!backwards && t == end) {
            Phase::After
        } else {
            Phase::Active
        }
    }

    fn active_time(&self, now: f64) -> f64 {
        self.clock.local(now).map_or(0.0, |t| (t - self.delay).clamp(0.0, self.duration.max(0.0)))
    }

    fn event_name(&self) -> &str {
        self.longhand.unwrap_or_else(|| self.prop.name())
    }

    fn value_at(&self, now: f64) -> Val {
        self.value_with(&self.clock, now)
    }

    fn value_with(&self, clock: &Clock, now: f64) -> Val {
        let local = clock.local(now).unwrap_or(0.0);
        let t = ((local - self.delay) / self.duration.max(1e-9)).clamp(0.0, 1.0) as f32;
        interpolate(&self.from, &self.to, ease(&self.easing, t))
    }
}

#[derive(Debug, Clone)]
struct Keyframe {
    /// `animation-timing-function` in the keyframe: how the properties go
    /// from it to the next one (`None`: as the animation says).
    easing: Option<Easing>,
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
    /// Phase at the last frame (events fire on phase changes).
    phase: Phase,
    /// Current iteration at the last frame (while active).
    iteration: i64,
    finished: bool,
    /// As [`Transition::held`].
    held: bool,
    /// Driven by a scroll or view timeline (None: the document timeline).
    tl: Option<TlBinding>,
    /// A script asked for it (`getAnimations()`): it outlives its end so
    /// the script can still seek it.
    exposed: std::cell::Cell<bool>,
    /// The size `cq*` units of its keyframes resolved against (`None`: the
    /// keyframes have no container units).
    cq: Option<(f32, f32)>,
    /// The `@keyframes` blocks its frames were resolved from: a changed rule
    /// resolves them again.
    raw: Option<Rc<[(Vec<f32>, Vec<rabbithole_css::Declaration>)]>>,
    /// What else the frames were computed from, for keyframes whose values
    /// depend on the element's or its parent's style or on a registration.
    context: Option<Box<FrameContext>>,
    /// The custom properties its frames refer to.
    vars: Option<Box<VarDeps>>,
}

/// The cascade of an element with the animated values of its custom
/// properties. Those of unregistered ones stay the same for most frames.
#[derive(Debug)]
struct Sampled {
    base: Rc<ComputedStyle>,
    values: Vec<rabbithole_css::Declaration>,
    style: Rc<ComputedStyle>,
    vars: rabbithole_style::ElementVars,
    /// They are inherited values of transitions only.
    transitions: bool,
    /// The elements that took the last value and changed in nothing but `color`, until the next restyle
    /// (it itself first): they take the next one without another cascade.
    followers: Option<Rc<[Follower]>>,
}

/// An element that takes a color, or its `::marker` too.
#[derive(Debug, Clone, Copy)]
struct Follower {
    node: NodeId,
    marker: bool,
}

/// An element or its `::marker`, with the styles before and after.
type Recolored = (NodeId, Rc<ComputedStyle>, Rc<ComputedStyle>);

/// The custom properties some keyframes were resolved with.
#[derive(Debug, Clone)]
struct VarDeps {
    vars: rabbithole_style::ElementVars,
    names: Vec<Rc<str>>,
    values: Vec<Option<Vec<rabbithole_css::Token>>>,
    /// The target's place among its siblings, when a value may have been
    /// computed from it.
    position: Option<(u32, u32)>,
}

impl VarDeps {
    /// `None` when no declaration has a `var()` or counts siblings
    /// (`position`: the target's place among them now).
    fn of<'d>(vars: &rabbithole_style::ElementVars, decls: impl Iterator<Item = &'d rabbithole_css::Declaration>, position: impl FnOnce() -> (u32, u32)) -> Option<Box<VarDeps>> {
        let mut names: Vec<Rc<str>> = Vec::new();
        let mut counts = false;
        for d in decls {
            counts |= may_count_siblings(&d.value);
            if !has_var(&d.value) {
                continue;
            }
            for t in &d.value {
                if let rabbithole_css::Token::Ident(name) = t {
                    if name.starts_with("--") && !names.iter().any(|n| **n == **name) {
                        names.push(Rc::from(&**name));
                    }
                }
            }
        }
        let values = vars.values(&names);
        // (An unregistered property keeps the function for who refers to it.)
        counts |= values.iter().flatten().any(|v| may_count_siblings(v));
        (counts || !names.is_empty()).then(|| Box::new(VarDeps { vars: vars.clone(), values, names, position: counts.then(position) }))
    }

    /// Do the properties still have the values the keyframes have, and is the
    /// target `node` where it was among its siblings?
    fn current(&mut self, now: &rabbithole_style::ElementVars, doc: &rabbithole_dom::Document, node: NodeId) -> bool {
        if self.position.is_some_and(|p| p != rabbithole_style::cascade::tree_position(doc, node)) {
            return false;
        }
        if self.vars == *now {
            return true;
        }
        let same = now.values(&self.names) == self.values;
        if same {
            self.vars = now.clone();
        }
        same
    }
}

/// `sibling-index()`, `sibling-count()`, or a custom function, whose body may
/// have them.
fn may_count_siblings(value: &[rabbithole_css::Token]) -> bool {
    rabbithole_style::cascade::uses_tree_counting(value) || rabbithole_css::value_uses_custom_function(value)
}

fn has_var(value: &[rabbithole_css::Token]) -> bool {
    value.iter().any(|t| matches!(t, rabbithole_css::Token::Function(f) if f.eq_ignore_ascii_case("var") || f.eq_ignore_ascii_case("env")))
}

/// The custom properties of an animation target now.
fn vars_of(page: &Page, key: NodeId) -> Option<rabbithole_style::ElementVars> {
    page.incr.style_engine().map(|s| s.element_vars(key_node(key), key_pseudo(key)))
}

/// A keyframe's declarations with `var()` and `env()` resolved for the target
/// `key` (`custom`: in custom properties too).
fn with_vars<'d>(
    page: &Page, key: NodeId, vars: Option<&rabbithole_style::ElementVars>, decls: std::borrow::Cow<'d, [rabbithole_css::Declaration]>, custom: bool,
) -> std::borrow::Cow<'d, [rabbithole_css::Declaration]> {
    match (page.incr.style_engine(), vars) {
        (Some(engine), Some(vars)) if decls.iter().any(|d| has_var(&d.value)) =>
            std::borrow::Cow::Owned(engine.resolve_keyframe_vars(&page.doc, key_node(key), vars, &decls, custom)),
        _ => decls,
    }
}

/// A CSS animation's `@keyframes` resolved for its target.
struct CssFrames {
    frames: Vec<Keyframe>,
    animates_transform: bool,
    cq: Option<(f32, f32)>,
    /// Some value depends on the style around it (see `context_dependent`).
    dependent: bool,
    vars: Option<Box<VarDeps>>,
}

/// The inputs of context-dependent keyframe values.
#[derive(Debug, Clone)]
struct FrameContext {
    base: ComputedStyle,
    parent: Rc<ComputedStyle>,
    registrations: Option<rabbithole_style::registered::Registry>,
    /// What `rem`, `rlh` and viewport units resolve against.
    root: (f32, (f32, f32)),
}

impl FrameContext {
    fn root_of(page: &Page) -> (f32, (f32, f32)) {
        (page.styles.root_font_size, (page.viewport.width, page.viewport.height))
    }

    fn matches(&self, page: &Page, base: &ComputedStyle, parent: Option<&Rc<ComputedStyle>>) -> bool {
        if self.root != Self::root_of(page) {
            return false;
        }
        let registrations = page.incr.style_engine().map(|s| s.registrations());
        parent.map_or(true, |p| Rc::ptr_eq(p, &self.parent) || **p == *self.parent)
            && self.base == *base
            && match (&self.registrations, registrations) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                (a, b) => a.is_none() && b.is_none(),
            }
    }
}

/// Whether a keyframe declaration computes differently with the style around
/// it: custom properties, `currentcolor`, CSS-wide keywords, `var()` and
/// relative units.
fn context_dependent(d: &rabbithole_css::Declaration) -> bool {
    use rabbithole_css::Token;
    d.name.starts_with("--") || d.value.iter().any(|t| match t {
        Token::Ident(i) => ["currentcolor", "inherit", "unset", "revert", "revert-layer", "revert-rule"].iter().any(|k| i.eq_ignore_ascii_case(k)),
        Token::Function(f) => f.eq_ignore_ascii_case("var"),
        Token::Dimension(_, unit) => relative_unit(unit),
        _ => false,
    })
}

/// A font- or viewport-relative length unit (container units are followed
/// with their container).
fn relative_unit(unit: &str) -> bool {
    let unit = unit.to_ascii_lowercase();
    let font = unit.strip_prefix('r').unwrap_or(&unit);
    matches!(font, "em" | "ex" | "ch" | "cap" | "ic" | "lh") || ["vw", "vh", "vmin", "vmax", "vi", "vb"].iter().any(|v| unit.ends_with(v))
}

/// Where an animation's current time lies relative to its active interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Before,
    Active,
    After,
}


/// Where a scroll-driven animation is on its timeline.
#[derive(Debug, Clone, Copy, PartialEq)]
enum TlPhase {
    Inactive,
    Before,
    Active,
    After,
}

/// The timeline of a scroll-driven animation (CSS Scroll-driven
/// Animations 1). Progress over the range plays the animation as time:
/// 0% .. 100% maps onto its whole active interval (delays are ignored).
#[derive(Debug, Clone, PartialEq)]
struct TlBinding {
    spec: TimelineSpec,
    start: RangeEdge,
    end: RangeEdge,
    /// `animation-play-state: paused`: keep the last sampled progress.
    paused: bool,
    phase: TlPhase,
    /// Progress at the last sample.
    last: Option<f64>,
    /// Not sampled yet: a style flush a script asked for samples these
    /// (a new animation or timeline), never the ones already running.
    fresh: bool,
}

impl TlBinding {
    /// `None` for animations on the document timeline (`auto`).
    fn for_spec(spec: &rabbithole_style::Animation) -> Option<TlBinding> {
        (spec.timeline != TimelineSpec::Auto).then(|| TlBinding { spec: spec.timeline.clone(), start: spec.range_start, end: spec.range_end, paused: spec.paused, phase: TlPhase::Inactive, last: None, fresh: true })
    }
}

impl Animation {
    /// The phase at `now` (Web Animations §4.5).
    fn phase_at(&self, now: f64) -> Phase {
        let Some(t) = self.clock.local(now) else { return Phase::Idle };
        let end = (self.delay + self.active_duration()).max(0.0);
        let before = self.delay.min(end).max(0.0);
        let backwards = self.clock.rate < 0.0;
        if t < before || (backwards && t == before) {
            Phase::Before
        } else if t > end || (!backwards && t == end) {
            Phase::After
        } else {
            Phase::Active
        }
    }

    /// The current iteration while active.
    fn current_iteration(&self, now: f64) -> i64 {
        let Some(t) = self.clock.local(now) else { return 0 };
        if self.duration <= 0.0 {
            return 0;
        }
        let mut i = ((t - self.delay) / self.duration).floor().max(0.0);
        if let Some(n) = self.iterations {
            i = i.min((n.ceil() - 1.0).max(0.0));
        }
        i as i64
    }

    /// Active time of the animation (ms, clamped to its active interval).
    fn active_time(&self, now: f64) -> f64 {
        self.clock.local(now).map_or(0.0, |t| (t - self.delay).clamp(0.0, self.active_duration()))
    }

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
        if self.tl.is_some() {
            return;
        }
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
    /// The view transition of the page, if one captured its old state.
    pub(crate) vt: Option<Box<crate::view_transition::VtState>>,
    transitions: Vec<Transition>,
    /// The places in `transitions` of those of each element, while a frame of many is applied (none
    /// starts or ends then).
    places: Option<FxHashMap<NodeId, Vec<u32>>>,
    animations: Vec<Animation>,
    /// Base (un-animated) style of elements with effects.
    base: HashMap<NodeId, Rc<ComputedStyle>>,
    /// Only properties already registered at the previous style change
    /// can transition between typed values. The registry is shared.
    registrations: Option<rabbithole_style::registered::Registry>,
    /// Targets whose animated custom properties and inherited values went down the tree.
    sampled: HashMap<NodeId, Sampled>,
    /// Elements whose effects are to be applied again: a restyle took them out of the tree.
    settled: Vec<NodeId>,
    /// A query container has another size since the effects were last looked at: their values can depend on it.
    pub(crate) containers_changed: bool,
    events: Vec<QueuedEvent>,
    /// Engine time (ms) of the next frame needed.
    next_due: Option<f64>,
    /// While more than 0, animations advance at most every this many ms (the
    /// embedder sets it while the paints they cause change no pixel).
    pub throttle_ms: f64,
    /// Standing lower bound on the interval between advances (ms), kept by
    /// the embedder for pages whose frame rate it caps. Unlike
    /// `throttle_ms` it is not cleared by input or by paints that change pixels.
    pub pace_ms: f64,
    /// Engine time (ms) of the last advance.
    last_advance: f64,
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
    /// Elements whose style script animations changed, for the observers.
    unseen: Vec<NodeId>,
    /// Keyframes of script effects resolved against their element's style.
    script_frames: HashMap<u64, ScriptFrames>,
    /// Indices of the registry's effects in effect, per element, valid
    /// for registry generation `script_index_gen`.
    script_index: HashMap<NodeId, Vec<usize>>,
    script_index_gen: u64,
    /// Some animation is driven by a scroll or view timeline.
    has_tl: bool,
    /// Scroll-driven animations must be sampled again: a scroller moved
    /// or the layout changed.
    pub(crate) tl_pending: bool,
    /// Inside the frame update ("update animations and send events"):
    /// only there are scroll timelines sampled; a layout flush asked by a
    /// script (`getComputedStyle`, `elementsFromPoint`) must not snapshot.
    pub(crate) tl_frame: bool,
    /// Layouts done (layout flush count) when they were last sampled.
    tl_layouts: u64,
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
    /// The property registrations (pointer identity).
    registry: usize,
    /// The root's font size and, if they can be in units of a container, what those are of.
    units: (f32, Option<(f32, f32)>),
    /// The custom properties they refer to.
    vars: Option<Box<VarDeps>>,
    frames: Vec<ScriptKeyframe>,
    /// The styles themselves: while held, a change of either is a new
    /// allocation, so the pointer identities above cannot be reused.
    _held: (Rc<ComputedStyle>, Option<Rc<ComputedStyle>>, Option<rabbithole_style::registered::Registry>),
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
    /// The current sample can hide the base image or another keyframe's
    /// background or mask. Keep them available for future samples and seeks.
    pub(crate) fn for_each_image_url(&self, visit: &mut dyn FnMut(&String)) {
        for style in self.base.values() {
            crate::images::style_image_urls(style, visit);
        }
        let transitions = self.transitions.iter().flat_map(|t| [(&t.prop, &t.from), (&t.prop, &t.to)]);
        let css = self.animations.iter().flat_map(|a| &a.frames).flat_map(|f| f.values.iter().map(|(p, v)| (p, v)));
        let script = self.script_frames.values().flat_map(|a| &a.frames).flat_map(|f| f.values.iter().map(|(p, v)| (p, v)));
        for (prop, value) in transitions.chain(css).chain(script) {
            // (Mask images are asked for, and kept, under names of their own.)
            if matches!(prop, Prop::MaskImage) {
                if let Val::Imgs(list) = value {
                    list.iter().for_each(|i| i.for_each_url(&mut |u| visit(&crate::images::mask_key(u))));
                }
                continue;
            }
            match value {
                Val::Cp(Some(shape), _) => {
                    if let ClipPath::Image(i) = &**shape {
                        i.for_each_url(&mut |u| visit(&crate::images::mask_key(u)));
                    }
                }
                Val::Img(i) => i.for_each_url(visit),
                Val::Imgs(list) => list.iter().for_each(|i| i.for_each_url(visit)),
                Val::Discrete(d) if d.name == "list-style-image" => {
                    if let Some(i) = d.style.list_style_image.as_deref() { i.for_each_url(visit); }
                }
                Val::Discrete(d) if d.name == "background-image" => {
                    d.style.background_layers.iter().for_each(|l| l.image.for_each_url(visit));
                }
                _ => {}
            }
        }
    }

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
        self.transitions.iter().any(|t| !t.held) || self.animations.iter().any(|a| !a.finished && !a.held && a.tl.is_none()) || !self.events.is_empty() || (self.has_tl && self.tl_pending)
    }

    /// Is there a scroll-driven animation that was never sampled?
    pub(crate) fn has_fresh_tl(&self) -> bool {
        self.animations.iter().any(|a| a.tl.as_ref().is_some_and(|t| t.fresh && !t.paused))
    }

    pub(crate) fn tl_layouts(&self) -> u64 {
        self.tl_layouts
    }

    /// Does a scroll-driven animation need to follow scrolling?
    pub(crate) fn has_timelines(&self) -> bool {
        self.has_tl
    }

    /// No effects and no element with a transition or animation seen.
    pub fn is_idle(&self) -> bool {
        self.transitions.is_empty() && self.animations.is_empty() && self.base.is_empty() && self.events.is_empty() && self.with_transitions.is_empty() && self.script_nodes.is_empty()
    }

    /// Current (base) styles of the elements with transitions, before a
    /// restyle.
    pub(crate) fn snapshot(&self, styles: &rabbithole_style::StyledTree) -> Vec<(NodeId, Rc<ComputedStyle>)> {
        self.with_transitions.iter().filter_map(|n| self.base.get(n).cloned().or_else(|| tree_style(styles, *n).cloned()).map(|s| (*n, s))).collect()
    }

    /// Has `node` effects, or does it take a value that an effect of an ancestor sends down?
    pub(crate) fn reaches(&self, doc: &rabbithole_dom::Document, node: NodeId) -> bool {
        if self.has_effects(node) { return true; }
        let mut up = doc.flat_parent(node).filter(|_| !self.sampled.is_empty());
        while let Some(n) = up {
            if self.sampled.contains_key(&n) { return true; }
            up = doc.flat_parent(n);
        }
        false
    }

    /// The style of `node` without animation effects, when it has any.
    pub(crate) fn base_style(&self, node: NodeId) -> Option<Rc<ComputedStyle>> {
        self.base.get(&node).cloned()
    }

    /// Put the styles without effects in `styles` while a cascade reads them. A child computed on its own
    /// takes its inherited values from the tree, and what a running effect makes of its parent is of
    /// this moment: nobody computes the child again when the effect goes on or ends. The values that
    /// do go down with each frame come from the sampled style, those of transitions excepted: a child's
    /// after-change style inherits from the parent's (CSS Transitions §3). [`give_back`] ends it.
    /// Nobody inherits from an element without others in it: it keeps its style.
    pub(crate) fn lend_bases(&mut self, doc: &rabbithole_dom::Document, styles: &mut rabbithole_style::StyledTree) -> Vec<Lent> {
        if self.base.is_empty() { return Vec::new(); }
        self.sampled.values_mut().for_each(|s| s.followers = None);
        self.base.keys().filter(|n| !is_pseudo(**n) && !childless(doc, **n)).filter_map(|&n| self.lend_base(styles, n, true)).collect()
    }

    fn lend_base(&self, styles: &mut rabbithole_style::StyledTree, node: NodeId, after_change: bool) -> Option<Lent> {
        let base = self.base.get(&node)?;
        let below = self.sampled.get(&node).filter(|s| !(after_change && s.transitions)).map_or(base, |s| &s.style);
        let slot = styles.styles.get_mut(node)?.as_mut()?;
        if Rc::ptr_eq(slot, below) { return None; }
        let lent = if slot.display == below.display { below.clone() } else {
            // (What is below an element on its way to `display: none` stays rendered.)
            let mut style = (**below).clone();
            style.display = slot.display;
            Rc::new(style)
        };
        let shown = std::mem::replace(slot, lent.clone());
        Some(Lent { node, lent, shown })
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
        let mut nodes: Vec<NodeId> = ok.into_iter().filter(|(n, v)| *v && !is_pseudo(*n)).map(|(n, _)| n).collect();
        nodes.sort_unstable();
        nodes.truncate(Self::MAX_PROMOTED);
        nodes.into_iter().collect()
    }

    /// Most elements promoted to layers at once (each costs a layer).
    pub const MAX_PROMOTED: usize = 6;

    /// Whether a CSS animation or transition runs on an element that is no
    /// longer in the document: it is to be cancelled.
    pub(crate) fn has_removed_targets(&self, doc: &rabbithole_dom::Document) -> bool {
        self.animations.iter().map(|a| a.node).chain(self.transitions.iter().map(|t| t.node))
            .any(|n| !doc.is_connected(key_node(n)))
    }

    /// The transitions of `node`, in order.
    fn transitions_of(&self, node: NodeId) -> impl Iterator<Item = &Transition> {
        let known = self.places.as_ref().map(|p| p.get(&node).map_or(&[][..], |v| &v[..]));
        let all = if known.is_none() { &self.transitions[..] } else { &[] };
        known.unwrap_or_default().iter().map(|&i| &self.transitions[i as usize]).chain(all.iter().filter(move |t| t.node == node))
    }

    pub(crate) fn has_effects(&self, node: NodeId) -> bool {
        self.transitions_of(node).next().is_some() || self.animations.iter().any(|a| a.node == node) || self.script_nodes.contains(&node)
    }
}

/// One style change seen by a restyle: (element, before, after).
pub(crate) type Change = (NodeId, Option<Rc<ComputedStyle>>, Option<Rc<ComputedStyle>>);

// A pseudo-element is an animation target of its own: its key packs the
// originating element and the pseudo-element into one `NodeId` (see
// `rabbithole_script::pseudo_key`), so effects, bases and events of both
// kinds share the same maps. These helpers resolve a key.

fn is_pseudo(key: NodeId) -> bool {
    key_pseudo(key).is_some()
}

/// A part of the view transition tree: its styles come from the transition,
/// not from restyles.
fn is_view_transition(key: NodeId) -> bool {
    matches!(key_pseudo(key), Some(rabbithole_css::PseudoElement::ViewTransition(_)))
}

/// The style a target key names.
pub(crate) fn style_of_key(tree: &rabbithole_style::StyledTree, key: NodeId) -> Option<&Rc<ComputedStyle>> {
    tree_style(tree, key)
}

fn tree_style(tree: &rabbithole_style::StyledTree, key: NodeId) -> Option<&Rc<ComputedStyle>> {
    match key_pseudo(key) {
        None => tree.get(key),
        Some(rabbithole_css::PseudoElement::Backdrop) => tree.marker.get(key_node(key)).and_then(|s| s.as_ref()),
        Some(p) => tree.pseudo(key_node(key), p),
    }
}

/// Has the element no others in it? (Those of a host or a slot can be elsewhere in the document.)
fn childless(doc: &rabbithole_dom::Document, node: NodeId) -> bool {
    !doc.children(node).any(|c| doc.element(c).is_some())
        && (doc.shadow_roots.is_empty() || doc.shadow_root(node).is_none() && !doc.is_element(node, "slot"))
}

/// An element whose style in the tree is the one without its effects for a while.
pub(crate) struct Lent {
    node: NodeId,
    lent: Rc<ComputedStyle>,
    shown: Rc<ComputedStyle>,
}

/// The styles with their effects come back, but for the elements that have a new one.
/// Returns those that were lent.
pub(crate) fn give_back(styles: &mut rabbithole_style::StyledTree, lent: impl IntoIterator<Item = Lent>) -> FxHashMap<NodeId, Rc<ComputedStyle>> {
    lent.into_iter().map(|l| {
        if let Some(slot) = styles.styles.get_mut(l.node).and_then(|s| s.as_mut()).filter(|s| Rc::ptr_eq(s, &l.lent)) {
            *slot = l.shown;
        }
        (l.node, l.lent)
    }).collect()
}

/// `style` with another `color`, and the borders drawn in it.
fn with_color(style: &ComputedStyle, color: Color, components: &Option<std::sync::Arc<rabbithole_style::ComputedColor>>) -> ComputedStyle {
    let mut s = style.clone();
    s.color = color;
    s.color_components = components.clone();
    let (sides, current) = (&mut s.border_color, &s.border_color_is_current);
    for (side, current) in [(&mut sides.top, current.top), (&mut sides.right, current.right), (&mut sides.bottom, current.bottom), (&mut sides.left, current.left)] {
        if current { *side = color; }
    }
    s
}

/// Are two computed styles the same but for `color` (and the borders drawn in it)?
fn differs_in_color_only(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    if std::ptr::eq(old, new) { return true; }
    // (An effect changes the color of a style without its borders.)
    with_color(new, old.color, &old.color_components) == with_color(old, old.color, &old.color_components)
}

/// Has the element a transition of its own for the inherited values that go down with a parent's
/// transition (`which`: color, visibility)? It goes its own way to the after-change value.
fn goes_its_own_way(style: &ComputedStyle, which: (bool, bool)) -> bool {
    if style.transitions.is_empty() { return false; }
    static PLACES: std::sync::OnceLock<(usize, usize)> = std::sync::OnceLock::new();
    let place = |p: Prop| ALL.iter().position(|q| *q == p).expect("an animated property");
    let &(color, visibility) = PLACES.get_or_init(|| (place(Prop::Color), place(Prop::Visibility)));
    let own = |i: usize| transition_for(style, i).is_some_and(|t| t.duration.max(0.0) + t.delay > 0.0);
    (!which.0 || own(color)) && (!which.1 || own(visibility))
}

fn style_of(page: &Page, key: NodeId) -> Option<&Rc<ComputedStyle>> {
    tree_style(&page.styles, key)
}

fn style_slot(page: &mut Page, key: NodeId) -> Option<&mut Option<Rc<ComputedStyle>>> {
    match key_pseudo(key) {
        None => page.styles.styles.get_mut(key),
        Some(p) => page.styles.pseudo_slot_mut(key_node(key), p),
    }
}

/// The target whose style `key` inherits: the originating element of a
/// pseudo-element, the parent of an element.
fn parent_key(page: &Page, key: NodeId) -> Option<NodeId> {
    if is_pseudo(key) { Some(key_node(key)) } else { page.doc.parent(key) }
}

/// Whether a property applies to the pseudo-element `key` names (only some
/// do for `::marker`, `::first-line` and `::first-letter`, CSS Pseudo 4 section 2).
fn key_allows(key: NodeId, name: &str) -> bool {
    match key_pseudo(key) {
        Some(rabbithole_css::PseudoElement::Marker) => rabbithole_style::cascade::marker_property(name),
        Some(rabbithole_css::PseudoElement::FirstLine) => rabbithole_style::cascade::first_line_property(name),
        Some(rabbithole_css::PseudoElement::FirstLetter) => rabbithole_style::cascade::first_letter_property(name),
        _ => true,
    }
}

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

/// The inherited properties an animation changed, for the elements below:
/// they take the animated value (Web Animations §5.4: it is the element's
/// computed value).
fn inherited_samples(style: &ComputedStyle, base: &ComputedStyle) -> Vec<rabbithole_css::Declaration> {
    let mut out = Vec::new();
    let mut set = |name: &str, value: &str| out.push(rabbithole_css::Declaration { name: name.into(), value: rabbithole_css::Tokenizer::tokenize(value), important: true });
    // (A color that is not legacy keeps its space.)
    let modern = style.color_components.as_ref().filter(|c| !c.0.legacy);
    if style.color != base.color || modern.is_some() && style.color_components != base.color_components {
        set("color", &modern.map_or_else(|| crate::css_color(style.color), |c| c.to_css()));
    }
    if (style.visibility, style.visibility_collapse) != (base.visibility, base.visibility_collapse) {
        set("visibility", match style.visibility {
            Visibility::Visible => "visible",
            Visibility::Hidden if style.visibility_collapse => "collapse",
            Visibility::Hidden => "hidden",
        });
    }
    out
}

impl Engine {
    /// Start / cancel effects after a restyle. `changes` lists the
    /// elements whose computed style changed (incremental restyle);
    /// `full` means every style was recomputed from scratch.
    pub(crate) fn animations_after_style(&self, page: &mut Page, changes: Vec<Change>, full: bool) {
        // Styles changed: look again at what was held in skipped contents.
        page.anim.transitions.iter_mut().for_each(|t| t.held = false);
        page.anim.animations.iter_mut().for_each(|a| a.held = false);
        if changes.is_empty() && !full && page.anim.base.is_empty() {
            return;
        }
        let now = now_ms(self);
        page.anim.generation += 1;
        let mut touched = std::mem::take(&mut page.anim.settled);
        let containers = std::mem::take(&mut page.anim.containers_changed);
        if !page.anim.script_nodes.is_empty() {
            // The keyframes of a script can say `inherit` or use units of the root or of a container, and the
            // element's own style be the one it was. (Those of CSS keep what they were resolved with.)
            let changed: std::collections::HashSet<NodeId> = changes.iter().map(|c| c.0).collect();
            let all = containers || page.doc.html_element().is_some_and(|r| changed.contains(&r));
            let around = |n: NodeId| if is_pseudo(n) { Some(key_node(n)) } else { page.doc.flat_parent(n) };
            touched.extend(page.anim.script_nodes.iter().filter(|&&n| all || around(n).is_some_and(|p| changed.contains(&p))));
        }
        // Animations whose keyframes use container units follow a resized container.
        if page.anim.animations.iter().any(|a| a.cq.is_some()) {
            let env = crate::media_env(page.viewport, false);
            let mut stale: Vec<NodeId> = page.anim.animations.iter()
                .filter(|a| a.cq.is_some_and(|b| b != rabbithole_css::container::unit_basis(&page.doc, key_node(a.node), &page.state, &env)))
                .map(|a| a.node)
                .collect();
            stale.sort_unstable();
            stale.dedup();
            for node in stale {
                if let Some(base) = page.anim.base.get(&node).cloned().or_else(|| style_of(page, node).cloned()) {
                    self.sync_animations(page, node, None, &base, now);
                    touched.push(node);
                }
            }
        }
        if full {
            // Overlays were dropped: take the new styles as bases, and pick
            // up animations on elements styled for the first time. (Changed
            // elements are handled with the changes below.)
            let changed: std::collections::HashSet<NodeId> = changes.iter().map(|c| c.0).collect();
            let nodes: Vec<NodeId> = page.anim.base.keys().copied().filter(|n| !changed.contains(n) && !is_view_transition(*n)).collect();
            for n in nodes {
                match style_of(page, n).cloned() {
                    Some(s) => {
                        page.anim.base.insert(n, s);
                    }
                    None => self.cancel_effects(page, n, false),
                }
                touched.push(n);
            }
            let count = page.styles.styles.len();
            page.anim.with_transitions.clear();
            // Every target with a style: the elements, then their
            // pseudo-elements.
            let mut keys: Vec<(NodeId, Rc<ComputedStyle>)> = Vec::new();
            for i in 0..count {
                if let Some(Some(s)) = page.styles.styles.get(i) {
                    keys.push((i, s.clone()));
                }
            }
            {
                use rabbithole_css::PseudoElement::*;
                let tree = &page.styles;
                for (pseudo, list) in [(Before, &tree.before), (After, &tree.after), (Marker, &tree.marker), (FirstLetter, &tree.first_letter), (FirstLine, &tree.first_line)] {
                    for (i, s) in list.iter().enumerate() {
                        let Some(s) = s.as_ref().filter(|s| !s.animations.is_empty() || !s.transitions.is_empty()) else { continue };
                        let which = if pseudo == Marker && page.doc.top_layer.contains(&i) { Backdrop } else { pseudo };
                        if let Some(key) = rabbithole_script::pseudo_key(i, Some(which)) {
                            keys.push((key, s.clone()));
                        }
                    }
                }
            }
            for (i, s) in keys {
                if !s.transitions.is_empty() {
                    page.anim.with_transitions.insert(i);
                }
                if s.animations.is_empty() || changed.contains(&i) || s.display.is_none() {
                    continue;
                }
                let node: NodeId = i;
                let base = page.anim.base.get(&node).cloned().unwrap_or(s);
                self.sync_animations(page, node, None, &base, now);
                // The overlay is applied over the base style.
                if page.anim.has_effects(node) {
                    page.anim.base.entry(node).or_insert(base);
                }
                touched.push(node);
            }
        }
        // Removing an element cancels its animations and transitions
        // (CSS Animations 2 §4.2, CSS Transitions 2 §5).
        if page.anim.has_removed_targets(&page.doc) {
            let removed: Vec<NodeId> = page.anim.animations.iter().map(|a| a.node).chain(page.anim.transitions.iter().map(|t| t.node))
                .filter(|&n| !page.doc.is_connected(key_node(n)))
                .collect();
            for node in removed {
                self.cancel_effects(page, node, true);
            }
        }
        // What is inside an element that got `display: none` has no style any more, and is not among the changes.
        let hidden: Vec<NodeId> = page.anim.animations.iter().map(|a| a.node).chain(page.anim.transitions.iter().map(|t| t.node))
            .filter(|&n| !is_pseudo(n) && page.styles.get(n).is_none())
            .collect();
        for node in hidden {
            self.cancel_effects(page, node, true);
        }
        // A `::backdrop` whose element left the top layer is gone: showing
        // the element again starts its animations anew.
        let closed: Vec<NodeId> = page.anim.animations.iter().map(|a| a.node)
            .filter(|&n| matches!(key_pseudo(n), Some(rabbithole_css::PseudoElement::Backdrop)) && !page.doc.top_layer.contains(&key_node(n)))
            .collect();
        for node in closed {
            self.cancel_effects(page, node, true);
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
                Some(s) if !s.display.is_none() || s.transitions.iter().any(|t| {
                    let property = t.property.trim();
                    property.eq_ignore_ascii_case("display") || t.allow_discrete && property.eq_ignore_ascii_case("all")
                }) => s,
                _ => {
                    if page.anim.has_effects(node) {
                        self.cancel_effects(page, node, true);
                    }
                    continue;
                }
            };
            let mut before = page.anim.base.get(&node).cloned().or(old.clone());
            // An element that was not rendered transitions from its
            // `@starting-style`.
            if !new.transitions.is_empty() && before.as_ref().is_none_or(|b| b.display.is_none()) {
                if let Some(start) = self.starting_style(page, node) {
                    before = Some(start);
                }
            }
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
                page.anim.sampled.remove(&node);
            }
        }
        // Keyframes that inherit, or name a registered property, follow a
        // parent or a registration that changed without the element's style.
        let mut dependent: Vec<NodeId> = page.anim.animations.iter().filter(|a| a.context.is_some()).map(|a| a.node).collect();
        dependent.sort_unstable();
        dependent.dedup();
        for node in dependent {
            let Some(base) = page.anim.base.get(&node).cloned() else { continue };
            let parent = parent_key(page, node).and_then(|p| style_of(page, p));
            let outdated = page.anim.animations.iter()
                .any(|a| a.node == node && a.context.as_deref().is_some_and(|c| !c.matches(page, &base, parent)));
            if outdated {
                self.sync_animations(page, node, None, &base, now);
                touched.push(node);
            }
        }
        page.anim.registrations = page.incr.style_engine().map(|style| style.registrations().clone());
        let vars = self.var_targets(page);
        touched.extend(vars.into_iter().filter(|n| page.anim.base.contains_key(n)));
        let mut seen = std::collections::HashSet::new();
        touched.retain(|&n| seen.insert(n));
        for n in touched {
            self.apply_overlay(page, n, now);
        }
        if page.anim.active() {
            page.anim.next_due = Some(now);
        }
    }

    /// Does anything below `node` take the value its transition gives to `color` or `visibility` now?
    fn followed_below(&self, page: &Page, node: NodeId, which: (bool, bool)) -> bool {
        use rabbithole_css::PseudoElement::*;
        // (All have a `::marker`; list items show it.)
        let marker = page.styles.get(node).is_some_and(|s| s.display == rabbithole_style::Display::ListItem);
        [Before, After, FirstLetter, FirstLine].into_iter().chain(marker.then_some(Marker)).any(|p| page.styles.pseudo(node, p).is_some())
            || page.doc.flat_child_elements(node).into_iter().any(|c| page.styles.get(c).is_some_and(|s| !goes_its_own_way(s, which)))
    }

    /// The effects of the pseudo-elements of `node` that were computed again have a new base.
    fn rebased_pseudos(&self, page: &mut Page, node: NodeId, old: &[(rabbithole_css::PseudoElement, Option<Rc<ComputedStyle>>)]) -> Vec<NodeId> {
        let mut out = Vec::new();
        for (which, _) in old {
            let which = if *which == rabbithole_css::PseudoElement::Marker && page.doc.top_layer.contains(&node) { &rabbithole_css::PseudoElement::Backdrop } else { which };
            let Some(key) = rabbithole_script::pseudo_key(node, Some(*which)).filter(|k| page.anim.has_effects(*k)) else { continue };
            if let Some(new) = style_of(page, key).cloned() {
                page.anim.base.insert(key, new);
                out.push(key);
            }
        }
        out
    }

    /// A restyle changed elements that a transition of an ancestor goes down to: what they and the ones around
    /// them inherit is the ancestor's after-change style until the effects are applied again.
    /// `changed` gets the styles without that transition.
    pub(crate) fn settle_transitions(&self, page: &mut Page, changed: &mut [Change]) {
        if !page.anim.sampled.values().any(|s| s.transitions) { return; }
        let mut roots: Vec<NodeId> = Vec::new();
        for (node, ..) in changed.iter() {
            let mut up = Some(key_node(*node));
            while let Some(n) = up {
                if !roots.contains(&n) && page.anim.sampled.get(&n).is_some_and(|s| s.transitions) { roots.push(n); }
                up = page.doc.flat_parent(n);
            }
        }
        if roots.is_empty() { return; }
        let base_url = page.base_url.to_string();
        // (The outermost first: the ones below read it.)
        let depth = |mut n: NodeId| { let mut d = 0; while let Some(p) = page.doc.flat_parent(n) { n = p; d += 1; } d };
        roots.sort_by_cached_key(|&n| (depth(n), n));
        for &root in &roots {
            page.anim.sampled.remove(&root);
            if let (Some(slot), Some(base)) = (page.styles.styles.get_mut(root).and_then(|s| s.as_mut()), page.anim.base.get(&root)) {
                // (One that changed itself has its new style already.)
                if !changed.iter().any(|c| c.0 == root) { *slot = base.clone(); }
            }
        }
        // (All below the outermost is computed with it.)
        let inner = |n: NodeId| { let mut up = page.doc.flat_parent(n); while let Some(p) = up { if roots.contains(&p) { return true; } up = page.doc.flat_parent(p); } false };
        let outer: Vec<NodeId> = roots.iter().copied().filter(|&n| !inner(n)).collect();
        page.anim.settled.extend(&roots);
        for root in outer {
            let opts = rabbithole_style::StyleOptions { state: &page.state, resolve_url: &crate::resolve_url, document_base: &base_url };
            let Some(engine) = page.incr.style_engine_mut() else { return };
            let parent = page.doc.flat_parent(root).and_then(|p| page.anim.lend_base(&mut page.styles, p, true));
            let updates = engine.sample_properties(&page.doc, &mut page.styles, &opts, root, Vec::new(), None, true);
            give_back(&mut page.styles, parent);
            for change in updates {
                page.incr.style_patched(change.node);
                crate::incremental::redraw_inline_svg(page, change.node);
                let again = self.rebased_pseudos(page, change.node, &change.pseudo_old);
                page.anim.settled.extend(again);
                if let Some(new) = change.new.filter(|_| page.anim.has_effects(change.node)) {
                    if !changed.iter().any(|c| c.0 == change.node) { page.anim.base.insert(change.node, new); }
                    page.anim.settled.push(change.node);
                }
            }
        }
        for (node, _, new) in changed.iter_mut() {
            if new.is_some() { *new = style_of(page, *node).cloned(); }
        }
    }

    fn starting_style(&self, page: &Page, key: NodeId) -> Option<Rc<ComputedStyle>> {
        let engine = page.incr.style_engine().filter(|engine| engine.has_starting_style())?;
        let _units = rabbithole_style::values::scope_unit_fonts_shared(&page.fonts, rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
        let base_url = page.base_url.to_string();
        let opts = rabbithole_style::StyleOptions { state: &page.state, resolve_url: &crate::resolve_url, document_base: &base_url };
        engine.starting_style(&page.doc, &opts, &page.styles, key_node(key), rabbithole_script::key_pseudo(key))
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
        let mut discrete: Vec<Prop> = page.anim.transitions.iter().filter(|t| t.node == node && matches!(t.prop, Prop::Discrete(_) | Prop::Custom(_))).map(|t| t.prop.clone()).collect();
        // (`font-palette`, `dynamic-range-limit`, `text-size-adjust` and `background-image`
        // interpolate, the last by switching halfway between two images, so
        // they transition without that.)
        for t in after.transitions.iter().filter(|t| !t.allow_discrete) {
            let all = t.property.trim().eq_ignore_ascii_case("all");
            let names = |wanted: &[&str]| t.property.split(',').any(|n| wanted.iter().any(|w| n.trim().eq_ignore_ascii_case(w)));
            if all || names(&["font-palette"]) {
                discrete.push(Prop::Discrete("font-palette"));
            }
            if all || names(&["dynamic-range-limit"]) {
                discrete.push(Prop::Discrete("dynamic-range-limit"));
            }
            if all || names(&["text-size-adjust", "-webkit-text-size-adjust", "-moz-text-size-adjust", "-ms-text-size-adjust"]) {
                discrete.push(Prop::Discrete("text-size-adjust"));
            }
            if all || names(&["background-image", "background"]) {
                discrete.push(Prop::Discrete("background-image"));
            }
        }
        for t in after.transitions.iter().filter(|t| t.allow_discrete) {
            if t.property.trim().eq_ignore_ascii_case("all") {
                discrete.extend(DISCRETE.iter().map(|n| Prop::Discrete(n)));
            } else {
                let mut declared = Vec::new();
                props_declared(&t.property, &mut declared);
                discrete.extend(declared.into_iter().filter(|p| matches!(p, Prop::Discrete(_))));
            }
        }
        if let Some(engine) = page.incr.style_engine() {
            for (name, registration) in engine.registrations().iter() {
                if !page.anim.registrations.as_ref().is_some_and(|r| r.contains_key(name)) { continue; }
                if before.registered_value(name) == after.registered_value(name) { continue; }
                if after.transitions.iter().any(|t| t.property == *name || t.property.eq_ignore_ascii_case("all")) {
                    discrete.push(custom::key(name, registration));
                }
            }
        }
        let mut seen = Vec::with_capacity(discrete.len());
        discrete.retain(|p| if seen.contains(p) { false } else { seen.push(p.clone()); true });
        // (`transition-property` names lowercased once, and only when a discrete
        // property needs them.)
        let names: Vec<String> = if discrete.is_empty() { Vec::new() } else { after.transitions.iter().map(|t| {
            let name = t.property.trim();
            if name.starts_with("--") { name.to_owned() } else { name.to_ascii_lowercase() }
        }).collect() };
        let candidates = ALL.iter().cloned().enumerate().filter(|(i, _)| wanted[*i]).map(|(i, p)| (Some(i), p)).chain(discrete.into_iter().map(|p| (None, p)));
        for (pi, p) in candidates {
            // Only the properties that apply to the pseudo-element transition.
            if !key_allows(node, p.name()) {
                continue;
            }
            // A script animation overrides both the before- and the
            // after-change value: no transition.
            if scripted.contains(&p) {
                continue;
            }
            // A finished transition a script still holds ends silently when the
            // property changes again.
            page.anim.transitions.retain(|t| !(t.finished && t.node == node && t.prop == p));
            let running = page.anim.transitions.iter().position(|t| t.node == node && t.prop == p);
            let matching = match pi {
                Some(pi) => transition_for(after, pi),
                None => names.iter().rposition(|n| p.covered_by_lower(n)).map(|i| &after.transitions[i]),
            };
            let spec = matching.filter(|t| t.duration.max(0.0) + t.delay > 0.0);
            if running.is_none() && spec.is_none() { continue; }
            // transition: all must not start a second transition for
            // the same color. Keep ordinary SVG fill and stroke transitions
            // on their existing property unless a longhand participates.
            if running.is_none() && matches!(p, Prop::Svg(_)) && spec.is_some_and(|t| t.property.trim().eq_ignore_ascii_case("all")) {
                use rabbithole_style::cascade::{svg_color_for_paint, svg_paint_for_color};
                let name = p.name();
                let longhand = svg_paint_for_color(name).is_some();
                if let Some(channel) = svg_color_for_paint(name).or_else(|| longhand.then_some(name)) {
                    let explicit = before.svg_props.iter().chain(&after.svg_props).any(|(n, _)| n == channel);
                    if longhand != explicit { continue; }
                }
            }
            let to = get(after, p.clone());
            let from = match running {
                Some(i) if !page.anim.transitions[i].clock.idle() => page.anim.transitions[i].value_at(now),
                _ => get_as(before, p.clone(), after.interpolate_size_keywords),
            };
            if let Some(i) = running {
                // Changing the duration alone does not interrupt an existing
                // transition. Removing the property from the matching list does.
                if (after.transitions.is_empty() || matching.is_some()) && page.anim.transitions[i].to == to {
                    continue; // still heading to the same value
                }
            }
            if let Some(i) = running {
                // Replaced or no longer transitioned: cancel.
                let t = page.anim.transitions.remove(i);
                if !t.hidden {
                    page.anim.events.push(QueuedEvent { node, ty: "transitioncancel", name: t.event_name().into(), elapsed: ((t.clock.local(now).unwrap_or(0.0) - t.delay).max(0.0) / 1000.0) as f32, transition: true });
                }
            }
            let Some(spec) = spec else { continue };
            if from == to {
                continue;
            }
            // An element without a box before the change (`display: none`)
            // has no before-change style to transition from.
            if before.display.is_none() {
                continue;
            }
            // `currentcolor` computes to itself: a border color that stays
            // `currentcolor` does not change when `color` does.
            if running.is_none() && is_current_color(before, p.clone()) && is_current_color(after, p.clone()) {
                continue;
            }
            // A value that only changes because it is inherited from a parent
            // transitioning the same property starts no transition of its own.
            // (Or whose font-relative length moves with a `font-size` transition the parent starts in the same change.)
            let generation = page.anim.generation;
            let follows = parent_key(page, node).is_some_and(|parent| {
                page.anim.transitions.iter().any(|t| {
                    t.node == parent
                        && !t.hidden
                        && ((t.prop == p && t.to == to && t.from == from)
                            || (t.prop == Prop::FontSize && t.generation == generation && p != Prop::FontSize && !matches!(to, Val::C(_) | Val::Cw(_))))
                })
            });
            // Normally only interpolable pairs start a transition.
            if !spec.allow_discrete && !interpolable(&from, &to) {
                continue;
            }
            let longhand = (p == Prop::BackgroundPosition)
                .then(|| match spec.property.trim().to_ascii_lowercase().as_str() {
                    "background-position-x" => Some("background-position-x"),
                    "background-position-y" => Some("background-position-y"),
                    _ => None,
                })
                .flatten();
            if !follows {
                page.anim.events.push(QueuedEvent { node, ty: "transitionrun", name: longhand.unwrap_or(p.name()).into(), elapsed: 0.0, transition: true });
            }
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
                phase: Phase::Idle,
                finished: false,
                held: false,
                exposed: std::cell::Cell::new(false),
                longhand,
                hidden: follows,
            });
        }
    }

    /// The frames of the `@keyframes` rule `name` for the target `node` with
    /// the base style `after`; `None` without such a rule.
    fn resolve_css_frames(&self, page: &Page, node: NodeId, name_scope: Option<NodeId>, name: &str, after: &ComputedStyle, parent: &ComputedStyle) -> Option<CssFrames> {
        let (definition_scope, raw) = page.styles.keyframes_for(&page.doc, name_scope, name)?;
        let viewport = (page.viewport.width, page.viewport.height);
        let root_fs = page.styles.root_font_size;
        let vars = raw.iter().any(|(_, decls)| decls.iter().any(|d| has_var(&d.value) || may_count_siblings(&d.value))).then(|| vars_of(page, node)).flatten();
        let mut frames: Vec<Keyframe> = Vec::new();
        let mut animates_transform = false;
        let dependent = raw.iter().any(|(_, decls)| decls.iter().any(context_dependent));
        let uses_cq = raw.iter().any(|(_, decls)| {
            decls.iter().any(|d| d.value.iter().any(|t| matches!(t, rabbithole_css::Token::Dimension(_, u) if u.len() >= 3 && u.as_bytes()[..2].eq_ignore_ascii_case(b"cq"))))
        });
        let cq = uses_cq.then(|| rabbithole_css::container::unit_basis(&page.doc, key_node(node), &page.state, &crate::media_env(page.viewport, false)));
        for (offsets, decls) in raw {
            if let Some((w, h)) = cq {
                rabbithole_style::values::set_container_unit_basis(w, h);
            }
            let decls = page.incr.style_engine().map_or_else(
                || std::borrow::Cow::Borrowed(decls.as_slice()),
                |style| style.resolve_keyframe_functions(&page.doc, &page.styles, key_node(node), definition_scope, decls),
            );
            // Only some properties animate on a pseudo-element.
            let decls: std::borrow::Cow<[rabbithole_css::Declaration]> = if is_pseudo(node) && decls.iter().any(|d| !key_allows(node, &d.name)) {
                std::borrow::Cow::Owned(decls.iter().filter(|d| key_allows(node, &d.name)).cloned().collect())
            } else {
                decls
            };
            let decls = with_vars(page, node, vars.as_ref(), decls, true);
            let styled = rabbithole_style::cascade::apply_over_resolving(after, parent, &decls, root_fs, viewport,
                &|raw| animation_url(page, page.styles.keyframe_base(definition_scope, name), raw));
            let mut declared: Vec<Prop> = Vec::new();
            for d in decls.iter() {
                props_declared(&d.name, &mut declared);
            }
            animates_transform |= declared.iter().any(|p| matches!(p, Prop::Transform | Prop::Translate | Prop::Rotate | Prop::Scale));
            let mut values: Vec<(Prop, Val)> = declared.into_iter().map(|p| (p.clone(), get_as(&styled, p, after.interpolate_size_keywords))).collect();
            custom::append_frames(page, &styled, parent, &decls, root_fs, viewport, &mut values);
            let easing = decls.iter().rev().find(|d| !d.important && matches!(d.name.as_str(), "animation-timing-function" | "-webkit-animation-timing-function"))
                .and_then(|d| rabbithole_style::props::misc::timing_name(rabbithole_css::function::trim(&d.value)))
                .map(|name| parse_easing(&name));
            for &o in offsets {
                let composite = decls.iter().any(|d| !d.important && d.name == "animation-composition")
                    .then(|| styled.animation_composition.as_deref().and_then(|ops| ops.first().copied()))
                    .flatten();
                frames.push(Keyframe { easing: easing.clone(), composite, offset: o.clamp(0.0, 1.0), values: values.clone() });
            }
        }
        frames.sort_by(|a, b| a.offset.partial_cmp(&b.offset).unwrap_or(std::cmp::Ordering::Equal));
        let vars = vars.and_then(|v| VarDeps::of(&v, raw.iter().flat_map(|(_, decls)| decls.iter()), || rabbithole_style::cascade::tree_position(&page.doc, key_node(node))));
        Some(CssFrames { frames, animates_transform, cq, dependent, vars })
    }

    /// Resolve the CSS keyframes of `node` again whose custom properties
    /// changed since; the animations keep their time.
    fn refresh_css_frames(&self, page: &mut Page, node: NodeId, base: &ComputedStyle) {
        if !page.anim.animations.iter().any(|a| a.node == node && a.vars.is_some()) {
            return;
        }
        let Some(now) = vars_of(page, node) else { return };
        for i in 0..page.anim.animations.len() {
            let a = &mut page.anim.animations[i];
            if a.node != node || a.vars.as_mut().is_none_or(|v| v.current(&now, &page.doc, key_node(node))) {
                continue;
            }
            let (name, scope) = (a.name.clone(), a.name_scope);
            let _font_units = rabbithole_style::values::scope_unit_fonts(Some(page.fonts.clone()), rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
            let parent = parent_key(page, node).and_then(|p| style_of(page, p).cloned()).unwrap_or_else(|| Rc::new(ComputedStyle::initial()));
            if let Some(new) = self.resolve_css_frames(page, node, scope, &name, base, &parent) {
                let a = &mut page.anim.animations[i];
                (a.frames, a.animates_transform, a.vars) = (new.frames, new.animates_transform, new.vars);
            }
        }
    }

    /// Targets of effects whose keyframes refer to a custom property that
    /// has another value now.
    pub(crate) fn var_targets(&self, page: &mut Page) -> Vec<NodeId> {
        let Page { anim, incr, doc, .. } = page;
        let Some(engine) = incr.style_engine() else { return Vec::new() };
        let vars = |key: NodeId| engine.element_vars(key_node(key), key_pseudo(key));
        let mut out: Vec<NodeId> = anim.animations.iter_mut()
            .filter_map(|a| (!a.vars.as_mut()?.current(&vars(a.node), doc, key_node(a.node))).then_some(a.node))
            .collect();
        if anim.script_frames.values().any(|f| f.vars.is_some()) {
            if let Some(reg) = &anim.script {
                for e in reg.borrow().effects.iter() {
                    if anim.script_frames.get_mut(&e.id).and_then(|f| f.vars.as_mut()).is_some_and(|v| !v.current(&vars(e.node), doc, key_node(e.node))) {
                        out.push(e.node);
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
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
                if !a.finished && a.phase != Phase::Idle {
                    let elapsed = (a.active_time(now) / 1000.0) as f32;
                    page.anim.events.push(QueuedEvent { node, ty: "animationcancel", name: a.name, elapsed, transition: false });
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
            // Container units in the keyframes follow the container's size:
            // when it changed the keyframes are resolved again (the
            // animation keeps its time).
            let cq_now = existing.filter(|&i| page.anim.animations[i].cq.is_some()).map(|_| {
                rabbithole_css::container::unit_basis(&page.doc, key_node(node), &page.state, &crate::media_env(page.viewport, false))
            });
            let current_raw = page.styles.keyframes_shared(&page.doc, name_scope, &spec.name);
            let same_rule = |a: &Animation| match (&a.raw, &current_raw) {
                (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y,
                (None, None) => true,
                _ => false,
            };
            // Frames computed from a style that has since changed are
            // computed again; the animation keeps its time.
            let outdated = existing.and_then(|i| page.anim.animations[i].context.as_deref()).is_some_and(|c| {
                let parent = parent_key(page, node).and_then(|p| style_of(page, p));
                !c.matches(page, after, parent)
            });
            let mut refresh = false;
            if let Some(a) = existing.map(|i| &mut page.anim.animations[i]).filter(|a| a.name_scope == name_scope && (a.cq.is_none() || a.cq == cq_now) && same_rule(a)) {
                a.set_paused(spec.paused, now);
                a.index = index;
                if a.tl.is_none() && !a.clock.api {
                    // CSS Animations 1 §3: a change of the timing
                    // properties updates the animation, running or not.
                    a.delay = spec.delay as f64 * 1000.0;
                    a.duration = spec.duration as f64 * 1000.0;
                    a.iterations = spec.iterations.map(|n| n as f64);
                    a.direction = spec.direction.clone();
                    a.fill = spec.fill_mode.clone();
                    a.timing = spec.timing.clone();
                    a.easing = parse_easing(&spec.timing);
                }
                if a.finished && a.tl.is_none() && !a.clock.api {
                    // A finished animation a script still holds plays on
                    // if the new timing no longer ends it.
                    if a.phase_at(now) != Phase::After {
                        if let Some(h) = a.clock.hold.take() {
                            a.clock.start = Some(now - h / a.clock.rate);
                        }
                        a.finished = false;
                        a.phase = Phase::Active;
                    }
                }
                let fresh = TlBinding::for_spec(spec).filter(|_| !is_pseudo(node));
                if a.tl.as_ref().map(|t| (&t.spec, t.start, t.end)) != fresh.as_ref().map(|t| (&t.spec, t.start, t.end)) {
                    // (A change of timeline restarts the sampling.)
                    a.tl = fresh;
                    if a.tl.is_some() {
                        a.delay = 0.0;
                        a.clock = Clock { start: None, hold: None, rate: 1.0, api: false, pending: false };
                    } else {
                        a.clock = Clock::pending();
                        a.phase = Phase::Idle;
                        a.finished = false;
                    }
                } else if let Some(t) = a.tl.as_mut() {
                    t.paused = spec.paused;
                }
                if !outdated {
                    continue;
                }
                refresh = true;
            }
            if existing.is_none() && old_names.contains(&(spec.name.as_str(), name_scope)) && page.anim.base.contains_key(&node) {
                continue;
            }
            let parent = parent_key(page, node).and_then(|p| style_of(page, p).cloned()).unwrap_or_else(|| Rc::new(ComputedStyle::initial()));
            let Some(CssFrames { frames, animates_transform, cq, dependent, vars }) = self.resolve_css_frames(page, node, name_scope, &spec.name, after, &parent) else { continue };
            let context = dependent.then(|| Box::new(FrameContext {
                base: after.clone(),
                parent: parent.clone(),
                registrations: page.incr.style_engine().map(|s| s.registrations().clone()),
                root: FrameContext::root_of(page),
            }));
            if let Some(i) = existing.filter(|_| refresh) {
                let a = &mut page.anim.animations[i];
                (a.frames, a.animates_transform, a.cq, a.context, a.vars) = (frames, animates_transform, cq, context, vars);
                continue;
            }
            // A move into a shadow tree can change the matching keyframes
            // while the same animation name keeps its identity and time.
            let (id, clock, phase, iteration, finished) = if let Some(i) = existing {
                let a = &mut page.anim.animations[i];
                a.set_paused(spec.paused, now);
                (a.id, a.clock.clone(), a.phase, a.iteration, a.finished)
            } else {
                page.anim.next_id += 1;
                let mut clock = Clock::pending();
                if spec.paused {
                    clock.pending = false;
                }
                (page.anim.next_id, clock, Phase::Idle, 0, false)
            };
            let tl = TlBinding::for_spec(spec).filter(|_| !is_pseudo(node));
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
                phase,
                iteration,
                finished,
                tl,
                held: false,
                exposed: std::cell::Cell::new(existing.is_some_and(|i| page.anim.animations[i].exposed.get())),
                cq,
                raw: current_raw,
                context,
                vars,
            };
            let mut animation = animation;
            if animation.tl.is_some() {
                // Scroll-driven: the timeline sets the time; `auto` and
                // zero durations fill the range, and infinite iterations
                // count as one.
                animation.delay = 0.0;
                if animation.duration <= 0.0 {
                    animation.duration = 1000.0;
                }
                animation.iterations = Some(animation.iterations.unwrap_or(1.0));
                animation.clock = Clock { start: None, hold: None, rate: 1.0, api: false, pending: false };
                animation.phase = Phase::Idle;
                animation.finished = false;
            }
            if let Some(i) = existing {
                page.anim.animations[i] = animation;
            } else {
                page.anim.animations.push(animation);
            }
        }
        page.anim.has_tl = page.anim.animations.iter().any(|a| a.tl.is_some());
        if page.anim.has_tl {
            page.anim.tl_pending = true;
        }
    }

    /// Whether a CSS animation of the view transition tree has yet to end
    /// (running or paused).
    pub(crate) fn view_transition_animating(&self, page: &Page) -> bool {
        page.anim.animations.iter().any(|a| !a.finished && is_view_transition(a.node))
    }

    /// Remove the view transition tree: its effects end with it.
    pub(crate) fn drop_view_transition_styles(&self, page: &mut Page) {
        if let Some(html) = page.doc.html_element() {
            let atoms: Vec<u16> = page.styles.vt.keys().copied().collect();
            for atom in atoms {
                if let Some(key) = rabbithole_script::pseudo_key(html, Some(rabbithole_css::PseudoElement::ViewTransition(atom))) {
                    self.cancel_effects(page, key, false);
                }
            }
        }
        page.styles.vt.clear();
        page.styles.vt_keyframes.clear();
    }

    fn cancel_effects(&self, page: &mut Page, node: NodeId, events: bool) {
        let now = now_ms(self);
        let a = &mut page.anim;
        let mut ev = Vec::new();
        a.transitions.retain(|t| {
            if t.node == node {
                let elapsed = ((t.clock.local(now).unwrap_or(0.0) - t.delay).max(0.0) / 1000.0) as f32;
                if !t.hidden && !t.finished {
                    ev.push(QueuedEvent { node, ty: "transitioncancel", name: t.event_name().into(), elapsed, transition: true });
                }
                false
            } else {
                true
            }
        });
        a.animations.retain(|x| {
            if x.node == node {
                if !x.finished && x.phase != Phase::Idle {
                    ev.push(QueuedEvent { node, ty: "animationcancel", name: x.name.clone(), elapsed: (x.active_time(now) / 1000.0) as f32, transition: false });
                }
                false
            } else {
                true
            }
        });
        a.base.remove(&node);
        a.sampled.remove(&node);
        a.has_tl = a.animations.iter().any(|x| x.tl.is_some());
        if events {
            a.events.extend(ev);
        }
    }

    fn css_animation_style(&self, page: &Page, node: NodeId, base: &ComputedStyle, now: f64) -> ComputedStyle {
        let mut style = base.clone();
        for t in page.anim.transitions_of(node) {
            // A follower keeps the pace of the parent transition it mirrors
            // (scripts seek that one).
            let clock = if t.hidden {
                parent_key(page, node).and_then(|p| page.anim.transitions.iter().find(|q| q.node == p && q.prop == t.prop && !q.hidden)).map_or(&t.clock, |q| &q.clock)
            } else {
                &t.clock
            };
            if !clock.idle() {
                set(&mut style, t.prop.clone(), &t.value_with(clock, now));
            }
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

    /// A sampled custom property can change other properties, pseudo
    /// elements and descendants. Reuse the normal cascade only for such
    /// samples, then layer the element's remaining effects over the result.
    fn apply_overlay(&self, page: &mut Page, node: NodeId, now: f64) -> bool {
        let mut pending = Vec::new();
        let mut changed = self.apply_node_overlay(page, node, now, &mut pending);
        // A recascaded child can have independent effects. Process them
        // in tree order without growing the native stack for nested targets.
        while let Some(child) = pending.pop() {
            changed |= self.apply_node_overlay(page, child, now, &mut pending);
        }
        changed
    }

    /// The effects of `node` over its cascade with the animated custom
    /// properties. Those already won it: their temporary important priority
    /// prevents a second addition of a composite keyframe value.
    fn sampled_overlay(&self, page: &mut Page, node: NodeId, sampled: &Rc<ComputedStyle>, now: f64) -> ComputedStyle {
        self.refresh_css_frames(page, node, sampled);
        let mut style = self.css_animation_style(page, node, sampled, now);
        if page.anim.script_nodes.contains(&node) {
            self.apply_script_effects(page, node, sampled, &mut style, None);
        }
        style
    }

    fn apply_node_overlay(&self, page: &mut Page, node: NodeId, now: f64, pending: &mut Vec<NodeId>) -> bool {
        let Some(base) = page.anim.base.get(&node).cloned() else { return false };
        let shown = if is_pseudo(node) { None } else { page.styles.get(node).cloned() };
        self.refresh_css_frames(page, node, &base);
        let mut style = self.css_animation_style(page, node, &base, now);
        if page.anim.script_nodes.contains(&node) {
            self.apply_script_effects(page, node, &base, &mut style, None);
        }
        // (Animated custom properties are not sampled on pseudo-elements.)
        let mut samples = if is_pseudo(node) { Vec::new() } else { style.sampled_declarations(&base) };
        let which = (style.color != base.color || style.color_components != base.color_components, (style.visibility, style.visibility_collapse) != (base.visibility, base.visibility_collapse));
        let mut transitions = false;
        let mut inherited = Vec::new();
        if !is_pseudo(node) && (which.0 || which.1) {
            // (What a transition changes, the descendants with one of their own do not follow. Most have none
            // that does, such as a label with its text.)
            let only = !page.anim.script_nodes.contains(&node) && !page.anim.animations.iter().any(|a| a.node == node);
            if !only || self.followed_below(page, node, which) { inherited = inherited_samples(&style, &base); }
            transitions = only && !inherited.is_empty() && samples.is_empty();
        }
        let which = if let (Some(s), true) = (page.anim.sampled.get(&node), samples.is_empty() && inherited.is_empty()) {
            transitions = s.transitions;
            let has = |name: &str| s.values.iter().any(|d| d.name == *name);
            (has("color"), has("visibility"))
        } else { which };
        let own = (!inherited.is_empty()).then(|| (style.color, style.color_components.clone(), style.visibility, style.visibility_collapse));
        samples.extend(inherited);
        let restore = samples.is_empty() && page.anim.sampled.remove(&node).is_some();
        let mut recascaded = false;
        // The elements below that changed (`plain`: with the styles before and after, and nothing else of them).
        let (mut below, mut plain): (Vec<NodeId>, Option<[Vec<Recolored>; 2]>) = (Vec::new(), Some(Default::default()));
        let followers = page.anim.sampled.get(&node).filter(|s| transitions && which == (true, false) && !restore && Rc::ptr_eq(&s.base, &base)
            && samples.len() == 1 && vars_of(page, node).as_ref() == Some(&s.vars))
            .and_then(|s| s.followers.clone())
            .filter(|f| f[1..].iter().all(|f| !page.anim.base.contains_key(&f.node)));
        let kept = page.anim.sampled.get(&node).filter(|s| Rc::ptr_eq(&s.base, &base) && s.values == samples && vars_of(page, node).as_ref() == Some(&s.vars)).map(|s| s.style.clone());
        if let Some(sampled) = kept {
            // Nothing recomputed the element since and the values are the same.
            style = self.sampled_overlay(page, node, &sampled, now);
        } else if let (Some(list), Some(last)) = (&followers, page.anim.sampled.get(&node).map(|s| s.style.clone())) {
            recascaded = true;
            let mut known: FxHashMap<*const ComputedStyle, (Rc<ComputedStyle>, Rc<ComputedStyle>)> = FxHashMap::default();
            // (Equal ones become one: the next frame has fewer to make.)
            let mut made: Vec<Rc<ComputedStyle>> = Vec::new();
            let mut take = |slot: &mut Rc<ComputedStyle>| {
                // (The old one is kept: its address is the key.)
                let new = known.entry(Rc::as_ptr(slot)).or_insert_with(|| {
                    let new = with_color(slot, style.color, &style.color_components);
                    let new = made.iter().find(|m| ***m == new).cloned().unwrap_or_else(|| {
                        let new = Rc::new(new);
                        if made.len() < 16 { made.push(new.clone()); }
                        new
                    });
                    (slot.clone(), new)
                }).1.clone();
                (std::mem::replace(slot, new.clone()), new)
            };
            let [elements, markers] = plain.as_mut().expect("just made");
            for f in list.iter() {
                if f.node != node {
                    let Some((old, new)) = page.styles.styles.get_mut(f.node).and_then(|s| s.as_mut()).map(&mut take) else { continue };
                    below.push(f.node);
                    elements.push((f.node, old, new));
                }
                if let Some((old, new)) = page.styles.marker.get_mut(f.node).and_then(|s| s.as_mut()).filter(|_| f.marker).map(&mut take) {
                    markers.push((f.node, old, new));
                }
            }
            let sampled = Rc::new(with_color(&last, style.color, &style.color_components));
            // (The effects over it are those over the base, that had its other values.)
            style = if style.border_color == base.border_color { with_color(&style, style.color, &style.color_components) } else { self.sampled_overlay(page, node, &sampled, now) };
            let kept = page.anim.sampled.get_mut(&node).expect("it has followers");
            kept.style = sampled;
            kept.values = samples;
        } else if !samples.is_empty() || restore {
            let values = samples.clone();
            let _units = rabbithole_style::values::scope_unit_fonts_shared(&page.fonts, rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
            let base_url = page.base_url.to_string();
            let opts = rabbithole_style::StyleOptions {
                state: &page.state,
                resolve_url: &crate::resolve_url,
                document_base: &base_url,
            };
            if let Some(engine) = page.incr.style_engine_mut() {
                let parent = page.doc.flat_parent(node).and_then(|p| page.anim.lend_base(&mut page.styles, p, false));
                let apart = |style: &ComputedStyle| goes_its_own_way(style, which);
                let updates = engine.sample_properties(&page.doc, &mut page.styles, &opts, node, samples, transitions.then_some(&apart as &dyn Fn(&ComputedStyle) -> bool), false);
                give_back(&mut page.styles, parent);
                recascaded = !updates.is_empty();
                let taken = page.styles.get(node).cloned();
                let took = |s: &ComputedStyle| taken.as_ref().is_some_and(|t| t.color == s.color && t.color_components == s.color_components);
                let own_marker = updates.iter().any(|c| c.node == node && c.pseudo_changed);
                let mut follow = (transitions && which == (true, false) && !restore && taken.as_ref().is_some_and(|t| differs_in_color_only(&base, t)))
                    .then(|| vec![Follower { node, marker: own_marker }]);
                // (Siblings share their styles.)
                let mut compared: Option<(Rc<ComputedStyle>, Rc<ComputedStyle>)> = None;
                let mut only_color = |a: &Rc<ComputedStyle>, b: &Rc<ComputedStyle>| {
                    if compared.as_ref().is_some_and(|(x, y)| Rc::ptr_eq(x, a) && Rc::ptr_eq(y, b)) { return true; }
                    let only = differs_in_color_only(a, b);
                    if only { compared = Some((a.clone(), b.clone())); }
                    only
                };
                for change in updates.into_iter().rev() {
                    if crate::incremental::redraw_inline_svg(page, change.node) { plain = None; }
                    // Of its pseudo-elements the `::marker` alone, and in its color.
                    let marker = match &change.pseudo_old[..] {
                        [(rabbithole_css::PseudoElement::Marker, Some(old))] => page.styles.marker[change.node].clone().filter(|new| only_color(old, new)).map(|new| (change.node, old.clone(), new)),
                        _ => None,
                    };
                    if change.pseudo_changed && marker.is_none() { (plain, follow) = (None, None); }
                    if marker.as_ref().is_some_and(|m| !took(&m.2)) { follow = None; }
                    if let (Some([_, markers]), Some(m)) = (&mut plain, marker) { markers.push(m); }
                    if change.node != node {
                        below.push(change.node);
                        let pair = change.old.as_ref().zip(change.new.as_ref()).filter(|(a, b)| only_color(a, b));
                        if !pair.is_some_and(|(_, b)| took(b)) || page.anim.base.contains_key(&change.node) { follow = None; }
                        if let Some(list) = &mut follow { list.push(Follower { node: change.node, marker: change.pseudo_changed }); }
                        match (pair, &mut plain) {
                            (Some((old, new)), Some([elements, _])) => elements.push((change.node, old.clone(), new.clone())),
                            _ => plain = None,
                        }
                    }
                    if change.node != node && page.anim.has_effects(change.node) {
                        if let Some(new) = change.new {
                            page.anim.base.insert(change.node, new);
                            if !pending.contains(&change.node) {
                                pending.push(change.node);
                            }
                        }
                    }
                    pending.extend(self.rebased_pseudos(page, change.node, &change.pseudo_old));
                }
                if !restore {
                    if let Some((sampled, vars)) = page.styles.get(node).cloned().zip(vars_of(page, node)) {
                        style = self.sampled_overlay(page, node, &sampled, now);
                        page.anim.sampled.insert(node, Sampled { base, values, style: sampled, vars, transitions, followers: follow.map(Rc::from) });
                    }
                }
            }
        }
        if let Some((color, components, visibility, collapse)) = own {
            // The second cascade took the sampled values for the underlying ones.
            style.color = color;
            style.color_components = components;
            style.visibility = visibility;
            style.visibility_collapse = collapse;
        }
        let changed = style_of(page, node).map(|s| **s != style).unwrap_or(true);
        if changed && is_view_transition(node) {
            // No box of the layout: only the painted tree follows.
            if let Some(slot) = style_slot(page, node) {
                *slot = Some(Rc::new(style));
                page.incr.dl_dirty = true;
            }
            return true;
        }
        if changed {
            page.styles.any_position_area |= style.needs_anchor_layout();
            page.styles.any_motion_path |= style.has_motion_path();
            if is_pseudo(node) {
                // The originating element rebuilds its boxes, generated ones included.
                if let Some(slot) = style_slot(page, node) {
                    *slot = Some(Rc::new(style));
                    page.incr.style_patched(key_node(node));
                    page.note_moved_images(Some(key_node(node)));
                }
                return true;
            }
            if let Some(slot) = page.styles.styles.get_mut(node) {
                let style = Rc::new(style);
                let old = slot.replace(style.clone());
                let moved = old.as_ref().is_some_and(|old| old.transform != style.transform || old.transform3d != style.transform3d || old.motion != style.motion);
                // A transform or opacity step that moves nothing layout reads
                // (a spinner) repaints without laying the ancestors out again.
                let clean = page.incr.layout_current() && !page.incr.has_box_damage();
                let inside_svg = crate::incremental::redraw_inline_svg(page, node);
                let patch = clean && !crate::incremental::paint_patch_off();
                if inside_svg { plain = None; }
                if patch && below.is_empty() && !recascaded && inside_svg && old.is_some_and(|old| {
                    let mut same = (*style).clone();
                    same.opacity = old.opacity;
                    same.transform = old.transform.clone();
                    same == *old
                }) {
                    page.incr.style_patched_image_only();
                } else if patch && below.is_empty() && !recascaded && page.layout.patch_paint_style(&page.doc, node, &style) {
                    page.incr.style_patched_paint_only();
                } else if patch && !below.is_empty() && self.recolor(page, node, shown.as_ref(), plain) {
                    page.incr.style_patched_paint_only();
                } else {
                    page.incr.style_patched(node);
                    below.iter().for_each(|&n| page.incr.style_patched(n));
                    if !moved {
                        page.note_moved_images(None);
                    }
                }
                if moved {
                    page.note_moved_images(Some(node));
                }
            }
        } else if recascaded {
            let patch = page.incr.layout_current() && !page.incr.has_box_damage() && !crate::incremental::paint_patch_off();
            if patch && self.recolor(page, node, shown.as_ref(), plain) {
                page.incr.style_patched_paint_only();
            } else {
                page.incr.style_patched(node);
                below.iter().for_each(|&n| page.incr.style_patched(n));
            }
        }
        changed || recascaded
    }

    /// `node` (it showed `shown`) and the elements `below` it differ from what was laid out in nothing but
    /// `color`: give the boxes and the text the new one in place. False: lay them out.
    fn recolor(&self, page: &mut Page, node: NodeId, shown: Option<&Rc<ComputedStyle>>, below: Option<[Vec<Recolored>; 2]>) -> bool {
        let (Some(shown), Some([mut changes, markers]), Some(now)) = (shown, below, page.styles.get(node).cloned()) else { return false };
        if shown.color == now.color || page.styles.any_first_letter || page.styles.any_first_line || !page.doc.top_layer.is_empty() { return false; }
        // (The ones below were compared when they changed.)
        if !differs_in_color_only(shown, &now) { return false; }
        if !Rc::ptr_eq(shown, &now) { changes.push((node, shown.clone(), now)); }
        let mut styles: FxHashMap<*const ComputedStyle, Rc<ComputedStyle>> = FxHashMap::default();
        for (_, old, new) in &changes {
            if let Some(known) = styles.get(&Rc::as_ptr(old)) {
                if !Rc::ptr_eq(known, new) && **known != **new { return false; }
            } else {
                styles.insert(Rc::as_ptr(old), new.clone());
            }
        }
        let nodes = changes.into_iter().map(|(n, old, _)| (n, old)).collect();
        let markers = markers.into_iter().map(|(n, old, new)| (n, (old.color, new.color))).collect();
        page.layout.recolor(&page.doc, node, &rabbithole_layout::Recolor::new(styles, nodes, markers))
    }

    /// Apply the script effects in effect on `node` (composite order up to
    /// `upto`) over `style` (the base style with CSS effects applied).
    fn apply_script_effects(&self, page: &mut Page, node: NodeId, base: &Rc<ComputedStyle>, style: &mut ComputedStyle, upto: Option<u64>) {
        // A keyframe value can refer to another animated registered
        // property with var(). Apply the effects again, substituting what
        // the previous round produced (a few rounds cover chains).
        let waits = page.anim.script.as_ref().is_some_and(|r| r.borrow().effects_of(node)
            .any(|e| e.frames.iter().any(|f| f.decls.iter().any(|(n, t)| n.starts_with("--") && t.contains("var(")))));
        if !waits {
            self.apply_script_effects_once(page, node, base, style, upto, None);
            return;
        }
        let original = style.clone();
        if !self.apply_script_effects_once(page, node, base, style, upto, None) {
            return;
        }
        for _ in 0..3 {
            let previous = std::mem::replace(style, original.clone());
            self.apply_script_effects_once(page, node, base, style, upto, Some(&previous));
            if style.registered_entries() == previous.registered_entries() {
                break;
            }
        }
    }

    /// Returns whether an effect has keyframe values that wait on other
    /// animated properties (`resolve` supplies the values to substitute).
    fn apply_script_effects_once(
        &self, page: &mut Page, node: NodeId, base: &Rc<ComputedStyle>, style: &mut ComputedStyle, upto: Option<u64>,
        resolve: Option<&ComputedStyle>,
    ) -> bool {
        let mut waiting = false;
        let Some(reg) = page.anim.script.clone() else { return false };
        let reg = reg.borrow();
        let base_key = Rc::as_ptr(base) as usize;
        let parent_rc = parent_key(page, node).and_then(|p| style_of(page, p).cloned());
        let parent_key = parent_rc.as_ref().map_or(0, |s| Rc::as_ptr(s) as usize);
        let registry_key = page.incr.style_engine().map_or(0, |s| Rc::as_ptr(s.registrations()).cast::<u8>() as usize);
        // The per-element index (linear scan when the registry changed
        // since it was built).
        let indexed: Vec<usize> = if page.anim.script_index_gen == reg.generation {
            page.anim.script_index.get(&node).cloned().unwrap_or_default()
        } else {
            reg.effects.iter().enumerate().filter(|(_, e)| e.node == node && e.progress.is_some()).map(|(i, _)| i).collect()
        };
        // Values the effects applied so far produced, before the style's
        // own clamping (opacity, ...).
        let mut raw: Vec<(Prop, Val)> = Vec::new();
        for e in indexed.into_iter().filter_map(|i| reg.effects.get(i)) {
            if upto.is_some_and(|o| e.order > o) {
                break;
            }
            let Some(progress) = e.progress else { continue };
            let units = |cq: bool| (page.styles.root_font_size, cq.then(|| rabbithole_css::container::unit_basis(&page.doc, key_node(node), &page.state, &crate::media_env(page.viewport, false))));
            let units_now = page.anim.script_frames.get(&e.id).map(|f| units(f.units.1.is_some()));
            let needs_vars = page.anim.script_frames.get(&e.id).is_some_and(|f| f.vars.is_some());
            let vars = if needs_vars { vars_of(page, node) } else { None };
            let fresh = page.anim.script_frames.get_mut(&e.id).is_some_and(|f| f.version == e.frames_version && f.base == base_key && f.parent == parent_key && f.registry == registry_key
                && Some(f.units) == units_now && f.vars.as_mut().is_none_or(|v| vars.as_ref().is_some_and(|now| v.current(now, &page.doc, key_node(node)))));
            if !fresh {
                let units = units(e.frames.iter().any(|f| f.decls.iter().any(|(_, v)| v.contains("var(") || v.as_bytes().windows(2).any(|w| w.eq_ignore_ascii_case(b"cq")))));
                let (frames, vars) = self.resolve_script_frames(page, node, base, &e.frames, units.1);
                page.anim.script_frames.insert(e.id, ScriptFrames { version: e.frames_version, base: base_key, parent: parent_key, registry: registry_key, units, vars, frames, _held: (base.clone(), parent_rc.clone(), page.incr.style_engine().map(|s| s.registrations().clone())) });
            }
            let Some(sf) = page.anim.script_frames.get(&e.id) else { continue };
            // (`composite`, then ` accumulate` for an accumulating
            // iteration composite.)
            // (An optional `before` marks the before flag of step easings.)
            let mut words = e.composite.split_whitespace();
            let effect_composite = Composite::parse(words.next().unwrap_or("replace")).unwrap_or(Composite::Replace);
            let (mut accumulate, mut before) = (false, false);
            for w in words {
                match w {
                    "accumulate" => accumulate = true,
                    "before" => before = true,
                    _ => {}
                }
            }
            let iterations = if accumulate && e.iteration >= 1.0 { e.iteration.min(1e9) as u64 } else { 0 };
            let waits = custom::has_deferred(&sf.frames);
            waiting |= waits;
            let substituted;
            let frames = match resolve.filter(|_| waits) {
                Some(source) => {
                    substituted = custom::resolve_deferred(page, node, source, &sf.frames, page.styles.root_font_size, (page.viewport.width, page.viewport.height));
                    &substituted[..]
                }
                None => &sf.frames[..],
            };
            for (p, v) in script_effect_values(frames, progress, effect_composite, style, &raw, iterations, before) {
                if base.important.as_ref().is_some_and(|names| names.iter().any(|n| p.covered_by(n))) {
                    continue;
                }
                set(style, p.clone(), &v);
                // (Later effects composite onto the unclamped value.)
                match raw.iter_mut().find(|(q, _)| *q == p) {
                    Some(slot) => slot.1 = v,
                    None => raw.push((p, v)),
                }
            }
        }
        waiting
    }

    /// Computed values of script keyframes, as `@keyframes` frames are
    /// computed for CSS animations.
    fn resolve_script_frames(&self, page: &Page, node: NodeId, base: &ComputedStyle, frames: &[rabbithole_script::WebAnimKeyframe], container: Option<(f32, f32)>) -> (Vec<ScriptKeyframe>, Option<Box<VarDeps>>) {
        let _font_units = rabbithole_style::values::scope_unit_fonts(Some(page.fonts.clone()), rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
        let parent = parent_key(page, node).and_then(|p| style_of(page, p).cloned()).unwrap_or_else(|| Rc::new(ComputedStyle::initial()));
        let viewport = (page.viewport.width, page.viewport.height);
        let root_fs = page.styles.root_font_size;
        let vars = vars_of(page, node);
        let mut var_decls: Vec<rabbithole_css::Declaration> = Vec::new();
        let mut counting: Vec<rabbithole_css::Declaration> = Vec::new();
        let resolved = frames
            .iter()
            .map(|f| {
                if let Some((w, h)) = container { rabbithole_style::values::set_container_unit_basis(w, h); }
                let text: String = f.decls.iter().filter(|(p, _)| key_allows(node, p)).map(|(p, v)| format!("{p}: {v};")).collect();
                let decls = rabbithole_css::parse_declaration_list(&text);
                counting.extend(decls.iter().filter(|d| may_count_siblings(&d.value)).cloned());
                // Script keyframes have no originating stylesheet. Resolve
                // element-dependent functions in the target's tree scope.
                let decls = page.incr.style_engine().map_or_else(
                    || std::borrow::Cow::Borrowed(decls.as_slice()),
                    |style| style.resolve_keyframe_functions(&page.doc, &page.styles, key_node(node), page.doc.containing_shadow_root(key_node(node)), &decls),
                );
                // (Those in custom properties wait for what other effects make
                // of the property: see `apply_script_effects`.)
                var_decls.extend(decls.iter().filter(|d| has_var(&d.value)).cloned());
                let decls = with_vars(page, node, vars.as_ref(), decls, false);
                let styled = rabbithole_style::cascade::apply_over_resolving(base, &parent, &decls, root_fs, viewport,
                    &|raw| animation_url(page, None, raw));
                let mut declared: Vec<Prop> = Vec::new();
                for d in decls.iter() {
                    props_declared(&d.name, &mut declared);
                }
                let mut values: Vec<(Prop, Val)> = declared.into_iter().map(|p| (p.clone(), get_as(&styled, p, base.interpolate_size_keywords))).collect();
                custom::append_frames(page, &styled, &parent, &decls, root_fs, viewport, &mut values);
                // Keyframes composite before any clamping: an opacity
                // outside 0..1 keeps its value (the style clamps it).
                for (name, text) in &f.decls {
                    if name.eq_ignore_ascii_case("opacity") {
                        if let Some(x) = unclamped_opacity(text) {
                            for v in values.iter_mut().filter(|v| v.0 == Prop::Opacity) {
                                v.1 = Val::F(x);
                            }
                        }
                    }
                }
                ScriptKeyframe { offset: f.offset as f32, easing: parse_easing(&f.easing), composite: Composite::parse(&f.composite), values }
            })
            .collect();
        (resolved, vars.and_then(|v| VarDeps::of(&v, var_decls.iter().chain(&counting), || rabbithole_style::cascade::tree_position(&page.doc, key_node(node)))))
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
        let connected: Vec<NodeId> = nodes.into_iter().filter(|n| page.doc.is_connected(key_node(*n))).collect();
        // Elements not styled yet (inserted since the last restyle) get
        // their effects once styled: apply this generation again then.
        let unstyled = connected.iter().any(|n| style_of(page, *n).is_none());
        page.anim.script_gen = if unstyled { generation.wrapping_sub(1) } else { generation };
        let nodes: std::collections::HashSet<NodeId> = connected.into_iter().filter(|n| style_of(page, *n).is_some()).collect();
        let old = std::mem::replace(&mut page.anim.script_nodes, nodes);
        let mut all: Vec<NodeId> = old.union(&page.anim.script_nodes).copied().collect();
        all.sort_unstable();
        let before = page.incr.generation();
        let now = now_ms(self);
        for n in all {
            if !page.anim.has_effects(n) {
                if page.anim.sampled.contains_key(&n) {
                    self.apply_overlay(page, n, now);
                }
                if let Some(base) = page.anim.base.remove(&n) {
                    if let Some(slot) = style_slot(page, n) {
                        *slot = Some(base);
                        page.incr.style_patched(key_node(n));
                        crate::incremental::redraw_inline_svg(page, key_node(n));
                        page.note_moved_images(Some(key_node(n)));
                        page.anim.unseen.push(key_node(n));
                    }
                }
                continue;
            }
            if !page.anim.base.contains_key(&n) {
                let Some(s) = style_of(page, n).cloned() else { continue };
                page.anim.base.insert(n, s);
            }
            if self.apply_overlay(page, n, now) {
                page.anim.unseen.push(key_node(n));
            }
        }
        page.incr.generation() != before
    }

    /// Observers look at what script animations moved, wherever their values
    /// were taken in (a script can read a style in the middle of a task).
    pub(crate) fn notify_script_animations(&self, page: &mut Page) {
        let unseen = std::mem::take(&mut page.anim.unseen);
        let Some(host) = page.script.host.as_mut() else { return };
        for n in unseen {
            host.invalidate_animated_box(&page.doc, n, || false);
        }
    }

    /// Style of `node` with its CSS effects and the script effects up to
    /// composite order `order` applied (`commitStyles`).
    pub(crate) fn script_animation_style(&self, page: &mut Page, node: NodeId, order: u64) -> Option<Rc<ComputedStyle>> {
        self.sync_script_animations(page);
        let base = page.anim.base.get(&node).cloned().or_else(|| style_of(page, node).cloned())?;
        let now = now_ms(self);
        let mut style = self.css_animation_style(page, node, &base, now);
        self.apply_script_effects(page, node, &base, &mut style, Some(order));
        Some(Rc::new(style))
    }

    /// `nodes` were restyled without a reported change: their current
    /// style (equal to the animated one) is their new base style.
    /// `lent`: what the restyle compared them with, and found them equal to.
    pub(crate) fn refresh_animation_bases(&self, page: &mut Page, nodes: &[NodeId], lent: &FxHashMap<NodeId, Rc<ComputedStyle>>) {
        let now = now_ms(self);
        for &n in nodes {
            let Some(base) = page.anim.base.get(&n) else { continue };
            // (One without others in it was compared with what it shows.)
            let Some(s) = lent.get(&n).or_else(|| style_of(page, n).filter(|_| childless(&page.doc, n))).cloned() else { continue };
            if Rc::ptr_eq(base, &s) { continue; }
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
                    if name.starts_with("--") {
                        out.push(match page.incr.style_engine().and_then(|s| s.registrations().get(name)) {
                            Some(reg) => custom::key(name, reg),
                            None => custom::unregistered(name),
                        });
                    } else {
                        props_declared(name, &mut out);
                    }
                }
            }
        }
        out
    }

    /// The `@keyframes` rule of animation `a` as script rows: one per
    /// (keyframe block, offset) in source order with the specified easing
    /// and composite (empty when absent) and the computed value of every
    /// animated longhand the block declares, plus the element's current
    /// value of every property animated anywhere (the implicit keyframes).
    #[allow(clippy::type_complexity)]
    fn css_keyframe_rows(&self, page: &Page, a: &Animation) -> (Vec<(f64, String, String, Vec<(String, String)>)>, Vec<(String, String)>) {
        let _font_units = rabbithole_style::values::scope_unit_fonts(Some(page.fonts.clone()), rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
        let Some((scope, raw)) = page.styles.keyframes_for(&page.doc, a.name_scope, &a.name) else { return (Vec::new(), Vec::new()) };
        let Some(base) = page.anim.base.get(&a.node).cloned().or_else(|| style_of(page, a.node).cloned()) else { return (Vec::new(), Vec::new()) };
        let parent = parent_key(page, a.node).and_then(|p| style_of(page, p).cloned()).unwrap_or_else(|| Rc::new(ComputedStyle::initial()));
        let viewport = (page.viewport.width, page.viewport.height);
        let root_fs = page.styles.root_font_size;
        let vars = vars_of(page, a.node);
        let mut rows = Vec::new();
        let mut animated: Vec<Prop> = Vec::new();
        for (offsets, decls) in raw {
            let decls = page.incr.style_engine().map_or_else(
                || std::borrow::Cow::Borrowed(decls.as_slice()),
                |style| style.resolve_keyframe_functions(&page.doc, &page.styles, key_node(a.node), scope, decls),
            );
            let decls = with_vars(page, a.node, vars.as_ref(), decls, true);
            let mut easing = String::new();
            let mut composite = String::new();
            let mut kept: Vec<rabbithole_css::Declaration> = Vec::new();
            for d in decls.iter() {
                let value = rabbithole_script::tokens_text(&d.value);
                match d.name.as_str() {
                    // A `var()` that did not resolve falls back to the
                    // animation's own timing function.
                    "animation-timing-function" => {
                        if !value.contains("var(") {
                            easing = value.trim().to_string();
                        }
                    }
                    "animation-composition" => composite = value.trim().to_ascii_lowercase(),
                    // `!important` declarations in a keyframe are ignored.
                    n if d.important || n.starts_with("--") || n.starts_with("animation-") => {}
                    _ => kept.push(d.clone()),
                }
            }
            let styled = rabbithole_style::cascade::apply_over_resolving(&base, &parent, &kept, root_fs, viewport,
                &|raw| animation_url(page, page.styles.keyframe_base(scope, &a.name), raw));
            let mut block: Vec<Prop> = Vec::new();
            for d in &kept {
                props_declared(&d.name, &mut block);
            }
            let mut values: Vec<(String, String)> = block.iter().map(|p| (p.name().to_string(), rabbithole_script::computed_style_value(&styled, p.name()))).collect();
            let mut custom_values = Vec::new();
            custom::append_frames(page, &styled, &parent, &decls, root_fs, viewport, &mut custom_values);
            // (Like Chrome, only the registered ones are listed.)
            custom_values.retain(|(prop, _)| custom::is_registered(prop));
            for (prop, v) in custom_values {
                if let Val::Custom(value) = v {
                    values.push((prop.name().to_owned(), custom::serialize(&value)));
                    block.push(prop);
                }
            }
            for p in &block {
                if !animated.contains(p) {
                    animated.push(p.clone());
                }
            }
            for o in offsets {
                rows.push((o.clamp(0.0, 1.0) as f64, easing.clone(), composite.clone(), values.clone()));
            }
        }
        let base_values = animated.iter().map(|p| {
            let value = match p {
                Prop::Custom(key) => custom::underlying_css(page, key_node(a.node), &base, key),
                _ => rabbithole_script::computed_style_value(&base, p.name()),
            };
            (p.name().to_owned(), value)
        }).collect();
        (rows, base_values)
    }

    /// Script view of a CSS transition / animation.
    fn css_info_of(&self, page: &Page, id: u64) -> Option<rabbithole_script::CssAnimationInfo> {
        use rabbithole_script::CssAnimationInfo;
        if let Some(t) = page.anim.transitions.iter().find(|t| t.id == id) {
            t.exposed.set(true);
            return Some(CssAnimationInfo {
                timeline: None,
                id,
                node: t.node,
                transition: true,
                name: t.event_name().to_string(),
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
                base_values: Vec::new(),
            });
        }
        if let Some(a) = page.anim.animations.iter().find(|a| a.id == id) {
            a.exposed.set(true);
            let (keyframes, base_values) = self.css_keyframe_rows(page, a);
            let timeline = a.tl.as_ref().map(|t| {
                let mut info = rabbithole_script::CssTimelineInfo { range_start: t.start.css(true), range_end: t.end.css(false), ..Default::default() };
                if let Some(d) = timelines::describe(page, a.node, &t.spec) {
                    info.kind = if d.view { "view" } else { "scroll" }.into();
                    (info.source, info.root) = match d.source {
                        timelines::Scroller::Root => (None, true),
                        timelines::Scroller::Node(n) => (Some(n), false),
                    };
                    info.subject = d.subject;
                    info.axis = d.axis.css().into();
                    info.inset = format!("{} {}", length_css(d.inset.start), length_css(d.inset.end));
                }
                info
            });
            return Some(CssAnimationInfo {
                timeline,
                id,
                node: a.node,
                transition: false,
                name: rabbithole_style::props::misc::plain_keyframes_name(&a.name).to_owned(),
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
                base_values,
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
            .filter(|t| !t.hidden && !(t.finished && t.phase == Phase::After) && rendered(page, t.node))
            .map(|t| t.id)
            .chain(page.anim.animations.iter().filter(|a| !(a.finished && a.phase == Phase::After && !matches!(a.fill.as_str(), "forwards" | "both")) && rendered(page, a.node)).map(|a| a.id))
            .collect();
        ids.into_iter().filter_map(|id| self.css_info_of(page, id)).collect()
    }

    pub(crate) fn css_animation_info(&self, page: &Page, id: u64) -> Option<rabbithole_script::CssAnimationInfo> {
        self.css_info_of(page, id)
    }

    /// A script set a CSS transition / animation's playback. Returns
    /// whether a style changed.
    pub(crate) fn set_css_animation(&self, page: &mut Page, id: u64, start: Option<f64>, hold: Option<f64>, rate: f64, now: f64) -> bool {
        let clock = Clock { start, hold, rate, api: true, pending: false };
        let mut node = None;
        if let Some(t) = page.anim.transitions.iter_mut().find(|t| t.id == id) {
            if clock.idle() && !matches!(t.phase, Phase::Idle | Phase::After) {
                let elapsed = (t.active_time(now) / 1000.0) as f32;
                page.anim.events.push(QueuedEvent { node: t.node, ty: "transitioncancel", name: t.event_name().into(), elapsed, transition: true });
                t.phase = Phase::Idle;
            }
            t.clock = clock;
            t.finished = false;
            t.held = false;
            node = Some(t.node);
        } else if let Some(a) = page.anim.animations.iter_mut().find(|a| a.id == id) {
            if clock.idle() && !matches!(a.phase, Phase::Idle | Phase::After) {
                let elapsed = (a.active_time(now) / 1000.0) as f32;
                page.anim.events.push(QueuedEvent { node: a.node, ty: "animationcancel", name: a.name.clone(), elapsed, transition: false });
                a.phase = Phase::Idle;
            }
            a.clock = clock;
            // Any change of its playback runs the phase check again.
            a.finished = false;
            a.held = false;
            node = Some(a.node);
        }
        let Some(node) = node else { return false };
        if !page.anim.base.contains_key(&node) {
            let Some(s) = style_of(page, node).cloned() else { return false };
            page.anim.base.insert(node, s);
        }
        let before = page.incr.generation();
        self.apply_overlay(page, node, now);
        // Elements that inherit a transitioning value follow its clock.
        let followers: Vec<NodeId> = page.anim.transitions.iter().filter(|t| t.hidden && parent_key(page, t.node) == Some(node)).map(|t| t.node).collect();
        for f in followers {
            self.apply_overlay(page, f, now);
        }
        page.anim.next_due = Some(now);
        page.incr.generation() != before
    }

    /// Advance transitions and animations; queue their events. Returns
    /// whether a style changed (relayout / repaint needed).
    pub(crate) fn advance_css_animations(&self, page: &mut Page) -> bool {
        if !page.anim.active() || (page.offscreen && page.script.host.as_ref().is_none_or(|h| h.throttling())) {
            return false;
        }
        let now = now_ms(self);
        let mut tl_changed = false;
        if page.anim.tl_pending {
            // (Sampling happens in the layout flush, which has the geometry.)
            let before = page.incr.generation();
            page.anim.tl_frame = true;
            self.flush_layout(page);
            page.anim.tl_frame = false;
            tl_changed = page.incr.generation() != before;
            if tl_changed {
                if let Some(host) = page.script.host.as_mut() {
                    host.invalidate_rendering();
                }
            }
        }
        let min_interval = page.anim.throttle_ms.max(page.anim.pace_ms);
        if min_interval > 0.0 && now - page.anim.last_advance < min_interval && page.anim.events.is_empty() {
            page.anim.next_due = Some(page.anim.last_advance + min_interval);
            return tl_changed;
        }
        page.anim.last_advance = now;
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
            let t = &page.anim.transitions[i];
            if t.hidden {
                // A follower ends with the parent transition it mirrors.
                let (node, prop) = (t.node, t.prop.clone());
                let alive = parent_key(page, node).is_some_and(|parent| page.anim.transitions.iter().any(|p| p.node == parent && p.prop == prop && !p.finished));
                if !alive {
                    page.anim.transitions.remove(i);
                    nodes.push(node);
                    continue;
                }
            }
            let t = &mut page.anim.transitions[i];
            if t.finished {
                i += 1;
                continue;
            }
            nodes.push(t.node);
            if t.hidden {
                let Some(local) = t.clock.local(now) else {
                    i += 1;
                    continue;
                };
                if local >= t.delay + t.duration && t.clock.rate > 0.0 {
                    let t = page.anim.transitions.remove(i);
                    page.anim.ended.insert(t.id);
                } else {
                    i += 1;
                }
                continue;
            }
            let new = t.phase_at(now);
            let old = t.phase;
            if new != old && in_hidden_contents(&page.doc, &page.styles, t.node) {
                // (Seen again, and reported, once the contents are shown.)
                page.anim.transitions[i].held = new == Phase::After && page.anim.transitions[i].clock.rate >= 0.0;
                i += 1;
                continue;
            }
            let duration = t.duration.max(0.0);
            let interval_start = (-t.delay).min(duration).max(0.0);
            let (node, name) = (t.node, t.event_name().to_owned());
            let mut ev = |ty: &'static str, elapsed: f64| page.anim.events.push(QueuedEvent { node, ty, name: name.clone(), elapsed: (elapsed / 1000.0) as f32, transition: true });
            match (old, new) {
                (Phase::Idle | Phase::Before, Phase::Active) => ev("transitionstart", interval_start),
                (Phase::Idle | Phase::Before, Phase::After) => {
                    ev("transitionstart", interval_start);
                    ev("transitionend", duration);
                }
                (Phase::Active, Phase::Before) => ev("transitionend", interval_start),
                (Phase::Active, Phase::After) => ev("transitionend", duration),
                (Phase::After, Phase::Active) => ev("transitionstart", duration),
                (Phase::After, Phase::Before) => {
                    ev("transitionstart", duration);
                    ev("transitionend", interval_start);
                }
                _ => {}
            }
            let t = &mut page.anim.transitions[i];
            t.phase = new;
            if new == Phase::After && t.clock.rate >= 0.0 {
                if t.exposed.get() {
                    t.finished = true;
                    t.clock.hold = Some((t.delay + t.duration).max(0.0));
                    i += 1;
                } else {
                    let t = page.anim.transitions.remove(i);
                    page.anim.ended.insert(t.id);
                }
            } else {
                i += 1;
            }
        }
        // Followers whose parent transition ended in this very pass end with
        // it (the value they inherit changes in the same frame).
        let mut j = 0;
        while j < page.anim.transitions.len() {
            let t = &page.anim.transitions[j];
            let (node, prop) = (t.node, t.prop.clone());
            let orphan = t.hidden && !parent_key(page, node).is_some_and(|parent| page.anim.transitions.iter().any(|p| p.node == parent && p.prop == prop && !p.finished));
            if orphan {
                page.anim.transitions.remove(j);
                nodes.push(node);
            } else {
                j += 1;
            }
        }
        // Animations: events on phase changes (Web Animations §4.5, CSS
        // Animations 2 §4.2).
        for a in page.anim.animations.iter_mut() {
            nodes.push(a.node);
            if a.finished || a.tl.is_some() {
                continue;
            }
            nodes.push(a.node);
            let new = a.phase_at(now);
            let old = a.phase;
            let changes = new != old || new == Phase::Active && a.current_iteration(now) != a.iteration;
            if changes && in_hidden_contents(&page.doc, &page.styles, a.node) {
                a.held = (new == Phase::After && a.clock.rate >= 0.0) || (new == Phase::Before && a.clock.rate < 0.0);
                continue;
            }
            let active = a.active_duration();
            let interval_start = (-a.delay).min(active).max(0.0);
            let name = a.name.clone();
            let node = a.node;
            let mut ev = |ty: &'static str, elapsed: f64| page.anim.events.push(QueuedEvent { node, ty, name: name.clone(), elapsed: (elapsed / 1000.0) as f32, transition: false });
            match (old, new) {
                (Phase::Idle | Phase::Before, Phase::Active) => ev("animationstart", interval_start),
                (Phase::Idle | Phase::Before, Phase::After) => {
                    ev("animationstart", interval_start);
                    ev("animationend", active);
                }
                (Phase::Active, Phase::Before) => ev("animationend", interval_start),
                (Phase::Active, Phase::After) => ev("animationend", active),
                (Phase::After, Phase::Active) => ev("animationstart", active),
                (Phase::After, Phase::Before) => {
                    ev("animationstart", active);
                    ev("animationend", interval_start);
                }
                _ => {}
            }
            if new == Phase::Active {
                let it = a.current_iteration(now);
                if old == Phase::Active && it != a.iteration {
                    ev("animationiteration", it.max(a.iteration) as f64 * a.duration);
                }
                a.iteration = it;
            }
            a.phase = new;
            if (new == Phase::After && a.clock.rate >= 0.0) || (new == Phase::Before && a.clock.rate < 0.0) {
                a.finished = true;
                if a.exposed.get() {
                    // Held at its end, as a finished animation is.
                    let at = if a.clock.rate < 0.0 { 0.0 } else { (a.delay + active).max(0.0) };
                    a.clock.hold = Some(at);
                }
            }
        }
        // Finished animations without forwards fill stop affecting style.
        let ended = &mut page.anim.ended;
        page.anim.animations.retain(|a| {
            let keep = !(a.finished && !(a.fill == "forwards" || a.fill == "both" || a.exposed.get()));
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
        let _font_units = rabbithole_style::values::scope_unit_fonts_shared(&page.fonts, rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
        if let Some(engine) = page.incr.style_engine_mut() { engine.begin_sample_frame(); }
        // (Looking through all of them for each element is slow with thousands.)
        page.anim.places = (page.anim.transitions.len() > 256).then(|| {
            let mut places: FxHashMap<NodeId, Vec<u32>> = FxHashMap::default();
            for (i, t) in page.anim.transitions.iter().enumerate() { places.entry(t.node).or_default().push(i as u32); }
            places
        });
        for n in &nodes {
            let previous = style_of(page, *n).cloned();
            if !page.anim.has_effects(*n) {
                // Last effect ended: back to the base style.
                if page.anim.sampled.contains_key(n) {
                    self.apply_overlay(page, *n, now);
                }
                if let Some(base) = page.anim.base.remove(n) {
                    if let Some(slot) = style_slot(page, *n) {
                        *slot = Some(base);
                        page.incr.style_patched(key_node(*n));
                        page.note_moved_images(Some(key_node(*n)));
                        crate::incremental::redraw_inline_svg(page, key_node(*n));
                    }
                }
            } else if !self.apply_overlay(page, *n, now) {
                continue;
            }
            if is_pseudo(*n) {
                // (Its boxes belong to the originating element: observers see a full change.)
                if let Some(host) = page.script.host.as_mut() {
                    host.invalidate_animated_box(&page.doc, key_node(*n), || false);
                }
                continue;
            }
            // Changes to a running 2D transform keep its containing block.
            // Anchors, motion paths and clamped scrollers can carry their
            // effects outside the subtree, so keep the full check there.
            if let Some(host) = page.script.host.as_mut() {
                host.invalidate_animated_box(&page.doc, *n, || {
                    let Some((old, new)) = previous.as_ref().zip(page.styles.get(*n)) else { return false };
                    if page.styles.any_position_area || page.styles.any_motion_path || !page.scroll_offsets.is_empty()
                        || old.transform.is_empty() || new.transform.is_empty()
                        || !old.transform.iter().chain(new.transform.iter()).all(rabbithole_style::TransformOp::is_2d)
                    {
                        return false;
                    }
                    let mut style = (**new).clone();
                    style.transform = old.transform.clone();
                    style == **old
                });
            }
        }
        page.anim.places = None;
        if let Some(engine) = page.incr.style_engine_mut() { engine.end_sample_frame(); }
        page.anim.next_due = Some(now + 16.0);
        page.incr.generation() != before || tl_changed
    }

    /// Sample the scroll-driven animations now if they are due (a scroller
    /// moved or the layout changed). Called with a current layout.
    /// Returns whether a style was patched (another layout is due).
    pub(crate) fn sample_timelines_now(&self, page: &mut Page) -> bool {
        let layouts = page.incr.stats.layout_full + page.incr.stats.layout_incremental;
        if !page.anim.has_tl {
            page.anim.tl_pending = false;
            return false;
        }
        if !page.anim.tl_pending && page.anim.tl_layouts == layouts && !(!page.anim.tl_frame && page.anim.has_fresh_tl()) {
            return false;
        }
        // Outside a frame only the animations never sampled are (a script's
        // flush must not snapshot the running ones).
        let only_fresh = !page.anim.tl_frame;
        if !only_fresh {
            page.anim.tl_pending = false;
            page.anim.tl_layouts = layouts;
        }
        let now = now_ms(self);
        let samples: Vec<(usize, Option<f64>)> = page
            .anim
            .animations
            .iter()
            .enumerate()
            .filter_map(|(i, a)| {
                let t = a.tl.as_ref().filter(|t| !t.paused && (!only_fresh || t.fresh))?;
                let p = if rendered(page, a.node) { timelines::progress(page, a.node, &t.spec, t.start, t.end) } else { None };
                Some((i, p))
            })
            .collect();
        let mut touched: Vec<NodeId> = Vec::new();
        for (i, p) in samples {
            let a = &mut page.anim.animations[i];
            let Some(t) = a.tl.as_mut() else { continue };
            t.fresh = false;
            if t.last == p && (p.is_some() || t.phase == TlPhase::Inactive) {
                continue;
            }
            t.last = p;
            let phase = match p {
                None => TlPhase::Inactive,
                Some(p) if p < 0.0 => TlPhase::Before,
                Some(p) if p < 1.0 => TlPhase::Active,
                Some(_) => TlPhase::After,
            };
            let old = std::mem::replace(&mut t.phase, phase);
            let total = a.duration * a.iterations.unwrap_or(1.0);
            a.clock = match p {
                Some(p) => Clock { start: None, hold: Some(p * total), rate: 1.0, api: false, pending: false },
                None => Clock { start: None, hold: None, rate: 1.0, api: false, pending: false },
            };
            // Events as the progress crosses the range (CSS Animations 2).
            let (node, name) = (a.node, a.name.clone());
            let elapsed = (total / 1000.0) as f32;
            let mut ev = |ty: &'static str, elapsed: f32| page.anim.events.push(QueuedEvent { node, ty, name: name.clone(), elapsed, transition: false });
            use TlPhase::*;
            match (old, phase) {
                (Inactive | Before, Active) | (After, Active) => ev("animationstart", 0.0),
                (Inactive | Before, After) => {
                    ev("animationstart", 0.0);
                    ev("animationend", elapsed);
                }
                (Active, After) | (Active, Before) => ev("animationend", elapsed),
                (After, Before) => {
                    ev("animationstart", elapsed);
                    ev("animationend", 0.0);
                }
                _ => {}
            }
            let a = &mut page.anim.animations[i];
            if phase == Active {
                let it = (p.unwrap_or(0.0) * a.iterations.unwrap_or(1.0)).floor() as i64;
                if it > a.iteration && old == Active {
                    a.iteration = it;
                    let name = a.name.clone();
                    page.anim.events.push(QueuedEvent { node, ty: "animationiteration", name, elapsed: (it as f64 * page.anim.animations[i].duration / 1000.0) as f32, transition: false });
                } else {
                    page.anim.animations[i].iteration = it;
                }
            }
            touched.push(node);
        }
        touched.sort_unstable();
        touched.dedup();
        let mut patched = false;
        let _font_units = rabbithole_style::values::scope_unit_fonts_shared(&page.fonts, rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
        for n in touched {
            if page.anim.base.contains_key(&n) {
                patched |= self.apply_overlay(page, n, now);
            }
        }
        patched
    }

    /// Deliver queued transition/animation events.
    pub(crate) fn dispatch_animation_events(&self, page: &mut Page) -> ScriptOutcome {
        let mut events = std::mem::take(&mut page.anim.events);
        // Events of one frame go out in composite order, which places an
        // element's pseudo-elements between it and its children
        // (css-animations-2 §4.1, css-transitions-2 §5.1). Stable: the
        // events of one target keep their order.
        if events.iter().any(|e| is_pseudo(e.node)) {
            events.sort_by_cached_key(|e| (!e.transition, event_order(&page.doc, e.node)));
        }
        // CSS events run before the script host pumps its animation frame.
        // Listeners must see the time of this sample, even after a long task.
        if !events.is_empty() {
            if let Some(host) = page.script.host.as_ref() {
                host.sample_animation_timeline(page.anim.last_advance);
            }
        }
        let mut out = ScriptOutcome::default();
        for e in events {
            // (A removed element still gets its cancel events.)
            if !page.doc.is_connected(key_node(e.node)) && !e.ty.ends_with("cancel") {
                continue;
            }
            let pseudo = key_pseudo(e.node).map_or("", rabbithole_script::pseudo_name).to_string();
            let init = EventInit {
                bubbles: true,
                cancelable: matches!(e.ty, "transitionrun" | "transitionstart" | "transitionend" | "transitioncancel") && false,
                detail: Some(EventDetail::Animation { name: rabbithole_style::props::misc::plain_keyframes_name(&e.name).to_owned(), elapsed: e.elapsed, pseudo, transition: e.transition }),
            };
            let o = self.dispatch_event(page, key_node(e.node), e.ty, init);
            out.merge(o);
        }
        out
    }
}

/// Where a target key sorts among the events of a frame: its element's
/// place in the tree, then the element itself, `::marker`, `::before`,
/// other pseudo-elements and `::after`, all before the element's children.
fn event_order(doc: &rabbithole_dom::Document, key: NodeId) -> Vec<(u8, usize)> {
    use rabbithole_css::PseudoElement::*;
    let mut node = key_node(key);
    let mut path = Vec::new();
    while let Some(parent) = doc.parent(node) {
        let mut index = 0;
        let mut at = node;
        while let Some(previous) = doc.prev_sibling(at) {
            index += 1;
            at = previous;
        }
        path.push((1, index));
        node = parent;
    }
    path.reverse();
    path.push((0, match key_pseudo(key) {
        None => 0,
        Some(Marker) => 1,
        Some(Before) => 2,
        Some(After) => 4,
        Some(_) => 3,
    }));
    path
}

fn length_css(l: Length) -> String {
    match l {
        Length::Auto => "auto".into(),
        Length::Px(v) => format!("{v}px"),
        Length::Percent(v) => format!("{v}%"),
        _ => "auto".into(),
    }
}

/// Is the target in skipped contents? Its animations run on, but send no
/// events there (CSS Contain 2 §4).
fn in_hidden_contents(doc: &rabbithole_dom::Document, styles: &rabbithole_style::StyledTree, key: NodeId) -> bool {
    let node = key_node(key);
    let first = if key_pseudo(key).is_some() { Some(node) } else { doc.flat_parent(node) };
    std::iter::successors(first, |&a| doc.flat_parent(a))
        .any(|a| styles.get(a).is_some_and(|s| s.skips_contents()))
}

/// Is `node` connected and rendered (not `display: none`)?
fn rendered(page: &Page, node: NodeId) -> bool {
    page.doc.is_connected(key_node(node)) && style_of(page, node).is_some_and(|s| !s.display.is_none())
}

/// `under` accumulated with `v`: as `add`, except that lists combine
/// their items pairwise.
fn accumulate_values(under: &Val, v: &Val) -> Val {
    match (under, v) {
        (Val::Custom(x), Val::Custom(y)) => custom::add(x, y, true).unwrap_or_else(|| v.clone()),
        // (Pairwise, the shorter list padded with identity functions; from
        // the first pair that does not match on, the rest of both lists
        // accumulates as one matrix each.)
        (Val::T(a), Val::T(b)) if !a.is_empty() && !b.is_empty() => {
            let (pa, pb) = (pad_transforms(a, b), pad_transforms(b, a));
            let mut out = Vec::with_capacity(pa.len());
            for (i, (x, y)) in pa.iter().zip(&pb).enumerate() {
                if let Some(op) = accumulate_transform(x, y) {
                    out.push(op);
                    continue;
                }
                match accumulate_matrices(&pa[i..], &pb[i..]) {
                    Some(op) => out.push(op),
                    None => return add_values(under, v),
                }
                break;
            }
            Val::T(out)
        }
        (Val::Sh(a), Val::Sh(b)) => accumulate_shadows(a, b).map(Val::Sh).unwrap_or_else(|| v.clone()),
        (Val::Fl(a), Val::Fl(b)) => accumulate_filters(a, b).map(Val::Fl).unwrap_or_else(|| v.clone()),
        _ => add_values(under, v),
    }
}

/// Transform lists that do not match function by function accumulated as
/// matrices (CSS Transforms 2 §accumulation of matrices): the decomposed
/// translations and skews add, scales add their distance from one, the
/// rotations compose. A singular matrix cannot be decomposed: the effect
/// value replaces the underlying one. `None` when a list needs the box size.
fn accumulate_matrices(a: &[TransformOp], b: &[TransformOp]) -> Option<TransformOp> {
    if !a.iter().chain(b.iter()).all(TransformOp::is_2d) {
        let (ma, mb) = (matrix3d_of(a)?, matrix3d_of(b)?);
        return Some(op_of_matrix3d(rabbithole_gfx::mat4::accumulate(&ma, &mb).unwrap_or(mb)));
    }
    let (ma, mb) = (matrix_of(a)?, matrix_of(b)?);
    Some(TransformOp::Matrix(accumulate_matrix_2d(ma, mb).unwrap_or(mb)))
}

fn accumulate_matrix_2d(a: [f32; 6], b: [f32; 6]) -> Option<[f32; 6]> {
    if matrix_is_singular(&a) || matrix_is_singular(&b) {
        return None;
    }
    let (da, db) = (decompose_2d(a), decompose_2d(b));
    let tr = [da.translate[0] + db.translate[0], da.translate[1] + db.translate[1]];
    let sc = [da.scale[0] + db.scale[0] - 1.0, da.scale[1] + db.scale[1] - 1.0];
    Some(recompose_2d(tr, sc, (da.angle + db.angle).to_radians(), da.skew + db.skew))
}

fn matrix_is_singular(m: &[f32; 6]) -> bool {
    let det = f64::from(m[0]) * f64::from(m[3]) - f64::from(m[1]) * f64::from(m[2]);
    det.abs() < 1e-9 || !det.is_finite()
}

/// Shadow lists accumulated pairwise, the shorter padded with transparent
/// zero shadows (CSS Backgrounds 3 §7.3 / CSS Values 4 §accumulation).
fn accumulate_shadows(a: &[rabbithole_style::Shadow], b: &[rabbithole_style::Shadow]) -> Option<Vec<rabbithole_style::Shadow>> {
    let n = a.len().max(b.len());
    let zero = |s: &rabbithole_style::Shadow| rabbithole_style::Shadow { color: Color { a: 0, ..s.color }, x: 0.0, y: 0.0, blur: 0.0, spread: 0.0, ..*s };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let (x, y) = match (a.get(i), b.get(i)) {
            (Some(x), Some(y)) => (*x, *y),
            (Some(x), None) => (*x, zero(x)),
            (None, Some(y)) => (zero(y), *y),
            (None, None) => return None,
        };
        if x.inset != y.inset {
            return None;
        }
        let sum = match resolve_sum(add_values(&Val::C(x.color), &Val::C(y.color))) {
            Val::C(c) => c,
            _ => return None,
        };
        out.push(rabbithole_style::Shadow { color: sum, x: x.x + y.x, y: x.y + y.y, blur: x.blur + y.blur, spread: x.spread + y.spread, ..x });
    }
    Some(out)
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
        (Matrix(m), Matrix(n)) => Matrix(accumulate_matrix_2d(*m, *n)?),
        (Rotate(r), Rotate(q)) => Rotate(r + q),
        (Rotate3d(x, y, z, r), Rotate3d(u, v, w, q)) if (x, y, z) == (u, v, w) => Rotate3d(*x, *y, *z, r + q),
        (Skew(x, y), Skew(u, v)) => Skew(x + u, y + v),
        (SkewX(x), SkewX(u)) => SkewX(x + u),
        (SkewY(y), SkewY(v)) => SkewY(y + v),
        // (Perspective accumulates its inverse distances; `none` is 0.)
        (Perspective(x), Perspective(y)) => {
            let inv = |d: &Option<f32>| d.map_or(0.0, |d| 1.0 / d.max(1.0));
            let v = inv(x) + inv(y);
            Perspective((v > 0.0).then(|| 1.0 / v))
        }
        _ => return None,
    })
}

/// `under` composited with `v` for property `p` (`add`, or `accumulate`).
/// The individual transform properties combine into one function
/// (CSS Transforms 2 §6: translations add, scales multiply, rotations
/// compose).
fn compose_values(p: Prop, under: &Val, v: &Val, accumulate: bool) -> Val {
    if let (Prop::Translate | Prop::Rotate | Prop::Scale, Val::T(a), Val::T(b)) = (p.clone(), under, v) {
        if let Some(op) = compose_individual(p, a.first(), b.first(), accumulate) {
            return Val::T(op.into_iter().collect());
        }
        return v.clone();
    }
    if accumulate { accumulate_values(under, v) } else { add_values(under, v) }
}

/// One individual transform function added to another (`None` = `none`).
fn compose_individual(p: Prop, a: Option<&TransformOp>, b: Option<&TransformOp>, accumulate: bool) -> Option<Option<TransformOp>> {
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
            // (Accumulation adds the factors' distances from one.)
            let f = |p: f32, q: f32| if accumulate { p + q - 1.0 } else { p * q };
            if d1 || d2 { TransformOp::Scale3d(f(x1, x2), f(y1, y2), f(z1, z2)) } else { TransformOp::Scale(f(x1, x2), f(y1, y2)) }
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
        // A ratio is interpolable but not additive (CSS Values 4
        // §5.7). The underlying value wins for addition.
        (Val::Ratio(..), Val::Ratio(..)) => under.clone(),
        (Val::Custom(x), Val::Custom(y)) => custom::add(x, y, false).unwrap_or_else(|| v.clone()),
        // A position keyword does not add to a coordinate pair. If one
        // component cannot be combined, replace the whole value.
        (Val::MotionPosition(MotionPosition::Coordinates(x, y)), Val::MotionPosition(MotionPosition::Coordinates(u, w))) =>
            add_pair(&(*x, *y), &(*u, *w)).map(|(x, y)| Val::MotionPosition(MotionPosition::Coordinates(x, y))).unwrap_or_else(|| v.clone()),
        (Val::Ray(a, bx), Val::Ray(b, by)) if bx == by =>
            combine_ray(a, b, None).map(|r| Val::Ray(r, *bx)).unwrap_or_else(|| v.clone()),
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
        (Val::VerticalAlign(a, p), Val::VerticalAlign(b, q)) if vertical_align_px(a).is_some() && vertical_align_px(b).is_some() => {
            Val::VerticalAlign(rabbithole_style::VerticalAlign::Length(vertical_align_px(a).unwrap_or(0.0) + vertical_align_px(b).unwrap_or(0.0)), p + q)
        }
        (Val::BaselineShift(a), Val::BaselineShift(b)) => match baseline_shift_lerp(*a, *b, f32::NAN) {
            Some(r) => Val::BaselineShift(r),
            None => v.clone(),
        },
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
                // Keep a pure percentage as such, including zero.
                // Extrapolation can otherwise evade the non-negative clamp.
                (BorderImageWidth::Length(Length::Percent(x)), BorderImageWidth::Length(Length::Percent(y))) =>
                    Some(BorderImageWidth::Length(Length::Percent(x + y))),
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
        (Val::Ins(a, _), Val::Ins(b, _)) => match (add_lp(a.0, b.0), add_lp(a.1, b.1)) {
            (Some(x), Some(y)) => Val::Ins((x, y), false),
            _ => v.clone(),
        },
        (Val::Uo(rabbithole_style::UnderlineOffset::Px(a), f), Val::Uo(rabbithole_style::UnderlineOffset::Px(b), _)) => Val::Uo(rabbithole_style::UnderlineOffset::Px(a + b), *f),
        (Val::Uo(rabbithole_style::UnderlineOffset::Percent(a), f), Val::Uo(rabbithole_style::UnderlineOffset::Percent(b), _)) => Val::Uo(rabbithole_style::UnderlineOffset::Percent(a + b), *f),
        (Val::Thick(Some(a), false, pa), Val::Thick(Some(b), false, pb)) => Val::Thick(Some(a + b), false, pa.zip(*pb).map(|(p, q)| p + q)),
        (Val::Basis(a, false), Val::Basis(b, false)) => add_lp(*a, *b).map(|l| Val::Basis(l, false)).unwrap_or_else(|| v.clone()),
        (Val::OptColor(Some(a)), Val::OptColor(Some(b))) => match resolve_sum(add_values(&Val::C(*a), &Val::C(*b))) {
            Val::C(c) => Val::OptColor(Some(c)),
            _ => v.clone(),
        },
        (Val::Positions(a), Val::Positions(b)) => zip_lists(a, b, add_pair).map(Val::Positions).unwrap_or_else(|| v.clone()),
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
fn ease_ext(e: &Easing, x: f32, before: bool) -> f32 {
    if let Easing::Steps(n, start, extra) = *e {
        // CSS Easing 1 §2.2.1: the step function on unclamped input, with
        // the before flag selecting the left limit at a jump.
        let jumps = (n as i64 + extra as i64).max(1) as f32;
        let scaled = x * n as f32;
        let mut step = scaled.floor();
        if start {
            step += 1.0;
        }
        if before && scaled.fract() == 0.0 {
            step -= 1.0;
        }
        if x >= 0.0 && step < 0.0 {
            step = 0.0;
        }
        if x <= 1.0 && step > jumps {
            step = jumps;
        }
        return step / jumps;
    }
    if (0.0..=1.0).contains(&x) {
        return ease(e, x);
    }
    let [x1, y1, x2, y2] = match e {
        Easing::Preset(p) => **p,
        Easing::Bezier(p) => **p,
        _ => return x,
    };
    // Use the nearest control point distinct from the endpoint. A
    // vertical tangent stays at the endpoint. When both points coincide
    // with it, the curve is a straight line to the other endpoint.
    let slope = |u: f64, v: f64, u2: f64, v2: f64| {
        if u > 0.0 { v / u }
        else if v != 0.0 { 0.0 }
        else if u2 > 0.0 { v2 / u2 }
        else if v2 != 0.0 { 0.0 }
        else { 1.0 }
    };
    let x = f64::from(x);
    if x < 0.0 {
        (x * slope(x1, y1, x2, y2)) as f32
    } else {
        (1.0 + (x - 1.0) * slope(1.0 - x2, 1.0 - y2, 1.0 - x1, 1.0 - y1)) as f32
    }
}

/// Values of a script keyframe effect at (eased) iteration `progress`
/// over the underlying style `under` (Web Animations §5.3).
/// An `opacity` keyframe value as written: a number or a percentage, not
/// clamped.
fn unclamped_opacity(text: &str) -> Option<f32> {
    let t = text.trim();
    let (digits, scale) = match t.strip_suffix('%') {
        Some(d) => (d, 0.01),
        None => (t, 1.0),
    };
    let x: f32 = digits.trim().parse().ok()?;
    x.is_finite().then_some(x * scale)
}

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
fn script_effect_values(frames: &[ScriptKeyframe], progress: f64, composite: Composite, under: &ComputedStyle, raw: &[(Prop, Val)], iterations: u64, before: bool) -> Vec<(Prop, Val)> {
    let p = progress as f32;
    let mut props: Vec<Prop> = Vec::new();
    for f in frames {
        for (pr, _) in &f.values {
            if !props.contains(pr) {
                props.push(pr.clone());
            }
        }
    }
    let mut out = Vec::with_capacity(props.len());
    for pr in props {
        let underlying = raw.iter().find(|(q, _)| *q == pr).map(|(_, v)| v.clone()).unwrap_or_else(|| get(under, pr.clone()));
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
                Composite::Add => compose_values(pr.clone(), &underlying, v, false),
                Composite::Accumulate => compose_values(pr.clone(), &underlying, v, true),
            };
            ks.push((f.offset, &f.easing, v));
        }
        if ks.is_empty() {
            continue;
        }
        // (A first keyframe before 0 or a last one after 1 comes from a
        // timeline range offset: nothing is added outside the keyframes.)
        if ks[0].0 > 0.0 {
            ks.insert(0, (0.0, &Easing::Linear, underlying.clone()));
        }
        if ks[ks.len() - 1].0 < 1.0 {
            ks.push((1.0, &Easing::Linear, underlying.clone()));
        }
        let n = ks.len();
        let (lo, hi) = (ks[0].0, ks[n - 1].0);
        let value = if p < 0.0 && ks.iter().filter(|k| k.0 == 0.0).count() > 1 {
            ks[0].2.clone()
        } else if p >= 1.0 && ks.iter().filter(|k| k.0 == 1.0).count() > 1 {
            ks[n - 1].2.clone()
        } else if n == 1 {
            ks[0].2.clone()
        } else {
            let i = if p < 0.0 && lo >= 0.0 {
                0
            } else if p >= 1.0 && hi <= 1.0 {
                n - 2
            } else {
                ks.iter().rposition(|k| k.0 <= p && k.0 < hi.max(1.0)).unwrap_or(0).min(n - 2)
            };
            let (o0, e0, v0) = &ks[i];
            let (o1, _, v1) = &ks[i + 1];
            let span = o1 - o0;
            let t = if span.abs() < 1e-9 { 0.0 } else { (p - o0) / span };
            interpolate(v0, v1, ease_ext(e0, t, before))
        };
        out.push((pr, value));
    }
    out
}

/// Can `a` and `b` be interpolated (not just swapped at 50%)?
/// Two `baseline-shift` lengths of one kind (both px or both percentages)
/// interpolated at `t`, or added when `t` is NaN.
fn baseline_shift_lerp(a: rabbithole_style::props::keyword_props::BaselineShift, b: rabbithole_style::props::keyword_props::BaselineShift, t: f32) -> Option<rabbithole_style::props::keyword_props::BaselineShift> {
    use rabbithole_style::props::keyword_props::BaselineShift as B;
    let mix = |x: f32, y: f32| if t.is_nan() { x + y } else { lerp(x, y, t) };
    match (a, b) {
        (B::Length(x), B::Length(y)) => Some(B::Length(mix(x, y))),
        (B::Percent(x), B::Percent(y)) => Some(B::Percent(mix(x, y))),
        _ => None,
    }
}

/// The offset of a `vertical-align` that interpolates as a length
/// (`baseline` is `0px`).
fn vertical_align_px(v: &rabbithole_style::VerticalAlign) -> Option<f32> {
    match v {
        rabbithole_style::VerticalAlign::Baseline => Some(0.0),
        rabbithole_style::VerticalAlign::Length(x) => Some(*x),
        _ => None,
    }
}

/// Whether `p` is a color property whose computed value is `currentcolor`
/// (which computes to itself, so it does not change with `color`).
fn is_current_color(s: &ComputedStyle, p: Prop) -> bool {
    use rabbithole_style::GapEntry;
    let all_current = |list: &[GapEntry<Option<Color>>]| list.iter().all(|e| matches!(e, GapEntry::One(None)));
    match p {
        Prop::BorderTopColor | Prop::BorderRightColor | Prop::BorderBottomColor | Prop::BorderLeftColor => {
            let e = &s.border_color_is_current;
            [e.top, e.right, e.bottom, e.left][border_side(p)]
        }
        Prop::OutlineColor => s.outline_color.is_none(),
        Prop::ColumnRuleColor => all_current(&rabbithole_style::props::gaps::column_lists(s).2),
        Prop::RowRuleColor => rabbithole_style::props::gaps::row_color(s).is_none_or(all_current),
        _ => false,
    }
}

fn interpolable(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Custom(x), Val::Custom(y)) => custom::interpolate(x, y, 0.5).is_some(),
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
        (Val::Ray(x, bx), Val::Ray(y, by)) => bx == by && combine_ray(x, y, Some(0.5)).is_some(),
        (Val::Count(Some(_)), Val::Count(Some(_))) | (Val::OptPx(Some(_)), Val::OptPx(Some(_))) | (Val::Int(Some(_)), Val::Int(Some(_))) => true,
        (Val::LineHeight(Some(_), None), Val::LineHeight(Some(_), None)) | (Val::LineHeight(_, Some(_)), Val::LineHeight(_, Some(_))) => true,
        (Val::VerticalAlign(x, _), Val::VerticalAlign(y, _)) => vertical_align_px(x).is_some() && vertical_align_px(y).is_some(),
        (Val::BaselineShift(x), Val::BaselineShift(y)) => baseline_shift_lerp(*x, *y, 0.5).is_some(),
        (Val::Corner(_), Val::Corner(_)) => true,
        (Val::Radius(x), Val::Radius(y)) | (Val::Pair(x), Val::Pair(y)) => lerp_pair(x, y, 0.5).is_some(),
        (Val::Tab(_, f), Val::Tab(_, g)) => f == g,
        (Val::Ins(x, _), Val::Ins(y, _)) => lerp_pair(x, y, 0.5).is_some(),
        (Val::Uo(rabbithole_style::UnderlineOffset::Auto, _), _) | (_, Val::Uo(rabbithole_style::UnderlineOffset::Auto, _)) => false,
        (Val::Uo(..), Val::Uo(..)) => true,
        (Val::Thick(Some(_), false, _), Val::Thick(Some(_), false, _)) => true,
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
        (Val::Bsh(Some(x)), Val::Bsh(Some(y))) => lerp_border_shape(x, y, 0.5).is_some(),
        (Val::Ratio(Some(x), f), Val::Ratio(Some(y), g)) => f == g && ratio_log(*x).is_some() && ratio_log(*y).is_some(),
        (Val::Slice(x, f), Val::Slice(y, g)) => f == g && lerp_slices(x, y, 0.5).is_some(),
        (Val::Biw(x), Val::Biw(y)) => lerp_widths(x, y, 0.5).is_some(),
        (Val::Svg(SvgVal::Path(x)), Val::Svg(SvgVal::Path(y))) => compatible_svg_paths(x, y),
        (Val::Svg(x), Val::Svg(y)) => lerp_svg(x, y, 0.5).is_some(),
        (Val::Positions(x), Val::Positions(y)) => lerp_positions(x, y, 0.5).is_some(),
        (Val::Sizes(x), Val::Sizes(y)) => zip_lists(x, y, |p, q| lerp_bg_size(p, q, 0.5)).is_some(),
        (Val::FontStyle(k, _), Val::FontStyle(l, _)) => *k != 1 && *l != 1,
        (Val::Discrete(x), Val::Discrete(y)) if x.name == "text-size-adjust" => x.name == y.name && percentage(&x.css).is_some() && percentage(&y.css).is_some(),
        (Val::Discrete(x), Val::Discrete(y)) => matches!(x.name, "font-palette" | "dynamic-range-limit" | "background-image") && x.name == y.name,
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
                props.push(pr.clone());
            }
        }
    }
    let mut out = Vec::new();
    for pr in props {
        // Keyframes declaring pr, with implicit 0% / 100% from the base.
        let ops = base.animation_composition.as_deref().unwrap_or_default();
        let default = if ops.is_empty() { Composite::Replace } else { ops[a.index % ops.len()] };
        let underlying = get(base, pr.clone());
        let mut ks: Vec<(f32, Val, &Easing)> = a.frames.iter().filter_map(|f| {
            let (_, value) = f.values.iter().find(|(q, _)| *q == pr)?;
            let composed = match f.composite.unwrap_or(default) {
                Composite::Replace => value.clone(),
                Composite::Add => compose_values(pr.clone(), &underlying, value, false),
                Composite::Accumulate => compose_values(pr.clone(), &underlying, value, true),
            };
            Some((f.offset, composed, f.easing.as_ref().unwrap_or(&a.easing)))
        }).collect();
        if ks.first().map(|k| k.0 > 0.0).unwrap_or(true) {
            ks.insert(0, (0.0, underlying.clone(), &a.easing));
        }
        if ks.last().map(|k| k.0 < 1.0).unwrap_or(true) {
            ks.push((1.0, underlying, &a.easing));
        }
        let mut j = 0;
        while j + 1 < ks.len() - 1 && p > ks[j + 1].0 {
            j += 1;
        }
        let (o0, v0, easing) = &ks[j];
        let (o1, v1, _) = &ks[(j + 1).min(ks.len() - 1)];
        let span = (o1 - o0).max(1e-6);
        let local_t = ((p - o0) / span).clamp(0.0, 1.0);
        out.push((pr, interpolate(v0, v1, ease(easing, local_t))));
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
    fn cubic_bezier_preserves_progress_at_cancellation() {
        let tokens = rabbithole_css::Tokenizer::tokenize("cubic-bezier(0, -0.16666666666666666, 1, -0.16666666666666666)");
        let text = rabbithole_style::props::misc::timing_name(&tokens).unwrap();
        // At t = 1/2, y = 1/8 + (3/4) * (-1/6) = 0.
        let progress = ease(&parse_easing(&text), 0.5);
        assert_eq!(progress, 0.0);
        assert_eq!(lerp(10.0, 210.0, progress), 10.0);
        let calc = rabbithole_css::Tokenizer::tokenize("cubic-bezier(0, calc(0.7 / 2), 1, 0)");
        assert_eq!(rabbithole_style::props::misc::timing_name(&calc).unwrap(), "cubic-bezier(0, 0.35, 1, 0)");
    }

    #[test]
    fn easing_curves() {
        assert!((ease(&parse_easing("linear"), 0.3) - 0.3).abs() < 1e-6);
        let e = parse_easing("ease-in-out");
        assert!((ease(&e, 0.5) - 0.5).abs() < 1e-3);
        assert!(ease(&e, 0.1) < 0.1);
        assert_eq!(parse_easing("cubic-bezier(0.4, 0, 0.2, 1)"), Easing::Bezier(Rc::new([0.4, 0.0, 0.2, 1.0])));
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
    fn overflow_clip_margin_animates_discretely_clamp() {
        // CSS Overflow 4 §3.3: `overflow-clip-margin` has a discrete
        // animation type; the value switches at the midpoint.
        let mut declared = Vec::new();
        props_declared("overflow-clip-margin", &mut declared);
        assert_eq!(declared, vec![Prop::Discrete("overflow-clip-margin")]);
        let mut to = ComputedStyle::initial();
        to.overflow_clip_margin.1 = 123.0;
        let (a, b) = (get(&ComputedStyle::initial(), Prop::Discrete("overflow-clip-margin")), get(&to, Prop::Discrete("overflow-clip-margin")));
        assert!(!interpolable(&a, &b));
        let mut s = ComputedStyle::initial();
        set(&mut s, Prop::Discrete("overflow-clip-margin"), &interpolate(&a, &b, 0.6));
        assert_eq!(s.overflow_clip_margin.1, 123.0);
        set(&mut s, Prop::Discrete("overflow-clip-margin"), &interpolate(&a, &b, 0.4));
        assert_eq!(s.overflow_clip_margin.1, 0.0);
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
        assert!(declared.contains(&Prop::Discrete("font-family")));
        assert!(declared.iter().all(|p| p.covered_by("font")));
        assert!(declared.contains(&Prop::FontWeight) && declared.contains(&Prop::Discrete("font-variant-caps")));
    }

    #[test]
    fn text_decoration_lengths_interpolate() {
        use rabbithole_style::UnderlineOffset as U;
        let mut s = ComputedStyle::initial();
        set(&mut s, Prop::TextUnderlineOffset, &interpolate(&Val::Uo(U::Px(15.0), 16.0), &Val::Uo(U::Px(0.0), 16.0), 0.3));
        assert_eq!(s.text_underline_offset, U::Px(10.5));
        set(&mut s, Prop::TextUnderlineOffset, &interpolate(&Val::Uo(U::Auto, 16.0), &Val::Uo(U::Px(4.0), 16.0), 0.6));
        assert_eq!(s.text_underline_offset, U::Px(4.0));
        set(&mut s, Prop::TextDecorationThickness, &interpolate(&Val::Thick(Some(2.0), false, None), &Val::Thick(Some(12.0), false, None), 0.5));
        assert_eq!(s.text_decoration_thickness, Some(7.0));
        set(&mut s, Prop::TextDecorationThickness, &interpolate(&Val::Thick(None, false, None), &Val::Thick(Some(12.0), false, None), 0.5));
        assert_eq!(s.text_decoration_thickness, Some(12.0));
        set(&mut s, Prop::TextDecorationThickness, &interpolate(&Val::Thick(Some(16.0), false, Some(100.0)), &Val::Thick(Some(0.0), false, Some(0.0)), 0.3));
        assert_eq!(s.text_decoration_thickness_pct, Some(70.0));
        set(&mut s, Prop::TextDecorationThickness, &interpolate(&Val::Thick(Some(16.0), false, Some(100.0)), &Val::Thick(Some(32.0), false, None), 0.5));
        assert_eq!(s.text_decoration_thickness_pct, None);
        set(&mut s, Prop::TextDecorationThickness, &interpolate(&Val::Thick(Some(16.0), false, Some(100.0)), &Val::Thick(Some(0.0), false, None), 0.5));
        assert_eq!(s.text_decoration_thickness_pct, Some(50.0));
        set(&mut s, Prop::TextDecorationThickness, &interpolate(&Val::Thick(Some(16.0), false, None), &Val::Thick(Some(32.0), false, Some(200.0)), 1.0));
        assert_eq!(s.text_decoration_thickness_pct, Some(200.0));
        set(&mut s, Prop::TextUnderlineOffset, &interpolate(&Val::Uo(U::Px(16.0), 16.0), &Val::Uo(U::Percent(0.0), 16.0), 0.3));
        assert_eq!(s.text_underline_offset, U::Px(11.2));
        let mut declared = Vec::new();
        props_declared("text-underline-offset", &mut declared);
        assert_eq!(declared, vec![Prop::TextUnderlineOffset]);
    }

    #[test]
    fn text_decoration_inset_interpolates_auto_as_its_length() {
        let two = (Length::Px(2.0), Length::Px(2.0));
        let to = (Length::Px(10.0), Length::Px(-20.0));
        let mut s = ComputedStyle::initial();
        set(&mut s, Prop::TextDecorationInset, &interpolate(&Val::Ins(two, true), &Val::Ins(to, false), 0.0));
        assert!(!s.text_decoration_inset_auto);
        assert_eq!(s.text_decoration_inset, two);
        set(&mut s, Prop::TextDecorationInset, &interpolate(&Val::Ins((Length::ZERO, Length::ZERO), false), &Val::Ins(to, false), 0.5));
        assert_eq!(s.text_decoration_inset, (Length::Px(5.0), Length::Px(-10.0)));
        set(&mut s, Prop::TextDecorationInset, &interpolate(&Val::Ins(two, true), &Val::Ins(two, true), 0.5));
        assert!(s.text_decoration_inset_auto);
        assert!(interpolable(&Val::Ins(two, true), &Val::Ins(to, false)));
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
    fn integer_interpolation_near_the_limits() {
        let int = |v| Val::Int(Some(v));
        for (x, y, t, expected) in [
            (i32::MIN, i32::MAX, 0.0, i32::MIN),
            (i32::MIN, i32::MAX, 0.5, 0),
            (i32::MAX, i32::MIN, 0.5, 0),
            (i32::MIN, i32::MAX, 1.0, i32::MAX),
            (i32::MAX - 3, i32::MAX - 2, 0.49, i32::MAX - 3),
            (i32::MAX - 3, i32::MAX - 2, 0.5, i32::MAX - 2),
            (i32::MIN + 2, i32::MIN + 1, 0.5, i32::MIN + 2),
            (i32::MIN + 2, i32::MIN + 1, 0.51, i32::MIN + 1),
            (i32::MAX - 1, i32::MAX, 2.0, i32::MAX),
        ] {
            assert_eq!(interpolate(&int(x), &int(y), t), int(expected));
        }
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
    fn cubic_bezier_extrapolates_along_the_endpoint_tangents() {
        let ends = |s: &str| {
            let e = parse_easing(s);
            [-0.25, 1.25].map(|x| ease_ext(&e, x, false))
        };
        assert_eq!(ends("cubic-bezier(.5, 1, .5, 0)"), [-0.5, 1.5]);
        assert_eq!(ends("cubic-bezier(.5, -1, .5, 2)"), [0.5, 0.5]);
        // Vertical tangents stop at the endpoint. A coincident control
        // point leaves the tangent to the next distinct point instead.
        assert_eq!(ends("cubic-bezier(0, -1, 1, 2)"), [0.0, 1.0]);
        assert_eq!(ends("cubic-bezier(0, 0, .5, 1)"), [-0.5, 1.0]);
        assert_eq!(ends("cubic-bezier(.5, 0, 1, 1)"), [0.0, 1.5]);
        assert_eq!(ends("ease-in-out"), [0.0, 1.0]);
        assert_eq!(ends("cubic-bezier(0, 0, 0, 0)"), [-0.25, 1.25]);
        assert_eq!(ends("cubic-bezier(1, 1, 1, 1)"), [-0.25, 1.25]);
        assert_eq!(ends("linear"), [-0.25, 1.25]);
    }

    #[test]
    fn step_easing_uses_the_before_flag_and_unclamped_input() {
        let start = Easing::Steps(1, true, 0);
        // The left limit at a jump with the before flag, the right one without.
        assert_eq!(ease_ext(&start, 0.0, false), 1.0);
        assert_eq!(ease_ext(&start, 0.0, true), 0.0);
        // Below zero the output is not clamped to the first step's value.
        assert_eq!(ease_ext(&start, -2.0, false), -1.0);
        let end = Easing::Steps(1, false, 0);
        assert_eq!(ease_ext(&end, 1.0, true), 0.0);
        assert_eq!(ease_ext(&end, 1.0, false), 1.0);
    }

    #[test]
    fn matrices_accumulate_by_decomposition() {
        // rotate(90deg) onto translateX(100px): translations add, angles add.
        let rot = [TransformOp::Rotate(std::f32::consts::FRAC_PI_2)];
        let tr = [TransformOp::Translate(Length::Px(100.0), Length::Px(0.0))];
        let Val::T(out) = accumulate_values(&Val::T(rot.to_vec()), &Val::T(tr.to_vec())) else { panic!() };
        let m = matrix_of(&out).unwrap();
        for (got, want) in m.iter().zip([0.0, 1.0, -1.0, 0.0, 100.0, 0.0]) {
            assert!((got - want).abs() < 1e-4, "{m:?}");
        }
        // A singular matrix cannot be decomposed: the effect value wins.
        let singular = [TransformOp::Matrix([1.0, 1.0, 0.0, 0.0, 0.0, 100.0])];
        let invertible = [TransformOp::Matrix([-1.0, 0.0, 0.0, -1.0, 200.0, 0.0])];
        let Val::T(out) = accumulate_values(&Val::T(invertible.to_vec()), &Val::T(singular.to_vec())) else { panic!() };
        assert_eq!(matrix_of(&out).unwrap(), [1.0, 1.0, 0.0, 0.0, 0.0, 100.0]);
        assert!(lerp_transforms(&invertible, &singular, 0.5).is_none());
    }

    #[test]
    fn matrices_decompose_with_a_skew_factor() {
        // (CSS Transforms 2 §decomposing: the shear of matrix(7, 0, 1, 1) is
        // a skew of 1 over scales 7 and 1.)
        let m = lerp_matrix([1.0, 0.0, 0.0, 7.0, 0.0, 0.0], [7.0, 0.0, 1.0, 1.0, 0.0, 0.0], 0.5);
        for (got, want) in m.iter().zip([4.0, 0.0, 2.0, 4.0, 0.0, 0.0]) {
            assert!((got - want).abs() < 1e-4, "{m:?}");
        }
        // skewX(45deg) accumulated with skewY(45deg).
        let m = accumulate_matrix_2d([1.0, 0.0, 1.0, 1.0, 0.0, 0.0], [1.0, 1.0, 0.0, 1.0, 0.0, 0.0]).unwrap();
        for (got, want) in m.iter().zip([1.0, 1.0, 0.5, 1.5, 0.0, 0.0]) {
            assert!((got - want).abs() < 1e-4, "{m:?}");
        }
    }

    #[test]
    fn transform_lists_keep_their_matching_prefix() {
        let px = |v| Length::Px(v);
        let turn = std::f32::consts::TAU;
        let a = [TransformOp::Rotate(0.0), TransformOp::Scale(1.0, 1.0)];
        let b = [TransformOp::Rotate(2.0 * turn), TransformOp::Translate(px(0.0), px(0.0)), TransformOp::Scale(2.0, 1.0)];
        let out = lerp_transforms(&a, &b, 0.25).unwrap();
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(matches!(out[0], TransformOp::Rotate(r) if (r - turn / 2.0).abs() < 1e-5), "{out:?}");
        assert!(matches!(out[1], TransformOp::Matrix(m) if (m[0] - 1.25).abs() < 1e-5), "{out:?}");
        // Perspective accumulates inverse distances.
        let p = |d| TransformOp::Perspective(Some(d));
        let Some(TransformOp::Perspective(Some(d))) = accumulate_transform(&p(10.0), &p(10.0)) else { panic!() };
        assert!((d - 5.0).abs() < 1e-5);
        // rotateY(360deg) → rotateX(720deg) is the identity, and 2D.
        let t = lerp_rotation(&TransformOp::Rotate3d(0.0, 1.0, 0.0, turn), &TransformOp::Rotate3d(1.0, 0.0, 0.0, 2.0 * turn), 0.5).unwrap();
        assert!(t.is_2d(), "{t:?}");
        // `none` → a percentage keeps the percentage at the start.
        assert_eq!(lerp_keeping_percent(&px(0.0), &Length::Percent(80.0), 0.0), Some(Length::Percent(0.0)));
    }

    #[test]
    fn shadows_accumulate_pairwise() {
        let sh = |x: f32, c: u8| rabbithole_style::Shadow { x, y: x, blur: x, spread: 0.0, color: Color { r: c, g: c, b: c, a: 255 }, inset: false, wide: false };
        let out = accumulate_shadows(&[sh(10.0, 100)], &[sh(5.0, 20)]).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].x, out[0].blur, out[0].color.r), (15.0, 15.0, 120));
    }

    #[test]
    fn script_keyframe_intervals_and_composite() {
        let base = ComputedStyle::initial();
        let kf = |offset: f32, v: f32, easing: Easing, composite: Option<Composite>| ScriptKeyframe { offset, easing, composite, values: vec![(Prop::Opacity, Val::F(v))] };
        let frames = vec![kf(0.0, 0.0, Easing::Linear, None), kf(0.5, 1.0, Easing::Steps(1, false, 0), None), kf(1.0, 0.0, Easing::Linear, None)];
        let at = |p: f64, c: Composite| script_effect_values(&frames, p, c, &base, &[], 0, false)[0].1.clone();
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
        assert_eq!(script_effect_values(&single, 0.5, Composite::Replace, &base, &[], 0, false)[0].1, Val::F(0.5));
    }
}
