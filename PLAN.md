# Redicast: plan

Legend: `[ ]` todo · `[x]` done and verified · **T1/T2** = review tier from
`.agents/skills/dev-orchestrator/SKILL.md` · **Opus** = needs a read-only
design/review pass.

## 1. Goal

A small Rust app that acts as a **Miracast sink** (receiver). Windows
(Win+K / *Project*) and Linux (GNOME Network Displays and similar) laptops
find it over **Wi-Fi Direct**, connect, and their screen plus audio appear in
a fullscreen window. Delivered as a **portable** build and an **installer**
for Windows and Linux.

## 2. How Miracast works (what we must build)

1. **Discovery.** Sink advertises as a Wi-Fi Direct (P2P) device whose beacon
   and probe responses carry the **WFD information element** (device type
   primary sink, RTSP control port 7236, max throughput).
2. **Group formation.** Source and sink negotiate a P2P group (WPS push
   button). One side becomes group owner; the group is its own small IP
   network, so something must hand out addresses (DHCP).
3. **Session control, RTSP over TCP.** The sink connects to the source on port
   7236 and the capability exchange runs:
   M1 `OPTIONS` (source to sink), M2 `OPTIONS` (sink to source), M3
   `GET_PARAMETER` (sink reports codecs, resolutions, RTP ports), M4
   `SET_PARAMETER` (source picks), M5 `SET_PARAMETER` with
   `wfd_trigger_method: SETUP`, M6 `SETUP` (sink to source), M7 `PLAY`,
   M16 `GET_PARAMETER` keep-alive, M8 `TEARDOWN`.
4. **Media.** H.264 video + AAC or LPCM audio, muxed in **MPEG-TS**, carried
   in **RTP over UDP** to the port the sink announced (profile `RTP/AVP/UDP`; sources may reply `RTP/AVP`, UDP by
   default, RFC 2326 §12.39).
5. **Windows quirks.** Windows sources require Microsoft's WFD extension
   attributes in the M3/M4 exchange; miraclecast's `protocol-extension`
   example is the reference.

## 3. Reality check and risks

| Risk | Impact | Mitigation |
|---|---|---|
| Wi-Fi adapter lacks P2P group-owner support (many Intel cards) | Linux sink cannot work at all on that machine | `doctor` command checks `iw phy` for `P2P-GO`/`P2P-client`; document supported chipsets; clear error in UI |
| `MiracastReceiver` may need a packaged (MSIX) app / `CoreApplicationView` | Windows plan B costs weeks | Spike first (Phase 1); fall back to own stack or an MSIX-packaged build |
| NetworkManager vs `wpa_supplicant` fight over the interface | Linux P2P unreliable, user's Wi-Fi breaks | Spike (Phase 2); prefer a dedicated P2P interface via `p2p-device` virtual interface; restore on exit |
| Windows source RTSP quirks, no public sink docs | Handshake fails in odd ways | Copy miraclecast's extension handling; capture with Wireshark; record fixtures as tests |
| Latency / audio sync | Feels laggy | Low-latency pipeline (`sync=false` video, small jitterbuffer), measure early |
| Iroh route: Windows may not list a fake MICE sink, or not project to the same machine | Win+K trick fails; falls back to sender app | Spike in Phase 7a before any relay work |
| Hostile input from nearby devices | RCE in a parser | Safe Rust, size limits, fuzzing, Tier 2 review (see `AGENTS.md`) |
| Needs two real devices to test end-to-end | Slow feedback | Loopback tests with a fake source (`gst-launch` + scripted RTSP); GNOME Network Displays dummy mode |
| GStreamer bundling size / licences | Big portable build, LGPL obligations | Ship only needed plugins; LGPL plugins only (`gst-libav` decided in Phase 3) |

## 4. Design choices and why

- **Shared protocol crate (`wfd`) with no OS code.** The hard, bug-prone part
  (RTSP + negotiation) is testable on any machine and by fuzzing, independent
  of Wi-Fi hardware. Backends only provide "a connected TCP stream and a UDP
  port".
- **Windows uses the OS receiver first.** `Windows.Media.Miracast.MiracastReceiver`
  (Win10 1903+) handles Wi-Fi Direct, RTSP and the Microsoft extensions and
  hands us a `MediaSource`. That removes the riskiest 80% on Windows. Cost:
  tied to what the OS API allows (packaging, UI integration).
- **Linux: own sink over `wpa_supplicant` D-Bus.** Only maintained path that
  does not require stopping the system network stack and root daemons.
  `zbus` is pure Rust. Cost: we own group-owner setup and DHCP.
- **GStreamer for media.** MPEG-TS demux, H.264 hardware decode (VA-API,
  D3D11/MF), AAC and rendering already exist and are battle-tested;
  `gstreamer-rs` is mature. Alternative (FFmpeg) loses on render/audio
  plumbing; native-only doubles the code.
