# Agent Guide

Shared routing layer for every agent working in `dylanfetch/doclint`. Keep this file limited to rules that bind **every** agent plus the task routing table below. Read the owning doc directly — never paraphrase repo rules into launched thread or subagent prompts.

## Essential Rules

- **Follow the current operator request.** Historical docs and old plans are context, not authorization to resume work.
- **Past decisions and dependency pins have a shelf life.** When an older constraint or stale crate/toolchain pin forces a workaround or blocks meaningfully better tooling, flag it in one sentence and recommend overturning or upgrading it instead of silently working around it.
- **Follow [Development workflow](docs/reference/development-workflow.md) end-to-end for changes.** Track live work in GitHub Issues (`dylanfetch/doclint`, no parallel markdown trackers); opening a PR is not a handback point, and merge into `main` only under the merge policy.
- **Commit coherent chunks locally as you go.** Push at passing milestones, or push WIP checkpoints to a draft/feature branch before long operations or usage limits.
- **Keep docs lean and in sync in the same PR.** Whenever CLI flags, config keys, rule codes, defaults, or workflows change, update or delete affected reference docs in the same branch. Reference docs hold current contracts and commands; history, rationale, and changelogs live in GitHub Issues/PRs; code internals live in docstrings.
- **Keep the core 100% generic and open-source.** Never hardcode repo-specific or vault-specific conventions into `src/`. All domain rules belong in declarative `doclint.toml` primitives (tested with generic fixtures).
- **Hand back the owner's action, not an audit dump.** Explain what changed in plain English and give only what needs their eyes. Leave file inventories, SHAs, and logs in Git and PRs.
- **Surface only one-way doors; never attribute agent choices to the owner.** Stop for the owner only on decisions that are costly or impossible to reverse (never bundling a decision reversal or cost increase). For reversible choices, make the call and state it in your final report.
- **Respect the shared host.** Work inside your assigned worktree, never kill sibling processes by name (`pkill`/`killall`/`pgrep -f`), and run long jobs asynchronously with explicit timeouts rather than polling.
- **Keep each rule in one place.** Link to the owning doc below instead of restating its rules here.

## Read by Task

| Task | Read before acting |
| --- | --- |
| Reviewing the codebase for cleanup or accumulated maintenance work | [Periodic cleanup reviews](docs/reference/cleanup.md) |
| Taking a change from issue to merged PR (planning, branching, PRs, review, merging, cleanup) | [Development workflow](docs/reference/development-workflow.md), [Architecture](docs/architecture.md) |
| Writing or modifying Rust code | [Rust standards](docs/reference/rust-standards.md), [Architecture](docs/architecture.md) |
| Reviewing a plan or pull request | [Review brief](docs/reference/review-brief.md) *(read from `origin/main`)* |
| Writing or running tests, seeded-failure proofs, or the local quality gate | [Testing and local gates](docs/reference/testing-and-gates.md) |
| Running real-repo evaluations, mutation audits, or ecosystem sweeps | [Evaluation harness](docs/reference/evaluation.md) |
| Delegating to subagents or choosing models/effort | [Subagent delegation](docs/reference/subagent-delegation.md) |
| Designing modules, rule engines, config schema, or Tier 3 decision models | [Architecture](docs/architecture.md) |
