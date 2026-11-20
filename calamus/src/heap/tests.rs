//! The collector: what's reachable survives intact, what isn't is freed,
//! and memory is reused.

use super::*;

fn fix(n: i64) -> Value {
    Value::fixnum(n).unwrap()
}

/// The live bytes after a collection: what the heap holds on its own
/// (nil, t and their names) plus whatever is rooted.
fn live(heap: &Heap) -> usize {
    heap.collect();
    heap.stats().live_bytes
}

/// A rooted list of `0..n`.
fn numbers(heap: &Heap, n: i64) -> Root<'_> {
    let list = heap.root(Value::NIL);
    for i in (0..n).rev() {
        list.set(heap.cons(fix(i), list.get()));
    }
    list
}

fn to_vec(heap: &Heap, mut list: Value) -> Vec<Value> {
    let mut out = Vec::new();
    while let Some(cons) = heap.as_cons(list) {
        out.push(cons.car());
        list = cons.cdr();
    }
    out
}

#[test]
fn garbage_is_freed() {
    let heap = Heap::new();
    let baseline = live(&heap);
    for i in 0..100_000 {
        heap.cons(fix(i), Value::NIL);
        heap.string("garbage");
        heap.float(i as f64);
    }
    assert_eq!(live(&heap), baseline);
}

#[test]
fn rooted_values_survive_intact() {
    let heap = Heap::new();
    let list = numbers(&heap, 100_000);
    let s = heap.root(heap.string("still here"));
    let v = heap.root(heap.vector(&[fix(1), s.get(), list.get()]));
    let x = heap.root(heap.float(1.5));
    for _ in 0..100_000 {
        heap.cons(Value::NIL, Value::NIL); // Garbage, to force collections.
    }
    heap.collect();
    assert!(heap.stats().collections > 1);
    let want: Vec<Value> = (0..100_000).map(fix).collect();
    assert_eq!(to_vec(&heap, list.get()), want);
    assert_eq!(heap.as_str(s.get()), Some("still here"));
    let elements: Vec<Value> = heap
        .as_vector(v.get())
        .unwrap()
        .iter()
        .map(Cell::get)
        .collect();
    assert_eq!(elements, [fix(1), s.get(), list.get()]);
    assert_eq!(heap.as_float(x.get()), Some(1.5));
}

#[test]
fn reachable_from_a_root_survives() {
    let heap = Heap::new();
    let outer = heap.root(heap.cons(Value::NIL, Value::NIL));
    let inner = heap.string("inner");
    heap.as_cons(outer.get())
        .unwrap()
        .set_car(heap.vector(&[inner]));
    heap.collect();
    let vector = heap.as_cons(outer.get()).unwrap().car();
    let inner = heap.as_vector(vector).unwrap()[0].get();
    assert_eq!(heap.as_str(inner), Some("inner"));
}

#[test]
fn cycles_are_freed() {
    let heap = Heap::new();
    let baseline = live(&heap);
    {
        let a = heap.root(heap.cons(fix(1), Value::NIL));
        let b = heap.cons(fix(2), a.get());
        heap.as_cons(a.get()).unwrap().set_cdr(b);
        let v = heap.make_vector(1, Value::NIL);
        heap.as_vector(v).unwrap()[0].set(v);
        heap.as_cons(b).unwrap().set_car(v);
        assert!(live(&heap) > baseline);
    }
    assert_eq!(live(&heap), baseline);
}

#[test]
fn symbols_keep_their_cells_alive() {
    let heap = Heap::new();
    let sym = heap.as_symbol(heap.intern("x")).unwrap();
    sym.set_value(heap.string("value"));
    sym.set_function(heap.list(&[fix(1)]));
    sym.set_plist(heap.vector(&[fix(2)]));
    let uninterned = heap.root(heap.make_symbol("u"));
    heap.as_symbol(uninterned.get())
        .unwrap()
        .set_value(heap.float(3.0));
    heap.collect();
    assert_eq!(heap.as_str(sym.value().unwrap()), Some("value"));
    assert_eq!(to_vec(&heap, sym.function()), [fix(1)]);
    assert_eq!(heap.as_vector(sym.plist()).unwrap()[0].get(), fix(2));
    let u = heap.as_symbol(uninterned.get()).unwrap();
    assert_eq!(
        (u.name(), heap.as_float(u.value().unwrap())),
        ("u", Some(3.0))
    );
}

