//! Link rules `LNK001`–`LNK006`.
//!
//! Every check dispatches on the stored [`LinkOccurrence`] outcome: nothing here splits,
//! decodes, or resolves a destination again.

#[cfg(feature = "native")]
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt::Write as _;
#[cfg(feature = "native")]
use std::fs;
#[cfg(feature = "native")]
use std::path::Path;

use super::{BuiltinRule, DocContext, MAX_SUGGESTIONS, code_list, nearest, similar};
use crate::diagnostic::{Finding, FindingIdentity, RepoPath, split_name};
#[cfg(feature = "native")]
use crate::git::{GitContext, GitError, IgnoreQuery, IgnoreStatus, is_absent};
use crate::link_url::{encode_path, encode_suffix};
use crate::markdown::{Heading, WikilinkFragment};
use crate::workspace::{
    FileLocation, FileUrl, InvalidTarget, LinkBase, LinkOccurrence, LinkOutcome, Listing,
    LoadedDoc, OccurrenceKind, PathIndex, RepoTarget, WorkspaceError,
};

/// Git supplies optional context for a remedy, never permission to drop a finding.
pub(super) enum IgnoreEvidence {
    #[cfg(feature = "native")]
    NotNeeded,
    OutsideWorkTree,
    #[cfg(feature = "native")]
    Classified(BTreeMap<IgnoreQuery, IgnoreStatus>),
    #[cfg(feature = "native")]
    Unavailable(GitError),
}

