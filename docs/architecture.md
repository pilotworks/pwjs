# Architecture

This document describes the target design. See the [roadmap](roadmap.md) for what exists, and [decisions](decisions.md) for the reasons behind the choices.

## Crates

```text
crates/
  pwjs_syntax     lexer, parser, AST, scope analysis
  pwjs_bytecode   opcode definitions, AST → bytecode compiler, disassembler
  pwjs_gc         heap, allocation, mark-sweep, Gc<T>
  pwjs_runtime    Value, objects, Structures, ICs, interpreter, builtins
  pwjs_jit        baseline JIT, later the optimizing JIT
  pwjs            public embedding API
  pwjs_cli        run files, REPL, dump AST/bytecode
  pwjs_test262    test262 runner
```

Dependency direction:

```text
pwjs_syntax ← pwjs_bytecode ← pwjs_runtime ← pwjs_jit ← pwjs ← cli, test262
                    pwjs_gc ←──────┘
```

`pwjs_runtime` does not depend on `pwjs_jit`. The `pwjs` crate registers the JIT with the runtime through a function table, so turning the JIT off with a feature flag still leaves a complete engine.

## Frontend

- **The lexer** runs on demand from the parser, because `/` is a division or a RegExp depending on context. It always returns `/` and `}` as punctuators; the parser calls `relex_regexp` or `relex_template_continuation` where the grammar needs something else.
- **The parser** is recursive descent, with an operator stack for binary expressions so that each level of nesting uses little native stack. Excessively nested input is an error instead of a stack overflow. Everything that recurses along with the input or the script checks how much of the native stack is in use, see `pwjs_syntax::stack`. The limit assumes a stack of 2 MiB.
- **Cover grammar**: `(a, b)` can be an expression or arrow function parameters, and `[a, b]` an array or a pattern. They are parsed as expressions and converted when `=>`, `=`, `in` or `of` appears. What is only valid in a pattern, such as `{ a = 1 }`, is an error that waits until it is clear that no pattern follows.
- **The AST** lives in an arena and is dropped once bytecode is generated. Chains such as `a + b + c` and `f()()()` nest to the left without limit, so code that walks the AST must loop on that side instead of recursing.
- **Syntax that is not supported yet** gives a separate `Unsupported` error, distinct from real syntax errors.
- **Scope analysis** decides whether each variable lives in a register or in an environment on the heap. Only variables captured by a closure go to the heap; direct `eval` and `with` force the whole scope there. It also reports conflicting declarations. The results are side tables keyed by source position, so the AST stays unchanged.
- **Lazy parsing**: nested functions only get a syntax check, and their bytecode is generated on the first call. This is an M7 optimization.

## Value

Every `Value` is 64 bits, NaN-boxed the way JSC does it:

| Kind | Encoding (upper 16 bits) |
|---|---|
| Heap pointer | `0x0000`, with the address in the lower 48 bits |
| Double | `0x0002`–`0xFFFC`, the bits of the double plus `2^49` |
| Int32 | `0xFFFE`, with the number in the lower 32 bits |

`undefined`, `null`, `true`, `false` and `empty` (an absent slot, never exposed to JS) use small values that cannot be valid addresses.

- NaN must be canonicalized before encoding. Otherwise a NaN from a `Float64Array` could pass for a pointer.
- `-0` must be a double, not an int32.
- Heap pointers keep their raw form, which lets the GC recognize them while scanning the stack.

## Objects and Structures

```text
Object
  ├─ structure    → Structure (hidden class)
  ├─ inline slots   the first few properties
  ├─ overflow     → storage for the remaining properties
  └─ elements     → storage for indexed elements
```

Six properties fit into the cell, in the place where other kinds of objects keep their own data, such as the entries of a `Map`. Only ordinary objects have this room. An object with more properties moves all of them to memory of its own. Either way, the object has the address of its slots, so reading a property works the same.

Big variants of `ObjectKind` belong into a box, as they would make every object bigger. A test checks the size.

Functions are objects as well. Their `length`, `name` and `prototype` are only created once something looks at the properties of the function, since most closures never need them.

A **Structure** records the shape of an object: property key → offset and attributes, the prototype, and the object kind. Adding a property follows a transition, so objects built in the same order share a Structure. After many deletions or too many transitions, an object switches to dictionary mode and stops sharing.

**Elements** come in the kinds `Int32`, `Double`, `Value` and `Sparse`. They only ever move to a more general kind. A hole in an array has to be looked up on the prototype chain. So far there are `Value` (called dense) and `Sparse`, which is for large gaps and for elements with special attributes. The JIT needs the other two.

