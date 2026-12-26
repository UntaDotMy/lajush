//! `file`: names what each operand holds. Folders, links, devices, empty files and ELF programs are told here in the words of `file` 5.45; for what the
//! content of any other file tells, the system's `file` with its thousands of patterns is asked, and where there is none, this has its words for the kinds most often met.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::builtin_io::{About, BROKEN_PIPE_STATUS, os_error_text};
use crate::tool::{Io, broken_pipe, tool, unknown_option};

mod elf;
mod others;
mod packed;
mod text;

tool!(FileKind, "file", "determine file type", run);

/// The most a type check reads.
const SAMPLE: usize = 1024 * 1024;

/// Runs `file`; returns the status.
/// @param io: the command's streams. @param args: the command line.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let (mut brief, mut mime, mut type_only, mut follow) = (false, false, false, false);
    let mut names = Vec::new();
    let mut options_end = false;
    for &a in args {
        if options_end || !a.starts_with('-') || a == "-" {
            names.push(a);
            continue;
        }
        match a {
            "--" => options_end = true,
            "--brief" => brief = true,
            "--mime" => mime = true,
            "--mime-type" => (mime, type_only) = (true, true),
            "--dereference" => follow = true,
            _ if !a.starts_with("--") && a[1..].chars().all(|c| "biLh".contains(c)) => {
                brief |= a.contains('b');
                mime |= a.contains('i');
                follow |= a.contains('L');
            }
            _ => {
                if io.leave_to_system() {
                    return 1;
                }
                return io.refuse(1, &format!("file: {}", unknown_option(a, "biLh")));
            }
        }
    }
    if names.is_empty() {
        if io.leave_to_system() {
            return 1;
        }
        let _ = writeln!(
            io.err,
            "Usage: file [-bchikLlNnprsSvzZ0] [--apple] [--extension] [--mime-encoding]\n            [--mime-type] [-e <testname>] [-F <separator>]  [-f <namefile>]\n            [-m <magicfiles>] [-P <parameter=value>] [--exclude-quiet]\n            <file> ..."
        );
        return 1;
    }
    let widest = names.iter().map(|n| width(n)).max().unwrap_or(0);
    // @param io: the command's streams. @param name: a file. @returns where it is.
    let path = |io: &Io, name: &str| if follow { io.followed(name) } else { io.path(name) };
    let mut known: Vec<Option<String>> =
        names.iter().map(|name| if *name == "-" { None } else { classify(&path(io, name), name, follow, mime, false) }).collect();
    if known.contains(&None)
        && let Some(program) = io.system_program()
    {
        let options = [("-i", mime), ("-L", follow)].into_iter().filter_map(|(option, is_given)| is_given.then_some(option));
        let is_shared = !names.contains(&"-") && known.iter().flatten().count() > 0;
        if !(is_shared && others::ask(io, &program, options.collect(), &names, &mut known)) && io.leave_to_system() {
            return 1;
        }
    }
    for (name, known) in names.into_iter().zip(known) {
        let mut kind = if let Some(kind) = known {
            kind
        } else if name == "-" {
            let mut bytes = Vec::new();
            let _ = io.stdin().take(SAMPLE as u64).read_to_end(&mut bytes);
            describe(&bytes, None, mime)
        } else {
            classify(&path(io, name), name, follow, mime, true).unwrap_or_default()
        };
        if type_only && let Some(at) = kind.find("; charset=") {
            kind.truncate(at);
        }
        let line = if brief {
            kind
        } else {
            let gap = " ".repeat(widest - width(name));
            format!("{}:{gap} {kind}", if name == "-" { "/dev/stdin" } else { name })
        };
        if let Err(e) = writeln!(io.out, "{line}") {
            return if broken_pipe(&e) { BROKEN_PIPE_STATUS } else { 1 };
        }
    }
    0
}

/// The columns `name` takes on a line.
/// @param name: the name shown.
fn width(name: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(name)
}

