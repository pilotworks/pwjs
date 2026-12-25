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

// Objects

#[test]
fn property_access() {
    assert_values(&[
        (
            "var o = { a: 1, 'b c': 2, 3: 4 }; o.a + o['b c'] + o[3] + o['3']",
            "11",
        ),
        ("({}).a", "undefined"),
        (
            "var o = {}; o.a = o.b = 2; o.a += 3; o.b++; ++o['b']; o.a * o.b",
            "20",
        ),
        ("var o = { a: { b: { c: 5 } } }; o.a.b.c", "5"),
        ("var k = 'x', o = { [k + 1]: 1 }; o.x1", "1"),
        ("var a = 1, o = { a, f() { return a } }; o.a + o.f()", "2"),
        ("var o = { a: 1, a: 2 }; o.a", "2"),
        ("var o = { a: 1 }; delete o.a; 'a' in o", "false"),
        (
            "var o = { a: 1 }; (delete o.b) + ',' + (delete o['a']) + ',' + o.a",
            "\"true,true,undefined\"",
        ),
        // Keys are strings, except that indices have one form only.
        (
            "var o = {}; o[1] = 'a'; o['01'] = 'b'; o[1.5] = 'c'; o[1] + o['1'] + o['01'] + o['1.5']",
            "\"aabc\"",
        ),
        (
            "var o = {}; o[null] = 1; o[undefined] = 2; o[-0] = 3; o.null + o.undefined + o[0]",
            "6",
        ),
        ("var o = { __proto__: null }; o.toString", "undefined"),
    ]);
}

#[test]
fn many_properties_and_deletions() {
    assert_values(&[
        // Enough to turn into a dictionary, and to close the gaps in it.
        (
            "var o = {}, i, s = 0;
             for (i = 0; i < 500; i++) o['k' + i] = i;
             for (i = 0; i < 500; i += 1) if (i % 5) delete o['k' + i];
             for (i = 0; i < 500; i++) if ('k' + i in o) s += o['k' + i];
             s",
            "24750",
        ),
        (
            "var o = { a: 1, b: 2 }; delete o.a; o.a = 3; o.c = 4; '' + o.a + o.b + o.c",
            "\"324\"",
        ),
        // Objects that share a structure do not share values.
        (
            "function P(x) { this.x = x; this.y = 1 } var a = new P(1), b = new P(2);
             delete a.y; b.z = 3; '' + a.x + a.y + a.z + b.x + b.y + b.z",
            "\"1undefinedundefined213\"",
        ),
    ]);
}

#[test]
fn evaluation_order() {
    assert_values(&[
        (
            "(o => { var r = o.a + (o = { a: 10 }).a; return r })({ a: 1 })",
            "11",
        ),
        (
            "(o => { var p = o; o.f(o = null); return p.x })({ f() { this.x = 5 } })",
            "5",
        ),
        (
            "((o, k) => { o[k] = k = 'b'; return o.a + o.b })({}, 'a')",
            "\"bundefined\"",
        ),
        ("(a => { a = { x: a, y: a }; return a.x + a.y })(3)", "6"),
        // The key of a compound assignment is converted once.
        (
            "var n = 0, k = { toString() { n++; return 'a' } }, o = { a: 1 };
             o[k] += 1; o[k]++; n * 10 + o.a",
            "23",
        ),
    ]);
}

#[test]
fn this_value() {
    assert_values(&[
        ("this === globalThis", "true"),
        (
            "var o = { f() { return this === o } }; o.f() && (o.f)() && o['f']()",
            "true",
        ),
        (
            "var o = { f() { return this }, g: null }; o.g = o.f; (0, o.f)() === globalThis",
            "true",
        ),
        (
            "var o = { f() { return (() => () => this)()() === o } }; o.f()",
            "true",
        ),
        ("(function () { return this === globalThis })()", "true"),
        ("(function () { 'use strict'; return this })()", "undefined"),
        ("(function () { return typeof this }).call(1)", "\"object\""),
        (
            "(function () { 'use strict'; return typeof this }).call(1)",
            "\"number\"",
        ),
        (
            "(function (a, b) { return this.x + a + b }).call({ x: 1 }, 2, 3)",
            "6",
        ),
        ("var x = 5; this.x + globalThis.x", "10"),
        ("this.y = 5; y", "5"),
        ("let z = 5; this.z", "undefined"),
    ]);
}

