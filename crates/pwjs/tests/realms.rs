//! Several realms in one runtime, and `Atomics.waitAsync`.

use pwjs::{ErrorKind, Runtime};

/// Runs a script where `other` is the global object of another realm.
#[track_caller]
fn assert_true(source: &str) {
    for threshold in [0, 1, 100] {
        let mut runtime = Runtime::new();
        runtime.set_jit_threshold(threshold);
        runtime
            .enter(|cx| {
                let (global, other) = (cx.global(), cx.new_realm()?);
                cx.set(&global, "other", other)
            })
            .unwrap();
        let result = runtime.eval(source);
        let text = result.map(|value| value.to_string());
        assert_eq!(text.as_deref(), Ok("true"), "{threshold}: {source}");
    }
}

#[test]
fn realms_have_their_own_builtins() {
    assert_true("other !== globalThis && other.Array !== Array && other.globalThis === other");
    assert_true("other.eval('[]') instanceof other.Array && !(other.eval('[]') instanceof Array)");
    assert_true("Array.isArray(other.eval('[]')) && other.Symbol.iterator === Symbol.iterator");
    assert_true("other.Symbol.for('a') === Symbol.for('a')");
    assert_true("other.eval('var x = 1; let y = 2; this').x === 1 && typeof x === 'undefined'");
    assert_true("other.z = 3; other.eval('z') === 3 && delete other.z && !('z' in other)");
}

#[test]
fn functions_keep_their_realm() {
    assert_true("var name = 'a'; other.eval('var name = \"b\"; () => name')() === 'b'");
    assert_true("other.eval('(function () { return this })')() === other");
    assert_true(
        "let e; try { other.eval('(() => null.x)')() } catch (error) { e = error }
        e instanceof other.TypeError && !(e instanceof TypeError)",
    );
    assert_true(
        "const F = new other.Function(); F.prototype = null;
        Object.getPrototypeOf(Reflect.construct(Map, [], F)) === other.Map.prototype",
    );
    assert_true(
        "Object.getPrototypeOf(other.eval('(class {})').prototype) === other.Object.prototype",
    );
}

/// Machine code calls into the other realm and is called back.
#[test]
fn calls_between_realms() {
    assert_true(
        "var k = 1;
        const add = other.eval('var k = 100; (f, x) => f(x) + k');
        const twice = x => 2 * x + k;
        const own = (f, x) => f(x) + k;
        let sum = 0;
        for (let i = 0; i < 1500; i++) {
            sum += add(twice, i) + own(i % 2 ? add.bind(null, twice) : twice, i);
        }
        sum === 1500 * 1499 * 2 + 1500 * 103 + 750 * 100",
    );
    assert_true(
        "const { Point } = other.eval('({ Point: class { constructor(x) { this.x = x } } })');
        class Point3 extends Point { constructor(x) { super(x); this.y = 1 } }
        let sum = 0;
        for (let i = 0; i < 1500; i++) sum += new Point(i).x + new Point3(i).y;
        sum === 1500 * 1499 / 2 + 1500",
    );
    assert_true(
        "const numbers = other.eval('var end = 1500; (function* () { for (let i = 0; i < end; i++) yield i })');
        let sum = 0;
        for (const x of numbers()) sum += x;
        sum === 1500 * 1499 / 2",
    );
    assert_true(
        "const fail = other.eval('x => { if (x > 1400) throw new RangeError; return x }');
        let caught = 0;
        for (let i = 0; i < 1500; i++) {
            try { fail(i) } catch (e) { caught += e instanceof other.RangeError }
        }
        caught === 99 && [] instanceof Array",
    );
}

#[test]
fn recursion_between_realms_ends() {
    assert_true(
        "const call = other.eval('f => f()');
        const f = () => call(f);
        let e; try { f() } catch (error) { e = error }
        (e instanceof RangeError || e instanceof other.RangeError) && [] instanceof Array",
    );
}

fn eval_later(source: &str) -> String {
    let mut runtime = Runtime::new();
    runtime
        .eval("var log = []; const a = new Int32Array(new SharedArrayBuffer(16));")
        .unwrap();
    runtime.eval(source).unwrap();
    runtime.eval("log.join()").unwrap().to_string()
}

#[test]
fn waiting_without_blocking() {
    let source = "
        const w = i => Atomics.waitAsync(a, i, 0);
        w(1).value.then(r => log.push('first ' + r));
        w(1).value.then(r => log.push('second ' + r));
        w(2).value.then(r => log.push('never'));
        log.push(Atomics.notify(a, 1, 1), Atomics.notify(a, 1), Atomics.notify(a, 0));";
    assert_eq!(eval_later(source), "1,1,0,first ok,second ok");
    let source = "
        for (const ms of [30, 1, 0]) {
            const { async, value } = Atomics.waitAsync(a, 0, 0, ms);
            if (async) value.then(r => log.push(ms + r)); else log.push(value);
        }
        log.push(Atomics.waitAsync(a, 0, 5).value);";
    assert_eq!(
        eval_later(source),
        "timed-out,not-equal,1timed-out,30timed-out"
    );
    // Also if both are late already.
    let busy = format!("{source} const start = Date.now(); while (Date.now() < start + 40) ;");
    let expected = "timed-out,not-equal,1timed-out,30timed-out";
    assert_eq!(eval_later(&busy), expected);
}

#[test]
fn timeouts_can_be_interrupted() {
    let mut runtime = Runtime::new();
    let interrupt = runtime.interrupt_handle();
    let timer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(30));
        interrupt.interrupt();
    });
    let source = "Atomics.waitAsync(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1e6)";
    let error = runtime.eval(source).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Interrupted);
    timer.join().unwrap();
}
