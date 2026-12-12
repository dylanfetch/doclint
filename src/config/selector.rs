//! Compile-time rule selector resolution shared by global and per-kind selection.
//!
//! Precedence, applied by [`enablement`]: `ignore_rules` (global or kind) always wins;
//! otherwise a kind's `select` replaces the global `select` when the kind declares one;
//! with no `select` at either level a rule follows its registry default.

use std::collections::BTreeSet;
use std::fmt;

use super::ConfigError;
use crate::rules::{BUILTIN_RULES, CustomRuleId, RESERVED_ALL_SELECTOR, RuleId};

/// Set of rule IDs a selector list resolved to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleSet(BTreeSet<RuleId>);

impl RuleSet {
    /// Returns `true` when the set contains the rule with this code.
    pub fn contains(&self, code: &str) -> bool {
        self.0.contains(code)
    }

    /// Rule IDs in code order.
    pub fn iter(&self) -> impl Iterator<Item = &RuleId> {
        self.0.iter()
    }

    /// Number of selected rules.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns `true` when no rule is selected.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Resolved `select` / `ignore_rules` pair of `[settings]` or one `[[kinds]]` entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleSelection {
    /// Explicit rule set, or `None` when `select` is unset.
    pub select: Option<RuleSet>,
    /// Rules switched off regardless of `select`.
    pub ignore: RuleSet,
}

/// Why a rule is inactive for a document or kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffReason {
    /// Listed in `settings.ignore_rules`.
    IgnoredBySettings,
    /// Listed in the matching kind's `ignore_rules`.
    IgnoredByKind,
    /// Missing from an explicit `settings.select`.
    NotInSettingsSelect,
    /// Missing from the matching kind's explicit `select`.
    NotInKindSelect,
    /// Opt-in rule that no `select` names.
    OptIn,
}

impl fmt::Display for OffReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::IgnoredBySettings => "listed in settings.ignore_rules",
            Self::IgnoredByKind => "listed in the kind's ignore_rules",
            Self::NotInSettingsSelect => "not in settings.select",
            Self::NotInKindSelect => "not in the kind's select",
            Self::OptIn => "opt-in; add it to select",
        })
    }
}

/// Decides whether `code` is enabled under the global selection and an optional kind.
pub(super) fn enablement(
    code: &str,
    default_enabled: bool,
    global: &RuleSelection,
    kind: Option<&RuleSelection>,
) -> Result<(), OffReason> {
    if global.ignore.contains(code) {
        return Err(OffReason::IgnoredBySettings);
    }
    if kind.is_some_and(|kind| kind.ignore.contains(code)) {
        return Err(OffReason::IgnoredByKind);
    }
    let (selected, missing) = match (kind.and_then(|kind| kind.select.as_ref()), &global.select) {
        (Some(set), _) => (set.contains(code), OffReason::NotInKindSelect),
        (None, Some(set)) => (set.contains(code), OffReason::NotInSettingsSelect),
        (None, None) => (default_enabled, OffReason::OptIn),
    };
    if selected { Ok(()) } else { Err(missing) }
}

/// Resolves selector strings against every built-in and configured custom rule ID.
#[derive(Debug)]
pub(super) struct SelectorResolver {
    universe: Vec<RuleId>,
}

