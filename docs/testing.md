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
| Fuzzing of the JIT | the same, for programs that nobody would write | M10 |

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

A few tests list what upper and lower case are for every character of one version of Unicode, which is 17 now. pwjs takes that from the standard library of Rust, so a newer compiler can make `string-upper-lower-mapping.js` fail. CI runs test262 with Rust 1.98.0 for that reason.

## npm packages

`compat/` compares what 32 popular packages print in pwjs and in Node, in 37 cases with three modes of the JIT each. That finds what test262 leaves out: functions with thousands of variables, large inputs, and code that a bundler or minifier wrote. It needs Node, and downloads about 200 MB:

```bash
cd compat && npm install --ignore-scripts && node build.mjs && ./run.py ../target/release/pwjs
```

On 2026-12-26 all cases were the same as in Node 24. Before that, they had found a crash of the JIT in functions with more than 4,096 registers, and that patterns with `^` tried every position of the text.

## GC stress

Run the GC before every allocation, or before every Nth when the suite is large. Run both debug and release, because the compiler keeps pointers on the stack differently in each:

```bash
PWJS_GC_STRESS=1 cargo test -p pwjs
```

```bash
PWJS_GC_STRESS=1 cargo test -p pwjs --release
```

The debug build takes long, so CI runs these as three jobs side by side on Linux: release, debug, and the module `regexp_combinations` of `library.rs` in debug. On macOS one job runs everything, as there are few machines. Keep each test to a few minutes there, because one test uses only one core.

## ASan

Ordinary tests can pass in spite of memory corruption, so run this after every change to `unsafe` code. The variable makes stable Rust accept the flag:

```bash
RUSTC_BOOTSTRAP=1 RUSTFLAGS=-Zsanitizer=address ASAN_OPTIONS=detect_stack_use_after_return=0 PWJS_JIT=1 cargo test -p pwjs -p pwjs_runtime -p pwjs_gc -p pwjs_jit --lib --tests --target aarch64-apple-darwin --target-dir target/asan
```

## Fuzzing

`fuzz/run.py` writes random programs, runs each in the interpreter and in several modes of the JIT, and compares what they print. It needs Python 3.12. With `--node`, Node has to print the same too:

```bash
fuzz/run.py --seconds 300 --node node target/release/pwjs
```

A program with a difference gets smaller until nothing more can go, and ends up in `fuzz/found`. The same seed gives the same program again, as long as `fuzz/generate.py` stays the same.

There are two kinds of programs. A third of them use many features with values of any type. The others are loops over numbers, arrays and objects with a few shapes, where only now and then something is different. **Only the second kind really tests the optimizing compiler**, as it gives up on most of the first. So after changing the generator, check that it still finds something: break the compiler on purpose, such as by leaving out the check for -0 in `MulInt`, and see whether a minute is enough. With only the first kind, five such mistakes stayed hidden. With both, each took a few seconds.

Not there yet: `cargo-fuzz` with arbitrary bytes for the parser.

Every bug found by fuzzing is reduced and added as a regression test.

## JIT modes

| Variable | Effect |
|---|---|
| `PWJS_JIT=0` | runs everything in the interpreter |
| `PWJS_JIT=1` | compiles every function before its first call |
| `PWJS_JIT_ROUNDS=30` | optimizes loops after 30 rounds in baseline code instead of 1000, and functions after 10 times as many calls |
| `PWJS_JIT_GIVE_UP=1` | makes the optimized code for each loop or unit give up at another instruction |
| `PWJS_JIT_LOG=1` | tells what gets optimized, and which guesses were wrong too often |

The tests and test262 must give the same results in every mode. Loops with random arithmetic are a good way to compare the modes with each other and with Node, as the types of variables change in ways that nobody would write.

## Benchmarks

`benches/run.py` compares engines on the programs in `benches/`, and checks that they agree on the results:

```bash
benches/run.py old=/tmp/pwjs-old new=target/release/pwjs
benches/run.py pwjs=target/release/pwjs 'jsc-nojit=env JSC_useJIT=0 jsc'
```

Compare before and after on the same machine. The numbers are the least processor time of several runs in milliseconds, including startup.

