function show(...a) { print(a.map(x => Object.is(x, -0) ? '-0' : String(x)).join(' ')); }
function twice(f) { show(f.name, f(), f()); }
twice(function literals() { var s = 0; for (var i = 0; i < 5000; i++) { var o = { x: i, y: i + 0.5 }; s += o.x + o.y; } return s; });
twice(function many_properties() { var s = 0, o; for (var i = 0; i < 3000; i++) { o = { a: i, b: 1, c: 2, d: 3, e: 4, f: 5, g: 6, h: 7, i: 8, j: 9, k: i }; s += o.a + o.f + o.g + o.k; } return s + Object.keys(o).join(''); });
twice(function kept() { var a = []; for (var i = 0; i < 5000; i++) a.push({ id: i, next: a[i >> 1], name: 'n' + i }); var s = 0; for (var i = 0; i < 5000; i++) s += a[i].id + (a[i].next ? a[i].next.id : 0) + a[i].name.length; return s + a[77].name; });
class P { constructor(x, y) { this.x = x; this.y = y; } sum() { return this.x + this.y; } plus(o) { return new P(this.x + o.x, this.y + o.y); } }
twice(function classes() { var s = 0, p = new P(0, 0), one = new P(1, 0.5); for (var i = 0; i < 5000; i++) { p = p.plus(one); s += new P(i, 1).sum(); } return s + p.sum() + (p instanceof P); });
function F(x) { this.x = x; if (x == 4000) return { x: -1 }; if (x == 4001) return 7; } F.prototype.get = function () { return this.x; };
twice(function functions() { var s = 0; for (var i = 0; i < 5000; i++) s += new F(i).x; return s; });
twice(function new_prototype() { function G() { this.v = 1; } G.prototype.k = 1; var s = 0; for (var i = 0; i < 5000; i++) { if (i == 2500) G.prototype = { k: 10 }; if (i == 4000) G.prototype = 5; s += new G().k === undefined ? 100 : new G().k; } return s; });
twice(function setters() { function H(v) { this.v = v; } var s = 0; for (var i = 0; i < 5000; i++) { if (i == 3000) Object.defineProperty(H.prototype, 'v', { set(x) { s += 1000; }, get() { return 3; }, configurable: true }); s += new H(i & 3).v; } return s; });
twice(function frozen_prototype() { function K(v) { this.w = v; } var s = 0; for (var i = 0; i < 5000; i++) { if (i == 3000) Object.defineProperty(K.prototype, 'w', { value: 9, writable: false, configurable: true }); s += new K(i & 3).w; } return s; });
twice(function not_extensible() { var s = 0; for (var i = 0; i < 3000; i++) { var o = {}; if (i > 2000) Object.preventExtensions(o); o.a = i; s += o.a === undefined ? 1 : 2; } return s; });
twice(function becomes_prototype() { var s = 0; for (var i = 0; i < 3000; i++) { var o = { a: 1 }; if (i > 2000) { var c = Object.create(o); s += c.b === undefined; } o.b = 2; s += c ? c.b ?? 5 : 0; } return s; });
twice(function throws() { class T { constructor(x) { if (x > 4000) throw new RangeError('at ' + x); this.x = x; } } var s = 0; try { for (var i = 0; i < 5000; i++) s += new T(i).x; } catch (e) { return e.message + s; } });
twice(function without_new() { var s = 0, f = x => P(x); for (var i = 0; i < 300; i++) try { f(i); } catch (e) { s += e instanceof TypeError; } return s; });
twice(function target() { class A { constructor() { this.n = new.target === A ? 1 : 2; } } class B extends A { } var s = 0; for (var i = 0; i < 3000; i++) s += new A().n + new B().n * 10; return s; });
twice(function fields() { class A { a = 1; #b = 2; get b() { return this.#b; } } var s = 0; for (var i = 0; i < 3000; i++) { var o = new A(); s += o.a + o.b; } return s; });
twice(function nested() { function N(d) { this.d = d; this.p = new P(d, { q: d }); } var s = 0; for (var i = 0; i < 3000; i++) s += new N(i).p.y.q; return s; });
twice(function adds() { var s = '', n = 0; for (var i = 0; i < 3000; i++) { s = i % 10 ? s + i : 'x' + i; n += s.length; } return s + n; });
twice(function adds_mixed() { var r = 0, v = [1, 'a', 2.5, null, undefined, true, { valueOf() { return 3; } }]; for (var i = 0; i < 3000; i++) { var t = v[i % 7] + i; r += typeof t == 'string' ? t.length : t === t ? t : 1; } return r; });
twice(function inline_literal() { function make(a, b) { return { a, b, c: { a } }; } var s = 0; for (var i = 0; i < 5000; i++) { var o = make(i, 'k' + i); s += o.c.a + o.b.length; } return s; });
twice(function deletes() { var s = 0; for (var i = 0; i < 2000; i++) { var o = { a: 1, b: 2, c: 3 }; if (i & 1) delete o.b; o.d = i; s += Object.keys(o).length + (o.b ?? 7) + o.d; } return s; });
twice(function lists() { var l = null; for (var i = 0; i < 60000; i++) l = { v: i, l: i % 1000 ? l : null }; var n = 0; while (l) { n += l.v; l = l.l; } return n; });
twice(function old_objects() { var o = { list: null, n: 0 }; for (var i = 0; i < 200000; i++) { o.list = { v: i, prev: i & 63 ? o.list : null }; o.n += o.list.v & 1; } var c = 0; for (var l = o.list; l; l = l.prev) c += l.v; return o.n + c; });
twice(function proto_literal() { var s = 0; for (var i = 0; i < 2000; i++) { var o = { __proto__: { z: i }, get g() { return i; }, ['c' + (i & 3)]: 1 }; s += o.z + o.g + (o.c0 ?? 0); } return s; });
