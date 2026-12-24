//! In-process `tac`.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

use memchr::{memmem, memrchr};

use crate::builtin_io::{Failure, maybe_quote, os_error_text, quote};
use crate::getopt::{Item, Spec, scan};
use crate::gnu_regex::parse_tac;
use crate::input::Source;
use crate::posix_match::Regex;
use crate::text::cannot_write;
use crate::tool::{Io, tool};
use crate::utf8::Chars;

tool!(Tac, "tac", "write each file, last line first", run);

const SPEC: Spec = Spec {
    flags: "br",
    valued: "s",
    long: &[("before", false), ("regex", false), ("separator", true), ("help", false), ("version", false)],
    optional: &[],
};

/// How much of a file is read at once, from its end on.
const BLOCK: usize = 256 * 1024;

/// What parts the records.
enum Separator {
    Byte(u8),
    Text(Box<memmem::FinderRev<'static>>),
    Pattern(Box<Regex>),
}

/// Runs `tac`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let (mut before, mut is_pattern, mut text, mut names) = (false, false, "\n".to_owned(), Vec::new());
    for item in scan(args, &SPEC) {
        match item {
            Ok(Item::Short('b', _) | Item::Long("before", _)) => before = true,
            Ok(Item::Short('r', _) | Item::Long("regex", _)) => is_pattern = true,
            Ok(Item::Short(_, value) | Item::Long("separator", value)) => text = value.unwrap_or_default(),
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long(..)) => return io.say(&format!("tac (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Ok(Item::Operand(name)) => names.push(name),
            Err(message) => return io.misused("tac", &message),
        }
    }
    let mut separator = match separator(&text, is_pattern, Chars::of_input(io.counts_bytes)) {
        Ok(separator) => separator,
        Err(message) => {
            io.complain("tac", &message);
            return 1;
        }
    };
    if names.is_empty() {
        names.push("-".to_owned());
    }
    let mut status = 0;
    for name in &names {
        match file(io, name, &mut separator, before) {
            Ok(is_done) => status |= u8::from(!is_done),
            Err(Failure::Read(e)) => {
                let shown = if name == "-" { "standard input".to_owned() } else { maybe_quote(name) };
                io.warn("tac", &format!("{shown}: read error: {}", os_error_text(&e)));
                status = 1;
            }
            Err(Failure::Write(e)) => return cannot_write(io, "tac", &e),
        }
    }
    status
}

/// Reads what parts the records. @param text: it, as given; an empty one is a NUL byte. @param is_pattern: whether it is a regular expression. @param chars: what a character is.
fn separator(text: &str, is_pattern: bool, chars: Chars) -> Result<Separator, String> {
    let bytes = brush_core::rawbytes::encode(text);
    if !is_pattern {
        return Ok(match &*bytes {
            [] => Separator::Byte(0),
            &[one] => Separator::Byte(one),
            all => Separator::Text(Box::new(memmem::FinderRev::new(all).into_owned())),
        });
    }
    if text.is_empty() {
        return Err("separator cannot be empty".to_owned());
    }
    let parsed = parse_tac(&basic(text)?, chars)?;
    Regex::new(parsed, bytes.into_owned(), false, true).map(|regex| Separator::Pattern(Box::new(regex)))
}

/// A pattern of the kind that `tac` reads, Emacs's, written as a basic one. `+` and `?` are operators there and `\+` and `\?` are not, and neither counts in braces nor classes by name are known.
/// @param pattern: it.
fn basic(pattern: &str) -> Result<String, String> {
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut rest = pattern.chars().peekable();
    let mut is_start = true;
    while let Some(c) = rest.next() {
        match c {
            '\\' => match rest.next() {
                Some(c @ ('+' | '?' | '{' | '}')) => {
                    out.push(c);
                    is_start = false;
                }
                Some(c) => {
                    out.extend(['\\', c]);
                    is_start = matches!(c, '(' | '|') || is_start && matches!(c, '<' | '>' | 'b' | 'B' | '`' | '\'');
                }
                None => out.push('\\'),
            },
            '+' | '?' if !is_start => out.extend(['\\', c]),
            '[' => {
                let negated = rest.next_if_eq(&'^').is_some();
                if rest.peek().is_none() {
                    return Err("Invalid regular expression".to_owned());
                }
                out.push_str(if negated { "[^" } else { "[" });
                set(&mut rest, &mut out);
                is_start = false;
            }
            c => {
                out.push(c);
                is_start &= matches!(c, '^' | '$');
            }
        }
    }
    Ok(out)
}

/// Copies what a bracket expression holds, up to its end. A `[` before a colon begins no name of a class there, so it goes to the end. @param rest: the pattern behind the `[`. @param out: gets it.
fn set(rest: &mut std::iter::Peekable<std::str::Chars<'_>>, out: &mut String) {
    let (mut is_first, mut holds_bracket) = (true, false);
    while let Some(c) = rest.next() {
        match c {
            ']' if !is_first => {
                out.push_str(if holds_bracket { "[]" } else { "]" });
                return;
            }
            '[' if rest.peek() == Some(&':') => holds_bracket = true,
            c => out.push(c),
        }
        is_first = false;
    }
}

/// The last match that begins before an end. @param regex: the pattern. @param held: the text. @param end: where the text ends for it.
fn last_match(regex: &mut Regex, held: &[u8], end: usize) -> Option<(usize, usize)> {
    let held = &held[..end];
    let mut room = 64;
    loop {
        let start = end.saturating_sub(room);
        let mut last = None;
        let mut from = start;
        while from < end
            && let Ok(Some((at, to))) = regex.find(held, from)
            && at < end
        {
            last = Some((at, to));
            from = at + 1;
        }
        if last.is_some() || start == 0 {
            return last;
        }
        room *= 4;
    }
}

/// What a file's records are written with.
struct Records<'a> {
    before: bool,
    /// Whether nothing has been found of the file yet. What stands behind its last separator is a record only if it is not empty.
    is_first: bool,
    out: &'a mut dyn Write,
}

