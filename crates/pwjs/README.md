# pwjs

A JavaScript engine written in Rust, to embed in Rust programs.

```rust
let mut runtime = pwjs::Runtime::new();
let value = runtime.eval("let n = 20; n * 2 + 2")?;
assert_eq!(value, pwjs::Value::Number(42.0));
```

**This is an alpha version.** All tests of [test262](https://github.com/tc39/test262) pass, but expect bugs, and changes to the API. The [changelog](https://github.com/pilotworks/pwjs/blob/main/CHANGELOG.md) lists what to know before using it. Above all:

- Do not run code with it that you do not trust. It is not a sandbox.
- There are no Web or Node APIs, not even `setTimeout` or `console`. Your program provides what scripts need.
- The JIT only works on macOS with ARM64. Everything else runs in the interpreter.

## Features

Both are on by default:

- `intl`: the data for `Intl`, about 16 MB.
- `jit`: the JIT compilers.

## More

- [Example](https://github.com/pilotworks/pwjs/blob/main/crates/pwjs/examples/embed.rs)
- [Scripts, modules, bytes and strings](https://github.com/pilotworks/pwjs/blob/main/docs/embedding.md)
- [Classes and objects of the host](https://github.com/pilotworks/pwjs/blob/main/docs/host-objects.md)
- [All documentation](https://github.com/pilotworks/pwjs#documentation)

## License

MIT or Apache-2.0, at your option. [THIRD_PARTY.md](https://github.com/pilotworks/pwjs/blob/main/THIRD_PARTY.md) lists code and data from others.
