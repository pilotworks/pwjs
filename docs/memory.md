# Memory and unsafe

The GC is the part that conflicts most with Rust's ownership model. This document explains how pwjs deals with that, and the rules the compiler does not check for us.

## Heap

- Cells live in 16 KiB blocks aligned to their size, one size class per block. Masking off the low bits of any address gives the start of its block.
- Each cell starts with a header: its type, its kind and the mark bit. A special kind marks cells that are not in use, which form a free list for each size class.
- Contents of variable size, such as the elements of an array, are in Rust collections that the cell owns. That is why no cell is larger than 1 KiB. The heap counts this memory too when it decides whether to collect.
- Objects never move.

## GC cycle

The first version is a stop-the-world mark-sweep:

1. Collect the roots.
2. Mark with an explicit worklist, not recursion, so that a long linked list does not overflow the stack.
3. Mark the values in weak collections whose keys are marked, and what they lead to, until nothing changes.
4. Clear weak pointers: unused property names, transitions to unused structures, and entries of weak collections. `WeakRef` and `FinalizationRegistry` will be handled here too.
5. Sweep all blocks, and give empty ones back.

The GC runs only in `Vm::alloc`, once as much was allocated as survived the last cycle, but at least 8 MB, or when the host asks for it between scripts.

## Roots

| Source | How it is scanned |
|---|---|
| VM stack | every word up to the top. Whatever is not a value cannot look like the address of a cell |
| Native stack and CPU registers | conservatively |
| `RootedVec`, later the host's `Root<T>` | precisely, through a registration list |
| The value that is being allocated | precisely, as its contents may already be in a `Vec` or `Box` |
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

`RootedVec<T>` works for property keys and other types with pointers too. Where that does not fit and no JS can run, `Vm::without_gc` holds off collections.

Boxed closures and iterators that hold a `Value` on the heap have the same problem.

### The second hazard

A reference into memory that a cell *owns* does not keep the cell alive:

```rust
let string: Gc<JsString> = ...;
let units: &[u16] = string.units(); // Points into a `Box`, not into the cell.
cx.new_object()?;                   // May free `string`, if nothing uses it below.
read(units);                        // WRONG: use after free.
string.keep_alive();                // RIGHT, with this line at the end.
```

The borrow checker accepts this, since `string` is still in scope, but the compiler may have dropped the pointer by then. Copy the contents before allocating, or end with `keep_alive`. References to fields inside the cell are fine, as they point into the cell.

## `Gc<T>`

- It is a `Copy` pointer, neither `Send` nor `Sync`.
- It only gives out `&T`. Mutable fields use `Cell` or `UnsafeCell`, because several `Gc<T>` pointing at one object is normal and a `&mut` would be undefined behavior.
- Do not hold a `&` into storage that can be reallocated, such as elements or overflow, across a call that can run JS.
- The `Trace` implementation of each type must visit every `Value` and `Gc<T>` field. Prefer a derive macro to writing it by hand.
- Types in the heap do not rely on `Drop` to run JS logic. Finalizers only release native resources and must not touch other cells.

## Generations and the write barrier

A cell that survives a collection is old, and stays where it is. Minor collections only free cells that are not old. They start from the roots and from old cells that may have got a pointer to a new one. Major collections look at everything. One is due once the old cells take up twice as much as after the last one.

How a minor collection finds the old cells to look at depends on the type:

- **Objects and environments** keep their values in `Slots`. The first change since the last collection puts the address in a list, through `pwjs_gc::remember`. `Slots` does that by itself. Code that changes another part of an object goes through a method of `Object` such as `set_structure` or `elements_mut`, or calls `mark_dirty`.
- **Objects of rarer kinds**, such as promises, maps and coroutines, have no barrier. Every minor collection traces them, see `ObjectKind::can_change`. A new kind counts as one of these unless it is added to the list there.
- **Objects with data of the host** are among these. The host cannot forget a barrier that does not exist, see [host objects](host-objects.md).
- **Strings** get remembered when they get a property key.
- **Cells with weak pointers** are always looked at, to clear those.
- **Code** gets traced every time once its loops contain other functions.
- Other cells do not change.

Machine code only changes a slot if the flag of the slots says that they are in the list already. Otherwise a helper or the interpreter does the instruction.

Machine code also allocates objects, up to `Heap::LIMIT`. It never starts a collection itself. The baseline code has all values in the frame when it calls a helper that can. The optimized code for a loop has them in registers and on the native stack, which the GC scans as well.

A missing barrier frees a cell that is still in use, which can go unnoticed for long. `PWJS_GC_VERIFY=1` makes every minor collection check that no cell it keeps leads to one that it frees. Use it together with `PWJS_GC_STRESS`. `PWJS_GC_LOG=1` prints how long each collection took.

## Rules for unsafe

1. `unsafe` appears only in `pwjs_gc`, `pwjs_jit` and the core modules of `pwjs_runtime` (value, object layout, VM stack, interpreter).
2. Every block has a `// SAFETY:` comment stating a specific invariant, not something generic like "the pointer is valid".
3. Wrap it in a safe API at the smallest possible scope. Builtins should not have to write `unsafe`.
4. Inside an `unsafe fn`, unsafe operations still need their own block (`unsafe_op_in_unsafe_fn`).
5. Use `debug_assert!` for invariants that can be checked at run time.

## Checking tools

- **GC stress**: `PWJS_GC_STRESS=1` runs the GC before every allocation, in any build. Catches missing roots.
- **Poisoning**: debug builds overwrite freed cells so that a use-after-free shows up early.
- **Check while marking**: finding a pointer to a freed cell panics, in all builds.
- **ASan**: `detect_stack_use_after_return` must be off, because fake stacks break the scan. The scan itself reads memory in assembly, which ASan does not check.
- **Miri**: for the crates without unsafe code and for the isolated unit tests of Value. Conservative stack scanning and the JIT cannot run under Miri.

Conservative stack scanning is outside what Rust's memory model guarantees. The code that reads the stack must be isolated in one small function, use assembly to capture registers, and be tested in release builds on each architecture.
