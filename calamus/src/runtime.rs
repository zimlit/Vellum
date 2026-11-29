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
//!
//! An exit is a signal (an error, or `quit`) or a `throw`. On the way up,
//! compiled code stops at the handlers in its own frame: `condition-case`
//! checks the signal against its conditions, `catch` the throw against
//! its tag, and `unwind-protect` runs its cleanup and carries on. `throw`
//! checks first that a `catch` for its tag is active; if none is, it
//! signals `no-catch` instead, which a `condition-case` can handle.
//!
//! # Interrupts
//!
//! An [`InterruptHandle`] sets a flag that compiled code checks at every
//! function entry and at the end of each time round a `while` loop; then
//! it signals `quit`. `quit` isn't an `error`, so a `condition-case`
//! handling `error` doesn't stop it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::ops::Deref;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::compile::{self, INLINE, Inline, Special};
use crate::heap::{Heap, Root};
use crate::list::Cells;
use crate::native_stack;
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
    quit = "quit",
    no_catch = "no-catch",
    args_out_of_range = "args-out-of-range",
    arith_error = "arith-error",
    circular_list = "circular-list",
    user_error = "user-error",
    success = ":success",
    arrayp = "arrayp",
    characterp = "characterp",
    consp = "consp",
    floatp = "floatp",
    integerp = "integer-or-marker-p",
    listp = "listp",
    natnump = "wholenump",
    numberp = "number-or-marker-p",
    sequencep = "sequencep",
    stringp = "stringp",
    symbolp = "symbolp",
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
    (&["no-catch", "error"], "No catch for tag"),
    (&["circular-list", "error"], "List contains a loop"),
    (&["user-error", "error"], ""),
    (&["quit"], "Quit"),
];

/// What kind of exit is under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExitKind {
    /// The exit slots hold the error symbol and its data.
    Signal,
    /// They hold the tag and the value.
    Throw,
}

impl ExitKind {
    /// As a fixnum, for saving it in a Lisp value.
    fn code(self) -> i64 {
        match self {
            ExitKind::Signal => 0,
            ExitKind::Throw => 1,
        }
    }
}

/// Lets another thread stop the Lisp code running in a [`Runtime`]: it
/// signals `quit` at the next function entry or loop iteration. If no Lisp
/// is running, the next Lisp that runs quits at once.
#[derive(Clone, Debug)]
pub struct InterruptHandle(Arc<AtomicBool>);

impl InterruptHandle {
    pub fn interrupt(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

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
    /// its data, or the tag and the value.
    exit_symbol: usize,
    exit_data: usize,
    exit_kind: Cell<ExitKind>,
    exit_location: RefCell<Option<Location>>,
    /// The tags of the active `catch`es, innermost last. Each is also in
    /// a slot of the frame running the `catch`, which keeps it alive.
    catches: RefCell<Vec<Value>>,
    interrupt: Arc<AtomicBool>,
    /// The flag inside `interrupt`, for compiled code to read.
    pub(crate) interrupt_flag: *const AtomicBool,
    /// How low compiled code lets the machine stack go
    /// (`native_stack.rs`). A `Runtime` isn't `Send`, so it stays on the
    /// thread whose stack this is.
    pub(crate) native_limit: usize,
}

impl Ctx {
    pub fn heap(&self) -> &Heap {
        &self.heap
    }

    // ---- Errors ----

    /// Signal the error `symbol` with `data` (a list), as Lisp's `signal`.
    pub fn signal(&self, symbol: Value, data: Value) -> Exit {
        self.start_exit(ExitKind::Signal, symbol, data)
    }

    /// Throw `value` to the innermost `catch` for `tag`, as Lisp's
    /// `throw`; with no such `catch`, signal `no-catch`.
    pub fn throw(&self, tag: Value, value: Value) -> Exit {
        if self.catches.borrow().contains(&tag) {
            self.start_exit(ExitKind::Throw, tag, value)
        } else {
            self.signal_with(self.syms.no_catch, &[tag, value])
        }
    }

