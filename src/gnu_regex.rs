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
    Ok(Parsed { hir, groups: p.groups, backrefs: p.backrefs, chars })
}

/// Reads a `sed` pattern, as GNU sed compiles it: the pattern space may hold several lines, so `.` and negated classes match a newline and `^` and `$` anchor at the ends of the whole space, unless `multiline` (the `M` flag) makes them line-wise. Groups capture, numbered by their opening; the count of groups comes back with the pattern. An ERE repetition with nothing to repeat, or a `)` with no group, is an error, as in glibc.
/// @param pattern: it. @param syntax: how it is written. @param ignore_case: whether it takes no notice of case. @param multiline: the `M` flag. @param chars: what a character is.
pub(crate) fn parse_sed(pattern: &str, syntax: Syntax, ignore_case: bool, multiline: bool, chars: Chars) -> Result<Parsed, String> {
    parse_space(pattern, syntax, ignore_case, SedMode { multiline, is_wide: !multiline }, chars)
}

/// Reads a basic pattern as `tac` compiles it: `^` and `$` anchor at every line, `.` does not match a line end, and `[^…]` does. @param pattern: it. @param chars: what a character is.
pub(crate) fn parse_tac(pattern: &str, chars: Chars) -> Result<Parsed, String> {
    parse_space(pattern, Syntax::Basic, false, SedMode { multiline: true, is_wide: true }, chars)
}

/// Reads a pattern for a text that may hold several lines. @param pattern: it. @param syntax: how it is written. @param ignore_case: whether it takes no notice of case. @param mode: what line ends mean to it. @param chars: what a character is.
fn parse_space(pattern: &str, syntax: Syntax, ignore_case: bool, mode: SedMode, chars: Chars) -> Result<Parsed, String> {
    let mut p = Parser::new(pattern, syntax, ignore_case, Some(mode), chars);
    p.capture = true;
    let hir = p.whole()?;
    Ok(Parsed { hir, groups: p.groups, backrefs: p.backrefs, chars })
}

/// How `sed` matches differ from `grep`'s (see [`parse_sed`]).
#[derive(Clone, Copy)]
struct SedMode {
    /// The `M` flag.
    multiline: bool,
    /// Whether a negated class matches a line end.
    is_wide: bool,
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
    /// Set for `sed`.
    sed: Option<SedMode>,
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
}

