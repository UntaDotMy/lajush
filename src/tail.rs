//! In-process `tail`: GNU coreutils 9.12's `tail` with nothing started and
//! no fallback, except follow mode.
//!
//! Options: `-c`/`--bytes` and `-n`/`--lines` (`N` or `-N` for the last N,
//! `+N` from the Nth on; size suffixes; counts too large to hold mean
//! everything), `-q`/`--quiet`/`--silent`, `-v`/`--verbose`,
//! `-z`/`--zero-terminated`, and the obsolete `-N[bcl]`/`+N[bcl]` as the
//! only option with at most one file. `-s`, `--pid`, `--retry`,
//! `--max-unchanged-stats` and `--debug` matter only when following: they
//! are checked and then ignored, as GNU does. Follow mode itself (`-f`,
//! `-F`, `--follow`) waits for input forever, so it is an error naming it.
//!
//! A regular file (also as standard input, from where it stands) is read
//! backwards from its end, so the cost follows the output, not the file. A
//! pipe keeps only the reads that could still hold the last part; `+N`
//! streams. Several files get `==> name <==` headers, the name quoted when
//! needed. A closed reader ends `tail` quietly, as the in-process `cat`.

use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::{CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::openfiles::OpenFiles;
use brush_core::ExecutionResult;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

use crate::builtin_io::{BROKEN_PIPE_STATUS, CHUNK, Failure, describe, maybe_quote, os_error_text, quote, regular_file};
use crate::count;
use crate::getopt::{Item, Spec, scan};

/// `tail`'s options. The follow-mode ones are here so they are named in
/// their error, not reported as unknown.
const SPEC: Spec = Spec {
    flags: "fFqvz",
    valued: "cns",
    long: &[
        ("bytes", true),
        ("lines", true),
        ("follow", false),
        ("max-unchanged-stats", true),
        ("pid", true),
        ("quiet", false),
        ("silent", false),
        ("retry", false),
        ("sleep-interval", true),
        ("verbose", false),
        ("zero-terminated", false),
        ("debug", false),
        ("help", false),
        ("version", false),
    ],
};

/// Which part of each input to print, in lines or bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    /// The last N.
    Last(u64),
    /// From the Nth on (1 is the first; 0 means 1 as well).
    From(u64),
}

/// A parsed `tail` command line.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Options {
    pub part: Part,
    /// Lines (true) or bytes.
    pub lines: bool,
    /// `-v` (true) or `-q` (false), the last given; otherwise headers show
    /// for several files.
    pub headers: Option<bool>,
    /// Lines end with NUL instead of a line feed.
    pub zero: bool,
    /// Warnings about options that matter only when following.
    pub warnings: Vec<String>,
    /// The operands; `-` is standard input. Never empty.
    pub files: Vec<String>,
}

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Parsed {
    Run(Options),
    Help,
    Version,
}

/// A command line `tail` cannot run; the text follows `tail: `.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ParseError {
    /// Followed by a pointer to `--help`.
    Usage(String),
    /// Reported alone.
    Plain(String),
}

