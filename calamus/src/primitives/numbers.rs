//! Numbers: arithmetic, comparison, rounding, bits, and conversion to and
//! from strings.
//!
//! Integers are fixnums and there are no bignums, so a result out of range
//! signals `overflow-error`. With a float among the arguments, arithmetic
//! is in floats.

use std::cmp::Ordering;

use crate::print::float_to_string;
use crate::reader::{Number, number_syntax};
use crate::runtime::{Ctx, Exit};
use crate::value::Value;

use super::{arg, as_char, boolean, fixnum, integer, out_of_range, string};

pub(super) fn define(cx: &Ctx) {
    cx.defun("+", 0, None, |cx, a| arith(cx, a, Num::Int(0), Op::Add));
    cx.defun("*", 0, None, |cx, a| arith(cx, a, Num::Int(1), Op::Mul));
    cx.defun("-", 0, None, minus);
    cx.defun("/", 1, None, divide);
    cx.defun("%", 2, Some(2), remainder);
    cx.defun("mod", 2, Some(2), modulo);
    cx.defun("1+", 1, Some(1), |cx, a| increment(cx, a[0], 1));
    cx.defun("1-", 1, Some(1), |cx, a| increment(cx, a[0], -1));
    cx.defun("abs", 1, Some(1), abs);
    cx.defun("max", 1, None, |cx, a| extreme(cx, a, Ordering::Greater));
    cx.defun("min", 1, None, |cx, a| extreme(cx, a, Ordering::Less));

    cx.defun("=", 1, None, |cx, a| compare(cx, a, Ordering::is_eq));
    cx.defun("<", 1, None, |cx, a| compare(cx, a, Ordering::is_lt));
    cx.defun(">", 1, None, |cx, a| compare(cx, a, Ordering::is_gt));
    cx.defun("<=", 1, None, |cx, a| compare(cx, a, Ordering::is_le));
    cx.defun(">=", 1, None, |cx, a| compare(cx, a, Ordering::is_ge));
    cx.defun("/=", 2, Some(2), |cx, a| {
        let equal = compare(cx, a, Ordering::is_eq)?;
        Ok(boolean(equal.is_nil()))
    });

    cx.defun("numberp", 1, Some(1), |cx, a| {
        Ok(boolean(Num::get(cx, a[0]).is_some()))
    });
    cx.defun("integerp", 1, Some(1), |_, a| {
        Ok(boolean(a[0].as_fixnum().is_some()))
    });
    cx.defun("natnump", 1, Some(1), |_, a| {
        Ok(boolean(a[0].as_fixnum().is_some_and(|n| n >= 0)))
    });
    cx.defun("floatp", 1, Some(1), |cx, a| {
        Ok(boolean(cx.heap.as_float(a[0]).is_some()))
    });
    cx.defun("characterp", 1, Some(1), |_, a| {
        Ok(boolean(as_char(a[0]).is_some()))
    });
    cx.defun("zerop", 1, Some(1), |cx, a| {
        Ok(boolean(Num::of(cx, a[0])?.to_float() == 0.0))
    });
    cx.defun("isnan", 1, Some(1), |cx, a| {
        Ok(boolean(float(cx, a[0])?.is_nan()))
    });

    cx.defun("floor", 1, Some(2), |cx, a| {
        round(cx, a, f64::floor, floor_div)
    });
    cx.defun("ceiling", 1, Some(2), |cx, a| {
        round(cx, a, f64::ceil, |a, b| -floor_div(-a, b))
    });
    cx.defun("truncate", 1, Some(2), |cx, a| {
        round(cx, a, f64::trunc, |a, b| a / b)
    });
    cx.defun("round", 1, Some(2), |cx, a| {
        round(cx, a, f64::round_ties_even, round_div)
    });
    cx.defun("ffloor", 1, Some(1), |cx, a| float_fn(cx, a, f64::floor));
    cx.defun("fceiling", 1, Some(1), |cx, a| float_fn(cx, a, f64::ceil));
    cx.defun("ftruncate", 1, Some(1), |cx, a| float_fn(cx, a, f64::trunc));
    cx.defun("fround", 1, Some(1), |cx, a| {
        float_fn(cx, a, f64::round_ties_even)
    });

    cx.defun("float", 1, Some(1), |cx, a| math(cx, a, |x| x));
    cx.defun("sqrt", 1, Some(1), |cx, a| math(cx, a, f64::sqrt));
    cx.defun("exp", 1, Some(1), |cx, a| math(cx, a, f64::exp));
    cx.defun("sin", 1, Some(1), |cx, a| math(cx, a, f64::sin));
    cx.defun("cos", 1, Some(1), |cx, a| math(cx, a, f64::cos));
    cx.defun("tan", 1, Some(1), |cx, a| math(cx, a, f64::tan));
    cx.defun("asin", 1, Some(1), |cx, a| math(cx, a, f64::asin));
    cx.defun("acos", 1, Some(1), |cx, a| math(cx, a, f64::acos));
    cx.defun("atan", 1, Some(2), atan);
    cx.defun("log", 1, Some(2), log);
    cx.defun("expt", 2, Some(2), expt);

    cx.defun("logand", 0, None, |cx, a| bits(cx, a, -1, |x, y| x & y));
    cx.defun("logior", 0, None, |cx, a| bits(cx, a, 0, |x, y| x | y));
    cx.defun("logxor", 0, None, |cx, a| bits(cx, a, 0, |x, y| x ^ y));
    cx.defun("lognot", 1, Some(1), |cx, a| {
        fixnum(cx, Some(!integer(cx, a[0])?))
    });
    cx.defun("ash", 2, Some(2), ash);

    cx.defun("number-to-string", 1, Some(1), |cx, a| {
        let s = match Num::of(cx, a[0])? {
            Num::Int(n) => n.to_string(),
            Num::Float(x) => float_to_string(x),
        };
        Ok(cx.heap.string(&s))
    });
    cx.defun("string-to-number", 1, Some(2), string_to_number);
}

