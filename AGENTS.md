# Redicast

A small Rust app that receives **Miracast** (Wi-Fi Display) so Windows and
Linux laptops can cast their screen to it over **Wi-Fi Direct**. Targets:
**Windows 10 1903+/11** and **Linux** (both must work). Ships as a portable
build plus an installer per OS. Full plan and task list: `PLAN.md`.

## Working here (AI assistants)

This file is the one instruction file for every coding assistant on this
repo. Codex and others read `AGENTS.md` directly; Claude Code reads
`CLAUDE.md`, which only imports this file. Put nothing else in `CLAUDE.md`
and add no other assistant-specific file: one file, so assistants never
disagree.

### Keeping this file current

- **This file is the shared memory** for project facts. When a change adds
  or alters architecture, a convention, a protocol detail or a decision,
  update the matching section here in the same commit, written as the
  current state (no change logs).
- **`PLAN.md` is the task list.** Tick boxes when work is verified, not
  when it is written. Add discoveries (new risks, spike results) there.

### How to work

**Default workflow (`dev-orchestrator` / `dev-worker`):** Unless the user
explicitly asks to work directly (`"work directly"`, `"no subagents"`,
`"disable orchestrator"`), the main model MUST load
`.agents/skills/dev-orchestrator/SKILL.md` and act as planner, orchestrator
and reviewer. It delegates implementation and verification to **Claude
Haiku** workers (`.agents/skills/dev-worker/SKILL.md`), uses **Claude Opus**
as read-only advisor and Tier-2 reviewer, and edits files itself only for
the small changes the skill allows.

1. **Understand first.** Read the files you will touch and their callers.
   Look for an existing helper before writing one. Check APIs in the code or
   the crate docs; do not guess. For protocol work read the spec section
   first (Wi-Fi Display Technical Specification v2.1, MS-MICE) and cite it
   in a comment.
2. **Small, reviewable changes.** One concern per change, following the
   existing structure; no unrelated rewrites, renames or reformatting.
3. **Match the code around you**: names, file layout, short comments in
   plain prose that say why.
4. **Verify** before calling work done (see Commands). Add or update tests
   for pure logic. Parsers get malformed-input tests.
5. **Report honestly**: what changed, what ran and its result, and what
   could not be tested (real Wi-Fi Direct needs hardware and two devices;
   say "not run, because ...").
6. **Ask only when blocked** on a decision that is the author's to make;
   otherwise take the conventional choice and say so.
7. **Commit only when asked.** The author signs commits with GPG and must
   be present: never commit, amend or push on your own, never skip hooks or
   signing. Conventional Commits, one concern per commit, staged by file.
   Never commit secrets, captures, logs or build output.

## Commands

```
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p redicast            # the app
cargo run -p redicast -- doctor  # check Wi-Fi Direct support (planned)
cargo run -p redicast --features gstreamer -- sink --source <ip> --bind <ip> [--transcript <file>]
```

GStreamer dev libraries are only needed for the `media` crate and the app
(feature `gstreamer`); `wfd` and `core` build and test without it.

## Architecture (planned; mark sections done as they land)

Cargo workspace, `crates/*`:

- `wfd`: pure protocol logic, no OS code. RTSP sink state machine
  (M1 OPTIONS, M2, M3 GET_PARAMETER, M4 SET_PARAMETER, M5 trigger SETUP,
  M6 SETUP, M7 PLAY, M8 TEARDOWN), WFD parameter parsing/negotiation,
  RTP + MPEG-TS plumbing helpers. Fully unit-testable against a fake source.
- `core`: config, device name, events, the `Backend` trait (start,
  stop) and shared error type.
- `backend-linux`: Wi-Fi Direct via `wpa_supplicant` D-Bus (`zbus`): set the
  WFD information element, start an autonomous P2P group owner, WPS PBC
  accept, small DHCP server for the group, then connect to the source's RTSP port
  (the source listens, the sink connects) and drive `wfd`.
- `backend-windows`: wraps `Windows.Media.Miracast.MiracastReceiver` (OS does
  Wi-Fi Direct + RTSP, we get a `MediaSource`). Fallback if the spike fails:
  own stack like Linux, using `Windows.Devices.WiFiDirect`.
- `media` (done for the Pi; feature `gstreamer`, off by default): `udpsrc` ->
  `rtpjitterbuffer` -> `tsdemux` -> `h264parse` -> `v4l2h264dec` -> `kmssink`,
  video only. `capssetter` relabels `constrained-high` as `high`, which the
  decoder does not list. A generic desktop pipeline with AAC is still planned.
- `app` (binary `redicast`): `sink` subcommand (done): the blocking RTSP
  driver around `wfd` and the pipeline, no threads or async. Tray icon,
  device-name setting, fullscreen video window and `doctor` are planned.
- `xtask`: packaging (portable archives, installers).

## Decisions made

- **Rust, Cargo workspace, edition 2024, no async runtime in `wfd`** beyond
  what the transport needs (`tokio` in backends/app only).
- **Windows: OS `MiracastReceiver` first.** Works from an unpackaged Win32
  process: MTA thread, `CreateSession(None)` (a `CoreApplicationView` is not
  available and not needed; we render the `MediaSource` ourselves), subscribe
  to `MediaSourceCreated` before `Start()`. Do not call from an STA/UI thread.
