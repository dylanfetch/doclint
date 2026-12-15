//! Link-fragment anchors: heading slugs, explicit heading IDs, and HTML
//! element IDs, plus ghost-heading detection.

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
    /// HTML element ID or legacy anchor name.
    Html,
}

/// One fragment target (`#id`) declared by a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchor {
    /// Fragment identifier without the leading `#`.
    pub id: String,
    /// Declaration syntax.
    pub kind: AnchorKind,
    /// Source extent of the declaring heading or HTML tag.
    pub span: SourceSpan,
}

/// Splits a trailing attribute list off collected heading text.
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
        // Braces inside quoted values belong to the value, even at the end.
        let mut quote = None;
        let open = head.rfind(|ch| {
            if let Some(end) = quote {
                if ch == end {
                    quote = None;
                }
            } else if matches!(ch, '\'' | '"') {
                quote = Some(ch);
            } else {
                return ch == '{';
            }
            false
        })?;
        let HeadingAttributes { id } = heading_attributes(&head[open + 1..])?;
        let before_marker = literal_source.trim_end().strip_suffix(&trimmed[open..])?;
        let escaped = before_marker
            .chars()
            .rev()
            .take_while(|&ch| ch == '\\')
            .count()
            % 2
            == 1;
        (!escaped).then_some((open, id))
    });
    match marker {
        Some((open, id)) => (text[..open].trim(), id),
        None => (text.trim(), None),
    }
}

/// A valid list can contain only classes and key/value pairs.
struct HeadingAttributes<'a> {
    id: Option<&'a str>,
}

fn heading_attributes(attributes: &str) -> Option<HeadingAttributes<'_>> {
    let mut rest = attributes.trim();
    rest = rest.strip_prefix(':').unwrap_or(rest).trim_start();
    if rest.is_empty() || rest.contains('\\') {
        return None;
    }
    let mut id = None;
    while !rest.is_empty() {
        if rest.starts_with(['#', '.']) {
            let (item, tail) = rest.split_at(rest.find(char::is_whitespace).unwrap_or(rest.len()));
            let value = &item[1..];
            if value.is_empty() || value.contains(['#', '}', '=', '"', '\'']) {
                return None;
            }
            if item.starts_with('#') && id.replace(value).is_some() {
                return None;
            }
            rest = tail;
        } else {
            let (key, raw) = rest.split_once('=')?;
            if !valid_key(key) {
                return None;
            }
            let (_, tail) = attribute_value(raw, true)?;
            rest = tail;
        }
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return None;
        }
        rest = rest.trim_start();
    }
    Some(HeadingAttributes { id })
}

fn valid_key(key: &str) -> bool {
    key.starts_with(|ch: char| ch.is_ascii_alphabetic() || "_:".contains(ch))
        && key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "_:.-".contains(ch))
}

fn attribute_value(raw: &str, heading: bool) -> Option<(&str, &str)> {
    if let quote @ ('"' | '\'') = raw.chars().next()? {
        let (value, rest) = raw[1..].split_once(quote)?;
        return Some((value, rest));
    }
    let end = raw
        .find(|ch: char| ch.is_whitespace() || ch == '>')
        .unwrap_or(raw.len());
    let (value, rest) = raw.split_at(end);
    if value.is_empty()
        || value.contains(['"', '\'', '=', '<', '`'])
        || (heading && value.contains('}'))
    {
        return None;
    }
    Some((value, rest))
}

/// A ghost heading renders nothing: no visible text and no image.
pub(super) fn is_ghost_heading(visible_text: &str, has_image: bool) -> bool {
    !has_image && visible_text.trim().is_empty()
}

/// One declaration positioned within an HTML event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HtmlAnchor {
    pub id: String,
    pub tag: Range<usize>,
}

/// Inline raw-text elements can span multiple HTML events.
#[derive(Default)]
pub(super) struct HtmlAnchors {
    raw_text: Option<&'static str>,
}

impl HtmlAnchors {
    pub fn reset(&mut self) {
        self.raw_text = None;
    }