#[derive(Clone, Copy)]
pub(super) enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    /// `v` as a number, or an error.
    pub(super) fn of(cx: &Ctx, v: Value) -> Result<Num, Exit> {
        Num::get(cx, v).ok_or_else(|| cx.wrong_type(cx.syms.numberp, v))
    }

    /// `v` as a number, if it is one.
    pub(super) fn get(cx: &Ctx, v: Value) -> Option<Num> {
        match v.as_fixnum() {
            Some(n) => Some(Num::Int(n)),
            None => cx.heap.as_float(v).map(Num::Float),
        }
    }

    pub(super) fn to_float(self) -> f64 {
        match self {
            Num::Int(n) => n as f64,
            Num::Float(x) => x,
        }
    }

    fn value(self, cx: &Ctx) -> Result<Value, Exit> {
        match self {
            Num::Int(n) => fixnum(cx, Some(n)),
            Num::Float(x) => Ok(cx.heap.float(x)),
        }
    }

    /// Integers compare exactly; with a float, both compare as floats
    /// (NaN compares false with everything).
    fn compare(self, other: Num) -> Option<Ordering> {
        match (self, other) {
            (Num::Int(a), Num::Int(b)) => Some(a.cmp(&b)),
            _ => self.to_float().partial_cmp(&other.to_float()),
        }
    }
}

#[derive(Clone, Copy)]
enum Op {
    Add,
    Sub,
    Mul,
}

impl Op {
    /// Integers stay integers (checked for overflow when made a value);
    /// a float makes the result a float.
    fn apply(self, a: Num, b: Num) -> Option<Num> {
        Some(match (a, b) {
            (Num::Int(a), Num::Int(b)) => Num::Int(match self {
                Op::Add => a.checked_add(b)?,
                Op::Sub => a.checked_sub(b)?,
                Op::Mul => a.checked_mul(b)?,
            }),
            _ => {
                let (a, b) = (a.to_float(), b.to_float());
                Num::Float(match self {
                    Op::Add => a + b,
                    Op::Sub => a - b,
                    Op::Mul => a * b,
                })
            }
        })
    }
}