impl IgnoreEvidence {
    #[cfg(not(feature = "native"))]
    pub(super) fn gather(_: &PathIndex, _: &[DocContext<'_>]) -> Self {
        Self::OutsideWorkTree
    }

    #[cfg(not(feature = "native"))]
    fn ignored(&self, _: &RepoPath, _: bool) -> bool {
        match self {
            Self::OutsideWorkTree => false,
        }
    }

    #[cfg(feature = "native")]
    pub(super) fn gather(index: &PathIndex, targets: &[DocContext<'_>]) -> Self {
        let Some(root) = index.disk_root() else {
            return Self::OutsideWorkTree;
        };
        let mut queries = BTreeSet::new();
        for ctx in targets
            .iter()
            .filter(|ctx| ctx.applies(BuiltinRule::Lnk001))
        {
            for link in &ctx.doc.links {
                if let Some((RepoTarget::Missing(path), trailing_slash)) =
                    link.outcome.repo_target()
                {
                    queries.insert(IgnoreQuery::path(path.clone()));
                    if trailing_slash {
                        queries.insert(IgnoreQuery::dir(path.clone()));
                    }
                }
            }
        }
        if queries.is_empty() {
            return Self::NotNeeded;
        }
        match GitContext::discover(root) {
            Ok(Some(git)) => match git.check_ignore_queries(&Vec::from_iter(queries)) {
                Ok(statuses) => Self::Classified(statuses),
                Err(err) => Self::Unavailable(err),
            },
            Ok(None) => Self::OutsideWorkTree,
            Err(err) => Self::Unavailable(err),
        }
    }

    #[cfg(feature = "native")]
    fn status(&self, query: &IgnoreQuery) -> Result<Option<IgnoreStatus>, &GitError> {
        match self {
            Self::NotNeeded | Self::OutsideWorkTree => Ok(None),
            Self::Unavailable(err) => Err(err),
            Self::Classified(statuses) => Ok(statuses.get(query).copied()),
        }
    }

    #[cfg(feature = "native")]
    fn ignored(&self, path: &RepoPath, trailing_slash: bool) -> bool {
        let ignored = |query| matches!(self.status(&query), Ok(Some(IgnoreStatus::Ignored)));
        ignored(IgnoreQuery::path(path.clone()))
            || (trailing_slash && ignored(IgnoreQuery::dir(path.clone())))
    }
}

/// Runs the link rules that apply to the document over each of its link occurrences.
/// Returns how many of them `settings.ignore_unmounted_file_urls` kept from `LNK003`.
///
/// Fails when a mapped external `file:` target can be neither found nor ruled out, and when
/// a remedy needs the whole tree and it cannot be listed.
pub(super) fn check(
    ctx: &DocContext<'_>,
    evidence: &IgnoreEvidence,
    findings: &mut Vec<Finding>,
) -> Result<usize, WorkspaceError> {
    let mut skipped = 0;
    for link in &ctx.doc.links {
        let site = Site {
            ctx,
            link,
            evidence,
        };
        match &link.outcome {
            LinkOutcome::External { .. } => {}
            LinkOutcome::SchemeRelative => site.report(BuiltinRule::Lnk006, findings, || {
                let message = format!(
                    "{} starts with `//`, which is a URL without a scheme or a network share",
                    site.label()
                );
                (message, SCHEME_OR_MOUNTED.to_owned())
            }),
            LinkOutcome::Repo {
                target,
                base,
                fragment,
                trailing_slash,
            } => {
                if *base == LinkBase::Root {
                    site.root_relative(target, *trailing_slash, findings);
                }
                site.repo_target(target, fragment.as_deref(), *trailing_slash, findings)?;
            }
            LinkOutcome::FileUrl { url, fragment } => {
                skipped += usize::from(site.file_url(url, fragment.as_deref(), findings)?);
            }
            LinkOutcome::Wiki {
                candidates,
                fragment,
            } => {
                if let (Some(target), Some(fragment)) = (candidates.first(), fragment) {
                    site.wiki_fragment(target, fragment, findings);
                }
            }
            LinkOutcome::WikiUnresolved { target, .. } => {
                site.unresolved_wiki(target.as_ref(), findings)?;
            }
            LinkOutcome::EscapesRoot { .. } => site.report(site.broken_rule(), findings, || {
                let message = format!("{} points outside the lint root", site.label());
                (message, "link to a file inside the lint root".to_owned())
            }),
            LinkOutcome::MalformedUrl => site.report(BuiltinRule::Lnk001, findings, || {
                (
                    format!("{} contains a malformed URL", site.label()),
                    "remove stray delimiters around the URL".to_owned(),
                )
            }),
            LinkOutcome::Invalid(reason) => site.report(site.broken_rule(), findings, || {
                let decoded = match reason {
                    InvalidTarget::NullByte => "a NUL byte",
                    InvalidTarget::InvalidUtf8 => "bytes that are not UTF-8",
                };
                let message = format!(
                    "{} cannot name a file: its percent-escapes decode to {decoded}",
                    site.label()
                );
                (message, "fix or remove the percent-escapes".to_owned())
            }),
            LinkOutcome::AbsoluteLocal { .. } => site.report(BuiltinRule::Lnk003, findings, || {
                let message = format!("{} is an absolute local path", site.label());
                (message, RELATIVE_OR_MOUNTED.to_owned())
            }),
            LinkOutcome::UnknownScheme { scheme } => {
                site.report(BuiltinRule::Lnk001, findings, || {
                    let message = format!(
                        "{} uses the URL scheme `{scheme}`, which is not an external scheme",
                        site.label()
                    );
                    let remedy = format!(
                        "correct the scheme, or add `{scheme}` to `settings.extend_external_schemes`"
                    );
                    (message, remedy)
                });
            }
        }
    }
    Ok(skipped)
}

/// `LNK003` remedy for an absolute path that is not a `file:` URL.
const RELATIVE_OR_MOUNTED: &str = "use a relative link, or map the directory in `settings.file_url_roots` and link with a `file:` URL below it";

/// `LNK006` remedy. Nothing in the text says which of the two was meant.
const SCHEME_OR_MOUNTED: &str = "write `https://...` for a website, or a `file://host/share` URL below a `settings.file_url_roots` prefix for a network share";

/// `LNK001` remedy when Git ignores a missing repository target.
const IGNORED_TARGET_REMEDY: &str = "Git ignores this path. It may be generated at build time. Verify the build output before adding it to `settings.generated_targets`.";

/// One link occurrence being checked.
struct Site<'a> {
    ctx: &'a DocContext<'a>,
    link: &'a LinkOccurrence,
    evidence: &'a IgnoreEvidence,
}

impl Site<'_> {
    const fn is_wiki(&self) -> bool {
        matches!(
            self.link.kind,
            OccurrenceKind::Wikilink | OccurrenceKind::Embed
        )
    }

    /// Rule that owns a target that cannot be resolved at all.
    const fn broken_rule(&self) -> BuiltinRule {
        if self.is_wiki() {
            BuiltinRule::Lnk004
        } else {
            BuiltinRule::Lnk001
        }
    }

    /// Finding identity: the destination as written.
    fn identity(&self) -> String {
        written(self.link)
    }

    /// The link as a message names it, such as ``link `a.md#top` `` or ``embed `![[a.png]]` ``.
    fn label(&self) -> String {
        let written = self.identity();
        match self.link.kind {
            OccurrenceKind::Link => format!("link `{written}`"),
            OccurrenceKind::Image => format!("image `{written}`"),
            OccurrenceKind::Wikilink => format!("wikilink `[[{written}]]`"),
            OccurrenceKind::Embed => format!("embed `![[{written}]]`"),
        }
    }

