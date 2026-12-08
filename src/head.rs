//! In-process `head`: every form runs here; nothing starts a process.
//!
//! Options follow GNU `head`: `-c`/`--bytes` and `-n`/`--lines` with an
//! optional sign (`-` for all but the last) and size suffix (`b`, `K`, `KB`,
//! `KiB`, ... up to `Q`); `-q`/`--quiet`/`--silent`, `-v`/`--verbose`,
//! `-z`/`--zero-terminated`; the obsolete `-NUM[bkm][cqvz]` as the first
//! argument; options anywhere before `--`, the last count winning; long
//! options by any unambiguous prefix. Several files get `==> name <==`
//! headers. Standard input that is a regular file is left positioned just
//! after what was printed, as GNU leaves it, so `{ head -1; head -1; } < f`
//! prints two lines. A usage error is reported before anything is written.

use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::{CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::openfiles::OpenFiles;
use brush_core::ExecutionResult;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

use crate::builtin_io::{CHUNK, Failure, describe, os_error_text, quote, regular_file};

/// What to print of each input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    FirstLines(u64),
    AllButLastLines(u64),
    FirstBytes(u64),
    AllButLastBytes(u64),
}

/// A parsed `head` command line.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Options {
    pub mode: Mode,
    pub quiet: bool,
    pub verbose: bool,
    /// Lines end with NUL instead of a line feed.
    pub zero: bool,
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

/// Long options, for prefix matching: name and whether it takes a value.
const LONG: &[(&str, bool)] = &[
    ("bytes", true),
    ("lines", true),
    ("quiet", false),
    ("silent", false),
    ("verbose", false),
    ("zero-terminated", false),
    ("presume-input-pipe", false),
    ("help", false),
    ("version", false),
];

/// A command line `head` cannot run; the text is the message after `head: `.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ParseError {
    /// The options themselves are wrong: followed by a pointer to `--help`.
    Usage(String),
    /// A count is not a number: reported alone, as GNU `head` does.
    Count(String),
}

fn usage<T>(message: String) -> Result<T, ParseError> {
    Err(ParseError::Usage(message))
}

/// Reads `head`'s arguments.
pub(crate) fn parse(args: &[&str]) -> Result<Parsed, ParseError> {
    let mut quiet = false;
    let mut verbose = false;
    let mut zero = false;
    // The last count option: 'n' or 'c', and its text.
    let mut count: Option<(char, String)> = None;
    let mut files = Vec::new();
    let mut rest = args;

    if let Some(first) = args.first()
        && let Some(obsolete) = obsolete(first)
    {
        let Some(o) = obsolete else { return usage(format!("bad argument format: {}", quote(first))) };
        quiet = o.quiet;
        verbose = o.verbose;
        zero = o.zero;
        count = Some(o.count);
        rest = &args[1..];
    }

    let mut i = 0;
    let mut options_ended = false;
    while i < rest.len() {
        let arg = rest[i];
        i += 1;
        if options_ended || arg == "-" || !arg.starts_with('-') {
            files.push(arg.to_string());
        } else if arg == "--" {
            options_ended = true;
        } else if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            let matches: Vec<_> = LONG.iter().filter(|(l, _)| l.starts_with(name)).collect();
            let exact = LONG.iter().find(|(l, _)| *l == name);
            let &(full, takes_value) = match (exact, matches.as_slice()) {
                (Some(exact), _) => exact,
                (None, [one]) => *one,
                (None, []) => return usage(format!("unrecognized option '--{name}'")),
                (None, _) => return usage(format!("option '--{name}' is ambiguous")),
            };
            if takes_value {
                let value = match inline {
                    Some(v) => v.to_string(),
                    None => {
                        let Some(v) = rest.get(i) else { return usage(format!("option '--{full}' requires an argument")) };
                        i += 1;
                        v.to_string()
                    }
                };
                count = Some((if full == "bytes" { 'c' } else { 'n' }, value));
            } else {
                if inline.is_some() {
                    return usage(format!("option '--{full}' doesn't allow an argument"));
                }
                match full {
                    "quiet" | "silent" => (quiet, verbose) = (true, false),
                    "verbose" => (quiet, verbose) = (false, true),
                    "zero-terminated" => zero = true,
                    "help" => return Ok(Parsed::Help),
                    "version" => return Ok(Parsed::Version),
                    _ => {} // presume-input-pipe: changes only how input is read.
                }
            }
        } else {
            let cluster = &arg[1..];
            for (at, c) in cluster.char_indices() {
                match c {
                    'q' => (quiet, verbose) = (true, false),
                    'v' => (quiet, verbose) = (false, true),
                    'z' => zero = true,
                    'n' | 'c' => {
                        let attached = &cluster[at + 1..];
                        let value = if attached.is_empty() {
                            let Some(v) = rest.get(i) else { return usage(format!("option requires an argument -- '{c}'")) };
                            i += 1;
                            v.to_string()
                        } else {
                            attached.to_string()
                        };
                        count = Some((c, value));
                        break;
                    }
                    _ => return usage(format!("invalid option -- '{c}'")),
                }
            }
        }
    }

    let mode = match count {
        None => Mode::FirstLines(10),
        Some((kind, text)) => {
            let what = if kind == 'c' { "bytes" } else { "lines" };
            let (value, all_but_last) =
                signed_count(&text).ok_or_else(|| ParseError::Count(format!("invalid number of {what}: {}", quote(text.trim()))))?;
            match (kind, all_but_last) {
                ('c', false) => Mode::FirstBytes(value),
                ('c', true) => Mode::AllButLastBytes(value),
                (_, false) => Mode::FirstLines(value),
                (_, true) => Mode::AllButLastLines(value),
            }
        }
    };
    if files.is_empty() {
        files.push("-".into());
    }
    Ok(Parsed::Run(Options { mode, quiet, verbose, zero, files }))
}

