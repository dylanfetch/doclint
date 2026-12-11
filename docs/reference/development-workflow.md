# Development Workflow

Default end-to-end path for a non-trivial change in `dylanfetch/doclint`, from issue to merged PR. Each step names the doc that owns its detailed rules; **this file owns the step order and what happens between steps**. Trivial single-file fixes, copy tweaks, docs edits, and pure record PRs skip Step 2.

| Step | What happens | Owner of the rules |
| --- | --- | --- |
| 1 | [Track the work in an issue](#1-track-the-work-in-an-issue) | this file |
| 2 | [Plan and review non-trivial work](#2-plan-and-review-non-trivial-work) | this file + [review-brief.md](review-brief.md) |
| 3 | [Work on a branch and open a PR](#3-work-on-a-branch-and-open-a-pr) | this file + [rust-standards.md](rust-standards.md) |
| 4 | [Run local checks before review](#4-run-local-checks-before-review) | [testing-and-gates.md](testing-and-gates.md) |
| 5 | [Run PR review rounds and answer them](#5-run-pr-review) | [review-brief.md](review-brief.md) |
| 6 | [Merge when ready and clean up](#6-merge-when-ready) | this file |

## 1. Track the Work in an Issue

- **GitHub Issues (`dylanfetch/doclint`)** is the live tracker for features, bugs, and tech debt. Pick up an issue or file one stating the problem, expected behavior, and compatibility invariants.
- **Multi-phase initiatives:** Group ordered phases under one lean tracking issue holding **pointers, execution waves, and owner decision gates only** — never copied child specs or appended PR logs. Check items off as PRs merge, and close the tracker when the last phase lands.
- **Right-size work before starting:** Keep each implementation issue/PR focused on one coherent vertical or module slice (roughly ~500–1,500 counted LOC including tests). Split multi-subsystem milestones into separate small issues rather than shipping 5k+ LOC mega-PRs.

## 2. Plan and Review Non-Trivial Work

- **Trigger:** Write and review a plan **before the first code edit** for new features, CLI/config schema changes, architectural changes, and multi-file refactors. Skip for trivial single-file bug fixes, copy/style tweaks, docs edits, and pure record PRs.
- **Plan home & contents:** Write the plan into the issue body (or one replace-in-place `## Implementation Plan` comment):
  - Approach and data structures — name the explicit state/transition owners and model non-atomic external uncertainty explicitly instead of overloading `false`/`0`.
  - **Existing owners & siblings:** repo search results naming which existing owner to reuse or extract and which sibling consumers/writers must stay in sync (`doclint schema`, `doclint rules`, `doclint init`, docs).
  - Files to touch (including affected docs), compatibility invariants, proving checks (including seeded-failure tests), and whole-diff scope in files/lines (**never time estimates**).
- **Scoping:** Plan only the next phase. Extract and land a shared contract owner first rather than shipping parallel copies in one megadiff.
- **1-reviewer plan review (cap: 1 round; 2 max):** Run 1 fresh reviewer per [review-brief.md](review-brief.md) (Mode 1) before coding. Revise in place for verified Major findings and start coding — run a second round only if architecture changes or the owner asks; never loop for `PLAN_READY`.
- **Settled-plan contract:** Once plan-reviewed and verified Major findings are addressed, depart only where live code contradicts the plan (recording why in the PR body). Missed existing owners, unsearched duplicates, or missed contract siblings count as false factual premises that PR review may reopen.

## 3. Work on a Branch and Open a PR

- **One branch per issue** (or tightly related group of issues), cut from a freshly fetched `origin/main` in an isolated worktree.
- **Do not stack on an unmerged PR** unless the owner explicitly asks to stack.
- **Worktree bootstrap:** Run `bash scripts/install-hooks.sh` in a fresh worktree so `pre-push` enforces the local gate.
- **Commit and push as you go:** Commit coherent steps locally, update or delete affected docs in the same PR, and end defect-fix commits with a `Found-by: <review|unit-test|integration-test|ci|operator>` trailer in the final trailer block. Push at passing milestones, or push a WIP checkpoint to a draft/feature branch using `CHECKPOINT_REASON="..."` before long operations or usage limits.
- **The PR body carries:**
  - A GitHub closing keyword repeated for **every** issue the PR finishes (`Closes #10, Closes #11`; `Fixes #<n>` for a bug). Reserve `Refs #<n>` strictly for partial PRs that leave work open on the issue.
  - Every departure from a reviewed plan, with its live-code reason.
  - What was verified and what was **not** run: the local gate result, any out-of-gate checks (e.g., live OpenRouter decision-model checks), and any skipped review round. Never report an unrun check as passed.
- **Opening the PR is not a handback point.** Continue directly through Steps 4 and 5 without stopping to ask whether to run review, then stop before merging (unless merge was pre-authorized).

## 4. Run Local Checks Before Review

Run `python3 scripts/check.py` before pushing or starting review. [testing-and-gates.md](testing-and-gates.md) owns the gate's steps and the `pre-push` WIP checkpoint override.

- **Run the gate on a committed or fully staged tree.** With unstaged edits, a gate can pass without writing a valid pass stamp for the tree you push.
- **Run applicable out-of-gate checks** (e.g., live decision-model smoke tests when changing Tier 3 HTTP/parsing code) and state plainly what ran and what did not.

## 5. Run PR Review

[review-brief.md](review-brief.md) owns reviewer model assignments, review scopes, verdict format, "What Is NOT a Finding", shared-account rules, and spawn templates. The loop around it:

1. **Push the exact head you want reviewed** before starting reviewers.
2. **Run Round 1** on the whole PR (2 fresh cross-family reviewers in parallel for product code; 1 for non-product code).
3. **Fix findings you agree with** (in commits carrying `Found-by: review`), re-run `python3 scripts/check.py`, and push. Answer the round in **one** PR comment under the standard attribution header (`Agent: author | Model: <slug-or-N/A> | Reasoning effort: <effort-or-N/A> | Head: <short-sha>`): for each finding, state the fixing commit (or brief decline reason) and the test or check that verified it.
4. **Run Round 2 (hard cap: 2 PR rounds total):** Spawn 1 fresh reviewer (fixing commits only) only if Round-1 fixes changed behavior or test evidence. Fix verified Round-2 findings locally, re-run the gate, resolve threads, and **stop** — never spawn Round 3+ chasing `Approve`. Escalate to the owner only if genuinely blocked.

## 6. Merge When Ready

- **Merge-ready:** capped review rounds done (≤2), threads resolved, local gate green on final head, and affected out-of-gate checks re-run after late fixes/base updates.
- **Stop before merging:** Hand back PR link, final head, and gate/review state — unless the owner pre-authorized merge (*"merge when green"*) or approved the PR. Upfront authorization never covers newly uncovered one-way doors, decision reversals, or cost increases.
- **Pre-merge review-worktree cleanup:** Before squash-merging, retire clean review worktrees against `origin/<pr-branch>`.
- **Merge mechanics:** Fetch `origin`; if `origin/main` advanced, merge it in, re-run `python3 scripts/check.py`, push, and re-check before merging. Squash-merge pinned to the verified head (`gh pr merge <N> --squash --match-head-commit <gated-sha>`), preserving `Found-by:` trailers in the final trailer block via `--body` when fixing defects.
- **After the merge:**
  1. Confirm every finished issue closed, and close manually any whose closing keyword was missed.
  2. Run `git fetch origin --prune`.
  3. Do not remove the active worktree you are running in; report whether it is clean and ready to retire.

## Changing This Workflow

When fixing a recurring failure, work in order: **(1) delete** any existing rule causing or enabling it, **(2) fix a tool, default, or test** (or add a `doclint.toml` rule), **(3) replace** an existing line, and **(4) add** a standing rule only after verifying the failure recurred across multiple PRs, 1–3 cannot solve it, and it passes the removal test (keep a line only if an agent would act wrongly without it and no tool catches it). Keep current contracts and commands in reference docs, history and changelogs in GitHub Issues/PRs, and implementation mechanics in code docstrings.
