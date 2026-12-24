//! GNU coreutils 9.12 `cut`, run in process.
//!
//! Bytes (`-b`), characters (`-c`, a byte that starts no valid character
//! being one) or fields (`-f`, `-F`). A field delimiter that is one ASCII
//! byte, a byte past 0xF4 or a whole UTF-8 character is found by byte
//! search; a byte from 0x80 to 0xF4 matches only where it stands alone as an
//! encoding error; `-w` splits on runs of blanks. Arguments keep the bytes
//! the shell carries ([`brush_core::rawbytes`]), so `-d $'\x80'` and
//! `-O $'\xff'` mean those bytes.

use brush_core::ExecutionResult;
use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::{CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::rawbytes;
use std::fs::File;
use std::io::{self, Read, Write};

use crate::builtin_io::{BROKEN_PIPE_STATUS, CHUNK, Failure, Lines, describe, gnu_quote, input_device, maybe_quote, os_error_text};
use crate::getopt::{Item, Spec, argmatch, scan};
use crate::text_out::TextOut;
use crate::utf8::{blank, step};

const SPEC: Spec = Spec {
    flags: "nszw",
    valued: "bcdfFO",
    optional: &["whitespace-delimited"],
    long: &[
        ("bytes", true),
        ("characters", true),
        ("fields", true),
        ("delimiter", true),
        ("no-partial", false),
        ("whitespace-delimited", false),
        ("only-delimited", false),
        ("output-delimiter", true),
        ("complement", false),
        ("zero-terminated", false),
        ("help", false),
        ("version", false),
    ],
};

const TRIMMED: [(&str, ()); 1] = [("trimmed", ())];

/// What a list selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Bytes,
    Characters,
    Fields,
}

/// How fields are delimited.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Delim {
    /// One byte, found by byte search.
    Byte(u8),
    /// A UTF-8 character of more than one byte, found by byte search.
    Seq(Vec<u8>),
    /// A byte from 0x80 to 0xF4, matched only as an encoding error.
    Bad(u8),
    /// Runs of blanks; `trim` ignores those at the ends of a line.
    Blanks { trim: bool },
}

/// Inclusive ranges, sorted and apart; `u64::MAX` ends an open one.
type Ranges = Vec<(u64, u64)>;

#[derive(Debug)]
struct Options {
    mode: Mode,
    ranges: Ranges,
    /// `-b -n`: whole characters only.
    no_split: bool,
    delim: Delim,
    /// Printed between fields, or (when given) between byte or character
    /// ranges.
    out_delim: Option<Vec<u8>>,
    only_delimited: bool,
    line_end: u8,
    files: Vec<String>,
}

#[derive(Debug)]
enum Parsed {
    Run(Options),
    Help,
    Version,
}

