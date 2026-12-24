//! `find` built in: GNU findutils 4.11.0's `find`, run in process.
//!
//! The command line is read as GNU reads it: leading `-H`, `-L`, `-P`, `-D`
//! and `-O`; then the starting points (every word up to the first that
//! looks like an expression); then the expression. Options, tests, actions
//! and the operators `( )`, `!` / `-not`, `-a` / `-and`, `-o` / `-or` and
//! `,` combine with GNU's precedence, an implicit `-a` between primaries and
//! a default `-print` when no action prints; a malformed expression gets
//! GNU's message for it.
//!
//! The tree is walked depth first in the order Windows lists a directory
//! (alphabetical on NTFS; GNU on Linux follows the file system's own order),
//! each directory before its entries unless `-depth` or `-delete`.
//!
//! Every test and action of findutils 4.11.0 is here except `-context`,
//! refused as GNU refuses it without SELinux (`%Z` prints nothing). Windows
//! has no Unix modes, owners or inodes, so:
//! - a mode is the one `ls -l` shows here (Cygwin's): `rw-r--r--`,
//!   `r--r--r--` when read-only, `x` for directories and `.exe`, `.com`,
//!   `.bat` and `.cmd`; `-perm`, `%m` and `%M` read it, `-executable`
//!   and `-writable` follow it;
//! - `-user` and `-group` take an account name (compared ignoring case) or
//!   the number `ls -n` shows; `%u`, `%g`, `%U` and `%G` print the same;
//! - `%i`, `-inum` and `-samefile` use the file index, `%D` the volume serial
//!   number; `-fstype` and `%F` the volume's file system in lower case
//!   (`ntfs`, `refs`, `fat32`, `exfat`).
//!
//! `-exec`, `-execdir`, `-ok` and `-okdir` run their command as GNU's
//! `execvp` would find it ([`crate::program`]): a program on PATH or a
//! built-in that stands for one, never a shell function or a shell-only
//! built-in such as `cd`. Built-ins run in process, `-execdir`'s in the
//! file's directory. `-execdir` does not check PATH for relative
//! directories as GNU does. Warnings are off unless `-warn` is given (GNU
//! turns them on when standard input is a terminal); `-D` and `-O` are
//! accepted and do nothing.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, FileType, Metadata};
use std::future::Future;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::SystemTime;

use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::{self, CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::stack::{self, Branch};
use brush_core::strftime::Moment;
use brush_core::{ExecutionResult, rawbytes};
use regex_automata::meta;
use regex_syntax::hir::{Hir, Look};

use crate::backtrack::Backtrack;
use crate::builtin_io::{About, BROKEN_PIPE_STATUS, Places, gnu_quote, is_link_loop, is_separator, link_text, os_error_text};
use crate::clock;
use crate::fnmatch::Wild;
use crate::gnu_regex::{self, Syntax};
use crate::index::{self, Kind as Listed, View};
use crate::ls::{self, Stat};
use crate::mounts::Kinds;
use crate::program::findable;
use crate::stop::Watched;
use crate::text_out::TextOut;
use crate::utf8::Chars;
use crate::when;

/// Seconds in a day, and nanoseconds in a second: times are nanoseconds
/// since the epoch.
const DAY: i128 = 86_400;
const NANOS: i128 = 1_000_000_000;

/// The most bytes of file names one `-exec ... +` command takes: Windows
/// limits a command line to 32767 characters.
const MAX_BATCH: usize = 30_000;

/// GNU's usage text.
const USAGE: &str = "Usage: find [-H] [-L] [-P] [-Olevel] [-D debugopts] [path...] [expression]

Default path is the current directory; default expression is -print.
Expression may consist of: operators, options, tests, and actions.

Operators (decreasing precedence; -and is implicit where no others are given):
      ( EXPR )   ! EXPR   -not EXPR   EXPR1 -a EXPR2   EXPR1 -and EXPR2
      EXPR1 -o EXPR2   EXPR1 -or EXPR2   EXPR1 , EXPR2

Positional options (always true):
      -daystart -follow -nowarn -regextype -warn

Normal options (always true, specified before other expressions):
      -depth -files0-from FILE -maxdepth LEVELS -mindepth LEVELS
      -mount -noleaf -xdev -ignore_readdir_race -noignore_readdir_race

Tests (N can be +N or -N or N):
      -amin N -anewer FILE -atime N -cmin N -cnewer FILE -context CONTEXT
      -ctime N -empty -false -fstype TYPE -gid N -group NAME -ilname PATTERN
      -iname PATTERN -inum N -iwholename PATTERN -iregex PATTERN
      -links N -lname PATTERN -mmin N -mtime N -name PATTERN -newer FILE
      -newerXY REFERENCE -nouser -nogroup -path PATTERN -perm [-/]MODE
      -regex PATTERN -readable -writable -executable
      -wholename PATTERN -size N[bcwkMG] -true -type [bcdpflsD] -uid N
      -used N -user NAME -xtype [bcdpfls]

Actions:
      -delete -print0 -printf FORMAT -fprintf FILE FORMAT -print
      -fprint0 FILE -fprint FILE -ls -fls FILE -prune -quit
      -exec COMMAND ; -exec COMMAND {} + -ok COMMAND ;
      -execdir COMMAND ; -execdir COMMAND {} + -okdir COMMAND ;

Other common options:
      --help                   display this help and exit
      --version                output version information and exit


In -newerXY, XY stands for the combination [aBcm][aBcmt]; see find(1).

";

/// The regular expression syntaxes `-regextype` names, in GNU's order.
const REGEX_TYPES: &[(&str, RegexType)] = &[
    ("findutils-default", RegexType::Emacs),
    ("awk", RegexType::Extended),
    ("ed", RegexType::Basic),
    ("egrep", RegexType::Extended),
    ("emacs", RegexType::Emacs),
    ("gnu-awk", RegexType::Extended),
    ("grep", RegexType::Basic),
    ("posix-awk", RegexType::Extended),
    ("posix-basic", RegexType::Basic),
    ("posix-egrep", RegexType::Extended),
    ("posix-extended", RegexType::Extended),
    ("posix-minimal-basic", RegexType::Basic),
    ("sed", RegexType::Basic),
];

/// A failure that ends `find` before it walks: the whole text for standard
/// error, each line with its `find: ` prefix.
#[derive(Debug)]
struct Fatal(String);

fn fatal(message: impl std::fmt::Display) -> Fatal {
    Fatal(format!("find: {message}\n"))
}

/// A file name quoted for a message.
/// @param name: it.
fn quoted(name: &str) -> String {
    gnu_quote(name)
}

/// @param t: nanoseconds since 1970; @returns the seconds and the rest, if the system can count so far.
fn split(t: i128) -> Option<(i64, u32)> {
    Some((i64::try_from(t.div_euclid(NANOS)).ok()?, u32::try_from(t.rem_euclid(NANOS)).ok()?))
}

/// Nanoseconds since the epoch. @param t: the time.
fn nanos(t: SystemTime) -> i128 {
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => i128::try_from(d.as_nanos()).unwrap_or(i128::MAX),
        Err(e) => -i128::try_from(e.duration().as_nanos()).unwrap_or(i128::MAX),
    }
}

/// A comparison `+N`, `-N` or `N` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cmp {
    Lt,
    Eq,
    Gt,
}

impl Cmp {
    /// The comparison a leading `+` or `-` asks for, and the rest.
    fn split(text: &str) -> (Cmp, &str) {
        match text.as_bytes().first() {
            Some(b'+') => (Cmp::Gt, &text[1..]),
            Some(b'-') => (Cmp::Lt, &text[1..]),
            _ => (Cmp::Eq, text),
        }
    }

    fn holds(self, limit: u64, value: u64) -> bool {
        match self {
            Cmp::Gt => value > limit,
            Cmp::Lt => value < limit,
            Cmp::Eq => value == limit,
        }
    }
}

/// One of a file's times.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Which {
    Access,
    Birth,
    Change,
    Modify,
}

/// Which symbolic links are followed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Follow {
    /// `-P`, the default.
    Never,
    /// `-H`: the starting points only.
    Args,
    /// `-L` or `-follow`.
    Always,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RegexType {
    /// GNU Emacs syntax, `find`'s default: BRE with `+` and `?` as operators.
    Emacs,
    Basic,
    Extended,
}

/// A compiled `-regex`: it must match the whole path.
enum PathRegex {
    Automata(meta::Regex),
    Backtrack(Backtrack),
}

impl PathRegex {
    /// @param pattern: it as written. @param syntax: how it is written. @param fold: whether it takes no notice of case. @param chars: what a character is.
    fn new(pattern: &str, syntax: RegexType, fold: bool, chars: Chars) -> Result<PathRegex, String> {
        let text = if syntax == RegexType::Emacs { emacs_to_basic(pattern) } else { pattern.to_string() };
        let kind = if syntax == RegexType::Extended { Syntax::Extended } else { Syntax::Basic };
        let parsed = gnu_regex::parse_sed(&text, kind, fold, false, chars)?;
        let hir = Hir::concat(vec![Hir::look(Look::Start), parsed.hir, Hir::look(Look::End)]);
        if parsed.backrefs {
            return Ok(PathRegex::Backtrack(Backtrack::new(&hir, fold, chars)));
        }
        crate::posix_match::automata(&hir, chars).map(PathRegex::Automata)
    }

    fn is_match(&self, hay: &[u8]) -> bool {
        match self {
            PathRegex::Automata(re) => re.is_match(hay),
            PathRegex::Backtrack(b) => b.search(hay, 0, hay.len()).is_some(),
        }
    }
}

/// An Emacs pattern in GNU BRE: the same but for `+` and `?`, operators
/// bare in Emacs and escaped in BRE.
fn emacs_to_basic(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len() + 4);
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => match chars.get(i + 1) {
                Some(&c @ ('+' | '?')) => {
                    out.push(c);
                    i += 2;
                }
                Some(&c) => {
                    out.push('\\');
                    out.push(c);
                    i += 2;
                }
                None => {
                    out.push('\\');
                    i += 1;
                }
            },
            c @ ('+' | '?') => {
                out.push('\\');
                out.push(c);
                i += 1;
            }
            '[' => {
                // A bracket expression is copied as it is.
                let start = i;
                i += 1;
                if chars.get(i) == Some(&'^') {
                    i += 1;
                }
                if chars.get(i) == Some(&']') {
                    i += 1;
                }
                while i < chars.len() && chars[i] != ']' {
                    if chars[i] == '[' && matches!(chars.get(i + 1), Some(':' | '.' | '=')) {
                        let close = chars[i + 1];
                        let mut j = i + 2;
                        while j + 1 < chars.len() && (chars[j] != close || chars[j + 1] != ']') {
                            j += 1;
                        }
                        i = j + 2;
                    } else {
                        i += 1;
                    }
                }
                i = (i + 1).min(chars.len());
                out.extend(&chars[start..i]);
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// How `-perm` compares.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PermKind {
    /// `MODE`: exactly these bits.
    Exact,
    /// `-MODE`: all of these bits.
    All,
    /// `/MODE`: any of these bits.
    Any,
}

/// Where an action writes.
#[derive(Clone, Copy, Debug)]
enum Out {
    Stdout,
    Stderr,
    File(usize),
}