    /// `true` when an inline exception hides a finding of `rule` at this link, so nobody
    /// reads its remedy.
    fn is_excused(&self, rule: BuiltinRule) -> bool {
        self.ctx.doc.excuses(rule.code(), self.link.position())
    }

    /// Reports a finding of `rule` at this link when the rule applies to the document;
    /// `describe` builds the message and remedy only then.
    fn report(
        &self,
        rule: BuiltinRule,
        findings: &mut Vec<Finding>,
        describe: impl FnOnce() -> (String, String),
    ) {
        if !self.ctx.applies(rule) {
            return;
        }
        let (message, remedy) = describe();
        findings.push(
            self.ctx
                .finding(rule)
                .position(self.link.position())
                .identity(FindingIdentity::LinkTarget(self.identity()))
                .message(message)
                .remedy(remedy)
                .build(),
        );
    }

    /// `LNK005`: the path starts at the root. Whether its target exists is left to
    /// `LNK001`, which also suggests where a missing file is.
    fn root_relative(
        &self,
        target: &RepoTarget,
        trailing_slash: bool,
        findings: &mut Vec<Finding>,
    ) {
        self.report(BuiltinRule::Lnk005, findings, || {
            let document = self.ctx.path;
            let relative = match target {
                RepoTarget::File(path)
                | RepoTarget::Directory(path)
                | RepoTarget::Generated(path) => Some(path.path_from(document)),
                // No `RepoPath` expresses the lint root, so climb out of every directory.
                RepoTarget::Root => Some(match document.as_str().matches('/').count() {
                    0 => ".".to_owned(),
                    depth => vec![".."; depth].join("/"),
                }),
                RepoTarget::Missing(_) => None,
            };
            let message = format!(
                "{} starts at the root instead of this document",
                self.label()
            );
            let remedy = relative.map_or_else(
                || "use a path relative to this document".to_owned(),
                |path| {
                    let is_file = matches!(target, RepoTarget::File(_));
                    let link = self.destination(&path, trailing_slash && !is_file);
                    format!("use the path relative to this document: `{link}`")
                },
            );
            (message, remedy)
        });
    }

    /// Link destination for the decoded relative `path`, with the query and fragment of
    /// this link. It works when pasted into the document.
    fn destination(&self, path: &str, trailing_slash: bool) -> String {
        // A colon in the first segment would read as a URL scheme or a drive letter.
        let first = path.split('/').next().unwrap_or_default();
        let prefix = if first.contains(':') { "./" } else { "" };
        let slash = if trailing_slash { "/" } else { "" };
        let raw = &self.link.raw;
        let suffix = raw.find(['?', '#']).map_or("", |start| &raw[start..]);
        let (path, suffix) = (encode_path(path), encode_suffix(suffix));
        format!("{prefix}{path}{slash}{suffix}")
    }

    /// `LNK001` for a missing path, `LNK002` for a fragment of an existing document.
    fn repo_target(
        &self,
        target: &RepoTarget,
        fragment: Option<&str>,
        trailing_slash: bool,
        findings: &mut Vec<Finding>,
    ) -> Result<(), WorkspaceError> {
        match (target, fragment) {
            (RepoTarget::Missing(path), _) if self.ctx.applies(BuiltinRule::Lnk001) => {
                let message = format!("{} points at `{path}`, which does not exist", self.label());
                let remedy = if self.evidence.ignored(path, trailing_slash) {
                    IGNORED_TARGET_REMEDY.to_owned()
                } else if self.is_excused(BuiltinRule::Lnk001) {
                    String::new()
                } else {
                    self.missing_remedy(path, trailing_slash)?
                };
                self.report(BuiltinRule::Lnk001, findings, || (message, remedy));
            }
            (RepoTarget::File(path), Some(fragment)) => self.anchor(path, fragment, findings),
            (
                RepoTarget::Missing(_)
                | RepoTarget::File(_)
                | RepoTarget::Root
                | RepoTarget::Directory(_)
                | RepoTarget::Generated(_),
                _,
            ) => {}
        }
        Ok(())
    }

