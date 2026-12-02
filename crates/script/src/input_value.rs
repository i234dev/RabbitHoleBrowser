//! The `<input>` element's value: the states of the `type` attribute, the
//! value sanitization algorithms, the date and time microsyntaxes and the
//! conversions between strings and numbers that `valueAsNumber`,
//! `valueAsDate`, `stepUp()` and `stepDown()` use (HTML §4.10.5).

use crate::host::{with_doc, NodeRef};

/// The `value` IDL attribute's mode for an input type.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ValueMode {
    Value,
    Default,
    DefaultOn,
    Filename,
}

/// The type attribute's state keyword (invalid and missing: `text`).
pub(crate) fn input_type_keyword(raw: Option<&str>) -> &'static str {
    let raw = raw.unwrap_or("");
    crate::reflect::INPUT_TYPES.iter().find(|k| k.eq_ignore_ascii_case(raw)).copied().unwrap_or("text")
}

pub(crate) fn value_mode(ty: &str) -> ValueMode {
    match ty {
        "hidden" | "submit" | "image" | "reset" | "button" => ValueMode::Default,
        "checkbox" | "radio" => ValueMode::DefaultOn,
        "file" => ValueMode::Filename,
        _ => ValueMode::Value,
    }
}

fn is_ascii_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r')
}

fn strip_newlines(s: &str) -> String {
    s.chars().filter(|&c| c != '\n' && c != '\r').collect()
}

/// The value sanitization algorithm of `ty`. `attr` reads the element's
/// content attributes (`min`, `max`, `step`, `multiple`, `value`).
pub(crate) fn sanitize(ty: &str, value: &str, attr: &dyn Fn(&str) -> Option<String>) -> String {
    match ty {
        "text" | "search" | "tel" | "password" => {
            if value.contains(['\n', '\r']) { strip_newlines(value) } else { value.to_string() }
        }
        "url" => strip_newlines(value).trim_matches(is_ascii_ws).to_string(),
        "email" => {
            if attr("multiple").is_some() {
                value.split(',').map(|v| v.trim_matches(is_ascii_ws)).collect::<Vec<_>>().join(",")
            } else {
                strip_newlines(value).trim_matches(is_ascii_ws).to_string()
            }
        }
        "number" => if is_valid_float(value) { value.to_string() } else { String::new() },
        "range" => sanitize_range(value, attr),
        "date" => if parse_date(value).is_some() { value.to_string() } else { String::new() },
        "month" => if parse_month(value).is_some() { value.to_string() } else { String::new() },
        "week" => if parse_week(value).is_some() { value.to_string() } else { String::new() },
        "time" => if parse_time(value).is_some() { value.to_string() } else { String::new() },
        "datetime-local" => parse_local_datetime(value).map(format_local_datetime).unwrap_or_default(),
        "color" => sanitize_color(value),
        _ => value.to_string(),
    }
}

/// The value of an input in the value mode: its dirty value or its
/// `value` attribute, sanitized for its type.
pub(crate) fn current_value(n: NodeRef) -> String {
    with_doc(n.doc, |doc| {
        let ty = input_type_keyword(doc.attr(n.node, "type"));
        let raw = doc.control_value(n.node).unwrap_or("");
        let attr = |name: &str| doc.attr(n.node, name).map(str::to_string);
        sanitize(ty, raw, &attr)
    })
}

