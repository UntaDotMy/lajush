//! The awk program's words, as gawk's `yylex` reads them.
//!
//! A `/` is division or the start of a regular expression depending on
//! where it stands, so the parser asks for a regular expression itself
//! ([`Lexer::regex`]) when it expects an operand.

use super::Builtin;
use super::escapes::{Told, code_point, gnu_text};
use crate::gnu_regex::parse_awk;
use crate::utf8::Chars;

/// A word of the program.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Tok {
    Newline,
    Eof,
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Semi,
    Comma,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    Not,
    Gt,
    Lt,
    Pipe,
    PipeAmp,
    Question,
    Colon,
    Tilde,
    NoMatch,
    Dollar,
    Incr,
    Decr,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    ModAssign,
    PowAssign,
    Assign,
    Eq,
    Ne,
    Le,
    Ge,
    And,
    Or,
    Append,
    At,
    Number(f64),
    Str(String),
    Regex(String),
    /// A name; `call` when `(` follows with no space, as a call needs.
    Name {
        name: String,
        call: bool,
    },
    Builtin(Builtin),
    Begin,
    End,
    BeginFile,
    EndFile,
    Function,
    If,
    Else,
    While,
    For,
    Do,
    Break,
    Continue,
    Next,
    NextFile,
    Exit,
    Return,
    Delete,
    Getline,
    Print,
    Printf,
    In,
    Switch,
    Case,
    Default,
}

/// A word and where it starts.
#[derive(Clone, Debug)]
pub(super) struct Word {
    pub(super) tok: Tok,
    /// Its first character's index in the source.
    pub(super) start: usize,
}

/// A program's text, read word by word.
pub(super) struct Lexer {
    pub(super) src: Vec<char>,
    pub(super) at: usize,
    /// Whether the last word was the end of a line, as it is before the end of the program whatever stands there.
    pub(super) is_line_over: bool,
    /// What has been warned about.
    pub(super) told: Told,
    /// What a character is.
    chars: Chars,
}

/// A lexical error: the message and where.
#[derive(Debug)]
pub(super) struct LexError {
    pub(super) message: String,
    pub(super) at: usize,
    /// Whether it is a regular expression that is wrong, and not where it stands.
    pub(super) is_regex: bool,
}

impl LexError {
    /// Something that no program has. @param message: what is said. @param at: where it is.
    fn new(message: impl Into<String>, at: usize) -> Self {
        Self { message: message.into(), at, is_regex: false }
    }
}

fn keyword(name: &str) -> Option<Tok> {
    Some(match name {
        "BEGIN" => Tok::Begin,
        "END" => Tok::End,
        "BEGINFILE" => Tok::BeginFile,
        "ENDFILE" => Tok::EndFile,
        "function" | "func" => Tok::Function,
        "if" => Tok::If,
        "else" => Tok::Else,
        "while" => Tok::While,
        "for" => Tok::For,
        "do" => Tok::Do,
        "break" => Tok::Break,
        "continue" => Tok::Continue,
        "next" => Tok::Next,
        "nextfile" => Tok::NextFile,
        "exit" => Tok::Exit,
        "return" => Tok::Return,
        "delete" => Tok::Delete,
        "getline" => Tok::Getline,
        "print" => Tok::Print,
        "printf" => Tok::Printf,
        "in" => Tok::In,
        "switch" => Tok::Switch,
        "case" => Tok::Case,
        "default" => Tok::Default,
        _ => return Builtin::named(name).map(Tok::Builtin),
    })
}

impl Lexer {
    /// @param src: the program. @param chars: what a character is. @param told: what has been warned about.
    pub(super) fn new(src: &str, chars: Chars, told: Told) -> Lexer {
        Lexer { src: src.chars().collect(), at: 0, is_line_over: false, told, chars }
    }

    fn peek(&self, ahead: usize) -> Option<char> {
        self.src.get(self.at + ahead).copied()
    }