    fn missing_remedy(
        &self,
        path: &RepoPath,
        trailing_slash: bool,
    ) -> Result<String, WorkspaceError> {
        let mut appended_fallbacks: &[String] = &[];
        let kind = match self.link.kind {
            OccurrenceKind::Image => CandidateKind::ExactType,
            _ if !trailing_slash && matches!(self.link.outcome, LinkOutcome::Repo { .. }) => {
                let fallbacks = &self.ctx.settings.link_fallbacks;
                let (_, suffix) = split_name(path.file_name());
                match suffix.and_then(|ext| fallbacks.alias_sources(ext)) {
                    Some(sources) => CandidateKind::MarkdownFriendly(sources),
                    None if suffix.is_none() => {
                        CandidateKind::MarkdownFriendly(fallbacks.fallback_extensions())
                    }
                    None => {
                        appended_fallbacks = fallbacks.fallback_extensions();
                        CandidateKind::MarkdownFriendly(&[])
                    }
                }
            }
            _ => CandidateKind::MarkdownFriendly(&[]),
        };
        let files = self.ctx.index.full()?;
        let candidates = unfiltered_candidates(files, path, kind, appended_fallbacks);
        Ok(candidates
            .suggestion(None, |_| true)
            .unwrap_or_else(|| format!("fix the link path, or create `{path}`")))
    }

    /// `LNK002`: `fragment` must be an anchor of the document at `path`.
    fn anchor(&self, path: &RepoPath, fragment: &str, findings: &mut Vec<Finding>) {
        // Assets and other non-documents are never loaded and declare no anchors.
        let Some(target) = self.ctx.docs.get(path) else {
            return;
        };
        let anchors = &target.parsed.anchors;
        if anchors.iter().any(|anchor| anchor.id == fragment) {
            return;
        }
        self.report(BuiltinRule::Lnk002, findings, || {
            let place = self.place(path);
            let ids = anchors.iter().map(|anchor| anchor.id.as_str());
            let remedy = fragment_remedy(fragment, ("anchor", "#"), ids, target, &place);
            (
                format!("anchor `#{fragment}` does not exist in {place}"),
                remedy,
            )
        });
    }

    /// `LNK004`: the heading path or block ID must exist in the first candidate file.
    fn wiki_fragment(
        &self,
        path: &RepoPath,
        fragment: &WikilinkFragment,
        findings: &mut Vec<Finding>,
    ) {
        let Some(target) = self.ctx.docs.get(path) else {
            return;
        };
        let parsed = &target.parsed;
        let block_ids = || parsed.block_ids.iter().map(|block| block.id.as_str());
        let found = match fragment {
            WikilinkFragment::Heading(headings) => heading_path_exists(&parsed.headings, headings),
            WikilinkFragment::Block(id) => block_ids().any(|known| known.eq_ignore_ascii_case(id)),
        };
        if found {
            return;
        }
        self.report(BuiltinRule::Lnk004, findings, || {
            let place = self.place(path);
            let (missing, remedy) = match fragment {
                WikilinkFragment::Heading(headings) => {
                    let visible = parsed.headings.iter().filter(|heading| !heading.is_ghost);
                    let texts = visible.map(|heading| heading.text.as_str());
                    let leaf = headings.rsplit('#').next().unwrap_or_default().trim();
                    let remedy = fragment_remedy(leaf, ("heading", "#"), texts, target, &place);
                    (format!("heading `{headings}`"), remedy)
                }
                WikilinkFragment::Block(id) => {
                    let remedy =
                        fragment_remedy(id, ("block ID", "#^"), block_ids(), target, &place);
                    (format!("block `^{id}`"), remedy)
                }
            };
            let message = format!("{}: {missing} does not exist in {place}", self.label());
            (message, remedy)
        });
    }

    /// `LNK004`: no file matches the wikilink target.
    fn unresolved_wiki(
        &self,
        target: Option<&RepoPath>,
        findings: &mut Vec<Finding>,
    ) -> Result<(), WorkspaceError> {
        if !self.ctx.applies(BuiltinRule::Lnk004) {
            return Ok(());
        }
        let target = target.filter(|_| !self.is_excused(BuiltinRule::Lnk004));
        let moved = match target {
            Some(target) => {
                let kind = CandidateKind::MarkdownFriendly(&[]);
                let files = self.ctx.index.full()?;
                Some((target, unfiltered_candidates(files, target, kind, &[])))
            }
            None => None,
        };
        self.report(BuiltinRule::Lnk004, findings, || {
            let reference = if self.link.kind == OccurrenceKind::Embed {
                "embed"
            } else {
                "wikilink"
            };
            let remedy = moved
                .and_then(|(target, moved)| moved.suggestion(Some((target, reference)), |_| true))
                .unwrap_or_else(|| "fix the target name, or create the note".to_owned());
            (format!("{} matches no file", self.label()), remedy)
        });
        Ok(())
    }

