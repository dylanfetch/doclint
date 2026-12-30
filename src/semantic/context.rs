//! Deterministic Tier 3 context: turns loaded documents, stored links, claim units, and
//! Git hunks into the items a run decides, one model input per item.
//!
//! Items borrow the workspace and serialize their state one at a time, so no copy of a
//! document pair is retained. They are ordered by rule declaration, then by the document
//! a finding would land in, then by source order within it.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use super::{ModelId, Score, digest};
use crate::config::{CompiledPolicy, CustomRule, SemanticContext, SemanticMode, SemanticRule};
use crate::diagnostic::{
    Evidence, Finding, FindingIdentity, Position, RepoPath, SemanticFailureSite,
};
use crate::git::{GitContext, Hunk};
use crate::markdown::FrontmatterValue;
use crate::rules::custom::{Report, excerpt, finding_with_detail, shortened};
use crate::workspace::{LoadedDoc, LoadedDocs, PathIndex, Selection, WorkspaceError};
use crate::workspace::{entity_members, semantic_peers};

/// A document as the model sees it: its root-relative path and full original source,
/// frontmatter included.
#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct Document<'a> {
    path: &'a RepoPath,
    content: &'a str,
}

impl<'a> Document<'a> {
    /// The document at `path`; `content` must have its valid inline exceptions blanked, as
    /// `LoadedDoc::source` has.
    pub(crate) const fn new(path: &'a RepoPath, content: &'a str) -> Self {
        Self { path, content }
    }
}

/// Typed model input of one item. Its JSON form, tagged with the mode, is the request state.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub(crate) enum Input<'a> {
    /// One whole document.
    Doc { document: Document<'a> },
    /// One changed hunk of a document.
    Diff {
        path: &'a RepoPath,
        /// Which two states the hunk compares.
        comparison: &'static str,
        /// The exact hunk, from its `@@` header through its last line.
        patch: &'a str,
    },
    /// A document and one document it links to.
    LinkedPair {
        source: Document<'a>,
        linked: Document<'a>,
    },
    /// Two documents holding the same value of a frontmatter field, in path order.
    SharedEntityPair {
        entity_field: &'a str,
        documents: [Document<'a>; 2],
    },
    /// One paragraph or list item and one document it cites.
    ClaimCitation {
        path: &'a RepoPath,
        claim: &'a str,
        cited: Document<'a>,
    },
}

impl Input<'_> {
    /// Documents whose text or path the request holds.
    pub(crate) fn paths(&self) -> impl Iterator<Item = &RepoPath> {
        let (first, second) = match self {
            Self::Doc { document } => (document.path, None),
            Self::Diff { path, .. } => (*path, None),
            Self::LinkedPair { source, linked } => (source.path, Some(linked.path)),
            Self::SharedEntityPair { documents, .. } => {
                let [left, right] = documents;
                (left.path, Some(right.path))
            }
            Self::ClaimCitation { path, cited, .. } => (*path, Some(cited.path)),
        };
        std::iter::once(first).chain(second)
    }

    /// Deterministic JSON sent as the request state.
    pub(crate) fn state(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Fixed instructions of the mode; part of the replay key, so rewording one
    /// invalidates the cached decisions of that mode.
    pub(crate) const fn instructions(&self) -> &'static str {
        match self {
            Self::Doc { .. } => {
                "The state is a JSON object. Judge the Markdown document in `document` \
                 against the criteria."
            }
            Self::Diff { .. } => {
                "The state is a JSON object. Judge the change that the unified diff hunk in \
                 `patch` makes to the Markdown document at `path` against the criteria."
            }
            Self::LinkedPair { .. } => {
                "The state is a JSON object. The Markdown document in `source` links to the \
                 document in `linked`. Judge the pair against the criteria."
            }
            Self::SharedEntityPair { .. } => {
                "The state is a JSON object. Both Markdown documents in `documents` hold the \
                 same value of the frontmatter field named by `entity_field`. Judge the pair \
                 against the criteria."
            }
            Self::ClaimCitation { .. } => {
                "The state is a JSON object. `claim` is one paragraph or list item of the \
                 Markdown document at `path`, and it cites the document in `cited`. Judge \
                 the claim against the cited document and the criteria."
            }
        }
    }
}