/// Parses a list such as `1,3-5,7-` as GNU's `set_fields` does.
/// @param text: the list; @param positions: whether it counts bytes or characters rather than fields; @param complement: whether all the others are wanted.
fn parse_list(text: &str, positions: bool, complement: bool) -> Result<Ranges, String> {
    let from_1 = if positions { "byte/character positions are numbered from 1" } else { "fields are numbered from 1" };
    let bytes = text.as_bytes();
    let mut ranges: Ranges = Vec::new();
    let (mut initial, mut value) = (1u64, 0u64);
    let (mut lhs, mut rhs, mut dash, mut in_digits) = (false, false, false, false);
    let mut num_start = 0;
    let mut i = 0;
    loop {
        let c = bytes.get(i).copied();
        match c {
            Some(b'-') => {
                in_digits = false;
                if dash {
                    return Err((if positions { "invalid byte or character range" } else { "invalid field range" }).into());
                }
                dash = true;
                if lhs && value == 0 {
                    return Err(from_1.into());
                }
                initial = if lhs { value } else { 1 };
                value = 0;
            }
            None | Some(b',' | b' ' | b'\t') => {
                in_digits = false;
                if dash {
                    dash = false;
                    if !lhs && !rhs {
                        return Err("invalid range with no endpoint: -".into());
                    }
                    if !rhs {
                        ranges.push((initial, u64::MAX));
                    } else {
                        if value < initial {
                            return Err("invalid decreasing range".into());
                        }
                        ranges.push((initial, value));
                    }
                } else {
                    if value == 0 {
                        return Err(from_1.into());
                    }
                    ranges.push((value, value));
                }
                value = 0;
                if c.is_none() {
                    break;
                }
                (lhs, rhs) = (false, false);
            }
            Some(d @ b'0'..=b'9') => {
                if !in_digits {
                    num_start = i;
                }
                in_digits = true;
                if dash {
                    rhs = true;
                } else {
                    lhs = true;
                }
                match value.checked_mul(10).and_then(|v| v.checked_add(u64::from(d - b'0'))) {
                    Some(v) if v != u64::MAX => value = v,
                    _ => {
                        let digits = bytes[num_start..].iter().take_while(|b| b.is_ascii_digit()).count();
                        let number = gnu_quote(&text.as_bytes()[num_start..num_start + digits]);
                        return Err(if positions {
                            format!("byte/character offset {number} is too large")
                        } else {
                            format!("field number {number} is too large")
                        });
                    }
                }
            }
            Some(_) => {
                let rest = gnu_quote(&text[i..]);
                return Err(if positions {
                    format!("invalid byte/character position {rest}")
                } else {
                    format!("invalid field value {rest}")
                });
            }
        }
        i += 1;
    }
    if ranges.is_empty() {
        return Err((if positions { "missing list of byte/character positions" } else { "missing list of fields" }).into());
    }
    ranges.sort_by_key(|r| r.0);
    let mut merged: Ranges = Vec::with_capacity(ranges.len());
    for (lo, hi) in ranges {
        match merged.last_mut() {
            Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
            _ => merged.push((lo, hi)),
        }
    }
    if !complement {
        return Ok(merged);
    }
    let mut out = Vec::with_capacity(merged.len() + 1);
    if merged[0].0 > 1 {
        out.push((1, merged[0].0 - 1));
    }
    for pair in merged.windows(2) {
        if pair[0].1 + 1 != pair[1].0 {
            out.push((pair[0].1 + 1, pair[1].0 - 1));
        }
    }
    let last = merged[merged.len() - 1].1;
    if last < u64::MAX {
        out.push((last + 1, u64::MAX));
    }
    Ok(out)
}