**Strings** are Latin-1, UTF-16, ropes (deferred concatenation) or slices. Property keys are interned, so comparing them is a pointer comparison. A JS string is a UTF-16 sequence that may contain lone surrogates, so Rust's `str` is not used as the internal representation. Source text is a `str` with such surrogates on the side, see `source.rs` in `pwjs_syntax`.

### Private members

A private name such as `#x` is a symbol that scripts never see. Each evaluation of a class creates its names and keeps them in hidden variables of the class scope. A private member is then a property with such a key, so it uses structures, and later inline caches, like any other property.

- Everything that lists the keys of an object leaves these out. Freezing an object therefore does not affect them.
- Private methods become read-only properties of each instance. That costs a slot for each method and instance, in return for having only one mechanism.


## Bytecode

A register machine whose instructions are sequences of 32-bit words:

```text
[ op:8 | a:8 | b:8 | c:8 ]  [extra words: IC index, constant, jump target, ...]
```

A `Wide` prefix extends the register operands to 16 bits when a function needs more than 256 registers. Jump targets are word offsets from the start of the function. `Loop` is the only backward jump, so it is where iterations are counted and interrupts are checked. The full instruction set is in `crates/pwjs_bytecode/src/op.rs`.

For example, `return a.x + 1`:

```text
GetProp   r2, r0, #name(x)   ; ic0
LoadInt   r3, 1
Add       r2, r2, r3         ; ic1
Return    r2
```

A `CodeBlock` holds the bytecode, constant table, exception handler table, source map, IC array and hotness counter. `pwjs_bytecode` produces the immutable part; the runtime adds the ICs and the counter.

What the compiler and the interpreter agree on:

- Arguments arrive in registers `0..params`. All other registers start as `undefined`, which `var` relies on.
- Variables that no closure captures live in registers and are used in place. An operand is copied first only if evaluating the operands after it can assign it.
- `this` works like a variable that is loaded once on entry, so arrow functions capture it like any other.
- The `arguments` object of a sloppy function shares its values with the parameters. All parameters of such a function are treated as captured, so that both sides use the same environment slots.
- Captured variables live in environments, one for each scope that has any. A `for` with `let` copies its environment on every iteration.
- A function whose parameters contain expressions has a second scope for its body, so that closures in the parameters do not see the variables of the body. The same goes for `catch`.
- An iterator takes three registers: the object, its `next` method, and whether it is done. Closing one that is done does nothing. It counts as done while `next` runs, so an exception from there does not close it.
- `return`, `break` and `continue` close the iterators of the loops they leave on the spot. The exception table leaves out that code, so that an exception from it does not reach handlers that were already left.
- Uses of an uninitialized `let` or `const` within one function are decided at compile time. Only closures, `switch` and `this` in the constructor of a derived class need checks at run time.
- `super`, `new.target` and the running function are hidden variables of the enclosing function, like `this`. That is how arrow functions get at them.
- The fields and static blocks of a class are compiled into two functions, one for each new instance and one for the class itself.
- A function with a direct call of `eval` keeps all variables that the code could use in environments. The bytecode describes the scopes around the call, so that `eval` code is compiled like a nested function.
- In a `with`, and where a sloppy `eval` may add variables, a name can belong to an object that is only known at run time. The compiler emits a lookup in those objects before the static access, for the names that this concerns and no others.
- Classes are strict code even inside a sloppy function. The bytecode lists those parts, which only matters once an assignment or deletion fails.

## VM stack and call frames

The VM stack is a contiguous region, separate from the native stack:

```text
┌────────────────────┐
│ registers 0..n     │
├────────────────────┤
│ arg count, flags   │
│ new.target         │
│ this               │
│ callee             │
│ CodeBlock          │
│ return pc          │
│ caller frame       │
│ saved pc           │
└────────────────────┘
```

- A JS-to-JS call, including one by `new` or `super()`, only pushes a new frame, and so does running the fields of a class. It does not recurse in Rust. `new.target` tells calls by `new` apart, which return `this` unless the function returns another object. In a derived class, `this` starts out empty and `super()` fills it in.
- A builtin that calls back into JS (the callback of `Array.prototype.map`) does re-enter the interpreter and uses native stack, and so do getters, setters, conversions such as `valueOf`, and the methods of iterators written in JS. For arrays with the original `next` method, the interpreter gets the values directly. Both limits need checking. Overflow becomes a `RangeError`.
- On `yield`, a generator copies the registers of its own frame to the heap, and `next()` copies them back. Async functions and async generators do the same at each `await`, and the microtask queue makes them go on. The object with the copy is called a coroutine. For a generator it is the generator object itself.
- Going on puts the frame back on the stack from native code, so generators that delegate to each other use native stack.
- The bytecode handles a `return()` from outside like a `return` statement at the `yield`, which runs `finally` blocks and closes iterators. An exception from outside is thrown at the instruction that stopped.

