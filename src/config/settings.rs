//! Compiled `[settings]`: file selection, link resolution inputs, and `file:` URL mounts.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use super::custom::repo_path;
use super::matchers::{GlobList, require_non_blank};
use super::raw::RawSettings;
use super::{ConfigError, DuplicateHeadingSlugs, SluggerDialect};
use crate::diagnostic::{RepoPath, RepoPathError};
use crate::link_url::{Authority, FileAddress, below};

/// Globs linted when `settings.include` is unset.
pub const DEFAULT_INCLUDE: &[&str] = &["**/*.md"];

/// Safe ignores applied when `settings.ignore` is unset.
///
/// Only `node_modules` is ignored at any depth, since every package of a monorepo can
/// have its own. The other names cover the lint root alone: a nested `docs/build/` can
/// hold real documents.
pub const DEFAULT_IGNORE: &[&str] = &[
    ".git/**",
    ".doclint/**",
    "**/node_modules/**",
    "target/**",
    ".venv/**",
    ".venv-ci/**",
    "dist/**",
    "build/**",
    "__pycache__/**",
    ".obsidian/**",
    ".trash/**",
];

/// Directory names that hold Git internals or installed dependencies wherever they sit.
///
/// A file below one is never a place a missing file "moved to", so remedies skip them at
/// any depth, even when `settings.ignore` replaces [`DEFAULT_IGNORE`]. The defaults
/// ignore the same names, but `.git` only at the lint root.
pub const UNSUGGESTED_DIRS: &[&str] = &[".git", "node_modules"];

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

/// One `settings.file_url_roots` entry mapping a `file:` URL prefix to a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileUrlMount {
    /// Canonical URL prefix without a trailing `/`: `/path` on this machine, with an
    /// uppercase drive letter when it starts with one, and `file://host/path` on another
    /// host, with the host in lowercase.
    pub prefix: String,
    /// Directory the prefix maps to.
    pub target: MountTarget,
}

/// Ordered, case-sensitive alternatives for ordinary Markdown links.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkFallbacks {
    extensions: Vec<String>,
    index_files: Vec<String>,
    aliases: BTreeMap<String, Vec<String>>,
}

impl LinkFallbacks {
    fn compile(raw: &RawSettings) -> Result<Self, ConfigError> {
        let extensions = &raw.link_fallback_extensions;
        let indexes = &raw.link_index_files;
        check_alternatives(
            extensions,
            "settings.link_fallback_extensions",
            check_extension,
        )?;
        check_alternatives(indexes, "settings.link_index_files", |name, key| {
            if !RepoPath::is_normalized(name)
                || name.trim().is_empty()
                || name.contains(['/', ':', '*', '?', '[', ']', '{', '}'])
                || name.chars().any(char::is_control)
            {
                return Err(ConfigError::invalid(
                    key,
                    format!("expected a single literal index filename, got `{name}`"),
                ));
            }
            Ok(())
        })?;
        for (published, sources) in &raw.link_extension_aliases {
            let key = "settings.link_extension_aliases";
            check_extension(published, key)?;
            if sources.is_empty() || sources.contains(published) {
                return Err(ConfigError::invalid(
                    key,
                    format!("`{published}` must list source extensions other than itself"),
                ));
            }
            check_alternatives(sources, key, check_extension)?;
        }
        Ok(Self {
            extensions: extensions.clone(),
            index_files: indexes.clone(),
            aliases: raw.link_extension_aliases.clone(),
        })
    }

    /// Source suffixes replacing a configured published extension, or `None` when
    /// `suffix` has no alias.
    pub fn alias_sources(&self, suffix: &str) -> Option<&[String]> {
        self.aliases.get(suffix).map(Vec::as_slice)
    }

    /// Fallback extensions appended to clean-URL leaves whose suffix has no alias.
    pub fn fallback_extensions(&self) -> &[String] {
        &self.extensions
    }

