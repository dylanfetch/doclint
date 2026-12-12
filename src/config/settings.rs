//! Compiled `[settings]`: file selection, link resolution inputs, and `file:` URL mounts.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use super::custom::repo_path;
use super::matchers::{GlobList, require_non_blank};
use super::raw::RawSettings;
use super::{ConfigError, SluggerDialect};
use crate::diagnostic::{RepoPath, RepoPathError};

/// Globs linted when `settings.include` is unset.
pub const DEFAULT_INCLUDE: &[&str] = &["**/*.md"];

/// Safe ignores applied when `settings.ignore` is unset.
pub const DEFAULT_IGNORE: &[&str] = &[
    ".git/**",
    ".doclint/**",
    "node_modules/**",
    "target/**",
    ".venv/**",
    ".venv-ci/**",
    "dist/**",
    "build/**",
    "__pycache__/**",
];

/// URL schemes treated as external links when `settings.external_schemes` is unset.
pub const DEFAULT_EXTERNAL_SCHEMES: &[&str] = &["ftp", "http", "https", "mailto", "tel"];

/// Where a `file:` URL mount points, resolved lexically without touching the filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountTarget {
    /// The lint root itself.
    LintRoot,
    /// A directory inside the lint root.
    Repo(RepoPath),
    /// A directory outside the lint root: an absolute path as written, or a relative
    /// path that climbs above the lint root, joined onto it.
    External(PathBuf),
}

/// One `settings.file_url_roots` entry mapping a `file:` URL path prefix to a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileUrlMount {
    /// Normalized URL path prefix: forward slashes, one leading `/`, no trailing `/`.
    pub prefix: String,
    /// Directory the prefix maps to.
    pub target: MountTarget,
}

/// Compiled `[settings]` table.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Files to lint.
    pub include_set: GlobList,
    /// Files never linted; wins over `include_set`.
    pub ignore_set: GlobList,
    /// Directories whose whole subtree is ignored, so a walker may skip them unread.
    pub dir_prune_set: GlobList,
    /// Heading anchor slugger.
    pub slugger: SluggerDialect,
    /// Lowercase URL schemes treated as external links.
    pub external_schemes: BTreeSet<String>,
    /// Heading IDs reserved by the rendering layout.
    pub reserved_heading_ids: BTreeSet<String>,
    /// Directory that root-relative links (`/guide.md`) resolve against; `None` is the lint root.
    pub root_link_base: Option<RepoPath>,
    /// `file:` URL mounts, longest prefix first.
    pub file_url_roots: Vec<FileUrlMount>,
    /// Baseline file a lint reads when no baseline flag is given, relative to the lint root.
    pub baseline: Option<RepoPath>,
}

impl Settings {
    pub(super) fn compile(raw: &RawSettings, lint_root: &Path) -> Result<Self, ConfigError> {
        let include = owned_or_default(raw.include.as_deref(), DEFAULT_INCLUDE);
        let mut ignore = owned_or_default(raw.ignore.as_deref(), DEFAULT_IGNORE);
        ignore.extend(raw.extend_ignore.iter().cloned());
        let ignore_set = GlobList::compile(&ignore, "settings.ignore")?;
        let prunable: Vec<&str> = ignore_set
            .patterns()
            .iter()
            .filter_map(|pattern| prunable_dir(pattern))
            .collect();

        Ok(Self {
            include_set: GlobList::compile(&include, "settings.include")?,
            dir_prune_set: GlobList::compile(&prunable, "settings.ignore")?,
            ignore_set,
            slugger: raw.slugger,
            external_schemes: compile_schemes(raw.external_schemes.as_deref())?,
            reserved_heading_ids: compile_reserved_ids(&raw.reserved_heading_ids)?,
            root_link_base: compile_root_link_base(raw.root_link_base.as_deref())?,
            file_url_roots: compile_mounts(raw, lint_root)?,
            baseline: compile_baseline(raw.baseline.as_deref())?,
        })
    }

    /// Returns `true` when `path` is selected for linting.
    pub fn is_included(&self, path: &RepoPath) -> bool {
        self.include_set.is_match(path) && !self.ignore_set.is_match(path)
    }

