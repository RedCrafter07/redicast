//! Single WFD parameter values: the ones a sink reads from the source, and the
//! ones it sends back in its own replies.
//!
//! Each `parse` is strict. It checks the whole value and refuses anything it
//! does not recognise, rather than guessing what a source meant. Keywords match
//! ASCII case-insensitively. Numbers are plain decimal digits. Each type's
//! `Display` writes the form we would send, so a parsed value reads back as the
//! same value.
//!
//! Sample values and token spellings come from the WFD spec and miraclecast.
//! They are marked `[verify]` where they are not checked against a capture.

use std::fmt;

use super::ParamError;
use super::num::{parse_dec_u16, parse_dec_u32};
use crate::rtsp::{MAX_LINE, SessionId, Uri};

/// The only transport the sink offers: RTP over UDP. Interleaved TCP is refused.
/// [verify]
const RTP_PROFILE_UDP: &str = "RTP/AVP/UDP";

/// A `Transport` profile with no lower transport. RFC 2326 section 12.39 makes
/// UDP the default, so this means the same as `RTP/AVP/UDP`. GNOME Network
/// Displays replies to M6 with it. [verify]
const RTP_PROFILE_AVP: &str = "RTP/AVP";

/// The scheme of a presentation URL, compared ignoring case.
const RTSP_SCHEME: &str = "rtsp://";

/// Longest decimal port. `65535` has five digits.
const PORT_DIGITS: usize = 5;

/// Longest decimal timeout we parse. `86400` has five digits.
const TIMEOUT_DIGITS: usize = 5;

/// Largest session timeout accepted, in seconds: one day. This is our own cap,
/// not a spec value. The session layer clamps the timeout it uses.
const MAX_TIMEOUT_SECS: u32 = 86_400;

/// Most `;`-separated fields in a `Transport` value, profile included. Our cap,
/// not a spec value. Unknown fields are skipped up to this count.
const MAX_TRANSPORT_FIELDS: usize = 8;

/// `wfd_client_rtp_ports`: the UDP ports the sink receives RTP on. The sample is
/// `RTP/AVP/UDP;unicast 1028 0 mode=play`. The second port is 0 when unused.
/// [verify]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientRtpPorts {
    pub rtp_port0: u16,
    pub rtp_port1: u16,
}

impl ClientRtpPorts {
    pub fn parse(text: &str) -> Result<Self, ParamError> {
        // The sample separates fields with spaces, and some sources use `;`, so
        // both separate. An empty field, from a doubled or trailing separator,
        // makes the count wrong and is refused.
        let fields: Vec<&str> = text.split([';', ' ']).collect();
        let [profile, unicast, port0, port1, mode] = fields.as_slice() else {
            return Err(ParamError::BadValue);
        };
        let shape_ok = profile.eq_ignore_ascii_case(RTP_PROFILE_UDP)
            && unicast.eq_ignore_ascii_case("unicast")
            && mode.eq_ignore_ascii_case("mode=play");
        if !shape_ok {
            return Err(ParamError::BadValue);
        }
        let rtp_port0 = parse_dec_u16(port0, PORT_DIGITS)?;
        // Port 0 is not a port, so the first port must be 1 to 65535.
        if rtp_port0 == 0 {
            return Err(ParamError::BadValue);
        }
        let rtp_port1 = parse_dec_u16(port1, PORT_DIGITS)?;
        Ok(Self {
            rtp_port0,
            rtp_port1,
        })
    }
}

impl fmt::Display for ClientRtpPorts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{RTP_PROFILE_UDP};unicast {} {} mode=play",
            self.rtp_port0, self.rtp_port1
        )
    }
}

/// `wfd_trigger_method`: the step the source asks the sink to take (M5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerMethod {
    Setup,
    Play,
    Pause,
    Teardown,
}

