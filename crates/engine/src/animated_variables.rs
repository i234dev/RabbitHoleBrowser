//! Typed custom properties share the timing, composition and cancellation
//! paths of other longhands. CSS Properties and Values 1 §2.5 matches
//! repeated values item by item, without repeating a shorter list.
use super::{add_lp, interpolate_colors, lerp_lp, Color, ComputedStyle, Length, Page, Prop, ScriptKeyframe, TransformOp, Val};
use rabbithole_dom::NodeId;
use rabbithole_css::{Declaration, Token, Tokenizer};
use rabbithole_style::{registered::{self, Registration}, values::{self, ColorValue, LengthContext}};
use std::{hash::{Hash, Hasher}, rc::Rc};

#[derive(Debug)]
pub(super) struct Property {
    pub(super) name: Rc<str>,
    /// `None`: not registered. Such a property animates discretely, and its
    /// values are plain tokens which the cascade of the sampled style
    /// resolves (CSS Variables 1 §2).
    registration: Option<Registration>,
}

// A changed registration does not change the identity of the property.
impl PartialEq for Property {
    fn eq(&self, other: &Self) -> bool { self.name == other.name }
}
impl Eq for Property {}
impl Hash for Property {
    fn hash<H: Hasher>(&self, state: &mut H) { self.name.hash(state); }
}

pub(super) fn key(name: &str, registration: &Registration) -> Prop {
    Prop::Custom(Rc::new(Property { name: name.into(), registration: Some(registration.clone()) }))
}

pub(super) fn unregistered(name: &str) -> Prop {
    Prop::Custom(Rc::new(Property { name: name.into(), registration: None }))
}

