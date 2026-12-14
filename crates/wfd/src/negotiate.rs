//! Capability negotiation: what this sink answers to M3 (the source asks what the
//! sink takes) and which parameters it accepts from the source's M4 (the source
//! picks one codec and mode, and a URL).
//!
//! Pure logic, no I/O. The session passes it the names from
//! `parse_get_parameter_body` and the list from `parse_set_parameter_body`.
//! Parameter names and bodies: Wi-Fi Display Technical Specification v2.1, M3 and
//! M4. Values marked [verify] are from memory and miraclecast, not the spec text.
//!
//! The rules are strict on purpose. We take one codec and one mode, and that
//! mode must lie inside what we advertised. A source that asks for anything else
//! is refused rather than negotiated down, because we cannot tell what it would
//! then send.

use crate::params::Param;
use crate::params::audio::{AudioCodec, AudioCodecs, AudioKind, AudioMode};
use crate::params::simple::{ClientRtpPorts, ContentProtection, PresentationUrl};
use crate::params::video::{H264Codec, Level, Profile, VideoFormats};
use crate::rtsp::Uri;
use crate::spec::{
    MICROSOFT_CURSOR, MICROSOFT_DIAGNOSTICS_CAPABILITY, MICROSOFT_FORMAT_CHANGE_CAPABILITY,
    MICROSOFT_LATENCY_MANAGEMENT_CAPABILITY, MICROSOFT_RTCP_CAPABILITY, WFD_3D_VIDEO_FORMATS,
    WFD_AUDIO_CODECS, WFD_CLIENT_RTP_PORTS, WFD_CONNECTOR_TYPE, WFD_CONTENT_PROTECTION,
    WFD_COUPLED_SINK, WFD_DISPLAY_EDID, WFD_I2C, WFD_IDR_REQUEST_CAPABILITY, WFD_PRESENTATION_URL,
    WFD_STANDBY_RESUME_CAPABILITY, WFD_UIBC_CAPABILITY, WFD_VIDEO_FORMATS,
};

/// What the sink offers. The fields are public so a test or a second profile can
/// build its own, but `desktop` and `baseline` are the two we ship.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    pub video: VideoFormats,
    pub audio: AudioCodecs,
}

impl Capabilities {
    /// The full profile: one H.264 codec, CBP and CHP up to level 4.2, the
    /// progressive CEA modes, and LPCM plus AAC. [verify] every value against a
    /// real capture: the profile bit, level bit and mask meanings are not
    /// confirmed against the spec text.
    pub fn desktop() -> Self {
        Self {
            video: VideoFormats {
                native: 0x00,
                preferred: 0x00,
                codecs: vec![H264Codec {
                    // CBP 0x01 and CHP 0x02 together. [verify]
                    profile: 0x03,
                    // Level 4.2 is the top bit of the level mask. [verify]
                    level: 0x10,
                    // The progressive CEA rows: 0001BDEB. [verify]
                    cea: 0x0001_BDEB,
                    vesa: 0,
                    hh: 0,
                    latency: 0,
                    min_slice_size: 0,
                    slice_enc_params: 0,
                    frame_rate_control: 0,
                    max_hres: None,
                    max_vres: None,
                }],
            },
            audio: AudioCodecs {
                codecs: vec![
                    // Mode bits 0 and 1: 44.1 kHz and 48 kHz. [verify]
                    AudioCodec {
                        kind: AudioKind::Lpcm,
                        modes: 0x3,
                        latency: 0,
                    },
                    // Mode bit 0: 48 kHz, 2 channels. [verify]
                    AudioCodec {
                        kind: AudioKind::Aac,
                        modes: 0x1,
                        latency: 0,
                    },
                ],
            },
        }
    }

    /// The fallback for a source that cannot take more: 640x480p60 CBP at level
    /// 3.1, with LPCM at 48 kHz only. [verify] as in `desktop`.
    pub fn baseline() -> Self {
        Self {
            video: VideoFormats {
                native: 0x00,
                preferred: 0x00,
                codecs: vec![H264Codec {
                    profile: 0x01,
                    level: 0x01,
                    // CEA bit 0: 640x480p60. [verify]
                    cea: 0x0000_0001,
                    vesa: 0,
                    hh: 0,
                    latency: 0,
                    min_slice_size: 0,
                    slice_enc_params: 0,
                    frame_rate_control: 0,
                    max_hres: None,
                    max_vres: None,
                }],
            },
            audio: AudioCodecs {
                codecs: vec![AudioCodec {
                    kind: AudioKind::Lpcm,
                    modes: 0x2,
                    latency: 0,
                }],
            },
        }
    }

    /// The M3 reply: a value for each requested name we answer, in the order
    /// requested, with the requester's spelling of the name.
    ///
    /// Names match ignoring ASCII case, since the spec's names are case-insensitive
    /// on the wire. A name asked for twice is answered once. Names we do not answer
    /// are left out. The spec has `microsoft_max_bitrate`, but we do not offer it.
    /// The reply always passes `write_set_parameter_body`: its names are unique,
    /// and there are at most 17 of them, well under `MAX_PARAMS`.
    ///
    /// `rtp_port` is the UDP port the driver has bound. It must be 1 to 65535.
    pub fn m3_reply(&self, requested: &[String], rtp_port: u16) -> Vec<(String, String)> {
        let mut reply: Vec<(String, String)> = Vec::new();
        for name in requested {
            if reply
                .iter()
                .any(|(answered, _)| answered.eq_ignore_ascii_case(name))
            {
                continue;
            }
            if let Some(value) = self.m3_value(name, rtp_port) {
                reply.push((name.clone(), value));
            }
        }
        reply
    }

