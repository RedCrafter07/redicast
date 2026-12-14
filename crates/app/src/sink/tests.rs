//! Driver tests. A fake source runs on loopback and speaks RTSP as Windows does
//! (M1 to M7, IDR requests, TEARDOWN). The pipeline is a fake that logs its
//! lifecycle calls, so the tests check the order of calls, not the video.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use redicast_wfd::negotiate::Capabilities;
use redicast_wfd::session::CloseReason;

use super::media::Media;
use super::transcript::Transcript;
use super::{Config, SessionEnd, run_session, serve};

type Log = Arc<Mutex<Vec<&'static str>>>;

/// A pipeline that logs its lifecycle calls. `fail` makes the next poll report
/// one error, then clears it.
struct FakeMedia {
    log: Log,
    fail: Arc<AtomicBool>,
}

impl Media for FakeMedia {
    fn start(&mut self) -> anyhow::Result<()> {
        self.log.lock().unwrap().push("start");
        Ok(())
    }

    fn pause(&mut self) -> anyhow::Result<()> {
        self.log.lock().unwrap().push("pause");
        Ok(())
    }

    fn stop(&mut self) -> anyhow::Result<()> {
        self.log.lock().unwrap().push("stop");
        Ok(())
    }

    fn poll_error(&self) -> Option<String> {
        self.fail
            .swap(false, Ordering::SeqCst)
            .then(|| "fake pipeline failure".to_owned())
    }

    fn frames_rendered(&self) -> u64 {
        0
    }

    fn packets_lost(&self) -> u64 {
        0
    }
}

/// A factory that logs "build" for each pipeline it makes.
fn factory(log: Log, fail: Arc<AtomicBool>) -> impl FnMut() -> anyhow::Result<FakeMedia> {
    move || {
        log.lock().unwrap().push("build");
        Ok(FakeMedia {
            log: log.clone(),
            fail: fail.clone(),
        })
    }
}

fn test_config(source: SocketAddr) -> Config {
    Config {
        source,
        rtp_port: NonZeroU16::new(1028).unwrap(),
        capabilities: Capabilities::pi_zero(),
    }
}

/// Shared bytes, so a test can read the transcript after the session.
#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// One whole message as the sink wrote it.
struct Msg {
    start: String,
    cseq: u32,
    body: String,
}

impl Msg {
    fn is_idr(&self) -> bool {
        self.start.starts_with("SET_PARAMETER ") && self.body.contains("wfd_idr_request")
    }
}

/// The source's end of the TCP connection.
struct Wire {
    stream: TcpStream,
    pending: Vec<u8>,
}

impl Wire {
    fn new(stream: TcpStream) -> Self {
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        Self {
            stream,
            pending: Vec::new(),
        }
    }

    fn send(&mut self, text: &str) {
        self.stream.write_all(text.as_bytes()).unwrap();
    }

    /// The next whole message from the sink.
    fn read(&mut self) -> Msg {
        loop {
            if let Some(msg) = take_message(&mut self.pending) {
                return msg;
            }
            let mut chunk = [0u8; 2048];
            let n = self.stream.read(&mut chunk).unwrap();
            assert!(n > 0, "the sink closed the connection");
            self.pending.extend_from_slice(&chunk[..n]);
        }
    }

    /// The sink's next reply. Its IDR requests are answered on the way.
    fn response(&mut self) -> Msg {
        loop {
            let msg = self.read();
            if msg.start.starts_with("RTSP/1.0 ") {
                return msg;
            }
            assert!(msg.is_idr(), "expected a reply, got {}", msg.start);
            self.send(&reply(msg.cseq));
        }
    }

    /// The sink's next request with this method. Its IDR requests are answered
    /// on the way.
    fn request(&mut self, method: &str) -> Msg {
        loop {
            let msg = self.read();
            if msg.start.starts_with(&format!("{method} ")) {
                return msg;
            }
            assert!(msg.is_idr(), "expected {method}, got {}", msg.start);
            self.send(&reply(msg.cseq));
        }
    }