    /// Whether some link could resolve to a file named `name` only through an alternative.
    #[cfg(feature = "native")]
    pub fn may_resolve_to(&self, name: &str) -> bool {
        let mut extensions = self.aliases.values().flatten().chain(&self.extensions);
        self.index_files.iter().any(|index| index == name)
            || extensions.any(|extension| name.ends_with(extension.as_str()))
    }

    /// Literal filenames to try beneath an existing directory or the root.
    pub fn index_files(&self) -> &[String] {
        &self.index_files
    }
}

fn check_alternatives(
    values: &[String],
    key: &str,
    validate: impl Fn(&str, &str) -> Result<(), ConfigError>,
) -> Result<(), ConfigError> {
    let mut seen = BTreeSet::new();
    for value in values {
        validate(value, key)?;
        if !seen.insert(value) {
            return Err(ConfigError::invalid(
                key,
                format!("duplicate alternative `{value}`"),
            ));
        }
    }
    Ok(())
}

fn check_extension(value: &str, key: &str) -> Result<(), ConfigError> {
    if value
        .strip_prefix('.')
        .is_some_and(|ext| !ext.is_empty() && ext.chars().all(char::is_alphanumeric))
    {
        Ok(())
    } else {
        Err(ConfigError::invalid(
            key,
            format!("expected a dotted alphanumeric extension such as `.md`, got `{value}`"),
        ))
    }
}

/// Compiled `[settings]` table.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Files to lint.
    pub include_set: GlobList,
    /// Files never linted; wins over `include_set`.
    pub ignore_set: GlobList,
    /// How many globs of `ignore_set` come from `ignore` or its defaults; the ones after
    /// them are `extend_ignore`.
    #[cfg(any(feature = "native", test))]
    pub own_ignores: usize,
    /// Directories whose whole subtree is ignored, so a walker may skip them unread.
    pub dir_prune_set: GlobList,
    /// How many globs of `dir_prune_set` come from the first `own_ignores` ones.
    #[cfg(any(feature = "native", test))]
    pub own_prunes: usize,
    /// When `true`, the default, also exclude files matched by Git ignore rules inside a
    /// Git repository.
    #[cfg(any(feature = "native", test))]
    pub respect_gitignore: bool,
    /// Heading anchor slugger.
    pub slugger: SluggerDialect,
    /// Whether to suffix repeated automatic heading slugs.
    pub duplicate_heading_slugs: DuplicateHeadingSlugs,
    /// Documents with Markdown inside indented admonitions and tabs.
    pub admonition_tab_files: GlobList,
    /// Documents with Markdown inside standalone JSX components.
    pub jsx_component_files: GlobList,
    /// Lowercase URL schemes treated as external links.
    pub external_schemes: BTreeSet<String>,
    /// Heading IDs reserved by the rendering layout.
    pub reserved_heading_ids: BTreeSet<String>,
    /// Directory that root-relative links (`/guide.md`) resolve against; `None` is the lint root.
    pub root_link_base: Option<RepoPath>,
    /// Missing repository paths expected to be generated at build time.
    pub generated_targets: GlobList,
    /// Optional published URL to indexed source mappings.
    pub link_fallbacks: LinkFallbacks,
    /// `file:` URL mounts, longest prefix first.
    pub file_url_roots: Vec<FileUrlMount>,
    /// Canonical `file:` URL prefixes that are skipped when no mount covers them, longest
    /// first: `/path`, `file://host/path`, or a whole host as `file://host`.
    pub ignore_unmounted_file_urls: Vec<String>,
    /// Baseline file a lint reads when no baseline flag is given, relative to the lint root.
    pub baseline: Option<RepoPath>,
}

