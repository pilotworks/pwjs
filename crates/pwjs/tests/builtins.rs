//! BigInt, maps and sets, JSON, dates and the iterator helpers.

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
fn bigint() {
    assert_runs(&[
        (
            "return [1n + 2n, 7n / 2n, -7n / 2n, -7n % 3n, 2n ** 100n, 5n << 70n, -5n >> 1n, -1n >> 100n, 6n & 3n, -6n | 3n, 5n ^ -1n, ~5n, -(-3n), 0x1Fn, 1_000n];",
            "[3n 3n -3n -1n 1267650600228229401496703205376n 5902958103587056517120n -3n -1n 2n -5n -6n -6n 3n 31n 1000n]",
        ),
        (
            "return [1n < 2, 2 > 1n, 1n == 1, 1n === 1, 1n == '1', 1n == 'x', 2n > '1', 1n < NaN, 1n < 1.5, 10n ** 30n > 1e29, 0n == '', 1n == true, null >= 0n];",
            "[true true true false true false true false true true true true true]",
        ),
        (
            "return [typeof 1n, typeof Object(1n), !0n, 0n || 'z', `${5n}`, 1n + 'a', String(10n), (255n).toString(16), (-255n).toString(2), [1n, 2n].join()];",
            "['bigint' 'object' true 'z' '5' '1a' '10' 'ff' '-11111111' '1,2']",
        ),
        ("return 1n + 1;", "throws TypeError"),
        ("return +1n;", "throws TypeError"),
        ("return 1n >>> 0n;", "throws TypeError"),
        ("return 1n / 0n;", "throws RangeError"),
        ("return 2n ** -1n;", "throws RangeError"),
        ("var x = 5n; x++; ++x; x += 2n; x--; return x;", "8n"),
        (
            "return [BigInt(10), BigInt('0x10'), BigInt(' 12 '), BigInt(true), BigInt(2 ** 60), BigInt(-1e21), BigInt('')];",
            "[10n 16n 12n 1n 1152921504606846976n -1000000000000000000000n 0n]",
        ),
        ("return BigInt(1.5);", "throws RangeError"),
        ("return BigInt('1x');", "throws SyntaxError"),
        ("return BigInt(undefined);", "throws TypeError"),
        ("return new BigInt(1);", "throws TypeError"),
        (
            "return [Number(2n ** 64n + 1n), Number(-(2n ** 1024n)), Number(9007199254740993n), Number(9007199254740995n), parseInt('12n'), Math.max(1, Number(3n))];",
            "[18446744073709552000 -Infinity 9007199254740992 9007199254740996 12 3]",
        ),
        (
            "return [BigInt.asIntN(8, 255n), BigInt.asIntN(8, 127n), BigInt.asUintN(8, -1n), BigInt.asIntN(0, 5n), BigInt.asUintN(64, -1n), BigInt.asIntN(64, 2n ** 63n)];",
            "[-1n 127n 255n 0n 18446744073709551615n -9223372036854775808n]",
        ),
        ("return ({ 1n: 'a', [2n]: 'b' });", "{1:'a' 2:'b'}"),
        (
            "return [[3n, 1, 2n].sort(), [1n].includes(1n), [1n].indexOf(1), Object.is(1n, 1n), new Set([1n, 1n, 1]).size, (1234567n).toLocaleString()];",
            "[[1 2n 3n] true -1 true 2 '1,234,567']",
        ),
    ]);
}

