//! `doclint schema`: one section table that renders both the text and JSON Schema views.
//!
//! Every accepted `doclint.toml` key is declared once in `sections`. A unit test compares
//! each section's keys with the keys the private parser accepts, and every example is
//! compiled, so this description cannot drift from the config contract.

use std::error::Error;
use std::fmt::{self, Write as _};

use serde_json::{Map, Value as JsonValue, json};

use crate::config::{
    DEFAULT_EXTERNAL_SCHEMES, DEFAULT_IGNORE, DEFAULT_INCLUDE, DocScope, DuplicateHeadingSlugs,
    EnumVariant, FrontmatterType, SemanticMode, Severity, SluggerDialect,
};

/// Name of the root section describing the whole file.
const ROOT: &str = "doclint.toml";

/// Unknown section name passed to `doclint schema`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownSection {
    requested: String,
}

impl fmt::Display for UnknownSection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let known: Vec<&str> = sections().iter().map(|section| section.name).collect();
        write!(
            f,
            "unknown schema section `{}`; expected one of: {}",
            self.requested,
            known.join(", ")
        )
    }
}

impl Error for UnknownSection {}

/// Part of the configuration schema to render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaView<'a> {
    /// Table of contents as text; the whole file as JSON Schema.
    Overview,
    /// Every section with its keys and example as text; the whole file as JSON Schema.
    All,
    /// One section by name, such as `settings` or `rules.pattern`.
    Section(&'a str),
}

/// Renders one view of the schema as plain text.
pub fn render_text(view: SchemaView<'_>) -> Result<String, UnknownSection> {
    let sections = sections();
    match view {
        SchemaView::Overview => Ok(overview(&sections)),
        SchemaView::All => Ok(all(&sections)),
        SchemaView::Section(name) => {
            let section = find(&sections, name)?;
            Ok(format!(
                "{}\n{}",
                section.keys_text(),
                section.example_text()
            ))
        }
    }
}

/// Renders JSON Schema for the whole file, or for one section's table.
pub fn render_json(view: SchemaView<'_>) -> Result<String, UnknownSection> {
    let sections = sections();
    let schema = match view {
        SchemaView::Section(name) => find(&sections, name)?.json(&sections),
        SchemaView::Overview | SchemaView::All => {
            let mut schema = find(&sections, ROOT)?.json(&sections);
            if let Some(root) = schema.as_object_mut() {
                root.insert(
                    "$schema".to_owned(),
                    json!("https://json-schema.org/draft/2020-12/schema"),
                );
                root.insert("title".to_owned(), json!(ROOT));
            }
            schema
        }
    };
    Ok(format!("{schema:#}\n"))
}

fn find<'a>(sections: &'a [Section], name: &str) -> Result<&'a Section, UnknownSection> {
    sections
        .iter()
        .find(|section| section.name == name)
        .ok_or_else(|| UnknownSection {
            requested: name.to_owned(),
        })
}

fn overview(sections: &[Section]) -> String {
    let width = sections.iter().map(|section| section.name.len()).max();
    let width = width.unwrap_or(0);
    let mut out = String::from("doclint.toml sections:\n\n");
    for section in sections {
        let _ = writeln!(out, "  {:<width$}  {}", section.name, section.summary);
    }
    out.push_str(
        "\nRun `doclint schema <section>` for a section's keys and an example,\n\
         `doclint schema --all` for every section's keys and examples,\n\
         or `doclint schema --format json` for the JSON Schema of every section at once.\n",
    );
    out
}

/// Every section's keys and example. Sections of one family share an example, which is
/// printed after the first of them; the others name that section.
fn all(sections: &[Section]) -> String {
    let mut out = String::new();
    for section in sections {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&section.keys_text());
        out.push('\n');
        match sections
            .iter()
            .find(|other| other.example == section.example)
        {
            Some(first) if first.name != section.name => {
                let _ = writeln!(out, "Example: see `{}`.", first.name);
            }
            _ => out.push_str(&section.example_text()),
        }
    }
    out
}

