//! Archives and packed files in the words of `file`.

use jiff::tz::TimeZone;

use super::{le16, le32};
use crate::clock;

/// What a `gzip` file says of itself. @param b: its start. @param last: its last four bytes.
fn gzip(b: &[u8], last: [u8; 4]) -> String {
    let mut words = "gzip compressed data".to_owned();
    let flags = b.get(3).copied().unwrap_or_default();
    if b.get(2) != Some(&8) {
        words += if b.get(2).is_some_and(|method| *method < 8) { ", reserved method" } else { ", unknown method" };
    }
    for (bit, what) in [(1, ", ASCII"), (2, ", has CRC"), (4, ", extra field")] {
        words += if flags & bit != 0 { what } else { "" };
    }
    if flags & 0x0c == 8 {
        let name: Vec<u8> = b.iter().skip(10).take_while(|byte| **byte != 0).copied().collect();
        words += &format!(", was \"{}\"", String::from_utf8_lossy(&name));
    }
    words += if flags & 0x10 != 0 { ", has comment" } else { "" };
    words += if flags & 0x20 != 0 { ", encrypted" } else { "" };
    if let Some(time) = le32(b, 4).filter(|time| *time > 0) {
        words += &clock::text((time.into(), 0), ", last modified: %a %b %e %H:%M:%S %Y", &TimeZone::UTC).unwrap_or_default();
    }
    words += match b.get(8) {
        Some(2) => ", max compression",
        Some(4) => ", max speed",
        _ => "",
    };
    words += match b.get(9) {
        Some(0) => ", from FAT filesystem (MS-DOS, OS/2, NT)",
        Some(1) => ", from Amiga",
        Some(3) => ", from Unix",
        Some(7) => ", from MacOS",
        Some(10) => ", from NTFS filesystem (NT)",
        Some(11) => ", from NTFS filesystem (NT)",
        _ => "",
    };
    words + &format!(", original size modulo 2^32 {}", u32::from_le_bytes(last))
}

/// What a ZIP archive needs to be unpacked. @param b: its start.
fn zip(b: &[u8]) -> Option<String> {
    let version = le16(b, 4)?;
    let method = match le16(b, 8)? {
        0 => "store",
        8 => "deflate",
        9 => "deflate64",
        12 => "bzip2",
        14 => "lzma",
        93 => "zstd",
        _ => return None,
    };
    Some(format!("Zip archive data, at least v{}.{} to extract, compression method={method}", version / 10, version % 10))
}

/// An archive or a packed file: words and MIME type. @param b: its start. @param last: its last four bytes.
pub(super) fn kind(b: &[u8], last: [u8; 4]) -> Option<(String, &'static str)> {
    // @param at: from where the format's mark stands. @param mark: that.
    let has = |at: usize, mark: &[u8]| b.get(at..).is_some_and(|rest| rest.starts_with(mark));
    let (words, mime) = match b {
        _ if has(0, b"\x1f\x8b") => (gzip(b, last), "application/gzip"),
        _ if has(0, b"BZh") => (
            format!("bzip2 compressed data, block size = {}00k", char::from(*b.get(3).filter(|level| level.is_ascii_digit())?)),
            "application/x-bzip2",
        ),
        _ if has(0, b"\xfd7zXZ\0") => {
            let sum = match b.get(7)? {
                0 => "NONE",
                1 => "CRC32",
                4 => "CRC64",
                10 => "SHA-256",
                _ => "unknown",
            };
            (format!("XZ compressed data, checksum {sum}"), "application/x-xz")
        }
        _ if has(0, b"\x28\xb5\x2f\xfd") => ("Zstandard compressed data (v0.8+)".to_owned(), "application/zstd"),
        _ if has(0, b"7z\xbc\xaf\x27\x1c") => {
            (format!("7-zip archive data, version {}.{}", b.get(6)?, b.get(7)?), "application/x-7z-compressed")
        }
        _ if has(0, b"PK\x03\x04") => (zip(b).unwrap_or_else(|| "Zip archive data".to_owned()), "application/zip"),
        _ if has(0, b"PK\x05\x06") => ("Zip archive data (empty)".to_owned(), "application/zip"),
        _ if has(257, b"ustar\0") => ("POSIX tar archive".to_owned(), "application/x-tar"),
        _ if has(257, b"ustar  \0") => ("POSIX tar archive (GNU)".to_owned(), "application/x-tar"),
        _ if has(0, b"!<arch>\ndebian-binary") => {
            ("Debian binary package (format 2.0)".to_owned(), "application/vnd.debian.binary-package")
        }
        _ if has(0, b"!<arch>") => ("current ar archive".to_owned(), "application/x-archive"),
        _ => return None,
    };
    Some((words, mime))
}
