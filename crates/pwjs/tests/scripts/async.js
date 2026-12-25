function show(v) { return JSON.stringify(v); }
function* g(a, b = 2) { try { const x = yield a; print('got', x); yield* [b, 3]; return 4; } finally { print('fin'); } }
var i = g(1); print(show(i.next()), show(i.next('q')), show(i.next()), show(i.next()), show(i.next()));
print([...g(5)].join()); var j = g(1); j.next(); print(show(j.return(9)), show(j.next()));
var k = g(1); k.next(); try { k.throw(new Error('e')); } catch (e) { print(e.message); }
function* inner() { try { yield 1; } catch (e) { print('inner', e); yield 'c'; } return 'r'; }
function* outer() { const r = yield* inner(); print('r', r); }
var o = outer(); o.next(); print(show(o.throw('x')), show(o.next()));
print(String(g(1)), Object.prototype.toString.call(function* () { }), g.prototype instanceof Object, g(1) instanceof g);
async function f(x) { print('start'); const y = await x; print('y', y); try { await Promise.reject(7); } catch (e) { print('caught', e); } return y + 1; }
f(1).then(v => print('v', v)); print('sync end');
Promise.resolve().then(() => print('m1')).then(() => print('m2'));
(async () => { for await (const x of [Promise.resolve(1), 2]) print('fa', x); })();
async function* ag() { const r = yield 1; print('r', r); try { yield Promise.resolve(2); } finally { await null; print('cleanup'); } }
(async () => { const it = ag(); print(show(await it.next()), show(await it.next('z')), show(await it.return('done')), show(await it.next())); })();
Promise.all([1, Promise.resolve(2), { then(r) { r(3); } }]).then(v => print('all', show(v)));
Promise.allSettled([1, Promise.reject(2)]).then(v => print('settled', show(v)));
Promise.any([Promise.reject(1), Promise.reject(2)]).catch(e => print('any', e.name, show(e.errors)));
Promise.race([new Promise(() => { }), Promise.resolve('r')]).then(v => print('race', v));
Promise.reject(1).finally(() => print('finally')).catch(e => print('after', e));
class A { async m() { return await super.toString.call(this); } static async *n() { yield* [1, 2]; } }
new A().m().then(v => print('m', v)); (async () => { for await (var x of A.n()) print('n', x); })();
(async () => { try { for await (const x of (async function* () { try { yield 1; yield 2; } finally { print('closed'); } })()) { print('x', x); break; } } finally { print('end'); } })();
