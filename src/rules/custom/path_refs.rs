//! `[[rules.path_refs]]`: backticked repository paths must exist.
//!
//! [`collect`] gathers the references of one document; [`settle`] then answers all of
//! them with one existence check per distinct path and batched Git ignore queries only
//! when a referenced path is missing, mismatched, or unreadable.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{Report, finding};
use crate::config::{PathRefsRule, RuleHeader};
use crate::diagnostic::{Finding, FindingIdentity, Position, RepoPath, RepoPathError, split_name};
#[cfg(feature = "native")]
use crate::git::{GitContext, IgnoreChecker, IgnoreQuery, IgnoreStatus};
use crate::markdown::CodeBlockKind;
use crate::rules::DocContext;
#[cfg(feature = "native")]
use crate::rules::MAX_SUGGESTIONS;
use crate::rules::links::{CandidateKind, MovedCandidates};
use crate::workspace::{PathIndex, PathKind, WorkspaceError};

/// Initial per-target candidate cap for the first `git check-ignore` batch.
///
/// Must exceed [`crate::rules::MAX_SUGGESTIONS`] so normal runs settle in one batch while preventing
/// thousands of fuzzy matches from being piped to Git up front.
#[cfg(feature = "native")]
const INITIAL_CANDIDATE_BATCH: usize = 16;

/// One written path reference waiting for its existence check.
pub(super) struct Site<'a> {
    header: &'a RuleHeader,
    file: &'a RepoPath,
    position: Position,
    /// The reference as written in the document.
    written: &'a str,
    /// Repository path it names, after any `prefix_roots` shorthand is expanded.
    target: RepoPath,
    spelling: Spelling,
}

/// What the spelling of a reference says it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Spelling {
    /// The last segment has an extension: a file.
    File,
    /// No extension, in a path that is explicit about being one (`./bin/tool`, or below
    /// a shorthand): a file or a directory.
    Either,
    /// No extension, and only a `/` suggests a path, as in `bin/tool` but also `N/A`,
    /// `origin/main`, and `text/html`: a file or a directory when its first component
    /// is an existing directory, and otherwise no reference at all.
    Unanchored,
    /// A trailing `/`, or a shorthand on its own: a directory.
    Directory,
}

/// What a code span or fence word refers to, when it is spelled like a repository path.
enum Reference<'a> {
    /// A path inside the lint root.
    Path {
        target: RepoPath,
        spelling: Spelling,
    },
    /// A path that climbs out of the shorthand's directory, or out of the lint root.
    Escapes(Option<&'a RepoPath>),
}

/// Gathers the path references of one document: its inline code spans, plus the words of
/// fenced blocks whose info string carries one of the rule's `fenced_flags`.
///
/// A reference that climbs out of its root is reported here, before any Git or disk
/// query; every other reference becomes a [`Site`].
pub(super) fn collect<'a>(
    ctx: &DocContext<'a>,
    rule: &'a PathRefsRule,
    sites: &mut Vec<Site<'a>>,
    findings: &mut Vec<Finding>,
) {
    let (source, parsed) = (ctx.doc.source.as_str(), &ctx.doc.parsed);
    let spans = parsed.inline_code.iter();
    let mut words: Vec<(usize, &str)> = spans
        .map(|span| {
            let code = span.slice(source).trim_matches('`').trim();
            (span.bytes.start, code)
        })
        .collect();
    for block in &parsed.code_blocks {
        let CodeBlockKind::Fenced { info, closed } = &block.kind else {
            continue;
        };
        let mut flags = info.split_whitespace();
        if !flags.any(|flag| rule.fenced_flags.contains(flag)) {
            continue;
        }
        let mut line_start = block.span.bytes.start;
        let lines: Vec<(usize, &str)> = block
            .span
            .slice(source)
            .split_inclusive('\n')
            .map(|line| {
                let start = line_start;
                line_start += line.len();
                (start, line)
            })
            .collect();
        // Everything between the opening fence line and the closing one, if there is one.
        let body = lines.len().saturating_sub(1 + usize::from(*closed));
        for &(start, line) in lines.iter().skip(1).take(body) {
            words.extend(split_words(line).map(|(at, word)| (start + at, word)));
        }
    }

    for (offset, written) in words {
        let Some(reference) = classify(written, rule) else {
            continue;
        };
        let position = parsed.line_index.position(source, offset);
        match reference {
            Reference::Path { target, spelling } => sites.push(Site {
                header: &rule.header,
                file: ctx.path,
                position,
                written,
                target,
                spelling,
            }),
            Reference::Escapes(root) => {
                let (out_of, stay) = match root {
                    Some(root) => (format!("`{root}`"), format!("inside `{root}`")),
                    None => (
                        "the lint root".to_owned(),
                        "inside the lint root".to_owned(),
                    ),
                };
                let report = Report {
                    position,
                    identity: FindingIdentity::PathRef(written.to_owned()),
                    message: format!("path `{written}` climbs out of {out_of}"),
                    remedy: format!("write a path that stays {stay}"),
                };
                findings.push(finding(&rule.header, ctx.path, report));
            }
        }
    }
}

