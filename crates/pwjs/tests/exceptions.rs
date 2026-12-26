//! `throw`, `try`, error objects and stack traces.

use pwjs::{Error, ErrorKind, Runtime, Value};

fn eval(source: &str) -> Result<Value, Error> {
    Runtime::new().eval(source)
}

/// Checks each function body against what it returns, as a string.
#[track_caller]
fn assert_returns(cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        let actual = match eval(&format!("'' + (function () {{ {body} }})()")) {
            Ok(value) => value.to_string(),
            Err(err) => format!("uncaught {err}"),
        };
        assert_eq!(actual, *expected, "{body}");
    }
}

#[test]
fn catching() {
    assert_returns(&[
        ("try { throw 1 } catch (e) { return e + 1 }", "2"),
        ("try { return 1 } catch (e) { return 2 }", "1"),
        ("try { throw 1 } catch { return 'a' }", "a"),
        (
            "try { null.x } catch (e) { return e instanceof TypeError }",
            "true",
        ),
        (
            "try { missing } catch (e) { return e.name }",
            "ReferenceError",
        ),
        // From functions further down, and through native code.
        (
            "function f(n) { if (n) f(n - 1); else throw 'deep' } try { f(20) } catch (e) { return e }",
            "deep",
        ),
        (
            "try { [1, 2].map(x => { throw x }) } catch (e) { return e }",
            "1",
        ),
        (
            "try { '' + { toString() { throw 'a' } } } catch (e) { return e }",
            "a",
        ),
        (
            "try { ({ get x() { throw 'b' } }).x } catch (e) { return e }",
            "b",
        ),
        // The innermost handler counts, and throwing again goes further out.
        (
            "try { try { throw 1 } catch (e) { throw e + 1 } } catch (e) { return e }",
            "2",
        ),
        (
            "var s = ''; for (var i = 0; i < 3; i++) try { if (i == 1) throw i; s += i } catch (e) { s += 'x' } return s",
            "0x2",
        ),
        // The parameter is a variable of its own.
        (
            "var e = 1; try { throw 2 } catch (e) { e = 3 } return e",
            "1",
        ),
        (
            "try { throw 2 } catch (e) { var e = 3 } return e",
            "undefined",
        ),
        (
            "var f; try { throw 2 } catch (e) { f = () => e } return f()",
            "2",
        ),
        // Variables have their values from when it was thrown.
        (
            "var a = 1; try { a = 2; a = (() => { throw 0 })() } catch { return a }",
            "2",
        ),
        (
            "var a = 1; try { a = a + 1 + null.x } catch { return a }",
            "1",
        ),
        ("var a = 1; try { a = a && null.x } catch { return a }", "1"),
    ]);
}

#[test]
fn finally_blocks() {
    assert_returns(&[
        (
            "var s = 'a'; try { s += 'b' } finally { s += 'c' } return s",
            "abc",
        ),
        (
            "var s = ''; try { try { throw 1 } finally { s += 'f' } } catch (e) { return s + e }",
            "f1",
        ),
        (
            "var s = ''; try { throw 1 } catch (e) { s += e } finally { s += 'f' } return s",
            "1f",
        ),
        (
            "var s = ''; try { try { throw 1 } catch (e) { throw 2 } finally { s = 'f' } } catch (e) { return s + e }",
            "f2",
        ),
        // The value to return is settled before the block runs.
        ("var a = 1; try { return a } finally { a = 2 }", "1"),
        ("try { return 1 } finally { return 2 }", "2"),
        ("try { throw 1 } finally { return 2 }", "2"),
        (
            "var o = { n: 0 }; (() => { try { return } finally { o.n++ } })(); return o.n",
            "1",
        ),
        (
            "var s = ''; try { try { return s += 'a' } finally { s += 'b' } } finally { s += 'c'; return s }",
            "abc",
        ),
        // Leaving loops through one or several blocks.
        (
            "var s = ''; for (var i = 0; i < 4; i++) { try { if (i == 1) continue; if (i == 3) break; s += i } finally { s += 'f' } } return s",
            "0ff2ff",
        ),
        (
            "var s = ''; a: for (;;) { try { for (;;) { try { break a } finally { s += 1 } } } finally { s += 2 } } return s",
            "12",
        ),
        ("a: { try { return 1 } finally { break a } } return 2", "2"),
        (
            "for (var i = 0; ; i++) { try { throw i } catch (e) { if (e < 3) continue; return e } finally { if (i == 2) i = 5 } }",
            "6",
        ),
        (
            "var s = ''; for (var k in { a: 1, b: 1 }) { try { continue } finally { s += k } } return s",
            "ab",
        ),
    ]);
}