/// A piece of a `-printf` format.
#[derive(Debug)]
enum Segment {
    Plain(Vec<u8>),
    /// Text, then the end of the format (`\c`).
    Stop(Vec<u8>),
    /// `%` with its flags, width and precision, its letter and, for `%A`,
    /// `%B`, `%C` and `%T`, the time letter.
    Directive {
        spec: String,
        conv: char,
        aux: char,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ExecKind {
    Exec,
    ExecDir,
    Ok,
    OkDir,
}

/// `-exec` and its kin.
#[derive(Debug)]
struct Exec {
    kind: ExecKind,
    /// The command's words; with `+`, without the final `{}`.
    words: Vec<String>,
    /// Ended by `+`: file names are gathered into one command.
    multiple: bool,
    batch: Vec<String>,
    batch_len: usize,
    batch_dir: Option<PathBuf>,
}

impl Exec {
    fn in_dir(&self) -> bool {
        matches!(self.kind, ExecKind::ExecDir | ExecKind::OkDir)
    }
}

/// A test or an action.
enum Test {
    True,
    False,
    Name(Wild),
    Path(Wild),
    LinkName(Wild),
    Regex(Box<PathRegex>),
    Type {
        letters: Vec<char>,
        xtype: bool,
    },
    Size {
        cmp: Cmp,
        n: u64,
        unit: u64,
    },
    /// `-atime` and kin: `reference` and the comparison as GNU's
    /// `pred_timewindow` takes them.
    Window {
        which: Which,
        cmp: Cmp,
        reference: i128,
        window: i128,
    },
    Newer {
        which: Which,
        reference: i128,
    },
    Used {
        cmp: Cmp,
        reference: i128,
    },
    Empty,
    Readable,
    Writable,
    Executable,
    Links(Cmp, u64),
    Inum(Cmp, u64),
    Uid(Cmp, u64),
    Gid(Cmp, u64),
    User(String),
    Group(String),
    NoUser,
    NoGroup,
    SameFile {
        dev: u64,
        ino: u64,
    },
    Perm {
        kind: PermKind,
        file: u32,
        dir: u32,
    },
    FsType(String),
    Prune,
    Quit,
    Delete,
    Print {
        out: Out,
        zero: bool,
    },
    Printf {
        out: Out,
        format: Vec<Segment>,
    },
    Ls(Out),
    Exec(Box<Exec>),
}

impl Test {
    /// Whether it stands in for the default `-print`.
    fn prints(&self) -> bool {
        matches!(self, Test::Print { .. } | Test::Printf { .. } | Test::Ls(_) | Test::Exec(_) | Test::Delete)
    }

    /// Whether a file's name and kind, which its folder tells, are not enough for it.
    fn reads_status(&self) -> bool {
        match self {
            Test::True | Test::False | Test::Name(_) | Test::Path(_) | Test::LinkName(_) | Test::Regex(_) | Test::Type { .. } => false,
            Test::Prune | Test::Quit | Test::Delete | Test::Print { .. } | Test::Exec(_) => false,
            Test::Printf { format, .. } => {
                format.iter().any(|segment| matches!(segment, Segment::Directive { conv, .. } if !"%dfhHlpPyY".contains(*conv)))
            }
            _ => true,
        }
    }
}

/// A token of the expression as typed.
enum Kind {
    Primary(Option<Box<Test>>),
    Not,
    And,
    Or,
    Comma,
    Open,
    Close,
}

struct Tok {
    kind: Kind,
    name: String,
    /// Added by `find`, not typed.
    artificial: bool,
}

impl Tok {
    fn new(kind: Kind, name: &str, artificial: bool) -> Tok {
        Tok { kind, name: name.to_string(), artificial }
    }

    /// GNU's precedence: higher binds tighter.
    fn prec(&self) -> u8 {
        match self.kind {
            Kind::Comma => 1,
            Kind::Or => 2,
            Kind::And => 3,
            Kind::Not => 4,
            _ => 0,
        }
    }

    fn is_operator(&self) -> bool {
        matches!(self.kind, Kind::Not | Kind::And | Kind::Or | Kind::Comma)
    }
}

/// The expression tree.
enum Expr {
    Test(Box<Test>),
    Not(Branch<Expr>),
    Both(Joint, Branch<Expr>, Branch<Expr>),
}

impl Default for Expr {
    fn default() -> Self {
        Expr::Test(Box::new(Test::False))
    }
}

/// What an expression comes to before a file's status is read.
enum Early {
    Known(bool),
    /// A test that reads the status is met.
    AsksStatus,
}

/// What joins two parts of an expression.
#[derive(Clone, Copy)]
enum Joint {
    And,
    Or,
    Comma,
}

impl Joint {
    /// Whether the second part is looked at. @param first: what the first came to.
    fn goes_on(self, first: bool) -> bool {
        match self {
            Joint::And => first,
            Joint::Or => !first,
            Joint::Comma => true,
        }
    }
}

impl Expr {
    /// Every `-exec`-like action, left to right.
    /// @param all: gets them.
    fn execs<'e>(&'e mut self, all: &mut Vec<&'e mut Exec>) {
        match self {
            Expr::Test(t) => {
                if let Test::Exec(x) = &mut **t {
                    all.push(x);
                }
            }
            Expr::Not(a) => stack::with_room(|| a.execs(all)),
            Expr::Both(_, a, b) => stack::with_room(|| {
                a.execs(all);
                b.execs(all);
            }),
        }
    }

    /// What it comes to for a file of which only the name and the kind are known, as far as that goes: with `-type f -size +1M` no folder's
    /// status is read. @param path: the file's path. @param kind: its kind.
    fn early(&self, path: &str, kind: FileType) -> Early {
        match self {
            Expr::Test(t) => match &**t {
                t if t.reads_status() => Early::AsksStatus,
                Test::False => Early::Known(false),
                Test::Name(wild) => Early::Known(wild.fits(match_name(path))),
                Test::Path(wild) => Early::Known(wild.fits(path)),
                Test::Type { letters, xtype: false } => Early::Known(letters.contains(&type_letter(kind))),
                Test::LinkName(_) | Test::Regex(_) | Test::Type { .. } | Test::Delete | Test::Exec(_) => Early::AsksStatus,
                _ => Early::Known(true),
            },
            Expr::Not(a) => match stack::with_room(|| a.early(path, kind)) {
                Early::Known(is_so) => Early::Known(!is_so),
                Early::AsksStatus => Early::AsksStatus,
            },
            Expr::Both(joint, a, b) => match stack::with_room(|| a.early(path, kind)) {
                Early::Known(first) if joint.goes_on(first) => stack::with_room(|| b.early(path, kind)),
                known => known,
            },
        }
    }

    /// Whether any of its tests is one that `is_such` holds for. @param is_such: what is asked of each.
    fn any(&self, is_such: fn(&Test) -> bool) -> bool {
        match self {
            Expr::Test(t) => is_such(t),
            Expr::Not(a) => stack::with_room(|| a.any(is_such)),
            Expr::Both(_, a, b) => stack::with_room(|| a.any(is_such) || b.any(is_such)),
        }
    }
}

/// Builds the tree from the tokens as GNU's `get_expr` and `scan_rest` do,
/// with their messages.
struct TreeBuilder {
    toks: Vec<Tok>,
    at: usize,
}

impl TreeBuilder {
    /// Reads an expression, as far as its operators bind tighter than the one before it.
    /// @param prev_prec: how tightly that one binds; @param prev: which token it is.
    fn get_expr(&mut self, prev_prec: u8, prev: Option<usize>) -> Result<Expr, Fatal> {
        stack::try_with_room(|| self.read_expr(prev_prec, prev)).unwrap_or_else(|| Err(fatal("the expression is nested too deeply")))
    }

    /// Does the work of [`Self::get_expr`]. @param prev_prec: as there; @param prev: as there.
    fn read_expr(&mut self, prev_prec: u8, prev: Option<usize>) -> Result<Expr, Fatal> {
        let Some(this) = self.toks.get(self.at) else { return Err(fatal("invalid expression")) };
        let expr = match this.kind {
            Kind::And | Kind::Or | Kind::Comma => {
                return Err(fatal(format!("invalid expression; you have used a binary operator '{}' with nothing before it.", this.name)));
            }
            Kind::Close => {
                let Some(p) = prev else {
                    return Err(fatal(format!("invalid expression: expected expression before closing parentheses '{}'.", this.name)));
                };
                let p = &self.toks[p];
                if p.is_operator() && !this.artificial {
                    return Err(fatal(format!("expected an expression between '{}' and ')'", p.name)));
                }
                if this.artificial {
                    return Err(fatal(format!("expected an expression after '{}'", p.name)));
                }
                return Err(fatal("invalid expression; you have too many ')'"));
            }
            Kind::Primary(_) => {
                let Kind::Primary(test) = &mut self.toks[self.at].kind else { unreachable!() };
                let test = test.take().expect("a primary is read once");
                self.at += 1;
                Expr::Test(test)
            }
            Kind::Not => {
                let me = self.at;
                self.at += 1;
                Expr::Not(Branch::new(self.get_expr(4, Some(me))?))
            }
            Kind::Open => {
                let me = self.at;
                if self.toks.get(me + 1).is_none_or(|n| n.artificial) {
                    return Err(fatal(format!(
                        "invalid expression; expected to find a ')' but didn't see one. Perhaps you need an extra predicate after '{}'",
                        this.name
                    )));
                }
                self.at += 1;
                if matches!(self.toks[self.at].kind, Kind::Close) {
                    if self.toks[me].artificial {
                        return Err(fatal(format!(
                            "invalid expression: expected expression before closing parentheses '{}'.",
                            self.toks[self.at].name
                        )));
                    }
                    return Err(fatal("invalid expression; empty parentheses are not allowed."));
                }
                let inner = self.get_expr(0, Some(me))?;
                if !self.toks.get(self.at).is_some_and(|t| matches!(t.kind, Kind::Close)) {
                    return Err(fatal("invalid expression; I was expecting to find a ')' somewhere but did not see one."));
                }
                self.at += 1;
                inner
            }
        };
        match self.toks.get(self.at) {
            Some(t) if t.prec() > prev_prec => self.scan_rest(expr, prev_prec),
            _ => Ok(expr),
        }
    }

    /// Reads what follows an expression, as far as its operators bind tighter than the one before it.
    /// @param head: what stands before; @param prev_prec: how tightly the operator before it binds.
    fn scan_rest(&mut self, head: Expr, prev_prec: u8) -> Result<Expr, Fatal> {
        let mut tree = head;
        while let Some(t) = self.toks.get(self.at) {
            if t.prec() <= prev_prec {
                break;
            }
            let op = self.at;
            let prec = t.prec();
            let joint = match t.kind {
                Kind::And => Joint::And,
                Kind::Or => Joint::Or,
                Kind::Comma => Joint::Comma,
                Kind::Close => return Ok(tree),
                _ => return Err(fatal("invalid expression")),
            };
            self.at += 1;
            let right = self.get_expr(prec, Some(op))?;
            tree = Expr::Both(joint, Branch::new(tree), Branch::new(right));
        }
        Ok(tree)
    }
}

/// GNU's `looks_like_expression`: whether `arg` starts the expression
/// rather than naming a file; `leading` while reading starting points.
fn looks_like_expression(arg: &str, leading: bool) -> bool {
    match arg.as_bytes() {
        [b'-', _, ..] => true,
        [b')' | b',', rest @ ..] => rest.is_empty() && !leading,
        [b'!' | b'(', rest @ ..] => rest.is_empty(),
        _ => false,
    }
}

/// What a word of the expression is, as GNU's parser table classes it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Option,
    Positional,
    Punctuation,
    Test,
    Action,
}

/// The class of a primary named without its first `-`.
fn class_of(key: &str) -> Option<Class> {
    Some(match key {
        "d"
        | "depth"
        | "files0-from"
        | "ignore_readdir_race"
        | "maxdepth"
        | "mindepth"
        | "mount"
        | "noleaf"
        | "noignore_readdir_race"
        | "xdev"
        | "help"
        | "-help"
        | "version"
        | "-version" => Class::Option,
        "daystart" | "follow" | "nowarn" | "regextype" | "warn" => Class::Positional,
        "!" | "not" | "(" | ")" | "," | "a" | "and" | "o" | "or" => Class::Punctuation,
        "amin" | "anewer" | "atime" | "cmin" | "cnewer" | "ctime" | "context" | "empty" | "executable" | "false" | "fstype" | "gid"
        | "group" | "ilname" | "iname" | "inum" | "ipath" | "iregex" | "iwholename" | "links" | "lname" | "mmin" | "mtime" | "name"
        | "newer" | "nogroup" | "nouser" | "path" | "perm" | "readable" | "regex" | "samefile" | "size" | "true" | "type" | "uid"
        | "used" | "user" | "wholename" | "writable" | "xtype" => Class::Test,
        "delete" | "exec" | "execdir" | "fls" | "fprint" | "fprint0" | "fprintf" | "ls" | "ok" | "okdir" | "print" | "print0"
        | "printf" | "prune" | "quit" => Class::Action,
        _ => return None,
    })
}

/// What `find` needs from the shell to read its command line.
struct Host {
    /// The shell's working directory.
    places: Places,
    tz: jiff::tz::TimeZone,
    now: SystemTime,
    /// What a character is.
    chars: Chars,
}

impl Host {
    /// @param name: a path as written; @param is_followed: whether it is followed where it is a link.
    fn path(&self, name: &str, is_followed: bool) -> PathBuf {
        self.places.path(name, is_followed)
    }

    /// A time shown by a format; nothing in a year that no system can count. @param t: nanoseconds since 1970; @param format: the format.
    fn shown(&self, t: i128, format: &str) -> Option<String> {
        clock::text(split(t)?, format, &self.tz)
    }
}

/// Global options.
struct Options {
    maxdepth: usize,
    mindepth: usize,
    /// Each directory after its entries (`-depth`, `-delete`).
    depth_first: bool,
    explicit_depth: bool,
    follow: Follow,
    xdev: bool,
    warnings: bool,
    regex: RegexType,
    /// GNU's `cur_day_start`: a day before now, or the start of tomorrow
    /// after `-daystart`.
    day_start: i128,
    full_days: bool,
    files0_from: Option<String>,
}

/// A command line read.
enum Parsed {
    Run(Box<Program>),
    Help,
    Version,
}

struct Program {
    starts: Vec<String>,
    expr: Expr,
    o: Options,
    files: Vec<BufWriter<File>>,
    /// Whether some `-execdir ... +` gathers names.
    execdir_batches: bool,
}

/// Reads the command line as GNU does.
struct Parser<'a> {
    args: &'a [String],
    at: usize,
    host: &'a Host,
    toks: Vec<Tok>,
    o: Options,
    first_nonoption: Option<String>,
    /// Warnings so far, each line `find: `-prefixed.
    messages: String,
    files: Vec<(PathBuf, BufWriter<File>)>,
}

/// Reads `args`; returns the warnings to print, then the result.
fn parse(args: &[String], host: &Host) -> (String, Result<Parsed, Fatal>) {
    let now = nanos(host.now);
    let mut p = Parser {
        args,
        at: 0,
        host,
        toks: Vec::new(),
        o: Options {
            maxdepth: usize::MAX,
            mindepth: 0,
            depth_first: false,
            explicit_depth: false,
            follow: Follow::Never,
            xdev: false,
            warnings: false,
            regex: RegexType::Emacs,
            day_start: now - DAY * NANOS,
            full_days: false,
            files0_from: None,
        },
        first_nonoption: None,
        messages: String::new(),
        files: Vec::new(),
    };
    let result = p.run();
    (p.messages, result)
}

