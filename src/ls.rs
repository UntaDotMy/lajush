//! In-process `ls`: GNU coreutils 9.12's `ls` as it behaves when its output is not a terminal (always so under lajush), in the `C.UTF-8` locale. Ported from `ls.c` and gnulib's `quotearg.c` and `human.c`: the formats (`-1` by default, `-C`, `-x`, `-m`, `-l` and its variants), sorting, the filters, `-R`, the indicators, `-s`, `-i`, every quoting style, block sizes and time styles. Windows has no POSIX modes or owners, so the long format shows what Cygwin shows: a mode made from the file's type, its read-only attribute and an executable extension; the owner and group of its security descriptor; its hard-link count, file index (`-i`) and allocated size (`-s`, `total`). Colours and hyperlinks are never printed (they need a terminal or `--color=always`, which prints plain names here); `--dired` marks nothing. On Linux the mode ends in `+` or `.` where a file has an access control list or a security context, which `-Z` shows.

use brush_core::ExecutionResult;
use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::{CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::rawbytes;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use crate::builtin_io::{BROKEN_PIPE_STATUS, Named, Places, describe, is_link_loop, os_error_text};
use crate::clock;
use crate::getopt::{Item, Spec, argmatch, scan};
use crate::utf8::Chars;

mod access;

use self::access::Access;

/// `LS_FAILURE`: a serious trouble.
const FAILURE: u8 = 2;
/// `LS_MINOR_PROBLEM`: a file in a directory could not be read.
const MINOR: u8 = 1;

const SPEC: Spec = Spec {
    flags: "abcdfghiklmnopqrstuvxABCDFGHLNQRSUXZ1",
    valued: "wIT",
    long: &[
        ("all", false),
        ("escape", false),
        ("directory", false),
        ("dired", false),
        ("full-time", false),
        ("group-directories-first", false),
        ("human-readable", false),
        ("inode", false),
        ("kibibytes", false),
        ("numeric-uid-gid", false),
        ("no-group", false),
        ("hide-control-chars", false),
        ("reverse", false),
        ("size", false),
        ("width", true),
        ("almost-all", false),
        ("ignore-backups", false),
        ("classify", false),
        ("file-type", false),
        ("si", false),
        ("dereference-command-line", false),
        ("dereference-command-line-symlink-to-dir", false),
        ("hide", true),
        ("ignore", true),
        ("indicator-style", true),
        ("dereference", false),
        ("literal", false),
        ("quote-name", false),
        ("quoting-style", true),
        ("recursive", false),
        ("format", true),
        ("show-control-chars", false),
        ("sort", true),
        ("tabsize", true),
        ("time", true),
        ("time-style", true),
        ("zero", false),
        ("color", false),
        ("hyperlink", false),
        ("block-size", true),
        ("context", false),
        ("author", false),
        ("help", false),
        ("version", false),
    ],
    optional: &["classify", "color", "hyperlink"],
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Format {
    Long,
    OnePerLine,
    ManyPerLine,
    Horizontal,
    Commas,
}

const FORMATS: &[(&str, Format)] = &[
    ("verbose", Format::Long),
    ("long", Format::Long),
    ("commas", Format::Commas),
    ("horizontal", Format::Horizontal),
    ("across", Format::Horizontal),
    ("vertical", Format::ManyPerLine),
    ("single-column", Format::OnePerLine),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SortType {
    Name,
    Extension,
    Width,
    Size,
    Version,
    Time,
    None,
}

const SORTS: &[(&str, SortType)] = &[
    ("none", SortType::None),
    ("size", SortType::Size),
    ("time", SortType::Time),
    ("version", SortType::Version),
    ("extension", SortType::Extension),
    ("name", SortType::Name),
    ("width", SortType::Width),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TimeType {
    Mtime,
    Ctime,
    Atime,
    Btime,
}

const TIMES: &[(&str, TimeType)] = &[
    ("atime", TimeType::Atime),
    ("access", TimeType::Atime),
    ("use", TimeType::Atime),
    ("ctime", TimeType::Ctime),
    ("status", TimeType::Ctime),
    ("mtime", TimeType::Mtime),
    ("modification", TimeType::Mtime),
    ("birth", TimeType::Btime),
    ("creation", TimeType::Btime),
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Indicator {
    None,
    Slash,
    FileType,
    Classify,
}

const INDICATORS: &[(&str, Indicator)] =
    &[("none", Indicator::None), ("slash", Indicator::Slash), ("file-type", Indicator::FileType), ("classify", Indicator::Classify)];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum When {
    Always,
    Never,
    IfTty,
}

const WHENS: &[(&str, When)] = &[
    ("always", When::Always),
    ("yes", When::Always),
    ("force", When::Always),
    ("never", When::Never),
    ("no", When::Never),
    ("none", When::Never),
    ("auto", When::IfTty),
    ("tty", When::IfTty),
    ("if-tty", When::IfTty),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum IgnoreMode {
    Default,
    DotAndDotDot,
    Minimal,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Deref {
    Undefined,
    Never,
    CommandLineArguments,
    CommandLineSymlinkToDir,
    Always,
}

/// gnulib's quoting styles.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Style {
    Literal,
    Shell,
    ShellAlways,
    ShellEscape,
    ShellEscapeAlways,
    C,
    CMaybe,
    Escape,
    Locale,
    CLocale,
}

const STYLES: &[(&str, Style)] = &[
    ("literal", Style::Literal),
    ("shell", Style::Shell),
    ("shell-always", Style::ShellAlways),
    ("shell-escape", Style::ShellEscape),
    ("shell-escape-always", Style::ShellEscapeAlways),
    ("c", Style::C),
    ("c-maybe", Style::CMaybe),
    ("escape", Style::Escape),
    ("locale", Style::Locale),
    ("clocale", Style::CLocale),
];

/// Which bytes are meant, by their value.
type ByteSet = [bool; 256];

/// Quoted `arg` in `style`; `too` marks more bytes to escape. The locale styles' outer quotes are `'`: lajush never prints the curly quotes GNU uses in UTF-8 locales.
/// @param arg: the text. @param style: the style. @param too: the bytes to escape too.
pub(crate) fn quotearg(arg: &[u8], style: Style, too: Option<&ByteSet>) -> Vec<u8> {
    quoted(arg, style, too).into_owned()
}

/// [`quotearg`], without a copy of what stands as it is, as most names do. @param arg: the text. @param style: the style. @param too: the bytes to escape too.
fn quoted<'a>(arg: &'a [u8], style: Style, too: Option<&ByteSet>) -> Cow<'a, [u8]> {
    // @param b: a byte of the text.
    let is_bare = |b: &u8| {
        matches!(b, b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'%' | b'+' | b',' | b'-' | b'.' | b'/' | b':' | b'@' | b'_')
            && !too.is_some_and(|too| too[usize::from(*b)])
    };
    let stands = match style {
        Style::Literal => true,
        Style::Shell | Style::ShellEscape | Style::CMaybe | Style::Escape => !arg.is_empty() && arg.iter().all(is_bare),
        _ => false,
    };
    if stands { Cow::Borrowed(arg) } else { Cow::Owned(restyled(arg, style, false, too)) }
}

/// A quoted text, in the style's outer quotes where it cannot do without them.
/// @param arg: the text; @param style: the style; @param elide_flag: whether the outer quotes are left out; @param too: the bytes to escape too.
fn restyled(arg: &[u8], style: Style, elide_flag: bool, too: Option<&ByteSet>) -> Vec<u8> {
    match try_restyled(arg, style, elide_flag, too) {
        Ok(out) => out,
        Err(style) => restyled(arg, style, false, None),
    }
}

/// One pass of `quotearg_buffer_restyled`; `Err` is the style to redo the whole argument in with outer quotes (its `force_outer_quoting_style`).
/// @param arg: the text; @param style: the style; @param elide_flag: whether the outer quotes are left out; @param too: the bytes to escape too.
fn try_restyled(arg: &[u8], style: Style, elide_flag: bool, too: Option<&ByteSet>) -> Result<Vec<u8>, Style> {
    let mut out = Vec::with_capacity(arg.len() + 2);
    let mut st = style;
    let mut elide = elide_flag;
    let mut bs = false;
    // The closing quote as GNU detects it inside the argument, and as written.
    let (mut detect, mut emit): (&[u8], &[u8]) = (b"", b"");
    match style {
        Style::CMaybe | Style::C => {
            if style == Style::CMaybe {
                elide = true;
            }
            st = Style::C;
            if !elide {
                out.push(b'"');
            }
            bs = true;
            (detect, emit) = (b"\"", b"\"");
        }
        Style::Escape => {
            bs = true;
            elide = false;
        }
        Style::Locale | Style::CLocale => {
            if !elide {
                out.push(b'\'');
            }
            bs = true;
            (detect, emit) = ("\u{2019}".as_bytes(), b"'");
        }
        Style::ShellEscape | Style::Shell | Style::ShellEscapeAlways | Style::ShellAlways => {
            if style == Style::ShellEscape {
                bs = true;
            }
            if matches!(style, Style::ShellEscape | Style::Shell) {
                elide = true;
            }
            if style != Style::ShellAlways && !elide {
                bs = true;
            }
            st = Style::ShellAlways;
            if !elide {
                out.push(b'\'');
            }
            (detect, emit) = (b"'", b"'");
        }
        Style::Literal => elide = false,
    }
    let shell = st == Style::ShellAlways;
    // What `force_outer_quoting_style` redoes the argument in.
    let force = if shell && bs { Style::ShellEscapeAlways } else { st };
    let mut encountered_single_quote = false;
    let mut all_compat = true;
    let mut pending_end = false;
    let n = arg.len();
    let mut i = 0;
    while i < n {
        let mut escaping = false;
        let mut compat = false;
        let mut is_right_quote = false;
        if bs && !shell && !detect.is_empty() && arg[i..].starts_with(detect) {
            if elide {
                return Err(force);
            }
            is_right_quote = true;
        }
        let mut c = arg[i];
        // What to do once the byte is looked at.
        enum Then {
            Check,
            Escape,
            Store,
        }
        let then = match c {
            0 => {
                if bs {
                    start_esc(&mut out, elide, shell, &mut escaping, &mut pending_end).map_err(|()| force)?;
                    if !shell && i + 1 < n && arg[i + 1].is_ascii_digit() {
                        out.extend_from_slice(b"00");
                    }
                    c = b'0';
                }
                Then::Check
            }
            b'?' => {
                if shell && elide {
                    return Err(force);
                }
                Then::Check
            }
            0x07 | 0x08 | 0x0c | 0x0b | b'\n' | b'\r' | b'\t' | b'\\' => {
                let esc = match c {
                    0x07 => b'a',
                    0x08 => b'b',
                    0x0c => b'f',
                    0x0b => b'v',
                    b'\n' => b'n',
                    b'\r' => b'r',
                    b'\t' => b't',
                    _ => b'\\',
                };
                let mut skip_to_store = false;
                if c == b'\\' {
                    if shell {
                        if elide {
                            return Err(force);
                        }
                        skip_to_store = true;
                    } else if bs && elide && !detect.is_empty() {
                        skip_to_store = true;
                    }
                }
                if skip_to_store {
                    Then::Store
                } else {
                    if matches!(c, b'\n' | b'\r' | b'\t' | b'\\') && shell && elide {
                        return Err(force);
                    }
                    if bs {
                        c = esc;
                        Then::Escape
                    } else {
                        Then::Check
                    }
                }
            }
            b'{' | b'}' | b'#' | b'~' | b' ' => {
                let special = match c {
                    b'{' | b'}' => n == 1,
                    b'#' | b'~' => i == 0,
                    _ => true,
                };
                if special {
                    compat = true;
                    if shell && elide {
                        return Err(force);
                    }
                }
                Then::Check
            }
            b'!' | b'"' | b'$' | b'&' | b'(' | b')' | b'*' | b';' | b'<' | b'=' | b'>' | b'[' | b'^' | b'`' | b'|' => {
                if shell && elide {
                    return Err(force);
                }
                Then::Check
            }
            b'\'' => {
                encountered_single_quote = true;
                compat = true;
                if shell {
                    if elide {
                        return Err(force);
                    }
                    out.extend_from_slice(b"'\\'");
                    pending_end = false;
                }
                Then::Check
            }
            b'%' | b'+' | b',' | b'-' | b'.' | b'/' | b'0'..=b':' | b'A'..=b'Z' | b']' | b'_' | b'a'..=b'z' => {
                compat = true;
                Then::Check
            }
            _ => {
                // A character of one or more bytes, or a byte that is not UTF-8.
                // An invalid byte counts none; an incomplete character at
                // the end takes the rest.
                let (m, printable) = if c.is_ascii() {
                    // `@`, or a control character.
                    (1, (b' '..=b'~').contains(&c))
                } else {
                    match crate::utf8::decode(&arg[i..]) {
                        crate::utf8::Decoded::Char(ch, len) => (len, printable_char(ch)),
                        crate::utf8::Decoded::Short => (n - i, false),
                        crate::utf8::Decoded::Invalid => (0, false),
                    }
                };
                compat = printable;
                if m > 1 || (bs && !printable) {
                    let ilim = i + m;
                    loop {
                        if bs && !printable {
                            start_esc(&mut out, elide, shell, &mut escaping, &mut pending_end).map_err(|()| force)?;
                            out.push(b'0' + (c >> 6));
                            out.push(b'0' + ((c >> 3) & 7));
                            c = b'0' + (c & 7);
                        } else if is_right_quote {
                            out.push(b'\\');
                            is_right_quote = false;
                        }
                        if ilim <= i + 1 {
                            break;
                        }
                        end_esc(&mut out, escaping, &mut pending_end);
                        out.push(c);
                        i += 1;
                        c = arg[i];
                    }
                    Then::Store
                } else {
                    Then::Check
                }
            }
        };
        let escape = match then {
            Then::Store => false,
            Then::Escape => true,
            Then::Check => (((bs && !shell) || elide) && too.is_some_and(|t| t[usize::from(c)])) || is_right_quote,
        };
        if escape {
            start_esc(&mut out, elide, shell, &mut escaping, &mut pending_end).map_err(|()| force)?;
        }
        end_esc(&mut out, escaping, &mut pending_end);
        out.push(c);
        if !compat {
            all_compat = false;
        }
        i += 1;
    }
    if out.is_empty() && shell && elide {
        return Err(force);
    }
    if shell && !elide && encountered_single_quote && all_compat {
        return Ok(restyled(arg, Style::C, elide_flag, too));
    }
    if !elide {
        out.extend_from_slice(emit);
    }
    Ok(out)
}

/// `START_ESC`: `Err` when outer quotes must be forced instead.
fn start_esc(out: &mut Vec<u8>, elide: bool, shell: bool, escaping: &mut bool, pending_end: &mut bool) -> Result<(), ()> {
    if elide {
        return Err(());
    }
    *escaping = true;
    if shell && !*pending_end {
        out.extend_from_slice(b"'$'");
        *pending_end = true;
    }
    out.push(b'\\');
    Ok(())
}

/// `END_ESC`.
fn end_esc(out: &mut Vec<u8>, escaping: bool, pending_end: &mut bool) {
    if *pending_end && !escaping {
        out.extend_from_slice(b"''");
        *pending_end = false;
    }
}

/// `quoteaf`: a name in an error message.
/// @param name: the name.
pub(crate) fn quoteaf(name: &(impl Named + ?Sized)) -> String {
    String::from_utf8_lossy(&quotearg(&name.named(), Style::ShellEscapeAlways, None)).into_owned()
}

/// A name in the quotes of a message, which are put on as it is written.
#[derive(Clone, Copy)]
pub(crate) struct Quoted<'a>(pub(crate) &'a str);

impl std::fmt::Display for Quoted<'_> {
    /// @param f: where it is written.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&quoteaf(self.0))
    }
}

/// `quotef`.
/// @param name: the name.
pub(crate) fn quotef(name: &(impl Named + ?Sized)) -> String {
    String::from_utf8_lossy(&quotearg(&name.named(), Style::ShellEscape, None)).into_owned()
}

// ---- gnulib human ----

const HUMAN_CEILING: u32 = 0;
const HUMAN_ROUND_TO_NEAREST: u32 = 1;
const HUMAN_FLOOR: u32 = 2;
const HUMAN_GROUP_DIGITS: u32 = 4;
const HUMAN_SUPPRESS_POINT_ZERO: u32 = 8;
const HUMAN_AUTOSCALE: u32 = 16;
const HUMAN_BASE_1024: u32 = 32;
const HUMAN_SPACE_BEFORE_UNIT: u32 = 64;
const HUMAN_SI: u32 = 128;
const HUMAN_B: u32 = 256;

const POWER_LETTER: &[u8] = b"\0KMGTPEZYRQ";

/// `human_readable`: `n` units of `from` bytes in units of `to` bytes.
/// @param n: how many. @param opts: how to round and to show it. @param from: the bytes of one. @param to: the bytes of a unit shown.
fn human(n: u64, opts: u32, from: u64, to: u64) -> String {
    if from == to && opts & (HUMAN_AUTOSCALE | HUMAN_SI | HUMAN_B) == 0 {
        return group(n, opts);
    }
    // HUMAN_CEILING is 0: the style when neither bit is set.
    let inexact = opts & (HUMAN_ROUND_TO_NEAREST | HUMAN_FLOOR);
    let base: u64 = if opts & HUMAN_BASE_1024 != 0 { 1024 } else { 1000 };
    let exponent_max = POWER_LETTER.len() as i32 - 1;
    let mut exponent: i32 = -1;
    let mut digits = String::new();
    let exact = if to <= from {
        if from.is_multiple_of(to) { n.checked_mul(from / to).map(|amt| (amt, 0, 0)) } else { None }
    } else if from != 0 && to.is_multiple_of(from) {
        let divisor = to / from;
        let r10 = (n % divisor) * 10;
        let r2 = (r10 % divisor) * 2;
        let rounding = if r2 < divisor { u64::from(0 < r2) } else { 2 + u64::from(divisor < r2) };
        Some((n / divisor, r10 / divisor, rounding))
    } else {
        None
    };
    match exact {
        Some((mut amt, mut tenths, mut rounding)) => {
            let mut point = String::new();
            if opts & HUMAN_AUTOSCALE != 0 {
                exponent = 0;
                if base <= amt {
                    loop {
                        let r10 = (amt % base) * 10 + tenths;
                        let r2 = (r10 % base) * 2 + (rounding >> 1);
                        amt /= base;
                        tenths = r10 / base;
                        rounding = if r2 < base { u64::from(r2 + rounding != 0) } else { 2 + u64::from(base < r2 + rounding) };
                        exponent += 1;
                        if !(base <= amt && exponent < exponent_max) {
                            break;
                        }
                    }
                    if amt < 10 {
                        let up = if inexact == HUMAN_ROUND_TO_NEAREST {
                            2 < rounding + (tenths & 1)
                        } else {
                            inexact == HUMAN_CEILING && 0 < rounding
                        };
                        if up {
                            tenths += 1;
                            rounding = 0;
                            if tenths == 10 {
                                amt += 1;
                                tenths = 0;
                            }
                        }
                        if amt < 10 && (tenths != 0 || opts & HUMAN_SUPPRESS_POINT_ZERO == 0) {
                            point = format!(".{tenths}");
                            tenths = 0;
                            rounding = 0;
                        }
                    }
                }
            }
            let up = if inexact == HUMAN_ROUND_TO_NEAREST {
                5 < tenths + u64::from(0 < rounding + (amt & 1))
            } else {
                inexact == HUMAN_CEILING && 0 < tenths + rounding
            };
            if up {
                amt += 1;
                if opts & HUMAN_AUTOSCALE != 0 && amt == base && exponent < exponent_max {
                    exponent += 1;
                    if opts & HUMAN_SUPPRESS_POINT_ZERO == 0 {
                        point = ".0".into();
                    }
                    amt = 1;
                }
            }
            digits = format!("{}{point}", group(amt, opts));
        }
        None => {
            let damt = n as f64 * (from as f64 / to as f64);
            // `adjust_value`; `sprintf` does the rest of the rounding.
            let adjust = |v: f64| -> f64 {
                if inexact != HUMAN_ROUND_TO_NEAREST && v < u64::MAX as f64 {
                    let u = v as u64;
                    u as f64 + if inexact == HUMAN_CEILING && (u as f64) != v { 1.0 } else { 0.0 }
                } else {
                    v
                }
            };
            if opts & HUMAN_AUTOSCALE == 0 {
                digits.push_str(&format!("{:.0}", adjust(damt)));
            } else {
                let mut e = 1.0f64;
                exponent = 0;
                loop {
                    e *= base as f64;
                    exponent += 1;
                    if !(e * base as f64 <= damt && exponent < exponent_max) {
                        break;
                    }
                }
                let v = damt / e;
                let one = format!("{:.1}", adjust(v));
                if 1 + 2 + usize::from(opts & HUMAN_BASE_1024 == 0) < one.len()
                    || (opts & HUMAN_SUPPRESS_POINT_ZERO != 0 && one.ends_with('0'))
                {
                    digits.push_str(&format!("{:.0}", adjust(v * 10.0) / 10.0));
                } else {
                    digits.push_str(&one);
                }
            }
        }
    }
    if opts & HUMAN_SI != 0 {
        if exponent < 0 {
            exponent = 0;
            let mut power = 1u64;
            while power < to {
                exponent += 1;
                if exponent == exponent_max {
                    break;
                }
                power = power.saturating_mul(base);
            }
        }
        if (exponent != 0 || opts & HUMAN_B != 0) && opts & HUMAN_SPACE_BEFORE_UNIT != 0 {
            digits.push(' ');
        }
        if exponent != 0 {
            digits.push(if opts & HUMAN_BASE_1024 == 0 && exponent == 1 { 'k' } else { char::from(POWER_LETTER[exponent as usize]) });
        }
        if opts & HUMAN_B != 0 {
            if opts & HUMAN_BASE_1024 != 0 && exponent != 0 {
                digits.push('i');
            }
            digits.push('B');
        }
    }
    digits
}

/// The digits of `n`; grouping has no separator in the C locale.
fn group(n: u64, _opts: u32) -> String {
    n.to_string()
}

/// `human_options`: the options and block size `spec` gives; `None` if it
/// is not one.
fn human_options(spec: &str) -> Option<(u32, u64)> {
    let mut opts = 0;
    let mut spec = spec;
    if let Some(rest) = spec.strip_prefix('\'') {
        opts |= HUMAN_GROUP_DIGITS;
        spec = rest;
    }
    if let Ok(found) = argmatch("", spec, &[("human-readable", 0u8), ("si", 1u8)]) {
        let o = if found == 0 { HUMAN_AUTOSCALE | HUMAN_SI | HUMAN_BASE_1024 } else { HUMAN_AUTOSCALE | HUMAN_SI };
        return Some((opts | o, 1));
    }
    let digits = spec.bytes().take_while(u8::is_ascii_digit).count();
    let suffix = &spec[digits..];
    if suffix.starts_with(['b', 'c', 'w', 'r', 'R', 'q', 'Q']) {
        return None;
    }
    let size = crate::count::size(spec)?;
    // A unit with no number ("K") prints its letter; "1K" does not.
    if digits == 0 && !suffix.is_empty() {
        opts |= HUMAN_SI;
        if suffix.ends_with('B') {
            opts |= HUMAN_B;
        }
        if !suffix.ends_with('B') || suffix.ends_with("iB") {
            opts |= HUMAN_BASE_1024;
        }
    }
    (size != 0).then_some((opts, size))
}

// ---- options ----

struct Options {
    format: Format,
    sort: SortType,
    time: TimeType,
    reverse: bool,
    dirs_first: bool,
    ignore_mode: IgnoreMode,
    ignore: Vec<String>,
    hide: Vec<String>,
    immediate_dirs: bool,
    recursive: bool,
    indicator: Indicator,
    deref: Deref,
    print_inode: bool,
    print_block_size: bool,
    print_owner: bool,
    print_group: bool,
    print_author: bool,
    print_scontext: bool,
    numeric_ids: bool,
    human_opts: u32,
    block_size: u64,
    file_human_opts: u32,
    file_block_size: u64,
    line_length: usize,
    tabsize: usize,
    style: Style,
    /// What a character is where every one that cannot be printed is shown as `?`.
    qmark_all: Option<Chars>,
    qmark_newline: bool,
    align_quotes: bool,
    filename_too: [bool; 256],
    dirname_too: [bool; 256],
    eol: u8,
    time_formats: [String; 2],
}

enum Stop {
    Help,
    Version,
    /// A message, then the usage hint; exit status 2.
    Usage(String),
    /// A bad option argument (`XARGMATCH`), then the usage hint; status 1.
    BadArgument(String),
    /// A message without the hint.
    Fatal(String),
}

/// Reads the options and the names. @param args: the arguments; @param env: gives an exported variable; @param chars: what a character is.
fn parse(args: &[String], env: &dyn Fn(&str) -> Option<String>, chars: Chars) -> Result<(Options, Vec<String>), Stop> {
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut format_opt: Option<Format> = None;
    let mut sort_opt: Option<SortType> = None;
    let mut quoting_opt: Option<Style> = None;
    let mut hide_control: Option<bool> = None;
    let mut tabsize_opt: Option<usize> = None;
    let mut width_opt: Option<usize> = None;
    let mut time_style: Option<String> = None;
    let mut kibibytes = false;
    let mut explicit_time = false;
    let mut human_set: Option<(u32, u64)> = None;
    let mut o = Options {
        format: Format::OnePerLine,
        sort: SortType::Name,
        time: TimeType::Mtime,
        reverse: false,
        dirs_first: false,
        ignore_mode: IgnoreMode::Default,
        ignore: Vec::new(),
        hide: Vec::new(),
        immediate_dirs: false,
        recursive: false,
        indicator: Indicator::None,
        deref: Deref::Undefined,
        print_inode: false,
        print_block_size: false,
        print_owner: true,
        print_group: true,
        print_author: false,
        print_scontext: false,
        numeric_ids: false,
        human_opts: 0,
        block_size: 0,
        file_human_opts: 0,
        file_block_size: 1,
        line_length: 80,
        tabsize: 8,
        style: Style::Literal,
        qmark_all: None,
        qmark_newline: false,
        align_quotes: false,
        filename_too: [false; 256],
        dirname_too: [false; 256],
        eol: b'\n',
        time_formats: [String::new(), String::new()],
    };
    let mut files = Vec::new();
    for item in scan(&arg_refs, &SPEC) {
        let item = item.map_err(Stop::Usage)?;
        let value = |v: Option<String>| v.unwrap_or_default();
        match item {
            Item::Operand(name) => files.push(name),
            Item::Short('a', _) | Item::Long("all", _) => o.ignore_mode = IgnoreMode::Minimal,
            Item::Short('b', _) | Item::Long("escape", _) => quoting_opt = Some(Style::Escape),
            Item::Short('c', _) => {
                o.time = TimeType::Ctime;
                explicit_time = true;
            }
            Item::Short('d', _) | Item::Long("directory", _) => o.immediate_dirs = true,
            Item::Short('f', _) => {
                o.ignore_mode = IgnoreMode::Minimal;
                sort_opt = Some(SortType::None);
            }
            Item::Long("file-type", _) => o.indicator = Indicator::FileType,
            Item::Short('g', _) => {
                format_opt = Some(Format::Long);
                o.print_owner = false;
            }
            Item::Short('h', _) | Item::Long("human-readable", _) => {
                human_set = Some((HUMAN_AUTOSCALE | HUMAN_SI | HUMAN_BASE_1024, 1));
            }
            Item::Short('i', _) | Item::Long("inode", _) => o.print_inode = true,
            Item::Short('k', _) | Item::Long("kibibytes", _) => kibibytes = true,
            Item::Short('l', _) => format_opt = Some(Format::Long),
            Item::Short('m', _) => format_opt = Some(Format::Commas),
            Item::Short('n', _) | Item::Long("numeric-uid-gid", _) => {
                o.numeric_ids = true;
                format_opt = Some(Format::Long);
            }
            Item::Short('o', _) => {
                format_opt = Some(Format::Long);
                o.print_group = false;
            }
            Item::Short('p', _) => o.indicator = Indicator::Slash,
            Item::Short('q', _) | Item::Long("hide-control-chars", _) => hide_control = Some(true),
            Item::Short('r', _) | Item::Long("reverse", _) => o.reverse = true,
            Item::Short('s', _) | Item::Long("size", _) => o.print_block_size = true,
            Item::Short('t', _) => sort_opt = Some(SortType::Time),
            Item::Short('u', _) => {
                o.time = TimeType::Atime;
                explicit_time = true;
            }
            Item::Short('v', _) => sort_opt = Some(SortType::Version),
            Item::Short('w', v) | Item::Long("width", v) => {
                let v = value(v);
                width_opt = Some(line_length(&v).ok_or_else(|| Stop::Fatal(format!("invalid line width: {}", quote_arg(&v))))?);
            }
            Item::Short('x', _) => format_opt = Some(Format::Horizontal),
            Item::Short('A', _) | Item::Long("almost-all", _) => o.ignore_mode = IgnoreMode::DotAndDotDot,
            Item::Short('B', _) | Item::Long("ignore-backups", _) => {
                o.ignore.push("*~".into());
                o.ignore.push(".*~".into());
            }
            Item::Short('C', _) => format_opt = Some(Format::ManyPerLine),
            Item::Short('D', _) | Item::Long("dired", _) => format_opt = Some(Format::Long),
            Item::Short('F', _) => o.indicator = Indicator::Classify,
            Item::Long("classify", v) => {
                let when = match v {
                    Some(v) => argmatch("--classify", &v, WHENS).map_err(Stop::BadArgument)?,
                    None => When::Always,
                };
                if when == When::Always {
                    o.indicator = Indicator::Classify;
                }
            }
            Item::Short('G', _) | Item::Long("no-group", _) => o.print_group = false,
            Item::Short('H', _) | Item::Long("dereference-command-line", _) => o.deref = Deref::CommandLineArguments,
            Item::Long("dereference-command-line-symlink-to-dir", _) => o.deref = Deref::CommandLineSymlinkToDir,
            Item::Short('I', v) | Item::Long("ignore", v) => o.ignore.push(value(v)),
            Item::Short('L', _) | Item::Long("dereference", _) => o.deref = Deref::Always,
            Item::Short('N', _) | Item::Long("literal", _) => quoting_opt = Some(Style::Literal),
            Item::Short('Q', _) | Item::Long("quote-name", _) => quoting_opt = Some(Style::C),
            Item::Short('R', _) | Item::Long("recursive", _) => o.recursive = true,
            Item::Short('S', _) => sort_opt = Some(SortType::Size),
            Item::Short('T', v) | Item::Long("tabsize", v) => {
                let v = value(v);
                tabsize_opt = Some(plain_number(&v).ok_or_else(|| Stop::Fatal(format!("invalid tab size: {}", quote_arg(&v))))?);
            }
            Item::Short('U', _) => sort_opt = Some(SortType::None),
            Item::Short('X', _) => sort_opt = Some(SortType::Extension),
            Item::Short('1', _) => {
                if format_opt != Some(Format::Long) {
                    format_opt = Some(Format::OnePerLine);
                }
            }
            Item::Long("author", _) => o.print_author = true,
            Item::Long("hide", v) => o.hide.push(value(v)),
            Item::Long("sort", v) => sort_opt = Some(argmatch("--sort", &value(v), SORTS).map_err(Stop::BadArgument)?),
            Item::Long("group-directories-first", _) => o.dirs_first = true,
            Item::Long("time", v) => {
                o.time = argmatch("--time", &value(v), TIMES).map_err(Stop::BadArgument)?;
                explicit_time = true;
            }
            Item::Long("format", v) => format_opt = Some(argmatch("--format", &value(v), FORMATS).map_err(Stop::BadArgument)?),
            Item::Long("full-time", _) => {
                format_opt = Some(Format::Long);
                time_style = Some("full-iso".into());
            }
            Item::Long(name @ ("color" | "hyperlink"), Some(v)) => {
                argmatch(&format!("--{name}"), &v, WHENS).map_err(Stop::BadArgument)?;
            }
            Item::Long("color" | "hyperlink", None) => {}
            Item::Long("indicator-style", v) => {
                o.indicator = argmatch("--indicator-style", &value(v), INDICATORS).map_err(Stop::BadArgument)?;
            }
            Item::Long("quoting-style", v) => {
                quoting_opt = Some(argmatch("--quoting-style", &value(v), STYLES).map_err(Stop::BadArgument)?)
            }
            Item::Long("time-style", v) => time_style = Some(value(v)),
            Item::Long("show-control-chars", _) => hide_control = Some(false),
            Item::Long("block-size", v) => {
                let v = value(v);
                let set = human_options(&v).ok_or_else(|| Stop::Fatal(format!("invalid --block-size argument {}", quote_arg(&v))))?;
                o.human_opts = set.0;
                o.block_size = set.1;
                o.file_human_opts = set.0;
                o.file_block_size = set.1;
            }
            Item::Long("si", _) => human_set = Some((HUMAN_AUTOSCALE | HUMAN_SI, 1)),
            Item::Short('Z', _) | Item::Long("context", _) => o.print_scontext = true,
            Item::Long("zero", _) => {
                o.eol = 0;
                hide_control = Some(false);
                if format_opt != Some(Format::Long) {
                    format_opt = Some(Format::OnePerLine);
                }
                quoting_opt = Some(Style::Literal);
            }
            Item::Long("help", _) => return Err(Stop::Help),
            Item::Long("version", _) => return Err(Stop::Version),
            other => unreachable!("{other:?} is in SPEC but not handled"),
        }
        if let Some((opts, size)) = human_set.take() {
            o.human_opts = opts;
            o.block_size = size;
            o.file_human_opts = opts;
            o.file_block_size = size;
        }
    }
    if o.block_size == 0 {
        let ls_block_size = env("LS_BLOCK_SIZE");
        let from_env = ls_block_size.clone().or_else(|| env("BLOCK_SIZE")).or_else(|| env("BLOCKSIZE"));
        let (opts, size) =
            from_env.as_deref().and_then(human_options).unwrap_or((0, if env("POSIXLY_CORRECT").is_some() { 512 } else { 1024 }));
        o.human_opts = opts;
        o.block_size = size;
        if ls_block_size.is_some() || env("BLOCK_SIZE").is_some() {
            o.file_human_opts = opts;
            o.file_block_size = size;
        }
        if kibibytes {
            o.human_opts = 0;
            o.block_size = 1024;
        }
    }
    o.format = format_opt.unwrap_or(Format::OnePerLine);
    let needs_width = matches!(o.format, Format::ManyPerLine | Format::Horizontal | Format::Commas);
    let mut linelen = width_opt;
    if needs_width
        && linelen.is_none()
        && let Some(p) = env("COLUMNS").filter(|p| !p.is_empty())
    {
        linelen = line_length(&p);
    }
    o.line_length = linelen.unwrap_or(80);
    if needs_width {
        o.tabsize = match tabsize_opt {
            Some(t) => t,
            None => env("TABSIZE").and_then(|p| plain_number(&p)).unwrap_or(8),
        };
    }
    let hide = hide_control;
    o.qmark_all = (hide == Some(true)).then_some(chars);
    o.qmark_newline = hide != Some(false)
        && o.eol == b'\n'
        && ((o.line_length != 0 && matches!(o.format, Format::Commas | Format::ManyPerLine | Format::Horizontal))
            || matches!(o.format, Format::OnePerLine | Format::Long));
    o.style = quoting_opt
        .or_else(|| env("QUOTING_STYLE").and_then(|s| STYLES.iter().find(|(n, _)| *n == s).map(|&(_, st)| st)))
        .unwrap_or(Style::Literal);
    let qs = o.style;
    o.align_quotes = (o.format == Format::Long || (matches!(o.format, Format::ManyPerLine | Format::Horizontal) && o.line_length != 0))
        && matches!(qs, Style::Shell | Style::ShellEscape | Style::CMaybe);
    if qs == Style::Escape {
        o.filename_too[usize::from(b' ')] = true;
    }
    if o.indicator >= Indicator::FileType {
        // As GNU indexes it: `--file-type` quotes all five, `-F` the last four.
        let chars: &[u8] = if o.indicator == Indicator::FileType { b"*=>@|" } else { b"=>@|" };
        for &c in chars {
            o.filename_too[usize::from(c)] = true;
        }
    }
    if o.format == Format::Commas && matches!(qs, Style::Shell | Style::ShellEscape | Style::CMaybe | Style::Escape) {
        o.filename_too[usize::from(b',')] = true;
    }
    o.dirname_too[usize::from(b':')] = true;
    o.sort = match sort_opt {
        Some(s) => s,
        None if o.format != Format::Long && explicit_time => SortType::Time,
        None => SortType::Name,
    };
    if o.format == Format::Long {
        let mut style = time_style.or_else(|| env("TIME_STYLE")).unwrap_or_else(|| "locale".into());
        if style.starts_with("posix-") {
            // The C locale is not a "hard" one: GNU keeps the default formats.
            style = "locale".into();
        }
        if let Some(custom) = style.strip_prefix('+') {
            let (first, second) = match custom.split_once('\n') {
                Some((a, b)) => {
                    if b.contains('\n') {
                        return Err(Stop::Fatal(format!("invalid time style format {}", quote_arg(custom))));
                    }
                    (a.to_owned(), b.to_owned())
                }
                None => (custom.to_owned(), custom.to_owned()),
            };
            o.time_formats = [first, second];
        } else {
            let styles: &[(&str, u8)] = &[("full-iso", 0), ("long-iso", 1), ("iso", 2), ("locale", 3)];
            // `x_timestyle_match`: the valid list names the prefix and `+FORMAT`.
            let found = argmatch("time style", &style, styles).map_err(|e| {
                let problem = e.split(' ').next().unwrap_or("invalid");
                let mut message = format!("{problem} argument '{style}' for 'time style'\nValid arguments are:");
                for (name, _) in styles {
                    message.push_str(&format!("\n  - [posix-]{name}"));
                }
                message.push_str("\n  - +FORMAT (e.g., +%H:%M) for a 'date'-style format");
                Stop::Usage(message)
            })?;
            o.time_formats = match found {
                0 => ["%Y-%m-%d %H:%M:%S.%N %z".into(), "%Y-%m-%d %H:%M:%S.%N %z".into()],
                1 => ["%Y-%m-%d %H:%M".into(), "%Y-%m-%d %H:%M".into()],
                2 => ["%Y-%m-%d ".into(), "%m-%d %H:%M".into()],
                _ => ["%b %e  %Y".into(), "%b %e %H:%M".into()],
            };
        }
    }
    // As GNU's `main` settles it.
    if o.deref == Deref::Undefined {
        o.deref = if o.immediate_dirs || o.indicator == Indicator::Classify || o.format == Format::Long {
            Deref::Never
        } else {
            Deref::CommandLineSymlinkToDir
        };
    }
    Ok((o, files))
}

/// `quote`: GNU's quoting of an argument in a message.
/// @param text: it.
fn quote_arg(text: &str) -> String {
    crate::builtin_io::gnu_quote(text)
}

/// `decode_line_length`.
fn line_length(spec: &str) -> Option<usize> {
    let n = plain_number(spec)?;
    Some(n)
}

/// A decimal number with nothing after it.
fn plain_number(spec: &str) -> Option<usize> {
    let spec = spec.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let spec = spec.strip_prefix('+').unwrap_or(spec);
    if spec.is_empty() || !spec.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(spec.parse::<usize>().unwrap_or(usize::MAX))
}

// ---- files ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FileType {
    Unknown,
    Normal,
    Directory,
    ArgDirectory,
    Symlink,
    Fifo,
    Socket,
    CharDevice,
    BlockDevice,
}

