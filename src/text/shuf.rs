//! In-process `shuf`.

use std::collections::HashMap;
use std::io::{self, Read, Seek, Write};

use memchr::memchr_iter;

use crate::builtin_io::{BROKEN_PIPE_STATUS, gnu_quote, maybe_quote, os_error_text};
use crate::count::plain;
use crate::getopt::{Item, Spec, scan};
use crate::text::{Records, Stop, open, status_of};
use crate::tool::{Io, broken_pipe, tool};

tool!(Shuf, "shuf", "write lines in a random order", run);

const SPEC: Spec = Spec {
    flags: "erz",
    valued: "i:n:o",
    long: &[
        ("echo", false),
        ("input-range", true),
        ("head-count", true),
        ("output", true),
        ("random-source", true),
        ("repeat", false),
        ("zero-terminated", false),
        ("help", false),
        ("version", false),
    ],
    optional: &[],
};

/// An input at least this large, or of unknown size, is not held as a whole where only some lines are wanted.
const LARGE: u64 = 8 << 20;

/// What was asked for.
#[derive(Default)]
struct Options {
    echo: bool,
    /// The numbers to choose from: the first, and how many there are.
    range: Option<(u64, u64)>,
    most: Option<u64>,
    output: Option<String>,
    source: Option<String>,
    repeats: bool,
    end: u8,
    operands: Vec<String>,
}

/// Runs `shuf`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let mut o = Options { end: b'\n', ..Options::default() };
    for item in scan(args, &SPEC) {
        let done = match item {
            Ok(Item::Operand(name)) => {
                o.operands.push(name);
                Ok(())
            }
            Ok(Item::Short('e', _) | Item::Long("echo", _)) => {
                o.echo = true;
                Ok(())
            }
            Ok(Item::Short('r', _) | Item::Long("repeat", _)) => {
                o.repeats = true;
                Ok(())
            }
            Ok(Item::Short('z', _) | Item::Long("zero-terminated", _)) => {
                o.end = 0;
                Ok(())
            }
            Ok(Item::Short('i', text) | Item::Long("input-range", text)) => o.choose_from(&text.unwrap_or_default()),
            Ok(Item::Short('n', text) | Item::Long("head-count", text)) => {
                let text = text.unwrap_or_default();
                match plain(&text) {
                    Some(count) => {
                        o.most = Some(o.most.map_or(count, |most| most.min(count)));
                        Ok(())
                    }
                    None => Err(format!("invalid line count: {}", gnu_quote(&text))),
                }
            }
            Ok(Item::Short(_, name) | Item::Long("output", name)) => only(&mut o.output, name, "output files"),
            Ok(Item::Long("random-source", name)) => only(&mut o.source, name, "random sources"),
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long(..)) => return io.say(&format!("shuf (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Err(message) => return io.misused("shuf", &message),
        };
        if let Err(message) = done {
            io.complain("shuf", &message);
            return 1;
        }
    }
    if o.echo && o.range.is_some() {
        return io.misused("shuf", "cannot combine -e and -i options");
    }
    let taken = usize::from(o.range.is_none());
    if let Some(extra) = o.operands.get(taken).filter(|_| !o.echo) {
        return io.misused("shuf", &format!("extra operand {}", gnu_quote(extra)));
    }
    let result = shuffle(io, &o);
    status_of(io, "shuf", result)
}

/// Sets a name that may be given only once. @param set: where. @param name: it. @param what: what there would be several of.
fn only(set: &mut Option<String>, name: Option<String>, what: &str) -> Result<(), String> {
    let before = std::mem::replace(set, name);
    if before.is_some() && before != *set { Err(format!("multiple {what} specified")) } else { Ok(()) }
}

