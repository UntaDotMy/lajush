//! GNU coreutils 9.12 `tr`, run in process.
//!
//! Works on bytes, as GNU's does: each set is a list of bytes, ranges,
//! classes (ASCII only, as glibc's for single bytes in a UTF-8 locale),
//! equivalence classes and repeats, parsed and checked as GNU parses and
//! checks them. Arguments keep the bytes the shell carries
//! ([`brush_core::rawbytes`]), so `tr $'\x80' X` means that byte.

use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::{CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::rawbytes;
use brush_core::ExecutionResult;
use std::io::{self, BufWriter, Read, Write};

use crate::builtin_io::{BROKEN_PIPE_STATUS, CHUNK, Failure, describe, os_error_text, read_some};
use crate::getopt::{Item, Spec, scan};
use crate::utf8::step;

const SPEC: Spec = Spec {
    flags: "AcCdst",
    valued: "",
    optional: &[],
    long: &[
        ("complement", false),
        ("delete", false),
        ("help", false),
        ("squeeze-repeats", false),
        ("truncate-set1", false),
        ("version", false),
    ],
};

/// The largest repeat count and set length GNU accepts.
const MAX_COUNT: u64 = u64::MAX - 1;

/// A character class, as glibc defines it for single bytes in a UTF-8
/// locale: ASCII members only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Alnum,
    Alpha,
    Blank,
    Cntrl,
    Digit,
    Graph,
    Lower,
    Print,
    Punct,
    Space,
    Upper,
    Xdigit,
}

const CLASSES: [(&[u8], Class); 12] = [
    (b"alnum", Class::Alnum),
    (b"alpha", Class::Alpha),
    (b"blank", Class::Blank),
    (b"cntrl", Class::Cntrl),
    (b"digit", Class::Digit),
    (b"graph", Class::Graph),
    (b"lower", Class::Lower),
    (b"print", Class::Print),
    (b"punct", Class::Punct),
    (b"space", Class::Space),
    (b"upper", Class::Upper),
    (b"xdigit", Class::Xdigit),
];

impl Class {
    fn has(self, c: u8) -> bool {
        match self {
            Class::Alnum => c.is_ascii_alphanumeric(),
            Class::Alpha => c.is_ascii_alphabetic(),
            Class::Blank => c == b' ' || c == b'\t',
            Class::Cntrl => c < 0x20 || c == 0x7f,
            Class::Digit => c.is_ascii_digit(),
            Class::Graph => (0x21..=0x7e).contains(&c),
            Class::Lower => c.is_ascii_lowercase(),
            Class::Print => (0x20..=0x7e).contains(&c),
            Class::Punct => c.is_ascii_punctuation(),
            Class::Space => matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r'),
            Class::Upper => c.is_ascii_uppercase(),
            Class::Xdigit => c.is_ascii_hexdigit(),
        }
    }

    /// The first member at or after `from`.
    fn next_member(self, from: usize) -> Option<u8> {
        (from..256).map(|c| c as u8).find(|&c| self.has(c))
    }
}

/// Whether a class read is `[:lower:]` or `[:upper:]`, which pair up for
/// case conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Lower,
    Upper,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Elem {
    Char(u8),
    Range(u8, u8),
    Class(Class),
    Equiv(u8),
    /// A byte and its count; 0 is `[c*]` until a length is given.
    Repeat(u8, u64),
}

/// One parsed set, read with [`Cursor`]s.
#[derive(Debug, Default)]
struct Set {
    elems: Vec<Elem>,
    length: u64,
    indefinite: Vec<usize>,
    has_equiv: bool,
    has_class: bool,
    /// A class other than `lower` and `upper`.
    has_restricted_class: bool,
}

/// Where a read through a [`Set`] stands: an element, and the state within
/// it (`None` before its first byte).
#[derive(Clone, Copy, Debug, Default)]
struct Cursor {
    at: usize,
    state: Option<u64>,
}

impl Cursor {
    /// Moves past the current element.
    fn skip(&mut self) {
        self.at += 1;
        self.state = None;
    }
}