/// What `stat` gives for one file (also read by `find`).
#[derive(Clone, Default, Debug)]
pub(crate) struct Stat {
    pub(crate) is_dir: bool,
    pub(crate) is_symlink: bool,
    pub(crate) readonly: bool,
    pub(crate) size: u64,
    pub(crate) blocks: u64,
    pub(crate) nlink: u64,
    pub(crate) ino: u64,
    pub(crate) dev: u64,
    /// The device a device file stands for; 0 for other files.
    pub(crate) rdev: u64,
    /// The size to read and write the file by, or 0 where it is not known.
    pub(crate) io_size: u64,
    pub(crate) mtime: Option<SystemTime>,
    pub(crate) atime: Option<SystemTime>,
    pub(crate) ctime: Option<SystemTime>,
    pub(crate) btime: Option<SystemTime>,
    pub(crate) owner: Option<Arc<str>>,
    pub(crate) group: Option<Arc<str>>,
    pub(crate) owner_id: u64,
    pub(crate) group_id: u64,
    /// The file system's mode (`st_mode`) on Unix; `None` on Windows, which
    /// has none (see [`Stat::mode_bits`]).
    pub(crate) mode: Option<u32>,
}

impl Stat {
    /// The mode: the file system's on Unix; on Windows made as Git Bash makes
    /// it from the type and the read-only attribute, executable for a
    /// directory or when `exec` (the name runs as a program).
    pub(crate) fn mode_bits(&self, exec: bool) -> u32 {
        if let Some(m) = self.mode {
            return m;
        }
        if self.is_symlink {
            return S_IFLNK | 0o777;
        }
        let kind = if self.is_dir { S_IFDIR } else { S_IFREG };
        let base = if self.readonly { 0o444 } else { 0o644 };
        kind | if self.is_dir || exec { base | 0o111 } else { base }
    }

