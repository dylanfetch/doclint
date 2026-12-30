//! Offline proofs of Tier 3 execution against a scripted loopback server: the exact
//! state every context mode sends, the findings a defect verdict becomes, and what the
//! budget reserves, settles, and refuses.

use serde_json::{Value, json};

use super::*;
use super::{budget::ReportedCost, cache::CACHE_FILE};
use crate::config::{CompiledPolicy, Severity};
use crate::diagnostic::{Finding, Position, RepoPath};
use crate::git::GitContext;
use crate::native::{Tier3, active_rules, collect_findings};
use crate::testutil::{MockServer, Reply, TempTree};
use crate::workspace::{Selection, SelectionRequest};

/// Free without a context length; priced per token with a 1000-token window, so one
/// request reserves 1000 × 0.000001 + 1000 × 0.000002 + 0.0001 = 0.0031 USD, under two IDs; and three
/// models whose prices cannot bound a request.
const CATALOG: &str = r#"{"data":[
    {"id":"local/free","architecture":{"output_modalities":["decisions"]},
     "pricing":{"prompt":"0","completion":"0"}},
    {"id":"local/paid","context_length":1000,"architecture":{"output_modalities":["decisions"]},
     "pricing":{"prompt":"0.000001","completion":"0.000002","request":"0.0001"}},
    {"id":"local/paid-too","context_length":1000,
     "architecture":{"output_modalities":["decisions"]},
     "pricing":{"prompt":"0.000001","completion":"0.000002","request":"0.0001"}},
    {"id":"local/unbounded","architecture":{"output_modalities":["decisions"]},
     "pricing":{"prompt":"0.000001","completion":"0"}},
    {"id":"local/unpriced","context_length":1000,"architecture":{"output_modalities":["decisions"]},
     "pricing":{"prompt":"0","completion":"0","input_cache_write":"0.1"}},
    {"id":"local/huge","context_length":18446744073709551615,
     "architecture":{"output_modalities":["decisions"]},
     "pricing":{"prompt":"100000000","completion":"0"}}
]}"#;
const FREE: &str = "local/free";
const PAID: &str = "local/paid";
/// Catalog cost of the 10 input tokens and 1 output token every scripted answer meters.
const METERED: &str = "0.000112";

fn usd(text: &str) -> Picodollars {
    Picodollars::parse(text).expect("amount")
}

/// An answer metering `input_tokens` and reporting `cost` when one is given.
fn answer_with(noul: f64, input_tokens: u64, cost: Option<&str>) -> Reply {
    let cost = cost.map_or_else(String::new, |cost| format!(r#","cost":"{cost}""#));
    Reply::json(&format!(
        r#"{{"answers":{{"defect":{{"type":"noul","noul":{noul}}}}},"usage":{{"input_tokens":{input_tokens},"output_tokens":1{cost}}}}}"#
    ))
}

fn answer(noul: f64, cost: Option<&str>) -> Reply {
    answer_with(noul, 10, cost)
}

/// Server that serves the catalog to the first miss of one run, then `answers`.
fn server(answers: Vec<Reply>) -> MockServer {
    let catalog = [Reply::json(CATALOG)];
    MockServer::start(catalog.into_iter().chain(answers).collect())
}

/// What one `check --semantic` run reported, and everything its server has received.
struct Lint {
    findings: Vec<Finding>,
    report: SemanticReport,
    /// Total requests the server has seen, catalog reads included.
    requests: usize,
    /// JSON bodies of the inference requests the server has seen.
    posts: Vec<Value>,
}

impl Lint {
    /// `code location identity` of every finding, in report order.
    fn lines(&self) -> Vec<String> {
        let line = |finding: &Finding| {
            let (code, identity) = (&finding.code, &finding.identity);
            format!("{code} {} {identity}", finding.location_display())
        };
        self.findings.iter().map(line).collect()
    }

    /// Decoded request states, in dispatch order.
    fn states(&self) -> Vec<Value> {
        let state = |post: &Value| {
            serde_json::from_str(post["state"].as_str().expect("state")).expect("JSON state")
        };
        self.posts.iter().map(state).collect()
    }

    fn stop(&self) -> (IncompleteReason, &str, bool) {
        match &self.report.outcome {
            SemanticOutcome::Incomplete {
                reason,
                detail,
                billing_uncertain,
                ..
            } => (*reason, detail.as_str(), *billing_uncertain),
            SemanticOutcome::Complete => panic!("the run completed"),
        }
    }

    fn stop_context(&self) -> (Option<&SemanticFailureSite>, Option<usize>) {
        match &self.report.outcome {
            SemanticOutcome::Incomplete {
                failed_item,
                remaining_items,
                ..
            } => (failed_item.as_ref(), *remaining_items),
            SemanticOutcome::Complete => panic!("the run completed"),
        }
    }
}

/// A run's scope and Tier 3 flags.
struct Flags<'a> {
    files: &'a [&'a str],
    diff_base: Option<&'a str>,
    model: &'a str,
    cap: &'a str,
}

/// The free model under a zero cap over every target: what the context tests use.
const FREE_RUN: Flags<'static> = Flags {
    files: &[],
    diff_base: None,
    model: FREE,
    cap: "0",
};

fn paid(cap: &str) -> Flags<'_> {
    Flags {
        model: PAID,
        cap,
        ..FREE_RUN
    }
}

/// Lints `tree` under `config` through the pipeline of `doclint check --semantic`.
fn lint(tree: &TempTree, config: &str, server: &MockServer, flags: &Flags<'_>) -> Lint {
    let origin = server.origin();
    let execution = ExecutionFlags::parse(Some(flags.model), Some(flags.cap), Some(&origin));
    lint_with(
        tree,
        config,
        flags,
        &execution.expect("flags"),
        Some(server),
    )
}

fn lint_with(
    tree: &TempTree,
    config: &str,
    flags: &Flags<'_>,
    execution: &ExecutionFlags,
    server: Option<&MockServer>,
) -> Lint {
    let policy = CompiledPolicy::compile(config, tree.path()).expect("valid config");
    let files: Vec<String> = flags.files.iter().map(|&file| file.to_owned()).collect();
    let request = SelectionRequest {
        files: &files,
        diff_base: flags.diff_base,
    };
    let selection = Selection::select(tree.path(), &policy, request).expect("selection");
    let tier3 = Tier3 {
        setup: execution.setup(&policy.semantic),
        rules: active_rules(&policy, execution, flags.diff_base.is_some()).expect("models"),
        client: DecisionClient::new(None),
        diff_base: flags.diff_base,
    };
    let collected = collect_findings(tree.path(), &policy, selection, Some(&tier3)).expect("lint");
    let requests = server.map_or_default(MockServer::requests);
    let posted = requests.iter().filter_map(|request| {
        let (head, body) = request.split_once("\r\n\r\n")?;
        let post = head.starts_with("POST /api/v1/decisions ");
        post.then(|| serde_json::from_str(body).expect("JSON body"))
    });
    Lint {
        findings: collected.findings,
        report: collected.semantic.expect("semantic report"),
        posts: posted.collect(),
        requests: requests.len(),
    }
}

/// A `[[rules.semantic]]` table with the criteria every fixture shares.
fn rule(id: &str, keys: &str) -> String {
    format!(
        "[[rules.semantic]]\nid = '{id}'\n{keys}\ncriteria = {{ true = 'DEFECT', false = 'CLEAN' }}\n\n"
    )
}

