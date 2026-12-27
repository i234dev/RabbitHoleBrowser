//! Presentation properties: parsing from attributes / CSS and inheritance.

use crate::color::{parse_color, ColorSpec};
use crate::units::{parse_length, parse_number, parse_number_list, Length};
use rabbithole_css::Token;
use rabbithole_style::Length as StrokeLength;
use rabbithole_gfx::{Color, Family, FillRule, LineCap, LineJoin};
use std::sync::Arc;

const LENGTH_CONTEXT: rabbithole_style::values::LengthContext = rabbithole_style::values::LengthContext { zoom: 1.0, font_size: 16.0, root_font_size: 16.0, viewport_w: 0.0, viewport_h: 0.0, ch: 0.5, ex: 0.5, ic: 1.0, lh: 19.2 };

/// `clip-path` of an SVG element.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipRef {
    /// `url(#id)`: a `<clipPath>`.
    Id(String),
    /// A CSS `<basic-shape>` / `<geometry-box>`.
    Css(std::sync::Arc<rabbithole_style::ClipPath>),
}

/// `fill` / `stroke` value.
#[derive(Debug, Clone, PartialEq)]
pub enum PaintSpec {
    None,
    Color(Color),
    CurrentColor,
    /// Resolve currentColor in functional paints only after inheritance.
    Expression(Arc<rabbithole_style::color_model::Spec>),
    ContextFill,
    ContextStroke,
    /// Share the id and fallback across inherited and contextual paints.
    Url(Arc<PaintServer>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PaintServer {
    pub id: Box<str>,
    fallback: Option<Box<PaintSpec>>,
}

impl PaintServer {
    pub fn fallback(&self, current: Color) -> Option<Color> {
        self.fallback.as_ref()?.resolve_color(current)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAnchor {
    Start,
    Middle,
    End,
}

/// `baseline-shift` of text in SVG: the baseline moves up by this much.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BaselineShift {
    Sub,
    Super,
    Px(f32),
}

/// The `dominant-baseline` values that move the text's alignment point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DominantBaseline {
    Auto,
    Alphabetic,
    Central,
    Middle,
    Hanging,
    Mathematical,
    TextTop,
    TextBottom,
}

/// Values that are explicitly specified on one element.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Specified {
    pub fill: Option<PaintSpec>,
    pub fill_color_only: bool,
    pub stroke_color_only: bool,
    pub fill_opacity: Option<f32>,
    pub fill_rule: Option<FillRule>,
    pub clip_rule: Option<FillRule>,
    pub stroke: Option<PaintSpec>,
    pub stroke_width: Option<StrokeLength>,
    pub stroke_opacity: Option<f32>,
    pub stroke_linecap: Option<LineCap>,
    pub stroke_linejoin: Option<LineJoin>,
    pub stroke_miterlimit: Option<f32>,
    pub stroke_dasharray: Option<Vec<StrokeLength>>,
    pub stroke_dashoffset: Option<StrokeLength>,
    pub path_length: Option<f32>,
    pub color: Option<Color>,
    pub opacity: Option<f32>,
    pub font_size: Option<Length>,
    pub font_family: Option<FontFamily>,
    pub font_weight: Option<u16>,
    pub font_italic: Option<bool>,
    pub text_anchor: Option<TextAnchor>,
    pub text_transform: Option<(rabbithole_style::TextTransform, u8)>,
    pub lang: Option<u8>,
    pub dominant_baseline: Option<DominantBaseline>,
    /// `baseline-shift` (not inherited).
    pub baseline_shift: Option<BaselineShift>,
    pub visibility: Option<bool>,
    pub display_none: bool,
    pub paint_order_stroke_first: Option<bool>,
    pub marker_order: u8,
    pub markers: Option<crate::marker::Refs>,
    pub non_scaling_stroke: Option<bool>,
    pub clip_path: Option<ClipRef>,
    pub stop_color: Option<ColorSpec>,
    pub stop_opacity: Option<f32>,
    pub overflow_visible: Option<bool>,
    /// `mask: url(#id)` (the id).
    pub mask: Option<Box<str>>,
    /// `filter` (`Some(empty)`: `none`).
    pub filter: Option<Vec<crate::filter::FilterItem>>,
    pub flood_color: Option<ColorSpec>,
    pub flood_opacity: Option<f32>,
    pub lighting_color: Option<ColorSpec>,
    /// `color-interpolation-filters` is linearRGB (`auto` and sRGB: false).
    pub cif_linear: Option<bool>,
    pub pointer_events: Option<rabbithole_style::PointerEvents>,
}

/// Fully resolved (inherited) properties used while painting.
#[derive(Debug, Clone, PartialEq)]
pub struct Props {
    pub fill: PaintSpec,
    pub fill_opacity: f32,
    pub fill_rule: FillRule,
    pub stroke: PaintSpec,
    pub stroke_width: f32,
    pub stroke_opacity: f32,
    pub stroke_linecap: LineCap,
    pub stroke_linejoin: LineJoin,
    pub stroke_miterlimit: f32,
    pub stroke_dasharray: Vec<StrokeLength>,
    pub stroke_dashoffset: StrokeLength,
    pub path_length: Option<f32>,
    pub color: Color,
    pub font_size: f32,
    pub font_family: FontFamily,
    pub font_weight: u16,
    pub font_italic: bool,
    pub text_anchor: TextAnchor,
    pub text_transform: (rabbithole_style::TextTransform, u8),
    pub lang: u8,
    pub dominant_baseline: DominantBaseline,
    /// The `baseline-shift` of this element and its ancestors added up: how
    /// far its text moves up (a shifted element carries its descendants).
    pub baseline_raise: f32,
    pub visible: bool,
    pub paint_order_stroke_first: bool,
    pub marker_order: u8,
    pub markers: Option<crate::marker::Refs>,
    pub non_scaling_stroke: bool,
    pub pointer_events: rabbithole_style::PointerEvents,
}

impl Default for Props {
    fn default() -> Self {
        Props {
            fill: PaintSpec::Color(Color::BLACK),
            fill_opacity: 1.0,
            fill_rule: FillRule::NonZero,
            stroke: PaintSpec::None,
            stroke_width: 1.0,
            stroke_opacity: 1.0,
            stroke_linecap: LineCap::Butt,
            stroke_linejoin: LineJoin::Miter,
            stroke_miterlimit: 4.0,
            stroke_dasharray: Vec::new(),
            stroke_dashoffset: StrokeLength::ZERO,
            path_length: None,
            color: Color::BLACK,
            font_size: 16.0,
            font_family: FontFamily::default(),
            font_weight: 400,
            font_italic: false,
            text_anchor: TextAnchor::Start,
            text_transform: (rabbithole_style::TextTransform::None, 0),
            lang: 0,
            dominant_baseline: DominantBaseline::Auto,
            baseline_raise: 0.0,
            visible: true,
            paint_order_stroke_first: false,
            marker_order: 2,
            markers: None,
            non_scaling_stroke: false,
            pointer_events: rabbithole_style::PointerEvents::Auto,
        }
    }
}

impl Props {
    /// Child properties: inherited values overridden by `spec`.
    /// `diag` is the viewport diagonal reference for percentage stroke widths.
    pub fn inherit(&self, spec: &Specified, diag: f32) -> Props {
        let mut p = self.clone();
        if let Some(v) = &spec.fill {
            p.fill.replace(v, spec.fill_color_only);
        }
        if let Some(v) = spec.fill_opacity {
            p.fill_opacity = v.clamp(0.0, 1.0);
        }
        if let Some(v) = spec.fill_rule {
            p.fill_rule = v;
        }
        if let Some(v) = &spec.stroke {
            p.stroke.replace(v, spec.stroke_color_only);
        }
        if let Some(v) = spec.stroke_width {
            p.stroke_width = v.resolve_or_zero(diag).max(0.0);
        }
        if let Some(v) = spec.stroke_opacity {
            p.stroke_opacity = v.clamp(0.0, 1.0);
        }
        if let Some(v) = spec.stroke_linecap {
            p.stroke_linecap = v;
        }
        if let Some(v) = spec.stroke_linejoin {
            p.stroke_linejoin = v;
        }
        if let Some(v) = spec.stroke_miterlimit {
            p.stroke_miterlimit = v.max(1.0);
        }
        if let Some(v) = &spec.stroke_dasharray {
            p.stroke_dasharray = v.clone();
        }
        if let Some(v) = spec.stroke_dashoffset {
            p.stroke_dashoffset = v;
        }
        // The dash pattern is inherited, the path's calibration is not.
        p.path_length = spec.path_length;
        if let Some(v) = spec.color {
            p.color = v;
        }
        if let Some(v) = spec.font_size {
            p.font_size = match v {
                Length::Px(px) => px,
                Length::Percent(pc) => self.font_size * pc / 100.0,
            }
            .max(0.0);
        }
        if let Some(v) = &spec.font_family {
            p.font_family = v.clone();
        }
        if let Some(v) = spec.font_weight {
            p.font_weight = v;
        }
        if let Some(v) = spec.font_italic {
            p.font_italic = v;
        }
        if let Some(v) = spec.text_transform {
            p.text_transform = v;
        }
        if let Some(v) = spec.lang {
            p.lang = v;
        }
        if let Some(v) = spec.text_anchor {
            p.text_anchor = v;
        }
        if let Some(v) = spec.dominant_baseline {
            p.dominant_baseline = v;
        }
        if let Some(v) = spec.baseline_shift {
            p.baseline_raise += match v {
                BaselineShift::Sub => -0.25 * p.font_size,
                BaselineShift::Super => 0.35 * p.font_size,
                BaselineShift::Px(px) => px,
            };
        }
        if let Some(v) = spec.visibility {
            p.visible = v;
        }
        if let Some(v) = spec.paint_order_stroke_first {
            p.paint_order_stroke_first = v;
            p.marker_order = spec.marker_order;
        }
        if let Some(refs) = &spec.markers {
            crate::marker::inherit(&mut p.markers, refs);
        }
        if let Some(v) = spec.non_scaling_stroke {
            p.non_scaling_stroke = v;
        }
        if let Some(v) = spec.pointer_events {
            p.pointer_events = v;
        }
        p
    }

