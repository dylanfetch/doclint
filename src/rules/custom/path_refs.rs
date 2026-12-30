//! `[[rules.path_refs]]`: backticked repository paths must exist.
//!
//! [`collect`] gathers the references of one document; [`settle`] then answers all of
//! them with one existence check per distinct path and batched Git ignore queries only
//! when a referenced path is missing, mismatched, or unreadable. References that
//! `ignore_paths` exempts are settled apart from the others, and only counted.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::ops::Range;

use super::{Report, finding};
use crate::config::{CompiledPolicy, PathRefsRule};
use crate::diagnostic::{Finding, FindingIdentity, Position, RepoPath, RepoPathError, split_name};
#[cfg(feature = "native")]
use crate::git::{GitContext, IgnoreChecker, IgnoreQuery, IgnoreStatus};
use crate::markdown::CodeBlockKind;
#[cfg(feature = "native")]
use crate::rules::MAX_SUGGESTIONS;
use crate::rules::links::{CandidateKind, MovedCandidates};
use crate::rules::{BuiltinRule, DocContext};
#[cfg(feature = "native")]
use crate::workspace::LoadedDocs;
use crate::workspace::{LinkOrigin, PathIndex, PathKind, RepoTarget, WorkspaceError};
use mapping::Mappings;
use words::{CommandWord, command_words, inline_words};

mod mapping;
mod words;

/// Initial per-target candidate cap for the first `git check-ignore` batch.
///
/// Must exceed [`crate::rules::MAX_SUGGESTIONS`] so normal runs settle in one batch while preventing
/// thousands of fuzzy matches from being piped to Git up front.
#[cfg(feature = "native")]
const INITIAL_CANDIDATE_BATCH: usize = 16;

/// One written path reference waiting for its existence check.
pub(super) struct Site<'a> {
    rule: &'a PathRefsRule,
    file: &'a RepoPath,
    position: Position,
    /// The reference as written in the document, apart from a line number or an anchor,
    /// and from the `--flag=` or `@` before it in a command.
    written: &'a str,
    path: NamedPath,
    /// Whether the remedy of a finding here is ever read: no inline exception hides the
    /// finding, and the rule sets no `remedy` of its own.
    shows_remedy: bool,
}

/// What [`collect`] gathers for [`settle`].
#[derive(Default)]
pub(super) struct Gathered<'a> {
    /// References to report when they name nothing.
    sites: Vec<Site<'a>>,
    /// References `ignore_paths` exempts, apart from those an inline exception covers.
    exempted: Vec<Site<'a>>,
    /// Further such references that climb out of their root, which no lookup can excuse.
    exempted_escapes: usize,
}

impl Gathered<'_> {
    pub(super) fn append(&mut self, mut other: Self) {
        self.sites.append(&mut other.sites);
        self.exempted.append(&mut other.exempted);
        self.exempted_escapes += other.exempted_escapes;
    }
}

/// A path inside the lint root that a reference names.
struct NamedPath {
    /// Repository path it names, after any `prefix_roots` shorthand is expanded.
    target: RepoPath,
    /// The other place it may name under `doc_relative`: the same path from the
    /// directory of its document.
    beside: Option<RepoPath>,
    spelling: Spelling,
    /// For text that may be something else than a path: the first directories it may start
    /// from, one of which must exist for it to be a reference. `None` when it surely is one.
    first_dirs: Option<Vec<RepoPath>>,
}

/// The first directory of `path` from the lint root, and from the directory of the document
/// `file` when the path may also start there. A leading `./` names none.
fn first_dirs(path: &str, file: &RepoPath, doc_relative: bool) -> Vec<RepoPath> {
    let first = path.trim_start_matches("./").split('/').next();
    let first = first.unwrap_or_default();
    let beside = doc_relative.then(|| file.resolve_relative(first).ok());
    let from_root = RepoPath::parse(first).ok().into_iter();
    from_root.chain(beside.flatten()).collect()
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
    /// `origin/main`, and `text/html`: a file or a directory, if it is a reference at all
    /// (see [`NamedPath::first_dirs`]).
    Unanchored,
    /// A trailing `/`, or a shorthand on its own: a directory.
    Directory,
}

impl Spelling {
    /// `true` when something of `kind` satisfies a reference spelled this way.
    const fn accepts(self, kind: PathKind) -> bool {
        match kind {
            PathKind::Missing => false,
            PathKind::File => !matches!(self, Self::Directory),
            PathKind::Directory => true,
        }
    }
}