## Interpreter

A `loop { match opcode }` on stable Rust. Explicit tail calls (`become`) suit dispatch better but are not stable yet, so each opcode body is kept separate from the dispatch loop to allow a later switch.

Fast paths such as int + int or an IC hit are inside the handler. Slow paths are separate `#[cold]` functions.

## Inline caches

Every instruction that reads, assigns or defines a property with a fixed name has a cache of up to four structures, see `ic.rs`. An entry says where the property is for objects with that structure: in a slot of the object, in a slot of a prototype, nowhere, or in the next slot, which moves the object to another structure.

The structure of an object covers its own properties and which prototype it has, but not the properties of its prototypes. Entries about those hold the `prototype_epoch` of the VM, which changes when a property of any prototype is added, removed or changes its attributes. Changing only the value does not matter, as entries refer to the slot.

Objects whose properties do not follow from the structure, such as proxies and the global object, have a structure of their own, so that no entry ever matches them. Caches refer to structures and objects weakly.

Each call remembers whether it always led to functions with the same code, always to functions of the engine, or to different ones. Only the optimizing JIT uses that. Operators and accesses with a computed key have no cache yet.

## Exceptions

JS errors propagate as `Result<T, Throw>`. `Throw` is an empty type and the exception itself is in the VM, which keeps the `Result` small. The interpreter looks up the handler table by pc. If there is no handler, it drops the frame and continues in the caller. If native code made the call, the `Result` goes back there first.

The frame header has a slot for the current pc. The interpreter fills it in before anything that can throw or call other code, but not on fast paths. Handlers and stack traces rely on it.

`finally` compiles to ordinary bytecode, once. Every way out of the protected blocks stores where to go next in a register: on to the next statement, throwing again, returning, or a `break` or `continue`.

An error object records the running functions when it is created. The text of `stack` is only made when something reads it.

Features that pwjs does not support yet end the script with an error that JS code cannot catch, so that scripts do not mistake them for a `TypeError` or the like.

## Limits

`Runtime::interrupt_handle` gives something that stops scripts from any thread, and `Runtime::set_memory_limit` limits what objects take up, see `limits.rs`. Both set one byte, which every round of a loop and every call checks, in machine code too. The script then ends with an error that it cannot catch. Regular expressions check it while they match, see `RegExp::find`. Other functions of the engine do not, apart from those that call back.

## Functions written in JS

A few functions of the library wait for promises, such as `Array.fromAsync`. Those are in `self_hosted.js`, which gets compiled when a script first needs one. Scripts only see a native function that calls it. As scripts can replace the methods of builtins, that code only uses syntax and the helpers it gets.

## JIT

### Tier 2: baseline

Translates each bytecode straight to machine code, with no IR and no register allocation. JS registers stay on the VM stack in the same layout, so entering the JIT in the middle of a loop (OSR) only takes a jump to the address that matches the pc.

Machine code keeps nothing outside of the frame between two instructions. Where it cannot go on, because an instruction has no translation or a fast path does not apply, it returns the pc. The interpreter runs that one instruction, and enters the machine code again at the next one that has an entry. See `pwjs_runtime::jit`.

A call creates a frame just like the interpreter does, and then jumps to the code of the callee. A return jumps to the entry after the call. So JS calls do not use the native stack here either, and any frame can go on in either tier. When machine code returns to the interpreter, another function can be at the top of the stack than the one it was entered with, so the interpreter always looks at the current frame. Machine code does the common calls by itself. A helper covers `new`, functions of the engine and calls with more arguments than parameters.

Machine code creates ordinary objects by itself: it takes a cell from the free list and copies the image of an empty object into it. It also adds properties, if the inline cache knows the next structure and the property fits into the cell. When a collection is due, the free list is empty or the GC runs in stress mode, a helper takes over. See `objects.rs` in `pwjs_jit`.

Helpers can allocate, collect garbage, run JS and throw. Before that, the position of the instruction goes into the frame. After an exception, machine code returns `THROWN`, and the interpreter looks for the handler.

A function is compiled once its calls and rounds of loops add up to 100. `PWJS_JIT` sets another number, where 1 compiles everything at once and 0 turns the JIT off.

### Tier 3: optimizing