    /// A percentage dash is relative to the normalized viewport diagonal.
    /// Keep it unresolved through inheritance into nested viewports.
    pub fn stroke_style(&self, diag: f32) -> rabbithole_gfx::StrokeStyle {
        rabbithole_gfx::StrokeStyle {
            width: self.stroke_width,
            cap: self.stroke_linecap,
            join: self.stroke_linejoin,
            miter_limit: self.stroke_miterlimit,
            dashes: self.stroke_dasharray.iter().map(|l| l.resolve_or_zero(diag).max(0.0)).collect(),
            dash_offset: self.stroke_dashoffset.resolve_or_zero(diag),
            path_length: self.path_length,
        }
    }
}

impl PaintSpec {
    /// Color longhands leave the image layer in place. The color is
    /// visible when the image is absent or the URL cannot be resolved.
    fn replace(&mut self, paint: &PaintSpec, color_only: bool) {
        if color_only {
            if let Self::Url(server) = self {
                Arc::make_mut(server).fallback = Some(Box::new(paint.clone()));
                return;
            }
        }
        self.clone_from(paint);
    }

    fn color(spec: ColorSpec) -> Self {
        match spec {
            ColorSpec::Color(c) => Self::Color(c),
            ColorSpec::CurrentColor => Self::CurrentColor,
        }
    }

