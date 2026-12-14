//! `wfd_video_formats`: the source's native and preferred modes, and the H.264
//! codecs the sink can take, with the resolution masks that say which modes.
//!
//! The wire form is `<native> <preferred> <codec>[, <codec>]*`, or `none`. Each
//! codec is 11 space-separated hex fields. The field layout and the resolution
//! tables are [verify]. The tables were checked against miraclecast's
//! `src/ctl/wfd.c` at commit `0b7f1f1f`, and the rows where the two disagree are
//! left out, so `mode_for_bit` returns `None` for them.

use std::fmt;

use super::num::parse_hex_as;
use super::{ParamError, single_bit, split_list};

/// Low 3 bits of `native` that pick the table: 0 CEA, 1 VESA, 2 HH. [verify]
const NATIVE_TABLE_MASK: u8 = 0x07;

/// Profile mask bits: CBP 0x01, CHP 0x02. [verify]
const PROFILE_CBP: u8 = 0x01;
const PROFILE_CHP: u8 = 0x02;
const PROFILE_MASK: u8 = PROFILE_CBP | PROFILE_CHP;

/// Level mask bits, lowest first: 3.1, 3.2, 4.0, 4.1, 4.2. [verify]
const LEVEL_MASK: u8 = 0x1f;

/// The video and the H.264 codec list of `wfd_video_formats`.
///
/// `native` is the raw byte: the low 3 bits pick the table, and the upper 5
/// bits are the bit index in that table. `preferred` is 0 or 1. An empty
/// `codecs` list is the word `none`, and `none()` is its only canonical value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFormats {
    pub native: u8,
    pub preferred: u8,
    pub codecs: Vec<H264Codec>,
}

impl VideoFormats {
    /// The `none` value: no codecs, native and preferred zero.
    pub fn none() -> Self {
        Self {
            native: 0,
            preferred: 0,
            codecs: Vec::new(),
        }
    }

    /// Parses a `wfd_video_formats` value. The first codec shares its entry with
    /// the native and preferred fields, so that entry has 13 fields.
    pub fn parse(text: &str) -> Result<Self, ParamError> {
        let entries = split_list(text)?;
        if matches!(entries.as_slice(), [only] if only.eq_ignore_ascii_case("none")) {
            return Ok(Self::none());
        }
        let (first, rest) = entries.split_first().ok_or(ParamError::BadValue)?;
        let first_fields: Vec<&str> = first.split(' ').collect();
        let [native_text, preferred_text, codec_fields @ ..] = first_fields.as_slice() else {
            return Err(ParamError::BadValue);
        };
        let native = parse_native(native_text)?;
        let preferred = parse_preferred(preferred_text)?;
        let mut codecs = Vec::with_capacity(entries.len());
        codecs.push(H264Codec::from_fields(codec_fields)?);
        for entry in rest {
            let fields: Vec<&str> = entry.split(' ').collect();
            codecs.push(H264Codec::from_fields(&fields)?);
        }
        Ok(Self {
            native,
            preferred,
            codecs,
        })
    }
}

impl fmt::Display for VideoFormats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.codecs.is_empty() {
            return f.write_str("none");
        }
        write!(f, "{:02X} {:02X}", self.native, self.preferred)?;
        for (i, codec) in self.codecs.iter().enumerate() {
            f.write_str(if i == 0 { " " } else { ", " })?;
            codec.write_fields(f)?;
        }
        Ok(())
    }
}

/// The table a `native` byte names, or `None` for table 3 to 7.
fn native_table(native: u8) -> Option<Table> {
    match native & NATIVE_TABLE_MASK {
        0 => Some(Table::Cea),
        1 => Some(Table::Vesa),
        2 => Some(Table::Hh),
        _ => None,
    }
}

fn parse_native(text: &str) -> Result<u8, ParamError> {
    let native: u8 = parse_hex_as(text, 2)?;
    if native_table(native).is_some() {
        Ok(native)
    } else {
        Err(ParamError::BadValue)
    }
}

fn parse_preferred(text: &str) -> Result<u8, ParamError> {
    match parse_hex_as::<u8>(text, 2)? {
        preferred @ (0 | 1) => Ok(preferred),
        _ => Err(ParamError::BadValue),
    }
}

