//! `wfd_audio_codecs`: the audio codecs the sink can take, each with a mode mask
//! and a latency.
//!
//! The wire form is `<codec> <modes> <latency>[, <codec> <modes> <latency>]*`,
//! or `none`. The codec word is `LPCM`, `AAC` or `AC3`, compared ignoring ASCII
//! case, and written uppercase. `modes` is 8 hex digits and `latency` is 2. The
//! mode bit meanings are [verify]: miraclecast's default `AAC 00000007 00` sets
//! AAC bits 0 to 2, which matches the AAC table below, but it does not check the
//! others.

use std::fmt;

use super::num::parse_hex_as;
use super::{ParamError, single_bit, split_list};

/// The audio codecs of `wfd_audio_codecs`. An empty list is `none`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioCodecs {
    pub codecs: Vec<AudioCodec>,
}

impl AudioCodecs {
    /// The `none` value: no codecs.
    pub fn none() -> Self {
        Self { codecs: Vec::new() }
    }

    /// Parses a `wfd_audio_codecs` value. The word `none` is only valid alone.
    pub fn parse(text: &str) -> Result<Self, ParamError> {
        let entries = split_list(text)?;
        if matches!(entries.as_slice(), [only] if only.eq_ignore_ascii_case("none")) {
            return Ok(Self::none());
        }
        let codecs = entries
            .iter()
            .map(|entry| AudioCodec::parse(entry))
            .collect::<Result<Vec<AudioCodec>, ParamError>>()?;
        Ok(Self { codecs })
    }
}

impl fmt::Display for AudioCodecs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.codecs.is_empty() {
            return f.write_str("none");
        }
        for (i, codec) in self.codecs.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{codec}")?;
        }
        Ok(())
    }
}

/// One audio codec entry: its kind, its mode mask and its latency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioCodec {
    pub kind: AudioKind,
    /// Bit `n` is mode `n` of this codec's table. Unknown bits are kept, so a
    /// value round-trips, but `single_mode` refuses them.
    pub modes: u32,
    pub latency: u8,
}

impl AudioCodec {
    /// Parses one entry: exactly three space-separated fields.
    fn parse(text: &str) -> Result<Self, ParamError> {
        let fields: Vec<&str> = text.split(' ').collect();
        let [kind, modes, latency] = fields.as_slice() else {
            return Err(ParamError::BadValue);
        };
        Ok(Self {
            kind: AudioKind::parse(kind)?,
            modes: parse_hex_as(modes, 8)?,
            latency: parse_hex_as(latency, 2)?,
        })
    }

    /// The one mode this codec names. It fails unless exactly one mode bit is set
    /// and that bit is a known mode of an LPCM or AAC codec. AC3 has no table
    /// here, so it always fails. Everything else is `BadValue`.
    pub fn single_mode(&self) -> Result<AudioMode, ParamError> {
        let bit = single_bit(self.modes).ok_or(ParamError::BadValue)?;
        let (sample_rate_hz, channels, bits) = match (self.kind, bit) {
            // LPCM: 44.1 kHz and 48 kHz, both 16-bit stereo. [verify]
            (AudioKind::Lpcm, 0) => (44_100, 2, Some(16)),
            (AudioKind::Lpcm, 1) => (48_000, 2, Some(16)),
            // AAC: 48 kHz with 2, 4, 6 or 8 channels. [verify]
            (AudioKind::Aac, 0) => (48_000, 2, None),
            (AudioKind::Aac, 1) => (48_000, 4, None),
            (AudioKind::Aac, 2) => (48_000, 6, None),
            (AudioKind::Aac, 3) => (48_000, 8, None),
            _ => return Err(ParamError::BadValue),
        };
        Ok(AudioMode {
            kind: self.kind,
            sample_rate_hz,
            channels,
            bits,
        })
    }
}

impl fmt::Display for AudioCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {:08X} {:02X}", self.kind, self.modes, self.latency)
    }
}

/// The codec word of an audio entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioKind {
    Lpcm,
    Aac,
    Ac3,
}

impl AudioKind {
    fn parse(text: &str) -> Result<Self, ParamError> {
        [(Self::Lpcm, "LPCM"), (Self::Aac, "AAC"), (Self::Ac3, "AC3")]
            .into_iter()
            .find(|(_, word)| word.eq_ignore_ascii_case(text))
            .map(|(kind, _)| kind)
            .ok_or(ParamError::BadValue)
    }
}

impl fmt::Display for AudioKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            AudioKind::Lpcm => "LPCM",
            AudioKind::Aac => "AAC",
            AudioKind::Ac3 => "AC3",
        })
    }
}

