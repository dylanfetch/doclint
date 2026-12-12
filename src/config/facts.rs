//! Compiled `[[rules.facts]]`: typed cross-document fact checks and the data each needs.

use std::collections::{BTreeMap, BTreeSet};

use super::ConfigError;
use super::custom::RuleHeader;
use super::matchers::{DocMatcher, GlobList, require_non_blank};
use super::raw::RawFacts;

/// One typed fact check of a facts rule.
#[derive(Debug, Clone)]
pub enum FactCheck {
    /// Links in frontmatter `field` must resolve to documents matching `targets`.
    ForeignKey {
        /// Frontmatter field holding the reference(s).
        field: String,
        /// Documents the field may reference.
        targets: GlobList,
    },
    /// The document must link to at least one document matching `targets`.
    RequireLinks {
        /// Documents that satisfy the requirement.
        targets: GlobList,
    },
    /// The document must not link to targets whose frontmatter has a forbidden value.
    ForbidTargetFrontmatter {
        /// Forbidden values by target frontmatter field.
        fields: BTreeMap<String, Vec<String>>,
        /// Target field naming the replacement to suggest in the remedy.
        replacement_field: Option<String>,
    },
    /// The document must not link to any document matching `targets`.
    ForbidLinksTo {
        /// Documents that must not be linked.
        targets: GlobList,
    },
    /// Every link of the document to another file must lead to one matching `targets`.
    AllowLinksTo {
        /// The only files that may be linked.
        targets: GlobList,
    },
    /// The document must be linked from at least one document matching `sources`.
    RequireInboundFrom {
        /// Documents whose links satisfy the requirement.
        sources: GlobList,
    },
    /// Frontmatter date fields must not decrease in the listed order.
    DateOrder {
        /// Date fields from earliest to latest.
        fields: Vec<String>,
    },
    /// Frontmatter date `field` must fall within the `start`..=`end` dates of linked targets.
    DateWithinLinked {
        /// Date field of the checked document.
        field: String,
        /// Linked documents that define the allowed range.
        targets: GlobList,
        /// Target field holding the range start.
        start: String,
        /// Target field holding the range end.
        end: String,
    },
}

/// Extra workspace data a fact check reads beyond the checked document's own frontmatter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FactNeeds {
    /// Resolved outbound links of the checked document.
    pub outbound_links: bool,
    /// Frontmatter of linked target documents.
    pub target_frontmatter: bool,
    /// Documents that link to the checked document.
    pub inbound_links: bool,
}

impl FactNeeds {
    const fn union(self, other: Self) -> Self {
        Self {
            outbound_links: self.outbound_links || other.outbound_links,
            target_frontmatter: self.target_frontmatter || other.target_frontmatter,
            inbound_links: self.inbound_links || other.inbound_links,
        }
    }
}

/// Renders names or globs as a comma-separated list of code spans.
fn code_list<S: AsRef<str>>(items: impl IntoIterator<Item = S>) -> String {
    let spans: Vec<String> = items
        .into_iter()
        .map(|item| format!("`{}`", item.as_ref()))
        .collect();
    spans.join(", ")
}

impl FactCheck {
    /// Short phrase naming what this check enforces, for rule summaries.
    fn summary(&self) -> String {
        match self {
            Self::ForeignKey { field, targets } => {
                format!(
                    "Field `{field}` references {}",
                    code_list(targets.patterns())
                )
            }
            Self::RequireLinks { targets } => {
                format!("Require links to {}", code_list(targets.patterns()))
            }
            Self::ForbidTargetFrontmatter { fields, .. } => {
                format!(
                    "Forbid links to targets with forbidden {}",
                    code_list(fields.keys())
                )
            }
            Self::ForbidLinksTo { targets } => {
                format!("Forbid links to {}", code_list(targets.patterns()))
            }
            Self::AllowLinksTo { targets } => {
                format!("Allow links only to {}", code_list(targets.patterns()))
            }
            Self::RequireInboundFrom { sources } => {
                format!(
                    "Require inbound links from {}",
                    code_list(sources.patterns())
                )
            }
            Self::DateOrder { fields } => {
                let spans: Vec<String> = fields.iter().map(|field| format!("`{field}`")).collect();
                format!("Order dates {}", spans.join(" ≤ "))
            }
            Self::DateWithinLinked {
                field,
                targets,
                start,
                end,
            } => format!(
                "Keep date `{field}` within `{start}`..`{end}` of linked {}",
                code_list(targets.patterns())
            ),
        }
    }

    /// Workspace data this check needs, so loaders fetch only what active checks read.
    pub const fn needs(&self) -> FactNeeds {
        let (outbound_links, target_frontmatter, inbound_links) = match self {
            Self::ForeignKey { .. }
            | Self::RequireLinks { .. }
            | Self::ForbidLinksTo { .. }
            | Self::AllowLinksTo { .. } => (true, false, false),
            Self::ForbidTargetFrontmatter { .. } | Self::DateWithinLinked { .. } => {
                (true, true, false)
            }
            Self::RequireInboundFrom { .. } => (false, false, true),
            Self::DateOrder { .. } => (false, false, false),
        };
        FactNeeds {
            outbound_links,
            target_frontmatter,
            inbound_links,
        }
    }
}