/// One H.264 codec entry of `wfd_video_formats`: profile, level, and the three
/// resolution masks, then the latency, slice and frame-rate fields, and the
/// largest resolution the sink takes (`none` when there is no limit). [verify]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct H264Codec {
    /// CBP 0x01, CHP 0x02.
    pub profile: u8,
    /// 3.1 0x01, 3.2 0x02, 4.0 0x04, 4.1 0x08, 4.2 0x10.
    pub level: u8,
    /// Bit `n` is CEA table entry `n`.
    pub cea: u32,
    /// Bit `n` is VESA table entry `n`.
    pub vesa: u32,
    /// Bit `n` is HH table entry `n`.
    pub hh: u32,
    pub latency: u8,
    pub min_slice_size: u16,
    pub slice_enc_params: u16,
    pub frame_rate_control: u8,
    pub max_hres: Option<u16>,
    pub max_vres: Option<u16>,
}

impl H264Codec {
    /// Parses the 11 fields of one codec. The field count and each width are
    /// checked before any value is built.
    fn from_fields(fields: &[&str]) -> Result<Self, ParamError> {
        let [
            profile,
            level,
            cea,
            vesa,
            hh,
            latency,
            min_slice_size,
            slice_enc_params,
            frame_rate_control,
            max_hres,
            max_vres,
        ] = fields
        else {
            return Err(ParamError::BadValue);
        };
        let profile: u8 = parse_hex_as(profile, 2)?;
        // A codec names at least one profile and one level, and nothing outside
        // the known bits. Anything else is a value we do not understand.
        if profile == 0 || profile & !PROFILE_MASK != 0 {
            return Err(ParamError::BadValue);
        }
        let level: u8 = parse_hex_as(level, 2)?;
        if level == 0 || level & !LEVEL_MASK != 0 {
            return Err(ParamError::BadValue);
        }
        Ok(Self {
            profile,
            level,
            cea: parse_hex_as(cea, 8)?,
            vesa: parse_hex_as(vesa, 8)?,
            hh: parse_hex_as(hh, 8)?,
            latency: parse_hex_as(latency, 2)?,
            min_slice_size: parse_hex_as(min_slice_size, 4)?,
            slice_enc_params: parse_hex_as(slice_enc_params, 4)?,
            frame_rate_control: parse_hex_as(frame_rate_control, 2)?,
            max_hres: parse_max_resolution(max_hres)?,
            max_vres: parse_max_resolution(max_vres)?,
        })
    }

    /// Writes the 11 fields, space-separated, with no leading or trailing blank.
    fn write_fields(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:02X} {:02X} {:08X} {:08X} {:08X} {:02X} {:04X} {:04X} {:02X} ",
            self.profile,
            self.level,
            self.cea,
            self.vesa,
            self.hh,
            self.latency,
            self.min_slice_size,
            self.slice_enc_params,
            self.frame_rate_control,
        )?;
        write_max_resolution(f, self.max_hres)?;
        f.write_str(" ")?;
        write_max_resolution(f, self.max_vres)
    }

    /// The one profile, level and mode this codec names, for a sink that must
    /// pick exactly one. It fails unless there is exactly one profile bit, one
    /// level bit, and one mode bit across `cea`, `vesa` and `hh` that is a known
    /// mode. Everything else is `BadValue`.
    pub fn single_mode(&self) -> Result<(Profile, Level, VideoMode), ParamError> {
        let profile = match self.profile {
            PROFILE_CBP => Profile::Cbp,
            PROFILE_CHP => Profile::Chp,
            _ => return Err(ParamError::BadValue),
        };
        let level = match self.level {
            0x01 => Level::L3_1,
            0x02 => Level::L3_2,
            0x04 => Level::L4_0,
            0x08 => Level::L4_1,
            0x10 => Level::L4_2,
            _ => return Err(ParamError::BadValue),
        };
        // Collect the tables that have any bit set. Exactly one table with
        // exactly one bit is the only valid choice.
        let set: Vec<(Table, u32)> = [
            (Table::Cea, self.cea),
            (Table::Vesa, self.vesa),
            (Table::Hh, self.hh),
        ]
        .into_iter()
        .filter(|(_, mask)| *mask != 0)
        .collect();
        let [(table, mask)] = set.as_slice() else {
            return Err(ParamError::BadValue);
        };
        let bit = single_bit(*mask).ok_or(ParamError::BadValue)?;
        let mode = mode_for_bit(*table, bit).ok_or(ParamError::BadValue)?;
        Ok((profile, level, mode))
    }

    /// Whether `self`, a choice, lies inside `advertised`, what the sink offered.
    /// Profile and the three masks must be subsets. For the level, the chosen
    /// level must be no higher than the highest advertised one. A choice with no
    /// profile or no level is never inside anything.
    pub fn is_subset_of(&self, advertised: &H264Codec) -> bool {
        self.profile != 0
            && self.level != 0
            && self.profile & !advertised.profile == 0
            && level_top(self.level) <= level_top(advertised.level)
            && self.cea & !advertised.cea == 0
            && self.vesa & !advertised.vesa == 0
            && self.hh & !advertised.hh == 0
    }
}

