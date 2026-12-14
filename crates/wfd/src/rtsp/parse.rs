//! Stateless parser for the RTSP messages a Wi-Fi Display source sends.
//!
//! Framing follows RFC 2326. The input comes from the network, so
//! each limit is checked before the bytes it guards are read or copied, and no
//! code here panics or indexes a slice.

use super::{
    Headers, MAX_BODY, MAX_HEAD, MAX_LINE, MAX_REASON, MAX_STRAY_PAIRS, Message, MessageError,
    MethodToken, Request, Response, Uri,
};

/// The outcome of parsing a buffer that may hold only part of a message.
/// `Incomplete` always means the buffer is shorter than `MAX_MESSAGE` plus the
/// stray pairs that may come first: a longer buffer is either a whole message or
/// an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    /// A whole message. `consumed` counts its bytes. Bytes after them belong to
    /// the next message and were not looked at.
    Complete { message: Message, consumed: usize },
    /// A valid start of a message. Call again with the same bytes plus more.
    /// `need` is the length the buffer must reach before parsing can complete:
    /// `None` while the head is still open, since no length is known yet, and
    /// `Some(head_len + Content-Length)` once the head has been read.
    Incomplete { need: Option<usize> },
}

/// Why a buffer is not a valid message. After any of these the caller must
/// close the connection: nothing says where the next message starts. No
/// variant carries wire bytes, so the error is safe to log.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("line is longer than the line limit")]
    LineTooLong,
    #[error("start line and headers are longer than the head limit")]
    HeadTooLarge,
    #[error("body is longer than the body limit")]
    BodyTooLarge,
    #[error("too many header lines")]
    TooManyHeaders,
    #[error("start line is malformed")]
    BadStartLine,
    #[error("RTSP version is not 1.0")]
    BadVersion,
    #[error("status code is not three digits from 100 to 599")]
    BadStatus,
    #[error("header line is malformed")]
    BadHeader,
    #[error("bare CR in the head")]
    BareCr,
    #[error("folded header line")]
    ObsFold,
    #[error("duplicate {0} header")]
    Duplicate(&'static str),
    #[error("Content-Length is not a valid length")]
    BadContentLength,
    #[error("CSeq header is missing")]
    MissingCSeq,
    #[error("CSeq is not a valid sequence number")]
    BadCSeq,
    #[error("Transfer-Encoding is not supported")]
    TransferEncoding,
    #[error("interleaved frames are not supported")]
    Interleaved,
    #[error("non-ASCII or control byte in the head")]
    NonAscii,
    /// Only `Framer` returns this: more bytes arrived than its buffer can hold.
    /// `parse` never does.
    #[error("receive buffer is full")]
    BufferFull,
}

/// Parses the first message in `buf`, which may hold only part of one. Up to
/// `MAX_STRAY_PAIRS` stray CRLF pairs before it are skipped and counted in
/// `consumed` and `need`.
///
/// `Incomplete` is not an error: call again with the whole buffer once more
/// bytes arrive. On `Err`, close the connection. Nothing is resynchronised.
pub fn parse(buf: &[u8]) -> Result<Parsed, ParseError> {
    let stray = stray_crlf_len(buf)?;
    let rest = buf.get(stray..).unwrap_or_default();
    Ok(match parse_message(rest)? {
        Parsed::Complete { message, consumed } => Parsed::Complete {
            message,
            consumed: stray.saturating_add(consumed),
        },
        Parsed::Incomplete { need } => Parsed::Incomplete {
            need: need.map(|n| stray.saturating_add(n)),
        },
    })
}

/// Counts the CRLF pairs at the front of `buf`, stopping one past
/// `MAX_STRAY_PAIRS`. A bare CR or LF is not a pair: `parse_message` refuses it.
pub(crate) fn leading_crlf_pairs(buf: &[u8]) -> usize {
    let mut pairs = 0;
    while pairs <= MAX_STRAY_PAIRS && buf.get(pairs * 2..pairs * 2 + 2) == Some(b"\r\n".as_slice())
    {
        pairs += 1;
    }
    pairs
}

/// Bytes of stray CRLF pairs at the front of `buf`. A pair beyond
/// `MAX_STRAY_PAIRS` is an error, as the start line it stands in front of is not
/// valid.
fn stray_crlf_len(buf: &[u8]) -> Result<usize, ParseError> {
    let pairs = leading_crlf_pairs(buf);
    if pairs > MAX_STRAY_PAIRS {
        return Err(ParseError::BadStartLine);
    }
    Ok(pairs * 2)
}

