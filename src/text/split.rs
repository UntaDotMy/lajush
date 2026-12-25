//! In-process `split`.

use std::fs::{File, OpenOptions};
use std::io::{self, Cursor, PipeWriter, Read, Seek, SeekFrom, Write};

use memchr::{memchr, memchr_iter, memrchr};

use crate::ahead::parts::{Parts, while_read};
use crate::builtin_io::{About, Failure, gnu_quote, maybe_quote, os_error_text, quote, read_some};
use crate::count::{Wrong, decimal};
use crate::getopt::{Item, Spec, scan_with_origins};
use crate::input::Source;
use crate::line_search::lines_until;
use crate::popen::Running;
use crate::text::{Stop, open, status_of};
use crate::tool::{Io, broken_pipe, tool};

tool!(Split, "split", "write a file in pieces", run);

const SPEC: Spec = Spec {
    flags: "deux0123456789",
    valued: "a:b:C:l:n:t",
    long: &[
        ("suffix-length", true),
        ("additional-suffix", true),
        ("bytes", true),
        ("line-bytes", true),
        ("lines", true),
        ("number", true),
        ("numeric-suffixes", false),
        ("hex-suffixes", false),
        ("elide-empty-files", false),
        ("unbuffered", false),
        ("separator", true),
        ("filter", true),
        ("verbose", false),
        ("-io-blksize", true),
        ("help", false),
        ("version", false),
    ],
    optional: &["numeric-suffixes", "hex-suffixes"],
};

/// How much is read at once.
const ROOM: usize = 1 << 17;

/// How many pieces are open at once at most, and how much is held for all that are written in turn.
const MOST: (usize, usize) = (200, 16 << 20);

/// How the input is cut.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    /// So many lines each.
    Lines(u64),
    /// So many bytes each.
    Bytes(u64),
    /// Whole lines, as many as so many bytes hold.
    LineBytes(u64),
    /// Into so many pieces, or only one of them for standard output.
    Pieces(Cut, u64, Option<u64>),
}

/// How an input is cut into a number of pieces.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cut {
    Bytes,
    Lines,
    /// The lines in turn.
    Turns,
}

/// What was asked for.
struct Options {
    way: Way,
    end: u8,
    skips_empty: bool,
    is_prompt: bool,
    is_verbose: bool,
    filter: Option<String>,
}

/// The names of the pieces.
struct Names {
    /// What stands before the counting letters; one that has reached its last letter joins it where names may grow.
    prefix: String,
    letters: &'static [u8],
    /// The next name's letters; none once all are used.
    digits: Option<Vec<usize>>,
    grows: bool,
    end: String,
}

impl Names {
    /// The next name.
    fn next(&mut self) -> Result<String, String> {
        let digits = self.digits.as_mut().ok_or("output file suffixes exhausted")?;
        let mut name = self.prefix.clone();
        name.extend(digits.iter().map(|digit| char::from(self.letters[*digit])));
        name.push_str(&self.end);
        let last = self.letters.len() - 1;
        match digits.iter().rposition(|digit| *digit < last) {
            Some(at) => {
                digits[at] += 1;
                digits[at + 1..].fill(0);
                if self.grows && at == 0 && digits[0] == last {
                    self.prefix.push(char::from(self.letters[last]));
                    *digits = vec![0; digits.len() + 1];
                }
            }
            None => self.digits = None,
        }
        Ok(name)
    }
}

/// Says that more than one way to cut was given, with the pointer to the help.
const TWO_WAYS: &str = "cannot split in more than one way";

/// A wrong command line: what is wrong, and whether the help is pointed to.
type Misuse = (String, bool);

