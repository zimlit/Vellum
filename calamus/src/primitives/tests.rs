//! The library, a table of cases per subject.

use crate::Runtime;
use crate::runtime::tests::{check, each_runtime, eval};

/// Each source's error: its condition, printed.
fn check_errors(cases: &[(&str, &str)]) {
    each_runtime(|rt| {
        for &(src, want) in cases {
            match eval(rt, src) {
                Ok(got) => panic!("{src}: {got}"),
                Err(e) => assert_eq!(e.condition, want, "{src}"),
            }
        }
    });
}

#[test]
fn equality() {
    check(&[
        ("(eql 1.5 1.5)", "t"),
        ("(eq 1.5 1.5)", "nil"),
        ("(eql 0.0 -0.0)", "nil"),
        ("(eql 0.0e+NaN 0.0e+NaN)", "t"),
        ("(eql \"a\" \"a\")", "nil"),
        ("(equal \"a\" \"a\")", "t"),
        ("(equal 1 1.0)", "nil"),
        ("(equal '(1 (2 [3 \"x\"]) . 4) '(1 (2 [3 \"x\"]) . 4))", "t"),
        ("(equal '(1 2) '(1 2 3))", "nil"),
        ("(equal [1 2] [1 3])", "nil"),
        ("(equal [1 2] [1 2 3])", "nil"),
        ("(equal [] nil)", "nil"),
        // Long enough that `equal` starts remembering pairs.
        ("(equal (make-list 1100 'a) (make-list 1100 'a))", "t"),
        // Circular structure: equal as far as anyone can tell, or not.
        (
            "(setq c1 (list 1 2) c2 (list 1 2) c3 (list 1 3)) \
             (nconc c1 c1) (nconc c2 c2) (nconc c3 c3) \
             (list (equal c1 c2) (equal c1 c3))",
            "(t nil)",
        ),
    ]);
}

#[test]
fn arithmetic() {
    check(&[
        (
            "(list (+) (+ 1) (+ 1 2 3 4) (*) (* 2 3 4))",
            "(0 1 10 1 24)",
        ),
        ("(list (-) (- 5) (- 10 1 2) (- 1.5))", "(0 -5 7 -1.5)"),
        ("(list (1+ 1) (1- 1) (1+ 1.5))", "(2 0 2.5)"),
        // From left to right.
        ("(/ 100 5 2)", "10"),
        ("(list (/ 7 2) (/ -7 2) (/ 7 2.0))", "(3 -3 3.5)"),
        ("(list (/ 2) (/ 2.0) (/ 5 2 2.0))", "(0 0.5 1.25)"),
        ("(/ 1.0 0)", "1.0e+INF"),
        ("(list (% 7 3) (% -7 3) (% 7 -3))", "(1 -1 1)"),
        ("(list (mod 7 3) (mod -7 3) (mod 7 -3))", "(1 2 -2)"),
        ("(list (mod 5.5 2) (mod -5.5 2))", "(1.5 0.5)"),
        ("(list (abs -3) (abs 3) (abs -1.5))", "(3 3 1.5)"),
        (
            "(list (max 1 3 2) (min 1 3 2) (max 1 2.5) (max 3 2.5))",
            "(3 1 2.5 3)",
        ),
        (
            "(list (max 1 0.0e+NaN 2) (min 0.0e+NaN 1))",
            "(0.0e+NaN 0.0e+NaN)",
        ),
        (
            "(list (= 1 1.0) (/= 1 2) (/= 1 1) (< 1 2 3) (>= 3 3 4))",
            "(t t nil t nil)",
        ),
        ("(list (zerop 0) (zerop 0.0) (zerop 1))", "(t t nil)"),
        (
            "(list (numberp 1.5) (integerp 1.5) (natnump 0) (natnump -1) (floatp 1.0))",
            "(t nil t nil t)",
        ),
        ("(list (isnan 0.0e+NaN) (isnan 1.0))", "(t nil)"),
    ]);
    check_errors(&[
        ("(/ 1 0)", "(arith-error)"),
        ("(% 1 0)", "(arith-error)"),
        ("(mod 1 0)", "(arith-error)"),
        ("(% 1.5 2)", "(wrong-type-argument integer-or-marker-p 1.5)"),
        ("(/ 1 'a)", "(wrong-type-argument number-or-marker-p a)"),
        ("(* 4611686018427387903 2)", "(overflow-error)"),
        ("(1+ 4611686018427387903)", "(overflow-error)"),
        ("(abs -4611686018427387904)", "(overflow-error)"),
        ("(/ -4611686018427387904 -1)", "(overflow-error)"),
        ("(isnan 1)", "(wrong-type-argument floatp 1)"),
    ]);
}

