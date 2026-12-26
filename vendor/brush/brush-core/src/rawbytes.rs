//! Bytes that are not UTF-8, carried in the shell's `String`s.
//!
//! A word, a variable's value or a command's output can hold bytes that are
//! not UTF-8, as in bash; the shell's text is `String`. So each such byte
//! (0x80 to 0xFF) travels as a stand-in character, U+10FE80 to U+10FEFF
//! (plane 16 private use, no noncharacters), and turns back into the byte
//! where text leaves the shell as bytes: what `echo` and `printf` print, here
//! documents and here strings, and what the system is given: a program's
//! arguments and environment, a path ([`to_os`], and [`path_text`] the other
//! way). On Windows, where names are text, the bytes are restored there and
//! then made UTF-8 the way [`String::from_utf8_lossy`] does ([`lossy`]).
//!
//! Bytes read from outside the shell ([`decode`]) round-trip exactly: the
//! UTF-8 encoding of a stand-in is itself read as four bytes, four stand-ins.
//! A stand-in written as such in a script's text leaves the shell as a byte.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::path::Path;

/// The first stand-in less 0x80: the stand-in for byte `b` is `BASE + b`.
const BASE: u32 = 0x10_FE00;

/// The lead bytes of a stand-in's UTF-8 encoding; the third byte is 0xBA or
/// 0xBB and the fourth carries the low six bits.
const LEAD: [u8; 2] = [0xF4, 0x8F];

/// The character that holds `byte` in shell text: the byte itself if ASCII,
/// otherwise its stand-in.
#[must_use]
pub fn char_for(byte: u8) -> char {
    if byte.is_ascii() {
        char::from(byte)
    } else {
        char::from_u32(BASE + u32::from(byte)).unwrap_or(char::REPLACEMENT_CHARACTER)
    }
}

/// The byte `c` stands in for, if it is a stand-in.
#[must_use]
pub fn byte_for(c: char) -> Option<u8> {
    u32::from(c)
        .checked_sub(BASE)
        .and_then(|b| u8::try_from(b).ok())
        .filter(|b| *b >= 0x80)
}

/// The byte a stand-in encoded at the start of `bytes` stands in for.
const fn stand_in_at(bytes: &[u8]) -> Option<u8> {
    match *bytes {
        [0xF4, 0x8F, hi @ (0xBA | 0xBB), lo @ 0x80..=0xBF, ..] => {
            Some(0x80 | ((hi - 0xBA) << 6) | (lo - 0x80))
        }
        _ => None,
    }
}

/// The text that bytes are as they stand, if [`decode`] would change nothing.
#[must_use]
pub fn plain(bytes: &[u8]) -> Option<&str> {
    let has_lead = memchr::memchr(LEAD[0], bytes).is_some();
    std::str::from_utf8(bytes).ok().filter(|_| !has_lead)
}

/// Text read from outside the shell (a pipe, a file): valid UTF-8 stays as
/// is, and every other byte, including each byte of a stand-in's encoding,
/// becomes its stand-in, one per byte.
#[must_use]
pub fn decode(bytes: &[u8]) -> String {
    if let Some(text) = plain(bytes) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            if byte_for(c).is_some() {
                let mut buf = [0; 4];
                out.extend(c.encode_utf8(&mut buf).bytes().map(char_for));
            } else {
                out.push(c);
            }
        }
        out.extend(chunk.invalid().iter().copied().map(char_for));
    }
    out
}

/// Reads shell text from outside the shell, [decoded](decode).
pub(crate) struct Decoder<R> {
    inner: R,
    /// What has been read and not decoded: the start of a character.
    raw: Vec<u8>,
    /// What has been decoded, of which the first `read` bytes have been given out.
    text: Vec<u8>,
    read: usize,
}

impl<R> Decoder<R> {
    /// Creates a reader.
    ///
    /// # Arguments
    ///
    /// * `inner` - Gives the bytes.
    pub(crate) const fn new(inner: R) -> Self {
        Self {
            inner,
            raw: vec![],
            text: vec![],
            read: 0,
        }
    }
}

