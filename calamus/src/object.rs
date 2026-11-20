//! How heap objects are laid out.
//!
//! Conses and symbols have no header: the pointer tag says what they are,
//! and each lives in blocks of its own (`heap.rs`). Every other object
//! starts with a header word, its type in the low byte and its length
//! above:
//!
//! - string: header (length in bytes), then the UTF-8 bytes;
//! - vector: header (length in elements), then the elements;
//! - float: header, then the `f64`.

use std::cell::Cell;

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
const CONSTANT: u64 = 1 << 1;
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

    /// Bound dynamically by `let` (declared with `defvar`).
    pub fn is_special(&self) -> bool {
        self.flag(SPECIAL)
    }

    pub fn set_special(&self, on: bool) {
        self.set_flag(SPECIAL, on);
    }

    /// `nil`, `t`, keywords and `defconst`s: Lisp code can't set them.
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

/// The type of an object with a header.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObjType {
    String = 1,
    Vector = 2,
    Float = 3,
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