/// Whitespace-separated words of `line` with their byte offsets.
fn split_words(line: &str) -> impl Iterator<Item = (usize, &str)> {
    let (mut rest, mut consumed) = (line, 0);
    std::iter::from_fn(move || {
        let word = rest.trim_start();
        let start = consumed + (rest.len() - word.len());
        let len = word.find(char::is_whitespace).unwrap_or(word.len());
        let (word, after) = word.split_at(len);
        (rest, consumed) = (after, start + len);
        (!word.is_empty()).then_some((start, word))
    })
}

/// Decides whether `written` is a repository path reference the rule checks.
///
/// The first matching `prefix_roots` shorthand wins; they are sorted longest first.
/// Otherwise the text must be spelled as a path from the lint root. Placeholders, globs,
/// URLs, and commands are never references. A path without a file extension may be a
/// directory, so it is checked only under `check_dirs`, and unless it ends in `/`,
/// starts with `./`, or uses a shorthand, only once [`settle`] finds its first directory.
fn classify<'a>(written: &str, rule: &'a PathRefsRule) -> Option<Reference<'a>> {
    let mut roots = rule.prefix_roots.iter();
    let shorthand = roots.find_map(|root| Some((&root.root, below(written, &root.prefix)?)));
    let (root, path) = match shorthand {
        Some((root, path)) => (Some(root), path),
        None => (None, written),
    };
    let literal =
        |c: char| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '@' | '+' | '~');
    if !path.chars().all(literal) || path.contains("...") {
        return None;
    }
    if root.is_none() && !starts_at_lint_root(path) {
        return None;
    }
    // A real extension is plain letters and digits, unlike the tail of `text/vnd.x+json`.
    let is_file = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| split_name(name).1.is_some());
    let spelling = if path.is_empty() || path.ends_with('/') {
        Spelling::Directory
    } else if is_file {
        Spelling::File
    } else if root.is_some() || written.starts_with("./") {
        Spelling::Either
    } else {
        Spelling::Unanchored
    };
    if spelling != Spelling::File && !rule.check_dirs {
        return None;
    }
    // The part below a shorthand is normalized on its own, so `..` cannot leave the
    // mapped directory even where the result would still be inside the lint root.
    let target = match (root, RepoPath::parse(path)) {
        (Some(root), Err(RepoPathError::Empty)) => Ok(root.clone()),
        (Some(root), Ok(below)) => root.join(below.as_str()),
        (_, parsed) => parsed,
    };
    match target {
        Ok(target) => Some(Reference::Path { target, spelling }),
        Err(RepoPathError::EscapesRoot(_)) => Some(Reference::Escapes(root)),
        Err(_) => None,
    }
}

/// Text of `written` below the shorthand `prefix`.
///
/// A prefix that does not end in `/` matches only at a path boundary, so `@app` covers
/// `@app` and `@app/main.rs` but never `@app2/main.rs`.
fn below<'a>(written: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = written.strip_prefix(prefix)?;
    if prefix.ends_with('/') || rest.is_empty() {
        return Some(rest);
    }
    rest.strip_prefix('/')
}

/// `true` when `path` is spelled from the lint root: it has a directory part and is no
/// absolute or home path, command-line option, host name, or `path/to/` placeholder.
fn starts_at_lint_root(path: &str) -> bool {
    let Some((first, _)) = path.split_once('/') else {
        return false;
    };
    // `example.com/page.html` is a URL without its scheme; `.github/x.yml` is a path.
    let host_like = first.contains('.') && !first.starts_with('.');
    let rooted_elsewhere = first.is_empty() || first.starts_with(['~', '-']);
    !(rooted_elsewhere || host_like || path.starts_with("path/to/"))
}

