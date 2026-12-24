//! Collect-all YAML 1.2 frontmatter extraction.
//!
//! Delimiter detection decides where the body starts independently of whether the
//! YAML parses, so broken frontmatter never suppresses body checks. Every offset
//! and line is expressed in the original document, not in the YAML slice.

use std::num::NonZeroUsize;
use std::ops::Range;

use saphyr::{AnnotatedMapping, LoadableYamlNode, MarkedYaml, Scalar, YamlData};

use super::line_index::LineIndex;
use super::wikilinks::{self, Wikilink};
use crate::config::FrontmatterType;

/// Outcome of looking for a leading `---` frontmatter block.
#[derive(Debug, Clone, PartialEq)]
pub enum FrontmatterState {
    /// The document does not open with a `---` line.
    Absent,
    /// The block is a YAML mapping (an empty block parses as an empty mapping).
    Parsed {
        /// Top-level entries in source order.
        entries: Vec<FrontmatterEntry>,
        /// Wikilinks written inside top-level string and list values.
        wikilinks: Vec<FrontmatterWikilink>,
        /// Byte range of the YAML text between the delimiter lines.
        yaml: Range<usize>,
        /// Byte range of every key and scalar value as written, in no fixed order.
        scalars: Vec<Range<usize>>,
        /// Byte offset of the first body byte, after the closing delimiter line.
        body_start_offset: usize,
        /// 1-based line of `body_start_offset`.
        body_start_line: NonZeroUsize,
    },
    /// The block is unclosed, is not valid YAML, or is not a string-keyed mapping.
    Invalid {
        /// Human-readable defect description.
        message: String,
        /// 1-based document line of the defect.
        line: NonZeroUsize,
        /// Byte range of the text between the delimiter lines; `None` when the block is
        /// never closed, because all text after the opening line is then body.
        yaml: Option<Range<usize>>,
        /// Byte offset where body parsing resumes: after the closing delimiter
        /// line, or after the opening line when the block is never closed.
        body_start_offset: usize,
    },
}

impl FrontmatterState {
    /// Byte offset of the first body byte (`0` when frontmatter is absent).
    pub const fn body_start_offset(&self) -> usize {
        match self {
            Self::Absent => 0,
            Self::Parsed {
                body_start_offset, ..
            }
            | Self::Invalid {
                body_start_offset, ..
            } => *body_start_offset,
        }
    }

    /// Top-level entries; empty unless the block parsed.
    pub fn entries(&self) -> &[FrontmatterEntry] {
        match self {
            Self::Parsed { entries, .. } => entries,
            Self::Absent | Self::Invalid { .. } => &[],
        }
    }

    /// Frontmatter wikilinks; empty unless the block parsed.
    pub fn wikilinks(&self) -> &[FrontmatterWikilink] {
        match self {
            Self::Parsed { wikilinks, .. } => wikilinks,
            Self::Absent | Self::Invalid { .. } => &[],
        }
    }

    /// Byte range of the text between the delimiter lines of a closed block, whether or
    /// not it parses.
    pub fn yaml(&self) -> Option<Range<usize>> {
        match self {
            Self::Absent => None,
            Self::Parsed { yaml, .. } => Some(yaml.clone()),
            Self::Invalid { yaml, .. } => yaml.clone(),
        }
    }

    /// `span` cut off where the key or value it starts in ends: `[https://a.io,b]` holds two
    /// values, while the comma in `"https://a.io?q=1,2"` belongs to one. A span in a comment
    /// stays whole. `None` unless the block parsed, because its values are then unknown.
    pub fn within_scalar(&self, span: Range<usize>) -> Option<Range<usize>> {
        let Self::Parsed { scalars, .. } = self else {
            return None;
        };
        let around = scalars.iter().filter(|scalar| scalar.contains(&span.start));
        let end = around.map(|scalar| scalar.end).fold(span.end, usize::min);
        Some(span.start..end)
    }

    /// Top-level entry named `key`, if the block parsed and declares it.
    pub fn get(&self, key: &str) -> Option<&FrontmatterEntry> {
        self.entries().iter().find(|entry| entry.key == key)
    }
}

