function show(...a) { print(a.map(x => Object.is(x, -0) ? '-0' : String(x)).join(' ')); }
function add(a, b) { return a + b; } function twice(x) { return add(x, x); } function quad(x) { return twice(twice(x)); }
function ints() { var s = 0; for (var i = 0; i < 5000; i++) s = add(s, quad(i) & 7); return s; } show(ints(), ints());
function widens() { var s = 0; for (var i = 0; i < 5000; i++) s = add(s, i > 4000 ? 0.5 : 1); return s; } show(widens(), widens());
function strings() { var s = 0; for (var i = 0; i < 5000; i++) s = i < 4990 ? add(i, 1) : add(s, 'x'); return s; } show(strings(), strings());
function overflow() { var s = 2147480000; for (var i = 0; i < 5000; i++) s = add(s, 1); return s; } show(overflow(), overflow());
function locals(n) { var a, b = 2; if (n & 1) a = n; let c = b * 2; return a === undefined ? c : a; }
function use_locals() { var s = 0; for (var i = 0; i < 5000; i++) s += locals(i); return s; } show(use_locals(), use_locals());
function fewer(a, b, c) { return b === undefined ? a : c === undefined ? b : c; }
function use_fewer() { var s = 0; for (var i = 0; i < 5000; i++) s += fewer(i) + fewer(i, 2) + fewer(i, 2, 3) + fewer(i, 2, 3, 4); return s; } show(use_fewer(), use_fewer());
class V { constructor(x, y) { this.x = x; this.y = y; } dot(o) { return this.x * o.x + this.y * o.y; } len() { return Math.sqrt(this.dot(this)); } move(d) { this.x += d; return this; } get sum() { return this.x + this.y; } }
function methods() { var v = new V(3, 4), s = 0; for (var i = 0; i < 5000; i++) { s += v.len() + v.dot(v); v.move(0.25); } return s; } show(methods(), methods());
function changes() { var f = add, s = 0; for (var i = 0; i < 6000; i++) { if (i == 3000) f = (a, b) => a - b; if (i == 4000) f = Math.max; if (i == 5000) f = add.bind(null, 1); s = f(s, 3); } return s; } show(changes(), changes());
function check(x) { if (x > 4500) throw new RangeError('at ' + x); return x; } function outer(x) { return check(x) + 1; }
function throws() { var s = 0, i = 0; try { for (; i < 5000; i++) s += outer(i); } catch (e) { return e.message + ' ' + s + ' ' + i; } } show(throws(), throws());
function inner_catch() { var s = 0; for (var i = 0; i < 5000; i++) { try { s += outer(i); } catch (e) { s -= 1; } } return s; } show(inner_catch(), inner_catch());
function trace(x) { if (x == 4700) return new Error('here').stack.split('\n').length; return 0; } function mid(x) { return trace(x); }
function stacks() { var s = 0; for (var i = 0; i < 5000; i++) s += mid(i); return s > 2; } show(stacks(), stacks());
function native_throws() { var s = 0, i; try { for (i = 0; i < 5000; i++) s += Number((i / 7).toFixed(i > 4800 ? 200 : 2)); } catch (e) { return e.name + ' ' + i + ' ' + s.toFixed(3); } } show(native_throws(), native_throws());
function wrap(x) { return String(x).charCodeAt(0); } function native_inside() { var s = 0; for (var i = 0; i < 5000; i++) s += wrap(i); return s; } show(native_inside(), native_inside());
function push(a, x) { a.push(x); return a.length; } function pushes() { var a = [], s = 0; for (var i = 0; i < 5000; i++) s += push(a, { i }) % 3; return s + a[4999].i; } show(pushes(), pushes());
function pushes2() { var a = [], s = 0; for (var i = 0; i < 5000; i++) { a.push('n' + i); s += a.length; } return s + a[1234] + a.length; } show(pushes2(), pushes2());
function callback() { var s = 0, a = [1, 2, 3]; for (var i = 0; i < 3000; i++) s += a.reduce((x, y) => x + y * i, 0); return s; } show(callback(), callback());
function changing_local() { var s = 0, k = 1; var o = { valueOf() { k++; return 1; } }; for (var i = 0; i < 3000; i++) { s += Math.abs(o) + k; } return s; } show(changing_local(), changing_local());
function makes() { let n = 0; return { up(k) { n += k; return n; }, get() { return n; } }; } function closures() { var c = makes(), s = 0; for (var i = 0; i < 5000; i++) { c.up(i); s += c.get(); } return s; } show(closures(), closures());
function sloppy() { return this === globalThis ? 1 : typeof this == 'object' ? 2 : 3; } function strict() { 'use strict'; return this === undefined ? 1 : typeof this == 'number' ? 2 : 3; }
function thises() { var s = 0, o = { sloppy, strict }; Number.prototype.sloppy = sloppy; Number.prototype.strict = strict; for (var i = 0; i < 3000; i++) s += sloppy() + strict() * 10 + o.sloppy() * 100 + o.strict() * 1000 + (5).sloppy() * 2 + (5).strict() * 3; return s; } show(thises(), thises());
function returns_early(n) { for (var i = 0; ; i++) if (add(i, 0) > n) return i; } var s = 0; for (var i = 0; i < 300; i++) s += returns_early(i * 5); show(s);
function rare(x) { return x == 4900 ? unknown(x) : x; } function unknown(x) { return { a: x }.a * 2; } function rarely() { var s = 0; for (var i = 0; i < 5000; i++) s += rare(i); return s; } show(rarely(), rarely());
function rec(n) { return n <= 0 ? 0 : 1 + rec(n - 1); } function recursion() { var s = 0; for (var i = 0; i < 2000; i++) s += rec(i % 9); return s; } show(recursion(), recursion());
function minus_zero() { var s = 0; for (var i = 0; i < 3000; i++) s = add(-0, i == 2999 ? -0 : 1); return s; } show(minus_zero(), minus_zero());
function nested() { var s = 0; for (var i = 0; i < 80; i++) for (var j = 0; j < 80; j++) s = add(s, twice(i ^ j) * (j & 1 ? 0.5 : 1)); return s; } show(nested(), nested());
function* gen() { var s = 0; for (var i = 0; i < 3000; i++) { s = add(s, i); if (i % 1000 == 999) yield s; } } show([...gen()], [...gen()]);
function args() { var s = 0; for (var i = 0; i < 3000; i++) { s = add(s, arguments[i % 3]); arguments[0]++; } return s; } show(args(1, 2, 3), args(1, 2.5, 3));
function deep_loop(n) { var s = 0; for (var i = 0; i < 30; i++) s = add(s, i); return n ? s + deep_loop(n - 1) : s; } show(deep_loop(3000)); function forever() { for (var i = 0; i < 9; i++) add(i, i); return forever(); } try { forever(); } catch (e) { show(e.name); }