/// A tree of `count` one-line documents and a `doc` rule over all of them.
fn documents(name: &str, count: usize) -> (TempTree, String) {
    let tree = TempTree::new(name);
    for number in 1..=count {
        tree.write(&format!("d{number}.md"), format!("Document {number}.\n"));
    }
    (tree, rule("tone", ""))
}

#[test]
fn doc_mode_sends_each_matched_document_whole_and_reports_at_the_boundary() {
    let tree = TempTree::new("sem-doc");
    tree.write("notes/a.md", "---\ntitle: A\n---\nBody A.\n");
    tree.write("notes/b.md", "Body B.\n");
    tree.write("notes/drafts/c.md", "Draft.\n");
    tree.write("other/d.md", "Elsewhere.\n");
    let config =
        "[[kinds]]\nname = 'drafts'\nfiles = ['notes/drafts/**']\nignore_rules = ['tone']\n\n"
            .to_owned()
            + &rule(
                "tone",
                "files = ['notes/**']\nseverity = 'warning'\nremedy = 'Soften it.'",
            );
    // A score of exactly one half is the defect; anything below it is clean.
    let server = server(vec![answer(0.5, None), answer(0.49, None)]);
    let run = lint(&tree, &config, &server, &FREE_RUN);

    // Serialization is deterministic: the mode tag, then the fields in declaration order.
    assert_eq!(
        run.posts[0]["state"],
        r#"{"mode":"doc","document":{"path":"notes/a.md","content":"---\ntitle: A\n---\nBody A.\n"}}"#
    );
    let whole = |path: &str, content: &str| json!({ "mode": "doc", "document": { "path": path, "content": content } });
    assert_eq!(
        run.states(),
        [
            whole("notes/a.md", "---\ntitle: A\n---\nBody A.\n"),
            whole("notes/b.md", "Body B.\n")
        ]
    );
    let question = &run.posts[0]["questions"]["defect"];
    assert_eq!(
        question["criteria"],
        json!({ "true": "DEFECT", "false": "CLEAN" })
    );
    assert_eq!(run.posts[0]["model"], FREE);
    assert!(
        question["instructions"]
            .as_str()
            .is_some_and(|text| text.contains("`document`"))
    );

    assert_eq!(run.lines(), ["tone notes/a.md semantic:doc:document"]);
    let finding = &run.findings[0];
    assert_eq!(
        (finding.severity, finding.position),
        (Severity::Warning, Position::Document)
    );
    assert_eq!(
        finding.message,
        "semantic rule `tone` judged this document defective: DEFECT"
    );
    // The header's remedy replaces the mode's own, which names the clean criterion.
    assert_eq!(finding.remedy, "Soften it.");
    assert!(run.report.outcome.is_complete());
    assert_eq!((run.report.cost.fresh, run.report.cost.replayed), (2, 0));
}

#[test]
fn linked_pair_mode_pairs_each_distinct_indexed_document_target_once() {
    let tree = TempTree::new("sem-linked");
    tree.write(
        "guides/g.md",
        "# Top\n\nSee [spec](../specs/api.html), [again](../specs/api.md#auth), [[plain]],\n\
         [self](#top), [img](../assets/pic.png), [vendored](../vendor/lib.md), and\n\
         [other](../other/o), [future](../specs/future.md).\n",
    );
    tree.write("specs/api.md", "# Auth\n");
    tree.write("specs/plain.md", "Plain.\n");
    tree.write("other/o.md", "Other.\n");
    tree.write("vendor/lib.md", "Vendored.\n");
    tree.write("assets/pic.png", "");
    let drift = rule(
        "spec-drift",
        "mode = 'linked_pair'\nfiles = ['guides/**']\ntargets = ['specs/api.md']",
    );
    let config = "[settings]\nextend_ignore = ['vendor/**']\n\
        link_extension_aliases = { '.html' = ['.md'] }\nlink_fallback_extensions = ['.md']\n\
        generated_targets = ['specs/future.md']\n"
        .to_owned()
        + &rule("pairs", "mode = 'linked_pair'\nfiles = ['guides/**']")
        + &drift.replace("DEFECT", "DRIFT");
    let verdicts = [0.9, 0.1, 0.1, 0.9].map(|noul| answer(noul, None));
    let run = lint(&tree, &config, &server(verdicts.into()), &FREE_RUN);

    let source = std::fs::read_to_string(tree.path().join("guides/g.md")).expect("source");
    let pair = |path: &str, content: &str| {
        json!({
            "mode": "linked_pair",
            "source": { "path": "guides/g.md", "content": source },
            "linked": { "path": path, "content": content },
        })
    };
    // Rule order, then first-link order. A repeated link, a link to the document itself,
    // an asset, an ignored file and an absent build output add nothing. `targets` narrows the second rule.
    assert_eq!(
        run.states(),
        [
            pair("specs/api.md", "# Auth\n"),
            pair("specs/plain.md", "Plain.\n"),
            pair("other/o.md", "Other.\n"),
            pair("specs/api.md", "# Auth\n"),
        ]
    );
    assert_eq!(
        run.posts[3]["questions"]["defect"]["criteria"]["true"],
        "DRIFT"
    );
    assert_eq!(
        run.lines(),
        [
            "pairs guides/g.md:3:5 semantic:linked_pair:specs/api.md",
            "spec-drift guides/g.md:3:5 semantic:linked_pair:specs/api.md",
        ]
    );
    assert_eq!(
        run.findings[0].message,
        "semantic rule `pairs` judged this document and the linked `specs/api.md` defective: DEFECT"
    );
    assert_eq!(
        run.findings[0].remedy,
        "Reconcile the two documents until this holds: CLEAN"
    );
}

#[test]
fn shared_entity_pair_mode_pairs_equal_typed_values_touching_a_target_once() {
    let tree = TempTree::new("sem-entity");
    let member = |file: &str, value: &str| {
        tree.write(
            file,
            format!("---\nteam: {value}\n---\n# {file}\n\n[v](../vendor/x.md#x)\n"),
        );
    };
    member("teams/a.md", "core");
    member("teams/b.md", "core");
    // YAML types stay distinct, and compound, blank, and null values name no entity.
    member("teams/c.md", "'1'");
    member("teams/d.md", "1");
    member("teams/e.md", "1");
    member("teams/f.md", "[core]");
    member("teams/g.md", "''");
    member("teams/h.md", "");
    tree.write("teams/i.md", "No frontmatter.\n");
    // Ignored, yet loaded for `LNK002` because the targets link into it.
    tree.write("vendor/x.md", "---\nteam: core\n---\n# X\n");
    let config = "[settings]\nextend_ignore = ['vendor/**']\n\n".to_owned()
        + &rule(
            "twins",
            "mode = 'shared_entity_pair'\nentity_field = 'team'\nfiles = ['teams/**', 'vendor/**']",
        );
    let flags = Flags {
        files: &["teams/b.md", "teams/d.md", "teams/e.md"],
        ..FREE_RUN
    };
    let server = server(vec![answer(0.9, None), answer(0.9, None)]);
    let run = lint(&tree, &config, &server, &flags);

    let states = run.states();
    let paths = |state: &Value| {
        let documents = state["documents"].as_array().expect("documents");
        let paths = documents
            .iter()
            .map(|doc| doc["path"].as_str().expect("path"));
        paths.map(str::to_owned).collect::<Vec<_>>()
    };
    // Both documents in path order, whichever member is the target.
    assert_eq!(
        states.iter().map(paths).collect::<Vec<_>>(),
        [["teams/a.md", "teams/b.md"], ["teams/d.md", "teams/e.md"]]
    );
    assert_eq!(
        (&states[0]["mode"], &states[0]["entity_field"]),
        (&json!("shared_entity_pair"), &json!("team"))
    );
    assert_eq!(
        states[0]["documents"][0]["content"],
        "---\nteam: core\n---\n# teams/a.md\n\n[v](../vendor/x.md#x)\n"
    );
    // Reported on the first member that is a lint target, naming the other one.
    assert_eq!(
        run.lines(),
        [
            "twins teams/b.md semantic:shared_entity_pair:teams/a.md",
            "twins teams/d.md semantic:shared_entity_pair:teams/e.md",
        ]
    );
    assert_eq!(
        run.findings[0].message,
        "semantic rule `twins` judged this document and `teams/a.md`, which share `team`, \
         defective: DEFECT"
    );
    assert_eq!(
        run.findings[0].remedy,
        "Reconcile the two documents until this holds: CLEAN"
    );
}