    /// What kind of file it is.
    fn file_type(&self) -> FileType {
        match self.mode {
            Some(mode) => match mode & S_IFMT {
                S_IFREG => FileType::Normal,
                S_IFDIR => FileType::Directory,
                S_IFLNK => FileType::Symlink,
                S_IFIFO => FileType::Fifo,
                S_IFSOCK => FileType::Socket,
                S_IFCHR => FileType::CharDevice,
                S_IFBLK => FileType::BlockDevice,
                _ => FileType::Unknown,
            },
            None if self.is_symlink => FileType::Symlink,
            None if self.is_dir => FileType::Directory,
            None => FileType::Normal,
        }
    }

    /// The major and minor number of the device a device file stands for.
    pub(crate) fn device(&self) -> Option<(u64, u64)> {
        let kind = self.mode? & 0o170_000;
        matches!(kind, S_IFCHR | S_IFBLK).then(|| device_numbers(self.rdev))
    }
}

/// The major and minor number of device `dev`.
/// @param dev: as `stat` gives it.
pub(crate) fn device_numbers(dev: u64) -> (u64, u64) {
    #[cfg(target_os = "linux")]
    return (u64::from(libc::major(dev)), u64::from(libc::minor(dev)));
    #[cfg(not(target_os = "linux"))]
    (dev >> 32, dev & 0xffff_ffff)
}