/// One audio mode a single codec names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioMode {
    pub kind: AudioKind,
    pub sample_rate_hz: u32,
    pub channels: u8,
    /// Sample size in bits, where the codec has a fixed one (LPCM).
    pub bits: Option<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtsp::MAX_LINE;

    /// miraclecast's default line (`ctl-sink.c`): AAC modes 0 to 2, latency 0.
    const SOURCE_DEFAULT: &str = "AAC 00000007 00";

    const LPCM_48K: &str = "LPCM 00000002 00";

    /// Both codecs, one entry after the other.
    const TWO: &str = "LPCM 00000002 00, AAC 00000007 00";

    const SAMPLES: [&str; 4] = [SOURCE_DEFAULT, LPCM_48K, TWO, "none"];

    fn parse_one(text: &str) -> Result<AudioCodecs, ParamError> {
        AudioCodecs::parse(text)
    }

    fn entry(kind: AudioKind, modes: u32) -> AudioCodec {
        AudioCodec {
            kind,
            modes,
            latency: 0,
        }
    }

    #[test]
    fn source_default_parses_and_round_trips() {
        let parsed = parse_one(SOURCE_DEFAULT).unwrap();
        assert_eq!(
            parsed.codecs,
            vec![AudioCodec {
                kind: AudioKind::Aac,
                modes: 0x7,
                latency: 0,
            }]
        );
        assert_eq!(parsed.to_string(), SOURCE_DEFAULT);
    }

    #[test]
    fn two_entries_round_trip_in_order() {
        let parsed = parse_one(TWO).unwrap();
        assert_eq!(parsed.codecs.len(), 2);
        assert_eq!(parsed.codecs[0].kind, AudioKind::Lpcm);
        assert_eq!(parsed.codecs[1].kind, AudioKind::Aac);
        assert_eq!(parsed.to_string(), TWO);
    }

    #[test]
    fn round_trips_for_each_sample() {
        for text in SAMPLES {
            let parsed = parse_one(text).unwrap();
            assert_eq!(parse_one(&parsed.to_string()), Ok(parsed), "{text}");
        }
    }

    #[test]
    fn none_is_the_empty_list() {
        assert_eq!(parse_one("none"), Ok(AudioCodecs::none()));
        assert_eq!(parse_one("NONE"), Ok(AudioCodecs::none()));
        assert_eq!(AudioCodecs::none().to_string(), "none");
    }

    #[test]
    fn kind_word_is_any_case_and_written_uppercase() {
        let lower = parse_one("aac 00000007 00");
        assert_eq!(lower, parse_one(SOURCE_DEFAULT));
        assert_eq!(lower.unwrap().to_string(), SOURCE_DEFAULT);
        assert_eq!(
            parse_one("Lpcm 00000001 0a").unwrap().to_string(),
            "LPCM 00000001 0A"
        );
    }

    #[test]
    fn lowercase_hex_is_accepted_and_written_uppercase() {
        let parsed = parse_one("AAC 0000000f 1a").unwrap();
        assert_eq!(parsed.codecs[0].modes, 0xf);
        assert_eq!(parsed.codecs[0].latency, 0x1a);
        assert_eq!(parsed.to_string(), "AAC 0000000F 1A");
    }

    #[test]
    fn single_mode_lpcm_48k() {
        let mode = entry(AudioKind::Lpcm, 0x2).single_mode().unwrap();
        assert_eq!(
            mode,
            AudioMode {
                kind: AudioKind::Lpcm,
                sample_rate_hz: 48_000,
                channels: 2,
                bits: Some(16),
            }
        );
        assert_eq!(
            entry(AudioKind::Lpcm, 0x1)
                .single_mode()
                .unwrap()
                .sample_rate_hz,
            44_100
        );
    }

    #[test]
    fn single_mode_aac_channel_counts() {
        for (bit, channels) in [(0x1, 2), (0x2, 4), (0x4, 6), (0x8, 8)] {
            let mode = entry(AudioKind::Aac, bit).single_mode().unwrap();
            assert_eq!(
                (mode.sample_rate_hz, mode.channels, mode.bits),
                (48_000, channels, None)
            );
        }
    }

    #[test]
    fn single_mode_from_the_source_default_has_no_single_mode() {
        // Three AAC modes are set, so the choice is not one mode.
        let parsed = parse_one(SOURCE_DEFAULT).unwrap();
        assert_eq!(parsed.codecs[0].single_mode(), Err(ParamError::BadValue));
    }

    #[test]
    fn single_mode_rejects_every_bad_choice() {
        let bad = [
            // Two bits, zero bits.
            entry(AudioKind::Aac, 0x3),
            entry(AudioKind::Lpcm, 0x3),
            entry(AudioKind::Aac, 0),
            entry(AudioKind::Lpcm, 0),
            // A single bit with no mode: LPCM 2 and AAC 4 are unknown, as is AAC 16.
            entry(AudioKind::Lpcm, 0x4),
            entry(AudioKind::Aac, 0x10),
            // AC3 has no table here, so no bit of it is a known mode.
            entry(AudioKind::Ac3, 0x1),
            entry(AudioKind::Ac3, 0x80),
        ];
        for codec in bad {
            assert_eq!(codec.single_mode(), Err(ParamError::BadValue), "{codec:?}");
        }
    }

    #[test]
    fn ac3_round_trips_with_raw_modes() {
        let parsed = parse_one("AC3 0000ffff 05").unwrap();
        assert_eq!(parsed.codecs[0].kind, AudioKind::Ac3);
        assert_eq!(parsed.codecs[0].modes, 0xffff);
        assert_eq!(parsed.to_string(), "AC3 0000FFFF 05");
    }

    #[test]
    fn malformed_values_are_refused() {
        let bad: Vec<String> = vec![
            String::new(),
            ",".to_owned(),
            "MP3 00000001 00".to_owned(),
            "LPCM 00000001".to_owned(),
            "LPCM 00000001 00 00".to_owned(),
            "LPCM 0000001 00".to_owned(),
            "LPCM 000000001 00".to_owned(),
            "LPCM 00000001 0".to_owned(),
            "LPCM 00000001 000".to_owned(),
            "LPCM +0000001 00".to_owned(),
            "LPCM 0x00000001 00".to_owned(),
            "LPCM 00000001 +0".to_owned(),
            "LPCM  00000001 00".to_owned(),
            "LPCM 00000001 00 ".to_owned(),
            " LPCM 00000001 00".to_owned(),
            format!("{LPCM_48K},"),
            format!(", {LPCM_48K}"),
            format!("{LPCM_48K}, "),
            "none, none".to_owned(),
            format!("none, {LPCM_48K}"),
            format!("{LPCM_48K}, none"),
            "none LPCM 00000001 00".to_owned(),
            format!("{LPCM_48K}\r\n"),
            format!("{LPCM_48K}\0"),
            format!("{LPCM_48K}\t"),
            format!("{LPCM_48K}\u{e9}"),
            format!("{LPCM_48K}, {LPCM_48K}, {LPCM_48K}, {LPCM_48K}, {LPCM_48K}"),
        ];
        for text in &bad {
            assert!(parse_one(text).is_err(), "accepted {text:?}");
        }
        let long = format!("none{}", " ".repeat(MAX_LINE));
        assert_eq!(parse_one(&long), Err(ParamError::ValueTooLong));
    }

    #[test]
    fn spaces_are_tolerated_only_next_to_the_comma() {
        let canonical = parse_one(TWO).unwrap();
        assert_eq!(parse_one(&TWO.replace(", ", " ,   ")), Ok(canonical));
    }

    #[test]
    fn four_entries_are_the_most() {
        let four = format!("{LPCM_48K}, {LPCM_48K}, {LPCM_48K}, {LPCM_48K}");
        assert_eq!(parse_one(&four).unwrap().codecs.len(), 4);
        let five = format!("{four}, {LPCM_48K}");
        assert_eq!(parse_one(&five), Err(ParamError::BadValue));
    }

    #[test]
    fn unknown_codec_word_is_refused_without_echo() {
        let err = parse_one("MP3 00000001 00").unwrap_err();
        assert!(!err.to_string().contains("MP3"), "{err}");
        assert!(!format!("{err:?}").contains("MP3"), "{err:?}");
    }

    #[test]
    fn byte_flips_of_valid_values_never_panic() {
        for sample in SAMPLES {
            let bytes = sample.as_bytes();
            for i in 0..bytes.len() {
                for mask in [0x01u8, 0x20, 0x7f, 0x80, 0xff] {
                    let mut mutated = bytes.to_vec();
                    if let Some(b) = mutated.get_mut(i) {
                        *b ^= mask;
                    }
                    let Ok(text) = std::str::from_utf8(&mutated) else {
                        continue;
                    };
                    if let Ok(parsed) = AudioCodecs::parse(text) {
                        assert_eq!(AudioCodecs::parse(&parsed.to_string()), Ok(parsed.clone()));
                        for codec in &parsed.codecs {
                            let _ = codec.single_mode();
                        }
                    }
                }
            }
        }
        for sample in SAMPLES {
            assert!(parse_one(sample).is_ok(), "{sample}");
        }
    }
}
