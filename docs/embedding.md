# Scripts, modules, bytes and strings of the host

How a program with an event loop, such as a browser, runs scripts and exchanges data with them. Classes and objects of the host are in [host objects](host-objects.md). The code is in `host.rs`, `host_modules.rs`, `host_bytes.rs` and `host_text.rs`.

## Scripts inside of scripts

`Runtime::eval_named` is for the outermost script. `Context::eval_script` does the same from inside of a host function, such as when a script inserts a `<script>`. Top-level `let`, `const` and `class` become global, which an indirect `eval` does not do. Microtasks only run when the outermost script ends.

## Modules that load later

`ModuleLoader::load` returns a source at once. A loader that cannot do that returns true from `load_later`, and keeps the `ModuleLoad` that it got. It has the name and kind of the module, and can go to another thread.

| Step | Function |
|---|---|
| Start with a source, such as `<script type="module">` | `Context::load_module_source` |
| Start with a name, such as one with `src` | `Context::load_module` |
| A module is needed | `ModuleLoader::resolve`, then `load_later` |
| Its source is there, or failed to load | `Context::finish_load` |
| Everything is loaded and linked | the callback gets a `Module` |
| Run it | `Context::evaluate_module`, with a callback for the end or the error |

- `import()` in scripts and modules goes through the same `load_later`. Its promise settles after `finish_load`.
- `finish_load` compiles the source and asks for what it imports before it returns, so a graph loads as many modules at the same time as it can.
- All callbacks run in microtasks, also if nothing had to wait. Nothing blocks for a top-level `await`.
- The loader is asked once for each name and kind in each realm. If loading fails, everything that waits for the module fails, and the next request asks again. A host that wants to remember failures does so in its loader.
- Modules from `load_module_source` cannot be imported. So several of them can have the name of the same page.
- `Runtime::eval_module` stays for hosts that load sources at once. It fails if something is still loading.
- A module stays in memory as long as the runtime.

## Bytes

`Context::new_array_buffer` and `new_uint8_array` take a `Vec<u8>` without copying it, or copy a slice. `read_bytes` copies the bytes of a buffer, typed array or `DataView`, and `write_bytes` changes some in place. Both throw a `TypeError` for a detached buffer. `bytes_info` tells what an object is before that: its real class, the buffer, offset and length, and whether it is detached, out of bounds, shared or immutable.

There is no access without a copy. A slice would have to block everything that can detach or resize the buffer.

## Strings

JS strings can have halves of surrogate pairs, which a Rust `String` cannot. `Value::String` is for all strings that are valid Unicode. Only the others are a `Value::Utf16`. **Code that matches on `Value::String` alone does not see those.** Use instead:

- `Value::to_utf16` and `Value::from_utf16` to keep every unit;
- `Value::as_text` for text with U+FFFD in their place;
- `Context::to_js_string` to convert any value to a string without loss, and `to_string` for a `String` with U+FFFD.

A `&[u16]` can also be the key of a property. Names of functions, descriptions of symbols and messages of errors are always a `String`.