impl Options {
    /// Takes the numbers to choose from. @param text: the first and the last, with a `-` between them.
    fn choose_from(&mut self, text: &str) -> Result<(), String> {
        if self.range.is_some() {
            return Err("multiple -i options specified".to_owned());
        }
        // @param why: what is added to the message.
        let wrong = |why: &str| format!("invalid input range: {}{why}", gnu_quote(text));
        let digits = text.bytes().take_while(u8::is_ascii_digit).count();
        let (first, last) = match text[digits..].strip_prefix('-') {
            Some(last) if digits > 0 && !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()) => (&text[..digits], last),
            _ => return Err(wrong("")),
        };
        let (Ok(first), Ok(last)) = (first.parse::<u64>(), last.parse::<u64>()) else {
            return Err(wrong(": Value too large for defined data type"));
        };
        let count = last.wrapping_sub(first).wrapping_add(1);
        if (first <= last) == (count == 0) {
            return Err(wrong(""));
        }
        self.range = Some((first, count));
        Ok(())
    }
}

/// Where random numbers come from.
struct Random<'a> {
    from: Box<dyn Read>,
    name: Option<&'a str>,
    /// A number drawn but not used up, and the largest it might have been.
    left: u64,
    most: u64,
}

impl Random<'_> {
    /// One of so many numbers, each as likely as the others. The bytes of a source are used up as by GNU's tools, so that the same source gives the same order. @param io: the command's streams. @param count: how many there are, from 0.
    fn below(&mut self, io: &mut Io, count: u64) -> Result<u64, Stop> {
        let highest = count - 1;
        loop {
            while self.most < highest {
                let mut byte = [0];
                if let Err(e) = self.from.read_exact(&mut byte) {
                    let why = if e.kind() == io::ErrorKind::UnexpectedEof {
                        "end of file".to_owned()
                    } else {
                        format!("read error: {}", os_error_text(&e))
                    };
                    io.complain("shuf", &format!("{}: {why}", gnu_quote(self.name.unwrap_or("getrandom"))));
                    return Err(Stop::Said(1));
                }
                self.left = (self.left << 8) + u64::from(byte[0]);
                self.most = (self.most << 8) + 0xff;
            }
            if self.most == highest {
                self.most = 0;
                return Ok(std::mem::take(&mut self.left));
            }
            let excess = self.most - highest;
            let unusable = excess % count;
            let chosen = self.left % count;
            if self.left <= self.most - unusable {
                self.left /= count;
                self.most = excess / count;
                return Ok(chosen);
            }
            (self.left, self.most) = (chosen, unusable - 1);
        }
    }

    /// The first of so many places in a random order. @param io: the command's streams. @param some: how many are wanted. @param all: how many there are.
    fn order(&mut self, io: &mut Io, some: u64, all: u64) -> Result<Vec<u64>, Stop> {
        let mut chosen = Vec::with_capacity(usize::try_from(some).unwrap_or_default());
        if some < all / 32 {
            let mut moved = HashMap::new();
            for at in 0..some {
                let other = at + self.below(io, all - at)?;
                let here = moved.remove(&at).unwrap_or(at);
                chosen.push(if other == at { here } else { moved.insert(other, here).unwrap_or(other) });
            }
            return Ok(chosen);
        }
        chosen.extend(0..all);
        for at in 0..some {
            let other = at + self.below(io, all - at)?;
            chosen.swap(usize::try_from(at).unwrap_or_default(), usize::try_from(other).unwrap_or_default());
        }
        chosen.truncate(usize::try_from(some).unwrap_or(usize::MAX));
        Ok(chosen)
    }
}

/// The bytes of the system's own source.
struct System {
    held: Vec<u8>,
    at: usize,
}

impl Read for System {
    /// @param room: gets the bytes.
    fn read(&mut self, room: &mut [u8]) -> io::Result<usize> {
        if self.at == self.held.len() {
            self.held.resize((self.held.len() * 4).clamp(64, 1 << 16), 0);
            getrandom::fill(&mut self.held).map_err(io::Error::from)?;
            self.at = 0;
        }
        let some = room.len().min(self.held.len() - self.at);
        room[..some].copy_from_slice(&self.held[self.at..self.at + some]);
        self.at += some;
        Ok(some)
    }
}

