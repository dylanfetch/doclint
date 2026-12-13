//! `doclint lint-rubric`: validates labeled cases before anything is sent and compares
//! what a rule's criteria decide with what each case was labeled.
//!
//! A case is one lint target. It is observed as `fail` when at least one of its items is
//! judged defective and as `pass` when all of them are judged clean. Labels never leave
//! the machine: they are not part of any request.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;

use super::Score;
use super::context::Item;
use crate::config::{CompiledPolicy, CustomRule, SemanticMode, SemanticRule};
use crate::diagnostic::{RepoPath, RepoPathError, RubricCase, RubricLabel, RubricObserved};
use crate::workspace::Selection;

/// Why `lint-rubric` cannot calibrate the requested rule on the given cases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RubricError {
    /// No rule has this ID.
    UnknownRule(String),
    /// The ID names a built-in rule or a custom rule of another family.
    NotSemantic(String),
    /// A label is missing: both a `--pass` and a `--fail` case are needed.
    MissingLabel,
    /// A `--pass` or `--fail` value is not a path inside the lint root.
    InvalidCase {
        /// Value as given.
        input: String,
        /// Why it is rejected.
        source: RepoPathError,
    },
    /// The same file was given more than once, under one label or both.
    DuplicateCase(RepoPath),
    /// A `diff` rule was calibrated without `--diff-base`.
    NeedsDiffBase,
    /// `--diff-base` was given for a rule of another mode, which reads no change state.
    UnexpectedDiffBase(SemanticMode),
    /// The case is not a lint target: missing, ignored, not included, or unchanged under a
    /// diff base.
    NotATarget(RepoPath),
    /// The rule does not apply to the case.
    Inapplicable(RepoPath),
    /// The rule applies to the case but assembles nothing to judge from it.
    NoItems(RepoPath, SemanticMode),
}

impl fmt::Display for RubricError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownRule(id) => write!(
                f,
                "no rule has the ID `{id}`; `doclint rules` lists every rule"
            ),
            Self::NotSemantic(id) => write!(
                f,
                "`{id}` is not a `[[rules.semantic]]` rule; only semantic rules have criteria \
                 to calibrate"
            ),
            Self::MissingLabel => {
                f.write_str("give at least one `--pass PATH` and one `--fail PATH` case")
            }
            Self::InvalidCase { input, source } => write!(f, "invalid case `{input}`: {source}"),
            Self::DuplicateCase(path) => {
                write!(
                    f,
                    "case `{path}` is given more than once; label each file once"
                )
            }
            Self::NeedsDiffBase => f.write_str(
                "a `diff` rule judges changed hunks; add `--diff-base REV` to calibrate it",
            ),
            Self::UnexpectedDiffBase(mode) => write!(
                f,
                "`--diff-base` only applies to a `diff` rule, and this rule has mode `{mode}`; \
                 remove it"
            ),
            Self::NotATarget(path) => write!(
                f,
                "case `{path}` is not a lint target: it does not exist, is ignored, is outside \
                 `settings.include`, or is unchanged since `--diff-base`"
            ),
            Self::Inapplicable(path) => write!(
                f,
                "the rule does not apply to case `{path}`; check its `files`, `exclude`, and \
                 the kind and scope of the document"
            ),
            Self::NoItems(path, mode) => write!(
                f,
                "case `{path}` gives a `{mode}` rule nothing to judge; pick a document the mode \
                 assembles an input from"
            ),
        }
    }
}

impl Error for RubricError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidCase { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Finds the semantic rule `id` among the compiled custom rules.
pub(crate) fn find_rule<'a>(
    policy: &'a CompiledPolicy,
    id: &str,
) -> Result<(&'a CustomRule, &'a SemanticRule), RubricError> {
    let mut rules = policy.custom_rules.iter();
    match rules.find(|rule| rule.header().id.as_str() == id) {
        Some(custom @ CustomRule::Semantic(rule)) => Ok((custom, rule)),
        Some(_) => Err(RubricError::NotSemantic(id.to_owned())),
        None if policy
            .rule_summaries()
            .iter()
            .any(|row| row.id.as_str() == id) =>
        {
            Err(RubricError::NotSemantic(id.to_owned()))
        }
        None => Err(RubricError::UnknownRule(id.to_owned())),
    }
}

