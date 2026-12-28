# Design decisions

Each entry records the choice, the reason, the cost and when to revisit it. When a decision changes, mark the old entry "Replaced by D-xx" instead of deleting it.

| ID | Decision | Status |
|---|---|---|
| D-01 | Write it in Rust | Accepted |
| D-02 | Register bytecode | Proposed |
| D-03 | JSC-style NaN-boxing | Proposed |
| D-04 | Non-moving GC with conservative native stack scanning | Accepted |
| D-05 | `loop`/`match` dispatch on stable | Proposed |
| D-06 | Three execution tiers | Proposed |
| D-07 | Code generation for the JIT: own encoder | Accepted |
| D-08 | RegExp engine: `regress` | Accepted |
| D-09 | `Intl`: `icu` (ICU4X) | Accepted |
| D-10 | Unicode data for identifiers: `unicode-id-start` | Proposed |
| D-11 | Arena for the AST: `bumpalo` | Proposed |
| D-12 | Unicode normalization: `unicode-normalization` | Accepted |
| D-13 | Big integers: `num-bigint` | Accepted |
| D-14 | Time zones: `chrono` and `iana-time-zone` | Accepted |
| D-15 | No lazy parsing | Accepted |
| D-16 | `Temporal`: `temporal` | Accepted |
| D-17 | Shared memory behind a lock | Accepted |
| D-18 | Tail calls drop frames late | Accepted |
| D-19 | Data of the host only has weak references | Accepted |
| D-20 | The host hands in sources of modules by itself | Accepted |
| D-21 | Only strings that are not valid Unicode are `Value::Utf16` | Accepted |
| D-22 | Optimized code keeps nothing across calls | Accepted |

## D-01: Write it in Rust

**Why:** most of an engine (parser, compiler, builtins) can be safe code, and Rust's tooling is good.
**Cost:** the GC, object model and JIT still need `unsafe`, see [memory.md](memory.md). The approach of V8 and JSC cannot be copied directly.

## D-02: Register bytecode

**Why:** fewer instructions than a stack machine, so less dispatch, and registers map directly onto the baseline JIT's frame.
**Cost:** the compiler has to manage temporary registers.

## D-03: JSC-style NaN-boxing

**Why:** doubles need no allocation, and heap pointers keep their raw form, which suits D-04.
**Cost:** every value takes 8 bytes, and addresses are assumed to fit in 48 bits.
**Revisit when:** a target platform uses addresses wider than 48 bits, or memory becomes the bottleneck.

## D-04: Non-moving GC with conservative native stack scanning

**Why:** builtins read naturally, and object addresses are stable for the JIT.
**Alternative:** handles and scopes, which are precise and fit Rust better, but every native function would have to carry a scope.
**Cost:** fragmentation, some garbage kept alive, and reliance on behavior outside the guarantees of Rust's memory model.
**Evidence:** all tests of the runtime pass with a collection before every allocation, in debug and release builds, and so do thousands of random programs that were compared with Node. Leaving out the native stack or the rooted lists on purpose makes tests fail right away, so the checks do find such bugs. This was on ARM64 only. The x86-64 version has yet to run, which CI on Linux will do.
**Revisit when:** a new compiler version or platform fails under GC stress.

## D-05: `loop`/`match` dispatch on stable

**Why:** users do not need nightly.
**Cost:** it may be slower than threaded dispatch, depending on the code LLVM generates.
**Revisit when:** explicit tail calls are stable in Rust, or a profile shows that dispatch is the bottleneck.

## D-06: Three execution tiers

**Why:** V8 and JSC have four tiers to smooth out the performance curve, but every extra tier is another backend to maintain.
**Revisit when:** benchmarks show too large a gap between baseline and optimizing.

## D-07: Code generation for the JIT

**Baseline:** an encoder of our own in `pwjs_jit`, for the few dozen instructions that it needs. A library such as `dynasm-rs` would bring a macro language and more platforms than there are uses for so far. The only dependency is `libc`, for memory that can be executed.
**Cost:** every new instruction needs an encoding and a test that runs it, and x86-64 needs an encoder of its own. Until then, the interpreter does everything there.
**Optimizing:** uses the same encoder, with an SSA form and a register allocator of our own. What makes JS fast is knowing which checks are needed, and that part would be the same with a backend such as Cranelift. That is worth another look for x86-64, or if the quality of the code for numbers becomes the limit.

## D-08: RegExp engine

