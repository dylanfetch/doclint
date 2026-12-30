//! [`CompiledPolicy`]: the single validation and compilation boundary for `doclint.toml`.
//!
//! Applicability precedence: the first `[[kinds]]` entry whose `files` match a document
//! classifies it (unclassified documents are `live`); a rule then applies when its required
//! scope equals the document's scope, any kind-level requirement is configured on that kind,
//! and `selector::enablement` allows it for that kind. The per-document query and the rule
//! summaries both go through `CompiledPolicy::activity`.

#[cfg(feature = "native")]
use std::fs;
#[cfg(feature = "native")]
use std::io;
use std::iter;
use std::path::Path;

#[cfg(any(feature = "native", test))]
use serde::Serialize;

#[cfg(any(feature = "native", test))]
use super::Severity;
use super::custom::{CustomRule, compile_rules};
#[cfg(any(feature = "native", test))]
use super::custom::{RegistryIndex, RegistryRule};
use super::kinds::Kind;
use super::raw::RawConfig;
#[cfg(feature = "native")]
use super::selector::IgnoreEntry;
use super::selector::{OffReason, RuleSelection, SelectorResolver, enablement};
use super::semantic::SemanticSettings;
use super::settings::Settings;
use super::version;
use super::{ConfigError, DocScope};
use crate::diagnostic::RepoPath;
#[cfg(any(feature = "native", test))]
use crate::diagnostic::RuleSummary;
#[cfg(any(feature = "native", test))]
use crate::rules::{BUILTIN_RULES, RuleId, RuleTier};
use crate::rules::{BuiltinRule, BuiltinRuleSpec};

/// File name of the config looked up in the lint root.
#[cfg(feature = "native")]
pub const CONFIG_FILE_NAME: &str = "doclint.toml";

/// Fully validated policy compiled from `doclint.toml` (or zero-config defaults).
#[derive(Debug, Clone)]
pub struct CompiledPolicy {
    /// Compiled `[settings]`.
    pub settings: Settings,
    /// Compiled `[settings.semantic]`.
    #[cfg(any(feature = "native", test))]
    pub semantic: SemanticSettings,
    /// Global `select` / `ignore_rules`.
    pub selection: RuleSelection,
    /// Document kinds in declaration order.
    pub kinds: Vec<Kind>,
    /// Custom rules in family, then declaration, order.
    pub custom_rules: Vec<CustomRule>,
}

impl CompiledPolicy {
    /// Loads the policy for `lint_root`.
    ///
    /// Without `explicit`, `<lint_root>/doclint.toml` is read and a genuinely absent file yields
    /// the zero-config defaults; broken symlinks and other read failures still return
    /// [`ConfigError::Read`]. An `explicit` path must exist.
    #[cfg(feature = "native")]
    pub fn load(lint_root: &Path, explicit: Option<&Path>) -> Result<Self, ConfigError> {
        let path = explicit.map_or_else(|| lint_root.join(CONFIG_FILE_NAME), Path::to_path_buf);
        match fs::read_to_string(&path) {
            Ok(source) => Self::compile(&source, lint_root),
            Err(err) if explicit.is_none() && err.kind() == io::ErrorKind::NotFound => {
                match fs::symlink_metadata(&path) {
                    Err(meta_err) if meta_err.kind() == io::ErrorKind::NotFound => {
                        Self::compile("", lint_root)
                    }
                    Ok(_) => Err(ConfigError::Read { path, source: err }),
                    Err(source) => Err(ConfigError::Read { path, source }),
                }
            }
            Err(source) => Err(ConfigError::Read { path, source }),
        }
    }

    /// Parses and compiles `doclint.toml` text; relative `file:` mounts resolve against `lint_root`.
    pub fn compile(source: &str, lint_root: &Path) -> Result<Self, ConfigError> {
        version::require_supported(source)?;
        let raw: RawConfig = toml::from_str(source).map_err(|err| ConfigError::Parse {
            message: err.to_string(),
        })?;
        let custom_rules = compile_rules(&raw.rules)?;
        let semantic = SemanticSettings::compile(&raw.settings.semantic, &raw.rules.semantic)?;
        #[cfg(not(any(feature = "native", test)))]
        let _ = semantic;
        let resolver = SelectorResolver::new(custom_rules.iter().map(|rule| &rule.header().id));

        let mut kinds: Vec<Kind> = Vec::with_capacity(raw.kinds.len());
        for (index, raw_kind) in raw.kinds.iter().enumerate() {
            let kind = Kind::compile(raw_kind, index, &resolver)?;
            if kinds.iter().any(|earlier| earlier.name == kind.name) {
                return Err(ConfigError::invalid(
                    format!("kinds[{index}] (`{}`)", kind.name),
                    "duplicate kind name; every kind needs a unique `name`",
                ));
            }
            kinds.push(kind);
        }

        Ok(Self {
            settings: Settings::compile(&raw.settings, lint_root)?,
            #[cfg(any(feature = "native", test))]
            semantic,
            selection: resolver.selection(
                raw.settings.select.as_deref(),
                &raw.settings.ignore_rules,
                "settings",
            )?,
            kinds,
            custom_rules,
        })
    }