#[test]
fn claim_citation_mode_sends_each_claim_unit_with_each_document_it_cites() {
    let tree = TempTree::new("sem-claims");
    let intro =
        "Intro cites [one](../src/one.md), [one again](../src/one.md), and [two](../src/two.md).";
    let bullet = "- Bullet cites [[one]].";
    let nested = "- Nested cites [two](../src/two.md).";
    tree.write(
        "papers/p.md",
        format!(
            "{intro}\n\n{bullet}\n  {nested}\n\n# Heading links [three](../src/three.md)\n\n\
             `[code](../src/one.md)` is code.\n\n{intro}\n"
        ),
    );
    tree.write("src/one.md", "One.\n");
    tree.write("src/two.md", "Two.\n");
    // Linked from a heading only, which is no claim unit: an unreadable file proves
    // that it is never opened.
    tree.write("src/three.md", [0xff, 0xfe]);
    let config = "[settings]\ninclude = ['papers/**']\n\n".to_owned()
        + &rule("cited", "mode = 'claim_citation'");
    let verdicts = [0.9, 0.1, 0.1, 0.9].map(|noul| answer(noul, None));
    let run = lint(&tree, &config, &server(verdicts.into()), &FREE_RUN);

    let cited = |claim: &str, path: &str, content: &str| {
        json!({
            "mode": "claim_citation",
            "path": "papers/p.md",
            "claim": claim,
            "cited": { "path": path, "content": content },
        })
    };
    // One request per unit and distinct cited document; a nested bullet is its own unit.
    assert_eq!(
        run.states(),
        [
            cited(intro, "src/one.md", "One.\n"),
            cited(intro, "src/two.md", "Two.\n"),
            cited(bullet, "src/one.md", "One.\n"),
            cited(nested, "src/two.md", "Two.\n"),
        ]
    );
    // The repeated paragraph is a separate occurrence with the same identity, and its
    // two decisions replay from the cache the first occurrence filled.
    let subject = |claim: &str, path: &str| digest(&[claim, path]);
    assert_eq!(
        run.lines(),
        [
            format!(
                "cited papers/p.md:1:1 semantic:claim_citation:{}",
                subject(intro, "src/one.md")
            ),
            format!(
                "cited papers/p.md:4:3 semantic:claim_citation:{}",
                subject(nested, "src/two.md")
            ),
            format!(
                "cited papers/p.md:10:1 semantic:claim_citation:{}",
                subject(intro, "src/one.md")
            ),
        ]
    );
    assert_eq!((run.report.cost.fresh, run.report.cost.replayed), (4, 2));
    assert_eq!(
        run.findings[1].message,
        "semantic rule `cited` judged the claim `- Nested cites [two](../src/two.md).` citing \
         `src/two.md` defective: DEFECT"
    );
    assert_eq!(
        run.findings[1].remedy,
        "Correct the claim or its citation until this holds: CLEAN"
    );
}

#[test]
fn diff_mode_sends_each_hunk_and_identifies_it_by_content_not_by_line() {
    let tree = TempTree::repo("sem-diff");
    let lines = |prefix: &str, changed: &[usize]| {
        let line = |number: usize| {
            let suffix = if changed.contains(&number) {
                " changed"
            } else {
                ""
            };
            format!("line {number}{suffix}\n")
        };
        prefix.to_owned() + &(1..=20).map(line).collect::<String>()
    };
    tree.write("log/a.md", lines("", &[]));
    tree.write("log/same.md", "Unchanged.\n");
    tree.commit_all("base");
    tree.git(&["tag", "base"]);
    tree.write("log/a.md", lines("", &[2]));
    tree.commit_all("committed change");
    tree.write("log/a.md", lines("", &[2, 16]));
    tree.write("log/new.md", "Fresh.\n");
    let config = rule("change", "mode = 'diff'\nfiles = ['log/**']");
    let verdicts = [0.1, 0.9, 0.1].map(|noul| answer(noul, None));
    let moved = [Reply::json(CATALOG), answer(0.1, None), answer(0.9, None)];
    let server = server(verdicts.into_iter().chain(moved).collect());
    let flags = Flags {
        diff_base: Some("base"),
        ..FREE_RUN
    };

    // Without a diff base the rule assembles nothing, so nothing is read or sent.
    let idle = lint(&tree, &config, &server, &FREE_RUN);
    assert!(idle.report.outcome.is_complete() && idle.findings.is_empty());
    assert_eq!(idle.requests, 0);

    let run = lint(&tree, &config, &server, &flags);
    let paths = ["log/a.md", "log/new.md"].map(|path| RepoPath::parse(path).expect("path"));
    let git = GitContext::require(tree.path()).expect("git");
    let hunks = git.diff_hunks("base", &paths).expect("hunks");
    let expected: Vec<Value> = hunks
        .iter()
        .flat_map(|(path, hunks)| hunks.iter().map(move |hunk| (path, hunk)))
        .map(|(path, hunk)| {
            let comparison = hunk.comparison.as_str();
            json!({ "mode": "diff", "path": path, "comparison": comparison, "patch": hunk.patch })
        })
        .collect();
    // The exact patch of every hunk, in Git helper order; the unchanged file has none.
    assert_eq!(run.states(), expected);
    let comparisons: Vec<&Value> = expected.iter().map(|state| &state["comparison"]).collect();
    assert_eq!(comparisons, ["committed", "unstaged", "untracked"]);

    let unstaged = &hunks[&paths[0]][1];
    let (header, body) = unstaged.patch.split_once('\n').expect("hunk header");
    assert!(header.starts_with("@@ -13,7 +13,7 @@"), "{header}");
    let identity = format!(
        "change log/a.md semantic:diff:{}",
        digest(&["unstaged", body])
    );
    assert_eq!(run.lines(), [identity.as_str()]);
    assert_eq!(run.findings[0].position, Position::Document);
    assert_eq!(
        run.findings[0].message,
        "semantic rule `change` judged the unstaged change `@@ -13,7 +13,7 @@` defective: DEFECT; \
         added text: \"line 16 changed\""
    );
    assert_eq!(
        run.findings[0].remedy,
        "Amend the change until this holds: CLEAN"
    );

    // Lines added above move the hunk: it is a new request, and the same finding.
    tree.write("log/a.md", lines("above\nabove\nabove\n", &[2, 16]));
    let config = rule(
        "change",
        "mode = 'diff'\nfiles = ['log/**']\nmessage = 'Not allowed.'",
    );
    let again = lint(&tree, &config, &server, &flags);
    assert_eq!(again.posts.len(), 5);
    assert!(
        again.posts[4]["state"]
            .as_str()
            .is_some_and(|state| state.contains("@@ -13,7 +16,7 @@"))
    );
    assert_eq!(again.lines(), [identity.as_str()]);
    // A configured message keeps the quote.
    assert_eq!(
        again.findings[0].message,
        "Not allowed; added text: \"line 16 changed\""
    );
    assert_eq!(
        (again.report.cost.fresh, again.report.cost.replayed),
        (2, 2)
    );
}