impl Parser<'_> {
    fn warn(&mut self, text: impl std::fmt::Display) {
        self.messages.push_str(&format!("find: {text}\n"));
    }

    fn arg(&mut self) -> Option<String> {
        let a = self.args.get(self.at)?.clone();
        self.at += 1;
        Some(a)
    }

    /// Adds a token, with the implicit `-a` GNU puts before a primary, `!`
    /// or `(` that follows a primary or `)`.
    fn push(&mut self, kind: Kind) {
        let joins = matches!(kind, Kind::Primary(_) | Kind::Not | Kind::Open);
        if joins && self.toks.last().is_some_and(|t| matches!(t.kind, Kind::Primary(_) | Kind::Close)) {
            self.toks.push(Tok::new(Kind::And, "-a", false));
        }
        self.toks.push(Tok::new(kind, "", false));
    }

    fn primary(&mut self, test: Test) -> Result<bool, Fatal> {
        self.push(Kind::Primary(Some(Box::new(test))));
        Ok(true)
    }

    /// GNU's `parse_noop`: an option stands in the expression as `-true`.
    fn noop(&mut self) -> Result<bool, Fatal> {
        self.primary(Test::True)
    }

    fn run(&mut self) -> Result<Parsed, Fatal> {
        while let Some(a) = self.args.get(self.at) {
            match a.as_str() {
                "-H" => self.o.follow = Follow::Args,
                "-L" => self.o.follow = Follow::Always,
                "-P" => self.o.follow = Follow::Never,
                "--" => {
                    self.at += 1;
                    break;
                }
                "-D" => {
                    if self.at + 1 >= self.args.len() {
                        return Err(Fatal("find: Missing argument after the -D option.\nTry 'find --help' for more information.\n".into()));
                    }
                    self.at += 1;
                }
                a if a.starts_with("-O") => {}
                _ => break,
            }
            self.at += 1;
        }
        let mut starts = Vec::new();
        while let Some(a) = self.args.get(self.at).filter(|a| !looks_like_expression(a, true)) {
            starts.push(a.clone());
            self.at += 1;
        }
        self.toks.push(Tok::new(Kind::Open, "(", true));
        while let Some(arg) = self.args.get(self.at).cloned() {
            if !looks_like_expression(&arg, false) {
                let mut text = format!("find: paths must precede expression: `{arg}'\n");
                if fs::symlink_metadata(self.host.path(&arg, false)).is_ok() {
                    let last = self.toks.last().map_or("", |t| t.name.as_str());
                    text.push_str(&format!("find: possible unquoted pattern after predicate `{last}'?\n"));
                }
                return Err(Fatal(text));
            }
            let newer_xy = arg.starts_with("-newer") && arg.len() == 8;
            let key = arg.strip_prefix('-').unwrap_or(&arg).to_string();
            let class = if newer_xy {
                Class::Test
            } else {
                let Some(class) = class_of(&key) else {
                    return Err(fatal(format!("unknown predicate `{arg}'")));
                };
                if arg.starts_with('-') && matches!(key.as_str(), "!" | "," | "(" | ")") {
                    self.warn(format!(
                        "warning: operator '{arg}' (with leading dash '-') will no longer be accepted in future findutils releases!"
                    ));
                }
                class
            };
            match class {
                Class::Positional => {}
                Class::Option => {
                    if let Some(first) = &self.first_nonoption
                        && self.o.warnings
                    {
                        let first = first.clone();
                        self.warn(format!(
                            "warning: you have specified the global option {arg} after the argument {first}, but global options are not positional, i.e., {arg} affects tests specified before it as well as those specified after it.  Please specify global options before other arguments."
                        ));
                    }
                }
                _ => {
                    if self.first_nonoption.is_none() {
                        self.first_nonoption = Some(arg.clone());
                    }
                }
            }
            if !newer_xy {
                self.at += 1;
            }
            let before = self.at;
            let done = if newer_xy { self.newer_xy(&arg)? } else { self.predicate(&key, &arg)? };
            match done {
                Some(Stop::Help) => return Ok(Parsed::Help),
                Some(Stop::Version) => return Ok(Parsed::Version),
                None => {}
                Some(Stop::Invalid) => {
                    return Err(match self.args.get(self.at) {
                        Some(_) if newer_xy && self.at == before => fatal(format!("invalid predicate `{arg}'")),
                        Some(a) => fatal(format!("invalid argument `{a}' to `{arg}'")),
                        None => fatal(format!("missing argument to `{arg}'")),
                    });
                }
            }
            if let Some(last) = self.toks.last_mut() {
                last.name = arg.clone();
            }
        }
        // The tree: `( expression ) -print` unless an action prints.
        if self.toks.len() == 1 {
            self.toks.clear();
            self.push(Kind::Primary(Some(Box::new(Test::Print { out: Out::Stdout, zero: false }))));
            if let Some(last) = self.toks.last_mut() {
                last.name = "-print".into();
            }
        } else if self.toks.iter().any(|t| matches!(&t.kind, Kind::Primary(Some(t)) if t.prints())) {
            self.toks.remove(0);
        } else {
            // `( expression ) -a -print`: the `-a` comes as after any `)`.
            self.toks.push(Tok::new(Kind::Close, ")", true));
            self.push(Kind::Primary(Some(Box::new(Test::Print { out: Out::Stdout, zero: false }))));
            if let Some(last) = self.toks.last_mut() {
                last.name = "-print".into();
                last.artificial = true;
            }
        }
        let has = |toks: &[Tok], f: fn(&Test) -> bool| toks.iter().any(|t| matches!(&t.kind, Kind::Primary(Some(test)) if f(test)));
        if has(&self.toks, |t| matches!(t, Test::Delete)) && has(&self.toks, |t| matches!(t, Test::Prune)) && !self.o.explicit_depth {
            return Err(fatal(
                "The -delete action automatically turns on -depth, but -prune does nothing when -depth is in effect.  If you want to carry on anyway, just explicitly use the -depth option.",
            ));
        }
        let execdir_batches = has(&self.toks, |t| matches!(t, Test::Exec(x) if x.multiple && x.in_dir()));
        let mut builder = TreeBuilder { toks: std::mem::take(&mut self.toks), at: 0 };
        let expr = builder.get_expr(0, None)?;
        if let Some(left) = builder.toks.get(builder.at) {
            if matches!(left.kind, Kind::Close) {
                return Err(fatal("you have too many ')'"));
            }
            return Err(fatal(format!("unexpected extra predicate '{}'", left.name)));
        }
        let o = std::mem::replace(
            &mut self.o,
            Options {
                maxdepth: 0,
                mindepth: 0,
                depth_first: false,
                explicit_depth: false,
                follow: Follow::Never,
                xdev: false,
                warnings: false,
                regex: RegexType::Emacs,
                day_start: 0,
                full_days: false,
                files0_from: None,
            },
        );
        let files = std::mem::take(&mut self.files).into_iter().map(|(_, w)| w).collect();
        Ok(Parsed::Run(Box::new(Program { starts, expr, o, files, execdir_batches })))
    }

    /// Reads one primary after its name; `Some(Stop::Invalid)` when its argument is missing or bad (GNU then says which).
    /// @param key: the name without its dashes; @param name: the name as it is written.
    fn predicate(&mut self, key: &str, name: &str) -> Result<Option<Stop>, Fatal> {
        let ok = match key {
            "help" | "-help" => return Ok(Some(Stop::Help)),
            "version" | "-version" => return Ok(Some(Stop::Version)),
            "d" => {
                if self.o.warnings {
                    self.warn(
                        "warning: the -d option is deprecated; please use -depth instead, because the latter is a POSIX-compliant feature.",
                    );
                }
                self.o.depth_first = true;
                self.o.explicit_depth = true;
                self.noop()?
            }
            "depth" => {
                self.o.depth_first = true;
                self.o.explicit_depth = true;
                self.noop()?
            }
            "files0-from" => match self.arg() {
                Some(file) => {
                    self.o.files0_from = Some(file);
                    true
                }
                None => false,
            },
            "ignore_readdir_race" | "noignore_readdir_race" | "noleaf" => self.noop()?,
            "maxdepth" | "mindepth" => {
                let Some(text) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let depth = (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())).then(|| text.parse::<usize>().ok()).flatten();
                let Some(depth) = depth else {
                    return Err(fatal(format!("Expected a positive decimal integer argument to {name}, but got {}", quoted(&text))));
                };
                if key == "maxdepth" {
                    self.o.maxdepth = depth;
                } else {
                    self.o.mindepth = depth;
                }
                self.noop()?
            }
            "mount" | "xdev" => {
                self.o.xdev = true;
                self.noop()?
            }
            "daystart" => {
                if !self.o.full_days {
                    let tomorrow = self.o.day_start + DAY * NANOS;
                    let whole = tomorrow.div_euclid(NANOS) * NANOS;
                    let into_day = split(whole).map_or(0, |then| Moment::new(then.0, &self.host.tz).second);
                    self.o.day_start = whole - i128::from(into_day) * NANOS;
                    self.o.full_days = true;
                }
                true
            }
            "follow" => {
                self.o.follow = Follow::Always;
                self.noop()?
            }
            "nowarn" => {
                self.o.warnings = false;
                self.noop()?
            }
            "warn" => {
                self.o.warnings = true;
                self.noop()?
            }
            "regextype" => {
                let Some(text) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let Some(&(_, kind)) = REGEX_TYPES.iter().find(|(n, _)| *n == text) else {
                    let valid: Vec<String> = REGEX_TYPES.iter().map(|(n, _)| quoted(n)).collect();
                    return Err(fatal(format!("Unknown regular expression type {}; valid types are {}.", quoted(&text), valid.join(", "))));
                };
                self.o.regex = kind;
                self.noop()?
            }
            "!" | "not" => {
                self.push(Kind::Not);
                true
            }
            "(" => {
                self.push(Kind::Open);
                true
            }
            ")" => {
                self.toks.push(Tok::new(Kind::Close, "", false));
                true
            }
            "," => {
                self.toks.push(Tok::new(Kind::Comma, "", false));
                true
            }
            "a" | "and" => {
                self.toks.push(Tok::new(Kind::And, "", false));
                true
            }
            "o" | "or" => {
                self.toks.push(Tok::new(Kind::Or, "", false));
                true
            }
            "true" => self.primary(Test::True)?,
            "false" => self.primary(Test::False)?,
            "name" | "iname" => {
                let Some(pattern) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                if self.o.warnings && pattern.contains('/') && pattern != "/" {
                    let alt = if key == "name" { "-wholename" } else { "-iwholename" };
                    self.warn(format!(
                        "warning: {} matches against basenames only, but the given pattern contains a directory separator ({}), thus the expression will evaluate to false all the time.  Did you mean {}?",
                        quoted(name),
                        quoted("/"),
                        quoted(alt)
                    ));
                }
                self.primary(Test::Name(Wild::new(&pattern, key == "iname", self.host.chars)))?
            }
            "path" | "wholename" | "ipath" | "iwholename" => {
                let Some(pattern) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                self.primary(Test::Path(Wild::new(&pattern, key.starts_with('i'), self.host.chars)))?
            }
            "lname" | "ilname" => {
                let Some(pattern) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                self.primary(Test::LinkName(Wild::new(&pattern, key == "ilname", self.host.chars)))?
            }
            "regex" | "iregex" => {
                let Some(pattern) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let re = PathRegex::new(&pattern, self.o.regex, key == "iregex", self.host.chars).map_err(fatal)?;
                self.primary(Test::Regex(Box::new(re)))?
            }
            "type" | "xtype" => {
                let Some(text) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let letters = type_letters(&text, name)?;
                self.primary(Test::Type { letters, xtype: key == "xtype" })?
            }
            "size" => {
                let Some(text) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let test = size_test(&text)?;
                self.primary(test)?
            }
            "empty" => self.primary(Test::Empty)?,
            "readable" => self.primary(Test::Readable)?,
            "writable" => self.primary(Test::Writable)?,
            "executable" => self.primary(Test::Executable)?,
            "nouser" => self.primary(Test::NoUser)?,
            "nogroup" => self.primary(Test::NoGroup)?,
            "links" | "inum" | "uid" | "gid" => {
                let Some(text) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let (cmp, digits) = Cmp::split(&text);
                let Some(n) = number(digits) else {
                    self.at -= 1;
                    return Ok(Some(Stop::Invalid));
                };
                let test = match key {
                    "links" => Test::Links(cmp, n),
                    "inum" => Test::Inum(cmp, n),
                    "uid" => Test::Uid(cmp, n),
                    _ => Test::Gid(cmp, n),
                };
                self.primary(test)?
            }
            "user" | "group" => {
                let Some(text) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                if text.is_empty() {
                    let what = if key == "user" { "user name or UID" } else { "group name or GID" };
                    return Err(fatal(format!("invalid {what} argument to -{key}: {}", quoted(&text))));
                }
                self.primary(if key == "user" { Test::User(text) } else { Test::Group(text) })?
            }
            "perm" => {
                let Some(text) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let test = self.perm(&text)?;
                self.primary(test)?
            }
            "newer" | "anewer" | "cnewer" => {
                let Some(file) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let reference = self.file_time(&file, Which::Modify)?;
                let which = match key {
                    "anewer" => Which::Access,
                    "cnewer" => Which::Change,
                    _ => Which::Modify,
                };
                self.primary(Test::Newer { which, reference })?
            }
            "atime" | "ctime" | "mtime" | "amin" | "cmin" | "mmin" => {
                let Some(text) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let which = match key.as_bytes()[0] {
                    b'a' => Which::Access,
                    b'c' => Which::Change,
                    _ => Which::Modify,
                };
                let minutes = key.ends_with("min");
                let (origin, unit) = if minutes {
                    (self.o.day_start + DAY * NANOS, 60)
                } else if text.starts_with('-') {
                    (self.o.day_start + (DAY - 1) * NANOS, DAY)
                } else {
                    (self.o.day_start, DAY)
                };
                let Some((cmp, reference)) = relative(&text, origin, unit)? else {
                    self.at -= 1;
                    return Ok(Some(Stop::Invalid));
                };
                let window = if minutes { 60 } else { DAY } * NANOS;
                self.primary(Test::Window { which, cmp, reference, window })?
            }
            "used" => {
                let Some(text) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let Some((cmp, reference)) = relative(&text, 0, DAY)? else {
                    self.at -= 1;
                    return Ok(Some(Stop::Invalid));
                };
                self.primary(Test::Used { cmp, reference })?
            }
            "samefile" => {
                let Some(file) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let follow = self.o.follow != Follow::Never;
                let stat = ls::win::stat(&self.host.path(&file, follow), follow, false)
                    .map_err(|e| fatal(format!("{}: {}", quoted(&file), os_error_text(&e))))?;
                self.primary(Test::SameFile { dev: stat.dev, ino: stat.ino })?
            }
            "fstype" => {
                let Some(text) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                self.primary(Test::FsType(text))?
            }
            "context" => return Err(fatal("invalid predicate -context: SELinux is not enabled.")),
            "delete" => {
                self.o.depth_first = true;
                self.primary(Test::Delete)?
            }
            "exec" => return self.exec(ExecKind::Exec),
            "execdir" => return self.exec(ExecKind::ExecDir),
            "ok" => return self.exec(ExecKind::Ok),
            "okdir" => return self.exec(ExecKind::OkDir),
            "print" => self.primary(Test::Print { out: Out::Stdout, zero: false })?,
            "print0" => self.primary(Test::Print { out: Out::Stdout, zero: true })?,
            "ls" => self.primary(Test::Ls(Out::Stdout))?,
            "fprint" | "fprint0" | "fls" => {
                let Some(file) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let out = self.output(&file)?;
                self.primary(match key {
                    "fls" => Test::Ls(out),
                    _ => Test::Print { out, zero: key == "fprint0" },
                })?
            }
            "printf" => {
                let Some(text) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let format = self.format(&text)?;
                self.primary(Test::Printf { out: Out::Stdout, format })?
            }
            "fprintf" => {
                let Some(file) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let out = self.output(&file)?;
                let Some(text) = self.arg() else { return Ok(Some(Stop::Invalid)) };
                let format = self.format(&text)?;
                self.primary(Test::Printf { out, format })?
            }
            "prune" => self.primary(Test::Prune)?,
            "quit" => self.primary(Test::Quit)?,
            _ => return Err(fatal(format!("unknown predicate `{name}'"))),
        };
        Ok((!ok).then_some(Stop::Invalid))
    }

    /// `-newerXY REFERENCE`. @param name: the test as written.
    fn newer_xy(&mut self, name: &str) -> Result<Option<Stop>, Fatal> {
        let b = name.as_bytes();
        let valid = |c: u8| b"aBcmt".contains(&c);
        if b[6] == b't' || !valid(b[6]) || !valid(b[7]) {
            return Ok(Some(Stop::Invalid));
        }
        self.at += 1;
        let Some(reference) = self.arg() else {
            return Err(fatal(format!("The {} test needs to be followed by an argument", quoted(name))));
        };
        let which = match b[6] {
            b'a' => Which::Access,
            b'B' => Which::Birth,
            b'c' => Which::Change,
            _ => Which::Modify,
        };
        let time = if b[7] == b't' {
            let date = when::meant(&reference, clock::since_1970(self.host.now), &self.host.tz);
            let Some(date) = date else {
                return Err(fatal(format!("I cannot figure out how to interpret {} as a date or time", quoted(&reference))));
            };
            i128::from(date.0) * NANOS + i128::from(date.1)
        } else {
            let y = match b[7] {
                b'a' => Which::Access,
                b'B' => Which::Birth,
                b'c' => Which::Change,
                _ => Which::Modify,
            };
            self.file_time(&reference, y)?
        };
        self.primary(Test::Newer { which, reference: time })?;
        Ok(None)
    }

    /// A reference file's time, for `-newer` and kin. @param file: the file; @param which: which of its times.
    fn file_time(&self, file: &str, which: Which) -> Result<i128, Fatal> {
        let follow = self.o.follow != Follow::Never;
        let path = self.host.path(file, follow);
        // @param e: what the system said.
        let missing = |e: io::Error| fatal(format!("{}: {}", quoted(file), os_error_text(&e)));
        let meta = if follow { fs::metadata(&path) } else { fs::symlink_metadata(&path) }.about(&path).map_err(missing)?;
        let time = match which {
            Which::Access => meta.accessed().ok(),
            Which::Birth => ls::win::born(&path, follow),
            Which::Modify => meta.modified().ok(),
            Which::Change => ls::win::stat(&path, follow, false).map_err(missing)?.ctime,
        };
        match time {
            Some(t) => Ok(nanos(t)),
            None => Err(fatal(format!("Cannot obtain birth time of file {}", quoted(file)))),
        }
    }

    /// `-exec` and kin: the command up to `;`, or to `+` after a lone `{}`.
    fn exec(&mut self, kind: ExecKind) -> Result<Option<Stop>, Fatal> {
        let start = self.at;
        let plus_ok = matches!(kind, ExecKind::Exec | ExecKind::ExecDir);
        let in_dir = matches!(kind, ExecKind::ExecDir | ExecKind::OkDir);
        let mut end = start;
        let mut prev_braces = false;
        let mut braces = 0;
        let mut multiple = false;
        while let Some(a) = self.args.get(end) {
            if a == ";" {
                break;
            }
            if plus_ok && prev_braces && a == "+" {
                multiple = true;
                break;
            }
            prev_braces = false;
            if a.contains("{}") {
                prev_braces = a == "{}";
                braces += 1;
                if start == end && in_dir {
                    return Err(fatal(
                        "You may not use {} within the utility name for -execdir and -okdir, because this is a potential security problem.",
                    ));
                }
            }
            end += 1;
        }
        if end == start || end >= self.args.len() {
            // Nothing to run, or no `;`: GNU reads the end of the words.
            self.at = if end == start { start } else { end };
            return Ok(Some(Stop::Invalid));
        }
        if multiple && braces > 1 {
            let suffix = if kind == ExecKind::ExecDir { "dir" } else { "" };
            return Err(fatal(format!("Only one instance of {{}} is supported with -exec{suffix} ... +")));
        }
        let words = self.args[start..if multiple { end - 1 } else { end }].to_vec();
        self.at = end + 1;
        self.primary(Test::Exec(Box::new(Exec { kind, words, multiple, batch: Vec::new(), batch_len: 0, batch_dir: None })))?;
        Ok(None)
    }

    /// Where `-fprint` and kin write: one stream per file however often it is named. @param file: the file.
    fn output(&mut self, file: &str) -> Result<Out, Fatal> {
        match file {
            "/dev/stdout" => return Ok(Out::Stdout),
            "/dev/stderr" => return Ok(Out::Stderr),
            _ => {}
        }
        let path = self.host.path(file, true);
        if let Some(i) = self.files.iter().position(|(p, _)| *p == path) {
            return Ok(Out::File(i));
        }
        let f = File::create(&path).about_file(&path).map_err(|e| fatal(format!("{}: {}", quoted(file), os_error_text(&e))))?;
        self.files.push((path, BufWriter::new(f)));
        Ok(Out::File(self.files.len() - 1))
    }

    /// GNU's `insert_fprintf`: the format in pieces, with its warnings.
    fn format(&mut self, text: &str) -> Result<Vec<Segment>, Fatal> {
        let f = rawbytes::encode(text).into_owned();
        let mut segments = Vec::new();
        let mut plain = Vec::new();
        let mut i = 0;
        while i < f.len() {
            match f[i] {
                b'\\' => match f.get(i + 1).copied() {
                    Some(b'c') => {
                        segments.push(Segment::Stop(plain));
                        return Ok(segments);
                    }
                    None => {
                        self.warn("warning: escape `\\' followed by nothing at all");
                        plain.push(b'\\');
                        i += 1;
                    }
                    Some(d @ b'0'..=b'7') => {
                        let mut n = u32::from(d - b'0');
                        let mut j = i + 2;
                        while j < f.len() && j < i + 4 && (b'0'..=b'7').contains(&f[j]) {
                            n = n * 8 + u32::from(f[j] - b'0');
                            j += 1;
                        }
                        plain.push((n & 0xff) as u8);
                        i = j;
                    }
                    Some(d) => {
                        let value = match d {
                            b'a' => Some(7),
                            b'b' => Some(8),
                            b'f' => Some(12),
                            b'n' => Some(b'\n'),
                            b'r' => Some(b'\r'),
                            b't' => Some(b'\t'),
                            b'v' => Some(11),
                            b'\\' => Some(b'\\'),
                            _ => None,
                        };
                        match value {
                            Some(v) => plain.push(v),
                            None => {
                                self.warn(format!("warning: unrecognized escape `\\{}'", char::from(d)));
                                plain.extend([b'\\', d]);
                            }
                        }
                        i += 2;
                    }
                },
                b'%' => {
                    if i + 1 >= f.len() {
                        return Err(fatal("error: % at end of format string"));
                    }
                    if f[i + 1] == b'%' {
                        plain.push(b'%');
                        i += 2;
                        continue;
                    }
                    let mut j = i + 1;
                    while j < f.len() && b"-+ #".contains(&f[j]) {
                        j += 1;
                    }
                    while j < f.len() && f[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j < f.len() && f[j] == b'.' {
                        j += 1;
                        while j < f.len() && f[j].is_ascii_digit() {
                            j += 1;
                        }
                    }
                    let spec = String::from_utf8_lossy(&f[i + 1..j]).into_owned();
                    match f.get(j).copied() {
                        Some(k) if b"abcdDfFgGhHiklmMnpPsStuUyYZ%".contains(&k) => {
                            segments.push(Segment::Plain(std::mem::take(&mut plain)));
                            segments.push(Segment::Directive { spec, conv: char::from(k), aux: '\0' });
                            i = j + 1;
                        }
                        Some(k) if b"ABCT".contains(&k) => match f.get(j + 1).copied() {
                            Some(a) => {
                                segments.push(Segment::Plain(std::mem::take(&mut plain)));
                                segments.push(Segment::Directive { spec, conv: char::from(k), aux: char::from(a) });
                                i = j + 2;
                            }
                            None => {
                                self.warn(format!(
                                    "warning: format directive `%{}' should be followed by another character",
                                    char::from(k)
                                ));
                                plain.extend(&f[i..=j]);
                                i = j + 1;
                            }
                        },
                        Some(k) if b"{[(".contains(&k) => {
                            return Err(fatal(format!("error: the format directive `%{}' is reserved for future use", char::from(k))));
                        }
                        Some(k) => {
                            self.warn(format!("warning: unrecognized format directive `%{}'", char::from(k)));
                            plain.extend(&f[i..=j]);
                            i = j + 1;
                        }
                        None => return Err(fatal("error: the format directive `%' is reserved for future use")),
                    }
                }
                c => {
                    plain.push(c);
                    i += 1;
                }
            }
        }
        if !plain.is_empty() {
            segments.push(Segment::Plain(plain));
        }
        Ok(segments)
    }

    /// `-perm MODE`, `-perm -MODE`, `-perm /MODE`. @param text: what follows `-perm`.
    fn perm(&mut self, text: &str) -> Result<Test, Fatal> {
        let (kind, body) = match text.as_bytes().first() {
            Some(b'-') => (PermKind::All, &text[1..]),
            Some(b'/') => (PermKind::Any, &text[1..]),
            _ => (PermKind::Exact, text),
        };
        let numeric_plus = text.starts_with('+') && text.as_bytes().get(1).is_some_and(|b| (b'0'..b'8').contains(b));
        let Some(changes) = crate::mode::read(body).filter(|_| !numeric_plus) else {
            return Err(fatal(format!("invalid file mode {}", quoted(text))));
        };
        let file = crate::mode::changed(0, false, 0, &changes);
        let dir = crate::mode::changed(0, true, 0, &changes);
        if kind == PermKind::Any && file == 0 && dir == 0 {
            self.warn(format!(
                "warning: you have specified a mode pattern {text} (which is equivalent to /000). The meaning of -perm /000 was changed in 2007 to be consistent with -perm -000; that is, while it used to match no files, it now matches all files. This warning message will be removed in a future findutils release."
            ));
        }
        Ok(Test::Perm { kind, file, dir })
    }
}