    pub(crate) fn resolve_color(&self, current: Color) -> Option<Color> {
        use rabbithole_style::color_model::Abs;
        match self {
            Self::Color(c) => Some(*c),
            Self::CurrentColor => Some(current),
            Self::Expression(spec) => spec.resolve(Some(&Abs::from_gfx(current))).map(|c| c.to_gfx()),
            _ => None,
        }
    }
}

/// A functional paint may be inherited, so resolving its currentColor
/// against the cascade's temporary color would bind it to the wrong node.
fn paint_color(c: &[Token]) -> Option<PaintSpec> {
    if matches!(c.first(), Some(Token::Function(_))) {
        let mut depth = 0usize;
        let mut current = false;
        for token in c {
            match token {
                Token::Function(_) | Token::OpenParen => {
                    depth += 1;
                    // Bound recursive color parsing as for CSS images.
                    if depth > 64 { return None; }
                }
                Token::CloseParen => depth = depth.saturating_sub(1),
                Token::Ident(k) if k.eq_ignore_ascii_case("currentcolor") => current = true,
                _ => {}
            }
        }
        if current {
            let spec = rabbithole_style::color_model::Spec::parse(c)?;
            return Some(PaintSpec::Expression(Arc::new(spec)));
        }
    }
    rabbithole_style::values::parse_color_component(c).map(PaintSpec::color)
}

/// Parse a `fill`/`stroke` value.
pub fn parse_paint(s: &str) -> Option<PaintSpec> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("none") { return Some(PaintSpec::None); }
    if s.eq_ignore_ascii_case("context-fill") { return Some(PaintSpec::ContextFill); }
    if s.eq_ignore_ascii_case("context-stroke") { return Some(PaintSpec::ContextStroke); }
    if !s.contains('(') { return parse_color(s).map(PaintSpec::color); }
    use rabbithole_style::values;
    let tokens = rabbithole_css::Tokenizer::tokenize(s);
    let parts = values::components(&tokens);
    if s.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("url(")) {
        let (url, rest) = parts.split_first()?;
        let url = rabbithole_style::cascade::svg_paint_url(url)?;
        let id = match url.strip_prefix('#') {
            Some(fragment) => crate::percent_decode(fragment).into_owned().into_boxed_str(),
            None => url.into(),
        };
        // A fallback may be a color or none, never a chain of paint servers.
        let fallback = match rest {
            [] => None,
            [c] if values::is_ident(c, "none") => None,
            [c] => Some(Box::new(paint_color(c)?)),
            _ => return None,
        };
        return Some(PaintSpec::Url(Arc::new(PaintServer { id, fallback })));
    }
    let [c] = parts.as_slice() else { return None };
    paint_color(c)
}