/// What is chosen from.
enum Choice {
    Numbers(u64, u64),
    /// A text, and where each of its lines begins; the last entry is its end.
    Lines(Vec<u8>, Vec<usize>),
    /// Lines still to be read, of which only some are wanted.
    Unread(Records, u64),
}

/// Chooses and writes. @param io: the command's streams. @param o: the options. @returns the status.
fn shuffle(io: &mut Io, o: &Options) -> Result<u8, Stop> {
    let mut choice = choice(io, o)?;
    let from: Box<dyn Read> = match &o.source {
        None => Box::new(System { held: Vec::new(), at: 0 }),
        Some(name) => match io.opener(name)() {
            Ok(from) => Box::new(io::BufReader::new(from)),
            Err(e) => {
                io.complain_io("shuf", &maybe_quote(name), &e);
                return Err(Stop::Said(1));
            }
        },
    };
    let mut random = Random { from, name: o.source.as_deref(), left: 0, most: 0 };
    if let Choice::Unread(records, most) = &mut choice {
        choice = some_of(io, records, *most, o.end, &mut random)?;
    }
    let count = match &choice {
        Choice::Numbers(_, count) => *count,
        Choice::Lines(_, starts) => starts.len() as u64 - 1,
        Choice::Unread(..) => 0,
    };
    let most = o.most.unwrap_or(u64::MAX);
    let order = if o.repeats { Vec::new() } else { random.order(io, most.min(count), count)? };
    let mut file = match &o.output {
        None => None,
        Some(name) => match io.create(name) {
            Ok(file) => Some(io::BufWriter::with_capacity(1 << 16, file)),
            Err(e) => {
                io.complain_io("shuf", &maybe_quote(name), &e);
                return Err(Stop::Said(1));
            }
        },
    };
    if o.repeats && most > 0 {
        if count == 0 {
            io.complain("shuf", "no lines to repeat");
            return Err(Stop::Said(1));
        }
        for _ in 0..most {
            let at = random.below(io, count)?;
            write(io, file.as_mut(), &choice, at, o.end)?;
        }
    }
    for at in order {
        write(io, file.as_mut(), &choice, at, o.end)?;
    }
    if let Some(mut file) = file {
        file.flush()?;
    }
    match io.out.flush() {
        Err(e) if broken_pipe(&e) => Ok(BROKEN_PIPE_STATUS),
        done => done.map(|()| 0).map_err(Stop::Out),
    }
}

/// Finds what is chosen from. @param io: the command's streams. @param o: the options.
fn choice(io: &mut Io, o: &Options) -> Result<Choice, Stop> {
    if o.most == Some(0) {
        return Ok(Choice::Numbers(0, 0));
    }
    if let Some((first, count)) = o.range {
        return Ok(Choice::Numbers(first, count));
    }
    let mut text = Vec::new();
    if o.echo {
        for line in &o.operands {
            text.extend_from_slice(&brush_core::rawbytes::encode(line));
            text.push(o.end);
        }
        let mut starts = Vec::with_capacity(o.operands.len() + 1);
        starts.push(0);
        starts.extend(o.operands.iter().scan(0, |at, line| {
            *at += brush_core::rawbytes::encode(line).len() + 1;
            Some(*at)
        }));
        return Ok(Choice::Lines(text, starts));
    }
    let name = o.operands.first().map_or("-", String::as_str);
    let size = if name == "-" {
        io.stdin_file().filter(|file| file.metadata().is_ok_and(|meta| meta.is_file())).and_then(|mut file| {
            let at = file.stream_position().ok()?;
            Some(file.metadata().ok()?.len().saturating_sub(at))
        })
    } else {
        std::fs::metadata(io.followed(name)).ok().filter(std::fs::Metadata::is_file).map(|meta| meta.len())
    };
    let mut from = match open(io, name) {
        Ok(from) => from,
        Err(e) => {
            io.complain_io("shuf", &maybe_quote(name), &e);
            return Err(Stop::Said(1));
        }
    };
    match o.most.filter(|most| !o.repeats && *most < i64::MAX as u64 && size.is_none_or(|size| size > LARGE)) {
        Some(most) => return Ok(Choice::Unread(Records::new(from, o.end), most)),
        None => from.read_to_end(&mut text).map_err(|e| unreadable(io, &e))?,
    };
    if text.last().is_some_and(|last| *last != o.end) {
        text.push(o.end);
    }
    let mut starts = vec![0];
    starts.extend(memchr_iter(o.end, &text).map(|at| at + 1));
    Ok(Choice::Lines(text, starts))
}