    /// Classifies `path` once so each rule can be queried without re-matching kinds.
    pub fn for_doc<'a>(&'a self, path: &'a RepoPath) -> DocPolicy<'a> {
        DocPolicy {
            policy: self,
            path,
            kind: self.kinds.iter().find(|kind| kind.docs.is_match(path)),
        }
    }

    /// Effective state of every built-in and custom rule, for `doclint rules` and `--explain`.
    #[cfg(any(feature = "native", test))]
    pub fn rule_summaries(&self) -> Vec<RuleInfo> {
        let builtins = BUILTIN_RULES.iter().map(|spec| RuleInfo {
            id: RuleId::Builtin(spec.rule),
            tier: spec.tier,
            severity: spec.default_severity,
            summary: spec.summary.to_owned(),
            state: self.summarize(Subject::Builtin(spec), Vec::new()),
        });
        let custom = self.custom_rules.iter().map(|rule| RuleInfo {
            id: RuleId::Custom(rule.header().id.clone()),
            tier: rule.tier(),
            severity: rule.header().severity,
            summary: rule.summary(),
            state: self.summarize(
                Subject::Custom(rule),
                rule.conditions(self.semantic.enabled),
            ),
        });
        builtins.chain(custom).collect()
    }

    /// Whether `subject` runs for documents of `kind` (`None` is unclassified documents).
    fn activity(&self, subject: Subject<'_>, kind: Option<&Kind>) -> Activity {
        let scope = kind.map_or(DocScope::Live, |kind| kind.scope);
        if !subject.applies_to_scope(scope) {
            return Activity::OutOfScope;
        }
        if !subject.configured_for(kind) {
            return Activity::Unconfigured;
        }
        let local = kind.map(|kind| &kind.selection);
        match enablement(
            subject.code(),
            subject.default_enabled(),
            &self.selection,
            local,
        ) {
            Ok(()) => Activity::Active,
            Err(reason) => Activity::Off(reason),
        }
    }