/// `flood-color` / `lighting-color`: colours depending on `currentcolor`
/// (e.g. through `color-mix()`) count as `currentcolor` (they taint the
/// primitive).
fn parse_filter_color(v: &str) -> Option<ColorSpec> {
    if v.to_ascii_lowercase().contains("currentcolor") {
        return Some(ColorSpec::CurrentColor);
    }
    parse_color(v)
}

fn set_opacity(slot: &mut Option<f32>, value: &str) {
    // Simple presentation attributes need no tokenization. An invalid
    // declaration must leave the preceding valid value intact.
    let alpha = if value.contains('(') {
        rabbithole_style::values::computed_opacity(&rabbithole_css::Tokenizer::tokenize(value))
    } else if value.eq_ignore_ascii_case("initial") {
        Some(1.0)
    } else if let Some(p) = value.strip_suffix('%') {
        parse_number(p).map(|v| (v / 100.0).clamp(0.0, 1.0))
    } else {
        parse_number(value).map(|v| v.clamp(0.0, 1.0))
    };
    if let Some(a) = alpha {
        *slot = Some(a);
    }
}

/// A `font-family` list and the bundled generic family it falls back to.
#[derive(Debug, Clone, PartialEq)]
pub struct FontFamily {
    pub names: std::sync::Arc<[String]>,
    pub generic: Family,
}

impl Default for FontFamily {
    fn default() -> Self {
        FontFamily { names: std::sync::Arc::from(Vec::new()), generic: Family::Default }
    }
}

impl FontFamily {
    pub fn select(&self, fonts: &rabbithole_gfx::FontContext, weight: u16, italic: bool) -> rabbithole_gfx::FontId {
        if self.names.is_empty() {
            return fonts.select(self.generic, weight, italic);
        }
        // (Family lists are matched once per font context state: charts
        // repeat the same few on every label.)
        type Key = (usize, (u64, u64), std::sync::Arc<[String]>, u8, u16, bool);
        rabbithole_tls::thread_local! {
            static CACHE: std::cell::RefCell<std::collections::HashMap<Key, rabbithole_gfx::FontId>> = std::cell::RefCell::new(std::collections::HashMap::new());
        }
        let generic = match self.generic {
            Family::Sans => 0,
            Family::Serif => 1,
            Family::Mono => 2,
            Family::System => 3,
            Family::Default => 4,
        };
        let key: Key = (fonts as *const _ as usize, fonts.selection_generation(), self.names.clone(), generic, weight, italic);
        if let Some(id) = CACHE.with(|c| c.borrow().get(&key).copied()) {
            return id;
        }
        let id = fonts.select_family(&self.names, self.generic, weight, italic);
        CACHE.with(|c| {
            let mut c = c.borrow_mut();
            if c.len() > 1024 {
                c.clear();
            }
            c.insert(key, id);
        });
        id
    }
}

