//! The sink side of one Wi-Fi Display RTSP session, as a pure state machine.
//!
//! The driver passes each `Input` with the instant it happened and sends back
//! the `Output`s. Nothing here does I/O, sleeps or reads the clock, so tests run
//! on fixed instants. Message numbers (M1 to M16) and their rules are from the
//! Wi-Fi Display Technical Specification v2.1. Values marked [verify] come from
//! miraclecast and are confirmed only against a real capture.
//!
//! Invariants, each checked by a test:
//! - `Stop` is emitted exactly once if `Prepare` was emitted, on every close path.
//! - `Closed` is emitted exactly once. After it every input yields nothing.
//! - `Start` is never emitted before `Prepare`.

use std::num::NonZeroU16;
use std::time::{Duration, Instant};

use crate::negotiate::{Capabilities, Rejection, Selection, VideoSelection};
use crate::params::audio::AudioMode;
use crate::params::simple::{SessionHeader, TransportHeader, TriggerMethod};
use crate::params::{
    Param, parse_get_parameter_body, parse_set_parameter_body, write_get_parameter_body,
    write_set_parameter_body,
};
use crate::rtsp::{Headers, Message, Method, MethodToken, Request, Response, SessionId, Uri};
use crate::spec::{REQUIRE_TOKEN, WFD_IDR_REQUEST, WFD_TRIGGER_METHOD};

/// How long the source has to send M1 after the sink starts. [verify]
pub const M1_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the source may stay silent during M3 to M5 and before its trigger,
/// counted from its last message. [verify]
pub const NEGOTIATION_TIMEOUT: Duration = Duration::from_secs(10);
/// Default wait for the reply to a request the sink sent.
pub const DEFAULT_RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);
/// Session timeout when M6 gives none. [verify]
pub const DEFAULT_SESSION_TIMEOUT: Duration = Duration::from_secs(60);
/// Bounds on the session timeout the source asks for, in seconds. [verify]
const SESSION_TIMEOUT_MIN_SECS: u32 = 10;
const SESSION_TIMEOUT_MAX_SECS: u32 = 300;
/// Extra time past the session timeout before a silent source is dropped. [verify]
pub const KEEP_ALIVE_GRACE: Duration = Duration::from_secs(5);
/// Shortest gap between two IDR requests (M13). [verify]
pub const IDR_MIN_INTERVAL: Duration = Duration::from_secs(1);
/// Our own limit, not from the spec: the time from the sink starting until the
/// source's PLAY is answered. A source that keeps the negotiation alive cannot
/// hold the session open past it. A TEARDOWN already sent has its own reply wait.
pub const SETUP_DEADLINE: Duration = Duration::from_secs(30);

/// The `Public` header of our M1 reply. Spec: Wi-Fi Display v2.1, M2. [verify]
const PUBLIC_METHODS: &str = "org.wfa.wfd1.0, GET_PARAMETER, SET_PARAMETER";
/// Request URI of the sink's own requests after M2 (M13 and up).
const SINK_URI: &str = "rtsp://localhost/wfd1.0";
const PARAMETER_NOT_UNDERSTOOD: &str = "Parameter Not Understood";
const METHOD_NOT_VALID: &str = "Method Not Valid in This State";

/// Sink settings. The UDP port is already bound by the driver, so it cannot be
/// zero.
#[derive(Debug, Clone)]
pub struct SinkConfig {
    pub rtp_port: NonZeroU16,
    pub capabilities: Capabilities,
    pub response_timeout: Duration,
}

impl SinkConfig {
    /// A config with the default response timeout.
    pub fn new(rtp_port: NonZeroU16, capabilities: Capabilities) -> Self {
        Self {
            rtp_port,
            capabilities,
            response_timeout: DEFAULT_RESPONSE_TIMEOUT,
        }
    }
}

/// What the driver feeds the sink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A whole message from the source.
    Message(Message),
    /// The driver's timer fired. Deadlines are checked on every input anyway.
    Tick,
    /// The local user or the app asks to end the session.
    Close,
    /// Ask the source for an IDR frame (M13), if one may be asked for now.
    RequestIdr,
    /// The TCP connection went away. Nothing is sent.
    TransportClosed,
}

/// What the sink asks the driver to do, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// Write this message to the connection.
    Send(Message),
    /// Tell the media side what to do.
    Media(MediaEvent),
    /// The session is over. Always the last output of a call.
    Closed(CloseReason),
}

/// Media-side events. `Start` also means resume after a pause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaEvent {
    Prepare(StreamConfig),
    Start,
    Pause,
    Stop,
    Reconfigure(StreamConfig),
}

/// The stream the source picked, as the media side needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamConfig {
    pub rtp_port: u16,
    pub video: VideoSelection,
    pub audio: Option<AudioMode>,
}

/// Why the session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// The TEARDOWN exchange finished, or the source asked for it.
    Teardown,
    /// A deadline passed.
    Timeout,
    /// The source broke the protocol, or sent something we cannot read.
    ProtocolError,
    /// We refused the source's M4 (for example, it asked for HDCP).
    Rejected,
    /// The local side asked to close, and there was no session to tear down.
    LocalClose,
    /// The TCP connection ended.
    TransportClosed,
}

/// Where the session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    AwaitM1,
    AwaitM2Reply,
    AwaitM3,
    AwaitM4,
    AwaitTrigger,
    AwaitSetupReply,
    AwaitPlayReply,
    Playing,
    Paused,
    TearingDown,
    Closed,
}

/// A request the sink has sent and not yet had a reply to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sent {
    Options,
    Setup,
    Play,
    Pause,
    Teardown,
    Idr,
}

impl Sent {
    fn method(self) -> Method {
        match self {
            Sent::Options => Method::Options,
            Sent::Setup => Method::Setup,
            Sent::Play => Method::Play,
            Sent::Pause => Method::Pause,
            Sent::Teardown => Method::Teardown,
            Sent::Idr => Method::SetParameter,
        }
    }
}

/// The one request in flight. The sink keeps at most one, so a reply is matched
/// by its CSeq alone.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InFlight {
    cseq: u32,
    sent: Sent,
    deadline: Instant,
}

/// The RTSP session from M6, with its timeout.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Session {
    id: SessionId,
    timeout: Duration,
}

/// The sink state machine for one connection. See the module docs.
#[derive(Debug)]
pub struct Sink {
    cfg: SinkConfig,
    state: State,
    /// When the sink started. M1 must arrive within `M1_TIMEOUT` of this.
    created: Instant,
    /// The last time the source sent a request or a response.
    last_seen: Instant,
    selection: Option<Selection>,
    session: Option<Session>,
    in_flight: Option<InFlight>,
    next_cseq: u32,
    /// True between `Prepare` and the matching `Stop`.
    prepared: bool,
    last_idr: Option<Instant>,
    /// CSeq of the request that TEARDOWN replaced while it was in flight. Its late
    /// reply is ignored during teardown.
    superseded: Option<u32>,
    /// Set once PLAY is answered. `SETUP_DEADLINE` applies only before this.
    played: bool,
}