    /// `LNK003` for a `file:` URL no mount covers, unless it is exempt; `LNK001` and
    /// `LNK002` for a mapped one. Returns `true` when only the exemption kept `LNK003`
    /// from reporting the link: with the rule off, nothing was skipped.
    fn file_url(
        &self,
        url: &FileUrl,
        fragment: Option<&str>,
        findings: &mut Vec<Finding>,
    ) -> Result<bool, WorkspaceError> {
        match &url.location {
            // Exempt by `settings.ignore_unmounted_file_urls`: nothing to check.
            FileLocation::Ignored { .. } => return Ok(self.ctx.applies(BuiltinRule::Lnk003)),
            FileLocation::Unmounted => {
                self.unmounted("is an unmounted local path", &url.path, findings);
            }
            FileLocation::RemoteHost(host) => {
                let root = if url.path == "/" { "" } else { &url.path };
                let named = format!("names the unmounted host `{host}`");
                self.unmounted(&named, &format!("file://{host}{root}"), findings);
            }
            FileLocation::Repo { target, .. } => {
                self.literal_space(url, findings);
                self.repo_target(target, fragment, url.trailing_slash, findings)?;
            }
            #[cfg(feature = "native")]
            FileLocation::External { mount, path } => {
                self.literal_space(url, findings);
                self.external_target(mount, path, findings)?;
            }
        }
        Ok(false)
    }

    /// `LNK003`: no mount covers the `file:` URL at `address`, and nothing exempts it.
    fn unmounted(&self, what: &str, address: &str, findings: &mut Vec<Finding>) {
        self.report(BuiltinRule::Lnk003, findings, || {
            let message = format!(
                "{} {what}: no `settings.file_url_roots` prefix covers `{address}`",
                self.label()
            );
            let remedy = format!(
                "map a directory prefix of `{address}` in `settings.file_url_roots` so the link is checked, or list a prefix that is not mounted on this machine in `settings.ignore_unmounted_file_urls` so it is skipped"
            );
            (message, remedy)
        });
    }

    /// `LNK001`: a mapped `file:` URL can resolve and still be spelled with a raw space.
    fn literal_space(&self, url: &FileUrl, findings: &mut Vec<Finding>) {
        if url.literal_space {
            self.report(BuiltinRule::Lnk001, findings, || {
                let encoded = self.link.raw.replace(' ', "%20");
                let message = format!("{} contains a literal space", self.label());
                (message, format!("encode each space as `%20`: `{encoded}`"))
            });
        }
    }