/// The `type` attribute of `n` changed from `old` to `new` (HTML "the
/// input element's type attribute changes state").
pub(crate) fn type_changed(n: NodeRef, old: Option<&str>, new: Option<&str>) {
    let (old_ty, new_ty) = (input_type_keyword(old), input_type_keyword(new));
    if old_ty == new_ty {
        return;
    }
    with_doc(n.doc, |doc| {
        if !doc.is_element(n.node, "input") {
            return;
        }
        let (old_mode, new_mode) = (value_mode(old_ty), value_mode(new_ty));
        let attr = |name: &str| doc.attr(n.node, name).map(str::to_string);
        let previous = sanitize(old_ty, doc.control_value(n.node).unwrap_or(""), &attr);
        let was_selectable = selectable(old_ty);
        if old_mode == ValueMode::Value && matches!(new_mode, ValueMode::Default | ValueMode::DefaultOn) {
            if !previous.is_empty() {
                doc.set_attr(n.node, "value", Some(&previous));
            }
            doc.set_control_value(n.node, None);
        } else if old_mode != ValueMode::Value && new_mode == ValueMode::Value {
            doc.set_control_value(n.node, None);
        } else if old_mode != ValueMode::Filename && new_mode == ValueMode::Filename {
            doc.set_control_value(n.node, None);
        } else if old_mode == ValueMode::Value && new_mode == ValueMode::Value && doc.control_value_is_dirty(n.node) {
            // Run the new type's value sanitization algorithm.
            let attr = |name: &str| doc.attr(n.node, name).map(str::to_string);
            let sanitized = sanitize(new_ty, &previous, &attr);
            if sanitized != doc.control_value(n.node).unwrap_or("") {
                doc.set_control_value(n.node, Some(&sanitized));
            }
        }
        // Signal a type change: a control that starts supporting selection
        // gets its cursor at the start.
        if !was_selectable && selectable(new_ty) {
            doc.set_control_selection(n.node, 0, 0, rabbithole_dom::ControlDirection::None);
        }
    });
}

/// Types whose selection APIs apply.
fn selectable(ty: &str) -> bool {
    matches!(ty, "text" | "search" | "url" | "tel" | "password")
}

// ------------------------------------------------------------- numbers

/// HTML "valid floating-point number".
pub(crate) fn is_valid_float(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if b.first() == Some(&b'-') {
        i = 1;
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = i - int_start;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let f = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == f {
            return false;
        }
    } else if int_digits == 0 {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
            i += 1;
        }
        let e = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == e {
            return false;
        }
    }
    i == b.len() && parse_float(s).is_some()
}

/// HTML "rules for parsing floating-point number values".
pub(crate) fn parse_float(s: &str) -> Option<f64> {
    let s = s.trim_start_matches(is_ascii_ws);
    let b = s.as_bytes();
    let mut i = 0;
    let mut text = String::new();
    match b.first()? {
        b'-' => {
            text.push('-');
            i = 1;
        }
        b'+' => i = 1,
        _ => {}
    }
    let digits = |i: &mut usize, text: &mut String| {
        let start = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            text.push(b[*i] as char);
            *i += 1;
        }
        *i > start
    };
    if b.get(i) == Some(&b'.') && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
        text.push('0');
    } else if !digits(&mut i, &mut text) {
        return None;
    }
    if b.get(i) == Some(&b'.') && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
        text.push('.');
        i += 1;
        digits(&mut i, &mut text);
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let mut exp = String::from("e");
        let mut j = i + 1;
        if let Some(&c @ (b'-' | b'+')) = b.get(j) {
            exp.push(c as char);
            j += 1;
        }
        let mut k = j;
        let mut digits_text = String::new();
        if digits(&mut k, &mut digits_text) {
            text.push_str(&exp);
            text.push_str(&digits_text);
        }
    }
    let v: f64 = text.parse().ok()?;
    v.is_finite().then_some(if v == 0.0 { 0.0 } else { v })
}

/// The best representation of `x` as a floating-point number string.
pub(crate) fn float_to_string(x: f64) -> String {
    rabbithole_js::value::number_to_string(x)
}

