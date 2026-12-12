//! Link-fragment anchors: heading slugs, custom `{#id}` heading IDs, and HTML
//! `<a id|name>` anchors, plus ghost-heading detection.

use std::ops::Range;

use html_escape::decode_html_entities;

use super::line_index::SourceSpan;

/// How an [`Anchor`] was declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnchorKind {
    /// Slug generated from heading text by the configured slugger.
    HeadingSlug,
    /// Explicit `{#id}` suffix on a heading.
    CustomId,
    /// `id` or `name` attribute of a raw HTML `<a>` tag.
    Html,
}

/// One fragment target (`#id`) declared by a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchor {
    /// Fragment identifier without the leading `#`.
    pub id: String,
    /// Declaration syntax.
    pub kind: AnchorKind,
    /// Source extent of the declaring heading or `<a>` tag.
    pub span: SourceSpan,
}

/// Splits a trailing `{#custom-id}` marker off collected heading text.
///
/// `literal_source` is the raw source of the heading's final run of plain text
/// (`""` when the heading ends in inline code, emphasis, a link, or HTML). The
/// marker only counts when that source ends with it spelled literally and
/// unescaped, so `` `{#id}` ``, `*{#id}*`, and `\{#id}` all stay visible text.
/// Returns the trimmed visible text and the ID, if any.
pub(super) fn split_custom_id<'t>(
    text: &'t str,
    literal_source: &str,
) -> (&'t str, Option<&'t str>) {
    let trimmed = text.trim_end();
    let marker = trimmed.strip_suffix('}').and_then(|head| {
        let open = head.rfind('{')?;
        let id = head[open + 1..].strip_prefix('#')?;
        let well_formed =
            !id.is_empty() && !id.contains(|ch: char| ch.is_whitespace() || "#}\\".contains(ch));
        let before_marker = literal_source.trim_end().strip_suffix(&trimmed[open..])?;
        let escaped = before_marker
            .chars()
            .rev()
            .take_while(|&ch| ch == '\\')
            .count()
            % 2
            == 1;
        (well_formed && !escaped).then_some((open, id))
    });
    match marker {
        Some((open, id)) => (text[..open].trim(), Some(id)),
        None => (text.trim(), None),
    }
}

/// A ghost heading renders nothing: no visible text and no image.
pub(super) fn is_ghost_heading(visible_text: &str, has_image: bool) -> bool {
    !has_image && visible_text.trim().is_empty()
}

/// `id`/`name` value declared by an HTML `<a>` tag, positioned within the scanned HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HtmlAnchor {
    /// Entity-decoded attribute value.
    pub id: String,
    /// Byte range of the whole `<a …>` tag within the scanned HTML.
    pub tag: Range<usize>,
}

/// Extracts every non-empty `id` and `name` attribute of `<a>` tags in raw `html`.
///
/// Comments are skipped, tag and attribute names match case-insensitively, and
/// values are HTML-entity decoded.
pub(super) fn html_anchors(html: &str) -> Vec<HtmlAnchor> {
    let mut anchors = Vec::new();
    let mut cursor = 0;
    while let Some(open) = html[cursor..].find('<').map(|rel| cursor + rel) {
        let after = &html[open + 1..];
        if after.starts_with("!--") {
            cursor = after
                .find("-->")
                .map_or(html.len(), |end| open + 1 + end + 3);
            continue;
        }
        // Consume complete opening tags so quoted attributes cannot declare anchors.
        cursor = open + 1;
        let Some(name_end) = after.find(|ch: char| ch.is_ascii_whitespace() || "/>".contains(ch))
        else {
            break;
        };
        let (name, body) = after.split_at(name_end);
        if name.is_empty() || name.contains('<') {
            continue;
        }
        let Some((attributes, consumed)) = read_attributes(body) else {
            continue;
        };
        cursor += name_end + consumed;
        if !name.eq_ignore_ascii_case("a") {
            continue;
        }
        let tag = open..cursor;
        anchors.extend(
            attributes
                .into_iter()
                .filter(|(name, value)| is_anchor_attribute(name) && !value.is_empty())
                .map(|(_, value)| HtmlAnchor {
                    id: decode_html_entities(value).into_owned(),
                    tag: tag.clone(),
                }),
        );
    }
    anchors
}

fn is_anchor_attribute(name: &str) -> bool {
    name.eq_ignore_ascii_case("id") || name.eq_ignore_ascii_case("name")
}

