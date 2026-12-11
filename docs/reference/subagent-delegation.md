# Subagent Delegation

Single source of truth for non-review role model assignments and delegation rules in `dylanfetch/doclint`. For plan and PR reviewer assignments, see [review-brief.md](review-brief.md).

## Role Assignments

Every spawn explicitly names both model and effort (effort follows the role, never the parent's own setting). Raise or change a role's model/effort only on measured benefit or owner direction.

| Role | Provider / Model | Effort | Notes |
| --- | --- | --- | --- |
| **Planning** | Claude `claude-fable-5-2` | `high` | Non-trivial issue plans before coding; reviewed by Astra per [review-brief.md](review-brief.md) |
| **Implementation** | Claude `claude-opus-5-5` **or** Antigravity `gemini-4-neon` | `high` (Opus) / `xhigh` (Neon) | Code-writing agents run in host-managed isolated worktrees |
| **Research / exploration** | Claude `claude-sonnet-5-5` | `high` | Read-only codebase/docs exploration and retrieval |
| **Routine non-code chores** | Codex `gpt-6-luna` **or** Claude `claude-haiku-5-5` | `high` | Fixed procedures requiring no code changes; never used for code work |

## Delegation Rules

- **Fresh agent per task:** Launch a fresh agent per task and close it when done. Never reuse a finished agent or give a waiting implementer new work.
- **Keep spawn prompts compact:** Pass only task scope, issue/PR link, base branch/prerequisites, verification targets, agent role/model/effort, and explicit authorizations. Never paraphrase `AGENTS.md`, [development-workflow.md](development-workflow.md), or [review-brief.md](review-brief.md) into spawn messages.
- **Host-managed worktree isolation:** Every code-touching agent runs in its own isolated worktree assigned by the host, working on disjoint files from concurrent branches.
- **Verify from the worktree, not the report:** Inspect the actual diff/PR and confirm `python3 scripts/check.py` passed on the final head before accepting work or merging.
- **Non-blocking messaging & background work:** Prefer queued messages over interrupting active tool calls, and run long jobs asynchronously with explicit timeouts rather than polling.
