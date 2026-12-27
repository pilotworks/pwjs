# CLAUDE.md

pwjs is a JavaScript engine written in Rust, modeled on the architecture of JavaScriptCore.

**Status: everything up to M10 is done, apart from x86-64. The language and its builtins work, including `Intl`, `Temporal` and the proposals that test262 covers, and all of its tests pass. Programs can embed the engine. There is a baseline JIT, an optimizing JIT, and a generational GC.** Both JITs only work on macOS with ARM64. Update this line at each new milestone.

## Read before changing things

- Overall design: `docs/architecture.md`
- Touching the GC, `Gc<T>`, `Value` or `unsafe`: `docs/memory.md`
- Changing a design choice: `docs/decisions.md`
- Current work and completion criteria: `docs/roadmap.md`

## Commands

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --all
cargo run -p pwjs_cli -- script.js
cargo run -p pwjs_cli -- module.mjs
cargo run -p pwjs_cli -- --dump-ast script.js
cargo run -p pwjs_cli -- --dump-bytecode script.js
```

After changing the runtime, also run the tests with `PWJS_GC_STRESS=1`, in debug and release. After changing `unsafe` code, also run ASan as described in `docs/testing.md`.

After changing the JIT or RegExp, also compare npm packages with Node, see `compat/run.py`. After changing the JIT, also run `fuzz/run.py`, see `docs/testing.md`.

For test262, see `docs/testing.md`. In short: `cargo run -p pwjs_test262 --release -- <part of a path>`.

## Architectural invariants

Breaking any of these is a bug, even if the tests still pass:

1. **JS-to-JS calls do not recurse in Rust.** The interpreter pushes a new frame onto the VM stack. The only exception is a call into another realm, see `realm.rs`.
2. **The interpreter and the JIT share one frame layout.** Changing the layout changes every tier.
3. **Every write of a `Value` or `Gc<T>` into a heap object goes through the write barrier**, see `docs/memory.md`.
4. **Do not keep a `Value` or `Gc<T>` in a `Vec`, `Box` or `HashMap`** outside the GC heap, unless the container is registered as a root. The GC cannot see them. Use `RootedVec`.
5. **Never create a `&mut` to an object in the GC heap.** Use `Cell` or `UnsafeCell`.
6. **The bit patterns of `Value` appear only in the `value` module and `pwjs_jit`.** Everything else uses the API.
7. **JS errors are `Result<_, Throw>`, not `panic!`.** In the interpreter, everything that can throw or run JS goes through `check!`, which saves the pc. Panics are only for engine bugs.
8. **ICs are the only source of type feedback.**

## Code conventions

- Name builtins and abstract operations after the spec (`to_primitive`, `ordinary_get`), with a comment linking to the matching section.
- Keep the spec's order of steps wherever it is observable: getters, `valueOf` and Proxy traps expose the order.
- Any call that can run JS can also change a Structure, change an array's length or detach a buffer. Read the state again after such a call.
- Every `unsafe` block has a `// SAFETY:` comment naming the invariant it relies on. `pwjs_syntax` and `pwjs_bytecode` use `#![forbid(unsafe_code)]`.
- A new dependency needs a clear reason. Record it in `docs/decisions.md` if it is part of the core.
- Documentation, identifiers and code comments are all written in English.

## Adding a JS feature

1. Read the matching spec section. Do not work from memory.
2. Go through every layer involved: parser → scope → bytecode → interpreter → builtin.
3. Run test262 on the related directories and compare with the baseline.
4. Run again with GC stress if there are new allocations.
5. Update the status in `docs/parity.md`.

## Reporting results

- Do not write down test262 or benchmark numbers that were not measured. Include the command and the commit.
- Do not delete or skip a failing test to get a green run. Add it to the known-failure list with a reason.
- Performance work needs a benchmark from before and after.
