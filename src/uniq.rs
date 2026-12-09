//! In-process `uniq`: GNU coreutils 9.12's `uniq` in a UTF-8 locale, with
//! nothing started and no fallback.
//!
//! Options: `-c`/`--count`, `-d`/`--repeated`, `-D`/`--all-repeated[=none|
//! prepend|separate]`, `--group[=prepend|append|separate|both]`,
//! `-u`/`--unique`, `-i`/`--ignore-case` (ASCII letters, as GNU), `-f N`/
//! `--skip-fields=N`, `-s N`/`--skip-chars=N`, `-w N`/`--check-chars=N`,
//! `-z`/`--zero-terminated`, and the obsolete `-N` (skip N fields) and `+N`
//! (skip N characters, before `--` only). The second operand is the output
//! file.
//!
//! Comparing follows GNU: a field is blanks then non-blanks, where blanks are
//! space, tab, line feed, U+1680, U+2000 to U+2006, U+2008 to U+200A, U+205F
//! and U+3000 (glibc's `blank` class; the no-break spaces are not blanks);
//! `-s` and `-w` count characters, a byte that is not UTF-8 counting as one.
//! Whole lines compare as bytes, with nothing decoded.

use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::{CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::ExecutionResult;
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::ops::Range;

use crate::builtin_io::{BROKEN_PIPE_STATUS, CHUNK, Failure, describe, maybe_quote, os_error_text, quote, read_some};
use crate::count;
use crate::getopt::{Item, Spec, argmatch, scan_with_end};
use crate::utf8::{Decoded, decode};

const SPEC: Spec = Spec {
    flags: "0123456789cdDiuz",
    valued: "fsw",
    optional: &["all-repeated", "group"],
    long: &[
        ("all-repeated", false),
        ("check-chars", true),
        ("count", false),
        ("group", false),
        ("help", false),
        ("ignore-case", false),
        ("repeated", false),
        ("skip-chars", true),
        ("skip-fields", true),
        ("unique", false),
        ("version", false),
        ("zero-terminated", false),
    ],
};

/// How `-D` separates the groups it prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Delimit {
    None,
    Prepend,
    Separate,
}

const DELIMITS: [(&str, Delimit); 3] = [("none", Delimit::None), ("prepend", Delimit::Prepend), ("separate", Delimit::Separate)];

/// How `--group` separates groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Group {
    Prepend,
    Append,
    Separate,
    Both,
}

const GROUPS: [(&str, Group); 4] =
    [("prepend", Group::Prepend), ("append", Group::Append), ("separate", Group::Separate), ("both", Group::Both)];

/// Which part of a line is compared, and how.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Compare {
    pub skip_fields: usize,
    pub skip_chars: usize,
    /// Characters compared; `usize::MAX` for all.
    pub check_chars: usize,
    pub ignore_case: bool,
}

/// `uniq`'s options, as GNU keeps them.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Options {
    pub compare: Compare,
    pub count: bool,
    /// Print lines that have no repeat.
    pub unique: bool,
    /// Print the first line of each repeated group.
    pub first_repeated: bool,
    /// Print the other lines of each repeated group.
    pub later_repeated: bool,
    pub delimit: Delimit,
    pub group: Option<Group>,
    pub zero: bool,
    pub input: String,
    pub output: String,
}

/// What the arguments ask for.
#[derive(Debug)]
pub(crate) enum Parsed {
    Run(Options),
    Help,
    Version,
}

/// Why the arguments were refused.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ParseError {
    /// Followed by the hint to try `--help`.
    Usage(String),
    /// Alone.
    Plain(String),
}

/// A count option's value; too large is as large as can be.
fn size(value: &str, what: &str) -> Result<usize, ParseError> {
    match count::plain(value) {
        Some(n) => Ok(usize::try_from(n).unwrap_or(usize::MAX)),
        None => Err(ParseError::Plain(format!("{value}: invalid number of {what}"))),
    }
}

