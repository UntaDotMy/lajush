//! In-process `ls`: GNU coreutils 9.12's `ls` in the `C.UTF-8` locale. Ported from `ls.c` and gnulib's `quotearg.c` and `human.c`: the formats (`-1` by default, on a terminal `-C`, `-x`, `-m`, `-l` and its variants), sorting, the filters, `-R`, the indicators, `-s`, `-i`, every quoting style, block sizes and time styles. Windows has no POSIX modes or owners, so the long format shows what Cygwin shows: a mode made from the file's type, its read-only attribute and an executable extension; the owner and group of its security descriptor; its hard-link count, file index (`-i`) and allocated size (`-s`, `total`). `--dired` marks nothing. On Linux the mode ends in `+` or `.` where a file has an access control list or a security context, which `-Z` shows.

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
use std::sync::atomic::{self, AtomicUsize};
use std::sync::{Arc, OnceLock, Weak};
#[cfg(target_os = "linux")]
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use crate::ahead::{self, Desk, Reads};
use crate::builtin_io::{BROKEN_PIPE_STATUS, Named, Places, describe, is_link_loop, os_error_text};
use crate::clock;
use crate::getopt::{Item, Spec, argmatch, scan};
use crate::helpers;
use crate::human::Unit;
use crate::stop::Here;
use crate::utf8::Chars;

mod access;
mod colors;

pub(crate) use self::colors::host;

use self::access::Access;
use self::colors::{Colors, Part, Shown};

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

/// `quotef`: a name in front of a colon, in quotes only where it needs them, as one with a colon does.
/// @param name: the name.
pub(crate) fn quotef(name: &(impl Named + ?Sized)) -> String {
    const COLON: ByteSet = {
        let mut set = [false; 256];
        set[b':' as usize] = true;
        set
    };
    String::from_utf8_lossy(&quotearg(&name.named(), Style::ShellEscape, Some(&COLON))).into_owned()
}

/// A name as `cmp`, `diff` and `patch` show it, in quotes only where a shell would read it otherwise. @param name: the name.
pub(crate) fn shell_escaped(name: &(impl Named + ?Sized)) -> String {
    String::from_utf8_lossy(&quotearg(&name.named(), Style::ShellEscape, None)).into_owned()
}

/// What the command line asks for.
struct Options {
    /// What it was called by.
    name: &'static str,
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
    unit: Unit,
    /// Of the sizes in the long format.
    file_unit: Unit,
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
    colors: Option<Colors>,
    /// Whether where links lead decides something of the listing.
    checks_links: bool,
    /// The machine's name, where names are links to their files.
    host: Option<Vec<u8>>,
    /// What there is to say about the environment.
    complaints: Vec<String>,
}

/// What standard output is.
#[derive(Clone, Copy, Default)]
struct Screen {
    is_terminal: bool,
    columns: Option<usize>,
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

/// Finds a style of times by its name, as `x_timestyle_match` does; or gives what is wrong with it. @param style: the name; @param prefix: what may stand before each of the names; @param styles: the names.
pub(crate) fn style_of_times<T: Copy + PartialEq>(style: &str, prefix: &str, styles: &[(&str, T)]) -> Result<T, String> {
    argmatch("time style", style, styles).map_err(|e| {
        let problem = e.split(' ').next().unwrap_or("invalid");
        let names: String = styles.iter().map(|(name, _)| format!("\n  - {prefix}{name}")).collect();
        let style = quote_arg(style);
        format!(
            "{problem} argument {style} for 'time style'\nValid arguments are:{names}\n  - +FORMAT (e.g., +%H:%M) for a 'date'-style format"
        )
    })
}

/// The names it goes by. `dir` is `ls -C -b` and `vdir` is `ls -l -b`, whatever standard output is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Name {
    Ls,
    Dir,
    Vdir,
}

impl Name {
    /// @param name: what it was called by.
    fn of(name: &str) -> Self {
        match name {
            "dir" => Self::Dir,
            "vdir" => Self::Vdir,
            _ => Self::Ls,
        }
    }

    const fn text(self) -> &'static str {
        match self {
            Self::Ls => "ls",
            Self::Dir => "dir",
            Self::Vdir => "vdir",
        }
    }
}

/// Reads the options and the names. @param args: the arguments; @param env: gives an exported variable; @param chars: what a character is.
/// @param screen: what standard output is. @param name: what it was called by.
fn parse(
    args: &[String],
    env: &dyn Fn(&str) -> Option<String>,
    chars: Chars,
    screen: Screen,
    name: Name,
) -> Result<(Options, Vec<String>), Stop> {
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
    let mut unit: Option<Unit> = None;
    let mut o = Options {
        name: name.text(),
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
        unit: Unit::blocks(1024),
        file_unit: Unit::blocks(1),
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
        colors: None,
        checks_links: false,
        host: None,
        complaints: Vec::new(),
    };
    // @param name: the option. @param when: its value. @returns whether it holds.
    let holds = |name: &str, when: Option<String>| {
        let when = when.map_or(Ok(When::Always), |when| argmatch(name, &when, WHENS).map_err(Stop::BadArgument))?;
        Ok(when == When::Always || when == When::IfTty && screen.is_terminal)
    };
    let (mut has_colors, mut has_links) = (false, false);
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
                unit = Some(Unit::PEOPLE);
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
                width_opt = Some(width_of(&v).ok_or_else(|| Stop::Fatal(format!("invalid line width: {}", quote_arg(&v))))?);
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
                if holds("--classify", v)? {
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
                let size = plain_number(&v).ok_or("").and_then(|size| if is_length(size) { Ok(size) } else { Err(TOO_LARGE) });
                tabsize_opt = Some(size.map_err(|why| Stop::Fatal(format!("invalid tab size: {}{why}", quote_arg(&v))))?);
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
            Item::Long("color", v) => has_colors = holds("--color", v)?,
            Item::Long("hyperlink", v) => has_links = holds("--hyperlink", v)?,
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
                unit = Some(Unit::read(&v).map_err(|wrong| Stop::Fatal(wrong.told("--block-size", &v)))?);
            }
            Item::Long("si", _) => unit = Some(Unit::PEOPLE_SI),
            Item::Short('Z', _) | Item::Long("context", _) => o.print_scontext = true,
            Item::Long("zero", _) => {
                o.eol = 0;
                has_colors = false;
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
    }
    if let Some(unit) = unit {
        (o.unit, o.file_unit) = (unit, unit);
    } else {
        o.unit = Unit::of_environment(env, "LS_BLOCK_SIZE");
        if env("LS_BLOCK_SIZE").or_else(|| env("BLOCK_SIZE")).is_some() {
            o.file_unit = o.unit;
        }
        if kibibytes {
            o.unit = Unit::blocks(1024);
        }
    }
    let is_shown = name == Name::Ls && screen.is_terminal;
    o.format = format_opt.unwrap_or(match name {
        Name::Vdir => Format::Long,
        Name::Ls if !is_shown => Format::OnePerLine,
        Name::Ls | Name::Dir => Format::ManyPerLine,
    });
    let needs_width = matches!(o.format, Format::ManyPerLine | Format::Horizontal | Format::Commas);
    let mut linelen = width_opt;
    if needs_width || has_colors {
        linelen = linelen.or(screen.columns);
    }
    if (needs_width || has_colors)
        && linelen.is_none()
        && let Some(p) = env("COLUMNS").filter(|p| !p.is_empty())
    {
        linelen = width_of(&p);
        if linelen.is_none() {
            o.complaints.push(format!("ignoring invalid width in environment variable COLUMNS: {}", quote_arg(&p)));
        }
    }
    o.line_length = linelen.unwrap_or(80);
    if needs_width {
        o.tabsize = match tabsize_opt {
            Some(t) => t,
            None => env("TABSIZE").map_or(8, |p| {
                plain_number(&p).unwrap_or_else(|| {
                    o.complaints.push(format!("ignoring invalid tab size in environment variable TABSIZE: {}", quote_arg(&p)));
                    8
                })
            }),
        };
    }
    let hide = hide_control.or(is_shown.then_some(true));
    o.qmark_all = (hide == Some(true)).then_some(chars);
    o.qmark_newline = hide != Some(false)
        && o.eol == b'\n'
        && ((o.line_length != 0 && matches!(o.format, Format::Commas | Format::ManyPerLine | Format::Horizontal))
            || matches!(o.format, Format::OnePerLine | Format::Long));
    let wanted = env("QUOTING_STYLE").filter(|_| quoting_opt.is_none());
    if let Some(wanted) = wanted {
        quoting_opt = argmatch("", &wanted, STYLES).ok();
        if quoting_opt.is_none() {
            o.complaints.push(format!("ignoring invalid value of environment variable QUOTING_STYLE: {}", quote_arg(&wanted)));
        }
    }
    o.style = quoting_opt.unwrap_or(match name {
        Name::Ls if is_shown => Style::ShellEscape,
        Name::Ls => Style::Literal,
        Name::Dir | Name::Vdir => Style::Escape,
    });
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
            let found = style_of_times(&style, "[posix-]", styles).map_err(Stop::Usage)?;
            o.time_formats = match found {
                0 => ["%Y-%m-%d %H:%M:%S.%N %z".into(), "%Y-%m-%d %H:%M:%S.%N %z".into()],
                1 => ["%Y-%m-%d %H:%M".into(), "%Y-%m-%d %H:%M".into()],
                2 => ["%Y-%m-%d ".into(), "%m-%d %H:%M".into()],
                _ => ["%b %e  %Y".into(), "%b %e %H:%M".into()],
            };
        }
    }
    if has_colors {
        o.colors = Colors::read(env, &mut o.complaints);
    }
    if o.colors.is_some() {
        o.tabsize = 0;
    }
    o.checks_links = o.dirs_first || o.colors.as_ref().is_some_and(|colors| colors.needs_link_target(o.format == Format::Long));
    o.host = has_links.then(colors::host);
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