/// Labeled cases keyed by normalized path, so each file carries exactly one label.
pub(crate) type Cases = BTreeMap<RepoPath, RubricLabel>;

/// Normalizes the `--pass` and `--fail` values, requiring one of each and no repeats.
pub(crate) fn labels(pass: &[String], fail: &[String]) -> Result<Cases, RubricError> {
    if pass.is_empty() || fail.is_empty() {
        return Err(RubricError::MissingLabel);
    }
    let labeled = |inputs, label| std::iter::zip(inputs, std::iter::repeat(label));
    let mut cases = Cases::new();
    for (input, label) in labeled(pass, RubricLabel::Pass).chain(labeled(fail, RubricLabel::Fail)) {
        let path = RepoPath::parse(input).map_err(|source| RubricError::InvalidCase {
            input: input.clone(),
            source,
        })?;
        if cases.insert(path.clone(), label).is_some() {
            return Err(RubricError::DuplicateCase(path));
        }
    }
    Ok(cases)
}

/// A `diff` rule needs a diff base, and no other mode accepts one: forwarding it would
/// drop unchanged cases or fail outside a Git work tree for no reason.
pub(crate) fn check_diff_base(
    rule: &SemanticRule,
    diff_base: Option<&str>,
) -> Result<(), RubricError> {
    match (rule.context.mode(), diff_base) {
        (SemanticMode::Diff, None) => Err(RubricError::NeedsDiffBase),
        (SemanticMode::Diff, Some(_)) | (_, None) => Ok(()),
        (mode, Some(_)) => Err(RubricError::UnexpectedDiffBase(mode)),
    }
}

/// Every case must be a lint target the rule applies to.
pub(crate) fn check_targets(
    policy: &CompiledPolicy,
    selection: &Selection,
    rule: &CustomRule,
    cases: &Cases,
) -> Result<(), RubricError> {
    for path in cases.keys() {
        if selection.targets.binary_search(path).is_err() {
            return Err(RubricError::NotATarget(path.clone()));
        }
        if !policy.for_doc(path).custom_applies(rule) {
            return Err(RubricError::Inapplicable(path.clone()));
        }
    }
    Ok(())
}

/// Indexes of the items that count for the case at `path`.
fn items_of<'a>(items: &'a [Item<'_>], path: &'a RepoPath) -> impl Iterator<Item = usize> + 'a {
    let counts = move |item: &Item<'_>| item.file == path || item.also == Some(path);
    let numbered = items.iter().enumerate();
    numbered.filter_map(move |(index, item)| counts(item).then_some(index))
}

/// Every case must give the rule at least one item, or its label could never be observed.
pub(crate) fn check_items(
    rule: &SemanticRule,
    cases: &Cases,
    items: &[Item<'_>],
) -> Result<(), RubricError> {
    let empty = cases
        .keys()
        .find(|path| items_of(items, path).next().is_none());
    match empty {
        Some(path) => Err(RubricError::NoItems(path.clone(), rule.context.mode())),
        None => Ok(()),
    }
}

/// Compares each label with what the finished items decided, in path order.
///
/// `scores` holds one validated score per finished item, a prefix of `items`. A defect
/// settles a case as `fail` even in a stopped run; `pass` needs every item of the case
/// finished.
pub(crate) fn compare(cases: &Cases, items: &[Item<'_>], scores: &[Score]) -> Vec<RubricCase> {
    let compared = cases.iter().map(|(path, expected)| {
        let mut total = 0;
        let mut defective = 0;
        let mut case_scores = Vec::new();
        for index in items_of(items, path) {
            total += 1;
            if let Some(&score) = scores.get(index) {
                defective += usize::from(score.is_defect());
                case_scores.push(score);
            }
        }
        let finished = case_scores.len();
        RubricCase {
            path: path.clone(),
            expected: *expected,
            observed: match (defective > 0, finished == total) {
                (true, _) => RubricObserved::Fail,
                (false, true) => RubricObserved::Pass,
                (false, false) => RubricObserved::Unfinished,
            },
            items: total,
            defects: defective,
            scores: case_scores,
        }
    });
    compared.collect()
}
