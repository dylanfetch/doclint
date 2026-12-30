//! `doclint lint-rubric`: validates labeled cases before anything is sent and compares
//! what a rule's criteria decide with what each case was labeled.
//!
//! A case is one lint target, or one entry of a case file ([`super::cases`]). A round
//! observes it as `fail` when at least one of its items is judged defective and as `pass`
//! when all of them are judged clean. Labels never leave the machine: they are not part of
//! any request.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use super::context::Item;
use super::{Rounds, Score};
use crate::config::{CompiledPolicy, CustomRule, SemanticMode, SemanticRule};
use crate::diagnostic::{
    RepoPath, RepoPathError, RubricCase, RubricLabel, RubricObserved, RubricSubject,
};
use crate::workspace::{Selection, SelectionRequest, WorkspaceError};

/// Why `lint-rubric` cannot calibrate the requested rule on the given cases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RubricError {
    /// No rule has this ID.
    UnknownRule(String),
    /// The ID names a built-in rule or a custom rule of another family.
    NotSemantic(String),
    /// `--repeat` names fewer than two rounds.
    TooFewRounds,
    /// A label is missing: both a `pass` and a `fail` case are needed.
    MissingLabel {
        /// Case file, when the labels come from one.
        file: Option<PathBuf>,
    },
    /// A `diff` rule was calibrated without `--diff-base`.
    NeedsDiffBase,
    /// `--diff-base` was given for a rule of another mode, which reads no change state.
    UnexpectedDiffBase(SemanticMode),
    /// `--cases` was given for a rule of a mode without a case file format.
    NoCaseFile(SemanticMode),
    /// The case file cannot be read or is not TOML of the expected keys and types.
    CaseFile {
        /// The file as given.
        path: PathBuf,
        /// Why, with the position when the parser knows it.
        detail: String,
    },
    /// Cases that cannot be judged, all of those found at the same stage of validation.
    Unusable {
        /// Case file, when the cases come from one.
        file: Option<PathBuf>,
        /// What is wrong with the first one.
        first: CaseError,
        /// What is wrong with the others.
        rest: Vec<CaseError>,
    },
}

/// Why one labeled case cannot be judged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaseError {
    /// A `--pass` or `--fail` value is not a path inside the lint root.
    InvalidPath {
        /// Value as given.
        input: String,
        /// Why it is rejected.
        source: RepoPathError,
    },
    /// The same file was given more than once, under one label or both.
    Duplicate(RepoPath),
    /// The case is not a lint target: missing, ignored, not included, or unchanged under a
    /// diff base.
    NotATarget(RepoPath),
    /// The rule does not apply to the case.
    Inapplicable(RepoPath),
    /// The rule applies to the case but assembles nothing to judge from it.
    NoItems(RepoPath, SemanticMode),
    /// A case of a case file is malformed or gives nothing to judge.
    Shape {
        /// The case, by name or else by number.
        case: String,
        /// What is wrong with it.
        detail: String,
    },
}

impl fmt::Display for CaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath { input, source } => write!(f, "invalid case `{input}`: {source}"),
            Self::Duplicate(path) => {
                write!(
                    f,
                    "case `{path}` is given more than once; label each file once"
                )
            }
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
            Self::Shape { case, detail } => write!(f, "{case}: {detail}"),
        }
    }
}

