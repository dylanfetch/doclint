# Review Brief

Single source of instructions for plan and PR reviewers in `dylanfetch/doclint`. **Always read this file from the base branch** (`git show origin/main:docs/reference/review-brief.md`), never from the PR branch under review.

## Reviewer Assignments

Single source of truth for reviewer counts, models, and reasoning effort. Plan review always runs on Antigravity `gemini-4-neon`; PR reviews always pick a model from a **different provider family** than the author's:

| Stage | Reviewers | Author is Claude or Gemini → Review on | Author is Codex → Review on | Effort | Cap & Notes |
| --- | --- | --- | --- | --- | --- |
| Plan review (Mode 1) | 1 fresh | Antigravity `gemini-4-neon` | Antigravity `gemini-4-neon` | `xhigh` | **Always Neon.** **1 round** (2 max if architecture changes or owner asks); never loop for `PLAN_READY` |
| PR Round 1 (product code) | 2 fresh | Codex `gpt-6.1-sol` | Claude `claude-opus-5-5` | `high` | Reviewer 1 + Reviewer 2 in parallel on the whole PR |
| PR Round 1 (non-product code) | 1 fresh | Codex `gpt-6.1-sol` | Claude `claude-opus-5-5` | `medium` | Reviewer 1 only (docs, configs, fixtures, scripts/tooling-only) |
| PR Round 2 (scoped re-check) | 1 fresh | Codex `gpt-6.1-sol` | Claude `claude-opus-5-5` | `high` | **Hard cap: 2 PR rounds.** Fixing commits only; fix locally & stop (no Round 3+); skip if non-behavioral |

## Shared Reviewer Rules

- **Report only:** Never commit, push, modify files on the PR branch, or merge.
- **Isolated checkout:** If checking out the reviewed commit, use an isolated worktree — never detach or mutate the main checkout.
- **Shared GitHub account:** All agents share one owner login (`dylanfetch`). Post reviews with `verdict: "comment"` (never `approve` or `request-changes`) and state your verdict clearly at the top of the body.
- **Required header line (top of every report):**
  ```text
  Agent: <role> | Model: <exact-slug> | Reasoning effort: <effort> | Head: <short-sha-or-issue>
  ```
  If model or effort is unset/unavailable, write `N/A` — never guess and never write verbose fallback prose.
- **A review with no verdict or on the wrong model is void:** Every report must include an explicit `Verdict:` line (Mode 1: `PLAN_READY` / `PLAN_NEEDS_REVISION`; Modes 2–3: `Approve` / `Request changes` or `FINDINGS_TO_REMEDIATE`). Re-run with a fresh reviewer if the verdict is omitted or the wrong model ran.
- **Brief, findings-only reports:** For each finding give 1–3 sentences: severity (`Major` / `Minor`), location at the reviewed head, what rule/spec/behavior it departs from, how you verified it, and the concrete fix. Do not narrate unchanged code.
- **Settled-plan contract:** Once a plan has been reviewed and verified Major findings are addressed, treat reviewed design decisions as settled unless live code shows a stated factual premise was false (a missed existing owner, unsearched duplicate, or missed contract-coupled sibling counts as a false factual premise). Report unrecorded departures from the plan.
- **Recorded exceptions do not settle themselves:** Verify that any exception claimed in the PR body actually cites a valid rule, ruling, or issue.

---

## Mode 1 — Plan Review (Pre-Code, 1 Fresh Reviewer)

Run once before implementation on non-trivial features, architectural changes, and multi-file refactors (**cap: 1 round; 2 max** only if architecture changes or the owner asks). Address verified Major findings locally and start coding — never loop waiting for `PLAN_READY`.

1. **Verify every factual claim about the codebase** using actual reads/searches (file paths, signatures, callers, config/schema compatibility, existing helpers).
2. **Audit for reuse, sibling drift, OSS generality & data modeling (Major):** Flag as **Major** any plan that hardcodes repo-specific conventions into `src/`, builds a parallel implementation instead of reusing/extracting one owner, changes a config/rule contract while leaving `doclint schema` / `doclint rules` / docs behind, hides external/non-atomic uncertainty behind booleans/zeros, or violates [rust-standards.md](rust-standards.md).
3. Output `Verdict: PLAN_READY` or `Verdict: PLAN_NEEDS_REVISION`, a concise verification table (`Claim | Command / File checked | Verified / False`), and findings only.

---

## Mode 2 — PR Review Round 1 (Whole PR)

Always review against the merge base (`git diff origin/main...HEAD`), never against a moving local base. Never split a PR into size-based line groups.

