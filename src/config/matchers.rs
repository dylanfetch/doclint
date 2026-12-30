//! Glob and regex matchers compiled once at the config boundary.

#[cfg(any(feature = "native", test))]
use std::collections::BTreeSet;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use regex::Regex;

use super::ConfigError;
use crate::diagnostic::RepoPath;

/// Repository-relative glob patterns compiled into one [`GlobSet`].
///
/// `*` and `?` never cross `/`; `**` matches any number of directories.
#[derive(Debug, Clone)]
pub struct GlobList {
    patterns: Vec<String>,
    set: GlobSet,
}

impl GlobList {
    /// Compiles `patterns`, rejecting empty, absolute, and malformed globs.
    pub(crate) fn compile<S: AsRef<str>>(
        patterns: &[S],
        context: &str,
    ) -> Result<Self, ConfigError> {
        let mut builder = GlobSetBuilder::new();
        let mut normalized = Vec::with_capacity(patterns.len());
        for raw in patterns {
            let pattern = raw.as_ref().trim_start_matches("./");
            if pattern.is_empty() || pattern.starts_with('/') {
                return Err(ConfigError::invalid(
                    context,
                    format!(
                        "glob `{}` must be a non-empty path relative to the lint root",
                        raw.as_ref()
                    ),
                ));
            }
            let glob = GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .map_err(|err| ConfigError::invalid(context, format!("invalid glob: {err}")))?;
            builder.add(glob);
            normalized.push(pattern.to_owned());
        }
        let set = builder
            .build()
            .map_err(|err| ConfigError::invalid(context, format!("invalid glob set: {err}")))?;
        Ok(Self {
            patterns: normalized,
            set,
        })
    }

    /// Compiles `patterns` and rejects an empty list, which could never match.
    pub(crate) fn compile_non_empty<S: AsRef<str>>(
        patterns: &[S],
        context: &str,
    ) -> Result<Self, ConfigError> {
        if patterns.is_empty() {
            return Err(ConfigError::invalid(context, "must list at least one glob"));
        }
        Self::compile(patterns, context)
    }

    /// Returns `true` when any pattern matches `path`.
    pub fn is_match(&self, path: &RepoPath) -> bool {
        self.is_match_str(path.as_str())
    }

    /// Returns `true` when any pattern matches a normalized repository-relative path slice.
    pub(crate) fn is_match_str(&self, path: &str) -> bool {
        self.set.is_match(path)
    }

    /// Returns `true` when one of the first `count` patterns matches `path`; `None` asks
    /// for any pattern, which is faster.
    #[cfg(any(feature = "native", test))]
    pub(crate) fn is_match_among(&self, path: &str, count: Option<usize>) -> bool {
        match count {
            None => self.is_match_str(path),
            Some(count) => self.set.matches(path).iter().any(|&found| found < count),
        }
    }

    /// Returns `false` when no pattern can match anything below the directory `dir`, a
    /// normalized path whose contents are not known. In doubt it returns `true`.
    pub(crate) fn may_match_below(&self, dir: &str) -> bool {
        let reaches = |glob: &String| {
            let mut segments = glob.split('/');
            for name in dir.split('/') {
                match segments.next() {
                    // Each may span several directories: a character class can hold a `/`,
                    // and the matcher reads `\` as one on Windows.
                    Some(segment) if segment == "**" || segment.contains(['{', '[', '\\']) => {
                        return true;
                    }
                    Some(segment) if segment.contains(['*', '?']) => {}
                    Some(segment) if segment == name => {}
                    _ => return false,
                }
            }
            segments.next().is_some()
        };
        self.patterns.iter().any(reaches)
    }

    /// Positions of the patterns that match `path`, a normalized path or a spelling of one.
    #[cfg(feature = "native")]
    pub(crate) fn matches_str(&self, path: &str) -> Vec<usize> {
        self.set.matches(path)
    }

    /// Patterns that match none of `paths`, in declaration order.
    #[cfg(any(feature = "native", test))]
    pub fn unmatched<'p>(&self, paths: impl IntoIterator<Item = &'p RepoPath>) -> Vec<&str> {
        self.unmatched_from(0, paths)
    }

    /// [`GlobList::unmatched`] for the patterns from position `first` on.
    #[cfg(any(feature = "native", test))]
    pub fn unmatched_from<'p>(
        &self,
        first: usize,
        paths: impl IntoIterator<Item = &'p RepoPath>,
    ) -> Vec<&str> {
        let mut matched = BTreeSet::new();
        for path in paths {
            matched.extend(self.set.matches(path.as_str()));
        }
        let patterns = self.patterns.iter().enumerate();
        patterns
            .skip(first)
            .filter(|(position, _)| !matched.contains(position))
            .map(|(_, pattern)| pattern.as_str())
            .collect()
    }

    /// Normalized source patterns in declaration order.
    pub fn patterns(&self) -> &[String] {
        &self.patterns
    }

    /// Returns `true` when the list holds no patterns and therefore matches nothing.
    #[cfg(any(feature = "native", test))]
    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }
}

