//! Source in, printed value or error out, through the whole pipeline:
//! reader, compiler, machine code, primitives.

use super::*;

/// Run `f` on a fresh runtime, then again collecting at every allocation.
fn each_runtime(f: impl Fn(&Runtime)) {
    for stress in [false, true] {
        let rt = Runtime::new();
        rt.heap().set_gc_stress(stress);
        f(&rt);
    }
}

fn eval(rt: &Runtime, src: &str) -> Result<String, Error> {
    rt.eval_str(src, None).map(|v| rt.prin1(v.get()))
}

fn check(cases: &[(&str, &str)]) {
    each_runtime(|rt| {
        for &(src, want) in cases {
            match eval(rt, src) {
                Ok(got) => assert_eq!(got, want, "{src}"),
                Err(e) => panic!("{src}: {e}"),
            }
        }
    });
}

#[test]
fn constants() {
    check(&[
        ("1", "1"),
        ("-4611686018427387904", "-4611686018427387904"),
        ("1.5", "1.5"),
        ("\"str\"", "\"str\""),
        ("[a (b)]", "[a (b)]"),
        ("nil", "nil"),
        ("t", "t"),
        (":key", ":key"),
        ("'x", "x"),
        ("'(a b . c)", "(a b . c)"),
        ("(quote (quote x))", "'x"),
        ("#'car", "car"),
        ("", "nil"),
        ("1 2 3", "3"),
    ]);
}

#[test]
fn control() {
    check(&[
        ("(if t 1 2)", "1"),
        ("(if nil 1 2)", "2"),
        ("(if nil 1)", "nil"),
        ("(if nil 1 2 3)", "3"),
        ("(if 0 'yes)", "yes"),
        ("(progn)", "nil"),
        ("(progn 1 2)", "2"),
        ("(and)", "t"),
        ("(and 1 2)", "2"),
        ("(and 1 nil 2)", "nil"),
        ("(or)", "nil"),
        ("(or nil 2 3)", "2"),
        ("(or nil nil)", "nil"),
        ("(cond)", "nil"),
        ("(cond (nil 1) (t 2))", "2"),
        ("(cond (nil 1) (3))", "3"),
        ("(cond (nil 1) (nil))", "nil"),
        ("(cond ((eq 'a 'a) 1 2))", "2"),
        ("(cond (nil))", "nil"),
        ("(prog1 1 2 3)", "1"),
        ("(prog1 (list 1) (list 2))", "(1)"),
    ]);
}

#[test]
fn variables() {
    check(&[
        ("(setq x 1)", "1"),
        ("(setq x 1) x", "1"),
        ("(setq)", "nil"),
        ("(setq a 1 b (+ a 1)) (list a b)", "(1 2)"),
        ("(let ((x 1)) x)", "1"),
        ("(let (x) x)", "nil"),
        ("(let ((x)) x)", "nil"),
        ("(let ((x 1) (y 2)) (list x y))", "(1 2)"),
        ("(let ((x 1)) (let ((x 2)) x))", "2"),
        ("(let ((x 1)) (let ((x 2))) x)", "1"),
        ("(let ((x 1)) (let ((x 2) (y x)) y))", "1"),
        ("(let ((x 1)) (let* ((x 2) (y x)) y))", "2"),
        ("(let ((x 1)) (setq x 5) x)", "5"),
        ("(setq g 1) (let ((g 2)) g)", "2"),
        ("(setq g 1) (let ((g 2)) (setq g 3)) g", "1"),
        ("(let ((x 1)) (+ x (let ((y 10)) (+ x y))))", "12"),
    ]);
}

#[test]
fn loops() {
    check(&[
        ("(while nil)", "nil"),
        (
            "(let ((i 0) (acc nil)) (while (< i 5) (setq acc (cons i acc)) (setq i (+ i 1))) acc)",
            "(4 3 2 1 0)",
        ),
    ]);
}

