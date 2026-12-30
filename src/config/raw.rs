//! Strict serde mirror of `doclint.toml`.
//!
//! These types only describe accepted input shapes: unknown keys are rejected, and
//! nothing outside `config` may read them. Defaults that depend on policy are applied
//! by the compile step, so "unset" stays distinguishable from an explicit value.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::enums::{
    DocScope, DuplicateHeadingSlugs, FrontmatterType, SemanticMode, Severity, SluggerDialect,
};

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct RawConfig {
    pub settings: RawSettings,
    pub kinds: Vec<RawKind>,
    pub rules: RawRules,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct RawSettings {
    /// Known here for its type only; `version` compares it before this parse.
    pub min_version: Option<String>,
    pub include: Option<Vec<String>>,
    pub ignore: Option<Vec<String>>,
    pub extend_ignore: Vec<String>,
    pub respect_gitignore: Option<bool>,
    pub select: Option<Vec<String>>,
    pub ignore_rules: Vec<String>,
    pub slugger: SluggerDialect,
    pub duplicate_heading_slugs: DuplicateHeadingSlugs,
    pub admonition_tab_files: Vec<String>,
    pub jsx_component_files: Vec<String>,
    pub external_schemes: Option<Vec<String>>,
    pub extend_external_schemes: Vec<String>,
    pub reserved_heading_ids: Vec<String>,
    pub root_link_base: Option<String>,
    pub generated_targets: Vec<String>,
    pub link_fallback_extensions: Vec<String>,
    pub link_index_files: Vec<String>,
    pub link_extension_aliases: BTreeMap<String, Vec<String>>,
    pub file_url_roots: BTreeMap<String, String>,
    pub ignore_unmounted_file_urls: Vec<String>,
    pub semantic: RawSemanticSettings,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct RawSemanticSettings {
    pub enabled: bool,
    pub model: Option<String>,
    pub max_cost: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawKind {
    pub name: String,
    pub files: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub scope: DocScope,
    #[serde(default)]
    pub required_headings: Vec<String>,
    #[serde(default)]
    pub required_phrases: Vec<String>,
    #[serde(default)]
    pub select: Option<Vec<String>>,
    #[serde(default)]
    pub ignore_rules: Vec<String>,
    #[serde(default)]
    pub frontmatter: Option<RawFrontmatter>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct RawFrontmatter {
    pub required_block: bool,
    pub allow_unknown: Option<bool>,
    pub filename_pattern: Option<String>,
    pub dir_date_matches: Option<String>,
    pub filename_date_matches: Option<String>,
    pub conditionals: Vec<RawConditional>,
    pub fields: BTreeMap<String, RawField>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct RawField {
    pub required: bool,
    #[serde(rename = "type")]
    pub value_type: Option<FrontmatterType>,
    #[serde(rename = "enum")]
    pub allowed: Option<Vec<String>>,
    pub aliases: Vec<String>,
    pub csv: bool,
    pub pattern: Option<String>,
    pub deprecated: bool,
    pub severity: Option<Severity>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawConditional {
    pub field: String,
    pub equals: Vec<String>,
    pub require: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct RawRules {
    pub pattern: Vec<RawPattern>,
    pub vocabulary: Vec<RawVocabulary>,
    pub path_refs: Vec<RawPathRefs>,
    pub registry: Vec<RawRegistry>,
    pub generated: Vec<RawGenerated>,
    pub facts: Vec<RawFacts>,
    pub semantic: Vec<RawSemantic>,
}

/// Header keys shared by every custom rule family.
pub(super) trait RawRule {
    fn id(&self) -> &str;
    fn severity(&self) -> Option<Severity>;
    fn description(&self) -> Option<&str>;
    fn message(&self) -> Option<&str>;
    fn remedy(&self) -> Option<&str>;
}

/// Declares one custom rule table: the shared header keys plus the family's own keys.
macro_rules! rule_table {
    ($name:ident { $($(#[$attr:meta])* $field:ident: $ty:ty,)* }) => {
        #[derive(Debug, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub(super) struct $name {
            pub id: String,
            #[serde(default)]
            pub severity: Option<Severity>,
            #[serde(default)]
            pub description: Option<String>,
            #[serde(default)]
            pub message: Option<String>,
            #[serde(default)]
            pub remedy: Option<String>,
            $($(#[$attr])* pub $field: $ty,)*
        }

        impl RawRule for $name {
            fn id(&self) -> &str {
                &self.id
            }
            fn severity(&self) -> Option<Severity> {
                self.severity
            }
            fn description(&self) -> Option<&str> {
                self.description.as_deref()
            }
            fn message(&self) -> Option<&str> {
                self.message.as_deref()
            }
            fn remedy(&self) -> Option<&str> {
                self.remedy.as_deref()
            }
        }
    };
}

rule_table!(RawPattern {
    #[serde(default)]
    files: Option<Vec<String>>,
    #[serde(default)]
    exclude: Vec<String>,
    pattern: String,
    #[serde(default)]
    require: bool,
    #[serde(default)]
    only_new_text: bool,
    #[serde(default)]
    include_frontmatter: bool,
    #[serde(default)]
    exclude_code_blocks: Option<bool>,
    #[serde(default)]
    exclude_inline_code: Option<bool>,
    #[serde(default)]
    exclude_urls: Option<bool>,
});

rule_table!(RawVocabulary {
    #[serde(default)]
    files: Option<Vec<String>>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    terms: Vec<RawTerm>,
    #[serde(default)]
    from_markdown: Option<String>,
    #[serde(default)]
    skip: Vec<String>,
    #[serde(default)]
    exclude_code_blocks: Option<bool>,
    #[serde(default)]
    exclude_inline_code: Option<bool>,
});

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawTerm {
    pub prefer: String,
    pub avoid: Vec<String>,
}

rule_table!(RawPathRefs {
    #[serde(default)]
    files: Option<Vec<String>>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    prefix_roots: BTreeMap<String, String>,
    #[serde(default)]
    check_dirs: bool,
    #[serde(default)]
    doc_relative: bool,
    #[serde(default)]
    ignore_paths: Vec<String>,
    #[serde(default)]
    fenced_flags: Vec<String>,
    #[serde(default)]
    inline_commands: bool,
});

rule_table!(RawRegistry {
    #[serde(default)]
    index: Option<String>,
    #[serde(default)]
    index_glob: Option<String>,
    #[serde(default)]
    source_glob: Option<String>,
    #[serde(default)]
    source_dir_glob: Option<String>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    match_by_stem: bool,
});

rule_table!(RawGenerated {
    files: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    start_marker: String,
    end_marker: String,
    #[serde(default)]
    source_glob: Option<String>,
});

rule_table!(RawFacts {
    #[serde(default)]
    files: Option<Vec<String>>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    foreign_key: Option<RawForeignKey>,
    #[serde(default)]
    require_links_to: Option<Vec<String>>,
    #[serde(default)]
    forbid_links_to: Option<Vec<String>>,
    #[serde(default)]
    allow_links_to: Option<Vec<String>>,
    #[serde(default)]
    forbid_target_frontmatter: Option<BTreeMap<String, Vec<String>>>,
    #[serde(default)]
    target_replacement_field: Option<String>,
    #[serde(default)]
    require_inbound_from: Option<Vec<String>>,
    #[serde(default)]
    date_order: Option<Vec<String>>,
    #[serde(default)]
    date_within_linked: Option<RawDateWithinLinked>,
});

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawForeignKey {
    pub field: String,
    pub targets: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawDateWithinLinked {
    pub field: String,
    pub targets: Vec<String>,
    pub start: String,
    pub end: String,
}

rule_table!(RawSemantic {
    #[serde(default)]
    files: Option<Vec<String>>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    mode: Option<SemanticMode>,
    #[serde(default)]
    model: Option<String>,
    criteria: RawCriteria,
    #[serde(default)]
    targets: Option<Vec<String>>,
    #[serde(default)]
    entity_field: Option<String>,
});

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawCriteria {
    #[serde(rename = "true")]
    pub when_true: String,
    #[serde(rename = "false")]
    pub when_false: String,
}

/// Keys accepted by the raw table behind a `doclint schema` section, read back from
/// serde's own unknown-key error so the schema cannot drift from the parser.
#[cfg(test)]
pub(super) fn accepted_keys(section: &str) -> Vec<String> {
    fn probe<T: serde::de::DeserializeOwned + std::fmt::Debug>() -> Vec<String> {
        let err = toml::from_str::<T>("__probe__ = 1").expect_err("probe key must be rejected");
        let (_, expected) = err
            .message()
            .split_once("expected ")
            .expect("serde lists the accepted keys");
        expected
            .split('`')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect()
    }

    match section {
        "doclint.toml" => probe::<RawConfig>(),
        "settings" => probe::<RawSettings>(),
        "settings.semantic" => probe::<RawSemanticSettings>(),
        "kinds" => probe::<RawKind>(),
        "kinds.frontmatter" => probe::<RawFrontmatter>(),
        "kinds.frontmatter.fields" => probe::<RawField>(),
        "kinds.frontmatter.conditionals" => probe::<RawConditional>(),
        "rules" => probe::<RawRules>(),
        "rules.pattern" => probe::<RawPattern>(),
        "rules.vocabulary" => probe::<RawVocabulary>(),
        "rules.vocabulary.terms" => probe::<RawTerm>(),
        "rules.path_refs" => probe::<RawPathRefs>(),
        "rules.registry" => probe::<RawRegistry>(),
        "rules.generated" => probe::<RawGenerated>(),
        "rules.facts" => probe::<RawFacts>(),
        "rules.facts.foreign_key" => probe::<RawForeignKey>(),
        "rules.facts.date_within_linked" => probe::<RawDateWithinLinked>(),
        "rules.semantic" => probe::<RawSemantic>(),
        "rules.semantic.criteria" => probe::<RawCriteria>(),
        other => panic!("no raw table is registered for schema section `{other}`"),
    }
}
