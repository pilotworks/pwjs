# Roadmap

Milestones are done in order. A milestone is complete when all of its criteria are met, not after a set amount of time.

| Milestone | Contents | Status |
|---|---|---|
| M0 | Project scaffold | In progress: waiting for the first CI run |
| M1 | Core language | Done |
| M2 | Objects and prototypes | Done |
| M3 | GC, exceptions, test262 | Done |
| M4 | ES2015+ and core builtins | Done |
| M5 | Generators, Promises, async | Done |
| M6 | Modules, RegExp, Proxy, TypedArray | Done |
| M7 | Fast interpreter | Done, except for a comparison with QuickJS |
| M8 | Baseline JIT | In progress: works on ARM64, but calls still go through the interpreter, and x86-64 is missing |
| M9 | Generational GC | Done, the complete checks are still to come |
| M10 | Optimizing JIT | In progress: optimizes loops without calls. SSA and inlining are missing |

**The first usable version is the end of M6.** From M7 on, the work is performance.

## M0: Project scaffold

- Cargo workspace as described in [architecture.md](architecture.md), a CLI, and CI that runs build, test, clippy and fmt.

**Done when:** CI is green and `pwjs_cli` accepts a file.

## M1: Core language

- Lexer, parser, scope analysis, register bytecode, interpreter.
- Numbers, strings, booleans, `let`/`const`/`var`, operators, control flow, functions, closures.
- `Value` with NaN-boxing. Allocation goes through the `Gc<T>` API but nothing is collected yet.
- The CLI has `--dump-ast` and `--dump-bytecode`.

**Done when:**
- `fib(30)` and a counting closure give the right results.
- Infinite JS recursion becomes an error instead of crashing the process.
- Dedicated tests for `Value` cover NaN, `-0`, the int32 bounds and infinities.

## M2: Objects and prototypes

- Structures and transitions, dictionary mode, property descriptors, getters and setters.
- Prototype chain, `this`, `new`, arrays with all element kinds, type conversion per the spec.
- Basic `Object`, `Function` and `Array`.
- The int32 and double element kinds are left to the JIT, as they save nothing while every value takes 8 bytes anyway.

**Done when:** two objects that gain properties in the same order share a Structure, and the tests for type conversion per the spec pass.

## M3: GC, exceptions, test262

- Mark-sweep, root scanning, `RootedVec`, GC stress mode.
- `try`/`catch`/`finally`, the `Error` types, stack traces.
- `pwjs_test262` with a known-failure list and baseline comparison.

**Done when:**
- The whole test suite passes with GC stress, in both debug and release.
- A loop that allocates continuously keeps memory stable.
- test262 runs in CI and detects regressions.
- D-04 is confirmed or replaced. (Confirmed on ARM64.)

## M4: ES2015+ and core builtins

- Destructuring, spread, default parameters, template literals, full classes, `Symbol`, the iterator protocol.
- Complete `Object`, `Array`, `String`, `Number`, `Math`, `JSON`, `Date`, `Map`, `Set`, `WeakMap`, `WeakSet` and `BigInt`.

**Done when:** the matching test262 directories have no failure without a recorded reason.

## M5: Generators, Promises, async

- Generators that save their frame, Promises, the microtask queue, `async`/`await`, async generators, `for await`.

**Done when:** the test262 tests on microtask ordering pass, and abandoned generators are collected by the GC.

## M6: Modules, RegExp, Proxy, TypedArray

- ES modules, dynamic `import()`, top-level `await`.
- RegExp (requires settling D-08), Proxy and Reflect, ArrayBuffer, TypedArray, DataView, Atomics.
- A stable embedding API with examples.

**Done when:** a few popular pure-JS libraries run unmodified, and a sample Rust application embeds pwjs. (The CommonJS versions of semver, minimatch, brace-expansion, lru-cache, postcss-selector-parser, ini, diff, spdx-expression-parse, ms, cssesc, fastest-levenshtein and yallist print the same as in Node, with a small `require` from the host.)

## M7: Fast interpreter

- Inline caches for properties, calls and operators.
- Rope strings. Lazy parsing turned out not to be worth it, see D-15, and specialized opcodes are left to the JIT.

**Done when:** there is a repeatable benchmark suite, and numbers from before and after are recorded, along with a comparison with QuickJS and with JSC running without JIT.

## M8: Baseline JIT

- Code generation for ARM64, then x86-64. OSR into the middle of loops, and ICs in machine code.

**Done when:**
- test262 gives the same results with the JIT off and with every function forced through the JIT.
- Benchmarks are faster than the interpreter, without a significant startup regression.

## M9: Generational GC

- Turn on the write barrier, sticky mark bits, minor GC.

**Done when:** pause times drop on allocation-heavy benchmarks, and the heap verifier is clean under GC stress.

## M10: Optimizing JIT

- SSA IR, type speculation, inlining, deopt.

**Done when:** a mode that forces a deopt at every guard still gives correct results, and differential fuzzing between tiers has no known mismatch left.

## Main risks

| Risk | Mitigation |
|---|---|
| Missing roots that are hard to reproduce | GC stress in CI from M3 |
| Conservative stack scanning is unreliable with Rust | confirm early in M3, before writing many builtins |
| Getting drawn into performance before conformance | do not start the JIT before M7 is done |
| Deopt rebuilds the wrong frame | shared layout, and a forced-deopt mode |
| The scope of builtins is too large | prioritize with [parity.md](parity.md), defer `Intl` |
