import def, { a, inc as bump, default as d2 } from './lib/a.mjs';
import * as ns from './lib/a.mjs';
import data from './lib/data.json' with { type: 'json' };
import './lib/side.mjs';
import { even } from './lib/even.mjs';
import { slow, order } from './lib/slow.mjs';
export { a as again }; export * from './lib/a.mjs'; export * as all from './lib/even.mjs';
print(def, a, d2 === def, typeof bump); bump(); print(a, ns.a, Object.keys(ns).join());
try { a = 1; } catch (e) { print(e.name); } try { ns.a = 1; } catch (e) { print(e.name); }
print(JSON.stringify(data), even(10), slow, order.join(), this);
print(Object.prototype.toString.call(ns), Reflect.ownKeys(ns).length, 'a' in ns, delete ns.zzz, JSON.stringify(Object.getOwnPropertyDescriptor(ns, 'a')));
const dyn = await import('./lib/a.mjs'); print(dyn === ns, dyn.a);
print(await import('./lib/missing.mjs').catch(e => 'missing'), await import('./lib/bad.mjs').catch(e => e.name), await import('./lib/throws.mjs').catch(e => e.message));
print(import.meta.url.endsWith('/modules/main.mjs'), (await import('./lib/even.mjs')).even(3));
const f = () => a; print(f(), eval('a + 1'), (() => { try { return tdz; } catch (e) { return e.name; } })()); let tdz = 1;
export default class { static n = 1 }