/// Reads `cut`'s arguments, which keep the shell's stand-ins for bytes that are not UTF-8; errors come in GNU's order.
/// @param args: them. @param counts_bytes: whether every byte is a character.
fn parse(args: &[&str], counts_bytes: bool) -> Result<Parsed, String> {
    let mut mode = None;
    let mut list: Option<String> = None;
    let mut delim: Option<Vec<u8>> = None;
    let (mut blanks, mut blanks_given, mut trim, mut space_out) = (false, false, false, false);
    let mut out_delim = None;
    let (mut no_split, mut only_delimited, mut zero, mut complement) = (false, false, false, false);
    let mut files = Vec::new();
    let items = scan(args, &SPEC);
    for item in items {
        match item? {
            Item::Operand(name) => files.push(name),
            Item::Short(c @ ('b' | 'c' | 'f' | 'F'), Some(v)) => {
                mode = Some(match c {
                    'b' => Mode::Bytes,
                    'c' => Mode::Characters,
                    _ => Mode::Fields,
                });
                if c == 'F' {
                    (blanks, space_out) = (true, true);
                }
                if list.replace(v).is_some() {
                    return Err("only one list may be specified".into());
                }
            }
            Item::Long(name @ ("bytes" | "characters" | "fields"), Some(v)) => {
                mode = Some(match name {
                    "bytes" => Mode::Bytes,
                    "characters" => Mode::Characters,
                    _ => Mode::Fields,
                });
                if list.replace(v).is_some() {
                    return Err("only one list may be specified".into());
                }
            }
            Item::Short('d', Some(v)) | Item::Long("delimiter", Some(v)) => {
                let mut chars = v.chars();
                let first = chars.next();
                if chars.next().is_some() || counts_bytes && first.is_some_and(|c| !c.is_ascii() && rawbytes::byte_for(c).is_none()) {
                    return Err("the delimiter must be a single character".into());
                }
                delim = Some(match first {
                    None => vec![0],
                    Some(c) => rawbytes::encode(c.encode_utf8(&mut [0; 4])).into_owned(),
                });
            }
            Item::Short('w', _) => (blanks, blanks_given, trim) = (true, true, false),
            Item::Long("whitespace-delimited", value) => {
                // Without a value, as `-w`; only `=trimmed` trims.
                if let Some(v) = &value {
                    argmatch("--whitespace-delimited", v, &TRIMMED)?;
                }
                (blanks, blanks_given, trim) = (true, true, value.is_some());
            }
            Item::Short('O', Some(v)) | Item::Long("output-delimiter", Some(v)) => {
                out_delim = Some(if v.is_empty() { vec![0] } else { rawbytes::encode(&v).into_owned() });
            }
            Item::Short('n', _) | Item::Long("no-partial", _) => no_split = true,
            Item::Short('s', _) | Item::Long("only-delimited", _) => only_delimited = true,
            Item::Short('z', _) | Item::Long("zero-terminated", _) => zero = true,
            Item::Long("complement", _) => complement = true,
            Item::Long("help", _) => return Ok(Parsed::Help),
            Item::Long("version", _) => return Ok(Parsed::Version),
            other => unreachable!("{other:?} is in SPEC but not handled"),
        }
    }
    let (Some(mode), Some(list)) = (mode, list) else {
        return Err("you must specify a list of bytes, characters, or fields".into());
    };
    if mode != Mode::Fields {
        if delim.is_some() || blanks {
            return Err("an input delimiter makes sense\n\tonly when operating on fields".into());
        }
        if only_delimited {
            return Err("suppressing non-delimited lines makes sense\n\tonly when operating on fields".into());
        }
    }
    if delim.is_some() && blanks_given {
        return Err("-d and -w are mutually exclusive".into());
    }
    let ranges = parse_list(&list, mode != Mode::Fields, complement)?;
    // A delimiter given with `-F` (not `-w`) turns blank splitting off; the
    // output delimiter stays a space.
    let blanks = blanks && delim.is_none();
    let delim_bytes = delim.unwrap_or_else(|| vec![b'\t']);
    let delim = if blanks {
        Delim::Blanks { trim }
    } else {
        match delim_bytes.as_slice() {
            [b @ 0x80..=0xF4] if !counts_bytes => Delim::Bad(*b),
            [b] => Delim::Byte(*b),
            bytes => Delim::Seq(bytes.to_vec()),
        }
    };
    let out_delim = match (mode, out_delim) {
        (_, Some(d)) => Some(d),
        (Mode::Fields, None) if space_out => Some(vec![b' ']),
        (Mode::Fields, None) => Some(delim_bytes),
        (_, None) => None,
    };
    let line_end = if zero { 0 } else { b'\n' };
    if files.is_empty() {
        files.push("-".to_string());
    }
    let (mode, no_split) = if counts_bytes && mode == Mode::Characters { (Mode::Bytes, false) } else { (mode, no_split && !counts_bytes) };
    Ok(Parsed::Run(Options { mode, ranges, no_split, delim, out_delim, only_delimited, line_end, files }))
}

/// Writes the selected byte ranges of `line` (its separator removed).
fn put_bytes(line: &[u8], o: &Options, to: &mut impl Write) -> io::Result<()> {
    let len = line.len() as u64;
    let mut any = false;
    for &(lo, hi) in &o.ranges {
        if lo > len {
            break;
        }
        if any && let Some(d) = &o.out_delim {
            to.write_all(d)?;
        }
        any = true;
        to.write_all(&line[usize::try_from(lo - 1).unwrap_or(usize::MAX)..usize::try_from(hi.min(len)).unwrap_or(usize::MAX)])?;
    }
    Ok(())
}

