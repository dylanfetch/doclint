//! Compiled `[[kinds]]`: document classification, scope, and per-field frontmatter schemas.

use std::collections::BTreeMap;

use super::matchers::{FullMatchRegex, GlobList, require_non_blank};
use super::raw::{RawConditional, RawField, RawFrontmatter, RawKind};
use super::selector::{RuleSelection, SelectorResolver};
use super::{ConfigError, DocScope, FrontmatterType, Severity};

/// One compiled `[[kinds]]` entry. The first kind whose `files` match a document wins.
#[derive(Debug, Clone)]
pub struct Kind {
    /// Unique kind name shown in summaries and `--explain`.
    pub name: String,
    /// Documents that belong to this kind.
    pub files: GlobList,
    /// Lifecycle scope of matching documents.
    pub scope: DocScope,
    /// Heading texts every matching document must contain (`KND001`).
    pub required_headings: Vec<String>,
    /// Phrases every matching document must contain (`KND002`).
    pub required_phrases: Vec<String>,
    /// Kind-level rule selection layered over `[settings]`.
    pub selection: RuleSelection,
    /// Frontmatter schema, when the kind declares one.
    pub frontmatter: Option<FrontmatterSchema>,
}

impl Kind {
    pub(super) fn compile(
        raw: &RawKind,
        index: usize,
        resolver: &SelectorResolver,
    ) -> Result<Self, ConfigError> {
        require_non_blank(&raw.name, &format!("kinds[{index}].name"))?;
        let context = format!("kinds[{index}] (`{}`)", raw.name);
        non_blank_list(
            &raw.required_headings,
            &format!("{context}.required_headings"),
        )?;
        non_blank_list(
            &raw.required_phrases,
            &format!("{context}.required_phrases"),
        )?;
        Ok(Self {
            name: raw.name.clone(),
            files: GlobList::compile_non_empty(&raw.files, &format!("{context}.files"))?,
            scope: raw.scope,
            required_headings: raw.required_headings.clone(),
            required_phrases: raw.required_phrases.clone(),
            selection: resolver.selection(raw.select.as_deref(), &raw.ignore_rules, &context)?,
            frontmatter: raw
                .frontmatter
                .as_ref()
                .map(|frontmatter| {
                    FrontmatterSchema::compile(frontmatter, &format!("{context}.frontmatter"))
                })
                .transpose()?,
        })
    }
}

/// Compiled `[kinds.frontmatter]` schema.
#[derive(Debug, Clone)]
pub struct FrontmatterSchema {
    /// Whether a frontmatter block must exist (`FMT001`).
    pub required_block: bool,
    /// Whether keys without a field spec are accepted; `false` reports them as `FMT003`.
    pub allow_unknown: bool,
    /// Whole-string pattern the file name must match (`FMT005`).
    pub filename_pattern: Option<FullMatchRegex>,
    /// Frontmatter date field that must equal the parent directory's date prefix (`FMT005`).
    pub dir_date_matches: Option<String>,
    /// Frontmatter date field that must equal the file name's date prefix (`FMT005`).
    pub filename_date_matches: Option<String>,
    /// Requirements that hold only when another field has a given value.
    pub conditionals: Vec<Conditional>,
    /// Field specs by canonical key.
    pub fields: BTreeMap<String, FieldSpec>,
    aliases: BTreeMap<String, String>,
}

impl FrontmatterSchema {
    fn compile(raw: &RawFrontmatter, context: &str) -> Result<Self, ConfigError> {
        let mut fields = BTreeMap::new();
        for (name, field) in &raw.fields {
            let field_context = format!("{context}.fields.{name}");
            require_non_blank(name, &field_context)?;
            fields.insert(name.clone(), FieldSpec::compile(field, &field_context)?);
        }
        // Either key may name a field the schema does not declare.
        let dated = [
            ("dir_date_matches", &raw.dir_date_matches),
            ("filename_date_matches", &raw.filename_date_matches),
        ];
        for (key, field) in dated {
            if let Some(field) = field {
                require_non_blank(field, &format!("{context}.{key}"))?;
            }
        }
        Ok(Self {
            required_block: raw.required_block,
            allow_unknown: raw.allow_unknown.unwrap_or(true),
            filename_pattern: raw
                .filename_pattern
                .as_deref()
                .map(|pattern| {
                    FullMatchRegex::compile(pattern, &format!("{context}.filename_pattern"))
                })
                .transpose()?,
            dir_date_matches: raw.dir_date_matches.clone(),
            filename_date_matches: raw.filename_date_matches.clone(),
            conditionals: raw
                .conditionals
                .iter()
                .enumerate()
                .map(|(index, conditional)| {
                    Conditional::compile(conditional, &format!("{context}.conditionals[{index}]"))
                })
                .collect::<Result<_, _>>()?,
            aliases: compile_aliases(&fields, context)?,
            fields,
        })
    }