impl Settings {
    pub(super) fn compile(raw: &RawSettings, lint_root: &Path) -> Result<Self, ConfigError> {
        let include = owned_or_default(raw.include.as_deref(), DEFAULT_INCLUDE);
        let mut ignore = owned_or_default(raw.ignore.as_deref(), DEFAULT_IGNORE);
        #[cfg(any(feature = "native", test))]
        let own_ignores = ignore.len();
        ignore.extend(raw.extend_ignore.iter().cloned());
        let ignore_set = GlobList::compile(&ignore, "settings.ignore")?;
        let prunable: Vec<&str> = ignore_set
            .patterns()
            .iter()
            .filter_map(|pattern| prunable_dir(pattern))
            .collect();

        let file_url_roots = compile_mounts(raw, lint_root)?;
        Ok(Self {
            include_set: GlobList::compile(&include, "settings.include")?,
            dir_prune_set: GlobList::compile(&prunable, "settings.ignore")?,
            #[cfg(any(feature = "native", test))]
            own_prunes: {
                let own = ignore_set.patterns().iter().take(own_ignores);
                own.filter(|glob| prunable_dir(glob).is_some()).count()
            },
            ignore_set,
            #[cfg(any(feature = "native", test))]
            own_ignores,
            #[cfg(any(feature = "native", test))]
            respect_gitignore: raw.respect_gitignore.unwrap_or(true),
            slugger: raw.slugger,
            duplicate_heading_slugs: raw.duplicate_heading_slugs,
            admonition_tab_files: GlobList::compile(
                &raw.admonition_tab_files,
                "settings.admonition_tab_files",
            )?,
            jsx_component_files: GlobList::compile(
                &raw.jsx_component_files,
                "settings.jsx_component_files",
            )?,
            external_schemes: compile_schemes(raw)?,
            reserved_heading_ids: compile_reserved_ids(&raw.reserved_heading_ids)?,
            root_link_base: compile_root_link_base(raw.root_link_base.as_deref())?,
            generated_targets: GlobList::compile(
                &raw.generated_targets,
                "settings.generated_targets",
            )?,
            link_fallbacks: LinkFallbacks::compile(raw)?,
            ignore_unmounted_file_urls: compile_exemptions(raw, &file_url_roots)?,
            file_url_roots,
            baseline: compile_baseline(raw.baseline.as_deref())?,
        })
    }

