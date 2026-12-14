//! WFD parameter bodies: the `name: value` lines of SET_PARAMETER (M4, M5) and
//! the bare names of GET_PARAMETER (M3, M16), plus the writers that build them.
//!
//! Spec: Wi-Fi Display Technical Specification v2.1, the parameter bodies of
//! M3 to M5. Values marked `[verify]` in `simple`, `video` and `audio` come from
//! memory and miraclecast, not from the spec text.
//!
//! The bodies come from the network, so every parser checks the size and the
//! bytes before it allocates or indexes anything, and none of them panic.

pub mod audio;
pub mod simple;
pub mod video;

mod num;

use crate::rtsp::{MAX_BODY, MAX_LINE, MAX_PARAMS};

/// Longest parameter name. This is the crate's own cap, longer than any name in
/// `spec.rs`, not a wire limit.
const MAX_NAME: usize = 64;

/// Most entries in one `wfd_video_formats` or `wfd_audio_codecs` value. This is
/// our cap, not a spec value: real sinks send one or two.
const MAX_LIST_ENTRIES: usize = 4;

/// Why a parameter body or value is refused. Every variant is unit-like, so the
/// error never carries wire bytes and is safe to log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ParamError {
    #[error("number is not plain decimal digits within its length limit")]
    BadNumber,
    #[error("number is not the exact count of hex digits, or does not fit its field")]
    BadHex,
    #[error("parameter value is malformed or not supported")]
    BadValue,
    #[error("parameter name is empty, too long, or has a byte outside A-Za-z0-9_")]
    BadName,
    #[error("parameter body is malformed")]
    BadBody,
    #[error("too many parameters in one body")]
    TooManyParams,
    #[error("parameter name appears more than once in one body")]
    DuplicateParam,
    #[error("parameter value is longer than the line limit")]
    ValueTooLong,
    #[error("parameter has no value")]
    MissingValue,
    #[error("parameter body is larger than the body limit")]
    BodyTooLarge,
}

/// One `name: value` line. The name keeps the case the peer sent; duplicate
/// checks ignore case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub value: String,
}

/// Parses a SET_PARAMETER body into its `name: value` pairs.
///
/// A line is `name`, `:`, an optional run of spaces or tabs, then the value.
/// The value is trimmed and may hold spaces and colons. An empty body is an
/// empty list. A body may end with one blank line.
pub fn parse_set_parameter_body(body: &[u8]) -> Result<Vec<Param>, ParamError> {
    let lines = body_lines(body)?;
    if lines.len() > MAX_PARAMS {
        return Err(ParamError::TooManyParams);
    }
    let mut params: Vec<Param> = Vec::with_capacity(lines.len());
    for line in lines {
        // The first colon ends the name. Names cannot hold a colon, so the
        // value may.
        let (name, rest) = line.split_once(':').ok_or(ParamError::BadBody)?;
        check_name(name)?;
        if params.iter().any(|p| p.name.eq_ignore_ascii_case(name)) {
            return Err(ParamError::DuplicateParam);
        }
        let value = rest.trim_matches(is_separator);
        if value.is_empty() {
            return Err(ParamError::MissingValue);
        }
        if value.len() > MAX_LINE {
            return Err(ParamError::ValueTooLong);
        }
        params.push(Param {
            name: name.to_owned(),
            value: value.to_owned(),
        });
    }
    Ok(params)
}

