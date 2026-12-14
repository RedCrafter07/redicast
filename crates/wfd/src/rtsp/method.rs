//! RTSP request methods used by a WFD sink.
//!
//! Method tokens are matched case-sensitively, as RFC 2326 requires (methods are case-sensitive).
//! The WFD messages M1 to M16 (Wi-Fi Display Technical Specification v2.1) use
//! these methods; the message numbers in the docs below are from that spec.

use std::fmt;
use std::str::FromStr;

/// Longest method token accepted from the wire, and longest token echoed in an error.
const MAX_TOKEN_LEN: usize = 32;

/// An RTSP method that the WFD sink handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// M1 (source to sink) and M2 (sink to source): the capability handshake.
    Options,
    /// M3: the source queries the sink's capabilities. M16: keep-alive with an empty body.
    GetParameter,
    /// M4: the source selects the parameters. M5: the source triggers a step with
    /// `wfd_trigger_method` (SETUP, PLAY, PAUSE or TEARDOWN). M13: the sink asks
    /// for an IDR frame with `wfd_idr_request`.
    SetParameter,
    /// M6 (sink to source): set up the stream.
    Setup,
    /// M7 (sink to source): start streaming.
    Play,
    /// M8: end the session.
    Teardown,
    /// M9: pause the stream.
    Pause,
}

impl Method {
    /// The exact token used on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Options => "OPTIONS",
            Method::GetParameter => "GET_PARAMETER",
            Method::SetParameter => "SET_PARAMETER",
            Method::Setup => "SETUP",
            Method::Play => "PLAY",
            Method::Pause => "PAUSE",
            Method::Teardown => "TEARDOWN",
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Makes a token from the network safe to print: at most 32 characters, and
/// anything outside printable ASCII becomes `?`, so CR or LF cannot forge log lines.
fn echo_safe(token: &str) -> String {
    token
        .chars()
        .take(MAX_TOKEN_LEN)
        .map(|c| if matches!(c, ' '..='~') { c } else { '?' })
        .collect()
}

/// Error for a method token this sink does not handle. The token came from the
/// network, so `Display` and `Debug` show only a safe, bounded copy of it.
#[derive(Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown RTSP method \"{}\"", echo_safe(.0))]
pub struct UnknownMethod(String);

impl fmt::Debug for UnknownMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("UnknownMethod")
            .field(&echo_safe(&self.0))
            .finish()
    }
}

impl FromStr for Method {
    type Err = UnknownMethod;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "OPTIONS" => Ok(Method::Options),
            "GET_PARAMETER" => Ok(Method::GetParameter),
            "SET_PARAMETER" => Ok(Method::SetParameter),
            "SETUP" => Ok(Method::Setup),
            "PLAY" => Ok(Method::Play),
            "PAUSE" => Ok(Method::Pause),
            "TEARDOWN" => Ok(Method::Teardown),
            other => Err(UnknownMethod(other.to_owned())),
        }
    }
}

/// A method token that is syntactically valid, as seen on the wire. `Debug` is
/// written by hand so that an `Unknown` token is printed in its safe form.
#[derive(Clone, PartialEq, Eq)]
pub enum MethodToken {
    /// A method this sink handles.
    Known(Method),
    /// A valid token this sink does not handle. The caller answers 501 Not Implemented.
    Unknown(String),
}

/// The wire token is empty, too long, or has a character outside the token set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid RTSP method token")]
pub struct InvalidToken;

impl MethodToken {
    /// Classifies a method token from the wire. Matching is case-sensitive.
    pub fn parse(token: &str) -> Result<Self, InvalidToken> {
        if !is_rtsp_token(token) {
            return Err(InvalidToken);
        }
        Ok(match token.parse::<Method>() {
            Ok(method) => MethodToken::Known(method),
            Err(_) => MethodToken::Unknown(token.to_owned()),
        })
    }
}

impl fmt::Debug for MethodToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MethodToken::Known(method) => f.debug_tuple("Known").field(method).finish(),
            MethodToken::Unknown(token) => {
                f.debug_tuple("Unknown").field(&echo_safe(token)).finish()
            }
        }
    }
}

/// Checks the length, the first byte and the characters of a token. Every byte
/// must be a `tchar`. A leading `$` is refused because the parser reads `$` as
/// the start of an interleaved frame, so no method can be mistaken for one.
fn is_rtsp_token(token: &str) -> bool {
    (1..=MAX_TOKEN_LEN).contains(&token.len())
        && !token.starts_with('$')
        && token.bytes().all(is_tchar)
}