struct FileInfo {
    /// The name as given or as read, in the shell's raw-byte form.
    name: String,
    /// Its bytes, where they are not the name's own.
    odd: Option<Box<[u8]>>,
    /// What the file system says of it, where that was asked for and answered.
    stat: Option<Box<Stat>>,
    filetype: FileType,
    access: Access,
    context: Option<Box<str>>,
    link: Option<Box<Link>>,
    quoted: i8,
    width: usize,
}

/// Where a symbolic link leads.
struct Link {
    text: Vec<u8>,
    /// The file there, where that was asked for and there is one.
    target: Option<Stat>,
}

/// The folder a file is read from.
#[derive(Clone, Copy)]
struct Folder<'a> {
    /// As it is written.
    name: &'a str,
    path: &'a Path,
}

impl FileInfo {
    /// Its name as the file system has it, for sorting and printing.
    fn bytes(&self) -> &[u8] {
        self.odd.as_deref().unwrap_or(self.name.as_bytes())
    }

    fn is_directory(&self) -> bool {
        matches!(self.filetype, FileType::Directory | FileType::ArgDirectory)
    }

    fn is_linked_directory(&self) -> bool {
        self.is_directory() || self.link.as_ref().and_then(|link| link.target.as_ref()).is_some_and(|target| target.is_dir)
    }

    /// Whether the file is known to run as a program: its execute bits where the file
    /// system has a mode, else its name.
    fn is_program(&self) -> bool {
        self.stat.as_ref().is_some_and(|stat| is_program(stat, self.bytes()))
    }
}

/// Whether a file runs as a program. @param stat: its status. @param name: its name.
fn is_program(stat: &Stat, name: &[u8]) -> bool {
    stat.mode.map_or_else(|| exec_extension(name), |m| m & 0o111 != 0)
}

/// A Windows file name that runs as a program, as Cygwin reads it.
pub(crate) fn exec_extension(name: &[u8]) -> bool {
    let lower = name.to_ascii_lowercase();
    [&b".exe"[..], b".com", b".bat", b".cmd"].iter().any(|ext| lower.ends_with(ext))
}

struct Pending {
    name: Option<String>,
    realname: Option<String>,
    command_line_arg: bool,
}

struct Lister<'a, W: Write, E: Write> {
    o: &'a Options,
    out: W,
    err: E,
    status: u8,
    files: Vec<FileInfo>,
    /// Directories still to list, the next on top.
    pending: Vec<Pending>,
    some_quoted: bool,
    widths: Widths,
    print_dir_name: bool,
    first_dir: bool,
    active: HashSet<(u64, u64)>,
    active_stack: Vec<(u64, u64)>,
    places: Places,
    now: std::cell::Cell<SystemTime>,
    tz: jiff::tz::TimeZone,
    #[cfg(target_os = "linux")]
    marks: access::Reader,
}

#[derive(Default)]
struct Widths {
    block_size: usize,
    nlink: usize,
    owner: usize,
    group: usize,
    author: usize,
    file_size: usize,
    major: usize,
    minor: usize,
    inode: usize,
    scontext: usize,
    /// Whether any file has a mark behind its mode.
    marks: bool,
}

/// Adds a text at the end of the room for it. @param line: what to add it to. @param text: the text. @param width: the room.
fn push_right(line: &mut Vec<u8>, text: &str, width: usize) {
    line.extend(std::iter::repeat_n(b' ', width.saturating_sub(text.len())));
    line.extend_from_slice(text.as_bytes());
}

/// How many digits a number has. @param n: the number.
fn digits(n: u64) -> usize {
    n.checked_ilog10().map_or(1, |more| more as usize + 1)
}

/// The name of an entry of a folder in the shell's form, and its bytes where they differ. @param name: the name as the system gives it.
#[cfg(unix)]
fn entry_name(name: OsString) -> (String, Option<Box<[u8]>>) {
    use std::os::unix::ffi::OsStringExt;
    let bytes = name.into_vec();
    let bytes = match String::from_utf8(bytes) {
        Ok(name) if name.is_ascii() => return (name, None),
        Ok(name) => name.into_bytes(),
        Err(err) => err.into_bytes(),
    };
    let name = rawbytes::decode(&bytes);
    let is_odd = name.as_bytes() != bytes;
    (name, is_odd.then(|| bytes.into_boxed_slice()))
}

/// The name of an entry of a folder. @param name: the name as the system gives it.
#[cfg(windows)]
fn entry_name(name: OsString) -> (String, Option<Box<[u8]>>) {
    (name.to_string_lossy().into_owned(), None)
}

/// The kind of a file as its folder gives it. @param kind: the kind.
fn entry_type(kind: std::fs::FileType) -> FileType {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if kind.is_fifo() {
            return FileType::Fifo;
        }
        if kind.is_socket() {
            return FileType::Socket;
        }
        if kind.is_char_device() {
            return FileType::CharDevice;
        }
        if kind.is_block_device() {
            return FileType::BlockDevice;
        }
    }
    if kind.is_symlink() {
        FileType::Symlink
    } else if kind.is_dir() {
        FileType::Directory
    } else {
        FileType::Normal
    }
}

/// The text of a symbolic link. @param text: as the system gives it.
#[cfg(unix)]
fn link_text(text: PathBuf) -> Vec<u8> {
    use std::os::unix::ffi::OsStringExt;
    text.into_os_string().into_vec()
}

/// The text of a symbolic link, with `/`. @param text: as the system gives it.
#[cfg(windows)]
fn link_text(text: PathBuf) -> Vec<u8> {
    text.to_string_lossy().replace('\\', "/").into_bytes()
}

/// The path of a file in a folder. @param folder: the folder. @param name: the file's name. @param odd: its bytes, where they differ.
fn path_inside(folder: &Path, name: &str, odd: Option<&[u8]>) -> PathBuf {
    #[cfg(unix)]
    if let Some(odd) = odd {
        use std::os::unix::ffi::OsStrExt;
        return folder.join(std::ffi::OsStr::from_bytes(odd));
    }
    #[cfg(windows)]
    debug_assert!(odd.is_none(), "a folder read on Windows gives names that are text");
    folder.join(name)
}

/// Whether a name is of a link that leads nowhere, or round in a circle. @param err: what reading what it leads to failed with.
fn leads_nowhere(err: &io::Error) -> bool {
    is_link_loop(err) || err.kind() == io::ErrorKind::NotFound
}