impl Set {
    /// The next byte, as GNU's `get_next`, and whether it came from a case
    /// class.
    fn next(&self, cur: &mut Cursor, case: &mut Case) -> Option<u8> {
        *case = Case::None;
        loop {
            let elem = *self.elems.get(cur.at)?;
            return Some(match elem {
                Elem::Char(c) | Elem::Equiv(c) => {
                    cur.skip();
                    c
                }
                Elem::Range(first, last) => {
                    let c = cur.state.map_or(first, |s| s as u8 + 1);
                    if c == last {
                        cur.skip();
                    } else {
                        cur.state = Some(u64::from(c));
                    }
                    c
                }
                Elem::Class(class) => {
                    *case = match class {
                        Class::Lower => Case::Lower,
                        Class::Upper => Case::Upper,
                        _ => Case::None,
                    };
                    let c = match cur.state {
                        Some(s) => s as u8,
                        None => class.next_member(0).expect("every class has a member"),
                    };
                    match class.next_member(usize::from(c) + 1) {
                        Some(n) => cur.state = Some(u64::from(n)),
                        None => cur.skip(),
                    }
                    c
                }
                Elem::Repeat(_, 0) => {
                    cur.skip();
                    continue;
                }
                Elem::Repeat(c, n) => {
                    let done = cur.state.unwrap_or(0) + 1;
                    if done == n {
                        cur.skip();
                    } else {
                        cur.state = Some(done);
                    }
                    c
                }
            });
        }
    }

    /// Every byte the set lists.
    fn members(&self) -> [bool; 256] {
        let mut set = [false; 256];
        let (mut cur, mut case) = (Cursor::default(), Case::None);
        while let Some(c) = self.next(&mut cur, &mut case) {
            set[usize::from(c)] = true;
        }
        set
    }

    /// GNU's `get_spec_stats`: the length and what kinds of element the set
    /// holds.
    fn stats(&mut self) -> Result<(), String> {
        let mut length: u64 = 0;
        self.indefinite.clear();
        (self.has_equiv, self.has_class, self.has_restricted_class) = (false, false, false);
        for (at, elem) in self.elems.iter().enumerate() {
            let len = match *elem {
                Elem::Char(_) => 1,
                Elem::Range(first, last) => u64::from(last - first) + 1,
                Elem::Class(class) => {
                    self.has_class = true;
                    if !matches!(class, Class::Lower | Class::Upper) {
                        self.has_restricted_class = true;
                    }
                    (0..=255u8).filter(|&c| class.has(c)).count() as u64
                }
                Elem::Equiv(_) => {
                    self.has_equiv = true;
                    1
                }
                Elem::Repeat(_, 0) => {
                    self.indefinite.push(at);
                    0
                }
                Elem::Repeat(_, n) => n,
            };
            length = length.checked_add(len).filter(|&l| l <= MAX_COUNT).ok_or("too many characters in set")?;
        }
        self.length = length;
        Ok(())
    }

    /// Whether every byte the set lists is the same one.
    fn homogeneous(&self) -> bool {
        let (mut cur, mut case) = (Cursor::default(), Case::None);
        let Some(first) = self.next(&mut cur, &mut case) else { return false };
        while let Some(c) = self.next(&mut cur, &mut case) {
            if c != first {
                return false;
            }
        }
        true
    }
}

/// A byte as GNU's `make_printable_char` shows it.
fn printable_char(c: u8) -> String {
    if (0x20..=0x7e).contains(&c) { char::from(c).to_string() } else { format!("\\{c:03o}") }
}

/// Bytes as GNU's `make_printable_str` shows them.
fn printable_str(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&c| match c {
            b'\\' => "\\".to_string(),
            0x07 => "\\a".to_string(),
            0x08 => "\\b".to_string(),
            0x0c => "\\f".to_string(),
            b'\n' => "\\n".to_string(),
            b'\r' => "\\r".to_string(),
            b'\t' => "\\t".to_string(),
            0x0b => "\\v".to_string(),
            c => printable_char(c),
        })
        .collect()
}