/// `source -> peer` of every pair or citation the server was asked about, in order.
fn judged_links(run: &Lint) -> Vec<String> {
    let link = |state: Value| match state["mode"].as_str() {
        Some("linked_pair") => (state["source"]["path"].clone(), state["linked"].clone()),
        Some("claim_citation") => (state["path"].clone(), state["cited"].clone()),
        mode => panic!("unexpected mode {mode:?}"),
    };
    let links = run.states().into_iter().map(link);
    links
        .map(|(source, peer)| {
            let name = |path: &Value| path.as_str().expect("path").to_owned();
            format!("{} -> {}", name(&source), name(&peer["path"]))
        })
        .collect()
}

/// A committed source linking to two destinations, and a page linking to neither.
fn linked_tree(name: &str) -> TempTree {
    let tree = TempTree::repo(name);
    tree.write(
        "a.md",
        "Limit 5, see [b](b.md).\n\nRate 7, see [c](c.md).\n",
    );
    tree.write("b.md", "Limit 5.\n");
    tree.write("c.md", "Rate 7.\n");
    tree.write("other.md", "Unrelated.\n");
    tree.commit_all("base");
    tree
}

const SINCE_HEAD: Flags<'static> = Flags {
    diff_base: Some("HEAD"),
    ..FREE_RUN
};

#[test]
fn a_link_is_judged_once_when_either_of_its_ends_changed() {
    for mode in ["linked_pair", "claim_citation"] {
        // The `doc` rule shows that an unchanged source is read for the link rule only.
        let config = rule("agree", &format!("mode = '{mode}'"))
            + &rule("tone", "mode = 'doc'\nfiles = ['a.md']");
        for (changed, expected) in [
            (&["b.md"][..], &["a.md -> b.md"][..]),
            (&["a.md"], &["a.md -> b.md", "a.md -> c.md"]),
            (&["a.md", "b.md"], &["a.md -> b.md", "a.md -> c.md"]),
            (&["other.md"], &[]),
        ] {
            let tree = linked_tree("sem-diff-links");
            for &file in changed {
                let text = std::fs::read_to_string(tree.path().join(file)).expect("text");
                tree.write(file, text + "\nEdited.\n");
            }
            let source_changed = changed.contains(&"a.md");
            let count = expected.len() + usize::from(source_changed);
            let server = server((0..count).map(|_| answer(0.9, None)).collect());
            let mut run = lint(&tree, &config, &server, &SINCE_HEAD);
            let tones = run.lines().iter().filter(|l| l.starts_with("tone")).count();
            assert_eq!(tones, usize::from(source_changed), "{mode} {changed:?}");
            assert!(run.report.outcome.is_complete(), "{mode} {changed:?}");
            // The `doc` rule comes last, so its one request ends the full log.
            assert_eq!(run.posts.len(), count, "{mode} {changed:?}");
            run.posts.truncate(expected.len());
            assert_eq!(judged_links(&run), expected, "{mode} {changed:?}");
        }
    }
}

#[test]
fn a_changed_destination_replays_the_decision_and_repeats_the_finding_of_a_full_check() {
    let tree = linked_tree("sem-diff-replay");
    tree.write("b.md", "Limit 9.\n");
    let config = rule("pair", "mode = 'linked_pair'") + &rule("cited", "mode = 'claim_citation'");
    let server = server((0..4).map(|_| answer(0.9, None)).collect());
    let full = lint(&tree, &config, &server, &FREE_RUN);
    assert_eq!(full.findings.len(), 4);

    let scoped = lint(&tree, &config, &server, &SINCE_HEAD);
    assert_eq!(
        (scoped.report.cost.fresh, scoped.report.cost.replayed),
        (0, 2)
    );
    let of_b = [
        format!(
            "cited a.md:1:1 semantic:claim_citation:{}",
            digest(&["Limit 5, see [b](b.md).", "b.md"])
        ),
        "pair a.md:1:14 semantic:linked_pair:b.md".to_owned(),
    ];
    assert_eq!(scoped.lines(), of_b);
    assert!(of_b.iter().all(|line| full.lines().contains(line)));
}

#[test]
fn a_changed_destination_reaches_only_sources_and_peers_the_run_and_rule_allow() {
    let kind = "[[kinds]]\nname = 'quiet'\nfiles = ['a.md']\nignore_rules = ['agree']\n\n";
    let pair = "mode = 'linked_pair'";
    let judged = |files: &[&str], prefix: &str, keys: &str, deleted: bool| {
        let tree = linked_tree("sem-diff-scope");
        if deleted {
            std::fs::remove_file(tree.path().join("b.md")).expect("delete");
        } else {
            tree.write("b.md", "Limit 9.\n");
        }
        let flags = Flags {
            files,
            ..SINCE_HEAD
        };
        let config = prefix.to_owned() + &rule("agree", keys);
        judged_links(&lint(
            &tree,
            &config,
            &server(vec![answer(0.1, None)]),
            &flags,
        ))
    };
    let link = ["a.md -> b.md"];
    // `--file` and `include` bound the source a finding lands in, not the destination.
    assert_eq!(judged(&["a.md"], "", pair, false), link);
    let narrow = "[settings]\ninclude = ['a.md']\n\n";
    assert_eq!(judged(&[], narrow, pair, false), link);

    let none = [""; 0];
    assert_eq!(judged(&["b.md"], "", pair, false), none);
    assert_eq!(judged(&[], kind, pair, false), none);
    let other_source = format!("{pair}\nfiles = ['other.md', 'b.md']");
    assert_eq!(judged(&[], "", &other_source, false), none);
    let other_target = format!("{pair}\ntargets = ['c.md']");
    assert_eq!(judged(&[], "", &other_target, false), none);
    let ignored = "[settings]\nextend_ignore = ['b.md']\n\n";
    assert_eq!(judged(&[], ignored, pair, false), none);
    assert_eq!(judged(&[], "", pair, true), none);
}

#[test]
fn a_changed_destination_over_budget_stops_before_dispatch() {
    let tree = linked_tree("sem-diff-budget");
    tree.write("b.md", "Limit 9.\n");
    let flags = Flags {
        diff_base: Some("HEAD"),
        ..paid("0.003099999999")
    };
    let config = rule("agree", "mode = 'linked_pair'");
    let run = lint(&tree, &config, &server(vec![]), &flags);
    assert_eq!((run.requests, run.posts.len()), (1, 0));
    assert_eq!(run.stop().0, IncompleteReason::BudgetExhausted);
    let (site, remaining) = run.stop_context();
    let site = site.expect("failure site");
    assert_eq!(
        (site.file.as_str(), site.subject.as_str(), remaining),
        ("a.md", "b.md", Some(1))
    );
}

