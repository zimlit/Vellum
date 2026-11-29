//! Lists and association lists.

use crate::heap::Heap;
use crate::list::{Builder, Cells, Proper, Step};
use crate::object::Cons;
use crate::runtime::{Ctx, Exit};
use crate::value::Value;

use super::equal::{eql, equal};
use super::{arg, boolean, car, count_value, integer, last_cell, length_arg, list_parts};

/// How a function compares elements.
type Test = fn(&Heap, Value, Value) -> bool;

fn eq(_: &Heap, a: Value, b: Value) -> bool {
    a == b
}

pub(super) fn define(cx: &Ctx) {
    cx.defun("consp", 1, Some(1), |cx, a| {
        Ok(boolean(cx.heap.as_cons(a[0]).is_some()))
    });
    cx.defun("atom", 1, Some(1), |cx, a| {
        Ok(boolean(cx.heap.as_cons(a[0]).is_none()))
    });
    cx.defun("listp", 1, Some(1), |cx, a| Ok(boolean(is_list(cx, a[0]))));
    cx.defun("nlistp", 1, Some(1), |cx, a| {
        Ok(boolean(!is_list(cx, a[0])))
    });
    cx.defun("null", 1, Some(1), |_, a| Ok(boolean(a[0].is_nil())));
    cx.defun("not", 1, Some(1), |_, a| Ok(boolean(a[0].is_nil())));
    cx.defun("proper-list-p", 1, Some(1), proper_list_p);

    cx.defun("cons", 2, Some(2), |cx, a| Ok(cx.heap.cons(a[0], a[1])));
    cx.defun("list", 0, None, |cx, a| Ok(cx.heap.list(a)));
    cx.defun("make-list", 2, Some(2), make_list);

    cx.defun("car", 1, Some(1), |cx, a| Ok(list_parts(cx, a[0])?.0));
    cx.defun("cdr", 1, Some(1), |cx, a| Ok(list_parts(cx, a[0])?.1));
    cx.defun("car-safe", 1, Some(1), |cx, a| {
        Ok(cx.heap.as_cons(a[0]).map_or(Value::NIL, |c| c.car()))
    });
    cx.defun("cdr-safe", 1, Some(1), |cx, a| {
        Ok(cx.heap.as_cons(a[0]).map_or(Value::NIL, |c| c.cdr()))
    });
    cx.defun("caar", 1, Some(1), |cx, a| {
        Ok(list_parts(cx, list_parts(cx, a[0])?.0)?.0)
    });
    cx.defun("cadr", 1, Some(1), |cx, a| {
        Ok(list_parts(cx, list_parts(cx, a[0])?.1)?.0)
    });
    cx.defun("cdar", 1, Some(1), |cx, a| {
        Ok(list_parts(cx, list_parts(cx, a[0])?.0)?.1)
    });
    cx.defun("cddr", 1, Some(1), |cx, a| {
        Ok(list_parts(cx, list_parts(cx, a[0])?.1)?.1)
    });
    cx.defun("setcar", 2, Some(2), |cx, a| {
        cons(cx, a[0])?.set_car(a[1]);
        Ok(a[1])
    });
    cx.defun("setcdr", 2, Some(2), |cx, a| {
        cons(cx, a[0])?.set_cdr(a[1]);
        Ok(a[1])
    });

    cx.defun("nth", 2, Some(2), |cx, a| {
        let tail = nthcdr(cx, integer(cx, a[0])?, a[1])?;
        Ok(list_parts(cx, tail)?.0)
    });
    cx.defun("nthcdr", 2, Some(2), |cx, a| {
        nthcdr(cx, integer(cx, a[0])?, a[1])
    });
    cx.defun("last", 1, Some(2), last);
    cx.defun("take", 2, Some(2), take);
    cx.defun("nconc", 0, None, nconc);

    cx.defun("memq", 2, Some(2), |cx, a| member(cx, a, eq));
    cx.defun("memql", 2, Some(2), |cx, a| member(cx, a, eql));
    cx.defun("member", 2, Some(2), |cx, a| member(cx, a, equal));
    cx.defun("delq", 2, Some(2), |cx, a| delete(cx, a, eq));
    cx.defun("delete", 2, Some(2), |cx, a| delete(cx, a, equal));
    cx.defun("remq", 2, Some(2), |cx, a| remove(cx, a, eq));
    cx.defun("remove", 2, Some(2), |cx, a| remove(cx, a, equal));

    cx.defun("assq", 2, Some(2), |cx, a| {
        find_entry(cx, a[1], |entry| entry.car() == a[0])
    });
    cx.defun("assoc", 2, Some(3), assoc);
    cx.defun("rassq", 2, Some(2), |cx, a| {
        find_entry(cx, a[1], |entry| entry.cdr() == a[0])
    });
    cx.defun("rassoc", 2, Some(2), |cx, a| {
        find_entry(cx, a[1], |entry| equal(&cx.heap, entry.cdr(), a[0]))
    });
}

fn is_list(cx: &Ctx, v: Value) -> bool {
    v.is_nil() || cx.heap.as_cons(v).is_some()
}

/// `v` as a cons, or an error.
fn cons(cx: &Ctx, v: Value) -> Result<&Cons, Exit> {
    cx.heap
        .as_cons(v)
        .ok_or_else(|| cx.wrong_type(cx.syms.consp, v))
}

/// `(proper-list-p OBJECT)`: the length of a proper list, else `nil`.
fn proper_list_p(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let mut cells = Cells::new(&cx.heap, a[0]);
    let length = cells.by_ref().count();
    Ok(match cells.step() {
        Step::End(Value::NIL) => count_value(length),
        _ => Value::NIL,
    })
}