#[test]
fn rounding() {
    check(&[
        ("(list (floor 2.7) (floor -2.2) (floor 5))", "(2 -3 5)"),
        ("(list (ceiling 2.2) (ceiling -2.7))", "(3 -2)"),
        ("(list (truncate 2.7) (truncate -2.7))", "(2 -2)"),
        (
            "(list (round 2.5) (round 3.5) (round -2.5) (round 2.6))",
            "(2 4 -2 3)",
        ),
        (
            "(list (floor 7 2) (floor -7 2) (floor 7 -2) (floor -7 -2) (floor 6 2))",
            "(3 -4 -4 3 3)",
        ),
        (
            "(list (ceiling 7 2) (ceiling -7 2) (ceiling 7 -2) (ceiling -7 -2) (ceiling 6 2))",
            "(4 -3 -3 4 3)",
        ),
        ("(list (truncate 7 2) (truncate -7 2))", "(3 -3)"),
        (
            "(list (round 5 2) (round 7 2) (round -5 2) (round 5 -2) (round 8 3) (round 7 3))",
            "(2 4 -2 -2 3 2)",
        ),
        ("(floor 7 2.0)", "3"),
        (
            "(list (ffloor 2.7) (fceiling 2.2) (ftruncate -2.7) (fround 2.5))",
            "(2.0 3.0 -2.0 2.0)",
        ),
    ]);
    check_errors(&[
        ("(floor 1 0)", "(arith-error)"),
        ("(floor 1.0e+INF)", "(overflow-error)"),
        ("(round 0.0e+NaN)", "(overflow-error)"),
        ("(truncate 1e30)", "(overflow-error)"),
        ("(ffloor 1)", "(wrong-type-argument floatp 1)"),
    ]);
}

#[test]
fn math() {
    check(&[
        (
            "(list (float 2) (sqrt 9) (exp 0) (sin 0) (cos 0))",
            "(2.0 3.0 1.0 0.0 1.0)",
        ),
        ("(list (log 8 2) (log 1000 10) (log 1))", "(3.0 3.0 0.0)"),
        ("(= (atan 1 -1) (* 3 (atan 1)))", "t"),
        (
            "(list (expt 2 10) (expt 2 -1) (expt 2.0 3) (expt 0 0))",
            "(1024 0.5 8.0 1)",
        ),
        (
            "(list (expt -1 1000001) (expt 1 4000000000000) (expt 0 5))",
            "(-1 1 0)",
        ),
        (
            "(list (logand 12 10) (logior 12 10) (logxor 12 10) (lognot 5))",
            "(8 14 6 -6)",
        ),
        ("(list (logand) (logior) (logxor))", "(-1 0 0)"),
        (
            "(list (ash 1 10) (ash 1024 -10) (ash -1 -100) (ash -8 -1) (ash 0 100))",
            "(1024 1 -1 -4 0)",
        ),
    ]);
    check_errors(&[
        ("(expt 2 62)", "(overflow-error)"),
        ("(expt 2 4000000000000)", "(overflow-error)"),
        ("(ash 1 62)", "(overflow-error)"),
        ("(ash 1 100)", "(overflow-error)"),
        (
            "(logand 1.0)",
            "(wrong-type-argument integer-or-marker-p 1.0)",
        ),
    ]);
}

#[test]
fn number_strings() {
    check(&[
        (
            "(list (number-to-string 42) (number-to-string -1.5))",
            "(\"42\" \"-1.5\")",
        ),
        (
            "(mapcar #'string-to-number '(\"42\" \" -7x\" \"+3\" \"\" \"x\" \"-\" \".\" \"1.\"))",
            "(42 -7 3 0 0 0 0 1)",
        ),
        (
            "(mapcar #'string-to-number '(\"1.5\" \".5\" \"-.5\" \"1e3\" \"1.5e\" \"2e+\" \"1.0e+INF\"))",
            "(1.5 0.5 -0.5 1000.0 1.5 2 1.0e+INF)",
        ),
        (
            "(list (string-to-number \"ff\" 16) (string-to-number \"-102\" 2))",
            "(255 -2)",
        ),
    ]);
    check_errors(&[
        (
            "(string-to-number \"99999999999999999999\")",
            "(overflow-error)",
        ),
        ("(string-to-number \"1\" 17)", "(args-out-of-range 17)"),
        ("(string-to-number 1)", "(wrong-type-argument stringp 1)"),
    ]);
}