#[test]
fn calls() {
    check(&[
        ("(car '(1 2))", "1"),
        ("(cdr '(1 2))", "(2)"),
        ("(car nil)", "nil"),
        ("(cons 1 2)", "(1 . 2)"),
        ("(list)", "nil"),
        ("(list 1 (list 2 3) 4)", "(1 (2 3) 4)"),
        ("(+)", "0"),
        ("(+ 1 2 3)", "6"),
        ("(+ 1 2.5)", "3.5"),
        ("(- 5)", "-5"),
        ("(- 10 1 2)", "7"),
        ("(* 2 3 4)", "24"),
        ("(< 1 2 3)", "t"),
        ("(< 1 3 2)", "nil"),
        ("(= 1 1.0)", "t"),
        ("(>= 2 2 1)", "t"),
        ("(eq 'a 'a)", "t"),
        ("(eq \"a\" \"a\")", "nil"),
        ("(null nil)", "t"),
        ("#'car", "car"),
        ("(car (cdr (car '((1 2)))))", "2"),
    ]);
}

#[test]
fn functions_print() {
    let rt = Runtime::new();
    let car = rt
        .heap()
        .as_symbol(rt.heap().intern("car"))
        .unwrap()
        .function();
    assert_eq!(rt.prin1(car), "#<subr car>");
}

/// `(src, condition, message, line:col)`.
#[test]
fn errors() {
    let cases = [
        (
            "x",
            "(void-variable x)",
            "Symbol's value as variable is void: x",
            "1:1",
        ),
        (
            "\n  (car (foo))",
            "(void-function foo)",
            "Symbol's function definition is void: foo",
            "2:8",
        ),
        (
            "(car 1)",
            "(wrong-type-argument listp 1)",
            "Wrong type argument: listp, 1",
            "1:1",
        ),
        (
            "(list (car\n 'a))",
            "(wrong-type-argument listp a)",
            "Wrong type argument: listp, a",
            "1:7",
        ),
        (
            "(car)",
            "(wrong-number-of-arguments #<subr car> 0)",
            "Wrong number of arguments: #<subr car>, 0",
            "1:1",
        ),
        (
            "(setq nil 1)",
            "(setting-constant nil)",
            "Attempt to set a constant symbol: nil",
            "1:1",
        ),
        (
            "(setq :k 1)",
            "(setting-constant :k)",
            "Attempt to set a constant symbol: :k",
            "1:1",
        ),
        (
            "(let ((t 1)) t)",
            "(setting-constant t)",
            "Attempt to set a constant symbol: t",
            "1:1",
        ),
        (
            "(let ((1 1)) t)",
            "(wrong-type-argument symbolp 1)",
            "Wrong type argument: symbolp, 1",
            "1:1",
        ),
        (
            "(if)",
            "(wrong-number-of-arguments if 0)",
            "Wrong number of arguments: if, 0",
            "1:1",
        ),
        (
            "(setq a)",
            "(wrong-number-of-arguments setq 1)",
            "Wrong number of arguments: setq, 1",
            "1:1",
        ),
        (
            "(quote 1 2)",
            "(wrong-number-of-arguments quote 2)",
            "Wrong number of arguments: quote, 2",
            "1:1",
        ),
        (
            "(1 2)",
            "(invalid-function 1)",
            "Invalid function: 1",
            "1:1",
        ),
        (
            "(+ 1 . 2)",
            "(wrong-type-argument listp (+ 1 . 2))",
            "Wrong type argument: listp, (+ 1 . 2)",
            "1:1",
        ),
        (
            "(+ 'a)",
            "(wrong-type-argument number-or-marker-p a)",
            "Wrong type argument: number-or-marker-p, a",
            "1:1",
        ),
        (
            "(* 4611686018427387903 2)",
            "(overflow-error)",
            "Arithmetic overflow error",
            "1:1",
        ),
        (
            "(nil)",
            "(void-function nil)",
            "Symbol's function definition is void: nil",
            "1:1",
        ),
        (
            "(car",
            "(invalid-read-syntax \"end of input inside a list opened at 1:1\")",
            "Invalid read syntax: end of input inside a list opened at 1:1",
            "1:5",
        ),
        (
            "(setq x 1)\n(progn\n  x\n  (car x))",
            "(wrong-type-argument listp 1)",
            "Wrong type argument: listp, 1",
            "4:3",
        ),
    ];
    each_runtime(|rt| {
        for (src, condition, message, pos) in cases {
            let e = rt
                .eval_str(src, Some("test.el"))
                .map(|v| rt.prin1(v.get()))
                .unwrap_err();
            assert_eq!(e.condition, condition, "{src}");
            assert_eq!(e.message, message, "{src}");
            assert_eq!(e.to_string(), format!("test.el:{pos}: {message}"), "{src}");
        }
    });
}