fn parse_font_family(s: &str) -> FontFamily {
    let names: Vec<String> = s.split(',').map(|f| f.trim().to_string()).filter(|f| !f.is_empty()).collect();
    FontFamily { names: std::sync::Arc::from(names), generic: generic_family(s) }
}

fn generic_family(s: &str) -> Family {
    for fam in s.split(',') {
        let f = fam.trim().trim_matches(|c| c == '"' || c == '\'').to_ascii_lowercase();
        if f.is_empty() {
            continue;
        }
        if f == "monospace" || f.contains("mono") || f.contains("courier") || f.contains("consolas") || f.contains("menlo") {
            return Family::Mono;
        }
        if f == "serif" || f.contains("times") || f.contains("georgia") || f.contains("garamond") {
            return Family::Serif;
        }
        if f == "sans-serif" || f.contains("sans") || f.contains("arial") || f.contains("helvetica") || f.contains("roboto") || f == "system-ui" {
            return Family::Sans;
        }
    }
    Family::Default
}

fn parse_weight(s: &str) -> Option<u16> {
    match s.trim().to_ascii_lowercase().as_str() {
        "normal" => Some(400),
        "bold" => Some(700),
        "bolder" => Some(700),
        "lighter" => Some(300),
        other => parse_number(other).map(|v| (v.clamp(1.0, 1000.0)) as u16),
    }
}

impl Specified {
    pub fn set_paint(&mut self, fill: bool, value: &PaintSpec, color_only: bool) {
        let (slot, partial) = if fill {
            (&mut self.fill, &mut self.fill_color_only)
        } else {
            (&mut self.stroke, &mut self.stroke_color_only)
        };
        if let Some(previous) = slot {
            previous.replace(value, color_only);
            *partial &= color_only;
        } else {
            *slot = Some(value.clone());
            *partial = color_only;
        }
    }