#[test]
fn symbols() {
    check(&[
        (
            "(list (symbolp 'a) (symbolp nil) (symbolp \"a\"))",
            "(t t nil)",
        ),
        (
            "(list (keywordp :a) (keywordp 'a) (booleanp nil) (booleanp 1))",
            "(t nil t nil)",
        ),
        ("(symbol-name 'foo)", "\"foo\""),
        ("(eq (intern \"foo\") 'foo)", "t"),
        (
            "(list (intern-soft \"no-such\") (intern-soft \"car\"))",
            "(nil car)",
        ),
        (
            "(let ((s (make-symbol \"foo\"))) (list (eq s 'foo) (intern-soft s)))",
            "(nil nil)",
        ),
        ("(setq v 1) (makunbound 'v) (boundp 'v)", "nil"),
        ("(list (fboundp 'car) (fboundp 'no-such))", "(t nil)"),
        ("(symbol-function 'car)", "#<subr car>"),
        ("(fset 'f #'car) (fmakunbound 'f) (fboundp 'f)", "nil"),
        // `defalias` names a function that has no name.
        ("(defalias 'twice (lambda (x) (* 2 x)))", "twice"),
        (
            "(list (twice 4) (symbol-function 'twice))",
            "(8 #<function twice>)",
        ),
        (
            "(defalias 'double #'twice) (list (double 4) (symbol-function 'double))",
            "(8 twice)",
        ),
        ("(put 'p 'a 1) (put 'p 'b 2) (put 'p 'a 3)", "3"),
        (
            "(list (get 'p 'a) (get 'p 'b) (get 'p 'c) (symbol-plist 'p))",
            "(3 2 nil (a 3 b 2))",
        ),
        ("(setplist 'p '(x 1)) (get 'p 'x)", "1"),
        (
            "(list (plist-get '(a 1 b 2) 'b) (plist-get '(a) 'a))",
            "(2 nil)",
        ),
        (
            "(list (plist-put (list 'a 1) 'b 2) (plist-put nil 'a 1))",
            "((a 1 b 2) (a 1))",
        ),
        (
            "(list (plist-member '(a nil b 2) 'a) (plist-member '(a b) 'b))",
            "((a nil b 2) nil)",
        ),
    ]);
    check_errors(&[
        ("(makunbound nil)", "(setting-constant nil)"),
        ("(symbol-name 1)", "(wrong-type-argument symbolp 1)"),
        ("(intern 'a)", "(wrong-type-argument stringp a)"),
        ("(get 1 'a)", "(wrong-type-argument symbolp 1)"),
        ("(defalias t 'car)", "(setting-constant t)"),
    ]);
}