impl TriggerMethod {
    const ALL: [TriggerMethod; 4] = [
        TriggerMethod::Setup,
        TriggerMethod::Play,
        TriggerMethod::Pause,
        TriggerMethod::Teardown,
    ];

    /// The token on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            TriggerMethod::Setup => "SETUP",
            TriggerMethod::Play => "PLAY",
            TriggerMethod::Pause => "PAUSE",
            TriggerMethod::Teardown => "TEARDOWN",
        }
    }

    pub fn parse(text: &str) -> Result<Self, ParamError> {
        Self::ALL
            .into_iter()
            .find(|method| method.as_str().eq_ignore_ascii_case(text))
            .ok_or(ParamError::BadValue)
    }
}

impl fmt::Display for TriggerMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `wfd_presentation_URL`: where the source's stream is. The sample is
/// `rtsp://192.168.173.1/wfd1.0/streamid=0 none`, where the second URL is
/// `none` when there is no backup [verify].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentationUrl {
    pub url0: Uri,
    pub url1: Option<Uri>,
}

impl PresentationUrl {
    pub fn parse(text: &str) -> Result<Self, ParamError> {
        // Exactly one space separates the two URLs. The second URL can then not
        // hold a space, so an extra token fails the URI check.
        let (first, second) = text.split_once(' ').ok_or(ParamError::BadValue)?;
        let url0 = parse_rtsp_uri(first)?;
        let url1 = if second.eq_ignore_ascii_case("none") {
            None
        } else {
            Some(parse_rtsp_uri(second)?)
        };
        Ok(Self { url0, url1 })
    }
}

impl fmt::Display for PresentationUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.url0.as_str())?;
        match &self.url1 {
            Some(url1) => write!(f, " {}", url1.as_str()),
            None => f.write_str(" none"),
        }
    }
}

/// An `rtsp://` URI that is well formed. The error does not repeat the input,
/// so a hostile URL cannot end up in a log line through this error.
fn parse_rtsp_uri(text: &str) -> Result<Uri, ParamError> {
    let scheme_ok = text
        .get(..RTSP_SCHEME.len())
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case(RTSP_SCHEME));
    // A bare scheme with no host is not a URI.
    if !scheme_ok || text.len() == RTSP_SCHEME.len() {
        return Err(ParamError::BadValue);
    }
    Uri::new(text).map_err(|_| ParamError::BadValue)
}

/// `wfd_content_protection`. The sink does not do HDCP, so `Other` is refused
/// later, in negotiation, not here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentProtection {
    /// The source sends `none`.
    None,
    /// Any other well-formed value. Its text is not kept, so it cannot be logged.
    Other,
}

impl ContentProtection {
    pub fn parse(text: &str) -> Result<Self, ParamError> {
        let printable = text.bytes().all(|b| (0x20..=0x7e).contains(&b));
        let well_formed = !text.is_empty()
            && text.len() <= MAX_LINE
            && printable
            && !text.starts_with(' ')
            && !text.ends_with(' ');
        if !well_formed {
            return Err(ParamError::BadValue);
        }
        if text.eq_ignore_ascii_case("none") {
            Ok(ContentProtection::None)
        } else {
            Ok(ContentProtection::Other)
        }
    }
}

impl fmt::Display for ContentProtection {
    /// `Other` writes `other`, a placeholder that parses back to `Other`. The
    /// sink never sends a protection value of its own.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ContentProtection::None => f.write_str("none"),
            ContentProtection::Other => f.write_str("other"),
        }
    }
}

/// A `Session` header value: `id`, or `id;timeout=N`, with spaces allowed around
/// `;` and `=`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionHeader {
    pub id: SessionId,
    pub timeout: Option<u32>,
}

