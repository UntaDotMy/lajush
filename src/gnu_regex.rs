//! GNU basic and extended regular expressions, read into a regex-syntax
//! [`Hir`] that regex-automata runs.
//!
//! The pattern is parsed here rather than rewritten into the regex crate's
//! own syntax, whose escapes and bracket rules differ. Matching follows GNU
//! `grep` in a UTF-8 locale: `.` and the classes match whole characters,
//! never a line end, so a match never spans two lines; `[[:alpha:]]`,
//! `\w` and `-i` are Unicode-aware. Errors are GNU's messages.
//!
//! A back-reference (`\1` to `\9`) has no [`Hir`] form: it is written as a
//! capture with a reserved name and nothing inside (see [`backref_of`]).
//! Such a pattern comes back with [`Parsed::backrefs`] set and must go to
//! [`crate::backtrack`], never to regex-automata.

use brush_core::{rawbytes, stack};
use regex_syntax::hir::{
    Capture, Class, ClassBytes, ClassBytesRange, ClassUnicode, ClassUnicodeRange, Dot, Hir, HirKind, Look, Repetition,
};
use std::sync::OnceLock;

use crate::utf8::Chars;

/// Which GNU syntax a pattern is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Syntax {
    /// `grep` / `grep -G`: `\( \) \{ \} \| \+ \?` are operators.
    Basic,
    /// `grep -E`: `( ) { } | + ?` are operators.
    Extended,
}

/// The largest repetition count GNU accepts (`RE_DUP_MAX`).
const DUP_MAX: u32 = 32767;

/// How deep groups may nest: the memory that finding them takes grows with its square.
const DEEPEST: usize = 1000;

/// How many levels of a pattern fit in what is always left of the stack.
const SHALLOW: usize = 100;

/// How much of the stack a pattern with more is given.
const SPACE: usize = 32 * 1024 * 1024;

/// Compiles a pattern. What does that asks for no room on the stack on its way down, so a pattern that is nested deep gets enough of it first.
/// @param hir: the pattern. @param work: compiles it. @returns what that gives.
pub(crate) fn compiling<T>(hir: &Hir, work: impl FnOnce() -> T) -> T {
    let mut parts = vec![(hir, 0)];
    while let Some((part, level)) = parts.pop() {
        if level > SHALLOW {
            return stack::with_space(SPACE, work);
        }
        match part.kind() {
            HirKind::Capture(group) => parts.push((&group.sub, level + 1)),
            HirKind::Repetition(repeated) => parts.push((&repeated.sub, level + 1)),
            HirKind::Concat(all) | HirKind::Alternation(all) => parts.extend(all.iter().map(|one| (one, level + 1))),
            _ => {}
        }
    }
    work()
}

/// The name a back-reference's capture carries (no real group has a name).
const BACKREF: &str = "\0backref";

/// What `grep` and `sed` say of a class that is written without the list around it.
const CONFUSING: &str = "character class syntax is [[:space:]], not [:space:]";

/// What is said of a repetition with nothing to repeat.
const NOTHING: &str = "Invalid preceding regular expression";

/// What is said of a range that ends before it starts, or has no end that could be one.
const BACKWARDS: &str = "Invalid range end";

/// What is said of a list, a group or an interval with no end.
const UNMATCHED_LIST: &str = "Unmatched [, [^, [:, [., or [=";
const UNMATCHED_GROUP: &str = "Unmatched ( or \\(";
const UNMATCHED_BRACE: &str = "Unmatched \\{";

/// What is said of an interval that is none.
const WRONG_BRACE: &str = "Invalid content of \\{\\}";

/// What is said of a class or a character by a name that there is not.
const NO_CLASS: &str = "Invalid character class name";
const NO_ELEMENT: &str = "Invalid collation character";

/// What is said of a list with nothing behind its opening.
const WRONG: &str = "Invalid regular expression";

/// Not an error: the pattern holds a back-reference, so its groups must
/// capture after all (`grep` reads without them first).
const NEEDS_CAPTURES: &str = "\0captures";

/// A pattern read.
pub(crate) struct Parsed {
    pub(crate) hir: Hir,
    /// Capturing groups in it.
    pub(crate) groups: u32,
    /// Whether it holds a back-reference (see [`backref_of`]).
    pub(crate) backrefs: bool,
    /// What a character is.
    pub(crate) chars: Chars,
    /// Whether it has `[:name:]` where `[[:name:]]` may be meant.
    is_confusing: bool,
}

/// The group a back-reference stands for, if `cap` is one.
pub(crate) fn backref_of(cap: &Capture) -> Option<u32> {
    (cap.name.as_deref() == Some(BACKREF)).then_some(cap.index)
}

/// Reads `pattern`; with `ignore_case`, letters match either case. GNU's warnings about the pattern (without the `grep: warning: ` prefix) are added to `warnings`, in pattern order. Groups capture only when the pattern holds a back-reference.
/// @param pattern: it. @param syntax: how it is written. @param ignore_case: whether it takes no notice of case. @param chars: what a character is. @param warnings: gets the warnings.
pub(crate) fn parse(pattern: &str, syntax: Syntax, ignore_case: bool, chars: Chars, warnings: &mut Vec<String>) -> Result<Parsed, String> {
    let mut p = Parser::new(pattern, syntax, ignore_case, None, chars);
    let hir = match p.whole() {
        Err(e) if e == NEEDS_CAPTURES => {
            p = Parser::new(pattern, syntax, ignore_case, None, chars);
            p.capture = true;
            p.whole()?
        }
        other => other?,
    };
    warnings.append(&mut p.warnings);
    Ok(Parsed { hir, groups: p.groups, backrefs: p.backrefs, chars, is_confusing: p.is_confusing })
}

/// Reads a `sed` pattern, as GNU sed compiles it: the pattern space may hold several lines, so `.` and negated classes match a newline and `^` and `$` anchor at the ends of the whole space, unless `multiline` (the `M` flag) makes them line-wise. Groups capture, numbered by their opening; the count of groups comes back with the pattern. An ERE repetition with nothing to repeat, a `{` that starts no interval, or a `)` with no group, is an error, as in glibc.
/// @param pattern: it. @param syntax: how it is written. @param ignore_case: whether it takes no notice of case. @param multiline: the `M` flag. @param chars: what a character is.
pub(crate) fn parse_sed(pattern: &str, syntax: Syntax, ignore_case: bool, multiline: bool, chars: Chars) -> Result<Parsed, String> {
    let parsed = parse_space(pattern, syntax, ignore_case, Space { multiline, is_wide: !multiline, dialect: Dialect::Sed }, chars)?;
    if parsed.is_confusing { Err(CONFUSING.into()) } else { Ok(parsed) }
}

/// Reads a pattern as another program than `sed` does. A text is one line to it, whatever is in it. @param pattern: it. @param syntax: how it is written. @param dialect: how that program reads it. @param ignore_case: whether it takes no notice of case. @param chars: what a character is.
pub(crate) fn parse_as(pattern: &str, syntax: Syntax, dialect: Dialect, ignore_case: bool, chars: Chars) -> Result<Parsed, String> {
    parse_space(pattern, syntax, ignore_case, Space { multiline: false, is_wide: true, dialect }, chars)
}

/// Reads a pattern of `awk`, whose reader is not the C library's since gawk 5.4 and has words of its own for what is wrong. @param pattern: it, its escapes read. @param ignore_case: whether it takes no notice of case. @param chars: what a character is.
pub(crate) fn parse_awk(pattern: &str, ignore_case: bool, chars: Chars) -> Result<Parsed, &'static str> {
    parse_as(pattern, Syntax::Extended, Dialect::Awk, ignore_case, chars).map_err(|error| match &*error {
        UNMATCHED_GROUP => "unbalanced (",
        UNMATCHED_LIST | WRONG => "unbalanced [",
        UNMATCHED_BRACE => "unbalanced {",
        BACKWARDS => "invalid range endpoint",
        NO_CLASS => "invalid character class name",
        NO_ELEMENT => "invalid collating element",
        NOTHING => "? * + or {interval} not preceded by valid subpattern",
        WRONG_BRACE => "invalid contents of {}",
        "Trailing backslash" => "invalid trailing backslash",
        _ => "bad pattern",
    })
}

