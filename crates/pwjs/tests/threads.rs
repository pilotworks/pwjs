//! Runtimes in several threads that share memory.

use std::thread;
use std::time::Duration;

use pwjs::{ErrorKind, Runtime, SharedBuffer, Value};

/// Runs `source` where `memory` is the buffer.
fn run(buffer: &SharedBuffer, source: &str) -> String {
    let mut runtime = Runtime::new();
    let define = runtime.enter(|cx| {
        let (global, object) = (cx.global(), cx.new_shared_buffer(buffer));
        cx.set(&global, "memory", object)
    });
    define.unwrap();
    runtime.eval(source).unwrap().to_string()
}

fn new_buffer(length: u32) -> SharedBuffer {
    let mut runtime = Runtime::new();
    let object = runtime.eval(&format!(
        "new SharedArrayBuffer({length}, {{ maxByteLength: 1024 }})"
    ));
    let Ok(Value::Object(object)) = object else {
        panic!("not an object");
    };
    // The memory stays when the runtime is gone.
    let buffer = runtime.enter(|cx| Ok(cx.shared_buffer(&object)));
    buffer.unwrap().expect("it is shared")
}

fn run_all(buffer: &SharedBuffer, sources: &[&'static str]) -> Vec<String> {
    thread::scope(|scope| {
        let start = |source: &&'static str| {
            let source = *source;
            scope.spawn(move || run(buffer, source))
        };
        let threads: Vec<_> = sources.iter().map(start).collect();
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect()
    })
}

#[test]
fn atomic_operations_do_not_get_lost() {
    let buffer = new_buffer(16);
    let count = "const a = new Int32Array(memory), b = new BigInt64Array(memory);
        for (let i = 0; i < 20000; i++) { Atomics.add(a, 0, 1); Atomics.sub(b, 1, 2n) } 'done'";
    assert_eq!(run_all(&buffer, &[count; 4]), ["done"; 4]);
    let result = run(
        &buffer,
        "new Int32Array(memory)[0] + ' ' + new BigInt64Array(memory)[1]",
    );
    assert_eq!(result, "80000 -160000");
}

#[test]
fn a_mutex() {
    let buffer = new_buffer(16);
    // 0 is free, 1 is taken, and 2 is taken with others waiting. Only the lock protects the
    // counter.
    let source = "
        const a = new Int32Array(memory);
        function lock() {
            let state = Atomics.compareExchange(a, 0, 0, 1);
            while (state !== 0) {
                if (state === 2 || Atomics.compareExchange(a, 0, 1, 2) !== 0) Atomics.wait(a, 0, 2);
                state = Atomics.compareExchange(a, 0, 0, 2);
            }
        }
        function unlock() {
            if (Atomics.sub(a, 0, 1) !== 1) { Atomics.store(a, 0, 0); Atomics.notify(a, 0, 1) }
        }
        for (let i = 0; i < 2000; i++) { lock(); a[1] = a[1] + 1; unlock() }
        'done'";
    assert_eq!(run_all(&buffer, &[source; 4]), ["done"; 4]);
    assert_eq!(run(&buffer, "new Int32Array(memory)[1]"), "8000");
}

#[test]
fn waiting_and_waking_up() {
    let buffer = new_buffer(16);
    let results = run_all(
        &buffer,
        &[
            "Atomics.wait(new Int32Array(memory), 0, 0)",
            // The runtime stays for as long as the other one could wake it up.
            "const a = new Int32Array(memory); while (Atomics.load(a, 1) === 0) ;
             Atomics.waitAsync(a, 0, 0).value; 'later'",
            "const a = new Int32Array(memory); let n = 0; Atomics.store(a, 1, 1);
             while (n < 2) n += Atomics.notify(a, 0); n",
        ],
    );
    assert_eq!(results, ["ok", "later", "2"]);
    let source = "const a = new Int32Array(memory);
        [Atomics.wait(a, 0, 1), Atomics.wait(a, 0, 0, 5), Atomics.notify(a, 0)].join()";
    assert_eq!(run(&buffer, source), "not-equal,timed-out,0");
}

#[test]
fn growing_is_visible_everywhere() {
    let buffer = new_buffer(4);
    let results = run_all(
        &buffer,
        &[
            "const a = new Int32Array(memory);
             Atomics.wait(a, 0, 0, 10000); a.length + ',' + a[3] + ',' + memory.growable",
            "memory.grow(16); const a = new Int32Array(memory); a[3] = 7;
             Atomics.store(a, 0, 1); Atomics.notify(a, 0); memory.byteLength",
        ],
    );
    assert_eq!(results, ["4,7,true", "16"]);
}

#[test]
fn waiting_can_be_forbidden_or_interrupted() {
    let source = "Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0)";
    let mut runtime = Runtime::new();
    runtime.set_can_block(false);
    assert_eq!(runtime.eval(source).unwrap_err().kind, ErrorKind::TypeError);

    runtime.set_can_block(true);
    let interrupt = runtime.interrupt_handle();
    let timer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(30));
        interrupt.interrupt();
    });
    let error = runtime.eval(source).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Interrupted);
    timer.join().unwrap();
    assert_eq!(runtime.eval("1 + 1").unwrap(), Value::Number(2.0));
}

/// A waiter whose runtime is gone must not count.
#[test]
fn dropped_runtimes_do_not_wait() {
    let buffer = new_buffer(4);
    run(
        &buffer,
        "Atomics.waitAsync(new Int32Array(memory), 0, 0); 0",
    );
    assert_eq!(
        run(&buffer, "Atomics.notify(new Int32Array(memory), 0)"),
        "0"
    );
}
