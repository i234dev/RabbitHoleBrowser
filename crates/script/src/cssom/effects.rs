//! CSSOM computed values of numbers.

/// A computed `<number>`: at most six decimals, no trailing zeros.
pub(super) fn num(v: f32) -> String {
    rabbithole_style::color_calc::fmt_number(f64::from(v))
}