### M7

Measured on 2026-12-25 on a Mac with 8 ARM64 cores that was busy with other programs, with 3 runs each. "Before" is commit `c9639d9`, "after" is `7642943`, and JSC is the one of macOS 27.2 with `JSC_useJIT=0`. "Before" and "after" come from separate runs.

| Program | Before | After | JSC without JIT |
|---|---|---|---|
| arrays | 74 | 63 | 60 |
| closures | 42 | 35 | 45 |
| fib | 129 | 125 | 83 |
| nbody | 419 | 84 | 75 |
| polymorphic | 99 | 49 | 52 |
| properties | 269 | 42 | 41 |
| regexp | 26 | 27 | 15 |
| sort | 53 | 53 | 36 |
| strings | 297 | 34 | 23 |
| tree | 368 | 82 | 67 |

### M8 to M10

Measured on 2026-12-25 on the same machine, with 5 runs each. `m6` is commit `c9639d9`, `nojit` and `now` are `82cd4b0` with and without `PWJS_JIT=0`.

| Program | m6 | nojit | now | jsc-nojit | jsc | nojit speed | now speed | jsc-nojit speed | jsc speed |
|---|---|---|---|---|---|---|---|---|---|
| arrays | 60 | 57 | 30 | 45 | 22 | 1.07x | 2.00x | 1.34x | 2.80x |
| closures | 39 | 34 | 27 | 35 | 20 | 1.17x | 1.48x | 1.12x | 1.96x |
| fib | 112 | 112 | 84 | 74 | 16 | 1.00x | 1.33x | 1.52x | 7.16x |
| garbage | 520 | 323 | 282 | 162 | 55 | 1.61x | 1.84x | 3.21x | 9.38x |
| nbody | 345 | 69 | 36 | 61 | 17 | 4.98x | 9.62x | 5.64x | 20.21x |
| numeric | 269 | 270 | 55 | 219 | 50 | 0.99x | 4.88x | 1.23x | 5.36x |
| polymorphic | 86 | 46 | 31 | 47 | 19 | 1.90x | 2.80x | 1.84x | 4.62x |
| properties | 225 | 41 | 26 | 34 | 15 | 5.44x | 8.55x | 6.58x | 15.28x |
| regexp | 23 | 25 | 23 | 11 | 12 | 0.91x | 0.99x | 2.09x | 1.95x |
| sort | 42 | 44 | 42 | 27 | 23 | 0.96x | 0.99x | 1.55x | 1.87x |
| strings | 262 | 30 | 25 | 17 | 15 | 8.88x | 10.32x | 15.20x | 17.92x |
| tree | 270 | 72 | 46 | 61 | 22 | 3.73x | 5.86x | 4.40x | 12.36x |
| geometric mean |  |  |  |  |  | 1.95x | 2.98x | 2.67x | 6.02x |

### Calls in machine code and inlining

Measured on 2026-12-25 on the same machine, with 5 runs each. `before` is commit `d2e11b0`, `now` is `87882fa`, and `nojit` is that with `PWJS_JIT=0`.

| Program | before | now | nojit | jsc-nojit | jsc | now speed | nojit speed | jsc-nojit speed | jsc speed |
|---|---|---|---|---|---|---|---|---|---|
| arrays | 32 | 32 | 60 | 48 | 27 | 0.98x | 0.53x | 0.66x | 1.15x |
| closures | 28 | 23 | 35 | 38 | 24 | 1.21x | 0.81x | 0.75x | 1.16x |
| fib | 85 | 32 | 115 | 77 | 16 | 2.63x | 0.74x | 1.11x | 5.33x |
| garbage | 286 | 277 | 330 | 166 | 54 | 1.04x | 0.87x | 1.72x | 5.27x |
| inlining | 542 | 246 | 678 | 572 | 42 | 2.20x | 0.80x | 0.95x | 12.99x |
| nbody | 37 | 33 | 70 | 62 | 18 | 1.10x | 0.53x | 0.59x | 2.09x |
| numeric | 55 | 55 | 271 | 218 | 50 | 1.01x | 0.20x | 0.25x | 1.11x |
| polymorphic | 31 | 22 | 46 | 47 | 19 | 1.41x | 0.67x | 0.65x | 1.59x |
| properties | 27 | 14 | 41 | 35 | 15 | 1.88x | 0.65x | 0.76x | 1.76x |
| regexp | 24 | 23 | 25 | 11 | 13 | 1.00x | 0.92x | 2.05x | 1.82x |
| sort | 43 | 43 | 45 | 28 | 23 | 1.00x | 0.95x | 1.53x | 1.83x |
| strings | 26 | 28 | 30 | 18 | 16 | 0.94x | 0.87x | 1.46x | 1.66x |
| tree | 46 | 33 | 73 | 62 | 23 | 1.39x | 0.64x | 0.75x | 2.04x |
| geometric mean |  |  |  |  |  | 1.29x | 0.66x | 0.89x | 2.24x |