/// A semantic rule that a run evaluates, with the model that judges its items.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ActiveRule<'a> {
    /// The rule as rule selection sees it.
    custom: &'a CustomRule,
    /// The semantic rule inside `custom`.
    rule: &'a SemanticRule,
    model: &'a ModelId,
}

impl<'a> ActiveRule<'a> {
    /// Pairs `custom` with its model; `None` for a rule of another family.
    pub(crate) const fn new(custom: &'a CustomRule, model: &'a ModelId) -> Option<Self> {
        match custom {
            CustomRule::Semantic(rule) => Some(Self {
                custom,
                rule,
                model,
            }),
            _ => None,
        }
    }

    /// Model that judges the items of the rule.
    #[cfg(test)]
    pub(crate) const fn model(&self) -> &'a ModelId {
        self.model
    }
}

/// One unit of Tier 3 work: an input for the model and where its finding lands.
#[derive(Debug, Clone)]
pub(crate) struct Item<'a> {
    /// Rule whose criteria judge the input.
    pub rule: &'a SemanticRule,
    /// Model that judges the input.
    pub model: &'a ModelId,
    /// Document a defect is reported in: a lint target, or an unchanged document that
    /// links to a changed one.
    pub file: &'a RepoPath,
    /// Second lint target of a `shared_entity_pair` item, when both documents are
    /// targets; calibration counts the result for both.
    pub also: Option<&'a RepoPath>,
    /// Where in `file` a defect is reported.
    pub position: Position,
    /// Stable subject of the finding identity; never derived from a line number.
    pub subject: String,
    /// What the model is asked about.
    pub input: Input<'a>,
}

impl Item<'_> {
    /// Redacted failure-site metadata identifying this item if execution stops on it.
    pub(crate) fn failure_site(&self) -> SemanticFailureSite {
        SemanticFailureSite {
            rule: self.rule.header.id.clone(),
            file: self.file.clone(),
            position: self.position,
            mode: self.rule.context.mode(),
            subject: self.subject.clone(),
        }
    }

    /// Finding for an item the model judged defective with `score`.
    pub(crate) fn finding(&self, score: Score) -> Finding {
        let (rule, criteria) = (&self.rule.header.id, &self.rule.criteria);
        let (subject, fix) = match &self.input {
            Input::Doc { .. } => ("this document".to_owned(), "Revise the document"),
            Input::Diff {
                comparison, patch, ..
            } => {
                // The range header alone, without the section text Git appends to it.
                let header = patch.lines().next().unwrap_or_default();
                let header: String = header.split_inclusive("@@").take(2).collect();
                (
                    format!("the {comparison} change `{header}`"),
                    "Amend the change",
                )
            }
            Input::LinkedPair { linked, .. } => (
                format!("this document and the linked `{}`", linked.path),
                "Reconcile the two documents",
            ),
            Input::SharedEntityPair { entity_field, .. } => (
                format!(
                    "this document and `{}`, which share `{entity_field}`,",
                    self.subject
                ),
                "Reconcile the two documents",
            ),
            Input::ClaimCitation { claim, cited, .. } => (
                format!("the claim `{}` citing `{}`", excerpt(claim), cited.path),
                "Correct the claim or its citation",
            ),
        };
        let report = Report {
            position: self.position,
            identity: FindingIdentity::SemanticItem {
                mode: self.rule.context.mode(),
                subject: self.subject.clone(),
            },
            message: format!(
                "semantic rule `{rule}` judged {subject} defective: {}",
                criteria.when_true
            ),
            remedy: format!("{fix} until this holds: {}", criteria.when_false),
        };
        let detail = match &self.input {
            Input::Diff { patch, .. } => added_text(patch),
            _ => String::new(),
        };
        let evidence = Some(Evidence::Score(score));
        finding_with_detail(&self.rule.header, self.file, report, &detail, evidence)
    }
}