    /// Activity of `subject` for unclassified documents, then for every kind.
    fn activities<'a>(
        &'a self,
        subject: Subject<'a>,
    ) -> impl Iterator<Item = (Activity, Option<&'a Kind>)> {
        let kinds = iter::once(None).chain(self.kinds.iter().map(Some));
        kinds.map(move |kind| (self.activity(subject, kind), kind))
    }

    /// Whether a deterministic check of the whole tree finds everything `rule` could
    /// report: an `ignore_rules` entry that hides nothing from it is then unneeded.
    ///
    /// `FRZ001` and a pattern rule with `only_new_text` report only under `--diff-base`,
    /// and a semantic rule runs only in a Tier 3 run, for some modes also only under
    /// `--diff-base`, and may stop early.
    /// A rule that is off or no longer configured reports nothing, which settles it.
    #[cfg(feature = "native")]
    pub fn whole_tree_settles(&self, rule: &RuleId) -> bool {
        match rule {
            RuleId::Builtin(rule) => *rule != BuiltinRule::Frz001,
            RuleId::Custom(id) => !self.custom_rules.iter().any(|custom| {
                let settles =
                    !matches!(custom, CustomRule::Semantic(_)) && !custom.checks_only_new_text();
                !settles && custom.header().id == *id
            }),
        }
    }

    /// Every `ignore_rules` entry: of `[settings]`, then of each kind.
    #[cfg(feature = "native")]
    pub fn ignore_entries(&self) -> impl Iterator<Item = PlacedIgnore<'_>> {
        let settings = iter::once((None, &self.selection));
        let kinds = self.kinds.iter();
        let lists = settings.chain(kinds.map(|kind| (Some(kind.name.as_str()), &kind.selection)));
        lists.flat_map(|(kind, selection)| {
            let entries = selection.ignore.iter().enumerate();
            entries.map(move |(position, entry)| PlacedIgnore {
                kind,
                position,
                entry,
            })
        })
    }

    /// This policy as if its config did not have the `ignore_rules` entries `left_out`.
    #[cfg(feature = "native")]
    pub fn without_ignores(&self, left_out: &[PlacedIgnore<'_>]) -> Self {
        let mut policy = self.clone();
        let kinds = policy.kinds.iter_mut();
        let kinds = kinds.map(|kind| (Some(kind.name.as_str()), &mut kind.selection));
        for (kind, selection) in iter::once((None, &mut policy.selection)).chain(kinds) {
            let mut position = 0;
            selection.ignore.retain(|_| {
                let gone = left_out
                    .iter()
                    .any(|entry| entry.kind == kind && entry.position == position);
                position += 1;
                !gone
            });
        }
        policy
    }

    /// The first rule `ignored` names that runs under this policy for a kind of document
    /// the entry covers, and that [`Self::whole_tree_settles`] does not hold for.
    #[cfg(feature = "native")]
    pub fn unsettled_rule_of<'a>(&self, ignored: &PlacedIgnore<'a>) -> Option<&'a RuleId> {
        let runs = |rule: &RuleId| {
            let subject = match rule {
                RuleId::Builtin(rule) => Some(Subject::Builtin(rule.spec())),
                RuleId::Custom(id) => {
                    let mut customs = self.custom_rules.iter();
                    let custom = customs.find(|custom| custom.header().id == *id);
                    custom.map(Subject::Custom)
                }
            };
            subject.is_some_and(|subject| {
                self.activities(subject).any(|(activity, kind)| {
                    let covered = ignored.kind.is_none()
                        || ignored.kind == kind.map(|kind| kind.name.as_str());
                    covered && activity == Activity::Active
                })
            })
        };
        let mut rules = ignored.entry.rules.iter();
        rules.find(|rule| !self.whole_tree_settles(rule) && runs(rule))
    }

    /// Paths of `paths` whose kind is `kind`; `None` selects the unclassified ones.
    #[cfg(feature = "native")]
    pub fn documents_of_kind<'a>(
        &'a self,
        kind: Option<&'a Kind>,
        paths: impl IntoIterator<Item = &'a RepoPath>,
    ) -> impl Iterator<Item = &'a RepoPath> {
        let name = |kind: Option<&'a Kind>| kind.map(|kind| kind.name.as_str());
        let paths = paths.into_iter();
        paths.filter(move |path| name(self.for_doc(path).kind()) == name(kind))
    }

    /// Whether `select` or `ignore_rules` turns custom `rule` off wherever it could run.
    #[cfg(feature = "native")]
    pub fn custom_is_deselected(&self, rule: &CustomRule) -> bool {
        self.deselected(Subject::Custom(rule)).is_some()
    }

    /// Why rule selection turns `subject` off, or `None` when some kind of document leaves
    /// it on, or when only a scope or missing kind configuration keeps it from running.
    #[cfg(any(feature = "native", test))]
    fn deselected(&self, subject: Subject<'_>) -> Option<OffReason> {
        // A registry with one index only runs there. Other kinds cannot enable it.
        if let Some(index) = subject.only_document() {
            return match self.activity(subject, self.for_doc(index).kind()) {
                Activity::Off(reason) => Some(reason),
                Activity::Active | Activity::OutOfScope | Activity::Unconfigured => None,
            };
        }
        let mut first_reason = None;
        for (activity, _) in self.activities(subject) {
            match activity {
                Activity::Active => return None,
                Activity::Off(reason) => {
                    first_reason.get_or_insert(reason);
                }
                Activity::OutOfScope | Activity::Unconfigured => {}
            }
        }
        first_reason
    }

    /// Returns `false` when custom `rule` is off for every kind and for unclassified
    /// documents, so that it can run on no document whatever its path.
    pub fn custom_can_run(&self, rule: &CustomRule) -> bool {
        let mut activities = self.activities(Subject::Custom(rule));
        activities.any(|(activity, _)| activity == Activity::Active)
    }

    /// Folds per-kind activity and rule-specific `conditions` into one [`RuleSummary`].
    #[cfg(any(feature = "native", test))]
    fn summarize(&self, subject: Subject<'_>, mut conditions: Vec<String>) -> RuleSummary {
        if let Some(reason) = self.deselected(subject) {
            return RuleSummary::Off {
                reason: reason.to_string(),
            };
        }
        if let Some(index) = subject.only_document() {
            let doc = self.for_doc(index);
            return if self.activity(subject, doc.kind()) == Activity::Active {
                RuleSummary::Conditional {
                    detail: conditions.join("; "),
                }
            } else {
                RuleSummary::Off {
                    reason: format!("registry index has scope `{}`", doc.scope()),
                }
            };
        }

        let mut unclassified_active = false;
        let mut active_kinds = Vec::new();
        let mut off_kinds = Vec::new();
        let mut out_of_scope_configured = false;
        for (activity, kind) in self.activities(subject) {
            match (activity, kind) {
                (Activity::Active, None) => unclassified_active = true,
                (Activity::Active, Some(kind)) => active_kinds.push(kind.name.as_str()),
                (Activity::Off(_), kind) => {
                    off_kinds.extend(kind.map(|kind| kind.name.as_str()));
                }
                (Activity::OutOfScope, kind) => {
                    out_of_scope_configured |= subject.configured_for(kind);
                }
                (Activity::Unconfigured, _) => {}
            }
        }

        if !unclassified_active && active_kinds.is_empty() {
            let reason = subject
                .unconfigured_reason(out_of_scope_configured)
                .unwrap_or_else(|| format!("no kind has scope `{}`", subject.required_scope()));
            return RuleSummary::Off { reason };
        }
        if !unclassified_active {
            conditions.insert(0, format!("kinds: {}", active_kinds.join(", ")));
        } else if !off_kinds.is_empty() {
            conditions.insert(
                0,
                format!(
                    "{} docs except kinds: {}",
                    subject.required_scope(),
                    off_kinds.join(", ")
                ),
            );
        }
        if conditions.is_empty() {
            RuleSummary::On
        } else {
            RuleSummary::Conditional {
                detail: conditions.join("; "),
            }
        }
    }
}