/// One `key: value` pair of a frontmatter mapping.
#[derive(Debug, Clone, PartialEq)]
pub struct FrontmatterEntry {
    /// Mapping key.
    pub key: String,
    /// Parsed value.
    pub value: FrontmatterValue,
    /// 1-based document line of the key.
    pub line: NonZeroUsize,
}

/// One element of a frontmatter list.
#[derive(Debug, Clone, PartialEq)]
pub struct FrontmatterItem {
    /// Parsed value.
    pub value: FrontmatterValue,
    /// 1-based document line where the element starts.
    pub line: NonZeroUsize,
}

/// YAML 1.2 core-schema value.
///
/// Dates stay strings (YAML 1.2 has no date type); use
/// [`FrontmatterValue::matches_type`] with [`FrontmatterType::Date`] to check them.
#[derive(Debug, Clone, PartialEq)]
pub enum FrontmatterValue {
    /// `null`, `~`, or an empty value.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// Integer scalar.
    Int(i64),
    /// Floating-point scalar.
    Float(f64),
    /// String scalar in any quoting or block style.
    String(String),
    /// Sequence.
    List(Vec<FrontmatterItem>),
    /// Nested mapping with string keys.
    Map(Vec<FrontmatterEntry>),
}

impl FrontmatterValue {
    /// `true` when this value satisfies the schema type `expected`.
    ///
    /// `Number` accepts integers and floats; `Date` accepts only strings holding a
    /// calendar-real `YYYY-MM-DD` date; `Null` satisfies no type.
    pub fn matches_type(&self, expected: FrontmatterType) -> bool {
        match expected {
            FrontmatterType::String => matches!(self, Self::String(_)),
            FrontmatterType::Int => matches!(self, Self::Int(_)),
            FrontmatterType::Float => matches!(self, Self::Float(_)),
            FrontmatterType::Number => matches!(self, Self::Int(_) | Self::Float(_)),
            FrontmatterType::Bool => matches!(self, Self::Bool(_)),
            FrontmatterType::List => matches!(self, Self::List(_)),
            FrontmatterType::Map => matches!(self, Self::Map(_)),
            FrontmatterType::Date => matches!(self, Self::String(text) if is_calendar_date(text)),
        }
    }
}

/// `true` for an ISO-8601 `YYYY-MM-DD` date that exists on the proleptic Gregorian calendar.
pub fn is_calendar_date(text: &str) -> bool {
    let &[y1, y2, y3, y4, b'-', m1, m2, b'-', d1, d2] = text.as_bytes() else {
        return false;
    };
    let number = |digits: &[u8]| {
        digits.iter().try_fold(0_u32, |acc, digit| {
            digit
                .is_ascii_digit()
                .then(|| acc * 10 + u32::from(digit - b'0'))
        })
    };
    let (Some(year), Some(month), Some(day)) = (
        number(&[y1, y2, y3, y4]),
        number(&[m1, m2]),
        number(&[d1, d2]),
    ) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days_in_month).contains(&day)
}

/// Where a frontmatter wikilink's span points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpanProvenance {
    /// The span covers the literal `[[…]]` text in the source.
    Exact,
    /// Decoding or alias expansion prevents reliable literal alignment.
    /// The span covers the scalar or alias token that produced the link.
    EnclosingValue,
}

/// Wikilink written inside a top-level frontmatter string or list value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontmatterWikilink {
    /// Top-level key whose value holds the link.
    pub key: String,
    /// Parsed link, positioned in the original document.
    pub link: Wikilink,
    /// Whether `link.span` is the literal link text or its enclosing value.
    pub provenance: SpanProvenance,
}

/// Length of a leading UTF-8 byte-order mark, which precedes the opening delimiter.
pub(super) fn bom_len(source: &str) -> usize {
    if source.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    }
}

/// Extracts the leading frontmatter block of `source`.
pub(super) fn parse(source: &str, index: &LineIndex) -> FrontmatterState {
    let Some(block) = locate(source) else {
        return FrontmatterState::Absent;
    };
    let body_start_offset = block.body_start;
    let invalid = |defect: Defect| FrontmatterState::Invalid {
        message: defect.message,
        line: index.line(defect.offset),
        yaml: block.closed.then(|| block.yaml.clone()),
        body_start_offset,
    };
    if !block.closed {
        return invalid(Defect::new(
            "frontmatter opened by `---` is never closed by a `---` line",
            bom_len(source),
        ));
    }
    let mut mapper = Mapper::new(source, index, block.yaml.clone());
    match mapper.document() {
        Ok(entries) => FrontmatterState::Parsed {
            entries,
            wikilinks: mapper.wikilinks,
            yaml: block.yaml.clone(),
            scalars: mapper.scalars,
            body_start_offset,
            body_start_line: index.line(body_start_offset),
        },
        Err(defect) => invalid(defect),
    }
}