/// The highest set bit of a level mask, counted from 1, so 0 for no bit. The
/// bits are ordered by level, so this is the highest level named.
fn level_top(level: u8) -> u32 {
    u8::BITS - level.leading_zeros()
}

/// `none` is `None`. Any other value is 4 hex digits.
fn parse_max_resolution(text: &str) -> Result<Option<u16>, ParamError> {
    if text.eq_ignore_ascii_case("none") {
        Ok(None)
    } else {
        parse_hex_as(text, 4).map(Some)
    }
}

fn write_max_resolution(f: &mut fmt::Formatter<'_>, value: Option<u16>) -> fmt::Result {
    match value {
        Some(value) => write!(f, "{value:04X}"),
        None => f.write_str("none"),
    }
}

/// The H.264 profile of a single choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// Constrained Baseline.
    Cbp,
    /// Constrained High.
    Chp,
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Profile::Cbp => "CBP",
            Profile::Chp => "CHP",
        })
    }
}

/// The H.264 level of a single choice. [verify]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    L3_1,
    L3_2,
    L4_0,
    L4_1,
    L4_2,
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Level::L3_1 => "3.1",
            Level::L3_2 => "3.2",
            Level::L4_0 => "4.0",
            Level::L4_1 => "4.1",
            Level::L4_2 => "4.2",
        })
    }
}

/// Which resolution table a bit belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Table {
    Cea,
    Vesa,
    Hh,
}

/// One resolution a bit names. The refresh rate is in Hz, and `interlaced` is
/// true for an `i` mode. [verify]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoMode {
    pub table: Table,
    pub bit: u8,
    pub width: u16,
    pub height: u16,
    pub fps: u8,
    pub interlaced: bool,
}

/// The resolution of one bit in one table, or `None` if the bit has no verified
/// entry. A bit with no entry still stays valid in a mask.
pub fn mode_for_bit(table: Table, bit: u8) -> Option<VideoMode> {
    let rows = match table {
        Table::Cea => CEA,
        Table::Vesa => VESA,
        Table::Hh => HH,
    };
    rows.iter()
        .find(|(row_bit, _, _, _, _)| *row_bit == bit)
        .map(|&(bit, width, height, fps, interlaced)| VideoMode {
            table,
            bit,
            width,
            height,
            fps,
            interlaced,
        })
}

/// Columns: bit, width, height, refresh rate, interlaced. [verify] Checked
/// against miraclecast's `resolutions_cea` at commit `0b7f1f1f`, which matches
/// every row. The bits with no row are unknown.
const CEA: &[(u8, u16, u16, u8, bool)] = &[
    (0, 640, 480, 60, false),
    (1, 720, 480, 60, false),
    (2, 720, 480, 60, true),
    (3, 720, 576, 50, false),
    (4, 720, 576, 50, true),
    (5, 1280, 720, 30, false),
    (6, 1280, 720, 60, false),
    (7, 1920, 1080, 30, false),
    (8, 1920, 1080, 60, false),
    (9, 1920, 1080, 60, true),
    (10, 1280, 720, 25, false),
    (11, 1280, 720, 50, false),
    (12, 1920, 1080, 25, false),
    (13, 1920, 1080, 50, false),
    (14, 1920, 1080, 50, true),
    (15, 1280, 720, 24, false),
    (16, 1920, 1080, 24, false),
];