/// The settings carried by an obsolete `-NUM[bkm][cqvz]` argument.
struct Obsolete {
    count: (char, String),
    quiet: bool,
    verbose: bool,
    zero: bool,
}

/// `None` if `arg` is not an obsolete count (no digits after the dash);
/// `Some(None)` if it starts like one but has a letter that is not allowed.
fn obsolete(arg: &str) -> Option<Option<Obsolete>> {
    let body = arg.strip_prefix('-')?;
    let digits = body.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let num = body[..digits].parse::<u64>().unwrap_or(u64::MAX);
    let mut o = Obsolete { count: ('n', num.to_string()), quiet: false, verbose: false, zero: false };
    let mut multiplier = None;
    for c in body[digits..].chars() {
        match c {
            'q' => (o.quiet, o.verbose) = (true, false),
            'v' => (o.quiet, o.verbose) = (false, true),
            'z' => o.zero = true,
            'c' => multiplier = Some(1),
            'b' => multiplier = Some(512),
            'k' => multiplier = Some(1024),
            'm' => multiplier = Some(1024 * 1024),
            _ => return Some(None),
        }
    }
    if let Some(m) = multiplier {
        o.count = ('c', num.saturating_mul(m).to_string());
    }
    Some(Some(o))
}

/// A count with an optional sign and size suffix; `true` when the sign is
/// `-` (all but the last). Values too large become `u64::MAX`.
fn signed_count(text: &str) -> Option<(u64, bool)> {
    let text = text.trim();
    let (all_but_last, size) = match text.as_bytes().first() {
        Some(b'+') => (false, &text[1..]),
        Some(b'-') => (true, &text[1..]),
        _ => (false, text),
    };
    if size.is_empty() {
        return None;
    }
    let trimmed = size.trim_start_matches('0');
    if trimmed.is_empty() {
        return Some((0, all_but_last));
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    let factor = suffix_factor(&trimmed[digits..])?;
    if digits == 0 && trimmed.len() < size.len() {
        // Leading zeros then only a suffix ("0K"): zero.
        return Some((0, all_but_last));
    }
    let number: u128 = if digits == 0 { 1 } else { trimmed[..digits].parse().unwrap_or(u128::MAX) };
    let value = number.checked_mul(factor).map_or(u64::MAX, |v| u64::try_from(v).unwrap_or(u64::MAX));
    Some((value, all_but_last))
}

/// The multiplier a size suffix stands for; `None` if it is not one.
fn suffix_factor(suffix: &str) -> Option<u128> {
    if suffix.is_empty() {
        return Some(1);
    }
    if suffix == "b" {
        return Some(512);
    }
    let mut chars = suffix.chars();
    let unit = chars.next()?;
    let power = match unit {
        'k' | 'K' => 1,
        'm' | 'M' => 2,
        'G' => 3,
        'T' => 4,
        'P' => 5,
        'E' => 6,
        'Z' => 7,
        'Y' => 8,
        'R' => 9,
        'Q' => 10,
        _ => return None,
    };
    let base: u128 = match chars.as_str() {
        "" | "iB" => 1024,
        "B" | "D" => 1000,
        _ => return None,
    };
    Some(base.pow(power))
}

/// Prints the part of `from` that `mode` selects to `to`, lines ending in
/// `sep`; returns how many bytes of `from` that part spans, so a seekable
/// input can be left just after it.
pub(crate) fn copy_part(from: &mut impl Read, to: &mut impl Write, mode: Mode, sep: u8) -> Result<u64, Failure> {
    match mode {
        Mode::FirstLines(n) => copy_first(from, to, n, Some(sep)),
        Mode::FirstBytes(n) => copy_first(from, to, n, None),
        Mode::AllButLastLines(n) => copy_all_but_last(from, to, n, Some(sep)),
        Mode::AllButLastBytes(n) => copy_all_but_last(from, to, n, None),
    }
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

/// The first `n` lines (with `sep`) or bytes; reads no further than needed.
fn copy_first(from: &mut impl Read, to: &mut impl Write, n: u64, sep: Option<u8>) -> Result<u64, Failure> {
    let mut left = n;
    let mut used = 0;
    if left == 0 {
        return Ok(0);
    }
    let mut buf = vec![0u8; CHUNK];
    loop {
        let want = match sep {
            Some(_) => buf.len(),
            None => buf.len().min(usize::try_from(left).unwrap_or(usize::MAX)),
        };
        let got = read_some(from, &mut buf[..want])?;
        if got == 0 {
            return Ok(used);
        }
        let mut end = got;
        match sep {
            Some(sep) => {
                for at in memchr::memchr_iter(sep, &buf[..got]) {
                    left -= 1;
                    if left == 0 {
                        end = at + 1;
                        break;
                    }
                }
            }
            None => left -= got as u64,
        }
        to.write_all(&buf[..end]).map_err(Failure::Write)?;
        used += end as u64;
        if left == 0 {
            return Ok(used);
        }
    }
}

/// All but the last `n` lines (with `sep`) or bytes: holds back only what
/// could still be among the last `n`.
fn copy_all_but_last(from: &mut impl Read, to: &mut impl Write, n: u64, sep: Option<u8>) -> Result<u64, Failure> {
    let mut held: Vec<u8> = Vec::new();
    let mut held_seps: u64 = 0;
    let mut used = 0;
    let mut buf = vec![0u8; CHUNK];
    loop {
        let got = read_some(from, &mut buf)?;
        let at_end = got == 0;
        held.extend_from_slice(&buf[..got]);
        // How much of `held` is certainly not among the last `n`.
        let free = match sep {
            None => {
                let keep = usize::try_from(n).unwrap_or(usize::MAX);
                held.len().saturating_sub(keep)
            }
            Some(sep) => {
                held_seps += memchr::memchr_iter(sep, &buf[..got]).count() as u64;
                // A final line without `sep` is a line too, once the input ends.
                let lines = held_seps + u64::from(at_end && held.last().is_some_and(|&b| b != sep));
                match lines.checked_sub(n) {
                    Some(free_lines) if free_lines > 0 => {
                        let at = memchr::memchr_iter(sep, &held).nth((free_lines - 1) as usize).unwrap_or(held.len() - 1);
                        held_seps -= free_lines.min(held_seps);
                        at + 1
                    }
                    _ => 0,
                }
            }
        };
        if free > 0 {
            to.write_all(&held[..free]).map_err(Failure::Write)?;
            used += free as u64;
            held.drain(..free);
        }
        if at_end {
            return Ok(used);
        }
    }
}

/// The `head` builtin.
pub struct Head {
    args: Vec<CommandArg>,
}

impl ParseArgs for Head {
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - output the first part of files\n"),
            _ => String::new(),
        })
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

const USAGE: &str = "Usage: head [OPTION]... [FILE]...
Print the first 10 lines of each FILE to standard output.
With more than one FILE, precede each with a header giving the file name.
With no FILE, or when FILE is -, read standard input.

  -c, --bytes=[-]NUM       print the first NUM bytes of each file;
                             with the leading '-', print all but the last
                             NUM bytes of each file
  -n, --lines=[-]NUM       print the first NUM lines instead of the first 10;
                             with the leading '-', print all but the last
                             NUM lines of each file
  -q, --quiet, --silent    never print headers giving file names
  -v, --verbose            always print headers giving file names
  -z, --zero-terminated    line delimiter is NUL, not newline
      --help               display this help and exit
      --version            output version information and exit

NUM may have a multiplier suffix: b 512, kB 1000, K 1024, MB 1000*1000,
M 1024*1024, GB, G, T, P, E, Z, Y, R, Q; binary prefixes like KiB=K also work.
";

impl<SE: ShellExtensions> Builtin<SE> for Head {
    type Error = brush_core::Error;

    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let args: Vec<String> = self.args.iter().map(ToString::to_string).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let options = match parse(&args) {
            Ok(Parsed::Run(options)) => options,
            Ok(Parsed::Help) => return Ok(print(&context, USAGE)),
            Ok(Parsed::Version) => return Ok(print(&context, &format!("head (lajush) {}\n", env!("CARGO_PKG_VERSION")))),
            Err(ParseError::Usage(message)) => {
                let _ = writeln!(context.stderr(), "head: {message}\nTry 'head --help' for more information.");
                return Ok(ExecutionResult::new(1));
            }
            Err(ParseError::Count(message)) => {
                let _ = writeln!(context.stderr(), "head: {message}");
                return Ok(ExecutionResult::new(1));
            }
        };
        Ok(ExecutionResult::new(run(&context, &options)))
    }
}