#[test]
fn large_objects() {
    let heap = Heap::new();
    let baseline = live(&heap);
    let text = "x".repeat(100_000);
    let s = heap.root(heap.string(&text));
    let v = heap.root(heap.make_vector(20_000, fix(7)));
    heap.collect();
    assert_eq!(heap.as_str(s.get()), Some(text.as_str()));
    let elements = heap.as_vector(v.get()).unwrap();
    assert_eq!(elements.len(), 20_000);
    assert!(elements.iter().all(|e| e.get() == fix(7)));
    drop((s, v));
    assert_eq!(live(&heap), baseline);
    assert!(heap.stats().heap_bytes < 200_000, "large blocks released");
}

#[test]
fn memory_is_reused() {
    let heap = Heap::new();
    for _ in 0..10 {
        for i in 0..1_000_000 {
            heap.cons(fix(i), Value::NIL);
        }
    }
    let stats = heap.stats();
    assert!(stats.collections >= 10, "{stats:?}");
    assert!(stats.heap_bytes < 8 << 20, "{stats:?}");
}

#[test]
fn every_size_class() {
    let heap = Heap::new();
    let objects: Vec<Root> = (0..5000)
        .map(|len| heap.root(heap.string(&"y".repeat(len))))
        .collect();
    heap.collect();
    for (len, s) in objects.iter().enumerate() {
        assert_eq!(heap.as_str(s.get()).unwrap().len(), len);
    }
}

#[test]
fn stress_mode() {
    let heap = Heap::new();
    heap.set_gc_stress(true);
    let list = numbers(&heap, 1000);
    let v = heap.root(heap.vector(&to_vec(&heap, list.get())));
    assert!(heap.stats().collections >= 1000);
    let want: Vec<Value> = (0..1000).map(fix).collect();
    assert_eq!(to_vec(&heap, list.get()), want);
    let elements: Vec<Value> = heap
        .as_vector(v.get())
        .unwrap()
        .iter()
        .map(Cell::get)
        .collect();
    assert_eq!(
        elements, want,
        "a vector's contents are protected while it's made"
    );
}

#[test]
fn roots_are_reused() {
    let heap = Heap::new();
    let a = heap.root(fix(1));
    let b = heap.root(fix(2));
    drop(a);
    let c = heap.root(fix(3));
    assert_eq!((b.get(), c.get()), (fix(2), fix(3)));
    c.set(fix(4));
    assert_eq!(c.get(), fix(4));
    assert_eq!(heap.roots.borrow().slots.len(), 2);
}

#[test]
fn types() {
    let heap = Heap::new();
    assert_eq!(heap.type_of(fix(1)), Type::Fixnum);
    assert_eq!(heap.type_of(Value::T), Type::Symbol);
    assert_eq!(heap.type_of(heap.intern("a")), Type::Symbol);
    assert_eq!(heap.type_of(heap.cons(Value::NIL, Value::NIL)), Type::Cons);
    assert_eq!(heap.type_of(heap.string("")), Type::String);
    assert_eq!(heap.type_of(heap.vector(&[])), Type::Vector);
    assert_eq!(heap.type_of(heap.float(0.0)), Type::Float);
    assert!(heap.as_cons(Value::NIL).is_none());
    assert!(heap.as_str(fix(1)).is_none());
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "a freed object?")]
fn a_dangling_value_panics() {
    let heap = Heap::new();
    // A live cons keeps the block (and so the poison) from being released.
    let _keep = heap.root(heap.cons(Value::NIL, Value::NIL));
    let dangling = heap.cons(heap.string("gone"), Value::NIL);
    heap.collect();
    heap.type_of(heap.as_cons(dangling).unwrap().car());
}