/// Writes the selected characters of `line` (a byte that starts no valid
/// character counts as one); with `bytes`, positions count bytes but only
/// whole characters are written (`-b -n`).
fn put_chars(line: &[u8], o: &Options, bytes: bool, to: &mut impl Write) -> io::Result<()> {
    let ranges = &o.ranges;
    let (mut idx, mut ri, mut at) = (0u64, 0usize, 0usize);
    let mut any = false;
    // Selected bytes not yet written, as one span.
    let mut run: Option<(usize, usize)> = None;
    while at < line.len() && ri < ranges.len() {
        let n = step(&line[at..]).0;
        let (selected, starts_range) = if bytes {
            let (mut seen, mut suffix, mut first_start) = (false, true, false);
            for _ in 0..n {
                idx += 1;
                while ri < ranges.len() && idx > ranges[ri].1 {
                    ri += 1;
                }
                if ri < ranges.len() && ranges[ri].0 <= idx {
                    if !seen {
                        seen = true;
                        first_start = idx == ranges[ri].0;
                    }
                } else if seen {
                    suffix = false;
                }
            }
            (seen && suffix, first_start)
        } else {
            idx += 1;
            while ri < ranges.len() && idx > ranges[ri].1 {
                ri += 1;
            }
            let selected = ri < ranges.len() && ranges[ri].0 <= idx;
            (selected, selected && idx == ranges[ri].0)
        };
        if selected {
            let delimit = o.out_delim.is_some() && any && starts_range;
            match run {
                Some((s, e)) if e == at && !delimit => run = Some((s, at + n)),
                _ => {
                    if let Some((s, e)) = run.take() {
                        to.write_all(&line[s..e])?;
                    }
                    if delimit && let Some(d) = &o.out_delim {
                        to.write_all(d)?;
                    }
                    run = Some((at, at + n));
                }
            }
            any = true;
        }
        at += n;
    }
    if let Some((s, e)) = run {
        to.write_all(&line[s..e])?;
    }
    Ok(())
}

/// Where the first delimiter at or after `from` in `line` starts and ends.
fn find_delim(line: &[u8], from: usize, delim: &Delim) -> Option<(usize, usize)> {
    let rest = &line[from..];
    match delim {
        Delim::Byte(b) => memchr::memchr(*b, rest).map(|i| (from + i, from + i + 1)),
        Delim::Seq(seq) => memchr::memmem::find(rest, seq).map(|i| (from + i, from + i + seq.len())),
        Delim::Bad(b) => {
            let mut at = from;
            while at < line.len() {
                let (n, c) = step(&line[at..]);
                if c.is_none() && line[at] == *b {
                    return Some((at, at + 1));
                }
                at += n;
            }
            None
        }
        Delim::Blanks { .. } => {
            let mut at = from;
            while at < line.len() {
                let (n, c) = step(&line[at..]);
                if blank(c) {
                    let mut end = at + n;
                    while end < line.len() {
                        let (n, c) = step(&line[end..]);
                        if !blank(c) {
                            break;
                        }
                        end += n;
                    }
                    return Some((at, end));
                }
                at += n;
            }
            None
        }
    }
}

/// `line` without the runs of blanks at its ends.
fn trim_blanks(line: &[u8]) -> &[u8] {
    let mut start = 0;
    while start < line.len() {
        let (n, c) = step(&line[start..]);
        if !blank(c) {
            break;
        }
        start += n;
    }
    let mut end = start;
    let mut kept = start;
    while end < line.len() {
        let (n, c) = step(&line[end..]);
        end += n;
        if !blank(c) {
            kept = end;
        }
    }
    &line[start..kept]
}

/// Writes the selected fields of `line` (its separator removed) and the
/// line's end, or the whole line if it has no delimiter.
fn put_fields(line: &[u8], o: &Options, to: &mut impl Write) -> io::Result<()> {
    let line = match o.delim {
        Delim::Blanks { trim: true } => trim_blanks(line),
        _ => line,
    };
    let end = [o.line_end];
    // GNU's byte-search path stops at once when nothing is selected, before
    // it knows whether the line has a delimiter.
    if o.ranges.is_empty() && matches!(o.delim, Delim::Byte(_) | Delim::Seq(_)) {
        return if o.only_delimited { Ok(()) } else { to.write_all(&end) };
    }
    let mut next = find_delim(line, 0, &o.delim);
    if next.is_none() {
        if !o.only_delimited {
            to.write_all(line)?;
            to.write_all(&end)?;
        }
        return Ok(());
    }
    let (mut start, mut k, mut ri, mut any) = (0usize, 0u64, 0usize, false);
    loop {
        k += 1;
        while ri < o.ranges.len() && k > o.ranges[ri].1 {
            ri += 1;
        }
        if ri == o.ranges.len() {
            break;
        }
        let field_end = next.map_or(line.len(), |(s, _)| s);
        if o.ranges[ri].0 <= k {
            if any && let Some(d) = &o.out_delim {
                to.write_all(d)?;
            }
            to.write_all(&line[start..field_end])?;
            any = true;
        }
        let Some((_, e)) = next else { break };
        start = e;
        next = find_delim(line, start, &o.delim);
    }
    to.write_all(&end)
}