/// Writes `text` to standard output; status 0, or 1 if that fails.
fn print<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, text: &str) -> ExecutionResult {
    let mut out = context.stdout();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => ExecutionResult::new(0),
        Err(e) => write_failed(context, &e),
    }
}

/// Prints every operand; returns the status.
fn run<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, options: &Options) -> u8 {
    let headers = options.verbose || (options.files.len() > 1 && !options.quiet);
    let sep = if options.zero { 0 } else { b'\n' };
    let zero_output = matches!(options.mode, Mode::FirstLines(0) | Mode::FirstBytes(0));
    let mut out = context.stdout();
    let mut status = 0;
    let mut first = true;
    for name in &options.files {
        let shown = if name == "-" { "standard input" } else { name.as_str() };
        let header = |out: &mut dyn Write, first: &mut bool| -> io::Result<()> {
            if headers {
                if !*first {
                    out.write_all(b"\n")?;
                }
                writeln!(out, "==> {shown} <==")?;
            }
            *first = false;
            Ok(())
        };
        let result = if name == "-" {
            if let Err(e) = header(&mut out, &mut first) {
                return write_failed(context, &e).exit_code.into();
            }
            match regular_file(context.try_fd(OpenFiles::STDIN_FD)) {
                // Leave a regular file just after what was printed.
                Some(mut file) => match file.stream_position() {
                    Ok(start) => copy_part(&mut file, &mut out, options.mode, sep).and_then(|used| {
                        file.seek(SeekFrom::Start(start + used)).map(drop).map_err(Failure::Read)
                    }),
                    Err(_) => copy_part(&mut file, &mut out, options.mode, sep).map(drop),
                },
                None => copy_part(&mut context.stdin(), &mut out, options.mode, sep).map(drop),
            }
        } else {
            let path = context.shell.absolute_path(name);
            let opened = File::open(&path).and_then(|f| f.metadata().map(|m| (f, m.is_dir())));
            match opened {
                Ok((_, true)) | Err(_) if std::fs::metadata(&path).is_ok_and(|m| m.is_dir()) => {
                    if let Err(e) = header(&mut out, &mut first) {
                        return write_failed(context, &e).exit_code.into();
                    }
                    if !zero_output {
                        let _ = writeln!(context.stderr(), "head: error reading {}: Is a directory", quote(name));
                        status = 1;
                    }
                    continue;
                }
                Err(e) => {
                    let _ = writeln!(context.stderr(), "head: cannot open {} for reading: {}", quote(name), os_error_text(&e));
                    status = 1;
                    continue;
                }
                Ok((mut file, _)) => {
                    if let Err(e) = header(&mut out, &mut first) {
                        return write_failed(context, &e).exit_code.into();
                    }
                    copy_part(&mut file, &mut out, options.mode, sep).map(drop)
                }
            }
        };
        match result {
            Ok(()) => {}
            Err(Failure::Write(e)) => return write_failed(context, &e).exit_code.into(),
            Err(Failure::Read(e)) => {
                let _ = writeln!(context.stderr(), "head: error reading {}: {}", quote(shown), os_error_text(&e));
                status = 1;
            }
        }
    }
    match out.flush() {
        Ok(()) => status,
        Err(e) => write_failed(context, &e).exit_code.into(),
    }
}