/// `[[rules.facts]]`: a non-empty list of typed cross-document checks.
#[derive(Debug, Clone)]
pub struct FactsRule {
    /// Shared rule header.
    pub header: RuleHeader,
    /// Documents the rule checks.
    pub docs: DocMatcher,
    /// Checks in schema order; never empty.
    pub checks: Vec<FactCheck>,
}

impl FactsRule {
    pub(super) fn compile(
        raw: &RawFacts,
        header: RuleHeader,
        context: &str,
    ) -> Result<Self, ConfigError> {
        if raw.target_replacement_field.is_some() && raw.forbid_target_frontmatter.is_none() {
            return Err(ConfigError::invalid(
                context,
                "`target_replacement_field` only applies together with `forbid_target_frontmatter`",
            ));
        }
        let checks = compile_checks(raw, context)?;
        if checks.is_empty() {
            return Err(ConfigError::invalid(
                context,
                "declare at least one check (see `doclint schema rules.facts`)",
            ));
        }
        Ok(Self {
            header,
            docs: DocMatcher::compile(raw.files.as_deref(), &raw.exclude, context)?,
            checks,
        })
    }

    /// One-line summary generated from the declared checks, in schema order.
    pub(super) fn summary(&self) -> String {
        let checks: Vec<String> = self.checks.iter().map(FactCheck::summary).collect();
        checks.join(" · ")
    }

    /// Union of the data needs of every check in this rule.
    pub fn needs(&self) -> FactNeeds {
        self.checks
            .iter()
            .fold(FactNeeds::default(), |needs, check| {
                needs.union(check.needs())
            })
    }
}

