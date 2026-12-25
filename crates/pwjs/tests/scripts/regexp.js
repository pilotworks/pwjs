function show(v) { return JSON.stringify(v); }
print(show(/a(b)?(c)/g.exec('xacabc')), show('aBc'.match(/b/i)), show('a1b22'.match(/\d+/g)), 'x'.match(/y/g));
print('2020-01-02'.replace(/(\d+)-(\d+)-(\d+)/, '$3/$2/$1 $& $` $\' $$'), 'abc'.replace(/(?<x>b)/, '[$<x>]'));
print('aaa'.replace(/a/g, (m, i, s) => m + i + s.length), 'abc'.replaceAll(/[bc]/g, x => x.toUpperCase()));
print(show('a, b,c'.split(/,\s*/)), show('abc'.split(/(b)/)), show('abc'.split(/(?:)/)), show('💩a'.split(/(?:)/u)), show('a,b,c'.split(/,/, 2)));
print('hello'.search(/l/), /a\/b[/]/.source, new RegExp('/\n').source, String(new RegExp('')), /x/dgimsuy.flags);
var r = /a/y; r.lastIndex = 1; print(r.test('ba'), r.lastIndex, r.test('ba'), r.lastIndex);
print(show([...'a1b2'.matchAll(/([a-z])(\d)/g)].map(m => [m.index, ...m])));
var d = /(?<y>\d+)-(?<m>\d+)?/d.exec('on 2020-'); print(show(d.indices), show(d.indices.groups), show(d.groups), d.index);
print(/(?<=\$)\d+/.exec('cost $42')[0], /(?<!\$)\b\d+/.exec('$4 53')[0], /\p{Lu}+/u.exec('abÀÉc')[0], /[\p{L}--[a-z]]/v.exec('abC')[0]);
print(/^.$/.test('💩'), /^.$/u.test('💩'), /(?i:a)b/.test('Ab'), /(?i:a)b/.test('AB'), /\u{61}/u.test('a'), /(?:(?<a>x)|(?<a>y))/.exec('y').groups.a);
class R extends RegExp { exec(s) { const m = super.exec(s); if (m) m[0] = m[0].toUpperCase(); return m; } } print('abc'.replace(new R('b'), '<$&>'), new R('a') instanceof R);
for (const bad of ['(', '[b-a]', '*', '(?<a']) try { new RegExp(bad); print('no'); } catch (e) { print(e.name); }
try { new RegExp('a', 'gg'); } catch (e) { print(e.name); } print(RegExp.escape('a.b*c-é\n'), RegExp(/a/g) + '', RegExp('b', 'g').global, Object.prototype.toString.call(/a/));
print(show(Object.getOwnPropertyNames(/a/)), RegExp.prototype.source, RegExp.prototype.flags, RegExp.prototype.global, /[^]/.test('\n'), show(/(a)|(b)/.exec('b')));
var big = 'x'.repeat(2000); var t = 0, y = /[0-9]+/y; for (var i = 0; i < 300; i++) { y.lastIndex = i; if (y.test(big)) t++; } print(t);
print(show('aXbxc'.split(/x/i)), 'aaa'.lastIndexOf('a'), show('test'.match(/(?:)/g)), show('ab'.match(/(?<q>z)?/).groups));