impl SessionHeader {
    pub fn parse(text: &str) -> Result<Self, ParamError> {
        let mut parts = text.split(';');
        let id_part = parts.next().ok_or(ParamError::BadValue)?;
        let timeout_part = parts.next();
        if parts.next().is_some() {
            return Err(ParamError::BadValue);
        }
        // Spaces before `;` are allowed. Without `;` the id must be the whole
        // value, so a trailing space there is refused.
        let id_text = match timeout_part {
            Some(_) => id_part.trim_end_matches(' '),
            None => id_part,
        };
        let id = SessionId::new(id_text).map_err(|_| ParamError::BadValue)?;
        let timeout = timeout_part.map(parse_timeout).transpose()?;
        Ok(Self { id, timeout })
    }
}

/// `timeout=N` with optional spaces around `=`, and nothing after the digits.
fn parse_timeout(part: &str) -> Result<u32, ParamError> {
    const KEY: &str = "timeout";
    let body = part.trim_start_matches(' ');
    let value = body
        .get(..KEY.len())
        .filter(|key| key.eq_ignore_ascii_case(KEY))
        .and_then(|_| body.get(KEY.len()..))
        .map(|rest| rest.trim_start_matches(' '))
        .and_then(|rest| rest.strip_prefix('='))
        .map(|rest| rest.trim_start_matches(' '))
        .ok_or(ParamError::BadValue)?;
    let secs = parse_dec_u32(value, TIMEOUT_DIGITS)?;
    if (1..=MAX_TIMEOUT_SECS).contains(&secs) {
        Ok(secs)
    } else {
        Err(ParamError::BadValue)
    }
}

impl fmt::Display for SessionHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.timeout {
            Some(secs) => write!(f, "{};timeout={secs}", self.id.as_str()),
            None => f.write_str(self.id.as_str()),
        }
    }
}

/// A `Transport` header. The session only writes it: the source's reply to our
/// SETUP is ignored, so parsing is for tests and fuzzing.
/// Ports are `first` or `first-second`. The profile may be `RTP/AVP/UDP` or
/// `RTP/AVP` (UDP by default). `RTP/AVP/TCP` is refused. The field names and the
/// `RTP/AVP/UDP;unicast;client_port=` form are [verify].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportHeader {
    pub client_port: Option<(u16, Option<u16>)>,
    pub server_port: Option<(u16, Option<u16>)>,
}

impl TransportHeader {
    pub fn parse(text: &str) -> Result<Self, ParamError> {
        if text.len() > MAX_LINE {
            return Err(ParamError::ValueTooLong);
        }
        let fields: Vec<&str> = text.split(';').collect();
        if fields.len() > MAX_TRANSPORT_FIELDS {
            return Err(ParamError::TooManyParams);
        }
        let (profile, rest) = fields.split_first().ok_or(ParamError::BadValue)?;
        let udp = profile.eq_ignore_ascii_case(RTP_PROFILE_UDP)
            || profile.eq_ignore_ascii_case(RTP_PROFILE_AVP);
        if !udp {
            return Err(ParamError::BadValue);
        }
        let mut unicast = false;
        let mut client_port = None;
        let mut server_port = None;
        for field in rest {
            // An empty field is a doubled or trailing `;`, not an unknown key.
            if field.is_empty() {
                return Err(ParamError::BadValue);
            }
            match field.split_once('=') {
                None => unicast |= field.eq_ignore_ascii_case("unicast"),
                Some((key, value)) if key.eq_ignore_ascii_case("client_port") => {
                    if client_port.is_some() {
                        return Err(ParamError::DuplicateParam);
                    }
                    client_port = Some(parse_port_range(value)?);
                }
                Some((key, value)) if key.eq_ignore_ascii_case("server_port") => {
                    if server_port.is_some() {
                        return Err(ParamError::DuplicateParam);
                    }
                    server_port = Some(parse_port_range(value)?);
                }
                // Other keys are ignored: sources send keys this sink does not use.
                Some(_) => {}
            }
        }
        if !unicast {
            return Err(ParamError::BadValue);
        }
        Ok(Self {
            client_port,
            server_port,
        })
    }