/// Reads `tail`'s arguments.
pub(crate) fn parse(args: &[&str]) -> Result<Parsed, ParseError> {
    // Follow mode, also as `--follow=HOW` (an optional argument the shared
    // scanner does not take).
    for arg in args.iter().take_while(|a| **a != "--") {
        let name = arg.strip_prefix("--").map(|a| a.split('=').next().unwrap_or_default());
        if let Some(name) = name
            && !name.is_empty()
            && "follow".starts_with(name)
        {
            return Err(follow_error("--follow"));
        }
    }
    let mut o = Options { part: Part::Last(10), lines: true, headers: None, zero: false, warnings: Vec::new(), files: Vec::new() };
    if let Some(obsolete) = obsolete(args) {
        let (part, lines, follow) = obsolete;
        if follow {
            return Err(follow_error("-f"));
        }
        (o.part, o.lines) = (part, lines);
        o.files = args[1..].iter().map(|s| (*s).to_string()).collect();
    } else {
        let mut count: Option<(bool, String)> = None;
        let (mut pid, mut retry) = (false, false);
        for item in scan(args, &SPEC) {
            let item = item.map_err(|message| match invalid_context(&message) {
                Some(c) => ParseError::Plain(format!("option used in invalid context -- {c}")),
                None => ParseError::Usage(message),
            })?;
            match item {
                Item::Operand(file) => o.files.push(file),
                Item::Short('n', Some(v)) | Item::Long("lines", Some(v)) => count = Some((true, v)),
                Item::Short('c', Some(v)) | Item::Long("bytes", Some(v)) => count = Some((false, v)),
                Item::Short('q', _) | Item::Long("quiet" | "silent", _) => o.headers = Some(false),
                Item::Short('v', _) | Item::Long("verbose", _) => o.headers = Some(true),
                Item::Short('z', _) | Item::Long("zero-terminated", _) => o.zero = true,
                Item::Short(c @ ('f' | 'F'), _) => return Err(follow_error(&format!("-{c}"))),
                Item::Long("follow", _) => return Err(follow_error("--follow")),
                Item::Short('s', Some(v)) | Item::Long("sleep-interval", Some(v)) => {
                    if !v.trim().parse::<f64>().is_ok_and(|s| s >= 0.0) {
                        return Err(ParseError::Plain(format!("invalid number of seconds: {}", quote(&v))));
                    }
                }
                Item::Long("pid", Some(v)) => {
                    if v.trim().parse::<u64>().is_err() {
                        return Err(ParseError::Plain(format!("invalid PID: {}", quote(&v))));
                    }
                    pid = true;
                }
                Item::Long("retry", _) => retry = true,
                Item::Long("max-unchanged-stats" | "debug", _) => {}
                Item::Long("help", _) => return Ok(Parsed::Help),
                Item::Long("version", _) => return Ok(Parsed::Version),
                other => unreachable!("{other:?} is in SPEC but not handled"),
            }
        }
        if retry {
            o.warnings.push("--retry ignored; --retry is useful only when following".into());
        }
        if pid {
            o.warnings.push("PID ignored; --pid=PID is useful only when following".into());
        }
        if let Some((lines, text)) = count {
            o.lines = lines;
            o.part = signed_count(&text).ok_or_else(|| {
                ParseError::Plain(format!("invalid number of {}: {}", if lines { "lines" } else { "bytes" }, quote(&text)))
            })?;
        }
    }
    if o.files.is_empty() {
        o.files.push("-".into());
    }
    Ok(Parsed::Run(o))
}

fn follow_error(option: &str) -> ParseError {
    ParseError::Plain(format!("option '{option}' (follow mode) is not supported: it waits for more input forever"))
}

/// The digit in the scanner's "invalid option -- 'D'": GNU `tail` reads a
/// digit option outside the obsolete form as used in an invalid context.
fn invalid_context(message: &str) -> Option<char> {
    let rest = message.strip_prefix("invalid option -- '")?;
    let c = rest.chars().next()?;
    (c.is_ascii_digit() && rest[c.len_utf8()..] == *"'").then_some(c)
}

/// `N`, `-N` (the last N) or `+N` (from the Nth on); leading blanks are
/// allowed, trailing ones are not, as in GNU.
fn signed_count(text: &str) -> Option<Part> {
    let text = text.trim_start();
    match text.as_bytes().first() {
        Some(b'+') => Some(Part::From(count::size(&text[1..])?)),
        Some(b'-') => Some(Part::Last(count::size(&text[1..])?)),
        _ => Some(Part::Last(count::size(text)?)),
    }
}

