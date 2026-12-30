//! Compiled `[[rules.*]]` custom rules: one typed struct per family, each owning its
//! header, document matcher, and precompiled regexes and globs.

use std::collections::BTreeSet;

use regex::{Regex, RegexSet};

#[cfg(any(feature = "native", test))]
use super::SemanticMode;
use super::facts::FactsRule;
use super::matchers::{DocMatcher, GlobList, compile_regex, require_non_blank};
use super::raw::{
    RawGenerated, RawPathRefs, RawPattern, RawRegistry, RawRule, RawRules, RawVocabulary,
};
use super::semantic::SemanticRule;
use super::{ConfigError, Severity};
use crate::diagnostic::RepoPath;
use crate::rules::CustomRuleId;
#[cfg(any(feature = "native", test))]
use crate::rules::RuleTier;

/// Header shared by every custom rule family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleHeader {
    /// Unique rule ID, disjoint from built-in codes.
    pub id: CustomRuleId,
    /// Severity of the rule's findings (default `error`).
    pub severity: Severity,
    /// Summary shown by `doclint rules` and `--explain`; never part of a finding.
    #[cfg(any(feature = "native", test))]
    pub description: Option<String>,
    /// Finding message override; `None` keeps the family's per-finding message. It is
    /// also the rule's summary when `description` is unset.
    pub message: Option<String>,
    /// Remedy override telling the author how to fix a finding.
    pub remedy: Option<String>,
}

impl RuleHeader {
    fn compile(raw: &impl RawRule, context: &str) -> Result<Self, ConfigError> {
        let id = CustomRuleId::parse(raw.id())
            .map_err(|err| ConfigError::invalid(format!("{context}.id"), err.to_string()))?;
        let texts = [
            ("description", raw.description()),
            ("message", raw.message()),
            ("remedy", raw.remedy()),
        ];
        for (key, text) in texts {
            if let Some(text) = text {
                require_non_blank(text, &format!("{context}.{key}"))?;
            }
        }
        Ok(Self {
            id,
            severity: raw.severity().unwrap_or(Severity::Error),
            #[cfg(any(feature = "native", test))]
            description: raw.description().map(str::to_owned),
            message: raw.message().map(str::to_owned),
            remedy: raw.remedy().map(str::to_owned),
        })
    }
}

/// Whether a pattern rule bans its regex, everywhere or in new text, or demands at least
/// one match per document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternExpectation {
    /// Every match is a finding.
    Forbid,
    /// Every sentence a match touches is a finding when it was added since `--diff-base`.
    ForbidInNewText,
    /// A document without any match is a finding.
    Require,
}

/// Which parts of a document a pattern rule searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternScope {
    /// The Markdown body.
    Body,
    /// The YAML text of the frontmatter, then the body, each on its own.
    FrontmatterAndBody,
}

/// `[[rules.pattern]]`: AST-aware regex ban or requirement.
#[derive(Debug, Clone)]
pub struct PatternRule {
    /// Shared rule header.
    pub header: RuleHeader,
    /// Documents the rule checks.
    pub docs: DocMatcher,
    /// Compiled search regex.
    pub regex: Regex,
    /// Ban or requirement.
    pub expectation: PatternExpectation,
    /// Searched parts of a document.
    pub scope: PatternScope,
    /// Skip fenced and indented code blocks.
    pub exclude_code_blocks: bool,
    /// Skip inline code spans.
    pub exclude_inline_code: bool,
    /// Skip link destinations and bare URLs.
    pub exclude_urls: bool,
}

impl PatternRule {
    fn compile(raw: &RawPattern, header: RuleHeader, context: &str) -> Result<Self, ConfigError> {
        Ok(Self {
            header,
            docs: DocMatcher::compile(raw.files.as_deref(), &raw.exclude, context)?,
            regex: compile_regex(&raw.pattern, &format!("{context}.pattern"))?,
            expectation: match (raw.require, raw.only_new_text) {
                (false, false) => PatternExpectation::Forbid,
                (false, true) => PatternExpectation::ForbidInNewText,
                (true, false) => PatternExpectation::Require,
                (true, true) => {
                    return Err(ConfigError::invalid(
                        format!("{context}.only_new_text"),
                        "cannot be combined with `require = true`, which asks for one match \
                         anywhere in the document",
                    ));
                }
            },
            scope: if raw.include_frontmatter {
                PatternScope::FrontmatterAndBody
            } else {
                PatternScope::Body
            },
            exclude_code_blocks: raw.exclude_code_blocks.unwrap_or(true),
            exclude_inline_code: raw.exclude_inline_code.unwrap_or(true),
            exclude_urls: raw.exclude_urls.unwrap_or(true),
        })
    }
}

/// One preferred term with the spellings to avoid, compiled into a single matcher.
#[derive(Debug, Clone)]
pub struct VocabEntry {
    /// Preferred spelling suggested in the remedy.
    pub prefer: String,
    /// Spellings to avoid.
    pub avoid: Vec<String>,
    /// Case-insensitive whole-term matcher over every `avoid` spelling, longest first.
    pub matcher: Regex,
}