- **Tray app + one fullscreen window.** A receiver is idle most of the time;
  tray icon shows state and holds the name/quit actions. No settings UI
  until proven needed.
- **Portable = self-contained directory/archive, config next to the binary**
  (`portable.flag` file switches config to the app directory, otherwise
  per-user config dir).
- **Out of scope for v1:** input back-channel (UIBC), HDCP, MICE
  (infrastructure Wi-Fi). MICE is a good v2 because it avoids Wi-Fi Direct
  hardware limits and reuses the `wfd` RTSP code.

## 5. Packaging plan

| Target | Portable | Installer |
|---|---|---|
| Windows x64 | zip: `redicast.exe` + `portable.flag` (GStreamer only if MICE/Iroh paths ship) | MSI via WiX (`cargo-wix`) or NSIS; Start-menu entry, optional autostart, firewall rule for TCP 7236 + UDP RTP range (UAC, Tier 2) |
| Linux x86_64 | AppImage (bundles GStreamer subset) | `.deb` (`cargo-deb`) depending on system GStreamer; Flatpak later (needs `--system-talk-name=fi.w1.wpa_supplicant1`) |

Built by `xtask` and CI (GitHub Actions matrix). Linux arm64 and macOS: not
planned.

## 6. Task list

### Phase 0: project skeleton (T1)
- [x] Adapt `.agents/skills/*` from RedNotes Plus wording to this project
- [x] `git init` (no commit: author signs with GPG)
- [x] `AGENTS.md`, `CLAUDE.md`, `PLAN.md`
- [x] Cargo workspace: `crates/{wfd,core,app,xtask}` (edition 2024, resolver 3, shared `[workspace.package]`, `[workspace.lints]`)
- [x] `.gitignore`, `rustfmt.toml`, `clippy.toml` if needed, `LICENSE-MIT`, `LICENSE-APACHE`, `README.md`
- [ ] CI (workflow written, **not yet run on GitHub**): fmt, clippy, test on `windows-latest` + `ubuntu-latest`
- [x] `cargo fmt`, `clippy -D warnings`, `cargo test` green on the empty skeleton (Haiku-verified, Windows, rustc 1.98.1)

### Phase 1: Windows spike and backend (T2, Opus design check first)
- [x] Spike: tiny binary calling `MiracastReceiver` (`windows` crate, feature `Media_Miracast`) unpackaged; report whether `CreateSession` works without a `CoreApplicationView`
- [x] (not needed) If blocked: spike MSIX-packaged variant (sparse package) and record the result in `AGENTS.md`
- [ ] If still blocked: decide fallback (own stack via `Windows.Devices.WiFiDirect`); ask the author
> **Spike result (2026-12-09, Windows 11, Intel Wi-Fi, unelevated):** unpackaged
> Win32 works. `RoInitialize(MTA)`, `MiracastReceiver::new()`, then
> `CreateSession(None)` (passing `CoreApplication::MainView()` or
> `GetCurrentView()` fails: `0x8000000E` / `0x80070490`), subscribe
> `MediaSourceCreated`/`ConnectionCreated`/`Disconnected`, then `Start()` gives
> `ListeningStatus = Listening`. Not yet verified: a real source connecting,
> `MediaSource` rendering, `ConnectionCreated` deferral/PIN prompt, and
> `Close()` (status still said Listening in-process; only process exit stopped
> it). Throwaway code: `scratch/spike-miracast/src/main.rs` (gitignored).
- [~] Manual (author): Win+K from a second Windows laptop discovers the spike while it runs: **discovery confirmed**; connect/stream not yet tested (the spike takes no connections)
**Design (Opus review, 2026-12-09), decisions:**
- **Render:** `MediaPlayer` (`RealTimePlayback`, `CommandManager` disabled) into a
  Composition surface on our HWND: `CreateDispatcherQueueController` ->
  `Compositor` -> `ICompositorDesktopInterop::CreateDesktopWindowTarget` ->
  `SpriteVisual` with `CreateSurfaceBrushWithSurface(player.GetSurface(..))`,
  `SetSurfaceSize` on resize. No copy, no own D3D device, audio/AV sync from
  MediaPlayer. Frame-server mode and XAML islands rejected (extra copy/latency,
  heavy runtime).
