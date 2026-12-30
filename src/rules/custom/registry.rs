//! `[[rules.registry]]`: parity between the files or directories matching a glob and the
//! links of the index document that must list them.

use std::collections::BTreeSet;

use super::{Report, finding, relative_link, source_files};
use crate::CheckError;
use crate::config::{ConfigError, RegistryIndex, RegistryRule, RegistrySource};
use crate::diagnostic::{Finding, FindingIdentity, Position, RepoPath};
use crate::rules::DocContext;
use crate::rules::links::written;
use crate::workspace::{
    LinkOrigin, LinkOutcome, PathIndex, RepoTarget, WorkspaceError, directories_of,
};

/// Fails when a glob of an `index_glob` rule matches nothing, since the rule would then
/// pass without checking anything.
///
/// The whole index is judged, never what `--file` or `--diff-base` selected, and
/// `exclude` plays no part. A link that cannot be examined counts as a match: only a
/// selected index depends on what it is, and reading that index fails.
pub(super) fn require_matches(rule: &RegistryRule, index: &PathIndex) -> Result<(), CheckError> {
    let RegistryIndex::Each(globs) = &rule.index else {
        return Ok(());
    };
    let fail = |key: &str, message: String| {
        let context = format!("rules.registry (`{}`).{key}", rule.header.id);
        Err(ConfigError::invalid(context, message).into())
    };
    let listing = index.full()?;
    let files = || listing.files_and_unresolved();
    let indexes: Vec<&RepoPath> = files().filter(|path| rule.is_index(path)).collect();
    let Some(first) = indexes.first() else {
        let glob = globs.patterns().join(", ");
        return fail(
            "index_glob",
            format!("no file that is not ignored matches `{glob}`"),
        );
    };
    let owed = |path: &RepoPath| indexes.iter().any(|index| rule.matches_source(index, path));
    let matched = match rule.source {
        RegistrySource::File { .. } => files().any(owed),
        RegistrySource::Directory => directories_of(files()).iter().any(owed),
    };
    if matched {
        return Ok(());
    }
    fail(
        rule.source.key(),
        format!(
            "no {} matches `{}` for any index; the glob is relative to the directory of \
             each index, so for `{first}` it means `{}`",
            rule.source.noun(),
            rule.sources.patterns().join(", "),
            rule.sources_from_root(first),
        ),
    )
}

/// Checks the index document in both directions.
///
/// - Every indexed file matching `source_glob` and no `exclude` glob, other than the
///   index itself, must be the target of a body link that resolves to an existing file.
///   Targets are compared by path, or by file stem under `match_by_stem`.
/// - Under `source_dir_glob` the same holds for every matching directory that holds an
///   indexed file and not the index; see [`listed_directory`].
/// - Every body link that names a file must lead to one. A link to a missing file never
///   counts as an entry, so it cannot hide an unlisted file that shares its stem.
///
/// External links, links to this document, and existing files outside the glob are not
/// entries and are left alone, and so is a link to an excluded file: an exclusion lifts
/// the duty to list a file, not the duty of an entry to lead somewhere. A repeated
/// broken entry is reported once, not counting the ones an inline exception excuses.
///
/// Fails when a link the answer depends on cannot be examined.
pub(super) fn check(
    ctx: &DocContext<'_>,
    rule: &RegistryRule,
    findings: &mut Vec<Finding>,
) -> Result<(), WorkspaceError> {
    let by_stem = rule.source
        == RegistrySource::File {
            match_by_stem: true,
        };
    let key = |path: &RepoPath| {
        let stem = path.file_stem().filter(|_| by_stem);
        stem.unwrap_or(path.as_str()).to_owned()
    };
    let noun = rule.source.noun();
    let mut listed = BTreeSet::new();
    let mut broken = BTreeSet::new();
    let links = ctx.doc.links.iter();
    for link in links.filter(|link| !matches!(link.origin, LinkOrigin::FrontmatterWikilink { .. }))
    {
        if rule.source == RegistrySource::Directory
            && let Some(dir) = listed_directory(ctx, &link.outcome)
        {
            listed.insert(key(&dir));
        } else if let Some(target) = link.outcome.target_file() {
            if target != ctx.path {
                listed.insert(key(target));
            }
        } else if leads_nowhere(&link.outcome) {
            let entry = written(link);
            // An excused entry is hidden later, so it must not stand for its repeats.
            let excused = ctx.doc.excuses(rule.header.id.as_str(), link.position());
            if excused || broken.insert(entry.clone()) {
                let report = Report {
                    position: link.position(),
                    message: format!("index entry `{entry}` leads to no existing {noun}"),
                    remedy: format!("point the entry at an existing {noun}, or remove it"),
                    identity: FindingIdentity::RegistryEntry(entry),
                };
                findings.push(finding(&rule.header, ctx.path, report));
            }
        }
    }

    let globs = rule.sources_from_root(ctx.path);
    let is_source = |path: &RepoPath| rule.is_source(ctx.path, path);
    let sources: BTreeSet<RepoPath> = match rule.source {
        RegistrySource::File { .. } => {
            let files = source_files(ctx.index, is_source, ctx.path)?;
            files.into_iter().cloned().collect()
        }
        RegistrySource::Directory => ctx.index.directories_matching(is_source)?,
    };
    for source in &sources {
        let key = key(source);
        if listed.contains(&key) {
            continue;
        }
        let link = relative_link(ctx.path, source);
        let report = Report {
            position: Position::Document,
            identity: FindingIdentity::RegistryEntry(key),
            message: format!("`{source}` matches `{globs}` but this index does not link to it"),
            remedy: format!("add a link to `{link}`, or remove the {noun}"),
        };
        findings.push(finding(&rule.header, ctx.path, report));
    }
    Ok(())
}

/// Directory a link lists: the one it resolves to, or the one directly holding the file it
/// resolves to when `settings.link_index_files` names that file, since such a link may be
/// written as a link to the directory.
fn listed_directory(ctx: &DocContext<'_>, outcome: &LinkOutcome) -> Option<RepoPath> {
    if let Some((RepoTarget::Directory(dir), _)) = outcome.repo_target() {
        return Some(dir.clone());
    }
    let file = outcome.target_file()?;
    let mut names = ctx.settings.link_fallbacks.index_files().iter();
    names
        .any(|name| name == file.file_name())
        .then(|| file.parent())?
}

/// `true` for a link that names a file inside the lint root and resolves to none, or a
/// malformed URL or URL of an undeclared scheme. An exempt `file:` URL is no entry at all.
const fn leads_nowhere(outcome: &LinkOutcome) -> bool {
    matches!(
        outcome.repo_target(),
        Some((RepoTarget::Missing(_) | RepoTarget::Generated(_), _))
    ) || matches!(
        outcome,
        LinkOutcome::WikiUnresolved { .. }
            | LinkOutcome::EscapesRoot { .. }
            | LinkOutcome::MalformedUrl
            | LinkOutcome::Invalid(_)
            | LinkOutcome::UnknownScheme { .. }
    )
}