#[test]
fn completion_values() {
    for (source, expected) in [
        ("try { 1 } finally { 2 }", "1"),
        ("try { throw 1 } catch (e) { 2 } finally { 3 }", "2"),
        ("1; try { } catch { }", "undefined"),
        ("1; try { 2; throw 3 } catch { }", "undefined"),
        ("do { try { 1 } finally { 2; break } } while (0)", "2"),
        (
            "do { 1; try { 2 } finally { break } } while (0)",
            "undefined",
        ),
    ] {
        assert_eq!(eval(source).unwrap().to_string(), expected, "{source}");
    }
}

#[test]
fn error_objects() {
    assert_returns(&[
        ("return new Error('a').message + Error('b').message", "ab"),
        ("return new TypeError('a')", "TypeError: a"),
        (
            "return [new Error, new Error(''), new Error(undefined), new Error(1)].join()",
            "Error,Error,Error,Error: 1",
        ),
        (
            "return new Error().hasOwnProperty('message') + ',' + new Error('').hasOwnProperty('message')",
            "false,true",
        ),
        (
            "return new Error('a', { cause: 5 }).cause + ',' + ('cause' in new Error('a', {}))",
            "5,false",
        ),
        (
            "var e = new RangeError; return e instanceof RangeError && e instanceof Error && !(e instanceof TypeError)",
            "true",
        ),
        (
            "return Object.getPrototypeOf(TypeError) === Error && TypeError.prototype.constructor === TypeError",
            "true",
        ),
        (
            "return Object.prototype.toString.call(new Error)",
            "[object Error]",
        ),
        ("return Object.keys(new Error('a')).length", "0"),
        (
            "var e = new Error('a'); e.name = 'B'; e.message = ''; return e",
            "B",
        ),
        (
            "return Error.prototype.toString.call({ name: 'A', message: 'b' }) + Error.prototype.toString.call({})",
            "A: bError",
        ),
        // The way to extend it before there were classes.
        (
            "function MyError(m) { this.message = m }
             MyError.prototype = Object.create(Error.prototype, { name: { value: 'MyError' } });
             try { throw new MyError('x') } catch (e) { return e + (e instanceof Error) }",
            "MyError: xtrue",
        ),
    ]);
}

#[test]
fn engine_errors_are_objects() {
    assert_returns(&[
        (
            "try { undefined.x } catch (e) { return e }",
            "TypeError: cannot read `x` of undefined",
        ),
        (
            "const a = 1; try { a = 2 } catch (e) { return e.constructor === TypeError }",
            "true",
        ),
        (
            "try { [].length = -1 } catch (e) { return e.constructor === RangeError }",
            "true",
        ),
        (
            "try { { a; let a } } catch (e) { return e.constructor === ReferenceError }",
            "true",
        ),
    ]);
}