/// Text quoted as GNU's `quote` does in a UTF-8 locale, with `'` for its
/// curly quotes: a backslash doubled, control characters escaped, and a
/// byte that is not UTF-8 in octal.
fn quote(bytes: &[u8]) -> String {
    let mut out = String::from("'");
    let mut at = 0;
    while at < bytes.len() {
        let (n, c) = step(&bytes[at..]);
        match c {
            Some('\\') => out.push_str("\\\\"),
            Some('\u{7}') => out.push_str("\\a"),
            Some('\u{8}') => out.push_str("\\b"),
            Some('\u{c}') => out.push_str("\\f"),
            Some('\n') => out.push_str("\\n"),
            Some('\r') => out.push_str("\\r"),
            Some('\t') => out.push_str("\\t"),
            Some('\u{b}') => out.push_str("\\v"),
            Some(c) if !c.is_control() => out.push(c),
            _ => bytes[at..at + n].iter().for_each(|b| out.push_str(&format!("\\{b:03o}"))),
        }
        at += n;
    }
    out.push('\'');
    out
}

/// An argument with its escapes read: the bytes, and which came from an
/// escape.
struct Unquoted {
    s: Vec<u8>,
    escaped: Vec<bool>,
}

impl Unquoted {
    fn is(&self, i: usize, c: u8) -> bool {
        self.s.get(i) == Some(&c) && !self.escaped[i]
    }
}

/// GNU's `unquote`: reads backslash escapes; warnings go to `warn`.
fn unquote(arg: &[u8], warn: &mut impl FnMut(String)) -> Unquoted {
    let at = |i: usize| arg.get(i).copied().unwrap_or(0);
    let octal = |i: usize| at(i).checked_sub(b'0').filter(|d| *d <= 7);
    let (mut s, mut escaped) = (Vec::with_capacity(arg.len()), Vec::with_capacity(arg.len()));
    let mut i = 0;
    while i < arg.len() {
        if arg[i] != b'\\' {
            s.push(arg[i]);
            escaped.push(false);
            i += 1;
            continue;
        }
        let (mut was_escaped, mut advance) = (true, 2);
        let c = match at(i + 1) {
            b'\\' => b'\\',
            b'a' => 0x07,
            b'b' => 0x08,
            b'f' => 0x0c,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 0x0b,
            b'0'..=b'7' => {
                let mut c = u32::from(at(i + 1) - b'0');
                if let Some(d) = octal(i + 2) {
                    c = 8 * c + u32::from(d);
                    i += 1;
                    if let Some(d) = octal(i + 2) {
                        if 8 * c + u32::from(d) < 256 {
                            c = 8 * c + u32::from(d);
                            i += 1;
                        } else {
                            let (a, b, d) = (char::from(at(i)), char::from(at(i + 1)), char::from(at(i + 2)));
                            warn(format!(
                                "warning: the ambiguous octal escape \\{a}{b}{d} is being\n\tinterpreted as the 2-byte sequence \\0{a}{b}, {d}"
                            ));
                        }
                    }
                }
                c as u8
            }
            0 => {
                warn("warning: an unescaped backslash at end of string is not portable".to_string());
                (was_escaped, advance) = (false, 1);
                b'\\'
            }
            other => other,
        };
        i += advance;
        s.push(c);
        escaped.push(was_escaped);
    }
    Unquoted { s, escaped }
}

/// GNU's `find_closing_delim`: where `delim` followed by `]`, neither
/// escaped, starts at or after `from`.
fn closing_delim(es: &Unquoted, from: usize, delim: u8) -> Option<usize> {
    (from..es.s.len().saturating_sub(1)).find(|&i| es.is(i, delim) && es.is(i + 1, b']'))
}