/// Reports the gathered references that name nothing, or a file where a directory is
/// spelled.
///
/// Distinct failing, mismatched, or unreadable targets — plus trailing-slash directory
/// spellings where a reference may name a directory, and a bounded initial slice of moved
/// candidates for missing files — are classified with `git check-ignore --stdin -z`.
/// Clean runs where every referenced path exists with a compatible kind invoke no Git
/// subprocess at all. If Git ignores enough candidates to leave fewer than
/// [`crate::rules::MAX_SUGGESTIONS`] suggestions for any non-ignored missing target, follow-up batches
/// reuse the same `gitlinks` snapshot until every remedy is complete. Outside a Git work
/// tree every path is checked and every candidate stands. Only a confirmed absence is a
/// finding; a failed Git or disk query is an error.
pub(super) fn settle(
    index: &PathIndex,
    sites: &[Site<'_>],
    findings: &mut Vec<Finding>,
) -> Result<(), WorkspaceError> {
    let survey = Survey::new(index, sites)?;
    #[cfg(feature = "native")]
    if let Some(root) = index.disk_root() {
        let mut survey = survey;
        let initial = survey.initial_queries();
        if initial.is_empty() {
            return Ok(());
        }
        let git = GitContext::discover(root)?;
        let mut checker = git.as_ref().map(GitContext::ignore_checker);
        if let Some(checker) = &mut checker {
            checker.classify(&initial)?;
            loop {
                let overflow = survey.overflow_queries(index, checker);
                if overflow.is_empty() {
                    break;
                }
                checker.classify(&overflow)?;
            }
        }
        let is_ignored = |path: &RepoPath, as_dir: bool| {
            checker
                .as_ref()
                .is_some_and(|checker| checker.is_ignored(path, as_dir))
        };
        let offered = |candidate: &RepoPath| {
            checker.as_ref().is_none_or(|checker| {
                matches!(
                    checker.status(&IgnoreQuery::path(candidate.clone())),
                    Some(status) if status != IgnoreStatus::Ignored
                )
            })
        };

        return report_sites(survey, findings, is_ignored, offered);
    }
    report_sites(survey, findings, |_, _| false, |_| true)
}

fn report_sites(
    mut survey: Survey<'_>,
    findings: &mut Vec<Finding>,
    is_ignored: impl Fn(&RepoPath, bool) -> bool,
    offered: impl Fn(&RepoPath) -> bool + Copy,
) -> Result<(), WorkspaceError> {
    let nowhere = MovedCandidates::default();
    for site in &survey.sites {
        let (written, target) = (site.written, &site.target);
        if is_ignored(target, false) || (site.may_be_directory() && is_ignored(target, true)) {
            continue;
        }
        if let Some(unknown) = survey.unknown.remove(target) {
            return Err(unknown);
        }
        let kind = survey.kinds.get(target).copied();
        let (problem, remedy) = match (kind, site.spelling) {
            (Some(PathKind::Missing), Spelling::Directory) => (
                "does not exist",
                format!("fix the path, or create the directory `{target}`"),
            ),
            (Some(PathKind::Missing), _) => {
                let moved = survey.moved.get(target).unwrap_or(&nowhere);
                ("does not exist", moved.path_ref_remedy(target, offered))
            }
            (Some(PathKind::File), Spelling::Directory) => (
                "is a file, not a directory",
                "drop the trailing `/`, or name the directory".to_owned(),
            ),
            _ => continue,
        };
        // A shorthand or an unnormalized spelling is shown with the path it names.
        let named = if written.trim_end_matches('/') == target.as_str() {
            String::new()
        } else {
            format!(" (`{target}`)")
        };
        let report = Report {
            position: site.position,
            identity: FindingIdentity::PathRef(written.to_owned()),
            message: format!("path `{written}`{named} {problem}"),
            remedy,
        };
        findings.push(finding(site.header, site.file, report));
    }
    Ok(())
}

impl Site<'_> {
    const fn may_be_directory(&self) -> bool {
        !matches!(self.spelling, Spelling::File)
    }
}