/// Columns as in [`CEA`]. [verify] Bits 4, 5, 16 and 17 are left out, because
/// the two sources disagree: the spec as remembered here has 1152x864 and
/// 1400x1050, and miraclecast's `resolutions_vesa` has 1152x854 and 1440x1050.
/// Bits 24 to 28 come from miraclecast only. Bits 29 to 31 are not in either.
const VESA: &[(u8, u16, u16, u8, bool)] = &[
    (0, 800, 600, 30, false),
    (1, 800, 600, 60, false),
    (2, 1024, 768, 30, false),
    (3, 1024, 768, 60, false),
    (6, 1280, 768, 30, false),
    (7, 1280, 768, 60, false),
    (8, 1280, 800, 30, false),
    (9, 1280, 800, 60, false),
    (10, 1360, 768, 30, false),
    (11, 1360, 768, 60, false),
    (12, 1366, 768, 30, false),
    (13, 1366, 768, 60, false),
    (14, 1280, 1024, 30, false),
    (15, 1280, 1024, 60, false),
    (18, 1440, 900, 30, false),
    (19, 1440, 900, 60, false),
    (20, 1600, 900, 30, false),
    (21, 1600, 900, 60, false),
    (22, 1600, 1200, 30, false),
    (23, 1600, 1200, 60, false),
    (24, 1680, 1024, 30, false),
    (25, 1680, 1024, 60, false),
    (26, 1680, 1050, 30, false),
    (27, 1680, 1050, 60, false),
    (28, 1920, 1200, 30, false),
];