impl Records<'_> {
    /// Writes the records of a text, last one first, but for the one it begins with. @param held: the text. @param behind: what follows it and belongs to its last record, the last part first. @param find: the last separator before an end. @returns how many bytes are left, and whether what is behind was written.
    fn write(
        &mut self,
        held: &[u8],
        behind: &[Vec<u8>],
        mut find: impl FnMut(&[u8], usize) -> Option<(usize, usize)>,
    ) -> io::Result<(usize, bool)> {
        let (mut end, mut from, mut is_written) = (held.len(), held.len(), false);
        while let Some((at, to)) = find(held, from) {
            let start = if self.before { at } else { to };
            let is_nothing = self.is_first && start == end && behind.is_empty();
            if self.before || !is_nothing {
                self.out.write_all(&held[start..end])?;
                if !is_written {
                    write_back(behind, self.out)?;
                    is_written = true;
                }
            }
            self.is_first = false;
            (end, from) = (start, at);
        }
        Ok((end, is_written))
    }
}

/// Writes one file. @param io: the command's streams. @param name: the file. @param separator: what parts its records. @param before: whether that belongs to the record behind it.
fn file(io: &mut Io, name: &str, separator: &mut Separator, before: bool) -> Result<bool, Failure> {
    if name != "-" && io.device(name).is_none() {
        let mut from = match Source::open(&io.followed(name)) {
            Ok(from) => from,
            Err(e) if e.kind() == io::ErrorKind::IsADirectory => return Err(Failure::Read(e)),
            Err(e) => return Ok(refuse(io, name, &e)),
        };
        let size = from.metadata().len();
        if let Separator::Byte(byte) = *separator
            && from.is_regular()
            && size > 2 * BLOCK as u64
        {
            return from_the_end(from.file_mut(), size, byte, before, &mut io.out).map(|()| true);
        }
        let mut all = Vec::new();
        from.read_to_end(&mut all).map_err(Failure::Read)?;
        return whole(&all, separator, before, &mut io.out).map(|()| true);
    }
    let mut all = Vec::new();
    match crate::text::open(io, name) {
        Ok(mut from) => from.read_to_end(&mut all).map_err(Failure::Read)?,
        Err(e) => return Ok(refuse(io, name, &e)),
    };
    whole(&all, separator, before, &mut io.out).map(|()| true)
}

/// Says that a file cannot be opened. @param io: the command's streams. @param name: the file. @param e: the reason. @returns that it failed.
fn refuse(io: &mut Io, name: &str, e: &io::Error) -> bool {
    io.warn("tac", &format!("failed to open {} for reading: {}", quote(name), os_error_text(e)));
    false
}

/// Writes a text that is in memory. @param all: it. @param separator: what parts its records. @param before: whether that belongs to the record behind it. @param out: where it goes.
fn whole(all: &[u8], separator: &mut Separator, before: bool, out: &mut dyn Write) -> Result<(), Failure> {
    let mut records = Records { before, is_first: true, out };
    let written = match separator {
        Separator::Byte(byte) => records.write(all, &[], |held, end| memrchr(*byte, &held[..end]).map(|at| (at, at + 1))),
        Separator::Text(finder) => {
            let length = finder.needle().len();
            records.write(all, &[], |held, end| finder.rfind(&held[..end]).map(|at| (at, at + length)))
        }
        Separator::Pattern(regex) => records.write(all, &[], |held, end| last_match(regex, held, end)),
    };
    written.and_then(|(left, _)| records.out.write_all(&all[..left])).map_err(Failure::Write)
}

/// Writes a large file without holding all of it: it is read from its end on. @param from: the file. @param size: how long it is. @param byte: what parts its records. @param before: whether that belongs to the record behind it. @param out: where they go.
fn from_the_end(from: &mut File, size: u64, byte: u8, before: bool, out: &mut dyn Write) -> Result<(), Failure> {
    let mut records = Records { before, is_first: true, out };
    let mut block = vec![0; BLOCK];
    let mut behind = Vec::new();
    let mut at = size;
    while at > 0 {
        let length = usize::try_from(at).map_or(BLOCK, |at| at.min(BLOCK));
        at -= length as u64;
        from.seek(SeekFrom::Start(at)).and_then(|_| from.read_exact(&mut block[..length])).map_err(Failure::Read)?;
        // @param held: what is read; @param end: where the search starts, backwards.
        let find = |held: &[u8], end: usize| memrchr(byte, &held[..end]).map(|at| (at, at + 1));
        let (left, is_written) = records.write(&block[..length], &behind, find).map_err(Failure::Write)?;
        if is_written {
            behind.clear();
        }
        behind.push(block[..left].to_vec());
    }
    write_back(&behind, records.out).map_err(Failure::Write)
}

/// Writes parts of a text, the last one first. @param parts: they. @param out: where they go.
fn write_back(parts: &[Vec<u8>], out: &mut dyn Write) -> io::Result<()> {
    parts.iter().rev().try_for_each(|part| out.write_all(part))
}

const USAGE: &str = "Usage: tac [OPTION]... [FILE]...
Write the lines of each FILE to standard output, the last one first. With no
FILE, or when FILE is -, read standard input.

  -b, --before            a separator belongs to the record behind it
  -r, --regex             the separator is a regular expression
  -s, --separator=STRING  what parts the records; a line end unless given
      --help              display this help and exit
      --version           output version information and exit
";