- **Product-code PRs:** 2 fresh cross-family reviewers in parallel on the **whole PR**:
  - **Reviewer 1 — Correctness, Plan Adherence & Doc Sync:** Bugs, CommonMark/YAML/path edge cases within the issue's scope, contract-coupled siblings (`schema`, `rules`, `init`, docs), OSS generality (no hardcoded private/repo logic), closing keywords (`Closes`/`Fixes` vs `Refs`), and whether affected docs/configs were updated or deleted — flagging copied implementation essays, inline changelogs, retired tombstones, or new standing rules that fail [Changing This Workflow](development-workflow.md#changing-this-workflow) as **Major**.
  - **Reviewer 2 — Rust Standards & Tests:** Adherence to [rust-standards.md](rust-standards.md) (clean typed data models, focused modules/functions, dependency lean-ness, fail-closed invariants), flagging monolithic functions, unjustified `#[expect(...)]` suppressions, kitchen-sink `roundN_regressions_*` test dumps, or duplicate unit+CLI re-testing of the same branch, and verifying seeded-failure tests actually fail on a regression.
- **Non-product-code PRs** (docs, configs, fixtures, scripts/tooling-only): **Reviewer 1 only** — skip Reviewer 2.

---

## Mode 3 — PR Review Round 2 Re-Check (1 Fresh Reviewer, Fixing Commits Only)

- **Skip Round 2** if Round 1 fixes changed no behavior or test evidence (names, comments, doc wording, formatting).
- Read **only** the Round 1 reports and the Round 1 fixing commits (`<round1-head>..<round2-head>`).
- Give 1 line per prior finding (`Fixed` / `Declined` / `Remaining`).
- Raise a new finding **only** in lines touched by a fixing commit, or for a reachable behavioral bug.
- **Hard cap: 2 PR rounds total.** Fix remaining verified findings locally, verify against the quality gate, and stop — never spawn Round 3+ to chase `Approve`.

---

## What Is NOT a Finding

- **Unrelated untouched code** outside the PR's scope (does not exempt sibling files that duplicate the PR's logic or drift under a changed contract).
- Subjective naming, formatting, or style preferences not backed by `rustfmt`, `clippy`, or [rust-standards.md](rust-standards.md).
- **Already-settled design decisions** from a reviewed plan unless a stated factual premise was false.
- **Duplicate test coverage across layers:** Never ask to repeat a rule or helper's unit-test matrix a second time through the CLI (or vice versa) when a canonical test at the right layer already proves it, and never ask for new unit tests on non-behavioral fixes (prose, comments, renames).
- **Speculative micro-races, synthetic adversarial edge cases & scope inflation** outside real Markdown/vault usage or the linked issue's invariants (e.g., demanding custom HTML5 `<xmp>`/`<script>` parsers, classic Mac bare-`\r` handling, `1e-19` floating-point cap trivia, or custom origin/port parsers beyond standard URL/scheme/host checks unless the issue explicitly names that invariant).
- Findings that conflict with a recorded rule.

## Author Fix & Response Rules

- **Reviews are advisory.** Fix findings you agree with in coherent commits carrying `Found-by: review`. If you disagree — or [What Is NOT a Finding](#what-is-not-a-finding) permits it — leave the code unchanged and state why briefly.
- **Answer each round in one PR comment:** After pushing fixes, post one comment under the standard attribution header (`Agent: author | Model: <slug-or-N/A> | Reasoning effort: <effort-or-N/A> | Head: <short-sha>`) listing for each finding the fixing commit or brief decline reason and the test/check that verified it.
- **Surface only one-way doors.** Stop and ask the owner only for decisions that are costly or impossible to reverse.
- Code comments describe what the code does — never answer a reviewer or narrate review history in comments.

---

## Fixed Short Spawn Templates

### Mode 1 — Plan Review

```text
Read `git show origin/main:docs/reference/review-brief.md` and follow Mode 1 strictly.
Issue: #<n> (<url>) | Head: <base-short-sha>
Role: Plan Reviewer | Model: gemini-4-neon | Reasoning effort: xhigh
Avoid scope creep: stay strictly within the linked issue's scope and invariants; do not request out-of-scope additions or speculative work.
Return the attribution header, Verdict, verification table, and findings only.
```

### Mode 2 — Round 1

```text
Read `git show origin/main:docs/reference/review-brief.md` and follow Mode 2 strictly.
PR: #<number> (<url>) | Head: <short-sha> | Issues: #<n>
Role: Reviewer <1 or 2> (Round 1) | Model: <model> | Reasoning effort: <effort>
Avoid scope creep: do not request out-of-scope additions or speculative work beyond the linked issue's invariants (while still flagging regressions or contract drift introduced by the PR).
Post findings on PR #<number> with verdict: "comment" (never approve/request-changes). Return your verdict and finding count.
```

### Mode 3 — Round 2 Re-Check

```text
Read `git show origin/main:docs/reference/review-brief.md` and follow Mode 3 strictly.
PR: #<number> (<url>) | Head: <r2-short-sha> | Fix range: <r1-short-sha>..<r2-short-sha> | Issues: #<n>
Role: Round-2 Re-check | Model: <model> | Reasoning effort: high
Verify Round 1 findings and review only lines touched in <r1-short-sha>..<r2-short-sha> (or reachable behavioral bugs). Avoid scope creep: do not request out-of-scope additions or speculative work beyond the linked issue's invariants.
Post findings on PR #<number> with verdict: "comment". Return your verdict and finding count.
```
