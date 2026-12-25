//! Arrays, `arguments`, `for...in` and the builtins of `Object`, `Function` and
//! `Array`.

use pwjs::{ErrorKind, Runtime};

/// Checks each script against its completion value, converted to a string by JS.
#[track_caller]
fn assert_strings(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        let mut runtime = Runtime::new();
        // Shows the structure of nested arrays and objects.
        let show = "function show(v) {
            if (Array.isArray(v)) {
                var s = '[';
                for (var i = 0; i < v.length; i++) s += (i ? ',' : '') + (i in v ? show(v[i]) : '-');
                return s + ']';
            }
            if (typeof v == 'object' && v) {
                return '{' + Object.keys(v).map(k => k + ':' + show(v[k])).join() + '}';
            }
            return typeof v == 'string' ? \"'\" + v + \"'\" : '' + v;
        }";
        runtime.eval(show).unwrap();
        let actual = match runtime.eval(&format!("show(eval_())\nfunction eval_() {{ {source} }}"))
        {
            Ok(value) => value.to_string(),
            Err(err) => err.to_string(),
        };
        assert_eq!(actual, *expected, "{source}");
    }
}

#[track_caller]
fn assert_errors(kind: ErrorKind, sources: &[&str]) {
    for source in sources {
        match Runtime::new().eval(source) {
            Ok(value) => panic!("{source}: {value}"),
            Err(err) => assert_eq!(err.kind, kind, "{source}: {err}"),
        }
    }
}

#[test]
fn array_literals_and_length() {
    assert_strings(&[
        ("return [1, 'a', [2]]", "[1,'a',[2]]"),
        ("return [, 1,, 2,,]", "[-,1,-,2,-]"),
        ("return [].length + [,].length + [1,,].length", "3"),
        (
            "var a = []; a[3] = 1; return [a.length, a]",
            "[4,[-,-,-,1]]",
        ),
        (
            "var a = [1, 2, 3]; a.length = 1; a.length = 2; return a",
            "[1,-]",
        ),
        (
            "var a = [1]; a['1'] = 2; a['01'] = 3; return [a, a.length]",
            "[[1,2],2]",
        ),
        ("var a = [1, 2]; delete a[1]; return a", "[1,-]"),
        ("var a = []; a[4294967295] = 1; return a.length", "0"),
        (
            "var a = []; a[4294967294] = 1; return a.length",
            "4294967295",
        ),
        // Far apart, so not stored densely.
        (
            "var a = [1]; a[1e6] = 2; a.length = 5; a[2] = 3; return a",
            "[1,-,3,-,-]",
        ),
        (
            "return ['' + [1, [2, 3]], '' + [], [null, undefined, 1] + '']",
            "['1,2,3','',',,1']",
        ),
        ("var a = [1]; a.push(a); return '' + a", "'1,'"),
        (
            "return [typeof [], Array.isArray([]), Array.isArray({ length: 0 })]",
            "['object',true,false]",
        ),
        (
            "return Object.prototype.toString.call([])",
            "'[object Array]'",
        ),
        (
            "return [new Array(3), new Array(3, 4), Array('3'), Array.of(3)]",
            "[[-,-,-],[3,4],['3'],[3]]",
        ),
    ]);
    assert_errors(
        ErrorKind::RangeError,
        &[
            "[].length = -1",
            "[].length = 1.5",
            "new Array(-1)",
            "new Array(4294967296)",
        ],
    );
}

#[test]
fn array_length_is_a_property() {
    assert_strings(&[
        (
            "var a = [1, 2, 3]; Object.defineProperty(a, 'length', { writable: false });
             a[3] = 4; a[0] = 5; a.length = 0; return a",
            "[5,2,3]",
        ),
        (
            "var a = [1, 2, 3]; Object.defineProperty(a, 1, { configurable: false });
             a.length = 0; return a",
            "[1,2]",
        ),
        ("return Object.getOwnPropertyNames([7])", "['0','length']"),
        (
            "var a = Object.freeze([1]); a[0] = 2; a[1] = 3; a.length = 0; return a",
            "[1]",
        ),
    ]);
    assert_errors(
        ErrorKind::TypeError,
        &[
            "Object.freeze([1]).push(2)",
            "Object.freeze([1]).pop()",
            "'use strict'; Object.freeze([1])[0] = 2",
            "'use strict'; delete [].length",
        ],
    );
}