    /// Apply one property (lower-cased name) with a string value.
    pub fn apply(&mut self, name: &str, value: &str) {
        let v = value.trim();
        if rabbithole_style::cascade::svg_marker_property(name) {
            return crate::marker::set(&mut self.markers, name, v);
        }
        if v.is_empty() || v.eq_ignore_ascii_case("inherit") {
            return;
        }
        match name {
            "fill" | "stroke" => {
                if let Some(paint) = parse_paint(v) {
                    self.set_paint(name == "fill", &paint, false);
                }
            }
            "fill-color" | "stroke-color" => {
                let fill = name == "fill-color";
                let paint = if v.eq_ignore_ascii_case("initial") {
                    PaintSpec::Color(if fill { Color::BLACK } else { Color::TRANSPARENT })
                } else {
                    let Some(c @ (PaintSpec::Color(_) | PaintSpec::CurrentColor | PaintSpec::Expression(_))) = parse_paint(v) else { return };
                    c
                };
                self.set_paint(fill, &paint, true);
            }
            "fill-opacity" => set_opacity(&mut self.fill_opacity, v),
            "fill-rule" | "clip-rule" => {
                let slot = if name == "fill-rule" { &mut self.fill_rule } else { &mut self.clip_rule };
                *slot = match v.to_ascii_lowercase().as_str() {
                    "evenodd" => Some(FillRule::EvenOdd),
                    "nonzero" => Some(FillRule::NonZero),
                    _ => None,
                }
            }
            // Keep simple presentation attributes on the numeric fast path.
            "stroke-width" if !v.contains('(') => self.stroke_width = parse_length(v).map(|l| match l {
                Length::Px(px) => StrokeLength::Px(px),
                Length::Percent(p) => StrokeLength::Percent(p),
            }),
            "stroke-opacity" => set_opacity(&mut self.stroke_opacity, v),
            "stroke-linecap" => {
                self.stroke_linecap = match v.to_ascii_lowercase().as_str() {
                    "butt" => Some(LineCap::Butt),
                    "round" => Some(LineCap::Round),
                    "square" => Some(LineCap::Square),
                    _ => None,
                }
            }
            "stroke-linejoin" => {
                self.stroke_linejoin = match v.to_ascii_lowercase().as_str() {
                    "miter" | "miter-clip" | "arcs" => Some(LineJoin::Miter),
                    "round" => Some(LineJoin::Round),
                    "bevel" => Some(LineJoin::Bevel),
                    _ => None,
                }
            }
            "stroke-miterlimit" => self.stroke_miterlimit = parse_number(v),
            "path-length" if matches!(v, "initial" | "unset") => self.path_length = None,
            "stroke-width" | "stroke-dasharray" | "stroke-dashoffset" | "path-length" => {
                let tokens = rabbithole_css::Tokenizer::tokenize(v);
                if let Some(mut lengths) = rabbithole_style::cascade::svg_stroke_lengths(name, &tokens, &LENGTH_CONTEXT) {
                    match name {
                        "stroke-width" => self.stroke_width = lengths.pop(),
                        "stroke-dasharray" => self.stroke_dasharray = Some(lengths),
                        "path-length" => self.path_length = lengths.pop().map(|l| l.resolve_or_zero(0.0)),
                        _ => self.stroke_dashoffset = lengths.pop(),
                    }
                }
            }
            "color" => {
                if let Some(ColorSpec::Color(c)) = parse_color(v) {
                    self.color = Some(c);
                }
            }
            "opacity" => set_opacity(&mut self.opacity, v),
            "font-size" => {
                self.font_size = match v.to_ascii_lowercase().as_str() {
                    "xx-small" => Some(Length::Px(9.0)),
                    "x-small" => Some(Length::Px(10.0)),
                    "small" => Some(Length::Px(13.0)),
                    "medium" => Some(Length::Px(16.0)),
                    "large" => Some(Length::Px(18.0)),
                    "x-large" => Some(Length::Px(24.0)),
                    "xx-large" => Some(Length::Px(32.0)),
                    _ => parse_length(v),
                }
            }
            "font-family" => self.font_family = Some(parse_font_family(v)),
            "font-weight" => self.font_weight = parse_weight(v),
            "font-style" => {
                self.font_italic = match v.to_ascii_lowercase().as_str() {
                    "italic" | "oblique" => Some(true),
                    "normal" => Some(false),
                    _ => None,
                }
            }
            "font" => {
                // Very small `font` shorthand: pick size and family.
                for tok in v.split_whitespace() {
                    if let Some(l) = parse_length(tok.split('/').next().unwrap_or(tok)) {
                        if tok.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
                            self.font_size = Some(l);
                        }
                    }
                    if tok.eq_ignore_ascii_case("bold") {
                        self.font_weight = Some(700);
                    }
                    if tok.eq_ignore_ascii_case("italic") {
                        self.font_italic = Some(true);
                    }
                }
                if let Some(idx) = v.rfind(|c: char| c.is_ascii_digit()) {
                    let fam = v[idx + 1..].trim_start_matches(|c: char| c.is_alphanumeric() || c == '%' || c == '/' || c == '.');
                    if !fam.trim().is_empty() {
                        self.font_family = Some(parse_font_family(fam));
                    }
                }
            }
            "dominant-baseline" => {
                self.dominant_baseline = match v.to_ascii_lowercase().as_str() {
                    "auto" => Some(DominantBaseline::Auto),
                    "alphabetic" | "ideographic" => Some(DominantBaseline::Alphabetic),
                    "central" => Some(DominantBaseline::Central),
                    "middle" => Some(DominantBaseline::Middle),
                    "hanging" => Some(DominantBaseline::Hanging),
                    "mathematical" => Some(DominantBaseline::Mathematical),
                    "text-top" | "text-before-edge" => Some(DominantBaseline::TextTop),
                    "text-bottom" | "text-after-edge" => Some(DominantBaseline::TextBottom),
                    _ => None,
                }
            }
            "baseline-shift" => {
                self.baseline_shift = match v.trim().to_ascii_lowercase().as_str() {
                    "sub" => Some(BaselineShift::Sub),
                    "super" => Some(BaselineShift::Super),
                    "baseline" => Some(BaselineShift::Px(0.0)),
                    t => match parse_length(t) {
                        Some(Length::Px(px)) => Some(BaselineShift::Px(px)),
                        _ => None,
                    },
                }
            }
            "text-transform" => {
                let tokens = rabbithole_css::Tokenizer::tokenize(v);
                let comps = rabbithole_style::values::components(&tokens);
                if let Some(value) = rabbithole_style::text_transform::parse(&comps) {
                    self.text_transform = Some(value);
                }
            }
            "text-anchor" => {
                self.text_anchor = match v.to_ascii_lowercase().as_str() {
                    "start" => Some(TextAnchor::Start),
                    "middle" => Some(TextAnchor::Middle),
                    "end" => Some(TextAnchor::End),
                    _ => None,
                }
            }
            "visibility" => {
                self.visibility = match v.to_ascii_lowercase().as_str() {
                    "hidden" | "collapse" => Some(false),
                    "visible" => Some(true),
                    _ => None,
                }
            }
            "display" => self.display_none = v.eq_ignore_ascii_case("none"),
            "pointer-events" => {
                if let Some(pe) = rabbithole_style::PointerEvents::parse(v.trim()) {
                    self.pointer_events = Some(pe);
                }
            }
            "paint-order" => {
                if v.eq_ignore_ascii_case("initial") {
                    self.paint_order_stroke_first = Some(false);
                    self.marker_order = 2;
                } else if let Some((order, first)) = rabbithole_style::cascade::svg_paint_order(&rabbithole_css::Tokenizer::tokenize(v)) {
                    self.paint_order_stroke_first = Some(first);
                    self.marker_order = order.split_whitespace().position(|v| v == "markers").unwrap_or(2) as u8;
                }
            }
            "vector-effect" => self.non_scaling_stroke = Some(v.eq_ignore_ascii_case("non-scaling-stroke")),
            "clip-path" => {
                let l = v.trim().to_ascii_lowercase();
                if l.starts_with("url(") {
                    // Ids are case-sensitive.
                    let rest = &v.trim()[4..];
                    if let Some(close) = rest.find(')') {
                        let id = rest[..close].trim().trim_matches(|c| c == '"' || c == '\'').trim_start_matches('#');
                        self.clip_path = Some(ClipRef::Id(id.to_string()));
                    }
                } else if l == "none" {
                    self.clip_path = None;
                } else {
                    let toks = rabbithole_css::Tokenizer::tokenize(v);
                    let comps = rabbithole_style::values::components(&toks);
                    let ctx = LENGTH_CONTEXT;
                    if let Some(Some(cp)) = rabbithole_style::props::clip_path::parse_clip_path(&comps, &ctx) {
                        self.clip_path = Some(ClipRef::Css(std::sync::Arc::new(cp)));
                    }
                }
            }
            "mask" => {
                let t = v.trim();
                if t.eq_ignore_ascii_case("none") {
                    self.mask = None;
                } else if let Some(rest) = t.strip_prefix("url(").or_else(|| t.strip_prefix("URL(")) {
                    if let Some(close) = rest.find(')') {
                        let id = rest[..close].trim().trim_matches(|c| c == '"' || c == '\'');
                        if let Some((_, frag)) = id.rsplit_once('#') {
                            self.mask = Some(frag.into());
                        }
                    }
                }
            }
            "filter" => {
                if let Some(f) = crate::filter::parse_filter_value(v) {
                    self.filter = Some(f);
                }
            }
            "flood-color" => {
                if let Some(c) = parse_filter_color(v) {
                    self.flood_color = Some(c);
                }
            }
            "flood-opacity" => set_opacity(&mut self.flood_opacity, v),
            "lighting-color" => {
                if let Some(c) = parse_filter_color(v) {
                    self.lighting_color = Some(c);
                }
            }
            "color-interpolation-filters" => match v.trim().to_ascii_lowercase().as_str() {
                "linearrgb" => self.cif_linear = Some(true),
                "srgb" | "auto" => self.cif_linear = Some(false),
                _ => {}
            },
            "stop-color" => self.stop_color = parse_color(v),
            "stop-opacity" => set_opacity(&mut self.stop_opacity, v),
            "overflow" => self.overflow_visible = Some(matches!(v.to_ascii_lowercase().as_str(), "visible" | "auto")),
            _ => {}
        }
    }
}

