//! How heap objects are laid out.
//!
//! Conses and symbols have no header: the pointer tag says what they are,
//! and each lives in blocks of its own (`heap.rs`). Every other object
//! starts with a header word, its type in the low byte and its length
//! above:
//!
//! - string: header (length in bytes), then the UTF-8 bytes;
//! - vector: header (length in elements), then the elements;
//! - float: header, then the `f64`;
//! - function: header (number of captured values), the fields of
//!   [`Function`], then the captured values;
//! - code: header (number of constants), a pointer to the machine code
//!   ([`CodeBlock`]), then the constants the code refers to.
//!
//! JIT-compiled code reaches into symbols and functions, so their field
//! offsets are here too.

use std::cell::Cell;
use std::mem::offset_of;

use crate::jit::CodeBlock;
use crate::runtime::Primitive;
use crate::value::Value;

/// A cons cell. Get one from [`Heap::as_cons`](crate::Heap::as_cons).
#[repr(C)]
pub struct Cons {
    car: Cell<Value>,
    cdr: Cell<Value>,
}

impl Cons {
    pub(crate) fn new(car: Value, cdr: Value) -> Cons {
        Cons {
            car: Cell::new(car),
            cdr: Cell::new(cdr),
        }
    }

    pub fn car(&self) -> Value {
        self.car.get()
    }

    pub fn cdr(&self) -> Value {
        self.cdr.get()
    }

    pub fn set_car(&self, v: Value) {
        self.car.set(v);
    }

    pub fn set_cdr(&self, v: Value) {
        self.cdr.set(v);
    }
}

const SPECIAL: u64 = 1;
pub(crate) const CONSTANT: u64 = 1 << 1;
const INTERNED: u64 = 1 << 2;

/// A symbol: a name and three cells. Get one from
/// [`Heap::as_symbol`](crate::Heap::as_symbol).
///
/// The setters don't check anything (setting a constant, for instance):
/// the rules of the language are the runtime's business, not the data's.
#[repr(C)]
pub struct Symbol {
    /// A string object.
    name: Value,
    /// [`Value::UNBOUND`] while the variable is void.
    value: Cell<Value>,
    /// `nil` while the function is void, as in Emacs.
    function: Cell<Value>,
    plist: Cell<Value>,
    flags: Cell<u64>,
}

impl Symbol {
    pub(crate) fn new(name: Value) -> Symbol {
        Symbol {
            name,
            value: Cell::new(Value::UNBOUND),
            function: Cell::new(Value::NIL),
            plist: Cell::new(Value::NIL),
            flags: Cell::new(0),
        }
    }

    pub fn name(&self) -> &str {
        // SAFETY: `name` is a string object, and the symbol keeps it alive
        // (the collector traces it).
        unsafe { str_at(self.name.ptr()) }
    }

    /// The variable's value, or `None` if it's void.
    pub fn value(&self) -> Option<Value> {
        let v = self.value.get();
        (v != Value::UNBOUND).then_some(v)
    }

    pub fn set_value(&self, v: Value) {
        self.value.set(v);
    }

    pub fn make_unbound(&self) {
        self.value.set(Value::UNBOUND);
    }

    /// The function, `nil` if void.
    pub fn function(&self) -> Value {
        self.function.get()
    }

    pub fn set_function(&self, f: Value) {
        self.function.set(f);
    }

    pub fn plist(&self) -> Value {
        self.plist.get()
    }

    pub fn set_plist(&self, plist: Value) {
        self.plist.set(plist);
    }

    /// A dynamic variable: `let` binds it in its value cell (declared
    /// with `defvar` or `defconst`).
    pub fn is_special(&self) -> bool {
        self.flag(SPECIAL)
    }

    pub fn set_special(&self, on: bool) {
        self.set_flag(SPECIAL, on);
    }

    /// `nil`, `t` and keywords: Lisp code can't set or bind them. (As in
    /// Emacs, a `defconst` isn't one.)
    pub fn is_constant(&self) -> bool {
        self.flag(CONSTANT)
    }

    pub fn set_constant(&self, on: bool) {
        self.set_flag(CONSTANT, on);
    }

    /// In the obarray (not made by `make-symbol` or read as `#:name`).
    pub fn is_interned(&self) -> bool {
        self.flag(INTERNED)
    }

    pub(crate) fn set_interned(&self) {
        self.set_flag(INTERNED, true);
    }

    /// What the collector traces: name, value, function, plist.
    pub(crate) fn children(&self) -> [Value; 4] {
        [
            self.name,
            self.value.get(),
            self.function.get(),
            self.plist.get(),
        ]
    }

    fn flag(&self, bit: u64) -> bool {
        self.flags.get() & bit != 0
    }

    fn set_flag(&self, bit: u64, on: bool) {
        let flags = self.flags.get();
        self.flags.set(if on { flags | bit } else { flags & !bit });
    }
}

pub(crate) const SYMBOL_VALUE: usize = offset_of!(Symbol, value);
pub(crate) const SYMBOL_FUNCTION: usize = offset_of!(Symbol, function);
pub(crate) const SYMBOL_FLAGS: usize = offset_of!(Symbol, flags);

