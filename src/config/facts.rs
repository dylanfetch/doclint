//! Compiled `[[rules.facts]]`: typed cross-document fact checks and the data each needs.

use std::collections::{BTreeMap, BTreeSet};

use super::ConfigError;
use super::custom::RuleHeader;
use super::matchers::{DocMatcher, GlobList, require_non_blank};
use super::raw::RawFacts;
#[cfg(any(feature = "native", test))]
use crate::rules::code_list;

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

impl FactCheck {
    /// Short phrase naming what this check enforces, for rule summaries.
    #[cfg(any(feature = "native", test))]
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
    #[cfg(any(feature = "native", test))]
    pub(super) fn summary(&self) -> String {
        let checks: Vec<String> = self.checks.iter().map(FactCheck::summary).collect();
        checks.join(" · ")
    }

    /// `true` when at least one check in this rule inspects inbound links.
    pub fn needs_inbound_links(&self) -> bool {
        self.checks
            .iter()
            .any(|check| matches!(check, FactCheck::RequireInboundFrom { .. }))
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

    #[test]
    fn every_check_compiles_in_schema_order_with_inbound_need() {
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
        assert_eq!(rule.checks.len(), 8);
        assert!(rule.needs_inbound_links());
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
    fn a_rule_without_inbound_checks_does_not_need_inbound_links() {
        let policy =
            compile_for_test(&facts("date_order = ['created', 'updated']")).expect("compile");
        let CustomRule::Facts(rule) = &policy.custom_rules[0] else {
            panic!("expected a facts rule");
        };
        assert!(!rule.needs_inbound_links());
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