- **Approval (Tier 2, fail closed):** `AuthorizationMethod = ConfirmConnection`,
  `RequireAuthorizationFromKnownTransmitters = true`, `MaxSimultaneousConnections = 1`,
  `AllowConnectionTakeover = false`. In `ConnectionCreated`: take the deferral,
  emit `ConnectionRequest`; accept = `Complete()`; deny/timeout (30 s)/error/shutdown =
  `Disconnect(ConnectionNotAccepted)` **then** `Complete()`. Disconnect any
  `MediaSourceCreated` for a connection not accepted. Transmitter name is
  hostile input: strip control chars, cap 64. `Pin()` shown, never logged,
  redacted in `Debug`. Prompt = `MessageBoxW` on a short-lived thread (toasts
  need an AUMID for unpackaged apps). "Remember device" after v1 via our own
  config (MAC list), not the OS `KnownTransmitters`.
- **Threads:** `miracast` thread (MTA, RAII `RoInitialize`) owns receiver +
  session, loops on one `mpsc` (commands + handler events, `recv_timeout` for
  deadlines); main thread owns winit, compositor, `MediaPlayer`. No tokio.
  Stop: disconnect all, remove handler tokens, `Close()`, drop session then
  receiver, `RoUninitialize`; app joins 3 s then exits regardless.
- **Seams in `core`:** `ConnectionId`, `Event`, `Command`, `Secret`, pure
  `Approval` state machine with injected `Instant`. No `Backend` trait until
  Linux lands. Video is not in `core`: `backend-windows` hands a `MediaSource`
  to the app (`cfg(windows)`).
- **Windows v1 needs no bundled GStreamer** (OS decodes). GStreamer is for
  Linux, MICE, Iroh.
- **Open risks to settle in T0:** does the OS also prompt on `ConfirmConnection`;
  can `MediaSourceCreated` fire before the deferral completes; what `Pin()`
  holds; do `DisconnectAllAndApplySettings` settings persist system-wide
  (`AccessDenied` if "Projecting to this PC" is on); why `Close()` does not
  stop listening (async status? handlers keeping session alive? receiver not
  dropped? only process exit?). Decisive test: second laptop's Win+K list
  after `Close()`.

**Tasks** (each: fmt, clippy `-D warnings`, test):
- [~] **T0a built** (`scratch/spike-miracast/src/bin/approval.rs`, README has run order). Selftest dry run, no source: after `Close()` a fresh `GetStatus()` still says Listening for ~250 ms, then NotListening, in modes a and b (so the earlier "stays Listening" was lag, in-process at least); each status call after Close takes ~250-280 ms. **Waiting on the author's real-source runs** (y/n prompt, Pin, system prompt?, MediaSourceCreated vs deferral, Win+K after Close modes a/b/c, apply/persist/restore). T0b (render spike) follows.
> **T0a result (2026-12-14, real Windows source):**
> - `MediaSourceCreated` fires only after the deferral completes.
> - Refusing works with the default settings (`PinDisplayIfRequested`), also for
>   a transmitter the OS already marks `Allowed`; the source shows "could not
>   establish connection". No PIN was present.
> - Accepting leaves the source without a proper connection. Expected cause,
>   unverified: nothing consumes the `MediaSource`. T0b must confirm.
> - `Close()` with handlers attached delisted the PC in about 5 s; new receiver
>   after dropping all, about 15 s; handlers removed first, still listed (one run).
> - **Danger:** right after `DisconnectAllAndApplySettings` (status `Success`),
>   `BcastDVRUserService` hung in `StopPending` and every later
>   `GetCurrentSettings` failed with `0x800706BA`, restore included. Cause is
>   likely, not proven. Persistence is still unknown. The new `FriendlyName`
>   read back in-process but Win+K kept the PC name (unexplained; the hang may
>   be why). Proposed: never apply settings in v1 (drops T3 and `--name`);
>   author wants the name question looked at first.
> - Windows showed no confirmation prompt of its own.
> - `Disconnected` never fired in T0a, where nothing played the media.
> **T0b result (2026-12-14): video and audio work** (unpackaged, `MediaPlayer`
> into a Composition surface, 1920x1080 and 1920x1200 changes handled).
> - Two connections in one run both worked; `Disconnected` fired after each.
> - The first run got no connection while Windows Firewall asked about the new
>   exe; after allowing it, the next run connected. The installer needs a rule.
> - After disconnect the window keeps the last frame: hide the visual or the
>   window on `Disconnected`.
> - After closing the window the PC no longer shows in Win+K.
> - **The allow rule is required.** With the prompt cancelled (inbound block
>   rule, profile Public), connect and accept still work and `MediaOpened`
>   fires, but playback never starts and `MediaFailed` reports
>   `DecodingError` `0xC00D3E85` about 25 s later.
> - The target school PC gives the author no admin rights. Unverified option:
>   an MSIX package with network capabilities, which gets its rules at
>   install. Author decided: finish the Windows app first, then revisit.
> - After a reboot the original settings were back without any restore (the
>   restore had failed during the hang). Persistence without reboot: unknown.
> - Runs ended by Ctrl+C skip the stop sequence: T4 must handle Ctrl+C, console
>   close and window close.
- [ ] **T0 spike 2** (`scratch/`, author present, T2): stdin y/n deferral, composition render in a winit window, settings persistence, `Close()` hypotheses, event order, `Pin` contents; write results here
- [x] **T1 `core`** (T2; audited `approval.rs` logic by hand, 3 mutation proofs, 31 core tests, fmt/clippy/test green; caller must run `sanitize_name` on names and disconnect on `Verdict::Reject`/`expire`): `ConnectionId`, `Event`, `Command`, `Secret` (redacted Debug), name sanitizer, `Approval` with unit tests (timeout rejects, late accept ignored, second request rejected, media for unaccepted id rejected, deny is default)
- [ ] **T2 `backend-windows` skeleton** (T1, `unsafe`): crate lints (`unsafe_code = "deny"`, `#[allow]` only in `ffi.rs`, `// SAFETY:` on each block), RAII COM guard, `probe()`
- [ ] **T3 settings backup/restore** (T2, only if T0 shows persistence): backup before apply, restore on start and stop, failure-path test
- [ ] **T4 receiver thread** (T2): handlers, deferral driven by `Approval`, stop sequence, fail closed on every error path
- [ ] **T5 app window** (T1, `unsafe`): dispatcher queue, compositor, `DesktopWindowTarget`, `MediaPlayer`, resize
- [ ] **T6 wiring** (T2): `MessageBoxW` prompt, `--name`; manual: Win+K from the second laptop: prompt appears, deny disconnects, allow streams with audio
- [ ] Dependencies approved for this phase: `windows` 0.101 (features `Foundation`, `Foundation_Collections`, `Foundation_Numerics`, `ApplicationModel_Core`, `Media_Miracast`, `Media_Core`, `Media_Playback`, `System`, `UI`, `UI_Composition`, `UI_Composition_Desktop`, `Win32_Foundation`, `Win32_System_WinRT`, `Win32_System_WinRT_Composition`, `Win32_UI_WindowsAndMessaging`), `winit` 0.30; no tokio

