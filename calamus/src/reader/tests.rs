//! Text in, printed form out (so these lean on the printer too), and every
//! error with its position.

use super::*;
use crate::prin1;

/// The one form in `src`, printed.
fn read_one(heap: &Heap, src: &str) -> Result<String, ReadError> {
    let mut reader = Reader::new(heap, src);
    let form = reader.read()?.expect("a form");
    assert!(reader.read()?.is_none(), "one form in {src:?}");
    Ok(prin1(heap, form.get()))
}

/// Run `f` on a fresh heap, then again collecting at every allocation.
fn each_heap(f: impl Fn(&Heap)) {
    for stress in [false, true] {
        let heap = Heap::new();
        heap.set_gc_stress(stress);
        f(&heap);
    }
}

fn check(cases: &[(&str, &str)]) {
    each_heap(|heap| {
        for &(src, want) in cases {
            assert_eq!(read_one(heap, src).as_deref(), Ok(want), "{src:?}");
        }
    });
}

#[test]
fn integers() {
    check(&[
        ("42", "42"),
        ("-7", "-7"),
        ("+3", "3"),
        ("1.", "1"),
        ("4611686018427387903", "4611686018427387903"),
        ("-4611686018427387904", "-4611686018427387904"),
        ("#x1F", "31"),
        ("#b-101", "-5"),
        ("#o17", "15"),
        ("#36rZZ", "1295"),
        ("#2r11", "3"),
    ]);
}

#[test]
fn floats() {
    check(&[
        ("1.5", "1.5"),
        (".5", "0.5"),
        ("-.5", "-0.5"),
        ("1e3", "1000.0"),
        ("1.5e-3", "0.0015"),
        ("-0.0", "-0.0"),
        ("0.000001", "0.000001"),
        ("1e-7", "1e-07"),
        ("1e21", "1e+21"),
        ("123456.789", "123456.789"),
        ("1.0e+INF", "1.0e+INF"),
        ("-1.0e+INF", "-1.0e+INF"),
        ("0.0e+NaN", "0.0e+NaN"),
    ]);
}

#[test]
fn symbols() {
    check(&[
        ("foo", "foo"),
        ("foo-bar?", "foo-bar?"),
        ("+", "+"),
        ("-", "-"),
        ("1+", "1+"),
        ("a#b", "a#b"),
        ("1e", "1e"),
        (".b", ".b"),
        ("\\1", "\\1"),
        ("foo\\ bar", "foo\\ bar"),
        ("\\#a", "\\#a"),
        ("\\?", "\\?"),
        ("\\.", "\\."),
        ("##", "##"),
        (":key", ":key"),
        ("nil", "nil"),
        ("t", "t"),
        ("#:gensym", "gensym"),
        ("héllo", "héllo"),
    ]);
}

#[test]
fn lists_and_vectors() {
    check(&[
        ("()", "nil"),
        ("(a b c)", "(a b c)"),
        ("(a b . c)", "(a b . c)"),
        ("(a . (b c))", "(a b c)"),
        ("(a .5)", "(a 0.5)"),
        ("( a\n\tb )", "(a b)"),
        ("(a (b) [c \"d\"])", "(a (b) [c \"d\"])"),
        ("[]", "[]"),
        ("[1 [2] (3)]", "[1 [2] (3)]"),
        ("'x", "'x"),
        ("' x", "'x"),
        ("(quote x)", "'x"),
        ("(quote x y)", "(quote x y)"),
        ("#'car", "#'car"),
        ("`(a ,b ,@c)", "`(a ,b ,@c)"),
        ("; comment\n  x ; another", "x"),
    ]);
}

