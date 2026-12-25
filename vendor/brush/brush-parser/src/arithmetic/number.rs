//! The numbers of shell arithmetic.

/// Whether a character can stand in a number, behind its first digit.
///
/// # Arguments
///
/// * `c` - The character.
pub(super) const fn has(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '#' | '@' | '_')
}

/// Reads a number: a decimal, octal (`017`) or hexadecimal one (`0x1f`), or one of another base
/// (`2#101`). One that is too large wraps around, as in bash. What's wrong with any other is said
/// in bash's words.
///
/// # Arguments
///
/// * `text` - The number.
pub(super) fn read(text: &str) -> Result<i64, &'static str> {
    let hexadecimal = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"));
    let octal = text.strip_prefix('0').filter(|rest| !rest.is_empty());
    let (mut base, mut has_base, digits) = match (hexadecimal, octal) {
        (Some(digits), _) => (16, true, digits),
        (_, Some(digits)) => (8, true, digits),
        _ => (10, false, text),
    };
    let mut value = 0_i64;
    let mut digits = digits.chars().peekable();
    while let Some(c) = digits.next() {
        if c == '#' {
            if has_base {
                return Err("invalid number");
            }
            if !(2..=64).contains(&value) {
                return Err("invalid arithmetic base");
            }
            if !digits.peek().is_some_and(|&c| has(c) && c != '#') {
                return Err("invalid integer constant");
            }
            (base, has_base, value) = (value, true, 0);
            continue;
        }
        let digit = i64::from(match c {
            '0'..='9' => u32::from(c) - u32::from('0'),
            'a'..='z' => u32::from(c) - u32::from('a') + 10,
            // Both cases are the same digits, as long as that is enough of them.
            'A'..='Z' if base <= 36 => u32::from(c) - u32::from('A') + 10,
            'A'..='Z' => u32::from(c) - u32::from('A') + 36,
            '@' => 62,
            _ => 63,
        });
        if digit >= base {
            return Err("value too great for base");
        }
        value = value.wrapping_mul(base).wrapping_add(digit);
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_every_base() {
        for (text, value) in [
            ("0", 0),
            ("017", 15),
            ("0x", 0),
            ("0xfF", 255),
            ("0xffffffffffffffff", -1),
            ("2#101", 5),
            ("36#Zz", 35 * 37),
            ("64#Z", 61),
            ("64#@_", 62 * 64 + 63),
            ("9223372036854775808", i64::MIN),
            ("99999999999999999999999", 200_376_420_520_689_663),
        ] {
            assert_eq!(read(text), Ok(value), "{text}");
        }
    }

    #[test]
    fn what_is_wrong_with_a_number() {
        for (text, fault) in [
            ("08", "value too great for base"),
            ("12a", "value too great for base"),
            ("2#2", "value too great for base"),
            ("1#1", "invalid arithmetic base"),
            ("65#1", "invalid arithmetic base"),
            ("3#", "invalid integer constant"),
            ("0x1#1", "invalid number"),
        ] {
            assert_eq!(read(text), Err(fault), "{text}");
        }
    }
}
