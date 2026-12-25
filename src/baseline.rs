//! Occurrence-counted baselines: accepted findings that `doclint check --baseline` hides.
//!
//! A baseline file holds one `code|file|identity` record per accepted finding. Line
//! numbers, messages, and severities are deliberately absent, so moving text around
//! never changes what a baseline covers. The same record may repeat: each repetition
//! hides one occurrence, and further occurrences are reported.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
#[cfg(feature = "native")]
use std::fs;
#[cfg(feature = "native")]
use std::io;
use std::path::{Path, PathBuf};

use crate::diagnostic::{Finding, FindingIdentity, RepoPath, decode_component, encode_component};
use crate::rules::RuleId;

/// What one baseline record names: a rule, a file, and the item inside it.
type Key = (RuleId, RepoPath, FindingIdentity);

/// Where a baseline's text came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaselineOrigin {
    /// A file on disk read by the CLI or native library.
    #[cfg(feature = "native")]
    Disk,
    /// Text supplied directly in an in-memory snapshot check.
    Memory,
}

/// Failure to read, validate, or publish a baseline file.
#[derive(Debug)]
pub enum BaselineError {
    /// The file could not be read as UTF-8 text.
    #[cfg(feature = "native")]
    Read {
        /// Baseline path.
        path: PathBuf,
        /// Underlying failure.
        source: io::Error,
    },
    /// A record is not a canonical `code|file|identity` triple.
    Malformed {
        /// Baseline path or snapshot label.
        path: PathBuf,
        /// Where the baseline text came from.
        origin: BaselineOrigin,
        /// 1-based record (line) number.
        record: usize,
        /// What is wrong with the record.
        detail: String,
    },
    /// The file could not be staged or moved into place.
    #[cfg(feature = "native")]
    Write {
        /// Path that was being written or renamed.
        path: PathBuf,
        /// Underlying failure.
        source: io::Error,
    },
}

impl fmt::Display for BaselineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(feature = "native")]
            Self::Read { path, source } => {
                write!(f, "cannot read baseline `{}`: {source}", path.display())
            }
            Self::Malformed {
                path,
                origin,
                record,
                detail,
            } => match origin {
                #[cfg(feature = "native")]
                BaselineOrigin::Disk => write!(
                    f,
                    "malformed baseline `{}`, record {record}: {detail}; regenerate it with `--write-baseline`",
                    path.display()
                ),
                BaselineOrigin::Memory => write!(
                    f,
                    "malformed baseline `{}`, record {record}: {detail}",
                    path.display()
                ),
            },
            #[cfg(feature = "native")]
            Self::Write { path, source } => {
                write!(f, "cannot write baseline `{}`: {source}", path.display())
            }
        }
    }
}

impl Error for BaselineError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            #[cfg(feature = "native")]
            Self::Read { source, .. } | Self::Write { source, .. } => Some(source),
            Self::Malformed { .. } => None,
        }
    }
}

/// Multiset of accepted findings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Baseline {
    accepted: BTreeMap<Key, usize>,
}

