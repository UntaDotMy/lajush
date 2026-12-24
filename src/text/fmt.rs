//! In-process `fmt`.

use std::io::{self, Read, Write};

use crate::builtin_io::{Failure, gnu_quote, os_error_text, quote, read_some};
use crate::count::{Wrong, decimal};
use crate::getopt::{Item, Spec, scan};
use crate::text::{Stop, open, status_of};
use crate::tool::{Io, tool};

tool!(Fmt, "fmt", "fill the lines of paragraphs", run);

const SPEC: Spec = Spec {
    flags: "cstu0123456789",
    valued: "w:p:g",
    long: &[
        ("crown-margin", false),
        ("prefix", true),
        ("split-only", false),
        ("tagged-paragraph", false),
        ("uniform-spacing", false),
        ("width", true),
        ("goal", true),
        ("help", false),
        ("version", false),
    ],
    optional: &[],
};

/// How many bytes and how many words of a paragraph are held at once; a longer one is written in parts.
const MOST: (usize, usize) = (5000, 1000);

/// How far a tab goes.
const TAB: i64 = 8;

/// The indentation of the second line that a tagged paragraph of one line is given.
const TAGGED: i64 = 3;

/// The cost of a line, and what makes breaking it better or worse, as squares of ten times the columns that it is worth.
mod cost {
    /// @param n: ten times the columns.
    const fn square(n: i64) -> i64 {
        n * n
    }

    pub(super) const LINE: i64 = square(70);
    pub(super) const SENTENCE_END: i64 = square(50);
    pub(super) const PERIOD: i64 = square(600);
    pub(super) const BRACKET: i64 = square(40);
    pub(super) const PUNCTUATION: i64 = square(40);
    pub(super) const LATER: i64 = square(3);

    /// Of a line so many columns off the goal. @param columns: they.
    pub(super) const fn short(columns: i64) -> i64 {
        square(columns * 10)
    }

    /// Of a line so many columns off its neighbour. @param columns: they.
    pub(super) const fn ragged(columns: i64) -> i64 {
        short(columns) / 2
    }

    /// Of a break behind the first word of a sentence. @param length: the word's.
    pub(super) const fn widow(length: i64) -> i64 {
        square(200) / (length + 2)
    }

    /// Of a break before the last word of a sentence. @param length: the word's.
    pub(super) const fn orphan(length: i64) -> i64 {
        square(150) / (length + 2)
    }
}

/// How the second line's indentation is found, and so where a paragraph ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Plain,
    Crown,
    Tagged,
    Split,
}

/// What was asked for.
struct Options {
    kind: Kind,
    is_uniform: bool,
    width: i64,
    goal: i64,
    /// What stands before the text of each line, without the blanks around it.
    prefix: Vec<u8>,
    /// How many blanks stood before it, and how long it is with those behind it.
    lead: i64,
    full: i64,
}

/// Runs `fmt`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let mut o = Options { kind: Kind::Plain, is_uniform: false, width: 75, goal: 0, prefix: Vec::new(), lead: 0, full: 0 };
    let (mut is_crown, mut is_tagged, mut is_split) = (false, false, false);
    let (mut width, mut goal, mut names) = (None, None, Vec::new());
    let mut args = args;
    if let Some((first, rest)) = args.split_first()
        && let Some(digits) = first.strip_prefix('-').filter(|digits| digits.starts_with(|c: char| c.is_ascii_digit()))
    {
        width = Some(digits.to_owned());
        args = rest;
    }
    for item in scan(args, &SPEC) {
        match item {
            Ok(Item::Short('c', _) | Item::Long("crown-margin", _)) => is_crown = true,
            Ok(Item::Short('s', _) | Item::Long("split-only", _)) => is_split = true,
            Ok(Item::Short('t', _) | Item::Long("tagged-paragraph", _)) => is_tagged = true,
            Ok(Item::Short('u', _) | Item::Long("uniform-spacing", _)) => o.is_uniform = true,
            Ok(Item::Short('w', text) | Item::Long("width", text)) => width = text,
            Ok(Item::Short('g', text) | Item::Long("goal", text)) => goal = text,
            Ok(Item::Short('p', text) | Item::Long("prefix", text)) => o.set_prefix(&text.unwrap_or_default()),
            Ok(Item::Short(digit, _)) => {
                let message =
                    format!("invalid option -- {digit}; -WIDTH is recognized only when it is the first\noption; use -w N instead");
                return io.misused("fmt", &message);
            }
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long(..)) => return io.say(&format!("fmt (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Ok(Item::Operand(name)) => names.push(name),
            Err(message) => return io.misused("fmt", &message),
        }
    }
    o.kind = match (is_split, is_crown, is_tagged) {
        (true, ..) => Kind::Split,
        (_, true, _) => Kind::Crown,
        (.., true) => Kind::Tagged,
        _ => Kind::Plain,
    };
    if let Err(message) = o.set_widths(width.as_deref(), goal.as_deref()) {
        io.complain("fmt", &message);
        return 1;
    }
    if names.is_empty() {
        names.push("-".to_owned());
    }
    let result = files(io, &o, &names);
    status_of(io, "fmt", result)
}

