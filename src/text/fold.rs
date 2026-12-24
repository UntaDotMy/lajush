//! In-process `fold`.

use std::io::{self, Write};

use crate::builtin_io::gnu_quote;
use crate::count;
use crate::getopt::{Item, Spec, scan};
use crate::text::{Filter, Piece, columns, feed};
use crate::tool::{Io, tool};
use crate::utf8::{Chars, blank};

tool!(Fold, "fold", "wrap each input line to fit in specified width", run);

const SPEC: Spec = Spec {
    flags: "bcs",
    valued: "w0::1::2::3::4::5::6::7::8::9::",
    long: &[("bytes", false), ("characters", false), ("spaces", false), ("width", true), ("help", false), ("version", false)],
    optional: &[],
};

const TAB: u64 = 8;

/// What the width of a line is counted in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unit {
    Bytes,
    Characters,
    Columns,
}

/// Breaks lines that are too long.
struct Folder {
    width: u64,
    unit: Unit,
    at_blanks: bool,
    chars: Chars,
    /// The output line of which the end is not read yet.
    line: Vec<u8>,
    place: Place,
}

/// How far an output line is read.
#[derive(Default)]
struct Place {
    at: usize,
    /// Its width so far.
    column: u64,
    /// What the last character added to that, which a backspace takes back.
    last: u64,
    /// Where the last blank ends, if lines are broken there.
    blank: Option<usize>,
}

impl Place {
    /// The start of the next line: what the last character added is still known there.
    fn of_next_line(&self) -> Self {
        Self { last: self.last, ..Self::default() }
    }
}

/// Runs `fold`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let mut f = Folder {
        width: 80,
        unit: Unit::Columns,
        at_blanks: false,
        chars: Chars::of_input(io.counts_bytes),
        line: Vec::new(),
        place: Place::default(),
    };
    let mut names = Vec::new();
    for item in scan(args, &SPEC) {
        let width = match item {
            Ok(Item::Short('b', _) | Item::Long("bytes", _)) => {
                f.unit = Unit::Bytes;
                continue;
            }
            Ok(Item::Short('c', _) | Item::Long("characters", _)) => {
                f.unit = Unit::Characters;
                continue;
            }
            Ok(Item::Short('s', _) | Item::Long("spaces", _)) => {
                f.at_blanks = true;
                continue;
            }
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long("version", _)) => return io.say(&format!("fold (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Ok(Item::Operand(name)) => {
                names.push(name);
                continue;
            }
            Ok(Item::Short('w', value) | Item::Long(_, value)) => value.unwrap_or_default(),
            Ok(Item::Short(digit, rest)) => format!("{digit}{}", rest.unwrap_or_default()),
            Err(message) => return io.misused("fold", &message),
        };
        match count::plain(&width) {
            Some(n) if (1..=u64::MAX - TAB - 1).contains(&n) => f.width = n,
            wrong => {
                let why = if wrong.is_some() { ": Numerical result out of range" } else { "" };
                io.complain("fold", &format!("invalid number of columns: {}{why}", gnu_quote(&width)));
                return 1;
            }
        }
    }
    feed(io, "fold", &names, &mut f).unwrap_or_else(|status| status)
}

impl Folder {
    /// Whether each byte of a line adds one to its width, and is a blank by itself or none. @param line: the line.
    fn is_plain(&self, line: &[u8]) -> bool {
        if self.unit == Unit::Bytes { !self.at_blanks || line.is_ascii() } else { line.iter().all(|b| (b' '..=b'~').contains(b)) }
    }

    /// Writes a line of which each byte adds one to the width. @param rest: the line. @param out: where it goes.
    fn plain(&self, mut rest: &[u8], out: &mut dyn Write) -> io::Result<()> {
        let width = usize::try_from(self.width).unwrap_or(usize::MAX);
        while rest.len() > width {
            // @param b: a byte.
            let is_blank = |b: &u8| matches!(b, b' ' | b'\t');
            let end = if self.at_blanks { rest[..width].iter().rposition(is_blank).map(|at| at + 1) } else { None };
            let (line, after) = rest.split_at(end.unwrap_or_else(|| self.uncut(rest, width)));
            out.write_all(line)?;
            out.write_all(b"\n")?;
            rest = after;
        }
        out.write_all(rest)?;
        out.write_all(b"\n")
    }

