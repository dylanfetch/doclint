//! Frontmatter rules `FMT001`–`FMT005`, kind rules `KND001`–`KND002`, and `FRZ001`.

use std::borrow::Cow;
use std::fmt;
use std::num::NonZeroUsize;

use super::{BuiltinRule, DocContext, code_list, nearest};
use crate::config::{CompiledPolicy, FieldSpec, FrontmatterSchema, FrontmatterType, Kind};
use crate::diagnostic::{Finding, FindingBuilder, FindingIdentity, Position, RepoPath};
use crate::markdown::{FrontmatterEntry, FrontmatterState, FrontmatterValue, is_calendar_date};

/// Runs the frontmatter and kind rules that apply to the document.
pub(super) fn check(ctx: &DocContext<'_>, findings: &mut Vec<Finding>) {
    let kind = ctx.policy.kind();
    let schema = kind.and_then(|kind| kind.frontmatter.as_ref());
    let state = &ctx.doc.parsed.frontmatter;
    if ctx.applies(BuiltinRule::Fmt001) {
        block(ctx, kind, findings);
    }
    if let Some(schema) = schema {
        let fields = Fields {
            schema,
            entries: state.entries(),
        };
        // Invalid YAML is `FMT001` alone: with no entries to read, every required field
        // would be reported as a second, misleading defect.
        if !matches!(state, FrontmatterState::Invalid { .. }) && ctx.applies(BuiltinRule::Fmt002) {
            required_fields(ctx, &fields, findings);
            for entry in fields.entries {
                let name = schema.canonical_key(&entry.key);
                if let Some((name, spec)) = name.and_then(|name| schema.fields.get_key_value(name))
                {
                    let mut check = FieldCheck {
                        ctx,
                        name,
                        key: &entry.key,
                        spec,
                        findings: &mut *findings,
                    };
                    check.entry(entry);
                }
            }
        }
        if ctx.applies(BuiltinRule::Fmt003) && !schema.allow_unknown {
            unknown_keys(ctx, &fields, findings);
        }
        if ctx.applies(BuiltinRule::Fmt004) {
            renamed_keys(ctx, &fields, findings);
        }
        if ctx.applies(BuiltinRule::Fmt005) {
            naming(ctx, &fields, findings);
        }
    }
    if let Some(kind) = kind {
        if ctx.applies(BuiltinRule::Knd001) {
            required_headings(ctx, kind, findings);
        }
        if ctx.applies(BuiltinRule::Knd002) {
            let body = ctx.doc.source.get(ctx.doc.parsed.body.clone());
            let body = body.unwrap_or_default();
            for phrase in &kind.required_phrases {
                if !body.contains(phrase.as_str()) {
                    let message = format!(
                        "missing the phrase `{phrase}` that kind `{}` requires",
                        kind.name
                    );
                    findings.push(
                        ctx.finding(BuiltinRule::Knd002)
                            .identity(FindingIdentity::TextMatch(phrase.clone()))
                            .message(message)
                            .remedy(format!("add `{phrase}` to the document body"))
                            .build(),
                    );
                }
            }
        }
    }
}

/// `FRZ001`: one finding per changed path of frozen scope, including deleted paths that
/// have no document. The change evidence lists names only, so no change type is claimed.
pub(super) fn frozen_changes(policy: &CompiledPolicy, changed: &[RepoPath]) -> Vec<Finding> {
    let frozen = changed
        .iter()
        .filter(|path| policy.for_doc(path).builtin_applies(BuiltinRule::Frz001));
    frozen
        .map(|path| {
            Finding::for_builtin(BuiltinRule::Frz001, path.clone())
                .message("frozen document differs from the diff base")
                .remedy("restore it to its state at the diff base, and put new content in a live document")
                .build()
        })
        .collect()
}

/// Position of a frontmatter line; YAML entries carry a line but no column.
pub(super) const fn at_line(line: NonZeroUsize) -> Position {
    Position::at(line, NonZeroUsize::MIN)
}

