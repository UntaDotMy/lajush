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

/// The multiplier a size suffix stands for; `None` if it is not one.
fn suffix_factor(suffix: &str) -> Option<u128> {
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