/// What `max_args` is for a function with `&rest`.
pub(crate) const MANY: u32 = u32::MAX;

/// A function: JIT-compiled Lisp, or a primitive written in Rust. Either
/// way it's called the same way, through `entry` (`runtime.rs` has the
/// calling convention).
///
/// A closure is a function with captured values: each is a variable's
/// value, or for a variable that's assigned after capture, the box (a
/// cons, value in the car) the variable lives in. Each `lambda` has a
/// template, a function with nothing captured, that closures are copied
/// from.
#[repr(C)]
pub(crate) struct Function {
    header: u64,
    /// Where its machine code starts. For a primitive, the trampoline
    /// shared by all primitives, which calls `primitive`.
    pub(crate) entry: usize,
    /// The code object `entry` is in; `nil` for a primitive.
    pub(crate) code: Value,
    /// A symbol, or `nil`: what printing and error messages call it.
    pub(crate) name: Cell<Value>,
    pub(crate) min_args: u32,
    /// [`MANY`] if it takes any number.
    pub(crate) max_args: u32,
    pub(crate) primitive: Option<Primitive>,
}

pub(crate) const FUNCTION_ENTRY: usize = offset_of!(Function, entry);
/// Where a function's captured values start.
pub(crate) const FUNCTION_CAPTURED: usize = size_of::<Function>();
pub(crate) const CONS_CAR: usize = offset_of!(Cons, car);
pub(crate) const CONS_CDR: usize = offset_of!(Cons, cdr);

impl Function {
    pub(crate) fn new(
        len: usize,
        entry: usize,
        code: Value,
        name: Value,
        (min_args, max_args): (u32, u32),
        primitive: Option<Primitive>,
    ) -> Function {
        Function {
            header: header(ObjType::Function, len),
            entry,
            code,
            name: Cell::new(name),
            min_args,
            max_args,
            primitive,
        }
    }
}

/// The type of an object with a header.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObjType {
    String = 1,
    Vector = 2,
    Float = 3,
    Function = 4,
    Code = 5,
}

pub(crate) const HEADER_BYTES: usize = 8;

pub(crate) fn header(ty: ObjType, len: usize) -> u64 {
    assert!(len < 1 << 56, "object too large");
    ty as u64 | (len as u64) << 8
}

/// The type in the header at `p`. Panics on anything else, such as the
/// poison a freed object is filled with in debug builds.
///
/// # Safety
/// `p` points to a live object with a header, or to a freed cell.
pub(crate) unsafe fn header_type(p: *const u8) -> ObjType {
    // SAFETY: the caller's.
    let h = unsafe { *(p as *const u64) };
    match h as u8 {
        1 => ObjType::String,
        2 => ObjType::Vector,
        3 => ObjType::Float,
        4 => ObjType::Function,
        5 => ObjType::Code,
        _ => panic!("invalid object header {h:#x} (a freed object?)"),
    }
}

/// # Safety
/// `p` points to a live object with a header.
pub(crate) unsafe fn header_len(p: *const u8) -> usize {
    // SAFETY: the caller's.
    (unsafe { *(p as *const u64) } >> 8) as usize
}

/// # Safety
/// `p` points to a live string, which outlives `'a`.
pub(crate) unsafe fn str_at<'a>(p: *const u8) -> &'a str {
    // SAFETY: strings hold `len` bytes of UTF-8 after the header.
    unsafe {
        let bytes = std::slice::from_raw_parts(p.add(HEADER_BYTES), header_len(p));
        std::str::from_utf8_unchecked(bytes)
    }
}

/// # Safety
/// `p` points to a live vector, which outlives `'a`.
pub(crate) unsafe fn vector_at<'a>(p: *const u8) -> &'a [Cell<Value>] {
    // SAFETY: vectors hold `len` values after the header.
    unsafe { std::slice::from_raw_parts(p.add(HEADER_BYTES) as *const Cell<Value>, header_len(p)) }
}

/// # Safety
/// `p` points to a live float.
pub(crate) unsafe fn float_at(p: *const u8) -> f64 {
    // SAFETY: the caller's.
    unsafe { *(p.add(HEADER_BYTES) as *const f64) }
}

/// # Safety
/// `p` points to a live function, which outlives `'a`.
pub(crate) unsafe fn function_at<'a>(p: *const u8) -> (&'a Function, &'a [Value]) {
    // SAFETY: the captured values follow the fields.
    unsafe {
        let captured = p.add(size_of::<Function>()) as *const Value;
        (
            &*(p as *const Function),
            std::slice::from_raw_parts(captured, header_len(p)),
        )
    }
}

/// The bytes after the header of a code object: the machine code, then
/// the constants.
pub(crate) const CODE_FIELDS: usize = 8;

/// # Safety
/// `p` points to a live code object, which outlives `'a`.
pub(crate) unsafe fn code_at<'a>(p: *const u8) -> (*mut CodeBlock, &'a [Value]) {
    // SAFETY: the pointer, then `len` constants.
    unsafe {
        let block = *(p.add(HEADER_BYTES) as *const *mut CodeBlock);
        let constants = p.add(HEADER_BYTES + CODE_FIELDS) as *const Value;
        (block, std::slice::from_raw_parts(constants, header_len(p)))
    }
}