/// `FMT001`: invalid YAML in any document, or a block the kind requires but is absent.
fn block(ctx: &DocContext<'_>, kind: Option<&Kind>, findings: &mut Vec<Finding>) {
    let builder = ctx.finding(BuiltinRule::Fmt001);
    match (&ctx.doc.parsed.frontmatter, kind) {
        (FrontmatterState::Invalid { message, line, .. }, _) => findings.push(
            builder
                .position(at_line(*line))
                .message(message.clone())
                .remedy("make the block one YAML mapping of `key: value` lines closed by `---`")
                .build(),
        ),
        (FrontmatterState::Absent, Some(kind)) => {
            let Some(schema) = kind
                .frontmatter
                .as_ref()
                .filter(|schema| schema.required_block)
            else {
                return;
            };
            let required = schema.fields.iter().filter(|(_, spec)| spec.required);
            let required: Vec<&String> = required.map(|(name, _)| name).collect();
            let remedy = if required.is_empty() {
                "start the file with a `---` line, the fields, and a closing `---` line".to_owned()
            } else {
                let fields = code_list(required);
                format!("start the file with a `---` block that sets {fields}")
            };
            let message = format!(
                "missing the frontmatter block kind `{}` requires",
                kind.name
            );
            findings.push(builder.message(message).remedy(remedy).build());
        }
        _ => {}
    }
}

/// Top-level entries of a document seen through its kind's schema.
struct Fields<'a> {
    schema: &'a FrontmatterSchema,
    entries: &'a [FrontmatterEntry],
}

impl<'a> Fields<'a> {
    /// Canonical name of `name`, which may be an alias or a key the schema does not declare.
    fn canonical(&self, name: &'a str) -> &'a str {
        self.schema.canonical_key(name).unwrap_or(name)
    }

    /// Entries written under `name` or any alias of it.
    fn named(&self, name: &'a str) -> impl Iterator<Item = &'a FrontmatterEntry> + use<'a> {
        let schema = self.schema;
        let wanted = self.canonical(name);
        let entries = self.entries.iter();
        entries
            .filter(move |entry| schema.canonical_key(&entry.key).unwrap_or(&entry.key) == wanted)
    }

    /// First entry of `name` that holds a value; a bare `key:` counts as unset.
    fn value(&self, name: &'a str) -> Option<&'a FrontmatterEntry> {
        self.named(name)
            .find(|entry| entry.value != FrontmatterValue::Null)
    }
}

/// Text of a scalar value as schema constraints compare it; `None` for lists, maps, and null.
pub(super) fn scalar_text(value: &FrontmatterValue) -> Option<Cow<'_, str>> {
    match value {
        FrontmatterValue::String(text) => Some(Cow::Borrowed(text)),
        FrontmatterValue::Bool(value) => Some(Cow::Owned(value.to_string())),
        FrontmatterValue::Int(value) => Some(Cow::Owned(value.to_string())),
        FrontmatterValue::Float(value) => Some(Cow::Owned(value.to_string())),
        FrontmatterValue::Null | FrontmatterValue::List(_) | FrontmatterValue::Map(_) => None,
    }
}

/// Starts a finding of `rule` about one frontmatter field: the rule's registry severity,
/// unless the spec of the field declares its own.
fn field_finding(
    ctx: &DocContext<'_>,
    rule: BuiltinRule,
    spec: Option<&FieldSpec>,
) -> FindingBuilder {
    let finding = ctx.finding(rule);
    match spec.and_then(|spec| spec.severity) {
        Some(severity) => finding.severity(severity),
        None => finding,
    }
}

/// Placeholder for an acceptable value of `spec`, used in `key: <…>` remedies.
fn placeholder(spec: Option<&FieldSpec>) -> String {
    let Some(spec) = spec else {
        return "<value>".to_owned();
    };
    if let Some(allowed) = &spec.allowed {
        return format!("<{}>", allowed.join(" | "));
    }
    match (spec.value_type, &spec.pattern) {
        (Some(FrontmatterType::Date), _) => "<YYYY-MM-DD>".to_owned(),
        (Some(value_type), _) => format!("<{value_type}>"),
        (None, Some(pattern)) => format!("<value matching {}>", pattern.source()),
        (None, None) => "<value>".to_owned(),
    }
}

/// `FMT002`: required fields and conditional requirements, with an absent block
/// counting as no fields.
fn required_fields(ctx: &DocContext<'_>, fields: &Fields<'_>, findings: &mut Vec<Finding>) {
    let schema = fields.schema;
    // A bare `key:` is reported where it is written; a missing key has no line of its own.
    let mut missing = |name: &str, fallback: Position, why: String| {
        let unset = fields.named(name).next();
        let spec = schema.fields.get(name);
        findings.push(
            field_finding(ctx, BuiltinRule::Fmt002, spec)
                .position(unset.map_or(fallback, |entry| at_line(entry.line)))
                .identity(FindingIdentity::FrontmatterField(name.to_owned()))
                .message(match unset {
                    Some(entry) => format!("frontmatter field `{}` is empty; {why}", entry.key),
                    None => format!("missing frontmatter field `{name}`; {why}"),
                })
                .remedy(format!("set `{name}: {}`", placeholder(spec)))
                .build(),
        );
    };
    for (name, spec) in &schema.fields {
        if spec.required && fields.value(name).is_none() {
            missing(name, Position::Document, "its kind requires it".to_owned());
        }
    }
    for conditional in &schema.conditionals {
        let Some(trigger) = fields.value(&conditional.field) else {
            continue;
        };
        let text = scalar_text(&trigger.value);
        let Some(text) = text.filter(|text| conditional.equals.iter().any(|value| value == text))
        else {
            continue;
        };
        for required in &conditional.require {
            let name = fields.canonical(required);
            // An unconditionally required field is already reported above.
            let always = schema.fields.get(name).is_some_and(|spec| spec.required);
            if !always && fields.value(name).is_none() {
                let why = format!("it is required when `{}` is `{text}`", trigger.key);
                missing(name, at_line(trigger.line), why);
            }
        }
    }
}

/// `FMT002` checks of one entry against its field spec.
struct FieldCheck<'a, 'c> {
    ctx: &'a DocContext<'c>,
    /// Canonical field name, which is the finding identity.
    name: &'a str,
    /// Key as written, which is what messages show.
    key: &'a str,
    spec: &'a FieldSpec,
    findings: &'a mut Vec<Finding>,
}

impl FieldCheck<'_, '_> {
    fn report(&mut self, line: NonZeroUsize, problem: &str, remedy: String) {
        self.findings.push(
            field_finding(self.ctx, BuiltinRule::Fmt002, Some(self.spec))
                .position(at_line(line))
                .identity(FindingIdentity::FrontmatterField(self.name.to_owned()))
                .message(format!("frontmatter field `{}` {problem}", self.key))
                .remedy(remedy)
                .build(),
        );
    }