fn sanitize_range(value: &str, attr: &dyn Fn(&str) -> Option<String>) -> String {
    let min = attr("min").and_then(|v| parse_float(&v)).unwrap_or(0.0);
    let mut max = attr("max").and_then(|v| parse_float(&v)).unwrap_or(100.0);
    if max < min {
        max = min;
    }
    let mut v = if is_valid_float(value) { parse_float(value).unwrap_or(0.0) } else { min + (max - min) / 2.0 };
    v = v.clamp(min, max);
    if let Some(step) = allowed_step("range", attr) {
        let base = step_base("range", attr);
        let q = (v - base) / step;
        if !is_integral(q) {
            // The nearest value that matches the step, ties towards
            // positive infinity, within [min, max].
            let lo = base + q.floor() * step;
            let hi = base + q.ceil() * step;
            let candidates = [hi, lo];
            let pick = candidates
                .iter()
                .copied()
                .filter(|c| *c >= min - 1e-9 && *c <= max + 1e-9)
                .min_by(|a, b| (a - v).abs().partial_cmp(&(b - v).abs()).unwrap_or(std::cmp::Ordering::Equal).then(b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal)));
            if let Some(p) = pick {
                v = p;
            }
        }
    }
    float_to_string(round_float_noise(v))
}

fn is_integral(q: f64) -> bool {
    (q - q.round()).abs() <= 1e-9 * q.abs().max(1.0)
}

/// Remove binary noise from results of step arithmetic (0.1 + 0.2).
fn round_float_noise(v: f64) -> f64 {
    let r = (v * 1e10).round() / 1e10;
    if (r - v).abs() < 1e-9 * v.abs().max(1.0) { r } else { v }
}

// ------------------------------------------------------- dates, times

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 { 29 } else { 28 },
    }
}

/// `yyyy-mm` with a year of four or more digits greater than zero.
fn parse_year_month(s: &str) -> Option<(i64, u32)> {
    let (y, m) = s.rsplit_once('-')?;
    if !digits(y) || y.len() < 4 || m.len() != 2 || !digits(m) {
        return None;
    }
    let y: i64 = y.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    (y > 0 && (1..=12).contains(&m)).then_some((y, m))
}

pub(crate) fn parse_month(s: &str) -> Option<(i64, u32)> {
    parse_year_month(s)
}

