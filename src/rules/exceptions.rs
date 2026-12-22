//! Inline exceptions: hides the findings they excuse and reports the ones that do not
//! work (`EXC001`).

use std::collections::BTreeSet;
use std::num::NonZeroUsize;

use super::BuiltinRule;
use crate::config::CompiledPolicy;
use crate::diagnostic::{Finding, FindingIdentity, Position, RepoPath};
use crate::workspace::{InlineException, LoadedDocs};

/// Full form shown by every `EXC001` remedy.
const FORM: &str = "`<!-- doclint-disable-next-line RULE-ID -- reason -->`";

/// Removes every finding an inline exception excuses, adds `EXC001` for the lint targets
/// it applies to, and returns how many findings were removed.
///
/// `findings` must hold every deterministic finding of the run: an exception that
/// matches none of them is reported as unused. A document that is no target, such as a
/// registry index checked for a changed source, gets its exceptions applied only.
pub(crate) fn apply(
    policy: &CompiledPolicy,
    docs: &LoadedDocs,
    findings: &mut Vec<Finding>,
) -> usize {
    let is_excused = |finding: &mut Finding| {
        let doc = docs.get(&finding.file);
        doc.is_some_and(|doc| doc.exceptions.iter().any(|found| found.covers(finding)))
    };
    let excused: Vec<Finding> = findings.extract_if(.., is_excused).collect();
    let used: BTreeSet<(&RepoPath, &str, NonZeroUsize)> = excused
        .iter()
        .filter_map(|finding| match finding.position {
            Position::At { line, .. } => Some((&finding.file, finding.code.as_str(), line)),
            Position::Document => None,
        })
        .collect();

    for (path, doc) in docs.targets() {
        if doc.exceptions.is_empty() || !policy.for_doc(path).builtin_applies(BuiltinRule::Exc001) {
            continue;
        }
        for exception in &doc.exceptions {
            let is_used = |rule: &str, line| used.contains(&(path, rule, line));
            if let Some((message, remedy)) = problem(exception, is_used) {
                findings.push(
                    Finding::for_builtin(BuiltinRule::Exc001, path.clone())
                        .position(exception.position)
                        .identity(FindingIdentity::TextMatch(exception.text.clone()))
                        .message(message)
                        .remedy(remedy)
                        .build(),
                );
            }
        }
    }
    excused.len()
}

/// Message and remedy for an exception that is malformed or excuses nothing.
fn problem(
    exception: &InlineException,
    is_used: impl Fn(&str, NonZeroUsize) -> bool,
) -> Option<(String, String)> {
    let (rule, line) = match &exception.excuse {
        Ok(excuse) => (excuse.rule.as_str(), excuse.line),
        Err(defect) => {
            return Some((
                format!("malformed exception: {defect}"),
                format!(
                    "write {FORM} as the last thing on the line above the finding, or delete it"
                ),
            ));
        }
    };
    let message = match line {
        Some(line) if is_used(rule, line) => return None,
        Some(line) => format!("exception for `{rule}` excuses nothing on line {line}"),
        None => format!("exception for `{rule}` excuses nothing: no text follows it"),
    };
    let remedy = "delete it, or move it to the line above the finding".to_owned();
    Some((message, remedy))
}
