//! `redicast sink`: receives a Miracast stream from a source that runs the RTSP
//! server. The sink connects to it (WFD direction: the source listens), drives
//! the `wfd` connection state machine over the socket, and runs the video
//! pipeline the session asks for.
//!
//! This is the blocking shell around `wfd::connection::Connection`. It has no
//! threads or async runtime. Time is read here and nowhere in `wfd`.

pub mod args;
pub mod idr;
pub mod media;
pub mod transcript;

#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::num::NonZeroU16;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use redicast_wfd::connection::{ConnOutput, Connection};
use redicast_wfd::negotiate::Capabilities;
use redicast_wfd::rtsp::MAX_MESSAGE;
use redicast_wfd::session::{CloseReason, MediaEvent, SinkConfig, State};
use redicast_wfd::spec::RTSP_PORT;
use tracing::{debug, info, warn};

use idr::IdrPolicy;
use media::Media;
use transcript::{Direction, Transcript};

pub const USAGE: &str = "usage: redicast sink --source <ipv4> --bind <ipv4> [--transcript <file>]";

/// The RTP port the sink announces to the source and the pipeline binds. It is
/// our choice, not wire data, so it is a constant.
const RTP_PORT: NonZeroU16 = match NonZeroU16::new(1028) {
    Some(port) => port,
    None => unreachable!(),
};
/// Gap between connect attempts, and between two sessions.
const RETRY: Duration = Duration::from_millis(500);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest wait in one read, so the pipeline and the IDR policy are checked often.
const POLL: Duration = Duration::from_millis(100);
/// Shortest read timeout. Zero is an error on some platforms.
const MIN_WAIT: Duration = Duration::from_millis(1);

/// Where and how a sink serves.
#[derive(Debug, Clone)]
pub struct Config {
    /// The source's RTSP address: port 7236 unless a test says otherwise.
    pub source: SocketAddr,
    pub rtp_port: NonZeroU16,
    pub capabilities: Capabilities,
}

/// How one session ended.
#[derive(Debug)]
pub enum SessionEnd {
    /// The protocol session closed, for the reason `wfd` gives.
    Closed(CloseReason),
    /// The socket failed. The sink connects again; this is not a program error.
    Io(io::Error),
}

/// `redicast sink`: serves sessions until the process is stopped, or until the
/// video pipeline cannot start.
pub fn run(argv: &[String]) -> anyhow::Result<()> {
    let args = args::parse(argv).map_err(|err| anyhow!("{err}\n{USAGE}"))?;
    let mut transcript = open_transcript(args.transcript.as_deref())?;
    let cfg = config_for(&args);
    serve_with_video(&cfg, args.bind, &mut transcript)
}

fn config_for(args: &args::SinkArgs) -> Config {
    Config {
        source: SocketAddr::new(args.source.into(), RTSP_PORT),
        rtp_port: RTP_PORT,
        capabilities: Capabilities::pi_zero(),
    }
}

#[cfg(feature = "gstreamer")]
fn serve_with_video(
    cfg: &Config,
    bind: Ipv4Addr,
    transcript: &mut Transcript,
) -> anyhow::Result<()> {
    let port = cfg.rtp_port.get();
    serve(
        cfg,
        || Ok(redicast_media::Player::new(bind, port)?),
        transcript,
    )
}

#[cfg(not(feature = "gstreamer"))]
fn serve_with_video(_: &Config, _: Ipv4Addr, _: &mut Transcript) -> anyhow::Result<()> {
    anyhow::bail!("this build has no video pipeline; rebuild with `--features gstreamer`")
}

/// Opens the transcript for appending. Without a path, nothing is recorded.
fn open_transcript(path: Option<&Path>) -> anyhow::Result<Transcript> {
    let Some(path) = path else {
        return Ok(Transcript::off());
    };
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("cannot open the transcript {}", path.display()))?;
    let existing = file
        .metadata()
        .context("cannot read the transcript size")?
        .len();
    Ok(Transcript::new(Box::new(file), existing))
}