pub(crate) fn parse_date(s: &str) -> Option<(i64, u32, u32)> {
    let (ym, d) = s.rsplit_once('-')?;
    let (y, m) = parse_year_month(ym)?;
    if d.len() != 2 || !digits(d) {
        return None;
    }
    let d: u32 = d.parse().ok()?;
    (d >= 1 && d <= days_in_month(y, m)).then_some((y, m, d))
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

const DAY_MS: f64 = 86_400_000.0;
const WEEK_MS: f64 = 604_800_000.0;

/// The number of ISO weeks in `y` (52 or 53).
fn weeks_in_year(y: i64) -> u32 {
    let jan1 = (days_from_civil(y, 1, 1) + 4).rem_euclid(7); // 0 = Sunday
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    if jan1 == 4 || (leap && jan1 == 3) { 53 } else { 52 }
}

/// Days since the epoch of the Monday starting ISO week 1 of `y`.
fn iso_week1_monday(y: i64) -> i64 {
    let jan4 = days_from_civil(y, 1, 4);
    let weekday = (jan4 + 3).rem_euclid(7); // 0 = Monday
    jan4 - weekday
}

pub(crate) fn parse_week(s: &str) -> Option<(i64, u32)> {
    let (y, w) = s.split_once("-W")?;
    if !digits(y) || y.len() < 4 || w.len() != 2 || !digits(w) {
        return None;
    }
    let y: i64 = y.parse().ok()?;
    let w: u32 = w.parse().ok()?;
    (y > 0 && w >= 1 && w <= weeks_in_year(y)).then_some((y, w))
}

/// Milliseconds since midnight of a valid time string.
pub(crate) fn parse_time(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    if b.len() < 5 || b[2] != b':' || !digits(&s[0..2]) || !digits(&s[3..5]) {
        return None;
    }
    let h: u32 = s[0..2].parse().ok()?;
    let m: u32 = s[3..5].parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    let mut ms = (h * 3600 + m * 60) as f64 * 1000.0;
    let rest = &s[5..];
    if rest.is_empty() {
        return Some(ms);
    }
    let rest = rest.strip_prefix(':')?;
    if rest.len() < 2 || !digits(&rest[..2]) {
        return None;
    }
    let sec: u32 = rest[..2].parse().ok()?;
    if sec > 59 {
        return None;
    }
    ms += sec as f64 * 1000.0;
    let frac = &rest[2..];
    if frac.is_empty() {
        return Some(ms);
    }
    let frac = frac.strip_prefix('.')?;
    if frac.is_empty() || frac.len() > 3 || !digits(frac) {
        return None;
    }
    let f: f64 = format!("0.{frac}").parse().ok()?;
    Some(ms + (f * 1000.0).round())
}

/// Days since the epoch and milliseconds into the day.
pub(crate) fn parse_local_datetime(s: &str) -> Option<(i64, f64)> {
    let i = s.find(['T', ' '])?;
    let (y, m, d) = parse_date(&s[..i])?;
    let t = parse_time(&s[i + 1..])?;
    Some((days_from_civil(y, m, d), t))
}

fn format_year(y: i64) -> String {
    format!("{y:04}")
}

fn format_date_days(days: i64) -> Option<String> {
    let (y, m, d) = civil_from_days(days);
    (y > 0).then(|| format!("{}-{m:02}-{d:02}", format_year(y)))
}

/// The shortest valid time string for `ms` past midnight.
fn format_time(ms: f64) -> String {
    let ms = ms.round() as i64;
    let (h, rem) = (ms / 3_600_000, ms % 3_600_000);
    let (m, rem) = (rem / 60_000, rem % 60_000);
    let (s, f) = (rem / 1000, rem % 1000);
    if s == 0 && f == 0 {
        format!("{h:02}:{m:02}")
    } else if f == 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        let frac = format!("{f:03}");
        format!("{h:02}:{m:02}:{s:02}.{}", frac.trim_end_matches('0'))
    }
}

fn format_local_datetime((days, ms): (i64, f64)) -> String {
    match format_date_days(days) {
        Some(d) => format!("{d}T{}", format_time(ms)),
        None => String::new(),
    }
}

// --------------------------------------------- string <-> number

/// Types `valueAsNumber` applies to.
pub(crate) fn has_numeric_value(ty: &str) -> bool {
    matches!(ty, "date" | "month" | "week" | "time" | "datetime-local" | "number" | "range")
}

/// The type's "convert a string to a number".
pub(crate) fn string_to_number(ty: &str, s: &str) -> Option<f64> {
    match ty {
        "number" | "range" => parse_float(s),
        "date" => parse_date(s).map(|(y, m, d)| days_from_civil(y, m, d) as f64 * DAY_MS),
        "month" => parse_month(s).map(|(y, m)| ((y - 1970) * 12 + m as i64 - 1) as f64),
        "week" => parse_week(s).map(|(y, w)| (iso_week1_monday(y) + (w as i64 - 1) * 7) as f64 * DAY_MS),
        "time" => parse_time(s),
        "datetime-local" => parse_local_datetime(s).map(|(d, t)| d as f64 * DAY_MS + t),
        _ => None,
    }
}