/// Parses one message that starts at the front of `buf`, with no stray pairs.
fn parse_message(buf: &[u8]) -> Result<Parsed, ParseError> {
    let Some(&first) = buf.first() else {
        return Ok(Parsed::Incomplete { need: None });
    };
    // `$` starts an interleaved RTP frame, which needs RTP over TCP. We only
    // offer RTP over UDP, so such a frame is refused rather than skipped.
    if first == b'$' {
        return Err(ParseError::Interleaved);
    }

    // The blank line that ends the head must lie within MAX_HEAD bytes, so
    // nothing past this window is ever read as head.
    let window = buf.get(..MAX_HEAD).unwrap_or(buf);
    let mut start = None;
    let mut fields = Fields::default();
    let mut head_len: usize = 0;
    let mut head_done = false;

    for line in window.split_inclusive(|&b| b == b'\n') {
        let (content, ended) = split_line_end(line);
        check_line_bytes(content)?;
        if !ended {
            // The line is still arriving. Its bytes were checked above.
            break;
        }
        head_len = head_len.saturating_add(line.len());
        let text = std::str::from_utf8(content).map_err(|_| ParseError::NonAscii)?;
        if start.is_none() {
            // An empty first line is refused here: it is not a request line.
            start = Some(parse_start_line(text)?);
        } else if text.is_empty() {
            head_done = true;
            break;
        } else {
            parse_header_line(&mut fields, text)?;
        }
    }

    if !head_done {
        // Without a blank line the head is still open. It is too large once it
        // fills the window, because its blank line can no longer fit.
        return if buf.len() >= MAX_HEAD {
            Err(ParseError::HeadTooLarge)
        } else {
            Ok(Parsed::Incomplete { need: None })
        };
    }

    let start = start.ok_or(ParseError::BadStartLine)?;
    let cseq = fields.cseq.ok_or(ParseError::MissingCSeq)?;
    // Both terms are bounded (MAX_HEAD, MAX_BODY), so this cannot wrap.
    let body_end = head_len.saturating_add(fields.content_length.unwrap_or(0));
    // A short body is a wait, not an error. The length was checked against
    // MAX_BODY when its header was read, so nothing large was allocated.
    let Some(body) = buf.get(head_len..body_end) else {
        return Ok(Parsed::Incomplete {
            need: Some(body_end),
        });
    };
    let body = body.to_vec();
    let message = match start {
        Start::Request { method, uri } => Message::Request(Request {
            method,
            uri,
            cseq,
            headers: fields.headers,
            body,
        }),
        Start::Response { status, reason } => Message::Response(Response {
            status,
            reason,
            cseq,
            headers: fields.headers,
            body,
        }),
    };
    Ok(Parsed::Complete {
        message,
        consumed: body_end,
    })
}

/// The start line, already classified.
enum Start {
    Request { method: MethodToken, uri: Uri },
    Response { status: u16, reason: String },
}

/// Header fields collected while the head is read. `CSeq` and `Content-Length`
/// are kept here, not in `headers`, because `Headers` refuses to store them.
#[derive(Default)]
struct Fields {
    headers: Headers,
    cseq: Option<u32>,
    content_length: Option<usize>,
}

/// Splits off the line ending. Returns the line without its LF and one CR, and
/// whether the LF was there. A CR at the end of a partial line is dropped as
/// well: it may be the first half of CRLF, and is checked once the LF arrives.
fn split_line_end(line: &[u8]) -> (&[u8], bool) {
    let (content, ended) = match line.strip_suffix(b"\n") {
        Some(content) => (content, true),
        None => (line, false),
    };
    (content.strip_suffix(b"\r").unwrap_or(content), ended)
}

/// Checks a line's length and bytes before any of it is parsed. Tab is allowed
/// because it is legal inside header values. A CR left here is a bare CR, since
/// the one before an LF was already removed.
fn check_line_bytes(content: &[u8]) -> Result<(), ParseError> {
    if content.len() > MAX_LINE {
        return Err(ParseError::LineTooLong);
    }
    for &b in content {
        match b {
            b'\r' => return Err(ParseError::BareCr),
            b'\t' | 0x20..=0x7e => {}
            _ => return Err(ParseError::NonAscii),
        }
    }
    Ok(())
}

/// Reads the start line. A `RTSP/` prefix makes it a response; anything else is
/// a request.
fn parse_start_line(line: &str) -> Result<Start, ParseError> {
    if line.starts_with("RTSP/") {
        parse_status_line(line)
    } else {
        parse_request_line(line)
    }
}

/// `METHOD SP URI SP RTSP/1.0`, with single spaces only. Method tokens are
/// case-sensitive; a valid but unknown method is kept so the caller can answer 501.
fn parse_request_line(line: &str) -> Result<Start, ParseError> {
    let mut parts = line.split(' ');
    let (Some(method), Some(uri), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ParseError::BadStartLine);
    };
    let method = MethodToken::parse(method).map_err(|_| ParseError::BadStartLine)?;
    let uri = Uri::new(uri).map_err(|_| ParseError::BadStartLine)?;
    check_version(version)?;
    Ok(Start::Request { method, uri })
}

/// `RTSP/1.0 SP status [SP reason]`. The reason may be empty or missing.
fn parse_status_line(line: &str) -> Result<Start, ParseError> {
    let (version, rest) = line.split_once(' ').ok_or(ParseError::BadStartLine)?;
    check_version(version)?;
    let (code, reason) = rest.split_once(' ').unwrap_or((rest, ""));
    // Exactly three digits. `str::parse` would also accept a sign.
    if code.len() != 3 || !all_digits(code) {
        return Err(ParseError::BadStatus);
    }
    let status = code.parse::<u16>().map_err(|_| ParseError::BadStatus)?;
    if !(100..=599).contains(&status) {
        return Err(ParseError::BadStatus);
    }
    // Printable ASCII and space only, the same set the writer accepts.
    let printable = reason.bytes().all(|b| (0x20..=0x7e).contains(&b));
    if reason.len() > MAX_REASON || !printable {
        return Err(ParseError::BadStartLine);
    }
    Ok(Start::Response {
        status,
        reason: reason.to_owned(),
    })
}

fn check_version(version: &str) -> Result<(), ParseError> {
    if version == "RTSP/1.0" {
        Ok(())
    } else {
        Err(ParseError::BadVersion)
    }
}

