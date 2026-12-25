function show(v) { return JSON.stringify(v); }
var u = new Uint8Array([1, 300, -1, 2.7]); print(u, u.length, u[1], u[9], '3' in u, '4' in u, '-0' in u, '1.5' in u, show(Object.keys(u)), show(u));
print(new Uint8ClampedArray([1.5, 2.5, 300, -5, NaN]), new Int16Array([40000]), new Float32Array([0.1])[0], new BigInt64Array([2n ** 63n, -1n]), new BigUint64Array([-1n]));
var b = new ArrayBuffer(8), dv = new DataView(b); dv.setInt16(0, 258); dv.setFloat32(4, 1.5, true); print(new Uint8Array(b).join(), dv.getInt16(0, true), dv.getFloat32(4, true), dv.getUint8(1));
var f = Float64Array.from([3, 1, NaN, -0, 0, 2]); print(f.sort().join(), Object.is(f[0], -0), f.toSorted((a, b) => b - a).join(), f.indexOf(NaN), f.includes(NaN), f.at(-1));
print(u.map(x => x * 2), u.filter(x => x > 2), u.slice(1, 3), u.subarray(1).byteOffset, u.fill(7, 2), u.reverse(), u.with(0, 5), u.toReversed(), [...u.entries()].length, u.reduce((a, b) => a + b));
u.set([9, 8], 1); print(u, u.copyWithin(0, 1), u.lastIndexOf(8), u.find(x => x > 8), u.every(x => x), u.some(x => x > 100), u.join('-'), Object.prototype.toString.call(u), u.constructor.name, Uint8Array.BYTES_PER_ELEMENT);
var r = new ArrayBuffer(4, { maxByteLength: 8 }), rt = new Uint8Array(r), rf = new Uint8Array(r, 0, 4); r.resize(8); print(rt.length, rf.length); r.resize(2); print(rt.length, rf.length, rf[0], r.resizable, r.maxByteLength);
var t = b.transfer(); print(b.detached, t.byteLength, b.byteLength); try { dv.getInt8(0); } catch (e) { print(e.name); }
for (const bad of [() => new Uint16Array(new ArrayBuffer(3)), () => new Uint16Array(new ArrayBuffer(4), 1), () => new Uint8Array(-1), () => new Uint8Array([1n]), () => Uint8Array(1), () => new ArrayBuffer(1e17), () => u.with(10, 1), () => u.set([1], 4), () => Object.freeze(u)]) try { bad(); print('none'); } catch (e) { print(e.name); }
u.foo = 1; u['-0'] = 5; u[100] = 1; print(show(Object.getOwnPropertyDescriptor(u, 0)), show(Object.getOwnPropertyNames(u)), delete u[100], Reflect.set(u, 0, 300), u[0], Reflect.defineProperty(u, 1, { value: 3 }), u[1]);
class M extends Uint8Array { } var m = new M(3); print(m.map(x => 1) instanceof M, m.length, M.of(1, 2) instanceof M, Array.from(u.keys()).join(), Array.prototype.concat.call([], u).length);
var a = new Int32Array(new SharedArrayBuffer(8)); print(Atomics.add(a, 0, 5), Atomics.load(a, 0), Atomics.compareExchange(a, 0, 5, 7), Atomics.exchange(a, 0, 1), Atomics.sub(a, 0, 3), a[0], Atomics.store(a, 1, 3.7), a[1], Atomics.notify(a, 0), Atomics.isLockFree(4));
var o = {}; var w = new WeakRef(o); print(w.deref() === o); var g = new FinalizationRegistry(() => { }); g.register(o, 1, o); print(g.unregister(o), g.unregister(o)); print(new Float32Array([1.1, 2]).toLocaleString().length > 3, structuredCloneless());
function structuredCloneless() { return new Uint8Array(new Set([1, 2])).join() + new Uint8Array({ length: 2, 0: 5 }).join(); }