/// Runs `split`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let mut asked = Asked::default();
    for item in scan_with_origins(args, &SPEC) {
        let taken = match item {
            Ok((_, Item::Long("help", _))) => return io.say(USAGE),
            Ok((_, Item::Long("version", _))) => return io.say(&format!("split (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Ok((origin, item)) => asked.take(origin, item),
            Err(message) => Err((message, true)),
        };
        if let Err(wrong) = taken {
            return refused(io, wrong);
        }
    }
    let (o, names, input) = match asked.finished() {
        Ok(all) => all,
        Err(wrong) => return refused(io, wrong),
    };
    let result = cut(io, &o, names, &input);
    status_of(io, "split", result)
}

/// Says what is wrong with a command line. @param io: the command's streams. @param message: it. @param points_to_help: whether the help is named as well. @returns the status.
fn refused(io: &mut Io, (message, points_to_help): Misuse) -> u8 {
    if points_to_help {
        return io.misused("split", &message);
    }
    io.complain("split", &message);
    1
}

/// The options as they are read.
#[derive(Default)]
struct Asked {
    way: Option<Way>,
    /// The number that digits as options make, and the argument they stood in.
    digits: Option<(u64, usize)>,
    width: u64,
    letters: Option<&'static [u8]>,
    from: Option<String>,
    end: String,
    separator: Option<u8>,
    skips_empty: bool,
    is_prompt: bool,
    is_verbose: bool,
    filter: Option<String>,
    operands: Vec<String>,
}

impl Asked {
    /// Takes one item of the command line. @param origin: the argument it started in. @param item: it.
    fn take(&mut self, origin: usize, item: Item) -> Result<(), Misuse> {
        match item {
            Item::Operand(name) => self.operands.push(name),
            Item::Short('a', Some(text)) | Item::Long("suffix-length", Some(text)) => {
                self.width = suffix_length(&text)?;
            }
            Item::Long("additional-suffix", Some(text)) => {
                if text.contains(std::path::is_separator) {
                    return Err((format!("invalid suffix {}, contains directory separator", gnu_quote(&text)), true));
                }
                self.end = text;
            }
            Item::Short('b', Some(text)) | Item::Long("bytes", Some(text)) => {
                self.cut_by(|| Ok(Way::Bytes(count(&text, SIZES, "number of bytes")?)))?;
            }
            Item::Short('C', Some(text)) | Item::Long("line-bytes", Some(text)) => {
                self.cut_by(|| Ok(Way::LineBytes(count(&text, SIZES, "number of lines")?)))?;
            }
            Item::Short('l', Some(text)) | Item::Long("lines", Some(text)) => {
                self.cut_by(|| Ok(Way::Lines(count(&text, "", "number of lines")?)))?;
            }
            Item::Short('n', Some(text)) | Item::Long("number", Some(text)) => self.cut_by(|| pieces(&text))?,
            Item::Short('t', Some(text)) | Item::Long("separator", Some(text)) => self.separate_by(&text)?,
            Item::Short(digit @ '0'..='9', _) => {
                if self.way.is_some() {
                    return Err((TWO_WAYS.into(), true));
                }
                let before = self.digits.filter(|(_, at)| *at == origin).map_or(0, |(number, _)| number);
                let digit = u64::from(digit) - u64::from('0');
                self.digits = Some((before.checked_mul(10).and_then(|tens| tens.checked_add(digit)).unwrap_or(u64::MAX), origin));
            }
            Item::Short('d', _) => self.letters = Some(b"0123456789"),
            Item::Short('x', _) => self.letters = Some(b"0123456789abcdef"),
            Item::Long(option @ ("numeric-suffixes" | "hex-suffixes"), from) => self.count_from(option == "hex-suffixes", from)?,
            Item::Short('e', _) | Item::Long("elide-empty-files", _) => self.skips_empty = true,
            Item::Short('u', _) | Item::Long("unbuffered", _) => self.is_prompt = true,
            Item::Long("filter", text) => self.filter = text,
            Item::Long("verbose", _) => self.is_verbose = true,
            Item::Short(..) | Item::Long(..) => {}
        }
        Ok(())
    }

    /// Notes how to cut, unless that was said before. @param way: finds it.
    fn cut_by(&mut self, way: impl FnOnce() -> Result<Way, Misuse>) -> Result<(), Misuse> {
        if self.way.is_some() || self.digits.is_some() {
            return Err((TWO_WAYS.into(), true));
        }
        self.way = Some(way()?);
        Ok(())
    }

    /// Notes what ends a line. @param text: it, as it was given.
    fn separate_by(&mut self, text: &str) -> Result<(), Misuse> {
        let end = match *brush_core::rawbytes::encode(text) {
            [] => return Err(("empty record separator".into(), false)),
            [byte] => byte,
            [b'\\', b'0'] => 0,
            _ => return Err((format!("multi-character separator {}", gnu_quote(text)), false)),
        };
        if self.separator.is_some_and(|before| before != end) {
            return Err(("multiple separator characters specified".into(), false));
        }
        self.separator = Some(end);
        Ok(())
    }

    /// Notes that names are counted with digits. @param is_hex: whether with sixteen. @param from: the first of them, if given.
    fn count_from(&mut self, is_hex: bool, from: Option<String>) -> Result<(), Misuse> {
        let (letters, kind): (&[u8], _) = if is_hex { (b"0123456789abcdef", "hexadecimal") } else { (b"0123456789", "numerical") };
        self.letters = Some(letters);
        let Some(from) = from else { return Ok(()) };
        if !from.bytes().all(|byte| letters.contains(&byte)) {
            return Err((format!("{}: invalid start value for {kind} suffix", gnu_quote(&from)), true));
        }
        let bare = from.trim_start_matches('0');
        self.from = Some(if bare.is_empty() && !from.is_empty() { "0".into() } else { bare.to_owned() });
        Ok(())
    }

    /// What the whole command line asks for: how to cut, the names of the pieces, and the input.
    fn finished(self) -> Result<(Options, Names, String), Misuse> {
        let way = self.way.unwrap_or_else(|| Way::Lines(self.digits.map_or(1000, |(number, _)| number)));
        if matches!(way, Way::Pieces(.., Some(_))) && self.filter.is_some() {
            return Err(("--filter does not process a chunk extracted to standard output".into(), true));
        }
        if way == Way::Lines(0) {
            return Err((format!("invalid number of lines: {}", gnu_quote("0")), true));
        }
        let letters = self.letters.unwrap_or(b"abcdefghijklmnopqrstuvwxyz");
        let (mut grows, mut needed) = (self.from.is_none() && self.width == 0, 0);
        if let Way::Pieces(_, count, _) = way {
            let first = self.from.as_deref().and_then(|from| from.parse().ok()).filter(|first| *first < count).unwrap_or(0);
            needed = (count - 1).saturating_add(first).checked_ilog(letters.len() as u64).map_or(1, |log| u64::from(log) + 1);
            grows = false;
        }
        if self.width > 0 && self.width < needed {
            return Err((format!("the suffix length needs to be at least {needed}"), false));
        }
        let width = if self.width > 0 { self.width } else { needed.max(2) };
        let mut operands = self.operands.into_iter();
        let input = operands.next().unwrap_or_else(|| "-".to_owned());
        let prefix = operands.next().unwrap_or_else(|| "x".to_owned());
        if let Some(more) = operands.next() {
            return Err((format!("extra operand {}", gnu_quote(&more)), true));
        }
        let from = self.from.unwrap_or_default();
        if from.len() as u64 > width {
            return Err(("numerical suffix start value is too large for the suffix length".into(), true));
        }
        let width = usize::try_from(width).ok().filter(|width| *width < 1 << 20).ok_or_else(|| (os_error_text(&too_long()), false))?;
        let mut digits = vec![0; width - from.len()];
        digits.extend(from.bytes().filter_map(|byte| letters.iter().position(|letter| *letter == byte)));
        let names = Names { prefix, letters, digits: Some(digits), grows, end: self.end };
        let o = Options {
            way,
            end: self.separator.unwrap_or(b'\n'),
            skips_empty: self.skips_empty,
            is_prompt: self.is_prompt,
            is_verbose: self.is_verbose,
            filter: self.filter,
        };
        Ok((o, names, input))
    }
}

/// The error of a name that no file can have.
fn too_long() -> io::Error {
    io::ErrorKind::InvalidFilename.into()
}

/// The units of a size.
const SIZES: &str = "bEGKkMmPQRTYZ";

/// A count of at least one; too large a one is the largest. @param text: it. @param units: its units. @param what: what it counts, for the message.
fn count(text: &str, units: &str, what: &str) -> Result<u64, Misuse> {
    match decimal(text, units) {
        Ok(count @ 1..) => Ok(u64::try_from(count).unwrap_or(u64::MAX)),
        Err(Wrong::Size) if !text.trim_ascii_start().starts_with('-') => Ok(u64::MAX),
        _ => Err((format!("invalid {what}: {}", gnu_quote(text)), false)),
    }
}

/// How long the counted part of a name is. @param text: it; nothing given is 0.
fn suffix_length(text: &str) -> Result<u64, Misuse> {
    // @param more: the reason, if there is one to name.
    let told = |more: &str| Err((format!("invalid suffix length: {}{more}", gnu_quote(text)), false));
    match decimal(text, "") {
        Ok(width @ 0..) if width <= i128::from(i64::MAX) => Ok(width as u64),
        Ok(_) | Err(Wrong::Size) => told(": Value too large for defined data type"),
        Err(_) => told(""),
    }
}

/// A number of pieces: `N`, `K/N`, and either after `l/` or `r/`. @param text: it.
fn pieces(text: &str) -> Result<Way, Misuse> {
    let (cut, rest) = match (text.strip_prefix("l/"), text.strip_prefix("r/")) {
        (Some(rest), _) => (Cut::Lines, rest),
        (_, Some(rest)) => (Cut::Turns, rest),
        _ => (Cut::Bytes, text),
    };
    let Some((which, all)) = rest.split_once('/').filter(|(which, _)| decimal(which, "").is_ok()) else {
        return Ok(Way::Pieces(cut, count(rest, "", "number of chunks")?, None));
    };
    let all = count(all, "", "number of chunks")?;
    match decimal(which, "").map(u64::try_from) {
        Ok(Ok(number)) if (1..=all).contains(&number) => Ok(Way::Pieces(cut, all, Some(number))),
        _ => Err((format!("invalid chunk number: {}", gnu_quote(which)), false)),
    }
}

/// Something that is read from any place in it.
trait Seekable: Read + Seek {}
impl<T: Read + Seek> Seekable for T {}

/// Cuts the input. @param io: the command's streams. @param o: how. @param names: of the pieces. @param input: its name. @returns the status.
fn cut(io: &mut Io, o: &Options, names: Names, input: &str) -> Result<u8, Stop> {
    let id = if input == "-" { io.stdin_file().and_then(|file| same_file::Handle::from_file(file).ok()) } else { None };
    let from = if input == "-" { Ok(open(io, input)) } else { (io.followed)(input).metadata().map(|_| open(io, input)) };
    let mut from = match from.and_then(|from| from) {
        Ok(from) => from,
        Err(e) => {
            io.complain("split", &format!("cannot open {} for reading: {}", quote(input), os_error_text(&e)));
            return Err(Stop::Said(1));
        }
    };
    let id = id.or_else(|| same_file::Handle::from_path((io.followed)(input)).ok().filter(|_| input != "-"));
    let mut to = Pieces { io, o, names, id, now: None };
    match o.way {
        Way::Lines(_) | Way::Bytes(_) | Way::LineBytes(_) => {
            let is_named = input != "-" && to.io.device(input).is_none();
            let source = if is_named { Source::open(&(to.io.followed)(input)).ok() } else { None };
            // @param to: where the pieces go. @param from: the input.
            let go = |to: &mut Pieces<'_, '_>, from: &mut Input<'_>| match o.way {
                Way::Lines(count) => by_lines(to, from, count),
                Way::Bytes(size) => by_bytes(to, from, size),
                Way::LineBytes(size) => by_line_bytes(to, from, size),
                Way::Pieces(..) => Ok(()),
            };
            let done = source
                .and_then(|source| while_read(source, |parts| go(&mut to, &mut Input { name: input, from: From::Parts(parts) })).ok());
            match done {
                Some(done) => done?,
                None => go(&mut to, &mut Input { name: input, from: From::Reader(&mut *from, vec![0; ROOM]) })?,
            }
        }
        Way::Pieces(Cut::Turns, count, only) => in_turns(&mut to, input, &mut *from, count, only)?,
        Way::Pieces(cut, count, only) => {
            let (mut all, size) = to.sized(input, from)?;
            match (cut, only) {
                (Cut::Lines, _) => into_lines(&mut to, input, &mut *all, size, count, only)?,
                (_, Some(only)) => one_of(&mut to, input, &mut *all, size, count, only)?,
                (_, None) => into_pieces(&mut to, input, &mut *all, size, count)?,
            }
        }
    }
    to.close()?;
    Ok(0)
}