#[test]
fn constructors_and_prototypes() {
    let class = "
        function Animal(name) { this.name = name }
        Animal.prototype.speak = function () { return this.name + '!' };
        function Dog(name) { Animal.call(this, name) }
        Dog.prototype = Object.create(Animal.prototype);
        Dog.prototype.constructor = Dog;
        var rex = new Dog('Rex');";
    let test = |expression: &str| eval(&format!("{class} {expression}")).unwrap().to_string();
    assert_eq!(test("rex.speak()"), "Rex!");
    assert_eq!(
        test("rex instanceof Dog && rex instanceof Animal && rex instanceof Object"),
        "true"
    );
    assert_eq!(test("new Animal('a') instanceof Dog"), "false");
    assert_eq!(test("rex.constructor === Dog"), "true");
    assert_eq!(
        test("rex.hasOwnProperty('name') + ',' + rex.hasOwnProperty('speak')"),
        "true,false"
    );
    assert_eq!(test("Object.getPrototypeOf(rex) === Dog.prototype"), "true");
    assert_eq!(test("Animal.prototype.isPrototypeOf(rex)"), "true");
    assert_values(&[
        ("function F() { return { a: 1 } } new F().a", "1"),
        ("function F() { this.a = 2; return 1 } new F().a", "2"),
        ("function F() {} new F instanceof F", "true"),
        (
            "function F() {} F.prototype = 1; Object.getPrototypeOf(new F) === Object.prototype",
            "true",
        ),
        ("function F() {} F.prototype.constructor === F", "true"),
        (
            "var o = { __proto__: { a: 1 } }; o.a + ',' + o.hasOwnProperty('a')",
            "\"1,false\"",
        ),
        // Assigning creates an own property instead of changing the prototype.
        ("var p = { a: 1 }, o = Object.create(p); o.a = 2; p.a", "1"),
        (
            "var p = {}, o = Object.setPrototypeOf({ b: 1 }, p); p.a = 1; o.a + o.b",
            "2",
        ),
    ]);
    assert_errors(
        ErrorKind::TypeError,
        &[
            "new (() => 1)",
            "new ({ f() {} }).f",
            "new 1",
            "new (function () {}).call",
            "({}) instanceof (() => 1)",
            "({}) instanceof {}",
            "var a = {}, b = Object.create(a); Object.setPrototypeOf(a, b)",
            "Object.setPrototypeOf(Object.prototype, {})",
            "Object.create(1)",
        ],
    );
}

#[test]
fn getters_and_setters() {
    assert_values(&[
        (
            "var o = { n: 1, get a() { return this.n }, set a(v) { this.n = v * 2 } }; o.a = 5; o.a",
            "10",
        ),
        (
            "var p = { get a() { return this.n } }, o = { __proto__: p, n: 7 }; o.a",
            "7",
        ),
        (
            "var p = { set a(v) { this.n = v } }, o = Object.create(p); o.a = 3; o.n + ',' + p.n",
            "\"3,undefined\"",
        ),
        ("var o = { get a() { return 1 } }; o.a = 2; o.a", "1"),
        ("var o = { set a(v) {} }; o.a", "undefined"),
        // A later value replaces the accessors.
        ("var o = { get a() { return 1 }, a: 2 }; o.a", "2"),
        (
            "Object.defineProperty(this, 'g', { get: () => 42 }); g",
            "42",
        ),
    ]);
    assert_errors(
        ErrorKind::TypeError,
        &[
            "'use strict'; ({ get a() { return 1 } }).a = 2",
            "({ get a() { null.x } }).a",
        ],
    );
}