impl<W: Write, E: Write> Lister<'_, W, E> {
    /// @param name: a path as written.
    fn path(&self, name: &str) -> PathBuf {
        self.places.path(name, cfg!(windows) || matches!(self.o.deref, Deref::Always | Deref::CommandLineArguments))
    }

    /// Reports `message` after the output so far.
    fn fail(&mut self, serious: bool, message: String) {
        self.warn(&message);
        self.set_status(serious);
    }

    fn warn(&mut self, message: &str) {
        let _ = self.out.flush();
        let _ = writeln!(self.err, "ls: {message}");
    }

    fn set_status(&mut self, serious: bool) {
        if serious {
            self.status = FAILURE;
        } else if self.status == 0 {
            self.status = MINOR;
        }
    }

    fn clear_files(&mut self) {
        self.files.clear();
        self.some_quoted = false;
        self.widths = Widths::default();
    }

    fn queue_directory(&mut self, name: Option<String>, realname: Option<String>, command_line_arg: bool) {
        self.pending.push(Pending { name, realname, command_line_arg });
    }

    /// `gobble_file`: adds a file to the table; returns its blocks.
    /// @param name: its name. @param odd: the name's bytes, where they differ. @param ftype: its type, where known. @param folder: the folder it was read from; none for a file that the command line names.
    fn gobble_file(&mut self, name: String, odd: Option<Box<[u8]>>, mut ftype: FileType, folder: Option<Folder<'_>>) -> u64 {
        let o = self.o;
        let command_line_arg = folder.is_none();
        let mut f =
            FileInfo { name, odd, stat: None, filetype: ftype, access: Access::Mode, context: None, link: None, quoted: -1, width: 0 };
        if !self.some_quoted && o.align_quotes {
            f.quoted = i8::from(needs_quoting(f.bytes(), o));
            if f.quoted != 0 {
                self.some_quoted = true;
            }
        }
        let is_long = o.format == Format::Long;
        let format_needs_stat = matches!(o.sort, SortType::Time | SortType::Size) || is_long || o.print_block_size;
        let format_needs_type = !format_needs_stat && (o.recursive || o.dirs_first || o.indicator != Indicator::None || o.print_scontext);
        let check_stat = command_line_arg
            || format_needs_stat
            || (format_needs_type && ftype == FileType::Unknown)
            || ((o.print_inode || format_needs_type)
                && matches!(ftype, FileType::Symlink | FileType::Unknown)
                && (o.deref == Deref::Always || o.dirs_first))
            || o.print_inode
            || (matches!(ftype, FileType::Normal | FileType::Unknown) && o.indicator == Indicator::Classify);
        let needs_link = is_long || o.dirs_first;
        let path = match folder {
            _ if !(check_stat || o.print_scontext || (needs_link && ftype == FileType::Symlink)) => PathBuf::new(),
            Some(folder) => path_inside(folder.path, &f.name, f.odd.as_deref()),
            None => self.path(&f.name),
        };
        // @param f: the file.
        let full_name = |f: &FileInfo| match folder {
            Some(folder) if !f.name.starts_with('/') => attach(folder.name, &f.name),
            _ => f.name.clone(),
        };
        let need_owner = is_long && (o.print_owner || o.print_group || o.print_author);
        let mut follows = o.deref == Deref::Always;
        if check_stat {
            let result = match o.deref {
                Deref::Always => win::stat(&path, true, need_owner),
                Deref::CommandLineArguments | Deref::CommandLineSymlinkToDir if command_line_arg => {
                    let there = win::stat(&path, true, need_owner);
                    let need_lstat = o.deref == Deref::CommandLineSymlinkToDir
                        && match &there {
                            Err(e) => leads_nowhere(e),
                            Ok(stat) => !stat.is_dir,
                        };
                    follows = !need_lstat;
                    if need_lstat { win::stat(&path, false, need_owner) } else { there }
                }
                _ => win::stat(&path, false, need_owner),
            };
            match result {
                Err(e) => {
                    let ignorable = e.kind() == io::ErrorKind::NotFound;
                    if !command_line_arg && ignorable {
                        let dangling =
                            follows && matches!(ftype, FileType::Symlink | FileType::Unknown) && win::stat(&path, false, false).is_ok();
                        if !dangling {
                            return 0;
                        }
                    }
                    let shown = quoteaf(&full_name(&f));
                    self.fail(command_line_arg, format!("cannot access {shown}: {}", os_error_text(&e)));
                    if !command_line_arg {
                        self.files.push(f);
                    }
                    return 0;
                }
                Ok(stat) => {
                    ftype = stat.file_type();
                    f.filetype = ftype;
                    f.stat = Some(Box::new(stat));
                }
            }
        }
        if ftype == FileType::Directory && command_line_arg && !o.immediate_dirs {
            ftype = FileType::ArgDirectory;
            f.filetype = ftype;
        }
        #[cfg(target_os = "linux")]
        if is_long || o.print_scontext {
            let dev = f.stat.as_ref().map(|stat| stat.dev);
            match self.marks.read(&path, dev, follows, f.is_directory()) {
                Ok((access, context)) => {
                    f.access = access;
                    f.context = context.map(String::into_boxed_str);
                    self.widths.marks |= access != Access::Mode;
                }
                Err(e) => self.warn(&format!("{}: {}", quotef(&full_name(&f)), os_error_text(&e))),
            }
        }
        if ftype == FileType::Symlink && needs_link {
            match std::fs::read_link(&path) {
                Ok(text) => {
                    let text = link_text(text);
                    if f.quoted == 0 && needs_quoting(&text, o) {
                        f.quoted = -1;
                    }
                    let needs_target = o.dirs_first || matches!(o.indicator, Indicator::FileType | Indicator::Classify);
                    let target = if needs_target { win::stat(&path, true, false).ok() } else { None };
                    f.link = Some(Box::new(Link { text, target }));
                }
                Err(e) if !command_line_arg && e.kind() == io::ErrorKind::NotFound => return 0,
                Err(e) => {
                    let shown = quoteaf(&full_name(&f));
                    self.fail(command_line_arg, format!("cannot read symbolic link {shown}: {}", os_error_text(&e)));
                }
            }
        }
        let blocks = f.stat.as_ref().map_or(0, |stat| stat.blocks);
        if o.print_block_size {
            let len = human(blocks, o.human_opts, 512, o.block_size).len();
            self.widths.block_size = self.widths.block_size.max(len);
        }
        if is_long {
            self.widen(&f);
        }
        if o.print_inode {
            self.widths.inode = self.widths.inode.max(format_inode(&f).len());
        }
        if o.print_scontext {
            self.widths.scontext = self.widths.scontext.max(context(&f).len());
        }
        self.files.push(f);
        blocks
    }

    /// Makes the columns of the long format wide enough for a file. @param f: the file.
    fn widen(&mut self, f: &FileInfo) {
        let o = self.o;
        let widths = &mut self.widths;
        if o.print_owner {
            widths.owner = widths.owner.max(owner_width(f, true, o));
        }
        if o.print_group {
            widths.group = widths.group.max(owner_width(f, false, o));
        }
        if o.print_author {
            widths.author = widths.author.max(owner_width(f, true, o));
        }
        let Some(stat) = f.stat.as_deref() else { return };
        widths.nlink = widths.nlink.max(digits(stat.nlink));
        let width = if let Some((major, minor)) = stat.device() {
            widths.major = widths.major.max(digits(major));
            widths.minor = widths.minor.max(digits(minor));
            widths.major + 2 + widths.minor
        } else {
            human(stat.size, o.file_human_opts, 1, o.file_block_size).len()
        };
        widths.file_size = widths.file_size.max(width);
    }

    /// `print_dir`. @param name: the folder. @param realname: what it is shown as, if not so. @param command_line_arg: whether the command line names it.
    fn print_dir(&mut self, name: &str, realname: Option<&str>, command_line_arg: bool) -> io::Result<()> {
        crate::stop::check();
        let o = self.o;
        let path = self.path(name);
        let entries = match std::fs::read_dir(&path) {
            Ok(rd) => rd,
            Err(e) => {
                let e = dir_error(&path, e);
                self.fail(command_line_arg, format!("cannot open directory {}: {}", quoteaf(name), os_error_text(&e)));
                return Ok(());
            }
        };
        if o.recursive {
            match win::stat(&path, true, false) {
                Ok(s) => {
                    let key = (s.dev, s.ino);
                    if s.ino != 0 && !self.active.insert(key) {
                        self.fail(true, format!("{}: not listing already-listed directory", quotef(name)));
                        return Ok(());
                    }
                    self.active_stack.push(key);
                }
                Err(e) => {
                    if e.kind() != io::ErrorKind::NotFound {
                        self.fail(
                            command_line_arg,
                            format!("cannot determine device and inode of {}: {}", quoteaf(name), os_error_text(&e)),
                        );
                    }
                    return Ok(());
                }
            }
        }
        self.clear_files();
        if o.recursive || self.print_dir_name {
            if !self.first_dir {
                self.out.write_all(b"\n")?;
            }
            self.first_dir = false;
            let shown = realname.unwrap_or(name);
            let mut line = Vec::new();
            self.add_name(&mut line, &rawbytes::encode(shown), &o.dirname_too, -1, true);
            line.extend_from_slice(b":\n");
            self.out.write_all(&line)?;
        }
        let mut total_blocks = 0u64;
        let mut names: Vec<(OsString, FileType)> = Vec::new();
        if o.ignore_mode == IgnoreMode::Minimal {
            names.push((".".into(), FileType::Directory));
            names.push(("..".into(), FileType::Directory));
        }
        for entry in entries {
            match entry {
                Ok(entry) => {
                    let ftype = entry.file_type().map_or(FileType::Unknown, entry_type);
                    names.push((entry.file_name(), ftype));
                }
                Err(e) => {
                    self.fail(command_line_arg, format!("reading directory {}: {}", quoteaf(name), os_error_text(&e)));
                    break;
                }
            }
        }
        let folder = Folder { name, path: &path };
        for (entry, ftype) in names {
            if !self.file_ignored(entry.as_encoded_bytes()) {
                let (entry, odd) = entry_name(entry);
                total_blocks += self.gobble_file(entry, odd, ftype, Some(folder));
            }
        }
        self.sort_files();
        if o.recursive {
            self.extract_dirs_from_files(Some(name), false);
        }
        if o.format == Format::Long || o.print_block_size {
            let total = human(total_blocks, o.human_opts, 512, o.block_size);
            self.out.write_all(b"total ")?;
            self.out.write_all(total.as_bytes())?;
            self.out.write_all(&[o.eol])?;
        }
        if !self.files.is_empty() {
            self.print_current_files()?;
        }
        Ok(())
    }

    /// `file_ignored`.
    fn file_ignored(&self, name: &[u8]) -> bool {
        let o = self.o;
        (o.ignore_mode != IgnoreMode::Minimal
            && name.first() == Some(&b'.')
            && (o.ignore_mode == IgnoreMode::Default || name == b"." || name == b".."))
            || (o.ignore_mode == IgnoreMode::Default && o.hide.iter().any(|p| fnmatch(p.as_bytes(), name)))
            || o.ignore.iter().any(|p| fnmatch(p.as_bytes(), name))
    }

    /// `extract_dirs_from_files`: takes the folders out of the files, to list each of them.
    /// @param dirname: the folder they were read from, if any; @param command_line_arg: whether they were named as operands.
    fn extract_dirs_from_files(&mut self, dirname: Option<&str>, command_line_arg: bool) {
        if dirname.is_some() && self.o.recursive {
            // Marks the end of this directory's subdirectories.
            self.queue_directory(None, dirname.map(str::to_owned), false);
        }
        let ignore_dots = dirname.is_some();
        let mut queued = Vec::new();
        for f in self.files.iter().rev() {
            if f.is_directory() && !(ignore_dots && dot_or_dotdot(f.bytes())) {
                let name = match dirname {
                    Some(d) if !f.name.starts_with('/') => attach_concat(d, &f.name),
                    _ => f.name.clone(),
                };
                let realname = f.link.as_ref().map(|link| rawbytes::decode(&link.text));
                queued.push(Pending { name: Some(name), realname, command_line_arg });
            }
        }
        // Pending is a stack: push so the first directory comes out first.
        for p in queued {
            self.pending.push(p);
        }
        self.files.retain(|f| f.filetype != FileType::ArgDirectory);
    }

    /// `sort_files`.
    fn sort_files(&mut self) {
        let o = self.o;
        if o.sort == SortType::Width || (o.line_length != 0 && matches!(o.format, Format::ManyPerLine | Format::Horizontal)) {
            for i in 0..self.files.len() {
                let w = self.name_width(&self.files[i]);
                self.files[i].width = w;
            }
        }
        if o.sort == SortType::None {
            return;
        }
        let time = o.time;
        // @param a: a file; @param b: the one it is compared with.
        let key = |a: &FileInfo, b: &FileInfo| -> Ordering {
            let by_name = || a.bytes().cmp(b.bytes());
            match o.sort {
                SortType::Name => by_name(),
                SortType::Extension => {
                    let ext = extension;
                    ext(a.bytes()).cmp(ext(b.bytes())).then_with(by_name)
                }
                SortType::Width => a.width.cmp(&b.width).then_with(by_name),
                SortType::Size => size_of(b).cmp(&size_of(a)).then_with(by_name),
                SortType::Version => crate::sort::filenvercmp(a.bytes(), b.bytes()).cmp(&0).then_with(by_name),
                SortType::Time => time_of(b.stat.as_deref(), time).cmp(&time_of(a.stat.as_deref(), time)).then_with(by_name),
                SortType::None => Ordering::Equal,
            }
        };
        let reverse = o.reverse;
        let dirs_first = o.dirs_first;
        self.files.sort_by(|a, b| {
            if dirs_first {
                let d = b.is_linked_directory().cmp(&a.is_linked_directory());
                if d != Ordering::Equal {
                    return d;
                }
            }
            if reverse { key(b, a) } else { key(a, b) }
        });
    }

    /// How many columns a file's name takes, with the room for a quote. @param f: the file.
    fn name_width(&self, f: &FileInfo) -> usize {
        if f.width != 0 {
            return f.width;
        }
        let (name, is_padded) = self.shown_name(f.bytes(), &self.o.filename_too, f.quoted);
        text_width(&name) + usize::from(is_padded)
    }

    /// `quote_name_buf`: a name as it is shown, and whether a blank stands before it, where others have a quote.
    /// @param name: the name. @param too: the bytes to escape too. @param needs_general_quoting: whether it may need quotes.
    fn shown_name<'n>(&self, name: &'n [u8], too: &ByteSet, needs_general_quoting: i8) -> (Cow<'n, [u8]>, bool) {
        let o = self.o;
        let (mut shown, mut is_quoted) = (Cow::Borrowed(name), false);
        if needs_general_quoting != 0 {
            shown = quoted(name, o.style, Some(too));
            is_quoted = shown.first() != name.first() || shown.len() != name.len();
        }
        let is_partial = matches!(o.style, Style::Shell | Style::ShellAlways | Style::Literal);
        if let Some(chars) = o.qmark_all.filter(|_| is_partial) {
            shown = questioned(shown, chars);
        } else if o.qmark_newline && is_partial && o.eol != 0 && name.contains(&b'\n') {
            for c in shown.to_mut() {
                if *c == b'\n' {
                    *c = b'?';
                }
            }
        }
        (shown, o.align_quotes && self.some_quoted && !is_quoted)
    }

    /// `quote_name`: adds a name to a line.
    /// @param line: the line. @param name: the name. @param too: the bytes to escape too. @param needs_general_quoting: whether it may need quotes. @param allow_pad: whether a blank may stand before it.
    fn add_name(&self, line: &mut Vec<u8>, name: &[u8], too: &ByteSet, needs_general_quoting: i8, allow_pad: bool) {
        let (shown, is_padded) = self.shown_name(name, too, needs_general_quoting);
        if is_padded && allow_pad {
            line.push(b' ');
        }
        line.extend_from_slice(&shown);
    }

    /// `print_current_files`.
    fn print_current_files(&mut self) -> io::Result<()> {
        let o = self.o;
        let mut line = Vec::new();
        match o.format {
            Format::OnePerLine => {
                for f in &self.files {
                    line.clear();
                    self.add_name_and_frills(&mut line, f);
                    line.push(o.eol);
                    self.out.write_all(&line)?;
                }
            }
            Format::ManyPerLine => {
                if o.line_length == 0 {
                    self.print_with_separator(b' ')?;
                } else {
                    self.print_many_per_line()?;
                }
            }
            Format::Horizontal => {
                if o.line_length == 0 {
                    self.print_with_separator(b' ')?;
                } else {
                    self.print_horizontal()?;
                }
            }
            Format::Commas => self.print_with_separator(b',')?,
            Format::Long => {
                for f in &self.files {
                    line.clear();
                    self.add_long(&mut line, f);
                    line.push(o.eol);
                    self.out.write_all(&line)?;
                }
            }
        }
        Ok(())
    }

    /// `print_file_name_and_frills`: adds a file's name to a line, with what is shown around it. @param line: the line. @param f: the file.
    fn add_name_and_frills(&self, line: &mut Vec<u8>, f: &FileInfo) {
        let o = self.o;
        self.add_frills(line, f, o.format != Format::Commas);
        if o.print_scontext {
            push_right(line, context(f), if o.format == Format::Commas { 0 } else { self.widths.scontext });
            line.push(b' ');
        }
        self.add_name(line, f.bytes(), &o.filename_too, f.quoted, true);
        line.extend(mark(f.filetype, f.is_program(), o.indicator));
    }

    /// Adds a file's index number and its size in blocks to a line, where they are asked for. @param line: the line. @param f: the file. @param in_columns: whether they stand in columns.
    fn add_frills(&self, line: &mut Vec<u8>, f: &FileInfo, in_columns: bool) {
        let o = self.o;
        if o.print_inode {
            push_right(line, &format_inode(f), if in_columns { self.widths.inode } else { 0 });
            line.push(b' ');
        }
        if o.print_block_size {
            push_right(line, &self.blocks(f), if in_columns { self.widths.block_size } else { 0 });
            line.push(b' ');
        }
    }

    /// A file's size in blocks. @param f: the file.
    fn blocks(&self, f: &FileInfo) -> String {
        let o = self.o;
        f.stat.as_ref().map_or_else(|| "?".into(), |stat| human(stat.blocks, o.human_opts, 512, o.block_size))
    }

    /// `length_of_file_name_and_frills`. @param f: the file.
    fn frills_length(&self, f: &FileInfo) -> usize {
        let o = self.o;
        let in_columns = o.format != Format::Commas;
        let mut len = 0;
        if o.print_inode {
            len += 1 + if in_columns { self.widths.inode } else { format_inode(f).len() };
        }
        if o.print_block_size {
            len += 1 + if in_columns { self.widths.block_size } else { self.blocks(f).len() };
        }
        if o.print_scontext {
            len += 1 + if in_columns { self.widths.scontext } else { context(f).len() };
        }
        len + self.name_width(f) + usize::from(mark(f.filetype, f.is_program(), o.indicator).is_some())
    }

    fn indent(&mut self, mut from: usize, to: usize) -> io::Result<()> {
        let tabsize = self.o.tabsize;
        while from < to {
            if tabsize != 0 && to / tabsize > (from + 1) / tabsize {
                self.out.write_all(b"\t")?;
                from += tabsize - from % tabsize;
            } else {
                self.out.write_all(b" ")?;
                from += 1;
            }
        }
        Ok(())
    }

    /// Prints a file's name with what is shown around it. @param i: the index of the file.
    fn print_file(&mut self, i: usize) -> io::Result<()> {
        let mut text = Vec::new();
        self.add_name_and_frills(&mut text, &self.files[i]);
        self.out.write_all(&text)
    }

    fn print_many_per_line(&mut self) -> io::Result<()> {
        let n = self.files.len();
        let (cols, col_arr) = self.calculate_columns(true);
        let rows = n.div_ceil(cols);
        for row in 0..rows {
            let mut col = 0;
            let mut filesno = row;
            let mut pos = 0;
            loop {
                let name_length = self.frills_length(&self.files[filesno]);
                let max_name_length = col_arr[col];
                col += 1;
                self.print_file(filesno)?;
                if n - rows <= filesno {
                    break;
                }
                filesno += rows;
                self.indent(pos + name_length, pos + max_name_length)?;
                pos += max_name_length;
            }
            self.out.write_all(&[self.o.eol])?;
        }
        Ok(())
    }

    fn print_horizontal(&mut self) -> io::Result<()> {
        let n = self.files.len();
        let (cols, col_arr) = self.calculate_columns(false);
        let mut pos = 0;
        let mut name_length = self.frills_length(&self.files[0]);
        let mut max_name_length = col_arr[0];
        self.print_file(0)?;
        for filesno in 1..n {
            let col = filesno % cols;
            if col == 0 {
                self.out.write_all(&[self.o.eol])?;
                pos = 0;
            } else {
                self.indent(pos + name_length, pos + max_name_length)?;
                pos += max_name_length;
            }
            self.print_file(filesno)?;
            name_length = self.frills_length(&self.files[filesno]);
            max_name_length = col_arr[col];
        }
        self.out.write_all(&[self.o.eol])
    }

    /// Writes the names one after another, on lines of the asked width.
    /// @param sep: what stands between two names, before a blank.
    fn print_with_separator(&mut self, sep: u8) -> io::Result<()> {
        let n = self.files.len();
        let line_length = self.o.line_length;
        let eol = self.o.eol;
        let mut pos = 0usize;
        for filesno in 0..n {
            let len = if line_length != 0 { self.frills_length(&self.files[filesno]) } else { 0 };
            if filesno != 0 {
                let next = 2 + usize::from(sep == b',' && filesno < n - 1);
                let fits = line_length == 0 || next.checked_add(pos).and_then(|v| v.checked_add(len)).is_some_and(|v| v <= line_length);
                let separator = if fits {
                    pos += 2;
                    b' '
                } else {
                    pos = 0;
                    eol
                };
                self.out.write_all(&[sep, separator])?;
            }
            self.print_file(filesno)?;
            pos += len;
        }
        self.out.write_all(&[eol])
    }

    /// `calculate_columns`: how many columns, and each one's width.
    /// @param by_columns: whether names go down the columns.
    fn calculate_columns(&self, by_columns: bool) -> (usize, Vec<usize>) {
        const MIN_COLUMN_WIDTH: usize = 3;
        let n = self.files.len();
        let line_length = self.o.line_length;
        let mut max_idx = line_length / MIN_COLUMN_WIDTH;
        max_idx += usize::from(!line_length.is_multiple_of(MIN_COLUMN_WIDTH));
        let max_cols = if 0 < max_idx && max_idx < n { max_idx } else { n };
        struct Info {
            valid: bool,
            line_len: usize,
            cols: Vec<usize>,
        }
        let mut info: Vec<Info> = (0..max_cols)
            .map(|i| {
                let mut cols = vec![MIN_COLUMN_WIDTH; i + 1];
                cols[i] = 1;
                Info { valid: true, line_len: i * MIN_COLUMN_WIDTH + 1, cols }
            })
            .collect();
        for (filesno, f) in self.files.iter().enumerate() {
            let name_length = self.frills_length(f);
            for (i, ci) in info.iter_mut().enumerate() {
                if ci.valid {
                    let idx = if by_columns { filesno / n.div_ceil(i + 1) } else { filesno % (i + 1) };
                    let real_length = name_length + if idx == i { 0 } else { 2 };
                    if ci.cols[idx] < real_length {
                        ci.line_len += real_length - ci.cols[idx];
                        ci.cols[idx] = real_length;
                        ci.valid = ci.line_len <= line_length;
                    }
                }
            }
        }
        let mut cols = max_cols;
        while 1 < cols {
            if info[cols - 1].valid {
                break;
            }
            cols -= 1;
        }
        let cols = cols.max(1);
        let arr = info.swap_remove(cols - 1).cols;
        (cols, arr)
    }

    /// `print_long_format`: adds a file's line, without its end. @param line: what to add it to. @param f: the file.
    fn add_long(&self, line: &mut Vec<u8>, f: &FileInfo) {
        let o = self.o;
        let stat = f.stat.as_deref();
        self.add_frills(line, f, true);
        line.extend_from_slice(&mode_letters(f));
        if self.widths.marks {
            line.push(if stat.is_some() { f.access.mark() } else { b'?' });
        }
        line.push(b' ');
        push_right(line, &number_or_unknown(stat.map(|stat| stat.nlink)), self.widths.nlink);
        line.push(b' ');
        for (is_shown, is_owner, width) in [
            (o.print_owner, true, self.widths.owner),
            (o.print_group, false, self.widths.group),
            (o.print_author, true, self.widths.author),
        ] {
            if !is_shown {
                continue;
            }
            match owner_name(f, is_owner, o) {
                Some(name) => {
                    line.extend_from_slice(name.as_bytes());
                    line.extend(std::iter::repeat_n(b' ', width.saturating_sub(text_width(name.as_bytes()))));
                }
                None => push_right(line, &number_or_unknown(owner_id(f, is_owner)), width),
            }
            line.push(b' ');
        }
        if o.print_scontext {
            let context = context(f);
            line.extend_from_slice(context.as_bytes());
            line.extend(std::iter::repeat_n(b' ', self.widths.scontext.saturating_sub(context.len()) + 1));
        }
        let size = stat.map_or_else(
            || "?".into(),
            |stat| match stat.device() {
                Some((major, minor)) => format!("{major}, {minor:>0$}", self.widths.minor),
                None => human(stat.size, o.file_human_opts, 1, o.file_block_size),
            },
        );
        push_right(line, &size, self.widths.file_size);
        line.push(b' ');
        match time_of(stat, o.time).and_then(|t| self.format_time(t)) {
            Some(time) => line.extend_from_slice(time.as_bytes()),
            None => push_right(line, "?", self.long_time_expected_width()),
        }
        line.push(b' ');
        self.add_name(line, f.bytes(), &o.filename_too, f.quoted, true);
        match &f.link {
            Some(link) => {
                line.extend_from_slice(b" -> ");
                self.add_name(line, &link.text, &o.filename_too, f.quoted, false);
                if let Some(target) = &link.target {
                    line.extend(mark(target.file_type(), is_program(target, &link.text), o.indicator));
                }
            }
            None if f.filetype == FileType::Symlink => {}
            None => line.extend(mark(f.filetype, f.is_program(), o.indicator)),
        }
    }

    /// A time as the long format shows it. For a file from the future the clock is read again, which may have moved since. @param t: the time.
    fn format_time(&self, t: SystemTime) -> Option<String> {
        if self.now.get() < t {
            self.now.set(SystemTime::now());
        }
        let now = self.now.get();
        let six_months_ago = now.checked_sub(std::time::Duration::from_secs(31_556_952 / 2))?;
        let recent = six_months_ago < t && t < now;
        let format = &self.o.time_formats[usize::from(recent)];
        clock::text(clock::since_1970(t), format, &self.tz)
    }

    fn long_time_expected_width(&self) -> usize {
        clock::text((0, 0), &self.o.time_formats[0], &self.tz).map_or(0, |s| text_width(s.as_bytes()))
    }
}

