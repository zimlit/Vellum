//! `format`.
//!
//! A specification is `%`, then in order:
//! - a field number, `2$`: use that argument instead of the next one;
//! - flags: `-` pads on the right, `0` pads numbers with zeros, `+` and
//!   space put a sign or space before numbers that aren't negative, `#` is
//!   the conversion's alternate form;
//! - a minimum width;
//! - a precision, `.3`: digits after the point, or at least this many
//!   digits of an integer, or at most this many characters of text;
//! - the conversion: `s` `S` (as `princ` and `prin1` print it), `d` `o`
//!   `x` `X` (integers; a float is truncated), `c` (a character), `e` `f`
//!   `g` (floats), `%`.

use crate::print::{prin1, princ};
use crate::runtime::{Ctx, Exit};
use crate::value::Value;

use super::numbers::Num;
use super::{as_char, fixnum, string};

/// Widths and precisions above this are errors. (Rust's own formatting
/// panics above 65535, and `%g` can ask it for a few more digits than the
/// precision.)
const MAX: usize = 10_000;

/// A specification, except for its conversion.
#[derive(Default)]
struct Spec {
    left: bool,
    zero: bool,
    plus: bool,
    space: bool,
    alternate: bool,
    width: usize,
    precision: Option<usize>,
}

/// `(format STRING ARGS...)`.
pub(super) fn format(cx: &Ctx, a: &[Value]) -> Result<String, Exit> {
    let mut rest = string(cx, a[0])?;
    let mut out = String::new();
    // The argument the next specification uses.
    let mut next = 1;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        if let Some(field) = field_number(&mut rest) {
            if field == 0 {
                return Err(cx.error("Invalid format field number 0"));
            }
            next = field;
        }
        let spec = Spec::parse(cx, &mut rest)?;
        let Some(conversion) = rest.chars().next() else {
            return Err(cx.error("Format string ends in middle of format specifier"));
        };
        rest = &rest[conversion.len_utf8()..];
        if conversion == '%' {
            out.push('%');
            continue;
        }
        let Some(&v) = a.get(next) else {
            return Err(cx.error("Not enough arguments for format string"));
        };
        next += 1;
        spec.convert(cx, &mut out, conversion, v)?;
    }
    out.push_str(rest);
    Ok(out)
}

/// Take a number off the front of `rest`: 0 if there's none, the largest
/// possible if it's too big.
fn number(rest: &mut &str) -> usize {
    let len = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (digits, after) = rest.split_at(len);
    *rest = after;
    digits.bytes().fold(0, |n: usize, d| {
        n.saturating_mul(10).saturating_add(usize::from(d - b'0'))
    })
}

/// Take `N$` off the front of `rest`, if it's there.
fn field_number(rest: &mut &str) -> Option<usize> {
    if !rest.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let mut after = *rest;
    let field = number(&mut after);
    *rest = after.strip_prefix('$')?;
    Some(field)
}

impl Spec {
    /// Take the flags, width and precision off the front of `rest`.
    fn parse(cx: &Ctx, rest: &mut &str) -> Result<Spec, Exit> {
        let mut spec = Spec::default();
        while let Some(flag) = rest.chars().next() {
            match flag {
                '-' => spec.left = true,
                '0' => spec.zero = true,
                '+' => spec.plus = true,
                ' ' => spec.space = true,
                '#' => spec.alternate = true,
                _ => break,
            }
            *rest = &rest[1..];
        }
        spec.width = number(rest);
        if let Some(after) = rest.strip_prefix('.') {
            *rest = after;
            spec.precision = Some(number(rest));
        }
        if spec.width > MAX || spec.precision.is_some_and(|p| p > MAX) {
            return Err(cx.error("Format width or precision too large"));
        }
        Ok(spec)
    }

    /// Add `v`, formatted, to `out`.
    fn convert(&self, cx: &Ctx, out: &mut String, conversion: char, v: Value) -> Result<(), Exit> {
        match conversion {
            's' => self.text(out, &princ(&cx.heap, v)),
            'S' => self.text(out, &prin1(&cx.heap, v)),
            'c' => match as_char(v) {
                Some(c) => self.text(out, &c.to_string()),
                None => return Err(mismatch(cx)),
            },
            'd' | 'o' | 'x' | 'X' => match number_arg(cx, v)? {
                Num::Int(n) => self.integer(out, conversion, n),
                Num::Float(x) if conversion == 'd' => self.truncated(out, x),
                Num::Float(x) => {
                    let n = fixnum(cx, x.is_finite().then_some(x as i64))?;
                    self.integer(out, conversion, n.as_fixnum().expect("a fixnum"));
                }
            },
            'e' | 'f' | 'g' => self.float(out, conversion, number_arg(cx, v)?.to_float()),
            _ => return Err(cx.error(&format!("Invalid format operation %{conversion}"))),
        }
        Ok(())
    }

    /// Text: with a precision, at most that many characters of it.
    fn text(&self, out: &mut String, s: &str) {
        let max = self.precision.unwrap_or(usize::MAX);
        let s: String = s.chars().take(max).collect();
        self.pad(out, "", &s, false);
    }

