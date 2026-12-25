//! Symbols, iterators, `for...of`, destructuring, parameters and spread.

use pwjs::{Runtime, Value};

const HELPERS: &str = r#"
    // Shows the result, followed by what ended up in `log`.
    var log = [];
    function show(v) {
      if (Array.isArray(v)) {
        var items = [];
        for (var i = 0; i < v.length; i++) items.push(i in v ? show(v[i]) : '_');
        return '[' + items.join(' ') + ']';
      }
      if (v && typeof v == 'object') {
        return '{' + Object.keys(v).map(k => k + ':' + show(v[k])).join(' ') + '}';
      }
      return typeof v == 'string' ? '"' + v + '"' : String(v);
    }
    // An iterable that counts to `count` and logs everything that happens to it.
    function it(name, count, opts = {}) {
      var i = 0;
      return {
        [Symbol.iterator]() {
          log.push(name + '.iter');
          return {
            get next() {
              log.push(name + '.getnext');
              return () => {
                log.push(name + '.next');
                if (opts.nextThrows === i) throw 'next' + i;
                if (opts.bad) return 1;
                return i < count ? { value: i++, done: false } : { value: 'end', done: true };
              };
            },
            get return() {
              log.push(name + '.getreturn');
              if (opts.noReturn) return undefined;
              return () => {
                log.push(name + '.return');
                if (opts.returnThrows) throw 'return';
                return opts.returnBad ? 1 : {};
              };
            },
          };
        },
      };
    }
    function run(f) {
      var result;
      try {
        result = show(f());
      } catch (e) {
        result = 'throws ' + (e instanceof Error ? e.name : show(e));
      }
      return log.length ? result + ' ' + log.join() : result;
    }
"#;

/// Runs each source as the body of a function, and checks the result and the log.
/// All of these give the same in Node, except where a comment says otherwise.
#[track_caller]
fn assert_runs(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        let mut runtime = Runtime::new();
        runtime.eval(HELPERS).unwrap();
        let actual = runtime.eval(&format!("run(function () {{ {source} }})"));
        let actual = actual.map(|value| value.to_string());
        assert_eq!(actual.as_deref(), Ok(*expected), "{source}");
    }
}