/// `strtoumax` as GNU's `xstrtoumax` uses it, without suffixes: the value
/// and where the number ended.
fn parse_count(text: &[u8], base: u32) -> Option<(u64, usize)> {
    let mut i = text.iter().take_while(|c| matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')).count();
    match text.get(i) {
        Some(b'-') => return None,
        Some(b'+') => i += 1,
        _ => {}
    }
    let start = i;
    let mut value: u64 = 0;
    while let Some(d) = text.get(i).and_then(|&c| char::from(c).to_digit(base)) {
        value = value.checked_mul(u64::from(base))?.checked_add(u64::from(d))?;
        i += 1;
    }
    (i > start).then_some((value, i))
}

/// GNU's `find_bracketed_repeat` for `[c*n]` starting at `start` (the
/// byte to repeat): the byte, its count and the closing bracket, or `None`
/// when it is no such construct.
fn bracketed_repeat(es: &Unquoted, start: usize) -> Result<Option<(u8, u64, usize)>, String> {
    if !es.is(start + 1, b'*') {
        return Ok(None);
    }
    let mut i = start + 2;
    while i < es.s.len() && !es.escaped[i] {
        if es.s[i] == b']' {
            let digits = &es.s[start + 2..i];
            let count = if digits.is_empty() {
                0
            } else {
                let base = if digits[0] == b'0' { 8 } else { 10 };
                match parse_count(&es.s[start + 2..], base) {
                    Some((n, end)) if end == digits.len() && n <= MAX_COUNT => n,
                    _ => return Err(format!("invalid repeat count {} in [c*n] construct", quote(printable_str(digits).as_bytes()))),
                }
            };
            return Ok(Some((es.s[start], count, i)));
        }
        i += 1;
    }
    Ok(None)
}

/// GNU's `star_digits_closebracket`: `*`, digits, then `]`, at `i`.
fn star_digits_closebracket(es: &Unquoted, i: usize) -> bool {
    if !es.is(i, b'*') {
        return false;
    }
    for k in i + 1..es.s.len() {
        if !es.s[k].is_ascii_digit() || es.escaped[k] {
            return es.is(k, b']');
        }
    }
    false
}

/// GNU's `build_spec_list`.
fn build(es: &Unquoted) -> Result<Set, String> {
    let s = &es.s;
    let mut set = Set::default();
    let mut i = 0;
    while i + 2 < s.len() {
        if es.is(i, b'[') {
            if es.is(i + 1, b':') || es.is(i + 1, b'=') {
                let delim = s[i + 1];
                if let Some(close) = closing_delim(es, i + 2, delim) {
                    let operand = &s[i + 2..close];
                    if operand.is_empty() {
                        return Err(if delim == b':' {
                            "missing character class name '[::]'".to_string()
                        } else {
                            "missing equivalence class character '[==]'".to_string()
                        });
                    }
                    let elem = if delim == b':' {
                        CLASSES.iter().find(|(name, _)| *name == operand).map(|&(_, class)| Elem::Class(class))
                    } else {
                        (operand.len() == 1).then(|| Elem::Equiv(operand[0]))
                    };
                    match elem {
                        Some(elem) => {
                            set.elems.push(elem);
                            i = close + 2;
                            continue;
                        }
                        None if star_digits_closebracket(es, i + 2) => {}
                        None if delim == b':' => {
                            return Err(format!("invalid character class {}", quote(printable_str(operand).as_bytes())));
                        }
                        None => {
                            return Err(format!("{}: equivalence class operand must be a single character", printable_str(operand)));
                        }
                    }
                }
            }
            if let Some((c, count, close)) = bracketed_repeat(es, i + 1)? {
                set.elems.push(Elem::Repeat(c, count));
                i = close + 1;
                continue;
            }
        }
        if es.is(i + 1, b'-') {
            let (first, last) = (s[i], s[i + 2]);
            if last < first {
                return Err(format!(
                    "range-endpoints of '{}-{}' are in reverse collating sequence order",
                    printable_char(first),
                    printable_char(last)
                ));
            }
            set.elems.push(Elem::Range(first, last));
            i += 3;
        } else {
            set.elems.push(Elem::Char(s[i]));
            i += 1;
        }
    }
    set.elems.extend(s[i..].iter().map(|&c| Elem::Char(c)));
    Ok(set)
}

/// What `tr` does to its input, decided from its sets.
#[derive(Debug)]
struct Plan {
    delete: Option<[bool; 256]>,
    xlate: Option<[u8; 256]>,
    squeeze: Option<[bool; 256]>,
}

/// GNU's `validate_case_classes`: case classes in string2 must line up with
/// case classes in string1; each pair counts as one byte.
fn validate_case_classes(s1: &mut Set, s2: &mut Set) -> Result<(), String> {
    if !s2.has_class {
        return Ok(());
    }
    let (mut c1, mut c2) = (Cursor::default(), Cursor::default());
    let (mut new1, mut new2) = (true, true);
    loop {
        let (mut case1, mut case2) = (Case::None, Case::None);
        let b1 = s1.next(&mut c1, &mut case1);
        let b2 = s2.next(&mut c2, &mut case2);
        if new2 && case2 != Case::None && !(new1 && case1 != Case::None) {
            return Err("misaligned [:upper:] and/or [:lower:] construct".to_string());
        }
        if case2 != Case::None {
            c1.skip();
            c2.skip();
            s1.length = s1.length.wrapping_sub(25);
            s2.length = s2.length.wrapping_sub(25);
        }
        (new1, new2) = (c1.state.is_none(), c2.state.is_none());
        if b1.is_none() || b2.is_none() {
            return Ok(());
        }
    }
}

/// Checks the sets as GNU's `validate` does and works out what to do.
fn plan(mut s1: Set, s2: Option<Set>, o: &Flags) -> Result<Plan, String> {
    s1.stats()?;
    if o.complement {
        s1.length = s1.members().iter().filter(|&&m| !m).count() as u64;
    }
    if !s1.indefinite.is_empty() {
        return Err("the [c*] repeat construct may not appear in string1".to_string());
    }
    let translating = s2.is_some() && !o.delete;
    let mut s2 = s2;
    if let Some(s2) = s2.as_mut() {
        s2.stats()?;
        if s1.length >= s2.length && s2.indefinite.len() == 1 {
            let at = s2.indefinite[0];
            if let Elem::Repeat(c, _) = s2.elems[at] {
                s2.elems[at] = Elem::Repeat(c, s1.length - s2.length);
            }
            s2.length = s1.length;
        }
        if s2.indefinite.len() > 1 {
            return Err("only one [c*] repeat construct may appear in string2".to_string());
        }
        if translating {
            if s2.has_equiv {
                return Err("[=c=] expressions may not appear in string2 when translating".to_string());
            }
            if s2.has_restricted_class {
                return Err("when translating, the only character classes that may appear in\nstring2 are 'upper' and 'lower'".to_string());
            }
            if !o.complement {
                validate_case_classes(&mut s1, s2)?;
            }
            if s1.length > s2.length && !o.truncate {
                if s2.length == 0 {
                    return Err("when not truncating set1, string2 must be non-empty".to_string());
                }
                let fill = match s2.elems.last() {
                    Some(Elem::Char(c)) | Some(Elem::Repeat(c, _)) => *c,
                    Some(Elem::Range(_, last)) => *last,
                    Some(Elem::Class(_)) => {
                        return Err("when translating with string1 longer than string2,\nthe latter string must not end with a character class".to_string());
                    }
                    Some(Elem::Equiv(_)) | None => unreachable!("checked above"),
                };
                s2.elems.push(Elem::Repeat(fill, s1.length - s2.length));
                s2.length = s1.length;
            }
            if o.complement && s1.has_class && !(s2.length == s1.length && s2.homogeneous()) {
                return Err("when translating with complemented character classes,\nstring2 must map all characters in the domain to one".to_string());
            }
        } else if !s2.indefinite.is_empty() {
            return Err("the [c*] construct may appear in string2 only when translating".to_string());
        }
    }
    let complemented = |set: &Set, complement: bool| {
        let mut members = set.members();
        if complement {
            members.iter_mut().for_each(|m| *m = !*m);
        }
        members
    };
    Ok(match (o.delete, o.squeeze, s2) {
        (false, true, None) => Plan { delete: None, xlate: None, squeeze: Some(complemented(&s1, o.complement)) },
        (true, false, None) => Plan { delete: Some(complemented(&s1, o.complement)), xlate: None, squeeze: None },
        (true, true, Some(s2)) => {
            Plan { delete: Some(complemented(&s1, o.complement)), xlate: None, squeeze: Some(complemented(&s2, false)) }
        }
        (false, squeeze, Some(s2)) => {
            let mut xlate: [u8; 256] = std::array::from_fn(|i| i as u8);
            if o.complement {
                let in_s1 = s1.members();
                let (mut cur, mut case) = (Cursor::default(), Case::None);
                for i in (0..256).filter(|&i| !in_s1[i]) {
                    match s2.next(&mut cur, &mut case) {
                        Some(c) => xlate[i] = c,
                        None => break,
                    }
                }
            } else {
                let (mut c1, mut c2) = (Cursor::default(), Cursor::default());
                loop {
                    let (mut case1, mut case2) = (Case::None, Case::None);
                    let b1 = s1.next(&mut c1, &mut case1);
                    let b2 = s2.next(&mut c2, &mut case2);
                    match (case1, case2) {
                        (Case::Lower, Case::Upper) => (b'a'..=b'z').for_each(|c| xlate[usize::from(c)] = c.to_ascii_uppercase()),
                        (Case::Upper, Case::Lower) => (b'A'..=b'Z').for_each(|c| xlate[usize::from(c)] = c.to_ascii_lowercase()),
                        _ => match (b1, b2) {
                            (Some(b1), Some(b2)) => xlate[usize::from(b1)] = b2,
                            _ => break,
                        },
                    }
                    if case2 != Case::None {
                        c1.skip();
                        c2.skip();
                    }
                }
            }
            Plan { delete: None, xlate: Some(xlate), squeeze: squeeze.then(|| complemented(&s2, false)) }
        }
        other => unreachable!("operand counts are checked first: {other:?}"),
    })
}

/// The options.
#[derive(Debug, Default)]
struct Flags {
    complement: bool,
    delete: bool,
    squeeze: bool,
    truncate: bool,
}

/// Why `tr` stops before reading.
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    Help,
    Version,
    /// Followed by the hint to try `--help`.
    Usage(String),
    /// Alone.
    Fatal(String),
}

