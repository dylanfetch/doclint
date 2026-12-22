# PR Review

Instructions for PR reviewers in `dylanfetch/doclint`. **Always read this file from the base branch** (`git show origin/main:docs/reference/pr-review.md`), never from the PR branch under review.

## Reviewer Assignments

PR reviews always use a model from a **different provider family** than the PR author's:

| Stage | Reviewers | Author is Claude or Gemini → Review on | Author is Codex → Review on | Effort | Cap & Notes |
| --- | --- | --- | --- | --- | --- |
| Round 1 (product code) | 2 fresh | Codex `gpt-6.2-sol` | Claude `claude-opus-5-6` | `high` | Reviewer 1 + Reviewer 2 in parallel on the whole PR (1 unified reviewer covering both scopes is sufficient for small/routine PRs) |
| Round 1 (non-product code) | 1 fresh | Codex `gpt-6.2-sol` | Claude `claude-opus-5-6` | `high` | Reviewer 1 only (docs, configs, fixtures, scripts/tooling-only) |
| Round 2 (scoped re-check) | 1 fresh | Codex `gpt-6.2-sol` | Claude `claude-opus-5-6` | `high` | **Hard cap: 2 PR rounds.** Fixing commits only; skip if non-behavioral |

## Reviewer Rules

- **Guard against scope creep:** Flag work beyond the linked issue as **Major**, and do not request out-of-scope work in a finding.
- **Report only:** Never commit, push, modify files on the PR branch, or merge.
- **Isolated checkout:** If checking out the reviewed commit, use an isolated worktree — never detach or mutate the main checkout.
- **Shared GitHub account:** All agents share one owner login (`dylanfetch`). Post reviews with `verdict: "comment"` (never `approve` or `request-changes`) and state the verdict clearly at the top of the body.
- **Required header and verdict:** Start every review with the attribution header (`N/A` if unavailable) and `Verdict: Approve` or `Verdict: FINDINGS_TO_REMEDIATE`. A review with no verdict is void; re-run it with a fresh reviewer:
  ```text
  Agent: <role> | Model: <exact-slug> | Reasoning effort: <effort> | Head: <short-sha>
  Verdict: Approve | FINDINGS_TO_REMEDIATE
  ```
- **Brief, findings-only reports:** For each finding give 1–3 sentences: severity (`Major` / `Minor`), location at the reviewed head, what rule/spec/behavior it departs from, how you verified it, and the concrete fix. Every **Major** also carries a one-line **`Trigger:`** saying how a real user, caller, or operational failure hits it (for a scope or docs-rule Major, name the rule broken instead). With no realistic trigger, downgrade to `Minor` or drop it. Do not narrate unchanged code.
- **Settled-plan contract:** Once a plan has been reviewed and verified Major findings are addressed, treat reviewed design decisions as settled unless live code shows a stated factual premise was false (a missed existing owner, unsearched duplicate, or missed contract-coupled sibling counts as a false factual premise). Report unrecorded departures from the plan.
- **Recorded exceptions do not settle themselves:** Verify that any exception claimed in the PR body cites a valid rule, ruling, or issue.

## Round 1 — Whole PR

Always review against the merge base (`git diff origin/main...HEAD`), never against a moving local base. Never split a PR into size-based line groups.

