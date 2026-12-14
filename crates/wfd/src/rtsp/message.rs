//! RTSP messages as the sink writes them, in RFC 2326 message format.
//!
//! Every value is checked when it is built. Fields that hold text are private,
//! so `write` cannot be handed a CR, LF or NUL that a peer would read as a
//! second message (CRLF injection).

use std::fmt;

use super::method::is_tchar;
use super::{
    MAX_BODY, MAX_HEAD, MAX_HEADERS, MAX_LINE, MAX_REASON, MAX_SESSION_ID, MAX_URI, MethodToken,
};

/// Longest header name in bytes. Not a wire limit; it keeps names short.
const MAX_HEADER_NAME: usize = 64;

/// Headers the writer sets itself from the request or response fields and the
/// body. A caller that could add them could send a second `CSeq` or a wrong
/// `Content-Length`.
const RESERVED_HEADERS: [&str; 2] = ["CSeq", "Content-Length"];

/// Headers that may appear at most once in a message. A second copy is
/// ambiguous: which `Session` names the session? The spelling here is the one
/// `DuplicateHeader` reports.
const ONCE_ONLY_HEADERS: [&str; 3] = ["Session", "Content-Type", "Transport"];

/// A value that failed its check. Display never repeats the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MessageError {
    #[error("URI is empty, too long, or has a byte outside printable ASCII")]
    InvalidUri,
    #[error("session id is empty, too long, or has a byte outside the session-id set")]
    InvalidSessionId,
    #[error("header name is empty, too long, or not an RTSP token")]
    InvalidHeaderName,
    #[error("header value has a control or non-ASCII byte")]
    InvalidHeaderValue,
    #[error("header line is longer than the line limit")]
    HeaderTooLong,
    #[error("the writer sets this header itself")]
    ReservedHeader,
    #[error("header {0} may appear only once in a message")]
    DuplicateHeader(&'static str),
    #[error("too many headers in one message")]
    TooManyHeaders,
}

/// A message that cannot be written within the limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WriteError {
    #[error("body is larger than the body limit")]
    BodyTooLarge,
    #[error("start line and headers are larger than the head limit")]
    HeadTooLarge,
    #[error("response status is outside 100 to 599")]
    BadStatus,
    #[error("reason phrase is too long or has a byte outside printable ASCII and space")]
    BadReason,
    #[error("method token is not a valid RTSP token")]
    BadMethod,
}

/// A request URI. Printable ASCII with no space, so it cannot split the request
/// line. `*` is allowed, as in `OPTIONS *`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uri(String);