/// What is cut into pieces as it comes.
struct Input<'a> {
    name: &'a str,
    from: From<'a>,
}

/// Where that comes from.
enum From<'a> {
    Reader(&'a mut dyn Read, Vec<u8>),
    /// Another thread, which reads it.
    Parts(&'a mut Parts),
}

impl Input<'_> {
    /// The next of it; nothing at its end. @param to: is told what is wrong with it.
    fn next(&mut self, to: &mut Pieces<'_, '_>) -> Result<&[u8], Stop> {
        let read = match &mut self.from {
            From::Reader(from, room) => {
                let got = to.read(self.name, *from, room)?;
                return Ok(&room[..got]);
            }
            From::Parts(parts) => parts.next(),
        };
        read.or_else(|e| to.fail_at(self.name, &e))
    }
}

/// What a piece is written to.
enum Sink {
    File(File),
    /// A command's input, until it is no longer read.
    Command(Option<PipeWriter>, Running),
}

/// A piece that is written.
struct Piece {
    name: String,
    to: Sink,
}

/// Where the pieces go.
struct Pieces<'a, 'b> {
    io: &'a mut Io<'b>,
    o: &'a Options,
    names: Names,
    /// Which file the input is.
    id: Option<same_file::Handle>,
    now: Option<Piece>,
}

