//! Generators. Asynchronous code is in `promises.rs`.

use pwjs::Runtime;

const HELPERS: &str = r#"
    function show(v) {
      if (Array.isArray(v)) return '[' + Array.from(v, show).join(' ') + ']';
      if (typeof v == 'string') return JSON_quote(v);
      if (Object.is(v, -0)) return '-0';
      if (typeof v == 'bigint') return v + 'n';
      if (v && typeof v == 'object' && !(v instanceof Error)) {
        return '{' + Object.keys(v).map(k => k + ':' + show(v[k])).join(' ') + '}';
      }
      return v instanceof Error ? v.name : String(v);
    }
    function JSON_quote(s) {
      var r = '';
      for (var i = 0; i < s.length; i++) {
        var c = s.charCodeAt(i);
        r += c < 32 || c > 126 ? '<' + c.toString(16) + '>' : s[i];
      }
      return "'" + r + "'";
    }
    function run(f) {
      try { return show(f()); } catch (e) { return 'throws ' + show(e); }
    }
"#;

/// Runs each source as the body of a function. All of these give the same in Node.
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
fn generators() {
    assert_runs(&[
        (
            "function* g(a) { var x = yield a; try { yield x; } finally { yield 'f'; } return 9; } var i = g(1); return [i.next(), i.next(2), i.return(5), i.next(), i.next()];",
            "[{value:1 done:false} {value:2 done:false} {value:'f' done:false} {value:5 done:true} {value:undefined done:true}]",
        ),
        (
            "function* g() { yield 1; } var i = g(); return [i.return(7), i.next(), i[Symbol.iterator]() === i, String(i)];",
            "[{value:7 done:true} {value:undefined done:true} true '[object Generator]']",
        ),
        (
            "function* g() { yield 1; } var i = g(); try { i.throw('x'); } catch (e) { return [e, i.next()]; }",
            "['x' {value:undefined done:true}]",
        ),
        (
            "function* g() { i.next(); } var i = g(); i.next();  return 1;",
            "throws TypeError",
        ),
        (
            "function* a() { try { yield 1; yield 2; } catch (e) { yield 'c' + e; } return 'r'; } function* b() { return yield* a(); } var i = b(); return [i.next(), i.throw(3), i.next(), i.next()];",
            "[{value:1 done:false} {value:'c3' done:false} {value:'r' done:true} {value:undefined done:true}]",
        ),
        (
            "function* g() { yield* [1, 2]; yield* 'ab'; } return [...g()];",
            "[1 2 'a' 'b']",
        ),
        (
            "function* g() { var [a = yield 1] = it; } var log = [], it = { [Symbol.iterator]() { return { next() { return { value: undefined }; }, return() { log.push('closed'); return {}; } }; } }; var i = g(); i.next(); i.return(); return log;",
            "['closed']",
        ),
        (
            "function* g() { for (var x of [1, 2, 3]) { if (x === 2) return x; yield x; } } return [...g()];",
            "[1]",
        ),
        (
            "function* fib() { let [a, b] = [0, 1]; for (;;) { yield a; [a, b] = [b, a + b]; } } return fib().take(10).toArray();",
            "[0 1 1 2 3 5 8 13 21 34]",
        ),
        (
            "function* g() { yield this === undefined; yield arguments.length; yield (() => arguments[1])(); } return [...g.call(1, 5, 6)];",
            "[false 2 6]",
        ),
        ("function* g() {} return new g();", "throws TypeError"),
        (
            "function* g() {} var p = {}; g.prototype = p; return [Object.getPrototypeOf(g()) === p, g.hasOwnProperty('prototype'), Object.getPrototypeOf(g).constructor.name];",
            "[true true 'GeneratorFunction']",
        ),
        (
            "var G = Object.getPrototypeOf(function* () {}).constructor; return [...new G('a', 'yield a; yield a * 2')(4)];",
            "[4 8]",
        ),
        (
            "var o = { *m() { yield 1; }, async n() {}, async *k() {} }; class C { static *s() { yield 2; } } return [...o.m(), ...C.s(), o.n.name, o.k.name];",
            "[1 2 'n' 'k']",
        ),
        (
            "function* g() { try { yield 1; } finally { return 2; } } var i = g(); i.next(); return [i.throw(5), i.next()];",
            "[{value:2 done:true} {value:undefined done:true}]",
        ),
        (
            "function* g(x = (() => { throw 'early'; })()) {} g(); return 1;",
            "throws 'early'",
        ),
        (
            "function* g() { let x = 1; yield () => x++; yield x; } var i = g(), f = i.next().value; f(); return i.next().value;",
            "2",
        ),
        (
            "function* deep(n) { if (n) yield* deep(n - 1); yield n; } return [...deep(15)].length;",
            "16",
        ),
    ]);
}