#[test]
fn mutating_methods() {
    assert_strings(&[
        (
            "var a = [1]; return [a.push(2, 3), a, a.pop(), a, [].pop()]",
            "[3,[1,2],3,[1,2],undefined]",
        ),
        (
            "var a = [1, 2, 3]; return [a.shift(), a, a.unshift(8, 9), a]",
            "[1,[8,9,2,3],4,[8,9,2,3]]",
        ),
        ("var a = [1,, 3]; a.shift(); return a", "[-,3]"),
        (
            "var a = [1, 2, 3, 4, 5]; return [a.splice(1, 2), a]",
            "[[2,3],[1,4,5]]",
        ),
        (
            "var a = [1, 2, 3]; return [a.splice(1, 1, 7, 8, 9), a]",
            "[[2],[1,7,8,9,3]]",
        ),
        (
            "var a = [1, 2, 3]; return [a.splice(-1), a, a.splice(), a.splice(0, NaN, 5), a]",
            "[[3],[5,1,2],[],[],[5,1,2]]",
        ),
        ("return [1, 2,, 4].reverse()", "[4,-,2,1]"),
        (
            "return [new Array(3).fill(0), [1, 2, 3, 4].fill(9, 1, -1)]",
            "[[0,0,0],[1,9,9,4]]",
        ),
        // They work on anything with a length.
        (
            "var o = { length: 1, 0: 'a' }; Array.prototype.push.call(o, 'b'); return o",
            "{0:'a',1:'b',length:2}",
        ),
    ]);
}

#[test]
fn copying_methods() {
    assert_strings(&[
        (
            "return [[1, 2, 3].slice(1), [1, 2, 3].slice(-2, -1), [1,, 3].slice(), [1].slice(5)]",
            "[[2,3],[2],[1,-,3],[]]",
        ),
        ("return [1].concat(2, [3, [4]], [,])", "[1,2,3,[4],-]"),
        (
            "return [[1, 2, 3].join('-'), [1, [2, 3]].join(';'), [1, 2].join(undefined)]",
            "['1-2-3','1;2,3','1,2']",
        ),
        ("return Array.prototype.slice.call('abc', 1)", "['b','c']"),
    ]);
}

#[test]
fn searching_methods() {
    assert_strings(&[
        (
            "var a = [1, NaN, 2, 1]; return [a.indexOf(1, 1), a.lastIndexOf(1), a.indexOf(NaN), a.includes(NaN)]",
            "[3,3,-1,true]",
        ),
        (
            "return [[,].indexOf(undefined), [,].includes(undefined), [-0].includes(0)]",
            "[-1,true,true]",
        ),
        (
            "return [[1, 2].lastIndexOf(1, -2), [1, 2].lastIndexOf(2, -2), [1].lastIndexOf(1, undefined)]",
            "[0,-1,0]",
        ),
        (
            "return [[1, 2, 3].at(-1), [1].at(1), [5, 6].at(NaN)]",
            "[3,undefined,5]",
        ),
        (
            "var f = x => x > 1, a = [1, 2, 3]; return [a.find(f), a.findIndex(f), a.findLast(f), a.findLastIndex(f), a.find(x => x > 5)]",
            "[2,1,3,2,undefined]",
        ),
    ]);
}

