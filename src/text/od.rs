//! In-process `od`.

use std::io::{self, Read, Seek, SeekFrom, Write};

use crate::builtin_io::{Failure, gnu_quote, maybe_quote, os_error_text, read_some};
use crate::cfmt;
use crate::count::{Wrong, whole};
use crate::getopt::{Item, Spec, argmatch, scan};
use crate::ldouble::{self, LongDouble};
use crate::text::{Stop, open, status_of};
use crate::tool::{Io, tool};

tool!(Od, "od", "print bytes as numbers or characters", run);

const SPEC: Spec = Spec {
    flags: "aBbcDdeFfHhIiLlOosvXx",
    valued: "A:j:N:S:t:w::",
    long: &[
        ("skip-bytes", true),
        ("address-radix", true),
        ("read-bytes", true),
        ("format", true),
        ("output-duplicates", false),
        ("strings", false),
        ("traditional", false),
        ("width", false),
        ("endian", true),
        ("help", false),
        ("version", false),
    ],
    optional: &["strings", "width"],
};

/// How many bytes a line shows unless told otherwise, and with `-w` alone.
const LINE: (usize, usize) = (16, 32);

/// The longest line that is made.
const WIDEST: usize = 1 << 26;

/// How much is read at once at least, and how much of the result is gathered before it is written.
const ROOM: (usize, usize) = (1 << 16, 1 << 15);

/// The shortest run of characters that `--strings` shows unless told otherwise.
const SHORTEST: u64 = 3;

/// How the bytes of a field are read and shown.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Signed,
    Unsigned,
    Octal,
    Hex,
    /// A number with a fraction, in two bytes: IEEE's `binary16`; in 16: the 80 bits of x86.
    Float,
    /// The upper half of a `binary32`.
    Brain,
    /// A character by its name in ASCII, whatever its top bit.
    Named,
    Char,
}

/// One way to show the bytes, on a line of its own.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Format {
    kind: Kind,
    size: usize,
    /// How many columns a field needs at most.
    width: usize,
    /// Whether the characters follow the fields.
    has_text: bool,
}

impl Format {
    /// @param kind: how a field is shown. @param size: how many bytes it has.
    fn new(kind: Kind, size: usize) -> Self {
        let bits = size * 8;
        let width = match kind {
            Kind::Signed => decimal_digits(bits - 1) + 1,
            Kind::Unsigned => decimal_digits(bits),
            Kind::Octal => bits.div_ceil(3),
            Kind::Hex => bits / 4,
            Kind::Float if size == 8 => 24,
            Kind::Float if size == 16 => 29,
            Kind::Float | Kind::Brain => 15,
            Kind::Named | Kind::Char => 3,
        };
        Self { kind, size, width, has_text: false }
    }

    /// Reads the ways to show the bytes that a text such as `x1z` or `d4fL` names. @param text: it. @returns what is wrong with it otherwise.
    fn all(text: &str) -> Result<Vec<Self>, String> {
        let mut found = Vec::new();
        let mut rest = text;
        while let Some(letter) = rest.chars().next() {
            rest = &rest[letter.len_utf8()..];
            let mut format = match letter {
                'd' => Self::sized(Kind::Signed, text, &mut rest)?,
                'u' => Self::sized(Kind::Unsigned, text, &mut rest)?,
                'o' => Self::sized(Kind::Octal, text, &mut rest)?,
                'x' => Self::sized(Kind::Hex, text, &mut rest)?,
                'f' => Self::sized(Kind::Float, text, &mut rest)?,
                'a' => Self::new(Kind::Named, 1),
                'c' => Self::new(Kind::Char, 1),
                _ => return Err(format!("invalid character '{letter}' in type string {}", gnu_quote(text))),
            };
            if let Some(after) = rest.strip_prefix('z') {
                format.has_text = true;
                rest = after;
            }
            found.push(format);
        }
        Ok(found)
    }

    /// Reads the size behind a letter: a number of bytes, or the letter of a type in C. @param kind: what the letter stands for. @param text: the whole text. @param rest: what is left of it.
    fn sized(kind: Kind, text: &str, rest: &mut &str) -> Result<Self, String> {
        const WHOLE: (&[(char, usize)], usize, &[usize], &str) = (&[('C', 1), ('S', 2), ('I', 4), ('L', 8)], 4, &[1, 2, 4, 8], "integral");
        const FLOAT: (&[(char, usize)], usize, &[usize], &str) =
            (&[('B', 2), ('H', 2), ('F', 4), ('D', 8), ('L', 16)], 8, &[2, 4, 8, 16], "floating point");
        let (letters, usual, sizes, name) = if kind == Kind::Float { FLOAT } else { WHOLE };
        if let Some((letter, size)) = letters.iter().find(|(letter, _)| rest.starts_with(*letter)) {
            *rest = &rest[1..];
            return Ok(Self::new(if *letter == 'B' { Kind::Brain } else { kind }, *size));
        }
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return Ok(Self::new(kind, usual));
        }
        let size = rest[..digits].parse::<i32>().map_err(|_| format!("invalid type string {}", gnu_quote(text)))?;
        *rest = &rest[digits..];
        match sizes.iter().find(|known| i32::try_from(**known) == Ok(size)) {
            Some(size) => Ok(Self::new(kind, *size)),
            None => Err(format!("invalid type string {};\nthis system doesn't provide a {size}-byte {name} type", gnu_quote(text))),
        }
    }
}