/// What a code span or a word of a command refers to, when it is spelled like a repository path.
enum Reference<'a> {
    /// A path inside the lint root.
    Path(NamedPath),
    /// A path that climbs out of the shorthand's directory, or out of the lint root.
    Escapes(Option<&'a RepoPath>),
}

/// One reference of a document, before `ignore_paths` applies.
struct Written<'a> {
    /// Byte offset of the code span, or of the word in a fence or an inline command.
    offset: usize,
    /// See [`Site::written`].
    text: &'a str,
    reference: Reference<'a>,
}

/// `written` as `ignore_paths` sees it: without a leading `./`.
fn exemptible(written: &str) -> &str {
    written.strip_prefix("./").unwrap_or(written)
}

/// The path references of one document, exempted ones included: its inline code spans,
/// plus the words of fenced blocks whose info string carries one of the rule's
/// `fenced_flags`, and with `inline_commands` the words of each span that is no reference
/// as a whole.
fn references<'a>(ctx: &DocContext<'a>, rule: &'a PathRefsRule) -> Vec<Written<'a>> {
    let (source, parsed) = (ctx.doc.source.as_str(), &ctx.doc.parsed);
    let labels = LinkLabels::new(ctx);
    let mut words: Vec<CommandWord<'a>> = Vec::new();
    for span in &parsed.inline_code {
        let (start, slice) = (span.bytes.start, span.slice(source));
        let whole = CommandWord {
            offset: start,
            text: slice.trim_matches('`').trim(),
            needs_first_dir: false,
        };
        let is_reference =
            || classify(without_location(whole.text, rule), ctx.path, rule).is_some();
        if !rule.inline_commands || is_reference() {
            words.push(whole);
            continue;
        }
        let ticks = slice.len() - slice.trim_start_matches('`').len();
        let command = slice.trim_matches('`');
        words.extend(inline_words(command, rule).map(|word| CommandWord {
            offset: start + ticks + word.offset,
            ..word
        }));
    }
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
            words.extend(command_words(line, rule).map(|word| CommandWord {
                offset: start + word.offset,
                ..word
            }));
        }
    }

    let references = words.into_iter().filter_map(|word| {
        let text = without_location(word.text, rule);
        let mut reference = classify(text, ctx.path, rule)?;
        if let Reference::Path(path) = &mut reference
            && word.needs_first_dir
        {
            // As written: a shorthand must not make a path of a package, or hide one.
            path.first_dirs = Some(first_dirs(text, ctx.path, rule.doc_relative));
        }
        let owned = labels.owns(word.offset, text, &reference, rule);
        (!owned).then_some(Written {
            offset: word.offset,
            text,
            reference,
        })
    });
    references.collect()
}

