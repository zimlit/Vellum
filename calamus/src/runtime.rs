//! The runtime: the state compiled code runs against, how functions call
//! each other, how errors travel, and the API for Rust.
//!
//! # Calling convention
//!
//! Every function, compiled or primitive, has the same machine-level
//! signature ([`Entry`]):
//!
//! ```text
//! extern "sysv64" fn(cx: *const Ctx, args: *mut Value, nargs: usize) -> Value
//! ```
//!
//! `args[0..nargs]` are the arguments and `args[-1]` is the function being
//! called, all in slots of the caller's Lisp stack frame (`stack.rs`), so
//! they stay rooted for the whole call. The callee checks the number of
//! arguments itself. A function object's `entry` is where to call; a
//! primitive's entry is [`subr`], which finds the Rust function in the
//! object at `args[-1]`.
//!
//! # Non-local exits
//!
//! Unwinding across JIT frames and Rust frames with `longjmp` would skip
//! Rust destructors, which is unsound, so errors travel by return value
//! instead. A function that signals stores the condition in the [`Ctx`]
//! and returns [`Value::EXIT`]; compiled code compares every call's result
//! with it and, if equal, returns it in turn. In Rust the same thing is
//! `Result<Value, Exit>`: [`Exit`] says an exit is under way and the
//! details are in the runtime, so `?` passes it on.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::ops::Deref;
use std::path::Path;
use std::rc::Rc;

use crate::compile::{self, INLINE, Inline, Special};
use crate::heap::{Heap, Root};
use crate::object::{Function, MANY};
use crate::print::{prin1, princ};
use crate::reader::{Pos, Reader};
use crate::value::Value;

/// A primitive: a function written in Rust. The arguments are rooted
/// (they're in the caller's Lisp stack slots) for as long as it runs.
pub type Primitive = fn(&Ctx, &[Value]) -> Result<Value, Exit>;

/// The machine-level signature of every function (see the module docs).
pub(crate) type Entry = unsafe extern "sysv64" fn(*const Ctx, *mut Value, usize) -> Value;

/// A non-local exit is under way: an error was signaled, and its details
/// are in the runtime. Pass it on with `?`.
#[must_use]
#[derive(Debug)]
pub struct Exit(());

/// Where in the source something happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub file: Option<Rc<str>>,
    pub pos: Pos,
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(file) = &self.file {
            write!(f, "{file}:")?;
        }
        write!(f, "{}", self.pos)
    }
}

/// An error that reached Rust: a Lisp error nothing handled, or a syntax
/// error in the source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// The condition, printed: `(void-variable foo)`.
    pub condition: String,
    /// What Emacs would say: `Symbol's value as variable is void: foo`.
    pub message: String,
    /// The innermost form being evaluated that has a known position.
    pub location: Option<Location>,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(location) = &self.location {
            write!(f, "{location}: ")?;
        }
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

macro_rules! symbols {
    ($($field:ident = $name:literal,)*) => {
        /// Symbols the runtime and compiler refer to. Interned, so they
        /// live as long as the heap.
        pub(crate) struct Syms {
            $(pub(crate) $field: Value,)*
        }

        impl Syms {
            fn new(heap: &Heap) -> Syms {
                Syms { $($field: heap.intern($name),)* }
            }
        }
    };
}

symbols! {
    error_conditions = "error-conditions",
    error_message = "error-message",
    error = "error",
    void_variable = "void-variable",
    void_function = "void-function",
    invalid_function = "invalid-function",
    cyclic_function_indirection = "cyclic-function-indirection",
    setting_constant = "setting-constant",
    wrong_number_of_arguments = "wrong-number-of-arguments",
    wrong_type_argument = "wrong-type-argument",
    overflow_error = "overflow-error",
    excessive_lisp_nesting = "excessive-lisp-nesting",
    listp = "listp",
    symbolp = "symbolp",
    numberp = "number-or-marker-p",
    lambda = "lambda",
    funcall = "funcall",
    and_optional = "&optional",
    and_rest = "&rest",
}