impl Options {
    /// @param text: the prefix as it was given.
    fn set_prefix(&mut self, text: &str) {
        let text = brush_core::rawbytes::encode(text);
        let bare = &text[text.iter().take_while(|byte| **byte == b' ').count()..];
        self.lead = columns(text.len() - bare.len());
        self.full = columns(bare.len());
        let end = bare.iter().rposition(|byte| *byte != b' ').map_or(0, |at| at + 1);
        self.prefix = bare[..end].to_vec();
    }

    /// @param width: how wide a line may be, as it was given. @param goal: how wide it should be. @returns what is wrong with them.
    fn set_widths(&mut self, width: Option<&str>, goal: Option<&str>) -> Result<(), String> {
        /// A width. @param text: it. @param most: the largest that may be. @param why: is said of a larger one.
        fn within(text: &str, most: i64, why: &str) -> Result<i64, String> {
            // @param more: the reason, if there is one to name.
            let told = |more: &str| format!("invalid width: {}{more}", gnu_quote(text));
            match decimal(text, "") {
                Ok(count @ 0..) if count <= i128::from(most) => Ok(count as i64),
                Ok(0..) | Err(Wrong::Size) => Err(told(&format!(": {why}"))),
                _ => Err(told("")),
            }
        }
        if let Some(text) = width {
            self.width = within(text, MOST.0 as i64 / 2, "Numerical result out of range")?;
        }
        self.goal = self.width * 187 / 200;
        if let Some(text) = goal {
            self.goal = within(text, self.width, "Value too large for defined data type")?;
            if width.is_none() {
                self.width = self.goal + 10;
            }
        }
        Ok(())
    }
}

/// A length as a number of columns. @param length: it.
fn columns(length: usize) -> i64 {
    i64::try_from(length).unwrap_or(i64::MAX)
}

/// Fills the lines of each file. @param io: the command's streams. @param o: what was asked for. @param names: the files. @returns the status.
fn files(io: &mut Io, o: &Options, names: &[String]) -> Result<u8, Stop> {
    let mut status = 0;
    for name in names {
        let from = match open(io, name) {
            Ok(from) => from,
            Err(e) => {
                io.complain("fmt", &format!("cannot open {} for reading: {}", quote(name), os_error_text(&e)));
                status = 1;
                continue;
            }
        };
        let mut paragraphs = Paragraphs::new(o, from);
        paragraphs.write_all(&mut io.out)?;
        if let Some(e) = paragraphs.text.wrong {
            let what = if name == "-" { "read error".to_owned() } else { format!("error reading {}", quote(name)) };
            io.complain("fmt", &format!("{what}: {}", os_error_text(&e)));
            status = 1;
        }
    }
    Ok(status)
}

/// A file, byte by byte.
struct Bytes<'a> {
    from: Box<dyn Read + 'a>,
    room: Vec<u8>,
    at: usize,
    held: usize,
    wrong: Option<io::Error>,
}

impl Bytes<'_> {
    /// The next byte; none once the file has ended or cannot be read.
    fn next(&mut self) -> Option<u8> {
        if self.at == self.held {
            if self.wrong.is_some() {
                return None;
            }
            (self.at, self.held) = (0, 0);
            match read_some(&mut *self.from, &mut self.room) {
                Ok(got) => self.held = got,
                Err(Failure::Read(e) | Failure::Write(e)) => self.wrong = Some(e),
            }
        }
        let byte = *self.room[..self.held].get(self.at)?;
        self.at += 1;
        Some(byte)
    }
}

/// A word of a paragraph, and the best way to go on from it.
#[derive(Clone, Copy, Default)]
struct Word {
    /// Where it starts in the paragraph's text.
    start: usize,
    length: i64,
    /// How many blanks follow it.
    space: i64,
    opens: bool,
    has_period: bool,
    has_punctuation: bool,
    ends_sentence: bool,
    /// Of the best line that starts here: how long it is, the word that starts the next, and what they cost together.
    line: i64,
    next: usize,
    cost: i64,
}