### Allocation in machine code

Measured on 2026-12-25 on the same machine, with 5 runs each. `before` is commit `87882fa`, `now` is `dc38ed0`, and `nojit` is that with `PWJS_JIT=0`.

| Program | before | now | nojit | jsc-nojit | jsc | now speed | nojit speed | jsc-nojit speed | jsc speed |
|---|---|---|---|---|---|---|---|---|---|
| allocation | 578 | 147 | 540 | 355 | 29 | 3.92x | 1.07x | 1.63x | 20.02x |
| arrays | 30 | 30 | 57 | 45 | 20 | 1.02x | 0.54x | 0.68x | 1.54x |
| closures | 22 | 21 | 34 | 35 | 20 | 1.01x | 0.64x | 0.62x | 1.09x |
| fib | 32 | 31 | 115 | 73 | 15 | 1.00x | 0.27x | 0.43x | 2.12x |
| garbage | 264 | 182 | 259 | 159 | 53 | 1.45x | 1.02x | 1.66x | 4.98x |
| inlining | 243 | 237 | 673 | 568 | 40 | 1.03x | 0.36x | 0.43x | 6.02x |
| nbody | 33 | 32 | 69 | 62 | 17 | 1.04x | 0.48x | 0.54x | 1.93x |
| numeric | 54 | 54 | 268 | 217 | 49 | 1.00x | 0.20x | 0.25x | 1.12x |
| polymorphic | 22 | 21 | 45 | 46 | 18 | 1.04x | 0.48x | 0.47x | 1.21x |
| properties | 14 | 13 | 40 | 33 | 14 | 1.02x | 0.34x | 0.41x | 0.97x |
| regexp | 22 | 22 | 24 | 10 | 11 | 1.01x | 0.94x | 2.16x | 2.04x |
| sort | 42 | 42 | 44 | 27 | 22 | 1.01x | 0.96x | 1.57x | 1.93x |
| strings | 26 | 26 | 28 | 17 | 15 | 1.02x | 0.92x | 1.55x | 1.80x |
| tree | 34 | 32 | 71 | 61 | 22 | 1.06x | 0.47x | 0.55x | 1.51x |
| geometric mean |  |  |  |  |  | 1.15x | 0.55x | 0.74x | 2.19x |

### The optimizing JIT with SSA

Measured on 2026-12-25 on the same machine, with 5 runs each. `before` is commit `dc38ed0`, `now` is `42bf96e`, and `nojit` is that with `PWJS_JIT=0`.