/// The standard errors: each one's conditions (itself first) and message.
const ERRORS: &[(&[&str], &str)] = &[
    (&["error"], "error"),
    (
        &["void-variable", "error"],
        "Symbol's value as variable is void",
    ),
    (
        &["void-function", "error"],
        "Symbol's function definition is void",
    ),
    (&["invalid-function", "error"], "Invalid function"),
    (
        &["cyclic-function-indirection", "error"],
        "Symbol's chain of function indirections contains a loop",
    ),
    (
        &["setting-constant", "error"],
        "Attempt to set a constant symbol",
    ),
    (
        &["wrong-number-of-arguments", "error"],
        "Wrong number of arguments",
    ),
    (&["wrong-type-argument", "error"], "Wrong type argument"),
    (&["args-out-of-range", "error"], "Args out of range"),
    (&["arith-error", "error"], "Arithmetic error"),
    (
        &["overflow-error", "arith-error", "error"],
        "Arithmetic overflow error",
    ),
    (
        &["excessive-lisp-nesting", "error"],
        "Lisp nesting too deep",
    ),
    (&["invalid-read-syntax", "error"], "Invalid read syntax"),
];

/// The state compiled code and primitives run against. Primitives get a
/// `&Ctx`; a [`Runtime`] owns one.
pub struct Ctx {
    pub(crate) heap: Heap,
    pub(crate) syms: Syms,
    pub(crate) special_forms: HashMap<Value, Special>,
    /// The open-coded primitives by symbol, each with the permanent root
    /// slot holding the primitive (kept even if the symbol is redefined).
    pub(crate) inline: HashMap<Value, (Inline, usize)>,
    /// Permanent root slots for the exit under way: the error symbol and
    /// its data.
    exit_symbol: usize,
    exit_data: usize,
    exit_location: RefCell<Option<Location>>,
}

impl Ctx {
    pub fn heap(&self) -> &Heap {
        &self.heap
    }

    // ---- Errors ----

    /// Signal the error `symbol` with `data` (a list), as Lisp's `signal`.
    pub fn signal(&self, symbol: Value, data: Value) -> Exit {
        self.heap.set_slot(self.exit_symbol, symbol);
        self.heap.set_slot(self.exit_data, data);
        *self.exit_location.borrow_mut() = None;
        Exit(())
    }

    /// Signal `error` with `message`, as Lisp's `(error MESSAGE)`.
    pub fn error(&self, message: &str) -> Exit {
        let message = self.heap.string(message);
        let data = self.heap.list(&[message]);
        self.signal(self.syms.error, data)
    }

    /// Signal `symbol` with `data` as its data list. The values must be
    /// rooted: making the list allocates.
    pub(crate) fn signal_with(&self, symbol: Value, data: &[Value]) -> Exit {
        let data = self.heap.list(data);
        self.signal(symbol, data)
    }

    /// `(wrong-type-argument PREDICATE VALUE)`.
    pub(crate) fn wrong_type(&self, predicate: Value, v: Value) -> Exit {
        self.signal_with(self.syms.wrong_type_argument, &[predicate, v])
    }

    /// `(wrong-number-of-arguments FUNCTION NARGS)`.
    pub(crate) fn wrong_args(&self, function: Value, nargs: usize) -> Exit {
        let n = Value::fixnum(nargs as i64).unwrap();
        self.signal_with(self.syms.wrong_number_of_arguments, &[function, n])
    }

    /// Record where the exit under way came from, unless something closer
    /// to it already did.
    pub(crate) fn note_location(&self, location: Location) {
        self.exit_location.borrow_mut().get_or_insert(location);
    }

    /// The exit under way, as an [`Error`].
    fn take_error(&self) -> Error {
        let symbol = self.heap.slot(self.exit_symbol);
        let data = self.heap.slot(self.exit_data);
        let condition = self.heap.cons(symbol, data);
        Error {
            condition: prin1(&self.heap, condition),
            message: self.error_message(symbol, data),
            location: self.exit_location.borrow_mut().take(),
        }
    }

    /// The message Emacs's `error-message-string` gives: the error's
    /// message, then the data, each printed, after `: ` and between `, `.
    /// For `error` itself, the first datum is the message.
    fn error_message(&self, symbol: Value, data: Value) -> String {
        let (message, mut items) = if symbol == self.syms.error {
            let cons = self.heap.as_cons(data);
            (
                cons.map_or(Value::NIL, |c| c.car()),
                cons.map_or(Value::NIL, |c| c.cdr()),
            )
        } else {
            (self.get(symbol, self.syms.error_message), data)
        };
        let mut out = match self.heap.as_str(message) {
            Some(s) => s.to_string(),
            None => "peculiar error".to_string(),
        };
        let mut sep = if out.is_empty() { "" } else { ": " };
        while let Some(cons) = self.heap.as_cons(items) {
            out.push_str(sep);
            out.push_str(&prin1(&self.heap, cons.car()));
            sep = ", ";
            items = cons.cdr();
        }
        out
    }