- **Linux: own sink over `wpa_supplicant` D-Bus**, not a wrapper around
  miraclecast (it needs NetworkManager/wpa_supplicant stopped, runs root
  daemons, depends on glib). Coexistence with NetworkManager is a spike.
- **GStreamer** for demux/decode/render. Bundled on Windows; a system
  dependency (or bundled in the AppImage) on Linux.
- **UI**: tray icon + one fullscreen window. No settings page until needed.
- **Licence**: `MIT OR Apache-2.0`.
- **Media path is per backend.** Windows Wi-Fi Direct: the OS decodes, and
  `backend-windows` hands a `MediaSource` to the app, which plays it with
  `MediaPlayer` into a Composition surface on our window (no bundled
  GStreamer on Windows v1). `media` (GStreamer) consumes H.264/MPEG-TS bytes
  for Linux, and later MICE and Iroh (remote casting, `PLAN.md` Phase 7a).
- **Connection approval fails closed.** `AuthorizationMethod =
  ConfirmConnection`, one connection at a time, deferral completes only on
  user accept; deny, timeout (30 s) or any error calls `Disconnect` first.
  Remote device names are hostile input (sanitized); PINs are never logged.
- **Not in scope yet**: UIBC (input back-channel), HDCP content protection,
  Miracast over Infrastructure (MS-MICE), multiple simultaneous sources.
  The `wfd` crate must not make MICE hard to add later (it reuses RTSP).

## Security and high-harm areas (always Tier 2)

Everything arriving over the air is hostile input.

- RTSP, SDP/WFD parameter, RTP and MPEG-TS parsers: bounds-checked, no
  `unwrap` on wire data, size limits, fuzz targets (`cargo fuzz`).
- Changing system Wi-Fi state (P2P group, interface mode, firewall rules,
  `wpa_supplicant` config): must be undone on exit and on crash recovery;
  never leave the user's normal Wi-Fi broken.
- Connection acceptance (WPS PBC / user prompt): a nearby device must not
  connect silently.
- Privileges (CAP_NET_ADMIN, root, UAC, firewall, installer actions).
- Deleting or overwriting files (installer, updater, config).

## Red flags in a diff

Check every hit before calling work done.

| Pattern in `git diff` | Needed |
| --- | --- |
| `unwrap(`, `expect(` or `[i]` indexing on wire data | Bounds-checked (`get`, `?`, typed error) with a malformed-input test |
| `unsafe` | Only where FFI forces it (`backend-windows`), with `// SAFETY:` |
| `Command::new`, shell-outs | Tier 2; fixed arguments, no shell string building |
| `remove_dir_all`, `remove_file`, `rename`, `fs::write`, `File::create` | Old config and installer data survives failure at every step, with a failure-path test |
| Wi-Fi, P2P, firewall or `wpa_supplicant` change (D-Bus, `netsh`, interface mode) | Restored on exit and crash recovery, tested or hardware-checked |
| `cfg(target_os` outside `backend-*` or the app's platform module | Move it into the backend crate |
| New `[dependencies]` entry | Licence fits `MIT OR Apache-2.0`, `cargo tree` weight checked, not a few-line helper |
| `#[allow(`, `todo!()`, `unimplemented!()` | Fix the cause or justify it in the report |
| `tracing`, `println!`, `dbg!` near frame, buffer or pairing data | Metadata only; never screen content or pairing secrets |
| Changed `pub` item in `wfd` or `core` | Every workspace caller checked, including what it stores or assumes |
| Removed or replaced dependency or helper | Unused dependency removed, stale comments and docs updated |

## Conventions

- `#![forbid(unsafe_code)]` in every crate except where FFI makes it
  unavoidable (`backend-windows`); each `unsafe` block carries a `// SAFETY:`
  comment.
- Library crates return typed errors (`thiserror`); the app uses `anyhow`.
- Logging via `tracing`; never log screen content or pairing secrets.
- Platform code behind `cfg(target_os)` in its own crate, never scattered
  through shared crates.
- Protocol constants live in one module per spec with section references.
- `redicast sink` (decided): the pipeline reaches READY (RTP port bound)
  before connecting, and each session gets a new one. It retries every 500 ms
  until stopped; only a pipeline that cannot be built ends the program. It asks
  for an IDR until the first frame, after a reconfiguration and on packet loss,
  at most once a second. After a reconfiguration it rebuilds only on a media
  error. It runs without root. The optional transcript holds RTSP only, capped
  at 1 MiB.
- M3 reply: Windows 11 silently sends no M4 to a reply it dislikes. The values
  in `negotiate` are the ones that worked; test a change to them against real
  Windows.
- `wfd` session limits (decided): 30 s from `Sink::new` to the first PLAY reply;
  at most 4 stray CRLF pairs before a message; a source TEARDOWN is accepted
  once M6 has given a session; the M6 reply `Transport` is ignored; drivers
  read at most 24 KiB at a time (over 48 KiB in one call closes).
- The `wfd` state machine does no I/O and never reads the clock: the caller
  passes time and bytes in, so tests inject both.
- Check the size of wire data against its limit before allocating for it.
- No new dependency for a few lines of code; check `cargo tree` weight.