- **Product-code PRs:** Every reviewer reads the **whole PR**. Split the two scopes below across 2 reviewers, or give both to 1 unified reviewer where [Reviewer Assignments](#reviewer-assignments) allows it:
  - **Reviewer 1 — Correctness, Plan Adherence & Doc Sync:** Bugs, CommonMark/YAML/path edge cases within the issue's scope, contract-coupled siblings (`doclint schema`, `doclint rules`, `doclint init`, docs, and gate wiring in `scripts/check.py` / [testing-and-gates.md](testing-and-gates.md) for new Cargo features, build targets, or crate splits), OSS generality (no hardcoded private/repo logic), whether the implementation solves the issue, closing keywords (`Closes`/`Fixes` vs `Refs`), and whether affected docs/configs were updated or deleted — flagging copied implementation essays, inline changelogs, retired tombstones, or new standing rules that fail [Changing This Workflow](development-workflow.md#changing-this-workflow) as **Major**.
  - **Reviewer 2 — Rust Standards & Tests:** Adherence to [rust-standards.md](rust-standards.md) (clean typed data models, focused modules/functions, dependency lean-ness, fail-closed invariants), flagging monolithic functions, unjustified `#[expect(...)]` suppressions, kitchen-sink `roundN_regressions_*` test dumps, or duplicate unit+CLI re-testing of the same branch, and verifying tests actually fail on a regression.
- **Non-product-code PRs** (docs, configs, fixtures, scripts/tooling-only): **Reviewer 1 only** — skip Reviewer 2.

## Round 2 — Scoped Re-Check (1 Fresh Reviewer, Fixing Commits Only)

- **Skip Round 2** if Round 1 fixes changed no behavior or test evidence (names, comments, doc wording, formatting).
- Read **only** the Round 1 reports and the Round 1 fixing commits (`<round1-head>..<round2-head>`).
- Give 1 line per prior finding (`Fixed` / `Declined` / `Remaining`).
- Raise a new finding **only** in lines touched by a fixing commit, or for a reachable behavioral bug.
- **Hard cap: 2 PR rounds total.** Never spawn Round 3+ chasing `Approve`.

## Severity Calibration

Approving a clean PR with `No findings.` is a successful review. A synthetic reproduction proves reachability, **not** materiality: never escalate to **Major** solely because a crafted test can trigger an issue.

- **Major (blocking):** Has **both** a realistic trigger (normal Markdown/vault usage, documented CLI/config/API usage, ordinary operational faults, or a regression test that cannot fail on the defect it claims to guard) **and** material impact (wrong diagnostics, data loss, privacy/billing guardrail bypass, a broken supported workflow, or a dead regression test). Scope and docs-rule violations this file names as **Major** also block.
- **Minor (non-blocking):** Real but low-impact issues, reuse/clarity/test-shape improvements, or CLI/config ambiguity such as silently accepted unsupported option combinations.
- **Drop (do not report):** Inputs real documents and callers never produce, floating-point rounding boundaries, impossible repository layouts, injected syscall faults between adjacent operations, simultaneous unrelated faults, and speculative micro-races.

## What Is NOT a Finding

- **Unrelated untouched code:** Pre-existing code outside the PR's scope (file a follow-up issue if serious). This does **not** exempt sibling files that duplicate the PR's new logic or break/drift under a contract or default this PR changes.
- Subjective naming, formatting, or style preferences not backed by `rustfmt`, `clippy`, or [rust-standards.md](rust-standards.md).
- **Already-settled design decisions** from a reviewed plan, unless live code shows a stated factual premise was false.
- **Out-of-issue scale or future features:** Do not flag omitted features, unrequested abstractions, or non-goals outside the linked issue unless a compatibility invariant (CLI/JSON contracts, `doclint.toml` schema, baseline identities, or Tier 3 privacy/billing guardrails) is broken.
- Asking for new unit tests on non-behavioral fixes (prose, comments, renames) or repeating a rule or helper's unit-test matrix a second time through the CLI (or vice versa) when a canonical test at the right layer already proves it.
- **Contrived inputs, hypotheticals & scope inflation:** Anything [Severity Calibration](#severity-calibration) drops, and multi-layer abstractions beyond what the issue requires. Prefer the simplest fix that satisfies the issue's invariants.
- Findings that conflict with a recorded rule.

## Spawn Templates

Populate from [Reviewer Assignments](#reviewer-assignments) (never restate repo rules in spawn messages):

### Round 1

```text
Read `git show origin/main:docs/reference/pr-review.md` and follow Round 1 strictly.
PR: #<number> (<url>) | Head: <short-sha> | Issues: #<n>
Role: Reviewer <1, 2, or Unified> (Round 1) | Model: <model> | Reasoning effort: <effort>
Post findings on PR #<number> with verdict: "comment" (never approve/request-changes). Return your verdict and finding count.
```

### Round 2 Re-Check

```text
Read `git show origin/main:docs/reference/pr-review.md` and follow Round 2 strictly.
PR: #<number> (<url>) | Head: <r2-short-sha> | Fix range: <r1-short-sha>..<r2-short-sha> | Issues: #<n>
Role: Round-2 Re-check | Model: <model> | Reasoning effort: <effort>
Verify Round 1 findings and review only lines touched in <r1-short-sha>..<r2-short-sha> (or reachable behavioral bugs).
Post findings on PR #<number> with verdict: "comment". Return your verdict and finding count.
```