| Program | before | now | nojit | jsc-nojit | jsc | now speed | nojit speed | jsc-nojit speed | jsc speed |
|---|---|---|---|---|---|---|---|---|---|
| allocation | 207 | 126 | 735 | 477 | 44 | 1.65x | 0.28x | 0.43x | 4.68x |
| arrays | 42 | 35 | 78 | 61 | 32 | 1.19x | 0.54x | 0.69x | 1.33x |
| closures | 29 | 28 | 44 | 49 | 31 | 1.05x | 0.65x | 0.59x | 0.93x |
| fib | 42 | 41 | 145 | 97 | 24 | 1.03x | 0.29x | 0.44x | 1.79x |
| garbage | 239 | 216 | 365 | 221 | 74 | 1.11x | 0.66x | 1.08x | 3.23x |
| inlining | 301 | 35 | 860 | 720 | 55 | 8.58x | 0.35x | 0.42x | 5.50x |
| nbody | 43 | 28 | 91 | 81 | 25 | 1.54x | 0.48x | 0.54x | 1.74x |
| numeric | 68 | 56 | 335 | 268 | 64 | 1.21x | 0.20x | 0.25x | 1.06x |
| polymorphic | 28 | 28 | 58 | 61 | 26 | 1.00x | 0.48x | 0.46x | 1.05x |
| properties | 19 | 12 | 53 | 46 | 22 | 1.51x | 0.35x | 0.41x | 0.83x |
| regexp | 31 | 31 | 35 | 16 | 18 | 0.99x | 0.88x | 1.89x | 1.69x |
| sort | 56 | 54 | 60 | 41 | 36 | 1.03x | 0.94x | 1.36x | 1.54x |
| strings | 34 | 28 | 36 | 26 | 23 | 1.24x | 0.95x | 1.31x | 1.48x |
| tree | 46 | 46 | 99 | 92 | 33 | 1.00x | 0.47x | 0.51x | 1.41x |
| geometric mean |  |  |  |  |  | 1.36x | 0.49x | 0.63x | 1.69x |

### Arrays, several callees and virtual objects

Measured on 2026-12-25 on the same machine, with 4 runs each. `before` is commit `42bf96e`, and `now` is `86a9f1e` with a change to `Function.prototype.toString` that does not matter here.

| Program | before | now | jsc-nojit | jsc | now speed | jsc-nojit speed | jsc speed |
|---|---|---|---|---|---|---|---|
| allocation | 102 | 72 | 407 | 36 | 1.42x | 0.25x | 2.78x |
| arrays | 29 | 13 | 53 | 26 | 2.33x | 0.56x | 1.15x |
| closures | 23 | 25 | 40 | 26 | 0.91x | 0.57x | 0.87x |
| fib | 35 | 36 | 84 | 19 | 0.97x | 0.42x | 1.91x |
| garbage | 180 | 120 | 187 | 58 | 1.50x | 0.96x | 3.11x |
| inlining | 30 | 30 | 638 | 47 | 1.01x | 0.05x | 0.63x |
| nbody | 24 | 20 | 70 | 21 | 1.20x | 0.34x | 1.15x |
| numeric | 46 | 48 | 227 | 52 | 0.95x | 0.20x | 0.88x |
| polymorphic | 24 | 18 | 53 | 23 | 1.32x | 0.45x | 1.02x |
| properties | 10 | 10 | 39 | 18 | 1.03x | 0.26x | 0.55x |
| regexp | 26 | 27 | 14 | 14 | 0.98x | 1.87x | 1.84x |
| sort | 47 | 51 | 33 | 27 | 0.92x | 1.44x | 1.72x |
| strings | 23 | 22 | 20 | 18 | 1.05x | 1.13x | 1.29x |
| tree | 37 | 37 | 71 | 26 | 1.00x | 0.52x | 1.42x |
| geometric mean |  |  |  |  | 1.14x | 0.46x | 1.29x |

### Whole functions

Measured on 2026-12-27 on the same machine, with 5 runs each, while other programs used about half of it. `before` is commit `3d6eb3f`, and `now` is the version after it. `jsc` uses more processor time than usual here, as it compiles on other threads.

| Program | before | now | jsc | now speed | jsc speed |
|---|---|---|---|---|---|
| allocation | 62 | 64 | 31 | 0.97x | 2.00x |
| arrays | 13 | 13 | 30 | 1.00x | 0.44x |
| closures | 26 | 25 | 28 | 1.04x | 0.92x |
| fib | 38 | 30 | 28 | 1.24x | 1.36x |
| garbage | 75 | 77 | 66 | 0.97x | 1.14x |
| inlining | 32 | 30 | 46 | 1.07x | 0.69x |
| nbody | 19 | 16 | 27 | 1.18x | 0.70x |
| numeric | 48 | 49 | 56 | 0.98x | 0.85x |
| polymorphic | 17 | 17 | 20 | 1.00x | 0.84x |
| properties | 10 | 10 | 17 | 1.05x | 0.61x |
| regexp | 14 | 15 | 22 | 0.95x | 0.66x |
| sort | 23 | 25 | 37 | 0.92x | 0.62x |
| strings | 15 | 15 | 16 | 1.01x | 0.91x |
| tree | 36 | 24 | 25 | 1.48x | 1.45x |
| geometric mean |  |  |  | 1.05x | 0.87x |