/// What the index and the disk say about the gathered sites: everything [`settle`]
/// learns before it asks Git.
struct Survey<'a> {
    /// The sites that are references: all but the unanchored ones whose first component
    /// is no existing directory.
    sites: Vec<&'a Site<'a>>,
    /// What each distinct target names.
    kinds: BTreeMap<&'a RepoPath, PathKind>,
    /// Targets whose existence could not be determined. One fails the run unless Git
    /// ignores it.
    unknown: BTreeMap<&'a RepoPath, WorkspaceError>,
    /// Where each missing target that may be a file could have moved to.
    moved: BTreeMap<&'a RepoPath, MovedCandidates<'a>>,
}

impl<'a> Survey<'a> {
    /// Looks up each distinct first directory and each distinct target once, and gathers
    /// the candidates of every missing file.
    ///
    /// Fails when the disk cannot say whether a first directory exists.
    fn new(index: &'a PathIndex, gathered: &'a [Site<'a>]) -> Result<Self, WorkspaceError> {
        let mut first_dirs: BTreeMap<&str, bool> = BTreeMap::new();
        let mut sites = Vec::with_capacity(gathered.len());
        for site in gathered {
            if site.spelling == Spelling::Unanchored {
                let first = site.target.as_str().split('/').next().unwrap_or_default();
                let exists = if let Some(&known) = first_dirs.get(first) {
                    known
                } else {
                    let exists = match RepoPath::parse(first) {
                        Ok(dir) => index.kind(&dir)? == PathKind::Directory,
                        Err(_) => false,
                    };
                    first_dirs.insert(first, exists);
                    exists
                };
                if !exists {
                    continue;
                }
            }
            sites.push(site);
        }

        let (mut kinds, mut unknown) = (BTreeMap::new(), BTreeMap::new());
        let mut missing_files: BTreeSet<&'a RepoPath> = BTreeSet::new();
        for site in &sites {
            let target = &site.target;
            if !kinds.contains_key(target) && !unknown.contains_key(target) {
                match index.kind(target) {
                    Ok(kind) => {
                        kinds.insert(target, kind);
                    }
                    Err(err) => {
                        unknown.insert(target, err);
                    }
                }
            }
            if kinds.get(target) == Some(&PathKind::Missing) && site.spelling != Spelling::Directory
            {
                missing_files.insert(target);
            }
        }
        let missing_list: Vec<&'a RepoPath> = missing_files.into_iter().collect();
        let moved: BTreeMap<&'a RepoPath, MovedCandidates<'a>> = index
            .map_ordered(&missing_list, |&target| {
                let mut candidates = MovedCandidates::same_name_only(index, target);
                if candidates.same_name().is_empty() {
                    candidates.ensure_similar_stems(index, target, CandidateKind::ExactType);
                }
                (target, candidates)
            })
            .into_iter()
            .collect();
        Ok(Self {
            sites,
            kinds,
            unknown,
            moved,
        })
    }

    /// `true` when Git ignore status can change whether `site` emits a finding or error.
    #[cfg(feature = "native")]
    fn site_needs_git(&self, site: &Site<'_>) -> bool {
        self.unknown.contains_key(&site.target)
            || matches!(
                (self.kinds.get(&site.target).copied(), site.spelling),
                (Some(PathKind::Missing), _) | (Some(PathKind::File), Spelling::Directory)
            )
    }

    /// The initial deduplicated ignore batch: every failing, mismatched, or unreadable
    /// target (with its trailing-slash spelling where it may be a directory) plus up to
    /// [`INITIAL_CANDIDATE_BATCH`] candidates for each missing file.
    #[cfg(feature = "native")]
    fn initial_queries(&self) -> Vec<IgnoreQuery> {
        let mut asked: BTreeSet<IgnoreQuery> = BTreeSet::new();
        for site in &self.sites {
            if !self.site_needs_git(site) {
                continue;
            }
            asked.insert(IgnoreQuery::path(site.target.clone()));
            if site.may_be_directory() {
                asked.insert(IgnoreQuery::dir(site.target.clone()));
            }
        }
        for candidates in self.moved.values() {
            let initial = if candidates.same_name().is_empty() {
                candidates.similar_stem().unwrap_or(&[])
            } else {
                candidates.same_name()
            };
            asked.extend(
                initial
                    .iter()
                    .take(INITIAL_CANDIDATE_BATCH)
                    .map(|path| IgnoreQuery::path((*path).clone())),
            );
        }
        asked.into_iter().collect()
    }

    /// Next ignore batch for any non-ignored missing file that still has fewer than
    /// [`crate::rules::MAX_SUGGESTIONS`] verified non-ignored candidates and unchecked candidates left.
    #[cfg(feature = "native")]
    fn overflow_queries(
        &mut self,
        index: &'a PathIndex,
        checker: &IgnoreChecker<'_>,
    ) -> Vec<IgnoreQuery> {
        let mut active_missing: BTreeSet<&'a RepoPath> = BTreeSet::new();
        for site in &self.sites {
            if site.spelling == Spelling::Directory
                || self.kinds.get(&site.target) != Some(&PathKind::Missing)
            {
                continue;
            }
            let ignored = checker.is_ignored(&site.target, false)
                || (site.may_be_directory() && checker.is_ignored(&site.target, true));
            if !ignored {
                active_missing.insert(&site.target);
            }
        }

        let is_unchecked =
            |path: &RepoPath| checker.status(&IgnoreQuery::path(path.clone())).is_none();

        let mut asked: BTreeSet<IgnoreQuery> = BTreeSet::new();
        for target in active_missing {
            let Some(candidates) = self.moved.get_mut(target) else {
                continue;
            };
            let same_eligible = settled_eligible(candidates.same_name(), checker);
            if same_eligible >= MAX_SUGGESTIONS {
                continue;
            }
            let mut has_unchecked_same = false;
            for path in candidates.same_name() {
                if is_unchecked(path) {
                    asked.insert(IgnoreQuery::path((*path).clone()));
                    has_unchecked_same = true;
                }
            }
            if has_unchecked_same || same_eligible > 0 {
                continue;
            }

            let newly_loaded = candidates.similar_stem().is_none();
            let similar = candidates.ensure_similar_stems(index, target, CandidateKind::ExactType);
            let similar_eligible = settled_eligible(similar, checker);
            if similar_eligible >= MAX_SUGGESTIONS {
                continue;
            }
            let unchecked = similar.iter().copied().filter(|path| is_unchecked(path));
            if newly_loaded {
                asked.extend(
                    unchecked
                        .take(INITIAL_CANDIDATE_BATCH)
                        .map(|path| IgnoreQuery::path(path.clone())),
                );
            } else {
                asked.extend(unchecked.map(|path| IgnoreQuery::path(path.clone())));
            }
        }
        asked.into_iter().collect()
    }
}

/// Counts verified non-ignored candidates in the leading contiguous classified prefix of
/// `candidates`, stopping at the first unchecked candidate so lower-ranked files already
/// classified for another target cannot cut off higher-ranked unchecked ones.
#[cfg(feature = "native")]
fn settled_eligible(candidates: &[&RepoPath], checker: &IgnoreChecker<'_>) -> usize {
    let mut eligible = 0;
    for path in candidates {
        match checker.status(&IgnoreQuery::path((*path).clone())) {
            Some(IgnoreStatus::Ignored) => {}
            Some(_) => {
                eligible += 1;
                if eligible >= MAX_SUGGESTIONS {
                    break;
                }
            }
            None => break,
        }
    }
    eligible
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CustomRule, compile_for_test};
    #[cfg(feature = "native")]
    use crate::testutil::TempTree;
    #[cfg(feature = "native")]
    use crate::workspace::{Selection, SelectionRequest};