/// Delimiter-level view of a frontmatter block, independent of YAML validity.
#[derive(Debug, PartialEq, Eq)]
struct Block {
    /// YAML text between the delimiter lines (empty when unclosed).
    yaml: Range<usize>,
    /// First body byte: after the closing line, or after the opening line when unclosed.
    body_start: usize,
    /// `false` when no closing `---` line follows the opening one.
    closed: bool,
}

/// Finds the block opened by a `---` line at the very start of `source`.
fn locate(source: &str) -> Option<Block> {
    let start = bom_len(source);
    let (opener, yaml_start) = line_at(source, start);
    let opener_terminated = yaml_start > start + opener.len();
    if !is_delimiter(opener) || !opener_terminated {
        return None;
    }
    let mut cursor = yaml_start;
    while cursor < source.len() {
        let (line, next) = line_at(source, cursor);
        if is_delimiter(line) {
            return Some(Block {
                yaml: yaml_start..cursor,
                body_start: next,
                closed: true,
            });
        }
        cursor = next;
    }
    Some(Block {
        yaml: yaml_start..yaml_start,
        body_start: yaml_start,
        closed: false,
    })
}

/// Line content starting at `from` (without its terminator) and the next line's start.
fn line_at(source: &str, from: usize) -> (&str, usize) {
    let rest = &source[from..];
    match rest.find(['\n', '\r']) {
        Some(end) => {
            let terminator = if rest[end..].starts_with("\r\n") {
                2
            } else {
                1
            };
            (&rest[..end], from + end + terminator)
        }
        None => (rest, source.len()),
    }
}

fn is_delimiter(line: &str) -> bool {
    line.trim_end_matches([' ', '\t']) == "---"
}

/// Defect that makes the block [`FrontmatterState::Invalid`], located by document byte offset.
#[derive(Debug)]
struct Defect {
    message: String,
    offset: usize,
}

impl Defect {
    fn new(message: impl Into<String>, offset: usize) -> Self {
        Self {
            message: message.into(),
            offset,
        }
    }
}

/// Wikilink collection scope for one top-level value.
#[derive(Debug, Clone)]
struct LinkScan<'k> {
    key: &'k str,
    /// `*alias` token through which the current value was reached, if any. Nodes
    /// under an alias keep the spans of their anchor definition, so their links
    /// are attributed to the alias token instead of being reported twice there.
    alias: Option<Range<usize>>,
}

/// Maps a marked YAML tree into frontmatter values with document coordinates.
struct Mapper<'a> {
    source: &'a str,
    index: &'a LineIndex,
    /// Document byte range of the YAML text.
    yaml: Range<usize>,
    /// Byte offset of every scalar value in the YAML text; `None` when it is
    /// ASCII and character indices equal byte offsets.
    char_starts: Option<Vec<usize>>,
    wikilinks: Vec<FrontmatterWikilink>,
    /// Document byte range of every key and scalar value read so far.
    scalars: Vec<Range<usize>>,
}

impl<'a> Mapper<'a> {
    fn new(source: &'a str, index: &'a LineIndex, yaml: Range<usize>) -> Self {
        let text = &source[yaml.clone()];
        let char_starts =
            (!text.is_ascii()).then(|| text.char_indices().map(|(start, _)| start).collect());
        Self {
            source,
            index,
            yaml,
            char_starts,
            wikilinks: Vec::new(),
            scalars: Vec::new(),
        }
    }

    /// Document byte offset of the YAML parser's character index `char_index`.
    fn offset(&self, char_index: usize) -> usize {
        let relative = match &self.char_starts {
            Some(starts) => starts.get(char_index).copied(),
            None => Some(char_index),
        };
        self.yaml.start + relative.map_or(self.yaml.len(), |rel| rel.min(self.yaml.len()))
    }

