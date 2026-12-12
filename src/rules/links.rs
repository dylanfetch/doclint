//! Link rules `LNK001`–`LNK004`.
//!
//! Every check dispatches on the stored [`LinkOccurrence`] outcome: nothing here splits,
//! decodes, or resolves a destination again.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use super::{BuiltinRule, DocContext, MAX_SUGGESTIONS, code_list, nearest, similar};
use crate::diagnostic::{Finding, FindingIdentity, RepoPath};
use crate::git::is_absent;
use crate::markdown::{Heading, WikilinkFragment};
use crate::workspace::{
    FileLocation, FileUrl, InvalidTarget, LinkOccurrence, LinkOutcome, LoadedDoc, OccurrenceKind,
    PathIndex, RepoTarget, WorkspaceError,
};

/// Runs the link rules that apply to the document over each of its link occurrences.
///
/// Fails only when a mapped external `file:` target can be neither found nor ruled out.
pub(super) fn check(
    ctx: &DocContext<'_>,
    findings: &mut Vec<Finding>,
) -> Result<(), WorkspaceError> {
    for link in &ctx.doc.links {
        let site = Site { ctx, link };
        match &link.outcome {
            LinkOutcome::External { .. } => {}
            LinkOutcome::Repo { target, fragment } => {
                site.repo_target(target, fragment.as_deref(), findings);
            }
            LinkOutcome::FileUrl { url, fragment } => {
                site.file_url(url, fragment.as_deref(), findings)?;
            }
            LinkOutcome::Wiki {
                candidates,
                fragment,
            } => {
                if let (Some(target), Some(fragment)) = (candidates.first(), fragment) {
                    site.wiki_fragment(target, fragment, findings);
                }
            }
            LinkOutcome::WikiUnresolved { .. } => site.unresolved_wiki(findings),
            LinkOutcome::EscapesRoot { .. } => site.report(site.broken_rule(), findings, || {
                let message = format!("{} points outside the lint root", site.label());
                (message, "link to a file inside the lint root".to_owned())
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
    Ok(())
}

/// `LNK003` remedy for an absolute path that is not a `file:` URL.
const RELATIVE_OR_MOUNTED: &str = "use a relative link, or map the directory in `settings.file_url_roots` and link with a `file:` URL below it";

/// One link occurrence being checked.
struct Site<'a> {
    ctx: &'a DocContext<'a>,
    link: &'a LinkOccurrence,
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

    /// Baseline identity: the destination as written.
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

    /// `LNK001` for a missing path, `LNK002` for a fragment of an existing document.
    fn repo_target(
        &self,
        target: &RepoTarget,
        fragment: Option<&str>,
        findings: &mut Vec<Finding>,
    ) {
        match (target, fragment) {
            (RepoTarget::Missing(path), _) => self.report(BuiltinRule::Lnk001, findings, || {
                let message = format!("{} points at `{path}`, which does not exist", self.label());
                (message, missing_remedy(self.ctx.index, path, "link"))
            }),
            (RepoTarget::File(path), Some(fragment)) => self.anchor(path, fragment, findings),
            (RepoTarget::File(_) | RepoTarget::Root | RepoTarget::Directory(_), _) => {}
        }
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
    fn unresolved_wiki(&self, findings: &mut Vec<Finding>) {
        self.report(BuiltinRule::Lnk004, findings, || {
            let leaf = self.link.raw.rsplit(['/', '\\']).next().unwrap_or_default();
            let stems = self.ctx.index.files().iter();
            let stems = stems.filter_map(|file| Some((file.file_stem()?, file)));
            let close = nearest(leaf.strip_suffix(".md").unwrap_or(leaf), stems);
            let remedy = if close.is_empty() {
                "fix the target name, or create the note".to_owned()
            } else {
                format!("did you mean {}?", code_list(close))
            };
            (format!("{} matches no file", self.label()), remedy)
        });
    }

    /// `LNK003` for a `file:` URL no mount covers, unless it is exempt; `LNK001` and
    /// `LNK002` for a mapped one.
    fn file_url(
        &self,
        url: &FileUrl,
        fragment: Option<&str>,
        findings: &mut Vec<Finding>,
    ) -> Result<(), WorkspaceError> {
        match &url.location {
            // Exempt by `settings.ignore_unmounted_file_urls`: nothing to check.
            FileLocation::Ignored { .. } => {}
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
                self.repo_target(target, fragment, findings);
            }
            FileLocation::External { mount, path } => {
                self.literal_space(url, findings);
                self.external_target(mount, path, findings)?;
            }
        }
        Ok(())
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
        LinkOutcome::Wiki { fragment, .. } | LinkOutcome::WikiUnresolved { fragment } => {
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

/// Where the missing file `missing` may have gone, before anyone asks which of the
/// places are eligible: the one candidate pool of `LNK001` and `path_refs` remedies.
///
/// Both lists are complete. Nothing is cut to [`MAX_SUGGESTIONS`] here, so a caller that
/// drops candidates (the ones Git ignores, for a path reference) still fills its remedy
/// from the ones that remain.
#[derive(Debug, Default)]
pub(super) struct MovedCandidates<'a> {
    /// Suggestable files with the name of `missing`: first the ones sharing the most
    /// trailing path components with it, then path order.
    same_name: Vec<&'a RepoPath>,
    /// Suggestable files with a similar stem, closest first.
    similar_stem: Vec<&'a RepoPath>,
}

impl<'a> MovedCandidates<'a> {
    /// Gathers the candidates for `missing` from the suggestable files of `index`.
    pub(super) fn of(index: &'a PathIndex, missing: &RepoPath) -> Self {
        Self {
            same_name: same_name(index, missing),
            similar_stem: similar_stems(index, missing),
        }
    }

    /// Every candidate, for a caller that has to ask something about each of them.
    pub(super) fn paths(&self) -> impl Iterator<Item = &'a RepoPath> + '_ {
        self.same_name.iter().chain(&self.similar_stem).copied()
    }

    /// Remedy naming up to [`MAX_SUGGESTIONS`] `eligible` candidates: files of the same
    /// name, else files with the most similar names, else how to fix or create the
    /// path. `reference` names what the author edits, such as `link`.
    pub(super) fn remedy(
        &self,
        missing: &RepoPath,
        reference: &str,
        eligible: impl Fn(&RepoPath) -> bool,
    ) -> String {
        let listed = |candidates: &[&RepoPath]| {
            let eligible = candidates.iter().filter(|path| eligible(path));
            code_list(eligible.take(MAX_SUGGESTIONS))
        };
        let (moved, close) = (listed(&self.same_name), listed(&self.similar_stem));
        if !moved.is_empty() {
            let name = missing.file_name();
            format!("`{name}` exists at {moved}; update the {reference} to point there")
        } else if !close.is_empty() {
            format!("did you mean {close}?")
        } else {
            format!("fix the {reference} path, or create `{missing}`")
        }
    }
}

/// How many trailing `/` components `path` and `missing` have in common.
fn shared_tail(path: &RepoPath, missing: &RepoPath) -> usize {
    let (path, missing) = (path.as_str().rsplit('/'), missing.as_str().rsplit('/'));
    path.zip(missing).take_while(|(a, b)| a == b).count()
}

/// Suggestable files of `index` with the name of `missing`: first the ones sharing the
/// most trailing path components with it, then path order.
fn same_name<'a>(index: &'a PathIndex, missing: &RepoPath) -> Vec<&'a RepoPath> {
    let mut named: Vec<&RepoPath> = index.remedy_files_named(missing.file_name()).collect();
    // Stable, so equally deep matches keep the path order of the index.
    named.sort_by_key(|path| std::cmp::Reverse(shared_tail(path, missing)));
    named
}

/// Suggestable files of `index` whose stem is close to the stem of `missing`, closest
/// first: one similarity score per indexed file.
fn similar_stems<'a>(index: &'a PathIndex, missing: &RepoPath) -> Vec<&'a RepoPath> {
    let stems = index.remedy_files();
    let stems = stems.filter_map(|file| Some((file.file_stem()?, file)));
    similar(missing.file_stem().unwrap_or_default(), stems)
}

/// Where a missing file probably went, with every candidate eligible. `reference` names
/// what the author edits, such as `link`.
pub(super) fn missing_remedy(index: &PathIndex, missing: &RepoPath, reference: &str) -> String {
    // Nothing is filtered out here, so similar names are read only when no file has the
    // name, and the scan over the whole index is skipped otherwise.
    let same_name = same_name(index, missing);
    let similar_stem = if same_name.is_empty() {
        similar_stems(index, missing)
    } else {
        Vec::new()
    };
    let moved = MovedCandidates {
        same_name,
        similar_stem,
    };
    moved.remedy(missing, reference, |_| true)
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
    let spaced: String = text
        .chars()
        .map(|ch| if SPACED.contains(ch) { ' ' } else { ch })
        .collect();
    let words: Vec<&str> = spaced.split_whitespace().collect();
    words.join(" ").to_lowercase()
}