    /// The next word.
    pub(super) fn next(&mut self) -> Result<Word, LexError> {
        let mut word = self.word()?;
        if word.tok == Tok::Eof && !self.is_line_over {
            word.tok = Tok::Newline;
        }
        self.is_line_over = word.tok == Tok::Newline;
        Ok(word)
    }

    /// Reads the next word, if there is one.
    fn word(&mut self) -> Result<Word, LexError> {
        // Blanks, comments and escaped line ends.
        loop {
            match self.peek(0) {
                Some(' ' | '\t' | '\r') => self.at += 1,
                Some('\\') if self.peek(1) == Some('\n') => self.at += 2,
                Some('\\') if self.peek(1) == Some('\r') && self.peek(2) == Some('\n') => self.at += 3,
                Some('#') => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                }
                _ => break,
            }
        }
        let start = self.at;
        let Some(c) = self.peek(0) else { return Ok(Word { tok: Tok::Eof, start }) };
        self.at += 1;
        let two = |l: &mut Lexer, next: char, yes: Tok, no: Tok| {
            if l.peek(0) == Some(next) {
                l.at += 1;
                yes
            } else {
                no
            }
        };
        let tok = match c {
            '\n' => Tok::Newline,
            '{' => Tok::LBrace,
            '}' => Tok::RBrace,
            '(' => Tok::LParen,
            ')' => Tok::RParen,
            '[' => Tok::LBracket,
            ']' => Tok::RBracket,
            ';' => Tok::Semi,
            ',' => Tok::Comma,
            '?' => Tok::Question,
            ':' => Tok::Colon,
            '~' => Tok::Tilde,
            '$' => Tok::Dollar,
            '@' => Tok::At,
            '+' => match self.peek(0) {
                Some('+') => {
                    self.at += 1;
                    Tok::Incr
                }
                Some('=') => {
                    self.at += 1;
                    Tok::AddAssign
                }
                _ => Tok::Plus,
            },
            '-' => match self.peek(0) {
                Some('-') => {
                    self.at += 1;
                    Tok::Decr
                }
                Some('=') => {
                    self.at += 1;
                    Tok::SubAssign
                }
                _ => Tok::Minus,
            },
            '*' => match (self.peek(0), self.peek(1)) {
                (Some('*'), Some('=')) => {
                    self.at += 2;
                    Tok::PowAssign
                }
                (Some('*'), _) => {
                    self.at += 1;
                    Tok::Caret
                }
                (Some('='), _) => {
                    self.at += 1;
                    Tok::MulAssign
                }
                _ => Tok::Star,
            },
            '/' => two(self, '=', Tok::DivAssign, Tok::Slash),
            '%' => two(self, '=', Tok::ModAssign, Tok::Percent),
            '^' => two(self, '=', Tok::PowAssign, Tok::Caret),
            '=' => two(self, '=', Tok::Eq, Tok::Assign),
            '!' => match self.peek(0) {
                Some('=') => {
                    self.at += 1;
                    Tok::Ne
                }
                Some('~') => {
                    self.at += 1;
                    Tok::NoMatch
                }
                _ => Tok::Not,
            },
            '<' => two(self, '=', Tok::Le, Tok::Lt),
            '>' => match self.peek(0) {
                Some('=') => {
                    self.at += 1;
                    Tok::Ge
                }
                Some('>') => {
                    self.at += 1;
                    Tok::Append
                }
                _ => Tok::Gt,
            },
            '|' => match self.peek(0) {
                Some('|') => {
                    self.at += 1;
                    Tok::Or
                }
                Some('&') => {
                    self.at += 1;
                    Tok::PipeAmp
                }
                _ => Tok::Pipe,
            },
            '&' if self.peek(0) == Some('&') => {
                self.at += 1;
                Tok::And
            }
            '"' => Tok::Str(self.string(start)?),
            c if c.is_ascii_digit() || (c == '.' && self.peek(0).is_some_and(|d| d.is_ascii_digit())) => {
                self.at -= 1;
                Tok::Number(self.number())
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                while self.peek(0).is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                    self.at += 1;
                }
                let name: String = self.src[start..self.at].iter().collect();
                match keyword(&name) {
                    Some(t) => t,
                    None => Tok::Name { name, call: self.peek(0) == Some('(') },
                }
            }
            _ => {
                return Err(LexError::new(format!("invalid char '{c}' in expression"), start));
            }
        };
        Ok(Word { tok, start })
    }

    /// A number constant: decimal, or gawk's `0x` hexadecimal and leading-zero
    /// octal.
    fn number(&mut self) -> f64 {
        let start = self.at;
        if self.peek(0) == Some('0') && matches!(self.peek(1), Some('x' | 'X')) && self.peek(2).is_some_and(|c| c.is_ascii_hexdigit()) {
            self.at += 2;
            let digits = self.at;
            while self.peek(0).is_some_and(|c| c.is_ascii_hexdigit()) {
                self.at += 1;
            }
            let text: String = self.src[digits..self.at].iter().collect();
            return u64::from_str_radix(&text, 16).map_or(f64::INFINITY, |v| v as f64);
        }
        while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
            self.at += 1;
        }
        let mut float = false;
        if self.peek(0) == Some('.') {
            float = true;
            self.at += 1;
            while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                self.at += 1;
            }
        }
        if matches!(self.peek(0), Some('e' | 'E')) {
            let sign = usize::from(matches!(self.peek(1), Some('+' | '-')));
            if self.peek(1 + sign).is_some_and(|c| c.is_ascii_digit()) {
                float = true;
                self.at += 1 + sign;
                while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                    self.at += 1;
                }
            }
        }
        let text: String = self.src[start..self.at].iter().collect();
        if !float && text.len() > 1 && text.starts_with('0') && text.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
            return u64::from_str_radix(&text, 8).map_or(f64::INFINITY, |v| v as f64);
        }
        text.parse().unwrap_or(0.0)
    }

    /// A string constant after its `"`, escapes done. @param start: where that is.
    fn string(&mut self, start: usize) -> Result<String, LexError> {
        let mut out = String::new();
        loop {
            let Some(c) = self.peek(0) else {
                return Err(LexError::new("unterminated string", start));
            };
            self.at += 1;
            match c {
                '"' => return Ok(out),
                '\n' => return Err(LexError::new("unterminated string", start)),
                '\\' => {
                    let Some(e) = self.peek(0) else {
                        return Err(LexError::new("unterminated string", start));
                    };
                    self.at += 1;
                    match e {
                        '\n' => {}
                        '\r' if self.peek(0) == Some('\n') => self.at += 1,
                        _ => self.escape(e, &mut out),
                    }
                }
                c => out.push(c),
            }
        }
    }

    /// The character `\e` stands for in a string, after its backslash. @param e: the letter. @param out: gets it.
    fn escape(&mut self, e: char, out: &mut String) {
        match e {
            '"' | '\\' => out.push(e),
            'a' => out.push('\x07'),
            'b' => out.push('\x08'),
            'f' => out.push('\x0c'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'v' => out.push('\x0b'),
            '0'..='7' => {
                let mut n = e.to_digit(8).unwrap_or(0);
                for _ in 0..2 {
                    match self.peek(0).and_then(|c| c.to_digit(8)) {
                        Some(d) => {
                            n = n * 8 + d;
                            self.at += 1;
                        }
                        None => break,
                    }
                }
                push_byte(out, (n & 0xff) as u8);
            }
            'x' if self.peek(0).is_some_and(|c| c.is_ascii_hexdigit()) => {
                let mut n = 0;
                for _ in 0..2 {
                    match self.peek(0).and_then(|c| c.to_digit(16)) {
                        Some(d) => {
                            n = n * 16 + d;
                            self.at += 1;
                        }
                        None => break,
                    }
                }
                push_byte(out, n as u8);
            }
            c => {
                if c == 'u'
                    && let Some((value, count)) = code_point(&self.src[self.at..])
                {
                    self.at += count;
                    self.told.at = self.at;
                    push_code_point(out, value, &mut self.told);
                    return;
                }
                self.told.at = self.at;
                self.told.see_plain(c);
                out.push(c);
            }
        }
    }

    /// A text with its escapes done as in a string constant, for `-v` and command-line assignments. @param text: it. @param told: what has been warned about.
    pub(super) fn unescape(text: &str, told: &mut Told) -> String {
        if !text.contains('\\') {
            return text.to_owned();
        }
        let mut l = Lexer::new(text, Chars::Text, std::mem::take(told));
        let mut out = String::new();
        while let Some(c) = l.peek(0) {
            l.at += 1;
            if c == '\\'
                && let Some(e) = l.peek(0)
            {
                l.at += 1;
                if e != '\n' {
                    l.escape(e, &mut out);
                }
            } else {
                out.push(c);
            }
        }
        *told = l.told;
        out
    }

    /// A regular expression after its `/`, up to the closing `/`, with its
    /// escapes left for [`gnu_text`]. @param slash: where the first `/` is.
    pub(super) fn regex(&mut self, slash: usize) -> Result<Word, LexError> {
        self.at = slash + 1;
        let mut out = String::new();
        let mut bracket = false;
        loop {
            let Some(c) = self.peek(0) else {
                return Err(LexError::new("unterminated regexp", slash + 1));
            };
            self.at += 1;
            match c {
                '\n' => return Err(LexError::new("unterminated regexp", slash + 1)),
                '/' if !bracket => break,
                '[' if !bracket => {
                    bracket = true;
                    out.push(c);
                    // `[]...]` and `[^]...]` hold a `]`.
                    if self.peek(0) == Some('^') {
                        out.push('^');
                        self.at += 1;
                    }
                    if self.peek(0) == Some(']') {
                        out.push(']');
                        self.at += 1;
                    }
                }
                '[' if bracket && matches!(self.peek(0), Some(':' | '.' | '=')) => {
                    let close = self.peek(0).unwrap_or(':');
                    out.push('[');
                    out.push(close);
                    self.at += 1;
                    while let Some(d) = self.peek(0) {
                        if d == '\n' {
                            break;
                        }
                        out.push(d);
                        self.at += 1;
                        if d == close && self.peek(0) == Some(']') {
                            out.push(']');
                            self.at += 1;
                            break;
                        }
                    }
                }
                ']' if bracket => {
                    bracket = false;
                    out.push(c);
                }
                '\\' => match self.peek(0) {
                    Some('\n') => self.at += 1,
                    Some('/') => {
                        out.push('/');
                        self.at += 1;
                    }
                    Some(d) => {
                        out.push('\\');
                        out.push(d);
                        self.at += 1;
                    }
                    None => out.push('\\'),
                },
                c => out.push(c),
            }
        }
        self.told.at = slash;
        if let Err(why) = parse_awk(&gnu_text(&out, &mut self.told), false, self.chars) {
            return Err(LexError { message: format!("{why}: /{out}/"), at: slash, is_regex: true });
        }
        Ok(Word { tok: Tok::Regex(out), start: slash })
    }
}

/// Adds the character of a number, or the bytes that UTF-8 had for one above the last before it ended there. @param out: gets it. @param value: the number. @param told: what has been warned about.
fn push_code_point(out: &mut String, value: u32, told: &mut Told) {
    match char::from_u32(value) {
        Some(c) => out.push(c),
        None if (0x11_0000..0x8000_0000).contains(&value) => {
            let (more, mark) = match value {
                0x400_0000.. => (5, 0xfc),
                0x20_0000.. => (4, 0xf8),
                _ => (3, 0xf0),
            };
            push_byte(out, mark | (value >> (6 * more)) as u8);
            (0..more).rev().for_each(|n| push_byte(out, 0x80 | (value >> (6 * n) & 0x3f) as u8));
        }
        None => out.push(told.see_no_character()),
    }
}

/// Adds a byte a `\ooo` or `\xhh` escape gives: a character below 128 as
/// itself, any other as the stand-in for that raw byte.
pub(super) fn push_byte(out: &mut String, b: u8) {
    if b < 0x80 {
        out.push(char::from(b));
    } else {
        out.push_str(&brush_core::rawbytes::decode(&[b]));
    }
}