#[test]
fn a_request_is_reserved_at_the_catalog_worst_case_before_it_is_sent() {
    // Exact fit: the reservation equals the cap, and the metered surplus is released.
    let (tree, config) = documents("sem-budget-fit", 1);
    let run = lint(
        &tree,
        &config,
        &server(vec![answer(0.9, None)]),
        &paid("0.0031"),
    );
    assert!(run.report.outcome.is_complete());
    let settled = Accounting {
        max_cost_usd: usd("0.0031"),
        replayed: 0,
        fresh: 1,
        catalog_cost_usd: usd(METERED),
        // The answer reported no cost, which is not a cost of zero.
        reported_cost: ReportedCost::Partial {
            total_usd: usd("0"),
            omitted_responses: 1,
        },
        settled_usd: usd(METERED),
        unresolved_reservation_usd: None,
    };
    assert_eq!(run.report.cost, settled);

    // One picodollar short: the catalog is read, and no request is sent.
    let (tree, config) = documents("sem-budget-short", 1);
    let run = lint(&tree, &config, &server(vec![]), &paid("0.003099999999"));
    assert_eq!((run.requests, run.posts.len()), (1, 0));
    let detail = "the next request may cost up to 0.0031 USD, but 0.003099999999 USD of \
                  `--max-cost 0.003099999999` is left; raise `--max-cost`, \
                  or `max_cost` in `[settings.semantic]`, to finish";
    assert_eq!(
        run.stop(),
        (IncompleteReason::BudgetExhausted, detail, false)
    );
    assert_eq!(
        (run.report.cost.fresh, run.report.cost.settled_usd),
        (0, usd("0"))
    );

    // A reported cost above the catalog cost is what is charged, and what is left of
    // the cap no longer covers a second worst case: the run stops with its first finding.
    let (tree, config) = documents("sem-budget-cumulative", 2);
    let server = server(vec![answer(0.9, Some("0.0005"))]);
    let run = lint(&tree, &config, &server, &paid("0.0032"));
    assert_eq!((run.requests, run.posts.len()), (2, 1));
    assert_eq!(run.lines(), ["tone d1.md semantic:doc:document"]);
    assert_eq!(run.stop().0, IncompleteReason::BudgetExhausted);
    assert!(
        run.stop().1.contains("but 0.0027 USD of"),
        "{:?}",
        run.stop()
    );
    let (site, remaining) = run.stop_context();
    assert_eq!(remaining, Some(1));
    assert_eq!(
        site,
        Some(&SemanticFailureSite {
            rule: crate::rules::CustomRuleId::parse("tone").expect("rule"),
            file: RepoPath::parse("d2.md").expect("path"),
            position: Position::Document,
            mode: crate::config::SemanticMode::Doc,
            subject: "document".to_owned(),
        })
    );
    let cost = run.report.cost;
    assert_eq!(
        (cost.catalog_cost_usd, cost.settled_usd),
        (usd(METERED), usd("0.0005"))
    );
    let reported = ReportedCost::Complete {
        total_usd: usd("0.0005"),
    };
    assert_eq!(cost.reported_cost, reported);
}

#[test]
fn reported_costs_are_summed_apart_from_omitted_ones_and_a_warm_run_is_free() {
    let (tree, config) = documents("sem-budget-reported", 3);
    let answers = vec![
        answer(0.9, Some("0.0002")),
        answer(0.1, None),
        answer(0.1, Some("0.00005")),
    ];
    let server = server(answers);
    let cold = lint(&tree, &config, &server, &paid("0.01"));
    assert!(cold.report.outcome.is_complete());
    assert_eq!((cold.requests, cold.posts.len()), (4, 3));
    let cost = cold.report.cost;
    assert_eq!((cost.fresh, cost.catalog_cost_usd), (3, usd("0.000336")));
    let partial = ReportedCost::Partial {
        total_usd: usd("0.00025"),
        omitted_responses: 1,
    };
    assert_eq!(cost.reported_cost, partial);
    // Per request, the greater of the catalog cost and the reported cost.
    assert_eq!(cost.settled_usd, usd("0.000424"));
    assert_eq!(
        cost.to_string(),
        "3 fresh, 0 replayed; settled 0.000424 USD of --max-cost 0.01 USD (catalog 0.000336 USD; \
         reported 0.00025 USD, 1 response(s) reported no cost)"
    );

    // When every answer reports its cost, the total is complete.
    let (other, same) = documents("sem-budget-reported-all", 2);
    let both = vec![answer(0.1, Some("0.0002")), answer(0.1, Some("0.0003"))];
    let all = lint(&other, &same, &self::server(both), &paid("0.01"));
    let complete = ReportedCost::Complete {
        total_usd: usd("0.0005"),
    };
    assert_eq!(all.report.cost.reported_cost, complete);

    // Every decision replays: no credential, catalog read, reservation, or request,
    // even under a zero cap.
    let warm = lint(&tree, &config, &server, &paid("0"));
    assert!(warm.report.outcome.is_complete());
    assert_eq!(warm.requests, 4);
    assert_eq!(warm.lines(), cold.lines());
    let cost = warm.report.cost;
    assert_eq!((cost.fresh, cost.replayed), (0, 3));
    assert_eq!(
        (cost.reported_cost, cost.settled_usd),
        (ReportedCost::NoFreshCalls, usd("0"))
    );
}

#[test]
fn a_finding_keeps_its_score_when_replayed_and_when_the_run_stops() {
    let (tree, _) = documents("sem-scores", 3);
    let config = rule("tone", "message = 'Too harsh.'");
    let server = server(vec![
        answer(0.51, None),
        answer(0.97, None),
        Reply::status(502, ""),
        Reply::json(CATALOG),
        answer(0.499, None),
    ]);
    let scores = |run: &Lint| -> Vec<Option<f64>> {
        assert!(run.findings.iter().all(|it| it.message() == "Too harsh."));
        run.findings.iter().map(Finding::score).collect()
    };
    let stopped = lint(&tree, &config, &server, &FREE_RUN);
    assert_eq!(stopped.stop().0, IncompleteReason::UpstreamError);
    assert_eq!(scores(&stopped), [Some(0.51), Some(0.97)]);

    let rerun = lint(&tree, &config, &server, &FREE_RUN);
    let cost = &rerun.report.cost;
    assert_eq!((cost.fresh, cost.replayed), (1, 2));
    assert_eq!(rerun.findings, stopped.findings);
}

#[test]
fn a_model_without_a_cost_bound_or_a_credential_stops_before_any_request() {
    for (model, needle) in [
        ("local/unbounded", "no context length"),
        ("local/unpriced", "no usable price"),
        ("local/huge", "too large to represent"),
        ("local/absent", "does not list this model"),
    ] {
        let (tree, config) = documents("sem-budget-unpriced", 1);
        let flags = Flags {
            model,
            cap: "1000",
            ..FREE_RUN
        };
        let run = lint(&tree, &config, &server(vec![]), &flags);
        assert_eq!((run.requests, run.posts.len()), (1, 0), "{model}");
        let (reason, detail, billing_uncertain) = run.stop();
        assert_eq!(
            (reason, billing_uncertain),
            (IncompleteReason::PreconditionFailed, false)
        );
        assert!(
            detail.starts_with("decision request not sent: ") && detail.contains(needle),
            "{detail}"
        );
        assert!(run.findings.is_empty() && run.report.cost.unresolved_reservation_usd.is_none());
    }

    // OpenRouter inference needs a key, which is checked before the catalog is read.
    let (tree, config) = documents("sem-budget-keyless", 1);
    let openrouter = ExecutionFlags::parse(Some(FREE), None, None).expect("flags");
    let run = lint_with(&tree, &config, &FREE_RUN, &openrouter, None);
    let detail = "decision request not sent: OpenRouter inference needs an API key; run \
                  `doclint auth login` or set `OPENROUTER_API_KEY`";
    assert_eq!(
        run.stop(),
        (IncompleteReason::PreconditionFailed, detail, false)
    );
}

