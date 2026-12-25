# pwjs

A JavaScript engine written in Rust, modeled on the architecture of JavaScriptCore: register bytecode, NaN-boxing, hidden classes with inline caches, a non-moving GC, and a multi-tier JIT.

> **Status: early. The language and its standard library work, including `Temporal` and `Intl` but not decorators, and programs can embed the engine.** The JIT only works on ARM64 Macs so far. It is about as fast as the one of JavaScriptCore for some loops, and slower for most other code. Actual progress is in the [roadmap](docs/roadmap.md) and [parity](docs/parity.md) documents.

## Goals

- ECMAScript conformance, measured with [test262](https://github.com/tc39/test262).
- A fast interpreter that works on its own where JIT is not allowed.
- Embeddable in Rust applications through a small API.
- A baseline JIT, then an optimizing JIT, on ARM64 first.

## Non-goals

- Replacing V8 or JSC in a browser.
- The DOM, `fetch`, `setTimeout` and other Web APIs. The host provides them.
- Compatibility with Node.js APIs.
- Sandboxing hostile code. Do not run untrusted code with pwjs.

## Architecture at a glance

```text
Source → Lexer/Parser → AST + scope → Register bytecode
                                          │
                            1. Interpreter (records feedback in ICs)
                                          ↓ hot function
                            2. Baseline JIT
                                          ↓ very hot
                            3. Optimizing JIT ── wrong guess → deopt to 1 or 2
```

## Documentation

| Document | Contents |
|---|---|
| [Architecture](docs/architecture.md) | Crates, values, objects, bytecode, frames, ICs, JIT |
| [Memory and unsafe](docs/memory.md) | GC, roots, write barriers, rules for writing `unsafe` |
| [Design decisions](docs/decisions.md) | What was chosen, why, and when to revisit it |
| [Roadmap](docs/roadmap.md) | Milestones and their completion criteria |
| [Parity](docs/parity.md) | Feature coverage against ECMAScript, V8 and JSC |
| [Testing](docs/testing.md) | test262, GC stress, fuzzing, benchmarks |

[CLAUDE.md](CLAUDE.md) holds the working conventions for Claude Code in this repo.

## Getting started

Scripts can use `print` for output. The CLI can also print the syntax tree and the bytecode instead of running a script:

```bash
cargo test --workspace
cargo run --release -p pwjs_cli -- script.js
cargo run -p pwjs_cli -- --dump-ast script.js
cargo run -p pwjs_cli -- --dump-bytecode script.js
```

Requires stable Rust 1.98 or later. Nightly is needed only for sanitizers, Miri and fuzzing.

## License

Not chosen yet.