    fn rule(body: &str) -> PathRefsRule {
        let config = format!("[[rules.path_refs]]\nid = 'paths'\n{body}");
        let mut rules = compile_for_test(&config).expect("compile").custom_rules;
        match rules.remove(0) {
            CustomRule::PathRefs(rule) => rule,
            other => panic!("expected a path_refs rule, got {other:?}"),
        }
    }

    /// `file <path>`, `either <path>`, `unanchored <path>`, `dir <path>`, `escapes`, or
    /// `-` for text that is no reference.
    fn show(written: &str, rule: &PathRefsRule) -> String {
        match classify(written, rule) {
            None => "-".to_owned(),
            Some(Reference::Escapes(_)) => "escapes".to_owned(),
            Some(Reference::Path { target, spelling }) => {
                let spelling = match spelling {
                    Spelling::File => "file",
                    Spelling::Either => "either",
                    Spelling::Unanchored => "unanchored",
                    Spelling::Directory => "dir",
                };
                format!("{spelling} {target}")
            }
        }
    }

    #[test]
    fn only_literal_paths_from_the_lint_root_are_references() {
        let files_only = rule("");
        for (written, expected) in [
            ("src/lib.rs", "file src/lib.rs"),
            ("./docs/a.md", "file docs/a.md"),
            (".github/workflows/ci.yml", "file .github/workflows/ci.yml"),
            ("src/../lib.rs", "file lib.rs"),
            ("../outside/a.rs", "escapes"),
            // Bare names, directories, and anything that is not a literal repository path.
            ("lib.rs", "-"),
            ("src/rules", "-"),
            ("src/rules/", "-"),
            ("cargo test src/lib.rs", "-"),
            ("src/**/*.rs", "-"),
            ("docs/<name>.md", "-"),
            ("docs/{slug}.md", "-"),
            ("$HOME/notes/a.md", "-"),
            ("path/to/file.md", "-"),
            ("docs/.../a.md", "-"),
            ("https://example.com/a.md", "-"),
            ("example.com/a.html", "-"),
            ("/etc/hosts.conf", "-"),
            ("~/notes/a.md", "-"),
            ("--config/a.toml", "-"),
            ("std::fs/a.rs", "-"),
            ("application/vnd.api+json", "-"),
            ("", "-"),
        ] {
            assert_eq!(show(written, &files_only), expected, "`{written}`");
        }

        // A trailing `/` or a leading `./` says "path"; a bare `a/b` only might be one.
        let with_dirs = rule("check_dirs = true");
        for (written, expected) in [
            ("src/rules/", "dir src/rules"),
            ("./src/rules", "either src/rules"),
            ("./bin/tool/", "dir bin/tool"),
            ("src/rules", "unanchored src/rules"),
            ("bin/tool", "unanchored bin/tool"),
            ("N/A", "unanchored N/A"),
            ("origin/main", "unanchored origin/main"),
            ("text/html", "unanchored text/html"),
            ("@org/pkg", "unanchored @org/pkg"),
            ("origin/main.rs", "file origin/main.rs"),
            ("rules", "-"),
        ] {
            assert_eq!(show(written, &with_dirs), expected, "`{written}`");
        }
        for noise in ["N/A", "origin/main", "org/repo", "text/html", "@org/pkg"] {
            assert_eq!(show(noise, &files_only), "-", "`{noise}`");
        }
    }

