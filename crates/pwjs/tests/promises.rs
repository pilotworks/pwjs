//! Promises, async functions and async generators.

use std::cell::RefCell;
use std::rc::Rc;

use pwjs::Runtime;

/// Runs a script with its microtasks, and compares what it prints with Node.
#[track_caller]
fn assert_prints(source: &str, expected: &str) {
    let lines = Rc::new(RefCell::new(Vec::new()));
    let sink = lines.clone();
    let mut runtime = Runtime::new();
    runtime.define_print("print", move |line| sink.borrow_mut().push(line.to_owned()));
    runtime.eval(source).unwrap();
    let lines = lines.borrow().join("\n");
    assert_eq!(lines, expected.trim_end());
}

#[test]
fn everything_together() {
    assert_prints(
        include_str!("scripts/async.js"),
        include_str!("scripts/async.txt"),
    );
}

#[test]
fn promises() {
    assert_prints(
        include_str!("scripts/promises.js"),
        include_str!("scripts/promises.txt"),
    );
}

#[test]
fn microtasks_run_after_the_script_even_if_it_throws() {
    let mut runtime = Runtime::new();
    let source = "var log = []; Promise.resolve().then(() => log.push(1)); throw 2";
    assert!(runtime.eval(source).is_err());
    assert_eq!(runtime.eval("log.length").unwrap().to_string(), "1");
}

#[test]
fn unhandled_rejections_are_reported_once() {
    let mut runtime = Runtime::new();
    runtime
        .eval("Promise.reject(new TypeError('a')); Promise.reject(1).catch(() => {}); (async () => { throw 'b' })()")
        .unwrap();
    let errors = runtime.take_unhandled_rejections();
    let errors: Vec<_> = errors.iter().map(ToString::to_string).collect();
    assert_eq!(errors, ["TypeError: a", "uncaught exception: b"]);
    assert!(runtime.take_unhandled_rejections().is_empty());
}

#[test]
fn abandoned_coroutines_are_collected() {
    let mut runtime = Runtime::new();
    runtime.set_gc_stress(None);
    runtime.eval("function* g(a) { yield a } async function f(a) { await new Promise(() => {}); return a }").unwrap();
    runtime.collect_garbage();
    let before = runtime.heap_bytes();
    let source = "for (let i = 0; i < 2000; i++) { g(new Array(100).fill(i)).next(); f(new Array(100).fill(i)) }";
    runtime.eval(source).unwrap();
    runtime.collect_garbage();
    let after = runtime.heap_bytes();
    assert!(after < before + 100_000, "{before} {after}");
}
