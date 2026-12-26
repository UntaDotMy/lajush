//! In-process `nl`.

use std::io::{self, Write};

use memchr::memchr;

use crate::builtin_io::gnu_quote;
use crate::count::{Wrong, decimal};
use crate::getopt::{Item, Spec, scan};
use crate::gnu_regex::{Dialect, Syntax, parse_as};
use crate::posix_match::Regex;
use crate::text::{Filter, Piece, feed};
use crate::tool::{Io, tool};
use crate::utf8::Chars;

tool!(Nl, "nl", "number lines of files", run);

const SPEC: Spec = Spec {
    flags: "p",
    valued: "h:b:f:v:i:l:s:w:n:d",
    long: &[
        ("header-numbering", true),
        ("body-numbering", true),
        ("footer-numbering", true),
        ("starting-line-number", true),
        ("line-increment", true),
        ("no-renumber", false),
        ("join-blank-lines", true),
        ("number-separator", true),
        ("number-width", true),
        ("number-format", true),
        ("section-delimiter", true),
        ("help", false),
        ("version", false),
    ],
    optional: &[],
};

/// Which lines of a part get a number.
enum Style {
    All,
    Filled,
    None,
    Matching(Box<Regex>),
}

/// How a number stands in its column.
#[derive(Clone, Copy)]
enum Format {
    Left,
    Right,
    Zeros,
}

