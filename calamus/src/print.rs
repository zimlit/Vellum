//! The printer: Lisp data back to text.
//!
//! [`prin1`] writes text the reader reads back as an equal object: strings
//! quoted, symbols escaped where they'd otherwise read as something else.
//! [`princ`] writes for people: strings and symbol names as they are.
//!
//! - Floats print in the shortest form that reads back exactly: decimal
//!   from 1e-6 to below 1e21 (always with a `.`), otherwise with an
//!   exponent (`1e+21`, `1.5e-07`); infinities and NaN as `1.0e+INF`,
//!   `0.0e+NaN`.
//! - `(quote x)`, `(function x)` and the backquote forms print as `'x`,
//!   `#'x`, `` `x ``, `,x`, `,@x`.
//! - Circular structure prints as `#N` instead of forever, as Emacs does:
//!   a list or vector inside itself is `#N`, N counting levels from the
//!   outermost one being printed (`(1 2 . #0)`), and a list whose tail
//!   loops back into its middle ends `. #N`, N counting elements. Neither
//!   reads back.
//! - Nesting deeper than [`MAX_DEPTH`] prints as `...`.
//! - Functions print as `#<subr car>` or `#<function foo>`, which don't
//!   read back.

use std::fmt::Write;

use crate::heap::{Heap, Type};
use crate::reader::{is_delimiter, number_syntax};
use crate::value::Value;

pub const MAX_DEPTH: usize = 512;

/// `v` as the reader would read it back.
pub fn prin1(heap: &Heap, v: Value) -> String {
    Printer::new(heap, true).run(v)
}

/// `v` for people: strings without quotes, symbols without escapes.
pub fn princ(heap: &Heap, v: Value) -> String {
    Printer::new(heap, false).run(v)
}

struct Printer<'h> {
    heap: &'h Heap,
    escape: bool,
    out: String,
    /// The lists and vectors being printed, outermost first.
    stack: Vec<Value>,
}

impl<'h> Printer<'h> {
    fn new(heap: &'h Heap, escape: bool) -> Self {
        Printer {
            heap,
            escape,
            out: String::new(),
            stack: Vec::new(),
        }
    }

    fn run(mut self, v: Value) -> String {
        self.print(v);
        self.out
    }

    fn print(&mut self, v: Value) {
        match self.heap.type_of(v) {
            Type::Fixnum => write!(self.out, "{}", v.as_fixnum().unwrap()).unwrap(),
            Type::Float => self
                .out
                .push_str(&float_to_string(self.heap.as_float(v).unwrap())),
            Type::Symbol => self.symbol(v),
            Type::String => self.string(v),
            Type::Cons => self.list(v),
            Type::Vector => self.vector(v),
            Type::Function => self.function(v),
            Type::Code => self.out.push_str("#<code>"),
        }
    }

    /// `#<subr car>` for a primitive, `#<function foo>` for compiled code
    /// (no name if it has none). Neither reads back.
    fn function(&mut self, v: Value) {
        let (f, _) = self.heap.as_function(v).unwrap();
        let kind = if f.primitive.is_some() {
            "subr"
        } else {
            "function"
        };
        write!(self.out, "#<{kind}").unwrap();
        let name = f.name.get();
        if !name.is_nil() {
            self.out.push(' ');
            self.symbol(name);
        }
        self.out.push('>');
    }

    fn symbol(&mut self, v: Value) {
        let name = self.heap.symbol_name(v).unwrap();
        if !self.escape {
            self.out.push_str(name);
            return;
        }
        if name.is_empty() {
            self.out.push_str("##");
            return;
        }
        // A name that reads as a number or a lone dot needs its first
        // character escaped, and so does one starting with `?` or `#`,
        // which start other syntax there.
        let escape_first = number_syntax(name).is_some() || name == ".";
        for (i, c) in name.chars().enumerate() {
            let first = i == 0 && (escape_first || c == '?' || c == '#');
            if first || is_delimiter(c) || c == '\\' {
                self.out.push('\\');
            }
            self.out.push(c);
        }
    }

