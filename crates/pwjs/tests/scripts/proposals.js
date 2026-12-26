// What the tests of test262 for proposals cover, in a form that also runs with a collection at
// every allocation. Worked out by hand.
const log = value => print(JSON.stringify(value));
const attempt = f => {
    try {
        return f();
    } catch (error) {
        return error.name;
    }
};

// Iterators.
function* count(n) {
    try {
        for (let i = 1; i <= n; i++) yield i;
    } finally {
        print('closed', n);
    }
}
log(Iterator.zip([count(3), ['a', 'b']]).toArray());
log(Iterator.zip([[1], [2, 3]], { mode: 'longest', padding: [0, 9] }).toArray());
log(attempt(() => Iterator.zip([[1], [2, 3]], { mode: 'strict' }).toArray()));
log(Iterator.zipKeyed({ x: [1, 2], y: count(5) }).toArray());
log(count(5).chunks(2).toArray());
log(count(4).windows(3).toArray());
log([1, 2].values().windows(3, 'allow-partial').toArray());
log([count(5).includes(3), count(3).includes(1, 1), [1, null, 'x'].values().join('-')]);

// Buffers that do not change.
const buffer = new Uint8Array([1, 2, 3, 4]).buffer.sliceToImmutable(1, 3);
const bytes = new Uint8Array(buffer);
log([buffer.immutable, [...bytes], Reflect.set(bytes, 0, 9), attempt(() => bytes.fill(0)),
    attempt(() => { 'use strict'; bytes[0] = 5; }), attempt(() => buffer.transfer())]);
for (let i = 0; i < 300; i++) bytes[0] = i;
log([bytes[0], new Uint8Array(8).buffer.transferToImmutable(4).byteLength]);

// Realms that only share functions and primitive values.
const realm = new ShadowRealm();
const add = realm.evaluate('globalThis.n = 40; (a, f) => f(a + n)');
log([add(1, x => x + 1), attempt(() => add({})), attempt(() => realm.evaluate('({})')),
    attempt(() => realm.evaluate('(')), attempt(() => realm.evaluate('throw new RangeError()')),
    realm.evaluate('n'), typeof n, add.name, add.length]);

// Errors, patterns, and old properties of functions.
const error = new Error('one');
log([Object.hasOwn(error, 'stack'), error.stack.split('\n')[0]]);
error.stack = 'mine';
log([error.stack, attempt(() => { error.stack = 1; return error.stack; })]);
log([/\Ab/mu.test('a\nb'), /a\z/mu.test('a\nb'), /b\Z/u.test('a\nb\r\n')]);
function inner() { return [inner.caller === outer, inner.arguments.length, inner.arguments[1]]; }
function outer() { return inner('a', { b: 1 }); }
log([outer(), inner.caller, attempt(() => (() => 1).caller)]);

// The keys of a weak map lead to each other in a long chain.
const map = new WeakMap();
const first = {};
for (let key = first, i = 0; i < 200; i++) map.set(key, key = { i });
let length = 0;
for (let key = first; key; key = map.get(key)) length++;
log(length);

Promise.allKeyed({ a: 1, b: Promise.resolve([2]) }).then(log);
Promise.allSettledKeyed({ a: 1, b: Promise.reject('no') }).then(log);