    fn start_exit(&self, kind: ExitKind, symbol: Value, data: Value) -> Exit {
        self.heap.set_slot(self.exit_symbol, symbol);
        self.heap.set_slot(self.exit_data, data);
        self.exit_kind.set(kind);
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

    /// Signal `quit` for an interrupt, clearing the flag.
    pub(crate) fn quit(&self) -> Exit {
        self.interrupt.store(false, Ordering::Relaxed);
        self.signal(self.syms.quit, Value::NIL)
    }

    // ---- Handlers (called by compiled code) ----

    /// Whether a `condition-case` handler for `conditions` (a condition,
    /// a list of them, or `t` for any) handles the exit under way.
    pub(crate) fn handles(&self, conditions: Value) -> bool {
        if self.exit_kind.get() != ExitKind::Signal {
            return false;
        }
        if conditions == Value::T {
            return true;
        }
        let symbol = self.heap.slot(self.exit_symbol);
        let ours = self.get(symbol, self.syms.error_conditions);
        let has = |condition| self.list_contains(ours, condition);
        if self.heap.as_cons(conditions).is_none() {
            return has(conditions);
        }
        self.items(conditions).any(has)
    }

    fn list_contains(&self, list: Value, v: Value) -> bool {
        self.items(list).any(|item| item == v)
    }

    /// The elements of a list, up to whatever ends it.
    fn items(&self, list: Value) -> impl Iterator<Item = Value> {
        let heap = &self.heap;
        Cells::new(heap, list).map(|cell| heap.as_cons(cell).expect("a cell").car())
    }

    /// End the signal under way, handled: its condition,
    /// `(SYMBOL . DATA)`.
    pub(crate) fn take_condition(&self) -> Value {
        self.exit_location.borrow_mut().take();
        let symbol = self.heap.slot(self.exit_symbol);
        let data = self.heap.slot(self.exit_data);
        self.heap.cons(symbol, data)
    }

    /// The exit under way as three values, for `unwind-protect` to keep
    /// in its frame while its cleanup runs (which may signal and handle
    /// errors of its own): the symbol or tag, the data or value, and
    /// `(KIND FILE LINE . COL)` or `(KIND)`.
    pub(crate) fn save_exit(&self) -> [Value; 3] {
        let heap = &self.heap;
        let kind = Value::fixnum(self.exit_kind.get().code()).unwrap();
        let state = match &*self.exit_location.borrow() {
            Some(Location { file, pos }) => {
                let file = file.as_ref().map_or(Value::NIL, |f| heap.string(f));
                let line = Value::fixnum(pos.line.into()).unwrap();
                let col = Value::fixnum(pos.col.into()).unwrap();
                heap.list_star(&[kind, file, line], col)
            }
            None => heap.list(&[kind]),
        };
        [
            heap.slot(self.exit_symbol),
            heap.slot(self.exit_data),
            state,
        ]
    }

    /// Make `saved` (from [`Ctx::save_exit`]) the exit under way again.
    pub(crate) fn restore_exit(&self, saved: &[Value; 3]) {
        let heap = &self.heap;
        let number = |v: Value| v.as_fixnum().expect("saved exit") as u32;
        let state = heap.as_cons(saved[2]).expect("saved exit");
        let kind = if state.car().as_fixnum() == Some(ExitKind::Throw.code()) {
            ExitKind::Throw
        } else {
            ExitKind::Signal
        };
        // (FILE LINE . COL)
        let location = heap.as_cons(state.cdr()).map(|file| {
            let pos = heap.as_cons(file.cdr()).expect("saved exit");
            Location {
                file: heap.as_str(file.car()).map(Rc::from),
                pos: Pos {
                    line: number(pos.car()),
                    col: number(pos.cdr()),
                },
            }
        });
        let _ = self.start_exit(kind, saved[0], saved[1]);
        *self.exit_location.borrow_mut() = location;
    }

    pub(crate) fn push_catch(&self, tag: Value) {
        self.catches.borrow_mut().push(tag);
    }

    /// Leave the innermost `catch`, whose body gave `value`. If that's an
    /// exit, and a throw to this `catch`'s tag, the thrown value instead.
    pub(crate) fn end_catch(&self, value: Value) -> Value {
        let tag = self.catches.borrow_mut().pop().expect("in a catch");
        if value == Value::EXIT
            && self.exit_kind.get() == ExitKind::Throw
            && self.heap.slot(self.exit_symbol) == tag
        {
            self.exit_location.borrow_mut().take();
            return self.heap.slot(self.exit_data);
        }
        value
    }

    /// The exit under way, as an [`Error`].
    fn take_error(&self) -> Error {
        let mut symbol = self.heap.slot(self.exit_symbol);
        let mut data = self.heap.slot(self.exit_data);
        if self.exit_kind.get() == ExitKind::Throw {
            // `throw` checks for a `catch`, so this means Rust code threw
            // past the outermost one.
            data = self.heap.list(&[symbol, data]);
            symbol = self.syms.no_catch;
        }
        let condition = self.heap.cons(symbol, data);
        Error {
            condition: prin1(&self.heap, condition),
            message: self.error_message(symbol, data),
            location: self.exit_location.borrow_mut().take(),
        }
    }

    /// The message Emacs's `error-message-string` gives: the error's
    /// message, then the data, each printed, after `: ` and between `, `.
    /// For `error` itself, the first datum is the message. A
    /// `user-error`'s data is for people, so it's printed unquoted.
    pub(crate) fn error_message(&self, symbol: Value, data: Value) -> String {
        let print = if symbol == self.syms.user_error {
            princ
        } else {
            prin1
        };
        let (message, items) = if symbol == self.syms.error {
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
        for item in self.items(items) {
            out.push_str(sep);
            out.push_str(&print(&self.heap, item));
            sep = ", ";
        }
        out
    }

    /// The `prop` property of `symbol` (Lisp's `get`).
    pub(crate) fn get(&self, symbol: Value, prop: Value) -> Value {
        let Some(sym) = self.heap.as_symbol(symbol) else {
            return Value::NIL;
        };
        self.plist_get(sym.plist(), prop).unwrap_or(Value::NIL)
    }

    /// The value of `prop` in the property list `plist`, if it's there.
    pub(crate) fn plist_get(&self, plist: Value, prop: Value) -> Option<Value> {
        let cell = self.plist_member(plist, prop)?;
        Some(self.heap.as_cons(cell)?.car())
    }

    /// The cell of `plist` holding the value of `prop`: the one after
    /// the property itself.
    pub(crate) fn plist_member(&self, plist: Value, prop: Value) -> Option<Value> {
        let mut cells = Cells::new(&self.heap, plist);
        while let (Some(name), Some(value)) = (cells.next(), cells.next()) {
            if self.heap.as_cons(name)?.car() == prop {
                return Some(value);
            }
        }
        None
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
        let too_deep = || self.signal(self.syms.excessive_lisp_nesting, Value::NIL);
        if native_stack::pointer() < self.native_limit {
            return Err(too_deep());
        }
        let Some(frame) = self.heap.stack.push_call(f, args) else {
            return Err(too_deep());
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
        let interrupt = Arc::new(AtomicBool::new(false));
        let mut cx = Box::new(Ctx {
            heap,
            syms,
            special_forms,
            inline: HashMap::new(),
            exit_symbol,
            exit_data,
            exit_kind: Cell::new(ExitKind::Signal),
            exit_location: RefCell::new(None),
            catches: RefCell::default(),
            interrupt_flag: Arc::as_ptr(&interrupt),
            interrupt,
            native_limit: native_stack::limit(),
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

    /// A handle for stopping this runtime's Lisp from another thread.
    pub fn interrupt_handle(&self) -> InterruptHandle {
        InterruptHandle(self.cx.interrupt.clone())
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
pub(crate) mod tests;
