//! In-process `paste`.

use std::io::{self, Write};

use memchr::memchr;

use crate::builtin_io::maybe_quote;
use crate::getopt::{Item, Spec, scan};
use crate::text::{Filter, Piece, Records, cannot_write, open, pump};
use crate::tool::{Io, tool};
use crate::utf8::Chars;

tool!(Paste, "paste", "merge lines of files", run);

const SPEC: Spec = Spec {
    flags: "sz",
    valued: "d",
    long: &[("serial", false), ("delimiters", true), ("zero-terminated", false), ("help", false), ("version", false)],
    optional: &[],
};

/// Runs `paste`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let (mut list, mut is_serial, mut end, mut names) = ("\t".to_owned(), false, b'\n', Vec::new());
    for item in scan(args, &SPEC) {
        match item {
            Ok(Item::Short('s', _) | Item::Long("serial", _)) => is_serial = true,
            Ok(Item::Short('z', _) | Item::Long("zero-terminated", _)) => end = 0,
            Ok(Item::Short(_, value) | Item::Long("delimiters", value)) => list = value.unwrap_or_default(),
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long(..)) => return io.say(&format!("paste (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Ok(Item::Operand(name)) => names.push(name),
            Err(message) => return io.misused("paste", &message),
        }
    }
    let Some(delimiters) = delimiters(&list, Chars::of_input(io.counts_bytes)) else {
        io.complain("paste", &format!("delimiter list ends with an unescaped backslash: {list}"));
        return 1;
    };
    if names.is_empty() {
        names.push("-".to_owned());
    }
    let done = if is_serial { serial(io, &names, &delimiters, end) } else { parallel(io, &names, &delimiters, end) };
    done.unwrap_or_else(|e| cannot_write(io, "paste", &e))
}

/// The delimiters of a list, none where it ends with a lone backslash. @param list: it, with `\0` for an empty one. @param chars: what a character is.
fn delimiters(list: &str, chars: Chars) -> Option<Vec<Vec<u8>>> {
    let list = brush_core::rawbytes::encode(list);
    let (mut rest, mut all) = (&list[..], Vec::new());
    while let Some(&first) = rest.first() {
        if first == b'\\' {
            let known = match *rest.get(1)? {
                b'0' => Some(&b""[..]),
                b'b' => Some(&b"\x08"[..]),
                b'f' => Some(&b"\x0c"[..]),
                b'n' => Some(&b"\n"[..]),
                b'r' => Some(&b"\r"[..]),
                b't' => Some(&b"\t"[..]),
                b'v' => Some(&b"\x0b"[..]),
                b'\\' => Some(&b"\\"[..]),
                _ => None,
            };
            rest = &rest[1..];
            if let Some(known) = known {
                all.push(known.to_vec());
                rest = &rest[1..];
                continue;
            }
        }
        let (one, after) = rest.split_at(chars.step(rest).0);
        all.push(one.to_vec());
        rest = after;
    }
    if all.is_empty() {
        all.push(Vec::new());
    }
    Some(all)
}

/// Writes line for line what the files hold beside each other. @param io: the command's streams. @param names: the files. @param delimiters: what goes between them. @param end: what ends a line. @returns the status.
fn parallel(io: &mut Io, names: &[String], delimiters: &[Vec<u8>], end: u8) -> io::Result<u8> {
    let mut files = Vec::with_capacity(names.len());
    let mut stdin = None;
    for name in names {
        if name == "-" {
            stdin.get_or_insert(files.len());
            files.push(None);
            continue;
        }
        match open(io, name) {
            Ok(from) => files.push(Some(Records::new(from, end))),
            Err(e) => {
                io.complain_io("paste", &maybe_quote(name), &e);
                return Ok(1);
            }
        }
    }
    let mut shared = Records::new(if stdin.is_some() { io.take_stdin() } else { Box::new(io::empty()) }, end);
    let mut is_open = vec![true; names.len()];
    let mut status = 0;
    let mut held = Vec::new();
    while is_open.contains(&true) {
        let (mut has_some, last) = (false, names.len() - 1);
        held.clear();
        for i in 0..names.len() {
            let delimiter = &delimiters[i % delimiters.len()];
            if is_open[i] {
                match files[i].as_mut().unwrap_or(&mut shared).next() {
                    Ok(Some((line, _))) => {
                        io.out.write_all(&held)?;
                        held.clear();
                        io.out.write_all(line)?;
                        has_some = true;
                        if i < last {
                            io.out.write_all(delimiter)?;
                            continue;
                        }
                    }
                    Ok(None) => is_open[i] = false,
                    Err(e) => {
                        io.complain_io("paste", &maybe_quote(&names[i]), &e);
                        (is_open[i], status) = (false, 1);
                    }
                }
            }
            if i < last {
                held.extend_from_slice(delimiter);
            }
        }
        if has_some {
            io.out.write_all(&held)?;
            io.out.write_all(&[end])?;
        }
    }
    Ok(status)
}

/// Writes each file as one line. @param io: the command's streams. @param names: the files. @param delimiters: what goes between its lines. @param end: what ends a line. @returns the status.
fn serial(io: &mut Io, names: &[String], delimiters: &[Vec<u8>], end: u8) -> io::Result<u8> {
    let mut status = 0;
    let mut room = crate::input::Room::new();
    for name in names {
        let mut row = Row { delimiters, end, at: 0, is_due: false };
        let read = match io.open_beside_out(name) {
            Ok((mut from, out)) => pump(&mut from, out, &mut room, &mut row),
            Err(e) => Err(crate::builtin_io::Failure::Read(e)),
        };
        match read {
            Ok(()) => {}
            Err(crate::builtin_io::Failure::Read(e)) => {
                io.complain_io("paste", &maybe_quote(name), &e);
                status = 1;
            }
            Err(crate::builtin_io::Failure::Write(e)) => return Err(e),
        }
    }
    Ok(status)
}

/// Makes one line of a file.
struct Row<'a> {
    delimiters: &'a [Vec<u8>],
    end: u8,
    at: usize,
    /// Whether a line has ended, so that a delimiter comes before what follows.
    is_due: bool,
}

impl Filter for Row<'_> {
    /// @param piece: the next of the input; @param out: where the result goes.
    fn take(&mut self, piece: Piece<'_>, out: &mut dyn Write) -> io::Result<()> {
        let Piece::Bytes(mut rest) = piece else { return out.write_all(&[self.end]) };
        while !rest.is_empty() {
            if self.is_due {
                out.write_all(&self.delimiters[self.at])?;
                self.at = (self.at + 1) % self.delimiters.len();
            }
            let end = memchr(self.end, rest);
            out.write_all(&rest[..end.unwrap_or(rest.len())])?;
            self.is_due = end.is_some();
            rest = &rest[end.map_or(rest.len(), |at| at + 1)..];
        }
        Ok(())
    }
}

const USAGE: &str = "Usage: paste [OPTION]... [FILE]...
Write the lines of the FILEs beside each other, with a tab between them. With no
FILE, or when FILE is -, read standard input.

  -d, --delimiters=LIST  the characters of LIST, one after another, in place of
                         tabs; \\n, \\t, \\\\ and the like are known, and \\0 is none
  -s, --serial           one FILE after another, the lines of each on one line
  -z, --zero-terminated  a line ends with a NUL byte, not with a line end
      --help             display this help and exit
      --version          output version information and exit
";