impl RubricError {
    /// One error for all `problems`, which must not be empty, of the cases in `file` or on
    /// the command line.
    pub(crate) fn unusable(file: Option<&Path>, problems: Vec<CaseError>) -> Self {
        let file = file.map(Path::to_path_buf);
        let mut problems = problems.into_iter();
        match problems.next() {
            Some(first) => Self::Unusable {
                file,
                first,
                rest: problems.collect(),
            },
            None => Self::MissingLabel { file },
        }
    }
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
            Self::TooFewRounds => f.write_str(
                "invalid `--repeat`: write a number of at least 2; without the flag, every \
                 input is judged once",
            ),
            Self::MissingLabel { file: None } => {
                f.write_str("give at least one `--pass PATH` and one `--fail PATH` case")
            }
            Self::MissingLabel { file: Some(file) } => write!(
                f,
                "case file `{}` needs at least one case with `expect = \"pass\"` and one with \
                 `expect = \"fail\"`",
                file.display()
            ),
            Self::NeedsDiffBase => f.write_str(
                "a `diff` rule judges changed hunks; add `--diff-base REV` to calibrate it",
            ),
            Self::UnexpectedDiffBase(mode) => write!(
                f,
                "`--diff-base` only applies to a `diff` rule, and this rule has mode `{mode}`; \
                 remove it"
            ),
            Self::NoCaseFile(mode) => write!(
                f,
                "`--cases` only applies to a `diff` or `linked_pair` rule, and this rule has \
                 mode `{mode}`; label documents with `--pass PATH` and `--fail PATH` instead"
            ),
            Self::CaseFile { path, detail } => {
                write!(f, "invalid case file `{}`: {detail}", path.display())
            }
            Self::Unusable { file, first, rest } => {
                if let Some(file) = file {
                    write!(f, "invalid case file `{}`: ", file.display())?;
                }
                if rest.is_empty() {
                    return first.fmt(f);
                }
                write!(f, "{} problems with the cases:", rest.len() + 1)?;
                let mut problems = std::iter::once(first).chain(rest);
                problems.try_for_each(|problem| write!(f, "\n  - {problem}"))
            }
        }
    }
}

impl Error for RubricError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Unusable {
                first: CaseError::InvalidPath { source, .. },
                ..
            } => Some(source),
            _ => None,
        }
    }
}