impl Sink {
    pub fn new(cfg: SinkConfig, now: Instant) -> Self {
        Self {
            cfg,
            state: State::AwaitM1,
            created: now,
            last_seen: now,
            selection: None,
            session: None,
            in_flight: None,
            // Our own CSeq starts at 1, so the M2 request is the first.
            next_cseq: 1,
            prepared: false,
            last_idr: None,
            superseded: None,
            played: false,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// Feeds one input at time `now` and returns what to do. A deadline that has
    /// passed is checked before the input, so a late message cannot revive a
    /// stale session.
    pub fn handle(&mut self, input: Input, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        if self.state == State::Closed {
            return out;
        }
        if let Some(reason) = self.expired(now) {
            self.close(reason, &mut out);
            return out;
        }
        if let Err(reason) = self.dispatch(input, now, &mut out) {
            self.close(reason, &mut out);
        }
        out
    }

    /// Closes with `reason` from outside the state machine. The connection uses
    /// this when a message it was given cannot be written.
    pub(crate) fn abort(&mut self, reason: CloseReason) -> Vec<Output> {
        let mut out = Vec::new();
        self.close(reason, &mut out);
        out
    }

    /// The earliest instant at which `handle` must be called with a `Tick`, or
    /// `None` when no deadline is pending.
    pub fn next_deadline(&self) -> Option<Instant> {
        if self.state == State::Closed {
            return None;
        }
        let negotiating = is_negotiating(self.state);
        [
            (self.state == State::AwaitM1).then(|| after(self.created, M1_TIMEOUT)),
            negotiating.then(|| after(self.last_seen, NEGOTIATION_TIMEOUT)),
            self.in_flight.as_ref().map(|flight| flight.deadline),
            self.keep_alive_deadline(),
            self.setup_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// The whole-setup deadline, until PLAY is answered. Not kept during
    /// TEARDOWN: a teardown already sent has its own reply deadline.
    fn setup_deadline(&self) -> Option<Instant> {
        (!self.played && self.state != State::TearingDown)
            .then(|| after(self.created, SETUP_DEADLINE))
    }

    /// The first deadline that has passed at `now`, and the reason it closes.
    fn expired(&self, now: Instant) -> Option<CloseReason> {
        if self.state == State::AwaitM1 && now >= after(self.created, M1_TIMEOUT) {
            return Some(CloseReason::Timeout);
        }
        if is_negotiating(self.state) && now >= after(self.last_seen, NEGOTIATION_TIMEOUT) {
            return Some(CloseReason::Timeout);
        }
        if self.setup_deadline().is_some_and(|due| now >= due) {
            return Some(CloseReason::Timeout);
        }
        if let Some(flight) = self.in_flight.as_ref().filter(|f| now >= f.deadline) {
            // A silent TEARDOWN ends the session the same way a reply would.
            return Some(match flight.sent {
                Sent::Teardown => CloseReason::Teardown,
                _ => CloseReason::Timeout,
            });
        }
        match self.keep_alive_deadline() {
            Some(due) if now >= due => Some(CloseReason::Timeout),
            _ => None,
        }
    }

    /// Once there is a session, the source must send something within the
    /// session timeout plus a grace period. Only while streaming or about to.
    fn keep_alive_deadline(&self) -> Option<Instant> {
        let live = matches!(
            self.state,
            State::AwaitPlayReply | State::Playing | State::Paused
        );
        let session = self.session.as_ref().filter(|_| live)?;
        Some(after(self.last_seen, session.timeout + KEEP_ALIVE_GRACE))
    }

    fn dispatch(
        &mut self,
        input: Input,
        now: Instant,
        out: &mut Vec<Output>,
    ) -> Result<(), CloseReason> {
        match input {
            Input::Message(Message::Request(request)) => self.on_request(request, now, out),
            Input::Message(Message::Response(response)) => self.on_response(response, now, out),
            // The deadline check in `handle` is the whole effect of a tick.
            Input::Tick => Ok(()),
            Input::Close => self.on_close(now, out),
            Input::RequestIdr => self.on_request_idr(now, out),
            Input::TransportClosed => {
                self.close(CloseReason::TransportClosed, out);
                Ok(())
            }
        }
    }

    fn on_request(
        &mut self,
        request: Request,
        now: Instant,
        out: &mut Vec<Output>,
    ) -> Result<(), CloseReason> {
        // Any request from the source counts as a sign of life.
        self.last_seen = now;
        let cseq = request.cseq;
        let method = match request.method {
            MethodToken::Known(method) => method,
            MethodToken::Unknown(_) => {
                out.push(reply(
                    cseq,
                    501,
                    "Not Implemented",
                    Headers::new(),
                    Vec::new(),
                ));
                return Ok(());
            }
        };
        if self.state == State::AwaitM1 {
            return match method {
                Method::Options => self.on_m1(cseq, now, out),
                // Anything but M1 first means the source is not speaking this handshake.
                _ => {
                    self.reject(cseq, true, out);
                    Ok(())
                }
            };
        }
        match method {
            Method::GetParameter => self.on_get_parameter(cseq, &request.body, out),
            Method::SetParameter => self.on_set_parameter(cseq, &request.body, now, out),
            // The source may end a session itself (RFC 2326 allows TEARDOWN in the
            // Ready and Playing states). The media stops once, in `close`. Before
            // M6 there is no session, so it is refused like the other methods.
            // Its Session id and URI are not checked: it arrives on the same
            // connection that owns the only session.
            Method::Teardown if self.session.is_some() => {
                out.push(reply(cseq, 200, "OK", Headers::new(), Vec::new()));
                self.close(CloseReason::Teardown, out);
                Ok(())
            }
            // The sink sends these, so a source sending them directly is refused.
            Method::Options | Method::Setup | Method::Play | Method::Pause | Method::Teardown => {
                self.reject(cseq, false, out);
                Ok(())
            }
        }
    }

    /// Answers 455 to a request that is valid in another state. Before M1 it
    /// also closes: the source is not following the handshake.
    fn reject(&mut self, cseq: u32, close: bool, out: &mut Vec<Output>) {
        out.push(reply(
            cseq,
            455,
            METHOD_NOT_VALID,
            Headers::new(),
            Vec::new(),
        ));
        if close {
            self.close(CloseReason::ProtocolError, out);
        }
    }

    /// M1 from the source: answer it, then send M2 with `Require`.
    fn on_m1(&mut self, cseq: u32, now: Instant, out: &mut Vec<Output>) -> Result<(), CloseReason> {
        let mut public = Headers::new();
        public.insert("Public", PUBLIC_METHODS).map_err(fault)?;
        out.push(reply(cseq, 200, "OK", public, Vec::new()));

        let mut require = Headers::new();
        require.insert("Require", REQUIRE_TOKEN).map_err(fault)?;
        let uri = Uri::new("*").map_err(fault)?;
        self.send(Sent::Options, uri, require, Vec::new(), now, out)?;
        self.state = State::AwaitM2Reply;
        Ok(())
    }

    /// M3 from the source (we answer with our capabilities), or M16 keep-alive
    /// when the body is empty.
    fn on_get_parameter(
        &mut self,
        cseq: u32,
        body: &[u8],
        out: &mut Vec<Output>,
    ) -> Result<(), CloseReason> {
        if body.is_empty() {
            out.push(reply(cseq, 200, "OK", Headers::new(), Vec::new()));
            return Ok(());
        }
        let Ok(names) = parse_get_parameter_body(body) else {
            out.push(reply(
                cseq,
                451,
                PARAMETER_NOT_UNDERSTOOD,
                Headers::new(),
                Vec::new(),
            ));
            self.close(CloseReason::ProtocolError, out);
            return Ok(());
        };
        let pairs = self
            .cfg
            .capabilities
            .m3_reply(&names, self.cfg.rtp_port.get());
        let refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let reply_body = write_set_parameter_body(&refs).map_err(fault)?;
        let mut headers = Headers::new();
        headers
            .insert("Content-Type", "text/parameters")
            .map_err(fault)?;
        out.push(reply(cseq, 200, "OK", headers, reply_body));
        // The source may send M3 before our M2 reply arrives. Then M4 is next,
        // and the M2 reply must not move the state back.
        if matches!(self.state, State::AwaitM3 | State::AwaitM2Reply) {
            self.state = State::AwaitM4;
        }
        Ok(())
    }

    fn on_set_parameter(
        &mut self,
        cseq: u32,
        body: &[u8],
        now: Instant,
        out: &mut Vec<Output>,
    ) -> Result<(), CloseReason> {
        let Ok(params) = parse_set_parameter_body(body) else {
            out.push(reply(
                cseq,
                451,
                PARAMETER_NOT_UNDERSTOOD,
                Headers::new(),
                Vec::new(),
            ));
            self.close(CloseReason::ProtocolError, out);
            return Ok(());
        };
        let Some(trigger) = params
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(WFD_TRIGGER_METHOD))
        else {
            return self.on_m4(cseq, &params, out);
        };
        let Ok(method) = TriggerMethod::parse(&trigger.value) else {
            out.push(reply(
                cseq,
                451,
                PARAMETER_NOT_UNDERSTOOD,
                Headers::new(),
                Vec::new(),
            ));
            self.close(CloseReason::ProtocolError, out);
            return Ok(());
        };
        // Whatever else the message carries is M4. A message with only the
        // trigger is M5.
        let m4: Vec<Param> = params
            .iter()
            .filter(|p| !p.name.eq_ignore_ascii_case(WFD_TRIGGER_METHOD))
            .cloned()
            .collect();
        // A teardown ends the stream, so M4 sent with it is not looked at.
        if m4.is_empty() || method == TriggerMethod::Teardown {
            return self.on_trigger(method, cseq, now, out);
        }
        self.on_m4_and_trigger(cseq, &m4, method, now, out)
    }

    /// M4 from the source: the stream choice. Accepted while negotiating and
    /// while streaming (a reconfiguration).
    fn on_m4(
        &mut self,
        cseq: u32,
        params: &[Param],
        out: &mut Vec<Output>,
    ) -> Result<(), CloseReason> {
        if !accepts_m4(self.state) {
            self.reject(cseq, false, out);
            return Ok(());
        }
        match self.accept_m4(params) {
            Ok(selection) => {
                out.push(reply(cseq, 200, "OK", Headers::new(), Vec::new()));
                self.apply_selection(selection, out);
                Ok(())
            }
            Err(_) => {
                // The reason is not kept: `Rejected` is what the driver needs.
                out.push(reply(
                    cseq,
                    451,
                    PARAMETER_NOT_UNDERSTOOD,
                    Headers::new(),
                    Vec::new(),
                ));
                self.close(CloseReason::Rejected, out);
                Ok(())
            }
        }
    }

    /// M4 and a trigger in one SET_PARAMETER: M4 is applied first, then the
    /// trigger, and the message gets one reply. Both are checked before anything
    /// changes. A refused trigger leaves the state, the selection and the media as
    /// they were, and an invalid M4 closes as it does alone.
    fn on_m4_and_trigger(
        &mut self,
        cseq: u32,
        m4: &[Param],
        trigger: TriggerMethod,
        now: Instant,
        out: &mut Vec<Output>,
    ) -> Result<(), CloseReason> {
        if !accepts_m4(self.state) {
            self.reject(cseq, false, out);
            return Ok(());
        }
        let selection = match self.accept_m4(m4) {
            Ok(selection) => selection,
            Err(_) => {
                out.push(reply(
                    cseq,
                    451,
                    PARAMETER_NOT_UNDERSTOOD,
                    Headers::new(),
                    Vec::new(),
                ));
                self.close(CloseReason::Rejected, out);
                return Ok(());
            }
        };
        // The trigger is judged in the state M4 leaves: after M4, SETUP is valid.
        let after_m4 = if self.state == State::AwaitM4 {
            State::AwaitTrigger
        } else {
            self.state
        };
        if !self.trigger_allowed(trigger, after_m4, true) {
            self.reject(cseq, false, out);
            return Ok(());
        }
        // The reply goes out before the Reconfigure, as for M4 alone.
        let mut media = Vec::new();
        self.apply_selection(selection, &mut media);
        let reply_at = out.len();
        self.run_trigger(trigger, cseq, now, out)?;
        out.splice(reply_at + 1..reply_at + 1, media);
        Ok(())
    }

    /// Checks M4 against the current selection, without changing anything.
    fn accept_m4(&self, params: &[Param]) -> Result<Selection, Rejection> {
        self.cfg
            .capabilities
            .accept_m4(params, self.cfg.rtp_port.get(), self.selection.as_ref())
    }

    /// Stores the stream the source picked. A change while streaming goes to the
    /// media side as a reconfiguration. The state moves on from AwaitM4.
    fn apply_selection(&mut self, selection: Selection, out: &mut Vec<Output>) {
        let new_config = stream_config(&selection);
        let old_config = self.selection.as_ref().map(stream_config);
        self.selection = Some(selection);
        match self.state {
            State::AwaitM4 => self.state = State::AwaitTrigger,
            State::Playing | State::Paused if old_config.is_some_and(|old| old != new_config) => {
                out.push(Output::Media(MediaEvent::Reconfigure(new_config)));
            }
            _ => {}
        }
    }

    /// M5: the source asks for a step. The reply is decided first, so an invalid
    /// trigger gets 455 and nothing else happens.
    fn on_trigger(
        &mut self,
        trigger: TriggerMethod,
        cseq: u32,
        now: Instant,
        out: &mut Vec<Output>,
    ) -> Result<(), CloseReason> {
        if !self.trigger_allowed(trigger, self.state, self.selection.is_some()) {
            self.reject(cseq, false, out);
            return Ok(());
        }
        self.run_trigger(trigger, cseq, now, out)
    }

    /// Whether `trigger` may run in `state`, with or without a selection. Pure, so
    /// a combined M4 and trigger can be checked before M4 is applied.
    fn trigger_allowed(&self, trigger: TriggerMethod, state: State, has_selection: bool) -> bool {
        let idle = self.in_flight.is_none();
        match trigger {
            // Valid in any state after M1, even with a request pending.
            TriggerMethod::Teardown => true,
            TriggerMethod::Setup => idle && state == State::AwaitTrigger && has_selection,
            TriggerMethod::Play => idle && state == State::Paused,
            TriggerMethod::Pause => idle && state == State::Playing,
        }
    }

    /// Runs a trigger that has been allowed: one 200, then the request it asks for.
    fn run_trigger(
        &mut self,
        trigger: TriggerMethod,
        cseq: u32,
        now: Instant,
        out: &mut Vec<Output>,
    ) -> Result<(), CloseReason> {
        match trigger {
            TriggerMethod::Teardown => self.on_teardown_trigger(cseq, now, out),
            TriggerMethod::Setup => {
                out.push(reply(cseq, 200, "OK", Headers::new(), Vec::new()));
                self.send_setup(now, out)
            }
            TriggerMethod::Play => {
                out.push(reply(cseq, 200, "OK", Headers::new(), Vec::new()));
                self.send_play(now, out)
            }
            TriggerMethod::Pause => {
                out.push(reply(cseq, 200, "OK", Headers::new(), Vec::new()));
                self.send_pause(now, out)
            }
        }
    }

    /// TEARDOWN is valid in any state after M1, even with a request pending.
    fn on_teardown_trigger(
        &mut self,
        cseq: u32,
        now: Instant,
        out: &mut Vec<Output>,
    ) -> Result<(), CloseReason> {
        out.push(reply(cseq, 200, "OK", Headers::new(), Vec::new()));
        match self.state {
            // Already tearing down: the TEARDOWN is in flight, so send no second one.
            State::TearingDown => Ok(()),
            _ if self.session.is_some() => self.send_teardown(now, out),
            _ => {
                self.close(CloseReason::Teardown, out);
                Ok(())
            }
        }
    }

    /// M6 (sink to source): the source must answer 200 with a `Session`.
    fn send_setup(&mut self, now: Instant, out: &mut Vec<Output>) -> Result<(), CloseReason> {
        let uri = self.url()?;
        let mut headers = Headers::new();
        let transport = TransportHeader::request(self.cfg.rtp_port.get());
        headers.insert("Transport", &transport).map_err(fault)?;
        self.send(Sent::Setup, uri, headers, Vec::new(), now, out)?;
        self.state = State::AwaitSetupReply;
        Ok(())
    }

    /// M7 (sink to source), or a PLAY trigger after a pause. `Start` is emitted
    /// once the request is sent, so the first IDR frame is not missed.
    fn send_play(&mut self, now: Instant, out: &mut Vec<Output>) -> Result<(), CloseReason> {
        let id = self.session_id()?;
        let uri = self.url()?;
        let headers = session_headers(&id)?;
        self.send(Sent::Play, uri, headers, Vec::new(), now, out)?;
        out.push(Output::Media(MediaEvent::Start));
        self.state = State::AwaitPlayReply;
        Ok(())
    }

    fn send_pause(&mut self, now: Instant, out: &mut Vec<Output>) -> Result<(), CloseReason> {
        let id = self.session_id()?;
        let uri = self.url()?;
        let headers = session_headers(&id)?;
        self.send(Sent::Pause, uri, headers, Vec::new(), now, out)?;
        out.push(Output::Media(MediaEvent::Pause));
        self.state = State::Paused;
        Ok(())
    }

    /// Stops the media, then sends TEARDOWN and waits for its reply.
    fn send_teardown(&mut self, now: Instant, out: &mut Vec<Output>) -> Result<(), CloseReason> {
        let id = self.session_id()?;
        let uri = self.url()?;
        self.stop_media(out);
        let headers = session_headers(&id)?;
        // A request still in flight is replaced, so its late reply is not an error.
        self.superseded = self.in_flight.as_ref().map(|flight| flight.cseq);
        self.send(Sent::Teardown, uri, headers, Vec::new(), now, out)?;
        self.state = State::TearingDown;
        Ok(())
    }

    /// The local side asks to close. A session is torn down first; without one
    /// the close is immediate.
    fn on_close(&mut self, now: Instant, out: &mut Vec<Output>) -> Result<(), CloseReason> {
        match self.state {
            State::TearingDown => Ok(()),
            _ if self.session.is_some() => self.send_teardown(now, out),
            _ => {
                self.close(CloseReason::LocalClose, out);
                Ok(())
            }
        }
    }

    /// Asks for an IDR frame while playing, at most once per `IDR_MIN_INTERVAL`
    /// and only when no request is in flight.
    fn on_request_idr(&mut self, now: Instant, out: &mut Vec<Output>) -> Result<(), CloseReason> {
        if self.state != State::Playing || self.in_flight.is_some() {
            return Ok(());
        }
        if self
            .last_idr
            .is_some_and(|last| now.saturating_duration_since(last) < IDR_MIN_INTERVAL)
        {
            return Ok(());
        }
        self.last_idr = Some(now);
        let body = write_get_parameter_body(&[WFD_IDR_REQUEST]).map_err(fault)?;
        // Within a session, so the source can match the request to it.
        let id = self.session_id()?;
        let mut headers = session_headers(&id)?;
        headers
            .insert("Content-Type", "text/parameters")
            .map_err(fault)?;
        let uri = Uri::new(SINK_URI).map_err(fault)?;
        self.send(Sent::Idr, uri, headers, body, now, out)
    }

    fn on_response(
        &mut self,
        response: Response,
        now: Instant,
        out: &mut Vec<Output>,
    ) -> Result<(), CloseReason> {
        self.last_seen = now;
        // The reply to a request that TEARDOWN replaced is dropped, so it cannot
        // move the state (a late PLAY would make it Playing again).
        if self.state == State::TearingDown && self.superseded == Some(response.cseq) {
            self.superseded = None;
            return Ok(());
        }
        // A response with nothing pending, or with another CSeq, is a protocol error.
        let flight = self.in_flight.take().ok_or(CloseReason::ProtocolError)?;
        if response.cseq != flight.cseq {
            return Err(CloseReason::ProtocolError);
        }
        match flight.sent {
            Sent::Options => {
                require_ok(response.status)?;
                if self.state == State::AwaitM2Reply {
                    self.state = State::AwaitM3;
                }
                Ok(())
            }
            // The IDR reply is only matched. Its status does not change anything.
            Sent::Idr => Ok(()),
            Sent::Setup => self.on_setup_reply(&response, now, out),
            Sent::Play => {
                require_ok(response.status)?;
                self.state = State::Playing;
                self.played = true;
                Ok(())
            }
            Sent::Pause => require_ok(response.status),
            Sent::Teardown => {
                // Any status ends the session: we asked for it to end.
                self.close(CloseReason::Teardown, out);
                Ok(())
            }
        }
    }

    /// The reply to M6. A 200 needs a `Session` we can read, and sets up the
    /// stream before M7 goes out.
    fn on_setup_reply(
        &mut self,
        response: &Response,
        now: Instant,
        out: &mut Vec<Output>,
    ) -> Result<(), CloseReason> {
        require_ok(response.status)?;
        let header = response
            .headers
            .get("Session")
            .ok_or(CloseReason::ProtocolError)?;
        let session = SessionHeader::parse(header).map_err(fault)?;
        // The source's Transport is not read: RTP goes to the port we bound, so
        // a value we cannot parse does not end the session. The message parser's
        // size and header limits still apply to it.
        let timeout = match session.timeout {
            Some(secs) => Duration::from_secs(u64::from(
                secs.clamp(SESSION_TIMEOUT_MIN_SECS, SESSION_TIMEOUT_MAX_SECS),
            )),
            None => DEFAULT_SESSION_TIMEOUT,
        };
        self.session = Some(Session {
            id: session.id,
            timeout,
        });
        let selection = self.selection.clone().ok_or(CloseReason::ProtocolError)?;
        out.push(Output::Media(MediaEvent::Prepare(stream_config(
            &selection,
        ))));
        self.prepared = true;
        self.send_play(now, out)
    }

    /// Sends a request and makes it the one in flight, with its reply deadline.
    fn send(
        &mut self,
        sent: Sent,
        uri: Uri,
        headers: Headers,
        body: Vec<u8>,
        now: Instant,
        out: &mut Vec<Output>,
    ) -> Result<(), CloseReason> {
        let cseq = self.next_cseq;
        self.next_cseq = cseq.checked_add(1).ok_or(CloseReason::ProtocolError)?;
        self.in_flight = Some(InFlight {
            cseq,
            sent,
            deadline: after(now, self.cfg.response_timeout),
        });
        out.push(Output::Send(Message::Request(Request {
            method: MethodToken::Known(sent.method()),
            uri,
            cseq,
            headers,
            body,
        })));
        Ok(())
    }

    fn url(&self) -> Result<Uri, CloseReason> {
        self.selection
            .as_ref()
            .map(|selection| selection.url.clone())
            .ok_or(CloseReason::ProtocolError)
    }

    fn session_id(&self) -> Result<SessionId, CloseReason> {
        self.session
            .as_ref()
            .map(|session| session.id.clone())
            .ok_or(CloseReason::ProtocolError)
    }

    /// Emits `Stop` if the media was prepared, and clears the flag so no second
    /// `Stop` can follow.
    fn stop_media(&mut self, out: &mut Vec<Output>) {
        if self.prepared {
            self.prepared = false;
            out.push(Output::Media(MediaEvent::Stop));
        }
    }

    /// Ends the session. Idempotent: the first close wins, later ones do nothing.
    fn close(&mut self, reason: CloseReason, out: &mut Vec<Output>) {
        if self.state == State::Closed {
            return;
        }
        self.stop_media(out);
        self.in_flight = None;
        self.state = State::Closed;
        out.push(Output::Closed(reason));
    }
}

/// True in the states where M4 (the stream choice) is accepted: while negotiating
/// and while streaming (a reconfiguration).
fn accepts_m4(state: State) -> bool {
    matches!(
        state,
        State::AwaitM4 | State::AwaitTrigger | State::Playing | State::Paused
    )
}

fn is_negotiating(state: State) -> bool {
    matches!(state, State::AwaitM3 | State::AwaitM4 | State::AwaitTrigger)
}

fn stream_config(selection: &Selection) -> StreamConfig {
    StreamConfig {
        rtp_port: selection.rtp_port,
        video: selection.video,
        audio: selection.audio,
    }
}

fn session_headers(id: &SessionId) -> Result<Headers, CloseReason> {
    let mut headers = Headers::new();
    headers.insert_session(id, None).map_err(fault)?;
    Ok(headers)
}

fn reply(cseq: u32, status: u16, reason: &str, headers: Headers, body: Vec<u8>) -> Output {
    Output::Send(Message::Response(Response {
        status,
        reason: reason.to_owned(),
        cseq,
        headers,
        body,
    }))
}

fn require_ok(status: u16) -> Result<(), CloseReason> {
    if status == 200 {
        Ok(())
    } else {
        Err(CloseReason::ProtocolError)
    }
}

/// A value this module built, or read from the peer, that failed its own check.
/// The session cannot go on from it, so it closes as a protocol error.
fn fault<E>(_: E) -> CloseReason {
    CloseReason::ProtocolError
}

/// `base` plus `by`. An instant too large to represent is taken as `base`, so the
/// deadline is already due and the session closes rather than hangs.
pub(crate) fn after(base: Instant, by: Duration) -> Instant {
    base.checked_add(by).unwrap_or(base)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::negotiate::Capabilities;
    use crate::rtsp::{Headers, Message, Method, MethodToken, Request, Response, Uri};
    use crate::spec::REQUIRE_TOKEN;
    use std::sync::OnceLock;

    pub(crate) const PORT: u16 = 19_000;
    /// M4 for the desktop profile, as a source picks it: 1080p60 CHP 4.2 with AAC.
    pub(crate) const M4_1080P60: &str = "wfd_video_formats: 00 00 02 10 00000100 00000000 00000000 00 0000 0000 00 none none\r\nwfd_audio_codecs: AAC 00000001 00\r\nwfd_presentation_URL: rtsp://192.168.173.1/wfd1.0/streamid=0 none\r\nwfd_client_rtp_ports: RTP/AVP/UDP;unicast 19000 0 mode=play\r\nwfd_content_protection: none\r\n";
    /// A video-only M4 for 720p60 CHP 4.2: a reconfiguration.
    pub(crate) const M4_720P60: &str =
        "wfd_video_formats: 00 00 02 10 00000040 00000000 00000000 00 0000 0000 00 none none\r\n";

    /// The base instant. Tests work in offsets from it, so their times are fixed.
    pub(crate) fn base() -> Instant {
        static BASE: OnceLock<Instant> = OnceLock::new();
        *BASE.get_or_init(Instant::now)
    }

    pub(crate) fn at(ms: u64) -> Instant {
        base() + Duration::from_millis(ms)
    }

    pub(crate) fn cfg() -> SinkConfig {
        SinkConfig::new(NonZeroU16::new(PORT).unwrap(), Capabilities::desktop())
    }

    pub(crate) fn request(
        method: Method,
        uri: &str,
        cseq: u32,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Message {
        let mut h = Headers::new();
        for (name, value) in headers {
            h.insert(name, value).unwrap();
        }
        Message::Request(Request {
            method: MethodToken::Known(method),
            uri: Uri::new(uri).unwrap(),
            cseq,
            headers: h,
            body: body.as_bytes().to_vec(),
        })
    }

    pub(crate) fn response(status: u16, cseq: u32, headers: &[(&str, &str)]) -> Message {
        let mut h = Headers::new();
        for (name, value) in headers {
            h.insert(name, value).unwrap();
        }
        let reason = if status == 200 { "OK" } else { "Error" };
        Message::Response(Response {
            status,
            reason: reason.to_owned(),
            cseq,
            headers: h,
            body: Vec::new(),
        })
    }

    /// The source's M1.
    pub(crate) fn m1() -> Message {
        request(Method::Options, "*", 1, &[("Require", REQUIRE_TOKEN)], "")
    }

    /// The source's M3, asking for two names.
    pub(crate) fn m3() -> Message {
        request(
            Method::GetParameter,
            "rtsp://localhost/wfd1.0",
            2,
            &[("Content-Type", "text/parameters")],
            "wfd_video_formats\r\nwfd_client_rtp_ports\r\n",
        )
    }

    pub(crate) fn m4(cseq: u32, body: &str) -> Message {
        request(
            Method::SetParameter,
            "rtsp://localhost/wfd1.0",
            cseq,
            &[("Content-Type", "text/parameters")],
            body,
        )
    }

    /// The source's M5 trigger, `wfd_trigger_method: <name>`.
    pub(crate) fn trigger(cseq: u32, name: &str) -> Message {
        let body = format!("wfd_trigger_method: {name}\r\n");
        request(
            Method::SetParameter,
            "rtsp://localhost/wfd1.0",
            cseq,
            &[("Content-Type", "text/parameters")],
            &body,
        )
    }

    /// The M16 keep-alive: GET_PARAMETER with no body.
    pub(crate) fn keep_alive(cseq: u32) -> Message {
        request(
            Method::GetParameter,
            "rtsp://localhost/wfd1.0",
            cseq,
            &[],
            "",
        )
    }

    /// A bare 200 reply.
    pub(crate) fn ok(cseq: u32) -> Message {
        response(200, cseq, &[])
    }

    /// The source's 200 reply to our M6: a session with a 30 s timeout.
    pub(crate) fn m6_ok(cseq: u32) -> Message {
        response(
            200,
            cseq,
            &[
                ("Session", "12345678;timeout=30"),
                ("Transport", "RTP/AVP/UDP;unicast;client_port=19000"),
            ],
        )
    }

    /// Renders outputs as text, one string per output, so tests can compare
    /// exact wire bytes. Each message is written here, so an unwritable one fails.
    pub(crate) fn text(outs: &[Output]) -> Vec<String> {
        outs.iter()
            .map(|out| match out {
                Output::Send(message) => String::from_utf8(message.write().unwrap())
                    .unwrap()
                    .replace("\r\n", "|"),
                Output::Media(event) => media_name(event),
                Output::Closed(reason) => format!("Closed({reason:?})"),
            })
            .collect()
    }

    fn media_name(event: &MediaEvent) -> String {
        match event {
            MediaEvent::Prepare(_) => "Prepare".to_owned(),
            MediaEvent::Start => "Start".to_owned(),
            MediaEvent::Pause => "Pause".to_owned(),
            MediaEvent::Stop => "Stop".to_owned(),
            MediaEvent::Reconfigure(config) => {
                format!(
                    "Reconfigure({}x{})",
                    config.video.width, config.video.height
                )
            }
        }
    }

    /// Checks the invariants over everything one sink emitted. Each `observe`
    /// call panics on a broken rule, so a test fails at the first bad output.
    #[derive(Default)]
    pub(crate) struct Trace {
        pub(crate) prepares: u32,
        pub(crate) stops: u32,
        pub(crate) closes: u32,
    }

    impl Trace {
        pub(crate) fn observe(&mut self, outs: &[Output]) {
            for (i, out) in outs.iter().enumerate() {
                match out {
                    Output::Send(_) => {}
                    Output::Media(event) => self.media(event),
                    Output::Closed(_) => {
                        self.closes += 1;
                        assert_eq!(self.closes, 1, "Closed emitted twice");
                        assert_eq!(i + 1, outs.len(), "Closed must be the last output");
                        assert_eq!(
                            self.stops, self.prepares,
                            "Stop must match Prepare at close"
                        );
                    }
                }
            }
        }

        pub(crate) fn media(&mut self, event: &MediaEvent) {
            // `Stop` ends the media for good: nothing after it may reach the media side.
            if !matches!(event, MediaEvent::Stop) {
                assert_eq!(self.stops, 0, "{event:?} after Stop");
            }
            match event {
                MediaEvent::Prepare(_) => {
                    self.prepares += 1;
                    assert_eq!(self.prepares, 1, "Prepare emitted twice");
                }
                MediaEvent::Start => assert!(self.prepares >= 1, "Start before Prepare"),
                MediaEvent::Pause => assert!(self.prepares >= 1, "Pause before Prepare"),
                MediaEvent::Reconfigure(_) => {
                    assert!(self.prepares >= 1, "Reconfigure before Prepare");
                }
                MediaEvent::Stop => {
                    self.stops += 1;
                    assert!(self.stops <= self.prepares, "Stop without a Prepare");
                }
            }
        }
    }

    /// One step: feeds `input` at `ms` and returns the rendered outputs.
    pub(crate) fn run(sink: &mut Sink, trace: &mut Trace, input: Input, ms: u64) -> Vec<String> {
        let outs = sink.handle(input, at(ms));
        trace.observe(&outs);
        text(&outs)
    }

    /// The inputs that take a fresh sink through the handshake to `state`.
    pub(crate) fn steps_to(state: State) -> Vec<Input> {
        let handshake = [
            Input::Message(m1()),
            Input::Message(ok(1)),
            Input::Message(m3()),
            Input::Message(m4(3, M4_1080P60)),
            Input::Message(trigger(4, "SETUP")),
            Input::Message(m6_ok(2)),
            Input::Message(ok(3)),
        ];
        let upto = |n: usize| handshake[..n].to_vec();
        let mut playing = upto(7);
        match state {
            State::AwaitM1 => Vec::new(),
            State::AwaitM2Reply => upto(1),
            State::AwaitM3 => upto(2),
            State::AwaitM4 => upto(3),
            State::AwaitTrigger => upto(4),
            State::AwaitSetupReply => upto(5),
            State::AwaitPlayReply => upto(6),
            State::Playing => playing,
            State::Paused => {
                playing.push(Input::Message(trigger(6, "PAUSE")));
                playing.push(Input::Message(ok(4)));
                playing
            }
            State::TearingDown => {
                playing.push(Input::Close);
                playing
            }
            State::Closed => {
                playing.push(Input::TransportClosed);
                playing
            }
        }
    }

    /// A sink in `state`, reached through the real steps. Its time is the
    /// step's index in milliseconds, so `Playing` has last seen the source at 7 ms.
    pub(crate) fn sink_in(state: State, trace: &mut Trace) -> Sink {
        let mut sink = Sink::new(cfg(), at(0));
        for (i, input) in steps_to(state).into_iter().enumerate() {
            let ms = u64::try_from(i).unwrap() + 1;
            run(&mut sink, trace, input, ms);
        }
        assert_eq!(sink.state(), state);
        sink
    }

    pub(crate) const ALL_STATES: [State; 11] = [
        State::AwaitM1,
        State::AwaitM2Reply,
        State::AwaitM3,
        State::AwaitM4,
        State::AwaitTrigger,
        State::AwaitSetupReply,
        State::AwaitPlayReply,
        State::Playing,
        State::Paused,
        State::TearingDown,
        State::Closed,
    ];

    #[test]
    fn happy_path_transcript_matches_the_wire_exactly() {
        let mut sink = Sink::new(cfg(), at(0));
        let mut trace = Trace::default();

        // M1 from the source, answered, then our M2 with CSeq 1.
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(m1()), 1),
            [
                "RTSP/1.0 200 OK|CSeq: 1|Public: org.wfa.wfd1.0, GET_PARAMETER, SET_PARAMETER||",
                "OPTIONS * RTSP/1.0|CSeq: 1|Require: org.wfa.wfd1.0||",
            ]
        );
        assert_eq!(sink.state(), State::AwaitM2Reply);
        assert!(run(&mut sink, &mut trace, Input::Message(ok(1)), 2).is_empty());
        assert_eq!(sink.state(), State::AwaitM3);

        // M3: our capabilities. Only the two names asked for are answered.
        let body = "wfd_video_formats: 00 00 03 10 0001BDEB 00000000 00000000 00 0000 0000 00 none none\r\nwfd_client_rtp_ports: RTP/AVP/UDP;unicast 19000 0 mode=play\r\n";
        let expected_m3 = format!(
            "RTSP/1.0 200 OK|CSeq: 2|Content-Type: text/parameters|Content-Length: {}||{}",
            body.len(),
            body.replace("\r\n", "|")
        );
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(m3()), 3),
            [expected_m3]
        );
        assert_eq!(sink.state(), State::AwaitM4);

        // M4: the source picks 1080p. Nothing is sent but the reply.
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(m4(3, M4_1080P60)), 4),
            ["RTSP/1.0 200 OK|CSeq: 3||"]
        );
        assert_eq!(sink.state(), State::AwaitTrigger);

        // M5 SETUP: reply 200, then M6 with CSeq 2.
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(trigger(4, "SETUP")),
                5
            ),
            [
                "RTSP/1.0 200 OK|CSeq: 4||",
                "SETUP rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 2|Transport: RTP/AVP/UDP;unicast;client_port=19000||",
            ]
        );
        // M6 reply: prepare the media, then M7 with CSeq 3, then start.
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(m6_ok(2)), 6),
            [
                "Prepare",
                "PLAY rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 3|Session: 12345678||",
                "Start",
            ]
        );
        assert!(run(&mut sink, &mut trace, Input::Message(ok(3)), 7).is_empty());
        assert_eq!(sink.state(), State::Playing);

        // M16 keep-alive: an empty GET_PARAMETER is answered with no body.
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(keep_alive(5)), 8),
            ["RTSP/1.0 200 OK|CSeq: 5||"]
        );

        // M5 PAUSE: reply, then PAUSE with CSeq 4, then pause the media.
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(trigger(6, "PAUSE")),
                9
            ),
            [
                "RTSP/1.0 200 OK|CSeq: 6||",
                "PAUSE rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 4|Session: 12345678||",
                "Pause",
            ]
        );
        assert!(run(&mut sink, &mut trace, Input::Message(ok(4)), 10).is_empty());
        assert_eq!(sink.state(), State::Paused);

        // M5 PLAY resumes: PLAY with CSeq 5, then start again.
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(trigger(7, "PLAY")),
                11
            ),
            [
                "RTSP/1.0 200 OK|CSeq: 7||",
                "PLAY rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 5|Session: 12345678||",
                "Start",
            ]
        );
        assert!(run(&mut sink, &mut trace, Input::Message(ok(5)), 12).is_empty());
        assert_eq!(sink.state(), State::Playing);

        // M4 again while playing, to 720p: a reconfiguration, with no new Prepare.
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(m4(8, M4_720P60)), 13),
            ["RTSP/1.0 200 OK|CSeq: 8||", "Reconfigure(1280x720)"]
        );

        // M5 TEARDOWN: reply, stop the media, then TEARDOWN with CSeq 6.
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(trigger(9, "TEARDOWN")),
                14
            ),
            [
                "RTSP/1.0 200 OK|CSeq: 9||",
                "Stop",
                "TEARDOWN rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 6|Session: 12345678||",
            ]
        );
        assert_eq!(sink.state(), State::TearingDown);
        // The TEARDOWN reply ends the session. `Stop` was already sent, so it is not again.
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(ok(6)), 15),
            ["Closed(Teardown)"]
        );
        assert_eq!(sink.state(), State::Closed);
        assert_eq!(sink.next_deadline(), None);
        assert_eq!((trace.prepares, trace.stops, trace.closes), (1, 1, 1));
    }

    #[test]
    fn hdcp_in_m4_is_refused_with_451_and_closes() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM4, &mut trace);
        let hdcp = M4_1080P60.replace(
            "wfd_content_protection: none",
            "wfd_content_protection: HDCP2.1 port=5000",
        );
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(m4(3, &hdcp)), 4),
            [
                "RTSP/1.0 451 Parameter Not Understood|CSeq: 3||",
                "Closed(Rejected)",
            ]
        );
        // Nothing was prepared, so no `Stop` goes with the close.
        assert_eq!(trace.prepares, 0);
        assert_eq!(trace.stops, 0);
    }

    #[test]
    fn response_with_nothing_pending_closes_with_protocol_error() {
        let mut trace = Trace::default();
        let mut sink = Sink::new(cfg(), at(0));
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(ok(1)), 1),
            ["Closed(ProtocolError)"]
        );
    }

    #[test]
    fn unknown_cseq_response_closes_with_protocol_error() {
        // Mutation target: dropping the CSeq check in `on_response` fails this test.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM2Reply, &mut trace);
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(ok(7)), 2),
            ["Closed(ProtocolError)"]
        );
    }

    #[test]
    fn non_200_on_m6_closes_with_protocol_error() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitSetupReply, &mut trace);
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(response(454, 2, &[])),
                6
            ),
            ["Closed(ProtocolError)"]
        );
    }

    #[test]
    fn non_200_on_m2_closes_with_protocol_error() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM2Reply, &mut trace);
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(response(500, 1, &[])),
                2
            ),
            ["Closed(ProtocolError)"]
        );
    }

    #[test]
    fn m6_reply_without_or_with_a_bad_session_closes() {
        let bad_sessions = [
            // No Session header at all.
            vec![("Transport", "RTP/AVP/UDP;unicast")],
            // A session id outside the session-id set.
            vec![("Session", "bad id;timeout=30")],
            // A timeout of zero is not a timeout.
            vec![("Session", "12345678;timeout=0")],
        ];
        for headers in bad_sessions {
            let mut trace = Trace::default();
            let mut sink = sink_in(State::AwaitSetupReply, &mut trace);
            let reply = response(200, 2, &headers);
            assert_eq!(
                run(&mut sink, &mut trace, Input::Message(reply), 6),
                ["Closed(ProtocolError)"],
                "{headers:?}"
            );
        }
    }

    #[test]
    fn m6_reply_with_a_transport_we_cannot_parse_still_reaches_playing() {
        // The sink ignores the source's Transport, so a value TransportHeader
        // cannot read (no `unicast`, too many fields, junk) is not a reason to
        // end the session. The message parser's limits still apply to it.
        let transports = [
            "RTP/AVP/TCP;interleaved",
            "RTP/AVP/UDP",
            "RTP/AVP/UDP;multicast;destination=239.1.1.1;port=5000-5001;ttl=3;a;b;c;d;e;f",
            "garbage;;=;\"",
        ];
        for transport in transports {
            let mut trace = Trace::default();
            let mut sink = sink_in(State::AwaitSetupReply, &mut trace);
            let reply = response(
                200,
                2,
                &[("Session", "12345678;timeout=30"), ("Transport", transport)],
            );
            assert_eq!(
                run(&mut sink, &mut trace, Input::Message(reply), 6),
                [
                    "Prepare",
                    "PLAY rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 3|Session: 12345678||",
                    "Start",
                ],
                "{transport}"
            );
            assert!(run(&mut sink, &mut trace, Input::Message(ok(3)), 7).is_empty());
            assert_eq!(sink.state(), State::Playing, "{transport}");
        }
    }

    #[test]
    fn m6_reply_with_rtp_avp_transport_still_reaches_playing() {
        // GNOME Network Displays answers M6 with `RTP/AVP` and no `/UDP`. The sink
        // ignores the source's ports, so this must not end the session.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitSetupReply, &mut trace);
        let reply = response(
            200,
            2,
            &[
                ("Session", "12345678;timeout=30"),
                (
                    "Transport",
                    "RTP/AVP;unicast;client_port=19000;server_port=5000;ssrc=1A2B3C4D;mode=\"PLAY\"",
                ),
            ],
        );
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(reply), 6),
            [
                "Prepare",
                "PLAY rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 3|Session: 12345678||",
                "Start",
            ]
        );
        assert!(run(&mut sink, &mut trace, Input::Message(ok(3)), 7).is_empty());
        assert_eq!(sink.state(), State::Playing);
    }

    #[test]
    fn m1_timeout_closes_the_session_at_ten_seconds() {
        let mut sink = Sink::new(cfg(), at(0));
        assert_eq!(sink.next_deadline(), Some(at(10_000)));
        assert!(sink.handle(Input::Tick, at(9_999)).is_empty());
        let outs = sink.handle(Input::Tick, at(10_000));
        assert_eq!(text(&outs), ["Closed(Timeout)"]);
        assert_eq!(sink.next_deadline(), None);
    }

    #[test]
    fn negotiation_timeout_counts_from_the_last_source_message() {
        let mut trace = Trace::default();
        // The source's M2 reply came in at 2 ms, so the deadline is 10 s after that.
        let mut sink = sink_in(State::AwaitM3, &mut trace);
        assert_eq!(sink.next_deadline(), Some(at(2 + 10_000)));
        assert!(run(&mut sink, &mut trace, Input::Tick, 10_001).is_empty());
        assert_eq!(
            run(&mut sink, &mut trace, Input::Tick, 10_002),
            ["Closed(Timeout)"]
        );
    }

    #[test]
    fn reply_timeout_on_our_m2_closes_after_the_response_timeout() {
        let mut trace = Trace::default();
        // M2 went out at 1 ms, so its reply is due 5 s later.
        let mut sink = sink_in(State::AwaitM2Reply, &mut trace);
        assert_eq!(sink.next_deadline(), Some(at(1 + 5_000)));
        assert!(run(&mut sink, &mut trace, Input::Tick, 5_000).is_empty());
        assert_eq!(
            run(&mut sink, &mut trace, Input::Tick, 5_001),
            ["Closed(Timeout)"]
        );
    }

    #[test]
    fn reply_timeout_on_our_m6_closes() {
        let mut trace = Trace::default();
        // The M5 SETUP trigger came in at 5 ms, so M6's reply is due at 5005 ms.
        let mut sink = sink_in(State::AwaitSetupReply, &mut trace);
        assert!(run(&mut sink, &mut trace, Input::Tick, 5_004).is_empty());
        assert_eq!(
            run(&mut sink, &mut trace, Input::Tick, 5_005),
            ["Closed(Timeout)"]
        );
    }

    #[test]
    fn teardown_without_a_reply_closes_with_teardown_reason() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        // Our requests so far: M2 (1), M6 (2), M7 (3). TEARDOWN is 4.
        assert_eq!(
            run(&mut sink, &mut trace, Input::Close, 20),
            [
                "Stop",
                "TEARDOWN rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 4|Session: 12345678||",
            ]
        );
        assert_eq!(sink.next_deadline(), Some(at(20 + 5_000)));
        assert!(run(&mut sink, &mut trace, Input::Tick, 5_019).is_empty());
        assert_eq!(
            run(&mut sink, &mut trace, Input::Tick, 5_020),
            ["Closed(Teardown)"]
        );
        assert_eq!((trace.prepares, trace.stops, trace.closes), (1, 1, 1));
    }

    #[test]
    fn keep_alive_deadline_closes_a_silent_source() {
        // Mutation target: removing the keep-alive deadline fails this test.
        // The last source message was at 7 ms and the session timeout is 30 s,
        // so the source is dropped 5 s after that: at 35007 ms.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        assert_eq!(sink.next_deadline(), Some(at(7 + 35_000)));
        assert!(run(&mut sink, &mut trace, Input::Tick, 35_006).is_empty());
        assert_eq!(
            run(&mut sink, &mut trace, Input::Tick, 35_007),
            ["Stop", "Closed(Timeout)"]
        );
        assert_eq!((trace.prepares, trace.stops, trace.closes), (1, 1, 1));
    }

    #[test]
    fn keep_alive_is_refreshed_by_each_source_request() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(keep_alive(5)), 20_000),
            ["RTSP/1.0 200 OK|CSeq: 5||"]
        );
        assert_eq!(sink.next_deadline(), Some(at(20_000 + 35_000)));
        assert!(run(&mut sink, &mut trace, Input::Tick, 54_999).is_empty());
        assert_eq!(
            run(&mut sink, &mut trace, Input::Tick, 55_000),
            ["Stop", "Closed(Timeout)"]
        );
    }

    #[test]
    fn setup_deadline_ends_a_slow_negotiation_at_thirty_seconds() {
        // The source sends a keep-alive every 9 s, so the 10 s negotiation timeout
        // never fires. The whole-setup deadline still ends it at 30 s.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM4, &mut trace);
        for (cseq, ms) in [(10, 9_000), (11, 18_000), (12, 27_000)] {
            assert_eq!(
                run(&mut sink, &mut trace, Input::Message(keep_alive(cseq)), ms),
                [format!("RTSP/1.0 200 OK|CSeq: {cseq}||")]
            );
        }
        assert_eq!(sink.next_deadline(), Some(at(30_000)));
        assert!(run(&mut sink, &mut trace, Input::Tick, 29_999).is_empty());
        assert_eq!(
            run(&mut sink, &mut trace, Input::Tick, 30_000),
            ["Closed(Timeout)"]
        );
        assert_eq!(sink.state(), State::Closed);
    }

    #[test]
    fn setup_deadline_is_not_kept_after_playing() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        // Only the keep-alive clock applies now: no deadline at 30 s.
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(keep_alive(9)), 20_000),
            ["RTSP/1.0 200 OK|CSeq: 9||"]
        );
        assert!(run(&mut sink, &mut trace, Input::Tick, 31_000).is_empty());
        assert_eq!(sink.state(), State::Playing);
        assert_ne!(sink.next_deadline(), Some(at(30_000)));
    }

    #[test]
    fn teardown_started_near_the_setup_deadline_keeps_its_own_reply_window() {
        // Reaching AwaitPlayReply at 28 s, just before the deadline, with PLAY
        // not yet answered. Our TEARDOWN goes out at 29.5 s: the 30 s deadline
        // must not cut it short, and its own 5 s reply window ends it.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitTrigger, &mut trace);
        for (cseq, ms) in [(10, 9_000), (11, 18_000), (12, 27_000)] {
            run(&mut sink, &mut trace, Input::Message(keep_alive(cseq)), ms);
        }
        let setup = run(
            &mut sink,
            &mut trace,
            Input::Message(trigger(13, "SETUP")),
            28_000,
        );
        assert_eq!(setup.len(), 2, "{setup:?}");
        run(&mut sink, &mut trace, Input::Message(m6_ok(2)), 28_500);
        assert_eq!(sink.state(), State::AwaitPlayReply);
        run(&mut sink, &mut trace, Input::Close, 29_500);
        assert_eq!(sink.state(), State::TearingDown);
        assert!(run(&mut sink, &mut trace, Input::Tick, 30_000).is_empty());
        assert_eq!(sink.state(), State::TearingDown);
        assert_eq!(
            run(&mut sink, &mut trace, Input::Tick, 34_500),
            ["Closed(Teardown)"]
        );
    }

    #[test]
    fn session_timeout_from_m6_is_clamped_to_ten_to_three_hundred_seconds() {
        for (asked, secs) in [(5u64, 10u64), (30, 30), (9_999, 300)] {
            let mut trace = Trace::default();
            let mut sink = sink_in(State::AwaitSetupReply, &mut trace);
            let session = format!("12345678;timeout={asked}");
            let reply = response(200, 2, &[("Session", session.as_str())]);
            run(&mut sink, &mut trace, Input::Message(reply), 6);
            run(&mut sink, &mut trace, Input::Message(ok(3)), 7);
            assert_eq!(sink.state(), State::Playing);
            assert_eq!(
                sink.next_deadline(),
                Some(at(7 + (secs + 5) * 1_000)),
                "asked {asked}"
            );
        }
    }

    #[test]
    fn setup_play_pause_are_refused_while_the_wrong_state_or_a_request_is_pending() {
        let mut trace = Trace::default();
        // A request is pending (our M2), so no trigger is valid.
        let mut sink = sink_in(State::AwaitM2Reply, &mut trace);
        for name in ["SETUP", "PLAY", "PAUSE"] {
            assert_eq!(
                run(&mut sink, &mut trace, Input::Message(trigger(4, name)), 2),
                ["RTSP/1.0 455 Method Not Valid in This State|CSeq: 4||"],
                "{name}"
            );
        }
        assert_eq!(sink.state(), State::AwaitM2Reply);
        // The pending M2 is still matched by its CSeq.
        assert!(run(&mut sink, &mut trace, Input::Message(ok(1)), 3).is_empty());
        assert_eq!(sink.state(), State::AwaitM3);

        // Each sink gets its own trace, since the invariants are per session.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM3, &mut trace);
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(trigger(4, "SETUP")),
                3
            ),
            ["RTSP/1.0 455 Method Not Valid in This State|CSeq: 4||"]
        );
        assert_eq!(sink.state(), State::AwaitM3);

        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(trigger(8, "PLAY")), 8),
            ["RTSP/1.0 455 Method Not Valid in This State|CSeq: 8||"]
        );
        assert_eq!(sink.state(), State::Playing);

        let mut trace = Trace::default();
        let mut sink = sink_in(State::Paused, &mut trace);
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(trigger(8, "PAUSE")),
                10
            ),
            ["RTSP/1.0 455 Method Not Valid in This State|CSeq: 8||"]
        );
        assert_eq!(sink.state(), State::Paused);
    }

    #[test]
    fn teardown_trigger_without_a_session_closes_at_once() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitTrigger, &mut trace);
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(trigger(5, "TEARDOWN")),
                5
            ),
            ["RTSP/1.0 200 OK|CSeq: 5||", "Closed(Teardown)"]
        );
        // Valid even with a request pending: the M2 is abandoned with the session.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM2Reply, &mut trace);
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(trigger(4, "TEARDOWN")),
                2
            ),
            ["RTSP/1.0 200 OK|CSeq: 4||", "Closed(Teardown)"]
        );
    }

    #[test]
    fn teardown_trigger_emits_stop_exactly_once() {
        // Mutation target: a `stop_media` that keeps its flag set emits `Stop`
        // again when the TEARDOWN reply closes, and this test fails.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(trigger(4, "TEARDOWN")),
                8
            ),
            [
                "RTSP/1.0 200 OK|CSeq: 4||",
                "Stop",
                "TEARDOWN rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 4|Session: 12345678||",
            ]
        );
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(ok(4)), 9),
            ["Closed(Teardown)"]
        );
        assert_eq!((trace.prepares, trace.stops, trace.closes), (1, 1, 1));
    }

    #[test]
    fn source_sent_setup_play_pause_and_options_are_refused_after_m1() {
        for method in [Method::Options, Method::Setup, Method::Play, Method::Pause] {
            let mut trace = Trace::default();
            let mut sink = sink_in(State::Playing, &mut trace);
            let req = request(method, "rtsp://localhost/wfd1.0", 8, &[], "");
            assert_eq!(
                run(&mut sink, &mut trace, Input::Message(req), 8),
                ["RTSP/1.0 455 Method Not Valid in This State|CSeq: 8||"],
                "{method}"
            );
            assert_eq!(sink.state(), State::Playing);
        }
    }

    #[test]
    fn source_teardown_in_a_session_is_answered_and_closes_once() {
        let teardown = |cseq| {
            Input::Message(request(
                Method::Teardown,
                "rtsp://localhost/wfd1.0",
                cseq,
                &[],
                "",
            ))
        };
        // Once M6 has a session: the media stops once, then the session closes.
        for state in [State::AwaitPlayReply, State::Playing, State::Paused] {
            let mut trace = Trace::default();
            let mut sink = sink_in(state, &mut trace);
            assert_eq!(
                run(&mut sink, &mut trace, teardown(8), 8),
                ["RTSP/1.0 200 OK|CSeq: 8||", "Stop", "Closed(Teardown)"],
                "{state:?}"
            );
            assert_eq!(sink.state(), State::Closed, "{state:?}");
            assert_eq!((trace.prepares, trace.stops, trace.closes), (1, 1, 1));
        }
        // Our own TEARDOWN is already in flight, so the media has stopped: no second Stop.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        run(&mut sink, &mut trace, Input::Close, 8);
        assert_eq!(
            run(&mut sink, &mut trace, teardown(9), 9),
            ["RTSP/1.0 200 OK|CSeq: 9||", "Closed(Teardown)"]
        );
        assert_eq!((trace.prepares, trace.stops, trace.closes), (1, 1, 1));
        // Before M6 there is no session to end: refused as before, and it stays open.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitTrigger, &mut trace);
        assert_eq!(
            run(&mut sink, &mut trace, teardown(8), 8),
            ["RTSP/1.0 455 Method Not Valid in This State|CSeq: 8||"]
        );
        assert_eq!(sink.state(), State::AwaitTrigger);
    }

    #[test]
    fn unknown_method_gets_501_and_changes_nothing() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM3, &mut trace);
        let unknown = Message::Request(Request {
            method: MethodToken::Unknown("DESCRIBE".to_owned()),
            uri: Uri::new("rtsp://localhost/wfd1.0").unwrap(),
            cseq: 2,
            headers: Headers::new(),
            body: Vec::new(),
        });
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(unknown), 3),
            ["RTSP/1.0 501 Not Implemented|CSeq: 2||"]
        );
        assert_eq!(sink.state(), State::AwaitM3);
    }

    #[test]
    fn anything_but_m1_first_is_refused_with_455_and_closes() {
        let firsts = [
            (keep_alive(1), 1),
            (m3(), 2),
            (m4(1, M4_1080P60), 1),
            (trigger(1, "SETUP"), 1),
        ];
        for (first, cseq) in firsts {
            let mut trace = Trace::default();
            let mut sink = Sink::new(cfg(), at(0));
            assert_eq!(
                run(&mut sink, &mut trace, Input::Message(first), 1),
                [
                    format!("RTSP/1.0 455 Method Not Valid in This State|CSeq: {cseq}||"),
                    "Closed(ProtocolError)".to_owned(),
                ],
                "cseq {cseq}"
            );
        }
    }

    #[test]
    fn close_before_any_session_is_local() {
        for state in [
            State::AwaitM1,
            State::AwaitM2Reply,
            State::AwaitM3,
            State::AwaitM4,
            State::AwaitTrigger,
            State::AwaitSetupReply,
        ] {
            let mut trace = Trace::default();
            let mut sink = sink_in(state, &mut trace);
            assert_eq!(
                run(&mut sink, &mut trace, Input::Close, 30),
                ["Closed(LocalClose)"],
                "{state:?}"
            );
        }
    }

    #[test]
    fn malformed_get_parameter_body_is_451_and_closes() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM2Reply, &mut trace);
        let bad = request(
            Method::GetParameter,
            "rtsp://localhost/wfd1.0",
            2,
            &[],
            "wfd_a: 1\r\n",
        );
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(bad), 2),
            [
                "RTSP/1.0 451 Parameter Not Understood|CSeq: 2||",
                "Closed(ProtocolError)",
            ]
        );
    }

    #[test]
    fn malformed_set_parameter_body_and_unknown_trigger_value_are_451_and_close() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM4, &mut trace);
        let bad = request(
            Method::SetParameter,
            "rtsp://localhost/wfd1.0",
            3,
            &[],
            "wfd_a 1\r\n",
        );
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(bad), 4),
            [
                "RTSP/1.0 451 Parameter Not Understood|CSeq: 3||",
                "Closed(ProtocolError)",
            ]
        );

        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitTrigger, &mut trace);
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(trigger(5, "FOO")), 5),
            [
                "RTSP/1.0 451 Parameter Not Understood|CSeq: 5||",
                "Closed(ProtocolError)",
            ]
        );
    }

    #[test]
    fn m4_before_m3_is_refused_without_closing() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM3, &mut trace);
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(m4(3, M4_1080P60)), 3),
            ["RTSP/1.0 455 Method Not Valid in This State|CSeq: 3||"]
        );
        assert_eq!(sink.state(), State::AwaitM3);
    }

    #[test]
    fn m3_sent_before_our_m2_reply_still_leads_to_m4() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM2Reply, &mut trace);
        let outs = run(&mut sink, &mut trace, Input::Message(m3()), 2);
        assert_eq!(outs.len(), 1);
        assert!(outs[0].starts_with("RTSP/1.0 200 OK|CSeq: 2|"), "{outs:?}");
        assert_eq!(sink.state(), State::AwaitM4);
        // The late M2 reply must not move the state back to AwaitM3.
        assert!(run(&mut sink, &mut trace, Input::Message(ok(1)), 3).is_empty());
        assert_eq!(sink.state(), State::AwaitM4);
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(m4(3, M4_1080P60)), 4),
            ["RTSP/1.0 200 OK|CSeq: 3||"]
        );
        assert_eq!(sink.state(), State::AwaitTrigger);
    }

    #[test]
    fn m4_and_setup_in_one_set_parameter_get_one_reply_and_send_m6() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM4, &mut trace);
        let body = format!("{M4_1080P60}wfd_trigger_method: SETUP\r\n");
        let outs = run(&mut sink, &mut trace, Input::Message(m4(3, &body)), 4);
        // M4 is applied, then SETUP: one 200 for the message, then M6. No Prepare yet.
        assert_eq!(outs.len(), 2, "{outs:?}");
        assert_eq!(outs[0], "RTSP/1.0 200 OK|CSeq: 3||");
        assert!(
            outs[1].starts_with("SETUP rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 2|"),
            "{outs:?}"
        );
        assert_eq!(sink.state(), State::AwaitSetupReply);
        assert_eq!(trace.prepares, 0);
    }

    #[test]
    fn m4_with_a_trigger_refused_in_its_state_changes_nothing() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM4, &mut trace);
        // PLAY needs a paused session. The M4 in the same message is not applied.
        let body = format!("{M4_1080P60}wfd_trigger_method: PLAY\r\n");
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(m4(3, &body)), 4),
            ["RTSP/1.0 455 Method Not Valid in This State|CSeq: 3||"]
        );
        assert_eq!(sink.state(), State::AwaitM4);
        // Still no selection, so SETUP is still refused.
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(trigger(4, "SETUP")),
                5
            ),
            ["RTSP/1.0 455 Method Not Valid in This State|CSeq: 4||"]
        );
        assert_eq!(sink.state(), State::AwaitM4);
        assert_eq!(trace.prepares, 0);
    }

    #[test]
    fn invalid_m4_with_a_trigger_closes_as_m4_alone_does() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM4, &mut trace);
        let hdcp = M4_1080P60.replace(
            "wfd_content_protection: none",
            "wfd_content_protection: HDCP2.1 port=5000",
        );
        let body = format!("{hdcp}wfd_trigger_method: SETUP\r\n");
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(m4(3, &body)), 4),
            [
                "RTSP/1.0 451 Parameter Not Understood|CSeq: 3||",
                "Closed(Rejected)",
            ]
        );
        assert_eq!(trace.prepares, 0);
        assert_eq!(trace.stops, 0);
    }

    #[test]
    fn m4_with_pause_while_playing_reconfigures_then_pauses_with_one_reply() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        // M4 to 720p first (a Reconfigure), then PAUSE, with one 200 for CSeq 8.
        let body = format!("{M4_720P60}wfd_trigger_method: PAUSE\r\n");
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(m4(8, &body)), 13),
            [
                "RTSP/1.0 200 OK|CSeq: 8||",
                "Reconfigure(1280x720)",
                "PAUSE rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 4|Session: 12345678||",
                "Pause",
            ]
        );
        assert_eq!(sink.state(), State::Paused);
    }

    #[test]
    fn teardown_trigger_wins_over_the_m4_sent_with_it() {
        let body = format!("{M4_720P60}wfd_trigger_method: TEARDOWN\r\n");

        // Playing: no Reconfigure just before the media stops.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        let outs = run(&mut sink, &mut trace, Input::Message(m4(8, &body)), 13);
        assert_eq!(outs[0], "RTSP/1.0 200 OK|CSeq: 8||");
        assert!(
            !outs.iter().any(|o| o.starts_with("Reconfigure")),
            "{outs:?}"
        );
        assert_eq!(sink.state(), State::TearingDown);

        // PLAY still unanswered: TEARDOWN is accepted, as it is on its own.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitPlayReply, &mut trace);
        let outs = run(&mut sink, &mut trace, Input::Message(m4(8, &body)), 13);
        assert_eq!(outs[0], "RTSP/1.0 200 OK|CSeq: 8||");
        assert_eq!(sink.state(), State::TearingDown);
    }

    #[test]
    fn source_teardown_is_refused_while_setup_is_unanswered() {
        // M6 is sent but there is no session yet.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitSetupReply, &mut trace);
        let outs = run(
            &mut sink,
            &mut trace,
            Input::Message(request(Method::Teardown, "rtsp://x/", 9, &[], "")),
            13,
        );
        assert_eq!(
            outs,
            ["RTSP/1.0 455 Method Not Valid in This State|CSeq: 9||"]
        );
        assert_eq!(sink.state(), State::AwaitSetupReply);
    }

    #[test]
    fn identical_m4_while_playing_does_not_reconfigure() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(m4(8, M4_1080P60)), 8),
            ["RTSP/1.0 200 OK|CSeq: 8||"]
        );
    }

    #[test]
    fn idr_requests_are_sent_only_while_playing_and_at_most_once_a_second() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitTrigger, &mut trace);
        assert!(run(&mut sink, &mut trace, Input::RequestIdr, 5).is_empty());

        let mut sink = sink_in(State::Playing, &mut trace);
        // Our next CSeq after M2, M6 and M7 is 4.
        let idr = "SET_PARAMETER rtsp://localhost/wfd1.0 RTSP/1.0|CSeq: 4|Session: 12345678|Content-Type: text/parameters|Content-Length: 17||wfd_idr_request|";
        assert_eq!(
            run(&mut sink, &mut trace, Input::RequestIdr, 8),
            [idr.to_owned()]
        );
        // Still pending, so no second request.
        assert!(run(&mut sink, &mut trace, Input::RequestIdr, 9).is_empty());
        assert!(run(&mut sink, &mut trace, Input::Message(ok(4)), 10).is_empty());
        // Within one second of the last request: refused.
        assert!(run(&mut sink, &mut trace, Input::RequestIdr, 500).is_empty());
        assert!(run(&mut sink, &mut trace, Input::RequestIdr, 1_007).is_empty());
        // Exactly one second on: sent again, with CSeq 5.
        assert_eq!(
            run(&mut sink, &mut trace, Input::RequestIdr, 1_008),
            [idr.replace("CSeq: 4", "CSeq: 5")]
        );
        // The reply is only matched: a non-200 does not end the session.
        assert!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(response(500, 5, &[])),
                1_009
            )
            .is_empty()
        );
        assert_eq!(sink.state(), State::Playing);
    }
    /// Every input kind, with messages valid, invalid and unknown in some state.
    pub(crate) fn every_input() -> Vec<Input> {
        let unknown = Message::Request(Request {
            method: MethodToken::Unknown("DESCRIBE".to_owned()),
            uri: Uri::new("rtsp://localhost/wfd1.0").unwrap(),
            cseq: 9,
            headers: Headers::new(),
            body: Vec::new(),
        });
        let mut inputs = vec![
            Input::Message(m1()),
            Input::Message(request(Method::Options, "*", 9, &[], "")),
            Input::Message(keep_alive(9)),
            Input::Message(m3()),
            Input::Message(m4(9, M4_1080P60)),
            Input::Message(m4(9, "wfd_bad 1\r\n")),
            Input::Message(request(
                Method::Setup,
                "rtsp://localhost/wfd1.0",
                9,
                &[],
                "",
            )),
            Input::Message(request(
                Method::Teardown,
                "rtsp://localhost/wfd1.0",
                9,
                &[],
                "",
            )),
            Input::Message(unknown),
            Input::Message(trigger(9, "SETUP")),
            Input::Message(trigger(9, "PLAY")),
            Input::Message(trigger(9, "PAUSE")),
            Input::Message(trigger(9, "TEARDOWN")),
            Input::Message(m6_ok(9)),
            Input::Message(response(454, 9, &[])),
            Input::Tick,
            Input::Close,
            Input::RequestIdr,
            Input::TransportClosed,
        ];
        for cseq in 1..=6 {
            inputs.push(Input::Message(ok(cseq)));
        }
        inputs
    }

    /// Every state, with every input at two times: soon, and past every timer.
    /// Each run checks the invariants. A closed sink then gets every input again,
    /// and each must yield nothing.
    #[test]
    fn every_state_meets_every_input_and_the_invariants_hold() {
        for state in ALL_STATES {
            for input in every_input() {
                for ms in [20u64, 60_000] {
                    let mut trace = Trace::default();
                    let mut sink = sink_in(state, &mut trace);
                    let outs = sink.handle(input.clone(), at(ms));
                    trace.observe(&outs);
                    if sink.state() == State::Closed {
                        for later in every_input() {
                            let late = sink.handle(later.clone(), at(ms + 1));
                            assert!(late.is_empty(), "{state:?}, {input:?}, then {later:?}");
                        }
                        assert_eq!(sink.next_deadline(), None, "{state:?}, {input:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn close_at_every_state_ends_the_session_once() {
        for state in ALL_STATES {
            let mut trace = Trace::default();
            let mut sink = sink_in(state, &mut trace);
            let outs = run(&mut sink, &mut trace, Input::Close, 30);
            match state {
                State::Closed | State::TearingDown => assert!(outs.is_empty(), "{state:?}"),
                State::AwaitPlayReply | State::Playing | State::Paused => {
                    // A session exists: TEARDOWN goes out, the media stops, and the
                    // session waits for the reply until its deadline.
                    assert_eq!(sink.state(), State::TearingDown, "{state:?}");
                    assert!(outs.contains(&"Stop".to_owned()), "{state:?}");
                    assert!(outs.iter().any(|o| o.starts_with("TEARDOWN ")), "{state:?}");
                    assert_eq!(
                        run(&mut sink, &mut trace, Input::Tick, 5_030),
                        ["Closed(Teardown)"],
                        "{state:?}"
                    );
                }
                _ => assert_eq!(outs, ["Closed(LocalClose)"], "{state:?}"),
            }
            // Mid-teardown a second Close changes nothing, so the session is still open.
            if state != State::TearingDown {
                assert_eq!(sink.state(), State::Closed, "{state:?}");
                assert_eq!(trace.closes, 1, "{state:?}");
            }
        }
    }

    #[test]
    fn transport_closed_at_every_state_closes_with_stop_only_if_prepared() {
        for state in ALL_STATES {
            let expected: Vec<&str> = match state {
                // Already stopped when the teardown began.
                State::TearingDown => vec!["Closed(TransportClosed)"],
                State::Closed => vec![],
                // Prepared, so the media is stopped first.
                State::AwaitPlayReply | State::Playing | State::Paused => {
                    vec!["Stop", "Closed(TransportClosed)"]
                }
                _ => vec!["Closed(TransportClosed)"],
            };
            let mut trace = Trace::default();
            let mut sink = sink_in(state, &mut trace);
            assert_eq!(
                run(&mut sink, &mut trace, Input::TransportClosed, 30),
                expected,
                "{state:?}"
            );
            assert_eq!(sink.next_deadline(), None, "{state:?}");
        }
    }

    #[test]
    fn trigger_is_refused_while_a_request_is_pending_even_in_a_valid_state() {
        // Mutation target: dropping the `in_flight.is_none()` check accepts the PAUSE.
        // Playing is the right state for PAUSE, so only the pending IDR refuses it.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        // Our IDR request is CSeq 4 and is still in flight.
        assert_eq!(run(&mut sink, &mut trace, Input::RequestIdr, 8).len(), 1);
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(trigger(5, "PAUSE")),
                9
            ),
            ["RTSP/1.0 455 Method Not Valid in This State|CSeq: 5||"]
        );
        assert_eq!(sink.state(), State::Playing);
    }

    #[test]
    fn a_late_message_is_refused_by_its_deadline_not_only_by_a_tick() {
        // Mutation target: checking deadlines only on `Tick` lets these late replies through.
        let mut trace = Trace::default();
        // The source's M2 reply came in at 2 ms, so its M3 is due at 10002 ms.
        let mut sink = sink_in(State::AwaitM3, &mut trace);
        assert_eq!(sink.next_deadline(), Some(at(2 + 10_000)));
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(m3()), 10_002),
            ["Closed(Timeout)"]
        );

        // Our M2 went out at 1 ms, so its reply is due at 5001 ms.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitM2Reply, &mut trace);
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(ok(1)), 5_001),
            ["Closed(Timeout)"]
        );
    }

    #[test]
    fn non_200_on_play_closes_with_protocol_error() {
        // Mutation target: accepting any status for PLAY lets the session start.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitPlayReply, &mut trace);
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(response(500, 3, &[])),
                7
            ),
            ["Stop", "Closed(ProtocolError)"]
        );
        assert_eq!((trace.prepares, trace.stops, trace.closes), (1, 1, 1));
    }

    #[test]
    fn non_200_on_pause_closes_with_protocol_error() {
        // Mutation target: accepting any status for PAUSE keeps the session going.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        // Our PAUSE is CSeq 4, the next one after M2, M6 and M7.
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(trigger(6, "PAUSE")),
                8
            ),
            [
                "RTSP/1.0 200 OK|CSeq: 6||",
                "PAUSE rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 4|Session: 12345678||",
                "Pause",
            ]
        );
        assert_eq!(
            run(
                &mut sink,
                &mut trace,
                Input::Message(response(500, 4, &[])),
                9
            ),
            ["Stop", "Closed(ProtocolError)"]
        );
        assert_eq!((trace.prepares, trace.stops, trace.closes), (1, 1, 1));
    }

    #[test]
    fn idr_is_not_requested_while_paused() {
        // Mutation target: letting Paused ask for an IDR sends a request nobody wants.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Paused, &mut trace);
        assert!(run(&mut sink, &mut trace, Input::RequestIdr, 20).is_empty());
        assert_eq!(sink.state(), State::Paused);
    }

    #[test]
    fn late_idr_reply_during_teardown_is_ignored() {
        // Mutation target: without `superseded`, the late IDR reply closes ProtocolError.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        // Our IDR is CSeq 4 and still in flight when the local side closes.
        assert_eq!(run(&mut sink, &mut trace, Input::RequestIdr, 8).len(), 1);
        assert_eq!(
            run(&mut sink, &mut trace, Input::Close, 9),
            [
                "Stop",
                "TEARDOWN rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 5|Session: 12345678||",
            ]
        );
        assert!(run(&mut sink, &mut trace, Input::Message(ok(4)), 10).is_empty());
        assert_eq!(sink.state(), State::TearingDown);
        // Only one late reply is excused: a second copy is a protocol error.
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(ok(4)), 11),
            ["Closed(ProtocolError)"]
        );
    }

    #[test]
    fn late_play_reply_during_teardown_is_ignored_and_does_not_start_playing() {
        // Mutation target: without `superseded`, the late PLAY reply closes ProtocolError.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::AwaitPlayReply, &mut trace);
        // PLAY is CSeq 3. Closing sends TEARDOWN as CSeq 4.
        assert_eq!(
            run(&mut sink, &mut trace, Input::Close, 8),
            [
                "Stop",
                "TEARDOWN rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 4|Session: 12345678||",
            ]
        );
        assert!(run(&mut sink, &mut trace, Input::Message(ok(3)), 9).is_empty());
        assert_eq!(sink.state(), State::TearingDown);
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(ok(4)), 10),
            ["Closed(Teardown)"]
        );
    }

    #[test]
    fn unknown_cseq_during_teardown_still_closes_with_protocol_error() {
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        assert_eq!(run(&mut sink, &mut trace, Input::Close, 8).len(), 2);
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(ok(99)), 9),
            ["Closed(ProtocolError)"]
        );
        assert_eq!((trace.prepares, trace.stops, trace.closes), (1, 1, 1));
    }

    #[test]
    fn nothing_reaches_the_media_side_after_stop() {
        // Mutation target: letting M4 reconfigure during TearingDown emits media after
        // `Stop`, and the check in `Trace::media` fails.
        let mut trace = Trace::default();
        let mut sink = sink_in(State::Playing, &mut trace);
        assert_eq!(
            run(&mut sink, &mut trace, Input::Close, 20),
            [
                "Stop",
                "TEARDOWN rtsp://192.168.173.1/wfd1.0/streamid=0 RTSP/1.0|CSeq: 4|Session: 12345678||",
            ]
        );
        assert_eq!(
            run(&mut sink, &mut trace, Input::Message(m4(6, M4_720P60)), 21),
            ["RTSP/1.0 455 Method Not Valid in This State|CSeq: 6||"]
        );
        assert!(run(&mut sink, &mut trace, Input::RequestIdr, 22).is_empty());
        assert_eq!(sink.state(), State::TearingDown);
    }
}