/// Value type of one config key.
enum Type {
    Bool,
    Text,
    Regex,
    Glob,
    RepoPath,
    Texts,
    Globs,
    Selectors,
    /// Single-source enum vocabulary: `(name, description)` variants and its JSON Schema.
    Enum(Vec<(&'static str, &'static str)>, JsonValue),
    TextMap,
    TextListMap,
    /// One nested table described by another section.
    Table(&'static str),
    /// Array of tables described by another section.
    Tables(&'static str),
    /// Table keyed by a user-chosen name, each value described by another section.
    TableMap(&'static str),
}

fn vocabulary<T: Copy>(variants: &'static [EnumVariant<T>], schema: JsonValue) -> Type {
    let variants = variants
        .iter()
        .map(|variant| (variant.name, variant.description));
    Type::Enum(variants.collect(), schema)
}

impl Type {
    fn label(&self) -> String {
        match self {
            Self::Bool => "bool".to_owned(),
            Self::Text => "string".to_owned(),
            Self::Regex => "regex".to_owned(),
            Self::Glob => "glob".to_owned(),
            Self::RepoPath => "repo path".to_owned(),
            Self::Texts => "list of strings".to_owned(),
            Self::Globs => "list of globs".to_owned(),
            Self::Selectors => "list of rule selectors".to_owned(),
            Self::Enum(variants, _) => {
                let names: Vec<&str> = variants.iter().map(|(name, _)| *name).collect();
                names.join(" | ")
            }
            Self::TextMap => "table of strings".to_owned(),
            Self::TextListMap => "table of string lists".to_owned(),
            Self::Table(section) => format!("table, see `{section}`"),
            Self::Tables(section) => format!("array of tables, see `{section}`"),
            Self::TableMap(section) => format!("table keyed by name, see `{section}`"),
        }
    }

    fn json(&self, sections: &[Section]) -> JsonValue {
        let nested = |name: &str| {
            find(sections, name).map_or(JsonValue::Null, |section| section.json(sections))
        };
        let strings = json!({ "type": "array", "items": { "type": "string" } });
        match self {
            Self::Bool => json!({ "type": "boolean" }),
            Self::Text | Self::Glob | Self::RepoPath => json!({ "type": "string" }),
            Self::Regex => json!({ "type": "string", "format": "regex" }),
            Self::Texts | Self::Globs | Self::Selectors => strings,
            Self::Enum(_, schema) => schema.clone(),
            Self::TextMap => {
                json!({ "type": "object", "additionalProperties": { "type": "string" } })
            }
            Self::TextListMap => json!({ "type": "object", "additionalProperties": strings }),
            Self::Table(section) => nested(section),
            Self::Tables(section) => json!({ "type": "array", "items": nested(section) }),
            Self::TableMap(section) => {
                json!({ "type": "object", "additionalProperties": nested(section) })
            }
        }
    }
}

/// One accepted key of a section.
struct Field {
    name: &'static str,
    ty: Type,
    required: bool,
    /// Default rendered as TOML, or empty when the key is simply unset by default.
    default: String,
    doc: &'static str,
}

fn required(name: &'static str, ty: Type, doc: &'static str) -> Field {
    Field {
        name,
        ty,
        required: true,
        default: String::new(),
        doc,
    }
}

fn optional(name: &'static str, ty: Type, default: &str, doc: &'static str) -> Field {
    Field {
        name,
        ty,
        required: false,
        default: default.to_owned(),
        doc,
    }
}

fn toml_list(values: &[&str]) -> String {
    let quoted: Vec<String> = values.iter().map(|value| format!("\"{value}\"")).collect();
    format!("[{}]", quoted.join(", "))
}

/// One table of `doclint.toml`.
struct Section {
    name: &'static str,
    /// TOML header that opens the table.
    header: &'static str,
    summary: &'static str,
    fields: Vec<Field>,
    /// Complete `doclint.toml` snippet that compiles on its own.
    example: &'static str,
}

impl Section {
    /// Header, summary, and every key with its type, default, and enum values.
    fn keys_text(&self) -> String {
        let mut out = format!("{} — {}\n", self.header, self.summary);
        for field in &self.fields {
            let presence = match (field.required, field.default.as_str()) {
                (true, _) => "required".to_owned(),
                (false, "") => "optional".to_owned(),
                (false, default) => format!("default {default}"),
            };
            let _ = write!(
                out,
                "\n  {}  ({}; {presence})\n      {}\n",
                field.name,
                field.ty.label(),
                field.doc
            );
            if let Type::Enum(variants, _) = &field.ty {
                for (name, description) in variants {
                    let _ = writeln!(out, "        {name}: {description}");
                }
            }
        }
        out
    }

    fn example_text(&self) -> String {
        let mut out = String::from("Example:\n\n");
        for line in self.example.lines() {
            let indent = if line.is_empty() { "" } else { "  " };
            let _ = writeln!(out, "{indent}{line}");
        }
        out
    }

    fn json(&self, sections: &[Section]) -> JsonValue {
        let mut properties = Map::new();
        for field in &self.fields {
            let mut schema = field.ty.json(sections);
            if let Some(object) = schema.as_object_mut() {
                object.insert("description".to_owned(), json!(field.doc));
            }
            properties.insert(field.name.to_owned(), schema);
        }
        let required: Vec<&str> = self
            .fields
            .iter()
            .filter(|field| field.required)
            .map(|field| field.name)
            .collect();
        json!({
            "type": "object",
            "description": self.summary,
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        })
    }
}

fn sections() -> Vec<Section> {
    let mut sections = vec![
        root_section(),
        settings_section(),
        semantic_settings_section(),
    ];
    sections.extend(kind_sections());
    sections.extend(text_rule_sections());
    sections.extend(corpus_rule_sections());
    sections.extend(facts_sections());
    sections.extend(semantic_sections());
    sections
}

// The section tables below keep one key per line, so they are exempt from rustfmt.

#[rustfmt::skip]
fn root_section() -> Section {
    Section {
        name: ROOT,
        header: "doclint.toml",
        summary: "Whole file. A missing file means zero-config defaults.",
        fields: vec![
            optional("settings", Type::Table("settings"), "", "Global file selection, rule selection, and link settings."),
            optional("kinds", Type::Tables("kinds"), "", "Document kinds; the first kind that matches a document classifies it."),
            optional("rules", Type::Table("rules"), "", "Custom rules by family."),
        ],
        example: r#"[settings]
extend_ignore = ["vendor/**"]

[[kinds]]
name = "adr"
files = ["docs/adr/*.md"]"#,
    }
}

#[rustfmt::skip]
fn settings_section() -> Section {
    Section {
        name: "settings",
        header: "[settings]",
        summary: "Global file selection, rule selection, and link settings. Globs and paths are relative to the lint root; `*` stays within one directory and `**` crosses directories.",
        fields: vec![
            optional("min_version", Type::Text, "", "Oldest `doclint` release this config works with, as `MAJOR.MINOR.PATCH`. An older one stops and says to upgrade, before it judges the rest of the file. Releases that predate this key report it as unknown."),
            optional("include", Type::Globs, &toml_list(DEFAULT_INCLUDE), "Files to lint."),
            optional("ignore", Type::Globs, &toml_list(DEFAULT_IGNORE), "Files never linted. Setting it replaces the defaults; `[]` clears them, but `respect_gitignore` still applies."),
            optional("extend_ignore", Type::Globs, "[]", "Appended to `ignore` or to its defaults."),
            optional("respect_gitignore", Type::Bool, "true", "Also exclude files matched by Git ignore rules (`.gitignore`, `.git/info/exclude`, and global Git excludes) when inside a Git repository, even a file that Git tracks. `false` keeps them. Composes with `ignore`/`extend_ignore`; hidden dotfiles (such as `.github/`) and `.ignore` files stay unfiltered, and existing relative link targets on disk still resolve."),
            optional("select", Type::Selectors, "", "Exact set of enabled rules: `ALL`, rule IDs, or ID prefixes. `ALL` and prefixes include opt-in rules. Unset enables every default-on rule."),
            optional("ignore_rules", Type::Selectors, "[]", "Rules switched off everywhere. Wins over every `select`."),
            optional("slugger", vocabulary(SluggerDialect::VARIANTS, SluggerDialect::json_schema()), "\"gfm\"", "Heading anchor slugger."),
            optional("duplicate_heading_slugs", vocabulary(DuplicateHeadingSlugs::VARIANTS, DuplicateHeadingSlugs::json_schema()), "\"suffix\"", "Repeated automatic heading slugs. An explicit heading ID always replaces the automatic slug."),
            optional("admonition_tab_files", Type::Globs, "[]", "Parse four-space Markdown bodies of admonitions and quoted tabs in matching files. Does not expand include."),
            optional("jsx_component_files", Type::Globs, "[]", "Parse Markdown inside balanced standalone JSX component tags in matching files. Does not expand include."),
            optional("external_schemes", Type::Texts, &toml_list(DEFAULT_EXTERNAL_SCHEMES), "URL schemes treated as external links and not resolved. Setting it replaces the defaults; `[]` leaves none. Any other `scheme://` link is `LNK001`. A `//host` link counts as external unless the opt-in `LNK006` is on."),
            optional("extend_external_schemes", Type::Texts, "[]", "Appended to `external_schemes` or to its defaults, such as `[\"app\", \"ui\"]`."),
            optional("reserved_heading_ids", Type::Texts, "[]", "Heading IDs the rendering layout reserves; a heading that uses one is `STR001`."),
            optional("root_link_base", Type::RepoPath, "", "Directory that root-relative links (`/guide.md`) resolve against. Unset means the lint root. The opt-in `LNK005` forbids these links."),
            optional("generated_targets", Type::Globs, "[]", "Allow absent build outputs at these normalized paths for links, images and in-repo `file:` URLs. Existing files still receive normal checks. Git ignore rules alone never exempt a link."),
            optional("link_fallback_extensions", Type::Texts, "[]", "For a missing Markdown link without a trailing slash whose suffix is not in `link_extension_aliases`, append these dotted alphanumeric extensions in order. All link fallbacks use indexed files only, match case exactly and exclude images, wikilinks and `file:` URLs."),
            optional("link_index_files", Type::Texts, "[]", "Literal filenames to try in order for Markdown links to a directory or the root. Without an indexed match the link stays a directory link."),
            optional("link_extension_aliases", Type::TextListMap, "{}", "Replace a missing Markdown link's final published extension with each source extension in order, once. Use dotted alphanumeric extensions and nonempty lists without duplicates or self-aliases."),
            optional("file_url_roots", Type::TextMap, "{}", "Maps a `file:` URL prefix to a directory, relative to the lint root or absolute, so links below it are checked. A key is an absolute path (`/home/me/vault`, `C:/vault`) or a `file:` URL, which may name a host (`file://host/share`). Hosts and drive letters match in any case, the rest of the path exactly; the longest prefix wins. A relative, root-only, `.`/`..`, or `//host/share` key is rejected."),
            optional("ignore_unmounted_file_urls", Type::Texts, "[]", "`file:` URL prefixes that are not mounted on this machine: links below one are skipped instead of `LNK003`, and the verdict counts them where `LNK003` is on. Same syntax as a `file_url_roots` key, plus a whole host as `file://host`. A `file_url_roots` prefix always wins, so an entry at or below one is rejected."),
            optional("semantic", Type::Table("settings.semantic"), "", "How `[[rules.semantic]]` rules run."),
        ],
        example: r#"[settings]
min_version = "0.3.1"
include = ["**/*.md", "**/*.mdx"]
duplicate_heading_slugs = "error"
admonition_tab_files = ["docs/**/*.md"]
jsx_component_files = ["**/*.mdx"]
extend_ignore = ["vendor/**"]
# Also lint files matched by .gitignore, .git/info/exclude, and global Git excludes.
# respect_gitignore = false
select = ["ALL"]
ignore_rules = ["STR003"]
# Links such as `app://open` are external, like `https://`.
extend_external_schemes = ["app", "ui"]
generated_targets = ["docs/reference/*.md"]
link_fallback_extensions = [".md", ".mdx"]
link_index_files = ["index.md", "README.md"]
link_extension_aliases = { ".html" = [".md", ".mdx"] }
# Not mounted on this machine: skipped instead of reported.
ignore_unmounted_file_urls = ["file://wsl.localhost/Other", "file://offline"]

# `file:` URLs below a key are checked against the directory it maps to.
[settings.file_url_roots]
"/home/me/vault" = "."
"/Z:/docs" = "docs"
"file://wsl.localhost/Distro/home/me/vault" = "."
"file://wsl$/Distro/home/me/vault" = ".""#,
    }
}

#[rustfmt::skip]
fn kind_sections() -> Vec<Section> {
    const EXAMPLE: &str = r#"[[kinds]]
name = "adr"
files = ["docs/adr/*.md"]
exclude = ["docs/adr/README.md", "docs/adr/template.md"]
required_headings = ["Decision"]

[kinds.frontmatter]
required_block = true
conditionals = [{ field = "status", equals = ["superseded"], require = ["superseded_by"] }]
# `docs/adr/2024-03-01-use-rust.md` must set `date: 2024-03-01`.
filename_date_matches = "date"

[kinds.frontmatter.fields.status]
required = true
enum = ["proposed", "accepted", "superseded"]

# Reported as a warning while existing documents catch up.
[kinds.frontmatter.fields.date]
required = true
type = "date"
severity = "warning""#;
    vec![
        Section {
            name: "kinds",
            header: "[[kinds]]",
            summary: "Document kinds. The first kind that matches a document sets its scope, schema, and rule selection; unmatched documents are `live`.",
            fields: vec![
                required("name", Type::Text, "Unique kind name."),
                required("files", Type::Globs, "Documents that belong to the kind."),
                optional("exclude", Type::Globs, "[]", "Documents matching `files` that do not belong to the kind, such as an index or a template. A later kind may still match them."),
                optional("scope", vocabulary(DocScope::VARIANTS, DocScope::json_schema()), "\"live\"", "Lifecycle scope of matching documents."),
                optional("required_headings", Type::Texts, "[]", "Heading texts every document must contain (`KND001`)."),
                optional("required_phrases", Type::Texts, "[]", "Phrases every document must contain (`KND002`)."),
                optional("select", Type::Selectors, "", "Replaces `settings.select` for this kind."),
                optional("ignore_rules", Type::Selectors, "[]", "Rules switched off for this kind, on top of `settings.ignore_rules`."),
                optional("frontmatter", Type::Table("kinds.frontmatter"), "", "Frontmatter schema."),
            ],
            example: EXAMPLE,
        },
        Section {
            name: "kinds.frontmatter",
            header: "[kinds.frontmatter]",
            summary: "Frontmatter schema of a kind.",
            fields: vec![
                optional("required_block", Type::Bool, "false", "Require a frontmatter block (`FMT001`)."),
                optional("allow_unknown", Type::Bool, "true", "Accept keys without a field spec; `false` reports them as `FMT003`."),
                optional("filename_pattern", Type::Regex, "", "Pattern the whole file name must match (`FMT005`)."),
                optional("dir_date_matches", Type::Text, "", "Date field that must equal the parent directory's `YYYY-MM-DD` prefix (`FMT005`)."),
                optional("filename_date_matches", Type::Text, "", "Date field that must equal the file name's `YYYY-MM-DD` prefix (`FMT005`). A document without the field is not compared; one that has the field under an undated file name is a finding."),
                optional("conditionals", Type::Tables("kinds.frontmatter.conditionals"), "[]", "Requirements that depend on another field's value."),
                optional("fields", Type::TableMap("kinds.frontmatter.fields"), "{}", "Per-field constraints keyed by field name."),
            ],
            example: EXAMPLE,
        },
        Section {
            name: "kinds.frontmatter.fields",
            header: "[kinds.frontmatter.fields.<name>]",
            summary: "Constraints of one frontmatter field (`FMT002`, `FMT004`, and the `FMT005` date checks).",
            fields: vec![
                optional("required", Type::Bool, "false", "The field must be present. Contradicts `deprecated`."),
                optional("type", vocabulary(FrontmatterType::VARIANTS, FrontmatterType::json_schema()), "", "Expected YAML type. Unset accepts any type."),
                optional("enum", Type::Texts, "", "Allowed values."),
                optional("aliases", Type::Texts, "[]", "Alternate keys accepted for the field and reported for renaming. Must not collide with another field or alias."),
                optional("csv", Type::Bool, "false", "The value is a comma-separated string validated item by item. Needs a string `type`."),
                optional("pattern", Type::Regex, "", "Pattern the whole value must match."),
                optional("deprecated", Type::Bool, "false", "Report any use of the field."),
                optional("severity", vocabulary(Severity::VARIANTS, Severity::json_schema()), "", "Severity of every finding about this field: `FMT002`, `FMT004`, and an `FMT005` date mismatch. Unset keeps each rule's default, so a schema can be adopted field by field."),
            ],
            example: EXAMPLE,
        },
        Section {
            name: "kinds.frontmatter.conditionals",
            header: "[[kinds.frontmatter.conditionals]]",
            summary: "When `field` equals one of `equals`, every `require` field must be present (`FMT002`).",
            fields: vec![
                required("field", Type::Text, "Field whose value triggers the requirement."),
                required("equals", Type::Texts, "Trigger values."),
                required("require", Type::Texts, "Fields that must then be present."),
            ],
            example: EXAMPLE,
        },
    ]
}

/// Header keys shared by every custom rule family.
#[rustfmt::skip]
fn header_fields() -> Vec<Field> {
    vec![
        required("id", Type::Text, "Unique rule ID (`[A-Za-z0-9][A-Za-z0-9._-]*`), distinct from built-in codes and `ALL`."),
        optional("severity", vocabulary(Severity::VARIANTS, Severity::json_schema()), "\"error\"", "Severity of the rule's findings."),
        optional("description", Type::Text, "", "One-line summary of the rule in `doclint rules` and `--explain`; never part of a finding. Unset uses `message`, or else a summary generated from the rule's keys."),
        optional("message", Type::Text, "", "Fixed text that replaces the message of every finding. Omit it to keep the per-finding message, which names the offending path, text, or check. Pattern rules with `only_new_text` and semantic `diff` rules still quote the new text after it."),
        optional("remedy", Type::Text, "", "Fixed text that replaces the fix guidance of every finding. Omit it to keep the per-finding remedy."),
    ]
}

/// Header keys, the `files` / `exclude` document matcher, then the family's own keys.
#[rustfmt::skip]
fn doc_rule_fields(extra: Vec<Field>) -> Vec<Field> {
    let mut fields = header_fields();
    fields.push(optional("files", Type::Globs, "", "Documents the rule checks. Unset checks every linted document."));
    fields.push(optional("exclude", Type::Globs, "[]", "Documents the rule skips."));
    fields.extend(extra);
    fields
}

#[rustfmt::skip]
fn text_rule_sections() -> Vec<Section> {
    const VOCABULARY: &str = r#"[[rules.vocabulary]]
id = "terms"
terms = [{ prefer = "GitHub", avoid = ["Github", "git hub"] }]"#;
    vec![
        Section {
            name: "rules",
            header: "[rules]",
            summary: "Custom rules by family. Rules are on unless a `select` or `ignore_rules` excludes their `id`, and check `live` documents only. To excuse one finding, end the line above it with `<!-- doclint-disable-next-line RULE-ID -- reason -->`; this does not work for `[[rules.semantic]]` rules and for pattern rules with `only_new_text`.",
            fields: vec![
                optional("pattern", Type::Tables("rules.pattern"), "[]", "Regex bans and requirements."),
                optional("vocabulary", Type::Tables("rules.vocabulary"), "[]", "Controlled vocabulary."),
                optional("path_refs", Type::Tables("rules.path_refs"), "[]", "Backticked repository paths."),
                optional("registry", Type::Tables("rules.registry"), "[]", "Index document parity with files on disk."),
                optional("generated", Type::Tables("rules.generated"), "[]", "Marker-bounded generated sections."),
                optional("facts", Type::Tables("rules.facts"), "[]", "Typed cross-document facts."),
                optional("semantic", Type::Tables("rules.semantic"), "[]", "Opt-in decision-model checks."),
            ],
            example: "[[rules.pattern]]\nid = \"no-todo\"\npattern = \"TODO\"",
        },
        Section {
            name: "rules.pattern",
            header: "[[rules.pattern]]",
            summary: "Bans a regex in the document body and, on request, the frontmatter, or requires it at least once per document. A match that overlaps skipped text is ignored.",
            fields: doc_rule_fields(vec![
                required("pattern", Type::Regex, "Regex searched in the document body, and in the frontmatter with `include_frontmatter`."),
                optional("require", Type::Bool, "false", "`true` demands at least one match per document instead of banning matches."),
                optional("only_new_text", Type::Bool, "false", "Report only sentences added since `--diff-base`, each once and quoted; the rule does not run without that flag. A sentence is new when no linted document that changed had it before, so editing, rewrapping, or moving the text around a sentence does not report it, but rewording it does. In code blocks and frontmatter, a line break also ends a sentence. Cannot be combined with `require`."),
                optional("include_frontmatter", Type::Bool, "false", "Also search the raw YAML between the `---` lines, including keys and comments. It is searched apart from the body, so no match spans both. Backticks and indentation are plain text there. `exclude_urls` skips bare URLs and the wikilink targets the parser locates exactly; in YAML that does not parse, it skips nothing."),
                optional("exclude_code_blocks", Type::Bool, "true", "Skip fenced and indented code blocks."),
                optional("exclude_inline_code", Type::Bool, "true", "Skip inline code spans. Set `false` to catch names usually written in backticks, such as a retired flag or environment variable."),
                optional("exclude_urls", Type::Bool, "true", "Skip link destinations, wikilink targets, and bare URLs. Link text is still searched."),
            ]),
            example: r#"[[rules.pattern]]
id = "no-todo"
pattern = '\bTODO\b'
remedy = "Resolve the TODO or move it to an issue.""#,
        },
        Section {
            name: "rules.vocabulary",
            header: "[[rules.vocabulary]]",
            summary: "Flags avoided spellings and suggests the preferred term. Never flagged: the exact preferred spelling and text inside it, URLs with or without a scheme (`example.com/org/repo`), and a term that is one hyphen-joined part of an identifier (`tool-5-upgrade`). Declare inline `terms` or a `from_markdown` glossary, not both.",
            fields: doc_rule_fields(vec![
                optional("terms", Type::Tables("rules.vocabulary.terms"), "[]", "Inline terms."),
                optional("from_markdown", Type::RepoPath, "", "Glossary document read when the rule runs. Each `**Term**:` line followed by `_Avoid_: spelling, spelling` adds a term. The glossary itself is not checked."),
                optional("skip", Type::Texts, "[]", "Preferred or avoided terms that are not enforced (case-insensitive)."),
                optional("exclude_code_blocks", Type::Bool, "true", "Skip fenced and indented code blocks."),
                optional("exclude_inline_code", Type::Bool, "true", "Skip inline code spans. Set `false` to catch names usually written in backticks, such as a retired flag or environment variable."),
            ]),
            example: VOCABULARY,
        },
        Section {
            name: "rules.vocabulary.terms",
            header: "terms = [{ ... }]",
            summary: "One preferred term and the spellings it replaces, matched case-insensitively as whole terms. A spelling may contain a hyphen of its own, such as `e-mail`.",
            fields: vec![
                required("prefer", Type::Text, "Preferred spelling."),
                required("avoid", Type::Texts, "Spellings to avoid."),
            ],
            example: VOCABULARY,
        },
    ]
}

#[rustfmt::skip]
fn corpus_rule_sections() -> Vec<Section> {
    let mut registry = header_fields();
    registry.extend([
        optional("index", Type::RepoPath, "", "The one Markdown index document. Set exactly one of `index` and `index_glob`."),
        optional("index_glob", Type::Glob, "", "Markdown index documents, each checked on its own. The run fails when no file matches."),
        optional("source_glob", Type::Glob, "", "Files the index must link, other than the index itself. Relative to the lint root under `index`, and to the directory of each index under `index_glob`, where a glob that matches nothing for any index fails the run. Set exactly one of `source_glob` and `source_dir_glob`."),
        optional("source_dir_glob", Type::Glob, "", "Directories the index must link, scoped like `source_glob`. Only a directory that holds a file which is not ignored, at any depth, and not the index itself counts. A link to the directory lists it, and so does one to a file directly inside it that `settings.link_index_files` names."),
        optional("exclude", Type::Globs, "[]", "Files or directories the source glob matches that no index need link, always relative to the lint root. A change to one does not run the rule under `--diff-base`."),
        optional("match_by_stem", Type::Bool, "false", "Compare file stems instead of paths, so a link to a file of the same stem elsewhere lists a source. Not with `source_dir_glob`."),
    ]);
    let mut generated = header_fields();
    generated.extend([
        required("files", Type::Globs, "Documents that must contain the generated section."),
        optional("exclude", Type::Globs, "[]", "Documents the rule skips."),
        required("start_marker", Type::Text, "Whole line, outside code blocks, that opens the section."),
        required("end_marker", Type::Text, "Whole line, outside code blocks, that closes the section."),
        optional("source_glob", Type::Glob, "", "Files the section must link to between its markers."),
    ]);
    vec![
        Section {
            name: "rules.path_refs",
            header: "[[rules.path_refs]]",
            summary: "Backticked repository paths must exist. A path is written from the lint root with at least one `/`; placeholders, globs, URLs, and paths Git ignores are skipped, and so are commands unless `inline_commands` or `fenced_flags` selects them. After a file name with an extension, a line number (`:12`, `:12-20`, `:12:5`) or an `#anchor` is dropped and the file is checked. A link label that names its own link's missing target is left to `LNK001` when that rule is on. A missing file's remedy names where it may have moved: files of the same name, those sharing the most trailing directories first, never one that Git ignores or that sits below `.git` or `node_modules`. When its leading directories exist in exactly one other place that holds it, and nothing of that name lies beside a document, the remedy also gives the `prefix_roots` entry that resolves it.",
            fields: doc_rule_fields(vec![
                optional("prefix_roots", Type::TextMap, "{}", "Shorthand prefix mapped to a repository directory. The longest matching prefix wins, and `..` may not leave the directory."),
                optional("check_dirs", Type::Bool, "false", "Also check paths that may name directories. A trailing `/`, a leading `./`, or a `prefix_roots` shorthand always marks one. Any other path without a file extension is checked only when its first directory exists, so `N/A`, `origin/main`, `text/html`, and `@org/pkg` are not references. A suffix without a letter, as in `org/model-1.2`, is no file extension, except after a leading `./` or a `prefix_roots` shorthand."),
                optional("doc_relative", Type::Bool, "false", "Also accept a path that exists relative to its document's directory, as in a package README that names its own `src/app.py`. `prefix_roots` shorthands never resolve this way."),
                optional("ignore_paths", Type::Globs, "[]", "References that are not checked, matched as written in the document apart from a leading `./`, a line number or an `#anchor`, and in a command the `--flag=` or `@` before the path. `src/` exempts only that spelling; `ops/**` exempts everything below it. The verdict counts the references this keeps from being reported."),
                optional("fenced_flags", Type::Texts, "[]", "Fence info-string words whose code blocks are scanned word by word for paths too. Of `--flag=value` the value is checked, and of a file argument `@path` the path: always after `@./`, otherwise only with a file extension and when its first directory exists, so `@scope/name` is no reference, and `@org/socket.io` is one only beside a directory `org/`."),
                optional("inline_commands", Type::Bool, "false", "Also check the words of an inline code span that is no path as a whole, such as `python tools/run.py --config=configs/a.yaml`. `--flag=value` and `@path` are read as in a `fenced_flags` block. Only a file with an extension is checked, and only when its first directory exists or it uses a `prefix_roots` shorthand. Directories, words that hold a quote, and paths that climb out with `../` are skipped, but a shorthand path that climbs out of its mapped directory is reported. Set `doc_relative` too when documents name files beside them."),
            ]),
            example: r#"[[rules.path_refs]]
id = "paths-exist"
check_dirs = true
# Names of a remote bucket and a protocol method, not repository paths.
ignore_paths = ["artifacts/**", "tools/list"]

[rules.path_refs.prefix_roots]
"@app/" = "packages/app/src""#,
        },
        Section {
            name: "rules.registry",
            header: "[[rules.registry]]",
            summary: "Every file matching `source_glob`, or every directory matching `source_dir_glob`, is linked from the body of its index, and every file link there leads to an existing file. Runs once on each index that is a lint target and, under `--diff-base`, also on one that did not change when a file it must list was added, edited, deleted, or renamed, or when a directory it must list was added or removed or had its every file changed.",
            fields: registry,
            example: r#"[[rules.registry]]
id = "adr-index"
description = "Every ADR is listed in the ADR index"
index = "docs/adr/README.md"
source_glob = "docs/adr/*.md"
exclude = ["docs/adr/0000-template.md"]

# Every section index lists the pages beside it and the indexes one level down.
[[rules.registry]]
id = "section-index"
index_glob = "docs/**/index.md"
source_glob = "{*.md,*/index.md}"
exclude = ["docs/guides/preview.md"]

# An index that lists directories.
[[rules.registry]]
id = "package-index"
index = "packages/README.md"
source_dir_glob = "packages/*""#,
        },
        Section {
            name: "rules.generated",
            header: "[[rules.generated]]",
            summary: "A generated section between two marker lines is present, non-empty, and links every `source_glob` file.",
            fields: generated,
            example: r#"[[rules.generated]]
id = "docs-toc"
files = ["README.md"]
start_marker = "<!-- docs:start -->"
end_marker = "<!-- docs:end -->"
source_glob = "docs/**/*.md""#,
        },
    ]
}

#[rustfmt::skip]
fn facts_sections() -> Vec<Section> {
    const EXAMPLE: &str = r#"[[rules.facts]]
id = "adr-links"
files = ["docs/adr/*.md"]
forbid_target_frontmatter = { status = ["superseded"] }
target_replacement_field = "superseded_by"
date_order = ["created", "updated"]
foreign_key = { field = "owner", targets = ["people/*.md"] }
date_within_linked = { field = "date", targets = ["sprints/*.md"], start = "starts", end = "ends" }

[[rules.facts]]
id = "hub-links"
files = ["docs/hub.md"]
allow_links_to = ["docs/adr/*.md", "people/*.md"]"#;
    vec![
        Section {
            name: "rules.facts",
            header: "[[rules.facts]]",
            summary: "Typed cross-document checks. Each check key below adds one check, and checks run and are summarized in the order listed here; a rule needs at least one. A document's links to itself never count.",
            fields: doc_rule_fields(vec![
                optional("foreign_key", Type::Table("rules.facts.foreign_key"), "", "Wikilinks in a frontmatter field must resolve to matching documents."),
                optional("require_links_to", Type::Globs, "", "The document must link to at least one matching document."),
                optional("forbid_target_frontmatter", Type::TextListMap, "", "The document must not link to targets whose frontmatter field has one of the listed values."),
                optional("target_replacement_field", Type::Text, "", "Target field naming the replacement to suggest. Needs `forbid_target_frontmatter`."),
                optional("forbid_links_to", Type::Globs, "", "The document must not link to any matching document."),
                optional("allow_links_to", Type::Globs, "", "Every link to another file must lead to a matching one, so a hub names its allowed targets instead of every forbidden file. It requires no link, and external URLs and broken links are not its concern."),
                optional("require_inbound_from", Type::Globs, "", "The document must be linked from at least one matching document."),
                optional("date_order", Type::Texts, "", "Two or more date fields that must not decrease in the listed order; absent or invalid dates are skipped."),
                optional("date_within_linked", Type::Table("rules.facts.date_within_linked"), "", "A date field must fall within a linked document's date range."),
            ]),
            example: EXAMPLE,
        },
        Section {
            name: "rules.facts.foreign_key",
            header: "foreign_key = { ... }",
            summary: "Every `[[wikilink]]` held by frontmatter `field` must resolve to a document matching `targets`.",
            fields: vec![
                required("field", Type::Text, "Frontmatter field holding the link or links."),
                required("targets", Type::Globs, "Documents the field may reference."),
            ],
            example: EXAMPLE,
        },
        Section {
            name: "rules.facts.date_within_linked",
            header: "date_within_linked = { ... }",
            summary: "Date `field` must fall within the inclusive `start`..`end` dates of every linked document matching `targets`.",
            fields: vec![
                required("field", Type::Text, "Date field of the checked document."),
                required("targets", Type::Globs, "Linked documents that define the range."),
                required("start", Type::Text, "Target field holding the range start."),
                required("end", Type::Text, "Target field holding the range end."),
            ],
            example: EXAMPLE,
        },
    ]
}

#[rustfmt::skip]
fn semantic_settings_section() -> Section {
    Section {
        name: "settings.semantic",
        header: "[settings.semantic]",
        summary: "How `[[rules.semantic]]` rules run. Flags override it. The endpoint and the credentials have no key here.",
        fields: vec![
            optional("enabled", Type::Bool, "false", "Makes a plain `doclint check` run the semantic rules: it sends documents to the decision model and can spend up to `max_cost` each time. Needs `max_cost` and a model for every semantic rule. `--no-semantic` turns them off for one run."),
            optional("model", Type::Text, "", "Decision model of every semantic rule without its own `model`, as listed by `doclint models`. `--model` overrides both."),
            optional("max_cost", Type::Text, "", "Hard spending cap of one run in USD, as a string because the amount is exact. Unset means `0`. `--max-cost` overrides it."),
        ],
        example: r#"[settings.semantic]
enabled = true
model = "google/gemini-decision-2"
max_cost = "0.50"

[[rules.semantic]]
id = "tone"
criteria = { true = "The tone is hostile.", false = "The tone is neutral." }"#,
    }
}

#[rustfmt::skip]
fn semantic_sections() -> Vec<Section> {
    const EXAMPLE: &str = r#"[[rules.semantic]]
id = "spec-drift"
mode = "linked_pair"
targets = ["specs/**"]
criteria = { true = "The document contradicts the linked spec.", false = "The document agrees with the linked spec." }"#;
    vec![
        Section {
            name: "rules.semantic",
            header: "[[rules.semantic]]",
            summary: "Binary decision-model check, run by `doclint check --semantic`, or by every check with `enabled` in `[settings.semantic]`, and calibrated with `doclint lint-rubric`. A score of at least 0.5 is a finding. Keys of another mode are rejected.",
            fields: doc_rule_fields(vec![
                optional("mode", vocabulary(SemanticMode::VARIANTS, SemanticMode::json_schema()), "\"doc\"", "What one request holds: a document, a changed hunk (needs `--diff-base`), or a pair."),
                optional("model", Type::Text, "", "Decision model of this rule; overrides the one in `[settings.semantic]`."),
                required("criteria", Type::Table("rules.semantic.criteria"), "Contrastive description of the defect."),
                optional("targets", Type::Globs, "", "Restricts the linked or cited documents that are read and sent. Only for `linked_pair` and `claim_citation`."),
                optional("entity_field", Type::Text, "", "Frontmatter field whose equal scalar value, of the same YAML type, pairs documents. Required for, and only for, `shared_entity_pair`."),
            ]),
            example: EXAMPLE,
        },
        Section {
            name: "rules.semantic.criteria",
            header: "criteria = { ... }",
            summary: "Contrastive criteria of one specific defect.",
            fields: vec![
                required("true", Type::Text, "Describes inputs that have the defect (reported as a finding)."),
                required("false", Type::Text, "Describes inputs that are free of the defect."),
            ],
            example: EXAMPLE,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{accepted_keys, compile_for_test};

    #[test]
    fn every_section_lists_exactly_the_keys_the_parser_accepts() {
        for section in sections() {
            let mut documented: Vec<&str> = section.fields.iter().map(|field| field.name).collect();
            let mut accepted = accepted_keys(section.name);
            documented.sort_unstable();
            accepted.sort_unstable();
            assert_eq!(documented, accepted, "section `{}`", section.name);
        }
    }

    #[test]
    fn facts_checks_are_documented_in_the_order_they_run() {
        use crate::config::{CustomRule, FactCheck};

        let policy = compile_for_test(
            "[[rules.facts]]\nid = 'all'\n\
             date_within_linked = { field = 'd', targets = ['a/**'], start = 's', end = 'e' }\n\
             date_order = ['a', 'b']\nrequire_inbound_from = ['a/**']\nallow_links_to = ['a/**']\n\
             forbid_links_to = ['b/**']\nforbid_target_frontmatter = { status = ['x'] }\n\
             require_links_to = ['a/**']\nforeign_key = { field = 'f', targets = ['a/**'] }\n",
        )
        .expect("compile");
        let CustomRule::Facts(rule) = &policy.custom_rules[0] else {
            panic!("expected a facts rule");
        };
        let run: Vec<&str> = rule
            .checks
            .iter()
            .map(|check| match check {
                FactCheck::ForeignKey { .. } => "foreign_key",
                FactCheck::RequireLinks { .. } => "require_links_to",
                FactCheck::ForbidTargetFrontmatter { .. } => "forbid_target_frontmatter",
                FactCheck::ForbidLinksTo { .. } => "forbid_links_to",
                FactCheck::AllowLinksTo { .. } => "allow_links_to",
                FactCheck::RequireInboundFrom { .. } => "require_inbound_from",
                FactCheck::DateOrder { .. } => "date_order",
                FactCheck::DateWithinLinked { .. } => "date_within_linked",
            })
            .collect();
        let sections = sections();
        let facts = find(&sections, "rules.facts").expect("facts section");
        let documented: Vec<&str> = facts
            .fields
            .iter()
            .map(|field| field.name)
            .filter(|name| run.contains(name))
            .collect();
        assert_eq!(documented, run);
    }

    #[test]
    fn every_example_compiles_and_nested_sections_resolve() {
        let sections = sections();
        for section in &sections {
            compile_for_test(section.example)
                .unwrap_or_else(|err| panic!("example of `{}`: {err}", section.name));
            for field in &section.fields {
                if let Type::Table(name) | Type::Tables(name) | Type::TableMap(name) = field.ty {
                    assert!(find(&sections, name).is_ok(), "`{name}` is not a section");
                }
            }
        }
    }

    #[test]
    fn text_view_shows_keys_defaults_enum_variants_and_the_example() {
        let overview = render_text(SchemaView::Overview).expect("overview");
        for section in sections() {
            assert!(
                overview.contains(section.name),
                "overview lacks `{}`",
                section.name
            );
        }

        let settings = render_text(SchemaView::Section("settings")).expect("settings");
        assert!(settings.starts_with("[settings] — "));
        assert!(settings.contains("  slugger  (gfm | toc; default \"gfm\")"));
        assert!(settings.contains("        toc: Table-of-contents compatible heading slugger"));
        assert!(settings.contains(&format!("default {}", toml_list(DEFAULT_IGNORE))));
        assert!(settings.contains("  select  (list of rule selectors; optional)"));
        assert!(settings.contains("\nExample:\n\n  [settings]\n"));

        // Replacement and extension are told apart, and the example covers Windows/WSL.
        assert!(settings.contains("Setting it replaces the defaults; `[]` leaves none."));
        assert!(settings.contains("  extend_external_schemes  (list of strings; default [])"));
        assert!(settings.contains("  ignore_unmounted_file_urls  (list of strings; default [])"));
        assert!(settings.contains(&format!("default {}", toml_list(DEFAULT_EXTERNAL_SCHEMES))));
        for line in [
            "  extend_external_schemes = [\"app\", \"ui\"]\n",
            "  \"/Z:/docs\" = \"docs\"\n",
            "  \"file://wsl.localhost/Distro/home/me/vault\" = \".\"\n",
            "  \"file://wsl$/Distro/home/me/vault\" = \".\"",
        ] {
            assert!(settings.contains(line), "{line}");
        }

        // Every rule family documents that omitting `message` keeps per-finding details.
        for family in [
            "pattern",
            "vocabulary",
            "path_refs",
            "registry",
            "generated",
            "facts",
            "semantic",
        ] {
            let text =
                render_text(SchemaView::Section(&format!("rules.{family}"))).expect("rule family");
            assert!(
                text.contains("  description  (string; optional)"),
                "{family}"
            );
            assert!(
                text.contains("Omit it to keep the per-finding message"),
                "{family}"
            );
        }

        // Each family describes its own keys with their types.
        for (section, line) in [
            ("rules.registry", "  exclude  (list of globs; default [])"),
            ("rules.facts", "  allow_links_to  (list of globs; optional)"),
            (
                "kinds.frontmatter",
                "  filename_date_matches  (string; optional)",
            ),
            (
                "kinds.frontmatter.fields",
                "  severity  (error | warning; optional)",
            ),
        ] {
            let text = render_text(SchemaView::Section(section)).expect("section");
            assert!(text.contains(line), "`{line}` in:\n{text}");
        }

        let kinds = render_text(SchemaView::Section("kinds")).expect("kinds");
        assert!(kinds.contains("  name  (string; required)"));
        assert!(kinds.contains("  frontmatter  (table, see `kinds.frontmatter`; optional)"));

        let err = render_text(SchemaView::Section("rules.regex")).expect_err("unknown section");
        assert!(
            err.to_string()
                .contains("unknown schema section `rules.regex`")
        );
        assert!(err.to_string().contains("rules.pattern"));
    }

    #[test]
    fn all_view_lists_every_section_and_prints_each_example_once() {
        let all = render_text(SchemaView::All).expect("all");
        let sections = sections();
        let mut rest = all.as_str();
        let mut examples: Vec<&str> = Vec::new();
        for section in &sections {
            // Consuming the text in table order proves the order as well as the content.
            rest = rest
                .strip_prefix(&section.keys_text())
                .unwrap_or_else(|| panic!("`{}` is missing or misplaced", section.name));
            let example = if examples.contains(&section.example) {
                let first = sections
                    .iter()
                    .find(|other| other.example == section.example)
                    .expect("first section with the example");
                format!("\nExample: see `{}`.\n", first.name)
            } else {
                examples.push(section.example);
                format!("\n{}", section.example_text())
            };
            rest = rest
                .strip_prefix(&example)
                .unwrap_or_else(|| panic!("example of `{}`", section.name));
            rest = rest.strip_prefix('\n').unwrap_or(rest);
        }
        assert_eq!(rest, "");
        assert!(examples.len() < sections.len(), "no example is shared");
        assert!(all.contains("\nExample: see `rules.facts`.\n"));
    }

    #[test]
    fn json_schema_derives_vocabularies_and_requirements_from_the_tables() {
        let root: JsonValue =
            serde_json::from_str(&render_json(SchemaView::Overview).expect("root schema"))
                .expect("valid JSON");
        assert_eq!(
            root["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        assert_eq!(root["additionalProperties"], false);

        let settings = &root["properties"]["settings"]["properties"];
        assert_eq!(settings["slugger"]["enum"], json!(SluggerDialect::NAMES));
        assert_eq!(
            settings["duplicate_heading_slugs"]["enum"],
            json!(DuplicateHeadingSlugs::NAMES)
        );
        assert_eq!(
            settings["file_url_roots"]["additionalProperties"]["type"],
            "string"
        );
        let aliases = &settings["link_extension_aliases"]["additionalProperties"];
        assert_eq!(aliases["type"], "array");
        assert_eq!(aliases["items"]["type"], "string");
        for list in [
            "extend_external_schemes",
            "ignore_unmounted_file_urls",
            "generated_targets",
            "link_fallback_extensions",
            "link_index_files",
        ] {
            assert_eq!(settings[list]["type"], "array", "{list}");
            assert_eq!(settings[list]["items"]["type"], "string", "{list}");
        }

        let kind = &root["properties"]["kinds"]["items"];
        assert_eq!(kind["required"], json!(["name", "files"]));
        assert_eq!(kind["properties"]["scope"]["enum"], json!(DocScope::NAMES));
        let field =
            &kind["properties"]["frontmatter"]["properties"]["fields"]["additionalProperties"];
        assert_eq!(
            field["properties"]["type"]["enum"],
            json!(FrontmatterType::NAMES)
        );
        assert_eq!(field["additionalProperties"], false);
        assert_eq!(
            field["properties"]["severity"]["enum"],
            json!(Severity::NAMES)
        );
        let frontmatter = &kind["properties"]["frontmatter"]["properties"];
        assert_eq!(frontmatter["filename_date_matches"]["type"], "string");

        let rules = &root["properties"]["rules"]["properties"];
        let pattern = &rules["pattern"]["items"];
        assert_eq!(pattern["required"], json!(["id", "pattern"]));
        assert_eq!(
            pattern["properties"]["severity"]["enum"],
            json!(Severity::NAMES)
        );
        assert_eq!(pattern["properties"]["pattern"]["format"], "regex");
        assert_eq!(pattern["properties"]["description"]["type"], "string");
        for (family, key) in [("registry", "exclude"), ("facts", "allow_links_to")] {
            let globs = &rules[family]["items"]["properties"][key];
            assert_eq!(globs["type"], "array", "{family}.{key}");
            assert_eq!(globs["items"]["type"], "string", "{family}.{key}");
        }
        let semantic = &rules["semantic"]["items"];
        assert_eq!(
            semantic["properties"]["mode"]["enum"],
            json!(SemanticMode::NAMES)
        );
        assert_eq!(
            semantic["properties"]["criteria"]["required"],
            json!(["true", "false"])
        );

        let section: JsonValue = serde_json::from_str(
            &render_json(SchemaView::Section("rules.facts")).expect("section schema"),
        )
        .expect("valid JSON");
        assert_eq!(section, rules["facts"]["items"]);
        assert!(section.get("$schema").is_none());
        assert!(render_json(SchemaView::Section("nope")).is_err());
    }
}