#[test]
fn map_and_set() {
    assert_runs(&[
        (
            "var m = new Map([[1, 'a'], [NaN, 'n'], [-0, 'z']]); return [m.size, m.get(NaN), m.get(0), Object.is([...m.keys()][2], 0), m.has(2), m.delete(1), m.size, [...m]];",
            "[3 'n' 'z' true false true 2 [[NaN 'n'] [0 'z']]]",
        ),
        (
            "var m = new Map([[1, 1], [2, 2], [3, 3]]), r = []; for (var [k] of m) { r.push(k); if (k === 1) { m.delete(1); m.delete(2); m.set(4, 4); } } return r;",
            "[1 3 4]",
        ),
        (
            "var s = new Set([1, 2, 3]), r = []; s.forEach(v => { r.push(v); if (r.length < 6) { s.delete(v); s.add(v); } }); return r;",
            "[1 2 3 1 2 3 1 2]",
        ),
        (
            "var s = new Set([1]), r = []; for (var v of s) { r.push(v); if (v === 1) { s.clear(); s.add(5); } } return r;",
            "[1 5]",
        ),
        (
            "var s = new Set(); for (var i = 0; i < 500; i++) s.add(i); var it = s.values(); for (var i = 0; i < 400; i++) it.next(); for (var i = 0; i < 390; i++) s.delete(i); return [it.next().value, s.size, [...s].length];",
            "[400 110 110]",
        ),
        (
            "return ['x' in new Map(), String(new Map()), String(new Set().values()), new Map()[Symbol.iterator] === Map.prototype.entries, Set.prototype.keys === Set.prototype.values, Map.length, Map.name];",
            "[false '[object Map]' '[object Set Iterator]' true true 0 'Map']",
        ),
        ("return Map();", "throws TypeError"),
        ("return new Map([1]);", "throws TypeError"),
        (
            "return Map.prototype.get.call(new Set(), 1);",
            "throws TypeError",
        ),
        (
            "var it = new Set([1]).values(); return [it.next(), it.next(), it.next()];",
            "[{value:1 done:false} {value:undefined done:true} {value:undefined done:true}]",
        ),
        (
            "class M extends Map { get(k) { return super.get(k) + 1; } } var m = new M([[1, 1]]); return [m.get(1), m instanceof M];",
            "[2 true]",
        ),
        (
            "var a = new Set([1, 2, 3]), b = new Set([3, 4]); return [[...a.union(b)], [...a.intersection(b)], [...a.difference(b)], [...a.symmetricDifference(b)], a.isSubsetOf(b), new Set([3]).isSubsetOf(a), a.isSupersetOf(new Set([1])), a.isDisjointFrom(new Set([9]))];",
            "[[1 2 3 4] [3] [1 2] [1 2 4] false true true true]",
        ),
        (
            "return [...Map.groupBy([1, 2, 3], x => x % 2)];",
            "[[1 [1 3]] [0 [2]]]",
        ),
        (
            "var k = {}, w = new WeakMap([[k, 1]]); return [w.get(k), w.has({}), w.delete(k), w.has(k), w.get(1)];",
            "[1 false true false undefined]",
        ),
        ("return new WeakMap().set(1, 1);", "throws TypeError"),
        ("return new WeakSet().add('a');", "throws TypeError"),
        (
            "var s = Symbol(), w = new WeakSet([s]); return w.has(s);",
            "true",
        ),
    ]);
}