/// Reads a basic pattern as `tac` compiles it: `^` and `$` anchor at every line, `.` does not match a line end, and `[^…]` does. @param pattern: it. @param chars: what a character is.
pub(crate) fn parse_tac(pattern: &str, chars: Chars) -> Result<Parsed, String> {
    parse_space(pattern, Syntax::Basic, false, Space { multiline: true, is_wide: true, dialect: Dialect::Loose }, chars)
}

/// A pattern as Emacs has it, which `tac` and `find` read, written as a basic one. `+` and `?` are operators there and `\+` and `\?` are not, and neither counts in braces nor classes by name are known.
/// @param pattern: it.
pub(crate) fn from_emacs(pattern: &str) -> Result<String, String> {
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut rest = pattern.chars().peekable();
    let mut is_start = true;
    while let Some(c) = rest.next() {
        match c {
            '\\' => match rest.next() {
                Some(c @ ('+' | '?' | '{' | '}')) => {
                    out.push(c);
                    is_start = false;
                }
                Some(c) => {
                    out.extend(['\\', c]);
                    is_start = matches!(c, '(' | '|') || is_start && matches!(c, '<' | '>' | 'b' | 'B' | '`' | '\'');
                }
                None => out.push('\\'),
            },
            '+' | '?' if !is_start => out.extend(['\\', c]),
            '[' => {
                let negated = rest.next_if_eq(&'^').is_some();
                if rest.peek().is_none() {
                    return Err("Invalid regular expression".to_owned());
                }
                out.push_str(if negated { "[^" } else { "[" });
                copy_list(&mut rest, &mut out);
                is_start = false;
            }
            c => {
                out.push(c);
                is_start &= matches!(c, '^' | '$');
            }
        }
    }
    Ok(out)
}

/// Copies what a bracket expression holds, up to its end. A `[` before a colon begins no name of a class there, so it goes to the end. @param rest: the pattern behind the `[`. @param out: gets it.
fn copy_list(rest: &mut std::iter::Peekable<std::str::Chars<'_>>, out: &mut String) {
    let (mut is_first, mut holds_bracket) = (true, false);
    while let Some(c) = rest.next() {
        match c {
            ']' if !is_first => {
                out.push_str(if holds_bracket { "[]" } else { "]" });
                return;
            }
            '[' if rest.peek() == Some(&':') => holds_bracket = true,
            c => out.push(c),
        }
        is_first = false;
    }
}

/// Reads a pattern for a text that may hold several lines. @param pattern: it. @param syntax: how it is written. @param ignore_case: whether it takes no notice of case. @param space: what line ends mean to it, and who reads it. @param chars: what a character is.
fn parse_space(pattern: &str, syntax: Syntax, ignore_case: bool, space: Space, chars: Chars) -> Result<Parsed, String> {
    let mut p = Parser::new(pattern, syntax, ignore_case, Some(space), chars);
    p.capture = true;
    let hir = p.whole()?;
    Ok(Parsed { hir, groups: p.groups, backrefs: p.backrefs, chars, is_confusing: p.is_confusing })
}

/// Who has the C library read a pattern: what cannot be read is an error to one program and stands for itself to another.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Dialect {
    /// `sed`, whose readings are the strictest.
    Sed,
    /// `regcomp`, which bash asks for `=~`.
    Posix,
    /// `egrep` as `find` knows it.
    Egrep,
    /// `awk`, whose escapes are read before: an anchor can be repeated, a `?` behind a repetition has it take as little as it can, and a brace is a character where no digit follows.
    Awk,
    /// GNU's awk as `find` knows it, with the escapes in its lists.
    GnuAwk,
    /// POSIX's awk, which has none of GNU's operators.
    PosixAwk,
    /// The first awk, which has no intervals and no back-references either.
    OldAwk,
    /// Basic patterns of `expr`, `nl`, `tac` and Emacs, where a range may hold nothing.
    Loose,
    /// `grep` as `find` knows it.
    Grep,
    /// Basic patterns with no `\\+`, `\\?` and `\\|`.
    Minimal,
}

/// What a repetition with nothing to repeat is.
enum Idle {
    Wrong,
    Skipped,
    Itself,
}

impl Dialect {
    /// What a repetition or a brace with nothing before it is.
    const fn idle(self) -> Idle {
        match self {
            Self::Sed | Self::Posix | Self::PosixAwk | Self::Awk => Idle::Wrong,
            Self::Egrep => Idle::Skipped,
            Self::GnuAwk | Self::OldAwk | Self::Loose | Self::Grep | Self::Minimal => Idle::Itself,
        }
    }

    /// Whether a brace that starts no interval is an error.
    const fn is_strict(self) -> bool {
        matches!(self, Self::Sed | Self::Posix | Self::Loose | Self::Grep | Self::Minimal)
    }

    /// Whether `\\w`, `\\<` and their like are more than letters.
    const fn has_gnu_operators(self) -> bool {
        !matches!(self, Self::PosixAwk | Self::OldAwk)
    }

    /// Whether the end of a line parts two patterns, as `|` does.
    const fn parts_at_lines(self) -> bool {
        matches!(self, Self::Grep | Self::Egrep)
    }

    /// Whether a backslash is an escape in a list.
    const fn has_escapes_in_lists(self) -> bool {
        matches!(self, Self::GnuAwk | Self::PosixAwk | Self::OldAwk)
    }
}

/// How matches in a text of several lines differ from `grep`'s (see [`parse_sed`]).
#[derive(Clone, Copy)]
struct Space {
    /// The `M` flag.
    multiline: bool,
    /// Whether a negated class matches a line end.
    is_wide: bool,
    dialect: Dialect,
}

/// What an atom is, for the repetition operators after it.
enum Atom {
    /// A character, class or group.
    Plain,
    /// A zero-width assertion.
    Anchor(Look),
    /// An operator with nothing to repeat, ignored.
    Nothing,
}

/// Whether `look` is one of the word assertions (`\< \> \b \B`).
/// @param look: it.
fn is_word_look(look: Look) -> bool {
    matches!(look, Look::WordStartUnicode | Look::WordEndUnicode | Look::WordUnicode | Look::WordUnicodeNegate)
        || matches!(look, Look::WordStartAscii | Look::WordEndAscii | Look::WordAscii | Look::WordAsciiNegate)
}

/// A literal string, for `grep -F`. @param text: it. @param ignore_case: whether it takes no notice of case. @param chars: what a character is.
pub(crate) fn literal(text: &str, ignore_case: bool, chars: Chars) -> Hir {
    if !ignore_case {
        return Hir::literal(rawbytes::encode(text).into_owned());
    }
    Hir::concat(characters(text, chars).into_iter().map(|c| char_hir(c, true, chars)).collect())
}

/// The characters of a pattern; where every byte is one, those past ASCII are stand-ins. @param pattern: it. @param chars: what a character is.
pub(crate) fn characters(pattern: &str, chars: Chars) -> Vec<char> {
    if chars.are_bytes() { chars.text(&rawbytes::encode(pattern)).chars().collect() } else { pattern.chars().collect() }
}

/// What stands for a word's edge on both sides, for `grep -w`. @param chars: what a character is.
pub(crate) fn whole_word(chars: Chars) -> (Look, Look) {
    if chars.are_bytes() {
        (Look::WordStartHalfAscii, Look::WordEndHalfAscii)
    } else {
        (Look::WordStartHalfUnicode, Look::WordEndHalfUnicode)
    }
}