impl VocabEntry {
    /// Validates and compiles one entry; glossary loaders reuse this for lazily read terms.
    pub fn compile(prefer: &str, avoid: &[String], context: &str) -> Result<Self, ConfigError> {
        require_non_blank(prefer, &format!("{context}.prefer"))?;
        if avoid.is_empty() {
            return Err(ConfigError::invalid(
                context,
                format!("`avoid` must list at least one spelling to replace with `{prefer}`"),
            ));
        }
        let mut terms: Vec<&str> = Vec::with_capacity(avoid.len());
        for term in avoid {
            require_non_blank(term, &format!("{context}.avoid"))?;
            if term == prefer {
                return Err(ConfigError::invalid(
                    context,
                    format!("`{term}` is both preferred and avoided"),
                ));
            }
            terms.push(term.trim());
        }
        terms.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let shared_start = terms.iter().all(|term| term.starts_with(is_word));
        let shared_end = terms.iter().all(|term| term.ends_with(is_word));
        let alternatives: Vec<String> = terms
            .iter()
            .map(|term| {
                let start = if !shared_start && term.starts_with(is_word) {
                    r"\b"
                } else {
                    ""
                };
                let end = if !shared_end && term.ends_with(is_word) {
                    r"\b"
                } else {
                    ""
                };
                format!("{start}{}{end}", regex::escape(term))
            })
            .collect();
        let prefix = if shared_start { r"\b" } else { "" };
        let suffix = if shared_end { r"\b" } else { "" };
        let pattern = format!("(?i){prefix}(?:{}){suffix}", alternatives.join("|"));
        Ok(Self {
            prefer: prefer.to_owned(),
            avoid: avoid.to_vec(),
            matcher: compile_regex(&pattern, context)?,
        })
    }
}

/// Compiled vocabulary entries with an optional [`RegexSet`] prefilter for single-pass
/// whole-body matching.
#[derive(Debug, Clone)]
pub struct VocabSet {
    /// Entries in declaration order.
    pub entries: Vec<VocabEntry>,
    /// Literal-only case-insensitive prefilter over each entry's `avoid` terms (without
    /// `\b`, so `regex` uses its fast multi-literal engine); `None` if size limits
    /// prevented building it. Exact word-boundary matching runs on each entry's `matcher`.
    prefilter: Option<RegexSet>,
}

impl VocabSet {
    /// Builds a [`VocabSet`] from compiled entries.
    pub fn new(entries: Vec<VocabEntry>) -> Self {
        let patterns = entries.iter().map(|entry| {
            let escaped: Vec<String> = entry
                .avoid
                .iter()
                .map(|term| regex::escape(term.trim()))
                .collect();
            format!("(?i)(?:{})", escaped.join("|"))
        });
        let prefilter = RegexSet::new(patterns).ok();
        Self { entries, prefilter }
    }

    /// Returns the combined [`RegexSet`] prefilter when available.
    pub fn prefilter(&self) -> Option<&RegexSet> {
        self.prefilter.as_ref()
    }
}

/// Where a vocabulary rule's terms come from.
#[derive(Debug, Clone)]
pub enum VocabularySource {
    /// Inline `terms`, compiled with the config.
    Inline(VocabSet),
    /// Markdown glossary (`**Term**: ... _Avoid_: ...`) read lazily when the rule runs.
    Glossary(RepoPath),
}

/// `[[rules.vocabulary]]`: controlled vocabulary.
#[derive(Debug, Clone)]
pub struct VocabularyRule {
    /// Shared rule header.
    pub header: RuleHeader,
    /// Documents the rule checks.
    pub docs: DocMatcher,
    /// Inline terms or a lazily read glossary.
    pub source: VocabularySource,
    /// Lowercase preferred or avoided terms that are not enforced.
    pub skip: BTreeSet<String>,
    /// Skip fenced and indented code blocks.
    pub exclude_code_blocks: bool,
    /// Skip inline code spans.
    pub exclude_inline_code: bool,
}

impl VocabularyRule {
    fn compile(
        raw: &RawVocabulary,
        header: RuleHeader,
        context: &str,
    ) -> Result<Self, ConfigError> {
        let source = match (raw.terms.as_slice(), raw.from_markdown.as_deref()) {
            ([], Some(glossary)) => VocabularySource::Glossary(repo_path(
                glossary,
                &format!("{context}.from_markdown"),
            )?),
            ([], None) => {
                return Err(ConfigError::invalid(
                    context,
                    "declare inline `terms` or a `from_markdown` glossary",
                ));
            }
            (_, Some(_)) => {
                return Err(ConfigError::invalid(
                    context,
                    "`terms` and `from_markdown` are mutually exclusive; split them into two rules",
                ));
            }
            (terms, None) => VocabularySource::Inline(VocabSet::new(
                terms
                    .iter()
                    .enumerate()
                    .map(|(index, term)| {
                        VocabEntry::compile(
                            &term.prefer,
                            &term.avoid,
                            &format!("{context}.terms[{index}]"),
                        )
                    })
                    .collect::<Result<_, _>>()?,
            )),
        };
        Ok(Self {
            header,
            docs: DocMatcher::compile(raw.files.as_deref(), &raw.exclude, context)?,
            source,
            skip: raw
                .skip
                .iter()
                .map(|term| {
                    require_non_blank(term, &format!("{context}.skip"))?;
                    Ok(term.trim().to_lowercase())
                })
                .collect::<Result<_, ConfigError>>()?,
            exclude_code_blocks: raw.exclude_code_blocks.unwrap_or(true),
            exclude_inline_code: raw.exclude_inline_code.unwrap_or(true),
        })
    }
}

/// One `prefix_roots` shorthand: paths starting with `prefix` resolve below `root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefixRoot {
    /// Shorthand prefix as written in documents.
    pub prefix: String,
    /// Repository directory the prefix expands to.
    pub root: RepoPath,
}