/// Reads `uniq`'s arguments.
pub(crate) fn parse(args: &[&str]) -> Result<Parsed, ParseError> {
    let mut compare = Compare { skip_fields: 0, skip_chars: 0, check_chars: usize::MAX, ignore_case: false };
    let (mut count, mut unique, mut first_repeated, mut later_repeated) = (false, true, true, false);
    let mut delimit = Delimit::None;
    let mut group = None;
    let mut zero = false;
    let mut files: Vec<String> = Vec::with_capacity(2);
    // Whether `-f` came after the last obsolete `-N` digit, which then
    // starts over.
    let mut fields_from_f = false;
    let mut output_option = false;
    let (items, end) = scan_with_end(args, &SPEC);
    for (at, item) in items.into_iter().enumerate() {
        match item.map_err(ParseError::Usage)? {
            Item::Operand(operand) => {
                let skip = operand.starts_with('+') && end.is_none_or(|end| at < end);
                if let Some(n) = count::plain(&operand).filter(|_| skip) {
                    compare.skip_chars = usize::try_from(n).unwrap_or(usize::MAX);
                } else if files.len() == 2 {
                    return Err(ParseError::Usage(format!("extra operand {}", quote(&operand))));
                } else {
                    files.push(operand);
                }
            }
            Item::Short(digit @ '0'..='9', _) => {
                if fields_from_f {
                    compare.skip_fields = 0;
                }
                let digit = digit as usize - '0' as usize;
                compare.skip_fields = compare.skip_fields.checked_mul(10).and_then(|n| n.checked_add(digit)).unwrap_or(usize::MAX);
                fields_from_f = false;
            }
            Item::Short('c', _) | Item::Long("count", _) => (count, output_option) = (true, true),
            Item::Short('d', _) | Item::Long("repeated", _) => (unique, output_option) = (false, true),
            Item::Short('D', _) => (unique, later_repeated, delimit, output_option) = (false, true, Delimit::None, true),
            Item::Long("all-repeated", value) => {
                delimit = match value {
                    Some(v) => argmatch("--all-repeated", &v, &DELIMITS).map_err(ParseError::Usage)?,
                    None => Delimit::None,
                };
                (unique, later_repeated, output_option) = (false, true, true);
            }
            Item::Long("group", value) => {
                group = Some(match value {
                    Some(v) => argmatch("--group", &v, &GROUPS).map_err(ParseError::Usage)?,
                    None => Group::Separate,
                });
            }
            Item::Short('f', Some(v)) | Item::Long("skip-fields", Some(v)) => {
                compare.skip_fields = size(&v, "fields to skip")?;
                fields_from_f = true;
            }
            Item::Short('i', _) | Item::Long("ignore-case", _) => compare.ignore_case = true,
            Item::Short('s', Some(v)) | Item::Long("skip-chars", Some(v)) => compare.skip_chars = size(&v, "bytes to skip")?,
            Item::Short('u', _) | Item::Long("unique", _) => (first_repeated, output_option) = (false, true),
            Item::Short('w', Some(v)) | Item::Long("check-chars", Some(v)) => {
                compare.check_chars = size(&v, "bytes to compare")?;
            }
            Item::Short('z', _) | Item::Long("zero-terminated", _) => zero = true,
            Item::Long("help", _) => return Ok(Parsed::Help),
            Item::Long("version", _) => return Ok(Parsed::Version),
            other => unreachable!("{other:?} is in SPEC but not handled"),
        }
    }
    if group.is_some() && output_option {
        return Err(ParseError::Usage("--group is mutually exclusive with -c/-d/-D/-u".to_string()));
    }
    if count && later_repeated {
        return Err(ParseError::Usage("printing all duplicated lines and repeat counts is meaningless".to_string()));
    }
    let mut files = files.into_iter();
    let input = files.next().unwrap_or_else(|| "-".to_string());
    let output = files.next().unwrap_or_else(|| "-".to_string());
    Ok(Parsed::Run(Options { compare, count, unique, first_repeated, later_repeated, delimit, group, zero, input, output }))
}

/// One step through `text` (non-empty): its length, and the character, if
/// the bytes are one.
fn step(text: &[u8]) -> (usize, Option<char>) {
    let b = text[0];
    if b.is_ascii() {
        return (1, Some(char::from(b)));
    }
    match decode(text) {
        Decoded::Char(c, n) => (n, Some(c)),
        Decoded::Invalid | Decoded::Short => (1, None),
    }
}

