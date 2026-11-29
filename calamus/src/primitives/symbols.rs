//! Symbols: their cells, interning, property lists.

use crate::list::Cells;
use crate::runtime::{Ctx, Exit};
use crate::value::Value;

use super::{boolean, car, last_cell, string, symbol};

pub(super) fn define(cx: &Ctx) {
    cx.defun("symbolp", 1, Some(1), |cx, a| {
        Ok(boolean(cx.heap.as_symbol(a[0]).is_some()))
    });
    cx.defun("keywordp", 1, Some(1), |cx, a| {
        let sym = cx.heap.as_symbol(a[0]);
        let keyword = sym.is_some_and(|s| s.is_interned() && s.name().starts_with(':'));
        Ok(boolean(keyword))
    });
    cx.defun("booleanp", 1, Some(1), |_, a| {
        Ok(boolean(a[0] == Value::NIL || a[0] == Value::T))
    });
    cx.defun("symbol-name", 1, Some(1), |cx, a| {
        Ok(cx.heap.string(symbol(cx, a[0])?.name()))
    });
    cx.defun("intern", 1, Some(1), |cx, a| {
        Ok(cx.heap.intern(string(cx, a[0])?))
    });
    cx.defun("intern-soft", 1, Some(1), intern_soft);
    cx.defun("make-symbol", 1, Some(1), |cx, a| {
        Ok(cx.heap.make_symbol(string(cx, a[0])?))
    });

    // The value cell.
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
    cx.defun("makunbound", 1, Some(1), makunbound);

    // The function cell.
    cx.defun("fboundp", 1, Some(1), |cx, a| {
        Ok(boolean(!symbol(cx, a[0])?.function().is_nil()))
    });
    cx.defun("symbol-function", 1, Some(1), |cx, a| {
        Ok(symbol(cx, a[0])?.function())
    });
    cx.defun("fset", 2, Some(2), |cx, a| {
        set_function(cx, a[0], a[1])?;
        Ok(a[1])
    });
    cx.defun("defalias", 2, Some(3), defalias);
    cx.defun("fmakunbound", 1, Some(1), |cx, a| {
        set_function(cx, a[0], Value::NIL)?;
        Ok(a[0])
    });

    // The property list.
    cx.defun("symbol-plist", 1, Some(1), |cx, a| {
        Ok(symbol(cx, a[0])?.plist())
    });
    cx.defun("setplist", 2, Some(2), |cx, a| {
        symbol(cx, a[0])?.set_plist(a[1]);
        Ok(a[1])
    });
    cx.defun("get", 2, Some(2), |cx, a| {
        symbol(cx, a[0])?;
        Ok(cx.get(a[0], a[1]))
    });
    cx.defun("put", 3, Some(3), |cx, a| {
        let sym = symbol(cx, a[0])?;
        sym.set_plist(plist_put(cx, sym.plist(), a[1], a[2])?);
        Ok(a[2])
    });
    cx.defun("plist-get", 2, Some(2), |cx, a| {
        Ok(cx.plist_get(a[0], a[1]).unwrap_or(Value::NIL))
    });
    cx.defun("plist-put", 3, Some(3), |cx, a| {
        plist_put(cx, a[0], a[1], a[2])
    });
    cx.defun("plist-member", 2, Some(2), plist_member);
}

/// `(intern-soft NAME)`: the interned symbol, or `nil`. NAME can be a
/// symbol, to ask whether it's interned.
fn intern_soft(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    if let Some(sym) = cx.heap.as_symbol(a[0]) {
        return Ok(if sym.is_interned() { a[0] } else { Value::NIL });
    }
    let found = cx.heap.intern_soft(string(cx, a[0])?);
    Ok(found.unwrap_or(Value::NIL))
}

/// `(set SYMBOL VALUE)`: set SYMBOL's value cell, which is its innermost
/// dynamic binding if it has one. (A lexical variable has no symbol at
/// run time, so `set` never sees one.)
fn set(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let sym = symbol(cx, a[0])?;
    if sym.is_constant() {
        return Err(cx.signal_with(cx.syms.setting_constant, &[a[0]]));
    }
    sym.set_value(a[1]);
    Ok(a[1])
}

fn makunbound(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let sym = symbol(cx, a[0])?;
    if sym.is_constant() {
        return Err(cx.signal_with(cx.syms.setting_constant, &[a[0]]));
    }
    sym.make_unbound();
    Ok(a[0])
}

fn set_function(cx: &Ctx, name: Value, definition: Value) -> Result<(), Exit> {
    let sym = symbol(cx, name)?;
    // Compiled calls don't look in `nil`'s or `t`'s function cell.
    if name == Value::NIL || name == Value::T {
        return Err(cx.signal_with(cx.syms.setting_constant, &[name]));
    }
    sym.set_function(definition);
    Ok(())
}

/// `(defalias SYMBOL DEFINITION &optional DOC)`: `fset`, and a function
/// with no name yet is called SYMBOL from now on, in errors and when
/// printed. DOC is ignored.
fn defalias(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    set_function(cx, a[0], a[1])?;
    if let Some((f, _)) = cx.heap.as_function(a[1])
        && f.name.get().is_nil()
    {
        f.name.set(a[0]);
    }
    Ok(a[0])
}

/// `plist` with `prop` set to `value`: changed in place if `prop` is
/// there, otherwise with it added at the end.
fn plist_put(cx: &Ctx, plist: Value, prop: Value, value: Value) -> Result<Value, Exit> {
    if let Some(cell) = cx.plist_member(plist, prop) {
        cx.heap.as_cons(cell).expect("a list cell").set_car(value);
        return Ok(plist);
    }
    let Some(last) = last_cell(cx, plist)? else {
        return Ok(cx.heap.list(&[prop, value]));
    };
    let added = cx.heap.list(&[prop, value]);
    cx.heap.as_cons(last).expect("a list cell").set_cdr(added);
    Ok(plist)
}

/// `(plist-member PLIST PROP)`: the tail of PLIST starting with PROP.
fn plist_member(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let mut cells = Cells::new(&cx.heap, a[0]);
    while let Some(cell) = cells.next() {
        if car(cx, cell) == a[1] {
            return Ok(cell);
        }
        cells.next();
    }
    Ok(Value::NIL)
}