/// `[[rules.path_refs]]`: backticked repository paths must exist.
#[derive(Debug, Clone)]
pub struct PathRefsRule {
    /// Shared rule header.
    pub header: RuleHeader,
    /// Documents the rule checks.
    pub docs: DocMatcher,
    /// Monorepo shorthands, longest prefix first so the first match wins.
    pub prefix_roots: Vec<PrefixRoot>,
    /// Also check paths that name directories.
    pub check_dirs: bool,
    /// Also accept a path that exists relative to the directory of its document.
    pub doc_relative: bool,
    /// References that are not checked, matched as written.
    pub ignore_paths: GlobList,
    /// Fence info-string flags whose code blocks are scanned for paths too.
    pub fenced_flags: BTreeSet<String>,
    /// Also check the files that the words of an inline command name.
    pub inline_commands: bool,
}

impl PathRefsRule {
    fn compile(raw: &RawPathRefs, header: RuleHeader, context: &str) -> Result<Self, ConfigError> {
        let mut prefix_roots = Vec::with_capacity(raw.prefix_roots.len());
        for (prefix, root) in &raw.prefix_roots {
            let entry = format!("{context}.prefix_roots.\"{prefix}\"");
            require_non_blank(prefix, &entry)?;
            prefix_roots.push(PrefixRoot {
                prefix: prefix.clone(),
                root: repo_path(root, &entry)?,
            });
        }
        prefix_roots.sort_by(|a: &PrefixRoot, b| {
            b.prefix
                .len()
                .cmp(&a.prefix.len())
                .then_with(|| a.prefix.cmp(&b.prefix))
        });
        let mut fenced_flags = BTreeSet::new();
        for flag in &raw.fenced_flags {
            if flag.is_empty() || flag.contains(char::is_whitespace) {
                return Err(ConfigError::invalid(
                    format!("{context}.fenced_flags"),
                    format!("`{flag}` must be one info-string word without whitespace"),
                ));
            }
            fenced_flags.insert(flag.clone());
        }
        Ok(Self {
            header,
            docs: DocMatcher::compile(raw.files.as_deref(), &raw.exclude, context)?,
            prefix_roots,
            check_dirs: raw.check_dirs,
            doc_relative: raw.doc_relative,
            ignore_paths: GlobList::compile(&raw.ignore_paths, &format!("{context}.ignore_paths"))?,
            fenced_flags,
            inline_commands: raw.inline_commands,
        })
    }
}

/// Index documents of a registry rule.
#[derive(Debug, Clone)]
pub enum RegistryIndex {
    /// `index`: one document, whose source globs are relative to the lint root.
    One(RepoPath),
    /// `index_glob`: every matching document, each with source globs relative to its own
    /// directory.
    Each(GlobList),
}

/// What the source glob of a registry rule matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistrySource {
    /// `source_glob`: files.
    File {
        /// Compare file stems instead of link targets.
        match_by_stem: bool,
    },
    /// `source_dir_glob`: directories that hold at least one indexed file at any depth.
    Directory,
}

impl RegistrySource {
    /// Word for one source in messages.
    pub const fn noun(self) -> &'static str {
        match self {
            Self::File { .. } => "file",
            Self::Directory => "directory",
        }
    }

    /// Key that declares the glob.
    pub const fn key(self) -> &'static str {
        match self {
            Self::File { .. } => "source_glob",
            Self::Directory => "source_dir_glob",
        }
    }
}

/// `[[rules.registry]]`: parity between files or directories and the links of the index
/// document that must list them.
#[derive(Debug, Clone)]
pub struct RegistryRule {
    /// Shared rule header.
    pub header: RuleHeader,
    /// Markdown index documents that must each list every source of their own.
    pub index: RegistryIndex,
    /// Whether `sources` matches files or directories.
    pub source: RegistrySource,
    /// Sources an index must list, unless `exclude` matches them.
    pub sources: GlobList,
    /// Sources matching `sources` that no index need list, relative to the lint root.
    pub exclude: GlobList,
}

impl RegistryRule {
    fn compile(raw: &RawRegistry, header: RuleHeader, context: &str) -> Result<Self, ConfigError> {
        let index = match (&raw.index, &raw.index_glob) {
            (Some(index), None) => {
                RegistryIndex::One(repo_path(index, &format!("{context}.index"))?)
            }
            (None, Some(glob)) => RegistryIndex::Each(GlobList::compile(
                std::slice::from_ref(glob),
                &format!("{context}.index_glob"),
            )?),
            _ => {
                return Err(ConfigError::invalid(
                    context,
                    "set exactly one of `index` and `index_glob`",
                ));
            }
        };
        let (source, glob) = match (&raw.source_glob, &raw.source_dir_glob) {
            (Some(glob), None) => {
                let match_by_stem = raw.match_by_stem;
                (RegistrySource::File { match_by_stem }, glob.as_str())
            }
            // A directory path never ends in `/`, so the slash would match nothing.
            (None, Some(glob)) => (RegistrySource::Directory, glob.trim_end_matches('/')),
            _ => {
                return Err(ConfigError::invalid(
                    context,
                    "set exactly one of `source_glob` and `source_dir_glob`",
                ));
            }
        };
        let glob_key = format!("{context}.{}", source.key());
        if matches!(index, RegistryIndex::Each(_))
            && (glob.starts_with('/') || glob.split(['/', '{', ',', '}']).any(|part| part == ".."))
        {
            return Err(ConfigError::invalid(
                glob_key,
                format!(
                    "glob `{glob}` must stay below the directory of each index, \
                     which it is relative to under `index_glob`"
                ),
            ));
        }
        if source == RegistrySource::Directory && raw.match_by_stem {
            return Err(ConfigError::invalid(
                format!("{context}.match_by_stem"),
                "compares file stems, so it cannot be used with `source_dir_glob`",
            ));
        }
        let exclude = raw.exclude.iter().map(|glob| match source {
            RegistrySource::File { .. } => glob.as_str(),
            RegistrySource::Directory => glob.trim_end_matches('/'),
        });
        Ok(Self {
            header,
            index,
            source,
            sources: GlobList::compile(&[glob], &glob_key)?,
            exclude: GlobList::compile(
                &exclude.collect::<Vec<_>>(),
                &format!("{context}.exclude"),
            )?,
        })
    }

