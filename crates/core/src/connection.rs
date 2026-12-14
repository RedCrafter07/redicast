//! Connection identity, the events and commands that cross the backend seam,
//! and the sanitised names and secrets that come with them. No OS code.

use std::fmt;

/// Longest device name kept, in `char`s. Long enough for a real name, short
/// enough for a prompt.
pub const MAX_NAME_CHARS: usize = 64;

/// Shown when a remote name has nothing printable left.
pub const UNKNOWN_NAME: &str = "Unknown device";

/// Identifies one incoming connection for as long as the backend tracks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConnectionId(pub u64);

impl fmt::Display for ConnectionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A value that must never reach a log or a debug dump, such as a WPS or
/// Miracast PIN. It has no `Display`, and `Debug` is redacted.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The only way to read the value. Callers pass it straight to the
    /// user-facing prompt and never log it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// Events from a backend to the app.
#[derive(Debug, Clone)]
pub enum Event {
    Listening,
    /// `name` must already be passed through [`sanitize_name`].
    ConnectionRequest {
        id: ConnectionId,
        name: String,
        pin: Option<Secret>,
    },
    Connected {
        id: ConnectionId,
    },
    Disconnected {
        id: ConnectionId,
        reason: String,
    },
    Failed(String),
}

/// Commands from the app to a backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Accept(ConnectionId),
    Deny(ConnectionId),
    Disconnect(ConnectionId),
    Stop,
}

/// Cleans a device name that a nearby device chose. Controls, bidi overrides
/// and zero-width format marks are dropped, so a name cannot hide text or
/// spoof the prompt. Names are capped at [`MAX_NAME_CHARS`] `char`s.
pub fn sanitize_name(raw: &str) -> String {
    // Hidden characters are dropped before trimming, so that they cannot
    // stand in for whitespace that trimming would remove.
    let visible: String = raw
        .chars()
        .filter(|&c| !c.is_control() && !is_format_mark(c))
        .collect();
    let trimmed = visible.trim();
    if trimmed.is_empty() {
        return UNKNOWN_NAME.to_owned();
    }
    trimmed.chars().take(MAX_NAME_CHARS).collect()
}

/// Zero-width and bidirectional format marks that can reorder or hide text.
fn is_format_mark(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTILE: &[std::ops::RangeInclusive<u32>] = &[
        0x0000..=0x001F,
        0x007F..=0x009F,
        0x200B..=0x200F,
        0x202A..=0x202E,
        0x2066..=0x2069,
        0xFEFF..=0xFEFF,
    ];

    #[test]
    fn sanitize_drops_control_chars() {
        assert_eq!(sanitize_name("A\u{7}B\u{0}C\nD\t"), "ABCD");
        assert_eq!(sanitize_name("x\u{85}y"), "xy");
        assert_eq!(sanitize_name("x\u{7F}y"), "xy");
    }

    #[test]
    fn sanitize_drops_bidi_and_format_marks() {
        // Right-to-left override, the classic filename spoof.
        assert_eq!(sanitize_name("\u{202E}kcab"), "kcab");
        assert_eq!(sanitize_name("a\u{2066}b\u{2069}c"), "abc");
        assert_eq!(sanitize_name("a\u{200B}b\u{FEFF}c"), "abc");
    }

    #[test]
    fn sanitize_range_edges_are_dropped_and_neighbours_kept() {
        for c in [
            '\u{200B}', '\u{200F}', '\u{202A}', '\u{202E}', '\u{2066}', '\u{2069}', '\u{FEFF}',
        ] {
            assert_eq!(sanitize_name(&format!("a{c}b")), "ab", "U+{:04X}", c as u32);
        }
        for c in [
            '\u{200A}', '\u{2010}', '\u{2065}', '\u{202F}', '\u{2070}', '\u{FEFE}',
        ] {
            assert_eq!(
                sanitize_name(&format!("a{c}b")),
                format!("a{c}b"),
                "U+{:04X}",
                c as u32
            );
        }
    }

    #[test]
    fn sanitize_never_emits_a_hostile_char_for_any_codepoint() {
        for code in 0..=0x10FFFF_u32 {
            let Some(c) = char::from_u32(code) else {
                continue;
            };
            let out = sanitize_name(&c.to_string());
            for o in out.chars() {
                let o = o as u32;
                assert!(
                    !HOSTILE.iter().any(|r| r.contains(&o)),
                    "input U+{code:04X} produced hostile U+{o:04X}"
                );
            }
        }
    }

    #[test]
    fn sanitize_keeps_ordinary_unicode() {
        assert_eq!(sanitize_name("Café 日本"), "Café 日本");
    }

    #[test]
    fn sanitize_trims_whitespace() {
        assert_eq!(sanitize_name("  Living room \t"), "Living room");
        assert_eq!(sanitize_name("\u{200B} Name"), "Name");
    }

    #[test]
    fn sanitize_caps_at_64_chars_not_bytes() {
        // 'é' is 2 bytes, so a byte cap would keep 32 of them.
        let accents = "é".repeat(100);
        let out = sanitize_name(&accents);
        assert_eq!(out.chars().count(), MAX_NAME_CHARS);
        assert_eq!(out, "é".repeat(MAX_NAME_CHARS));

        // 4-byte emoji must not be split.
        let emoji = "🎬".repeat(70);
        assert_eq!(sanitize_name(&emoji), "🎬".repeat(MAX_NAME_CHARS));
    }

    #[test]
    fn sanitize_cap_boundary() {
        assert_eq!(sanitize_name(&"a".repeat(64)), "a".repeat(64));
        assert_eq!(sanitize_name(&"a".repeat(65)), "a".repeat(64));
    }

    #[test]
    fn sanitize_empty_result_becomes_placeholder() {
        assert_eq!(sanitize_name(""), UNKNOWN_NAME);
        assert_eq!(sanitize_name("   "), UNKNOWN_NAME);
        assert_eq!(sanitize_name("\u{200B}\t\n\u{202E}"), UNKNOWN_NAME);
    }

    #[test]
    fn secret_debug_is_redacted() {
        let secret = Secret::new("48215617");
        assert_eq!(format!("{secret:?}"), "Secret(<redacted>)");
        assert!(!format!("{secret:?}").contains("48215617"));
        assert_eq!(secret.expose(), "48215617");
    }

    #[test]
    fn event_debug_does_not_leak_pin() {
        let event = Event::ConnectionRequest {
            id: ConnectionId(7),
            name: "Laptop".to_owned(),
            pin: Some(Secret::new("48215617")),
        };
        let dump = format!("{event:?}");
        assert!(!dump.contains("48215617"), "pin leaked: {dump}");
        assert!(dump.contains("<redacted>"), "{dump}");
    }

    #[test]
    fn connection_id_displays_its_number() {
        assert_eq!(ConnectionId(42).to_string(), "42");
    }
}
