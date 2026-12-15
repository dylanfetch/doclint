//! `[[rules.facts]]`: typed checks over stored links and YAML frontmatter.
//!
//! A document's links to itself (`[Jump](#section)`, `[[#Heading]]`) relate it to no
//! other document, so no cross-document check counts them. Dates are compared only where
//! both sides hold a real calendar date; required fields and types belong to the
//! frontmatter schema rules.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;

use super::{Report, finding};
use crate::config::{FactCheck, FactsRule, GlobList, Settings};
use crate::diagnostic::{Finding, FindingIdentity, Position, RepoPath};
use crate::markdown::{FrontmatterState, FrontmatterValue, is_calendar_date};
use crate::rules::frontmatter::{at_line, scalar_text};
use crate::rules::links::written;
use crate::rules::{DocContext, code_list};
use crate::workspace::{LinkOccurrence, LinkOrigin, LoadedDocs, is_document, links_elsewhere};

/// Loaded documents that link to each document.
pub(super) type Inbound<'a> = BTreeMap<&'a RepoPath, BTreeSet<&'a RepoPath>>;

/// Builds the reverse link map over every loaded document, targets and extras alike.
pub(super) fn inbound<'a>(settings: &Settings, docs: &'a LoadedDocs) -> Inbound<'a> {
    let mut linkers: Inbound<'a> = BTreeMap::new();
    for (source, doc) in docs.iter() {
        if !is_document(settings, source) {
            continue;
        }
        for (_, target) in links_elsewhere(source, doc) {
            linkers.entry(target).or_default().insert(source);
        }
    }
    linkers
}

/// Runs the checks of `rule` on the document in schema order.
pub(super) fn check(
    ctx: &DocContext<'_>,
    rule: &FactsRule,
    inbound: &Inbound<'_>,
    findings: &mut Vec<Finding>,
) {
    let facts = Facts {
        ctx,
        linked: links_elsewhere(ctx.path, ctx.doc).collect(),
        inbound,
    };
    let mut reports = Vec::new();
    for check in &rule.checks {
        match check {
            FactCheck::ForeignKey { field, targets } => {
                facts.foreign_key(field, targets, &mut reports);
            }
            FactCheck::RequireLinks { targets } => facts.require_links(targets, &mut reports),
            FactCheck::ForbidTargetFrontmatter {
                fields,
                replacement_field,
            } => {
                let replacement = replacement_field.as_deref();
                facts.forbid_target_frontmatter(fields, replacement, &mut reports);
            }
            FactCheck::ForbidLinksTo { targets } => facts.forbid_links_to(targets, &mut reports),
            FactCheck::AllowLinksTo { targets } => facts.allow_links_to(targets, &mut reports),
            FactCheck::RequireInboundFrom { sources } => {
                facts.require_inbound_from(sources, &mut reports);
            }
            FactCheck::DateOrder { fields } => facts.date_order(fields, &mut reports),
            FactCheck::DateWithinLinked {
                field,
                targets,
                start,
                end,
            } => facts.date_within_linked(field, targets, (start, end), &mut reports),
        }
    }
    let reports = reports.into_iter();
    findings.extend(reports.map(|report| finding(&rule.header, ctx.path, report)));
}

/// Identity of a fact finding: the check, with the field it reads where it has one, and
/// the document, link, or fields it implicates.
fn edge(relation: impl Into<String>, target: impl Into<String>) -> FindingIdentity {
    FindingIdentity::FactEdge {
        relation: relation.into(),
        target: target.into(),
    }
}

/// Real calendar date held by frontmatter `field`, with the line of its key.
fn date<'d>(frontmatter: &'d FrontmatterState, field: &str) -> Option<(&'d str, NonZeroUsize)> {
    let entry = frontmatter.get(field)?;
    match &entry.value {
        FrontmatterValue::String(text) if is_calendar_date(text) => Some((text, entry.line)),
        _ => None,
    }
}