/// Why reading a primary stopped short.
enum Stop {
    Help,
    Version,
    /// Its argument is missing or bad.
    Invalid,
}

/// `-type`'s letters, with GNU's checks.
fn type_letters(text: &str, name: &str) -> Result<Vec<char>, Fatal> {
    if text.is_empty() {
        return Err(fatal(format!("Arguments to {name} should contain at least one letter")));
    }
    let chars: Vec<char> = text.chars().collect();
    let mut letters = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            'b' | 'c' | 'd' | 'f' | 'l' | 'p' | 's' => {}
            'D' => {
                return Err(fatal(format!(
                    "{name} {c} is not supported because Solaris doors are not supported on the platform find was compiled on."
                )));
            }
            _ => return Err(fatal(format!("Unknown argument to {name}: {c}"))),
        }
        if letters.contains(&c) {
            return Err(fatal(format!("Duplicate file type '{c}' in the argument list to {name}.")));
        }
        letters.push(c);
        i += 1;
        if i < chars.len() {
            if chars[i] != ',' {
                return Err(fatal(format!("Must separate multiple arguments to {name} using: ','")));
            }
            i += 1;
            if i == chars.len() {
                return Err(fatal(format!("Last file type in list argument to {name} is missing, i.e., list is ending on: ','")));
            }
        }
    }
    Ok(letters)
}