/// Adds one header line to `fields`. Folded lines are refused rather than
/// unfolded, so a value cannot be read two different ways.
fn parse_header_line(fields: &mut Fields, line: &str) -> Result<(), ParseError> {
    if line.starts_with([' ', '\t']) {
        return Err(ParseError::ObsFold);
    }
    let (name, raw_value) = line.split_once(':').ok_or(ParseError::BadHeader)?;
    let value = raw_value.trim_matches([' ', '\t']);

    // These names match exactly, so `X : v` never reaches them. It goes to
    // `Headers::insert`, which refuses the space as a bad header name.
    if name.eq_ignore_ascii_case("CSeq") {
        if fields.cseq.is_some() {
            return Err(ParseError::Duplicate("CSeq"));
        }
        fields.cseq = Some(parse_cseq(value)?);
    } else if name.eq_ignore_ascii_case("Content-Length") {
        if fields.content_length.is_some() {
            return Err(ParseError::Duplicate("Content-Length"));
        }
        fields.content_length = Some(parse_content_length(value)?);
    } else if name.eq_ignore_ascii_case("Transfer-Encoding") {
        // A chunked body would need a decoder, and the sink never asks for one.
        return Err(ParseError::TransferEncoding);
    } else {
        // `Headers` owns the other header rules: the count limit and the
        // once-only headers. Its refusals map onto the parser's errors below.
        fields.headers.insert(name, value).map_err(header_error)?;
    }
    Ok(())
}

/// Maps a refusal from `Headers::insert` onto the parser's errors.
fn header_error(err: MessageError) -> ParseError {
    match err {
        MessageError::TooManyHeaders => ParseError::TooManyHeaders,
        MessageError::HeaderTooLong => ParseError::LineTooLong,
        MessageError::DuplicateHeader(name) => ParseError::Duplicate(name),
        MessageError::InvalidUri
        | MessageError::InvalidSessionId
        | MessageError::InvalidHeaderName
        | MessageError::InvalidHeaderValue
        | MessageError::ReservedHeader => ParseError::BadHeader,
    }
}

/// `CSeq` is 1 to 10 ASCII digits that fit a `u32`. The digits are checked
/// first, because `str::parse` would also accept a leading `+`.
fn parse_cseq(value: &str) -> Result<u32, ParseError> {
    if !(1..=10).contains(&value.len()) || !all_digits(value) {
        return Err(ParseError::BadCSeq);
    }
    value.parse::<u32>().map_err(|_| ParseError::BadCSeq)
}

/// `Content-Length` is 1 to 20 ASCII digits that fit a `u64`. The size is
/// checked against `MAX_BODY` here, so an oversize body is refused before any
/// of its bytes are waited for.
fn parse_content_length(value: &str) -> Result<usize, ParseError> {
    if !(1..=20).contains(&value.len()) || !all_digits(value) {
        return Err(ParseError::BadContentLength);
    }
    let declared = value
        .parse::<u64>()
        .map_err(|_| ParseError::BadContentLength)?;
    usize::try_from(declared)
        .ok()
        .filter(|&n| n <= MAX_BODY)
        .ok_or(ParseError::BodyTooLarge)
}

