//! Build script: computes the version that `doclint --version` prints.
//!
//! A build from this package's own Git checkout appends the short commit, such as
//! `0.1.0 (9c6d5d1e)`, so a local build is distinguishable from a release. Every other
//! build (a published crate, a source archive, or a copy unpacked somewhere inside another
//! repository) reports the plain package version. Git is consulted at build time only; the
//! result is compiled in as `DOCLINT_BUILD_VERSION`.

use std::env;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Variables that point `git` at a repository other than the one holding the package
/// directory, as a Git hook or a wrapping `git` command exports them.
const GIT_LOCATION_ENV: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

fn main() -> io::Result<()> {
    let package = env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("Cargo did not set CARGO_MANIFEST_DIR"))?;
    let version = env::var("CARGO_PKG_VERSION")
        .map_err(|err| io::Error::other(format!("CARGO_PKG_VERSION: {err}")))?;

    let mut out = io::stdout().lock();
    // Naming any path replaces Cargo's default of rerunning on every package file change.
    writeln!(out, "cargo::rerun-if-changed=build.rs")?;
    let commit = if env::var_os("CARGO_FEATURE_CLI").is_some() {
        if is_own_checkout(&package) {
            for path in head_sources(&package) {
                writeln!(out, "cargo::rerun-if-changed={}", path.display())?;
            }
            head_commit(&package)
        } else {
            // `cargo package` verifies an unpacked copy under the same build-script hash as
            // the checkout. Watching Cargo's packaged-only `Cargo.toml.orig` (relative to the
            // active manifest dir) stays fresh in published crates and forces a rerun when
            // returning to the checkout, where that file does not exist.
            if package.join("Cargo.toml.orig").exists() {
                writeln!(out, "cargo::rerun-if-changed=Cargo.toml.orig")?;
            }
            None
        }
    } else {
        None
    };
    let build_version = match commit {
        Some(commit) => format!("{version} ({commit})"),
        None => version,
    };
    writeln!(
        out,
        "cargo::rustc-env=DOCLINT_BUILD_VERSION={build_version}"
    )
}

/// Runs `git` in `dir`, returning the standard output of a successful run.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    for name in GIT_LOCATION_ENV {
        command.env_remove(name);
    }
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// Whether `package` is the top level of a Git work tree.
///
/// A crate unpacked below the top level of some other repository must not report that
/// repository's commit as its own.
fn is_own_checkout(package: &Path) -> bool {
    git(package, &["rev-parse", "--show-prefix"]).is_some_and(|prefix| prefix.trim().is_empty())
}

/// Short commit of `HEAD`, or `None` before the first commit.
fn head_commit(package: &Path) -> Option<String> {
    let args = [
        "rev-parse",
        "--verify",
        "--quiet",
        "--short=8",
        "HEAD^{commit}",
    ];
    let commit = git(package, &args)?.trim().to_owned();
    let valid = (7..=64).contains(&commit.len()) && commit.bytes().all(|b| b.is_ascii_hexdigit());
    valid.then_some(commit)
}

/// Files and directories whose change can move `HEAD` to another commit.
///
/// These are this work tree's `HEAD`, the shared `packed-refs`, and, while `HEAD` names a
/// branch, that branch's loose ref. Cargo treats a missing path as always changed, so only
/// existing paths are returned: a branch that so far lives in `packed-refs` alone is
/// watched through the nearest existing directory its loose ref will be created in.
fn head_sources(package: &Path) -> Vec<PathBuf> {
    let git_path = |name: &str| {
        let path = git(package, &["rev-parse", "--git-path", name])?;
        // A path inside the package's own `.git` directory is printed relative to it.
        Some(package.join(path.trim_end_matches(['\r', '\n'])))
    };

    let mut sources = Vec::new();
    sources.extend(git_path("HEAD"));
    sources.extend(git_path("packed-refs").filter(|path| path.exists()));
    if let Some(branch) = git(package, &["symbolic-ref", "--quiet", "HEAD"]) {
        let branch = branch.trim();
        // The loose ref itself, then its parents up to and including `refs`.
        let depth = branch.split('/').count();
        let loose = git_path(branch);
        let existing = loose
            .iter()
            .flat_map(|path| path.ancestors().take(depth))
            .find(|path| path.exists());
        sources.extend(existing.map(Path::to_path_buf));
    }
    sources
}
