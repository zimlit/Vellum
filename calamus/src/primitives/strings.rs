//! Strings and characters.

use std::cmp::Ordering;

use crate::print::{prin1, princ};
use crate::runtime::{Ctx, Exit};
use crate::value::Value;

use super::{
    arg, as_char, boolean, char_value, character, count_value, each, format, integer, length_arg,
    out_of_range, string,
};

/// What `string-trim` trims.
const BLANK: [char; 4] = [' ', '\t', '\n', '\r'];

pub(super) fn define(cx: &Ctx) {
    cx.defun("stringp", 1, Some(1), |cx, a| {
        Ok(boolean(cx.heap.as_str(a[0]).is_some()))
    });
    cx.defun("string", 0, None, |cx, a| {
        let chars = a.iter().map(|&v| character(cx, v));
        let s = chars.collect::<Result<String, _>>()?;
        Ok(cx.heap.string(&s))
    });
    cx.defun("make-string", 2, Some(2), |cx, a| {
        let (n, c) = (length_arg(cx, a[0])?, character(cx, a[1])?);
        Ok(cx.heap.string(&c.to_string().repeat(n)))
    });
    cx.defun("char-to-string", 1, Some(1), |cx, a| {
        Ok(cx.heap.string(&character(cx, a[0])?.to_string()))
    });
    cx.defun("string-to-char", 1, Some(1), |cx, a| {
        let first = string(cx, a[0])?.chars().next();
        Ok(char_value(first.unwrap_or('\0')))
    });
    cx.defun("concat", 0, None, |cx, a| {
        let mut out = String::new();
        for &seq in a {
            append(cx, &mut out, seq)?;
        }
        Ok(cx.heap.string(&out))
    });
    cx.defun("substring", 1, Some(3), substring);
    cx.defun("string-bytes", 1, Some(1), |cx, a| {
        Ok(count_value(string(cx, a[0])?.len()))
    });

    for name in ["string=", "string-equal"] {
        cx.defun(name, 2, Some(2), |cx, a| compare(cx, a, Ordering::is_eq));
    }
    for name in ["string<", "string-lessp"] {
        cx.defun(name, 2, Some(2), |cx, a| compare(cx, a, Ordering::is_lt));
    }
    for name in ["string>", "string-greaterp"] {
        cx.defun(name, 2, Some(2), |cx, a| compare(cx, a, Ordering::is_gt));
    }

    cx.defun("upcase", 1, Some(1), |cx, a| {
        convert(cx, a[0], |s| s.to_uppercase())
    });
    cx.defun("downcase", 1, Some(1), |cx, a| {
        convert(cx, a[0], |s| s.to_lowercase())
    });
    cx.defun("capitalize", 1, Some(1), |cx, a| {
        convert(cx, a[0], capitalize)
    });

    cx.defun("string-prefix-p", 2, Some(3), |cx, a| {
        affix(cx, a, |s, prefix| s.starts_with(prefix))
    });
    cx.defun("string-suffix-p", 2, Some(3), |cx, a| {
        affix(cx, a, |s, suffix| s.ends_with(suffix))
    });
    cx.defun("string-search", 2, Some(3), search);
    cx.defun("string-replace", 3, Some(3), replace);
    cx.defun("string-trim", 1, Some(1), |cx, a| {
        Ok(cx.heap.string(string(cx, a[0])?.trim_matches(BLANK)))
    });
    cx.defun("string-trim-left", 1, Some(1), |cx, a| {
        Ok(cx.heap.string(string(cx, a[0])?.trim_start_matches(BLANK)))
    });
    cx.defun("string-trim-right", 1, Some(1), |cx, a| {
        Ok(cx.heap.string(string(cx, a[0])?.trim_end_matches(BLANK)))
    });

    cx.defun("format", 1, None, |cx, a| {
        Ok(cx.heap.string(&format::format(cx, a)?))
    });
    cx.defun("prin1-to-string", 1, Some(2), |cx, a| {
        let no_escape = !arg(a, 1).is_nil();
        let print = if no_escape { princ } else { prin1 };
        Ok(cx.heap.string(&print(&cx.heap, a[0])))
    });
}

/// Add the characters of the sequence `seq` to `out`.
pub(super) fn append(cx: &Ctx, out: &mut String, seq: Value) -> Result<(), Exit> {
    if let Some(s) = cx.heap.as_str(seq) {
        out.push_str(s);
        return Ok(());
    }
    each(cx, seq, |v| {
        out.push(character(cx, v)?);
        Ok(())
    })
}

/// Character `index` of `s`.
pub(super) fn char_at(s: &str, index: usize) -> Option<char> {
    s[byte_offset(s, index)?..].chars().next()
}

/// The number of characters in `s`.
pub(super) fn char_count(s: &str) -> usize {
    s.chars().count()
}