/// The obsolete form, GNU's rule: `-N[bcl][f]` or `+N[bcl][f]` as the only
/// option, followed by at most one operand that is not an option. Returns
/// the part, whether it counts lines, and whether it asks to follow.
fn obsolete(args: &[&str]) -> Option<(Part, bool, bool)> {
    let ok_operand = |a: &str| !(a.starts_with('-') && a.len() > 1);
    if !(args.len() == 1 || (args.len() == 2 && ok_operand(args[1]))) {
        return None;
    }
    let first = args[0];
    let (from_start, rest) = match first.as_bytes().first() {
        Some(b'+') => (true, &first[1..]),
        // `-c` alone is the option, not the obsolete form; nor is `-`.
        Some(b'-') if !rest_is_option(&first[1..]) => (false, &first[1..]),
        _ => return None,
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let mut tail = &rest[digits..];
    let number = if digits == 0 { 10 } else { rest[..digits].parse::<u64>().unwrap_or(u64::MAX) };
    let (mut value, mut lines) = (number, true);
    match tail.as_bytes().first() {
        Some(b'b') => (value, lines, tail) = (number.saturating_mul(512), false, &tail[1..]),
        Some(b'c') => (lines, tail) = (false, &tail[1..]),
        Some(b'l') => tail = &tail[1..],
        _ => {}
    }
    let follow = tail.starts_with('f');
    if follow {
        tail = &tail[1..];
    }
    if !tail.is_empty() {
        return None;
    }
    Some((if from_start { Part::From(value) } else { Part::Last(value) }, lines, follow))
}

/// Whether the text after a `-` is no obsolete count: empty, or `c` alone.
fn rest_is_option(rest: &str) -> bool {
    rest.is_empty() || rest == "c"
}

/// One read, retried when interrupted.
fn read_some(from: &mut impl Read, buf: &mut [u8]) -> Result<usize, Failure> {
    loop {
        match from.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            r => return r.map_err(Failure::Read),
        }
    }
}

/// Where the last `n` lines of `data` start (lines end with `sep`; a final
/// line without one counts); `None` if `data` holds fewer.
fn last_lines_start(data: &[u8], n: u64, sep: u8) -> Option<usize> {
    let body = match data.last() {
        Some(&b) if b == sep => &data[..data.len() - 1],
        _ => data,
    };
    let mut need = n;
    for at in memchr::memrchr_iter(sep, body) {
        need -= 1;
        if need == 0 {
            return Some(at + 1);
        }
    }
    None
}

/// Copies `from` to `to` in large reads, at most `limit` bytes.
fn copy(from: &mut impl Read, to: &mut impl Write, mut limit: u64) -> Result<(), Failure> {
    let mut buf = vec![0u8; CHUNK];
    while limit > 0 {
        let want = buf.len().min(usize::try_from(limit).unwrap_or(usize::MAX));
        let got = read_some(from, &mut buf[..want])?;
        if got == 0 {
            return Ok(());
        }
        to.write_all(&buf[..got]).map_err(Failure::Write)?;
        limit -= got as u64;
    }
    Ok(())
}

/// Prints the selected part of a regular file, from `start` (where it
/// stands) to its present end: the last part found by reading backwards.
fn file_part(file: &mut File, start: u64, o: &Options, sep: u8, to: &mut impl Write) -> Result<(), Failure> {
    let end = file.seek(SeekFrom::End(0)).map_err(Failure::Read)?;
    if end <= start {
        return Ok(());
    }
    let from = match (o.part, o.lines) {
        (Part::Last(0), _) => return Ok(()),
        (Part::Last(n), false) => end.saturating_sub(n).max(start),
        (Part::Last(n), true) => last_lines_in_file(file, start, end, n, sep)?,
        (Part::From(n), false) => start.saturating_add(n.saturating_sub(1)).min(end),
        (Part::From(n), true) => {
            file.seek(SeekFrom::Start(start)).map_err(Failure::Read)?;
            // Only what the file held when tail began (GNU 9.12).
            return skip_lines_then_copy(&mut file.take(end - start), to, n, sep);
        }
    };
    file.seek(SeekFrom::Start(from)).map_err(Failure::Read)?;
    copy(file, to, end - from)
}