    /// The `prop` property of `symbol` (Lisp's `get`).
    pub(crate) fn get(&self, symbol: Value, prop: Value) -> Value {
        let Some(sym) = self.heap.as_symbol(symbol) else {
            return Value::NIL;
        };
        let mut plist = sym.plist();
        while let Some(cons) = self.heap.as_cons(plist) {
            let Some(rest) = self.heap.as_cons(cons.cdr()) else {
                break;
            };
            if cons.car() == prop {
                return rest.car();
            }
            plist = rest.cdr();
        }
        Value::NIL
    }

    // ---- Calling ----

    /// Make `name` a primitive taking from `min` to `max` arguments
    /// (`None`: any number from `min` up).
    pub fn defun(&self, name: &str, min: u32, max: Option<u32>, f: Primitive) {
        let heap = &self.heap;
        let symbol = heap.intern(name);
        let function = Function::new(
            0,
            subr as *const () as usize,
            Value::NIL,
            symbol,
            (min, max.unwrap_or(MANY)),
            Some(f),
        );
        let function = heap.function(function, &[]);
        heap.as_symbol(symbol).unwrap().set_function(function);
    }

    /// Call `f` (a function, or a symbol naming one) with `args`.
    pub fn funcall(&self, f: Value, args: &[Value]) -> Result<Value, Exit> {
        let Some(frame) = self.heap.stack.push_call(f, args) else {
            return Err(self.signal(self.syms.excessive_lisp_nesting, Value::NIL));
        };
        // SAFETY: the frame holds the function and the arguments.
        let result = unsafe { call(self, frame.args(), args.len()) };
        if result == Value::EXIT {
            Err(Exit(()))
        } else {
            Ok(result)
        }
    }

    /// The function `f` designates: `f` itself, or what the symbol `f`'s
    /// function cell holds, following symbols there (aliases).
    fn resolve(&self, f: Value) -> Result<Value, Exit> {
        let mut g = f;
        for _ in 0..100 {
            if self.heap.as_function(g).is_some() {
                return Ok(g);
            }
            let Some(sym) = self.heap.as_symbol(g) else {
                return Err(self.signal_with(self.syms.invalid_function, &[f]));
            };
            if sym.function().is_nil() {
                return Err(self.signal_with(self.syms.void_function, &[g]));
            }
            g = sym.function();
        }
        Err(self.signal_with(self.syms.cyclic_function_indirection, &[f]))
    }
}

/// Call whatever `args[-1]` designates (see [`Ctx::resolve`]). Compiled
/// code calls this when the callee isn't a function object, and Rust
/// always does.
///
/// # Safety
/// `cx` is valid, `args[-1..nargs]` are slots of the Lisp stack.
pub(crate) unsafe extern "sysv64" fn call(cx: *const Ctx, args: *mut Value, nargs: usize) -> Value {
    // SAFETY: the caller's.
    let cx = unsafe { &*cx };
    let f = match cx.resolve(unsafe { *args.sub(1) }) {
        Ok(f) => f,
        Err(_) => return Value::EXIT,
    };
    // The callee finds itself at args[-1].
    // SAFETY: the caller's; the slot is the caller's to overwrite.
    unsafe { *args.sub(1) = f };
    let (function, _) = cx.heap.as_function(f).expect("resolved");
    // SAFETY: a function's entry has the `Entry` signature.
    unsafe {
        let entry: Entry = std::mem::transmute(function.entry);
        entry(cx, args, nargs)
    }
}

/// The entry of every primitive: checks the number of arguments, then
/// calls the Rust function in the function object at `args[-1]`.
///
/// # Safety
/// As for [`call`], and `args[-1]` is a primitive.
pub(crate) unsafe extern "sysv64" fn subr(cx: *const Ctx, args: *mut Value, nargs: usize) -> Value {
    // SAFETY: the caller's.
    let (cx, f) = unsafe { (&*cx, *args.sub(1)) };
    let (function, _) = cx.heap.as_function(f).expect("a primitive");
    let n = nargs as u32;
    if n < function.min_args || (function.max_args != MANY && n > function.max_args) {
        let _ = cx.wrong_args(f, nargs);
        return Value::EXIT;
    }
    let primitive = function.primitive.expect("a primitive");
    // SAFETY: the arguments are in the caller's slots, which nothing else
    // writes while the primitive runs.
    let args = unsafe { std::slice::from_raw_parts(args, nargs) };
    primitive(cx, args).unwrap_or(Value::EXIT)
}