impl Pieces<'_, '_> {
    /// Ends the command with a message. @param message: it.
    fn fail<T>(&mut self, message: &str) -> Result<T, Stop> {
        self.io.complain("split", message);
        Err(Stop::Said(1))
    }

    /// Ends the command for what happened to a file. @param name: the file. @param e: the error.
    fn fail_at<T>(&mut self, name: &str, e: &io::Error) -> Result<T, Stop> {
        self.fail(&format!("{}: {}", maybe_quote(name), os_error_text(e)))
    }

    /// The next of the input. @param input: its name. @param from: it. @param room: gets the bytes. @returns how many.
    fn read(&mut self, input: &str, from: &mut dyn Read, room: &mut [u8]) -> Result<usize, Stop> {
        match read_some(from, room) {
            Ok(got) => Ok(got),
            Err(Failure::Read(e) | Failure::Write(e)) => self.fail_at(input, &e),
        }
    }

    /// The name of the next piece.
    fn name(&mut self) -> Result<String, Stop> {
        match self.names.next() {
            Ok(name) => Ok(name),
            Err(message) => self.fail(&message),
        }
    }

    /// Opens a piece, or starts its command. @param name: the piece.
    fn piece(&mut self, name: String) -> Result<Piece, Stop> {
        if let Some(command) = &self.o.filter {
            if self.o.is_verbose {
                writeln!(self.io.out, "executing with FILE={}", maybe_quote(&name))?;
                self.io.out.flush()?;
            }
            return match (self.io.write_to)(command, &[("FILE", &name)]) {
                Ok((pipe, running)) => Ok(Piece { name, to: Sink::Command(Some(pipe), running) }),
                Err(message) => self.fail(&message),
            };
        }
        if self.o.is_verbose {
            writeln!(self.io.out, "creating file {}", quote(&name))?;
        }
        match self.file(&name) {
            Ok(Some(file)) => Ok(Piece { name, to: Sink::File(file) }),
            Ok(None) => self.fail(&format!("{} would overwrite input; aborting", quote(&name))),
            Err(e) => self.fail_at(&name, &e),
        }
    }

