//! `doclint` — fast, agent-first Markdown linter and typechecker for code repositories and Obsidian vaults.

use std::fmt::Write as _;

use config::CompiledPolicy;

pub mod config;
pub mod diagnostic;
pub mod git;
pub mod init;
pub mod markdown;
pub mod rules;
pub mod schema;
#[cfg(test)]
mod testutil;
pub mod workspace;

/// Crate version reported by the CLI.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn single_line(text: &str) -> String {
    text.replace('\r', "\\r")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
}

/// Renders `doclint rules` as one aligned text row per built-in and custom rule.
pub fn rules_text(policy: &CompiledPolicy) -> String {
    let rows: Vec<_> = policy
        .rule_summaries()
        .into_iter()
        .map(|row| (single_line(&row.state.to_string()), row))
        .collect();
    let id_width = rows.iter().map(|(_, row)| row.id.as_str().len()).max();
    let state_width = rows.iter().map(|(state, _)| state.len()).max();
    let (id_width, state_width) = (id_width.unwrap_or(0), state_width.unwrap_or(0));

    let mut out = String::new();
    for (state, row) in &rows {
        // Writing to a `String` cannot fail.
        let _ = writeln!(
            out,
            "{:<id_width$}  {}  {:<7}  {state:<state_width$}  {}",
            row.id.as_str(),
            row.tier,
            row.severity.as_str(),
            single_line(&row.summary),
        );
    }
    out
}

/// Renders `doclint rules --format json` as a pretty-printed array of rule rows.
pub fn rules_json(policy: &CompiledPolicy) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(&policy.rule_summaries())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_non_empty() {
        assert_ne!(VERSION, "");
    }

    #[test]
    fn rules_text_aligns_one_row_per_rule() {
        let policy = config::compile_for_test(
            "[[rules.pattern]]\nid = 'no-todo-markers'\npattern = \"TODO\\nitem\"",
        )
        .expect("compile");
        let text = rules_text(&policy);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), rules::BUILTIN_RULES.len() + 1);
        // Columns are padded to the widest ID and state (`off (no kind has scope `frozen`)`).
        let row = |id: &str, severity: &str, state: &str, summary: &str| {
            format!("{id:<15}  tier1  {severity:<7}  {state:<32}  {summary}")
        };
        assert_eq!(
            lines[0],
            row(
                "STR001",
                "error",
                "on",
                "Duplicate custom heading ID or reserved layout ID collision"
            )
        );
        assert_eq!(
            lines[2],
            row(
                "STR003",
                "warning",
                "off (opt-in; add it to select)",
                "Raw HTML in Markdown body"
            )
        );
        assert_eq!(
            lines[lines.len() - 1],
            row(
                "no-todo-markers",
                "error",
                "on",
                "Forbidden pattern `TODO\\nitem`"
            )
        );
    }
}