#[test]
fn iterating_methods() {
    assert_strings(&[
        (
            "var s = []; [5,, 6].forEach((v, i, a) => s.push(v, i, a.length)); return s",
            "[5,0,3,6,2,3]",
        ),
        (
            "return [[1,, 3].map(x => x * 2), [1, 2, 3, 4].filter(x => x % 2)]",
            "[[2,-,6],[1,3]]",
        ),
        (
            "var f = x => x > 1; return [[1, 2].some(f), [1, 2].every(f), [].some(f), [].every(f)]",
            "[true,false,false,true]",
        ),
        (
            "return [[1, 2, 3].reduce((a, b) => a + b), ['a', 'b'].reduceRight((a, b) => a + b, 'c')]",
            "[6,'cba']",
        ),
        (
            "return [1].map(function () { return this.x }, { x: 5 })",
            "[5]",
        ),
        // Elements added on the way are not visited.
        (
            "var a = [1, 2], n = 0; a.forEach(x => { a.push(x); n++ }); return [n, a]",
            "[2,[1,2,1,2]]",
        ),
    ]);
    assert_errors(
        ErrorKind::TypeError,
        &["[].map(1)", "[].reduce((a, b) => a)", "[1].forEach()"],
    );
}

#[test]
fn sorting() {
    assert_strings(&[
        ("return [3, 1, 10, 2].sort()", "[1,10,2,3]"),
        ("return [3, 1, 10, 2].sort((a, b) => a - b)", "[1,2,3,10]"),
        (
            "return [3, undefined,, 1, 'a'].sort()",
            "[1,3,'a',undefined,-]",
        ),
        (
            // Stable: equal keys keep their order.
            "var a = []; for (var i = 0; i < 50; i++) a.push([i % 3, i]);
             a.sort((x, y) => x[0] - y[0]);
             for (i = 1; i < 50; i++) if (a[i - 1][0] == a[i][0] && a[i - 1][1] > a[i][1]) return i;
             return a[49][1]",
            "47",
        ),
    ]);
    assert_errors(
        ErrorKind::TypeError,
        &["[1].sort(1)", "[2, 1].sort(() => null.x)"],
    );
}

#[test]
fn arguments_object() {
    assert_strings(&[
        (
            "return (function (a) { return [arguments.length, arguments[0], arguments[2], arguments[3]] })(1, 2, 3)",
            "[3,1,3,undefined]",
        ),
        (
            "return (function () { return Array.prototype.slice.call(arguments, 1) })(1, 2, 3)",
            "[2,3]",
        ),
        // In sloppy code the elements are the parameters.
        (
            "return (function (a, b) { arguments[0] = 5; b = 6; return [a, arguments[1]] })(1, 2)",
            "[5,6]",
        ),
        (
            "return (function (a, b) { b = 6; return arguments[1] })(1)",
            "undefined",
        ),
        (
            "return (function (a) { 'use strict'; arguments[0] = 5; return a })(1)",
            "1",
        ),
        (
            "return (function (a) { delete arguments[0]; arguments[0] = 5; return a })(1)",
            "1",
        ),
        (
            "return (function (a, a) { arguments[0] = 5; arguments[1] = 6; return a })(1, 2)",
            "6",
        ),
        (
            "return (function (a) { Object.defineProperty(arguments, 0, { writable: false, value: 2 }); a = 3; return [arguments[0]] })(1)",
            "[2]",
        ),
        (
            "return (function (a, b) { return Object.keys(arguments) })(1, 2, 3)",
            "['0','1','2']",
        ),
        (
            "return (function f() { return arguments.callee === f })()",
            "true",
        ),
        (
            "return (function () { return (() => arguments[0])(2) })(1)",
            "1",
        ),
        (
            "return (function () { return Object.prototype.toString.call(arguments) })()",
            "'[object Arguments]'",
        ),
        (
            "function f(n) { return n ? f(n - 1, n) + arguments.length : arguments.length } return f(3)",
            "7",
        ),
    ]);
    assert_errors(
        ErrorKind::TypeError,
        &["(function () { 'use strict'; arguments.callee })()"],
    );
}