/// glibc's `blank` class in a UTF-8 locale, plus the line feed that `-z`
/// leaves inside lines.
fn blank(c: Option<char>) -> bool {
    matches!(c, Some(' ' | '\t' | '\n' | '\u{1680}' | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200A}' | '\u{205F}' | '\u{3000}'))
}

impl Compare {
    /// The part of `line` (without its separator) that is compared.
    fn field(&self, line: &[u8]) -> Range<usize> {
        let end = line.len();
        if self.skip_fields == 0 && self.skip_chars == 0 && self.check_chars >= end {
            return 0..end;
        }
        let mut at = 0;
        for _ in 0..self.skip_fields {
            if at >= end {
                break;
            }
            for want_blank in [true, false] {
                while at < end {
                    let (n, c) = step(&line[at..]);
                    if blank(c) != want_blank {
                        break;
                    }
                    at += n;
                }
            }
        }
        for _ in 0..self.skip_chars {
            if at >= end {
                break;
            }
            at += step(&line[at..]).0;
        }
        if end - at <= self.check_chars {
            return at..end;
        }
        let mut stop = at;
        for _ in 0..self.check_chars {
            if stop >= end {
                break;
            }
            stop += step(&line[stop..]).0;
        }
        at..stop
    }

    fn same(&self, a: &[u8], b: &[u8]) -> bool {
        if self.ignore_case { a.eq_ignore_ascii_case(b) } else { a == b }
    }
}

/// Lines read in chunks, each with its separator (added to a last line
/// that lacks one).
struct Lines<'r, R> {
    from: &'r mut R,
    buf: Vec<u8>,
    start: usize,
    end: usize,
    eof: bool,
    sep: u8,
}

impl<'r, R: Read> Lines<'r, R> {
    fn new(from: &'r mut R, sep: u8) -> Self {
        Self { from, buf: vec![0; CHUNK], start: 0, end: 0, eof: false, sep }
    }

    fn next_line(&mut self) -> Result<Option<&[u8]>, Failure> {
        let mut searched = self.start;
        loop {
            if let Some(i) = memchr::memchr(self.sep, &self.buf[searched..self.end]) {
                let line = self.start..searched + i + 1;
                self.start = line.end;
                return Ok(Some(&self.buf[line]));
            }
            if self.eof {
                if self.start == self.end {
                    return Ok(None);
                }
                if self.end == self.buf.len() {
                    self.buf.push(self.sep);
                } else {
                    self.buf[self.end] = self.sep;
                }
                self.end += 1;
                let line = self.start..self.end;
                self.start = self.end;
                return Ok(Some(&self.buf[line]));
            }
            if self.start > 0 {
                self.buf.copy_within(self.start..self.end, 0);
                self.end -= self.start;
                self.start = 0;
            }
            searched = self.end;
            if self.end == self.buf.len() {
                self.buf.resize(self.buf.len() * 2, 0);
            }
            match read_some(self.from, &mut self.buf[self.end..])? {
                0 => self.eof = true,
                n => self.end += n,
            }
        }
    }
}

/// The line kept to compare with: its bytes (with separator) and field.
struct Kept {
    line: Vec<u8>,
    field: Range<usize>,
}

impl Kept {
    fn set(&mut self, line: &[u8], field: Range<usize>) {
        self.line.clear();
        self.line.extend_from_slice(line);
        self.field = field;
    }

    fn field(&self) -> &[u8] {
        &self.line[self.field.clone()]
    }
}

/// Filters `from` into `to` as `o` asks, GNU's way.
fn filter(from: &mut impl Read, to: &mut impl Write, o: &Options) -> Result<(), Failure> {
    let sep = if o.zero { 0 } else { b'\n' };
    let mut lines = Lines::new(from, sep);
    let mut kept = Kept { line: Vec::new(), field: 0..0 };
    let field = |line: &[u8]| o.compare.field(&line[..line.len() - 1]);
    if o.unique && o.first_repeated && !o.count {
        // Every new line is printed as it comes (and with --group, every
        // line).
        let mut printed = false;
        while let Some(line) = lines.next_line()? {
            let range = field(line);
            let new_group = !printed || !o.compare.same(&line[range.clone()], kept.field());
            if new_group
                && let Some(g) = o.group
                && (matches!(g, Group::Prepend | Group::Both) || (printed && matches!(g, Group::Append | Group::Separate)))
            {
                put(to, &[sep])?;
            }
            if new_group || o.group.is_some() {
                put(to, line)?;
                kept.set(line, range);
                printed = true;
            }
        }
        if printed && matches!(o.group, Some(Group::Append | Group::Both)) {
            put(to, &[sep])?;
        }
        return Ok(());
    }
    let Some(first) = lines.next_line()? else { return Ok(()) };
    let range = field(first);
    kept.set(first, range);
    let mut repeats: u64 = 0;
    let mut first_delimiter = true;
    while let Some(line) = lines.next_line()? {
        let range = field(line);
        let matched = o.compare.same(&line[range.clone()], kept.field());
        if matched {
            repeats = repeats.saturating_add(1);
        }
        if o.delimit != Delimit::None {
            if !matched {
                if repeats > 0 {
                    first_delimiter = false;
                }
            } else if repeats == 1 && (o.delimit == Delimit::Prepend || (o.delimit == Delimit::Separate && !first_delimiter)) {
                put(to, &[sep])?;
            }
        }
        if !matched || o.later_repeated {
            emit(to, o, &kept.line, matched, repeats)?;
            kept.set(line, range);
            if !matched {
                repeats = 0;
            }
        }
    }
    emit(to, o, &kept.line, false, repeats)
}