/// What is said of a number that a length cannot be.
const TOO_LARGE: &str = ": Value too large for defined data type";

/// Whether a number can be a length. @param number: it.
fn is_length(number: usize) -> bool {
    isize::try_from(number).is_ok()
}

/// How long lines may be; one that is too long to be a length has no end. @param spec: as it is written.
fn width_of(spec: &str) -> Option<usize> {
    plain_number(spec).map(|width| if is_length(width) { width } else { 0 })
}

/// A number as C writes them, with nothing after it. @param spec: it.
fn plain_number(spec: &str) -> Option<usize> {
    let spec = spec.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let spec = spec.strip_prefix('+').unwrap_or(spec);
    // @param letters: what stands behind the `0` in front of such a number.
    let marked = |letters: [char; 2]| spec.strip_prefix('0').and_then(|rest| rest.strip_prefix(letters));
    let (digits, base) = match (marked(['x', 'X']), marked(['b', 'B'])) {
        (Some(digits), _) => (digits, 16),
        (_, Some(digits)) => (digits, 2),
        _ => (spec, if spec.starts_with('0') { 8 } else { 10 }),
    };
    if digits.is_empty() || !digits.chars().all(|digit| digit.is_digit(base)) {
        return None;
    }
    Some(usize::from_str_radix(digits, base).unwrap_or(usize::MAX))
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
    has_capability: bool,
    /// Where it is, where its name is a link to it.
    place: Option<PathBuf>,
    quoted: i8,
    width: usize,
}

/// Where a symbolic link leads.
struct Link {
    text: Vec<u8>,
    /// The file there, where that was asked for and there is one.
    target: Option<Stat>,
}

/// So few files are asked about by their whole paths: to open their folder too would take as long.
#[cfg(windows)]
const FEW: usize = 4;

/// The folder a file is read from.
#[derive(Clone, Copy)]
struct Folder<'a> {
    /// As it is written.
    name: &'a str,
    path: &'a Path,
    /// Windows finds what is in a folder sooner from the open folder than by its whole path.
    #[cfg(windows)]
    open: Option<&'a win::Handle>,
}

/// Asks about all that a folder lists. @param folder: the folder. @param entries: what it lists. @param owner: whether for owners and groups too. @param count: how many helpers do it with this thread. @param here: what the command does.
/// @returns what the system said of each; nothing of those that nobody came to before the command was told to stop.
fn ask(folder: Folder<'_>, entries: &[Entry], owner: bool, count: usize, here: &Here) -> Vec<Option<io::Result<Stat>>> {
    let told = std::iter::repeat_with(OnceLock::new).take(entries.len()).collect();
    let asked = Asked { folder, entries, owner, next: AtomicUsize::new(0), told };
    helpers::with(&|| asked.work(here), |call| {
        call.help(count);
        asked.work(here);
    });
    asked.told.into_iter().map(OnceLock::into_inner).collect()
}

impl Options {
    /// Whether the system is asked about every file, for what is shown or for the order.
    fn needs_stat(&self) -> bool {
        matches!(self.sort, SortType::Time | SortType::Size) || self.format == Format::Long || self.print_block_size
    }

    /// Whether it is asked for owners and groups too.
    fn needs_owner(&self) -> bool {
        self.format == Format::Long && (self.print_owner || self.print_group || self.print_author)
    }
}

/// The least that a helper is called to ask about: it takes about as long to come. Windows takes some 15 µs for a file; Linux takes less than one, and is asked by one thread alone.
const FOR_ONE: usize = 8;

/// What a folder lists: its name, the name's bytes where they differ, and what kind of file it is.
type Entry = (String, Option<Box<[u8]>>, FileType);

/// Asks about all that a folder lists, by several threads.
struct Asked<'a> {
    folder: Folder<'a>,
    entries: &'a [Entry],
    /// Whether for owners and groups too.
    owner: bool,
    next: AtomicUsize,
    told: Vec<OnceLock<io::Result<Stat>>>,
}

impl Asked<'_> {
    /// Asks about one after the other until somebody has asked about each. @param here: what the command does.
    fn work(&self, here: &Here) {
        while !here.is_told()
            && let number = self.next.fetch_add(1, atomic::Ordering::Relaxed)
            && let Some((name, odd, _)) = self.entries.get(number)
        {
            let path = path_inside(self.folder.path, name, odd.as_deref());
            let _ = self.told[number].set(facts(Some(self.folder), name, &path, self.owner));
        }
    }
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

/// A folder that is to be listed.
struct Spot {
    name: String,
    /// What it is shown as, if not so.
    realname: Option<String>,
    /// Whether the command line names it.
    command_line_arg: bool,
    /// Whether its name is shown above what is in it.
    shows_name: bool,
}

/// What is still to be done.
enum Pending {
    Folder(Arc<ahead::Folder<Spot, Told>>),
    /// A folder's own folders are all listed.
    End,
}

/// What listing something came to.
#[derive(Default)]
struct Told {
    out: Vec<u8>,
    /// What went wrong, each where it is told in the output.
    complaints: Vec<(usize, String)>,
    status: u8,
    /// How many files it holds.
    len: usize,
    /// The folders to list next, the next on top.
    pending: Vec<Pending>,
    /// The device and the number of a folder, for a list of all below.
    key: Option<(u64, u64)>,
    /// Whether it is a folder that was read, and is told with its name above.
    is_named: bool,
}

/// Lists folders, each by itself.
struct Lists<'a> {
    o: &'a Options,
    places: Places,
    tz: jiff::tz::TimeZone,
    /// What was learnt of file systems, for whoever lists next.
    #[cfg(target_os = "linux")]
    marks: Mutex<Vec<access::Reader>>,
}

/// Lists files, or what is in one folder.
struct Lister<'a> {
    o: &'a Options,
    told: Told,
    files: Vec<FileInfo>,
    some_quoted: bool,
    widths: Widths,
    places: &'a Places,
    now: std::cell::Cell<SystemTime>,
    tz: &'a jiff::tz::TimeZone,
    #[cfg(target_os = "linux")]
    marks: access::Reader,
}