fn compile_checks(raw: &RawFacts, context: &str) -> Result<Vec<FactCheck>, ConfigError> {
    let globs = |key: &str, patterns: &[String]| {
        GlobList::compile_non_empty(patterns, &format!("{context}.{key}"))
    };
    let named = |key: &str, value: &str| -> Result<String, ConfigError> {
        require_non_blank(value, &format!("{context}.{key}"))?;
        Ok(value.to_owned())
    };

    let mut checks = Vec::new();
    if let Some(key) = &raw.foreign_key {
        checks.push(FactCheck::ForeignKey {
            field: named("foreign_key.field", &key.field)?,
            targets: globs("foreign_key.targets", &key.targets)?,
        });
    }
    if let Some(targets) = &raw.require_links_to {
        checks.push(FactCheck::RequireLinks {
            targets: globs("require_links_to", targets)?,
        });
    }
    if let Some(fields) = &raw.forbid_target_frontmatter {
        if fields.is_empty() || fields.values().any(Vec::is_empty) {
            return Err(ConfigError::invalid(
                format!("{context}.forbid_target_frontmatter"),
                "must map at least one field to a non-empty list of forbidden values",
            ));
        }
        checks.push(FactCheck::ForbidTargetFrontmatter {
            fields: fields.clone(),
            replacement_field: raw
                .target_replacement_field
                .as_deref()
                .map(|field| named("target_replacement_field", field))
                .transpose()?,
        });
    }
    if let Some(targets) = &raw.forbid_links_to {
        checks.push(FactCheck::ForbidLinksTo {
            targets: globs("forbid_links_to", targets)?,
        });
    }
    if let Some(targets) = &raw.allow_links_to {
        checks.push(FactCheck::AllowLinksTo {
            targets: globs("allow_links_to", targets)?,
        });
    }
    if let Some(sources) = &raw.require_inbound_from {
        checks.push(FactCheck::RequireInboundFrom {
            sources: globs("require_inbound_from", sources)?,
        });
    }
    if let Some(fields) = &raw.date_order {
        let distinct: BTreeSet<&String> = fields.iter().collect();
        if fields.len() < 2 || distinct.len() != fields.len() {
            return Err(ConfigError::invalid(
                format!("{context}.date_order"),
                "must list at least two distinct date fields, earliest first",
            ));
        }
        checks.push(FactCheck::DateOrder {
            fields: fields
                .iter()
                .map(|field| named("date_order", field))
                .collect::<Result<_, _>>()?,
        });
    }
    if let Some(within) = &raw.date_within_linked {
        checks.push(FactCheck::DateWithinLinked {
            field: named("date_within_linked.field", &within.field)?,
            targets: globs("date_within_linked.targets", &within.targets)?,
            start: named("date_within_linked.start", &within.start)?,
            end: named("date_within_linked.end", &within.end)?,
        });
    }
    Ok(checks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CustomRule, compile_error, compile_for_test};

    fn facts(body: &str) -> String {
        format!("[[rules.facts]]\nid = 'facts'\n{body}")
    }

    fn needs(outbound_links: bool, target_frontmatter: bool, inbound_links: bool) -> FactNeeds {
        FactNeeds {
            outbound_links,
            target_frontmatter,
            inbound_links,
        }
    }

    #[test]
    fn every_check_compiles_in_schema_order_with_its_data_needs() {
        let policy = compile_for_test(&facts(
            "files = ['notes/**']\n\
             foreign_key = { field = 'project', targets = ['projects/*.md'] }\n\
             require_links_to = ['decisions/**']\n\
             forbid_target_frontmatter = { status = ['superseded'] }\n\
             target_replacement_field = 'superseded_by'\n\
             forbid_links_to = ['archive/**']\n\
             allow_links_to = ['notes/**', 'projects/*.md']\n\
             require_inbound_from = ['index.md']\n\
             date_order = ['created', 'updated']\n\
             date_within_linked = { field = 'date', targets = ['sprints/*.md'], start = 'starts', end = 'ends' }",
        ))
        .expect("compile");
        let CustomRule::Facts(rule) = &policy.custom_rules[0] else {
            panic!("expected a facts rule");
        };
        let per_check: Vec<FactNeeds> = rule.checks.iter().map(FactCheck::needs).collect();
        assert_eq!(
            per_check,
            [
                needs(true, false, false),  // foreign_key
                needs(true, false, false),  // require_links_to
                needs(true, true, false),   // forbid_target_frontmatter
                needs(true, false, false),  // forbid_links_to
                needs(true, false, false),  // allow_links_to
                needs(false, false, true),  // require_inbound_from
                needs(false, false, false), // date_order
                needs(true, true, false),   // date_within_linked
            ]
        );
        assert_eq!(rule.needs(), needs(true, true, true));
        assert!(matches!(
            &rule.checks[2],
            FactCheck::ForbidTargetFrontmatter { fields, replacement_field }
                if fields["status"] == ["superseded"] && replacement_field.as_deref() == Some("superseded_by")
        ));
        assert!(
            matches!(&rule.checks[6], FactCheck::DateOrder { fields } if fields == &["created", "updated"])
        );

        // Without a description or message, the summary names every check in schema order.
        assert_eq!(
            policy.custom_rules[0].summary(),
            "Field `project` references `projects/*.md` · Require links to `decisions/**` · \
             Forbid links to targets with forbidden `status` · Forbid links to `archive/**` · \
             Allow links only to `notes/**`, `projects/*.md` · \
             Require inbound links from `index.md` · Order dates `created` ≤ `updated` · \
             Keep date `date` within `starts`..`ends` of linked `sprints/*.md`"
        );
    }

    #[test]
    fn a_rule_only_needs_what_its_checks_read() {
        let policy =
            compile_for_test(&facts("date_order = ['created', 'updated']")).expect("compile");
        let CustomRule::Facts(rule) = &policy.custom_rules[0] else {
            panic!("expected a facts rule");
        };
        assert_eq!(rule.needs(), FactNeeds::default());
        assert_eq!(rule.summary(), "Order dates `created` ≤ `updated`");

        // Several globs or fields are listed, and a configured text still wins.
        let listed = compile_for_test(&facts(
            "require_links_to = ['guides/**', 'specs/*.md']\n\
             forbid_target_frontmatter = { status = ['superseded'], state = ['closed'] }",
        ))
        .expect("compile");
        assert_eq!(
            listed.custom_rules[0].summary(),
            "Require links to `guides/**`, `specs/*.md` · \
             Forbid links to targets with forbidden `state`, `status`"
        );
        let described = compile_for_test(&facts(
            "description = 'Notes cite a decision'\nrequire_links_to = ['decisions/**']",
        ))
        .expect("compile");
        assert_eq!(described.custom_rules[0].summary(), "Notes cite a decision");
    }

    #[test]
    fn invalid_fact_declarations_fail_at_compile_time() {
        for (body, needle) in [
            ("", "rules.facts[0] (`facts`): declare at least one check"),
            (
                "target_replacement_field = 'superseded_by'\nrequire_links_to = ['a/**']",
                "`target_replacement_field` only applies together with `forbid_target_frontmatter`",
            ),
            (
                "forbid_target_frontmatter = {}",
                "forbid_target_frontmatter: must map at least one field",
            ),
            (
                "forbid_target_frontmatter = { status = [] }",
                "non-empty list of forbidden values",
            ),
            (
                "require_links_to = []",
                "require_links_to: must list at least one glob",
            ),
            (
                "allow_links_to = []",
                "allow_links_to: must list at least one glob",
            ),
            (
                "allow_links_to = ['hubs/[a.md']",
                "allow_links_to: invalid glob",
            ),
            (
                "foreign_key = { field = '', targets = ['a/*.md'] }",
                "foreign_key.field: must not be empty",
            ),
            (
                "date_order = ['created']",
                "at least two distinct date fields",
            ),
            (
                "date_order = ['a', 'a']",
                "at least two distinct date fields",
            ),
            (
                "date_within_linked = { field = 'date', targets = ['s/*.md'], start = 'a' }",
                "missing field `end`",
            ),
            ("require_links = ['a/**']", "unknown field `require_links`"),
        ] {
            let err = compile_error(&facts(body));
            assert!(err.contains(needle), "`{body}` → {err}");
        }
    }
}