    /// Document byte range of `node` as written, including quotes or block header.
    fn range(&self, node: &MarkedYaml<'_>) -> Range<usize> {
        let start = self.offset(node.span.start.index());
        start..self.offset(node.span.end.index()).max(start)
    }

    fn document(&mut self) -> Result<Vec<FrontmatterEntry>, Defect> {
        let documents =
            MarkedYaml::load_from_str(&self.source[self.yaml.clone()]).map_err(|error| {
                Defect::new(
                    format!("invalid YAML: {}", error.info()),
                    self.offset(error.marker().index()),
                )
            })?;
        match documents.as_slice() {
            [] => Ok(Vec::new()),
            [root] => match untagged(root) {
                YamlData::Mapping(map) => self.mapping(map, true),
                _ => Err(Defect::new(
                    "frontmatter must be a YAML mapping of keys to values",
                    self.range(root).start,
                )),
            },
            [_, second, ..] => Err(Defect::new(
                "frontmatter must hold a single YAML document",
                self.range(second).start,
            )),
        }
    }

    fn mapping(
        &mut self,
        map: &AnnotatedMapping<'_, MarkedYaml<'_>>,
        top_level: bool,
    ) -> Result<Vec<FrontmatterEntry>, Defect> {
        let mut entries = Vec::with_capacity(map.len());
        for (key_node, value_node) in map {
            let key_range = self.range(key_node);
            let key_start = key_range.start;
            self.scalars.push(key_range);
            let YamlData::Value(Scalar::String(key)) = &key_node.data else {
                return Err(Defect::new("frontmatter keys must be strings", key_start));
            };
            let scan = top_level.then_some(LinkScan { key, alias: None });
            entries.push(FrontmatterEntry {
                key: key.to_string(),
                value: self.value(value_node, scan)?,
                line: self.index.line(key_start),
            });
        }
        Ok(entries)
    }

    fn value(
        &mut self,
        node: &MarkedYaml<'_>,
        scan: Option<LinkScan<'_>>,
    ) -> Result<FrontmatterValue, Defect> {
        let range = self.range(node);
        let is_alias = self.source.as_bytes().get(range.start) == Some(&b'*');
        let scan = scan.map(|scan| LinkScan {
            alias: scan.alias.or_else(|| is_alias.then(|| range.clone())),
            ..scan
        });
        if matches!(untagged(node), YamlData::Value(_)) {
            self.scalars.push(range.clone());
        }
        Ok(match untagged(node) {
            YamlData::Value(Scalar::Null) => FrontmatterValue::Null,
            YamlData::Value(Scalar::Boolean(value)) => FrontmatterValue::Bool(*value),
            YamlData::Value(Scalar::Integer(value)) => FrontmatterValue::Int(*value),
            YamlData::Value(Scalar::FloatingPoint(value)) => {
                FrontmatterValue::Float(value.into_inner())
            }
            YamlData::Value(Scalar::String(text)) => {
                if let Some(scan) = &scan {
                    self.collect_wikilinks(text, &range, scan);
                }
                FrontmatterValue::String(text.to_string())
            }
            YamlData::Sequence(items) => {
                let mut list = Vec::with_capacity(items.len());
                for item in items {
                    list.push(FrontmatterItem {
                        value: self.value(item, scan.clone())?,
                        line: self.index.line(self.range(item).start),
                    });
                }
                FrontmatterValue::List(list)
            }
            YamlData::Mapping(map) => FrontmatterValue::Map(self.mapping(map, false)?),
            YamlData::Representation(..)
            | YamlData::Tagged(..)
            | YamlData::Alias(_)
            | YamlData::BadValue => {
                return Err(Defect::new(
                    "frontmatter holds a YAML value that cannot be resolved",
                    range.start,
                ));
            }
        })
    }

