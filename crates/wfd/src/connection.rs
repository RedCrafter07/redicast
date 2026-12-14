//! Bytes in, bytes out: joins the framer to the sink for one TCP connection.
//!
//! The socket delivers bytes in pieces of any size. `Connection` pushes each
//! piece into the `Framer`, feeds every whole message to the `Sink`, and turns
//! the sink's outputs into bytes. A framing error or a message that cannot be
//! written closes the session through the sink, so `Stop` and `Closed` still
//! come out once. Time is passed in, as in `session`.

use std::time::{Duration, Instant};

use crate::rtsp::Framer;
use crate::session::{CloseReason, Input, MediaEvent, Output, Sink, SinkConfig, State, after};

/// How long an unfinished message may wait for its remaining bytes. The spec
/// gives no bound. This is our own limit, so a silent peer cannot hold a
/// connection (and its buffer) open forever.
pub const PARTIAL_MESSAGE_TIMEOUT: Duration = Duration::from_secs(10);

/// What the driver does with one step of the connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnOutput {
    /// Bytes to write to the socket, one whole message each.
    Send(Vec<u8>),
    /// A media-side event, as in `session::MediaEvent`.
    Media(MediaEvent),
    /// The session is over. Always the last output of a call.
    Closed(CloseReason),
}

/// One RTSP connection from a source: framer, sink and the partial-message clock.
pub struct Connection {
    framer: Framer,
    sink: Sink,
    /// When the unfinished message at the front of the buffer started waiting.
    partial_since: Option<Instant>,
}

impl Connection {
    pub fn new(cfg: SinkConfig, now: Instant) -> Self {
        Self {
            framer: Framer::new(),
            sink: Sink::new(cfg, now),
            partial_since: None,
        }
    }

    pub fn state(&self) -> State {
        self.sink.state()
    }