/// Where character `index` of `s` starts; the end, for the index just past
/// the last one.
fn byte_offset(s: &str, index: usize) -> Option<usize> {
    if s.is_ascii() {
        return (index <= s.len()).then_some(index);
    }
    let starts = s.char_indices().map(|(at, _)| at);
    starts.chain([s.len()]).nth(index)
}

/// `(substring SEQUENCE &optional FROM TO)`: the part of a string or
/// vector from FROM up to TO, which count from the end if negative.
fn substring(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    if let Some(elements) = cx.heap.as_vector(a[0]) {
        let (from, to) = range(cx, a, elements.len())?;
        let part: Vec<Value> = elements[from..to].iter().map(|e| e.get()).collect();
        return Ok(cx.heap.vector(&part));
    }
    let Some(s) = cx.heap.as_str(a[0]) else {
        return Err(cx.wrong_type(cx.syms.arrayp, a[0]));
    };
    let (from, to) = range(cx, a, char_count(s))?;
    let from = byte_offset(s, from).expect("in range");
    let to = byte_offset(s, to).expect("in range");
    Ok(cx.heap.string(&s[from..to]))
}

/// The arguments FROM and TO (the second and third), for a sequence (the
/// first) of length `len`.
fn range(cx: &Ctx, a: &[Value], len: usize) -> Result<(usize, usize), Exit> {
    let index = |v: Value, default: usize| {
        if v.is_nil() {
            return Ok(Some(default));
        }
        let n = integer(cx, v)?;
        let n = if n < 0 { n + len as i64 } else { n };
        Ok(usize::try_from(n).ok())
    };
    match (index(arg(a, 1), 0)?, index(arg(a, 2), len)?) {
        (Some(from), Some(to)) if from <= to && to <= len => Ok((from, to)),
        _ => Err(out_of_range(cx, &[a[0], arg(a, 1), arg(a, 2)])),
    }
}

/// `v` as text to compare: a string, or a symbol's name.
fn text(cx: &Ctx, v: Value) -> Result<&str, Exit> {
    match cx.heap.as_symbol(v) {
        Some(sym) => Ok(sym.name()),
        None => string(cx, v),
    }
}

/// Compare by code points, which is how UTF-8's bytes order.
fn compare(cx: &Ctx, a: &[Value], ok: fn(Ordering) -> bool) -> Result<Value, Exit> {
    Ok(boolean(ok(text(cx, a[0])?.cmp(text(cx, a[1])?))))
}

/// Convert the case of a string, or of a character (which stays itself if
/// the result isn't one character).
fn convert(cx: &Ctx, v: Value, f: fn(&str) -> String) -> Result<Value, Exit> {
    let Some(c) = as_char(v) else {
        return Ok(cx.heap.string(&f(string(cx, v)?)));
    };
    let converted = f(&c.to_string());
    let mut chars = converted.chars();
    Ok(match (chars.next(), chars.next()) {
        (Some(c), None) => char_value(c),
        _ => v,
    })
}

/// Each word (a run of letters and digits) with its first character in
/// upper case and the rest in lower.
fn capitalize(s: &str) -> String {
    let mut out = String::new();
    let mut in_word = false;
    for c in s.chars() {
        if in_word {
            out.extend(c.to_lowercase());
        } else {
            out.extend(c.to_uppercase());
        }
        in_word = c.is_alphanumeric();
    }
    out
}

/// `(string-prefix-p PREFIX STRING &optional IGNORE-CASE)` and
/// `string-suffix-p`; `test` takes the string first.
fn affix(cx: &Ctx, a: &[Value], test: fn(&str, &str) -> bool) -> Result<Value, Exit> {
    let (affix, s) = (string(cx, a[0])?, string(cx, a[1])?);
    let ignore_case = !arg(a, 2).is_nil();
    Ok(boolean(if ignore_case {
        test(&s.to_lowercase(), &affix.to_lowercase())
    } else {
        test(s, affix)
    }))
}

/// `(string-search NEEDLE HAYSTACK &optional START)`: the index of the
/// first NEEDLE from START on, or `nil`.
fn search(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let (needle, haystack) = (string(cx, a[0])?, string(cx, a[1])?);
    let start = match arg(a, 2) {
        Value::NIL => 0,
        v => integer(cx, v)?,
    };
    let start = usize::try_from(start).ok();
    let Some(from) = start.and_then(|start| byte_offset(haystack, start)) else {
        return Err(out_of_range(cx, &[a[1], a[2]]));
    };
    Ok(match haystack[from..].find(needle) {
        Some(at) => count_value(char_count(&haystack[..from + at])),
        None => Value::NIL,
    })
}

/// `(string-replace FROM TO STRING)`.
fn replace(cx: &Ctx, a: &[Value]) -> Result<Value, Exit> {
    let (from, to, s) = (string(cx, a[0])?, string(cx, a[1])?, string(cx, a[2])?);
    if from.is_empty() {
        return Err(cx.error("Can't replace an empty string"));
    }
    Ok(cx.heap.string(&s.replace(from, to)))
}