    /// Our M6 `Transport` value for a bound `client_port`: unicast RTP over UDP.
    /// The caller passes a bound port (1 to 65535). Port 0 would not parse back.
    pub fn request(client_port: u16) -> String {
        Self {
            client_port: Some((client_port, None)),
            server_port: None,
        }
        .to_string()
    }
}

impl fmt::Display for TransportHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{RTP_PROFILE_UDP};unicast")?;
        if let Some(ports) = self.client_port {
            f.write_str(";client_port=")?;
            write_port_range(f, ports)?;
        }
        if let Some(ports) = self.server_port {
            f.write_str(";server_port=")?;
            write_port_range(f, ports)?;
        }
        Ok(())
    }
}

/// `first` or `first-second`. A second port must be above the first.
fn parse_port_range(text: &str) -> Result<(u16, Option<u16>), ParamError> {
    match text.split_once('-') {
        None => Ok((parse_port(text)?, None)),
        Some((first, second)) => {
            let first = parse_port(first)?;
            let second = parse_port(second)?;
            if second > first {
                Ok((first, Some(second)))
            } else {
                Err(ParamError::BadValue)
            }
        }
    }
}

/// A port from 1 to 65535, digits only.
fn parse_port(text: &str) -> Result<u16, ParamError> {
    let port = parse_dec_u16(text, PORT_DIGITS)?;
    if port == 0 {
        Err(ParamError::BadValue)
    } else {
        Ok(port)
    }
}

