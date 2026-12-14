# screen-cast

A small Miracast (Wi-Fi Display) receiver. Windows and Linux laptops find it
over Wi-Fi Direct, connect, and their screen and audio appear in a fullscreen
window. Targets Windows 10 1903+ / 11 and Linux.

**Status: early development, not usable yet.** Only the project skeleton
exists; no casting works.

- Plan and task list: [PLAN.md](PLAN.md)
- Architecture and conventions for contributors: [AGENTS.md](AGENTS.md)

## Requirements

A Wi-Fi adapter with Wi-Fi Direct support (P2P group owner mode on Linux).
Many laptop adapters lack it; a `doctor` command to check is planned.

## Build

```
cargo run -p screen-cast
cargo test --workspace
```

## Licence

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE),
at your option.
