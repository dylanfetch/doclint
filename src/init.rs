//! `doclint init`: writes a starter `doclint.toml` without ever replacing an existing file,
//! or prints it with `--stdout`.

use std::error::Error;
use std::fmt;
use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// Starter config that `doclint init` writes or prints; it compiles to the zero-config defaults.
pub const STARTER_CONFIG: &str = r#"# doclint configuration — https://doclint.dev
#
# `doclint schema` lists every section, `doclint schema <section>` shows its keys with an
# example, `doclint schema --all` shows every section that way, and `doclint rules` shows the
# effective state of every rule under this file.

[settings]
# Markdown files to lint, relative to the lint root (the directory `doclint check` runs on).
include = ["**/*.md"]
# Report duplicate automatic heading slugs instead of adding numeric suffixes.
# duplicate_heading_slugs = "error"
# Parse Markdown inside admonitions, tabs or JSX components. Add "**/*.mdx"
# to include above to lint MDX files directly.
# admonition_tab_files = ["docs/**/*.md"]
# jsx_component_files = ["**/*.mdx"]
# Added to the default ignores (node_modules at any depth, and at the lint root .git,
# .doclint, target, .venv, dist, build, .obsidian, .trash, ...).
extend_ignore = []
# Also skip files ignored by Git (.gitignore, .git/info/exclude, global Git excludes).
# respect_gitignore = true
# Rules switched off everywhere: rule IDs or ID prefixes such as "LNK".
ignore_rules = []
# Accepted findings to hide on every check, relative to the lint root. Create the file
# first with `doclint check --write-baseline doclint-baseline.txt`, then uncomment.
# baseline = "doclint-baseline.txt"
# Custom URL schemes to accept as external links beside http, https, mailto, tel, and ftp.
# extend_external_schemes = ["app"]
# Allow missing build outputs. Existing files are still checked.
# generated_targets = ["docs/reference/*.md"]
# Resolve published links against indexed sources, in order.
# link_fallback_extensions = [".md", ".mdx"]
# link_index_files = ["index.md", "README.md"]
# link_extension_aliases = { ".html" = [".md", ".mdx"] }
"#;

/// Failure to create the starter config.
#[derive(Debug)]
pub enum InitError {
    /// A file already exists at the target path; it was left untouched.
    AlreadyExists(PathBuf),
    /// The file could not be created or written.
    Io {
        /// Target path.
        path: PathBuf,
        /// Underlying I/O failure.
        source: io::Error,
    },
}

impl fmt::Display for InitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyExists(path) => write!(
                f,
                "`{}` already exists; not overwriting it (delete it first to start over)",
                path.display()
            ),
            Self::Io { path, source } => write!(f, "cannot write `{}`: {source}", path.display()),
        }
    }
}

impl Error for InitError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::AlreadyExists(_) => None,
            Self::Io { source, .. } => Some(source),
        }
    }
}

/// Creates `path` with the starter configuration, failing if anything already exists there.
pub fn write_starter(path: &Path) -> Result<(), InitError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|source| match source.kind() {
            io::ErrorKind::AlreadyExists => InitError::AlreadyExists(path.to_path_buf()),
            _ => InitError::Io {
                path: path.to_path_buf(),
                source,
            },
        })?;
    file.write_all(STARTER_CONFIG.as_bytes())
        .map_err(|source| InitError::Io {
            path: path.to_path_buf(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DEFAULT_IGNORE, DEFAULT_INCLUDE, compile_for_test};

    #[test]
    fn writes_exact_starter_bytes() {
        let tree = crate::testutil::TempTree::new("init");
        let path = tree.path().join("doclint.toml");
        write_starter(&path).expect("init");
        assert_eq!(
            std::fs::read(path).expect("starter"),
            STARTER_CONFIG.as_bytes()
        );
    }

    #[test]
    fn starter_config_compiles_to_the_zero_config_defaults() {
        let policy = compile_for_test(STARTER_CONFIG).expect("starter config must compile");
        assert_eq!(policy.settings.include_set.patterns(), DEFAULT_INCLUDE);
        assert_eq!(policy.settings.ignore_set.patterns(), DEFAULT_IGNORE);
        assert_eq!(policy.settings.baseline, None);
        assert!(!policy.settings.respect_gitignore);
        let zero = compile_for_test("").expect("zero config").settings;
        assert!(policy.settings.generated_targets.is_empty());
        assert_eq!(policy.settings.link_fallbacks, zero.link_fallbacks);
        assert_eq!(policy.settings.external_schemes, zero.external_schemes);
        assert_eq!(
            policy.settings.duplicate_heading_slugs,
            zero.duplicate_heading_slugs
        );
        assert!(policy.settings.admonition_tab_files.is_empty());
        assert!(policy.settings.jsx_component_files.is_empty());
        assert!(STARTER_CONFIG.contains("\n# respect_gitignore = true\n"));
        assert!(STARTER_CONFIG.contains("\n# extend_external_schemes = [\"app\"]\n"));
        assert_eq!(
            policy.selection,
            compile_for_test("").expect("zero config").selection
        );
        assert!(policy.kinds.is_empty() && policy.custom_rules.is_empty());
    }
}