Works on a loop once that has run 1000 rounds in baseline code, and only if it can translate every instruction in it. For everything else there are [units](#units). `await`, `yield`, template literals and spreading are among those it cannot. That is fine in code that is never reached, such as the handler of an exception. Calls and `throw` that never ran do not count: reaching one leaves the loop. See `optimizing/mod.rs` in `pwjs_jit`.

1. **List the instructions**, with those of the functions that become a part of the loop. Look at what the registers of the frame hold right now, guess that their types stay like that, and find the types of all other values by following the code.
2. **Build a graph in SSA form.** Guesses about objects come from the inline caches: which structure an object has, where the property is, which function a call leads to. Each check is an operation of its own, and what relies on it has it as an argument.
3. **Simplify.** An operation that was done before with the same arguments is not done again. One that gives the same result in every round moves before the loop. For reads and checks, that also takes that nothing wrote to the same area of memory in between, such as "slot 2 of objects with this structure". Values that were just written do not have to be read.
4. **Assign registers** for the whole loop, with a linear scan. What does not fit goes to the native stack, where the GC finds it, as it scans that conservatively.
5. **Write the code.** The frame only gets the values when the loop ends or a guess was wrong.

**Leaving.** Every check has a snapshot, which says what the registers of the frame should hold at that instruction. If the check fails, the code writes that and returns to the interpreter. This works at any instruction, as each one checks everything before it changes anything. Snapshots leave out registers that nobody reads any more. A check that moved before the loop goes back to the start of the loop. The next version of the code does not move that one, and covers the types that did not fit. After too many failures, the loop stays in tier 2.

The machine code contains the addresses of structures, prototypes and functions. The cell of the loop's function keeps these alive.

**Inlining.** If a call always led to the same small function, its instructions become a part of the loop, behind a check that the callee still has that code. With up to three different functions, the code of all of them is there, and the callee decides. This works for calls in inlined functions too, up to three levels, and for `new` and `super()`. Classes with fields or private methods leave the loop. The registers of the function are where they would be in a real frame, right after the frame of its caller. When a check fails, the code also completes the headers of all frames up to there, so the interpreter finds the stack that ordinary calls would have left. The same happens before calls of functions of the engine, for stack traces. A few functions of `Math` take an instruction instead of a call.

A loop becomes a unit instead if it calls functions that are too big or that contain recursion, `try` or `arguments`, or if one call leads to more than three functions.

**Arrays.** Machine code reads and replaces dense elements by itself, and only checks the kind of the object once as long as nothing can change its elements. Appending, `push` and iterators go through helpers that do nothing but the usual case, and leave the loop otherwise.

**Objects that nobody sees.** If only snapshots use a new object, the loop does not create it. Its properties stay in registers, and an exit creates the object with them.

#### Units

A unit is all code of a function that can come after a position: the start of a function that was called 10,000 times, or a busy loop that is too much for the steps above. It goes through the same compiler, with two differences:

- **It calls functions that do not become a part of it.** That must not use the native stack. So the code writes the registers that it still needs to the frame, creates the next frame and jumps to the other function. The call returns to a new entry of the unit, which loads the registers and checks their types.
- **It leaves instructions that it cannot translate to the interpreter**, in the same way: it writes everything to the frame, the interpreter does this one instruction, and then finds the next entry.

The entries are in the same table that calls and returns of tier 2 use, `JitState::entries`. So any tier can go on after any call, no matter which one the function was in before: the unit is for the case where the types fit, and otherwise its checks lead to the interpreter.

Values in registers of the processor do not survive a call or such an instruction. Every operation depends on an area of memory for that, `Area::Values`, so that `simplify` neither uses an old result nor moves anything across. The code for functions and units uses the same native stack frame, as they jump to each other.

A function becomes a part of a unit only if it is small and if all that it does can be translated, without calls of other functions. `compile_unit` finds that out by trying, and leaves out the ones that did not work.

A guess that was wrong once can be wrong again and again, such as reading a property that is not there. So the next version leaves only that one instruction to the interpreter, and has an entry after it. Large programs would otherwise compile each function four times for nothing. The way through that entry joins the usual one, so values from before cannot be used after that either.

When a unit made too many wrong guesses, its entries go back to tier 2, and the next call compiles another version. There are at most four. `PWJS_JIT_LOG=1` tells what gets compiled.

#### Testing the guesses

`PWJS_JIT_GIVE_UP=1` makes each version of a loop or unit give up at another instruction after three rounds, to test that the snapshots are right at each of them.

### Platform constraints

- macOS on ARM64: executable memory needs `MAP_JIT`, per-thread switching between write and execute, and an instruction cache flush after writing.
- Ordinary iOS apps cannot JIT, so the interpreter must always be good enough on its own.
- A Rust panic must not unwind through JIT code. Helper functions use `extern "C"`, where a panic aborts.

## Modules

- A module is compiled to one coroutine. Its code creates the environment and the functions, and then stops at `StartModule`. That much runs while linking, so that modules in a cycle can call each other's functions. Evaluating makes the coroutine go on, and a top-level `await` stops it like in any async function.
- All variables at the top level of a module are in its environment on the heap. An import is a variable of the importing module that holds an `ImportBinding`, which points to the slot in the other module. `LoadImport` follows it at each use, so imports are live.
- `modules.rs` follows the algorithms of the spec for linking and evaluating, including the order in which modules that wait continue.
- A request has a phase. A deferred module is linked with the others, and only the modules with `await` that it needs run right away. Its namespace evaluates it before it answers the first question about an export. The source of a module comes from `ModuleLoader::source_class`, for kinds of modules that the host implements.

## ShadowRealm

- Each one is a realm like those for tests, see `realm.rs`. Only primitive values and functions go from one realm to the other. `wrap_for` in `shadow_realm.rs` is the only way through, and makes a closure that converts the arguments and the result of each call in the same way.

## `Temporal` and `Intl`

- The arithmetic of `Temporal` is in the crate `temporal`, and the data and patterns of `Intl` are in ICU4X. The modules `temporal/` and `intl/` read arguments and options in the order that scripts can observe, and wrap the results. `options.rs` has what both need.
- An object keeps its internal slots in `ObjectKind::Temporal` or `ObjectKind::Intl`. Only the latter can refer to a value: the bound function of `format` and `compare`, or the string of `Segments`.
- `Intl.DateTimeFormat` takes the CLDR pattern for the closest set of fields from ICU4X, changes the widths to what the options say, and formats with that.
- `Intl` is a feature of the crate, which `no_intl.rs` replaces when it is off.

## Tail calls

- Nothing marks a tail call. `Frame::only_passes_result` looks at the instruction after a call: if that returns the result, no handler covers the call, and the code is strict, then the frame is not needed anymore.
- `Stack::limit` is where calls between JS functions stop to look for such frames. The interpreter then moves the other frames together with `Stack::drop_finished`, up to the last frame that native code created, as Rust code may refer to those below. Machine code leaves to the interpreter for that.
- Frames can therefore move at any call, but only those that the innermost interpreter loop runs. Nothing outside of the stack may hold on to them.

## Decorators

- A class with decorators or an `accessor` puts what the compiler knows about its elements into an array, in a variable that scripts cannot name. `applyDecorators` in `self_hosted.js` goes through it, defines the methods, and returns the class. The functions that create fields read the initializers from the same array.
- Other classes do not pay for any of that.

## Realms

- A `Realm` has a global object, the builtins and the loaded modules. Strings, symbols and the heap belong to the `Vm`. `Vm::realm` is the realm of the running function, in place, so that builtins read `vm.realm.object_prototype` without looking anything up. The others wait in `Vm::other_realms`.
- Code, native functions and global objects know the number of their realm. The interpreter calls a function directly only if that is the current one. All other calls go through `Vm::call` or `construct_with`, which switch to the other realm and back. These are the only calls between JS functions that recurse in Rust.
- Only code of the first realm becomes machine code. Machine code therefore never meets a compiled function of another realm, and leaves the rest to the interpreter.

## Embedding API

```rust
let mut runtime = pwjs::Runtime::new();
runtime.define_function("log", |cx, args| { /* ... */ Ok(Value::Undefined) });
runtime.eval_module(source, name)?;
let result = runtime.enter(|cx| cx.call(&function, (), &[1.into()]))?;
```

- A `Runtime` owns the heap and belongs to a single thread. Several of them can share the memory of a `SharedArrayBuffer`: `Context::shared_buffer` returns a handle that can go to another thread, and `new_shared_buffer` creates an object for it there. See `shared.rs`. It starts with one realm, and `Context::new_realm` adds others.
- The host holds JS values as `Value`. Numbers and strings are copies. An object is a handle that keeps it alive, and never a `Gc<T>`. Using a value with another runtime panics.
- `Runtime::enter` and host functions give access to a `Context`, which reads properties and calls functions. Microtasks run at the end of `enter`, `eval` and `eval_module`.
- The host can define classes, and objects that carry data of its own, which take part in garbage collection. See [host objects](host-objects.md).
- The host provides a `ModuleLoader`. `FileLoader` is one for files. Loading a module is a `Graph` that counts what is missing, so a loader can also hand in sources later, see [embedding](embedding.md).

See `crates/pwjs/examples/embed.rs` for a complete program.
