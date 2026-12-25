//! Files of digests: how their lines are read, and whether the files they name still have them.

use std::io::{self, Write};

use base64::Engine;
use brush_core::rawbytes;

use super::crew::{self, Job};
use super::hash::{Kind, LENGTHS, LONGEST, Sum};
use super::{ALGORITHMS, Options};
use crate::builtin_io::maybe_quote;
use crate::text::Stop;
use crate::tool::Io;

/// SHA-2's name where its length stands behind a `-`.
const SHA2: &[u8] = b"SHA2";

/// Bytes as hexadecimal digits. @param bytes: those.
pub(super) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes.iter().flat_map(|byte| [byte >> 4, byte & 15]).map(|half| char::from(DIGITS[usize::from(half)])).collect()
}

/// Whether a name has characters that a line with a digest cannot hold as they are. @param name: the name.
pub(super) fn is_odd(name: &[u8]) -> bool {
    memchr::memchr3(b'\\', b'\n', b'\r', name).is_some()
}

/// @param out: where to. @param name: the name. @param is_odd: whether its odd characters are written as escapes.
pub(super) fn write_name(out: &mut impl Write, name: &[u8], is_odd: bool) -> io::Result<()> {
    if !is_odd {
        return out.write_all(name);
    }
    name.iter().try_for_each(|byte| match byte {
        b'\\' => out.write_all(b"\\\\"),
        b'\n' => out.write_all(b"\\n"),
        b'\r' => out.write_all(b"\\r"),
        byte => out.write_all(&[*byte]),
    })
}

/// A name without its escapes; none where one of them is wrong. @param name: as it is written.
fn plain(name: &[u8]) -> Option<Vec<u8>> {
    let mut plain = Vec::with_capacity(name.len());
    let mut rest = name.iter();
    while let Some(&byte) = rest.next() {
        plain.push(match byte {
            b'\\' => match rest.next()? {
                b'n' => b'\n',
                b'r' => b'\r',
                b'\\' => b'\\',
                _ => return None,
            },
            0 => return None,
            byte => byte,
        });
    }
    Some(plain)
}

/// Whether a byte is a space or a tab. @param byte: it.
const fn is_blank(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

/// Text without the blanks it begins with. @param text: it.
fn past_blanks(text: &[u8]) -> &[u8] {
    &text[text.iter().take_while(|&&byte| is_blank(byte)).count()..]
}

/// What a line asks to be checked.
struct Line {
    digest: Vec<u8>,
    job: Job,
}

/// Reads the lines of one command, which remembers how those before were written.
struct Reader<'a> {
    o: &'a Options,
    kind: Kind,
    bits: usize,
    /// Whether the name stands right behind one space, as BSD's programs have it; told by the first such line.
    is_reversed: Option<bool>,
    /// Which of SHA-2's lengths the first line has that writes it without a `-`: all others of that kind are to have it too.
    sha2: Option<usize>,
}