/// First value of a field — its scalar, or an item of its list — that `forbidden` lists.
fn forbidden_value<'v>(value: &'v FrontmatterValue, forbidden: &[String]) -> Option<Cow<'v, str>> {
    let listed = |value: &'v FrontmatterValue| {
        scalar_text(value).filter(|text| forbidden.iter().any(|value| value == text))
    };
    match value {
        FrontmatterValue::List(items) => items.iter().find_map(|item| listed(&item.value)),
        scalar => listed(scalar),
    }
}

/// One document seen by its facts rule.
struct Facts<'a> {
    ctx: &'a DocContext<'a>,
    /// Links to other existing files, in source order.
    linked: Vec<(&'a LinkOccurrence, &'a RepoPath)>,
    inbound: &'a Inbound<'a>,
}

impl Facts<'_> {
    /// Every wikilink in frontmatter `field` must resolve to a document matching `targets`.
    fn foreign_key(&self, field: &str, targets: &GlobList, reports: &mut Vec<Report>) {
        let globs = code_list(targets.patterns());
        for link in &self.ctx.doc.links {
            if !matches!(&link.origin, LinkOrigin::FrontmatterWikilink { key, .. } if key == field)
            {
                continue;
            }
            // A link to this document (`[[#Heading]]` or a named self-link) never counts.
            let target = link
                .outcome
                .target_file()
                .filter(|&target| target != self.ctx.path);
            if target.is_some_and(|target| targets.is_match(target)) {
                continue;
            }
            let entry = written(link);
            let message = match target {
                Some(target) => format!(
                    "frontmatter `{field}` links to `{target}`, which does not match {globs}"
                ),
                None => format!("frontmatter `{field}` link `[[{entry}]]` names no other document"),
            };
            reports.push(Report {
                position: link.position(),
                identity: edge(format!("foreign_key.{field}"), entry),
                message,
                remedy: format!("set `{field}` to a `[[link]]` to a document matching {globs}"),
            });
        }
    }

    /// The document must link to at least one other document matching `targets`.
    fn require_links(&self, targets: &GlobList, reports: &mut Vec<Report>) {
        if self
            .linked
            .iter()
            .any(|(_, target)| targets.is_match(target))
        {
            return;
        }
        let globs = code_list(targets.patterns());
        reports.push(Report {
            position: Position::Document,
            identity: edge("require_links_to", targets.patterns().join(", ")),
            message: format!("links to no document matching {globs}"),
            remedy: format!("add a link to a document matching {globs}"),
        });
    }

    /// No link may lead to a document whose frontmatter holds a forbidden value.
    fn forbid_target_frontmatter(
        &self,
        fields: &BTreeMap<String, Vec<String>>,
        replacement_field: Option<&str>,
        reports: &mut Vec<Report>,
    ) {
        for &(link, target) in &self.linked {
            if !is_document(self.ctx.settings, target) {
                continue;
            }
            let Some(doc) = self.ctx.docs.get(target) else {
                continue;
            };
            let frontmatter = &doc.parsed.frontmatter;
            for (field, forbidden) in fields {
                let entry = frontmatter.get(field);
                let Some(value) = entry.and_then(|entry| forbidden_value(&entry.value, forbidden))
                else {
                    continue;
                };
                let replacement = replacement_field.and_then(|name| {
                    let text = scalar_text(&frontmatter.get(name)?.value)?;
                    Some(format!(
                        "link to `{text}` instead, which `{name}` of `{target}` names as its replacement"
                    ))
                });
                let fallback = || {
                    format!(
                        "link to a document whose `{field}` is not `{value}`, or remove the link"
                    )
                };
                reports.push(Report {
                    position: link.position(),
                    identity: edge(
                        format!("forbid_target_frontmatter.{field}"),
                        target.as_str(),
                    ),
                    message: format!("links to `{target}`, whose `{field}` is `{value}`"),
                    remedy: replacement.unwrap_or_else(fallback),
                });
            }
        }
    }

    /// No link may lead to a document matching `targets`.
    fn forbid_links_to(&self, targets: &GlobList, reports: &mut Vec<Report>) {
        let globs = code_list(targets.patterns());
        for &(link, target) in &self.linked {
            if targets.is_match(target) {
                reports.push(Report {
                    position: link.position(),
                    identity: edge("forbid_links_to", target.as_str()),
                    message: format!("links to `{target}`, which matches the forbidden {globs}"),
                    remedy: format!("remove the link, or link to a document outside {globs}"),
                });
            }
        }
    }

    /// Every link to another existing file must lead to one matching `targets`.
    ///
    /// Each offending occurrence is reported where it is written. The check demands no
    /// link at all, and a link that resolves to no other file — to this document, to a
    /// missing file, or to an external URL — is not its concern.
    fn allow_links_to(&self, targets: &GlobList, reports: &mut Vec<Report>) {
        let globs = code_list(targets.patterns());
        for &(link, target) in &self.linked {
            if !targets.is_match(target) {
                reports.push(Report {
                    position: link.position(),
                    identity: edge("allow_links_to", target.as_str()),
                    message: format!("links to `{target}`, which is outside the allowed {globs}"),
                    remedy: format!("remove the link, or link to a file matching {globs}"),
                });
            }
        }
    }

    /// At least one other loaded document matching `sources` must link to the document.
    fn require_inbound_from(&self, sources: &GlobList, reports: &mut Vec<Report>) {
        let path = self.ctx.path;
        let linkers = self.inbound.get(path);
        if linkers.is_some_and(|linkers| linkers.iter().any(|linker| sources.is_match(linker))) {
            return;
        }
        let globs = code_list(sources.patterns());
        reports.push(Report {
            position: Position::Document,
            identity: edge("require_inbound_from", sources.patterns().join(", ")),
            message: format!("no document matching {globs} links here"),
            remedy: format!("link to `{path}` from a document matching {globs}"),
        });
    }

    /// The dates that are present must not decrease in the order of `fields`.
    fn date_order(&self, fields: &[String], reports: &mut Vec<Report>) {
        let frontmatter = &self.ctx.doc.parsed.frontmatter;
        let dated: Vec<(&str, &str, NonZeroUsize)> = fields
            .iter()
            .filter_map(|field| {
                let (date, line) = date(frontmatter, field)?;
                Some((field.as_str(), date, line))
            })
            .collect();
        for pair in dated.windows(2) {
            let [(earlier, first, _), (later, second, line)] = pair else {
                continue;
            };
            if second < first {
                reports.push(Report {
                    position: at_line(*line),
                    identity: edge("date_order", format!("{earlier},{later}")),
                    message: format!("`{later}` ({second}) is earlier than `{earlier}` ({first})"),
                    remedy: format!("set `{later}` to {first} or later, or correct `{earlier}`"),
                });
            }
        }
    }

    /// The date in `field` must lie within the inclusive `start`..`end` dates of every
    /// linked document matching `targets`; a missing bound leaves that side open.
    fn date_within_linked(
        &self,
        field: &str,
        targets: &GlobList,
        (start, end): (&str, &str),
        reports: &mut Vec<Report>,
    ) {
        let Some((date, line)) = date(&self.ctx.doc.parsed.frontmatter, field) else {
            return;
        };
        let mut seen = BTreeSet::new();
        for &(_, target) in &self.linked {
            if !targets.is_match(target)
                || !is_document(self.ctx.settings, target)
                || !seen.insert(target)
            {
                continue;
            }
            let Some(doc) = self.ctx.docs.get(target) else {
                continue;
            };
            let frontmatter = &doc.parsed.frontmatter;
            let from = self::date(frontmatter, start).map(|(date, _)| date);
            let until = self::date(frontmatter, end).map(|(date, _)| date);
            let outside =
                from.is_some_and(|from| date < from) || until.is_some_and(|until| date > until);
            if !outside {
                continue;
            }
            let range = format!(
                "{}..{}",
                from.unwrap_or_default(),
                until.unwrap_or_default()
            );
            reports.push(Report {
                position: at_line(line),
                identity: edge(format!("date_within_linked.{field}"), target.as_str()),
                message: format!(
                    "`{field}` ({date}) is outside the `{start}`..`{end}` range {range} of `{target}`"
                ),
                remedy: format!(
                    "set `{field}` to a date within {range}, or link a document whose range contains it"
                ),
            });
        }
    }
}
