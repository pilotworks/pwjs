# Parity

Feature coverage of pwjs against ECMAScript, V8 and JSC.

**Currently the language core and objects run (M1 and M2).** The milestones in the tables come from the [roadmap](roadmap.md).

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
| Variables, operators, control flow | M1 | 🟡 | not checked with test262 yet |
| Functions, arrow functions, closures | M1 | 🟡 | not checked with test262 yet |
| `let`/`const` and TDZ | M1 | 🟡 | not checked with test262 yet |
| Automatic semicolon insertion | M1 | 🟡 | not checked with test262 yet |
| Strict mode and sloppy mode | M1 | 🟡 | not checked with test262 yet |
| Object literals, getters/setters | M2 | 🟡 | not checked with test262 yet |
| `this`, `new`, prototypes | M2 | 🟡 | no `new.target` yet; not checked with test262 yet |
| Optional chaining, `??`, logical assignment | M2 | 🟡 | not checked with test262 yet |
| `for...in` | M2 | 🟡 | not checked with test262 yet |
| `throw`, `try`/`catch`/`finally` | M3 | 🟡 | not checked with test262 yet |
| Destructuring, spread, rest | M4 | ⬜ | |
| Template literals, tagged templates | M4 | ⬜ | |
| Classes, private members, static blocks | M4 | ⬜ | |
| `for...of`, the iterator protocol | M4 | ⬜ | |
| BigInt | M4 | ⬜ | |
| `with`, direct `eval` | M4 | ⬜ | forces scopes onto the heap |
| Annex B | M4 | ⬜ | needed for old web code; the lexer does not accept HTML-like comments yet (`<!--`, `-->`), and functions declared in a block are not visible outside it |
| Generators | M5 | ⬜ | |
| `async`/`await`, async generators | M5 | ⬜ | |
| ES modules, `import()`, top-level `await` | M6 | ⬜ | |
| Import attributes, JSON modules | M6 | ⬜ | |

## Builtins

| Group | Milestone | pwjs | Notes |
|---|---|---|---|
| `Object`, `Function` | M2–M4 | 🟡 | missing `Object.fromEntries`, `Object.groupBy`, `Symbol`-related parts and creating functions from strings |
| `Array` | M2–M4 | 🟡 | missing iterators, `from`, `flat`, `flatMap`, `copyWithin`, `toSorted`, `toReversed`, `toSpliced`, `with` and `Symbol.species` |
| `Error` and its subclasses, `cause` | M3 | 🟡 | `AggregateError` needs iterators, so it comes with M4 |
| `String`, `Symbol` | M4 | ⬜ | `normalize` needs Unicode data |
| `Number`, `Math` | M4 | ⬜ | print doubles in their shortest form |
| `JSON` | M4 | ⬜ | |
| `Date` | M4 | ⬜ | needs the operating system's time zone data |
| `Map`, `Set`, `WeakMap`, `WeakSet` | M4 | ⬜ | iterate correctly while being modified |
| `Object.groupBy`, `Map.groupBy` | M4 | ⬜ | |
| Iterator helpers | M4 | ⬜ | ES2025 |
| `Set` operations | M4 | ⬜ | ES2025 |
| `Promise` | M5 | ⬜ | including `withResolvers`, `try` |
| `RegExp` | M6 | ⬜ | `v` flag, named groups, lookbehind |
| `RegExp.escape`, pattern modifiers | M6 | ⬜ | ES2025 |
| `Proxy`, `Reflect` | M6 | ⬜ | |
| `ArrayBuffer`, `TypedArray`, `DataView` | M6 | ⬜ | including resizable buffers and `Float16Array` |
| `SharedArrayBuffer`, `Atomics` | M6 | ⬜ | real sharing between threads needs an agent model |
| `WeakRef`, `FinalizationRegistry` | M6 | ⬜ | |

## Newer features

Standardization status and V8/JSC support change quickly for this group. Check the [TC39 proposal list](https://github.com/tc39/proposals) before starting on one.

| Feature | Milestone | pwjs |
|---|---|---|
| `Array.fromAsync` | after M6 | ⬜ |
| `Error.isError`, `Math.sumPrecise` | after M6 | ⬜ |
| `Uint8Array` to and from base64 and hex | after M6 | ⬜ |
| `using`, `await using` | after M6 | ⬜ |
| `Temporal` | after M6 | ⬜ |
| Decorators | unscheduled | ⬜ |

## Differences between V8 and JSC

| Topic | V8 | JSC | pwjs plan |
|---|---|---|---|
| Proper tail calls in strict mode | no | yes | follow the spec, revisit if it hinders debugging |
| `error.stack` format | V8 style | JSC style | V8 style, because many tools parse it. Has no entries for native functions |
| `Error.captureStackTrace` | yes | yes | yes |
| Order of global functions and `var`s in `for...in` | as in the source | not checked | functions first, as in the spec |

`error.stack` is not fully standardized, so test262 is not used to judge it.

## Architecture and performance

| Item | V8 | JSC | pwjs | Milestone | Status |
|---|---|---|---|---|---|
| Bytecode | register + accumulator | register | register | M1 | ✅ |
| Value | pointer tagging | NaN-boxing | NaN-boxing | M1 | ✅ |
| Hidden class | Map | Structure | Structure | M2 | ✅ |
| Inline cache | yes | yes | yes | M7 | ⬜ |
| Baseline JIT | Sparkplug | Baseline | yes | M8 | ⬜ |
| Mid-tier JIT | Maglev | DFG | no | | ⛔ |
| Optimizing JIT | TurboFan | FTL | yes | M10 | ⬜ |
| Generational GC | yes, moving | yes, non-moving | yes, non-moving | M9 | ⬜ |
| Concurrent GC | yes | yes | unscheduled | | ⬜ |
| Background-thread JIT | yes | yes | unscheduled | | ⬜ |

## Out of scope

| Item | Reason |
|---|---|
| Web APIs, Node APIs | the host's responsibility |
| WebAssembly ⛔ | needs its own pipeline; the host can use Wasmtime |
| `Intl` (ECMA-402) | deferred, see [D-09](decisions.md) |
| Inspector protocol | to be considered after M6 |

## test262 results

Not measured yet. From M3 on, each update adds a row, including the commit of the test262 suite because the number of tests changes over time.

| Date | pwjs commit | test262 commit | Mode | Pass | Fail | Skip |
|---|---|---|---|---|---|---|

Report the pass rate over all tests, skipped ones included, so that skipping tests does not improve the number.
