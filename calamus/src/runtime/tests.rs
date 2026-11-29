//! Source in, printed value or error out, through the whole pipeline:
//! reader, compiler, machine code, primitives.

use super::*;

/// Run `f` on a fresh runtime, then again collecting at every allocation.
pub(crate) fn each_runtime(f: impl Fn(&Runtime)) {
    for stress in [false, true] {
        let rt = Runtime::new();
        rt.heap().set_gc_stress(stress);
        f(&rt);
    }
}

pub(crate) fn eval(rt: &Runtime, src: &str) -> Result<String, Error> {
    rt.eval_str(src, None).map(|v| rt.prin1(v.get()))
}

/// Each source's value, printed. They run in order on one runtime.
pub(crate) fn check(cases: &[(&str, &str)]) {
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
fn dynamic_binding() {
    check(&[
        // A plain global: `let` makes a lexical variable, which the
        // function doesn't see.
        (
            "(setq lex 1) (fset 'get-lex (lambda () lex)) (let ((lex 2)) (get-lex))",
            "1",
        ),
        ("(special-variable-p 'lex)", "nil"),
        // A dynamic one: the function sees the binding until the `let`
        // ends.
        (
            "(defvar dyn 1) (fset 'get-dyn (lambda () dyn)) (list (let ((dyn 2)) (get-dyn)) dyn)",
            "(2 1)",
        ),
        ("(special-variable-p 'dyn)", "t"),
        ("(let ((dyn 2)) (let ((dyn 3)) (get-dyn)))", "3"),
        ("(let ((dyn 2)) (let ((dyn 3))) (get-dyn))", "2"),
        ("(list (let ((dyn 2)) (setq dyn 3) (get-dyn)) dyn)", "(3 1)"),
        ("(list (let ((dyn 2)) (set 'dyn 4) (get-dyn)) dyn)", "(4 1)"),
        // A closure doesn't capture it: it sees whatever binding is
        // current when it runs.
        ("(let ((dyn 2)) (funcall (lambda () dyn)))", "2"),
        ("(funcall (let ((dyn 2)) (lambda () dyn)))", "1"),
        // `let` computes every value before binding; `let*` binds each
        // as it goes.
        ("(let ((dyn 10) (y dyn)) (list (get-dyn) y))", "(10 1)"),
        ("(let* ((dyn 10) (y (get-dyn))) (list dyn y))", "(10 10)"),
        (
            "(let* ((a 1) (dyn (+ a 1)) (b (get-dyn)) (c b)) (list a dyn b c))",
            "(1 2 2 2)",
        ),
        // Parameters.
        (
            "(fset 'with-dyn (lambda (dyn) (get-dyn))) (list (with-dyn 7) dyn)",
            "(7 1)",
        ),
        (
            "(funcall (lambda (a &optional dyn) (list a (get-dyn))) 1)",
            "(1 nil)",
        ),
        ("(funcall (lambda (&rest dyn) (get-dyn)) 1 2)", "(1 2)"),
        // `defvar` sets only a void variable, and doesn't evaluate the
        // value otherwise; `defconst` always sets it.
        ("(defvar dyn (car 1))", "dyn"),
        ("dyn", "1"),
        ("(defvar dv-new (+ 1 2)) dv-new", "3"),
        ("(defvar dv-none)", "dv-none"),
        (
            "(list (boundp 'dv-none) (special-variable-p 'dv-none))",
            "(nil t)",
        ),
        (
            "(list (let ((dv-none 1)) (symbol-value 'dv-none)) (boundp 'dv-none))",
            "(1 nil)",
        ),
        ("(defconst dc 1) (defconst dc 2) dc", "2"),
        ("(setq dc 3) (list dc (special-variable-p 'dc))", "(3 t)"),
        // Declared earlier in the same top-level form.
        (
            "(progn (defvar dv-later 1) (fset 'get-later (lambda () dv-later)) \
             (let ((dv-later 2)) (get-later)))",
            "2",
        ),
        // `condition-case`'s variable.
        (
            "(defvar dv-err 'outer) (fset 'get-err (lambda () dv-err)) \
             (list (condition-case dv-err (car 1) (error (get-err))) dv-err)",
            "((wrong-type-argument listp 1) outer)",
        ),
        ("(condition-case dv-err 5 (:success (get-err)))", "5"),
    ]);
}

#[test]
fn dynamic_binding_unwinds() {
    check(&[
        ("(defvar dyn 1) (fset 'get-dyn (lambda () dyn)) nil", "nil"),
        // Undone before the handler runs, as in Emacs.
        (
            "(list (condition-case nil (let ((dyn 2)) (car 1)) (error (get-dyn))) dyn)",
            "(1 1)",
        ),
        (
            "(list (catch 'tag (let ((dyn 2)) (throw 'tag (get-dyn)))) dyn)",
            "(2 1)",
        ),
        // Through frames: the error is in a function called inside.
        (
            "(fset 'fail (lambda (dyn) (car dyn))) \
             (list (condition-case nil (fail 'x) (error (get-dyn))) dyn)",
            "(1 1)",
        ),
        // A cleanup inside the `let` still sees the binding.
        (
            "(setq seen nil) (catch 'tag (let ((dyn 2)) (unwind-protect (throw 'tag 0) \
             (setq seen (get-dyn))))) (list seen dyn)",
            "(2 1)",
        ),
        (
            "(let* ((dyn 2) (x (condition-case nil (car 1) (error (get-dyn))))) x)",
            "2",
        ),
        // The outer value lives only in the frame meanwhile.
        (
            "(defvar dv-list (list 'a)) (let ((dv-list 1)) (garbage-collect) (list dv-list))",
            "(1)",
        ),
        ("dv-list", "(a)"),
        (
            "(let ((dyn (list 1 2))) (garbage-collect) (get-dyn))",
            "(1 2)",
        ),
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
fn lambdas() {
    check(&[
        ("(funcall (lambda () 1))", "1"),
        ("(funcall (lambda ()))", "nil"),
        ("((lambda (x) x) 1)", "1"),
        ("(funcall #'(lambda (x y) (list x y)) 1 2)", "(1 2)"),
        ("(funcall (lambda (x) \"doc\" x) 1)", "1"),
        ("(funcall (lambda (&optional a b) (list a b)))", "(nil nil)"),
        (
            "(funcall (lambda (a &optional b c) (list a b c)) 1 2)",
            "(1 2 nil)",
        ),
        ("(funcall (lambda (&rest r) r))", "nil"),
        (
            "(funcall (lambda (a &optional b &rest r) (list a b r)) 1 2 3 4)",
            "(1 2 (3 4))",
        ),
        (
            "(funcall (lambda (a &optional b &rest r) (list a b r)) 1)",
            "(1 nil nil)",
        ),
        ("(funcall (lambda (x) (setq x (+ x 1)) x) 1)", "2"),
        ("(funcall 'list 1 2)", "(1 2)"),
        ("(funcall #'+ 1 2)", "3"),
        ("(let ((f 'funcall)) (funcall f #'list 1))", "(1)"),
        ("(fset 'add1 (lambda (x) (+ x 1))) (add1 2)", "3"),
        (
            "(fset 'fact (lambda (n) (if (< n 2) 1 (* n (fact (- n 1)))))) (fact 10)",
            "3628800",
        ),
        // A lambda that captures nothing is the same object every time;
        // one that captures something is a new closure.
        ("(fset 'g (lambda () (lambda () 1))) (eq (g) (g))", "t"),
        (
            "(fset 'h (lambda (x) (lambda () x))) (eq (h 1) (h 1))",
            "nil",
        ),
    ]);
}

#[test]
fn closures() {
    check(&[
        ("(let ((x 1)) (funcall (lambda () x)))", "1"),
        // A counter: the variable outlives its `let`, each closure has
        // its own.
        (
            "(fset 'make-counter (lambda () (let ((n 0)) (lambda () (setq n (+ n 1))))))
             (let ((c (make-counter)) (d (make-counter)))
               (funcall c) (funcall c)
               (list (funcall c) (funcall d)))",
            "(3 1)",
        ),
        // Two closures and the owner share one variable.
        (
            "(let ((x 0))
               (let ((inc (lambda () (setq x (+ x 1)))) (get (lambda () x)))
                 (funcall inc) (funcall inc) (setq x (+ x 10))
                 (list (funcall get) x)))",
            "(12 12)",
        ),
        // A variable nothing assigns is copied: the closure sees the
        // binding it was made in.
        (
            "(let ((x 1)) (let ((f (lambda () x))) (let ((x 2)) (funcall f))))",
            "1",
        ),
        // Passed on by a function that doesn't use it itself.
        (
            "(let ((x 5)) (funcall (funcall (lambda () (lambda () x)))))",
            "5",
        ),
        (
            "(let ((x 5)) (funcall (funcall (lambda () (lambda () (setq x 6))))) x)",
            "6",
        ),
        // Parameters, boxed or not.
        (
            "(funcall (funcall (lambda (x) (lambda (y) (list x y))) 1) 2)",
            "(1 2)",
        ),
        (
            "(let ((f (funcall (lambda (x &rest r) (lambda () (setq x (cons x r)))) 1 2 3)))
               (funcall f) (funcall f))",
            "((1 2 3) 2 3)",
        ),
        // Each time round the loop, `let` binds a new variable.
        (
            "(let ((i 0) (fs nil))
               (while (< i 3)
                 (let ((j i)) (setq fs (cons (lambda () j) fs)))
                 (setq i (+ i 1)))
               (list (funcall (car fs)) (funcall (car (cdr fs)))))",
            "(2 1)",
        ),
        (
            "(let ((i 0) (fs nil))
               (while (< i 3)
                 (let ((j i)) (setq fs (cons (lambda () (setq j (* j 10))) fs)))
                 (setq i (+ i 1)))
               (list (funcall (car fs)) (funcall (car (cdr fs)))))",
            "(20 10)",
        ),
        (
            "(let ((f (let ((x (list 1 2))) (lambda () x)))) (garbage-collect) (funcall f))",
            "(1 2)",
        ),
    ]);
}