/// `init` and each argument in turn combined with `op`.
fn arith(cx: &Ctx, args: &[Value], init: Num, op: Op) -> Result<Value, Exit> {
    let mut acc = init;
    for &arg in args {
        let n = Num::of(cx, arg)?;
        acc = match op.apply(acc, n) {
            Some(acc) => acc,
            None => return fixnum(cx, None),
        };
    }
    acc.value(cx)
}

/// `v` plus `by`, for `1+` and `1-`.
fn increment(cx: &Ctx, v: Value, by: i64) -> Result<Value, Exit> {
    match Num::of(cx, v)? {
        Num::Int(n) => fixnum(cx, n.checked_add(by)),
        Num::Float(x) => Ok(cx.heap.float(x + by as f64)),
    }
}

/// `(- X)` is -X. `(- X Y Z...)` is X-Y-Z..., from left to right.
fn minus(cx: &Ctx, args: &[Value]) -> Result<Value, Exit> {
    match args {
        [] => fixnum(cx, Some(0)),
        [_] => arith(cx, args, Num::Int(0), Op::Sub),
        [first, rest @ ..] => arith(cx, rest, Num::of(cx, *first)?, Op::Sub),
    }
}

fn arith_error(cx: &Ctx) -> Exit {
    cx.signal(cx.syms.arith_error, Value::NIL)
}

/// `(/ X)` is 1/X. `(/ X Y Z...)` is X/Y/Z..., from left to right.
/// Integer division truncates toward zero at each step; if any argument
/// is a float, every step is in floats, as in Emacs: `(/ 5 2 2.0)` is
/// 1.25, not 1.0.
fn divide(cx: &Ctx, args: &[Value]) -> Result<Value, Exit> {
    let nums = args.iter().map(|&v| Num::of(cx, v));
    let mut nums = nums.collect::<Result<Vec<_>, _>>()?;
    if nums.len() == 1 {
        nums.insert(0, Num::Int(1));
    }
    let mut quotient = nums[0];
    if nums.iter().any(|n| matches!(n, Num::Float(_))) {
        quotient = Num::Float(quotient.to_float());
    }
    for &n in &nums[1..] {
        quotient = match (quotient, n) {
            (Num::Int(_), Num::Int(0)) => return Err(arith_error(cx)),
            (Num::Int(a), Num::Int(b)) => Num::Int(a / b),
            (a, b) => Num::Float(a.to_float() / b.to_float()),
        };
    }
    quotient.value(cx)
}

/// `(% X Y)`: the remainder of X/Y, with X's sign. Integers only.
fn remainder(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    match (integer(cx, a[0])?, integer(cx, a[1])?) {
        (_, 0) => Err(arith_error(cx)),
        (x, y) => fixnum(cx, Some(x % y)),
    }
}

/// `(mod X Y)`: the remainder of X/Y, with Y's sign.
fn modulo(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    match (Num::of(cx, a[0])?, Num::of(cx, a[1])?) {
        (Num::Int(_), Num::Int(0)) => Err(arith_error(cx)),
        (Num::Int(x), Num::Int(y)) => {
            let r = x % y;
            let wrong_sign = r != 0 && (r < 0) != (y < 0);
            fixnum(cx, Some(if wrong_sign { r + y } else { r }))
        }
        (x, y) => {
            let (x, y) = (x.to_float(), y.to_float());
            let r = x % y;
            let wrong_sign = r != 0.0 && (r < 0.0) != (y < 0.0);
            Ok(cx.heap.float(if wrong_sign { r + y } else { r }))
        }
    }
}

fn abs(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    match Num::of(cx, a[0])? {
        Num::Int(n) => fixnum(cx, Some(n.abs())),
        Num::Float(x) if x.is_sign_negative() => Ok(cx.heap.float(-x)),
        Num::Float(_) => Ok(a[0]),
    }
}