    /// `LNK001`: a path below an external mount must exist on disk.
    ///
    /// Only an active `LNK001` touches the disk outside the lint root. A path that can be
    /// neither found nor ruled out is an error, never a pass.
    #[cfg(feature = "native")]
    fn external_target(
        &self,
        mount: &str,
        path: &Path,
        findings: &mut Vec<Finding>,
    ) -> Result<(), WorkspaceError> {
        if !self.ctx.applies(BuiltinRule::Lnk001) {
            return Ok(());
        }
        match fs::metadata(path) {
            Ok(_) => {}
            Err(err) if is_absent(&err) => self.report(BuiltinRule::Lnk001, findings, || {
                let target = path.display();
                let message = format!(
                    "{} points at `{target}`, which does not exist",
                    self.label()
                );
                let remedy = format!(
                    "fix the URL path, or the `{mount}` mount in `settings.file_url_roots`"
                );
                (message, remedy)
            }),
            Err(source) => {
                return Err(WorkspaceError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
        Ok(())
    }

    /// How a message names the document at `path`.
    fn place(&self, path: &RepoPath) -> String {
        if path == self.ctx.path {
            "this document".to_owned()
        } else {
            format!("`{path}`")
        }
    }
}

/// A link's destination as written, which for a Markdown link includes its fragment. A
/// wikilink stores its target alone, so its typed fragment is added back in wikilink
/// spelling.
pub(super) fn written(link: &LinkOccurrence) -> String {
    let raw = &link.raw;
    let fragment = match &link.outcome {
        LinkOutcome::Wiki { fragment, .. } | LinkOutcome::WikiUnresolved { fragment, .. } => {
            fragment.as_ref()
        }
        _ => None,
    };
    match fragment {
        None => raw.clone(),
        Some(WikilinkFragment::Block(id)) => format!("{raw}#^{id}"),
        // Only a decoded heading can start with `^`; the backslash keeps it apart
        // from a block reference.
        Some(WikilinkFragment::Heading(text)) if text.starts_with(['^', '\\']) => {
            format!("{raw}#\\{text}")
        }
        Some(WikilinkFragment::Heading(text)) => format!("{raw}#{text}"),
    }
}

/// How a missing target's extension constrains fuzzy stem candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CandidateKind<'a> {
    /// Match only files with the target's extension (case-insensitive), or extensionless
    /// files when the target has none.
    ExactType,
    /// Match the target's extension when explicit; when extensionless, match Markdown
    /// (`.md`, case-insensitive) or extensionless files.
    /// Also accept the configured source suffixes for an ordinary Markdown link.
    MarkdownFriendly(&'a [String]),
}

impl CandidateKind<'_> {
    /// `true` when a file with extension `actual` may be suggested for a target with
    /// extension `wanted`.
    fn allows(self, wanted: Option<&str>, actual: Option<&str>) -> bool {
        if let (Self::MarkdownFriendly(sources), Some(ext)) = (self, actual)
            && sources.iter().any(|source| source == ext)
        {
            return true;
        }
        match (wanted, actual) {
            (Some(wanted), Some(actual)) => wanted.eq_ignore_ascii_case(actual),
            (Some(_), None) => false,
            (None, None) => true,
            (None, Some(actual)) => {
                matches!(self, Self::MarkdownFriendly(_)) && actual.eq_ignore_ascii_case(".md")
            }
        }
    }
}

/// Where the missing file `missing` may have gone, before anyone asks which of the
/// places are eligible: the one candidate pool of `LNK001`, `LNK004`, and `path_refs`
/// remedies.
///
/// Neither list is cut to [`MAX_SUGGESTIONS`] here, so a caller that drops candidates
/// (the ones Git ignores, for a path reference) still fills its remedy from the ones
/// that remain. `similar_stem` is populated lazily so callers avoid scanning the full
/// inventory whenever `same_name` already yields an eligible suggestion.
#[derive(Debug, Default)]
pub(super) struct MovedCandidates<'a> {
    /// Suggestable files with the name of `missing`: first the ones sharing the most
    /// trailing path components with it, then path order.
    same_name: Vec<&'a RepoPath>,
    /// Suggestable files of compatible extension with a similar stem, closest first;
    /// `None` until [`MovedCandidates::ensure_similar_stems`] is called.
    similar_stem: Option<Vec<&'a RepoPath>>,
}

impl<'a> MovedCandidates<'a> {
    /// Gathers only same-name candidates for `missing`, deferring stem similarity.
    pub(super) fn same_name_only(files: &'a Listing, missing: &RepoPath) -> Self {
        Self {
            same_name: same_name(files, missing),
            similar_stem: None,
        }
    }

    /// Suggestable files sharing the exact file name of `missing`, ranked best first.
    pub(super) fn same_name(&self) -> &[&'a RepoPath] {
        &self.same_name
    }

    /// Compatible similar-stem candidates if already computed, else `None`.
    pub(super) fn similar_stem(&self) -> Option<&[&'a RepoPath]> {
        self.similar_stem.as_deref()
    }

    /// Computes and caches compatible similar-stem candidates on first call.
    pub(super) fn ensure_similar_stems(
        &mut self,
        files: &'a Listing,
        missing: &RepoPath,
        kind: CandidateKind<'_>,
    ) -> &[&'a RepoPath] {
        self.similar_stem
            .get_or_insert_with(|| similar_stems(files, missing, kind))
    }

    /// Suggestion naming up to [`MAX_SUGGESTIONS`] `eligible` candidates: files of the
    /// same name, else files with the most similar compatible stems, else `None`.
    /// Only a caller supplying a redirect asks for an imperative same-name remedy.
    fn suggestion(
        &self,
        redirect: Option<(&RepoPath, &str)>,
        eligible: impl Fn(&RepoPath) -> bool,
    ) -> Option<String> {
        let listed = |candidates: &[&RepoPath]| {
            let eligible = candidates.iter().filter(|path| eligible(path));
            code_list(eligible.take(MAX_SUGGESTIONS))
        };
        let moved = listed(&self.same_name);
        if let Some((missing, reference)) = redirect
            && !moved.is_empty()
        {
            let name = missing.file_name();
            return Some(format!(
                "`{name}` exists at {moved}; update the {reference} to point there"
            ));
        }
        let close = if moved.is_empty() {
            listed(self.similar_stem.as_deref().unwrap_or(&[]))
        } else {
            moved
        };
        (!close.is_empty()).then(|| format!("did you mean {close}?"))
    }