/// Gathers the references of one document, those `ignore_paths` exempts apart from the
/// others.
///
/// A reference that climbs out of its root is reported or counted here, before any Git or
/// disk query; every other reference becomes a [`Site`]. An exempted reference is dropped
/// when an inline exception would hide its finding anyway.
pub(super) fn collect<'a>(
    ctx: &DocContext<'a>,
    rule: &'a PathRefsRule,
    gathered: &mut Gathered<'a>,
    findings: &mut Vec<Finding>,
) {
    let (source, parsed) = (ctx.doc.source.as_str(), &ctx.doc.parsed);
    for found in references(ctx, rule) {
        let written = found.text;
        let position = parsed.line_index.position(source, found.offset);
        let is_exempted = rule.ignore_paths.is_match_str(exemptible(written));
        let is_excused = ctx.doc.excuses(rule.header.id.as_str(), position);
        if is_exempted && is_excused {
            continue;
        }
        match found.reference {
            Reference::Path(path) => {
                let sites = if is_exempted {
                    &mut gathered.exempted
                } else {
                    &mut gathered.sites
                };
                sites.push(Site {
                    rule,
                    file: ctx.path,
                    position,
                    written,
                    path,
                    shows_remedy: !is_excused && rule.header.remedy.is_none(),
                });
            }
            Reference::Escapes(_) if is_exempted => gathered.exempted_escapes += 1,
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

/// The `ignore_paths` globs of one rule that no reference is known to need, in config order.
#[cfg(feature = "native")]
#[derive(Debug, Default)]
pub(crate) struct IdleExemptions<'a> {
    /// Globs that match no reference.
    pub unused: Vec<&'a str>,
    /// Globs that match only text that may be no reference, because this lookup of its
    /// first directory failed.
    pub unknown: Vec<(&'a str, String)>,
}

/// Judges the `ignore_paths` globs of `rule` by the references in `documents`, the loaded
/// documents it runs on. Whether a referenced path exists plays no part.
#[cfg(feature = "native")]
pub(crate) fn idle_exemptions<'a>(
    policy: &CompiledPolicy,
    index: &PathIndex,
    docs: &LoadedDocs,
    rule: &'a PathRefsRule,
    documents: &[&RepoPath],
) -> Result<IdleExemptions<'a>, WorkspaceError> {
    let mut first_dirs = FirstDirs::default();
    let mut used = BTreeSet::new();
    let mut failed: BTreeMap<usize, String> = BTreeMap::new();
    for &path in documents {
        let Some(doc) = docs.get(path) else {
            return Err(WorkspaceError::MissingText(path.clone()));
        };
        let ctx = DocContext::new(policy, index, docs, (path, doc));
        for found in references(&ctx, rule) {
            let globs = rule.ignore_paths.matches_str(exemptible(found.text));
            if globs.iter().all(|glob| used.contains(glob)) {
                continue;
            }
            let anchored = match &found.reference {
                Reference::Path(named) => first_dirs.is_reference(index, named),
                Reference::Escapes(_) => Ok(true),
            };
            match anchored {
                Ok(true) => used.extend(globs),
                Ok(false) => {}
                Err(err) => {
                    for glob in globs {
                        failed.entry(glob).or_insert_with(|| err.to_string());
                    }
                }
            }
        }
    }
    let mut idle = IdleExemptions::default();
    for (position, glob) in rule.ignore_paths.patterns().iter().enumerate() {
        if used.contains(&position) {
            continue;
        }
        match failed.remove(&position) {
            Some(error) => idle.unknown.push((glob, error)),
            None => idle.unused.push(glob),
        }
    }
    Ok(idle)
}

/// The links of one document whose text may hold a code span that names their target.
struct LinkLabels<'a> {
    file: &'a RepoPath,
    links: Vec<(&'a Range<usize>, &'a RepoTarget)>,
    /// Whether `LNK001` reports the missing target of a link in this document.
    missing_reported: bool,
}

impl<'a> LinkLabels<'a> {
    fn new(ctx: &DocContext<'a>) -> Self {
        let links = ctx.doc.links.iter();
        let links = links.filter(|link| link.origin == LinkOrigin::BodyLink);
        let links = links.filter_map(|link| Some((link.bytes(), link.outcome.repo_target()?.0)));
        Self {
            file: ctx.path,
            links: links.collect(),
            missing_reported: ctx.applies(BuiltinRule::Lnk001),
        }
    }

    /// `true` when the code span at `offset` sits in a link to the very place it names,
    /// and checking the link settles the span too: the link's target exists beside the
    /// document, or is missing and reported by `LNK001`.
    fn owns(
        &self,
        offset: usize,
        written: &str,
        reference: &Reference<'_>,
        rule: &PathRefsRule,
    ) -> bool {
        let enclosing = self.links.iter().find(|(span, _)| span.contains(&offset));
        let Some((_, linked)) = enclosing else {
            return false;
        };
        let from_root = match reference {
            Reference::Path(path) => Some(&path.target),
            // `../x.md` may still name a place from the document's directory.
            Reference::Escapes(_) => None,
        };
        // A shorthand names only the place it expands to.
        let beside = if shorthand(written, rule).is_some() {
            None
        } else {
            self.file.resolve_relative(written).ok()
        };
        match linked {
            RepoTarget::Missing(path) => {
                let named = from_root == Some(path) || beside.as_ref() == Some(path);
                named && self.missing_reported
            }
            RepoTarget::File(path) => beside.as_ref() == Some(path) && !written.ends_with('/'),
            RepoTarget::Directory(path) => beside.as_ref() == Some(path),
            RepoTarget::Root | RepoTarget::Generated(_) => false,
        }
    }
}

/// `word` without the place it names inside a file: `:12`, `:12-20`, `:12:5`, or
/// `#anchor`.
///
/// Only a file name with an extension can carry one, so an image tag such as
/// `org/image:12` and a route such as `app/#/users` stay whole. So does a `#123`, which
/// is an issue number as in `org/project.js#123`. A `prefix_roots` shorthand may itself
/// hold a `:` or `#`, so only the text after it is searched.
fn without_location<'a>(word: &'a str, rule: &PathRefsRule) -> &'a str {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let is_lines = |text: &str| {
        let (first, last) = text.split_once(['-', ':']).unwrap_or((text, "0"));
        digits(first) && digits(last)
    };
    let shorthand = shorthand(word, rule);
    let rest = shorthand.map_or(word, |(_, below)| below);
    let path = match rest.split_once('#') {
        Some((path, anchor)) if !anchor.is_empty() && !digits(anchor) => path,
        Some(_) => return word,
        None => match rest.split_once(':') {
            Some((path, lines)) if is_lines(lines) => path,
            _ => return word,
        },
    };
    let explicit = shorthand.is_some() || word.starts_with("./");
    if names_file(path, explicit) {
        &word[..word.len() - rest.len() + path.len()]
    } else {
        word
    }
}