    /// Returns `true` when `path` is an index document of the rule.
    pub fn is_index(&self, path: &RepoPath) -> bool {
        match &self.index {
            RegistryIndex::One(index) => index == path,
            RegistryIndex::Each(globs) => globs.is_match(path),
        }
    }

    /// Returns `true` when the source glob, read from where `index` anchors it, matches
    /// `path`. `path` names a directory when the rule lists directories.
    pub fn matches_source(&self, index: &RepoPath, path: &RepoPath) -> bool {
        self.below_anchor(index, path)
            .is_some_and(|below| self.sources.is_match_str(below))
    }

    /// `path` relative to where `index` anchors the source glob; `None` outside it.
    fn below_anchor<'a>(&self, index: &RepoPath, path: &'a RepoPath) -> Option<&'a str> {
        match (&self.index, index.parent_str()) {
            (RegistryIndex::Each(_), Some(section)) => {
                path.as_str().strip_prefix(section)?.strip_prefix('/')
            }
            _ => Some(path.as_str()),
        }
    }

    /// Returns `false` when the source glob of `index` can match nothing below the
    /// directory `dir`, whose contents are not known. A segment with any glob syntax is
    /// taken to match.
    pub fn may_match_below(&self, index: &RepoPath, dir: &RepoPath) -> bool {
        let Some(dir) = self.below_anchor(index, dir) else {
            return false;
        };
        let reaches = |glob: &String| {
            let mut segments = glob.split('/');
            for name in dir.split('/') {
                match segments.next() {
                    // Either may span several directories.
                    Some(segment) if segment == "**" || segment.contains('{') => return true,
                    Some(segment) if segment.contains(['*', '?', '[', '\\']) => {}
                    Some(segment) if segment == name => {}
                    _ => return false,
                }
            }
            segments.next().is_some()
        };
        self.sources.patterns().iter().any(reaches)
    }

    /// Returns `true` when `index` must list `path`: the source glob matches, `exclude`
    /// does not, and `path` is neither the index nor a directory that contains it. The
    /// one predicate of what an index owes a link and of which changed path makes the
    /// rule check that index under `--diff-base`.
    pub fn is_source(&self, index: &RepoPath, path: &RepoPath) -> bool {
        let holds_index = index
            .as_str()
            .strip_prefix(path.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
        !holds_index && self.matches_source(index, path) && !self.exclude.is_match(path)
    }

    /// Source globs of `index` as messages show them: relative to the lint root.
    pub fn sources_from_root(&self, index: &RepoPath) -> String {
        let globs = self.sources.patterns().join(", ");
        match (&self.index, index.parent_str()) {
            (RegistryIndex::Each(_), Some(section)) => format!("{section}/{globs}"),
            _ => globs,
        }
    }

    #[cfg(any(feature = "native", test))]
    fn summary(&self) -> String {
        let sources = self.sources.patterns().join(", ");
        let sources = match self.source {
            RegistrySource::File { .. } => format!("`{sources}`"),
            RegistrySource::Directory => format!("directories `{sources}`"),
        };
        match &self.index {
            RegistryIndex::One(index) => {
                format!("Registry parity between `{index}` and {sources}")
            }
            RegistryIndex::Each(globs) => format!(
                "Registry parity between each `{}` and {sources} below its directory",
                globs.patterns().join(", ")
            ),
        }
    }
}

/// `[[rules.generated]]`: a marker-bounded generated section is present, non-empty, and complete.
#[derive(Debug, Clone)]
pub struct GeneratedRule {
    /// Shared rule header.
    pub header: RuleHeader,
    /// Documents that must contain the generated section.
    pub docs: DocMatcher,
    /// Line that opens the generated section.
    pub start_marker: String,
    /// Line that closes the generated section.
    pub end_marker: String,
    /// Files the section must link to, when completeness is checked.
    pub sources: Option<GlobList>,
}

impl GeneratedRule {
    fn compile(raw: &RawGenerated, header: RuleHeader, context: &str) -> Result<Self, ConfigError> {
        require_non_blank(&raw.start_marker, &format!("{context}.start_marker"))?;
        require_non_blank(&raw.end_marker, &format!("{context}.end_marker"))?;
        if raw.start_marker == raw.end_marker {
            return Err(ConfigError::invalid(
                context,
                "`start_marker` and `end_marker` must differ",
            ));
        }
        Ok(Self {
            header,
            docs: DocMatcher::compile(Some(&raw.files), &raw.exclude, context)?,
            start_marker: raw.start_marker.clone(),
            end_marker: raw.end_marker.clone(),
            sources: raw
                .source_glob
                .as_ref()
                .map(|glob| {
                    GlobList::compile(
                        std::slice::from_ref(glob),
                        &format!("{context}.source_glob"),
                    )
                })
                .transpose()?,
        })
    }
}

/// A compiled custom rule of any family.
#[derive(Debug, Clone)]
pub enum CustomRule {
    /// `[[rules.pattern]]`.
    Pattern(PatternRule),
    /// `[[rules.vocabulary]]`.
    Vocabulary(VocabularyRule),
    /// `[[rules.path_refs]]`.
    PathRefs(PathRefsRule),
    /// `[[rules.registry]]`.
    Registry(RegistryRule),
    /// `[[rules.generated]]`.
    Generated(GeneratedRule),
    /// `[[rules.facts]]`.
    Facts(FactsRule),
    /// `[[rules.semantic]]`.
    Semantic(SemanticRule),
}

