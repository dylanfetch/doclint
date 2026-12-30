//! Case files of `doclint lint-rubric --cases`: labeled texts for one `diff` or
//! `linked_pair` rule, with inputs assembled as `check` assembles them, except that
//! Git attributes tied to a directory do not apply, which can change or suppress hunks.
//!
//! Every problem of the shape of a file is collected, so one run names them all. Names and
//! labels never leave the machine, and the paths are only text for the model: nothing is
//! read from them.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use super::ModelId;
use super::context::{Document, Input, Item};
use super::rubric::{CaseError, Group, RubricError, require_both_labels};
use crate::config::{CompiledPolicy, SemanticMode, SemanticRule};
use crate::diagnostic::{Position, RepoPath, RubricLabel, RubricSubject};
use crate::git::{GitError, Hunk, TextPair, text_hunks};
use crate::workspace::LoadedDoc;

/// The file as written. Keys are optional here so that all missing ones are reported at once.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(default)]
    cases: Vec<RawCase>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCase {
    name: Option<String>,
    expect: Option<RubricLabel>,
    path: Option<String>,
    old: Option<String>,
    new: Option<String>,
    source: Option<RawDocument>,
    linked: Option<RawDocument>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDocument {
    path: Option<String>,
    text: Option<String>,
}

/// One valid case of a case file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LabeledCase {
    /// Unique, not blank, and on one line.
    name: String,
    expected: RubricLabel,
    input: CaseInput,
}

/// What a case holds in place of a document of the workspace, by rule mode.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CaseInput {
    /// A change of one document.
    Diff {
        path: RepoPath,
        old: String,
        new: String,
    },
    /// A document and one document it links to.
    LinkedPair {
        source: CaseDocument,
        linked: CaseDocument,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CaseDocument {
    path: RepoPath,
    text: String,
}

/// What the model is asked about for one case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Assembled<'a> {
    /// The hunks Git makes of a `diff` case; several are several inputs.
    Hunks {
        path: &'a RepoPath,
        hunks: Vec<Hunk>,
    },
    /// Both documents of a `linked_pair` case, with valid inline exceptions blanked.
    Pair {
        source: (&'a RepoPath, String),
        linked: (&'a RepoPath, String),
    },
}

/// Refuses the modes no case file exists for.
pub(crate) const fn check_mode(mode: SemanticMode) -> Result<(), RubricError> {
    match mode {
        SemanticMode::Diff | SemanticMode::LinkedPair => Ok(()),
        other => Err(RubricError::NoCaseFile(other)),
    }
}

/// Reads the case file at `path` for a rule of `mode`; a relative `path` starts at the
/// working directory.
pub(crate) fn load(path: &Path, mode: SemanticMode) -> Result<Vec<LabeledCase>, RubricError> {
    let unreadable = |detail: String| RubricError::CaseFile {
        path: path.to_path_buf(),
        detail,
    };
    let source = fs::read_to_string(path)
        .map_err(|error| unreadable(format!("the file cannot be read: {error}")))?;
    let raw: RawFile =
        toml::from_str(&source).map_err(|error| unreadable(error.to_string().trim_end().into()))?;

    let mut problems = Vec::new();
    let mut names = HashSet::new();
    let mut cases = Vec::with_capacity(raw.cases.len());
    for (index, raw) in raw.cases.into_iter().enumerate() {
        cases.extend(compile(raw, index + 1, mode, &mut names, &mut problems));
    }
    if !problems.is_empty() {
        return Err(RubricError::unusable(Some(path), problems));
    }
    require_both_labels(cases.iter().map(|case| case.expected), Some(path))?;
    Ok(cases)
}

/// Checks the shape of the case with this 1-based `number`, adding every problem it has.
fn compile(
    raw: RawCase,
    number: usize,
    mode: SemanticMode,
    names: &mut HashSet<String>,
    problems: &mut Vec<CaseError>,
) -> Option<LabeledCase> {
    let shown = raw.name.as_deref().filter(|name| is_name(name));
    let mut shape = Shape {
        case: shown.map_or_else(|| format!("case {number}"), |name| format!("case `{name}`")),
        problems,
    };
    let name = shape.required("name", raw.name);
    if let Some(name) = &name {
        if !is_name(name) {
            shape.problem(
                "`name` must be one line of text, not blank and without control characters",
            );
        } else if !names.insert(name.clone()) {
            shape.problem("an earlier case has the same `name`");
        }
    }
    let expected = shape.required("expect", raw.expect);
    let input = if mode == SemanticMode::Diff {
        shape.misplaced("source", raw.source.is_some(), mode);
        shape.misplaced("linked", raw.linked.is_some(), mode);
        let path = shape.path("path", raw.path);
        let old = shape.required("old", raw.old);
        let new = shape.required("new", raw.new);
        path.zip(old.zip(new))
            .map(|(path, (old, new))| CaseInput::Diff { path, old, new })
    } else {
        shape.misplaced("path", raw.path.is_some(), mode);
        shape.misplaced("old", raw.old.is_some(), mode);
        shape.misplaced("new", raw.new.is_some(), mode);
        let source = shape.document("source", raw.source);
        let linked = shape.document("linked", raw.linked);
        source
            .zip(linked)
            .map(|(source, linked)| CaseInput::LinkedPair { source, linked })
    };
    Some(LabeledCase {
        name: name?,
        expected: expected?,
        input: input?,
    })
}

fn is_name(name: &str) -> bool {
    !name.trim().is_empty() && !name.contains(char::is_control)
}

/// Collects the shape problems of one case.
struct Shape<'a> {
    /// How a problem names the case.
    case: String,
    problems: &'a mut Vec<CaseError>,
}

impl Shape<'_> {
    fn problem(&mut self, detail: impl Into<String>) {
        self.problems.push(CaseError::Shape {
            case: self.case.clone(),
            detail: detail.into(),
        });
    }

    fn required<T>(&mut self, key: &str, value: Option<T>) -> Option<T> {
        if value.is_none() {
            self.problem(format!("`{key}` is missing"));
        }
        value
    }

    fn misplaced(&mut self, key: &str, present: bool, mode: SemanticMode) {
        if present {
            self.problem(format!(
                "`{key}` does not belong in a case of a `{mode}` rule"
            ));
        }
    }

    fn path(&mut self, key: &str, value: Option<String>) -> Option<RepoPath> {
        let parsed = RepoPath::parse(&self.required(key, value)?);
        parsed
            .map_err(|error| self.problem(format!("invalid `{key}`: {error}")))
            .ok()
    }

    fn document(&mut self, key: &str, value: Option<RawDocument>) -> Option<CaseDocument> {
        let raw = self.required(key, value)?;
        let path = self.path(&format!("{key}.path"), raw.path);
        let text = self.required(&format!("{key}.text"), raw.text);
        path.zip(text)
            .map(|(path, text)| CaseDocument { path, text })
    }
}

