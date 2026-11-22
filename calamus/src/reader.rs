//! The reader: calamus source text to Lisp data.
//!
//! The syntax follows Emacs Lisp's, minus what calamus doesn't have:
//! - integers `42 -7 +3 1.` (a trailing dot still means an integer),
//!   `#x1f #o17 #b101 #24r1k`; past the fixnum range is an error (no
//!   bignums);
//! - floats `1.5 .5 1e3 -0.0 1.0e+INF 0.0e+NaN`;
//! - symbols: any other token. `\` makes the next character part of the
//!   name (`\1`, `foo\ bar`); `#:foo` is an uninterned symbol and `##` the
//!   symbol with the empty name;
//! - strings `"..."`, and characters `?a ?\n ?\C-x ?\M-a`, which are
//!   integers;
//! - `( ... )`, `(a . b)`, vectors `[ ... ]`, `'x` `` `x `` `,x` `,@x`
//!   `#'x`, and `;` comments.
//!
//! Escapes in strings and characters: `\a \b \d \e \f \n \r \t \v \s`,
//! `\NNN` (octal), `\xH...`, `\uHHHH`, `\UHHHHHHHH`, `\N{U+H...}`, and
//! control, `\C-x` or `\^x`. Characters also take the modifiers `\M-`
//! `\S-` `\H-` `\s-` `\A-`. In a string a `\` before a newline or a space
//! is dropped, so `"\x41\ b"` is `"Ab"`. Any other escaped character is
//! itself.
//!
//! Strings are UTF-8 and hold only Unicode characters (Emacs's raw bytes
//! aren't supported).
//!
//! Every list read has its position (the line and column of its opening
//! parenthesis or quote character) recorded for error messages, keyed by
//! its first cons: [`Reader::position`]. Positions stay right while the
//! forms read are alive.

use std::collections::HashMap;
use std::fmt;

use crate::heap::{Heap, Root};
use crate::value::{MOST_POSITIVE_FIXNUM, Value};

/// How deep lists and vectors may nest, so that reading (which recurses)
/// can't overflow the stack.
pub const MAX_DEPTH: usize = 512;

const ALT: i64 = 1 << 22;
const SUPER: i64 = 1 << 23;
const HYPER: i64 = 1 << 24;
const SHIFT: i64 = 1 << 25;
const CTRL: i64 = 1 << 26;
const META: i64 = 1 << 27;
const MODIFIERS: i64 = 0x3f << 22;

/// A place in the text: line and column, both from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

impl fmt::Display for Pos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.col)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadError {
    pub pos: Pos,
    pub message: String,
    /// The input ended in the middle of something: more text could make
    /// it valid (for a REPL deciding whether to read another line).
    pub incomplete: bool,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.pos, self.message)
    }
}

impl std::error::Error for ReadError {}

/// Reads forms one after another from a text.
pub struct Reader<'h, 's> {
    heap: &'h Heap,
    src: &'s str,
    /// Byte offset of the next character.
    at: usize,
    line: u32,
    col: u32,
    positions: HashMap<Value, Pos>,
    /// Where the form `read` last returned starts.
    start: Pos,
}

impl<'h, 's> Reader<'h, 's> {
    pub fn new(heap: &'h Heap, src: &'s str) -> Self {
        Reader {
            heap,
            src,
            at: 0,
            line: 1,
            col: 1,
            positions: HashMap::new(),
            start: Pos { line: 1, col: 1 },
        }
    }