impl CustomRule {
    /// Shared header of the rule.
    pub fn header(&self) -> &RuleHeader {
        match self {
            Self::Pattern(rule) => &rule.header,
            Self::Vocabulary(rule) => &rule.header,
            Self::PathRefs(rule) => &rule.header,
            Self::Registry(rule) => &rule.header,
            Self::Generated(rule) => &rule.header,
            Self::Facts(rule) => &rule.header,
            Self::Semantic(rule) => &rule.header,
        }
    }

    /// Engine tier the family executes in.
    #[cfg(any(feature = "native", test))]
    pub const fn tier(&self) -> RuleTier {
        match self {
            Self::Pattern(_) | Self::Vocabulary(_) => RuleTier::Tier1,
            Self::PathRefs(_) | Self::Registry(_) | Self::Generated(_) | Self::Facts(_) => {
                RuleTier::Tier2
            }
            Self::Semantic(_) => RuleTier::Tier3,
        }
    }

    /// Whether this is a pattern rule with `only_new_text`, which reports nothing without
    /// `--diff-base`.
    pub const fn checks_only_new_text(&self) -> bool {
        matches!(
            self,
            Self::Pattern(PatternRule {
                expectation: PatternExpectation::ForbidInNewText,
                ..
            })
        )
    }

    /// Returns `true` when the rule checks the document at `path`.
    pub fn applies_to(&self, path: &RepoPath) -> bool {
        match self {
            Self::Registry(rule) => rule.is_index(path),
            other => other.docs().is_none_or(|docs| docs.is_match(path)),
        }
    }

    /// Name of the family, as in the table `[[rules.<family>]]`.
    #[cfg(feature = "native")]
    pub const fn family(&self) -> &'static str {
        match self {
            Self::Pattern(_) => "pattern",
            Self::Vocabulary(_) => "vocabulary",
            Self::PathRefs(_) => "path_refs",
            Self::Registry(_) => "registry",
            Self::Generated(_) => "generated",
            Self::Facts(_) => "facts",
            Self::Semantic(_) => "semantic",
        }
    }

    /// Matcher of the documents the rule checks; `None` for a registry rule, which names
    /// its index instead.
    pub fn docs(&self) -> Option<&DocMatcher> {
        match self {
            Self::Pattern(rule) => Some(&rule.docs),
            Self::Vocabulary(rule) => Some(&rule.docs),
            Self::PathRefs(rule) => Some(&rule.docs),
            Self::Generated(rule) => Some(&rule.docs),
            Self::Facts(rule) => Some(&rule.docs),
            Self::Semantic(rule) => Some(&rule.docs),
            Self::Registry(_) => None,
        }
    }

    /// One-line summary: the configured `description`, else the configured `message`,
    /// else a description generated from the rule's own keys.
    #[cfg(any(feature = "native", test))]
    pub fn summary(&self) -> String {
        let header = self.header();
        if let Some(text) = header.description.as_ref().or(header.message.as_ref()) {
            return text.clone();
        }
        match self {
            Self::Pattern(rule) => match rule.expectation {
                PatternExpectation::Forbid => format!("Forbidden pattern `{}`", rule.regex),
                PatternExpectation::ForbidInNewText => {
                    format!("Forbidden pattern `{}` in new text", rule.regex)
                }
                PatternExpectation::Require => format!("Required pattern `{}`", rule.regex),
            },
            Self::Vocabulary(_) => "Controlled vocabulary".to_owned(),
            Self::PathRefs(_) => "Backticked repository paths must exist".to_owned(),
            Self::Registry(rule) => rule.summary(),
            Self::Generated(_) => {
                "Generated section is present, non-empty, and complete".to_owned()
            }
            Self::Facts(rule) => rule.summary(),
            Self::Semantic(rule) => format!("Semantic `{}` check", rule.context.mode()),
        }
    }

    /// Conditions beyond rule selection under which the rule runs, for rule summaries.
    /// `semantic_enabled` is `settings.semantic.enabled`.
    #[cfg(any(feature = "native", test))]
    pub(super) fn conditions(&self, semantic_enabled: bool) -> Vec<String> {
        let mut conditions = Vec::new();
        match self {
            Self::Semantic(rule) => {
                let needs_diff_base = rule.context.mode() == SemanticMode::Diff;
                let condition = match (semantic_enabled, needs_diff_base) {
                    #[cfg(not(feature = "semantic"))]
                    (true, true) => Some("requires a build with Tier 3 and --diff-base"),
                    #[cfg(not(feature = "semantic"))]
                    (true, false) => Some("requires a build with Tier 3"),
                    (false, true) => Some("requires --semantic and --diff-base"),
                    (false, false) => Some("requires --semantic"),
                    #[cfg(feature = "semantic")]
                    (true, true) => Some("requires --diff-base"),
                    #[cfg(feature = "semantic")]
                    (true, false) => None,
                };
                conditions.extend(condition.map(str::to_owned));
            }
            Self::Pattern(_) if self.checks_only_new_text() => {
                conditions.push("requires --diff-base".to_owned());
            }
            Self::Registry(rule) => {
                conditions.push(match &rule.index {
                    RegistryIndex::One(index) => format!("index: {index}"),
                    RegistryIndex::Each(globs) => {
                        format!("index_glob: {}", globs.patterns().join(", "))
                    }
                });
                if !rule.exclude.is_empty() {
                    let excluded = rule.exclude.patterns().join(", ");
                    conditions.push(format!("exclude: {excluded}"));
                }
            }
            _ => {}
        }
        conditions.extend(self.docs().and_then(DocMatcher::restriction));
        conditions
    }
}

