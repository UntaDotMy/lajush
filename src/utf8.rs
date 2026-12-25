//! Strict UTF-8 stepping for the in-process builtins, as GNU coreutils'
//! `mcel` reads text: a byte that starts no valid character (or whose
//! sequence breaks off) is one encoding error, one byte long. [`step`] takes
//! any byte; [`decode`] reads only bytes of 0x80 or more.

use brush_core::rawbytes;

/// What a character is, in a pattern and in what is searched. A byte of a pattern that is not UTF-8 is a stand-in there (see [`rawbytes`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Chars {
    /// Text is UTF-8, and a byte that is not is no character: only a pattern that names it finds it.
    #[default]
    Utf8,
    /// Every byte is a character, as in the `C` locale.
    Bytes,
    /// As `Utf8`, for a text that holds such bytes as stand-ins, which are characters like any other.
    Text,
    /// As `Utf8`, for a text that holds such bytes as stand-ins.
    Strict,
    /// As `Bytes`, for a text that holds every byte past ASCII as a stand-in.
    TextOfBytes,
}

impl Chars {
    /// Whether every byte is a character.
    pub(crate) fn are_bytes(self) -> bool {
        matches!(self, Chars::Bytes | Chars::TextOfBytes)
    }

    /// The characters of what a tool of the shell reads. @param are_bytes: whether every byte is one.
    pub(crate) fn of_input(are_bytes: bool) -> Self {
        if are_bytes { Chars::Bytes } else { Chars::Utf8 }
    }

    /// Bytes as the shell's text holds them. @param bytes: them.
    pub(crate) fn text(self, bytes: &[u8]) -> String {
        if self.are_bytes() && !bytes.is_ascii() {
            bytes.iter().map(|&byte| rawbytes::char_for(byte)).collect()
        } else {
            rawbytes::decode(bytes)
        }
    }

    /// The first character of a text and its length; no character for a byte past ASCII that is none by itself. @param text: the text, not empty.
    pub(crate) fn step(self, text: &[u8]) -> (usize, Option<char>) {
        if self.are_bytes() { (1, text[0].is_ascii().then(|| char::from(text[0]))) } else { step(text) }
    }

    /// Whether the text searched holds stand-ins.
    pub(crate) fn stand_in(self) -> bool {
        matches!(self, Chars::Text | Chars::Strict | Chars::TextOfBytes)
    }
}

/// The length of a UTF-8 sequence starting with `lead`, and the range its
/// second byte must fall in (which rules out overlong forms, surrogates and
/// code points past U+10FFFF); `None` if `lead` cannot start one.
fn sequence(lead: u8) -> Option<(usize, u8, u8)> {
    match lead {
        0xC2..=0xDF => Some((2, 0x80, 0xBF)),
        0xE0 => Some((3, 0xA0, 0xBF)),
        0xE1..=0xEC | 0xEE..=0xEF => Some((3, 0x80, 0xBF)),
        0xED => Some((3, 0x80, 0x9F)),
        0xF0 => Some((4, 0x90, 0xBF)),
        0xF1..=0xF3 => Some((4, 0x80, 0xBF)),
        0xF4 => Some((4, 0x80, 0x8F)),
        _ => None,
    }
}

/// What a byte sequence at the start of some text decodes to.
pub(crate) enum Decoded {
    /// A character and its length in bytes.
    Char(char, usize),
    /// One byte that starts no valid character.
    Invalid,
    /// A valid start that the text ends in the middle of.
    Short,
}

/// Decodes the character at the start of `text`, which must be non-empty
/// and start with a byte of 0x80 or more (an ASCII byte reads as `Invalid`).
pub(crate) fn decode(text: &[u8]) -> Decoded {
    let Some((len, low, high)) = sequence(text[0]) else { return Decoded::Invalid };
    for (i, &b) in text.iter().enumerate().take(len).skip(1) {
        let (lo, hi) = if i == 1 { (low, high) } else { (0x80, 0xBF) };
        if !(lo..=hi).contains(&b) {
            return Decoded::Invalid;
        }
    }
    if text.len() < len {
        return Decoded::Short;
    }
    match std::str::from_utf8(&text[..len]).ok().and_then(|s| s.chars().next()) {
        Some(c) => Decoded::Char(c, len),
        None => Decoded::Invalid,
    }
}

/// One step through `text` (non-empty): its length, and the character, if
/// the bytes are one.
pub(crate) fn step(text: &[u8]) -> (usize, Option<char>) {
    let b = text[0];
    if b.is_ascii() {
        return (1, Some(char::from(b)));
    }
    match decode(text) {
        Decoded::Char(c, n) => (n, Some(c)),
        Decoded::Invalid | Decoded::Short => (1, None),
    }
}

/// glibc's `blank` class in a UTF-8 locale.
pub(crate) fn blank(c: Option<char>) -> bool {
    matches!(c, Some(' ' | '\t' | '\u{1680}' | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200A}' | '\u{205F}' | '\u{3000}'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How far each step goes through `text`, a bad byte or a cut-off
    /// sequence counting as one byte (GNU `uniq -w 1` shows the bad byte).
    fn steps(text: &[u8]) -> Vec<usize> {
        let mut at = 0;
        let mut out = Vec::new();
        while at < text.len() {
            let n = if text[at].is_ascii() {
                1
            } else {
                match decode(&text[at..]) {
                    Decoded::Char(_, n) => n,
                    Decoded::Invalid | Decoded::Short => 1,
                }
            };
            out.push(n);
            at += n;
        }
        out
    }

    #[test]
    fn bad_bytes_step_one_at_a_time() {
        assert_eq!(steps(b"\xe3\x80a"), [1, 1, 1]);
        assert_eq!(steps(b"\xff"), [1]);
        assert_eq!(steps(b"\xe3\x80"), [1, 1]);
        assert_eq!(steps("é\u{3000}a".as_bytes()), [2, 3, 1]);
        assert!(matches!(decode(b"\xe3\x80"), Decoded::Short));
        assert!(matches!(decode(b"\xc0\x80"), Decoded::Invalid));
        assert!(matches!(decode(b"a"), Decoded::Invalid), "ASCII is the caller's");
        assert!(matches!(decode(b"\xed\xa0\x80"), Decoded::Invalid));
    }
}