### Phase 2: WFD protocol crate (T2, Opus design done 2026-12-09)

Design (Opus): no dependencies, `wfd` independent of `core`. Spec details
tagged **[verify]** come from memory/miraclecast, not the WFD v2.1 PDF; confirm
against a real capture.

- Layout: `spec.rs` (constants + section refs), `rtsp/{method,message,parse}.rs`,
  `params/{video,audio,simple}.rs`, `negotiate.rs`, `session.rs`.
- Parser: stateless `parse(&[u8]) -> Result<Parsed, ParseError>` + `Framer`;
  named limits (`MAX_LINE` 1 KiB, `MAX_HEAD` 8 KiB, `MAX_BODY` 16 KiB,
  `MAX_HEADERS` 32, `MAX_URI` 256, `MAX_PARAMS` 64). Reject duplicate
  `Content-Length`/`CSeq`/`Session`, `Transfer-Encoding`, obs-fold, bare CR, `$`
  interleaved frames; digits-only numeric parsing (no `+`); compare lengths
  before allocating; error variants never carry wire bytes.
- Output side: validated newtypes (`Uri`, `SessionId`); writer refuses CR/LF/NUL
  and computes `Content-Length` itself (CRLF injection via M4 URL/Session id).
- Session: `Sink::handle(Input, Instant) -> Vec<Output>` (pure, injected clock),
  `Connection::on_bytes`. One sink request in flight, reply matched by `CSeq`,
  unknown-CSeq response closes. States: AwaitM1 -> AwaitM2Reply -> AwaitM3 ->
  AwaitM4 -> AwaitTrigger -> AwaitSetupReply -> AwaitPlayReply -> Playing/Paused
  -> TearingDown -> Closed. Keep-alive: `Session` timeout (default 60 s, clamp
  10..=300) + 5 s grace **[verify]**. M13 IDR request <= 1/s while Playing.
- Media contract: `MediaEvent::{Prepare(StreamConfig), Start, Pause, Stop,
  Reconfigure}`; `Start` emitted when M7 is sent; `Stop` on every close path.
  The driver binds the UDP port before creating the `Sink`.
- Advertise `Capabilities::desktop()` (CBP+CHP up to level 4.2, CEA `0001BDEB`,
  LPCM + AAC), `baseline()` (640x480p60 CBP) as fallback. No HDCP, no UIBC.
  Microsoft `microsoft_*` params answered `none`, unknown params omitted.
- Fuzz crate `crates/wfd/fuzz` (nightly) outside the workspace and CI; a
  deterministic mutation test runs in `cargo test`.