impl Uri {
    pub fn new(s: &str) -> Result<Self, MessageError> {
        let well_formed =
            (1..=MAX_URI).contains(&s.len()) && s.bytes().all(|b| (0x21..=0x7e).contains(&b));
        if well_formed {
            Ok(Self(s.to_owned()))
        } else {
            Err(MessageError::InvalidUri)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A session id from the RFC 2326 session-id set: letters, digits and `$-_.+`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionId(String);

impl SessionId {
    pub fn new(s: &str) -> Result<Self, MessageError> {
        let well_formed = (1..=MAX_SESSION_ID).contains(&s.len()) && s.bytes().all(is_session_byte);
        if well_formed {
            Ok(Self(s.to_owned()))
        } else {
            Err(MessageError::InvalidSessionId)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn is_session_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'$' | b'-' | b'_' | b'.' | b'+')
}

/// Ordered header list. The field is private, so every entry passed `insert`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers(Vec<(String, String)>);

impl Headers {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a header. This is the one place the header rules live. The parser
    /// relies on it for the count limit and the once-only headers. Names keep
    /// their case; lookups ignore it.
    pub fn insert(&mut self, name: &str, value: &str) -> Result<(), MessageError> {
        if !is_token(name) {
            return Err(MessageError::InvalidHeaderName);
        }
        if RESERVED_HEADERS
            .iter()
            .any(|reserved| reserved.eq_ignore_ascii_case(name))
        {
            return Err(MessageError::ReservedHeader);
        }
        let value = value.trim_matches(|c: char| c == ' ' || c == '\t');
        // The line is `name: value` without its CRLF. Checked before the bytes
        // so an oversize value is refused without a scan.
        if name.len() + value.len() + 2 > MAX_LINE {
            return Err(MessageError::HeaderTooLong);
        }
        // Tab and printable ASCII only. CR, LF and NUL would start a new line
        // or a new message; other controls and non-ASCII have no place here.
        if !value
            .bytes()
            .all(|b| b == b'\t' || (0x20..=0x7e).contains(&b))
        {
            return Err(MessageError::InvalidHeaderValue);
        }
        let duplicate = ONCE_ONLY_HEADERS
            .into_iter()
            .find(|once| once.eq_ignore_ascii_case(name) && self.get(once).is_some());
        if let Some(once) = duplicate {
            return Err(MessageError::DuplicateHeader(once));
        }
        if self.0.len() >= MAX_HEADERS {
            return Err(MessageError::TooManyHeaders);
        }
        self.0.push((name.to_owned(), value.to_owned()));
        Ok(())
    }

    /// Adds `Session: id`, or `Session: id;timeout=N` when a timeout is given.
    pub fn insert_session(
        &mut self,
        id: &SessionId,
        timeout: Option<u32>,
    ) -> Result<(), MessageError> {
        let value = match timeout {
            Some(secs) => format!("{};timeout={secs}", id.as_str()),
            None => id.as_str().to_owned(),
        };
        self.insert("Session", &value)
    }

    /// The first header whose name matches, ignoring ASCII case.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The headers in the order they were inserted.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(n, v)| (n.as_str(), v.as_str()))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A header name is one to `MAX_HEADER_NAME` bytes of `tchar`, the same set
/// that method tokens use. The length cap is this crate's own.
fn is_token(name: &str) -> bool {
    (1..=MAX_HEADER_NAME).contains(&name.len()) && name.bytes().all(is_tchar)
}

/// A request. The writer adds `CSeq` and, for a non-empty body, `Content-Length`.
/// `Debug` shows the body's length, not its bytes, so a log line stays short.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub method: MethodToken,
    pub uri: Uri,
    pub cseq: u32,
    pub headers: Headers,
    pub body: Vec<u8>,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("uri", &self.uri)
            .field("cseq", &self.cseq)
            .field("headers", &self.headers)
            .field("body", &format_args!("<{} bytes>", self.body.len()))
            .finish()
    }
}

/// A response. The writer adds `CSeq` and, for a non-empty body, `Content-Length`.
/// `Debug` shows the body's length, not its bytes, so a log line stays short.
#[derive(Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub reason: String,
    pub cseq: u32,
    pub headers: Headers,
    pub body: Vec<u8>,
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("reason", &self.reason)
            .field("cseq", &self.cseq)
            .field("headers", &self.headers)
            .field("body", &format_args!("<{} bytes>", self.body.len()))
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Request(Request),
    Response(Response),
}

impl Message {
    /// Serialises the message. The head (start line, headers and the blank
    /// line) is at most `MAX_HEAD` bytes and the body at most `MAX_BODY`.
    pub fn write(&self) -> Result<Vec<u8>, WriteError> {
        match self {
            Message::Request(request) => write_request(request),
            Message::Response(response) => write_response(response),
        }
    }
}

fn write_request(request: &Request) -> Result<Vec<u8>, WriteError> {
    let method = method_text(&request.method)?;
    let uri = request.uri.as_str();
    let start_line = format!("{method} {uri} RTSP/1.0\r\n");
    write_message(&start_line, request.cseq, &request.headers, &request.body)
}

fn write_response(response: &Response) -> Result<Vec<u8>, WriteError> {
    if !(100..=599).contains(&response.status) {
        return Err(WriteError::BadStatus);
    }
    // The reason goes on the status line, so CR, LF and tab are refused as well.
    let reason = response.reason.as_str();
    let reason_ok = reason.len() <= MAX_REASON
        && reason
            .bytes()
            .all(|b| b == b' ' || (0x21..=0x7e).contains(&b));
    if !reason_ok {
        return Err(WriteError::BadReason);
    }
    let status = response.status;
    let start_line = format!("RTSP/1.0 {status} {reason}\r\n");
    write_message(
        &start_line,
        response.cseq,
        &response.headers,
        &response.body,
    )
}

/// The method as it goes on the wire. An `Unknown` token is checked again,
/// because its field is public and a caller could build an invalid one.
fn method_text(token: &MethodToken) -> Result<&str, WriteError> {
    match token {
        MethodToken::Known(method) => Ok(method.as_str()),
        MethodToken::Unknown(text) => {
            if MethodToken::parse(text).is_err() {
                return Err(WriteError::BadMethod);
            }
            Ok(text.as_str())
        }
    }
}

/// Lays out the message in our chosen order (RFC 2326 does not fix header
/// order): start line, `CSeq`, the caller's headers, then `Content-Length`
/// (only when there is a body).
fn write_message(
    start_line: &str,
    cseq: u32,
    headers: &Headers,
    body: &[u8],
) -> Result<Vec<u8>, WriteError> {
    if body.len() > MAX_BODY {
        return Err(WriteError::BodyTooLarge);
    }
    let mut head = String::new();
    head.push_str(start_line);
    push_header(&mut head, "CSeq", &cseq.to_string());
    for (name, value) in headers.iter() {
        push_header(&mut head, name, value);
    }
    if !body.is_empty() {
        push_header(&mut head, "Content-Length", &body.len().to_string());
    }
    head.push_str("\r\n");
    // Checked before the body is appended, so the output is at most MAX_MESSAGE.
    if head.len() > MAX_HEAD {
        return Err(WriteError::HeadTooLarge);
    }
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    Ok(out)
}

fn push_header(head: &mut String, name: &str, value: &str) {
    head.push_str(name);
    head.push_str(": ");
    head.push_str(value);
    head.push_str("\r\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtsp::{MAX_MESSAGE, Method};
    use crate::spec::REQUIRE_TOKEN;

    fn text(bytes: Vec<u8>) -> String {
        String::from_utf8(bytes).unwrap()
    }

    fn options_request(headers: Headers, body: Vec<u8>) -> Message {
        Message::Request(Request {
            method: MethodToken::Known(Method::Options),
            uri: Uri::new("*").unwrap(),
            cseq: 1,
            headers,
            body,
        })
    }

    fn request_with_method(method: MethodToken) -> Message {
        Message::Request(Request {
            method,
            uri: Uri::new("*").unwrap(),
            cseq: 1,
            headers: Headers::new(),
            body: Vec::new(),
        })
    }

    fn response(status: u16, reason: &str) -> Message {
        Message::Response(Response {
            status,
            reason: reason.to_owned(),
            cseq: 1,
            headers: Headers::new(),
            body: Vec::new(),
        })
    }

    #[test]
    fn writes_m1_style_request_exactly() {
        let mut headers = Headers::new();
        headers.insert("Require", REQUIRE_TOKEN).unwrap();
        let bytes = options_request(headers, Vec::new()).write().unwrap();
        assert_eq!(
            bytes,
            b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\n\r\n"
        );
    }

    #[test]
    fn writes_m3_style_request_with_one_content_length() {
        let mut headers = Headers::new();
        headers.insert("Content-Type", "text/parameters").unwrap();
        let msg = Message::Request(Request {
            method: MethodToken::Known(Method::GetParameter),
            uri: Uri::new("rtsp://localhost/wfd1.0").unwrap(),
            cseq: 2,
            headers,
            body: b"wfd_video_formats\r\n".to_vec(),
        });
        assert_eq!(
            msg.write().unwrap(),
            b"GET_PARAMETER rtsp://localhost/wfd1.0 RTSP/1.0\r\nCSeq: 2\r\n\
              Content-Type: text/parameters\r\nContent-Length: 19\r\n\r\n\
              wfd_video_formats\r\n"
        );
    }

    #[test]
    fn writes_m6_style_response_with_session_timeout() {
        let mut headers = Headers::new();
        let id = SessionId::new("12345678").unwrap();
        headers.insert_session(&id, Some(30)).unwrap();
        let msg = Message::Response(Response {
            status: 200,
            reason: "OK".to_owned(),
            cseq: 3,
            headers,
            body: Vec::new(),
        });
        assert_eq!(
            msg.write().unwrap(),
            b"RTSP/1.0 200 OK\r\nCSeq: 3\r\nSession: 12345678;timeout=30\r\n\r\n"
        );
    }

    #[test]
    fn session_without_timeout_is_only_the_id() {
        let mut headers = Headers::new();
        headers
            .insert_session(&SessionId::new("ab$-_.+9").unwrap(), None)
            .unwrap();
        assert_eq!(headers.get("Session"), Some("ab$-_.+9"));
    }

    #[test]
    fn body_bytes_are_written_verbatim() {
        let body = vec![0x00, b'\r', b'\n', 0xff, b'x'];
        let out = options_request(Headers::new(), body.clone())
            .write()
            .unwrap();
        assert!(out.ends_with(&[b'\r', b'\n', b'\r', b'\n', 0x00, b'\r', b'\n', 0xff, b'x']));
    }

    #[test]
    fn uri_accepts_star_and_the_length_limit() {
        assert!(Uri::new("*").is_ok());
        assert!(Uri::new(&"a".repeat(MAX_URI)).is_ok());
        assert_eq!(
            Uri::new(&"a".repeat(MAX_URI + 1)),
            Err(MessageError::InvalidUri)
        );
        assert_eq!(Uri::new(""), Err(MessageError::InvalidUri));
    }

    #[test]
    fn uri_rejects_space_tab_controls_and_non_ascii() {
        for bad in [
            "a\rb",
            "a\nb",
            "a\0b",
            "a\tb",
            "a b",
            "a\u{7f}b",
            "caf\u{e9}",
        ] {
            assert_eq!(Uri::new(bad), Err(MessageError::InvalidUri), "{bad:?}");
        }
    }

    #[test]
    fn session_id_accepts_its_charset_and_the_length_limit() {
        assert!(SessionId::new("AZaz09$-_.+").is_ok());
        assert!(SessionId::new(&"a".repeat(MAX_SESSION_ID)).is_ok());
        assert_eq!(
            SessionId::new(&"a".repeat(MAX_SESSION_ID + 1)),
            Err(MessageError::InvalidSessionId)
        );
        assert_eq!(SessionId::new(""), Err(MessageError::InvalidSessionId));
    }

    #[test]
    fn session_id_rejects_separators_controls_and_non_ascii() {
        for bad in [
            "a;timeout=1",
            "a=b",
            "a b",
            "a\rb",
            "a\nb",
            "a\0b",
            "a\tb",
            "a\u{7f}b",
            "caf\u{e9}",
        ] {
            assert_eq!(
                SessionId::new(bad),
                Err(MessageError::InvalidSessionId),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn header_name_must_be_a_token() {
        for bad in [
            "",
            "A B",
            "A:B",
            "A(B)",
            "A\rB",
            "A\nB",
            "A\0B",
            "A\tB",
            "A\u{7f}",
            "caf\u{e9}",
        ] {
            let mut headers = Headers::new();
            assert_eq!(
                headers.insert(bad, "v"),
                Err(MessageError::InvalidHeaderName),
                "{bad:?}"
            );
        }
        let mut headers = Headers::new();
        assert!(headers.insert("A-b.c_d!#$%&'*+^`|~9", "v").is_ok());
    }

    #[test]
    fn header_name_length_limit() {
        let mut headers = Headers::new();
        assert!(headers.insert(&"A".repeat(64), "v").is_ok());
        assert_eq!(
            headers.insert(&"A".repeat(65), "v"),
            Err(MessageError::InvalidHeaderName)
        );
    }

    #[test]
    fn header_value_rejects_cr_lf_nul_and_controls() {
        for bad in [
            "a\rb",
            "a\nb",
            "a\0b",
            "a\u{7f}b",
            "a\r",
            "caf\u{e9}",
            "\x01",
        ] {
            let mut headers = Headers::new();
            assert_eq!(
                headers.insert("X", bad),
                Err(MessageError::InvalidHeaderValue),
                "{bad:?}"
            );
            assert!(headers.is_empty());
        }
    }

    #[test]
    fn header_value_allows_inner_tab_and_space_and_trims_edges() {
        let mut headers = Headers::new();
        headers.insert("X", "a\tb c").unwrap();
        headers.insert("Y", " \t padded \t ").unwrap();
        assert_eq!(headers.get("X"), Some("a\tb c"));
        assert_eq!(headers.get("Y"), Some("padded"));
    }

    #[test]
    fn header_injection_attempt_is_rejected() {
        let mut headers = Headers::new();
        assert_eq!(
            headers.insert("X", "a\r\nCSeq: 99"),
            Err(MessageError::InvalidHeaderValue)
        );
        assert!(headers.is_empty());
        assert_eq!(
            options_request(headers, Vec::new()).write().unwrap(),
            b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n"
        );
    }

    #[test]
    fn reserved_headers_are_rejected_in_any_case() {
        for name in [
            "CSeq",
            "cseq",
            "CSEQ",
            "Content-Length",
            "CONTENT-LENGTH",
            "content-length",
        ] {
            let mut headers = Headers::new();
            assert_eq!(
                headers.insert(name, "1"),
                Err(MessageError::ReservedHeader),
                "{name}"
            );
        }
    }

    #[test]
    fn too_many_headers_are_rejected() {
        let mut headers = Headers::new();
        for n in 0..MAX_HEADERS {
            headers.insert(&format!("X-{n}"), "v").unwrap();
        }
        assert_eq!(headers.len(), MAX_HEADERS);
        assert_eq!(
            headers.insert("X-last", "v"),
            Err(MessageError::TooManyHeaders)
        );
    }

    #[test]
    fn header_line_length_limit() {
        // "X" + ": " + value is exactly MAX_LINE without its CRLF.
        let fits = "a".repeat(MAX_LINE - 1 - 2);
        let mut headers = Headers::new();
        assert!(headers.insert("X", &fits).is_ok());
        let too_long = "a".repeat(MAX_LINE - 1 - 2 + 1);
        assert_eq!(
            headers.insert("Y", &too_long),
            Err(MessageError::HeaderTooLong)
        );
    }

    #[test]
    fn body_limit_is_enforced_by_write() {
        let max = options_request(Headers::new(), vec![b'x'; MAX_BODY])
            .write()
            .unwrap();
        assert!(max.len() <= MAX_MESSAGE);
        assert_eq!(
            options_request(Headers::new(), vec![b'x'; MAX_BODY + 1]).write(),
            Err(WriteError::BodyTooLarge)
        );
    }

    #[test]
    fn head_larger_than_max_head_is_rejected_by_write() {
        // Each "X-n: " line is 3 + 2 + 1000 + 2 = 1007 bytes. The start line,
        // CSeq and blank line add 31 bytes, so 8 lines fit MAX_HEAD and 9 do not.
        let value = "a".repeat(1000);
        let mut headers = Headers::new();
        for n in 0..8 {
            headers.insert(&format!("X-{n}"), &value).unwrap();
        }
        assert!(options_request(headers.clone(), Vec::new()).write().is_ok());
        headers.insert("X-8", &value).unwrap();
        assert_eq!(
            options_request(headers, Vec::new()).write(),
            Err(WriteError::HeadTooLarge)
        );
    }

    #[test]
    fn status_outside_100_to_599_is_rejected() {
        for status in [0u16, 99, 600, u16::MAX] {
            let msg = response(status, "OK");
            assert_eq!(msg.write(), Err(WriteError::BadStatus), "status {status}");
        }
        assert!(response(100, "OK").write().is_ok());
        assert!(response(599, "OK").write().is_ok());
    }

    #[test]
    fn reason_rules_are_enforced() {
        for bad in ["OK\r", "OK\n", "O\0K", "O\tK", "caf\u{e9}", "O\u{7f}K"] {
            assert_eq!(
                response(200, bad).write(),
                Err(WriteError::BadReason),
                "{bad:?}"
            );
        }
        assert_eq!(
            response(200, &"x".repeat(MAX_REASON + 1)).write(),
            Err(WriteError::BadReason)
        );
        assert!(response(200, &"x".repeat(MAX_REASON)).write().is_ok());
        assert!(response(200, "").write().is_ok());
    }

    #[test]
    fn method_token_is_checked_again_by_write() {
        assert_eq!(
            request_with_method(MethodToken::Unknown("A B".to_owned())).write(),
            Err(WriteError::BadMethod)
        );
        let long = "A".repeat(33);
        for bad in ["", "A\r\nB", "A\u{e9}", "$X", long.as_str()] {
            assert_eq!(
                request_with_method(MethodToken::Unknown(bad.to_owned())).write(),
                Err(WriteError::BadMethod),
                "{bad:?}"
            );
        }
        assert_eq!(
            text(
                request_with_method(MethodToken::Unknown("FOO".to_owned()))
                    .write()
                    .unwrap()
            ),
            "FOO * RTSP/1.0\r\nCSeq: 1\r\n\r\n"
        );
    }

    #[test]
    fn content_length_appears_once_and_matches_body() {
        let out = text(
            options_request(Headers::new(), b"hello".to_vec())
                .write()
                .unwrap(),
        );
        assert_eq!(out.matches("Content-Length").count(), 1);
        assert!(out.contains("\r\nContent-Length: 5\r\n\r\n"));
        assert!(out.ends_with("\r\n\r\nhello"));
    }

    #[test]
    fn content_length_is_absent_for_empty_body() {
        let out = text(options_request(Headers::new(), Vec::new()).write().unwrap());
        assert!(!out.contains("Content-Length"));
    }

    #[test]
    fn get_ignores_case_and_returns_the_first_match() {
        let mut headers = Headers::new();
        headers.insert("Content-Type", "text/parameters").unwrap();
        headers.insert("X", "1").unwrap();
        headers.insert("x", "2").unwrap();
        assert_eq!(headers.get("content-type"), Some("text/parameters"));
        assert_eq!(headers.get("CONTENT-TYPE"), Some("text/parameters"));
        assert_eq!(headers.get("X"), Some("1"));
        assert_eq!(headers.get("Accept"), None);
    }

    #[test]
    fn iter_keeps_insertion_order_and_case() {
        let mut headers = Headers::new();
        headers.insert("B", "2").unwrap();
        headers.insert("a", "1").unwrap();
        let seen: Vec<(&str, &str)> = headers.iter().collect();
        assert_eq!(seen, vec![("B", "2"), ("a", "1")]);
        assert_eq!(headers.len(), 2);
        assert!(!headers.is_empty());
    }

    #[test]
    fn insert_session_twice_is_refused() {
        let mut headers = Headers::new();
        let id = SessionId::new("12345678").unwrap();
        headers.insert_session(&id, Some(30)).unwrap();
        assert_eq!(
            headers.insert_session(&id, None),
            Err(MessageError::DuplicateHeader("Session"))
        );
        assert_eq!(headers.len(), 1);
    }

    #[test]
    fn once_only_headers_are_refused_a_second_time_in_any_case() {
        let mut headers = Headers::new();
        headers.insert("content-type", "text/parameters").unwrap();
        headers.insert("TRANSPORT", "RTP/AVP/UDP;unicast").unwrap();
        assert_eq!(
            headers.insert("CONTENT-TYPE", "text/parameters"),
            Err(MessageError::DuplicateHeader("Content-Type"))
        );
        assert_eq!(
            headers.insert("transport", "RTP/AVP/UDP;unicast"),
            Err(MessageError::DuplicateHeader("Transport"))
        );
        // Headers outside the once-only set may repeat.
        headers.insert("X", "1").unwrap();
        headers.insert("X", "2").unwrap();
        assert_eq!(headers.len(), 4);
    }

    #[test]
    fn debug_shows_the_body_length_not_its_bytes() {
        let request = options_request(Headers::new(), vec![b'x'; MAX_BODY]);
        let shown = format!("{request:?}");
        assert!(shown.contains("body: <16384 bytes>"), "{shown}");
        assert!(shown.len() < 200, "{shown}");

        let response = Message::Response(Response {
            status: 200,
            reason: "OK".to_owned(),
            cseq: 1,
            headers: Headers::new(),
            body: vec![b'x'; MAX_BODY],
        });
        let shown = format!("{response:?}");
        assert!(shown.contains("body: <16384 bytes>"), "{shown}");
        assert!(shown.len() < 200, "{shown}");
    }

    #[test]
    fn debug_escapes_a_hostile_method_token() {
        let request = request_with_method(MethodToken::Unknown("EVIL\r\nX".to_owned()));
        let shown = format!("{request:?}");
        assert!(!shown.contains('\r') && !shown.contains('\n'), "{shown}");
        assert!(shown.contains(r#"Unknown("EVIL??X")"#), "{shown}");
    }
}
