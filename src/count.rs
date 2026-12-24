//! Counts as the GNU text utilities read them: a decimal number with an
//! optional size suffix (`b`, `K`, `KB`, `KiB`, ... up to `Q`).

/// The value of `size` (no sign): digits, then an optional suffix; a suffix
/// alone counts one unit. `None` if it is not a count. Values too large
/// become `u64::MAX`.
pub(crate) fn size(size: &str) -> Option<u64> {
    if size.is_empty() {
        return None;
    }
    let trimmed = size.trim_start_matches('0');
    if trimmed.is_empty() {
        return Some(0);
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    let factor = suffix_factor(&trimmed[digits..])?;
    if digits == 0 && trimmed.len() < size.len() {
        // Leading zeros then only a suffix ("0K"): zero.
        return Some(0);
    }
    let number: u128 = if digits == 0 { 1 } else { trimmed[..digits].parse().unwrap_or(u128::MAX) };
    Some(number.checked_mul(factor).map_or(u64::MAX, |v| u64::try_from(v).unwrap_or(u64::MAX)))
}

/// The multiplier a size suffix stands for; `None` if it is not one. @param suffix: the suffix.
pub(crate) fn suffix_factor(suffix: &str) -> Option<u128> {
    if suffix.is_empty() {
        return Some(1);
    }
    if suffix == "b" {
        return Some(512);
    }
    let mut chars = suffix.chars();
    let unit = chars.next()?;
    let power = match unit {
        'k' | 'K' => 1,
        'm' | 'M' => 2,
        'G' => 3,
        'T' => 4,
        'P' => 5,
        'E' => 6,
        'Z' => 7,
        'Y' => 8,
        'R' => 9,
        'Q' => 10,
        _ => return None,
    };
    let base: u128 = match chars.as_str() {
        "" | "iB" => 1024,
        "B" | "D" => 1000,
        _ => return None,
    };
    Some(base.pow(power))
}

/// A count with no suffix, as GNU reads one with `xstrtoimax` and no valid
/// suffixes: leading white space, an optional sign, then only digits. A
/// negative count (other than zero) is not one; values too large become
/// `u64::MAX`.
pub(crate) fn plain(text: &str) -> Option<u64> {
    let text = text.trim_start_matches([' ', '\t', '\n', '\u{b}', '\u{c}', '\r']);
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let zero = digits.bytes().all(|b| b == b'0');
    if negative && !zero {
        return None;
    }
    Some(digits.parse().unwrap_or(u64::MAX))
}

/// What is wrong with a count.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Wrong {
    /// It is no number.
    Text,
    /// Something is behind the number that is no unit.
    Unit,
    /// It is too large.
    Size,
}

impl Wrong {
    /// How GNU's commands say so. @param option: the option, with its dashes; @param value: what it was given.
    pub(crate) fn told(self, option: &str, value: &str) -> String {
        let value = crate::builtin_io::gnu_quote(value);
        match self {
            Self::Text => format!("invalid {option} argument {value}"),
            Self::Unit => format!("invalid suffix in {option} argument {value}"),
            Self::Size => format!("{option} argument {value} too large"),
        }
    }
}

/// A count with a sign and a unit, as `xstrtoimax` reads it: also in base 8 (`010`) and 16 (`0x10`), and a unit alone is one of it.
/// @param text: the count. @param units: the letters that are units here; each may stand before `B` (then it counts in thousands) or `iB`.
pub(crate) fn whole(text: &str, units: &str) -> Result<i128, Wrong> {
    signed(text, units, false)
}

/// [`whole`], but always in base 10. @param text: the count. @param units: the letters that are units here.
pub(crate) fn decimal(text: &str, units: &str) -> Result<i128, Wrong> {
    signed(text, units, true)
}