#[test]
fn an_answer_that_contradicts_its_bound_or_never_arrives_is_uncertain_and_final() {
    let uncertain = |name: &str, flags: &Flags<'_>, reply: Reply, reserved: &str| {
        let (tree, config) = documents(name, 2);
        let server = server(vec![reply]);
        let run = lint(&tree, &config, &server, flags);
        // One request: the second document is never sent, and nothing is retried.
        assert_eq!((run.requests, run.posts.len()), (2, 1), "{name}");
        assert!(run.findings.is_empty() && run.stop().2, "{name}");
        let cost = run.report.cost;
        assert_eq!(
            (cost.fresh, cost.unresolved_reservation_usd),
            (0, Some(usd(reserved)))
        );
        // Whatever came back was not cached: a rerun has to ask again.
        let stored = std::fs::read_to_string(tree.path().join(CACHE_FILE));
        assert!(stored.is_err(), "{name}");
        (run.stop().0, run.stop().1.to_owned())
    };

    // A free model that reports a charge, and a metered model that exceeds its window.
    let charged = answer(0.9, Some("0.01"));
    let (reason, detail) = uncertain("sem-contradicted-cost", &FREE_RUN, charged, "0");
    assert_eq!(reason, IncompleteReason::UpstreamError);
    assert!(detail.contains("metered more than the 0 USD"), "{detail}");
    let oversized = answer_with(0.9, 1001, None);
    let (reason, _) = uncertain("sem-contradicted-tokens", &paid("1"), oversized, "0.0031");
    assert_eq!(reason, IncompleteReason::UpstreamError);
    let (reason, detail) = uncertain("sem-dropped", &paid("1"), Reply::Disconnect, "0.0031");
    assert_eq!(reason, IncompleteReason::TransportError);
    assert!(detail.ends_with("(it was not retried and may have been billed)"));

    // Mid-run HTTP 502 names the failing document and remaining count and blames upstream,
    // never credentials.
    let (tree, config) = documents("sem-http-502", 3);
    let server = server(vec![
        answer(0.1, None),
        Reply::status(502, "gateway BODYSENTINEL"),
    ]);
    let run = lint(&tree, &config, &server, &FREE_RUN);
    let (reason, detail, billing_uncertain) = run.stop();
    assert_eq!(
        (reason, billing_uncertain),
        (IncompleteReason::UpstreamError, true)
    );
    assert!(
        detail.contains("HTTP 502")
            && detail.contains("upstream provider or server error")
            && !detail.contains("credential")
            && !detail.contains("BODYSENTINEL"),
        "{detail}"
    );
    let (site, remaining) = run.stop_context();
    assert_eq!(remaining, Some(2));
    assert_eq!(
        site,
        Some(&SemanticFailureSite {
            rule: crate::rules::CustomRuleId::parse("tone").expect("rule"),
            file: RepoPath::parse("d2.md").expect("path"),
            position: Position::Document,
            mode: crate::config::SemanticMode::Doc,
            subject: "document".to_owned(),
        })
    );
}

#[test]
fn a_corrupt_cache_stops_the_run_before_anything_is_sent() {
    let (tree, config) = documents("sem-cache-corrupt", 2);
    tree.write(CACHE_FILE, "not a record\n");
    let run = lint(&tree, &config, &server(vec![]), &paid("1"));
    assert_eq!(run.requests, 0);
    let (reason, detail, billing_uncertain) = run.stop();
    assert_eq!(
        (reason, billing_uncertain),
        (IncompleteReason::PreconditionFailed, false)
    );
    assert!(
        detail.contains("invalid record on line 1; delete the file"),
        "{detail}"
    );
    assert_eq!(run.stop_context(), (None, Some(2)));
}

#[cfg(unix)]
#[test]
fn a_decision_that_cannot_be_cached_is_kept_and_ends_the_run_without_resending() {
    use std::fs::{Permissions, create_dir, set_permissions};
    use std::os::unix::fs::PermissionsExt;

    let (tree, config) = documents("sem-cache-unwritable", 2);
    // A missing cache file reads as empty, and its directory cannot be created.
    let locked = tree.path().join(".doclint");
    create_dir(&locked).expect("cache parent");
    set_permissions(&locked, Permissions::from_mode(0o555)).expect("read-only");
    let run = lint(&tree, &config, &server(vec![answer(0.9, None)]), &paid("1"));
    set_permissions(&locked, Permissions::from_mode(0o755)).expect("writable");

    assert_eq!((run.requests, run.posts.len()), (2, 1));
    assert_eq!(run.lines(), ["tone d1.md semantic:doc:document"]);
    let (reason, detail, billing_uncertain) = run.stop();
    assert_eq!(
        (reason, billing_uncertain),
        (IncompleteReason::PreconditionFailed, false)
    );
    assert!(detail.contains("the decision was kept"), "{detail}");
    let cost = run.report.cost;
    assert_eq!((cost.fresh, cost.settled_usd), (1, usd(METERED)));
    assert_eq!(cost.unresolved_reservation_usd, None);
    let (site, remaining) = run.stop_context();
    assert_eq!(remaining, Some(1));
    assert_eq!(
        site,
        Some(&SemanticFailureSite {
            rule: crate::rules::CustomRuleId::parse("tone").expect("rule"),
            file: RepoPath::parse("d1.md").expect("path"),
            position: Position::Document,
            mode: crate::config::SemanticMode::Doc,
            subject: "document".to_owned(),
        })
    );

    // When cache write fails on the final item, the decision is kept and 0 items remain.
    let (single, config) = documents("sem-cache-unwritable-last", 1);
    let locked = single.path().join(".doclint");
    create_dir(&locked).expect("cache parent");
    set_permissions(&locked, Permissions::from_mode(0o555)).expect("read-only");
    let run = lint(
        &single,
        &config,
        &server(vec![answer(0.9, None)]),
        &paid("1"),
    );
    set_permissions(&locked, Permissions::from_mode(0o755)).expect("writable");
    assert_eq!(run.stop_context().1, Some(0));
    assert_eq!(
        run.stop_context().0.map(|site| site.file.as_str()),
        Some("d1.md")
    );
}

#[test]
fn execution_flags_are_validated_without_echoing_them() {
    let rejected = |model, cap, endpoint| {
        ExecutionFlags::parse(Some(model), cap, endpoint).expect_err("rejected")
    };
    assert!(matches!(
        rejected("claude-max/judge", None, None),
        SetupError::Model(_)
    ));
    // A limit is never rounded up, so a finer amount than a picodollar is refused.
    for cap in ["0.0000000000001", "-1", "1e30", "ten"] {
        assert_eq!(rejected(PAID, Some(cap), None), SetupError::MaxCost);
    }
    for origin in [
        "https://decisions.example.com",
        "https://user:SECRETSENTINEL@localhost",
    ] {
        let shown = rejected(PAID, None, Some(origin)).to_string();
        assert!(shown.starts_with("invalid `--endpoint`: "), "{shown}");
        assert!(!shown.contains("SECRETSENTINEL") && !shown.contains("example.com"));
    }
}