fn write_port_range(f: &mut fmt::Formatter<'_>, ports: (u16, Option<u16>)) -> fmt::Result {
    let (first, second) = ports;
    match second {
        Some(second) => write!(f, "{first}-{second}"),
        None => write!(f, "{first}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtsp::MAX_URI;

    /// Every input must be refused, with its name in the failure message.
    fn all_rejected<T: fmt::Debug>(inputs: &[&str], parse: impl Fn(&str) -> Result<T, ParamError>) {
        for input in inputs {
            let result = parse(input);
            assert!(result.is_err(), "accepted {input:?} as {result:?}");
        }
    }

    fn session_id(text: &str) -> SessionId {
        SessionId::new(text).unwrap()
    }

    fn uri(text: &str) -> Uri {
        Uri::new(text).unwrap()
    }

    // ClientRtpPorts

    #[test]
    fn client_ports_parse_the_sample() {
        let ports = ClientRtpPorts::parse("RTP/AVP/UDP;unicast 1028 0 mode=play").unwrap();
        assert_eq!(ports.rtp_port0, 1028);
        assert_eq!(ports.rtp_port1, 0);
    }

    #[test]
    fn client_ports_accept_semicolons_and_any_case() {
        let ports = ClientRtpPorts::parse("rtp/avp/udp;UNICAST;19000;5000;MODE=PLAY").unwrap();
        assert_eq!(
            ports,
            ClientRtpPorts {
                rtp_port0: 19000,
                rtp_port1: 5000
            }
        );
    }

    #[test]
    fn client_ports_round_trip() {
        let sample = "RTP/AVP/UDP;unicast 1028 0 mode=play";
        assert_eq!(ClientRtpPorts::parse(sample).unwrap().to_string(), sample);
        for (port0, port1) in [(1, 0), (1028, 0), (65535, 65535), (19000, 1)] {
            let ports = ClientRtpPorts {
                rtp_port0: port0,
                rtp_port1: port1,
            };
            assert_eq!(ClientRtpPorts::parse(&ports.to_string()), Ok(ports));
        }
    }

    #[test]
    fn client_ports_reject_port_zero() {
        // Port 0 is not a usable RTP port, so the first port can never be 0.
        assert_eq!(
            ClientRtpPorts::parse("RTP/AVP/UDP;unicast 0 0 mode=play"),
            Err(ParamError::BadValue)
        );
        assert_eq!(
            ClientRtpPorts::parse("RTP/AVP/UDP;unicast 00000 0 mode=play"),
            Err(ParamError::BadValue)
        );
    }

    #[test]
    fn client_ports_reject_bad_numbers() {
        for port in [
            "+80", "-1", "0x50", "65536", "123456", "", "8\n0", "\u{663}",
        ] {
            let text = format!("RTP/AVP/UDP;unicast {port} 0 mode=play");
            assert_eq!(
                ClientRtpPorts::parse(&text),
                Err(ParamError::BadNumber),
                "port {port:?}"
            );
            let text = format!("RTP/AVP/UDP;unicast 1028 {port} mode=play");
            assert_eq!(
                ClientRtpPorts::parse(&text),
                Err(ParamError::BadNumber),
                "second port {port:?}"
            );
        }
    }

    #[test]
    fn client_ports_reject_bad_shape() {
        all_rejected(
            &[
                "",
                " RTP/AVP/UDP;unicast 1028 0 mode=play",
                "RTP/AVP/UDP;unicast 1028 0 mode=play ",
                "RTP/AVP/UDP;unicast  1028 0 mode=play",
                "RTP/AVP/TCP;unicast 1028 0 mode=play",
                "RTP/AVP/UDP;multicast 1028 0 mode=play",
                "RTP/AVP/UDP;unicast 1028 0",
                "RTP/AVP/UDP;unicast 1028 0 mode=record",
                "RTP/AVP/UDP;unicast 1028 0 mode=play extra",
                "RTP/AVP/UDP;unicast 1028 0 mode=pl\u{e9}y",
                "RTP/AVP/UDP;unicast 1028\r\n0 mode=play",
                "RTP/AVP/UDP;unicast\x00 1028 0 mode=play",
            ],
            ClientRtpPorts::parse,
        );
    }

    // TriggerMethod

    #[test]
    fn trigger_parses_each_token_in_any_case() {
        assert_eq!(TriggerMethod::parse("SETUP"), Ok(TriggerMethod::Setup));
        assert_eq!(TriggerMethod::parse("play"), Ok(TriggerMethod::Play));
        assert_eq!(TriggerMethod::parse("Pause"), Ok(TriggerMethod::Pause));
        assert_eq!(
            TriggerMethod::parse("teardown"),
            Ok(TriggerMethod::Teardown)
        );
    }

    #[test]
    fn trigger_round_trips() {
        for method in TriggerMethod::ALL {
            assert_eq!(TriggerMethod::parse(&method.to_string()), Ok(method));
        }
    }

    #[test]
    fn trigger_rejects_unknown_and_malformed() {
        all_rejected(
            &[
                "",
                " SETUP",
                "SETUP ",
                "SETUPS",
                "DESCRIBE",
                "SET_PARAMETER",
                "PLAY\r\n",
                "PLAY\0",
                "P\u{e9}AY",
            ],
            TriggerMethod::parse,
        );
    }

    // PresentationUrl

    #[test]
    fn presentation_url_parses_the_sample() {
        let parsed = PresentationUrl::parse("rtsp://192.168.173.1/wfd1.0/streamid=0 none").unwrap();
        assert_eq!(
            parsed.url0.as_str(),
            "rtsp://192.168.173.1/wfd1.0/streamid=0"
        );
        assert_eq!(parsed.url1, None);
    }

    #[test]
    fn presentation_url_parses_a_second_url_and_any_case_scheme() {
        let parsed = PresentationUrl::parse("RTSP://a/x rtsp://b/y").unwrap();
        assert_eq!(parsed.url0.as_str(), "RTSP://a/x");
        assert_eq!(parsed.url1, Some(uri("rtsp://b/y")));
        let parsed = PresentationUrl::parse("rtsp://a/x NONE").unwrap();
        assert_eq!(parsed.url1, None);
    }

    #[test]
    fn presentation_url_round_trips() {
        for text in [
            "rtsp://192.168.173.1/wfd1.0/streamid=0 none",
            "rtsp://a/x rtsp://b/y",
        ] {
            let parsed = PresentationUrl::parse(text).unwrap();
            assert_eq!(parsed.to_string(), text);
            assert_eq!(PresentationUrl::parse(&parsed.to_string()), Ok(parsed));
        }
    }

    #[test]
    fn presentation_url_rejects_malformed_urls() {
        let max = format!("rtsp://{}", "a".repeat(MAX_URI - "rtsp://".len()));
        assert!(PresentationUrl::parse(&format!("{max} none")).is_ok());
        let over = format!("rtsp://{}", "a".repeat(MAX_URI - "rtsp://".len() + 1));
        all_rejected(
            &[
                "",
                "none",
                "rtsp:/x none",
                "http://x none",
                "rtsp:// none",
                "rtsp://a/x",
                "rtsp://a/x  none",
                "rtsp://a/x none ",
                "rtsp://a/x none extra",
                "rtsp://a/x http://b none",
                "rtsp://a/x rtsp://",
                "rtsp://a/x\r\n none",
                "rtsp://a/x\0 none",
                "rtsp://caf\u{e9}/x none",
                &over,
            ],
            PresentationUrl::parse,
        );
    }

    #[test]
    fn presentation_url_errors_never_echo_the_value() {
        let err = PresentationUrl::parse("http://secret-host/x none").unwrap_err();
        assert!(!err.to_string().contains("secret"), "{err}");
        assert!(!format!("{err:?}").contains("secret"), "{err:?}");
    }

    // ContentProtection

    #[test]
    fn content_protection_none_in_any_case() {
        assert_eq!(
            ContentProtection::parse("none"),
            Ok(ContentProtection::None)
        );
        assert_eq!(
            ContentProtection::parse("NONE"),
            Ok(ContentProtection::None)
        );
    }

    #[test]
    fn content_protection_other_values() {
        assert_eq!(
            ContentProtection::parse("HDCP2.1 port=5000"),
            Ok(ContentProtection::Other)
        );
        assert_eq!(
            ContentProtection::parse("other"),
            Ok(ContentProtection::Other)
        );
    }

    #[test]
    fn content_protection_round_trips() {
        for value in [ContentProtection::None, ContentProtection::Other] {
            assert_eq!(ContentProtection::parse(&value.to_string()), Ok(value));
        }
    }

    #[test]
    fn content_protection_rejects_empty_and_malformed() {
        let long = "a".repeat(MAX_LINE + 1);
        all_rejected(
            &[
                "",
                " none",
                "none ",
                "\tnone",
                "non\u{e9}",
                "a\r\nb",
                "a\0b",
                "a\tb",
                &long,
            ],
            ContentProtection::parse,
        );
    }

    // SessionHeader

    #[test]
    fn session_parses_id_with_and_without_timeout() {
        assert_eq!(
            SessionHeader::parse("12345678"),
            Ok(SessionHeader {
                id: session_id("12345678"),
                timeout: None
            })
        );
        assert_eq!(
            SessionHeader::parse("12345678;timeout=30"),
            Ok(SessionHeader {
                id: session_id("12345678"),
                timeout: Some(30)
            })
        );
    }

    #[test]
    fn session_allows_spaces_around_separator_and_equals() {
        let expected = SessionHeader {
            id: session_id("12345678"),
            timeout: Some(30),
        };
        assert_eq!(
            SessionHeader::parse("12345678 ; timeout = 30"),
            Ok(expected.clone())
        );
        assert_eq!(
            SessionHeader::parse("12345678; timeout=30"),
            Ok(expected.clone())
        );
        assert_eq!(SessionHeader::parse("12345678;TIMEOUT=30"), Ok(expected));
    }

    #[test]
    fn session_round_trips() {
        for text in ["12345678", "12345678;timeout=30", "ab$-_.+9;timeout=86400"] {
            let parsed = SessionHeader::parse(text).unwrap();
            assert_eq!(parsed.to_string(), text);
            assert_eq!(SessionHeader::parse(&parsed.to_string()), Ok(parsed));
        }
    }

    #[test]
    fn session_timeout_bounds() {
        assert_eq!(
            SessionHeader::parse("1;timeout=1").unwrap().timeout,
            Some(1)
        );
        assert_eq!(
            SessionHeader::parse("1;timeout=86400").unwrap().timeout,
            Some(86_400)
        );
        all_rejected(
            &["1;timeout=0", "1;timeout=86401", "1;timeout=99999999999"],
            SessionHeader::parse,
        );
    }

    #[test]
    fn session_rejects_malformed_values() {
        let longest = "a".repeat(64);
        assert!(SessionHeader::parse(&longest).is_ok());
        let too_long = "a".repeat(65);
        all_rejected(
            &[
                "",
                ";timeout=30",
                " 12345678",
                "12345678 ",
                "12345678;",
                "12345678;timeout",
                "12345678;timeout=",
                "12345678;timeout=+30",
                "12345678;timeout=-1",
                "12345678;timeout=30 ",
                "12345678;timeout=3.0",
                "12345678;timeout=0x1e",
                "12345678;timeout==30",
                "12345678;foo=30",
                "12345678;timeout=30;extra",
                "bad id;timeout=30",
                "a=b;timeout=30",
                "caf\u{e9};timeout=30",
                "12345678;timeout=30\r\nX: y",
                &too_long,
            ],
            SessionHeader::parse,
        );
    }

    // TransportHeader

    #[test]
    fn transport_parses_both_ports_with_ranges() {
        let parsed = TransportHeader::parse(
            "RTP/AVP/UDP;unicast;client_port=19000-19001;server_port=5000-5001",
        )
        .unwrap();
        assert_eq!(parsed.client_port, Some((19000, Some(19001))));
        assert_eq!(parsed.server_port, Some((5000, Some(5001))));
    }

    #[test]
    fn transport_parses_single_ports_and_ignores_unknown_keys() {
        let parsed = TransportHeader::parse(
            "RTP/AVP/UDP;unicast;server_port=5000;client_port=19000;ssrc=ABCD;mode=play",
        )
        .unwrap();
        assert_eq!(parsed.client_port, Some((19000, None)));
        assert_eq!(parsed.server_port, Some((5000, None)));
        let only_client = TransportHeader::parse("RTP/AVP/UDP;unicast;client_port=19000").unwrap();
        assert_eq!(only_client.server_port, None);
    }

    #[test]
    fn transport_accepts_rtp_avp_as_udp() {
        // GNOME Network Displays sends `RTP/AVP` with no `/UDP` (RFC 2326 12.39).
        let parsed =
            TransportHeader::parse("RTP/AVP;unicast;client_port=19000;server_port=5000").unwrap();
        assert_eq!(parsed.client_port, Some((19000, None)));
        assert_eq!(parsed.server_port, Some((5000, None)));
        assert!(TransportHeader::parse("rtp/avp;UNICAST;client_port=1").is_ok());
    }

    #[test]
    fn transport_rejects_tcp_and_missing_unicast_under_rtp_avp() {
        all_rejected(
            &[
                "RTP/AVP/TCP;unicast;client_port=19000",
                "RTP/AVP/TCP;interleaved",
                "RTP/AVP;multicast;client_port=19000",
                "RTP/AVP",
                "RTP/AVP/",
                "RTP/AVP;",
            ],
            TransportHeader::parse,
        );
    }

    #[test]
    fn transport_accepts_any_case() {
        let parsed = TransportHeader::parse("rtp/avp/udp;UNICAST;CLIENT_PORT=1").unwrap();
        assert_eq!(parsed.client_port, Some((1, None)));
    }

    #[test]
    fn transport_round_trips() {
        for text in [
            "RTP/AVP/UDP;unicast;client_port=19000-19001;server_port=5000-5001",
            "RTP/AVP/UDP;unicast;client_port=19000",
            "RTP/AVP/UDP;unicast;server_port=5000",
            "RTP/AVP/UDP;unicast",
        ] {
            let parsed = TransportHeader::parse(text).unwrap();
            assert_eq!(parsed.to_string(), text);
            assert_eq!(TransportHeader::parse(&parsed.to_string()), Ok(parsed));
        }
    }

    #[test]
    fn transport_request_is_our_m6_value() {
        assert_eq!(
            TransportHeader::request(19000),
            "RTP/AVP/UDP;unicast;client_port=19000"
        );
        let back = TransportHeader::parse(&TransportHeader::request(65535)).unwrap();
        assert_eq!(back.client_port, Some((65535, None)));
    }

    #[test]
    fn transport_rejects_bad_profile_and_missing_unicast() {
        all_rejected(
            &[
                "",
                "RTP/AVP/TCP;unicast;client_port=1",
                "RTP/AVP/UDP;multicast;client_port=1",
                "RTP/AVP/UDP",
                "RTP/AVP/UDP;",
                "rtp/avp/udpx;unicast",
            ],
            TransportHeader::parse,
        );
    }

    #[test]
    fn transport_rejects_bad_ports() {
        all_rejected(
            &[
                "RTP/AVP/UDP;unicast;client_port=0",
                "RTP/AVP/UDP;unicast;client_port=65536",
                "RTP/AVP/UDP;unicast;client_port=+1",
                "RTP/AVP/UDP;unicast;client_port=-1",
                "RTP/AVP/UDP;unicast;client_port=0x50",
                "RTP/AVP/UDP;unicast;client_port=",
                "RTP/AVP/UDP;unicast;client_port=19000 ",
                "RTP/AVP/UDP;unicast;client_port=1\r\n9",
                "RTP/AVP/UDP;unicast;client_port=19001-19000",
                "RTP/AVP/UDP;unicast;client_port=19000-19000",
                "RTP/AVP/UDP;unicast;client_port=19000-",
                "RTP/AVP/UDP;unicast;client_port=19000-0",
                "RTP/AVP/UDP;unicast;client_port=1-2-3",
                "RTP/AVP/UDP;unicast;server_port=0-5",
            ],
            TransportHeader::parse,
        );
    }

    #[test]
    fn transport_rejects_duplicates_empty_fields_and_size() {
        assert_eq!(
            TransportHeader::parse("RTP/AVP/UDP;unicast;client_port=1;client_port=2"),
            Err(ParamError::DuplicateParam)
        );
        assert_eq!(
            TransportHeader::parse("RTP/AVP/UDP;unicast;server_port=1;SERVER_PORT=2"),
            Err(ParamError::DuplicateParam)
        );
        all_rejected(
            &["RTP/AVP/UDP;;unicast", "RTP/AVP/UDP;unicast;"],
            TransportHeader::parse,
        );

        // Eight fields, profile included, are allowed. Nine are not.
        let eight = "RTP/AVP/UDP;unicast;a=1;b=1;c=1;d=1;e=1;f=1";
        assert!(TransportHeader::parse(eight).is_ok());
        let nine = format!("{eight};g=1");
        assert_eq!(
            TransportHeader::parse(&nine),
            Err(ParamError::TooManyParams)
        );

        let long = format!("RTP/AVP/UDP;unicast;x={}", "a".repeat(MAX_LINE));
        assert_eq!(TransportHeader::parse(&long), Err(ParamError::ValueTooLong));
    }

    #[test]
    fn spaces_and_tabs_are_refused_in_plain_fields() {
        all_rejected(
            &[
                "RTP/AVP/UDP;unicast;client_port=19000\t",
                "RTP/AVP/UDP ;unicast",
            ],
            TransportHeader::parse,
        );
    }
}
