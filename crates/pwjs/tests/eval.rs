use std::cell::RefCell;
use std::rc::Rc;

use pwjs::{Error, ErrorKind, Runtime, Value};

fn eval(source: &str) -> Result<Value, Error> {
    Runtime::new().eval(source)
}

/// Checks each script against its completion value. Strings are in quotes, to
/// tell `"1"` from `1`.
#[track_caller]
fn assert_values(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        let actual = match eval(source) {
            Ok(Value::String(string)) => format!("{string:?}"),
            Ok(Value::Number(n)) if n == 0.0 && n.is_sign_negative() => "-0".into(),
            Ok(value) => value.to_string(),
            Err(err) => err.to_string(),
        };
        assert_eq!(actual, *expected, "{source}");
    }
}

#[track_caller]
fn assert_errors(kind: ErrorKind, sources: &[&str]) {
    for source in sources {
        match eval(source) {
            Ok(value) => panic!("{source}: {value}"),
            Err(err) => assert_eq!(err.kind, kind, "{source}: {err}"),
        }
    }
}

// The criteria for milestone M1

#[test]
fn fib_30() {
    let source = "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2) } fib(30)";
    assert_values(&[(source, "832040")]);
}

#[test]
fn counters_do_not_share_state() {
    let source = "
        function counter() { let n = 0; return () => ++n }
        const a = counter(), b = counter();
        a(); a(); b();
        '' + a() + b()";
    assert_values(&[(source, "\"32\"")]);
}

#[test]
fn infinite_recursion_is_an_error() {
    assert_errors(
        ErrorKind::RangeError,
        &[
            "function f() { f() } f()",
            "const f = n => f(n + 1) + 1; f(0)",
            "function f(a, b, c) { let d, e; return g(f) } function g(h) { return h() } f()",
        ],
    );
    // The runtime stays usable.
    let mut runtime = Runtime::new();
    assert!(runtime.eval("function f() { f() } f()").is_err());
    assert_eq!(runtime.eval("1 + 1"), Ok(Value::Number(2.0)));
}

#[test]
fn deep_recursion_works() {
    let source = "function sum(n) { return n ? n + sum(n - 1) : 0 } sum(10000)";
    assert_values(&[(source, "50005000")]);
}

// Operators

#[test]
fn arithmetic() {
    assert_values(&[
        ("1 + 2 * 3 - 4 / 8", "6.5"),
        ("2147483647 + 1", "2147483648"),
        ("-2147483648 - 1", "-2147483649"),
        ("65536 * 65536", "4294967296"),
        ("0.1 + 0.2", "0.30000000000000004"),
        ("0 * -1", "-0"),
        ("-1 * 0", "-0"),
        ("var a = 0; -a", "-0"),
        ("5 % 3", "2"),
        ("-5 % 5", "-0"),
        ("5 % 0", "NaN"),
        ("5.5 % 2", "1.5"),
        ("1 / 0", "Infinity"),
        ("0 / 0", "NaN"),
        ("2 ** 10", "1024"),
        ("1 ** Infinity", "NaN"),
        ("var a = 2147483647; a++; a", "2147483648"),
        ("var a = -2147483648; --a", "-2147483649"),
        ("var a = '5'; a++", "5"),
        ("var a = '5'; a + 1", "\"51\""),
        ("+' 12 '", "12"),
        ("-'x'", "NaN"),
        ("true + true", "2"),
        ("null + 1", "1"),
        ("undefined + 1", "NaN"),
        ("'6' * '7'", "42"),
        ("1 + 2 + 'a' + 1 + 2", "\"3a12\""),
        (
            "'' + null + undefined + true + -0 + 1e21",
            "\"nullundefinedtrue01e+21\"",
        ),
    ]);
}

#[test]
fn bitwise() {
    assert_values(&[
        ("5 & 3 | 8 ^ 1", "9"),
        ("1 << 31", "-2147483648"),
        ("1 << 32", "1"),
        ("-1 >>> 0", "4294967295"),
        ("-8 >> 1", "-4"),
        ("~5", "-6"),
        ("4294967297.5 | 0", "1"),
        ("'7' & 3.9", "3"),
        ("NaN | 0", "0"),
    ]);
}