Tasks (each: fmt, clippy `-D warnings`, test):
- [x] **W1** (T1, audited, 12 wfd tests, mutation proof) `rtsp/method.rs`: fix doc comments (M1/M2 OPTIONS both ways, M3+M16 GET_PARAMETER, M4+M5+M13 SET_PARAMETER, M6 SETUP, M7 PLAY, M8 TEARDOWN), add `Pause` (M9), `MethodToken` (unknown methods answered 501), rename `Error` -> `UnknownMethod`, add `spec.rs`
- [x] **W2** (audited; 38 wfd tests; 2 mutation proofs) `rtsp/message.rs`: `Headers`, `Request`, `Response`, `Uri`, `SessionId`, `write()` with injection tests
- [x] **W3 + W3b** (97 wfd tests; Opus review findings I1/I2/N1-N8 fixed; 6 mutation proofs; test gap: Session case missing from the generic once-only test). `rtsp/parse.rs`: `parse()` with every limit and `ParseError` variant; full malformed-input matrix. **Opus review after.**
- [x] **W4** (audited framer.rs by hand; 113 wfd tests; 3 mutation proofs; extra triggers for NUL/bare-CR/`$`) `Framer`: every split point of a 3-message stream, buffer cap
- [x] **W5** (175 wfd tests; 3 mutation proofs; `parse_hex_exact` deferred to W6) `params`: bodies, `wfd_client_rtp_ports`, `wfd_trigger_method`, `wfd_presentation_URL`, `wfd_content_protection`, `Session` header + timeout, `Transport`
- [x] **W6** (219 wfd tests; 3 mutation proofs; CEA+HH tables match miraclecast `0b7f1f1f`; VESA bits 4/5/16/17 conflict and are unmapped, 24-28 miraclecast-only [verify]; LPCM bits, profile/level bits still unverified until a real capture) `params` video/audio parse + `Display` round-trip, CEA/VESA/HH tables (cross-check miraclecast `src/ctl/wfd.c`)
- [x] **W7** (259 wfd tests; 3 mutation proofs; audio `none` accepted = video only; `Rejection` maps to RTSP 451 in W8) `negotiate.rs`: `Capabilities`, `m3_reply`, `accept_m4` with rejection tests (451 on bad selection, non-subset, HDCP)
- [x] **W8** accepted with W8b. W8c below is still open.
- [x] **W8b** (C1, I1, I2, I4; Opus Tier-2 review, only nits, fixed; 317 wfd tests).
  The sink no longer parses the M6 reply `Transport` (W8c). A real GND reply
  is still unchecked
- [x] **W8c** (I3, N1-N7, M6 `Transport` ignored; Opus Tier-2 review, findings
  fixed)
- Unverified until a real two-device capture: Windows M6 `Transport` and its need for `Session` on M13, reaction to our `Public` header, whether 5 s is enough for GND's M6 reply
- W9 fuzz targets: framer (any split == one-shot parse), `connection` op sequences (assert `next_deadline() == None` after close), params round-trips, `accept_m4`, Session/Transport/URL parsers; seed with a GND-style M6 reply
- [ ] **W9** transcripts (`tests/transcripts/*.txt`, synthetic Windows 11 source fixture), mutation test, fuzz dir, `AGENTS.md` entry
- [ ] Capture a real Windows/GND transcript and replace the synthetic fixture (author, needs Linux P2P working)
- [ ] Open (author): may RTSP transcripts reduced from a real capture (text only, no pcap, no MACs) be committed? Ask before W9.

### Phase 3: media pipeline (T1/T2)
- [ ] `media` crate: pipeline from `udpsrc` (RTP/MPEG-TS) to video + audio sinks, feature `gstreamer`
- [ ] Hardware decode preference with software fallback; document required plugins
- [ ] Latency tuning (jitterbuffer, `sync` settings); measure glass-to-glass with a test pattern
- [ ] Resolution change and reconnect handling
- [ ] Decide `gst-libav` (LGPL, software decode) vs OS-only decoders for bundled builds