/// `true` when the last segment of `path` has a file extension.
///
/// A real extension is plain letters and digits, unlike the tail of `text/vnd.x+json`.
/// One without a letter is more likely a version, as in `org/model-1.2`, unless the text
/// is `explicit` about being a path.
fn names_file(path: &str, explicit: bool) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let extension = split_name(name).1;
    extension.is_some_and(|ext| explicit || ext.contains(char::is_alphabetic))
}

/// The directory of the `prefix_roots` shorthand `written` uses, and the text below it.
/// They are sorted longest first, so the first match wins.
fn shorthand<'a, 'w>(written: &'w str, rule: &'a PathRefsRule) -> Option<(&'a RepoPath, &'w str)> {
    let mut roots = rule.prefix_roots.iter();
    roots.find_map(|root| Some((&root.root, below(written, &root.prefix)?)))
}

/// Decides whether `written`, found in the document `file`, is a repository path
/// reference the rule checks unless `ignore_paths` exempts it.
///
/// Without a [`shorthand`], the text must be spelled as a path from the lint root.
/// Placeholders, globs, URLs, and commands are never references. A path without a file
/// extension may be a directory, so it is checked only under `check_dirs`, and unless it
/// ends in `/`, starts with `./`, or uses a shorthand, only once [`settle`] finds its
/// first directory.
fn classify<'a>(written: &str, file: &RepoPath, rule: &'a PathRefsRule) -> Option<Reference<'a>> {
    let (root, path) = match shorthand(written, rule) {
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
    let explicit = root.is_some() || written.starts_with("./");
    let spelling = if path.is_empty() || path.ends_with('/') {
        Spelling::Directory
    } else if names_file(path, explicit) {
        Spelling::File
    } else if explicit {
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
    let beside = if rule.doc_relative && root.is_none() {
        match file.resolve_relative(path) {
            // `../` in a top-level directory names the lint root, which always exists.
            Err(RepoPathError::Empty) => return None,
            beside => beside.ok(),
        }
    } else {
        None
    };
    let (target, beside) = match (target, beside) {
        (Ok(target), beside) => {
            let beside = beside.filter(|beside| *beside != target);
            (target, beside)
        }
        // `../x.md` leaves the lint root from there, but not from the document.
        (Err(RepoPathError::EscapesRoot(_)), Some(target)) => (target, None),
        (Err(RepoPathError::EscapesRoot(_)), None) => return Some(Reference::Escapes(root)),
        (Err(_), _) => return None,
    };
    let mut path = NamedPath {
        target,
        beside,
        spelling,
        first_dirs: None,
    };
    if spelling == Spelling::Unanchored {
        let from_document = path.beside.is_some();
        path.first_dirs = Some(first_dirs(path.target.as_str(), file, from_document));
    }
    Some(Reference::Path(path))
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

/// Reports the gathered references that are defective, and returns how many more would be
/// reported if `ignore_paths` did not exempt them.
///
/// The two are looked up apart, so an exempted reference never fails a run.
pub(super) fn settle(
    policy: &CompiledPolicy,
    index: &PathIndex,
    gathered: &Gathered<'_>,
    findings: &mut Vec<Finding>,
) -> Result<usize, WorkspaceError> {
    report(policy, index, &gathered.sites, findings)?;
    Ok(gathered.exempted_escapes + count_exempted(index, &gathered.exempted))
}

/// How many of the `exempted` sites name nothing, or a file where a directory is spelled.
///
/// A site the disk or Git cannot answer for is not counted. Git is asked only about paths
/// that are missing or mismatched.
fn count_exempted<'a>(index: &'a PathIndex, exempted: &'a [Site<'a>]) -> usize {
    let mut first_dirs = FirstDirs::default();
    let is_reference =
        |site: &&'a Site<'a>| matches!(first_dirs.is_reference(index, &site.path), Ok(true));
    let mut lookup = Lookup::new(index, exempted.iter().filter(is_reference).collect());
    // One unreadable path would fail the Git query for all.
    let unknown = &lookup.unknown;
    let is_known = |site: &&Site<'_>| !site.places().any(|place| unknown.contains_key(place));
    lookup.sites.retain(is_known);

    #[cfg(feature = "native")]
    if let Some(root) = index.disk_root() {
        let queries: Vec<IgnoreQuery> = lookup.queries().into_iter().collect();
        if queries.is_empty() {
            return 0;
        }
        let Ok(git) = GitContext::discover(root) else {
            return 0;
        };
        let mut checker = git.as_ref().map(GitContext::ignore_checker);
        if let Some(checker) = &mut checker
            && checker.classify(&queries).is_err()
        {
            return 0;
        }
        return lookup.count_defects(|path, as_dir| {
            checker
                .as_ref()
                .is_some_and(|checker| checker.is_ignored(path, as_dir))
        });
    }
    lookup.count_defects(|_, _| false)
}