/// True for a string of ASCII digits. An empty string is also true, so callers
/// check the length themselves.
fn all_digits(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtsp::{MAX_HEADERS, MAX_MESSAGE, MAX_STRAY_PAIRS, MAX_URI, Method, SessionId};
    use crate::spec::REQUIRE_TOKEN;

    /// M1: the source's OPTIONS request.
    fn m1() -> Message {
        let mut headers = Headers::new();
        headers.insert("Require", REQUIRE_TOKEN).unwrap();
        Message::Request(Request {
            method: MethodToken::Known(Method::Options),
            uri: Uri::new("*").unwrap(),
            cseq: 1,
            headers,
            body: Vec::new(),
        })
    }

    /// M3: GET_PARAMETER with a body.
    fn m3() -> Message {
        let mut headers = Headers::new();
        headers.insert("Content-Type", "text/parameters").unwrap();
        Message::Request(Request {
            method: MethodToken::Known(Method::GetParameter),
            uri: Uri::new("rtsp://localhost/wfd1.0").unwrap(),
            cseq: 2,
            headers,
            body: b"wfd_video_formats\r\n".to_vec(),
        })
    }

    /// M6: the sink's SETUP reply, with a session timeout.
    fn m6() -> Message {
        let mut headers = Headers::new();
        let id = SessionId::new("12345678").unwrap();
        headers.insert_session(&id, Some(30)).unwrap();
        Message::Response(Response {
            status: 200,
            reason: "OK".to_owned(),
            cseq: 3,
            headers,
            body: Vec::new(),
        })
    }

    /// The fixture messages the sink handles.
    fn fixture_messages() -> Vec<Message> {
        vec![m1(), m3(), m6()]
    }

    /// Wire bytes of each fixture message, plus one LF-only message.
    fn fixtures() -> Vec<Vec<u8>> {
        let mut out: Vec<Vec<u8>> = fixture_messages()
            .iter()
            .map(|message| message.write().unwrap())
            .collect();
        out.push(b"options * RTSP/1.0\nCSeq: 1\nContent-Length: 3\n\nabc".to_vec());
        out
    }

    /// Writes `message`, parses the bytes back, and checks that the message is
    /// unchanged and that the parser consumed all of it.
    fn assert_round_trip(message: &Message) {
        let bytes = message.write().unwrap();
        assert_eq!(complete(&bytes), (message.clone(), bytes.len()));
    }

    /// One message of each kind: a request with no body, a request with `body`
    /// (M3 style) and a response with `body`. Calling this with an empty and a
    /// non-empty body covers every kind with and without a body.
    fn one_of_each_kind(headers: &Headers, uri: &str, body: &[u8]) -> Vec<Message> {
        let uri = Uri::new(uri).unwrap();
        vec![
            Message::Request(Request {
                method: MethodToken::Known(Method::Options),
                uri: uri.clone(),
                cseq: 1,
                headers: headers.clone(),
                body: Vec::new(),
            }),
            Message::Request(Request {
                method: MethodToken::Known(Method::GetParameter),
                uri,
                cseq: 2,
                headers: headers.clone(),
                body: body.to_vec(),
            }),
            Message::Response(Response {
                status: 200,
                reason: "OK".to_owned(),
                cseq: 3,
                headers: headers.clone(),
                body: body.to_vec(),
            }),
        ]
    }

    fn complete(buf: &[u8]) -> (Message, usize) {
        match parse(buf) {
            Ok(Parsed::Complete { message, consumed }) => (message, consumed),
            other => panic!("expected a complete message, got {other:?}"),
        }
    }

    fn err_of(buf: &[u8]) -> ParseError {
        match parse(buf) {
            Err(err) => err,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    fn as_request(message: Message) -> Request {
        match message {
            Message::Request(request) => request,
            other => panic!("expected a request, got {other:?}"),
        }
    }

    fn as_response(message: Message) -> Response {
        match message {
            Message::Response(response) => response,
            other => panic!("expected a response, got {other:?}"),
        }
    }

    /// A valid request with one caller-chosen header line.
    fn with_header(line: &[u8]) -> Vec<u8> {
        let mut buf = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n".to_vec();
        buf.extend_from_slice(line);
        buf.extend_from_slice(b"\r\n\r\n");
        buf
    }

    /// A valid request with `extra` header lines besides CSeq.
    fn request_with_extra_headers(extra: usize) -> Vec<u8> {
        let mut buf = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n".to_vec();
        for n in 0..extra {
            buf.extend_from_slice(format!("X-{n}: v\r\n").as_bytes());
        }
        buf.extend_from_slice(b"\r\n");
        buf
    }

    /// A valid request head of exactly `total` bytes, blank line included.
    /// Filler lines carry 1000-byte values, and one last line takes the rest.
    fn head_of_len(total: usize) -> Vec<u8> {
        let mut head = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n".to_vec();
        // Each filler line is "X-F: " + 1000 bytes + CRLF = 1007 bytes.
        let mut rest = total - head.len() - 2;
        while rest > 1007 {
            head.extend_from_slice(b"X-F: ");
            head.extend(std::iter::repeat_n(b'a', 1000));
            head.extend_from_slice(b"\r\n");
            rest -= 1007;
        }
        // "X-L: " + value + CRLF is 7 bytes plus the value.
        head.extend_from_slice(b"X-L: ");
        head.extend(std::iter::repeat_n(b'a', rest - 7));
        head.extend_from_slice(b"\r\n\r\n");
        head
    }

    #[test]
    fn round_trip_m1_request() {
        let bytes = m1().write().unwrap();
        assert_eq!(complete(&bytes), (m1(), bytes.len()));
    }

    #[test]
    fn round_trip_m3_request_with_body() {
        let bytes = m3().write().unwrap();
        assert_eq!(complete(&bytes), (m3(), bytes.len()));
    }

    #[test]
    fn round_trip_m6_response_with_session_timeout() {
        let bytes = m6().write().unwrap();
        let (message, consumed) = complete(&bytes);
        assert_eq!(message, m6());
        assert_eq!(consumed, bytes.len());
        assert_eq!(
            as_response(message).headers.get("Session"),
            Some("12345678;timeout=30")
        );
    }

    #[test]
    fn empty_buffer_is_incomplete() {
        assert_eq!(parse(b""), Ok(Parsed::Incomplete { need: None }));
    }

    #[test]
    fn incomplete_says_how_many_bytes_it_needs() {
        let head = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nContent-Length: 10\r\n\r\n";
        let mut buf = head.to_vec();
        buf.extend_from_slice(b"abc");
        assert_eq!(
            parse(&buf),
            Ok(Parsed::Incomplete {
                need: Some(head.len() + 10)
            })
        );
        // The head is still open, so no body length is known yet.
        assert_eq!(
            parse(&head[..head.len() - 2]),
            Ok(Parsed::Incomplete { need: None })
        );
    }

    #[test]
    fn lf_only_line_endings_parse() {
        let buf =
            b"GET_PARAMETER rtsp://localhost/wfd1.0 RTSP/1.0\nCSeq: 2\nContent-Length: 3\n\nabc";
        let (message, consumed) = complete(buf);
        assert_eq!(consumed, buf.len());
        assert_eq!(as_request(message).body, b"abc");
    }

    #[test]
    fn mixed_line_endings_parse() {
        let buf = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\n\r\n";
        let (message, consumed) = complete(buf);
        assert_eq!(consumed, buf.len());
        assert_eq!(as_request(message).cseq, 1);
    }

    #[test]
    fn pipelined_messages_leave_the_second_unread() {
        let first = m3().write().unwrap();
        let second = m1().write().unwrap();
        let mut both = first.clone();
        both.extend_from_slice(&second);

        let (message, consumed) = complete(&both);
        assert_eq!(message, m3());
        assert_eq!(consumed, first.len());

        let rest = both.get(consumed..).unwrap();
        assert_eq!(complete(rest), (m1(), second.len()));
    }

    #[test]
    fn every_proper_prefix_of_a_message_is_incomplete() {
        for full in fixtures() {
            for n in 0..full.len() {
                match parse(&full[..n]) {
                    // Once the head is read, `need` is the full message length.
                    Ok(Parsed::Incomplete { need }) => assert!(
                        need.is_none_or(|need| need > n && need <= full.len()),
                        "{n} bytes of {full:?}, need {need:?}"
                    ),
                    other => panic!("{n} bytes of {full:?}: {other:?}"),
                }
            }
            assert!(matches!(parse(&full), Ok(Parsed::Complete { .. })));
        }
    }

    #[test]
    fn interleaved_frame_is_rejected() {
        assert_eq!(err_of(b"$"), ParseError::Interleaved);
        assert_eq!(err_of(b"$\x00\x00\x04abcd"), ParseError::Interleaved);
    }

    #[test]
    fn partial_line_over_max_line_is_rejected_while_incomplete() {
        let over = vec![b'A'; MAX_LINE + 1];
        assert_eq!(err_of(&over), ParseError::LineTooLong);
        let at_limit = vec![b'A'; MAX_LINE];
        assert_eq!(parse(&at_limit), Ok(Parsed::Incomplete { need: None }));
    }

    #[test]
    fn complete_line_over_max_line_is_rejected_and_at_limit_accepted() {
        // "X: " plus the value is the line content, which excludes CRLF.
        let over = format!(
            "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nX: {}\r\n\r\n",
            "a".repeat(MAX_LINE - 2)
        );
        assert_eq!(err_of(over.as_bytes()), ParseError::LineTooLong);

        let at = format!(
            "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nX: {}\r\n\r\n",
            "a".repeat(MAX_LINE - 3)
        );
        let (message, consumed) = complete(at.as_bytes());
        assert_eq!(consumed, at.len());
        assert_eq!(
            as_request(message).headers.get("X").map(str::len),
            Some(MAX_LINE - 3)
        );
    }

    #[test]
    fn colon_without_space_at_the_line_limit_is_refused() {
        // "X:" plus 1021 bytes is MAX_LINE - 1 content bytes and is accepted.
        let fits = format!(
            "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nX:{}\r\n\r\n",
            "a".repeat(MAX_LINE - 3)
        );
        assert!(parse(fits.as_bytes()).is_ok());
        // "X:" plus 1022 bytes is exactly MAX_LINE content bytes, and is refused.
        // That is deliberate: `Headers::insert` counts the separator as ": " (two
        // bytes), so its sum is one over the limit. Refusing errs on the safe side.
        let over = format!(
            "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nX:{}\r\n\r\n",
            "a".repeat(MAX_LINE - 2)
        );
        assert_eq!(err_of(over.as_bytes()), ParseError::LineTooLong);
    }

    #[test]
    fn partial_line_at_max_line_then_lone_cr_is_incomplete() {
        // The CR may be the first half of a CRLF, so the parser waits for the LF.
        let mut buf = vec![b'A'; MAX_LINE];
        buf.push(b'\r');
        assert_eq!(parse(&buf), Ok(Parsed::Incomplete { need: None }));
        // One byte more is over the line limit, whether or not the CR follows.
        buf.insert(0, b'A');
        assert_eq!(err_of(&buf), ParseError::LineTooLong);
    }

    #[test]
    fn body_may_contain_a_head_terminator_and_a_request_line() {
        // The body ends at Content-Length. Blank lines and a request line inside
        // it are body bytes, not the end of the head or a second message.
        let body = b"\r\n\r\nOPTIONS * RTSP/1.0\r\nCSeq: 9\r\n\r\n".to_vec();
        let head = format!(
            "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        let mut buf = head.into_bytes();
        buf.extend_from_slice(&body);
        let consumed = buf.len();
        buf.extend_from_slice(b"OPTIONS * RTSP/1.0\r\nCSeq: 2\r\n\r\n");
        let (message, used) = complete(&buf);
        assert_eq!(used, consumed);
        assert_eq!(as_request(message).body, body);
    }

    #[test]
    fn bare_cr_before_the_crlf_of_a_header_is_rejected() {
        // "X: a\r\r\n": the first CR is not part of the CRLF.
        assert_eq!(
            err_of(b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nX: a\r\r\n\r\n"),
            ParseError::BareCr
        );
    }

    #[test]
    fn interleaved_frame_pipelined_after_a_message_is_refused_on_its_own() {
        let first = m1().write().unwrap();
        let mut buf = first.clone();
        buf.extend_from_slice(b"$\x00\x00\x04abcd");
        let (message, consumed) = complete(&buf);
        assert_eq!(message, m1());
        assert_eq!(consumed, first.len());
        assert_eq!(err_of(&buf[consumed..]), ParseError::Interleaved);
    }

    #[test]
    fn round_trip_at_max_length_header_line() {
        // "X: " plus the value is MAX_LINE bytes without the CRLF.
        let mut headers = Headers::new();
        headers.insert("X", &"a".repeat(MAX_LINE - 3)).unwrap();
        for message in one_of_each_kind(&headers, "*", b"") {
            assert_round_trip(&message);
        }
    }

    #[test]
    fn round_trip_at_max_uri() {
        let uri = "a".repeat(MAX_URI);
        for message in one_of_each_kind(&Headers::new(), &uri, b"") {
            assert_round_trip(&message);
        }
    }

    #[test]
    fn round_trip_at_max_body() {
        let body = vec![b'x'; MAX_BODY];
        for message in one_of_each_kind(&Headers::new(), "*", &body) {
            assert_round_trip(&message);
        }
    }

    #[test]
    fn head_of_exactly_max_head_bytes_is_accepted() {
        let head = head_of_len(MAX_HEAD);
        let (message, consumed) = complete(&head);
        assert_eq!(consumed, MAX_HEAD);
        assert_eq!(as_request(message).cseq, 1);
    }

    #[test]
    fn head_one_byte_over_max_head_is_too_large() {
        assert_eq!(err_of(&head_of_len(MAX_HEAD + 1)), ParseError::HeadTooLarge);
    }

    #[test]
    fn head_without_blank_line_at_limit_is_too_large() {
        let mut buf = b"OPTIONS * RTSP/1.0\r\n".to_vec();
        for n in 0..9 {
            buf.extend_from_slice(format!("X-{n}: ").as_bytes());
            buf.extend(std::iter::repeat_n(b'a', 1000));
            buf.extend_from_slice(b"\r\n");
        }
        assert_eq!(err_of(&buf), ParseError::HeadTooLarge);
        assert_eq!(parse(&buf[..100]), Ok(Parsed::Incomplete { need: None }));
    }

    #[test]
    fn thirty_two_header_lines_besides_cseq_are_accepted() {
        // CSeq is not stored in `Headers`, so MAX_HEADERS more lines still fit.
        let (message, _) = complete(&request_with_extra_headers(MAX_HEADERS));
        assert_eq!(as_request(message).headers.len(), MAX_HEADERS);
    }

    #[test]
    fn thirty_three_header_lines_besides_cseq_are_rejected() {
        assert_eq!(
            err_of(&request_with_extra_headers(MAX_HEADERS + 1)),
            ParseError::TooManyHeaders
        );
    }

    #[test]
    fn round_trip_at_header_count_limit_without_body() {
        let mut headers = Headers::new();
        for n in 0..MAX_HEADERS {
            headers.insert(&format!("X-{n}"), "v").unwrap();
        }
        for message in one_of_each_kind(&headers, "*", b"") {
            assert_round_trip(&message);
        }
    }

    #[test]
    fn round_trip_at_header_count_limit_with_body() {
        let mut headers = Headers::new();
        for n in 0..MAX_HEADERS {
            headers.insert(&format!("X-{n}"), "v").unwrap();
        }
        for message in one_of_each_kind(&headers, "*", b"hello") {
            assert_round_trip(&message);
        }
    }

    #[test]
    fn body_over_max_body_is_refused_before_the_body_arrives() {
        let head = format!(
            "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY + 1
        );
        assert_eq!(err_of(head.as_bytes()), ParseError::BodyTooLarge);

        let mut one_byte = head.into_bytes();
        one_byte.push(b'x');
        assert_eq!(err_of(&one_byte), ParseError::BodyTooLarge);
    }

    #[test]
    fn body_at_max_body_waits_for_its_bytes() {
        let head = format!("OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nContent-Length: {MAX_BODY}\r\n\r\n");
        let need = head.len() + MAX_BODY;
        assert_eq!(
            parse(head.as_bytes()),
            Ok(Parsed::Incomplete { need: Some(need) })
        );

        let mut full = head.into_bytes();
        full.extend(std::iter::repeat_n(b'x', MAX_BODY));
        let (message, consumed) = complete(&full);
        assert_eq!(consumed, full.len());
        assert_eq!(as_request(message).body.len(), MAX_BODY);
    }

    #[test]
    fn bad_content_length_values_are_rejected() {
        for value in [
            "+5",
            "-1",
            "0x10",
            "99999999999999999999",
            "1000000000000000000000",
            "5 5",
            "",
        ] {
            let line = format!("Content-Length:{value}");
            assert_eq!(
                err_of(&with_header(line.as_bytes())),
                ParseError::BadContentLength,
                "{value:?}"
            );
        }
    }

    #[test]
    fn duplicate_single_valued_headers_are_rejected() {
        let cases = [
            ("CSeq: 1", "cseq: 1", "CSeq"),
            ("Content-Length: 0", "CONTENT-LENGTH: 0", "Content-Length"),
            ("Session: 12345678", "session: 87654321", "Session"),
            (
                "Content-Type: text/parameters",
                "Content-Type: text/parameters",
                "Content-Type",
            ),
            (
                "Transport: RTP/AVP/UDP;unicast;client_port=1028",
                "transport: RTP/AVP/UDP;unicast;client_port=1029",
                "Transport",
            ),
        ];
        for (first, second, name) in cases {
            let buf = format!("OPTIONS * RTSP/1.0\r\n{first}\r\n{second}\r\n\r\n");
            assert_eq!(
                err_of(buf.as_bytes()),
                ParseError::Duplicate(name),
                "{first} then {second}"
            );
        }
    }

    #[test]
    fn transfer_encoding_is_rejected_whatever_its_value() {
        assert_eq!(
            err_of(&with_header(b"Transfer-Encoding: chunked")),
            ParseError::TransferEncoding
        );
        assert_eq!(
            err_of(&with_header(b"transfer-encoding: identity")),
            ParseError::TransferEncoding
        );
    }

    #[test]
    fn space_or_tab_before_colon_is_a_bad_header() {
        let lines: [&[u8]; 4] = [b"X : v", b"X\t: v", b"Content-Length : 5", b"CSeq : 9"];
        for line in lines {
            assert_eq!(
                err_of(&with_header(line)),
                ParseError::BadHeader,
                "{line:?}"
            );
        }
    }

    #[test]
    fn header_without_colon_or_with_empty_name_is_a_bad_header() {
        assert_eq!(err_of(&with_header(b"Xv")), ParseError::BadHeader);
        assert_eq!(err_of(&with_header(b": v")), ParseError::BadHeader);
    }

    #[test]
    fn header_name_length_limit_is_64_bytes() {
        let at = format!("{}: v", "A".repeat(64));
        assert!(parse(&with_header(at.as_bytes())).is_ok());
        let over = format!("{}: v", "A".repeat(65));
        assert_eq!(err_of(&with_header(over.as_bytes())), ParseError::BadHeader);
    }

    #[test]
    fn obs_fold_is_rejected() {
        assert_eq!(err_of(&with_header(b"X: a\r\n b")), ParseError::ObsFold);
        assert_eq!(err_of(&with_header(b"X: a\r\n\tb")), ParseError::ObsFold);
    }

    #[test]
    fn bare_cr_is_rejected() {
        assert_eq!(err_of(&with_header(b"X: a\rb")), ParseError::BareCr);
        assert_eq!(
            err_of(b"OPTIONS *\rRTSP/1.0\r\nCSeq: 1\r\n\r\n"),
            ParseError::BareCr
        );
    }

    #[test]
    fn nul_and_high_bytes_are_non_ascii() {
        assert_eq!(err_of(&with_header(b"X: a\x00b")), ParseError::NonAscii);
        assert_eq!(err_of(&with_header(b"X: caf\x80")), ParseError::NonAscii);
        assert_eq!(err_of(&with_header(b"X: a\x7fb")), ParseError::NonAscii);
    }

    #[test]
    fn control_byte_in_uri_is_non_ascii() {
        // Control bytes are caught for the whole head before the start line is split.
        assert_eq!(
            err_of(b"OPTIONS rtsp://a\x01b RTSP/1.0\r\nCSeq: 1\r\n\r\n"),
            ParseError::NonAscii
        );
    }

    #[test]
    fn bad_versions_are_rejected() {
        for start in [
            "RTSP/2.0 200 OK",
            "RTSP/1.1 200 OK",
            "OPTIONS * RTSP/2.0",
            "OPTIONS * HTTP/1.1",
        ] {
            let buf = format!("{start}\r\nCSeq: 1\r\n\r\n");
            assert_eq!(err_of(buf.as_bytes()), ParseError::BadVersion, "{start}");
        }
    }

    #[test]
    fn bad_status_codes_are_rejected() {
        for code in ["099", "600", "20", "2000", "+200"] {
            let buf = format!("RTSP/1.0 {code} OK\r\nCSeq: 1\r\n\r\n");
            assert_eq!(err_of(buf.as_bytes()), ParseError::BadStatus, "{code}");
        }
    }

    #[test]
    fn status_line_without_reason_and_at_range_ends_is_accepted() {
        assert_eq!(
            as_response(complete(b"RTSP/1.0 100 Continue\r\nCSeq: 1\r\n\r\n").0).status,
            100
        );
        let (message, _) = complete(b"RTSP/1.0 599\r\nCSeq: 1\r\n\r\n");
        let response = as_response(message);
        assert_eq!((response.status, response.reason.as_str()), (599, ""));
        let (message, _) = complete(b"RTSP/1.0 200 \r\nCSeq: 1\r\n\r\n");
        assert_eq!(as_response(message).reason, "");
    }

    #[test]
    fn reason_phrase_limits_are_enforced() {
        let long = format!(
            "RTSP/1.0 200 {}\r\nCSeq: 1\r\n\r\n",
            "x".repeat(MAX_REASON + 1)
        );
        assert_eq!(err_of(long.as_bytes()), ParseError::BadStartLine);
        assert_eq!(
            err_of(b"RTSP/1.0 200 O\tK\r\nCSeq: 1\r\n\r\n"),
            ParseError::BadStartLine
        );
    }

    #[test]
    fn missing_cseq_is_rejected_in_requests_and_responses() {
        assert_eq!(
            err_of(b"OPTIONS * RTSP/1.0\r\n\r\n"),
            ParseError::MissingCSeq
        );
        assert_eq!(err_of(b"RTSP/1.0 200 OK\r\n\r\n"), ParseError::MissingCSeq);
    }

    #[test]
    fn bad_cseq_values_are_rejected() {
        for value in [
            "+1",
            "-1",
            "4294967296",
            "12345678901",
            "abc",
            "",
            "1 2",
            "0x1",
        ] {
            let buf = format!("OPTIONS * RTSP/1.0\r\nCSeq:{value}\r\n\r\n");
            assert_eq!(err_of(buf.as_bytes()), ParseError::BadCSeq, "{value:?}");
        }
    }

    #[test]
    fn largest_u32_cseq_is_accepted() {
        let (message, _) = complete(b"OPTIONS * RTSP/1.0\r\nCSeq: 4294967295\r\n\r\n");
        assert_eq!(as_request(message).cseq, u32::MAX);
    }

    #[test]
    fn request_line_must_be_exactly_method_uri_version() {
        let cases: [&[u8]; 6] = [
            b"OPTIONS  * RTSP/1.0",
            b"OPTIONS * RTSP/1.0 extra",
            b"OPTIONS *",
            b"OPTIONS * RTSP/1.0 ",
            b"OPTIONS a\tb RTSP/1.0",
            b"BAD/METHOD * RTSP/1.0",
        ];
        for line in cases {
            let mut buf = line.to_vec();
            buf.extend_from_slice(b"\r\nCSeq: 1\r\n\r\n");
            assert_eq!(err_of(&buf), ParseError::BadStartLine, "{line:?}");
        }
    }

    #[test]
    fn request_uri_length_limit_is_enforced() {
        let buf = format!(
            "OPTIONS {} RTSP/1.0\r\nCSeq: 1\r\n\r\n",
            "a".repeat(MAX_URI + 1)
        );
        assert_eq!(err_of(buf.as_bytes()), ParseError::BadStartLine);
    }

    #[test]
    fn bare_lf_as_first_line_is_a_bad_start_line() {
        assert_eq!(err_of(b"\nCSeq: 1\n\n"), ParseError::BadStartLine);
        // A bare LF is not a stray pair, so it is not skipped either.
        assert_eq!(
            err_of(b"\n\r\nOPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n"),
            ParseError::BadStartLine
        );
    }

    #[test]
    fn up_to_four_stray_crlf_pairs_before_a_message_are_skipped_and_counted() {
        let msg = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n";
        for pairs in 0..=MAX_STRAY_PAIRS {
            let mut buf = b"\r\n".repeat(pairs);
            buf.extend_from_slice(msg);
            match parse(&buf) {
                Ok(Parsed::Complete { message, consumed }) => {
                    assert!(matches!(message, Message::Request(_)), "{pairs} pairs");
                    assert_eq!(consumed, buf.len(), "{pairs} pairs");
                }
                other => panic!("{pairs} pairs: {other:?}"),
            }
        }
    }

    #[test]
    fn a_fifth_stray_crlf_pair_is_an_error_with_or_without_a_message() {
        let mut buf = b"\r\n".repeat(MAX_STRAY_PAIRS + 1);
        assert_eq!(err_of(&buf), ParseError::BadStartLine);
        buf.extend_from_slice(b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n");
        assert_eq!(err_of(&buf), ParseError::BadStartLine);
    }

    #[test]
    fn stray_pairs_with_no_message_after_them_are_a_wait_with_no_length() {
        assert_eq!(parse(b"\r\n\r\n"), Ok(Parsed::Incomplete { need: None }));
        // Two pairs and the start of a message: the wait is for the rest of the head.
        assert_eq!(
            parse(b"\r\n\r\nOPTIONS * RTSP/1.0\r\n"),
            Ok(Parsed::Incomplete { need: None })
        );
        // A body that has not fully arrived: `need` counts the stray pair too.
        assert_eq!(
            parse(b"\r\nSET_PARAMETER * RTSP/1.0\r\nCSeq: 2\r\nContent-Length: 5\r\n\r\nab"),
            // One stray pair (2 bytes), a 56-byte head and a 5-byte body.
            Ok(Parsed::Incomplete {
                need: Some(2 + 56 + 5)
            })
        );
    }

    #[test]
    fn bare_cr_lf_or_dollar_after_stray_pairs_is_still_refused() {
        assert_eq!(
            err_of(b"\r\n\nOPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n"),
            ParseError::BadStartLine
        );
        assert_eq!(
            err_of(b"\r\r\nOPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n"),
            ParseError::BareCr
        );
        assert_eq!(err_of(b"\r\n$\x00\x00\x00\x00"), ParseError::Interleaved);
    }

    #[test]
    fn unknown_and_lowercase_methods_are_kept_as_unknown() {
        let lower = as_request(complete(b"options * RTSP/1.0\r\nCSeq: 1\r\n\r\n").0);
        assert_eq!(lower.method, MethodToken::Unknown("options".to_owned()));

        let describe = as_request(complete(b"DESCRIBE rtsp://x RTSP/1.0\r\nCSeq: 1\r\n\r\n").0);
        assert_eq!(describe.method, MethodToken::Unknown("DESCRIBE".to_owned()));
    }

    #[test]
    fn header_names_and_reserved_fields_are_recognised_in_any_case() {
        let buf = b"OPTIONS * RTSP/1.0\r\ncseq: 7\r\ncontent-LENGTH: 5\r\nCONTENT-type: text/parameters\r\nX:   spaced  \r\n\r\nhello";
        let (message, consumed) = complete(buf);
        assert_eq!(consumed, buf.len());
        let request = as_request(message);
        assert_eq!(request.cseq, 7);
        assert_eq!(request.body, b"hello");
        assert_eq!(request.headers.get("Content-Type"), Some("text/parameters"));
        assert_eq!(request.headers.get("x"), Some("spaced"));
        assert_eq!(request.headers.get("cseq"), None);
    }

    #[test]
    fn mutated_and_truncated_messages_never_panic_or_overrun() {
        // Second oracle: each fixture message survives write, then parse.
        for message in fixture_messages() {
            assert_round_trip(&message);
        }
        const MUTANTS: [u8; 6] = [0x00, 0x0D, 0x0A, 0x20, 0x3A, 0xFF];
        for fixture in fixtures() {
            for n in 0..=fixture.len() {
                assert_sane(&fixture[..n]);
            }
            for i in 0..fixture.len() {
                for byte in MUTANTS {
                    let mut mutant = fixture.clone();
                    if let Some(slot) = mutant.get_mut(i) {
                        *slot = byte;
                    }
                    assert_sane(&mutant);
                }
            }
        }
    }

    /// A panic fails the test by itself. For whatever parses, three checks:
    /// a complete message consumed a non-empty prefix; parsing only that prefix
    /// gives the same message, so nothing past `consumed` was needed; and an
    /// `Incomplete` asks for more bytes than the buffer holds, within MAX_MESSAGE.
    fn assert_sane(buf: &[u8]) {
        match parse(buf) {
            Ok(Parsed::Complete { message, consumed }) => {
                assert!(consumed > 0 && consumed <= buf.len(), "{buf:?}");
                let prefix = &buf[..consumed];
                assert_eq!(
                    parse(prefix),
                    Ok(Parsed::Complete { message, consumed }),
                    "{buf:?}"
                );
            }
            Ok(Parsed::Incomplete { need: Some(need) }) => {
                assert!(buf.len() < need && need <= MAX_MESSAGE, "{buf:?}");
            }
            _ => {}
        }
    }
}