#[test]
fn for_of_loops() {
    assert_runs(&[
        (
            "var r = []; for (var x of it('a', 3)) r.push(x); return r;",
            "[0 1 2] a.iter,a.getnext,a.next,a.next,a.next,a.next",
        ),
        (
            "for (var x of it('a', 3)) { if (x === 1) break; } return x;",
            "1 a.iter,a.getnext,a.next,a.next,a.getreturn,a.return",
        ),
        (
            "for (var x of it('a', 3)) { return x; }",
            "0 a.iter,a.getnext,a.next,a.getreturn,a.return",
        ),
        (
            "for (var x of it('a', 3)) { throw 'body'; }",
            r#"throws "body" a.iter,a.getnext,a.next,a.getreturn,a.return"#,
        ),
        (
            "for (var x of it('a', 3, { returnThrows: true })) { throw 'body'; }",
            r#"throws "body" a.iter,a.getnext,a.next,a.getreturn,a.return"#,
        ),
        (
            "for (var x of it('a', 3, { returnThrows: true })) { break; }",
            r#"throws "return" a.iter,a.getnext,a.next,a.getreturn,a.return"#,
        ),
        (
            "for (var x of it('a', 3, { returnBad: true })) { break; }",
            "throws TypeError a.iter,a.getnext,a.next,a.getreturn,a.return",
        ),
        (
            "for (var x of it('a', 3, { returnBad: true })) { throw 'body'; }",
            r#"throws "body" a.iter,a.getnext,a.next,a.getreturn,a.return"#,
        ),
        (
            "for (var x of it('a', 3, { nextThrows: 1 })) { }",
            r#"throws "next1" a.iter,a.getnext,a.next,a.next"#,
        ),
        (
            "for (var x of it('a', 3, { bad: true })) { }",
            "throws TypeError a.iter,a.getnext,a.next",
        ),
        (
            "outer: for (var x of it('a', 3)) { for (var y of it('b', 3)) { log.push(x + '/' + y); if (y === 1) continue outer; } }",
            "undefined a.iter,a.getnext,a.next,b.iter,b.getnext,b.next,0/0,b.next,0/1,b.getreturn,b.return,a.next,b.iter,b.getnext,b.next,1/0,b.next,1/1,b.getreturn,b.return,a.next,b.iter,b.getnext,b.next,2/0,b.next,2/1,b.getreturn,b.return,a.next",
        ),
        (
            "outer: for (var x of it('a', 3)) { for (var y of it('b', 3)) { break outer; } } return 'after';",
            r#""after" a.iter,a.getnext,a.next,b.iter,b.getnext,b.next,b.getreturn,b.return,a.getreturn,a.return"#,
        ),
        (
            "for (var x of it('a', 3)) { for (var y of it('b', 3)) { return [x, y]; } }",
            "[0 0] a.iter,a.getnext,a.next,b.iter,b.getnext,b.next,b.getreturn,b.return,a.getreturn,a.return",
        ),
        (
            "for (var x of it('a', 3)) { for (var y of it('b', 3, { returnThrows: true })) { return 1; } }",
            r#"throws "return" a.iter,a.getnext,a.next,b.iter,b.getnext,b.next,b.getreturn,b.return,a.getreturn,a.return"#,
        ),
        (
            "for (var x of it('a', 3)) { try { return 1; } finally { log.push('fin'); } }",
            "1 a.iter,a.getnext,a.next,fin,a.getreturn,a.return",
        ),
        (
            "try { for (var x of it('a', 3)) { return 1; } } finally { log.push('fin'); }",
            "1 a.iter,a.getnext,a.next,a.getreturn,a.return,fin",
        ),
        (
            "for (var x of it('a', 3)) { try { for (var y of it('b', 3)) return 1; } finally { log.push('fin'); continue; } } return 'end';",
            r#""end" a.iter,a.getnext,a.next,b.iter,b.getnext,b.next,b.getreturn,b.return,fin,a.next,b.iter,b.getnext,b.next,b.getreturn,b.return,fin,a.next,b.iter,b.getnext,b.next,b.getreturn,b.return,fin,a.next"#,
        ),
        (
            "try { for (var x of it('a', 3, { returnThrows: true })) { try { break; } catch (e) { log.push('inner ' + e); } } } catch (e) { log.push('outer ' + e); }",
            "undefined a.iter,a.getnext,a.next,a.getreturn,a.return,outer return",
        ),
        (
            "for (var x of it('a', 3, { returnThrows: true })) { try { return 1; } catch (e) { log.push('inner ' + e); } }",
            r#"throws "return" a.iter,a.getnext,a.next,a.getreturn,a.return"#,
        ),
        (
            "for (var x of it('a', 2)) { try { throw 1; } catch (e) { log.push('c'); continue; } } return x;",
            "1 a.iter,a.getnext,a.next,c,a.next,c,a.next",
        ),
        (
            "for (var x of it('a', 2, { noReturn: true })) { break; } return x;",
            "0 a.iter,a.getnext,a.next,a.getreturn",
        ),
        ("for (var x of 5) ;", "throws TypeError"),
        ("for (var x of undefined) ;", "throws TypeError"),
        ("for (var x of {}) ;", "throws TypeError"),
        (
            "var o = {}; o[Symbol.iterator] = function () { return 1; }; for (var x of o) ;",
            "throws TypeError",
        ),
        (
            r#"var r = []; for (var c of 'a\u{1F600}b\uD800') r.push(c.length); return r;"#,
            "[1 2 1 1]",
        ),
        (
            "var r = []; for (let x of [1, 2, 3]) r.push(function () { return x; }); return r.map(function (f) { return f(); });",
            "[1 2 3]",
        ),
        ("for (let x of [x]) ;", "throws ReferenceError"),
        ("for (const x of [1]) x = 2;", "throws TypeError"),
        (
            "var a = [1, 2, 3], r = []; for (var x of a) { r.push(x); if (x < 3 && a.length < 6) a.push(x * 10); } return r;",
            "[1 2 3 10 20]",
        ),
        (
            "var o = {}; for (o.p of [1, 2]) ; for (o['q' + o.p] of [7]) ; return o;",
            "{p:2 q2:7}",
        ),
        (
            "for (var [a, { b = 5 }] of [[1, {}], [2, { b: 3 }]]) log.push(a + ':' + b);",
            "undefined 1:5,2:3",
        ),
        (
            "for (var { length } of ['abc', [1]]) log.push(length);",
            "undefined 3,1",
        ),
        (
            "for (var { length } in { abc: 1 }) log.push(length);",
            "undefined 3",
        ),
        (
            "var a, b; for ([a, b] of [[1, 2]]) ; for ({ a } of [{ a: 9 }]) ; return [a, b];",
            "[9 2]",
        ),
    ]);
}

