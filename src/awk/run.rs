//! Runs a parsed awk program as gawk does.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::SystemTime;

use brush_core::openfiles::OpenFile;
use brush_core::{rawbytes, stack};

use super::Builtin;
use super::array::{Array, Key, KeyRef};
use super::parse::{BinOp, CmpOp, Expr, Label, Pattern, Program, Redirect, Rule, SPECIALS, Source, Stmt, StmtKind, Var};
use super::text::Text;
use super::value::{self, Format, Look, Value, num_to_str, push_if_whole, push_num};
use crate::builtin_io::{About, BROKEN_PIPE_STATUS, os_error_text};
use crate::gnu_regex::{self, Syntax};
use crate::input;
use crate::line_search::{Hits, LineSearch, Passed};
use crate::posix_match::Regex;
use crate::stop::Turns;
use crate::utf8::Chars;

/// How deep functions may call each other.
const MOST_CALLS: usize = 100_000;

// Slots of the special variables (see `parse::SPECIALS`).
const NF: usize = 0;
const NR: usize = 1;
const FNR: usize = 2;
const FS: usize = 3;
const OFS: usize = 4;
const ORS: usize = 5;
const RS: usize = 6;
const FILENAME: usize = 7;
const SUBSEP: usize = 8;
const RSTART: usize = 9;
const RLENGTH: usize = 10;
const CONVFMT: usize = 11;
const OFMT: usize = 12;
const ENVIRON: usize = 13;
const ARGC: usize = 14;
const ARGV: usize = 15;
const RT: usize = 16;
const IGNORECASE: usize = 17;
const FIELDWIDTHS: usize = 18;
const FPAT: usize = 19;
const PROCINFO: usize = 20;
const ERRNO: usize = 21;

/// How `system` runs a command: its text; gives its status.
pub(super) type Exec<'h> = dyn Fn(&str) -> Result<u8, String> + 'h;

/// The one wait for a command's status, to run once awk's end of the pipe to it is dropped.
type Wait = Box<dyn FnOnce() -> Result<u8, String>>;

/// A command that `print` writes to, still running. The write error and the status are separate channels, as gawk keeps them.
pub(super) struct PipeChild {
    pub(super) writer: Box<dyn Write>,
    pub(super) wait: Wait,
}

/// A command that `getline` reads from, still running.
pub(super) struct PipeSource {
    pub(super) reader: Box<dyn Read>,
    pub(super) wait: Wait,
}

/// How a command to write to starts, given its text. Only making the pipe can fail here; a command the shell cannot run is the child's own status.
pub(super) type WriteTo<'h> = dyn Fn(&str) -> Result<PipeChild, String> + 'h;

/// [`WriteTo`] for a command to read from.
pub(super) type ReadFrom<'h> = dyn Fn(&str) -> Result<PipeSource, String> + 'h;

/// Pieces of a split text and the separators between them.
type Pieces = (Vec<Text>, Vec<Text>);

/// A match's groups: where each matched, if it did.
type Groups = Vec<Option<(usize, usize)>>;

/// What the program needs from the shell.
pub(super) struct Host<'h> {
    pub(super) stdin: &'h dyn Fn() -> Box<dyn Read>,
    /// A file name as the shell resolves it.
    pub(super) path: &'h dyn Fn(&str) -> PathBuf,
    /// The open file a device name such as `/dev/null` stands for: see
    /// [`crate::builtin_io::device`].
    pub(super) device: &'h dyn Fn(&str) -> Option<OpenFile>,
    /// The exported variables, for `ENVIRON`.
    pub(super) env: Vec<(String, String)>,
    /// Runs a command in a new shell that has awk's own standard input and output.
    pub(super) exec: &'h Exec<'h>,
    /// Starts a command in a new shell to stream to; its output goes to awk's standard output.
    pub(super) write_to: &'h WriteTo<'h>,
    /// Starts a command in a new shell to read from as it writes; its input is awk's standard input.
    pub(super) read_from: &'h ReadFrom<'h>,
    /// `cmd. line:1` or `prog.awk:3` for a place in the program text.
    pub(super) place: &'h dyn Fn(usize) -> String,
    /// The `TZ` the shell has, for `strftime` and `mktime`.
    pub(super) tz: Option<String>,
    /// What a character is.
    pub(super) chars: Chars,
}

/// Where a statement leads: on to the one after it, or away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Flow {
    On,
    Next,
    NextFile,
    Exit,
    /// What the function gives is in [`Interp::returned`].
    Return,
    Break,
    Continue,
}

/// What stops an expression.
#[derive(Debug)]
pub(super) enum Jump {
    /// A function it called ran `next`, `nextfile` or `exit`, or standard output broke.
    Away(Flow),
    Fatal(String),
}

/// A result small enough to be handed back in registers; only what stops the program costs an allocation.
type R<T> = Result<T, Box<Jump>>;

/// What a statement came to, with a jump out of a function it called told as its own. @param outcome: what was returned.
fn settled(outcome: R<Flow>) -> R<Flow> {
    outcome.or_else(|jump| match *jump {
        Jump::Away(flow) => Ok(flow),
        Jump::Fatal(_) => Err(jump),
    })
}

/// What a statement came to, as [`settled`] tells it, or the message the program failed with. @param outcome: what was returned.
fn failure(outcome: R<Flow>) -> Result<Flow, String> {
    outcome.or_else(|jump| match *jump {
        Jump::Away(flow) => Ok(flow),
        Jump::Fatal(message) => Err(message),
    })
}

/// Fails the program. @param message: what is said.
#[cold]
fn fatal<T>(message: impl Into<String>) -> R<T> {
    Err(Box::new(Jump::Fatal(message.into())))
}

type ArrayRef = Rc<RefCell<Array>>;

/// A compiled regular expression, shared by all that use it.
type RegexRef = Rc<RefCell<Regex>>;

/// A variable's contents.
#[derive(Clone, Debug)]
enum Cell {
    Uninit,
    Val(Value),
    Arr(ArrayRef),
}

/// Something that can be assigned.
enum Place {
    Var(Var),
    Field(usize),
    Elem(ArrayRef, Key),
}

/// An expression whose value lies somewhere already, so that it need not be copied out to be read ([`Interp::look`]).
#[derive(Clone, Copy)]
enum Seen<'e> {
    Num(f64),
    Str(&'e str),
    Var(Var),
    Field(usize),
}

/// Whether evaluating `e` changes no variable and no record, and takes no element out of an array: what was seen before it still stands.
/// @param e: the expression.
fn is_still(e: &Expr) -> bool {
    match e {
        Expr::Num(_) | Expr::Str(_) | Expr::Var(_) | Expr::Regex(_) => true,
        Expr::Field(x) | Expr::Group(x) | Expr::Neg(x) | Expr::Plus(x) => is_still(x),
        Expr::Deep(inner) => stack::with_room(|| is_still(inner)),
        Expr::Bin(_, x, y) | Expr::Concat(x, y) => is_still(x) && is_still(y),
        Expr::Index(_, keys) => keys.iter().all(is_still),
        Expr::Builtin(Builtin::Length | Builtin::Substr | Builtin::Index | Builtin::Tolower | Builtin::Toupper | Builtin::Int, args) => {
            args.iter().all(is_still)
        }
        _ => false,
    }
}

/// How records split into fields.
#[derive(Clone, Debug)]
enum Split {
    /// `FS = " "`: runs of blanks and newlines, trimmed.
    Default,
    Char(char),
    /// `FS = ""`: each character.
    Each,
    Regex(Text),
    Widths(Vec<usize>),
    Fpat(Text),
    Csv,
}

/// Which variable last said how to split.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldMode {
    Fs,
    Widths,
    Fpat,
}

/// How records end.
enum Rs {
    /// `RS = "\n"`.
    Line,
    Text(Vec<u8>),
    Paragraph,
    Regex(RegexRef),
}

/// Buffered input, read record by record.
struct Reader {
    src: Box<dyn Read>,
    /// What was read, up to `end`; what lies after it is room for the next read.
    buf: Vec<u8>,
    pos: usize,
    end: usize,
    eof: bool,
    /// Whether all that is buffered is known to be ASCII, so that no record of it need be looked at for it.
    ascii: bool,
    /// Up to where `buf` is known to be text that a record holds as it is.
    plain: usize,
    /// Whether it is a regular file, of which nobody can tell whether it is read to its end.
    is_file: bool,
    /// The lines in `buf` that are wanted: those that all of these have.
    hits: Vec<Hits>,
    /// The number of the line at `pos` among those in `buf`.
    number: u64,
    /// Where the last line in `buf` that has its end starts, and where it is over, once that is asked for.
    last: Option<(usize, usize)>,
    /// What the program's regular expressions match in `buf`.
    facts: Vec<Fact>,
    chars: Chars,
}

/// The lines that a constant regular expression matches, looked for many at once.
struct Fact {
    /// Its number, and `IGNORECASE` then.
    regex: (usize, bool),
    /// How often it was asked for.
    asked: u32,
    /// Finds them, once it is asked for often; nothing in it if none can.
    lines: Option<Option<LineSearch>>,
    hits: Hits,
}

/// A line in a reader's buffer.
#[derive(Clone, Copy)]
struct Line {
    from: usize,
    to: usize,
    /// Its number among those in the buffer.
    number: u64,
}

/// What ended a record (`RT`).
enum Ended {
    Newline,
    By(Text),
}

/// Adds input bytes to a text, as [`Chars::text`] reads them.
/// @param out: the text so far. @param bytes: the input. @param ascii: whether they are known to be ASCII. @param chars: what a character is.
fn decode_into(out: &mut String, bytes: &[u8], ascii: bool, chars: Chars) {
    if ascii || bytes.is_ascii() {
        // SAFETY: ASCII is valid UTF-8; checking it again cost 8% of a record's time.
        out.push_str(unsafe { std::str::from_utf8_unchecked(bytes) });
    } else {
        out.push_str(&chars.text(bytes));
    }
}

/// The most one read of the input asks for.
const READ: usize = 64 * 1024;

impl Reader {
    /// @param src: the input. @param chars: what a character is.
    fn new(src: impl Read + 'static, chars: Chars) -> Reader {
        let src = Box::new(crate::stop::Watched(src));
        Reader {
            src,
            buf: Vec::new(),
            pos: 0,
            end: 0,
            eof: false,
            ascii: true,
            plain: 0,
            is_file: false,
            hits: Vec::new(),
            number: 0,
            last: None,
            facts: Vec::new(),
            chars,
        }
    }

    /// Closes the stream: what is buffered is discarded and every
    /// later record is EOF. Only the shared standard-input reader
    /// is closed this way, by `close` of a standard-input entry.
    fn close(&mut self) {
        self.pos = self.end;
        self.eof = true;
    }

    /// Where the next line ends, if that was read. @returns the place of its newline.
    #[inline]
    fn line_end(&self) -> Option<usize> {
        memchr::memchr(b'\n', &self.buf[self.pos..self.end]).map(|i| self.pos + i)
    }

    /// Goes over the lines that were read whole, up to the next that is wanted, but not over the last of them.
    /// @param wanted: each finds lines, of which those are that all of them find; none are if it is empty. @param most: how many it may go over.
    #[inline]
    fn skip(&mut self, wanted: &[LineSearch], most: u64) -> Passed {
        let (to, _) = self.last.unwrap_or_else(|| self.last_line());
        if self.pos >= to || !wanted.is_empty() && !self.is_plain(to) {
            return Passed::default();
        }
        self.hits.resize_with(wanted.len().max(1), Hits::default);
        let mut all = Passed::default();
        // How many of them, one after the other, have the line that is next.
        let mut agreed = 0;
        for at in (0..self.hits.len()).cycle() {
            let way = match wanted.get(at) {
                None => None,
                Some(wanted) => {
                    let Some(way) = wanted.way(|| self.ascii) else { break };
                    Some(way)
                }
            };
            let passed = self.hits[at].pass(way, &self.buf[..to], self.pos, self.number, most - all.count);
            self.pos += passed.size;
            self.number += passed.count;
            (all.size, all.count) = (all.size + passed.size, all.count + passed.count);
            if !passed.is_hit {
                break;
            }
            agreed = if passed.count == 0 { agreed + 1 } else { 1 };
            if agreed == wanted.len() {
                all.is_hit = true;
                break;
            }
        }
        all
    }

    /// Where the last line that was read whole starts, and where it is over; the place of the next one where there is none.
    #[cold]
    fn last_line(&mut self) -> (usize, usize) {
        let text = &self.buf[self.pos..self.end];
        let last =
            memchr::memrchr(b'\n', text).map_or((0, 0), |end| (memchr::memrchr(b'\n', &text[..end]).map_or(0, |at| at + 1), end + 1));
        let last = (self.pos + last.0, self.pos + last.1);
        self.last = Some(last);
        last
    }

    /// Whether a record holds what was read as it is. @param to: up to where.
    #[inline]
    fn is_plain(&mut self, to: usize) -> bool {
        if !self.ascii && self.plain < to {
            if self.chars.are_bytes() || rawbytes::plain(&self.buf[self.plain..to]).is_none() {
                return false;
            }
            self.plain = to;
        }
        true
    }

    /// Goes to the line after the next, if that lies whole in what was read. @returns where the next one is.
    #[inline]
    fn line(&mut self) -> Option<Line> {
        let line = Line { from: self.pos, to: self.line_end()?, number: self.number };
        self.pos = line.to + 1;
        self.number += 1;
        Some(line)
    }

    /// Makes a line the record. @param line: the line. @param into: gets it, in place of what it held.
    #[inline]
    fn copy(&self, line: Line, into: &mut String) {
        into.clear();
        decode_into(into, &self.buf[line.from..line.to], self.ascii, self.chars);
    }

    /// Whether a regular expression matches a line, if its lines are looked for already. @param regex: which. @param line: as for [`Self::matches`].
    #[inline]
    fn told(&mut self, regex: (usize, bool), line: Line) -> Option<bool> {
        let at = self.facts.iter().position(|fact| fact.regex == regex && fact.lines.is_some())?;
        self.matches(at, line)
    }

    /// Counts a question for a regular expression. @param regex: which. @returns its place among the facts, if it is asked for often enough.
    fn fact(&mut self, regex: (usize, bool)) -> Option<usize> {
        /// So often a regular expression is tried before all lines are searched for it.
        const FIRST: u32 = 64;
        /// Of so many lines it is asked for one.
        const SELDOM: u64 = 8;
        let at = self.facts.iter().position(|fact| fact.regex == regex).unwrap_or_else(|| {
            self.facts.push(Fact { regex, asked: 0, lines: None, hits: Hits::default() });
            self.facts.len() - 1
        });
        let fact = &mut self.facts[at];
        fact.asked = fact.asked.saturating_add(1);
        (fact.asked >= FIRST && u64::from(fact.asked) * SELDOM >= self.number).then_some(at)
    }

    /// Whether a regular expression matches a line. @param at: its place among the facts. @param line: the line; none asked for later is before it. @returns nothing where the record itself is to be asked.
    #[inline]
    fn matches(&mut self, at: usize, line: Line) -> Option<bool> {
        let (_, to) = self.last.unwrap_or_else(|| self.last_line());
        if !self.is_plain(to) {
            return None;
        }
        let Fact { lines, hits, .. } = &mut self.facts[at];
        let way = lines.as_ref()?.as_ref()?.way(|| self.ascii)?;
        let hit = hits.next(way, &self.buf[..to], line.from, line.number);
        Some(hit.is_some_and(|(_, number)| number == line.number))
    }

    /// Reads the next record. @param rs: how records end. @param into: the record's text, in place of what it held; as it was at the end of the input.
    /// Gives what ended it, or nothing at that end.
    fn record(&mut self, rs: &Rs, into: &mut String) -> io::Result<Option<Ended>> {
        let Some((rec, rt)) = self.next_ranges(rs)? else {
            return Ok(None);
        };
        into.clear();
        decode_into(into, &self.buf[rec], self.ascii, self.chars);
        if self.buf[rt.clone()] == *b"\n" {
            return Ok(Some(Ended::Newline));
        }
        let mut end = String::new();
        decode_into(&mut end, &self.buf[rt], self.ascii, self.chars);
        Ok(Some(Ended::By(Text::from(end))))
    }

    /// Reads more; false at the end.
    fn fill(&mut self) -> io::Result<bool> {
        if self.eof {
            return Ok(false);
        }
        if self.pos > 0 && self.pos * 2 >= self.end {
            self.buf.copy_within(self.pos..self.end, 0);
            self.end -= self.pos;
            (self.pos, self.plain) = (0, 0);
            self.hits.iter_mut().for_each(Hits::forget);
            self.facts.iter_mut().for_each(|fact| fact.hits.forget());
        }
        self.last = None;
        let old = self.end;
        if self.buf.len() < old + READ {
            self.buf.resize(old + READ, 0);
        }
        let n = loop {
            match self.src.read(&mut self.buf[old..old + READ]) {
                Ok(n) => break n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        };
        self.end = old + n;
        self.ascii = (self.ascii || old == 0) && self.buf[old..self.end].is_ascii();
        if n == 0 {
            self.eof = true;
        }
        Ok(n > 0)
    }

    /// Where the next record and what ended it are in `buf`, valid until the next read. An end of one byte is looked for without a searcher, which would be built for each record.
    /// @param rs: what ends a record.
    fn next_ranges(&mut self, rs: &Rs) -> io::Result<Option<(Range<usize>, Range<usize>)>> {
        if matches!(rs, Rs::Line) {
            self.number += 1;
        } else {
            self.hits.iter_mut().for_each(Hits::forget);
        }
        // How much of a long record was looked through before more of it was read.
        let mut seen = 0;
        match rs {
            Rs::Line => loop {
                if let Some(end) = memchr::memchr(b'\n', &self.buf[self.pos + seen..self.end]) {
                    let (start, end) = (self.pos, self.pos + seen + end);
                    self.pos = end + 1;
                    return Ok(Some((start..end, end..end + 1)));
                }
                seen = self.end - self.pos;
                if !self.fill()? {
                    return Ok(self.rest());
                }
            },
            Rs::Text(sep) => loop {
                let rest = &self.buf[self.pos + seen..self.end];
                let found = if let [byte] = sep.as_slice() { memchr::memchr(*byte, rest) } else { memchr::memmem::find(rest, sep) };
                let before = seen;
                seen = (self.end - self.pos).saturating_sub(sep.len() - 1);
                if let Some(i) = found.map(|i| before + i) {
                    let start = self.pos;
                    self.pos += i + sep.len();
                    return Ok(Some((start..start + i, start + i..self.pos)));
                }
                if !self.fill()? {
                    return Ok(self.rest());
                }
            },
            Rs::Paragraph => {
                loop {
                    while self.pos < self.end && self.buf[self.pos] == b'\n' {
                        self.pos += 1;
                    }
                    if self.pos < self.end || !self.fill()? {
                        break;
                    }
                }
                loop {
                    let rest = &self.buf[self.pos..self.end];
                    let before = seen;
                    seen = rest.len().saturating_sub(1);
                    if let Some(i) = memchr::memmem::find(&rest[before..], b"\n\n").map(|i| before + i) {
                        let mut end = i;
                        while end < rest.len() && rest[end] == b'\n' {
                            end += 1;
                        }
                        if end == rest.len() && !self.eof {
                            seen = before;
                            self.fill()?;
                            continue;
                        }
                        let start = self.pos;
                        self.pos += end;
                        return Ok(Some((start..start + i, start + i..self.pos)));
                    }
                    if !self.fill()? {
                        let rest = &self.buf[self.pos..self.end];
                        if rest.is_empty() {
                            return Ok(None);
                        }
                        let mut end = rest.len();
                        while end > 0 && rest[end - 1] == b'\n' {
                            end -= 1;
                        }
                        let start = self.pos;
                        self.pos = self.end;
                        return Ok(Some((start..start + end, start + end..self.pos)));
                    }
                }
            }
            Rs::Regex(re) => loop {
                let mut regs = Vec::new();
                let found = {
                    let hay = &self.buf[self.pos..self.end];
                    let mut re = re.borrow_mut();
                    let mut from = 0;
                    loop {
                        if from > hay.len() || !re.search(hay, from, false, &mut regs).unwrap_or(false) {
                            break None;
                        }
                        let (s, e) = regs[0].unwrap_or((0, 0));
                        if s == e {
                            from = s + 1;
                            continue;
                        }
                        break Some((s, e));
                    }
                };
                let len = self.end - self.pos;
                match found {
                    Some((s, e)) if e < len || self.eof => {
                        let start = self.pos;
                        self.pos += e;
                        return Ok(Some((start..start + s, start + s..self.pos)));
                    }
                    _ => {
                        if !self.fill()? && found.is_none() {
                            return Ok(self.rest());
                        }
                    }
                }
            },
        }
    }

    /// The text after the last separator, at the end.
    fn rest(&mut self) -> Option<(Range<usize>, Range<usize>)> {
        if self.pos >= self.end {
            return None;
        }
        let start = self.pos;
        self.pos = self.end;
        Some((start..self.pos, self.pos..self.pos))
    }
}

/// How much a redirected file (and plain standard output) buffers.
///
/// This is a deliberate deviation from gawk, whose stdio streams
/// buffer 4 KiB: 64 KiB is an F23 performance decision (the default
/// 8 KiB turned a print a record into a write every few hundred
/// records, and 4 KiB would be worse). A `print` is likewise
/// assembled and handed over as one chunk, never split into a write
/// per argument, which is also F23's hot path. Errors are still
/// reported, with gawk's wording, but their timing and the moment
/// output becomes visible differ from gawk's around the buffer
/// boundary; nothing here claims otherwise.
const OUT_CAP: usize = 64 * 1024;

// An output pipe has no buffer at all (#15): gawk marks a pipe
// redirection `RED_NOBUF`, so every print writes straight to the
// command and the data is with it before any flush, `system()` or
// `close`. A buffer here would hold a small print back, let a
// command that exits at once go first, and make the `close`
// flush meet a broken pipe gawk never sees; write-through also
// keeps memory bounded by holding nothing.

/// A writer with a 64 KiB buffer of its own (see [`OUT_CAP`] for why
/// it is not gawk's 4 KiB stdio buffer): a write that would overflow
/// the buffer flushes it first, and a write of the buffer's size or
/// more goes straight through. It is written out here, rather than
/// `BufWriter`, because a failed flush must discard the buffered
/// bytes for good while the stream's error indicator stays
/// unresolved (see [`Pending`]), and `BufWriter` keeps them for a
/// retry with no way to drop them. Standard error is not
/// buffered here at all: it writes straight through, as gawk's
/// `stderr` does. Dropping an `OutBuf` does not flush it: every
/// stream is flushed or discarded explicitly.
struct OutBuf {
    inner: Box<dyn Write>,
    buf: Vec<u8>,
    cap: usize,
}

impl OutBuf {
    fn new(inner: Box<dyn Write>) -> OutBuf {
        OutBuf::with_capacity(inner, OUT_CAP)
    }

    fn with_capacity(inner: Box<dyn Write>, cap: usize) -> OutBuf {
        OutBuf { inner, buf: Vec::with_capacity(cap), cap }
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() >= self.cap {
            self.flush_buf()?;
            return self.inner.write_all(bytes);
        }
        if self.buf.len() + bytes.len() > self.cap {
            self.flush_buf()?;
        }
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    fn flush_buf(&mut self) -> io::Result<()> {
        let mut written = 0;
        while written < self.buf.len() {
            match self.inner.write(&self.buf[written..]) {
                Ok(0) => {
                    self.buf.drain(..written);
                    return Err(io::Error::new(io::ErrorKind::WriteZero, "failed to write whole buffer"));
                }
                Ok(n) => written += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    // What did go out is gone from the buffer; the
                    // rest stays until the caller discards it.
                    self.buf.drain(..written);
                    return Err(e);
                }
            }
        }
        self.buf.clear();
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_buf()?;
        self.inner.flush()
    }

    /// Drops the buffered bytes without writing them. The error
    /// indicator is the caller's to keep unresolved.
    fn discard(&mut self) {
        self.buf.clear();
    }
}

/// A redirected file's unresolved error indicator, kept apart
/// from its buffer: when a write or flush fails, the buffered
/// bytes are discarded at once, but the indicator stands until a
/// successful print, a `close`, or finalisation resolves it under
/// the `PROCINFO["NONFATAL"]` policy of that moment. Discarding
/// the buffer alone resolves nothing: with the policy deleted
/// since, the next print, an explicit `close` and finalisation
/// are fatal with `reason unknown`, while `fflush`, `fflush()`,
/// `system()` and closing something else still run and leave the
/// indicator for the end. Standard output and standard error
/// have shared indicators of their own instead (see
/// [`Interp::out_fault`] and [`Interp::err_fault`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    No,
    /// Reported under `NONFATAL`, `ERRNO` set: the stream carries on
    /// while the policy stands, and a successful print or a `close`
    /// under it clears `ERRNO`.
    Nonfatal,
    /// Fatal, but not yet reported: every fatal stops the program
    /// where it stands, so cleanup after it must not retry the
    /// stream or report it again.
    Fatal,
}

/// Plain output and every standard-output entry (`/dev/stdout`,
/// `-`, `/dev/fd/1`) write into one physical buffer, as gawk's
/// one `stdout` stream does, so moving between them, standard
/// error and a file is not a flush and their writes keep program
/// order inside the buffer. The entries stay logical
/// redirections of their own, though: each keeps its exact name
/// for `close`, a named `fflush` and its `NONFATAL` key, and
/// every one still open at the end resolves a shared failure
/// under its own policy. The shared error indicator itself is
/// only a boolean: gawk words and resolves the failure by the
/// operation and name that meet it later, not by the error, side
/// or operation that first set it, so none of those is retained.
/// The buffered bytes are discarded when it is set, never
/// silently kept, and a successful write through either side
/// clears it and `ERRNO` while the policy for that side stands.
///
/// An output stream a redirection opened. A standard-output name
/// is a logical entry over the shared standard-output buffer,
/// under its own name (`-` apart from `/dev/stdout` and
/// `/dev/fd/1`); a standard-error entry writes through over the
/// shared standard-error stream. Plain standard output is not an
/// entry and stays implicit. A redirection that cannot be opened
/// is not an entry at all, however it failed: the next print
/// tries to open it again.
enum Output {
    File(FileOut),
    /// A standard-output entry: no buffer of its own, only its
    /// name in `outputs` and its share of the shared stream.
    Stdout,
    /// A standard-error entry: write-through over the shared
    /// standard-error stream, under its own name.
    Stderr,
    /// A running command's input, written through unbuffered
    /// from the first print (#15).
    Pipe(PipeOut),
}

/// One open output redirection. `outputs` keeps them in the order
/// they were opened; finalisation closes them in the reverse
/// order. Opening a pipe first flushes everything already open,
/// so no pipe is ever created behind output that cannot be
/// flushed. A file and a pipe of one name are separate entries
/// (#17): identity is (name, direction, pipe-or-file), with `>`
/// and `>>` sharing the file side, and `seq` — a global opening
/// sequence across outputs and inputs, given only when an entry
/// is newly opened and never moved by reuse — decides which
/// entry a bare `close(name)` or `fflush(name)` takes: the most
/// recently opened of that name, whatever its kind, as gawk does.
struct OutEntry {
    name: String,
    seq: u64,
    output: Output,
}

/// One open input redirection, with its place in the same global
/// opening sequence as [`OutEntry::seq`].
struct InEntry {
    name: String,
    seq: u64,
    input: Input,
}

/// Which entry a bare name resolves to for `close`/`fflush`: the
/// most recently opened redirection of that name.
#[derive(Clone, Copy)]
enum RedirectRef {
    Output(usize),
    Input(usize),
}

/// A redirected file and its unresolved error indicator (see
/// [`Pending`]).
struct FileOut {
    writer: OutBuf,
    pending: Pending,
}

impl FileOut {
    fn new(writer: Box<dyn Write>) -> FileOut {
        FileOut { writer: OutBuf::new(writer), pending: Pending::No }
    }
}

/// An output pipe and its unresolved error indicator (see
/// [`Pending`]): write-through over the running command's input,
/// with the one wait for its status kept apart from the writer
/// so closing can drop the writer (EOF) and only then wait,
/// whatever any flush did. `unflushed` is the remainder gawk's
/// stdio leaves after a nonfatal write failure: the first failed
/// print sets the indicator, prints that fail while it stands
/// leave a remainder the next flush, `close` or finalisation
/// reports once, as gawk's `fflush` after a broken pipe does.
struct PipeOut {
    writer: OutBuf,
    pending: Pending,
    unflushed: Option<io::Error>,
    wait: Wait,
}

impl PipeOut {
    fn new(child: PipeChild) -> PipeOut {
        // Capacity zero: every write goes straight through.
        PipeOut { writer: OutBuf::with_capacity(child.writer, 0), pending: Pending::No, unflushed: None, wait: child.wait }
    }

    /// Drops the writer so the command sees EOF, and waits for
    /// it: its status, and the remainder's failure if one stands,
    /// kept apart. The wait runs whatever the flush did, so no
    /// path leaves the command unreaped.
    fn close(mut self) -> (Result<u8, String>, Option<io::Error>) {
        let failed = self.unflushed.take().or_else(|| self.writer.flush_buf().err());
        if failed.is_some() {
            self.writer.discard();
        }
        // The writer's last copy goes here, before the wait: an
        // EOF-waiting command cannot deadlock the close.
        drop(self.writer);
        let status = (self.wait)();
        (status, failed)
    }
}

/// Whether `name` redirects to standard output as its own entry.
fn is_stdout_name(name: &str) -> bool {
    matches!(name, "/dev/stdout" | "-" | "/dev/fd/1")
}

/// Whether `name` redirects to standard error as its own entry,
/// write-through and unbuffered.
fn is_stderr_name(name: &str) -> bool {
    matches!(name, "/dev/stderr" | "/dev/fd/2")
}

/// What a flush is for, which decides how its failure is worded: gawk
/// names the same `ENOSPC` differently at the end of the program, in
/// `close`, in a named `fflush`, and in the flush of everything that
/// `fflush()`, `system()` and opening a pipe do first. Closing a
/// pipe flushes no file at all.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FlushCtx {
    Finish,
    Close,
    FflushNamed,
    FflushAll,
    BeforeSystem,
    PipeOpen,
}

/// How gawk words a failed flush of the redirection `name` in `ctx`,
/// with `text` as the reason (`reason unknown` when the error
/// indicator stands but its errno is gone). The shared
/// standard-output stream is worded by its own paths instead:
/// standard output for `fflush()`, `system()`, opening a pipe and
/// a plain named flush, the entry's file name for its own named
/// flush, and `reason unknown` for its close.
fn flush_message_text(ctx: FlushCtx, name: &str, text: &str) -> String {
    match ctx {
        FlushCtx::Finish | FlushCtx::Close => format!("flush to \"{name}\" failed: {text}"),
        FlushCtx::FflushNamed => format!("fflush: cannot flush file `{name}': {text}"),
        FlushCtx::FflushAll | FlushCtx::BeforeSystem | FlushCtx::PipeOpen => format!("file flush of `{name}' failed: {text}"),
    }
}

fn flush_message(ctx: FlushCtx, name: &str, e: &io::Error) -> String {
    flush_message_text(ctx, name, &os_error_text(e))
}

/// How gawk words a failed flush of the pipe `name` in `ctx`: as a
/// file's in a named `fflush`, `close` and finalisation, but a pipe
/// flush in the flush of everything `fflush()`, `system()` and
/// opening a pipe do first, where a file is a file flush.
fn pipe_flush_message(ctx: FlushCtx, name: &str, e: &io::Error) -> String {
    match ctx {
        FlushCtx::FflushAll | FlushCtx::BeforeSystem | FlushCtx::PipeOpen => {
            format!("pipe flush of `{name}' failed: {}", os_error_text(e))
        }
        FlushCtx::Finish | FlushCtx::Close | FlushCtx::FflushNamed => flush_message(ctx, name, e),
    }
}

/// How gawk words a failed flush of plain standard output, as a
/// fatal message. As a nonfatal warning, and at the end of the
/// program, it is `error writing standard output: ...` instead (see
/// [`stdout_warning`]).
fn stdout_flush_message(e: &io::Error) -> String {
    format!("fflush: cannot flush standard output: {}", os_error_text(e))
}

/// The warning for a failed flush of plain standard output.
fn stdout_warning(e: &io::Error) -> String {
    stdout_warning_text(&os_error_text(e))
}

fn stdout_warning_text(text: &str) -> String {
    format!("error writing standard output: {text}")
}

/// How gawk words a failed `print` or `printf` to `name`: both with
/// a colon, differing only in the verb.
fn print_message_text(printf: bool, name: &str, text: &str) -> String {
    let verb = if printf { "printf" } else { "print" };
    format!("{verb} to \"{name}\" failed: {text}")
}

fn print_message(printf: bool, name: &str, e: &io::Error) -> String {
    print_message_text(printf, name, &os_error_text(e))
}

/// How one flush went. A broken pipe on standard output is not
/// an outcome here: an explicit flush of everything or of plain
/// output dies with status 141 where it stands, and an entry's
/// named flush or close is fatal, so neither defers.
enum FlushOutcome {
    Ok,
    Nonfatal,
    Fatal(String),
}

/// How flushing everything went, short of a fatal.
#[derive(Default)]
struct FlushAllOutcome {
    nonfatal: bool,
}

/// What finalisation found (see `Interp::finish_inner`).
#[derive(Default)]
struct FinishOutcome {
    /// A fatal flush finalisation itself met, worded for the end.
    new_fatal: Option<String>,
}

/// Whether `name` is standard input as a `getline` source or a
/// main input operand: `-`, `/dev/stdin` and `/dev/fd/0` are one
/// logical stream over the shared [`Interp::stdin`] reader, each
/// name keeping its own entry and its own read-error state (#36).
fn is_stdin_name(name: &str) -> bool {
    matches!(name, "-" | "/dev/stdin" | "/dev/fd/0")
}

/// A `getline` source other than the main input. A `None` reader
/// is standard input (see [`is_stdin_name`]): a logical entry of
/// its literal name over the one shared [`Interp::stdin`] reader,
/// so `close`/`fflush` resolve it like any other entry. Closing
/// such an entry closes standard input itself: the shared reader
/// is at its end from then on, for every name and the main input,
/// as gawk has it.
struct Input {
    reader: Option<Reader>,
    /// For a command's output, not a file's (`fflush` words it a pipe): the wait for its status.
    command: Option<Wait>,
    /// A read error was reported for this entry: the next
    /// `getline` of the same name is EOF 0 with `ERRNO` standing,
    /// as gawk's stream error indicator has it (#36). Another
    /// name over the same stream still meets the error itself.
    failed: bool,
}

impl Input {
    /// An open file or device. @param src: what is read. @param chars: what a character is.
    fn of(src: impl Read + 'static, chars: Chars) -> Self {
        Input { reader: Some(Reader::new(src, chars)), command: None, failed: false }
    }

    /// Closes it and gives a command's status, once that has ended: it meets a broken pipe if it still writes.
    fn close(self) -> f64 {
        drop(self.reader);
        self.command.map_or(0.0, |wait| wait().map_or(-1.0, f64::from))
    }
}

/// Where the main input is.
enum Main {
    Stdin,
    File(Reader),
    /// A read error ended this file, but its `ENDFILE` rules have
    /// not run yet: they run when the next main record is asked
    /// for, before the next operand opens, as gawk orders a plain
    /// `getline` error against its `ENDFILE` (#36).
    Ended,
}

/// Which lines of the main input the rules look at.
enum Wanted<'p> {
    All,
    Some {
        /// Each finds lines by what is in them; these are the ones that all of them find.
        lines: Vec<LineSearch>,
        /// Conditions that hold only for the others, by their numbers.
        numbers: Vec<&'p Expr>,
        /// The regular expression that all found by what is in them match.
        only: Option<usize>,
        /// Whether these are the lines that the only rule is for, and no others.
        is_all: bool,
    },
}

/// What reads the main input. @param main: what that is. @param stdin: the reader of the standard input.
const fn main_reader<'a>(main: &'a mut Option<Main>, stdin: &'a mut Option<Reader>) -> Option<&'a mut Reader> {
    match main {
        Some(Main::File(reader)) => Some(reader),
        Some(Main::Stdin) => stdin.as_mut(),
        _ => None,
    }
}

