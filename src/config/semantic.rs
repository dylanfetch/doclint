//! Compiled `[[rules.semantic]]`: contrastive criteria and a mode-tagged context.

use super::custom::RuleHeader;
use super::matchers::{DocMatcher, GlobList, require_non_blank};
use super::raw::RawSemantic;
use super::{ConfigError, SemanticMode};
#[cfg(feature = "native")]
use crate::diagnostic::RepoPath;

/// Contrastive criteria of a binary decision-model predicate.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(any(feature = "semantic", test))]
pub struct Criteria {
    /// Describes inputs that have the defect (the finding case).
    pub when_true: String,
    /// Describes inputs that are free of the defect.
    pub when_false: String,
}

/// Context assembly of a semantic rule, holding only the inputs its mode uses.
#[derive(Debug, Clone)]
pub enum SemanticContext {
    /// One matched document.
    Doc,
    /// Changed hunks of matched documents under `--diff-base`.
    Diff,
    /// A matched document paired with each document it links to.
    LinkedPair {
        /// Restricts the linked side of the pair; `None` pairs with every link target.
        #[cfg(any(feature = "native", test))]
        targets: Option<GlobList>,
    },
    /// Pairs of matched documents sharing the same value of a frontmatter field.
    SharedEntityPair {
        /// Frontmatter field whose shared value pairs documents.
        #[cfg(any(feature = "semantic", test))]
        entity_field: String,
    },
    /// Paragraph or bullet claims paired with the documents they cite.
    ClaimCitation {
        /// Restricts cited documents; `None` checks every citation.
        #[cfg(any(feature = "native", test))]
        targets: Option<GlobList>,
    },
}

#[cfg(any(feature = "native", test))]
impl SemanticContext {
    /// Mode this context was declared with.
    pub const fn mode(&self) -> SemanticMode {
        match self {
            Self::Doc => SemanticMode::Doc,
            Self::Diff => SemanticMode::Diff,
            Self::LinkedPair { .. } => SemanticMode::LinkedPair,
            Self::SharedEntityPair { .. } => SemanticMode::SharedEntityPair,
            Self::ClaimCitation { .. } => SemanticMode::ClaimCitation,
        }
    }

    /// `true` for a mode that follows links, when its `targets` accept `path` as the
    /// linked document.
    #[cfg(feature = "native")]
    pub fn follows_links_to(&self, path: &RepoPath) -> bool {
        match self {
            Self::LinkedPair { targets } | Self::ClaimCitation { targets } => {
                targets.as_ref().is_none_or(|globs| globs.is_match(path))
            }
            Self::Doc | Self::Diff | Self::SharedEntityPair { .. } => false,
        }
    }
}

/// `[[rules.semantic]]`: opt-in Tier 3 decision-model check.
#[derive(Debug, Clone)]
pub struct SemanticRule {
    /// Shared rule header.
    pub header: RuleHeader,
    /// Documents the rule checks.
    pub docs: DocMatcher,
    /// Contrastive criteria sent to the decision model.
    #[cfg(any(feature = "semantic", test))]
    pub criteria: Criteria,
    /// Mode-specific context inputs.
    #[cfg(any(feature = "native", test))]
    pub context: SemanticContext,
}

impl SemanticRule {
    pub(super) fn compile(
        raw: &RawSemantic,
        header: RuleHeader,
        context: &str,
    ) -> Result<Self, ConfigError> {
        require_non_blank(&raw.criteria.when_true, &format!("{context}.criteria.true"))?;
        require_non_blank(
            &raw.criteria.when_false,
            &format!("{context}.criteria.false"),
        )?;
        let docs = DocMatcher::compile(raw.files.as_deref(), &raw.exclude, context)?;
        let context = compile_context(raw, context)?;
        #[cfg(not(any(feature = "native", test)))]
        let _ = context;
        Ok(Self {
            header,
            docs,
            #[cfg(any(feature = "semantic", test))]
            criteria: Criteria {
                when_true: raw.criteria.when_true.clone(),
                when_false: raw.criteria.when_false.clone(),
            },
            #[cfg(any(feature = "native", test))]
            context,
        })
    }
}