#[test]
fn strings() {
    check(&[
        (r#""plain""#, r#""plain""#),
        (r#""a\nb""#, "\"a\nb\""),
        (r#""\x41\ b""#, r#""Ab""#),
        (r#""\u00e9""#, r#""é""#),
        (r#""\U0001F600""#, "\"\u{1F600}\""),
        (r#""\N{U+1F600}""#, "\"\u{1F600}\""),
        (r#""\101""#, r#""A""#),
        ("\"a\\\nb\"", r#""ab""#),
        (r#""\"\\""#, r#""\"\\""#),
        (r#""\C-a\^?""#, "\"\u{1}\u{7f}\""),
        (r#""\s-""#, r#"" -""#),
        (r#""\e\d\q""#, "\"\u{1b}\u{7f}q\""),
    ]);
}

#[test]
fn characters() {
    let meta = 1 << 27;
    let ctrl = 1 << 26;
    let sup = 1 << 23;
    let cases = [
        ("?a", 97),
        ("?é", 233),
        ("?\\n", 10),
        ("?\\(", 40),
        ("?\\\\", 92),
        ("?\\s", 32),
        ("?\\C-a", 1),
        ("?\\^@", 0),
        ("?\\C-?", 127),
        ("?\\C-%", 37 | ctrl),
        ("?\\M-a", 97 | meta),
        ("?\\C-\\M-a", 1 | meta),
        ("?\\s-a", 97 | sup),
        ("?\\x41", 65),
        ("?\\u00e9", 233),
        ("?\\101", 65),
    ];
    each_heap(|heap| {
        for (src, want) in cases {
            assert_eq!(read_one(heap, src), Ok(want.to_string()), "{src:?}");
        }
        assert_eq!(read_one(heap, "(?a ?b)").unwrap(), "(97 98)");
    });
}

#[test]
fn errors() {
    let cases = [
        ("(a b", "1:5", "end of input inside a list opened at 1:1"),
        ("(a\n  (b\n", "3:1", "inside a list opened at 2:3"),
        ("[a", "1:3", "end of input inside a vector opened at 1:1"),
        (")", "1:1", "unexpected `)`"),
        ("  ]", "1:3", "unexpected `]`"),
        ("(a ]", "1:4", "expected `)`"),
        ("[a )", "1:4", "expected `]`"),
        ("\"abc", "1:1", "end of input inside a string"),
        ("(. a)", "1:2", "nothing before `.`"),
        ("(a .)", "1:4", "nothing after `.`"),
        ("(a . b c)", "1:8", "more than one object after `.`"),
        (".", "1:1", "`.` outside a list"),
        ("'", "1:1", "nothing after `'`"),
        ("(foo ,)", "1:6", "nothing after `,`"),
        ("4611686018427387904", "1:1", "out of range"),
        ("#x8000000000000000", "1:1", "out of range"),
        ("#q", "1:1", "invalid `#` syntax"),
        ("#37r1", "1:1", "radix from 2 to 36"),
        ("#3", "1:1", "radix from 2 to 36"),
        ("#xg", "1:1", "invalid base-16 integer `g`"),
        ("?ab", "1:1", "must end at a delimiter"),
        ("?", "1:1", "end of input after `?`"),
        ("foo\\", "1:4", "end of input after `\\`"),
        ("\"\\x\"", "1:2", "`\\x` needs hex digits"),
        ("\"\\u12\"", "1:2", "`\\u` needs 4 hex digits"),
        ("\"\\x110000\"", "1:2", "not a Unicode character"),
        ("\"\\uD800\"", "1:2", "not a valid character in a string"),
        ("\"\\M-a\"", "1:2", "`\\M-` isn't allowed in a string"),
        ("\"\\C-%\"", "1:2", "control character can't be in a string"),
        (
            "\"\\N{LATIN SMALL LETTER A}\"",
            "1:2",
            "not character names",
        ),
        ("(a\n b\n  \"c)", "3:3", "end of input inside a string"),
    ];
    for (src, pos, message) in cases {
        let heap = Heap::new();
        let mut reader = Reader::new(&heap, src);
        let error = loop {
            match reader.read() {
                Ok(Some(_)) => continue,
                Ok(None) => panic!("no error reading {src:?}"),
                Err(e) => break e,
            }
        };
        assert_eq!(error.pos.to_string(), pos, "{src:?}: {error}");
        assert!(error.message.contains(message), "{src:?}: {error}");
    }
}

#[test]
fn nesting_limit() {
    let heap = Heap::new();
    let deep = "(".repeat(MAX_DEPTH) + &")".repeat(MAX_DEPTH);
    assert!(read_one(&heap, &deep).is_ok());
    let too_deep = "(".repeat(MAX_DEPTH + 2) + &")".repeat(MAX_DEPTH + 2);
    let error = read_one(&heap, &too_deep).unwrap_err();
    assert!(error.message.contains("nesting too deep"), "{error}");
}

#[test]
fn positions() {
    let heap = Heap::new();
    let src = "(a\n (b c)\n 'd)\n\n  [e]";
    let mut reader = Reader::new(&heap, src);
    let outer = reader.read().unwrap().unwrap();
    let pos = |line, col| Some(Pos { line, col });
    assert_eq!(reader.position(outer.get()), pos(1, 1));
    let items: Vec<Value> = {
        let mut out = Vec::new();
        let mut list = outer.get();
        while let Some(cons) = heap.as_cons(list) {
            out.push(cons.car());
            list = cons.cdr();
        }
        out
    };
    assert_eq!(reader.position(items[1]), pos(2, 2));
    assert_eq!(reader.position(items[2]), pos(3, 2), "the quote");
    assert_eq!(reader.position(items[0]), None, "symbols have none");
    reader.read().unwrap().unwrap();
    assert_eq!(reader.pos(), Pos { line: 5, col: 6 });
}

#[test]
fn several_forms() {
    each_heap(|heap| {
        let mut reader = Reader::new(heap, "a (b) \"c\" 4 ; end");
        let mut printed = Vec::new();
        while let Some(form) = reader.read().unwrap() {
            printed.push(prin1(heap, form.get()));
        }
        assert_eq!(printed, ["a", "(b)", "\"c\"", "4"]);
    });
}

#[test]
fn number_tokens() {
    assert_eq!(number_syntax("12"), Some(Number::Int(12)));
    assert_eq!(number_syntax("-12."), Some(Number::Int(-12)));
    assert_eq!(number_syntax("1.5e2"), Some(Number::Float(150.0)));
    assert_eq!(number_syntax("1.e2"), Some(Number::Float(100.0)));
    for symbol in [
        "", "+", "-", ".", "e5", "1e", "1e+", "1.5.", "1x", "--1", "+-1", "1.0e+inf",
    ] {
        assert_eq!(number_syntax(symbol), None, "{symbol:?}");
    }
    let huge = "9".repeat(60);
    assert_eq!(number_syntax(&huge), Some(Number::Int(i128::MAX)));
}
