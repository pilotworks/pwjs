// Functions that get optimized as a whole: calls of others that do not become a part of them,
// single instructions that the interpreter does, and what has to survive both.
const test = globalThis.print ?? console.log;

function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
test('recursion', fib(20));

function ackermann(m, n) {
  return m === 0 ? n + 1 : n === 0 ? ackermann(m - 1, 1) : ackermann(m - 1, ackermann(m, n - 1));
}
test('calls as arguments', ackermann(2, 9));

// Doubles, ints, strings and objects that are in use across calls.
function mix(n, a, b, text, list) {
  if (n <= 0) return a + b + text.length + list.length;
  const half = a / 2, next = b + 1, pair = { half, next };
  const inner = mix(n - 1, half + 0.25, next, text + (n % 3 ? '' : '.'), list);
  return inner + half + pair.next + pair.half - next;
}
for (let i = 0; i < 300; i++) mix(6, i, i, 'a', [1, 2]);
test('values across calls', mix(9, 5, 2147483640, 'xyz', [1]), mix(3, -0, NaN, '', []));

// The arguments change their type after a long time.
function types(x, y) { return x + y * 2; }
let results = [];
for (let i = 0; i < 6000; i++) {
  const x = i < 2000 ? i : i < 4000 ? i + 0.5 : 'n' + i;
  const r = types(x, 3);
  if (i % 1500 === 1499) results.push(r);
}
test('types', results.join());

// Exceptions from called functions, with variables that the handler reads.
function thrower(n) { if (n % 7 === 3) throw new RangeError('at ' + n); return n; }
function catches(n) {
  let before = n * 2, sum = 0.5;
  for (let i = 0; i < 9; i++) {
    try { sum += thrower(n + i); before++; } catch (e) { sum -= before; if (i === 8) return e.message; }
    finally { before += 2; }
  }
  return sum + before;
}
let caught = [];
for (let i = 0; i < 1500; i++) if (i % 199 === 0) caught.push(catches(i)); else catches(i);
test('exceptions', caught.join());

// Instructions that only the interpreter knows.
function mixed(o, key, n) {
  let kind = typeof o, has = key in o, is = o instanceof Array;
  let text = `${kind}${has}${is}${n + 1}`;
  delete o.gone;
  for (const k in o) text += k;
  return text + (n - 1);
}
let last;
for (let i = 0; i < 1500; i++) last = mixed(i % 2 ? { a: 1, gone: 2 } : [5], 'a', i);
test('interpreter', last, mixed([7, 8], '1', 0.5));

// Constructors, with and without a result of their own, and calls of classes without `new`.
class Tree {
  constructor(depth) {
    this.depth = depth;
    this.left = depth > 0 ? new Tree(depth - 1) : null;
    this.right = depth > 0 ? new Tree(depth - 1) : null;
  }
  count() { return this.left === null ? 1 : 1 + this.left.count() + this.right.count(); }
}
class Leaf extends Tree {
  constructor(value) { super(0); this.value = value; }
  count() { return super.count() + this.value; }
}
function Other(give) { this.x = 1; if (give) return { x: 2 }; }
let count = 0;
for (let i = 0; i < 40; i++) count += new Tree(5).count();
for (let i = 0; i < 1500; i++) count += new Leaf(i).count() + new Other(i % 2).x;
let error;
try { Tree(1); } catch (e) { error = e.name; }
test('constructors', count, error, new Tree(2).right.left.depth);

// A property that a class adds twice, once as an accessor. The object exists only in
// registers before that.
function redefined(i) { return { a: 1, b: i, c: i, get c() { return this.b + 1; } }; }
let sum = 0;
for (let i = 0; i < 1500; i++) sum += redefined(i).c + Object.keys(redefined(i)).length;
test('objects', sum);

// The call leads to other functions than before, and the function itself changes.
let callee = x => x + 1;
function calls(x) { const kept = x * 3; return callee(x) + kept; }
const callees = [x => x + 1, x => x - 1, Math.abs, x => 'r' + x, function (x) { return x ? calls(x - 1) : 0; }];
results = [];
for (let i = 0; i < 7000; i++) {
  callee = callees[Math.floor(i / 1400)];
  const r = calls(i % 5);
  if (i % 700 === 699) results.push(r);
}
test('callees', results.join());

// A loop that starts in the middle of another one, and goes on for long.
let grid = 0;
for (let i = 0; i < 30; i++) {
  let row = 0;
  for (let j = 0; j < 120; j++) { row += fib(j % 5); if (j === 100) continue; grid += row & 3; }
  grid += row;
}
test('loops', grid);

// The stack runs out in the middle of optimized code.
function deep(n) { return n === 0 ? 0 : 1 + deep(n - 1); }
for (let i = 0; i < 1500; i++) deep(5);
function endless(n) { return endless(n + 1) + 1; }
let overflow;
try { endless(0); } catch (e) { overflow = e.name; }
test('stack', deep(5000), overflow, deep(5));

// More arguments than parameters, and fewer.
function three(a, b, c) { return fib(3) + (c === undefined ? 0 : c) + (b ?? 10) + a; }
sum = 0;
for (let i = 0; i < 1500; i++) sum += three(i) + three(i, 1) + three(i, 1, 2, 3, 4);
test('arguments', sum);

// Native code calls the function, and gets the result.
function compare(a, b) { return fib(2) && a.k - b.k; }
const list = Array.from({ length: 300 }, (_, i) => ({ k: (i * 7919) % 1000 }));
test('native', list.sort(compare).slice(0, 5).map(o => o.k).join(), [3, 1, 2].map(x => deep(x)).join());

// The closest number with as few digits, and the even one of two.
test('digits', 608834175963287.25, 608834175963287.75, 5e-324);
