function show(v) { return JSON.stringify(v); }
var log = []; var h = new Proxy({}, { get(t, k) { return (...a) => { log.push(String(k)); return Reflect[k](...a); }; } });
function T() { this.x = 1; } T.prototype.y = 2; var p = new Proxy(T, h);
var o = new p(); p(); 'x' in p; p.q = 1; delete p.q; Object.keys(p); Object.getPrototypeOf(p); Object.setPrototypeOf(p, Object.getPrototypeOf(p)); Object.isExtensible(p); Object.defineProperty(p, 'z', { value: 1, configurable: true }); ({ ...p }); o instanceof p; p.call(o); JSON.stringify(p); Object.freeze(new Proxy({ a: 1 }, h)); print(log.join());
var a = new Proxy([1, 2, 3], {}); print(Array.isArray(a), show(a), show([].concat(a)), a.map(x => x * 2).join(), a.length, Object.prototype.toString.call(a)); a.push(4); print(a.length, show([...a]));
var ro = Object.freeze({ a: 1 }); try { new Proxy(ro, { get: () => 2 }).a; } catch (e) { print(e.name); } try { Object.keys(new Proxy(ro, { ownKeys: () => [] })); } catch (e) { print(e.name); }
var { proxy, revoke } = Proxy.revocable({}, {}); revoke(); revoke(); try { proxy.x; } catch (e) { print(e.name); } print(typeof proxy);
print(show(Reflect.ownKeys({ b: 1, 1: 2, a: 3 })), Reflect.has({ a: 1 }, 'a'), Reflect.apply(Math.max, null, [1, 3, 2]), Reflect.construct(Date, [0]).getTime(), Reflect.construct(function () { return new.target; }, [], Array) === Array);
print(Reflect.get({ get a() { return this.b; } }, 'a', { b: 5 }), Reflect.set({}, 'a', 1, 2), Reflect.defineProperty(ro, 'x', { value: 1 }), show(Reflect.getOwnPropertyDescriptor(ro, 'a')));
var c = Object.create(new Proxy({}, { get: (t, k, r) => r === c ? 'mine ' + String(k) : 'other', has: (t, k) => k == 'magic' })); print(c.foo, 'magic' in c, 'foo' in c); with (new Proxy({}, { has: (t, k) => k == 'ww', get: (t, k) => k == Symbol.unscopables ? undefined : 'with!' })) print(ww);
class B { constructor() { return new Proxy(this, { defineProperty(t, k, d) { print('def', k, show(d)); return Reflect.defineProperty(t, k, d); } }); } } class D extends B { f = 3; #p = 4; static g(o) { return o.#p; } } var d = new D(); print(d.f, D.g(d)); d.f = 5; print(d.f);
var deep = {}; for (var i = 0; i < 1e4; i++) deep = new Proxy(deep, {}); try { deep.x; print('no'); } catch (e) { print(e.name); }
print(show(Object.getOwnPropertyDescriptor(new Proxy({ a: 1 }, {}), 'a')), String(new Proxy(function f() { }, {})).slice(0, 8), typeof new Proxy(class { }, {}));