/// `-size N[bcwkMG]`.
fn size_test(text: &str) -> Result<Test, Fatal> {
    let Some(last) = text.chars().last() else { return Err(fatal("invalid null argument to -size")) };
    let (unit, body) = match last {
        'b' => (512, &text[..text.len() - 1]),
        'c' => (1, &text[..text.len() - 1]),
        'w' => (2, &text[..text.len() - 1]),
        'k' => (1024, &text[..text.len() - 1]),
        'M' => (1024 * 1024, &text[..text.len() - 1]),
        'G' => (1024 * 1024 * 1024, &text[..text.len() - 1]),
        '0'..='9' => (512, text),
        c => return Err(fatal(format!("invalid -size type `{c}'"))),
    };
    let (cmp, digits) = Cmp::split(body);
    let Some(n) = number(digits) else { return Err(fatal(format!("Invalid argument `{text}' to -size"))) };
    Ok(Test::Size { cmp, n, unit })
}

/// A decimal number as `xstrtoumax` reads it, whole.
fn number(text: &str) -> Option<u64> {
    (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())).then(|| text.parse().ok()).flatten()
}

/// GNU's `get_relative_timestamp`: the comparison and reference time for
/// `[+-]N` units before `origin`, the comparison inverted (more days ago is
/// an earlier time). `None` if `text` is not a number.
fn relative(text: &str, origin: i128, unit: i128) -> Result<Option<(Cmp, i128)>, Fatal> {
    let (cmp, rest) = Cmp::split(text);
    let cmp = match cmp {
        Cmp::Gt => Cmp::Lt,
        Cmp::Lt => Cmp::Gt,
        Cmp::Eq => Cmp::Eq,
    };
    let Ok(offset) = rest.trim_start().parse::<f64>() else { return Ok(None) };
    if offset.is_nan() {
        return Err(fatal(format!("invalid not-a-number argument: `{rest}'")));
    }
    let total = offset * unit as f64;
    let seconds = total.trunc();
    let fraction = ((total - seconds) * 1e9) as i128;
    Ok(Some((cmp, origin - (seconds as i128 * NANOS + fraction))))
}

/// The bits of a mode string such as `-rw-r--r--`. @param mode: the string.
#[cfg(any(windows, test))]
fn mode_bits(mode: &str) -> u32 {
    mode.chars().skip(1).take(9).enumerate().fold(0, |m, (i, c)| if c == '-' { m } else { m | 1 << (8 - i) })
}

/// GNU's `base_name`: the last component, trailing slashes kept.
fn base_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return if path.is_empty() { path } else { "/" };
    }
    match trimmed.rfind('/') {
        Some(i) => &path[i + 1..],
        None => path,
    }
}

/// The name `-name` matches: the last component without trailing slashes.
fn match_name(path: &str) -> &str {
    let base = base_name(path);
    let trimmed = base.trim_end_matches('/');
    if trimmed.is_empty() { base } else { trimmed }
}

/// `%h`: the leading directories, or `.`.
fn leading_dirs(path: &str) -> String {
    let mut end = path.len();
    while end > 1 && path.as_bytes()[end - 1] == b'/' {
        end -= 1;
    }
    let p = &path[..end];
    match p.rfind('/') {
        None => ".".into(),
        Some(i) => p[..i].to_string(),
    }
}

/// A child's path: GNU's fts adds no `/` after one already there. @param parent: the folder's. @param name: the child's name.
fn join_path(parent: &str, name: &OsStr) -> String {
    let mut path = String::with_capacity(parent.len() + 1 + name.len());
    path.push_str(parent);
    if !parent.ends_with(is_separator) {
        path.push('/');
    }
    match name.to_str() {
        Some(name) if name.is_ascii() => path.push_str(name),
        _ => path.push_str(&rawbytes::decode(name.as_encoded_bytes())),
    }
    path
}

/// A file being considered, its status read when first needed.
struct Entry {
    path: String,
    /// The folder it is in, or the starting point itself.
    above: Arc<Path>,
    /// Where its name starts in `path`; nothing for a starting point.
    name_at: Option<usize>,
    /// Its name, where that is no text.
    odd_name: Option<Box<OsString>>,
    depth: usize,
    /// The length of its starting point in `path`.
    start_len: usize,
    /// Whether a symbolic link here is followed.
    follow: bool,
    /// What it is itself, which its folder tells.
    kind: FileType,
    /// For a folder, its number in the index, if that knows it.
    listed: Option<Box<index::Id>>,
    /// Its own status, there from the start when the expression asks for it.
    lmeta: Option<Box<Metadata>>,
    fmeta: Option<Option<Box<Metadata>>>,
    stat: Option<(bool, Option<Box<Stat>>)>,
}

impl Entry {
    /// Where it is.
    fn fs(&self) -> Cow<'_, Path> {
        let Some(at) = self.name_at else { return Cow::Borrowed(&self.above) };
        let name = self.odd_name.as_ref().map_or_else(|| OsStr::new(&self.path[at..]), |name| name.as_os_str());
        Cow::Owned(self.above.join(name))
    }

    /// The folder it is in.
    fn folder(&self) -> Option<PathBuf> {
        if self.name_at.is_some() { Some(self.above.to_path_buf()) } else { self.above.parent().map(Path::to_path_buf) }
    }

    /// The status as `find` sees it: the link's target when followed; nothing once the file is gone.
    fn meta(&mut self) -> Option<&Metadata> {
        if self.follow && self.kind.is_symlink() {
            if self.fmeta.is_none() {
                self.fmeta = Some(fs::metadata(self.fs()).ok().map(Box::new));
            }
            if let Some(Some(target)) = &self.fmeta {
                return Some(target);
            }
        }
        if self.lmeta.is_none() {
            self.lmeta = fs::symlink_metadata(self.fs()).ok().map(Box::new);
        }
        self.lmeta.as_deref()
    }

    /// Why the target of a link that is followed cannot be looked at, unless there is just nothing there.
    fn link_trouble(&mut self) -> Option<io::Error> {
        if !self.follow || !self.kind.is_symlink() || self.fmeta.is_some() {
            return None;
        }
        match fs::metadata(self.fs()) {
            Ok(target) => {
                self.fmeta = Some(Some(Box::new(target)));
                None
            }
            Err(e) => {
                self.fmeta = Some(None);
                (e.kind() != io::ErrorKind::NotFound).then_some(e)
            }
        }
    }

    /// What it is as `find` sees it: the link's target when followed.
    fn seen_kind(&mut self) -> FileType {
        let own = self.kind;
        if self.follow && own.is_symlink() { self.meta().map_or(own, Metadata::file_type) } else { own }
    }

    /// Its size in bytes.
    fn size(&mut self) -> u64 {
        #[cfg(windows)]
        if self.meta().is_some_and(Metadata::is_symlink) {
            return crate::builtin_io::link_size(&self.fs());
        }
        self.meta().map_or(0, Metadata::len)
    }

    /// What `-xtype` reads: the other choice for a symbolic link. The link itself where its target is missing.
    fn other_kind(&self) -> io::Result<FileType> {
        if !self.kind.is_symlink() || self.follow {
            return Ok(self.kind);
        }
        match fs::metadata(self.fs()) {
            Ok(target) => Ok(target.file_type()),
            Err(e) if is_link_loop(&e) => Err(e),
            Err(_) => Ok(self.kind),
        }
    }

    fn is_dir(&mut self) -> bool {
        self.seen_kind().is_dir()
    }

    /// The status that `ls` reads.
    /// @param owner: whether the names of the owner and the group are needed.
    fn stat(&mut self, owner: bool) -> Option<&Stat> {
        let stale = match &self.stat {
            Some((had_owner, _)) => owner && !had_owner,
            None => true,
        };
        if stale {
            #[cfg(unix)]
            let stat = self.meta().map(|m| ls::win::from_metadata(m, owner));
            #[cfg(windows)]
            let stat = ls::win::stat(&self.fs(), self.follow, owner).ok();
            self.stat = Some((owner, stat.map(Box::new)));
        }
        self.stat.as_ref().and_then(|(_, s)| s.as_deref())
    }

    /// One of the file's times, in nanoseconds.
    /// @param which: which of its times.
    fn time(&mut self, which: Which) -> i128 {
        let t = match which {
            Which::Access => self.meta().and_then(|m| m.accessed().ok()),
            Which::Birth => ls::win::born(&self.fs(), self.follow),
            Which::Modify => self.meta().and_then(|m| m.modified().ok()),
            Which::Change => self.stat(false).and_then(|s| s.ctime),
        };
        t.map_or(0, nanos)
    }

    fn mode_string(&mut self) -> String {
        let Some(m) = self.meta().cloned() else { return "?---------".into() };
        #[cfg(unix)]
        let stat = ls::win::from_metadata(&m, false);
        #[cfg(windows)]
        let stat =
            Stat { is_dir: m.is_dir(), is_symlink: m.file_type().is_symlink(), readonly: m.permissions().readonly(), ..Stat::default() };
        ls::stat_mode_string(&stat, ls::exec_extension(&rawbytes::encode(match_name(&self.path))))
    }

    /// The permission bits `-perm` and `%m` read, set-id and sticky bits
    /// included where the file system has them.
    fn perm_bits(&mut self) -> u32 {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            self.meta().map_or(0, |m| m.mode() & 0o7777)
        }
        #[cfg(windows)]
        mode_bits(&self.mode_string())
    }
}

/// The letter of a file's kind for `-type` and `%y`. @param t: its kind.
fn type_letter(t: FileType) -> char {
    if t.is_symlink() {
        'l'
    } else if t.is_dir() {
        'd'
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt;
            if t.is_fifo() {
                return 'p';
            } else if t.is_socket() {
                return 's';
            } else if t.is_block_device() {
                return 'b';
            } else if t.is_char_device() {
                return 'c';
            }
        }
        'f'
    }
}

/// A `printf` conversion's flags, width and precision.
#[derive(Default)]
struct Spec {
    left: bool,
    plus: bool,
    space: bool,
    alt: bool,
    zero: bool,
    width: usize,
    precision: Option<usize>,
}

impl Spec {
    fn parse(text: &str) -> Spec {
        let mut s = Spec::default();
        let mut chars = text.chars().peekable();
        while let Some(&c) = chars.peek() {
            match c {
                '-' => s.left = true,
                '+' => s.plus = true,
                ' ' => s.space = true,
                '#' => s.alt = true,
                '0' => s.zero = true,
                _ => break,
            }
            chars.next();
        }
        let rest: String = chars.collect();
        let (width, precision) = match rest.split_once('.') {
            Some((w, p)) => (w, Some(p.parse().unwrap_or(0))),
            None => (rest.as_str(), None),
        };
        s.width = width.parse().unwrap_or(0);
        s.precision = precision;
        s
    }

    fn pad(&self, body: Vec<u8>, zeros_after: usize) -> Vec<u8> {
        if body.len() >= self.width {
            return body;
        }
        let fill = self.width - body.len();
        if self.left {
            let mut v = body;
            v.extend(std::iter::repeat_n(b' ', fill));
            v
        } else if self.zero && self.precision.is_none() && zeros_after <= body.len() {
            let mut v = body[..zeros_after].to_vec();
            v.extend(std::iter::repeat_n(b'0', fill));
            v.extend(&body[zeros_after..]);
            v
        } else {
            let mut v = vec![b' '; fill];
            v.extend(body);
            v
        }
    }

    /// `%s`.
    fn text(&self, bytes: &[u8]) -> Vec<u8> {
        let body = match self.precision {
            Some(p) if p < bytes.len() => bytes[..p].to_vec(),
            _ => bytes.to_vec(),
        };
        Spec { zero: false, ..*self }.pad(body, 0)
    }