    /// Type first; a value of the wrong type is not also checked against `enum` or `pattern`.
    fn entry(&mut self, entry: &FrontmatterEntry) {
        let (spec, value) = (self.spec, &entry.value);
        // A bare `key:` is an unset field, which only `required` rejects.
        if *value == FrontmatterValue::Null {
            return;
        }
        let constrained = spec.allowed.is_some() || spec.pattern.is_some();
        let example = placeholder(Some(spec));
        if let Some(expected) = spec
            .value_type
            .filter(|&expected| !value.matches_type(expected))
        {
            let problem = match expected {
                FrontmatterType::Date => "must be a real calendar date".to_owned(),
                other => format!("must be of type `{other}`"),
            };
            self.report(
                entry.line,
                &problem,
                format!("set `{}: {example}`", self.key),
            );
        } else if spec.csv {
            let FrontmatterValue::String(text) = value else {
                let remedy = format!("set `{}` to one string such as `a, b`", self.key);
                self.report(entry.line, "must be a comma-separated string", remedy);
                return;
            };
            for item in text.split(',').map(str::trim) {
                if item.is_empty() {
                    let remedy = "remove the stray comma, or fill in the item".to_owned();
                    self.report(entry.line, "has an empty comma-separated item", remedy);
                } else {
                    self.text(item, entry.line);
                }
            }
        } else if let (Some(FrontmatterType::List), FrontmatterValue::List(items)) =
            (spec.value_type, value)
        {
            for item in items {
                match scalar_text(&item.value) {
                    Some(text) => self.text(&text, item.line),
                    None if constrained => {
                        let remedy = format!("make every item of `{}` {example}", self.key);
                        self.report(item.line, "has an item that is not a single value", remedy);
                    }
                    None => {}
                }
            }
        } else if let Some(text) = scalar_text(value) {
            self.text(&text, entry.line);
        } else if constrained {
            let remedy = format!("set `{}: {example}`", self.key);
            self.report(entry.line, "must be a single value", remedy);
        }
    }