/// Document matcher of a kind or custom rule: an optional `files` allow-list minus `exclude`.
#[derive(Debug, Clone)]
pub struct DocMatcher {
    files: Option<GlobList>,
    exclude: GlobList,
}

impl DocMatcher {
    /// Compiles the matcher; an unset `files` matches every linted document.
    pub(crate) fn compile(
        files: Option<&[String]>,
        exclude: &[String],
        context: &str,
    ) -> Result<Self, ConfigError> {
        let files = files
            .map(|globs| GlobList::compile_non_empty(globs, &format!("{context}.files")))
            .transpose()?;
        let exclude = GlobList::compile(exclude, &format!("{context}.exclude"))?;
        Ok(Self { files, exclude })
    }

    /// Returns `true` when the document at `path` is matched and not excluded.
    pub fn is_match(&self, path: &RepoPath) -> bool {
        self.files.as_ref().is_none_or(|files| files.is_match(path)) && !self.exclude.is_match(path)
    }

    /// Globs of `files`; empty when it is unset.
    #[cfg(feature = "native")]
    pub fn files(&self) -> &[String] {
        self.files.as_ref().map_or(&[], GlobList::patterns)
    }

    /// Globs of `files` that match none of `paths`; `exclude` plays no part.
    #[cfg(any(feature = "native", test))]
    pub fn unmatched_files<'p>(&self, paths: impl IntoIterator<Item = &'p RepoPath>) -> Vec<&str> {
        self.files
            .as_ref()
            .map_or_else(Vec::new, |files| files.unmatched(paths))
    }

    /// Describes the restriction for rule summaries, or `None` when every document matches.
    #[cfg(any(feature = "native", test))]
    pub fn restriction(&self) -> Option<String> {
        let files = self
            .files
            .as_ref()
            .map(|files| format!("files: {}", files.patterns().join(", ")));
        let exclude = (!self.exclude.is_empty())
            .then(|| format!("exclude: {}", self.exclude.patterns().join(", ")));
        match (files, exclude) {
            (None, None) => None,
            (Some(only), None) | (None, Some(only)) => Some(only),
            (Some(files), Some(exclude)) => Some(format!("{files}; {exclude}")),
        }
    }
}

/// Regex that only ever matches a whole string (`\A(?:pattern)\z`).
#[derive(Debug, Clone)]
pub struct FullMatchRegex {
    source: String,
    regex: Regex,
}

impl FullMatchRegex {
    /// Compiles `pattern` so that it must match the entire input.
    pub(crate) fn compile(pattern: &str, context: &str) -> Result<Self, ConfigError> {
        // Compile the bare pattern first so syntax errors point at the user's own text.
        compile_regex(pattern, context)?;
        let regex = match compile_regex(&format!(r"\A(?:{pattern})\z"), context) {
            // A trailing extended-mode comment can swallow the closing group.
            // Only add a line break on failure, since it is literal outside (?x).
            Err(_) if pattern.contains('#') => {
                compile_regex(&format!("\\A(?:{pattern}\n)\\z"), context)?
            }
            result => result?,
        };
        Ok(Self {
            source: pattern.to_owned(),
            regex,
        })
    }

    /// Returns `true` when the whole of `value` matches the pattern.
    pub fn is_match(&self, value: &str) -> bool {
        self.regex.is_match(value)
    }

    /// Pattern as written in `doclint.toml`.
    pub fn source(&self) -> &str {
        &self.source
    }
}

/// Compiles a search regex, reporting the parser's message with config context.
pub(crate) fn compile_regex(pattern: &str, context: &str) -> Result<Regex, ConfigError> {
    Regex::new(pattern)
        .map_err(|err| ConfigError::invalid(context, format!("invalid regex: {err}")))
}

