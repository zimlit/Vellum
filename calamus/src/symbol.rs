//! Interned symbols: the obarray, which maps names to symbols, and the two
//! symbols that are immediates, `nil` and `t`.
//!
//! Interned symbols are roots, so they live as long as the heap, as they
//! do in Emacs. Names starting with `:` are keywords: constant, and their
//! own value.

use crate::heap::Heap;
use crate::value::Value;

impl Heap {
    /// The symbol named `name`, made the first time it's asked for.
    pub fn intern(&self, name: &str) -> Value {
        if let Some(v) = self.intern_soft(name) {
            return v;
        }
        let v = self.make_symbol(name);
        let sym = self.as_symbol(v).expect("just made");
        sym.set_interned();
        if name.starts_with(':') {
            sym.set_value(v);
            sym.set_constant(true);
        }
        self.obarray.borrow_mut().insert(name.into(), v);
        v
    }

    /// The symbol named `name` if it's interned.
    pub fn intern_soft(&self, name: &str) -> Option<Value> {
        self.obarray.borrow().get(name).copied()
    }

    pub fn symbol_name(&self, v: Value) -> Option<&str> {
        self.as_symbol(v).map(|s| s.name())
    }
}

/// Make the symbol objects behind `nil` and `t`, and intern them.
pub(crate) fn init(heap: &Heap) {
    for (name, value, cell) in [
        ("nil", Value::NIL, &heap.nil_symbol),
        ("t", Value::T, &heap.t_symbol),
    ] {
        cell.set(heap.make_symbol(name));
        let sym = heap.as_symbol(value).expect("just made");
        sym.set_value(value);
        sym.set_constant(true);
        sym.set_interned();
        heap.obarray.borrow_mut().insert(name.into(), value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heap::Type;

    #[test]
    fn interning() {
        let heap = Heap::new();
        let a = heap.intern("foo");
        assert_eq!(heap.intern("foo"), a);
        assert_eq!(heap.intern_soft("foo"), Some(a));
        assert_eq!(heap.intern_soft("bar"), None);
        assert_ne!(heap.make_symbol("foo"), a, "make-symbol: a new symbol");
        assert_eq!(heap.symbol_name(a), Some("foo"));
        assert!(heap.as_symbol(a).unwrap().is_interned());
        assert!(!heap.as_symbol(heap.make_symbol("x")).unwrap().is_interned());
    }

    #[test]
    fn nil_and_t() {
        let heap = Heap::new();
        assert_eq!(heap.intern("nil"), Value::NIL);
        assert_eq!(heap.intern("t"), Value::T);
        assert_eq!(heap.type_of(Value::NIL), Type::Symbol);
        for (v, name) in [(Value::NIL, "nil"), (Value::T, "t")] {
            let sym = heap.as_symbol(v).unwrap();
            assert_eq!(sym.name(), name);
            assert_eq!(sym.value(), Some(v));
            assert!(sym.is_constant());
        }
        // The plist works like any symbol's, and survives collection.
        let nil = heap.as_symbol(Value::NIL).unwrap();
        nil.set_plist(heap.list(&[heap.intern("a"), Value::T]));
        heap.collect();
        assert_eq!(
            heap.symbol_name(heap.as_cons(nil.plist()).unwrap().car()),
            Some("a")
        );
    }

    #[test]
    fn keywords_are_constant_and_self_evaluating() {
        let heap = Heap::new();
        let k = heap.intern(":size");
        let sym = heap.as_symbol(k).unwrap();
        assert_eq!(sym.value(), Some(k));
        assert!(sym.is_constant());
        assert!(!heap.as_symbol(heap.intern("size")).unwrap().is_constant());
    }

    #[test]
    fn cells() {
        let heap = Heap::new();
        let sym = heap.as_symbol(heap.intern("x")).unwrap();
        assert_eq!(sym.value(), None, "void");
        assert_eq!(sym.function(), Value::NIL);
        sym.set_value(Value::fixnum(1).unwrap());
        sym.set_function(Value::T);
        sym.set_special(true);
        assert_eq!(sym.value(), Value::fixnum(1));
        assert_eq!(sym.function(), Value::T);
        assert!(sym.is_special() && !sym.is_constant());
        sym.make_unbound();
        assert_eq!(sym.value(), None);
    }
}
