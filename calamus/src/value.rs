//! The tagged word every Lisp value is.
//!
//! The low bits say what the rest means:
//!
//! | Low bits | Value                                                    |
//! |----------|----------------------------------------------------------|
//! | `...1`   | fixnum: a 63-bit integer `n`, stored as `n << 1 \| 1`    |
//! | `.000`   | constant: `nil` is 0, `t` is 8; 16 marks a void variable, 24 a non-local exit |
//! | `.010`   | cons: its address plus 2                                 |
//! | `.100`   | symbol: its address plus 4                               |
//! | `.110`   | another object (string, vector, float): address plus 6; its header says which |
//!
//! Chosen for the JIT:
//! - Fixnums on tag 1: the sum of two is `a + b - 1` and the CPU's
//!   overflow flag still means fixnum overflow; comparisons work on the
//!   tagged words unchanged.
//! - `nil` is 0: the nil test is `test r, r`, and zeroed memory (a new
//!   vector, a fresh stack slot) is full of nils.
//! - Heap objects are 16-byte aligned (`heap.rs`), leaving the low bits
//!   free; a field load takes the tag off in the addressing mode for free
//!   (a cons's car is at `[r - 2]`).
//!
//! `nil` and `t` are symbols to Lisp but immediates here; the heap keeps
//! symbol objects with their names and plists ([`Heap::as_symbol`]).
//!
//! [`Heap::as_symbol`]: crate::Heap::as_symbol

use std::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Value(u64);

/// The largest fixnum: 2^62 - 1. There are no bignums.
pub const MOST_POSITIVE_FIXNUM: i64 = (1 << 62) - 1;
pub const MOST_NEGATIVE_FIXNUM: i64 = -(1 << 62);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tag {
    Fixnum,
    Immediate,
    Cons,
    Symbol,
    Object,
}

impl Tag {
    /// The low bits of each pointer tag (what JIT code subtracts to reach
    /// a field).
    pub(crate) const CONS_BITS: i32 = 2;
    pub(crate) const SYMBOL_BITS: i32 = 4;
    pub(crate) const OBJECT_BITS: i32 = 6;
}

impl Value {
    pub const NIL: Value = Value(0);
    pub const T: Value = Value(8);
    /// The value cell of a void variable. Lisp never sees it.
    pub(crate) const UNBOUND: Value = Value(16);
    /// What a function returns instead of a value when it signals an
    /// error or throws (the details are in the runtime). Lisp never sees
    /// it either.
    pub(crate) const EXIT: Value = Value(24);

    /// `n` as a fixnum, if it's in range.
    pub fn fixnum(n: i64) -> Option<Value> {
        (MOST_NEGATIVE_FIXNUM..=MOST_POSITIVE_FIXNUM)
            .contains(&n)
            .then_some(Value(((n << 1) | 1) as u64))
    }

    pub fn as_fixnum(self) -> Option<i64> {
        (self.0 & 1 == 1).then_some(self.0 as i64 >> 1)
    }

    pub fn is_nil(self) -> bool {
        self == Value::NIL
    }

    /// The raw word, as the JIT will see it.
    pub const fn bits(self) -> u64 {
        self.0
    }

    pub(crate) fn tag(self) -> Tag {
        if self.0 & 1 == 1 {
            return Tag::Fixnum;
        }
        match self.0 & 7 {
            0 => Tag::Immediate,
            2 => Tag::Cons,
            4 => Tag::Symbol,
            _ => Tag::Object,
        }
    }

    /// A heap object's address with its tag (Cons, Symbol or Object).
    pub(crate) fn from_ptr(ptr: *mut u8, tag: Tag) -> Value {
        let bits = match tag {
            Tag::Cons => Tag::CONS_BITS,
            Tag::Symbol => Tag::SYMBOL_BITS,
            Tag::Object => Tag::OBJECT_BITS,
            Tag::Fixnum | Tag::Immediate => unreachable!("not a pointer tag"),
        };
        debug_assert_eq!(ptr as u64 & 15, 0, "heap objects are 16-byte aligned");
        Value(ptr as u64 | bits as u64)
    }

    /// The address of a heap object (meaningless for other values).
    pub(crate) fn ptr(self) -> *mut u8 {
        (self.0 & !7) as *mut u8
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.tag() {
            Tag::Fixnum => write!(f, "Value({})", self.as_fixnum().unwrap()),
            _ if *self == Value::NIL => f.write_str("Value(nil)"),
            _ if *self == Value::T => f.write_str("Value(t)"),
            _ if *self == Value::UNBOUND => f.write_str("Value(unbound)"),
            _ if *self == Value::EXIT => f.write_str("Value(exit)"),
            tag => write!(f, "Value({tag:?} {:#x})", self.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixnums() {
        for n in [0, 1, -1, 42, MOST_POSITIVE_FIXNUM, MOST_NEGATIVE_FIXNUM] {
            let v = Value::fixnum(n).unwrap();
            assert_eq!(v.tag(), Tag::Fixnum);
            assert_eq!(v.as_fixnum(), Some(n));
        }
        assert_eq!(Value::fixnum(MOST_POSITIVE_FIXNUM + 1), None);
        assert_eq!(Value::fixnum(MOST_NEGATIVE_FIXNUM - 1), None);
        assert_eq!(Value::fixnum(3).unwrap().bits(), 7);
    }

    #[test]
    fn tagged_fixnums_add_and_compare() {
        // What the JIT will rely on.
        let (a, b) = (Value::fixnum(-5).unwrap(), Value::fixnum(12).unwrap());
        let sum = a.bits().wrapping_add(b.bits()).wrapping_sub(1);
        assert_eq!(Value(sum).as_fixnum(), Some(7));
        assert!((a.bits() as i64) < (b.bits() as i64));
    }

    #[test]
    fn constants() {
        assert_eq!(Value::NIL.tag(), Tag::Immediate);
        assert_eq!(Value::T.tag(), Tag::Immediate);
        assert_eq!(Value::NIL.as_fixnum(), None);
        assert!(Value::NIL.is_nil() && !Value::T.is_nil());
    }
}