/// @param text: the count. @param units: the letters that are units here. @param is_decimal: whether a leading zero says nothing of the base.
fn signed(text: &str, units: &str, is_decimal: bool) -> Result<i128, Wrong> {
    let rest = text.trim_start_matches([' ', '\t', '\n', '\u{b}', '\u{c}', '\r']);
    let (sign, digits) = match rest.strip_prefix('-') {
        Some(digits) => (-1, digits),
        None => (1, rest.strip_prefix('+').unwrap_or(rest)),
    };
    let hex =
        digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")).filter(|hex| hex.starts_with(|c: char| c.is_ascii_hexdigit()));
    let (digits, base) = match hex {
        _ if is_decimal => (digits, 10),
        Some(hex) => (hex, 16),
        None => (digits, if digits.starts_with('0') { 8 } else { 10 }),
    };
    let unit = digits.trim_start_matches(|c: char| c.is_digit(base));
    let number = if unit.len() < digits.len() {
        i128::from_str_radix(&digits[..digits.len() - unit.len()], base).ok()
    } else if text.starts_with(|c| units.contains(c)) {
        return whole_units(1, text, units);
    } else {
        return Err(Wrong::Text);
    };
    whole_units(sign * number.ok_or(Wrong::Size)?, unit, units)
}

/// @param number: how many. @param unit: of what. @param units: the letters that are units here.
fn whole_units(number: i128, unit: &str, units: &str) -> Result<i128, Wrong> {
    if !unit.is_empty() && !unit.starts_with(|c| units.contains(c)) {
        return Err(Wrong::Unit);
    }
    let unit = match unit.as_bytes().first() {
        Some(b'g') => unit.replacen('g', "G", 1),
        Some(b't') => unit.replacen('t', "T", 1),
        _ => unit.to_owned(),
    };
    let factor = suffix_factor(&unit).ok_or(Wrong::Unit)?;
    let factor = i128::try_from(factor).map_err(|_| Wrong::Size)?;
    let all = number.checked_mul(factor).ok_or(Wrong::Size)?;
    if (i128::from(i64::MIN)..=i128::from(u64::MAX)).contains(&all) { Ok(all) } else { Err(Wrong::Size) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_counts_take_signs_bases_and_units() {
        let units = "kKmMGgT";
        for (text, want) in [
            ("12", Ok(12)),
            (" +1K", Ok(1024)),
            ("-2kB", Ok(-2000)),
            ("1MiB", Ok(1 << 20)),
            ("1g", Ok(1 << 30)),
            ("K", Ok(1024)),
            ("010", Ok(8)),
            ("0x1fK", Ok(31 << 10)),
            ("0", Ok(0)),
            ("0x", Err(Wrong::Unit)),
            ("08", Err(Wrong::Unit)),
            ("", Err(Wrong::Text)),
            ("-", Err(Wrong::Text)),
            ("x", Err(Wrong::Text)),
            ("1x", Err(Wrong::Unit)),
            ("1Kx", Err(Wrong::Unit)),
            ("1P", Err(Wrong::Unit)),
            ("99999999999999999999", Err(Wrong::Size)),
            ("99999999T", Err(Wrong::Size)),
        ] {
            assert_eq!(whole(text, units), want, "{text:?}");
        }
    }

    #[test]
    fn a_decimal_count_knows_no_other_base() {
        for (text, want) in [("010", Ok(10)), ("0x10", Err(Wrong::Unit)), ("-08K", Ok(-8192)), ("K", Ok(1024)), ("", Err(Wrong::Text))] {
            assert_eq!(decimal(text, "K"), want, "{text:?}");
        }
    }

    #[test]
    fn plain_counts_take_no_suffix() {
        for (text, want) in [
            ("0", Some(0)),
            ("12", Some(12)),
            ("+1", Some(1)),
            (" 1", Some(1)),
            ("\t+7", Some(7)),
            ("-0", Some(0)),
            ("99999999999999999999", Some(u64::MAX)),
            ("-1", None),
            ("-99999999999999999999", None),
            ("1k", None),
            ("1 ", None),
            ("", None),
            ("+", None),
            ("x", None),
            ("+-1", None),
        ] {
            assert_eq!(plain(text), want, "{text:?}");
        }
    }
}