/// How many decimal digits a number of so many bits has at most. @param bits: they.
const fn decimal_digits(bits: usize) -> usize {
    (bits * 146).div_ceil(485)
}

/// How the offset at the start of a line is shown.
struct Address {
    base: u64,
    /// How many digits it has at least, and how many blanks stand in its place on further lines.
    digits: usize,
    is_shown: bool,
    /// What is added for the second address, in parentheses. Alone it is the first one, as GNU's.
    label: Option<i128>,
}

impl Address {
    /// @param to: gets the address. @param at: it. @param end: what follows it.
    fn write(&self, to: &mut Vec<u8>, at: u64, end: Option<u8>) {
        if self.is_shown {
            self.write_number(to, at);
        }
        match self.label {
            Some(more) => {
                to.extend_from_slice(if self.is_shown { b" (" } else { b"(" });
                self.write_number(to, (i128::from(at) + more) as u64);
                to.push(b')');
            }
            None if !self.is_shown => return,
            None => {}
        }
        to.extend(end);
    }

    /// @param to: gets the digits. @param number: it.
    fn write_number(&self, to: &mut Vec<u8>, mut number: u64) {
        let mut digits = [b'0'; 24];
        let mut at = digits.len();
        while number > 0 {
            at -= 1;
            digits[at] = HEX[(number % self.base) as usize];
            number /= self.base;
        }
        to.extend_from_slice(&digits[at.min(digits.len() - self.digits)..]);
    }
}

/// What was asked for.
struct Options {
    address: Address,
    formats: Vec<Format>,
    skip: u64,
    most: Option<u64>,
    /// The shortest run of characters to be shown, if it is these.
    strings: Option<u64>,
    shows_all: bool,
    is_big: bool,
    block: usize,
    /// What is said of a width that the fields do not fill.
    warning: Option<String>,
}

/// The options as they are read.
struct Asked {
    o: Options,
    width: Option<u64>,
    is_modern: bool,
    is_traditional: bool,
    operands: Vec<String>,
    /// Whether a wrong type was told of.
    is_wrong: bool,
}

/// Runs `od`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let o = Options {
        address: Address { base: 8, digits: 7, is_shown: true, label: None },
        formats: Vec::new(),
        skip: 0,
        most: None,
        strings: None,
        shows_all: false,
        is_big: false,
        block: 0,
        warning: None,
    };
    let mut asked = Asked { o, width: None, is_modern: false, is_traditional: false, operands: Vec::new(), is_wrong: false };
    for item in scan(args, &SPEC) {
        match item {
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long("version", _)) => return io.say(&format!("od (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Ok(Item::Long("endian", word)) => match argmatch("--endian", &word.unwrap_or_default(), &[("little", false), ("big", true)]) {
                Ok(is_big) => asked.o.is_big = is_big,
                Err(message) => return io.misused("od", &message),
            },
            Ok(item) => {
                if let Err(message) = asked.take(io, item) {
                    io.complain("od", &message);
                    return 1;
                }
            }
            Err(message) => return io.misused("od", &message),
        }
    }
    if asked.is_wrong {
        return 1;
    }
    if let Err(message) = asked.take_old_offsets() {
        io.complain("od", &message);
        return 1;
    }
    if asked.is_traditional && asked.operands.len() > 1 {
        io.complain("od", &format!("extra operand {}", gnu_quote(&asked.operands[1])));
        return io.misused("od", "compatibility mode supports at most one file");
    }
    let (o, names) = match asked.finished() {
        Ok(all) => all,
        Err(message) => {
            io.complain("od", &message);
            return 1;
        }
    };
    let result = show(io, &o, &names);
    status_of(io, "od", result)
}

impl Asked {
    /// Takes one option or operand. @param io: the command's streams. @param item: it. @returns what is wrong with it.
    fn take(&mut self, io: &mut Io, item: Item) -> Result<(), String> {
        let type_name = match item {
            Item::Operand(name) => {
                self.operands.push(name);
                return Ok(());
            }
            Item::Long("traditional", _) => {
                self.is_traditional = true;
                return Ok(());
            }
            Item::Short('a', _) => "a",
            Item::Short('b', _) => "o1",
            Item::Short('c', _) => "c",
            Item::Short('D', _) => "u4",
            Item::Short('d', _) => "u2",
            Item::Short('F' | 'e', _) => "fD",
            Item::Short('f', _) => "fF",
            Item::Short('H' | 'X', _) => "x4",
            Item::Short('i', _) => "dI",
            Item::Short('I' | 'L' | 'l', _) => "dL",
            Item::Short('O', _) => "o4",
            Item::Short('B' | 'o', _) => "o2",
            Item::Short('s', _) => "d2",
            Item::Short('h' | 'x', _) => "x2",
            item => {
                self.is_modern = true;
                return self.take_modern(io, item);
            }
        };
        self.add_formats(io, type_name);
        Ok(())
    }