struct Parser {
    chars: Vec<char>,
    /// What a character is.
    kind: Chars,
    at: usize,
    syntax: Syntax,
    ignore_case: bool,
    /// Open groups.
    depth: usize,
    /// GNU's warnings so far.
    warnings: Vec<String>,
    /// Set for all but `grep`.
    space: Option<Space>,
    /// Groups opened so far.
    groups: u32,
    /// Whether groups capture (always for `sed`; for `grep` only when a
    /// back-reference needs them).
    capture: bool,
    /// Groups closed so far, by number (bit N for group N, up to 63): a
    /// back-reference may name only these.
    closed: u64,
    /// Whether a back-reference was read.
    backrefs: bool,
    /// Whether a list was that looks like a class.
    is_confusing: bool,
}

impl Parser {
    /// @param pattern: it. @param syntax: how it is written. @param ignore_case: whether it takes no notice of case. @param space: set for all but `grep`. @param kind: what a character is.
    fn new(pattern: &str, syntax: Syntax, ignore_case: bool, space: Option<Space>, kind: Chars) -> Parser {
        Parser {
            chars: characters(pattern, kind),
            kind,
            at: 0,
            syntax,
            ignore_case,
            depth: 0,
            warnings: Vec::new(),
            space,
            groups: 0,
            capture: false,
            closed: 0,
            backrefs: false,
            is_confusing: false,
        }
    }

    /// The whole pattern.
    fn whole(&mut self) -> Result<Hir, String> {
        let hir = self.alternation()?;
        if self.at < self.chars.len() {
            // Only an unmatched close can stop the top level early.
            return Err("Unmatched ) or \\)".into());
        }
        Ok(hir)
    }

    /// Whether the pattern space is matched as one string (`sed` without
    /// the `M` flag) rather than line by line.
    fn whole_space(&self) -> bool {
        self.space.is_some_and(|space| !space.multiline)
    }

    /// Who reads the pattern; nobody for `grep`, which has a reader of its own.
    fn dialect(&self) -> Option<Dialect> {
        self.space.map(|space| space.dialect)
    }

    /// Whether `awk` reads it.
    fn is_awk(&self) -> bool {
        self.dialect() == Some(Dialect::Awk)
    }

    /// At a digit.
    fn at_digit(&self) -> bool {
        self.peek().is_some_and(|c| c.is_ascii_digit())
    }

    /// Whether what cannot be read as an interval is an error.
    fn is_strict(&self) -> bool {
        self.dialect().is_some_and(Dialect::is_strict)
    }

    /// Whether there are intervals at all, and back-references.
    fn has_intervals(&self) -> bool {
        self.dialect() != Some(Dialect::OldAwk)
    }

    /// Whether `\\+`, `\\?` and `\\|` are operators in a basic pattern.
    fn has_options(&self) -> bool {
        self.dialect() != Some(Dialect::Minimal)
    }

    /// The anchor `^` stands for.
    fn start_look(&self) -> Look {
        if self.whole_space() { Look::Start } else { Look::StartLF }
    }

    /// The anchor `$` stands for.
    fn end_look(&self) -> Look {
        if self.whole_space() { Look::End } else { Look::EndLF }
    }

    /// A repetition operator with nothing to repeat: `grep` warns and ignores it, glibc (for `sed`) rejects it. @param name: the operator.
    fn nothing_to_repeat(&mut self, name: &str) -> Result<(), String> {
        if self.space.is_some() {
            return Err(NOTHING.into());
        }
        self.warnings.push(format!("{name} at start of expression"));
        Ok(())
    }

    /// A class as a matcher: folded first when ignoring case, then negated. It never matches a line end in `grep` (lines hold none), nor when negated under `sed`'s `M` flag.
    /// @param set: its characters. @param negated: whether it is all others.
    fn class(&self, set: ClassUnicode, negated: bool) -> Hir {
        let strip_newline = match self.space {
            None => true,
            Some(m) => negated && !m.is_wide,
        };
        class_hir(set, negated, self.ignore_case, strip_newline, self.kind)
    }

    /// One character as written. @param c: it.
    fn char(&self, c: char) -> Hir {
        char_hir(c, self.ignore_case, self.kind)
    }