    /// `%d`.
    fn int(&self, v: i128) -> Vec<u8> {
        let mut digits = v.unsigned_abs().to_string();
        if let Some(p) = self.precision {
            while digits.len() < p {
                digits.insert(0, '0');
            }
            if p == 0 && v == 0 {
                digits.clear();
            }
        }
        let sign = if v < 0 {
            "-"
        } else if self.plus {
            "+"
        } else if self.space {
            " "
        } else {
            ""
        };
        self.pad(format!("{sign}{digits}").into_bytes(), sign.len())
    }

    /// `%o`.
    fn octal(&self, v: u32) -> Vec<u8> {
        let mut digits = format!("{v:o}");
        if let Some(p) = self.precision {
            while digits.len() < p {
                digits.insert(0, '0');
            }
        }
        if self.alt && !digits.starts_with('0') {
            digits.insert(0, '0');
        }
        self.pad(digits.into_bytes(), 0)
    }

    /// `%g`.
    fn general(&self, v: f64) -> Vec<u8> {
        let p = self.precision.unwrap_or(6).max(1);
        let body = if v.is_infinite() {
            if v < 0.0 { "-inf".to_string() } else { "inf".to_string() }
        } else if v == 0.0 {
            "0".to_string()
        } else {
            let exp = v.abs().log10().floor() as i32;
            let p = i32::try_from(p).unwrap_or(6);
            let trim = |s: String| {
                if s.contains('.') && !self.alt { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
            };
            if exp < -4 || exp >= p {
                let s = format!("{:.*e}", usize::try_from(p - 1).unwrap_or(0), v);
                let (mantissa, e) = s.split_once('e').unwrap_or((&s, "0"));
                let e: i32 = e.parse().unwrap_or(0);
                format!("{}e{}{:02}", trim(mantissa.to_string()), if e < 0 { '-' } else { '+' }, e.abs())
            } else {
                trim(format!("{:.*}", usize::try_from(p - 1 - exp).unwrap_or(0), v))
            }
        };
        self.pad(body.into_bytes(), 0)
    }
}

/// The running search.
struct Finder<'c, SE: ShellExtensions> {
    ctx: ExecutionContext<'c, SE>,
    out: TextOut<Box<dyn Write + Send>>,
    err: Box<dyn Write + Send>,
    files: Vec<BufWriter<File>>,
    o: Options,
    host: Host,
    status: u8,
    quit: bool,
    pruned: bool,
    /// The depth of the last entry seen, for `-execdir ... +`.
    level: Option<usize>,
    execdir_batches: bool,
    /// Whether the expression starts commands.
    runs: bool,
    /// Whether it asks for more of a file than its folder tells.
    reads_status: bool,
    /// Whether it only looks, and at no more than names and kinds.
    only_names: bool,
    /// What is known of the volume of the starting point.
    view: Option<Arc<View>>,
    fs_types: Kinds,
    start_dev: Option<u64>,
}

type Eval<'x> = Pin<Box<dyn Future<Output = bool> + Send + 'x>>;

/// Evaluates an expression that starts commands, left to right with short circuits. @param f: the search. @param e: the expression. @param ent: the file.
fn eval<'x, 'c: 'x, SE: ShellExtensions>(f: &'x mut Finder<'c, SE>, e: &'x mut Expr, ent: &'x mut Entry) -> Eval<'x> {
    Box::pin(stack::roomy(Box::pin(async move {
        match e {
            Expr::Test(t) => match &mut **t {
                Test::Exec(x) => f.exec(x, ent).await,
                t => f.test(t, ent),
            },
            Expr::Not(a) => !eval(f, a, ent).await,
            Expr::Both(joint, a, b) => {
                let first = eval(&mut *f, a, &mut *ent).await;
                if f.quit || !joint.goes_on(first) { first } else { eval(f, b, ent).await }
            }
        }
    })))
}

/// A step of the walk.
enum Step {
    Enter(Entry),
    Leave(Entry),
}