/// The time `ls` shows or sorts by. @param stat: the file's status, if it was read; @param time: which one.
fn time_of(stat: Option<&Stat>, time: TimeType) -> Option<SystemTime> {
    let stat = stat?;
    match time {
        TimeType::Mtime => stat.mtime,
        TimeType::Atime => stat.atime,
        TimeType::Ctime => stat.ctime,
        TimeType::Btime => stat.btime,
    }
}

/// The size `ls` sorts by. @param f: the file.
fn size_of(f: &FileInfo) -> u64 {
    f.stat.as_ref().map_or(0, |stat| stat.size)
}

/// What a name has from its last `.` on, which `ls -X` sorts by. @param name: the name.
fn extension(name: &[u8]) -> &[u8] {
    let start = name.iter().rposition(|&c| c == b'.');
    start.map_or(&[], |start| &name[start..])
}

/// A number, or `?` where it isn't known. @param n: the number.
fn number_or_unknown(n: Option<u64>) -> String {
    n.map_or_else(|| "?".into(), |n| n.to_string())
}

/// The file's index number.
/// @param f: the file.
fn format_inode(f: &FileInfo) -> String {
    number_or_unknown(f.stat.as_ref().map(|stat| stat.ino).filter(|ino| *ino != 0))
}

/// A file's security context. @param f: the file.
fn context(f: &FileInfo) -> &str {
    f.context.as_deref().unwrap_or("?")
}

/// The name of a file's owner or group, if it has one to show. @param f: the file. @param owner: whether the owner is meant. @param o: the options.
fn owner_name<'f>(f: &'f FileInfo, owner: bool, o: &Options) -> Option<&'f str> {
    let Some(stat) = &f.stat else { return Some("?") };
    if o.numeric_ids {
        return None;
    }
    if owner { stat.owner.as_deref() } else { stat.group.as_deref() }
}

/// The number of a file's owner or group, where that was read. @param f: the file. @param owner: whether the owner is meant.
fn owner_id(f: &FileInfo, owner: bool) -> Option<u64> {
    f.stat.as_ref().map(|stat| if owner { stat.owner_id } else { stat.group_id })
}

/// The columns the name or the number of a file's owner or group takes. @param f: the file. @param owner: whether the owner is meant. @param o: the options.
fn owner_width(f: &FileInfo, owner: bool, o: &Options) -> usize {
    match owner_name(f, owner, o) {
        Some(name) => text_width(name.as_bytes()),
        None => owner_id(f, owner).map_or(1, digits),
    }
}

/// The mode of a file as the long format shows it, with what Cygwin shows for a Windows file. @param f: the file.
fn mode_letters(f: &FileInfo) -> [u8; 10] {
    if let Some(stat) = &f.stat {
        return mode_text(stat.mode_bits(f.is_program()));
    }
    let mut letters = [b'?'; 10];
    letters[0] = match f.filetype {
        FileType::Unknown => b'?',
        FileType::Normal => b'-',
        FileType::Directory | FileType::ArgDirectory => b'd',
        FileType::Symlink => b'l',
        FileType::Fifo => b'p',
        FileType::Socket => b's',
        FileType::CharDevice => b'c',
        FileType::BlockDevice => b'b',
    };
    letters
}

/// The mode string for a file `stat` read (see [`Stat::mode_bits`]); `exec`
/// when its name runs as a program.
pub(crate) fn stat_mode_string(stat: &Stat, exec: bool) -> String {
    filemode(stat.mode_bits(exec))
}

/// GNU's `filemodestring`: the type letter and the nine permission letters. @param m: the mode.
pub(crate) fn filemode(m: u32) -> String {
    String::from_utf8_lossy(&mode_text(m)).into_owned()
}

/// The letters of [`filemode`]. @param m: the mode.
fn mode_text(m: u32) -> [u8; 10] {
    let kind = match m & S_IFMT {
        S_IFDIR => b'd',
        S_IFLNK => b'l',
        S_IFBLK => b'b',
        S_IFCHR => b'c',
        S_IFIFO => b'p',
        S_IFSOCK => b's',
        _ => b'-',
    };
    // @param mask: a bit of the mode; @param c: its letter.
    let bit = |mask: u32, c: u8| if m & mask != 0 { c } else { b'-' };
    // @param x: the bit to execute; @param special: the bit shown in its place; @param set: the letter for both; @param unset: the letter for the special one alone.
    let exec = |x: u32, special: u32, set: u8, unset: u8| match (m & x != 0, m & special != 0) {
        (true, true) => set,
        (false, true) => unset,
        (true, false) => b'x',
        (false, false) => b'-',
    };
    [
        kind,
        bit(0o400, b'r'),
        bit(0o200, b'w'),
        exec(0o100, 0o4000, b's', b'S'),
        bit(0o040, b'r'),
        bit(0o020, b'w'),
        exec(0o010, 0o2000, b's', b'S'),
        bit(0o004, b'r'),
        bit(0o002, b'w'),
        exec(0o001, 0o1000, b't', b'T'),
    ]
}