    fn string(&mut self, v: Value) {
        let s = self.heap.as_str(v).unwrap();
        if !self.escape {
            self.out.push_str(s);
            return;
        }
        self.out.push('"');
        for c in s.chars() {
            if c == '"' || c == '\\' {
                self.out.push('\\');
            }
            self.out.push(c);
        }
        self.out.push('"');
    }

    /// Start printing a list or vector. False, after printing what stands
    /// in for it, if it's already being printed (a cycle) or too deep.
    fn enter(&mut self, v: Value) -> bool {
        if let Some(level) = self.stack.iter().position(|&s| s == v) {
            write!(self.out, "#{level}").unwrap();
            return false;
        }
        if self.stack.len() >= MAX_DEPTH {
            self.out.push_str("...");
            return false;
        }
        self.stack.push(v);
        true
    }

    fn list(&mut self, v: Value) {
        if !self.enter(v) {
            return;
        }
        if let Some((prefix, arg)) = self.shorthand(v) {
            self.out.push_str(prefix);
            self.print(arg);
            self.stack.pop();
            return;
        }
        self.out.push('(');
        // `slow` trails at half speed; if the tail loops, it's caught.
        let (mut cell, mut slow, mut slow_index, mut n) = (v, v, 0, 0);
        loop {
            let cons = self.heap.as_cons(cell).unwrap();
            self.print(cons.car());
            let next = cons.cdr();
            n += 1;
            if n % 2 == 0 {
                slow = self.heap.as_cons(slow).unwrap().cdr();
                slow_index += 1;
            }
            if next.is_nil() {
                break;
            }
            if self.heap.as_cons(next).is_none() {
                self.out.push_str(" . ");
                self.print(next);
                break;
            }
            if let Some(level) = self.stack.iter().position(|&s| s == next) {
                write!(self.out, " . #{level}").unwrap();
                break;
            }
            if next == slow {
                write!(self.out, " . #{slow_index}").unwrap();
                break;
            }
            self.out.push(' ');
            cell = next;
        }
        self.out.push(')');
        self.stack.pop();
    }

    /// `'x` and friends: the prefix and `x`, if `v` is such a form.
    fn shorthand(&self, v: Value) -> Option<(&'static str, Value)> {
        let cons = self.heap.as_cons(v)?;
        let sym = self.heap.as_symbol(cons.car())?;
        if !sym.is_interned() {
            return None;
        }
        let prefix = match sym.name() {
            "quote" => "'",
            "function" => "#'",
            "`" => "`",
            "," => ",",
            ",@" => ",@",
            _ => return None,
        };
        let rest = self.heap.as_cons(cons.cdr())?;
        rest.cdr().is_nil().then_some((prefix, rest.car()))
    }

    fn vector(&mut self, v: Value) {
        if !self.enter(v) {
            return;
        }
        self.out.push('[');
        let elements = self.heap.as_vector(v).unwrap();
        for (i, element) in elements.iter().enumerate() {
            if i > 0 {
                self.out.push(' ');
            }
            self.print(element.get());
        }
        self.out.push(']');
        self.stack.pop();
    }
}

/// The shortest text that reads back as exactly `x`.
pub(crate) fn float_to_string(x: f64) -> String {
    let sign = if x.is_sign_negative() { "-" } else { "" };
    if x.is_nan() {
        return format!("{sign}0.0e+NaN");
    }
    if x.is_infinite() {
        return format!("{sign}1.0e+INF");
    }
    // Rust's `{:e}` gives the shortest digits that round-trip.
    let scientific = format!("{:e}", x.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap();
    let exponent: i32 = exponent.parse().unwrap();
    if !(-6..21).contains(&exponent) {
        let exponent_sign = if exponent < 0 { '-' } else { '+' };
        return format!("{sign}{mantissa}e{exponent_sign}{:02}", exponent.abs());
    }
    let digits: String = mantissa.chars().filter(|&c| c != '.').collect();
    let body = if exponent >= 0 {
        let point = exponent as usize + 1;
        if digits.len() > point {
            format!("{}.{}", &digits[..point], &digits[point..])
        } else {
            format!("{digits}{}.0", "0".repeat(point - digits.len()))
        }
    } else {
        format!("0.{}{digits}", "0".repeat((-exponent - 1) as usize))
    };
    format!("{sign}{body}")
}

#[cfg(test)]
mod tests;