/// Where the last `n` lines of `file[start..end]` start, reading backwards
/// one chunk at a time.
fn last_lines_in_file(file: &mut File, start: u64, end: u64, n: u64, sep: u8) -> Result<u64, Failure> {
    let mut buf = vec![0u8; CHUNK];
    let mut need = n;
    let mut pos = end;
    let mut first = true;
    while pos > start {
        let len = usize::try_from((pos - start).min(CHUNK as u64)).unwrap_or(CHUNK);
        let at = pos - len as u64;
        file.seek(SeekFrom::Start(at)).map_err(Failure::Read)?;
        file.read_exact(&mut buf[..len]).map_err(Failure::Read)?;
        let mut body = &buf[..len];
        if first {
            first = false;
            // A separator ending the file ends the last line; it starts none.
            if body.last() == Some(&sep) {
                body = &body[..len - 1];
            }
        }
        for i in memchr::memrchr_iter(sep, body) {
            need -= 1;
            if need == 0 {
                return Ok(at + i as u64 + 1);
            }
        }
        pos = at;
    }
    Ok(start)
}

/// `+N` lines: skips the first `n - 1` lines, then copies the rest as it
/// comes.
fn skip_lines_then_copy(from: &mut impl Read, to: &mut impl Write, n: u64, sep: u8) -> Result<(), Failure> {
    let mut skip = n.saturating_sub(1);
    let mut buf = vec![0u8; CHUNK];
    loop {
        let got = read_some(from, &mut buf)?;
        if got == 0 {
            return Ok(());
        }
        let mut begin = 0;
        if skip > 0 {
            begin = got;
            for at in memchr::memchr_iter(sep, &buf[..got]) {
                skip -= 1;
                if skip == 0 {
                    begin = at + 1;
                    break;
                }
            }
        }
        if begin < got {
            to.write_all(&buf[begin..got]).map_err(Failure::Write)?;
        }
    }
}

/// Prints the selected part of a stream (a pipe or terminal).
fn stream_part(from: &mut impl Read, o: &Options, sep: u8, to: &mut impl Write) -> Result<(), Failure> {
    match (o.part, o.lines) {
        (Part::Last(0), _) => Ok(()),
        (Part::From(n), true) => skip_lines_then_copy(from, to, n, sep),
        (Part::From(n), false) => {
            let mut skip = n.saturating_sub(1);
            let mut buf = vec![0u8; CHUNK];
            loop {
                let got = read_some(from, &mut buf)?;
                if got == 0 {
                    return Ok(());
                }
                let dropped = usize::try_from(skip).unwrap_or(usize::MAX).min(got);
                skip -= dropped as u64;
                if dropped < got {
                    to.write_all(&buf[dropped..got]).map_err(Failure::Write)?;
                }
            }
        }
        (Part::Last(n), lines) => {
            // Reads kept, each with its separator count; the front one goes
            // once the rest certainly holds the last part.
            let mut kept: VecDeque<(Vec<u8>, u64)> = VecDeque::new();
            let (mut seps, mut bytes) = (0u64, 0u64);
            let mut buf = vec![0u8; CHUNK];
            loop {
                let got = read_some(from, &mut buf)?;
                if got == 0 {
                    break;
                }
                let count = if lines { memchr::memchr_iter(sep, &buf[..got]).count() as u64 } else { 0 };
                kept.push_back((buf[..got].to_vec(), count));
                (seps, bytes) = (seps + count, bytes + got as u64);
                while let Some((front, front_seps)) = kept.front() {
                    let enough = if lines { seps - front_seps > n } else { bytes - front.len() as u64 >= n };
                    if !enough {
                        break;
                    }
                    (seps, bytes) = (seps - front_seps, bytes - front.len() as u64);
                    kept.pop_front();
                }
            }
            let data: Vec<u8> = kept.into_iter().flat_map(|(chunk, _)| chunk).collect();
            let from = if lines {
                last_lines_start(&data, n, sep).unwrap_or(0)
            } else {
                data.len().saturating_sub(usize::try_from(n).unwrap_or(usize::MAX))
            };
            to.write_all(&data[from..]).map_err(Failure::Write)
        }
    }
}

/// The `tail` builtin.
pub struct Tail {
    args: Vec<CommandArg>,
}

impl ParseArgs for Tail {
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - output the last part of files\n"),
            _ => String::new(),
        })
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