/// Builds a pipeline, connects, runs one session, and does it all again, forever.
/// The pipeline is built before the connection: READY binds the RTP port, and
/// the source must not wait for M1 while GStreamer starts. It is kept across
/// connect retries and dropped after each session, so each session gets a fresh
/// one. Only a pipeline that cannot be built ends this with an error.
pub fn serve<M, F>(cfg: &Config, mut factory: F, transcript: &mut Transcript) -> anyhow::Result<()>
where
    M: Media,
    F: FnMut() -> anyhow::Result<M>,
{
    loop {
        let media = factory().context("could not start the video pipeline")?;
        let stream = connect(cfg.source);
        match run_session(stream, media, &mut factory, cfg, transcript) {
            SessionEnd::Closed(reason) => info!(?reason, "session ended"),
            SessionEnd::Io(err) => warn!("session ended on a socket error: {err}"),
        }
        thread::sleep(RETRY);
    }
}

/// Connects to the source, trying again every `RETRY` until it answers.
fn connect(addr: SocketAddr) -> TcpStream {
    loop {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(stream) => {
                info!("connected to the source");
                return stream;
            }
            Err(err) => {
                debug!("connect failed, retrying: {err}");
                thread::sleep(RETRY);
            }
        }
    }
}

/// Runs one session on `stream` with `media`, which `serve` built before the
/// connection. Drives the connection until it closes. The pipeline is stopped
/// before this returns, whatever ended the session.
pub fn run_session<M, F>(
    mut stream: TcpStream,
    media: M,
    factory: &mut F,
    cfg: &Config,
    transcript: &mut Transcript,
) -> SessionEnd
where
    M: Media,
    F: FnMut() -> anyhow::Result<M>,
{
    let mut driver = Driver {
        media: Some(media),
        factory,
        transcript,
        playing: false,
        rebuild_allowed: false,
        idr: IdrPolicy::new(),
    };
    if let Err(err) = prepare(&stream) {
        driver.stop_media();
        return SessionEnd::Io(err);
    }
    let mut conn = Connection::new(
        SinkConfig::new(cfg.rtp_port, cfg.capabilities.clone()),
        Instant::now(),
    );
    let end = driver.event_loop(&mut stream, &mut conn);
    driver.stop_media();
    end
}

fn prepare(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))
}

/// The per-session driver: the socket's side of `Connection`, plus the media.
struct Driver<'a, M, F> {
    /// None once stopped. Stopping takes the value, so it happens once.
    media: Option<M>,
    factory: &'a mut F,
    transcript: &'a mut Transcript,
    /// Set by Start, cleared by Pause and Stop.
    playing: bool,
    /// One rebuild is allowed per Reconfigure. Taken when a media error uses it.
    rebuild_allowed: bool,
    idr: IdrPolicy,
}