    /// Checks one scalar — a whole value, a list item, or a CSV item — against `enum`
    /// and `pattern`.
    fn text(&mut self, text: &str, line: NonZeroUsize) {
        let spec = self.spec;
        if let Some(allowed) = spec
            .allowed
            .as_ref()
            .filter(|allowed| !allowed.iter().any(|value| value == text))
        {
            let close = nearest(text, allowed.iter().map(|value| (value.as_str(), value)));
            let remedy = match close.first() {
                Some(best) => format!("did you mean `{best}`? allowed: {}", code_list(allowed)),
                None => format!("use one of {}", code_list(allowed)),
            };
            self.report(
                line,
                &format!("has the value `{text}`, which its `enum` excludes"),
                remedy,
            );
        }
        if let Some(pattern) = spec
            .pattern
            .as_ref()
            .filter(|pattern| !pattern.is_match(text))
        {
            let pattern = pattern.source();
            let problem = format!("has the value `{text}`, which does not match `{pattern}`");
            self.report(
                line,
                &problem,
                format!("change the value to match `{pattern}`"),
            );
        }
    }
}

/// `FMT003`: keys without a field spec under a closed schema.
fn unknown_keys(ctx: &DocContext<'_>, fields: &Fields<'_>, findings: &mut Vec<Finding>) {
    let schema = fields.schema;
    let unknown = fields.entries.iter();
    for entry in unknown.filter(|entry| schema.canonical_key(&entry.key).is_none()) {
        // A deprecated field is never worth renaming a key to.
        let current = schema.fields.iter().filter(|(_, spec)| !spec.deprecated);
        let close = nearest(&entry.key, current.map(|(name, _)| (name.as_str(), name)));
        let remedy = match close.first() {
            Some(best) => format!("rename it to `{best}`, or remove it"),
            None => format!(
                "remove it, or declare it under `[kinds.frontmatter.fields.{}]`",
                entry.key
            ),
        };
        findings.push(
            ctx.finding(BuiltinRule::Fmt003)
                .position(at_line(entry.line))
                .identity(FindingIdentity::FrontmatterField(entry.key.clone()))
                .message(format!("unknown frontmatter key `{}`", entry.key))
                .remedy(remedy)
                .build(),
        );
    }
}

/// `FMT004`: keys written as an alias, and deprecated fields under any spelling. The
/// identity is the key as written; the severity is the canonical field's.
fn renamed_keys(ctx: &DocContext<'_>, fields: &Fields<'_>, findings: &mut Vec<Finding>) {
    let schema = fields.schema;
    for entry in fields.entries {
        let key = &entry.key;
        let Some(name) = schema.canonical_key(key) else {
            continue;
        };
        let spec = schema.fields.get(name);
        let deprecated = spec.is_some_and(|spec| spec.deprecated);
        let (message, remedy) = if deprecated {
            let message = format!("frontmatter field `{key}` is deprecated");
            (message, format!("remove `{key}`"))
        } else if schema.is_alias(key) {
            let message = format!("frontmatter key `{key}` is an alias of `{name}`");
            (message, format!("rename `{key}` to `{name}`"))
        } else {
            continue;
        };
        findings.push(
            field_finding(ctx, BuiltinRule::Fmt004, spec)
                .position(at_line(entry.line))
                .identity(FindingIdentity::FrontmatterField(key.clone()))
                .message(message)
                .remedy(remedy)
                .build(),
        );
    }
}

/// `FMT005`: the whole file name against `filename_pattern`, the `dir_date_matches`
/// field against the date the parent directory name starts with, and the
/// `filename_date_matches` field against the date the file name starts with. The three
/// checks are independent.
fn naming(ctx: &DocContext<'_>, fields: &Fields<'_>, findings: &mut Vec<Finding>) {
    let schema = fields.schema;
    let file_name = ctx.path.file_name();
    if let Some(pattern) = &schema.filename_pattern
        && !pattern.is_match(file_name)
    {
        let pattern = pattern.source();
        findings.push(
            ctx.finding(BuiltinRule::Fmt005)
                .message(format!(
                    "file name `{file_name}` does not match `{pattern}`"
                ))
                .remedy(format!("rename the file to match `{pattern}`"))
                .build(),
        );
    }
    let parent = ctx.path.parent();
    let directory = parent.as_ref().map_or("", RepoPath::file_name);
    let dated = [
        (&schema.dir_date_matches, DatedName::Directory(directory)),
        (
            &schema.filename_date_matches,
            DatedName::FileName(file_name),
        ),
    ];
    for (field, name) in dated {
        if let Some(field) = field {
            date_prefix(ctx, fields, field, name, findings);
        }
    }
}

/// A name that must start with the date a frontmatter field holds.
#[derive(Debug, Clone, Copy)]
enum DatedName<'a> {
    /// `dir_date_matches`: the name of the parent directory.
    Directory(&'a str),
    /// `filename_date_matches`: the name of the file itself.
    FileName(&'a str),
}

impl<'a> DatedName<'a> {
    const fn text(self) -> &'a str {
        match self {
            Self::Directory(name) | Self::FileName(name) => name,
        }
    }

    /// How to give the name a date prefix; `example` is the date to use, or a
    /// placeholder when the field holds none.
    fn rename(self, key: &str, example: &str) -> String {
        match self {
            Self::Directory(_) => format!(
                "move the file into a directory named after its `{key}` date, such as `{example}-topic`"
            ),
            Self::FileName(name) => {
                // A prefix that looks like a date but is none is replaced, not kept.
                let renamed = match name.get(..10).filter(|prefix| is_date_shaped(prefix)) {
                    Some(_) => format!("{example}{}", name.get(10..).unwrap_or_default()),
                    None => format!("{example}-{name}"),
                };
                format!("rename the file to start with its `{key}` date, such as `{renamed}`")
            }
        }
    }
}

impl fmt::Display for DatedName<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Directory(name) => write!(f, "directory `{name}`"),
            Self::FileName(name) => write!(f, "file name `{name}`"),
        }
    }
}