#[test]
fn for_in() {
    let collect = |object: &str| format!("var s = []; for (var k in {object}) s.push(k); return s");
    assert_strings(&[
        (&collect("{ b: 1, 2: 1, a: 1, 1: 1 }"), "['1','2','b','a']"),
        (&collect("[7,, 8]"), "['0','2']"),
        (&collect("'ab'"), "['0','1']"),
        (&collect("null"), "[]"),
        (&collect("{ a: 1, __proto__: { b: 1, a: 1 } }"), "['a','b']"),
        // A property that is not enumerable hides one further up.
        (
            &collect("Object.create({ a: 1, b: 1 }, { a: { value: 1 } })"),
            "['b']",
        ),
        (
            "var o = { a: 1, b: 1, c: 1 }, s = []; for (var k in o) { s.push(k); delete o.b; o.d = 1 } return s",
            "['a','c']",
        ),
        (
            "var f = []; for (let k in { a: 1, b: 1 }) f.push(() => k); return f.map(g => g())",
            "['a','b']",
        ),
        ("var o = {}; for (o.k in { a: 1 }); return o.k", "'a'"),
        (
            "a: for (var i in [1, 2]) for (var j in [1, 2]) { if (j == 1) continue a; if (i == 1) break a } return i + j",
            "'10'",
        ),
    ]);
    assert_errors(
        ErrorKind::ReferenceError,
        &["for (let a in a) ;", "for (let a in { b: a }) ;"],
    );
}

#[test]
fn optional_chaining_and_nullish() {
    assert_strings(&[
        (
            "var o = { a: { b: 1 }, f() { return this.a } }; return [o?.a.b, o.x?.y.z(), o.f?.().b, o.g?.(), o?.['a'].b]",
            "[1,undefined,1,undefined,1]",
        ),
        ("var n = 0; null?.[n++]; undefined?.f(n++); return n", "0"),
        (
            "var o = { x: 1, f() { return this.x } }; return [(o?.f)(), (o?.f)?.(), o?.f()]",
            "[1,1,1]",
        ),
        (
            "var o = { a: 1 }; return [delete o?.a, delete null?.a, o]",
            "[true,true,{}]",
        ),
        (
            "return [0 ?? 1, null ?? 1, undefined ?? null ?? 2, '' ?? 1]",
            "[0,1,2,'']",
        ),
        (
            "var a = null, b = 0, c = 1; a ??= 5; b ??= 5; b ||= 6; c &&= 7; return [a, b, c]",
            "[5,6,7]",
        ),
        (
            "var n = 0, o = { get x() { n++; return 1 } }; o.x ||= 2; o.x ??= 2; return n",
            "2",
        ),
        (
            "const c = 1; c ||= 2; let f; f ??= () => 1; return f.name",
            "'f'",
        ),
    ]);
    assert_errors(
        ErrorKind::TypeError,
        &[
            "(null?.a).b",
            "({}).a?.b.c; ({}).a.b",
            "const c = 0; c ||= 1",
            "({ a: 1 }).a?.()",
        ],
    );
}

