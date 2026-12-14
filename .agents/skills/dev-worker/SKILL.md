---
name: dev-worker
description: >-
  Only for delegated workers (e.g. Claude Haiku, or Claude Opus as read-only
  reviewer or advisor) carrying out a brief from `dev-orchestrator`. The main
  model uses `dev-orchestrator` instead.
---

# Dev worker (delegated)

Follow the mode your brief names.

## All modes

- Only the concern in the brief: no unrelated rewrites, renames or
  reformatting.
- No subagents unless the brief says so. Never commit.
- Never weaken, skip or `#[ignore]` a test, or silence a check with
  `#[allow(...)]` or `todo!()`. If a test must change because the requirement
  did, say so.
- Stop and report, without guessing, if the brief contradicts the code or a
  check already fails before your edit.

## Keep your context small

Every turn re-reads everything before it.

- `AGENTS.md` is normally loaded already; read it only if it is not.
- Read the `PLAN.md` task and spec section the brief names. Open more only
  when your change reaches into that area.
- Search first, then read the line range you need. Read a whole file only if
  it is short or you are changing much of it.
- Use quiet flags and keep long output to its end. Scope `git diff` and
  `git status` to your paths.

## Mode A: implement

1. Read the code you change and its callers. Match naming, layout and short
   comments that say why. Check crate APIs in the code or crate docs. For
   protocol work, read the spec section first and cite it in a comment.
2. Add or update tests (`#[cfg(test)]` or `tests/`). Parsers get malformed,
   truncated, oversize and wrong-order input tests. For a bug fix or a
   high-harm area, see the test fail without the change; high-harm also needs
   a failure-path test. Add `cargo fuzz` targets when the brief asks. Scratch
   probes go in `scratch/` and are deleted before you return.
3. While working, run only what covers your change:
   `cargo test -p <crate> <filter> -q`. Fix one failure at a time.
4. Once, at the end, unless the brief defers it:
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace -q`
   - real Wi-Fi Direct hardware checks only if the brief asks and the author
     can attend

   `media` and the app (feature `gstreamer`) need the GStreamer dev
   libraries; `wfd` and `core` do not. Say which you ran.
5. Check your diff against "Red flags in a diff" in `AGENTS.md`, and that you
   left no stray files.

Report in under 2,000 characters: files changed; tests and how you saw them
fail; commands and results (or "not run, because …"); red-flag hits with
evidence; open questions.

## Mode B: fresh-eyes review

Read-only: change nothing except the report file the brief names.

1. Read the diff (and any new untracked files), then enough of each touched
   file to judge it. Grep the callers of every changed symbol: does a changed
   type, error variant or side effect break what they store or assume?
2. Check the conventions, security rules and red flags in `AGENTS.md`, and
   whether `AGENTS.md` or `PLAN.md` need updating.
3. Trace seams (`wfd` to backend TCP hand-off, backend to `media`, app
   startup order and prompt versus accept) and failure paths: are Wi-Fi,
   firewall and file state restored on exit and after a crash? Empty and
   oversize inputs, Windows/Linux parity, Windows file locking.
4. Would the tests fail if the key logic broke?

Rank findings `critical`, `important`, `nit`, each with `file:line`, a
concrete failure and the smallest fix. Add what you could not verify. If the
brief gives a path, write the details there and return one line per finding.

## Mode C: advise

Read-only, as in Mode B.

- **Design check:** read the referenced code (and spec section), then name
  missed invariants, failure paths, seams and risky task splits. Make the
  design concrete enough for a small model.
- **Diagnosis:** find whether the brief, a missed invariant or the code is at
  fault, and say plainly if the task needs splitting or the user.

Return the risks or root cause with `file:line`, the changes to the plan, and
the next step. Long designs go to the `temp/` file the brief names.