    /// Records the wikilinks of one decoded string scalar written at `range`.
    ///
    /// Map opening brackets in source order, including escaped ones. YAML
    /// decoding can change which openers are active without changing the
    /// number of links. If it introduces brackets or changes a link's spelling,
    /// the enclosing scalar is the reliable source location.
    fn collect_wikilinks(&mut self, decoded: &str, range: &Range<usize>, scan: &LinkScan<'_>) {
        let raw = &self.source[range.clone()];
        let aligned =
            scan.alias.is_none() && raw.matches('[').count() == decoded.matches('[').count();
        let mut brackets = decoded.match_indices('[').zip(raw.match_indices('['));
        for link in wikilinks::scan(decoded) {
            let spelling = &decoded[link.range.clone()];
            let prefix = usize::from(spelling.starts_with('!'));
            let exact = brackets
                .find(|((at, _), _)| *at == link.range.start + prefix)
                .filter(|_| aligned)
                .and_then(|(_, (at, _))| at.checked_sub(prefix))
                .filter(|&start| {
                    raw.get(start..)
                        .is_some_and(|rest| rest.starts_with(spelling))
                })
                .map(|start| range.start + start..range.start + start + spelling.len());
            let (bytes, provenance) = match exact {
                Some(bytes) => (bytes, SpanProvenance::Exact),
                None => (
                    scan.alias.clone().unwrap_or_else(|| range.clone()),
                    SpanProvenance::EnclosingValue,
                ),
            };
            self.wikilinks.push(FrontmatterWikilink {
                key: scan.key.to_owned(),
                link: link.into_wikilink(self.index.span(self.source, bytes)),
                provenance,
            });
        }
    }
}

