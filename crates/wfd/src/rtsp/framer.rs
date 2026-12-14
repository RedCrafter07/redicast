//! Turns the bytes of a TCP stream into whole RTSP messages.
//!
//! `parse` reads one message from the front of a buffer, but a socket delivers
//! bytes in pieces of any size. Parsing after every read would rescan the same
//! head again and again: a head trickled in one byte at a time would cost a
//! full parse per byte. `Framer` calls `parse` only when a byte it was given
//! could change the answer.
//!
//! Callers `push` each read, then call `next_message` until it returns `None`.
//! Each call yields at most one message, so pipelined messages come out in
//! order. After a drain the buffer holds one unfinished message, below
//! `MAX_MESSAGE`, plus whatever the next read adds.
//!
//! Any error is final. The framer then clears its buffer and returns the same
//! error from every later call, because nothing says where the next message
//! starts. The connection must be closed.

use super::parse::leading_crlf_pairs;
use super::{MAX_HEAD, MAX_LINE, MAX_MESSAGE, MAX_STRAY_PAIRS, Message, ParseError, Parsed, parse};

/// True for a byte that cannot change how `parse` reads an unfinished line:
/// printable ASCII or a tab. Any other byte (CR, LF, NUL, a high byte) may end
/// a line or be refused, so `push` asks for a parse when it sees one.
fn is_plain_line_byte(b: u8) -> bool {
    b == b'\t' || (0x20..=0x7e).contains(&b)
}

#[derive(Default)]
pub struct Framer {
    /// Bytes received and not yet taken as messages. The front is a message boundary.
    buf: Vec<u8>,
    /// From the last `Incomplete`: the length the buffer must reach before a
    /// parse can finish. `None` while the head is still open.
    need: Option<usize>,
    /// Set when a pushed byte may change the result of the next parse. While it
    /// is clear and `need` is `None`, the head is open and nothing has changed.
    dirty: bool,
    /// Index in `buf` of the last LF. Lets `push` measure the unfinished line
    /// without rescanning the buffer.
    last_lf: Option<usize>,
    /// Stray CRLF pairs dropped since the last whole message. Counted across
    /// pushes, so a peer cannot spread more than `MAX_STRAY_PAIRS` over several
    /// reads.
    stray: usize,
    /// The first error. Every later call returns it.
    failed: Option<ParseError>,
    /// Number of `parse` calls, so tests can check the bound on re-parsing.
    #[cfg(test)]
    parse_calls: usize,
}