/// Reports the `sites` that name nothing, or a file where a directory is spelled.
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
fn report(
    policy: &CompiledPolicy,
    index: &PathIndex,
    sites: &[Site<'_>],
    findings: &mut Vec<Finding>,
) -> Result<(), WorkspaceError> {
    let survey = Survey::new(index, sites)?;
    let mappings = Mappings::new(&policy.settings, index);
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
                let overflow = survey.overflow_queries(index, checker)?;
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

        return report_sites(mappings, survey, findings, is_ignored, offered);
    }
    report_sites(mappings, survey, findings, |_, _| false, |_| true)
}

fn report_sites(
    mut mappings: Mappings<'_>,
    mut survey: Survey<'_>,
    findings: &mut Vec<Finding>,
    is_ignored: impl Fn(&RepoPath, bool) -> bool,
    offered: impl Fn(&RepoPath) -> bool + Copy,
) -> Result<(), WorkspaceError> {
    let nowhere = MovedCandidates::default();
    for site in &survey.lookup.sites {
        let written = site.written;
        let (defect, target) = match survey.lookup.defect(site, &is_ignored) {
            Answer::Fine => continue,
            Answer::Defective(defect, target) => (defect, target),
            Answer::Unknown(place) => match survey.lookup.unknown.remove(place) {
                Some(err) => return Err(err),
                None => continue,
            },
        };
        let (problem, mut remedy) = match defect {
            Defect::Missing if site.path.spelling == Spelling::Directory => (
                "does not exist",
                format!("fix the path, or create the directory `{target}`"),
            ),
            Defect::Missing => {
                let moved = survey.moved.get(target).unwrap_or(&nowhere);
                ("does not exist", moved.path_ref_remedy(target, offered))
            }
            Defect::NotADirectory => (
                "is a file, not a directory",
                "drop the trailing `/`, or name the directory".to_owned(),
            ),
        };
        if defect == Defect::Missing
            && site.shows_remedy
            && let Some(entry) = mappings.entry_for(site)?
        {
            let or = if remedy.ends_with('?') { " Or" } else { ", or" };
            // Writing to a `String` cannot fail.
            let _ = write!(remedy, "{or} map it in `prefix_roots`: `{entry}`");
        }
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
        findings.push(finding(&site.rule.header, site.file, report));
    }
    Ok(())
}

impl Site<'_> {
    const fn may_be_directory(&self) -> bool {
        !matches!(self.path.spelling, Spelling::File)
    }

    /// Every place the reference may name; one that fits is enough.
    fn places(&self) -> impl Iterator<Item = &RepoPath> {
        std::iter::once(&self.path.target).chain(&self.path.beside)
    }
}

/// Whether each first directory asked about exists, looked up once.
#[derive(Default)]
struct FirstDirs(BTreeMap<RepoPath, bool>);

impl FirstDirs {
    /// `true` when `path` is a reference: nothing depends on its first directory, or one
    /// of the [`NamedPath::first_dirs`] exists.
    ///
    /// Fails when the disk cannot say so for one of them and no other exists.
    fn is_reference(
        &mut self,
        index: &PathIndex,
        path: &NamedPath,
    ) -> Result<bool, WorkspaceError> {
        let Some(dirs) = &path.first_dirs else {
            return Ok(true);
        };
        // One confirmed directory is enough, whatever the other lookup says.
        let mut failed = None;
        for dir in dirs {
            let exists = if let Some(&known) = self.0.get(dir) {
                known
            } else {
                match index.kind(dir) {
                    Ok(kind) => {
                        let exists = kind == PathKind::Directory;
                        self.0.insert(dir.clone(), exists);
                        exists
                    }
                    Err(err) => {
                        failed.get_or_insert(err);
                        false
                    }
                }
            };
            if exists {
                return Ok(true);
            }
        }
        failed.map_or(Ok(false), Err)
    }
}