/// Makes the inputs of `cases` as `check` would, one entry per case. `root` is where Git
/// finds the attributes of a repository.
pub(crate) fn assemble<'a>(
    root: &Path,
    policy: &CompiledPolicy,
    cases: &'a [LabeledCase],
) -> Result<Vec<Assembled<'a>>, GitError> {
    let pairs: Vec<TextPair<'_>> = cases
        .iter()
        .filter_map(|case| match &case.input {
            CaseInput::Diff { path, old, new } => Some(TextPair {
                name: path.file_name(),
                old,
                new,
            }),
            CaseInput::LinkedPair { .. } => None,
        })
        .collect();
    let mut hunks = text_hunks(root, &pairs)?.into_iter();
    let blanked = |document: &'a CaseDocument| {
        let CaseDocument { path, text } = document;
        (path, LoadedDoc::unlinked(path, text.clone(), policy).source)
    };
    let assembled = cases.iter().map(|case| match &case.input {
        CaseInput::Diff { path, .. } => Assembled::Hunks {
            path,
            hunks: hunks.next().unwrap_or_default(),
        },
        CaseInput::LinkedPair { source, linked } => Assembled::Pair {
            source: blanked(source),
            linked: blanked(linked),
        },
    });
    Ok(assembled.collect())
}

/// Fails with every case that gives the model nothing to judge.
pub(crate) fn check_inputs(
    file: &Path,
    cases: &[LabeledCase],
    assembled: &[Assembled<'_>],
) -> Result<(), RubricError> {
    let mut problems = Vec::new();
    for (case, input) in cases.iter().zip(assembled) {
        let mut empty = |detail: &str| {
            problems.push(CaseError::Shape {
                case: format!("case `{}`", case.name),
                detail: format!("{detail}, so there is nothing to judge"),
            });
        };
        match input {
            Assembled::Hunks { hunks, .. } if hunks.is_empty() => {
                empty("Git finds no changed line between `old` and `new`");
            }
            Assembled::Hunks { .. } => {}
            Assembled::Pair { source, linked } => {
                for (key, (_, text)) in [("source", source), ("linked", linked)] {
                    if text.trim().is_empty() {
                        empty(&format!("`{key}.text` is blank"));
                    }
                }
            }
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(RubricError::unusable(Some(file), problems))
    }
}

/// Items of all cases, judged under `rule` by `model`, and the group of each case, both in
/// file order.
pub(crate) fn items<'a>(
    rule: &'a SemanticRule,
    model: &'a ModelId,
    cases: &'a [LabeledCase],
    assembled: &'a [Assembled<'a>],
) -> (Vec<Item<'a>>, Vec<Group>) {
    let mut items = Vec::new();
    let mut groups = Vec::with_capacity(cases.len());
    for (case, assembled) in cases.iter().zip(assembled) {
        let first = items.len();
        let item = |file: &'a RepoPath, input| Item {
            rule,
            model,
            file,
            also: None,
            position: Position::Document,
            // Paths may repeat, so the name is what identifies a failed item.
            subject: case.name.clone(),
            input,
        };
        match assembled {
            Assembled::Hunks { path, hunks } => items.extend(hunks.iter().map(|hunk| {
                let input = Input::Diff {
                    path,
                    comparison: hunk.comparison.as_str(),
                    patch: &hunk.patch,
                };
                item(path, input)
            })),
            Assembled::Pair { source, linked } => {
                let input = Input::LinkedPair {
                    source: Document::new(source.0, &source.1),
                    linked: Document::new(linked.0, &linked.1),
                };
                items.push(item(source.0, input));
            }
        }
        groups.push(Group {
            subject: RubricSubject::Name(case.name.clone()),
            expected: case.expected,
            items: (first..items.len()).collect(),
        });
    }
    (items, groups)
}