    /// Takes bytes from the socket. Every whole message they complete is handed
    /// to the sink, in order, and the rest waits for more bytes.
    ///
    /// The framer holds at most `2 * MAX_MESSAGE` (48 KiB) of bytes. A call that
    /// would take it past that closes the connection with `ProtocolError`. After
    /// a call the held bytes are below `MAX_MESSAGE`, so a driver that reads at
    /// most `MAX_MESSAGE` (24 KiB) at a time never hits the limit.
    pub fn on_bytes(&mut self, bytes: &[u8], now: Instant) -> Vec<ConnOutput> {
        let mut out = Vec::new();
        if self.sink.state() == State::Closed {
            return out;
        }
        if self.partial_expired(now) || self.framer.push(bytes).is_err() {
            self.fail(&mut out);
            return out;
        }
        let mut completed = false;
        loop {
            match self.framer.next_message() {
                Ok(Some(message)) => {
                    completed = true;
                    let outputs = self.sink.handle(Input::Message(message), now);
                    if self.emit(outputs, &mut out) {
                        return out;
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    self.fail(&mut out);
                    return out;
                }
            }
        }
        self.track_partial(completed, now);
        out
    }

    /// The driver's timer fired.
    pub fn tick(&mut self, now: Instant) -> Vec<ConnOutput> {
        self.feed(Input::Tick, now)
    }

    /// The local side asks to end the session.
    pub fn close(&mut self, now: Instant) -> Vec<ConnOutput> {
        self.feed(Input::Close, now)
    }

    /// Asks the source for an IDR frame, if one may be asked for now.
    pub fn request_idr(&mut self, now: Instant) -> Vec<ConnOutput> {
        self.feed(Input::RequestIdr, now)
    }

    /// The TCP connection ended. Nothing is written.
    pub fn transport_closed(&mut self, now: Instant) -> Vec<ConnOutput> {
        self.feed(Input::TransportClosed, now)
    }

    /// The earliest instant at which `tick` must be called, or `None`. Nothing is
    /// pending once the session is closed, so a driver does not spin on a stale one.
    pub fn next_deadline(&self) -> Option<Instant> {
        if self.sink.state() == State::Closed {
            return None;
        }
        let partial = self
            .partial_since
            .map(|since| after(since, PARTIAL_MESSAGE_TIMEOUT));
        [self.sink.next_deadline(), partial]
            .into_iter()
            .flatten()
            .min()
    }

    /// Runs one non-byte input through the sink. A stale partial message closes
    /// first, as it would on the next byte.
    fn feed(&mut self, input: Input, now: Instant) -> Vec<ConnOutput> {
        let mut out = Vec::new();
        if self.partial_expired(now) {
            self.fail(&mut out);
            return out;
        }
        let outputs = self.sink.handle(input, now);
        self.emit(outputs, &mut out);
        out
    }

    fn partial_expired(&self, now: Instant) -> bool {
        self.partial_since
            .is_some_and(|since| now >= after(since, PARTIAL_MESSAGE_TIMEOUT))
    }

    /// Starts the partial-message clock when bytes are left over, and stops it
    /// when none are. A message that completed in this call restarts it, since
    /// what is left arrived with the newest bytes.
    fn track_partial(&mut self, completed: bool, now: Instant) {
        if self.framer.buffered() == 0 {
            self.partial_since = None;
        } else if completed || self.partial_since.is_none() {
            self.partial_since = Some(now);
        }
    }

    /// Closes with a protocol error, through the sink so that `Stop` still comes
    /// out if the media was prepared.
    fn fail(&mut self, out: &mut Vec<ConnOutput>) {
        self.partial_since = None;
        for output in self.sink.abort(CloseReason::ProtocolError) {
            match output {
                Output::Media(event) => out.push(ConnOutput::Media(event)),
                Output::Closed(reason) => out.push(ConnOutput::Closed(reason)),
                // `abort` only closes, so it never asks for a write.
                Output::Send(_) => {}
            }
        }
    }

    /// Converts the sink's outputs to bytes and events. Returns true once the
    /// session is closed, and nothing after that is looked at.
    fn emit(&mut self, outputs: Vec<Output>, out: &mut Vec<ConnOutput>) -> bool {
        for output in outputs {
            match output {
                Output::Send(message) => match message.write() {
                    Ok(bytes) => out.push(ConnOutput::Send(bytes)),
                    Err(_) => {
                        // The sink builds only writable messages. If one is not, the
                        // session ends as a protocol error and nothing more is sent.
                        self.fail(out);
                        return true;
                    }
                },
                Output::Media(event) => out.push(ConnOutput::Media(event)),
                Output::Closed(reason) => {
                    self.partial_since = None;
                    out.push(ConnOutput::Closed(reason));
                    return true;
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtsp::{Headers, Message, Method, MethodToken, Request, Uri};
    use crate::session::tests::{
        M4_720P60, M4_1080P60, Trace, at, cfg, keep_alive, m1, m3, m4, m6_ok, ok, request,
        response, trigger,
    };

    /// The source's side of the handshake up to Playing, as raw bytes.
    fn handshake_wire() -> Vec<u8> {
        [
            m1(),
            ok(1),
            m3(),
            m4(3, M4_1080P60),
            trigger(4, "SETUP"),
            m6_ok(2),
            ok(3),
        ]
        .iter()
        .flat_map(|message| message.write().unwrap())
        .collect()
    }

    fn conn() -> Connection {
        Connection::new(cfg(), at(0))
    }

    /// Checks the invariants over one call's outputs, as the session tests do.
    fn observe(trace: &mut Trace, outs: &[ConnOutput]) {
        for (i, out) in outs.iter().enumerate() {
            match out {
                ConnOutput::Send(_) => {}
                ConnOutput::Media(event) => trace.media(event),
                ConnOutput::Closed(_) => {
                    trace.closes += 1;
                    assert_eq!(trace.closes, 1, "Closed emitted twice");
                    assert_eq!(i + 1, outs.len(), "Closed must be the last output");
                    assert_eq!(trace.stops, trace.prepares, "Stop must match Prepare");
                }
            }
        }
    }

    fn sent_text(outs: &[ConnOutput]) -> Vec<String> {
        outs.iter()
            .filter_map(|out| match out {
                ConnOutput::Send(bytes) => Some(String::from_utf8(bytes.clone()).unwrap()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn whole_handshake_in_one_push_reaches_playing_and_answers_every_message() {
        let mut c = conn();
        let outs = c.on_bytes(&handshake_wire(), at(1));
        assert_eq!(c.state(), State::Playing);
        let sends = sent_text(&outs);
        // M1 reply, M2, M3 reply, M4 reply, SETUP reply, M6, M7.
        assert_eq!(sends.len(), 7);
        assert!(sends[0].starts_with("RTSP/1.0 200 OK\r\nCSeq: 1\r\nPublic:"));
        assert!(sends[1].starts_with("OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n"));
        assert!(sends[2].starts_with("RTSP/1.0 200 OK\r\nCSeq: 2\r\nContent-Type"));
        assert!(sends[3].starts_with("RTSP/1.0 200 OK\r\nCSeq: 3\r\n\r\n"));
        assert!(sends[4].starts_with("RTSP/1.0 200 OK\r\nCSeq: 4\r\n\r\n"));
        assert!(sends[5].starts_with("SETUP rtsp://"));
        assert!(sends[6].starts_with("PLAY rtsp://"));
        let media: Vec<&MediaEvent> = outs
            .iter()
            .filter_map(|out| match out {
                ConnOutput::Media(event) => Some(event),
                _ => None,
            })
            .collect();
        assert_eq!(media.len(), 2);
        assert!(matches!(media[0], MediaEvent::Prepare(_)));
        assert_eq!(media[1], &MediaEvent::Start);
    }

    #[test]
    fn split_at_every_byte_gives_the_same_outputs_as_one_push() {
        let wire = handshake_wire();
        let reference = conn().on_bytes(&wire, at(1));
        for split in 0..=wire.len() {
            let (head, tail) = wire.split_at(split);
            let mut c = conn();
            let mut outs = c.on_bytes(head, at(1));
            outs.extend(c.on_bytes(tail, at(1)));
            assert_eq!(outs, reference, "split at {split}");
        }
    }

    #[test]
    fn one_byte_at_a_time_gives_the_same_outputs_as_one_push() {
        let wire = handshake_wire();
        let reference = conn().on_bytes(&wire, at(1));
        let mut c = conn();
        let mut outs = Vec::new();
        for byte in &wire {
            outs.extend(c.on_bytes(std::slice::from_ref(byte), at(1)));
        }
        assert_eq!(outs, reference);
    }

    #[test]
    fn framing_error_while_playing_stops_the_media_and_closes() {
        let mut c = conn();
        c.on_bytes(&handshake_wire(), at(1));
        let outs = c.on_bytes(b"$\x00\x00\x04abcd", at(2));
        assert_eq!(
            outs,
            [
                ConnOutput::Media(MediaEvent::Stop),
                ConnOutput::Closed(CloseReason::ProtocolError),
            ]
        );
        assert_eq!(c.state(), State::Closed);
    }

    #[test]
    fn garbage_before_m1_closes_with_protocol_error() {
        let mut c = conn();
        let outs = c.on_bytes(b"\x00\x01garbage\r\n\r\n", at(1));
        assert_eq!(outs, [ConnOutput::Closed(CloseReason::ProtocolError)]);
    }

    #[test]
    fn stray_crlf_pairs_do_not_extend_the_m1_deadline_or_start_the_partial_clock() {
        let mut c = conn();
        assert!(c.on_bytes(b"\r\n\r\n", at(1_000)).is_empty());
        // Still the M1 deadline at 10 s, and no partial-message clock behind it.
        assert_eq!(c.next_deadline(), Some(at(10_000)));
        assert_eq!(c.state(), State::AwaitM1);
    }

    #[test]
    fn stray_crlf_pairs_after_the_handshake_start_no_partial_clock() {
        let mut c = conn();
        c.on_bytes(&handshake_wire(), at(1));
        let before = c.next_deadline();
        assert!(c.on_bytes(b"\r\n\r\n", at(1_000)).is_empty());
        // A partial clock would be due at 11 s, before the keep-alive deadline.
        assert_eq!(c.next_deadline(), before);
        assert!(c.tick(at(11_000)).is_empty());
        assert_eq!(c.state(), State::Playing);
    }

    #[test]
    fn one_read_over_48_kib_closes_the_connection() {
        let mut c = conn();
        let read = vec![b' '; 2 * crate::rtsp::MAX_MESSAGE + 1];
        assert_eq!(
            c.on_bytes(&read, at(1)),
            [ConnOutput::Closed(CloseReason::ProtocolError)]
        );
        assert_eq!(c.state(), State::Closed);
        assert_eq!(c.next_deadline(), None);
    }

    #[test]
    fn partial_message_is_closed_after_ten_seconds_and_stops_the_media() {
        let mut c = conn();
        c.on_bytes(&handshake_wire(), at(1));
        // Half a keep-alive arrives at 1000 ms and the rest never does.
        assert!(c.on_bytes(b"GET_PARAMETER rtsp", at(1_000)).is_empty());
        // The partial clock is due at 11000 ms. The keep-alive deadline is later.
        assert_eq!(c.next_deadline(), Some(at(11_000)));
        assert!(c.tick(at(10_999)).is_empty());
        assert_eq!(
            c.tick(at(11_000)),
            [
                ConnOutput::Media(MediaEvent::Stop),
                ConnOutput::Closed(CloseReason::ProtocolError),
            ]
        );
    }

    #[test]
    fn completed_partial_message_stops_the_partial_clock() {
        let mut c = conn();
        c.on_bytes(&handshake_wire(), at(1));
        assert!(c.on_bytes(b"GET_PARAMETER rtsp", at(1_000)).is_empty());
        let outs = c.on_bytes(
            b"://localhost/wfd1.0 RTSP/1.0\r\nCSeq: 9\r\n\r\n",
            at(5_000),
        );
        assert_eq!(
            outs,
            [ConnOutput::Send(
                b"RTSP/1.0 200 OK\r\nCSeq: 9\r\n\r\n".to_vec()
            )]
        );
        // No partial message is left, so only the keep-alive deadline (5000 ms + 35 s) is pending.
        assert_eq!(c.next_deadline(), Some(at(5_000 + 35_000)));
        assert!(c.tick(at(11_000)).is_empty());
    }

    #[test]
    fn silent_connection_is_closed_at_the_m1_deadline() {
        let mut c = conn();
        assert_eq!(c.next_deadline(), Some(at(10_000)));
        assert_eq!(
            c.tick(at(10_000)),
            [ConnOutput::Closed(CloseReason::Timeout)]
        );
    }

    #[test]
    fn transport_closed_while_playing_stops_once() {
        let mut c = conn();
        c.on_bytes(&handshake_wire(), at(1));
        assert_eq!(
            c.transport_closed(at(2)),
            [
                ConnOutput::Media(MediaEvent::Stop),
                ConnOutput::Closed(CloseReason::TransportClosed),
            ]
        );
    }

    #[test]
    fn unwritable_message_closes_with_protocol_error_and_no_panic() {
        // The sink only builds writable messages. If one is not, the connection
        // must close, not panic. This feeds one straight to `emit`.
        let unwritable = Output::Send(Message::Request(Request {
            method: MethodToken::Unknown("A B".to_owned()),
            uri: Uri::new("*").unwrap(),
            cseq: 1,
            headers: Headers::new(),
            body: Vec::new(),
        }));

        let mut c = conn();
        let mut out = Vec::new();
        assert!(c.emit(vec![unwritable.clone()], &mut out));
        assert_eq!(out, [ConnOutput::Closed(CloseReason::ProtocolError)]);
        assert_eq!(c.state(), State::Closed);

        // While playing, the media is stopped as well.
        let mut c = conn();
        c.on_bytes(&handshake_wire(), at(1));
        let mut out = Vec::new();
        assert!(c.emit(vec![unwritable], &mut out));
        assert_eq!(
            out,
            [
                ConnOutput::Media(MediaEvent::Stop),
                ConnOutput::Closed(CloseReason::ProtocolError),
            ]
        );
    }

    #[test]
    fn closed_connection_ignores_all_input() {
        let mut c = conn();
        assert_eq!(
            c.close(at(1)),
            [ConnOutput::Closed(CloseReason::LocalClose)]
        );
        assert!(c.on_bytes(&handshake_wire(), at(2)).is_empty());
        assert!(c.tick(at(3)).is_empty());
        assert!(c.request_idr(at(4)).is_empty());
        assert!(c.close(at(5)).is_empty());
        assert!(c.transport_closed(at(6)).is_empty());
        assert_eq!(c.next_deadline(), None);
    }

    #[test]
    fn closing_with_a_partial_message_pending_leaves_no_deadline() {
        // Mutation target: a partial clock that survives the close keeps a deadline
        // set, and the driver would spin on it.
        let mut c = conn();
        c.on_bytes(&handshake_wire(), at(1));
        assert!(c.on_bytes(b"GET_PARAMETER rtsp", at(1_000)).is_empty());
        assert_eq!(
            c.transport_closed(at(2_000)),
            [
                ConnOutput::Media(MediaEvent::Stop),
                ConnOutput::Closed(CloseReason::TransportClosed),
            ]
        );
        assert_eq!(c.next_deadline(), None);
    }

    #[test]
    fn partial_clock_restarts_when_a_message_completes_with_bytes_left_over() {
        // Mutation target: without the restart, the leftover bytes are due 10 s after
        // the first byte (11000 ms), not after the message completed (15000 ms).
        let mut c = conn();
        c.on_bytes(&handshake_wire(), at(1));
        assert!(c.on_bytes(b"GET_PARAMETER rtsp", at(1_000)).is_empty());
        // A whole keep-alive completes at 5000 ms, and the start of another is left over.
        let outs = c.on_bytes(
            b"://localhost/wfd1.0 RTSP/1.0\r\nCSeq: 9\r\n\r\nGET_PARAMETER rt",
            at(5_000),
        );
        assert_eq!(sent_text(&outs).len(), 1);
        assert_eq!(c.next_deadline(), Some(at(15_000)));
        assert!(c.tick(at(11_000)).is_empty());
        assert_eq!(
            c.tick(at(15_000)),
            [
                ConnOutput::Media(MediaEvent::Stop),
                ConnOutput::Closed(CloseReason::ProtocolError),
            ]
        );
    }

    #[test]
    fn expired_partial_message_is_refused_even_when_its_last_bytes_arrive() {
        // Mutation target: skipping the expiry check in `on_bytes` answers the late
        // keep-alive instead of closing.
        let mut c = conn();
        c.on_bytes(&handshake_wire(), at(1));
        assert!(c.on_bytes(b"GET_PARAMETER rtsp", at(1_000)).is_empty());
        assert_eq!(
            c.on_bytes(
                b"://localhost/wfd1.0 RTSP/1.0\r\nCSeq: 9\r\n\r\n",
                at(11_000)
            ),
            [
                ConnOutput::Media(MediaEvent::Stop),
                ConnOutput::Closed(CloseReason::ProtocolError),
            ]
        );
        assert_eq!(c.state(), State::Closed);
    }

    /// A small LCG, so the random sequences repeat exactly and need no dependency.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        fn index(&mut self, len: usize) -> usize {
            usize::try_from(self.below(u64::try_from(len).unwrap())).unwrap()
        }
    }

    /// Wire bytes of one message the source might send, valid or not.
    fn random_wire(rng: &mut Lcg) -> Vec<u8> {
        let cseq = u32::try_from(rng.below(8)).unwrap() + 1;
        let message = match rng.below(17) {
            0 => m1(),
            1 => m3(),
            2 => m4(3, M4_1080P60),
            3 => m4(cseq, M4_720P60),
            4 => m4(cseq, "wfd_bad 1\r\n"),
            5 => trigger(
                cseq,
                ["SETUP", "PLAY", "PAUSE", "TEARDOWN", "FOO"][rng.index(5)],
            ),
            6 => ok(cseq),
            7 => response(454, cseq, &[]),
            8 => m6_ok(cseq),
            9 => response(200, cseq, &[("Session", "12345678;timeout=5")]),
            10 => keep_alive(cseq),
            11 => request(Method::Setup, "rtsp://localhost/wfd1.0", cseq, &[], ""),
            12 => request(Method::Teardown, "rtsp://localhost/wfd1.0", cseq, &[], ""),
            13 => request(Method::Options, "*", cseq, &[], ""),
            14 => Message::Request(Request {
                method: MethodToken::Unknown("DESCRIBE".to_owned()),
                uri: Uri::new("rtsp://localhost/wfd1.0").unwrap(),
                cseq,
                headers: Headers::new(),
                body: Vec::new(),
            }),
            15 => trigger(4, "SETUP"),
            _ => trigger(cseq, "PAUSE"),
        };
        message.write().unwrap()
    }

    fn garbage(rng: &mut Lcg) -> Vec<u8> {
        const POOL: &[u8] = b"\r\n\0$:  ;=-.ABCabc09\x7f\xff";
        let len = rng.index(24) + 1;
        (0..len).map(|_| POOL[rng.index(POOL.len())]).collect()
    }

    /// Up to three pieces: whole messages, truncated ones, corrupted ones, garbage.
    fn random_bytes(rng: &mut Lcg) -> Vec<u8> {
        let mut bytes = Vec::new();
        for _ in 0..=rng.below(3) {
            match rng.below(6) {
                0 => bytes.extend(garbage(rng)),
                1 => {
                    let wire = random_wire(rng);
                    let cut = rng.index(wire.len() + 1);
                    bytes.extend_from_slice(&wire[..cut]);
                }
                2 => {
                    let mut wire = random_wire(rng);
                    if !wire.is_empty() {
                        let i = rng.index(wire.len());
                        wire[i] = u8::try_from(rng.below(256)).unwrap();
                    }
                    bytes.extend(wire);
                }
                _ => bytes.extend(random_wire(rng)),
            }
        }
        bytes
    }

    /// Cuts `bytes` into pieces of 1 to 40 bytes, as a socket might deliver them.
    fn split_random<'a>(rng: &mut Lcg, bytes: &'a [u8]) -> Vec<&'a [u8]> {
        let mut parts = Vec::new();
        let mut rest = bytes;
        while !rest.is_empty() {
            let size = rng.index(40) + 1;
            let (head, tail) = rest.split_at(size.min(rest.len()));
            parts.push(head);
            rest = tail;
        }
        parts
    }

    /// Thousands of seeded sequences of bytes, ticks, IDR requests, closes and
    /// time jumps. A third start with a full handshake, so the streaming states
    /// get exercised. Every sequence must keep the invariants, never panic, and
    /// once closed produce nothing.
    #[test]
    fn random_sequences_keep_the_invariants_and_never_panic() {
        let mut reached_playing = 0u32;
        for seed in 1..=1_500u64 {
            let mut rng = Lcg(seed);
            let mut trace = Trace::default();
            let mut c = conn();
            if rng.below(3) == 0 {
                let outs = c.on_bytes(&handshake_wire(), at(0));
                observe(&mut trace, &outs);
            }
            let mut now_ms = 0u64;
            for _ in 0..120 {
                // Usually a short step, now and then past every timer.
                now_ms += if rng.below(5) == 0 {
                    rng.below(40_000)
                } else {
                    rng.below(300)
                };
                let now = at(now_ms);
                let outs = match rng.below(10) {
                    0..=4 => {
                        let bytes = random_bytes(&mut rng);
                        let mut all = Vec::new();
                        for piece in split_random(&mut rng, &bytes) {
                            all.extend(c.on_bytes(piece, now));
                        }
                        all
                    }
                    5 | 9 => c.tick(now),
                    6 => c.request_idr(now),
                    7 => {
                        if rng.below(3) == 0 {
                            c.close(now)
                        } else {
                            c.tick(now)
                        }
                    }
                    _ => {
                        if rng.below(4) == 0 {
                            c.transport_closed(now)
                        } else {
                            c.request_idr(now)
                        }
                    }
                };
                observe(&mut trace, &outs);
                let _ = c.next_deadline();
                if trace.closes > 0 {
                    assert_eq!(c.state(), State::Closed, "seed {seed}");
                    assert_eq!(c.next_deadline(), None, "seed {seed}");
                    assert!(c.partial_since.is_none(), "seed {seed}");
                    assert!(c.tick(now).is_empty(), "seed {seed}");
                    assert!(c.on_bytes(&handshake_wire(), now).is_empty(), "seed {seed}");
                    break;
                }
            }
            if trace.prepares > 0 {
                reached_playing += 1;
            }
        }
        assert!(
            reached_playing >= 100,
            "only {reached_playing} sequences reached streaming"
        );
    }
}
