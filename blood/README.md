# doclint in Blood

A port of the Rust crate at the repository root to [Blood](https://blood-lang.org/). The Rust build is the reference: for the same input, both must print the same bytes and exit with the same status.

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
| `core/` | `doclint`, `doclint.text` | `src/diagnostic.rs`, `src/link_url.rs`, `src/rules/mod.rs`, `src/config/enums.rs` |
| `config/` | `doclint.config` | `src/config/` |
| `cmark/` | `doclint.cmark` | the parts of `pulldown-cmark` 0.13 that doclint enables |
| `markdown/` | `doclint.markdown` | `src/markdown/` |
| `git/`, `workspace/` | `doclint.git`, `doclint.workspace` | `src/git/`, `src/workspace/` |
| `rules/` | `doclint.rules` | `src/rules/` |
| `semantic/` | `doclint.semantic` | `src/semantic/` |

## Porting rules

- **Same behavior.** Keep messages, remedies, ordering, and identities byte for byte. A difference you cannot remove belongs in the pull request, not in a comment.
- **Names.** Rust `Type::method` becomes `Type.method`, in the namespace of its module. A child namespace does not see its parent's names: write `doclint.RepoPath` and `doclint.text.cut`.
- **Ownership.** `s[a..b]` is a borrowed view. To store or return text, use `doclint.text.cut` or `.clone()`. Structs do not hold borrows, so refer to a list item by index.
- **Private names are per namespace.** Two files in one namespace cannot both declare `priv fn helper`.
- **Closures** can only be passed directly as an argument. Write a loop instead of storing one.
- **Errors** are typed: `fails { E }`, `f()?`, and `f() catch { e => ... }`.
- **`std.Ord` by hand** also needs `fn unordered(_x: T) -> bool { false }`. A derived `Default` on an enum needs `@std.Default(default)` on one variant.
- **`"$name"` interpolates.** Write `$$` for a dollar sign.