fn put(to: &mut impl Write, bytes: &[u8]) -> Result<(), Failure> {
    to.write_all(bytes).map_err(Failure::Write)
}

/// Writes `line` if `o` shows it: a line with no repeat, or the first or a
/// later line of a repeated group (`matched` if it matched the one before),
/// with its count when asked.
fn emit(to: &mut impl Write, o: &Options, line: &[u8], matched: bool, repeats: u64) -> Result<(), Failure> {
    let shown = if repeats == 0 {
        o.unique
    } else if !matched {
        o.first_repeated
    } else {
        o.later_repeated
    };
    if !shown {
        return Ok(());
    }
    if o.count {
        write!(to, "{:>7} ", repeats.saturating_add(1)).map_err(Failure::Write)?;
    }
    put(to, line)
}

/// The `uniq` builtin.
pub struct Uniq {
    args: Vec<CommandArg>,
}

impl ParseArgs for Uniq {
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - report or omit repeated lines\n"),
            _ => String::new(),
        })
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

const USAGE: &str = "Usage: uniq [OPTION]... [INPUT [OUTPUT]]
Filter adjacent matching lines from INPUT (or standard input),
writing to OUTPUT (or standard output).

With no options, matching lines are merged to the first occurrence.

  -c, --count           prefix lines by the number of occurrences
  -d, --repeated        only print duplicate lines, one for each group
  -D                    print all duplicate lines
      --all-repeated[=METHOD]  like -D, but allow separating groups
                                 with an empty line;
                                 METHOD={none(default),prepend,separate}
  -f, --skip-fields=N   avoid comparing the first N fields
      --group[=METHOD]  show all items, separating groups with an empty line;
                          METHOD={separate(default),prepend,append,both}
  -i, --ignore-case     ignore differences in case when comparing
  -s, --skip-chars=N    avoid comparing the first N characters
  -u, --unique          only print unique lines
  -z, --zero-terminated     line delimiter is NUL, not newline
  -w, --check-chars=N   compare no more than N characters in lines
      --help            display this help and exit
      --version         output version information and exit

A field is a run of blanks (usually spaces and/or TABs), then non-blank
characters.  Fields are skipped before characters.
";

impl<SE: ShellExtensions> Builtin<SE> for Uniq {
    type Error = brush_core::Error;

    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let args: Vec<String> = self.args.iter().map(ToString::to_string).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let status = match parse(&args) {
            Ok(Parsed::Run(o)) => run(&context, &o),
            Ok(Parsed::Help) => print(&context, USAGE),
            Ok(Parsed::Version) => print(&context, &format!("uniq (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Err(ParseError::Usage(message)) => {
                let _ = writeln!(context.stderr(), "uniq: {message}\nTry 'uniq --help' for more information.");
                1
            }
            Err(ParseError::Plain(message)) => {
                let _ = writeln!(context.stderr(), "uniq: {message}");
                1
            }
        };
        Ok(ExecutionResult::new(status))
    }
}

fn print<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, text: &str) -> u8 {
    let mut out = context.stdout();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => 0,
        Err(e) => write_failed(context, &e),
    }
}

/// Where the lines come from.
enum Input {
    Stdin,
    File(File),
    /// A directory, which opens but cannot be read.
    Directory,
}

/// Opens the input, then the output (as GNU does, so a missing input leaves
/// the output untouched), then filters; returns the status.
fn run<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, o: &Options) -> u8 {
    let fail = |name: &str, e: &io::Error| {
        let _ = writeln!(context.stderr(), "uniq: {}: {}", maybe_quote(name), os_error_text(e));
        1
    };
    let input = if o.input == "-" {
        Input::Stdin
    } else {
        let path = context.shell.absolute_path(&o.input);
        match std::fs::metadata(&path) {
            Ok(m) if m.is_dir() => Input::Directory,
            _ => match File::open(&path) {
                Ok(file) => Input::File(file),
                Err(e) => return fail(&o.input, &e),
            },
        }
    };
    let result = if o.output == "-" {
        let mut out = BufWriter::with_capacity(CHUNK, context.stdout());
        read_into(context, input, &mut out, o).and_then(|()| out.flush().map_err(Failure::Write))
    } else {
        match File::create(context.shell.absolute_path(&o.output)) {
            Ok(file) => {
                let mut out = BufWriter::with_capacity(CHUNK, file);
                read_into(context, input, &mut out, o).and_then(|()| out.flush().map_err(Failure::Write))
            }
            Err(e) => return fail(&o.output, &e),
        }
    };
    match result {
        Ok(()) => 0,
        Err(Failure::Read(e)) => {
            let _ = writeln!(context.stderr(), "uniq: error reading {}: {}", quote(&o.input), os_error_text(&e));
            1
        }
        Err(Failure::Write(e)) => write_failed(context, &e),
    }
}