/// Why a reference is reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Defect {
    /// It names nothing.
    Missing,
    /// It names a file and is spelled as a directory.
    NotADirectory,
}

/// Whether a reference is reported.
enum Answer<'a> {
    Fine,
    /// The defect, and the place the reference means.
    Defective(Defect, &'a RepoPath),
    /// The disk could not say what this place names.
    Unknown(&'a RepoPath),
}

/// What the index and the disk say about some sites, before Git is asked.
struct Lookup<'a> {
    /// The sites, except those that fit beside their document.
    sites: Vec<&'a Site<'a>>,
    /// What each distinct target names.
    kinds: BTreeMap<&'a RepoPath, PathKind>,
    /// Targets whose existence could not be determined.
    unknown: BTreeMap<&'a RepoPath, WorkspaceError>,
}

impl<'a> Lookup<'a> {
    /// Looks up each distinct target of `sites`, which must all be references, once.
    fn new(index: &PathIndex, mut sites: Vec<&'a Site<'a>>) -> Self {
        let (mut kinds, mut unknown) = (BTreeMap::new(), BTreeMap::new());
        for site in &sites {
            for place in site.places() {
                if !kinds.contains_key(place) && !unknown.contains_key(place) {
                    match index.kind(place) {
                        Ok(kind) => {
                            kinds.insert(place, kind);
                        }
                        Err(err) => {
                            unknown.insert(place, err);
                        }
                    }
                }
            }
        }
        // A reference that fits beside its document needs no finding, remedy, or Git query.
        sites.retain(|site| {
            let beside = site.path.beside.as_ref().and_then(|place| kinds.get(place));
            !beside.is_some_and(|&kind| site.path.spelling.accepts(kind))
        });
        Self {
            sites,
            kinds,
            unknown,
        }
    }

    /// Whether `site` is reported, given what Git ignores: a path, or with `true` the same
    /// path as a directory.
    fn defect<'s>(
        &self,
        site: &'s Site<'_>,
        is_ignored: &impl Fn(&RepoPath, bool) -> bool,
    ) -> Answer<'s> {
        let (target, spelling) = (&site.path.target, site.path.spelling);
        let kind = self.kinds.get(target).copied();
        if kind.is_some_and(|kind| spelling.accepts(kind)) {
            return Answer::Fine;
        }
        if site.places().any(|place| {
            is_ignored(place, false) || (site.may_be_directory() && is_ignored(place, true))
        }) {
            return Answer::Fine;
        }
        let mut places = site.places();
        if let Some(place) = places.find(|place| self.unknown.contains_key(place)) {
            return Answer::Unknown(place);
        }
        // A file beside the document, spelled as a directory, is what the text means.
        let beside = site.path.beside.as_ref();
        let file_beside = beside.filter(|place| self.kinds.get(place) == Some(&PathKind::File));
        match (kind, file_beside) {
            (Some(PathKind::Missing), Some(place)) => {
                Answer::Defective(Defect::NotADirectory, place)
            }
            (Some(PathKind::Missing), None) => Answer::Defective(Defect::Missing, target),
            _ => Answer::Defective(Defect::NotADirectory, target),
        }
    }

    fn count_defects(&self, is_ignored: impl Fn(&RepoPath, bool) -> bool) -> usize {
        let is_defective =
            |site: &&&Site<'_>| matches!(self.defect(site, &is_ignored), Answer::Defective(..));
        self.sites.iter().filter(is_defective).count()
    }

    /// `true` when Git ignore status can change whether `site` emits a finding or error.
    #[cfg(feature = "native")]
    fn site_needs_git(&self, site: &Site<'_>) -> bool {
        let kind = self.kinds.get(&site.path.target);
        kind.is_none_or(|&kind| !site.path.spelling.accepts(kind))
    }

    /// Every failing, mismatched, or unreadable target, with its trailing-slash spelling
    /// where it may be a directory.
    #[cfg(feature = "native")]
    fn queries(&self) -> BTreeSet<IgnoreQuery> {
        let mut asked = BTreeSet::new();
        for site in &self.sites {
            if !self.site_needs_git(site) {
                continue;
            }
            for place in site.places() {
                asked.insert(IgnoreQuery::path(place.clone()));
                if site.may_be_directory() {
                    asked.insert(IgnoreQuery::dir(place.clone()));
                }
            }
        }
        asked
    }
}