pub(super) fn is_registered(prop: &Prop) -> bool {
    matches!(prop, Prop::Custom(p) if p.registration.is_some())
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Unit {
    Number,
    Integer,
    Percentage,
    Deg,
    Seconds,
    Dppx,
    Px,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Item {
    Scalar(f64, Unit),
    Position(Length),
    Color(Color),
    /// Premultiplied channels of an accumulated or added color, kept
    /// unclamped until serialization (CSS Values 4 §addition: the sum of
    /// iterations can leave the gamut and a later interpolation uses it).
    Sum([f32; 4]),
}

/// A single transform function must still be a single function after
/// composition. A space-separated list uses transform's list addition. A
/// comma-separated list first pairs its items without padding that list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Form { Function, List, Comma }

#[derive(Debug, PartialEq)]
pub(super) struct TransformSequence {
    ops: Vec<TransformOp>,
    names: Vec<String>,
}

impl TransformSequence {
    fn parse(tokens: &[Token], ctx: &LengthContext) -> Option<Self> {
        let parts = values::components(tokens);
        let ops = rabbithole_style::props::effects::parse_transform(&parts, ctx, false)?;
        let names = parts.iter().map(|p| match p.first()? {
            Token::Function(n) => Some(n.to_ascii_lowercase()),
            _ => None,
        }).collect::<Option<_>>()?;
        Some(Self { ops, names })
    }

    fn compose(&self, other: &Self, form: Form, t: Option<f32>, accumulate: bool) -> Option<Self> {
        if t.is_none() && form == Form::List && !accumulate {
            let ops = self.ops.iter().chain(&other.ops).cloned().collect();
            let names = self.names.iter().chain(&other.names).cloned().collect();
            return Some(Self { ops, names });
        }
        let ops = if let Some(t) = t {
            super::lerp_transforms(&self.ops, &other.ops, t)?
        } else {
            let (a, b) = (Val::T(self.ops.clone()), Val::T(other.ops.clone()));
            let Val::T(ops) = super::accumulate_values(&a, &b) else { return None };
            if form != Form::List && ops.len() != 1 { return None; }
            ops
        };
        // Keep authored axes when both functions agree or one side was
        // padded by its identity. A matrix result has no axis hint.
        let names = (0..ops.len()).map(|i| match (self.names.get(i), other.names.get(i)) {
            (Some(a), Some(b)) if a == b => a.clone(),
            (Some(a), None) | (None, Some(a)) => a.clone(),
            _ => String::new(),
        }).collect();
        Some(Self { ops, names })
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Value {
    Transforms(Form, Vec<TransformSequence>),
    List(Option<char>, Vec<Item>),
    Discrete(Rc<[Token]>),
    /// What an unregistered property has without this effect (an implicit
    /// keyframe): the style does not keep it, the cascade does.
    Underlying,
}

fn item(name: &str, value: &[Token], ctx: &LengthContext, current: Color) -> Option<Item> {
    let dimension = |unit| match value {
        [Token::Dimension(n, _)] => Some(Item::Scalar(f64::from(*n), unit)),
        _ => None,
    };
    match (name, value) {
        ("number", [Token::Number(n, _)]) => Some(Item::Scalar(*n, Unit::Number)),
        ("integer", [Token::Number(n, _)]) => Some(Item::Scalar(*n, Unit::Integer)),
        ("angle", _) => dimension(Unit::Deg),
        ("time", _) => dimension(Unit::Seconds),
        ("resolution", _) => dimension(Unit::Dppx),
        ("length", _) => dimension(Unit::Px),
        ("length-percentage", _) => match values::parse_length(value)?.resolve(ctx) {
            l @ (Length::Px(_) | Length::Percent(_) | Length::Calc(_, _)) => Some(Item::Position(l)),
            _ => None,
        },
        ("percentage", [Token::Percentage(n)]) => Some(Item::Scalar(f64::from(*n), Unit::Percentage)),
        ("color", _) => Some(Item::Color(match values::parse_color(value)? {
            ColorValue::Color(c) => c,
            ColorValue::CurrentColor => current,
        })),
        _ => None,
    }
}

fn typed(reg: &Registration, tokens: &[Token], ctx: &LengthContext, current: Color) -> Val {
    let list = registered::animation_items(&reg.syntax, tokens).and_then(|(name, separator, parts)| {
        if name == "transform-list" || name == "transform-function" {
            let form = match separator {
                Some('#') => Form::Comma,
                None if name == "transform-function" => Form::Function,
                _ => Form::List,
            };
            let groups = if form == Form::Comma {
                parts.into_iter().map(|t| TransformSequence::parse(t, ctx)).collect::<Option<_>>()?
            } else {
                vec![TransformSequence::parse(tokens, ctx)?]
            };
            return Some(Value::Transforms(form, groups));
        }
        let items = parts.into_iter().map(|t| item(name, t, ctx, current)).collect::<Option<Vec<_>>>()?;
        Some(Value::List(separator, items))
    });
    Val::Custom(Rc::new(list.unwrap_or_else(|| Value::Discrete(Rc::from(tokens)))))
}

pub(super) fn get(style: &ComputedStyle, key: &Property) -> Val {
    let Some(reg) = &key.registration else {
        return Val::Custom(Rc::new(style.registered_value(&key.name).map_or(Value::Underlying, |v| Value::Discrete(v.into()))));
    };
    let tokens = style.registered_value(&key.name).or(reg.initial.as_deref()).unwrap_or_default();
    typed(reg, tokens, &registered::context(style, style.unzoomed_font_size(), (0.0, 0.0)), style.color)
}

fn emit(out: &mut Vec<Token>, item: Item) {
    match item {
        Item::Scalar(n, u) => out.push(match u {
            Unit::Number => Token::computed_number(n),
            Unit::Integer => Token::computed_number((n + 0.5).floor()),
            Unit::Percentage => Token::Percentage(n as f32),
            Unit::Deg => Token::Dimension(n as f32, "deg".into()),
            Unit::Seconds => Token::Dimension(n as f32, "s".into()),
            Unit::Dppx => Token::Dimension(n as f32, "dppx".into()),
            Unit::Px => Token::Dimension(n as f32, "px".into()),
        }),
        Item::Position(Length::Px(v)) => out.push(Token::Dimension(v, "px".into())),
        Item::Position(Length::Percent(p)) => out.push(Token::Percentage(p)),
        Item::Position(Length::Calc(v, p)) => {
            let sign = if v < 0.0 { "-" } else { "+" };
            out.extend(Tokenizer::tokenize(&format!("calc({p}% {sign} {}px)", v.abs())));
        }
        Item::Position(_) => {}
        Item::Sum(c) => emit(out, Item::Color(super::clamp_sum(c))),
        Item::Color(c) => {
            let css = if c.a == 255 {
                format!("rgb({}, {}, {})", c.r, c.g, c.b)
            } else {
                let alpha = (f32::from(c.a) / 255.0 * 1000.0).round() / 1000.0;
                format!("rgba({}, {}, {}, {alpha})", c.r, c.g, c.b)
            };
            out.extend(Tokenizer::tokenize(&css));
        }
    }
}

fn tokens(value: &Value) -> Rc<[Token]> {
    match value {
        Value::Discrete(tokens) => tokens.clone(),
        Value::Underlying => Rc::from([]),
        Value::Transforms(_, groups) => {
            let css = groups.iter().map(|g| rabbithole_script::transform_functions(&g.ops, &g.names, 1.0))
                .collect::<Vec<_>>().join(", ");
            Tokenizer::tokenize(&css).into()
        }
        Value::List(separator, items) => {
            let mut out = Vec::new();
            for (i, &item) in items.iter().enumerate() {
                if i != 0 {
                    if *separator == Some('#') { out.push(Token::Comma); }
                    out.push(Token::Whitespace);
                }
                emit(&mut out, item);
            }
            Rc::from(out)
        }
    }
}

pub(super) fn set(style: &mut ComputedStyle, key: &Property, value: &Value) {
    if *value != Value::Underlying {
        style.set_registered_value(key.name.clone(), tokens(value));
    }
}

pub(super) fn serialize(value: &Value) -> String {
    rabbithole_script::tokens_text(&tokens(value))
}

pub(super) fn underlying_css(page: &Page, node: NodeId, style: &ComputedStyle, key: &Property) -> String {
    let Some(reg) = &key.registration else {
        let value = page.incr.style_engine().and_then(|s| s.custom_property(node, &key.name));
        return rabbithole_script::tokens_text(&value.unwrap_or_default());
    };
    let tokens = style.registered_value(&key.name).or(reg.initial.as_deref()).unwrap_or_default();
    rabbithole_script::tokens_text(tokens)
}

fn color_value(item: Item) -> Val {
    match item {
        Item::Color(c) => Val::C(c),
        Item::Sum(c) => Val::Csum(c),
        _ => Val::C(Color::TRANSPARENT),
    }
}

fn combine(a: &Value, b: &Value, t: Option<f32>, accumulate: bool) -> Option<Val> {
    if let (Value::Transforms(form, a), Value::Transforms(other, b)) = (a, b) {
        if form != other || a.len() != b.len() { return None; }
        let groups = a.iter().zip(b).map(|(x, y)| x.compose(y, *form, t, accumulate)).collect::<Option<_>>()?;
        return Some(Val::Custom(Rc::new(Value::Transforms(*form, groups))));
    }
    let (Value::List(sep, x), Value::List(other, y)) = (a, b) else { return None };
    if sep != other || x.len() != y.len() { return None; }
    let mut out = Vec::with_capacity(x.len());
    for (&a, &b) in x.iter().zip(y) {
        out.push(match (a, b) {
            (Item::Scalar(a, u), Item::Scalar(b, v)) if u == v =>
                Item::Scalar(t.map_or(a + b, |t| a + (b - a) * f64::from(t)), u),
            (Item::Position(a), Item::Position(b)) => Item::Position(match t {
                Some(t) => lerp_lp(&a, &b, t)?,
                None => add_lp(a, b)?,
            }),
            (Item::Color(_) | Item::Sum(_), Item::Color(_) | Item::Sum(_)) => {
                let (x, y) = (color_value(a), color_value(b));
                let value = match t {
                    Some(t) if matches!(x, Val::Csum(_)) || matches!(y, Val::Csum(_)) => super::interpolate(&x, &y, t),
                    Some(t) => interpolate_colors(&x, &y, t),
                    None => super::add_values(&x, &y),
                };
                match value {
                    Val::C(c) => Item::Color(c),
                    Val::Cw(c) => Item::Color(c.to_gfx()),
                    Val::Csum(c) => Item::Sum(c),
                    _ => return None,
                }
            }
            _ => return None,
        });
    }
    Some(Val::Custom(Rc::new(Value::List(*sep, out))))
}

pub(super) fn interpolate(a: &Value, b: &Value, t: f32) -> Option<Val> {
    combine(a, b, Some(t), false)
}

pub(super) fn add(a: &Value, b: &Value, accumulate: bool) -> Option<Val> {
    combine(a, b, None, accumulate)
}

pub(super) fn append_frames(
    page: &Page, style: &ComputedStyle, parent: &ComputedStyle, decls: &[Declaration],
    root_fs: f32, viewport: (f32, f32), out: &mut Vec<(Prop, Val)>,
) {
    let Some(engine) = page.incr.style_engine() else { return };
    for d in decls.iter().rev().filter(|d| d.name.starts_with("--") && !d.important) {
        if out.iter().any(|(p, _)| p.name() == d.name) { continue; }
        let Some(reg) = engine.registrations().get(&d.name) else {
            out.push((unregistered(&d.name), Val::Custom(Rc::new(untyped(&d.value)))));
            continue;
        };
        let ctx = registered::context(style, root_fs, viewport);
        // A value invalid at computed-value time (an unresolved var(), a
        // mismatch) is a discrete value of its own: it never interpolates
        // and does not become an additive base for later effects.
        let wide = css_wide_value(reg, &d.name, &d.value, parent);
        match wide.or_else(|| registered::compute(&reg.syntax, &d.value, &ctx)) {
            Some(tokens) => out.push((key(&d.name, reg), typed(reg, &tokens, &ctx, style.color))),
            None => out.push((key(&d.name, reg), Val::Custom(Rc::new(Value::Discrete(Rc::from(d.value.as_slice())))))),
        }
    }
}

/// A keyframe value of an unregistered property. Only the keywords that
/// remove the animation's own value differ from what the cascade does.
fn untyped(value: &[Token]) -> Value {
    let value = rabbithole_css::function::trim(value);
    match value {
        [Token::Ident(k)] if k.eq_ignore_ascii_case("revert") || k.eq_ignore_ascii_case("revert-layer") => Value::Underlying,
        _ => Value::Discrete(value.into()),
    }
}

/// The computed value of a CSS-wide keyword in a keyframe (CSS Animations 1
/// §3, CSS Properties and Values 1 §2.4): `inherit` takes the parent's value,
/// `unset` does so only for an inheriting property, and otherwise the value
/// is the registered initial one.
fn css_wide_value(reg: &Registration, name: &str, value: &[Token], parent: &ComputedStyle) -> Option<Vec<Token>> {
    let parts = values::components(value);
    let [keyword] = parts.as_slice() else { return None };
    let inherit = match values::ident(keyword)?.as_str() {
        "inherit" => true,
        "initial" => false,
        "unset" => reg.inherits,
        _ => return None,
    };
    let inherited = inherit.then(|| parent.registered_value(name)).flatten();
    inherited.or(reg.initial.as_deref()).map(<[Token]>::to_vec)
}

fn references_var(tokens: &[Token]) -> bool {
    tokens.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var")))
}

/// Does a script effect still carry a keyframe value that refers to
/// another property with `var()`? Its value depends on what other
/// animations produce, so it is only known once they are applied.
pub(super) fn has_deferred(frames: &[ScriptKeyframe]) -> bool {
    frames.iter().any(|f| f.values.iter().any(|(p, v)| matches!((p, v), (Prop::Custom(key), Val::Custom(c)) if key.registration.is_some() && matches!(&**c, Value::Discrete(t) if references_var(t)))))
}

/// The frames with `var()` references substituted from `style`'s own
/// registered values (the result of the animations applied so far), then
/// the registered initial values and the element's custom properties.
pub(super) fn resolve_deferred(
    page: &Page, node: NodeId, style: &ComputedStyle, frames: &[ScriptKeyframe], root_fs: f32, viewport: (f32, f32),
) -> Vec<ScriptKeyframe> {
    let Some(engine) = page.incr.style_engine() else { return Vec::new() };
    let ctx = registered::context(style, root_fs, viewport);
    let lookup = |name: &str| -> Option<Rc<[Token]>> {
        if let Some(v) = style.registered_value(name) { return Some(Rc::from(v)); }
        engine.registrations().get(name).and_then(|r| r.initial.clone())
    };
    frames.iter().map(|f| ScriptKeyframe {
        offset: f.offset,
        easing: f.easing.clone(),
        composite: f.composite,
        values: f.values.iter().map(|(p, v)| {
            let resolved = match (p, v) {
                (Prop::Custom(key), Val::Custom(c)) => match &**c {
                    Value::Discrete(t) if references_var(t) => key.registration.as_ref().and_then(|reg| {
                        engine.substitute_vars_with(node, t, &lookup)
                            .and_then(|sub| registered::compute(&reg.syntax, &sub, &ctx))
                            .map(|tokens| typed(reg, &tokens, &ctx, style.color))
                    }),
                    _ => None,
                },
                _ => None,
            };
            (p.clone(), resolved.unwrap_or_else(|| v.clone()))
        }).collect(),
    }).collect()
}
