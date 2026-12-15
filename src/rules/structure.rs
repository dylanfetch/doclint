//! Structure rules `STR001`–`STR005`: heading IDs, ghost headings, raw HTML, body
//! H1s, and unclosed code fences.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;

use super::{BuiltinRule, DocContext};
use crate::diagnostic::{Finding, FindingIdentity};
use crate::markdown::Heading;

/// Runs the structure rules that apply to the document.
pub(super) fn check(ctx: &DocContext<'_>, findings: &mut Vec<Finding>) {
    let parsed = &ctx.doc.parsed;
    if ctx.applies(BuiltinRule::Str001) {
        heading_ids(ctx, findings);
    }
    if ctx.applies(BuiltinRule::Str002) {
        for heading in parsed.headings.iter().filter(|heading| heading.is_ghost) {
            let marker = "#".repeat(usize::from(heading.level));
            findings.push(
                ctx.finding(BuiltinRule::Str002)
                    .position(heading.span.position())
                    .identity(FindingIdentity::Heading(marker.clone()))
                    .message(format!("empty `{marker}` heading renders no text"))
                    .remedy("add the heading text, or delete the empty heading line")
                    .build(),
            );
        }
    }
    if ctx.applies(BuiltinRule::Str003) {
        for span in &parsed.raw_html {
            let tag = opening_tag(span.slice(&ctx.doc.source));
            findings.push(
                ctx.finding(BuiltinRule::Str003)
                    .position(span.position())
                    .identity(FindingIdentity::TextMatch(tag.to_owned()))
                    .message(format!("raw HTML `{tag}` in the Markdown body"))
                    .remedy("write it as Markdown, or remove the HTML")
                    .build(),
            );
        }
    }
    if ctx.applies(BuiltinRule::Str004) {
        for heading in parsed.body_h1s() {
            findings.push(
                ctx.finding(BuiltinRule::Str004)
                    .position(heading.span.position())
                    .identity(FindingIdentity::Heading(heading.text.clone()))
                    .message(format!("level-1 heading `{}` in the body", heading.text))
                    .remedy(format!("demote it to `## {}`", heading.text))
                    .build(),
            );
        }
    }
    if ctx.applies(BuiltinRule::Str005)
        && let Some(block) = parsed.unclosed_fence_at_eof(&ctx.doc.source)
    {
        let opening = block.span.slice(&ctx.doc.source).trim_start();
        let fence_char = opening.chars().next().unwrap_or('`');
        let fence: String = opening.chars().take_while(|&ch| ch == fence_char).collect();
        findings.push(
            ctx.finding(BuiltinRule::Str005)
                .position(block.span.position())
                .message("code fence is never closed, so everything after it is parsed as code")
                .remedy(format!("add a closing {fence} line where the code ends"))
                .build(),
        );
    }
}

/// `STR001`: check each published heading ID against its first use and layout reservations.
fn heading_ids(ctx: &DocContext<'_>, findings: &mut Vec<Finding>) {
    let mut first_use: BTreeMap<&str, (NonZeroUsize, bool)> = BTreeMap::new();
    let finding = |heading: &Heading, id: &str| {
        ctx.finding(BuiltinRule::Str001)
            .position(heading.span.position())
            .identity(FindingIdentity::Heading(id.to_owned()))
    };
    for heading in &ctx.doc.parsed.headings {
        let is_custom = heading.custom_id.is_some();
        let Some((id, _)) = heading.anchor() else {
            continue;
        };
        if let Some(&(first, first_is_custom)) = first_use.get(id) {
            let (message, remedy) = if is_custom {
                (
                    format!("duplicate heading ID `{{#{id}}}`, first used on line {first}"),
                    format!("give this heading an ID other than `{id}`"),
                )
            } else if first_is_custom {
                (
                    format!(
                        "duplicate heading ID `{id}`, first used as `{{#{id}}}` on line {first}"
                    ),
                    format!(
                        "rename this heading or change `{{#{id}}}` on line {first} so their IDs differ"
                    ),
                )
            } else {
                (
                    format!("duplicate heading ID `{id}`, first used on line {first}"),
                    format!("rename this heading or give it an explicit ID other than `{id}`"),
                )
            };
            findings.push(finding(heading, id).message(message).remedy(remedy).build());
        } else {
            first_use.insert(id, (heading.span.line, is_custom));
        }
        if ctx.settings.reserved_heading_ids.contains(id) {
            let message = format!("heading ID `{id}` is reserved by the rendering layout");
            let remedy =
                format!("rename the heading, or give it another ID such as `{{#{id}-section}}`");
            findings.push(finding(heading, id).message(message).remedy(remedy).build());
        }
    }
}

/// First tag or comment of a raw HTML span: its first line, cut after the first `>`.
fn opening_tag(html: &str) -> &str {
    let line = html.lines().next().unwrap_or_default();
    line.find('>').map_or(line, |end| &line[..=end])
}