/// The paragraphs of one file.
struct Paragraphs<'a> {
    o: &'a Options,
    text: Bytes<'a>,
    /// The text of the words held, without what is between them.
    held: Vec<u8>,
    words: Vec<Word>,
    /// The word that is being read, which follows those.
    now: Word,
    has_tabs: bool,
    /// The column of the byte that was read last, and the one that is written next.
    column: i64,
    out_column: i64,
    /// What follows the blanks and the prefix of the next line, and the column its prefix stands at.
    next: Option<u8>,
    next_indent: i64,
    prefix_indent: i64,
    first_indent: i64,
    other_indent: i64,
    /// How long the last line was, if it belongs to the same paragraph.
    last_line: i64,
}

impl<'a> Paragraphs<'a> {
    /// @param o: what was asked for. @param from: the file.
    fn new(o: &'a Options, from: Box<dyn Read + 'a>) -> Self {
        Self {
            o,
            text: Bytes { from, room: vec![0; 1 << 16], at: 0, held: 0, wrong: None },
            held: Vec::with_capacity(MOST.0),
            words: Vec::with_capacity(MOST.1),
            now: Word::default(),
            has_tabs: false,
            column: 0,
            out_column: 0,
            next: None,
            next_indent: 0,
            prefix_indent: 0,
            first_indent: 0,
            other_indent: 0,
            last_line: 0,
        }
    }

    /// @param out: gets the filled paragraphs.
    fn write_all(&mut self, out: &mut dyn Write) -> io::Result<()> {
        self.next = self.pass_prefix();
        while self.read_paragraph(out)? {
            self.weigh();
            self.write_lines(self.words.len(), out)?;
        }
        Ok(())
    }

    /// Reads the next paragraph; the blank lines before it, and those without the prefix, are copied. @param out: gets them. @returns whether there is one.
    fn read_paragraph(&mut self, out: &mut dyn Write) -> io::Result<bool> {
        self.last_line = 0;
        let mut next = self.next;
        while matches!(next, None | Some(b'\n')) || self.next_indent < self.o.lead || self.column < self.next_indent + self.o.full {
            next = self.copy_rest(next, out)?;
            if next.is_none() {
                self.next = None;
                return Ok(false);
            }
            out.write_all(b"\n")?;
            next = self.pass_prefix();
        }
        self.prefix_indent = self.next_indent;
        self.first_indent = self.column;
        self.held.clear();
        self.words.clear();
        next = self.read_line(next, out)?;
        let goes_on = self.belongs(next);
        self.set_other_indent(goes_on);
        let has_more = match self.o.kind {
            Kind::Split => false,
            Kind::Crown => goes_on,
            Kind::Tagged => goes_on && self.column != self.first_indent,
            Kind::Plain => goes_on && self.column == self.other_indent,
        };
        if has_more {
            next = self.read_line(next, out)?;
            while self.belongs(next) && self.column == self.other_indent {
                next = self.read_line(next, out)?;
            }
        }
        if let Some(last) = self.words.last_mut() {
            (last.has_period, last.ends_sentence) = (true, true);
        }
        self.next = next;
        Ok(true)
    }

    /// Finds the indentation of the lines after the first. @param goes_on: whether the next line belongs to the paragraph.
    fn set_other_indent(&mut self, goes_on: bool) {
        match self.o.kind {
            Kind::Crown if goes_on => self.other_indent = self.column,
            Kind::Tagged if goes_on && self.column != self.first_indent => self.other_indent = self.column,
            Kind::Tagged if self.other_indent == self.first_indent => self.other_indent = if self.first_indent == 0 { TAGGED } else { 0 },
            Kind::Tagged => {}
            _ => self.other_indent = self.first_indent,
        }
    }

    /// Whether the next line can belong to the paragraph. @param next: its first byte that is no blank.
    fn belongs(&self, next: Option<u8>) -> bool {
        self.next_indent == self.prefix_indent && self.column >= self.next_indent + self.o.full && !matches!(next, None | Some(b'\n'))
    }

    /// Copies what is left of a line. @param next: the byte that was read last. @param out: gets it. @returns what ends the line.
    fn copy_rest(&mut self, mut next: Option<u8>, out: &mut dyn Write) -> io::Result<Option<u8>> {
        self.out_column = 0;
        let is_text = !matches!(next, None | Some(b'\n'));
        if self.column > self.next_indent || is_text {
            self.write_space(self.next_indent, out)?;
            let shown = usize::try_from(self.column - self.out_column).unwrap_or(0).min(self.o.prefix.len());
            out.write_all(&self.o.prefix[..shown])?;
            self.out_column += columns(shown);
            if is_text {
                self.write_space(self.column - self.out_column, out)?;
            }
            if next.is_none() && self.column >= self.next_indent + columns(self.o.prefix.len()) {
                out.write_all(b"\n")?;
            }
        }
        while let Some(byte) = next.filter(|byte| *byte != b'\n') {
            out.write_all(&[byte])?;
            next = self.text.next();
        }
        Ok(next)
    }