/// Open-coded primitives: the fast path, and the primitive when it
/// doesn't apply. Variables keep the compiler from seeing constants.
#[test]
fn open_coded() {
    check(&[
        (
            "(let ((a 3) (b 4)) (list (+ a b) (- a b) (- a) (1+ a) (1- a)))",
            "(7 -1 -3 4 2)",
        ),
        (
            "(let ((a 3) (b 4)) (list (< a b) (> a b) (<= a a) (>= a b) (= a a)))",
            "(t nil t nil t)",
        ),
        ("(let ((a -3) (b 4)) (list (< a b) (> a b)))", "(t nil)"),
        (
            "(let ((a 'x)) (list (eq a 'x) (eq a 'y) (null a) (not nil)))",
            "(t nil nil t)",
        ),
        (
            "(let ((l '(1 2))) (list (car l) (cdr l) (car nil) (cdr nil)))",
            "(1 (2) nil nil)",
        ),
        ("(let ((a 1)) (cons a (cons 2 nil)))", "(1 2)"),
        // Floats take the slow path.
        (
            "(let ((a 1.5) (b 1)) (list (+ a b) (- b a) (- a) (1+ a) (< b a) (= b 1.0)))",
            "(2.5 -0.5 -1.5 2.5 t t)",
        ),
        // The edges of the fixnum range.
        (
            "(let ((a 4611686018427387902)) (1+ a))",
            "4611686018427387903",
        ),
        (
            "(let ((a -4611686018427387903)) (list (1- a) (- a)))",
            "(-4611686018427387904 4611686018427387903)",
        ),
        (
            "(let ((a 4611686018427387903) (b -4611686018427387904)) (list (+ a b) (- b -1)))",
            "(-1 -4611686018427387903)",
        ),
        // Other numbers of arguments are ordinary calls.
        ("(list (+ 1 2 3) (- 10 1 2) (< 1 2 3) (+))", "(6 7 t 0)"),
        // Redefining one doesn't change compiled calls (as in Emacs), only
        // calls through the symbol.
        (
            "(fset 'car #'cdr) (list (car '(1 2)) (funcall 'car '(1 2)))",
            "(1 (2))",
        ),
    ]);
}