    /// Makes a file, or empties the one that is there. @param name: the file. @returns none if it is the input.
    fn file(&self, name: &str) -> io::Result<Option<File>> {
        let path = self.io.followed(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            made => return made.about_file(&path).map(Some),
        }
        let file = OpenOptions::new().write(true).create(true).truncate(false).open(&path).about_file(&path)?;
        if let Some(id) = &self.id
            && same_file::Handle::from_file(file.try_clone()?)? == *id
        {
            return Ok(None);
        }
        let meta = file.metadata()?;
        if meta.is_file() && meta.len() > 0 {
            file.set_len(0)?;
        }
        Ok(Some(file))
    }

    /// Starts the next piece. @returns whether there is one: an empty one may not be wanted. @param is_empty: whether nothing will be in it.
    fn next(&mut self, is_empty: bool) -> Result<bool, Stop> {
        if is_empty && self.o.skips_empty {
            return Ok(false);
        }
        self.close()?;
        let name = self.name()?;
        self.now = Some(self.piece(name)?);
        Ok(true)
    }

    /// Writes to the piece that was started. @param bytes: what. @returns whether it still takes any.
    fn write(&mut self, bytes: &[u8]) -> Result<bool, Stop> {
        let Some(mut piece) = self.now.take() else { return Ok(false) };
        let taken = self.write_to(&mut piece, bytes);
        self.now = Some(piece);
        taken
    }

    /// Writes to a piece. @param piece: it. @param bytes: what. @returns whether it still takes any.
    fn write_to(&mut self, piece: &mut Piece, bytes: &[u8]) -> Result<bool, Stop> {
        let written = match &mut piece.to {
            Sink::File(file) => file.write_all(bytes),
            Sink::Command(None, _) => return Ok(false),
            Sink::Command(Some(pipe), _) => pipe.write_all(bytes),
        };
        match (written, &mut piece.to) {
            (Ok(()), _) => Ok(true),
            (Err(e), Sink::Command(pipe, _)) if broken_pipe(&e) => {
                *pipe = None;
                Ok(false)
            }
            (Err(e), _) => self.fail_at(&piece.name, &e),
        }
    }

    /// Ends the piece that was started.
    fn close(&mut self) -> Result<(), Stop> {
        self.now.take().map_or(Ok(()), |piece| self.end(piece))
    }

    /// Ends a piece: a command's end is waited for, and its failure ends all. @param piece: it.
    fn end(&mut self, piece: Piece) -> Result<(), Stop> {
        let Sink::Command(pipe, running) = piece.to else { return Ok(()) };
        drop(pipe);
        match running.wait() {
            Ok(0) => Ok(()),
            Ok(status) => {
                let command = self.o.filter.as_deref().unwrap_or_default();
                self.io.complain("split", &format!("with FILE={}, exit {status} from command: {command}", piece.name));
                Err(Stop::Said(status))
            }
            Err(message) => self.fail(&message),
        }
    }

    /// The input as something whose size is known: what comes from a pipe is held, or kept in a file without a name where it is much. @param input: its name. @param from: it.
    fn sized<'f>(&mut self, input: &str, mut from: Box<dyn Read + 'f>) -> Result<(Box<dyn Seekable>, u64), Stop> {
        let file = if input == "-" { self.io.stdin_file() } else { File::open((self.io.followed)(input)).ok() };
        if let Some(mut file) = file
            && let Ok(meta) = file.metadata()
            && meta.is_file()
            && meta.len() > 0
            && let Ok(at) = file.stream_position()
        {
            return Ok((Box::new(file), meta.len().saturating_sub(at)));
        }
        let mut held = Vec::new();
        let kept = (&mut from).take(MOST.1 as u64).read_to_end(&mut held).and_then(|got| {
            if got < MOST.1 {
                return Ok(None);
            }
            let mut file = nameless(self.io)?;
            file.write_all(&held)?;
            io::copy(&mut from, &mut file)?;
            Ok(Some(file))
        });
        crate::stop::check();
        let mut all: Box<dyn Seekable> = match kept {
            Ok(None) => Box::new(Cursor::new(held)),
            Ok(Some(file)) => Box::new(file),
            Err(e) => return self.fail(&format!("{}: cannot determine file size: {}", maybe_quote(input), os_error_text(&e))),
        };
        match all.stream_position().and_then(|_| all.seek(SeekFrom::End(0))).and_then(|size| all.rewind().map(|()| size)) {
            Ok(size) => Ok((all, size)),
            Err(e) => self.fail_at(input, &e),
        }
    }
}

/// A file for what is too much to hold; it is gone once it is closed. @param io: the command's streams.
fn nameless(io: &Io) -> io::Result<File> {
    let folder = io.env("TMPDIR").filter(|name| !name.is_empty()).map_or_else(std::env::temp_dir, |name| io.followed(&name));
    let mut random = [0; 8];
    getrandom::fill(&mut random)?;
    let path = folder.join(format!("lajush-split-{:016x}", u64::from_ne_bytes(random)));
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE);
    let file = options.open(&path)?;
    #[cfg(unix)]
    crate::busy::remove_file(&path)?;
    Ok(file)
}