/// Fields when the delimiter is the line end itself: the whole input is one
/// line whose fields are the lines; a separator ending the input ends the
/// last field without starting another.
fn record_fields(from: &mut impl Read, o: &Options, to: &mut impl Write) -> Result<(), Failure> {
    let mut lines = Lines::new(from, o.line_end);
    let end = [o.line_end];
    let (mut k, mut ri, mut any) = (0u64, 0usize, false);
    while let Some((line, added)) = lines.next_ended()? {
        if o.ranges.is_empty() {
            // Nothing selected: GNU ends the line at once.
            return if o.only_delimited { Ok(()) } else { to.write_all(&end).map_err(Failure::Write) };
        }
        k += 1;
        let content = &line[..line.len() - 1];
        if k == 1 && added {
            // One field and no delimiter.
            if !o.only_delimited {
                to.write_all(content).map_err(Failure::Write)?;
                to.write_all(&end).map_err(Failure::Write)?;
            }
            return Ok(());
        }
        while ri < o.ranges.len() && k > o.ranges[ri].1 {
            ri += 1;
        }
        if ri == o.ranges.len() {
            break;
        }
        if o.ranges[ri].0 <= k {
            if any && let Some(d) = &o.out_delim {
                to.write_all(d).map_err(Failure::Write)?;
            }
            to.write_all(content).map_err(Failure::Write)?;
            any = true;
        }
    }
    if k > 0 && (any || !(o.only_delimited && k == 1)) {
        to.write_all(&end).map_err(Failure::Write)?;
    }
    Ok(())
}

/// Cuts every line of `from` into `to`.
fn cut(from: &mut impl Read, o: &Options, to: &mut impl Write) -> Result<(), Failure> {
    if o.mode == Mode::Fields && o.delim == Delim::Byte(o.line_end) {
        return record_fields(from, o, to);
    }
    let mut lines = Lines::new(from, o.line_end);
    while let Some(line) = lines.next_line()? {
        let content = &line[..line.len() - 1];
        match o.mode {
            Mode::Fields => put_fields(content, o, to),
            Mode::Bytes if !o.no_split => put_bytes(content, o, to).and_then(|()| to.write_all(&[o.line_end])),
            Mode::Characters if content.is_ascii() => put_bytes(content, o, to).and_then(|()| to.write_all(&[o.line_end])),
            mode => put_chars(content, o, mode == Mode::Bytes, to).and_then(|()| to.write_all(&[o.line_end])),
        }
        .map_err(Failure::Write)?;
    }
    Ok(())
}

/// The `cut` builtin.
pub struct Cut {
    args: Vec<CommandArg>,
}

impl ParseArgs for Cut {
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - remove sections from each line of files\n"),
            _ => String::new(),
        })
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

const USAGE: &str = "Usage: cut OPTION... [FILE]...
Print selected parts of lines from each FILE to standard output.

With no FILE, or when FILE is -, read standard input.

Mandatory arguments to long options are mandatory for short options too.
  -b, --bytes=LIST
         select only these byte positions
  -c, --characters=LIST
         select only these character positions
      --complement
         complement the set of selected bytes, characters or fields
  -d, --delimiter=DELIM
         use DELIM instead of TAB for field delimiter
  -f, --fields=LIST
         select only these fields;  also print any line that contains
         no delimiter character, unless the -s option is specified
  -F LIST
         like -f, but also implies -w and -O ' '
  -n, --no-partial
         with -b, don't output partial multi-byte characters
  -O, --output-delimiter=STRING
         use STRING as the output delimiter;
         the default is to use the input delimiter
  -s, --only-delimited
         do not print lines not containing delimiters
  -w, --whitespace-delimited[=trimmed]
         use a run of blank characters as the field delimiter;
         with 'trimmed', ignore leading and trailing blanks
  -z, --zero-terminated
         line delimiter is NUL, not newline
      --help
         display this help and exit
      --version
         output version information and exit

