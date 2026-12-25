function show(v) { return JSON.stringify(v); }
// Order of microtasks between promises and async functions.
var out = [];
(async () => { out.push(1); await 0; out.push(4); await new Promise(r => r()); out.push(7); })();
Promise.resolve().then(() => out.push(5)).then(() => out.push(8));
queue(() => out.push(6)); out.push(2); function queue(f) { Promise.resolve().then(f); } out.push(3);
(async () => { await undefined; await undefined; await undefined; await undefined; print('order', out.join('')); })();
class P extends Promise { } var p = new P(r => r(1)); print(p.then(x => x) instanceof P, P.resolve(1) instanceof P, Promise.resolve(p) === p);
Promise.try(() => { throw 3; }).catch(e => print('try', e)); var w = Promise.withResolvers(); w.promise.then(v => print('with', v)); w.resolve(8);
new Promise(r => { r(1); r(2); throw 3; }).then(v => print('once', v));
var self; self = new Promise(r => setTimeoutLike(() => r(self))); function setTimeoutLike(f) { Promise.resolve().then(f); } self.catch(e => print('self', e.name));
(async function () { return { then(r) { r('thenable'); } }; })().then(print);
(async (x = nope) => { })().catch(e => print('param', e.name));
async function* ag() { yield 1; } var it = ag(); Promise.all([it.next(), it.next(), it.return(4)]).then(r => print(show(r)));