/// Parses a GET_PARAMETER body into the names it asks for, one per line. An
/// empty body (the M16 keep-alive) is an empty list.
pub fn parse_get_parameter_body(body: &[u8]) -> Result<Vec<String>, ParamError> {
    let lines = body_lines(body)?;
    if lines.len() > MAX_PARAMS {
        return Err(ParamError::TooManyParams);
    }
    let mut names: Vec<String> = Vec::with_capacity(lines.len());
    for line in lines {
        // Blanks around a name are not part of it, as for the values in a SET body.
        let name = line.trim_matches([' ', '\t']);
        check_name(name)?;
        if names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            return Err(ParamError::DuplicateParam);
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

/// Builds a SET_PARAMETER body. Names and values are checked so that a caller
/// cannot inject a line: a value with CR, LF or NUL is refused.
pub fn write_set_parameter_body(params: &[(&str, &str)]) -> Result<Vec<u8>, ParamError> {
    if params.len() > MAX_PARAMS {
        return Err(ParamError::TooManyParams);
    }
    let mut out = Vec::new();
    let mut names: Vec<&str> = Vec::with_capacity(params.len());
    for &(name, value) in params {
        check_name(name)?;
        check_value(value)?;
        check_unique(&names, name)?;
        names.push(name);
        push_line(
            &mut out,
            &[name.as_bytes(), b": ", value.as_bytes(), b"\r\n"],
        )?;
    }
    Ok(out)
}

/// Builds a GET_PARAMETER body with one name per line. An empty list gives an
/// empty body, which is the M16 keep-alive.
pub fn write_get_parameter_body(names: &[&str]) -> Result<Vec<u8>, ParamError> {
    if names.len() > MAX_PARAMS {
        return Err(ParamError::TooManyParams);
    }
    let mut out = Vec::new();
    let mut seen: Vec<&str> = Vec::with_capacity(names.len());
    for &name in names {
        check_name(name)?;
        check_unique(&seen, name)?;
        seen.push(name);
        push_line(&mut out, &[name.as_bytes(), b"\r\n"])?;
    }
    Ok(out)
}

/// Splits a body into its lines, without line ends, after checking its size and
/// bytes. Only tab, CR, LF and printable ASCII are allowed, and every CR must be
/// followed by LF. A body may end with one blank line, which is ignored.
fn body_lines(body: &[u8]) -> Result<Vec<&str>, ParamError> {
    if body.len() > MAX_BODY {
        return Err(ParamError::BodyTooLarge);
    }
    let text = std::str::from_utf8(body).map_err(|_| ParamError::BadBody)?;
    let printable = text
        .bytes()
        .all(|b| matches!(b, b'\t' | b'\n' | b'\r' | 0x20..=0x7e));
    // A CR is only safe as the first half of CRLF. A bare CR would start a
    // line that the peer reads differently.
    let bare_cr = text
        .bytes()
        .enumerate()
        .any(|(i, b)| b == b'\r' && body.get(i + 1) != Some(&b'\n'));
    if !printable || bare_cr {
        return Err(ParamError::BadBody);
    }
    let mut lines: Vec<&str> = text.lines().collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    Ok(lines)
}

/// The blanks allowed around a value: space and tab.
fn is_separator(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// Splits a comma-separated list value (`wfd_video_formats`, `wfd_audio_codecs`)
/// into its entries. The whole value is checked first: at most `MAX_LINE` bytes
/// and printable ASCII, so no CR, LF, NUL or non-ASCII byte reaches an entry.
///
/// Spaces are allowed next to a comma, because a source may write `a , b`. They
/// are not allowed at the two ends of the whole value. An empty entry from a
/// doubled or trailing comma is returned as `""`, and the entry parsers refuse it.
fn split_list(text: &str) -> Result<Vec<&str>, ParamError> {
    if text.len() > MAX_LINE {
        return Err(ParamError::ValueTooLong);
    }
    if !text.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return Err(ParamError::BadValue);
    }
    let pieces: Vec<&str> = text.split(',').collect();
    if pieces.len() > MAX_LIST_ENTRIES {
        return Err(ParamError::BadValue);
    }
    let count = pieces.len();
    Ok(pieces
        .into_iter()
        .enumerate()
        .map(|(i, piece)| {
            // The blanks before a comma belong to the comma, so an entry after
            // the first loses its leading blanks and one before the last loses
            // its trailing blanks. The value's own ends keep theirs.
            let piece = if i > 0 {
                piece.trim_start_matches(' ')
            } else {
                piece
            };
            if i + 1 < count {
                piece.trim_end_matches(' ')
            } else {
                piece
            }
        })
        .collect())
}

/// The only set bit of `mask`, as its index, or `None` when zero or several bits
/// are set. A mode is one bit, so a mask with two bits names no single mode.
fn single_bit(mask: u32) -> Option<u8> {
    if mask.count_ones() == 1 {
        u8::try_from(mask.trailing_zeros()).ok()
    } else {
        None
    }
}

/// A name is 1 to `MAX_NAME` bytes of ASCII letters, digits and `_`. Spec names
/// are `wfd_*` and `microsoft_*`, and they compare ignoring case.
fn check_name(name: &str) -> Result<(), ParamError> {
    let length_ok = (1..=MAX_NAME).contains(&name.len());
    if length_ok && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        Ok(())
    } else {
        Err(ParamError::BadName)
    }
}

/// A value the parser would read back unchanged: non-empty, within the line
/// limit, printable ASCII or tab, and with no blank at either end (the parser
/// trims those).
fn check_value(value: &str) -> Result<(), ParamError> {
    if value.is_empty() {
        return Err(ParamError::MissingValue);
    }
    if value.len() > MAX_LINE {
        return Err(ParamError::ValueTooLong);
    }
    let printable = value
        .bytes()
        .all(|b| b == b'\t' || (0x20..=0x7e).contains(&b));
    if !printable || value.starts_with(is_separator) || value.ends_with(is_separator) {
        return Err(ParamError::BadValue);
    }
    Ok(())
}

/// Refuses a name already in `seen`, ignoring ASCII case.
fn check_unique(seen: &[&str], name: &str) -> Result<(), ParamError> {
    if seen.iter().any(|s| s.eq_ignore_ascii_case(name)) {
        Err(ParamError::DuplicateParam)
    } else {
        Ok(())
    }
}

/// Appends one line made of `parts`. Refuses it if the body would pass
/// `MAX_BODY`, so the writer never returns more than the limit.
fn push_line(out: &mut Vec<u8>, parts: &[&[u8]]) -> Result<(), ParamError> {
    let line_len: usize = parts.iter().map(|part| part.len()).sum();
    if out.len().saturating_add(line_len) > MAX_BODY {
        return Err(ParamError::BodyTooLarge);
    }
    for part in parts {
        out.extend_from_slice(part);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::simple::{
        ClientRtpPorts, ContentProtection, PresentationUrl, SessionHeader, TransportHeader,
        TriggerMethod,
    };
    use super::*;

    const SET_SAMPLE: &[u8] = b"wfd_client_rtp_ports: RTP/AVP/UDP;unicast 1028 0 mode=play\r\n\
          wfd_trigger_method: SETUP\r\n";
    const GET_SAMPLE: &[u8] = b"wfd_video_formats\r\nwfd_audio_codecs\r\nwfd_presentation_URL\r\n";

    fn set(body: &[u8]) -> Result<Vec<Param>, ParamError> {
        parse_set_parameter_body(body)
    }

    fn get(body: &[u8]) -> Result<Vec<String>, ParamError> {
        parse_get_parameter_body(body)
    }

    fn pair(name: &str, value: &str) -> Param {
        Param {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    /// `count` SET lines named `wfd_p0`, `wfd_p1`, and so on, as one body.
    fn set_body_with(count: usize) -> Vec<u8> {
        (0..count)
            .map(|n| format!("wfd_p{n}: 1\r\n"))
            .collect::<String>()
            .into_bytes()
    }

    /// `count` GET names `wfd_p0`, `wfd_p1`, and so on, as one body.
    fn get_body_with(count: usize) -> Vec<u8> {
        (0..count)
            .map(|n| format!("wfd_p{n}\r\n"))
            .collect::<String>()
            .into_bytes()
    }

    #[test]
    fn samples_parse() {
        assert_eq!(set(SET_SAMPLE).map(|p| p.len()), Ok(2));
        assert_eq!(get(GET_SAMPLE).map(|n| n.len()), Ok(3));
    }

    #[test]
    fn set_body_parses_crlf_and_lf_alike() {
        let crlf = set(b"wfd_a: 1\r\nwfd_b: 2\r\n");
        let lf = set(b"wfd_a: 1\nwfd_b: 2\n");
        assert_eq!(crlf, Ok(vec![pair("wfd_a", "1"), pair("wfd_b", "2")]));
        assert_eq!(lf, crlf);
    }

    #[test]
    fn set_body_keeps_inner_spaces_and_colons_and_trims_the_edges() {
        assert_eq!(
            set(b"wfd_x:\t  a b:c  d \t\r\n"),
            Ok(vec![pair("wfd_x", "a b:c  d")])
        );
        assert_eq!(
            set(b"microsoft_x: http://a:1/b\r\n"),
            Ok(vec![pair("microsoft_x", "http://a:1/b")])
        );
    }

    #[test]
    fn set_body_ignores_one_trailing_blank_line_only() {
        assert_eq!(set(b"wfd_a: 1\r\n\r\n"), Ok(vec![pair("wfd_a", "1")]));
        assert_eq!(set(b"wfd_a: 1\n\n"), Ok(vec![pair("wfd_a", "1")]));
        // A second blank line is a line without a colon.
        assert_eq!(set(b"wfd_a: 1\r\n\r\n\r\n"), Err(ParamError::BadBody));
        assert_eq!(set(b"wfd_a: 1\n\n\n"), Err(ParamError::BadBody));
    }

    #[test]
    fn empty_bodies_are_empty_lists() {
        assert_eq!(set(b""), Ok(Vec::new()));
        assert_eq!(get(b""), Ok(Vec::new()));
        // The M16 keep-alive is an empty body. A bare blank line is the same.
        assert_eq!(get(b"\r\n"), Ok(Vec::new()));
        assert_eq!(set(b"\r\n"), Ok(Vec::new()));
    }

    #[test]
    fn set_body_line_without_colon_is_bad_body() {
        assert_eq!(set(b"wfd_a 1\r\n"), Err(ParamError::BadBody));
        assert_eq!(set(b"wfd_a\r\n"), Err(ParamError::BadBody));
    }

    #[test]
    fn bodies_reject_bare_cr_nul_controls_and_non_ascii() {
        let bad: [&[u8]; 7] = [
            b"wfd_a: 1\rwfd_b: 2\r\n",
            b"wfd_a: 1\r\r\n",
            b"wfd_a: 1\r",
            b"wfd_a: \x00\r\n",
            b"wfd_a: \x01\r\n",
            b"wfd_a: caf\xc3\xa9\r\n",
            b"wfd_a\xff: 1\r\n",
        ];
        for body in bad {
            assert_eq!(set(body), Err(ParamError::BadBody), "{body:?}");
            assert!(get(body).is_err(), "{body:?}");
        }
    }

    #[test]
    fn set_body_rejects_bad_names() {
        for name in ["wfd a", "wfd-a", "wfd.a", " wfd_a", "wfd_a "] {
            let body = format!("{name}: 1\r\n");
            assert_eq!(set(body.as_bytes()), Err(ParamError::BadName), "{name:?}");
        }
        assert_eq!(set(b": 1\r\n"), Err(ParamError::BadName));
        let too_long = format!("{}: 1\r\n", "a".repeat(MAX_NAME + 1));
        assert_eq!(set(too_long.as_bytes()), Err(ParamError::BadName));
        let longest = format!("{}: 1\r\n", "a".repeat(MAX_NAME));
        assert!(set(longest.as_bytes()).is_ok());
    }

    #[test]
    fn set_body_rejects_duplicate_names_in_any_case() {
        assert_eq!(
            set(b"wfd_a: 1\r\nWFD_A: 2\r\n"),
            Err(ParamError::DuplicateParam)
        );
        assert_eq!(
            set(b"wfd_trigger_method: PLAY\r\nwfd_trigger_method: PAUSE\r\n"),
            Err(ParamError::DuplicateParam)
        );
        // The same name with a different value is still a duplicate.
        assert_eq!(
            set(b"wfd_a: 1\r\nwfd_b: 1\r\nwfd_a: 1\r\n"),
            Err(ParamError::DuplicateParam)
        );
    }

    #[test]
    fn set_body_rejects_empty_value() {
        assert_eq!(set(b"wfd_a:\r\n"), Err(ParamError::MissingValue));
        assert_eq!(set(b"wfd_a:  \t \r\n"), Err(ParamError::MissingValue));
    }

    #[test]
    fn set_body_value_length_limit() {
        let fits = format!("wfd_a: {}\r\n", "v".repeat(MAX_LINE));
        assert_eq!(set(fits.as_bytes()).map(|p| p[0].value.len()), Ok(MAX_LINE));
        let too_long = format!("wfd_a: {}\r\n", "v".repeat(MAX_LINE + 1));
        assert_eq!(set(too_long.as_bytes()), Err(ParamError::ValueTooLong));
    }

    #[test]
    fn param_count_limit_is_64() {
        assert_eq!(set(&set_body_with(MAX_PARAMS)).map(|p| p.len()), Ok(64));
        assert_eq!(
            set(&set_body_with(MAX_PARAMS + 1)),
            Err(ParamError::TooManyParams)
        );
        assert_eq!(get(&get_body_with(MAX_PARAMS)).map(|n| n.len()), Ok(64));
        assert_eq!(
            get(&get_body_with(MAX_PARAMS + 1)),
            Err(ParamError::TooManyParams)
        );
    }

    #[test]
    fn body_size_limit_is_enforced_before_parsing() {
        let big = vec![b'a'; MAX_BODY + 1];
        assert_eq!(set(&big), Err(ParamError::BodyTooLarge));
        assert_eq!(get(&big), Err(ParamError::BodyTooLarge));
    }

    #[test]
    fn get_body_parses_names_in_either_line_ending() {
        assert_eq!(
            get(b"wfd_video_formats\r\nwfd_audio_codecs\n"),
            Ok(vec![
                "wfd_video_formats".to_owned(),
                "wfd_audio_codecs".to_owned()
            ])
        );
        assert_eq!(get(b"wfd_a\r\n\r\n"), Ok(vec!["wfd_a".to_owned()]));
    }

    #[test]
    fn get_body_rejects_values_spaces_and_duplicates() {
        assert_eq!(get(b"wfd_a: 1\r\n"), Err(ParamError::BadName));
        assert_eq!(get(b"wfd_a\r\nWFD_A\r\n"), Err(ParamError::DuplicateParam));
        assert_eq!(get(b"\r\nwfd_a\r\n"), Err(ParamError::BadName));
    }

    #[test]
    fn get_body_trims_blanks_around_names() {
        assert_eq!(get(b"wfd_a \r\n"), Ok(vec!["wfd_a".to_owned()]));
        assert_eq!(get(b" \twfd_a\t \r\n"), Ok(vec!["wfd_a".to_owned()]));
        // Trimmed names are compared as names: these are the same parameter.
        assert_eq!(
            get(b"wfd_a \r\nWFD_A\t\r\n"),
            Err(ParamError::DuplicateParam)
        );
        // A line of blanks is an empty name, still refused.
        assert_eq!(get(b"wfd_a\r\n   \r\n"), Err(ParamError::BadName));
        assert_eq!(get(b"wfd a\r\n"), Err(ParamError::BadName));
    }

    #[test]
    fn junk_bodies_are_rejected_without_panic() {
        // 10 000 bytes that cycle through every byte value, so they include NUL
        // and controls.
        let cycling: Vec<u8> = (0..10_000u32)
            .map(|i| u8::try_from(i % 256).unwrap_or(0))
            .collect();
        assert!(set(&cycling).is_err());
        assert!(get(&cycling).is_err());
        // 10 000 printable bytes with no line end and no colon.
        let printable = vec![b'x'; 10_000];
        assert!(set(&printable).is_err());
        assert!(get(&printable).is_err());
    }

    #[test]
    fn write_set_round_trips() {
        let params = [
            (
                "wfd_client_rtp_ports",
                "RTP/AVP/UDP;unicast 1028 0 mode=play",
            ),
            ("wfd_trigger_method", "SETUP"),
            ("microsoft_x", "a:b c"),
        ];
        let bytes = write_set_parameter_body(&params).unwrap();
        let parsed = set(&bytes).unwrap();
        let expected: Vec<Param> = params.iter().map(|&(n, v)| pair(n, v)).collect();
        assert_eq!(parsed, expected);
    }

    #[test]
    fn write_set_writes_exact_bytes() {
        assert_eq!(
            write_set_parameter_body(&[("wfd_trigger_method", "SETUP")]),
            Ok(b"wfd_trigger_method: SETUP\r\n".to_vec())
        );
        assert_eq!(write_set_parameter_body(&[]), Ok(Vec::new()));
    }

    #[test]
    fn write_set_refuses_injection() {
        let refused = [
            ("wfd_a", "x\r\nwfd_evil: 1"),
            ("wfd_a", "x\nwfd_evil: 1"),
            ("wfd_a", "x\0y"),
            ("wfd_a", "x\ry"),
            ("wfd_a", "caf\u{e9}"),
            ("wfd_a", " x"),
            ("wfd_a", "x "),
            ("wfd_a", "x\u{7f}"),
            ("wfd a", "x"),
            ("wfd:a", "x"),
            ("wfd_a\r\nX", "x"),
            ("", "x"),
        ];
        for (name, value) in refused {
            assert!(
                write_set_parameter_body(&[(name, value)]).is_err(),
                "{name:?} {value:?}"
            );
        }
        assert_eq!(
            write_set_parameter_body(&[("wfd_a", "")]),
            Err(ParamError::MissingValue)
        );
        assert_eq!(
            write_set_parameter_body(&[("wfd_a", "x\r\nwfd_evil: 1")]),
            Err(ParamError::BadValue)
        );
        assert_eq!(
            write_set_parameter_body(&[("wfd a", "x")]),
            Err(ParamError::BadName)
        );
    }

    #[test]
    fn write_set_refuses_duplicates_count_and_size() {
        assert_eq!(
            write_set_parameter_body(&[("wfd_a", "1"), ("WFD_A", "2")]),
            Err(ParamError::DuplicateParam)
        );
        let long_value = "v".repeat(MAX_LINE + 1);
        assert_eq!(
            write_set_parameter_body(&[("wfd_a", &long_value)]),
            Err(ParamError::ValueTooLong)
        );

        let names: Vec<String> = (0..=MAX_PARAMS).map(|n| format!("wfd_p{n}")).collect();
        let pairs: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "1")).collect();
        assert!(write_set_parameter_body(pairs.get(..MAX_PARAMS).unwrap_or(&pairs)).is_ok());
        assert_eq!(
            write_set_parameter_body(&pairs),
            Err(ParamError::TooManyParams)
        );

        // Each line is "wfd_p00: " + 1000 bytes + CRLF = 1011 bytes, so 16 fit
        // in MAX_BODY (16 176 bytes) and 17 do not.
        let value = "v".repeat(1000);
        let names: Vec<String> = (0..17).map(|n| format!("wfd_p{n:02}")).collect();
        let pairs: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), value.as_str())).collect();
        assert!(write_set_parameter_body(pairs.get(..16).unwrap_or(&pairs)).is_ok());
        assert_eq!(
            write_set_parameter_body(&pairs),
            Err(ParamError::BodyTooLarge)
        );
    }

    #[test]
    fn write_get_writes_exact_bytes_and_round_trips() {
        assert_eq!(
            write_get_parameter_body(&["wfd_video_formats", "wfd_audio_codecs"]),
            Ok(b"wfd_video_formats\r\nwfd_audio_codecs\r\n".to_vec())
        );
        let names = ["wfd_video_formats", "wfd_audio_codecs"];
        let bytes = write_get_parameter_body(&names).unwrap();
        assert_eq!(
            get(&bytes),
            Ok(names.iter().map(|n| (*n).to_owned()).collect())
        );
        // The keep-alive: no names, no bytes.
        assert_eq!(write_get_parameter_body(&[]), Ok(Vec::new()));
    }

    #[test]
    fn write_get_refuses_bad_names_and_duplicates() {
        for name in ["a: b", "a\r\nb", "", "a b", "wfd_a\0"] {
            assert_eq!(
                write_get_parameter_body(&[name]),
                Err(ParamError::BadName),
                "{name:?}"
            );
        }
        assert_eq!(
            write_get_parameter_body(&["wfd_a", "WFD_A"]),
            Err(ParamError::DuplicateParam)
        );
        let names: Vec<String> = (0..=MAX_PARAMS).map(|n| format!("wfd_p{n}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        assert_eq!(
            write_get_parameter_body(&refs),
            Err(ParamError::TooManyParams)
        );
    }

    #[test]
    fn mutated_values_never_panic() {
        // Every value parser gets the same flipped bytes, so none can panic on
        // a value that a body parser could pass through.
        let values: [&[u8]; 5] = [
            b"RTP/AVP/UDP;unicast 1028 0 mode=play",
            b"rtsp://192.168.173.1/wfd1.0/streamid=0 none",
            b"12345678;timeout=30",
            b"RTP/AVP/UDP;unicast;client_port=19000-19001;server_port=5000-5001",
            b"none",
        ];
        for value in values {
            for i in 0..value.len() {
                for mask in [0x01u8, 0x20, 0x7f, 0x80, 0xff] {
                    let mut mutated = value.to_vec();
                    if let Some(b) = mutated.get_mut(i) {
                        *b ^= mask;
                    }
                    let Ok(text) = std::str::from_utf8(&mutated) else {
                        continue;
                    };
                    let _ = ClientRtpPorts::parse(text);
                    let _ = TriggerMethod::parse(text);
                    let _ = PresentationUrl::parse(text);
                    let _ = ContentProtection::parse(text);
                    let _ = SessionHeader::parse(text);
                    let _ = TransportHeader::parse(text);
                }
            }
        }
    }

    #[test]
    fn byte_flips_of_valid_bodies_never_panic() {
        let samples: [&[u8]; 2] = [SET_SAMPLE, GET_SAMPLE];
        for sample in samples {
            for i in 0..sample.len() {
                for mask in [0x01u8, 0x20, 0x7f, 0x80, 0xff] {
                    let mut mutated = sample.to_vec();
                    if let Some(b) = mutated.get_mut(i) {
                        *b ^= mask;
                    }
                    let _ = set(&mutated);
                    let _ = get(&mutated);
                }
            }
        }
        // The unmodified samples must still parse, or the loop above proves nothing.
        assert!(set(SET_SAMPLE).is_ok());
        assert!(get(GET_SAMPLE).is_ok());
    }
}