#[test]
fn list_parts() {
    check(&[
        (
            "(list (consp '(1)) (consp nil) (atom nil) (listp nil) (nlistp 1))",
            "(t nil t t t)",
        ),
        (
            "(mapcar #'proper-list-p '((1 2) nil (1 . 2) 3))",
            "(2 0 nil nil)",
        ),
        ("(make-list 3 'x)", "(x x x)"),
        ("(list (car-safe 1) (cdr-safe '(1 . 2)))", "(nil 2)"),
        (
            "(let ((x '((1 . 2) 3 4))) (list (caar x) (cadr x) (cdar x) (cddr x)))",
            "(1 3 2 (4))",
        ),
        (
            "(let ((x (list 1 2))) (setcar x 3) (setcdr x 4) x)",
            "(3 . 4)",
        ),
        (
            "(list (nth 0 '(a b)) (nth 1 '(a b)) (nth 2 '(a b)) (nth -1 '(a b)))",
            "(a b nil a)",
        ),
        (
            "(list (nthcdr 1 '(a b)) (nthcdr 5 '(a b)) (nthcdr 0 5) (nthcdr 1 '(a . b)))",
            "((b) nil 5 b)",
        ),
        (
            "(list (last '(1 2 3)) (last nil) (last '(1 2 . 3)) (last '(1 2 3) 2) (last '(1) 9))",
            "((3) nil (2 . 3) (2 3) (1))",
        ),
        ("(last '(1 2) 0)", "nil"),
        (
            "(list (take 2 '(1 2 3)) (take 9 '(1)) (take 0 '(1)))",
            "((1 2) (1) nil)",
        ),
        (
            "(list (nconc) (nconc nil (list 1 2) nil (list 3) 4))",
            "(nil (1 2 3 . 4))",
        ),
        (
            "(list (memq 'b '(a b c)) (memql 1.5 '(1 1.5)) (member \"b\" '(\"a\" \"b\")) (memq 1 nil))",
            "((b c) (1.5) (\"b\") nil)",
        ),
        (
            "(list (delq 1 (list 1 1 2 1 3 1)) (delq 1 (list 1)) (delete \"a\" (list \"a\" 1)))",
            "((2 3) nil (1))",
        ),
        (
            "(let ((x (list 1 2 1))) (list (remq 1 x) (remove 2 x) x))",
            "((2) (1 1) (1 2 1))",
        ),
        ("(list (delete 1 [1 2 1]) (remove 1 [1 2]))", "([2] [2])"),
        (
            "(let ((x '((a . 1) b (\"c\" . 2)))) \
             (list (assq 'a x) (assq 'b x) (assoc \"c\" x) (rassq 1 x) (rassoc 2 x)))",
            "((a . 1) nil (\"c\" . 2) (a . 1) (\"c\" . 2))",
        ),
        // TEST gets the entry's key, then KEY.
        ("(assoc 3 '((5 . a) (1 . b)) #'<)", "(1 . b)"),
        ("(assoc 3 '((5 . a) (4 . b)) #'<)", "nil"),
    ]);
    check_errors(&[
        ("(setcar nil 1)", "(wrong-type-argument consp nil)"),
        ("(cadr '(1 . 2))", "(wrong-type-argument listp 2)"),
        ("(nth 5 '(1 . 2))", "(wrong-type-argument listp (1 . 2))"),
        ("(last 1)", "(wrong-type-argument listp 1)"),
        ("(memq 'x '(a . b))", "(wrong-type-argument listp (a . b))"),
        ("(nconc 1 (list 2))", "(wrong-type-argument consp 1)"),
        ("(make-list -1 nil)", "(wrong-type-argument wholenump -1)"),
        ("(make-list 100000000 nil)", "(error \"Object too large\")"),
    ]);
}

#[test]
fn circular_lists() {
    let circular = |form: &str| format!("(setq c (list 1 2 3)) (setcdr (cddr c) c) {form}");
    each_runtime(|rt| {
        for form in [
            "(length c)",
            "(memq 'x c)",
            "(assq 'x c)",
            "(delq 'x c)",
            "(mapcar #'identity c)",
            "(append c nil)",
            "(nreverse c)",
            "(sort c #'<)",
            "(last c)",
            "(nconc c c)",
            "(apply #'+ c)",
            "(concat c)",
            "(error-message-string c)",
            "(plist-put c 'x 1)",
        ] {
            let result = eval(rt, &circular(form));
            // The message's data is cut off at the loop.
            if form.starts_with("(error-message") {
                assert!(result.is_ok(), "{form}");
                continue;
            }
            let e = result.unwrap_err();
            // `concat` meets a 1 before it meets the loop.
            let want = ["(circular-list", "(wrong-type-argument characterp"];
            let found = want.iter().any(|w| e.condition.starts_with(w));
            assert!(found, "{form}: {}", e.condition);
        }
        assert_eq!(eval(rt, &circular("(memq 2 c) 'found")).unwrap(), "found");
        assert_eq!(eval(rt, &circular("(proper-list-p c)")).unwrap(), "nil");
        assert_eq!(eval(rt, &circular("(plist-get c 'x)")).unwrap(), "nil");
        // As an error's data and its conditions.
        let e = eval(rt, &circular("(signal 'some-error c)")).unwrap_err();
        assert!(e.message.starts_with("peculiar error: 1, 2, 3"));
        let src = "(put 'bad 'error-conditions c) (condition-case nil (signal 'bad nil) (t 'ok))";
        assert_eq!(eval(rt, &circular(src)).unwrap(), "ok");
        let src = "(condition-case nil (car 1) (error 'handled))";
        assert_eq!(eval(rt, src).unwrap(), "handled");
    });
}