/// One `ignore_rules` entry and where the config has it.
#[cfg(feature = "native")]
#[derive(Debug, Clone, Copy)]
pub struct PlacedIgnore<'a> {
    /// Name of the kind that lists the entry; `None` for `[settings]`.
    pub kind: Option<&'a str>,
    /// Index in its `ignore_rules` list.
    position: usize,
    /// The selector and the rules it names.
    pub entry: &'a IgnoreEntry,
}

/// A rule as seen by rule selection: either a built-in spec or a compiled custom rule.
#[derive(Debug, Clone, Copy)]
enum Subject<'a> {
    Builtin(&'static BuiltinRuleSpec),
    Custom(&'a CustomRule),
}

impl Subject<'_> {
    /// The one document a rule can run on, when the config names it.
    #[cfg(any(feature = "native", test))]
    const fn only_document(&self) -> Option<&RepoPath> {
        match self {
            Self::Custom(CustomRule::Registry(RegistryRule {
                index: RegistryIndex::One(index),
                ..
            })) => Some(index),
            _ => None,
        }
    }

    fn code(&self) -> &str {
        match self {
            Self::Builtin(spec) => spec.code,
            Self::Custom(rule) => rule.header().id.as_str(),
        }
    }

    /// Custom rules are on unless deselected; built-ins follow the registry.
    const fn default_enabled(&self) -> bool {
        match self {
            Self::Builtin(spec) => spec.default_enabled,
            Self::Custom(_) => true,
        }
    }

    /// Custom rules check live documents only; built-ins follow the registry.
    const fn required_scope(&self) -> DocScope {
        match self {
            Self::Builtin(spec) => spec.required_scope,
            Self::Custom(_) => DocScope::Live,
        }
    }

    fn applies_to_scope(&self, scope: DocScope) -> bool {
        match self {
            Self::Builtin(spec) => spec.applies_to_scope(scope),
            Self::Custom(_) => scope == self.required_scope(),
        }
    }

    fn configured_for(&self, kind: Option<&Kind>) -> bool {
        match self {
            Self::Builtin(spec) => spec.applies_to_kind(kind),
            Self::Custom(_) => true,
        }
    }

    #[cfg(any(feature = "native", test))]
    fn unconfigured_reason(&self, only_non_live: bool) -> Option<String> {
        match self {
            Self::Builtin(spec) => spec.unconfigured_reason(only_non_live),
            Self::Custom(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Activity {
    Active,
    OutOfScope,
    Unconfigured,
    Off(OffReason),
}

/// Policy view of one document: its kind, scope, and which rules apply to it.
#[derive(Debug, Clone, Copy)]
pub struct DocPolicy<'a> {
    policy: &'a CompiledPolicy,
    path: &'a RepoPath,
    kind: Option<&'a Kind>,
}

impl<'a> DocPolicy<'a> {
    /// First kind whose `files` match the document, if any.
    pub const fn kind(&self) -> Option<&'a Kind> {
        self.kind
    }

    /// Scope of the document; unclassified documents are `live`.
    pub fn scope(&self) -> DocScope {
        self.kind.map_or(DocScope::Live, |kind| kind.scope)
    }

    /// Returns `true` when built-in `rule` must run on this document.
    pub fn builtin_applies(&self, rule: BuiltinRule) -> bool {
        self.policy
            .activity(Subject::Builtin(rule.spec()), self.kind)
            == Activity::Active
    }

    /// Returns `true` when custom `rule` must run on this document.
    pub fn custom_applies(&self, rule: &CustomRule) -> bool {
        rule.applies_to(self.path)
            && self.policy.activity(Subject::Custom(rule), self.kind) == Activity::Active
    }
}

/// One row of `doclint rules`: a rule with its effective state under the policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg(any(feature = "native", test))]
pub struct RuleInfo {
    /// Rule code.
    pub id: RuleId,
    /// Engine tier.
    pub tier: RuleTier,
    /// Severity of the rule's findings.
    pub severity: Severity,
    /// One-line description.
    pub summary: String,
    /// Effective activation state.
    #[serde(flatten)]
    pub state: RuleSummary,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{compile_error, compile_for_test};

    const KINDS: &str = "\
[[kinds]]
name = 'adr'
files = ['docs/adr/**']
select = ['STR', 'no-todo']
ignore_rules = ['STR002']

[[kinds]]
name = 'old'
files = ['docs/adr/old/**', 'archive/**']
scope = 'archive'

[[kinds]]
name = 'legal'
files = ['legal/**']
scope = 'frozen'

[[rules.pattern]]
id = 'no-todo'
pattern = 'TODO'
files = ['docs/**']

[[rules.semantic]]
id = 'drift'
mode = 'diff'
criteria = { true = 'The change contradicts the doc.', false = 'The change is consistent.' }
";

    fn path(raw: &str) -> RepoPath {
        RepoPath::parse(raw).expect("valid repo path")
    }

    fn state(policy: &CompiledPolicy, code: &str) -> RuleSummary {
        let rows = policy.rule_summaries();
        let row = rows.iter().find(|row| row.id.as_str() == code);
        row.unwrap_or_else(|| panic!("no summary for `{code}`"))
            .state
            .clone()
    }

    fn conditional(detail: &str) -> RuleSummary {
        RuleSummary::Conditional {
            detail: detail.to_owned(),
        }
    }

    fn off(reason: &str) -> RuleSummary {
        RuleSummary::Off {
            reason: reason.to_owned(),
        }
    }

    #[test]
    #[cfg(feature = "native")]
    fn load_gives_zero_config_only_for_a_missing_default_file() {
        let root = Path::new("/nonexistent-doclint-root");
        let policy = CompiledPolicy::load(root, None).expect("zero config");
        assert!(policy.kinds.is_empty() && policy.custom_rules.is_empty());

        let explicit = root.join("custom.toml");
        let err =
            CompiledPolicy::load(root, Some(&explicit)).expect_err("explicit path must exist");
        assert!(matches!(&err, ConfigError::Read { path, .. } if *path == explicit));
        assert!(err.to_string().contains("custom.toml"));

        let dir_root =
            std::env::temp_dir().join(format!("doclint-policy-dir-{}", std::process::id()));
        let default_dir = dir_root.join(CONFIG_FILE_NAME);
        let _ = fs::remove_dir_all(&dir_root);
        fs::create_dir_all(&default_dir).expect("create directory at default config path");
        let dir_err = CompiledPolicy::load(&dir_root, None)
            .expect_err("unreadable default path must not fall back to zero config");
        let _ = fs::remove_dir_all(&dir_root);
        assert!(matches!(&dir_err, ConfigError::Read { path, .. } if *path == default_dir));
    }

    #[cfg(unix)]
    #[test]
    #[cfg(feature = "native")]
    fn load_rejects_dangling_default_symlink_and_follows_valid_symlink() {
        use std::os::unix::fs::symlink;
        use std::path::PathBuf;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(
            std::env::temp_dir().join(format!("doclint-policy-symlink-{}", std::process::id())),
        );
        let _ = fs::remove_dir_all(&dir.0);
        fs::create_dir_all(&dir.0).expect("create temp dir");

        let default_path = dir.0.join(CONFIG_FILE_NAME);
        let missing_target = dir.0.join("missing.toml");
        symlink(&missing_target, &default_path).expect("create dangling symlink");

        let err = CompiledPolicy::load(&dir.0, None)
            .expect_err("dangling default symlink must not fall back to zero config");
        assert!(matches!(&err, ConfigError::Read { path, .. } if *path == default_path));

        let real_target = dir.0.join("real.toml");
        fs::write(
            &real_target,
            "[[kinds]]\nname = 'adr'\nfiles = ['adr/**']\n",
        )
        .expect("write target");
        fs::remove_file(&default_path).expect("remove dangling symlink");
        symlink(&real_target, &default_path).expect("create valid symlink");

        let policy = CompiledPolicy::load(&dir.0, None).expect("valid symlink loads");
        assert_eq!(policy.kinds.len(), 1);
        assert_eq!(policy.kinds[0].name, "adr");
    }

    #[test]
    fn malformed_toml_and_unknown_tables_report_their_position() {
        assert!(compile_error("[settings\n").contains("line 1"));
        assert!(compile_error("[setting]\n").contains("unknown field `setting`"));
        assert!(compile_error("[rules.regex]\n").contains("unknown field `regex`"));
    }

    #[test]
    fn a_document_a_kind_excludes_goes_on_to_the_next_match() {
        let policy = compile_for_test(
            "[[kinds]]\nname = 'adr'\nfiles = ['docs/adr/**']\n\
             exclude = ['./docs/adr/README.md', 'docs/adr/drafts/**']\n\
             [[kinds]]\nname = 'draft'\nfiles = ['docs/adr/drafts/**']\nscope = 'archive'\n",
        )
        .expect("compile");
        let kind = |file: &str| {
            let file = path(file);
            let doc = policy.for_doc(&file);
            (doc.kind().map(|kind| kind.name.clone()), doc.scope())
        };
        let named = |name: &str, scope| (Some(name.to_owned()), scope);
        assert_eq!(kind("docs/adr/0001.md"), named("adr", DocScope::Live));
        assert_eq!(
            kind("docs/adr/drafts/a.md"),
            named("draft", DocScope::Archive)
        );
        assert_eq!(kind("docs/adr/README.md"), (None, DocScope::Live));
    }

    #[test]
    fn first_matching_kind_classifies_and_unclassified_docs_are_live() {
        let policy = compile_for_test(KINDS).expect("compile");
        let no_todo = &policy.custom_rules[0];

        // `docs/adr/old/x.md` matches `adr` first even though `old` also matches.
        let nested_path = path("docs/adr/old/x.md");
        let nested = policy.for_doc(&nested_path);
        assert_eq!(nested.kind().map(|kind| kind.name.as_str()), Some("adr"));
        assert_eq!(nested.scope(), DocScope::Live);
        // The kind's own select replaces the defaults; its ignore_rules still win.
        assert!(nested.builtin_applies(BuiltinRule::Str003));
        assert!(!nested.builtin_applies(BuiltinRule::Str002));
        assert!(!nested.builtin_applies(BuiltinRule::Lnk001));
        assert!(nested.custom_applies(no_todo));

        let plain_path = path("README.md");
        let plain = policy.for_doc(&plain_path);
        assert!(plain.kind().is_none());
        assert_eq!(plain.scope(), DocScope::Live);
        assert!(plain.builtin_applies(BuiltinRule::Lnk001));
        assert!(!plain.builtin_applies(BuiltinRule::Str003));
        assert!(!plain.builtin_applies(BuiltinRule::Frz001));
        // Enabled, but outside the rule's own `files`.
        assert!(!plain.custom_applies(no_todo));

        let archived_path = path("archive/2020.md");
        let archived = policy.for_doc(&archived_path);
        assert_eq!(archived.scope(), DocScope::Archive);
        assert!(
            BuiltinRule::ALL
                .iter()
                .all(|&rule| !archived.builtin_applies(rule))
        );

        let frozen_path = path("legal/terms.md");
        let frozen = policy.for_doc(&frozen_path);
        assert!(frozen.builtin_applies(BuiltinRule::Frz001));
        assert!(!frozen.builtin_applies(BuiltinRule::Lnk001));
    }

    #[test]
    fn summaries_for_zero_config_follow_registry_defaults() {
        let policy = compile_for_test("").expect("compile");
        assert_eq!(policy.rule_summaries().len(), BUILTIN_RULES.len());
        assert_eq!(state(&policy, "LNK001"), RuleSummary::On);
        assert_eq!(state(&policy, "FMT001"), RuleSummary::On);
        assert_eq!(state(&policy, "STR003"), off("opt-in; add it to select"));
        assert_eq!(
            state(&policy, "FMT002"),
            off("no kind declares frontmatter field constraints")
        );
        assert_eq!(
            state(&policy, "FMT003"),
            off("no kind sets `allow_unknown = false`")
        );
        assert_eq!(
            state(&policy, "FMT004"),
            off("no kind declares aliases or deprecated fields")
        );
        assert_eq!(
            state(&policy, "FMT005"),
            off("no kind configures filename or date checks")
        );
        assert_eq!(
            state(&policy, "KND001"),
            off("no kind declares `required_headings`")
        );
        assert_eq!(
            state(&policy, "KND002"),
            off("no kind declares `required_phrases`")
        );
        assert_eq!(state(&policy, "FRZ001"), off("no kind has scope `frozen`"));
    }

    #[test]
    fn summaries_share_kind_and_custom_applicability_with_the_doc_query() {
        let policy = compile_for_test(KINDS).expect("compile");
        assert_eq!(state(&policy, "STR001"), RuleSummary::On);
        assert_eq!(
            state(&policy, "STR002"),
            conditional("live docs except kinds: adr")
        );
        assert_eq!(state(&policy, "STR003"), conditional("kinds: adr"));
        assert_eq!(
            state(&policy, "LNK001"),
            conditional("live docs except kinds: adr")
        );
        assert_eq!(state(&policy, "FRZ001"), conditional("kinds: legal"));
        assert_eq!(state(&policy, "no-todo"), conditional("files: docs/**"));
        assert_eq!(
            state(&policy, "drift"),
            conditional("live docs except kinds: adr; requires --semantic and --diff-base")
        );

        let narrowed = compile_for_test(&format!(
            "[settings]\nselect = ['LNK', 'FRZ']\nignore_rules = ['LNK003']\n{KINDS}"
        ))
        .expect("compile");
        assert_eq!(
            state(&narrowed, "LNK003"),
            off("listed in settings.ignore_rules")
        );
        assert_eq!(state(&narrowed, "FMT001"), off("not in settings.select"));
        assert_eq!(
            state(&narrowed, "no-todo"),
            conditional("kinds: adr; files: docs/**")
        );
        assert_eq!(state(&narrowed, "drift"), off("not in settings.select"));
    }

    #[test]
    fn registry_summary_uses_the_actual_index_kind() {
        let index = path("docs/index.md");
        for (selection, expected) in [
            (
                "scope = 'archive'",
                off("registry index has scope `archive`"),
            ),
            (
                "ignore_rules = ['catalog']",
                off("listed in the kind's ignore_rules"),
            ),
            ("select = ['catalog']", conditional("index: docs/index.md")),
        ] {
            let policy = compile_for_test(&format!(
                "[[kinds]]\nname = 'docs'\nfiles = ['docs/**']\n{selection}\n\
                 [[rules.registry]]\nid = 'catalog'\nindex = 'docs/index.md'\nsource_glob = 'docs/*.md'"
            )).expect("compile");
            let summary = state(&policy, "catalog");
            assert_eq!(summary, expected);
            assert_eq!(
                !matches!(summary, RuleSummary::Off { .. }),
                policy
                    .for_doc(&index)
                    .custom_applies(&policy.custom_rules[0])
            );
        }

        // Many indexes may be of any kind, so their rule is summarized like any other.
        let many = compile_for_test(
            "[[kinds]]\nname = 'old'\nfiles = ['old/**']\nignore_rules = ['sections']\n\
             [[rules.registry]]\nid = 'sections'\nindex_glob = '**/index.md'\nsource_dir_glob = '*/'",
        )
        .expect("compile");
        assert_eq!(
            state(&many, "sections"),
            conditional("live docs except kinds: old; index_glob: **/index.md")
        );
        assert_eq!(
            many.custom_rules[0].summary(),
            "Registry parity between each `**/index.md` and directories `*` below its directory"
        );

        // Source exclusions are a condition of the rule, whatever its summary says.
        let excluding = compile_for_test(
            "[[rules.registry]]\nid = 'catalog'\ndescription = 'Every doc is indexed'\n\
             index = 'docs/index.md'\nsource_glob = 'docs/*.md'\nexclude = ['docs/_*.md', 'docs/wip.md']",
        )
        .expect("compile");
        assert_eq!(
            state(&excluding, "catalog"),
            conditional("index: docs/index.md; exclude: docs/_*.md, docs/wip.md")
        );
        assert_eq!(excluding.custom_rules[0].summary(), "Every doc is indexed");
    }

    #[test]
    fn kind_configured_rules_reflect_exact_triggers_and_precedence() {
        // `required_block` alone keeps `FMT002`–`FMT005` off while `FMT001` stays on.
        let block_only = compile_for_test(
            "[[kinds]]\nname = 'notes'\nfiles = ['notes/**']\n\
             [kinds.frontmatter]\nrequired_block = true\n",
        )
        .expect("compile");
        assert_eq!(state(&block_only, "FMT001"), RuleSummary::On);
        for code in ["FMT002", "FMT003", "FMT004", "FMT005", "KND001", "KND002"] {
            assert!(
                matches!(state(&block_only, code), RuleSummary::Off { .. }),
                "{code}"
            );
        }

        // Exact per-rule triggers across separate kinds; bare/deprecated-only/alias-only
        // fields never falsely activate `FMT002`, while conditionals and typed deprecated
        // fields do.
        let mixed = compile_for_test(
            "[[kinds]]\nname = 'closed'\nfiles = ['closed/**']\n\
             [kinds.frontmatter]\nallow_unknown = false\n[kinds.frontmatter.fields.title]\n\
             [[kinds]]\nname = 'legacy'\nfiles = ['legacy/**']\n\
             [kinds.frontmatter.fields.old]\ndeprecated = true\n\
             [kinds.frontmatter.fields.status]\naliases = ['state']\n\
             [[kinds]]\nname = 'cond'\nfiles = ['cond/**']\n\
             [kinds.frontmatter]\nconditionals = [{ field = 'a', equals = ['1'], require = ['b'] }]\n\
             [[kinds]]\nname = 'dated'\nfiles = ['dated/**']\n\
             [kinds.frontmatter]\ndir_date_matches = 'date'\n\
             [kinds.frontmatter.fields.old_num]\ndeprecated = true\ntype = 'int'\n\
             [[kinds]]\nname = 'guide'\nfiles = ['guides/**']\n\
             required_headings = ['Overview']\nrequired_phrases = ['Owner:']\n",
        )
        .expect("compile");
        assert_eq!(state(&mixed, "FMT001"), RuleSummary::On);
        assert_eq!(state(&mixed, "FMT002"), conditional("kinds: cond, dated"));
        assert_eq!(state(&mixed, "FMT003"), conditional("kinds: closed"));
        assert_eq!(state(&mixed, "FMT004"), conditional("kinds: legacy, dated"));
        assert_eq!(state(&mixed, "FMT005"), conditional("kinds: dated"));
        assert_eq!(state(&mixed, "KND001"), conditional("kinds: guide"));
        assert_eq!(state(&mixed, "KND002"), conditional("kinds: guide"));

        let (plain_path, guide_path, closed_path) = (
            path("README.md"),
            path("guides/start.md"),
            path("closed/a.md"),
        );
        let (plain, guide, closed) = (
            mixed.for_doc(&plain_path),
            mixed.for_doc(&guide_path),
            mixed.for_doc(&closed_path),
        );
        assert!(plain.builtin_applies(BuiltinRule::Fmt001));
        assert!(!plain.builtin_applies(BuiltinRule::Knd001));
        assert!(!plain.builtin_applies(BuiltinRule::Fmt002));
        assert!(guide.builtin_applies(BuiltinRule::Knd001));
        assert!(guide.builtin_applies(BuiltinRule::Knd002));
        assert!(!guide.builtin_applies(BuiltinRule::Fmt003));
        assert!(closed.builtin_applies(BuiltinRule::Fmt003));
        assert!(!closed.builtin_applies(BuiltinRule::Fmt002));

        // Selector overrides report the selector reason once a live kind configures the rule;
        // an archive-only configuration explains that no live kind declares it.
        let overridden = compile_for_test(
            "[settings]\nignore_rules = ['KND001']\n\
             [[kinds]]\nname = 'runbook'\nfiles = ['runbooks/**']\n\
             required_headings = ['Rollback']\nrequired_phrases = ['Owner:']\n\
             ignore_rules = ['KND002']\n\
             [[kinds]]\nname = 'old'\nfiles = ['archive/**']\nscope = 'archive'\n\
             [kinds.frontmatter]\nfilename_date_matches = 'date'\n",
        )
        .expect("compile");
        assert_eq!(
            state(&overridden, "KND001"),
            off("listed in settings.ignore_rules")
        );
        assert_eq!(
            state(&overridden, "KND002"),
            off("listed in the kind's ignore_rules")
        );
        assert_eq!(
            state(&overridden, "FMT005"),
            off("no live kind configures filename or date checks")
        );
    }

    #[test]
    fn rule_info_serializes_as_one_flat_row() {
        let policy = compile_for_test(KINDS).expect("compile");
        let rows = serde_json::to_value(policy.rule_summaries()).expect("serialize");
        assert_eq!(
            rows[0],
            serde_json::json!({
                "id": "STR001",
                "tier": "tier1",
                "severity": "error",
                "summary": "Duplicate heading ID or reserved layout ID collision",
                "state": "on",
            })
        );
        let custom = rows.as_array().expect("array").last().expect("custom row");
        assert_eq!(custom["id"], "drift");
        assert_eq!(custom["tier"], "tier3");
        assert_eq!(custom["state"], "conditional");
        assert_eq!(custom["summary"], "Semantic `diff` check");
    }
}