    /// Takes one of the options that POSIX gave the command. @param io: the command's streams. @param item: it. @returns what is wrong with it.
    fn take_modern(&mut self, io: &mut Io, item: Item) -> Result<(), String> {
        /// The letters that are units.
        const UNITS: &str = "bEGKkMmPQRTYZ";
        /// A number of bytes. @param option: whose. @param text: it. @param units: the letters that are units.
        fn number(option: &str, text: &str, units: &str) -> Result<u64, String> {
            let count = if units.is_empty() { crate::count::decimal(text, units) } else { whole(text, units) };
            match count {
                Ok(count) if count < 0 => Err(Wrong::Text.told(option, text)),
                Ok(count) => u64::try_from(count).ok().filter(|count| i64::try_from(*count).is_ok()).ok_or(Wrong::Size.told(option, text)),
                Err(wrong) => Err(wrong.told(option, text)),
            }
        }
        match item {
            Item::Short('A', Some(text)) | Item::Long("address-radix", Some(text)) => {
                let letter = text.chars().next().unwrap_or('\0');
                let (base, digits) = match letter {
                    'd' => (10, 7),
                    'o' => (8, 7),
                    'x' => (16, 6),
                    'n' => (8, 0),
                    _ => return Err(format!("invalid output address radix '{letter}'; it must be one character from [doxn]")),
                };
                self.o.address = Address { base, digits, is_shown: letter != 'n', label: None };
            }
            Item::Short('j', Some(text)) => self.o.skip = number("-j", &text, UNITS)?,
            Item::Long("skip-bytes", Some(text)) => self.o.skip = number("--skip-bytes", &text, UNITS)?,
            Item::Short('N', Some(text)) => self.o.most = Some(number("-N", &text, UNITS)?),
            Item::Long("read-bytes", Some(text)) => self.o.most = Some(number("--read-bytes", &text, UNITS)?),
            Item::Short('S', Some(text)) => self.o.strings = Some(number("-S", &text, UNITS)?),
            Item::Long("strings", text) => {
                self.o.strings = Some(text.map_or(Ok(SHORTEST), |text| number("--strings", &text, UNITS))?);
            }
            Item::Short('t', Some(text)) | Item::Long("format", Some(text)) => self.add_formats(io, &text),
            Item::Short('w', text) => self.take_width("-w", text.as_deref(), |text| number("-w", text, ""))?,
            Item::Long("width", text) => self.take_width("--width", text.as_deref(), |text| number("--width", text, ""))?,
            _ => self.o.shows_all = true,
        }
        Ok(())
    }

    /// @param option: as it was written. @param text: the width, if one was given. @param number: reads it.
    fn take_width(&mut self, option: &str, text: Option<&str>, number: impl Fn(&str) -> Result<u64, String>) -> Result<(), String> {
        self.width = Some(match text {
            None => LINE.1 as u64,
            Some(text) => match number(text)? {
                0 => return Err(Wrong::Text.told(option, text)),
                width => width,
            },
        });
        Ok(())
    }

    /// Adds ways to show the bytes; a wrong one is told of, and the rest of the command line is still read. @param io: the command's streams. @param text: their names.
    fn add_formats(&mut self, io: &mut Io, text: &str) {
        match Format::all(text) {
            Ok(formats) => self.o.formats.extend(formats),
            Err(message) => {
                io.complain("od", &message);
                self.is_wrong = true;
            }
        }
    }

    /// Reads the operands that are offsets in the old way: `[+]OFFSET[.][b]`, and a label behind it.
    fn take_old_offsets(&mut self) -> Result<(), String> {
        if self.is_modern && !self.is_traditional {
            return Ok(());
        }
        let is_old = self.is_traditional;
        let names: Vec<&str> = self.operands.iter().map(String::as_str).collect();
        // @param text: an operand.
        let may_be = |text: &str| is_old || text.starts_with('+') || (names.len() == 2 && text.starts_with(|c: char| c.is_ascii_digit()));
        let (kept, skip, label) = match names[..] {
            [only] if may_be(only) => (0, old_offset(only)?, None),
            [first, second] if may_be(second) => match (old_offset(second)?, if is_old { old_offset(first)? } else { None }) {
                (Some(label), Some(skip)) => (0, Some(skip), Some(label)),
                (skip, _) => (1, skip, None),
            },
            [_, second, third] if is_old => match (old_offset(second)?, old_offset(third)?) {
                (Some(skip), Some(label)) => (1, Some(skip), Some(label)),
                _ => return Ok(()),
            },
            _ => return Ok(()),
        };
        if let Some(skip) = skip {
            self.o.skip = skip;
            self.operands.truncate(kept);
        }
        if let Some(label) = label {
            let is_shown = self.o.address.is_shown;
            if !is_shown {
                (self.o.address.base, self.o.address.digits) = (8, 7);
            }
            self.o.address.label = Some(if is_shown { i128::from(label) - i128::from(self.o.skip) } else { 0 });
        }
        Ok(())
    }

    /// What was asked for, once all is read.
    fn finished(self) -> Result<(Options, Vec<String>), String> {
        let (mut o, mut names) = (self.o, self.operands);
        if o.strings.is_some() && !o.formats.is_empty() {
            return Err("no type may be specified when dumping strings".to_owned());
        }
        if o.most.is_some_and(|most| o.skip + most > i64::MAX as u64) {
            return Err("skip-bytes + read-bytes is too large".to_owned());
        }
        if o.formats.is_empty() {
            o.formats.push(Format::new(Kind::Octal, 2));
        }
        if names.is_empty() {
            names.push("-".to_owned());
        }
        let step = o.step();
        o.block = match self.width {
            None => LINE.0.max(step),
            Some(width) => match usize::try_from(width) {
                Ok(width) if width <= WIDEST && width.is_multiple_of(step) => width,
                Ok(width) if width <= WIDEST => {
                    o.warning = Some(format!("warning: invalid width {width}; using {step} instead"));
                    step
                }
                _ => return Err(format!("{width} is too large")),
            },
        };
        Ok((o, names))
    }
}

impl Options {
    /// How many bytes the fields of all lines have in common: the size of the largest, as each is a power of two.
    fn step(&self) -> usize {
        self.formats.iter().map(|format| format.size).max().unwrap_or(1)
    }
}