    /// Path references only suggest files that passed the Git eligibility check.
    pub(super) fn path_ref_remedy(
        &self,
        missing: &RepoPath,
        eligible: impl Fn(&RepoPath) -> bool,
    ) -> String {
        self.suggestion(Some((missing, "reference")), eligible)
            .unwrap_or_else(|| format!("fix the reference path, or create `{missing}`"))
    }
}

/// How many trailing `/` components `path` and `missing` have in common.
fn shared_tail(path: &RepoPath, missing: &RepoPath) -> usize {
    let (path, missing) = (path.as_str().rsplit('/'), missing.as_str().rsplit('/'));
    path.zip(missing).take_while(|(a, b)| a == b).count()
}

/// How many trailing parent directory components `path` and `missing` have in common.
fn shared_parent_tail(path: &RepoPath, missing: &RepoPath) -> usize {
    let (path, missing) = (
        path.as_str().rsplit('/').skip(1),
        missing.as_str().rsplit('/').skip(1),
    );
    path.zip(missing).take_while(|(a, b)| a == b).count()
}

/// Suggestable files of `files` with the name of `missing`: first the ones sharing the
/// most trailing path components with it, then path order.
fn same_name<'a>(files: &'a Listing, missing: &RepoPath) -> Vec<&'a RepoPath> {
    let mut named: Vec<&RepoPath> = files.remedy_files_named(missing.file_name()).collect();
    // Stable, so equally deep matches keep the path order of the index.
    named.sort_by_key(|path| std::cmp::Reverse(shared_tail(path, missing)));
    named
}

/// Suggestable files of `files` whose extension matches `kind` and whose stem is close to
/// `missing`'s stem, closest first: one similarity score per compatible indexed file.
fn similar_stems<'a>(
    files: &'a Listing,
    missing: &RepoPath,
    kind: CandidateKind<'_>,
) -> Vec<&'a RepoPath> {
    let (wanted_stem, wanted_ext) = split_name(missing.file_name());
    let stems = files.remedy_files().filter_map(|file| {
        let (stem, ext) = split_name(file.file_name());
        kind.allows(wanted_ext, ext).then_some((stem, file))
    });
    let mut matches = similar(wanted_stem, stems);
    let wanted_lower = wanted_stem.to_lowercase();
    let exact = matches
        .iter()
        .take_while(|file| {
            let stem = split_name(file.file_name()).0;
            if stem.is_ascii() {
                stem.eq_ignore_ascii_case(&wanted_lower)
            } else {
                stem.to_lowercase() == wanted_lower
            }
        })
        .count();
    let missing_parent = missing.parent_str();
    matches[..exact].sort_by_key(|path| {
        std::cmp::Reverse((
            path.parent_str() == missing_parent,
            shared_parent_tail(path, missing),
        ))
    });
    matches
}

/// Suggestable files of `files` matching `{missing.file_name()}{ext}` for any configured
/// fallback extension `ext`, ranked by shared trailing parent directories then path order.
fn same_name_with_fallbacks<'a>(
    files: &'a Listing,
    missing: &RepoPath,
    fallbacks: &[String],
) -> Vec<&'a RepoPath> {
    let name = missing.file_name();
    let mut named: Vec<&RepoPath> = Vec::new();
    for ext in fallbacks {
        let candidate = format!("{name}{ext}");
        named.extend(files.remedy_files_named(&candidate));
    }
    named.sort_by_key(|path| std::cmp::Reverse(shared_parent_tail(path, missing)));
    named
}

/// Suggestable files with a configured fallback extension whose dotted stem (such as
/// `0.4.0` in `0.4.0.md` or `v1.2` in `v1.2.md`) is close to `missing`'s full file name.
fn similar_dotted_clean_stems<'a>(
    files: &'a Listing,
    missing: &RepoPath,
    fallbacks: &[String],
) -> Vec<&'a RepoPath> {
    let wanted = missing.file_name();
    let stems = files.remedy_files().filter_map(|file| {
        let (stem, ext) = split_name(file.file_name());
        let matches_fallback =
            ext.is_some_and(|ext| fallbacks.iter().any(|fallback| fallback == ext));
        (matches_fallback && stem.contains('.')).then_some((stem, file))
    });
    similar(wanted, stems)
}

