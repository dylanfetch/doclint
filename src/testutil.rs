//! Temporary directory trees, Git fixtures, and a loopback HTTP server shared by unit tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(feature = "semantic")]
mod http;

#[cfg(feature = "semantic")]
pub(crate) use http::{MockServer, Reply};

static NEXT_TREE: AtomicUsize = AtomicUsize::new(0);

/// Directory tree that is removed when dropped.
pub(crate) struct TempTree(PathBuf);

impl TempTree {
    /// Creates an empty tree; `name` only makes the directory recognizable.
    pub(crate) fn new(name: &str) -> Self {
        let unique = NEXT_TREE.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "doclint-test-{}-{unique}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temporary tree");
        Self(root)
    }

    /// Creates a tree holding a Git repository with one empty commit.
    pub(crate) fn repo(name: &str) -> Self {
        let tree = Self::new(name);
        tree.git(&["init", "--quiet"]);
        tree.git(&["commit", "--quiet", "--allow-empty", "-m", "root"]);
        tree
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    /// Writes `contents` to `relative`, creating parent directories.
    pub(crate) fn write(&self, relative: &str, contents: impl AsRef<[u8]>) {
        let path = self.0.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create fixture directory");
        }
        fs::write(path, contents).expect("write fixture file");
    }

    /// Runs `git` in the tree with a fixed identity, returning its trimmed stdout.
    pub(crate) fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .args([
                "-c",
                "user.name=doclint",
                "-c",
                "user.email=doclint@example.com",
            ])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=.no-hooks",
            ])
            .args(args)
            .current_dir(&self.0)
            // Fixture commands write, so they must only ever see the temporary tree.
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_LITERAL_PATHSPECS")
            .output()
            .expect("run git fixture command");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// Stages everything and commits it.
    pub(crate) fn commit_all(&self, message: &str) {
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "--allow-empty", "-m", message]);
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
