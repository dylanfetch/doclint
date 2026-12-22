# Plan Review

Instructions for pre-code plan reviewers in `dylanfetch/doclint`. **Always read this file from the base branch** (`git show origin/main:docs/reference/plan-review.md`). A plan is an architectural and contract blueprint, not a PR diff or line-by-line code: review whether its architecture, owners, contracts, and invariants hold up against live code at `HEAD`.

## Reviewer Assignment

| Plan author | Reviewer (1 fresh) | Effort |
| --- | --- | --- |
| Claude or Gemini | Codex `gpt-6.3-astra` | `high` |
| Codex | Claude `claude-opus-5-6` | `high` |

**Cap: 1 round** (2 max only if architecture changes or the owner asks); never loop waiting for `PLAN_READY`.

## Rules

- **Report only:** Never commit, push, modify files, or open PRs.
- **Verify against live files and searches at `HEAD`:** Never take the issue or plan at face value. Search source, scripts, configs, docs, and tests for every capability, contract, default, or file the plan touches.
- **Approving a sound plan is a successful review:** `PLAN_READY` with `No findings.` is a valid result. Never invent scope or nitpicks to justify `PLAN_NEEDS_REVISION`.

## What to Audit

1. **Factual premises & edit/deletion scope:** File and symbol existence, signatures, every caller of a widened predicate/helper, actual locked crate APIs, and claims that code or files are unused or safe to delete.
2. **Existing owners & contract-coupled siblings:** Non-trivial existing owners the plan would duplicate instead of reusing or extracting, and sibling consumers or enforcement paths left behind by a changed contract (`doclint schema`, `doclint rules`, `doclint init`, docs).
3. **Data safety & operational lifecycles:** Writes that could overwrite or contaminate shared state (baselines, caches, user files), partial-failure and recovery behavior, and external/non-atomic uncertainty hidden behind booleans or zeros.
4. **Architecture, dependencies & compatibility:** Module boundaries, direct dependencies, CLI/JSON contracts, `doclint.toml` schema, baseline identities, Tier 3 privacy/billing guardrails, repo-specific conventions hardcoded into `src/`, and [rust-standards.md](rust-standards.md).
5. **Existing test & gate breakage:** Existing tests, fixtures, helpers, or `scripts/check.py` steps the planned changes would break.

## Severity Calibration

Distinguish active contradictions or missing contracts from unspecified internal coding details. Do not downgrade a concrete broken contract to Minor because the plan states a high-level goal that tests will pass.

- **Major (blocks coding):** Implementing the plan as written would rely on a material false premise; duplicate a non-trivial owner or leave a coupled sibling broken; break a supported workflow, acceptance criterion, existing test, compatibility invariant, or repo rule; create a data-loss path or broken lifecycle; or add work beyond the linked issue.
- **Minor (`PLAN_READY` if only Minors exist):** Real, non-blocking heads-ups: additions to proving checks, small doc/help/fixture sync, low-impact edge cases, or small reuse polish.
- **Drop (do not report):**
  - Internal helper signatures, control flow, or line-by-line wiring the plan leaves open without contradicting live contracts.
  - Refactors, features, guards, or test expansion beyond the linked issue.
  - Not abstracting a tiny local predicate, or using a standard-library primitive in its place.
  - Mentions of retired code in historical records.
  - Style or naming preferences, and hypothetical states absent from live code, configs, or tests.

## Output Format

Return a compact report with no plan summary. Use `N/A` if model or effort is unavailable:

```text
Agent: Plan Reviewer | Model: <exact-slug> | Reasoning effort: <effort> | Head: <base-short-sha>
Verdict: PLAN_READY | PLAN_NEEDS_REVISION
```

Follow with a compact factual verification list (`claim -> command/file -> verified/false`), then `No findings.` or findings labeled **Major** / **Minor**, each stating only:

- **Where:** plan section or target path.
- **Departs from:** the false premise, owner, sibling, invariant, or rule violated, and the concrete break if Major.
- **Verified by:** the exact read or search at `HEAD`.
- **Remedy:** the minimal plan revision within the issue's scope.

## Spawn Template

Populate from [Reviewer Assignment](#reviewer-assignment):

```text
Read `git show origin/main:docs/reference/plan-review.md` and follow it strictly.
Issue: #<n> (<url>) | Head: <base-short-sha>
Role: Plan Reviewer | Model: <model> | Reasoning effort: <effort>
Return the compact, findings-only Plan Review report directly.
```
