//! Reading the lines that most programs consist of, without the grammar: simple commands whose
//! words are characters, quotations and variables, one after another, in pipelines and in lists.

use std::sync::Arc;

use crate::parser::ParserOptions;
use crate::source::{SourcePosition, SourceSpan};
use crate::{ast, word};

/// What a character begins or goes on with, outside of quotations.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    /// Something that the grammar has to read.
    Other,
    /// Any character of a word.
    Word,
    Blank,
    Semicolon,
    Ampersand,
    Bar,
    SingleQuote,
    DoubleQuote,
    Dollar,
    Backslash,
    /// A comment, at the start of a word.
    Hash,
    /// A subscript, behind a name.
    Bracket,
}

const CLASSES: [Class; 256] = {
    let mut classes = [Class::Other; 256];
    let mut byte = b'!';
    while byte <= b'~' {
        classes[byte as usize] = Class::Word;
        byte += 1;
    }
    let others = [
        (b' ', Class::Blank),
        (b'\t', Class::Blank),
        (b';', Class::Semicolon),
        (b'&', Class::Ampersand),
        (b'|', Class::Bar),
        (b'\'', Class::SingleQuote),
        (b'"', Class::DoubleQuote),
        (b'$', Class::Dollar),
        (b'\\', Class::Backslash),
        (b'#', Class::Hash),
        (b'[', Class::Bracket),
        (b'(', Class::Other),
        (b')', Class::Other),
        (b'<', Class::Other),
        (b'>', Class::Other),
        (b'`', Class::Other),
    ];
    let mut n = 0;
    while n < others.len() {
        classes[others[n].0 as usize] = others[n].1;
        n += 1;
    }
    classes
};

/// What a line is.
#[derive(Debug)]
pub(crate) enum Line {
    /// Blanks, or a comment.
    Empty,
    Commands(ast::CompleteCommand),
}

/// What follows a command.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    End,
    Semicolon,
    And,
    Or,
    Pipe,
}

/// Reads a line; returns nothing if it holds anything that's for the grammar to read, wrong
/// commands included.
///
/// # Arguments
///
/// * `line` - The line, without its end.
/// * `start` - Where it starts.
/// * `options` - The options to read it with.
pub(crate) fn read(line: &[u8], start: &SourcePosition, options: &ParserOptions) -> Option<Line> {
    let mut reader = Reader {
        text: line,
        at: 0,
        start,
        options,
    };
    if reader.skip_blanks() {
        return Some(Line::Empty);
    }
    let mut items = vec![];
    loop {
        let (list, next) = reader.and_or_list()?;
        items.push(ast::CompoundListItem(
            list,
            ast::SeparatorOperator::Sequence,
        ));
        if next == Next::End || reader.skip_blanks() {
            return Some(Line::Commands(ast::CompoundList(items)));
        }
    }
}

/// Reads a line.
struct Reader<'a> {
    text: &'a [u8],
    at: usize,
    start: &'a SourcePosition,
    options: &'a ParserOptions,
}

