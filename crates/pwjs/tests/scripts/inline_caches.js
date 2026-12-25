// Each function has one cached access, which first sees one situation and then another.
var get = o => o.x, len = o => o.length, set = (o, v) => { 'use strict'; o.x = v; return o.x; };
function twice(f, ...args) { f(...args); f(...args); return f(...args); }
class A { get g() { return 'getter ' + this.x; } m() { return 'A'; } } class B extends A { } class C extends B { }
var c = new C(), m = o => o.m(), g = o => o.g; c.x = 1;
print(twice(m, c), twice(g, c)); B.prototype.m = () => 'B'; print(m(c)); C.prototype.m = () => 'C'; print(m(c)); c.m = () => 'own'; print(m(c)); delete c.m; print(m(c)); delete C.prototype.m; print(m(c)); A.prototype.m = 5; try { delete B.prototype.m; m(c); } catch (e) { print(e.name); }
Object.defineProperty(B.prototype, 'g', { get() { return 'new'; }, configurable: true }); print(g(c)); Object.setPrototypeOf(B.prototype, null); delete B.prototype.g; print(g(c));
var o = { x: 1 }; print(twice(get, o)); delete o.x; print(get(o)); Object.prototype.x = 'proto'; print(get(o), get({})); delete Object.prototype.x; print(get(o), get({}));
print(twice(get, {}), twice(get, { y: 1, x: 2 }), get({ z: 1, x: 3 }), get({ a: 1, x: 4 }), get({ b: 1, x: 5 }), get({ c: 1, x: 6 }), get({ x: 7 }), get([]), get('s'), get(5));
print(twice(len, [1, 2]), len('abc'), len({ length: 'l' }), len(function (a) { }), len(new Uint8Array(4)), len(Object.create([1])), len([1, 2, 3]), len('ab'));
var p = {}; print(twice(set, { x: 0 }, 5), twice(set, {}, 6)); var fz = Object.freeze({ x: 1 }), ne = Object.preventExtensions({}); for (var bad of [fz, ne]) try { set(bad, 1); print('no'); } catch (e) { print(e.name); }
var seen = []; var add = (o, v) => { o.q = v; return Object.keys(o).join(); }; print(twice(add, {}, 1), add({}, 1)); Object.defineProperty(Object.prototype, 'q', { set(v) { seen.push(v); }, configurable: true }); print(add({}, 9), seen.join()); delete Object.prototype.q; print(add({}, 1));
Object.defineProperty(Object.prototype, 'q', { value: 1, writable: false, configurable: true }); print(add({}, 2) === ''); delete Object.prototype.q;
var name = f => f.name, h = Object.create(Function.prototype); print(twice(name, h) === '', name(function foo() { }), name(class K { }), name(h) === '');
var t = o => o.toString; print(twice(t, {}) === Object.prototype.toString); globalThis.toString = () => 1; print(t(globalThis)(), t({}) === Object.prototype.toString);
var u = s => s.up; print(twice(u, 'a')); String.prototype.up = 1; print(u('a')); String.prototype.up = 2; print(u('a')); delete String.prototype.up; print(u('a'));
var arr = Object.setPrototypeOf([1, 2, 3], { length: 9 }); print(twice(len, Object.create(Object.getPrototypeOf(arr))), len(arr)); var px = new Proxy({}, { get: () => 'trap' }); print(twice(get, Object.create(null)), get(px));
function P() { } var i1 = new P(); print(twice(get, i1)); P.prototype.x = 'late'; print(get(i1), get(new P())); P.prototype = { x: 'other' }; print(get(new P()), get(i1));
var lit = v => ({ a: v, __proto__: null, b: v }); print(JSON.stringify([lit(1), lit(2)])); var big = {}; for (var i = 0; i < 300; i++) { big['k' + i] = i; big.x = i; } print(get(big), get(big));