/// An offset in the old way: octal, hexadecimal behind `0x`, decimal before a `.`; `b` stands for 512 bytes and `B` for 1024. @param text: it. @returns none if it is not one.
fn old_offset(text: &str) -> Result<Option<u64>, String> {
    let bare = text.strip_prefix('+').unwrap_or(text);
    if !bare.starts_with(|c: char| c.is_ascii_digit()) {
        return Ok(None);
    }
    let (digits, unit, base) = if let Some((digits, unit @ ("" | "b" | "B"))) = bare.split_once('.') {
        (digits, unit, 10)
    } else {
        let hex = bare.strip_prefix("0x").or_else(|| bare.strip_prefix("0X"));
        let (digits, base) = hex.map_or((bare, 8), |hex| (hex, 16));
        let end = digits.find(|c: char| !c.is_digit(base)).unwrap_or(digits.len());
        (&digits[..end], &digits[end..], base)
    };
    let factor = match unit {
        "" => 1,
        "b" => 512,
        "B" => 1024,
        _ => return Ok(None),
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(base)) {
        return Ok(None);
    }
    let number = u64::from_str_radix(digits, base).ok().and_then(|number| number.checked_mul(factor));
    match number.filter(|number| i64::try_from(*number).is_ok()) {
        Some(number) => Ok(Some(number)),
        None => Err(format!("{}: Numerical result out of range", maybe_quote(text))),
    }
}

/// The files, one behind the other.
struct Input<'n> {
    names: std::slice::Iter<'n, String>,
    now: Option<(Box<dyn Read>, &'n str)>,
    /// How many bytes are still to be passed over, and how many to be read at most.
    skip: u64,
    left: Option<u64>,
    status: u8,
    /// Whether a file could not be read, or opened, once another was being shown.
    has_gap: bool,
}

impl<'n> Input<'n> {
    /// Tells why a file cannot be read. @param io: the command's streams. @param name: the file. @param e: the reason.
    fn complain(&mut self, io: &mut Io, name: &str, e: &io::Error) {
        let name = if name == "-" { "standard input" } else { name };
        io.complain("od", &format!("{}: {}", maybe_quote(name), os_error_text(e)));
        self.status = 1;
    }

    /// Opens the next file that can be. @param io: the command's streams. @returns whether there is one.
    fn open_next(&mut self, io: &mut Io) -> bool {
        self.now = None;
        while let Some(name) = self.names.next() {
            match self.open(io, name) {
                Ok(from) => {
                    self.now = Some((from, name));
                    return true;
                }
                Err(e) => self.complain(io, name, &e),
            }
        }
        false
    }

    /// Opens one file; in a regular one, what is to be passed over is not read. @param io: the command's streams. @param name: the file.
    fn open(&mut self, io: &mut Io, name: &'n str) -> io::Result<Box<dyn Read>> {
        if self.skip > 0 {
            let file = if name == "-" { io.stdin_file() } else { std::fs::File::open((io.followed)(name)).ok() };
            if let Some(mut file) = file
                && let Ok(meta) = file.metadata()
                && meta.is_file()
                && meta.len() > 4096
            {
                let at = file.stream_position()?;
                let step = meta.len().saturating_sub(at).min(self.skip);
                file.seek(SeekFrom::Start(at + step))?;
                self.skip -= step;
                if name != "-" {
                    return Ok(Box::new(file));
                }
            }
        }
        open(io, name)
    }

    /// Passes over what is not to be shown. @param io: the command's streams. @param room: is read into.
    fn pass_over(&mut self, io: &mut Io, room: &mut [u8]) {
        while self.skip > 0 && self.now.is_some() {
            let most = usize::try_from(self.skip).map_or(room.len(), |skip| skip.min(room.len()));
            self.skip -= self.read_now(io, &mut room[..most]) as u64;
        }
    }

    /// Reads on, from the next file where one has ended. @param io: the command's streams. @param room: is read into, no more than is still wanted. @returns how many bytes; 0 once all have ended.
    fn read(&mut self, io: &mut Io, room: &mut [u8]) -> usize {
        let before = self.status;
        self.status = 0;
        let most = self.left.and_then(|left| usize::try_from(left).ok()).map_or(room.len(), |left| left.min(room.len()));
        let mut got = 0;
        while most > 0 && got == 0 && self.now.is_some() {
            got = self.read_now(io, &mut room[..most]);
        }
        self.left = self.left.map(|left| left - got as u64);
        self.has_gap |= self.status != 0;
        self.status |= before;
        got
    }

    /// Reads from the file that is open; where nothing is left of it, the next is opened. @param io: the command's streams. @param room: is read into. @returns how many bytes.
    fn read_now(&mut self, io: &mut Io, room: &mut [u8]) -> usize {
        let Some((from, name)) = &mut self.now else { return 0 };
        let name = *name;
        let got = match read_some(&mut **from, room) {
            Ok(got) => got,
            Err(Failure::Read(e) | Failure::Write(e)) => {
                self.complain(io, name, &e);
                0
            }
        };
        if got == 0 {
            self.open_next(io);
        }
        got
    }
}