/// Presentation attributes we understand (lower-case, as the HTML parser
/// lower-cases attribute names).
pub const PRESENTATION_ATTRS: &[&str] = &[
    "fill", "fill-color", "fill-opacity", "fill-rule", "stroke", "stroke-color", "stroke-width", "stroke-opacity", "stroke-linecap",
    "stroke-linejoin", "stroke-miterlimit", "stroke-dasharray", "stroke-dashoffset", "color", "opacity",
    "font-size", "font-family", "font-weight", "font-style", "text-anchor", "dominant-baseline", "baseline-shift", "visibility", "display",
    "paint-order", "vector-effect", "clip-path", "stop-color", "stop-opacity", "overflow", "clip-rule", "filter", "mask",
    "flood-color", "flood-opacity", "lighting-color", "color-interpolation-filters", "pointer-events", "path-length", "d", "marker-start", "marker-mid", "marker-end",
];

/// Serialize CSS tokens back to text (so declaration values can reuse the
/// string parsers above).
pub fn tokens_to_string(tokens: &[Token]) -> String {
    let mut out = String::new();
    for t in tokens {
        match t {
            Token::Ident(s) => out.push_str(s),
            Token::Function(f) => {
                out.push_str(f);
                out.push('(');
            }
            Token::AtKeyword(a) => {
                out.push('@');
                out.push_str(a);
            }
            Token::Hash(h) | Token::HashUnrestricted(h) => {
                out.push('#');
                out.push_str(h);
            }
            Token::String(s) => {
                out.push('"');
                out.push_str(s);
                out.push('"');
            }
            Token::Url(u) => {
                out.push_str("url(");
                out.push_str(u);
                out.push(')');
            }
            Token::Number(n, _) if *n == 0.0 => out.push('0'),
            Token::Number(n, _) => out.push_str(&n.to_string()),
            Token::Percentage(p) => {
                out.push_str(&fmt_num(*p));
                out.push('%');
            }
            Token::Dimension(n, u) => {
                out.push_str(&fmt_num(*n));
                out.push_str(u);
            }
            Token::Whitespace => out.push(' '),
            Token::Colon => out.push(':'),
            Token::Semicolon => out.push(';'),
            Token::Comma => out.push(','),
            Token::OpenBracket => out.push('['),
            Token::CloseBracket => out.push(']'),
            Token::OpenParen => out.push('('),
            Token::CloseParen => out.push(')'),
            Token::OpenBrace => out.push('{'),
            Token::CloseBrace => out.push('}'),
            Token::Delim(c) => out.push(*c),
            Token::BadString | Token::BadUrl | Token::Cdo | Token::Cdc => {}
        }
    }
    out
}