#[test]
fn sequences() {
    check(&[
        (
            "(mapcar #'type-of (list 1 1.5 'a nil '(1) \"s\" [1] (lambda ())))",
            "(integer float symbol symbol cons string vector function)",
        ),
        (
            "(list (vectorp [1]) (arrayp \"s\") (sequencep nil) (sequencep 1))",
            "(t t t nil)",
        ),
        (
            "(list (vector 1 'a) (make-vector 2 0) (vconcat [1] '(2) \"a\"))",
            "([1 a] [0 0] [1 2 97])",
        ),
        (
            "(mapcar #'length '(nil (1 2) [1 2 3] \"abcd\" \"h\\u00e9\"))",
            "(0 2 3 4 2)",
        ),
        (
            "(list (aref [1 2] 1) (aref \"ab\" 1) (aref \"h\\u00e9\" 1))",
            "(2 98 233)",
        ),
        (
            "(let ((v (vector 1 2))) (list (aset v 0 'x) v))",
            "(x [x 2])",
        ),
        (
            "(list (elt '(a b) 1) (elt [a b] 0) (elt \"ab\" 0))",
            "(b a 97)",
        ),
        (
            "(list (append) (append '(1) [2] \"a\" '(3)) (append '(1) 2))",
            "(nil (1 2 97 3) (1 . 2))",
        ),
        (
            "(let* ((x (list 1 2)) (y (copy-sequence x))) (list y (eq x y)))",
            "((1 2) nil)",
        ),
        (
            "(list (copy-sequence [1]) (copy-sequence \"a\") (copy-sequence nil))",
            "([1] \"a\" nil)",
        ),
        (
            "(list (reverse '(1 2 3)) (reverse [1 2]) (reverse \"abc\") (reverse nil))",
            "((3 2 1) [2 1] \"cba\" nil)",
        ),
        (
            "(list (nreverse (list 1 2 3)) (nreverse (vector 1 2 3)) (nreverse nil))",
            "((3 2 1) [3 2 1] nil)",
        ),
    ]);
    check_errors(&[
        ("(length 1)", "(wrong-type-argument sequencep 1)"),
        ("(length '(1 . 2))", "(wrong-type-argument listp (1 . 2))"),
        ("(aref [1] 1)", "(args-out-of-range [1] 1)"),
        ("(aref [1] -1)", "(args-out-of-range [1] -1)"),
        ("(aref \"a\" 1)", "(args-out-of-range \"a\" 1)"),
        ("(aref '(1) 0)", "(wrong-type-argument arrayp (1))"),
        ("(aset [1] 1 0)", "(args-out-of-range [1] 1)"),
        ("(aset \"a\" 0 98)", "(error \"Strings can't be changed\")"),
        ("(elt '(1) 1)", "(args-out-of-range (1) 1)"),
        ("(append 1 nil)", "(wrong-type-argument sequencep 1)"),
        (
            "(make-vector 100000000 nil)",
            "(error \"Object too large\")",
        ),
    ]);
}

#[test]
fn sort() {
    check(&[
        ("(sort (list 3 1 2) #'<)", "(1 2 3)"),
        ("(sort (vector 3 1 2) #'>)", "[3 2 1]"),
        ("(list (sort nil #'<) (sort (list 1) #'<))", "(nil (1))"),
        // In place, and stable.
        ("(let* ((x (list 2 1)) (y (sort x #'<))) (eq x y))", "t"),
        (
            "(sort (list '(b . 1) '(a . 2) '(b . 3) '(a . 4) '(b . 5)) \
             (lambda (x y) (string< (car x) (car y))))",
            "((a . 2) (a . 4) (b . 1) (b . 3) (b . 5))",
        ),
        (
            "(let (x (i 0)) (while (< i 100) (setq x (cons (% (* i 37) 100) x) i (1+ i))) \
             (setq x (sort x #'<)) \
             (let ((ok t)) (while (cdr x) (or (< (car x) (cadr x)) (setq ok nil)) \
             (setq x (cdr x))) ok))",
            "t",
        ),
        // A predicate that makes no sense, or changes the list, or fails.
        ("(length (sort (list 1 2 3 4 5 6 7) (lambda (_ _) t)))", "7"),
        (
            "(setq x (list 3 2 1)) (length (sort x (lambda (a b) (setcdr x nil) (< a b))))",
            "1",
        ),
        (
            "(setq x (list 3 2 1)) (condition-case nil (sort x #'car) (error x))",
            "(3 2 1)",
        ),
    ]);
    check_errors(&[(
        "(sort \"ba\" #'<)",
        "(wrong-type-argument sequencep \"ba\")",
    )]);
}