/// What `file` says of a file. @param path: where it is. @param name: as it was given. @param follow: whether to look through a link. @param mime: whether to give the MIME type. @param is_told: whether to go by the content of any file. @returns nothing where that would be needed.
fn classify(path: &Path, name: &str, follow: bool, mime: bool, is_told: bool) -> Option<String> {
    let meta = if follow { std::fs::metadata(path) } else { std::fs::symlink_metadata(path) };
    let meta = match meta.about(path) {
        Ok(m) => m,
        Err(e) => return Some(format!("cannot open `{name}' ({})", os_error_text(&e))),
    };
    if meta.file_type().is_symlink() {
        let target = crate::builtin_io::link_text(path).unwrap_or_default();
        return Some(match (path.exists(), mime) {
            (true, true) => "inode/symlink; charset=binary".into(),
            (true, false) => format!("symbolic link to {target}"),
            (false, true) => "inode/symlink".into(),
            (false, false) => format!("broken symbolic link to {target}"),
        });
    }
    let bits = if mime { String::new() } else { mode_words(&meta) };
    if meta.is_dir() {
        return Some(if mime { "inode/directory; charset=binary".into() } else { format!("{bits}directory") });
    }
    if let Some((words, mime_type)) = special(&meta) {
        return Some(if mime { format!("inode/{mime_type}; charset=binary") } else { format!("{bits}{words}") });
    }
    let bits = bits.strip_suffix(", ").map(|bits| format!("{bits} ")).unwrap_or_default();
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(_) if !is_told => return None,
        Err(e) => return Some(format!("cannot open `{name}' ({})", os_error_text(&e))),
    };
    if meta.len() > 0
        && let Some((words, mime_type)) = elf::kind(&mut file)
    {
        return Some(if mime { format!("{mime_type}; charset=binary") } else { bits + &words });
    }
    if !is_told && (meta.len() > 0 || ["/proc", "/sys"].iter().any(|kernel| path.starts_with(kernel))) {
        return None;
    }
    let mut bytes = Vec::new();
    let mut last = [0; 4];
    let read = file
        .seek(SeekFrom::Start(0))
        .and_then(|_| (&mut file).take(SAMPLE as u64).read_to_end(&mut bytes))
        .and_then(|_| if bytes.len() < 4 { Ok(()) } else { file.seek(SeekFrom::End(-4)).and_then(|_| file.read_exact(&mut last)) });
    if let Err(e) = read {
        return Some(format!("cannot open `{name}' ({})", os_error_text(&e)));
    }
    Some(bits + &describe(&bytes, Some(last), mime))
}

/// The set-ID and sticky bits in words, each followed by a comma.
/// @param meta: its metadata.
#[cfg(unix)]
fn mode_words(meta: &std::fs::Metadata) -> String {
    let mode = std::os::unix::fs::MetadataExt::mode(meta);
    [(0o4000, "setuid, "), (0o2000, "setgid, "), (0o1000, "sticky, ")]
        .iter()
        .filter(|(bit, _)| mode & bit != 0)
        .map(|(_, word)| *word)
        .collect()
}

/// Windows has no such bits.
/// @param _meta: its metadata.
#[cfg(windows)]
fn mode_words(_meta: &std::fs::Metadata) -> String {
    String::new()
}

/// A device, pipe or socket, which is named and not read: words and MIME type.
/// @param meta: its metadata.
#[cfg(unix)]
fn special(meta: &std::fs::Metadata) -> Option<(String, &'static str)> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let kind = meta.file_type();
    let (major, minor) = crate::ls::device_numbers(meta.rdev());
    if kind.is_char_device() {
        Some((format!("character special ({major}/{minor})"), "chardevice"))
    } else if kind.is_block_device() {
        Some((format!("block special ({major}/{minor})"), "blockdevice"))
    } else if kind.is_fifo() {
        Some(("fifo (named pipe)".into(), "fifo"))
    } else if kind.is_socket() {
        Some(("socket".into(), "socket"))
    } else {
        None
    }
}

/// Windows has no such files in its folders.
/// @param _meta: its metadata.
#[cfg(windows)]
fn special(_meta: &std::fs::Metadata) -> Option<(String, &'static str)> {
    None
}