/// The file type bits of a mode, and the types lajush tells apart.
pub(crate) const S_IFMT: u32 = 0o170_000;
pub(crate) const S_IFDIR: u32 = 0o040_000;
pub(crate) const S_IFREG: u32 = 0o100_000;
pub(crate) const S_IFLNK: u32 = 0o120_000;
pub(crate) const S_IFIFO: u32 = 0o010_000;
pub(crate) const S_IFSOCK: u32 = 0o140_000;
const S_IFCHR: u32 = 0o020_000;
const S_IFBLK: u32 = 0o060_000;

/// `get_type_indicator`: what stands behind a name to tell its kind.
/// @param kind: the file's kind. @param is_program: whether it is known to run as a program. @param style: which kinds are told.
fn mark(kind: FileType, is_program: bool, style: Indicator) -> Option<u8> {
    match (kind, style) {
        (_, Indicator::None) => None,
        (FileType::Normal, Indicator::Classify) if is_program => Some(b'*'),
        (FileType::Directory | FileType::ArgDirectory, _) => Some(b'/'),
        (_, Indicator::Slash) => None,
        (FileType::Symlink, _) => Some(b'@'),
        (FileType::Fifo, _) => Some(b'|'),
        (FileType::Socket, _) => Some(b'='),
        _ => None,
    }
}

/// `needs_quoting`.
/// @param name: the name; @param o: what is asked for.
fn needs_quoting(name: &[u8], o: &Options) -> bool {
    let q = quoted(name, o.style, Some(&o.filename_too));
    q.first() != name.first() || q.len() != name.len()
}

/// `mbsnwidth` with `MBSW_REJECT_INVALID` and `MBSW_REJECT_UNPRINTABLE`, as ls calls it: the columns a text takes, or 0 if any byte is not a printable character.
/// @param bytes: the text.
fn text_width(bytes: &[u8]) -> usize {
    if bytes.iter().all(|b| (b' '..=b'~').contains(b)) {
        return bytes.len();
    }
    let mut width = 0;
    let mut at = 0;
    while at < bytes.len() {
        let b = bytes[at];
        if b.is_ascii() {
            if !(b' '..=b'~').contains(&b) {
                return 0;
            }
            width += 1;
            at += 1;
            continue;
        }
        match crate::utf8::decode(&bytes[at..]) {
            crate::utf8::Decoded::Char(c, len) if printable_char(c) => {
                width += usize::try_from(crate::wc::display_width(c)).unwrap_or(1);
                at += len;
            }
            _ => return 0,
        }
    }
    width
}

/// A name with a `?` in place of each character that cannot be printed. @param name: the name. @param chars: what a character is.
fn questioned(name: Cow<'_, [u8]>, chars: Chars) -> Cow<'_, [u8]> {
    if name.iter().all(|b| (b' '..=b'~').contains(b)) {
        return name;
    }
    let mut shown = Vec::with_capacity(name.len());
    let mut rest = &*name;
    while !rest.is_empty() {
        let (len, c) = chars.step(rest);
        if c.is_some_and(printable_char) {
            shown.extend_from_slice(&rest[..len]);
        } else {
            shown.push(b'?');
        }
        rest = &rest[len..];
    }
    Cow::Owned(shown)
}

/// `c32isprint` in `C.UTF-8`. @param c: a character.
pub(crate) fn printable_char(c: char) -> bool {
    !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}')
}

fn dot_or_dotdot(name: &[u8]) -> bool {
    let base = name.rsplit(|&c| c == b'/').next().unwrap_or(name);
    base == b"." || base == b".."
}

/// `attach`: `dirname/name`, without a `./` for `.`.
fn attach(dirname: &str, name: &str) -> String {
    if dirname == "." {
        return name.to_owned();
    }
    let mut s = dirname.to_owned();
    if !s.ends_with('/') {
        s.push('/');
    }
    s.push_str(name);
    s
}

/// `file_name_concat`.
fn attach_concat(dirname: &str, name: &str) -> String {
    let mut s = dirname.to_owned();
    if !s.ends_with('/') {
        s.push('/');
    }
    s.push_str(name);
    s
}

/// The error opening a directory gives; a file is "Not a directory". @param path: the folder; @param e: what the system said.
fn dir_error(path: &Path, e: io::Error) -> io::Error {
    if e.raw_os_error() == Some(267) || path.is_file() {
        return io::Error::from_raw_os_error(267);
    }
    e
}

/// `fnmatch` with `FNM_PERIOD`: a leading `.` matches only a `.`.
fn fnmatch(pattern: &[u8], name: &[u8]) -> bool {
    fn class(p: &[u8], c: u8) -> Option<(bool, usize)> {
        // p starts after '['; returns whether c matches and the length used.
        let mut i = 0;
        let negate = matches!(p.first(), Some(b'!' | b'^'));
        if negate {
            i += 1;
        }
        let mut matched = false;
        let mut first = true;
        loop {
            let &ch = p.get(i)?;
            if ch == b']' && !first {
                return Some((matched != negate, i + 1));
            }
            first = false;
            let lo = if ch == b'\\' {
                i += 1;
                *p.get(i)?
            } else {
                ch
            };
            i += 1;
            if p.get(i) == Some(&b'-') && p.get(i + 1).is_some_and(|&e| e != b']') {
                let mut hi = p[i + 1];
                i += 2;
                if hi == b'\\' {
                    hi = *p.get(i)?;
                    i += 1;
                }
                if lo <= c && c <= hi {
                    matched = true;
                }
            } else if lo == c {
                matched = true;
            }
        }
    }
    fn go(p: &[u8], n: &[u8], start: bool) -> bool {
        let (mut pi, mut ni) = (0, 0);
        let mut star: Option<(usize, usize)> = None;
        while ni < n.len() {
            let leading_dot = start && ni == 0 && n[0] == b'.';
            match p.get(pi) {
                Some(b'*') if !leading_dot => {
                    star = Some((pi, ni));
                    pi += 1;
                    continue;
                }
                Some(b'?') if !leading_dot => {
                    pi += 1;
                    ni += 1;
                    continue;
                }
                Some(b'[') if !leading_dot => {
                    if let Some((ok, used)) = class(&p[pi + 1..], n[ni]) {
                        if ok {
                            pi += 1 + used;
                            ni += 1;
                            continue;
                        }
                    } else if n[ni] == b'[' {
                        pi += 1;
                        ni += 1;
                        continue;
                    }
                }
                Some(b'\\') if p.get(pi + 1) == Some(&n[ni]) => {
                    pi += 2;
                    ni += 1;
                    continue;
                }
                Some(&c) if c == n[ni] && c != b'*' && c != b'?' && c != b'[' && c != b'\\' => {
                    pi += 1;
                    ni += 1;
                    continue;
                }
                _ => {}
            }
            match star {
                Some((sp, sn)) => {
                    pi = sp + 1;
                    ni = sn + 1;
                    star = Some((sp, sn + 1));
                }
                None => return false,
            }
        }
        while p.get(pi) == Some(&b'*') {
            pi += 1;
        }
        pi == p.len()
    }
    go(pattern, name, true)
}

// ---- Windows file information ----

