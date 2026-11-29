//! Sequences: what works on lists, vectors and strings alike, and vectors.

use crate::heap::{Root, Type};
use crate::list::{Builder, Cells, Proper};
use crate::runtime::{Ctx, Exit};
use crate::value::Value;

use super::{
    boolean, car, char_value, count_value, each, integer, length_arg, out_of_range, strings,
};

pub(super) fn define(cx: &Ctx) {
    cx.defun("type-of", 1, Some(1), |cx, a| Ok(type_of(cx, a[0])));
    cx.defun("vectorp", 1, Some(1), |cx, a| {
        Ok(boolean(cx.heap.as_vector(a[0]).is_some()))
    });
    cx.defun("arrayp", 1, Some(1), |cx, a| {
        Ok(boolean(is_array(cx, a[0])))
    });
    cx.defun("sequencep", 1, Some(1), |cx, a| {
        let list = a[0].is_nil() || cx.heap.as_cons(a[0]).is_some();
        Ok(boolean(list || is_array(cx, a[0])))
    });

    cx.defun("vector", 0, None, |cx, a| Ok(cx.heap.vector(a)));
    cx.defun("make-vector", 2, Some(2), |cx, a| {
        Ok(cx.heap.make_vector(length_arg(cx, a[0])?, a[1]))
    });
    cx.defun("vconcat", 0, None, |cx, a| {
        let mut all = Vec::new();
        for &seq in a {
            all.extend(elements(cx, seq)?);
        }
        Ok(cx.heap.vector(&all))
    });

    cx.defun("length", 1, Some(1), |cx, a| {
        Ok(count_value(length(cx, a[0])?))
    });
    cx.defun("aref", 2, Some(2), aref);
    cx.defun("aset", 3, Some(3), aset);
    cx.defun("elt", 2, Some(2), elt);
    cx.defun("append", 0, None, append);
    cx.defun("copy-sequence", 1, Some(1), copy_sequence);
    cx.defun("reverse", 1, Some(1), reverse);
    cx.defun("nreverse", 1, Some(1), nreverse);
    cx.defun("sort", 2, Some(2), sort);
}

fn type_of(cx: &Ctx, v: Value) -> Value {
    cx.heap.intern(match cx.heap.type_of(v) {
        Type::Fixnum => "integer",
        Type::Float => "float",
        Type::Symbol => "symbol",
        Type::Cons => "cons",
        Type::String => "string",
        Type::Vector => "vector",
        Type::Function => "function",
        Type::Code => "code",
    })
}

fn is_array(cx: &Ctx, v: Value) -> bool {
    matches!(cx.heap.type_of(v), Type::Vector | Type::String)
}

/// The elements of `seq`, which keeps them alive as long as it's rooted
/// and not changed.
fn elements(cx: &Ctx, seq: Value) -> Result<Vec<Value>, Exit> {
    let mut elements = Vec::new();
    each(cx, seq, |v| {
        elements.push(v);
        Ok(())
    })?;
    Ok(elements)
}

fn length(cx: &Ctx, seq: Value) -> Result<usize, Exit> {
    if let Some(s) = cx.heap.as_str(seq) {
        return Ok(strings::char_count(s));
    }
    if let Some(elements) = cx.heap.as_vector(seq) {
        return Ok(elements.len());
    }
    let mut n = 0;
    each(cx, seq, |_| {
        n += 1;
        Ok(())
    })?;
    Ok(n)
}

/// `(aref ARRAY INDEX)`: an element of a vector, a character of a string.
fn aref(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let index = usize::try_from(integer(cx, a[1])?).ok();
    let element = if let Some(elements) = cx.heap.as_vector(a[0]) {
        index.and_then(|i| elements.get(i)).map(|e| e.get())
    } else if let Some(s) = cx.heap.as_str(a[0]) {
        index.and_then(|i| strings::char_at(s, i)).map(char_value)
    } else {
        return Err(cx.wrong_type(cx.syms.arrayp, a[0]));
    };
    element.ok_or_else(|| out_of_range(cx, &[a[0], a[1]]))
}

/// `(aset VECTOR INDEX VALUE)`. (Strings are immutable.)
fn aset(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    if cx.heap.as_str(a[0]).is_some() {
        return Err(cx.error("Strings can't be changed"));
    }
    let Some(elements) = cx.heap.as_vector(a[0]) else {
        return Err(cx.wrong_type(cx.syms.arrayp, a[0]));
    };
    let index = usize::try_from(integer(cx, a[1])?).ok();
    let Some(element) = index.and_then(|i| elements.get(i)) else {
        return Err(out_of_range(cx, &[a[0], a[1]]));
    };
    element.set(a[2]);
    Ok(a[2])
}