impl<SE: ShellExtensions> Finder<'_, SE> {
    /// Evaluates the expression for a file. @param expr: the expression. @param e: the file.
    async fn visit(&mut self, expr: &mut Expr, e: &mut Entry) {
        if self.runs {
            eval(self, expr, e).await;
        } else {
            self.eval_now(expr, e);
        }
    }

    /// [`eval`] for an expression that starts no command, as most do: nothing in it has to be waited for. @param e: the expression. @param ent: the file.
    fn eval_now(&mut self, e: &mut Expr, ent: &mut Entry) -> bool {
        match e {
            Expr::Test(t) => self.test(t, ent),
            Expr::Not(a) => !stack::with_room(|| self.eval_now(a, ent)),
            Expr::Both(joint, a, b) => {
                let first = stack::with_room(|| self.eval_now(a, ent));
                if self.quit || !joint.goes_on(first) { first } else { stack::with_room(|| self.eval_now(b, ent)) }
            }
        }
    }

    /// Reports what went wrong with a file. @param path: the file; @param e: what the system said.
    fn error(&mut self, path: &str, e: &io::Error) {
        let _ = writeln!(self.err, "find: {}: {}", quoted(path), os_error_text(e));
        self.status = 1;
    }

    /// @param out: where to; @param bytes: what.
    fn write(&mut self, out: Out, bytes: &[u8]) {
        let result = match out {
            Out::Stdout => self.out.write_all(bytes),
            Out::Stderr => self.err.write_all(bytes),
            Out::File(i) => self.files[i].write_all(bytes),
        };
        if let Err(e) = result {
            if matches!(out, Out::Stdout) && e.kind() == io::ErrorKind::BrokenPipe {
                self.status = BROKEN_PIPE_STATUS;
            } else {
                let _ = writeln!(self.err, "find: write error: {}", os_error_text(&e));
                self.status = 1;
            }
            self.quit = true;
        }
    }

    /// Walks one starting point.
    /// @param expr: evaluated for what is found; @param text: the starting point, as written.
    async fn start(&mut self, expr: &mut Expr, text: &str) {
        if text.is_empty() {
            self.error(text, &io::Error::from_raw_os_error(2));
            return;
        }
        let fs_path = self.host.path(text, cfg!(windows) || self.o.follow != Follow::Never);
        let trimmed = text.trim_end_matches(is_separator);
        // `file/` names a directory that is not there.
        if trimmed.len() < text.len()
            && !trimmed.is_empty()
            && let Ok(m) = fs::metadata(self.host.path(trimmed, false))
            && !m.is_dir()
        {
            self.error(text, &io::Error::from(io::ErrorKind::NotADirectory));
            return;
        }
        let follow = self.o.follow != Follow::Never;
        let lmeta = match fs::symlink_metadata(&fs_path).about(&fs_path) {
            Ok(m) => m,
            Err(e) => {
                self.error(text, &e);
                return;
            }
        };
        let (view, listed) = if self.only_names { View::of(&fs_path) } else { None }.unzip();
        self.view = view;
        let mut root = Entry {
            path: text.to_string(),
            above: fs_path.into(),
            name_at: None,
            odd_name: None,
            depth: 0,
            start_len: text.len(),
            follow,
            listed: listed.map(Box::new),
            kind: lmeta.file_type(),
            lmeta: Some(Box::new(lmeta)),
            fmeta: None,
            stat: None,
        };
        self.start_dev = if self.o.xdev { root.stat(false).map(|s| s.dev) } else { None };
        self.walk(expr, root).await;
        self.view = None;
    }

    /// Visits a starting point and what is below it. @param expr: evaluated for each. @param root: the starting point.
    async fn walk(&mut self, expr: &mut Expr, root: Entry) {
        let tracking = self.o.follow == Follow::Always;
        let mut ancestors: Vec<(PathBuf, String)> = Vec::new();
        let mut stack = vec![Step::Enter(root)];
        while let Some(step) = stack.pop() {
            crate::stop::check();
            if self.quit {
                break;
            }
            match step {
                Step::Enter(mut e) => {
                    self.level(expr, e.depth).await;
                    if let Some(trouble) = e.link_trouble() {
                        self.error(&e.path, &trouble);
                        if e.depth == 0 || is_link_loop(&trouble) {
                            continue;
                        }
                    }
                    let mut descend = e.is_dir() && e.depth < self.o.maxdepth;
                    if descend
                        && e.depth > 0
                        && let Some(dev) = self.start_dev
                        && e.stat(false).is_some_and(|s| s.dev != dev)
                    {
                        descend = false;
                    }
                    let mut canonical = None;
                    if descend
                        && tracking
                        && let Ok(c) = fs::canonicalize(e.fs())
                    {
                        if let Some((_, first)) = ancestors.iter().find(|(a, _)| *a == c) {
                            let _ = writeln!(
                                self.err,
                                "find: File system loop detected; {} is part of the same file system loop as {}.",
                                quoted(&e.path),
                                quoted(first)
                            );
                            self.status = 1;
                            continue;
                        }
                        canonical = Some(c);
                    }
                    if !self.o.depth_first {
                        if e.depth >= self.o.mindepth {
                            self.pruned = false;
                            self.visit(expr, &mut e).await;
                            if self.pruned {
                                descend = false;
                            }
                        }
                        if self.quit {
                            break;
                        }
                    }
                    if descend {
                        match self.children(expr, &e) {
                            Ok(kids) => {
                                if tracking {
                                    ancestors.push((canonical.unwrap_or_default(), e.path.clone()));
                                }
                                stack.push(Step::Leave(e));
                                stack.extend(kids.into_iter().rev().map(Step::Enter));
                            }
                            Err(err) => {
                                self.error(&e.path, &err);
                                if self.o.depth_first && e.depth >= self.o.mindepth {
                                    self.visit(expr, &mut e).await;
                                }
                            }
                        }
                    } else if self.o.depth_first && e.depth >= self.o.mindepth {
                        self.visit(expr, &mut e).await;
                    }
                }
                Step::Leave(mut e) => {
                    if tracking {
                        ancestors.pop();
                    }
                    self.level(expr, e.depth).await;
                    if self.o.depth_first && e.depth >= self.o.mindepth {
                        self.visit(expr, &mut e).await;
                    }
                }
            }
        }
    }

    /// A directory's entries, in the order the system lists them; each with its status where the expression will ask for it, which is read
    /// quickest here. @param expr: the expression. @param dir: the folder.
    fn children(&mut self, expr: &Expr, dir: &Entry) -> io::Result<Vec<Entry>> {
        let mut kids = Vec::new();
        let above: Arc<Path> = dir.fs().into();
        let name_at = dir.path.len() + usize::from(!dir.path.ends_with(is_separator));
        if let Some(folder) = self.view.as_ref().zip(dir.listed.as_ref()).and_then(|(view, id)| view.folder(**id, &above)) {
            for item in folder.iter() {
                let path = join_path(&dir.path, &item.name);
                let known = index::file_type(item.kind).map_or_else(
                    || fs::symlink_metadata(above.join(&item.name)).map(|meta| (meta.file_type(), Some(Box::new(meta)))),
                    |kind| Ok((kind, None)),
                );
                match known {
                    Ok((kind, lmeta)) => {
                        let listed = (item.kind == Listed::Folder).then(|| Box::new(item.id));
                        kids.push(self.child(dir, path, &above, name_at, &item.name, (kind, lmeta, listed)));
                    }
                    Err(e) => self.error(&path, &e),
                }
            }
            return Ok(kids);
        }
        for item in fs::read_dir(&above)? {
            let item = match item {
                Ok(item) => item,
                Err(e) => {
                    self.error(&dir.path, &e);
                    continue;
                }
            };
            let name = item.file_name();
            let path = join_path(&dir.path, &name);
            // @param kind: what the entry is.
            let asks_status = |kind: FileType| {
                self.reads_status && (kind.is_symlink() || self.o.depth_first || matches!(expr.early(&path, kind), Early::AsksStatus))
            };
            let known = if cfg!(windows) || item.file_type().is_ok_and(asks_status) {
                item.metadata().or_else(|_| fs::symlink_metadata(above.join(&name))).map(|m| (m.file_type(), Some(Box::new(m))))
            } else {
                item.file_type().map(|kind| (kind, None))
            };
            let (kind, lmeta) = match known {
                Ok(known) => known,
                Err(e) => {
                    self.error(&path, &e);
                    continue;
                }
            };
            kids.push(self.child(dir, path, &above, name_at, &name, (kind, lmeta, None)));
        }
        Ok(kids)
    }

    /// An entry of a directory. @param dir: the directory. @param path: the entry's path. @param above: where the directory is. @param name_at: where the name starts in the path.
    /// @param name: the name. @param kind: its kind. @param lmeta: its status if that is known. @param listed: its number in the index.
    fn child(
        &self,
        dir: &Entry,
        path: String,
        above: &Arc<Path>,
        name_at: usize,
        name: &OsStr,
        (kind, lmeta, listed): (FileType, Option<Box<Metadata>>, Option<Box<index::Id>>),
    ) -> Entry {
        Entry {
            path,
            above: Arc::clone(above),
            name_at: Some(name_at),
            odd_name: name.to_str().is_none().then(|| Box::new(name.to_owned())),
            depth: dir.depth + 1,
            start_len: dir.start_len,
            follow: self.o.follow == Follow::Always,
            kind,
            listed,
            lmeta,
            fmeta: None,
            stat: None,
        }
    }

    /// GNU runs pending `-execdir ... +` commands whenever the depth of the
    /// entries it reads changes.
    async fn level(&mut self, expr: &mut Expr, depth: usize) {
        if self.level == Some(depth) {
            return;
        }
        self.level = Some(depth);
        if self.execdir_batches {
            self.flush_batches(expr, true).await;
        }
    }

    /// Runs the gathered `+` commands (only `-execdir`'s when `dirs_only`).
    async fn flush_batches(&mut self, expr: &mut Expr, dirs_only: bool) {
        let mut all = Vec::new();
        expr.execs(&mut all);
        for x in all {
            if x.multiple && (!dirs_only || x.in_dir()) {
                self.run_batch(x).await;
            }
        }
    }

    async fn run_batch(&mut self, x: &mut Exec) {
        if x.batch.is_empty() {
            return;
        }
        let mut words = x.words.clone();
        words.append(&mut x.batch);
        x.batch_len = 0;
        let dir = x.batch_dir.take();
        if self.run(&words, dir, false).await != 0 {
            self.status = 1;
        }
    }

    /// Runs an `-exec`-like action on a file, or puts the file with those that one run takes together. True if the action is.
    /// @param x: the action; @param e: the file.
    async fn exec(&mut self, x: &mut Exec, e: &mut Entry) -> bool {
        let (name, dir) = if x.in_dir() {
            let base = match_name(&e.path);
            (format!("./{base}"), e.folder())
        } else {
            (e.path.clone(), None)
        };
        if x.multiple {
            if !x.batch.is_empty() && (x.batch_dir != dir || x.batch_len + name.len() + 1 > MAX_BATCH) {
                self.run_batch(x).await;
            }
            x.batch_len += name.len() + 1;
            x.batch.push(name);
            x.batch_dir = dir;
            return true;
        }
        let words: Vec<String> = x.words.iter().map(|w| w.replace("{}", &name)).collect();
        let ask = matches!(x.kind, ExecKind::Ok | ExecKind::OkDir);
        if ask && !self.confirm(&words[0], &e.path) {
            return false;
        }
        self.run(&words, dir, ask).await == 0
    }

    /// `-ok`'s question; true for an answer starting with `y` or `Y`.
    fn confirm(&mut self, command: &str, path: &str) -> bool {
        let _ = self.out.flush();
        let _ = write!(self.err, "< {command} ... {path} > ? ");
        let _ = self.err.flush();
        let mut stdin = self.ctx.stdin();
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        while let Ok(1) = stdin.read(&mut byte) {
            if byte[0] == b'\n' {
                break;
            }
            line.push(byte[0]);
        }
        matches!(line.first(), Some(b'y' | b'Y'))
    }

    /// Runs a command as `execvp` would find it; returns its status. @param words: its name and arguments.
    /// @param dir: the folder it runs in, if not this one. @param null_stdin: whether it reads the null device, not `find`'s input.
    async fn run(&mut self, words: &[String], dir: Option<PathBuf>, null_stdin: bool) -> u8 {
        let _ = self.out.flush();
        if let Err((_, why)) = findable(self.ctx.shell, &words[0]) {
            let _ = writeln!(self.err, "find: {}: {why}", quoted(&words[0]));
            return 1;
        }
        let mut params = self.ctx.params.clone();
        if null_stdin && let Ok(null) = brush_core::openfiles::null() {
            params.set_fd(0, null);
        }
        let args: Vec<CommandArg> = words.iter().cloned().map(CommandArg::String).collect();
        let name = words[0].clone();
        let result = match dir {
            None => {
                let mut cmd =
                    commands::SimpleCommand::new(commands::ShellForCommand::ParentShell(&mut *self.ctx.shell), params, name, args);
                cmd.use_functions = false;
                cmd.execute().await
            }
            Some(dir) => {
                let mut sub = self.ctx.shell.to_subshell();
                if let Err(e) = sub.set_working_dir(dir) {
                    let _ = writeln!(self.err, "find: {e}");
                    return 1;
                }
                let mut cmd = commands::SimpleCommand::new(
                    commands::ShellForCommand::OwnedShell { target: sub, parent: &mut *self.ctx.shell },
                    params,
                    name,
                    args,
                );
                cmd.use_functions = false;
                cmd.execute().await
            }
        };
        match result {
            Ok(spawned) => match spawned.wait().await {
                Ok(done) => ExecutionResult::from(done).exit_code.into(),
                Err(e) => {
                    let _ = writeln!(self.err, "find: {e}");
                    1
                }
            },
            Err(e) => {
                let name = if matches!(e.kind(), brush_core::ErrorKind::BuiltinError(..)) { "" } else { "find: " };
                let _ = writeln!(self.err, "{name}{e}");
                1
            }
        }
    }

    /// Evaluates a test on an entry.
    /// @param t: the test. @param e: the entry.
    fn test(&mut self, t: &mut Test, e: &mut Entry) -> bool {
        match t {
            Test::True => true,
            Test::False => false,
            Test::Name(wild) => wild.fits(match_name(&e.path)),
            Test::Path(wild) => wild.fits(&e.path),
            Test::LinkName(wild) => e.kind.is_symlink() && link_text(&e.fs()).is_ok_and(|target| wild.fits(&target)),
            Test::Regex(re) => re.is_match(&rawbytes::encode(&e.path)),
            Test::Type { letters, xtype } => {
                let kind = if *xtype { e.other_kind() } else { Ok(e.seen_kind()) };
                match kind {
                    Ok(kind) => letters.contains(&type_letter(kind)),
                    Err(trouble) => {
                        self.error(&e.path, &trouble);
                        false
                    }
                }
            }
            Test::Size { cmp, n, unit } => {
                let size = e.size();
                cmp.holds(*n, size / *unit + u64::from(!size.is_multiple_of(*unit)))
            }
            Test::Window { which, cmp, reference, window } => {
                let t = e.time(*which);
                window_holds(*cmp, t, *reference, *window)
            }
            Test::Newer { which, reference } => e.time(*which) > *reference,
            Test::Used { cmp, reference } => {
                let delta = e.time(Which::Access) - e.time(Which::Change);
                window_holds(*cmp, delta, *reference, DAY * NANOS)
            }
            Test::Empty => {
                if e.is_dir() {
                    match fs::read_dir(e.fs()) {
                        Ok(mut items) => items.next().is_none(),
                        Err(err) => {
                            let path = e.path.clone();
                            self.error(&path, &err);
                            false
                        }
                    }
                } else {
                    e.seen_kind().is_file() && e.size() == 0
                }
            }
            #[cfg(unix)]
            Test::Readable => crate::system::may(&e.fs(), libc::R_OK),
            #[cfg(unix)]
            Test::Writable => crate::system::may(&e.fs(), libc::W_OK),
            #[cfg(unix)]
            Test::Executable => crate::system::may(&e.fs(), libc::X_OK),
            #[cfg(windows)]
            Test::Readable => true,
            #[cfg(windows)]
            Test::Writable => e.is_dir() || !e.meta().is_some_and(|m| m.permissions().readonly()),
            #[cfg(windows)]
            Test::Executable => e.is_dir() || ls::exec_extension(&rawbytes::encode(match_name(&e.path))),
            Test::Links(cmp, n) => e.stat(false).is_some_and(|s| cmp.holds(*n, s.nlink)),
            Test::Inum(cmp, n) => e.stat(false).is_some_and(|s| cmp.holds(*n, s.ino)),
            Test::Uid(cmp, n) => e.stat(true).is_some_and(|s| cmp.holds(*n, s.owner_id)),
            Test::Gid(cmp, n) => e.stat(true).is_some_and(|s| cmp.holds(*n, s.group_id)),
            Test::User(name) => e.stat(true).is_some_and(|s| account_is(name, s.owner.as_deref(), s.owner_id)),
            Test::Group(name) => e.stat(true).is_some_and(|s| account_is(name, s.group.as_deref(), s.group_id)),
            Test::NoUser => e.stat(true).is_some_and(|s| s.owner.is_none()),
            Test::NoGroup => e.stat(true).is_some_and(|s| s.group.is_none()),
            Test::SameFile { dev, ino } => e.stat(false).is_some_and(|s| s.dev == *dev && s.ino == *ino),
            Test::Perm { kind, file, dir } => {
                let want = if e.is_dir() { *dir } else { *file };
                let mode = e.perm_bits();
                match kind {
                    PermKind::Exact => mode == want,
                    PermKind::All => mode & want == want,
                    PermKind::Any => want == 0 || mode & want != 0,
                }
            }
            Test::FsType(name) => self.fs_type(e) == *name,
            Test::Prune => {
                if !self.o.depth_first && e.is_dir() {
                    self.pruned = true;
                }
                true
            }
            Test::Quit => {
                self.quit = true;
                true
            }
            Test::Delete => self.delete(e),
            Test::Print { out, zero } => {
                let mut bytes = rawbytes::encode(&e.path).into_owned();
                bytes.push(if *zero { 0 } else { b'\n' });
                self.write(*out, &bytes);
                true
            }
            Test::Printf { out, format } => {
                let out = *out;
                let mut bytes = Vec::new();
                for segment in format.iter() {
                    match segment {
                        Segment::Plain(text) => bytes.extend(text),
                        Segment::Stop(text) => {
                            bytes.extend(text);
                            break;
                        }
                        Segment::Directive { spec, conv, aux } => {
                            let piece = self.directive(&Spec::parse(spec), *conv, *aux, e);
                            bytes.extend(piece);
                        }
                    }
                }
                self.write(out, &bytes);
                true
            }
            Test::Ls(out) => {
                let out = *out;
                let line = self.ls_line(e);
                self.write(out, &line);
                true
            }
            Test::Exec(_) => unreachable!("evaluated by exec"),
        }
    }

    /// `-delete`: whether the entry is gone. @param e: the entry.
    fn delete(&mut self, e: &mut Entry) -> bool {
        if e.depth == 0 && match_name(&e.path) == "." {
            return true;
        }
        match if e.kind.is_dir() { crate::builtin_io::remove_folder(&e.fs()) } else { crate::builtin_io::remove(&e.fs()) } {
            Ok(()) => true,
            Err(err) => {
                let _ = writeln!(self.err, "find: cannot delete {}: {}", quoted(&e.path), os_error_text(&err));
                self.status = 1;
                false
            }
        }
    }

    /// GNU's `ctime_format`: `Thu Jan  2 03:04:05.0000000000 2020`. @param t: nanoseconds since 1970.
    fn ctime(&self, t: i128) -> String {
        self.host.shown(t, "%a %b %e %H:%M:%S.%N0 %Y").unwrap_or_else(|| self.date(t, '@'))
    }

    /// GNU's `format_date`: `%Tk` and kin. @param t: nanoseconds since 1970; @param kind: the letter.
    fn date(&self, t: i128, kind: char) -> String {
        let ns = format!(".{:09}0", t.rem_euclid(NANOS));
        let with_ns = matches!(kind, '+' | 'S' | 'T' | 'X' | '@');
        let format = if kind == '+' { "%Y-%m-%d+%H:%M:%S".to_string() } else { format!("%{kind}") };
        if kind != '@'
            && let Some(s) = self.host.shown(t, &format)
        {
            return if with_ns { s + &ns } else { s };
        }
        let mut s = t.div_euclid(NANOS).to_string();
        if with_ns {
            s.push_str(&ns);
        }
        s
    }

    /// One `-printf` directive's text. @param spec: its flags, width and precision; @param conv: its letter; @param aux: the letter after `A`, `B`, `C` or `T`; @param e: the file found.
    fn directive(&mut self, spec: &Spec, conv: char, aux: char, e: &mut Entry) -> Vec<u8> {
        let text = |s: &str| spec.text(&rawbytes::encode(s));
        match conv {
            '%' => b"%".to_vec(),
            'a' => text(&self.ctime(e.time(Which::Access))),
            'c' => text(&self.ctime(e.time(Which::Change))),
            't' => text(&self.ctime(e.time(Which::Modify))),
            'A' | 'B' | 'C' | 'T' => {
                let which = match conv {
                    'A' => Which::Access,
                    'B' => Which::Birth,
                    'C' => Which::Change,
                    _ => Which::Modify,
                };
                text(&self.date(e.time(which), aux))
            }
            'b' => text(&e.stat(false).map_or(0, |s| s.blocks).to_string()),
            'k' => text(&e.stat(false).map_or(0, |s| s.blocks.div_ceil(2)).to_string()),
            'd' => spec.int(i128::try_from(e.depth).unwrap_or(i128::MAX)),
            'D' => text(&e.stat(false).map_or(0, |s| s.dev).to_string()),
            'f' => text(base_name(&e.path)),
            'F' => text(self.fs_type(e)),
            'g' => match e.stat(true) {
                Some(Stat { group: Some(g), .. }) => text(g),
                s => text(&s.map_or(0, |s| s.group_id).to_string()),
            },
            'G' => text(&e.stat(true).map_or(0, |s| s.group_id).to_string()),
            'u' => match e.stat(true) {
                Some(Stat { owner: Some(o), .. }) => text(o),
                s => text(&s.map_or(0, |s| s.owner_id).to_string()),
            },
            'U' => text(&e.stat(true).map_or(0, |s| s.owner_id).to_string()),
            'h' => text(&leading_dirs(&e.path)),
            'H' => text(&e.path[..e.start_len.min(e.path.len())]),
            'i' => text(&e.stat(false).map_or(0, |s| s.ino).to_string()),
            'l' => {
                let target = if e.kind.is_symlink() { link_text(&e.fs()).unwrap_or_default() } else { String::new() };
                text(&target)
            }
            'm' => spec.octal(e.perm_bits()),
            'M' => text(&e.mode_string()),
            'n' => text(&e.stat(false).map_or(1, |s| s.nlink).to_string()),
            'p' => text(&e.path),
            'P' => {
                let rest = if e.depth > 0 {
                    let r = &e.path[e.start_len.min(e.path.len())..];
                    r.strip_prefix('/').unwrap_or(r)
                } else {
                    ""
                };
                text(rest)
            }
            's' => text(&e.size().to_string()),
            'S' => {
                let size = e.size();
                let blocks = e.stat(false).map_or(0, |s| s.blocks);
                let v = if size == 0 { if blocks == 0 { 1.0 } else { f64::INFINITY } } else { (blocks as f64 * 512.0) / size as f64 };
                spec.general(v)
            }
            'y' => text(&type_letter(e.seen_kind()).to_string()),
            'Y' => {
                let letter = if e.kind.is_symlink() {
                    match fs::metadata(e.fs()) {
                        Ok(m) => type_letter(m.file_type()),
                        Err(trouble) if is_link_loop(&trouble) => 'L',
                        Err(trouble) if matches!(trouble.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => 'N',
                        Err(_) => '?',
                    }
                } else {
                    type_letter(e.seen_kind())
                };
                text(&letter.to_string())
            }
            _ => text(""),
        }
    }

    /// A `-ls` line, as GNU's `list_file` writes it.
    /// @param e: the entry.
    fn ls_line(&mut self, e: &mut Entry) -> Vec<u8> {
        let mode = e.mode_string();
        let size = e.size();
        let mtime = e.time(Which::Modify);
        let (ino, blocks, nlink, owner, group, device) = match e.stat(true) {
            Some(s) => (
                s.ino,
                s.blocks.div_ceil(2),
                s.nlink,
                s.owner.as_deref().map_or_else(|| s.owner_id.to_string(), str::to_owned),
                s.group.as_deref().map_or_else(|| s.group_id.to_string(), str::to_owned),
                s.device(),
            ),
            None => (0, 0, 1, "?".into(), "?".into(), None),
        };
        let size = device.map_or_else(|| size.to_string(), |(major, minor)| format!("{major:>3}, {minor:>3}"));
        let now = nanos(self.host.now);
        let six_months = 31_556_952 / 2 * NANOS;
        let recent = now - six_months < mtime && mtime <= now;
        let date = self.host.shown(mtime, if recent { "%b %e %H:%M" } else { "%b %e  %Y" }).unwrap_or_default();
        let mut line = format!("{ino:>9} {blocks:>6} {mode} {nlink:>3} {owner:<8} {group:<8} {size:>8} {date} ").into_bytes();
        line.extend(rawbytes::encode(&e.path).iter());
        if e.kind.is_symlink()
            && let Ok(target) = link_text(&e.fs())
        {
            line.extend(b" -> ");
            line.extend(rawbytes::encode(&target).iter());
        }
        line.push(b'\n');
        line
    }

    /// The type of the file system that an entry is on. @param e: the entry.
    fn fs_type(&mut self, e: &mut Entry) -> &str {
        let id = if cfg!(windows) { 0 } else { e.stat(false).map_or(0, |stat| stat.dev) };
        self.fs_types.of(id, || e.fs())
    }
}