/// Node data with user-defined tags (`!tag value`) looked through.
fn untagged<'n, 'input>(node: &'n MarkedYaml<'input>) -> &'n YamlData<'input, MarkedYaml<'input>> {
    let mut data = &node.data;
    while let YamlData::Tagged(_, inner) = data {
        data = &inner.data;
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_doc(source: &str) -> FrontmatterState {
        parse(source, &LineIndex::new(source))
    }

    fn line(n: usize) -> NonZeroUsize {
        NonZeroUsize::new(n).expect("1-based line")
    }

    fn string(text: &str) -> FrontmatterValue {
        FrontmatterValue::String(text.to_owned())
    }

    /// `(key, line, value)` for every top-level entry.
    fn entries(state: &FrontmatterState) -> Vec<(&str, usize, &FrontmatterValue)> {
        assert!(
            matches!(state, FrontmatterState::Parsed { .. }),
            "expected parsed frontmatter, got {state:?}"
        );
        state
            .entries()
            .iter()
            .map(|entry| (entry.key.as_str(), entry.line.get(), &entry.value))
            .collect()
    }

    fn invalid(state: &FrontmatterState) -> (&str, usize, usize) {
        match state {
            FrontmatterState::Invalid {
                message,
                line,
                body_start_offset,
                ..
            } => (message.as_str(), line.get(), *body_start_offset),
            other => panic!("expected invalid frontmatter, got {other:?}"),
        }
    }

    #[test]
    fn documents_without_a_leading_delimiter_line_have_no_frontmatter() {
        for source in [
            "",
            "# Title\n\n---\nkey: value\n---\n",
            "\n---\nkey: value\n---\n",
            "----\nkey: value\n----\n",
            "--- title\nkey: value\n---\n",
            "---",
        ] {
            let state = parse_doc(source);
            assert_eq!(state, FrontmatterState::Absent, "`{source}`");
            assert_eq!(state.body_start_offset(), 0);
        }
    }

    #[test]
    fn yaml_core_schema_types_map_to_values_with_key_lines() {
        let source = "---\n\
            title: Plain text\n\
            quoted: \"123\"\n\
            count: 42\n\
            octal: 0o14\n\
            hex: 0x1F\n\
            ratio: 1.5\n\
            exp: 1e3\n\
            draft: true\n\
            yaml11_bool: yes\n\
            nothing: ~\n\
            empty:\n\
            created: 2024-02-29\n\
            tagged: !custom value\n\
            ---\n";
        assert_eq!(
            entries(&parse_doc(source)),
            [
                ("title", 2, &string("Plain text")),
                ("quoted", 3, &string("123")),
                ("count", 4, &FrontmatterValue::Int(42)),
                ("octal", 5, &FrontmatterValue::Int(12)),
                ("hex", 6, &FrontmatterValue::Int(31)),
                ("ratio", 7, &FrontmatterValue::Float(1.5)),
                ("exp", 8, &FrontmatterValue::Float(1000.0)),
                ("draft", 9, &FrontmatterValue::Bool(true)),
                ("yaml11_bool", 10, &string("yes")),
                ("nothing", 11, &FrontmatterValue::Null),
                ("empty", 12, &FrontmatterValue::Null),
                ("created", 13, &string("2024-02-29")),
                ("tagged", 14, &string("value")),
            ]
        );
    }

    #[test]
    fn lists_and_maps_keep_per_node_lines() {
        let source = "---\ntags:\n  - alpha\n  - 2\nflow: [a, b]\nmeta:\n  owner: docs\n  nested:\n    deep: true\n---\n";
        let state = parse_doc(source);
        let item = |value: FrontmatterValue, at: usize| FrontmatterItem {
            value,
            line: line(at),
        };
        let entry = |key: &str, value: FrontmatterValue, at: usize| FrontmatterEntry {
            key: key.to_owned(),
            value,
            line: line(at),
        };
        assert_eq!(
            entries(&state),
            [
                (
                    "tags",
                    2,
                    &FrontmatterValue::List(vec![
                        item(string("alpha"), 3),
                        item(FrontmatterValue::Int(2), 4)
                    ])
                ),
                (
                    "flow",
                    5,
                    &FrontmatterValue::List(vec![item(string("a"), 5), item(string("b"), 5)])
                ),
                (
                    "meta",
                    6,
                    &FrontmatterValue::Map(vec![
                        entry("owner", string("docs"), 7),
                        entry(
                            "nested",
                            FrontmatterValue::Map(vec![entry(
                                "deep",
                                FrontmatterValue::Bool(true),
                                9
                            )]),
                            8
                        ),
                    ])
                ),
            ]
        );
        assert_eq!(state.get("flow").map(|entry| entry.line), Some(line(5)));
        assert_eq!(state.get("missing"), None);
    }

    #[test]
    fn body_boundary_follows_the_closing_delimiter_in_every_line_ending() {
        // (source, body_start_offset, body_start_line)
        let cases = [
            ("---\na: 1\n---\nbody\n", 13, 4),
            ("---\r\na: 1\r\n---\r\nbody\r\n", 16, 4),
            ("---  \na: 1\n--- \t\nbody", 17, 4),
            ("---\n---\nbody", 8, 3),
            ("---\n# only a comment\n---\n", 25, 4),
            ("---\na: 1\n---", 12, 3),
            ("\u{feff}---\na: 1\n---\nbody", 16, 4),
        ];
        for (source, offset, body_line) in cases {
            match parse_doc(source) {
                FrontmatterState::Parsed {
                    body_start_offset,
                    body_start_line,
                    ..
                } => assert_eq!(
                    (body_start_offset, body_start_line.get()),
                    (offset, body_line),
                    "`{source}`"
                ),
                other => panic!("`{source}` should parse, got {other:?}"),
            }
        }
        assert_eq!(entries(&parse_doc("---\n---\nbody")), []);
        assert_eq!(entries(&parse_doc("---\n# only a comment\n---\n")), []);
    }

    #[test]
    fn broken_frontmatter_reports_its_line_and_still_yields_the_body_start() {
        // (source, message fragment, defect line, body_start_offset)
        let cases = [
            (
                "---\nok: 1\nbad: [1, 2\nnext: 3\n---\nbody\n",
                "invalid YAML",
                4,
                33,
            ),
            (
                "---\nü: \"é\"\nbad: \"open\n---\nbody\n",
                "invalid YAML",
                3,
                28,
            ),
            (
                "---\na: 1\nb: 2\na: 3\n---\nbody\n",
                "duplicated key",
                4,
                23,
            ),
            (
                "---\n- a\n- b\n---\nbody\n",
                "must be a YAML mapping",
                2,
                16,
            ),
            (
                "---\njust text\n---\nbody\n",
                "must be a YAML mapping",
                2,
                18,
            ),
            (
                "---\nok: 1\n2: two\n---\nbody\n",
                "keys must be strings",
                3,
                21,
            ),
            (
                "---\nok: 1\n? [a]\n: b\n---\nbody\n",
                "keys must be strings",
                3,
                24,
            ),
            (
                "---\nmeta:\n  true: x\n---\nbody\n",
                "keys must be strings",
                3,
                24,
            ),
            ("---\na: *missing\n---\nbody\n", "invalid YAML", 2, 20),
        ];
        for (source, fragment, defect_line, body_start) in cases {
            let state = parse_doc(source);
            let (message, at, offset) = invalid(&state);
            assert!(message.contains(fragment), "`{source}`: `{message}`");
            assert_eq!(
                (at, offset),
                (defect_line, body_start),
                "`{source}`: `{message}`"
            );
            assert_eq!(&source[offset..], "body\n", "`{source}`");
            assert_eq!(state.entries(), []);
            assert_eq!(state.wikilinks(), []);
        }
    }

    #[test]
    fn unclosed_frontmatter_recovers_the_body_after_the_opening_line() {
        for (source, body_start) in [
            ("---\ntitle: x\n\n# Heading\n", 4),
            ("---\r\ntitle: x\r\n", 5),
            ("\u{feff}---\ntitle: x\n", 7),
            ("---\n", 4),
        ] {
            let state = parse_doc(source);
            let (message, at, offset) = invalid(&state);
            assert!(message.contains("never closed"), "`{message}`");
            assert_eq!((at, offset), (1, body_start), "`{source}`");
        }
    }

    #[test]
    fn date_type_requires_a_calendar_real_iso_date() {
        for real in [
            "2024-02-29",
            "2000-02-29",
            "2025-02-28",
            "2025-12-31",
            "0001-01-01",
        ] {
            assert!(is_calendar_date(real), "{real}");
            assert!(string(real).matches_type(FrontmatterType::Date), "{real}");
        }
        for unreal in [
            "2025-02-29",
            "1900-02-29",
            "2024-02-30",
            "2024-04-31",
            "2024-13-01",
            "2024-00-10",
            "2024-01-00",
            "2024-1-01",
            "24-01-01",
            "2024/01/01",
            "2024-01-01T00:00:00",
            " 2024-01-01",
            "2024-0१-01",
            "",
        ] {
            assert!(!is_calendar_date(unreal), "{unreal}");
            assert!(
                !string(unreal).matches_type(FrontmatterType::Date),
                "{unreal}"
            );
        }
        assert!(!FrontmatterValue::Int(20_240_229).matches_type(FrontmatterType::Date));
    }

    #[test]
    fn type_query_matches_each_value_to_its_schema_types() {
        use FrontmatterType as T;
        let cases: [(FrontmatterValue, &[T]); 7] = [
            (string("text"), &[T::String]),
            (FrontmatterValue::Int(1), &[T::Int, T::Number]),
            (FrontmatterValue::Float(1.5), &[T::Float, T::Number]),
            (FrontmatterValue::Bool(false), &[T::Bool]),
            (FrontmatterValue::List(Vec::new()), &[T::List]),
            (FrontmatterValue::Map(Vec::new()), &[T::Map]),
            (FrontmatterValue::Null, &[]),
        ];
        for (value, accepted) in cases {
            for spec in T::VARIANTS {
                assert_eq!(
                    value.matches_type(spec.value),
                    accepted.contains(&spec.value),
                    "{value:?} vs {}",
                    spec.name
                );
            }
        }
    }

    /// `(key, covered source text, line, col, provenance)` for every frontmatter wikilink.
    fn links<'a>(
        source: &'a str,
        state: &'a FrontmatterState,
    ) -> Vec<(&'a str, &'a str, usize, usize, SpanProvenance)> {
        assert!(
            matches!(state, FrontmatterState::Parsed { .. }),
            "{state:?}"
        );
        state
            .wikilinks()
            .iter()
            .map(|found| {
                let span = &found.link.span;
                (
                    found.key.as_str(),
                    span.slice(source),
                    span.line.get(),
                    span.col.get(),
                    found.provenance,
                )
            })
            .collect()
    }

    #[test]
    fn wikilinks_in_string_and_list_values_keep_exact_source_spans() {
        let source = "---\n\
            dq: \"Çà [[Düble#H|alias]] and ![[Embed.png]]\"\n\
            sq: 'it''s [[Single]]'\n\
            plain: see [[Plain]] ok\n\
            escaped: \"tab\\t\\u00e9 [[After Escape]]\"\n\
            block: |\n  \
              first line\n  \
              indented [[Block]]\n\
            related:\n  \
              - \"[[One]]\"\n  \
              - text [[Two#^blk]]\n\
            flow: [\"[[Three]]\", 'x']\n\
            ---\n[[Body]]\n";
        let state = parse_doc(source);
        let exact = SpanProvenance::Exact;
        assert_eq!(
            links(source, &state),
            [
                ("dq", "[[Düble#H|alias]]", 2, 9, exact),
                ("dq", "![[Embed.png]]", 2, 31, exact),
                ("sq", "[[Single]]", 3, 12, exact),
                ("plain", "[[Plain]]", 4, 12, exact),
                ("escaped", "[[After Escape]]", 5, 23, exact),
                ("block", "[[Block]]", 8, 12, exact),
                ("related", "[[One]]", 10, 6, exact),
                ("related", "[[Two#^blk]]", 11, 10, exact),
                ("flow", "[[Three]]", 12, 9, exact),
            ]
        );
        let first = &state.wikilinks()[0].link;
        assert_eq!(first.target, "Düble");
        assert_eq!(first.alias.as_deref(), Some("alias"));
        assert!(state.wikilinks()[1].link.embed);
    }

    #[test]
    fn decoded_only_wikilinks_fall_back_to_their_enclosing_value() {
        let source = "---\n\
            anchor: &a \"[[Shared]]\"\n\
            alias: *a\n\
            list: &l\n  \
              - \"[[Item]]\"\n\
            list_alias: *l\n\
            escape: \"[[Caf\\u00e9]]\"\n\
            folded: >-\n  \
              [[Split\n  \
              Target]]\n\
            mixed: \"[[A\\x42]] then [[Literal]]\"\n\
            ---\n";
        let state = parse_doc(source);
        let (exact, enclosing) = (SpanProvenance::Exact, SpanProvenance::EnclosingValue);
        assert_eq!(
            links(source, &state),
            [
                ("anchor", "[[Shared]]", 2, 13, exact),
                ("alias", "*a", 3, 8, enclosing),
                ("list", "[[Item]]", 5, 6, exact),
                ("list_alias", "*l", 6, 13, enclosing),
                ("escape", "\"[[Caf\\u00e9]]\"", 7, 9, enclosing),
                ("folded", ">-\n  [[Split\n  Target]]\n", 8, 9, enclosing),
                ("mixed", "\"[[A\\x42]] then [[Literal]]\"", 11, 8, enclosing),
                ("mixed", "[[Literal]]", 11, 24, exact),
            ]
        );
        let targets: Vec<_> = state
            .wikilinks()
            .iter()
            .map(|found| found.link.target.as_str())
            .collect();
        assert_eq!(
            targets,
            [
                "Shared",
                "Shared",
                "Item",
                "Item",
                "Café",
                "Split Target",
                "AB",
                "Literal"
            ]
        );
    }

    #[test]
    fn escaped_openers_do_not_shift_repeated_link_positions() {
        let source = "---\nlink: \"\\u005c[[AB]] then [[AB]]\"\nother: \"\\u005c[[AB]] then \\u005b[AB]]\"\n---\n";
        let state = parse_doc(source);
        assert_eq!(
            links(source, &state),
            [
                ("link", "[[AB]]", 2, 26, SpanProvenance::Exact),
                (
                    "other",
                    "\"\\u005c[[AB]] then \\u005b[AB]]\"",
                    3,
                    8,
                    SpanProvenance::EnclosingValue
                ),
            ]
        );
    }

    #[test]
    fn values_that_are_not_strings_or_lists_yield_no_wikilinks() {
        let source = "---\n\
            nested_list: [[Unquoted]]\n\
            map:\n  \
              inner: \"[[In Map]]\"\n\
            escaped: '\\[[Not A Link]]'\n\
            number: 3\n\
            repeated: \"[[Twice]] [[Twice]]\"\n\
            ---\n";
        let state = parse_doc(source);
        assert_eq!(
            links(source, &state),
            [
                ("repeated", "[[Twice]]", 7, 12, SpanProvenance::Exact),
                ("repeated", "[[Twice]]", 7, 22, SpanProvenance::Exact),
            ]
        );
    }
}