**Why:** JS RegExp has lookaround and backreferences and works on UTF-16, so the `regex` crate does not fit. `regress` is a backtracking engine for exactly the JS syntax, including named groups, lookbehind, the `v` flag and modifiers, and it matches both UTF-16 and single units. The parser uses it too, for early errors.
**Cost:** it only searches, so the `y` flag needs a second program that also matches any single character, see `RegExp::match_at`. A pattern that backtracks a lot can take practically forever, so the matcher watches the byte that stops scripts. The latest version, 0.12.0, had a few cases wrong, deep in how it computes classes, so `third_party/regress` has a copy with changes. Updating means to apply them to the new version, or to drop the copy once they are not needed anymore. `git log third_party/regress` shows them:
- a reference to a name that several groups share matches all of them in a row, as at most one has a value;
- with `v` and `i`, set operations and complements work on sets with all case variants;
- with `v`, the longest string of a class matches first also for `\p{…}` alone, the empty string counts, a negated class that may contain strings is an error, and strings work in a lookbehind;
- without `u` and `v`, `\u{…}` and pairs of surrogates have no special meaning, and a reference to a group does not match half of a pair;
- `\A`, `\z` and `\Z`;
- UTF-16 texts also skip positions where no match can start, and patterns with `^` only try one;
- without `u` and `v`, a character outside of ASCII is no variant of one in it, and one whose uppercase form is longer has no variants;
- matching ends early once a byte is not 0, which backtracking, loops, lookarounds and the search for a start check.

Its name on crates.io is `pwjs_regress`. The copy is outside of the workspace, so its code does not follow the rules for the other crates.
**Revisit when:** RegExp shows up in benchmarks, or needs a JIT.

## D-09: `Intl`

**Why:** `Intl` (ECMA-402) needs patterns, names and rules for hundreds of locales. ICU4X has them in Rust, without `unsafe` on our side, and `Temporal` already uses its calendars. `intl/` implements the options, the choice of a locale and the splitting into parts.
**What ICU4X does not have:** `intl/units.txt` and `intl/names.txt` contain the patterns of units and the names of calendars and date fields, and `intl/dates.txt` the number of digits in numeric dates. They are data of CLDR (Unicode License v3), read from the ICU in Node 24. `intl/zones.txt` is from `zone.tab` of the time zone database. `intl/locales.txt` lists the locales for which ICU4X has data.
**Cost:** almost 16 MB. The release build of `crates/pwjs/examples/embed.rs` for ARM64 macOS has 20.9 MB, and 5.1 MB without `Intl` (`--no-default-features --features jit`). The feature `intl` of the crate `pwjs` is on by default. Without it, `no_intl.rs` gives `Date`, `Number`, `String` and `Temporal` methods that always use American English.
**What is here instead of in ICU4X:** `Tag` in `intl/locale.rs` for languages with more than three letters, and the plural rules for Manx. Searching in German uses the rules of phone books, which is where the ones of CLDR start.
**Known gaps:** parts of the day other than AM and PM outside of English, names of currencies for themselves (`US dollar` instead of `US Dollar`), and the collations for searching in other languages. ICU4X has newer data than Node 24, so some formats differ.
**Revisit when:** the size matters to an embedder.

## D-10: Unicode data for identifiers

**Why:** the spec defines names through the `ID_Start` and `ID_Continue` properties. Rust's standard library has neither, and `unicode-ident` uses the slightly different `XID` variants.
**Cost:** one more dependency in `pwjs_syntax`, and the Unicode version follows the crate version.
**Revisit when:** pwjs has its own Unicode tables for RegExp or `String.prototype.normalize`.

## D-11: Arena for the AST

**Why:** all nodes live until bytecode is generated and are then dropped together. With `bumpalo`, nodes are `Copy`, allocation is cheap, and there is no recursive `Drop`, which would overflow the stack on an expression like `a + a + ...` with tens of thousands of terms.
**Cost:** the AST carries the arena's lifetime, and nodes cannot hold types that need `Drop`, such as `Vec` or `String`.
**Revisit when:** the AST has to be kept or modified after parsing, for example to build tools.

## D-12: Unicode normalization

**Why:** `String.prototype.normalize` and `localeCompare` need the decomposition tables of Unicode, which Rust's standard library does not have.
**Cost:** one more dependency in `pwjs_runtime`, and the Unicode version follows the crate version.

## D-13: Big integers

**Why:** fast multiplication, division and conversion of large numbers take a lot of code that has nothing to do with JS, and `num-bigint` already works like two's complement for the bitwise operators.
**Cost:** a result is always a new allocation, also for small numbers.
**Revisit when:** BigInt shows up in a profile. Small ones could then be stored in the cell.

## D-14: Time zones

**Why:** local time depends on the time zone database of the operating system. `chrono` reads it on all platforms without `unsafe` on our side, and `iana-time-zone` gives the name for `Date.prototype.toString`.
**Cost:** only the offsets come from `chrono`. The calendar is our own, since JS dates cover a wider range.

