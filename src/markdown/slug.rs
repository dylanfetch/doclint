//! Heading sluggers for the `gfm` and `toc` [`SluggerDialect`]s.
//!
//! Both dialects lowercase the heading text, apply Unicode NFC normalization, and
//! keep only letters, numbers, combining marks, connector punctuation (`_`),
//! hyphens, and whitespace. They differ in how separators are rendered:
//!
//! - `gfm` mirrors GitHub: every space becomes one `-` and nothing is trimmed or
//!   collapsed, so `"a - b"` slugs to `a---b`.
//! - `toc` mirrors table-of-contents generators: runs of whitespace and hyphens
//!   collapse into a single `-` and leading/trailing separators are dropped, so
//!   `"a - b"` slugs to `a-b`.

use std::collections::HashMap;

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::config::{DuplicateHeadingSlugs, SluggerDialect};

/// Stateful per-document slugger for automatic heading IDs.
///
/// By default repeated slugs gain `-1`, `-2`, … suffixes in document order. A suffix that
/// would collide with an already issued slug is skipped, so `foo`, `foo-1`, `foo`
/// yields `foo`, `foo-1`, `foo-2`.
#[derive(Debug, Clone)]
pub struct Slugger {
    dialect: SluggerDialect,
    duplicates: DuplicateHeadingSlugs,
    /// Issued slug → number of suffixes already derived from it.
    issued: HashMap<String, usize>,
}

impl Slugger {
    /// Creates an empty slugger for one document.
    pub fn new(dialect: SluggerDialect) -> Self {
        Self::with_policy(dialect, DuplicateHeadingSlugs::default())
    }

    pub(super) fn with_policy(dialect: SluggerDialect, duplicates: DuplicateHeadingSlugs) -> Self {
        Self {
            dialect,
            duplicates,
            issued: HashMap::new(),
        }
    }

    /// Returns the next automatic slug for `heading_text`.
    pub fn slug(&mut self, heading_text: &str) -> String {
        let base = slugify(heading_text, self.dialect);
        if self.duplicates == DuplicateHeadingSlugs::Error || base.is_empty() {
            return base;
        }
        let mut candidate = base.clone();
        while self.issued.contains_key(&candidate) {
            let count = self.issued.entry(base.clone()).or_default();
            *count += 1;
            candidate = format!("{base}-{count}");
        }
        self.issued.insert(candidate.clone(), 0);
        candidate
    }
}

/// Slugs `heading_text` under `dialect` without duplicate suffixing.
pub fn slugify(heading_text: &str, dialect: SluggerDialect) -> String {
    let mut out = String::with_capacity(heading_text.len());
    if heading_text.is_ascii() {
        match dialect {
            SluggerDialect::Gfm => {
                for byte in heading_text.bytes() {
                    if byte == b' ' {
                        out.push('-');
                    } else if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
                        out.push(byte.to_ascii_lowercase() as char);
                    }
                }
            }
            SluggerDialect::Toc => {
                let mut pending_dash = false;
                for byte in heading_text.bytes() {
                    if byte == b'-' || byte.is_ascii_whitespace() || byte == 0x0B {
                        if !out.is_empty() {
                            pending_dash = true;
                        }
                    } else if byte.is_ascii_alphanumeric() || byte == b'_' {
                        if pending_dash {
                            out.push('-');
                            pending_dash = false;
                        }
                        out.push(byte.to_ascii_lowercase() as char);
                    }
                }
            }
        }
        return out;
    }

    let lowered = heading_text.to_lowercase();
    match dialect {
        SluggerDialect::Gfm => {
            for ch in lowered.nfc() {
                if ch == ' ' {
                    out.push('-');
                } else if is_slug_char(ch) {
                    out.push(ch);
                }
            }
        }
        SluggerDialect::Toc => {
            let mut pending_dash = false;
            for ch in lowered.nfc() {
                if ch == '-' || ch.is_whitespace() {
                    if !out.is_empty() {
                        pending_dash = true;
                    }
                } else if is_slug_char(ch) {
                    if pending_dash {
                        out.push('-');
                        pending_dash = false;
                    }
                    out.push(ch);
                }
            }
        }
    }
    out
}

/// Letters, numbers, combining marks, connector punctuation, and the hyphen.
fn is_slug_char(ch: char) -> bool {
    ch.is_alphanumeric() || is_combining_mark(ch) || ch == '-' || is_connector_punctuation(ch)
}