    /// Reads the words of a line. @param next: its first byte that is no blank. @param out: gets a part of the paragraph that has become too long. @returns the like byte of the next line.
    fn read_line(&mut self, mut next: Option<u8>, out: &mut dyn Write) -> io::Result<Option<u8>> {
        while let Some(first) = next.filter(|byte| *byte != b'\n') {
            self.now = Word { start: self.held.len(), ..Word::default() };
            let mut byte = first;
            loop {
                if self.held.len() == MOST.0 {
                    self.set_other_indent(true);
                    self.write_part(out)?;
                }
                self.held.push(byte);
                next = self.text.next();
                match next {
                    Some(more) if !is_space(more) => byte = more,
                    _ => break,
                }
            }
            self.now.length = columns(self.held.len() - self.now.start);
            self.column += self.now.length;
            self.look_at_marks();
            let start = self.column;
            next = self.pass_blanks(next);
            let is_last = matches!(next, None | Some(b'\n'));
            self.now.space = self.column - start;
            self.now.ends_sentence = next.is_none() || self.now.has_period && (is_last || self.now.space > 1);
            if is_last || self.o.is_uniform {
                self.now.space = if self.now.ends_sentence { 2 } else { 1 };
            }
            if self.words.len() == MOST.1 - 2 {
                self.set_other_indent(true);
                self.write_part(out)?;
            }
            self.words.push(self.now);
        }
        Ok(self.pass_prefix())
    }

    /// Notes the brackets and marks at the ends of the word that was read.
    fn look_at_marks(&mut self) {
        let word = &self.held[self.now.start..];
        let (Some(&first), Some(&last)) = (word.first(), word.last()) else { return };
        let closers = word[1..].iter().rev().take_while(|byte| b")]'\"\0".contains(*byte)).count();
        self.now.opens = b"(['`\"\0".contains(&first);
        self.now.has_punctuation = last.is_ascii_punctuation();
        self.now.has_period = b".?!\0".contains(&word[word.len() - 1 - closers]);
    }

    /// Reads the blanks at the start of a line, and the prefix. @returns the byte that follows, or the first that is not the prefix's.
    fn pass_prefix(&mut self) -> Option<u8> {
        self.column = 0;
        let first = self.text.next();
        let mut next = self.pass_blanks(first);
        if self.o.prefix.is_empty() {
            self.next_indent = self.o.lead.min(self.column);
            return next;
        }
        self.next_indent = self.column;
        for &wanted in &self.o.prefix {
            if next != Some(wanted) {
                return next;
            }
            self.column += 1;
            next = self.text.next();
        }
        self.pass_blanks(next)
    }

    /// Reads blanks. @param next: the byte that was read last. @returns the first that is none.
    fn pass_blanks(&mut self, mut next: Option<u8>) -> Option<u8> {
        loop {
            match next {
                Some(b' ') => self.column += 1,
                Some(b'\t') => {
                    self.has_tabs = true;
                    self.column = (self.column / TAB + 1) * TAB;
                }
                _ => return next,
            }
            next = self.text.next();
        }
    }

    /// Writes the first lines of a paragraph that is too long to be held, up to a break that costs little. @param out: gets them.
    fn write_part(&mut self, out: &mut dyn Write) -> io::Result<()> {
        if self.words.is_empty() {
            out.write_all(&self.held)?;
            self.held.clear();
            return Ok(());
        }
        self.weigh();
        let count = self.words.len();
        // @param at: which word.
        let cost_at = |at: usize| self.words.get(at).map_or(0, |word| word.cost);
        let (mut split, mut best, mut at) = (count, i64::MAX, self.words[0].next);
        while at != count {
            let next = self.words[at].next;
            let cost = cost_at(at) - cost_at(next);
            if cost < best {
                (split, best) = (at, cost);
            }
            best = best.saturating_add(if best <= i64::MAX - cost::LATER { cost::LATER } else { 0 });
            at = next;
        }
        self.write_lines(split, out)?;
        let gone = self.words.get(split).map_or(self.now.start, |word| word.start);
        self.held.drain(..gone);
        self.words.drain(..split);
        for word in self.words.iter_mut().chain([&mut self.now]) {
            word.start -= gone;
        }
        Ok(())
    }