    /// The next form, or `None` at the end of the text.
    pub fn read(&mut self) -> Result<Option<Root<'h>>, ReadError> {
        self.skip_space();
        if self.peek().is_none() {
            return Ok(None);
        }
        self.start = self.pos();
        self.form(0).map(Some)
    }

    /// Where the list `form` was read.
    pub fn position(&self, form: Value) -> Option<Pos> {
        self.positions.get(&form).copied()
    }

    /// Where the form [`Reader::read`] last returned starts (lists have
    /// [`Reader::position`]; this is for atoms).
    pub fn start(&self) -> Pos {
        self.start
    }

    /// Where the next character is.
    pub fn pos(&self) -> Pos {
        Pos {
            line: self.line,
            col: self.col,
        }
    }

    /// One form; the next character is its first.
    fn form(&mut self, depth: usize) -> Result<Root<'h>, ReadError> {
        let start = self.pos();
        if depth > MAX_DEPTH {
            return Err(self.error(start, "nesting too deep"));
        }
        let c = self.peek().expect("callers check for the end");
        match c {
            ')' | ']' => return Err(self.error(start, format!("unexpected `{c}`"))),
            '(' | '[' | '\'' | '`' | ',' | '"' | '?' | '#' => {
                self.next();
            }
            // `atom` reads the token from its first character.
            _ => return self.atom(start),
        }
        match c {
            '(' => self.list(start, depth),
            '[' => self.vector(start, depth),
            '\'' => self.wrap("'", "quote", start, depth),
            '`' => self.wrap("`", "`", start, depth),
            ',' if self.peek() == Some('@') => {
                self.next();
                self.wrap(",@", ",@", start, depth)
            }
            ',' => self.wrap(",", ",", start, depth),
            '"' => self.string(start),
            '?' => self.character(start),
            _ => self.hash(start, depth),
        }
    }

    /// The rest of a list after `(`.
    fn list(&mut self, start: Pos, depth: usize) -> Result<Root<'h>, ReadError> {
        let mut items = Vec::new();
        let mut tail = None;
        loop {
            self.skip_space();
            match self.peek() {
                None => return Err(self.unclosed("list", start)),
                Some(')') => {
                    self.next();
                    break;
                }
                Some(']') => {
                    return Err(self.error(
                        self.pos(),
                        format!("expected `)` to close the list opened at {start}, found `]`"),
                    ));
                }
                Some('.') if self.dot_alone() => {
                    let dot = self.pos();
                    self.next();
                    if items.is_empty() {
                        return Err(self.error(dot, "nothing before `.`"));
                    }
                    self.skip_space();
                    if matches!(self.peek(), None | Some(')' | ']')) {
                        return Err(self.error(dot, "nothing after `.`"));
                    }
                    tail = Some(self.form(depth + 1)?);
                    self.skip_space();
                    match self.peek() {
                        Some(')') => {
                            self.next();
                            break;
                        }
                        None => return Err(self.unclosed("list", start)),
                        Some(_) => {
                            return Err(self.error(self.pos(), "more than one object after `.`"));
                        }
                    }
                }
                Some(_) => items.push(self.form(depth + 1)?),
            }
        }
        let items: Vec<Value> = items.iter().map(Root::get).collect();
        let tail = tail.as_ref().map_or(Value::NIL, Root::get);
        let list = self.heap.list_star(&items, tail);
        if list != Value::NIL {
            self.positions.insert(list, start);
        }
        Ok(self.heap.root(list))
    }

    /// The rest of a vector after `[`.
    fn vector(&mut self, start: Pos, depth: usize) -> Result<Root<'h>, ReadError> {
        let mut items = Vec::new();
        loop {
            self.skip_space();
            match self.peek() {
                None => return Err(self.unclosed("vector", start)),
                Some(']') => {
                    self.next();
                    break;
                }
                Some(')') => {
                    return Err(self.error(
                        self.pos(),
                        format!("expected `]` to close the vector opened at {start}, found `)`"),
                    ));
                }
                Some(_) => items.push(self.form(depth + 1)?),
            }
        }
        let items: Vec<Value> = items.iter().map(Root::get).collect();
        Ok(self.heap.root(self.heap.vector(&items)))
    }

    /// `(name form)` for the form after a prefix such as `'`.
    fn wrap(
        &mut self,
        prefix: &str,
        name: &str,
        start: Pos,
        depth: usize,
    ) -> Result<Root<'h>, ReadError> {
        self.skip_space();
        if matches!(self.peek(), None | Some(')' | ']')) {
            return Err(self.error(start, format!("nothing after `{prefix}`")));
        }
        let inner = self.form(depth + 1)?;
        let name = self.heap.intern(name);
        let form = self.heap.list(&[name, inner.get()]);
        self.positions.insert(form, start);
        Ok(self.heap.root(form))
    }

    /// A number or a symbol.
    fn atom(&mut self, start: Pos) -> Result<Root<'h>, ReadError> {
        let (token, escaped) = self.token()?;
        if escaped {
            return Ok(self.heap.root(self.heap.intern(&token)));
        }
        if token == "." {
            return Err(self.error(start, "`.` outside a list"));
        }
        match number_syntax(&token) {
            Some(Number::Int(n)) => self.fixnum(n, start, &token),
            Some(Number::Float(x)) => Ok(self.heap.root(self.heap.float(x))),
            None => Ok(self.heap.root(self.heap.intern(&token))),
        }
    }

    fn fixnum(&self, n: i128, start: Pos, token: &str) -> Result<Root<'h>, ReadError> {
        match i64::try_from(n).ok().and_then(Value::fixnum) {
            Some(v) => Ok(self.heap.root(v)),
            None => Err(self.error(
                start,
                format!(
                    "integer `{token}` is out of range (there are no bignums; \
                     most-positive-fixnum is {MOST_POSITIVE_FIXNUM})"
                ),
            )),
        }
    }

    /// A symbol's or number's characters, up to a delimiter, and whether
    /// any was escaped with `\`.
    fn token(&mut self) -> Result<(String, bool), ReadError> {
        let mut token = String::new();
        let mut escaped = false;
        while let Some(c) = self.peek() {
            if is_delimiter(c) {
                break;
            }
            let at = self.pos();
            self.next();
            if c == '\\' {
                let Some(c) = self.next() else {
                    return Err(self.end_of_input(at, "end of input after `\\`"));
                };
                token.push(c);
                escaped = true;
            } else {
                token.push(c);
            }
        }
        Ok((token, escaped))
    }

    /// The rest of a string after `"`.
    fn string(&mut self, start: Pos) -> Result<Root<'h>, ReadError> {
        let mut s = String::new();
        loop {
            let at = self.pos();
            match self.next() {
                None => return Err(self.end_of_input(start, "end of input inside a string")),
                Some('"') => break,
                Some('\\') => {
                    let Some(code) = self.escape(true, at)? else {
                        continue;
                    };
                    let c = u32::try_from(code).ok().and_then(char::from_u32);
                    match c {
                        Some(c) if code & MODIFIERS == 0 => s.push(c),
                        _ => return Err(self.error(at, "not a valid character in a string")),
                    }
                }
                Some(c) => s.push(c),
            }
        }
        Ok(self.heap.root(self.heap.string(&s)))
    }

    /// The rest of a character after `?`.
    fn character(&mut self, start: Pos) -> Result<Root<'h>, ReadError> {
        let code = match self.next() {
            None => return Err(self.end_of_input(start, "end of input after `?`")),
            Some('\\') => self
                .escape(false, start)?
                .expect("only strings drop escapes"),
            Some(c) => c as i64,
        };
        if self.peek().is_some_and(|c| !is_delimiter(c)) {
            return Err(self.error(
                start,
                "invalid character syntax: a character must end at a delimiter",
            ));
        }
        Ok(self
            .heap
            .root(Value::fixnum(code).expect("characters fit a fixnum")))
    }

    /// The character after a `\`, with any modifier bits; `None` for the
    /// escapes a string drops.
    fn escape(&mut self, in_string: bool, at: Pos) -> Result<Option<i64>, ReadError> {
        let Some(c) = self.next() else {
            return Err(self.end_of_input(at, "end of input after `\\`"));
        };
        let modifier = match c {
            'M' => META,
            'S' => SHIFT,
            'H' => HYPER,
            'A' => ALT,
            's' => SUPER,
            _ => 0,
        };
        // In a string `\s-` is a space and a hyphen; the other modifiers
        // aren't allowed there.
        if modifier != 0 && self.peek() == Some('-') && !(in_string && c == 's') {
            if in_string {
                return Err(self.error(at, format!("`\\{c}-` isn't allowed in a string")));
            }
            self.next();
            return Ok(Some(self.modified(in_string, at)? | modifier));
        }
        let code = match c {
            'a' => 7,
            'b' => 8,
            'd' => 127,
            'e' => 27,
            'f' => 12,
            'n' => 10,
            'r' => 13,
            't' => 9,
            'v' => 11,
            's' => 32,
            '\n' | ' ' if in_string => return Ok(None),
            'x' => self.hex(at, 1, usize::MAX, "x")?,
            'u' => self.hex(at, 4, 4, "u")?,
            'U' => self.hex(at, 8, 8, "U")?,
            'N' => self.named(at)?,
            '0'..='7' => {
                let mut n = i64::from(c.to_digit(8).unwrap());
                for _ in 0..2 {
                    let Some(d) = self.peek().and_then(|c| c.to_digit(8)) else {
                        break;
                    };
                    self.next();
                    n = n * 8 + i64::from(d);
                }
                n
            }
            'C' if self.peek() == Some('-') => {
                self.next();
                self.control(in_string, at)?
            }
            '^' => self.control(in_string, at)?,
            c => c as i64,
        };
        Ok(Some(code))
    }

    /// The character a modifier applies to (after `\C-`, `\M-`, ...).
    fn modified(&mut self, in_string: bool, at: Pos) -> Result<i64, ReadError> {
        match self.next() {
            None => Err(self.end_of_input(at, "end of input inside a character")),
            Some('\\') => self
                .escape(in_string, at)?
                .ok_or_else(|| self.error(at, "a modifier needs a character")),
            Some(c) => Ok(c as i64),
        }
    }

    fn control(&mut self, in_string: bool, at: Pos) -> Result<i64, ReadError> {
        let c = control(self.modified(in_string, at)?);
        if in_string && c & MODIFIERS != 0 {
            return Err(self.error(at, "that control character can't be in a string"));
        }
        Ok(c)
    }

    /// Between `min` and `max` hex digits, a Unicode code point.
    fn hex(&mut self, at: Pos, min: usize, max: usize, escape: &str) -> Result<i64, ReadError> {
        let mut n: i64 = 0;
        let mut count = 0;
        while count < max {
            let Some(d) = self.peek().and_then(|c| c.to_digit(16)) else {
                break;
            };
            self.next();
            n = n.saturating_mul(16).saturating_add(i64::from(d));
            count += 1;
        }
        if count < min {
            let message = if min == max {
                format!("`\\{escape}` needs {min} hex digits")
            } else {
                format!("`\\{escape}` needs hex digits")
            };
            return Err(self.error(at, message));
        }
        if n > 0x10_ffff {
            return Err(self.error(at, format!("`\\{escape}`: not a Unicode character")));
        }
        Ok(n)
    }

    /// `{U+H...}` after `\N`. Character names aren't supported.
    fn named(&mut self, at: Pos) -> Result<i64, ReadError> {
        let message = "only `\\N{U+XXXX}` is supported, not character names";
        for want in ['{', 'U', '+'] {
            if self.next() != Some(want) {
                return Err(self.error(at, message));
            }
        }
        let n = self.hex(at, 1, 8, "N{U+...}")?;
        if self.next() != Some('}') {
            return Err(self.error(at, message));
        }
        Ok(n)
    }

    /// The rest of a `#` form.
    fn hash(&mut self, start: Pos, depth: usize) -> Result<Root<'h>, ReadError> {
        let radix = match self.peek() {
            Some('\'') => {
                self.next();
                return self.wrap("#'", "function", start, depth);
            }
            Some(':') => {
                self.next();
                let (name, _) = self.token()?;
                return Ok(self.heap.root(self.heap.make_symbol(&name)));
            }
            Some('#') => {
                self.next();
                return Ok(self.heap.root(self.heap.intern("")));
            }
            Some('x' | 'X') => 16,
            Some('o' | 'O') => 8,
            Some('b' | 'B') => 2,
            Some(c) if c.is_ascii_digit() => {
                let mut radix: u32 = 0;
                while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
                    self.next();
                    radix = radix.saturating_mul(10).saturating_add(d);
                }
                if !matches!(self.peek(), Some('r' | 'R')) || !(2..=36).contains(&radix) {
                    return Err(self.error(start, "expected a radix from 2 to 36: `#NrDIGITS`"));
                }
                radix
            }
            _ => return Err(self.error(start, "invalid `#` syntax")),
        };
        self.next(); // The x, o, b or r.
        let (token, escaped) = self.token()?;
        let digits = token.strip_prefix(['+', '-']).unwrap_or(&token);
        let bad = || self.error(start, format!("invalid base-{radix} integer `{token}`"));
        if escaped || digits.is_empty() {
            return Err(bad());
        }
        let mut n: i128 = 0;
        for c in digits.chars() {
            let d = c.to_digit(radix).ok_or_else(bad)?;
            n = n.saturating_mul(radix.into()).saturating_add(d.into());
        }
        if token.starts_with('-') {
            n = -n;
        }
        self.fixnum(n, start, &token)
    }

    /// Whether the next `.` stands alone (the dot of a dotted list), not
    /// starting a token like `.5`.
    fn dot_alone(&self) -> bool {
        let mut rest = self.src[self.at..].chars();
        rest.next() == Some('.') && rest.next().is_none_or(is_delimiter)
    }

    fn skip_space(&mut self) {
        while let Some(c) = self.peek() {
            if c == ';' {
                while self.next().is_some_and(|c| c != '\n') {}
            } else if c.is_whitespace() {
                self.next();
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.at..].chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }

    fn unclosed(&self, what: &str, start: Pos) -> ReadError {
        self.end_of_input(
            self.pos(),
            format!("end of input inside a {what} opened at {start}"),
        )
    }

    fn error(&self, pos: Pos, message: impl Into<String>) -> ReadError {
        ReadError {
            pos,
            message: message.into(),
            incomplete: false,
        }
    }

    fn end_of_input(&self, pos: Pos, message: impl Into<String>) -> ReadError {
        ReadError {
            incomplete: true,
            ..self.error(pos, message)
        }
    }
}