#[test]
fn property_descriptors() {
    let define = |descriptor: &str, rest: &str| {
        let source = format!("var o = {{}}; Object.defineProperty(o, 'a', {descriptor}); {rest}");
        match eval(&source) {
            Ok(value) => value.to_string(),
            Err(err) => format!("{:?}", err.kind),
        }
    };
    assert_eq!(define("{ value: 1 }", "o.a = 2; delete o.a; o.a"), "1");
    assert_eq!(
        define(
            "{ value: 1 }",
            "'use strict'; (() => { 'use strict'; o.a = 2 })()"
        ),
        "TypeError"
    );
    assert_eq!(
        define("{ value: 1 }", "(() => { 'use strict'; delete o.a })()"),
        "TypeError"
    );
    assert_eq!(
        define(
            "{ value: 1 }",
            "Object.defineProperty(o, 'a', { value: 1 }); o.a"
        ),
        "1"
    );
    assert_eq!(
        define(
            "{ value: NaN }",
            "Object.defineProperty(o, 'a', { value: NaN }); o.a"
        ),
        "NaN"
    );
    assert_eq!(
        define(
            "{ value: 0 }",
            "Object.defineProperty(o, 'a', { value: -0 })"
        ),
        "TypeError"
    );
    assert_eq!(
        define(
            "{ value: 1 }",
            "Object.defineProperty(o, 'a', { value: 2 })"
        ),
        "TypeError"
    );
    assert_eq!(
        define(
            "{ value: 1, configurable: true }",
            "Object.defineProperty(o, 'a', { value: 2 }); o.a"
        ),
        "2"
    );
    // Read-only properties on the prototype cannot be hidden by assignment.
    assert_eq!(
        define("{ value: 1 }", "var p = Object.create(o); p.a = 2; p.a"),
        "1"
    );
    assert_eq!(define("{ get: 1 }", ""), "TypeError");
    assert_eq!(define("{ get() {}, value: 1 }", ""), "TypeError");
    let show = "var d = Object.getOwnPropertyDescriptor(o, 'a');
        '' + d.value + typeof d.get + d.writable + d.enumerable + d.configurable";
    assert_eq!(define("{ value: 1 }", show), "1undefinedfalsefalsefalse");
    assert_eq!(
        define("{ get() {}, enumerable: 1 }", show),
        "undefinedfunctionundefinedtruefalse"
    );
    assert_eq!(
        define("{}", &format!("o = {{ a: 1 }}; {show}")),
        "1undefinedtruetruetrue"
    );
}

#[test]
fn functions_are_objects() {
    assert_values(&[
        (
            "function f(a, b) {} f.x = 1; f.x + f.length + f.name",
            "\"3f\"",
        ),
        ("(() => 1).prototype", "undefined"),
        ("({ f() {} }).f.prototype", "undefined"),
        ("typeof (function () {}).prototype", "\"object\""),
        ("function f() {} f.name = 'x'; f.name", "\"f\""),
        ("(function () {}).name", "\"\""),
        (
            "var k = 'c', o = { a: () => 1, ['b' + k]: () => 1, 7: () => 1, get x() { return 1 } };
             o.a.name + o.bc.name + o[7].name + Object.getOwnPropertyDescriptor(o, 'x').get.name",
            "\"abc7get x\"",
        ),
        (
            "function f ( a ) { return  a } '' + f",
            "\"function f ( a ) { return  a }\"",
        ),
        (
            "({ get  x() { return 1 }, m ( ) { } }).m.toString()",
            "\"m ( ) { }\"",
        ),
        (
            "'' + Object.create",
            "\"function create() { [native code] }\"",
        ),
    ]);
}

#[test]
fn objects_to_primitives() {
    assert_values(&[
        ("'' + {}", "\"[object Object]\""),
        ("({ valueOf() { return 2 } }) * 3", "6"),
        (
            "({ valueOf() { return 2 }, toString() { return 'a' } }) + 1",
            "3",
        ),
        (
            "var o = {}; o[{ valueOf() { return 'v' }, toString() { return 's' } }] = 1; o.s",
            "1",
        ),
        ("({ valueOf: null, toString() { return '5' } }) - 1", "4"),
        (
            "({ valueOf() { return {} }, toString() { return 1 } }) == 1",
            "true",
        ),
        (
            "({ valueOf() { return 1 } }) < { valueOf() { return 2 } }",
            "true",
        ),
        (
            "var o = {}; o == o && o != {} && !(o === {}) && !!o",
            "true",
        ),
        ("({}) == null", "false"),
    ]);
    assert_errors(
        ErrorKind::TypeError,
        &[
            "Object.create(null) + 1",
            "+{ valueOf() { return {} }, toString() { return {} } }",
        ],
    );
}

