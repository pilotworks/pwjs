//! Garbage collection. Setting `PWJS_GC_STRESS=1` runs all other tests as a check
//! for missing roots, see `docs/testing.md`.

use pwjs::Runtime;

fn eval(runtime: &mut Runtime, source: &str) -> String {
    match runtime.eval(source) {
        Ok(value) => value.to_string(),
        Err(err) => panic!("{source}: {err}"),
    }
}

/// Runs a script that creates far more garbage than may stay in memory.
#[track_caller]
fn assert_stable(source: &str) {
    assert_stays_below(source, 12_000_000);
}

#[track_caller]
fn assert_stays_below(source: &str, limit: usize) {
    let mut runtime = Runtime::new();
    // Collecting at every allocation would take too long here.
    runtime.set_gc_stress(None);
    eval(&mut runtime, "var i, x;");
    runtime.collect_garbage();
    let before = runtime.heap_bytes();
    eval(&mut runtime, source);
    // The budget is 8 MB. Without a collection, this would be well above 12 MB.
    assert!(
        runtime.heap_bytes() < limit,
        "{source}: {}",
        runtime.heap_bytes()
    );
    eval(&mut runtime, "x = undefined");
    runtime.collect_garbage();
    let after = runtime.heap_bytes();
    assert!(after < before + 100_000, "{source}: {before} -> {after}");
}

#[test]
fn garbage_is_freed_while_a_script_runs() {
    for source in [
        "for (i = 0; i < 1e5; i++) x = { a: i, b: { c: i } }",
        "for (i = 0; i < 1e5; i++) x = [i, [i]]",
        "for (i = 0; i < 1e5; i++) x = () => i",
        "for (i = 0; i < 3e5; i++) x = 'a' + i",
        "for (let j = 0; j < 1e5; j++) x = () => j",
        // Memory outside the cells counts as well.
        "for (i = 0; i < 400; i++) { x = []; for (let j = 0; j < 5e3; j++) x.push(j) }",
        // Cycles, and functions with their prototypes.
        "for (i = 0; i < 5e4; i++) { x = function () {}; x.prototype.self = x }",
    ] {
        assert_stable(source);
    }
}

#[test]
fn property_names_and_structures_are_freed() {
    // Each name is new, and so is the structure that it leads to.
    assert_stable("for (i = 0; i < 1e5; i++) { x = {}; x['key' + i] = i }");
    assert_stable("for (i = 0; i < 5e4; i++) x = Object.create({ i })");
}

#[test]
fn symbols_and_iterators_are_freed() {
    assert_stable("for (i = 0; i < 1e5; i++) { x = {}; x[Symbol('key' + i)] = i }");
    assert_stable("for (i = 0; i < 1e5; i++) x = [i][Symbol.iterator]()");
    assert_stable("for (i = 0; i < 5e4; i++) { var [a, ...b] = 'abc'; x = { a, ...b } }");
}

#[test]
fn registered_symbols_survive() {
    let mut runtime = Runtime::new();
    eval(&mut runtime, "var o = { [Symbol.for('a')]: 1 }");
    runtime.collect_garbage();
    assert_eq!(eval(&mut runtime, "o[Symbol.for('a')]"), "1");
}

#[test]
fn reachable_objects_survive() {
    let mut runtime = Runtime::new();
    let source = "
        var list = null, map = {}, closures = [];
        for (let i = 0; i < 300; i++) {
            list = { i, next: list };
            map['k' + i % 50] = [i, 'v' + i];
            if (i % 10 == 0) closures.push(() => i + map['k' + i % 50][1]);
        }
        function check() {
            var n = 0, text = '';
            for (var node = list; node; node = node.next) n += node.i;
            for (var k in map) text += k + map[k];
            for (var i = 0; i < closures.length; i++) text += closures[i]();
            return n + text.length + text.slice;
        }
        function sum() { var n = 0; for (var l = list; l; l = l.next) n += l.i; return n }
        var first = JSONish();
        function JSONish() {
            var text = '';
            for (var k in map) text += k + ':' + map[k].join() + ';';
            return text + closures.map(f => f()).join() + sum();
        }";
    eval(&mut runtime, source);
    for _ in 0..3 {
        runtime.collect_garbage();
        assert_eq!(
            eval(&mut runtime, "first === JSONish() && sum() === 44850"),
            "true"
        );
    }
}