fn read_into<SE: ShellExtensions>(
    context: &ExecutionContext<'_, SE>,
    input: Input,
    out: &mut impl Write,
    o: &Options,
) -> Result<(), Failure> {
    match input {
        Input::Stdin => filter(&mut context.stdin(), out, o),
        Input::File(mut file) => filter(&mut file, out, o),
        // GNU opens a directory, then fails to read it.
        Input::Directory => Err(Failure::Read(io::Error::other("Is a directory"))),
    }
}

/// The status for a failed write: quiet when the reader went away (as the
/// in-process `cat` ends), otherwise reported.
fn write_failed<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, e: &io::Error) -> u8 {
    if e.kind() == io::ErrorKind::BrokenPipe {
        return BROKEN_PIPE_STATUS;
    }
    let _ = writeln!(context.stderr(), "uniq: write error: {}", describe(e));
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(args: &[&str]) -> Options {
        match parse(args) {
            Ok(Parsed::Run(o)) => o,
            other => panic!("{args:?}: {other:?}"),
        }
    }

    fn uniq(args: &[&str], input: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        assert!(filter(&mut &input[..], &mut out, &options(args)).is_ok(), "{args:?}");
        out
    }

    #[test]
    fn obsolete_forms_and_operands() {
        assert_eq!(options(&["-1", "-2"]).compare.skip_fields, 12);
        assert_eq!(options(&["-f", "3", "-1"]).compare.skip_fields, 1);
        assert_eq!(options(&["-1", "-f", "3"]).compare.skip_fields, 3);
        assert_eq!(options(&["+2", "in"]).compare.skip_chars, 2);
        let o = options(&["--", "+2", "out"]);
        assert_eq!((o.compare.skip_chars, o.input.as_str(), o.output.as_str()), (0, "+2", "out"));
        assert_eq!(options(&["+x"]).input, "+x");
        assert_eq!(parse(&["a", "b", "c"]).unwrap_err(), ParseError::Usage("extra operand 'c'".to_string()));
        assert_eq!(parse(&["-s", "1k"]).unwrap_err(), ParseError::Plain("1k: invalid number of bytes to skip".to_string()));
    }

    #[test]
    fn optional_values() {
        assert_eq!(options(&["--all=sep"]).delimit, Delimit::Separate);
        assert_eq!(options(&["--gr=b"]).group, Some(Group::Both));
        assert_eq!(options(&["--group"]).group, Some(Group::Separate));
        let o = options(&["--all-repeated", "prepend"]);
        assert_eq!((o.delimit, o.input.as_str()), (Delimit::None, "prepend"));
    }

    /// Lines split across reads, long lines and a missing last separator.
    #[test]
    fn lines_of_any_length() {
        let long = "x".repeat(CHUNK * 3);
        let input = format!("{long}\n{long}\ny\ny");
        assert_eq!(uniq(&["-c"], input.as_bytes()), format!("      2 {long}\n      2 y\n").into_bytes());
        assert_eq!(uniq(&[], b""), b"");
        assert_eq!(uniq(&["-z"], b"a\0a"), b"a\0");
    }

    #[test]
    fn fields_and_characters() {
        let c = |args: &[&str], line: &str| {
            let r = options(args).compare.field(line.as_bytes());
            line[r].to_string()
        };
        assert_eq!(c(&["-f", "1"], "a b c"), " b c");
        assert_eq!(c(&["-f", "2"], "  a\u{3000}b c"), " c");
        assert_eq!(c(&["-f", "1"], "a\u{a0}b c"), " c");
        assert_eq!(c(&["-s", "1", "-w", "1"], "éèx"), "è");
        assert_eq!(c(&["-w", "0"], "abc"), "");
        assert_eq!(c(&["-f", "9"], "a b"), "");
    }
}
