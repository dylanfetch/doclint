//! Compiled `[[rules.semantic]]`, contrastive criteria and a mode-tagged context, and the
//! `[settings.semantic]` that says how a run uses them.

use super::custom::RuleHeader;
use super::matchers::{DocMatcher, GlobList, require_non_blank};
use super::raw::{RawSemantic, RawSemanticSettings};
use super::{ConfigError, SemanticMode};
#[cfg(feature = "native")]
use crate::diagnostic::RepoPath;
#[cfg(feature = "semantic")]
use crate::semantic::{MAX_COST_FORMAT, ModelId, Picodollars};

/// Compiled `[settings.semantic]`.
#[derive(Debug, Clone)]
pub struct SemanticSettings {
    /// A plain `check` runs the semantic rules.
    #[cfg(any(feature = "native", test))]
    pub enabled: bool,
    /// Decision model of a rule that names none.
    #[cfg(feature = "semantic")]
    pub model: Option<ModelId>,
    /// Hard spending cap of one run.
    #[cfg(feature = "semantic")]
    pub max_cost: Option<Picodollars>,
}

impl SemanticSettings {
    /// Compiles the section. With `enabled`, a run needs no flag, so the cap and a model
    /// for each of `rules` must be there.
    pub(super) fn compile(
        raw: &RawSemanticSettings,
        rules: &[RawSemantic],
    ) -> Result<Self, ConfigError> {
        const MODEL: &str = "settings.semantic.model";
        const MAX_COST: &str = "settings.semantic.max_cost";
        #[cfg(feature = "semantic")]
        let max_cost = match &raw.max_cost {
            Some(amount) => Some(Picodollars::parse_exact(amount).ok_or_else(|| {
                ConfigError::invalid(MAX_COST, format!("write {MAX_COST_FORMAT}"))
            })?),
            None => None,
        };
        #[cfg(not(feature = "semantic"))]
        if let Some(amount) = &raw.max_cost {
            require_non_blank(amount, MAX_COST)?;
        }
        #[cfg(feature = "semantic")]
        let model = compile_model(raw.model.as_deref(), MODEL)?;
        #[cfg(not(feature = "semantic"))]
        compile_model(raw.model.as_deref(), MODEL)?;

        if raw.enabled {
            if raw.max_cost.is_none() {
                return Err(ConfigError::invalid(
                    MAX_COST,
                    "`enabled = true` needs a spending cap per run in USD, such as \
                     `max_cost = \"0.50\"`",
                ));
            }
            let lacks_model = |rule: &&RawSemantic| raw.model.is_none() && rule.model.is_none();
            if let Some(rule) = rules.iter().find(lacks_model) {
                return Err(ConfigError::invalid(
                    MODEL,
                    format!(
                        "`enabled = true` needs a model for the semantic rule `{}`; set `model` \
                         here or in the rule",
                        rule.id
                    ),
                ));
            }
        }
        Ok(Self {
            #[cfg(any(feature = "native", test))]
            enabled: raw.enabled,
            #[cfg(feature = "semantic")]
            model,
            #[cfg(feature = "semantic")]
            max_cost,
        })
    }
}

/// Validates a model ID with the guard that `--model` goes through.
#[cfg(feature = "semantic")]
fn compile_model(raw: Option<&str>, key: &str) -> Result<Option<ModelId>, ConfigError> {
    let model = raw.map(ModelId::parse).transpose();
    model.map_err(|rejection| ConfigError::invalid(key, rejection.to_string()))
}

/// Rejects a blank model ID; the full guard belongs to the `semantic` feature.
#[cfg(not(feature = "semantic"))]
fn compile_model(raw: Option<&str>, key: &str) -> Result<(), ConfigError> {
    raw.map_or(Ok(()), |id| require_non_blank(id, key))
}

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

    /// `true` for a mode that follows links.
    #[cfg(feature = "native")]
    pub const fn follows_links(&self) -> bool {
        matches!(self, Self::LinkedPair { .. } | Self::ClaimCitation { .. })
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
    /// Decision model of this rule; `None` leaves the choice to `[settings.semantic]`.
    #[cfg(feature = "semantic")]
    pub model: Option<ModelId>,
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
        #[cfg(feature = "semantic")]
        let model = compile_model(raw.model.as_deref(), &format!("{context}.model"))?;
        #[cfg(not(feature = "semantic"))]
        compile_model(raw.model.as_deref(), &format!("{context}.model"))?;
        let context = compile_context(raw, context)?;
        #[cfg(not(any(feature = "native", test)))]
        let _ = context;
        Ok(Self {
            header,
            docs,
            #[cfg(feature = "semantic")]
            model,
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
    fn enabled_needs_a_cap_and_a_model_for_every_rule() {
        let settings =
            |keys: &str, rule: &str| format!("[settings.semantic]\n{keys}\n{}", semantic(rule));
        for keys in ["", "enabled = false", "model = 'acme/judge'"] {
            let policy = compile_for_test(&settings(keys, "")).expect("compile");
            assert!(!policy.semantic.enabled, "{keys}");
        }
        for (keys, rule) in [
            ("enabled = true\nmax_cost = '0.5'\nmodel = 'acme/judge'", ""),
            ("enabled = true\nmax_cost = '0'", "model = 'acme/judge'"),
        ] {
            let policy = compile_for_test(&settings(keys, rule)).expect("compile");
            assert!(policy.semantic.enabled, "{keys}");
        }
        for (keys, rule, needle) in [
            (
                "enabled = true\nmodel = 'acme/judge'",
                "",
                "settings.semantic.max_cost: `enabled = true` needs a spending cap",
            ),
            (
                "enabled = true\nmax_cost = '0.5'",
                "",
                "settings.semantic.model: `enabled = true` needs a model for the semantic rule `sem`",
            ),
            ("model = ' '", "", "settings.semantic.model: "),
            ("max_cost = ''", "", "settings.semantic.max_cost: "),
            ("max_cost = 0.5", "", "expected a string"),
            ("", "model = ''", "(`sem`).model: "),
            ("endpoint = 'x'", "", "unknown field `endpoint`"),
            ("", "endpoint = 'x'", "unknown field `endpoint`"),
        ] {
            let err = compile_error(&settings(keys, rule));
            assert!(err.contains(needle), "`{keys}` `{rule}` → {err}");
        }
    }

    #[cfg(feature = "semantic")]
    #[test]
    fn models_and_the_cap_go_through_the_parsers_of_the_flags() {
        for (source, needle) in [
            (
                "[settings.semantic]\nmodel = 'copilot/judge'".to_owned(),
                "settings.semantic.model: the model ID matches the subscription",
            ),
            (
                semantic("model = 'a b'"),
                "(`sem`).model: the model ID must be",
            ),
            (
                "[settings.semantic]\nmax_cost = '0.0000000000001'".to_owned(),
                "settings.semantic.max_cost: write a non-negative decimal USD amount",
            ),
            (
                "[settings.semantic]\nmax_cost = '-1'".to_owned(),
                "settings.semantic.max_cost: write a non-negative decimal USD amount",
            ),
        ] {
            let err = compile_error(&source);
            assert!(err.contains(needle), "`{source}` → {err}");
        }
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