#[test]
fn comparison_and_equality() {
    assert_values(&[
        ("1 < 2", "true"),
        ("2 <= 1", "false"),
        ("NaN <= NaN", "false"),
        ("NaN >= NaN", "false"),
        ("'10' < '9'", "true"),
        ("'10' < 9", "false"),
        ("'a' < 'ab'", "true"),
        // Compares code units, not code points.
        ("'\\uFFFF' > '😀'", "true"),
        ("null >= 0", "true"),
        ("undefined == null", "true"),
        ("null == 0", "false"),
        ("'1' == 1", "true"),
        ("true == '1'", "true"),
        ("NaN == NaN", "false"),
        ("0 === -0", "true"),
        ("1 === '1'", "false"),
        ("'a' + 'b' === 'ab'", "true"),
        ("null === undefined", "false"),
        ("(() => 1) === (() => 1)", "false"),
        ("var f = () => 1; f === f && f == f", "true"),
        ("var f = () => 1; f == null", "false"),
    ]);
}

#[test]
fn logic_and_typeof() {
    assert_values(&[
        ("0 || 'a'", "\"a\""),
        ("'' && 1", "\"\""),
        ("!'' && !0 && !NaN && !null && !undefined", "true"),
        ("!!'0' && !!-1 && !!(() => 1)", "true"),
        (
            "typeof 1 + typeof 'a' + typeof true + typeof null + typeof undefined",
            "\"numberstringbooleanobjectundefined\"",
        ),
        ("typeof (() => 1)", "\"function\""),
        ("typeof missing", "\"undefined\""),
        ("void 1", "undefined"),
    ]);
}

// Statements

#[test]
fn control_flow() {
    assert_values(&[
        (
            "var s = 0; for (var i = 0; i < 5; i++) { if (i == 1) continue; if (i == 4) break; s += i } s",
            "5",
        ),
        ("var n = 0; while (n < 10) n += 3; n", "12"),
        ("var n = 0; do n++; while (n < 3); n", "3"),
        (
            "var s = ''; a: for (;;) { for (;;) { s += 'x'; if (s == 'xx') break a; continue a } } s",
            "\"xx\"",
        ),
        (
            "var s = ''; switch (2) { case 1: s += 1; case 2: s += 2; case 3: s += 3; break; default: s += 4 } s",
            "\"23\"",
        ),
        (
            "switch ('1') { case 1: 'number'; break; default: 'other' }",
            "\"other\"",
        ),
    ]);
}

#[test]
fn completion_values() {
    assert_values(&[
        ("", "undefined"),
        ("1; var a = 2;", "1"),
        ("1; if (false) 2;", "undefined"),
        ("for (var i = 0; i < 3; i++) i * 2", "4"),
        ("(function f() {})", "[function f]"),
        ("() => 1", "[function]"),
    ]);
}

#[test]
fn closures_in_loops() {
    let source = "
        var f0, f1, f2;
        for (let i = 0; i < 3; i++) {
            if (i == 0) f0 = () => i;
            if (i == 1) f1 = () => i;
            if (i == 2) f2 = () => i;
        }
        '' + f0() + f1() + f2()";
    assert_values(&[(source, "\"012\"")]);
}

#[test]
fn functions() {
    assert_values(&[
        ("(function (a, b) { return b })(1)", "undefined"),
        ("(function (a) { return a })(1, 2, 3)", "1"),
        ("(function () {})()", "undefined"),
        ("f(); function f() { return 1 }", "1"),
        ("(function f(n) { return n ? n * f(n - 1) : 1 })(5)", "120"),
        ("(a => b => c => a + b + c)(1)(2)(3)", "6"),
    ]);
}