    /// What `.` stands for.
    fn any(&self) -> Hir {
        if self.kind == Chars::Strict {
            return class_hir(ClassUnicode::empty(), true, false, !self.whole_space(), self.kind);
        }
        Hir::dot(match (self.whole_space(), self.kind) {
            (true, Chars::Bytes) => Dot::AnyByte,
            (false, Chars::Bytes) => Dot::AnyByteExceptLF,
            (true, _) => Dot::AnyChar,
            (false, _) => Dot::AnyCharExceptLF,
        })
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn peek2(&self) -> Option<char> {
        self.chars.get(self.at + 1).copied()
    }

    fn basic(&self) -> bool {
        self.syntax == Syntax::Basic
    }

    /// At an alternation bar: `\|` in BRE, `|` in ERE.
    fn at_bar(&self) -> bool {
        self.at_line()
            || match self.syntax {
                Syntax::Basic => self.has_options() && self.peek() == Some('\\') && self.peek2() == Some('|'),
                Syntax::Extended => self.peek() == Some('|'),
            }
    }

    /// At the end of a line that parts two patterns.
    fn at_line(&self) -> bool {
        self.peek() == Some('\n') && self.dialect().is_some_and(Dialect::parts_at_lines)
    }

    /// At a group close: `\)` in BRE, `)` in ERE (inside a group).
    fn at_close(&self) -> bool {
        match self.syntax {
            Syntax::Basic => self.peek() == Some('\\') && self.peek2() == Some(')'),
            Syntax::Extended => self.peek() == Some(')') && self.depth > 0,
        }
    }

    /// One branch after another. A back-reference names no group of another branch.
    fn alternation(&mut self) -> Result<Hir, String> {
        let before = self.closed;
        let mut closed = 0;
        let mut branches = vec![self.concat()?];
        while self.at_bar() {
            self.at += if self.basic() && !self.at_line() { 2 } else { 1 };
            closed |= std::mem::replace(&mut self.closed, before);
            branches.push(self.concat()?);
        }
        self.closed |= closed;
        Ok(Hir::alternation(branches))
    }

    /// One thing after another. The C library has nothing repeat an anchor, wherever it stands.
    fn concat(&mut self) -> Result<Hir, String> {
        let mut items: Vec<Hir> = Vec::new();
        // At the start of the branch (where BRE's `^` is an anchor).
        let mut first = true;
        // Nothing but anchors so far in the branch: a repetition operator
        // here has nothing to repeat (GNU's `laststart`).
        let mut only_anchors = true;
        let mut is_behind_anchor = false;
        loop {
            if self.at >= self.chars.len() || self.at_bar() || self.at_close() {
                break;
            }
            if self.syntax == Syntax::Extended && self.peek() == Some(')') {
                if self.dialect() == Some(Dialect::Sed) {
                    return Err("Unmatched ) or \\)".into());
                }
                // A `)` with no open group is an ordinary character in ERE.
                self.at += 1;
                let close = self.char(')');
                items.push(self.repeats(close, false, false)?);
                (first, only_anchors, is_behind_anchor) = (false, false, false);
                continue;
            }
            let has_nothing = if self.is_awk() { first } else { only_anchors || is_behind_anchor };
            let (atom, mut kind) = self.atom(first, has_nothing)?;
            first = false;
            if self.is_awk() {
                kind = Atom::Plain;
            }
            is_behind_anchor = self.space.is_some() && matches!(kind, Atom::Anchor(_));
            let atom = match kind {
                Atom::Anchor(_) if is_behind_anchor => atom,
                // An ignored operator: any that follow repeat nothing too.
                Atom::Nothing => self.repeats(atom, false, false)?,
                // BRE reads a `*` here as itself, on the next turn.
                Atom::Anchor(_) if self.basic() && only_anchors => atom,
                // ERE: makes `^` and `$` optional, is ignored after a word
                // assertion, and is warned of when nothing else came before.
                Atom::Anchor(look) => self.repeats(atom, only_anchors && !self.basic(), is_word_look(look))?,
                Atom::Plain => {
                    only_anchors = false;
                    self.repeats(atom, false, false)?
                }
            };
            items.push(atom);
        }
        Ok(Hir::concat(items))
    }

    /// One atom.
    /// @param first: whether it starts a branch, where BRE's `^` is an anchor; @param only_anchors: whether nothing but anchors came before it in the branch, where a repetition operator repeats nothing.
    fn atom(&mut self, first: bool, only_anchors: bool) -> Result<(Hir, Atom), String> {
        let c = self.peek().unwrap_or_default();
        self.at += 1;
        let plain = |hir| Ok((hir, Atom::Plain));
        match c {
            '.' => plain(self.any()),
            '[' => plain(self.bracket()?),
            '^' if !self.basic() || first => Ok((Hir::look(self.start_look()), Atom::Anchor(self.start_look()))),
            '$' if !self.basic() || self.at_branch_end() => Ok((Hir::look(self.end_look()), Atom::Anchor(self.end_look()))),
            '{' if self.is_awk() && !self.at_digit() => plain(self.char('{')),
            '*' | '+' | '?' | '{' if !self.basic() && only_anchors && self.space.is_some() => self.idle(c),
            // GNU ERE ignores a repetition with nothing to repeat, and warns.
            '*' | '+' | '?' if !self.basic() && only_anchors => {
                self.nothing_to_repeat(&c.to_string())?;
                Ok((Hir::empty(), Atom::Nothing))
            }
            // BRE reads such a `*` as itself.
            '*' if only_anchors => plain(self.char('*')),
            '(' if !self.basic() => plain(self.group()?),
            '{' if !self.basic() && only_anchors => {
                let save = self.at;
                if self.interval()?.is_some() {
                    self.nothing_to_repeat("{...}")?;
                    return Ok((Hir::empty(), Atom::Nothing));
                }
                self.at = save;
                plain(self.char('{'))
            }
            '\\' => self.escape(only_anchors),
            c => plain(self.char(c)),
        }
    }

    /// A repetition or brace of an extended pattern with nothing before it. @param c: its character, which has been read.
    fn idle(&mut self, c: char) -> Result<(Hir, Atom), String> {
        match self.dialect().map_or(Idle::Itself, Dialect::idle) {
            Idle::Wrong => Err(NOTHING.into()),
            Idle::Itself => Ok((self.char(c), Atom::Plain)),
            Idle::Skipped => {
                while matches!(self.peek(), Some('*' | '+' | '?' | '{')) {
                    self.at += 1;
                }
                if self.at_bar() || self.at >= self.chars.len() { Ok((Hir::empty(), Atom::Plain)) } else { self.atom(false, false) }
            }
        }
    }

    /// Whether the position is the end of a branch (where BRE's `$` is an
    /// anchor).
    fn at_branch_end(&self) -> bool {
        self.at >= self.chars.len() || self.at_bar() || self.at_close()
    }

    /// Reads a group, after its opening.
    fn group(&mut self) -> Result<Hir, String> {
        self.depth += 1;
        if self.depth > DEEPEST {
            return Err("Regular expression too big".into());
        }
        self.groups += 1;
        let index = self.groups;
        let inner = stack::with_room(|| self.alternation())?;
        if !self.at_close() {
            return Err(UNMATCHED_GROUP.into());
        }
        self.at += if self.basic() { 2 } else { 1 };
        self.depth -= 1;
        if index < 64 {
            self.closed |= 1 << index;
        }
        if !self.capture {
            return Ok(inner);
        }
        Ok(Hir::capture(Capture { index, name: None, sub: Box::new(inner) }))
    }

    /// An escape, after its backslash.
    /// @param only_anchors: as for [`Self::atom`].
    fn escape(&mut self, only_anchors: bool) -> Result<(Hir, Atom), String> {
        let Some(c) = self.peek() else {
            return Err("Trailing backslash".into());
        };
        self.at += 1;
        let basic = self.basic();
        let has_gnu_operators = self.dialect().is_none_or(Dialect::has_gnu_operators);
        let look = match c {
            _ if !has_gnu_operators => None,
            '<' if self.kind.are_bytes() => Some(Look::WordStartAscii),
            '>' if self.kind.are_bytes() => Some(Look::WordEndAscii),
            'b' if self.kind.are_bytes() => Some(Look::WordAscii),
            'B' if self.kind.are_bytes() => Some(Look::WordAsciiNegate),
            '<' => Some(Look::WordStartUnicode),
            '>' => Some(Look::WordEndUnicode),
            'b' => Some(Look::WordUnicode),
            'B' => Some(Look::WordUnicodeNegate),
            '`' if self.space.is_some() => Some(Look::Start),
            '\'' if self.space.is_some() => Some(Look::End),
            '`' => Some(Look::StartLF),
            '\'' => Some(Look::EndLF),
            _ => None,
        };
        if let Some(look) = look {
            return Ok((Hir::look(look), Atom::Anchor(look)));
        }
        let hir = match c {
            '(' if basic => self.group()?,
            ')' if basic => return Err("Unmatched ) or \\)".into()),
            '{' if basic && !matches!(self.dialect(), None | Some(Dialect::Loose | Dialect::Grep | Dialect::Minimal)) => {
                return Err(NOTHING.into());
            }
            '}' if basic => self.char('}'),
            '+' | '?' if basic && !only_anchors && self.has_options() => return Err(NOTHING.into()),
            '1'..='9' if self.has_intervals() => {
                let n = u32::from(c) - u32::from('0');
                if !self.capture {
                    return Err(NEEDS_CAPTURES.into());
                }
                if self.closed & (1 << n) == 0 {
                    return Err("Invalid back reference".into());
                }
                self.backrefs = true;
                Hir::capture(Capture { index: n, name: Some(BACKREF.into()), sub: Box::new(Hir::empty()) })
            }
            'w' | 'W' | 's' | 'S' if !has_gnu_operators => self.char(c),
            'w' => self.class(word_class(), false),
            'W' => self.class(word_class(), true),
            's' => self.class(named_class("space").expect("space"), false),
            'S' => self.class(named_class("space").expect("space"), true),
            c => self.char(c),
        };
        Ok((hir, Atom::Plain))
    }

    /// Repetition operators after an atom. With `warn`, the first is warned of as having nothing to repeat; with `ignore`, they change nothing. @param atom: what they repeat. @param warn: whether to warn of the first. @param ignore: whether they change nothing.
    fn repeats(&mut self, mut atom: Hir, warn: bool, ignore: bool) -> Result<Hir, String> {
        let mut warn = warn;
        loop {
            let (min, max, name) = match (self.syntax, self.peek(), self.peek2()) {
                (_, Some('*'), _) => {
                    self.at += 1;
                    (0, None, "*")
                }
                (Syntax::Extended, Some('+'), _) => {
                    self.at += 1;
                    (1, None, "+")
                }
                (Syntax::Extended, Some('?'), _) => {
                    self.at += 1;
                    (0, Some(1), "?")
                }
                (Syntax::Basic, Some('\\'), Some('+')) if self.has_options() => {
                    self.at += 2;
                    (1, None, "+")
                }
                (Syntax::Basic, Some('\\'), Some('?')) if self.has_options() => {
                    self.at += 2;
                    (0, Some(1), "?")
                }
                (Syntax::Basic, Some('\\'), Some('{')) => {
                    self.at += 2;
                    let (min, max) = self.interval()?.ok_or(WRONG_BRACE)?;
                    (min, max, "{...}")
                }
                (Syntax::Extended, Some('{'), next)
                    if self.has_intervals() && (!self.is_awk() || next.is_some_and(|c| c.is_ascii_digit())) =>
                {
                    let save = self.at;
                    self.at += 1;
                    match self.interval()? {
                        Some((min, max)) => (min, max, "{...}"),
                        None => {
                            // Not an interval: `{` is an ordinary character.
                            self.at = save;
                            return Ok(atom);
                        }
                    }
                }
                _ => return Ok(atom),
            };
            if warn {
                self.nothing_to_repeat(name)?;
                warn = false;
            }
            let is_short = self.is_awk() && self.peek() == Some('?');
            self.at += usize::from(is_short);
            if !ignore {
                atom = Hir::repetition(Repetition { min, max, greedy: !is_short, sub: Box::new(atom) });
            }
            let is_repeated = self.peek() == Some('*') || self.peek() == Some('\\') && self.peek2() == Some('{');
            if is_repeated && self.basic() && self.dialect() == Some(Dialect::Sed) {
                return Err(NOTHING.into());
            }
        }
    }

    /// The bounds of an interval after its opening brace, through its close; `None` (position unspecified) if the text is not an interval. The C library takes what else is no interval for itself where it may.
    fn interval(&mut self) -> Result<Option<(u32, Option<u32>)>, String> {
        if self.is_strict() {
            return self.strict_interval().map(Some);
        }
        if self.is_awk() {
            return self.awk_interval().map(Some);
        }
        let number = |p: &mut Parser| -> Option<u64> {
            let start = p.at;
            while p.peek().is_some_and(|c| c.is_ascii_digit()) {
                p.at += 1;
            }
            (p.at > start).then(|| p.chars[start..p.at].iter().collect::<String>().parse().unwrap_or(u64::MAX))
        };
        let min = number(self);
        let comma = self.peek() == Some(',');
        let max = if comma {
            self.at += 1;
            number(self)
        } else {
            Some(min.unwrap_or(u64::MAX))
        };
        let closed = match self.syntax {
            Syntax::Basic => self.peek() == Some('\\') && self.peek2() == Some('}'),
            Syntax::Extended => self.peek() == Some('}'),
        };
        if closed && min.is_none() && !comma {
            return Err(WRONG_BRACE.into());
        }
        // `{}` has neither bound nor comma: not an interval.
        if !closed || (min.is_none() && !comma) {
            return match self.syntax {
                Syntax::Basic if self.at >= self.chars.len() => Err(UNMATCHED_BRACE.into()),
                Syntax::Basic => Err(WRONG_BRACE.into()),
                Syntax::Extended => Ok(None),
            };
        }
        self.at += if self.basic() { 2 } else { 1 };
        let min = min.unwrap_or(0);
        // `{n}` gave max = n above; `{n,}` gave None.
        if let Some(max) = max
            && max < min
        {
            return Err(WRONG_BRACE.into());
        }
        if min > u64::from(DUP_MAX) || max.is_some_and(|m| m > u64::from(DUP_MAX)) {
            return Err("Regular expression too big".into());
        }
        Ok(Some((min as u32, max.map(|m| m as u32))))
    }

    /// The bounds of an interval of `awk`'s, after its opening brace and through its close. The first is there.
    fn awk_interval(&mut self) -> Result<(u32, Option<u32>), String> {
        // @param p: this reader.
        let number = |p: &mut Self| {
            let mut number = 0;
            while let Some(digit) = p.peek().and_then(|c| c.to_digit(10)) {
                number = (number * 10 + digit).min(DUP_MAX + 1);
                p.at += 1;
            }
            number
        };
        let min = number(self);
        let mut max = Some(min);
        if self.peek() == Some(',') {
            self.at += 1;
            max = self.at_digit().then(|| number(self));
            if max.is_none() && self.peek() != Some('}') {
                return Err(WRONG_BRACE.into());
            }
        }
        if self.peek().ok_or(UNMATCHED_BRACE)? != '}' || min > DUP_MAX || max.is_some_and(|max| max < min || max > DUP_MAX) {
            return Err(WRONG_BRACE.into());
        }
        self.at += 1;
        Ok((min, max))
    }

    /// The bounds of an interval as the C library reads them, after its opening brace and through its close: an error if they are none.
    fn strict_interval(&mut self) -> Result<(u32, Option<u32>), String> {
        // @param is_right: whether the interval is as it should be so far.
        let check = |is_right: bool| if is_right { Ok(()) } else { Err(WRONG_BRACE.to_owned()) };
        let (min, is_comma) = self.bound()?;
        check(min.is_some_and(|min| min.is_some() || is_comma))?;
        let min = min.flatten().unwrap_or(0);
        let mut max = Some(min);
        if is_comma {
            let (last, is_comma) = self.bound()?;
            check(last.is_some() && !is_comma)?;
            max = last.flatten();
        }
        check(max.is_none_or(|max| min <= max))?;
        if max.unwrap_or(min) > DUP_MAX {
            return Err("Regular expression too big".into());
        }
        Ok((min, max))
    }

    /// Reads one bound of an interval, and the `,` or closing brace behind it. More than the most there may be is too many, however many it is. @returns the number, if anything is there and if that is one, and whether a `,` ended it.
    fn bound(&mut self) -> Result<(Option<Option<u32>>, bool), String> {
        let mut number = Some(None);
        loop {
            let mut c = self.peek().ok_or(UNMATCHED_BRACE)?;
            self.at += 1;
            let escaped = self.peek().filter(|_| c == '\\');
            if let Some(escaped) = escaped {
                (c, self.at) = (escaped, self.at + 1);
            }
            if c == ',' || c == '}' && self.basic() == escaped.is_some() {
                return Ok((number, c == ','));
            }
            // @param digit: the next digit.
            let next = |digit: u32| number.map(|held| Some((held.unwrap_or(0) * 10 + digit).min(DUP_MAX + 1)));
            number = c.to_digit(10).filter(|_| escaped.is_none()).and_then(next);
        }
    }

    /// A bracket expression, after its `[`. One of which nothing else is there is wrong as a whole to the C library. To it a `-` that is neither first nor last can only stand between the ends of a range.
    fn bracket(&mut self) -> Result<Hir, String> {
        let negated = self.peek() == Some('^');
        if negated {
            self.at += 1;
        }
        let mut set = ClassUnicode::empty();
        let (mut first, mut is_behind_class) = (true, false);
        // GNU rejects `[:name:]` written without the outer brackets: plain
        // characters only, starting and ending with `:`, not all colons.
        let starts_colon = self.peek() == Some(':');
        let (mut ends_colon, mut not_colon, mut not_plain) = (false, false, false);
        loop {
            let Some(mut c) = self.peek() else {
                return Err(if first { WRONG } else { UNMATCHED_LIST }.into());
            };
            if c == ']' && !first {
                self.at += 1;
                break;
            }
            let is_plain = first || self.is_awk() && is_behind_class;
            if self.space.is_some() && c == '-' && !is_plain && self.peek2().is_some_and(|next| next != ']') {
                return Err(BACKWARDS.into());
            }
            (first, is_behind_class) = (false, false);
            ends_colon = c == ':';
            not_colon |= c != ':';
            not_plain |= c == '[' && matches!(self.peek2(), Some(':' | '=' | '.'))
                || self.chars.get(self.at + 1) == Some(&'-') && self.chars.get(self.at + 2).is_some_and(|&n| n != ']');
            // A class, equivalence class or collating symbol.
            if c == '[' && matches!(self.peek2(), Some(':' | '=' | '.')) {
                let kind = self.peek2().unwrap_or_default();
                let body_start = self.at + 2;
                let Some(len) = self.chars[body_start..].windows(2).position(|w| w[0] == kind && w[1] == ']') else {
                    return Err(match (self.is_awk(), kind) {
                        (true, ':') => NO_CLASS,
                        (true, _) => NO_ELEMENT,
                        _ => UNMATCHED_LIST,
                    }
                    .into());
                };
                let body: String = self.chars[body_start..body_start + len].iter().collect();
                self.at = body_start + len + 2;
                match kind {
                    ':' => {
                        let class = named_class(&body).ok_or(NO_CLASS)?;
                        set.union(&class);
                        is_behind_class = true;
                        continue;
                    }
                    _ => {
                        let mut chars = body.chars();
                        let (Some(single), None) = (chars.next(), chars.next()) else {
                            return Err(NO_ELEMENT.into());
                        };
                        if !self.range_follows() || kind == '=' && self.space.is_some() {
                            let mut one = ClassUnicode::new([ClassUnicodeRange::new(single, single)]);
                            if self.is_awk() && kind == '=' {
                                one.case_fold_simple();
                                is_behind_class = true;
                            }
                            set.union(&one);
                            continue;
                        }
                        self.range_from(single, &mut set)?;
                        continue;
                    }
                }
            }
            self.at += 1;
            if let Some(escaped) = self.escaped_in_list(c) {
                (c, self.at) = (escaped, self.at + 1);
            }
            if self.range_follows() {
                self.range_from(c, &mut set)?;
            } else {
                set.union(&ClassUnicode::new([ClassUnicodeRange::new(c, c)]));
            }
        }
        if starts_colon && ends_colon && not_colon && !not_plain {
            if self.space.is_none() {
                return Err(CONFUSING.into());
            }
            self.is_confusing = true;
        }
        Ok(self.class(set, negated))
    }

    /// The character of a list behind a backslash that is an escape there. @param c: the character that was read.
    fn escaped_in_list(&self, c: char) -> Option<char> {
        let has_escapes = c == '\\' && self.dialect().is_some_and(Dialect::has_escapes_in_lists);
        self.peek().filter(|_| has_escapes)
    }

    /// One end of a range as it is compared: where case does not count the C library looks at capitals, for patterns as for texts. @param c: the character.
    fn end_of_range(&self, c: char) -> char {
        let mut capitals = c.to_uppercase();
        match (capitals.next(), capitals.next()) {
            (Some(capital), None) if self.ignore_case && (self.space.is_some() || !self.kind.are_bytes()) => capital,
            _ => c,
        }
    }

    /// Whether a `-` starting a range follows (not `-]`).
    fn range_follows(&self) -> bool {
        self.peek() == Some('-') && self.peek2().is_some_and(|c| c != ']')
    }

    /// Reads the end of a range (after the `-`). A byte that is not UTF-8 stands at the end of a range for the character with its number, as in glibc.
    /// @param from: its start. @param set: gets its characters.
    fn range_from(&mut self, from: char, set: &mut ClassUnicode) -> Result<(), String> {
        self.at += 1;
        if self.space.is_some() && self.peek() == Some('[') && matches!(self.peek2(), Some(':' | '=')) {
            return Err(BACKWARDS.into());
        }
        let to = if self.peek() == Some('[') && self.peek2() == Some('.') {
            let body_start = self.at + 2;
            let len = self.chars[body_start..].windows(2).position(|w| w[0] == '.' && w[1] == ']').ok_or(UNMATCHED_LIST)?;
            if len != 1 {
                return Err(NO_ELEMENT.into());
            }
            self.at = body_start + len + 2;
            self.chars[body_start]
        } else {
            let to = self.peek().ok_or(UNMATCHED_LIST)?;
            self.at += 1;
            self.escaped_in_list(to).map_or(to, |escaped| {
                self.at += 1;
                escaped
            })
        };
        let (from, to) = (self.end_of_range(from), self.end_of_range(to));
        let (first, last) = (rawbytes::byte_for(from), rawbytes::byte_for(to));
        let is_mixed = first.is_some() && last.is_none() && !to.is_ascii() || last.is_some() && first.is_none() && !from.is_ascii();
        if is_mixed && !self.kind.are_bytes() {
            return Err(NO_ELEMENT.into());
        }
        if to < from {
            return if self.dialect() == Some(Dialect::Loose) { Ok(()) } else { Err(BACKWARDS.into()) };
        }
        let Some(last) = last.filter(|_| !self.kind.are_bytes()) else {
            set.union(&ClassUnicode::new([ClassUnicodeRange::new(from, to)]));
            return Ok(());
        };
        set.union(&ClassUnicode::new([ClassUnicodeRange::new(first.map_or(from, char::from), char::from(last))]));
        if self.kind.stand_in() {
            set.union(&ClassUnicode::new([ClassUnicodeRange::new(from.max(rawbytes::char_for(0x80)), to)]));
        }
        Ok(())
    }
}

/// One character. @param c: it. @param ignore_case: whether it is folded to both cases. @param chars: what a character is.
fn char_hir(c: char, ignore_case: bool, chars: Chars) -> Hir {
    if ignore_case && (c.is_ascii_alphabetic() || !c.is_ascii()) {
        let mut class = ClassUnicode::new([ClassUnicodeRange::new(c, c)]);
        class.case_fold_simple();
        if class.ranges().len() > 1 || class.ranges()[0].start() != class.ranges()[0].end() {
            return class_hir(class, false, false, false, chars);
        }
    }
    if let Some(byte) = rawbytes::byte_for(c)
        && !chars.stand_in()
    {
        return Hir::literal([byte]);
    }
    let mut buf = [0u8; 4];
    Hir::literal(c.encode_utf8(&mut buf).as_bytes())
}

/// A class as a matcher: folded first when ignoring case, then negated, then without the line end if `strip_newline`.
/// @param set: its characters. @param negated: whether it is all others. @param ignore_case: whether it is folded. @param strip_newline: whether it never matches a line end. @param chars: what a character is.
fn class_hir(mut set: ClassUnicode, negated: bool, ignore_case: bool, strip_newline: bool, chars: Chars) -> Hir {
    let stand_ins = ClassUnicodeRange::new(rawbytes::char_for(0x80), rawbytes::char_for(0xff));
    if ignore_case {
        set.case_fold_simple();
    }
    match chars {
        Chars::Utf8 | Chars::Strict => set.difference(&ClassUnicode::new([stand_ins])),
        Chars::Text => {}
        Chars::Bytes | Chars::TextOfBytes => set.intersect(&ClassUnicode::new([ClassUnicodeRange::new('\0', '\x7f'), stand_ins])),
    }
    if negated {
        set.negate();
        if chars == Chars::Strict {
            set.difference(&ClassUnicode::new([stand_ins]));
        }
    }
    if strip_newline {
        set.difference(&ClassUnicode::new([ClassUnicodeRange::new('\n', '\n')]));
    }
    if chars == Chars::Bytes {
        set.intersect(&ClassUnicode::new([ClassUnicodeRange::new('\0', '\x7f'), stand_ins]));
        // @param c: a character of the set. @returns the byte it is.
        let byte = |c: char| u8::try_from(c).unwrap_or_else(|_| rawbytes::byte_for(c).unwrap_or(u8::MAX));
        let bytes = ClassBytes::new(set.ranges().iter().map(|range| ClassBytesRange::new(byte(range.start()), byte(range.end()))));
        return if bytes.ranges().is_empty() { Hir::fail() } else { Hir::class(Class::Bytes(bytes)) };
    }
    if set.ranges().is_empty() {
        return Hir::fail();
    }
    Hir::class(Class::Unicode(set))
}

/// `\w`: GNU's word characters, `[_[:alnum:]]`.
fn word_class() -> ClassUnicode {
    let mut set = named_class("alnum").expect("alnum");
    set.union(&ClassUnicode::new([ClassUnicodeRange::new('_', '_')]));
    set
}

/// A POSIX class by name, as a UTF-8 locale defines it.
fn named_class(name: &str) -> Option<ClassUnicode> {
    static CLASSES: OnceLock<Vec<(&'static str, ClassUnicode)>> = OnceLock::new();
    let classes = CLASSES.get_or_init(|| {
        [
            ("alpha", r"\p{Alphabetic}"),
            ("digit", "[0-9]"),
            ("alnum", r"[\p{Alphabetic}0-9]"),
            ("upper", r"\p{Uppercase}"),
            ("lower", r"\p{Lowercase}"),
            ("space", r"\p{White_Space}"),
            ("blank", r"[\t\p{Zs}]"),
            ("punct", r"[\p{P}\p{S}]"),
            ("print", r"[^\p{C}]"),
            ("graph", r"[^\p{C}\p{Z}]"),
            ("cntrl", r"\p{Cc}"),
            ("xdigit", "[0-9A-Fa-f]"),
        ]
        .into_iter()
        .map(|(name, expr)| (name, unicode_class(expr)))
        .collect()
    });
    classes.iter().find(|(n, _)| *n == name).map(|(_, c)| c.clone())
}

/// The character class a regex-syntax expression stands for.
fn unicode_class(expr: &str) -> ClassUnicode {
    let hir = regex_syntax::parse(expr).expect("a valid class expression");
    match hir.into_kind() {
        HirKind::Class(Class::Unicode(class)) => class,
        other => panic!("{expr} is not a class: {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use regex_automata::meta::Regex;

    /// A pattern of `grep`'s.
    /// @param pattern: it; @param syntax: how it is written.
    fn re(pattern: &str, syntax: Syntax) -> Regex {
        Regex::builder().build_from_hir(&parse(pattern, syntax, false, Chars::Utf8, &mut Vec::new()).unwrap().hir).unwrap()
    }

    fn matches(pattern: &str, syntax: Syntax, line: &str) -> bool {
        re(pattern, syntax).is_match(line)
    }

    #[test]
    fn basic_syntax() {
        use Syntax::Basic;
        for (pattern, yes, no) in [
            ("a+b", "a+b", "ab"),
            ("a\\+b", "aab", "a+b"),
            ("a\\?b", "b", "c"),
            ("xa\\?b", "xb", "xaab"),
            ("a(b)", "a(b)", "ab"),
            ("a\\(b\\)c", "abc", "a(b)c"),
            ("a{2}", "a{2}", "aa"),
            ("a\\{2\\}", "aa", "a"),
            ("a\\{2,\\}", "aaa", "a"),
            ("a\\{,1\\}b", "b", "c"),
            ("x\\|y", "y", "z"),
            ("*a", "*a", "a"),
            ("\\(*a\\)", "*a", "a"),
            ("^*a", "*a", "a"),
            ("a\\|*b", "*b", "b"),
            ("\\(^a\\)", "a", "ba"),
            ("a^b", "a^b", "ab"),
            ("a$b", "a$b", "ab"),
            ("^ab$", "ab", "xab"),
            ("a.c", "abc", "ac"),
            ("\\<ab", "x ab", "xab"),
            ("ab\\>", "ab x", "abx"),
            ("\\bab\\b", "ab", "cab"),
            ("a\\Bb", "ab", "a b"),
            ("\\w\\W\\w", "a-b", "abc"),
            ("a\\sb", "a b", "a-b"),
            ("\\.", ".", "a"),
            ("\\q", "q", "x"),
        ] {
            assert!(matches(pattern, Basic, yes), "{pattern} should match {yes:?}");
            assert!(!matches(pattern, Basic, no), "{pattern} should not match {no:?}");
        }
    }

    #[test]
    fn extended_syntax() {
        use Syntax::Extended;
        for (pattern, yes, no) in [
            ("a+b", "aab", "b"),
            ("a?b", "b", "c"),
            ("(ab|cd)e", "cde", "ace"),
            ("a\\(b\\)", "a(b)", "ab"),
            ("a{2}", "aa", "a{2}"),
            ("a{2,3}x", "aaax", "ax"),
            ("a{,2}x", "x", "y"),
            ("a{x", "a{x", "ax"),
            ("a{", "a{", "a"),
            ("a)b", "a)b", "ab"),
            ("^a|b$", "ab", "ba"),
            // A leading repetition repeats nothing.
            ("*a", "a", "b"),
            ("+a", "a", "b"),
            ("{1}a", "a", "b"),
            ("a|*b", "b", "c"),
        ] {
            assert!(matches(pattern, Extended, yes), "{pattern} should match {yes:?}");
            assert!(!matches(pattern, Extended, no), "{pattern} should not match {no:?}");
        }
    }

    #[test]
    fn brackets() {
        use Syntax::Basic;
        for (pattern, yes, no) in [
            ("[abc]", "b", "d"),
            ("[^abc]", "d", "a"),
            ("[]x]", "]", "y"),
            ("[^]x]", "y", "]"),
            ("[a-c]", "b", "d"),
            ("[a-]", "-", "b"),
            ("[\\]", "\\", "]"),
            ("[a&&b]", "&", "c"),
            ("[[:digit:]]", "5", "a"),
            ("[[:alpha:]]", "\u{e9}", "1"),
            ("[[:upper:][:digit:]]", "A", "a"),
            ("[[=a=]]", "a", "b"),
            ("[[.-.]a]", "-", "b"),
            ("[[.a.]-c]", "b", "d"),
        ] {
            assert!(matches(pattern, Basic, yes), "{pattern} should match {yes:?}");
            assert!(!matches(pattern, Basic, no), "{pattern} should not match {no:?}");
        }
    }

    /// No class, dot or negation ever matches a line end.
    #[test]
    fn nothing_matches_a_line_end() {
        for pattern in ["a[^b]*c", "a.*c", "a\\W*c", "a\\s*c", "a[[:space:]]*c", "a[^[:alpha:]]*c"] {
            assert!(!matches(pattern, Syntax::Basic, "a\nc"), "{pattern}");
        }
    }

    #[test]
    fn ignoring_case() {
        let r = Regex::builder()
            .build_from_hir(&parse("caf\u{e9}[x-z]", Syntax::Basic, true, Chars::Utf8, &mut Vec::new()).unwrap().hir)
            .unwrap();
        assert!(r.is_match("CAF\u{c9}Y"));
        let r = Regex::builder().build_from_hir(&parse("[^a]", Syntax::Basic, true, Chars::Utf8, &mut Vec::new()).unwrap().hir).unwrap();
        assert!(!r.is_match("A"));
        let r = Regex::builder().build_from_hir(&literal("a.B", true, Chars::Utf8)).unwrap();
        assert!(r.is_match("A.b") && !r.is_match("AxB"));
    }

    #[test]
    fn errors_are_gnu_messages() {
        for (pattern, syntax, want) in [
            ("a(", Syntax::Extended, "Unmatched ( or \\("),
            ("a\\(", Syntax::Basic, "Unmatched ( or \\("),
            ("a\\)", Syntax::Basic, "Unmatched ) or \\)"),
            ("[a", Syntax::Basic, "Unmatched [, [^, [:, [., or [="),
            ("[[:foo:]]", Syntax::Basic, "Invalid character class name"),
            ("[z-a]", Syntax::Basic, "Invalid range end"),
            ("a{2,1}", Syntax::Extended, "Invalid content of \\{\\}"),
            ("a\\{2,1\\}", Syntax::Basic, "Invalid content of \\{\\}"),
            ("a\\{2", Syntax::Basic, "Unmatched \\{"),
            ("a{99999}", Syntax::Extended, "Regular expression too big"),
            ("a\\", Syntax::Basic, "Trailing backslash"),
            ("\\1\\(a\\)", Syntax::Basic, "Invalid back reference"),
            ("\\(a\\1\\)", Syntax::Basic, "Invalid back reference"),
            ("(a)\\2", Syntax::Extended, "Invalid back reference"),
            ("[:alpha:]", Syntax::Basic, "character class syntax is [[:space:]], not [:space:]"),
            ("x[^:aa:]", Syntax::Extended, "character class syntax is [[:space:]], not [:space:]"),
        ] {
            assert_eq!(parse(pattern, syntax, false, Chars::Utf8, &mut Vec::new()).err().as_deref(), Some(want), "{pattern}");
        }
        // Colons that GNU accepts: a range or class inside, not ending in a
        // colon, or only colons.
        for pattern in ["[:a-z:]", "[:a:b]", "[::]", "[:]", "[:a:[:digit:]]", "[a:b:]"] {
            assert!(parse(pattern, Syntax::Basic, false, Chars::Utf8, &mut Vec::new()).is_ok(), "{pattern}");
        }
    }

    /// GNU ERE warns of each repetition with nothing but anchors before it.
    #[test]
    fn warnings_are_gnu_warnings() {
        for (pattern, syntax, want) in [
            ("*a|x*|+b", Syntax::Extended, &["* at start of expression", "+ at start of expression"][..]),
            ("(?a)^{2}b", Syntax::Extended, &["? at start of expression"]),
            ("^{2}a", Syntax::Extended, &["{...} at start of expression"]),
            ("\\<\\>*a", Syntax::Extended, &["* at start of expression"]),
            ("a\\>*", Syntax::Extended, &[]),
            ("()*a", Syntax::Extended, &[]),
            ("a{1", Syntax::Extended, &[]),
            ("*a", Syntax::Basic, &[]),
            ("\\<*a", Syntax::Basic, &[]),
        ] {
            let mut warnings = Vec::new();
            parse(pattern, syntax, false, Chars::Utf8, &mut warnings).unwrap();
            assert_eq!(warnings, want, "{pattern}");
        }
    }

    /// Groups capture only for a back-reference, which names a closed
    /// group; the warnings come once, from the reading that stands.
    #[test]
    fn back_references_mark_the_pattern() {
        let mut warnings = Vec::new();
        let p = parse("*(a)x\\1", Syntax::Extended, false, Chars::Utf8, &mut warnings).unwrap();
        assert!(p.backrefs);
        assert_eq!(warnings, ["* at start of expression"]);
        let p = parse("\\(a\\)x", Syntax::Basic, false, Chars::Utf8, &mut Vec::new()).unwrap();
        assert!(!p.backrefs);
        assert!(!matches!(p.hir.kind(), HirKind::Capture(_)), "no capture without a back-reference");
        let p = parse_sed("\\(a\\)\\1", Syntax::Basic, false, false, Chars::Utf8).unwrap();
        assert!(p.backrefs);
        let HirKind::Concat(items) = p.hir.kind() else { panic!("{:?}", p.hir) };
        let HirKind::Capture(cap) = items[1].kind() else { panic!("{:?}", items[1]) };
        assert_eq!(backref_of(cap), Some(1));
    }

    /// `sed` matches the whole pattern space: `.` and `[^...]` cross a line
    /// end and `^`/`$` anchor at its ends, unless `M` makes them line-wise;
    /// groups capture in the order they open.
    #[test]
    fn sed_patterns_span_lines_unless_multiline() {
        // @param pattern: it; @param multiline: the `M` flag.
        let sed = |pattern: &str, multiline: bool| {
            let p = parse_sed(pattern, Syntax::Basic, false, multiline, Chars::Utf8).unwrap();
            (Regex::builder().build_from_hir(&p.hir).unwrap(), p.groups)
        };
        for (pattern, multiline, hay, want) in [
            ("e.t", false, "one\ntwo", true),
            ("e.t", true, "one\ntwo", false),
            ("e[^a]t", false, "one\ntwo", true),
            ("e[^a]t", true, "one\ntwo", false),
            ("^two", false, "one\ntwo", false),
            ("^two", true, "one\ntwo", true),
            ("one$", false, "one\ntwo", false),
            ("one$", true, "one\ntwo", true),
            ("\\`two", true, "one\ntwo", false),
        ] {
            assert_eq!(sed(pattern, multiline).0.is_match(hay), want, "{pattern} M={multiline}");
        }
        let (re, groups) = sed("\\(a\\(b\\)\\)\\(c\\)", false);
        assert_eq!(groups, 3);
        let mut caps = re.create_captures();
        re.captures("abc", &mut caps);
        let spans: Vec<_> = (1..=3).map(|i| caps.get_group(i).map(|s| s.range())).collect();
        assert_eq!(spans, [Some(0..2), Some(1..2), Some(2..3)]);
    }

    /// glibc, unlike `grep`'s dfa, rejects ERE repetitions with nothing to
    /// repeat and a `)` with no group.
    #[test]
    fn sed_rejects_what_grep_warns_of() {
        for pattern in ["*a", "a|+b", "^{2}a", "a)"] {
            assert!(parse_sed(pattern, Syntax::Extended, false, false, Chars::Utf8).is_err(), "{pattern}");
        }
    }

    /// What the C library says of a pattern that it cannot read, and which of them another program takes as they stand.
    #[test]
    fn odd_patterns_are_read_as_the_c_library_does() {
        // @param read: what came of a pattern.
        let said = |read: Result<Parsed, String>| read.err().unwrap_or_default();
        let content = "Invalid content of \\{\\}";
        for (pattern, of_sed, of_posix, of_awk) in [
            ("a{1", "Unmatched \\{", "Unmatched \\{", ""),
            ("a{1,x", "Unmatched \\{", "Unmatched \\{", ""),
            ("a{ 1}", content, content, ""),
            ("a{1,2,3}", content, content, ""),
            ("a{2,1}", content, content, content),
            ("a{,2}b{3,}c{4}", "", "", ""),
            ("a{32768}", "Regular expression too big", "Regular expression too big", "Regular expression too big"),
            ("a)", "Unmatched ) or \\)", "", ""),
            ("a|*b", "Invalid preceding regular expression", "Invalid preceding regular expression", ""),
            ("x$+", "Invalid preceding regular expression", "Invalid preceding regular expression", ""),
            ("^{", "Invalid preceding regular expression", "Invalid preceding regular expression", ""),
            ("[a-c-e]", BACKWARDS, BACKWARDS, BACKWARDS),
            ("[[:alnum:]-_]", BACKWARDS, BACKWARDS, BACKWARDS),
            ("[ -[:digit:]]", BACKWARDS, BACKWARDS, BACKWARDS),
            ("[-a-c][]-a][a-c-]", "", "", ""),
        ] {
            // @param dialect: who reads it.
            let read = |dialect| said(parse_as(pattern, Syntax::Extended, dialect, false, Chars::Utf8));
            assert_eq!(said(parse_sed(pattern, Syntax::Extended, false, false, Chars::Utf8)), of_sed, "{pattern}");
            assert_eq!([Dialect::Sed, Dialect::Posix, Dialect::Awk].map(read), [of_sed, of_posix, of_awk], "{pattern}");
        }
        for (pattern, error) in [("a\\{1", "Unmatched \\{"), ("a\\{x\\}", content), ("a\\{1,2\\}\\(^*\\)", ""), ("a\\b*", "")] {
            assert_eq!(said(parse_sed(pattern, Syntax::Basic, false, false, Chars::Utf8)), error, "{pattern}");
        }
    }
}
