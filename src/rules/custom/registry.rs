//! `[[rules.registry]]`: parity between the files matching a glob and the links of one
//! index document.

use std::collections::BTreeSet;

use super::{Report, finding, relative_link, source_files};
use crate::config::RegistryRule;
use crate::diagnostic::{Finding, FindingIdentity, Position, RepoPath};
use crate::rules::DocContext;
use crate::rules::links::written;
use crate::workspace::{LinkOrigin, LinkOutcome, RepoTarget, WorkspaceError};

/// Checks the index document in both directions.
///
/// - Every indexed file matching `source_glob` and no `exclude` glob, other than the
///   index itself, must be the target of a body link that resolves to an existing file.
///   Targets are compared by path, or by file stem under `match_by_stem`.
/// - Every body link that names a file must lead to one. A link to a missing file never
///   counts as an entry, so it cannot hide an unlisted file that shares its stem.
///
/// External links, links to this document, and existing files outside the glob are not
/// entries and are left alone, and so is a link to an excluded file: an exclusion lifts
/// the duty to list a file, not the duty of an entry to lead somewhere. A repeated
/// broken entry is reported once, not counting the ones an inline exception excuses.
///
/// Fails when a link the glob matches cannot be examined.
pub(super) fn check(
    ctx: &DocContext<'_>,
    rule: &RegistryRule,
    findings: &mut Vec<Finding>,
) -> Result<(), WorkspaceError> {
    let key = |path: &RepoPath| {
        let stem = path.file_stem().filter(|_| rule.match_by_stem);
        stem.unwrap_or(path.as_str()).to_owned()
    };
    let mut listed = BTreeSet::new();
    let mut broken = BTreeSet::new();
    let links = ctx.doc.links.iter();
    for link in links.filter(|link| !matches!(link.origin, LinkOrigin::FrontmatterWikilink { .. }))
    {
        if let Some(target) = link.outcome.target_file() {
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
                    message: format!("index entry `{entry}` leads to no existing file"),
                    remedy: "point the entry at an existing file, or remove it".to_owned(),
                    identity: FindingIdentity::RegistryEntry(entry),
                };
                findings.push(finding(&rule.header, ctx.path, report));
            }
        }
    }

    let globs = rule.sources.patterns().join(", ");
    for source in source_files(ctx.index, |file| rule.is_source(file), ctx.path)? {
        let key = key(source);
        if listed.contains(&key) {
            continue;
        }
        let link = relative_link(ctx.path, source);
        let report = Report {
            position: Position::Document,
            identity: FindingIdentity::RegistryEntry(key),
            message: format!("`{source}` matches `{globs}` but this index does not link to it"),
            remedy: format!("add a link to `{link}`, or remove the file"),
        };
        findings.push(finding(&rule.header, ctx.path, report));
    }
    Ok(())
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
