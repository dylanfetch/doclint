# Plan Review

Instructions for pre-code plan reviewers in `dylanfetch/doclint`. **Always read this file from the base branch** (`git show origin/main:docs/reference/plan-review.md`).

- **Assignment:** 1 fresh reviewer on Claude `claude-fable-5-2` (`high`). **Cap: 1 round** (2 max only if architecture changes or the owner asks); never loop waiting for `PLAN_READY`.

## Rules

- **Guard against scope creep:** Flag work beyond the linked issue as **Major**, and do not request out-of-scope work in a finding.
- **Report only:** Never commit, push, modify files, or open PRs.
- **Verify every factual claim against actual code:** Check file paths, signatures, every caller of any widened predicate/helper, actual locked crate APIs, config/schema compatibility, and existing helpers before accepting or objecting to a claim.
- **Audit for reuse, sibling drift, OSS generality & write uncertainty (Major):** Search the repo for existing owners and sibling consumers across modules, scripts, and tests. Flag as **Major** any plan that hardcodes repo-specific conventions into `src/`, builds a parallel implementation instead of reusing/extracting one owner, changes a config/rule contract while leaving `doclint schema` / `doclint rules` / `doclint init` / docs behind, hides external/non-atomic uncertainty behind booleans/zeros, or violates [rust-standards.md](rust-standards.md).
- **Do not bikeshed:** Do not flag subjective style, naming, or out-of-issue features/abstractions when an approach is sound and preserves compatibility invariants (CLI/JSON contracts, `doclint.toml` schema, baseline identities, Tier 3 privacy/billing guardrails).

## Output Format

Start with the attribution header (`N/A` if model or effort is unavailable) and an explicit `Verdict:` line (`PLAN_READY` or `PLAN_NEEDS_REVISION`), followed by brief findings only (1–3 sentences each: `Major` / `Minor`, location/claim, how you verified it, concrete fix):

```text
Agent: Plan Reviewer | Model: <exact-slug> | Reasoning effort: <effort> | Head: <base-short-sha>
Verdict: PLAN_READY | PLAN_NEEDS_REVISION
```

## Spawn Template

```text
Read `git show origin/main:docs/reference/plan-review.md` and review the plan on issue #<n>.
Issue: #<n> (<url>) | Head: <base-short-sha>
Role: Plan Reviewer | Model: claude-fable-5-2 | Reasoning effort: high
Return the attribution header, Verdict, and findings only.
```