    /// The value we send for one requested name, or `None` to leave it out.
    fn m3_value(&self, name: &str, rtp_port: u16) -> Option<String> {
        // The spec constants are lower case, except `wfd_presentation_URL`, which
        // we do not answer. The spec tests check that, so this match is exact.
        match name.to_ascii_lowercase().as_str() {
            WFD_VIDEO_FORMATS => Some(self.video.to_string()),
            WFD_AUDIO_CODECS => Some(self.audio.to_string()),
            WFD_CLIENT_RTP_PORTS => Some(
                ClientRtpPorts {
                    rtp_port0: rtp_port,
                    rtp_port1: 0,
                }
                .to_string(),
            ),
            // No HDCP, no UIBC, no EDID, no coupled sink, no standby, no 3D, no
            // I2C, and no connector type. Each is a `none` reply. [verify] for
            // the connector type.
            WFD_CONTENT_PROTECTION
            | WFD_UIBC_CAPABILITY
            | WFD_DISPLAY_EDID
            | WFD_COUPLED_SINK
            | WFD_STANDBY_RESUME_CAPABILITY
            | WFD_3D_VIDEO_FORMATS
            | WFD_I2C
            | WFD_CONNECTOR_TYPE => Some("none".to_owned()),
            // IDR request capability: the sink can ask for an IDR frame. [verify]
            WFD_IDR_REQUEST_CAPABILITY => Some("1".to_owned()),
            // The Microsoft extensions a Windows source asks for. miraclecast
            // replies `none` to these. [verify]
            MICROSOFT_CURSOR
            | MICROSOFT_RTCP_CAPABILITY
            | MICROSOFT_LATENCY_MANAGEMENT_CAPABILITY
            | MICROSOFT_FORMAT_CHANGE_CAPABILITY
            | MICROSOFT_DIAGNOSTICS_CAPABILITY => Some("none".to_owned()),
            _ => None,
        }
    }

    /// Whether this sink offered `mode`: some advertised entry names the same mode.
    /// Each advertised mode bit becomes a one-bit codec that goes through
    /// `single_mode`, so the mode table lives in `audio` and nowhere else.
    pub fn allows_audio(&self, mode: &AudioMode) -> bool {
        self.audio.codecs.iter().any(|advertised| {
            (0..u32::BITS).any(|bit| {
                let bit_mask = 1u32 << bit;
                let one = AudioCodec {
                    kind: advertised.kind,
                    modes: bit_mask,
                    latency: 0,
                };
                (advertised.modes & bit_mask) != 0 && one.single_mode() == Ok(*mode)
            })
        })
    }

    /// Takes the source's M4 parameters and returns the selection, or the reason
    /// it is refused. `previous` is the last accepted selection, used when a
    /// reconfiguration (a second M4) leaves a parameter out.
    ///
    /// `rtp_port` is the port the driver bound. A `wfd_client_rtp_ports` that
    /// names another first port is refused, because the RTP would go nowhere.
    /// Parameters other than the five below are ignored.
    pub fn accept_m4(
        &self,
        params: &[Param],
        rtp_port: u16,
        previous: Option<&Selection>,
    ) -> Result<Selection, Rejection> {
        let video = match find_one(params, WFD_VIDEO_FORMATS, Rejection::BadVideo)? {
            Some(text) => self.accept_video(text)?,
            None => previous.map(|p| p.video).ok_or(Rejection::MissingVideo)?,
        };
        let audio = match find_one(params, WFD_AUDIO_CODECS, Rejection::BadAudio)? {
            Some(text) => self.accept_audio(text)?,
            None => previous.and_then(|p| p.audio),
        };
        let url = match find_one(params, WFD_PRESENTATION_URL, Rejection::BadUrl)? {
            Some(text) => {
                PresentationUrl::parse(text)
                    .map_err(|_| Rejection::BadUrl)?
                    .url0
            }
            None => previous
                .map(|p| p.url.clone())
                .ok_or(Rejection::MissingUrl)?,
        };
        if let Some(text) = find_one(params, WFD_CLIENT_RTP_PORTS, Rejection::BadPort)? {
            let ports = ClientRtpPorts::parse(text).map_err(|_| Rejection::BadPort)?;
            if ports.rtp_port0 != rtp_port {
                return Err(Rejection::PortMismatch);
            }
        }
        if let Some(text) = find_one(params, WFD_CONTENT_PROTECTION, Rejection::ContentProtection)?
        {
            // We do no content protection, so `none` is the only value we take.
            // The source's HDCP value would need a key exchange we do not do.
            if !matches!(ContentProtection::parse(text), Ok(ContentProtection::None)) {
                return Err(Rejection::ContentProtection);
            }
        }
        Ok(Selection {
            video,
            audio,
            rtp_port,
            url,
        })
    }