fn make_list(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let mut list = Builder::new(&cx.heap);
    for _ in 0..length_arg(cx, a[0])? {
        list.push(a[1]);
    }
    Ok(list.finish())
}

/// `list` without its first `n` elements.
fn nthcdr(cx: &Ctx, n: i64, list: Value) -> Result<Value, Exit> {
    let mut cells = Proper::new(cx, list);
    let mut tail = list;
    for _ in 0..n {
        match cells.next() {
            Some(cell) => tail = cons(cx, cell?)?.cdr(),
            None => break,
        }
    }
    Ok(tail)
}

/// `(last LIST &optional N)`: the last N cells of LIST, 1 if N isn't
/// given. LIST may be dotted.
fn last(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    list_parts(cx, a[0])?;
    let n = match arg(a, 1) {
        Value::NIL => 1,
        v => integer(cx, v)?,
    };
    let mut cells = Cells::new(&cx.heap, a[0]);
    let length = cells.by_ref().count() as i64;
    if let Step::Loop = cells.step() {
        return Err(cx.signal_with(cx.syms.circular_list, &[a[0]]));
    }
    let mut tail = a[0];
    for _ in 0..length - n.max(0) {
        tail = cons(cx, tail)?.cdr();
    }
    Ok(tail)
}

/// `(take N LIST)`: the first N elements.
fn take(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let n = usize::try_from(integer(cx, a[0])?).unwrap_or(0);
    let mut taken = Builder::new(&cx.heap);
    for cell in Proper::new(cx, a[1]).take(n) {
        taken.push(car(cx, cell?));
    }
    Ok(taken.finish())
}

/// `(nconc LISTS...)`: join them, changing the last cdr of each but the
/// last one (which can be anything).
fn nconc(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let lists: Vec<Value> = a.iter().copied().filter(|v| !v.is_nil()).collect();
    for pair in lists.windows(2) {
        cons(cx, pair[0])?;
        if let Some(cell) = last_cell(cx, pair[0])? {
            cons(cx, cell)?.set_cdr(pair[1]);
        }
    }
    Ok(lists.first().copied().unwrap_or(Value::NIL))
}

/// `nconc` the elements of `lists`, a proper list that's rooted.
pub(super) fn nconc_all(cx: &Ctx, lists: Value) -> Result<Value, Exit> {
    let lists: Vec<Value> = Cells::new(&cx.heap, lists).map(|c| car(cx, c)).collect();
    nconc(cx, &lists)
}

/// `(member ELT LIST)`: the tail of LIST starting with ELT.
fn member(cx: &Ctx, a: &[Value], same: Test) -> Result<Value, Exit> {
    for cell in Proper::new(cx, a[1]) {
        let cell = cell?;
        if same(&cx.heap, car(cx, cell), a[0]) {
            return Ok(cell);
        }
    }
    Ok(Value::NIL)
}

/// `(delete ELT SEQUENCE)`: SEQUENCE without the elements that are ELT. A
/// list is changed in place; a vector is copied.
fn delete(cx: &Ctx, a: &[Value], same: Test) -> Result<Value, Exit> {
    if let Some(elements) = cx.heap.as_vector(a[1]) {
        let kept: Vec<Value> = elements
            .iter()
            .map(|e| e.get())
            .filter(|&e| !same(&cx.heap, e, a[0]))
            .collect();
        return Ok(cx.heap.vector(&kept));
    }
    let mut head = a[1];
    let mut last_kept: Option<&Cons> = None;
    for cell in Proper::new(cx, a[1]) {
        let cell = cons(cx, cell?)?;
        if !same(&cx.heap, cell.car(), a[0]) {
            last_kept = Some(cell);
            continue;
        }
        match last_kept {
            Some(kept) => kept.set_cdr(cell.cdr()),
            None => head = cell.cdr(),
        }
    }
    Ok(head)
}

/// `(remove ELT SEQUENCE)`: [`delete`], leaving the original alone.
fn remove(cx: &Ctx, a: &[Value], same: Test) -> Result<Value, Exit> {
    if cx.heap.as_vector(a[1]).is_some() {
        return delete(cx, a, same);
    }
    let mut kept = Builder::new(&cx.heap);
    for cell in Proper::new(cx, a[1]) {
        let v = car(cx, cell?);
        if !same(&cx.heap, v, a[0]) {
            kept.push(v);
        }
    }
    Ok(kept.finish())
}

/// The first entry (an element that's a cons) of `alist` that `found`
/// accepts.
fn find_entry(cx: &Ctx, alist: Value, found: impl Fn(&Cons) -> bool) -> Result<Value, Exit> {
    for cell in Proper::new(cx, alist) {
        let entry = car(cx, cell?);
        if cx.heap.as_cons(entry).is_some_and(&found) {
            return Ok(entry);
        }
    }
    Ok(Value::NIL)
}

/// `(assoc KEY ALIST &optional TEST)`: the first entry whose car is KEY,
/// compared with `equal` or TEST.
fn assoc(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let test = arg(a, 2);
    if test.is_nil() {
        return find_entry(cx, a[1], |entry| equal(&cx.heap, entry.car(), a[0]));
    }
    // TEST may change the list: keep the cell and entry being looked at.
    let (cell_root, entry_root) = (cx.heap.root(Value::NIL), cx.heap.root(Value::NIL));
    for cell in Proper::new(cx, a[1]) {
        let cell = cell?;
        let entry = car(cx, cell);
        cell_root.set(cell);
        entry_root.set(entry);
        let Some(entry_cons) = cx.heap.as_cons(entry) else {
            continue;
        };
        if !cx.funcall(test, &[entry_cons.car(), a[0]])?.is_nil() {
            return Ok(entry);
        }
    }
    Ok(Value::NIL)
}
