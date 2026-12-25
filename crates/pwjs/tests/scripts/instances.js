function show(...a) { print(a.map(x => Object.is(x, -0) ? '-0' : String(x)).join(' ')); }
function twice(f) { show(f.name, f(), f()); }
class P { constructor(x, y) { this.x = x; this.y = y; } sum() { return this.x + this.y; } plus(o) { return new P(this.x + o.x, this.y + o.y); } }
function F(x) { this.x = x; if (x == 1600) return { x: -1 }; if (x == 1601) return 7; } F.prototype.get = function () { return this.x; };
twice(function classes() { var s = 0, p = new P(0, 0), one = new P(1, 0.5); for (var i = 0; i < 1800; i++) { p = p.plus(one); s += new P(i, 1).sum(); } return s + p.sum() + (p instanceof P); });
twice(function functions() { var s = 0; for (var i = 0; i < 1800; i++) s += new F(i).x; return s; });
twice(function new_prototype() { function G() { this.v = 1; } G.prototype.k = 1; var s = 0; for (var i = 0; i < 1800; i++) { if (i == 1300) G.prototype = { k: 10 }; if (i == 1600) G.prototype = 5; s += new G().k === undefined ? 100 : new G().k; } return s; });
twice(function setters() { function H(v) { this.v = v; } var s = 0; for (var i = 0; i < 1800; i++) { if (i == 1400) Object.defineProperty(H.prototype, 'v', { set(x) { s += 1000; }, get() { return 3; }, configurable: true }); s += new H(i & 3).v; } return s; });
twice(function frozen_prototype() { function K(v) { this.w = v; } var s = 0; for (var i = 0; i < 1800; i++) { if (i == 1400) Object.defineProperty(K.prototype, 'w', { value: 9, writable: false, configurable: true }); s += new K(i & 3).w; } return s; });
twice(function throws() { class T { constructor(x) { if (x > 1600) throw new RangeError('at ' + x); this.x = x; } } var s = 0; try { for (var i = 0; i < 1800; i++) s += new T(i).x; } catch (e) { return e.message + s; } });
twice(function without_new() { var s = 0, f = x => P(x); for (var i = 0; i < 300; i++) try { f(i); } catch (e) { s += e instanceof TypeError; } return s; });
twice(function target() { class A { constructor() { this.n = new.target === A ? 1 : 2; } } class B extends A { } var s = 0; for (var i = 0; i < 1400; i++) s += new A().n + new B().n * 10; return s; });
twice(function fields() { class A { a = 1; #b = 2; get b() { return this.#b; } } var s = 0; for (var i = 0; i < 1400; i++) { var o = new A(); s += o.a + o.b; } return s; });
twice(function nested() { function N(d) { this.d = d; this.p = new P(d, { q: d }); } var s = 0; for (var i = 0; i < 1400; i++) s += new N(i).p.y.q; return s; });