/// Reads `name[=value]` pairs up to the closing `>`.
///
/// Returns the pairs and the bytes consumed through `>`, or `None` when the tag
/// or a quoted value is never closed.
fn read_attributes(tag_body: &str) -> Option<(Vec<(&str, &str)>, usize)> {
    let mut attributes = Vec::new();
    let mut rest = tag_body;
    loop {
        rest = rest.trim_start_matches(|ch: char| ch.is_ascii_whitespace() || ch == '/');
        if rest.starts_with('>') {
            return Some((attributes, tag_body.len() - rest.len() + 1));
        }
        let name_len = rest.find(|ch: char| ch.is_ascii_whitespace() || "=>/".contains(ch))?;
        let (name, after_name) = rest.split_at(name_len);
        if name.contains('<') {
            // Not a well-formed tag; bail out so the caller rescans from the next `<`.
            return None;
        }
        let after_name = after_name.trim_start_matches(|ch: char| ch.is_ascii_whitespace());
        let Some(after_equals) = after_name.strip_prefix('=') else {
            // Valueless attribute; `name` is non-empty here, so the scan advances.
            rest = after_name;
            continue;
        };
        let raw = after_equals.trim_start_matches(|ch: char| ch.is_ascii_whitespace());
        let (value, remainder) = match raw.chars().next()? {
            quote @ ('"' | '\'') => {
                let close = raw[1..].find(quote)?;
                (&raw[1..=close], &raw[close + 2..])
            }
            _ => raw.split_at(raw.find(|ch: char| ch.is_ascii_whitespace() || ch == '>')?),
        };
        attributes.push((name, value));
        rest = remainder;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Splits `text` as a heading written entirely in plain text.
    fn split_plain(text: &str) -> (&str, Option<&str>) {
        split_custom_id(text, text)
    }

    #[test]
    fn custom_id_is_split_from_trailing_literal_text() {
        assert_eq!(split_plain("Install {#setup}"), ("Install", Some("setup")));
        assert_eq!(
            split_plain("Install{#a.b:c-d_e}  "),
            ("Install", Some("a.b:c-d_e"))
        );
        assert_eq!(split_plain("{#only-id}"), ("", Some("only-id")));
        assert_eq!(split_plain("Ünï {#ünï}"), ("Ünï", Some("ünï")));
        // Earlier inline markup is fine as long as the marker itself is literal text.
        assert_eq!(
            split_custom_id("Bold code {#id}", " {#id}"),
            ("Bold code", Some("id"))
        );
        assert_eq!(
            split_custom_id(r"Back\ {#id}", r"Back\\ {#id}"),
            (r"Back\", Some("id"))
        );
    }

    #[test]
    fn text_without_a_well_formed_trailing_marker_stays_visible() {
        for text in [
            "Plain heading",
            "Options {like this}",
            "Empty {#}",
            "Spaced {#a b}",
            "Double {##x}",
            "Marker {#id} first",
            "Unclosed {#id",
            "Brace {#a}b}",
        ] {
            assert_eq!(split_plain(text), (text, None), "`{text}`");
        }
    }

    #[test]
    fn marker_must_be_literal_unescaped_source_text() {
        let text = "Use {#id}";
        // (raw source of the trailing plain-text run, why it is not a marker)
        for (literal_source, why) in [
            ("", "heading ends in inline code or emphasis"),
            (" tail", "marker text came from an earlier inline element"),
            (r"Use \{#id}", "escaped opening brace"),
            (r"Use {#id\}", "escaped closing brace"),
            ("Use &#123;#id}", "brace written as an entity"),
        ] {
            assert_eq!(split_custom_id(text, literal_source), (text, None), "{why}");
        }
        assert_eq!(split_custom_id(text, "Use {#id}  "), ("Use", Some("id")));
    }

    #[test]
    fn ghost_headings_have_no_text_and_no_image() {
        assert!(is_ghost_heading("", false));
        assert!(is_ghost_heading(" \t", false));
        assert!(
            !is_ghost_heading("", true),
            "an image-only heading is visible"
        );
        assert!(!is_ghost_heading("Title", false));
    }

    fn ids(html: &str) -> Vec<(String, &str)> {
        html_anchors(html)
            .into_iter()
            .map(|anchor| (anchor.id, &html[anchor.tag]))
            .collect()
    }

    #[test]
    fn html_anchors_read_id_and_name_in_any_quoting() {
        assert_eq!(
            ids(r#"<a id="top"></a> <A NAME='legacy' href="x">t</a> <a id=bare>"#),
            [
                ("top".to_owned(), r#"<a id="top">"#),
                ("legacy".to_owned(), r#"<A NAME='legacy' href="x">"#),
                ("bare".to_owned(), "<a id=bare>"),
            ]
        );
        assert_eq!(
            ids("<a\n  href='x'\n  id = \"multi\" name=\"both\" />"),
            [
                (
                    "multi".to_owned(),
                    "<a\n  href='x'\n  id = \"multi\" name=\"both\" />"
                ),
                (
                    "both".to_owned(),
                    "<a\n  href='x'\n  id = \"multi\" name=\"both\" />"
                ),
            ]
        );
    }

    #[test]
    fn html_anchor_values_are_entity_decoded() {
        assert_eq!(
            ids(r#"<a id="q&amp;a-&#x2014;-caf&eacute;">"#)[0].0,
            "q&a-\u{2014}-caf\u{e9}"
        );
    }

    #[test]
    fn html_without_anchor_ids_yields_nothing() {
        assert_eq!(
            ids(r#"<div title="<a id='fake'>">x</div><a id='real'>"#),
            [("real".to_owned(), "<a id='real'>")]
        );
        for html in [
            r#"<a href="x">link</a>"#,
            r#"<div id="not-an-anchor-tag"></div>"#,
            r#"<abbr id="abbr">x</abbr>"#,
            r#"<!-- <a id="commented"> -->"#,
            r#"<a id="">empty</a>"#,
            r#"<a data-id="x" idx="y">"#,
            r#"<a id="unterminated>"#,
            "<a id=never-closed",
            "<a = id>",
            "a < b and <a",
            "trailing <",
            "<a <a <a id='x'",
            "<é id='x'>",
        ] {
            assert_eq!(ids(html), [], "`{html}`");
        }
        assert_eq!(
            ids(r#"<!-- c --><a id="after-comment">"#)[0].0,
            "after-comment"
        );
    }
}
