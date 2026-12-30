//! The search for the sections of defective pairs: what it sends, what a finding gets, and
//! that no way it can end changes the findings or the outcome of the run.

use super::*;

const GUIDE: &str = "# Guide\n\nSee [api](../specs/api.md).\n\n## Retries\n\nRetry 3 times.\n\n\
                     ## Timeouts\n\nWait 5 s.\n\nThen stop.\n";
const API: &str = "# API\n\nOverview.\n\n## Limits\n\nWait 9 s.\n";

/// A guide of three parts linking to a spec of two, and its rule.
fn pair(name: &str, guide: &str, api: &str) -> (TempTree, String) {
    let tree = TempTree::new(name);
    tree.write("guides/g.md", guide);
    tree.write("specs/api.md", api);
    (tree, rule("pairs", "mode = 'linked_pair'"))
}

fn answers(scores: &[f64]) -> MockServer {
    server(scores.iter().map(|&noul| answer(noul, None)).collect())
}

/// The findings as a run without the search reports them.
fn without_sections(run: &Lint) -> Vec<Finding> {
    let findings = run.findings.iter().cloned();
    let plain = findings.map(|finding| Finding {
        sections: None,
        ..finding
    });
    plain.collect()
}

fn sections(run: &Lint) -> Vec<Value> {
    let findings = run.findings.iter();
    let shown = findings.map(|it| serde_json::to_value(it).expect("JSON")["sections"].clone());
    shown.collect()
}

/// `(findings, reason, billing_uncertain)` of a search that stopped in a completed run.
fn unlocated(run: &Lint) -> (usize, IncompleteReason, bool) {
    assert!(run.report.outcome.is_complete());
    let gap = run.report.unlocated.as_ref().expect("unlocated");
    (gap.findings, gap.reason, gap.billing_uncertain)
}

#[test]
fn a_defective_pair_is_narrowed_on_one_side_and_then_on_the_other() {
    let (tree, config) = pair("sem-sections", GUIDE, API);
    // The pair, three parts of the guide with a tie, and two parts of the spec.
    let server = answers(&[0.9, 0.2, 0.8, 0.8, 0.1, 0.7]);
    let run = lint(&tree, &config, &server, &FREE_RUN);

    let state = |source: &str, linked: &str| {
        json!({
            "mode": "linked_sections",
            "source": { "path": "guides/g.md", "content": source },
            "linked": { "path": "specs/api.md", "content": linked },
        })
    };
    let (intro, rest) = GUIDE.split_at(GUIDE.find("## Retries").expect("heading"));
    let (retries, timeouts) = rest.split_at(rest.find("## Timeouts").expect("heading"));
    let (overview, limits) = API.split_at(API.find("## Limits").expect("heading"));
    assert_eq!(run.states()[0]["mode"], "linked_pair");
    assert_eq!(
        run.states()[1..],
        [
            state(intro, API),
            state(retries, API),
            state(timeouts, API),
            state(retries, overview),
            state(retries, limits),
        ]
    );
    for post in &run.posts[1..] {
        let question = &post["questions"]["defect"];
        assert_eq!(
            (&post["model"], &question["criteria"]),
            (&json!(FREE), &json!({ "true": "DEFECT", "false": "CLEAN" }))
        );
        let instructions = question["instructions"].as_str().expect("instructions");
        assert!(instructions.contains("excerpt"), "{instructions}");
    }

    assert_eq!(
        sections(&run),
        [json!({
            "source": { "file": "guides/g.md", "line": 5, "end_line": 7, "headings": ["Retries"] },
            "linked": { "file": "specs/api.md", "line": 5, "end_line": 7, "headings": ["Limits"] },
            "score": 0.7,
        })]
    );
    assert_eq!(run.findings[0].score(), Some(0.9));
    assert_eq!(
        run.lines(),
        ["pairs guides/g.md:3:5 semantic:linked_pair:specs/api.md"]
    );
    assert_eq!((run.report.cost.fresh, run.report.cost.replayed), (6, 0));
    assert_eq!(run.report.unlocated, None);

    // A repeated run needs no request.
    let warm = lint(&tree, &config, &server, &FREE_RUN);
    assert_eq!(
        (warm.requests, warm.report.cost.replayed),
        (run.requests, 6)
    );
    assert_eq!(warm.findings, run.findings);
}