/// Says that the input cannot be read. @param io: the command's streams. @param e: the reason.
fn unreadable(io: &mut Io, e: &io::Error) -> Stop {
    io.complain("shuf", &format!("read error: {}", os_error_text(e)));
    Stop::Said(1)
}

/// Chooses some lines while they are read, so that no others are held. @param io: the command's streams. @param records: the lines. @param most: how many are wanted. @param end: what ends each. @param random: what chooses.
fn some_of(io: &mut Io, records: &mut Records, most: u64, end: u8, random: &mut Random<'_>) -> Result<Choice, Stop> {
    let mut held: Vec<Vec<u8>> = Vec::new();
    let mut count = 0;
    loop {
        let place = if count < most { count } else { random.below(io, count + 1)? };
        let Some((line, _)) = records.next().map_err(|e| unreadable(io, &e))? else { break };
        count += 1;
        if place >= most {
            continue;
        }
        let place = usize::try_from(place).unwrap_or(usize::MAX);
        if place == held.len() {
            held.push(Vec::new());
        }
        held[place].clear();
        held[place].extend_from_slice(line);
    }
    let (mut text, mut starts) = (Vec::new(), vec![0]);
    for line in held {
        text.extend_from_slice(&line);
        text.push(end);
        starts.push(text.len());
    }
    Ok(Choice::Lines(text, starts))
}

/// Writes one of what is chosen from. @param io: the command's streams. @param file: where it goes, if not to standard output. @param choice: all of it. @param at: which. @param end: what ends a number.
fn write(io: &mut Io, file: Option<&mut io::BufWriter<Box<dyn Write>>>, choice: &Choice, at: u64, end: u8) -> io::Result<()> {
    let out: &mut dyn Write = match file {
        Some(file) => file,
        None => &mut io.out,
    };
    match choice {
        Choice::Numbers(first, _) => {
            write!(out, "{}", first + at)?;
            out.write_all(&[end])
        }
        Choice::Lines(text, starts) => {
            let at = usize::try_from(at).unwrap_or(usize::MAX);
            out.write_all(&text[starts[at]..starts[at + 1]])
        }
        Choice::Unread(..) => Ok(()),
    }
}

const USAGE: &str = "Usage: shuf [OPTION]... [FILE]
  or:  shuf -e [OPTION]... [TEXT]...
  or:  shuf -i LOW-HIGH [OPTION]...
Write the lines of FILE in a random order. With no FILE, or when FILE is -, read
standard input.

  -e, --echo                 each TEXT is a line of the input
  -i, --input-range=LOW-HIGH each number from LOW to HIGH is a line of the input
  -n, --head-count=COUNT     write at most COUNT lines
  -o, --output=FILE          write to FILE, not to standard output
      --random-source=FILE   take the random bytes from FILE
  -r, --repeat               a line may be written more than once
  -z, --zero-terminated      a line ends with a NUL byte, not with a line end
      --help                 display this help and exit
      --version              output version information and exit
";