impl Parser {
    /// @param pattern: it. @param syntax: how it is written. @param ignore_case: whether it takes no notice of case. @param sed: set for `sed`. @param kind: what a character is.
    fn new(pattern: &str, syntax: Syntax, ignore_case: bool, sed: Option<SedMode>, kind: Chars) -> Parser {
        Parser {
            chars: characters(pattern, kind),
            kind,
            at: 0,
            syntax,
            ignore_case,
            depth: 0,
            warnings: Vec::new(),
            sed,
            groups: 0,
            capture: false,
            closed: 0,
            backrefs: false,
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
        self.sed.is_some_and(|m| !m.multiline)
    }

    /// The anchor `^` stands for.
    fn start_look(&self) -> Look {
        if self.whole_space() { Look::Start } else { Look::StartLF }
    }

    /// The anchor `$` stands for.
    fn end_look(&self) -> Look {
        if self.whole_space() { Look::End } else { Look::EndLF }
    }

    /// A repetition operator with nothing to repeat: `grep` warns and
    /// ignores it, glibc (for `sed`) rejects it.
    fn nothing_to_repeat(&mut self, name: &str) -> Result<(), String> {
        if self.sed.is_some() {
            return Err("Invalid preceding regular expression".into());
        }
        self.warnings.push(format!("{name} at start of expression"));
        Ok(())
    }

    /// A class as a matcher: folded first when ignoring case, then negated. It never matches a line end in `grep` (lines hold none), nor when negated under `sed`'s `M` flag.
    /// @param set: its characters. @param negated: whether it is all others.
    fn class(&self, set: ClassUnicode, negated: bool) -> Hir {
        let strip_newline = match self.sed {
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
        match self.syntax {
            Syntax::Basic => self.peek() == Some('\\') && self.peek2() == Some('|'),
            Syntax::Extended => self.peek() == Some('|'),
        }
    }

    /// At a group close: `\)` in BRE, `)` in ERE (inside a group).
    fn at_close(&self) -> bool {
        match self.syntax {
            Syntax::Basic => self.peek() == Some('\\') && self.peek2() == Some(')'),
            Syntax::Extended => self.peek() == Some(')') && self.depth > 0,
        }
    }

    fn alternation(&mut self) -> Result<Hir, String> {
        let mut branches = vec![self.concat()?];
        while self.at_bar() {
            self.at += if self.basic() { 2 } else { 1 };
            branches.push(self.concat()?);
        }
        Ok(Hir::alternation(branches))
    }

    fn concat(&mut self) -> Result<Hir, String> {
        let mut items: Vec<Hir> = Vec::new();
        // At the start of the branch (where BRE's `^` is an anchor).
        let mut first = true;
        // Nothing but anchors so far in the branch: a repetition operator
        // here has nothing to repeat (GNU's `laststart`).
        let mut only_anchors = true;
        loop {
            if self.at >= self.chars.len() || self.at_bar() || self.at_close() {
                break;
            }
            if self.syntax == Syntax::Extended && self.peek() == Some(')') {
                if self.sed.is_some() {
                    return Err("Unmatched ) or \\)".into());
                }
                // A `)` with no open group is an ordinary character in ERE.
                self.at += 1;
                items.push(self.char(')'));
                (first, only_anchors) = (false, false);
                continue;
            }
            let (atom, kind) = self.atom(first, only_anchors)?;
            first = false;
            let atom = match kind {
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
            return Err("Unmatched ( or \\(".into());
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
        let look = match c {
            '<' if self.kind.are_bytes() => Some(Look::WordStartAscii),
            '>' if self.kind.are_bytes() => Some(Look::WordEndAscii),
            'b' if self.kind.are_bytes() => Some(Look::WordAscii),
            'B' if self.kind.are_bytes() => Some(Look::WordAsciiNegate),
            '<' => Some(Look::WordStartUnicode),
            '>' => Some(Look::WordEndUnicode),
            'b' => Some(Look::WordUnicode),
            'B' => Some(Look::WordUnicodeNegate),
            '`' if self.sed.is_some() => Some(Look::Start),
            '\'' if self.sed.is_some() => Some(Look::End),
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
            '{' if basic => return Err("Invalid preceding regular expression".into()),
            '}' if basic => self.char('}'),
            '+' | '?' if basic && only_anchors => self.char(c),
            '+' | '?' if basic => return Err("Invalid preceding regular expression".into()),
            '1'..='9' => {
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
            'w' => self.class(word_class(), false),
            'W' => self.class(word_class(), true),
            's' => self.class(named_class("space").expect("space"), false),
            'S' => self.class(named_class("space").expect("space"), true),
            c => self.char(c),
        };
        Ok((hir, Atom::Plain))
    }

    /// Repetition operators after an atom. With `warn`, the first is warned
    /// of as having nothing to repeat; with `ignore`, they change nothing.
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
                (Syntax::Basic, Some('\\'), Some('+')) => {
                    self.at += 2;
                    (1, None, "+")
                }
                (Syntax::Basic, Some('\\'), Some('?')) => {
                    self.at += 2;
                    (0, Some(1), "?")
                }
                (Syntax::Basic, Some('\\'), Some('{')) => {
                    self.at += 2;
                    let (min, max) = self.interval()?.ok_or_else(|| "Invalid content of \\{\\}".to_string())?;
                    (min, max, "{...}")
                }
                (Syntax::Extended, Some('{'), _) => {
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
            if !ignore {
                atom = Hir::repetition(Repetition { min, max, greedy: true, sub: Box::new(atom) });
            }
        }
    }

    /// The bounds of an interval after its opening brace, through its close;
    /// `None` (position unspecified) if the text is not an interval.
    fn interval(&mut self) -> Result<Option<(u32, Option<u32>)>, String> {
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
        // `{}` has neither bound nor comma: not an interval.
        if !closed || (min.is_none() && !comma) {
            return match self.syntax {
                Syntax::Basic if self.at >= self.chars.len() => Err("Unmatched \\{".into()),
                Syntax::Basic => Err("Invalid content of \\{\\}".into()),
                Syntax::Extended => Ok(None),
            };
        }
        self.at += if self.basic() { 2 } else { 1 };
        let min = min.unwrap_or(0);
        // `{n}` gave max = n above; `{n,}` gave None.
        if let Some(max) = max
            && max < min
        {
            return Err("Invalid content of \\{\\}".into());
        }
        if min > u64::from(DUP_MAX) || max.is_some_and(|m| m > u64::from(DUP_MAX)) {
            return Err("Regular expression too big".into());
        }
        Ok(Some((min as u32, max.map(|m| m as u32))))
    }

    /// A bracket expression, after its `[`. One of which nothing else is there gets the words of glibc's own reader, except in `grep`, which has its own for all.
    fn bracket(&mut self) -> Result<Hir, String> {
        const UNMATCHED: &str = "Unmatched [, [^, [:, [., or [=";
        let negated = self.peek() == Some('^');
        if negated {
            self.at += 1;
        }
        let mut set = ClassUnicode::empty();
        let mut first = true;
        // GNU rejects `[:name:]` written without the outer brackets: plain
        // characters only, starting and ending with `:`, not all colons.
        let starts_colon = self.peek() == Some(':');
        let (mut ends_colon, mut not_colon, mut not_plain) = (false, false, false);
        loop {
            let Some(c) = self.peek() else {
                return Err(if first && self.sed.is_some() { "Invalid regular expression" } else { UNMATCHED }.into());
            };
            if c == ']' && !first {
                self.at += 1;
                break;
            }
            first = false;
            ends_colon = c == ':';
            not_colon |= c != ':';
            not_plain |= c == '[' && matches!(self.peek2(), Some(':' | '=' | '.'))
                || self.chars.get(self.at + 1) == Some(&'-') && self.chars.get(self.at + 2).is_some_and(|&n| n != ']');
            // A class, equivalence class or collating symbol.
            if c == '[' && matches!(self.peek2(), Some(':' | '=' | '.')) {
                let kind = self.peek2().unwrap_or_default();
                let body_start = self.at + 2;
                let Some(len) = self.chars[body_start..].windows(2).position(|w| w[0] == kind && w[1] == ']') else {
                    return Err(UNMATCHED.into());
                };
                let body: String = self.chars[body_start..body_start + len].iter().collect();
                self.at = body_start + len + 2;
                match kind {
                    ':' => {
                        let class = named_class(&body).ok_or("Invalid character class name")?;
                        set.union(&class);
                        continue;
                    }
                    _ => {
                        let mut chars = body.chars();
                        let (Some(single), None) = (chars.next(), chars.next()) else {
                            return Err("Invalid collation character".into());
                        };
                        if !self.range_follows() {
                            set.union(&ClassUnicode::new([ClassUnicodeRange::new(single, single)]));
                            continue;
                        }
                        self.range_from(single, &mut set)?;
                        continue;
                    }
                }
            }
            self.at += 1;
            if self.range_follows() {
                self.range_from(c, &mut set)?;
            } else {
                set.union(&ClassUnicode::new([ClassUnicodeRange::new(c, c)]));
            }
        }
        if starts_colon && ends_colon && not_colon && !not_plain {
            return Err("character class syntax is [[:space:]], not [:space:]".into());
        }
        Ok(self.class(set, negated))
    }

    /// Whether a `-` starting a range follows (not `-]`).
    fn range_follows(&self) -> bool {
        self.peek() == Some('-') && self.peek2().is_some_and(|c| c != ']')
    }

    /// Reads the end of a range (after the `-`). A byte that is not UTF-8 stands at the end of a range for the character with its number, as in glibc.
    /// @param from: its start. @param set: gets its characters.
    fn range_from(&mut self, from: char, set: &mut ClassUnicode) -> Result<(), String> {
        self.at += 1;
        let to = if self.peek() == Some('[') && self.peek2() == Some('.') {
            let body_start = self.at + 2;
            let len =
                self.chars[body_start..].windows(2).position(|w| w[0] == '.' && w[1] == ']').ok_or("Unmatched [, [^, [:, [., or [=")?;
            if len != 1 {
                return Err("Invalid collation character".into());
            }
            self.at = body_start + len + 2;
            self.chars[body_start]
        } else {
            let to = self.peek().ok_or("Unmatched [, [^, [:, [., or [=")?;
            self.at += 1;
            to
        };
        let (first, last) = (rawbytes::byte_for(from), rawbytes::byte_for(to));
        let is_mixed = first.is_some() && last.is_none() && !to.is_ascii() || last.is_some() && first.is_none() && !from.is_ascii();
        if is_mixed && !self.kind.are_bytes() {
            return Err("Invalid collation character".into());
        }
        if to < from {
            return Err("Invalid range end".into());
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
        Chars::Utf8 => set.difference(&ClassUnicode::new([stand_ins])),
        Chars::Text => {}
        Chars::Bytes | Chars::TextOfBytes => set.intersect(&ClassUnicode::new([ClassUnicodeRange::new('\0', '\x7f'), stand_ins])),
    }
    if negated {
        set.negate();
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
}