/// Writes what the listing comes to, in order.
struct Teller<W: Write, E: Write> {
    /// What it was called by, which its messages begin with.
    name: &'static str,
    out: W,
    err: E,
    status: u8,
    /// Whether no folder was told yet.
    is_first: bool,
    /// The folders that are being listed, with all below them.
    active: HashSet<(u64, u64)>,
    active_stack: Vec<(u64, u64)>,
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

/// A folder that is open to be listed.
#[cfg(target_os = "linux")]
struct Opened(std::fs::File);

#[cfg(target_os = "linux")]
impl Opened {
    /// Opens a folder. @param path: where it is.
    fn new(path: &Path) -> io::Result<Self> {
        let path = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()))?;
        ahead::names::open(libc::AT_FDCWD, &path, true).map(Self)
    }

    /// Its device and its number there. @param _path: where it is.
    fn key(&self, _path: &Path) -> io::Result<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        self.0.metadata().map(|meta| (meta.dev(), meta.ino()))
    }

    /// Goes through what is in it. @param take: gets the name and the kind of each.
    fn each(self, mut take: impl FnMut(OsString, FileType)) -> io::Result<()> {
        ahead::names::each(&self.0, |entry| {
            let kind = match entry.kind {
                libc::DT_FIFO => FileType::Fifo,
                libc::DT_SOCK => FileType::Socket,
                libc::DT_CHR => FileType::CharDevice,
                libc::DT_BLK => FileType::BlockDevice,
                libc::DT_LNK => FileType::Symlink,
                libc::DT_DIR => FileType::Directory,
                libc::DT_REG => FileType::Normal,
                _ => FileType::Unknown,
            };
            take(std::os::unix::ffi::OsStringExt::from_vec(entry.text.to_bytes().to_vec()), kind);
        })
    }
}

/// A folder that is open to be listed.
#[cfg(not(target_os = "linux"))]
struct Opened(std::fs::ReadDir);

#[cfg(not(target_os = "linux"))]
impl Opened {
    /// Opens a folder. @param path: where it is.
    fn new(path: &Path) -> io::Result<Self> {
        std::fs::read_dir(path).map(Self)
    }

    /// Its device and its number there. @param path: where it is.
    #[expect(clippy::unused_self, reason = "elsewhere the open folder is asked")]
    fn key(&self, path: &Path) -> io::Result<(u64, u64)> {
        win::stat(path, true, false).map(|stat| (stat.dev, stat.ino))
    }

    /// Goes through what is in it. @param take: gets the name and the kind of each.
    fn each(self, mut take: impl FnMut(OsString, FileType)) -> io::Result<()> {
        for entry in self.0 {
            let entry = entry?;
            take(entry.file_name(), entry.file_type().map_or(FileType::Unknown, entry_type));
        }
        Ok(())
    }
}

/// The kind of a file as its folder gives it. @param kind: the kind.
#[cfg(not(target_os = "linux"))]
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

/// What the system says of a file itself. @param folder: the folder it was read from. @param name: its name there. @param path: where it is. @param owner: whether its owner and group are asked for too.
fn facts(folder: Option<Folder<'_>>, name: &str, path: &Path, owner: bool) -> io::Result<Stat> {
    #[cfg(windows)]
    if let Some(open) = folder.and_then(|folder| folder.open)
        && !dot_or_dotdot(name.as_bytes())
    {
        return win::listed_in(open, name, path, owner);
    }
    #[cfg(not(windows))]
    let _ = (folder, name);
    win::listed(path, false, owner)
}

/// Whether a name is of a link that leads nowhere, or round in a circle. @param err: what reading what it leads to failed with.
fn leads_nowhere(err: &io::Error) -> bool {
    is_link_loop(err) || err.kind() == io::ErrorKind::NotFound
}