impl<M, F> Driver<'_, M, F>
where
    M: Media,
    F: FnMut() -> anyhow::Result<M>,
{
    /// Reads, ticks and asks for IDR frames until the session ends. Outputs are
    /// acted on in order.
    fn event_loop(&mut self, stream: &mut TcpStream, conn: &mut Connection) -> SessionEnd {
        let mut buf = vec![0u8; MAX_MESSAGE];
        loop {
            let now = Instant::now();
            let mut queue = VecDeque::new();
            if let Some(what) = self.media.as_ref().and_then(|media| media.poll_error()) {
                queue.extend(self.media_failed(&what, conn, now));
            }
            self.ask_for_idr(conn, now, &mut queue);
            if conn.next_deadline().is_some_and(|due| due <= now) {
                queue.extend(conn.tick(now));
            }
            if let Some(end) = self.apply(queue, stream, conn) {
                return end;
            }

            let wait = conn
                .next_deadline()
                .map_or(POLL, |due| {
                    due.saturating_duration_since(Instant::now()).min(POLL)
                })
                .max(MIN_WAIT);
            if let Err(err) = stream.set_read_timeout(Some(wait)) {
                return SessionEnd::Io(err);
            }
            let read = stream.read(&mut buf);
            let now = Instant::now();
            // `read` reports at most the buffer's length, so `get` never misses.
            let queue = match read {
                Ok(0) => conn.transport_closed(now),
                Ok(n) => {
                    let chunk = buf.get(..n).unwrap_or(&[]);
                    self.transcript.record(Direction::FromSource, chunk);
                    conn.on_bytes(chunk, now)
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(err) => return SessionEnd::Io(err),
            };
            if let Some(end) = self.apply(queue.into(), stream, conn) {
                return end;
            }
        }
    }

    /// Acts on connection outputs in order. Returns the end of the session when
    /// it closes or a socket write fails. A media event may add outputs (a
    /// failed pipeline closes the session), and those run next, in order.
    fn apply(
        &mut self,
        mut queue: VecDeque<ConnOutput>,
        stream: &mut TcpStream,
        conn: &mut Connection,
    ) -> Option<SessionEnd> {
        while let Some(output) = queue.pop_front() {
            match output {
                ConnOutput::Send(bytes) => {
                    self.transcript.record(Direction::ToSource, &bytes);
                    if let Err(err) = stream.write_all(&bytes) {
                        return Some(SessionEnd::Io(err));
                    }
                }
                ConnOutput::Media(event) => {
                    let more = self.media_event(event, conn, Instant::now());
                    for output in more.into_iter().rev() {
                        queue.push_front(output);
                    }
                }
                ConnOutput::Closed(reason) => return Some(SessionEnd::Closed(reason)),
            }
        }
        None
    }

    fn media_event(
        &mut self,
        event: MediaEvent,
        conn: &mut Connection,
        now: Instant,
    ) -> Vec<ConnOutput> {
        match event {
            // The pipeline was built before the connection, so there is nothing to prepare.
            MediaEvent::Prepare(_) => Vec::new(),
            MediaEvent::Start => {
                self.playing = true;
                self.media_call(|media| media.start(), "start", conn, now)
            }
            MediaEvent::Pause => {
                self.playing = false;
                self.media_call(|media| media.pause(), "pause", conn, now)
            }
            MediaEvent::Stop => {
                self.playing = false;
                self.stop_media();
                Vec::new()
            }
            // The pipeline keeps running. A rebuild happens only if it fails later.
            MediaEvent::Reconfigure(_) => {
                self.rebuild_allowed = true;
                let frames = self.frames();
                self.idr.on_reconfigure(frames);
                Vec::new()
            }
        }
    }

    /// Runs one pipeline call, and treats its failure as a media error.
    fn media_call(
        &mut self,
        call: impl FnOnce(&mut M) -> anyhow::Result<()>,
        what: &str,
        conn: &mut Connection,
        now: Instant,
    ) -> Vec<ConnOutput> {
        let result = match self.media.as_mut() {
            Some(media) => call(media),
            None => Err(anyhow!("no video pipeline")),
        };
        match result {
            Ok(()) => Vec::new(),
            Err(err) => self.media_failed(&format!("{what}: {err:#}"), conn, now),
        }
    }

    /// The pipeline failed. Once per Reconfigure, it is rebuilt, and playback
    /// restarts if the session was playing. Otherwise, or when the rebuild
    /// fails, the session closes with TEARDOWN.
    fn media_failed(
        &mut self,
        reason: &str,
        conn: &mut Connection,
        now: Instant,
    ) -> Vec<ConnOutput> {
        warn!("video pipeline failed: {reason}");
        if std::mem::take(&mut self.rebuild_allowed) {
            match self.rebuild() {
                Ok(()) => return Vec::new(),
                Err(err) => warn!("could not rebuild the video pipeline: {err:#}"),
            }
        }
        conn.close(now)
    }

    /// Replaces the pipeline. The old one is dropped first, since it holds the
    /// RTP port the new one binds.
    fn rebuild(&mut self) -> anyhow::Result<()> {
        self.stop_media();
        let mut media = (self.factory)().context("the pipeline could not be built again")?;
        if self.playing {
            media.start()?;
        }
        self.media = Some(media);
        self.idr = IdrPolicy::new();
        Ok(())
    }

    /// Stops the pipeline and drops it, if it is still there.
    fn stop_media(&mut self) {
        let Some(mut media) = self.media.take() else {
            return;
        };
        if let Err(err) = media.stop() {
            warn!("video pipeline did not stop cleanly: {err:#}");
        }
    }

    fn frames(&self) -> u64 {
        self.media
            .as_ref()
            .map_or(0, |media| media.frames_rendered())
    }

    /// Asks the source for an IDR frame when the policy says so.
    fn ask_for_idr(
        &mut self,
        conn: &mut Connection,
        now: Instant,
        queue: &mut VecDeque<ConnOutput>,
    ) {
        let (frames, lost) = match self.media.as_ref() {
            Some(media) => (media.frames_rendered(), media.packets_lost()),
            None => (0, 0),
        };
        let playing = conn.state() == State::Playing && self.media.is_some();
        if self.idr.decide(now, playing, frames, lost) {
            queue.extend(conn.request_idr(now));
        }
    }
}
