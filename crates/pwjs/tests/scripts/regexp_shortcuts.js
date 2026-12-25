const show = value => JSON.stringify(value, (key, v) => v === undefined ? 'undefined' : v);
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