    /// Resolves a frontmatter key to its canonical field name through declared aliases.
    pub fn canonical_key<'a>(&'a self, key: &'a str) -> Option<&'a str> {
        if self.fields.contains_key(key) {
            return Some(key);
        }
        self.aliases.get(key).map(String::as_str)
    }

    /// Returns `true` when `key` is an alias rather than a canonical field name.
    pub fn is_alias(&self, key: &str) -> bool {
        self.aliases.contains_key(key)
    }

    /// Returns `true` when this schema declares any `FMT002` constraint: conditionals or
    /// at least one field with a required/type/enum/csv/pattern constraint.
    pub fn has_field_constraints(&self) -> bool {
        !self.conditionals.is_empty() || self.fields.values().any(FieldSpec::has_value_constraints)
    }

    /// Returns `true` when this schema declares any `FMT004` check: aliases or deprecated
    /// fields.
    pub fn has_renamed_keys(&self) -> bool {
        !self.aliases.is_empty() || self.fields.values().any(|spec| spec.deprecated)
    }

    /// Returns `true` when this schema declares any `FMT005` check: a filename pattern or
    /// a directory/filename date match.
    pub const fn has_naming_checks(&self) -> bool {
        self.filename_pattern.is_some()
            || self.dir_date_matches.is_some()
            || self.filename_date_matches.is_some()
    }
}

/// Builds the alias → canonical index, rejecting aliases that would be ambiguous.
fn compile_aliases(
    fields: &BTreeMap<String, FieldSpec>,
    context: &str,
) -> Result<BTreeMap<String, String>, ConfigError> {
    let mut aliases: BTreeMap<String, String> = BTreeMap::new();
    for (name, spec) in fields {
        let field_context = format!("{context}.fields.{name}.aliases");
        for alias in &spec.aliases {
            require_non_blank(alias, &field_context)?;
            if fields.contains_key(alias) {
                return Err(ConfigError::invalid(
                    &field_context,
                    format!("alias `{alias}` collides with the declared field `{alias}`"),
                ));
            }
            if let Some(owner) = aliases.insert(alias.clone(), name.clone()) {
                return Err(ConfigError::invalid(
                    &field_context,
                    format!("alias `{alias}` is already an alias of field `{owner}`"),
                ));
            }
        }
    }
    Ok(aliases)
}

/// Compiled `[kinds.frontmatter.fields.<name>]` constraints for one field.
#[derive(Debug, Clone)]
pub struct FieldSpec {
    /// Whether the field must be present (`FMT002`).
    pub required: bool,
    /// Expected YAML type; `None` accepts any type.
    pub value_type: Option<FrontmatterType>,
    /// Allowed values; `None` accepts any value.
    pub allowed: Option<Vec<String>>,
    /// Alternate keys accepted for this field and reported as `FMT004`.
    pub aliases: Vec<String>,
    /// Whether the value is a comma-separated string whose items are validated one by one.
    pub csv: bool,
    /// Whole-string pattern each value must match.
    pub pattern: Option<FullMatchRegex>,
    /// Whether using the field is reported as `FMT004`.
    pub deprecated: bool,
    /// Severity of the findings about this field; `None` keeps each rule's default.
    pub severity: Option<Severity>,
}