/// Quotes the first lines a hunk adds, as the end of a finding message; empty when it only
/// removes text. The model judges the hunk as a whole, so no single line is to blame.
fn added_text(patch: &str) -> String {
    const MAX_LINES: usize = 3;
    const MAX_CHARS: usize = 200;
    let added = patch.lines().skip(1);
    let added = added.filter_map(|line| line.strip_prefix('+').map(str::trim));
    let mut added = added.filter(|line| !line.is_empty());
    let quoted: Vec<String> = added
        .by_ref()
        .take(MAX_LINES)
        .map(|line| format!("\"{}\"", shortened(line, MAX_CHARS)))
        .collect();
    if quoted.is_empty() {
        return String::new();
    }
    let more = match added.count() {
        0 => String::new(),
        1 => " and 1 more line".to_owned(),
        more => format!(" and {more} more lines"),
    };
    format!("; added text: {}{more}", quoted.join(", "))
}

/// Workspace of one Tier 3 evaluation: the loaded documents and the hunks of the run's
/// one `git diff`.
#[derive(Debug)]
pub(crate) struct Context<'a> {
    policy: &'a CompiledPolicy,
    selection: &'a Selection,
    index: &'a PathIndex,
    docs: &'a LoadedDocs,
    /// Rules the workspace was loaded for; items are assembled for exactly these.
    rules: Vec<ActiveRule<'a>>,
    hunks: BTreeMap<RepoPath, Vec<Hunk>>,
}

impl<'a> Context<'a> {
    /// Loads the unchanged sources and the peers `rules` read beside the targets and, when a
    /// `diff` rule applies to some target, batches the hunks since `diff_base` in one Git
    /// query.
    ///
    /// A `diff` rule without a diff base assembles nothing. Git and read failures are
    /// errors, never an empty context. Git also leaves out untracked files in a directory it
    /// cannot open, so a diff that a rule follows links to needs the whole tree listed.
    pub(crate) fn load(
        root: &Path,
        policy: &'a CompiledPolicy,
        selection: &'a Selection,
        index: &'a PathIndex,
        docs: &'a mut LoadedDocs,
        rules: Vec<ActiveRule<'a>>,
        diff_base: Option<&str>,
    ) -> Result<Self, WorkspaceError> {
        let may_link =
            |active: &ActiveRule<'_>| selection.may_link.contains(&active.rule.header.id);
        if rules.iter().any(may_link) {
            index.full()?;
        }
        let customs: Vec<&CustomRule> = rules.iter().map(|active| active.custom).collect();
        let linking = customs.iter();
        let linking = linking.filter_map(|rule| selection.linking.get(&rule.header().id));
        docs.load_extras(linking.flatten().cloned(), index, policy)?;
        let extras = docs.rubric_extras(selection, index, policy, &customs)?;
        docs.load_extras(extras, index, policy)?;
        let docs: &'a LoadedDocs = docs;
        let diffed = |active: &&ActiveRule<'_>| active.rule.context.mode() == SemanticMode::Diff;
        let diff_rules: Vec<_> = rules.iter().filter(diffed).collect();
        let applies = |path: &&RepoPath| {
            let doc = policy.for_doc(path);
            diff_rules
                .iter()
                .any(|active| doc.custom_applies(active.custom))
        };
        let targets = docs.targets().map(|(path, _)| path);
        let changed: Vec<RepoPath> = targets.filter(applies).cloned().collect();
        let hunks = match diff_base {
            Some(base) if !changed.is_empty() => {
                GitContext::require(root)?.diff_hunks(base, &changed)?
            }
            _ => BTreeMap::new(),
        };
        Ok(Self {
            policy,
            selection,
            index,
            docs,
            rules,
            hunks,
        })
    }