/// The largest argument (`which` is `Greater`) or the smallest (`Less`);
/// NaN if any is.
fn extreme(cx: &Ctx, args: &[Value], which: Ordering) -> Result<Value, Exit> {
    let mut best = (args[0], Num::of(cx, args[0])?);
    for &v in &args[1..] {
        let n = Num::of(cx, v)?;
        let best_is_nan = best.1.to_float().is_nan();
        if !best_is_nan && n.compare(best.1).is_none_or(|o| o == which) {
            best = (v, n);
        }
    }
    Ok(best.0)
}

/// Whether each argument stands in `ok` relation to the next.
fn compare(cx: &Ctx, args: &[Value], ok: fn(Ordering) -> bool) -> Result<Value, Exit> {
    let mut prev = Num::of(cx, args[0])?;
    let mut result = true;
    for &arg in &args[1..] {
        let n = Num::of(cx, arg)?;
        result &= prev.compare(n).is_some_and(ok);
        prev = n;
    }
    Ok(boolean(result))
}

/// `(floor X &optional DIVISOR)` and the like: X, or X/DIVISOR, as an
/// integer. `float` rounds floats, `div` divides integers.
fn round(
    cx: &Ctx,
    a: &[Value],
    float: fn(f64) -> f64,
    div: fn(i64, i64) -> i64,
) -> Result<Value, Exit> {
    let x = Num::of(cx, a[0])?;
    let divisor = match arg(a, 1) {
        Value::NIL => Num::Int(1),
        v => Num::of(cx, v)?,
    };
    match (x, divisor) {
        (Num::Int(_), Num::Int(0)) => Err(arith_error(cx)),
        (Num::Int(x), Num::Int(y)) => fixnum(cx, Some(div(x, y))),
        (x, y) => {
            let rounded = float(x.to_float() / y.to_float());
            // Out of range, the cast saturates, past the fixnums.
            fixnum(cx, rounded.is_finite().then_some(rounded as i64))
        }
    }
}

fn floor_div(a: i64, b: i64) -> i64 {
    let inexact = a % b != 0;
    a / b - i64::from(inexact && (a < 0) != (b < 0))
}

/// `a / b` rounded to nearest, ties to even.
fn round_div(a: i64, b: i64) -> i64 {
    let floor = floor_div(a, b);
    // The remainder is smaller than `b`, a fixnum, so twice it fits.
    let twice = 2 * (a - floor * b).abs();
    match twice.cmp(&b.abs()) {
        Ordering::Less => floor,
        Ordering::Equal => floor + (floor & 1),
        Ordering::Greater => floor + 1,
    }
}

/// `v` as a float (not an integer), or an error.
fn float(cx: &Ctx, v: Value) -> Result<f64, Exit> {
    cx.heap
        .as_float(v)
        .ok_or_else(|| cx.wrong_type(cx.syms.floatp, v))
}

/// A function of floats only.
fn float_fn(cx: &Ctx, a: &[Value], f: fn(f64) -> f64) -> Result<Value, Exit> {
    Ok(cx.heap.float(f(float(cx, a[0])?)))
}

/// A function of any number, giving a float.
fn math(cx: &Ctx, a: &[Value], f: fn(f64) -> f64) -> Result<Value, Exit> {
    Ok(cx.heap.float(f(Num::of(cx, a[0])?.to_float())))
}

/// `(atan Y &optional X)`: the angle of the point (X, Y); X is 1 if not
/// given.
fn atan(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let y = Num::of(cx, a[0])?.to_float();
    let angle = match arg(a, 1) {
        Value::NIL => y.atan(),
        x => y.atan2(Num::of(cx, x)?.to_float()),
    };
    Ok(cx.heap.float(angle))
}