/// Rounds of a run with this `--repeat` value.
pub(crate) fn rounds(repeat: Option<u32>) -> Result<Rounds, RubricError> {
    match repeat.map(NonZeroU32::new) {
        None => Ok(Rounds::Once),
        Some(Some(times)) if times.get() >= 2 => Ok(Rounds::Repeated(times)),
        Some(_) => Err(RubricError::TooFewRounds),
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

/// What is wrong with the unusable cases among [`Cases`], in the same order.
pub(crate) type Problems = BTreeMap<RepoPath, CaseError>;

/// Both labels must occur, or a rule that always gives the same answer would pass.
pub(crate) fn require_both_labels(
    labels: impl Iterator<Item = RubricLabel>,
    file: Option<&Path>,
) -> Result<(), RubricError> {
    let (mut pass, mut fail) = (false, false);
    for label in labels {
        pass |= label == RubricLabel::Pass;
        fail |= label == RubricLabel::Fail;
    }
    if pass && fail {
        return Ok(());
    }
    Err(RubricError::MissingLabel {
        file: file.map(Path::to_path_buf),
    })
}

/// Normalizes the `--pass` and `--fail` values, requiring one of each and no repeats.
pub(crate) fn labels(pass: &[String], fail: &[String]) -> Result<Cases, RubricError> {
    let labeled = |inputs, label| std::iter::zip(inputs, std::iter::repeat(label));
    let labeled = labeled(pass, RubricLabel::Pass).chain(labeled(fail, RubricLabel::Fail));
    require_both_labels(labeled.clone().map(|(_, label)| label), None)?;
    let mut cases = Cases::new();
    let mut problems = Vec::new();
    for (input, label) in labeled {
        match RepoPath::parse(input) {
            Ok(path) => {
                if cases.insert(path.clone(), label).is_some() {
                    problems.push(CaseError::Duplicate(path));
                }
            }
            Err(source) => problems.push(CaseError::InvalidPath {
                input: input.clone(),
                source,
            }),
        }
    }
    if problems.is_empty() {
        Ok(cases)
    } else {
        Err(RubricError::unusable(None, problems))
    }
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

/// Selects the files of `cases`, moving every missing one to `problems`; `None` when no case
/// is left, because an empty list of files would select the whole tree.
pub(crate) fn select(
    root: &Path,
    policy: &CompiledPolicy,
    diff_base: Option<&str>,
    cases: &mut Cases,
    problems: &mut Problems,
) -> Result<Option<Selection>, WorkspaceError> {
    while !cases.is_empty() {
        let files: Vec<String> = cases.keys().map(ToString::to_string).collect();
        let request = SelectionRequest {
            files: &files,
            diff_base,
        };
        match Selection::select(root, policy, request) {
            // `Selection` stops at the first missing file, so the others are selected again
            // without it.
            Err(WorkspaceError::MissingFile { path }) if cases.remove(&path).is_some() => {
                problems.insert(path.clone(), CaseError::NotATarget(path));
            }
            selection => return selection.map(Some),
        }
    }
    Ok(None)
}

/// Moves every case that is no lint target the rule applies to from `cases` to `problems`.
pub(crate) fn check_targets(
    policy: &CompiledPolicy,
    selection: &Selection,
    rule: &CustomRule,
    cases: &mut Cases,
    problems: &mut Problems,
) {
    cases.retain(|path, _| {
        let problem = if selection.targets.binary_search(path).is_err() {
            CaseError::NotATarget(path.clone())
        } else if !policy.for_doc(path).custom_applies(rule) {
            CaseError::Inapplicable(path.clone())
        } else {
            return true;
        };
        problems.insert(path.clone(), problem);
        false
    });
}

/// One labeled case with the items that decide it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Group {
    /// What the report calls the case.
    pub subject: RubricSubject,
    pub expected: RubricLabel,
    /// Indexes of its items, ascending.
    pub items: Vec<usize>,
}

/// Groups `items` by labeled document, in path order. A case without an item is added to
/// `problems` instead, because its label could never be observed.
pub(crate) fn groups(
    rule: &SemanticRule,
    cases: &Cases,
    items: &[Item<'_>],
    problems: &mut Problems,
) -> Vec<Group> {
    let mut groups = Vec::with_capacity(cases.len());
    for (path, &expected) in cases {
        let counts = |item: &Item<'_>| item.file == path || item.also == Some(path);
        let numbered = items.iter().enumerate();
        let own: Vec<usize> = numbered
            .filter_map(|(index, item)| counts(item).then_some(index))
            .collect();
        if own.is_empty() {
            let problem = CaseError::NoItems(path.clone(), rule.context.mode());
            problems.insert(path.clone(), problem);
            continue;
        }
        groups.push(Group {
            subject: RubricSubject::Path(path.clone()),
            expected,
            items: own,
        });
    }
    groups
}

/// Compares the label of each group with what the finished decisions say, in the order of
/// `groups`.
///
/// `scores` holds the finished decisions of a run over `item_count` items, as
/// [`super::Run::scores`] orders them. A defect settles a round as `fail` even in a stopped
/// run; `pass` needs every item of the case finished in that round. A case is settled when
/// all `rounds` agree, or as `mixed` as soon as two of them differ.
pub(crate) fn compare(
    groups: &[Group],
    item_count: usize,
    rounds: Rounds,
    scores: &[Score],
) -> Vec<RubricCase> {
    let chunk = item_count.max(1);
    // Rounds that never started have no chunk and leave their cases unsettled.
    let started: Vec<&[Score]> = scores.chunks(chunk).collect();
    let compared = groups.iter().map(|group| {
        let mut case_scores = Vec::new();
        let (mut passed, mut failed) = (0, 0);
        let mut defects = 0;
        for round in &started {
            let own = group.items.iter().filter_map(|&item| round.get(item));
            let before = case_scores.len();
            case_scores.extend(own.copied());
            let own = case_scores.get(before..).unwrap_or_default();
            let defective = own.iter().filter(|score| score.is_defect()).count();
            defects += defective;
            if defective > 0 {
                failed += 1;
            } else if own.len() == group.items.len() {
                passed += 1;
            }
        }
        RubricCase {
            subject: group.subject.clone(),
            expected: group.expected,
            observed: if passed > 0 && failed > 0 {
                RubricObserved::Mixed
            } else if failed == rounds.count() {
                RubricObserved::Fail
            } else if passed == rounds.count() {
                RubricObserved::Pass
            } else {
                RubricObserved::Unfinished
            },
            items: group.items.len(),
            defects,
            spread: spread(&group.items, &started),
            scores: case_scores,
        }
    });
    compared.collect()
}

/// Largest difference between the scores one of `items` got in the `started` rounds, to six
/// decimals; `None` until one has two. Scores of different items are never compared.
fn spread(items: &[usize], started: &[&[Score]]) -> Option<f64> {
    const DECIMALS: f64 = 1e6;
    let ranges = items.iter().filter_map(|&item| {
        let scores = || started.iter().filter_map(|round| round.get(item));
        let twice = scores().nth(1).is_some();
        let (min, max) = scores().min().zip(scores().max())?;
        twice.then_some(max.get() - min.get())
    });
    let widest = ranges.max_by(f64::total_cmp)?;
    Some((widest * DECIMALS).round() / DECIMALS)
}