/// The constant expressions of which one has to match for a condition to hold, if there are such; else nothing. It does nothing before it looks for them. @param e: the condition.
fn needs(e: &Expr) -> Option<Vec<usize>> {
    match e {
        Expr::Regex(id) => Some(vec![*id]),
        Expr::Group(inner) => needs(inner),
        Expr::And(first, _) => needs(first),
        Expr::Or(first, second) => Some([needs(first)?, needs(second)?].concat()),
        Expr::Match(false, text, pattern) => match (&**text, &**pattern) {
            (Expr::Field(field), Expr::Regex(id)) if matches!(**field, Expr::Num(0.0)) => Some(vec![*id]),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a condition asks for nothing but constant expressions, so that [`needs`] tells all of it. @param e: the condition.
fn is_by_text(e: &Expr) -> bool {
    match e {
        Expr::Group(inner) => is_by_text(inner),
        Expr::Or(first, second) => is_by_text(first) && is_by_text(second),
        Expr::Regex(_) | Expr::Match(..) => needs(e).is_some(),
        _ => false,
    }
}

/// Takes a condition apart into what has to hold, from the left, as far as each part before it is [`is_by_text`]. @param e: the condition. @param parts: gets for each the expressions of which one has to match. @returns whether that is all of it.
fn demands(e: &Expr, parts: &mut Vec<Vec<usize>>) -> bool {
    match e {
        Expr::Group(inner) => demands(inner, parts),
        Expr::And(first, second) => demands(first, parts) && demands(second, parts),
        _ => {
            parts.extend(needs(e));
            is_by_text(e)
        }
    }
}

/// Whether a condition holds only for some record numbers, and does nothing before it looks at them. @param e: the condition.
fn is_by_number(e: &Expr) -> bool {
    match e {
        Expr::Group(inner) => is_by_number(inner),
        Expr::And(first, _) => is_by_number(first),
        Expr::Or(first, second) => is_by_number(first) && is_by_number(second),
        Expr::Cmp(op, first, second) => {
            let is_count = |e: &Expr| matches!(e, Expr::Var(Var::Global(NR | FNR)));
            *op != CmpOp::Ne
                && is_count(first) != is_count(second)
                && [first, second].iter().all(|e| matches!(***e, Expr::Num(_) | Expr::Var(_)))
        }
        _ => false,
    }
}

/// How asking for the next main record went, short of a fatal in
/// `BEGINFILE`/`ENDFILE` or a cannot-open operand.
enum MainNext {
    Record,
    /// No operand is left.
    Eof,
    /// Reading the current file failed; `ERRNO` is already set
    /// and the file stands [`Main::Ended`]. Plain `getline`
    /// returns -1 for it; the main loop ends the file and moves
    /// on when `ENDFILE` rules stand, and is fatal without them.
    ReadError(String, io::Error),
}

/// How opening the next main input file went, kept apart from `ERRNO`
/// (which `BEGINFILE` may change) so the cannot-open fatal and the
/// directory warning after `BEGINFILE` rest on the saved result (#20).
enum Opened {
    Yes,
    Directory,
    Failed(io::Error),
}

/// gawk's `random()` (its `support/random.c`): the BSD generator with 63
/// words of state, behind a 512-entry shuffle buffer (Bays and Durham).
struct Random {
    state: [u32; 63],
    f: usize,
    r: usize,
    /// The shuffle buffer, filled again on the first draw after a seed.
    shuffle: [u32; SHUFFLE_MAX],
    /// The last value drawn, which picks the next buffer slot.
    s: u32,
    shuffle_init: bool,
}

/// Entries in gawk's shuffle buffer.
const SHUFFLE_MAX: usize = 512;

/// `(7^5 * x) mod (2^31 - 1)` as gawk's `good_rand` computes it, in 32 bits.
fn good_rand(x: i32) -> u32 {
    let x = if x == 0 { 123_459_876 } else { x };
    let hi = x / 127_773;
    let lo = x % 127_773;
    let x = 16807 * lo - 2836 * hi;
    (if x < 0 { x + 0x7fff_ffff } else { x }) as u32
}

impl Random {
    fn new(seed: u32) -> Random {
        let mut r = Random { state: [0; 63], f: 1, r: 0, shuffle: [0; SHUFFLE_MAX], s: 0xcafe_feed, shuffle_init: true };
        r.seed(seed);
        r
    }

    /// gawk's `srandom`: the state from `seed`, then 630 draws.
    fn seed(&mut self, seed: u32) {
        self.shuffle_init = true;
        self.state[0] = seed;
        for i in 1..63 {
            self.state[i] = good_rand(self.state[i - 1] as i32);
        }
        self.f = 1;
        self.r = 0;
        for _ in 0..630 {
            self.next();
        }
    }

    /// gawk's `random_old`: the generator itself, 31 bits.
    fn next_old(&mut self) -> u32 {
        self.state[self.f] = self.state[self.f].wrapping_add(self.state[self.r]);
        let i = (self.state[self.f] >> 1) & 0x7fff_ffff;
        self.f += 1;
        if self.f >= 63 {
            self.f = 0;
            self.r += 1;
        } else {
            self.r += 1;
            if self.r >= 63 {
                self.r = 0;
            }
        }
        i
    }

    /// gawk's `random`: a draw through the shuffle buffer.
    fn next(&mut self) -> u32 {
        if self.shuffle_init {
            let mut shuffle = [0; SHUFFLE_MAX];
            for slot in &mut shuffle {
                *slot = self.next_old();
            }
            self.shuffle = shuffle;
            self.s = self.next_old();
            self.shuffle_init = false;
        }
        let r = self.next_old();
        let k = self.s as usize & (SHUFFLE_MAX - 1);
        self.s = self.shuffle[k];
        self.shuffle[k] = r;
        self.s
    }

    /// gawk's `rand()`.
    fn rand(&mut self) -> f64 {
        let divisor = f64::from(0x7fff_ffffu32) + 1.0;
        loop {
            let d1 = f64::from(self.next());
            let d2 = f64::from(self.next());
            let v = 0.5 + ((d1 / divisor + d2) / divisor) - 0.5;
            if v != 1.0 {
                return v;
            }
        }
    }
}

/// The running program.
pub(super) struct Interp<'p> {
    prog: &'p Program,
    host: &'p Host<'p>,
    globals: Vec<Cell>,
    /// The parameters of the functions that run, one after the other.
    locals: Vec<Cell>,
    /// Where those of the innermost one start.
    base: usize,
    /// The function each frame belongs to.
    calls: Vec<usize>,
    /// Which parameters of each function are arrays.
    array_params: Vec<Vec<bool>>,
    /// The current record's text, in a buffer the next one uses again.
    record: String,
    /// `$0` as the program had it, while the record stays as it is: a long one is copied out once.
    whole: Option<Text>,
    /// What `getline` reads a record into that is not to be `$0`.
    incoming: String,
    /// Whether `RT` still holds the newline that ended a record.
    is_rt_newline: bool,
    /// Buffers to use again, all empty.
    rooms: Vec<String>,
    /// As [`Self::rooms`], for the values `printf` writes.
    value_rooms: Vec<Vec<Value>>,
    fields: Vec<Field>,
    split_done: bool,
    /// Where a stopped split resumes: the byte after the last field it
    /// found, so `ensure_split_upto` only scans the record as far as the
    /// field asked for (F23). Only a span split stops part-way, and only
    /// `ensure_split` or a further `ensure_split_upto` reads it.
    split_pos: usize,
    /// Fields changed: `$0` must be rebuilt.
    dirty: bool,
    nf: usize,
    record_split: Split,
    /// A variable `record_split` and `paragraph` are made from was assigned since.
    split_stale: bool,
    field_mode: FieldMode,
    csv: bool,
    paragraph: bool,
    nr: f64,
    fnr: f64,
    /// Whether `IGNORECASE` holds.
    icase: bool,
    /// Which lines have to be looked at one by one, with the `IGNORECASE` it was found out for.
    wanted: Option<(bool, Wanted<'p>)>,
    /// A constant regular expression that the record as it was read is known to match, and `IGNORECASE` then.
    known: Option<(usize, bool)>,
    /// Where the record stands in the main reader's buffer, as long as it is what stands there.
    line: Option<Line>,
    /// Whether it is only there.
    is_unread: bool,
    /// Whether the record is known to be one that the only rule is for.
    is_told: bool,
    turns: Turns,
    /// The program's constant expressions by their numbers, each with the `IGNORECASE` it was compiled for.
    constants: Vec<Option<(bool, RegexRef)>>,
    regexes: HashMap<(Text, bool), RegexRef>,
    /// The expression last made from a value, as in `regexes`.
    last_regex: Option<(Text, bool, RegexRef)>,
    /// The formats `printf` and `sprintf` used last.
    formats: Vec<(Text, Rc<Format>)>,
    /// How `RS` ends records; nothing when it must be read again.
    record_end: Option<Rs>,
    outputs: Vec<OutEntry>,
    inputs: Vec<InEntry>,
    /// The next global opening sequence for a redirection entry
    /// (see [`OutEntry::seq`]).
    redirect_seq: u64,
    stdin: Option<Reader>,
    main: Option<Main>,
    argi: usize,
    any_file: bool,
    ranges: Vec<bool>,
    seed: f64,
    random: Random,
    /// The one physical standard-output buffer, shared by plain
    /// output and every standard-output entry: a print through
    /// either side appends here and flushes nothing else, so a
    /// successful print does no `PROCINFO` lookup and allocates
    /// nothing new per record (F23 hot path).
    out: OutBuf,
    /// The shared stream's unresolved error indicator, if a write
    /// or flush has met the device and failed. While it stands
    /// the buffer is empty; the next write through a side whose
    /// policy stands clears it, and one whose policy does not is
    /// fatal `reason unknown`.
    out_fault: bool,
    err: Box<dyn Write>,
    /// Standard error's shared error indicator, as
    /// [`Interp::out_fault`] for the write-through stream: a
    /// fault met through one entry name stands for the other
    /// until a write whose policy stands clears it.
    err_fault: bool,
    finder: RefCell<LastFinder>,
    /// What the function that ran `return` last gives.
    returned: Value,
    pub(super) exit_code: i32,
    /// An `exit` with a code ran: a failed final flush of standard
    /// output warns but does not replace that code.
    exit_explicit: bool,
    /// `finish` has run: its errors were reported once already.
    finished: bool,
    /// The fatal message being returned is finalisation's, so its
    /// prefix carries no program location, only the input file and
    /// record when one was read.
    unlocated_fatal: bool,
    /// The statement running, for messages.
    at: Option<usize>,
    /// Standard output died on a broken pipe where it stood, or
    /// at finalisation: status 141, no message, no `END` rules.
    broken: bool,
    /// The broken pipe was met in the statement, not at
    /// finalisation: the program died there, so no later
    /// statement or `END` rule runs and finalisation flushes
    /// no file, but pipes already open still run there.
    dead_broken: bool,
}

impl<'p> Interp<'p> {
    /// An interpreter that has read nothing yet.
    /// @param prog: the program; @param host: what it reaches outside itself; @param out: standard output; @param err: standard error; @param csv: whether `--csv` was given.
    pub(super) fn new(prog: &'p Program, host: &'p Host<'p>, out: Box<dyn Write>, err: Box<dyn Write>, csv: bool) -> Interp<'p> {
        let mut globals = vec![Cell::Uninit; prog.globals.len()];
        let s = |t: &str| Cell::Val(Value::str(t));
        globals[FS] = s(" ");
        globals[OFS] = s(" ");
        globals[ORS] = s("\n");
        globals[RS] = s("\n");
        globals[FILENAME] = s("");
        globals[SUBSEP] = s("\x1c");
        globals[RSTART] = Cell::Val(Value::Num(0.0));
        globals[RLENGTH] = Cell::Val(Value::Num(-1.0));
        globals[CONVFMT] = s("%.6g");
        globals[OFMT] = s("%.6g");
        globals[RT] = s("");
        globals[IGNORECASE] = Cell::Val(Value::Num(0.0));
        globals[FIELDWIDTHS] = s("");
        globals[FPAT] = s("[^[:space:]]+");
        globals[ERRNO] = s("");
        let mut env = Array::default();
        for (k, v) in &host.env {
            env.set(k.as_str(), Value::input(v));
        }
        globals[ENVIRON] = Cell::Arr(Rc::new(RefCell::new(env)));
        let mut info = Array::default();
        info.set("version", Value::str("5.4.2"));
        info.set("FS", Value::str("FS"));
        globals[PROCINFO] = Cell::Arr(Rc::new(RefCell::new(info)));
        globals[ARGV] = Cell::Arr(Rc::new(RefCell::new(Array::default())));
        globals[ARGC] = Cell::Val(Value::Num(0.0));
        Interp {
            prog,
            host,
            globals,
            locals: Vec::new(),
            base: 0,
            calls: Vec::new(),
            array_params: array_params(prog),
            record: String::new(),
            whole: None,
            incoming: String::new(),
            is_rt_newline: false,
            rooms: Vec::new(),
            value_rooms: Vec::new(),
            fields: Vec::new(),
            split_done: true,
            split_pos: 0,
            dirty: false,
            nf: 0,
            record_split: Split::Default,
            split_stale: true,
            field_mode: FieldMode::Fs,
            csv,
            paragraph: false,
            nr: 0.0,
            fnr: 0.0,
            icase: false,
            wanted: None,
            known: None,
            line: None,
            is_unread: false,
            is_told: false,
            turns: Turns::default(),
            constants: vec![None; prog.regexes.len()],
            regexes: HashMap::new(),
            last_regex: None,
            formats: Vec::new(),
            record_end: None,
            outputs: Vec::new(),
            inputs: Vec::new(),
            redirect_seq: 0,
            stdin: None,
            main: None,
            argi: 1,
            any_file: false,
            ranges: vec![false; prog.rules.len()],
            // gawk's seed before any `srand`.
            seed: 1.0,
            random: Random::new(1),
            out: OutBuf::new(out),
            out_fault: false,
            err,
            err_fault: false,
            finder: RefCell::default(),
            returned: Value::Uninit,
            exit_code: 0,
            exit_explicit: false,
            finished: false,
            unlocated_fatal: false,
            at: None,
            broken: false,
            dead_broken: false,
        }
    }

    /// Sets `ARGV` and `ARGC`.
    /// @param args: the name of the program and its operands.
    pub(super) fn set_args(&mut self, args: &[String]) {
        let argv = self.array_of(ARGV);
        let mut argv = argv.borrow_mut();
        for (i, a) in args.iter().enumerate() {
            argv.set(Key::Int(i as i64), Value::input(a));
        }
        self.globals[ARGC] = Cell::Val(Value::Num(args.len() as f64));
    }

    fn array_of(&self, slot: usize) -> ArrayRef {
        match &self.globals[slot] {
            Cell::Arr(a) => a.clone(),
            _ => Rc::new(RefCell::new(Array::default())),
        }
    }

    /// A `-v` or command-line assignment. @param name: the variable. @param value: its text as written.
    pub(super) fn assign_text(&mut self, name: &str, value: &str) -> R<()> {
        let Some(slot) = self.prog.globals.iter().position(|g| g == name) else {
            return Ok(());
        };
        self.set_var(Var::Global(slot), Value::input(super::lex::Lexer::unescape(value)))
    }

    /// A global variable's text. @param slot: which.
    fn gstr(&self, slot: usize) -> Text {
        match &self.globals[slot] {
            Cell::Val(v) => v.text("%.6g"),
            _ => Text::default(),
        }
    }

    /// Adds a global variable's text to a text. @param slot: which. @param out: the text so far.
    #[inline]
    fn push_global(&self, slot: usize, out: &mut String) {
        if let Cell::Val(Value::Str(text) | Value::Input(text)) = &self.globals[slot] {
            out.push_str(text);
        } else {
            out.push_str(&self.gstr(slot));
        }
    }

    /// Adds a value to a text. @param value: it. @param fmt: the variable that says how a number that is not whole is written. @param out: the text so far.
    #[inline]
    fn push(&self, value: Look<'_>, fmt: usize, out: &mut String) {
        match value {
            Look::Uninit => {}
            Look::Num(n) => {
                if !push_if_whole(out, n) {
                    push_num(out, n, &self.gstr(fmt));
                }
            }
            Look::Str(text) | Look::Input(text) => out.push_str(text),
        }
    }

    /// A value as text that is only read. @param value: it. @param room: where a number is written.
    #[inline]
    fn read<'a>(&self, value: Look<'a>, room: &'a mut String) -> &'a str {
        match value {
            Look::Str(text) | Look::Input(text) => text,
            Look::Uninit => "",
            Look::Num(_) => {
                self.push(value, CONVFMT, room);
                room
            }
        }
    }

    fn convfmt(&self) -> Text {
        self.gstr(CONVFMT)
    }

    /// Whether the variable `slot` is the empty string, as [`Self::gstr`]
    /// would give it (a number never converts to ""), without copying it.
    fn is_empty_text(&self, slot: usize) -> bool {
        match &self.globals[slot] {
            Cell::Val(Value::Str(s) | Value::Input(s)) => s.is_empty(),
            Cell::Val(Value::Num(_)) => false,
            _ => true,
        }
    }

    /// A value's text, a number's through `CONVFMT`. @param v: the value.
    fn text(&self, v: &Value) -> Text {
        match v {
            Value::Num(_) => v.text(&self.convfmt()),
            _ => v.text(""),
        }
    }

    /// An empty buffer, to be given back with [`Self::give`].
    fn room(&mut self) -> String {
        self.rooms.pop().unwrap_or_default()
    }

    /// Takes back a buffer from [`Self::room`]. @param room: the buffer.
    fn give(&mut self, mut room: String) {
        room.clear();
        self.rooms.push(room);
    }

    fn var_name(&self, v: Var) -> String {
        match v {
            Var::Global(i) => self.prog.globals[i].clone(),
            Var::Local(i) => {
                let f = self.calls.last().copied().unwrap_or(0);
                self.prog.funcs.get(f).and_then(|f| f.params.get(i).cloned()).unwrap_or_default()
            }
        }
    }

    /// Where a variable is kept. @param v: the variable.
    #[inline]
    fn cell(&mut self, v: Var) -> &mut Cell {
        match v {
            Var::Global(i) => &mut self.globals[i],
            Var::Local(i) => &mut self.locals[self.base + i],
        }
    }

    /// As [`Self::cell`], to be read. @param v: the variable.
    #[inline]
    fn cell_ref(&self, v: Var) -> &Cell {
        match v {
            Var::Global(i) => &self.globals[i],
            Var::Local(i) => &self.locals[self.base + i],
        }
    }

    /// The fatal error of a variable that is an array where a value is wanted. @param v: the variable.
    #[cold]
    fn is_array<T>(&self, v: Var) -> R<T> {
        fatal(format!("attempt to use array `{}' in a scalar context", self.var_name(v)))
    }

    /// Makes ready the value of a variable that [`Self::look`] is to see. @param v: the variable.
    #[inline]
    fn see_var(&mut self, v: Var) -> R<()> {
        if v == Var::Global(NF) {
            return self.ensure_split();
        }
        if matches!(self.cell_ref(v), Cell::Arr(_)) { self.is_array(v) } else { Ok(()) }
    }

    /// The expression as something [`Self::look`] can see, made ready for it: its field is split off, `$0` put together.
    /// Nothing for an expression that has to be worked out. @param e: the expression.
    fn see<'e>(&mut self, e: &'e Expr) -> R<Option<Seen<'e>>> {
        Ok(Some(match e {
            Expr::Num(n) => Seen::Num(*n),
            Expr::Str(s) => Seen::Str(s),
            Expr::Var(v) => {
                self.see_var(*v)?;
                Seen::Var(*v)
            }
            Expr::Field(index) => {
                let n = match &**index {
                    Expr::Num(n) if *n >= 0.0 => *n as usize,
                    Expr::Var(_) => self.field_index(index)?,
                    _ => return Ok(None),
                };
                self.see_field(n)?;
                Seen::Field(n)
            }
            Expr::Group(inner) => return self.see(inner),
            Expr::Deep(inner) => return stack::with_room(|| self.see(inner)),
            _ => return Ok(None),
        }))
    }

    /// Makes field `n` ready for [`Self::look`]. @param n: which, 0 for the record.
    #[inline]
    fn see_field(&mut self, n: usize) -> R<()> {
        if n == 0 {
            self.rebuild();
            return Ok(());
        }
        self.ensure_split_upto(n)
    }

    /// The value of what [`Self::see`] just gave, where it lies. @param seen: what it gave.
    #[inline]
    fn look<'a>(&'a self, seen: Seen<'a>) -> Look<'a> {
        match seen {
            Seen::Num(n) => Look::Num(n),
            Seen::Str(s) => Look::Str(s),
            Seen::Var(Var::Global(NF)) => Look::Num(self.nf as f64),
            Seen::Var(Var::Global(NR)) => Look::Num(self.nr),
            Seen::Var(Var::Global(FNR)) => Look::Num(self.fnr),
            Seen::Var(v) => match self.cell_ref(v) {
                Cell::Val(value) => value.look(),
                _ => Look::Uninit,
            },
            Seen::Field(0) => Look::Input(&self.record),
            Seen::Field(n) => match self.fields.get(n - 1) {
                Some(Field::At(start, end)) => Look::Input(&self.record[*start..*end]),
                Some(Field::Val(value)) => value.look(),
                None => Look::Uninit,
            },
        }
    }

    /// A variable's value. @param v: the variable.
    fn get_var(&mut self, v: Var) -> R<Value> {
        self.see_var(v)?;
        Ok(match v {
            Var::Global(NF) => Value::Num(self.nf as f64),
            Var::Global(NR) => Value::Num(self.nr),
            Var::Global(FNR) => Value::Num(self.fnr),
            _ => match self.cell_ref(v) {
                Cell::Val(value) => value.clone(),
                _ => Value::Uninit,
            },
        })
    }

    /// Assigns a variable. One that says how input is read marks what was made from it as stale.
    /// @param v: the variable. @param value: its new value.
    fn set_var(&mut self, v: Var, value: Value) -> R<()> {
        if let Var::Global(slot) = v
            && slot < SPECIALS.len()
        {
            match slot {
                NF => return self.set_nf(value.num()),
                NR => {
                    self.nr = value.num().trunc();
                    return Ok(());
                }
                FNR => {
                    self.fnr = value.num().trunc();
                    return Ok(());
                }
                FS => (self.field_mode, self.split_stale) = (FieldMode::Fs, true),
                FIELDWIDTHS => (self.field_mode, self.split_stale) = (FieldMode::Widths, true),
                FPAT => (self.field_mode, self.split_stale) = (FieldMode::Fpat, true),
                RS => (self.record_end, self.split_stale) = (None, true),
                RT => self.is_rt_newline = false,
                IGNORECASE => (self.icase, self.record_end) = (value.truthy(), None),
                _ => {}
            }
        }
        if matches!(self.cell_ref(v), Cell::Arr(_)) {
            return self.is_array(v);
        }
        *self.cell(v) = Cell::Val(value);
        Ok(())
    }

    /// Assigns a number to a variable. @param v: the variable. @param n: the number.
    #[inline]
    fn set_num(&mut self, v: Var, n: f64) -> R<()> {
        if let Some(held) = self.held(v) {
            *held = n;
            return Ok(());
        }
        self.set_var(v, Value::Num(n))
    }

    fn array(&mut self, v: Var) -> R<ArrayRef> {
        match self.cell(v) {
            Cell::Arr(a) => Ok(a.clone()),
            Cell::Uninit => {
                let a: ArrayRef = Rc::default();
                *self.cell(v) = Cell::Arr(a.clone());
                Ok(a)
            }
            Cell::Val(_) => fatal(format!("attempt to use scalar `{}' as an array", self.var_name(v))),
        }
    }

    /// An array argument of a built-in function.
    fn array_arg(&mut self, e: &Expr, func: &str, nth: &str) -> R<ArrayRef> {
        match e {
            Expr::Var(v) => self.array(*v),
            _ => fatal(format!("{func}: {nth} argument is not an array")),
        }
    }

    // Records and fields.

    /// How records split now, from the variables that say so.
    fn split_mode(&self) -> R<Split> {
        if self.csv && self.field_mode == FieldMode::Fs {
            return Ok(Split::Csv);
        }
        Ok(match self.field_mode {
            FieldMode::Widths => {
                let text = self.gstr(FIELDWIDTHS);
                let mut widths = Vec::new();
                for w in text.split_whitespace() {
                    let w = w.rsplit(':').next().unwrap_or(w);
                    match w.parse::<usize>() {
                        Ok(n) => widths.push(n),
                        Err(_) if w == "*" => widths.push(usize::MAX),
                        Err(_) => return fatal(format!("invalid FIELDWIDTHS value, for field {}, near `{w}'", widths.len() + 1)),
                    }
                }
                Split::Widths(widths)
            }
            FieldMode::Fpat => Split::Fpat(self.gstr(FPAT)),
            FieldMode::Fs => fs_split(&self.gstr(FS)),
        })
    }

    /// Makes `text` the record. @param text: the new `$0`.
    fn set_record(&mut self, text: Text) -> R<()> {
        self.record.clear();
        self.record.push_str(&text);
        self.start_record()?;
        self.whole = text.is_shared().then_some(text);
        Ok(())
    }

    /// Assigns `RT`, unless it is the newline it was. @param ended: what ended the record.
    #[inline]
    fn note_end(&mut self, ended: Ended) {
        let text = match ended {
            Ended::Newline if self.is_rt_newline => return,
            Ended::Newline => Text::from("\n"),
            Ended::By(text) => text,
        };
        self.is_rt_newline = *text == *"\n";
        self.globals[RT] = Cell::Val(Value::Str(text));
    }

    /// Forgets the old record's fields. They name places in the old text, so they go now, not when the split runs: a stopped split
    /// resumes into this same vector, and must not find the old fields in it.
    #[inline]
    fn start_record(&mut self) -> R<()> {
        self.whole = None;
        self.split_done = false;
        self.split_pos = 0;
        self.dirty = false;
        self.known = None;
        self.line = None;
        (self.is_unread, self.is_told) = (false, false);
        self.fields.clear();
        if self.split_stale {
            self.record_split = self.split_mode()?;
            self.paragraph = self.is_empty_text(RS);
            self.split_stale = false;
        }
        Ok(())
    }

    /// Splits the record whole, so that `NF` is known.
    #[inline]
    fn ensure_split(&mut self) -> R<()> {
        if self.split_done { Ok(()) } else { self.split_to(usize::MAX) }
    }

    /// Splits the record's fields up to `n` (from 1) and no further: a sum over `$11` does not pay for fields 12 and 13. `NF` stays unknown until a full split ([`Self::ensure_split`]), so nothing here reads `self.nf`; a field past the end is 0 only once `fields.len()` shows that the split reached the end of the record.
    /// @param n: the last field wanted.
    #[inline]
    fn ensure_split_upto(&mut self, n: usize) -> R<()> {
        if self.split_done || self.fields.len() >= n { Ok(()) } else { self.split_to(n) }
    }

    /// Splits off fields until there are `n`, or all of them where the split is not one that can stop part-way.
    /// @param n: how many fields are wanted.
    fn split_to(&mut self, n: usize) -> R<()> {
        let fields = &mut self.fields;
        let done = split_spans(&self.record, self.split_pos, &self.record_split, self.paragraph, |start, end| {
            fields.push(Field::At(start, end));
            fields.len() < n
        });
        if let Some((false, next)) = done {
            self.split_pos = next;
            return Ok(());
        }
        if done.is_none() {
            let record = std::mem::take(&mut self.record);
            let mode = self.record_split.clone();
            let split = self.split_text(&record, &mode, self.paragraph, false);
            self.record = record;
            self.fields.extend(split?.0.into_iter().map(|t| Field::Val(Value::Input(t))));
        }
        self.nf = self.fields.len();
        self.split_done = true;
        self.split_pos = 0;
        Ok(())
    }

    /// Field `i` (from 0) as a value; one long enough to be shared is made from its place in the record once.
    /// @param i: which field.
    fn field(&mut self, i: usize) -> Value {
        let text = match &self.fields[i] {
            Field::At(start, end) => Text::from(&self.record[*start..*end]),
            Field::Val(v) => return v.clone(),
        };
        if text.is_shared() {
            self.fields[i] = Field::Val(Value::Input(text.clone()));
        }
        Value::Input(text)
    }

    /// The number an expression is, where that takes no work: a constant, or a variable that holds one. The cells of `NR`, `FNR` and `NF`
    /// hold none: see [`Self::set_var`]. @param e: the expression.
    #[inline]
    fn plain_num(&self, e: &Expr) -> Option<f64> {
        match e {
            Expr::Num(n) => Some(*n),
            Expr::Var(v) if let Cell::Val(Value::Num(n)) = self.cell_ref(*v) => Some(*n),
            Expr::Var(Var::Global(NR)) => Some(self.nr),
            _ => None,
        }
    }

    /// The number a variable holds, to be changed where it is. Nothing for any other variable, nor for one that says how input is read.
    /// @param v: the variable.
    #[inline]
    fn held(&mut self, v: Var) -> Option<&mut f64> {
        match self.cell(v) {
            Cell::Val(Value::Num(held)) if !matches!(v, Var::Global(slot) if slot < SPECIALS.len()) => Some(held),
            _ => None,
        }
    }

    /// An expression as a number, worked out as numbers all the way down: no value is made for a part of it.
    /// @param e: the expression.
    #[inline]
    fn num(&mut self, e: &Expr) -> R<f64> {
        if let Some(n) = self.plain_num(e) { Ok(n) } else { self.work_num(e) }
    }

    /// Does the work of [`Self::num`]. @param e: the expression.
    fn work_num(&mut self, e: &Expr) -> R<f64> {
        Ok(match e {
            Expr::Group(inner) | Expr::Plus(inner) => self.num(inner)?,
            Expr::Deep(inner) => stack::with_room(|| self.num(inner))?,
            Expr::Neg(inner) => -self.num(inner)?,
            Expr::Bin(op, x, y) => {
                let a = self.num(x)?;
                let c = self.num(y)?;
                arith(*op, a, c, false)?
            }
            Expr::Incr { pre, delta, target } => {
                let (old, new) = if let Expr::Var(v) = &**target
                    && let Some(held) = self.held(*v)
                {
                    let old = *held;
                    *held += delta;
                    (old, *held)
                } else {
                    self.change(target, BinOp::Add, &Expr::Num(*delta))?
                };
                if *pre { new } else { old }
            }
            Expr::Builtin(b, args) if b.counts() => self.count(*b, args)?,
            Expr::Assign(Some(op), target, value) => {
                if let Expr::Var(v) = &**target
                    && is_still(value)
                {
                    let by = self.num(value)?;
                    if let Some(held) = self.held(*v) {
                        *held = arith(*op, *held, by, true)?;
                        return Ok(*held);
                    }
                }
                self.change(target, *op, value)?.1
            }
            Expr::Cond(c, yes, no) => {
                let chosen = if self.truth(c)? { yes } else { no };
                self.num(chosen)?
            }
            Expr::Call(f, args) => self.call(*f, args)?.num(),
            Expr::Getline { source, target } => self.getline(source, target.as_deref())?,
            Expr::Regex(_) | Expr::Match(..) | Expr::Cmp(..) | Expr::In(..) | Expr::Not(_) | Expr::And(..) | Expr::Or(..) => {
                f64::from(u8::from(self.truth(e)?))
            }
            Expr::Index(v, keys) => {
                let (array, at) = self.element(*v, keys)?;
                array.borrow().at(at).num()
            }
            _ => match self.see(e)? {
                Some(seen) => self.look(seen).num(),
                None => self.eval(e)?.num(),
            },
        })
    }

    /// An expression as a condition. @param e: the expression.
    #[inline]
    fn truth(&mut self, e: &Expr) -> R<bool> {
        if let Expr::Cmp(op, x, y) = e
            && let Some(a) = self.plain_num(x)
            && let Some(b) = self.plain_num(y)
        {
            return Ok(holds_for(*op, a, b));
        }
        self.work_truth(e)
    }

    /// Does the work of [`Self::truth`]. @param e: the expression.
    fn work_truth(&mut self, e: &Expr) -> R<bool> {
        Ok(match e {
            Expr::Group(inner) => self.truth(inner)?,
            Expr::Deep(inner) => stack::with_room(|| self.truth(inner))?,
            Expr::Not(x) => !self.truth(x)?,
            Expr::And(x, y) => self.truth(x)? && self.truth(y)?,
            Expr::Or(x, y) => self.truth(x)? || self.truth(y)?,
            Expr::Cmp(op, x, y) => self.compare(*op, x, y)?,
            Expr::Match(negated, x, y) => self.matches(x, y)? != *negated,
            Expr::Regex(id) => {
                if let Some(is_match) = self.is_known(*id)? {
                    return Ok(is_match);
                }
                let re = self.constant(*id)?;
                self.rebuild();
                re.borrow_mut().fits(self.record.as_bytes())
            }
            Expr::In(keys, v) => {
                let key = self.key(keys)?;
                let array = self.array(*v)?;
                array.borrow().contains(key.as_ref())
            }
            _ if makes_number(e) => self.num(e)? != 0.0,
            _ => match self.see(e)? {
                Some(seen) => self.look(seen).truthy(),
                None => self.eval(e)?.truthy(),
            },
        })
    }

    /// Writes an expression as text, a number through `CONVFMT`; the parts of a concatenation one after the other.
    /// @param e: the expression. @param out: the text so far.
    fn append(&mut self, e: &Expr, out: &mut String) -> R<()> {
        match e {
            Expr::Concat(x, y) => {
                self.append(x, out)?;
                self.append(y, out)
            }
            Expr::Group(inner) => self.append(inner, out),
            Expr::Deep(inner) => stack::with_room(|| self.append(inner, out)),
            _ => self.append_value(e, CONVFMT, out),
        }
    }

    /// Writes an expression's value as text. @param e: the expression. @param fmt: the variable a number goes through. @param out: the text so far.
    fn append_value(&mut self, e: &Expr, fmt: usize, out: &mut String) -> R<()> {
        if let Some(seen) = self.see(e)? {
            self.push(self.look(seen), fmt, out);
            return Ok(());
        }
        match e {
            Expr::Index(v, keys) => {
                let (array, at) = self.element(*v, keys)?;
                self.push(array.borrow().at(at).look(), fmt, out);
            }
            Expr::Builtin(Builtin::Substr, args) => {
                let part = self.part(args)?;
                let mut room = String::new();
                out.push_str(self.read_part(&part, &mut room));
            }
            _ if makes_number(e) => {
                let n = self.num(e)?;
                self.push(Look::Num(n), fmt, out);
            }
            _ => {
                let value = self.eval(e)?;
                self.push(value.look(), fmt, out);
            }
        }
        Ok(())
    }

    /// Changes a target by a number: `+=` and its like, `++` and `--`. Gives what it was and what it is.
    /// @param target: what is changed. @param op: how. @param by: the number.
    fn change(&mut self, target: &Expr, op: BinOp, by: &Expr) -> R<(f64, f64)> {
        match target {
            Expr::Group(inner) => self.change(inner, op, by),
            Expr::Deep(inner) => stack::with_room(|| self.change(inner, op, by)),
            Expr::Var(v) => {
                let old = self.num(target)?;
                let new = arith(op, old, self.num(by)?, true)?;
                self.set_num(*v, new)?;
                Ok((old, new))
            }
            Expr::Index(v, keys) => {
                let (array, at) = self.element(*v, keys)?;
                let old = array.borrow().at(at).num();
                if is_still(by) {
                    let new = arith(op, old, self.num(by)?, true)?;
                    *array.borrow_mut().at_mut(at) = Value::Num(new);
                    return Ok((old, new));
                }
                let key = array.borrow().key(at).clone();
                let new = arith(op, old, self.num(by)?, true)?;
                array.borrow_mut().set(key, Value::Num(new));
                Ok((old, new))
            }
            _ => {
                let place = self.place(target)?;
                let old = self.get_place(&place)?.num();
                let new = arith(op, old, self.num(by)?, true)?;
                self.set_place(place, Value::Num(new))?;
                Ok((old, new))
            }
        }
    }

    /// Assigns to a target. @param target: what is assigned. @param value: its new value.
    fn assign(&mut self, target: &Expr, value: &Expr) -> R<()> {
        if let Expr::Var(v) = target {
            if makes_number(value) {
                let n = self.num(value)?;
                return self.set_num(*v, n);
            }
            let value = self.eval(value)?;
            return self.set_var(*v, value);
        }
        let place = self.place(target)?;
        let value = self.eval(value)?;
        self.set_place(place, value)
    }

    /// The element an expression names, made if it is not there; the place stands until an element is taken out.
    /// @param v: the array. @param keys: its subscripts.
    fn element(&mut self, v: Var, keys: &[Expr]) -> R<(ArrayRef, usize)> {
        if let [only] = keys
            && let Some(seen) = self.see(only)?
        {
            let array = self.array(v)?;
            if let Some(key) = KeyRef::seen(self.look(seen)) {
                let at = array.borrow_mut().slot(key);
                return Ok((array, at));
            }
        }
        let key = self.key(keys)?;
        let array = self.array(v)?;
        let at = array.borrow_mut().slot(key.as_ref());
        Ok((array, at))
    }

    /// Puts `$0` together again from its fields, where one was changed. A record with a changed field was split whole
    /// ([`Self::set_field`] and [`Self::set_nf`] see to it), so `nf` is exact here.
    #[inline]
    fn rebuild(&mut self) {
        if self.dirty {
            self.join_fields();
        }
    }

    /// Does the work of [`Self::rebuild`]; a field that lies in the old record lies in the new one from then on.
    fn join_fields(&mut self) {
        let (ofs, convfmt) = (self.gstr(OFS), self.convfmt());
        let mut made = self.room();
        for (i, field) in self.fields.iter_mut().enumerate() {
            if i > 0 {
                made.push_str(&ofs);
            }
            let from = made.len();
            match field {
                Field::Val(value) => value.look().push(&mut made, &convfmt),
                Field::At(start, end) => {
                    made.push_str(&self.record[*start..*end]);
                    *field = Field::At(from, made.len());
                }
            }
        }
        std::mem::swap(&mut self.record, &mut made);
        self.give(made);
        self.whole = None;
        self.dirty = false;
        self.known = None;
        self.line = None;
    }

    /// A field's value. @param n: which, 0 for the record.
    fn get_field(&mut self, n: usize) -> R<Value> {
        self.see_field(n)?;
        if n > 0 {
            return Ok(if n <= self.fields.len() { self.field(n - 1) } else { Value::Uninit });
        }
        let text = self.whole.clone().unwrap_or_else(|| Text::from(&self.record));
        if text.is_shared() && self.whole.is_none() {
            self.whole = Some(text.clone());
        }
        Ok(Value::Input(text))
    }

    fn set_field(&mut self, n: usize, value: Value) -> R<()> {
        if n == 0 {
            let text = self.text(&value);
            return self.set_record(text);
        }
        self.ensure_split()?;
        if n > self.nf {
            self.fields.resize(n, Field::Val(Value::str("")));
            self.nf = n;
        }
        self.fields[n - 1] = Field::Val(value);
        self.dirty = true;
        Ok(())
    }

    fn set_nf(&mut self, n: f64) -> R<()> {
        self.ensure_split()?;
        if n < 0.0 {
            return fatal("NF set to negative value");
        }
        let n = n as usize;
        self.fields.resize(n, Field::Val(Value::str("")));
        self.nf = n;
        self.dirty = true;
        Ok(())
    }

    /// `text` split as `mode` says; with `seps`, the separators too.
    /// @param text: what is split. @param mode: how. @param paragraph: whether a newline separates too. @param seps: whether they are asked for.
    fn split_text(&mut self, text: &str, mode: &Split, paragraph: bool, seps: bool) -> R<Pieces> {
        let mut fields: Vec<Text> = Vec::new();
        let mut separators: Vec<Text> = Vec::new();
        if text.is_empty() {
            return Ok((fields, separators));
        }
        match mode {
            Split::Default => {
                let blank = |c: char| c == ' ' || c == '\t' || c == '\n';
                let mut start = None;
                let mut sep_start = 0;
                for (i, c) in text.char_indices() {
                    match (blank(c), start) {
                        (false, None) => {
                            if seps {
                                separators.push(Text::from(&text[sep_start..i]));
                            }
                            start = Some(i);
                        }
                        (true, Some(s)) => {
                            fields.push(Text::from(&text[s..i]));
                            start = None;
                            sep_start = i;
                        }
                        _ => {}
                    }
                }
                match start {
                    Some(s) => {
                        fields.push(Text::from(&text[s..]));
                        if seps {
                            separators.push(Text::from(""));
                        }
                    }
                    None if seps => separators.push(Text::from(&text[sep_start..])),
                    None => {}
                }
            }
            Split::Char(c) => {
                // A one-ASCII-character separator is literal: `IGNORECASE`
                // governs a regular-expression separator, not this one, so
                // toggling it can never change (or redo) this split. A
                // separator gawk reaches through its regex path -- a
                // multibyte character, or an ASCII character in paragraph
                // mode, where the separator is `(c)|\n` -- obeys
                // `IGNORECASE` as a regex separator does; those splits are
                // made whole at the first field access and never resumed,
                // so a later toggle cannot redo or duplicate them.
                // Paragraph mode's extra newline separator applies only
                // to the one-ASCII-character case (#19): a multibyte
                // separator splits only where it matches, leaving
                // newlines inside fields, as gawk 5.2.1 does.
                let icase = self.icase && c.is_alphabetic() && (!c.is_ascii() || paragraph);
                let newline = paragraph && c.is_ascii();
                let mut start = 0;
                for (i, ch) in text.char_indices() {
                    let hit = ch == *c || (icase && ch.to_lowercase().eq(c.to_lowercase())) || (newline && ch == '\n');
                    if hit {
                        fields.push(Text::from(&text[start..i]));
                        separators.push(Text::from(&text[i..i + ch.len_utf8()]));
                        start = i + ch.len_utf8();
                    }
                }
                fields.push(Text::from(&text[start..]));
            }
            Split::Each => {
                for (i, c) in text.char_indices() {
                    fields.push(Text::from(&text[i..i + c.len_utf8()]));
                    separators.push(Text::from(""));
                }
            }
            Split::Regex(fs) => {
                // A regexp separator gets no paragraph-mode newline
                // separator (#19): the manual's extra-newline feature
                // applies to a single-character `FS`, not to a regexp,
                // so the pattern is the separator as written.
                let re = self.regex(fs)?;
                let mut start = 0;
                let mut from = 0;
                while from <= text.len() {
                    let Some((s, e)) = find(&re, text, from)? else { break };
                    if s == e {
                        if s >= text.len() {
                            break;
                        }
                        from = s + char_len(text, s);
                        continue;
                    }
                    fields.push(Text::from(&text[start..s]));
                    separators.push(Text::from(&text[s..e]));
                    start = e;
                    from = e;
                }
                fields.push(Text::from(&text[start..]));
            }
            Split::Widths(widths) => {
                let chars: Vec<(usize, char)> = text.char_indices().collect();
                let mut at = 0;
                for &w in widths {
                    if at >= chars.len() {
                        break;
                    }
                    let end = at.saturating_add(w).min(chars.len());
                    let s = chars[at].0;
                    let e = if end == chars.len() { text.len() } else { chars[end].0 };
                    fields.push(Text::from(&text[s..e]));
                    at = end;
                }
            }
            Split::Fpat(pattern) => {
                let re = self.regex(pattern)?;
                let (f, s) = Self::pattern_split(&re, text)?;
                fields = f;
                separators = s;
            }
            Split::Csv => {
                let chars: Vec<char> = text.chars().collect();
                let mut i = 0;
                loop {
                    let mut field = String::new();
                    if chars.get(i) == Some(&'"') {
                        i += 1;
                        while i < chars.len() {
                            if chars[i] == '"' {
                                if chars.get(i + 1) == Some(&'"') {
                                    field.push('"');
                                    i += 2;
                                    continue;
                                }
                                i += 1;
                                break;
                            }
                            field.push(chars[i]);
                            i += 1;
                        }
                    }
                    while i < chars.len() && chars[i] != ',' {
                        field.push(chars[i]);
                        i += 1;
                    }
                    fields.push(Text::from(field));
                    if i >= chars.len() {
                        break;
                    }
                    separators.push(Text::from(","));
                    i += 1;
                }
            }
        }
        Ok((fields, separators))
    }

    /// `patsplit` and `FPAT`: the matches, and the text around them. @param re: the expression. @param text: what is split.
    fn pattern_split(re: &RegexRef, text: &str) -> R<Pieces> {
        let mut fields = Vec::new();
        let mut seps = Vec::new();
        let mut pos = 0;
        let mut last = 0;
        let mut after_nonempty: Option<usize> = None;
        while pos <= text.len() {
            let Some((s, e)) = find(re, text, pos)? else { break };
            if s == e && after_nonempty == Some(s) {
                if s >= text.len() {
                    break;
                }
                pos = s + char_len(text, s);
                continue;
            }
            seps.push(Text::from(&text[last..s]));
            fields.push(Text::from(&text[s..e]));
            last = e;
            if s == e {
                if s >= text.len() {
                    break;
                }
                pos = s + char_len(text, s);
            } else {
                pos = e;
                after_nonempty = Some(e);
            }
        }
        seps.push(Text::from(&text[last..]));
        Ok((fields, seps))
    }

    // Regular expressions.

    /// A regular expression compiled, once for each `IGNORECASE`. @param text: it as written.
    fn regex(&mut self, text: &str) -> R<RegexRef> {
        let icase = self.icase;
        if let Some((made_from, with, re)) = &self.last_regex
            && *with == icase
            && **made_from == *text
        {
            return Ok(re.clone());
        }
        let key = (Text::from(text), icase);
        let re = match self.regexes.get(&key) {
            Some(re) => re.clone(),
            None => {
                let gnu = gnu_text(text);
                let parsed = match gnu_regex::parse_sed(&gnu, Syntax::Extended, icase, false, self.host.chars) {
                    Ok(p) => p,
                    Err(e) => return fatal(format!("{e}: /{text}/")),
                };
                let re = match Regex::new(parsed, gnu.into_bytes(), icase, false) {
                    Ok(r) => Rc::new(RefCell::new(r)),
                    Err(e) => return fatal(format!("{e}: /{text}/")),
                };
                if self.regexes.len() > 1000 {
                    self.regexes.clear();
                }
                self.regexes.insert(key.clone(), re.clone());
                re
            }
        };
        self.last_regex = Some((key.0, icase, re.clone()));
        Ok(re)
    }

    /// Whether the record is known to match a constant regular expression, or not to. @param id: its number. @returns nothing where that is to be tried, for which the record is there.
    #[inline]
    fn is_known(&mut self, id: usize) -> R<Option<bool>> {
        let regex = (id, self.icase);
        if self.dirty {
            return Ok(None);
        }
        if self.known == Some(regex) {
            return Ok(Some(true));
        }
        let Some(line) = self.line else { return Ok(None) };
        match main_reader(&mut self.main, &mut self.stdin).and_then(|reader| reader.told(regex, line)) {
            None => self.find_out(id, line),
            told => Ok(told),
        }
    }

    /// Has a regular expression that is asked for often looked for in many lines at once, for [`Self::is_known`]. @param id: its number. @param line: where the record stands.
    fn find_out(&mut self, id: usize, line: Line) -> R<Option<bool>> {
        let mut found = None;
        let regex = (id, self.icase);
        let Some(reader) = main_reader(&mut self.main, &mut self.stdin) else { return Ok(None) };
        if let Some(at) = reader.fact(regex) {
            if reader.facts[at].lines.is_none() {
                let pattern = self.constant(id)?.borrow().of_lines();
                let lines = pattern.and_then(|pattern| LineSearch::any_of(vec![pattern]));
                let Some(reader) = main_reader(&mut self.main, &mut self.stdin) else { return Ok(None) };
                reader.facts[at].lines = Some(lines);
            }
            found = main_reader(&mut self.main, &mut self.stdin).and_then(|reader| reader.matches(at, line));
        }
        if found.is_none()
            && std::mem::take(&mut self.is_unread)
            && let Some(reader) = main_reader(&mut self.main, &mut self.stdin)
        {
            reader.copy(line, &mut self.record);
        }
        Ok(found)
    }

    /// A constant regular expression of the program. @param id: its number.
    fn constant(&mut self, id: usize) -> R<RegexRef> {
        if let Some((icase, re)) = &self.constants[id]
            && *icase == self.icase
        {
            return Ok(re.clone());
        }
        let prog = self.prog;
        let re = self.regex(&prog.regexes[id])?;
        self.constants[id] = Some((self.icase, re.clone()));
        Ok(re)
    }

    /// The regular expression an argument stands for: a constant, or a
    /// value's text. @param e: the argument.
    fn regex_arg(&mut self, e: &Expr) -> R<RegexRef> {
        match e {
            Expr::Regex(id) => self.constant(*id),
            Expr::Group(inner) => self.regex_arg(inner),
            Expr::Deep(inner) => stack::with_room(|| self.regex_arg(inner)),
            _ => {
                let v = self.eval(e)?;
                let t = self.text(&v);
                self.regex(&t)
            }
        }
    }

    /// Whether a text matches an expression (`~`). @param text: the text. @param pattern: the regular expression.
    fn matches(&mut self, text: &Expr, pattern: &Expr) -> R<bool> {
        let mut room = String::new();
        if is_still(pattern)
            && let Some(seen) = self.see(text)?
        {
            let re = self.regex_arg(pattern)?;
            let hit = re.borrow_mut().fits(self.read(self.look(seen), &mut room).as_bytes());
            return Ok(hit);
        }
        let text = self.eval(text)?;
        let re = self.regex_arg(pattern)?;
        let hit = re.borrow_mut().fits(self.read(text.look(), &mut room).as_bytes());
        Ok(hit)
    }

    // Evaluation.

    /// The key that subscripts name. @param keys: the subscripts.
    fn key(&mut self, keys: &[Expr]) -> R<Key> {
        if let [only] = keys {
            if let Some(seen) = self.see(only)? {
                return Ok(Key::of(self.look(seen), &self.convfmt()));
            }
            let value = self.eval(only)?;
            return Ok(Key::of(value.look(), &self.convfmt()));
        }
        let subsep = self.gstr(SUBSEP);
        let mut text = self.room();
        for (i, key) in keys.iter().enumerate() {
            if i > 0 {
                text.push_str(&subsep);
            }
            self.append(key, &mut text)?;
        }
        let key = Key::from(text.as_str());
        self.give(text);
        Ok(key)
    }

    /// Which field an index names. @param e: the index.
    fn field_index(&mut self, e: &Expr) -> R<usize> {
        let n = self.num(e)?.trunc();
        if n < 0.0 {
            return fatal(format!("attempt to access field {n}"));
        }
        Ok(n as usize)
    }

    /// Where an expression that can be assigned to keeps its value. @param e: it.
    fn place(&mut self, e: &Expr) -> R<Place> {
        match e {
            Expr::Var(v) => Ok(Place::Var(*v)),
            Expr::Field(i) => Ok(Place::Field(self.field_index(i)?)),
            Expr::Index(v, keys) => {
                let key = self.key(keys)?;
                let a = self.array(*v)?;
                Ok(Place::Elem(a, key))
            }
            Expr::Group(inner) => self.place(inner),
            Expr::Deep(inner) => stack::with_room(|| self.place(inner)),
            _ => fatal("attempt to assign to a value that is not a variable"),
        }
    }

    /// What a place holds; an element is made by it. @param p: the place.
    fn get_place(&mut self, p: &Place) -> R<Value> {
        match p {
            Place::Var(v) => self.get_var(*v),
            Place::Field(n) => self.get_field(*n),
            Place::Elem(a, k) => {
                let mut a = a.borrow_mut();
                let at = a.slot(k.as_ref());
                Ok(a.at(at).clone())
            }
        }
    }

    /// Assigns to a place. @param p: the place. @param v: its new value.
    fn set_place(&mut self, p: Place, v: Value) -> R<()> {
        match p {
            Place::Var(var) => self.set_var(var, v),
            Place::Field(n) => self.set_field(n, v),
            Place::Elem(a, k) => {
                a.borrow_mut().set(k, v);
                Ok(())
            }
        }
    }

    /// Compares two expressions, as numbers when both are, else as strings. @param op: how. @param x: the first. @param y: the second.
    fn compare(&mut self, op: CmpOp, x: &Expr, y: &Expr) -> R<bool> {
        let first = if makes_number(x) { Some(Seen::Num(self.num(x)?)) } else { self.see(x)? };
        let Some(a) = first else {
            let a = self.eval(x)?;
            let b = self.eval(y)?;
            return Ok(self.is_so(op, a.look(), b.look()));
        };
        if makes_number(y) && (is_still(y) || matches!(a, Seen::Num(_))) {
            let b = self.num(y)?;
            return Ok(self.is_so(op, self.look(a), Look::Num(b)));
        }
        if let Some(b) = self.see(y)? {
            return Ok(self.is_so(op, self.look(a), self.look(b)));
        }
        let a = self.look(a).to_value();
        let b = self.eval(y)?;
        Ok(self.is_so(op, a.look(), b.look()))
    }

    /// Whether a comparison holds. @param op: which. @param a: the first value. @param b: the second.
    fn is_so(&self, op: CmpOp, a: Look<'_>, b: Look<'_>) -> bool {
        if !matches!(a, Look::Str(_))
            && !matches!(b, Look::Str(_))
            && let Some(x) = a.number()
            && let Some(y) = b.number()
        {
            return holds_for(op, x, y);
        }
        let (mut left, mut right) = (String::new(), String::new());
        let (a, b) = (self.read(a, &mut left), self.read(b, &mut right));
        holds(op, if self.icase { a.to_lowercase().as_bytes().cmp(b.to_lowercase().as_bytes()) } else { a.as_bytes().cmp(b.as_bytes()) })
    }

    /// An expression's value. @param e: the expression.
    pub(super) fn eval(&mut self, e: &Expr) -> R<Value> {
        Ok(match e {
            Expr::Num(n) => Value::Num(*n),
            Expr::Str(s) => Value::Str(s.clone()),
            Expr::Var(v) => self.get_var(*v)?,
            Expr::Field(i) => {
                let n = self.field_index(i)?;
                self.get_field(n)?
            }
            Expr::Index(v, keys) => {
                let (array, at) = self.element(*v, keys)?;
                array.borrow().at(at).clone()
            }
            Expr::Group(inner) => self.eval(inner)?,
            Expr::Deep(inner) => stack::with_room(|| self.eval(inner))?,
            Expr::List(_) => return fatal("syntax error: a list is only allowed before `in'"),
            Expr::Assign(None, target, value) => {
                let place = self.place(target)?;
                let value = self.eval(value)?;
                self.set_place(place, value.clone())?;
                value
            }
            Expr::Cond(c, yes, no) => {
                let chosen = if self.truth(c)? { yes } else { no };
                self.eval(chosen)?
            }
            Expr::Regex(_) | Expr::Match(..) | Expr::Cmp(..) | Expr::In(..) | Expr::Not(_) | Expr::And(..) | Expr::Or(..) => {
                Value::Num(f64::from(u8::from(self.truth(e)?)))
            }
            Expr::Neg(_) | Expr::Plus(_) | Expr::Bin(..) | Expr::Assign(Some(_), ..) | Expr::Incr { .. } | Expr::Getline { .. } => {
                Value::Num(self.num(e)?)
            }
            Expr::Concat(..) => {
                let mut text = self.room();
                self.append(e, &mut text)?;
                let value = Value::str(&text);
                self.give(text);
                value
            }
            Expr::Call(f, args) => self.call(*f, args)?,
            Expr::Indirect(v, args) => {
                let name = self.get_var(*v)?;
                let name = self.text(&name);
                if let Some(f) = self.prog.funcs.iter().position(|f| *f.name == *name) {
                    self.call(f, args)?
                } else if let Some(builtin) = Builtin::named(&name) {
                    self.builtin(builtin, args)?
                } else {
                    return fatal(format!("function `{name}' not defined"));
                }
            }
            Expr::Builtin(builtin, args) => self.builtin(*builtin, args)?,
        })
    }

    /// Calls a function of the program. @param f: which. @param args: its arguments.
    fn call(&mut self, f: usize, args: &[Expr]) -> R<Value> {
        let func = &self.prog.funcs[f];
        if args.len() > func.params.len() {
            return fatal(format!("function `{}' called with more arguments than declared", func.name));
        }
        if self.calls.len() >= MOST_CALLS {
            return fatal(format!("function `{}': calls nested too deeply", func.name));
        }
        let base = self.locals.len();
        let result = self.bind(f, args).and_then(|()| {
            self.locals.resize_with(base + func.params.len(), || Cell::Uninit);
            let outer = std::mem::replace(&mut self.base, base);
            self.calls.push(f);
            let result = stack::with_room(|| self.block(&func.body));
            self.calls.pop();
            self.base = outer;
            result
        });
        self.locals.truncate(base);
        match result? {
            Flow::On | Flow::Break | Flow::Continue => Ok(Value::Uninit),
            Flow::Return => Ok(std::mem::take(&mut self.returned)),
            away => Err(Box::new(Jump::Away(away))),
        }
    }

    /// Puts a call's arguments where its function has them; one that is not set yet is made an array if the function needs one.
    /// @param f: the function. @param args: the arguments.
    fn bind(&mut self, f: usize, args: &[Expr]) -> R<()> {
        for (j, a) in args.iter().enumerate() {
            let cell = match a {
                Expr::Var(v) => match self.cell_ref(*v) {
                    Cell::Arr(rc) => Cell::Arr(rc.clone()),
                    Cell::Uninit if self.array_params[f][j] => Cell::Arr(self.array(*v)?),
                    Cell::Uninit => Cell::Uninit,
                    Cell::Val(_) => Cell::Val(self.get_var(*v)?),
                },
                _ => match self.eval(a)? {
                    Value::Uninit => Cell::Uninit,
                    v => Cell::Val(v),
                },
            };
            self.locals.push(cell);
        }
        Ok(())
    }

    // Statements.

    /// Runs statements up to one that leads away. @param stmts: the statements.
    fn block(&mut self, stmts: &[Stmt]) -> R<Flow> {
        for s in stmts {
            let flow = self.exec(s)?;
            if flow != Flow::On {
                return Ok(flow);
            }
        }
        Ok(Flow::On)
    }

    /// Runs a loop's body once: whether the loop goes on, or where it leads instead. @param body: the body.
    #[inline]
    fn turn(&mut self, body: &Stmt) -> R<Result<(), Flow>> {
        Ok(match self.exec(body)? {
            Flow::On | Flow::Continue => Ok(()),
            Flow::Break => Err(Flow::On),
            away => Err(away),
        })
    }

    /// Runs a statement. @param s: the statement.
    #[inline]
    fn exec(&mut self, s: &Stmt) -> R<Flow> {
        self.turns.next();
        self.at = Some(s.at);
        match &s.kind {
            StmtKind::Expr(Expr::Incr { delta, target, .. })
                if let Expr::Var(v) = &**target
                    && let Some(held) = self.held(*v) =>
            {
                *held += delta;
            }
            StmtKind::Expr(Expr::Assign(Some(op), target, value))
                if let Expr::Var(v) = &**target
                    && let Some(by) = self.plain_num(value)
                    && let Some(held) = self.held(*v) =>
            {
                *held = arith(*op, *held, by, true)?;
            }
            StmtKind::Expr(Expr::Assign(None, target, value)) => self.assign(target, value)?,
            StmtKind::Expr(e) if makes_number(e) => drop(self.work_num(e)?),
            _ => return self.run_statement(s),
        }
        Ok(Flow::On)
    }

    /// Does the work of [`Self::exec`] for the others. @param s: the statement.
    fn run_statement(&mut self, s: &Stmt) -> R<Flow> {
        match &s.kind {
            StmtKind::Expr(e) => drop(self.eval(e)?),
            StmtKind::Print { args, printf, redirect } => self.print(args, *printf, redirect.as_ref())?,
            StmtKind::If(c, yes, no) => {
                if self.truth(c)? {
                    return self.exec(yes);
                }
                return no.as_ref().map_or(Ok(Flow::On), |no| self.exec(no));
            }
            StmtKind::While(c, body) => {
                while self.truth(c)? {
                    if let Err(flow) = self.turn(body)? {
                        return Ok(flow);
                    }
                }
            }
            StmtKind::Do(body, c) => loop {
                if let Err(flow) = self.turn(body)? {
                    return Ok(flow);
                }
                if !self.truth(c)? {
                    break;
                }
            },
            StmtKind::For(init, cond, step, body) => {
                if let Some(init) = init {
                    self.exec(init)?;
                }
                loop {
                    if let Some(c) = cond
                        && !self.truth(c)?
                    {
                        break;
                    }
                    if let Err(flow) = self.turn(body)? {
                        return Ok(flow);
                    }
                    if let Some(step) = step {
                        self.exec(step)?;
                    }
                }
            }
            StmtKind::ForIn(var, array, body) => {
                let a = self.array(*array)?;
                let keys = self.ordered_keys(&a);
                for k in keys {
                    if !a.borrow().contains(k.as_ref()) {
                        continue;
                    }
                    self.set_var(*var, Value::Input(k.text()))?;
                    if let Err(flow) = self.turn(body)? {
                        return Ok(flow);
                    }
                }
            }
            StmtKind::Block(stmts) => return self.block(stmts),
            StmtKind::Deep(inner) => return stack::with_room(|| self.exec(inner)),
            StmtKind::Next => return Ok(Flow::Next),
            StmtKind::NextFile => return Ok(Flow::NextFile),
            StmtKind::Exit(code) => {
                if let Some(code) = code {
                    self.exit_code = self.num(code)? as i32;
                    self.exit_explicit = true;
                }
                return Ok(Flow::Exit);
            }
            StmtKind::Return(v) => {
                self.returned = match v {
                    Some(e) => self.eval(e)?,
                    None => Value::Uninit,
                };
                return Ok(Flow::Return);
            }
            StmtKind::Break => return Ok(Flow::Break),
            StmtKind::Continue => return Ok(Flow::Continue),
            StmtKind::Delete(v, keys) => {
                let a = self.array(*v)?;
                match keys {
                    None => a.borrow_mut().clear(),
                    Some(keys) => {
                        let k = self.key(keys)?;
                        a.borrow_mut().remove(k.as_ref());
                    }
                }
            }
            StmtKind::Switch(subject, cases) => return self.switch(subject, cases),
            StmtKind::Nop => {}
        }
        Ok(Flow::On)
    }

    /// `switch`: runs the statements from the case that fits on, up to a `break`. @param subject: what is compared. @param cases: the cases.
    fn switch(&mut self, subject: &Expr, cases: &[(Option<Label>, Vec<Stmt>)]) -> R<Flow> {
        let v = self.eval(subject)?;
        let text = self.text(&v);
        let mut start = None;
        for (i, (label, _)) in cases.iter().enumerate() {
            let hit = match label {
                None => false,
                Some(Label::Num(n)) => match v.number() {
                    Some(x) if !matches!(v, Value::Uninit) => x == *n,
                    _ => *text == num_to_str(*n, "%.6g"),
                },
                Some(Label::Str(s)) => *text == **s,
                Some(Label::Regex(id)) => {
                    let re = self.constant(*id)?;
                    re.borrow_mut().fits(text.as_bytes())
                }
            };
            if hit {
                start = Some(i);
                break;
            }
        }
        let start = start.or_else(|| cases.iter().position(|(label, _)| label.is_none()));
        for (_, body) in start.map_or(&[][..], |start| &cases[start..]) {
            match self.block(body)? {
                Flow::On => {}
                Flow::Break => break,
                away => return Ok(away),
            }
        }
        Ok(Flow::On)
    }

    /// An array's keys in `PROCINFO["sorted_in"]` order. @param a: the array.
    fn ordered_keys(&self, a: &ArrayRef) -> Vec<Key> {
        let how = match &self.globals[PROCINFO] {
            Cell::Arr(info) => info.borrow().get("sorted_in").map(|v| v.text("%.6g")),
            _ => None,
        };
        let a = a.borrow();
        let Some(how) = how else { return a.keys().cloned().collect() };
        let mut keys: Vec<(Text, &Key, &Value)> = a.keys().zip(a.values()).map(|(key, value)| (key.text(), key, value)).collect();
        let num = |k: &str| value::str_to_num(k);
        match &*how {
            "@ind_str_asc" => keys.sort_by(|x, y| x.0.as_bytes().cmp(y.0.as_bytes())),
            "@ind_str_desc" => keys.sort_by(|x, y| y.0.as_bytes().cmp(x.0.as_bytes())),
            "@ind_num_asc" => keys.sort_by(|x, y| num(&x.0).total_cmp(&num(&y.0)).then_with(|| (*x.0).cmp(&*y.0))),
            "@ind_num_desc" => keys.sort_by(|x, y| num(&y.0).total_cmp(&num(&x.0)).then_with(|| (*y.0).cmp(&*x.0))),
            "@val_type_asc" | "@val_str_asc" | "@val_num_asc" => {
                keys.sort_by(|x, y| sort_order(x.2, y.2).then_with(|| (*x.0).cmp(&*y.0)));
            }
            "@val_type_desc" | "@val_str_desc" | "@val_num_desc" => {
                keys.sort_by(|x, y| sort_order(y.2, x.2).then_with(|| (*y.0).cmp(&*x.0)));
            }
            _ => {}
        }
        keys.into_iter().map(|(_, key, _)| key.clone()).collect()
    }

    /// `print` and `printf`. The line is put together in a buffer that is used again (F23: a fresh one for each was most of a print's time); a print inside an argument's function call takes another.
    /// @param args: what is printed. @param printf: which of the two. @param redirect: where to.
    fn print(&mut self, args: &[Expr], printf: bool, redirect: Option<&Redirect>) -> R<()> {
        let mut text = self.room();
        let result = self.print_into(&mut text, args, printf, redirect);
        self.give(text);
        result
    }

    /// Puts the line together and writes it. Where every argument is a field of fixed index, the record is split once, up to the largest.
    /// @param text: an empty buffer. @param args: what is printed. @param printf: as [`Self::print`] has it. @param redirect: where to.
    fn print_into(&mut self, text: &mut String, args: &[Expr], printf: bool, redirect: Option<&Redirect>) -> R<()> {
        if printf {
            self.format(text, args)?;
        } else {
            if args.is_empty() {
                self.rebuild();
                text.push_str(&self.record);
            }
            if let Some(max) = Self::fixed_field_max(args)
                && max > 0
            {
                self.ensure_split_upto(max)?;
            }
            for (i, arg) in args.iter().enumerate() {
                if i > 0 {
                    self.push_global(OFS, text);
                }
                if matches!(arg, Expr::Concat(..)) {
                    self.append(arg, text)?;
                } else {
                    self.append_value(arg, OFMT, text)?;
                }
            }
            self.push_global(ORS, text);
        }
        if text.is_ascii() {
            // No stand-ins to restore: the line's bytes are its text.
            // Encode would return those same bytes borrowed anyway --
            // it allocates only when a lead stand-in pair is present,
            // which ASCII never has -- so this trades its pair scan
            // for the `is_ascii` scan, for redirected lines too (F23:
            // standard output already took this path).
            return self.write(redirect, text.as_bytes(), printf);
        }
        let bytes = rawbytes::encode(text);
        self.write(redirect, &bytes, printf)
    }

    /// Writes `args` as `printf` does: the first is the format, read once while it is among the last used.
    /// @param out: the text so far. @param args: the format and what fills it.
    fn format(&mut self, out: &mut String, args: &[Expr]) -> R<()> {
        const KEPT: usize = 16;
        let mut values = self.value_rooms.pop().unwrap_or_default();
        for arg in args {
            values.push(self.eval(arg)?);
        }
        let source = self.text(&values[0]);
        let known = self.formats.iter().find(|(made_from, _)| *made_from == source).map(|(_, format)| format.clone());
        let format = known.unwrap_or_else(|| {
            let format = Rc::new(Format::new(&source));
            if self.formats.len() == KEPT {
                self.formats.remove(0);
            }
            self.formats.push((source.clone(), format.clone()));
            format
        });
        let written = format.write(out, &values[1..], &source, &self.convfmt());
        values.clear();
        self.value_rooms.push(values);
        written.or_else(|e| fatal(e.0))
    }

    /// The largest field index a `print` asks for, when every argument
    /// is a field of fixed index (`$1`, `$5`, `$13`, `$0`): the one
    /// split such a print needs before its arguments are written.
    /// `None` for anything else — a dynamic index, `NF`, an assignment,
    /// a call, any other expression — whose evaluation must stay in
    /// argument order. A negative constant is `None` too, so its fatal
    /// still happens where the argument stands, after the fields
    /// before it; a fraction truncates and a huge index saturates,
    /// exactly as `field_index` reads them. No allocation: the
    /// arguments themselves are only inspected.
    fn fixed_field_max(args: &[Expr]) -> Option<usize> {
        let mut max = 0;
        for arg in args {
            let Expr::Field(index) = arg else { return None };
            let Expr::Num(n) = **index else { return None };
            let n = n.trunc();
            if n < 0.0 || n.is_nan() {
                return None;
            }
            max = max.max(n as usize);
        }
        Some(max)
    }

    /// The next place in the opening sequence; the first is 1.
    fn next_redirect_seq(&mut self) -> u64 {
        self.redirect_seq += 1;
        self.redirect_seq
    }

    /// The entry a bare `close(name)` or `fflush(name)` takes: the
    /// most recently opened redirection of that name, output or
    /// input, file or pipe (see [`OutEntry::seq`]). One helper, so
    /// the two cannot diverge.
    fn latest_redirect(&self, name: &str) -> Option<RedirectRef> {
        let output = self.outputs.iter().enumerate().filter(|(_, entry)| entry.name == name).max_by_key(|(_, entry)| entry.seq);
        let input = self.inputs.iter().enumerate().filter(|(_, entry)| entry.name == name).max_by_key(|(_, entry)| entry.seq);
        match (output, input) {
            (Some((i, out)), Some((j, inp))) => Some(if out.seq > inp.seq { RedirectRef::Output(i) } else { RedirectRef::Input(j) }),
            (Some((i, _)), None) => Some(RedirectRef::Output(i)),
            (None, Some((j, _))) => Some(RedirectRef::Input(j)),
            (None, None) => None,
        }
    }

    /// Writes what `print` or `printf` made.
    /// @param redirect: where to; @param bytes: what; @param printf: whether `printf` made it.
    fn write(&mut self, redirect: Option<&Redirect>, bytes: &[u8], printf: bool) -> R<()> {
        let (target, append, pipe) = match redirect {
            None => return self.write_shared(None, bytes, printf),
            Some(Redirect::File(e)) => (e, false, false),
            Some(Redirect::Append(e)) => (e, true, false),
            Some(Redirect::Pipe(e)) => (e, false, true),
        };
        // The target is evaluated after the printed arguments, once a
        // print, as before; a literal target, as most are, needs no
        // evaluation, and the name stays the shared string it already is
        // until a new output must own it (F23: a fresh `String` for the
        // name was an allocation per redirected record).
        let name = match target {
            Expr::Str(s) => s.clone(),
            _ => {
                let value = self.eval(target)?;
                self.text(&value)
            }
        };
        // Identity is (name, pipe-or-file) on this side: a pipe
        // print finds only the pipe entry of that name, a file or
        // append print only the file side (a standard entry
        // included), so the two coexist (#17).
        let i = match self.outputs.iter().position(|entry| *entry.name == *name && matches!(entry.output, Output::Pipe(_)) == pipe) {
            Some(i) => {
                // A file's or pipe's unresolved nonfatal indicator whose
                // policy has been deleted since: this print is
                // fatal, and the errno is gone. The shared
                // standard-output indicator is checked in
                // `write_shared`, under the entry's exact name.
                let pending = match &self.outputs[i].output {
                    Output::File(f) => f.pending,
                    Output::Pipe(p) => p.pending,
                    Output::Stdout | Output::Stderr => Pending::No,
                };
                if pending == Pending::Nonfatal && !self.nonfatal(&name) {
                    match &mut self.outputs[i].output {
                        Output::File(f) => f.pending = Pending::Fatal,
                        Output::Pipe(p) => p.pending = Pending::Fatal,
                        Output::Stdout | Output::Stderr => {}
                    }
                    return fatal(print_message_text(printf, &name, "reason unknown"));
                }
                i
            }
            None => {
                if pipe {
                    // Opening a pipe flushes everything already
                    // open, standard output included, before the
                    // pipe exists: a fatal flush, or a broken pipe
                    // there, means the pipe is never created or
                    // run and this statement does not complete.
                    // Printing to a pipe that is already open
                    // flushes nothing.
                    self.flush_all(FlushCtx::PipeOpen)?;
                    // The command starts now, at the open, and
                    // streams from here (#15): its side effects
                    // happen while the pipe is open and a reader
                    // that exits early fails a later print where
                    // it stands. Only making the pipe can fail
                    // here, and that is a redirection that cannot
                    // be opened, as a file's is: no entry, fatal
                    // or dropped under `NONFATAL` with `ERRNO`
                    // set, and the next print tries again. A
                    // command the shell cannot run is no failure
                    // here; its status comes from `close`.
                    let child = match (self.host.write_to)(&name) {
                        Ok(child) => child,
                        Err(message) if self.nonfatal(&name) => {
                            self.set_errno(&message, None);
                            return Ok(());
                        }
                        Err(message) => return fatal(format!("cannot redirect to `{name}': {message}")),
                    };
                    let seq = self.next_redirect_seq();
                    self.outputs.push(OutEntry { name: name.to_string(), seq, output: Output::Pipe(PipeOut::new(child)) });
                } else {
                    // A standard-output name is a logical entry
                    // over the shared buffer, under its own name,
                    // and a standard-error name likewise over
                    // the shared standard-error stream, writing
                    // through. Neither asks the shell for a
                    // descriptor to open: as in gawk, the entry
                    // is the stream itself, however its
                    // descriptor stands, so with fd 1 closed a
                    // small print is buffered and only the flush
                    // that meets the stream fails `EBADF`, at
                    // finalisation or where an explicit flush
                    // or close stands (#18), and with fd 2
                    // closed the write-through print fails in
                    // its statement. Any other device name the
                    // shell knows is an entry over that
                    // descriptor. A redirection that cannot be
                    // opened leaves no entry and no place in
                    // opening order, fatal or not: under
                    // `NONFATAL` the print is dropped and `ERRNO`
                    // set, and the next print tries to open it
                    // again, so a filesystem that has changed
                    // since can let it succeed, and a new failure
                    // reports its own cause.
                    let output = if is_stdout_name(&name) {
                        Output::Stdout
                    } else if is_stderr_name(&name) {
                        Output::Stderr
                    } else {
                        let opened = if let Some(file) = (self.host.device)(&name) {
                            Ok(file)
                        } else {
                            let path = (self.host.path)(&name);
                            let file = if append { File::options().append(true).create(true).open(&path) } else { File::create(&path) };
                            file.about_file(&path).map(OpenFile::from)
                        };
                        let file = match opened {
                            Ok(file) => file,
                            // The policy is read only here, on the
                            // error: a successful redirected print
                            // never looks `PROCINFO` up (F23 hot
                            // path).
                            Err(e) if self.nonfatal(&name) => {
                                self.set_errno_error(&e);
                                return Ok(());
                            }
                            Err(e) => return fatal(format!("cannot redirect to `{name}': {}", os_error_text(&e))),
                        };
                        Output::File(FileOut::new(Box::new(file)))
                    };
                    let seq = self.next_redirect_seq();
                    self.outputs.push(OutEntry { name: name.to_string(), seq, output });
                }
                self.outputs.len() - 1
            }
        };
        // No transition flushes anything: plain output, a
        // standard-output entry, standard error and a file each
        // take the write as it comes, and the shared buffer stands
        // until an explicit flush, a close or the end.
        if matches!(self.outputs[i].output, Output::Stdout) {
            return self.write_shared(Some(&name), bytes, printf);
        }
        if matches!(self.outputs[i].output, Output::Stderr) {
            return self.write_stderr(&name, bytes, printf);
        }
        enum Wrote {
            Done,
            /// Succeeded after a nonfatal error: `ERRNO` clears.
            ClearedErrno,
            Failed(io::Error),
        }
        // A file writes through its buffer and a pipe straight
        // through: a write that meets the device and fails, a
        // pipe's reader gone included, discards the buffer and
        // leaves the indicator to resolve, and a successful write
        // resolves a nonfatal one. The command's own status is
        // never consulted here; only the writer's error is a
        // write error.
        let wrote = match &mut self.outputs[i].output {
            Output::Stdout | Output::Stderr => unreachable!("handled above"),
            Output::File(f) => {
                let was = f.pending;
                match f.writer.write_all(bytes) {
                    Ok(()) => {
                        if was == Pending::Nonfatal {
                            f.pending = Pending::No;
                            Wrote::ClearedErrno
                        } else {
                            Wrote::Done
                        }
                    }
                    Err(e) => {
                        f.writer.discard();
                        Wrote::Failed(e)
                    }
                }
            }
            Output::Pipe(p) => {
                let was = p.pending;
                match p.writer.write_all(bytes) {
                    Ok(()) => {
                        if was == Pending::Nonfatal {
                            p.pending = Pending::No;
                            p.unflushed = None;
                            Wrote::ClearedErrno
                        } else {
                            Wrote::Done
                        }
                    }
                    Err(e) => {
                        p.writer.discard();
                        if was == Pending::Nonfatal {
                            // A print failing while the indicator
                            // stands leaves the remainder the next
                            // flush reports once (see [`PipeOut`]).
                            p.unflushed = Some(match e.raw_os_error() {
                                Some(code) => io::Error::from_raw_os_error(code),
                                None => io::Error::new(e.kind(), e.to_string()),
                            });
                        }
                        Wrote::Failed(e)
                    }
                }
            }
        };
        match wrote {
            Wrote::Done => Ok(()),
            Wrote::ClearedErrno => {
                self.clear_errno();
                Ok(())
            }
            Wrote::Failed(e) if self.nonfatal(&name) => {
                match &mut self.outputs[i].output {
                    Output::File(f) => f.pending = Pending::Nonfatal,
                    Output::Pipe(p) => p.pending = Pending::Nonfatal,
                    Output::Stdout | Output::Stderr => {}
                }
                self.set_errno_error(&e);
                Ok(())
            }
            Wrote::Failed(e) => {
                match &mut self.outputs[i].output {
                    Output::File(f) => f.pending = Pending::Fatal,
                    Output::Pipe(p) => p.pending = Pending::Fatal,
                    Output::Stdout | Output::Stderr => {}
                }
                fatal(print_message(printf, &name, &e))
            }
        }
    }

    /// Whether errors on a name are nonfatal as `PROCINFO` stands now: the existence of `PROCINFO["NONFATAL"]` or of `PROCINFO[name, "NONFATAL"]`, joined with the current `SUBSEP`, whatever value either holds. Asked only when an error has happened, never on a successful print.
    /// @param name: the file's or the command's.
    fn nonfatal(&self, name: &str) -> bool {
        let Cell::Arr(info) = &self.globals[PROCINFO] else {
            return false;
        };
        let info = info.borrow();
        info.get("NONFATAL").is_some() || info.get(&format!("{name}{}NONFATAL", self.gstr(SUBSEP))).is_some()
    }

    /// Whether plain standard output's errors are nonfatal: the
    /// global key, or a per-file key for `-` or `/dev/stdout`,
    /// the two names gawk's plain stream answers to. An entry's
    /// own key, `/dev/fd/1` included, does not cover plain
    /// output, and a plain key does not cover an entry of another
    /// name. Called only on an error, as [`Interp::nonfatal`].
    fn nonfatal_plain(&self) -> bool {
        let Cell::Arr(info) = &self.globals[PROCINFO] else {
            return false;
        };
        let info = info.borrow();
        let subsep = self.gstr(SUBSEP);
        info.get("NONFATAL").is_some()
            || info.get(&format!("-{subsep}NONFATAL")).is_some()
            || info.get(&format!("/dev/stdout{subsep}NONFATAL")).is_some()
    }

    /// Whether one side of standard output is covered by
    /// `NONFATAL` now: plain output (`None`) by its own keys, an
    /// entry by its exact name. The name is borrowed, so a
    /// redirected print allocates nothing for it (F23 hot path).
    fn nonfatal_origin(&self, entry: Option<&str>) -> bool {
        match entry {
            None => self.nonfatal_plain(),
            Some(name) => self.nonfatal(name),
        }
    }

    /// Sets `ERRNO` and `PROCINFO["errno"]` for an error, the code 0 when it has none. A successful operation leaves them standing; only the places where gawk clears them call [`Interp::clear_errno`].
    /// @param text: what went wrong; @param raw: the system's code, if it has one.
    fn set_errno(&mut self, text: &str, raw: Option<i32>) {
        self.globals[ERRNO] = Cell::Val(Value::str(text));
        if let Cell::Arr(info) = &self.globals[PROCINFO] {
            info.borrow_mut().set("errno", Value::Num(f64::from(raw.unwrap_or(0))));
        }
    }

    fn set_errno_error(&mut self, e: &io::Error) {
        let text = os_error_text(e);
        self.set_errno(&text, e.raw_os_error());
    }

    fn clear_errno(&mut self) {
        self.set_errno("", None);
    }

    /// A warning on standard error, best effort: a diagnostic that
    /// itself fails is dropped, never reported in its turn. A warning
    /// in the program carries its location; finalisation's carries
    /// only the input file and record, when one was read.
    fn warn(&mut self, message: &str) {
        self.warn_at(message, true);
    }

    fn warn_plain(&mut self, message: &str) {
        self.warn_at(message, false);
    }

    fn warn_at(&mut self, message: &str, located: bool) {
        self.silent_flush_stdout();
        let prefix = if located { self.fatal_prefix() } else { self.finish_prefix() };
        // A diagnostic that itself fails is dropped, never
        // reported in its turn, but it leaves standard error's
        // indicator standing for the next write there.
        let written = writeln!(self.err, "{prefix}warning: {message}").and_then(|()| self.err.flush());
        if written.is_err() {
            self.err_fault = true;
        }
    }

    /// A diagnostic printed before the interpreter existed (a
    /// parse warning) failed to write: standard error's
    /// indicator stands from the start, as if [`Interp::warn`]
    /// had met the failure, for the first entry write, close or
    /// finalisation to resolve.
    pub(super) fn note_diagnostic_failure(&mut self) {
        self.err_fault = true;
    }

    /// Flushes the shared buffer silently, before a diagnostic
    /// or closing something else, so what was printed first
    /// comes first. A failure discards the buffer and leaves the
    /// fault standing, `ERRNO` untouched, for a later print, an
    /// entry close or finalisation to resolve: plain output alone
    /// is then silent at the end, and every open entry is fatal
    /// `reason unknown` unless its own policy stands. A fault already
    /// standing is left as it is. This is not a transition flush:
    /// printing to another stream never calls it.
    fn silent_flush_stdout(&mut self) {
        if self.out_fault {
            return;
        }
        if self.out.flush().is_err() {
            self.out.discard();
            self.out_fault = true;
        }
    }

    /// The last opened standard-output entry still open, if
    /// any, for finalisation's fallback flush after the pipes:
    /// entries closing in reverse opening order flush or
    /// resolve the shared buffer themselves first, so this
    /// only names that fallback when none of them did.
    fn stdout_entry_name(&self) -> Option<String> {
        self.outputs.iter().rev().find(|entry| matches!(entry.output, Output::Stdout)).map(|entry| entry.name.clone())
    }

    /// A print through one side of standard output: plain output
    /// (`None`) or the entry of that name, into the one shared
    /// buffer. A fault already standing is fatal
    /// `reason unknown` unless this side's policy stands, when
    /// the write clears it and `ERRNO`, empty as it may be. A
    /// write that meets the device and fails discards the buffer:
    /// a broken pipe dies with status 141 where it stands,
    /// `NONFATAL` or not, and any other failure is nonfatal
    /// under this side's policy, with `ERRNO` set, or fatal in
    /// the statement. A merely buffered write looks no policy up
    /// and allocates nothing (F23 hot path).
    fn write_shared(&mut self, entry: Option<&str>, bytes: &[u8], printf: bool) -> R<()> {
        if self.out_fault {
            if !self.nonfatal_origin(entry) {
                return fatal(print_message_text(printf, entry.unwrap_or("standard output"), "reason unknown"));
            }
            self.out_fault = false;
            self.clear_errno();
        }
        match self.out.write_all(bytes) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.out.discard();
                self.out_fault = true;
                if e.kind() == io::ErrorKind::BrokenPipe {
                    Err(self.broken_pipe())
                } else if self.nonfatal_origin(entry) {
                    self.set_errno_error(&e);
                    Ok(())
                } else {
                    fatal(print_message(printf, entry.unwrap_or("standard output"), &e))
                }
            }
        }
    }

    /// A print through a standard-error entry: write-through,
    /// so a failure is met in the statement, under the entry's
    /// exact policy or fatal, a broken pipe included. The
    /// indicator is shared between the entry names, as standard
    /// output's is between its sides.
    fn write_stderr(&mut self, name: &str, bytes: &[u8], printf: bool) -> R<()> {
        if self.err_fault {
            if !self.nonfatal(name) {
                return fatal(print_message_text(printf, name, "reason unknown"));
            }
            self.err_fault = false;
            self.clear_errno();
        }
        match self.err.write_all(bytes).and_then(|()| self.err.flush()) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.err_fault = true;
                if self.nonfatal(name) {
                    self.set_errno_error(&e);
                    Ok(())
                } else {
                    fatal(print_message(printf, name, &e))
                }
            }
        }
    }

    /// Standard output is a broken pipe where the statement
    /// stands: stop, with its status. No later statement or
    /// `END` rule runs and finalisation flushes no file, but
    /// pipes already open still run there, as gawk's do when
    /// it dies on the pipe.
    fn broken_pipe(&mut self) -> Box<Jump> {
        self.broken = true;
        self.dead_broken = true;
        self.exit_code = i32::from(BROKEN_PIPE_STATUS);
        Box::new(Jump::Away(Flow::Exit))
    }

    /// Flushes the redirected file or pipe at `i`, discarding its
    /// buffer on any failure and leaving its indicator unresolved.
    /// A nonfatal failure sets `ERRNO` and, when `warn_nonfatal`,
    /// warns with its location; any other failure is fatal and
    /// returned as its message, worded for a pipe in the flush of
    /// everything. An entry whose indicator already stands has no
    /// buffer to flush and succeeds here whatever the policy now
    /// says, leaving `ERRNO` and the indicator standing for a
    /// print, a `close` or finalisation.
    fn flush_entry(&mut self, i: usize, ctx: FlushCtx, warn_nonfatal: bool) -> FlushOutcome {
        let failed = match &mut self.outputs[i].output {
            Output::File(f) if f.pending == Pending::No => f.writer.flush().err(),
            // A pipe's remainder is reported here once, as gawk's
            // flush after a broken pipe reports it; with none
            // standing, a standing indicator alone succeeds.
            Output::Pipe(p) => p.unflushed.take().or_else(|| if p.pending == Pending::No { p.writer.flush().err() } else { None }),
            _ => None,
        };
        let Some(e) = failed else {
            return FlushOutcome::Ok;
        };
        let name = self.outputs[i].name.clone();
        let nonfatal = self.nonfatal(&name);
        let message = match &mut self.outputs[i].output {
            Output::File(f) => {
                f.writer.discard();
                f.pending = if nonfatal { Pending::Nonfatal } else { Pending::Fatal };
                flush_message(ctx, &name, &e)
            }
            Output::Pipe(p) => {
                p.writer.discard();
                p.pending = if nonfatal { Pending::Nonfatal } else { Pending::Fatal };
                pipe_flush_message(ctx, &name, &e)
            }
            Output::Stdout | Output::Stderr => unreachable!("only a file or pipe flushes here"),
        };
        if nonfatal {
            self.set_errno_error(&e);
            if warn_nonfatal {
                self.warn(&message);
            }
            FlushOutcome::Nonfatal
        } else {
            FlushOutcome::Fatal(message)
        }
    }

    /// An explicit flush of the shared stream as standard output:
    /// what `fflush()`, `system()`, opening a pipe and a plain
    /// named `fflush("/dev/stdout")` do. A fault already standing
    /// succeeds here and is left for later. A broken pipe dies
    /// with status 141 unless plain output's policy stands, when
    /// it warns `error writing standard output: ...`, sets
    /// `ERRNO` and is nonfatal; any other failure is that warning
    /// under the policy, or fatal `fflush: cannot flush standard
    /// output: ...` without it, whichever side wrote the bytes.
    fn flush_stdout_explicit(&mut self) -> R<FlushOutcome> {
        if self.out_fault {
            return Ok(FlushOutcome::Ok);
        }
        match self.out.flush() {
            Ok(()) => Ok(FlushOutcome::Ok),
            Err(e) => {
                self.out.discard();
                self.out_fault = true;
                if self.nonfatal_plain() {
                    self.set_errno_error(&e);
                    self.warn(&stdout_warning(&e));
                    Ok(FlushOutcome::Nonfatal)
                } else if e.kind() == io::ErrorKind::BrokenPipe {
                    Err(self.broken_pipe())
                } else {
                    Ok(FlushOutcome::Fatal(stdout_flush_message(&e)))
                }
            }
        }
    }

    /// Flushes standard output first, then every redirected
    /// file and pipe in reverse opening order, trying them all
    /// even when one fails, so a bad entry does not keep a good
    /// one's output back: what `fflush()`,
    /// `system()` and opening a pipe do first, a pipe's data
    /// reaching its command before the command that follows. A
    /// failure under `NONFATAL` warns and sets `ERRNO`; any other
    /// failure is fatal, standard output's first of them, once
    /// the rest have been tried; a broken pipe on standard output
    /// dies where it stands and the entries are not tried.
    /// Standard-output entries are not flushed as files: an entry
    /// shares the stream flushed first. An indicator already
    /// standing is not a failure here, whatever the policy now
    /// says.
    fn flush_all(&mut self, ctx: FlushCtx) -> R<FlushAllOutcome> {
        let mut outcome = FlushAllOutcome::default();
        let mut first_fatal: Option<String> = None;
        match self.flush_stdout_explicit()? {
            FlushOutcome::Ok => {}
            FlushOutcome::Nonfatal => outcome.nonfatal = true,
            FlushOutcome::Fatal(message) => first_fatal = Some(message),
        }
        for i in (0..self.outputs.len()).rev() {
            if !matches!(self.outputs[i].output, Output::File(_) | Output::Pipe(_)) {
                continue;
            }
            match self.flush_entry(i, ctx, true) {
                FlushOutcome::Ok => {}
                FlushOutcome::Nonfatal => outcome.nonfatal = true,
                FlushOutcome::Fatal(message) => {
                    if first_fatal.is_none() {
                        first_fatal = Some(message);
                    }
                }
            }
        }
        match first_fatal {
            Some(message) => fatal(message),
            None => Ok(outcome),
        }
    }

    /// `close(name)`: its status, or -1 if nothing has that name, which includes a redirection that could not be opened. Of several entries of one name the one opened last is closed ([`Interp::latest_redirect`]) and removed, whatever its close returns. Closing a standard-output entry flushes the shared buffer: a failure, or a fault already standing, is fatal, or 0 with `ERRNO` cleared under the entry's nonfatal policy, and the fault stands for the next write. Closing anything else flushes standard output silently first. A file whose flush fails is fatal, or 0 with `ERRNO` set under `NONFATAL`; a pipe flushes what is buffered, gives its command the end of its input, waits for it whatever the flush did, and returns its status, a failed flush being fatal or, under `NONFATAL`, setting `ERRNO` beside that status. A successful close leaves `ERRNO` standing, but a command that ends with a nonzero status clears it.
    /// @param name: the file's or the command's.
    fn close(&mut self, name: &str) -> R<f64> {
        match self.latest_redirect(name) {
            Some(RedirectRef::Input(i)) => {
                self.silent_flush_stdout();
                let entry = self.inputs.remove(i);
                if entry.input.reader.is_none() {
                    // A standard-input entry: closing it closes
                    // standard input itself, buffered bytes and
                    // all, so a later `getline` of any of its
                    // names, plain `getline` and the main input
                    // are EOF with `ERRNO` standing, as gawk has
                    // it. The close itself succeeds even when the
                    // entry's read failed (#36).
                    self.stdin.get_or_insert_with(|| Reader::new((self.host.stdin)(), self.host.chars)).close();
                }
                let status = entry.input.close();
                if status != 0.0 {
                    self.clear_errno();
                }
                Ok(status)
            }
            Some(RedirectRef::Output(i)) => {
                let entry = self.outputs.remove(i);
                match entry.output {
                    Output::Stdout => {
                        if self.out_fault {
                            if self.nonfatal(&entry.name) {
                                self.clear_errno();
                                return Ok(0.0);
                            }
                            return fatal(flush_message_text(FlushCtx::Close, &entry.name, "reason unknown"));
                        }
                        match self.out.flush() {
                            Ok(()) => Ok(0.0),
                            Err(_) => {
                                self.out.discard();
                                self.out_fault = true;
                                if self.nonfatal(&entry.name) {
                                    self.clear_errno();
                                    Ok(0.0)
                                } else {
                                    fatal(flush_message_text(FlushCtx::Close, &entry.name, "reason unknown"))
                                }
                            }
                        }
                    }
                    Output::Stderr => {
                        self.silent_flush_stdout();
                        if self.err_fault {
                            if self.nonfatal(&entry.name) {
                                self.clear_errno();
                                return Ok(0.0);
                            }
                            return fatal(flush_message_text(FlushCtx::Close, &entry.name, "reason unknown"));
                        }
                        Ok(0.0)
                    }
                    Output::File(mut f) => {
                        self.silent_flush_stdout();
                        if f.pending == Pending::Nonfatal {
                            if self.nonfatal(&entry.name) {
                                self.clear_errno();
                                return Ok(0.0);
                            }
                            return fatal(flush_message_text(FlushCtx::Close, &entry.name, "reason unknown"));
                        }
                        if f.pending == Pending::Fatal {
                            return fatal(flush_message_text(FlushCtx::Close, &entry.name, "reason unknown"));
                        }
                        match f.writer.flush() {
                            Ok(()) => Ok(0.0),
                            Err(e) if self.nonfatal(&entry.name) => {
                                self.set_errno_error(&e);
                                Ok(0.0)
                            }
                            Err(e) => fatal(flush_message(FlushCtx::Close, &entry.name, &e)),
                        }
                    }
                    Output::Pipe(p) => {
                        self.silent_flush_stdout();
                        let pending = p.pending;
                        // Flush, EOF and wait first, whatever any
                        // of them does: the fatal below is only
                        // reported once the command is reaped.
                        let (status, failed) = p.close();
                        if let Some(e) = failed {
                            if self.nonfatal(&entry.name) {
                                self.set_errno_error(&e);
                                return Ok(status.map_or(-1.0, f64::from));
                            }
                            return fatal(flush_message(FlushCtx::Close, &entry.name, &e));
                        }
                        if pending == Pending::Nonfatal {
                            if self.nonfatal(&entry.name) {
                                self.clear_errno();
                                return Ok(status.map_or(-1.0, f64::from));
                            }
                            return fatal(flush_message_text(FlushCtx::Close, &entry.name, "reason unknown"));
                        }
                        if pending == Pending::Fatal {
                            return fatal(flush_message_text(FlushCtx::Close, &entry.name, "reason unknown"));
                        }
                        match status {
                            Ok(status) => {
                                if status != 0 {
                                    self.clear_errno();
                                }
                                Ok(f64::from(status))
                            }
                            Err(_) => Ok(-1.0),
                        }
                    }
                }
            }
            None => {
                // The standard streams included: one that was never opened
                // as a redirection was never opened, and closing it
                // flushes nothing.
                self.set_errno("close of redirection that was never opened", None);
                Ok(-1.0)
            }
        }
    }

    /// `fflush(name)`, or `fflush()` and `fflush("")` for everything: 0, or -1 when the flush failed nonfatally or nothing of that name can be flushed. Of several entries of one name the one opened last is flushed ([`Interp::latest_redirect`]); a failure neither removes it nor falls back to an older one, and a fault already standing returns 0 and stays for later. A named standard-output entry flushes the shared buffer as that file, fatal on a broken pipe included, or -1 under its policy; plain standard output under its own name warns and returns 1 under its policy and dies on a broken pipe without it; under `fflush()` it warns and the result is -1. `-` and the `/dev/fd` names with no entry are not open at all, and `/dev/stderr` with no entry is unbuffered and always 0.
    /// @param name: the file's or the command's; none for all.
    fn fflush(&mut self, name: Option<&str>) -> R<f64> {
        let Some(name) = name.filter(|n| !n.is_empty()) else {
            let outcome = self.flush_all(FlushCtx::FflushAll)?;
            return Ok(if outcome.nonfatal { -1.0 } else { 0.0 });
        };
        let latest = self.latest_redirect(name);
        if let Some(RedirectRef::Input(i)) = latest {
            if self.inputs[i].input.command.is_some() {
                self.warn(&format!("fflush: cannot flush: pipe `{name}' opened for reading, not writing"));
            } else {
                self.warn(&format!("fflush: cannot flush: file `{name}' opened for reading, not writing"));
            }
            return Ok(-1.0);
        }
        if let Some(RedirectRef::Output(i)) = latest {
            return match &self.outputs[i].output {
                Output::Stdout => {
                    if self.out_fault {
                        return Ok(0.0);
                    }
                    match self.out.flush() {
                        Ok(()) => Ok(0.0),
                        Err(e) => {
                            self.out.discard();
                            self.out_fault = true;
                            if self.nonfatal(name) {
                                self.set_errno_error(&e);
                                Ok(-1.0)
                            } else {
                                fatal(flush_message(FlushCtx::FflushNamed, name, &e))
                            }
                        }
                    }
                }
                Output::Stderr => Ok(0.0),
                // A pipe flushes as a file does here, wording
                // included, as gawk has it; only the flush of
                // everything words it a pipe flush.
                Output::File(_) | Output::Pipe(_) => match self.flush_entry(i, FlushCtx::FflushNamed, false) {
                    FlushOutcome::Ok => Ok(0.0),
                    FlushOutcome::Nonfatal => Ok(-1.0),
                    FlushOutcome::Fatal(message) => fatal(message),
                },
            };
        }
        if name == "/dev/stdout" {
            return match self.flush_stdout_explicit()? {
                FlushOutcome::Ok => Ok(0.0),
                FlushOutcome::Nonfatal => Ok(1.0),
                FlushOutcome::Fatal(message) => fatal(message),
            };
        }
        if name == "/dev/stderr" {
            // No entry: standard error is unbuffered, so this is 0
            // even when the descriptor itself cannot be written.
            let _ = self.err.flush();
            return Ok(0.0);
        }
        self.warn(&format!("fflush: `{name}' is not an open file, pipe or co-process"));
        Ok(-1.0)
    }

    /// Finalisation's flush of the shared stream for `entry`,
    /// the standard-output entry being closed, or as plain
    /// output when none is. Returns true when a broken pipe
    /// killed the program here, stopping finalisation where it
    /// stands. A fault already standing is silent for plain
    /// output and under this entry's policy, fatal
    /// `reason unknown` for an entry without it; a buffer that
    /// fails now is fatal for an entry without its policy, a
    /// warning with status 1 for plain output even under
    /// `NONFATAL`, and status 141 on a broken pipe either way.
    /// A nonfatal entry failure leaves the fault standing for
    /// every entry still to close. In cleanup after a fatal, or
    /// once finalisation has a fatal of its own, the buffer is
    /// flushed silently instead: good output still goes out, a
    /// failure there is neither reported again nor died on, and
    /// the fatal already standing stands.
    fn finish_stdout(&mut self, entry: Option<&str>, outcome: &mut FinishOutcome, cleanup_after_fatal: bool) -> bool {
        if cleanup_after_fatal || outcome.new_fatal.is_some() {
            self.silent_flush_stdout();
            return false;
        }
        if self.out_fault {
            if let Some(name) = entry
                && !self.nonfatal(name)
            {
                outcome.new_fatal = Some(flush_message_text(FlushCtx::Finish, name, "reason unknown"));
            }
            return false;
        }
        if self.out.buf.is_empty() {
            return false;
        }
        match self.out.flush() {
            Ok(()) => false,
            Err(e) => {
                self.out.discard();
                self.out_fault = true;
                if e.kind() == io::ErrorKind::BrokenPipe {
                    self.broken = true;
                    self.exit_code = i32::from(BROKEN_PIPE_STATUS);
                    return true;
                }
                match entry {
                    Some(name) if self.nonfatal(name) => self.set_errno_error(&e),
                    Some(name) => outcome.new_fatal = Some(flush_message(FlushCtx::Finish, name, &e)),
                    None => {
                        self.warn_plain(&stdout_warning(&e));
                        if !self.exit_explicit {
                            self.exit_code = 1;
                        }
                    }
                }
                false
            }
        }
    }

    /// Closes the `getline` files and commands opened after `seq`, the last one first, and waits for the commands. @param seq: a place in the opening sequence.
    fn close_inputs(&mut self, seq: u64) {
        while let Some(entry) = self.inputs.pop_if(|entry| entry.seq > seq) {
            entry.input.close();
        }
    }

    /// A broken standard output ends the program: every open pipe is still flushed as far as it goes, given the end of its input and waited for, its failure and status unreported, as gawk's pipe commands still run when it dies on the pipe. Files and standard entries still open are dropped unflushed and unresolved, as gawk leaves them.
    /// @param collected: the pipes finalisation had already taken off `outputs` (opened after everything still there, held in reverse opening order); the rest are still in `outputs`.
    fn run_pipes_after_broken(&mut self, collected: Vec<OutEntry>) {
        for entry in self.outputs.drain(..).chain(collected.into_iter().rev()) {
            if let Output::Pipe(p) = entry.output {
                let _ = p.close();
            }
        }
        self.close_inputs(0);
    }

    /// Finalisation's close of one pipe: flush what is buffered,
    /// EOF, wait, status ignored, every pipe tried whatever
    /// another did. A flush failure is fatal worded for the end,
    /// or `ERRNO` set under the pipe's policy; an indicator
    /// already standing with nothing to flush is fatal
    /// `reason unknown` once its policy is gone. In cleanup
    /// after a fatal, or once finalisation has a fatal of its
    /// own, the close is silent: the command still gets its
    /// bytes, its EOF and its wait, and nothing is reported
    /// again.
    fn finish_pipe(&mut self, entry: OutEntry, outcome: &mut FinishOutcome, cleanup_after_fatal: bool) {
        let Output::Pipe(p) = entry.output else {
            return;
        };
        let pending = p.pending;
        let (_, failed) = p.close();
        if cleanup_after_fatal || outcome.new_fatal.is_some() {
            return;
        }
        if let Some(e) = failed {
            if self.nonfatal(&entry.name) {
                self.set_errno_error(&e);
            } else {
                outcome.new_fatal = Some(flush_message(FlushCtx::Finish, &entry.name, &e));
            }
        } else if pending == Pending::Fatal || (pending == Pending::Nonfatal && !self.nonfatal(&entry.name)) {
            outcome.new_fatal = Some(flush_message_text(FlushCtx::Finish, &entry.name, "reason unknown"));
        }
    }

    /// Ends the output. Files and standard entries are closed in reverse opening order, all of them tried whatever fails; then pipes run in opening order. The shared standard-output buffer is flushed where the first standard-output entry opened after every pipe closes; when every such entry was opened before or between pipes, or only plain output stands in the buffer, it is flushed after the pipes, and the entries deferred until then resolve it in reverse opening order. After a fatal error it is flushed silently before the pipes instead, as gawk puts pending output before a pipe; when the fatal error is met here, only if the entry that failed was opened after every pipe. Each standard entry resolves a fault already standing as it closes, under its own policy. The first fatal error met here stands, worded for the end, and replaces any `exit` code. A broken pipe met flushing the shared buffer ends the program with status 141: what is not closed yet stays unflushed, but every pipe already open still runs, as gawk's commands do when it dies on the pipe. After a fatal error in the program its message stands and nothing is reported again.
    /// @param cleanup_after_fatal: whether a fatal error in the program came before.
    fn finish_inner(&mut self, cleanup_after_fatal: bool) -> FinishOutcome {
        if self.finished {
            return FinishOutcome::default();
        }
        self.finished = true;
        if self.dead_broken {
            self.run_pipes_after_broken(Vec::new());
            let _ = self.err.flush();
            return FinishOutcome::default();
        }
        let mut outcome = FinishOutcome::default();
        let entry_name = self.stdout_entry_name();
        let mut stdout_done = false;
        // Pending standard output goes before the pipes in
        // cleanup after a fatal, and when finalisation's own
        // fatal is met before any pipe is collected (its entry
        // opened after every pipe); see the ordering above.
        let mut stdout_before_pipes = cleanup_after_fatal;
        let mut deferred_stdout: Vec<String> = Vec::new();
        let mut pipes: Vec<OutEntry> = Vec::new();
        while let Some(entry) = self.outputs.pop() {
            self.close_inputs(entry.seq);
            match entry.output {
                Output::Stdout => {
                    if self.out_fault {
                        self.finish_stdout(Some(&entry.name), &mut outcome, cleanup_after_fatal);
                    } else if !stdout_done && !self.out.buf.is_empty() {
                        if pipes.is_empty() {
                            stdout_done = true;
                            if self.finish_stdout(Some(&entry.name), &mut outcome, cleanup_after_fatal) {
                                self.run_pipes_after_broken(pipes);
                                let _ = self.err.flush();
                                return outcome;
                            }
                        } else {
                            deferred_stdout.push(entry.name);
                        }
                    }
                }
                Output::Stderr => {
                    if self.err_fault && !cleanup_after_fatal && outcome.new_fatal.is_none() && !self.nonfatal(&entry.name) {
                        outcome.new_fatal = Some(flush_message_text(FlushCtx::Finish, &entry.name, "reason unknown"));
                    }
                }
                Output::File(mut f) => match f.pending {
                    Pending::Fatal => {
                        if !cleanup_after_fatal && outcome.new_fatal.is_none() {
                            outcome.new_fatal = Some(flush_message_text(FlushCtx::Finish, &entry.name, "reason unknown"));
                        }
                    }
                    Pending::Nonfatal => {
                        if !self.nonfatal(&entry.name) && outcome.new_fatal.is_none() {
                            outcome.new_fatal = Some(flush_message_text(FlushCtx::Finish, &entry.name, "reason unknown"));
                        }
                    }
                    Pending::No => {
                        if let Err(e) = f.writer.flush() {
                            f.writer.discard();
                            if self.nonfatal(&entry.name) {
                                self.set_errno_error(&e);
                            } else if outcome.new_fatal.is_none() {
                                outcome.new_fatal = Some(flush_message(FlushCtx::Finish, &entry.name, &e));
                            }
                        }
                    }
                },
                Output::Pipe(_) => pipes.push(entry),
            }
            if outcome.new_fatal.is_some() && pipes.is_empty() {
                stdout_before_pipes = true;
            }
        }
        if !stdout_done && stdout_before_pipes {
            // Fatal cleanup: pending standard output goes out
            // before the pipes, silently, whichever side wrote
            // it and wherever its entry stood among them.
            stdout_done = true;
            if deferred_stdout.is_empty() {
                self.finish_stdout(entry_name.as_deref(), &mut outcome, cleanup_after_fatal);
            } else {
                for name in &deferred_stdout {
                    self.finish_stdout(Some(name), &mut outcome, cleanup_after_fatal);
                }
            }
        }
        while let Some(entry) = pipes.pop() {
            self.finish_pipe(entry, &mut outcome, cleanup_after_fatal);
        }
        self.close_inputs(0);
        if !stdout_done {
            if deferred_stdout.is_empty() {
                self.finish_stdout(entry_name.as_deref(), &mut outcome, cleanup_after_fatal);
            } else {
                for name in &deferred_stdout {
                    if self.finish_stdout(Some(name), &mut outcome, cleanup_after_fatal) {
                        break;
                    }
                }
            }
        }
        let _ = self.err.flush();
        outcome
    }

    /// Finalisation on its own (after the program, or from the
    /// caller after a fatal error it reported itself).
    pub(super) fn finish(&mut self) -> R<()> {
        let outcome = self.finish_inner(false);
        if let Some(message) = outcome.new_fatal {
            return fatal(message);
        }
        if self.broken {
            return Err(Box::new(Jump::Away(Flow::Exit)));
        }
        Ok(())
    }

    /// How `RS` ends records, kept in `record_end` until `RS` or `IGNORECASE` is assigned.
    fn read_rs(&mut self) -> R<()> {
        if self.record_end.is_some() {
            return Ok(());
        }
        let rs = self.gstr(RS);
        let mut chars = rs.chars();
        self.record_end = Some(match (chars.next(), chars.next()) {
            (None, _) => Rs::Paragraph,
            (Some('\n'), None) => Rs::Line,
            (Some(_), None) => Rs::Text(rawbytes::encode(&rs).into_owned()),
            _ => Rs::Regex(self.regex(&rs)?),
        });
        Ok(())
    }

    /// Reads the main input's next record, through the files `ARGV` names. A file that a read error ended stands [`Main::Ended`] until this is asked again: its `ENDFILE` rules run then, with the error's `ERRNO` still standing, before the next operand's `BEGINFILE` clears it.
    /// @param is_record: whether it is to be `$0`; else it is left in `incoming`.
    fn next_main(&mut self, is_record: bool) -> R<MainNext> {
        self.line = None;
        loop {
            if matches!(self.main, Some(Main::Ended)) {
                self.end_file()?;
            }
            if self.main.is_none() && !self.open_next()? {
                return Ok(MainNext::Eof);
            }
            self.read_rs()?;
            let rs = self.record_end.as_ref().expect("read above");
            let reader = match self.main.as_mut() {
                Some(Main::File(reader)) => reader,
                _ => self.stdin.get_or_insert_with(|| Reader::new((self.host.stdin)(), self.host.chars)),
            };
            match reader.record(rs, if is_record { &mut self.record } else { &mut self.incoming }) {
                Ok(Some(ended)) => {
                    self.note_end(ended);
                    self.nr += 1.0;
                    self.fnr += 1.0;
                    if is_record {
                        self.start_record()?;
                    }
                    return Ok(MainNext::Record);
                }
                Ok(None) => self.end_file()?,
                Err(e) => {
                    let name = self.gstr(FILENAME).to_string();
                    self.set_errno_error(&e);
                    self.main = Some(Main::Ended);
                    return Ok(MainNext::ReadError(name, e));
                }
            }
        }
    }

    /// Ends the current main input file: its `ENDFILE` rules run. A
    /// `nextfile` reaching here through a function call is fatal, as
    /// gawk has it; the direct statement is rejected when parsing.
    fn end_file(&mut self) -> R<()> {
        if self.main.take().is_some() {
            let prog = self.prog;
            for s in &prog.end_file {
                match settled(self.exec(s))? {
                    Flow::On => {}
                    Flow::NextFile => return fatal("`nextfile' cannot be called from a `ENDFILE' rule"),
                    away => return Err(Box::new(Jump::Away(away))),
                }
            }
        }
        Ok(())
    }

    /// Opens the next main input file; false when there is none.
    fn open_next(&mut self) -> R<bool> {
        loop {
            if self.argi >= self.argument_count() {
                if self.any_file {
                    return Ok(false);
                }
                self.any_file = true;
                // gawk names standard input `-` when no file was given.
                self.globals[FILENAME] = Cell::Val(Value::str("-"));
                self.main = Some(Main::Stdin);
                self.fnr = 0.0;
                if self.begin_file("-", Opened::Yes)? {
                    return Ok(true);
                }
                continue;
            }
            let argv = self.array_of(ARGV);
            let arg = argv.borrow().get(&self.argi.to_string()).map(|v| v.text("%.6g"));
            self.argi += 1;
            let Some(arg) = arg else { continue };
            if arg.is_empty() {
                continue;
            }
            if let Some((name, value)) = assignment(&arg) {
                self.assign_text(name, value)?;
                continue;
            }
            self.any_file = true;
            self.globals[FILENAME] = Cell::Val(Value::Str(arg.clone()));
            self.fnr = 0.0;
            // The open is attempted before `BEGINFILE` runs (#20):
            // its result sets `ERRNO` for the rule, and `nextfile`
            // there can still skip a file that did not open.
            let opened = if is_stdin_name(&arg) {
                self.main = Some(Main::Stdin);
                Opened::Yes
            } else if let Some(file) = (self.host.device)(&arg) {
                self.main = Some(Main::File(Reader::new(file, self.host.chars)));
                Opened::Yes
            } else {
                match input::Source::open(&(self.host.path)(&arg)) {
                    Ok(source) => {
                        let is_file = source.is_regular();
                        self.main = Some(Main::File(Reader { is_file, ..Reader::new(source, self.host.chars) }));
                        Opened::Yes
                    }
                    Err(e) if e.kind() == io::ErrorKind::IsADirectory => Opened::Directory,
                    Err(e) => Opened::Failed(e),
                }
            };
            if self.begin_file(&arg, opened)? {
                return Ok(true);
            }
        }
    }

    /// Runs `BEGINFILE` for a file of the main input; true when its records are to be read, false when it is skipped and the next argument is to be tried. `ERRNO` and `PROCINFO["errno"]` follow the open result before the rule runs, cleared on success whether or not a rule exists, and `$0` and the fields are cleared, as gawk does (#20). `nextfile` in the rule skips the file: `ENDFILE` runs only for a file that opened. Without it a directory is warned about and skipped, and any other failure is the usual cannot-open fatal, both after the rule.
    /// @param arg: the file's name; @param opened: how its open went.
    fn begin_file(&mut self, arg: &str, opened: Opened) -> R<bool> {
        self.record.clear();
        self.whole = None;
        self.fields.clear();
        self.split_done = true;
        self.split_pos = 0;
        self.dirty = false;
        self.nf = 0;
        match &opened {
            Opened::Yes => self.clear_errno(),
            Opened::Directory => self.set_errno("Is a directory", if cfg!(unix) { Some(21) } else { None }),
            Opened::Failed(e) => self.set_errno_error(e),
        }
        let prog = self.prog;
        for s in &prog.begin_file {
            match settled(self.exec(s))? {
                Flow::On => {}
                Flow::NextFile => {
                    if matches!(opened, Opened::Yes) {
                        self.end_file()?;
                    }
                    return Ok(false);
                }
                away => return Err(Box::new(Jump::Away(away))),
            }
        }
        match opened {
            Opened::Yes => Ok(true),
            Opened::Directory => {
                self.silent_flush_stdout();
                // As in `warn_at`: a diagnostic that itself
                // fails is dropped, but leaves standard
                // error's indicator standing.
                let written = writeln!(self.err, "awk: warning: command line argument `{arg}' is a directory: skipped")
                    .and_then(|()| self.err.flush());
                if written.is_err() {
                    self.err_fault = true;
                }
                Ok(false)
            }
            Opened::Failed(e) => fatal(format!("cannot open file `{arg}' for reading: {}", os_error_text(&e))),
        }
    }

    /// `getline`: 1, 0 at the end, or -1. Where an error of a name was already reported, the next `getline` finds its end and leaves `ERRNO` standing.
    /// @param source: what it reads. @param target: gets the record; `$0` where there is none.
    fn getline(&mut self, source: &Source, target: Option<&Expr>) -> R<f64> {
        let place = match target {
            Some(t) => Some(self.place(t)?),
            None => None,
        };
        match source {
            Source::Main => match self.next_main(target.is_none())? {
                MainNext::Record => {}
                MainNext::Eof => return Ok(0.0),
                // A read error is -1 with `ERRNO` already set,
                // never fatal, and `NONFATAL` changes nothing;
                // the file stands ended for the next main read.
                MainNext::ReadError(..) => return Ok(-1.0),
            },
            Source::File(e) | Source::Command(e) => {
                let command = matches!(source, Source::Command(_));
                let name = self.eval(e)?;
                self.read_rs()?;
                let Some(i) = self.input(&name, command) else { return Ok(-1.0) };
                if self.inputs[i].input.failed {
                    return Ok(0.0);
                }
                let reader = match &mut self.inputs[i].input.reader {
                    Some(reader) => reader,
                    None => self.stdin.get_or_insert_with(|| Reader::new((self.host.stdin)(), self.host.chars)),
                };
                let rs = self.record_end.as_ref().expect("read above");
                match reader.record(rs, if target.is_none() { &mut self.record } else { &mut self.incoming }) {
                    Ok(Some(ended)) => {
                        self.note_end(ended);
                        if command {
                            self.nr += 1.0;
                        }
                        if target.is_none() {
                            self.start_record()?;
                        }
                    }
                    Ok(None) => return Ok(0.0),
                    Err(e) => {
                        self.inputs[i].input.failed = true;
                        self.set_errno_error(&e);
                        return Ok(-1.0);
                    }
                }
            }
        }
        if let Some(place) = place {
            self.set_place(place, Value::input(&self.incoming))?;
        }
        Ok(1.0)
    }

    /// Which open input a `getline` reads, opened if it is not; nothing, with `ERRNO` set, when it cannot be, so that the next `getline` tries again. An input file and an input pipe of one name are two (#17); standard input is a logical file of its literal name over the shared reader. Nothing is flushed before a command starts: what was printed before it comes after its own output.
    /// @param name: the file's or the command's. @param command: which it is.
    fn input(&mut self, name: &Value, command: bool) -> Option<usize> {
        let name = self.text(name);
        if let Some(i) = self.inputs.iter().position(|entry| entry.name == *name && entry.input.command.is_some() == command) {
            return Some(i);
        }
        let name = name.to_string();
        let input = if !command && is_stdin_name(&name) {
            Input { reader: None, command: None, failed: false }
        } else if command {
            match (self.host.read_from)(&name) {
                Ok(source) => Input { command: Some(source.wait), ..Input::of(source.reader, self.host.chars) },
                Err(message) => {
                    self.set_errno(&message, None);
                    return None;
                }
            }
        } else if let Some(file) = (self.host.device)(&name) {
            Input::of(file, self.host.chars)
        } else {
            match input::Source::open(&(self.host.path)(&name)) {
                Ok(source) => Input::of(source, self.host.chars),
                Err(e) if e.kind() == io::ErrorKind::IsADirectory => {
                    self.set_errno("Is a directory", if cfg!(unix) { Some(21) } else { None });
                    return None;
                }
                Err(e) => {
                    self.set_errno_error(&e);
                    return None;
                }
            }
        };
        let seq = self.next_redirect_seq();
        self.inputs.push(InEntry { name, seq, input });
        Some(self.inputs.len() - 1)
    }

    // The program.

    /// Runs the program; returns how it ended (a fatal message, if
    /// any). A fatal error is not reported until cleanup has run:
    /// good output still flushes and pipes still run, and the
    /// original message stands. Finalisation's own fatal carries no
    /// program location, only the input file and record when one
    /// was read.
    pub(super) fn run(&mut self) -> Result<(), String> {
        let prog = self.prog;
        let mut exited = false;
        let mut fatal_message: Option<String> = None;
        for s in &prog.begin {
            let outcome = self.exec(s);
            match failure(outcome) {
                Ok(Flow::Exit) => {
                    exited = true;
                    break;
                }
                Ok(_) => {}
                Err(message) => {
                    fatal_message = Some(message);
                    break;
                }
            }
        }
        let reads = !prog.rules.is_empty() || !prog.end.is_empty() || !prog.begin_file.is_empty() || !prog.end_file.is_empty();
        if fatal_message.is_none() && !exited && reads {
            fatal_message = failure(self.main_loop().map(|()| Flow::On)).err();
        }
        if fatal_message.is_none() && !self.broken {
            for s in &prog.end {
                let outcome = self.exec(s);
                match failure(outcome) {
                    Ok(Flow::Exit) => break,
                    Ok(_) => {}
                    Err(message) => {
                        fatal_message = Some(message);
                        break;
                    }
                }
            }
        }
        if let Some(message) = fatal_message {
            self.finish_inner(true);
            return Err(message);
        }
        let outcome = self.finish_inner(false);
        match outcome.new_fatal {
            Some(message) => {
                self.unlocated_fatal = true;
                Err(message)
            }
            None => Ok(()),
        }
    }

    /// The main input's next record where nothing but a line is to be read: the last one was a line of the same file, and this one was read with it.
    #[inline]
    fn next_line(&mut self) -> R<bool> {
        if !self.is_rt_newline || !matches!(self.record_end, Some(Rs::Line)) {
            return Ok(false);
        }
        let is_new = self.wanted.as_ref().is_none_or(|(icase, _)| *icase != self.icase);
        if is_new {
            self.wanted = Some((self.icase, self.lines_wanted()?));
        }
        let next = match &self.wanted {
            // Within a range each record counts.
            Some((_, Wanted::Some { .. })) if self.ranges.iter().any(|is_on| *is_on) => self.nr + 1.0,
            Some((_, Wanted::Some { numbers, .. })) if numbers.is_empty() => f64::INFINITY,
            Some((_, Wanted::Some { numbers, .. })) => numbers.iter().map(|e| self.next_number(e)).fold(f64::INFINITY, f64::min),
            _ => 0.0,
        };
        let is_last =
            next == f64::INFINITY && self.prog.end.is_empty() && self.prog.end_file.is_empty() && self.argi >= self.argument_count();
        let Some(reader) = main_reader(&mut self.main, &mut self.stdin) else { return Ok(false) };
        if is_new {
            reader.hits.clear();
        }
        let (passed, known, is_told) = match &self.wanted {
            Some((_, Wanted::Some { lines, only, is_all, .. })) => {
                if is_last && lines.is_empty() && reader.is_file {
                    // Nothing asks how many records there are.
                    reader.close();
                }
                // As many as there is no other number for.
                let passed = reader.skip(lines, (next - self.nr - 1.0).max(0.0) as u64);
                (passed.count, only.filter(|_| passed.is_hit).map(|id| (id, self.icase)), *is_all && passed.is_hit)
            }
            _ => (0, None, false),
        };
        let line = reader.line();
        if self.prog.takes_record
            && let Some(line) = line
        {
            reader.copy(line, &mut self.record);
        }
        let count = (passed + u64::from(line.is_some())) as f64;
        self.nr += count;
        self.fnr += count;
        if line.is_some() {
            self.start_record()?;
            (self.known, self.line, self.is_unread, self.is_told) = (known, line, !self.prog.takes_record, is_told);
        }
        Ok(line.is_some())
    }

    /// How many arguments there are, as `ARGC` has it.
    fn argument_count(&self) -> usize {
        if let Cell::Val(count) = &self.globals[ARGC] { count.num() as usize } else { 0 }
    }

    /// Which lines the rules look at.
    fn lines_wanted(&mut self) -> R<Wanted<'p>> {
        let prog = self.prog;
        let (mut ids, mut numbers) = (vec![], vec![]);
        for rule in &prog.rules {
            let (Pattern::Expr(e) | Pattern::Range(e, _)) = &rule.pattern else { return Ok(Wanted::All) };
            if let Some(needed) = needs(e) {
                ids.extend(needed);
            } else if is_by_number(e) {
                numbers.push(e);
            } else {
                return Ok(Wanted::All);
            }
        }
        let mut parts = vec![];
        let mut is_all = match &prog.rules[..] {
            [Rule { pattern: Pattern::Expr(e), .. }] if numbers.is_empty() => demands(e, &mut parts),
            _ => false,
        };
        if parts.is_empty() && !ids.is_empty() {
            parts.push(ids);
        }
        let only = if let [part] = &parts[..] { if let [id] = part[..] { Some(id) } else { None } } else { None };
        let mut lines = vec![];
        for part in parts {
            let mut patterns = Some(vec![]);
            for id in part {
                let pattern = self.constant(id)?.borrow().of_lines();
                patterns = patterns.zip(pattern).map(|(mut patterns, pattern)| {
                    patterns.push(pattern);
                    patterns
                });
            }
            let Some(found) = patterns.and_then(LineSearch::any_of) else {
                // Those that the parts before it find are all that it can hold for.
                is_all = false;
                break;
            };
            lines.push(found);
        }
        if lines.is_empty() && prog.rules.len() > numbers.len() {
            return Ok(Wanted::All);
        }
        Ok(Wanted::Some { lines, numbers, only, is_all })
    }

    /// The number of the next record that a condition can hold for, or one before that. @param e: a condition by [`is_by_number`].
    fn next_number(&self, e: &Expr) -> f64 {
        match e {
            Expr::Group(inner) => self.next_number(inner),
            Expr::And(first, second) if is_by_number(second) => self.next_number(first).max(self.next_number(second)),
            Expr::And(first, _) => self.next_number(first),
            Expr::Or(first, second) => self.next_number(first).min(self.next_number(second)),
            Expr::Cmp(op, first, second) => {
                let (op, count, limit) = match (&**first, &**second) {
                    (Expr::Var(Var::Global(count @ (NR | FNR))), _) => (*op, *count, second),
                    (_, Expr::Var(Var::Global(count))) => (op.turned(), *count, first),
                    _ => return self.nr + 1.0,
                };
                let before = if count == NR { self.nr } else { self.fnr };
                let Some(limit) = self.plain_num(limit).filter(|limit| !limit.is_nan()) else { return self.nr + 1.0 };
                let next = match op {
                    CmpOp::Lt if before + 1.0 >= limit => f64::INFINITY,
                    CmpOp::Le if before + 1.0 > limit => f64::INFINITY,
                    CmpOp::Eq if before >= limit => f64::INFINITY,
                    CmpOp::Lt | CmpOp::Le | CmpOp::Ne => before + 1.0,
                    CmpOp::Eq | CmpOp::Ge | CmpOp::Gt => limit.floor().max(before + 1.0),
                };
                self.nr + (next - before)
            }
            _ => self.nr + 1.0,
        }
    }

    /// Runs the rules for each record of the main input.
    fn main_loop(&mut self) -> R<()> {
        loop {
            match if self.next_line()? { MainNext::Record } else { self.next_main(true)? } {
                MainNext::Record => {}
                MainNext::Eof => return Ok(()),
                MainNext::ReadError(name, e) => {
                    if self.prog.end_file.is_empty() {
                        return fatal(format!("error reading input file `{name}': {}", os_error_text(&e)));
                    }
                    // With `ENDFILE` rules the error ends the
                    // file instead: asking again runs them with
                    // `ERRNO` standing, then the next operand
                    // reads and the status stays 0.
                    continue;
                }
            }
            match settled(self.rules())? {
                Flow::On | Flow::Next => {}
                Flow::NextFile => self.end_file()?,
                away => return Err(Box::new(Jump::Away(away))),
            }
        }
    }

    /// Runs the rules the record fits, up to a statement that leads away.
    fn rules(&mut self) -> R<Flow> {
        let prog = self.prog;
        for (i, rule) in prog.rules.iter().enumerate() {
            self.at = Some(rule.at);
            let hit = match &rule.pattern {
                Pattern::All => true,
                Pattern::Expr(e) => std::mem::take(&mut self.is_told) || self.truth(e)?,
                Pattern::Range(from, to) => {
                    if self.ranges[i] {
                        if self.truth(to)? {
                            self.ranges[i] = false;
                        }
                        true
                    } else if self.truth(from)? {
                        if !self.truth(to)? {
                            self.ranges[i] = true;
                        }
                        true
                    } else {
                        false
                    }
                }
            };
            if !hit {
                continue;
            }
            match &rule.action {
                Some(body) => {
                    let flow = self.block(body)?;
                    if flow != Flow::On {
                        return Ok(flow);
                    }
                }
                None => self.print(&[], false, None)?,
            }
        }
        Ok(Flow::On)
    }

    /// The input file and record, once a record was read from it, as
    /// gawk names them in a message prefix.
    fn record_prefix(&self) -> String {
        let file = self.gstr(FILENAME);
        if self.fnr > 0.0 && !file.is_empty() { format!("(FILENAME={file} FNR={}) ", self.fnr) } else { String::new() }
    }

    /// Finalisation's prefix: no program location, but the input
    /// file and record when one was read, for its warning and its
    /// fatal alike.
    fn finish_prefix(&self) -> String {
        format!("awk: {}", self.record_prefix())
    }

    /// Where a fatal error happened, as gawk names it: the program line once
    /// something ran, and the input file once a record was read from it.
    /// Finalisation's fatal has no program location.
    pub(super) fn fatal_prefix(&self) -> String {
        if self.unlocated_fatal {
            return self.finish_prefix();
        }
        let mut s = String::from("awk: ");
        if let Some(at) = self.at {
            s.push_str(&(self.host.place)(at));
            s.push_str(": ");
        }
        s.push_str(&self.record_prefix());
        s
    }

    pub(super) fn err(&mut self) -> &mut dyn Write {
        self.silent_flush_stdout();
        &mut *self.err
    }

    // Built-in functions.

    fn arg(&mut self, args: &[Expr], i: usize) -> R<Value> {
        match args.get(i) {
            Some(e) => self.eval(e),
            None => Ok(Value::Uninit),
        }
    }

    /// An argument's text, empty where there is none. @param args: the arguments. @param i: which.
    fn arg_text(&mut self, args: &[Expr], i: usize) -> R<Text> {
        if let Some(Expr::Str(text)) = args.get(i) {
            return Ok(text.clone());
        }
        let v = self.arg(args, i)?;
        Ok(self.text(&v))
    }

    /// An argument as a number, 0 where there is none. @param args: the arguments. @param i: which.
    fn arg_num(&mut self, args: &[Expr], i: usize) -> R<f64> {
        args.get(i).map_or(Ok(0.0), |e| self.num(e))
    }

    /// The first argument's text, where the others can be worked out without changing it: left where it lies until [`Self::look`] reads it.
    /// Else it is worked out now, before them. @param args: the arguments.
    fn first_text<'e>(&mut self, args: &'e [Expr]) -> R<Result<Seen<'e>, Text>> {
        if args.iter().skip(1).all(is_still)
            && let Some(first) = args.first()
            && let Some(seen) = self.see(first)?
        {
            return Ok(Ok(seen));
        }
        Ok(Err(self.arg_text(args, 0)?))
    }

    /// The text [`Self::first_text`] gave. @param first: what it gave. @param room: where a number is written.
    fn read_first<'a>(&'a self, first: &'a Result<Seen<'a>, Text>, room: &'a mut String) -> &'a str {
        match first {
            Ok(seen) => self.read(self.look(*seen), room),
            Err(text) => text,
        }
    }

    fn need(&self, args: &[Expr], n: usize, name: &str) -> R<()> {
        if args.len() < n {
            return fatal(format!("{name}: called with too few arguments"));
        }
        Ok(())
    }

    /// The built-in functions that give a number and that programs call for every record. @param b: which. @param args: its arguments.
    fn count(&mut self, b: Builtin, args: &[Expr]) -> R<f64> {
        match b {
            Builtin::Length => {
                let Some(e) = args.first() else {
                    self.rebuild();
                    return Ok(characters(&self.record));
                };
                if let Expr::Var(v) = e
                    && let Cell::Arr(a) = self.cell_ref(*v)
                {
                    return Ok(a.borrow().len() as f64);
                }
                let first = self.first_text(args)?;
                Ok(characters(self.read_first(&first, &mut String::new())))
            }
            Builtin::Index => {
                self.need(args, 2, "index")?;
                let first = self.first_text(args)?;
                let second = if args.len() == 2 { self.first_text(&args[1..])? } else { Err(self.arg_text(args, 1)?) };
                let (mut room, mut other) = (String::new(), String::new());
                let (text, wanted) = (self.read_first(&first, &mut room), self.read_first(&second, &mut other));
                Ok(if self.icase {
                    place_of(&wanted.to_lowercase(), &text.to_lowercase(), &mut None)
                } else {
                    place_of(wanted, text, &mut self.finder.borrow_mut())
                })
            }
            Builtin::Split => self.split(args),
            Builtin::Sub | Builtin::Gsub => self.replace(b, args),
            _ => Ok(self.arg_num(args, 0)?.trunc()),
        }
    }

    /// What `substr` is asked for: its text as [`Self::first_text`] gives it, where the part starts and how long it is. @param args: its arguments.
    fn part<'e>(&mut self, args: &'e [Expr]) -> R<(Result<Seen<'e>, Text>, f64, f64)> {
        self.need(args, 2, "substr")?;
        let first = self.first_text(args)?;
        let start = self.num(&args[1])?;
        let length = args.get(2).map_or(Ok(f64::INFINITY), |e| self.num(e))?;
        Ok((first, start, length))
    }

    /// The part [`Self::part`] tells of. @param part: what it gave. @param room: as [`Self::read_first`] has it.
    fn read_part<'a>(&'a self, part: &'a (Result<Seen<'a>, Text>, f64, f64), room: &'a mut String) -> &'a str {
        substr(self.read_first(&part.0, room), part.1, part.2)
    }

    /// @param b: built-in function.
    /// @param args: argument expressions.
    fn builtin(&mut self, b: Builtin, args: &[Expr]) -> R<Value> {
        // @param x: the result.
        let num = |x: f64| Ok(Value::Num(x));
        match b {
            Builtin::Length | Builtin::Index | Builtin::Split | Builtin::Int | Builtin::Sub | Builtin::Gsub => num(self.count(b, args)?),
            Builtin::Substr => {
                let part = self.part(args)?;
                let mut room = String::new();
                Ok(Value::str(self.read_part(&part, &mut room)))
            }
            Builtin::Patsplit => {
                self.need(args, 2, "patsplit")?;
                let s = self.arg_text(args, 0)?;
                let a = self.array_arg(&args[1], "patsplit", "second")?;
                let re = match args.get(2) {
                    Some(e) => self.regex_arg(e)?,
                    None => {
                        let fpat = self.gstr(FPAT);
                        self.regex(&fpat)?
                    }
                };
                let (fields, seps) = Self::pattern_split(&re, &s)?;
                let count = fields.len();
                a.borrow_mut().fill(fields.into_iter().map(Value::Input));
                if let Some(e) = args.get(3) {
                    let sa = self.array_arg(e, "patsplit", "fourth")?;
                    let mut sa = sa.borrow_mut();
                    sa.clear();
                    for (i, sep) in seps.into_iter().enumerate() {
                        sa.set(Key::Int(i as i64), Value::Str(sep));
                    }
                }
                num(count as f64)
            }
            Builtin::Gensub => {
                self.need(args, 3, "gensub")?;
                let re = self.regex_arg(&args[0])?;
                let repl = self.arg_text(args, 1)?;
                let how = self.arg(args, 2)?;
                let which = match how.look() {
                    Look::Str(s) | Look::Input(s) if s.starts_with(['g', 'G']) => 0,
                    v => {
                        let n = v.num();
                        if n >= 1.0 { n as usize } else { 1 }
                    }
                };
                let target = match args.get(3) {
                    Some(_) => self.arg(args, 3)?,
                    None => self.get_field(0)?,
                };
                let target = self.text(&target);
                let mut out = self.room();
                substitute(&re, &target, &repl, which, true, &mut out)?;
                let value = Value::str(&out);
                self.give(out);
                Ok(value)
            }
            Builtin::Match => {
                self.need(args, 2, "match")?;
                let s = self.arg_text(args, 0)?;
                let re = self.regex_arg(&args[1])?;
                // @param b: a byte's place.
                let chars = |b: usize| s[..b].chars().count();
                let Some(e) = args.get(2) else {
                    let (start, len) = match find(&re, &s, 0)? {
                        Some((from, to)) => ((chars(from) + 1) as f64, s[from..to].chars().count() as f64),
                        None => (0.0, -1.0),
                    };
                    self.globals[RSTART] = Cell::Val(Value::Num(start));
                    self.globals[RLENGTH] = Cell::Val(Value::Num(len));
                    return num(start);
                };
                let regs = find_groups(&re, &s, 0)?;
                let a = self.array_arg(e, "match", "third")?;
                let mut a = a.borrow_mut();
                a.clear();
                let (start, len) = match &regs {
                    Some(regs) => {
                        let (ms, me) = regs[0].unwrap_or((0, 0));
                        let subsep = self.gstr(SUBSEP);
                        for (g, r) in regs.iter().enumerate() {
                            if let Some((gs, ge)) = r {
                                a.set(Key::Int(g as i64), Value::input(&s[*gs..*ge]));
                                a.set(format!("{g}{subsep}start").as_str(), Value::Num((chars(*gs) + 1) as f64));
                                a.set(format!("{g}{subsep}length").as_str(), Value::Num(s[*gs..*ge].chars().count() as f64));
                            }
                        }
                        ((chars(ms) + 1) as f64, s[ms..me].chars().count() as f64)
                    }
                    None => (0.0, -1.0),
                };
                self.globals[RSTART] = Cell::Val(Value::Num(start));
                self.globals[RLENGTH] = Cell::Val(Value::Num(len));
                num(start)
            }
            Builtin::Sprintf => {
                self.need(args, 1, "sprintf")?;
                let mut text = self.room();
                self.format(&mut text, args)?;
                let value = Value::str(&text);
                self.give(text);
                Ok(value)
            }
            Builtin::Sin => num(self.arg_num(args, 0)?.sin()),
            Builtin::Cos => num(self.arg_num(args, 0)?.cos()),
            Builtin::Atan2 => {
                let y = self.arg_num(args, 0)?;
                let x = self.arg_num(args, 1)?;
                num(y.atan2(x))
            }
            Builtin::Exp => num(self.arg_num(args, 0)?.exp()),
            Builtin::Log => num(self.arg_num(args, 0)?.ln()),
            Builtin::Sqrt => num(self.arg_num(args, 0)?.sqrt()),
            Builtin::Rand => num(self.random.rand()),
            Builtin::Srand => {
                let old = self.seed;
                let seed = match args.first() {
                    Some(_) => self.arg(args, 0)?.num().trunc(),
                    None => SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |d| d.as_secs() as f64),
                };
                self.seed = seed;
                self.random.seed(seed as i64 as u32);
                num(old)
            }
            Builtin::Tolower | Builtin::Toupper => {
                let first = self.first_text(args)?;
                let mut out = self.room();
                let mut room = String::new();
                let text = self.read_first(&first, &mut room);
                match (text.is_ascii(), b == Builtin::Tolower) {
                    (true, is_lower) => {
                        out.push_str(text);
                        if is_lower { out.make_ascii_lowercase() } else { out.make_ascii_uppercase() }
                    }
                    (false, true) => out.push_str(&text.to_lowercase()),
                    (false, false) => out.push_str(&text.to_uppercase()),
                }
                let value = Value::str(&out);
                self.give(out);
                Ok(value)
            }
            Builtin::System => {
                let cmd = self.arg_text(args, 0)?;
                // A fatal flush means the command does not run.
                self.flush_all(FlushCtx::BeforeSystem)?;
                match (self.host.exec)(&cmd) {
                    Ok(status) => num(f64::from(status)),
                    Err(_) => num(-1.0),
                }
            }
            Builtin::Close => {
                let name = self.arg_text(args, 0)?;
                num(self.close(&name)?)
            }
            Builtin::Fflush => {
                if args.is_empty() {
                    return num(self.fflush(None)?);
                }
                let name = self.arg_text(args, 0)?;
                num(self.fflush(Some(&name))?)
            }
            Builtin::Asort | Builtin::Asorti => {
                let name = if b == Builtin::Asort { "asort" } else { "asorti" };
                self.need(args, 1, name)?;
                let src = self.array_arg(&args[0], name, "first")?;
                let mut items: Vec<Value> = if b == Builtin::Asort {
                    src.borrow().values().cloned().collect()
                } else {
                    src.borrow().keys().map(|key| Value::Str(key.text())).collect()
                };
                if b == Builtin::Asort {
                    items.sort_by(sort_order);
                } else {
                    items.sort_by(compare_text);
                }
                let dest = match args.get(1) {
                    Some(e) => self.array_arg(e, name, "second")?,
                    None => src,
                };
                let n = items.len();
                dest.borrow_mut().fill(items.into_iter());
                num(n as f64)
            }
            Builtin::Strftime => {
                let fmt = match args.first() {
                    Some(_) => self.arg_text(args, 0)?.to_string(),
                    None => "%a %b %e %H:%M:%S %Z %Y".to_string(),
                };
                let when = match args.get(1) {
                    Some(_) => self.arg(args, 1)?.num().trunc() as i64,
                    None => now_secs(),
                };
                let utc = args.get(2).is_some() && self.arg(args, 2)?.truthy();
                let tz = if utc { jiff::tz::TimeZone::UTC } else { crate::ls::time_zone(self.host.tz.as_deref()) };
                Ok(Value::str(&brush_core::strftime::strftime(&fmt, when, &tz)))
            }
            Builtin::Systime => num(now_secs() as f64),
            Builtin::Mktime => {
                let spec = self.arg_text(args, 0)?;
                let utc = args.get(1).is_some() && self.arg(args, 1)?.truthy();
                let tz = if utc { jiff::tz::TimeZone::UTC } else { crate::ls::time_zone(self.host.tz.as_deref()) };
                num(mktime(&spec, &tz).map_or(-1.0, |s| s as f64))
            }
            Builtin::Strtonum => {
                let v = self.arg(args, 0)?;
                if let Value::Num(n) = v {
                    return num(n);
                }
                num(strtonum(&self.text(&v)))
            }
            Builtin::And | Builtin::Or | Builtin::Xor => {
                let name = match b {
                    Builtin::And => "and",
                    Builtin::Or => "or",
                    _ => "xor",
                };
                if args.len() < 2 {
                    return fatal(format!("{name}: called with less than two arguments"));
                }
                let mut acc = self.bits(args, 0, name)?;
                for i in 1..args.len() {
                    let x = self.bits(args, i, name)?;
                    acc = match b {
                        Builtin::And => acc & x,
                        Builtin::Or => acc | x,
                        _ => acc ^ x,
                    };
                }
                num(acc as f64)
            }
            Builtin::Lshift => {
                let x = self.bits(args, 0, "lshift")?;
                let n = self.bits(args, 1, "lshift")?;
                num((x.checked_shl(n as u32).unwrap_or(0) & MAX_BITS) as f64)
            }
            Builtin::Rshift => {
                let x = self.bits(args, 0, "rshift")?;
                let n = self.bits(args, 1, "rshift")?;
                num(x.checked_shr(n as u32).unwrap_or(0) as f64)
            }
            Builtin::Compl => {
                let x = self.bits(args, 0, "compl")?;
                num((!x & MAX_BITS) as f64)
            }
            Builtin::Typeof => {
                let kind = match args.first() {
                    None => "untyped",
                    Some(Expr::Regex(_)) => "regexp",
                    Some(Expr::Var(v)) => match self.cell(*v).clone() {
                        Cell::Arr(_) => "array",
                        Cell::Uninit => "untyped",
                        Cell::Val(v) => v.type_name(),
                    },
                    Some(e) => {
                        let v = self.eval(e)?;
                        v.type_name()
                    }
                };
                Ok(Value::str(kind))
            }
            Builtin::Isarray => {
                let is = matches!(args.first(), Some(Expr::Var(v)) if matches!(self.cell(*v), Cell::Arr(_)));
                num(if is { 1.0 } else { 0.0 })
            }
        }
    }

    /// An argument of a bit function, as the whole number it works on.
    /// @param args: the function's arguments; @param i: which of them; @param name: the function's.
    fn bits(&mut self, args: &[Expr], i: usize, name: &str) -> R<u64> {
        let v = self.arg_num(args, i)?;
        if v < 0.0 {
            return fatal(format!("{name}: argument {} negative value {} is not allowed", i + 1, num_to_str(v, "%.6g")));
        }
        Ok(v.trunc() as u64)
    }

    /// `split`. @param args: its arguments.
    fn split(&mut self, args: &[Expr]) -> R<f64> {
        self.need(args, 2, "split")?;
        let first = if args.len() < 4 { self.first_text(args)? } else { Err(self.arg_text(args, 0)?) };
        let array = self.array_arg(&args[1], "split", "second")?;
        let mode = match args.get(2) {
            None => fs_split(&self.gstr(FS)),
            Some(Expr::Str(text)) => fs_split(text),
            Some(Expr::Regex(id)) => Split::Regex(Text::from(&self.prog.regexes[*id])),
            Some(e) => {
                let v = self.eval(e)?;
                fs_split(&self.text(&v))
            }
        };
        let mut room = String::new();
        if args.len() < 4 {
            let text = self.read_first(&first, &mut room);
            let mut array = array.borrow_mut();
            let mut filling = array.refill();
            let mut count = 0;
            // @param start: where a field starts; @param end: where it ends.
            let mut add = |start: usize, end: usize| {
                count = filling.push(Value::input(&text[start..end]));
                true
            };
            if split_spans(text, 0, &mode, false, &mut add).is_some() {
                return Ok(count as f64);
            }
        }
        room.clear();
        let text = Text::from(self.read_first(&first, &mut room));
        let (fields, seps) = self.split_text(&text, &mode, false, args.len() > 3)?;
        let count = fields.len();
        array.borrow_mut().fill(fields.into_iter().map(Value::Input));
        if let Some(e) = args.get(3) {
            let sa = self.array_arg(e, "split", "fourth")?;
            let mut sa = sa.borrow_mut();
            sa.clear();
            let first = i64::from(!matches!(mode, Split::Default));
            for (i, sep) in seps.into_iter().enumerate() {
                sa.set(Key::Int(i as i64 + first), Value::Str(sep));
            }
        }
        Ok(count as f64)
    }

    /// `sub` and `gsub`. @param b: which. @param args: its arguments.
    fn replace(&mut self, b: Builtin, args: &[Expr]) -> R<f64> {
        self.need(args, 2, if b == Builtin::Sub { "sub" } else { "gsub" })?;
        let which = usize::from(b == Builtin::Sub);
        let re = self.regex_arg(&args[0])?;
        let repl = self.arg_text(args, 1)?;
        if which == 1 && args.len() == 2 && !repl.contains(['&', '\\']) {
            self.rebuild();
            let Some((start, end)) = find(&re, &self.record, 0)? else { return Ok(0.0) };
            self.record.replace_range(start..end, &repl);
            self.start_record()?;
            return Ok(1.0);
        }
        let place = match args.get(2) {
            Some(t) if matches!(t, Expr::Var(_) | Expr::Field(_) | Expr::Index(..)) => Some(self.place(t)?),
            Some(_) => None,
            None => Some(Place::Field(0)),
        };
        let mut out = self.room();
        if let Some(Place::Field(0)) = place {
            self.rebuild();
            let count = substitute(&re, &self.record, &repl, which, false, &mut out)?;
            if count > 0 {
                std::mem::swap(&mut self.record, &mut out);
                self.start_record()?;
            }
            self.give(out);
            return Ok(count as f64);
        }
        let target = match (&place, args.get(2)) {
            (Some(place), _) => self.get_place(place)?,
            (None, Some(e)) => self.eval(e)?,
            (None, None) => Value::Uninit,
        };
        let count = substitute(&re, &self.text(&target), &repl, which, false, &mut out)?;
        if count > 0
            && let Some(place) = place
        {
            self.set_place(place, Value::str(&out))?;
        }
        self.give(out);
        Ok(count as f64)
    }
}