/// Shows the files. @param io: the command's streams. @param o: what was asked for. @param names: the files. @returns the status.
fn show(io: &mut Io, o: &Options, names: &[String]) -> Result<u8, Stop> {
    let mut input = Input { names: names.iter(), now: None, skip: o.skip, left: o.most, status: 0, has_gap: false };
    if !input.open_next(io) {
        return Ok(1);
    }
    let mut room = vec![0; ROOM.0.next_multiple_of(o.block)];
    input.pass_over(io, &mut room);
    if input.skip > 0 {
        io.complain("od", "cannot skip past end of combined input");
        return Ok(1);
    }
    if let Some(warning) = &o.warning {
        io.complain("od", warning);
    }
    match o.strings {
        Some(shortest) => write_strings(io, o, &mut input, &mut room, shortest)?,
        None => write_blocks(io, o, &mut input, &mut room)?,
    }
    Ok(input.status)
}

/// Shows the input block by block. @param io: the command's streams. @param o: what was asked for. @param input: the files. @param room: is read into.
fn write_blocks(io: &mut Io, o: &Options, input: &mut Input, room: &mut [u8]) -> Result<(), Stop> {
    let mut lines = Lines::new(o);
    let mut made = Vec::with_capacity(ROOM.1 * 2);
    let (mut at, mut held, mut got) = (o.skip, 0, input.read(io, room));
    while got > 0 {
        crate::stop::check();
        held += got;
        let whole = held - held % o.block;
        for start in (0..whole).step_by(o.block) {
            lines.write(&mut made, at, &room[start..start + o.block], o.block);
            at += o.block as u64;
            if made.len() >= ROOM.1 {
                io.out.write_all(&made)?;
                made.clear();
            }
        }
        room.copy_within(whole..held, 0);
        held -= whole;
        io.out.write_all(&made)?;
        made.clear();
        got = input.read(io, &mut room[held..]);
    }
    if held > 0 {
        let padded = held.next_multiple_of(o.step());
        room[held..padded].fill(0);
        lines.write(&mut made, at, &room[..padded], held);
        at += held as u64;
    }
    if !input.has_gap || at > 0 {
        o.address.write(&mut made, at, Some(b'\n'));
    }
    Ok(io.out.write_all(&made)?)
}

/// Shows the runs of characters that a NUL ends, or the last byte that was asked for. @param io: the command's streams. @param o: what was asked for. @param input: the files. @param room: is read into. @param shortest: how long a run is at least.
fn write_strings(io: &mut Io, o: &Options, input: &mut Input, room: &mut [u8], shortest: u64) -> Result<(), Stop> {
    let mut run = Vec::new();
    let mut made = Vec::new();
    // @param made: gets the line. @param at: where the run ends. @param run: it.
    let write = |made: &mut Vec<u8>, at: u64, run: &[u8]| {
        o.address.write(made, at - run.len() as u64, Some(b' '));
        made.extend_from_slice(run);
        made.push(b'\n');
    };
    let (mut at, mut got) = (o.skip, input.read(io, room));
    while got > 0 {
        crate::stop::check();
        for byte in &room[..got] {
            if matches!(byte, b' '..=b'~') {
                run.push(*byte);
            } else {
                if *byte == 0 && run.len() as u64 >= shortest {
                    write(&mut made, at, &run);
                }
                run.clear();
            }
            at += 1;
        }
        io.out.write_all(&made)?;
        made.clear();
        got = input.read(io, room);
    }
    if input.left == Some(0) && !run.is_empty() && run.len() as u64 >= shortest {
        write(&mut made, at, &run);
    }
    Ok(io.out.write_all(&made)?)
}

/// A line that shows a block in one way: blanks, and where each field ends.
struct Row {
    format: Format,
    ends: Vec<usize>,
    line: Vec<u8>,
}

/// The lines that show one block after another.
struct Lines<'o> {
    o: &'o Options,
    rows: Vec<Row>,
    /// The last block, and whether a `*` already stands for those like it.
    last: Option<Vec<u8>>,
    is_told: bool,
}

impl<'o> Lines<'o> {
    /// @param o: what was asked for.
    fn new(o: &'o Options) -> Self {
        let columns = o.formats.iter().map(|format| (format.width + 1) * (o.block / format.size)).max().unwrap_or(0);
        // @param format: how the fields of the line are shown.
        let row = |format: &Format| {
            let fields = o.block / format.size;
            let blanks = columns - format.width * fields;
            let mut ends = Vec::with_capacity(fields);
            let (mut end, mut left) = (0, blanks);
            for field in (0..fields).rev() {
                let next = field * (blanks / fields) + field * (blanks % fields) / fields;
                end += left - next + format.width;
                left = next;
                ends.push(end);
            }
            Row { format: *format, ends, line: vec![b' '; end] }
        };
        Self { o, rows: o.formats.iter().map(row).collect(), last: None, is_told: false }
    }