impl Reader<'_> {
    /// @param line: a line without its end. @returns nothing if it is no digest of a file.
    fn read(&mut self, line: &[u8]) -> Option<Line> {
        let mut rest = past_blanks(line);
        let is_escaped = rest.first() == Some(&b'\\');
        if is_escaped {
            rest = &rest[1..];
        }
        let is_cksum = self.o.tool == "cksum";
        if is_cksum && !self.o.is_named {
            self.kind = ALGORITHMS.iter().map(|(_, kind)| *kind).find(|kind| {
                let tag = if *kind == Kind::Sha2 { SHA2 } else { kind.tag(0).as_bytes() };
                rest.strip_prefix(tag).is_some_and(|rest| matches!(rest.first(), Some(b' ' | b'(' | b'-')))
            })?;
            if self.kind.is_short() {
                return None;
            }
            self.bits = self.kind.bits();
        }
        let behind_tag =
            if self.kind == Kind::Sha2 { self.behind_sha2(rest)? } else { rest.strip_prefix(self.kind.tag(self.bits).as_bytes()) };
        let (digest, name) = match behind_tag {
            Some(rest) => self.tagged(rest)?,
            None => self.plain(rest)?,
        };
        let name = if is_escaped { plain(name)? } else { name.to_vec() };
        let name = rawbytes::decode(&name[..memchr::memchr(0, &name).unwrap_or(name.len())]);
        Some(Line { digest, job: Job { name, kind: self.kind, bits: self.bits } })
    }

    /// What stands behind SHA-2's name in a line, `SHA2` or a `SHA256`, if that begins with it; nothing at all if it is not the one of the lines before. @param line: the line.
    fn behind_sha2<'l>(&mut self, line: &'l [u8]) -> Option<Option<&'l [u8]>> {
        // @param bits: a length.
        let behind = |bits: &usize| line.strip_prefix(Kind::Sha2.tag(*bits).as_bytes()).map(|rest| (*bits, rest));
        let Some((bits, rest)) = LENGTHS.iter().find_map(behind) else { return Some(line.strip_prefix(SHA2)) };
        self.bits = bits;
        (*self.sha2.get_or_insert(bits) == bits).then_some(Some(rest))
    }

    /// The digest and the name in a line that names the kind first. @param rest: what comes behind that.
    fn tagged<'l>(&mut self, mut rest: &'l [u8]) -> Option<(Vec<u8>, &'l [u8])> {
        if self.kind.has_lengths() {
            if self.kind != Kind::Sha2 {
                self.bits = self.kind.bits();
            }
            if let Some(length) = rest.strip_prefix(b"-") {
                let digits = length.iter().take_while(|byte| byte.is_ascii_digit()).count();
                self.bits = std::str::from_utf8(&length[..digits]).ok()?.parse().ok()?;
                if !self.has_length() {
                    return None;
                }
                rest = &length[digits..];
            }
        }
        let rest = rest.strip_prefix(b" ").unwrap_or(rest).strip_prefix(b"(")?;
        let end = memchr::memrchr(b')', rest)?;
        let digest = past_blanks(past_blanks(&rest[end + 1..]).strip_prefix(b"=")?);
        Some((self.bytes(digest)?, &rest[..end]))
    }

    /// The digest and the name in a line that has the digest first. @param rest: the line.
    fn plain<'l>(&mut self, rest: &'l [u8]) -> Option<(Vec<u8>, &'l [u8])> {
        let digits = rest.iter().take_while(|byte| !is_blank(**byte)).count();
        let (digest, rest) = rest.split_at(digits);
        if self.kind.has_lengths() {
            let digits = digest.iter().take_while(|byte| byte.is_ascii_hexdigit()).count();
            self.bits = digits * 4;
            if !self.has_length() {
                return None;
            }
        }
        let (digest, rest) = (self.bytes(digest)?, rest.get(1..)?);
        let is_marked = rest.len() != 1 && matches!(rest.first(), Some(b' ' | b'*'));
        if !is_marked && self.is_reversed == Some(false) {
            return None;
        }
        let is_reversed = *self.is_reversed.get_or_insert(!is_marked);
        Some((digest, if is_reversed { rest } else { &rest[1..] }))
    }

    /// Whether the kind has the length that a line says.
    fn has_length(&self) -> bool {
        match self.kind {
            Kind::Sha2 | Kind::Sha3 => LENGTHS.contains(&self.bits),
            _ => (1..=LONGEST).contains(&self.bits) && self.bits.is_multiple_of(8),
        }
    }

    /// A digest's bytes, if it is one of the length wanted; what could be either is base64 to `cksum`. @param text: as it is written.
    fn bytes(&self, text: &[u8]) -> Option<Vec<u8>> {
        let is_base64 = self.o.tool == "cksum" && text.len() == (self.bits / 8).div_ceil(3) * 4;
        if text.len() == self.bits / 4 && !is_base64 {
            // @param digit: a hexadecimal digit.
            let value = |digit: u8| char::from(digit).to_digit(16).and_then(|value| u8::try_from(value).ok());
            return text.as_chunks::<2>().0.iter().map(|&[high, low]| Some(value(high)? << 4 | value(low)?)).collect();
        }
        let bytes = is_base64.then(|| base64::engine::general_purpose::STANDARD.decode(text).ok())??;
        (bytes.len() == self.bits / 8).then_some(bytes)
    }
}

/// How the lines of a file went.
#[derive(Default)]
struct Counts {
    /// Whether any line is one.
    is_any: bool,
    matching: u64,
    wrong_lines: u64,
    unreadable: u64,
    different: u64,
}