/// `(log X &optional BASE)`: natural without BASE.
fn log(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let x = Num::of(cx, a[0])?.to_float();
    let log = match arg(a, 1) {
        Value::NIL => x.ln(),
        base => match Num::of(cx, base)?.to_float() {
            // More accurate than dividing logarithms.
            2.0 => x.log2(),
            10.0 => x.log10(),
            base => x.ln() / base.ln(),
        },
    };
    Ok(cx.heap.float(log))
}

/// `(expt X Y)`: X to the power Y. An integer to a natural power is an
/// integer.
fn expt(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    match (Num::of(cx, a[0])?, Num::of(cx, a[1])?) {
        (Num::Int(x), Num::Int(y)) if y >= 0 => {
            // For these, no power is too big.
            let power = match x {
                0 | 1 => Some(if y == 0 { 1 } else { x }),
                -1 => Some(if y % 2 == 0 { 1 } else { -1 }),
                _ => u32::try_from(y).ok().and_then(|y| x.checked_pow(y)),
            };
            fixnum(cx, power)
        }
        (x, y) => Ok(cx.heap.float(x.to_float().powf(y.to_float()))),
    }
}

/// `init` and each integer argument in turn combined with `f`.
fn bits(cx: &Ctx, args: &[Value], init: i64, f: fn(i64, i64) -> i64) -> Result<Value, Exit> {
    let mut acc = init;
    for &v in args {
        acc = f(acc, integer(cx, v)?);
    }
    fixnum(cx, Some(acc))
}

/// `(ash N COUNT)`: N shifted left, or right (keeping the sign) if COUNT
/// is negative.
fn ash(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let (n, count) = (integer(cx, a[0])?, integer(cx, a[1])?);
    let shifted = match count {
        _ if n == 0 => Some(0),
        ..0 => Some(n >> (-count).min(63)),
        0..63 => i64::try_from(i128::from(n) << count).ok(),
        _ => None,
    };
    fixnum(cx, shifted)
}

/// `(string-to-number STRING &optional BASE)`: the number STRING starts
/// with, after spaces and tabs; 0 if it doesn't. Only base 10 has floats.
fn string_to_number(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let s = string(cx, a[0])?.trim_start_matches([' ', '\t']);
    let base = match arg(a, 1) {
        Value::NIL => 10,
        v => integer(cx, v)?,
    };
    if !(2..=16).contains(&base) {
        return Err(out_of_range(cx, &[a[1]]));
    }
    if base == 10 {
        return match number_syntax(number_prefix(s)) {
            Some(Number::Int(n)) => fixnum(cx, i64::try_from(n).ok()),
            Some(Number::Float(x)) => Ok(cx.heap.float(x)),
            None => fixnum(cx, Some(0)),
        };
    }
    let (negative, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let mut n: i64 = 0;
    for digit in digits.chars().map_while(|c| c.to_digit(base as u32)) {
        let next = n
            .checked_mul(base)
            .and_then(|n| n.checked_add(digit.into()));
        n = match next {
            Some(n) => n,
            None => return fixnum(cx, None),
        };
    }
    fixnum(cx, Some(if negative { -n } else { n }))
}

/// The longest start of `s` that could be a decimal number: a sign, digits
/// with a point, an exponent if it's complete.
fn number_prefix(s: &str) -> &str {
    // Where the digits starting at `from` end.
    let digits = |from: usize| {
        let count = s[from..].bytes().take_while(u8::is_ascii_digit).count();
        from + count
    };
    let sign = |at: usize| usize::from(s[at..].starts_with(['+', '-']));
    let mut end = digits(sign(0));
    if s[end..].starts_with('.') {
        end = digits(end + 1);
    }
    if s[end..].starts_with(['e', 'E']) {
        let exponent = end + 1 + sign(end + 1);
        let special = ["INF", "NaN"].iter().any(|x| s[exponent..].starts_with(x));
        let after = if special {
            exponent + 3
        } else {
            digits(exponent)
        };
        if number_syntax(&s[..after]).is_some() {
            return &s[..after];
        }
    }
    &s[..end]
}