/// Candidates for callers with no per-candidate eligibility filter: skips the full stem
/// scan whenever an exact file name already matches.
fn unfiltered_candidates<'a>(
    files: &'a Listing,
    missing: &RepoPath,
    kind: CandidateKind<'_>,
    appended_fallbacks: &[String],
) -> MovedCandidates<'a> {
    let mut candidates = MovedCandidates::same_name_only(files, missing);
    if candidates.same_name().is_empty() && !appended_fallbacks.is_empty() {
        candidates.same_name = same_name_with_fallbacks(files, missing, appended_fallbacks);
    }
    if candidates.same_name().is_empty() {
        candidates.ensure_similar_stems(files, missing, kind);
        if !appended_fallbacks.is_empty()
            && candidates
                .similar_stem()
                .is_none_or(<[&RepoPath]>::is_empty)
        {
            let dotted = similar_dotted_clean_stems(files, missing, appended_fallbacks);
            if !dotted.is_empty() {
                candidates.similar_stem = Some(dotted);
            }
        }
    }
    candidates
}

/// Remedy for a fragment that names nothing in `target`: the nearest candidates, else how
/// many `(noun, sigil)` fragments `place` declares with a sample, plus a hint when an
/// unclosed code fence hides the rest of the target.
fn fragment_remedy<'a>(
    wanted: &str,
    (noun, sigil): (&str, &str),
    candidates: impl Iterator<Item = &'a str>,
    target: &LoadedDoc,
    place: &str,
) -> String {
    let mut seen = BTreeSet::new();
    let known: Vec<&str> = candidates.filter(|&name| seen.insert(name)).collect();
    let spelled = |names: &[&str]| code_list(names.iter().map(|name| format!("{sigil}{name}")));
    let close = nearest(wanted, known.iter().map(|&name| (name, name)));
    let mut remedy = if !close.is_empty() {
        format!("did you mean {}?", spelled(&close))
    } else if known.is_empty() {
        format!("{place} declares no {noun}s; link to the file itself, or add the {noun}")
    } else {
        let sample = &known[..known.len().min(MAX_SUGGESTIONS)];
        let count = known.len();
        format!(
            "use one of the {count} {noun}(s) {place} declares, such as {}",
            spelled(sample)
        )
    };
    if let Some(fence) = target.parsed.unclosed_fence_at_eof(&target.source) {
        // Writing to a `String` cannot fail.
        let _ = write!(
            remedy,
            " (the code fence opened on line {} of {place} is never closed and hides everything after it)",
            fence.span.line
        );
    }
    remedy
}

/// `true` when `path` — one heading, or a nested `Parent#Child` path — names a heading.
///
/// The last segment must match a heading, and the segments before it must match, in
/// order, headings among that heading's ancestors.
fn heading_path_exists(headings: &[Heading], path: &str) -> bool {
    let segments = path.split('#').map(heading_key);
    let segments: Vec<String> = segments.filter(|key| !key.is_empty()).collect();
    let Some((leaf, parents)) = segments.split_last() else {
        return false;
    };
    let mut ancestors: Vec<(u8, String)> = Vec::new();
    for heading in headings {
        ancestors.retain(|(level, _)| *level < heading.level);
        let key = heading_key(&heading.text);
        if key == *leaf {
            let mut chain = ancestors.iter().map(|(_, ancestor)| ancestor);
            if parents
                .iter()
                .all(|parent| chain.any(|ancestor| ancestor == parent))
            {
                return true;
            }
        }
        ancestors.push((heading.level, key));
    }
    false
}

/// Heading text as wikilinks compare it, following Obsidian: punctuation a wikilink
/// cannot spell counts as a space, whitespace runs collapse, and case is ignored.
fn heading_key(text: &str) -> String {
    const SPACED: &str = "!\"#$%&()*+,.:;<=>?@^`{|}~/[]\\";
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    if text.is_ascii() {
        for byte in text.bytes() {
            if byte.is_ascii_whitespace() || byte == 0x0B || SPACED.as_bytes().contains(&byte) {
                if !out.is_empty() {
                    pending_space = true;
                }
            } else {
                if pending_space {
                    out.push(' ');
                    pending_space = false;
                }
                out.push(byte.to_ascii_lowercase() as char);
            }
        }
        return out;
    }
    for ch in text.chars() {
        if ch.is_whitespace() || SPACED.contains(ch) {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out.to_lowercase()
}

#[cfg(test)]
mod heading_key_tests {
    use super::heading_key;

    #[test]
    fn heading_key_matches_ascii_vertical_tab_and_unicode_final_sigma() {
        assert_eq!(heading_key("  A/B\x0BC!  "), "a b c");
        assert_eq!(heading_key("ΌΔΟΣ! / ΠΌΛΙΣ"), "όδος πόλις");
    }
}