#[test]
fn strings() {
    check(&[
        ("(list (stringp \"a\") (stringp 'a))", "(t nil)"),
        (
            "(list (string ?a ?\\u00e9) (make-string 3 ?x) (char-to-string ?a))",
            "(\"a\u{e9}\" \"xxx\" \"a\")",
        ),
        (
            "(list (string-to-char \"abc\") (string-to-char \"\"))",
            "(97 0)",
        ),
        (
            "(list (concat) (concat \"a\" nil '(?b) [?c] \"d\"))",
            "(\"\" \"abcd\")",
        ),
        (
            "(list (substring \"hello\" 1 3) (substring \"hello\" -3) (substring \"hello\" 0 -1))",
            "(\"el\" \"llo\" \"hell\")",
        ),
        (
            "(list (substring \"a\") (substring \"a\" 1) (substring [1 2 3] 1))",
            "(\"a\" \"\" [2 3])",
        ),
        ("(substring \"h\\u00e9llo\" 1 2)", "\"\u{e9}\""),
        ("(string-bytes \"h\\u00e9\")", "3"),
        (
            "(list (string= \"a\" \"a\") (string= 'a \"a\") (string= nil \"nil\"))",
            "(t t t)",
        ),
        (
            "(list (string< \"a\" \"b\") (string< \"ab\" \"a\") (string> \"b\" \"a\"))",
            "(t nil t)",
        ),
        (
            "(list (upcase \"abc\") (downcase \"ABC\") (upcase ?a) (upcase ?\\u00df))",
            "(\"ABC\" \"abc\" 65 223)",
        ),
        (
            "(capitalize \"hello WORLD foo-bar\")",
            "\"Hello World Foo-Bar\"",
        ),
        (
            "(list (string-prefix-p \"ab\" \"abc\") (string-prefix-p \"AB\" \"abc\") \
             (string-prefix-p \"AB\" \"abc\" t) (string-suffix-p \"bc\" \"abc\"))",
            "(t nil t t)",
        ),
        (
            "(list (string-search \"l\" \"hello\") (string-search \"l\" \"hello\" 3) \
             (string-search \"x\" \"hello\") (string-search \"l\" \"h\\u00e9l\"))",
            "(2 3 nil 2)",
        ),
        ("(string-replace \"a\" \"xy\" \"banana\")", "\"bxynxynxy\""),
        (
            "(list (string-trim \" a b\\n\") (string-trim-left \" a \") (string-trim-right \" a \"))",
            "(\"a b\" \"a \" \" a\")",
        ),
        (
            "(list (prin1-to-string \"a\\\"\") (prin1-to-string \"a\" t))",
            "(\"\\\"a\\\\\\\"\\\"\" \"a\")",
        ),
    ]);
    check_errors(&[
        ("(concat 1)", "(wrong-type-argument sequencep 1)"),
        ("(concat '(a))", "(wrong-type-argument characterp a)"),
        ("(string -1)", "(wrong-type-argument characterp -1)"),
        // Surrogates aren't characters.
        ("(string #xd800)", "(wrong-type-argument characterp 55296)"),
        ("(substring \"abc\" 2 1)", "(args-out-of-range \"abc\" 2 1)"),
        ("(substring \"abc\" 0 4)", "(args-out-of-range \"abc\" 0 4)"),
        (
            "(substring \"abc\" -4)",
            "(args-out-of-range \"abc\" -4 nil)",
        ),
        (
            "(string-search \"a\" \"b\" 2)",
            "(args-out-of-range \"b\" 2)",
        ),
        ("(string= 1 \"a\")", "(wrong-type-argument stringp 1)"),
        (
            "(string-replace \"\" \"a\" \"b\")",
            "(error \"Can't replace an empty string\")",
        ),
    ]);
}