    /// `wfd_video_formats`: exactly one codec, naming one profile, one level and
    /// one mode, all inside what we advertised.
    fn accept_video(&self, text: &str) -> Result<VideoSelection, Rejection> {
        let formats = VideoFormats::parse(text).map_err(|_| Rejection::BadVideo)?;
        let [codec] = formats.codecs.as_slice() else {
            return Err(Rejection::UnsupportedVideo);
        };
        let (profile, level, mode) = codec
            .single_mode()
            .map_err(|_| Rejection::UnsupportedVideo)?;
        let inside = self
            .video
            .codecs
            .iter()
            .any(|advertised| codec.is_subset_of(advertised));
        if !inside {
            return Err(Rejection::UnsupportedVideo);
        }
        Ok(VideoSelection {
            profile,
            level,
            width: mode.width,
            height: mode.height,
            fps: mode.fps,
            interlaced: mode.interlaced,
        })
    }

    /// `wfd_audio_codecs`: `none` is no audio. Otherwise one codec, one mode, and
    /// that mode among the ones we advertised.
    fn accept_audio(&self, text: &str) -> Result<Option<AudioMode>, Rejection> {
        let codecs = AudioCodecs::parse(text).map_err(|_| Rejection::BadAudio)?;
        // `none` parses to an empty list.
        if codecs.codecs.is_empty() {
            return Ok(None);
        }
        let [codec] = codecs.codecs.as_slice() else {
            return Err(Rejection::UnsupportedAudio);
        };
        let mode = codec
            .single_mode()
            .map_err(|_| Rejection::UnsupportedAudio)?;
        if self.allows_audio(&mode) {
            Ok(Some(mode))
        } else {
            Err(Rejection::UnsupportedAudio)
        }
    }
}

/// What the sink took from one M4. The driver uses it to set up the stream: the
/// video mode, the audio mode (`None` for no audio), the bound RTP port and the
/// URL the source gave.
///
/// `Debug` prints the URL. It is printable ASCII and at most `MAX_URI` bytes (see
/// `Uri`), so a log line stays bounded and cannot carry a CR or LF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub video: VideoSelection,
    pub audio: Option<AudioMode>,
    pub rtp_port: u16,
    pub url: Uri,
}

/// The video mode the sink will play. The fields come from one `VideoMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoSelection {
    pub profile: Profile,
    pub level: Level,
    pub width: u16,
    pub height: u16,
    pub fps: u8,
    pub interlaced: bool,
}

/// Why an M4 is refused. Each variant is unit-like, so the error never repeats
/// wire bytes. The session maps a rejection to an error reply. Two kinds: `Bad*`
/// means the value does not parse, and `Unsupported*` means it parses but names
/// nothing we offer. `Missing*` means the source left it out and there is no
/// earlier selection to reuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Rejection {
    #[error("wfd_video_formats is malformed")]
    BadVideo,
    #[error("wfd_video_formats names no codec or mode this sink offers")]
    UnsupportedVideo,
    #[error("wfd_video_formats is missing and there is no earlier selection")]
    MissingVideo,
    #[error("wfd_audio_codecs is malformed")]
    BadAudio,
    #[error("wfd_audio_codecs names no codec or mode this sink offers")]
    UnsupportedAudio,
    #[error("wfd_presentation_URL is missing and there is no earlier selection")]
    MissingUrl,
    #[error("wfd_presentation_URL is malformed or not an rtsp URL")]
    BadUrl,
    #[error("wfd_client_rtp_ports is malformed")]
    BadPort,
    #[error("wfd_client_rtp_ports does not name the port this sink bound")]
    PortMismatch,
    #[error("wfd_content_protection is malformed or is not none")]
    ContentProtection,
}