impl FieldSpec {
    fn compile(raw: &RawField, context: &str) -> Result<Self, ConfigError> {
        if raw.deprecated && raw.required {
            return Err(ConfigError::invalid(
                context,
                "`deprecated` and `required` contradict each other; drop one",
            ));
        }
        if let (true, Some(value_type)) = (raw.csv, raw.value_type)
            && value_type != FrontmatterType::String
        {
            return Err(ConfigError::invalid(
                context,
                format!("`csv` needs a string value but `type` is `{value_type}`"),
            ));
        }
        if raw.allowed.as_ref().is_some_and(Vec::is_empty) {
            return Err(ConfigError::invalid(
                context,
                "`enum` must list at least one allowed value",
            ));
        }
        Ok(Self {
            required: raw.required,
            value_type: raw.value_type,
            allowed: raw.allowed.clone(),
            aliases: raw.aliases.clone(),
            csv: raw.csv,
            pattern: raw
                .pattern
                .as_deref()
                .map(|pattern| FullMatchRegex::compile(pattern, &format!("{context}.pattern")))
                .transpose()?,
            deprecated: raw.deprecated,
            severity: raw.severity,
        })
    }

    /// Returns `true` when this field spec declares any `FMT002` presence or value
    /// constraint.
    pub const fn has_value_constraints(&self) -> bool {
        self.required
            || self.value_type.is_some()
            || self.allowed.is_some()
            || self.csv
            || self.pattern.is_some()
    }
}

/// Conditional requirement: when `field` equals one of `equals`, `require` must be present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conditional {
    /// Field whose value triggers the requirement.
    pub field: String,
    /// Trigger values, compared with the field's scalar text.
    pub equals: Vec<String>,
    /// Fields that must be present once triggered.
    pub require: Vec<String>,
}

impl Conditional {
    fn compile(raw: &RawConditional, context: &str) -> Result<Self, ConfigError> {
        require_non_blank(&raw.field, &format!("{context}.field"))?;
        if raw.equals.is_empty() || raw.require.is_empty() {
            return Err(ConfigError::invalid(
                context,
                "`equals` and `require` must each list at least one entry",
            ));
        }
        non_blank_list(&raw.require, &format!("{context}.require"))?;
        Ok(Self {
            field: raw.field.clone(),
            equals: raw.equals.clone(),
            require: raw.require.clone(),
        })
    }
}