#[test]
fn open_coded_errors() {
    let cases = [
        (
            "(let ((a 'x))\n  (car a))",
            "(wrong-type-argument listp x)",
            "2:3",
        ),
        (
            "(let ((a t)) (cdr a))",
            "(wrong-type-argument listp t)",
            "1:14",
        ),
        (
            "(let ((a 'x)) (+ 1 a))",
            "(wrong-type-argument number-or-marker-p x)",
            "1:15",
        ),
        (
            "(let ((a 4611686018427387903)) (1+ a))",
            "(overflow-error)",
            "1:32",
        ),
        (
            "(let ((a -4611686018427387904)) (- a))",
            "(overflow-error)",
            "1:33",
        ),
        (
            "(let ((a 4611686018427387903)) (+ a a))",
            "(overflow-error)",
            "1:32",
        ),
        (
            "(let ((a -4611686018427387904)) (- a 1))",
            "(overflow-error)",
            "1:33",
        ),
        (
            "(let ((a 'x)) (< a 1))",
            "(wrong-type-argument number-or-marker-p x)",
            "1:15",
        ),
    ];
    each_runtime(|rt| {
        for (src, condition, pos) in cases {
            let e = rt.eval_str(src, None).unwrap_err();
            assert_eq!(e.condition, condition, "{src}");
            assert_eq!(e.location.unwrap().pos.to_string(), pos, "{src}");
        }
    });
}

