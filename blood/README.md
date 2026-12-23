# doclint in Blood

A port of the Rust crate at the repository root to [Blood](https://blood-lang.org/). The Rust build is the reference: for the same input, both must print the same bytes and exit with the same status. The local gate does not build or test this port.

## Build and test

You need the Blood 0.0.20 toolchain and Clang 16 or newer.

```sh
cd blood
blood pkg fetch
blood check && blood test
blood build -o ./doclint
```

`blood test` skips code that no test reaches, so it can pass while `blood check` fails. Run both.

## Layout

| Directory | Namespace | Rust source |
| --- | --- | --- |
| `blood/core/` | `doclint`, `doclint.text` | `src/diagnostic.rs`, `src/link_url.rs`, `src/rules/mod.rs`, `src/config/enums.rs` |
| `blood/config/` | `doclint.config` | `src/config/` |
| `blood/cmark/` | `doclint.cmark` | the parts of `pulldown-cmark` 0.13 that doclint enables |
| `blood/markdown/` | `doclint.markdown` | `src/markdown/` |
| `blood/git/`, `blood/workspace/` | `doclint.git`, `doclint.workspace` | `src/git/`, `src/workspace/` |
| `blood/rules/` | `doclint.rules` | `src/rules/` |
| `blood/semantic/` | `doclint.semantic` | `src/semantic/` |

## Known differences

- **Not ported:** the in-memory Rust library, its WebAssembly adapter, and builds with fewer features.
- **HTTPS needs `sh`, `dd`, `curl`, and `/dev/fd`.** Semantic checks, `models`, and `auth login` stop before sending anything if one is missing. Requests use `curl` with its certificates and proxy settings.
- **`--version`** prints the version without a commit.
- **Malformed TOML, regexes, and YAML** can be worded differently. YAML that breaks the indentation rules in ways `saphyr` tolerates is an error here.
- **Names that are not UTF-8:** an empty directory with such a name is an error here, and so is any argument that is not UTF-8.

## Porting rules

- **Same behavior.** Keep messages, remedies, ordering, and identities byte for byte. A difference you cannot remove belongs in the pull request, not in a comment.
- **Names.** Rust `Type::method` becomes `Type.method`, in the namespace of its module. A child namespace does not see its parent's names: write `doclint.RepoPath` and `doclint.text.cut`.
- **Ownership.** `s[a..b]` is a borrowed view. To store or return text, use `doclint.text.cut` or `.clone()`. Structs do not hold borrows, so refer to a list item by index.
- **Private names are per namespace.** Two files in one namespace cannot both declare `priv fn helper`.
- **Closures** can only be passed directly as an argument. Write a loop instead of storing one.
- **Errors** are typed: `fails { E }`, `f()?`, and `f() catch { e => ... }`.
- **`std.Ord` by hand** also needs `fn unordered(_x: T) -> bool { false }`. A derived `Default` on an enum needs `@std.Default(default)` on one variant.
- **`"$name"` interpolates.** Write `$$` for a dollar sign.

Code ported from other projects is listed in `blood/THIRD_PARTY_LICENSES`.