const USAGE: &str = "Usage: tail [OPTION]... [FILE]...
Print the last 10 lines of each FILE to standard output.
With more than one FILE, precede each with a header giving the file name.
With no FILE, or when FILE is -, read standard input.

  -c, --bytes=[+]NUM       output the last NUM bytes; or use -c +NUM to
                             output starting with byte NUM of each file
  -n, --lines=[+]NUM       output the last NUM lines, instead of the last 10;
                             or use -n +NUM to skip NUM-1 lines at the start
  -q, --quiet, --silent    never output headers giving file names
  -v, --verbose            always output headers giving file names
  -z, --zero-terminated    line delimiter is NUL, not newline
      --help               display this help and exit
      --version            output version information and exit

Follow mode (-f, -F, --follow) is not supported: it waits for input forever.
-s, --pid, --retry, --max-unchanged-stats and --debug are accepted and,
without follow mode, ignored.

NUM may have a multiplier suffix: b 512, kB 1000, K 1024, MB 1000*1000,
M 1024*1024, GB, G, T, P, E, Z, Y, R, Q; binary prefixes like KiB=K also work.
";

impl<SE: ShellExtensions> Builtin<SE> for Tail {
    type Error = brush_core::Error;

    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let args: Vec<String> = self.args.iter().map(ToString::to_string).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let status = match parse(&args) {
            Ok(Parsed::Run(o)) => run(&context, &o),
            Ok(Parsed::Help) => print(&context, USAGE),
            Ok(Parsed::Version) => print(&context, &format!("tail (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Err(ParseError::Usage(message)) => {
                let _ = writeln!(context.stderr(), "tail: {message}\nTry 'tail --help' for more information.");
                1
            }
            Err(ParseError::Plain(message)) => {
                let _ = writeln!(context.stderr(), "tail: {message}");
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

/// Prints every operand; returns the status.
fn run<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, o: &Options) -> u8 {
    for warning in &o.warnings {
        let _ = writeln!(context.stderr(), "tail: warning: {warning}");
    }
    let headers = o.headers.unwrap_or(o.files.len() > 1);
    let sep = if o.zero { 0 } else { b'\n' };
    let mut out = context.stdout();
    let mut status = 0;
    let mut first = true;
    for name in &o.files {
        let shown = if name == "-" { "standard input" } else { name.as_str() };
        let mut header = |out: &mut dyn Write| -> io::Result<()> {
            if headers {
                if !first {
                    out.write_all(b"\n")?;
                }
                writeln!(out, "==> {} <==", maybe_quote(shown))?;
            }
            first = false;
            Ok(())
        };
        let result = if name == "-" {
            if let Err(e) = header(&mut out) {
                return write_failed(context, &e);
            }
            match regular_file(context.try_fd(OpenFiles::STDIN_FD)) {
                Some(mut file) => match file.stream_position() {
                    Ok(start) => file_part(&mut file, start, o, sep, &mut out),
                    Err(_) => stream_part(&mut file, o, sep, &mut out),
                },
                None => stream_part(&mut context.stdin(), o, sep, &mut out),
            }
        } else {
            let path = context.shell.absolute_path(name);
            match std::fs::metadata(&path) {
                Ok(m) if m.is_dir() => {
                    if let Err(e) = header(&mut out) {
                        return write_failed(context, &e);
                    }
                    let _ = writeln!(context.stderr(), "tail: error reading {}: Is a directory", quote(name));
                    status = 1;
                    continue;
                }
                Ok(m) => match File::open(&path) {
                    Ok(mut file) => {
                        if let Err(e) = header(&mut out) {
                            return write_failed(context, &e);
                        }
                        if m.is_file() { file_part(&mut file, 0, o, sep, &mut out) } else { stream_part(&mut file, o, sep, &mut out) }
                    }
                    Err(e) => {
                        let _ = writeln!(context.stderr(), "tail: cannot open {} for reading: {}", quote(name), os_error_text(&e));
                        status = 1;
                        continue;
                    }
                },
                Err(e) => {
                    let _ = writeln!(context.stderr(), "tail: cannot open {} for reading: {}", quote(name), os_error_text(&e));
                    status = 1;
                    continue;
                }
            }
        };
        match result {
            Ok(()) => {}
            Err(Failure::Write(e)) => return write_failed(context, &e),
            Err(Failure::Read(e)) => {
                let _ = writeln!(context.stderr(), "tail: error reading {}: {}", quote(shown), os_error_text(&e));
                status = 1;
            }
        }
    }
    match out.flush() {
        Ok(()) => status,
        Err(e) => write_failed(context, &e),
    }
}

/// The status for a failed write: quiet when the reader went away (as the
/// in-process `cat` ends), otherwise reported.
fn write_failed<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, e: &io::Error) -> u8 {
    if e.kind() == io::ErrorKind::BrokenPipe {
        return BROKEN_PIPE_STATUS;
    }
    let _ = writeln!(context.stderr(), "tail: error writing 'standard output': {}", describe(e));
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

    #[test]
    fn counts_and_forms() {
        assert_eq!(options(&[]).part, Part::Last(10));
        assert_eq!(options(&["-5", "f"]).part, Part::Last(5));
        assert_eq!(options(&["+5", "f"]).part, Part::From(5));
        let o = options(&["-5c", "f"]);
        assert_eq!((o.part, o.lines), (Part::Last(5), false));
        let o = options(&["-2b"]);
        assert_eq!((o.part, o.lines), (Part::Last(1024), false));
        assert_eq!(options(&["-l"]).part, Part::Last(10));
        assert_eq!(options(&["-n", "+0"]).part, Part::From(0));
        assert_eq!(options(&["-n", "-3"]).part, Part::Last(3));
        assert_eq!(options(&["-n", " 3"]).part, Part::Last(3));
        assert_eq!(options(&["-n", "1K"]).part, Part::Last(1024));
        assert_eq!(options(&["-n", "99999999999999999999999"]).part, Part::Last(u64::MAX));
        assert!(!options(&["-c", "+2", "f"]).lines);
        assert_eq!(options(&["-vq", "f", "g"]).headers, Some(false));
        // `+5` with a second operand starting with `-` is a file, not a count.
        assert_eq!(options(&["+5", "-"]).files, ["-"]);
        assert_eq!(options(&["-n", "1", "--", "-x"]).files, ["-x"]);
    }

    #[test]
    fn errors() {
        let plain = |args: &[&str]| match parse(args) {
            Err(ParseError::Plain(m)) => m,
            other => panic!("{args:?}: {other:?}"),
        };
        assert_eq!(plain(&["-2", "f", "g"]), "option used in invalid context -- 2");
        assert_eq!(plain(&["-n", "5 "]), "invalid number of lines: '5 '");
        assert_eq!(plain(&["-c", "x"]), "invalid number of bytes: 'x'");
        assert!(plain(&["-f"]).contains("'-f' (follow mode)"));
        assert!(plain(&["-5f", "x"]).contains("'-f' (follow mode)"));
        assert!(plain(&["--fol=name", "x"]).contains("'--follow' (follow mode)"));
        assert_eq!(parse(&["--foo"]), Err(ParseError::Usage("unrecognized option '--foo'".into())));
    }

    fn stream(args: &[&str], input: &[u8]) -> Vec<u8> {
        let o = options(args);
        let mut out = Vec::new();
        stream_part(&mut &input[..], &o, if o.zero { 0 } else { b'\n' }, &mut out).ok().unwrap();
        out
    }

    /// Lines across many reads; a last line without its separator.
    #[test]
    fn streams() {
        let mut text = Vec::new();
        for i in 0..100_000 {
            text.extend_from_slice(format!("line {i}\n").as_bytes());
        }
        assert_eq!(stream(&["-n", "2"], &text), b"line 99998\nline 99999\n");
        assert_eq!(stream(&["-n", "+100000"], &text), b"line 99999\n");
        assert_eq!(stream(&["-c", "6"], &text), b"99999\n");
        assert_eq!(stream(&["-c", "+3"], b"abcd"), b"cd");
        assert_eq!(stream(&["-n", "2"], b"a\nb\nc"), b"b\nc");
        assert_eq!(stream(&["-n", "5"], b"a\nb\n"), b"a\nb\n");
        assert_eq!(stream(&["-n", "1"], b""), b"");
        assert_eq!(stream(&["-n", "1"], b"\n\n"), b"\n");
    }
}