/// Where so many lines end, or those that there are. @param end: what ends each. @param text: them. @param most: how many. @returns the place behind the last of them, or all of the text, and how many end there.
fn up_to(end: u8, text: &[u8], most: u64) -> (usize, u64) {
    if end == b'\n' {
        return lines_until(text, most);
    }
    let mut count = 0;
    for at in memchr_iter(end, text) {
        count += 1;
        if count == most {
            return (at + 1, count);
        }
    }
    (text.len(), count)
}

/// Pieces of so many lines. @param to: where they go. @param from: the input. @param count: how many lines.
fn by_lines(to: &mut Pieces<'_, '_>, from: &mut Input<'_>, count: u64) -> Result<(), Stop> {
    let (mut left, mut starts) = (count, true);
    loop {
        let mut piece = from.next(to)?;
        if piece.is_empty() {
            return Ok(());
        }
        while !piece.is_empty() {
            let (size, ends) = up_to(to.o.end, piece, left);
            let (now, later) = piece.split_at(size);
            if starts {
                to.next(false)?;
            }
            to.write(now)?;
            starts = ends == left;
            left = if starts { count } else { left - ends };
            piece = later;
        }
    }
}

/// Pieces of so many bytes. @param to: where they go. @param from: the input. @param size: how many bytes.
fn by_bytes(to: &mut Pieces<'_, '_>, from: &mut Input<'_>, size: u64) -> Result<(), Stop> {
    let mut left = 0;
    loop {
        let mut piece = from.next(to)?;
        if piece.is_empty() {
            return Ok(());
        }
        while !piece.is_empty() {
            if left == 0 {
                to.next(false)?;
                left = size;
            }
            let (now, later) = piece.split_at(usize::try_from(left).unwrap_or(usize::MAX).min(piece.len()));
            to.write(now)?;
            left -= now.len() as u64;
            piece = later;
        }
    }
}

/// Pieces of whole lines that together have at most so many bytes; only a line that is longer is cut. @param to: where they go. @param from: the input. @param size: how many bytes.
fn by_line_bytes(to: &mut Pieces<'_, '_>, from: &mut Input<'_>, size: u64) -> Result<(), Stop> {
    let mut held = Vec::new();
    let (mut written, mut has_line) = (0, false);
    /// Writes to the piece that has so many bytes, which is started where it has none. @param to: where the pieces go. @param written: how many it has. @param bytes: what.
    fn add(to: &mut Pieces<'_, '_>, written: &mut u64, bytes: &[u8]) -> Result<(), Stop> {
        if bytes.is_empty() {
            return Ok(());
        }
        if *written == 0 {
            to.next(false)?;
        }
        *written += bytes.len() as u64;
        to.write(bytes).map(drop)
    }
    loop {
        let mut piece = from.next(to)?;
        if piece.is_empty() {
            return add(to, &mut written, &held);
        }
        while !piece.is_empty() {
            let left = size - written - held.len() as u64;
            let (now, later) = piece.split_at(usize::try_from(left).unwrap_or(usize::MAX).min(piece.len()));
            let end = memrchr(to.o.end, now).map_or(0, |at| at + 1);
            if end > 0 || !has_line {
                add(to, &mut written, &held)?;
                held.clear();
            }
            add(to, &mut written, &now[..end])?;
            has_line |= end > 0;
            if has_line {
                held.extend_from_slice(&now[end..]);
            } else {
                add(to, &mut written, now)?;
            }
            if now.len() as u64 == left {
                (written, has_line) = (0, false);
            }
            piece = later;
        }
    }
}

/// Where a piece ends in an input that is cut into equal ones, of which the first may have a byte more. @param size: the input's. @param count: how many pieces. @param number: the piece, from 1; 0 gives the start.
fn end_of(size: u64, count: u64, number: u64) -> u64 {
    number * (size / count) + number.min(size % count)
}

/// A number of equal pieces. @param to: where they go. @param input: the input's name. @param from: it. @param size: its size. @param count: how many.
fn into_pieces(to: &mut Pieces<'_, '_>, input: &str, from: &mut dyn Seekable, size: u64, count: u64) -> Result<(), Stop> {
    let mut room = vec![0; ROOM];
    let mut at = 0;
    for number in 1..=count {
        let end = end_of(size, count, number);
        let mut takes = to.next(at == end)?;
        if number > size && to.o.skips_empty {
            return Ok(());
        }
        while at < end {
            let most = usize::try_from(end - at).unwrap_or(ROOM).min(ROOM);
            let got = to.read(input, from, &mut room[..most])?;
            if got == 0 {
                break;
            }
            at += got as u64;
            takes = takes && to.write(&room[..got])?;
            if !takes && let Err(e) = from.seek(SeekFrom::Current(i64::try_from(end - at).unwrap_or(0))) {
                return to.fail_at(input, &e);
            }
            at = if takes { at } else { end };
        }
    }
    Ok(())
}