#[test]
fn many_registers() {
    let list = |f: &dyn Fn(usize) -> String| (0..300).map(f).collect::<Vec<_>>().join(", ");
    let params = list(&|i| format!("a{i}"));
    let args = list(&|i| i.to_string());
    let source = format!("(function ({params}) {{ let r = a298 - a1; return r + a299 }})({args})");
    assert_eq!(eval(&source), Ok(Value::Number(596.0)));
}

// Variables

#[test]
fn reference_errors() {
    assert_errors(
        ErrorKind::ReferenceError,
        &[
            "missing",
            "missing()",
            "'use strict'; missing = 1",
            "a; let a",
            "typeof a; let a",
            "a = 1; let a",
            "{ a; let a }",
            "{ f(); let a; function f() { a } }",
            "switch (1) { case 0: let a; case 1: a }",
        ],
    );
}

#[test]
fn type_errors() {
    assert_errors(
        ErrorKind::TypeError,
        &[
            "const a = 1; a = 2",
            "{ const a = 1; a++ }",
            "'use strict'; undefined = 1",
            "'use strict'; (function f() { f = 1 })()",
            "undefined()",
            "'a'()",
            "1 in 1",
            "1 instanceof 1",
        ],
    );
}

#[test]
fn globals_stay_between_scripts() {
    let mut runtime = Runtime::new();
    let mut run = |source: &str| match runtime.eval(source) {
        Ok(value) => value.to_string(),
        Err(err) => err.to_string(),
    };
    run("var a = 1; let b = 2; const c = 3; d = 4; function f() { return b++ }");
    assert_eq!(run("a + b + c + d"), "10");
    assert_eq!(run("f(); b"), "3");
    assert_eq!(run("var a; a"), "1");
    assert_eq!(run("c = 1"), "TypeError: cannot assign to constant `c`");
    assert_eq!(run("delete d + typeof d"), "trueundefined");

    // A script that fails to declare something declares nothing.
    assert_eq!(run("var e; let a"), "SyntaxError: `a` is already declared");
    assert_eq!(run("var b"), "SyntaxError: `b` is already declared");
    assert_eq!(run("typeof e"), "undefined");
    assert_eq!(
        run("let undefined"),
        "SyntaxError: `undefined` is already declared"
    );
    // An initializer that throws leaves the name unusable for good.
    run("let g = missing");
    assert_eq!(
        run("g"),
        "ReferenceError: cannot use `g` before its declaration"
    );
}

#[test]
fn read_only_globals() {
    assert_values(&[
        ("undefined = 1; NaN = 1; undefined", "undefined"),
        ("var undefined = 1; undefined", "undefined"),
        ("delete NaN", "false"),
    ]);
}

// Errors and the host

#[test]
fn error_positions() {
    let position = |source| eval(source).unwrap_err().position;
    assert_eq!(position("1;\n  missing"), Some((2, 3)));
    assert_eq!(position("let a = ;"), Some((1, 9)));
    assert_eq!(position("let a;\nvar a"), Some((2, 5)));
    // Inside the function that throws, even if a later script calls it.
    let mut runtime = Runtime::new();
    runtime
        .eval("\n\nfunction f() {\n return missing }")
        .unwrap();
    let err = runtime.eval("f()").unwrap_err();
    assert_eq!(err.position, Some((4, 9)));
}

#[test]
fn unsupported_features_are_not_js_errors() {
    assert_errors(
        ErrorKind::Unsupported,
        &[
            "({})",
            "(function () { arguments })",
            "(() => 1) + 1",
            "+(() => 1)",
        ],
    );
}

#[test]
fn host_functions() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut runtime = Runtime::new();
    let sink = log.clone();
    runtime.define_function("log", move |args| sink.borrow_mut().extend_from_slice(args));
    assert_eq!(
        runtime.eval("log(1, 'a', log); log()"),
        Ok(Value::Undefined)
    );
    let name = String::from("log");
    let expected = [
        Value::Number(1.0),
        Value::String("a".into()),
        Value::Function { name },
    ];
    assert_eq!(*log.borrow(), expected);
    // Scripts may replace it.
    assert_eq!(runtime.eval("log = 1; log"), Ok(Value::Number(1.0)));
}