#[test]
fn every_kind_of_object_survives() {
    let mut runtime = Runtime::new();
    runtime.define_function("host", |_, _| Ok(pwjs::Value::Undefined));
    let source = "
        var args = (function (a) { return arguments })({ v: 1 }, { v: 2 });
        var bound = (function (a, b) { return this.v + a.v + b.v }).bind({ v: 1 }, { v: 2 });
        var getter = { get x() { return this.y.v }, y: { v: 3 } };
        var wrapped = Object('text'), frozen = Object.freeze([{ v: 4 }]);
        var sparse = []; sparse[1e6] = { v: 5 };
        var proto = Object.create({ inherited: { v: 6 } });
        var named = { ['computed' + 1]: () => 1 };
        let lexical = { v: 7 };
        var map = new Map([[{ k: 1 }, { v: 1 }]]), set = new Set([['s']]), big = 2n ** 80n;
        var entries = map.entries(), lazy = [{ v: 2 }].values().map(o => o.v);
        class Base { m() { return { v: 8 } } }
        class Class extends Base {
            ['f' + 1] = { v: 9 };
            #p = { v: 0 };
            #q() { return this.#p.v }
            get r() { return this.#q() + super.m().v }
        }";
    eval(&mut runtime, source);
    runtime.collect_garbage();
    let check = "
        '' + args[0].v + args[1].v + bound({ v: 3 }) + getter.x + wrapped + frozen[0].v
           + sparse[1e6].v + proto.inherited.v + named.computed1.name + lexical.v + typeof host
           + new Class().f1.v + new Class().r
           + [...map.keys()][0].k + entries.next().value[1].v + [...set][0][0] + lazy.next().value
           + big";
    assert_eq!(
        eval(&mut runtime, check),
        "1263text456computed17function9811s21208925819614629174706176"
    );
}

#[test]
fn weak_collections_let_go_of_their_entries() {
    let mut runtime = Runtime::new();
    let source = "
        var map = new WeakMap(), keep = {}, chain = {};
        // The first key leads to the second one, which is only reachable that way.
        (function () { var next = {}; map.set(chain, next); map.set(next, { v: 'end' }) })();
        map.set(keep, { v: 'kept' });
        (function () { for (var i = 0; i < 1000; i++) map.set({}, new Array(1000).fill(i)) })();
        // A value that leads to its own key does not keep it alive.
        (function () { for (var i = 0; i < 1000; i++) { let k = {}; map.set(k, [k, new Array(1000).fill(i)]) } })()";
    runtime.set_gc_stress(None);
    eval(&mut runtime, source);
    runtime.collect_garbage();
    assert!(runtime.heap_bytes() < 2_000_000, "{}", runtime.heap_bytes());
    let check = "map.get(keep).v + map.get(map.get(chain)).v";
    assert_eq!(eval(&mut runtime, check), "keptend");
}

#[test]
fn deleted_elements_and_properties_are_let_go() {
    let mut runtime = Runtime::new();
    runtime.set_gc_stress(None);
    eval(&mut runtime, "var o = {}, a = [], i");
    runtime.collect_garbage();
    let before = runtime.heap_bytes();
    eval(
        &mut runtime,
        "for (i = 0; i < 1e4; i++) { o['k' + i] = [i]; a.push([i]) }",
    );
    runtime.collect_garbage();
    assert!(runtime.heap_bytes() > before + 1_000_000);
    eval(
        &mut runtime,
        "for (i = 0; i < 1e4; i++) delete o['k' + i]; a.length = 0",
    );
    runtime.collect_garbage();
    assert!(
        runtime.heap_bytes() < before + 100_000,
        "{}",
        runtime.heap_bytes()
    );
}

#[test]
fn collection_works_from_deep_within_native_code() {
    let mut runtime = Runtime::new();
    runtime.set_gc_stress(Some(1));
    // The arrays being built and sorted are only in native frames.
    let source = "
        function nest(n) {
            return n ? [n, n + 1].map(x => ({ x, inner: nest(n - 1) })) : [];
        }
        function depth(a) { return a.length ? 1 + depth(a[1].inner) : 0 }
        var words = ['pear', 'fig', 'apple'].map(w => ({ toString() { return w + '' } }));
        depth(nest(5)) + words.sort().join() + Object.entries({ a: {}, b: [] }).length";
    assert_eq!(eval(&mut runtime, source), "5apple,fig,pear2");
}

#[test]
fn weak_references_do_not_keep_their_target() {
    let mut runtime = Runtime::new();
    runtime
        .eval(
            "var log = [], kept = {}, refs = [new WeakRef(kept)];
             var registry = new FinalizationRegistry(held => log.push(held));
             registry.register(kept, 'kept');
             (() => {
                 for (let i = 0; i < 100; i++) {
                     let target = { i };
                     refs.push(new WeakRef(target));
                     registry.register(target, i, i < 50 ? target : undefined);
                 }
             })()",
        )
        .unwrap();
    runtime.collect_garbage();
    let alive = "refs.filter(ref => ref.deref() !== undefined).length";
    let alive = runtime.eval(alive).unwrap().to_string();
    // The stack may still hold a few of the addresses.
    assert!((1..10).contains(&alive.parse().unwrap()), "{alive}");
    // Callbacks run after a script.
    runtime.eval("0").unwrap();
    let source = "log.length > 90 && !log.includes('kept') && refs[0].deref() === kept";
    assert_eq!(runtime.eval(source).unwrap().to_string(), "true");
}

#[test]
fn buffers_count_as_garbage() {
    // 300 MB in all. Buffers that the stack still refers to in a collection get old, and stay
    // until the next major one. So there can be 16 MB of old ones and 8 MB of new ones, and what
    // the last allocation is over that.
    const LIMIT: usize = 26_000_000;
    assert_stays_below("for (i = 0; i < 3000; i++) x = new Uint8Array(1e5)", LIMIT);
    assert_stays_below(
        "for (i = 0; i < 300; i++) { x = new ArrayBuffer(8, { maxByteLength: 1e6 }); x.resize(1e6) }",
        LIMIT,
    );
}

#[test]
fn old_objects_get_new_ones_from_machine_code() {
    let mut runtime = Runtime::new();
    // There have to be many objects between two collections, so that machine code allocates
    // them until one is due.
    runtime.set_gc_stress(None);
    let source = "
        function Node(value, next) { this.value = value; this.next = next; }
        function run() {
            const old = { list: null, last: null };
            for (let i = 0; i < 300000; i++) {
                old.list = { value: i, next: i & 63 ? old.list : null };
                old.last = new Node(i, i & 63 ? old.last : null);
            }
            let sum = 0;
            for (let node = old.list; node; node = node.next) sum += node.value;
            for (let node = old.last; node; node = node.next) sum -= node.value;
            return [sum, old.list.value, old.last.value].join();
        }
        run()";
    assert_eq!(eval(&mut runtime, source), "0,299999,299999");
}