#[test]
fn a_document_of_one_part_is_judged_whole() {
    let guide = "See [api](../specs/api.md).\n\nWait 5 s.\n";
    let (tree, config) = pair("sem-sections-linked", guide, API);
    let run = lint(&tree, &config, &answers(&[0.9, 0.3, 0.2]), &FREE_RUN);
    let content = |run: &Lint, side: &str| -> Vec<Value> {
        let states = run.states().into_iter().skip(1);
        states.map(|state| state[side]["content"].clone()).collect()
    };
    assert_eq!(content(&run, "source"), [guide, guide]);
    let whole = json!({ "file": "guides/g.md", "line": 1, "end_line": 3, "headings": [] });
    assert_eq!(sections(&run)[0]["source"], whole);
    // The best score can stay below the threshold.
    assert_eq!(sections(&run)[0]["score"], 0.3);

    let api = "# API\n## Limits\nWait 9 s.\n";
    let (tree, config) = pair("sem-sections-source", GUIDE, api);
    let run = lint(&tree, &config, &answers(&[0.9, 0.1, 0.2, 0.6]), &FREE_RUN);
    assert_eq!(content(&run, "linked"), [api, api, api]);
    let whole = json!({
        "file": "specs/api.md", "line": 1, "end_line": 3, "headings": ["API", "Limits"],
    });
    assert_eq!(sections(&run)[0]["linked"], whole);
    assert_eq!(sections(&run)[0]["source"]["headings"], json!(["Timeouts"]));

    let (tree, config) = pair("sem-sections-none", guide, api);
    let run = lint(&tree, &config, &answers(&[0.9]), &FREE_RUN);
    assert_eq!((run.posts.len(), run.findings.len()), (1, 1));
    assert_eq!(
        (&sections(&run)[0], run.report.unlocated),
        (&Value::Null, None)
    );
}

#[test]
fn a_search_sends_at_most_24_requests() {
    let many = |link: &str| -> String {
        let numbered = (1..=40).map(|number| format!("## S{number}\n\nText {number}. {link}\n\n"));
        numbered.collect()
    };
    let (tree, config) = pair(
        "sem-sections-bound",
        &many("[x](../specs/api.md)"),
        &many(""),
    );
    let run = lint(&tree, &config, &answers(&[0.9; 25]), &FREE_RUN);
    assert_eq!(run.posts.len(), 1 + 24);
    assert!(run.report.outcome.is_complete() && run.report.unlocated.is_none());
}

#[test]
fn only_a_defective_linked_pair_of_a_check_is_searched() {
    let (tree, clean) = pair("sem-sections-clean", GUIDE, API);
    let run = lint(&tree, &clean, &answers(&[0.49]), &FREE_RUN);
    assert_eq!((run.posts.len(), run.findings.len()), (1, 0));

    let tree = TempTree::repo("sem-sections-modes");
    let twin = |text: &str| format!("---\nteam: core\n---\n{text}");
    tree.write("specs/api.md", twin(API));
    tree.commit_all("base");
    tree.write("guides/g.md", twin(GUIDE));
    let config = rule("whole", "files = ['guides/**']")
        + &rule("hunk", "mode = 'diff'")
        + &rule(
            "twins",
            "mode = 'shared_entity_pair'\nentity_field = 'team'",
        )
        + &rule("cited", "mode = 'claim_citation'");
    let run = lint(&tree, &config, &answers(&[0.9; 4]), &SINCE_HEAD);
    assert_eq!((run.posts.len(), run.findings.len()), (4, 4));
    assert!(sections(&run).iter().all(Value::is_null));

    let (tree, config) = pair("sem-sections-rubric", GUIDE, API);
    tree.write("doclint.toml", config);
    tree.write("guides/ok.md", GUIDE);
    let server = answers(&[0.9, 0.1]);
    let (pass, fail) = (["guides/ok.md"], ["guides/g.md"]);
    let (_, report) = run_rubric_json(&tree, "pairs", &pass, &fail, &server);
    assert_eq!(
        (&report["verdict"], states(&server).len()),
        (&json!("pass"), 2)
    );
}

/// Three documents that each link to `z.md`: two of two parts, and one of a single part.
fn three_pairs(name: &str) -> (TempTree, String) {
    let tree = TempTree::new(name);
    for file in ["a", "b"] {
        tree.write(
            &format!("{file}.md"),
            format!("# {file}\n\n[z](z.md)\n\n## More\n\nText of {file}.\n"),
        );
    }
    tree.write("c.md", "[z](z.md)\n");
    tree.write("z.md", "One part.\n");
    (tree, rule("pairs", "mode = 'linked_pair'"))
}

/// Script of one run with a cache miss: the catalog, then a decision per score.
fn script(scores: &[f64]) -> Vec<Reply> {
    let answers = scores.iter().map(|&noul| answer(noul, None));
    std::iter::once(Reply::json(CATALOG))
        .chain(answers)
        .collect()
}

