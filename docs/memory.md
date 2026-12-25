# Memory and unsafe

The GC is the part that conflicts most with Rust's ownership model. This document explains how pwjs deals with that, and the rules the compiler does not check for us.

Until M3 nothing is collected: cells live as long as the runtime. The rules below apply from the start all the same.

## Heap

- Small cells live in 16 KiB blocks aligned to their size, one size class per block. Masking off the low bits of any address gives the start of its block.
- The block header holds the mark bits and allocation bits.
- Large objects are allocated separately and recorded in a lookup table.
- Objects never move.

## GC cycle

The first version is a stop-the-world mark-sweep:

1. Collect the roots.
2. Mark with an explicit worklist, not recursion, so that a long linked list does not overflow the stack.
3. Process `WeakMap` as ephemerons until nothing changes, then `WeakRef`, ICs and `FinalizationRegistry`.
4. Sweep lazily, one block at a time as allocation needs it.

The GC runs only at allocation points or when the host asks for it.

## Roots

| Source | How it is scanned |
|---|---|
| VM stack | precisely, frame by frame |
| Native stack and CPU registers | conservatively |
| The host's `Root<T>`, and `RootedVec` | precisely, through a registration list |
| Globals, intern table, microtask queue | precisely |

**Conservative scanning:** spill the CPU registers to the stack, then look at every word. If a word points into a heap block and lands on an allocated cell, that cell is kept alive. Pointers into the middle of a cell are rounded down to its start, because the compiler may keep only an interior pointer.

The cost is sometimes keeping garbage alive. In return, native code can hold a `Gc<T>` in a local variable without registering it.

### The biggest hazard

Stack scanning does **not** see what is inside the Rust heap:

```rust
// WRONG: the elements live in the Rust heap, where the GC cannot see them.
let mut args: Vec<Value> = Vec::new();
args.push(cx.new_object()?);
args.push(cx.new_object()?); // A GC here may collect the first object.

// RIGHT
let mut args = RootedVec::new(cx);
args.push(cx.new_object()?);
args.push(cx.new_object()?);
```

`RootedVec` exists already, so code written before the GC follows this rule too.

Boxed closures and iterators that hold a `Value` on the heap have the same problem.

## `Gc<T>`

- It is a `Copy` pointer, neither `Send` nor `Sync`.
- It only gives out `&T`. Mutable fields use `Cell` or `UnsafeCell`, because several `Gc<T>` pointing at one object is normal and a `&mut` would be undefined behavior.
- Do not hold a `&` into storage that can be reallocated, such as elements or overflow, across a call that can run JS.
- The `Trace` implementation of each type must visit every `Value` and `Gc<T>` field. Prefer a derive macro to writing it by hand.
- Types in the heap do not rely on `Drop` to run JS logic. Finalizers only release native resources and must not touch other cells.

## Write barrier

Every pointer write into a heap object goes through one API:

```rust
object.slot(offset).set(cx, value);
```

The barrier is empty until M9. Having the API from the start means that adding a generational GC does not require another pass over the whole codebase. The JIT has to emit barriers as well.

Generations will use *sticky mark bits*: an object that survives a collection keeps its mark bit and counts as old. This does not require moving objects.

## Rules for unsafe

1. `unsafe` appears only in `pwjs_gc`, `pwjs_jit` and the core modules of `pwjs_runtime` (value, object layout, VM stack, interpreter).
2. Every block has a `// SAFETY:` comment stating a specific invariant, not something generic like "the pointer is valid".
3. Wrap it in a safe API at the smallest possible scope. Builtins should not have to write `unsafe`.
4. Inside an `unsafe fn`, unsafe operations still need their own block (`unsafe_op_in_unsafe_fn`).
5. Use `debug_assert!` for invariants that can be checked at run time.

## Checking tools

- **GC stress**: run the GC at every allocation. Catches missing roots.
- **Poisoning**: debug builds overwrite freed cells so that a use-after-free shows up early.
- **Heap verifier**: after marking, check that live objects do not point to freed cells.
- **ASan**: `detect_stack_use_after_return` must be off, because fake stacks break the scan. The stack scanning function also has to be excluded.
- **Miri**: for the crates without unsafe code and for the isolated unit tests of Value. Conservative stack scanning and the JIT cannot run under Miri.

Conservative stack scanning is outside what Rust's memory model guarantees. The code that reads the stack must be isolated in one small function, use assembly to capture registers, and be tested in release builds on each architecture.