impl Reader<'_> {
    /// Goes to the next word or operator, and returns whether the line ends before that.
    fn skip_blanks(&mut self) -> bool {
        while matches!(self.class(), Some(Class::Blank)) {
            self.at += 1;
        }
        matches!(self.class(), None | Some(Class::Hash))
    }

    /// Returns what the next character is, if there's one.
    fn class(&self) -> Option<Class> {
        self.byte(0).map(|byte| CLASSES[usize::from(byte)])
    }

    /// Returns one of the next bytes, if there are that many.
    fn byte(&self, ahead: usize) -> Option<u8> {
        self.text.get(self.at + ahead).copied()
    }

    /// Returns where a byte of the line is.
    fn position(&self, at: usize) -> Arc<SourcePosition> {
        Arc::new(SourcePosition {
            byte_offset: self.start.byte_offset + at,
            line: self.start.line,
            column: self.start.column + at,
        })
    }

    /// Reads pipelines up to the end of the line or a `;`, and what's there.
    fn and_or_list(&mut self) -> Option<(ast::AndOrList, Next)> {
        let (first, mut next) = self.pipeline()?;
        let mut additional = vec![];
        loop {
            let join = match next {
                Next::And => ast::AndOr::And,
                Next::Or => ast::AndOr::Or,
                _ => return Some((ast::AndOrList { first, additional }, next)),
            };
            let (pipeline, after) = self.pipeline()?;
            additional.push(join(pipeline));
            next = after;
        }
    }

    /// Reads a pipeline, and what follows it.
    fn pipeline(&mut self) -> Option<(ast::Pipeline, Next)> {
        let mut seq = vec![];
        loop {
            let (command, next) = self.command()?;
            seq.push(ast::Command::Simple(command));
            if next != Next::Pipe {
                let pipeline = ast::Pipeline {
                    timed: None,
                    bang: false,
                    seq,
                    kept: crate::kept::Kept::default(),
                };
                return Some((pipeline, next));
            }
        }
    }

    /// Reads a simple command, and what follows it.
    fn command(&mut self) -> Option<(ast::SimpleCommand, Next)> {
        let mut prefix = vec![];
        let mut name = None;
        let mut suffix = vec![];
        let next = loop {
            if self.skip_blanks() {
                break Next::End;
            }
            if let Some(next) = self.operator() {
                break next?;
            }
            let is_name = name.is_none();
            let (word, has_equals) = self.word(is_name)?;
            let assignment = if has_equals {
                word::parse_scalar_assignment(&word.value, self.options).ok()
            } else {
                None
            };
            if let Some(mut assignment) = assignment {
                assignment.loc = word.loc.clone()?;
                let item = ast::CommandPrefixOrSuffixItem::AssignmentWord(assignment, word);
                if is_name { &mut prefix } else { &mut suffix }.push(item);
            } else if !is_name {
                suffix.push(ast::CommandPrefixOrSuffixItem::Word(word));
            } else if is_reserved(&word.value) {
                return None;
            } else {
                name = Some(word);
            }
        };
        if prefix.is_empty() && name.is_none() {
            return None;
        }
        let command = ast::SimpleCommand {
            prefix: (!prefix.is_empty()).then_some(ast::CommandPrefix(prefix)),
            word_or_name: name,
            suffix: (!suffix.is_empty()).then_some(ast::CommandSuffix(suffix)),
        };
        Some((command, next))
    }

    /// Reads the operator that is next, if there's one; nothing in there if it's one of those that
    /// the grammar has to read.
    #[expect(
        clippy::option_option,
        reason = "there may be none, or none that is known"
    )]
    fn operator(&mut self) -> Option<Option<Next>> {
        let class = self.class()?;
        let is_double = self.byte(1) == self.byte(0);
        let next = match class {
            Class::Semicolon if !is_double => Next::Semicolon,
            Class::Bar if is_double => Next::Or,
            Class::Bar if self.byte(1) != Some(b'&') => Next::Pipe,
            Class::Ampersand if is_double => Next::And,
            Class::Semicolon | Class::Bar | Class::Ampersand => return Some(None),
            _ => return None,
        };
        self.at += if matches!(next, Next::And | Next::Or) {
            2
        } else {
            1
        };
        Some(Some(next))
    }

    /// Reads a word, and whether it holds a `=`.
    ///
    /// # Arguments
    ///
    /// * `is_name` - Whether it may be a command's name or an assignment.
    fn word(&mut self, is_name: bool) -> Option<(ast::Word, bool)> {
        let from = self.at;
        let mut has_equals = false;
        while let Some(class) = self.class() {
            match class {
                Class::Word => has_equals |= self.byte(0) == Some(b'='),
                Class::Hash => (),
                Class::Bracket if !is_name || self.at == from => (),
                Class::Backslash if matches!(self.byte(1), Some(b' '..=b'~')) => self.at += 1,
                Class::Dollar => self.dollar()?,
                Class::SingleQuote => {
                    let rest = self.text.get(self.at + 1..)?;
                    self.at += 1 + rest.iter().position(|&byte| byte == b'\'')?;
                    if !self.text.get(from..self.at)?.is_ascii() {
                        return None;
                    }
                }
                Class::DoubleQuote => self.double_quotes()?,
                Class::Blank | Class::Semicolon | Class::Ampersand | Class::Bar => break,
                Class::Other | Class::Bracket | Class::Backslash => return None,
            }
            self.at += 1;
        }
        let value = std::str::from_utf8(self.text.get(from..self.at)?).ok()?;
        let loc = SourceSpan {
            start: self.position(from),
            end: self.position(self.at),
        };
        Some((ast::Word::with_location(value, &loc), has_equals))
    }

    /// Goes to the end of a text in double quotes.
    fn double_quotes(&mut self) -> Option<()> {
        loop {
            self.at += 1;
            match self.byte(0)? {
                b'"' => return Some(()),
                b'$' => self.dollar()?,
                b'\\' if matches!(self.byte(1), Some(b' '..=b'~')) => self.at += 1,
                b'`' | b'\\' => return None,
                byte if byte.is_ascii() => (),
                _ => return None,
            }
        }
    }

    /// Goes to the end of a variable in braces, or stays at the `$` of anything else that needs no
    /// more reading than the characters of a word do.
    fn dollar(&mut self) -> Option<()> {
        match self.byte(1) {
            Some(b'(' | b'[' | b'\'' | b'"' | b'`') => None,
            Some(b'{') => {
                let rest = self.text.get(self.at + 2..)?;
                let end = rest.iter().position(|&byte| byte == b'}')?;
                let is_plain = rest.get(..end)?.iter().all(|byte| {
                    byte.is_ascii_alphanumeric() || b"_#@*?!:/%,.+=^-[]".contains(byte)
                });
                self.at += end + 2;
                is_plain.then_some(())
            }
            _ => Some(()),
        }
    }
}

/// Whether a word is more than a command's name where one can stand.
fn is_reserved(word: &str) -> bool {
    matches!(
        word,
        "!" | "{"
            | "}"
            | "[["
            | "]]"
            | "case"
            | "coproc"
            | "do"
            | "done"
            | "elif"
            | "else"
            | "esac"
            | "fi"
            | "for"
            | "function"
            | "if"
            | "in"
            | "select"
            | "then"
            | "time"
            | "until"
            | "while"
    )
}
