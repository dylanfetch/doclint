# doclint in Blood

A port of the Rust crate at the repository root to [Blood](https://blood-lang.org/). The Rust build is the reference: for the same documents and config, both must report the same bytes and exit with the same status. Three commands exist only here: `history`, `mv`, and `watch`. The local gate does not build or test this port.

## Build and test

You need the Blood 0.0.21 toolchain and Clang 16 or newer.

```sh
cd blood
blood pkg fetch
blood check && blood test
blood build -o ./doclint
```

`blood test` skips code that no test reaches, so it can pass while `blood check` fails. Run both.

## Commands beyond the Rust build

| Command | What it does |
| --- | --- |
| `doclint history [ROOT]` | Lints the last 50 commits from Git's object store, without a checkout, and names the commit behind each finding. |
| `doclint mv FROM TO` | Moves a file or directory and rewrites the links to it and in it. |
| `doclint watch [ROOT]` | Shows the findings live and checks again when a file changes. |

All three run the one check in `blood/core/lint.blood`. It reads files through the `std.sys.Fs` service, so a caller decides what it sees. `blood/world/` provides the layers: `Imagined` answers from a commit or from a move that has not happened, and refuses every write.

- **Git** starts only to say which `core.excludesFile` applies. The rest of the answer to "is this ignored?" comes from the ignore files and the index.
- **`history`** judges every commit by the config on disk. A commit that cannot be linted is reported and changes nothing.
- **`mv`** lints the tree as the move would leave it before it writes. It stops if a link would lead elsewhere, a frozen document would change, a new finding would appear, or a document would drop out of the check. `--force` accepts only the last two. If a write fails, it undoes what it did and names anything it could not put back.
- **`mv` does not rewrite** HTML links, paths in `doclint.toml`, or links in documents that the config does not include.
- **`watch`** sees every change below ROOT except those in `.git`. After a change to a `--config` file outside ROOT, press `r`. After a change to `core.excludesFile` in Git's config, restart it.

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
| `blood/cli/` | `doclint.cli` | `src/main.rs`, `src/native.rs`, `src/baseline.rs`, `src/init.rs` |
| `blood/world/`, `blood/history/`, `blood/relocate/`, `blood/live/` | `doclint.world`, `doclint.history`, `doclint.relocate`, `doclint.live` | none |

## Known differences

- **Not ported:** the in-memory Rust library, its WebAssembly adapter, and builds with fewer features.
- **Command line:** `std.cli` words help and usage errors its own way. It also takes the word after an option as its value even when that word starts with `-`.
- **`.gitignore`:** the `walk` package skips a line it cannot read, as Git does. The Rust build stops with an error.
- **Requests need `sh`, `dd`, `curl`, and `/dev/fd`.** Semantic checks, `models`, and `auth login` stop before sending anything if one is missing. `curl` applies its own certificates and proxy settings.
- **`--version`** prints the version without a commit.
- **Malformed TOML, regexes, and YAML** can be worded differently. YAML that breaks the indentation rules in ways `saphyr` tolerates is an error here.
- **Names that are not UTF-8:** an empty directory with such a name is an error here, and so is such a ROOT or `--file`.

## Porting rules

- **Blood first.** Use `std` or one of Blood's packages before writing a helper. `blood/config/glob.blood` is an exception: `walk.Glob` reads a malformed pattern as plain text, and a config error must be reported.
- **Same behavior.** Keep messages, remedies, ordering, and identities byte for byte, except for the known differences above.
- **Names.** Rust `Type::method` becomes `Type.method`, in the namespace of its module. A child namespace does not see its parent's names: write `doclint.RepoPath` and `doclint.text.cut`.
- **Ownership.** `s[a..b]` is a borrowed view. To store or return text, use `doclint.text.cut` or `.clone()`. A `view T` field can hold a borrow, but the struct then cannot outlive it, so stored data refers to a list item by index.
- **Services.** A function names what it touches in `needs { ... }`. Take the narrowest service, and let `main` or a test choose the layer. A worker task can only use a `shareable` service.
- **Private names are per namespace.** Two files in one namespace cannot both declare `priv fn helper`.
- **Closures** can only be passed directly as an argument. Write a loop instead of storing one.
- **Errors** are typed: `fails { E }`, `f()?`, and `f() catch { e => ... }`.
- **`std.Ord` by hand** also needs `fn unordered(_x: T) -> bool { false }`. A derived `Default` on an enum needs `@std.Default(default)` on one variant.
- **`"$name"` interpolates.** Write `$$` for a dollar sign.

Code ported from other projects is listed in `blood/THIRD_PARTY_LICENSES`.