/// What bytes hold. @param bytes: the start of a file. @param last: its last four, if they are known. @param mime: whether its MIME type is wanted.
fn describe(bytes: &[u8], last: Option<[u8; 4]>, mime: bool) -> String {
    if bytes.is_empty() {
        return if mime { "inode/x-empty; charset=binary".into() } else { "empty".into() };
    }
    let last = last.or_else(|| bytes.last_chunk().copied()).unwrap_or_default();
    if let Some((words, mime_type)) = binary(bytes).or_else(|| packed::kind(bytes, last)) {
        return if mime { format!("{mime_type}; charset=binary") } else { words };
    }
    if bytes.len() == 1 {
        return if mime { "application/octet-stream; charset=binary".into() } else { "very short file (no magic)".into() };
    }
    if let Some(text) = text::kind(bytes, mime, bytes.len() >= SAMPLE) {
        return text;
    }
    if mime { "application/octet-stream; charset=binary".into() } else { "data".into() }
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Binary formats known by their first bytes: words and MIME type. @param b: what the file begins with.
fn binary(b: &[u8]) -> Option<(String, &'static str)> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        let mut words = "PNG image data".to_owned();
        if b.get(12..16) == Some(b"IHDR")
            && let (Some(w), Some(h), Some(&depth), Some(&color), Some(&interlace)) =
                (be32(b, 16), be32(b, 20), b.get(24), b.get(25), b.get(28))
        {
            let color = match color {
                0 => "grayscale",
                2 => "color RGB",
                3 => "colormap",
                4 => "gray+alpha",
                6 => "color RGBA",
                _ => "unknown",
            };
            let interlace = if interlace == 0 { "non-interlaced" } else { "interlaced" };
            words = format!("PNG image data, {w} x {h}, {depth}-bit/{color}, {interlace}");
        }
        return Some((words, "image/png"));
    }
    if b.starts_with(b"\xff\xd8\xff") {
        return Some(("JPEG image data".into(), "image/jpeg"));
    }
    if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        let version = String::from_utf8_lossy(&b[3..6]).into_owned();
        let size = le16(b, 6).zip(le16(b, 8)).map(|(w, h)| format!(", {w} x {h}")).unwrap_or_default();
        return Some((format!("GIF image data, version {version}{size}"), "image/gif"));
    }
    if b.starts_with(b"%PDF-") {
        let version: String = b[5..].iter().take_while(|c| c.is_ascii_digit() || **c == b'.').map(|&c| c as char).collect();
        return Some((format!("PDF document, version {version}"), "application/pdf"));
    }
    if b.starts_with(b"\0asm\x01\0\0\0") {
        return Some(("WebAssembly (wasm) binary module version 0x1 (MVP)".into(), "application/wasm"));
    }
    if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        return Some(("RIFF (little-endian) data, Web/P image".into(), "image/webp"));
    }
    if b.starts_with(b"SQLite format 3\0") {
        return Some(("SQLite 3.x database".into(), "application/vnd.sqlite3"));
    }
    if b.starts_with(b"\x7fELF") {
        let bits = if b.get(4) == Some(&2) { "64-bit" } else { "32-bit" };
        let order = if b.get(5) == Some(&2) { "MSB" } else { "LSB" };
        return Some((format!("ELF {bits} {order} executable"), "application/x-executable"));
    }
    if b.starts_with(b"MZ") {
        return Some((pe(b).unwrap_or_else(|| "MS-DOS executable".into()), "application/vnd.microsoft.portable-executable"));
    }
    None
}

/// `PE32+ executable (console) x86-64, for MS Windows, 6 sections`.
fn pe(b: &[u8]) -> Option<String> {
    let at = le32(b, 0x3c)? as usize;
    if b.get(at..at + 4)? != b"PE\0\0" {
        return None;
    }
    let machine = match le16(b, at + 4)? {
        0x8664 => "x86-64",
        0x14c => "Intel i386",
        0xaa64 => "Aarch64",
        _ => "unknown",
    };
    let sections = le16(b, at + 6)?;
    let characteristics = le16(b, at + 22)?;
    let opt = at + 24;
    let plus = le16(b, opt)? == 0x20b;
    let subsystem = match le16(b, opt + 68)? {
        2 => "(GUI)",
        3 => "(console)",
        _ => "(native)",
    };
    let kind = if characteristics & 0x2000 != 0 { "executable (DLL)" } else { "executable" };
    let pe = if plus { "PE32+" } else { "PE32" };
    Some(format!("{pe} {kind} {subsystem} {machine}, for MS Windows, {sections} sections"))
}

#[cfg(test)]
mod tests {
    use super::describe as told;

    /// What a file with these bytes is. @param bytes: them. @param mime: whether its MIME type is wanted.
    fn describe(bytes: &[u8], mime: bool) -> String {
        told(bytes, None, mime)
    }

    #[test]
    fn kinds_use_libmagic_words() {
        assert_eq!(describe(b"one\ntwo\n", false), "ASCII text");
        assert_eq!(describe(b"one\r\ntwo\r\n", false), "ASCII text, with CRLF line terminators");
        assert_eq!(describe("caf\u{e9}\n".as_bytes(), false), "Unicode text, UTF-8 text");
        assert_eq!(describe(b"no end", false), "ASCII text, with no line terminators");
        assert_eq!(describe(b"#!/bin/sh\necho\n", false), "POSIX shell script, ASCII text executable");
        assert_eq!(describe(b"\x00\x01\x02", false), "data");
        assert_eq!(describe(b"one\n", true), "text/plain; charset=us-ascii");
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00";
        assert_eq!(describe(png, false), "PNG image data, 1 x 1, 8-bit/color RGB, non-interlaced");
    }
}