/// Reads the arguments (as bytes) and the sets, as GNU does: options end at
/// the first operand. Warnings go to `warn` as they arise.
fn parse(args: &[Vec<u8>], warn: &mut impl FnMut(String)) -> Result<Plan, Stop> {
    let first_operand = args.iter().position(|a| a.as_slice() == b"--" || a.as_slice() == b"-" || !a.starts_with(b"-"));
    let (options, operands) = match first_operand {
        Some(at) if args[at].as_slice() == b"--" => (&args[..at], &args[at + 1..]),
        Some(at) => (&args[..at], &args[at..]),
        None => (args, &args[args.len()..]),
    };
    let texts: Vec<String> = options.iter().map(|a| String::from_utf8_lossy(a).into_owned()).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let mut o = Flags::default();
    for item in scan(&texts, &SPEC) {
        match item.map_err(Stop::Usage)? {
            Item::Short('A', _) => {}
            Item::Short('c' | 'C', _) | Item::Long("complement", _) => o.complement = true,
            Item::Short('d', _) | Item::Long("delete", _) => o.delete = true,
            Item::Short('s', _) | Item::Long("squeeze-repeats", _) => o.squeeze = true,
            Item::Short('t', _) | Item::Long("truncate-set1", _) => o.truncate = true,
            Item::Long("help", _) => return Err(Stop::Help),
            Item::Long("version", _) => return Err(Stop::Version),
            other => unreachable!("{other:?} is in SPEC but not handled"),
        }
    }
    let n = operands.len();
    let min = 1 + usize::from(o.delete == o.squeeze);
    let max = 1 + usize::from(o.delete <= o.squeeze);
    if n < min {
        return Err(Stop::Usage(match operands.last() {
            None => "missing operand".to_string(),
            Some(last) => format!(
                "missing operand after {}\n{}",
                quote(last),
                if o.squeeze {
                    "Two strings must be given when both deleting and squeezing repeats."
                } else {
                    "Two strings must be given when translating."
                }
            ),
        }));
    }
    if n > max {
        let extra = quote(&operands[max]);
        return Err(Stop::Usage(if n == 2 {
            format!("extra operand {extra}\nOnly one string may be given when deleting without squeezing repeats.")
        } else {
            format!("extra operand {extra}")
        }));
    }
    let s1 = build(&unquote(&operands[0], warn)).map_err(Stop::Fatal)?;
    let s2 = match operands.get(1) {
        Some(arg) => Some(build(&unquote(arg, warn)).map_err(Stop::Fatal)?),
        None => None,
    };
    plan(s1, s2, &o).map_err(Stop::Fatal)
}