/// The first match at or after byte `from`. @param re: the expression. @param text: where it is looked for. @param from: from which byte.
fn find(re: &RegexRef, text: &str, from: usize) -> R<Option<(usize, usize)>> {
    re.borrow_mut().find(text.as_bytes(), from).or_else(fatal)
}

/// The first match with its groups. @param re: the expression. @param text: where it is looked for. @param from: from which byte.
fn find_groups(re: &RegexRef, text: &str, from: usize) -> R<Option<Groups>> {
    let mut regs = Vec::new();
    match re.borrow_mut().search(text.as_bytes(), from, true, &mut regs) {
        Ok(found) => Ok(found.then_some(regs)),
        Err(e) => fatal(e),
    }
}

/// How many characters a text has. @param text: the text.
#[inline]
fn characters(text: &str) -> f64 {
    (if text.is_ascii() { text.len() } else { text.chars().count() }) as f64
}

/// What `index` looked for last, and its searcher from the second time on.
type LastFinder = Option<(Text, Option<memchr::memmem::Finder<'static>>)>;

/// The number of the character a text starts at in another, from 1; 0 where it is not in it.
/// @param wanted: the text. @param text: where it is looked for. @param last: the last search, whose searcher is used again.
fn place_of(wanted: &str, text: &str, last: &mut LastFinder) -> f64 {
    let found = match last {
        Some((held, finder)) if **held == *wanted => {
            finder.get_or_insert_with(|| memchr::memmem::Finder::new(wanted.as_bytes()).into_owned()).find(text.as_bytes())
        }
        _ => {
            *last = Some((Text::from(wanted), None));
            memchr::memmem::find(text.as_bytes(), wanted.as_bytes())
        }
    };
    found.map_or(0.0, |i| characters(&text[..i]) + 1.0)
}

/// Whether an expression gives a number whatever its parts are. @param e: the expression.
fn makes_number(e: &Expr) -> bool {
    match e {
        Expr::Num(_)
        | Expr::Bin(..)
        | Expr::Neg(_)
        | Expr::Plus(_)
        | Expr::Incr { .. }
        | Expr::Assign(Some(_), ..)
        | Expr::Getline { .. } => true,
        Expr::Group(inner) => makes_number(inner),
        Expr::Deep(inner) => stack::with_room(|| makes_number(inner)),
        Expr::Builtin(b, _) => b.counts(),
        _ => false,
    }
}

/// Whether a comparison of two numbers holds. @param op: the comparison. @param a: the first number. @param b: the second.
#[inline]
fn holds_for(op: CmpOp, a: f64, b: f64) -> bool {
    match op {
        CmpOp::Lt => a < b,
        CmpOp::Le => a <= b,
        CmpOp::Gt => a > b,
        CmpOp::Ge => a >= b,
        CmpOp::Eq => a == b,
        CmpOp::Ne => a != b,
    }
}

/// Whether a comparison holds for how two values stand to each other. @param op: the comparison. @param ord: how they stand.
fn holds(op: CmpOp, ord: Ordering) -> bool {
    match op {
        CmpOp::Lt => ord.is_lt(),
        CmpOp::Le => ord.is_le(),
        CmpOp::Gt => ord.is_gt(),
        CmpOp::Ge => ord.is_ge(),
        CmpOp::Eq => ord.is_eq(),
        CmpOp::Ne => ord.is_ne(),
    }
}

/// A calculation. @param op: which. @param a: the first number. @param b: the second. @param assign: whether it is an `op=`, for messages.
#[inline]
fn arith(op: BinOp, a: f64, b: f64, assign: bool) -> R<f64> {
    Ok(match op {
        BinOp::Add => a + b,
        BinOp::Sub => a - b,
        BinOp::Mul => a * b,
        BinOp::Div if b == 0.0 => return fatal(if assign { "division by zero attempted in `/='" } else { "division by zero attempted" }),
        BinOp::Div => a / b,
        BinOp::Mod if b == 0.0 => {
            return fatal(if assign { "division by zero attempted in `%='" } else { "division by zero attempted in `%'" });
        }
        BinOp::Mod => rest(a, b),
        BinOp::Pow if b == b.trunc() && b.abs() < 1e9 => a.powi(b as i32),
        BinOp::Pow => a.powf(b),
    })
}

/// `a % b` as C's `fmod` gives it, quicker for whole numbers. @param a: what is divided. @param b: by what.
#[inline]
fn rest(a: f64, b: f64) -> f64 {
    let (x, y) = (a as i32, b as i32);
    if f64::from(x) == a && f64::from(y) == b && x > 0 && y > 0 { f64::from(x % y) } else { a % b }
}

/// gawk's `substr`: `length` characters from the one numbered `start`, both cut to whole numbers.
/// @param text: the text. @param start: the first character, from 1. @param length: how many.
fn substr(text: &str, start: f64, length: f64) -> &str {
    if length.is_nan() || length <= 0.0 {
        return "";
    }
    let from = if start.is_nan() || start < 1.0 { 0 } else { (start as usize).saturating_sub(1) };
    let to = from.saturating_add(length as usize);
    if text.is_ascii() {
        return &text[from.min(text.len())..to.min(text.len())];
    }
    // @param n: how many characters come before.
    let place = |n: usize| text.char_indices().nth(n).map_or(text.len(), |(i, _)| i);
    &text[place(from)..place(to)]
}

/// `sub` (`which` 1), `gsub` (0: every match) and `gensub` (the nth); gives how many were replaced, and writes nothing when none was but for `gensub`.
/// @param re: what is replaced. @param text: where. @param repl: by what. @param which: which matches. @param gensub: whether `repl` names groups. @param out: an empty text.
fn substitute(re: &RegexRef, text: &str, repl: &str, which: usize, gensub: bool, out: &mut String) -> R<usize> {
    let is_plain = !repl.contains(['&', '\\']);
    let mut pos = 0;
    let mut copied = 0;
    let mut count = 0;
    let mut nth = 0;
    let mut after_nonempty: Option<usize> = None;
    let mut whole = [None];
    while pos <= text.len() {
        let groups = if gensub { find_groups(re, text, pos)? } else { None };
        if !gensub {
            whole[0] = find(re, text, pos)?;
        }
        let regs = groups.as_deref().unwrap_or(&whole);
        let Some((s, e)) = regs[0] else { break };
        if s == e && after_nonempty == Some(s) {
            if s >= text.len() {
                break;
            }
            pos = s + char_len(text, s);
            continue;
        }
        nth += 1;
        if which == 0 || nth == which {
            out.push_str(&text[copied..s]);
            if is_plain {
                out.push_str(repl);
            } else {
                expand(out, repl, text, regs, gensub);
            }
            copied = e;
            count += 1;
        }
        if s == e {
            if s >= text.len() {
                break;
            }
            pos = s + char_len(text, s);
        } else {
            pos = e;
            after_nonempty = Some(e);
        }
        if which != 0 && nth >= which {
            break;
        }
    }
    if count > 0 || gensub {
        out.push_str(&text[copied.min(text.len())..]);
    }
    Ok(count)
}

/// The largest value gawk's bit functions keep: 53 bits.
const MAX_BITS: u64 = (1 << 53) - 1;

fn now_secs() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// gawk's `mktime("YYYY MM DD HH MM SS [DST]")`, out-of-range parts carried.
/// @param spec: date and time fields. @param tz: time zone.
fn mktime(spec: &str, tz: &jiff::tz::TimeZone) -> Option<i64> {
    let parts: Vec<i64> = spec.split_whitespace().map_while(|p| p.parse().ok()).collect();
    let is_summer = parts.get(6).filter(|dst| **dst >= 0).map(|dst| *dst > 0);
    crate::when::of_clock(*parts.first_chunk()?, is_summer, tz)
}

/// gawk's `strtonum`: `0x` hexadecimal, a leading `0` octal, else decimal.
fn strtonum(text: &str) -> f64 {
    let t = text.trim_start();
    let (neg, body) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let v = if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        let digits: String = hex.chars().take_while(char::is_ascii_hexdigit).collect();
        u64::from_str_radix(&digits, 16).map_or(0.0, |v| v as f64)
    } else if body.len() > 1 && body.starts_with('0') && body.as_bytes()[1].is_ascii_digit() {
        let digits: String = body.chars().take_while(|c| ('0'..='7').contains(c)).collect();
        u64::from_str_radix(&digits, 8).map_or(0.0, |v| v as f64)
    } else {
        value::str_to_num(body)
    };
    if neg { -v } else { v }
}

