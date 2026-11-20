//! Printing, mostly checked by reading the output back.

use super::*;
use crate::reader::Reader;

fn read(heap: &Heap, src: &str) -> Value {
    let form = Reader::new(heap, src).read().unwrap().unwrap();
    // The tests below hold the value only while nothing allocates, or
    // root it themselves.
    form.get()
}

#[test]
fn floats_round_trip_exactly() {
    let heap = Heap::new();
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut samples = vec![
        0.0,
        -0.0,
        1.0,
        0.1,
        1e-6,
        1e-7,
        1e20,
        1e21,
        f64::MAX,
        f64::MIN_POSITIVE,
        5e-324,
    ];
    for _ in 0..20_000 {
        // xorshift: arbitrary bit patterns, so every exponent shows up.
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        samples.push(f64::from_bits(seed));
    }
    for x in samples.into_iter().filter(|x| x.is_finite()) {
        let text = float_to_string(x);
        let back = heap.as_float(read(&heap, &text));
        assert_eq!(
            back.map(f64::to_bits),
            Some(x.to_bits()),
            "{x:e} printed as {text}"
        );
    }
}

#[test]
fn symbols_round_trip() {
    let heap = Heap::new();
    let names = [
        "plain",
        "1",
        "-1",
        "1.5",
        "1e5",
        "+1",
        ".",
        "",
        "?x",
        "#x",
        "a?",
        "a#",
        "foo bar",
        "a(b",
        "a)b",
        "[x]",
        "\"q\"",
        "semi;colon",
        "it's",
        "back`tick",
        "com,ma",
        "back\\slash",
        "tab\there",
        "new\nline",
        ".5",
        "-",
        "1+",
        "é",
    ];
    for name in names {
        let sym = heap.intern(name);
        let text = prin1(&heap, sym);
        assert_eq!(read(&heap, &text), sym, "{name:?} printed as {text}");
        assert_eq!(princ(&heap, sym), name);
    }
}

#[test]
fn strings() {
    let heap = Heap::new();
    let s = heap.root(heap.string("say \"hi\" \\ there\n"));
    assert_eq!(prin1(&heap, s.get()), "\"say \\\"hi\\\" \\\\ there\n\"");
    assert_eq!(princ(&heap, s.get()), "say \"hi\" \\ there\n");
    let back = read(&heap, &prin1(&heap, s.get()));
    assert_eq!(heap.as_str(back), heap.as_str(s.get()));
}

#[test]
fn nested_round_trip() {
    let heap = Heap::new();
    for src in [
        "(a (b . c) [1 2.5 \"x\" (d)] 'e #'f `(g ,h ,@i) nil t)",
        "((((deep))))",
        "(quote)",
        "(quote . x)",
        "(function a b)",
        "[(quote x)]",
    ] {
        let once = prin1(&heap, read(&heap, src));
        let twice = prin1(&heap, read(&heap, &once));
        assert_eq!(once, twice, "{src}");
    }
}

#[test]
fn uninterned_symbols_dont_shorthand() {
    let heap = Heap::new();
    let quote = heap.make_symbol("quote");
    let form = heap.list(&[quote, Value::T]);
    assert_eq!(prin1(&heap, form), "(quote t)");
}

#[test]
fn cycles() {
    let heap = Heap::new();
    let fix = |n| Value::fixnum(n).unwrap();
    let list = heap.root(heap.list(&[fix(1), fix(2), fix(3)]));
    let cells: Vec<&crate::Cons> = {
        let mut out = Vec::new();
        let mut l = list.get();
        while let Some(c) = heap.as_cons(l) {
            out.push(c);
            l = c.cdr();
        }
        out
    };
    // Back to the head: Emacs prints (1 2 3 . #0).
    cells[2].set_cdr(list.get());
    assert_eq!(prin1(&heap, list.get()), "(1 2 3 . #0)");
    // Back into the middle: ends, rather than looping.
    cells[2].set_cdr(heap.as_cons(list.get()).unwrap().cdr());
    let text = prin1(&heap, list.get());
    assert!(
        text.starts_with("(1 2 3 ") && text.contains(" . #"),
        "{text}"
    );
    // Inside itself.
    let a = heap.root(heap.list(&[fix(1)]));
    heap.as_cons(a.get()).unwrap().set_car(a.get());
    assert_eq!(prin1(&heap, a.get()), "(#0)");
    let v = heap.root(heap.make_vector(2, fix(0)));
    heap.as_vector(v.get()).unwrap()[1].set(heap.list(&[v.get()]));
    assert_eq!(prin1(&heap, v.get()), "[0 (#0)]");
}

#[test]
fn depth_limit() {
    let heap = Heap::new();
    let deep = heap.root(Value::NIL);
    for _ in 0..MAX_DEPTH + 10 {
        deep.set(heap.list(&[deep.get()]));
    }
    let text = prin1(&heap, deep.get());
    assert!(text.contains("..."), "cut off");
    assert_eq!(text.matches('(').count(), MAX_DEPTH);
}

#[test]
fn float_format() {
    for (x, want) in [
        (0.0, "0.0"),
        (-0.0, "-0.0"),
        (100.0, "100.0"),
        (0.1, "0.1"),
        (1.5, "1.5"),
        (1e20, "100000000000000000000.0"),
        (1e21, "1e+21"),
        (1.25e-7, "1.25e-07"),
        (0.000123, "0.000123"),
        (f64::INFINITY, "1.0e+INF"),
        (f64::NEG_INFINITY, "-1.0e+INF"),
        (f64::NAN, "0.0e+NaN"),
        (-f64::NAN, "-0.0e+NaN"),
        (1e300, "1e+300"),
    ] {
        assert_eq!(float_to_string(x), want, "{x:e}");
    }
}
