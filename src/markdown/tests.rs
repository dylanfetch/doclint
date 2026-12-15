//! Document-level tests of the body walk through [`ParsedDoc::parse_with`].

use super::claims::ClaimUnitKind;
use super::*;

fn parse(source: &str) -> ParsedDoc {
    ParsedDoc::parse_with(source, MarkdownOptions::default())
}

/// `(covered source text, start line, end line)` of a span.
fn extent<'a>(source: &'a str, span: &SourceSpan) -> (&'a str, usize, usize) {
    (span.slice(source), span.line.get(), span.end_line.get())
}

#[test]
fn headings_expose_visible_text_slugs_and_custom_ids() {
    let source = "# Title *em* `code` [link](x.md)\n\n\
                  Setext\nheading\n---\n\n\
                  ### Install {#setup}\n\n\
                  ## Install\n\n\
                  #### ![logo `alt`](l.png) Brand <b>bold</b>\n\n\
                  ## Use `{#not-an-id}`\n\n\
                  ## Escaped \\{#not-an-id}\n\n\
                  ## Closed *em* {#closed} ##\n";
    let doc = parse(source);
    let seen: Vec<_> = doc
        .headings
        .iter()
        .map(|heading| {
            (
                heading.level,
                heading.text.as_str(),
                heading.slug.as_deref(),
                heading.custom_id.as_deref(),
                heading.span.line.get(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (1, "Title em code link", Some("title-em-code-link"), None, 1),
            (2, "Setext heading", Some("setext-heading"), None, 3),
            (3, "Install", None, Some("setup"), 7),
            (2, "Install", Some("install"), None, 9),
            (4, "Brand bold", Some("brand-bold"), None, 11),
            (2, "Use {#not-an-id}", Some("use-not-an-id"), None, 13),
            (
                2,
                "Escaped {#not-an-id}",
                Some("escaped-not-an-id"),
                None,
                15
            ),
            (2, "Closed em", None, Some("closed"), 17),
        ]
    );
    assert!(doc.headings.iter().all(|heading| !heading.is_ghost));
    assert_eq!(
        extent(source, &doc.headings[1].span),
        ("Setext\nheading\n---", 3, 5)
    );
    assert_eq!(doc.body_h1s().count(), 1);
}

#[test]
fn leading_escape_does_not_create_a_custom_id() {
    let doc = parse(r"# \{#visible}");
    assert_eq!(doc.headings[0].text, "{#visible}");
    assert_eq!(doc.headings[0].custom_id, None);
}

#[test]
fn slugger_dialect_is_applied_per_document() {
    let source = "## A - B\n\n## A - B\n";
    let toc = ParsedDoc::parse_with(
        source,
        MarkdownOptions {
            dialect: SluggerDialect::Toc,
            ..MarkdownOptions::default()
        },
    );
    let slugs = |doc: &ParsedDoc| -> Vec<String> {
        doc.headings
            .iter()
            .filter_map(|heading| heading.slug.clone())
            .collect()
    };
    assert_eq!(slugs(&parse(source)), ["a---b", "a---b-1"]);
    assert_eq!(slugs(&toc), ["a-b", "a-b-1"]);
}

#[test]
fn ghost_headings_are_flagged_and_declare_no_slug() {
    let source = "## \n\n### <a id=\"only-anchor\"></a>\n\n## {#bare-id}\n\n## ![](img.png)\n\n## ![](second.png)\n\n## Real\n";
    let doc = parse(source);
    let seen: Vec<_> = doc
        .headings
        .iter()
        .map(|heading| {
            (
                heading.span.line.get(),
                heading.is_ghost,
                heading.slug.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (1, true, None),
            (3, true, None),
            (5, true, None),
            (7, false, None),
            (9, false, None),
            (11, false, Some("real")),
        ]
    );
}

#[test]
fn anchors_collect_slugs_custom_ids_and_html_anchors_in_order() {
    let source = "# Top {#start}\n\n\
                  <div>\n<a name=\"block-anchor\"></a>\n</div>\n\n\
                  Text <a id=\"inline&amp;anchor\">here</a> and <span id=\"visible\">x</span>.\n\n\
                  ```html\n<a id=\"in-code\"></a>\n```\n";
    let doc = parse(source);
    let seen: Vec<_> = doc
        .anchors
        .iter()
        .map(|anchor| {
            (
                anchor.id.as_str(),
                anchor.kind,
                anchor.span.slice(source),
                anchor.span.line.get(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("start", AnchorKind::CustomId, "# Top {#start}", 1),
            (
                "block-anchor",
                AnchorKind::Html,
                "<a name=\"block-anchor\">",
                4
            ),
            (
                "inline&anchor",
                AnchorKind::Html,
                "<a id=\"inline&amp;anchor\">",
                7
            ),
            ("visible", AnchorKind::Html, "<span id=\"visible\">", 7),
        ]
    );
}

#[test]
fn raw_html_spans_cover_blocks_and_inline_tags() {
    let source = "<details>\n<summary>S</summary>\n</details>\n\nInline <br> and <!-- note --> text.\n\nNo `<code>` html.\n";
    let doc = parse(source);
    let seen: Vec<_> = doc
        .raw_html
        .iter()
        .map(|span| extent(source, span))
        .collect();
    assert_eq!(
        seen,
        [
            ("<details>\n<summary>S</summary>\n</details>", 1, 3),
            ("<br>", 5, 5),
            ("<!-- note -->", 5, 5),
        ]
    );
    assert_eq!(parse("Plain *text* only.\n").raw_html, []);
}

#[test]
fn links_and_images_keep_destination_syntax_and_span() {
    let source = "[inline](docs/a%20b.md#frag \"title\") ![image](img/p.png)\n\
                  <https://example.com/x> <team@example.com>\n\
                  [full][ref] [ref] [collapsed][]\n\n\
                  [ref]: ../target.md\n[collapsed]: c.md\n\n\
                  [undefined] and `[code](skipped.md)`\n";
    let doc = parse(source);
    let seen: Vec<_> = doc
        .links
        .iter()
        .map(|link| {
            (
                link.span.slice(source),
                link.destination.as_str(),
                link.kind,
                link.syntax,
                link.span.line.get(),
                link.span.col.get(),
            )
        })
        .collect();
    let (standard, link, image) = (LinkSyntax::Standard, LinkKind::Link, LinkKind::Image);
    assert_eq!(
        seen,
        [
            (
                "[inline](docs/a%20b.md#frag \"title\")",
                "docs/a%20b.md#frag",
                link,
                standard,
                1,
                1
            ),
            ("![image](img/p.png)", "img/p.png", image, standard, 1, 38),
            (
                "<https://example.com/x>",
                "https://example.com/x",
                link,
                LinkSyntax::Autolink,
                2,
                1
            ),
            (
                "<team@example.com>",
                "team@example.com",
                link,
                LinkSyntax::Email,
                2,
                25
            ),
            ("[full][ref]", "../target.md", link, standard, 3, 1),
            ("[ref]", "../target.md", link, standard, 3, 13),
            ("[collapsed][]", "c.md", link, standard, 3, 19),
        ]
    );
}

#[test]
fn link_destinations_cover_only_the_written_destination() {
    let source = "---\ntitle: é\n---\n\
                  Ünï [label (a)](docs/a%20(b).md#frag \"title\") ![alt](<img/my p.png>)\n\
                  [![badge](b.svg)](outer.md) <https://example.com/x> <team@example.com>\n\
                  [full][ref] [ref] [empty]() `[code](skipped.md)`\n\n\
                  [ref]: ../target.md 'Title'\n\n\
                  > [quoted]: <q r.md>\n";
    let doc = parse(source);
    let written: Vec<&str> = doc
        .link_destinations
        .iter()
        .map(|range| &source[range.clone()])
        .collect();
    assert_eq!(
        written,
        [
            "docs/a%20(b).md#frag",
            "img/my p.png",
            "b.svg",
            "outer.md",
            "https://example.com/x",
            "team@example.com",
            "../target.md",
            "q r.md",
        ]
    );
}

#[test]
fn code_blocks_record_kind_info_and_fence_closure() {
    let source = "```rust title=\"a.rs\"\nfn main() {}\n```\n\n\
                  > ~~~\n> quoted\n> ~~~\n\n\
                  - ```sh\n  in item\n\nafter list\n\n    indented block\n\n\
                  Inline `one` and `` two ` ``.\n";
    let doc = parse(source);
    let fenced = |info: &str, closed: bool| CodeBlockKind::Fenced {
        info: info.to_owned(),
        closed,
    };
    let seen: Vec<_> = doc
        .code_blocks
        .iter()
        .map(|block| (block.kind.clone(), extent(source, &block.span)))
        .collect();
    assert_eq!(
        seen,
        [
            (
                fenced("rust title=\"a.rs\"", true),
                ("```rust title=\"a.rs\"\nfn main() {}\n```", 1, 3)
            ),
            (fenced("", true), ("~~~\n> quoted\n> ~~~", 5, 7)),
            (fenced("sh", false), ("```sh\n  in item", 9, 10)),
            (CodeBlockKind::Indented, ("indented block", 14, 14)),
        ]
    );
    let inline: Vec<_> = doc
        .inline_code
        .iter()
        .map(|span| span.slice(source))
        .collect();
    assert_eq!(inline, ["`one`", "`` two ` ``"]);
    // The unclosed fence inside the list item stops before the indented block, not at EOF.
    assert_eq!(doc.unclosed_fence_at_eof(source), None);
}

#[test]
fn unclosed_fence_at_eof_is_reported_and_closed_fences_are_not() {
    for unclosed in [
        "Intro\n\n```\ncode\n",
        "Intro\n\n```python\ncode\n\n# swallowed heading\n",
        "Intro\n\n````\ncode\n```\n",
        "Intro\n\n~~~\n",
        "Intro\r\n\r\n```\r\ncode\r\n",
    ] {
        let doc = parse(unclosed);
        let block = doc.unclosed_fence_at_eof(unclosed);
        assert_eq!(
            block.map(|block| block.span.line.get()),
            Some(3),
            "`{unclosed}`"
        );
        assert_eq!(
            doc.headings,
            [],
            "an unclosed fence swallows later headings"
        );
    }
    for closed in [
        "```\ncode\n```\n",
        "```\ncode\n```",
        "```\n```\n",
        "~~~\ncode\n~~~~\n",
        "```\r\ncode\r\n```\r\n",
        "> ```\n> quoted\n\n## After\n",
        "    indented only\n",
        "No code at all.\n",
    ] {
        assert_eq!(
            parse(closed).unclosed_fence_at_eof(closed),
            None,
            "`{closed}`"
        );
    }
}

#[test]
fn wikilinks_and_block_ids_skip_code_and_keep_exact_spans() {
    let source = "Ünï [[Note#Section|alias]] and ![[image.png]] ^intro\n\n\
                  `[[inline code]]` then [[After]].\n\n\
                  ```\n[[fenced]] ^fenced-id\n```\n\n\
                  | [[Cell\\|Shown]] |\n|---|\n";
    let doc = parse(source);
    let seen: Vec<_> = doc
        .wikilinks
        .iter()
        .map(|link| {
            (
                link.span.slice(source),
                link.target.as_str(),
                link.embed,
                link.span.line.get(),
                link.span.col.get(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("[[Note#Section|alias]]", "Note", false, 1, 5),
            ("![[image.png]]", "image.png", true, 1, 32),
            ("[[After]]", "After", false, 3, 24),
            ("[[Cell\\|Shown]]", "Cell", false, 9, 3),
        ]
    );
    assert_eq!(
        doc.wikilinks[0].fragment,
        Some(WikilinkFragment::Heading("Section".to_owned()))
    );
    let ids: Vec<_> = doc
        .block_ids
        .iter()
        .map(|id| (id.id.as_str(), id.span.slice(source), id.span.line.get()))
        .collect();
    assert_eq!(ids, [("intro", "^intro", 1)]);
}

#[test]
fn claim_units_split_paragraphs_and_list_items_once_each() {
    let source = "First paragraph\nspans two lines.\n\n\
                  - tight one\n- tight two\n  - nested child\n    continues here\n  - second child\n\n\
                  1. loose first\n\n   still first item\n\n2. loose second\n\n\
                  > quoted claim\n\n\
                  # Heading is not a claim\n\n\
                  ```\ncode is not a claim\n```\n\n\
                  - \n\nLast paragraph.\n\n1.\n";
    let doc = parse(source);
    let (paragraph, item) = (ClaimUnitKind::Paragraph, ClaimUnitKind::ListItem);
    let seen: Vec<_> = doc
        .claim_units
        .iter()
        .map(|unit| (unit.kind, extent(source, &unit.span)))
        .collect();
    assert_eq!(
        seen,
        [
            (paragraph, ("First paragraph\nspans two lines.", 1, 2)),
            (item, ("- tight one", 4, 4)),
            (item, ("- tight two", 5, 5)),
            (item, ("- nested child\n    continues here", 6, 7)),
            (item, ("- second child", 8, 8)),
            (item, ("1. loose first\n\n   still first item", 10, 12)),
            (item, ("2. loose second", 14, 14)),
            (paragraph, ("quoted claim", 16, 16)),
            (paragraph, ("Last paragraph.", 26, 26)),
        ]
    );
}

#[test]
fn image_code_and_comments_alone_do_not_make_paragraphs_or_items_claims() {
    let source = "![diagram alt](arch.png)\n\n\
                  `standalone_code()`\n\n\
                  <!-- standalone comment -->\n\n\
                  Paragraph with `inline` prose.\n\n\
                  - ![diagram alt](arch.png)\n\
                  - `standalone_code()`\n\
                  - ```rust\n  let x = 1;\n  ```\n\
                  - <!-- note only -->\n\
                  - actual claim\n";
    let doc = parse(source);
    let seen: Vec<_> = doc
        .claim_units
        .iter()
        .map(|unit| (unit.kind, unit.span.slice(source)))
        .collect();
    assert_eq!(
        seen,
        [
            (ClaimUnitKind::Paragraph, "Paragraph with `inline` prose."),
            (ClaimUnitKind::ListItem, "- actual claim"),
        ]
    );
}

#[test]
fn item_text_after_a_nested_list_becomes_its_own_paragraph_unit() {
    let source = "- parent\n\n  - child\n\n  ![trailing image](x.png)\n\n  trailing parent text\n";
    let doc = parse(source);
    let seen: Vec<_> = doc
        .claim_units
        .iter()
        .map(|unit| (unit.kind, extent(source, &unit.span)))
        .collect();
    assert_eq!(
        seen,
        [
            (ClaimUnitKind::ListItem, ("- parent", 1, 1)),
            (ClaimUnitKind::ListItem, ("- child", 3, 3)),
            (ClaimUnitKind::Paragraph, ("trailing parent text", 7, 7)),
        ]
    );
}

#[test]
fn body_offsets_are_translated_past_frontmatter_in_document_coordinates() {
    let source = "---\r\ntitle: \"Ünïcödé ✓\"\r\nup: \"[[Parent]]\"\r\n---\r\n\
                  # Hé {#h}\r\n\r\nSee [[Body]] and [doc](a.md) `x`.\r\n";
    let doc = parse(source);
    let body_start = source.find("# Hé").expect("body");
    assert_eq!(doc.body, body_start..source.len());
    assert!(matches!(
        doc.frontmatter,
        FrontmatterState::Parsed { body_start_offset, body_start_line, .. }
            if body_start_offset == body_start && body_start_line.get() == 5
    ));

    assert_eq!(extent(source, &doc.headings[0].span), ("# Hé {#h}", 5, 5));
    assert_eq!(doc.headings[0].custom_id.as_deref(), Some("h"));
    let link = &doc.links[0].span;
    assert_eq!(
        (link.slice(source), link.line.get(), link.col.get()),
        ("[doc](a.md)", 7, 18)
    );
    let wikilink = &doc.wikilinks[0].span;
    assert_eq!(
        (
            wikilink.slice(source),
            wikilink.line.get(),
            wikilink.col.get()
        ),
        ("[[Body]]", 7, 5)
    );
    assert_eq!(
        doc.wikilinks.len(),
        1,
        "frontmatter links are not body links"
    );
    assert_eq!(doc.inline_code[0].slice(source), "`x`");
    assert_eq!(extent(source, &doc.claim_units[0].span).1, 7);

    let front = &doc.frontmatter.wikilinks()[0];
    assert_eq!(
        (
            front.link.span.slice(source),
            front.link.span.line.get(),
            front.link.span.col.get()
        ),
        ("[[Parent]]", 3, 6)
    );
}

#[test]
fn broken_frontmatter_never_suppresses_body_parsing() {
    let invalid_yaml = "---\ntitle: [unclosed\n---\n# Heading\n\n[link](a.md) [[Wiki]]\n";
    let doc = parse(invalid_yaml);
    assert!(matches!(
        &doc.frontmatter,
        FrontmatterState::Invalid { line, .. } if line.get() == 3
    ));
    assert_eq!(doc.headings[0].span.line.get(), 4);
    assert_eq!(doc.links[0].span.line.get(), 6);
    assert_eq!(doc.wikilinks[0].span.line.get(), 6);

    let unclosed = "---\ntitle: x\n\n# Heading\n\nSee [[Wiki]].\n";
    let doc = parse(unclosed);
    assert!(matches!(
        &doc.frontmatter,
        FrontmatterState::Invalid { line, body_start_offset: 4, .. } if line.get() == 1
    ));
    assert_eq!(doc.body, 4..unclosed.len());
    assert_eq!(doc.headings[0].span.line.get(), 4);
    assert_eq!(doc.wikilinks[0].span.line.get(), 6);
}

#[test]
fn documents_without_frontmatter_or_content_parse_cleanly() {
    let empty = parse("");
    assert_eq!(empty.frontmatter, FrontmatterState::Absent);
    assert_eq!(empty.body, 0..0);
    assert_eq!(empty.claim_units, []);

    let bom = "\u{feff}# Title\n";
    let doc = parse(bom);
    assert_eq!(doc.body, 3..bom.len());
    assert_eq!(doc.headings[0].text, "Title");
    assert_eq!(
        doc.headings[0].span.col.get(),
        2,
        "the BOM occupies column 1"
    );
}

#[test]
fn heading_metadata_is_literal_and_overrides_automatic_slugs() {
    for dialect in [SluggerDialect::Gfm, SluggerDialect::Toc] {
        let source = "## History {: #early .section title=\"a b\" }\n\nHistory {.section}\n-----\n\n## History\n\n## {:#2026.début}\n\n## Next { #id }\n\n## Name {#alias .class}\n";
        for (duplicates, repeated) in [
            (DuplicateHeadingSlugs::Suffix, "history-1"),
            (DuplicateHeadingSlugs::Error, "history"),
        ] {
            let doc = ParsedDoc::parse_with(
                source,
                MarkdownOptions {
                    dialect,
                    duplicates,
                    ..MarkdownOptions::default()
                },
            );
            assert_eq!(
                doc.anchors
                    .iter()
                    .map(|a| a.id.as_str())
                    .collect::<Vec<_>>(),
                ["early", "history", repeated, "2026.début", "id", "alias"]
            );
            assert_eq!(doc.headings[0].text, "History");
            assert_eq!(doc.headings[1].text, "History");
            assert!(doc.headings[3].is_ghost);
        }
    }
    // Walk passes only the final literal plain-text run (inline code and escapes stay visible).
    for marker in [r"\{: #id }", "`{: #id }`"] {
        let doc = parse(&format!("## Heading {marker}\n"));
        assert_eq!(doc.headings[0].text, "Heading {: #id }");
        assert_eq!(doc.headings[0].custom_id, None);
    }
}

#[test]
fn html_ids_come_from_opening_tags_outside_raw_text() {
    let source = r#"<div ID='root' title="<span id='fake'>">
<h1 id=a><h2 id=b><h3 id=c><H4 id=d><h5 id=e><h6 id=f>
<script id='script'>const text = '<i id="fake">';</script>
<style><span id=bad></style>
<span name=no id="x&amp;y"></span><!-- <b id=hidden> -->
</div>

<iframe src="https://example.org" />

<a id="after-self-closing"></a>

<iframe src="x">
<span id="ignored">

<a id="after-unclosed-block"></a>

Inline <iframe src="x"/> <textarea><a id="fake"></textarea> <A NAME=legacy>.

Unclosed inline <textarea> in paragraph.

Next paragraph <a id="after-paragraph"></a>.

## Heading with unclosed <iframe src="x">

After heading <a id="after-heading"></a>.
"#;
    let doc = parse(source);
    assert_eq!(
        doc.anchors
            .iter()
            .map(|a| a.id.as_str())
            .collect::<Vec<_>>(),
        [
            "root",
            "a",
            "b",
            "c",
            "d",
            "e",
            "f",
            "script",
            "x&y",
            "after-self-closing",
            "after-unclosed-block",
            "legacy",
            "after-paragraph",
            "heading-with-unclosed",
            "after-heading",
        ]
    );
    assert_eq!(
        doc.anchors[0].span.slice(source),
        r#"<div ID='root' title="<span id='fake'>">"#
    );
}

fn extended(source: &str) -> ParsedDoc {
    ParsedDoc::parse_with(
        source,
        MarkdownOptions {
            admonition_tabs: true,
            jsx_components: true,
            ..MarkdownOptions::default()
        },
    )
}

#[test]
fn container_spans_use_original_bytes_across_insertions_and_dedents() {
    let source = concat!(
        "\u{feff}---\r\nk: v\r\n---\r\n!!! note\r\n\r\n    α [x](bad)\r\n",
        "<Tabs>\r\n  <TabItem label='a > b'>\r\n    β [y](bad2) `sample`\r\n",
        "    ## Title {:#here}\r\n    <div id='real'>\r\n  </TabItem>\r\n</Tabs>\r\n[z](end)\r\n"
    );
    let doc = extended(source);
    assert_eq!(doc.links[0].span.bytes, 38..46);
    assert_eq!(doc.link_destinations[0], 42..45);
    let uses: Vec<_> = doc
        .links
        .iter()
        .map(|link| {
            let span = &link.span;
            (span.slice(source), span.line.get(), span.col.get())
        })
        .collect();
    assert_eq!(
        uses,
        [("[x](bad)", 6, 7), ("[y](bad2)", 9, 7), ("[z](end)", 14, 1)]
    );
    assert_eq!(
        doc.link_destinations
            .iter()
            .map(|span| &source[span.clone()])
            .collect::<Vec<_>>(),
        ["bad", "bad2", "end"]
    );
    assert_eq!(doc.inline_code[0].slice(source), "`sample`");
    assert_eq!(doc.headings[0].span.slice(source), "## Title {:#here}");
    assert_eq!(doc.anchors[1].span.slice(source), "<div id='real'>");
    assert_eq!(doc.raw_html.len(), 1);
    assert_eq!(
        extent(source, &doc.raw_html[0]),
        ("<div id='real'>", 11, 11)
    );
    assert_eq!(
        doc.claim_units[2].span.slice(source),
        "β [y](bad2) `sample`"
    );
}

#[test]
fn containers_share_references_and_slug_order_without_replaying_links() {
    let source = r#"## Topic
[before][in]

!!! note
    [direct](one)

    === "Nested"

        <Aside id="prop">
            ## Topic
            ![use][out]

            [in]: inside.md
        </Aside>
    [dedent](two)
Setext title
------------
[after][in]

[out]: outside.png
## Topic
"#;
    let doc = extended(source);
    assert_eq!(
        doc.links
            .iter()
            .map(|link| (link.span.slice(source), link.destination.as_str()))
            .collect::<Vec<_>>(),
        [
            ("[before][in]", "inside.md"),
            ("[direct](one)", "one"),
            ("![use][out]", "outside.png"),
            ("[dedent](two)", "two"),
            ("[after][in]", "inside.md")
        ]
    );
    assert_eq!(
        doc.link_destinations
            .iter()
            .map(|span| &source[span.clone()])
            .collect::<Vec<_>>(),
        ["one", "inside.md", "two", "outside.png"]
    );
    assert_eq!(
        doc.anchors
            .iter()
            .map(|a| a.id.as_str())
            .collect::<Vec<_>>(),
        ["topic", "topic-1", "setext-title", "topic-2"]
    );
    assert_eq!(doc.raw_html, []);
}

#[test]
fn child_code_and_comments_cannot_close_or_open_containers() {
    let source = r"<Callout>
    [first](one)

        [hidden](code)
        </Callout>

    ~~~
    </Callout>

    !!! note
        [hidden](fenced) [[hidden]] ^hidden
    ~~~

    <!--
    </Callout>
    -->
    [last](two) `[hidden](inline)` [[visible]] ^visible
</Callout>
[after](three)
";
    let doc = extended(source);
    assert_eq!(
        doc.links
            .iter()
            .map(|link| link.destination.as_str())
            .collect::<Vec<_>>(),
        ["one", "two", "three"]
    );
    assert_eq!(doc.wikilinks.len(), 1);
    assert_eq!(doc.block_ids.len(), 1);
    assert_eq!(doc.code_blocks.len(), 2);
    assert!(matches!(doc.code_blocks[0].kind, CodeBlockKind::Indented));
    assert!(matches!(
        doc.code_blocks[1].kind,
        CodeBlockKind::Fenced { closed: true, .. }
    ));
    assert_eq!(doc.raw_html.len(), 1);
    assert_eq!(
        doc.raw_html[0].slice(source),
        "<!--\n    </Callout>\n    -->"
    );
}

#[test]
fn ambiguous_containers_keep_commonmark_behavior() {
    for source in [
        "!!!\n\n    [code](bad)\n",
        "???\n\n    [code](bad)\n",
        "Title\n===\n\n    [code](bad)\n",
        "=== unquoted\n\n    [code](bad)\n",
        "    !!! note\n\n        [code](bad)\n",
        "    <Callout>\n    [code](bad)\n    </Callout>\n",
        "<Callout />\n[html](bad)\n",
        "<Callout>\n[html](bad)\n</Other>\n",
        "<Outer>\n<Inner>\n[html](bad)\n</Outer>\n</Inner>\n",
        "<DIV>\n<Aside>\n[html](bad)\n</Aside>\n</DIV>\n",
        "<DETAILS>\n[html](bad)\n</DETAILS>\n",
        "<A>\n[html](bad)\n</A>\n",
        "<!--\n!!! tip\n    [html](bad)\n<Callout>\n[html](bad)\n</Callout>\n-->\n",
        "```md\n!!! tip\n    [code](bad)\n<Aside>\n[code](bad)\n</Aside>\n```\n",
    ] {
        assert_eq!(extended(source), parse(source), "{source}");
    }
}

#[test]
fn adjacent_components_after_child_html_still_expose_markdown() {
    let source = "<Aside>\n<div id='child'>text</div>\n</Aside>\n<Aside>\n[next](two)\n</Aside>\n";
    let doc = extended(source);
    assert_eq!(doc.links.len(), 1);
    assert_eq!(doc.links[0].span.slice(source), "[next](two)");
    assert_eq!(doc.raw_html.len(), 1);
    assert_eq!(doc.raw_html[0].slice(source), "<div id='child'>text</div>");
}