### Phase 4: Linux backend (T2, Opus design check first)
> **Pi Zero 2 W trial with lazycast (2026-12-14, Bullseye): a Windows source
> connected and, after the fixes below, showed a clean picture at about 20 fps
> (judged by eye, about two minutes; audio and latency not checked).** What the
> Linux backend must handle:
> - Windows picks keypad pairing: it shows a PIN that the sink must enter
>   (`P2P-PROV-DISC-ENTER-PIN`). A fixed sink PIN fails at WPS M4. Closing the
>   Win+K panel cancels the request. Push-button with a physical button is
>   untested.
> - A group on channel 13 (copied from the station link) was not reliably
>   found; channel 6 alongside a station on 13 worked.
> - `update_config=1` lets `save_config` persist runtime WPS values.
> - `brcmfmac` dropped the station link twice when groups were re-created.
> - **On-screen PIN pairing works** (spike `scratch/pi/pintest.py`): with
>   `config_methods=display` on the sink, Windows asks the user to type the
>   sink's PIN; WPS succeeded and the laptop associated. This replaces the
>   keypad flow above, which appeared while the sink also offered keypad.
>   No DHCP or RTSP was behind it, and re-connecting is untested.
>   - Keep the shown PIN fixed during an attempt: arm that PIN on
>     `P2P-PROV-DISC-SHOW-PIN` and ignore the PIN in the event.
>   - `CTRL-EVENT-EAP-FAILURE` also follows a successful WPS; do not treat
>     it as a failed attempt.
>   - The registrar stops advertising after 120 s; arm again before that.
> - **GStreamer plays the live Windows stream** (spike
>   `scratch/pi/h264-gst-wrapper.sh`, in place of lazycast's player):
>   `udpsrc ! rtpjitterbuffer latency=40 ! rtpmp2tdepay ! tsdemux ! h264parse
>   ! capssetter ! v4l2h264dec ! kmssink sync=false`, under `vc4-fkms-v3d`.
>   1080p30, no frames dropped in about a minute of logs, smooth by eye for a
>   few minutes, slight delay (not measured). Video only.
>   - The player starts after the first keyframe: send `wfd_idr_request` once
>     it is listening (the spike waits 3 s).
>   - Windows labels the stream `profile=constrained-high`, which
>     `v4l2h264dec` 1.18 refuses (`not-negotiated`); relabel it `high`.
> - GPU memory was raised from 64 MB (11 MB free while running) to 128 MB.
> - A laptop switched to 1920x1200 (VESA bit 28) a few seconds after M4. The
>   Pi decodes at most 1080 lines, so a sink must advertise only what its
>   decoder can handle.
> - Video sent no loss over 20 s of 2.4 GHz at about 1.8 Mbit/s (onboard
>   antenna).
> - lazycast bugs fixed locally (patch in the gitignored `scratch/pi/`):
>   `ps au` missed the player when run as a service and started copies of it;
>   an empty first receive freed a packet node that stayed in use (endless
>   loop, black screen); reused OMX buffers kept old `nFlags`. Changed
>   together with the resolution limit, so their separate effect is unknown.
> **Trixie re-check (2026-12-14, Raspberry Pi OS Lite 32-bit, kernel 6.18,
> GStreamer 1.26, `vc4-kms-v3d` left as installed):** 1080p30 test clip smooth
> (`v4l2h264dec ! kmssink`, DMABuf); on-screen PIN pairing works. The live
> stream and the `profile` relabel are not re-checked.
> - The Zero 2 W did not join a phone hotspot set to WPA2/WPA3; WPA2 worked.
> - NetworkManager removes P2P groups it did not create (D-Bus
>   `RemoveInterface`), also with the P2P device unmanaged. The spike blocks
>   that call with a D-Bus policy (`scratch/pi/dbus-keep-groups.conf`). Choose
>   for the product: keep that, or take Wi-Fi away from NetworkManager.
> - With the group kept, it appears on D-Bus and, after
>   `SET ctrl_interface` on `p2p-dev-wlan0`, has a control socket.
> - `sudo` asks for a password for the Imager-created user.

**Rebuilding the trial Pi** (the Bullseye card) (files in the gitignored `scratch/pi/`):
- SD card: Raspberry Pi OS Lite 32-bit, Bullseye, kernel 6.1; SSH key and
  Wi-Fi added on first boot (`sdsetup.py`).
- `/boot/config.txt`: `dtoverlay=vc4-fkms-v3d` (was `vc4-kms-v3d`),
  `gpu_mem=128`.
- lazycast `a089e1d` from `homeworkc/lazycast`, built with `install-on-pi.sh`,
  then `lazycast-a089e1d-fixes.patch`: group on 2437 MHz, PIN only from a
  `pin` file, HDMI audio, `h264.bin` player, the player fixes, the
  resolution limit and `ps ax`.
- `start.sh` (run with `sudo`): quiets the console, turns Wi-Fi power saving
  off, starts lazycast and the phone PIN page `pinpage.py`. Nothing starts
  on boot. Power saving was also turned off by hand on the group interface.
- GStreamer 1.18.4 from apt: `gstreamer1.0-tools`, `-plugins-base`, `-good`,
  `-bad`. `h264-gst-wrapper.sh` replaces `lazycast/h264/h264.bin`; the
  original is kept beside it as `h264.lazycast`. It was run with
  `net.core.rmem_max=1048576`.
- Spikes: `pintest.py` (on-screen PIN), `videotest.sh`, `videoshow.sh`.
- State: `pi-state.txt`. Pairing PINs and Wi-Fi keys are in neither.

**Design for the Pi sink (draft 2026-12-14; Opus consult still due before code).**
Video only, one source at a time. First target: Raspberry Pi Zero 2 W.

- **Direction.** The source runs the RTSP server; the **sink connects** to it,
  on the control port in the source's WFD IE (default 7236), at the address our
  DHCP server leased. Retry the connect for a few seconds, then create
  `wfd::Connection` (its deadlines start at creation).
- **Parts.** `backend-linux`: P2P group owner with WFD IE, PIN pairing, DHCP,
  cleanup. `media` (feature `gstreamer`): the proven pipeline. `app`: status
  screen, RTSP driver, service. No `Backend` trait yet.
- **Pairing is the approval.** `config_methods=display`; a random PIN on the
  board, new after every success or failure, never logged. Armed again before
  the 120 s registrar timeout. Non-persistent group, so every connection asks
  for a PIN; `core::approval` is not used on this path. Fail closed: no PIN on
  screen, no registrar armed.
- **Capabilities.** New `Capabilities::pi_zero()`: CEA `00019CEB` (`desktop()`
  minus 1080p60 and 1080p50 [verify]), VESA and HH 0, keep LPCM and AAC as
  `desktop()` does and drop the audio. Audio `none` is untested with Windows.
- **Media.** `udpsrc` bound to the group address, the pipeline in the note
  above; `request_idr` once it is playing and after loss; rebuild it on
  `Reconfigure`.
- **DHCP.** Own one-lease server, bound to the group interface only. Wire input:
  Tier 2 with malformed-input tests.
- **Screen.** Draw PIN and status into the framebuffer with a built-in subset
  of Inter Display (the author's choice over DejaVu; SIL OFL, ship the licence
  text); hide the console. The name shown and announced is Redicast. Video goes
  on a KMS plane above it.
- **Robustness.** Systemd service, restarts on failure; on start, remove groups
  left by a crash; never `save_config`. Read-only root later.
- **No lazycast code** (GPL-3); it stays a behaviour reference only.
- **OS:** Raspberry Pi OS Trixie 32-bit. NetworkManager's `wpa_supplicant`
  is on D-Bus, so the D-Bus decision stands.
- **Building:** Debian trixie in WSL with `armhf` multiarch:
  `crossbuild-essential-armhf`, `libgstreamer1.0-dev:armhf`,
  `libgstreamer-plugins-base1.0-dev:armhf`, rustup target
  `armv7-unknown-linux-gnueabihf`; linker `arm-linux-gnueabihf-gcc`,
  `PKG_CONFIG_ALLOW_CROSS=1`,
  `PKG_CONFIG_LIBDIR=/usr/lib/arm-linux-gnueabihf/pkgconfig:/usr/share/pkgconfig`.

Tasks, in order:
- [x] **L0** target OS on the Pi: Trixie, PIN and video spikes re-run; a
  cross-built `gstreamer-rs` program played the clip there (300 frames, none
  dropped, GStreamer 1.26.2)
Order: L2, then L1. Design checked by the advisor model (2026-12-14).

- [x] **L2** `Capabilities::pi_zero()`, with `accept_m4` tests built from the
  Windows M4 bodies seen in the trial (no GUIDs or session IDs)
- [x] **L1a** `media` crate (T2, new seam; `gstreamer` off by default): build
  the pipeline and reach READY (UDP 1028 bound) before `Connection::new`,
  PLAYING on `Start`, keep the socket through `Pause`
- [x] **L1b** RTSP driver: a pure core (injected clock) and a blocking shell, no
  threads or tokio. Connect to the leased address, retry every 500 ms, create
  `wfd::Connection` only once connected, read at most 24 KiB. `request_idr`
  once Playing, at most 1/s until the first frame; again when the jitter
  buffer reports loss. On `Reconfigure` ask for an IDR, rebuild only on error.
  Write an escaped RTSP transcript to a local `.log`
  - First picture 2026-12-15 (Windows 11 build 26100, 1080p30 CHP, AAC).
    Windows sends no M4, and no error, to an M3 reply with
    `wfd_connector_type: none`, LPCM `00000003` and no `intel_*` answers;
    changing all three fixed it (which one matters is untested). M4 then
    takes under 1 s. Open: about 2 s delay, more than lazycast.
- [ ] **L1c** hardware run against Windows: group and PIN from
  `scratch/pi/pintest.py`, `ip addr add 192.168.173.1/24`, `busybox udhcpd`
  with one address, `net.core.rmem_max`; check whether 1.26 still refuses
  `constrained-high`. Settles the `[verify]` list
  - Result: GStreamer 1.26.2 still does not list `constrained-high`, so
    `capssetter` stays. Delay settles at about 0.5 s. Disconnect and reconnect
    not checked.
  - Open from review: no reconnect after a rejected session and back off after
    TEARDOWN; with L6, retry transient pipeline errors; expire
    `rebuild_allowed`; log GStreamer warnings; mark an IDR request sent only
    when it goes out; log when the transcript is already full; driver tests for
    PAUSE/PLAY and IDR after a rebuild; check `set_state(Null)` cannot hang.
- [ ] **L3** DHCP server
- [ ] **L4** group and PIN pairing (pure state machine with injected clock, thin
  `wpa_supplicant` layer), cleanup on exit and after a crash
  - Cancel WPS on `AP-STA-CONNECTED`; show a new PIN only after the session
    ends; one station. The spike keeps the PIN armed during a session.
  - Remove groups with `P2PDevice.Disconnect`; the installer removes the
    D-Bus deny policy on uninstall.
- [ ] **L5** status screen
- [ ] **L6** service, installer script, `doctor`
  - Stopgap on the trial Pi: `redicast.service` runs
    `/opt/redicast/redicast-start.sh` (spike PIN script, `udhcpd`, the sink)
    and starts on boot. Copies in `scratch/pi/service/` (not committed).
- [ ] Hardware checks: second connection, one hour session, power cut
- [ ] Later: NetworkManager desktops, GNOME Network Displays as a source, audio

### Phase 5: app (T1)
- [ ] Tray icon (state, device name, quit) with `tray-icon`
- [ ] Fullscreen window (`winit`) embedding the video sink; Esc/double-click toggles fullscreen
- [ ] Connection prompt ("X wants to cast. Allow?"), remember trusted device (config)
- [ ] Config (device name, autostart, portable mode), `portable.flag` handling
- [ ] `doctor` subcommand output usable in bug reports
- [ ] Logging to file with rotation, no screen content

### Phase 6: packaging and release (T2 for firewall/installer actions)
- [ ] `xtask package windows` portable zip (no GStreamer needed for the Windows Miracast path)
- [ ] Windows installer (MSI/NSIS), optional firewall rule, uninstaller removes it
- [ ] `xtask package linux` AppImage + `.deb`
- [ ] CI release workflow producing artifacts on tag
- [ ] Release notes via `.agents/skills/release-changelog`
- [ ] Smoke test on a clean Windows 11 VM and a clean Ubuntu/Fedora install

### Phase 7: later
- [ ] Miracast over Infrastructure (MS-MICE, mDNS `_display._tcp`, TCP 7250)

#### Phase 7a: remote casting over Iroh (after v1)

Cast across networks, or without Wi-Fi Direct hardware. Both ends run our
software. Two parts; the first does not depend on the spike.

- [ ] **Pluggable media source** (do early, cheap): `media` takes "a stream
      of H.264/MPEG-TS bytes", independent of where it came from (Wi-Fi
      Direct backend, MICE, Iroh). Keep this seam clean from Phase 3.