    /// Returns `true` when `path` is selected for linting.
    pub fn is_included(&self, path: &RepoPath) -> bool {
        self.include_set.is_match(path) && !self.ignore_set.is_match(path)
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

/// `external_schemes`, or its defaults when unset, plus `extend_external_schemes`.
fn compile_schemes(raw: &RawSettings) -> Result<BTreeSet<String>, ConfigError> {
    let mut schemes: BTreeSet<String> = match &raw.external_schemes {
        Some(explicit) => normalize_schemes(explicit, "settings.external_schemes")?,
        None => DEFAULT_EXTERNAL_SCHEMES
            .iter()
            .map(|&scheme| scheme.to_owned())
            .collect(),
    };
    schemes.extend(normalize_schemes(
        &raw.extend_external_schemes,
        "settings.extend_external_schemes",
    )?);
    Ok(schemes)
}

/// Lowercases each scheme and drops a trailing `:` or `://`, naming `setting` on a
/// spelling that is no URL scheme.
fn normalize_schemes(schemes: &[String], setting: &str) -> Result<BTreeSet<String>, ConfigError> {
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
                    setting,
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
        let address = file_prefix(key, &context)?;
        if address.is_root() {
            let example = match &address.authority {
                Authority::Local => "`/home/me/vault`".to_owned(),
                Authority::Host(host) => format!("`file://{host}/share`"),
            };
            return Err(ConfigError::invalid(
                &context,
                format!("mount prefix must name a directory below the root, such as {example}"),
            ));
        }
        let prefix = address.key();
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
    mounts.sort_by(|a, b| longest_first(&a.prefix, &b.prefix));
    Ok(mounts)
}

/// Compiles `ignore_unmounted_file_urls` against the already compiled mounts.
///
/// A mount is tried before any exemption, so an exemption at or below a mount could never
/// apply and is rejected. One that contains a mount is fine: it covers the rest.
fn compile_exemptions(
    raw: &RawSettings,
    mounts: &[FileUrlMount],
) -> Result<Vec<String>, ConfigError> {
    let mut exemptions: Vec<String> = Vec::with_capacity(raw.ignore_unmounted_file_urls.len());
    for (index, entry) in raw.ignore_unmounted_file_urls.iter().enumerate() {
        let context = format!("settings.ignore_unmounted_file_urls[{index}]");
        let address = file_prefix(entry, &context)?;
        if address.is_root() && address.authority == Authority::Local {
            return Err(ConfigError::invalid(
                &context,
                format!(
                    "`{entry}` must name a directory below the root, or another host such as `file://host`"
                ),
            ));
        }
        let prefix = address.key();
        if exemptions.contains(&prefix) {
            return Err(ConfigError::invalid(
                &context,
                format!("`{entry}` duplicates the prefix `{prefix}` after normalization"),
            ));
        }
        if let Some(mount) = mounts
            .iter()
            .find(|mount| below(&prefix, &mount.prefix).is_some())
        {
            let mount = &mount.prefix;
            let reason = if *mount == prefix {
                "is also a `settings.file_url_roots` mount".to_owned()
            } else {
                format!("is unreachable below the `{mount}` mount in `settings.file_url_roots`")
            };
            return Err(ConfigError::invalid(
                &context,
                format!(
                    "`{entry}` {reason}; a mapped URL is always checked, so this entry could never apply"
                ),
            ));
        }
        exemptions.push(prefix);
    }
    exemptions.sort_by(|a, b| longest_first(a, b));
    Ok(exemptions)
}

/// Parses one `file:` URL prefix, reporting a malformed one at `context`.
fn file_prefix(raw: &str, context: &str) -> Result<FileAddress, ConfigError> {
    FileAddress::from_config(raw)
        .map_err(|err| ConfigError::invalid(context, format!("`{raw}` {err}")))
}

/// Orders prefixes so the most specific one is tried first.
fn longest_first(a: &str, b: &str) -> std::cmp::Ordering {
    b.len().cmp(&a.len()).then_with(|| a.cmp(b))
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
        // The names remedies never suggest are also ignored by default at the root.
        for dir in UNSUGGESTED_DIRS {
            assert!(settings.dir_prune_set.is_match(&path(dir)), "{dir}");
        }
        assert_eq!(settings.slugger, SluggerDialect::Gfm);
        assert_eq!(
            settings.duplicate_heading_slugs,
            DuplicateHeadingSlugs::Suffix
        );
        assert!(settings.admonition_tab_files.is_empty());
        assert!(settings.jsx_component_files.is_empty());
        assert!(
            settings
                .external_schemes
                .iter()
                .eq(DEFAULT_EXTERNAL_SCHEMES)
        );
        assert!(settings.reserved_heading_ids.is_empty());
        assert_eq!(settings.root_link_base, None);
        assert!(settings.generated_targets.is_empty());
        assert_eq!(settings.link_fallbacks, LinkFallbacks::default());
        assert_eq!(settings.file_url_roots, []);
        assert_eq!(settings.ignore_unmounted_file_urls, [""; 0]);
        assert_eq!(settings.baseline, None);
        assert!(settings.respect_gitignore);

        assert!(settings.is_included(&path("docs/guide.md")));
        assert!(!settings.is_included(&path("docs/guide.txt")));
        assert!(!settings.is_included(&path(".doclint/notes.md")));
        assert!(settings.dir_prune_set.is_match(&path(".doclint")));
        assert!(!settings.dir_prune_set.is_match(&path("docs")));

        // `node_modules` is ignored whole at any depth, but not a file of that name.
        for dir in ["node_modules", "packages/a/node_modules"] {
            assert!(settings.dir_prune_set.is_match(&path(dir)), "{dir}");
            assert!(!settings.is_included(&path(&format!("{dir}/pkg/README.md"))));
            assert!(!settings.ignore_set.is_match(&path(dir)), "{dir}");
        }
        assert!(settings.is_included(&path("docs/my_node_modules/a.md")));
        // Every other default covers the lint root only.
        for dir in ["build", "dist", "target"] {
            assert!(!settings.is_included(&path(&format!("{dir}/a.md"))));
            assert!(settings.is_included(&path(&format!("docs/{dir}/a.md"))));
        }

        // Obsidian's own folders are ignored whole; other dot directories are not.
        for dir in [".obsidian", ".trash"] {
            assert!(settings.dir_prune_set.is_match(&path(dir)), "{dir}");
            assert!(!settings.is_included(&path(&format!("{dir}/note.md"))));
            assert!(settings.is_included(&path(&format!("notes/{dir}/note.md"))));
        }
        assert!(!settings.dir_prune_set.is_match(&path(".github")));
        assert!(settings.is_included(&path(".github/README.md")));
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
        assert!(extended.dir_prune_set.is_match(&path("vendor")));
        assert!(!extended.dir_prune_set.is_match(&path("docs")));
        // The same globs tell what is ignored without `extend_ignore`.
        let own = Some(extended.own_prunes);
        assert!(!extended.dir_prune_set.is_match_among("vendor", own));
        assert!(extended.dir_prune_set.is_match_among("target", own));
        assert_eq!(
            extended.ignore_set.patterns()[extended.own_ignores..],
            ["vendor/**", "docs/*.tmp.md"]
        );

        let overridden =
            compile_for_test("[settings]\nignore = ['drafts/**']\nextend_ignore = ['**/tmp/**']")
                .expect("compile")
                .settings;
        assert_eq!(overridden.ignore_set.patterns(), ["drafts/**", "**/tmp/**"]);
        assert!(overridden.is_included(&path("target/doc/a.md")));
        assert!(overridden.is_included(&path(".trash/old.md")));
        assert!(!overridden.dir_prune_set.is_match(&path(".obsidian")));
        assert!(overridden.dir_prune_set.is_match(&path("docs/tmp")));

        let emptied = compile_for_test("[settings]\nignore = []\ninclude = []")
            .expect("compile")
            .settings;
        assert!(emptied.ignore_set.is_empty());
        assert!(emptied.include_set.is_empty());
        assert!(!emptied.is_included(&path("docs/guide.md")));

        let unfiltered = compile_for_test("[settings]\nrespect_gitignore = false")
            .expect("compile")
            .settings;
        assert!(!unfiltered.respect_gitignore);
        let err = compile_error("[settings]\nrespect_gitignore = 'yes'");
        assert!(err.contains("invalid type"), "{err}");
    }

    #[test]
    fn link_alternatives_reject_ambiguous_or_nonliteral_paths() {
        for (key, values) in [
            ("generated_targets", &["['/absolute/**']", "['[']"][..]),
            (
                "link_fallback_extensions",
                &[
                    "['md']",
                    "['.']",
                    "['.md.md']",
                    "['.a/b']",
                    "['.md', '.md']",
                ],
            ),
            (
                "link_index_files",
                &[
                    "['']",
                    "['.']",
                    "['..']",
                    "['../index.md']",
                    "['a\\index.md']",
                    "['*.md']",
                    "['C:index']",
                    "['index', 'index']",
                ],
            ),
            (
                "link_extension_aliases",
                &[
                    "{ html = ['.md'] }",
                    "{ '.html' = [] }",
                    "{ '.html' = ['.html'] }",
                    "{ '.html' = ['.md', '.md'] }",
                    "{ '.html' = ['../source'] }",
                ],
            ),
        ] {
            for value in values {
                let error = compile_error(&format!("[settings]\n{key} = {value}"));
                assert!(
                    error.contains(&format!("settings.{key}")),
                    "{value}: {error}"
                );
            }
        }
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
            ("reserved_heading_ids = ['']", "reserved_heading_ids"),
            (
                "root_link_base = '../outside'",
                "escapes the repository root",
            ),
            ("root_link_base = '/abs'", "must be relative"),
            ("slugger = 'github'", "gfm"),
            ("duplicate_heading_slugs = 'warn'", "suffix"),
            (
                "admonition_tab_files = ['[']",
                "settings.admonition_tab_files",
            ),
            (
                "jsx_component_files = ['/abs']",
                "settings.jsx_component_files",
            ),
            ("unknown_key = true", "unknown field"),
        ] {
            let err = compile_error(&format!("[settings]\n{toml}"));
            assert!(err.contains(needle), "`{toml}` → {err}");
        }
    }