/// A failed write, reported as GNU `head` reports it, whatever the cause:
/// the reader going away is an error for `head`, unlike for `cat`.
fn write_failed<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, e: &io::Error) -> ExecutionResult {
    let _ = writeln!(context.stderr(), "head: error writing 'standard output': {}", describe(e));
    ExecutionResult::new(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_options(args: &[&str]) -> Options {
        match parse(args) {
            Ok(Parsed::Run(o)) => o,
            other => panic!("{args:?}: {other:?}"),
        }
    }

    fn mode(args: &[&str]) -> Mode {
        run_options(args).mode
    }

    #[test]
    fn counts_and_their_forms() {
        use Mode::*;
        for (args, want) in [
            (&[][..], FirstLines(10)),
            (&["-5"], FirstLines(5)),
            (&["-05"], FirstLines(5)),
            (&["-0"], FirstLines(0)),
            (&["-n", "3"], FirstLines(3)),
            (&["-n3"], FirstLines(3)),
            (&["-n", "+3"], FirstLines(3)),
            (&["-n", "-3"], AllButLastLines(3)),
            (&["-n-3"], AllButLastLines(3)),
            (&["-c", "7"], FirstBytes(7)),
            (&["-c7"], FirstBytes(7)),
            (&["-c", "-7"], AllButLastBytes(7)),
            (&["--lines=4"], FirstLines(4)),
            (&["--lines", "4"], FirstLines(4)),
            (&["--lin=4"], FirstLines(4)),
            (&["--bytes=2K"], FirstBytes(2048)),
            (&["-c", "1K"], FirstBytes(1024)),
            (&["-c", "1k"], FirstBytes(1024)),
            (&["-c", "1KiB"], FirstBytes(1024)),
            (&["-c", "1kB"], FirstBytes(1000)),
            (&["-c", "1KD"], FirstBytes(1000)),
            (&["-c", "2b"], FirstBytes(1024)),
            (&["-c", "1M"], FirstBytes(1 << 20)),
            (&["-c", "1MB"], FirstBytes(1_000_000)),
            (&["-c", "1G"], FirstBytes(1 << 30)),
            (&["-n", "K"], FirstLines(1024)),
            (&["-n", "0K"], FirstLines(0)),
            (&["-c", "3Q"], FirstBytes(u64::MAX)),
            (&["-n", "99999999999999999999999"], FirstLines(u64::MAX)),
            (&["-n", " 3 "], FirstLines(3)),
            (&["-5c"], FirstBytes(5)),
            (&["-2b"], FirstBytes(1024)),
            (&["-1k"], FirstBytes(1024)),
            (&["-1m"], FirstBytes(1 << 20)),
            (&["-99999999999999999999999"], FirstLines(u64::MAX)),
            (&["-5", "-n", "2"], FirstLines(2)),
            (&["-n", "2", "-c", "3"], FirstBytes(3)),
            (&["-c", "3", "-n", "2"], FirstLines(2)),
            (&["f", "-n", "1"], FirstLines(1)),
            (&["-qn", "4"], FirstLines(4)),
            (&["-qn4"], FirstLines(4)),
        ] {
            assert_eq!(mode(args), want, "{args:?}");
        }
    }

    #[test]
    fn flags_and_operands() {
        let o = run_options(&["-q", "a", "-v", "b"]);
        assert_eq!((o.quiet, o.verbose, o.files.clone()), (false, true, vec!["a".to_string(), "b".into()]));
        let o = run_options(&["-vq", "--", "-n", "-"]);
        assert_eq!((o.quiet, o.verbose, o.files.clone()), (true, false, vec!["-n".to_string(), "-".into()]));
        assert!(run_options(&["-z"]).zero);
        assert!(run_options(&["--zero"]).zero);
        assert!(run_options(&["-5z"]).zero);
        assert!(run_options(&["--silent"]).quiet);
        assert!(run_options(&["-5q", "a", "b"]).quiet);
        assert_eq!(run_options(&[]).files, vec!["-".to_string()]);
        assert_eq!(run_options(&["-"]).files, vec!["-".to_string()]);
        assert_eq!(run_options(&["--presume-input-pipe", "f"]).files, vec!["f".to_string()]);
        assert_eq!(parse(&["--help"]), Ok(Parsed::Help));
        assert_eq!(parse(&["--vers"]), Ok(Parsed::Version));
    }

    #[test]
    fn usage_errors_name_the_problem() {
        for (args, want) in [
            (&["-n"][..], "option requires an argument -- 'n'"),
            (&["-c"], "option requires an argument -- 'c'"),
            (&["--lines"], "option '--lines' requires an argument"),
            (&["-n", "x"], "invalid number of lines: 'x'"),
            (&["-c", "x"], "invalid number of bytes: 'x'"),
            (&["-n", ""], "invalid number of lines: ''"),
            (&["-n", "-"], "invalid number of lines: '-'"),
            (&["-n", "3g"], "invalid number of lines: '3g'"),
            (&["-n", "3KX"], "invalid number of lines: '3KX'"),
            (&["-n", "0x10"], "invalid number of lines: '0x10'"),
            (&["-x"], "invalid option -- 'x'"),
            (&["f", "-5"], "invalid option -- '5'"),
            (&["-qx"], "invalid option -- 'x'"),
            (&["--foo"], "unrecognized option '--foo'"),
            (&["--quiet=1"], "option '--quiet' doesn't allow an argument"),
            (&["--ver"], "option '--ver' is ambiguous"),
            (&["-5x", "f"], "bad argument format: '-5x'"),
        ] {
            let want = if want.starts_with("invalid number") {
                ParseError::Count(want.to_string())
            } else {
                ParseError::Usage(want.to_string())
            };
            assert_eq!(parse(args), Err(want), "{args:?}");
        }
    }

    fn part(input: &[u8], mode: Mode) -> (Vec<u8>, u64) {
        let mut out = Vec::new();
        let used = match copy_part(&mut &input[..], &mut out, mode, b'\n') {
            Ok(used) => used,
            Err(_) => panic!("copy failed"),
        };
        (out, used)
    }

    #[test]
    fn copies_the_selected_part() {
        use Mode::*;
        for (input, mode, want) in [
            (&b"a\nb\nc\n"[..], FirstLines(2), &b"a\nb\n"[..]),
            (b"a\nb\nc", FirstLines(5), b"a\nb\nc"),
            (b"a\nb\n", FirstLines(0), b""),
            (b"a\r\nb\r\n", FirstLines(1), b"a\r\n"),
            (b"abcdef", FirstBytes(4), b"abcd"),
            (b"ab", FirstBytes(4), b"ab"),
            (b"", FirstLines(3), b""),
            (b"a\nb\nc\n", AllButLastLines(1), b"a\nb\n"),
            (b"a\nb\nc", AllButLastLines(1), b"a\nb\n"),
            (b"a\nb\nc", AllButLastLines(0), b"a\nb\nc"),
            (b"a\nb\nc\n", AllButLastLines(3), b""),
            (b"a\nb\nc\n", AllButLastLines(9), b""),
            (b"abcdef", AllButLastBytes(2), b"abcd"),
            (b"abcdef", AllButLastBytes(0), b"abcdef"),
            (b"abc", AllButLastBytes(9), b""),
        ] {
            assert_eq!(part(input, mode).0, want, "{:?} {mode:?}", String::from_utf8_lossy(input));
        }
        assert_eq!(part(b"a\nb\nc\n", FirstLines(2)).1, 4);
        let mut out = Vec::new();
        assert!(copy_part(&mut &b"a\0b\0c"[..], &mut out, FirstLines(2), 0).is_ok());
        assert_eq!(out, b"a\0b\0");
    }

    /// Across reads: inputs several chunks long.
    #[test]
    fn copies_across_chunks() {
        use Mode::*;
        let big: Vec<u8> = (0..3 * CHUNK + 11).map(|i| if i % 7 == 6 { b'\n' } else { b'x' }).collect();
        let lines = CHUNK / 7 + 5;
        assert_eq!(part(&big, FirstLines(lines as u64)).0, &big[..lines * 7]);
        assert_eq!(part(&big, FirstBytes(CHUNK as u64 + 3)).0, &big[..CHUNK + 3]);
        let total_lines = big.len() / 7 + 1;
        let keep = total_lines - lines;
        assert_eq!(part(&big, AllButLastLines(lines as u64)).0, &big[..keep * 7]);
        assert_eq!(part(&big, AllButLastBytes(CHUNK as u64 + 3)).0, &big[..big.len() - CHUNK - 3]);
    }

    /// Stops reading as soon as the count is reached: an endless input ends.
    #[test]
    fn reads_no_further_than_needed() {
        let mut out = Vec::new();
        assert!(copy_part(&mut io::repeat(b'\n'), &mut out, Mode::FirstLines(3), b'\n').is_ok());
        assert_eq!(out, b"\n\n\n");
        let mut out = Vec::new();
        assert!(copy_part(&mut io::repeat(b'y'), &mut out, Mode::FirstBytes(5), b'\n').is_ok());
        assert_eq!(out, b"yyyyy");
    }
}