impl SelectorResolver {
    pub(super) fn new<'a>(custom: impl IntoIterator<Item = &'a CustomRuleId>) -> Self {
        let builtins = BUILTIN_RULES.iter().map(|spec| RuleId::Builtin(spec.rule));
        let custom = custom.into_iter().cloned().map(RuleId::Custom);
        Self {
            universe: builtins.chain(custom).collect(),
        }
    }

    /// Resolves one `select` / `ignore_rules` pair found at `context`.
    pub(super) fn selection(
        &self,
        select: Option<&[String]>,
        ignore_rules: &[String],
        context: &str,
    ) -> Result<RuleSelection, ConfigError> {
        Ok(RuleSelection {
            select: select
                .map(|selectors| self.resolve(selectors, &format!("{context}.select")))
                .transpose()?,
            ignore: self.resolve(ignore_rules, &format!("{context}.ignore_rules"))?,
        })
    }

    /// Resolves each selector as `ALL`, then an exact rule ID, then an ID prefix.
    fn resolve(&self, selectors: &[String], context: &str) -> Result<RuleSet, ConfigError> {
        let mut resolved = BTreeSet::new();
        for selector in selectors {
            if selector.is_empty() {
                return Err(ConfigError::invalid(context, "selector must not be empty"));
            }
            let exact = self.universe.iter().any(|id| id.as_str() == selector);
            let matched: Vec<&RuleId> = self
                .universe
                .iter()
                .filter(|id| match selector.as_str() {
                    RESERVED_ALL_SELECTOR => true,
                    _ if exact => id.as_str() == selector,
                    prefix => id.as_str().starts_with(prefix),
                })
                .collect();
            if matched.is_empty() {
                return Err(ConfigError::invalid(
                    context,
                    format!(
                        "selector `{selector}` matches no built-in or custom rule; \
                         use `ALL`, a rule ID, or an ID prefix (see `doclint rules`)"
                    ),
                ));
            }
            resolved.extend(matched.into_iter().cloned());
        }
        Ok(RuleSet(resolved))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{compile_error, compile_for_test};

    const TWO_PATTERNS: &str = "[[rules.pattern]]\nid = 'PAT1'\npattern = 'a'\n\
                                [[rules.pattern]]\nid = 'PAT10'\npattern = 'b'\n";

    fn codes(set: &RuleSet) -> Vec<&str> {
        set.iter().map(RuleId::as_str).collect()
    }

    #[test]
    fn selectors_resolve_all_exact_ids_and_prefixes() {
        let policy = compile_for_test(&format!(
            "[settings]\nselect = ['LNK', 'PAT1', 'STR003']\nignore_rules = ['ALL']\n{TWO_PATTERNS}"
        ))
        .expect("compile");
        let select = policy.selection.select.as_ref().expect("explicit select");
        // `PAT1` is an exact ID, so it does not also select `PAT10`.
        assert_eq!(
            codes(select),
            ["LNK001", "LNK002", "LNK003", "LNK004", "PAT1", "STR003"]
        );
        assert_eq!(policy.selection.ignore.len(), BUILTIN_RULES.len() + 2);

        let prefixed = compile_for_test(&format!("[settings]\nselect = ['PAT']\n{TWO_PATTERNS}"))
            .expect("compile");
        assert_eq!(
            codes(prefixed.selection.select.as_ref().expect("explicit select")),
            ["PAT1", "PAT10"]
        );
    }

    #[test]
    fn unset_select_differs_from_an_explicit_empty_set() {
        let unset = compile_for_test("").expect("compile");
        assert_eq!(unset.selection.select, None);
        assert!(unset.selection.ignore.is_empty());

        let empty = compile_for_test("[settings]\nselect = []").expect("compile");
        assert_eq!(empty.selection.select, Some(RuleSet::default()));
    }

    #[test]
    fn empty_and_zero_match_selectors_fail_at_load() {
        for (toml, needle) in [
            (
                "[settings]\nselect = ['']",
                "settings.select: selector must not be empty",
            ),
            (
                "[settings]\nselect = ['XYZ']",
                "selector `XYZ` matches no built-in or custom rule",
            ),
            (
                "[settings]\nignore_rules = ['lnk']",
                "settings.ignore_rules",
            ),
            (
                "[[kinds]]\nname = 'adr'\nfiles = ['adr/*.md']\nignore_rules = ['NOPE']",
                "kinds[0] (`adr`).ignore_rules",
            ),
        ] {
            let err = compile_error(toml);
            assert!(err.contains(needle), "`{toml}` → {err}");
        }
    }

    #[test]
    fn enablement_lets_kind_select_override_and_ignores_win() {
        let policy = compile_for_test(
            "[settings]\nselect = ['LNK']\nignore_rules = ['LNK003']\n\
             [[kinds]]\nname = 'k'\nfiles = ['k/*.md']\nselect = ['STR', 'LNK003']\nignore_rules = ['STR002']",
        )
        .expect("compile");
        let global = &policy.selection;
        let kind = Some(&policy.kinds[0].selection);

        assert_eq!(enablement("LNK001", true, global, None), Ok(()));
        assert_eq!(
            enablement("STR001", true, global, None),
            Err(OffReason::NotInSettingsSelect)
        );
        assert_eq!(
            enablement("LNK003", true, global, kind),
            Err(OffReason::IgnoredBySettings)
        );
        assert_eq!(enablement("STR003", false, global, kind), Ok(()));
        assert_eq!(
            enablement("STR002", true, global, kind),
            Err(OffReason::IgnoredByKind)
        );
        assert_eq!(
            enablement("LNK001", true, global, kind),
            Err(OffReason::NotInKindSelect)
        );

        let defaults = RuleSelection::default();
        assert_eq!(enablement("STR001", true, &defaults, None), Ok(()));
        assert_eq!(
            enablement("STR003", false, &defaults, None),
            Err(OffReason::OptIn)
        );
    }
}