/// One of a number of equal pieces, for standard output. @param to: where it goes. @param input: the input's name. @param from: it. @param size: its size. @param count: how many. @param only: which.
fn one_of(to: &mut Pieces<'_, '_>, input: &str, from: &mut dyn Seekable, size: u64, count: u64, only: u64) -> Result<(), Stop> {
    let (start, end) = (end_of(size, count, only - 1), end_of(size, count, only));
    if let Err(e) = from.seek_relative(i64::try_from(start).unwrap_or(i64::MAX)) {
        return to.fail_at(input, &e);
    }
    let mut room = vec![0; ROOM];
    let mut from = from.take(end - start);
    loop {
        let got = to.read(input, &mut from, &mut room)?;
        if got == 0 {
            return Ok(());
        }
        to.io.out.write_all(&room[..got])?;
    }
}

/// A number of pieces of whole lines: a line belongs to the equal piece that it starts in. @param to: where they go. @param input: the input's name. @param from: it. @param size: its size. @param count: how many. @param only: the one for standard output, if only that is wanted.
fn into_lines(to: &mut Pieces<'_, '_>, input: &str, from: &mut dyn Seekable, size: u64, count: u64, only: Option<u64>) -> Result<(), Stop> {
    let mut room = vec![0; ROOM];
    let (mut number, mut at, mut starts) = (1, 0, true);
    if let Some(only) = only.filter(|only| *only > 1 && size > 0) {
        let start = end_of(size, count, only - 1).saturating_sub(1);
        if let Err(e) = from.seek_relative(i64::try_from(start).unwrap_or(i64::MAX)) {
            return to.fail_at(input, &e);
        }
        (number, at) = (only - 1, start);
    }
    while at < size {
        let most = usize::try_from(size - at).unwrap_or(ROOM).min(ROOM);
        let got = to.read(input, from, &mut room[..most])?;
        if got == 0 {
            break;
        }
        let mut piece = &room[..got];
        while !piece.is_empty() {
            let skipped = usize::try_from(end_of(size, count, number).saturating_sub(at + 1)).unwrap_or(usize::MAX).min(piece.len());
            let found = memchr(to.o.end, &piece[skipped..]);
            let (now, later) = piece.split_at(found.map_or(piece.len(), |end| skipped + end + 1));
            match only {
                Some(only) if only == number => to.io.out.write_all(now)?,
                Some(_) => {}
                None => {
                    if starts {
                        to.next(false)?;
                        starts = false;
                    }
                    to.write(now)?;
                }
            }
            at += now.len() as u64;
            piece = later;
            if found.is_none() {
                continue;
            }
            if only == Some(number) {
                return Ok(());
            }
            (number, starts) = (number + 1, true);
            while number <= count && end_of(size, count, number) <= at {
                if only.is_none() && (at < size || number < count || size > 0) {
                    to.next(true)?;
                }
                number += 1;
            }
            if number > count {
                return Ok(());
            }
        }
    }
    let missing = if starts { number } else { number + 1 };
    for _ in missing..=count {
        if only.is_some() || !to.next(true)? {
            break;
        }
    }
    Ok(())
}

/// A piece among several that are written in turn.
struct Turn {
    name: String,
    held: Vec<u8>,
    is_made: bool,
    /// It, unless too many are open, or nothing was written yet.
    piece: Option<Piece>,
    is_deaf: bool,
}

/// The lines in turn to a number of pieces. @param to: where they go. @param input: the input's name. @param from: it. @param count: how many. @param only: the one for standard output, if only that is wanted.
fn in_turns(to: &mut Pieces<'_, '_>, input: &str, from: &mut dyn Read, count: u64, only: Option<u64>) -> Result<(), Stop> {
    let mut room = vec![0; ROOM];
    let mut turns = Vec::new();
    if only.is_none() {
        for _ in 0..count {
            turns.push(Turn { name: to.name()?, held: Vec::new(), is_made: false, piece: None, is_deaf: false });
        }
    }
    let most = if to.o.is_prompt { 1 } else { (MOST.1 / turns.len().max(1)).clamp(1 << 12, 1 << 16) };
    let mut number = 0;
    loop {
        let got = to.read(input, from, &mut room)?;
        if got == 0 {
            break;
        }
        for line in room[..got].split_inclusive(|byte| *byte == to.o.end) {
            match only {
                Some(only) => {
                    if only == number + 1 {
                        to.io.out.write_all(line)?;
                    }
                }
                None => {
                    let turn = &mut turns[number as usize];
                    turn.held.extend_from_slice(line);
                    if turn.held.len() >= most {
                        let is_kept = number < MOST.0 as u64;
                        to.hand_over(turn, is_kept)?;
                    }
                }
            }
            if line.last() == Some(&to.o.end) {
                number = (number + 1) % count;
            }
        }
        if to.o.is_prompt {
            to.io.out.flush()?;
        }
        if only.is_none() && turns.iter().all(|turn| turn.is_deaf) {
            break;
        }
    }
    for mut turn in turns {
        if turn.is_made || !turn.held.is_empty() || !to.o.skips_empty {
            to.hand_over(&mut turn, true)?;
        }
        if let Some(piece) = turn.piece {
            to.end(piece)?;
        }
    }
    Ok(())
}