/// Order for `asort` and value-sorted loops: numbers first, by value; then
/// strings, by their bytes. @param x: the first value. @param y: the second.
fn sort_order(x: &Value, y: &Value) -> Ordering {
    match (x.number(), y.number()) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => compare_text(x, y),
    }
}

/// Order of two strings by their bytes. @param x: the first. @param y: the second.
fn compare_text(x: &Value, y: &Value) -> Ordering {
    let (mut left, mut right) = (String::new(), String::new());
    x.look().read("", &mut left).as_bytes().cmp(y.look().read("", &mut right).as_bytes())
}

fn char_len(text: &str, at: usize) -> usize {
    text[at..].chars().next().map_or(1, char::len_utf8)
}

/// Writes `repl` for one match: `&` is the match; for `sub` and `gsub`
/// `\&` is `&` and `\\` is `\`; for `gensub` also `\0`..`\9`.
fn expand(out: &mut String, repl: &str, text: &str, regs: &[Option<(usize, usize)>], gensub: bool) {
    let group = |g: usize| regs.get(g).copied().flatten().map_or("", |(s, e)| &text[s..e]);
    let mut chars = repl.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.peek().copied() {
                Some('&') => {
                    chars.next();
                    out.push('&');
                }
                Some('\\') => {
                    chars.next();
                    out.push('\\');
                }
                Some(d) if gensub && d.is_ascii_digit() => {
                    chars.next();
                    out.push_str(group(d as usize - '0' as usize));
                }
                _ => out.push('\\'),
            },
            '&' => out.push_str(group(0)),
            c => out.push(c),
        }
    }
}