#[test]
fn object_builtins() {
    assert_strings(&[
        (
            "var o = { b: 1, 1: 2 }; return [Object.keys(o), Object.values(o), Object.entries(o)]",
            "[['1','b'],[2,1],[['1',2],['b',1]]]",
        ),
        (
            "return Object.assign({ a: 1 }, null, { b: 2 }, 'x', { a: 3 })",
            "{0:'x',a:3,b:2}",
        ),
        (
            "return Object.create({}, { a: { value: 1, enumerable: true }, b: { value: 2 } })",
            "{a:1}",
        ),
        (
            "var o = Object.freeze({ a: 1 }); o.a = 2; o.b = 3; delete o.a; return [o, Object.isFrozen(o), Object.isSealed(o), Object.isExtensible(o)]",
            "[{a:1},true,true,false]",
        ),
        (
            "var o = Object.seal({ a: 1 }); o.a = 2; delete o.a; return [o, Object.isFrozen(o), Object.isSealed(o)]",
            "[{a:2},false,true]",
        ),
        (
            "return [Object.is(NaN, NaN), Object.is(0, -0), Object.is('a', 'a'), Object.hasOwn([], 'length')]",
            "[true,false,true,true]",
        ),
        (
            "return Object.getOwnPropertyDescriptors({ get a() { return 1 }, b: 2 }).b",
            "{value:2,writable:true,enumerable:true,configurable:true}",
        ),
        (
            "return Object.getOwnPropertyNames(function f(a) {})",
            "['length','name','arguments','caller','prototype']",
        ),
    ]);
    assert_errors(
        ErrorKind::TypeError,
        &[
            "'use strict'; Object.freeze({}).a = 1",
            "Object.setPrototypeOf(Object.preventExtensions({}), {})",
            "Object.keys(null)",
        ],
    );
}

#[test]
fn apply_and_bind() {
    assert_strings(&[
        (
            "function f(a, b) { return [this.x, a, b, arguments.length] } return [f.apply({ x: 1 }, [2, 3, 4]), f.apply({ x: 1 })]",
            "[[1,2,3,3],[1,undefined,undefined,0]]",
        ),
        (
            "function f(a, b, c) { return [this.x, a, b, c] } var g = f.bind({ x: 1 }, 2); return [g(3, 4), g.name, g.length, g.bind({ x: 9 }, 5)(6)]",
            "[[1,2,3,4],'bound f',2,[1,2,5,6]]",
        ),
        (
            "function P(a, b) { this.s = a + b } var Q = P.bind(null, 1), q = new Q(2); return [q.s, q instanceof P, q instanceof Q]",
            "[3,true,true]",
        ),
        (
            "return [1, 2, 3].map(Function.prototype.call, function () { return this + 1 })",
            "[2,3,4]",
        ),
    ]);
    assert_errors(
        ErrorKind::TypeError,
        &[
            "Function.prototype.bind.call(1)",
            "(() => 1).apply(null, 1)",
            "new ((() => 1).bind())",
        ],
    );
}

#[test]
fn native_recursion_is_limited() {
    assert_errors(
        ErrorKind::RangeError,
        &[
            "function f() { [1].map(f) } f()",
            "function f() { f.apply(null, arguments) } f(1)",
            "function f() { [2, 1].sort(f) } f()",
            "function f() { new (f.bind()) } new f",
            "var o = {}; o.toString = Array.prototype.toString; o.join = () => '' + o; '' + o",
        ],
    );
    assert_errors(
        ErrorKind::RangeError,
        &["function f() {} f.apply(null, { length: 1e9 })"],
    );
}

#[test]
fn print_converts_like_js() {
    use std::{cell::RefCell, rc::Rc};
    let lines = Rc::new(RefCell::new(Vec::new()));
    let sink = lines.clone();
    let mut runtime = Runtime::new();
    runtime.define_print("print", move |line| sink.borrow_mut().push(line.to_owned()));
    runtime
        .eval("print([1, 2], { toString() { return 'x' } }, null); print()")
        .unwrap();
    assert_eq!(*lines.borrow(), ["1,2 x null", ""]);
}

#[test]
fn deeply_nested_objects_are_an_error() {
    for source in [
        "var a = []; for (var i = 0; i < 1e5; i++) a = [a]; '' + a",
        "var f = () => 1; for (var i = 0; i < 1e4; i++) f = f.bind(); f()",
        "var a = []; for (var i = 0; i < 1e5; i++) a = [a]; a.flat(Infinity)",
    ] {
        let mut runtime = Runtime::new();
        // Everything stays alive, so collecting for each object would take forever.
        runtime.set_gc_stress(None);
        let err = runtime.eval(source).unwrap_err();
        assert_eq!(err.kind, ErrorKind::RangeError, "{source}");
    }
}