/// Moves the bytes of `buf` that `keep` accepts, in order, to its front;
/// returns how many there are.
fn compact(buf: &mut [u8], mut keep: impl FnMut(u8) -> bool) -> usize {
    let mut kept = 0;
    let mut read = 0;
    while read < buf.len() {
        let c = buf[read];
        if keep(c) {
            buf[kept] = c;
            kept += 1;
        }
        read += 1;
    }
    kept
}

/// Copies `from` to `to` as `plan` says, in large reads.
fn filter(from: &mut impl Read, plan: &Plan, to: &mut impl Write) -> Result<(), Failure> {
    let mut buf = vec![0u8; CHUNK];
    let mut last: Option<u8> = None;
    loop {
        let mut len = read_some(from, &mut buf)?;
        if len == 0 {
            return Ok(());
        }
        if let Some(delete) = &plan.delete {
            len = compact(&mut buf[..len], |c| !delete[usize::from(c)]);
        }
        if let Some(xlate) = &plan.xlate {
            buf[..len].iter_mut().for_each(|c| *c = xlate[usize::from(*c)]);
        }
        if let Some(squeeze) = &plan.squeeze {
            len = compact(&mut buf[..len], |c| {
                let keep = !(squeeze[usize::from(c)] && last == Some(c));
                if keep {
                    last = Some(c);
                }
                keep
            });
        }
        to.write_all(&buf[..len]).map_err(Failure::Write)?;
    }
}

