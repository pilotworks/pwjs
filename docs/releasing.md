# Releasing

## Crates

crates.io only takes a crate if everything it depends on is there, so `pwjs` needs all of these. In this order, each one only depends on those before it:

| Crate | Why |
|---|---|
| `pwjs_regress` | the changed copy of `regress` in `third_party`, see D-08 |
| `pwjs_syntax` | parser |
| `pwjs_bytecode` | bytecode compiler |
| `pwjs_gc` | garbage collector |
| `pwjs_runtime` | interpreter and standard library |
| `pwjs_jit` | behind the feature `jit`, but that has to be there as well |
| `pwjs` | the only one with an API for others |

They depend on each other with `=`, as the others can change with every version. `pwjs_test262` is only for testing, and `pwjs_cli` only runs scripts without any APIs around them. Both have `publish = false`.

## Steps

1. Set the version in `Cargo.toml`, for the package and the dependencies, in `crates/pwjs_syntax/Cargo.toml` and in `third_party/regress/Cargo.toml`. Set the date in `CHANGELOG.md`.
2. Run the checks in [testing](testing.md), push, and wait for CI.
3. Publish the crates from a clean copy of that commit. A version on crates.io can never be replaced or deleted, only yanked. After five new crates, crates.io only takes one more every ten minutes. New versions of crates that are there already have a higher limit.
4. Add `pwjs` from crates.io to an empty project, and run something.
5. Tag the commit as `v` and the version, push the tag, and create the release on GitHub. This comes last, as a tag would have to move if crates.io refused something.

```bash
cargo publish --manifest-path third_party/regress/Cargo.toml
cargo publish --workspace
```