#[test]
fn primitives_as_objects() {
    assert_values(&[
        ("'abc'.length + 'abc'[1] + 'abc'[3]", "\"3bundefined\""),
        ("'a'.x = 1; 'a'.x", "undefined"),
        ("(5).toString() + true.toString()", "\"5true\""),
        (
            "Object('ab').length + Object('ab')[0] + typeof Object(1)",
            "\"2aobject\"",
        ),
        ("Object(1) + 1", "2"),
        (
            "Object.prototype.toString.call(null) + Object.prototype.toString.call(1)",
            "\"[object Null][object Number]\"",
        ),
    ]);
    assert_errors(
        ErrorKind::TypeError,
        &[
            "undefined.a",
            "null[0]",
            "undefined.a = 1",
            "null.f()",
            "({}).f()",
            "'use strict'; 'a'.x = 1",
            "'use strict'; 'a'.length = 1",
            "'use strict'; 'a'[0] = 'b'",
        ],
    );
}

#[test]
fn native_recursion_is_limited() {
    // Each of these goes through native code, so it uses the native stack.
    assert_errors(
        ErrorKind::RangeError,
        &[
            "var o = { get a() { return this.a } }; o.a",
            "var o = { set a(v) { this.a = v } }; o.a = 1",
            "var o = { toString() { return '' + this } }; '' + o",
            "var o = { valueOf() { return +this } }; +o",
            "function f() { f.call() } f()",
            "var o = { toString() { return o[o] } }; o[o]",
        ],
    );
    let source = "var n = 0; function f() { if (n++ < 12) f.call() } f(); n";
    assert_values(&[(source, "13")]);
}

#[test]
fn errors_in_nested_calls_keep_their_position() {
    let source = "var o = {\n  get a() { return missing }\n};\no.a";
    assert_eq!(eval(source).unwrap_err().position, Some((2, 20)));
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
fn variables_start_as_undefined() {
    assert_values(&[
        // Creating the environment for `a` must not touch the register of `b`.
        (
            "(function (a) { () => a; var r = typeof b + b; var b = 1; return r })(1)",
            "\"undefinedundefined\"",
        ),
        (
            "(function () { var a, b; () => a; return a + '' + b })()",
            "\"undefinedundefined\"",
        ),
        (
            "for (var i = 0; i < 2; i++) { let x; if (i) x; else x = 5; x }",
            "undefined",
        ),
    ]);
}

#[test]
fn many_captured_variables() {
    let list = |f: &dyn Fn(usize) -> String| (0..300).map(f).collect::<Vec<_>>().join(", ");
    let vars = list(&|i| format!("a{i} = {i}"));
    let uses = list(&|i| format!("a{i}"));
    let source = format!("(function () {{ let {vars}; return () => ({uses}) }})()()");
    assert_eq!(eval(&source), Ok(Value::Number(299.0)));
    // The slot is higher than the number of registers.
    let source = format!("(function () {{ let {vars}; (() => ({uses})); return () => a7 }})()()");
    assert_eq!(eval(&source), Ok(Value::Number(7.0)));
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
    let mut runtime = Runtime::new();
    runtime.define_test_functions();
    let err = runtime.eval("try { unsupported() } catch {}").unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
}

#[test]
fn host_functions() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut runtime = Runtime::new();
    let sink = log.clone();
    runtime.define_function("log", move |_, args| {
        sink.borrow_mut().extend_from_slice(args);
        Ok(Value::Undefined)
    });
    assert_eq!(
        runtime.eval("log(1, 'a', log); log()"),
        Ok(Value::Undefined)
    );
    let function = runtime.eval("log").unwrap();
    assert!(matches!(&function, Value::Function(f) if f.name() == "log"));
    let expected = [Value::Number(1.0), Value::String("a".into()), function];
    assert_eq!(*log.borrow(), expected);
    // Scripts may replace it.
    assert_eq!(runtime.eval("log = 1; log"), Ok(Value::Number(1.0)));
}
