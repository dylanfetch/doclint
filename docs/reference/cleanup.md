# Periodic cleanup reviews

Review the whole repository periodically or after a substantial refactor or dependency upgrade. For a [PR review](review-brief.md) or [post-merge cleanup](development-workflow.md#6-merge-when-ready), follow the linked procedure.

Start with an open question. What has become harder to change, verify, or remove? Follow the evidence across code, tests, scripts and docs. Use the seven audits below to catch blind spots after that first pass.

## Seven audits

1. **Duplicate code and silent drift.** Where do two places make the same decision? Compare their edge cases and identify the owner that could serve both. Check whether defaults, generated output and docs agree.
2. **Dependencies and workarounds.** Which pins still earn their keep? Check available upgrades, duplicate versions and compatibility branches. Identify workarounds an upgrade would remove and useful checks it would unlock.
3. **Weak tests.** What could break while the suite stays green? Check fixture validity and repeated coverage across layers. Use a small [seeded failure and clean control](testing-and-gates.md#test-hygiene--seeded-failure-discipline) to verify a suspect test.
4. **Stale instructions and docs.** Compare examples and commands with current behavior. Flag stale ones for correction or removal. For standing agent rules, propose only deletions or replacements with executable checks. Apply the [workflow removal test](development-workflow.md#changing-this-workflow).
5. **Dead code and old compatibility.** Trace remaining callers and public contracts before proposing deletions. Separate safe removals from changes that would affect downstream users.
6. **Implicit state machines and uncertainty.** Trace a lifecycle from entry through completion, failure and recovery. Which combinations of flags or sentinel values are legal? Name the owner of each transition. Look for skipped, unknown or partially completed operations reported as success, absence or zero.
7. **Post-change residue.** Revisit the affected area for temporary exceptions, fixtures, scripts, branches, worktrees and caches. Check ownership and active use before classifying anything as abandoned.

## Handback

Report the few findings that matter most, with evidence, impact and the smallest useful change. Distinguish verified problems from candidates that still need investigation. A review alone authorizes no deletions. Track follow-up work through the [development workflow](development-workflow.md#1-track-the-work-in-an-issue).
