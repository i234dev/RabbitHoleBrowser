//! Computed style values. Every element gets one `ComputedStyle` with
//! absolute units (px) except percentages/auto, which layout resolves.

pub use rabbithole_gfx::{Color, Family};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Length {
    Px(f32),
    Percent(f32),
    Auto,
    /// `calc()` mixing a length and a percentage: px + percent% of the
    /// base (`calc(100% - 20px)` = `Calc(-20, 100)`).
    Calc(f32, f32),
    /// A math expression mixing percentages with lengths that is not a
    /// plain sum (`min(100%, 500px)`, `calc(100% - max(10%, 20px))`): an
    /// index into the interned [`MathNode`] table.
    Math(u32),
    /// `min-content` / `max-content` / `fit-content` sizing keywords;
    /// `resolve()` returns None for them, like `Auto`.
    MinContent,
    MaxContent,
    FitContent,
}

impl Length {
    pub const ZERO: Length = Length::Px(0.0);

    pub fn is_auto(&self) -> bool {
        matches!(self, Length::Auto)
    }
    pub fn is_intrinsic(&self) -> bool {
        matches!(self, Length::MinContent | Length::MaxContent | Length::FitContent)
    }
    /// Resolve against `base` (the containing block dimension). `Auto` → None.
    #[inline]
    pub fn resolve(&self, base: f32) -> Option<f32> {
        match *self {
            Length::Px(v) => Some(v),
            Length::Percent(p) => Some(base * p / 100.0),
            Length::Calc(px, p) => Some(px + base * p / 100.0),
            Length::Math(id) if self.is_anchor_query() => math_node(id)?.eval_anchors(base,&|q| q.fallback?.resolve(base)),
            Length::Math(id) => Some(math_eval(id, base)),
            Length::Auto | Length::MinContent | Length::MaxContent | Length::FitContent => None,
        }
    }
    /// Resolve against an optional base: percentages (and calc() with
    /// percentages) need a definite base.
    #[inline]
    pub fn resolve_definite(&self, base: Option<f32>) -> Option<f32> {
        match *self {
            Length::Px(v) => Some(v),
            Length::Percent(_) | Length::Calc(..) | Length::Math(_) => base.and_then(|b| self.resolve(b)),
            _ => None,
        }
    }
    /// Does the value depend on its percentage base (percentage, or calc()
    /// / math function containing one)?
    pub fn has_percent(&self) -> bool {
        matches!(self, Length::Percent(_) | Length::Calc(..) | Length::Math(_))
    }
    #[inline]
    pub fn resolve_or(&self, base: f32, default: f32) -> f32 {
        self.resolve(base).unwrap_or(default)
    }
    #[inline]
    pub fn resolve_or_zero(&self, base: f32) -> f32 {
        self.resolve(base).unwrap_or(0.0)
    }
}

/// A computed math expression over (px, percent) terms, evaluated against
/// the percentage base at layout time.
#[derive(Debug, Clone, PartialEq)]
pub enum MathNode {
    /// px + percent% of the base.
    Leaf(f32, f32),
    Anchor(crate::props::anchor_length::Query),
    Sum(Vec<MathNode>),
    Scale(Box<MathNode>, f32),
    Min(Vec<MathNode>),
    Max(Vec<MathNode>),
    /// `clamp(min, value, max)`.
    Clamp(Box<[MathNode; 3]>),
    /// `fit-content(<length-percentage>)` as a width: layout clamps the
    /// argument between the min- and max-content sizes; elsewhere it
    /// evaluates to the argument.
    FitContent(Box<MathNode>),
    /// The `stretch` sizing keyword: layout fills the containing block
    /// with the margin box; elsewhere it evaluates to 100%.
    Stretch,
    /// `calc-size(basis, expression)` (CSS Values 5): the expression's
    /// `size` key is the size of the basis, and percentages are the
    /// `%` key times the base / 100.
    CalcSize(Box<(CalcSizeBasis, crate::color_calc::Calc)>),
    /// A calculation that is not a sum of terms (`sign()`, `abs()`,
    /// `mod()`, ... of percentages), its percentages the `%` key.
    Calc(Box<crate::color_calc::Calc>),
}

/// The basis of a `calc-size()`.
#[derive(Debug, Clone, PartialEq)]
pub enum CalcSizeBasis {
    Any,
    /// A sizing keyword (`auto`, `min-content`, `max-content`,
    /// `fit-content`, `content`, `stretch`): the intrinsic size layout
    /// computes for the box.
    Keyword(&'static str),
    /// A `<length-percentage>` (as a calculation like the expression).
    Length(crate::color_calc::Calc),
    /// A nested `calc-size()`.
    Nested(Box<MathNode>),
}

/// Evaluate a computed calculation (`size` and `%` keys).
fn eval_size_calc(c: &crate::color_calc::Calc, base: f32, size: f32) -> f32 {
    let key = |k: &str| match k {
        "size" => Some(f64::from(size)),
        "%" => Some(f64::from(base)),
        _ => None,
    };
    c.eval(&key, &|_, _| None).map_or(0.0, |v| if v.is_nan() { 0.0 } else { v as f32 })
}

/// The value of a `calc-size()` against `base` (None: indefinite) when
/// the intrinsic size of the box is `intrinsic`. None when the size
/// depends on an unknown intrinsic size.
pub fn calc_size_value(node: &(CalcSizeBasis, crate::color_calc::Calc), base: Option<f32>, intrinsic: Option<f32>) -> Option<f32> {
    let (basis, expr) = node;
    let size = match basis {
        CalcSizeBasis::Any => 0.0,
        CalcSizeBasis::Keyword("stretch") => base.or(intrinsic)?,
        CalcSizeBasis::Keyword(_) => intrinsic?,
        CalcSizeBasis::Length(c) if c.has_keywords() && base.is_none() => intrinsic?,
        CalcSizeBasis::Length(c) => eval_size_calc(c, base.unwrap_or(0.0), 0.0),
        CalcSizeBasis::Nested(n) => match &**n {
            MathNode::CalcSize(inner) => calc_size_value(inner, base, intrinsic)?,
            other => other.eval(base.unwrap_or(0.0)),
        },
    };
    // (Percentages of an indefinite base are zero.)
    Some(eval_size_calc(expr, base.unwrap_or(0.0), size))
}

/// Whether a `calc-size()` needs the intrinsic size of the box.
fn calc_size_intrinsic(node: &(CalcSizeBasis, crate::color_calc::Calc), base: Option<f32>) -> bool {
    match &node.0 {
        CalcSizeBasis::Any => false,
        CalcSizeBasis::Keyword("stretch") => base.is_none(),
        CalcSizeBasis::Keyword(_) => true,
        CalcSizeBasis::Length(c) => c.has_keywords() && base.is_none(),
        CalcSizeBasis::Nested(n) => matches!(&**n, MathNode::CalcSize(inner) if calc_size_intrinsic(inner, base)),
    }
}

impl MathNode {
    pub fn eval(&self, base: f32) -> f32 {
        match self {
            MathNode::Anchor(q) => q.fallback.and_then(|l| l.resolve(base)).unwrap_or(0.),
            MathNode::Leaf(px, p) => px + base * p / 100.0,
            MathNode::Sum(v) => v.iter().map(|n| n.eval(base)).sum(),
            MathNode::Scale(n, f) => n.eval(base) * f,
            MathNode::Min(v) => v.iter().map(|n| n.eval(base)).fold(f32::INFINITY, f32::min),
            MathNode::Max(v) => v.iter().map(|n| n.eval(base)).fold(f32::NEG_INFINITY, f32::max),
            MathNode::Clamp(a) => {
                let (lo, v, hi) = (a[0].eval(base), a[1].eval(base), a[2].eval(base));
                v.min(hi).max(lo)
            }
            MathNode::FitContent(a) => a.eval(base),
            MathNode::Stretch => base,
            MathNode::CalcSize(c) => calc_size_value(c, Some(base), Some(0.0)).unwrap_or(0.0),
            MathNode::Calc(c) => eval_size_calc(c, base, 0.0),
        }
    }
    pub fn has_anchor(&self) -> bool {
        match self {
            Self::Anchor(_) => true,
            Self::Sum(v) | Self::Min(v) | Self::Max(v) => v.iter().any(Self::has_anchor),
            Self::Scale(n,_) | Self::FitContent(n) => n.has_anchor(),
            Self::Clamp(a) => a.iter().any(Self::has_anchor),
            _ => false,
        }
    }

    pub fn eval_anchors(&self, base: f32, resolve: &impl Fn(&crate::props::anchor_length::Query) -> Option<f32>) -> Option<f32> {
        let ev = |n: &MathNode| n.eval_anchors(base,resolve);
        match self {
            Self::Anchor(q) => resolve(q),
            Self::Leaf(px,p) => Some(px+base*p/100.),
            Self::Scale(n,f) => Some(ev(n)?*f),
            Self::Sum(v) => v.iter().map(ev).sum(),
            Self::Min(v) => v.iter().try_fold(f32::INFINITY, |a,n| Some(a.min(ev(n)?))),
            Self::Max(v) => v.iter().try_fold(f32::NEG_INFINITY, |a,n| Some(a.max(ev(n)?))),
            Self::Clamp(a) => Some(ev(&a[1])?.min(ev(&a[2])?).max(ev(&a[0])?)),
            Self::FitContent(n) => ev(n),
            Self::Stretch => Some(base),
            Self::CalcSize(_) | Self::Calc(_) => Some(self.eval(base)),
        }
    }

