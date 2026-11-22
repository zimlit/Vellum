//! Primitives: Lisp functions written in Rust. For now just enough to
//! exercise the compiler; part C fills in the library.

use std::cmp::Ordering;

use crate::object::Symbol;
use crate::runtime::{Ctx, Exit};
use crate::value::Value;

pub(crate) fn define(cx: &Ctx) {
    cx.defun("cons", 2, Some(2), |cx, a| Ok(cx.heap.cons(a[0], a[1])));
    cx.defun("car", 1, Some(1), |cx, a| Ok(list_parts(cx, a[0])?.0));
    cx.defun("cdr", 1, Some(1), |cx, a| Ok(list_parts(cx, a[0])?.1));
    cx.defun("list", 0, None, |cx, a| Ok(cx.heap.list(a)));
    cx.defun("eq", 2, Some(2), |_, a| Ok(boolean(a[0] == a[1])));
    cx.defun("null", 1, Some(1), |_, a| Ok(boolean(a[0].is_nil())));
    cx.defun("not", 1, Some(1), |_, a| Ok(boolean(a[0].is_nil())));
    cx.defun("+", 0, None, |cx, a| arith(cx, a, Num::Int(0), Op::Add));
    cx.defun("*", 0, None, |cx, a| arith(cx, a, Num::Int(1), Op::Mul));
    cx.defun("-", 0, None, minus);
    cx.defun("1+", 1, Some(1), |cx, a| {
        arith(
            cx,
            &[Value::fixnum(1).unwrap()],
            Num::of(cx, a[0])?,
            Op::Add,
        )
    });
    cx.defun("1-", 1, Some(1), |cx, a| {
        arith(
            cx,
            &[Value::fixnum(1).unwrap()],
            Num::of(cx, a[0])?,
            Op::Sub,
        )
    });
    cx.defun("=", 1, None, |cx, a| compare(cx, a, Ordering::is_eq));
    cx.defun("<", 1, None, |cx, a| compare(cx, a, Ordering::is_lt));
    cx.defun(">", 1, None, |cx, a| compare(cx, a, Ordering::is_gt));
    cx.defun("<=", 1, None, |cx, a| compare(cx, a, Ordering::is_le));
    cx.defun(">=", 1, None, |cx, a| compare(cx, a, Ordering::is_ge));
    cx.defun("funcall", 1, None, |cx, a| cx.funcall(a[0], &a[1..]));
    cx.defun("signal", 2, Some(2), |cx, a| Err(cx.signal(a[0], a[1])));
    cx.defun("throw", 2, Some(2), |cx, a| Err(cx.throw(a[0], a[1])));
    cx.defun("fset", 2, Some(2), fset);
    cx.defun("boundp", 1, Some(1), |cx, a| {
        Ok(boolean(symbol(cx, a[0])?.value().is_some()))
    });
    cx.defun("special-variable-p", 1, Some(1), |cx, a| {
        Ok(boolean(symbol(cx, a[0])?.is_special()))
    });
    cx.defun("symbol-value", 1, Some(1), |cx, a| {
        symbol(cx, a[0])?
            .value()
            .ok_or_else(|| cx.signal_with(cx.syms.void_variable, &[a[0]]))
    });
    cx.defun("set", 2, Some(2), set);
    cx.defun("garbage-collect", 0, Some(0), |cx, _| {
        cx.heap.collect();
        Ok(Value::NIL)
    });
}

/// `(fset SYMBOL DEFINITION)`: set SYMBOL's function cell.
fn fset(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let (symbol, definition) = (a[0], a[1]);
    let Some(sym) = cx.heap.as_symbol(symbol) else {
        return Err(cx.wrong_type(cx.syms.symbolp, symbol));
    };
    // Compiled calls don't look in `nil`'s or `t`'s function cell.
    if symbol == Value::NIL || symbol == Value::T {
        return Err(cx.signal_with(cx.syms.setting_constant, &[symbol]));
    }
    sym.set_function(definition);
    Ok(definition)
}

/// `(set SYMBOL VALUE)`: set SYMBOL's value cell, which is its innermost
/// dynamic binding if it has one. (A lexical variable has no symbol at
/// run time, so `set` never sees one.)
fn set(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let (symbol, value) = (a[0], a[1]);
    let sym = self::symbol(cx, symbol)?;
    if sym.is_constant() {
        return Err(cx.signal_with(cx.syms.setting_constant, &[symbol]));
    }
    sym.set_value(value);
    Ok(value)
}

/// `v` as a symbol, or a `wrong-type-argument` error.
fn symbol(cx: &Ctx, v: Value) -> Result<&Symbol, Exit> {
    cx.heap
        .as_symbol(v)
        .ok_or_else(|| cx.wrong_type(cx.syms.symbolp, v))
}

fn boolean(b: bool) -> Value {
    if b { Value::T } else { Value::NIL }
}

/// The car and cdr of a list (`nil`'s are `nil`).
fn list_parts(cx: &Ctx, v: Value) -> Result<(Value, Value), Exit> {
    if v.is_nil() {
        return Ok((Value::NIL, Value::NIL));
    }
    match cx.heap.as_cons(v) {
        Some(cons) => Ok((cons.car(), cons.cdr())),
        None => Err(cx.wrong_type(cx.syms.listp, v)),
    }
}

#[derive(Clone, Copy)]
enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    fn of(cx: &Ctx, v: Value) -> Result<Num, Exit> {
        if let Some(n) = v.as_fixnum() {
            return Ok(Num::Int(n));
        }
        match cx.heap.as_float(v) {
            Some(x) => Ok(Num::Float(x)),
            None => Err(cx.wrong_type(cx.syms.numberp, v)),
        }
    }

    fn to_float(self) -> f64 {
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
}

/// `n` as a fixnum; `None` or out of range is an overflow (there are no
/// bignums).
fn fixnum(cx: &Ctx, n: Option<i64>) -> Result<Value, Exit> {
    n.and_then(Value::fixnum)
        .ok_or_else(|| cx.signal(cx.syms.overflow_error, Value::NIL))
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

/// `(- X)` negates; `(- X Y...)` subtracts the rest from X.
fn minus(cx: &Ctx, args: &[Value]) -> Result<Value, Exit> {
    match args {
        [] => Ok(Value::fixnum(0).unwrap()),
        [_] => arith(cx, args, Num::Int(0), Op::Sub),
        [first, rest @ ..] => arith(cx, rest, Num::of(cx, *first)?, Op::Sub),
    }
}

/// Whether each argument stands in `ok` relation to the next. Integers
/// compare exactly; with a float, both compare as floats (NaN compares
/// false with everything).
fn compare(cx: &Ctx, args: &[Value], ok: fn(Ordering) -> bool) -> Result<Value, Exit> {
    let mut prev = Num::of(cx, args[0])?;
    let mut result = true;
    for &arg in &args[1..] {
        let n = Num::of(cx, arg)?;
        let ordering = match (prev, n) {
            (Num::Int(a), Num::Int(b)) => Some(a.cmp(&b)),
            _ => prev.to_float().partial_cmp(&n.to_float()),
        };
        result &= ordering.is_some_and(ok);
        prev = n;
    }
    Ok(boolean(result))
}