/// The type's "convert a number to a string" (`None`: not representable).
pub(crate) fn number_to_string(ty: &str, x: f64) -> Option<String> {
    if !x.is_finite() {
        return None;
    }
    match ty {
        "number" | "range" => Some(float_to_string(x)),
        "date" => format_date_days((x / DAY_MS).floor() as i64),
        "month" => {
            let months = x.floor() as i64;
            let y = 1970 + months.div_euclid(12);
            let m = months.rem_euclid(12) + 1;
            (y > 0).then(|| format!("{}-{m:02}", format_year(y)))
        }
        "week" => {
            let days = (x / DAY_MS).floor() as i64;
            let (mut y, _, _) = civil_from_days(days);
            // The ISO week-numbering year containing the day.
            if days < iso_week1_monday(y) {
                y -= 1;
            } else if days >= iso_week1_monday(y + 1) {
                y += 1;
            }
            let w = (days - iso_week1_monday(y)) / 7 + 1;
            (y > 0).then(|| format!("{}-W{w:02}", format_year(y)))
        }
        "time" => Some(format_time(x.rem_euclid(DAY_MS))),
        "datetime-local" => {
            let days = (x / DAY_MS).floor() as i64;
            let ms = x - days as f64 * DAY_MS;
            let s = format_local_datetime((days, ms));
            (!s.is_empty()).then_some(s)
        }
        _ => None,
    }
}

// --------------------------------------------------------------- steps

fn default_step(ty: &str) -> f64 {
    match ty {
        "time" | "datetime-local" => 60.0,
        _ => 1.0,
    }
}

fn step_scale(ty: &str) -> f64 {
    match ty {
        "date" => DAY_MS,
        "week" => WEEK_MS,
        "time" | "datetime-local" => 1000.0,
        _ => 1.0,
    }
}

/// The allowed value step (`None`: `step="any"`).
pub(crate) fn allowed_step(ty: &str, attr: &dyn Fn(&str) -> Option<String>) -> Option<f64> {
    let scale = step_scale(ty);
    match attr("step") {
        Some(s) if s.eq_ignore_ascii_case("any") => None,
        Some(s) => match parse_float(&s) {
            Some(v) if v > 0.0 => {
                // Steps of whole units for types without fractions.
                let v = if matches!(ty, "date" | "month" | "week") { v.round().max(1.0) } else { v };
                Some(v * scale)
            }
            _ => Some(default_step(ty) * scale),
        },
        None => Some(default_step(ty) * scale),
    }
}

/// The step base: the minimum, else the `value` attribute, else the
/// type's default step base.
pub(crate) fn step_base(ty: &str, attr: &dyn Fn(&str) -> Option<String>) -> f64 {
    if let Some(min) = attr("min").and_then(|v| string_to_number(ty, &v)) {
        return min;
    }
    if let Some(v) = attr("value").and_then(|v| string_to_number(ty, &v)) {
        return v;
    }
    if ty == "week" { -259_200_000.0 } else { 0.0 }
}

pub(crate) fn minimum(ty: &str, attr: &dyn Fn(&str) -> Option<String>) -> Option<f64> {
    attr("min").and_then(|v| string_to_number(ty, &v)).or((ty == "range").then_some(0.0))
}

pub(crate) fn maximum(ty: &str, attr: &dyn Fn(&str) -> Option<String>) -> Option<f64> {
    attr("max").and_then(|v| string_to_number(ty, &v)).or((ty == "range").then_some(100.0))
}