/// Builds the mode-tagged context, rejecting inputs that belong to another mode.
fn compile_context(raw: &RawSemantic, context: &str) -> Result<SemanticContext, ConfigError> {
    let mode = raw.mode.unwrap_or(SemanticMode::Doc);
    let misplaced = |key: &str, modes: &str| {
        ConfigError::invalid(
            context,
            format!("`{key}` does not apply to mode `{mode}`; it is only read by {modes}"),
        )
    };
    let uses_targets = matches!(mode, SemanticMode::LinkedPair | SemanticMode::ClaimCitation);
    if raw.targets.is_some() && !uses_targets {
        return Err(misplaced("targets", "`linked_pair` and `claim_citation`"));
    }
    if raw.entity_field.is_some() && mode != SemanticMode::SharedEntityPair {
        return Err(misplaced("entity_field", "`shared_entity_pair`"));
    }
    let targets = raw
        .targets
        .as_deref()
        .map(|globs| GlobList::compile_non_empty(globs, &format!("{context}.targets")))
        .transpose()?;

    #[cfg(not(any(feature = "native", test)))]
    drop(targets);
    Ok(match mode {
        SemanticMode::Doc => SemanticContext::Doc,
        SemanticMode::Diff => SemanticContext::Diff,
        SemanticMode::LinkedPair => SemanticContext::LinkedPair {
            #[cfg(any(feature = "native", test))]
            targets,
        },
        SemanticMode::ClaimCitation => SemanticContext::ClaimCitation {
            #[cfg(any(feature = "native", test))]
            targets,
        },
        SemanticMode::SharedEntityPair => {
            let Some(entity_field) = raw.entity_field.as_deref() else {
                return Err(ConfigError::invalid(
                    context,
                    "mode `shared_entity_pair` needs `entity_field`",
                ));
            };
            require_non_blank(entity_field, &format!("{context}.entity_field"))?;
            SemanticContext::SharedEntityPair {
                #[cfg(any(feature = "semantic", test))]
                entity_field: entity_field.to_owned(),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CustomRule, compile_error, compile_for_test};
    use crate::rules::RuleTier;

    const CRITERIA: &str =
        "criteria = { true = 'The doc contradicts itself.', false = 'The doc is consistent.' }\n";

    fn semantic(body: &str) -> String {
        format!("[[rules.semantic]]\nid = 'sem'\n{CRITERIA}{body}")
    }

    fn context_of(body: &str) -> SemanticContext {
        let policy = compile_for_test(&semantic(body)).expect("compile");
        assert_eq!(policy.custom_rules[0].tier(), RuleTier::Tier3);
        let CustomRule::Semantic(rule) = &policy.custom_rules[0] else {
            panic!("expected a semantic rule");
        };
        assert_eq!(rule.criteria.when_true, "The doc contradicts itself.");
        assert_eq!(rule.criteria.when_false, "The doc is consistent.");
        rule.context.clone()
    }

    #[test]
    fn each_mode_owns_only_its_inputs() {
        assert!(matches!(context_of(""), SemanticContext::Doc));
        assert!(matches!(context_of("mode = 'diff'"), SemanticContext::Diff));
        assert!(matches!(
            context_of("mode = 'linked_pair'"),
            SemanticContext::LinkedPair { targets: None }
        ));
        assert!(matches!(
            context_of("mode = 'linked_pair'\ntargets = ['specs/**']"),
            SemanticContext::LinkedPair { targets: Some(targets) } if targets.patterns() == ["specs/**"]
        ));
        assert!(matches!(
            context_of("mode = 'claim_citation'\ntargets = ['sources/**']"),
            SemanticContext::ClaimCitation { targets: Some(_) }
        ));
        let shared = context_of("mode = 'shared_entity_pair'\nentity_field = 'customer'");
        assert_eq!(shared.mode(), SemanticMode::SharedEntityPair);
        assert!(matches!(
            shared,
            SemanticContext::SharedEntityPair { entity_field } if entity_field == "customer"
        ));
    }

    #[test]
    fn misplaced_mode_inputs_and_incomplete_criteria_are_rejected() {
        for (body, needle) in [
            (
                "targets = ['specs/**']",
                "`targets` does not apply to mode `doc`",
            ),
            (
                "mode = 'diff'\ntargets = ['specs/**']",
                "`targets` does not apply to mode `diff`",
            ),
            (
                "mode = 'shared_entity_pair'\nentity_field = 'c'\ntargets = ['a/**']",
                "`targets` does not apply to mode `shared_entity_pair`",
            ),
            (
                "mode = 'linked_pair'\nentity_field = 'c'",
                "`entity_field` does not apply to mode `linked_pair`",
            ),
            (
                "mode = 'shared_entity_pair'",
                "mode `shared_entity_pair` needs `entity_field`",
            ),
            (
                "mode = 'linked_pair'\ntargets = []",
                "targets: must list at least one glob",
            ),
            ("mode = 'pairwise'", "`doc`, `diff`, `linked_pair`"),
        ] {
            let err = compile_error(&semantic(body));
            assert!(err.contains(needle), "`{body}` → {err}");
        }
        for (toml, needle) in [
            ("[[rules.semantic]]\nid = 's'", "missing field `criteria`"),
            (
                "[[rules.semantic]]\nid = 's'\ncriteria = { true = 'x' }",
                "missing field `false`",
            ),
            (
                "[[rules.semantic]]\nid = 's'\ncriteria = { true = 'x', false = ' ' }",
                "criteria.false: must not be empty",
            ),
        ] {
            let err = compile_error(toml);
            assert!(err.contains(needle), "`{toml}` → {err}");
        }
    }
}