## D-15: No lazy parsing

**Why:** early errors have to be found in every function anyway, so only generating bytecode could be put off. Parsing and compiling 835 KB of npm libraries takes about 10 ms, which is little next to running them.
**Cost:** functions that never run take up memory for their bytecode.
**Revisit when:** startup time or the memory for code matters to a program.

## D-16: `Temporal`

**Why:** most of `Temporal` is arithmetic with calendars, time zones and rounding that has nothing to do with the engine. The `temporal` crate follows the steps of the spec, gets its calendars from ICU4X, and contains the time zone database, so that results are the same on every platform. `pwjs_runtime` only reads arguments and options, in the order that scripts can observe.
**Cost:** a second source of time zones next to the one for `Date`, which uses the database of the operating system. `temporal/convert.rs` checks a few kinds of strings itself that the crate gets wrong.
**Revisit when:** `Intl` is there. `Date` could then use the same data.

## D-17: Shared memory behind a lock

**Why:** scripts in several threads can access the same bytes at the same time, also with elements of different sizes. In Rust that needs atomic accesses of one size, or it is undefined behavior. A `Mutex` for each buffer needs no `unsafe`, and gives scripts more than the memory model of the spec promises.
**Cost:** each access to a `SharedArrayBuffer` takes a lock, and threads that use one buffer wait for each other. Other buffers are not affected.
**Revisit when:** a program does much work on shared memory, or typed arrays get their own machine code.

## D-18: Tail calls drop frames late

**Why:** the specification demands that a tail call in strict code needs no stack. V8 leaves that out, partly because stack traces lose functions, and JSC reuses the frame at each such call. Here a tail call is like any other, and once JS functions fill three quarters of the stack, the interpreter removes the frames that only pass on a result. The instruction after the call tells which ones those are. So neither tier needs instructions for it, calls stay as fast as they were, and stack traces are complete unless the stack got that deep. The GC ignores the registers of such frames, so they keep nothing alive in the meantime.
**Cost:** a loop of tail calls touches up to 3 MB of stack. Calls through native functions, such as `f.call()`, bound functions and proxies, and calls into another realm still use the native stack. An endless recursion of tail calls in strict code runs forever instead of throwing.
**Revisit when:** programs need tail calls through `call` or `apply`.

## D-19: Data of the host only has weak references

**Why:** the collector cannot see into Rust types of the host, so it has to ask them which objects they refer to. If they had normal pointers, a wrong answer would lead to freed memory, and implementing `HostData` would have to be `unsafe`. With references that become empty, a wrong answer only loses an object. Tracing all these objects in each minor collection also makes a write barrier unnecessary, which the host could forget as well.
**Cost:** each `WeakObject` is a small allocation, and each collection looks at all of them. The host has to handle a reference that is empty. With 100,000 old host objects that report one object each, a minor collection took about 15 ms on an Apple Silicon Mac on 2026-12-26, in the version after `19bc786`.
**Revisit when:** minor collections take long in a program with many host objects. The barrier could then be part of a cell type for the fields of the data.

## D-20: The host hands in sources of modules by itself

**Why:** a host with an event loop must not block while it loads a module. `ModuleLoader` could return a Rust future, but then the engine would need an executor, or the host one that fits. With a `ModuleLoad` that the host keeps and answers with `Context::finish_load`, it can use threads, callbacks or futures. Loaders that have the source at once stay as simple as before.
**Cost:** a host that forgets a `ModuleLoad` leaves its imports waiting forever, and nothing reports that.
**Revisit when:** hosts need to cancel loads.

## D-21: Only strings that are not valid Unicode are `Value::Utf16`

**Why:** the text in a DOM can have lone surrogates, so they must not get lost. If all strings were UTF-16, or a type of their own, nearly every host function would have to convert them for a case that hardly ever happens.
**Cost:** code that only matches `Value::String` takes the rare strings for something else. `Value::as_text` and `Value::to_utf16` handle both.
**Revisit when:** hosts often get this wrong, or converting to UTF-8 at the border shows up in profiles.

## D-22: Optimized code keeps nothing across calls

**Why:** calls between JS functions must not use the native stack, so the code of a caller cannot leave values there. Instead, it writes them to its frame as the interpreter would, and loads them again afterwards. Then a call can return to any tier, wrong guesses in the called function do not concern the caller, and exceptions, stack traces, tail calls and the GC work without knowing about optimized code. The same works for instructions that the compiler does not know, so almost any function can be optimized.
**Cost:** each call takes some loads, stores and checks of types, and what is known about objects is lost. Nothing moves out of a loop that contains such a call.
**Revisit when:** profiles of real programs show these loads and checks. Functions could then say which registers and structures they leave alone.
