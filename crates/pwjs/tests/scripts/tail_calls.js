// Tail calls in strict code do not use up the stack. Node does not have them, so this is worked
// out by hand.
'use strict';
// The stack has room for less than 44,000 calls.
const N = 60000;
// With this many variables, it is for less than 520. So the tests that allocate need fewer calls,
// which matters if the GC runs each time.
const WIDE = 800;
const pad = 'let ' + Array.from({ length: 1000 }, (_, i) => `p${i} = n`).join() + ';';
const wide = source => Function('"use strict"; return ' + source.replace('PAD', pad))();
const overflows = f => {
    try {
        f();
        return 'no overflow';
    } catch (error) {
        return error.name;
    }
};

function sum(n, total) {
    return n === 0 ? total : sum(n - 1, total + n);
}
print(sum(N, 0));

const isEven = n => n === 0 || isOdd(n - 1);
const isOdd = n => n !== 0 && isEven(n - 1);
print(isEven(N), isOdd(N));

// Methods, spread, a varying number of arguments and of registers.
const counter = wide(`{
    count: 0,
    run(n, ...rest) {
        PAD
        this.count += rest.length;
        if (n === 0) return [this.count, arguments.length];
        if (n % 3 === 0) return this.run(...[n - 1, 1, 2, 3]);
        return n % 3 === 1 ? this.run(n - 1, n) : this.other(n, n, n);
    },
    other(n) {
        return this.run(n - 1);
    },
}`);
print(counter.run(WIDE));

// The result goes to the right place, below frames that stay.
const deep = (n, f) => n === 0 ? f() : 1 + deep(n - 1, f);
print(deep(5000, () => sum(N, 0)) - sum(N, 0));
print([1, 2, 3].map(n => sum(N + n, 0) - sum(N, 0) - n * N));

// These have something left to do.
print(overflows(function f() { return 1 + f(); }));
print(overflows(function f() { try { return f(); } catch (error) { throw error; } }));
print(overflows(wide(`function f(n) { PAD for (const x of [1]) return f(); }`)));
print(overflows(wide(`function f(n) { PAD return new f(); }`)));
print(overflows(Function('return (function f(n) { return n && f(n - 1); })(' + N + ')')));

// Handlers around the first call still work, and `catch` and `finally` have tail calls.
function fail(n) {
    if (n === 0) throw new RangeError('the end');
    return fail(n - 1);
}
try {
    fail(N);
} catch (error) {
    print(error.message);
}
const caught = n => {
    try {
        if (n > 0) throw n;
    } catch (n) {
        return caught(n - 1);
    }
    return 'caught';
};
print(caught(N));
const last = n => {
    try {
        return 'ignored';
    } finally {
        if (n > 0) return last(n - 1);
        return 'last';
    }
};
print(last(N));

// Native functions can still call others when the stack was nearly full.
const natives = wide(`function natives(n) {
    PAD
    return n === 0 ? 'natives' : natives([n].map(x => [x].map(x => x - 1)[0])[0]);
}`);
print(natives(WIDE));

// What a finished call used does not stay alive: this would need 400 MB.
const step = wide(`function step(n, data) {
    PAD
    return n === 0 ? data.length : step(n - 1, new Uint8Array(5e5));
}`);
print(step(WIDE, null));

// The stack is all there after an overflow.
print(overflows(function f() { return 1 + f(); }), sum(N, 0), overflows(() => deep(5000, () => 0)));

// A constructor returns its object, whatever the last call returns.
function Thing() {
    this.x = 1;
    return sum(N, 0);
}
print(new Thing().x);