    /// Shows a block, unless it is the same as the last. @param to: gets the lines. @param at: where it stands. @param block: it, with zeros behind its end. @param length: how many bytes of it are the input's.
    fn write(&mut self, to: &mut Vec<u8>, at: u64, block: &[u8], length: usize) {
        if !self.o.shows_all && length == self.o.block {
            match &mut self.last {
                Some(last) if last == block => {
                    if !self.is_told {
                        to.extend_from_slice(b"*\n");
                        self.is_told = true;
                    }
                    return;
                }
                Some(last) => last.copy_from_slice(block),
                None => self.last = Some(block.to_vec()),
            }
        }
        self.is_told = false;
        for (index, row) in self.rows.iter_mut().enumerate() {
            if index == 0 {
                self.o.address.write(to, at, None);
            } else {
                to.resize(to.len() + self.o.address.digits, b' ');
            }
            row.fill(block, self.o.is_big);
            let shown = row.ends.get((row.ends.len() - (self.o.block - length) / row.format.size).wrapping_sub(1)).copied().unwrap_or(0);
            to.extend_from_slice(&row.line[..shown]);
            if row.format.has_text {
                to.resize(to.len() + row.line.len() - shown, b' ');
                to.extend_from_slice(b"  >");
                to.extend(block[..length].iter().map(|byte| if matches!(byte, b' '..=b'~') { *byte } else { b'.' }));
                to.push(b'<');
            }
            to.push(b'\n');
        }
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// The three octal digits of nine bits.
const TRIPLES: [[u8; 3]; 512] = {
    let mut all = [[0; 3]; 512];
    let mut n = 0;
    while n < all.len() {
        all[n] = [b'0' + (n >> 6) as u8, b'0' + (n >> 3 & 7) as u8, b'0' + (n & 7) as u8];
        n += 1;
    }
    all
};

/// Each byte as `-c` shows it.
const CHARS: [[u8; 3]; 256] = {
    let mut all = [[b' '; 3]; 256];
    let mut n = 0;
    while n < all.len() {
        all[n] = match n as u8 {
            0 => *b" \\0",
            7 => *b" \\a",
            8 => *b" \\b",
            9 => *b" \\t",
            10 => *b" \\n",
            11 => *b" \\v",
            12 => *b" \\f",
            13 => *b" \\r",
            c @ b' '..=b'~' => [b' ', b' ', c],
            _ => TRIPLES[n],
        };
        n += 1;
    }
    all
};

/// The names of the characters that have no form, and of the blank.
const NAMES: &[u8; 33 * 3] = b"nulsohstxetxeotenqackbel bs ht nl vt ff cr so sidledc1dc2dc3dc4naksynetbcan emsubesc fs gs rs us sp";

/// Each byte as `-a` shows it.
const NAMED: [[u8; 3]; 256] = {
    let mut all = [[b' '; 3]; 256];
    let mut n = 0;
    while n < all.len() {
        let low = n & 0x7f;
        all[n] = match low {
            0..=32 => [NAMES[low * 3], NAMES[low * 3 + 1], NAMES[low * 3 + 2]],
            127 => *b"del",
            _ => [b' ', b' ', low as u8],
        };
        n += 1;
    }
    all
};

impl Row {
    /// Writes the fields of a block into the line. @param block: it. @param is_big: whether the first byte of a number is its highest.
    fn fill(&mut self, block: &[u8], is_big: bool) {
        let width = self.format.width;
        match self.format.kind {
            Kind::Char => self.fill_cells(block, &CHARS),
            Kind::Named => self.fill_cells(block, &NAMED),
            Kind::Octal => self.fill_numbers(block, is_big, octal),
            Kind::Hex => self.fill_numbers(block, is_big, hex),
            Kind::Unsigned => self.fill_numbers(block, is_big, |to, number| decimal(to, number, false)),
            Kind::Signed => {
                let unused = 64 - 8 * self.format.size as u32;
                self.fill_numbers(block, is_big, |to, number| {
                    let number = (number << unused).cast_signed() >> unused;
                    decimal(to, number.unsigned_abs(), number < 0);
                });
            }
            Kind::Float | Kind::Brain => {
                for (end, bytes) in self.ends.iter().zip(block.chunks_exact(self.format.size)) {
                    let mut own = [0; 16];
                    let own = &mut own[..bytes.len()];
                    own.copy_from_slice(bytes);
                    if is_big {
                        own.reverse();
                    }
                    let text = float(own, self.format.kind == Kind::Brain);
                    let field = &mut self.line[end - width..*end];
                    let (blanks, digits) = field.split_at_mut(width - text.len());
                    blanks.fill(b' ');
                    digits.copy_from_slice(text.as_bytes());
                }
            }
        }
    }

    /// @param block: the bytes. @param cells: how each is shown.
    fn fill_cells(&mut self, block: &[u8], cells: &[[u8; 3]; 256]) {
        for (end, byte) in self.ends.iter().zip(block) {
            self.line[end - 3..*end].copy_from_slice(&cells[usize::from(*byte)]);
        }
    }

    /// @param block: the bytes. @param is_big: whether the first byte of a number is its highest. @param put: writes a number into its field.
    fn fill_numbers(&mut self, block: &[u8], is_big: bool, put: impl Fn(&mut [u8], u64)) {
        match self.format.size {
            1 => self.fill_sized::<1>(block, is_big, put),
            2 => self.fill_sized::<2>(block, is_big, put),
            4 => self.fill_sized::<4>(block, is_big, put),
            _ => self.fill_sized::<8>(block, is_big, put),
        }
    }

    /// [`Self::fill_numbers`] for one size. @param block: the bytes. @param is_big: whether the first byte of a number is its highest. @param put: writes a number into its field.
    fn fill_sized<const SIZE: usize>(&mut self, block: &[u8], is_big: bool, put: impl Fn(&mut [u8], u64)) {
        let width = self.format.width;
        for (end, bytes) in self.ends.iter().zip(block.as_chunks::<SIZE>().0) {
            let mut wide = [0; 8];
            wide[..SIZE].copy_from_slice(bytes);
            if is_big {
                wide[..SIZE].reverse();
            }
            put(&mut self.line[end - width..*end], u64::from_le_bytes(wide));
        }
    }
}

/// @param to: gets as many octal digits as it has room for. @param number: whose.
fn octal(to: &mut [u8], mut number: u64) {
    let (rest, triples) = to.as_rchunks_mut::<3>();
    for triple in triples.iter_mut().rev() {
        *triple = TRIPLES[(number & 0o777) as usize];
        number >>= 9;
    }
    for digit in rest.iter_mut().rev() {
        *digit = b'0' + (number & 7) as u8;
        number >>= 3;
    }
}

/// @param to: gets as many hexadecimal digits as it has room for. @param number: whose.
fn hex(to: &mut [u8], mut number: u64) {
    for digit in to.iter_mut().rev() {
        *digit = HEX[(number & 15) as usize];
        number >>= 4;
    }
}

/// @param to: gets the decimal digits at its end, and blanks before them. @param number: whose. @param is_negative: whether a `-` stands before them.
fn decimal(to: &mut [u8], mut number: u64, is_negative: bool) {
    let mut at = to.len();
    loop {
        at -= 1;
        to[at] = b'0' + (number % 10) as u8;
        number /= 10;
        if number == 0 {
            break;
        }
    }
    if is_negative {
        at -= 1;
        to[at] = b'-';
    }
    to[..at].fill(b' ');
}

/// A number with a fraction, with as many digits as tell it from its neighbours. @param bytes: it, the lowest first. @param is_brain: whether its two bytes are the upper half of a `binary32`.
fn float(bytes: &[u8], is_brain: bool) -> String {
    // @param digits: how many.
    let with = |digits: usize| cfmt::Spec { precision: Some(digits), ..cfmt::Spec::default() };
    if let Ok(bytes) = <[u8; 16]>::try_from(bytes) {
        let number = extended(&bytes);
        if !number.is_finite() {
            let is_negative = bytes[9] & 0x80 != 0;
            return format!("{}{}", if is_negative { "-" } else { "" }, if number.is_nan() { "nan" } else { "inf" });
        }
        let is_tiny = u16::from_le_bytes([bytes[8], bytes[9]]) & 0x7fff == 0;
        return shortest(if is_tiny { 1 } else { 18 }, 21, |digits| {
            let text = ldouble::format(&with(digits), number, 'g');
            let is_same = ldouble::nearest(&text).and_then(|read| read.compare(number)) == Some(std::cmp::Ordering::Equal);
            (text, is_same)
        });
    }
    if let Ok(bytes) = <[u8; 8]>::try_from(bytes) {
        let number = f64::from_le_bytes(bytes);
        let first = if number.abs() < f64::MIN_POSITIVE { 1 } else { 15 };
        return shortest(first.max(needed(&format!("{number:e}"))), 17, |digits| {
            let text = with(digits).float(number, 'g');
            let is_same = text.parse() == Ok(number);
            (text, is_same)
        });
    }
    let number = match *bytes {
        [low, high] if is_brain => f32::from_le_bytes([0, 0, low, high]),
        [low, high] => half(u16::from_le_bytes([low, high])),
        _ => f32::from_le_bytes(bytes.try_into().unwrap_or_default()),
    };
    let first = if number.abs() < f32::MIN_POSITIVE { 1 } else { 6 };
    shortest(first.max(needed(&format!("{number:e}"))), 9, |digits| {
        let text = with(digits).float(f64::from(number), 'g');
        let is_same = text.parse() == Ok(number);
        (text, is_same)
    })
}

/// How many digits a number has. @param text: it, as `1.25e-7`.
fn needed(text: &str) -> usize {
    text.bytes().take_while(|byte| *byte != b'e').filter(u8::is_ascii_digit).count()
}

/// The first text that is read as the same number again. @param first: how many digits are tried first. @param most: and last. @param text_of: the text with so many digits, and whether it is the same number.
fn shortest(first: usize, most: usize, text_of: impl Fn(usize) -> (String, bool)) -> String {
    let mut digits = first.clamp(1, most);
    loop {
        let (text, is_same) = text_of(digits);
        if is_same || digits == most {
            return text;
        }
        digits += 1;
    }
}

/// The number that an IEEE `binary16` holds. @param bits: it.
fn half(bits: u16) -> f32 {
    let (exponent, fraction) = (i32::from(bits >> 10 & 31), f32::from(bits & 0x3ff));
    let size = match exponent {
        0 => fraction * 2_f32.powi(-24),
        31 if fraction == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (fraction + 1024.0) * 2_f32.powi(exponent - 25),
    };
    f32::from_bits(size.to_bits() | u32::from(bits >> 15) << 31)
}

/// The number that the 80 bits of an x86 register hold; one that no register makes is none. @param bytes: they, and six that say nothing.
fn extended(bytes: &[u8; 16]) -> LongDouble {
    let m = bytes[..8].iter().rfold(0, |all, byte| all << 8 | u64::from(*byte));
    let top = u16::from_le_bytes([bytes[8], bytes[9]]);
    let negative = top >> 15 == 1;
    let exponent = i64::from(top & 0x7fff);
    match (exponent, m) {
        (0, 0) => LongDouble::Zero { negative },
        (0x7fff, 0x8000_0000_0000_0000) => LongDouble::Inf { negative },
        (0x7fff, _) => LongDouble::Nan,
        (1.., _) if m >> 63 == 0 => LongDouble::Nan,
        _ => {
            let shift = m.leading_zeros();
            LongDouble::Finite { negative, m: m << shift, e: exponent.max(1) - 16383 - 63 - i64::from(shift) }
        }
    }
}

const USAGE: &str = "Usage: od [OPTION]... [FILE]...
  or:  od [-abcdfilosx]... [FILE] [[+]OFFSET[.][b]]
  or:  od --traditional [OPTION]... [FILE] [[+]OFFSET[.][b] [+][LABEL][.][b]]
Show the bytes of the files, one behind the other, as octal numbers or in the
ways named. With no FILE, or when FILE is -, read standard input.

  -A, --address-radix=RADIX  how offsets are shown: d (decimal), o (octal),
                               x (hexadecimal) or n (not at all)
      --endian={big|little}  which byte of a number comes first
  -j, --skip-bytes=BYTES     pass over the first BYTES
  -N, --read-bytes=BYTES     show at most BYTES
  -S BYTES, --strings[=BYTES]
                             show only runs of at least BYTES characters (3)
                               that a NUL ends
  -t, --format=TYPE          how the bytes are shown
  -v, --output-duplicates    show lines that are the same as the one before
                               them too, not as *
  -w[BYTES], --width[=BYTES] show BYTES on a line (16; 32 with -w alone)
      --traditional          take the operands of the third form
      --help                 display this help and exit
      --version              output version information and exit

TYPE is one or more of these, each on a line of its own:
  a          characters by their names, without the top bit
  c          characters, or their escapes
  d[SIZE]    signed decimal numbers of SIZE bytes
  f[SIZE]    numbers with a fraction
  o[SIZE]    octal numbers
  u[SIZE]    unsigned decimal numbers
  x[SIZE]    hexadecimal numbers
SIZE is 1, 2, 4 or 8, or C, S, I or L; for f it is 2, 4, 8 or 16, or B (the
upper half of an F), H, F, D or L (the 80 bits of x86). A z behind a type adds
the characters at the end of the line.

Short forms: -a = -t a, -b = -t o1, -c = -t c, -d = -t u2, -f = -t fF,
-i = -t dI, -l = -t dL, -o = -t o2, -s = -t d2, -x = -t x2.

BYTES may be hexadecimal behind 0x and may have a unit: b (512), KB (1000),
K (1024), MB, M and so on up to Q.
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_have_a_size_and_may_follow_one_another() {
        // @param text: the types.
        let kinds = |text: &str| Format::all(text).map(|all| all.iter().map(|f| (f.kind, f.size, f.has_text)).collect::<Vec<_>>());
        assert_eq!(kinds("x1zd"), Ok(vec![(Kind::Hex, 1, true), (Kind::Signed, 4, false)]));
        assert_eq!(kinds("fBfHfL"), Ok(vec![(Kind::Brain, 2, false), (Kind::Float, 2, false), (Kind::Float, 16, false)]));
        assert_eq!(kinds("oSac"), Ok(vec![(Kind::Octal, 2, false), (Kind::Named, 1, false), (Kind::Char, 1, false)]));
        assert_eq!(kinds("x3"), Err("invalid type string 'x3';\nthis system doesn't provide a 3-byte integral type".to_owned()));
        assert_eq!(kinds("d99999999999"), Err("invalid type string 'd99999999999'".to_owned()));
        assert_eq!(kinds("q"), Err("invalid character 'q' in type string 'q'".to_owned()));
    }

    #[test]
    fn old_offsets_have_three_bases_and_two_units() {
        for (text, want) in [
            ("+10", Some(8)),
            ("10.", Some(10)),
            ("10.b", Some(5120)),
            ("0x1b", Some(27)),
            ("2b", Some(1024)),
            ("2B", Some(2048)),
            ("8", None),
            ("18", None),
            ("1bB", None),
            ("0x", None),
            ("1.5", None),
            ("a", None),
            ("+", None),
        ] {
            assert_eq!(old_offset(text), Ok(want), "{text}");
        }
        assert!(old_offset("7777777777777777777777").is_err());
    }

    #[test]
    fn numbers_with_a_fraction_have_the_digits_they_need() {
        for (number, want) in [(1.0_f32, "1"), (0.1, "0.1"), (1e-45, "1e-45"), (16_777_216.0, "16777216"), (123_456.7, "123456.7")] {
            assert_eq!(float(&number.to_le_bytes(), false), want);
        }
        for (number, want) in [(0.1_f64 + 0.2, "0.30000000000000004"), (1e300, "1e+300"), (5e-324, "5e-324"), (-0.0, "-0")] {
            assert_eq!(float(&number.to_le_bytes(), false), want);
        }
        for (bits, want) in
            [(0x3c00_u16, "1"), (0x7bff, "65504"), (1, "5.9604645e-08"), (0xfc00, "-inf"), (0x7e00, "nan"), (0x3555, "0.33325195")]
        {
            assert_eq!(float(&bits.to_le_bytes(), false), want);
        }
        assert_eq!(float(&0x3f80_u16.to_le_bytes(), true), "1");
    }

    #[test]
    fn the_80_bits_of_x86_are_read() {
        for (m, top, want) in [
            (1 << 63, 0x3fff_u16, "1"),
            (0xc90f_daa2_2168_c235, 0xc000, "-3.1415926535897932385"),
            (1, 0, "4e-4951"),
            (u64::MAX, 0x7ffe, "1.189731495357231765e+4932"),
            (1 << 63, 0xffff, "-inf"),
            (1 << 62, 0x3fff, "nan"),
            (0, 0x8000, "-0"),
        ] {
            let mut bytes = [0; 16];
            bytes[..8].copy_from_slice(&u64::to_le_bytes(m));
            bytes[8..10].copy_from_slice(&top.to_le_bytes());
            assert_eq!(float(&bytes, false), want);
        }
    }
}