    /// Does any term depend on the base?
    pub fn has_percent(&self) -> bool {
        match self {
            MathNode::Anchor(q) => q.fallback.is_some_and(|l| l.has_percent()),
            MathNode::Leaf(_, p) => *p != 0.0,
            MathNode::Sum(v) | MathNode::Min(v) | MathNode::Max(v) => v.iter().any(|n| n.has_percent()),
            MathNode::Scale(n, _) => n.has_percent(),
            MathNode::Clamp(a) => a.iter().any(|n| n.has_percent()),
            MathNode::FitContent(a) => a.has_percent(),
            MathNode::Stretch => true,
            MathNode::CalcSize(_) | MathNode::Calc(_) => true,
        }
    }
    /// CSS serialisation (`min(100%, 500px)`, `calc(100% - 20px)`).
    pub fn to_css(&self) -> String {
        fn num(v: f32) -> String {
            format!("{}", (v * 1000.0).round() / 1000.0)
        }
        fn inner(n: &MathNode) -> String {
            match n {
                MathNode::Leaf(px, p) if *p == 0.0 => format!("{}px", num(*px)),
                MathNode::Leaf(px, p) if *px == 0.0 => format!("{}%", num(*p)),
                MathNode::Leaf(px, p) if *px < 0.0 => format!("{}% - {}px", num(*p), num(-px)),
                MathNode::Leaf(px, p) => format!("{}% + {}px", num(*p), num(*px)),
                MathNode::Sum(v) => {
                    // CSS Values serializes numeric leaves before other math
                    // functions, preserving the order of the latter.
                    let (mut lengths, functions): (Vec<_>, Vec<_>) =
                        v.iter().partition(|n| matches!(n, MathNode::Leaf(..)));
                    lengths.extend(functions);
                    lengths.into_iter().map(inner).collect::<Vec<_>>().join(" + ")
                }
                MathNode::Scale(n, f) => {
                    let operand = inner(n);
                    let sum = matches!(**n, MathNode::Sum(_))
                        || matches!(**n, MathNode::Leaf(px, pct) if px != 0.0 && pct != 0.0);
                    if sum { format!("{} * ({operand})", num(*f)) }
                    else { format!("{} * {operand}", num(*f)) }
                }
                other => other.to_css(),
            }
        }
        let list = |v: &[MathNode]| v.iter().map(inner).collect::<Vec<_>>().join(", ");
        match self {
            MathNode::Anchor(q) => q.css(),
            MathNode::Min(v) => format!("min({})", list(v)),
            MathNode::Max(v) => format!("max({})", list(v)),
            MathNode::Clamp(a) => format!("clamp({})", list(&a[..])),
            MathNode::FitContent(a) => format!("fit-content({})", a.to_css()),
            MathNode::Stretch => "stretch".to_string(),
            MathNode::Calc(c) => c.to_css(),
            MathNode::CalcSize(c) => {
                let basis = match &c.0 {
                    CalcSizeBasis::Any => "any".to_string(),
                    CalcSizeBasis::Keyword(k) => k.to_string(),
                    CalcSizeBasis::Length(l) => l.to_css(),
                    CalcSizeBasis::Nested(n) => n.to_css(),
                };
                format!("calc-size({basis}, {})", c.1.to_css())
            }
            MathNode::Leaf(px, p) if *p == 0.0 => format!("{}px", num(*px)),
            MathNode::Leaf(px, p) if *px == 0.0 => format!("{}%", num(*p)),
            other => format!("calc({})", inner(other)),
        }
    }
}

struct MathTable {
    nodes: Vec<std::sync::Arc<MathNode>>,
    ids: std::collections::HashMap<String, u32>,
}

static MATH_TABLE: std::sync::LazyLock<std::sync::RwLock<MathTable>> = std::sync::LazyLock::new(|| std::sync::RwLock::new(MathTable { nodes: Vec::new(), ids: std::collections::HashMap::new() }));

/// Intern a math expression, returning its [`Length::Math`] id (equal
/// expressions share one).
pub fn intern_math(n: MathNode) -> u32 {
    // Sizing keywords carry a tag bit so layout can tell them from plain
    // math lengths without a table lookup.
    let tag = if matches!(n, MathNode::FitContent(_) | MathNode::Stretch) { SIZING_TAG } else if matches!(n, MathNode::CalcSize(_)) { CALC_SIZE_TAG } else if n.has_anchor() { ANCHOR_TAG } else { 0 };
    intern_math_untagged(n) | tag
}

/// Tag bit of [`Length::Math`] ids of `fit-content()` / `stretch`.
const SIZING_TAG: u32 = 1 << 31;
const ANCHOR_TAG: u32 = 1 << 30;
/// Tag bit of [`Length::Math`] ids of `calc-size()`.
const CALC_SIZE_TAG: u32 = 1 << 29;

/// The `calc-size()` of a length, if it is one.
pub fn calc_size_of(l: Length) -> Option<std::sync::Arc<MathNode>> {
    match l {
        Length::Math(id) if id & CALC_SIZE_TAG != 0 => math_node(id),
        _ => None,
    }
}

/// Whether `l` is a `calc-size()` (cheap check).
#[inline]
pub fn is_calc_size(l: Length) -> bool {
    matches!(l, Length::Math(id) if id & CALC_SIZE_TAG != 0)
}

/// Resolve a `calc-size()` length against `base` (None: indefinite) and
/// the box's `intrinsic` size; None when it needs an intrinsic size that
/// is not given.
pub fn resolve_calc_size(l: Length, base: Option<f32>, intrinsic: Option<f32>) -> Option<f32> {
    let node = calc_size_of(l)?;
    match &*node {
        MathNode::CalcSize(c) => calc_size_value(c, base, intrinsic),
        _ => None,
    }
}

/// Whether a `calc-size()` length depends on the box's intrinsic size
/// (with `base` as its percentage base).
pub fn calc_size_needs_intrinsic(l: Length, base: Option<f32>) -> bool {
    calc_size_of(l).is_some_and(|n| matches!(&*n, MathNode::CalcSize(c) if calc_size_intrinsic(c, base)))
}

impl Length {
    pub fn is_anchor_query(self) -> bool {
        matches!(self, Self::Math(id) if id & ANCHOR_TAG != 0)
    }
}

fn intern_math_untagged(n: MathNode) -> u32 {
    let key = format!("{n:?}");
    if let Some(&id) = MATH_TABLE.read().unwrap_or_else(|e| e.into_inner()).ids.get(&key) {
        return id;
    }
    let mut t = MATH_TABLE.write().unwrap_or_else(|e| e.into_inner());
    if let Some(&id) = t.ids.get(&key) {
        return id;
    }
    let id = t.nodes.len() as u32;
    t.nodes.push(std::sync::Arc::new(n));
    t.ids.insert(key, id);
    id
}

/// The interned expression `id`.
pub fn math_node(id: u32) -> Option<std::sync::Arc<MathNode>> {
    MATH_TABLE.read().unwrap_or_else(|e| e.into_inner()).nodes.get((id & !(SIZING_TAG | ANCHOR_TAG | CALC_SIZE_TAG)) as usize).cloned()
}

/// The `stretch` sizing keyword as a length.
pub fn stretch_length() -> Length {
    static ID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    Length::Math(*ID.get_or_init(|| intern_math(MathNode::Stretch)))
}

/// Whether `l` is the `stretch` sizing keyword.
#[inline]
pub fn is_stretch(l: Length) -> bool {
    matches!(l, Length::Math(id) if id & SIZING_TAG != 0) && l == stretch_length()
}

/// Whether `l` is `fit-content(<length-percentage>)` (cheap check).
#[inline]
pub fn is_fit_content_fn(l: Length) -> bool {
    matches!(l, Length::Math(id) if id & SIZING_TAG != 0) && !is_stretch(l)
}

/// The argument of a `fit-content(<length-percentage>)` length.
pub fn fit_content_arg(l: Length) -> Option<std::sync::Arc<MathNode>> {
    let Length::Math(id) = l else { return None };
    if id & SIZING_TAG == 0 {
        return None;
    }
    match &*math_node(id)? {
        MathNode::FitContent(a) => Some(std::sync::Arc::new((**a).clone())),
        _ => None,
    }
}

/// Evaluate the interned expression `id` against `base`.
pub fn math_eval(id: u32, base: f32) -> f32 {
    math_node(id).map(|n| n.eval(base)).unwrap_or(0.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Display {
    None,
    Block,
    Inline,
    InlineBlock,
    ListItem,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    Table,
    InlineTable,
    TableRow,
    TableRowGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableCell,
    TableCaption,
    TableColumn,
    TableColumnGroup,
    FlowRoot,
    Contents,
}

impl Display {
    pub fn is_none(&self) -> bool {
        matches!(self, Display::None)
    }
    /// Inline-level outer display (participates in an inline formatting context).
    pub fn is_inline_level(&self) -> bool {
        matches!(
            self,
            Display::Inline | Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::InlineTable | Display::TableCell
        )
    }
    pub fn is_block_level(&self) -> bool {
        !self.is_inline_level() && !self.is_none() && !matches!(self, Display::Contents | Display::TableColumn | Display::TableColumnGroup)
    }
    /// Does this box establish its own block container for children laid
    /// out as blocks (true for anything except plain `inline`)?
    pub fn is_atomic_inline(&self) -> bool {
        matches!(self, Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::InlineTable | Display::TableCell)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadingFlow {
    Normal,
    SourceOrder,
    FlexFlow,
    GridOrder,
}

impl ReadingFlow {
    pub fn from_keyword(keyword: &str) -> Option<Self> {
        Some(match keyword {
            "normal" => Self::Normal,
            "source-order" => Self::SourceOrder,
            "flex-flow" => Self::FlexFlow,
            "grid-order" => Self::GridOrder,
            _ => return None,
        })
    }

    pub fn keyword(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::SourceOrder => "source-order",
            Self::FlexFlow => "flex-flow",
            Self::GridOrder => "grid-order",
        }
    }

    pub fn applies(self, display: Display) -> bool {
        match self {
            Self::Normal => false,
            Self::SourceOrder => matches!(display, Display::Block | Display::InlineBlock | Display::FlowRoot |
                Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid),
            Self::FlexFlow => matches!(display, Display::Flex | Display::InlineFlex),
            Self::GridOrder => matches!(display, Display::Grid | Display::InlineGrid),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Float {
    None,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clear {
    None,
    Left,
    Right,
    Both,
}

/// [`ComputedStyle::lang`] codes: the languages whose text layout rules
/// differ (line breaking, case mapping).
pub const LANG_JA: u8 = 1;
pub const LANG_ZH: u8 = 2;
pub const LANG_KO: u8 = 3;
/// Turkish and Azerbaijani (dotted / dotless i).
pub const LANG_TR: u8 = 4;
pub const LANG_LT: u8 = 5;
pub const LANG_EL: u8 = 6;
pub const LANG_NL: u8 = 7;
pub const LANG_EN: u8 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    /// `start` (the initial value): left in ltr, right in rtl.
    Start,
    End,
    Left,
    Right,
    Center,
    Justify,
}

/// `margin-trim` bits.
pub const MARGIN_TRIM_BLOCK_START: u8 = 1;
pub const MARGIN_TRIM_BLOCK_END: u8 = 2;
pub const MARGIN_TRIM_INLINE_START: u8 = 4;
pub const MARGIN_TRIM_INLINE_END: u8 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    Nowrap,
    Pre,
    PreWrap,
    PreLine,
    BreakSpaces,
}

impl WhiteSpace {
    pub fn collapses(&self) -> bool {
        matches!(self, WhiteSpace::Normal | WhiteSpace::Nowrap | WhiteSpace::PreLine)
    }
    pub fn wraps(&self) -> bool {
        matches!(self, WhiteSpace::Normal | WhiteSpace::PreWrap | WhiteSpace::PreLine | WhiteSpace::BreakSpaces)
    }
    pub fn preserves_newlines(&self) -> bool {
        matches!(self, WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::PreLine | WhiteSpace::BreakSpaces)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontStyle {
    Normal,
    Italic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListStyleType {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
    DecimalLeadingZero,
    LowerAlpha,
    UpperAlpha,
    LowerRoman,
    UpperRoman,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListStylePosition {
    Inside,
    Outside,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    Visible,
    Hidden,
    Scroll,
    Auto,
    Clip,
}

impl Overflow {
    pub fn clips(&self) -> bool {
        !matches!(self, Overflow::Visible)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VerticalAlign {
    Baseline,
    Middle,
    Top,
    Bottom,
    TextTop,
    TextBottom,
    Sub,
    Super,
    /// Offset in px above the baseline.
    Length(f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderStyle {
    None,
    /// `hidden`: no border, and it wins collapsed border conflicts.
    Hidden,
    Solid,
    Dashed,
    Dotted,
    Double,
    Groove,
    Ridge,
}

impl BorderStyle {
    pub fn is_visible(&self) -> bool {
        !matches!(self, BorderStyle::None | BorderStyle::Hidden)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextTransform {
    None,
    Uppercase,
    Lowercase,
    Capitalize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxSizing {
    ContentBox,
    BorderBox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Visible,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexDirection {
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextDecoration {
    pub underline: bool,
    pub overline: bool,
    pub line_through: bool,
}

impl TextDecoration {
    pub fn any(&self) -> bool {
        self.underline || self.overline || self.line_through
    }
}

/// `text-emphasis-style` (inherited).
#[derive(Debug, Clone, PartialEq, Default)]
pub enum EmphasisStyle {
    #[default]
    None,
    /// A shape: 0 = the writing mode's default (circle horizontally,
    /// sesame vertically), 1 dot, 2 circle, 3 double-circle, 4 triangle,
    /// 5 sesame.
    Shape { open: bool, shape: u8 },
    /// A `<string>` mark (its first grapheme cluster).
    Custom(String),
}

impl EmphasisStyle {
    /// The mark drawn, for a horizontal (`vertical` false) or vertical line.
    pub fn mark(&self, vertical: bool) -> Option<String> {
        match self {
            EmphasisStyle::None => None,
            EmphasisStyle::Custom(s) => {
                let mut it = s.chars();
                let first = it.next()?;
                let mut m = first.to_string();
                // Keep combining marks / variation selectors with the base.
                for c in it {
                    if matches!(c as u32, 0x300..=0x36F | 0xFE00..=0xFE0F | 0x200D | 0x3099 | 0x309A) {
                        m.push(c);
                    } else {
                        break;
                    }
                }
                Some(m)
            }
            EmphasisStyle::Shape { open, shape } => {
                let shape = if *shape == 0 { if vertical { 5 } else { 2 } } else { *shape };
                let c = match (shape, open) {
                    (1, false) => '\u{2022}',
                    (1, true) => '\u{25E6}',
                    (2, false) => '\u{25CF}',
                    (2, true) => '\u{25CB}',
                    (3, false) => '\u{25C9}',
                    (3, true) => '\u{25CE}',
                    (4, false) => '\u{25B2}',
                    (4, true) => '\u{25B3}',
                    (5, false) => '\u{FE45}',
                    _ => '\u{FE46}',
                };
                Some(c.to_string())
            }
        }
    }
}

/// `text-underline-offset` (inherited).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum UnderlineOffset {
    #[default]
    Auto,
    Px(f32),
    /// Percentage of 1em (resolved against the decorating box's font size).
    Percent(f32),
}

/// `text-underline-position` (inherited).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UnderlinePosition {
    pub from_font: bool,
    pub under: bool,
    pub left: bool,
    pub right: bool,
}

/// A text decoration in effect on an element's text (CSS Text Decoration
/// 3 §2): the element's own `text-decoration-line` and the decorations
/// propagated from its decorating ancestors, with their color, style,
/// thickness and underline placement taken from the decorating box.
#[derive(Debug, Clone, PartialEq)]
pub struct AppliedDecoration {
    pub lines: TextDecoration,
    pub color: Color,
    pub style: TextDecorationStyle,
    /// Thickness in px; `None` = `auto` / `from-font`.
    pub thickness: Option<f32>,
    pub from_font: bool,
    /// Underline offset in px; `None` = `auto`.
    pub underline_offset: Option<f32>,
    pub underline_position: UnderlinePosition,
    /// The decorating box's font (its ascent places overlines).
    pub font_size: f32,
    pub font_family: Family,
    pub font_family_list: Vec<String>,
    pub font_weight: u16,
    pub font_style: FontStyle,
    /// The decorating box's baseline shift (`vertical-align` of an inline
    /// decorating box), in px upwards.
    pub baseline_shift: f32,
    /// `text-decoration-inset` (start, end); percentages of the
    /// decorating box's inline size.
    pub inset: (Length, Length),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Edges<T> {
    pub top: T,
    pub right: T,
    pub bottom: T,
    pub left: T,
}

impl<T: Copy> Edges<T> {
    pub fn all(v: T) -> Edges<T> {
        Edges { top: v, right: v, bottom: v, left: v }
    }
    pub fn as_array(&self) -> [T; 4] {
        [self.top, self.right, self.bottom, self.left]
    }
}

impl Edges<f32> {
    pub fn horizontal(&self) -> f32 {
        self.left + self.right
    }
    pub fn vertical(&self) -> f32 {
        self.top + self.bottom
    }
}


// ------------------------------------------------------------ flexbox / grid

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexWrap {
    NoWrap,
    Wrap,
    WrapReverse,
}

/// `justify-content` / `align-content` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentDistribution {
    FlexStart,
    FlexEnd,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
    Stretch,
}

/// Keyword details of a box-alignment value that [`ItemAlign`] and
/// [`ContentDistribution`] fold together (CSS Align 3): `normal`, the
/// overflow position, `last baseline` and the flavour of start/end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AlignFlags(pub u16);

impl AlignFlags {
    /// `safe` overflow position.
    pub const SAFE: u16 = 1;
    /// `last baseline`.
    pub const LAST: u16 = 2;
    /// `self-start` / `self-end`: the item's own writing mode.
    pub const SELF: u16 = 4;
    /// `left` / `right`: physical sides.
    pub const LEFT: u16 = 8;
    pub const RIGHT: u16 = 16;
    /// `normal`.
    pub const NORMAL: u16 = 32;
    /// `flex-start` / `flex-end`.
    pub const FLEX: u16 = 64;
    pub const UNSAFE: u16 = 128;
    pub const LEGACY: u16 = 256;
    pub const BASELINE: u16 = 512;
    pub const ANCHOR_CENTER: u16 = 1024;
    pub fn has(self, flag: u16) -> bool {
        self.0 & flag != 0
    }
}

/// The positional keyword of a start/end-type alignment value, decoded
/// from [`AlignFlags`] (`start` and `end` are stored as `FlexStart` /
/// `FlexEnd` without the `FLEX` flag).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlignPos {
    /// `flex-start` / `flex-end`, or a value that is not start/end.
    #[default]
    Flex,
    Start,
    End,
    SelfStart,
    SelfEnd,
    Left,
    Right,
}

/// A decoded view of an alignment value's [`AlignFlags`]: its positional
/// keyword, `safe` and `last baseline` (not stored in the style).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AlignMods {
    pub pos: AlignPos,
    pub safe: bool,
    pub last: bool,
}

impl AlignMods {
    fn decode(start: bool, end: bool, f: AlignFlags) -> AlignMods {
        let pos = if !(start || end) || f.has(AlignFlags::FLEX) || f.has(AlignFlags::NORMAL) {
            AlignPos::Flex
        } else if f.has(AlignFlags::LEFT) {
            AlignPos::Left
        } else if f.has(AlignFlags::RIGHT) {
            AlignPos::Right
        } else if f.has(AlignFlags::SELF) {
            if start { AlignPos::SelfStart } else { AlignPos::SelfEnd }
        } else if start {
            AlignPos::Start
        } else {
            AlignPos::End
        };
        AlignMods { pos, safe: f.has(AlignFlags::SAFE), last: f.has(AlignFlags::LAST) }
    }
    /// Of an item alignment value (`align-self`, `justify-items`, ...).
    pub fn of_item(v: ItemAlign, f: AlignFlags) -> AlignMods {
        AlignMods::decode(v == ItemAlign::FlexStart, v == ItemAlign::FlexEnd, f)
    }
    /// Of a content distribution value (`justify-content`, ...).
    pub fn of_content(v: ContentDistribution, f: AlignFlags) -> AlignMods {
        AlignMods::decode(v == ContentDistribution::FlexStart, v == ContentDistribution::FlexEnd, f)
    }
}

/// `align-items` / `align-self` / `justify-items` / `justify-self` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemAlign {
    /// `auto` (align-self / justify-self only): use the container's value.
    Auto,
    /// `normal`: stretch for grid and flex items (start for replaced
    /// grid items and in the stacking axis of grid lanes).
    Normal,
    Stretch,
    FlexStart,
    FlexEnd,
    Center,
    Baseline,
}

/// One grid track size.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackSize {
    /// `px` / `%` / `auto` / `min-content` / `max-content`
    Length(Length),
    /// `<n>fr`
    Fr(f32),
    /// `minmax(min, max)`
    MinMax(Box<TrackSize>, Box<TrackSize>),
    /// `fit-content(limit)`
    FitContent(Length),
    /// `calc()` / `min()` / `max()` / `clamp()` mixing percentages with
    /// lengths (`clamp(100px, 50%, calc(100% - 4rem))`): (px, percent)
    /// terms resolved against the grid container's size at layout.
    Calc(TrackCalc, Vec<(f32, f32)>),
}

/// How the terms of a [`TrackSize::Calc`] combine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackCalc {
    /// One linear term (`calc()`).
    Sum,
    Min,
    Max,
    /// `clamp(min, value, max)`.
    Clamp,
}

impl TrackCalc {
    /// The track size for a container of size `base`.
    pub fn eval(self, terms: &[(f32, f32)], base: f32) -> f32 {
        let vals: Vec<f32> = terms.iter().map(|(px, pct)| px + base * pct / 100.0).collect();
        match self {
            TrackCalc::Sum => vals.first().copied().unwrap_or(0.0),
            TrackCalc::Min => vals.iter().cloned().fold(f32::INFINITY, f32::min),
            TrackCalc::Max => vals.iter().cloned().fold(f32::NEG_INFINITY, f32::max),
            TrackCalc::Clamp if vals.len() == 3 => vals[1].min(vals[2]).max(vals[0]),
            TrackCalc::Clamp => vals.first().copied().unwrap_or(0.0),
        }
    }
}

/// Line names on a subgridded axis. Repetitions stay compact until the
/// inherited span is known; large repeat counts must not allocate tracks.
#[derive(Debug, Clone, PartialEq)]
pub enum SubgridLineNames {
    Names(Vec<String>),
    Repeat { count: Option<u32>, names: Vec<Vec<String>> },
}

/// A track list entry: a sized track, optionally preceded by line names,
/// a `repeat()`, or the request to inherit one axis from the parent grid.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackListItem {
    Track {
        names: Vec<String>,
        size: TrackSize,
    },
    Repeat {
        /// `None` = `auto-fill`, `Some(false)` = `auto-fit` is encoded via `auto_fit`.
        count: Option<u32>,
        auto_fit: bool,
        tracks: Vec<TrackListItem>,
    },
    /// Trailing line names after the last track.
    Names(Vec<String>),
    Subgrid { line_names: Vec<SubgridLineNames> },
}

/// Final layout's contribution to the CSSOM resolved value of a grid
/// template axis. Shared by layout and script without a dependency between
/// those crates. An intrinsic estimate is never a value of this type.
#[derive(Debug, Clone, PartialEq)]
pub enum UsedGridTrackList {
    Standalone { sizes: Vec<f32>, line_names: Vec<Vec<String>> },
    /// Only names explicitly defined on this subgrid, including empty lines.
    Subgrid { line_names: Vec<Vec<String>> },
}

/// `grid-row-start` etc.
#[derive(Debug, Clone, PartialEq)]
pub enum GridLine {
    Auto,
    /// `<integer>` (negative counts from the end)
    Line(i32),
    /// `span <n>`
    Span(u32),
    /// `<custom-ident>` or `span <ident>` (name, span)
    Named(String, bool),
    /// An explicitly indexed named line or span (name, occurrence, span).
    /// Keep it distinct from a bare name, which first matches an area edge.
    NamedNth(String, i32, bool),
}

/// `grid-lanes-direction: normal | [ row | column ] [ fill-reverse || track-reverse ]?`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GridLanesDirection {
    /// `None` = `normal`; `Some(true)` = `row` (row lanes: the block
    /// axis is the grid axis), `Some(false)` = `column`.
    pub rows: Option<bool>,
    pub fill_reverse: bool,
    pub track_reverse: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridAutoFlow {
    Row,
    Column,
    RowDense,
    ColumnDense,
}

// --------------------------------------------------------------- backgrounds

#[derive(Debug, Clone, PartialEq)]
pub struct GradientStop {
    pub color: Color,
    /// Position along the gradient line (percentage of its length or px);
    /// `None` = evenly distributed.
    pub position: Option<Length>,
    /// A color interpolation hint (`position` only; `color` is unused):
    /// the midpoint of the transition between its neighbouring stops.
    pub hint: bool,
    /// The unclipped color of a stop written in a CSS Color 4 notation
    /// (`color` is its sRGB clip); `None` for legacy sRGB colors.
    pub wide: Option<crate::Wide>,
    /// Unclipped color in its original coordinate system for CSSOM.
    pub components: Option<std::rc::Rc<crate::ComputedColor>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GradientDirection {
    /// Angle in radians, 0 = to top, clockwise (CSS convention).
    Angle(f32),
    /// `to left top` etc. as (horizontal, vertical) in -1/0/1.
    Corner(i8, i8),
}

#[derive(Debug, Clone, PartialEq)]
pub enum RadialShape {
    Circle,
    Ellipse,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RadialSize {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    FarthestCorner,
    Explicit(Length, Length),
}

#[derive(Debug, Clone, PartialEq)]
pub enum BackgroundImage {
    None,
    /// Resolved-as-written URL string (the engine resolves it against the
    /// stylesheet / document base).
    Url(String),
    /// An `image-set()` URL chosen with a resolution other than 1x: the
    /// image's natural size is divided by the resolution (dppx). Zero
    /// makes the size infinite: nothing paints.
    ScaledUrl(String, f32),
    /// `image(<image-src>#?, <color>?)`: the first image that loads (a
    /// color is a solid image).
    Fallback(Vec<BackgroundImage>),
    /// `cross-fade(<image> && <percentage>?#)`: the images blended by
    /// their weights (percentages; `None` shares what remains).
    CrossFade(Vec<(BackgroundImage, Option<f32>)>),
    /// A `<color>` operand of `cross-fade()`: a solid image with no natural
    /// size (and the color's own notation, for CSSOM).
    Solid(Color, Option<std::rc::Rc<crate::ComputedColor>>),
    LinearGradient {
        direction: GradientDirection,
        stops: Vec<GradientStop>,
        repeating: bool,
        interp: crate::ColorInterp,
    },
    RadialGradient {
        shape: RadialShape,
        size: RadialSize,
        /// Center position (x, y) as lengths/percentages.
        position: (Length, Length),
        stops: Vec<GradientStop>,
        repeating: bool,
        interp: crate::ColorInterp,
    },
    ConicGradient {
        /// Start angle in radians (0 = up, clockwise).
        angle: f32,
        /// Center (x, y) as lengths/percentages.
        position: (Length, Length),
        /// Stop positions are percentages of a full turn.
        stops: Vec<GradientStop>,
        repeating: bool,
        interp: crate::ColorInterp,
    },
}

impl BackgroundImage {
    /// Calls `f` with every URL the image may show.
    pub fn for_each_url(&self, f: &mut dyn FnMut(&String)) {
        match self {
            BackgroundImage::Url(u) | BackgroundImage::ScaledUrl(u, _) => f(u),
            BackgroundImage::Fallback(list) => list.iter().for_each(|i| i.for_each_url(f)),
            BackgroundImage::CrossFade(list) => list.iter().for_each(|(i, _)| i.for_each_url(f)),
            _ => {}
        }
    }

    /// Whether the image may show a URL.
    pub fn has_url(&self) -> bool {
        let mut any = false;
        self.for_each_url(&mut |_| any = true);
        any
    }
}

/// The inherited font feature properties (CSS Fonts 4 §6-7), each as the
/// OpenType features it turns on or off.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FontFeatureProps {
    /// `font-variant-caps` (`smcp`, `c2sc`...; synthesized when the font
    /// lacks them).
    pub caps: Vec<rabbithole_gfx::FontFeature>,
    pub ligatures: Vec<rabbithole_gfx::FontFeature>,
    pub position: Vec<rabbithole_gfx::FontFeature>,
    pub numeric: Vec<rabbithole_gfx::FontFeature>,
    pub east_asian: Vec<rabbithole_gfx::FontFeature>,
    pub alternates: Vec<rabbithole_gfx::FontFeature>,
    /// `font-kerning`: None = auto.
    pub kerning: Option<bool>,
    /// `font-feature-settings` (applied last).
    pub settings: Vec<rabbithole_gfx::FontFeature>,
    /// `font-language-override`: an OpenType language system tag.
    pub language: Option<[u8; 4]>,
    /// `font-variant-alternates` functions by name (`styleset(fancy)`):
    /// (function, names), resolved per font family through
    /// `@font-feature-values` into `alternates_resolved`.
    pub alternates_named: Vec<(String, Vec<String>)>,
    pub alternates_resolved: Vec<rabbithole_gfx::FontFeature>,
}

impl FontFeatureProps {
    /// All features in application order; a later setting of a tag wins.
    pub fn resolved(&self) -> Vec<rabbithole_gfx::FontFeature> {
        let mut out: Vec<rabbithole_gfx::FontFeature> = Vec::new();
        let kern = self.kerning.map(|k| (*b"kern", k as u32));
        let lang = self.language.map(|t| (*rabbithole_gfx::LANGUAGE_TAG, u32::from_be_bytes(t)));
        for f in lang.iter().chain(kern.iter()).chain(&self.caps).chain(&self.ligatures).chain(&self.position).chain(&self.numeric).chain(&self.east_asian).chain(&self.alternates).chain(&self.alternates_resolved).chain(&self.settings) {
            out.retain(|g| g.0 != f.0);
            out.push(*f);
        }
        out
    }
}

rabbithole_tls::thread_local! {
    static DEFAULT_BLOCK_ELLIPSIS: std::rc::Rc<str> = std::rc::Rc::from("\u{2026}");
}

/// The shared `…` of `block-ellipsis: auto` (initial styles are built per
/// element: no allocation each time).
pub fn default_block_ellipsis() -> std::rc::Rc<str> {
    DEFAULT_BLOCK_ELLIPSIS.with(|e| e.clone())
}

/// The font metric `font-size-adjust` keeps constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontSizeAdjust {
    ExHeight,
    CapHeight,
    ChWidth,
    IcWidth,
    IcHeight,
}

/// A `border-image-width` / `border-image-outset` value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BorderImageWidth {
    /// A multiple of the border width.
    Number(f32),
    Length(Length),
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderImageRepeat {
    Stretch,
    Repeat,
    Round,
    Space,
}

/// The `border-image` longhands (CSS Backgrounds 3 §6).
#[derive(Debug, Clone, PartialEq)]
pub struct BorderImage {
    pub source: BackgroundImage,
    /// Top, right, bottom, left insets: `Px` = image pixels (a number),
    /// or `Percent` of the image size.
    pub slice: [Length; 4],
    pub fill: bool,
    pub width: [BorderImageWidth; 4],
    pub outset: [BorderImageWidth; 4],
    /// (horizontal, vertical).
    pub repeat: (BorderImageRepeat, BorderImageRepeat),
}

impl Default for BorderImage {
    fn default() -> Self {
        BorderImage {
            source: BackgroundImage::None,
            slice: [Length::Percent(100.0); 4],
            fill: false,
            width: [BorderImageWidth::Number(1.0); 4],
            outset: [BorderImageWidth::Number(0.0); 4],
            repeat: (BorderImageRepeat::Stretch, BorderImageRepeat::Stretch),
        }
    }
}

/// The SVG geometry properties (SVG 2 §9.1): `cx`, `cy`, `r`, `rx`, `ry`,
/// `x` and `y` (`Auto` for `rx` / `ry` is `auto`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SvgGeometry {
    pub cx: Length,
    pub cy: Length,
    pub r: Length,
    pub rx: Length,
    pub ry: Length,
    pub x: Length,
    pub y: Length,
}

impl Default for SvgGeometry {
    fn default() -> Self {
        SvgGeometry { cx: Length::Px(0.0), cy: Length::Px(0.0), r: Length::Px(0.0), rx: Length::Auto, ry: Length::Auto, x: Length::Px(0.0), y: Length::Px(0.0) }
    }
}

impl SvgGeometry {
    pub fn get(&self, name: &str) -> Option<Length> {
        Some(match name {
            "cx" => self.cx,
            "cy" => self.cy,
            "r" => self.r,
            "rx" => self.rx,
            "ry" => self.ry,
            "x" => self.x,
            "y" => self.y,
            _ => return None,
        })
    }

    pub fn set(&mut self, name: &str, v: Length) {
        match name {
            "cx" => self.cx = v,
            "cy" => self.cy = v,
            "r" => self.r = v,
            "rx" => self.rx = v,
            "ry" => self.ry = v,
            "x" => self.x = v,
            "y" => self.y = v,
            _ => {}
        }
    }
}

/// The `mask-border` longhands (CSS Masking 1 §8): the `border-image`
/// model with its own initial values, and `mask-border-mode`.
#[derive(Debug, Clone, PartialEq)]
pub struct MaskBorder {
    pub image: BorderImage,
    /// `mask-border-mode: luminance` (else `alpha`).
    pub luminance: bool,
}

impl MaskBorder {
    /// The initial `mask-border-*` values as a border image.
    pub fn initial_image() -> BorderImage {
        BorderImage {
            source: BackgroundImage::None,
            slice: [Length::Px(0.0); 4],
            fill: false,
            width: [BorderImageWidth::Auto; 4],
            outset: [BorderImageWidth::Number(0.0); 4],
            repeat: (BorderImageRepeat::Stretch, BorderImageRepeat::Stretch),
        }
    }
}

impl Default for MaskBorder {
    fn default() -> Self {
        MaskBorder { image: MaskBorder::initial_image(), luminance: false }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BackgroundSize {
    Auto,
    Cover,
    Contain,
    /// Explicit width/height; `Auto` keeps the aspect ratio.
    Explicit(Length, Length),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundRepeat {
    Repeat,
    NoRepeat,
    Space,
    Round,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxArea {
    BorderBox,
    PaddingBox,
    ContentBox,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BackgroundLayer {
    pub image: BackgroundImage,
    pub size: BackgroundSize,
    /// Position of the image inside the positioning area (x, y); percentages
    /// use the CSS background-position formula.
    pub position: (Length, Length),
    pub repeat: (BackgroundRepeat, BackgroundRepeat),
    pub origin: BoxArea,
    pub clip: BoxArea,
    /// `background-clip: text`: painted only inside the box's text.
    pub clip_text: bool,
    /// `background-clip: border-area`: painted only where the border is.
    pub clip_border_area: bool,
    /// `background-attachment: fixed`
    pub fixed: bool,
    /// `background-attachment: local`
    pub local: bool,
    /// `mask-composite` of a mask layer: add, subtract, intersect, exclude.
    pub mask_composite: u8,
    /// `mask-mode` of a mask layer: match-source, alpha, luminance.
    pub mask_mode: u8,
}

/// `mask-composite` keywords by value.
pub const MASK_COMPOSITE: [&str; 4] = ["add", "subtract", "intersect", "exclude"];
/// `mask-mode` keywords by value.
pub const MASK_MODE: [&str; 3] = ["match-source", "alpha", "luminance"];

impl Default for BackgroundLayer {
    fn default() -> Self {
        BackgroundLayer {
            image: BackgroundImage::None,
            size: BackgroundSize::Auto,
            position: (Length::Percent(0.0), Length::Percent(0.0)),
            repeat: (BackgroundRepeat::Repeat, BackgroundRepeat::Repeat),
            origin: BoxArea::PaddingBox,
            clip: BoxArea::BorderBox,
            local: false,
            clip_border_area: false,
            clip_text: false,
            fixed: false,
            mask_composite: 0,
            mask_mode: 0,
        }
    }
}

// ------------------------------------------------------- rare properties

/// Rarely used properties, kept out of [`ComputedStyle`] itself.
#[derive(Debug, Clone, PartialEq)]
pub struct RareProps {
    /// `caret-color` (inherited; `None` = `auto`).
    pub caret_color: Option<Color>,
    /// The properties that are not inherited (`None` = all initial; so
    /// that inheriting is one check).
    pub own: Option<Box<RareOwn>>,
    /// `quotes` (inherited): 0 `auto`, 1 `none`, 2 `match-parent`, 3 the
    /// strings in `ComputedStyle::quotes`.
    pub quotes: u8,
    /// `font-synthesis-weight` / `-position` are `auto` (inherited).
    pub font_synthesis_weight: bool,
    pub font_synthesis_position: bool,
    /// More inherited properties (`None` = all initial).
    pub more: Option<Box<RareMore>>,
}

/// More rare inherited properties.
#[derive(Debug, Clone, PartialEq)]
pub struct RareMore {
    /// `font-palette`: `None` = `normal`, else the keyword or palette name
    /// as written.
    pub font_palette: Option<std::rc::Rc<str>>,
    /// `hyphenate-limit-chars`: word, before, after ([`HYPHENATE_AUTO`] =
    /// `auto`).
    pub hyphenate_limit_chars: [i32; 3],
    /// `hyphenate-limit-lines` (`None` = `no-limit`).
    pub hyphenate_limit_lines: Option<u32>,
    /// `font-style: oblique` (the style is then italic for font
    /// selection): `Some(None)` for the bare keyword, else its angle in
    /// degrees.
    pub font_oblique: Option<Option<f32>>,
    /// Inherited keyword properties (see `props::keyword_props`): index
    /// and computed value, for those not at their initial value.
    pub keywords: Vec<(u8, std::rc::Rc<str>)>,
}

impl Default for RareMore {
    fn default() -> Self {
        RareMore { font_palette: None, hyphenate_limit_chars: [HYPHENATE_AUTO; 3], hyphenate_limit_lines: None, font_oblique: None, keywords: Vec::new() }
    }
}

/// The rare properties that are not inherited.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RareOwn {
    /// `will-change` as written (`None` = `auto`).
    pub will_change: Option<std::rc::Rc<str>>,
    /// Gap decorations (CSS Gaps 1; `None` = all initial).
    pub gaps: Option<Box<GapRules>>,
    /// `scroll-padding-*` / `scroll-margin-*` (`None` = all initial).
    pub scroll: Option<Box<ScrollEdges>>,
    /// `shape-image-threshold`, clamped to [0, 1].
    pub shape_image_threshold: f32,
    /// Non-inherited keyword properties (see `props::keyword_props`).
    pub keywords: Vec<(u8, std::rc::Rc<str>)>,
}

/// `auto` in [`RareProps::hyphenate_limit_chars`].
pub const HYPHENATE_AUTO: i32 = i32::MIN;

/// `scroll-padding` (top, right, bottom, left; `Auto` = `auto`) and
/// `scroll-margin` (px) of a box (CSS Scroll Snap 1 §6).
#[derive(Debug, Clone, PartialEq)]
pub struct ScrollEdges {
    pub padding: [Length; 4],
    pub margin: [f32; 4],
}

impl Default for ScrollEdges {
    fn default() -> Self {
        ScrollEdges { padding: [Length::Auto; 4], margin: [0.0; 4] }
    }
}

impl Default for RareProps {
    fn default() -> Self {
        RareProps { caret_color: None, own: None, quotes: 0, font_synthesis_weight: true, font_synthesis_position: true, more: None }
    }
}

/// One entry of a gap decoration list (CSS Gaps 1 §4): a value, or
/// `repeat()` of values (`None` count = `auto`).
#[derive(Debug, Clone, PartialEq)]
pub enum GapEntry<T> {
    One(T),
    Repeat(Option<u32>, Vec<T>),
}

/// A `*-rule-inset-*` value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GapInset {
    /// A length-percentage (`Px`, `Percent` or `Calc`).
    Len(Length),
    OverlapJoin,
}

/// The gap decorations of one direction (`column-` or `row-`).
#[derive(Debug, Clone, PartialEq)]
pub struct GapAxis {
    /// `*-rule-width` in px (for columns: used when
    /// `ComputedStyle::column_rule_list` has bit 1).
    pub width: Vec<GapEntry<f32>>,
    /// `*-rule-style` keywords (see `props::multicol::rule_style_css`).
    pub style: Vec<GapEntry<u8>>,
    /// `*-rule-color` (`None` = currentcolor).
    pub color: Vec<GapEntry<Option<Color>>>,
    /// `*-rule-break`: 0 `none`, 1 `normal`, 2 `intersection`.
    pub brk: u8,
    /// `*-rule-visibility-items`: 0 `all`, 1 `around`, 2 `between`, 3 `normal`.
    pub visibility: u8,
    /// `*-rule-inset-cap-start`, `-cap-end`, `-junction-start`, `-junction-end`.
    pub inset: [GapInset; 4],
}

impl Default for GapAxis {
    fn default() -> Self {
        GapAxis {
            width: vec![GapEntry::One(3.0)],
            style: vec![GapEntry::One(0)],
            color: vec![GapEntry::One(None)],
            brk: 1,
            visibility: 3,
            inset: [GapInset::Len(Length::Px(0.0)); 4],
        }
    }
}

/// The CSS Gaps 1 properties of a container.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GapRules {
    pub column: GapAxis,
    pub row: GapAxis,
    /// `rule-overlap: column-over-row` (else `row-over-column`).
    pub column_over_row: bool,
}

impl RareProps {
    /// The inherited part of `rare` (`None` when all initial).
    pub fn inherited(rare: Option<&std::rc::Rc<RareProps>>) -> Option<std::rc::Rc<RareProps>> {
        let r = rare?;
        if r.own.is_none() {
            return Some(r.clone());
        }
        Self::inherited_part(r)
    }

    #[cold]
    #[inline(never)]
    fn inherited_part(r: &RareProps) -> Option<std::rc::Rc<RareProps>> {
        let own = RareProps {
            caret_color: r.caret_color,
            own: None,
            quotes: r.quotes,
            font_synthesis_weight: r.font_synthesis_weight,
            font_synthesis_position: r.font_synthesis_position,
            more: r.more.clone(),
        };
        (own != RareProps::default()).then(|| std::rc::Rc::new(own))
    }

    /// `will-change` (`None` = `auto`).
    pub fn will_change(&self) -> Option<&std::rc::Rc<str>> {
        self.own.as_ref()?.will_change.as_ref()
    }

    /// The gap decorations (`None` = all initial).
    pub fn gaps(&self) -> Option<&GapRules> {
        self.own.as_ref()?.gaps.as_deref()
    }

    /// `scroll-padding-*` / `scroll-margin-*` (`None` = all initial).
    pub fn scroll(&self) -> Option<&ScrollEdges> {
        self.own.as_ref()?.scroll.as_deref()
    }

    /// `shape-image-threshold`.
    pub fn shape_image_threshold(&self) -> f32 {
        self.own.as_ref().map_or(0.0, |o| o.shape_image_threshold)
    }

    /// `font-palette` (`None` = `normal`).
    pub fn font_palette(&self) -> Option<&std::rc::Rc<str>> {
        self.more.as_ref()?.font_palette.as_ref()
    }

    /// `hyphenate-limit-chars`.
    pub fn hyphenate_limit_chars(&self) -> [i32; 3] {
        self.more.as_ref().map_or([HYPHENATE_AUTO; 3], |m| m.hyphenate_limit_chars)
    }

    /// `hyphenate-limit-lines` (`None` = `no-limit`).
    pub fn hyphenate_limit_lines(&self) -> Option<u32> {
        self.more.as_ref()?.hyphenate_limit_lines
    }

    /// The oblique angle of `font-style` (see [`RareMore::font_oblique`]).
    pub fn font_oblique(&self) -> Option<Option<f32>> {
        self.more.as_ref()?.font_oblique
    }

    /// Change the other inherited part (dropped again when all initial).
    pub fn set_more(&mut self, f: impl FnOnce(&mut RareMore)) {
        let more = self.more.get_or_insert_with(Default::default);
        f(more);
        if **more == RareMore::default() {
            self.more = None;
        }
    }

    /// Change the non-inherited part (dropped again when all initial).
    pub fn set_own(&mut self, f: impl FnOnce(&mut RareOwn)) {
        let own = self.own.get_or_insert_with(Default::default);
        f(own);
        if **own == RareOwn::default() {
            self.own = None;
        }
    }
}

impl ComputedStyle {
    /// The rare properties, all initial when unset.
    pub fn rare(&self) -> std::borrow::Cow<'_, RareProps> {
        match &self.rare {
            Some(r) => std::borrow::Cow::Borrowed(r),
            None => std::borrow::Cow::Owned(RareProps::default()),
        }
    }

    /// Change the rare properties (copied when shared).
    pub fn rare_mut(&mut self) -> &mut RareProps {
        std::rc::Rc::make_mut(self.rare.get_or_insert_with(Default::default))
    }
}

// ------------------------------------------------------- shadows / transforms

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
    pub inset: bool,
    /// The color is not a legacy sRGB color: it interpolates in Oklab
    /// (CSS Color 4 §12.1).
    pub wide: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TransformOp {
    Translate(Length, Length),
    Scale(f32, f32),
    /// radians
    Rotate(f32),
    /// radians (x, y)
    Skew(f32, f32),
    /// `skewX()`, radians (interpolates only with itself)
    SkewX(f32),
    /// `skewY()`, radians
    SkewY(f32),
    /// `matrix(a, b, c, d, e, f)`
    Matrix([f32; 6]),
    /// `translate3d(x, y, z)` / `translateZ(z)` (z in px).
    Translate3d(Length, Length, f32),
    /// `scale3d(x, y, z)` / `scaleZ(z)`.
    Scale3d(f32, f32, f32),
    /// `rotate3d(x, y, z, angle)` / `rotateX()` / `rotateY()` (radians).
    Rotate3d(f32, f32, f32, f32),
    /// `perspective(d)` in px; `None` = `none` (identity).
    Perspective(Option<f32>),
    /// `matrix3d()` arguments (column-major, as written).
    Matrix3d(Box<[f32; 16]>),
}

impl TransformOp {
    /// A 2D transform function (no z / perspective component).
    pub fn is_2d(&self) -> bool {
        match self {
            TransformOp::Translate3d(_, _, z) => *z == 0.0,
            TransformOp::Scale3d(_, _, z) => *z == 1.0,
            TransformOp::Rotate3d(x, y, _, a) => *a == 0.0 || (*x == 0.0 && *y == 0.0),
            TransformOp::Perspective(_) => false,
            TransformOp::Matrix3d(m) => rabbithole_gfx::mat4::is_2d(&rabbithole_gfx::mat4::from_css(m)),
            _ => true,
        }
    }
}

/// The 3D-related properties beyond `transform` (boxed: most elements
/// have none): the individual transform properties, `perspective`,
/// `perspective-origin`, `transform-style`, `backface-visibility` and the
/// z component of `transform-origin`.
#[derive(Debug, Clone, PartialEq)]
pub struct Transform3dProps {
    /// `translate` (a `Translate3d`), `None` = `none`.
    pub translate: Option<TransformOp>,
    /// `rotate` (a `Rotate3d`).
    pub rotate: Option<TransformOp>,
    /// `scale` (a `Scale3d`).
    pub scale: Option<TransformOp>,
    /// `perspective` in px (`None` = `none`).
    pub perspective: Option<f32>,
    pub perspective_origin: (Length, Length),
    /// `transform-style: preserve-3d`.
    pub preserve_3d: bool,
    /// `backface-visibility: hidden`.
    pub backface_hidden: bool,
    /// z component of `transform-origin` (px).
    pub origin_z: f32,
    pub transform_box: TransformBox,
    /// `transform-origin` was declared (SVG elements default to `0 0`).
    pub origin_specified: bool,
}

/// `transform-box`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransformBox {
    ContentBox,
    BorderBox,
    FillBox,
    StrokeBox,
    #[default]
    ViewBox,
}

impl Default for Transform3dProps {
    fn default() -> Self {
        Transform3dProps {
            translate: None,
            rotate: None,
            scale: None,
            perspective: None,
            perspective_origin: (Length::Percent(50.0), Length::Percent(50.0)),
            preserve_3d: false,
            backface_hidden: false,
            origin_z: 0.0,
            transform_box: TransformBox::ViewBox,
            origin_specified: false,
        }
    }
}

// --------------------------------------------------------------- text / misc

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextOverflow {
    Clip,
    Ellipsis,
    String(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WordBreak {
    Normal,
    BreakAll,
    KeepAll,
    BreakWord,
    /// `auto-phrase`: like `keep-all`, with breaks between phrases.
    AutoPhrase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverflowWrap {
    Normal,
    Anywhere,
    BreakWord,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectFit {
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Ltr,
    Rtl,
}

/// A `filter` / `backdrop-filter` function (Filter Effects 1 §5).
#[derive(Debug, Clone, PartialEq)]
pub enum FilterOp {
    /// Standard deviation in px.
    Blur(f32),
    Brightness(f32),
    Contrast(f32),
    Grayscale(f32),
    Sepia(f32),
    Saturate(f32),
    /// Radians.
    HueRotate(f32),
    Invert(f32),
    Opacity(f32),
    /// `current`: the colour depends on `currentcolor` (it taints SVG
    /// filters that follow).
    DropShadow { x: f32, y: f32, blur: f32, color: Color, current: bool },
    /// `url(#id)`: an SVG `<filter>` (the id; empty when the URL has no
    /// fragment; a whole `data:` URL for a filter of that document).
    Url(String),
}

/// Reference box of a `clip-path` shape (`<geometry-box>`). For boxes
/// with a CSS layout box, `fill-box` acts as `content-box` and
/// `stroke-box` / `view-box` as `border-box`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeBox {
    Margin,
    Border,
    /// `half-border-box` (`border-shape`): the border box inset by half
    /// the border widths.
    HalfBorder,
    Padding,
    Content,
    Fill,
    Stroke,
    View,
}

/// `<shape-radius>` of `circle()` / `ellipse()`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ShapeRadius {
    Len(Length),
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    FarthestCorner,
}

/// Where a relative control point of `shape()` is anchored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlAnchor {
    /// The reference box origin (also absolute `<position>` points).
    Origin,
    Start,
    End,
}

/// A `shape()` control point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlPoint {
    pub x: Length,
    pub y: Length,
    pub anchor: ControlAnchor,
}

/// A `shape()` command. `by` commands are relative to the current point;
/// `to` commands hold reference-box coordinates.
#[derive(Debug, Clone, PartialEq)]
pub enum ShapeCommand {
    Move { by: bool, x: Length, y: Length },
    Line { by: bool, x: Length, y: Length },
    HLine { by: bool, x: Length },
    VLine { by: bool, y: Length },
    Curve { by: bool, x: Length, y: Length, c1: ControlPoint, c2: Option<ControlPoint> },
    Smooth { by: bool, x: Length, y: Length, c: Option<ControlPoint> },
    /// `rx` / `ry` (`ry` = `None` when a single radius was given).
    Arc { by: bool, x: Length, y: Length, rx: Length, ry: Option<Length>, cw: bool, large: bool, rotation: f32 },
    Close,
}

/// A `<basic-shape>` (CSS Shapes 1 §3, CSS Shapes 2 `shape()`).
/// Lengths resolve against the reference box.
#[derive(Debug, Clone, PartialEq)]
pub enum BasicShape {
    /// Insets (top, right, bottom, left) and corner radii.
    Inset { insets: [Length; 4], radii: [(Length, Length); 4] },
    /// `xywh()`.
    Xywh { x: Length, y: Length, w: Length, h: Length, radii: [(Length, Length); 4] },
    /// `rect()`: edges (top, right, bottom, left) from the box origin;
    /// `auto` = the box edge.
    Rect { edges: [Length; 4], radii: [(Length, Length); 4] },
    Circle { r: ShapeRadius, at: (Length, Length) },
    Ellipse { rx: ShapeRadius, ry: ShapeRadius, at: (Length, Length) },
    Polygon { evenodd: bool, points: Vec<(Length, Length)>, round: f32 },
    /// `path()`: SVG path data in px from the box origin.
    /// `source` keeps the path data as written (its relative and
    /// horizontal / vertical commands), for interpolation with `shape()`.
    Path { evenodd: bool, path: Vec<rabbithole_gfx::PathSeg>, source: Option<std::sync::Arc<str>> },
    Shape { evenodd: bool, from: (Length, Length), cmds: Vec<ShapeCommand> },
}

/// `corner-shape` of one corner (CSS Borders 4 §5.2): the curve drawn
/// between the ends of the corner's border radius.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum CornerShape {
    #[default]
    Round,
    Square,
    Bevel,
    Notch,
    Scoop,
    Squircle,
    /// `superellipse(K)` for other `K`: the curve `x^c + y^c = 1` with
    /// `c = 2^K` (concave curves mirror the convex ones).
    Superellipse(f32),
}

impl CornerShape {
    /// The superellipse parameter `K` of the shape.
    pub fn parameter(self) -> f32 {
        match self {
            CornerShape::Round => 1.0,
            CornerShape::Square => f32::INFINITY,
            CornerShape::Bevel => 0.0,
            CornerShape::Notch => f32::NEG_INFINITY,
            CornerShape::Scoop => -1.0,
            CornerShape::Squircle => 2.0,
            CornerShape::Superellipse(k) => k,
        }
    }
}

/// Computed `clip-path` (other than `none`).
#[derive(Debug, Clone, PartialEq)]
pub enum ClipPath {
    Shape(BasicShape, ShapeBox),
    /// A reference box alone: its (rounded) edges clip.
    Box(ShapeBox),
    /// `url(#id)`: an SVG `<clipPath>` element of the document.
    Url(String),
}

/// `writing-mode` (`sideways-rl` is treated as `vertical-rl`: Latin text
/// is set sideways in both).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WritingMode {
    HorizontalTb,
    VerticalRl,
    VerticalLr,
    /// Lines left to right, text bottom to top.
    SidewaysLr,
}

impl WritingMode {
    pub fn is_vertical(self) -> bool {
        self != WritingMode::HorizontalTb
    }
}

impl ComputedStyle {
    /// Lines of this (block container) style align on the central
    /// baseline: vertical text not set sideways (CSS Inline 3 §4.1,
    /// `dominant-baseline: auto`).
    pub fn central_baseline(&self) -> bool {
        self.writing_mode.is_vertical() && !self.writing_sideways && self.text_orientation != TextOrientation::Sideways
    }
}

/// `text-orientation` (CSS Writing Modes 3 §5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextOrientation {
    #[default]
    Mixed,
    Upright,
    Sideways,
}

/// `unicode-bidi`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnicodeBidi {
    Normal,
    Embed,
    Isolate,
    BidiOverride,
    IsolateOverride,
    Plaintext,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextDecorationStyle {
    Solid,
    Double,
    Dotted,
    Dashed,
    Wavy,
}

/// `overscroll-behavior` on one axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Overscroll {
    #[default]
    Auto,
    Contain,
    None,
}

/// `pointer-events`. The SVG values act as `auto` on CSS boxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerEvents {
    Auto,
    None,
    BoundingBox,
    VisiblePainted,
    VisibleFill,
    VisibleStroke,
    Visible,
    Painted,
    Fill,
    Stroke,
    All,
}

impl PointerEvents {
    pub fn parse(keyword: &str) -> Option<PointerEvents> {
        Some(match keyword.to_ascii_lowercase().as_str() {
            "auto" => PointerEvents::Auto,
            "none" => PointerEvents::None,
            "bounding-box" => PointerEvents::BoundingBox,
            "visiblepainted" => PointerEvents::VisiblePainted,
            "visiblefill" => PointerEvents::VisibleFill,
            "visiblestroke" => PointerEvents::VisibleStroke,
            "visible" => PointerEvents::Visible,
            "painted" => PointerEvents::Painted,
            "fill" => PointerEvents::Fill,
            "stroke" => PointerEvents::Stroke,
            "all" => PointerEvents::All,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PointerEvents::Auto => "auto",
            PointerEvents::None => "none",
            PointerEvents::BoundingBox => "bounding-box",
            PointerEvents::VisiblePainted => "visiblepainted",
            PointerEvents::VisibleFill => "visiblefill",
            PointerEvents::VisibleStroke => "visiblestroke",
            PointerEvents::Visible => "visible",
            PointerEvents::Painted => "painted",
            PointerEvents::Fill => "fill",
            PointerEvents::Stroke => "stroke",
            PointerEvents::All => "all",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserSelect {
    Auto,
    None,
    Text,
    All,
    Contain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resize {
    None,
    Both,
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    Auto,
    None,
}

/// Items of the `content` property (for `::before` / `::after`).
#[derive(Debug, Clone, PartialEq)]
pub enum ContentItem {
    String(String),
    /// `attr(name)`
    Attr(String),
    /// `counter(name, style)`
    Counter(String, ListStyleType),
    /// `counters(name, separator, style)`
    Counters(String, String, ListStyleType),
    OpenQuote,
    CloseQuote,
    NoOpenQuote,
    NoCloseQuote,
    /// `url(...)` image
    Url(String),
    /// An `image-set()` image chosen at a resolution other than 1x (its
    /// natural size is divided by it).
    ScaledUrl(String, f32),
}

/// `content` value.
#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    /// `normal` (for pseudo-elements: no box is generated)
    Normal,
    None,
    Items(Vec<ContentItem>),
}

/// Parsed `transition` entries (property, duration s, delay s, easing name).
#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    pub allow_discrete: bool,
    pub property: String,
    pub duration: f32,
    pub delay: f32,
    pub timing: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationComposition {
    Replace,
    Add,
    Accumulate,
}

impl AnimationComposition {
    pub fn parse(keyword: &str) -> Option<Self> {
        match keyword {
            "replace" => Some(Self::Replace),
            "add" => Some(Self::Add),
            "accumulate" => Some(Self::Accumulate),
            _ => None,
        }
    }

    pub fn css(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Add => "add",
            Self::Accumulate => "accumulate",
        }
    }
}

/// Parsed `animation` shorthand.
#[derive(Debug, Clone, PartialEq)]
pub struct Animation {
    pub name: String,
    /// Tree scope of the declaration that supplied the name.
    pub name_scope: Option<rabbithole_dom::NodeId>,
    pub duration: f32,
    pub delay: f32,
    pub timing: String,
    /// `None` = infinite
    pub iterations: Option<f32>,
    pub direction: String,
    pub fill_mode: String,
    /// `animation-play-state: paused`.
    pub paused: bool,
    /// `animation-timeline`: "auto", "none", a `--name`, or "scroll()" /
    /// "view()" for anonymous timelines.
    pub timeline: String,
}


/// Simple affine matrix helpers for transforms: [a, b, c, d, e, f] with
/// x' = a·x + c·y + e, y' = b·x + d·y + f. 3D functions contribute their
/// flattened (orthographic) effect on the z = 0 plane.
pub fn transform_matrix(ops: &[TransformOp], width: f32, height: f32, font_size: f32) -> [f32; 6] {
    if !ops.iter().all(TransformOp::is_2d) {
        return rabbithole_gfx::mat4::flatten_2d(&transform_matrix_3d(ops, width, height));
    }
    let mut m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    for op in ops {
        let o = match op {
            TransformOp::Translate(x, y) => {
                let _ = font_size;
                [1.0, 0.0, 0.0, 1.0, x.resolve_or_zero(width), y.resolve_or_zero(height)]
            }
            TransformOp::Scale(x, y) => [*x, 0.0, 0.0, *y, 0.0, 0.0],
            TransformOp::Rotate(a) => {
                let (s, c) = quarter_snap(*a);
                [c, s, -s, c, 0.0, 0.0]
            }
            TransformOp::Skew(x, y) => [1.0, y.tan(), x.tan(), 1.0, 0.0, 0.0],
            TransformOp::SkewX(x) => [1.0, 0.0, x.tan(), 1.0, 0.0, 0.0],
            TransformOp::SkewY(y) => [1.0, y.tan(), 0.0, 1.0, 0.0, 0.0],
            TransformOp::Matrix(mm) => *mm,
            // 2D forms of 3D functions (lists with real 3D functions take
            // the 3D path).
            TransformOp::Translate3d(x, y, _) => [1.0, 0.0, 0.0, 1.0, x.resolve_or_zero(width), y.resolve_or_zero(height)],
            TransformOp::Scale3d(x, y, _) => [*x, 0.0, 0.0, *y, 0.0, 0.0],
            TransformOp::Rotate3d(x, y, z, a) if *x == 0.0 && *y == 0.0 => {
                let a = if *z < 0.0 { -*a } else if *z == 0.0 { 0.0 } else { *a };
                let (s, c) = quarter_snap(a);
                [c, s, -s, c, 0.0, 0.0]
            }
            _ => rabbithole_gfx::mat4::flatten_2d(&op_matrix_3d(op, width, height)),
        };
        m = multiply_matrix(m, o);
    }
    m
}

/// (sin, cos) of an angle, exact at quarter turns (no 1e-8 residues that
/// would turn a 180° rotation into a slightly skewed one).
fn quarter_snap(a: f32) -> (f32, f32) {
    let snap = |v: f32| if (v - v.round()).abs() < 1e-6 { v.round() } else { v };
    (snap(a.sin()), snap(a.cos()))
}

/// The 4×4 matrix of one transform function (percentages against the
/// reference box size).
pub fn op_matrix_3d(op: &TransformOp, width: f32, height: f32) -> rabbithole_gfx::mat4::Mat4 {
    use rabbithole_gfx::mat4;
    match op {
        TransformOp::Translate(x, y) => mat4::translate(x.resolve_or_zero(width), y.resolve_or_zero(height), 0.0),
        TransformOp::Translate3d(x, y, z) => mat4::translate(x.resolve_or_zero(width), y.resolve_or_zero(height), *z),
        TransformOp::Scale(x, y) => mat4::scale(*x, *y, 1.0),
        TransformOp::Scale3d(x, y, z) => mat4::scale(*x, *y, *z),
        TransformOp::Rotate(a) => mat4::rotate(0.0, 0.0, 1.0, *a),
        TransformOp::Rotate3d(x, y, z, a) => mat4::rotate(*x, *y, *z, *a),
        TransformOp::Skew(x, y) => mat4::from_2d(&[1.0, y.tan(), x.tan(), 1.0, 0.0, 0.0]),
        TransformOp::SkewX(x) => mat4::from_2d(&[1.0, 0.0, x.tan(), 1.0, 0.0, 0.0]),
        TransformOp::SkewY(y) => mat4::from_2d(&[1.0, y.tan(), 0.0, 1.0, 0.0, 0.0]),
        TransformOp::Matrix(m) => mat4::from_2d(m),
        TransformOp::Perspective(d) => mat4::perspective(*d),
        TransformOp::Matrix3d(m) => mat4::from_css(m),
    }
}

/// The 4×4 matrix of a transform list.
pub fn transform_matrix_3d(ops: &[TransformOp], width: f32, height: f32) -> rabbithole_gfx::mat4::Mat4 {
    let mut m = rabbithole_gfx::mat4::IDENTITY4;
    for op in ops {
        m = rabbithole_gfx::mat4::mul(&m, &op_matrix_3d(op, width, height));
    }
    m
}

/// `m × n` (apply `n` first, then `m`).
pub fn multiply_matrix(m: [f32; 6], n: [f32; 6]) -> [f32; 6] {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4],
        m[1] * n[4] + m[3] * n[5] + m[5],
    ]
}

/// Computed values for one element.
#[derive(Debug, Clone, PartialEq)]
pub struct ComputedStyle {
    pub display: Display,
    /// Display without root/item/out-of-flow blockification. Absolute static
    /// positions distinguish hypothetical block and inline-level boxes.
    pub display_before_blockification: Display,
    pub position: Position,
    /// UA-controlled overlay of an element currently rendered in the top layer.
    pub overlay: bool,
    pub position_area: crate::props::anchor::PositionArea,
    pub anchor_scope: crate::props::anchor::AnchorScope,
    pub anchor_names: Option<std::rc::Rc<[String]>>,
    pub position_anchor: Option<std::rc::Rc<str>>,
    pub position_try_order: crate::props::anchor::TryOrder,
    pub position_try_fallbacks: Option<std::rc::Rc<[crate::props::anchor::TryOption]>>,
    pub float: Float,
    pub clear: Clear,
    pub flex_direction: FlexDirection,

    pub width: Length,
    pub height: Length,
    /// `Auto` means "none" for max-*.
    pub min_width: Length,
    pub max_width: Length,
    pub min_height: Length,
    pub max_height: Length,

    pub margin: Edges<Length>,
    pub padding: Edges<Length>,
    /// The used widths, zero where the border style is none or hidden.
    pub border_width: Edges<f32>,
    /// The widths before the border style is applied, for inheritance.
    pub(crate) computed_border_width: Edges<f32>,
    pub border_style: Edges<BorderStyle>,
    pub border_color: Edges<Color>,
    pub(crate) border_color_is_current: Edges<bool>,
    /// Single radius for all corners, px.
    pub border_radius: f32,
    /// top/right/bottom/left offsets for positioned boxes.
    pub inset: Edges<Length>,
    pub box_sizing: BoxSizing,

    pub color: Color,
    pub background_color: Color,
    pub color_components: Option<std::rc::Rc<crate::ComputedColor>>,
    pub background_color_components: Option<std::rc::Rc<crate::ComputedColor>>,
    /// Resolved URL string of `background-image: url(...)`, if any.
    pub background_image: Option<String>,
    pub opacity: f32,

    pub font_family: Family,
    /// px
    pub font_size: f32,
    /// 100..=900
    pub font_weight: u16,
    /// `font-stretch` (`font-width`) in percent; `normal` is 100.
    pub font_stretch: f32,
    pub font_style: FontStyle,
    /// px; None = `normal`
    pub line_height: Option<f32>,
    /// A unitless `line-height` (the number is inherited, not the px
    /// value: `line_height` is recomputed for each font size).
    pub line_height_number: Option<f32>,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    /// Letter / word spacing with a percentage of the font size (px,
    /// percent): inherited as such and resolved for each element's font
    /// size (into `letter_spacing` / `word_spacing`).
    pub spacing_pct: Option<[(f32, f32); 2]>,
    pub text_align: TextAlign,
    /// `text-align: -webkit-center` (`<center>`, `align=center`): also
    /// centers block-level children with non-auto margins. Inherited.
    pub text_align_webkit_center: bool,
    /// `text-align-last` (inherited); `None` = `auto`.
    pub text_align_last: Option<TextAlign>,
    /// `text-justify` (inherited): 0 auto, 1 none, 2 inter-word,
    /// 3 inter-character (`distribute`).
    pub text_justify: u8,
    /// `hyphens` (inherited): 0 none, 1 manual (initial), 2 auto.
    pub hyphens: u8,
    /// `hyphenate-character` (inherited); `None` = `auto` (U+2010).
    pub hyphenate_character: Option<std::rc::Rc<str>>,
    /// `text-decoration-skip-ink` (inherited): 0 auto, 1 none, 2 all.
    pub text_decoration_skip_ink: u8,
    /// The content language (inherited, from `lang` attributes): one of
    /// the `LANG_*` codes, 0 when none of them.
    pub lang: u8,
    pub text_decoration: TextDecoration,
    pub text_transform: TextTransform,
    /// `text-transform` keywords beyond the case (inherited with it):
    /// bit 1 `full-width`, bit 2 `full-size-kana`.
    pub text_transform_extra: u8,
    pub text_indent: Length,
    /// `text-indent` keywords (inherited with it): bit 1 `each-line`,
    /// bit 2 `hanging`.
    pub text_indent_flags: u8,
    pub white_space: WhiteSpace,
    pub vertical_align: VerticalAlign,

    pub list_style_type: ListStyleType,
    pub list_style_position: ListStylePosition,
    /// `list-style-image` (inherited); `None` when `none`.
    pub list_style_image: Option<std::rc::Rc<BackgroundImage>>,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    /// `overflow-clip-margin`: the box the overflow clip edge starts from
    /// and how far (px) it is outset (CSS Overflow 3 §3.2).
    pub overflow_clip_margin: (BoxArea, f32),
    pub visibility: Visibility,
    /// `visibility: collapse` (`visibility` is then `Hidden`): flex items
    /// become struts, table rows and columns are removed.
    pub visibility_collapse: bool,
    pub z_index: Option<i32>,
    /// `cursor` keyword (one of [`CURSOR_KEYWORDS`]).
    pub cursor: &'static str,

    // ---- flexbox
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: Length,
    /// `content` uses the contents even when the preferred main size is set.
    /// Its numeric storage is `Auto`; keep it distinct from the `auto` keyword.
    pub flex_basis_content: bool,
    pub flex_wrap: FlexWrap,
    /// `flex-wrap: balance`: lines are balanced (with `flex_wrap` Wrap or
    /// WrapReverse).
    pub flex_wrap_balance: bool,
    /// `flex-line-count` (None = `auto`): the minimum number of balanced
    /// lines.
    pub flex_line_count: Option<u32>,
    pub justify_content: ContentDistribution,
    pub align_items: ItemAlign,
    pub align_self: ItemAlign,
    pub align_content: ContentDistribution,
    pub order: i32,
    pub reading_flow: ReadingFlow,
    pub reading_order: i32,
    pub row_gap: Length,
    pub column_gap: Length,
    /// Keep normal distinct from an explicit zero for subgridded axes.
    /// The ordinary grid/flex used value remains zero in either case.
    pub row_gap_normal: bool,
    pub column_gap_normal: bool,
    /// Keyword details of the alignment properties (see [`AlignFlags`]).
    pub justify_content_flags: AlignFlags,
    pub align_content_flags: AlignFlags,
    pub justify_items_flags: AlignFlags,
    pub align_items_flags: AlignFlags,
    pub justify_self_flags: AlignFlags,
    pub align_self_flags: AlignFlags,

    // ---- grid
    pub grid_template_columns: Vec<TrackListItem>,
    pub grid_template_rows: Vec<TrackListItem>,
    pub grid_auto_columns: Vec<TrackSize>,
    pub grid_auto_rows: Vec<TrackSize>,
    pub grid_auto_flow: GridAutoFlow,
    /// `display: grid-lanes` / `inline-grid-lanes` (CSS Grid 3): `display`
    /// is `Grid` / `InlineGrid` with this flag.
    pub grid_lanes: bool,
    /// `grid-lanes-direction`.
    pub grid_lanes_direction: GridLanesDirection,
    /// `grid-lanes-pack: dense`.
    pub grid_lanes_dense: bool,
    /// `fit-tolerance` (`None` = `normal`, 1em in grid lanes layout;
    /// `Some(INFINITY)` = `infinite`).
    pub fit_tolerance: Option<Length>,
    /// Rows of area names (`.` for none).
    pub grid_template_areas: Vec<Vec<String>>,
    pub grid_row_start: GridLine,
    pub grid_row_end: GridLine,
    pub grid_column_start: GridLine,
    pub grid_column_end: GridLine,
    pub justify_items: ItemAlign,
    pub justify_self: ItemAlign,

    // ---- backgrounds, borders, effects
    /// Background layers, first = topmost (CSS order). `background_color`
    /// is painted beneath all layers.
    pub background_layers: Vec<BackgroundLayer>,
    /// `mask-image` layers (with `mask-size`, `-position`, `-repeat`,
    /// `-origin`, `-clip`): the alpha of their images masks the box.
    pub mask_layers: Vec<BackgroundLayer>,
    /// `border-image-*` (None: all initial).
    pub border_image: Option<Box<BorderImage>>,
    /// `mask-border-*` (None: all initial).
    pub mask_border: Option<Box<MaskBorder>>,
    /// SVG geometry properties (None: all initial).
    pub svg_geometry: Option<Box<SvgGeometry>>,
    /// Corner radii (top-left, top-right, bottom-right, bottom-left), each
    /// (horizontal, vertical). `border_radius` keeps the largest for
    /// compatibility with older code paths.
    pub border_radii: [(Length, Length); 4],
    pub box_shadow: Vec<Shadow>,
    pub text_shadow: Vec<Shadow>,
    pub transform: Vec<TransformOp>,
    /// A CSS declaration for `transform`, including `none`, overrides the SVG attribute.
    pub transform_specified: bool,
    pub transform_origin: (Length, Length),
    /// Individual transforms and 3D properties (`None`: all initial).
    pub transform3d: Option<Box<Transform3dProps>>,
    pub outline_width: f32,
    /// `outline-style: auto`: an automatic color takes `accent-color`.
    pub outline_auto: bool,
    /// `box-decoration-break: clone`: each fragment gets the whole box's
    /// borders, padding and backgrounds.
    pub box_decoration_clone: bool,
    pub outline_style: BorderStyle,
    /// `None` = `invert`/currentcolor
    pub outline_color: Option<Color>,
    pub outline_offset: f32,
    /// `outline-offset: inset` (CSS UI 4): the outline is drawn inside the
    /// border edge (an offset of minus the outline width).
    pub outline_offset_inset: bool,
    /// `filter: opacity()/blur()/grayscale()` — only opacity is applied (multiplied into `opacity`).
    pub backdrop: bool,
    /// SVG presentation properties declared for the element by the page
    /// (`fill`, `stroke`, ...), as specified tokens, for the SVG renderer.
    pub svg_props: Vec<(String, Vec<rabbithole_css::Token>)>,
    /// `filter` functions (in order).
    pub filters: Vec<FilterOp>,
    /// `backdrop-filter` functions.
    pub backdrop_filters: Vec<FilterOp>,
    /// `clip-path` (`None` = `none`).
    pub clip_path: Option<std::sync::Arc<ClipPath>>,
    /// The float exclusion shape, relative to its margin box by default.
    pub shape_outside: Option<std::sync::Arc<ClipPath>>,
    pub shape_outside_position_explicit: bool,
    pub shape_margin: Length,
    pub motion: Option<Box<crate::props::motion::Motion>>,
    /// Names of the properties declared `!important` for an element with
    /// animations (they do not override them); `None` otherwise.
    pub important: Option<std::rc::Rc<Vec<String>>>,
    /// `border-shape` with a single shape: the box's background and border
    /// are clipped to it (`None` = `none`).
    pub border_shape: Option<std::sync::Arc<ClipPath>>,
    /// `corner-shape` (top-left, top-right, bottom-right, bottom-left).
    pub corner_shape: [CornerShape; 4],
    /// Legacy `clip: rect(top, right, bottom, left)` offsets from the
    /// border box origin (`Length::Auto` = the box edge); `None` = `auto`.
    /// Only absolutely positioned boxes are clipped.
    pub clip_rect: Option<[Length; 4]>,
    pub clip_overflow_text: bool,

    // ---- text
    pub text_overflow: TextOverflow,
    pub word_break: WordBreak,
    pub overflow_wrap: OverflowWrap,
    pub text_decoration_color: Option<Color>,
    pub text_decoration_style: TextDecorationStyle,
    pub text_decoration_thickness: Option<f32>,
    /// `text-decoration-thickness: from-font`.
    pub text_decoration_thickness_from_font: bool,
    /// `text-decoration-inset` (start, end; not inherited). Percentages
    /// are kept as `Length::Percent` of the decorating box's font size.
    pub text_decoration_inset: (Length, Length),
    /// `text-underline-offset` (inherited).
    pub text_underline_offset: UnderlineOffset,
    /// `text-emphasis-style` (inherited).
    pub text_emphasis_style: EmphasisStyle,
    /// `text-emphasis-color` (inherited; `None` = currentcolor).
    pub text_emphasis_color: Option<Color>,
    /// `text-emphasis-position` (inherited): `over` (else under) and
    /// `right` (else left).
    pub text_emphasis_over: bool,
    pub text_emphasis_right: bool,
    /// `ruby-position: under` (inherited).
    pub ruby_under: bool,
    /// A multi-column container (`column-count` or `column-width` not
    /// `auto`; CSS Multi-column Layout 1).
    pub multicol: bool,
    /// `column-count` (`None` = `auto`).
    pub column_count: Option<u32>,
    /// `column-width` in px (`None` = `auto`).
    pub column_width: Option<f32>,
    /// `column-height` in px (`None` = `auto`; CSS Multi-column 2).
    pub column_height: Option<f32>,
    /// `column-wrap`: 0 `auto`, 1 `nowrap`, 2 `wrap`.
    pub column_wrap: u8,
    /// `column-fill: auto` (else `balance`).
    pub column_fill_auto: bool,
    /// `column-span: all`.
    pub column_span_all: bool,
    /// `column-rule-width` (px, as specified; used only with a visible
    /// style).
    pub column_rule_width: f32,
    pub column_rule_style: BorderStyle,
    /// The `column-rule-style` keyword (see `props::multicol::rule_style_css`).
    pub column_rule_style_kw: u8,
    /// `column-rule-color` (`None` = currentcolor).
    pub column_rule_color: Option<Color>,
    /// `column-rule-*` longhands holding lists of values (CSS Gaps 1; bits
    /// 1 width, 2 style, 4 color); the first value is used.
    pub column_rule_list: u8,
    /// `break-before` / `break-after` / `break-inside` (see
    /// `props::multicol::BREAK_*`).
    pub break_before: u8,
    pub break_after: u8,
    pub break_inside: u8,
    /// `orphans` / `widows` (inherited).
    pub orphans: u16,
    pub widows: u16,
    /// `mix-blend-mode` (see `rabbithole_gfx::blend_mode_index`; 0 =
    /// normal).
    pub mix_blend_mode: u8,
    /// `isolation: isolate`.
    pub isolate: bool,
    /// `text-wrap-style: balance` (inherited).
    pub text_wrap_balance: bool,
    /// `text-autospace` adds space between ideographs and other letters
    /// or digits (inherited; off unless specified).
    pub text_autospace: bool,
    /// `wrap-inside: avoid` (not inherited): breaks inside the box are
    /// avoided (here: `line-break: anywhere` opportunities are not used).
    pub wrap_inside_avoid: bool,
    /// `font-synthesis` allows a synthesized oblique (inherited).
    pub font_synthesis_style: bool,
    /// `font-synthesis-small-caps` is `auto` (inherited): small caps may be
    /// synthesized.
    pub font_synthesis_small_caps: bool,
    /// `line-break` (inherited): 0 auto/normal, 1 loose, 2 strict,
    /// 3 anywhere.
    pub line_break: u8,
    /// Layout-internal: lines are as tall as the font's ascent + descent
    /// (ruby bases and annotations).
    pub line_height_tight: bool,
    /// `text-underline-position` (inherited).
    pub text_underline_position: UnderlinePosition,
    /// Decorations painted on this element's text (inherited: computed
    /// in the cascade from the parent's and the element's own).
    pub applied_decorations: Vec<AppliedDecoration>,
    pub direction: Direction,
    /// `writing-mode` (inherited).
    pub writing_mode: WritingMode,
    /// `writing-mode: sideways-*`: all text set sideways (inherited with
    /// the writing mode).
    pub writing_sideways: bool,
    /// `text-orientation` (inherited).
    pub text_orientation: TextOrientation,
    /// `text-combine-upright`: 0 none, 1 all, n + 1 for `digits n`
    /// (inherited).
    pub text_combine_upright: u8,
    /// `unicode-bidi` (not inherited).
    pub unicode_bidi: UnicodeBidi,
    /// Layout-internal: a vertical writing mode's style transposed into
    /// its logical (horizontal) layout space.
    pub layout_transposed: bool,
    pub tab_size: f32,
    /// `tab-size` is a length (`tab_size` in px) rather than a number of
    /// spaces (inherited with it).
    pub tab_size_length: bool,
    /// `-webkit-line-clamp`
    pub line_clamp: Option<u32>,
    /// `content-visibility: hidden`: the contents are not rendered.
    pub content_visibility_hidden: bool,
    /// The containment bits (1 paint, 2 layout, 4 size) that
    /// `content-visibility: hidden` turned on, which a later winning value
    /// turns off again.
    pub cv_contain: u8,
    /// `overflow-anchor: none`: the box and its contents are never chosen
    /// as a scroll anchor.
    pub overflow_anchor_none: bool,
    /// `overscroll-behavior-x` / `-y` (physical axes; the logical
    /// longhands map to them for horizontal writing modes).
    pub overscroll_x: Overscroll,
    pub overscroll_y: Overscroll,
    /// `scroll-behavior: smooth`.
    pub scroll_smooth: bool,
    /// `contain`: paint / layout / size containment.
    pub contain_paint: bool,
    pub contain_layout: bool,
    pub contain_size: bool,
    /// `margin-trim` (`MARGIN_TRIM_*` bits).
    pub margin_trim: u8,
    /// Color longhands whose value uses `currentcolor` (in `color-mix()`,
    /// a relative color or alone), with that value: a child inheriting
    /// them explicitly resolves it against its own color.
    pub current_color_deps: Option<std::rc::Rc<Vec<(&'static str, std::rc::Rc<[rabbithole_css::Token]>)>>>,
    /// `contain: inline-size`.
    pub contain_inline_size: bool,
    /// `contain: style` (also implied by `content`, `strict` and query
    /// containers).
    pub contain_style: bool,
    /// `display: run-in` (computed as `block`): the box becomes the first
    /// inline box of the block that follows it, when there is one.
    pub run_in: bool,
    /// `container-type: size`: a size container, which is size-contained.
    pub container_size: bool,
    /// `container-type: inline-size` or `size`: a query container (and
    /// inline-size contained).
    pub container_inline: bool,
    /// `container-name`s.
    pub container_names: Option<std::rc::Rc<Vec<String>>>,
    /// `contain-intrinsic-width` / `-height` (px; `None` = `none`): the
    /// size a size-contained box is laid out as.
    pub contain_intrinsic_width: Option<f32>,
    pub contain_intrinsic_height: Option<f32>,
    /// The `auto` keyword of `contain-intrinsic-width` / `-height`.
    pub contain_intrinsic_width_auto: bool,
    pub contain_intrinsic_height_auto: bool,
    /// `line_clamp` came from `-webkit-line-clamp` (applies only to
    /// `display: -webkit-box` with `-webkit-box-orient: vertical`).
    pub line_clamp_prefixed: bool,
    /// `line-clamp: auto`: clamp after the last line that fits in the
    /// box's (max-)height (`line_clamp` is then `Some(u32::MAX)`).
    pub line_clamp_auto: bool,
    /// The block ellipsis of `line-clamp` (`None` = `no-ellipsis`;
    /// `Some("…")` for `auto`).
    pub block_ellipsis: Option<std::rc::Rc<str>>,
    /// `display: -webkit-box` / `-webkit-inline-box` (legacy flexbox).
    pub webkit_box: bool,
    /// Actual family names in order (e.g. `["Roboto", "Helvetica Neue"]`),
    /// matched against `@font-face` and system fonts before the generic
    /// `font_family` fallback.
    pub font_family_list: Vec<String>,
    /// The `font-family` list is the generic `monospace` alone: its
    /// `medium` size is 13px, as in browsers (inherited).
    pub font_monospace_only: bool,
    /// The font size comes from an absolute keyword (`medium`, the initial
    /// value, ...) through inheritance: it follows the family's own
    /// `medium` (inherited).
    pub font_size_keyword: bool,
    pub font_variant_small_caps: bool,
    /// `-webkit-text-fill-color` (None: the `color`).
    pub text_fill_color: Option<Color>,
    /// `font-size-adjust`: (metric, value); the value None is `from-font`.
    pub font_size_adjust: Option<(FontSizeAdjust, Option<f32>)>,
    /// The computed `font-size` when `font-size-adjust` changed the used
    /// size in `font_size` (inherited values and `em` use this one).
    pub font_size_unadjusted: Option<f32>,
    /// OpenType features from `font-feature-settings`, `font-kerning` and
    /// the `font-variant-*` longhands (None: all `normal`).
    pub font_features: Option<std::rc::Rc<FontFeatureProps>>,
    /// `font-variation-settings` (inherited): axis tag and value.
    pub font_variation_settings: Vec<([u8; 4], f32)>,

    // ---- replaced elements / sizing
    pub object_fit: ObjectFit,
    pub object_position: (Length, Length),
    /// `object-view-box` (CSS Images 5): the part of the image shown, as
    /// insets (top, right, bottom, left) from its natural edges.
    pub object_view_box: Option<[Length; 4]>,
    pub aspect_ratio: Option<f32>,
    /// `aspect-ratio: auto <ratio>`: a replaced element's natural ratio
    /// wins, and the ratio relates content boxes. Set without a ratio for
    /// a declared `aspect-ratio: auto`.
    pub aspect_ratio_auto: bool,
    /// `image-rendering: pixelated | crisp-edges` (nearest-neighbour
    /// scaling). Inherited.
    pub image_rendering_pixelated: bool,
    /// `image-orientation: none`: EXIF orientation is not applied.
    pub image_orientation_none: bool,
    /// `accent-color` (`None` = auto). Inherited.
    pub accent_color: Option<Color>,
    /// `color-scheme` includes `dark` (and not `light` first): native
    /// controls use dark colors. Inherited.
    pub color_scheme_dark: bool,

    // ---- generated content & counters
    pub content: Content,
    pub counter_reset: Vec<(String, i32)>,
    pub counter_increment: Vec<(String, i32)>,
    pub quotes: Vec<(String, String)>,
    /// Rarely used properties (`None`: all initial), shared between styles.
    pub rare: Option<std::rc::Rc<RareProps>>,

    // ---- interaction / misc
    pub pointer_events: PointerEvents,
    pub user_select: UserSelect,
    pub resize: Resize,
    pub appearance: Appearance,
    /// Author (non-UA) background or border declarations apply: a text
    /// field, button or menu then loses its native look (css-ui-4
    /// "appearance-disabling properties"), even when the values equal the
    /// UA's.
    pub author_widget_style: bool,
    /// `interpolate-size: allow-keywords` (inherited): sizing keywords
    /// interpolate as `calc-size(<keyword>, size)`.
    pub interpolate_size_keywords: bool,
    pub transitions: Vec<Transition>,
    pub animations: Vec<Animation>,
    pub animation_composition: Option<std::rc::Rc<[AnimationComposition]>>,
    pub scroll_margin_top: f32,
    /// `contain`/`isolation`/`will-change` imply a stacking context.
    pub creates_stacking_context: bool,
    /// `border-collapse: collapse` (inherited; tables).
    pub border_collapse: bool,
    /// `border-spacing` (horizontal, vertical) in px (inherited; tables).
    pub border_spacing: (f32, f32),
    /// `table-layout: fixed` (not inherited).
    pub table_layout_fixed: bool,
    /// `caption-side: bottom` (inherited).
    pub caption_side_bottom: bool,
    /// `empty-cells: hide` (inherited).
    pub empty_cells_hide: bool,
}

impl ComputedStyle {
    /// The used `outline-offset` (`inset`: minus the outline width).
    pub fn used_outline_offset(&self) -> f32 {
        if self.outline_offset_inset {
            -self.outline_width
        } else {
            self.outline_offset
        }
    }

    /// Initial values (the root element inherits from this).
    pub fn initial() -> ComputedStyle {
        ComputedStyle {
            display: Display::Inline,
            display_before_blockification: Display::Inline,
            position: Position::Static,
            overlay: false,
            position_area: Default::default(),
            anchor_scope: Default::default(),
            anchor_names: None,
            position_anchor: None,
            position_try_order: Default::default(),
            position_try_fallbacks: None,
            float: Float::None,
            clear: Clear::None,
            flex_direction: FlexDirection::Row,
            width: Length::Auto,
            height: Length::Auto,
            min_width: Length::Auto,
            max_width: Length::Auto,
            min_height: Length::Auto,
            max_height: Length::Auto,
            margin: Edges::all(Length::ZERO),
            padding: Edges::all(Length::ZERO),
            border_width: Edges::all(0.0),
            computed_border_width: Edges::all(3.0),
            border_style: Edges::all(BorderStyle::None),
            border_color: Edges::all(Color::BLACK),
            border_color_is_current: Edges::all(true),
            border_radius: 0.0,
            inset: Edges::all(Length::Auto),
            box_sizing: BoxSizing::ContentBox,
            color: Color::BLACK,
            background_color: Color::TRANSPARENT,
            color_components: None,
            background_color_components: None,
            background_image: None,
            opacity: 1.0,
            font_family: Family::Sans,
            font_size: 16.0,
            font_weight: 400,
            font_stretch: 100.0,
            font_style: FontStyle::Normal,
            line_height: None,
            line_height_number: None,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            spacing_pct: None,
            text_align: TextAlign::Start,
            text_align_last: None,
            text_justify: 0,
            hyphens: 1,
            hyphenate_character: None,
            text_decoration_skip_ink: 0,
            lang: 0,
            text_align_webkit_center: false,
            text_decoration: TextDecoration::default(),
            text_transform: TextTransform::None,
            text_transform_extra: 0,
            text_indent: Length::ZERO,
            text_indent_flags: 0,
            white_space: WhiteSpace::Normal,
            vertical_align: VerticalAlign::Baseline,
            list_style_type: ListStyleType::Disc,
            list_style_position: ListStylePosition::Outside,
            list_style_image: None,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            overflow_clip_margin: (BoxArea::PaddingBox, 0.0),
            visibility: Visibility::Visible,
            visibility_collapse: false,
            z_index: None,
            cursor: "auto",
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: Length::Auto,
            flex_basis_content: false,
            flex_wrap: FlexWrap::NoWrap,
            flex_wrap_balance: false,
            flex_line_count: None,
            justify_content: ContentDistribution::FlexStart,
            align_items: ItemAlign::Normal,
            align_self: ItemAlign::Auto,
            align_content: ContentDistribution::Stretch,
            order: 0,
            reading_flow: ReadingFlow::Normal,
            reading_order: 0,
            row_gap: Length::ZERO,
            column_gap: Length::ZERO,
            row_gap_normal: true,
            column_gap_normal: true,
            justify_content_flags: AlignFlags(AlignFlags::NORMAL),
            align_content_flags: AlignFlags(AlignFlags::NORMAL),
            justify_items_flags: AlignFlags(AlignFlags::NORMAL),
            align_items_flags: AlignFlags(AlignFlags::NORMAL),
            justify_self_flags: AlignFlags::default(),
            align_self_flags: AlignFlags::default(),
            grid_template_columns: Vec::new(),
            grid_template_rows: Vec::new(),
            grid_auto_columns: Vec::new(),
            grid_auto_rows: Vec::new(),
            grid_auto_flow: GridAutoFlow::Row,
            grid_lanes: false,
            grid_lanes_direction: GridLanesDirection::default(),
            grid_lanes_dense: false,
            fit_tolerance: None,
            grid_template_areas: Vec::new(),
            grid_row_start: GridLine::Auto,
            grid_row_end: GridLine::Auto,
            grid_column_start: GridLine::Auto,
            grid_column_end: GridLine::Auto,
            justify_items: ItemAlign::Normal,
            justify_self: ItemAlign::Auto,
            background_layers: Vec::new(),
            mask_layers: Vec::new(),
            border_image: None,
            mask_border: None,
            svg_geometry: None,
            border_radii: [(Length::ZERO, Length::ZERO); 4],
            box_shadow: Vec::new(),
            text_shadow: Vec::new(),
            transform: Vec::new(),
            transform_specified: false,
            transform_origin: (Length::Percent(50.0), Length::Percent(50.0)),
            transform3d: None,
            outline_width: 3.0,
            outline_auto: false,
            box_decoration_clone: false,
            outline_style: BorderStyle::None,
            outline_color: None,
            outline_offset: 0.0,
            outline_offset_inset: false,
            backdrop: false,
            svg_props: Vec::new(),
            filters: Vec::new(),
            backdrop_filters: Vec::new(),
            clip_path: None,
            shape_outside: None,
            shape_outside_position_explicit: false,
            shape_margin: Length::Px(0.0),
            motion: None,
            clip_rect: None,
            border_shape: None,
            corner_shape: [CornerShape::Round; 4],
            important: None,
            clip_overflow_text: false,
            text_overflow: TextOverflow::Clip,
            word_break: WordBreak::Normal,
            overflow_wrap: OverflowWrap::Normal,
            text_decoration_color: None,
            text_decoration_style: TextDecorationStyle::Solid,
            text_decoration_thickness: None,
            text_decoration_thickness_from_font: false,
            text_decoration_inset: (Length::ZERO, Length::ZERO),
            text_underline_offset: UnderlineOffset::Auto,
            text_emphasis_style: EmphasisStyle::None,
            text_emphasis_color: None,
            text_emphasis_over: true,
            text_emphasis_right: true,
            ruby_under: false,
            mix_blend_mode: 0,
            isolate: false,
            multicol: false,
            column_count: None,
            column_width: None,
            column_height: None,
            column_wrap: 0,
            column_fill_auto: false,
            column_span_all: false,
            column_rule_width: 3.0,
            column_rule_style: BorderStyle::None,
            column_rule_style_kw: 0,
            column_rule_color: None,
            column_rule_list: 0,
            break_before: 0,
            break_after: 0,
            break_inside: 0,
            orphans: 2,
            widows: 2,
            text_wrap_balance: false,
            text_autospace: false,
            wrap_inside_avoid: false,
            font_synthesis_style: true,
            font_synthesis_small_caps: true,
            line_break: 0,
            line_height_tight: false,
            text_underline_position: UnderlinePosition::default(),
            applied_decorations: Vec::new(),
            direction: Direction::Ltr,
            writing_mode: WritingMode::HorizontalTb,
            writing_sideways: false,
            text_orientation: TextOrientation::Mixed,
            text_combine_upright: 0,
            unicode_bidi: UnicodeBidi::Normal,
            layout_transposed: false,
            tab_size: 8.0,
            tab_size_length: false,
            line_clamp: None,
            content_visibility_hidden: false,
            cv_contain: 0,
            overflow_anchor_none: false,
            overscroll_x: Overscroll::Auto,
            overscroll_y: Overscroll::Auto,
            scroll_smooth: false,
            contain_paint: false,
            contain_layout: false,
            contain_size: false,
            contain_inline_size: false,
            margin_trim: 0,
            current_color_deps: None,
            contain_style: false,
            run_in: false,
            container_size: false,
            container_inline: false,
            container_names: None,
            contain_intrinsic_width: None,
            contain_intrinsic_height: None,
            contain_intrinsic_width_auto: false,
            contain_intrinsic_height_auto: false,
            line_clamp_prefixed: false,
            line_clamp_auto: false,
            block_ellipsis: Some(default_block_ellipsis()),
            webkit_box: false,
            font_family_list: Vec::new(),
            font_monospace_only: false,
            font_size_keyword: true,
            font_variant_small_caps: false,
            text_fill_color: None,
            font_size_adjust: None,
            font_size_unadjusted: None,
            font_features: None,
            font_variation_settings: Vec::new(),
            object_view_box: None,
            object_fit: ObjectFit::Fill,
            object_position: (Length::Percent(50.0), Length::Percent(50.0)),
            aspect_ratio: None,
            aspect_ratio_auto: false,
            image_rendering_pixelated: false,
            image_orientation_none: false,
            accent_color: None,
            color_scheme_dark: false,
            content: Content::Normal,
            counter_reset: Vec::new(),
            counter_increment: Vec::new(),
            quotes: Vec::new(),
            rare: None,
            pointer_events: PointerEvents::Auto,
            user_select: UserSelect::Auto,
            resize: Resize::None,
            appearance: Appearance::Auto,
            author_widget_style: false,
            interpolate_size_keywords: false,
            transitions: Vec::new(),
            animations: Vec::new(),
            animation_composition: None,
            scroll_margin_top: 0.0,
            creates_stacking_context: false,
            border_collapse: false,
            border_spacing: (0.0, 0.0),
            table_layout_fixed: false,
            caption_side_bottom: false,
            empty_cells_hide: false,
        }
    }

    /// A fresh style for a child: inherited properties copied from
    /// `parent`, everything else at its initial value.
    /// Any containment (layout, paint, size, inline-size or style): stops
    /// the propagation of the root's and body's background and overflow to
    /// the viewport (CSS Contain 2 §3).
    pub fn has_containment(&self) -> bool {
        self.contain_layout || self.contain_paint || self.contain_size || self.contain_inline_size || self.contain_style || self.container_inline
    }

    pub(crate) fn resolve_color_components(&self, tokens: &[rabbithole_css::Token]) -> Option<std::rc::Rc<crate::ComputedColor>> {
        if crate::values::is_ident(tokens, "currentcolor") {
            self.color_components.clone()
        } else {
            crate::ComputedColor::parse(tokens)
        }
    }

    pub fn inherit_from(parent: &ComputedStyle) -> ComputedStyle {
        ComputedStyle {
            justify_items: if parent.justify_items_flags.has(AlignFlags::LEGACY) { parent.justify_items } else { ItemAlign::Normal },
            justify_items_flags: if parent.justify_items_flags.has(AlignFlags::LEGACY) { parent.justify_items_flags } else { AlignFlags(AlignFlags::NORMAL) },
            color: parent.color,
            color_components: parent.color_components.clone(),
            font_family: parent.font_family,
            font_size: parent.computed_font_size(),
            font_weight: parent.font_weight,
            font_stretch: parent.font_stretch,
            font_style: parent.font_style,
            line_height: parent.line_height,
            line_height_number: parent.line_height_number,
            letter_spacing: parent.letter_spacing,
            word_spacing: parent.word_spacing,
            spacing_pct: parent.spacing_pct,
            text_align: parent.text_align,
            text_align_webkit_center: parent.text_align_webkit_center,
            text_align_last: parent.text_align_last,
            text_justify: parent.text_justify,
            hyphens: parent.hyphens,
            hyphenate_character: parent.hyphenate_character.clone(),
            text_decoration_skip_ink: parent.text_decoration_skip_ink,
            lang: parent.lang,
            // `text-decoration-line` is not inherited; the decorations it
            // draws propagate through `applied_decorations`.
            applied_decorations: parent.applied_decorations.clone(),
            text_underline_offset: parent.text_underline_offset,
            text_emphasis_style: parent.text_emphasis_style.clone(),
            block_ellipsis: parent.block_ellipsis.clone(),
            text_emphasis_color: parent.text_emphasis_color,
            text_emphasis_over: parent.text_emphasis_over,
            text_emphasis_right: parent.text_emphasis_right,
            ruby_under: parent.ruby_under,
            text_wrap_balance: parent.text_wrap_balance,
            text_autospace: parent.text_autospace,
            font_synthesis_style: parent.font_synthesis_style,
            font_synthesis_small_caps: parent.font_synthesis_small_caps,
            line_break: parent.line_break,
            line_height_tight: parent.line_height_tight,
            text_underline_position: parent.text_underline_position,
            text_transform: parent.text_transform,
            text_transform_extra: parent.text_transform_extra,
            text_indent: parent.text_indent,
            text_indent_flags: parent.text_indent_flags,
            white_space: parent.white_space,
            list_style_type: parent.list_style_type,
            list_style_position: parent.list_style_position,
            list_style_image: parent.list_style_image.clone(),
            visibility: parent.visibility,
            visibility_collapse: parent.visibility_collapse,
            cursor: parent.cursor,
            text_shadow: parent.text_shadow.clone(),
            word_break: parent.word_break,
            overflow_wrap: parent.overflow_wrap,
            direction: parent.direction,
            writing_mode: parent.writing_mode,
            writing_sideways: parent.writing_sideways,
            text_orientation: parent.text_orientation,
            text_combine_upright: parent.text_combine_upright,
            tab_size: parent.tab_size,
            tab_size_length: parent.tab_size_length,
            font_family_list: parent.font_family_list.clone(),
            font_monospace_only: parent.font_monospace_only,
            font_size_keyword: parent.font_size_keyword,
            font_variant_small_caps: parent.font_variant_small_caps,
            text_fill_color: parent.text_fill_color,
            font_size_adjust: parent.font_size_adjust,
            font_features: parent.font_features.clone(),
            font_variation_settings: parent.font_variation_settings.clone(),
            image_rendering_pixelated: parent.image_rendering_pixelated,
            image_orientation_none: parent.image_orientation_none,
            accent_color: parent.accent_color,
            color_scheme_dark: parent.color_scheme_dark,
            quotes: parent.quotes.clone(),
            rare: RareProps::inherited(parent.rare.as_ref()),
            pointer_events: parent.pointer_events,
            user_select: parent.user_select,
            border_collapse: parent.border_collapse,
            border_spacing: parent.border_spacing,
            caption_side_bottom: parent.caption_side_bottom,
            empty_cells_hide: parent.empty_cells_hide,
            orphans: parent.orphans,
            widows: parent.widows,
            interpolate_size_keywords: parent.interpolate_size_keywords,
            ..ComputedStyle::initial()
        }
    }

    /// Resolve percentage letter / word spacings against the font size
    /// (after it changes: inheritance, animations).
    pub fn resolve_spacing_pct(&mut self) {
        if let Some(p) = self.spacing_pct {
            if p[0].1 != 0.0 {
                self.letter_spacing = p[0].0 + p[0].1 / 100.0 * self.font_size;
            }
            if p[1].1 != 0.0 {
                self.word_spacing = p[1].0 + p[1].1 / 100.0 * self.font_size;
            }
        }
    }

    /// Do two styles agree on every field [`ComputedStyle::inherit_from`]
    /// copies (keep both lists in sync)? Children of an element whose
    /// inherited part did not change need no restyle for inheritance.
    pub fn inherited_eq(&self, o: &ComputedStyle) -> bool {
        // (Children resolve `inherit` / `unset` of SVG properties against
        // the parent's declared ones.)
        self.color == o.color
            && self.svg_props == o.svg_props
            && self.justify_items_flags.has(AlignFlags::LEGACY) == o.justify_items_flags.has(AlignFlags::LEGACY)
            && (!self.justify_items_flags.has(AlignFlags::LEGACY) || self.justify_items == o.justify_items && self.justify_items_flags == o.justify_items_flags)
            && self.color_components == o.color_components
            && self.font_family == o.font_family
            && self.font_monospace_only == o.font_monospace_only
            && self.font_size_keyword == o.font_size_keyword
            && self.font_size == o.font_size
            && self.font_weight == o.font_weight
            && self.font_stretch == o.font_stretch
            && self.font_style == o.font_style
            && self.line_height == o.line_height
            && self.line_height_number == o.line_height_number
            && self.block_ellipsis == o.block_ellipsis
            && self.letter_spacing == o.letter_spacing
            && self.word_spacing == o.word_spacing
            && self.spacing_pct == o.spacing_pct
            && self.text_align == o.text_align
            && self.text_align_webkit_center == o.text_align_webkit_center
            && self.text_align_last == o.text_align_last
            && self.text_justify == o.text_justify
            && self.hyphens == o.hyphens
            && self.hyphenate_character == o.hyphenate_character
            && self.text_decoration_skip_ink == o.text_decoration_skip_ink
            && self.lang == o.lang
            && self.applied_decorations == o.applied_decorations
            && self.text_underline_offset == o.text_underline_offset
            && self.text_emphasis_style == o.text_emphasis_style
            && self.text_emphasis_color == o.text_emphasis_color
            && self.text_emphasis_over == o.text_emphasis_over
            && self.text_emphasis_right == o.text_emphasis_right
            && self.ruby_under == o.ruby_under
            && self.text_wrap_balance == o.text_wrap_balance
            && self.text_autospace == o.text_autospace
            && self.font_synthesis_style == o.font_synthesis_style
            && self.font_synthesis_small_caps == o.font_synthesis_small_caps
            && self.line_break == o.line_break
            && self.line_height_tight == o.line_height_tight
            && self.text_underline_position == o.text_underline_position
            && self.text_transform == o.text_transform
            && self.text_transform_extra == o.text_transform_extra
            && self.text_indent == o.text_indent
            && self.text_indent_flags == o.text_indent_flags
            && self.white_space == o.white_space
            && self.list_style_type == o.list_style_type
            && self.list_style_position == o.list_style_position
            && self.visibility == o.visibility
            && self.visibility_collapse == o.visibility_collapse
            && self.cursor == o.cursor
            && self.text_shadow == o.text_shadow
            && self.word_break == o.word_break
            && self.overflow_wrap == o.overflow_wrap
            && self.direction == o.direction
            && self.writing_mode == o.writing_mode
            && self.writing_sideways == o.writing_sideways
            && self.text_orientation == o.text_orientation
            && self.text_combine_upright == o.text_combine_upright
            && self.tab_size == o.tab_size
            && self.tab_size_length == o.tab_size_length
            && self.font_family_list == o.font_family_list
            && self.font_variant_small_caps == o.font_variant_small_caps
            && self.text_fill_color == o.text_fill_color
            && self.font_size_adjust == o.font_size_adjust
            && self.font_features == o.font_features
            && self.font_variation_settings == o.font_variation_settings
            && self.image_rendering_pixelated == o.image_rendering_pixelated
            && self.image_orientation_none == o.image_orientation_none
            && self.accent_color == o.accent_color
            && self.color_scheme_dark == o.color_scheme_dark
            && self.quotes == o.quotes
            && RareProps::inherited(self.rare.as_ref()) == RareProps::inherited(o.rare.as_ref())
            && self.pointer_events == o.pointer_events
            && self.user_select == o.user_select
            && self.border_collapse == o.border_collapse
            && self.border_spacing == o.border_spacing
            && self.caption_side_bottom == o.caption_side_bottom
            && self.empty_cells_hide == o.empty_cells_hide
            && self.orphans == o.orphans
            && self.widows == o.widows
    }

    /// Resolved corner radii in px: [tl, tr, br, bl] × (h, v) for a box of
    /// the given size, scaled down per CSS when they would overlap.
    pub fn resolved_radii(&self, width: f32, height: f32) -> [(f32, f32); 4] {
        let mut r = [(0.0f32, 0.0f32); 4];
        for i in 0..4 {
            let (h, v) = self.border_radii[i];
            r[i] = (h.resolve_or_zero(width).max(0.0), v.resolve_or_zero(height).max(0.0));
        }
        let mut f: f32 = 1.0;
        if width > 0.0 {
            f = f.min(width / (r[0].0 + r[1].0).max(f32::EPSILON)).min(width / (r[3].0 + r[2].0).max(f32::EPSILON));
        }
        if height > 0.0 {
            f = f.min(height / (r[0].1 + r[3].1).max(f32::EPSILON)).min(height / (r[1].1 + r[2].1).max(f32::EPSILON));
        }
        if f < 1.0 {
            for c in &mut r {
                c.0 *= f;
                c.1 *= f;
            }
        }
        r
    }

    /// A transform other than `none` (`transform` or an individual
    /// transform property).
    pub fn has_anchor_lengths(&self) -> bool {
        [self.inset.top,self.inset.right,self.inset.bottom,self.inset.left,
         self.width,self.min_width,self.max_width,self.height,self.min_height,self.max_height,
         self.margin.top,self.margin.right,self.margin.bottom,self.margin.left]
            .into_iter().any(Length::is_anchor_query)
    }

    pub fn needs_anchor_layout(&self) -> bool {
        matches!(self.position, Position::Absolute | Position::Fixed) &&
            (!self.position_area.is_none() || self.position_try_fallbacks.is_some() || self.has_anchor_lengths())
    }

    pub fn has_transform(&self) -> bool {
        !self.transform.is_empty() || self.has_motion_path() || self.transform3d.as_ref().is_some_and(|t| t.translate.is_some() || t.rotate.is_some() || t.scale.is_some())
    }

    /// A transformed or filtered ancestor contains even fixed descendants.
    pub fn establishes_fixed_containing_block(&self) -> bool {
        self.has_transform() || !self.filters.is_empty() || !self.backdrop_filters.is_empty() || self.perspective().is_some() || self.preserve_3d()
            // Layout and paint containment (CSS Contain 2 §3.2, §3.3), which
            // do not apply to inline boxes and internal table boxes but cells.
            || ((self.contain_layout || self.contain_paint)
                && !matches!(
                    self.display,
                    Display::Inline | Display::Contents | Display::None | Display::TableRow | Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup | Display::TableColumn | Display::TableColumnGroup
                ))
    }

    /// The 3D properties, for writing.
    pub fn transform3d_mut(&mut self) -> &mut Transform3dProps {
        self.transform3d.get_or_insert_with(Default::default)
    }

    /// `perspective` in px (`None` = `none`).
    /// The `font-stretch` for font selection, in whole percent (keywords
    /// such as `semi-expanded`, 112.5%, select as 112%).
    pub fn font_stretch_percent(&self) -> u16 {
        (self.font_stretch + 0.49).floor().clamp(1.0, 1000.0) as u16
    }

    pub fn perspective(&self) -> Option<f32> {
        self.transform3d.as_ref().and_then(|t| t.perspective)
    }

    /// `transform-style: preserve-3d` as specified (see
    /// [`ComputedStyle::preserves_3d`] for the used value).
    pub fn preserve_3d(&self) -> bool {
        self.transform3d.as_ref().is_some_and(|t| t.preserve_3d)
    }

    /// The used `transform-style`: grouping properties force `flat` (CSS
    /// Transforms 2 §grouping property values).
    pub fn preserves_3d(&self) -> bool {
        self.preserve_3d()
            && self.overflow_x == Overflow::Visible
            && self.overflow_y == Overflow::Visible
            && self.opacity >= 1.0
            && self.filters.is_empty()
            && self.clip_path.is_none()
            && self.mix_blend_mode == 0
            && !self.isolate
            && self.clip_rect.is_none()
            && self.mask_layers.iter().all(|l| matches!(l.image, BackgroundImage::None))
            && !self.contain_paint
    }

    /// `backface-visibility: hidden`.
    pub fn backface_hidden(&self) -> bool {
        self.transform3d.as_ref().is_some_and(|t| t.backface_hidden)
    }

    /// The full transform list: `translate`, `rotate`, `scale`, then
    /// `transform` (CSS Transforms 2 §ctm).
    pub fn transform_ops(&self) -> std::borrow::Cow<'_, [TransformOp]> {
        match self.transform3d.as_deref() {
            Some(t) if t.translate.is_some() || t.rotate.is_some() || t.scale.is_some() => {
                let mut v: Vec<TransformOp> = [&t.translate, &t.rotate, &t.scale].into_iter().flatten().cloned().collect();
                v.extend(self.transform.iter().cloned());
                std::borrow::Cow::Owned(v)
            }
            _ => std::borrow::Cow::Borrowed(&self.transform),
        }
    }

    /// Does this element establish a stacking context?
    pub fn is_stacking_context(&self) -> bool {
        self.opacity < 1.0
            || self.has_transform()
            || self.transform3d.as_ref().is_some_and(|t| t.perspective.is_some() || t.preserve_3d)
            || self.creates_stacking_context
            || (matches!(self.position, Position::Absolute | Position::Relative | Position::Sticky) && self.z_index.is_some())
            || self.position == Position::Fixed
    }

    /// Line height in px: the explicit value, or `normal` from the first
    /// available font's metrics.
    pub fn line_height_px(&self) -> f32 {
        match self.line_height {
            Some(lh) => lh,
            None => crate::values::normal_line_height(self),
        }
    }

    pub fn is_bold(&self) -> bool {
        self.font_weight >= 600
    }

    /// The computed `font-size` (before `font-size-adjust`).
    pub fn computed_font_size(&self) -> f32 {
        self.font_size_unadjusted.unwrap_or(self.font_size)
    }

    pub fn is_italic(&self) -> bool {
        self.font_style == FontStyle::Italic
    }

    pub fn has_visible_border(&self) -> bool {
        self.border_style.as_array().iter().any(|s| s.is_visible())
            && self.border_width.as_array().iter().any(|w| *w > 0.0)
    }
}

/// The `cursor` keywords (CSS Basic User Interface 4 §5.1).
pub const CURSOR_KEYWORDS: &[&str] = &[
    "auto", "default", "none", "context-menu", "help", "pointer", "progress", "wait", "cell", "crosshair", "text",
    "vertical-text", "alias", "copy", "move", "no-drop", "not-allowed", "grab", "grabbing", "e-resize", "n-resize",
    "ne-resize", "nw-resize", "s-resize", "se-resize", "sw-resize", "w-resize", "ew-resize", "ns-resize",
    "nesw-resize", "nwse-resize", "col-resize", "row-resize", "all-scroll", "zoom-in", "zoom-out",
];

impl ComputedStyle {
    /// Does the element ask for the link (hand) cursor?
    pub fn cursor_pointer(&self) -> bool {
        self.cursor == "pointer"
    }
}