/// `(elt SEQUENCE N)`.
fn elt(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    if is_array(cx, a[0]) {
        return aref(cx, a);
    }
    if !a[0].is_nil() && cx.heap.as_cons(a[0]).is_none() {
        return Err(cx.wrong_type(cx.syms.sequencep, a[0]));
    }
    let Ok(n) = usize::try_from(integer(cx, a[1])?) else {
        return Err(out_of_range(cx, &[a[0], a[1]]));
    };
    match Proper::new(cx, a[0]).nth(n) {
        Some(cell) => Ok(car(cx, cell?)),
        None => Err(out_of_range(cx, &[a[0], a[1]])),
    }
}

/// `(append SEQUENCES...)`: a list of their elements. The last one isn't
/// copied, but is the list's tail, whatever it is.
fn append(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let Some((&tail, init)) = a.split_last() else {
        return Ok(Value::NIL);
    };
    let mut list = Builder::new(&cx.heap);
    for &seq in init {
        each(cx, seq, |v| {
            list.push(v);
            Ok(())
        })?;
    }
    Ok(list.finish_with(tail))
}

fn copy_sequence(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    if let Some(s) = cx.heap.as_str(a[0]) {
        return Ok(cx.heap.string(s));
    }
    let items = elements(cx, a[0])?;
    Ok(like(cx, a[0], &items))
}

/// A vector of `items` if `seq` is a vector, otherwise a list.
fn like(cx: &Ctx, seq: Value, items: &[Value]) -> Value {
    if cx.heap.as_vector(seq).is_some() {
        cx.heap.vector(items)
    } else {
        cx.heap.list(items)
    }
}

fn reverse(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    if let Some(s) = cx.heap.as_str(a[0]) {
        let reversed: String = s.chars().rev().collect();
        return Ok(cx.heap.string(&reversed));
    }
    let mut items = elements(cx, a[0])?;
    items.reverse();
    Ok(like(cx, a[0], &items))
}

/// `(nreverse SEQUENCE)`: a list or vector reversed in place. (A string
/// can't be, so it's a new one.)
fn nreverse(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    if cx.heap.as_str(a[0]).is_some() {
        return reverse(cx, a);
    }
    if let Some(elements) = cx.heap.as_vector(a[0]) {
        let n = elements.len();
        for i in 0..n / 2 {
            elements[i].swap(&elements[n - 1 - i]);
        }
        return Ok(a[0]);
    }
    // Check that it's a proper list before changing any of it.
    length(cx, a[0])?;
    let (mut reversed, mut rest) = (Value::NIL, a[0]);
    while let Some(cell) = cx.heap.as_cons(rest) {
        let next = cell.cdr();
        cell.set_cdr(reversed);
        reversed = rest;
        rest = next;
    }
    Ok(reversed)
}

/// `(sort SEQUENCE PREDICATE)`: sort a list or vector in place, stably.
/// `(PREDICATE A B)` says whether A belongs before B.
fn sort(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    if cx.heap.as_str(a[0]).is_some() {
        return Err(cx.wrong_type(cx.syms.sequencep, a[0]));
    }
    let sorted = merge_sort(cx, &elements(cx, a[0])?, a[1])?;
    let sorted = cx.heap.as_vector(sorted.get()).expect("a vector");
    if let Some(elements) = cx.heap.as_vector(a[0]) {
        for (element, v) in elements.iter().zip(sorted) {
            element.set(v.get());
        }
        return Ok(a[0]);
    }
    // The list keeps its cells; their cars change. (If PREDICATE made it
    // shorter, what doesn't fit is dropped.)
    for (cell, v) in Cells::new(&cx.heap, a[0]).zip(sorted) {
        cx.heap.as_cons(cell).expect("a cell").set_car(v.get());
    }
    Ok(a[0])
}

/// `items` sorted, as a vector. A merge sort from the bottom up, with the
/// items in vectors to keep them rooted: PREDICATE is Lisp, which can
/// collect, signal, or contradict itself (Rust's sort can panic at that).
fn merge_sort<'c>(cx: &'c Ctx, items: &[Value], less: Value) -> Result<Root<'c>, Exit> {
    let heap = &cx.heap;
    let n = items.len();
    let mut from = heap.root(heap.vector(items));
    let mut to = heap.root(heap.make_vector(n, Value::NIL));
    let mut width = 1;
    while width < n {
        let source = heap.as_vector(from.get()).expect("a vector");
        let target = heap.as_vector(to.get()).expect("a vector");
        // Merge each pair of sorted runs of `width` items.
        for start in (0..n).step_by(2 * width) {
            let middle = (start + width).min(n);
            let end = (start + 2 * width).min(n);
            let (mut left, mut right) = (start, middle);
            for slot in &target[start..end] {
                // The right one only if it's less, so equals keep their
                // order.
                let take_right = if left == middle {
                    true
                } else if right == end {
                    false
                } else {
                    let pair = [source[right].get(), source[left].get()];
                    !cx.funcall(less, &pair)?.is_nil()
                };
                let next = if take_right { &mut right } else { &mut left };
                slot.set(source[*next].get());
                *next += 1;
            }
        }
        std::mem::swap(&mut from, &mut to);
        width *= 2;
    }
    Ok(from)
}
