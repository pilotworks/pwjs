const log = []; const r = (n, f) => ({ [Symbol.dispose]() { log.push('-' + n); if (f) throw n; } }); const ar = (n, f) => ({ async [Symbol.asyncDispose]() { log.push('~' + n); await 1; log.push('=' + n); if (f) throw n; } });
const show = l => { print(l + ': ' + log.join(' ')); log.length = 0; };
{ using a = r(1), b = r(2), c = null; log.push('body'); } show('block');
function f(x) { using a = r('a'); if (x) return log.push('ret'); using b = r('b'); log.push('end'); } f(1); f(0); show('function');
for (using x of [r(1), r(2), r(3), r(4)]) { if (log.length == 2) continue; if (log.length == 6) break; log.push('b'); } show('for-of');
outer: for (const q of [1, 2]) for (using x of [r('x' + q)]) { if (q == 1) continue outer; break outer; } show('labels');
try { using a = r(1, 1), b = r(2, 1); throw 0; } catch (e) { log.push(e.name, e.error, e.suppressed.error, e.suppressed.suppressed); } show('errors');
function* g() { using a = r('g'); yield 1; yield 2; } for (const x of g()) { log.push(x); break; } show('generator');
class S { static { using a = r('static'); log.push('in'); } } show('static');
var using = 1, of = [3]; using + 1; for (using of of) log.push(using); show('names'); 
const s = new DisposableStack; s.defer(() => log.push('d')); s.adopt(5, v => log.push('v' + v)); const m = s.move(); log.push(s.disposed); m.dispose(); m.dispose(); show('stack');
async function h() { await using a = ar(1), b = r(2); using c = r(3); log.push('body'); } 
async function k() { try { for await (await using x of [ar('p'), ar('q', 1)]) log.push('it'); } catch (e) { log.push('caught ' + e); } }
async function all() { await h(); show('async'); await k(); show('for await'); const s = new AsyncDisposableStack; s.use(ar(7)); s.use(r(8)); s.defer(async () => log.push('d')); await s.disposeAsync(); show('async stack');
 const from = await Array.fromAsync({ async *[Symbol.asyncIterator]() { yield 1; yield Promise.resolve(2); } }, async x => x * 2); log.push(from.join()); log.push((await Array.fromAsync([Promise.resolve(5), 6])).join()); show('fromAsync');
 if (true) { await using z = null; log.push('n'); } show('null'); } all().then(() => print('done'), e => print('failed ' + e));
