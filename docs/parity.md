# Parity

Feature coverage of pwjs against ECMAScript, V8 and JSC.

**Currently the language and its builtins run (M1 to M6), except for a few of the newer features listed below.** The milestones in the tables come from the [roadmap](roadmap.md).

## Legend

| Symbol | Meaning |
|---|---|
| ⬜ | not started |
| 🟡 | partial, with the missing part in the notes column |
| ✅ | done: the related test262 directories pass, except for known failures with a reason |
| ⛔ | deliberately not planned |

V8 and JSC both support nearly all of ES2024, so the tables mention them only where they differ.

## Syntax and semantics

| Feature | Milestone | pwjs | Notes |
|---|---|---|---|
| Variables, operators, control flow | M1 | 🟡 | test262 passes, apart from tests that need later features |
| Functions, arrow functions, closures | M1 | 🟡 | test262 passes, apart from tests that need later features |
| `let`/`const` and TDZ | M1 | 🟡 | test262 passes, apart from tests that need later features |
| Automatic semicolon insertion | M1 | ✅ | |
| Strict mode and sloppy mode | M1 | 🟡 | test262 passes, apart from tests that need later features |
| Object literals, getters/setters | M2 | 🟡 | test262 passes, apart from tests that need later features |
| `this`, `new`, `new.target`, prototypes | M2 | 🟡 | test262 passes, apart from tests that need later features |
| Optional chaining, `??`, logical assignment | M2 | 🟡 | test262 passes, apart from tests that need later features |
| `for...in` | M2 | 🟡 | test262 passes, apart from tests that need later features |
| `throw`, `try`/`catch`/`finally` | M3 | 🟡 | test262 passes, apart from tests that need later features |
| Destructuring, spread, default and rest parameters | M4 | 🟡 | test262 passes, apart from tests that need later features |
| Template literals, tagged templates | M4 | 🟡 | test262 passes, apart from tests that need later features |
| Classes, `super`, private members, static blocks | M4 | 🟡 | test262 passes, apart from tests that need later features. Private members cannot be added to a non-extensible object, which is still a [proposal](https://github.com/tc39/proposal-nonextensible-applies-to-private) but in test262 |
| `for...of`, the iterator protocol | M4 | 🟡 | test262 passes, apart from tests that need later features |
| BigInt | M4 | 🟡 | test262 passes, apart from tests that need later features |
| `with`, direct `eval` | M4 | 🟡 | test262 passes, apart from tests that need later features |
| Annex B | M4 | 🟡 | test262 passes, apart from `document.all` and tests that need later features |
| Generators | M5 | 🟡 | test262 passes, apart from tests that need later features |
| `async`/`await`, async generators | M5 | 🟡 | test262 passes, apart from tests that need later features |
| ES modules, `import()`, top-level `await` | M6 | 🟡 | test262 passes, apart from tests that need later features |
| Import attributes, JSON modules | M6 | ✅ | |

## Builtins

| Group | Milestone | pwjs | Notes |
|---|---|---|---|
| `Object`, `Function` | M2–M4 | 🟡 | complete; test262 passes, apart from tests that need later features |
| `Array` | M2–M4 | 🟡 | complete; test262 passes, apart from tests that need later features |
| `Error` and its subclasses, `cause` | M3 | 🟡 | complete; test262 passes, apart from tests that need later features |
| `Symbol` | M4 | 🟡 | complete; test262 passes, apart from tests that need later features |
| `String` | M4 | 🟡 | complete |
| `Number`, `Math` | M4 | 🟡 | complete |
| `JSON` | M4 | 🟡 | complete, with `rawJSON` and the source text for revivers; test262 passes, apart from tests that need later features |
| `Date` | M4 | 🟡 | complete. `toString` shows the IANA name of the time zone |
| `Map`, `Set`, `WeakMap`, `WeakSet` | M4 | 🟡 | complete, with `getOrInsert`; test262 passes, apart from tests that need later features |
| `Object.groupBy`, `Map.groupBy` | M4 | ✅ | |
| Iterator helpers | M4 | 🟡 | complete, with `Iterator.concat`; test262 passes, apart from tests that need later features |
| `Set` operations | M4 | 🟡 | complete; test262 passes, apart from tests that need later features |
| `Promise` | M5 | 🟡 | complete, including `withResolvers`, `try` and `AggregateError`; test262 passes, apart from tests that need later features |
| `RegExp` | M6 | 🟡 | complete, with the `v` flag, named groups and lookbehind. test262 passes, apart from tests that need later features. The engine is a changed copy of `regress`, see D-08 |
| `RegExp.escape`, pattern modifiers | M6 | ✅ | |
| `Proxy`, `Reflect` | M6 | 🟡 | complete; test262 passes, apart from tests that need later features |
| `ArrayBuffer`, `TypedArray`, `DataView` | M6 | 🟡 | complete, with resizable buffers and `Float16Array`; test262 passes, apart from tests that need later features. A buffer has less than 4 GiB |
| `SharedArrayBuffer`, `Atomics` | M6 | 🟡 | complete, also between runtimes in different threads. test262 passes, apart from tests that need later features |
| `WeakRef`, `FinalizationRegistry` | M6 | 🟡 | complete; callbacks run after a script or job. As the GC scans the native stack conservatively, a target can stay longer than expected |

## Newer features

Standardization status and V8/JSC support change quickly for this group. Check the [TC39 proposal list](https://github.com/tc39/proposals) before starting on one.

| Feature | Milestone | pwjs |
|---|---|---|
| `Array.fromAsync` | after M6 | ✅ |
| `Error.isError`, `Math.sumPrecise` | after M6 | ✅ |
| `Uint8Array` to and from base64 and hex | after M6 | ✅ |
| `using`, `await using` | after M6 | ✅ |
| `Temporal` | after M6 | ✅ with the calendars of ICU4X |
| `Intl` (ECMA-402) | after M6 | 🟡 all classes, as the feature `intl` of the crate. Nine tests fail because of gaps in ICU4X, see [D-09](decisions.md) |
| Decorators, `accessor` | after M10 | ✅ without `context.metadata`, which is a proposal of its own |

## Differences between V8 and JSC

| Topic | V8 | JSC | pwjs plan |
|---|---|---|---|
| Proper tail calls in strict mode | no | yes | yes, between JS functions of one realm. Frames go away only once the stack fills up, see D-18 |
| `error.stack` format | V8 style | JSC style | V8 style, because many tools parse it. Has no entries for native functions |
| `Error.captureStackTrace` | yes | yes | yes |
| Assigning to a pattern with members as targets, from `null` | evaluates the targets first | not checked | throws first, as in the spec |
| `...rest` in an array pattern after the iterator is done | calls `next` again | not checked | does not, as in the spec |
| `var arguments` with a default parameter | starts as `undefined` | not checked | starts as the `arguments` object, as in the spec |
| `extends` something that is not a constructor | throws after evaluating the keys of the class | throws first | throws first, as in the spec |
| `super(...iterable)` if the parent has no constructor of its own, or is `null` | does not iterate | iterates | iterates, as in the spec |
| `a?.b.#c = 1` | accepted | syntax error | syntax error, as in the spec |
| Order of global functions and `var`s in `for...in` | as in the source | not checked | functions first, as in the spec |

In strict mode, `missing = value` looks up the variable only after evaluating the value. The spec wants it before, which makes a difference if the value creates the variable. This is the only known failure in test262 that is not about a missing feature.

`error.stack` is not fully standardized, so test262 is not used to judge it.

## Architecture and performance

| Item | V8 | JSC | pwjs | Milestone | Status |
|---|---|---|---|---|---|
| Bytecode | register + accumulator | register | register | M1 | ✅ |
| Value | pointer tagging | NaN-boxing | NaN-boxing | M1 | ✅ |
| Hidden class | Map | Structure | Structure | M2 | ✅ |
| Inline cache | yes | yes | yes | M7 | ✅ |
| Baseline JIT | Sparkplug | Baseline | yes, only on ARM64 so far | M8 | 🟡 |
| Mid-tier JIT | Maglev | DFG | no | | ⛔ |
| Optimizing JIT | TurboFan | FTL | yes, only for loops so far | M10 | 🟡 |
| Generational GC | yes, moving | yes, non-moving | yes, non-moving | M9 | ✅ |
| Concurrent GC | yes | yes | unscheduled | | ⬜ |
| Background-thread JIT | yes | yes | unscheduled | | ⬜ |

## Out of scope

| Item | Reason |
|---|---|
| Web APIs, Node APIs | the host's responsibility |
| WebAssembly ⛔ | needs its own pipeline; the host can use Wasmtime |
| Inspector protocol | to be considered after M6 |

## test262 results

Each update adds a row, including the commit of the test262 suite because the number of tests changes over time. Every test counts once for each mode it runs in. `docs/testing.md` explains the groups.

| Date | pwjs | test262 | Total | Passed | Failed | Unsupported | Skipped |
|---|---|---|---|---|---|---|---|
| 2026-12-25 | end of M3 | `3bdf15a6` | 103,970 | 20,892 (20.1%) | 197 | 11,447 | 71,434 |
| 2026-12-25 | M4: destructuring, spread, symbols, iterators | `3bdf15a6` | 103,970 | 26,274 (25.3%) | 161 | 7,800 | 69,735 |
| 2026-12-25 | M4: classes | `3bdf15a6` | 103,970 | 33,930 (32.6%) | 179 | 5,235 | 64,626 |
| 2026-12-25 | M4: templates, methods of String, Number and Array | `3bdf15a6` | 103,970 | 36,940 (35.5%) | 45 | 5,203 | 61,782 |
| 2026-12-25 | M4: BigInt, collections, JSON, Date, iterator helpers | `3bdf15a6` | 103,970 | 41,619 (40.0%) | 33 | 5,125 | 57,193 |
| 2026-12-25 | end of M4 | `3bdf15a6` | 103,970 | 44,952 (43.2%) | 27 | 3,041 | 55,950 |
| 2026-12-25 | end of M7, with the JIT parts of M8 to M10; the same with `PWJS_JIT=0` and `1` | `3bdf15a6` | 103,970 | 81,062 (78.0%) | 25 | 126 | 22,757 |
| 2026-12-25 | calls in machine code and inlining, `87882fa`; the same with `PWJS_JIT=0` and `1` | `3bdf15a6` | 103,970 | 81,062 (78.0%) | 25 | 126 | 22,757 |
| 2026-12-25 | allocation in machine code, `dc38ed0`; the same with `PWJS_JIT=0` and `1` | `3bdf15a6` | 103,970 | 81,062 (78.0%) | 25 | 126 | 22,757 |
| 2026-12-25 | the optimizing JIT with SSA, `42bf96e`; the same with `PWJS_JIT=0` and `1` | `3bdf15a6` | 103,970 | 81,062 (78.0%) | 25 | 126 | 22,757 |
| 2026-12-25 | small features after M6, and arrays in the optimizing JIT, `86a9f1e`; the same with `PWJS_JIT=0` and `1`. Two of the failures are fixed since | `3bdf15a6` | 103,970 | 82,306 (79.2%) | 27 | 126 | 21,511 |
| 2026-12-25 | `Temporal`, `Intl`, several realms and `Atomics.waitAsync`, `cef09a9`; the same with `PWJS_JIT=0` and `1` | `3bdf15a6` | 103,970 | 98,904 (95.1%) | 43 | 224 | 4,799 |
| 2026-12-25 | decorators and runtimes in several threads, `bb69f5a`; the same with `PWJS_JIT=0` and `1` | `3bdf15a6` | 103,970 | 99,184 (95.4%) | 43 | 0 | 4,743 |
| 2026-12-26 | fixes for `eval`, RegExp and strict globals, `51749ab`; the same with `PWJS_JIT=0` and `1` | `3bdf15a6` | 103,970 | 99,209 (95.4%) | 18 | 0 | 4,743 |
| 2026-12-26 | tail calls, `c44ae86`; the same with `PWJS_JIT=0` and `1` | `3bdf15a6` | 103,970 | 99,244 (95.5%) | 18 | 0 | 4,708 |

Report the pass rate over all tests, skipped ones included, so that skipping tests does not improve the number.