impl Baseline {
    /// Reads and validates the baseline at `path`.
    #[cfg(feature = "native")]
    pub fn read(path: &Path) -> Result<Self, BaselineError> {
        let text = fs::read_to_string(path).map_err(|source| BaselineError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse_for(path, BaselineOrigin::Disk, &text)
    }

    pub(crate) fn from_text(path: &Path, text: &str) -> Result<Self, BaselineError> {
        Self::parse_for(path, BaselineOrigin::Memory, text)
    }

    fn parse_for(path: &Path, origin: BaselineOrigin, text: &str) -> Result<Self, BaselineError> {
        Self::parse(text).map_err(|(record, detail)| BaselineError::Malformed {
            path: path.to_path_buf(),
            origin,
            record,
            detail,
        })
    }

    /// Parses baseline text, naming the 1-based record and defect of the first bad line.
    fn parse(text: &str) -> Result<Self, (usize, String)> {
        let mut accepted: BTreeMap<Key, usize> = BTreeMap::new();
        for (index, line) in text.lines().enumerate() {
            let key = parse_record(line).map_err(|detail| (index + 1, detail))?;
            *accepted.entry(key).or_default() += 1;
        }
        Ok(Self { accepted })
    }

    /// Renders one record per finding, in the order given.
    #[cfg(any(feature = "native", test))]
    pub fn render(findings: &[Finding]) -> String {
        let mut out = String::new();
        for finding in findings {
            out.push_str(finding.code.as_str());
            out.push('|');
            out.push_str(&encode_component(finding.file.as_str()));
            out.push('|');
            out.push_str(&finding.identity.canonical());
            out.push('\n');
        }
        out
    }

    /// Publishes the baseline for `findings` at `path`.
    ///
    /// The records are staged in a sibling file and renamed over `path`, so a failed
    /// write never leaves a truncated baseline behind.
    #[cfg(feature = "native")]
    pub fn write(path: &Path, findings: &[Finding]) -> Result<(), BaselineError> {
        let mut staged = path.as_os_str().to_owned();
        staged.push(format!(".tmp-{}", std::process::id()));
        let staged = PathBuf::from(staged);
        let publish = |from: &Path| -> Result<(), (PathBuf, io::Error)> {
            fs::write(from, Self::render(findings)).map_err(|err| (from.to_path_buf(), err))?;
            fs::rename(from, path).map_err(|err| (path.to_path_buf(), err))
        };
        publish(&staged).map_err(|(path, source)| {
            let _ = fs::remove_file(&staged);
            BaselineError::Write { path, source }
        })
    }

    /// Drops the findings this baseline accepts, keeping the order of the rest.
    ///
    /// Each record hides one occurrence, so `findings` beyond the accepted count of
    /// their key stay reported. Records left over count as stale when `judged` says the
    /// run could have matched an entry of their rule.
    pub fn suppress(
        mut self,
        findings: Vec<Finding>,
        judged: impl Fn(&RuleId) -> bool,
    ) -> Suppressed {
        let reported = findings.len();
        let is_new = |finding: &Finding| {
            let key = (
                finding.code.clone(),
                finding.file.clone(),
                finding.identity.clone(),
            );
            match self.accepted.get_mut(&key) {
                Some(left) if *left > 0 => {
                    *left -= 1;
                    false
                }
                _ => true,
            }
        };
        let remaining: Vec<Finding> = findings.into_iter().filter(is_new).collect();
        Suppressed {
            hidden: reported - remaining.len(),
            stale: self
                .accepted
                .iter()
                .filter(|((rule, _, _), _)| judged(rule))
                .map(|(_, left)| left)
                .sum(),
            remaining,
        }
    }
}

/// What applying a baseline to the findings of a run left.
#[derive(Debug, PartialEq, Eq)]
pub struct Suppressed {
    /// Findings the baseline does not accept, in their original order.
    pub remaining: Vec<Finding>,
    /// Occurrences the baseline hid.
    pub hidden: usize,
    /// Judged records that hid nothing, counting each repetition.
    pub stale: usize,
}

/// Parses one `code|file|identity` record, accepting only the canonical spelling.
fn parse_record(line: &str) -> Result<Key, String> {
    let fields: Vec<&str> = line.split('|').collect();
    let &[code, file, identity] = fields.as_slice() else {
        return Err(format!(
            "expected `code|file|identity`, found {} field(s)",
            fields.len()
        ));
    };
    let code = RuleId::parse(code).map_err(|err| err.to_string())?;
    let decoded = decode_component(file)
        .map_err(|_| format!("file `{file}` is not canonically percent-escaped"))?;
    let path = RepoPath::parse(&decoded).map_err(|err| err.to_string())?;
    if path.as_str() != decoded || encode_component(path.as_str()) != file {
        return Err(format!("file `{file}` is not a normalized repository path"));
    }
    let identity = FindingIdentity::parse_canonical(identity).map_err(|err| err.to_string())?;
    Ok((code, path, identity))
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use super::*;
    use crate::config::Severity;
    use crate::diagnostic::Position;
    use crate::rules::BuiltinRule;
    #[cfg(feature = "native")]
    use crate::testutil::TempTree;

    fn finding(file: &str, line: usize, identity: FindingIdentity) -> Finding {
        let file = RepoPath::parse(file).expect("valid repo path");
        let line = NonZeroUsize::new(line).expect("1-based line");
        Finding::builder(BuiltinRule::Lnk001, Severity::Error, file)
            .position(Position::at(line, NonZeroUsize::MIN))
            .identity(identity)
            .message("broken")
            .remedy("fix")
            .build()
    }

    fn link(target: &str) -> FindingIdentity {
        FindingIdentity::LinkTarget(target.to_owned())
    }

    #[test]
    fn records_round_trip_without_delimiter_collisions() {
        // Each pair differs only by a delimiter and its own escape, in the file or identity.
        let findings = [
            finding("a|b.md", 1, link("x|y")),
            finding("a%7Cb.md", 1, link("x%7Cy")),
            finding("docs/c:d.md", 1, link("p:q")),
            finding("docs/c%3Ad.md", 1, link("p%3Aq")),
            finding("docs/line\nbreak\r.md", 1, link("Ünï 100%")),
        ];
        let text = Baseline::render(&findings);
        assert_eq!(
            text.lines().collect::<Vec<_>>(),
            [
                "LNK001|a%7Cb.md|link:x%7Cy",
                "LNK001|a%257Cb.md|link:x%257Cy",
                "LNK001|docs/c%3Ad.md|link:p%3Aq",
                "LNK001|docs/c%253Ad.md|link:p%253Aq",
                "LNK001|docs/line%0Abreak%0D.md|link:Ünï 100%25",
            ]
        );
        let baseline = Baseline::parse(&text).expect("canonical records");
        assert_eq!(baseline.accepted.len(), findings.len());
        let applied = baseline.suppress(findings.to_vec(), |_| true);
        assert_eq!((applied.remaining, applied.stale), (Vec::new(), 0));
        assert_eq!(Baseline::parse(""), Ok(Baseline::default()));
    }

    #[test]
    fn each_record_hides_one_occurrence_wherever_it_moved() {
        let saved = [finding("a.md", 3, link("gone.md"))];
        let baseline = Baseline::parse(&Baseline::render(&saved)).expect("baseline");
        let other_rule = Finding {
            code: BuiltinRule::Lnk002.into(),
            ..finding("a.md", 3, link("gone.md"))
        };
        let current = vec![
            finding("a.md", 40, link("gone.md")),
            finding("a.md", 41, link("gone.md")),
            other_rule,
            finding("b.md", 3, link("gone.md")),
            finding("a.md", 3, link("other.md")),
        ];
        // The moved occurrence is accepted; its duplicate and every other key stay.
        assert_eq!(
            baseline.suppress(current.clone(), |_| true),
            Suppressed {
                remaining: current[1..].to_vec(),
                hidden: 1,
                stale: 0,
            }
        );
    }

    #[test]
    fn unmatched_repetitions_of_judged_rules_are_stale() {
        let baseline = Baseline::parse(
            "LNK001|a.md|link:gone.md\nLNK001|a.md|link:gone.md\nLNK001|z.md|link:gone.md\n\
             tone|a.md|doc\ntone|a.md|doc\n",
        )
        .expect("baseline");
        let counts = |findings: Vec<Finding>, judged: fn(&RuleId) -> bool| {
            let applied = baseline.clone().suppress(findings, judged);
            assert_eq!(applied.remaining, []);
            (applied.hidden, applied.stale)
        };
        let matched = vec![finding("a.md", 1, link("gone.md"))];
        assert_eq!(counts(matched.clone(), |_| true), (1, 4));
        assert_eq!(
            counts(matched.clone(), |rule| rule.as_str() != "tone"),
            (1, 2)
        );
        assert_eq!(counts(matched, |_| false), (1, 0));
        assert_eq!(counts(Vec::new(), |_| true), (0, 5));
    }

    #[test]
    fn malformed_records_are_rejected_with_their_record_number() {
        for (text, expected) in [
            ("LNK001|a.md", "found 2 field(s)"),
            ("LNK001|a.md|doc|extra", "found 4 field(s)"),
            ("LNK001|a.md|doc\n\n", "found 1 field(s)"),
            ("ALL|a.md|doc", "reserved"),
            ("LNK001||doc", "must not be empty"),
            ("LNK001|../a.md|doc", "escapes the repository root"),
            ("LNK001|./a.md|doc", "not a normalized repository path"),
            ("LNK001|a%7cb.md|doc", "not canonically percent-escaped"),
            ("LNK001|c:d.md|doc", "not canonically percent-escaped"),
            ("LNK001|a.md|link", "number of fields"),
            ("LNK001|a.md|link:x:y", "number of fields"),
            ("LNK001|a.md|nope:x", "unknown finding identity tag"),
            ("LNK001|a.md|doc\r", "unknown finding identity tag"),
        ] {
            let (record, detail) = Baseline::parse(text).expect_err(text);
            assert_eq!(record, text.lines().count(), "`{text}`");
            assert!(detail.contains(expected), "`{text}`: {detail}");
        }
        let err = Baseline::parse("LNK001|a.md|doc\nLNK001|a.md").expect_err("second record");
        assert_eq!(err.0, 2);
        assert_eq!(
            Baseline::parse("LNK001|a.md|doc\r\nno-todo|a.md|match:TODO\r\n")
                .expect("CRLF line endings")
                .accepted
                .len(),
            2
        );
    }

    #[test]
    #[cfg(feature = "native")]
    fn write_publishes_atomically_and_reports_failures() {
        let tree = TempTree::new("baseline-write");
        let path = tree.path().join("baseline.txt");
        let findings = [finding("a.md", 1, link("x")), finding("a.md", 2, link("x"))];
        Baseline::write(&path, &findings).expect("publish");
        Baseline::write(&path, &findings).expect("replace");
        let read = Baseline::read(&path).expect("read back");
        assert_eq!(read.accepted.values().copied().collect::<Vec<_>>(), [2]);
        let entries = fs::read_dir(tree.path()).expect("list").count();
        assert_eq!(entries, 1, "no staging file is left behind");

        // A directory at the destination makes the final rename fail.
        let blocked = tree.path().join("dir");
        fs::create_dir_all(blocked.join("child")).expect("blocking directory");
        let err = Baseline::write(&blocked, &findings).expect_err("rename onto a directory");
        assert!(matches!(&err, BaselineError::Write { path, .. } if *path == blocked));
        assert_eq!(fs::read_dir(tree.path()).expect("list").count(), 2);
        let missing = tree.path().join("missing/baseline.txt");
        assert!(matches!(
            Baseline::write(&missing, &findings),
            Err(BaselineError::Write { .. })
        ));

        tree.write("bad.txt", "LNK001|a.md\n");
        let err = Baseline::read(&tree.path().join("bad.txt")).expect_err("malformed");
        assert!(err.to_string().contains("bad.txt`, record 1: expected"));
        assert!(err.to_string().contains("--write-baseline"));
        assert!(matches!(
            Baseline::read(&missing),
            Err(BaselineError::Read { .. })
        ));
    }
}