    /// The words of `written` that [`Survey`] keeps as references, and the ignore batch
    /// it plans for them, with a trailing `/` on a directory spelling.
    #[cfg(feature = "native")]
    fn surveyed(
        tree: &TempTree,
        rule: &PathRefsRule,
        written: &[&str],
    ) -> (Vec<String>, Vec<String>) {
        let policy = compile_for_test("").expect("compile");
        let selection = Selection::select(tree.path(), &policy, SelectionRequest::default());
        let index = PathIndex::new(tree.path(), selection.expect("selection").inventory);
        let file = RepoPath::parse("doc.md").expect("valid repo path");
        let sites: Vec<Site<'_>> = written
            .iter()
            .filter_map(|&written| match classify(written, rule)? {
                Reference::Path { target, spelling } => Some(Site {
                    header: &rule.header,
                    file: &file,
                    position: Position::Document,
                    written,
                    target,
                    spelling,
                }),
                Reference::Escapes(_) => None,
            })
            .collect();
        let survey = Survey::new(&index, &sites).expect("survey");
        let kept = survey.sites.iter().map(|site| site.written.to_owned());
        let asked = survey.initial_queries().into_iter().map(|query| {
            let slash = if query.as_dir { "/" } else { "" };
            format!("{}{slash}", query.path)
        });
        (kept.collect(), asked.collect())
    }