/// Runs `nl`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let chars = Chars::of_input(io.counts_bytes);
    let mut n = Numbered {
        styles: [Style::None, Style::Filled, Style::None],
        part: 1,
        first: 1,
        step: 1,
        restarts: true,
        blanks: 1,
        format: Format::Right,
        width: 6,
        separator: b"\t".to_vec(),
        mark: b"\\:".to_vec(),
        number: Some(1),
        skipped: 0,
        overflow: false,
    };
    let (mut names, mut is_misused) = (Vec::new(), false);
    for item in scan(args, &SPEC) {
        let (option, value) = match item {
            Ok(Item::Operand(name)) => {
                names.push(name);
                continue;
            }
            Ok(Item::Short(option, value)) => (option, value.unwrap_or_default()),
            Ok(Item::Long("help", _)) => return if is_misused { misused(io) } else { io.say(USAGE) },
            Ok(Item::Long("version", _)) if is_misused => return misused(io),
            Ok(Item::Long("version", _)) => return io.say(&format!("nl (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Ok(Item::Long(name, value)) => (short(name), value.unwrap_or_default()),
            Err(message) => return io.misused("nl", &message),
        };
        match n.set(option, &value, chars) {
            Ok(()) => {}
            Err((message, true)) => {
                io.complain("nl", &message);
                is_misused = true;
            }
            Err((message, false)) => {
                io.complain("nl", &message);
                return 1;
            }
        }
    }
    if is_misused {
        return misused(io);
    }
    n.number = Some(n.first);
    match feed(io, "nl", &names, &mut n) {
        Ok(_) | Err(_) if n.overflow => {
            io.complain("nl", "line number overflow");
            1
        }
        Ok(status) | Err(status) => status,
    }
}

/// Points to the help, after what was wrong has been said. @param io: the command's streams.
fn misused(io: &mut Io) -> u8 {
    let _ = io.out.flush();
    let _ = io.err.write_all(b"Try 'nl --help' for more information.\n");
    1
}

/// The letter of a long option. @param name: it.
fn short(name: &str) -> char {
    match name {
        "header-numbering" => 'h',
        "body-numbering" => 'b',
        "footer-numbering" => 'f',
        "starting-line-number" => 'v',
        "line-increment" => 'i',
        "no-renumber" => 'p',
        "join-blank-lines" => 'l',
        "number-separator" => 's',
        "number-width" => 'w',
        "number-format" => 'n',
        _ => 'd',
    }
}

/// A whole number with a sign. @param text: it. @param lowest: the least that is taken. @param highest: the most. @param what: what it is the number of. @returns what to say if it is none.
fn number(text: &str, lowest: i64, highest: i64, what: &str) -> Result<i64, String> {
    let told = format!("invalid {what}: {}", gnu_quote(text));
    let digits = text.trim_start_matches([' ', '\t', '\n', '\u{b}', '\u{c}', '\r']);
    let bare = digits.strip_prefix(['+', '-']).unwrap_or(digits);
    if bare.is_empty() || !bare.bytes().all(|b| b.is_ascii_digit()) {
        return Err(told);
    }
    match digits.parse::<i64>() {
        Ok(number) if number > highest => Err(format!("{told}: Value too large for defined data type")),
        Ok(number) if number < lowest => Err(format!("{told}: Numerical result out of range")),
        Ok(number) => Ok(number),
        Err(_) if lowest > i64::MIN && digits.starts_with('-') => Err(format!("{told}: Numerical result out of range")),
        Err(_) => Err(format!("{told}: Value too large for defined data type")),
    }
}

/// Numbers lines, and knows the pages and the three parts of each.
struct Numbered {
    /// Of the head, the body and the foot of a page.
    styles: [Style; 3],
    part: usize,
    first: i64,
    step: i64,
    /// Whether each part begins with the first number again.
    restarts: bool,
    /// How many blank lines count as one.
    blanks: u64,
    format: Format,
    width: usize,
    separator: Vec<u8>,
    /// What a line holds one, two or three times that begins the foot, the body or the head. None is looked for if it is empty.
    mark: Vec<u8>,
    /// The next number; none after the largest.
    number: Option<i64>,
    skipped: u64,
    overflow: bool,
}

impl Numbered {
    /// Takes an option. @param option: its letter. @param value: its value. @param chars: what a character is. @returns what is wrong with it, and whether the other options are still read.
    fn set(&mut self, option: char, value: &str, chars: Chars) -> Result<(), (String, bool)> {
        // @param message: what is wrong.
        let ends = |message| (message, false);
        match option {
            'h' | 'b' | 'f' => {
                let (part, name) = match option {
                    'h' => (0, "header"),
                    'b' => (1, "body"),
                    _ => (2, "footer"),
                };
                self.styles[part] = match value.as_bytes().first() {
                    Some(b'a') => Style::All,
                    Some(b't') => Style::Filled,
                    Some(b'n') => Style::None,
                    Some(b'p') => {
                        let parsed = parse_as(&value[1..], Syntax::Basic, Dialect::Loose, false, chars).map_err(ends)?;
                        Style::Matching(Box::new(
                            Regex::new(parsed, brush_core::rawbytes::encode(&value[1..]).into_owned(), false, false).map_err(ends)?,
                        ))
                    }
                    _ => return Err((format!("invalid {name} numbering style: {}", gnu_quote(value)), true)),
                };
            }
            'v' => self.first = number(value, i64::MIN, i64::MAX, "starting line number").map_err(ends)?,
            'i' => self.step = number(value, i64::MIN, i64::MAX, "line number increment").map_err(ends)?,
            'l' => {
                self.blanks = match decimal(value, "") {
                    Ok(count @ 0..) => u64::try_from(count).unwrap_or(u64::MAX).max(1),
                    Err(Wrong::Size) if !value.contains('-') => u64::MAX,
                    _ => number(value, 1, i64::MAX, "line number of blank lines").map_err(ends)?.unsigned_abs(),
                }
            }
            'w' => {
                let width = number(value, 1, i64::from(i32::MAX), "line number field width").map_err(ends)?;
                self.width = usize::try_from(width).unwrap_or(usize::MAX);
            }
            'p' => self.restarts = false,
            's' => self.separator = brush_core::rawbytes::encode(value).into_owned(),
            'n' => {
                self.format = match value {
                    "ln" => Format::Left,
                    "rn" => Format::Right,
                    "rz" => Format::Zeros,
                    _ => return Err((format!("invalid line numbering format: {}", gnu_quote(value)), true)),
                }
            }
            _ => {
                self.mark = brush_core::rawbytes::encode(value).into_owned();
                if !value.is_empty() && chars.step(&self.mark).0 == self.mark.len() {
                    self.mark.push(b':');
                }
            }
        }
        Ok(())
    }

    /// The part of a page that a line begins, if it does. @param line: it.
    fn begins(&self, line: &[u8]) -> Option<usize> {
        let times = line.len().checked_div(self.mark.len())?;
        let is_mark = (1..=3).contains(&times) && line.chunks(self.mark.len()).all(|part| part == self.mark);
        is_mark.then(|| 3 - times)
    }

    /// Whether a line gets a number. @param line: it, without its end.
    fn counts(&mut self, line: &[u8]) -> io::Result<bool> {
        Ok(match &mut self.styles[self.part] {
            Style::All if self.blanks > 1 && line.is_empty() => {
                self.skipped += 1;
                self.skipped == self.blanks
            }
            Style::All => true,
            Style::Filled => !line.is_empty(),
            Style::None => false,
            Style::Matching(regex) => regex.find(line, 0).map_err(io::Error::other)?.is_some(),
        })
    }

    /// Writes a line. @param line: it, without its end. @param out: where to.
    fn line(&mut self, line: &[u8], out: &mut dyn Write) -> io::Result<()> {
        if let Some(part) = self.begins(line) {
            self.part = part;
            if self.restarts {
                self.number = Some(self.first);
            }
            return out.write_all(b"\n");
        }
        if self.counts(line)? {
            self.skipped = 0;
            let Some(number) = self.number else {
                self.overflow = true;
                return Err(io::ErrorKind::BrokenPipe.into());
            };
            self.number = number.checked_add(self.step);
            let width = self.width;
            match self.format {
                Format::Left => write!(out, "{number:<width$}")?,
                Format::Right => write!(out, "{number:>width$}")?,
                Format::Zeros => write!(out, "{number:0width$}")?,
            }
            out.write_all(&self.separator)?;
        } else {
            write!(out, "{:1$}", "", self.width + self.separator.len())?;
        }
        out.write_all(line)?;
        out.write_all(b"\n")
    }
}

impl Filter for Numbered {
    /// @param piece: the next of the input; @param out: where the result goes.
    fn take(&mut self, piece: Piece<'_>, out: &mut dyn Write) -> io::Result<()> {
        let Piece::Bytes(mut rest) = piece else { return Ok(()) };
        while !rest.is_empty() {
            let end = memchr(b'\n', rest).unwrap_or(rest.len());
            self.line(&rest[..end], out)?;
            rest = rest.get(end + 1..).unwrap_or_default();
        }
        Ok(())
    }
}

const USAGE: &str = "Usage: nl [OPTION]... [FILE]...
Write each FILE with numbers before its lines. With no FILE, or when FILE is -,
read standard input.

  -b, --body-numbering=STYLE    which lines of a page's body get a number (t)
  -h, --header-numbering=STYLE  which lines of its head (n)
  -f, --footer-numbering=STYLE  which lines of its foot (n)
  -d, --section-delimiter=CC    the two characters that mark the parts (\\:)
  -i, --line-increment=N        how much is added for each line (1)
  -l, --join-blank-lines=N      count N blank lines as one (1)
  -n, --number-format=FORMAT    ln: at the left; rn: at the right; rz: with zeros
  -p, --no-renumber             go on counting from one part to the next
  -s, --number-separator=TEXT   what stands behind the number (a tab)
  -v, --starting-line-number=N  the first number (1)
  -w, --number-width=N          how wide the column of the numbers is (6)
      --help                    display this help and exit
      --version                 output version information and exit

STYLE is a for all lines, t for those that are not empty, n for none, or pREGEX
for those that match. A line \\:\\:\\: begins a head, \\:\\: a body and \\: a foot.
";