#[test]
fn array_patterns() {
    assert_runs(&[
        (
            "var [a, , b = 3, ...c] = [1, 2, undefined, 4, 5]; return [a, b, c];",
            "[1 3 [4 5]]",
        ),
        (
            "var [a, b] = it('a', 5); return [a, b];",
            "[0 1] a.iter,a.getnext,a.next,a.next,a.getreturn,a.return",
        ),
        (
            "var [a, b, c] = it('a', 2); return [a, b, c];",
            "[0 1 undefined] a.iter,a.getnext,a.next,a.next,a.next",
        ),
        (
            "var [] = it('a', 5);",
            "undefined a.iter,a.getnext,a.getreturn,a.return",
        ),
        (
            "var [,] = it('a', 5);",
            "undefined a.iter,a.getnext,a.next,a.getreturn,a.return",
        ),
        (
            "var [...r] = it('a', 3); return r;",
            "[0 1 2] a.iter,a.getnext,a.next,a.next,a.next,a.next",
        ),
        (
            "var [a, ...[b, c]] = it('a', 5); return [a, b, c];",
            "[0 1 2] a.iter,a.getnext,a.next,a.next,a.next,a.next,a.next,a.next",
        ),
        (
            "var [a = (function () { throw 'def'; })()] = it('a', 0);",
            r#"throws "def" a.iter,a.getnext,a.next"#,
        ),
        (
            "var [a, b = (function () { throw 'def'; })()] = it('a', 1);",
            r#"throws "def" a.iter,a.getnext,a.next,a.next"#,
        ),
        (
            "var [a, [b]] = it('a', 3);",
            "throws TypeError a.iter,a.getnext,a.next,a.next,a.getreturn,a.return",
        ),
        (
            "var [a] = it('a', 3, { returnThrows: true });",
            r#"throws "return" a.iter,a.getnext,a.next,a.getreturn,a.return"#,
        ),
        (
            "var [a] = it('a', 3, { nextThrows: 0 });",
            r#"throws "next0" a.iter,a.getnext,a.next"#,
        ),
        (
            "var [a, b] = [1]; var x; [x = 5, a.b] = [undefined, 3]; return [a, b, x];",
            "[1 undefined 5]",
        ),
        (
            "var o = {}; function f() { log.push('f'); return o; } function g() { log.push('g'); return 'k'; } [f()[g()], f().z = 1] = it('a', 1); return o;",
            "{k:0 z:1} a.iter,a.getnext,f,g,a.next,f,a.next",
        ),
        (
            "[(function () { throw 'target'; })().x] = it('a', 3);",
            r#"throws "target" a.iter,a.getnext,a.getreturn,a.return"#,
        ),
        (
            "[...(function () { throw 'target'; })().x] = it('a', 3);",
            r#"throws "target" a.iter,a.getnext,a.getreturn,a.return"#,
        ),
        ("var a = 1, b = 2; [a, b] = [b, a]; return [a, b];", "[2 1]"),
        ("var a = [1, 2]; [a, a] = a; return a;", "2"),
        (
            "var a = [1, [2, 3]], b; [a, [a, b]] = a; return [a, b];",
            "[2 3]",
        ),
        (
            "let v = [1]; var r = [v] = [[5]]; return [r, v];",
            "[[[5]] [5]]",
        ),
        (
            "const c = 1;[c] = it('a', 3);",
            "throws TypeError a.iter,a.getnext,a.next,a.getreturn,a.return",
        ),
        ("var [a] = null;", "throws TypeError"),
        ("var [a] = {};", "throws TypeError"),
        ("[z1] = [1, 2]; return z1;", "1"),
        ("'use strict'; [z2] = [1, 2];", "throws ReferenceError"),
    ]);
}