#[cfg(windows)]
pub(crate) mod win {
    use super::Stat;
    use std::collections::HashMap;
    use std::io;
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{GROUP_SECURITY_INFORMATION, LookupAccountSidW, OWNER_SECURITY_INFORMATION, PSID, SID_NAME_USE};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FileBasicInfo, FileStandardInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx, OPEN_EXISTING, READ_CONTROL,
    };

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle came from CreateFileW and is closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Opens a file or a folder. @param path: where it is; @param follow: whether a link is taken for what it leads to; @param access: what for.
    fn open(path: &Path, follow: bool, access: u32) -> io::Result<Handle> {
        let wide = crate::builtin_io::wide(path);
        let flags = FILE_FLAG_BACKUP_SEMANTICS | if follow { 0 } else { FILE_FLAG_OPEN_REPARSE_POINT };
        // SAFETY: `wide` is a NUL-terminated path that outlives the call.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                flags,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE { Err(io::Error::last_os_error()) } else { Ok(Handle(h)) }
    }

    fn filetime(ticks: i64) -> Option<SystemTime> {
        // 100 ns ticks since 1601-01-01.
        const TO_UNIX: i64 = 116_444_736_000_000_000;
        if ticks <= 0 {
            return None;
        }
        let rel = ticks - TO_UNIX;
        let nanos = |ticks: i64| Some(Duration::from_nanos(u64::try_from(ticks).ok()?.checked_mul(100)?));
        if rel >= 0 { UNIX_EPOCH.checked_add(nanos(rel)?) } else { UNIX_EPOCH.checked_sub(nanos(-rel)?) }
    }

    /// The file's information; `follow` follows a link; `owner` reads its
    /// owner and group too.
    pub(crate) fn stat(path: &Path, follow: bool, owner: bool) -> io::Result<Stat> {
        let (h, with_owner) = if owner {
            match open(path, follow, FILE_READ_ATTRIBUTES | READ_CONTROL) {
                Ok(h) => (h, true),
                Err(_) => (open(path, follow, FILE_READ_ATTRIBUTES)?, false),
            }
        } else {
            (open(path, follow, FILE_READ_ATTRIBUTES)?, false)
        };
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a valid out-pointer for this call.
        if unsafe { GetFileInformationByHandle(h.0, &raw mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let attrs = info.dwFileAttributes;
        let mut s = Stat {
            is_dir: attrs & FILE_ATTRIBUTE_DIRECTORY != 0,
            is_symlink: !follow && attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 && is_link_reparse(path),
            readonly: attrs & FILE_ATTRIBUTE_READONLY != 0,
            size: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
            nlink: u64::from(info.nNumberOfLinks),
            ino: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            dev: u64::from(info.dwVolumeSerialNumber),
            ..Stat::default()
        };
        let ft = |t: windows_sys::Win32::Foundation::FILETIME| filetime((i64::from(t.dwHighDateTime) << 32) | i64::from(t.dwLowDateTime));
        s.mtime = ft(info.ftLastWriteTime);
        s.atime = ft(info.ftLastAccessTime);
        s.btime = ft(info.ftCreationTime);
        s.ctime = s.mtime;
        let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: `basic` is a valid buffer of the size given.
        if unsafe { GetFileInformationByHandleEx(h.0, FileBasicInfo, (&raw mut basic).cast(), size_of::<FILE_BASIC_INFO>() as u32) } != 0 {
            s.ctime = filetime(basic.ChangeTime).or(s.mtime);
        }
        let mut standard: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        if unsafe {
            GetFileInformationByHandleEx(h.0, FileStandardInfo, (&raw mut standard).cast(), size_of::<FILE_STANDARD_INFO>() as u32)
        } != 0
        {
            s.blocks = u64::try_from(standard.AllocationSize).unwrap_or(0).div_ceil(512);
        } else {
            s.blocks = s.size.div_ceil(512);
        }
        if s.is_symlink {
            s.is_dir = false;
            s.blocks = 0;
        }
        if with_owner {
            let (owner, group) = owners(&h);
            s.owner = owner;
            s.group = group;
        }
        Ok(s)
    }

    /// Whether the reparse point at `path` is a link (a symbolic link or a
    /// junction), as Rust's file types read it.
    fn is_link_reparse(path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
    }

    static NAMES: Mutex<Option<HashMap<Vec<u8>, Arc<str>>>> = Mutex::new(None);

    /// The names of a file's owner and group.
    /// @param h: the open file.
    fn owners(h: &Handle) -> (Option<Arc<str>>, Option<Arc<str>>) {
        let mut owner: PSID = std::ptr::null_mut();
        let mut group: PSID = std::ptr::null_mut();
        let mut sd = std::ptr::null_mut();
        // SAFETY: out-pointers are valid; the descriptor is freed below.
        let rc = unsafe {
            GetSecurityInfo(
                h.0,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION,
                &raw mut owner,
                &raw mut group,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut sd,
            )
        };
        if rc != 0 {
            return (None, None);
        }
        let result = (sid_name(owner), sid_name(group));
        // SAFETY: `sd` was allocated by GetSecurityInfo.
        unsafe { LocalFree(sd) };
        result
    }

    /// An account's name, kept once it is known.
    /// @param sid: the account.
    fn sid_name(sid: PSID) -> Option<Arc<str>> {
        if sid.is_null() {
            return None;
        }
        // SAFETY: a SID's length is 8 + 4 * its sub-authority count (byte 1).
        let len = 8 + 4 * usize::from(unsafe { *(sid as *const u8).add(1) });
        // SAFETY: the SID is `len` bytes long.
        let key = unsafe { std::slice::from_raw_parts(sid as *const u8, len) }.to_vec();
        if let Some(name) = NAMES.lock().ok().and_then(|m| m.as_ref().and_then(|m| m.get(&key).cloned())) {
            return Some(name);
        }
        let mut name = [0u16; 256];
        let mut domain = [0u16; 256];
        let (mut name_len, mut domain_len) = (256u32, 256u32);
        let mut kind: SID_NAME_USE = 0;
        // SAFETY: buffers and their lengths match.
        let ok = unsafe {
            LookupAccountSidW(
                std::ptr::null(),
                sid,
                name.as_mut_ptr(),
                &raw mut name_len,
                domain.as_mut_ptr(),
                &raw mut domain_len,
                &raw mut kind,
            )
        };
        let text: Arc<str> = if ok != 0 { String::from_utf16_lossy(&name[..name_len as usize]).into() } else { return None };
        if let Ok(mut m) = NAMES.lock() {
            m.get_or_insert_with(HashMap::new).insert(key, text.clone());
        }
        Some(text)
    }
}

/// The file system's own answers on Unix: the real mode, link count, owner
/// and group, as GNU `ls` reads them.
#[cfg(unix)]
pub(crate) mod win {
    use super::Stat;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ffi::CStr;
    use std::io;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    /// The file's information; `follow` follows a link; `owner` reads the
    /// names of its owner and group too.
    pub(crate) fn stat(path: &Path, follow: bool, owner: bool) -> io::Result<Stat> {
        let m = if follow { std::fs::metadata(path)? } else { std::fs::symlink_metadata(path)? };
        Ok(from_metadata(&m, owner))
    }

    /// [`stat`]'s answer for metadata already read.
    /// @param m: the metadata. @param owner: whether to look the owner up.
    pub(crate) fn from_metadata(m: &std::fs::Metadata, owner: bool) -> Stat {
        Stat {
            is_dir: m.is_dir(),
            is_symlink: m.file_type().is_symlink(),
            readonly: m.mode() & 0o222 == 0,
            mode: Some(m.mode()),
            size: m.len(),
            blocks: m.blocks(),
            nlink: m.nlink(),
            ino: m.ino(),
            dev: m.dev(),
            rdev: m.rdev(),
            io_size: m.blksize(),
            mtime: m.modified().ok(),
            atime: m.accessed().ok(),
            ctime: time(m.ctime(), m.ctime_nsec()),
            btime: m.created().ok(),
            owner: if owner { account(false, m.uid()) } else { None },
            group: if owner { account(true, m.gid()) } else { None },
            owner_id: u64::from(m.uid()),
            group_id: u64::from(m.gid()),
        }
    }

    fn time(secs: i64, nanos: i64) -> Option<SystemTime> {
        let nanos = u32::try_from(nanos).ok()?;
        match u64::try_from(secs) {
            Ok(s) => UNIX_EPOCH.checked_add(Duration::new(s, nanos)),
            Err(_) => UNIX_EPOCH.checked_sub(Duration::from_secs(secs.unsigned_abs()))?.checked_add(Duration::from_nanos(nanos.into())),
        }
    }

    /// The names asked for last, each by whether it is a group's and its number, and when the first of them was read.
    type Names = RefCell<(Option<Instant>, HashMap<(bool, u32), Option<Arc<str>>>)>;

    thread_local! {
        static NAMES: Names = RefCell::default();
    }

    /// The name of a user or a group, if the system knows one. A listing asks for the same few for every file, and the system reads its whole
    /// list for each, so a name is kept for a second. @param is_group: whether it is a group's. @param id: its number.
    fn account(is_group: bool, id: u32) -> Option<Arc<str>> {
        NAMES.with_borrow_mut(|(since, names)| {
            if since.is_none_or(|since| since.elapsed() > Duration::from_secs(1)) {
                names.clear();
                *since = Some(Instant::now());
            }
            names.entry((is_group, id)).or_insert_with(|| if is_group { group_name(id) } else { user_name(id) }.map(Arc::from)).clone()
        })
    }

    /// The name of user `uid`, if the system knows one.
    fn user_name(uid: u32) -> Option<String> {
        let mut buf = vec![0u8; 16 * 1024];
        // SAFETY: zeroed is a valid `passwd`; it is only read after a success.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: every pointer is valid for the call; `buf` for its length.
        let rc = unsafe { libc::getpwuid_r(uid, &raw mut pwd, buf.as_mut_ptr().cast(), buf.len(), &raw mut found) };
        if rc != 0 || found.is_null() || pwd.pw_name.is_null() {
            return None;
        }
        // SAFETY: on success `pw_name` is a NUL-terminated string in `buf`.
        Some(unsafe { CStr::from_ptr(pwd.pw_name) }.to_string_lossy().into_owned())
    }

    /// The number of a user, if the system knows the name. @param name: the user's.
    pub(crate) fn user_id(name: &str) -> Option<u32> {
        let name = std::ffi::CString::new(name).ok()?;
        let mut buf = vec![0u8; 16 * 1024];
        // SAFETY: as in `user_name`.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: as in `user_name`; `name` ends in a NUL.
        let rc = unsafe { libc::getpwnam_r(name.as_ptr(), &raw mut pwd, buf.as_mut_ptr().cast(), buf.len(), &raw mut found) };
        (rc == 0 && !found.is_null()).then_some(pwd.pw_uid)
    }

    /// The number of a group, if the system knows the name. @param name: the group's.
    pub(crate) fn group_id(name: &str) -> Option<u32> {
        let name = std::ffi::CString::new(name).ok()?;
        let mut buf = vec![0u8; 16 * 1024];
        // SAFETY: as in `user_name`.
        let mut grp: libc::group = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::group = std::ptr::null_mut();
        // SAFETY: as in `user_name`; `name` ends in a NUL.
        let rc = unsafe { libc::getgrnam_r(name.as_ptr(), &raw mut grp, buf.as_mut_ptr().cast(), buf.len(), &raw mut found) };
        (rc == 0 && !found.is_null()).then_some(grp.gr_gid)
    }

    /// The name of group `gid`, if the system knows one.
    fn group_name(gid: u32) -> Option<String> {
        let mut buf = vec![0u8; 16 * 1024];
        // SAFETY: as in `user_name`.
        let mut grp: libc::group = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::group = std::ptr::null_mut();
        // SAFETY: as in `user_name`.
        let rc = unsafe { libc::getgrgid_r(gid, &raw mut grp, buf.as_mut_ptr().cast(), buf.len(), &raw mut found) };
        if rc != 0 || found.is_null() || grp.gr_name.is_null() {
            return None;
        }
        // SAFETY: on success `gr_name` is a NUL-terminated string in `buf`.
        Some(unsafe { CStr::from_ptr(grp.gr_name) }.to_string_lossy().into_owned())
    }
}

// ---- the builtin ----

/// GNU's usage text.
const USAGE: &str = "Usage: ls [OPTION]... [FILE]...
List information about the FILEs (the current directory by default).
Sort entries alphabetically if none of -cftuvSUX nor --sort is specified.
";

/// The time zone `TZ` names, or the system's when it is not set. As in glibc, an unknown name is UTC, and `EST5EDT`,
/// which newer systems have no file for, changes to summer time with the United States. @param tz: the value of `TZ`.
pub(crate) fn time_zone(tz: Option<&str>) -> jiff::tz::TimeZone {
    tz.map_or_else(brush_core::strftime::system_zone, brush_core::strftime::zone_named)
}

/// Runs `ls` as GNU's `main` does; returns its status.
/// @param o: what is asked for; @param files: the operands; @param out: standard output; @param err: standard error; @param places: where they are; @param tz: the time zone.
fn run<W: Write, E: Write>(o: &Options, files: Vec<String>, out: W, err: E, places: Places, tz: jiff::tz::TimeZone) -> u8 {
    let mut ls = Lister {
        o,
        out,
        err,
        status: 0,
        files: Vec::new(),
        pending: Vec::new(),
        some_quoted: false,
        widths: Widths::default(),
        print_dir_name: true,
        first_dir: true,
        active: HashSet::new(),
        active_stack: Vec::new(),
        places,
        now: std::cell::Cell::new(SystemTime::now()),
        tz,
        #[cfg(target_os = "linux")]
        marks: access::Reader::default(),
    };
    match list(&mut ls, files).and_then(|()| ls.out.flush()) {
        Ok(()) => ls.status,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => BROKEN_PIPE_STATUS,
        Err(e) => {
            let _ = writeln!(ls.err, "ls: write error: {}", describe(&e));
            FAILURE
        }
    }
}

/// Lists the operands, or the current folder where there are none.
/// @param ls: what lists them; @param files: the operands.
fn list<W: Write, E: Write>(ls: &mut Lister<'_, W, E>, files: Vec<String>) -> io::Result<()> {
    let o = ls.o;
    let n_files = files.len();
    if files.is_empty() {
        if o.immediate_dirs {
            ls.gobble_file(".".into(), None, FileType::Directory, None);
        } else {
            ls.queue_directory(Some(".".into()), None, true);
        }
    } else {
        for name in files {
            let odd = match rawbytes::encode(&name) {
                Cow::Borrowed(_) => None,
                Cow::Owned(bytes) => Some(bytes.into_boxed_slice()),
            };
            ls.gobble_file(name, odd, FileType::Unknown, None);
        }
    }
    if !ls.files.is_empty() {
        ls.sort_files();
        if !o.immediate_dirs {
            ls.extract_dirs_from_files(None, true);
        }
    }
    if !ls.files.is_empty() {
        ls.print_current_files()?;
        if !ls.pending.is_empty() {
            ls.out.write_all(b"\n")?;
        }
    } else if n_files <= 1 && ls.pending.len() == 1 {
        ls.print_dir_name = false;
    }
    while let Some(p) = ls.pending.pop() {
        match p.name {
            None => {
                if let Some(key) = ls.active_stack.pop() {
                    ls.active.remove(&key);
                }
            }
            Some(name) => {
                ls.print_dir(&name, p.realname.as_deref(), p.command_line_arg)?;
                ls.print_dir_name = true;
            }
        }
    }
    Ok(())
}

/// The `ls` builtin.
pub struct Ls {
    args: Vec<CommandArg>,
}

impl ParseArgs for Ls {
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - list directory contents\n"),
            _ => String::new(),
        })
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Ls {
    type Error = brush_core::Error;

    /// @param context: the shell and the open files of the command.
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        // The raw text: names carry the bytes the shell carries.
        let args: Vec<String> = self.args.iter().map(ToString::to_string).collect();
        // @param name: the variable.
        let env = |name: &str| context.shell.exported_str(name).map(std::borrow::Cow::into_owned);
        let chars = Chars::of_input(context.shell.programs_count_bytes());
        let status = match crate::builtin_io::scanned(&context, || parse(&args, &env, chars)) {
            Ok((o, files)) => {
                let tz = time_zone(env("TZ").as_deref());
                let places = Places::of(&context, &files);
                let out = BufWriter::with_capacity(64 * 1024, context.stdout());
                run(&o, files, out, context.stderr(), places, tz)
            }
            Err(Stop::Help) => print(&context, USAGE),
            Err(Stop::Version) => print(&context, &format!("ls (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Err(Stop::Usage(message)) => {
                let _ = writeln!(context.stderr(), "ls: {message}\nTry 'ls --help' for more information.");
                FAILURE
            }
            Err(Stop::BadArgument(message)) => {
                let _ = writeln!(context.stderr(), "ls: {message}\nTry 'ls --help' for more information.");
                1
            }
            Err(Stop::Fatal(message)) => {
                let _ = writeln!(context.stderr(), "ls: {message}");
                FAILURE
            }
        };
        Ok(ExecutionResult::new(status))
    }
}

fn print<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, text: &str) -> u8 {
    let mut out = context.stdout();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => 0,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => BROKEN_PIPE_STATUS,
        Err(e) => {
            let _ = writeln!(context.stderr(), "ls: write error: {}", describe(&e));
            FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(name: &str, style: Style) -> String {
        String::from_utf8(quotearg(name.as_bytes(), style, None)).unwrap()
    }

    #[test]
    fn quoting_styles_match_gnulib() {
        assert_eq!(q("a b", Style::ShellEscape), "'a b'");
        assert_eq!(q("ab", Style::ShellEscape), "ab");
        assert_eq!(q("a'b", Style::ShellEscape), "\"a'b\"");
        assert_eq!(q("a\nb", Style::ShellEscape), "'a'$'\\n''b'");
        assert_eq!(q("ab", Style::ShellEscapeAlways), "'ab'");
        assert_eq!(q("a\"b", Style::C), "\"a\\\"b\"");
        assert_eq!(q("a b", Style::Escape), "a b");
        assert_eq!(q("a\tb", Style::Escape), "a\\tb");
        assert_eq!(q("", Style::Shell), "''");
        assert_eq!(q("a\\b", Style::Shell), "'a\\b'");
        assert_eq!(q("x", Style::Literal), "x");
    }

    #[test]
    fn human_sizes_round_up() {
        let h = HUMAN_AUTOSCALE | HUMAN_SI | HUMAN_BASE_1024;
        assert_eq!(human(1023, h, 1, 1), "1023");
        assert_eq!(human(1024, h, 1, 1), "1.0K");
        assert_eq!(human(1025, h, 1, 1), "1.1K");
        assert_eq!(human(10 * 1024 + 1, h, 1, 1), "11K");
        assert_eq!(human(8, 0, 512, 1024), "4");
        assert_eq!(human(3, 0, 512, 1024), "2");
        assert_eq!(human(1_000_000, HUMAN_AUTOSCALE | HUMAN_SI, 1, 1), "1.0M");
    }

    #[test]
    fn patterns_hide_leading_dots_from_wildcards() {
        assert!(fnmatch(b"*.txt", b"a.txt"));
        assert!(!fnmatch(b"*.txt", b".a.txt"));
        assert!(fnmatch(b".*~", b".a~"));
        assert!(fnmatch(b"[ab]?", b"bc"));
        assert!(!fnmatch(b"[!ab]?", b"bc"));
        assert!(!fnmatch(b"a", b"ab"));
    }

    #[test]
    fn widths_reject_what_is_not_printable() {
        assert_eq!(text_width(b"abc"), 3);
        assert_eq!(text_width("\u{4e00}".as_bytes()), 2);
        assert_eq!(text_width(b"a\tb"), 0);
        assert_eq!(text_width(b"a\xffb"), 0);
    }
}
