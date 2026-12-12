//! Obsidian wikilinks, embeds, and block-ID definitions.
//!
//! [`scan`] is the single wikilink scanner: the body walk runs it over the source
//! outside code, and frontmatter extraction runs it over YAML string values.
//! Targets are reported as written — percent/entity decoding and vault resolution
//! belong to the link-occurrence layer.

use std::ops::Range;

use super::line_index::{LineIndex, SourceSpan};

/// Fragment part of a wikilink (`[[note#Heading]]` or `[[note#^block-id]]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WikilinkFragment {
    /// `#Heading` reference; nested `#A#B` paths are kept verbatim as `A#B`.
    Heading(String),
    /// `#^block-id` reference, stored without the `^` marker.
    Block(String),
}

/// One `[[target#fragment|alias]]` wikilink or `![[embed]]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wikilink {
    /// Note or file part, trimmed; empty for same-document links such as `[[#Heading]]`.
    pub target: String,
    /// Heading or block reference after `#`, when present and non-empty.
    pub fragment: Option<WikilinkFragment>,
    /// Display text after `|`, when present and non-empty.
    pub alias: Option<String>,
    /// `true` for `![[embed]]` syntax.
    pub embed: bool,
    /// Source extent, including the brackets and any leading `!`.
    pub span: SourceSpan,
}

/// Trailing `^block-id` definition that `[[note#^block-id]]` links can target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockId {
    /// Identifier without the `^` marker.
    pub id: String,
    /// Source extent of the `^block-id` token.
    pub span: SourceSpan,
}

/// Wikilink found by [`scan`], positioned relative to the scanned text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ScannedWikilink {
    /// Byte range within the scanned text, including brackets and any leading `!`.
    pub range: Range<usize>,
    target: String,
    fragment: Option<WikilinkFragment>,
    alias: Option<String>,
    embed: bool,
}

impl ScannedWikilink {
    /// `true` when both matches spell the same link, ignoring where they were found.
    pub fn same_link(&self, other: &Self) -> bool {
        self.target == other.target
            && self.fragment == other.fragment
            && self.alias == other.alias
            && self.embed == other.embed
    }

    /// Attaches the resolved source extent.
    pub fn into_wikilink(self, span: SourceSpan) -> Wikilink {
        Wikilink {
            target: self.target,
            fragment: self.fragment,
            alias: self.alias,
            embed: self.embed,
            span,
        }
    }
}

/// Finds every wikilink in `text`.
///
/// A wikilink is `[[inner]]` on one line whose inner text holds no brackets and
/// names a target or a fragment. A backslash-escaped opener (`\[[x]]`) is skipped.
pub(super) fn scan(text: &str) -> Vec<ScannedWikilink> {
    let mut found = Vec::new();
    let mut cursor = 0;
    while let Some(open) = text[cursor..].find("[[").map(|rel| cursor + rel) {
        let inner_start = open + 2;
        let rest = &text[inner_start..];
        let inner_len = rest.find(['[', ']', '\n', '\r']).unwrap_or(rest.len());
        if !rest[inner_len..].starts_with("]]") || is_escaped(text, open) {
            cursor = open + 1;
            continue;
        }
        let end = inner_start + inner_len + 2;
        let embed = text[..open].ends_with('!') && !is_escaped(text, open - 1);
        if let Some(link) = parse_inner(&rest[..inner_len]) {
            found.push(ScannedWikilink {
                range: open - usize::from(embed)..end,
                embed,
                ..link
            });
        }
        cursor = end;
    }
    found
}

/// Splits `target#fragment|alias`; `None` when neither a target nor a fragment is named.
fn parse_inner(inner: &str) -> Option<ScannedWikilink> {
    // Inside tables the alias pipe is written `\|`; the backslash is not part of the target.
    let (link, alias) = match inner.split_once('|') {
        Some((link, alias)) => (link.strip_suffix('\\').unwrap_or(link), Some(alias.trim())),
        None => (inner, None),
    };
    let (target, fragment) = match link.split_once('#') {
        Some((target, fragment)) => (target, Some(fragment.trim())),
        None => (link, None),
    };
    let target = target.trim();
    let fragment = fragment
        .filter(|fragment| !fragment.is_empty())
        .map(|fragment| match fragment.strip_prefix('^') {
            Some(block) => WikilinkFragment::Block(block.trim().to_owned()),
            None => WikilinkFragment::Heading(fragment.to_owned()),
        });
    if target.is_empty() && fragment.is_none() {
        return None;
    }
    Some(ScannedWikilink {
        range: 0..0,
        target: target.to_owned(),
        fragment,
        alias: alias.filter(|alias| !alias.is_empty()).map(str::to_owned),
        embed: false,
    })
}