impl Lister<'_> {
    /// @param name: a path as written.
    fn path(&self, name: &str) -> PathBuf {
        self.places.path(name, cfg!(windows) || matches!(self.o.deref, Deref::Always | Deref::CommandLineArguments))
    }

    /// Reports `message` after the output so far. @param serious: whether the status is 2 rather than 1. @param message: what to say.
    fn fail(&mut self, serious: bool, message: String) {
        self.warn(message);
        self.told.status = self.told.status.max(if serious { FAILURE } else { MINOR });
    }

    /// @param message: what is wrong, but no fault.
    fn warn(&mut self, message: String) {
        self.told.complaints.push((self.told.out.len(), message));
    }

    /// `gobble_file`: adds a file to the table; returns its blocks.
    /// @param entry: what is known of it. @param folder: the folder it was read from; none for a file that the command line names. @param told: what the system said of the file itself, if it was asked already.
    fn gobble_file(&mut self, entry: Entry, folder: Option<Folder<'_>>, told: Option<io::Result<Stat>>) -> u64 {
        let (name, odd, mut ftype) = entry;
        let o = self.o;
        let command_line_arg = folder.is_none();
        let mut f = FileInfo {
            name,
            odd,
            stat: None,
            filetype: ftype,
            access: Access::Mode,
            context: None,
            link: None,
            has_capability: false,
            place: None,
            quoted: -1,
            width: 0,
        };
        if !self.some_quoted && o.align_quotes {
            f.quoted = i8::from(needs_quoting(f.bytes(), o));
            if f.quoted != 0 {
                self.some_quoted = true;
            }
        }
        let is_long = o.format == Format::Long;
        let format_needs_stat = o.needs_stat();
        let colors = o.colors.as_ref();
        let format_needs_type =
            !format_needs_stat && (o.recursive || colors.is_some() || o.dirs_first || o.indicator != Indicator::None || o.print_scontext);
        let follows_colored = colors.is_some_and(|colors| colors.follows);
        let check_stat = command_line_arg
            || format_needs_stat
            || o.host.is_some()
            || (ftype == FileType::Directory && colors.is_some_and(Colors::needs_folder_mode))
            || (format_needs_type && ftype == FileType::Unknown)
            || ((o.print_inode || format_needs_type)
                && matches!(ftype, FileType::Symlink | FileType::Unknown)
                && (o.deref == Deref::Always || follows_colored || o.checks_links))
            || o.print_inode
            || (matches!(ftype, FileType::Normal | FileType::Unknown)
                && (o.indicator == Indicator::Classify || colors.is_some_and(Colors::needs_file_mode)));
        let needs_link = is_long || o.checks_links;
        let needs_capability = colors.is_some_and(|colors| colors.has(Part::Capability));
        let path = match folder {
            _ if !(check_stat || o.print_scontext || needs_capability || (needs_link && ftype == FileType::Symlink)) => PathBuf::new(),
            Some(folder) => path_inside(folder.path, &f.name, f.odd.as_deref()),
            None => self.path(&f.name),
        };
        // @param f: the file.
        let full_name = |f: &FileInfo| match folder {
            Some(folder) if !f.name.starts_with('/') => attach(folder.name, &f.name),
            _ => f.name.clone(),
        };
        if o.host.is_some() {
            f.place = Some(crate::realpath::unlinked(&path));
        }
        let need_owner = o.needs_owner();
        let mut follows = o.deref == Deref::Always;
        if check_stat {
            let result = match o.deref {
                Deref::Always => win::listed(&path, true, need_owner),
                Deref::CommandLineArguments | Deref::CommandLineSymlinkToDir if command_line_arg => {
                    let there = win::listed(&path, true, need_owner);
                    let need_lstat = o.deref == Deref::CommandLineSymlinkToDir
                        && match &there {
                            Err(e) => leads_nowhere(e),
                            Ok(stat) => !stat.is_dir,
                        };
                    follows = !need_lstat;
                    if need_lstat { win::listed(&path, false, need_owner) } else { there }
                }
                _ => told.unwrap_or_else(|| facts(folder, &f.name, &path, need_owner)),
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
                    let e = crate::builtin_io::unix_error(&path, e);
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
        f.has_capability = needs_capability && (ftype == FileType::Normal || is_long) && colors::has_capability(&path);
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
                Err(e) => self.warn(format!("{}: {}", quotef(&full_name(&f)), os_error_text(&e))),
            }
        }
        if ftype == FileType::Symlink && needs_link {
            match std::fs::read_link(&path) {
                Ok(text) => {
                    let text = link_text(text);
                    if f.quoted == 0 && needs_quoting(&text, o) {
                        f.quoted = -1;
                    }
                    let needs_target = o.checks_links || matches!(o.indicator, Indicator::FileType | Indicator::Classify);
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
            let len = o.unit.show(blocks, 512).len();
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
            o.file_unit.show(stat.size, 1).len()
        };
        widths.file_size = widths.file_size.max(width);
    }

    /// `print_dir`. @param spot: the folder. @param here: what the thread does.
    fn print_dir(&mut self, spot: &Spot, here: &Here) {
        let Spot { name, realname, command_line_arg, shows_name } = spot;
        let (command_line_arg, o) = (*command_line_arg, self.o);
        let path = self.path(name);
        let folder = match Opened::new(&path) {
            Ok(folder) => folder,
            Err(e) => {
                let e = dir_error(&path, e);
                self.fail(command_line_arg, format!("cannot open directory {}: {}", quoteaf(name), os_error_text(&e)));
                return;
            }
        };
        if o.recursive {
            match folder.key(&path) {
                Ok(key) => self.told.key = Some(key),
                Err(e) => {
                    if e.kind() != io::ErrorKind::NotFound {
                        self.fail(
                            command_line_arg,
                            format!("cannot determine device and inode of {}: {}", quoteaf(name), os_error_text(&e)),
                        );
                    }
                    return;
                }
            }
        }
        if o.recursive || *shows_name {
            self.told.is_named = true;
            let shown = realname.as_ref().unwrap_or(name);
            let mut line = Vec::new();
            let place = o.host.as_ref().map(|_| crate::realpath::unlinked(&path));
            let name = rawbytes::encode(shown);
            self.add_name(&mut line, &name, (&o.dirname_too, -1), place.as_deref(), true, |_| {});
            line.extend_from_slice(b":\n");
            self.told.out.extend_from_slice(&line);
        }
        let mut total_blocks = 0u64;
        let mut names: Vec<(OsString, FileType)> = Vec::new();
        if o.ignore_mode == IgnoreMode::Minimal {
            names.push((".".into(), FileType::Directory));
            names.push(("..".into(), FileType::Directory));
        }
        if let Err(e) = folder.each(|name, kind| names.push((name, kind))) {
            self.fail(command_line_arg, format!("reading directory {}: {}", quoteaf(name), os_error_text(&e)));
        }
        #[cfg(windows)]
        let open = if names.len() > FEW && (o.format == Format::Long || o.sort != SortType::Name) { win::folder(&path) } else { None };
        let folder = Folder {
            name,
            path: &path,
            #[cfg(windows)]
            open: open.as_ref(),
        };
        names.retain(|(name, _)| !self.file_ignored(name.as_encoded_bytes()));
        // @param entry: what the folder gave.
        let named = |entry: (OsString, FileType)| {
            let (name, odd) = entry_name(entry.0);
            (name, odd, entry.1)
        };
        let entries: Vec<Entry> = names.into_iter().map(named).collect();
        let told = self.asked(folder, &entries, here);
        for (entry, told) in entries.into_iter().zip(told.into_iter().chain(std::iter::repeat_with(|| None))) {
            if here.is_told() {
                break;
            }
            total_blocks += self.gobble_file(entry, Some(folder), told);
        }
        self.sort_files();
        if o.recursive {
            self.extract_dirs_from_files(Some(name), false, true);
        }
        if o.format == Format::Long || o.print_block_size {
            let total = o.unit.show(total_blocks, 512);
            self.told.out.extend_from_slice(b"total ");
            self.told.out.extend_from_slice(total.as_bytes());
            self.told.out.extend_from_slice(&[o.eol]);
        }
        if !self.files.is_empty() {
            self.print_current_files();
        }
    }

    /// What the system says of each file of a folder; nothing where that is not wanted of all, or where they are few. @param folder: the folder. @param entries: what it lists. @param here: what the thread does.
    fn asked(&self, folder: Folder<'_>, entries: &[Entry], here: &Here) -> Vec<Option<io::Result<Stat>>> {
        let o = self.o;
        let count = (entries.len() / FOR_ONE).min(crate::walk::threads() - 1);
        if !cfg!(windows) || count == 0 || o.recursive || o.deref == Deref::Always || !(o.needs_stat() || o.print_inode) {
            return Vec::new();
        }
        ask(folder, entries, o.needs_owner(), count, here)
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
    /// @param dirname: the folder they were read from, if any; @param command_line_arg: whether they were named as operands. @param shows_name: whether each is told by name.
    fn extract_dirs_from_files(&mut self, dirname: Option<&str>, command_line_arg: bool, shows_name: bool) {
        if dirname.is_some() && self.o.recursive {
            // Marks the end of this directory's subdirectories.
            self.told.pending.push(Pending::End);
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
                queued.push(Pending::Folder(Arc::new(ahead::Folder::new(Spot { name, realname, command_line_arg, shows_name }))));
            }
        }
        // Pending is a stack: push so the first directory comes out first.
        self.told.pending.extend(queued);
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
                SortType::Width => a.width.cast_signed().cmp(&b.width.cast_signed()).then_with(by_name),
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
        columns(&name).wrapping_add(usize::from(is_padded))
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
    /// @param line: the line. @param name: the name. @param quoting: the bytes to escape too, and whether it may need quotes. @param place: the file, where the name is a link to it. @param may_pad: whether a blank may stand before it. @param begin: adds what stands before it, behind the blank that may stand there. @returns how many columns it takes.
    fn add_name(
        &self,
        line: &mut Vec<u8>,
        name: &[u8],
        quoting: (&ByteSet, i8),
        place: Option<&Path>,
        may_pad: bool,
        begin: impl FnOnce(&mut Vec<u8>),
    ) -> usize {
        let (shown, is_padded) = self.shown_name(name, quoting.0, quoting.1);
        let is_bare = self.o.align_quotes && self.some_quoted && !is_padded && shown.len() > 1;
        let is_padded = is_padded && may_pad;
        if is_padded {
            line.push(b' ');
        }
        begin(line);
        match place.zip(self.o.host.as_deref()) {
            None => line.extend_from_slice(&shown),
            Some((place, host)) => {
                let ends = usize::from(is_bare);
                let place = brush_core::rawbytes::os_text(place.as_os_str());
                let place = if cfg!(windows) { place.replace('\\', "/").into() } else { place };
                line.extend_from_slice(&shown[..ends]);
                line.extend_from_slice(b"\x1b]8;;file://");
                colors::add_address(line, host, false);
                if !place.starts_with('/') {
                    line.push(b'/');
                }
                colors::add_address(line, &rawbytes::encode(&place), true);
                line.extend_from_slice(b"\x1b\\");
                line.extend_from_slice(&shown[ends..shown.len() - ends]);
                line.extend_from_slice(b"\x1b]8;;\x1b\\");
                line.extend_from_slice(&shown[shown.len() - ends..]);
            }
        }
        columns(&shown).wrapping_add(usize::from(is_padded))
    }

    /// `print_name_with_quoting`: adds a file's name, or where a link leads, in its colour. @param line: the line. @param f: the file. @param link: the link, for where it leads. @param start: the column it begins in. @returns how many columns it takes.
    fn add_file_name(&self, line: &mut Vec<u8>, f: &FileInfo, link: Option<&Link>, start: usize) -> usize {
        let o = self.o;
        let name = link.map_or_else(|| f.bytes(), |link| &link.text);
        let Some(colors) = &o.colors else {
            return self.add_name(line, name, (&o.filename_too, f.quoted), f.place.as_deref(), link.is_none(), |_| {});
        };
        let names = f.stat.as_ref().map_or(0, |stat| stat.nlink);
        let shown = match link {
            Some(link) => colors::target(link, names, |stat| is_program(stat, &link.text)),
            None => {
                let target = f.link.as_ref().and_then(|link| link.target.as_ref());
                let stat = target.filter(|_| colors.follows).or(f.stat.as_deref());
                let mode = f.stat.as_ref().and(stat).map(|stat| (stat.mode_bits(is_program(stat, name)), names));
                Shown { name, kind: f.filetype, mode, has_capability: f.has_capability, leads: Some(target.is_some()) }
            }
        };
        let mut is_colored = false;
        let width = self.add_name(line, name, (&o.filename_too, f.quoted), f.place.as_deref(), link.is_none(), |line| {
            is_colored = colors.begin(line, &shown)
        });
        if is_colored {
            colors.end(line);
            if o.line_length != 0 && start / o.line_length != start.wrapping_add(width).wrapping_sub(1) / o.line_length {
                colors.clear(line);
            }
        }
        width
    }

    /// `print_current_files`.
    fn print_current_files(&mut self) {
        let o = self.o;
        let mut line = Vec::new();
        match o.format {
            Format::OnePerLine => {
                for f in &self.files {
                    line.clear();
                    self.add_name_and_frills(&mut line, f, 0);
                    line.push(o.eol);
                    self.told.out.extend_from_slice(&line);
                }
            }
            Format::ManyPerLine => {
                if o.line_length == 0 {
                    self.print_with_separator(b' ');
                } else {
                    self.print_many_per_line();
                }
            }
            Format::Horizontal => {
                if o.line_length == 0 {
                    self.print_with_separator(b' ');
                } else {
                    self.print_horizontal();
                }
            }
            Format::Commas => self.print_with_separator(b','),
            Format::Long => {
                for f in &self.files {
                    line.clear();
                    self.add_long(&mut line, f);
                    line.push(o.eol);
                    self.told.out.extend_from_slice(&line);
                }
            }
        }
    }

    /// `print_file_name_and_frills`: adds a file's name to a line, with what is shown around it. @param line: the line. @param f: the file. @param start: the column it begins in.
    fn add_name_and_frills(&self, line: &mut Vec<u8>, f: &FileInfo, start: usize) {
        let o = self.o;
        if let Some(colors) = &o.colors {
            colors.normal(line);
        }
        self.add_frills(line, f, o.format != Format::Commas);
        if o.print_scontext {
            push_right(line, context(f), if o.format == Format::Commas { 0 } else { self.widths.scontext });
            line.push(b' ');
        }
        self.add_file_name(line, f, None, start);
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
        f.stat.as_ref().map_or_else(|| "?".into(), |stat| o.unit.show(stat.blocks, 512))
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
        self.name_width(f).wrapping_add(len + usize::from(mark(f.filetype, f.is_program(), o.indicator).is_some()))
    }

    /// Goes on to a column, with tabs where they fit. @param from: the column it stands at. @param to: the column to go to.
    fn indent(&mut self, mut from: usize, to: usize) {
        let tabsize = self.o.tabsize;
        while from < to {
            if tabsize != 0 && to / tabsize > (from + 1) / tabsize {
                self.told.out.extend_from_slice(b"\t");
                from += tabsize - from % tabsize;
            } else {
                self.told.out.extend_from_slice(b" ");
                from += 1;
            }
        }
    }

    /// Prints a file's name with what is shown around it. @param i: the index of the file. @param start: the column it begins in.
    fn print_file(&mut self, i: usize, start: usize) {
        let mut text = Vec::new();
        self.add_name_and_frills(&mut text, &self.files[i], start);
        self.told.out.extend_from_slice(&text);
    }

    fn print_many_per_line(&mut self) {
        let n = self.files.len();
        let (cols, col_arr) = self.calculate_columns(true);
        let rows = n.div_ceil(cols);
        for row in 0..rows {
            let mut col = 0;
            let mut filesno = row;
            let mut pos = 0_usize;
            loop {
                let name_length = self.frills_length(&self.files[filesno]);
                let max_name_length = col_arr[col];
                col += 1;
                self.print_file(filesno, pos);
                if n - rows <= filesno {
                    break;
                }
                filesno += rows;
                self.indent(pos.wrapping_add(name_length), pos + max_name_length);
                pos += max_name_length;
            }
            self.told.out.extend_from_slice(&[self.o.eol]);
        }
    }

    fn print_horizontal(&mut self) {
        let n = self.files.len();
        let (cols, col_arr) = self.calculate_columns(false);
        let mut pos = 0_usize;
        let mut name_length = self.frills_length(&self.files[0]);
        let mut max_name_length = col_arr[0];
        self.print_file(0, 0);
        for filesno in 1..n {
            let col = filesno % cols;
            if col == 0 {
                self.told.out.extend_from_slice(&[self.o.eol]);
                pos = 0;
            } else {
                self.indent(pos.wrapping_add(name_length), pos + max_name_length);
                pos += max_name_length;
            }
            self.print_file(filesno, pos);
            name_length = self.frills_length(&self.files[filesno]);
            max_name_length = col_arr[col];
        }
        self.told.out.extend_from_slice(&[self.o.eol]);
    }

    /// Writes the names one after another, on lines of the asked width.
    /// @param sep: what stands between two names, before a blank.
    fn print_with_separator(&mut self, sep: u8) {
        let n = self.files.len();
        let line_length = self.o.line_length;
        let eol = self.o.eol;
        let mut pos = 0usize;
        for filesno in 0..n {
            let len = if line_length != 0 { self.frills_length(&self.files[filesno]) } else { 0 };
            if filesno != 0 {
                let next = 2 + usize::from(sep == b',' && filesno < n - 1);
                let end = pos.checked_add(len).and_then(|end| end.checked_add(next));
                let fits = line_length == 0 || end.is_some_and(|end| end <= line_length);
                let separator = if fits {
                    pos += 2;
                    b' '
                } else {
                    pos = 0;
                    eol
                };
                self.told.out.extend_from_slice(&[sep, separator]);
            }
            self.print_file(filesno, pos);
            pos = pos.wrapping_add(len);
        }
        self.told.out.extend_from_slice(&[eol]);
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
                    let real_length = name_length.wrapping_add(if idx == i { 0 } else { 2 });
                    if ci.cols[idx] < real_length {
                        ci.line_len = ci.line_len.wrapping_add(real_length - ci.cols[idx]);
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
        if let Some(colors) = &o.colors {
            colors.normal(line);
        }
        let before = line.len();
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
                None => o.file_unit.show(stat.size, 1),
            },
        );
        push_right(line, &size, self.widths.file_size);
        line.push(b' ');
        match time_of(stat, o.time).and_then(|t| self.format_time(t)) {
            Some(time) => line.extend_from_slice(time.as_bytes()),
            None => push_right(line, "?", self.long_time_expected_width()),
        }
        line.push(b' ');
        let start = line.len() - before;
        let width = self.add_file_name(line, f, None, start);
        match &f.link {
            Some(link) => {
                line.extend_from_slice(b" -> ");
                self.add_file_name(line, f, Some(link), start.wrapping_add(width).wrapping_add(4));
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
        clock::text(clock::since_1970(t), format, self.tz)
    }

    fn long_time_expected_width(&self) -> usize {
        clock::text((0, 0), &self.o.time_formats[0], self.tz).map_or(0, |s| text_width(s.as_bytes()))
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

/// The columns a text takes, or 0 if any byte is not a printable character. @param bytes: the text.
pub(crate) fn text_width(bytes: &[u8]) -> usize {
    printed_width(bytes).unwrap_or(0)
}

/// The columns a file's name takes. To GNU's `ls` a name with what cannot be printed takes one column less than none, and it goes on with that. @param name: the name as it is shown.
fn columns(name: &[u8]) -> usize {
    printed_width(name).unwrap_or(usize::MAX)
}

/// `mbsnwidth` with `MBSW_REJECT_INVALID` and `MBSW_REJECT_UNPRINTABLE`, as ls calls it: the columns a text takes, or nothing if any byte is not a printable character.
/// @param bytes: the text.
fn printed_width(bytes: &[u8]) -> Option<usize> {
    if bytes.iter().all(|b| (b' '..=b'~').contains(b)) {
        return Some(bytes.len());
    }
    let mut width = 0;
    let mut at = 0;
    while at < bytes.len() {
        let b = bytes[at];
        if b.is_ascii() {
            if !(b' '..=b'~').contains(&b) {
                return None;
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
            _ => return None,
        }
    }
    Some(width)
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
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_ALL_INFORMATION, FILE_OPEN_FOR_BACKUP_INTENT, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, FileAllInformation,
        FileFsVolumeInformation, NtOpenFile, NtQueryInformationFile, NtQueryVolumeInformationFile,
    };
    use windows_sys::Wdk::System::SystemServices::FILE_FS_VOLUME_INFORMATION;
    use windows_sys::Win32::Foundation::{
        CloseHandle, HANDLE, INVALID_HANDLE_VALUE, NTSTATUS, RtlNtStatusToDosError, STATUS_BUFFER_OVERFLOW, UNICODE_STRING,
    };
    use windows_sys::Win32::Security::{
        GROUP_SECURITY_INFORMATION, GetKernelObjectSecurity, GetSecurityDescriptorGroup, GetSecurityDescriptorOwner, LookupAccountSidW,
        OWNER_SECURITY_INFORMATION, PSID, SID_NAME_USE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
        OPEN_EXISTING, READ_CONTROL, SYNCHRONIZE,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    pub(crate) struct Handle(pub(crate) HANDLE);

    // SAFETY: the system lets any thread use a handle, several at once too.
    unsafe impl Send for Handle {}
    // SAFETY: as above.
    unsafe impl Sync for Handle {}

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle came from CreateFileW and is closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Opens a file or a folder. @param path: where it is; @param follow: whether a link is taken for what it leads to; @param access: what for.
    pub(crate) fn open(path: &Path, follow: bool, access: u32) -> io::Result<Handle> {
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

    /// When a file was made. @param path: the file. @param follow: whether to answer for what a link leads to.
    pub(crate) fn born(path: &Path, follow: bool) -> Option<SystemTime> {
        if follow { std::fs::metadata(path) } else { std::fs::symlink_metadata(path) }.ok()?.created().ok()
    }

    /// The file's information. @param path: the file. @param follow: whether a link is followed. @param owner: whether its owner and group are read too.
    pub(crate) fn stat(path: &Path, follow: bool, owner: bool) -> io::Result<Stat> {
        let (file, stat) = opened(path, follow, owner, |access| open(path, follow, access))?;
        Ok(Stat { dev: u64::from(volume(&file)?), ..stat })
    }

    /// As [`stat`], but without the number of the volume, for which the system has to be asked once more. @param path: the file. @param follow: whether a link is followed. @param owner: whether its owner and group are read too.
    pub(crate) fn listed(path: &Path, follow: bool, owner: bool) -> io::Result<Stat> {
        opened(path, follow, owner, |access| open(path, follow, access)).map(|(_, stat)| stat)
    }

    /// As [`listed`] for what an open folder lists, links not followed. @param folder: the folder. @param name: the file's name there. @param path: the file. @param owner: whether its owner and group are read too.
    pub(crate) fn listed_in(folder: &Handle, name: &str, path: &Path, owner: bool) -> io::Result<Stat> {
        opened(path, false, owner, |access| open_in(folder, name, access)).map(|(_, stat)| stat)
    }

    /// Opens a folder to open what is in it. @param path: where it is.
    pub(crate) fn folder(path: &Path) -> Option<Handle> {
        open(path, true, FILE_TRAVERSE | SYNCHRONIZE).ok()
    }

    /// Opens what an open folder lists. @param folder: the folder. @param name: the very name that it has there. @param access: what for.
    fn open_in(folder: &Handle, name: &str, access: u32) -> io::Result<Handle> {
        const OPTIONS: u32 = FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT;
        let mut name: Vec<u16> = name.encode_utf16().collect();
        let len = u16::try_from(size_of_val(&*name)).map_err(|_| io::Error::from(io::ErrorKind::InvalidFilename))?;
        let name = UNICODE_STRING { Length: len, MaximumLength: len, Buffer: name.as_mut_ptr() };
        let what = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: folder.0,
            ObjectName: &raw const name,
            Attributes: 0,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        let (mut state, mut file) = (IO_STATUS_BLOCK::default(), std::ptr::null_mut());
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        // SAFETY: the folder is open, and all that is given stays until the call is over, the name behind its pointer too.
        let status = unsafe { NtOpenFile(&raw mut file, access | SYNCHRONIZE, &raw const what, &raw mut state, share, OPTIONS) };
        if status < 0 { Err(error(status)) } else { Ok(Handle(file)) }
    }

    /// The error that a status of the system's stands for. @param status: it.
    fn error(status: NTSTATUS) -> io::Error {
        // SAFETY: any status may be asked about.
        io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) }.cast_signed())
    }

    /// The number of the volume that a file is on, whose name need not have room in the answer. @param file: the open file.
    fn volume(file: &Handle) -> io::Result<u32> {
        let mut state = IO_STATUS_BLOCK::default();
        let mut info = FILE_FS_VOLUME_INFORMATION::default();
        let len = size_of::<FILE_FS_VOLUME_INFORMATION>() as u32;
        // SAFETY: the handle is open, and the structures are as large as is said.
        let status = unsafe { NtQueryVolumeInformationFile(file.0, &raw mut state, (&raw mut info).cast(), len, FileFsVolumeInformation) };
        if status < 0 && status != STATUS_BUFFER_OVERFLOW { Err(error(status)) } else { Ok(info.VolumeSerialNumber) }
    }

    /// Opens a file and asks for all that one question tells; only its name, which comes last, need not have room. @param path: the file. @param follow: whether a link is followed. @param owner: whether its owner and group are read too. @param open: opens it for some access.
    fn opened(path: &Path, follow: bool, owner: bool, open: impl Fn(u32) -> io::Result<Handle>) -> io::Result<(Handle, Stat)> {
        let (file, with_owner) = if owner {
            match open(FILE_READ_ATTRIBUTES | READ_CONTROL) {
                Ok(file) => (file, true),
                Err(_) => (open(FILE_READ_ATTRIBUTES)?, false),
            }
        } else {
            (open(FILE_READ_ATTRIBUTES)?, false)
        };
        let mut state = IO_STATUS_BLOCK::default();
        let mut info = FILE_ALL_INFORMATION::default();
        let len = size_of::<FILE_ALL_INFORMATION>() as u32;
        // SAFETY: the handle is open, and the structures are as large as is said.
        let status = unsafe { NtQueryInformationFile(file.0, &raw mut state, (&raw mut info).cast(), len, FileAllInformation) };
        if status < 0 && status != STATUS_BUFFER_OVERFLOW {
            return Err(error(status));
        }
        let (basic, standard) = (info.BasicInformation, info.StandardInformation);
        let attrs = basic.FileAttributes;
        let mut stat = Stat {
            is_dir: attrs & FILE_ATTRIBUTE_DIRECTORY != 0,
            is_symlink: !follow && attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 && is_link_reparse(path),
            readonly: attrs & FILE_ATTRIBUTE_READONLY != 0,
            size: standard.EndOfFile.cast_unsigned(),
            blocks: u64::try_from(standard.AllocationSize).unwrap_or(0).div_ceil(512),
            nlink: u64::from(standard.NumberOfLinks),
            ino: info.InternalInformation.IndexNumber.cast_unsigned(),
            mtime: filetime(basic.LastWriteTime),
            atime: filetime(basic.LastAccessTime),
            btime: filetime(basic.CreationTime),
            ctime: filetime(basic.ChangeTime).or_else(|| filetime(basic.LastWriteTime)),
            ..Stat::default()
        };
        if stat.is_symlink {
            stat.is_dir = false;
            stat.blocks = 0;
            stat.size = crate::builtin_io::link_size(path);
        }
        if with_owner {
            (stat.owner, stat.group) = owners(&file);
        }
        Ok((file, stat))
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
        const WHAT: u32 = OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION;
        let mut few = [0_u64; 32];
        let mut many = Vec::new();
        let mut needed = 0;
        let mut told = few.as_mut_ptr().cast();
        // SAFETY: the handle is open, and the room as large as is said.
        let mut done = unsafe { GetKernelObjectSecurity(h.0, WHAT, told, size_of_val(&few) as u32, &raw mut needed) };
        if done == 0 && needed as usize > size_of_val(&few) {
            many.resize((needed as usize).div_ceil(8), 0_u64);
            told = many.as_mut_ptr().cast();
            // SAFETY: as above.
            done = unsafe { GetKernelObjectSecurity(h.0, WHAT, told, size_of_val(&*many) as u32, &raw mut needed) };
        }
        if done == 0 {
            return (None, None);
        }
        let (mut owner, mut group): (PSID, PSID) = (std::ptr::null_mut(), std::ptr::null_mut());
        let mut is_default = 0;
        // SAFETY: the call above filled the room, into which both answers point.
        unsafe { GetSecurityDescriptorOwner(told, &raw mut owner, &raw mut is_default) };
        // SAFETY: as above.
        unsafe { GetSecurityDescriptorGroup(told, &raw mut group, &raw mut is_default) };
        (sid_name(owner), sid_name(group))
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
    use brush_core::sys::accounts;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::io;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    /// The file's information. @param path: where it is. @param follow: whether a link is followed. @param owner: whether the names of its owner and group are read too.
    pub(crate) fn stat(path: &Path, follow: bool, owner: bool) -> io::Result<Stat> {
        #[cfg(target_os = "linux")]
        if let Some(told) = told(path, follow, libc::STATX_BASIC_STATS | libc::STATX_BTIME) {
            return told.map(|told| from_told(&told, owner));
        }
        let m = if follow { std::fs::metadata(path)? } else { std::fs::symlink_metadata(path)? };
        Ok(Stat { btime: born(path, follow), ..from_metadata(&m, owner) })
    }

    pub(crate) use stat as listed;

    /// What `statx` tells of a file, or nothing where the system has no such call or a sandbox takes it away. The standard library does not use it in a program linked with musl.
    /// @param path: the file. @param follow: whether to answer for what a link leads to. @param wanted: what to ask for.
    #[cfg(target_os = "linux")]
    fn told(path: &Path, follow: bool, wanted: u32) -> Option<io::Result<libc::statx>> {
        let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
        let way = if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
        // SAFETY: a structure of zeros is a valid one, the path ends in a NUL, and both are there for the call.
        let (status, told) = unsafe {
            let mut told: libc::statx = std::mem::zeroed();
            (libc::statx(libc::AT_FDCWD, path.as_ptr(), way, wanted, &raw mut told), told)
        };
        if status == 0 {
            return Some(Ok(told));
        }
        let error = io::Error::last_os_error();
        (!matches!(error.raw_os_error(), Some(libc::ENOSYS | libc::EPERM))).then_some(Err(error))
    }

    /// When a file was made. @param told: what `statx` told of it.
    #[cfg(target_os = "linux")]
    fn made(told: &libc::statx) -> Option<SystemTime> {
        (told.stx_mask & libc::STATX_BTIME != 0).then(|| time(told.stx_btime.tv_sec, told.stx_btime.tv_nsec.into()))?
    }

    /// When a file was made, if its file system keeps that. @param path: the file. @param follow: whether to answer for what a link leads to.
    #[cfg(target_os = "linux")]
    pub(crate) fn born(path: &Path, follow: bool) -> Option<SystemTime> {
        made(&told(path, follow, libc::STATX_BTIME)?.ok()?)
    }

    /// @param told: what `statx` told of a file. @param owner: whether to look the owner up.
    #[cfg(target_os = "linux")]
    fn from_told(told: &libc::statx, owner: bool) -> Stat {
        let mode = u32::from(told.stx_mode);
        let kind = mode & libc::S_IFMT;
        // @param at: a time.
        let when = |at: &libc::statx_timestamp| time(at.tv_sec, at.tv_nsec.into());
        Stat {
            is_dir: kind == libc::S_IFDIR,
            is_symlink: kind == libc::S_IFLNK,
            readonly: mode & 0o222 == 0,
            mode: Some(mode),
            size: told.stx_size,
            blocks: told.stx_blocks,
            nlink: told.stx_nlink.into(),
            ino: told.stx_ino,
            dev: libc::makedev(told.stx_dev_major, told.stx_dev_minor),
            rdev: libc::makedev(told.stx_rdev_major, told.stx_rdev_minor),
            io_size: told.stx_blksize.into(),
            mtime: when(&told.stx_mtime),
            atime: when(&told.stx_atime),
            ctime: when(&told.stx_ctime),
            btime: made(told),
            owner: if owner { account(false, told.stx_uid) } else { None },
            group: if owner { account(true, told.stx_gid) } else { None },
            owner_id: told.stx_uid.into(),
            group_id: told.stx_gid.into(),
        }
    }

    /// When a file was made, if its file system keeps that. @param path: the file. @param follow: whether to answer for what a link leads to.
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn born(path: &Path, follow: bool) -> Option<SystemTime> {
        if follow { std::fs::metadata(path) } else { std::fs::symlink_metadata(path) }.ok()?.created().ok()
    }

    /// [`stat`]'s answer for metadata already read, without when the file was made ([`born`]).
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
            btime: None,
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
    pub(crate) fn account(is_group: bool, id: u32) -> Option<Arc<str>> {
        NAMES.with_borrow_mut(|(since, names)| {
            if since.is_none_or(|since| since.elapsed() > Duration::from_secs(1)) {
                names.clear();
                *since = Some(Instant::now());
            }
            names.entry((is_group, id)).or_insert_with(|| if is_group { group_name(id) } else { user_name(id) }.map(Arc::from)).clone()
        })
    }

    /// The name of a user, if the system knows one. @param uid: their number.
    fn user_name(uid: u32) -> Option<String> {
        accounts::user_by_id(uid).map(|user| user.name.to_string_lossy().into_owned())
    }

    /// The number of a user, if the system knows the name. @param name: the user's.
    pub(crate) fn user_id(name: &str) -> Option<u32> {
        accounts::user_by_name(name.as_ref()).map(|user| user.uid)
    }

    /// The number of a group, if the system knows the name. @param name: the group's.
    pub(crate) fn group_id(name: &str) -> Option<u32> {
        accounts::group_by_name(name.as_ref()).map(|group| group.gid)
    }

    /// The name of a group, if the system knows one. @param gid: its number.
    fn group_name(gid: u32) -> Option<String> {
        accounts::group_by_id(gid).map(|group| group.name.to_string_lossy().into_owned())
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

impl<'a> Lists<'a> {
    /// What lists something by itself.
    fn lister(&'a self) -> Lister<'a> {
        Lister {
            o: self.o,
            told: Told::default(),
            files: Vec::new(),
            some_quoted: false,
            widths: Widths::default(),
            places: &self.places,
            now: std::cell::Cell::new(SystemTime::now()),
            tz: &self.tz,
            #[cfg(target_os = "linux")]
            marks: self.marks.lock().unwrap_or_else(PoisonError::into_inner).pop().unwrap_or_default(),
        }
    }

    /// What a listing came to. @param lister: what made it.
    fn done(&self, lister: Lister<'_>) -> Told {
        #[cfg(target_os = "linux")]
        self.marks.lock().unwrap_or_else(PoisonError::into_inner).push(lister.marks);
        Told { len: lister.files.len(), ..lister.told }
    }

    /// Lists the operands, or the current folder where there are none. @param files: the operands.
    fn operands(&self, files: Vec<String>) -> Told {
        let mut ls = self.lister();
        let (o, n_files) = (self.o, files.len());
        if files.is_empty() && o.immediate_dirs {
            ls.gobble_file((".".into(), None, FileType::Directory), None, None);
        } else if files.is_empty() {
            let here = Spot { name: ".".into(), realname: None, command_line_arg: true, shows_name: false };
            ls.told.pending.push(Pending::Folder(Arc::new(ahead::Folder::new(here))));
        }
        for name in files {
            let odd = match rawbytes::encode(&name) {
                Cow::Borrowed(_) => None,
                Cow::Owned(bytes) => Some(bytes.into_boxed_slice()),
            };
            ls.gobble_file((name, odd, FileType::Unknown), None, None);
        }
        if !ls.files.is_empty() {
            ls.sort_files();
        }
        if !o.immediate_dirs {
            ls.extract_dirs_from_files(None, true, n_files > 1);
        }
        if !ls.files.is_empty() {
            ls.print_current_files();
            if !ls.told.pending.is_empty() {
                ls.told.out.push(b'\n');
            }
        }
        self.done(ls)
    }
}

impl Reads for Lists<'_> {
    type Spot = Spot;
    type Listing = Told;

    /// @param spot: the folder. @param here: what the thread does.
    fn read(&self, spot: &Spot, here: &Here) -> Told {
        let mut ls = self.lister();
        ls.print_dir(spot, here);
        self.done(ls)
    }

    /// @param told: what a folder came to.
    fn len(told: &Told) -> usize {
        told.len
    }

    /// Not with links followed, which may lead round in a circle, nor with colours, the first of which is told otherwise. @param told: what a folder came to.
    fn below(&self, told: &Told) -> Vec<Weak<ahead::Folder<Spot, Told>>> {
        if self.o.deref == Deref::Always || self.o.colors.is_some() {
            return Vec::new();
        }
        // @param pending: what may be a folder.
        let folder_of = |pending: &Pending| match pending {
            Pending::Folder(folder) => Some(Arc::downgrade(folder)),
            Pending::End => None,
        };
        told.pending.iter().filter_map(folder_of).collect()
    }
}

impl<W: Write, E: Write> Teller<W, E> {
    /// Says what is wrong, after the output so far. @param message: that.
    fn warn(&mut self, message: &str) {
        let _ = self.out.flush();
        let _ = writeln!(self.err, "{}: {message}", self.name);
    }

    /// Writes what something came to. @param told: that.
    fn tell(&mut self, told: &Told) -> io::Result<()> {
        let mut from = 0;
        for (at, complaint) in &told.complaints {
            self.out.write_all(&told.out[from..*at])?;
            self.warn(complaint);
            from = *at;
        }
        self.status = self.status.max(told.status);
        self.out.write_all(&told.out[from..])
    }

    /// Lists the operands and the folders among them. @param desk: has the folders listed. @param here: what the thread does. @param files: the operands. @param start: starts the helpers.
    fn list(&mut self, desk: &Desk<'_, Lists<'_>>, here: &Here, files: Vec<String>, start: &mut dyn FnMut()) -> io::Result<()> {
        let told = desk.reader.operands(files);
        self.tell(&told)?;
        let mut pending = told.pending;
        while let Some(next) = pending.pop() {
            crate::stop::check();
            let Pending::Folder(folder) = next else {
                if let Some(key) = self.active_stack.pop() {
                    self.active.remove(&key);
                }
                continue;
            };
            let told = desk.listing(&folder, here);
            crate::stop::check();
            desk.is_used(told.len);
            if let Some(key) = told.key {
                if key.1 != 0 && !self.active.insert(key) {
                    self.warn(&format!("{}: not listing already-listed directory", quotef(&folder.name)));
                    self.status = FAILURE;
                    continue;
                }
                self.active_stack.push(key);
            }
            if told.is_named && !std::mem::take(&mut self.is_first) {
                self.out.write_all(b"\n")?;
            }
            self.tell(&told)?;
            pending.extend(told.pending);
            if desk.wants_help() {
                start();
            }
        }
        Ok(())
    }
}

/// Runs `ls` as GNU's `main` does; returns its status.
/// @param o: what is asked for; @param files: the operands; @param out: standard output; @param err: standard error; @param places: where they are; @param tz: the time zone.
fn run<W: Write, E: Write>(o: &Options, files: Vec<String>, out: W, err: E, places: Places, tz: jiff::tz::TimeZone) -> u8 {
    let lists = Lists {
        o,
        places,
        tz,
        #[cfg(target_os = "linux")]
        marks: Mutex::default(),
    };
    let (desk, here) = (Desk::new(&lists), Here::now());
    let mut teller = Teller { name: o.name, out, err, status: 0, is_first: true, active: HashSet::new(), active_stack: Vec::new() };
    for complaint in &o.complaints {
        teller.warn(complaint);
    }
    let listed = desk.run(&here, |start| teller.list(&desk, &here, files, start)).and_then(|()| {
        let mut end = Vec::new();
        if let Some(colors) = &o.colors {
            colors.finish(&mut end);
        }
        teller.out.write_all(&end)?;
        teller.out.flush()
    });
    match listed {
        Ok(()) => teller.status,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => BROKEN_PIPE_STATUS,
        Err(e) => {
            let _ = writeln!(teller.err, "{}: write error: {}", teller.name, describe(&e));
            FAILURE
        }
    }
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
        let called = Name::of(&context.command_name);
        let name = called.text();
        // The raw text: names carry the bytes the shell carries.
        let args: Vec<String> = self.args.iter().map(ToString::to_string).collect();
        // @param name: the variable.
        let env = |name: &str| context.shell.exported_str(name).map(std::borrow::Cow::into_owned);
        let chars = Chars::of_input(context.shell.programs_count_bytes());
        let out = context.try_fd(brush_core::openfiles::OpenFiles::STDOUT_FD).filter(brush_core::openfiles::OpenFile::is_terminal);
        let screen = Screen { is_terminal: out.is_some(), columns: out.as_ref().and_then(brush_core::sys::terminal::get_columns) };
        let status = match crate::builtin_io::scanned(&context, || parse(&args, &env, chars, screen, called)) {
            Ok((o, files)) => {
                let tz = time_zone(env("TZ").as_deref());
                let places = Places::of(&context, &files);
                let out = BufWriter::with_capacity(64 * 1024, context.stdout());
                run(&o, files, out, context.stderr(), places, tz)
            }
            Err(Stop::Help) => print(&context, &USAGE.replacen("Usage: ls", &format!("Usage: {name}"), 1)),
            Err(Stop::Version) => print(&context, &format!("{name} (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Err(Stop::Usage(message)) => {
                let _ = writeln!(context.stderr(), "{name}: {message}\nTry '{name} --help' for more information.");
                FAILURE
            }
            Err(Stop::BadArgument(message)) => {
                let _ = writeln!(context.stderr(), "{name}: {message}\nTry '{name} --help' for more information.");
                1
            }
            Err(Stop::Fatal(message)) => {
                let _ = writeln!(context.stderr(), "{name}: {message}");
                FAILURE
            }
        };
        Ok(ExecutionResult::new(status))
    }
}

/// Prints a text; returns the status. @param context: the command. @param text: what to print.
fn print<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, text: &str) -> u8 {
    let mut out = context.stdout();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => 0,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => BROKEN_PIPE_STATUS,
        Err(e) => {
            let _ = writeln!(context.stderr(), "{}: write error: {}", context.command_name, describe(&e));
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

    /// Several threads ask about a long folder: each file is told of what is its own, in the order of the folder.
    #[test]
    fn each_file_of_a_long_folder_is_told_of_its_own() {
        let path = std::env::temp_dir().join(format!("lajush_ls_asked_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        // @param number: of a file. @returns its entry; the last few are not there.
        let entry = |number: usize| (format!("f{number}"), None, FileType::Normal);
        let entries: Vec<Entry> = (0..FOR_ONE * 4 + 3).map(entry).collect();
        let there = entries.len() - 3;
        for (number, (name, ..)) in entries[..there].iter().enumerate() {
            std::fs::write(path.join(name), vec![b'x'; number % 97]).unwrap();
        }
        #[cfg(windows)]
        let open = win::folder(&path);
        let folder = Folder {
            name: "",
            path: &path,
            #[cfg(windows)]
            open: open.as_ref(),
        };
        let here = Here::now();
        for count in [0, 1, 3] {
            let told = ask(folder, &entries, true, count, &here);
            let sizes: Vec<_> = told.into_iter().map(|told| told.unwrap().ok().map(|stat| stat.size)).collect();
            let right: Vec<_> = (0..entries.len()).map(|number| (number < there).then_some(number as u64 % 97)).collect();
            assert_eq!(sizes, right, "{count} helpers");
        }
        std::fs::remove_dir_all(&path).unwrap();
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