    /// Finds the best break after each word, from the last to the first.
    fn weigh(&mut self) {
        let count = self.words.len();
        for start in (0..count).rev() {
            let (mut best, mut at) = (i64::MAX, start);
            let mut length = if start == 0 { self.first_indent } else { self.other_indent } + self.words[start].length;
            loop {
                at += 1;
                let mut cost = self.line_cost(at, length) + self.words.get(at).map_or(0, |word| word.cost);
                if start == 0 && self.last_line > 0 {
                    cost += cost::ragged(length - self.last_line);
                }
                if cost < best {
                    best = cost;
                    (self.words[start].next, self.words[start].line) = (at, length);
                }
                if at == count {
                    break;
                }
                length += self.words[at - 1].space + self.words[at].length;
                if length > self.o.width {
                    break;
                }
            }
            self.words[start].cost = best + self.base_cost(start);
        }
    }

    /// What starting a line at a word costs, whatever its length. @param at: the word.
    fn base_cost(&self, at: usize) -> i64 {
        let word = &self.words[at];
        let mut cost = cost::LINE;
        if at > 0 {
            let before = &self.words[at - 1];
            if before.has_period {
                cost += if before.ends_sentence { -cost::SENTENCE_END } else { cost::PERIOD };
            } else if before.has_punctuation {
                cost -= cost::PUNCTUATION;
            } else if at > 1 && self.words[at - 2].ends_sentence {
                cost += cost::widow(before.length);
            }
        }
        if word.opens {
            cost -= cost::BRACKET;
        } else if word.ends_sentence {
            cost += cost::orphan(word.length);
        }
        cost
    }

    /// What the length of a line costs. @param next: the word behind it. @param length: it.
    fn line_cost(&self, next: usize, length: i64) -> i64 {
        let Some(word) = self.words.get(next) else { return 0 };
        cost::short(self.o.goal - length) + if word.next == self.words.len() { 0 } else { cost::ragged(length - word.line) }
    }

    /// Writes lines as they were found best. @param end: the word that starts the first line which is not written. @param out: gets them.
    fn write_lines(&mut self, end: usize, out: &mut dyn Write) -> io::Result<()> {
        let (mut at, mut indent) = (0, self.first_indent);
        while at != end {
            self.out_column = 0;
            self.write_space(self.prefix_indent, out)?;
            out.write_all(&self.o.prefix)?;
            self.out_column += columns(self.o.prefix.len());
            self.write_space(indent - self.out_column, out)?;
            let next = self.words[at].next;
            for word in at..next {
                let Word { start, length, space, .. } = self.words[word];
                out.write_all(&self.held[start..start + usize::try_from(length).unwrap_or(0)])?;
                self.out_column += length;
                if word + 1 < next {
                    self.write_space(space, out)?;
                }
            }
            self.last_line = self.out_column;
            out.write_all(b"\n")?;
            (at, indent) = (next, self.other_indent);
        }
        Ok(())
    }

    /// Writes blanks, with tabs where the file has some. @param space: how many columns. @param out: gets them.
    fn write_space(&mut self, space: i64, out: &mut dyn Write) -> io::Result<()> {
        let end = self.out_column + space;
        let tabbed = end / TAB * TAB;
        if self.has_tabs && self.out_column + 1 < tabbed {
            while self.out_column < tabbed {
                out.write_all(b"\t")?;
                self.out_column = (self.out_column / TAB + 1) * TAB;
            }
        }
        while self.out_column < end {
            out.write_all(b" ")?;
            self.out_column += 1;
        }
        Ok(())
    }
}

/// Whether a byte ends a word. @param byte: it.
const fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t'..=b'\r')
}

const USAGE: &str = "Usage: fmt [-WIDTH] [OPTION]... [FILE]...
Fill the lines of each paragraph in the FILEs. With no FILE, or when FILE is -,
read standard input. -WIDTH, as first argument, is --width=WIDTH.

  -c, --crown-margin      keep the indentation of the first two lines
  -p, --prefix=TEXT       fill only lines that start with TEXT, and put it back
  -s, --split-only        split long lines, but do not fill short ones
  -t, --tagged-paragraph  the first line is indented otherwise than the second
  -u, --uniform-spacing   one blank between words, two after a sentence
  -w, --width=WIDTH       the largest width of a line (75)
  -g, --goal=WIDTH        the width wished for (93 % of the largest)
      --help              display this help and exit
      --version           output version information and exit
";