/// The `tr` builtin.
pub struct Tr {
    args: Vec<CommandArg>,
}

impl ParseArgs for Tr {
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - translate or delete characters\n"),
            _ => String::new(),
        })
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

const USAGE: &str = "Usage: tr [OPTION]... STRING1 [STRING2]
Translate, squeeze, and/or delete characters from standard input,
writing to standard output.  STRING1 and STRING2 specify arrays of
characters ARRAY1 and ARRAY2 that control the action.

  -c, -C, --complement
         use the complement of ARRAY1
  -d, --delete
         delete characters in ARRAY1, do not translate
  -s, --squeeze-repeats
         replace each sequence of a repeated character
         that is listed in the last specified ARRAY,
         with a single occurrence of that character
  -t, --truncate-set1
         first truncate ARRAY1 to length of ARRAY2
      --help
         display this help and exit
      --version
         output version information and exit

ARRAYs are specified as strings of characters.  Most represent themselves.
Interpreted sequences are:

  \\NNN            character with octal value NNN (1 to 3 octal digits)
  \\\\              backslash
  \\a              audible BEL
  \\b              backspace
  \\f              form feed
  \\n              new line
  \\r              return
  \\t              horizontal tab
  \\v              vertical tab
  CHAR1-CHAR2     all characters from CHAR1 to CHAR2 in ascending order
  [CHAR*]         in ARRAY2, copies of CHAR until length of ARRAY1
  [CHAR*REPEAT]   REPEAT copies of CHAR, REPEAT octal if starting with 0
  [:alnum:]       all letters and digits
  [:alpha:]       all letters
  [:blank:]       all horizontal whitespace
  [:cntrl:]       all control characters
  [:digit:]       all digits
  [:graph:]       all printable characters, not including space
  [:lower:]       all lower case letters
  [:print:]       all printable characters, including space
  [:punct:]       all punctuation characters
  [:space:]       all horizontal or vertical whitespace
  [:upper:]       all upper case letters
  [:xdigit:]      all hexadecimal digits
  [=CHAR=]        all characters which are equivalent to CHAR

Translation occurs if -d is not given and both STRING1 and STRING2 appear.
-t is only significant when translating.  ARRAY2 is extended to length of
ARRAY1 by repeating its last character as necessary.  Excess characters
of ARRAY2 are ignored.  Character classes expand in unspecified order;
while translating, '[:lower:]' and '[:upper:]' may be used in pairs to
specify case conversion.  Squeezing occurs after translation or deletion.
Arguments like '[...]' should be quoted, to avoid potential shell globbing.
";