    /// Returns `true` when everything below directory `dir` is ignored.
    pub fn prunes_dir(&self, dir: &RepoPath) -> bool {
        self.dir_prune_set.is_match(dir)
    }
}

fn owned_or_default(explicit: Option<&[String]>, default: &[&str]) -> Vec<String> {
    explicit.map_or_else(
        || default.iter().map(|&glob| glob.to_owned()).collect(),
        <[String]>::to_vec,
    )
}

/// Directory glob for an ignore pattern that covers an entire subtree (`dir/**`).
fn prunable_dir(pattern: &str) -> Option<&str> {
    let dir = pattern.strip_suffix("/**")?;
    (!dir.is_empty() && dir != "**").then_some(dir)
}

fn compile_schemes(explicit: Option<&[String]>) -> Result<BTreeSet<String>, ConfigError> {
    let Some(schemes) = explicit else {
        return Ok(DEFAULT_EXTERNAL_SCHEMES
            .iter()
            .map(|&scheme| scheme.to_owned())
            .collect());
    };
    schemes
        .iter()
        .map(|raw| {
            let scheme = raw.trim().to_ascii_lowercase();
            let scheme = scheme.trim_end_matches("//").trim_end_matches(':');
            let mut chars = scheme.chars();
            let valid = chars.next().is_some_and(|first| first.is_ascii_lowercase())
                && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
            if valid {
                Ok(scheme.to_owned())
            } else {
                Err(ConfigError::invalid(
                    "settings.external_schemes",
                    format!("`{raw}` is not a URL scheme such as `https`"),
                ))
            }
        })
        .collect()
}

fn compile_reserved_ids(ids: &[String]) -> Result<BTreeSet<String>, ConfigError> {
    ids.iter()
        .map(|id| {
            require_non_blank(id, "settings.reserved_heading_ids")?;
            Ok(id.clone())
        })
        .collect()
}

fn compile_root_link_base(raw: Option<&str>) -> Result<Option<RepoPath>, ConfigError> {
    let Some(raw) = raw else { return Ok(None) };
    require_non_blank(raw, "settings.root_link_base")?;
    match RepoPath::parse(raw) {
        Ok(base) => Ok(Some(base)),
        // `.` names the lint root, which is the default base.
        Err(RepoPathError::Empty) => Ok(None),
        Err(err) => Err(ConfigError::invalid(
            "settings.root_link_base",
            err.to_string(),
        )),
    }
}

/// Validates the default baseline path lexically; the file is only read by a lint.
fn compile_baseline(raw: Option<&str>) -> Result<Option<RepoPath>, ConfigError> {
    let Some(raw) = raw else { return Ok(None) };
    require_non_blank(raw, "settings.baseline")?;
    repo_path(raw, "settings.baseline").map(Some)
}

fn compile_mounts(raw: &RawSettings, lint_root: &Path) -> Result<Vec<FileUrlMount>, ConfigError> {
    let mut mounts: Vec<FileUrlMount> = Vec::with_capacity(raw.file_url_roots.len());
    for (key, target) in &raw.file_url_roots {
        let context = format!("settings.file_url_roots.\"{key}\"");
        let prefix = normalize_mount_prefix(key).ok_or_else(|| {
            ConfigError::invalid(&context, "mount prefix must name a directory below `/`")
        })?;
        if mounts.iter().any(|mount| mount.prefix == prefix) {
            return Err(ConfigError::invalid(
                &context,
                format!("duplicates the mount prefix `{prefix}` after normalization"),
            ));
        }
        require_non_blank(target, &context)?;
        mounts.push(FileUrlMount {
            prefix,
            target: resolve_mount_target(target, lint_root, &context)?,
        });
    }
    mounts.sort_by(|a, b| {
        b.prefix
            .len()
            .cmp(&a.prefix.len())
            .then_with(|| a.prefix.cmp(&b.prefix))
    });
    Ok(mounts)
}

/// Normalizes a `file:` URL path prefix to `/seg/seg`, or `None` when it has no segments.
fn normalize_mount_prefix(raw: &str) -> Option<String> {
    let unified = raw.trim().replace('\\', "/");
    let path = unified.strip_prefix("file://").unwrap_or(&unified);
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    (!segments.is_empty()).then(|| format!("/{}", segments.join("/")))
}

