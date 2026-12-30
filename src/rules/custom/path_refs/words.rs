//! The words of a command line that may name a path.

use super::{names_file, shorthand, without_location};
use crate::config::PathRefsRule;
use crate::diagnostic::{RepoPath, RepoPathError};

/// One word of a command line, reduced to the part that may name a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CommandWord<'a> {
    /// Byte offset of `text` in the line.
    pub offset: usize,
    pub text: &'a str,
    /// It is a path only when its first directory exists: it followed an `@` that may also
    /// start a scoped package name, as in `@org/socket.io`, or it is a word of an inline
    /// command (see [`inline_words`]).
    pub needs_first_dir: bool,
}

/// The whitespace-separated words of `line`: of `--flag=value` the value, and of a file
/// argument `@path` the path.
///
/// An `@` stays when the word is a `prefix_roots` shorthand, and when neither a leading
/// `./` nor a file extension tells the rest from a package such as `@scope/name/sub`.
pub(super) fn command_words<'a>(
    line: &'a str,
    rule: &PathRefsRule,
) -> impl Iterator<Item = CommandWord<'a>> {
    split_words(line).map(|(start, word)| command_word(start, word, rule))
}

/// The part that may name a path of `word`, found at byte `start` of its line.
fn command_word<'a>(start: usize, word: &'a str, rule: &PathRefsRule) -> CommandWord<'a> {
    let value = match word.split_once('=') {
        Some((flag, value)) if flag.starts_with("--") => value,
        _ => word,
    };
    let path = value.strip_prefix('@').filter(|path| {
        let is_path = path.starts_with("./") || names_file(without_location(path, rule), false);
        is_path && shorthand(value, rule).is_none()
    });
    let text = path.unwrap_or(value);
    CommandWord {
        // Both cuts are made at the front of the word.
        offset: start + word.len() - text.len(),
        text,
        // No package name starts with a dot segment.
        needs_first_dir: path
            .is_some_and(|path| !(path.starts_with("./") || path.starts_with("../"))),
    }
}

/// The words of the inline code span `text` that may name a file, read as a command.
///
/// Prose quotes commands that run elsewhere or only show the idea, so less counts as a
/// path than in a fence: never a directory, nor a path that climbs out of the directory
/// the command runs in, which is unknown. A word that holds a quote is skipped whole,
/// before an `#anchor` or a flag that holds it is cut off. Unless a word is a `prefix_roots`
/// shorthand, its first directory must exist.
pub(super) fn inline_words<'a>(
    text: &'a str,
    rule: &PathRefsRule,
) -> impl Iterator<Item = CommandWord<'a>> {
    let words = split_words(text).filter(|(_, word)| !word.contains(['"', '\'']));
    words.filter_map(|(start, word)| {
        let word = command_word(start, word, rule);
        let path = without_location(word.text, rule);
        if let Some((_, below)) = shorthand(path, rule) {
            // An `@` cut from a possible package keeps its condition.
            return names_file(below, true).then_some(word);
        }
        let climbs = matches!(RepoPath::parse(path), Err(RepoPathError::EscapesRoot(_)));
        (names_file(path, path.starts_with("./")) && !climbs).then_some(CommandWord {
            needs_first_dir: true,
            ..word
        })
    })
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

#[cfg(test)]
mod tests {
    use super::super::tests::rule;
    use super::*;

    #[test]
    fn words_keep_their_byte_offsets() {
        let words: Vec<(usize, &str)> = split_words("  é src/a.rs\tb \n").collect();
        assert_eq!(words, [(2, "é"), (5, "src/a.rs"), (14, "b")]);
        assert_eq!(split_words(" \n").count(), 0);
    }

    #[test]
    fn a_flag_gives_its_value_and_a_file_argument_its_path() {
        let rule = rule("[rules.path_refs.prefix_roots]\n'@app' = 'packages/app'");
        for (word, offset, text, needs_first_dir) in [
            ("src/a.rs", 0, "src/a.rs", false),
            ("--config=src/a.yaml", 9, "src/a.yaml", false),
            ("--set=key=src/a.yaml", 6, "key=src/a.yaml", false),
            ("--config", 0, "--config", false),
            ("KEY=src/a.yaml", 0, "KEY=src/a.yaml", false),
            ("@src/run.sh", 1, "src/run.sh", true),
            ("@src/run.sh:12", 1, "src/run.sh:12", true),
            ("--data=@src/a.json", 8, "src/a.json", true),
            ("@org/socket.io", 1, "org/socket.io", true),
            // No package name starts with `./`.
            ("@./bin/tool", 1, "./bin/tool", false),
            ("@./src/a.json", 1, "./src/a.json", false),
            ("@../src/a.json", 1, "../src/a.json", false),
            // A shorthand keeps its `@`, also as a value.
            ("@app/main.rs", 0, "@app/main.rs", false),
            ("--entry=@app/main.rs", 8, "@app/main.rs", false),
            // Packages, and paths that cannot be told from one.
            ("@scope/name", 0, "@scope/name", false),
            ("@scope/name/sub", 0, "@scope/name/sub", false),
            ("@scope/name@1.2.3", 0, "@scope/name@1.2.3", false),
            ("@src/bin/tool", 0, "@src/bin/tool", false),
        ] {
            let expected = CommandWord {
                offset,
                text,
                needs_first_dir,
            };
            assert_eq!(
                command_words(word, &rule).collect::<Vec<_>>(),
                [expected],
                "`{word}`"
            );
        }
    }

    #[test]
    fn an_inline_command_gives_only_words_that_name_a_file() {
        let rule = rule(
            "check_dirs = true\n[rules.path_refs.prefix_roots]\n\
             '@app' = 'packages/app'\n'org' = 'packages/org'",
        );
        for (word, expected) in [
            ("src/a.rs", Some(("src/a.rs", true))),
            ("src/a.rs:12", Some(("src/a.rs:12", true))),
            ("./tools/run.sh", Some(("./tools/run.sh", true))),
            ("--config=src/a.yaml", Some(("src/a.yaml", true))),
            ("@src/run.sh", Some(("src/run.sh", true))),
            ("@./src/run.sh", Some(("./src/run.sh", true))),
            // A shorthand needs no first directory, but a package in its scope does.
            ("@app/main.rs", Some(("@app/main.rs", false))),
            ("org/main.rs", Some(("org/main.rs", false))),
            ("@org/socket.io", Some(("org/socket.io", true))),
            // Leaving the directory of a shorthand is a defect of its own.
            ("@app/../a.rs", Some(("@app/../a.rs", false))),
            // A quote, also in the part that is cut off.
            ("\"src/a.rs\"", None),
            ("src/a.rs#usage\"", None),
            ("src/a.rs#it's", None),
            ("src/a.rs:12\"", None),
            ("--\"config=src/a.yaml", None),
            // Directories, or files without an extension.
            ("src/bin/", None),
            ("src/bin/tool", None),
            ("./bin/tool", None),
            ("@app", None),
            ("@app/gen/", None),
            ("src/model-1.2", None),
            // The directory the command runs in is unknown.
            ("../src/a.rs", None),
            ("./../src/a.rs", None),
            ("src/../../a.rs", None),
            ("--config=../a.yaml", None),
        ] {
            let words: Vec<_> = inline_words(word, &rule)
                .map(|word| (word.text, word.needs_first_dir))
                .collect();
            assert_eq!(words, Vec::from_iter(expected), "`{word}`");
        }
    }
}
