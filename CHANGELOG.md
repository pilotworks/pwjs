# Changelog

## 0.1.0-alpha.1 (2026-12-28)

The first version for others to try. Expect bugs, and changes to the API.

**What works**

- The language and its standard library, including `Intl`, `Temporal`, decorators and the proposals that test262 covers. All 103,970 runs of its tests pass on ARM64 macOS and x86-64 Linux, see [parity](docs/parity.md).
- 32 popular npm packages print the same as in Node, among them TypeScript, Babel, Prettier, React, Vue and Zod. See `compat/run.py`.
- Embedding in Rust programs: values, functions, modules from anywhere, limits for memory and time, several runtimes that share memory. Hosts can define classes, and objects with data of their own, see [host objects](docs/host-objects.md). Programs with an event loop can load modules without blocking, see [embedding](docs/embedding.md). See `crates/pwjs/examples/embed.rs`.
- An interpreter for every platform, and on macOS with ARM64 a baseline JIT and an optimizing one.

**What to know before using it**

- Do not run code with it that you do not trust. It is not a sandbox.
- On x86-64, and on Linux with any processor, there is only the interpreter.
- It is tested on macOS and Linux. Nobody has tried Windows.
- Large programs are several times slower than in Node: about 3 to 6 times for Prettier, Babel, TypeScript and Terser, and more than 10 times for parsing a file of 9 MB. Small ones start faster.
- There are no Web or Node APIs, not even `setTimeout` or `console`. The program that embeds pwjs provides what scripts need.
- `Intl` adds about 16 MB. Leave it out with `--no-default-features --features jit`.
- Features that are still proposals can change with them.
- Only use the crate `pwjs`. The others are parts of it, and can change with every version.
