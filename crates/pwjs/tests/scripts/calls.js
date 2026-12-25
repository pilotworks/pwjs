function show(...a) { print(a.map(x => Object.is(x, -0) ? '-0' : String(x)).join(' ')); }
function repeat(f) { var r = []; for (var i = 0; i < 300; i++) { try { r.push(f(i)); } catch (e) { r.push(e.name); } } show(f.name, r[0], r[150], r[299], r.length); }
function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } show(fib(20));
repeat(function args(i) { return (function (a, b, c) { return a + '/' + b + '/' + c + '/' + arguments.length; })(i, 2, 3, 4); });
repeat(function few(i) { return ((a, b, c) => a + '/' + b + '/' + c)(i); });
class P { constructor(x) { this.x = x; } get twice() { return this.x * 2; } add(n) { return new P(this.x + n); } static make(x) { return new this(x); } } class Q extends P { constructor(x) { super(x + 1); this.y = x; } add(n) { return super.add(n).x + this.y; } }
repeat(function classes(i) { return P.make(i).add(2).twice + new Q(i).add(3) + (new Q(1) instanceof P); });
repeat(function returns_object(i) { function F() { this.a = 1; return i % 2 ? { a: i } : 5; } return new F().a; });
repeat(function without_new() { return P(1); }); repeat(function not_function(i) { var o = { f: i }; return o.f(); }); repeat(function of_null() { return null.x(); });
repeat(function thrown(i) { function inner(k) { if (k == 0) throw new RangeError('deep' + i); return inner(k - 1) + 1; } try { return inner(20); } catch (e) { return e.message; } finally { i++; } });
repeat(function native_throws(i) { try { return [1].map(() => { throw i; }); } catch (e) { return e * 2; } }); repeat(function native_error() { return (5).toFixed(200); });
repeat(function sloppy_this() { return (function () { return typeof this; }).call(5) + (function () { 'use strict'; return typeof this; }).call(5) + (function () { return this === globalThis; })(); });
var depth = 0; function deep() { depth++; deep(); } for (var k = 0; k < 3; k++) { depth = 0; try { deep(); } catch (e) { show(e.name, depth > 10000); } }
function even(n) { return n == 0 ? true : odd(n - 1); } function odd(n) { return n == 0 ? false : even(n - 1); } show(even(10000), odd(777));
function counter() { let n = 0; return { up: k => n += k, get: () => n }; } var c = counter(); for (var i = 0; i < 5000; i++) c.up(i); show(c.get());
repeat(function generators(i) { function* g(n) { for (var j = 0; j < n; j++) yield j * i; } var s = 0; for (var v of g(5)) s += v; return s; });
repeat(function stack(i) { function named() { return new Error('x').stack.split('\n').length > 2; } return named(); });
repeat(function callbacks(i) { return [3, 1, 2].sort((a, b) => a - b).reduce((a, b) => a * 10 + b, i); });
repeat(function getter_calls(i) { var o = { get x() { return i; }, set x(v) { i = v * 2; } }; o.x = o.x + 1; return o.x; });
function Tree(d) { this.l = d ? new Tree(d - 1) : null; this.r = d ? new Tree(d - 1) : null; } Tree.prototype.count = function () { return 1 + (this.l ? this.l.count() : 0) + (this.r ? this.r.count() : 0); }; for (var i = 0; i < 20; i++) var t = new Tree(9).count(); show(t);
function poly(o) { return o.area(); } class A1 { area() { return 1; } } class A2 { area() { return 2; } } var s = 0; for (var i = 0; i < 4000; i++) s += poly(i % 3 ? new A1() : new A2()); show(s);
repeat(function default_params(i) { return ((a, b = a + 1, ...r) => a + b + r.length)(i, undefined, 1, 2); }); repeat(function finally_return(i) { return (() => { try { return [i, i + 1].at(-1); } finally { i = 100; } })(); });