/// Checks what files say of others. @param io: the command's streams. @param o: its options. @param names: the files. @returns the status.
pub(super) fn files(io: &mut Io, o: &Options, names: &[String]) -> Result<u8, Stop> {
    let mut reader = Reader { o, kind: o.kind, bits: o.bits(), is_reversed: None, sha2: None };
    let mut status = 0;
    for name in names {
        if !file(io, &mut reader, name)? {
            status = 1;
        }
    }
    Ok(status)
}

/// Checks what one file says of others. @param io: the command's streams. @param reader: reads its lines. @param name: the file. @returns whether all is as it says.
fn file(io: &mut Io, reader: &mut Reader<'_>, name: &str) -> Result<bool, Stop> {
    let o = reader.o;
    let is_stdin = name == "-";
    let shown = if is_stdin { "'standard input'".to_owned() } else { maybe_quote(name) };
    let text = match io.read_all(name) {
        Ok(text) => text,
        Err(e) => {
            if e.kind() == io::ErrorKind::IsADirectory {
                io.complain(o.tool, &format!("{shown}: read error"));
            } else {
                io.complain_io(o.tool, &shown, &e);
            }
            return Ok(false);
        }
    };
    let (mut counts, mut lines) = (Counts::default(), Vec::new());
    for (n, line) in text.strip_suffix(b"\n").unwrap_or(&text).split(|&byte| byte == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.first().is_none_or(|&byte| byte == b'#') {
            continue;
        }
        match reader.read(line).filter(|line| !(is_stdin && line.job.name == "-")) {
            Some(line) => lines.push(line),
            None => {
                counts.wrong_lines += 1;
                if o.warns {
                    check(io, o, std::mem::take(&mut lines), &mut counts)?;
                    let tag = reader.kind.tag(reader.bits);
                    io.complain(o.tool, &format!("{shown}: {}: improperly formatted {tag} checksum line", n + 1));
                }
            }
        }
    }
    check(io, o, lines, &mut counts)?;
    if !counts.is_any {
        io.complain(o.tool, &format!("{shown}: no properly formatted checksum lines found"));
        return Ok(false);
    }
    if !o.only_status {
        counts.tell(io, o, &shown);
    }
    Ok(counts.matching > 0 && counts.different == 0 && counts.unreadable == 0 && (!o.is_strict || counts.wrong_lines == 0))
}

/// Checks files. @param io: the command's streams. @param o: its options. @param lines: what is said of them. @param counts: gets how it went.
fn check(io: &mut Io, o: &Options, lines: Vec<Line>, counts: &mut Counts) -> Result<(), Stop> {
    counts.is_any |= !lines.is_empty();
    let (digests, jobs): (Vec<_>, Vec<_>) = lines.into_iter().map(|line| (line.digest, line.job)).unzip();
    let mut digests = digests.into_iter();
    crew::each(io, &jobs, |io, job, found| {
        let digest = digests.next().unwrap_or_default();
        let verdict = match found {
            Err(e) if o.ignores_missing && e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                io.complain_io(o.tool, &maybe_quote(&job.name), &e);
                counts.unreadable += 1;
                "FAILED open or read"
            }
            Ok(Sum { digest: is, .. }) if is == digest => {
                counts.matching += 1;
                if o.is_quiet {
                    return Ok(());
                }
                "OK"
            }
            Ok(_) => {
                counts.different += 1;
                "FAILED"
            }
        };
        if !o.only_status {
            io.out.write_all(&rawbytes::encode(&maybe_quote(&job.name)))?;
            writeln!(io.out, ": {verdict}")?;
        }
        Ok(())
    })
}

impl Counts {
    /// Says what was wrong. @param io: the command's streams. @param o: its options. @param name: the file that was read.
    fn tell(&self, io: &mut Io, o: &Options, name: &str) {
        // @param count: how many. @param one: what is said of one. @param more: what is said of others.
        let mut warn = |count: u64, one: &str, more: &str| {
            if count > 0 {
                io.complain(o.tool, &format!("WARNING: {count} {}", if count == 1 { one } else { more }));
            }
        };
        warn(self.wrong_lines, "line is improperly formatted", "lines are improperly formatted");
        warn(self.unreadable, "listed file could not be read", "listed files could not be read");
        warn(self.different, "computed checksum did NOT match", "computed checksums did NOT match");
        if o.ignores_missing && self.matching == 0 {
            io.complain(o.tool, &format!("{name}: no file was verified"));
        }
    }
}