/// Everything [`report`] learns about its sites before it asks Git.
struct Survey<'a> {
    /// The sites that are references: all but those that need an existing first
    /// directory and have none. An unknown target fails the run unless Git ignores it.
    lookup: Lookup<'a>,
    /// Where each missing target that may be a file could have moved to.
    moved: BTreeMap<&'a RepoPath, MovedCandidates<'a>>,
}

impl<'a> Survey<'a> {
    /// Looks up each distinct first directory and each distinct target once, and gathers
    /// the candidates of every missing file.
    ///
    /// Fails when the disk cannot say whether a first directory exists, and no other place
    /// the reference may start from has one.
    fn new(index: &'a PathIndex, gathered: &'a [Site<'a>]) -> Result<Self, WorkspaceError> {
        let mut first_dirs = FirstDirs::default();
        let mut sites = Vec::with_capacity(gathered.len());
        for site in gathered {
            if first_dirs.is_reference(index, &site.path)? {
                sites.push(site);
            }
        }

        let lookup = Lookup::new(index, sites);
        let mut missing_files: BTreeSet<&'a RepoPath> = BTreeSet::new();
        for site in &lookup.sites {
            let NamedPath {
                target, spelling, ..
            } = &site.path;
            if lookup.kinds.get(target) == Some(&PathKind::Missing)
                && *spelling != Spelling::Directory
                && site.shows_remedy
            {
                missing_files.insert(target);
            }
        }
        let missing_list: Vec<&'a RepoPath> = missing_files.into_iter().collect();
        if missing_list.is_empty() {
            return Ok(Self {
                lookup,
                moved: BTreeMap::new(),
            });
        }
        let files = index.full()?;
        let moved: BTreeMap<&'a RepoPath, MovedCandidates<'a>> = index
            .map_ordered(&missing_list, |&target| {
                let mut candidates = MovedCandidates::same_name_only(files, target);
                if candidates.same_name().is_empty() {
                    candidates.ensure_similar_stems(files, target, CandidateKind::ExactType);
                }
                (target, candidates)
            })
            .into_iter()
            .collect();
        Ok(Self { lookup, moved })
    }

    /// The initial deduplicated ignore batch: every failing, mismatched, or unreadable
    /// target (with its trailing-slash spelling where it may be a directory) plus up to
    /// [`INITIAL_CANDIDATE_BATCH`] candidates for each missing file.
    #[cfg(feature = "native")]
    fn initial_queries(&self) -> Vec<IgnoreQuery> {
        let mut asked = self.lookup.queries();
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
    ) -> Result<Vec<IgnoreQuery>, WorkspaceError> {
        let mut active_missing: BTreeSet<&'a RepoPath> = BTreeSet::new();
        for site in &self.lookup.sites {
            if site.path.spelling == Spelling::Directory
                || self.lookup.kinds.get(&site.path.target) != Some(&PathKind::Missing)
            {
                continue;
            }
            let ignored = site.places().any(|place| {
                checker.is_ignored(place, false)
                    || (site.may_be_directory() && checker.is_ignored(place, true))
            });
            if !ignored {
                active_missing.insert(&site.path.target);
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
            let files = index.full()?;
            let similar = candidates.ensure_similar_stems(files, target, CandidateKind::ExactType);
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
        Ok(asked.into_iter().collect())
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

    pub(super) fn rule(body: &str) -> PathRefsRule {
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
        let file = RepoPath::parse("pkg/docs/a.md").expect("valid repo path");
        match classify(written, &file, rule) {
            None => "-".to_owned(),
            Some(Reference::Escapes(_)) => "escapes".to_owned(),
            Some(Reference::Path(NamedPath {
                target, spelling, ..
            })) => {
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
            // A suffix without a letter is a version, unless the text says "path".
            ("org/model-1.14", "-"),
            ("org/model-v1.2", "-"),
            ("./man/tool.1", "file man/tool.1"),
            ("data/train.h5", "file data/train.h5"),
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
            ("org/model-1.14", "unanchored org/model-1.14"),
            ("rules", "-"),
        ] {
            assert_eq!(show(written, &with_dirs), expected, "`{written}`");
        }
        for noise in ["N/A", "origin/main", "org/repo", "text/html", "@org/pkg"] {
            assert_eq!(show(noise, &files_only), "-", "`{noise}`");
        }
    }

    #[test]
    fn a_line_number_or_an_anchor_after_a_file_name_is_dropped() {
        let rule = rule("[rules.path_refs.prefix_roots]\n'pkg:' = 'src'\n'#app' = 'app'");
        for location in [
            ":12", ":12-20", ":12:5", "#setup", "#L12-L20", "#a.b", "#1-intro",
        ] {
            let word = format!("docs/a.md{location}");
            assert_eq!(without_location(&word, &rule), "docs/a.md", "`{word}`");
        }
        // The `:` or `#` of a shorthand starts no suffix, and an explicit path may have an
        // extension without a letter.
        for (word, expected) in [
            ("pkg:/a.rs:12", "pkg:/a.rs"),
            ("#app/a.js#L3", "#app/a.js"),
            ("pkg:/tool.1:12", "pkg:/tool.1"),
            ("./man/tool.1:12", "./man/tool.1"),
        ] {
            assert_eq!(without_location(word, &rule), expected, "`{word}`");
        }
        for word in [
            "pkg:/a.rs",
            "#app/a.js",
            "docs/a.md",
            "docs/a.md:",
            "docs/a.md:x",
            "docs/a.md:12-",
            "docs/a.md:12-x",
            "docs/a.md:1:2:3",
            "docs/a.md#",
            // An issue number, not a place in a file.
            "org/project.js#123",
            // No file extension: an image tag, a branch, a version, a route, a name with `#`.
            "org/image:12",
            "origin/main:3",
            "org/model-1.2:7",
            "app/#/users",
            "docs/#setup",
            "notes/c#.md",
            "https://example.com/a.md:80",
        ] {
            assert_eq!(without_location(word, &rule), word, "`{word}`");
        }
    }

    #[test]
    #[cfg(feature = "native")]
    fn ignored_references_are_matched_as_written() {
        let config = "[[rules.path_refs]]\nid = 'paths'\ncheck_dirs = true\n\
             ignore_paths = ['tools/list', 'src/', 'ops/**', '@app/gen/**', '../up/**']\n\
             [rules.path_refs.prefix_roots]\n'@app' = 'packages/app'";
        let policy = compile_for_test(config).expect("compile");
        let Some(CustomRule::PathRefs(rule)) = policy.custom_rules.first() else {
            panic!("expected a path_refs rule");
        };
        // Whether `collect` gathers `written` to report it, or only to count it.
        let collected = |written: &str| {
            let tree = TempTree::new("path-refs-ignored");
            tree.write("a.md", format!("`{written}`\n"));
            let selection = Selection::select(tree.path(), &policy, SelectionRequest::default());
            let mut selection = selection.expect("selection");
            let inventory = std::mem::take(&mut selection.inventory);
            let index = PathIndex::new(tree.path(), inventory);
            let docs = LoadedDocs::load(&selection, &index, &policy).expect("load");
            let target = docs.targets().next().expect("one document");
            let (mut gathered, mut findings) = (Gathered::default(), Vec::new());
            let ctx = DocContext::new(&policy, &index, &docs, target);
            collect(&ctx, rule, &mut gathered, &mut findings);
            let exempted = gathered.exempted.len() + gathered.exempted_escapes;
            match (gathered.sites.as_slice(), findings.len(), exempted) {
                ([], 0, 1) => "-".to_owned(),
                ([], 1, 0) => "escapes".to_owned(),
                ([site], 0, 0) => site.path.target.to_string(),
                _ => panic!("one reference gives one result: `{written}`"),
            }
        };
        for (written, expected) in [
            ("tools/list", "-"),
            ("tools/lists", "tools/lists"),
            // Only the bare directory is exempt, not what lies below it.
            ("src/", "-"),
            ("./src/", "-"),
            ("src/gone.rs", "src/gone.rs"),
            ("ops/a/run.json", "-"),
            // The shorthand as written, not the directory it stands for.
            ("@app/gen/x.rs", "-"),
            ("packages/app/gen/x.rs", "packages/app/gen/x.rs"),
            ("../up/x.md", "-"),
            ("../other/x.md", "escapes"),
        ] {
            assert_eq!(collected(written), expected, "`{written}`");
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
        let selection = selection.expect("selection");
        let index = PathIndex::new(tree.path(), selection.inventory);
        let file = RepoPath::parse("doc.md").expect("valid repo path");
        let sites: Vec<Site<'_>> = written
            .iter()
            .filter_map(|&written| match classify(written, &file, rule)? {
                Reference::Path(path) => Some(Site {
                    rule,
                    file: &file,
                    position: Position::Document,
                    written,
                    path,
                    shows_remedy: true,
                }),
                Reference::Escapes(_) => None,
            })
            .collect();
        let survey = Survey::new(&index, &sites).expect("survey");
        let kept = survey
            .lookup
            .sites
            .iter()
            .map(|site| site.written.to_owned());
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
}
