//! Plain decimal digits for parameter values.
//!
//! Each helper checks every byte before anything is parsed, because
//! `str::parse` accepts a leading `+`, and a wire value must be plain digits.
//! The value is then built with checked arithmetic, so an oversize number is an
//! error, not a wrap-around. The video and audio format parsers reuse these,
//! so keep them generic. Hex fields are fixed-width and take the same approach.

use super::ParamError;

/// One to `max_digits` ASCII digits, with no sign and no spaces. Leading zeros
/// count towards `max_digits`, and the length is checked before any arithmetic.
pub(crate) fn parse_dec_u32(text: &str, max_digits: usize) -> Result<u32, ParamError> {
    let length_ok = (1..=max_digits).contains(&text.len());
    if !length_ok || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ParamError::BadNumber);
    }
    text.bytes()
        .try_fold(0u32, |acc: u32, b: u8| -> Option<u32> {
            acc.checked_mul(10)?
                .checked_add(char::from(b).to_digit(10)?)
        })
        .ok_or(ParamError::BadNumber)
}

/// `parse_dec_u32` for a 16-bit field such as a port. Values above `u16::MAX`
/// are an error.
pub(crate) fn parse_dec_u16(text: &str, max_digits: usize) -> Result<u16, ParamError> {
    let value = parse_dec_u32(text, max_digits)?;
    u16::try_from(value).map_err(|_| ParamError::BadNumber)
}

/// Exactly `width` ASCII hex digits, upper or lower case, with no sign, no `0x`
/// and no spaces. A fixed width is needed because the format fields are fixed:
/// `0F` and `F` are different wire values. `width` must be 1 to 16, since a
/// `u64` holds 16 hex digits.
pub(crate) fn parse_hex_exact(text: &str, width: usize) -> Result<u64, ParamError> {
    let width_ok = (1..=16).contains(&width);
    if !width_ok || text.len() != width || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ParamError::BadHex);
    }
    text.bytes()
        .try_fold(0u64, |acc: u64, b: u8| -> Option<u64> {
            acc.checked_mul(16)?
                .checked_add(u64::from(char::from(b).to_digit(16)?))
        })
        .ok_or(ParamError::BadHex)
}

/// `parse_hex_exact` for a field that must also fit its Rust type, such as a
/// `u8` latency. The width already bounds the value, so the conversion is a
/// second check, not a truncation.
pub(crate) fn parse_hex_as<T: TryFrom<u64>>(text: &str, width: usize) -> Result<T, ParamError> {
    let value = parse_hex_exact(text, width)?;
    T::try_from(value).map_err(|_| ParamError::BadHex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dec_accepts_plain_digits() {
        assert_eq!(parse_dec_u32("0", 1), Ok(0));
        assert_eq!(parse_dec_u32("80", 5), Ok(80));
        assert_eq!(parse_dec_u32("0080", 4), Ok(80));
        assert_eq!(parse_dec_u32("4294967295", 10), Ok(u32::MAX));
        assert_eq!(parse_dec_u16("65535", 5), Ok(u16::MAX));
    }

    #[test]
    fn dec_u32_rejects_a_sign_prefix() {
        assert_eq!(parse_dec_u32("+80", 5), Err(ParamError::BadNumber));
        assert_eq!(parse_dec_u32("-1", 5), Err(ParamError::BadNumber));
    }

    #[test]
    fn dec_u16_rejects_a_plus_sign() {
        // `str::parse` would take "+80"; the digit check must refuse it first.
        assert_eq!(parse_dec_u16("+80", 5), Err(ParamError::BadNumber));
        assert_eq!(parse_dec_u16("+1", 5), Err(ParamError::BadNumber));
    }

    #[test]
    fn dec_rejects_hex_space_empty_and_non_ascii_digits() {
        for bad in ["", "0x50", "5 0", " 80", "80 ", "8\n0", "\u{663}"] {
            assert_eq!(parse_dec_u32(bad, 5), Err(ParamError::BadNumber), "{bad:?}");
            assert_eq!(parse_dec_u16(bad, 5), Err(ParamError::BadNumber), "{bad:?}");
        }
    }

    #[test]
    fn dec_rejects_too_many_digits_including_leading_zeros() {
        assert_eq!(parse_dec_u32("123456", 5), Err(ParamError::BadNumber));
        assert_eq!(parse_dec_u32("00000001", 5), Err(ParamError::BadNumber));
        let twenty = "1".repeat(20);
        assert_eq!(parse_dec_u32(&twenty, 10), Err(ParamError::BadNumber));
    }

    #[test]
    fn dec_rejects_overflow_without_wrapping() {
        assert_eq!(parse_dec_u32("4294967296", 10), Err(ParamError::BadNumber));
        assert_eq!(parse_dec_u16("65536", 5), Err(ParamError::BadNumber));
        assert_eq!(
            parse_dec_u32("99999999999999999999", 20),
            Err(ParamError::BadNumber)
        );
    }

    #[test]
    fn hex_accepts_exact_width_in_either_case() {
        assert_eq!(parse_hex_exact("10", 2), Ok(0x10));
        assert_eq!(parse_hex_exact("0a", 2), Ok(0x0a));
        assert_eq!(parse_hex_exact("0A", 2), Ok(0x0a));
        assert_eq!(parse_hex_exact("0001bdeb", 8), Ok(0x1bdeb));
        assert_eq!(parse_hex_exact("FFFFFFFF", 8), Ok(u64::from(u32::MAX)));
        assert_eq!(parse_hex_exact("FFFFFFFFFFFFFFFF", 16), Ok(u64::MAX));
    }

    #[test]
    fn hex_rejects_wrong_width_including_short_and_long() {
        // Fixed width: a short field is not padded, and a long one is not cut.
        assert_eq!(parse_hex_exact("0", 2), Err(ParamError::BadHex));
        assert_eq!(parse_hex_exact("0001BDE", 8), Err(ParamError::BadHex));
        assert_eq!(parse_hex_exact("000", 2), Err(ParamError::BadHex));
        assert_eq!(parse_hex_exact("", 2), Err(ParamError::BadHex));
        assert_eq!(parse_hex_exact("00", 0), Err(ParamError::BadHex));
    }

    #[test]
    fn hex_rejects_sign_prefix_space_and_non_hex() {
        for bad in [
            "+1", "-1", "0x", "x0", " 1", "1 ", "0 ", "G0", "g0", "\u{663}1", "1\n",
        ] {
            assert_eq!(parse_hex_exact(bad, 2), Err(ParamError::BadHex), "{bad:?}");
        }
        // `from_str_radix` would take "+1"; the digit check must refuse it first.
        assert_eq!(parse_hex_exact("+FFFFFFF", 8), Err(ParamError::BadHex));
    }

    #[test]
    fn hex_as_checks_the_type_and_the_width() {
        assert_eq!(parse_hex_as::<u8>("ff", 2), Ok(0xff));
        assert_eq!(parse_hex_as::<u16>("0780", 4), Ok(0x0780));
        assert_eq!(parse_hex_as::<u32>("FFFFFFFF", 8), Ok(u32::MAX));
        assert_eq!(parse_hex_as::<u8>("+1", 2), Err(ParamError::BadHex));
    }
}