impl<SE: ShellExtensions> Builtin<SE> for Tr {
    type Error = brush_core::Error;

    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        // Bytes, not `arg_texts`: the sets take the bytes the shell carries.
        let args: Vec<Vec<u8>> = self.args.iter().map(|a| rawbytes::encode(&a.to_string()).into_owned()).collect();
        let mut warn = |message: String| {
            let _ = writeln!(context.stderr(), "tr: {message}");
        };
        let status = match parse(&args, &mut warn) {
            Ok(plan) => run(&context, &plan),
            Err(Stop::Help) => print(&context, USAGE),
            Err(Stop::Version) => print(&context, &format!("tr (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Err(Stop::Usage(message)) => {
                let _ = writeln!(context.stderr(), "tr: {message}\nTry 'tr --help' for more information.");
                1
            }
            Err(Stop::Fatal(message)) => {
                let _ = writeln!(context.stderr(), "tr: {message}");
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

/// Filters standard input to standard output; returns the status.
fn run<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, plan: &Plan) -> u8 {
    let mut out = BufWriter::with_capacity(CHUNK, context.stdout());
    let result = filter(&mut context.stdin(), plan, &mut out).and_then(|()| out.flush().map_err(Failure::Write));
    match result {
        Ok(()) => 0,
        Err(Failure::Read(e)) => {
            let _ = out.flush();
            let _ = writeln!(context.stderr(), "tr: read error: {}", os_error_text(&e));
            1
        }
        Err(Failure::Write(e)) => write_failed(context, &e),
    }
}

/// The status for a failed write: quiet when the reader went away (as the
/// in-process `cat` ends), otherwise reported.
fn write_failed<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, e: &io::Error) -> u8 {
    if e.kind() == io::ErrorKind::BrokenPipe {
        return BROKEN_PIPE_STATUS;
    }
    let _ = writeln!(context.stderr(), "tr: write error: {}", describe(e));
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_of(args: &[&str]) -> Plan {
        let args: Vec<Vec<u8>> = args.iter().map(|a| a.as_bytes().to_vec()).collect();
        parse(&args, &mut |w| panic!("warning: {w}")).expect("valid arguments")
    }

    /// Reads one byte at a time.
    struct Trickle<'a>(&'a [u8]);

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match (self.0.split_first(), buf.first_mut()) {
                (Some((&c, rest)), Some(slot)) => {
                    *slot = c;
                    self.0 = rest;
                    Ok(1)
                }
                _ => Ok(0),
            }
        }
    }

    fn both_ways(args: &[&str], input: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let plan = plan_of(args);
        let (mut whole, mut trickled) = (Vec::new(), Vec::new());
        assert!(filter(&mut &input[..], &plan, &mut whole).is_ok());
        assert!(filter(&mut Trickle(input), &plan, &mut trickled).is_ok());
        (whole, trickled)
    }

    /// Squeezing carries across reads: one byte at a time gives what one
    /// read gives.
    #[test]
    fn squeeze_carries_across_reads() {
        for (args, input, want) in [
            (&["-s", "a"][..], &b"aaabaaa\n"[..], &b"aba\n"[..]),
            (&["-s", "a-c", "x-z"], b"aabbcc\n", b"xyz\n"),
            (&["-ds", "b", "A"], b"AAbbAA\n", b"A\n"),
        ] {
            let (whole, trickled) = both_ways(args, input);
            assert_eq!((whole.as_slice(), trickled.as_slice()), (want, want), "{args:?}");
        }
    }

    #[test]
    fn quotes_as_gnu_quote_does() {
        assert_eq!(quote(b"a'b"), "'a'b'");
        assert_eq!(quote(b"a\\b"), "'a\\\\b'");
        assert_eq!(quote(b"a\tb"), "'a\\tb'");
        assert_eq!(quote(b"a\x80"), "'a\\200'");
        assert_eq!(quote("é".as_bytes()), "'é'");
    }
}