/// A Lisp system: its heap, its functions and variables.
pub struct Runtime {
    /// Boxed: compiled code holds its address.
    cx: Box<Ctx>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Deref for Runtime {
    type Target = Ctx;

    fn deref(&self) -> &Ctx {
        &self.cx
    }
}

impl Runtime {
    pub fn new() -> Runtime {
        let heap = Heap::new();
        let syms = Syms::new(&heap);
        let special_forms = compile::special_forms(&heap);
        let exit_symbol = heap.permanent_root(Value::NIL);
        let exit_data = heap.permanent_root(Value::NIL);
        let mut cx = Box::new(Ctx {
            heap,
            syms,
            special_forms,
            inline: HashMap::new(),
            exit_symbol,
            exit_data,
            exit_location: RefCell::new(None),
        });
        define_errors(&cx);
        crate::primitives::define(&cx);
        let heap = &cx.heap;
        let inline = INLINE
            .iter()
            .map(|&(name, op)| {
                let symbol = heap.intern(name);
                let primitive = heap.as_symbol(symbol).unwrap().function();
                (symbol, (op, heap.permanent_root(primitive)))
            })
            .collect();
        cx.inline = inline;
        Runtime { cx }
    }

    /// Read and evaluate every form in `src`; the last one's value (`nil`
    /// if there are none). `file` is for error locations.
    pub fn eval_str(&self, src: &str, file: Option<&str>) -> Result<Root<'_>, Error> {
        let cx = &*self.cx;
        let file: Option<Rc<str>> = file.map(Rc::from);
        let mut reader = Reader::new(&cx.heap, src);
        let result = cx.heap.root(Value::NIL);
        loop {
            let form = match reader.read() {
                Ok(Some(form)) => form,
                Ok(None) => return Ok(result),
                Err(e) => {
                    let message = cx.heap.string(&e.message);
                    return Err(Error {
                        condition: format!("(invalid-read-syntax {})", prin1(&cx.heap, message)),
                        message: format!("Invalid read syntax: {}", e.message),
                        location: Some(Location {
                            file: file.clone(),
                            pos: e.pos,
                        }),
                    });
                }
            };
            // Lists know where they were read; an atom at top level is
            // where the form started.
            let (top, start) = (form.get(), reader.start());
            let positions = |v| reader.position(v).or((v == top).then_some(start));
            let value = compile::compile(cx, top, &positions, file.clone())
                .and_then(|f| cx.funcall(f.get(), &[]))
                .map_err(|_| cx.take_error())?;
            result.set(value);
        }
    }

    /// Evaluate the file at `path`.
    pub fn load_file(&self, path: &Path) -> Result<Root<'_>, Error> {
        let name = path.display().to_string();
        let src = std::fs::read_to_string(path).map_err(|e| Error {
            condition: format!("(file-missing {:?})", e.to_string()),
            message: format!("Opening input file: {e}, {name}"),
            location: None,
        })?;
        self.eval_str(&src, Some(&name))
    }

    /// `v` as `princ` prints it (convenient for tests and the REPL).
    pub fn princ(&self, v: Value) -> String {
        princ(&self.cx.heap, v)
    }

    pub fn prin1(&self, v: Value) -> String {
        prin1(&self.cx.heap, v)
    }
}

/// Give the standard error symbols their `error-conditions` and
/// `error-message` properties.
fn define_errors(cx: &Ctx) {
    let heap = &cx.heap;
    for &(conditions, message) in ERRORS {
        let message = heap.root(heap.string(message));
        let names: Vec<Value> = conditions.iter().map(|c| heap.intern(c)).collect();
        let conditions = heap.root(heap.list(&names));
        let plist = heap.list(&[
            cx.syms.error_conditions,
            conditions.get(),
            cx.syms.error_message,
            message.get(),
        ]);
        heap.as_symbol(names[0]).unwrap().set_plist(plist);
    }
}

impl fmt::Debug for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runtime")
            .field("heap", &self.cx.heap)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
