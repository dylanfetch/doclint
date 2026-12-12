//! `[[rules.path_refs]]`: backticked repository paths must exist.
//!
//! [`collect`] gathers the references of one document; [`settle`] then answers all of
//! them with one batched Git ignore query and one existence check per distinct path.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{Report, finding};
use crate::config::{PathRefsRule, RuleHeader};
use crate::diagnostic::{Finding, FindingIdentity, Position, RepoPath, RepoPathError};
use crate::git::{GitContext, IgnoreStatus};
use crate::markdown::CodeBlockKind;
use crate::rules::DocContext;
use crate::rules::links::missing_remedy;
use crate::workspace::{PathIndex, PathKind, WorkspaceError};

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
    /// No extension: a file or a directory.
    Either,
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
/// directory, so it is checked only under `check_dirs`.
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
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str());
    let is_file = extension.is_some_and(|extension| {
        !extension.is_empty() && extension.chars().all(char::is_alphanumeric)
    });
    let spelling = if path.is_empty() || path.ends_with('/') {
        Spelling::Directory
    } else if is_file {
        Spelling::File
    } else {
        Spelling::Either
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

/// A path below directory `dir`, whose ignore status answers for the directory: Git
/// matches a `dir/` pattern against a missing directory only through a path inside it.
fn inside(dir: &RepoPath) -> Option<RepoPath> {
    dir.join("_").ok()
}

/// Reports the gathered references that name nothing, or a file where a directory is
/// spelled.
///
/// Distinct paths are classified with at most one `git check-ignore` batch, and only a
/// path Git ignores is exempt: it may legitimately be absent from a checkout. A
/// reference that may name a directory is also exempt when Git ignores what would be
/// inside it. Outside a Git work tree every path is checked. Only a confirmed absence is
/// a finding; a failed Git or disk query is an error.
pub(super) fn settle(
    index: &PathIndex,
    sites: &[Site<'_>],
    findings: &mut Vec<Finding>,
) -> Result<(), WorkspaceError> {
    if sites.is_empty() {
        return Ok(());
    }
    let may_be_directory = |site: &Site<'_>| site.spelling != Spelling::File;
    let mut asked: BTreeSet<RepoPath> = sites.iter().map(|site| site.target.clone()).collect();
    let directories = sites.iter().filter(|site| may_be_directory(site));
    asked.extend(directories.filter_map(|site| inside(&site.target)));
    let asked: Vec<RepoPath> = asked.into_iter().collect();
    let statuses = match GitContext::discover(index.root())? {
        Some(git) => git.check_ignore(&asked)?,
        None => BTreeMap::new(),
    };
    let ignored = |path: &RepoPath| statuses.get(path) == Some(&IgnoreStatus::Ignored);

    let mut kinds: BTreeMap<&RepoPath, PathKind> = BTreeMap::new();
    for site in sites {
        let (written, target) = (site.written, &site.target);
        let contents_ignored = || inside(target).is_some_and(|below| ignored(&below));
        if ignored(target) || (may_be_directory(site) && contents_ignored()) {
            continue;
        }
        let kind = if let Some(&kind) = kinds.get(target) {
            kind
        } else {
            let kind = index.kind(target)?;
            kinds.insert(target, kind);
            kind
        };
        let (problem, remedy) = match (kind, site.spelling) {
            (PathKind::Missing, Spelling::Directory) => (
                "does not exist",
                format!("fix the path, or create the directory `{target}`"),
            ),
            (PathKind::Missing, _) => {
                ("does not exist", missing_remedy(index, target, "reference"))
            }
            (PathKind::File, Spelling::Directory) => (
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CustomRule, compile_for_test};

    fn rule(body: &str) -> PathRefsRule {
        let config = format!("[[rules.path_refs]]\nid = 'paths'\n{body}");
        let mut rules = compile_for_test(&config).expect("compile").custom_rules;
        match rules.remove(0) {
            CustomRule::PathRefs(rule) => rule,
            other => panic!("expected a path_refs rule, got {other:?}"),
        }
    }

    /// `file <path>`, `either <path>`, `dir <path>`, `escapes`, or `-` for text that is
    /// no reference.
    fn show(written: &str, rule: &PathRefsRule) -> String {
        match classify(written, rule) {
            None => "-".to_owned(),
            Some(Reference::Escapes(_)) => "escapes".to_owned(),
            Some(Reference::Path { target, spelling }) => {
                let spelling = match spelling {
                    Spelling::File => "file",
                    Spelling::Either => "either",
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

        let with_dirs = rule("check_dirs = true");
        for (written, expected) in [
            ("src/rules", "either src/rules"),
            ("src/rules/", "dir src/rules"),
            ("bin/tool", "either bin/tool"),
            ("rules", "-"),
        ] {
            assert_eq!(show(written, &with_dirs), expected, "`{written}`");
        }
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