    #[test]
    fn external_schemes_replace_the_defaults_and_extend_external_schemes_adds() {
        let schemes = |toml: &str| {
            let policy = compile_for_test(&format!("[settings]\n{toml}")).expect("compile");
            let schemes = policy.settings.external_schemes;
            schemes.into_iter().collect::<Vec<_>>().join(" ")
        };
        let defaults = DEFAULT_EXTERNAL_SCHEMES.join(" ");
        assert_eq!(schemes(""), defaults);
        assert_eq!(schemes("extend_external_schemes = []"), defaults);
        // Extending keeps every default; spellings and repeats normalize to one entry.
        assert_eq!(
            schemes("extend_external_schemes = ['app', 'UI://', 'App:', 'https']"),
            "app ftp http https mailto tel ui"
        );
        // An explicit list replaces the defaults, down to nothing.
        assert_eq!(schemes("external_schemes = ['obsidian']"), "obsidian");
        assert_eq!(schemes("external_schemes = []"), "");
        assert_eq!(
            schemes(
                "external_schemes = ['Obsidian:']\nextend_external_schemes = ['app', 'OBSIDIAN']"
            ),
            "app obsidian"
        );
        assert_eq!(
            schemes("external_schemes = []\nextend_external_schemes = ['app']"),
            "app"
        );

        for (toml, needle) in [
            (
                "external_schemes = ['not a scheme']",
                "settings.external_schemes: `not a scheme` is not a URL scheme",
            ),
            (
                "extend_external_schemes = ['app', '9p']",
                "settings.extend_external_schemes: `9p` is not a URL scheme",
            ),
            (
                "extend_external_schemes = ['']",
                "settings.extend_external_schemes: `` is not a URL scheme",
            ),
            ("extend_external_schemes = 'app'", "invalid type"),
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
    fn file_url_roots_accept_host_and_drive_prefixes_in_one_canonical_spelling() {
        let source = "[settings.file_url_roots]\n\
                      'file://WSL.localhost/Ubuntu/home/me/' = '.'\n\
                      'file://wsl$/Ubuntu/home/me' = '.'\n\
                      'file:///z:/Docs' = 'docs'\n\
                      'file://localhost/mnt/my%20vault' = '../vault'\n";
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
                // The host is lowercase and the drive letter uppercase; the path keeps its case.
                (
                    "file://wsl.localhost/Ubuntu/home/me",
                    &MountTarget::LintRoot
                ),
                ("file://wsl$/Ubuntu/home/me", &MountTarget::LintRoot),
                (
                    "/mnt/my vault",
                    &MountTarget::External("/work/vault".into())
                ),
                ("/Z:/Docs", &MountTarget::Repo(path("docs"))),
            ]
        );
    }