fn fmt_num(n: f32) -> String {
    if n.fract() == 0.0 && n.abs() < 1e9 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// Parse the `points` attribute of polyline/polygon.
pub fn parse_points(s: &str) -> Vec<(f32, f32)> {
    let n = parse_number_list(s);
    n.chunks_exact(2).map(|c| (c[0], c[1])).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paint_and_props() {
        assert_eq!(parse_paint("none"), Some(PaintSpec::None));
        let Some(PaintSpec::Url(url)) = parse_paint("url(#g) red") else { panic!() };
        assert_eq!(url.id.as_ref(), "g");
        assert_eq!(url.fallback(Color::BLACK), Some(Color::rgb(255, 0, 0)));
        let Some(PaintSpec::Url(url)) = parse_paint("url(#coloredBoxes)") else { panic!() };
        assert_eq!(url.id.as_ref(), "coloredBoxes");
        assert_eq!(url.fallback(Color::BLACK), None);
        let Some(PaintSpec::Url(url)) = parse_paint("url(#unknown) currentColor") else { panic!() };
        assert_eq!(url.fallback(Color::WHITE), Some(Color::WHITE));
        assert!(parse_paint("url(#g) url(#nested)").is_none());
        assert_eq!(parse_paint("currentColor"), Some(PaintSpec::CurrentColor));
        let mut s = Specified::default();
        s.apply("stroke-width", "2.5");
        s.apply("stroke-dasharray", "4 2");
        s.apply("fill-rule", "evenodd");
        s.apply("font-weight", "bold");
        s.apply("display", "none");
        let p = Props::default().inherit(&s, 100.0);
        assert_eq!(p.stroke_width, 2.5);
        assert_eq!(p.stroke_style(100.0).dashes, vec![4.0, 2.0]);
        assert_eq!(p.fill_rule, FillRule::EvenOdd);
        assert_eq!(p.font_weight, 700);
        assert!(s.display_none);
    }

    #[test]
    fn token_round_trip() {
        let toks = rabbithole_css::Tokenizer::tokenize("url(#grad) rgb(1, 2, 3) 50% 2px");
        assert_eq!(tokens_to_string(&toks), "url(#grad) rgb(1, 2, 3) 50% 2px");
    }
}
