# Parity

Feature coverage of pwjs against ECMAScript, V8 and JSC.

**Currently the language and its builtins run (M1 to M6), and so do the newer features listed below. All tests of test262 pass.** The milestones in the tables come from the [roadmap](roadmap.md).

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
| Variables, operators, control flow | M1 | ✅ | |
| Functions, arrow functions, closures | M1 | ✅ | |
| `let`/`const` and TDZ | M1 | ✅ | |
| Automatic semicolon insertion | M1 | ✅ | |
| Strict mode and sloppy mode | M1 | ✅ | |
| Object literals, getters/setters | M2 | ✅ | |
| `this`, `new`, `new.target`, prototypes | M2 | ✅ | |
| Optional chaining, `??`, logical assignment | M2 | ✅ | |
| `for...in` | M2 | ✅ | |
| `throw`, `try`/`catch`/`finally` | M3 | ✅ | |
| Destructuring, spread, default and rest parameters | M4 | ✅ | |
| Template literals, tagged templates | M4 | ✅ | |
| Classes, `super`, private members, static blocks | M4 | ✅ | Private members cannot be added to a non-extensible object, which is still a [proposal](https://github.com/tc39/proposal-nonextensible-applies-to-private) but in test262 |
| `for...of`, the iterator protocol | M4 | ✅ | |
| BigInt | M4 | ✅ | |
| `with`, direct `eval` | M4 | ✅ | |
| Annex B | M4 | ✅ | An object like `document.all` only exists for the tests, and turns the JIT off |
| Generators | M5 | ✅ | |
| `async`/`await`, async generators | M5 | ✅ | |
| ES modules, `import()`, top-level `await` | M6 | ✅ | |
| Import attributes, JSON modules | M6 | ✅ | |

## Builtins

| Group | Milestone | pwjs | Notes |
|---|---|---|---|
| `Object`, `Function` | M2–M4 | ✅ | complete |
| `Array` | M2–M4 | ✅ | complete |
| `Error` and its subclasses, `cause` | M3 | ✅ | complete |
| `Symbol` | M4 | ✅ | complete |
| `String` | M4 | ✅ | complete |
| `Number`, `Math` | M4 | ✅ | complete |
| `JSON` | M4 | ✅ | complete, with `rawJSON` and the source text for revivers |
| `Date` | M4 | ✅ | complete. `toString` shows the IANA name of the time zone |
| `Map`, `Set`, `WeakMap`, `WeakSet` | M4 | ✅ | complete, with `getOrInsert` |
| `Object.groupBy`, `Map.groupBy` | M4 | ✅ | |
| Iterator helpers | M4 | ✅ | complete, with `Iterator.concat` |
| `Set` operations | M4 | ✅ | complete |
| `Promise` | M5 | ✅ | complete, including `withResolvers`, `try` and `AggregateError` |
| `RegExp` | M6 | ✅ | complete, with the `v` flag, named groups and lookbehind. The engine is a changed copy of `regress`, see D-08 |
| `RegExp.escape`, pattern modifiers | M6 | ✅ | |
| `Proxy`, `Reflect` | M6 | ✅ | complete |
| `ArrayBuffer`, `TypedArray`, `DataView` | M6 | ✅ | complete, with resizable buffers and `Float16Array`. A buffer has less than 4 GiB |
| `SharedArrayBuffer`, `Atomics` | M6 | ✅ | complete, also between runtimes in different threads |
| `WeakRef`, `FinalizationRegistry` | M6 | ✅ | complete; callbacks run after a script or job. As the GC scans the native stack conservatively, a target can stay longer than expected |

## Newer features

Standardization status and V8/JSC support change quickly for this group. Check the [TC39 proposal list](https://github.com/tc39/proposals) before starting on one.

| Feature | Milestone | pwjs |
|---|---|---|
| `Array.fromAsync` | after M6 | ✅ |
| `Error.isError`, `Math.sumPrecise` | after M6 | ✅ |
| `Uint8Array` to and from base64 and hex | after M6 | ✅ |
| `using`, `await using` | after M6 | ✅ |
| `Temporal` | after M6 | ✅ with the calendars of ICU4X |
| `Intl` (ECMA-402) | after M6 | ✅ as the feature `intl` of the crate. ICU4X has some gaps that test262 does not notice, see [D-09](decisions.md) |
| Decorators, `accessor` | after M10 | ✅ without `context.metadata`, which is a proposal of its own |
| `Iterator.zip`, `zipKeyed`, `chunks`, `windows`, `includes`, `join` | after M10 | ✅ |
| `Promise.allKeyed`, `allSettledKeyed` | after M10 | ✅ |
| Immutable `ArrayBuffer` | after M10 | ✅ |
| `stack` as an accessor of `Error.prototype` | after M10 | ✅ |
| `\A`, `\z` and `\Z` in patterns | after M10 | ✅ |
| `import defer` | after M10 | ✅ |
| `import source` | after M10 | ✅ for modules that the host gives a source, see `ModuleLoader::source_class`. JS modules have none, as in the proposal |
| Modules of the types `text` and `bytes` | after M10 | ✅ |
| `ShadowRealm` | after M10 | ✅ Its realm is only freed with the runtime |

Most of these are still proposals, so they can change. test262 has tests for them, which is what they follow.

## Differences between V8 and JSC

| Topic | V8 | JSC | pwjs plan |
|---|---|---|---|
| Proper tail calls in strict mode | no | yes | yes, between JS functions of one realm. Frames go away only once the stack fills up, see D-18 |
| `caller` and `arguments` of sloppy functions | own properties, `null` unless the function runs | not checked | read through `Function.prototype`, with the values that old code expects |
| `error.stack` format | V8 style | JSC style | V8 style, because many tools parse it. Has no entries for native functions |
| `Error.captureStackTrace` | yes | yes | yes |
| Assigning to a pattern with members as targets, from `null` | evaluates the targets first | not checked | throws first, as in the spec |
| `...rest` in an array pattern after the iterator is done | calls `next` again | not checked | does not, as in the spec |
| `var arguments` with a default parameter | starts as `undefined` | not checked | starts as the `arguments` object, as in the spec |
| `extends` something that is not a constructor | throws after evaluating the keys of the class | throws first | throws first, as in the spec |
| `super(...iterable)` if the parent has no constructor of its own, or is `null` | does not iterate | iterates | iterates, as in the spec |
| `a?.b.#c = 1` | accepted | syntax error | syntax error, as in the spec |
| Order of global functions and `var`s in `for...in` | as in the source | not checked | functions first, as in the spec |

The contents of `error.stack` are not standardized, so test262 cannot judge them.

## Architecture and performance

| Item | V8 | JSC | pwjs | Milestone | Status |
|---|---|---|---|---|---|
| Bytecode | register + accumulator | register | register | M1 | ✅ |
| Value | pointer tagging | NaN-boxing | NaN-boxing | M1 | ✅ |
| Hidden class | Map | Structure | Structure | M2 | ✅ |
| Inline cache | yes | yes | yes | M7 | ✅ |
| Baseline JIT | Sparkplug | Baseline | yes, only on macOS with ARM64 so far | M8 | 🟡 |
| Mid-tier JIT | Maglev | DFG | no | | ⛔ |
| Optimizing JIT | TurboFan | FTL | yes, only on macOS with ARM64 so far | M10 | 🟡 |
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
| 2026-12-26 | proposals, the staging tests and the gaps of `Intl`, `62af1cf`; the same with `PWJS_JIT=0` and `1` | `3bdf15a6` | 103,970 | 103,970 (100%) | 0 | 0 | 0 |

That all tests pass does not mean that there are no bugs: the tests leave out much, such as most of what `Intl` returns. Comparing with other engines still finds some.

Report the pass rate over all tests, skipped ones included, so that skipping tests does not improve the number.