fn non_blank_list(values: &[String], context: &str) -> Result<(), ConfigError> {
    values
        .iter()
        .try_for_each(|value| require_non_blank(value, context))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{compile_error, compile_for_test};

    const KIND: &str = "[[kinds]]\nname = 'adr'\nfiles = ['docs/adr/*.md']\n";

    fn frontmatter(body: &str) -> String {
        format!("{KIND}[kinds.frontmatter]\n{body}")
    }

    #[test]
    fn kind_compiles_scope_requirements_and_field_schema() {
        let policy = compile_for_test(&frontmatter(
            "required_block = true\nallow_unknown = false\ndir_date_matches = 'date'\n\
             filename_date_matches = 'published'\n\
             filename_pattern = '\\d{4}-[a-z-]+\\.md'\n\
             conditionals = [{ field = 'status', equals = ['superseded'], require = ['superseded_by'] }]\n\
             [kinds.frontmatter.fields.status]\nrequired = true\ntype = 'string'\nenum = ['accepted', 'superseded']\n\
             [kinds.frontmatter.fields.tags]\ncsv = true\npattern = '[a-z]+'\naliases = ['labels']\n\
             [kinds.frontmatter.fields.owner]\ndeprecated = true\nseverity = 'warning'\n",
        ))
        .expect("compile");
        let kind = &policy.kinds[0];
        assert_eq!((kind.name.as_str(), kind.scope), ("adr", DocScope::Live));

        let schema = kind.frontmatter.as_ref().expect("frontmatter schema");
        assert!(schema.required_block && !schema.allow_unknown);
        assert_eq!(schema.dir_date_matches.as_deref(), Some("date"));
        // A date key may name a field without a spec of its own.
        assert_eq!(schema.filename_date_matches.as_deref(), Some("published"));
        assert_eq!(schema.conditionals[0].require, ["superseded_by"]);
        assert_eq!(schema.canonical_key("labels"), Some("tags"));
        assert_eq!(schema.canonical_key("tags"), Some("tags"));
        assert_eq!(schema.canonical_key("unknown"), None);
        assert!(schema.is_alias("labels") && !schema.is_alias("tags"));

        let status = &schema.fields["status"];
        assert!(status.required);
        assert_eq!(status.value_type, Some(FrontmatterType::String));
        assert_eq!(
            status.allowed.as_deref(),
            Some(&["accepted".to_owned(), "superseded".to_owned()][..])
        );
        assert!(schema.fields["owner"].deprecated);
        // A field's severity is unset unless declared, so rule defaults stay in charge.
        assert_eq!(schema.fields["owner"].severity, Some(Severity::Warning));
        assert_eq!(status.severity, None);

        // Field and filename patterns must match the whole value, not a substring.
        let tag = schema.fields["tags"].pattern.as_ref().expect("pattern");
        assert!(tag.is_match("docs") && !tag.is_match("docs2") && !tag.is_match("a docs"));
        let filename = schema.filename_pattern.as_ref().expect("filename pattern");
        assert!(
            filename.is_match("0001-use-rust.md") && !filename.is_match("x0001-use-rust.md.bak")
        );
    }

    #[test]
    fn frontmatter_defaults_keep_the_open_world() {
        let policy = compile_for_test(&frontmatter("")).expect("compile");
        let schema = policy.kinds[0]
            .frontmatter
            .as_ref()
            .expect("frontmatter schema");
        assert!(schema.allow_unknown && !schema.required_block);
        assert!(schema.fields.is_empty() && schema.conditionals.is_empty());
        assert!(
            compile_for_test(KIND).expect("compile").kinds[0]
                .frontmatter
                .is_none()
        );
    }

    #[test]
    fn contradictory_field_specs_fail_with_their_location() {
        for (body, needle) in [
            (
                "[kinds.frontmatter.fields.old]\ndeprecated = true\nrequired = true",
                "fields.old: `deprecated` and `required` contradict",
            ),
            (
                "[kinds.frontmatter.fields.tags]\ncsv = true\ntype = 'list'",
                "fields.tags: `csv` needs a string value but `type` is `list`",
            ),
            (
                "[kinds.frontmatter.fields.a]\naliases = ['b']\n[kinds.frontmatter.fields.b]",
                "alias `b` collides with the declared field `b`",
            ),
            (
                "[kinds.frontmatter.fields.a]\naliases = ['a']",
                "alias `a` collides with the declared field `a`",
            ),
            (
                "[kinds.frontmatter.fields.a]\naliases = ['x']\n[kinds.frontmatter.fields.b]\naliases = ['x']",
                "alias `x` is already an alias of field `a`",
            ),
            (
                "[kinds.frontmatter.fields.a]\nenum = []",
                "`enum` must list at least one",
            ),
            (
                "[kinds.frontmatter.fields.a]\npattern = '('",
                "fields.a.pattern: invalid regex",
            ),
            (
                "[kinds.frontmatter.fields.a]\ntype = 'text'",
                "`string`, `int`",
            ),
            (
                "[kinds.frontmatter.fields.a]\nseverity = 'info'",
                "expected `error` or `warning`",
            ),
            (
                "filename_pattern = '['",
                "frontmatter.filename_pattern: invalid regex",
            ),
            (
                "dir_date_matches = ''",
                "frontmatter.dir_date_matches: must not be empty",
            ),
            (
                "filename_date_matches = ' '",
                "frontmatter.filename_date_matches: must not be empty",
            ),
            (
                "conditionals = [{ field = 'status', equals = [], require = ['x'] }]",
                "conditionals[0]",
            ),
        ] {
            let err = compile_error(&frontmatter(body));
            assert!(err.contains(needle), "`{body}` → {err}");
        }
    }

    #[test]
    fn kind_header_is_validated() {
        for (toml, needle) in [
            ("[[kinds]]\nname = ' '\nfiles = ['a/*.md']", "kinds[0].name"),
            (
                "[[kinds]]\nname = 'a'\nfiles = []",
                "kinds[0] (`a`).files: must list at least one glob",
            ),
            (
                "[[kinds]]\nname = 'a'\nfiles = ['a/*.md']\nscope = 'draft'",
                "`live`, `archive`, `frozen`",
            ),
            (
                "[[kinds]]\nname = 'a'\nfiles = ['a/*.md']\nrequired_headings = ['']",
                "required_headings",
            ),
            (
                "[[kinds]]\nname = 'a'\nfiles = ['a/*.md']\n[[kinds]]\nname = 'a'\nfiles = ['b/*.md']",
                "kinds[1] (`a`): duplicate kind name",
            ),
        ] {
            let err = compile_error(toml);
            assert!(err.contains(needle), "`{toml}` → {err}");
        }
    }
}