    /// Path and parse of both documents of a `linked_pair` item, the linking one first;
    /// `None` for any other item.
    pub(crate) fn linked_docs<'s>(
        &'s self,
        item: &Item<'s>,
    ) -> Option<[(&'s RepoPath, &'s LoadedDoc); 2]> {
        let Input::LinkedPair { source, linked } = &item.input else {
            return None;
        };
        let loaded = |path| Some((path, self.docs.get(path)?));
        Some([loaded(source.path)?, loaded(linked.path)?])
    }

    /// Every item of the loaded rules, in rule declaration order.
    pub(crate) fn items(&'a self) -> Result<Vec<Item<'a>>, WorkspaceError> {
        let mut items = Vec::new();
        for &active in &self.rules {
            if let SemanticContext::SharedEntityPair { entity_field } = &active.rule.context {
                self.entity_pairs(active, entity_field, &mut items)?;
                continue;
            }
            for path in self.selection.documents_of(self.policy, active.custom) {
                // `load` read every document selected for these same rules.
                if let Some(doc) = self.docs.get(path) {
                    self.target_items(active, path, doc, &mut items)?;
                }
            }
        }
        Ok(items)
    }

    /// Items of the per-document rule `active` for the selected document `doc` at `path`.
    fn target_items(
        &'a self,
        active: ActiveRule<'a>,
        path: &'a RepoPath,
        doc: &'a LoadedDoc,
        items: &mut Vec<Item<'a>>,
    ) -> Result<(), WorkspaceError> {
        let ActiveRule { rule, model, .. } = active;
        let item = |position, subject, input| Item {
            rule,
            model,
            file: path,
            also: None,
            position,
            subject,
            input,
        };
        let content = doc.source.as_str();
        let document = Document::new(path, content);
        match &rule.context {
            SemanticContext::Doc => {
                let input = Input::Doc { document };
                items.push(item(Position::Document, "document".to_owned(), input));
            }
            SemanticContext::Diff => {
                // Hunk coordinates describe intermediate states that can differ from the
                // file on disk, so a hunk is reported on the document and identified by
                // its content: the comparison and the lines below the `@@` header.
                for hunk in self.hunks.get(path).into_iter().flatten() {
                    let comparison = hunk.comparison.as_str();
                    let body = hunk.patch.split_once('\n').map_or("", |(_, body)| body);
                    let input = Input::Diff {
                        path,
                        comparison,
                        patch: &hunk.patch,
                    };
                    let subject = digest(&[comparison, body]);
                    items.push(item(Position::Document, subject, input));
                }
            }
            SemanticContext::LinkedPair { .. } | SemanticContext::ClaimCitation { .. } => {
                for peer in semantic_peers(
                    self.selection,
                    self.index,
                    self.policy,
                    path,
                    doc,
                    &rule.context,
                )? {
                    // `load` read every peer this same gate names for these same rules.
                    let Some(linked) = self.docs.get(peer.peer) else {
                        continue;
                    };
                    let linked = Document::new(peer.peer, &linked.source);
                    items.push(match peer.unit {
                        None => item(
                            peer.link.position(),
                            peer.peer.to_string(),
                            Input::LinkedPair {
                                source: document,
                                linked,
                            },
                        ),
                        Some(unit) => {
                            let claim = unit.span.slice(content);
                            item(
                                unit.span.position(),
                                digest(&[claim, peer.peer.as_str()]),
                                Input::ClaimCitation {
                                    path,
                                    claim,
                                    cited: linked,
                                },
                            )
                        }
                    });
                }
            }
            SemanticContext::SharedEntityPair { .. } => {}
        }
        Ok(())
    }

    /// Items of a `shared_entity_pair` rule: every unordered pair of matching documents
    /// with an equal `entity_field` value that touches a lint target, once.
    ///
    /// A pair is reported on its first member that is a lint target, with the other
    /// member as the subject, and is sent in path order whichever member that is.
    fn entity_pairs(
        &'a self,
        active: ActiveRule<'a>,
        entity_field: &'a str,
        items: &mut Vec<Item<'a>>,
    ) -> Result<(), WorkspaceError> {
        // Every pair touches a target, and `load` read no member without one.
        let targets = self.selection.documents_of(self.policy, active.custom);
        if targets.is_empty() {
            return Ok(());
        }
        let mut groups: BTreeMap<Entity<'a>, Vec<Document<'a>>> = BTreeMap::new();
        for path in entity_members(self.index.full()?, self.policy, active.custom) {
            let Some(doc) = self.docs.get(path) else {
                continue;
            };
            let entry = doc.parsed.frontmatter.get(entity_field);
            if let Some(entity) = entry.and_then(|entry| Entity::of(&entry.value)) {
                let content = doc.source.as_str();
                groups
                    .entry(entity)
                    .or_default()
                    .push(Document::new(path, content));
            }
        }
        let mut pairs = Vec::new();
        for members in groups.values() {
            for (first, left) in members.iter().enumerate() {
                for right in members.iter().skip(first + 1) {
                    let targets = [left.path, right.path].map(|path| self.docs.is_target(path));
                    let (file, other, also) = match targets {
                        [true, both] => (left.path, right.path, both.then_some(right.path)),
                        [false, true] => (right.path, left.path, None),
                        [false, false] => continue,
                    };
                    pairs.push(Item {
                        rule: active.rule,
                        model: active.model,
                        file,
                        also,
                        position: Position::Document,
                        subject: other.to_string(),
                        input: Input::SharedEntityPair {
                            entity_field,
                            documents: [*left, *right],
                        },
                    });
                }
            }
        }
        pairs.sort_by(|a, b| (a.file, &a.subject).cmp(&(b.file, &b.subject)));
        items.extend(pairs);
        Ok(())
    }
}