#[test]
fn object_patterns() {
    assert_runs(&[
        (
            "var { a, b: c, d = 4, ['e' + 1]: f, 'g h': g, 7: h, ...r } = { a: 1, b: 2, e1: 5, 'g h': 6, 7: 8, x: 9, y: 10 }; return [a, c, d, f, g, h, r];",
            "[1 2 4 5 6 8 {x:9 y:10}]",
        ),
        ("var {} = null;", "throws TypeError"),
        ("var { a } = undefined;", "throws TypeError"),
        ("var {} = 1; return 'ok';", r#""ok""#),
        ("({} = null);", "throws TypeError"),
        (
            "var { length, [0]: x } = 'abc'; return [length, x];",
            r#"[3 "a"]"#,
        ),
        (
            "var { a: { b: { c } } } = { a: { b: { c: 1 } } }; return c;",
            "1",
        ),
        (
            "var o = { get a() { log.push('a'); return undefined; }, get b() { log.push('b'); return 2; } }; var { b, a = log.push('def') } = o; return [a, b];",
            "[3 2] b,a,def",
        ),
        (
            "var o = { get a() { log.push('get a'); } }; ({ [(log.push('key'), 'a')]: (log.push('target'), o).z = log.push('def') } = o); return o;",
            "{a:undefined z:4} key,target,get a,def,get a",
        ),
        (
            "var { a, ...r } = { get a() { return 1; }, get b() { log.push('b'); return 2; }, get [Symbol.iterator]() { log.push('s'); return 3; } }; return [r, Object.getOwnPropertySymbols(r).length, Object.getOwnPropertyDescriptor(r, 'b')];",
            "[{b:2} 1 {value:2 writable:true enumerable:true configurable:true}] b,s",
        ),
        ("var { ...r } = 'ab'; return r;", r#"{0:"a" 1:"b"}"#),
        ("var { ...r } = [1, 2]; return r;", "{0:1 1:2}"),
        ("var { ...r } = null;", "throws TypeError"),
        (
            "var k = { toString: function () { log.push('ts'); return 'q'; } }; var { [k]: v, ...r } = { q: 1, z: 2 }; return [v, r];",
            "[1 {z:2}] ts",
        ),
        (
            "var r = ({ a: 1, b: 2 }); var x; var res = ({ a: x } = r); return res === r;",
            "true",
        ),
        (
            "var { a = function () { }, b = () => 1, c: { d } = { d: function () { } }, e = (function () { }) } = {}; return [a.name, b.name, d.name, e.name];",
            r#"["a" "b" "d" "e"]"#,
        ),
        (
            "var [f = function () { }] = []; var g;[g = () => { }] = []; return [f.name, g.name];",
            r#"["f" "g"]"#,
        ),
        ("let { a = b, b } = {};", "throws ReferenceError"),
        ("let { b, a = b } = { b: 3 }; return a;", "3"),
        (
            "try { throw { a: 1, b: [2] }; } catch ({ a, b: [c] }) { return [a, c]; }",
            "[1 2]",
        ),
        (
            "var a = { b: 1 }; ({ b: a.c, ...a.d } = a); return a.d;",
            "{c:1}",
        ),
    ]);
}

#[test]
fn parameters() {
    assert_runs(&[
        (
            "function f(a, b = a + 1, ...c) { return [a, b, c, arguments.length, f.length]; } return [f(1), f(1, undefined, 3, 4), f(1, null)];",
            "[[1 2 [] 1 1] [1 2 [3 4] 4 1] [1 null [] 2 1]]",
        ),
        (
            "return [function (a, b) { }, function (a = 1, b) { }, function (a, ...b) { }, (a, [b], { c } = {}) => 1, (...a) => 1].map(function (f) { return f.length; });",
            "[2 0 1 2 0]",
        ),
        (
            "function f(a = b, b) { return a; } return [f(1, 2), f(undefined, 2)];",
            "throws ReferenceError",
        ),
        ("function f(a = a) { } f();", "throws ReferenceError"),
        (
            "function f(a, b = () => a) { var a; var c = a; a = 5; return [c, b(), a]; } return f(1);",
            "[1 1 5]",
        ),
        (
            "function f(a, b = () => a) { var a = 5; return [b(), a]; } return f(1);",
            "[1 5]",
        ),
        (
            "function f(a, b = () => a) { a = 5; return [b(), a]; } return f(1);",
            "[5 5]",
        ),
        (
            "var x = 'out'; function f(a = x) { var x = 'in'; return [a, x]; } return f();",
            r#"["out" "in"]"#,
        ),
        (
            "var x = 'out'; function f(a = () => x) { var x = 'in'; return [a(), x]; } return f();",
            r#"["out" "in"]"#,
        ),
        // V8 gives `undefined`, but the spec creates the object here.
        (
            "function f(a = 1) { var arguments; return typeof arguments; } return f(1);",
            r#""object""#,
        ),
        (
            "function f(a = () => arguments) { var arguments = 3; return [a().length, arguments]; } return f(undefined, 2);",
            "[2 3]",
        ),
        (
            "function f(a = 1) { function a() { } return typeof a; } return f();",
            r#""function""#,
        ),
        (
            "function f(a, b = 2) { a = 9; return arguments[0]; } return f(1);",
            "1",
        ),
        (
            "function f(a, b = 2) { return arguments.callee; } return f(1);",
            "throws TypeError",
        ),
        (
            "function f({ a, b: [c] = [7] }, [d] = [8]) { return [a, c, d]; } return [f({ a: 1 }), f({ b: [2] }, [3])];",
            "[[1 7 8] [undefined 2 3]]",
        ),
        ("function f({ a }) { } f();", "throws TypeError"),
        (
            "function f(...[a, b]) { return [a, b]; } return f(1, 2, 3);",
            "[1 2]",
        ),
        (
            "function f(...r) { return function () { return r; }; } return f(1, 2)();",
            "[1 2]",
        ),
        (
            "function f(a, ...r) { r.push(a); return [r, arguments.length]; } return [f(), f(1, 2, 3)];",
            "[[[undefined] 0] [[2 3 1] 3]]",
        ),
        (
            "function f(x = this.y) { return x; } return f.call({ y: 4 });",
            "4",
        ),
        (
            "var o = { set v([a, b = 2]) { log.push(a, b); } }; o.v = [1];",
            "undefined 1,2",
        ),
        (
            "var fs = []; function f(a = fs.push(() => a), b = fs.push(() => b)) { return [a, b]; } f(10); return fs.map(function (g) { return g(); });",
            "[1]",
        ),
        (
            "function f(a, b = (a = 2, 3)) { return [a, b, arguments[0]]; } return f(1);",
            "[2 3 1]",
        ),
        (
            "function f(a = eval) { return a === eval; } return f();",
            "true",
        ),
        (
            "function f(a = 1) { let b = a; { let a = 5; b += a; } return b; } return f();",
            "6",
        ),
        (
            "return ((a, { b } = { b: 2 }, ...c) => [a, b, c])(1, undefined, 3);",
            "[1 2 [3]]",
        ),
    ]);
}

#[test]
fn spread() {
    assert_runs(&[
        (
            "return [0, ...[1, 2], ...'ab', , ...it('a', 2), 9];",
            r#"[0 1 2 "a" "b" _ 0 1 9] a.iter,a.getnext,a.next,a.next,a.next"#,
        ),
        ("return [...[, 1]];", "[undefined 1]"),
        ("return [, ...[], ,].length;", "2"),
        ("return [...5];", "throws TypeError"),
        ("return Math.max(...[1, 5, 3], 4);", "5"),
        (
            "function f() { return [this === undefined || this === globalThis, arguments.length, arguments[2]]; } return f(1, ...[2, 3], ...[]);",
            "[true 3 3]",
        ),
        (
            "var o = { m() { return [this === o, arguments.length]; } }; return [o.m(...[1, 2]), o['m'](...[1]), (o.m)(...[]), o?.m(...[1]), o.x?.(...[log.push('no')])];",
            "[[true 2] [true 1] [true 0] [true 1] undefined]",
        ),
        (
            "function C(a, b) { this.s = a + b; } return new C(...[1, 2]);",
            "{s:3}",
        ),
        ("return new Array(...[3]).length;", "3"),
        (
            "return new (function () { }.bind(null, 1))(...[1]) instanceof Object;",
            "true",
        ),
        ("new (() => 1)(...[1]);", "throws TypeError"),
        (
            "undefined(...[log.push('evaluated')]);",
            "throws TypeError evaluated",
        ),
        (
            "return { a: 1, ...{ b: 2, a: 3 }, ...null, ...'hi', ...[9], c: 4 };",
            r#"{0:9 1:"i" a:3 b:2 c:4}"#,
        ),
        (
            "return { ...{ get x() { log.push('get'); return 1; } }, x: 2 };",
            "{x:2} get",
        ),
        (
            "return Object.getPrototypeOf({ ...{ ['__proto__']: null } }) === Object.prototype;",
            "true",
        ),
        (
            "function f(...a) { return a.length; } var big = []; big.length = 50000; return f(...big);",
            "50000",
        ),
        (
            "function f(a) { return a === undefined ? 0 : 1; } return f(...[]);",
            "0",
        ),
        (
            "var a = [1, 2]; var f = (...x) => x; return f(...a, a = 3, ...[a]);",
            "[1 2 3 3]",
        ),
    ]);
}

#[test]
fn symbols() {
    assert_runs(&[
        (
            "var s = Symbol('d'); return [typeof s, s.toString(), s.description, String(s), Symbol().description, Symbol('').description, Symbol(undefined).toString()];",
            r#"["symbol" "Symbol(d)" "d" "Symbol(d)" undefined "" "Symbol()"]"#,
        ),
        ("return Symbol('a') === Symbol('a');", "false"),
        ("return new Symbol();", "throws TypeError"),
        ("return Symbol() + '';", "throws TypeError"),
        ("return +Symbol();", "throws TypeError"),
        ("return Symbol() < 1;", "throws TypeError"),
        (
            "var s = Symbol(); return [s == s, s == Object(s), Object(s) == s, Object(s) === s, s == 1, s != 'a', !s, s ? 1 : 2];",
            "[true true true false false true false 1]",
        ),
        (
            "return [Symbol.for('x') === Symbol.for('x'), Symbol.keyFor(Symbol.for('x')), Symbol.keyFor(Symbol('x')), Symbol.keyFor(Symbol.iterator)];",
            r#"[true "x" undefined undefined]"#,
        ),
        ("return Symbol.keyFor('x');", "throws TypeError"),
        (
            "var s = Symbol('s'), o = { [s]: 1, b: 2, a: 3, 1: 4 }; o[Symbol.iterator] = 5; var k = []; for (var i in o) k.push(i); return [k, Object.keys(o), Object.getOwnPropertyNames(o), Object.getOwnPropertySymbols(o), o[s], s in o, delete o[s], s in o, o.hasOwnProperty(Symbol.iterator)];",
            r#"[["1" "b" "a"] ["1" "b" "a"] ["1" "b" "a"] [Symbol(s) Symbol(Symbol.iterator)] 1 true true false true]"#,
        ),
        (
            "var s = Symbol('q'); var o = { [s]() { }, get [s + '']() { } };",
            "throws TypeError",
        ),
        (
            "var s = Symbol('q'), e = Symbol(); var o = { [s]() { }, [e]: function () { }, k: 1 }; var g = Object.getOwnPropertyDescriptor({ get [s]() { return 1; } }, s).get; return [o[s].name, o[e].name, g.name];",
            r#"["[q]" "" "get [q]"]"#,
        ),
        (
            "return Object.prototype.toString.call({ [Symbol.toStringTag]: 'X' }) + Object.prototype.toString.call(Symbol()) + Math + [][Symbol.iterator]() + ''[Symbol.iterator]() + Object.prototype.toString.call({ [Symbol.toStringTag]: 1 });",
            r#""[object X][object Symbol][object Math][object Array Iterator][object String Iterator][object Object]""#,
        ),
        (
            "var o = { [Symbol.toPrimitive](h) { log.push(h); return 1; } }; return [o + 1, o * 2, o == 1, o < 2, ({ 1: 'k' })[o], +o, String(o), [1].concat(o).join()];",
            r#"[2 2 true true "k" 1 "1" "1,1"] default,number,default,number,string,number,string,string"#,
        ),
        (
            "return { [Symbol.toPrimitive]() { return {}; } } + 1;",
            "throws TypeError",
        ),
        (
            "return { [Symbol.toPrimitive]: 1 } + 1;",
            "throws TypeError",
        ),
        (
            "return { [Symbol.toPrimitive]: undefined, valueOf() { return 4; } } + 1;",
            "5",
        ),
        (
            "return [1 instanceof { [Symbol.hasInstance](v) { return v; } }, 0 instanceof { [Symbol.hasInstance](v) { return v; } }];",
            "[true false]",
        ),
        ("return 1 instanceof {};", "throws TypeError"),
        (
            "return Function.prototype[Symbol.hasInstance].call(Array, []) && !Function.prototype[Symbol.hasInstance].call({}, []);",
            "true",
        ),
        (
            "function F() { } var B = F.bind(); return [new F instanceof B, {} instanceof B];",
            "[true false]",
        ),
        (
            "return [].concat({ length: 2, 0: 'a', [Symbol.isConcatSpreadable]: true }, Object.assign([1], { [Symbol.isConcatSpreadable]: false }).length);",
            r#"["a" _ 1]"#,
        ),
        (
            "function C(n) { log.push('C' + n); this.length = 0; } var a = [1, 2, 3]; a.constructor = { [Symbol.species]: C }; var m = a.map(function (x) { return x * 2; }); a.filter(function (x) { return x > 1; }); a.slice(1); a.splice(0, 1); a.concat([1]); return [m instanceof C, m[2], Array.isArray(m)];",
            "[true 6 false] C3,C0,C2,C1,C0",
        ),
        (
            "var a = [1]; a.constructor = 1; a.map(function () { });",
            "throws TypeError",
        ),
        (
            "var a = [1]; a.constructor = { [Symbol.species]: null }; return Array.isArray(a.slice());",
            "true",
        ),
        ("return Array[Symbol.species] === Array;", "true"),
        (
            "return Object.getOwnPropertyDescriptor(Array, Symbol.species).get.name;",
            r#""get [Symbol.species]""#,
        ),
        (
            "var s = Object(Symbol('w')); return [typeof s, s.description, typeof s.valueOf(), typeof s[Symbol.toPrimitive]()];",
            r#"["object" "w" "symbol" "symbol"]"#,
        ),
        ("'use strict'; Symbol().x = 1;", "throws TypeError"),
        ("Symbol().x = 1; return 'sloppy';", r#""sloppy""#),
        (
            "return Object.keys(Object.getOwnPropertyDescriptors({ a: 1 }));",
            r#"["a"]"#,
        ),
        (
            "return globalThis[Symbol.for('g')] = 3, globalThis[Symbol.for('g')];",
            "3",
        ),
        ("throw Symbol('x');", "throws Symbol(x)"),
    ]);
}

#[test]
fn iterators() {
    assert_runs(&[
        (
            "return [[...[5, 6].entries()], [...[5, 6].keys()], [...['a', , 'b'].values()]];",
            r#"[[[0 5] [1 6]] [0 1] ["a" undefined "b"]]"#,
        ),
        (
            "var i = [1][Symbol.iterator](); return [i.next(), i.next(), i.next(), i[Symbol.iterator]() === i];",
            "[{value:1 done:false} {value:undefined done:true} {value:undefined done:true} true]",
        ),
        (
            "return [Array.prototype.values === Array.prototype[Symbol.iterator], Array.prototype[Symbol.iterator].name, ''[Symbol.iterator].name];",
            r#"[true "values" "[Symbol.iterator]"]"#,
        ),
        ("return [].values().next.call({});", "throws TypeError"),
        (
            "return (function () { return [...arguments, arguments[Symbol.iterator] === [].values]; })(1, 2);",
            "[1 2 true]",
        ),
        (
            "var a = [1, 2, 3]; var i = a.values(); i.next(); a.length = 1; var r = i.next(); a.push(5, 6); return [r, i.next()];",
            "[{value:undefined done:true} {value:undefined done:true}]",
        ),
        (
            "return [...Array.prototype.values.call({ length: 2, 0: 'x', 1: 'y' })];",
            r#"["x" "y"]"#,
        ),
        (
            "var p = Object.getPrototypeOf([].values()); var old = p.next; p.next = function () { log.push('patched'); return old.call(this); }; try { return [...[1, 2]]; } finally { p.next = old; }",
            "[1 2] patched,patched,patched",
        ),
        (
            "return [Array.from('abc'), Array.from({ length: 2, 0: 1 }), Array.from([1, 2], function (x, i) { return x * 10 + i + this.z; }, { z: 100 }), Array.from(it('a', 2))];",
            r#"[["a" "b" "c"] [1 undefined] [110 121] [0 1]] a.iter,a.getnext,a.next,a.next,a.next"#,
        ),
        (
            "return Array.from(it('a', 3), function (x) { if (x === 1) throw 'map'; });",
            r#"throws "map" a.iter,a.getnext,a.next,a.next,a.getreturn,a.return"#,
        ),
        ("return Array.from(null);", "throws TypeError"),
        ("return Array.from([1], 5);", "throws TypeError"),
        (
            "function C() { log.push(arguments.length); } var r = Array.from.call(C, [1, 2]); return [r instanceof C, r.length, r[1]];",
            "[true 2 2] 0",
        ),
        (
            "return Object.fromEntries([['a', 1], ['b', 2]]);",
            "{a:1 b:2}",
        ),
        (
            "return Object.fromEntries(it('a', 2));",
            "throws TypeError a.iter,a.getnext,a.next,a.getreturn,a.return",
        ),
        (
            "return Object.entries({ x: 1, y: [2] }).map(([k, v]) => k + v);",
            r#"["x1" "y2"]"#,
        ),
        (
            "return Object.getOwnPropertyNames(function (a = 1) { }).join();",
            r#""length,name,arguments,caller,prototype""#,
        ),
        (
            "var a = 0; var r = []; for (var [x, y] of Object.entries({ p: 1, q: 2 })) { r.push(x + y); } return r;",
            r#"["p1" "q2"]"#,
        ),
        (
            "switch (1) { case 0: let [q] = [1]; default: q; }",
            "throws ReferenceError",
        ),
        (
            "switch (0) { case 0: let [q, { w }] = [1, { w: 2 }]; default: return [q, w, (() => q)()]; }",
            "[1 2 1]",
        ),
        (
            "var i = 0; do { var [c] = [i]; if (c > 2) continue; } while (++i < 5); return c;",
            "4",
        ),
    ]);
}

#[test]
fn catch_bodies_do_not_leak_into_the_parameter() {
    assert_runs(&[
        (
            "var x = 'out', f; try { throw [] } catch ([a = f = () => x]) { let x = 'in'; return [f(), x] }",
            r#"["out" "in"]"#,
        ),
        (
            "try { throw {} } catch ({ a = b, b }) {}",
            "throws ReferenceError",
        ),
    ]);
}

#[test]
fn array_iterators_can_be_called_from_getters() {
    assert_runs(&[(
        "var i, inner; var o = { get length() { if (!inner) { inner = 1; inner = i.next().value + 'x'; } return 2; } };
         i = [].keys.call(o); return [i.next().value, inner, i.next().value, i.next().done];",
        r#"[0 "0x" 1 true]"#,
    )]);
}

#[test]
fn symbols_as_host_values() {
    let mut runtime = Runtime::new();
    let symbol = runtime.eval("Symbol('a')").unwrap();
    assert_eq!(symbol.to_string(), "Symbol(a)");
    let description = |value: &Value| match value {
        Value::Symbol(symbol) => symbol.description().map(str::to_owned),
        _ => panic!("{value:?} is not a symbol"),
    };
    assert_eq!(description(&symbol), Some("a".to_owned()));
    assert_eq!(description(&runtime.eval("Symbol()").unwrap()), None);
    let err = runtime.eval("throw Symbol('b')").unwrap_err();
    assert_eq!(err.message, "Symbol(b)");
}

#[test]
fn error_messages() {
    let message = |source| Runtime::new().eval(source).unwrap_err().to_string();
    for (source, expected) in [
        ("for (x of 5) ;", "TypeError: 5 is not iterable"),
        (
            "var [a] = undefined",
            "TypeError: undefined is not iterable",
        ),
        ("[...{}]", "TypeError: an object is not iterable"),
        (
            "null[Symbol.iterator]",
            "TypeError: cannot read properties of null",
        ),
        (
            "({ [Symbol.iterator]: 1 })[Symbol.iterator]()",
            "TypeError: 1 is not a function",
        ),
    ] {
        assert_eq!(message(source), expected, "{source}");
    }
}