#[test]
fn inline_cons_collects() {
    // 16 bytes a cons, 256K of them: past the 1 MiB threshold several
    // times, so inline allocation must still trigger collections.
    let rt = Runtime::new();
    let src = "(let ((i 0) (keep nil))
                 (while (< i 262144)
                   (cons i nil)
                   (if (= i 1000) (setq keep (cons 'a (cons 'b nil))))
                   (setq i (1+ i)))
                 keep)";
    assert_eq!(eval(&rt, src).unwrap(), "(a b)");
    assert!(rt.heap().stats().collections >= 2);
}

#[test]
fn condition_case() {
    check(&[
        ("(condition-case nil 1 (error 2))", "1"),
        ("(condition-case nil (car 1) (error 2))", "2"),
        (
            "(condition-case e (car 1) (error e))",
            "(wrong-type-argument listp 1)",
        ),
        (
            "(condition-case e (car 1) (void-variable 'no) (wrong-type-argument (cdr e)))",
            "(listp 1)",
        ),
        (
            "(condition-case nil (car 1) ((void-variable wrong-type-argument) 'yes))",
            "yes",
        ),
        ("(condition-case nil (car 1) (t 'any))", "any"),
        ("(condition-case nil (car 1) (error))", "nil"),
        // A condition matches its parents (`error-conditions`).
        (
            "(condition-case nil (signal 'overflow-error nil) (arith-error 'parent))",
            "parent",
        ),
        // A symbol with no conditions matches only `t`.
        (
            "(condition-case e (signal 'mine '(1 2)) (error 'no) (t e))",
            "(mine 1 2)",
        ),
        (
            "(condition-case v (+ 1 2) (:success (list 'ok v)) (error 'no))",
            "(ok 3)",
        ),
        // From a function further down.
        (
            "(fset 'f (lambda (x) (car x))) (condition-case nil (list (f 1)) (error 'caught))",
            "caught",
        ),
        // Not the inner one's, so the outer one's.
        (
            "(condition-case nil
               (condition-case nil (car 1) (void-variable 'inner))
               (error 'outer))",
            "outer",
        ),
        // An error in a handler goes to the next one out.
        (
            "(condition-case nil (condition-case nil (car 1) (error (car 2))) (error 'outer))",
            "outer",
        ),
        // The variable is lexical: a closure can capture it.
        (
            "(funcall (condition-case e (car 1) (error (lambda () (car e)))))",
            "wrong-type-argument",
        ),
        // Errors from compiled code, not calls.
        (
            "(condition-case e undefined (void-variable (cdr e)))",
            "(undefined)",
        ),
        (
            "(let ((x 'a)) (condition-case nil (1+ x) (wrong-type-argument 'slow)))",
            "slow",
        ),
        (
            "(condition-case nil (setq nil 1) (setting-constant 'constant))",
            "constant",
        ),
        (
            "(let ((i 0) (n 0))
               (while (< i 5)
                 (condition-case nil (car i) (error (setq n (1+ n))))
                 (setq i (1+ i)))
               n)",
            "5",
        ),
        // Slots in use around it are left alone.
        (
            "(list 1 (condition-case nil (car 1) (error 2)) 3)",
            "(1 2 3)",
        ),
    ]);
}

#[test]
fn unwind_protect() {
    check(&[
        ("(unwind-protect 1 2 3)", "1"),
        (
            "(let ((log nil))
               (unwind-protect (setq log (cons 'body log)) (setq log (cons 'cleanup log)))
               log)",
            "(cleanup body)",
        ),
        (
            "(let ((log nil)) (condition-case nil (unwind-protect (car 1) (setq log 'cleaned)) (error log)))",
            "cleaned",
        ),
        // The exit survives a cleanup that handles an error of its own...
        (
            "(condition-case e
               (unwind-protect (car 1) (condition-case nil (car 2) (error nil)))
               (error e))",
            "(wrong-type-argument listp 1)",
        ),
        // ...but an error from the cleanup replaces it.
        (
            "(condition-case e (unwind-protect (car 1) (cdr 'x)) (error e))",
            "(wrong-type-argument listp x)",
        ),
        (
            "(let ((log nil))
               (list (catch 'done (unwind-protect (throw 'done 1) (setq log 'cleaned))) log))",
            "(1 cleaned)",
        ),
    ]);
    // The saved exit keeps its location.
    each_runtime(|rt| {
        let e = rt
            .eval_str("(unwind-protect\n (car 1)\n (list 2))", None)
            .unwrap_err();
        assert_eq!(e.to_string(), "2:2: Wrong type argument: listp, 1");
    });
}

#[test]
fn catch_throw() {
    check(&[
        ("(catch 'x 1)", "1"),
        ("(catch 'x (throw 'x 2) 3)", "2"),
        ("(catch 'outer (catch 'inner (throw 'outer 1)) 2)", "1"),
        // The innermost catch for the tag.
        ("(catch 'x (catch 'x (throw 'x 1)) 2)", "2"),
        (
            "(fset 'thrower (lambda (v) (throw 'tag v))) (catch 'tag (list (thrower 5)))",
            "5",
        ),
        // Tags compare with `eq`, and are evaluated.
        (
            "(let ((tag (list 1))) (catch tag (throw tag 'found)))",
            "found",
        ),
        // Through a primitive.
        ("(catch 'x (funcall #'throw 'x 3))", "3"),
        // `condition-case` doesn't handle throws, even with `t`.
        (
            "(catch 'x (condition-case nil (throw 'x 1) (t 'wrong)))",
            "1",
        ),
        // A throw with no catch is an error at the throw.
        (
            "(condition-case e (throw 'nowhere 1) (no-catch e))",
            "(no-catch nowhere 1)",
        ),
        (
            "(catch 'x (condition-case e (throw 'y 1) (no-catch (throw 'x (cdr e)))))",
            "(y 1)",
        ),
    ]);
    each_runtime(|rt| {
        assert!(eval(rt, "(catch 'x (car 1))").is_err());
        assert!(rt.catches.borrow().is_empty(), "catches left on an error");
    });
}

#[test]
fn handler_errors() {
    let cases = [
        (
            "(throw 'nowhere 1)",
            "(no-catch nowhere 1)",
            "No catch for tag: nowhere, 1",
        ),
        ("(signal 'quit nil)", "(quit)", "Quit"),
        ("(signal 'mine '(1))", "(mine 1)", "peculiar error: 1"),
        (
            "(condition-case 1 x)",
            "(wrong-type-argument symbolp 1)",
            "Wrong type argument: symbolp, 1",
        ),
        (
            "(condition-case nil 1 2)",
            "(error \"Invalid condition handler: 2\")",
            "Invalid condition handler: 2",
        ),
        (
            "(condition-case nil)",
            "(wrong-number-of-arguments condition-case 1)",
            "Wrong number of arguments: condition-case, 1",
        ),
        (
            "(catch)",
            "(wrong-number-of-arguments catch 0)",
            "Wrong number of arguments: catch, 0",
        ),
    ];
    each_runtime(|rt| {
        for (src, condition, message) in cases {
            let e = rt.eval_str(src, None).unwrap_err();
            assert_eq!(e.condition, condition, "{src}");
            assert_eq!(e.message, message, "{src}");
        }
    });
}

#[test]
fn deep_recursion() {
    each_runtime(|rt| {
        // Straight recursion, and through a primitive (Rust frames at
        // every level): an error, not a crash.
        let f = "(fset 'f (lambda (n) (1+ (f (1+ n)))))";
        let g = "(fset 'g (lambda (n) (funcall #'g (1+ n))))";
        for src in [format!("{f} (f 0)"), format!("{g} (g 0)")] {
            let e = eval(rt, &src).unwrap_err();
            assert_eq!(e.condition, "(excessive-lisp-nesting)");
            assert_eq!(e.message, "Lisp nesting too deep");
        }
        assert_eq!(
            eval(
                rt,
                "(condition-case nil (f 0) (excessive-lisp-nesting 'deep))"
            )
            .unwrap(),
            "deep"
        );
        assert_eq!(eval(rt, "(list 1 2)").unwrap(), "(1 2)");
        assert_eq!(rt.heap().stack.live().len(), 0);
    });
}

#[test]
fn machine_stack_limit() {
    // A small stack runs out before the Lisp stack does, so this is the
    // machine stack check.
    let thread = std::thread::Builder::new().stack_size(512 << 10);
    let condition = thread
        .spawn(|| {
            let rt = Runtime::new();
            let src = "(fset 'f (lambda (n) (1+ (f (1+ n))))) (f 0)";
            eval(&rt, src).unwrap_err().condition
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(condition, "(excessive-lisp-nesting)");
}

#[test]
fn interrupts() {
    let rt = Runtime::new();
    let handle = rt.interrupt_handle();
    // Set while nothing runs: the next form's entry check quits, once.
    handle.interrupt();
    let e = eval(&rt, "(list 1)").unwrap_err();
    assert_eq!(
        (e.condition.as_str(), e.message.as_str()),
        ("(quit)", "Quit")
    );
    assert_eq!(eval(&rt, "(list 1)").unwrap(), "(1)");

    // Set from Lisp, to know exactly where it's seen.
    rt.defun("interrupt-me", 0, Some(0), |cx, _| {
        cx.interrupt.store(true, Ordering::Relaxed);
        Ok(Value::NIL)
    });
    let e = eval(&rt, "(progn\n (while t (interrupt-me)))").unwrap_err();
    assert_eq!(e.to_string(), "2:2: Quit");
    for (src, want) in [
        // At a function's entry; `t` and `quit` handle it...
        (
            "(condition-case nil (progn (interrupt-me) (funcall (lambda () 1))) (t 'stopped))",
            "stopped",
        ),
        (
            "(condition-case nil (while t (interrupt-me)) (quit 'stopped))",
            "stopped",
        ),
    ] {
        assert_eq!(eval(&rt, src).unwrap(), want, "{src}");
    }
    // ...`error` doesn't.
    let src = "(condition-case nil (while t (interrupt-me)) (error 'swallowed))";
    assert_eq!(eval(&rt, src).unwrap_err().condition, "(quit)");
    // A dynamic binding is undone on the way out.
    let src = "(defvar depth 0) (let ((depth 1)) (while t (interrupt-me)))";
    assert_eq!(eval(&rt, src).unwrap_err().condition, "(quit)");
    assert_eq!(eval(&rt, "depth").unwrap(), "0");

    // From another thread, stopping a loop that would never end; cleanups
    // run on the way out.
    let h = handle.clone();
    let interrupter = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        h.interrupt();
    });
    let src = "(setq cleaned nil) (unwind-protect (while t) (setq cleaned t))";
    assert_eq!(eval(&rt, src).unwrap_err().condition, "(quit)");
    interrupter.join().unwrap();
    assert_eq!(eval(&rt, "cleaned").unwrap(), "t");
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
    assert_eq!(eval(&rt, "(lambda (x) x)").unwrap(), "#<function>");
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
        // Inside a closure, the closure's own position.
        (
            "(progn\n (funcall (lambda ()\n   (car 1))))",
            "(wrong-type-argument listp 1)",
            "Wrong type argument: listp, 1",
            "3:4",
        ),
        // The callee checks, the caller's position.
        (
            "(progn\n (funcall (lambda (x) x)))",
            "(wrong-number-of-arguments #<function> 0)",
            "Wrong number of arguments: #<function>, 0",
            "2:2",
        ),
        (
            "((lambda (x &optional y) x) 1 2 3)",
            "(wrong-number-of-arguments #<function> 3)",
            "Wrong number of arguments: #<function>, 3",
            "1:1",
        ),
        (
            "(funcall)",
            "(wrong-number-of-arguments #<subr funcall> 0)",
            "Wrong number of arguments: #<subr funcall>, 0",
            "1:1",
        ),
        (
            "(funcall 1)",
            "(invalid-function 1)",
            "Invalid function: 1",
            "1:1",
        ),
        (
            "((foo) 1)",
            "(invalid-function (foo))",
            "Invalid function: (foo)",
            "1:1",
        ),
        (
            "(lambda)",
            "(wrong-number-of-arguments lambda 0)",
            "Wrong number of arguments: lambda, 0",
            "1:1",
        ),
        (
            "(lambda (x &rest) x)",
            "(error \"Malformed arglist: (x &rest)\")",
            "Malformed arglist: (x &rest)",
            "1:1",
        ),
        (
            "(lambda (&rest a b) x)",
            "(error \"Malformed arglist: (&rest a b)\")",
            "Malformed arglist: (&rest a b)",
            "1:1",
        ),
        (
            "(lambda (&optional a &optional b) x)",
            "(error \"Malformed arglist: (&optional a &optional b)\")",
            "Malformed arglist: (&optional a &optional b)",
            "1:1",
        ),
        (
            "(list\n (lambda (t) 1))",
            "(setting-constant t)",
            "Attempt to set a constant symbol: t",
            "2:2",
        ),
        (
            "(fset nil 'car)",
            "(setting-constant nil)",
            "Attempt to set a constant symbol: nil",
            "1:1",
        ),
        (
            "(defvar)",
            "(wrong-number-of-arguments defvar 0)",
            "Wrong number of arguments: defvar, 0",
            "1:1",
        ),
        (
            "(defconst c)",
            "(wrong-number-of-arguments defconst 1)",
            "Wrong number of arguments: defconst, 1",
            "1:1",
        ),
        (
            "(defvar 1 2)",
            "(wrong-type-argument symbolp 1)",
            "Wrong type argument: symbolp, 1",
            "1:1",
        ),
        (
            "(defvar :k 2)",
            "(setting-constant :k)",
            "Attempt to set a constant symbol: :k",
            "1:1",
        ),
        (
            "(defvar v (car 1))",
            "(wrong-type-argument listp 1)",
            "Wrong type argument: listp, 1",
            "1:11",
        ),
        (
            "(symbol-value 'void-thing)",
            "(void-variable void-thing)",
            "Symbol's value as variable is void: void-thing",
            "1:1",
        ),
        (
            "(set t 1)",
            "(setting-constant t)",
            "Attempt to set a constant symbol: t",
            "1:1",
        ),
        (
            "(set 1 1)",
            "(wrong-type-argument symbolp 1)",
            "Wrong type argument: symbolp, 1",
            "1:1",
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