/// Compiles every family in declaration order and enforces globally unique rule IDs.
pub(super) fn compile_rules(raw: &RawRules) -> Result<Vec<CustomRule>, ConfigError> {
    let mut rules = Vec::new();
    family(
        "pattern",
        &raw.pattern,
        &mut rules,
        |raw, header, context| PatternRule::compile(raw, header, context).map(CustomRule::Pattern),
    )?;
    family(
        "vocabulary",
        &raw.vocabulary,
        &mut rules,
        |raw, header, context| {
            VocabularyRule::compile(raw, header, context).map(CustomRule::Vocabulary)
        },
    )?;
    family(
        "path_refs",
        &raw.path_refs,
        &mut rules,
        |raw, header, context| {
            PathRefsRule::compile(raw, header, context).map(CustomRule::PathRefs)
        },
    )?;
    family(
        "registry",
        &raw.registry,
        &mut rules,
        |raw, header, context| {
            RegistryRule::compile(raw, header, context).map(CustomRule::Registry)
        },
    )?;
    family(
        "generated",
        &raw.generated,
        &mut rules,
        |raw, header, context| {
            GeneratedRule::compile(raw, header, context).map(CustomRule::Generated)
        },
    )?;
    family("facts", &raw.facts, &mut rules, |raw, header, context| {
        FactsRule::compile(raw, header, context).map(CustomRule::Facts)
    })?;
    family(
        "semantic",
        &raw.semantic,
        &mut rules,
        |raw, header, context| {
            SemanticRule::compile(raw, header, context).map(CustomRule::Semantic)
        },
    )?;
    Ok(rules)
}

fn family<R: RawRule>(
    name: &str,
    raws: &[R],
    rules: &mut Vec<CustomRule>,
    compile: impl Fn(&R, RuleHeader, &str) -> Result<CustomRule, ConfigError>,
) -> Result<(), ConfigError> {
    for (index, raw) in raws.iter().enumerate() {
        let header = RuleHeader::compile(raw, &format!("rules.{name}[{index}]"))?;
        let context = format!("rules.{name}[{index}] (`{}`)", header.id);
        if rules.iter().any(|rule| rule.header().id == header.id) {
            return Err(ConfigError::invalid(
                context,
                "duplicate rule ID; every custom rule needs a unique `id`",
            ));
        }
        rules.push(compile(raw, header, &context)?);
    }
    Ok(())
}