impl Framer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends received bytes without parsing them. Errors from the bytes come
    /// out of `next_message`.
    ///
    /// Fails with `BufferFull` if the buffer would hold more than
    /// `2 * MAX_MESSAGE` bytes. The bytes are not appended, and the framer
    /// fails. Callers drain after every push, so this limit is reached only by
    /// a peer that sends more than a message's worth of data without letting
    /// any of it complete.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), ParseError> {
        if let Some(err) = &self.failed {
            return Err(err.clone());
        }
        let Some(&first) = bytes.first() else {
            return Ok(());
        };
        if self.buf.len().saturating_add(bytes.len()) > 2 * MAX_MESSAGE {
            self.fail(ParseError::BufferFull);
            return Err(ParseError::BufferFull);
        }

        let start = self.buf.len();
        // The first byte of a message is the one `parse` checks for `$`.
        let first_of_message = start == 0 && first == b'$';
        // A CR at the end of the buffer is legal only if an LF follows it.
        let closes_cr = self.buf.last() == Some(&b'\r') && first != b'\n';
        self.buf.extend_from_slice(bytes);
        if let Some(offset) = bytes.iter().rposition(|&b| b == b'\n') {
            self.last_lf = Some(start + offset);
        }

        // These are the only pushes that can change the answer of `parse`:
        // - a byte that `parse` checks on an unfinished line (it refuses a NUL
        //   or a bare CR at once, not only at the LF), or a new LF;
        // - a CR whose LF has not arrived yet;
        // - a first byte, for the `$` check;
        // - an unfinished line past `MAX_LINE`, or a head that has reached
        //   `MAX_HEAD`. Both are errors, so this fires at most once per head.
        let odd_byte = bytes.iter().any(|&b| !is_plain_line_byte(b));
        if first_of_message
            || closes_cr
            || odd_byte
            || self.bytes_since_lf() > MAX_LINE
            || self.buf.len() >= MAX_HEAD
        {
            self.dirty = true;
        }
        Ok(())
    }

    /// Returns the next whole message, or `None` if more bytes are needed.
    /// Removes exactly the bytes of the message it returns. Bytes after it stay
    /// buffered for the next call.
    pub fn next_message(&mut self) -> Result<Option<Message>, ParseError> {
        if let Some(err) = &self.failed {
            return Err(err.clone());
        }
        self.skip_stray_crlf()?;
        match self.need {
            // The head gave the length, and nothing can finish before those bytes arrive.
            Some(need) if self.buf.len() < need => return Ok(None),
            Some(_) => {}
            // The head is open and no pushed byte has changed its parse.
            None if !self.dirty => return Ok(None),
            None => {}
        }
        self.dirty = false;
        match self.parse_buffer() {
            Ok(Parsed::Incomplete { need }) => {
                self.need = need;
                Ok(None)
            }
            Ok(Parsed::Complete { message, consumed }) => {
                // `parse` never reports more bytes than it was given. The `min`
                // stops a future change there from panicking on wire input.
                let consumed = consumed.min(self.buf.len());
                self.buf.drain(..consumed);
                self.last_lf = self.last_lf.and_then(|i| i.checked_sub(consumed));
                self.need = None;
                self.stray = 0;
                // Bytes left over start the next message, which may already be
                // complete, so parse them on the next call.
                self.dirty = !self.buf.is_empty();
                Ok(Some(message))
            }
            Err(err) => {
                self.fail(err.clone());
                Err(err)
            }
        }
    }

    /// Drops stray CRLF pairs at the front of the buffer, which is a message
    /// boundary. They are never kept, so they neither grow the buffer nor start
    /// the partial-message clock. A pair past `MAX_STRAY_PAIRS` is an error.
    fn skip_stray_crlf(&mut self) -> Result<(), ParseError> {
        let pairs = leading_crlf_pairs(&self.buf);
        if pairs == 0 {
            return Ok(());
        }
        self.stray = self.stray.saturating_add(pairs);
        if self.stray > MAX_STRAY_PAIRS {
            self.fail(ParseError::BadStartLine);
            return Err(ParseError::BadStartLine);
        }
        let dropped = pairs * 2;
        self.buf.drain(..dropped);
        self.last_lf = self.last_lf.and_then(|i| i.checked_sub(dropped));
        // What is left was not parsed as a message start: it may now be one.
        self.dirty |= !self.buf.is_empty();
        Ok(())
    }

    /// Bytes buffered and not yet returned as messages.
    pub fn buffered(&self) -> usize {
        self.buf.len()
    }

    fn parse_buffer(&mut self) -> Result<Parsed, ParseError> {
        #[cfg(test)]
        {
            self.parse_calls += 1;
        }
        parse(&self.buf)
    }

    /// Bytes after the last LF: the length of the unfinished line, or of the
    /// whole buffer when there is no LF.
    fn bytes_since_lf(&self) -> usize {
        match self.last_lf {
            Some(i) => self.buf.len().saturating_sub(i + 1),
            None => self.buf.len(),
        }
    }

    /// Records the first error and drops the buffered bytes. The connection is
    /// closed after this, so nothing is kept for a resync.
    fn fail(&mut self, err: ParseError) {
        self.buf = Vec::new();
        self.need = None;
        self.dirty = false;
        self.last_lf = None;
        self.stray = 0;
        self.failed = Some(err);
    }
}