#[test]
fn a_flag_wins_over_the_rule_which_wins_over_the_settings() {
    let settings = "[settings.semantic]\nmodel = 'local/default'\nmax_cost = '0.25'\n\n";
    let rules = rule("own", "model = 'local/own'") + &rule("plain", "");
    let models = |config: &str, flag: Option<&str>| -> Vec<String> {
        let policy = crate::config::compile_for_test(config).expect("config");
        let flags = ExecutionFlags::parse(flag, None, None).expect("flags");
        let active = active_rules(&policy, &flags, false).expect("models");
        active.iter().map(|it| it.model().to_string()).collect()
    };
    let config = settings.to_owned() + &rules;
    assert_eq!(models(&config, None), ["local/own", "local/default"]);
    assert_eq!(models(&config, Some(PAID)), [PAID, PAID]);
    assert_eq!(models(&rules, Some(PAID)), [PAID, PAID]);

    // Only a rule that runs needs a model: this `diff` rule gets one with `--diff-base`.
    let dormant = rule("own", "model = 'local/own'") + &rule("change", "mode = 'diff'");
    assert_eq!(models(&dormant, None), ["local/own"]);
    let policy = crate::config::compile_for_test(&dormant).expect("config");
    let flags = ExecutionFlags::parse(None, None, None).expect("flags");
    let missing = active_rules(&policy, &flags, true).expect_err("no model");
    assert!(missing.to_string().contains("rule `change`"), "{missing}");

    let setup = |config: &str, cap, endpoint| {
        let policy = crate::config::compile_for_test(config).expect("config");
        let flags = ExecutionFlags::parse(None, cap, endpoint).expect("flags");
        flags.setup(&policy.semantic)
    };
    let default = setup("", None, None);
    assert_eq!(
        (default.cap, default.endpoint),
        (usd("0"), Endpoint::openrouter())
    );
    assert_eq!(setup(settings, None, None).cap, usd("0.25"));
    let local = setup(settings, Some("0.01"), Some("http://LOCALHOST:8080/"));
    assert_eq!(
        (local.cap, local.endpoint.origin()),
        (usd("0.01"), "http://localhost:8080")
    );
}

#[test]
fn rules_with_different_models_share_one_catalog_read_and_one_cap() {
    // One paid request costs 0.000112 and reserves 0.0031, so 0.0032 covers one of them
    // and leaves too little for the first request of the other paid model.
    let tree = TempTree::new("sem-two-models");
    tree.write("a.md", "One.\n");
    let config = "[settings.semantic]\nmodel = 'local/paid'\nmax_cost = '0.0032'\n\n".to_owned()
        + &rule("first", "")
        + &rule("free", "model = 'local/free'")
        + &rule("last", "mode = 'linked_pair'\nmodel = 'local/paid-too'");
    tree.write("b.md", "[a](a.md)\n");
    let server = server(vec![answer(0.1, None), answer(0.1, None)]);
    let execution = ExecutionFlags::parse(None, None, Some(&server.origin())).expect("flags");
    let only_b = Flags {
        files: &["b.md"],
        ..FREE_RUN
    };
    let run = lint_with(&tree, &config, &only_b, &execution, Some(&server));
    let models: Vec<&str> = run
        .posts
        .iter()
        .map(|post| post["model"].as_str().expect("model"))
        .collect();
    assert_eq!(models, [PAID, FREE]);
    // One catalog read and the two decisions; the third request does not fit the cap.
    assert_eq!(run.requests, 3);
    assert_eq!(run.stop().0, IncompleteReason::BudgetExhausted);
    assert_eq!(run.report.cost.settled_usd, usd(METERED));
}

#[test]
fn rubric_labels_are_one_per_file_and_a_defect_settles_a_case() {
    use crate::diagnostic::{RubricLabel, RubricObserved};
    use rubric::{check_diff_base, labels};

    let owned = |paths: &[&str]| {
        paths
            .iter()
            .map(|&path| path.to_owned())
            .collect::<Vec<_>>()
    };
    let (pass, fail) = (owned(&["b.md", "./a.md"]), owned(&["c.md"]));
    let cases = labels(&pass, &fail).expect("labels");
    let labeled: Vec<_> = cases
        .iter()
        .map(|(path, label)| (path.as_str(), *label))
        .collect();
    let (clean, defective) = (RubricLabel::Pass, RubricLabel::Fail);
    assert_eq!(
        labeled,
        [("a.md", clean), ("b.md", clean), ("c.md", defective)]
    );
    assert_eq!(labels(&pass, &[]), Err(RubricError::MissingLabel));
    let twice = labels(&pass, &owned(&["docs/../a.md"])).expect_err("duplicate");
    assert_eq!(
        twice.to_string(),
        "case `a.md` is given more than once; label each file once"
    );
    let outside = labels(&pass, &owned(&["../x.md"])).expect_err("outside the root");
    assert!(matches!(outside, RubricError::InvalidCase { .. }));

    let config = rule("tone", "") + &rule("change", "mode = 'diff'");
    let policy = crate::config::compile_for_test(&config).expect("config");
    let (_, tone) = rubric::find_rule(&policy, "tone").expect("semantic rule");
    let (_, change) = rubric::find_rule(&policy, "change").expect("semantic rule");
    assert_eq!(check_diff_base(tone, None), Ok(()));
    assert_eq!(check_diff_base(change, Some("main")), Ok(()));
    assert_eq!(
        check_diff_base(change, None),
        Err(RubricError::NeedsDiffBase)
    );
    let unexpected = check_diff_base(tone, Some("main")).expect_err("non-diff rule");
    assert!(unexpected.to_string().contains("this rule has mode `doc`"));
    for (id, error) in [
        ("LNK001", RubricError::NotSemantic("LNK001".to_owned())),
        ("nope", RubricError::UnknownRule("nope".to_owned())),
    ] {
        assert_eq!(rubric::find_rule(&policy, id).map(|_| ()), Err(error));
    }

    // Three one-item cases with the run stopped after the second: the third is
    // unfinished, not passed.
    let model = ModelId::parse(FREE).expect("model");
    let paths = ["a.md", "b.md", "c.md"].map(|path| RepoPath::parse(path).expect("path"));
    let item = |file| context::Item {
        rule: tone,
        model: &model,
        file,
        also: None,
        position: Position::Document,
        subject: "document".to_owned(),
        input: context::Input::Diff {
            path: file,
            comparison: "unstaged",
            patch: "",
        },
    };
    let items: Vec<_> = paths.iter().map(item).collect();
    let score = |value| Score::new(value).expect("score");
    let compared = rubric::compare(&cases, &items, &[score(0.1), score(0.9)]);
    let observed: Vec<_> = compared
        .iter()
        .map(|case| (case.observed, case.items, case.defects, case.max_score()))
        .collect();
    assert_eq!(
        observed,
        [
            (RubricObserved::Pass, 1, 0, Some(score(0.1))),
            (RubricObserved::Fail, 1, 1, Some(score(0.9))),
            (RubricObserved::Unfinished, 1, 0, None),
        ]
    );
    assert_eq!(compared[2].scores, []);
}

fn run_rubric_json(
    tree: &TempTree,
    rule_id: &str,
    pass: &[&str],
    fail: &[&str],
    server: &MockServer,
) -> (std::process::ExitCode, Value) {
    let options = crate::RubricOptions {
        root: tree.path().to_path_buf(),
        config: None,
        rule: rule_id.to_owned(),
        pass: pass.iter().map(|&path| path.to_owned()).collect(),
        fail: fail.iter().map(|&path| path.to_owned()).collect(),
        model: Some(FREE.to_owned()),
        max_cost: None,
        endpoint: Some(server.origin()),
        diff_base: None,
        format: crate::OutputFormat::Json,
    };
    let output = crate::run_rubric(&options).expect("run_rubric");
    let report: Value = serde_json::from_str(&output.stdout).expect("rubric JSON");
    (output.exit, report)
}

