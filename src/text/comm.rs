//! In-process `comm`.

use std::cmp::Ordering;
use std::io::{self, Write};

use crate::builtin_io::{gnu_quote, maybe_quote};
use crate::getopt::{Item, Spec, scan};
use crate::text::{Records, Stop, open, status_of};
use crate::tool::{Io, tool};

tool!(Comm, "comm", "compare two sorted files line by line", run);

const SPEC: Spec = Spec {
    flags: "123z",
    valued: "",
    long: &[
        ("check-order", false),
        ("nocheck-order", false),
        ("output-delimiter", true),
        ("total", false),
        ("zero-terminated", false),
        ("help", false),
        ("version", false),
    ],
    optional: &[],
};

/// Whether files that are not sorted are told of.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Check {
    /// Once a line had no other to go with.
    Late,
    Always,
    Never,
}

/// What was asked for.
struct Options {
    /// Which of the three columns are shown.
    shown: [bool; 3],
    delimiter: Vec<u8>,
    end: u8,
    check: Check,
    total: bool,
}

/// Runs `comm`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let mut o = Options { shown: [true; 3], delimiter: b"\t".to_vec(), end: b'\n', check: Check::Late, total: false };
    let (mut given, mut names) = (None::<String>, Vec::new());
    for item in scan(args, &SPEC) {
        match item {
            Ok(Item::Short('1', _)) => o.shown[0] = false,
            Ok(Item::Short('2', _)) => o.shown[1] = false,
            Ok(Item::Short('3', _)) => o.shown[2] = false,
            Ok(Item::Short(..) | Item::Long("zero-terminated", _)) => o.end = 0,
            Ok(Item::Long("check-order", _)) => o.check = Check::Always,
            Ok(Item::Long("nocheck-order", _)) => o.check = Check::Never,
            Ok(Item::Long("total", _)) => o.total = true,
            Ok(Item::Long("output-delimiter", value)) => {
                let value = value.unwrap_or_default();
                if given.as_ref().is_some_and(|before| *before != value) {
                    io.complain("comm", "multiple output delimiters specified");
                    return 1;
                }
                o.delimiter = if value.is_empty() { vec![0] } else { brush_core::rawbytes::encode(&value).into_owned() };
                given = Some(value);
            }
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long(..)) => return io.say(&format!("comm (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Ok(Item::Operand(name)) => names.push(name),
            Err(message) => return io.misused("comm", &message),
        }
    }
    match &names[..] {
        [one, two] => {
            let result = compare(io, [one, two], &o);
            status_of(io, "comm", result)
        }
        _ => io.misused("comm", &wrong_count(&names, args)),
    }
}

/// What is said of a command line that does not name two files. @param names: those it names. @param args: the command line.
pub(super) fn wrong_count(names: &[String], args: &[&str]) -> String {
    match names {
        [] => "missing operand".to_owned(),
        [_] => format!("missing operand after {}", gnu_quote(args.last().copied().unwrap_or_default())),
        [_, _, third, ..] => format!("extra operand {}", gnu_quote(third)),
        [_, _] => String::new(),
    }
}

/// One of the two files.
struct Side {
    records: Records,
    /// The line it stands at, and the two before it.
    lines: [Vec<u8>; 3],
    /// How many lines were read.
    count: u64,
    has_line: bool,
    is_told: bool,
}

impl Side {
    /// Goes to the next line.
    fn step(&mut self) -> io::Result<()> {
        self.lines.rotate_right(1);
        self.lines[0].clear();
        let next = self.records.next()?;
        self.has_line = next.is_some();
        if let Some((line, _)) = next {
            self.lines[0].extend_from_slice(line);
            self.count += 1;
        }
        Ok(())
    }

    /// Whether the last two lines are in the wrong order.
    fn is_disordered(&self) -> bool {
        let (before, after) = if self.has_line { (&self.lines[1], &self.lines[0]) } else { (&self.lines[2], &self.lines[1]) };
        self.count > 1 && before > after
    }
}

/// Compares two files. @param io: the command's streams. @param names: the files. @param o: the options. @returns the status.
fn compare(io: &mut Io, names: [&String; 2], o: &Options) -> Result<u8, Stop> {
    let mut sides = Vec::with_capacity(2);
    for name in names {
        let first = open(io, name).and_then(|from| {
            let mut side =
                Side { records: Records::new(from, o.end), lines: Default::default(), count: 0, has_line: false, is_told: false };
            side.step().map(|()| side)
        });
        match first {
            Ok(side) => sides.push(side),
            Err(e) => return Err(unreadable(io, name, &e)),
        }
    }
    let mut counts = [0_u64; 3];
    let mut is_unpaired = false;
    while sides[0].has_line || sides[1].has_line {
        let order = match (sides[0].has_line, sides[1].has_line) {
            (false, _) => Ordering::Greater,
            (_, false) => Ordering::Less,
            _ => sides[0].lines[0].cmp(&sides[1].lines[0]),
        };
        let (column, side) = match order {
            Ordering::Less => (0, 0),
            Ordering::Greater => (1, 1),
            Ordering::Equal => (2, 1),
        };
        counts[column] += 1;
        is_unpaired |= order.is_ne();
        if o.shown[column] {
            for _ in o.shown[..column].iter().filter(|shown| **shown) {
                io.out.write_all(&o.delimiter)?;
            }
            io.out.write_all(&sides[side].lines[0])?;
            io.out.write_all(&[o.end])?;
        }
        for (i, side) in sides.iter_mut().enumerate() {
            if (i == 0 && order.is_gt()) || (i == 1 && order.is_lt()) {
                continue;
            }
            let read = side.step();
            let is_checked = o.check == Check::Always || o.check == Check::Late && is_unpaired;
            if is_checked && !side.is_told && side.is_disordered() {
                io.complain("comm", &format!("file {} is not in sorted order", i + 1));
                if o.check == Check::Always {
                    return Err(Stop::Said(1));
                }
                side.is_told = true;
            }
            if let Err(e) = read {
                return Err(unreadable(io, names[i], &e));
            }
        }
    }
    if o.total {
        for count in counts {
            write!(io.out, "{count}")?;
            io.out.write_all(&o.delimiter)?;
        }
        io.out.write_all(b"total")?;
        io.out.write_all(&[o.end])?;
    }
    if sides.iter().any(|side| side.is_told) {
        io.complain("comm", "input is not in sorted order");
        return Ok(1);
    }
    Ok(0)
}

/// Says that a file cannot be read, which ends the comparison. @param io: the command's streams. @param name: the file. @param e: the reason.
fn unreadable(io: &mut Io, name: &str, e: &io::Error) -> Stop {
    io.complain_io("comm", &maybe_quote(name), e);
    Stop::Said(1)
}

const USAGE: &str = "Usage: comm [OPTION]... FILE1 FILE2
Compare two sorted files line by line. The first column shows the lines that only
FILE1 has, the second those that only FILE2 has, and the third those that both
have. When one FILE is -, read standard input.

  -1                      leave out the lines that only FILE1 has
  -2                      leave out the lines that only FILE2 has
  -3                      leave out the lines that both have
      --check-order       fail when a file is not sorted
      --nocheck-order     say nothing of files that are not sorted
      --output-delimiter=TEXT  put TEXT between the columns, not a tab
      --total             show at the end how many lines each column has
  -z, --zero-terminated   a line ends with a NUL byte, not with a line end
      --help              display this help and exit
      --version           output version information and exit
";
