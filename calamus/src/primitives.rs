//! Primitives: Lisp functions written in Rust. Each file defines those of
//! one subject; this one has what they share.
//!
//! They follow Emacs's in names, arguments and errors. What's left out is
//! what calamus doesn't have: bignums, text properties, regexps, hash
//! tables. Strings are immutable UTF-8, indexed by character (which
//! takes time proportional to the index unless the string is ASCII).
//!
//! # Rooting
//!
//! The arguments are rooted for as long as a primitive runs, and so is
//! everything reachable from them, unless the primitive calls a function:
//! that can change a list it's walking. Values from anywhere else must
//! be rooted across anything that allocates (see the crate docs), which
//! includes signaling an error; the error functions root only the values
//! they're given.

use crate::list::{Cells, Proper, Step};
use crate::object::Symbol;
use crate::runtime::{Ctx, Exit};
use crate::value::Value;

mod equal;
mod format;
mod functions;
mod lists;
mod numbers;
mod sequences;
mod strings;
mod symbols;

pub(crate) fn define(cx: &Ctx) {
    equal::define(cx);
    functions::define(cx);
    lists::define(cx);
    numbers::define(cx);
    sequences::define(cx);
    strings::define(cx);
    symbols::define(cx);
    cx.defun("garbage-collect", 0, Some(0), |cx, _| {
        cx.heap.collect();
        Ok(Value::NIL)
    });
}

/// The most elements or characters a primitive makes an object with: a
/// wrong number in a config should be an error, not use up the memory.
const MAX_LENGTH: usize = 1 << 24;

fn boolean(b: bool) -> Value {
    if b { Value::T } else { Value::NIL }
}

/// Optional argument `i`: `nil` if it wasn't given.
fn arg(a: &[Value], i: usize) -> Value {
    a.get(i).copied().unwrap_or(Value::NIL)
}

/// `v` as a symbol.
fn symbol(cx: &Ctx, v: Value) -> Result<&Symbol, Exit> {
    cx.heap
        .as_symbol(v)
        .ok_or_else(|| cx.wrong_type(cx.syms.symbolp, v))
}

/// `v` as a string.
fn string(cx: &Ctx, v: Value) -> Result<&str, Exit> {
    cx.heap
        .as_str(v)
        .ok_or_else(|| cx.wrong_type(cx.syms.stringp, v))
}

/// `v` as an integer.
fn integer(cx: &Ctx, v: Value) -> Result<i64, Exit> {
    v.as_fixnum()
        .ok_or_else(|| cx.wrong_type(cx.syms.integerp, v))
}

/// `v` as the length of an object to make.
fn length_arg(cx: &Ctx, v: Value) -> Result<usize, Exit> {
    match v.as_fixnum().map(usize::try_from) {
        Some(Ok(n)) if n <= MAX_LENGTH => Ok(n),
        Some(Ok(_)) => Err(cx.error("Object too large")),
        _ => Err(cx.wrong_type(cx.syms.natnump, v)),
    }
}

/// `v` as a character: an integer that's a Unicode code point.
fn character(cx: &Ctx, v: Value) -> Result<char, Exit> {
    as_char(v).ok_or_else(|| cx.wrong_type(cx.syms.characterp, v))
}

fn as_char(v: Value) -> Option<char> {
    char::from_u32(u32::try_from(v.as_fixnum()?).ok()?)
}

fn char_value(c: char) -> Value {
    count_value(c as usize)
}

/// A count (of elements, characters, ...), which always fits a fixnum.
fn count_value(n: usize) -> Value {
    Value::fixnum(n as i64).expect("a count")
}

/// `n` as a fixnum; `None` or out of range is an overflow (there are no
/// bignums).
fn fixnum(cx: &Ctx, n: Option<i64>) -> Result<Value, Exit> {
    n.and_then(Value::fixnum)
        .ok_or_else(|| cx.signal(cx.syms.overflow_error, Value::NIL))
}

fn out_of_range(cx: &Ctx, data: &[Value]) -> Exit {
    cx.signal_with(cx.syms.args_out_of_range, data)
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

/// The car of a list cell.
fn car(cx: &Ctx, cell: Value) -> Value {
    cx.heap.as_cons(cell).expect("a list cell").car()
}

/// The last cell of `list`, whatever its last cdr.
fn last_cell(cx: &Ctx, list: Value) -> Result<Option<Value>, Exit> {
    let mut cells = Cells::new(&cx.heap, list);
    let mut last = None;
    loop {
        match cells.step() {
            Step::Cell(cell) => last = Some(cell),
            Step::End(_) => return Ok(last),
            Step::Loop => return Err(cx.signal_with(cx.syms.circular_list, &[list])),
        }
    }
}

/// Call `f` with each element of `seq`: a list's or vector's elements, a
/// string's characters. `f` may call functions and change `seq`, which
/// must itself be rooted.
fn each(cx: &Ctx, seq: Value, mut f: impl FnMut(Value) -> Result<(), Exit>) -> Result<(), Exit> {
    let heap = &cx.heap;
    if let Some(elements) = heap.as_vector(seq) {
        return elements.iter().try_for_each(|e| f(e.get()));
    }
    if let Some(s) = heap.as_str(seq) {
        return s.chars().try_for_each(|c| f(char_value(c)));
    }
    if !seq.is_nil() && heap.as_cons(seq).is_none() {
        return Err(cx.wrong_type(cx.syms.sequencep, seq));
    }
    // `f` may cut the current cell off from the list, or change its car.
    let (cell_root, element_root) = (heap.root(Value::NIL), heap.root(Value::NIL));
    for cell in Proper::new(cx, seq) {
        let cell = cell?;
        let element = car(cx, cell);
        cell_root.set(cell);
        element_root.set(element);
        f(element)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