    #[test]
    #[cfg(feature = "native")]
    fn slash_noise_is_dropped_and_only_missing_or_mismatched_sites_query_git() {
        let tree = TempTree::new("path-refs-survey");
        for file in [
            "src/lib.rs",
            "src/rules/mod.rs",
            "docs/notes.md",
            "docs/rules.md",
            "lib/notes.md",
        ] {
            tree.write(file, "");
        }
        std::fs::create_dir(tree.path().join("empty")).expect("create empty directory");
        let rule = rule("check_dirs = true");
        let written = [
            "src/rules",
            "empty/sub",
            "src/notes.md",
            "./gone/dir",
            "gone/",
            "N/A",
            "origin/main",
            "org/repo",
            "text/html",
            "@org/pkg",
        ];
        let (kept, asked) = surveyed(&tree, &rule, &written);
        // A bare `a/b` is a reference only below an existing first directory, which an
        // empty one is too; an explicit spelling is one even when nothing exists.
        assert_eq!(kept, written[..5]);
        // `src/rules` exists as a directory, so neither it nor `docs/rules.md` is sent
        // to Git. Only missing or mismatched targets and their initial candidates are.
        assert_eq!(
            asked,
            [
                "docs/notes.md",
                "empty/sub",
                "empty/sub/",
                "gone",
                "gone/",
                "gone/dir",
                "gone/dir/",
                "lib/notes.md",
                "src/notes.md",
            ]
        );
        // Existing valid references alone produce an empty Git batch (0 subprocesses).
        let (kept, asked) = surveyed(&tree, &rule, &["src/lib.rs", "src/rules", "./src/rules/"]);
        assert_eq!(kept, ["src/lib.rs", "src/rules", "./src/rules/"]);
        assert!(asked.is_empty(), "clean refs must not query Git: {asked:?}");
        // With nothing left to ask about, nothing is surveyed at all.
        let (kept, asked) = surveyed(&tree, &rule, &["N/A", "text/html"]);
        assert_eq!((kept.len(), asked.len()), (0, 0));
    }

    #[test]
    #[cfg(feature = "native")]
    fn cross_extension_and_extensionless_targets_do_not_pull_unrelated_candidates() {
        let tree = TempTree::new("path-refs-survey-extension-filter");
        for file in [
            "src/diagnostic.rs",
            "src/workspace/index.rs",
            "docs/dist.md",
            "site/index.html",
        ] {
            tree.write(file, "");
        }
        let rule = rule("check_dirs = true");
        let (kept, asked) = surveyed(&tree, &rule, &["./dist", "about/index.html"]);
        assert_eq!(kept, ["./dist", "about/index.html"]);
        // Only same-name `site/index.html` is added to the ignore batch; neither
        // `src/diagnostic.rs`, `docs/dist.md`, nor `src/workspace/index.rs` is queried.
        assert_eq!(
            asked,
            ["about/index.html", "dist", "dist/", "site/index.html"]
        );
    }

    #[test]
    fn prefix_roots_pick_the_longest_prefix_at_a_path_boundary() {
        let roots = "check_dirs = true\n[rules.path_refs.prefix_roots]\n\
                     '@app' = 'packages/app/src'\n'@app/ui/' = 'packages/ui'\n'~lib/' = 'lib'\n";
        let rule = rule(roots);
        for (written, expected) in [
            ("@app/main.rs", "file packages/app/src/main.rs"),
            ("@app/ui/button.rs", "file packages/ui/button.rs"),
            ("@app/ui/", "dir packages/ui"),
            ("@app", "dir packages/app/src"),
            ("@app/", "dir packages/app/src"),
            ("@app/widgets", "either packages/app/src/widgets"),
            ("~lib/x.rs", "file lib/x.rs"),
            // `@app2` shares the text of the prefix, not the path boundary.
            ("@app2/main.rs", "file @app2/main.rs"),
            ("@app2", "-"),
            // `..` may not leave the mapped directory, even for a path inside the root.
            ("@app/../other/main.rs", "escapes"),
            ("@app/ui/../../app/src/main.rs", "escapes"),
            ("@app/a/../main.rs", "file packages/app/src/main.rs"),
            ("@app/<name>.rs", "-"),
        ] {
            assert_eq!(show(written, &rule), expected, "`{written}`");
        }
        // Without `check_dirs` a bare shorthand or a directory below it is not checked.
        let files_only = rule_without_dirs(roots);
        assert_eq!(show("@app", &files_only), "-");
        assert_eq!(show("@app/widgets", &files_only), "-");
        assert_eq!(
            show("@app/main.rs", &files_only),
            "file packages/app/src/main.rs"
        );
    }

    fn rule_without_dirs(body: &str) -> PathRefsRule {
        rule(&body.replace("check_dirs = true\n", ""))
    }

    #[test]
    fn words_keep_their_byte_offsets() {
        let words: Vec<(usize, &str)> = split_words("  é src/a.rs\tb \n").collect();
        assert_eq!(words, [(2, "é"), (5, "src/a.rs"), (14, "b")]);
        assert_eq!(split_words(" \n").count(), 0);
    }
}
