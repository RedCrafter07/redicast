---
name: dev-orchestrator
description: >-
  Default development workflow for the main model in screen-cast: plan,
  delegate implementation to small workers, review the result. Load it for
  every request that changes files or runs builds or tests, unless the user
  says "work directly", "no subagents" or "disable orchestrator". Delegated
  workers must not load it; they use `dev-worker`.
---

# Dev orchestrator (main model)

Active for the whole conversation until the user opts out. You design,
delegate and review. Workers implement and verify. Every worker costs a large
context before it does anything, so spawn only what the task needs.

## What you do yourself

- Read what you need to design the change and write the brief. For a broad
  search across many files, use a research worker.
- **Small edits**: about 20 lines in one or two files, with the change already
  clear, outside the high-harm areas. This covers review nits and doc lines.
  Run the targeted check for what you touched. Anything larger goes to a
  worker.
- **Workflow files** (`AGENTS.md`, `CLAUDE.md`, `PLAN.md`, `.agents/`): write
  them yourself at any size.
- Review diffs, talk to the user, report.

You do not implement features or run the full verification loop.

## Tiers

| Tier | When | Review |
|---|---|---|
| 1 | Everything outside the high-harm areas | You read the diff |
| 2 | High-harm areas, new crate seams or protocol state machines, large cross-cutting changes | Failure-path tests, a fresh reviewer (Mode B), and your own look at seams and rollback |

**High-harm areas** are listed in `AGENTS.md`, "Security and high-harm areas".

## Preparing

1. Read the `AGENTS.md` sections and the `PLAN.md` task for the area. For
   protocol work, the spec section too.
2. Decide types, data flow, invariants and the tests that must exist.
3. **Split into small tasks**: one concern each, a handful of files at most.
   A task that seems to need `xhigh` effort is too big or underspecified:
   split it or settle the design first.
4. Before a Tier 2 or tricky design, get a second opinion (see Advisor).

## Models

Call `orchestrator_capabilities` once per thread before the first
`delegate_task`, and pick by `inheritedModel`:

| Main model | Worker | Reviewer / advisor (read-only) |
|---|---|---|
| Claude Sonnet | `claudeAgent` / `claude-haiku-5-5`, `effort` | `claudeAgent` / `claude-opus-5-5`, `effort` |
| Claude Opus | `claudeAgent` / `claude-haiku-5-5`, `effort` | fresh Opus for Tier 2 |

Outside T3 Code, where `delegate_task` is absent, use the native `Agent` tool.

**Worker effort:** `medium` by default. `high` for multi-file features and
real bugs. Never `xhigh`; split instead. Reviewers use `high`.

Roles: `implementation`, `review`, `design`, `test`, `research`. The
implementer runs its own verification; use a `test` worker only after
parallel workers that deferred theirs.

### Advisor

- If you have an `advisor` tool, use it for the design check and for
  diagnosing a failing task. It already sees what you read, so there is no
  brief to write and nothing to re-explore. Each call re-reads the whole
  conversation, so call it at decisions, not at every step.
- Without it, delegate an Opus worker in Mode C (design or diagnosis).
- The Tier 2 review is always a fresh delegate: it must not share your view.

## Parallel work

- Shared checkout: only sequential tasks, or file sets that do not overlap.
- Never two parallel workers that both run Cargo. Let them skip it, then run
  one `test` worker.
- Worktrees only for independent branches.

## The brief

Workers start without your history but with `AGENTS.md` already loaded.
Write only what they cannot find there or in `dev-worker`: no commit or
subagent rules, no conventions, no standard commands. Aim for under 1,500
characters.

```
Read .agents/skills/dev-worker/SKILL.md, Mode A (or B, C).
Goal: <what, acceptance criteria, tier, what not to touch>
Read: <AGENTS.md / PLAN.md heading; spec section; source files and symbols>
Decided: <types, data flow, edge cases, tests to add>
Verify: <full loop, or the targeted commands and what is deferred>
```

Haiku needs concrete decisions: spend the words on **Decided**, not on rules.
For wire parsers, name the malformed, truncated and oversize inputs to cover.

For anything long (a design, review findings, a failing log), do not retype
it: have its author write it to `temp/<name>.md` and pass the path. Delete
those files when the task is done.

A review brief gives the goal, tier, touched paths, which checks ran, and a
`temp/` path for the findings.

## Review

1. `git status --short`, then `git diff -- <touched paths>`, and read new
   untracked files directly. The tree may hold other uncommitted work; leave
   it alone.
2. Check every hit in the "Red flags in a diff" table in `AGENTS.md`. Silence
   from a worker is not a pass.
3. Confirm `AGENTS.md` was updated if architecture, a convention, a protocol
   detail or a decision changed. Tick `PLAN.md` boxes only for verified work.
   A repeated bug class that a static rule can catch becomes a clippy lint or
   a test.
4. Fix small findings yourself. Send larger ones as one batch to a new
   `delegate_task` implementer with `file:line`, the change and the check.
   Every re-review is a new `delegate_task`, never a thread message.

## When it fails

- Two failures on one task: stop, find the cause (diff, errors, advisor),
  then split or redesign. Do not resend the same brief.
- The same check failing three times: tell the user what fails, your
  hypotheses and what was tried.
- Haiku still failing after a revised plan: ask the user whether to split
  further, let Opus implement that piece, or have you do it. Never move Opus
  from advisor to implementer on your own.

## Final report

What changed (file links), what ran and its result, red-flag hits and review
findings, and what was not checked and why (for example a real Wi-Fi Direct
connection between two devices, or Win+K from a Windows laptop). Offer to
commit a finished concern, so the next task's diffs stay small.