/// Rejects blank strings in config values that must name something.
pub(crate) fn require_non_blank(value: &str, context: &str) -> Result<(), ConfigError> {
    if value.trim().is_empty() {
        return Err(ConfigError::invalid(context, "must not be empty"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(raw: &str) -> RepoPath {
        RepoPath::parse(raw).expect("valid repo path")
    }

    #[test]
    fn globs_keep_separators_literal_and_reject_unusable_patterns() {
        let globs = GlobList::compile(&["./docs/*.md", "**/notes/**"], "ctx").expect("compile");
        assert_eq!(globs.patterns(), ["docs/*.md", "**/notes/**"]);
        assert!(globs.is_match(&path("docs/a.md")));
        assert!(!globs.is_match(&path("docs/sub/a.md")));
        assert!(globs.is_match(&path("notes/x/y.md")));

        for bad in ["", "/abs/*.md", "docs/[a.md"] {
            assert!(GlobList::compile(&[bad], "ctx").is_err(), "`{bad}`");
        }
        assert!(GlobList::compile_non_empty::<&str>(&[], "ctx").is_err());
    }

    #[test]
    fn no_glob_matches_below_a_directory_it_rules_out() {
        let names = ["a", "b", "ab", "docs"];
        let mut paths: Vec<String> = names.map(str::to_owned).to_vec();
        let mut level = paths.clone();
        for _ in 0..3 {
            let deeper = level.iter().flat_map(|dir| {
                let below = names.iter();
                below.map(move |name| format!("{dir}/{name}"))
            });
            level = deeper.collect();
            paths.extend(level.iter().cloned());
        }
        // The class `[!x]` also matches a `/`, and so may braces.
        let segments = [
            "a", "docs", "*", "?", "**", "a*", "\\a", "a[!x]b", "[!/]ocs", "{a,b/ab}", "[ab]",
        ];
        let mut globs: Vec<String> = segments.map(str::to_owned).to_vec();
        let mut shorter = globs.clone();
        for _ in 0..2 {
            let longer = shorter.iter().flat_map(|glob| {
                let next = segments.iter();
                next.map(move |segment| format!("{glob}/{segment}"))
            });
            shorter = longer.collect();
            globs.extend(shorter.iter().cloned());
        }
        for glob in globs {
            let list = GlobList::compile(&[&glob], "ctx").expect("compile");
            for path in paths.iter().filter(|path| list.is_match_str(path)) {
                for (end, _) in path.match_indices('/') {
                    let dir = &path[..end];
                    assert!(list.may_match_below(dir), "`{glob}` {dir} {path}");
                }
            }
        }

        let rules_out = |glob: &str, dir: &str| {
            let list = GlobList::compile(&[glob], "ctx").expect("compile");
            !list.may_match_below(dir)
        };
        for (glob, dir) in [
            ("*.md", "docs"),
            ("docs/*.md", "data"),
            ("docs/*.md", "docs/a"),
            ("docs/**", "data/docs"),
            ("pkg/*/README.md", "pkg/a/src"),
        ] {
            assert!(rules_out(glob, dir), "`{glob}` {dir}");
        }
        assert!(!rules_out("[!/]ocs/reference/*.md", "docs/reference"));
        // Windows matches `docs/a.md` with this glob, so no platform may rule out `docs`.
        assert!(!rules_out(r"docs\*.md", "docs"));
        assert!(!rules_out(r"pkg/docs\*.md", "pkg/docs"));
        assert!(GlobList::compile::<&str>(&[], "ctx").is_ok_and(|none| !none.may_match_below("a")));
    }

    #[test]
    fn every_glob_is_matched_on_its_own() {
        let files = ["docs/*.md", "doc/*.md", "**/a.md"].map(str::to_owned);
        let docs = DocMatcher::compile(Some(&files), &["**".to_owned()], "rule").expect("compile");
        // One path may match several globs, and `exclude` does not count.
        assert_eq!(docs.unmatched_files(&[path("docs/a.md")]), ["doc/*.md"]);
        assert_eq!(docs.unmatched_files(&[]), files);
        let all = DocMatcher::compile(None, &[], "rule").expect("compile");
        assert_eq!(all.unmatched_files(&[]), [] as [&str; 0]);
    }

    #[test]
    fn doc_matcher_applies_allow_list_then_exclusions() {
        let all = DocMatcher::compile(None, &[], "rule").expect("compile");
        assert!(all.is_match(&path("any/doc.md")));
        assert_eq!(all.restriction(), None);

        let files = ["docs/**".to_owned()];
        let exclude = ["docs/drafts/**".to_owned()];
        let scoped = DocMatcher::compile(Some(&files), &exclude, "rule").expect("compile");
        assert!(scoped.is_match(&path("docs/guide.md")));
        assert!(!scoped.is_match(&path("docs/drafts/wip.md")));
        assert!(!scoped.is_match(&path("README.md")));
        assert_eq!(
            scoped.restriction().as_deref(),
            Some("files: docs/**; exclude: docs/drafts/**")
        );
        assert!(DocMatcher::compile(Some(&[]), &[], "rule").is_err());
    }

    #[test]
    fn whole_value_patterns_preserve_comments_and_literal_hashes() {
        let commented = FullMatchRegex::compile("(?x) [a-z]+ # slug", "ctx").expect("compile");
        assert!(commented.is_match("guide"));
        assert!(!commented.is_match("guide!"));
        assert!(!commented.is_match("guide\n"));
        let literal = FullMatchRegex::compile("part#1", "ctx").expect("compile");
        assert!(literal.is_match("part#1"));
        assert!(!literal.is_match("part"));
    }

    #[test]
    fn full_match_regex_anchors_every_alternative() {
        let regex = FullMatchRegex::compile("draft|final", "ctx").expect("compile");
        assert_eq!(regex.source(), "draft|final");
        assert!(regex.is_match("draft"));
        assert!(regex.is_match("final"));
        for partial in ["drafts", "prefinal", "draft\n", "a draft"] {
            assert!(!regex.is_match(partial), "`{partial}` must not match");
        }
        let err = FullMatchRegex::compile("(", "kinds[0].frontmatter.filename_pattern")
            .expect_err("invalid regex");
        assert!(
            err.to_string()
                .contains("kinds[0].frontmatter.filename_pattern")
        );
    }
}