#[test]
fn a_search_over_budget_keeps_the_findings_and_continues_in_a_later_run() {
    let (tree, config) = three_pairs("sem-sections-budget");
    let runs = [&[0.9, 0.9, 0.9, 0.6][..], &[0.7], &[0.2, 0.3]].map(script);
    let server = MockServer::start(runs.into_iter().flatten().collect());

    // Room for the three pairs and one part: 0.0031 for the last after 3 x 0.000112.
    let first = lint(&tree, &config, &server, &paid("0.003436"));
    // `c.md` has nothing to search, so two findings lack their sections.
    assert_eq!(
        unlocated(&first),
        (2, IncompleteReason::BudgetExhausted, false)
    );
    assert_eq!((first.posts.len(), first.findings.len()), (4, 3));
    assert_eq!(sections(&first), [Value::Null, Value::Null, Value::Null]);
    let cost = &first.report.cost;
    assert_eq!(
        (cost.settled_usd, cost.unresolved_reservation_usd),
        (usd("0.000448"), None)
    );

    // Each later run replays what was decided and searches on from there.
    let second = lint(&tree, &config, &server, &paid("0.0032"));
    let cost = &second.report.cost;
    assert_eq!((cost.replayed, cost.fresh), (4, 1));
    assert_eq!(
        unlocated(&second),
        (1, IncompleteReason::BudgetExhausted, false)
    );
    let best = |run: &Lint| -> Vec<Value> {
        let scores = sections(run).into_iter();
        scores.map(|found| found["score"].clone()).collect()
    };
    assert_eq!(best(&second), [json!(0.7), Value::Null, Value::Null]);

    let third = lint(&tree, &config, &server, &paid("1"));
    let cost = &third.report.cost;
    assert_eq!((cost.replayed, cost.fresh), (5, 2));
    assert_eq!(third.report.unlocated, None);
    assert_eq!(best(&third), [json!(0.7), json!(0.3), Value::Null]);
    // Nothing but the sections depends on the search.
    assert_eq!(without_sections(&third), first.findings);
}

#[cfg(unix)]
#[test]
fn a_failed_section_request_or_cache_write_ends_only_the_search() {
    use std::fs::{OpenOptions, Permissions, set_permissions};
    use std::os::unix::fs::PermissionsExt;

    let (tree, config) = three_pairs("sem-sections-failure");
    let mut replies = script(&[0.9, 0.9, 0.9]);
    replies.push(Reply::Disconnect);
    replies.extend(script(&[0.6]));
    let server = MockServer::start(replies);

    let cut = lint(&tree, &config, &server, &paid("1"));
    assert_eq!(unlocated(&cut), (2, IncompleteReason::TransportError, true));
    assert_eq!((cut.posts.len(), cut.findings.len()), (4, 3));
    assert_eq!(
        cut.report.cost.unresolved_reservation_usd,
        Some(usd("0.0031"))
    );

    // The pairs are replayed; the first section request is settled but cannot be recorded.
    let cache = tree.path().join(CACHE_FILE);
    set_permissions(&cache, Permissions::from_mode(0o444)).expect("read-only");
    // Root can write any file, which leaves nothing to observe.
    let denied = OpenOptions::new().append(true).open(&cache).is_err();
    let unwritable = denied.then(|| lint(&tree, &config, &server, &paid("1")));
    set_permissions(&cache, Permissions::from_mode(0o644)).expect("writable");
    let Some(unwritable) = unwritable else {
        return;
    };
    assert_eq!(
        unlocated(&unwritable),
        (2, IncompleteReason::PreconditionFailed, false)
    );
    let gap = unwritable.report.unlocated.as_ref().expect("unlocated");
    assert!(
        gap.detail.contains("the section score was discarded") && !gap.detail.contains("kept"),
        "{}",
        gap.detail
    );
    let cost = &unwritable.report.cost;
    assert_eq!((cost.replayed, cost.fresh), (3, 1));
    assert_eq!(
        (cost.settled_usd, cost.unresolved_reservation_usd),
        (usd(METERED), None)
    );
    assert_eq!(unwritable.posts.len(), 5);
    assert_eq!(unwritable.findings, cut.findings);
}

#[test]
fn a_run_that_stops_on_an_item_searches_nothing() {
    let (tree, config) = three_pairs("sem-sections-incomplete");
    let server = server(vec![answer(0.9, None), Reply::status(502, "")]);
    let run = lint(&tree, &config, &server, &FREE_RUN);
    assert_eq!(run.stop().0, IncompleteReason::UpstreamError);
    assert_eq!((run.posts.len(), run.findings.len()), (2, 1));
    assert_eq!(
        (&sections(&run)[0], run.report.unlocated),
        (&Value::Null, None)
    );
}
