//! `doclint check --write-baseline`: what a run may change in the file, and its summary.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;

use super::{Execution, semantic_execution, to_json};
use crate::baseline::Scope;
use crate::config::{CompiledPolicy, CustomRule, RuleSet, SemanticMode};
#[cfg(feature = "semantic")]
use crate::diagnostic::SemanticReport;
use crate::rules::RuleId;
use crate::{Baseline, CheckError, CheckFailure, Collected, ConfigError};

/// A validated `--write-baseline`, ready before anything is selected or sent.
pub(super) struct BaselineWriter<'a> {
    path: &'a Path,
    /// `--baseline-rule`: the only rules whose records may change; `None` is every rule.
    only: Option<RuleSet>,
}

impl<'a> BaselineWriter<'a> {
    /// Resolves the rule selectors and validates the file at `path`, if there is one.
    pub(super) fn new(
        policy: &CompiledPolicy,
        path: &'a Path,
        rules: &[String],
    ) -> Result<Self, CheckError> {
        let only = (!rules.is_empty()).then(|| policy.resolve_rules(rules, "--baseline-rule"));
        let only = only.transpose().map_err(|err| match err {
            ConfigError::Invalid { context, message } => CheckError(CheckFailure::Usage(format!(
                "invalid `{context}`: {message}"
            ))),
            err => err.into(),
        })?;
        Baseline::check_existing(path)?;
        Ok(Self { path, only })
    }

    /// Updates the file with the findings of a complete run and returns the summary.
    ///
    /// `whole_tree` is whether the run checked every selected document.
    pub(super) fn write(
        &self,
        policy: &CompiledPolicy,
        collected: &Collected,
        whole_tree: bool,
        json: bool,
    ) -> Result<String, CheckError> {
        #[cfg(feature = "semantic")]
        let semantic_ran = collected.semantic.is_some();
        #[cfg(not(feature = "semantic"))]
        let semantic_ran = false;
        let covers = |rule: &RuleId| {
            let mut only = self.only.iter();
            only.all(|only| only.contains(rule.as_str()))
        };
        let scope = Scope {
            accepts: &covers,
            settles: &|rule| {
                let judged = policy.whole_tree_settles(rule)
                    || (semantic_ran && whole_tree_judges(policy, rule));
                whole_tree && judged && covers(rule)
            },
        };
        let updated = Baseline::write(self.path, &collected.findings, &scope)?;
        let path = self.path.display().to_string();
        let accepted = updated.accepted.iter();
        let written = BaselineWritten {
            baseline: &path,
            findings: updated.accepted.values().sum(),
            rules: accepted.map(|(id, count)| (id.as_str(), *count)).collect(),
            added: updated.added,
            removed: updated.removed,
            entries: updated.entries,
            not_accepted: self.only.is_some().then_some(updated.not_accepted),
            #[cfg(feature = "semantic")]
            semantic: collected.semantic.as_ref(),
        };
        Ok(if json {
            to_json(&written)?
        } else {
            written.to_text()
        })
    }
}

impl Collected {
    /// Whether the run judged everything it set out to, so that it may write a baseline.
    pub(super) fn is_complete(&self) -> bool {
        #[cfg(feature = "semantic")]
        let complete = self.semantic.as_ref();
        #[cfg(feature = "semantic")]
        return complete.is_none_or(|run| run.outcome.is_complete());
        #[cfg(not(feature = "semantic"))]
        true
    }
}

/// Whether a complete `--semantic` run of the whole tree finds everything the semantic
/// rule `rule` could report.
///
/// A `shared_entity_pair` finding belongs to the first document of its pair that the run
/// checks, so a record written with `--file` or `--diff-base` can name the other one.
fn whole_tree_judges(policy: &CompiledPolicy, rule: &RuleId) -> bool {
    policy.custom_rules.iter().any(|custom| {
        matches!(custom, CustomRule::Semantic(semantic)
            if semantic.header.id.as_str() == rule.as_str()
                && semantic_execution(semantic, true, false) == Execution::Runs
                && semantic.context.mode() != SemanticMode::SharedEntityPair)
    })
}

/// Summary printed after `--write-baseline`; `semantic` is present for a Tier 3 run.
#[derive(Serialize)]
struct BaselineWritten<'a> {
    baseline: &'a str,
    /// Findings of this run that the file accepts.
    findings: usize,
    /// The same findings by rule.
    rules: BTreeMap<&'a str, usize>,
    added: usize,
    removed: usize,
    entries: usize,
    /// Findings of rules that `--baseline-rule` leaves out and the file does not accept.
    #[serde(skip_serializing_if = "Option::is_none")]
    not_accepted: Option<usize>,
    #[cfg(feature = "semantic")]
    #[serde(skip_serializing_if = "Option::is_none")]
    semantic: Option<&'a SemanticReport>,
}

impl BaselineWritten<'_> {
    fn to_text(&self) -> String {
        let (path, findings) = (self.baseline, self.findings);
        let mut out = format!("Wrote baseline `{path}` accepting {findings} finding(s).\n");
        let id_width = self.rules.keys().map(|id| id.len()).max().unwrap_or(0);
        // Writing to a `String` cannot fail.
        for (id, count) in &self.rules {
            let _ = writeln!(out, "  {id:<id_width$}  {count}");
        }
        let _ = writeln!(
            out,
            "entries: {} added, {} removed, {} in total",
            self.added, self.removed, self.entries
        );
        if let Some(count) = self.not_accepted {
            let _ = writeln!(out, "not accepted: {count} finding(s) of other rules");
        }
        #[cfg(feature = "semantic")]
        if let Some(semantic) = self.semantic {
            out.push_str(&semantic.to_text());
        }
        out
    }
}