#[test]
fn json() {
    assert_runs(&[
        (
            r#"return JSON.parse(' {"a":[1,-2.5e3,true,null,"\\u0041\\n\\ud83d"],"b":{}} ');"#,
            "{a:[1 -2500 true null 'A<a><d83d>'] b:{}}",
        ),
        (
            r#"return JSON.parse('{"a":1,"a":2,"__proto__":3}');"#,
            "{a:2 __proto__:3}",
        ),
        ("return JSON.parse('[1,]');", "throws SyntaxError"),
        ("return JSON.parse('01');", "throws SyntaxError"),
        (r#"return JSON.parse('"\t"');"#, "throws SyntaxError"),
        ("return JSON.parse('');", "throws SyntaxError"),
        (
            r#"JSON.parse('[1,2,{"a":3}]', function (k, v) { return typeof v == 'number' ? v * 2 : v; })"#,
            "undefined",
        ),
        (
            r#"return JSON.parse('{"a":1,"b":2}', (k, v) => k === 'a' ? undefined : v);"#,
            "{b:2}",
        ),
        (
            r#"var r = []; JSON.parse('{"a":1.0,"b":[2e0,"x"]}', (k, v, c) => { r.push(k, c.source); return v; }); return r;"#,
            r#"['a' '1.0' '0' '2e0' '1' '"x"' 'b' undefined '' undefined]"#,
        ),
        (
            r#"JSON.stringify({ a: [1, 'x\u2028"\n\ud800', null, undefined, () => 1, NaN, -0], b: undefined, c: Symbol(), d: { toJSON(k) { return 'j' + k; } }, e: new Date(0), f: Object(1), g: Object('s'), h: new Map([[1, 2]]) })"#,
            "undefined",
        ),
        (
            "return [JSON.stringify(undefined), JSON.stringify(() => 1), JSON.stringify('a'), JSON.stringify(null), JSON.stringify([]), JSON.stringify({}), JSON.stringify([[]], null, 2), JSON.stringify({ a: {} }, null, '--')];",
            r#"[undefined undefined '"a"' 'null' '[]' '{}' '[<a>  []<a>]' '{<a>--"a": {}<a>}']"#,
        ),
        (
            "return JSON.stringify({ a: 1, b: [1, { c: 2 }] }, null, 2);",
            r#"'{<a>  "a": 1,<a>  "b": [<a>    1,<a>    {<a>      "c": 2<a>    }<a>  ]<a>}'"#,
        ),
        (
            "return JSON.stringify({ a: 1, b: 2, 3: 4, c: { a: 5, d: 6 } }, ['a', 3, 'c', 'a']);",
            r#"'{"a":1,"3":4,"c":{"a":5}}'"#,
        ),
        (
            "return JSON.stringify({ a: 1, b: 'x' }, (k, v) => typeof v == 'number' ? v + 1 : v, 20);",
            r#"'{<a>          "a": 2,<a>          "b": "x"<a>}'"#,
        ),
        (
            "var a = {}; a.a = a; return JSON.stringify(a);",
            "throws TypeError",
        ),
        ("return JSON.stringify(1n);", "throws TypeError"),
        (
            "return JSON.stringify({ x: JSON.rawJSON('12345678901234567890'), y: JSON.isRawJSON({}) });",
            r#"'{"x":12345678901234567890,"y":false}'"#,
        ),
        ("return JSON.rawJSON('{}');", "throws SyntaxError"),
    ]);
}

#[test]
fn date() {
    assert_runs(&[
        (
            "var d = new Date(Date.UTC(2020, 1, 29, 12, 30, 15, 500)); return [d.toISOString(), d.getTime(), d.toJSON(), d.toUTCString(), d.getUTCDay(), d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate(), d.getUTCHours()];",
            "['2020-02-29T12:30:15.500Z' 1582979415500 '2020-02-29T12:30:15.500Z' 'Sat, 29 Feb 2020 12:30:15 GMT' 6 2020 1 29 12]",
        ),
        (
            "return [Date.UTC(99), Date.UTC(2020, 12), Date.UTC(2020, 0, 0), Date.UTC(NaN), Date.UTC(275760, 8, 13), Date.UTC(275760, 8, 13, 0, 0, 0, 1), Date.UTC(-1, 0)];",
            "[915148800000 1609459200000 1577750400000 NaN 8640000000000000 NaN -62198755200000]",
        ),
        (
            "return [Date.parse('2020-01-01'), Date.parse('2020-01-01T00:00:00Z'), Date.parse('2020-01-01T00:00:00.123+05:30'), Date.parse('Wed, 01 Jan 2020 00:00:00 GMT'), Date.parse('+010000-01-01T00:00:00Z'), Date.parse('2020-13-01'), Date.parse('x'), Date.parse('Jan 2 2020 03:04:05 GMT+0200')];",
            "[1577836800000 1577836800000 1577817000123 1577836800000 253402300800000 NaN NaN 1577927045000]",
        ),
        ("return new Date(NaN).toISOString();", "throws RangeError"),
        (
            "return [String(new Date(NaN)), new Date(NaN).getDate(), new Date(NaN).toJSON(), new Date(8.64e15 + 1).getTime()];",
            "['Invalid Date' NaN null NaN]",
        ),
        (
            "var d = new Date(2020, 0, 31, 10); d.setMonth(1); return [d.getMonth(), d.getDate(), d.getHours(), d.setHours(25, 1), d.getDate()].slice(0, 3);",
            "[2 2 10]",
        ),
        (
            "var d = new Date(2021, 5, 15, 1, 2, 3, 4); return [d.getFullYear(), d.getMonth(), d.getDate(), d.getHours(), d.getMinutes(), d.getSeconds(), d.getMilliseconds(), d.getDay(), d.toDateString(), d.toLocaleDateString(), new Date(d).getTime() === +d, new Date(d.toString()).getSeconds()];",
            "[2021 5 15 1 2 3 4 2 'Tue Jun 15 2021' '6/15/2021' true 3]",
        ),
        (
            "var d = new Date(0); d.setUTCFullYear(2024, 1, 29); d.setUTCHours(23, 59, 59, 999); d.setUTCSeconds(61); return [d.toISOString(), d.setUTCDate(NaN), d.setUTCMonth(1), d.setUTCFullYear(2000)];",
            "['2024-03-01T00:00:01.999Z' NaN NaN 946684800000]",
        ),
        (
            "return [typeof Date(), new Date(2020, 0) - new Date(2019, 0), new Date(5) + 1 === new Date(5).toString() + 1, `${new Date(-62198755200000).toISOString()}`, Date.length, new Date(1e81).getTime()];",
            "['string' 31536000000 true '-000001-01-01T00:00:00.000Z' 7 NaN]",
        ),
        (
            "return Date.prototype.getTime.call({});",
            "throws TypeError",
        ),
    ]);
}

#[test]
fn iterator_helpers() {
    assert_runs(&[
        (
            "return [[1, 2, 3].values().map(x => x * 2).toArray(), [1, 2, 3, 4].values().filter(x => x % 2).toArray(), [1, 2, 3].values().take(2).toArray(), [1, 2, 3].values().drop(2).toArray(), [1, 2].values().flatMap(x => [x, x]).toArray()];",
            "[[2 4 6] [1 3] [1 2] [3] [1 1 2 2]]",
        ),
        (
            "return [[1, 2].values().reduce((a, b) => a + b), [1].values().some(x => x > 0), [1].values().every(x => x > 1), [1, 5].values().find(x => x > 1), [1].values().forEach(x => x)];",
            "[3 true false 5 undefined]",
        ),
        (
            "return [].values().reduce((a, b) => a);",
            "throws TypeError",
        ),
        ("return [].values().take(-1);", "throws RangeError"),
        (
            "var log = []; var it = { next() { log.push('n'); return { value: 1, done: false }; }, return() { log.push('r'); return {}; }, __proto__: Iterator.prototype }; it.take(1).toArray(); var m = it.map(x => { throw 1; }); try { m.next(); } catch (e) { log.push(e); } return log;",
            "['n' 'r' 'n' 'r' 1]",
        ),
        (
            "var i = Iterator.from({ next() { return { done: true }; } }); return [i instanceof Iterator, i.toArray(), String([].values().map(x => x)), Iterator.from('ab').toArray()];",
            "[true [] '[object Iterator Helper]' ['a' 'b']]",
        ),
        ("return Iterator();", "throws TypeError"),
        ("return new Iterator();", "throws TypeError"),
        (
            "class I extends Iterator {} return new I() instanceof Iterator;",
            "true",
        ),
        (
            "var h = [1, 2, 3].values().map(x => x); h.next(); return [h.return(), h.next()];",
            "[{value:undefined done:true} {value:undefined done:true}]",
        ),
    ]);
}