/// Parses a repository-relative path, reporting failures with config context.
fn repo_path(raw: &str, context: &str) -> Result<RepoPath, ConfigError> {
    RepoPath::parse(raw).map_err(|err| ConfigError::invalid(context, err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{compile_error, compile_for_test};

    fn path(raw: &str) -> RepoPath {
        RepoPath::parse(raw).expect("valid repo path")
    }

    fn only_rule(toml: &str) -> CustomRule {
        let mut rules = compile_for_test(toml).expect("compile").custom_rules;
        assert_eq!(rules.len(), 1);
        rules.remove(0)
    }

    #[test]
    fn pattern_rule_defaults_exclude_code_and_urls() {
        let CustomRule::Pattern(rule) =
            only_rule("[[rules.pattern]]\nid = 'no-todo'\npattern = 'TODO'")
        else {
            panic!("expected a pattern rule");
        };
        assert_eq!(rule.header.id.as_str(), "no-todo");
        assert_eq!(rule.header.severity, Severity::Error);
        assert_eq!(rule.expectation, PatternExpectation::Forbid);
        assert!(rule.exclude_code_blocks && rule.exclude_inline_code && rule.exclude_urls);
        assert_eq!(rule.scope, PatternScope::Body);
        assert!(rule.regex.is_match("a TODO here"));

        let custom = only_rule(
            "[[rules.pattern]]\nid = 'owner'\npattern = '^Owner:'\nrequire = true\nseverity = 'warning'\n\
             message = 'Docs name an owner'\nremedy = 'Add an Owner: line'\nfiles = ['docs/**']\n\
             exclude = ['docs/drafts/**']\nexclude_code_blocks = false\nexclude_inline_code = false\nexclude_urls = false\n\
             include_frontmatter = true",
        );
        assert!(custom.applies_to(&path("docs/a.md")));
        assert!(!custom.applies_to(&path("docs/drafts/a.md")));
        assert!(!custom.applies_to(&path("README.md")));
        assert_eq!(custom.summary(), "Docs name an owner");
        assert_eq!(custom.tier(), RuleTier::Tier1);
        assert_eq!(custom.header().description, None);
        let CustomRule::Pattern(rule) = custom else {
            panic!("expected a pattern rule");
        };
        assert_eq!(rule.header.severity, Severity::Warning);
        assert_eq!(rule.header.remedy.as_deref(), Some("Add an Owner: line"));
        assert_eq!(rule.expectation, PatternExpectation::Require);
        assert!(!rule.exclude_code_blocks && !rule.exclude_inline_code && !rule.exclude_urls);
        assert_eq!(rule.scope, PatternScope::FrontmatterAndBody);
    }

    #[test]
    fn a_pattern_rule_for_new_text_needs_a_diff_base() {
        let rule = only_rule(
            "[[rules.pattern]]\nid = 'strict'\npattern = 'must'\nonly_new_text = true\n\
             files = ['docs/**']",
        );
        assert!(rule.checks_only_new_text());
        assert_eq!(rule.summary(), "Forbidden pattern `must` in new text");
        assert_eq!(rule.conditions(false)[0], "requires --diff-base");

        let required = compile_error(
            "[[rules.pattern]]\nid = 'p'\npattern = 'x'\nrequire = true\nonly_new_text = true",
        );
        assert!(required.contains(
            "rules.pattern[0] (`p`).only_new_text: cannot be combined with `require = true`"
        ));
    }

    #[test]
    fn summary_prefers_description_then_message_then_the_family_default() {
        let rule = |header: &str| {
            only_rule(&format!(
                "[[rules.registry]]\nid = 'adr-index'\nindex = 'docs/adr/README.md'\n\
                 source_glob = 'docs/adr/*.md'\n{header}"
            ))
        };
        let generated = "Registry parity between `docs/adr/README.md` and `docs/adr/*.md`";
        assert_eq!(rule("").summary(), generated);
        assert_eq!(rule("message = 'Fixed text'").summary(), "Fixed text");

        // A description summarizes the rule without touching what its findings say.
        let described = rule("description = 'Every ADR is indexed'");
        assert_eq!(described.summary(), "Every ADR is indexed");
        assert_eq!(described.header().message, None);
        let both = rule("description = 'Every ADR is indexed'\nmessage = 'Fixed text'");
        assert_eq!(both.summary(), "Every ADR is indexed");
        assert_eq!(both.header().message.as_deref(), Some("Fixed text"));
    }

    #[test]
    fn vocabulary_rule_compiles_inline_terms_or_defers_a_glossary() {
        let CustomRule::Vocabulary(inline) = only_rule(
            "[[rules.vocabulary]]\nid = 'terms'\nskip = [' E-Mail ']\n\
             terms = [\
               { prefer = 'GitHub', avoid = ['Github', 'git hub'] },\
               { prefer = 'C++', avoid = ['cpp', 'c++'] },\
               { prefer = 'Handle', avoid = ['@foo', 'bar'] }\
             ]",
        ) else {
            panic!("expected a vocabulary rule");
        };
        assert!(inline.exclude_code_blocks && inline.exclude_inline_code);
        assert!(inline.skip.contains("e-mail"));
        let VocabularySource::Inline(vocab) = &inline.source else {
            panic!("expected inline terms");
        };
        assert!(vocab.prefilter().is_some());
        let github = &vocab.entries[0].matcher;
        assert_eq!(
            github.find("use git hub or github").map(|m| m.as_str()),
            Some("git hub")
        );
        assert!(!github.is_match("githubber"));
        // Mixed word/non-word end boundary (`c++` vs `cpp`) and start boundary (`@foo` vs `bar`).
        assert!(vocab.entries[1].matcher.is_match("write CPP code"));
        assert!(vocab.entries[1].matcher.is_match("use C++ today"));
        assert!(!vocab.entries[1].matcher.is_match("cpp2 or xC++"));
        assert!(vocab.entries[2].matcher.is_match("ping @foo or bar"));
        assert!(!vocab.entries[2].matcher.is_match("xbar or bar2"));

        let CustomRule::Vocabulary(lazy) = only_rule(
            "[[rules.vocabulary]]\nid = 'glossary'\nfrom_markdown = './docs/GLOSSARY.md'",
        ) else {
            panic!("expected a vocabulary rule");
        };
        assert!(
            matches!(&lazy.source, VocabularySource::Glossary(doc) if doc.as_str() == "docs/GLOSSARY.md")
        );
    }

    #[test]
    fn path_refs_registry_and_generated_rules_compile_their_matchers() {
        let CustomRule::PathRefs(refs) = only_rule(
            "[[rules.path_refs]]\nid = 'paths'\ncheck_dirs = true\nfenced_flags = ['tree']\n\
             doc_relative = true\ninline_commands = true\nignore_paths = ['./ops/**']\n\
             [rules.path_refs.prefix_roots]\n'@app/' = 'packages/app/src'\n'@app/ui/' = './packages/ui/'",
        ) else {
            panic!("expected a path_refs rule");
        };
        assert!(refs.check_dirs && refs.fenced_flags.contains("tree"));
        assert!(refs.inline_commands);
        assert!(refs.doc_relative && refs.ignore_paths.is_match_str("ops/run.json"));
        let roots: Vec<(&str, &str)> = refs
            .prefix_roots
            .iter()
            .map(|root| (root.prefix.as_str(), root.root.as_str()))
            .collect();
        assert_eq!(
            roots,
            [("@app/ui/", "packages/ui"), ("@app/", "packages/app/src")]
        );

        let registry = only_rule(
            "[[rules.registry]]\nid = 'adr-index'\nindex = 'docs/adr/README.md'\nsource_glob = 'docs/adr/*.md'\n\
             exclude = ['./docs/adr/0000-*.md']\nmatch_by_stem = true",
        );
        assert!(registry.applies_to(&path("docs/adr/README.md")));
        assert!(!registry.applies_to(&path("docs/adr/0001.md")));
        assert_eq!(registry.tier(), RuleTier::Tier2);
        let CustomRule::Registry(rule) = registry else {
            panic!("expected a registry rule");
        };
        assert!(
            rule.source
                == (RegistrySource::File {
                    match_by_stem: true
                })
                && rule.sources.is_match(&path("docs/adr/0001.md"))
        );
        // A source is what the glob matches minus the exclusions.
        let index = path("docs/adr/README.md");
        assert!(rule.is_source(&index, &path("docs/adr/0001.md")));
        assert!(!rule.is_source(&index, &path("docs/adr/0000-template.md")));
        assert!(!rule.is_source(&index, &path("docs/guide.md")));

        let CustomRule::Generated(generated) = only_rule(
            "[[rules.generated]]\nid = 'toc'\nfiles = ['README.md']\nstart_marker = '<!-- toc:start -->'\n\
             end_marker = '<!-- toc:end -->'\nsource_glob = 'docs/**/*.md'",
        ) else {
            panic!("expected a generated rule");
        };
        assert!(generated.docs.is_match(&path("README.md")));
        assert!(
            generated
                .sources
                .is_some_and(|sources| sources.is_match(&path("docs/a/b.md")))
        );
    }

    #[test]
    fn invalid_custom_rules_fail_with_family_index_and_id() {
        for (toml, needle) in [
            (
                "[[rules.pattern]]\nid = 'STR001'\npattern = 'x'",
                "rules.pattern[0].id: custom rule ID `STR001` conflicts",
            ),
            ("[[rules.pattern]]\nid = 'ALL'\npattern = 'x'", "reserved"),
            (
                "[[rules.pattern]]\nid = 'p'\npattern = '('",
                "rules.pattern[0] (`p`).pattern: invalid regex",
            ),
            (
                "[[rules.pattern]]\nid = 'p'\npattern = 'x'\nfiles = []",
                "(`p`).files: must list at least one glob",
            ),
            (
                "[[rules.pattern]]\nid = 'p'\npattern = 'x'\nmessage = ''",
                "rules.pattern[0].message",
            ),
            (
                "[[rules.pattern]]\nid = 'p'\npattern = 'x'\ndescription = ' '",
                "rules.pattern[0].description: must not be empty",
            ),
            (
                "[[rules.pattern]]\nid = 'p'\npattern = 'x'\nseverity = 'fatal'",
                "expected `error` or `warning`",
            ),
            (
                "[[rules.pattern]]\nid = 'p'\npattern = 'x'\nexclude_links = true",
                "unknown field `exclude_links`",
            ),
            (
                "[[rules.pattern]]\nid = 'dup'\npattern = 'x'\n[[rules.path_refs]]\nid = 'dup'",
                "rules.path_refs[0] (`dup`): duplicate rule ID",
            ),
            (
                "[[rules.vocabulary]]\nid = 'v'",
                "declare inline `terms` or a `from_markdown` glossary",
            ),
            (
                "[[rules.vocabulary]]\nid = 'v'\nfrom_markdown = 'g.md'\nterms = [{ prefer = 'a', avoid = ['b'] }]",
                "mutually exclusive",
            ),
            (
                "[[rules.vocabulary]]\nid = 'v'\nterms = [{ prefer = 'a', avoid = [] }]",
                "terms[0]: `avoid` must list",
            ),
            (
                "[[rules.vocabulary]]\nid = 'v'\nterms = [{ prefer = 'a', avoid = ['a'] }]",
                "both preferred and avoided",
            ),
            (
                "[[rules.vocabulary]]\nid = 'v'\nfrom_markdown = '../g.md'",
                "escapes the repository root",
            ),
            (
                "[[rules.path_refs]]\nid = 'r'\n[rules.path_refs.prefix_roots]\n'@x/' = '../outside'",
                "prefix_roots.\"@x/\": repository path `../outside` escapes",
            ),
            (
                "[[rules.path_refs]]\nid = 'r'\nfenced_flags = ['two words']",
                "fenced_flags",
            ),
            (
                "[[rules.registry]]\nid = 'r'\nindex = '/abs.md'\nsource_glob = '*.md'",
                "(`r`).index",
            ),
            (
                "[[rules.registry]]\nid = 'r'\nindex = 'i.md'\nsource_glob = ''",
                "(`r`).source_glob",
            ),
            (
                "[[rules.registry]]\nid = 'r'\nindex = 'i.md'\nsource_glob = '*.md'\nfiles = ['a']",
                "unknown field `files`",
            ),
            (
                "[[rules.registry]]\nid = 'r'\nindex = 'i.md'\nsource_glob = '*.md'\nexclude = ['a/[b.md']",
                "(`r`).exclude: invalid glob",
            ),
            (
                "[[rules.registry]]\nid = 'r'\nsource_glob = '*.md'",
                "set exactly one of `index` and `index_glob`",
            ),
            (
                "[[rules.registry]]\nid = 'r'\nindex = 'i.md'\nindex_glob = '*.md'\nsource_glob = '*.md'",
                "set exactly one of `index` and `index_glob`",
            ),
            (
                "[[rules.registry]]\nid = 'r'\nindex = 'i.md'",
                "set exactly one of `source_glob` and `source_dir_glob`",
            ),
            (
                "[[rules.registry]]\nid = 'r'\nindex = 'i.md'\nsource_glob = '*.md'\nsource_dir_glob = '*'",
                "set exactly one of `source_glob` and `source_dir_glob`",
            ),
            (
                "[[rules.registry]]\nid = 'r'\nindex_glob = '**/i.md'\nsource_glob = '{*.md,../*.md}'",
                "(`r`).source_glob: glob `{*.md,../*.md}` must stay below the directory",
            ),
            (
                "[[rules.registry]]\nid = 'r'\nindex_glob = '**/i.md'\nsource_dir_glob = 'a/../*'",
                "(`r`).source_dir_glob: glob `a/../*` must stay below the directory",
            ),
            (
                "[[rules.registry]]\nid = 'r'\nindex = 'i.md'\nsource_dir_glob = '*'\nmatch_by_stem = true",
                "(`r`).match_by_stem: compares file stems",
            ),
            (
                "[[rules.generated]]\nid = 'g'\nfiles = ['a.md']\nstart_marker = '<!-- g -->'\nend_marker = '<!-- g -->'",
                "`start_marker` and `end_marker` must differ",
            ),
            (
                "[[rules.generated]]\nid = 'g'\nstart_marker = 'a'\nend_marker = 'b'",
                "missing field `files`",
            ),
        ] {
            let err = compile_error(toml);
            assert!(err.contains(needle), "`{toml}` → {err}");
        }
    }
}
