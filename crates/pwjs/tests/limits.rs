//! Stopping scripts from outside, and the memory limit.

use std::thread;
use std::time::Duration;

use pwjs::{ErrorKind, Runtime, Value};

/// Runs a script that never ends by itself, and stops it.
#[track_caller]
fn assert_stops(source: &str) {
    for threshold in [0, 1, 100] {
        let mut runtime = Runtime::new();
        runtime.set_jit_threshold(threshold);
        let interrupt = runtime.interrupt_handle();
        let timer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            interrupt.interrupt();
        });
        let error = runtime.eval(source).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Interrupted, "{source}: {error}");
        timer.join().unwrap();
        // The runtime still works, and nothing of the script goes on.
        assert_eq!(runtime.eval("1 + 1").unwrap(), Value::Number(2.0));
    }
}

#[test]
fn loops_stop() {
    assert_stops("while (true) {}");
    assert_stops("(function () { for (let i = 0; ; i++) {} })()");
    assert_stops("let s = 0; for (let i = 0; ; i++) for (let j = 0; j < 9; j++) s += i * j;");
    assert_stops("function f(o) { o.n++; } const o = { n: 0 }; do f(o); while (true);");
}

#[test]
fn calls_stop() {
    assert_stops("function f(n) { return n < 2 ? 1 : f(n - 1) + f(n - 2); } f(90)");
    assert_stops("Array.from({ length: 4e9 }, x => x)");
    assert_stops("const f = () => Promise.resolve().then(f); f();");
    assert_stops("function* g() { while (true) yield 1; } for (const x of g()) ;");
}

#[test]
fn regular_expressions_stop() {
    let slow = |code: &str| {
        assert_stops(&format!(
            "const s = '1'.repeat(99) + 'z', r = /^(?:(\\d+)*$)$/v; {code}"
        ));
    };
    slow("r.test(s)");
    slow("r.exec(s)");
    slow("s.search(r)");
    slow("s.match(new RegExp(r, 'g'))");
    slow("s.replace(r, '')");
    slow("s.replaceAll(new RegExp(r, 'g'), () => '')");
    slow("[...s.matchAll(new RegExp(r, 'g'))]");
    slow("s.split(r)");
    slow("new RegExp(r, 'y').test(s)");
    slow("class R extends RegExp {} new R(r).test(s)");
    slow("while (true) try { r.test(s) } catch {} finally { r.test(s) }");
    // Giving up inside of these would look like a match.
    slow("/^(?!(\\d+)*$)/.test(s)");
    slow("/(?<!^x(\\d+)*)z/.test(s)");
    // These take long without going back in the pattern, or by trying one start after another.
    let long = |code: &str| assert_stops(&format!("const s = 'a'.repeat(5e6); {code}"));
    long("/(?:(?=a*)a)*/.test(s)");
    long("/a*b/.test(s)");
    long("/(?=(a*))\\1b/.test(s)");
    long("/(?:\\b){4000000000}/.test(s)");
}

#[test]
fn scripts_cannot_catch_it() {
    assert_stops("while (true) try { while (true) ; } catch { } finally { while (true) ; }");
    assert_stops(
        "const a = async () => { while (true) try { await 1; for (;;) ; } catch {} }; a();",
    );
}

#[test]
fn an_early_interrupt_stops_the_next_script() {
    let mut runtime = Runtime::new();
    runtime.interrupt_handle().interrupt();
    let error = runtime.eval("for (;;) ;").unwrap_err();
    assert_eq!(error.kind, ErrorKind::Interrupted);
}

#[track_caller]
fn assert_runs_out_of_memory(source: &str) {
    for threshold in [0, 1, 100] {
        let mut runtime = Runtime::new();
        runtime.set_gc_stress(None);
        runtime.set_jit_threshold(threshold);
        runtime.set_memory_limit(Some(20_000_000));
        let error = runtime.eval(source).unwrap_err();
        assert_eq!(error.kind, ErrorKind::OutOfMemory, "{source}: {error}");
        runtime.eval("a = null").unwrap();
        runtime.collect_garbage();
        assert!(runtime.heap_bytes() < 10_000_000);
        assert_eq!(runtime.eval("[1, 2].length").unwrap(), Value::Number(2.0));
    }
}

#[test]
fn memory_is_limited() {
    assert_runs_out_of_memory("var a = []; for (;;) a.push({ x: 1 });");
    assert_runs_out_of_memory("var a = null; for (;;) a = { a };");
    assert_runs_out_of_memory("var a = 'xy'; for (;;) a += a;");
    assert_runs_out_of_memory("var a = []; try { for (;;) a.push([1, 2, 3]); } catch { }");
    assert_runs_out_of_memory("var a = new ArrayBuffer(1e9);");
    assert_runs_out_of_memory("var a = 'x'.repeat(5e7);");
}

#[test]
fn garbage_does_not_count() {
    let mut runtime = Runtime::new();
    runtime.set_gc_stress(None);
    runtime.set_memory_limit(Some(20_000_000));
    let source = "let x; for (let i = 0; i < 1e6; i++) x = { i }; x.i";
    assert_eq!(runtime.eval(source).unwrap(), Value::Number(999_999.0));
}