/// `-timewindow` comparisons, as GNU's `pred_timewindow` makes them.
fn window_holds(cmp: Cmp, t: i128, reference: i128, window: i128) -> bool {
    match cmp {
        Cmp::Gt => t > reference,
        Cmp::Lt => t < reference,
        Cmp::Eq => {
            let delta = t - reference;
            delta > 0 && delta <= window
        }
    }
}

/// Whether an account `name` (or number) is the file's.
fn account_is(name: &str, actual: Option<&str>, id: u64) -> bool {
    if actual.is_some_and(|a| a.eq_ignore_ascii_case(name)) {
        return true;
    }
    number(name).is_some_and(|n| n == id)
}

/// The `find` builtin.
pub struct Find {
    args: Vec<CommandArg>,
}

impl ParseArgs for Find {
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - search for files in a directory hierarchy\n"),
            _ => String::new(),
        })
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Find {
    type Error = brush_core::Error;

    /// @param context: the running command.
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let args: Vec<String> = self.args.iter().map(ToString::to_string).collect();
        let host = Host {
            places: Places::of(&context, &args),
            tz: ls::time_zone(context.shell.exported_str("TZ").as_deref()),
            now: SystemTime::now(),
            chars: Chars::of_input(context.shell.programs_count_bytes()),
        };
        let mut err: Box<dyn Write + Send> = Box::new(context.stderr());
        let (messages, parsed) = parse(&args, &host);
        let _ = err.write_all(messages.as_bytes());
        let program = match parsed {
            Ok(Parsed::Run(program)) => program,
            Ok(Parsed::Help) => {
                let _ = context.stdout().write_all(USAGE.as_bytes());
                return Ok(ExecutionResult::new(0));
            }
            Ok(Parsed::Version) => {
                let _ = writeln!(context.stdout(), "find (lajush) {}", env!("CARGO_PKG_VERSION"));
                return Ok(ExecutionResult::new(0));
            }
            Err(Fatal(text)) => {
                let _ = err.write_all(text.as_bytes());
                return Ok(ExecutionResult::new(1));
            }
        };
        let Program { mut starts, mut expr, o, files, execdir_batches } = *program;
        if let Some(from) = &o.files0_from {
            if !starts.is_empty() {
                let _ = writeln!(err, "find: extra operand {}", quoted(&starts[0]));
                let _ = writeln!(err, "find: file operands cannot be combined with -files0-from");
                return Ok(ExecutionResult::new(1));
            }
            let mut bytes = Vec::new();
            let read = if from == "-" {
                Watched(context.stdin()).read_to_end(&mut bytes)
            } else {
                crate::input::open(&host.path(from, true)).and_then(|mut f| f.read_to_end(&mut bytes))
            };
            if let Err(e) = read {
                let _ = writeln!(err, "find: cannot open {} for reading: {}", quoted(from), os_error_text(&e));
                return Ok(ExecutionResult::new(1));
            }
            if bytes.last() == Some(&0) {
                bytes.pop();
            }
            if !bytes.is_empty() {
                starts = bytes.split(|&b| b == 0).map(rawbytes::decode).collect();
            }
        } else if starts.is_empty() {
            starts.push(".".into());
        }
        let out: Box<dyn Write + Send> = Box::new(context.stdout());
        let mut finder = Finder {
            ctx: context,
            out: TextOut::with_capacity(64 * 1024, out),
            err,
            files,
            o,
            host,
            status: 0,
            quit: false,
            pruned: false,
            level: None,
            execdir_batches,
            runs: expr.any(|test| matches!(test, Test::Exec(_))),
            reads_status: expr.any(Test::reads_status),
            only_names: !expr.any(|test| test.reads_status() || matches!(test, Test::Exec(_) | Test::Delete)),
            view: None,
            fs_types: Kinds::default(),
            start_dev: None,
        };
        for (n, start) in starts.iter().enumerate() {
            if finder.quit {
                break;
            }
            if finder.o.files0_from.is_some() && start.is_empty() {
                let from = finder.o.files0_from.clone().unwrap_or_default();
                let _ = writeln!(finder.err, "find: {}:{}: invalid zero-length file name", quoted(&from), n + 1);
                finder.status = 1;
                continue;
            }
            finder.level = None;
            finder.start(&mut expr, start).await;
        }
        finder.flush_batches(&mut expr, false).await;
        if let Err(e) = finder.out.flush() {
            if e.kind() == io::ErrorKind::BrokenPipe {
                finder.status = BROKEN_PIPE_STATUS;
            } else {
                let _ = writeln!(finder.err, "find: write error: {}", os_error_text(&e));
                finder.status = 1;
            }
        }
        for f in &mut finder.files {
            let _ = f.flush();
        }
        Ok(ExecutionResult::new(finder.status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emacs_patterns_become_gnu_bre() {
        assert_eq!(emacs_to_basic(".*/b/.+"), ".*/b/.\\+");
        assert_eq!(emacs_to_basic("a\\+b?"), "a+b\\?");
        assert_eq!(emacs_to_basic("[+?]x"), "[+?]x");
        assert_eq!(emacs_to_basic(".*/\\(one\\|deep\\)\\.txt"), ".*/\\(one\\|deep\\)\\.txt");
    }

    #[test]
    fn the_whole_path_must_match() {
        let re = PathRegex::new(".*\\.txt", RegexType::Emacs, false, Chars::Utf8).unwrap();
        assert!(re.is_match(b"t/a/one.txt"));
        assert!(!re.is_match(b"t/a/one.txt~"));
        let re = PathRegex::new("a.*", RegexType::Emacs, false, Chars::Utf8).unwrap();
        assert!(!re.is_match(b"t/a"));
    }

    fn host() -> Host {
        Host { places: Places::below(std::env::temp_dir()), tz: jiff::tz::TimeZone::UTC, now: SystemTime::now(), chars: Chars::Utf8 }
    }

    fn error_of(args: &[&str]) -> String {
        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
        match parse(&args, &host()).1 {
            Err(Fatal(text)) => text,
            Ok(_) => String::new(),
        }
    }

    #[test]
    fn malformed_expressions_get_gnu_messages() {
        assert_eq!(
            error_of(&["t", "("]),
            "find: invalid expression; expected to find a ')' but didn't see one. Perhaps you need an extra predicate after '('\n"
        );
        assert_eq!(
            error_of(&["t", "-o", "-print"]),
            "find: invalid expression; you have used a binary operator '-o' with nothing before it.\n"
        );
        assert_eq!(error_of(&["t", "-name", "x", "-o"]), "find: expected an expression after '-o'\n");
        assert_eq!(error_of(&["t", "!"]), "find: expected an expression after '!'\n");
        assert_eq!(error_of(&["t", "(", ")"]), "find: invalid expression; empty parentheses are not allowed.\n");
        assert_eq!(error_of(&["t", "-name"]), "find: missing argument to `-name'\n");
        assert_eq!(error_of(&["t", "-bogus"]), "find: unknown predicate `-bogus'\n");
        assert_eq!(error_of(&["t", "-exec"]), "find: missing argument to `-exec'\n");
        assert_eq!(error_of(&["t", "-exec", "echo", "{}"]), "find: missing argument to `-exec'\n");
        assert_eq!(error_of(&["t", "-mtime", "x"]), "find: invalid argument `x' to `-mtime'\n");
        assert_eq!(error_of(&["t", "-type", "x"]), "find: Unknown argument to -type: x\n");
        assert_eq!(error_of(&["t", "-size", "5q"]), "find: invalid -size type `q'\n");
        assert_eq!(error_of(&["t", "-printf", "%"]), "find: error: % at end of format string\n");
        assert_eq!(error_of(&["t", "-exec", "echo", "{}", "{}", "+"]), "find: Only one instance of {} is supported with -exec ... +\n");
        assert_eq!(error_of(&["t", "-maxdepth", "-1"]), "find: Expected a positive decimal integer argument to -maxdepth, but got '-1'\n");
        assert_eq!(error_of(&["t", "-print"]), "");
        assert_eq!(error_of(&["t", "-name", "a", "-print", ",", "-true"]), "");
    }

    #[test]
    fn printf_formats_pad_and_truncate_like_c() {
        assert_eq!(Spec::parse("-10").text(b"one.txt"), b"one.txt   ");
        assert_eq!(Spec::parse("10").text(b"one.txt"), b"   one.txt");
        assert_eq!(Spec::parse(".2").text(b"one.txt"), b"on");
        assert_eq!(Spec::parse("05").text(b"6"), b"    6");
        assert_eq!(Spec::parse("05").int(6), b"00006");
        assert_eq!(Spec::parse("+").int(6), b"+6");
        assert_eq!(Spec::parse("#").octal(0o644), b"0644");
        assert_eq!(Spec::parse("").general(1.0), b"1");
        assert_eq!(Spec::parse("").general(0.5), b"0.5");
    }

    #[test]
    fn modes_are_read_from_ls() {
        assert_eq!(mode_bits("-rw-r--r--"), 0o644);
        assert_eq!(mode_bits("drwxr-xr-x"), 0o755);
    }

    #[test]
    fn paths_split_as_gnu_splits_them() {
        assert_eq!(base_name("t/a/one.txt"), "one.txt");
        assert_eq!(base_name("t/"), "t/");
        assert_eq!(match_name("t/"), "t");
        assert_eq!(leading_dirs("t/a/one.txt"), "t/a");
        assert_eq!(leading_dirs("t"), ".");
        assert_eq!(join_path("t/", OsStr::new("a")), "t/a");
        assert_eq!(join_path("t//a", OsStr::new("b")), "t//a/b");
    }

    #[test]
    fn relative_times_invert_the_comparison() {
        let (cmp, r) = relative("+2", 10 * DAY * NANOS, DAY).unwrap().unwrap();
        assert_eq!((cmp, r), (Cmp::Lt, 8 * DAY * NANOS));
        let (cmp, _) = relative("-2", 0, DAY).unwrap().unwrap();
        assert_eq!(cmp, Cmp::Gt);
        assert!(relative("x", 0, DAY).unwrap().is_none());
    }
}
