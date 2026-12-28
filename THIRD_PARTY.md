# Third-party code and data

pwjs itself is under the MIT license or the Apache License 2.0, at your option. These parts of the repository come from others:

| Part | From | License |
|---|---|---|
| `third_party/regress`, the crate `pwjs_regress` | [regress](https://github.com/ridiculousfish/regress) 0.12.0, with changes. `git log` shows them | MIT or Apache-2.0, in that directory |
| `units.txt`, `names.txt`, `dates.txt` and `locales.txt` in `crates/pwjs_runtime/src/intl` | Unicode CLDR | [Unicode License v3](LICENSES/Unicode-3.0.txt) |
| `zones.txt` there | `zone.tab` of the IANA time zone database | public domain |

The dependencies in `Cargo.lock` have licenses of their own: MIT, Apache-2.0, Unicode-3.0, Zlib or the Unlicense. Programs that contain pwjs have to pass on their notices.

test262 and the packages that `compat/` tests are not in the repository. The scripts there download them.