/// Unicode general category `Pc` (connector punctuation).
fn is_connector_punctuation(ch: char) -> bool {
    matches!(
        ch,
        '_' | '\u{203F}' | '\u{2040}' | '\u{2054}' | '\u{FE33}' | '\u{FE34}' | '\u{FE4D}'
            ..='\u{FE4F}' | '\u{FF3F}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slugs(dialect: SluggerDialect, headings: &[&str]) -> Vec<String> {
        let mut slugger = Slugger::new(dialect);
        headings.iter().map(|text| slugger.slug(text)).collect()
    }

    #[test]
    fn gfm_keeps_every_separator_and_toc_collapses_them() {
        let cases = [
            ("Hello, World!", "hello-world", "hello-world"),
            ("a - b", "a---b", "a-b"),
            ("  Padded  title ", "--padded--title-", "padded-title"),
            (
                "snake_case & kebab-case",
                "snake_case--kebab-case",
                "snake_case-kebab-case",
            ),
            ("Version 2.0 (beta)", "version-20-beta", "version-20-beta"),
            ("Tab\tseparated", "tabseparated", "tab-separated"),
            ("🚀 Launch", "-launch", "launch"),
            ("!!!", "", ""),
        ];
        for (heading, gfm, toc) in cases {
            assert_eq!(
                slugify(heading, SluggerDialect::Gfm),
                gfm,
                "gfm `{heading}`"
            );
            assert_eq!(
                slugify(heading, SluggerDialect::Toc),
                toc,
                "toc `{heading}`"
            );
        }
    }

    #[test]
    fn slugs_are_nfc_normalized_and_keep_unicode_letters() {
        let composed = "Caf\u{e9} Stra\u{df}e";
        let decomposed = "Cafe\u{301} Stra\u{df}e";
        for dialect in [SluggerDialect::Gfm, SluggerDialect::Toc] {
            assert_eq!(slugify(composed, dialect), "caf\u{e9}-stra\u{df}e");
            assert_eq!(slugify(decomposed, dialect), slugify(composed, dialect));
        }
        assert_eq!(
            slugify("日本語 見出し", SluggerDialect::Gfm),
            "日本語-見出し"
        );
        // Combining marks without a precomposed form survive (Devanagari virama), and
        // context-sensitive casing such as Greek Final_Sigma matches `str::to_lowercase`.
        assert_eq!(slugify("हिन्दी", SluggerDialect::Gfm), "हिन्दी");
        assert_eq!(slugify("ΌΔΟΣ", SluggerDialect::Gfm), "όδος");
        assert_eq!(slugify("ΌΔΟΣ", SluggerDialect::Toc), "όδος");

        // Every ASCII byte (including vertical tab `\x0B`) matches the Unicode path.
        for byte in 0u8..=127 {
            let ch = byte as char;
            let sample = format!("a{ch}b");
            let unicode_ref = |dialect| {
                let kept: String = sample
                    .to_lowercase()
                    .nfc()
                    .filter(|&c| is_slug_char(c) || c.is_whitespace())
                    .collect();
                match dialect {
                    SluggerDialect::Gfm => kept
                        .chars()
                        .filter(|&c| c == ' ' || !c.is_whitespace())
                        .map(|c| if c == ' ' { '-' } else { c })
                        .collect(),
                    SluggerDialect::Toc => kept
                        .split(|c: char| c == '-' || c.is_whitespace())
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join("-"),
                }
            };
            for dialect in [SluggerDialect::Gfm, SluggerDialect::Toc] {
                assert_eq!(
                    slugify(&sample, dialect),
                    unicode_ref(dialect),
                    "byte {byte:#x}"
                );
            }
        }
    }

    #[test]
    fn duplicates_gain_numeric_suffixes_in_document_order() {
        assert_eq!(
            slugs(SluggerDialect::Gfm, &["Setup", "Setup", "Usage", "Setup"]),
            ["setup", "setup-1", "usage", "setup-2"]
        );
        assert_eq!(
            slugs(SluggerDialect::Toc, &["Set up", "Set - up"]),
            ["set-up", "set-up-1"]
        );
    }

    #[test]
    fn suffixes_never_collide_with_an_explicit_heading() {
        assert_eq!(
            slugs(SluggerDialect::Gfm, &["Foo", "Foo 1", "Foo", "Foo"]),
            ["foo", "foo-1", "foo-2", "foo-3"]
        );
        assert_eq!(
            slugs(SluggerDialect::Gfm, &["Foo", "Foo", "Foo 1"]),
            ["foo", "foo-1", "foo-1-1"]
        );
    }
}