impl<R: std::io::Read> std::io::Read for Decoder<R> {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        while self.read == self.text.len() {
            let before = self.raw.len();
            self.raw.resize(before + into.len(), 0);
            let count = self.inner.read(&mut self.raw[before..]);
            self.raw
                .truncate(before + count.as_ref().map_or(0, |count| *count));
            if count? == 0 && self.raw.is_empty() {
                return Ok(0);
            }

            // At the end of the input, a character that lacks its end is just bytes.
            let whole = if self.raw.len() == before {
                before
            } else {
                self.raw.len() - unfinished_len(&self.raw)
            };
            self.text = decode(&self.raw[..whole]).into_bytes();
            self.raw.drain(..whole);
            self.read = 0;
        }
        let count = std::io::Read::read(&mut &self.text[self.read..], into)?;
        self.read += count;
        Ok(count)
    }
}

/// How many bytes at the end of `bytes` are the start of a character whose rest is to come.
fn unfinished_len(bytes: &[u8]) -> usize {
    let last = bytes.utf8_chunks().last();
    let invalid = last.map_or(&[][..], |chunk| chunk.invalid());
    match std::str::from_utf8(invalid) {
        Err(error) if error.error_len().is_none() => invalid.len(),
        _ => 0,
    }
}

/// The bytes `text` holds: each stand-in becomes its byte.
#[must_use]
pub fn encode(text: &str) -> Cow<'_, [u8]> {
    restore(text.as_bytes())
}

/// `bytes` with each stand-in's UTF-8 encoding turned back into its byte: for
/// output built from shell text and raw bytes together, as `printf` builds.
#[must_use]
pub fn restore(bytes: &[u8]) -> Cow<'_, [u8]> {
    if !bytes.contains(&LEAD[0]) || !bytes.windows(2).any(|w| w == LEAD) {
        return Cow::Borrowed(bytes);
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if let Some(b) = stand_in_at(&bytes[i..]) {
            out.push(b);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Cow::Owned(out)
}

/// Text with a character for each of its bytes, as a locale sees it where every byte is a
/// character: what isn't ASCII becomes stand-ins. [`rejoin`] is the way back.
///
/// # Arguments
///
/// * `text` - The text.
#[must_use]
pub fn split(text: &str) -> String {
    encode(text).iter().map(|&byte| char_for(byte)).collect()
}

/// Text in which stand-ins that together make a character are that character, as they become
/// where texts are put together.
///
/// # Arguments
///
/// * `text` - The text.
#[must_use]
pub fn rejoin(text: String) -> String {
    if let Cow::Owned(bytes) = encode(&text) {
        return decode(&bytes);
    }
    text
}

/// Adds to a text, as [`rejoin`] puts the two together.
///
/// # Arguments
///
/// * `text` - The text, in which no stand-ins make a character.
/// * `more` - What to add.
pub fn append(text: &mut String, more: &str) {
    let is_stand_in = |c: char| byte_for(c).is_some();
    if !more.starts_with(is_stand_in) {
        text.push_str(more);
        return;
    }
    // A character has four bytes at most.
    let last = text.char_indices().rev().take(3);
    let begun = last.take_while(|(_, c)| is_stand_in(*c)).last();
    let mut end = text.split_off(begun.map_or(text.len(), |(at, _)| at));
    end.push_str(more);
    text.push_str(&rejoin(end));
}

/// Whether a byte that belongs to no character is in a text.
///
/// # Arguments
///
/// * `text` - The text.
#[must_use]
pub fn holds_stand_in(text: &str) -> bool {
    !text.is_ascii() && text.chars().any(|c| byte_for(c).is_some())
}

/// `text` as UTF-8 for where text must leave the shell as text: the bytes it
/// holds, made UTF-8 as [`String::from_utf8_lossy`] does.
#[must_use]
pub fn lossy(text: &str) -> Cow<'_, str> {
    match encode(text) {
        Cow::Borrowed(_) => Cow::Borrowed(text),
        Cow::Owned(bytes) => Cow::Owned(String::from_utf8_lossy(&bytes).into_owned()),
    }
}

