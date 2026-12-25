//! `eval`, functions from strings, `with`, and what Annex B adds for old web pages.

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
fn direct_eval() {
    assert_runs(&[
        (
            "var x = 5; return [eval('x + 1'), eval('x = 6'), x, eval('var y = 7; y'), y, typeof z, eval('var z')];",
            "[6 6 6 7 7 'undefined' undefined]",
        ),
        (
            "let a = 1; eval('let a = 2; const b = 3; class C {}'); return [a, typeof b, typeof C];",
            "[1 'undefined' 'undefined']",
        ),
        (
            "var f = eval('var n = 1; (function () { return n++; })'); f(); return [f(), n];",
            "[2 3]",
        ),
        (
            "function f(a) { eval('a = 2; var b = arguments.length'); return [a, b, arguments[0]]; } return f(1, 5);",
            "[2 2 2]",
        ),
        (
            "eval('function g() { return 1; }'); return [g(), eval('g = 2; g')];",
            "[1 2]",
        ),
        (
            "return [eval('this') === this, eval('(() => typeof new.target)()')];",
            "[true 'undefined']",
        ),
        (
            "class A { #p = 4; m() { return eval('this.#p + super.toString.name.length'); } } return new A().m();",
            "12",
        ),
        (
            "class A { constructor() { this.v = 1; } } class B extends A { constructor() { eval('super()'); } } return new B().v;",
            "1",
        ),
        (
            "'use strict'; eval('var q = 1; function r() {}'); return [typeof q, typeof r];",
            "['undefined' 'undefined']",
        ),
        (
            r#"eval('"use strict"; var q = 1'); return typeof q;"#,
            "'undefined'",
        ),
        ("let q; return eval('var q');", "throws SyntaxError"),
        ("return eval('let k; let k');", "throws SyntaxError"),
        ("{ let v = 1; { eval('v++'); } return v; }", "2"),
        (
            "var r = []; for (let i = 0; i < 3; i++) eval('r.push(() => i)'); return r.map(f => f());",
            "[0 1 2]",
        ),
        (
            "return [eval('1; if (true) { 2 }'), eval('3; var x = 4'), eval('do { 5; break } while (0)'), eval(''), eval('{}'), eval(7), eval()];",
            "[2 3 5 undefined undefined 7 undefined]",
        ),
        (
            "var o = { eval: eval }; var loc = 1; return [typeof o.eval('typeof loc'), o.eval('typeof loc'), (0, eval)('typeof loc'), eval?.('typeof loc')];",
            "['string' 'undefined' 'undefined' 'undefined']",
        ),
        (
            "function f(eval) { return eval('x', 2); } return f((a, b) => a + b);",
            "'x2'",
        ),
        (
            "return eval('var a = 1; delete a') + typeof a;",
            "'trueundefined'",
        ),
        (r#"return eval('eval("var deep = 3"); deep') + deep;"#, "6"),
        (
            "var x = 1; function f() { var y = x; eval('var x = 2'); return [y, x]; } return f();",
            "[1 2]",
        ),
        (
            r#"function f(s) { eval(s); return () => x; } var x = 'o'; return [f('')(), f('var x = "i"')()];"#,
            "['o' 'i']",
        ),
        ("return eval(...['1 + 2']);", "3"),
    ]);
}

#[test]
fn indirect_eval_and_function() {
    assert_runs(&[
        (
            "return (0, eval)('var ie1 = 1; let ie2 = 2; ie1 + ie2') + typeof ie2;",
            "'3undefined'",
        ),
        (
            r#"(0, eval)('"use strict"; var ie3 = 1'); return typeof ie3;"#,
            "'undefined'",
        ),
        (
            r#"[new Function('a', 'b = 2', 'return a + b')(1), Function('return typeof this')(), Function('"use strict"; return typeof this')(), new Function().name, Function('a,b', 'c', '').length]"#,
            "undefined",
        ),
        ("String(new Function('a', 'b', 'return a'))", "undefined"),
        ("return new Function('/*', '*/){');", "throws SyntaxError"),
        ("new Function('return typeof anonymous')()", "undefined"),
        (
            "return new Function('}, function () {');",
            "throws SyntaxError",
        ),
        (
            "class F extends Function {} var f = new F('return 5'); return [f(), f instanceof F];",
            "[5 true]",
        ),
    ]);
}

#[test]
fn with_statements() {
    assert_runs(&[
        (
            "var o = { a: 1, f() { return this === o; } }; with (o) { a = 2; var b = a; return [o.a, b, f(), typeof c]; }",
            "[2 2 true 'undefined']",
        ),
        (
            "var o = {}; with (o) { var x = 1; } return [x, 'x' in o];",
            "[1 false]",
        ),
        (
            "var o = { x: undefined }; with (o) { var x = 1; } return [x, o.x];",
            "[undefined 1]",
        ),
        (
            "var r = []; with ({ y: 1 }) { r.push(() => y); { let y = 2; r.push(() => y); } } return r.map(f => f());",
            "[1 2]",
        ),
        (
            "with ([1, 2]) { return [length, typeof values, typeof join]; }",
            "[2 'undefined' 'function']",
        ),
        (
            "with ({ [Symbol.unscopables]: { a: true }, a: 1 }) { return typeof a; }",
            "'undefined'",
        ),
        (
            "var o = { p: 1 }; with (o) { return [delete p, 'p' in o, typeof p]; }",
            "[true false 'undefined']",
        ),
        ("with (null) { return 1; }", "throws TypeError"),
        (
            "var o = { get g() { return 3; }, set s(v) { this.t = v; } }; with (o) { s = g; g++; } return o.t;",
            "3",
        ),
        ("with ({ a: 1 }) with ({ b: 2 }) { return a + b; }", "3"),
        (
            "var o = { v: 1 }; with (o) { v += 2; v++; ({ v } = { v: v * 2 }); [v] = [v + 1]; for (v of [v, 10]); } return o.v;",
            "10",
        ),
        ("return eval('with ({ e: 5 }) e');", "5"),
    ]);
}

#[test]
fn functions_in_blocks() {
    assert_runs(&[
        ("{ function f() { return 1; } } return f();", "1"),
        (
            "var before = typeof f; if (true) { function f() {} } return [before, typeof f];",
            "['undefined' 'function']",
        ),
        ("if (true) function f() { return 2; } return f();", "2"),
        (
            "'use strict'; { function f() {} } return typeof f;",
            "'undefined'",
        ),
        ("let f = 1; { function f() {} } return f;", "1"),
        (
            "{ function f() { return 1; } function f() { return 2; } } return f();",
            "2",
        ),
        (
            "switch (1) { case 0: function s() { return 3; } } return typeof s;",
            "'undefined'",
        ),
        (
            "try { throw 1; } catch (f) { { function f() {} } } return typeof f;",
            "'function'",
        ),
        (
            "function g(a) { { function a() {} } return typeof a; } return g(1);",
            "'number'",
        ),
        ("a: function h() { return 4; } return h();", "4"),
    ]);
}

#[test]
fn old_web_features() {
    assert_runs(&[
        (
            "return [{ __proto__: null }.__proto__, ({}).__proto__ === Object.prototype, ({ __proto__: Array.prototype }) instanceof Array];",
            "[undefined true true]",
        ),
        (
            "var o = {}; o.__defineGetter__('x', () => 5); o.__defineSetter__('x', function (v) { this.y = v; }); o.x = 2; return [o.x, o.y, typeof o.__lookupGetter__('x'), o.__lookupGetter__('z')];",
            "[5 2 'function' undefined]",
        ),
        (
            "var o = {}; o.__proto__ = { k: 1 }; o.__proto__ = 5; return o.k;",
            "1",
        ),
        (
            "var n = 0; function f() { n++; } try { f() = 1; } catch (e) { return [n, e]; }",
            "[1 ReferenceError]",
        ),
        ("for (var i = 5 in {}); return i;", "5"),
    ]);
}
