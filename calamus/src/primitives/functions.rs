//! Functions: calling them, mapping them over sequences, and errors.

use crate::list::{Builder, Proper};
use crate::runtime::{Ctx, Exit};
use crate::value::Value;

use super::{arg, boolean, car, each, format, list_parts, lists, strings};

pub(super) fn define(cx: &Ctx) {
    cx.defun("functionp", 1, Some(1), |cx, a| {
        Ok(boolean(is_function(cx, a[0])))
    });
    cx.defun("subrp", 1, Some(1), |cx, a| {
        let f = cx.heap.as_function(a[0]);
        Ok(boolean(f.is_some_and(|(f, _)| f.primitive.is_some())))
    });
    cx.defun("identity", 1, Some(1), |_, a| Ok(a[0]));
    cx.defun("ignore", 0, None, |_, _| Ok(Value::NIL));
    cx.defun("funcall", 1, None, |cx, a| cx.funcall(a[0], &a[1..]));
    cx.defun("apply", 1, None, apply);

    cx.defun("mapcar", 2, Some(2), |cx, a| map(cx, a[0], a[1]));
    cx.defun("mapc", 2, Some(2), |cx, a| {
        each(cx, a[1], |v| cx.funcall(a[0], &[v]).map(drop))?;
        Ok(a[1])
    });
    cx.defun("mapcan", 2, Some(2), |cx, a| {
        let values = cx.heap.root(map(cx, a[0], a[1])?);
        lists::nconc_all(cx, values.get())
    });
    cx.defun("mapconcat", 2, Some(3), mapconcat);

    cx.defun("signal", 2, Some(2), signal);
    cx.defun("throw", 2, Some(2), |cx, a| Err(cx.throw(a[0], a[1])));
    cx.defun("error", 1, None, |cx, a| {
        let message = format::format(cx, a)?;
        Err(cx.error(&message))
    });
    cx.defun("user-error", 1, None, |cx, a| {
        let message = cx.heap.string(&format::format(cx, a)?);
        Err(cx.signal_with(cx.syms.user_error, &[message]))
    });
    cx.defun("error-message-string", 1, Some(1), |cx, a| {
        let (symbol, data) = list_parts(cx, a[0])?;
        Ok(cx.heap.string(&cx.error_message(symbol, data)))
    });
}

/// Whether calling `f` would find a function: it is one, or it's a symbol
/// naming one (perhaps through aliases).
fn is_function(cx: &Ctx, mut f: Value) -> bool {
    for _ in 0..100 {
        match cx.heap.as_symbol(f) {
            Some(sym) => f = sym.function(),
            None => return cx.heap.as_function(f).is_some(),
        }
    }
    false
}

/// `(apply F ARGS... LIST)`: call F with ARGS and the elements of LIST.
/// With one argument, a list, its car is the function.
fn apply(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let (&last, init) = a.split_last().expect("an argument");
    let mut call = init.to_vec();
    for cell in Proper::new(cx, last) {
        call.push(car(cx, cell?));
    }
    let f = call.first().copied().unwrap_or(Value::NIL);
    cx.funcall(f, call.get(1..).unwrap_or(&[]))
}

/// The list of `f`'s values for the elements of `seq`.
fn map(cx: &Ctx, f: Value, seq: Value) -> Result<Value, Exit> {
    let mut values = Builder::new(&cx.heap);
    each(cx, seq, |v| {
        values.push(cx.funcall(f, &[v])?);
        Ok(())
    })?;
    Ok(values.finish())
}

/// `(mapconcat F SEQUENCE &optional SEPARATOR)`: F's values for the
/// elements of SEQUENCE, concatenated with SEPARATOR between.
fn mapconcat(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let separator = arg(a, 2);
    let mut out = String::new();
    let mut first = true;
    each(cx, a[1], |v| {
        if !first {
            strings::append(cx, &mut out, separator)?;
        }
        first = false;
        // Rooted because an error about it allocates.
        let part = cx.heap.root(cx.funcall(a[0], &[v])?);
        strings::append(cx, &mut out, part.get())
    })?;
    Ok(cx.heap.string(&out))
}

/// `(signal SYMBOL DATA)`. With SYMBOL `nil`, DATA is a whole condition,
/// `(SYMBOL . DATA)`, to signal again.
fn signal(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let (symbol, data) = match a[0] {
        Value::NIL => list_parts(cx, a[1])?,
        symbol => (symbol, a[1]),
    };
    Err(cx.signal(symbol, data))
}