    /// The next message must be an IDR request. Answers it.
    fn idr(&mut self) {
        let msg = self.read();
        assert!(msg.is_idr(), "expected the IDR request, got {}", msg.start);
        self.send(&reply(msg.cseq));
    }
}

/// Splits one whole message off the front of `pending`, if it has arrived.
fn take_message(pending: &mut Vec<u8>) -> Option<Msg> {
    let head_end = pending.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8(pending[..head_end].to_vec()).unwrap();
    let body_len: usize = header(&head, "Content-Length").parse().unwrap_or(0);
    let total = head_end + 4 + body_len;
    if pending.len() < total {
        return None;
    }
    let body = String::from_utf8_lossy(&pending[head_end + 4..total]).into_owned();
    pending.drain(..total);
    Some(Msg {
        start: head.lines().next().unwrap().to_owned(),
        cseq: header(&head, "CSeq").parse().unwrap(),
        body,
    })
}

/// The value of a header in a message head, or "" when it is absent.
fn header<'a>(head: &'a str, name: &str) -> &'a str {
    head.lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
        .unwrap_or("")
}

fn reply(cseq: u32) -> String {
    format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n\r\n")
}

/// A source request with a text body, as Windows sends SET_PARAMETER and
/// GET_PARAMETER.
fn source_request(method: &str, cseq: u32, body: &str) -> String {
    format!(
        "{method} rtsp://localhost/wfd1.0 RTSP/1.0\r\nCSeq: {cseq}\r\n\
         Content-Type: text/parameters\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// A Windows 1080p30 M4 with our RTP port, as the `negotiate` tests have it.
const M4_1080P30: &str = "wfd_video_formats: 00 00 02 10 00000080 00000000 00000000 00 0000 0000 00 none none\r\n\
wfd_audio_codecs: LPCM 00000002 00\r\n\
wfd_presentation_URL: rtsp://192.168.173.1/wfd1.0/streamid=0 none\r\n\
wfd_client_rtp_ports: RTP/AVP/UDP;unicast 1028 0 mode=play\r\n";

/// A video-only 720p60 M4, sent while playing: a reconfiguration.
const M4_720P60: &str =
    "wfd_video_formats: 00 00 02 10 00000040 00000000 00000000 00 0000 0000 00 none none\r\n";

fn ok_reply(wire: &mut Wire, cseq: u32) {
    let msg = wire.response();
    assert_eq!((msg.start.as_str(), msg.cseq), ("RTSP/1.0 200 OK", cseq));
}

/// The source's side of M1 to M7, as Windows plays it. Leaves the session
/// Playing, with the IDR request still to come.
fn handshake(wire: &mut Wire) {
    wire.send("OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\n\r\n");
    ok_reply(wire, 1);
    let m2 = wire.request("OPTIONS");
    wire.send(&reply(m2.cseq));

    wire.send(&source_request(
        "GET_PARAMETER",
        2,
        "wfd_video_formats\r\nwfd_client_rtp_ports\r\n",
    ));
    let m3 = wire.response();
    assert!(m3.start.starts_with("RTSP/1.0 200"), "{}", m3.start);
    assert!(m3.body.contains("wfd_video_formats:"));

    wire.send(&source_request("SET_PARAMETER", 3, M4_1080P30));
    ok_reply(wire, 3);

    wire.send(&source_request(
        "SET_PARAMETER",
        4,
        "wfd_trigger_method: SETUP\r\n",
    ));
    ok_reply(wire, 4);
    let m6 = wire.request("SETUP");
    wire.send(&format!(
        "RTSP/1.0 200 OK\r\nCSeq: {}\r\nSession: 12345678;timeout=30\r\n\
         Transport: RTP/AVP/UDP;unicast;client_port=19000\r\n\r\n",
        m6.cseq
    ));

    let m7 = wire.request("PLAY");
    wire.send(&reply(m7.cseq));
}

/// The source ends the session with TEARDOWN, which needs no Session header.
fn source_teardown(wire: &mut Wire, cseq: u32) {
    wire.send(&format!(
        "TEARDOWN rtsp://localhost/wfd1.0 RTSP/1.0\r\nCSeq: {cseq}\r\n\r\n"
    ));
    ok_reply(wire, cseq);
}

/// Waits until the log has `len` entries, so the source acts after the driver
/// has done something, not in a race with it.
fn wait_for_log(log: &Log, len: usize) {
    let until = Instant::now() + Duration::from_secs(5);
    while log.lock().unwrap().len() < len {
        assert!(
            Instant::now() < until,
            "the driver did not reach {len} calls"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// Runs `source` on loopback as the source, and one sink session against it.
/// Returns the session's result and the transcript text.
fn run_against(
    source: impl FnOnce(Wire) + Send + 'static,
    fail: Arc<AtomicBool>,
    log: Log,
) -> (SessionEnd, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let source = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        source(Wire::new(socket));
    });

    // As `serve` does: the pipeline is built before the connection.
    let mut make = factory(log, fail);
    let media = make().unwrap();
    let stream = TcpStream::connect(addr).unwrap();
    let buf = Buf::default();
    let mut transcript = Transcript::new(Box::new(buf.clone()), 0);
    let end = run_session(
        stream,
        media,
        &mut make,
        &test_config(addr),
        &mut transcript,
    );
    // A failed assertion in the source panics here, so the test fails loudly.
    source.join().unwrap();
    let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    (end, text)
}

fn calls(log: &Log) -> Vec<&'static str> {
    log.lock().unwrap().clone()
}

#[test]
fn loopback_session_runs_m1_to_teardown_with_the_pipeline_in_order() {
    let log = Log::default();
    let (end, transcript) = run_against(
        |mut wire| {
            handshake(&mut wire);
            wire.idr();
            source_teardown(&mut wire, 5);
        },
        Arc::new(AtomicBool::new(false)),
        log.clone(),
    );

    assert!(matches!(end, SessionEnd::Closed(CloseReason::Teardown)));
    assert_eq!(calls(&log), ["build", "start", "stop"]);
    // Bytes are escaped, one line per chunk, and marked by direction.
    assert!(
        transcript.contains(
            "<- OPTIONS * RTSP/1.0\\r\\nCSeq: 1\\r\\nRequire: org.wfa.wfd1.0\\r\\n\\r\\n"
        )
    );
    assert!(transcript.contains("-> RTSP/1.0 200 OK\\r\\nCSeq: 1\\r\\n"));
    assert!(transcript.contains("-> SETUP rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0\\r\\n"));
    assert!(
        transcript
            .lines()
            .all(|line| line.starts_with("<- ") || line.starts_with("-> "))
    );
}

#[test]
fn media_error_without_a_reconfigure_closes_with_teardown() {
    let fail = Arc::new(AtomicBool::new(false));
    let flag = fail.clone();
    let log = Log::default();
    let (end, _) = run_against(
        move |mut wire| {
            handshake(&mut wire);
            flag.store(true, Ordering::SeqCst);
            // The sink must send TEARDOWN now. An IDR request may come first.
            let teardown = wire.request("TEARDOWN");
            wire.send(&reply(teardown.cseq));
        },
        fail,
        log.clone(),
    );

    assert!(matches!(end, SessionEnd::Closed(CloseReason::Teardown)));
    // No rebuild: the failure closed the session.
    assert_eq!(calls(&log), ["build", "start", "stop"]);
}

#[test]
fn media_error_after_a_reconfigure_rebuilds_the_pipeline_once() {
    let fail = Arc::new(AtomicBool::new(false));
    let flag = fail.clone();
    let log = Log::default();
    let watch = log.clone();
    let (end, _) = run_against(
        move |mut wire| {
            handshake(&mut wire);
            // Switch to 720p while playing: the sink reconfigures and stays up.
            wire.send(&source_request("SET_PARAMETER", 6, M4_720P60));
            ok_reply(&mut wire, 6);
            flag.store(true, Ordering::SeqCst);
            // Wait for the rebuilt pipeline to start, then end the session.
            wait_for_log(&watch, 5);
            source_teardown(&mut wire, 7);
        },
        fail,
        log.clone(),
    );

    assert!(matches!(end, SessionEnd::Closed(CloseReason::Teardown)));
    assert_eq!(
        calls(&log),
        ["build", "start", "stop", "build", "start", "stop"]
    );
}

#[test]
fn source_hangup_mid_session_stops_the_pipeline_and_reports_transport_closed() {
    let log = Log::default();
    let (end, _) = run_against(
        |mut wire| {
            handshake(&mut wire);
            wire.idr();
            // Dropping the wire closes the socket. The sink sees end of file.
        },
        Arc::new(AtomicBool::new(false)),
        log.clone(),
    );

    assert!(matches!(
        end,
        SessionEnd::Closed(CloseReason::TransportClosed)
    ));
    assert_eq!(calls(&log), ["build", "start", "stop"]);
}

/// `serve` builds the pipeline before each connection, and again for each
/// session. The source logs when it accepts, and the factory sleeps before it
/// logs, so a connection made before the build shows up first in the log.
/// A third build fails, which ends `serve`.
#[test]
fn pipeline_is_built_before_each_connection_and_again_for_each_session() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // The test keeps the listener open, so a connect after the source is done
    // queues instead of being refused and retried forever.
    let accepting = listener.try_clone().unwrap();
    let log = Log::default();
    let source_log = log.clone();
    let source = thread::spawn(move || {
        for _ in 0..2 {
            let (socket, _) = accepting.accept().unwrap();
            source_log.lock().unwrap().push("accept");
            let mut wire = Wire::new(socket);
            handshake(&mut wire);
            // Answer the IDR request first: after TEARDOWN the sink closes, and a
            // late reply would reset the socket.
            wire.idr();
            source_teardown(&mut wire, 5);
        }
    });

    let mut builds = 0;
    let build_log = log.clone();
    let make = move || -> anyhow::Result<FakeMedia> {
        builds += 1;
        if builds == 3 {
            anyhow::bail!("no third pipeline");
        }
        thread::sleep(Duration::from_millis(100));
        build_log.lock().unwrap().push("build");
        Ok(FakeMedia {
            log: build_log.clone(),
            fail: Arc::new(AtomicBool::new(false)),
        })
    };
    let err = serve(&test_config(addr), make, &mut Transcript::off())
        .expect_err("serve must end with the failed third build");
    source.join().unwrap();

    let text = format!("{err:#}");
    assert!(text.contains("no third pipeline"), "{text}");
    assert_eq!(
        calls(&log),
        [
            "build", "accept", "start", "stop", "build", "accept", "start", "stop"
        ]
    );
}

/// A pipeline that cannot be built ends `serve` before the sink connects, so
/// the source never sees a connection and no RTSP byte is sent.
#[test]
fn build_failure_ends_serve_before_the_source_sees_a_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    let make = || -> anyhow::Result<FakeMedia> { anyhow::bail!("no such device") };
    let err = serve(&test_config(addr), make, &mut Transcript::off()).expect_err("serve must fail");

    let text = format!("{err:#}");
    assert!(
        text.contains("could not start the video pipeline"),
        "{text}"
    );
    assert!(text.contains("no such device"), "{text}");
    // Nothing is waiting in the listener's queue.
    let pending = listener.accept().err().map(|err| err.kind());
    assert_eq!(pending, Some(ErrorKind::WouldBlock));
}