#[test]
fn values_survive_an_error() {
    each_runtime(|rt| {
        assert!(eval(rt, "(setq x (list 1 2)) (car 'a)").is_err());
        assert_eq!(eval(rt, "x").unwrap(), "(1 2)");
        assert_eq!(
            rt.heap().stack.live().len(),
            0,
            "the Lisp stack is empty again"
        );
    });
}

#[test]
fn rust_primitives() {
    each_runtime(|rt| {
        rt.defun("twice", 1, Some(1), |cx, a| {
            cx.funcall(cx.heap().intern("list"), &[a[0], a[0]])
        });
        rt.defun("fail", 0, None, |cx, _| Err(cx.error("it failed")));
        assert_eq!(eval(rt, "(twice (+ 1 2))").unwrap(), "(3 3)");
        let e = eval(rt, "(progn\n (fail 1 2))").unwrap_err();
        assert_eq!(e.condition, "(error \"it failed\")");
        assert_eq!(e.to_string(), "2:2: it failed");
        assert!(
            eval(rt, "(twice)")
                .unwrap_err()
                .message
                .contains("#<subr twice>, 0")
        );
    });
}

#[test]
fn funcall_from_rust() {
    let rt = Runtime::new();
    let plus = rt.heap().intern("+");
    let three = rt.funcall(
        plus,
        &[Value::fixnum(1).unwrap(), Value::fixnum(2).unwrap()],
    );
    assert_eq!(three.unwrap().as_fixnum(), Some(3));
    assert!(rt.funcall(rt.heap().intern("nope"), &[]).is_err());
    assert!(rt.funcall(Value::fixnum(1).unwrap(), &[]).is_err());
    // An alias: a symbol in a function cell.
    let alias = rt.heap().intern("plus");
    rt.heap().as_symbol(alias).unwrap().set_function(plus);
    assert_eq!(eval(&rt, "(plus 2 2)").unwrap(), "4");
    // A loop of aliases.
    rt.heap().as_symbol(plus).unwrap().set_function(alias);
    assert_eq!(
        eval(&rt, "(plus 1)").unwrap_err().condition,
        "(cyclic-function-indirection plus)"
    );
}

#[test]
fn code_is_freed() {
    let rt = Runtime::new();
    for i in 0..200 {
        eval(&rt, &format!("(list {i})")).unwrap();
    }
    rt.heap().collect();
    assert!(
        rt.heap().codes.borrow().is_empty(),
        "every form's code freed"
    );
    // Code still referenced stays.
    let f = compile::compile(&rt, Value::fixnum(7).unwrap(), &|_| None, None).unwrap();
    rt.heap().collect();
    assert_eq!(rt.heap().codes.borrow().len(), 1);
    assert_eq!(rt.funcall(f.get(), &[]).unwrap().as_fixnum(), Some(7));
}

#[test]
fn deep_expressions() {
    // Nested calls take frame slots, not machine stack per level.
    let src = "(+ 1 ".repeat(400) + "0" + &")".repeat(400);
    check(&[(&src, "400")]);
}