    #[test]
    fn file_url_roots_reject_malformed_root_only_and_duplicate_prefixes() {
        let at = |key: &str| format!("settings.file_url_roots.\"{key}\": ");
        for (entries, needle) in [
            ("'/' = 'docs'", at("/") + "mount prefix must name a directory below the root"),
            (
                "'file://server' = 'docs'",
                at("file://server") + "mount prefix must name a directory below the root, such as `file://server/share`",
            ),
            (
                "'/mnt/a' = 'x'\n'\\mnt\\a\\' = 'y'",
                "duplicates the mount prefix `/mnt/a`".to_owned(),
            ),
            (
                "'/z:/docs' = 'x'\n'file:///Z:/docs/' = 'y'",
                "duplicates the mount prefix `/Z:/docs`".to_owned(),
            ),
            (
                "'file://Server/share' = 'x'\n'file://server/share/' = 'y'",
                "duplicates the mount prefix `file://server/share`".to_owned(),
            ),
            ("'/mnt/a' = ' '", "must not be empty".to_owned()),
            // Every malformed key fails closed, named with its remedy.
            ("'mnt/a' = 'x'", at("mnt/a") + "`mnt/a` is relative"),
            (
                "'\\\\server\\share' = 'x'",
                "starts with two path separators, which is ambiguous; write `file://host/share` for a share on another host, or a path with one leading `/` for a local directory".to_owned(),
            ),
            ("'//server/share' = 'x'", "starts with two path separators".to_owned()),
            ("'file://user@server/share' = 'x'", "names the host `user@server`".to_owned()),
            ("'/mnt/../etc' = 'x'", "must not contain `.` or `..` segments".to_owned()),
            ("'file:///mnt/a%zz' = 'x'", "starts no two-digit escape".to_owned()),
            ("'smb://server/share' = 'x'", "uses the `smb:` scheme".to_owned()),
        ] {
            let err = compile_error(&format!("[settings.file_url_roots]\n{entries}"));
            assert!(err.contains(&needle), "`{entries}` → {err}");
        }
    }