/// Classifies a mount target with [`RepoPath`] and joins root-escaping targets lexically.
fn resolve_mount_target(
    raw: &str,
    lint_root: &Path,
    context: &str,
) -> Result<MountTarget, ConfigError> {
    match RepoPath::parse(raw) {
        Ok(dir) => Ok(MountTarget::Repo(dir)),
        Err(RepoPathError::Empty) => Ok(MountTarget::LintRoot),
        Err(RepoPathError::Absolute(_)) => Ok(MountTarget::External(PathBuf::from(raw))),
        Err(RepoPathError::EscapesRoot(_)) => {
            Ok(MountTarget::External(lexical_join(lint_root, raw)))
        }
        Err(err) => Err(ConfigError::invalid(context, err.to_string())),
    }
}

/// Joins `relative` onto `base`, resolving `.` and `..` without touching the filesystem.
fn lexical_join(base: &Path, relative: &str) -> PathBuf {
    let mut path: PathBuf = base
        .components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect();
    for segment in relative.replace('\\', "/").split('/') {
        match segment {
            "" | "." => {}
            ".." => match path.components().next_back() {
                Some(Component::Normal(_)) => {
                    path.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                Some(Component::ParentDir | Component::CurDir) | None => path.push(".."),
            },
            normal => path.push(normal),
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CompiledPolicy, compile_error, compile_for_test};

    fn path(raw: &str) -> RepoPath {
        RepoPath::parse(raw).expect("valid repo path")
    }

    #[test]
    fn zero_config_uses_documented_defaults() {
        let settings = compile_for_test("").expect("zero config").settings;
        assert_eq!(settings.include_set.patterns(), DEFAULT_INCLUDE);
        assert_eq!(settings.ignore_set.patterns(), DEFAULT_IGNORE);
        assert_eq!(settings.slugger, SluggerDialect::Gfm);
        assert!(
            settings
                .external_schemes
                .iter()
                .eq(DEFAULT_EXTERNAL_SCHEMES)
        );
        assert!(settings.reserved_heading_ids.is_empty());
        assert_eq!(settings.root_link_base, None);
        assert_eq!(settings.file_url_roots, []);
        assert_eq!(settings.baseline, None);

        assert!(settings.is_included(&path("docs/guide.md")));
        assert!(!settings.is_included(&path("docs/guide.txt")));
        assert!(!settings.is_included(&path("node_modules/pkg/README.md")));
        assert!(!settings.is_included(&path(".doclint/notes.md")));
        assert!(settings.prunes_dir(&path("node_modules")));
        assert!(settings.prunes_dir(&path(".doclint")));
        assert!(!settings.prunes_dir(&path("docs")));
    }

    #[test]
    fn ignore_overrides_defaults_and_extend_ignore_appends() {
        let extended =
            compile_for_test("[settings]\nextend_ignore = ['vendor/**', 'docs/*.tmp.md']")
                .expect("compile")
                .settings;
        assert_eq!(
            extended.ignore_set.patterns().len(),
            DEFAULT_IGNORE.len() + 2
        );
        assert!(!extended.is_included(&path("target/doc/a.md")));
        assert!(!extended.is_included(&path("vendor/lib/a.md")));
        // A file-level ignore never prunes its directory.
        assert!(extended.prunes_dir(&path("vendor")));
        assert!(!extended.prunes_dir(&path("docs")));

        let overridden =
            compile_for_test("[settings]\nignore = ['drafts/**']\nextend_ignore = ['**/tmp/**']")
                .expect("compile")
                .settings;
        assert_eq!(overridden.ignore_set.patterns(), ["drafts/**", "**/tmp/**"]);
        assert!(overridden.is_included(&path("target/doc/a.md")));
        assert!(overridden.prunes_dir(&path("docs/tmp")));

        let emptied = compile_for_test("[settings]\nignore = []\ninclude = []")
            .expect("compile")
            .settings;
        assert!(emptied.ignore_set.is_empty());
        assert!(emptied.include_set.is_empty());
        assert!(!emptied.is_included(&path("docs/guide.md")));
    }

    #[test]
    fn link_settings_are_normalized() {
        let settings = compile_for_test(
            "[settings]\nslugger = 'toc'\nexternal_schemes = ['HTTPS://', 'Obsidian:', 'https']\n\
             reserved_heading_ids = ['top']\nroot_link_base = './docs/site/'",
        )
        .expect("compile")
        .settings;
        assert_eq!(settings.slugger, SluggerDialect::Toc);
        assert!(settings.external_schemes.iter().eq(["https", "obsidian"]));
        assert!(settings.reserved_heading_ids.contains("top"));
        assert_eq!(settings.root_link_base, Some(path("docs/site")));

        let root = compile_for_test("[settings]\nroot_link_base = '.'").expect("compile");
        assert_eq!(root.settings.root_link_base, None);

        for (toml, needle) in [
            ("external_schemes = ['not a scheme']", "external_schemes"),
            ("reserved_heading_ids = ['']", "reserved_heading_ids"),
            (
                "root_link_base = '../outside'",
                "escapes the repository root",
            ),
            ("root_link_base = '/abs'", "must be relative"),
            ("slugger = 'github'", "gfm"),
            ("unknown_key = true", "unknown field"),
        ] {
            let err = compile_error(&format!("[settings]\n{toml}"));
            assert!(err.contains(needle), "`{toml}` → {err}");
        }
    }

    #[test]
    fn baseline_is_a_normalized_file_path_inside_the_lint_root() {
        let settings = compile_for_test("[settings]\nbaseline = './lint/../lint/accepted.txt'")
            .expect("compile")
            .settings;
        assert_eq!(settings.baseline, Some(path("lint/accepted.txt")));

        for (value, needle) in [
            ("' '", "settings.baseline: must not be empty"),
            (
                "'.'",
                "settings.baseline: repository path must not be empty or root-only",
            ),
            ("'/abs/accepted.txt'", "must be relative, not absolute"),
            ("'../accepted.txt'", "escapes the repository root"),
            ("['a.txt']", "invalid type"),
        ] {
            let err = compile_error(&format!("[settings]\nbaseline = {value}"));
            assert!(err.contains(needle), "`{value}` → {err}");
        }
    }

    #[test]
    fn file_url_roots_resolve_lexically_against_the_lint_root() {
        let source = "[settings.file_url_roots]\n\
                      '/mnt/vault/' = '.'\n\
                      'file:///mnt/vault/notes' = 'docs/./notes/'\n\
                      'C:\\shared\\' = '../shared/assets'\n\
                      '/srv/abs' = '/srv/data/'\n";
        let policy =
            CompiledPolicy::compile(source, Path::new("/work/repo")).expect("offline compile");
        let mounts: Vec<(&str, &MountTarget)> = policy
            .settings
            .file_url_roots
            .iter()
            .map(|mount| (mount.prefix.as_str(), &mount.target))
            .collect();
        assert_eq!(
            mounts,
            [
                ("/mnt/vault/notes", &MountTarget::Repo(path("docs/notes"))),
                (
                    "/C:/shared",
                    &MountTarget::External("/work/shared/assets".into())
                ),
                ("/mnt/vault", &MountTarget::LintRoot),
                ("/srv/abs", &MountTarget::External("/srv/data/".into())),
            ]
        );

        let relative_root =
            compile_for_test("[settings.file_url_roots]\n'/m' = '../../up'").expect("compile");
        assert_eq!(
            relative_root.settings.file_url_roots[0].target,
            MountTarget::External("../../up".into())
        );
    }

    #[test]
    fn file_url_roots_reject_empty_and_duplicate_prefixes() {
        for (entries, needle) in [
            ("'/' = 'docs'", "must name a directory"),
            (
                "'/mnt/a' = 'x'\n'\\mnt\\a\\' = 'y'",
                "duplicates the mount prefix `/mnt/a`",
            ),
            ("'/mnt/a' = ' '", "must not be empty"),
        ] {
            let err = compile_error(&format!("[settings.file_url_roots]\n{entries}"));
            assert!(err.contains(needle), "`{entries}` → {err}");
        }
    }
}