- [ ] **Spike (Windows): virtual MICE sink.** Local agent advertises as a
      Miracast-over-Infrastructure receiver (mDNS `_display._tcp`, TCP 7250)
      and see if the board shows up in **Win+K**. Unknowns: does Windows need
      Wi-Fi Direct discovery for MICE sinks (MS-MICE says the source finds
      the sink via P2P discovery, then resolves the name via mDNS)? Will it
      project to a sink on the same machine / loopback? Does it need
      Ethernet or a secure Wi-Fi network? Record the result here.
- [ ] If the spike works: **relay agent**. Reuses `wfd` (RTSP sink) plus a
      MICE listener; forwards the received MPEG-TS over Iroh to the remote
      board instead of decoding. No decode or re-encode on the casting laptop.
- [ ] Iroh transport on the board: accept authenticated endpoints, pair by
      ticket or QR code, user prompt on first connection (Tier 2:
      connection acceptance). Check Iroh API stability and version first.
- [ ] **Sender app** (fallback for Linux, and for Windows if the spike
      fails): screen capture (Windows Graphics Capture, PipeWire portal),
      H.264 encode via GStreamer, send over Iroh QUIC datagrams plus a
      control stream.
- [ ] Measure end-to-end latency on direct and relayed Iroh paths; decide
      whether relayed paths are usable.
- [ ] UIBC input back-channel
- [ ] Multiple simultaneous sources
- [ ] Flatpak

## 7. Orchestration notes for this project

- Phases 1, 2 and 4 start with an **Opus design consult** (read-only) before
  Haiku implements; each ends with an Opus fresh-eyes review (Tier 2).
- Do not run parallel Haiku workers that both invoke `cargo`; one `test`
  worker runs the unified verification pass.
- Spikes produce a short written result in this file, not production code.
- Real-hardware steps are marked manual; workers report "not run, because
  no Wi-Fi Direct hardware in the sandbox".