fn observed_cases(report: &Value) -> Vec<(&str, &str, u64, u64)> {
    report["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .map(|case| {
            (
                case["path"].as_str().expect("path"),
                case["observed"].as_str().expect("observed"),
                case["items"].as_u64().expect("items"),
                case["defects"].as_u64().expect("defects"),
            )
        })
        .collect()
}

#[test]
fn rubric_counts_shared_entity_pairs_for_both_members() {
    use std::process::ExitCode;

    // One shared-entity pair counts for both labeled members (`item.file` and `item.also`).
    let pair_tree = |name: &str| {
        let tree = TempTree::new(name);
        tree.write(
            "doclint.toml",
            rule(
                "twins",
                "mode = 'shared_entity_pair'\nentity_field = 'team'",
            ),
        );
        for (file, team) in [
            ("a.md", "alpha"),
            ("b.md", "alpha"),
            ("c.md", "beta"),
            ("d.md", "beta"),
        ] {
            tree.write(file, format!("---\nteam: {team}\n---\n# {file}\n"));
        }
        tree
    };

    // Two pairs for four labeled files: `(a.md, b.md)` fails both, `(c.md, d.md)` passes both.
    let full_pairs = pair_tree("rubric-shared-entity");
    let pair_server = server(vec![answer(0.9, None), answer(0.1, None)]);
    let (exit, report) = run_rubric_json(
        &full_pairs,
        "twins",
        &["c.md", "d.md"],
        &["a.md", "b.md"],
        &pair_server,
    );
    assert_eq!(exit, ExitCode::SUCCESS);
    assert_eq!(
        (
            &report["verdict"],
            &report["matched"],
            &report["mismatched"],
            &report["unfinished"],
        ),
        (&json!("pass"), &json!(4), &json!(0), &json!(0))
    );
    assert_eq!(report["semantic"]["cost"]["fresh"], 2);
    assert_eq!(
        report["cases"],
        json!([
            {
                "path": "a.md", "expected": "fail", "observed": "fail",
                "items": 1, "defects": 1, "max_score": 0.9, "min_score": 0.9, "scores": [0.9]
            },
            {
                "path": "b.md", "expected": "fail", "observed": "fail",
                "items": 1, "defects": 1, "max_score": 0.9, "min_score": 0.9, "scores": [0.9]
            },
            {
                "path": "c.md", "expected": "pass", "observed": "pass",
                "items": 1, "defects": 0, "max_score": 0.1, "min_score": 0.1, "scores": [0.1]
            },
            {
                "path": "d.md", "expected": "pass", "observed": "pass",
                "items": 1, "defects": 0, "max_score": 0.1, "min_score": 0.1, "scores": [0.1]
            },
        ])
    );

    // Stopping before the second pair leaves both of its members unfinished while keeping
    // the first pair settled for both of its members.
    let partial_pairs = pair_tree("rubric-shared-entity-partial");
    let partial_server = server(vec![answer(0.9, None), Reply::Disconnect]);
    let (exit, report) = run_rubric_json(
        &partial_pairs,
        "twins",
        &["c.md", "d.md"],
        &["a.md", "b.md"],
        &partial_server,
    );
    assert_eq!(
        exit,
        ExitCode::from(crate::diagnostic::EXIT_CODE_INCOMPLETE)
    );
    assert_eq!(
        (
            &report["verdict"],
            &report["matched"],
            &report["unfinished"],
        ),
        (&json!("incomplete"), &json!(2), &json!(2))
    );
    assert_eq!(
        observed_cases(&report),
        [
            ("a.md", "fail", 1, 1),
            ("b.md", "fail", 1, 1),
            ("c.md", "unfinished", 1, 0),
            ("d.md", "unfinished", 1, 0),
        ]
    );
    // Unfinished pair members with zero completed items omit all score keys.
    for index in [2, 3] {
        let obj = report["cases"][index].as_object().expect("case object");
        assert!(!obj.contains_key("max_score"));
        assert!(!obj.contains_key("min_score"));
        assert!(!obj.contains_key("scores"));
    }
}

#[test]
fn rubric_settles_multi_item_cases_on_defect_or_full_completion() {
    use std::process::ExitCode;

    // Multi-item partial completion: one defective item settles `fail` even when later
    // items never finish, while one clean item stays `unfinished` until all items finish.
    let multi_tree = |name: &str| {
        let tree = TempTree::new(name);
        tree.write(
            "doclint.toml",
            rule("links", "mode = 'linked_pair'\ntargets = ['specs/**']"),
        );
        tree.write("specs/one.md", "One.\n");
        tree.write("specs/two.md", "Two.\n");
        tree.write("bad.md", "[1](specs/one.md) [2](specs/two.md)\n");
        tree.write("good.md", "[1](specs/one.md) [2](specs/two.md)\n");
        tree
    };

    let defect_first = multi_tree("rubric-multi-defect-first");
    let (exit, report) = run_rubric_json(
        &defect_first,
        "links",
        &["good.md"],
        &["bad.md"],
        &server(vec![answer(0.9, None), Reply::Disconnect]),
    );
    assert_eq!(
        exit,
        ExitCode::from(crate::diagnostic::EXIT_CODE_INCOMPLETE)
    );
    assert_eq!(
        observed_cases(&report),
        [("bad.md", "fail", 2, 1), ("good.md", "unfinished", 2, 0)]
    );
    assert_eq!(
        report["semantic"]["failed_item"],
        json!({
            "rule": "links",
            "file": "bad.md",
            "line": 1,
            "col": 19,
            "mode": "linked_pair",
            "subject": "specs/two.md",
        })
    );
    assert_eq!(report["semantic"]["remaining_items"], 3);

    let clean_first = multi_tree("rubric-multi-clean-first");
    let (exit, report) = run_rubric_json(
        &clean_first,
        "links",
        &["good.md"],
        &["bad.md"],
        &server(vec![answer(0.1, None), Reply::Disconnect]),
    );
    assert_eq!(
        exit,
        ExitCode::from(crate::diagnostic::EXIT_CODE_INCOMPLETE)
    );
    assert_eq!(
        observed_cases(&report),
        [
            ("bad.md", "unfinished", 2, 0),
            ("good.md", "unfinished", 2, 0),
        ]
    );
    assert_eq!(report["cases"][0]["max_score"], json!(0.1));
    assert_eq!(report["cases"][0]["scores"], json!([0.1]));
    assert!(report["cases"][1].get("max_score").is_none());

    // Complete multi-item calibration reports distinct min/max and per-item scores in order.
    let full = multi_tree("rubric-multi-full");
    let answers = vec![
        answer(0.12, None),
        answer(0.87, None),
        answer(0.01, None),
        answer(0.48, None),
    ];
    let (exit, report) =
        run_rubric_json(&full, "links", &["good.md"], &["bad.md"], &server(answers));
    assert_eq!(exit, ExitCode::SUCCESS);
    assert_eq!(
        report["cases"],
        json!([
            {
                "path": "bad.md", "expected": "fail", "observed": "fail",
                "items": 2, "defects": 1, "max_score": 0.87, "min_score": 0.12,
                "scores": [0.12, 0.87]
            },
            {
                "path": "good.md", "expected": "pass", "observed": "pass",
                "items": 2, "defects": 0, "max_score": 0.48, "min_score": 0.01,
                "scores": [0.01, 0.48]
            },
        ])
    );
}