/// Columns as in [`CEA`]. [verify] Matches miraclecast's `resolutions_hh` at
/// commit `0b7f1f1f` on every row.
const HH: &[(u8, u16, u16, u8, bool)] = &[
    (0, 800, 480, 30, false),
    (1, 800, 480, 60, false),
    (2, 854, 480, 30, false),
    (3, 854, 480, 60, false),
    (4, 864, 480, 30, false),
    (5, 864, 480, 60, false),
    (6, 640, 360, 30, false),
    (7, 640, 360, 60, false),
    (8, 960, 540, 30, false),
    (9, 960, 540, 60, false),
    (10, 848, 480, 30, false),
    (11, 848, 480, 60, false),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtsp::MAX_LINE;

    /// The sample from the brief, which is the shape miraclecast writes.
    const SAMPLE: &str = "00 00 02 10 0001FFFF 1FFFFFFF 00000FFF 00 0000 0000 00 none none";

    /// The line miraclecast's `ctl-sink.c` writes, with example masks. Its
    /// profile is 03 and its frame-rate control is 10, unlike `SAMPLE`.
    const SOURCE_SHAPE: &str = "00 00 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none";

    /// A desktop-like value: CEA progressive modes, native 1080p60, preferred
    /// mode 1, and a 1920x1080 limit.
    const DESKTOP: &str = "40 01 03 10 0001BDEB 00000000 00000000 00 0000 0000 10 0780 0438";

    /// Two codecs, separated by `, `.
    const TWO: &str = "00 00 03 10 00000001 00000000 00000000 00 0000 0000 10 none none, \
                       02 08 00000100 00000000 00000000 01 0100 0002 00 0780 0438";

    const SAMPLES: [&str; 5] = [SAMPLE, SOURCE_SHAPE, DESKTOP, TWO, "none"];

    fn codec(profile: u8, level: u8, cea: u32, vesa: u32, hh: u32) -> H264Codec {
        H264Codec {
            profile,
            level,
            cea,
            vesa,
            hh,
            latency: 0,
            min_slice_size: 0,
            slice_enc_params: 0,
            frame_rate_control: 0,
            max_hres: None,
            max_vres: None,
        }
    }

    fn parse_one(text: &str) -> Result<VideoFormats, ParamError> {
        VideoFormats::parse(text)
    }

    /// The one codec of a value that has exactly one.
    fn first_codec(text: &str) -> H264Codec {
        VideoFormats::parse(text).unwrap().codecs.remove(0)
    }

    #[test]
    fn progressive_cea_mask_is_0001bdeb() {
        // The progressive rows, OR-ed into one mask. A flipped row changes it.
        let mask = CEA
            .iter()
            .filter(|(_, _, _, _, interlaced)| !*interlaced)
            .fold(0u32, |mask, (bit, _, _, _, _)| {
                mask | (1 << u32::from(*bit))
            });
        assert_eq!(mask, 0x0001_BDEB);
    }

    #[test]
    fn tables_have_no_duplicate_bits() {
        for rows in [CEA, VESA, HH] {
            let mut bits: Vec<u8> = rows.iter().map(|(bit, _, _, _, _)| *bit).collect();
            let before = bits.len();
            bits.sort_unstable();
            bits.dedup();
            assert_eq!(bits.len(), before);
        }
    }

    #[test]
    fn mode_for_bit_gives_known_rows_and_none_for_unknown() {
        assert_eq!(
            mode_for_bit(Table::Cea, 0),
            Some(VideoMode {
                table: Table::Cea,
                bit: 0,
                width: 640,
                height: 480,
                fps: 60,
                interlaced: false,
            })
        );
        assert_eq!(
            mode_for_bit(Table::Cea, 2).map(|m| m.interlaced),
            Some(true)
        );
        assert_eq!(mode_for_bit(Table::Cea, 17), None);
        assert_eq!(mode_for_bit(Table::Vesa, 28).map(|m| m.height), Some(1200));
        // Unverified: the two sources disagree, so the bit has no mode.
        for bit in [4, 5, 16, 17, 29, 31] {
            assert_eq!(mode_for_bit(Table::Vesa, bit), None, "vesa bit {bit}");
        }
        assert_eq!(mode_for_bit(Table::Hh, 11).map(|m| m.width), Some(848));
        assert_eq!(mode_for_bit(Table::Hh, 12), None);
    }

    #[test]
    fn miraclecast_shape_sample_parses() {
        let parsed = parse_one(SAMPLE).unwrap();
        assert_eq!(parsed.native, 0);
        assert_eq!(parsed.preferred, 0);
        assert_eq!(parsed.codecs.len(), 1);
        let codec = &parsed.codecs[0];
        assert_eq!(codec.profile, 0x02);
        assert_eq!(codec.level, 0x10);
        assert_eq!(codec.cea, 0x0001_FFFF);
        assert_eq!(codec.vesa, 0x1FFF_FFFF);
        assert_eq!(codec.hh, 0x0000_0FFF);
        assert_eq!(codec.max_hres, None);
        assert_eq!(codec.max_vres, None);
    }

    #[test]
    fn source_shape_sample_parses() {
        let codec = first_codec(SOURCE_SHAPE);
        assert_eq!(codec.profile, 0x03);
        assert_eq!(codec.frame_rate_control, 0x10);
        assert_eq!(codec.cea, 0x0001_BDEB);
    }

    #[test]
    fn desktop_sample_has_limits_and_preferred_mode() {
        let parsed = parse_one(DESKTOP).unwrap();
        assert_eq!(parsed.native, 0x40);
        assert_eq!(parsed.preferred, 1);
        assert_eq!(parsed.codecs[0].cea, 0x0001_BDEB);
        assert_eq!(parsed.codecs[0].max_hres, Some(1920));
        assert_eq!(parsed.codecs[0].max_vres, Some(1080));
    }

    #[test]
    fn two_codec_value_parses_in_order() {
        let parsed = parse_one(TWO).unwrap();
        assert_eq!(parsed.codecs.len(), 2);
        assert_eq!(parsed.codecs[0].cea, 1);
        assert_eq!(parsed.codecs[1].profile, 0x02);
        assert_eq!(parsed.codecs[1].level, 0x08);
        assert_eq!(parsed.codecs[1].cea, 0x100);
        assert_eq!(parsed.codecs[1].latency, 1);
        assert_eq!(parsed.codecs[1].min_slice_size, 0x0100);
    }

    #[test]
    fn round_trips_for_each_sample() {
        for text in SAMPLES {
            let parsed = parse_one(text).unwrap();
            let shown = parsed.to_string();
            assert_eq!(parse_one(&shown), Ok(parsed.clone()), "{text}");
            // Display is canonical: a second round trip gives the same text.
            assert_eq!(parse_one(&shown).unwrap().to_string(), shown);
        }
    }

    #[test]
    fn display_writes_uppercase_hex_and_none() {
        assert_eq!(
            parse_one("00 00 02 10 01ffffff 1fffffff 00000fff 0a 0000 0000 00 none none")
                .unwrap()
                .to_string(),
            "00 00 02 10 01FFFFFF 1FFFFFFF 00000FFF 0A 0000 0000 00 none none"
        );
        assert_eq!(VideoFormats::none().to_string(), "none");
        assert_eq!(parse_one("none"), Ok(VideoFormats::none()));
        assert_eq!(parse_one("NONE"), Ok(VideoFormats::none()));
    }

    #[test]
    fn lowercase_hex_is_accepted_and_written_uppercase() {
        let lower = parse_one("40 01 03 10 0001bdeb 00000000 00000000 00 0000 0000 10 0780 0438");
        assert_eq!(lower, parse_one(DESKTOP));
        assert!(lower.unwrap().to_string().contains("0001BDEB"));
    }

    #[test]
    fn codecs_are_capped_at_four() {
        let codec = "02 08 00000100 00000000 00000000 00 0000 0000 00 none none";
        let four = format!("{SAMPLE}, {codec}, {codec}, {codec}");
        assert_eq!(parse_one(&four).unwrap().codecs.len(), 4);
        let five = format!("{four}, {codec}");
        assert_eq!(parse_one(&five), Err(ParamError::BadValue));
    }

    #[test]
    fn spaces_are_tolerated_only_next_to_the_comma() {
        let canonical = parse_one(TWO).unwrap();
        let spaced = TWO.replace(", ", " ,   ");
        assert_eq!(parse_one(&spaced), Ok(canonical));
        // A blank at either end of the whole value is not around a comma. The
        // leading one lands in the native field, the trailing one adds a field.
        assert_eq!(parse_one(&format!(" {SAMPLE}")), Err(ParamError::BadHex));
        assert_eq!(parse_one(&format!("{SAMPLE} ")), Err(ParamError::BadValue));
        assert_eq!(
            parse_one(&SAMPLE.replace("00 00 02", "00  00 02")),
            Err(ParamError::BadHex)
        );
    }

    #[test]
    fn single_mode_accepts_cbp_3_1_with_cea_bit_0() {
        let c = codec(0x01, 0x01, 0x01, 0, 0);
        let (profile, level, mode) = c.single_mode().unwrap();
        assert_eq!(profile, Profile::Cbp);
        assert_eq!(level, Level::L3_1);
        assert_eq!(
            mode,
            VideoMode {
                table: Table::Cea,
                bit: 0,
                width: 640,
                height: 480,
                fps: 60,
                interlaced: false,
            }
        );
    }

    #[test]
    fn single_mode_accepts_chp_4_2_with_cea_bit_8() {
        let c = codec(0x02, 0x10, 0x100, 0, 0);
        let (profile, level, mode) = c.single_mode().unwrap();
        assert_eq!((profile, level), (Profile::Chp, Level::L4_2));
        assert_eq!((mode.width, mode.height, mode.fps), (1920, 1080, 60));
    }

    #[test]
    fn single_mode_rejects_every_bad_choice() {
        let bad = [
            // Two mode bits in one table.
            codec(0x01, 0x01, 0x03, 0, 0),
            // Two mode bits across two tables.
            codec(0x01, 0x01, 0x01, 0x01, 0),
            // No mode bit at all.
            codec(0x01, 0x01, 0, 0, 0),
            // A set bit with no mode: CEA 17 has no row, nor does VESA 4.
            codec(0x01, 0x01, 0x0002_0000, 0, 0),
            codec(0x01, 0x01, 0, 0x10, 0),
            // Two levels.
            codec(0x01, 0x03, 0x01, 0, 0),
            // Both profiles.
            codec(0x03, 0x01, 0x01, 0, 0),
            // No profile, no level, or a bit outside the known ones.
            codec(0x00, 0x01, 0x01, 0, 0),
            codec(0x01, 0x00, 0x01, 0, 0),
            codec(0x04, 0x01, 0x01, 0, 0),
            codec(0x01, 0x20, 0x01, 0, 0),
        ];
        for c in bad {
            assert_eq!(
                c.single_mode().map(|_| ()),
                Err(ParamError::BadValue),
                "{c:?}"
            );
        }
    }

    #[test]
    fn single_mode_works_from_a_parsed_value() {
        // CHP 4.2 with CEA bit 8 is 1080p60 in one parsed codec.
        let text = "00 00 02 10 00000100 00000000 00000000 00 0000 0000 10 none none";
        let (profile, level, mode) = first_codec(text).single_mode().unwrap();
        assert_eq!((profile, level), (Profile::Chp, Level::L4_2));
        assert_eq!((mode.bit, mode.width, mode.height), (8, 1920, 1080));
        // The sample has many bits in each mask, so it must be refused.
        assert_eq!(
            first_codec(SAMPLE).single_mode().map(|_| ()),
            Err(ParamError::BadValue)
        );
    }

    #[test]
    fn subset_accepts_a_choice_inside_the_advertised_codec() {
        let advertised = codec(0x03, 0x10, 0x0001_BDEB, 0x0FFF_FFFF, 0xFFF);
        assert!(codec(0x01, 0x01, 0x01, 0, 0).is_subset_of(&advertised));
        assert!(codec(0x02, 0x10, 0x0001_BDEB, 0, 0).is_subset_of(&advertised));
        // The same codec is inside itself.
        assert!(advertised.is_subset_of(&advertised));
    }

    #[test]
    fn subset_rejects_profile_mask_bits_not_advertised() {
        let advertised = codec(0x01, 0x10, 0x01, 0, 0);
        assert!(!codec(0x02, 0x10, 0x01, 0, 0).is_subset_of(&advertised));
        assert!(!codec(0x03, 0x10, 0x01, 0, 0).is_subset_of(&advertised));
    }

    #[test]
    fn subset_rejects_mode_bits_not_advertised_in_any_table() {
        let advertised = codec(0x03, 0x10, 0x0001_BDEB, 0x0000_0001, 0x0000_0001);
        // CEA bit 2 is interlaced, so it is not in the progressive mask.
        assert!(!codec(0x01, 0x01, 0x04, 0, 0).is_subset_of(&advertised));
        assert!(!codec(0x01, 0x01, 0, 0x02, 0).is_subset_of(&advertised));
        assert!(!codec(0x01, 0x01, 0, 0, 0x02).is_subset_of(&advertised));
    }

    #[test]
    fn subset_level_means_no_higher_than_the_advertised_top() {
        let advertised = codec(0x03, 0x08, 0x01, 0, 0);
        // 4.0 is below 4.1, and 3.1 is below both.
        assert!(codec(0x03, 0x04, 0x01, 0, 0).is_subset_of(&advertised));
        assert!(codec(0x03, 0x01, 0x01, 0, 0).is_subset_of(&advertised));
        // 4.2 is above 4.1.
        assert!(!codec(0x03, 0x10, 0x01, 0, 0).is_subset_of(&advertised));
    }

    #[test]
    fn subset_refuses_a_choice_with_no_profile_or_level() {
        let advertised = codec(0x03, 0x1f, 0x01, 0, 0);
        assert!(!codec(0x00, 0x01, 0x01, 0, 0).is_subset_of(&advertised));
        assert!(!codec(0x01, 0x00, 0x01, 0, 0).is_subset_of(&advertised));
        assert!(!codec(0x01, 0x01, 0x01, 0, 0).is_subset_of(&codec(0x01, 0x00, 0x01, 0, 0)));
    }

    #[test]
    fn malformed_values_are_refused() {
        let bad: Vec<String> = vec![
            // Empty, and the bare separators.
            String::new(),
            ",".to_owned(),
            format!("{SAMPLE},"),
            format!("{SAMPLE}, "),
            format!(", {SAMPLE}"),
            // Wrong field counts, in the first entry and in a later one.
            "00 00 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none".to_owned(),
            "00 00 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none none".to_owned(),
            "00 00 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none, 03 10 0001BDEB"
                .to_owned(),
            "00 00".to_owned(),
            // A 3-digit field, a 7-digit mask, a 1-digit native.
            "00 00 03 10 0001BDE 1FFFFFFF 00000FFF 00 0000 0000 10 none none".to_owned(),
            "00 00 03 10 0001BDEB 1FFFFFFF 00000FFF 000 0000 0000 10 none none".to_owned(),
            "0 00 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none".to_owned(),
            // `+1` and `0x` in a hex field.
            "00 00 03 10 0001BDEB 1FFFFFFF 00000FFF +1 0000 0000 10 none none".to_owned(),
            "00 00 03 10 0001BDEB 1FFFFFFF 00000FFF 0x 0000 0000 10 none none".to_owned(),
            "0x 00 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none".to_owned(),
            // Max resolution: 5 digits, 3 digits, a word that is not `none`.
            "00 00 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 07800 none".to_owned(),
            "00 00 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 abc none".to_owned(),
            "00 00 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 0780 yes".to_owned(),
            // Native table 3 to 7, a preferred mode other than 0 or 1, and a
            // profile or level outside the known bits, or zero.
            "00 03 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none".to_owned(),
            "07 00 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none".to_owned(),
            "00 02 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none".to_owned(),
            "00 00 00 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none".to_owned(),
            "00 00 04 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none".to_owned(),
            "00 00 03 00 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none".to_owned(),
            "00 00 03 20 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none".to_owned(),
            // `none` mixed with fields, and a word where a field goes.
            "none, none".to_owned(),
            format!("none, {SAMPLE}"),
            format!("{SAMPLE}, none"),
            "00 00 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none none".to_owned(),
            "none 00 00 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none".to_owned(),
            // Doubled blanks inside an entry, and a blank at either end of it.
            "00  00 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none".to_owned(),
            "00 00 03 10 0001BDEB 1FFFFFFF 00000FFF 00 0000 0000 10 none none ".to_owned(),
            // NUL, CR, LF, a tab and non-ASCII.
            format!("{SAMPLE}\r\n"),
            format!("{SAMPLE}\n"),
            format!("{SAMPLE}\0"),
            format!("{SAMPLE}\t"),
            format!("{SAMPLE}\u{e9}"),
            // Five entries.
            format!("{SAMPLE}, {SAMPLE}, {SAMPLE}, {SAMPLE}, {SAMPLE}"),
        ];
        for text in &bad {
            assert!(parse_one(text).is_err(), "accepted {text:?}");
        }
        // A line over MAX_LINE is ValueTooLong, not BadValue.
        let long = format!("none{}", " ".repeat(MAX_LINE));
        assert_eq!(parse_one(&long), Err(ParamError::ValueTooLong));
        let long_codec = format!("{SAMPLE}{}", " ".repeat(MAX_LINE));
        assert_eq!(parse_one(&long_codec), Err(ParamError::ValueTooLong));
    }

    #[test]
    fn value_exactly_at_the_line_limit_is_not_too_long() {
        // Padded with spaces to MAX_LINE. The spaces are not around a comma, so
        // the value is malformed. It is not too long, which is the point.
        let text = format!("{SAMPLE}{}", " ".repeat(MAX_LINE - SAMPLE.len()));
        assert_eq!(text.len(), MAX_LINE);
        assert_eq!(parse_one(&text), Err(ParamError::BadValue));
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
                    // A value that parses must also round-trip and check.
                    if let Ok(parsed) = VideoFormats::parse(text) {
                        assert_eq!(VideoFormats::parse(&parsed.to_string()), Ok(parsed.clone()));
                        for c in &parsed.codecs {
                            let _ = c.single_mode();
                            assert!(c.is_subset_of(c));
                        }
                    }
                }
            }
        }
        // The unmodified samples must still parse, or the loop proves nothing.
        for sample in SAMPLES {
            assert!(parse_one(sample).is_ok(), "{sample}");
        }
    }
}
