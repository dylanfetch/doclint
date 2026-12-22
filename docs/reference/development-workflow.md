# Development Workflow

Default end-to-end path for a non-trivial change in `dylanfetch/doclint`, from issue to merged PR. Each step names the doc that owns its detailed rules; **this file owns the step order and what happens between steps**. Trivial single-file fixes, copy tweaks, docs edits, and pure record PRs skip Step 2.

| Step | What happens | Owner of the rules |
| --- | --- | --- |
| 1 | [Track the work in an issue](#1-track-the-work-in-an-issue) | this file |
| 2 | [Plan and review non-trivial work](#2-plan-and-review-non-trivial-work) | this file + [plan-review.md](plan-review.md) |
| 3 | [Work on a branch and open a PR](#3-work-on-a-branch-and-open-a-pr) | this file + [rust-standards.md](rust-standards.md) |
| 4 | [Run local checks before review](#4-run-local-checks-before-review) | [testing-and-gates.md](testing-and-gates.md) |
| 5 | [Run PR review rounds and answer them](#5-run-pr-review) | this file + [pr-review.md](pr-review.md) |
| 6 | [Merge when ready and clean up](#6-merge-when-ready) | this file + [testing-and-gates.md](testing-and-gates.md) |

## 1. Track the Work in an Issue

- **GitHub Issues (`dylanfetch/doclint`)** is the live tracker for features, bugs, and tech debt. Pick up an issue or file one stating the problem, expected behavior, and compatibility invariants.
- **Multi-phase initiatives:** Group ordered phases under one lean tracking issue holding **pointers, execution waves, and owner decision gates only** — never copied child specs or appended PR logs. For multi-PR or long-running issues, keep one replace-in-place status comment on the issue rather than local notes. Check items off as PRs merge, and close the tracker when the last phase lands.
- **Right-size work before starting:** Keep each issue/PR focused on one coherent vertical or module slice; file out-of-scope improvements as separate issues and leave them out of the current PR.

## 2. Plan and Review Non-Trivial Work

- **Trigger:** Write and review a plan **before the first code edit** for new features, CLI/config schema changes, architectural changes, and multi-file refactors. Skip for trivial single-file bug fixes, copy/style tweaks, docs edits, and pure record PRs.
- **Plan home & contents:** Write the plan into the issue body (or one replace-in-place `## Implementation Plan` comment):
  - Approach and data structures — model non-atomic external uncertainty explicitly instead of collapsing failures into `false`/`0`/`null`.
  - **Existing owners & siblings:** repo search results naming which existing owner to reuse or extract and which sibling consumers/writers must stay in sync (`doclint schema`, `doclint rules`, `doclint init`, docs).
  - Files to touch (including affected docs), compatibility invariants, and proving checks.
- **Scoping:** Plan only the next phase. Extract and land a shared contract owner first rather than shipping parallel copies in one megadiff.
- **1-reviewer plan review (cap: 1 round; 2 max):** Run 1 fresh reviewer per [plan-review.md](plan-review.md) before coding (for delegating planning or implementation itself, see [subagent-delegation.md](subagent-delegation.md)). Revise in place for verified Major findings and start coding — run a second round only if architecture changes or the owner asks; never loop for `PLAN_READY`. Once reviewed, record any live-code departures in the PR body ([pr-review.md](pr-review.md#reviewer-rules)).

## 3. Work on a Branch and Open a PR

- **One branch per issue** (or tightly related group of issues), cut from a freshly fetched `origin/main` in a host-managed isolated worktree. Assign concurrent work to disjoint code/file areas.
- **Do not stack on an unmerged PR** unless the owner explicitly asks to stack.
- **Worktree bootstrap:** Run `bash scripts/install-hooks.sh` in a fresh worktree so `pre-push` enforces the local gate.
- **Commit and push as you go:** Commit coherent chunks locally and update or delete affected docs in the same PR. A PR that changes what users see (config keys, flags, output, findings) also updates the unreleased section of [CHANGELOG.md](../../CHANGELOG.md), written for someone upgrading; internal changes stay out. Push at passing milestones, or push a WIP checkpoint to a draft/feature branch using `CHECKPOINT_REASON="..."` before long operations or usage limits.
- **The PR body carries:**
  - A GitHub closing keyword repeated for **every** issue the PR finishes (`Closes #10, Closes #11`; `Fixes #<n>` for a bug). Reserve `Refs #<n>` strictly for partial PRs that leave work open on the issue.
  - Every departure from a reviewed plan, with its live-code reason.
  - What was verified (local gate result, any applicable agent-runnable live checks), any skipped review round, and any remaining owner-only checks with manual test steps. Never report an unrun check as passed.
- **Opening the PR is not a handback point.** Continue directly through Steps 4–6 (up to handback) without stopping to ask whether to run review or applicable live checks, then stop before merging unless merge was pre-authorized.

## 4. Run Local Checks Before Review

Run `python3 scripts/check.py` on a **committed or fully staged tree** before pushing or starting review. [testing-and-gates.md](testing-and-gates.md) owns the gate steps, pass-stamp contract, out-of-gate checks, and WIP checkpoint override.

## 5. Run PR Review

[pr-review.md](pr-review.md) owns reviewer model assignments, review scopes, verdict format, "What Is NOT a Finding", and spawn templates. The author loop around it:

1. **Push the exact head you want reviewed** before starting reviewers.
2. **Run Round 1** on the whole PR with the reviewer count from [Reviewer Assignments](pr-review.md#reviewer-assignments).
3. **Fix findings you agree with** in coherent commits, re-run `python3 scripts/check.py`, and push. Reviews are advisory: if you disagree — or [What Is NOT a Finding](pr-review.md#what-is-not-a-finding) permits it — leave the code unchanged and state why briefly (never appease or loop for sign-off; keep review history out of code comments). Answer the round in **one** PR comment under `Agent: author | Model: <slug-or-N/A> | Reasoning effort: <effort-or-N/A> | Head: <short-sha>`, listing each finding's fixing commit (or decline reason) and verifying check.
4. **Run Round 2 (hard cap: 2 PR rounds total):** Spawn 1 fresh reviewer (fixing commits only) only if Round-1 fixes changed behavior or test evidence. Fix verified Round-2 findings locally, re-run the gate, resolve threads, and **stop** — never spawn Round 3+ chasing `Approve`.

## 6. Merge When Ready

- **Pre-handback live checks:** When a PR changes live OpenRouter HTTP, catalog/pricing parsing, or auth-exchange code, run the applicable agent-runnable live checks on the final gated head (after Round 2) before handback ([testing-and-gates.md](testing-and-gates.md#out-of-gate-checks)). Fix anything broken, re-run `python3 scripts/check.py`, and re-verify before handback.
- **Merge-ready:** Capped review rounds done (≤2), threads resolved, local gate green on final head, and any applicable agent-runnable live checks passed on that final head (re-run after late fixes or `origin/main` merges).
- **Stop before merging:** Hand back the PR link, final head SHA, gate/review/live-check state, and — if owner-only checks remain — short manual test steps. Do not merge unless the owner pre-authorized it (*"merge when green"*) or approved the PR; upfront authorization never covers newly uncovered one-way doors, decision reversals, or cost increases.
- **Before merging:** Retire this PR's finished review worktrees and their separate review branches (never the PR's own branch) per [Worktree and Branch Cleanup](#worktree-and-branch-cleanup), so their branches are not stranded by the squash merge.
- **Merge mechanics:** Fetch `origin`; if `origin/main` advanced, merge it in, re-run `python3 scripts/check.py` (and applicable live checks if affected code changed), push, and re-check before merging. Squash-merge pinned to the verified head: `gh pr merge <N> --squash --match-head-commit <gated-sha>`.
- **After the merge:**
  1. Confirm every finished issue closed, and close manually any whose closing keyword was missed.
  2. Run `git fetch origin --prune`. Update a local `main` checkout only if it is your assigned checkout or the owner asked, and only when it is idle and clean: `git merge --ff-only --no-overwrite-ignore origin/main`. Otherwise report that it is behind.
  3. Retire the PR's remaining worktrees and its local and remote branches per [Worktree and Branch Cleanup](#worktree-and-branch-cleanup).

### Worktree and Branch Cleanup

Never remove the worktree you are running in; report whether it is clean and ready to retire. Retire only worktrees and branches that belong to your PR, unless the owner asks for a wider sweep. Keep anything that fails a check or cannot be checked, and report it.

1. **Worktree is idle and clean:** No agent is still assigned to it, no process has its working directory there (`/proc/*/cwd`), and no symlink in another checkout points into it. `git -C <worktree> status --short --ignored --untracked-files=normal` shows only rebuildable output such as `target/`, because `git worktree remove` deletes ignored files without warning.
2. **Commits are preserved:** The branch head is an ancestor of `origin/main`, equals the `headRefOid` of its merged PR (`gh pr view <N> --json state,headRefOid`), or, for a review worktree before the merge, is contained in `origin/<pr-branch>`. After a squash merge, `git branch -d` refusing is expected, so rely on the `headRefOid` match. No open PR uses the branch as head or base (`gh pr list --state open --head <branch>`, then `--base <branch>`). A failed or truncated PR query proves nothing.
3. **Remove:** Re-check status and head immediately before running `git -c status.showUntrackedFiles=normal worktree remove <path>` (never `--force`). Then delete the local branch, and delete a surviving remote branch pinned to the verified head: `git push --force-with-lease=<branch>:<sha> origin :<branch>`.

## Changing This Workflow

When fixing a recurring failure, work in order: **(1) delete** any existing rule causing or enabling it, **(2) fix a tool, default, or test** (or add a `doclint.toml` rule), **(3) replace** an existing line, and **(4) add** a standing rule only after verifying the failure recurred across multiple PRs, 1–3 cannot solve it, and it passes the removal test (keep a line only if an agent would act wrongly without it and no tool catches it). Keep current contracts and commands in reference docs, history in GitHub Issues/PRs, user-facing changes in [CHANGELOG.md](../../CHANGELOG.md), and implementation mechanics in code docstrings.