Recursive functions gain most. Large programs that run for less than a second take as long as before: TypeScript, Babel, Prettier and Terser from `compat/` took 620, 1030, 240 and 180 ms, and now 550, 1040, 240 and 190 ms.

### QuickJS

Measured on 2026-12-25 on the same machine, with 4 runs each: QuickJS 2026-06-04 from Homebrew, and `now` is commit `042c775`, with and without `PWJS_JIT=0`. QuickJS has no JIT and needs far less memory and code, so `nojit` is the fair comparison.

| Program | quickjs | nojit | now | jsc-nojit | nojit speed | now speed | jsc-nojit speed |
|---|---|---|---|---|---|---|---|
| allocation | 873 | 743 | 88 | 512 | 1.18x | 9.97x | 1.71x |
| arrays | 75 | 90 | 18 | 67 | 0.83x | 4.07x | 1.13x |
| closures | 39 | 51 | 32 | 53 | 0.76x | 1.21x | 0.73x |
| fib | 84 | 166 | 47 | 107 | 0.51x | 1.78x | 0.78x |
| garbage | 315 | 405 | 164 | 249 | 0.78x | 1.92x | 1.27x |
| inlining | 736 | 754 | 30 | 622 | 0.98x | 24.80x | 1.18x |
| nbody | 66 | 80 | 20 | 66 | 0.82x | 3.28x | 1.00x |
| numeric | 244 | 295 | 49 | 239 | 0.83x | 4.96x | 1.02x |
| polymorphic | 50 | 70 | 24 | 73 | 0.72x | 2.09x | 0.69x |
| properties | 53 | 61 | 14 | 50 | 0.88x | 3.76x | 1.07x |
| regexp | 22 | 41 | 37 | 19 | 0.55x | 0.60x | 1.16x |
| sort | 38 | 71 | 67 | 48 | 0.53x | 0.56x | 0.79x |
| strings | 21 | 40 | 30 | 28 | 0.53x | 0.70x | 0.75x |
| tree | 110 | 110 | 55 | 108 | 1.00x | 1.99x | 1.02x |
| geometric mean |  |  |  |  | 0.75x | 2.43x | 0.99x |

Again with commit `9c226ed`, after shortcuts for regular expressions and sorting and a faster hash function for property keys, with 5 runs each. Other programs were running at the same time, so the times are only good for comparing the columns:

| Program | quickjs | nojit | now | nojit speed | now speed |
|---|---|---|---|---|---|
| allocation | 727 | 559 | 63 | 1.30x | 11.49x |
| arrays | 45 | 64 | 12 | 0.71x | 3.76x |
| closures | 28 | 37 | 24 | 0.75x | 1.18x |
| fib | 61 | 121 | 34 | 0.51x | 1.82x |
| garbage | 224 | 237 | 67 | 0.95x | 3.34x |
| inlining | 688 | 720 | 29 | 0.96x | 23.74x |
| nbody | 66 | 78 | 19 | 0.85x | 3.54x |
| numeric | 250 | 294 | 49 | 0.85x | 5.08x |
| polymorphic | 37 | 51 | 18 | 0.72x | 2.04x |
| properties | 41 | 46 | 11 | 0.89x | 3.80x |
| regexp | 16 | 18 | 16 | 0.89x | 1.04x |
| sort | 30 | 26 | 24 | 1.15x | 1.27x |
| strings | 15 | 24 | 18 | 0.61x | 0.84x |
| tree | 69 | 82 | 39 | 0.84x | 1.79x |
| geometric mean |  |  |  | 0.83x | 2.82x |