/// `true` for ten bytes spelled `NNNN-NN-NN`, whether or not they name a real date.
fn is_date_shaped(text: &str) -> bool {
    let shaped = |(at, byte): (usize, u8)| match at {
        4 | 7 => byte == b'-',
        _ => byte.is_ascii_digit(),
    };
    text.len() == 10 && text.bytes().enumerate().all(shaped)
}

/// `FMT005`: the calendar date `name` starts with must equal frontmatter `field`.
///
/// A document without the field has no date to compare; `required` owns that defect.
/// A name that starts with no date is reported with how to rename it, and a different
/// date with the value the field must hold, both at the line of the field. The severity
/// is the field's own when its spec declares one.
fn date_prefix(
    ctx: &DocContext<'_>,
    fields: &Fields<'_>,
    field: &str,
    name: DatedName<'_>,
    findings: &mut Vec<Finding>,
) {
    let Some(entry) = fields.value(field) else {
        return;
    };
    let key = &entry.key;
    let written = scalar_text(&entry.value).unwrap_or_default();
    // `get` refuses a cut inside a multi-byte character instead of panicking.
    let dated = name.text().get(..10);
    let (message, remedy) = match dated.filter(|date| is_calendar_date(date)) {
        Some(date) if date == written => return,
        Some(date) => (
            format!("frontmatter `{key}` does not match the date `{date}` of {name}"),
            format!("set `{key}: {date}`"),
        ),
        None => {
            let example = if is_calendar_date(&written) {
                &written
            } else {
                "YYYY-MM-DD"
            };
            (
                format!("{name} does not start with the date frontmatter `{key}` must match"),
                name.rename(key, example),
            )
        }
    };
    let canonical = fields.canonical(field);
    let identity = match name {
        DatedName::Directory(_) => FindingIdentity::FrontmatterField(canonical.to_owned()),
        DatedName::FileName(_) => FindingIdentity::FilenameDate(canonical.to_owned()),
    };
    findings.push(
        field_finding(
            ctx,
            BuiltinRule::Fmt005,
            fields.schema.fields.get(canonical),
        )
        .position(at_line(entry.line))
        .identity(identity)
        .message(message)
        .remedy(remedy)
        .build(),
    );
}

/// `KND001`: every required heading text must be the text of some heading.
fn required_headings(ctx: &DocContext<'_>, kind: &Kind, findings: &mut Vec<Finding>) {
    let headings = &ctx.doc.parsed.headings;
    for required in &kind.required_headings {
        let wanted = required.trim();
        if headings.iter().any(|heading| heading.text == wanted) {
            continue;
        }
        let texts = headings.iter().filter(|heading| !heading.is_ghost);
        let close = nearest(
            wanted,
            texts.map(|heading| (heading.text.as_str(), &heading.text)),
        );
        let remedy = match close.first() {
            Some(existing) => {
                format!(
                    "rename the `{existing}` heading to `{wanted}`, or add a `## {wanted}` section"
                )
            }
            None => format!("add a `## {wanted}` section"),
        };
        let message = format!(
            "missing the `{wanted}` heading that kind `{}` requires",
            kind.name
        );
        findings.push(
            ctx.finding(BuiltinRule::Knd001)
                .identity(FindingIdentity::Heading(wanted.to_owned()))
                .message(message)
                .remedy(remedy)
                .build(),
        );
    }
}