/// `true` when the byte at `pos` is preceded by an odd number of backslashes.
fn is_escaped(text: &str, pos: usize) -> bool {
    let backslashes = text.as_bytes()[..pos]
        .iter()
        .rev()
        .take_while(|&&byte| byte == b'\\')
        .count();
    backslashes % 2 == 1
}

/// Scans `source[body]` for wikilinks, skipping the `excluded` code ranges.
///
/// `excluded` must be sorted by start; a link can never straddle a code range
/// because each gap between code ranges is scanned on its own.
pub(super) fn scan_body(
    source: &str,
    index: &LineIndex,
    body: Range<usize>,
    excluded: &[Range<usize>],
) -> Vec<Wikilink> {
    let mut links = Vec::new();
    let mut segment_start = body.start;
    let boundaries = excluded
        .iter()
        .map(|code| (code.start, code.end))
        .chain([(body.end, body.end)]);
    for (segment_end, next_start) in boundaries {
        if let Some(segment) = source.get(segment_start..segment_end) {
            links.extend(scan(segment).into_iter().map(|link| {
                let bytes = segment_start + link.range.start..segment_start + link.range.end;
                link.into_wikilink(index.span(source, bytes))
            }));
        }
        segment_start = segment_start.max(next_start);
    }
    links
}

