// The methods take a shortcut for regular expressions that no script has changed. An object
// of a subclass always goes the long way, so both have to agree.
class Slow extends RegExp {}
const patterns = ['', 'a', 'a*', 'a+?', '(a)(b)?', '(?:)|b', '^', '$', '\\b', 'b$', '^a', '(?=b)', '(?<=a)b?',
    '[^a]', '.', '\\ud83d', '😀', '(.)\\1', '(?<x>a)|b', 'zz', '\\s*,\\s*', '(a|ab)(c|bcd)?'];
const texts = ['', 'a', 'ab', 'aabbab', 'b\na\nb', '😀a😀😀', 'a , b,c ,, d', 'abcdabcabcd', '\ud83da'];
const templates = ['', '-', '[$&]', '<$1$2$3>', '$`|$\'', '$$x$', '$<x>', '$01$10'];
const show = value => JSON.stringify(value, (key, v) => v === undefined ? 'undefined' : v);
let count = 0, wrong = 0;
const same = (what, a, b) => {
    count++;
    if (a !== b && wrong++ < 10) print(what, a, b);
};
const state = regexp => [regexp.lastIndex, RegExp.lastMatch, RegExp.$1, RegExp.leftContext].join('|');
for (const source of patterns) for (const flags of ['', 'g', 'gm', 'gu', 'u', 'y', 'gy', 'gi']) {
    const both = [new RegExp(source, flags), new Slow(source, flags)];
    for (const text of texts) {
        const run = (what, f) => {
            const [a, b] = both.map(regexp => {
                regexp.lastIndex = 1;
                /q/.exec('q');
                return show(f(regexp)) + regexp.lastIndex;
            });
            same([source, flags, show(text), what].join(' '), a, b);
        };
        run('match', r => text.match(r));
        run('split', r => text.split(r));
        run('function', r => text.replace(r, (...args) => show(args)));
        for (const template of templates) run('replace ' + template, r => text.replace(r, template));
    }
}
print(count, wrong);

// Changes that scripts can see end the shortcut. V8 does not read `flags` here, unlike the spec
// says, so this is what Node prints apart from that.
const regexp = /a/g;
print('aba'.replace(regexp, 'x'), regexp.lastIndex, RegExp.lastMatch);
regexp.exec = () => null;
print('aba'.replace(regexp, 'x'), show('aba'.match(regexp)));
const log = [];
const { get } = Object.getOwnPropertyDescriptor(RegExp.prototype, 'flags');
Object.defineProperty(RegExp.prototype, 'flags', { configurable: true, get() { log.push('flags'); return get.call(this) } });
print('aba'.replace(/a/g, 'y'), log);
Object.defineProperty(RegExp.prototype, 'flags', { configurable: true, get });
const { exec } = RegExp.prototype;
RegExp.prototype.exec = function (text) { log.push('exec'); return exec.call(this, text) };
print('aba'.replace(/a/g, 'z'), log, show('aba'.split(/b/)));
RegExp.prototype.exec = exec;

// Sorting.
const numbers = [5, 1, -0, 0, 3.5, -7, Infinity, 1e10, -Infinity, 2];
print(show(numbers.slice().sort((a, b) => a - b)), show(numbers.slice().sort((a, b) => b - a)));
print(show([3, NaN, 1, 2].sort((a, b) => a - b).length), ['b', 'a'].sort((a, b) => a - b), ['10', 9, '8'].sort((a, b) => a - b));
let calls = 0;
print([1, 2, 3, 4, 5, 6, 7, 8].sort((a, b) => (calls++, a - b)), calls < 16);
const items = Array.from({ length: 100 }, (_, i) => ({ key: i % 7, i }));
print(items.sort((a, b) => a.key - b.key).every((x, i) => !i || items[i - 1].key < x.key || items[i - 1].i < x.i));
print([10, 9, 1, 'b', undefined, null, -1, , 'a'].sort().length, [10, 9, 1, 'b', undefined, null, -1, 'a'].sort());
print([0, -5, 2147483647, -2147483648, 1e15, 9007199254740993, 1e21, -1e15, 123456789012].map(String).join(' '));