/// Typed scalar a `shared_entity_pair` rule groups documents by. YAML types stay
/// distinct, so the string `"1"` never pairs with the integer `1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Entity<'a> {
    Bool(bool),
    Int(i64),
    /// Bit pattern of a float that is a number.
    Float(u64),
    Text(&'a str),
}

impl<'a> Entity<'a> {
    /// Key of a non-blank scalar; `None` for null, blank text, lists, maps, and NaN.
    fn of(value: &'a FrontmatterValue) -> Option<Self> {
        match value {
            FrontmatterValue::Bool(value) => Some(Self::Bool(*value)),
            FrontmatterValue::Int(value) => Some(Self::Int(*value)),
            // Adding zero folds `-0.0` into `0.0`.
            FrontmatterValue::Float(value) => {
                (!value.is_nan()).then(|| Self::Float((value + 0.0).to_bits()))
            }
            FrontmatterValue::String(text) => (!text.trim().is_empty()).then_some(Self::Text(text)),
            FrontmatterValue::Null | FrontmatterValue::List(_) | FrontmatterValue::Map(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::added_text;

    #[test]
    fn a_diff_finding_quotes_the_first_added_lines() {
        assert_eq!(added_text("@@ -1 +1,0 @@\n-gone\n"), "");
        assert_eq!(
            added_text("@@ -1,2 +1,4 @@ +not text\n kept\n-old\n+ - One.\n+\n+Two.\n"),
            "; added text: \"- One.\", \"Two.\""
        );
        assert_eq!(
            added_text("@@ -0,0 +1,4 @@\n+a\n+b\n+c\n+d\n"),
            "; added text: \"a\", \"b\", \"c\" and 1 more line"
        );
        let long = format!("@@ -0,0 +1,5 @@\n+{}\n+b\n+c\n+d\n+e\n", "x".repeat(201));
        let quoted = format!(
            "; added text: \"{}…\", \"b\", \"c\" and 2 more lines",
            "x".repeat(200)
        );
        assert_eq!(added_text(&long), quoted);
    }
}
