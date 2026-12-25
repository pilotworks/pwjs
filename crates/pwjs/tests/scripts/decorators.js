// The order and the arguments, as in the proposal. Node has no decorators, so the expected
// output was worked out by hand.
const log = [];
const flush = what => { print(what + ':', log.join(' ')); log.length = 0 };
const show = context => [context.kind, typeof context.name === 'number' ? 'number' : String(context.name), context.static, context.private,
    Object.keys(context.access ?? {}).join('/')].join(',');
const note = id => { log.push('eval ' + id); return (value, context) => { log.push(id + '(' + typeof value + ')') } };
const key = name => { log.push('key ' + name); return name };

@note('C1') @note('C2') class Order extends (log.push('extends'), Object) {
    @note('field') [key('f')] = log.push('init f');
    @note('m1') @note('m2') [key('m')]() {}
    @note('static field') static [key('s')] = log.push('init s');
    @note('static m') static [key('sm')]() {}
    @note('acc') accessor [key('a')] = 1;
    static { log.push('block') }
}
flush('order');
new Order(); flush('new');

const contexts = [];
const keep = (value, context) => { contexts.push(show(context)) };
class Contexts {
    @keep m() {} @keep get g() { return 1 } @keep set g(v) {} @keep f; @keep accessor a;
    @keep static m() {} @keep #m() {} @keep static #f; @keep get #g() { return 1 } @keep accessor #a;
    @keep [Symbol.iterator]() {} @keep 12() {}
}
contexts.forEach(context => print(context));

// Replacing things.
const twice = (method, { name }) => function (...args) { return 2 * method.apply(this, args) };
const plus = n => () => value => value + n;
const times = n => () => value => value * n;
class Changes {
    @twice m(x) { return x }
    @twice get g() { return 21 }
    @twice #p() { return 5 }
    p() { return this.#p() }
    @twice static s() { return 1 }
    @plus(1) @times(10) f = 2;
    @plus(1) static sf = 1;
    @plus(1) #pf = 1;
    pf() { return this.#pf }
    @(({ get, set }) => ({ get() { return get.call(this) + '!' }, set(v) { set.call(this, v + '?') }, init: v => v + '.' })) accessor a = 'x';
}
const c = new Changes();
print(c.m(4), c.g, c.p(), Changes.s(), c.f, Changes.sf, c.pf(), c.a, (c.a = 'y', c.a));
print(Object.keys(c), Object.getOwnPropertyNames(Changes.prototype).join());

// Initializers.
const add = id => (value, context) => context.addInitializer(function () { log.push(id, typeof this) });
@add('class') class Init {
    @add('f') f = log.push('=f');
    @add('m') m() {}
    @add('sm') static sm() {}
    @add('sf') static sf = log.push('=sf');
    @add('a') accessor a = log.push('=a');
    static { log.push('block') }
}
flush('static'); new Init(); flush('instance');

// Access to private members from outside.
let access;
class Private { @((_, context) => { access = context.access }) #x = 7; read() { return this.#x } }
const p = new Private(); access.set(p, 8);
print(access.get(p), access.has(p), access.has({}), p.read());

// Classes.
const replace = (Class, { name }) => class extends Class { get extra() { return name } };
@replace class Named { static self = Named; self() { return Named } }
print(new Named().extra, Named.self === Named, new Named().self() === Named, Named.prototype instanceof Object);
const lib = { count: 0, dec(value, context) { this.count++; return value }, get deep() { return { dec: () => {} } } };
@lib.dec @lib.deep.dec @(lib.dec) class Members { @lib.dec m() {} }
print(lib.count, (@lib.dec class {}).name === '', (@(() => {}) class Expression {}).name);

// Accessors without decorators.
class Plain { accessor x = 1; static accessor y = 2; accessor #z = 3; z() { return this.#z++ + this.#z } accessor; static accessor = 5 }
const plain = new Plain(); plain.x++; Plain.y += 2;
const { get, set } = Object.getOwnPropertyDescriptor(Plain.prototype, 'x');
print(plain.x, Plain.y, plain.z(), Object.keys(plain), Plain.accessor, get.name, set.name, get.length, set.length);

for (const [name, f] of Object.entries({
    accessor: () => get.call({}),
    result: () => { class A { @(() => 1) m() {} } },
    object: () => { class A { @(() => 1) accessor m } },
    part: () => { class A { @(() => ({ get: 1 })) accessor m } },
    'not callable': () => { class A { @(1) m() {} } },
    late: () => { let add; class A { @((_, c) => { add = c.addInitializer }) m() {} } add(() => {}) },
    initializer: () => { class A { @((_, c) => c.addInitializer(1)) m() {} } },
    'temporal dead zone': () => { @(() => Early) class Early {} },
    private: () => access.get({}),
})) { try { f(); print(name, 'ok') } catch (e) { print(name, e.name) } }

for (const source of ['@a constructor() {}', '@a static {}', 'accessor constructor', 'static accessor prototype', '@a[b] c() {} d',
    '@a() c() {}', '@a?.b c() {}', '@(a, b) c() {}', 'accessor\nx', 'accessor x() {}', '@new.target m() {}', '@a.#b m() {}', '@a.b.c(1)(2) m() {}']) {
    try { new Function('class A { ' + source + ' }'); print(JSON.stringify(source), 'valid') } catch (e) { print(JSON.stringify(source), e.name) }
}
print((@lib.dec class Text { }).toString());

// The function that runs the initializers starts where the first method does.
const none = () => {};
class First { @none m(a, b = () => a) { return [a, b(), this instanceof First].join() } @none static s() {} f = 1 }
class Second { @none static s(a) { let b = a; return () => b } @(none) m() { return super.toString === Object.prototype.toString } }
print(new First().m(1), new First().f, Second.s(5)(), new Second().m());