/// Collects trailing `^block-id` definitions from `source[body]` outside `excluded` code.
///
/// A definition is the last whitespace-separated token of a line, made of `^`
/// followed by ASCII letters, digits, or hyphens.
pub(super) fn scan_block_ids(
    source: &str,
    index: &LineIndex,
    body: Range<usize>,
    excluded: &[Range<usize>],
) -> Vec<BlockId> {
    let Some(text) = source.get(body.clone()) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    let mut line_start = body.start;
    for line in text.split_inclusive('\n') {
        let content = line.trim_end();
        let token_start = content.rfind(char::is_whitespace).map_or(0, |idx| {
            idx + content[idx..].chars().next().map_or(1, char::len_utf8)
        });
        let token = &content[token_start..];
        let bytes = line_start + token_start..line_start + content.len();
        line_start += line.len();
        let Some(id) = token.strip_prefix('^') else {
            continue;
        };
        let well_formed = !id.is_empty()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
        let in_code = excluded
            .iter()
            .any(|code| code.start < bytes.end && bytes.start < code.end);
        if well_formed && !in_code {
            ids.push(BlockId {
                id: id.to_owned(),
                span: index.span(source, bytes),
            });
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One line per link in `text`: `<matched text> -> <target>` followed by
    /// ` heading=…` / ` block=…`, ` alias=…`, and ` embed` when present.
    fn describe(text: &str) -> Vec<String> {
        scan(text)
            .into_iter()
            .map(|link| {
                let fragment = match &link.fragment {
                    Some(WikilinkFragment::Heading(heading)) => format!(" heading={heading}"),
                    Some(WikilinkFragment::Block(block)) => format!(" block={block}"),
                    None => String::new(),
                };
                let alias = link
                    .alias
                    .as_ref()
                    .map_or_else(String::new, |alias| format!(" alias={alias}"));
                let embed = if link.embed { " embed" } else { "" };
                let matched = &text[link.range.clone()];
                format!("{matched} -> {}{fragment}{alias}{embed}", link.target)
            })
            .collect()
    }

    #[test]
    fn scan_splits_target_fragment_alias_and_embed() {
        let text = "See [[Note]], [[Folder/Note#Setup|the setup]], ![[img.png]], \
                    [[Note#^abc-1]], [[#Local]] and [[ Spaced # H | A ]].";
        assert_eq!(
            describe(text),
            [
                "[[Note]] -> Note",
                "[[Folder/Note#Setup|the setup]] -> Folder/Note heading=Setup alias=the setup",
                "![[img.png]] -> img.png embed",
                "[[Note#^abc-1]] -> Note block=abc-1",
                "[[#Local]] ->  heading=Local",
                "[[ Spaced # H | A ]] -> Spaced heading=H alias=A",
            ]
        );
    }

    #[test]
    fn scan_keeps_nested_heading_paths_and_table_escaped_pipes() {
        assert_eq!(
            describe(r"| [[Note#A#B\|alias]] | é [[Ünï]] | [[Empty#|]] |"),
            [
                r"[[Note#A#B\|alias]] -> Note heading=A#B alias=alias",
                "[[Ünï]] -> Ünï",
                "[[Empty#|]] -> Empty",
            ]
        );
    }

    #[test]
    fn scan_rejects_malformed_escaped_and_empty_links() {
        for text in [
            "[[]]",
            "[[ ]]",
            "[[|alias only]]",
            "[[#]]",
            r"\[[escaped]]",
            "[[unclosed",
            "[[split\nacross]]",
            "[[one] ]",
            "[not](a-wikilink)",
        ] {
            assert!(
                describe(text).is_empty(),
                "`{text}` must not scan as a wikilink"
            );
        }
        // The scanner resumes inside a rejected opener, and escapes must be odd.
        assert_eq!(describe("[[[Inner]]"), ["[[Inner]] -> Inner"]);
        assert_eq!(describe(r"\\[[Even]]"), ["[[Even]] -> Even"]);
        assert_eq!(describe(r"\![[NotEmbed]]"), ["[[NotEmbed]] -> NotEmbed"]);
    }

    #[test]
    fn scan_body_reports_exact_spans_and_skips_frontmatter_and_code() {
        let source =
            "---\nup: \"[[Front]]\"\n---\nÉ [[One]] `[[Code]]`\n```\n[[Fenced]]\n```\n![[Two]]\n";
        let index = LineIndex::new(source);
        let body = source.find("É").expect("body")..source.len();
        let code = source.find("`[[Code]]`").expect("inline");
        let fence = source.find("```").expect("fence");
        let excluded = [
            code..code + 10,
            fence..source.rfind("```").expect("close") + 3,
        ];

        let links = scan_body(source, &index, body, &excluded);
        let seen: Vec<_> = links
            .iter()
            .map(|link| {
                (
                    link.span.slice(source),
                    link.span.line.get(),
                    link.span.col.get(),
                )
            })
            .collect();
        assert_eq!(seen, [("[[One]]", 4, 3), ("![[Two]]", 8, 1)]);
        assert!(links[1].embed);
    }

    #[test]
    fn block_ids_are_trailing_tokens_outside_code() {
        let source = "Para text ^para-1\n- item ^Item2  \r\n^alone\n\
                      mid ^not-last word\nx^glued\nbad ^under_score\ncaret ^\n\
                      `code ^in-code`\n```\nfenced ^in-fence\n```\n";
        let index = LineIndex::new(source);
        let inline = source.find("`code").expect("inline");
        let fence = source.find("```").expect("fence");
        let excluded = [inline..inline + 15, fence..source.len()];

        let ids = scan_block_ids(source, &index, 0..source.len(), &excluded);
        let seen: Vec<_> = ids
            .iter()
            .map(|id| {
                (
                    id.id.as_str(),
                    id.span.slice(source),
                    id.span.line.get(),
                    id.span.col.get(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("para-1", "^para-1", 1, 11),
                ("Item2", "^Item2", 2, 8),
                ("alone", "^alone", 3, 1),
            ]
        );
    }

    #[test]
    fn block_ids_respect_the_body_start() {
        let source = "---\nnote: x ^front\n---\nbody ^real\n";
        let index = LineIndex::new(source);
        let body = source.find("body").expect("body")..source.len();
        let ids = scan_block_ids(source, &index, body, &[]);
        assert_eq!(ids.len(), 1);
        assert_eq!((ids[0].id.as_str(), ids[0].span.line.get()), ("real", 4));
    }
}