impl Pieces<'_, '_> {
    /// Writes what is held for a piece. @param turn: the piece. @param is_kept: whether it stays open.
    fn hand_over(&mut self, turn: &mut Turn, is_kept: bool) -> Result<(), Stop> {
        let mut piece = match turn.piece.take() {
            Some(piece) => piece,
            None if turn.is_made => match OpenOptions::new().append(true).open(self.io.followed(&turn.name)) {
                Ok(file) => Piece { name: turn.name.clone(), to: Sink::File(file) },
                Err(e) => return self.fail_at(&turn.name, &e),
            },
            None => self.piece(turn.name.clone())?,
        };
        turn.is_made = true;
        turn.is_deaf = !self.write_to(&mut piece, &turn.held)? && !turn.held.is_empty();
        turn.held.clear();
        if is_kept || matches!(piece.to, Sink::Command(..)) {
            turn.piece = Some(piece);
        }
        Ok(())
    }
}

const USAGE: &str = "Usage: split [OPTION]... [FILE [PREFIX]]
Write pieces of FILE to PREFIXaa, PREFIXab, ...; as a rule 1000 lines each, with
the PREFIX 'x'. With no FILE, or when FILE is -, read standard input.

  -a, --suffix-length=N          suffixes of N letters (2, and more when needed)
      --additional-suffix=TEXT   put TEXT behind each name
  -b, --bytes=SIZE               SIZE bytes in each piece
  -C, --line-bytes=SIZE          at most SIZE bytes of whole lines in each piece
  -d                             count with digits from 0, not with letters
      --numeric-suffixes[=FROM]  as -d, but from FROM
  -x                             count with hexadecimal digits from 0
      --hex-suffixes[=FROM]      as -x, but from FROM
  -e, --elide-empty-files        make no empty files with -n
      --filter=COMMAND           write to COMMAND, which finds the name in $FILE
  -l, --lines=N, -N              N lines in each piece
  -n, --number=CHUNKS            a number of pieces; see below
  -t, --separator=SEP            lines end with SEP; '\\0' is the NUL byte
  -u, --unbuffered               with -n r/..., write each line at once
      --verbose                  tell of each piece before it is opened
      --help                     display this help and exit
      --version                  output version information and exit

SIZE is a number with an optional unit: K, M, G, T, P, E, Z, Y, R, Q (powers of
1024), KB, MB, ... (powers of 1000), or b (512).

CHUNKS is one of:
  N      N pieces of equal size
  K/N    write the Kth of N to standard output
  l/N    N pieces without cutting a line
  l/K/N  write the Kth of them to standard output
  r/N    as l, but give out the lines in turn
  r/K/N  write the Kth of them to standard output
";

#[cfg(test)]
mod tests {
    use super::*;

    /// @param width: how many letters. @param letters: they. @param grows: whether names get longer. @returns the names' maker.
    fn names(width: usize, letters: &'static [u8], grows: bool) -> Names {
        Names { prefix: "x".into(), letters, digits: Some(vec![0; width]), grows, end: ".t".into() }
    }

    #[test]
    fn names_grow_where_they_sort_behind_the_others() {
        let mut all = names(2, b"abcdefghijklmnopqrstuvwxyz", true);
        let all: Vec<_> = (0..651).map(|_| all.next().unwrap()).collect();
        assert_eq!([&all[0], &all[26], &all[649], &all[650]], ["xaa.t", "xba.t", "xyz.t", "xzaaa.t"]);
        assert!(all.is_sorted());
        let mut few = names(1, b"0123456789", false);
        let ten: Vec<_> = (0..10).map(|_| few.next().unwrap()).collect();
        assert_eq!(ten[9], "x9.t");
        assert!(few.next().is_err());
    }

    #[test]
    fn equal_pieces_cover_all() {
        for (size, count, ends) in [(10, 3, &[0, 4, 7, 10][..]), (2, 4, &[0, 1, 2, 2, 2]), (0, 2, &[0, 0, 0])] {
            assert_eq!((0..=count).map(|number| end_of(size, count, number)).collect::<Vec<_>>(), ends);
        }
    }

    #[test]
    fn a_number_of_pieces_is_read_with_its_way() {
        for (text, way) in [
            ("3", Some((Cut::Bytes, 3, None))),
            ("2/3", Some((Cut::Bytes, 3, Some(2)))),
            ("l/4", Some((Cut::Lines, 4, None))),
            ("r/1/4", Some((Cut::Turns, 4, Some(1)))),
            ("4/3", None),
            ("0/3", None),
            ("0", None),
            ("l/", None),
            ("x/3", None),
        ] {
            assert!(pieces(text).ok() == way.map(|(cut, all, only)| Way::Pieces(cut, all, only)), "{text}");
        }
    }
}
