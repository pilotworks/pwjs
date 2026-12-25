//! Templates, and the methods of strings, numbers and arrays that make text or copies.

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
fn templates() {
    assert_runs(&[
        ("return `a${1}b${'c'}d`;", "'a1bcd'"),
        ("return ``;", "''"),
        (
            "return `${[1, 2]} ${{}} ${null}`;",
            "'1,2 [object Object] null'",
        ),
        (
            "var log = []; `${{ toString() { log.push(1); return 'x'; } }}${log.push(2)}`; return log;",
            "[1 2]",
        ),
        ("return `${Symbol()}`;", "throws TypeError"),
        (
            "var o = { toString() { return 's'; }, valueOf() { return 'v'; } }; return [`${o}`, '' + o];",
            "['s' 'v']",
        ),
        (
            r#"return `\u{1F600}\x41\n${`in${1 + 1}er`}`;"#,
            "'<d83d><de00>A<a>in2er'",
        ),
        (
            r#"function f(s, ...v) { return [s, s.raw, v]; } return f`a\n${1}b${2}`;"#,
            r#"[['a<a>' 'b' ''] ['a\n' 'b' ''] [1 2]]"#,
        ),
        (
            r#"function f(s) { return [s[0], s.raw[0]]; } return f`\u{zz}\xg`;"#,
            r#"[undefined '\u{zz}\xg']"#,
        ),
        (
            "function f(s) { return s; } function g() { return f`x`; } return [g() === g(), f`x` === f`x`, Object.isFrozen(g()), Object.isFrozen(g().raw)];",
            "[true false true true]",
        ),
        (
            "var o = { x: 3, t(s) { return this.x + s[0]; } }; return [o.t`a`, o['t']`b`, (o.t)`c`];",
            "['3a' '3b' '3c']",
        ),
        (
            "function f(s) { return function (t) { return s[0] + t[0]; }; } return f`a``b`;",
            "'ab'",
        ),
        (
            "new (function () { return function () { this.k = 1; }; }`x`)().k",
            "undefined",
        ),
        (r#"return String.raw`a\n${1}\u`;"#, r#"'a\n1\u'"#),
        ("let a = 1; return `${a = 2}${a}`;", "'22'"),
        (r#"return `$${1}$ {} \` \${}`;"#, "'$1$ {} ` ${}'"),
        ("return `${(() => { throw 5; })()}`;", "throws 5"),
    ]);
}

#[test]
fn string_parts() {
    assert_runs(&[
        (
            r#"return ['abc'.at(-1), 'abc'.at(3), 'abc'.charAt(1), 'abc'.charAt(9), 'abc'.charCodeAt(1), 'a'.charCodeAt(1), '\u{1F600}'.codePointAt(0), '\u{1F600}'.codePointAt(1), 'a'.codePointAt(2)];"#,
            "['c' undefined 'b' '' 98 NaN 128512 56832 undefined]",
        ),
        (
            "return ['abcdef'.slice(1, -1), 'abcdef'.slice(-3), 'abcdef'.slice(4, 2), 'abcdef'.substring(4, 2), 'abcdef'.substring(NaN, 3), 'abcdef'.substr(-3, 2), 'abcdef'.substr(2)];",
            "['bcde' 'def' '' 'cd' 'abc' 'de' 'cdef']",
        ),
        (
            r#"return ['  a b \n'.trim(), '\u3000\uFEFFa '.trimStart(), ' a\u2029'.trimEnd(), '   '.trim()];"#,
            "['a b' 'a ' ' a' '']",
        ),
        (
            "return ['a'.padStart(5, 'xy'), 'a'.padEnd(4), 'abc'.padStart(2), 'a'.padEnd(5, ''), 'ab'.repeat(3), 'ab'.repeat(0), ''.repeat(1e9)];",
            "['xyxya' 'a   ' 'abc' 'a' 'ababab' '' '']",
        ),
        ("return 'a'.repeat(-1);", "throws RangeError"),
        ("return 'a'.repeat(2 ** 30);", "throws RangeError"),
        (
            "return ['a,b,c'.split(','), 'abc'.split(''), 'abc'.split(), ''.split(''), ''.split(','), 'a,b,c'.split(',', 2), 'a--b'.split('--'), 'aXbX'.split('X')];",
            "[['a' 'b' 'c'] ['a' 'b' 'c'] ['abc'] [] [''] ['a' 'b'] ['a' 'b'] ['a' 'b' '']]",
        ),
        ("return 'a'.concat(1, null, [2]);", "'a1null2'"),
        (
            "return String.prototype.trim.call(null);",
            "throws TypeError",
        ),
        (
            r#"return ['x'.link('a"b'), 'x'.bold(), 'x'.fontcolor(3)];"#,
            r#"['<a href="a&quot;b">x</a>' '<b>x</b>' '<font color="3">x</font>']"#,
        ),
    ]);
}

#[test]
fn string_search() {
    assert_runs(&[
        (
            "return ['abcabc'.indexOf('c'), 'abcabc'.indexOf('c', 3), 'abc'.indexOf(''), 'abc'.indexOf('', 9), 'abcabc'.lastIndexOf('b'), 'abcabc'.lastIndexOf('b', 3), 'abc'.lastIndexOf(''), 'a'.lastIndexOf('ab'), 'aaa'.lastIndexOf('a', -5)];",
            "[2 5 0 3 4 1 3 -1 0]",
        ),
        (
            "return ['abc'.includes('bc'), 'abc'.includes('a', 1), 'abc'.startsWith('b', 1), 'abc'.endsWith('b', 2), 'abc'.startsWith(''), 'undefined'.includes()];",
            "[true false true true true true]",
        ),
        (
            r#"return ['aXbX'.replace('X', '[$&$`$\'$$$1]'), 'aXbX'.replaceAll('X', (m, i, s) => m + i + s.length), 'abc'.replace('', '-'), 'abc'.replaceAll('', '-'), 'abc'.replace('z', 'y'), 'aa'.replaceAll('a', '$0')];"#,
            "['a[XabX$$1]bX' 'aX14bX34' '-abc' '-a-b-c-' 'abc' '$0$0']",
        ),
        (
            "'x'.replace({ [Symbol.replace](s, r) { return [this === undefined, s, r].join(); } }, 7)",
            "undefined",
        ),
        (
            "'x'.split({ [Symbol.split]: null, toString() { return 'x'; } })",
            "undefined",
        ),
    ]);
}

#[test]
fn string_conversion() {
    assert_runs(&[
        (
            r#"return ['ΑΣ'.toLowerCase(), 'ß'.toUpperCase(), 'İ'.toLowerCase().length, '\uD800aB'.toUpperCase(), 'ŉ'.toUpperCase()];"#,
            "['<3b1><3c2>' 'SS' 2 '<d800>AB' '<2bc>N']",
        ),
        (
            r#"return ['\u0041\u030A'.normalize() === '\u00C5', '\uFB01'.normalize('NFKC'), '\u00C5'.normalize('NFD').length, 'a'.normalize(undefined)];"#,
            "[true 'fi' 2 'a']",
        ),
        ("return 'a'.normalize('x');", "throws RangeError"),
        (
            r#"return ['a'.localeCompare('b'), 'b'.localeCompare('a'), 'a'.localeCompare('a'), 'a'.localeCompare('B'), 'a'.localeCompare('A'), 'é'.localeCompare('f'), 'e'.localeCompare('é'), '\u0041\u030A'.localeCompare('\u00C5')];"#,
            "[-1 1 0 -1 -1 -1 -1 0]",
        ),
        (
            r#"return ['ab'.isWellFormed(), 'a\uD800'.isWellFormed(), 'a\uD800b'.toWellFormed(), String.fromCodePoint(97, 0x1F600, 0xD800)];"#,
            "[true false 'a<fffd>b' 'a<d83d><de00><d800>']",
        ),
        ("return String.fromCodePoint(1.5);", "throws RangeError"),
    ]);
}

#[test]
fn numbers_to_text() {
    assert_runs(&[
        (
            "return [(1.005).toFixed(2), (0.5).toFixed(0), (2.5).toFixed(0), (1.45).toFixed(1), (-1.5).toFixed(0), (1e21).toFixed(2), (0.000001).toFixed(7), (123.456).toFixed(), (-0).toFixed(2), (-0.0000001).toFixed(2), (1.25).toFixed(1), (8.345).toFixed(2), (0).toFixed(3), (1e20).toFixed(2), (99.995).toFixed(2), (9.5).toFixed(0)];",
            "['1.00' '1' '3' '1.4' '-2' '1e+21' '0.0000010' '123' '0.00' '-0.00' '1.3' '8.35' '0.000' '100000000000000000000.00' '100.00' '10']",
        ),
        ("return (1).toFixed(101);", "throws RangeError"),
        (
            "return [(123456).toExponential(2), (0.00015).toExponential(), (0).toExponential(), (0).toExponential(2), (25).toExponential(0), (12345).toExponential(3), (NaN).toExponential(200), (-1.5e-9).toExponential(3), (9.99).toExponential(1)];",
            "['1.23e+5' '1.5e-4' '0e+0' '0.00e+0' '3e+1' '1.235e+4' 'NaN' '-1.500e-9' '1.0e+1']",
        ),
        (
            "return [(123.456).toPrecision(4), (0.000001).toPrecision(2), (1e-7).toPrecision(2), (123456).toPrecision(2), (1.25).toPrecision(2), (1.35).toPrecision(2), (0).toPrecision(3), (1e21).toPrecision(3), (99.99).toPrecision(3), (5e-324).toPrecision(20), (123).toPrecision()];",
            "['123.5' '0.0000010' '1.0e-7' '1.2e+5' '1.3' '1.4' '0.00' '1.00e+21' '100' '4.9406564584124654418e-324' '123']",
        ),
        ("return (1).toPrecision(0);", "throws RangeError"),
        (
            "return [(255).toString(16), (-255).toString(2), (0.5).toString(2), (0.1).toString(3), (1e21).toString(36), (3.14159).toString(8), (NaN).toString(2), (2 ** 60).toString(7), (1 / 3).toString(2), (123.456).toString(36), (1e-7).toString(16), (-0).toString(2), (0.000001).toString(36), (1e300).toString(36)];",
            "['ff' '-11111111' '0.1' '0.0022002200220022002200220022002201' '5v1j4f4ds7c000' '3.11037476006703156' 'NaN' '2031000661631341064200' '0.010101010101010101010101010101010101010101010101010101' '3f.gez4w97ry' '0.000001ad7f29abcaf48' '0' '0.0001ogs5wo29m8' 'fhgyjdfcg7s00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000']",
        ),
        (
            "return [(1234567.891).toLocaleString(), (1234.5678).toLocaleString(), (-999).toLocaleString(), (0).toLocaleString(), [1234, 5].toLocaleString()];",
            "['1,234,567.891' '1,234.568' '-999' '0' '1,234,5']",
        ),
    ]);
}

#[test]
fn array_methods() {
    assert_runs(&[
        (
            "return [[1, [2, [3, [4]]]].flat(), [1, [2, [3, [4]]]].flat(Infinity), [1, , [2, , 3]].flat(), [[1], [2]].flat(0), [1, 2].flatMap(x => [x, [x * 2]]), [3, 1, 2].toSorted(), [3, 1, 2].toSorted((a, b) => b - a), [1, , 3].toReversed(), [1, 2, 3, 4].toSpliced(1, 2, 'a', 'b', 'c'), [1, 2, 3].with(-1, 9)];",
            "[[1 2 [3 [4]]] [1 2 3 4] [1 2 3] [[1] [2]] [1 [2] 2 [4]] [1 2 3] [3 2 1] [3 undefined 1] [1 'a' 'b' 'c' 4] [1 2 9]]",
        ),
        ("return [1].with(1, 2);", "throws RangeError"),
        (
            "return [[1, 2, 3, 4, 5].copyWithin(0, 3), [1, 2, 3, 4, 5].copyWithin(1, 0, 3), [1, 2, 3, 4, 5].copyWithin(-2, -4, -3), [1, , 3].copyWithin(0, 1)];",
            "[[4 5 3 4 5] [1 1 2 3 5] [1 2 3 2 5] [undefined 3 3]]",
        ),
        (
            "var g = Object.groupBy([1, 2, 3], x => x % 2 ? 'odd' : 'even'); return [g, Object.getPrototypeOf(g)];",
            "[{odd:[1 3] even:[2]} null]",
        ),
        (
            "var a = [3, undefined, 1, , 2]; a.sort(); return [a.length, 4 in a, a.slice(0, 4), [undefined, 3, , 1].toSorted()];",
            "[5 false [1 2 3 undefined] [1 3 undefined undefined]]",
        ),
        ("var a = []; a[0] = a; return a.flat(3).length;", "1"),
    ]);
}

#[test]
fn uri_functions() {
    assert_runs(&[
        (
            r#"return [encodeURIComponent('a b&ü\u{1F600}/'), encodeURI('a b&ü/?#'), decodeURIComponent('%F0%9F%98%80%2F'), decodeURI('%2F%20'), escape('ü \u0100+'), unescape('%u0100%FC%zz')];"#,
            "['a%20b%26%C3%BC%F0%9F%98%80%2F' 'a%20b&%C3%BC/?#' '<d83d><de00>/' '%2F ' '%FC%20%u0100+' '<100><fc>%zz']",
        ),
        ("return decodeURIComponent('%C0%80');", "throws URIError"),
        (r#"return encodeURIComponent('\uD800');"#, "throws URIError"),
    ]);
}