/// The `tchar` set of RFC 7230, which RFC 2326 uses for method tokens. Also
/// used for header names in `message.rs`, so the two cannot drift apart.
/// Non-ASCII bytes are never `tchar`.
pub(crate) fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Method; 7] = [
        Method::Options,
        Method::GetParameter,
        Method::SetParameter,
        Method::Setup,
        Method::Play,
        Method::Pause,
        Method::Teardown,
    ];

    #[test]
    fn parses_every_wire_token() {
        for method in ALL {
            assert_eq!(method.as_str().parse::<Method>(), Ok(method));
        }
    }

    #[test]
    fn as_str_matches_wire_names() {
        assert_eq!(Method::GetParameter.as_str(), "GET_PARAMETER");
        assert_eq!(Method::Pause.as_str(), "PAUSE");
        assert_eq!(Method::Pause.to_string(), "PAUSE");
        assert_eq!(Method::Teardown.to_string(), "TEARDOWN");
    }

    #[test]
    fn rejects_lowercase_tokens() {
        assert!("options".parse::<Method>().is_err());
        assert!("Play".parse::<Method>().is_err());
        assert!("pause".parse::<Method>().is_err());
    }

    #[test]
    fn rejects_unknown_and_empty_tokens() {
        let err = "DESCRIBE".parse::<Method>().unwrap_err();
        assert_eq!(err.to_string(), r#"unknown RTSP method "DESCRIBE""#);
        assert!("".parse::<Method>().is_err());
        assert!("SETUP ".parse::<Method>().is_err());
    }

    #[test]
    fn unknown_method_display_is_bounded_and_printable() {
        let long = "A".repeat(100);
        let shown = long.parse::<Method>().unwrap_err().to_string();
        assert_eq!(shown, format!("unknown RTSP method \"{}\"", "A".repeat(32)));

        let hostile = "EVIL\r\nX-Injected: 1\u{e9}";
        let shown = hostile.parse::<Method>().unwrap_err().to_string();
        assert_eq!(shown, "unknown RTSP method \"EVIL??X-Injected: 1?\"");
    }

    #[test]
    fn token_parses_known_method() {
        assert_eq!(
            MethodToken::parse("PLAY"),
            Ok(MethodToken::Known(Method::Play))
        );
    }

    #[test]
    fn token_keeps_unknown_valid_method() {
        assert_eq!(
            MethodToken::parse("FOO"),
            Ok(MethodToken::Unknown("FOO".to_owned()))
        );
    }

    #[test]
    fn token_is_case_sensitive() {
        assert_eq!(
            MethodToken::parse("options"),
            Ok(MethodToken::Unknown("options".to_owned()))
        );
    }

    #[test]
    fn token_accepts_up_to_32_chars() {
        let max = "A".repeat(32);
        assert_eq!(
            MethodToken::parse(&max),
            Ok(MethodToken::Unknown(max.clone()))
        );
    }

    #[test]
    fn token_rejects_empty_and_too_long() {
        assert_eq!(MethodToken::parse(""), Err(InvalidToken));
        assert_eq!(MethodToken::parse(&"A".repeat(33)), Err(InvalidToken));
    }

    #[test]
    fn token_rejects_space_controls_separators_and_non_ascii() {
        for bad in [
            "GET ME",
            "PLAY\r\n",
            "PLAY\n",
            "PLAY\0",
            "PLAY/1",
            "PL\u{e9}Y",
        ] {
            assert_eq!(MethodToken::parse(bad), Err(InvalidToken), "{bad:?}");
        }
    }

    #[test]
    fn token_rejects_leading_dollar() {
        // `$` opens an interleaved frame in the parser, so no method starts with it.
        assert_eq!(MethodToken::parse("$X"), Err(InvalidToken));
        assert_eq!(MethodToken::parse("$"), Err(InvalidToken));
        assert!(MethodToken::parse("X$").is_ok());
    }

    #[test]
    fn token_debug_shows_only_the_safe_form() {
        assert_eq!(
            format!("{:?}", MethodToken::Known(Method::Play)),
            "Known(Play)"
        );
        let hostile = MethodToken::Unknown("EVIL\r\nX".to_owned());
        let shown = format!("{hostile:?}");
        assert_eq!(shown, r#"Unknown("EVIL??X")"#);
        assert!(!shown.contains('\r') && !shown.contains('\n'));
        let long = MethodToken::Unknown("A".repeat(100));
        assert_eq!(
            format!("{long:?}"),
            format!(r#"Unknown("{}")"#, "A".repeat(32))
        );
    }

    #[test]
    fn unknown_method_debug_shows_only_the_safe_form() {
        let err = "EVIL\r\nX".parse::<Method>().unwrap_err();
        assert_eq!(format!("{err:?}"), r#"UnknownMethod("EVIL??X")"#);
    }
}