/// Why `stepUp()` / `stepDown()` cannot run.
pub(crate) enum StepError {
    InvalidState(&'static str),
}

/// The new value of `stepUp(n)` (`up`) or `stepDown(n)`; `Ok(None)` when
/// the value does not change.
pub(crate) fn step(ty: &str, value: &str, n: f64, up: bool, attr: &dyn Fn(&str) -> Option<String>) -> Result<Option<String>, StepError> {
    if !has_numeric_value(ty) {
        return Err(StepError::InvalidState("This form element does not support stepping."));
    }
    let Some(step) = allowed_step(ty, attr) else {
        return Err(StepError::InvalidState("This form element does not have an allowed value step."));
    };
    let min = minimum(ty, attr);
    let max = maximum(ty, attr);
    if let (Some(a), Some(b)) = (min, max) {
        if a > b {
            return Ok(None);
        }
    }
    let base = step_base(ty, attr);
    // No value in [min, max] matches the step.
    if let (Some(a), Some(b)) = (min, max) {
        let first = base + ((a - base) / step).ceil() * step;
        if first > b + 1e-9 * b.abs().max(1.0) {
            return Ok(None);
        }
    }
    let mut v = string_to_number(ty, value).unwrap_or(0.0);
    let before = v;
    let q = (v - base) / step;
    if !is_integral(q) {
        v = if up { base + q.ceil() * step } else { base + q.floor() * step };
    } else {
        let delta = step * n;
        v += if up { delta } else { -delta };
    }
    if let Some(a) = min {
        if v < a {
            v = base + ((a - base) / step).ceil() * step;
        }
    }
    if let Some(b) = max {
        if v > b {
            v = base + ((b - base) / step).floor() * step;
        }
    }
    if (up && v < before) || (!up && v > before) {
        return Ok(None);
    }
    let v = round_float_noise(v);
    Ok(number_to_string(ty, v))
}

// --------------------------------------------------------------- color

/// The color state's sanitization: a CSS color serialized as a lowercase
/// `#rrggbb` (the `alpha` and `colorspace` attributes are not supported),
/// black for anything else.
fn sanitize_color(value: &str) -> String {
    let v = value.trim_matches(is_ascii_ws);
    if let Some(hex) = v.strip_prefix('#') {
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return format!("#{}", hex.to_ascii_lowercase());
        }
    }
    let tokens = rabbithole_css::Tokenizer::tokenize(v);
    match rabbithole_style::values::parse_color(&tokens) {
        Some(rabbithole_style::values::ColorValue::Color(c)) => format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b),
        _ => "#000000".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats() {
        assert!(is_valid_float("1"));
        assert!(is_valid_float("-1.5e3"));
        assert!(is_valid_float(".5"));
        assert!(!is_valid_float("1."));
        assert!(!is_valid_float("+1"));
        assert!(!is_valid_float("1d+2"));
        assert!(!is_valid_float("Infinity"));
        assert!(!is_valid_float(" 1"));
        assert_eq!(parse_float(" 1.5abc"), Some(1.5));
        assert_eq!(parse_float("1e"), Some(1.0));
        assert_eq!(parse_float("abc"), None);
    }

    #[test]
    fn dates() {
        assert_eq!(string_to_number("date", "2019-12-10"), Some(1575936000000.0));
        assert_eq!(number_to_string("date", 1456704000000.0).as_deref(), Some("2016-02-29"));
        assert_eq!(string_to_number("month", "2019-12"), Some(599.0));
        assert_eq!(number_to_string("month", 599.0).as_deref(), Some("2019-12"));
        assert_eq!(string_to_number("week", "1970-W01"), Some(-259200000.0));
        assert_eq!(number_to_string("week", 0.0).as_deref(), Some("1970-W01"));
        assert_eq!(number_to_string("week", string_to_number("week", "2015-W53").unwrap()).as_deref(), Some("2015-W53"));
        assert!(parse_week("2014-W53").is_none());
        assert_eq!(string_to_number("time", "12:00:01.5"), Some(43201500.0));
        assert_eq!(number_to_string("time", 43201500.0).as_deref(), Some("12:00:01.5"));
        assert_eq!(sanitize("datetime-local", "2014-01-01 11:11:00", &|_| None), "2014-01-01T11:11");
        assert_eq!(sanitize("month", "2013-13", &|_| None), "");
    }

    #[test]
    fn range_default_and_steps() {
        let none = |_: &str| None;
        assert_eq!(sanitize("range", "ppp", &none), "50");
        let attrs = |n: &str| match n { "min" => Some("0".into()), "max" => Some("5".into()), _ => None };
        assert_eq!(sanitize("range", "7", &attrs), "5");
        assert_eq!(sanitize("range", "", &attrs), "3");
        assert_eq!(step("time", "12:00", 1.0, true, &none).ok().flatten().as_deref(), Some("12:01"));
    }
}