/// The value of the one parameter called `name`, ignoring ASCII case. `None` when
/// the body does not name it. The parser refuses repeated names, so a second copy
/// means the caller built the list by hand, and that is refused with `reject`.
fn find_one<'a>(
    params: &'a [Param],
    name: &str,
    reject: Rejection,
) -> Result<Option<&'a str>, Rejection> {
    let mut matches = params.iter().filter(|p| p.name.eq_ignore_ascii_case(name));
    let first = matches.next();
    if matches.next().is_some() {
        return Err(reject);
    }
    Ok(first.map(|p| p.value.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::video::VideoMode;
    use crate::params::{parse_set_parameter_body, write_set_parameter_body};
    use crate::rtsp::MAX_PARAMS;

    const PORT: u16 = 19_000;

    const DESKTOP_VIDEO_TEXT: &str =
        "00 00 03 10 0001BDEB 00000000 00000000 00 0000 0000 00 none none";
    const DESKTOP_AUDIO_TEXT: &str = "LPCM 00000003 00, AAC 00000001 00";
    const BASELINE_VIDEO_TEXT: &str =
        "00 00 01 01 00000001 00000000 00000000 00 0000 0000 00 none none";
    const BASELINE_AUDIO_TEXT: &str = "LPCM 00000002 00";

    /// 1920x1080p60, CHP at 4.2: CEA bit 8 in the H.264 codec.
    const M4_1080P60_CHP: &str = "00 00 02 10 00000100 00000000 00000000 00 0000 0000 00 none none";
    /// 640x480p60, CBP at 3.1: CEA bit 0.
    const M4_480P60_CBP: &str = "00 00 01 01 00000001 00000000 00000000 00 0000 0000 00 none none";
    /// 1280x720p60, CHP at 4.2: CEA bit 6.
    const M4_720P60_CHP: &str = "00 00 02 10 00000040 00000000 00000000 00 0000 0000 00 none none";

    const URL: &str = "rtsp://192.168.173.1/wfd1.0/streamid=0";
    const URL_LINE: &str = "rtsp://192.168.173.1/wfd1.0/streamid=0 none";
    const PORTS_LINE: &str = "RTP/AVP/UDP;unicast 19000 0 mode=play";

    /// Every name in `spec.rs` a source can ask for: 16 `wfd_*` and 6 `microsoft_*`.
    const ALL_NAMES: [&str; 22] = [
        WFD_VIDEO_FORMATS,
        WFD_AUDIO_CODECS,
        WFD_CLIENT_RTP_PORTS,
        WFD_PRESENTATION_URL,
        crate::spec::WFD_TRIGGER_METHOD,
        WFD_CONTENT_PROTECTION,
        WFD_UIBC_CAPABILITY,
        WFD_IDR_REQUEST_CAPABILITY,
        crate::spec::WFD_IDR_REQUEST,
        WFD_CONNECTOR_TYPE,
        WFD_DISPLAY_EDID,
        WFD_COUPLED_SINK,
        WFD_STANDBY_RESUME_CAPABILITY,
        WFD_3D_VIDEO_FORMATS,
        WFD_I2C,
        crate::spec::WFD_ROUTE,
        MICROSOFT_CURSOR,
        MICROSOFT_RTCP_CAPABILITY,
        MICROSOFT_LATENCY_MANAGEMENT_CAPABILITY,
        MICROSOFT_FORMAT_CHANGE_CAPABILITY,
        MICROSOFT_DIAGNOSTICS_CAPABILITY,
        crate::spec::MICROSOFT_MAX_BITRATE,
    ];

    fn param(name: &str, value: &str) -> Param {
        Param {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    /// A valid M4 for the desktop profile: 1080p60 CHP 4.2 with AAC.
    fn desktop_m4() -> Vec<Param> {
        vec![
            param(WFD_VIDEO_FORMATS, M4_1080P60_CHP),
            param(WFD_AUDIO_CODECS, "AAC 00000001 00"),
            param(WFD_PRESENTATION_URL, URL_LINE),
            param(WFD_CLIENT_RTP_PORTS, PORTS_LINE),
            param(WFD_CONTENT_PROTECTION, "none"),
        ]
    }

    /// A valid M4 for the baseline profile: 480p60 CBP 3.1 with LPCM 48 kHz.
    fn baseline_m4() -> Vec<Param> {
        vec![
            param(WFD_VIDEO_FORMATS, M4_480P60_CBP),
            param(WFD_AUDIO_CODECS, "LPCM 00000002 00"),
            param(WFD_PRESENTATION_URL, URL_LINE),
            param(WFD_CLIENT_RTP_PORTS, PORTS_LINE),
            param(WFD_CONTENT_PROTECTION, "none"),
        ]
    }

    /// `params` with the named parameter replaced by `value`, or added.
    fn replaced(mut params: Vec<Param>, name: &str, value: &str) -> Vec<Param> {
        params.retain(|p| !p.name.eq_ignore_ascii_case(name));
        params.push(param(name, value));
        params
    }

    /// `params` without the named parameter.
    fn without(mut params: Vec<Param>, name: &str) -> Vec<Param> {
        params.retain(|p| !p.name.eq_ignore_ascii_case(name));
        params
    }

    fn refusal(caps: &Capabilities, params: &[Param]) -> Rejection {
        caps.accept_m4(params, PORT, None).unwrap_err()
    }

    fn desktop_selection() -> Selection {
        Capabilities::desktop()
            .accept_m4(&desktop_m4(), PORT, None)
            .unwrap()
    }

    fn owned(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect()
    }

    // Capabilities

    #[test]
    fn desktop_advertises_cbp_and_chp_to_4_2_with_lpcm_and_aac() {
        let caps = Capabilities::desktop();
        assert_eq!(caps.video.to_string(), DESKTOP_VIDEO_TEXT);
        assert_eq!(caps.audio.to_string(), DESKTOP_AUDIO_TEXT);
    }

    #[test]
    fn baseline_advertises_cbp_3_1_640x480_and_lpcm_48k() {
        let caps = Capabilities::baseline();
        assert_eq!(caps.video.to_string(), BASELINE_VIDEO_TEXT);
        assert_eq!(caps.audio.to_string(), BASELINE_AUDIO_TEXT);
    }

    #[test]
    fn advertised_values_read_back_as_the_same_capabilities() {
        for caps in [Capabilities::desktop(), Capabilities::baseline()] {
            let video = VideoFormats::parse(&caps.video.to_string());
            assert_eq!(video, Ok(caps.video.clone()));
            let audio = AudioCodecs::parse(&caps.audio.to_string());
            assert_eq!(audio, Ok(caps.audio.clone()));
        }
    }

    // M3

    #[test]
    fn m3_reply_for_a_windows_like_request_is_exact_and_in_request_order() {
        // Every spec name, one of them in mixed case, and one name we do not answer.
        let requested: Vec<String> = [
            WFD_VIDEO_FORMATS,
            "Wfd_Audio_Codecs",
            WFD_CLIENT_RTP_PORTS,
            WFD_PRESENTATION_URL,
            crate::spec::WFD_TRIGGER_METHOD,
            WFD_CONTENT_PROTECTION,
            WFD_UIBC_CAPABILITY,
            WFD_IDR_REQUEST_CAPABILITY,
            crate::spec::WFD_IDR_REQUEST,
            WFD_CONNECTOR_TYPE,
            WFD_DISPLAY_EDID,
            WFD_COUPLED_SINK,
            WFD_STANDBY_RESUME_CAPABILITY,
            WFD_3D_VIDEO_FORMATS,
            "wfd_I2C",
            crate::spec::WFD_ROUTE,
            MICROSOFT_CURSOR,
            MICROSOFT_RTCP_CAPABILITY,
            MICROSOFT_LATENCY_MANAGEMENT_CAPABILITY,
            MICROSOFT_FORMAT_CHANGE_CAPABILITY,
            MICROSOFT_DIAGNOSTICS_CAPABILITY,
            crate::spec::MICROSOFT_MAX_BITRATE,
        ]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();

        let reply = Capabilities::desktop().m3_reply(&requested, PORT);
        let expected = owned(&[
            (WFD_VIDEO_FORMATS, DESKTOP_VIDEO_TEXT),
            ("Wfd_Audio_Codecs", DESKTOP_AUDIO_TEXT),
            (WFD_CLIENT_RTP_PORTS, PORTS_LINE),
            (WFD_CONTENT_PROTECTION, "none"),
            (WFD_UIBC_CAPABILITY, "none"),
            (WFD_IDR_REQUEST_CAPABILITY, "1"),
            (WFD_CONNECTOR_TYPE, "none"),
            (WFD_DISPLAY_EDID, "none"),
            (WFD_COUPLED_SINK, "none"),
            (WFD_STANDBY_RESUME_CAPABILITY, "none"),
            (WFD_3D_VIDEO_FORMATS, "none"),
            ("wfd_I2C", "none"),
            (MICROSOFT_CURSOR, "none"),
            (MICROSOFT_RTCP_CAPABILITY, "none"),
            (MICROSOFT_LATENCY_MANAGEMENT_CAPABILITY, "none"),
            (MICROSOFT_FORMAT_CHANGE_CAPABILITY, "none"),
            (MICROSOFT_DIAGNOSTICS_CAPABILITY, "none"),
        ]);
        assert_eq!(reply, expected);
    }

    #[test]
    fn m3_reply_leaves_out_names_it_does_not_answer() {
        let requested: Vec<String> = [
            "wfd_bogus",
            "microsoft_max_bitrate",
            WFD_PRESENTATION_URL,
            crate::spec::WFD_TRIGGER_METHOD,
            crate::spec::WFD_IDR_REQUEST,
            crate::spec::WFD_ROUTE,
            "wfd a",
            "",
        ]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
        assert_eq!(
            Capabilities::desktop().m3_reply(&requested, PORT),
            Vec::new()
        );
    }

    #[test]
    fn m3_reply_answers_a_name_once_whatever_its_case() {
        let requested: Vec<String> = ["wfd_video_formats", "WFD_VIDEO_FORMATS", "wfd_Audio_codecs"]
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        let reply = Capabilities::baseline().m3_reply(&requested, PORT);
        assert_eq!(
            reply,
            owned(&[
                ("wfd_video_formats", BASELINE_VIDEO_TEXT),
                ("wfd_Audio_codecs", BASELINE_AUDIO_TEXT),
            ])
        );
    }

    #[test]
    fn m3_reply_port_is_the_bound_port_with_no_second_port() {
        let requested = vec![WFD_CLIENT_RTP_PORTS.to_owned()];
        let reply = Capabilities::desktop().m3_reply(&requested, 65_535);
        assert_eq!(
            reply,
            owned(&[(
                WFD_CLIENT_RTP_PORTS,
                "RTP/AVP/UDP;unicast 65535 0 mode=play"
            )])
        );
    }

    #[test]
    fn m3_reply_round_trips_through_the_set_writer_and_parser() {
        let requested: Vec<String> = ALL_NAMES.iter().map(|name| (*name).to_owned()).collect();
        let caps = Capabilities::desktop();
        let reply = caps.m3_reply(&requested, PORT);
        assert_eq!(reply.len(), 17);

        let pairs: Vec<(&str, &str)> = reply
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let body = write_set_parameter_body(&pairs).unwrap();
        let back: Vec<(String, String)> = parse_set_parameter_body(&body)
            .unwrap()
            .into_iter()
            .map(|p| (p.name, p.value))
            .collect();
        assert_eq!(back, reply);

        // The values read back as the capabilities they came from.
        let video = back.iter().find(|(n, _)| n == WFD_VIDEO_FORMATS).unwrap();
        assert_eq!(VideoFormats::parse(&video.1), Ok(caps.video.clone()));
        let audio = back.iter().find(|(n, _)| n == WFD_AUDIO_CODECS).unwrap();
        assert_eq!(AudioCodecs::parse(&audio.1), Ok(caps.audio.clone()));
    }

    #[test]
    fn m3_reply_is_writable_for_every_spec_name_alone() {
        let caps = Capabilities::baseline();
        for name in ALL_NAMES {
            let reply = caps.m3_reply(&[name.to_owned()], PORT);
            let pairs: Vec<(&str, &str)> = reply
                .iter()
                .map(|(n, v)| (n.as_str(), v.as_str()))
                .collect();
            assert!(write_set_parameter_body(&pairs).is_ok(), "{name}");
        }
    }

    #[test]
    fn m3_reply_is_writable_for_64_requested_names() {
        // Each spec name twice, in two cases, then unknown names up to the limit.
        let mut requested: Vec<String> = ALL_NAMES
            .iter()
            .flat_map(|name| [(*name).to_owned(), name.to_ascii_uppercase()])
            .collect();
        let pad = MAX_PARAMS - requested.len();
        requested.extend((0..pad).map(|n| format!("wfd_unknown_{n}")));
        assert_eq!(requested.len(), MAX_PARAMS);

        let reply = Capabilities::desktop().m3_reply(&requested, PORT);
        assert_eq!(reply.len(), 17);
        let mut lower: Vec<String> = reply.iter().map(|(n, _)| n.to_ascii_lowercase()).collect();
        lower.sort();
        lower.dedup();
        assert_eq!(lower.len(), reply.len(), "a name was answered twice");

        let pairs: Vec<(&str, &str)> = reply
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_str()))
            .collect();
        assert!(write_set_parameter_body(&pairs).is_ok());
    }

    // M4

    #[test]
    fn accept_m4_desktop_takes_1080p60_chp_4_2_and_aac() {
        let sel = Capabilities::desktop()
            .accept_m4(&desktop_m4(), PORT, None)
            .unwrap();
        assert_eq!(
            sel.video,
            VideoSelection {
                profile: Profile::Chp,
                level: Level::L4_2,
                width: 1920,
                height: 1080,
                fps: 60,
                interlaced: false,
            }
        );
        assert_eq!(
            sel.audio,
            Some(AudioMode {
                kind: AudioKind::Aac,
                sample_rate_hz: 48_000,
                channels: 2,
                bits: None,
            })
        );
        assert_eq!(sel.rtp_port, PORT);
        assert_eq!(sel.url.as_str(), URL);
    }

    #[test]
    fn accept_m4_baseline_takes_480p60_cbp_3_1_and_lpcm_48k() {
        let sel = Capabilities::baseline()
            .accept_m4(&baseline_m4(), PORT, None)
            .unwrap();
        assert_eq!(
            sel.video,
            VideoSelection {
                profile: Profile::Cbp,
                level: Level::L3_1,
                width: 640,
                height: 480,
                fps: 60,
                interlaced: false,
            }
        );
        assert_eq!(
            sel.audio,
            Some(AudioMode {
                kind: AudioKind::Lpcm,
                sample_rate_hz: 48_000,
                channels: 2,
                bits: Some(16),
            })
        );
    }

    #[test]
    fn accept_m4_audio_none_means_no_audio() {
        let params = replaced(desktop_m4(), WFD_AUDIO_CODECS, "none");
        let sel = Capabilities::desktop()
            .accept_m4(&params, PORT, None)
            .unwrap();
        assert_eq!(sel.audio, None);
    }

    #[test]
    fn accept_m4_missing_audio_without_a_previous_selection_is_no_audio() {
        let params = without(desktop_m4(), WFD_AUDIO_CODECS);
        let sel = Capabilities::desktop()
            .accept_m4(&params, PORT, None)
            .unwrap();
        assert_eq!(sel.audio, None);
    }

    #[test]
    fn names_match_in_any_case() {
        let upper: Vec<Param> = desktop_m4()
            .into_iter()
            .map(|p| Param {
                name: p.name.to_ascii_uppercase(),
                value: p.value,
            })
            .collect();
        let caps = Capabilities::desktop();
        assert_eq!(
            caps.accept_m4(&upper, PORT, None),
            caps.accept_m4(&desktop_m4(), PORT, None)
        );
    }

    #[test]
    fn unknown_parameters_are_ignored() {
        let mut params = desktop_m4();
        params.push(param(crate::spec::WFD_ROUTE, "primary"));
        params.push(param(crate::spec::MICROSOFT_MAX_BITRATE, "5000"));
        params.push(param(crate::spec::WFD_TRIGGER_METHOD, "SETUP"));
        let caps = Capabilities::desktop();
        assert_eq!(
            caps.accept_m4(&params, PORT, None),
            caps.accept_m4(&desktop_m4(), PORT, None)
        );
    }

    #[test]
    fn two_codecs_are_refused() {
        let two =
            format!("{M4_1080P60_CHP}, 01 01 00000001 00000000 00000000 00 0000 0000 00 none none");
        let params = replaced(desktop_m4(), WFD_VIDEO_FORMATS, &two);
        assert_eq!(
            refusal(&Capabilities::desktop(), &params),
            Rejection::UnsupportedVideo
        );
    }

    #[test]
    fn two_resolution_bits_are_refused() {
        // CEA bits 0 and 8 at once: two modes, so no single choice.
        let params = replaced(
            desktop_m4(),
            WFD_VIDEO_FORMATS,
            "00 00 02 10 00000101 00000000 00000000 00 0000 0000 00 none none",
        );
        assert_eq!(
            refusal(&Capabilities::desktop(), &params),
            Rejection::UnsupportedVideo
        );
    }

    #[test]
    fn rejects_resolution_outside_the_advertised_codec() {
        // CEA bit 8 is 1080p60. CBP 3.1 matches the baseline profile and level,
        // so only the resolution mask is outside what the baseline offers.
        let params = replaced(
            baseline_m4(),
            WFD_VIDEO_FORMATS,
            "00 00 01 01 00000100 00000000 00000000 00 0000 0000 00 none none",
        );
        assert_eq!(
            refusal(&Capabilities::baseline(), &params),
            Rejection::UnsupportedVideo
        );
    }

    #[test]
    fn rejects_level_above_the_advertised_level() {
        // CBP 4.2 with CEA bit 0. Only the level is above the baseline's 3.1.
        let params = replaced(
            baseline_m4(),
            WFD_VIDEO_FORMATS,
            "00 00 01 10 00000001 00000000 00000000 00 0000 0000 00 none none",
        );
        assert_eq!(
            refusal(&Capabilities::baseline(), &params),
            Rejection::UnsupportedVideo
        );
    }

    #[test]
    fn rejects_profile_not_advertised() {
        // CHP 3.1 with CEA bit 0. Only the profile is outside the baseline's CBP.
        let params = replaced(
            baseline_m4(),
            WFD_VIDEO_FORMATS,
            "00 00 02 01 00000001 00000000 00000000 00 0000 0000 00 none none",
        );
        assert_eq!(
            refusal(&Capabilities::baseline(), &params),
            Rejection::UnsupportedVideo
        );
    }

    #[test]
    fn rejects_malformed_and_missing_video() {
        let caps = Capabilities::desktop();
        let bad = replaced(desktop_m4(), WFD_VIDEO_FORMATS, "garbage");
        assert_eq!(refusal(&caps, &bad), Rejection::BadVideo);
        let none = replaced(desktop_m4(), WFD_VIDEO_FORMATS, "none");
        assert_eq!(refusal(&caps, &none), Rejection::UnsupportedVideo);
        let missing = without(desktop_m4(), WFD_VIDEO_FORMATS);
        assert_eq!(refusal(&caps, &missing), Rejection::MissingVideo);
    }

    #[test]
    fn rejects_hdcp_content_protection() {
        let caps = Capabilities::desktop();
        for value in ["HDCP2.1 port=5000", "other", "none none"] {
            let params = replaced(desktop_m4(), WFD_CONTENT_PROTECTION, value);
            assert_eq!(
                refusal(&caps, &params),
                Rejection::ContentProtection,
                "{value}"
            );
        }
    }

    #[test]
    fn content_protection_none_in_any_case_is_accepted() {
        let params = replaced(desktop_m4(), WFD_CONTENT_PROTECTION, "NONE");
        assert!(
            Capabilities::desktop()
                .accept_m4(&params, PORT, None)
                .is_ok()
        );
    }

    #[test]
    fn rejects_rtp_port_mismatch() {
        let params = replaced(
            desktop_m4(),
            WFD_CLIENT_RTP_PORTS,
            "RTP/AVP/UDP;unicast 19001 0 mode=play",
        );
        assert_eq!(
            refusal(&Capabilities::desktop(), &params),
            Rejection::PortMismatch
        );
    }

    #[test]
    fn rejects_malformed_rtp_ports() {
        let params = replaced(
            desktop_m4(),
            WFD_CLIENT_RTP_PORTS,
            "RTP/AVP/TCP;interleaved",
        );
        assert_eq!(
            refusal(&Capabilities::desktop(), &params),
            Rejection::BadPort
        );
    }

    #[test]
    fn rejects_missing_url_without_a_previous_selection() {
        let params = without(desktop_m4(), WFD_PRESENTATION_URL);
        assert_eq!(
            refusal(&Capabilities::desktop(), &params),
            Rejection::MissingUrl
        );
    }

    #[test]
    fn rejects_a_non_rtsp_url() {
        let params = replaced(
            desktop_m4(),
            WFD_PRESENTATION_URL,
            "http://192.168.173.1/wfd1.0/streamid=0 none",
        );
        assert_eq!(
            refusal(&Capabilities::desktop(), &params),
            Rejection::BadUrl
        );
    }

    #[test]
    fn rejects_lpcm_mode_not_offered() {
        // The baseline offers LPCM bit 1 (48 kHz). Bit 0 is 44.1 kHz, which it
        // does not offer, and bit 2 is not a mode at all.
        let caps = Capabilities::baseline();
        for value in ["LPCM 00000001 00", "LPCM 00000004 00"] {
            let params = replaced(baseline_m4(), WFD_AUDIO_CODECS, value);
            assert_eq!(
                refusal(&caps, &params),
                Rejection::UnsupportedAudio,
                "{value}"
            );
        }
    }

    #[test]
    fn rejects_ac3() {
        let params = replaced(desktop_m4(), WFD_AUDIO_CODECS, "AC3 00000001 00");
        assert_eq!(
            refusal(&Capabilities::desktop(), &params),
            Rejection::UnsupportedAudio
        );
    }

    #[test]
    fn rejects_two_audio_codecs_and_malformed_audio() {
        let caps = Capabilities::desktop();
        let two = replaced(
            desktop_m4(),
            WFD_AUDIO_CODECS,
            "AAC 00000001 00, AAC 00000002 00",
        );
        assert_eq!(refusal(&caps, &two), Rejection::UnsupportedAudio);
        let bad = replaced(desktop_m4(), WFD_AUDIO_CODECS, "AAC 1 00");
        assert_eq!(refusal(&caps, &bad), Rejection::BadAudio);
    }

    #[test]
    fn rejects_repeated_names_even_with_the_same_value() {
        let mut params = desktop_m4();
        params.push(param("WFD_VIDEO_FORMATS", M4_1080P60_CHP));
        assert_eq!(
            refusal(&Capabilities::desktop(), &params),
            Rejection::BadVideo
        );
    }

    #[test]
    fn reconfiguration_with_only_video_reuses_previous_url_audio_and_port() {
        let previous = desktop_selection();
        let params = vec![param(WFD_VIDEO_FORMATS, M4_720P60_CHP)];
        let sel = Capabilities::desktop()
            .accept_m4(&params, PORT, Some(&previous))
            .unwrap();
        assert_eq!(
            (sel.video.width, sel.video.height, sel.video.fps),
            (1280, 720, 60)
        );
        assert_eq!(sel.url, previous.url);
        assert_eq!(sel.audio, previous.audio);
        assert_eq!(sel.rtp_port, PORT);
    }

    #[test]
    fn reconfiguration_with_nothing_keeps_the_previous_selection() {
        let previous = desktop_selection();
        let again = Capabilities::desktop()
            .accept_m4(&[], PORT, Some(&previous))
            .unwrap();
        assert_eq!(again, previous);
    }

    #[test]
    fn reconfiguration_still_checks_what_it_is_given() {
        // A new value is checked even when a previous one exists.
        let previous = desktop_selection();
        let params = vec![param(WFD_VIDEO_FORMATS, "garbage")];
        assert_eq!(
            Capabilities::desktop().accept_m4(&params, PORT, Some(&previous)),
            Err(Rejection::BadVideo)
        );
    }

    #[test]
    fn a_value_the_source_gives_replaces_the_previous_one() {
        let previous = desktop_selection();
        let params = vec![
            param(WFD_VIDEO_FORMATS, M4_720P60_CHP),
            param(WFD_PRESENTATION_URL, "rtsp://10.0.0.9/new none"),
        ];
        let sel = Capabilities::desktop()
            .accept_m4(&params, PORT, Some(&previous))
            .unwrap();
        assert_eq!(sel.url.as_str(), "rtsp://10.0.0.9/new");
        assert_eq!((sel.video.width, sel.video.height), (1280, 720));
        // Audio was left out, so the previous AAC mode is kept.
        assert_eq!(sel.audio, previous.audio);
        assert!(sel.audio.is_some());
    }

    #[test]
    fn allows_audio_matches_what_was_advertised() {
        let lpcm_48k = AudioMode {
            kind: AudioKind::Lpcm,
            sample_rate_hz: 48_000,
            channels: 2,
            bits: Some(16),
        };
        let aac_2ch = AudioMode {
            kind: AudioKind::Aac,
            sample_rate_hz: 48_000,
            channels: 2,
            bits: None,
        };
        let aac_8ch = AudioMode {
            kind: AudioKind::Aac,
            sample_rate_hz: 48_000,
            channels: 8,
            bits: None,
        };
        let baseline = Capabilities::baseline();
        assert!(baseline.allows_audio(&lpcm_48k));
        assert!(!baseline.allows_audio(&aac_2ch));
        let desktop = Capabilities::desktop();
        assert!(desktop.allows_audio(&lpcm_48k));
        assert!(desktop.allows_audio(&aac_2ch));
        assert!(!desktop.allows_audio(&aac_8ch));
    }

    /// Flips bits in each byte of a valid M4 body. Every mutant must be decided
    /// without a panic, and the unmodified body must still be accepted.
    #[test]
    fn mutated_m4_bodies_never_panic() {
        const MASKS: [u8; 5] = [0x01, 0x20, 0x7f, 0x80, 0xff];
        let cases = [
            (Capabilities::desktop(), desktop_m4()),
            (Capabilities::baseline(), baseline_m4()),
        ];
        for (caps, base) in cases {
            let previous = caps.accept_m4(&base, PORT, None).unwrap();
            for index in 0..base.len() {
                let Some(original) = base.get(index) else {
                    continue;
                };
                for in_name in [true, false] {
                    let text = if in_name {
                        original.name.as_bytes().to_vec()
                    } else {
                        original.value.as_bytes().to_vec()
                    };
                    for i in 0..text.len() {
                        for mask in MASKS {
                            let mut bytes = text.clone();
                            if let Some(b) = bytes.get_mut(i) {
                                *b ^= mask;
                            }
                            // Only text reaches the parser, as it does from the wire.
                            let Ok(changed) = String::from_utf8(bytes) else {
                                continue;
                            };
                            let mut mutated = base.clone();
                            if let Some(slot) = mutated.get_mut(index) {
                                if in_name {
                                    slot.name = changed;
                                } else {
                                    slot.value = changed;
                                }
                            }
                            let _ = caps.accept_m4(&mutated, PORT, None);
                            let _ = caps.accept_m4(&mutated, PORT, Some(&previous));
                        }
                    }
                }
            }
            assert!(caps.accept_m4(&base, PORT, None).is_ok());
        }
    }

    #[test]
    fn video_mode_fields_match_the_table_row() {
        // The selection copies the table row, so it must agree with mode_for_bit.
        let row: VideoMode =
            crate::params::video::mode_for_bit(crate::params::video::Table::Cea, 8).unwrap();
        let sel = desktop_selection();
        assert_eq!(
            (
                sel.video.width,
                sel.video.height,
                sel.video.fps,
                sel.video.interlaced
            ),
            (row.width, row.height, row.fps, row.interlaced)
        );
    }

    #[test]
    fn selection_debug_shows_the_url_as_printable_text() {
        let shown = format!("{:?}", desktop_selection());
        assert!(shown.contains(URL), "{shown}");
        assert!(!shown.contains('\r') && !shown.contains('\n'), "{shown}");
    }
}