/// [`lossy`] for an owned `text`, which it returns as is if it holds no
/// stand-in.
#[must_use]
pub fn into_lossy(text: String) -> String {
    if let Cow::Owned(bytes) = encode(&text) {
        return String::from_utf8_lossy(&bytes).into_owned();
    }
    text
}

/// Shell text as the system takes it: a path, or a program's argument.
///
/// # Arguments
///
/// * `text` - The text.
#[must_use]
pub fn to_os(text: &str) -> Cow<'_, OsStr> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
        match encode(text) {
            Cow::Borrowed(bytes) => Cow::Borrowed(OsStr::from_bytes(bytes)),
            Cow::Owned(bytes) => Cow::Owned(OsString::from_vec(bytes)),
        }
    }
    #[cfg(not(unix))]
    match lossy(text) {
        Cow::Borrowed(text) => Cow::Borrowed(OsStr::new(text)),
        Cow::Owned(text) => Cow::Owned(text.into()),
    }
}

/// [`to_os`] for a text that's no longer needed.
///
/// # Arguments
///
/// * `text` - The text.
#[must_use]
pub fn into_os(text: String) -> OsString {
    if let Cow::Owned(bytes) = to_os(&text) {
        return bytes;
    }
    text.into()
}

/// What the system says, a name or a variable's value, as shell text.
///
/// # Arguments
///
/// * `text` - What it says.
#[must_use]
pub fn os_text(text: &OsStr) -> Cow<'_, str> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let bytes = text.as_bytes();
        match std::str::from_utf8(bytes) {
            Ok(text) if bytes.is_ascii() || !bytes.contains(&LEAD[0]) => Cow::Borrowed(text),
            _ => Cow::Owned(decode(bytes)),
        }
    }
    #[cfg(not(unix))]
    text.to_string_lossy()
}

/// [`os_text`] of what is not needed any more, which mostly is the text already.
///
/// # Arguments
///
/// * `text` - What the system says.
#[must_use]
#[cfg_attr(
    not(unix),
    allow(
        clippy::needless_pass_by_value,
        reason = "only where it's bytes can the text itself be kept"
    )
)]
pub fn from_os(text: OsString) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt as _;
        match String::from_utf8(text.into_vec()) {
            Ok(text) if !text.as_bytes().contains(&LEAD[0]) => text,
            Ok(text) => decode(text.as_bytes()),
            Err(e) => decode(e.as_bytes()),
        }
    }
    #[cfg(not(unix))]
    os_text(&text).into_owned()
}

/// [`os_text`] of a path.
///
/// # Arguments
///
/// * `path` - The path, as the system has it.
#[must_use]
pub fn path_text(path: &Path) -> Cow<'_, str> {
    os_text(path.as_os_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn what_the_system_has_comes_back_whole() {
        use std::os::unix::ffi::OsStrExt as _;
        for bytes in [
            &b"plain"[..],
            "caf\u{e9} \u{10fe80} \u{1f600}".as_bytes(),
            b"\xff\xfebad",
            b"",
        ] {
            let name = OsStr::from_bytes(bytes);
            let text = os_text(name);
            assert_eq!(*to_os(&text), *name);
            assert_eq!(into_os(text.into_owned()), *name);
        }
    }

    #[test]
    fn reading_in_pieces_decodes_the_same() {
        for bytes in [
            &b"plain"[..],
            "a\u{e9}\u{20ac}\u{10ffff}z".as_bytes(),
            b"\xe9 \xff\xf4\x8f\xbb\xbf \xe2\x82",
            b"\xf0\x9f\x98",
        ] {
            for size in 1..6 {
                let mut decoder = Decoder::new(bytes);
                let mut read = vec![];
                let mut piece = vec![0; size];
                loop {
                    let count = std::io::Read::read(&mut decoder, &mut piece).unwrap();
                    if count == 0 {
                        break;
                    }
                    read.extend_from_slice(&piece[..count]);
                }
                assert_eq!(read, decode(bytes).as_bytes(), "{bytes:?} by {size}");
            }
        }
    }
}