    #[test]
    fn unmounted_file_url_exemptions_are_canonical_and_never_shadowed_by_a_mount() {
        let source = "[settings]\n\
                      ignore_unmounted_file_urls = ['file://Offline/', '/mnt/other', \
                      'file://wsl.localhost/Other', 'file://wsl.localhost', 'D:\\archive\\']\n\
                      [settings.file_url_roots]\n\
                      'file://wsl.localhost/Ubuntu/home/me' = '.'\n\
                      '/mnt/vault' = 'docs'\n";
        let settings = compile_for_test(source).expect("compile").settings;
        // Longest first. A whole host may be exempt even though one share of it is mounted.
        assert_eq!(
            settings.ignore_unmounted_file_urls,
            [
                "file://wsl.localhost/Other",
                "file://wsl.localhost",
                "file://offline",
                "/D:/archive",
                "/mnt/other",
            ]
        );

        let mounts = "[settings.file_url_roots]\n'/mnt/vault' = '.'\n'file://nas/share' = 'docs'\n";
        for (entries, needle) in [
            (
                "'/'",
                "[0]: `/` must name a directory below the root, or another host",
            ),
            (
                "'file:///'",
                "[0]: `file:///` must name a directory below the root",
            ),
            ("'/mnt/a', 'vault'", "[1]: `vault` is relative"),
            (
                "'//offline/share'",
                "[0]: `//offline/share` starts with two path separators",
            ),
            ("'file://offline:445'", "names the host `offline:445`"),
            (
                "'file://offline/a#b'",
                "must not carry a `?query` or `#fragment`",
            ),
            (
                "'file://Offline', 'file://offline/'",
                "[1]: `file://offline/` duplicates the prefix `file://offline` after normalization",
            ),
            (
                "'/mnt/vault/'",
                "[0]: `/mnt/vault/` is also a `settings.file_url_roots` mount; a mapped URL is always checked",
            ),
            (
                "'/mnt/vault/old'",
                "[0]: `/mnt/vault/old` is unreachable below the `/mnt/vault` mount in `settings.file_url_roots`",
            ),
            (
                "'file://NAS/share/old'",
                "is unreachable below the `file://nas/share` mount",
            ),
        ] {
            let err = compile_error(&format!(
                "[settings]\nignore_unmounted_file_urls = [{entries}]\n{mounts}"
            ));
            assert!(
                err.contains("settings.ignore_unmounted_file_urls["),
                "{err}"
            );
            assert!(err.contains(needle), "`{entries}` → {err}");
        }
        // A sibling of a mount and the mount's own host stay valid exemptions.
        compile_for_test(&format!(
            "[settings]\nignore_unmounted_file_urls = ['/mnt/vault2', '/mnt', 'file://nas']\n{mounts}"
        ))
        .expect("reachable exemptions");
    }
}