#[cfg(test)]
mod tests {
    use super::Framer;
    use crate::rtsp::{
        Headers, MAX_BODY, MAX_HEAD, MAX_HEADERS, MAX_LINE, MAX_MESSAGE, MAX_REASON, MAX_URI,
        Message, Method, MethodToken, ParseError, Parsed, Request, Response, SessionId, Uri, parse,
    };
    use crate::spec::REQUIRE_TOKEN;

    /// M1: the source's OPTIONS request, with no body.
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

    fn fixture_messages() -> Vec<Message> {
        vec![m1(), m3(), m6()]
    }

    /// The three fixtures written back to back, as they arrive on the wire.
    fn three_message_stream() -> Vec<u8> {
        fixture_messages()
            .iter()
            .flat_map(|message| message.write().unwrap())
            .collect()
    }

    /// Wire bytes of each fixture, plus one LF-only message.
    fn wire_fixtures() -> Vec<Vec<u8>> {
        let mut out: Vec<Vec<u8>> = fixture_messages()
            .iter()
            .map(|message| message.write().unwrap())
            .collect();
        out.push(b"options * RTSP/1.0\nCSeq: 1\nContent-Length: 3\n\nabc".to_vec());
        out
    }

    /// The reference: `parse` run on the whole stream, then on what is left
    /// after each message, until it asks for more bytes or fails. Returns the
    /// messages, and the error if one stopped it.
    fn oracle(stream: &[u8]) -> (Vec<Message>, Option<ParseError>) {
        let mut rest = stream;
        let mut messages = Vec::new();
        loop {
            match parse(rest) {
                Ok(Parsed::Complete { message, consumed }) => {
                    messages.push(message);
                    rest = &rest[consumed..];
                }
                Ok(Parsed::Incomplete { .. }) => return (messages, None),
                Err(err) => return (messages, Some(err)),
            }
        }
    }

    /// Takes every message the framer has ready. Stops at the first error.
    fn drain(framer: &mut Framer, out: &mut Vec<Message>) -> Result<(), ParseError> {
        while let Some(message) = framer.next_message()? {
            out.push(message);
        }
        Ok(())
    }

    /// Pushes each chunk and drains after it, as a socket loop does. Returns
    /// the messages and the error that stopped it, if any.
    fn run_framer(chunks: &[&[u8]]) -> (Vec<Message>, Option<ParseError>) {
        let mut framer = Framer::new();
        let mut messages = Vec::new();
        for chunk in chunks {
            if let Err(err) = framer.push(chunk) {
                return (messages, Some(err));
            }
            if let Err(err) = drain(&mut framer, &mut messages) {
                return (messages, Some(err));
            }
            assert!(framer.buffered() <= 2 * MAX_MESSAGE);
        }
        (messages, None)
    }

    /// Pushes every chunk before the first drain, which a caller may also do.
    fn run_framer_batched(chunks: &[&[u8]]) -> (Vec<Message>, Option<ParseError>) {
        let mut framer = Framer::new();
        let mut messages = Vec::new();
        for chunk in chunks {
            if let Err(err) = framer.push(chunk) {
                return (messages, Some(err));
            }
        }
        match drain(&mut framer, &mut messages) {
            Ok(()) => (messages, None),
            Err(err) => (messages, Some(err)),
        }
    }

    /// A fixed pseudo-random sequence, so the mutation test repeats exactly.
    struct Lcg(u64);

    impl Lcg {
        fn step(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }

        /// Splits `stream` into chunks of 1 to 64 bytes.
        fn chunk_sizes<'a>(&mut self, stream: &'a [u8]) -> Vec<&'a [u8]> {
            let mut chunks = Vec::new();
            let mut rest = stream;
            while !rest.is_empty() {
                let size = usize::try_from(self.step() % 64).unwrap_or(0) + 1;
                let (head, tail) = rest.split_at(size.min(rest.len()));
                chunks.push(head);
                rest = tail;
            }
            chunks
        }
    }

    #[test]
    fn three_messages_come_out_whole_at_every_split_point() {
        let stream = three_message_stream();
        let expected = (fixture_messages(), None);
        assert_eq!(oracle(&stream), expected);
        for i in 0..=stream.len() {
            let (head, tail) = stream.split_at(i);
            assert_eq!(run_framer(&[head, tail]), expected, "split at {i}");
            assert_eq!(run_framer_batched(&[head, tail]), expected, "batched {i}");
        }
    }

    #[test]
    fn stray_crlf_pairs_between_messages_come_out_at_every_split_point() {
        // Four pairs before the first message, one between the next two, and
        // a single pair before the third one.
        let fixtures = fixture_messages();
        let mut stream = b"\r\n\r\n\r\n\r\n".to_vec();
        stream.extend(fixtures[0].write().unwrap());
        stream.extend_from_slice(b"\r\n");
        stream.extend(fixtures[1].write().unwrap());
        stream.extend_from_slice(b"\r\n");
        stream.extend(fixtures[2].write().unwrap());
        let expected = (fixture_messages(), None);
        assert_eq!(oracle(&stream), expected);
        for i in 0..=stream.len() {
            let (head, tail) = stream.split_at(i);
            assert_eq!(run_framer(&[head, tail]), expected, "split at {i}");
            assert_eq!(run_framer_batched(&[head, tail]), expected, "batched {i}");
        }
        let one_byte: Vec<&[u8]> = stream.chunks(1).collect();
        assert_eq!(run_framer(&one_byte), expected);
    }

    #[test]
    fn stray_pairs_are_counted_per_message_and_a_fifth_is_an_error() {
        // Four pairs, a message, then four more: the count restarts at the message.
        let stream = [
            b"\r\n\r\n\r\n\r\n".as_slice(),
            &m1().write().unwrap(),
            b"\r\n\r\n\r\n\r\n",
            &m3().write().unwrap(),
        ]
        .concat();
        assert_eq!(oracle(&stream), (vec![m1(), m3()], None));
        assert_eq!(run_framer(&[&stream]), (vec![m1(), m3()], None));

        // Three pairs and then two more in a second read: the fifth is refused.
        let mut framer = Framer::new();
        framer.push(b"\r\n\r\n\r\n").unwrap();
        assert_eq!(framer.next_message(), Ok(None));
        framer.push(b"\r\n\r\n").unwrap();
        assert_eq!(framer.next_message(), Err(ParseError::BadStartLine));
        assert_eq!(framer.buffered(), 0);
        assert_eq!(framer.push(b"x"), Err(ParseError::BadStartLine));
    }

    #[test]
    fn stray_pairs_never_stay_buffered() {
        let mut framer = Framer::new();
        framer.push(b"\r\n\r\n\r").unwrap();
        assert_eq!(framer.next_message(), Ok(None));
        // Only the pending CR is held: it may be the start of a CRLF.
        assert_eq!(framer.buffered(), 1);
        framer.push(b"\n\r\n").unwrap();
        assert_eq!(framer.next_message(), Ok(None));
        assert_eq!(framer.buffered(), 0);
    }

    #[test]
    fn bare_lf_or_cr_between_messages_is_still_refused_once_pushed() {
        let mut framer = Framer::new();
        framer.push(b"\n").unwrap();
        assert_eq!(framer.next_message(), Err(ParseError::BadStartLine));
        let mut framer = Framer::new();
        framer.push(b"\r\r\n").unwrap();
        assert_eq!(framer.next_message(), Err(ParseError::BareCr));
    }

    #[test]
    fn three_messages_come_out_whole_in_fixed_chunk_sizes() {
        let stream = three_message_stream();
        let expected = (fixture_messages(), None);
        for size in [1, 2, 3, 7, 64, stream.len()] {
            let chunks: Vec<&[u8]> = stream.chunks(size).collect();
            assert_eq!(run_framer(&chunks), expected, "chunks of {size}");
            assert_eq!(run_framer_batched(&chunks), expected, "batched {size}");
        }
    }

    #[test]
    fn worst_case_head_trickled_one_byte_at_a_time_stays_under_the_parse_bound() {
        // 32 long headers, a Content-Length line and a full body: a head close to
        // MAX_HEAD and a body of MAX_BODY, pushed one byte per read.
        let mut headers = Headers::new();
        for n in 0..MAX_HEADERS {
            headers.insert(&format!("X-{n}"), &"a".repeat(240)).unwrap();
        }
        let wire = Message::Request(Request {
            method: MethodToken::Known(Method::Options),
            uri: Uri::new("*").unwrap(),
            cseq: 1,
            headers,
            body: vec![b'x'; MAX_BODY],
        })
        .write()
        .unwrap();
        let head_len = wire.len() - MAX_BODY;
        assert!(
            head_len <= MAX_HEAD && head_len + 256 > MAX_HEAD,
            "head is {head_len} bytes"
        );

        // Two parses per head line (one for its CR, one for its LF), over 36
        // lines, plus one when the body is complete. That is well under 200.
        let mut framer = Framer::new();
        let mut got = Vec::new();
        for byte in &wire {
            framer.push(std::slice::from_ref(byte)).unwrap();
            drain(&mut framer, &mut got).unwrap();
        }
        assert_eq!(got.len(), 1);
        assert!(
            framer.parse_calls < 200,
            "{} parse calls for one message",
            framer.parse_calls
        );
    }

    #[test]
    fn head_line_without_lf_costs_no_parse_until_it_passes_max_line() {
        let mut framer = Framer::new();
        for _ in 0..1000 {
            framer.push(b"a").unwrap();
            assert_eq!(framer.next_message(), Ok(None));
        }
        assert_eq!(framer.parse_calls, 0);

        // The 1025th byte makes the unfinished line longer than MAX_LINE.
        for _ in 0..MAX_LINE - 1000 {
            framer.push(b"a").unwrap();
            assert_eq!(framer.next_message(), Ok(None));
        }
        framer.push(b"a").unwrap();
        assert_eq!(framer.next_message(), Err(ParseError::LineTooLong));
        assert_eq!(framer.parse_calls, 1);
    }

    #[test]
    fn body_phase_waits_for_the_declared_length_without_parsing() {
        let head = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nContent-Length: 10\r\n\r\n";
        let mut framer = Framer::new();
        framer.push(head).unwrap();
        framer.push(b"abc").unwrap();
        assert_eq!(framer.next_message(), Ok(None));
        assert_eq!(framer.parse_calls, 1);

        for _ in 0..6 {
            framer.push(b"x").unwrap();
            assert_eq!(framer.next_message(), Ok(None));
        }
        assert_eq!(
            framer.parse_calls, 1,
            "body bytes before the declared length must not parse"
        );

        framer.push(b"x").unwrap();
        let message = framer.next_message().unwrap().unwrap();
        assert_eq!(framer.parse_calls, 2);
        match message {
            Message::Request(request) => assert_eq!(request.body, b"abcxxxxxxx"),
            other => panic!("expected a request, got {other:?}"),
        }
    }

    #[test]
    fn open_head_reaching_max_head_is_refused_at_that_byte() {
        // Eight 1007-byte lines, then a partial line that ends one byte short of MAX_HEAD.
        let mut head = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n".to_vec();
        for n in 0..8 {
            head.extend_from_slice(format!("X-{n}: ").as_bytes());
            head.extend(std::iter::repeat_n(b'a', 1000));
            head.extend_from_slice(b"\r\n");
        }
        head.extend_from_slice(b"X-8: ");
        head.extend(std::iter::repeat_n(b'a', MAX_HEAD - 1 - head.len()));
        assert_eq!(head.len(), MAX_HEAD - 1);

        let mut framer = Framer::new();
        framer.push(&head).unwrap();
        assert_eq!(framer.next_message(), Ok(None));
        // No LF arrives, so only the length of the head can cause this error.
        framer.push(b"a").unwrap();
        assert_eq!(framer.next_message(), Err(ParseError::HeadTooLarge));
    }

    #[test]
    fn error_is_sticky_and_clears_the_buffer() {
        let mut framer = Framer::new();
        framer.push(b"$\x00\x00\x04abcd").unwrap();
        assert_eq!(framer.next_message(), Err(ParseError::Interleaved));
        assert_eq!(framer.buffered(), 0);
        assert_eq!(
            framer.push(b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n"),
            Err(ParseError::Interleaved)
        );
        assert_eq!(framer.next_message(), Err(ParseError::Interleaved));
        assert_eq!(framer.buffered(), 0);
    }

    #[test]
    fn valid_message_then_interleaved_frame_yields_the_message_first() {
        let mut buf = m1().write().unwrap();
        let first_len = buf.len();
        buf.extend_from_slice(b"$\x00\x00\x04abcd");
        let mut framer = Framer::new();
        framer.push(&buf).unwrap();
        assert_eq!(framer.next_message(), Ok(Some(m1())));
        assert_eq!(framer.buffered(), buf.len() - first_len);
        assert_eq!(framer.next_message(), Err(ParseError::Interleaved));
        assert_eq!(framer.buffered(), 0);
    }

    #[test]
    fn push_past_the_cap_is_refused_without_appending() {
        let mut framer = Framer::new();
        let mut flood = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n".to_vec();
        flood.resize(2 * MAX_MESSAGE + 1, b'a');
        assert_eq!(framer.push(&flood), Err(ParseError::BufferFull));
        assert_eq!(framer.buffered(), 0);
        assert_eq!(framer.push(b"x"), Err(ParseError::BufferFull));
        assert_eq!(framer.next_message(), Err(ParseError::BufferFull));
        assert_eq!(framer.buffered(), 0);

        // Exactly the cap is accepted. One more byte is refused.
        let mut framer = Framer::new();
        framer.push(&vec![b'a'; 2 * MAX_MESSAGE]).unwrap();
        assert_eq!(framer.buffered(), 2 * MAX_MESSAGE);
        assert_eq!(framer.push(b"x"), Err(ParseError::BufferFull));
    }

    #[test]
    fn draining_after_each_4k_push_bounds_the_buffer() {
        // Every third message has a MAX_BODY body, so the stream has long waits in it.
        let big = Message::Request(Request {
            method: MethodToken::Known(Method::GetParameter),
            uri: Uri::new("*").unwrap(),
            cseq: 2,
            headers: Headers::new(),
            body: vec![b'x'; MAX_BODY],
        });
        let small = m1();
        let mut expected = Vec::new();
        let mut stream = Vec::new();
        for n in 0..300 {
            let message = if n % 3 == 0 {
                big.clone()
            } else {
                small.clone()
            };
            stream.extend(message.write().unwrap());
            expected.push(message);
        }

        let mut framer = Framer::new();
        let mut got = Vec::new();
        let mut peak = 0;
        for chunk in stream.chunks(4096) {
            framer.push(chunk).unwrap();
            peak = peak.max(framer.buffered());
            drain(&mut framer, &mut got).unwrap();
        }
        assert_eq!(got, expected);
        assert_eq!(framer.buffered(), 0);
        assert!(peak <= MAX_MESSAGE + 4096, "peak {peak} bytes");
    }

    #[test]
    fn empty_push_and_empty_framer_do_no_parse() {
        let mut framer = Framer::new();
        framer.push(b"").unwrap();
        assert_eq!(framer.next_message(), Ok(None));
        assert_eq!(framer.buffered(), 0);
        assert_eq!(framer.parse_calls, 0);

        framer.push(b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n").unwrap();
        assert_eq!(framer.next_message(), Ok(None));
        assert_eq!(framer.parse_calls, 1);
        framer.push(b"").unwrap();
        assert_eq!(framer.next_message(), Ok(None));
        assert_eq!(framer.parse_calls, 1);
    }

    #[test]
    fn messages_at_the_limits_round_trip_one_byte_at_a_time() {
        // 32 headers: one at MAX_LINE, the rest short. Then the longest URI, the
        // longest reason, the largest body and the largest CSeq.
        let mut headers = Headers::new();
        headers.insert("X", &"a".repeat(MAX_LINE - 3)).unwrap();
        for n in 0..MAX_HEADERS - 1 {
            headers.insert(&format!("X-{n}"), "v").unwrap();
        }
        let messages = [
            Message::Request(Request {
                method: MethodToken::Known(Method::Options),
                uri: Uri::new("*").unwrap(),
                cseq: 1,
                headers: headers.clone(),
                body: Vec::new(),
            }),
            Message::Request(Request {
                method: MethodToken::Known(Method::GetParameter),
                uri: Uri::new(&"a".repeat(MAX_URI)).unwrap(),
                cseq: 2,
                headers: headers.clone(),
                body: vec![b'x'; MAX_BODY],
            }),
            Message::Response(Response {
                status: 200,
                reason: "r".repeat(MAX_REASON),
                cseq: u32::MAX,
                headers,
                body: b"hello".to_vec(),
            }),
        ];
        for message in messages {
            let wire = message.write().unwrap();
            let chunks: Vec<&[u8]> = wire.chunks(1).collect();
            assert_eq!(run_framer(&chunks), (vec![message], None));
        }
    }

    #[test]
    fn nul_in_an_unfinished_line_is_refused_when_pushed() {
        // `parse` refuses the NUL at once, so the framer must not wait for the LF.
        let mut framer = Framer::new();
        framer
            .push(b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nX: a\x00")
            .unwrap();
        assert_eq!(framer.next_message(), Err(ParseError::NonAscii));
    }

    #[test]
    fn bare_cr_split_across_two_pushes_is_refused() {
        // The CR may start a CRLF, so it is held until the next byte arrives.
        let mut framer = Framer::new();
        framer
            .push(b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nX: a\r")
            .unwrap();
        assert_eq!(framer.next_message(), Ok(None));
        framer.push(b"b\r\n\r\n").unwrap();
        assert_eq!(framer.next_message(), Err(ParseError::BareCr));
    }

    #[test]
    fn unfinished_line_after_a_pipelined_message_is_measured_from_its_own_start() {
        // The LF that ended the first message lies before the second message's
        // line. The line must be counted from the start of the second message.
        let mut framer = Framer::new();
        framer.push(&m1().write().unwrap()).unwrap();
        framer.push(&[b'a'; 100]).unwrap();
        assert_eq!(framer.next_message(), Ok(Some(m1())));
        assert_eq!(framer.next_message(), Ok(None));

        // The unfinished line is now MAX_LINE bytes: still allowed.
        framer.push(&vec![b'a'; MAX_LINE - 100]).unwrap();
        assert_eq!(framer.next_message(), Ok(None));
        framer.push(b"a").unwrap();
        assert_eq!(framer.next_message(), Err(ParseError::LineTooLong));
    }

    /// Every fixture with each byte flipped to a value that matters on the
    /// wire. The framer, fed in random-sized chunks, must give what `parse`
    /// gives on the whole stream: the same messages, then the same error.
    #[test]
    fn single_byte_mutations_match_parse_and_stay_bounded() {
        const FLIPS: [u8; 5] = [0x00, 0x0D, 0x0A, 0x24, 0xFF];
        let mut lcg = Lcg(0x5eed_0004);
        for fixture in wire_fixtures() {
            for i in 0..fixture.len() {
                for flip in FLIPS {
                    let mut mutant = fixture.clone();
                    if let Some(slot) = mutant.get_mut(i) {
                        *slot = flip;
                    }
                    let expected = oracle(&mutant);
                    let chunks = lcg.chunk_sizes(&mutant);
                    assert_eq!(
                        run_framer(&chunks),
                        expected,
                        "flip {flip:#04x} at {i} of {fixture:?}"
                    );
                }
            }
        }
    }
}