    pub fn scan(&mut self, html: &str) -> Vec<HtmlAnchor> {
        let mut anchors = Vec::new();
        let mut cursor = 0;
        while let Some(open) = html[cursor..].find('<').map(|rel| cursor + rel) {
            cursor = open + 1;
            let after = &html[cursor..];
            if let Some(raw) = self.raw_text {
                if let Some(end) = after.strip_prefix('/').and_then(|s| s.split_once('>'))
                    && end.0.trim_end().eq_ignore_ascii_case(raw)
                {
                    self.raw_text = None;
                    cursor = html.len() - end.1.len();
                }
                continue;
            }
            if after.starts_with("!--") || after.starts_with("![CDATA[") || after.starts_with('?') {
                let close = if after.starts_with("!--") {
                    "-->"
                } else if after.starts_with('?') {
                    "?>"
                } else {
                    "]]>"
                };
                cursor = after
                    .find(close)
                    .map_or(html.len(), |end| cursor + end + close.len());
                continue;
            }
            let Some(tag) = opening_tag(after) else {
                continue;
            };
            cursor += tag.len;
            for (key, value) in tag.attributes {
                if !value.is_empty()
                    && (key.eq_ignore_ascii_case("id")
                        || tag.name.eq_ignore_ascii_case("a") && key.eq_ignore_ascii_case("name"))
                {
                    anchors.push(HtmlAnchor {
                        id: decode_html_entities(value).into_owned(),
                        tag: open..cursor,
                    });
                }
            }
            if !tag.self_closing {
                self.raw_text = [
                    "script", "style", "textarea", "title", "iframe", "xmp", "noembed", "noframes",
                ]
                .into_iter()
                .find(|name| tag.name.eq_ignore_ascii_case(name));
            }
        }
        anchors
    }
}

/// One syntactically complete opening tag. Length excludes the initial `<`.
pub(super) struct OpeningTag<'a> {
    pub name: &'a str,
    pub len: usize,
    pub self_closing: bool,
    attributes: Vec<(&'a str, &'a str)>,
}

/// Consume through the unquoted `>` so pseudo-tags in attribute values stay opaque.
pub(super) fn opening_tag(after: &str) -> Option<OpeningTag<'_>> {
    let end = after.find(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-')?;
    let (name, mut rest) = after.split_at(end);
    if !name.starts_with(|ch: char| ch.is_ascii_alphabetic()) {
        return None;
    }
    let mut attributes = Vec::new();
    loop {
        let trimmed = rest.trim_ascii_start();
        if let Some((tail, self_closing)) = trimmed
            .strip_prefix('>')
            .map(|tail| (tail, false))
            .or_else(|| trimmed.strip_prefix("/>").map(|tail| (tail, true)))
        {
            return Some(OpeningTag {
                name,
                len: after.len() - tail.len(),
                self_closing,
                attributes,
            });
        }
        if rest.len() == trimmed.len() {
            return None;
        }
        let end = trimmed.find(|ch: char| ch.is_ascii_whitespace() || "=>/".contains(ch))?;
        let (key, tail) = trimmed.split_at(end);
        if !valid_key(key) {
            return None;
        }
        if let Some(raw) = tail.trim_ascii_start().strip_prefix('=') {
            let (value, tail) = attribute_value(raw.trim_ascii_start(), false)?;
            attributes.push((key, value));
            rest = tail;
        } else {
            rest = tail;
        }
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
        assert_eq!(
            split_plain("History {: #early .section title=\"a b\" }"),
            ("History", Some("early"))
        );
        assert_eq!(split_plain("History {.section}"), ("History", None));
        assert_eq!(split_plain("{:#2026.début}"), ("", Some("2026.début")));
        assert_eq!(split_plain("Next { #id }"), ("Next", Some("id")));
        assert_eq!(split_plain("Name {#alias .class}"), ("Name", Some("alias")));
        assert_eq!(split_plain("{#only-id}"), ("", Some("only-id")));
        assert_eq!(
            split_plain("Install {#setup title='A {label}'}"),
            ("Install", Some("setup"))
        );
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
            "Empty object {}",
            "Empty colon {: }",
            "Marker {box}",
            "Trailing {#early} {box}",
            "Options {like this}",
            "GET /users/{id}",
            "Empty {#}",
            "Empty class {.}",
            "Two ids {#a #b}",
            "Spaced {#a b}",
            "Double {##x}",
            "Missing value {#a key=}",
            "Unterminated {key='a b}",
            "Glued {key=\"a\".bad}",
            "Trailing bare {#a bad}",
            "Trailing hash {#a #}",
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
        HtmlAnchors::default()
            .scan(html)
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
            r#"<div name="not-an-anchor-tag"></div>"#,
            r#"<abbr id="abbr"oops>x</abbr>"#,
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
