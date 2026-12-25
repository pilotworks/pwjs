# Testing

The testing strategy. Not all tools described here exist yet; the "From" column gives the milestone that introduces each one.

| Layer | What it catches | From |
|---|---|---|
| Unit tests | logic within each crate | M0 |
| AST and bytecode snapshots | unintended frontend changes | M1 |
| Parser fuzzing | crashes, hangs, stack overflows | M1 |
| Full test262 | spec violations | M3 |
| GC stress | missing roots, missing `Trace` | M3 |
| ASan | memory errors | M1 |
| Benchmarks | slowdowns | M7 |
| Cross-tier comparison | JIT results that differ from the interpreter | M8 |

## test262

The tests are not part of this repo. Get the version that the lists are for with:

```bash
git clone --depth 1 https://github.com/tc39/test262.git
```

If upstream has moved on since, fetch the commit in `crates/pwjs_test262/revision.txt` instead, as the CI workflow does. Then run all tests, or only those whose path contains one of the arguments:

```bash
cargo run --release -p pwjs_test262
```

```bash
cargo run --release -p pwjs_test262 -- language/statements/for-in
```

- Each test runs in a new runtime, inside a child process with a timeout. A crash only fails one test.
- Tests without a restricting flag run in both sloppy and strict mode.
- `--failures` prints why tests fail, `--unsupported` counts which features they need.

A test ends up in one of four groups:

| Group | Meaning |
|---|---|
| passed | |
| failed | has to be in `known-failures.txt`, with a reason |
| unsupported | the engine reported that it does not support something yet |
| skipped | not run, because of its path, a flag or a feature. The reasons are in `skip.txt` |

The run fails in two cases, and so does CI:
- a test outside the list of known failures fails;
- a test on the list does not fail anymore, which forces the list to be cleaned up.

`--update` rewrites the list. New entries get the reason `unclassified`, to be replaced by hand.

When a feature is added, remove it from `skip.txt` and from `MISSING_GLOBALS` in `worker.rs`. When updating to a newer test262, change `revision.txt` in the same commit as the lists, and nothing else.

## GC stress

Run the GC before every allocation, or before every Nth when the suite is large. Run both debug and release, because the compiler keeps pointers on the stack differently in each:

```bash
PWJS_GC_STRESS=1 cargo test -p pwjs
```

```bash
PWJS_GC_STRESS=1 cargo test -p pwjs --release
```

## ASan

Ordinary tests can pass in spite of memory corruption, so run this after every change to `unsafe` code. The variable makes stable Rust accept the flag:

```bash
RUSTC_BOOTSTRAP=1 RUSTFLAGS=-Zsanitizer=address ASAN_OPTIONS=detect_stack_use_after_return=0 cargo test -p pwjs -p pwjs_runtime -p pwjs_gc --lib --tests --target aarch64-apple-darwin --target-dir target/asan
```

## Fuzzing

1. **Parser**: `cargo-fuzz` with arbitrary bytes. It must not panic or hang.
2. **Whole engine**: generate valid JS programs, possibly with Fuzzilli from M7.
3. **Differential**: run the same program in the interpreter, baseline and optimizing tiers. The results must match. V8 or JSC can be added to the comparison, after excluding behavior the spec leaves open.

Every bug found by fuzzing is reduced and added as a regression test.

## JIT modes

- Force compilation of every function on its first call.
- Force a deopt at every guard.
- Turn the JIT off completely.

test262 must give the same results in every mode.

## Benchmarks

- Micro: calls, property access, arithmetic, string concatenation, allocation.
- Macro: an existing suite such as JetStream, limited to the parts that run outside a browser.
- Record the machine, version, number of runs and variance. Compare before and after on the same machine.
- Measure startup time and peak memory separately, not just peak speed once warm.
