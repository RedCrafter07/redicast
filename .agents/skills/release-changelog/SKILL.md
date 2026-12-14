---
name: release-changelog
description: >-
  Generate a GitHub release changelog for screen-cast (Miracast receiver) between
  two release tags (or from the latest tag to HEAD) matching the project's
  release-note convention. Use when the user asks to write a changelog, release
  notes, or summarize changes for a v0.x release.
---

# Release Changelog

Generate copy-ready GitHub release notes for screen-cast matching the project's changelog format.

> Note: GitHub release notes are plain Markdown. Keep formatting to headings, lists, bold, and inline code; no HTML or tables.

## 1. Determine the Revision Range

Run `git tag --sort=-creatordate` (ignore non-release tags):

- **Two tags named** (e.g. `v0.1.0 -> v0.2.0`): use `<from>..<to>`.
- **One target tag named** (e.g. `v0.2.0`): use `<previous-release-tag>..<target-tag>`.
- **No tag named**: if `HEAD` is on a release tag, use `<previous-release-tag>..<latest-release-tag>`; otherwise use `<latest-release-tag>..HEAD` (and note in the heading if `<to>` is not yet tagged).

Tags are `vX.Y.Z` (e.g. `v0.1.0`); pre-releases use `vX.Y.Z-rc.N`.

## 2. Inspect Every Commit in Range

Read all non-merge commits in the range:

```powershell
git log <from>..<to> --no-merges --format="--- %h %s ---%n%b"
```

If a commit message is terse, inspect `git show <hash> --stat` (or the diff) to verify user-visible behavior. Never guess or invent changes.

## 3. Decide What to Include

- **Include**: user-facing features (`feat`), performance improvements (`perf`), bug fixes (`fix`), Miracast compatibility changes (which sources connect, which codecs/resolutions work), packaging or installer changes, and user-visible refactors.
- **Omit**: internal-only commits (`chore(release)`, `docs(...)`, test-only `ci:` commits, fuzz-harness setup, developer scripts) unless they ship something user-facing (such as a new portable archive or installer).
- **Combine**: merge closely related commits into a single bullet and list each short 7-character hash in parentheses: ``(`abc1234`, `def5678`)``.

## 4. Format Rules

Return the changelog inside a single fenced `markdown` code block ready to paste into GitHub Releases.

### Structure

1. **Title**:
   ```markdown
   ## Changelog: `<from>` → `<to>`
   ```
2. **Sections** (include only sections with entries, in this order):
   - `### Features` — group into short, user-facing `#### <Area>` subsections when there are multiple distinct areas (e.g. `#### Windows`, `#### Linux`, `#### Protocol`, `#### Media`, `#### App`).
   - `### Performance` — for notable latency, memory, or decode improvements.
   - `### Bug Fixes` (or `### Bug Fixes & Improvements` if combining fixes with small user-visible refactors).
   - `### Installers & Packaging` — whenever portable archives, installers, or platform support changed (see below).
3. **Bullets**:
   - Pattern: ``- **Short bold title**: Plain-prose summary of what changed for the user. (`abc1234`)``
   - Mark UI labels in **bold** (e.g. **Allow**), settings in *italics* (e.g. *Settings → Device name*), and shortcuts, file extensions, CLI flags, or exact identifiers in `` `code` `` (e.g. `Esc`, `portable.flag`, `doctor`).
   - Keep bullets concise, concrete, and user-focused (what changed and why it matters, not internal crate or type names).
4. **Footer**:
   ```markdown
   ---

   **Full Changelog**: https://github.com/<owner>/screen-cast/compare/<from>...<to>
   ```
   Replace `<owner>` with the real GitHub owner before publishing; it is not yet known for this repo.

### Installers & Packaging

Mention, when it changed:
- **Portable builds**: the Windows zip (`screen-cast.exe` plus the GStreamer subset and `portable.flag`), and the Linux AppImage.
- **Installers**: the Windows MSI or NSIS installer (Start-menu entry, optional autostart, firewall rule) and the Linux `.deb`.
- **Platform support**: Windows 10 1903+ / 11, and Linux x86_64 with the required `wpa_supplicant` and Wi-Fi P2P support. Say so when the minimum requirement changes.

## Example Output

*Example only: the versions, hashes, and entries below are made up to show the format.*

```markdown
## Changelog: `v0.1.0` → `v0.2.0`

### Features

#### Windows
- **Cast from Win+K**: The receiver now accepts connections from Windows laptops using *Project* → *Connect to a wireless display*, with a prompt to allow each new device. (`a1b2c3d`, `e4f5a6b`)

#### App
- **Device name setting**: Sets the name shown to nearby sources in the tray menu and the connection prompt. (`c7d8e9f`)

### Bug Fixes
- **Stuck on black screen**: Fixed the window staying black after a source reconnected without a new **Allow** prompt. (`0a1b2c3`)

### Installers & Packaging
- **Portable zip**: Added the portable Windows build with `portable.flag`, which keeps config next to the executable. (`9f8e7d6`)

---

**Full Changelog**: https://github.com/<owner>/screen-cast/compare/v0.1.0...v0.2.0
```
