//! Patterns that are read once and matched a byte at a time, without a regular expression.

/// A pattern of ASCII characters.
pub(super) struct Glob(Vec<Part>);

/// A part of a pattern.
enum Part {
    /// This byte.
    Byte(u8),
    /// `?`.
    Any,
    /// `*`.
    Many,
    /// `[…]`: a bit for each byte that is one of them.
    One(u128),
}

impl Glob {
    /// Reads a pattern. Returns nothing for one that isn't matched here.
    ///
    /// # Arguments
    ///
    /// * `pieces` - Its texts, each with whether it's quoted.
    pub(super) fn read<'a>(pieces: impl Iterator<Item = (&'a str, bool)>) -> Option<Self> {
        let mut parts = vec![];
        for (text, is_quoted) in pieces {
            if !text.is_ascii() {
                return None;
            }
            let mut bytes = text.bytes();
            while let Some(byte) = bytes.next() {
                parts.push(match byte {
                    byte if is_quoted => Part::Byte(byte),
                    b'*' if matches!(parts.last(), Some(Part::Many)) => continue,
                    b'*' => Part::Many,
                    b'?' => Part::Any,
                    b'[' => Part::One(one_of(&mut bytes)?),
                    b'(' | b')' | b'|' | b'\\' | b']' => return None,
                    byte => Part::Byte(byte),
                });
            }
        }
        Some(Self(parts))
    }

    /// Whether the pattern matches all of a text. Returns nothing if the text isn't ASCII.
    ///
    /// # Arguments
    ///
    /// * `text` - The text.
    pub(super) fn matches(&self, text: &str) -> Option<bool> {
        if !text.is_ascii() {
            return None;
        }
        let text = text.as_bytes();
        let (mut part, mut at) = (0, 0);
        // Where to go on from if what is behind the last `*` doesn't match: with one more byte of
        // the text for the `*`.
        let mut again = None;
        while at < text.len() {
            let does_match = match self.0.get(part) {
                Some(Part::Many) => {
                    part += 1;
                    again = Some((part, at + 1));
                    continue;
                }
                Some(Part::Any) => true,
                Some(Part::Byte(byte)) => *byte == text[at],
                Some(Part::One(set)) => set & (1 << text[at]) != 0,
                None => false,
            };
            if does_match {
                part += 1;
                at += 1;
            } else if let Some((behind, next)) = again {
                part = behind;
                at = next;
                again = Some((behind, next + 1));
            } else {
                return Some(false);
            }
        }
        Some(self.0[part..].iter().all(|part| matches!(part, Part::Many)))
    }
}

/// Reads what stands behind a `[`, up to its `]`. Returns nothing unless it's made of plain
/// characters and of ranges of digits or of letters of one case.
///
/// # Arguments
///
/// * `bytes` - The pattern behind the `[`; what is left is behind the `]`.
fn one_of(bytes: &mut std::str::Bytes<'_>) -> Option<u128> {
    /// All that a text of ASCII has.
    const ALL: u128 = u128::MAX;

    let mut set = 0;
    let mut last = None;
    let mut is_first = true;
    let mut is_inverted = false;
    loop {
        match bytes.next()? {
            b'!' | b'^' if is_first && !is_inverted => {
                is_inverted = true;
                continue;
            }
            b']' if is_first => return None,
            b']' => return Some(if is_inverted { ALL & !set } else { set }),
            b'-' => {
                let (from, to) = (last.take()?, bytes.next()?);
                let is_range = [b'0'..=b'9', b'a'..=b'z', b'A'..=b'Z'].iter().any(
                    |range: &std::ops::RangeInclusive<u8>| {
                        range.contains(&from) && range.contains(&to)
                    },
                );
                if !is_range || from > to {
                    return None;
                }
                (from..=to).for_each(|byte| set |= 1 << byte);
            }
            byte if byte.is_ascii_alphanumeric() || b"_.,:;/@%+=# ".contains(&byte) => {
                set |= 1 << byte;
                last = Some(byte);
            }
            _ => return None,
        }
        is_first = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::patterns::Pattern;

    #[test]
    fn it_matches_what_a_pattern_does() {
        let patterns = [
            "",
            "*",
            "a",
            "a*",
            "*a",
            "*a*b",
            "?",
            "?*",
            "*?",
            "a?b",
            "[ab]*",
            "*[!a]",
            "[a-c]?",
            "**a",
            "*ab*ab",
            "[^b]",
            "[0-9]*[a]",
        ];
        let mut texts = vec![String::new()];
        for start in 0..160 {
            let text: String = texts[start].clone();
            for letter in ["a", "b", "7"] {
                texts.push(std::format!("{text}{letter}"));
            }
        }
        for pattern in patterns {
            let glob = Glob::read(std::iter::once((pattern, false))).unwrap();
            for text in &texts {
                assert_eq!(
                    glob.matches(text),
                    Pattern::from(pattern).exactly_matches(text).ok(),
                    "{pattern} at {text}"
                );
            }
        }
    }

    #[test]
    fn what_is_quoted_stands_for_itself() {
        let glob = Glob::read([("*", true), ("*", false)].into_iter()).unwrap();
        assert_eq!(glob.matches("*x"), Some(true));
        assert_eq!(glob.matches("x"), Some(false));
        assert_eq!(glob.matches("*\u{e9}"), None);
        for other in [
            "[",
            "[]a]",
            "[[:digit:]]",
            "\\a",
            "a(b)",
            "[z-a]",
            "[a-Z]",
            "\u{e9}",
        ] {
            assert!(
                Glob::read(std::iter::once((other, false))).is_none(),
                "{other}"
            );
        }
    }
}
