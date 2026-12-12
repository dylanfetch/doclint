//! `doclint` — fast, agent-first Markdown linter and typechecker for code repositories and Obsidian vaults.

pub mod config;
pub mod diagnostic;
pub mod markdown;
pub mod rules;

/// Crate version reported by the CLI.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_non_empty() {
        assert_ne!(VERSION, "");
    }
}