#[test]
fn stack_overflow_can_be_caught() {
    assert_returns(&[
        (
            "function f() { f() } try { f() } catch (e) { return e }",
            "RangeError: maximum call stack size exceeded",
        ),
        (
            "var o = { get a() { return this.a } }; try { o.a } catch (e) { return e.name }",
            "RangeError",
        ),
        (
            "var n = 0; function f() { try { f() } finally { n++ } } try { f() } catch { return n > 1000 }",
            "true",
        ),
        // More than once.
        (
            "function f() { f() } for (var i = 0; i < 5; i++) try { f() } catch { } return i",
            "5",
        ),
    ]);
}

#[test]
fn stack_traces() {
    let source = "function inner() {
  return new Error('oops');
}
const outer = () => inner();
function Thing() { this.e = outer() }
new Thing().e.stack";
    let expected = "Error: oops
    at inner (<script>:2:10)
    at outer (<script>:4:21)
    at new Thing (<script>:5:29)
    at <script>:6:1";
    assert_eq!(eval(source), Ok(Value::String(expected.into())));

    // Through native code, which has no entry of its own.
    let source = "[1].map(x => x.y.z)";
    let err = Runtime::new().eval_named(source, "a.js").unwrap_err();
    let expected = "TypeError: cannot read `z` of undefined\n    at a.js:1:18\n    at a.js:1:5";
    assert_eq!(err.stack.as_deref(), Some(expected));

    // It belongs to where the error was created, and is limited.
    assert_returns(&[
        (
            "function f() { return new Error('a') } var e = f(); try { throw e } catch (x) { return x.stack.indexOf('at f ') > 0 }",
            "true",
        ),
        (
            "function f(n) { return n ? f(n - 1) : new Error } var s = f(50).stack, n = 0; for (var i = 0; i < s.length; i++) if (s[i] == '\\n') n++; return n",
            "10",
        ),
        // Assigning creates a property like any other, unlike in V8.
        (
            "var e = new Error('a'); e.message = 'b'; e.stack = e.stack; return e.stack[7] + Object.keys(e).length",
            "a1",
        ),
        (
            "var o = {}; Error.captureStackTrace(o); return typeof o.stack",
            "string",
        ),
    ]);
}

#[test]
fn uncaught_errors_reach_the_host() {
    let err = eval("\nthrow new RangeError('bad')").unwrap_err();
    assert_eq!(err.kind, ErrorKind::RangeError);
    assert_eq!(
        (err.name.as_str(), err.message.as_str()),
        ("RangeError", "bad")
    );
    assert_eq!(err.position, Some((2, 7)));
    assert_eq!(err.to_string(), "RangeError: bad");

    let err = eval("function f() {\n throw 'text' } f()").unwrap_err();
    assert_eq!(
        (err.kind, err.position),
        (ErrorKind::Exception, Some((2, 2)))
    );
    assert_eq!(err.to_string(), "uncaught exception: text");
    assert_eq!(
        eval("throw { toString() { return 'x' } }")
            .unwrap_err()
            .message,
        "x"
    );
    assert_eq!(
        eval("throw { toString() { throw 1 } }")
            .unwrap_err()
            .message,
        "an object"
    );
    let err = eval("var e = new Error('a'); e.name = 'Custom'; throw e").unwrap_err();
    assert_eq!(
        (err.kind, err.to_string().as_str()),
        (ErrorKind::Error, "Custom: a")
    );

    // The runtime stays usable, also after errors in the middle of things.
    let mut runtime = Runtime::new();
    assert!(
        runtime
            .eval("[1].forEach(() => { [2].map(() => { throw 1 }) })")
            .is_err()
    );
    assert_eq!(
        runtime.eval("[1, 2].map(x => x * 2).join()"),
        Ok(Value::String("2,4".into()))
    );
}

#[test]
fn unsupported_features_cannot_be_caught() {
    let mut runtime = Runtime::new();
    runtime.define_test_functions();
    for source in [
        "try { unsupported() } catch (e) { 1 }",
        // `finally` must not swallow it either.
        "(() => { try { unsupported() } finally { return 1 } })()",
    ] {
        let err = runtime.eval(source).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Unsupported);
    }
}