#[test]
fn format() {
    let cases = [
        (r#""plain""#, "plain"),
        (r#""%s %S" "a" "a""#, "a \"a\""),
        (r#""%s" '(1 "x")"#, "(1 x)"),
        (r#""100%%""#, "100%"),
        (r#""%d %d" 42 -3.9"#, "42 -3"),
        (r#""%d" 1e20"#, "100000000000000000000"),
        (r#""%5d|%-5d|%05d" 42 42 -42"#, "   42|42   |-0042"),
        (r#""%+d % d %+d" 1 1 -1"#, "+1  1 -1"),
        (r#""%.3d|%6.3d|%06.3d" 5 -5 5"#, "005|  -005|   005"),
        (
            r#""%x %X %o %#x %#o %#x" 255 255 8 255 8 0"#,
            "ff FF 10 0xff 010 0",
        ),
        (r#""%x %06x" -255 -255"#, "-ff -000ff"),
        (r#""%x" 255.9"#, "ff"),
        (r#""%c%c" ?a 233"#, "aé"),
        (
            r#""%5s|%-5s|%.2s|%05s" "ab" "ab" "abc" "ab""#,
            "   ab|ab   |ab|   ab",
        ),
        (
            r#""%f %.2f %.0f %#.0f" 1.5 3.14159 2 2"#,
            "1.500000 3.14 2 2.",
        ),
        (r#""%08.2f|%-8.2f|" -1.5 1.5"#, "-0001.50|1.50    |"),
        (
            r#""%e %.2e %.0e %e" 12345.678 0.00012 5 0"#,
            "1.234568e+04 1.20e-04 5e+00 0.000000e+00",
        ),
        (
            r#""%g %g %g %g %g" 0.0001 0.00001 123456 1234567 100"#,
            "0.0001 1e-05 123456 1.23457e+06 100",
        ),
        (r#""%.3g %#.3g %g %g" 1.0 1.0 1.50 0"#, "1 1.00 1.5 0"),
        (r#""%.0g %g" 25.0 999999.5"#, "2e+01 1e+06"),
        (
            r#""%f %5d %d" 1.0e+INF -1.0e+INF 0.0e+NaN"#,
            "inf  -inf nan",
        ),
        (r#""%2$s %1$s %s" 'a 'b"#, "b a b"),
        (r#""%1$s %1$s" 'a"#, "a a"),
        (r#""%s" 1 2"#, "1"),
    ];
    each_runtime(|rt| {
        for (args, want) in cases {
            let v = rt.eval_str(&format!("(format {args})"), None);
            let v = v.unwrap_or_else(|e| panic!("{args}: {e}"));
            assert_eq!(rt.princ(v.get()), want, "{args}");
        }
    });
    check_errors(&[
        (
            "(format \"%s\")",
            "(error \"Not enough arguments for format string\")",
        ),
        (
            "(format \"%2$s\" 1)",
            "(error \"Not enough arguments for format string\")",
        ),
        (
            "(format \"%0$s\" 1)",
            "(error \"Invalid format field number 0\")",
        ),
        (
            "(format \"%y\" 1)",
            "(error \"Invalid format operation %y\")",
        ),
        (
            "(format \"%\u{e9}\" 1)",
            "(error \"Invalid format operation %\u{e9}\")",
        ),
        (
            "(format \"%5\")",
            "(error \"Format string ends in middle of format specifier\")",
        ),
        (
            "(format \"%d\" 'a)",
            "(error \"Format specifier doesn't match argument type\")",
        ),
        (
            "(format \"%c\" -1)",
            "(error \"Format specifier doesn't match argument type\")",
        ),
        (
            "(format \"%99999999999999999999999d\" 1)",
            "(error \"Format width or precision too large\")",
        ),
        ("(format 1)", "(wrong-type-argument stringp 1)"),
    ]);
    // The largest precision, where `%g` wants more digits than that.
    let rt = Runtime::new();
    let src = "(length (format \"%#.10000g\" 0.0001234))";
    assert_eq!(eval(&rt, src).unwrap(), "10005");
}

#[test]
fn calling() {
    check(&[
        (
            "(mapcar #'functionp (list #'car 'car (lambda ()) 'no-such 1 nil))",
            "(t t t nil nil nil)",
        ),
        (
            "(list (subrp (symbol-function 'car)) (subrp (lambda ())) (subrp 'car))",
            "(t nil nil)",
        ),
        ("(list (identity 1) (ignore 1 2))", "(1 nil)"),
        (
            "(list (apply #'+ '(1 2)) (apply #'+ 1 2 '(3)) (apply #'list nil))",
            "(3 6 nil)",
        ),
        ("(apply (list #'+ 1 2))", "3"),
        (
            "(apply (lambda (a &rest b) (list a b)) 1 '(2 3))",
            "(1 (2 3))",
        ),
        (
            "(list (mapcar #'1+ '(1 2)) (mapcar #'1+ [1 2]) (mapcar #'identity \"ab\"))",
            "((2 3) (2 3) (97 98))",
        ),
        (
            "(let ((sum 0)) (list (mapc (lambda (x) (setq sum (+ sum x))) '(1 2)) sum))",
            "((1 2) 3)",
        ),
        ("(mapcan (lambda (x) (list x x)) '(1 2))", "(1 1 2 2)"),
        (
            "(mapcan (lambda (x) (and (< x 3) (list x))) '(1 5 2))",
            "(1 2)",
        ),
        (
            "(list (mapconcat #'symbol-name '(a b) \", \") (mapconcat #'identity '(\"a\" \"b\")) \
             (mapconcat #'list \"ab\" '(?-)))",
            "(\"a, b\" \"ab\" \"a-b\")",
        ),
        // The function changes what it's mapped over.
        (
            "(setq x (list 1 2 3)) (mapcar (lambda (v) (setcdr x nil) (garbage-collect) v) x)",
            "(1)",
        ),
        (
            "(setq x (list (list 1) (list 2))) \
             (mapcar (lambda (v) (setcar x nil) (setcdr x nil) (garbage-collect) v) x)",
            "((1))",
        ),
        // Exits pass through.
        (
            "(catch 'out (mapc (lambda (x) (throw 'out x)) '(1 2)))",
            "1",
        ),
        (
            "(condition-case e (mapcar #'car '((1) 2)) (error e))",
            "(wrong-type-argument listp 2)",
        ),
    ]);
    check_errors(&[
        ("(apply #'+ 1)", "(wrong-type-argument listp 1)"),
        ("(apply nil)", "(void-function nil)"),
        ("(mapcar #'car 1)", "(wrong-type-argument sequencep 1)"),
        (
            "(mapconcat #'identity '(1))",
            "(wrong-type-argument sequencep 1)",
        ),
        (
            "(mapconcat #'float '(1))",
            "(wrong-type-argument sequencep 1.0)",
        ),
        (
            "(mapcan #'identity '(1 2))",
            "(wrong-type-argument consp 1)",
        ),
    ]);
}

#[test]
fn signaling() {
    check(&[
        (
            "(condition-case e (error \"%d is %s\" 1 'bad) (error e))",
            "(error \"1 is bad\")",
        ),
        (
            "(condition-case e (user-error \"No %s\" 'x) (user-error e))",
            "(user-error \"No x\")",
        ),
        (
            "(condition-case e (signal nil '(arith-error)) (arith-error e))",
            "(arith-error)",
        ),
        (
            "(mapcar #'error-message-string \
             '((error \"msg\") (user-error \"a\" b) (void-variable x) (arith-error) (odd 1)))",
            "(\"msg\" \"a, b\" \"Symbol's value as variable is void: x\" \
             \"Arithmetic error\" \"peculiar error: 1\")",
        ),
    ]);
    each_runtime(|rt| {
        let e = eval(rt, "(user-error \"Not \\\"here\\\"\")").unwrap_err();
        assert_eq!(e.message, "Not \"here\"");
    });
}

/// Recursion through primitives alone, which no compiled code's check of
/// the machine stack sees.
#[test]
fn deep_apply() {
    let src = "(let (args (i 0)) \
               (while (< i 50000) (setq args (list #'apply args) i (1+ i))) \
               (apply #'apply args))";
    let run = move || {
        let rt = Runtime::new();
        // Collecting at every cons of a list this long takes forever.
        rt.heap().set_gc_stress(false);
        let e = eval(&rt, src).unwrap_err();
        assert_eq!(e.condition, "(excessive-lisp-nesting)");
        assert_eq!(eval(&rt, "(apply #'+ '(1 2))").unwrap(), "3");
    };
    run();
    // Where the machine stack runs out long before the Lisp stack.
    let small = std::thread::Builder::new().stack_size(512 << 10);
    small.spawn(run).unwrap().join().unwrap();
}