Use one, and only one of -b, -c, -f or -F.  Each LIST is made up of one
range, or many ranges separated by commas.  Selected input is written
in the same order that it is read, and is written exactly once.
Each range is one of:

  N     N'th byte, character or field, counted from 1
  N-    from N'th byte, character or field, to end of line
  N-M   from N'th to M'th (included) byte, character or field
  -M    from first to M'th (included) byte, character or field
";

impl<SE: ShellExtensions> Builtin<SE> for Cut {
    type Error = brush_core::Error;

    /// @param context: the shell and the open files of the command.
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        // The raw text, not `arg_texts`: `-d` and `-O` take the bytes the
        // shell carries.
        let args: Vec<String> = self.args.iter().map(ToString::to_string).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let status = match crate::builtin_io::scanned(&context, || parse(&args, context.shell.programs_count_bytes())) {
            Ok(Parsed::Run(o)) => run(&context, &o),
            Ok(Parsed::Help) => print(&context, USAGE),
            Ok(Parsed::Version) => print(&context, &format!("cut (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Err(message) => {
                let _ = writeln!(context.stderr(), "cut: {message}\nTry 'cut --help' for more information.");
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

/// Cuts each file in turn; a file that cannot be read is reported and skipped. Returns the status.
/// @param context: the shell and the open files of the command; @param o: what is asked for.
fn run<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, o: &Options) -> u8 {
    let mut out = TextOut::with_capacity(CHUNK, context.stdout());
    let mut status = 0;
    for name in &o.files {
        let result = if name == "-" {
            cut(&mut context.stdin(), o, &mut out)
        } else if let Some(mut file) = input_device(context, name) {
            cut(&mut file, o, &mut out)
        } else {
            let path = context.absolute_path(name);
            match std::fs::metadata(&path) {
                Ok(m) if m.is_dir() => Err(Failure::Read(io::Error::other("Is a directory"))),
                _ => match File::open(&path) {
                    Ok(mut file) => cut(&mut file, o, &mut out),
                    Err(e) => Err(Failure::Read(e)),
                },
            }
        };
        match result {
            Ok(()) => {}
            Err(Failure::Read(e)) => {
                if let Err(e) = out.flush() {
                    return write_failed(context, &e);
                }
                let _ = writeln!(context.stderr(), "cut: {}: {}", maybe_quote(name), os_error_text(&e));
                status = 1;
            }
            Err(Failure::Write(e)) => return write_failed(context, &e),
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
    let _ = writeln!(context.stderr(), "cut: write error: {}", describe(e));
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `cut`'s arguments ask for.
    /// @param args: the arguments.
    fn options(args: &[&str]) -> Options {
        match parse(args, false) {
            Ok(Parsed::Run(o)) => o,
            other => panic!("{args:?}: {other:?}"),
        }
    }

    fn cut_text(args: &[&str], input: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        assert!(cut(&mut &input[..], &options(args), &mut out).is_ok(), "{args:?}");
        out
    }

    #[test]
    fn lists_merge_and_complement() {
        assert_eq!(parse_list("3,1-2,2-4", false, false), Ok(vec![(1, 4)]));
        assert_eq!(parse_list("1,3", false, false), Ok(vec![(1, 1), (3, 3)]));
        assert_eq!(parse_list("2-3", false, true), Ok(vec![(1, 1), (4, u64::MAX)]));
        assert_eq!(parse_list("1-", false, true), Ok(vec![]));
        assert_eq!(parse_list("-0", false, false), Err("invalid decreasing range".to_string()));
    }

    #[test]
    fn lines_split_across_reads() {
        let long = "x".repeat(CHUNK * 2);
        let input = format!("{long}\ta\nb\tc");
        assert_eq!(cut_text(&["-f2"], input.as_bytes()), b"a\nc\n");
        assert_eq!(cut_text(&["-c", "2-3"], "aéb\n".as_bytes()), "éb\n".as_bytes());
    }
}