/// A field of the current record: its place in the record until it is read
/// or set, so a record costs no allocation for the fields nobody reads.
#[derive(Clone)]
enum Field {
    At(usize, usize),
    Val(Value),
}

/// Tells where the fields are when a text is split at blanks or at one ASCII character matched as is, starting at byte `from` and stopping once `each` says so; nothing for any other split (which [`Interp::split_text`] makes). Gives whether the end of the record was reached, and the byte to resume from, so a field read only pays for the fields up to it (F23). Blanks and an ASCII character are single bytes that no UTF-8 sequence holds, so a byte scan finds the same fields as a scan of characters.
/// @param text: what is split. @param from: from which byte. @param mode: how. @param paragraph: whether a newline splits too. @param each: takes a field's place; false when that was the last one wanted.
#[inline]
fn split_spans(
    text: &str,
    from: usize,
    mode: &Split,
    paragraph: bool,
    mut each: impl FnMut(usize, usize) -> bool,
) -> Option<(bool, usize)> {
    let bytes = text.as_bytes();
    match mode {
        Split::Default => {
            // A byte at a time: for the short fields of a field-heavy file
            // this beats a `memchr3` per field, whose per-call setup costs
            // more than scanning the few bytes to the next blank (measured
            // on 200k x 13 fields, release: byte loop 10.7 ms, memchr3
            // 37.6 ms for the scan alone; F23). Re-checked 13 Dec 2026 in
            // a standalone micro-bench on the same shape: unchecked
            // indexing, iterator `position` and a memchr2-style scan are
            // all within noise of this loop, and a SWAR word scan is only
            // ~7% faster, so the loop stays.
            let blank = |b: u8| matches!(b, b' ' | b'\t' | b'\n');
            let mut i = from;
            loop {
                while i < bytes.len() && blank(bytes[i]) {
                    i += 1;
                }
                if i == bytes.len() {
                    return Some((true, i));
                }
                let start = i;
                while i < bytes.len() && !blank(bytes[i]) {
                    i += 1;
                }
                if !each(start, i) {
                    // Only blanks can follow the wanted fields: skip
                    // them, and the split is complete when nothing but
                    // blanks is left.
                    while i < bytes.len() && blank(bytes[i]) {
                        i += 1;
                    }
                    return Some((i == bytes.len(), i));
                }
            }
        }
        Split::Char(c) if c.is_ascii() && !paragraph => {
            if bytes.is_empty() {
                return Some((true, 0));
            }
            let c = *c as u8;
            let mut start = from;
            for (i, &b) in bytes.iter().enumerate().skip(from) {
                if b == c {
                    if !each(start, i) {
                        return Some((false, i + 1));
                    }
                    start = i + 1;
                }
            }
            each(start, bytes.len());
            Some((true, bytes.len()))
        }
        _ => None,
    }
}