/// Characters that end a token.
pub(crate) fn is_delimiter(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | '"' | ';' | '\'' | '`' | ',')
}

/// Emacs's control rule: letters and `@`..`_` become ASCII control
/// characters, `?` becomes DEL, anything else gets the control modifier
/// bit.
fn control(c: i64) -> i64 {
    let base = c & !MODIFIERS;
    let mods = c & MODIFIERS;
    if base == '?' as i64 {
        127 | mods
    } else if base >= 128 {
        c | CTRL
    } else if (0o101..=0o132).contains(&(base & 0o137)) || (0o100..=0o137).contains(&base) {
        (base & 0o37) | mods
    } else {
        c | CTRL
    }
}

/// What a token means if it's a number.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Number {
    /// Possibly out of the fixnum range (saturated if very long).
    Int(i128),
    Float(f64),
}

/// The number a token spells, or `None` if it's a symbol.
pub(crate) fn number_syntax(token: &str) -> Option<Number> {
    let (negative, body) = match token.as_bytes().first() {
        Some(b'+') => (false, &token[1..]),
        Some(b'-') => (true, &token[1..]),
        _ => (false, token),
    };
    let digits = &body[..body.bytes().take_while(u8::is_ascii_digit).count()];
    let mut rest = &body[digits.len()..];
    if !digits.is_empty() && (rest.is_empty() || rest == ".") {
        let mut n: i128 = 0;
        for d in digits.bytes() {
            n = n.saturating_mul(10).saturating_add(i128::from(d - b'0'));
        }
        return Some(Number::Int(if negative { -n } else { n }));
    }
    let mut fraction = "";
    if let Some(after) = rest.strip_prefix('.') {
        fraction = &after[..after.bytes().take_while(u8::is_ascii_digit).count()];
        rest = &after[fraction.len()..];
    }
    if digits.is_empty() && fraction.is_empty() {
        return None;
    }
    match rest.as_bytes().first() {
        None if fraction.is_empty() => return None,
        None => {}
        Some(b'e' | b'E') => {
            let exponent = &rest[1..];
            let special = match exponent {
                "+INF" => Some(f64::INFINITY),
                "+NaN" => Some(f64::NAN),
                _ => None,
            };
            if let Some(x) = special {
                return Some(Number::Float(if negative { -x } else { x }));
            }
            let exponent_digits = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
            if exponent_digits.is_empty() || !exponent_digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
        }
        Some(_) => return None,
    }
    token
        .strip_prefix('+')
        .unwrap_or(token)
        .parse()
        .ok()
        .map(Number::Float)
}

#[cfg(test)]
mod tests;