    fn integer(&self, out: &mut String, conversion: char, n: i64) {
        let magnitude = n.unsigned_abs();
        let (prefix, digits) = match conversion {
            'o' => ("0", format!("{magnitude:o}")),
            'x' => ("0x", format!("{magnitude:x}")),
            'X' => ("0X", format!("{magnitude:X}")),
            _ => ("", magnitude.to_string()),
        };
        let prefix = if self.alternate && n != 0 { prefix } else { "" };
        self.digits(out, n < 0, prefix, &digits);
    }

    /// A float as `%d` shows it: its integer part, however big.
    fn truncated(&self, out: &mut String, x: f64) {
        if !x.is_finite() {
            return self.float(out, 'f', x);
        }
        let x = x.trunc();
        self.digits(out, x < 0.0, "", &format!("{:.0}", x.abs()));
    }

    /// An integer's digits: with a precision, at least that many.
    fn digits(&self, out: &mut String, negative: bool, prefix: &str, digits: &str) {
        let min = self.precision.unwrap_or(0);
        let zeros = "0".repeat(min.saturating_sub(digits.len()));
        let sign = self.sign(negative);
        // As in C, a precision turns the `0` flag off.
        let zero = self.zero && self.precision.is_none();
        self.pad(
            out,
            &format!("{sign}{prefix}"),
            &format!("{zeros}{digits}"),
            zero,
        );
    }

    fn float(&self, out: &mut String, conversion: char, x: f64) {
        let sign = self.sign(x.is_sign_negative());
        let x = x.abs();
        if !x.is_finite() {
            let name = if x.is_nan() { "nan" } else { "inf" };
            return self.pad(out, sign, name, false);
        }
        let precision = self.precision.unwrap_or(6);
        let body = match conversion {
            'e' => exponential(x, precision, self.alternate),
            'f' => fixed(x, precision, self.alternate),
            _ => general(x, precision.max(1), self.alternate),
        };
        self.pad(out, sign, &body, self.zero);
    }

    fn sign(&self, negative: bool) -> &'static str {
        match (negative, self.plus, self.space) {
            (true, ..) => "-",
            (_, true, _) => "+",
            (_, _, true) => " ",
            _ => "",
        }
    }

    /// `prefix` then `body`, padded to the width: with zeros between them
    /// if `zero` (and not padding on the right), otherwise with spaces.
    fn pad(&self, out: &mut String, prefix: &str, body: &str, zero: bool) {
        let len = prefix.chars().count() + body.chars().count();
        let padding = self.width.saturating_sub(len);
        let (before, between, after) = match (self.left, zero) {
            (true, _) => (0, 0, padding),
            (_, true) => (0, padding, 0),
            _ => (padding, 0, 0),
        };
        out.push_str(&" ".repeat(before));
        out.push_str(prefix);
        out.push_str(&"0".repeat(between));
        out.push_str(body);
        out.push_str(&" ".repeat(after));
    }
}

fn number_arg(cx: &Ctx, v: Value) -> Result<Num, Exit> {
    Num::get(cx, v).ok_or_else(|| mismatch(cx))
}

fn mismatch(cx: &Ctx) -> Exit {
    cx.error("Format specifier doesn't match argument type")
}

/// The point that the alternate form keeps when no digits follow it.
fn bare_point(precision: usize, alternate: bool) -> &'static str {
    if alternate && precision == 0 { "." } else { "" }
}

/// `%f`.
fn fixed(x: f64, precision: usize, alternate: bool) -> String {
    let point = bare_point(precision, alternate);
    format!("{x:.precision$}{point}")
}

/// `%e`: Rust's, but with C's exponent (a sign and at least two digits).
fn exponential(x: f64, precision: usize, alternate: bool) -> String {
    let (mantissa, exponent) = scientific(x, precision);
    let point = bare_point(precision, alternate);
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{mantissa}{point}e{sign}{:02}", exponent.abs())
}

/// The mantissa, with `precision` digits after the point, and exponent.
fn scientific(x: f64, precision: usize) -> (String, i32) {
    let s = format!("{x:.precision$e}");
    let (mantissa, exponent) = s.split_once('e').expect("an exponent");
    (mantissa.into(), exponent.parse().expect("an exponent"))
}

/// `%g`: `digits` significant digits, as `%e` if the exponent is below -4
/// or too big for them, otherwise as `%f`. Without the alternate form,
/// zeros at the end of the fraction go.
fn general(x: f64, digits: usize, alternate: bool) -> String {
    let (_, exponent) = scientific(x, digits - 1);
    let body = if exponent < -4 || exponent >= digits as i32 {
        exponential(x, digits - 1, alternate)
    } else {
        fixed(x, (digits as i32 - 1 - exponent) as usize, alternate)
    };
    if alternate {
        return body;
    }
    let (mantissa, exponent) = body.split_at(body.find('e').unwrap_or(body.len()));
    if !mantissa.contains('.') {
        return body;
    }
    let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
    format!("{mantissa}{exponent}")
}