/// How `FS` (or `split`'s separator) splits.
/// @param fs: it.
fn fs_split(fs: &str) -> Split {
    let mut chars = fs.chars();
    match (chars.next(), chars.next()) {
        (Some(' '), None) => Split::Default,
        (None, _) => Split::Each,
        (Some('\\'), None) => Split::Char('\\'),
        (Some(c), None) => Split::Char(c),
        _ => Split::Regex(Text::from(fs)),
    }
}

/// `name=value` if `arg` is a command-line assignment.
pub(super) fn assignment(arg: &str) -> Option<(&str, &str)> {
    let (name, value) = arg.split_once('=')?;
    let mut chars = name.chars();
    let first = chars.next()?;
    if !((first.is_ascii_alphabetic() || first == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')) {
        return None;
    }
    Some((name, value))
}

/// The character an escape of a regular expression stands for and what follows it; nothing for one that is not such an escape.
/// @param chars: the expression. @param at: where the character after the backslash is.
fn escaped(chars: &[char], at: usize) -> Option<(char, usize)> {
    let first = *chars.get(at)?;
    // @param from: where the digits start. @param most: how many there may be. @param base: of the number.
    let number = |from: usize, most: usize, base: u32| {
        let digits = chars[from..].iter().take(most).map_while(|c| c.to_digit(base));
        let (count, value) = digits.fold((0, 0), |(count, value), digit| (count + 1, value * base + digit));
        let byte = u8::try_from(value & 0xff).unwrap_or_default();
        (count > 0).then(|| (rawbytes::char_for(byte), from + count))
    };
    let c = match first {
        'n' => '\n',
        't' => '\t',
        'r' => '\r',
        'f' => '\x0c',
        'v' => '\x0b',
        'a' => '\x07',
        'b' => '\x08',
        '0'..='7' => return number(at, 3, 8),
        'x' => return number(at + 1, 2, 16),
        _ => return None,
    };
    Some((c, at + 1))
}

/// An awk regular expression as GNU's extended syntax writes it, for [`gnu_regex::parse_sed`]: awk's escapes are the characters they stand for, special ones included (`\x2e` is any character, as `.` is), `\y` is `\b`, and a bracket expression, where awk reads a backslash as an escape and the syntax does not, holds none.
/// @param src: the expression.
pub(super) fn gnu_text(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut has_bytes = false;
    while i < chars.len() {
        match chars[i] {
            '\\' if i + 1 < chars.len() => {
                if let Some((c, next)) = escaped(&chars, i + 1) {
                    has_bytes |= !c.is_ascii();
                    out.push(c);
                    i = next;
                    continue;
                }
                match chars[i + 1] {
                    'y' => out.push_str("\\b"),
                    e @ ('/' | '"') => out.push(e),
                    e => out.extend(['\\', e]),
                }
                i += 2;
            }
            '[' => {
                let start = out.len();
                out.push('[');
                i += 1;
                for first in ['^', ']'] {
                    if chars.get(i) == Some(&first) {
                        out.push(first);
                        i += 1;
                    }
                }
                i = copy_bracket(&chars, i, &mut out);
                has_bytes |= !out[start..].is_ascii();
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    if has_bytes { rawbytes::decode(&rawbytes::encode(&out)) } else { out }
}

/// Copies the inside of a bracket expression, with a character behind a backslash written so that it is only itself; returns what comes after the closing `]`.
/// @param chars: the expression. @param at: where the inside starts. @param out: gets it.
fn copy_bracket(chars: &[char], at: usize, out: &mut String) -> usize {
    let mut i = at;
    while i < chars.len() && chars[i] != ']' {
        if chars[i] == '[' && matches!(chars.get(i + 1), Some(':' | '.' | '=')) {
            let kind = chars[i + 1];
            let end = (i + 2..chars.len() - 1).find(|&j| chars[j] == kind && chars[j + 1] == ']').map_or(chars.len(), |j| j + 2);
            out.extend(&chars[i..end]);
            i = end;
            continue;
        }
        if chars[i] != '\\' || i + 1 == chars.len() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if let Some((c, next)) = escaped(chars, i + 1) {
            out.push(c);
            i = next;
            continue;
        }
        i += 2;
        match chars[i - 1] {
            c @ (']' | '[' | '-' | '^') => out.extend(['[', '.', c, '.', ']']),
            c => out.push(c),
        }
    }
    out.push(']');
    i + 1
}

/// Which parameters of each function are used as arrays.
fn array_params(prog: &Program) -> Vec<Vec<bool>> {
    let mut arrays: Vec<Vec<bool>> = prog.funcs.iter().map(|f| vec![false; f.params.len()]).collect();
    let mut calls: Vec<Vec<(usize, usize, usize)>> = vec![Vec::new(); prog.funcs.len()];
    for (f, func) in prog.funcs.iter().enumerate() {
        let mut scan = Scan { arrays: &mut arrays[f], calls: &mut calls[f] };
        for s in &func.body {
            scan.stmt(s);
        }
    }
    loop {
        let mut changed = false;
        for f in 0..prog.funcs.len() {
            for &(callee, pos, local) in &calls[f].clone() {
                if arrays[callee].get(pos).copied().unwrap_or(false) && !arrays[f][local] {
                    arrays[f][local] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            return arrays;
        }
    }
}

struct Scan<'a> {
    arrays: &'a mut Vec<bool>,
    calls: &'a mut Vec<(usize, usize, usize)>,
}

impl Scan<'_> {
    fn mark(&mut self, v: &Var) {
        if let Var::Local(i) = v
            && let Some(slot) = self.arrays.get_mut(*i)
        {
            *slot = true;
        }
    }

    fn mark_expr(&mut self, e: Option<&Expr>) {
        if let Some(Expr::Var(v)) = e {
            self.mark(v);
        }
    }

    /// Looks through a statement. @param s: it.
    fn stmt(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Expr(e) => self.expr(e),
            StmtKind::Print { args, redirect, .. } => {
                args.iter().for_each(|a| self.expr(a));
                if let Some(Redirect::File(e) | Redirect::Append(e) | Redirect::Pipe(e)) = redirect {
                    self.expr(e);
                }
            }
            StmtKind::If(c, a, b) => {
                self.expr(c);
                self.stmt(a);
                if let Some(b) = b {
                    self.stmt(b);
                }
            }
            StmtKind::While(c, b) | StmtKind::Do(b, c) => {
                self.expr(c);
                self.stmt(b);
            }
            StmtKind::For(i, c, st, b) => {
                if let Some(i) = i {
                    self.stmt(i);
                }
                if let Some(c) = c {
                    self.expr(c);
                }
                if let Some(st) = st {
                    self.stmt(st);
                }
                self.stmt(b);
            }
            StmtKind::ForIn(_, a, b) => {
                self.mark(a);
                self.stmt(b);
            }
            StmtKind::Block(b) => b.iter().for_each(|s| self.stmt(s)),
            StmtKind::Deep(inner) => stack::with_room(|| self.stmt(inner)),
            StmtKind::Exit(Some(e)) | StmtKind::Return(Some(e)) => self.expr(e),
            StmtKind::Delete(v, keys) => {
                self.mark(v);
                keys.iter().flatten().for_each(|k| self.expr(k));
            }
            StmtKind::Switch(e, cases) => {
                self.expr(e);
                cases.iter().flat_map(|(_, b)| b).for_each(|s| self.stmt(s));
            }
            _ => {}
        }
    }

    /// Looks through an expression. @param e: it.
    fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Index(v, keys) => {
                self.mark(v);
                keys.iter().for_each(|k| self.expr(k));
            }
            Expr::In(keys, v) => {
                self.mark(v);
                keys.iter().for_each(|k| self.expr(k));
            }
            Expr::Field(x) | Expr::Group(x) | Expr::Not(x) | Expr::Neg(x) | Expr::Plus(x) => self.expr(x),
            Expr::Deep(inner) => stack::with_room(|| self.expr(inner)),
            Expr::Incr { target, .. } => self.expr(target),
            Expr::List(l) => l.iter().for_each(|x| self.expr(x)),
            Expr::Assign(_, a, b)
            | Expr::And(a, b)
            | Expr::Or(a, b)
            | Expr::Bin(_, a, b)
            | Expr::Cmp(_, a, b)
            | Expr::Match(_, a, b)
            | Expr::Concat(a, b) => {
                self.expr(a);
                self.expr(b);
            }
            Expr::Cond(a, b, c) => {
                self.expr(a);
                self.expr(b);
                self.expr(c);
            }
            Expr::Call(f, args) => {
                for (pos, a) in args.iter().enumerate() {
                    if let Expr::Var(Var::Local(l)) = a {
                        self.calls.push((*f, pos, *l));
                    }
                    self.expr(a);
                }
            }
            Expr::Indirect(_, args) => args.iter().for_each(|a| self.expr(a)),
            Expr::Builtin(b, args) => {
                match b {
                    Builtin::Split | Builtin::Patsplit => {
                        self.mark_expr(args.get(1));
                        self.mark_expr(args.get(3));
                    }
                    Builtin::Match => self.mark_expr(args.get(2)),
                    Builtin::Asort | Builtin::Asorti => {
                        self.mark_expr(args.first());
                        self.mark_expr(args.get(1));
                    }
                    _ => {}
                }
                args.iter().for_each(|a| self.expr(a));
            }
            Expr::Getline { source, target } => {
                if let Source::File(x) | Source::Command(x) = source {
                    self.expr(x);
                }
                if let Some(t) = target {
                    self.expr(t);
                }
            }
            Expr::Num(_) | Expr::Str(_) | Expr::Regex(_) | Expr::Var(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What was returned, to be matched as it is. @param outcome: it, with what stopped it boxed.
    fn unboxed<T>(outcome: R<T>) -> Result<T, Jump> {
        outcome.map_err(|jump| *jump)
    }

    /// A command that writes nothing, as every one a test reads from. @param _command: its text.
    fn nothing_to_read(_command: &str) -> Result<PipeSource, String> {
        Ok(PipeSource { reader: Box::new(io::empty()), wait: Box::new(|| Ok(0)) })
    }

    /// The fields `split_spans` finds in `text`, or `None` when it leaves the split to `split_text`.
    /// @param text: the record; @param mode: how it is split; @param paragraph: whether a newline splits too.
    fn spans(text: &str, mode: Split, paragraph: bool) -> Option<Vec<&str>> {
        let (fields, _, complete) = spans_resumed(text, mode, paragraph, usize::MAX);
        assert!(complete || fields.is_none(), "a full split reaches the end of {text:?}");
        fields
    }

    /// The fields `split_spans` finds in `text` when it is stopped after `first` fields and then resumed to the end, with whether each step reached the end of the record.
    /// @param text: the record; @param mode: how it is split; @param paragraph: whether a newline splits too; @param first: how many fields the first step takes.
    fn spans_resumed(text: &str, mode: Split, paragraph: bool, first: usize) -> (Option<Vec<&str>>, bool, bool) {
        let fields = RefCell::new(Vec::new());
        // @param limit: how many fields to stop after. @param start: where a field starts. @param end: where it ends.
        let keep = |limit: usize, start: usize, end: usize| {
            fields.borrow_mut().push(&text[start..end]);
            fields.borrow().len() < limit
        };
        let Some((complete1, at)) = split_spans(text, 0, &mode, paragraph, |start, end| keep(first, start, end)) else {
            assert!(fields.borrow().is_empty());
            return (None, false, false);
        };
        // A complete first step already holds every field: resuming
        // would push the last field twice.
        let complete2 = complete1 || {
            let (complete2, _) = split_spans(text, at, &mode, paragraph, |start, end| keep(usize::MAX, start, end))
                .expect("a resumed span split stays a span split");
            complete2
        };
        let out = fields.into_inner();
        (Some(out), complete1, complete2)
    }

    #[test]
    fn split_spans_resumed_matches_a_full_split() {
        // Every stop point, on every shape of record: stopping after `k`
        // fields and resuming finds the same fields as one full split, and
        // the first step only claims to be complete when it really reached
        // the end of the record.
        let cases: &[(&str, Split, bool)] = &[
            ("a b c d e", Split::Default, false),
            ("  a\tbé  c\n", Split::Default, false),
            ("a  b\t\tc\n\nd ", Split::Default, false),
            ("abc", Split::Default, false),
            ("", Split::Default, false),
            (" \t ", Split::Default, false),
            ("a\nb", Split::Default, true),
            (":a::é:", Split::Char(':'), false),
            ("a::b:", Split::Char(':'), false),
            ("::", Split::Char(':'), false),
            ("abc", Split::Char(':'), false),
            ("a\tb\tc", Split::Char('\t'), false),
            ("1a2A3a4", Split::Char('a'), false),
        ];
        for (text, mode, paragraph) in cases {
            let full = spans(text, mode.clone(), *paragraph).unwrap();
            let n = full.len();
            // `first` is a number of fields wanted, so it starts at 1:
            // field 0 is the record, never a split.
            for k in 1..=n + 1 {
                let (resumed, complete1, complete2) = spans_resumed(text, mode.clone(), *paragraph, k);
                assert_eq!(resumed.as_deref(), Some(full.as_slice()), "resume after {k} of {text:?}");
                assert!(complete2, "the resumed split reaches the end of {text:?}");
                // Complete at the first step only when the stop point is
                // past the last field (or the record has no fields at all).
                assert_eq!(complete1, k >= n, "complete after {k} of {n} fields in {text:?}");
            }
        }
        // Non-span splits do not resume: they are left to `split_text`.
        assert_eq!(spans_resumed("a,b", Split::Regex(Text::from(",+")), false, 1), (None, false, false));
    }

    #[test]
    fn split_spans_finds_the_fields_a_split_by_characters_finds() {
        assert_eq!(spans("  a\tbé  c\n", Split::Default, false), Some(vec!["a", "bé", "c"]));
        assert_eq!(spans("a\nb", Split::Default, true), Some(vec!["a", "b"]));
        assert_eq!(spans("", Split::Default, false), Some(vec![]));
        assert_eq!(spans(" \t ", Split::Default, false), Some(vec![]));
        // Mixed blanks, leading and trailing runs, and a field at the end
        // with no separator after it: the blank scan must not lose or
        // merge a field at any of those places.
        assert_eq!(spans("a  b\t\tc\n\nd ", Split::Default, false), Some(vec!["a", "b", "c", "d"]));
        assert_eq!(spans(" \t a b \n", Split::Default, false), Some(vec!["a", "b"]));
        assert_eq!(spans("abc", Split::Default, false), Some(vec!["abc"]));
        assert_eq!(spans("a b\tc\nd", Split::Default, false), Some(vec!["a", "b", "c", "d"]));
        assert_eq!(spans(":a::é:", Split::Char(':'), false), Some(vec!["", "a", "", "é", ""]));
        assert_eq!(spans("a\tb", Split::Char('\t'), false), Some(vec!["a", "b"]));
        assert_eq!(spans("", Split::Char(':'), false), Some(vec![]));
        assert_eq!(spans("a::b:", Split::Char(':'), false), Some(vec!["a", "", "b", ""]));
        assert_eq!(spans("::", Split::Char(':'), false), Some(vec!["", "", ""]));
        assert_eq!(spans("abc", Split::Char(':'), false), Some(vec!["abc"]));
        assert_eq!(spans("x:y", Split::Char(':'), false), Some(vec!["x", "y"]));
        assert_eq!(spans("aéb", Split::Char('é'), false), None, "a character of more bytes than one");
        assert_eq!(spans("aAb", Split::Char('a'), false), Some(vec!["", "Ab"]), "a letter separator is literal, case and all");
        assert_eq!(spans("a:b\nc", Split::Char(':'), true), None, "paragraph mode splits at newlines too");
        assert_eq!(spans("a,b", Split::Regex(Text::from(",+")), false), None);
    }

    #[test]
    fn fixed_field_print_splits_once_to_its_largest_field() {
        let field = |n: f64| Expr::Field(Box::new(Expr::Num(n)));
        assert_eq!(Interp::fixed_field_max(&[field(1.0), field(5.0), field(13.0)]), Some(13));
        assert_eq!(Interp::fixed_field_max(&[field(13.0), field(1.0), field(13.0)]), Some(13));
        assert_eq!(Interp::fixed_field_max(&[field(0.0), field(2.0)]), Some(2));
        assert_eq!(Interp::fixed_field_max(&[field(0.0)]), Some(0));
        assert_eq!(Interp::fixed_field_max(&[field(1.9), field(2.9)]), Some(2), "a fraction truncates, as `field_index` reads it");
        assert_eq!(Interp::fixed_field_max(&[field(1.0), field(1e30)]), Some(usize::MAX), "a huge index saturates, as there");
        assert_eq!(Interp::fixed_field_max(&[field(f64::INFINITY)]), Some(usize::MAX), "an infinite index saturates, as there");
        assert_eq!(Interp::fixed_field_max(&[field(-0.9)]), Some(0), "a fraction above -1 truncates to `$0`");
        // Anything whose evaluation belongs in argument order, and a
        // negative constant whose fatal belongs where it stands.
        assert_eq!(Interp::fixed_field_max(&[field(f64::NAN)]), None, "NaN is not a fixed field");
        assert_eq!(Interp::fixed_field_max(&[field(1.0), field(-1.0)]), None);
        assert_eq!(Interp::fixed_field_max(&[field(1.0), Expr::Var(Var::Global(NF))]), None, "`NF` is not a fixed field");
        assert_eq!(Interp::fixed_field_max(&[Expr::Field(Box::new(Expr::Var(Var::Global(30))))]), None, "a dynamic index");
        assert_eq!(Interp::fixed_field_max(&[Expr::Field(Box::new(Expr::Neg(Box::new(Expr::Num(1.0)))))]), None, "`$-1`");
        assert_eq!(Interp::fixed_field_max(&[Expr::Group(Box::new(field(1.0)))]), None, "a grouped field keeps the old path");
        let assign = Expr::Assign(None, Box::new(field(2.0)), Box::new(Expr::Num(9.0)));
        assert_eq!(Interp::fixed_field_max(&[field(1.0), assign]), None, "an assignment");
        assert_eq!(Interp::fixed_field_max(&[field(1.0), Expr::Call(0, Vec::new())]), None, "a call");
        let incr = Expr::Incr { pre: false, delta: 1.0, target: Box::new(Expr::Var(Var::Global(30))) };
        assert_eq!(Interp::fixed_field_max(&[Expr::Field(Box::new(incr))]), None, "an increment in the index");
    }

    #[test]
    fn awk_patterns_become_gnu_ere() {
        assert_eq!(gnu_text("a\\/b"), "a/b");
        assert_eq!(gnu_text("\\yword\\y"), "\\bword\\b");
        assert_eq!(gnu_text("[\\]a]"), "[[.].]a]");
        assert_eq!(gnu_text("[a\\-z]"), "[a[.-.]z]");
        assert_eq!(gnu_text("x\\.y"), "x\\.y");
        assert_eq!(gnu_text("a\\tb"), "a\tb");
        assert_eq!(gnu_text("[[:digit:]]+"), "[[:digit:]]+");
    }

    #[test]
    fn replacement_text_follows_posix_rules() {
        let regs = vec![Some((0, 1))];
        let mut out = String::new();
        expand(&mut out, "<&>\\&\\\\", "a", &regs, false);
        assert_eq!(out, "<a>&\\");
        let regs = vec![Some((0, 2)), Some((0, 1)), Some((1, 2))];
        let mut out = String::new();
        expand(&mut out, "\\2\\1", "a1", &regs, true);
        assert_eq!(out, "1a");
    }

    #[test]
    fn bit_and_number_helpers() {
        assert_eq!(strtonum("0x1F"), 31.0);
        assert_eq!(strtonum("017"), 15.0);
        assert_eq!(strtonum("9"), 9.0);
        assert_eq!(assignment("v=1"), Some(("v", "1")));
        assert_eq!(assignment("1v=1"), None);
        assert_eq!(assignment("a/b=c"), None);
    }

    /// A writer that fails every write and flush, as `/dev/full`
    /// does, on any platform.
    struct FailWrite;

    impl Write for FailWrite {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from_raw_os_error(28))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from_raw_os_error(28))
        }
    }

    /// A writer on a descriptor that is not open, as standard
    /// output or error is after `1>&-` or `2>&-`: every write
    /// fails `EBADF`, a flush alone succeeds. The harness's
    /// host gives no descriptor for any device name, so a
    /// standard entry here opens over this writer alone, as
    /// gawk's opens over its `stdout` or `stderr` stream
    /// however the descriptor stands.
    struct BadFdWrite;

    impl Write for BadFdWrite {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from_raw_os_error(9))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A reader on a descriptor that is not open, as standard
    /// input is after `0<&-`: every read fails `EBADF` (#36).
    /// Unix only: raw OS error 9 is `EBADF` there, and another
    /// error with another text on Windows.
    #[cfg(unix)]
    struct BadFdRead;

    #[cfg(unix)]
    impl Read for BadFdRead {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::from_raw_os_error(9))
        }
    }

    /// An interpreter with no program whose standard input is [`BadFdRead`], as after `0<&-`.
    /// @param run: what to do with it.
    #[cfg(unix)]
    fn with_interp_bad_stdin(run: impl FnOnce(&mut Interp)) {
        let prog = Program {
            begin: Vec::new(),
            end: Vec::new(),
            begin_file: Vec::new(),
            end_file: Vec::new(),
            rules: Vec::new(),
            funcs: Vec::new(),
            globals: super::super::parse::SPECIALS.iter().map(|s| (*s).to_string()).collect(),
            regexes: Vec::new(),
            warnings: Vec::new(),
            takes_record: true,
        };
        let stdin = || Box::new(BadFdRead) as Box<dyn Read>;
        let path = |name: &str| PathBuf::from(name);
        let device = |_: &str| -> Option<OpenFile> { None };
        let exec = |_: &str| -> Result<u8, String> { Ok(0) };
        let spawn = |_: &str| -> Result<PipeChild, String> { Ok(PipeChild { writer: Box::new(io::sink()), wait: Box::new(|| Ok(0)) }) };
        let place = |_: usize| "cmd. line:1".to_string();
        let host = Host {
            stdin: &stdin,
            path: &path,
            device: &device,
            env: Vec::new(),
            exec: &exec,
            write_to: &spawn,
            read_from: &nothing_to_read,
            place: &place,
            tz: None,
            chars: Chars::Text,
        };
        run(&mut Interp::new(&prog, &host, Box::new(io::sink()), Box::new(io::sink()), false));
    }

    /// `getline` on a closed standard input (#36): each alias
    /// and plain `getline` return -1 with `ERRNO` the `EBADF`
    /// text and `PROCINFO["errno"]` 9; the same name again is
    /// EOF 0 with `ERRNO` standing, and closing the failed
    /// entry succeeds, after which it reads as EOF.
    #[cfg(unix)]
    #[test]
    fn getline_closed_stdin_ebadf_then_eof() {
        for name in ["/dev/stdin", "-", "/dev/fd/0"] {
            with_interp_bad_stdin(|interp| {
                let source = || Source::File(Box::new(Expr::Str(Text::from(name))));
                assert_eq!(interp.getline(&source(), None).expect("getline is not fatal"), -1.0, "{name}");
                assert_eq!(&*interp.gstr(ERRNO), "Bad file descriptor", "{name}");
                assert_eq!(procinfo_errno(interp), 9.0, "{name}");
                assert_eq!(interp.getline(&source(), None).expect("second getline"), 0.0, "{name} again");
                assert_eq!(&*interp.gstr(ERRNO), "Bad file descriptor", "{name} ERRNO stands");
                assert_eq!(interp.close(name).expect("close"), 0.0, "{name} close");
                assert_eq!(interp.getline(&source(), None).expect("getline after close"), 0.0, "{name} after close");
                assert_eq!(&*interp.gstr(ERRNO), "Bad file descriptor", "{name} ERRNO after close");
            });
        }
        with_interp_bad_stdin(|interp| {
            assert_eq!(interp.getline(&Source::Main, None).expect("plain getline is not fatal"), -1.0);
            assert_eq!(&*interp.gstr(ERRNO), "Bad file descriptor");
            assert_eq!(procinfo_errno(interp), 9.0);
            assert_eq!(interp.getline(&Source::Main, None).expect("second plain getline"), 0.0);
            assert_eq!(&*interp.gstr(ERRNO), "Bad file descriptor");
        });
    }

    /// A writer whose bytes the test can read back.
    #[derive(Clone, Default)]
    struct Shared(Rc<RefCell<Vec<u8>>>);

    impl Shared {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.borrow()).into_owned()
        }
    }

    impl Write for Shared {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Commands the host was asked to run, with their input.
    type Ran = Rc<RefCell<Vec<(String, Option<Vec<u8>>)>>>;

    /// An interpreter with no program, over the given streams.
    fn with_interp(out: Box<dyn Write>, err: Box<dyn Write>, run: impl FnOnce(&mut Interp)) {
        with_interp_exec(out, err, Rc::new(RefCell::new(Vec::new())), run);
    }

    /// The same, recording every command the host is asked to run, with the input it was given, in `ran`.
    /// @param out: standard output; @param err: standard error; @param ran: gets the commands; @param run: what to do with the interpreter.
    fn with_interp_exec(out: Box<dyn Write>, err: Box<dyn Write>, ran: Ran, run: impl FnOnce(&mut Interp)) {
        let prog = Program {
            begin: Vec::new(),
            end: Vec::new(),
            begin_file: Vec::new(),
            end_file: Vec::new(),
            rules: Vec::new(),
            funcs: Vec::new(),
            globals: super::super::parse::SPECIALS.iter().map(|s| (*s).to_string()).collect(),
            regexes: Vec::new(),
            warnings: Vec::new(),
            takes_record: true,
        };
        let stdin = || Box::new(io::empty()) as Box<dyn Read>;
        let path = |name: &str| PathBuf::from(name);
        let device = |_: &str| -> Option<OpenFile> { None };
        let exec_ran = ran.clone();
        // @param name: the command.
        let exec = move |name: &str| -> Result<u8, String> {
            exec_ran.borrow_mut().push((name.to_string(), None));
            Ok(0)
        };
        // A spawned pipe command keeps what it is fed and records
        // itself, with that input, when it is waited for.
        let spawn = move |name: &str| -> Result<PipeChild, String> {
            let fed = Shared::default();
            let kept = fed.clone();
            let ran = ran.clone();
            let name = name.to_string();
            Ok(PipeChild {
                writer: Box::new(fed),
                wait: Box::new(move || {
                    ran.borrow_mut().push((name, Some(kept.0.borrow().clone())));
                    Ok(0)
                }),
            })
        };
        let place = |_: usize| "cmd. line:1".to_string();
        let host = Host {
            stdin: &stdin,
            path: &path,
            device: &device,
            env: Vec::new(),
            exec: &exec,
            write_to: &spawn,
            read_from: &nothing_to_read,
            place: &place,
            tz: None,
            chars: Chars::Text,
        };
        run(&mut Interp::new(&prog, &host, out, err, false));
    }

    /// An interpreter whose output pipes spawn through `spawn`, for the pipe lifecycle a fake command can be made to show.
    /// @param out: standard output; @param err: standard error; @param spawn: starts a command; @param run: what to do with the interpreter.
    fn with_interp_spawn(
        out: Box<dyn Write>,
        err: Box<dyn Write>,
        spawn: impl Fn(&str) -> Result<PipeChild, String>,
        run: impl FnOnce(&mut Interp),
    ) {
        let prog = Program {
            begin: Vec::new(),
            end: Vec::new(),
            begin_file: Vec::new(),
            end_file: Vec::new(),
            rules: Vec::new(),
            funcs: Vec::new(),
            globals: super::super::parse::SPECIALS.iter().map(|s| (*s).to_string()).collect(),
            regexes: Vec::new(),
            warnings: Vec::new(),
            takes_record: true,
        };
        let stdin = || Box::new(io::empty()) as Box<dyn Read>;
        let path = |name: &str| PathBuf::from(name);
        let device = |_: &str| -> Option<OpenFile> { None };
        let exec = |_: &str| -> Result<u8, String> { Ok(0) };
        let place = |_: usize| "cmd. line:1".to_string();
        let host = Host {
            stdin: &stdin,
            path: &path,
            device: &device,
            env: Vec::new(),
            exec: &exec,
            write_to: &spawn,
            read_from: &nothing_to_read,
            place: &place,
            tz: None,
            chars: Chars::Text,
        };
        run(&mut Interp::new(&prog, &host, out, err, false));
    }

    /// A writer that fails until told not to, then keeps its bytes:
    /// a device that recovers after a discarded buffer.
    #[derive(Clone, Default)]
    struct Flaky(Rc<RefCell<(bool, Vec<u8>)>>);

    impl Flaky {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.borrow().1).into_owned()
        }
    }

    impl Write for Flaky {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut state = self.0.borrow_mut();
            if state.0 {
                return Err(io::Error::from_raw_os_error(28));
            }
            state.1.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            if self.0.borrow().0 { Err(io::Error::from_raw_os_error(28)) } else { Ok(()) }
        }
    }

    /// An open redirection to `writer`, holding `bytes` unflushed.
    fn pending(interp: &mut Interp, name: &str, writer: Box<dyn Write>, bytes: &[u8]) {
        let seq = interp.next_redirect_seq();
        interp.outputs.push(OutEntry { name: name.to_string(), seq, output: Output::File(FileOut::new(writer)) });
        if let Output::File(f) = &mut interp.outputs.last_mut().expect("just pushed").output {
            f.writer.buf.extend_from_slice(bytes);
        }
    }

    /// An open standard-output entry, holding `bytes` unflushed
    /// in the shared buffer over the interpreter's own writer.
    fn stdout_entry(interp: &mut Interp, name: &str, bytes: &[u8]) {
        let seq = interp.next_redirect_seq();
        interp.outputs.push(OutEntry { name: name.to_string(), seq, output: Output::Stdout });
        interp.out.buf.extend_from_slice(bytes);
    }

    /// An open standard-error entry over the interpreter's own
    /// error writer.
    fn stderr_entry(interp: &mut Interp, name: &str) {
        let seq = interp.next_redirect_seq();
        interp.outputs.push(OutEntry { name: name.to_string(), seq, output: Output::Stderr });
    }

    /// An open pipe to a spawned command, holding `bytes` unflushed in its buffer.
    /// @param interp: the interpreter; @param name: the command; @param bytes: what the buffer holds.
    fn pipe_entry(interp: &mut Interp, name: &str, bytes: &[u8]) {
        let host = interp.host;
        let child = (host.write_to)(name).expect("fake spawn");
        let seq = interp.next_redirect_seq();
        interp.outputs.push(OutEntry { name: name.to_string(), seq, output: Output::Pipe(PipeOut::new(child)) });
        if let Output::Pipe(p) = &mut interp.outputs.last_mut().expect("just pushed").output {
            p.writer.buf.extend_from_slice(bytes);
        }
    }

    /// A writer that takes at most `max` bytes a write, can be told
    /// to interrupt, write zero, or fail once `fail_after` bytes are
    /// through: the partial-write shapes `OutBuf` must survive.
    #[derive(Clone)]
    struct Chunky(Rc<RefCell<ChunkState>>);

    struct ChunkState {
        bytes: Vec<u8>,
        max: usize,
        interrupts: usize,
        zero_after: Option<usize>,
        fail_after: Option<usize>,
    }

    impl Chunky {
        fn new(max: usize) -> Chunky {
            Chunky(Rc::new(RefCell::new(ChunkState { bytes: Vec::new(), max, interrupts: 0, zero_after: None, fail_after: None })))
        }

        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.borrow().bytes).into_owned()
        }
    }

    impl Write for Chunky {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut state = self.0.borrow_mut();
            if state.interrupts > 0 {
                state.interrupts -= 1;
                return Err(io::Error::new(io::ErrorKind::Interrupted, "interrupted"));
            }
            if state.zero_after.is_some_and(|n| state.bytes.len() >= n) {
                return Ok(0);
            }
            if state.fail_after.is_some_and(|n| state.bytes.len() >= n) {
                return Err(io::Error::from_raw_os_error(28));
            }
            let mut n = state.max.min(bytes.len());
            if let Some(limit) = state.fail_after {
                n = n.min(limit - state.bytes.len());
            }
            if let Some(limit) = state.zero_after {
                n = n.min(limit - state.bytes.len());
            }
            state.bytes.extend_from_slice(&bytes[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A writer on a broken pipe.
    struct BrokenWrite;

    impl Write for BrokenWrite {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "Broken pipe"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "Broken pipe"))
        }
    }

    fn procinfo_errno(interp: &Interp) -> f64 {
        interp.array_of(PROCINFO).borrow().get("errno").map_or(f64::NAN, Value::num)
    }

    /// A redirection to a file.
    /// @param name: the file's.
    fn redirect(name: &str) -> Redirect {
        Redirect::File(Expr::Str(Text::from(name)))
    }

    #[test]
    fn two_values_compare_as_numbers_when_both_look_like_one() {
        with_interp(Box::new(io::sink()), Box::new(io::sink()), |interp| {
            for (a, b, is_less, is_equal) in [
                (Look::Input("10"), Look::Input(" 9"), false, false),
                (Look::Input("10"), Look::Input("9x"), true, false),
                (Look::Input("10"), Look::Input("1e1"), false, true),
                (Look::Input("10"), Look::Str("9"), true, false),
                (Look::Input("10"), Look::Uninit, false, false),
                (Look::Uninit, Look::Str(""), false, true),
                (Look::Num(0.1), Look::Str("0.1"), false, true),
                (Look::Num(f64::NAN), Look::Num(1.0), false, false),
            ] {
                assert_eq!((interp.is_so(CmpOp::Lt, a, b), interp.is_so(CmpOp::Eq, a, b)), (is_less, is_equal), "{a:?} {b:?}");
                assert_eq!(interp.is_so(CmpOp::Ne, a, b), !is_equal, "{a:?} {b:?}");
            }
        });
    }

    #[test]
    fn outbuf_boundaries_match_a_64k_buffer() {
        let mut out = OutBuf::new(Box::new(FailWrite));
        // One byte under the buffer: held, and only the flush fails.
        out.write_all(&vec![b'x'; OUT_CAP - 1]).expect("buffered");
        assert!(out.flush().is_err());
        out.discard();
        // The buffer's size or more: straight through, failing now.
        assert!(out.write_all(&vec![b'x'; OUT_CAP]).is_err());
        assert!(out.write_all(&vec![b'x'; OUT_CAP + 1]).is_err());
        // Exactly full is held; the next byte flushes and fails.
        out.write_all(&vec![b'x'; OUT_CAP / 2]).expect("buffered");
        out.write_all(&vec![b'x'; OUT_CAP / 2]).expect("exactly full");
        assert!(out.write_all(b"x").is_err());
        // `print` and `printf` word that failure with a colon both.
        let e = io::Error::from_raw_os_error(28);
        assert!(print_message(false, "bad", &e).starts_with("print to \"bad\" failed: "));
        assert!(print_message(true, "bad", &e).starts_with("printf to \"bad\" failed: "));
    }

    #[test]
    fn outbuf_partial_interrupted_zero_and_failed_writes() {
        // Partial writes: the flush loops until all of it is through.
        let chunky = Chunky::new(3);
        let kept = chunky.clone();
        let mut out = OutBuf::new(Box::new(kept));
        out.write_all(b"abcdefghij").expect("buffered");
        out.flush().expect("partial writes complete");
        assert_eq!(chunky.text(), "abcdefghij");

        // Interrupted writes are retried, not reported.
        let chunky = Chunky::new(100);
        chunky.0.borrow_mut().interrupts = 2;
        let kept = chunky.clone();
        let mut out = OutBuf::new(Box::new(kept));
        out.write_all(b"abc").expect("buffered");
        out.flush().expect("interrupted writes retry");
        assert_eq!(chunky.text(), "abc");

        // A zero write after some bytes: WriteZero, what went out is
        // gone from the buffer and the rest stays for the caller to
        // discard.
        let chunky = Chunky::new(2);
        chunky.0.borrow_mut().zero_after = Some(4);
        let kept = chunky.clone();
        let mut out = OutBuf::new(Box::new(kept));
        out.write_all(b"abcdefghij").expect("buffered");
        let e = out.flush().expect_err("write zero");
        assert_eq!(e.kind(), io::ErrorKind::WriteZero);
        assert_eq!(chunky.text(), "abcd");
        assert_eq!(out.buf, b"efghij");
        out.discard();
        assert!(out.buf.is_empty());

        // An error after some bytes, the same shape.
        let chunky = Chunky::new(2);
        chunky.0.borrow_mut().fail_after = Some(5);
        let kept = chunky.clone();
        let mut out = OutBuf::new(Box::new(kept));
        out.write_all(b"abcdefghij").expect("buffered");
        assert!(out.flush().is_err());
        assert_eq!(chunky.text(), "abcde");
        assert_eq!(out.buf, b"fghij");
        out.discard();
        assert!(out.buf.is_empty());

        // A large write behind a small buffer: the buffer goes
        // first, then the large write straight through, in order.
        let shared = Shared::default();
        let kept = shared.clone();
        let mut out = OutBuf::new(Box::new(kept));
        out.write_all(b"a\n").expect("buffered");
        out.write_all(&vec![b'x'; OUT_CAP]).expect("large write");
        assert_eq!(shared.0.borrow().len(), OUT_CAP + 2);
        assert!(shared.text().starts_with("a\nxxx"));
        assert!(out.buf.is_empty());
    }

    #[test]
    fn finish_tries_every_output_and_reports_the_first_fatal() {
        let (good1, good2) = (Shared::default(), Shared::default());
        let (g1, g2) = (good1.clone(), good2.clone());
        with_interp(Box::new(io::sink()), Box::new(io::sink()), |interp| {
            pending(interp, "good1", Box::new(g1), b"a\n");
            pending(interp, "bad", Box::new(FailWrite), b"x\n");
            pending(interp, "good2", Box::new(g2), b"b\n");
            match unboxed(interp.finish()) {
                Err(Jump::Fatal(m)) => assert!(m.starts_with("flush to \"bad\" failed: "), "{m}"),
                other => panic!("finish gave {other:?}"),
            }
            // Reported once: a second finish is quiet.
            assert!(interp.finish().is_ok());
        });
        assert_eq!(good1.text(), "a\n");
        assert_eq!(good2.text(), "b\n");
    }

    #[test]
    fn nonfatal_fflush_discards_then_close_clears_errno() {
        with_interp(Box::new(io::sink()), Box::new(io::sink()), |interp| {
            // The key's existence is the policy, not its value.
            interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(0.0));
            pending(interp, "bad", Box::new(FailWrite), b"x\n");
            assert_eq!(interp.fflush(Some("bad")).expect("nonfatal"), -1.0);
            assert!(!interp.gstr(ERRNO).is_empty());
            assert_eq!(procinfo_errno(interp), 28.0);
            // Discarded: a second flush succeeds, `ERRNO` standing.
            assert_eq!(interp.fflush(Some("bad")).expect("discarded"), 0.0);
            assert!(!interp.gstr(ERRNO).is_empty());
            assert_eq!(interp.close("bad").expect("discarded already"), 0.0);
            assert_eq!(&*interp.gstr(ERRNO), "");
            assert_eq!(procinfo_errno(interp), 0.0);
        });
    }

    #[test]
    fn discarded_bytes_do_not_reappear_when_the_device_recovers() {
        let flaky = Flaky(Rc::new(RefCell::new((true, Vec::new()))));
        let kept = flaky.clone();
        with_interp(Box::new(io::sink()), Box::new(io::sink()), |interp| {
            interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
            pending(interp, "bad", Box::new(kept), b"old\n");
            assert_eq!(interp.fflush(Some("bad")).expect("nonfatal"), -1.0);
            flaky.0.borrow_mut().0 = false;
            // The next successful print clears `ERRNO`, and only its
            // bytes are ever written.
            interp.write(Some(&redirect("bad")), b"new\n", false).expect("recovered");
            assert_eq!(&*interp.gstr(ERRNO), "");
            assert_eq!(procinfo_errno(interp), 0.0);
            assert_eq!(interp.close("bad").expect("close"), 0.0);
        });
        assert_eq!(flaky.text(), "new\n");
    }

    #[test]
    fn named_fflush_and_missing_names() {
        let err = Shared::default();
        let captured = err.clone();
        with_interp(Box::new(io::sink()), Box::new(captured), |interp| {
            pending(interp, "bad", Box::new(FailWrite), b"x\n");
            match unboxed(interp.fflush(Some("bad"))) {
                Err(Jump::Fatal(m)) => assert!(m.starts_with("fflush: cannot flush file `bad': "), "{m}"),
                other => panic!("fflush gave {other:?}"),
            }
            // The fatal indicator stands, but a second named
            // `fflush` still returns 0.
            assert_eq!(interp.fflush(Some("bad")).expect("already fatal"), 0.0);
            assert_eq!(interp.fflush(Some("/nope")).expect("missing"), -1.0);
            assert_eq!(interp.close("/nope").expect("missing"), -1.0);
            assert_eq!(&*interp.gstr(ERRNO), "close of redirection that was never opened");
            assert_eq!(procinfo_errno(interp), 0.0);
            // Never opened as redirections: all three standard names.
            assert_eq!(interp.close("/dev/stdout").expect("never opened"), -1.0);
            assert_eq!(interp.close("-").expect("never opened"), -1.0);
            assert_eq!(interp.close("/dev/stderr").expect("never opened"), -1.0);
            assert_eq!(&*interp.gstr(ERRNO), "close of redirection that was never opened");
        });
        assert!(err.text().contains("fflush: `/nope' is not an open file, pipe or co-process"), "{}", err.text());
    }

    #[test]
    fn stdout_finish_warns_and_keeps_an_explicit_exit() {
        let err = Shared::default();
        let captured = err.clone();
        with_interp(Box::new(FailWrite), Box::new(captured), |interp| {
            interp.write_shared(None, b"x\n", false).expect("buffered");
            interp.finish().expect("a warning, not a fatal");
            assert_eq!(interp.exit_code, 1);
        });
        // Finalisation's warning has no program location.
        assert!(err.text().starts_with("awk: warning: error writing standard output: "), "{}", err.text());
        with_interp(Box::new(FailWrite), Box::new(io::sink()), |interp| {
            interp.write_shared(None, b"x\n", false).expect("buffered");
            interp.exit_code = 42;
            interp.exit_explicit = true;
            interp.finish().expect("a warning, not a fatal");
            assert_eq!(interp.exit_code, 42);
        });
    }

    #[test]
    fn stdout_nonfatal_fflush_warns_returns_one_and_discards() {
        let err = Shared::default();
        let captured = err.clone();
        with_interp(Box::new(FailWrite), Box::new(captured), |interp| {
            let key = format!("/dev/stdout{}NONFATAL", '\x1c');
            interp.array_of(PROCINFO).borrow_mut().set(&*key, Value::str(""));
            interp.write_shared(None, b"x\n", false).expect("buffered");
            assert_eq!(interp.fflush(Some("/dev/stdout")).expect("nonfatal"), 1.0);
            assert!(!interp.gstr(ERRNO).is_empty());
            assert_eq!(procinfo_errno(interp), 28.0);
            // Discarded: the second flush succeeds, `ERRNO` standing,
            // and a successful print after it clears `ERRNO`.
            assert_eq!(interp.fflush(Some("/dev/stdout")).expect("discarded"), 0.0);
            assert!(!interp.gstr(ERRNO).is_empty());
            interp.write_shared(None, b"y\n", false).expect("buffered");
            assert_eq!(&*interp.gstr(ERRNO), "");
            assert_eq!(procinfo_errno(interp), 0.0);
            // Plain output at the end warns and sets status 1 even
            // under `NONFATAL`, where an entry would be silent.
            interp.finish().expect("a warning, not a fatal");
            assert_eq!(interp.exit_code, 1);
        });
        assert!(err.text().contains("warning: error writing standard output: "), "{}", err.text());
        assert_eq!(err.text().matches("warning:").count(), 2, "{}", err.text());
    }

    /// A `/dev/stderr` entry writes through over the shared
    /// stream: a print to a failing one fails in that statement,
    /// `ERRNO` is set at once under `NONFATAL`, the fault stands
    /// for the other entry name too, and its `close` then
    /// succeeds and clears `ERRNO`. With no entry,
    /// `fflush("/dev/stderr")` is 0 even when the descriptor
    /// itself cannot be written.
    #[test]
    fn stderr_entry_writes_through() {
        with_interp(Box::new(io::sink()), Box::new(FailWrite), |interp| {
            stderr_entry(interp, "/dev/stderr");
            match unboxed(interp.write(Some(&redirect("/dev/stderr")), b"x\n", false)) {
                Err(Jump::Fatal(m)) => assert!(m.starts_with("print to \"/dev/stderr\" failed: "), "{m}"),
                other => panic!("write gave {other:?}"),
            }
        });
        let shared = Shared::default();
        let kept = shared.clone();
        with_interp(Box::new(io::sink()), Box::new(kept), |interp| {
            stderr_entry(interp, "/dev/fd/2");
            interp.write(Some(&redirect("/dev/fd/2")), b"now\n", false).expect("written through");
            // Already out, before any flush or close.
            assert_eq!(shared.text(), "now\n");
            assert_eq!(interp.fflush(Some("/dev/fd/2")).expect("nothing buffered"), 0.0);
            assert_eq!(interp.close("/dev/fd/2").expect("close"), 0.0);
        });
        with_interp(Box::new(io::sink()), Box::new(FailWrite), |interp| {
            let key = format!("/dev/stderr{}NONFATAL", '\x1c');
            interp.array_of(PROCINFO).borrow_mut().set(&*key, Value::str(""));
            stderr_entry(interp, "/dev/stderr");
            stderr_entry(interp, "/dev/fd/2");
            interp.write(Some(&redirect("/dev/stderr")), b"x\n", false).expect("nonfatal at once");
            assert!(!interp.gstr(ERRNO).is_empty());
            assert_eq!(procinfo_errno(interp), 28.0);
            // The shared fault stands for the other name, whose
            // policy does not cover it.
            match unboxed(interp.write(Some(&redirect("/dev/fd/2")), b"y\n", false)) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "print to \"/dev/fd/2\" failed: reason unknown"),
                other => panic!("write gave {other:?}"),
            }
        });
        with_interp(Box::new(io::sink()), Box::new(FailWrite), |interp| {
            let key = format!("/dev/stderr{}NONFATAL", '\x1c');
            interp.array_of(PROCINFO).borrow_mut().set(&*key, Value::str(""));
            stderr_entry(interp, "/dev/stderr");
            interp.write(Some(&redirect("/dev/stderr")), b"x\n", false).expect("nonfatal at once");
            assert_eq!(interp.close("/dev/stderr").expect("close"), 0.0);
            assert_eq!(&*interp.gstr(ERRNO), "");
            assert_eq!(procinfo_errno(interp), 0.0);
        });
        with_interp(Box::new(io::sink()), Box::new(FailWrite), |interp| {
            assert_eq!(interp.fflush(Some("/dev/stderr")).expect("unbuffered"), 0.0);
        });
    }

    /// A standard entry opens over its stream however the
    /// descriptor stands (#18): with fd 1 closed, a small print
    /// to `/dev/stdout`, `-` or `/dev/fd/1` is buffered, the
    /// next statement runs, `ERRNO` stays empty under
    /// `NONFATAL`, and only finalisation's flush is fatal
    /// `EBADF`, as gawk 5.2.1 has it. A named `fflush` meets
    /// the failure there instead, a `close` is fatal `reason
    /// unknown`, and either is resolved by the entry's exact
    /// policy; reopening after a nonfatal close buffers again.
    /// With fd 2 closed, a standard-error entry writes through,
    /// so its print fails in the statement, `ERRNO` set at once
    /// under `NONFATAL`. A print past the buffer meets the
    /// closed descriptor in its own statement, as on
    /// `/dev/full`.
    #[test]
    fn std_entry_opens_on_a_closed_descriptor() {
        for name in ["/dev/stdout", "-", "/dev/fd/1"] {
            let err = Shared::default();
            let captured = err.clone();
            with_interp(Box::new(BadFdWrite), Box::new(captured), |interp| {
                interp.write(Some(&redirect(name)), b"x\n", false).expect("buffered, not cannot-redirect");
                interp.write(Some(&redirect("/dev/stderr")), b"after\n", false).expect("after runs");
                assert_eq!(&*interp.gstr(ERRNO), "");
                match unboxed(interp.finish()) {
                    Err(Jump::Fatal(m)) => {
                        assert!(m.starts_with(&format!("flush to \"{name}\" failed: ")), "{m}");
                        assert!(!m.contains("No such file"), "{m}");
                    }
                    other => panic!("finish gave {other:?}"),
                }
            });
            assert_eq!(err.text(), "after\n", "{name}");
            // Append opens the same entry, and `NONFATAL` leaves
            // `ERRNO` empty after the small print and is silent
            // at the end.
            with_interp(Box::new(BadFdWrite), Box::new(io::sink()), |interp| {
                let key = format!("{name}{}NONFATAL", '\x1c');
                interp.array_of(PROCINFO).borrow_mut().set(&*key, Value::Num(1.0));
                let append = Redirect::Append(Expr::Str(Text::from(name)));
                interp.write(Some(&append), b"x\n", false).expect("buffered");
                assert_eq!(&*interp.gstr(ERRNO), "");
                interp.finish().expect("nonfatal at the end");
                assert_eq!(interp.exit_code, 0);
            });
        }
        // A named flush and a close meet the closed descriptor
        // where they stand, under the exact name's policy or
        // fatal; after a nonfatal close the entry reopens and
        // buffers again, `ERRNO` empty.
        with_interp(Box::new(BadFdWrite), Box::new(io::sink()), |interp| {
            interp.write(Some(&redirect("/dev/stdout")), b"x\n", false).expect("buffered");
            match unboxed(interp.fflush(Some("/dev/stdout"))) {
                Err(Jump::Fatal(m)) => assert!(m.starts_with("fflush: cannot flush file `/dev/stdout': "), "{m}"),
                other => panic!("fflush gave {other:?}"),
            }
        });
        with_interp(Box::new(BadFdWrite), Box::new(io::sink()), |interp| {
            interp.write(Some(&redirect("/dev/stdout")), b"x\n", false).expect("buffered");
            match unboxed(interp.close("/dev/stdout")) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "flush to \"/dev/stdout\" failed: reason unknown"),
                other => panic!("close gave {other:?}"),
            }
        });
        with_interp(Box::new(BadFdWrite), Box::new(io::sink()), |interp| {
            let key = format!("/dev/stdout{}NONFATAL", '\x1c');
            interp.array_of(PROCINFO).borrow_mut().set(&*key, Value::Num(1.0));
            interp.write(Some(&redirect("/dev/stdout")), b"x\n", false).expect("buffered");
            assert_eq!(interp.fflush(Some("/dev/stdout")).expect("nonfatal"), -1.0);
            assert!(!interp.gstr(ERRNO).is_empty());
            assert_eq!(procinfo_errno(interp), 9.0);
            assert_eq!(interp.close("/dev/stdout").expect("close"), 0.0);
            assert_eq!(&*interp.gstr(ERRNO), "");
            interp.write(Some(&redirect("/dev/stdout")), b"y\n", false).expect("reopened and buffered");
            assert_eq!(&*interp.gstr(ERRNO), "");
            interp.finish().expect("nonfatal at the end");
        });
        // With nothing buffered and no entry open, flushing
        // plain output is 0 however the descriptor stands:
        // only bytes meeting the stream fail.
        with_interp(Box::new(BadFdWrite), Box::new(io::sink()), |interp| {
            assert_eq!(interp.fflush(Some("/dev/stdout")).expect("nothing buffered"), 0.0);
            assert_eq!(interp.fflush(None).expect("nothing buffered"), 0.0);
            assert_eq!(interp.close("/dev/stdout").expect("never opened"), -1.0);
        });
        // Past the buffer, the print itself meets the closed
        // descriptor.
        with_interp(Box::new(BadFdWrite), Box::new(io::sink()), |interp| {
            match unboxed(interp.write(Some(&redirect("/dev/stdout")), &vec![b'x'; OUT_CAP], false)) {
                Err(Jump::Fatal(m)) => assert!(m.starts_with("print to \"/dev/stdout\" failed: "), "{m}"),
                other => panic!("write gave {other:?}"),
            }
        });
        // Standard error closed: write-through, so the print
        // fails in its statement for either name, and under
        // `NONFATAL` `ERRNO` is set at once and the close then
        // succeeds and clears it.
        for name in ["/dev/stderr", "/dev/fd/2"] {
            with_interp(Box::new(io::sink()), Box::new(BadFdWrite), |interp| {
                match unboxed(interp.write(Some(&redirect(name)), b"x\n", false)) {
                    Err(Jump::Fatal(m)) => assert!(m.starts_with(&format!("print to \"{name}\" failed: ")), "{m}"),
                    other => panic!("write gave {other:?}"),
                }
            });
            with_interp(Box::new(io::sink()), Box::new(BadFdWrite), |interp| {
                let key = format!("{name}{}NONFATAL", '\x1c');
                interp.array_of(PROCINFO).borrow_mut().set(&*key, Value::Num(1.0));
                interp.write(Some(&redirect(name)), b"x\n", false).expect("nonfatal at once");
                assert!(!interp.gstr(ERRNO).is_empty());
                assert_eq!(procinfo_errno(interp), 9.0);
                assert_eq!(interp.close(name).expect("close"), 0.0);
                assert_eq!(&*interp.gstr(ERRNO), "");
                assert_eq!(procinfo_errno(interp), 0.0);
            });
        }
    }

    /// The indicator outlives the discarded buffer: deleting
    /// `NONFATAL` after a nonfatal failure makes the next print, an
    /// explicit close and finalisation fatal `reason unknown`,
    /// while `fflush` still returns 0; putting the policy back
    /// before a close resolves it and clears `ERRNO`. Plain output
    /// is fatal on the next print too, but silent at the end with
    /// no new data.
    #[test]
    fn unresolved_indicator_resolves_by_the_policy_of_the_moment() {
        // @param interp: the interpreter.
        let set_nonfatal = |interp: &mut Interp| {
            interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
        };
        // @param interp: the interpreter.
        let delete_nonfatal = |interp: &mut Interp| {
            interp.array_of(PROCINFO).borrow_mut().remove(KeyRef::of("NONFATAL"));
        };
        with_interp(Box::new(io::sink()), Box::new(io::sink()), |interp| {
            set_nonfatal(interp);
            pending(interp, "bad", Box::new(FailWrite), b"x\n");
            assert_eq!(interp.fflush(Some("bad")).expect("nonfatal"), -1.0);
            delete_nonfatal(interp);
            assert_eq!(interp.fflush(Some("bad")).expect("still returns"), 0.0);
            match unboxed(interp.write(Some(&redirect("bad")), b"y\n", true)) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "printf to \"bad\" failed: reason unknown"),
                other => panic!("write gave {other:?}"),
            }
        });
        with_interp(Box::new(io::sink()), Box::new(io::sink()), |interp| {
            set_nonfatal(interp);
            pending(interp, "bad", Box::new(FailWrite), b"x\n");
            assert_eq!(interp.fflush(Some("bad")).expect("nonfatal"), -1.0);
            delete_nonfatal(interp);
            match unboxed(interp.close("bad")) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "flush to \"bad\" failed: reason unknown"),
                other => panic!("close gave {other:?}"),
            }
        });
        with_interp(Box::new(io::sink()), Box::new(io::sink()), |interp| {
            set_nonfatal(interp);
            pending(interp, "bad", Box::new(FailWrite), b"x\n");
            assert_eq!(interp.fflush(Some("bad")).expect("nonfatal"), -1.0);
            delete_nonfatal(interp);
            match unboxed(interp.finish()) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "flush to \"bad\" failed: reason unknown"),
                other => panic!("finish gave {other:?}"),
            }
        });
        with_interp(Box::new(io::sink()), Box::new(io::sink()), |interp| {
            set_nonfatal(interp);
            pending(interp, "bad", Box::new(FailWrite), b"x\n");
            assert_eq!(interp.fflush(Some("bad")).expect("nonfatal"), -1.0);
            delete_nonfatal(interp);
            set_nonfatal(interp);
            assert_eq!(interp.close("bad").expect("policy back"), 0.0);
            assert_eq!(&*interp.gstr(ERRNO), "");
        });
        with_interp(Box::new(FailWrite), Box::new(io::sink()), |interp| {
            set_nonfatal(interp);
            interp.write_shared(None, b"x\n", false).expect("buffered");
            assert_eq!(interp.fflush(Some("/dev/stdout")).expect("nonfatal"), 1.0);
            delete_nonfatal(interp);
            match unboxed(interp.write_shared(None, b"y\n", false)) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "print to \"standard output\" failed: reason unknown"),
                other => panic!("write gave {other:?}"),
            }
        });
        with_interp(Box::new(FailWrite), Box::new(io::sink()), |interp| {
            set_nonfatal(interp);
            interp.write_shared(None, b"x\n", false).expect("buffered");
            assert_eq!(interp.fflush(Some("/dev/stdout")).expect("nonfatal"), 1.0);
            delete_nonfatal(interp);
            interp.finish().expect("silent with no new data");
            assert_eq!(interp.exit_code, 0);
        });
    }

    /// Plain output and an entry share one buffer: writes through
    /// either side, and to standard error or a file in between,
    /// flush nothing, so the shared bytes keep program order and
    /// standard error, writing through, jumps ahead of them. A
    /// fault met through one side is cleared by a successful
    /// write through the other while the policy stands, and the
    /// end is silent while an entry stands open.
    #[test]
    fn stdout_sides_share_one_buffer_and_indicator() {
        // Plain, entry and plain in one buffer, nothing out yet.
        let out = Shared::default();
        let kept = out.clone();
        with_interp(Box::new(kept), Box::new(io::sink()), |interp| {
            interp.write_shared(None, b"A\n", false).expect("buffered");
            stdout_entry(interp, "/dev/stdout", b"C\n");
            interp.write_shared(None, b"E\n", false).expect("buffered");
            assert_eq!(out.text(), "", "no transition flushed");
            interp.finish().expect("finish");
        });
        assert_eq!(out.text(), "A\nC\nE\n");
        // Entry fault, then plain writes under `NONFATAL`: the
        // fault and `ERRNO` clear, and the end is silent.
        with_interp(Box::new(FailWrite), Box::new(io::sink()), |interp| {
            interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
            stdout_entry(interp, "/dev/stdout", b"hi\n");
            assert_eq!(interp.fflush(Some("/dev/stdout")).expect("nonfatal"), -1.0);
            assert!(!interp.gstr(ERRNO).is_empty());
            interp.write_shared(None, b"a\n", false).expect("plain runs");
            interp.write_shared(None, b"b\n", false).expect("plain runs");
            assert_eq!(&*interp.gstr(ERRNO), "");
            interp.finish().expect("silent while the entry stands open");
            assert_eq!(interp.exit_code, 0);
        });
        // Plain fault, then entry writes: the same, the other way.
        with_interp(Box::new(FailWrite), Box::new(io::sink()), |interp| {
            interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
            stdout_entry(interp, "/dev/stdout", b"");
            interp.write_shared(None, b"hi\n", false).expect("buffered");
            assert_eq!(interp.fflush(None).expect("nonfatal"), -1.0);
            interp.write(Some(&redirect("/dev/stdout")), b"a\n", false).expect("entry runs");
            assert_eq!(&*interp.gstr(ERRNO), "");
            interp.finish().expect("silent");
            assert_eq!(interp.exit_code, 0);
        });
    }

    /// Two standard-output entries open at once share the buffer
    /// but resolve its failure separately at the end, in reverse
    /// opening order: the last opened flushes it, and a nonfatal
    /// failure there leaves the fault for the entry before it,
    /// fatal `reason unknown` unless that entry's exact policy
    /// stands too. A fault already standing resolves the same
    /// way, as does standard error's between its two names.
    #[test]
    fn finish_resolves_every_open_standard_entry() {
        with_interp(Box::new(FailWrite), Box::new(io::sink()), |interp| {
            let key = format!("/dev/fd/1{}NONFATAL", '\x1c');
            interp.array_of(PROCINFO).borrow_mut().set(&*key, Value::Num(1.0));
            stdout_entry(interp, "-", b"x\n");
            stdout_entry(interp, "/dev/fd/1", b"y\n");
            match unboxed(interp.finish()) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "flush to \"-\" failed: reason unknown"),
                other => panic!("finish gave {other:?}"),
            }
        });
        with_interp(Box::new(FailWrite), Box::new(io::sink()), |interp| {
            let key = format!("-{}NONFATAL", '\x1c');
            interp.array_of(PROCINFO).borrow_mut().set(&*key, Value::Num(1.0));
            stdout_entry(interp, "-", b"x\n");
            stdout_entry(interp, "/dev/fd/1", b"y\n");
            match unboxed(interp.finish()) {
                Err(Jump::Fatal(m)) => assert!(m.starts_with("flush to \"/dev/fd/1\" failed: "), "{m}"),
                other => panic!("finish gave {other:?}"),
            }
        });
        with_interp(Box::new(FailWrite), Box::new(io::sink()), |interp| {
            for name in ["-", "/dev/fd/1"] {
                let key = format!("{name}{}NONFATAL", '\x1c');
                interp.array_of(PROCINFO).borrow_mut().set(&*key, Value::Num(1.0));
            }
            stdout_entry(interp, "-", b"x\n");
            stdout_entry(interp, "/dev/fd/1", b"y\n");
            interp.finish().expect("both policies stand");
            assert_eq!(interp.exit_code, 0);
        });
        with_interp(Box::new(FailWrite), Box::new(io::sink()), |interp| {
            let key = format!("/dev/fd/1{}NONFATAL", '\x1c');
            interp.array_of(PROCINFO).borrow_mut().set(&*key, Value::Num(1.0));
            stdout_entry(interp, "-", b"x\n");
            stdout_entry(interp, "/dev/fd/1", b"y\n");
            assert_eq!(interp.fflush(Some("/dev/fd/1")).expect("nonfatal"), -1.0);
            match unboxed(interp.finish()) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "flush to \"-\" failed: reason unknown"),
                other => panic!("finish gave {other:?}"),
            }
        });
        with_interp(Box::new(io::sink()), Box::new(FailWrite), |interp| {
            let key = format!("/dev/fd/2{}NONFATAL", '\x1c');
            interp.array_of(PROCINFO).borrow_mut().set(&*key, Value::Num(1.0));
            stderr_entry(interp, "/dev/stderr");
            stderr_entry(interp, "/dev/fd/2");
            interp.warn_plain("diagnostic");
            match unboxed(interp.finish()) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "flush to \"/dev/stderr\" failed: reason unknown"),
                other => panic!("finish gave {other:?}"),
            }
        });
    }

    /// Standard output on a broken pipe, through a fake writer
    /// so a small flush meets the closed reader deterministically:
    /// a large write dies with 141 in the statement, `NONFATAL`
    /// or not. A small write
    /// meets the pipe at a named flush (fatal for an entry, death
    /// for plain output, or -1 and 1 under `NONFATAL` with the
    /// fault standing), at a close (`reason unknown`, or 0 with
    /// `ERRNO` cleared under `NONFATAL`), or at the end, where
    /// new output behind a nonfatal fault still ends 141 and an
    /// empty `printf` behind it does not.
    #[test]
    fn stdout_entry_broken_pipe_timing() {
        // Large, plain and entry, with and without `NONFATAL`.
        for nonfatal in [false, true] {
            with_interp(Box::new(BrokenWrite), Box::new(io::sink()), |interp| {
                if nonfatal {
                    interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
                }
                stdout_entry(interp, "/dev/stdout", b"");
                match unboxed(interp.write(Some(&redirect("/dev/stdout")), &vec![b'x'; OUT_CAP], false)) {
                    Err(Jump::Away(Flow::Exit)) => {}
                    other => panic!("large entry write gave {other:?}"),
                }
                assert_eq!(interp.exit_code, 141);
                assert!(interp.dead_broken);
                match unboxed(interp.finish()) {
                    Err(Jump::Away(Flow::Exit)) => {}
                    other => panic!("dead finish gave {other:?}"),
                }
                assert_eq!(interp.exit_code, 141);
            });
            with_interp(Box::new(BrokenWrite), Box::new(io::sink()), |interp| {
                if nonfatal {
                    interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
                }
                match unboxed(interp.write_shared(None, &vec![b'x'; OUT_CAP], false)) {
                    Err(Jump::Away(Flow::Exit)) => {}
                    other => panic!("large plain write gave {other:?}"),
                }
                assert_eq!(interp.exit_code, 141);
            });
        }
        // Small entry, named flush fatal; close `reason unknown`.
        with_interp(Box::new(BrokenWrite), Box::new(io::sink()), |interp| {
            stdout_entry(interp, "/dev/stdout", b"x\n");
            match unboxed(interp.fflush(Some("/dev/stdout"))) {
                Err(Jump::Fatal(m)) => assert!(m.starts_with("fflush: cannot flush file `/dev/stdout': "), "{m}"),
                other => panic!("fflush gave {other:?}"),
            }
        });
        with_interp(Box::new(BrokenWrite), Box::new(io::sink()), |interp| {
            stdout_entry(interp, "-", b"x\n");
            match unboxed(interp.close("-")) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "flush to \"-\" failed: reason unknown"),
                other => panic!("close gave {other:?}"),
            }
        });
        // A small entry left to the end dies there with 141,
        // `NONFATAL` or not; an empty `printf` behind its buffered
        // bytes changes nothing.
        for nonfatal in [false, true] {
            with_interp(Box::new(BrokenWrite), Box::new(io::sink()), |interp| {
                if nonfatal {
                    interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
                }
                stdout_entry(interp, "/dev/stdout", b"x\n");
                interp.write(Some(&redirect("/dev/stdout")), b"", true).expect("empty printf runs");
                match unboxed(interp.finish()) {
                    Err(Jump::Away(Flow::Exit)) => {}
                    other => panic!("finish gave {other:?}"),
                }
                assert_eq!(interp.exit_code, 141);
            });
        }
        // Plain output's named flush dies too; under `NONFATAL`
        // it warns, returns 1, sets `ERRNO`, and the end is
        // silent with nothing new behind the fault.
        with_interp(Box::new(BrokenWrite), Box::new(io::sink()), |interp| {
            interp.write_shared(None, b"x\n", false).expect("buffered");
            match unboxed(interp.fflush(Some("/dev/stdout"))) {
                Err(Jump::Away(Flow::Exit)) => {}
                other => panic!("plain fflush gave {other:?}"),
            }
            assert_eq!(interp.exit_code, 141);
        });
        let err = Shared::default();
        let captured = err.clone();
        with_interp(Box::new(BrokenWrite), Box::new(captured), |interp| {
            interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
            interp.write_shared(None, b"x\n", false).expect("buffered");
            assert_eq!(interp.fflush(Some("/dev/stdout")).expect("nonfatal"), 1.0);
            assert_eq!(&*interp.gstr(ERRNO), "Broken pipe");
            interp.finish().expect("silent");
            assert_eq!(interp.exit_code, 0);
        });
        assert!(err.text().contains("warning: error writing standard output: Broken pipe"), "{}", err.text());
        // Small entry under `NONFATAL`: named flush -1, then a
        // plain print runs and the end is still 141.
        with_interp(Box::new(BrokenWrite), Box::new(io::sink()), |interp| {
            interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
            stdout_entry(interp, "/dev/stdout", b"x\n");
            assert_eq!(interp.fflush(Some("/dev/stdout")).expect("nonfatal"), -1.0);
            assert!(!interp.gstr(ERRNO).is_empty());
            interp.write_shared(None, b"plain\n", false).expect("plain print runs");
            assert_eq!(&*interp.gstr(ERRNO), "");
            match unboxed(interp.finish()) {
                Err(Jump::Away(Flow::Exit)) => {}
                other => panic!("finish gave {other:?}"),
            }
            assert_eq!(interp.exit_code, 141);
        });
        // An empty `printf` behind the fault clears `ERRNO` and
        // does not revive the end's 141.
        with_interp(Box::new(BrokenWrite), Box::new(io::sink()), |interp| {
            interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
            stdout_entry(interp, "/dev/stdout", b"x\n");
            assert_eq!(interp.fflush(Some("/dev/stdout")).expect("nonfatal"), -1.0);
            interp.write(Some(&redirect("/dev/stdout")), b"", true).expect("empty printf runs");
            assert_eq!(&*interp.gstr(ERRNO), "");
            interp.finish().expect("resolved");
            assert_eq!(interp.exit_code, 0);
        });
        // Close under `NONFATAL`: 0, `ERRNO` cleared, silent end.
        with_interp(Box::new(BrokenWrite), Box::new(io::sink()), |interp| {
            interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
            interp.set_errno("prev", Some(28));
            stdout_entry(interp, "/dev/fd/1", b"x\n");
            assert_eq!(interp.close("/dev/fd/1").expect("nonfatal close"), 0.0);
            assert_eq!(&*interp.gstr(ERRNO), "");
            assert_eq!(procinfo_errno(interp), 0.0);
            interp.finish().expect("resolved");
            assert_eq!(interp.exit_code, 0);
        });
        // `fflush()` on a small entry dies; under `NONFATAL` it
        // warns, returns -1, and the end is silent with nothing
        // new behind the fault.
        with_interp(Box::new(BrokenWrite), Box::new(io::sink()), |interp| {
            stdout_entry(interp, "/dev/stdout", b"x\n");
            match unboxed(interp.fflush(None)) {
                Err(Jump::Away(Flow::Exit)) => {}
                other => panic!("fflush() gave {other:?}"),
            }
            assert_eq!(interp.exit_code, 141);
        });
        let err = Shared::default();
        let captured = err.clone();
        with_interp(Box::new(BrokenWrite), Box::new(captured), |interp| {
            interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
            stdout_entry(interp, "/dev/stdout", b"x\n");
            assert_eq!(interp.fflush(None).expect("nonfatal"), -1.0);
            assert!(!interp.gstr(ERRNO).is_empty());
            interp.finish().expect("silent");
            assert_eq!(interp.exit_code, 0);
        });
        assert!(err.text().contains("warning: error writing standard output: "), "{}", err.text());
    }

    /// A pipe already open still runs when standard output
    /// dies on a broken pipe, in opening order with what it
    /// gathered, while a file still open loses its buffer:
    /// met in a large write, in `fflush()`, `system()` or
    /// opening another pipe (which is then never created), or
    /// at the end in an entry opened after the pipe, where a
    /// file closed before that entry in reverse opening order
    /// keeps its output and one still open behind it does not.
    /// Expected answers are gawk 5.2.1's with its stdout reader
    /// gone; the fake writer makes the small flushes
    /// deterministic.
    #[test]
    fn broken_pipe_still_runs_open_pipes() {
        // A large write: both pipes run in opening order, the
        // file between them is not flushed, status stays 141,
        // and a second finish runs nothing again.
        let ran = Rc::new(RefCell::new(Vec::new()));
        let file = Shared::default();
        let kept = file.clone();
        with_interp_exec(Box::new(BrokenWrite), Box::new(io::sink()), ran.clone(), |interp| {
            pipe_entry(interp, "cat > one.txt", b"y\n");
            pending(interp, "fileout.txt", Box::new(kept), b"F\n");
            pipe_entry(interp, "cat > two.txt", b"z\n");
            match unboxed(interp.write_shared(None, &vec![b'x'; OUT_CAP], false)) {
                Err(Jump::Away(Flow::Exit)) => {}
                other => panic!("large write gave {other:?}"),
            }
            match unboxed(interp.finish()) {
                Err(Jump::Away(Flow::Exit)) => {}
                other => panic!("dead finish gave {other:?}"),
            }
            assert_eq!(interp.exit_code, 141);
            match unboxed(interp.finish()) {
                Err(Jump::Away(Flow::Exit)) => {}
                other => panic!("second finish gave {other:?}"),
            }
        });
        assert_eq!(
            *ran.borrow(),
            vec![("cat > one.txt".to_string(), Some(b"y\n".to_vec())), ("cat > two.txt".to_string(), Some(b"z\n".to_vec()))]
        );
        assert_eq!(file.text(), "");
        // `fflush()` and `system()` meet it flushing everything
        // first: the pipe runs, the file does not flush, and
        // the system command itself never runs.
        for system in [false, true] {
            let ran = Rc::new(RefCell::new(Vec::new()));
            let file = Shared::default();
            let kept = file.clone();
            with_interp_exec(Box::new(BrokenWrite), Box::new(io::sink()), ran.clone(), |interp| {
                pipe_entry(interp, "cat > pipeout.txt", b"y\n");
                pending(interp, "fileout.txt", Box::new(kept), b"F\n");
                interp.write_shared(None, b"x\n", false).expect("buffered");
                let died = if system {
                    interp.builtin(Builtin::System, &[Expr::Str(Text::from("echo sys"))])
                } else {
                    interp.fflush(None).map(Value::Num)
                };
                match unboxed(died) {
                    Err(Jump::Away(Flow::Exit)) => {}
                    other => panic!("flush gave {other:?}"),
                }
                match unboxed(interp.finish()) {
                    Err(Jump::Away(Flow::Exit)) => {}
                    other => panic!("dead finish gave {other:?}"),
                }
                assert_eq!(interp.exit_code, 141);
            });
            assert_eq!(*ran.borrow(), vec![("cat > pipeout.txt".to_string(), Some(b"y\n".to_vec()))]);
            assert_eq!(file.text(), "");
        }
        // Opening another pipe meets it in the flush first: the
        // new pipe is never created, the one already open runs.
        let ran = Rc::new(RefCell::new(Vec::new()));
        with_interp_exec(Box::new(BrokenWrite), Box::new(io::sink()), ran.clone(), |interp| {
            pipe_entry(interp, "cat > pipeout.txt", b"y\n");
            interp.write_shared(None, b"x\n", false).expect("buffered");
            let new_pipe = Redirect::Pipe(Expr::Str(Text::from("cat > new.txt")));
            match unboxed(interp.write(Some(&new_pipe), b"z\n", false)) {
                Err(Jump::Away(Flow::Exit)) => {}
                other => panic!("pipe open gave {other:?}"),
            }
            match unboxed(interp.finish()) {
                Err(Jump::Away(Flow::Exit)) => {}
                other => panic!("dead finish gave {other:?}"),
            }
            assert_eq!(interp.exit_code, 141);
        });
        assert_eq!(*ran.borrow(), vec![("cat > pipeout.txt".to_string(), Some(b"y\n".to_vec()))]);
        // A small entry opened after the pipes meets it at the
        // end: the pipes run in opening order, a file opened
        // after the entry was already closed and keeps its
        // output, and a file between pipe and entry, still
        // open behind it, loses its buffer.
        let ran = Rc::new(RefCell::new(Vec::new()));
        let (between, after) = (Shared::default(), Shared::default());
        let (kept_between, kept_after) = (between.clone(), after.clone());
        with_interp_exec(Box::new(BrokenWrite), Box::new(io::sink()), ran.clone(), |interp| {
            pipe_entry(interp, "cat > one.txt", b"y\n");
            pending(interp, "between.txt", Box::new(kept_between), b"F\n");
            pipe_entry(interp, "cat > two.txt", b"z\n");
            stdout_entry(interp, "/dev/stdout", b"x\n");
            pending(interp, "after.txt", Box::new(kept_after), b"G\n");
            match unboxed(interp.finish()) {
                Err(Jump::Away(Flow::Exit)) => {}
                other => panic!("finish gave {other:?}"),
            }
            assert_eq!(interp.exit_code, 141);
        });
        assert_eq!(
            *ran.borrow(),
            vec![("cat > one.txt".to_string(), Some(b"y\n".to_vec())), ("cat > two.txt".to_string(), Some(b"z\n".to_vec()))]
        );
        assert_eq!(between.text(), "");
        assert_eq!(after.text(), "G\n");
    }

    /// An output pipe's lifecycle (#15) against a fake command:
    /// the write error and the child's status are separate
    /// channels, every close and finish waits exactly once
    /// whatever the flush did, a spawn that cannot be made is a
    /// redirection that cannot be opened with no entry left, and
    /// the flush of everything words a pipe's failure a pipe
    /// flush. Expected answers are gawk 5.2.1's.
    #[test]
    fn pipe_write_error_and_child_status_are_separate() {
        /// A redirection to a command.
        /// @param name: the command.
        fn pipe_redirect(name: &str) -> Redirect {
            Redirect::Pipe(Expr::Str(Text::from(name)))
        }
        fn broken_child(waits: Rc<RefCell<u32>>, status: u8) -> PipeChild {
            PipeChild {
                writer: Box::new(BrokenWrite),
                wait: Box::new(move || {
                    *waits.borrow_mut() += 1;
                    Ok(status)
                }),
            }
        }
        // Fatal in the print; cleanup still waits, once.
        let waits = Rc::new(RefCell::new(0));
        let kept = waits.clone();
        with_interp_spawn(
            Box::new(io::sink()),
            Box::new(io::sink()),
            move |_| Ok(broken_child(kept.clone(), 7)),
            |interp| {
                match unboxed(interp.write(Some(&pipe_redirect("head -c 10")), &vec![b'x'; OUT_CAP], false)) {
                    Err(Jump::Fatal(m)) => assert_eq!(m, "print to \"head -c 10\" failed: Broken pipe"),
                    other => panic!("write gave {other:?}"),
                }
                let outcome = interp.finish_inner(true);
                assert!(outcome.new_fatal.is_none(), "cleanup reports nothing again");
            },
        );
        assert_eq!(*waits.borrow(), 1, "waited exactly once");
        // Under `NONFATAL`: the named flush reports the error,
        // the close returns the child's status, `ERRNO` cleared.
        let waits = Rc::new(RefCell::new(0));
        let kept = waits.clone();
        with_interp_spawn(
            Box::new(io::sink()),
            Box::new(io::sink()),
            move |_| Ok(broken_child(kept.clone(), 7)),
            |interp| {
                interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
                interp.write(Some(&pipe_redirect("head -c 10")), &vec![b'x'; OUT_CAP], false).expect("nonfatal write");
                assert_eq!(&*interp.gstr(ERRNO), "Broken pipe");
                interp.write(Some(&pipe_redirect("head -c 10")), b"x\n", false).expect("remainder write");
                assert_eq!(interp.fflush(Some("head -c 10")).expect("nonfatal fflush"), -1.0);
                assert_eq!(interp.fflush(Some("head -c 10")).expect("second fflush"), 0.0);
                assert_eq!(&*interp.gstr(ERRNO), "Broken pipe");
                assert_eq!(interp.close("head -c 10").expect("close"), 7.0);
                assert_eq!(&*interp.gstr(ERRNO), "");
            },
        );
        assert_eq!(*waits.borrow(), 1, "waited exactly once");
        // Closing with a remainder standing meets the real error:
        // under `NONFATAL` the status stands and `ERRNO` is set.
        // One failed print alone leaves no remainder, and its
        // close clears `ERRNO` instead, as gawk has it.
        let waits = Rc::new(RefCell::new(0));
        let kept = waits.clone();
        with_interp_spawn(
            Box::new(io::sink()),
            Box::new(io::sink()),
            move |_| Ok(broken_child(kept.clone(), 7)),
            |interp| {
                interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
                interp.write(Some(&pipe_redirect("exit 7")), b"x\n", false).expect("nonfatal write");
                interp.write(Some(&pipe_redirect("exit 7")), b"y\n", false).expect("remainder write");
                assert_eq!(interp.close("exit 7").expect("close"), 7.0);
                assert_eq!(&*interp.gstr(ERRNO), "Broken pipe");
            },
        );
        assert_eq!(*waits.borrow(), 1, "waited exactly once");
        // The flush of everything words it a pipe flush.
        let captured = Shared::default();
        let kept_err = captured.clone();
        let waits = Rc::new(RefCell::new(0));
        let kept = waits.clone();
        with_interp_spawn(
            Box::new(io::sink()),
            Box::new(kept_err),
            move |_| Ok(broken_child(kept.clone(), 0)),
            |interp| {
                interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
                interp.write(Some(&pipe_redirect("head -c 10")), b"x\n", false).expect("nonfatal write");
                interp.write(Some(&pipe_redirect("head -c 10")), b"y\n", false).expect("remainder write");
                let outcome = interp.flush_all(FlushCtx::FflushAll).expect("nonfatal flush_all");
                assert!(outcome.nonfatal);
                assert_eq!(interp.close("head -c 10").expect("close"), 0.0);
            },
        );
        assert!(captured.text().contains("warning: pipe flush of `head -c 10' failed: Broken pipe"), "{}", captured.text());
        // A standing indicator with the policy deleted since is
        // fatal `reason unknown` at the end, and the child is
        // still waited for.
        let waits = Rc::new(RefCell::new(0));
        let kept = waits.clone();
        with_interp_spawn(
            Box::new(io::sink()),
            Box::new(io::sink()),
            move |_| Ok(broken_child(kept.clone(), 0)),
            |interp| {
                interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
                interp.write(Some(&pipe_redirect("head -c 10")), &vec![b'x'; OUT_CAP], false).expect("nonfatal write");
                interp.array_of(PROCINFO).borrow_mut().remove(KeyRef::of("NONFATAL"));
                match unboxed(interp.finish()) {
                    Err(Jump::Fatal(m)) => assert_eq!(m, "flush to \"head -c 10\" failed: reason unknown"),
                    other => panic!("finish gave {other:?}"),
                }
            },
        );
        assert_eq!(*waits.borrow(), 1, "waited exactly once");
        // A spawn that cannot be made leaves no entry: fatal, or
        // dropped under `NONFATAL` with `ERRNO` set.
        with_interp_spawn(
            Box::new(io::sink()),
            Box::new(io::sink()),
            |_| Err("Resource temporarily unavailable".to_string()),
            |interp| {
                match unboxed(interp.write(Some(&pipe_redirect("cat")), b"x\n", false)) {
                    Err(Jump::Fatal(m)) => {
                        assert_eq!(m, "cannot redirect to `cat': Resource temporarily unavailable")
                    }
                    other => panic!("write gave {other:?}"),
                }
                assert_eq!(interp.close("cat").expect("close"), -1.0);
            },
        );
        with_interp_spawn(
            Box::new(io::sink()),
            Box::new(io::sink()),
            |_| Err("Resource temporarily unavailable".to_string()),
            |interp| {
                interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
                interp.write(Some(&pipe_redirect("cat")), b"x\n", false).expect("dropped write");
                assert_eq!(&*interp.gstr(ERRNO), "Resource temporarily unavailable");
                assert_eq!(interp.close("cat").expect("close"), -1.0);
            },
        );
        // A wait that fails is -1, and a fatal flush failure
        // stands over it.
        with_interp_spawn(
            Box::new(io::sink()),
            Box::new(io::sink()),
            |_| Ok(PipeChild { writer: Box::new(io::sink()), wait: Box::new(|| Err("the command's thread stopped".into())) }),
            |interp| {
                interp.write(Some(&pipe_redirect("cat")), b"x\n", false).expect("write");
                assert_eq!(interp.close("cat").expect("close"), -1.0);
            },
        );
        with_interp_spawn(
            Box::new(io::sink()),
            Box::new(io::sink()),
            |_| Ok(PipeChild { writer: Box::new(BrokenWrite), wait: Box::new(|| Err("the command's thread stopped".into())) }),
            |interp| {
                interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
                interp.write(Some(&pipe_redirect("head -c 10")), b"x\n", false).expect("nonfatal write");
                interp.write(Some(&pipe_redirect("head -c 10")), b"y\n", false).expect("remainder write");
                interp.array_of(PROCINFO).borrow_mut().remove(KeyRef::of("NONFATAL"));
                match unboxed(interp.close("head -c 10")) {
                    Err(Jump::Fatal(m)) => assert_eq!(m, "flush to \"head -c 10\" failed: Broken pipe"),
                    other => panic!("close gave {other:?}"),
                }
            },
        );
    }

    /// A diagnostic that failed before the interpreter existed
    /// stands on standard error from the start: closing its
    /// entry is fatal `reason unknown`, or 0 with `ERRNO`
    /// cleared under the entry's policy.
    #[test]
    fn diagnostic_failure_before_start_stands_on_stderr() {
        with_interp(Box::new(io::sink()), Box::new(FailWrite), |interp| {
            interp.note_diagnostic_failure();
            stderr_entry(interp, "/dev/stderr");
            match unboxed(interp.close("/dev/stderr")) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "flush to \"/dev/stderr\" failed: reason unknown"),
                other => panic!("close gave {other:?}"),
            }
        });
        with_interp(Box::new(io::sink()), Box::new(FailWrite), |interp| {
            let key = format!("/dev/stderr{}NONFATAL", '\x1c');
            interp.array_of(PROCINFO).borrow_mut().set(&*key, Value::Num(1.0));
            interp.set_errno("prev", Some(28));
            interp.note_diagnostic_failure();
            stderr_entry(interp, "/dev/stderr");
            assert_eq!(interp.close("/dev/stderr").expect("nonfatal close"), 0.0);
            assert_eq!(&*interp.gstr(ERRNO), "");
            assert_eq!(procinfo_errno(interp), 0.0);
        });
    }

    /// The silent flush before a diagnostic or closing something
    /// else: an open entry's failure discards the buffer and
    /// leaves `ERRNO` standing, but is not resolved — fatal
    /// `reason unknown` at finalisation, silent under
    /// `NONFATAL` for the entry's exact name, a broken pipe
    /// there fatal `reason unknown` too, and a fault already
    /// standing left standing. Plain output's failure there is
    /// resolved, with no warning and no final warning either.
    #[test]
    fn silent_stdout_flush_failure_stands_until_finish() {
        with_interp(Box::new(FailWrite), Box::new(io::sink()), |interp| {
            stdout_entry(interp, "/dev/stdout", b"x\n");
            interp.silent_flush_stdout();
            assert_eq!(&*interp.gstr(ERRNO), "");
            match unboxed(interp.finish()) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "flush to \"/dev/stdout\" failed: reason unknown"),
                other => panic!("finish gave {other:?}"),
            }
        });
        with_interp(Box::new(FailWrite), Box::new(io::sink()), |interp| {
            let key = format!("/dev/stdout{}NONFATAL", '\x1c');
            interp.array_of(PROCINFO).borrow_mut().set(&*key, Value::Num(1.0));
            stdout_entry(interp, "/dev/stdout", b"x\n");
            interp.silent_flush_stdout();
            assert_eq!(&*interp.gstr(ERRNO), "");
            interp.finish().expect("nonfatal entry is silent");
            assert_eq!(interp.exit_code, 0);
        });
        with_interp(Box::new(BrokenWrite), Box::new(io::sink()), |interp| {
            stdout_entry(interp, "/dev/stdout", b"x\n");
            interp.silent_flush_stdout();
            match unboxed(interp.finish()) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "flush to \"/dev/stdout\" failed: reason unknown"),
                other => panic!("finish gave {other:?}"),
            }
        });
        with_interp(Box::new(FailWrite), Box::new(io::sink()), |interp| {
            interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
            stdout_entry(interp, "/dev/stdout", b"x\n");
            assert_eq!(interp.fflush(Some("/dev/stdout")).expect("nonfatal"), -1.0);
            interp.array_of(PROCINFO).borrow_mut().remove(KeyRef::of("NONFATAL"));
            interp.silent_flush_stdout();
            match unboxed(interp.finish()) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "flush to \"/dev/stdout\" failed: reason unknown"),
                other => panic!("finish gave {other:?}"),
            }
        });
        let err = Shared::default();
        let captured = err.clone();
        // Fails the buffered write, as `/dev/full` does, but an
        // empty flush after the discard succeeds, as it does there.
        let plain = Chunky::new(100);
        plain.0.borrow_mut().fail_after = Some(0);
        with_interp(Box::new(plain), Box::new(captured), |interp| {
            interp.write_shared(None, b"x\n", false).expect("buffered");
            interp.silent_flush_stdout();
            interp.finish().expect("plain output is resolved");
            assert_eq!(interp.exit_code, 0);
        });
        assert_eq!(err.text(), "");
    }

    /// A writer that records each write it receives, in order,
    /// into a shared log, optionally failing as `/dev/full` does:
    /// finalisation's ordering made observable.
    struct OrderWrite(Rc<RefCell<Vec<String>>>, &'static str, bool);

    impl Write for OrderWrite {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().push(format!("{}:{}", self.1, String::from_utf8_lossy(bytes).trim_end()));
            if self.2 { Err(io::Error::from_raw_os_error(28)) } else { Ok(bytes.len()) }
        }

        fn flush(&mut self) -> io::Result<()> {
            if self.2 { Err(io::Error::from_raw_os_error(28)) } else { Ok(()) }
        }
    }

    /// An interpreter whose standard output and pipe commands record into one ordered log: `stdout:<bytes>` for a flush of the shared buffer, `pipe:<command>` for a pipe run.
    /// @param log: gets both; @param run: what to do with the interpreter.
    fn with_interp_ordered(log: Rc<RefCell<Vec<String>>>, run: impl FnOnce(&mut Interp)) {
        let prog = Program {
            begin: Vec::new(),
            end: Vec::new(),
            begin_file: Vec::new(),
            end_file: Vec::new(),
            rules: Vec::new(),
            funcs: Vec::new(),
            globals: super::super::parse::SPECIALS.iter().map(|s| (*s).to_string()).collect(),
            regexes: Vec::new(),
            warnings: Vec::new(),
            takes_record: true,
        };
        let stdin = || Box::new(io::empty()) as Box<dyn Read>;
        let path = |name: &str| PathBuf::from(name);
        let device = |_: &str| -> Option<OpenFile> { None };
        let exec_log = log.clone();
        // @param name: the command.
        let exec = move |name: &str| -> Result<u8, String> {
            exec_log.borrow_mut().push(format!("pipe:{name}"));
            Ok(0)
        };
        // A spawned pipe command records itself when it is waited
        // for, where its close stands in the order.
        let spawn_log = log.clone();
        let spawn = move |name: &str| -> Result<PipeChild, String> {
            let log = spawn_log.clone();
            let name = name.to_string();
            Ok(PipeChild {
                writer: Box::new(io::sink()),
                wait: Box::new(move || {
                    log.borrow_mut().push(format!("pipe:{name}"));
                    Ok(0)
                }),
            })
        };
        let place = |_: usize| "cmd. line:1".to_string();
        let host = Host {
            stdin: &stdin,
            path: &path,
            device: &device,
            env: Vec::new(),
            exec: &exec,
            write_to: &spawn,
            read_from: &nothing_to_read,
            place: &place,
            tz: None,
            chars: Chars::Text,
        };
        let out = OrderWrite(log, "stdout", false);
        run(&mut Interp::new(&prog, &host, Box::new(out), Box::new(io::sink()), false));
    }

    /// Fatal cleanup ordering (#16), gawk 5.2.1's answers with
    /// standard output redirected to a file: on a fatal in the
    /// program, and on a fatal finalisation itself meets, pending
    /// plain standard output goes out before every pipe still
    /// open, and a file's pending bytes are flushed before the
    /// pipe runs, so the pipe reads them. A normal finish and a
    /// `NONFATAL` finish keep the pipe before pending plain
    /// output, and a standard-output entry opened after every
    /// pipe still flushes before it.
    #[test]
    fn fatal_cleanup_flushes_stdout_and_files_before_pipes() {
        // Fatal in the program: stdout, then both pipes in
        // opening order, the good file flushed before them too.
        let log = Rc::new(RefCell::new(Vec::new()));
        let kept = log.clone();
        with_interp_ordered(log.clone(), |interp| {
            pipe_entry(interp, "cat", b"y\n");
            pending(interp, "good.txt", Box::new(OrderWrite(kept, "file", false)), b"b\n");
            pipe_entry(interp, "cat2", b"p2\n");
            interp.write_shared(None, b"z\n", false).expect("buffered");
            let outcome = interp.finish_inner(true);
            assert!(outcome.new_fatal.is_none(), "cleanup reports nothing again");
        });
        assert_eq!(*log.borrow(), vec!["file:b", "stdout:z", "pipe:cat", "pipe:cat2"]);
        // Fatal met at finalisation, flushing a bad file:
        // promoted to the same ordering, its message standing.
        let log = Rc::new(RefCell::new(Vec::new()));
        let kept = log.clone();
        with_interp_ordered(log.clone(), |interp| {
            pipe_entry(interp, "cat", b"y\n");
            interp.write_shared(None, b"z\n", false).expect("buffered");
            pending(interp, "bad", Box::new(OrderWrite(kept, "badfile", true)), b"x\n");
            match unboxed(interp.finish()) {
                Err(Jump::Fatal(m)) => assert!(m.starts_with("flush to \"bad\" failed: "), "{m}"),
                other => panic!("finish gave {other:?}"),
            }
        });
        assert_eq!(*log.borrow(), vec!["badfile:x", "stdout:z", "pipe:cat"]);
        // A pending fatal indicator promotes the same way, and
        // the first fatal in reverse opening order stands.
        let log = Rc::new(RefCell::new(Vec::new()));
        let kept = log.clone();
        with_interp_ordered(log.clone(), |interp| {
            pipe_entry(interp, "cat", b"y\n");
            interp.write_shared(None, b"z\n", false).expect("buffered");
            pending(interp, "older-bad", Box::new(OrderWrite(kept.clone(), "older", true)), b"x\n");
            pending(interp, "newer-bad", Box::new(OrderWrite(kept, "newer", true)), b"x\n");
            match unboxed(interp.finish()) {
                Err(Jump::Fatal(m)) => assert!(m.starts_with("flush to \"newer-bad\" failed: "), "{m}"),
                other => panic!("finish gave {other:?}"),
            }
        });
        assert_eq!(*log.borrow(), vec!["newer:x", "older:x", "stdout:z", "pipe:cat"]);
        // A standard-error entry's standing fault, fatal at the
        // end, promotes it too.
        let log = Rc::new(RefCell::new(Vec::new()));
        with_interp_ordered(log.clone(), |interp| {
            pipe_entry(interp, "cat", b"y\n");
            interp.write_shared(None, b"z\n", false).expect("buffered");
            stderr_entry(interp, "/dev/stderr");
            interp.err_fault = true;
            match unboxed(interp.finish()) {
                Err(Jump::Fatal(m)) => assert_eq!(m, "flush to \"/dev/stderr\" failed: reason unknown"),
                other => panic!("finish gave {other:?}"),
            }
        });
        assert_eq!(*log.borrow(), vec!["stdout:z", "pipe:cat"]);
        // Normal finish: the pipe still runs before pending
        // plain output.
        let log = Rc::new(RefCell::new(Vec::new()));
        with_interp_ordered(log.clone(), |interp| {
            pipe_entry(interp, "cat", b"y\n");
            interp.write_shared(None, b"z\n", false).expect("buffered");
            interp.finish().expect("normal finish");
        });
        assert_eq!(*log.borrow(), vec!["pipe:cat", "stdout:z"]);
        // `NONFATAL` finish: no promotion, the same order.
        let log = Rc::new(RefCell::new(Vec::new()));
        let kept = log.clone();
        with_interp_ordered(log.clone(), |interp| {
            interp.array_of(PROCINFO).borrow_mut().set("NONFATAL", Value::Num(1.0));
            pipe_entry(interp, "cat", b"y\n");
            interp.write_shared(None, b"z\n", false).expect("buffered");
            pending(interp, "bad", Box::new(OrderWrite(kept, "badfile", true)), b"x\n");
            interp.finish().expect("nonfatal finish");
            assert_eq!(interp.exit_code, 0);
        });
        assert_eq!(*log.borrow(), vec!["badfile:x", "pipe:cat", "stdout:z"]);
        // A standard-output entry opened before the pipe is
        // deferred normally, but not in fatal cleanup.
        let log = Rc::new(RefCell::new(Vec::new()));
        with_interp_ordered(log.clone(), |interp| {
            stdout_entry(interp, "/dev/stdout", b"z\n");
            pipe_entry(interp, "cat", b"y\n");
            interp.finish().expect("normal finish");
        });
        assert_eq!(*log.borrow(), vec!["pipe:cat", "stdout:z"]);
        let log = Rc::new(RefCell::new(Vec::new()));
        with_interp_ordered(log.clone(), |interp| {
            stdout_entry(interp, "/dev/stdout", b"z\n");
            pipe_entry(interp, "cat", b"y\n");
            interp.finish_inner(true);
        });
        assert_eq!(*log.borrow(), vec!["stdout:z", "pipe:cat"]);
        // A fatal entry opened before the pipe, met at
        // finalisation after the pipe is collected, leaves the
        // pipe first: gawk's `y,after` for a bad file opened
        // empty before the pipe and written after it. The same
        // between two pipes: both pipes first.
        let log = Rc::new(RefCell::new(Vec::new()));
        let kept = log.clone();
        with_interp_ordered(log.clone(), |interp| {
            pending(interp, "bad", Box::new(OrderWrite(kept, "badfile", true)), b"x\n");
            pipe_entry(interp, "cat", b"y\n");
            interp.write_shared(None, b"z\n", false).expect("buffered");
            match unboxed(interp.finish()) {
                Err(Jump::Fatal(m)) => assert!(m.starts_with("flush to \"bad\" failed: "), "{m}"),
                other => panic!("finish gave {other:?}"),
            }
        });
        assert_eq!(*log.borrow(), vec!["badfile:x", "pipe:cat", "stdout:z"]);
        let log = Rc::new(RefCell::new(Vec::new()));
        let kept = log.clone();
        with_interp_ordered(log.clone(), |interp| {
            pipe_entry(interp, "cat", b"y1\n");
            pending(interp, "bad", Box::new(OrderWrite(kept, "badfile", true)), b"x\n");
            pipe_entry(interp, "cat2", b"y2\n");
            interp.write_shared(None, b"z\n", false).expect("buffered");
            match unboxed(interp.finish()) {
                Err(Jump::Fatal(m)) => assert!(m.starts_with("flush to \"bad\" failed: "), "{m}"),
                other => panic!("finish gave {other:?}"),
            }
        });
        assert_eq!(*log.borrow(), vec!["badfile:x", "pipe:cat", "pipe:cat2", "stdout:z"]);
        // An entry opened after every pipe flushes before it,
        // fatal or not, exactly once.
        let log = Rc::new(RefCell::new(Vec::new()));
        with_interp_ordered(log.clone(), |interp| {
            pipe_entry(interp, "cat", b"y\n");
            stdout_entry(interp, "/dev/stdout", b"z\n");
            interp.finish().expect("normal finish");
        });
        assert_eq!(*log.borrow(), vec!["stdout:z", "pipe:cat"]);
    }
}
