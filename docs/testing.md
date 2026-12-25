# Testing

The testing strategy. Not all tools described here exist yet; the "From" column gives the milestone that introduces each one.

| Layer | What it catches | From |
|---|---|---|
| Unit tests | logic within each crate | M0 |
| AST and bytecode snapshots | unintended frontend changes | M1 |
| Parser fuzzing | crashes, hangs, stack overflows | M1 |
| test262, parse only | syntax wrongly accepted or rejected | M1 |
| Full test262 | spec violations | M3 |
| GC stress | missing roots, missing `Trace` | M3 |
| ASan | memory errors | M1 |
| Benchmarks | slowdowns | M7 |
| Cross-tier comparison | JIT results that differ from the interpreter | M8 |

## test262

- Pin a specific commit and update it in a separate change.
- Each test runs in a fresh context with a timeout. Run in a child process so that one crash does not ruin the whole run.
- Tests without a restricting flag must run in both sloppy and strict mode.
- Read `features` in the metadata to skip features that are not implemented.

The known-failure list lives in the repo, with a reason on every line. CI fails in two cases:
- a test outside the list fails;
- a test on the list passes, which forces the list to be cleaned up.

Parse-only mode is usable from M1, because negative syntax tests do not need the JS harness.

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