    /// Where a line is broken so that no character is cut. @param text: the line. @param width: how much of it fits. @returns that much, less what is there of a character that goes on, or else the first character.
    fn uncut(&self, text: &[u8], width: usize) -> usize {
        let cut = (1..=width.min(3)).find(|back| text[width] & 0xc0 == 0x80 && self.chars.step(&text[width - back..]).0 > *back);
        match cut.map_or(width, |back| width - back) {
            0 => self.chars.step(text).0,
            end => end,
        }
    }

    /// The width of the output line with one more character. @param place: the width so far; it learns what the character adds. @param c: the character. @param length: its bytes.
    fn widened(&self, place: &mut Place, c: Option<char>, length: usize) -> u64 {
        match c {
            Some(' '..='~') => place.last = 1,
            _ if self.unit == Unit::Bytes => return place.column + length as u64,
            Some('\u{8}') => return place.column.saturating_sub(place.last),
            Some('\r') => return 0,
            Some('\t') => return place.column + TAB - place.column % TAB,
            _ => place.last = if self.unit == Unit::Characters { 1 } else { columns(c) },
        }
        place.column + place.last
    }

    /// Writes the output lines that a text is broken into, but for the last. @param text: it. @param place: how far it has been read; it is left as from the start of the last line. @param out: where the lines go. @returns where the last line starts.
    fn lay(&self, text: &[u8], place: &mut Place, out: &mut dyn Write) -> io::Result<usize> {
        let mut start = 0;
        while place.at < text.len() {
            let (length, c) = self.chars.step(&text[place.at..]);
            let mut column = self.widened(place, c, length);
            while column > self.width && place.at > start {
                let end = place.blank.take().unwrap_or(place.at);
                out.write_all(&text[start..end])?;
                out.write_all(b"\n")?;
                start = end;
                place.column = 0;
                let mut again = end;
                while again < place.at {
                    let (length, c) = self.chars.step(&text[again..]);
                    place.column = self.widened(place, c, length);
                    again += length;
                }
                column = self.widened(place, c, length);
            }
            place.column = column;
            place.at += length;
            if self.at_blanks && blank(c) {
                place.blank = Some(place.at);
            }
        }
        place.at -= start;
        place.blank = place.blank.map(|end| end - start);
        Ok(start)
    }
}

impl Filter for Folder {
    /// @param piece: the next of the input; @param out: where the result goes.
    fn take(&mut self, piece: Piece<'_>, out: &mut dyn Write) -> io::Result<()> {
        let Piece::Bytes(bytes) = piece else {
            out.write_all(&self.line)?;
            self.line.clear();
            self.place = self.place.of_next_line();
            return Ok(());
        };
        for line in bytes.split_inclusive(|&b| b == b'\n') {
            let text = line.strip_suffix(b"\n").unwrap_or(line);
            let is_ended = text.len() < line.len();
            if is_ended && self.line.is_empty() && self.is_plain(text) {
                self.plain(text, out)?;
                self.place.last = if text.is_empty() { self.place.last } else { 1 };
                continue;
            }
            let (mut held, mut place) = (std::mem::take(&mut self.line), std::mem::take(&mut self.place));
            let is_whole = is_ended && held.is_empty();
            if !is_whole {
                held.extend_from_slice(text);
            }
            let text = if is_whole { text } else { &held };
            let start = self.lay(text, &mut place, out)?;
            if is_ended {
                out.write_all(&text[start..])?;
                out.write_all(b"\n")?;
                held.clear();
                place = place.of_next_line();
            } else {
                held.drain(..start);
            }
            self.place = place;
            self.line = held;
        }
        Ok(())
    }
}

const USAGE: &str = "Usage: fold [OPTION]... [FILE]...
Break the lines of each FILE that are longer than the width, and write them to
standard output. With no FILE, or when FILE is -, read standard input.

  -b, --bytes        count bytes, not columns
  -c, --characters   count characters, not columns
  -s, --spaces       break behind the last blank that fits, if there is one
  -w, --width=WIDTH  the longest line; 80 unless given
      --help         display this help and exit
      --version      output version information and exit
";
