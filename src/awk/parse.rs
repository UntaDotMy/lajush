//! The awk program read into a tree, as gawk's grammar reads it.

use std::collections::HashMap;

use brush_core::stack::{self, Branch};

use super::Builtin;
use super::escapes::Told;
use super::lex::{LexError, Lexer, Tok, Word};
use super::text::Text;
use crate::utf8::Chars;

/// Where a variable lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Var {
    Global(usize),
    /// A function's parameter.
    Local(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CmpOp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

impl CmpOp {
    /// The same comparison with the values the other way round.
    pub(super) fn turned(self) -> Self {
        match self {
            CmpOp::Lt => CmpOp::Gt,
            CmpOp::Le => CmpOp::Ge,
            CmpOp::Gt => CmpOp::Lt,
            CmpOp::Ge => CmpOp::Le,
            CmpOp::Eq | CmpOp::Ne => self,
        }
    }
}

/// Where `getline` reads.
#[derive(Debug)]
pub(super) enum Source {
    /// The main input.
    Main,
    File(Box<Expr>),
    Command(Box<Expr>),
}

#[derive(Debug)]
pub(super) enum Expr {
    Num(f64),
    Str(Text),
    /// A regular expression on its own: `$0 ~ /re/`, unless a function
    /// takes it as a pattern.
    Regex(usize),
    Var(Var),
    Field(Box<Expr>),
    Index(Var, Vec<Expr>),
    /// `( expression )`.
    Group(Box<Expr>),
    /// `( a, b )`, only before `in`.
    List(Vec<Expr>),
    Assign(Option<BinOp>, Box<Expr>, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    Neg(Box<Expr>),
    Plus(Box<Expr>),
    Bin(BinOp, Box<Expr>, Box<Expr>),
    Cmp(CmpOp, Box<Expr>, Box<Expr>),
    /// `a ~ b`, or `a !~ b` when negated.
    Match(bool, Box<Expr>, Box<Expr>),
    In(Vec<Expr>, Var),
    Concat(Box<Expr>, Box<Expr>),
    Incr {
        pre: bool,
        delta: f64,
        target: Box<Expr>,
    },
    /// A user function, by its index.
    Call(usize, Vec<Expr>),
    /// `@name(...)`: the function the variable names.
    Indirect(Var, Vec<Expr>),
    Builtin(Builtin, Vec<Expr>),
    Getline {
        source: Source,
        target: Option<Box<Expr>>,
    },
    /// An expression as high as [`HIGHEST`]: whoever goes into it asks for room on the stack first.
    Deep(Branch<Expr>),
}

impl Default for Expr {
    fn default() -> Self {
        Expr::Num(0.0)
    }
}

/// How many levels of a tree lie on each other before room on the stack is asked for. No common program has as many, and so none pays for it.
const HIGHEST: usize = 100;

impl Expr {
    fn is_lvalue(&self) -> bool {
        matches!(self, Expr::Var(_) | Expr::Field(_) | Expr::Index(..))
    }

    /// Whether it asks no more of the record than which regular expressions match it.
    fn is_told_by_lines(&self) -> bool {
        stack::with_room(|| match self {
            Expr::Regex(_) => true,
            Expr::Group(inner) | Expr::Not(inner) => inner.is_told_by_lines(),
            Expr::And(first, second) | Expr::Or(first, second) => first.is_told_by_lines() && second.is_told_by_lines(),
            Expr::Cmp(_, first, second) => [first, second].iter().all(|e| matches!(&***e, Expr::Num(_) | Expr::Str(_) | Expr::Var(_))),
            _ => false,
        })
    }
}

#[derive(Debug)]
pub(super) enum Redirect {
    File(Expr),
    Append(Expr),
    Pipe(Expr),
}

/// A `case` label.
#[derive(Debug)]
pub(super) enum Label {
    Num(f64),
    Str(Text),
    Regex(usize),
}

#[derive(Debug, Default)]
pub(super) struct Stmt {
    pub(super) kind: StmtKind,
    /// Where it starts, for messages.
    pub(super) at: usize,
}

#[derive(Debug, Default)]
pub(super) enum StmtKind {
    Expr(Expr),
    Print {
        args: Vec<Expr>,
        printf: bool,
        redirect: Option<Redirect>,
    },
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    While(Expr, Box<Stmt>),
    Do(Box<Stmt>, Expr),
    For(Option<Box<Stmt>>, Option<Expr>, Option<Box<Stmt>>, Box<Stmt>),
    ForIn(Var, Var, Box<Stmt>),
    Block(Vec<Stmt>),
    Next,
    NextFile,
    Exit(Option<Expr>),
    Return(Option<Expr>),
    Break,
    Continue,
    Delete(Var, Option<Vec<Expr>>),
    Switch(Expr, Vec<(Option<Label>, Vec<Stmt>)>),
    /// A statement inside [`HIGHEST`] others, as [`Expr::Deep`].
    Deep(Branch<Stmt>),
    #[default]
    Nop,
}

#[derive(Debug)]
pub(super) enum Pattern {
    All,
    Expr(Expr),
    Range(Expr, Expr),
}

#[derive(Debug)]
pub(super) struct Rule {
    pub(super) pattern: Pattern,
    /// `None`: print the record.
    pub(super) action: Option<Vec<Stmt>>,
    pub(super) at: usize,
}

#[derive(Debug)]
pub(super) struct Func {
    pub(super) name: String,
    pub(super) params: Vec<String>,
    pub(super) body: Vec<Stmt>,
}

#[derive(Debug, Default)]
pub(super) struct Program {
    pub(super) begin: Vec<Stmt>,
    pub(super) end: Vec<Stmt>,
    pub(super) begin_file: Vec<Stmt>,
    pub(super) end_file: Vec<Stmt>,
    pub(super) rules: Vec<Rule>,
    pub(super) funcs: Vec<Func>,
    /// Global variable names, by index; the special ones first.
    pub(super) globals: Vec<String>,
    /// Regular expression constants, as written.
    pub(super) regexes: Vec<String>,
    /// Whether anything but a rule's pattern looks at the record, and a pattern at more than whether a regular expression matches it.
    pub(super) takes_record: bool,
}

/// Why a program could not be read.
#[derive(Debug)]
pub(super) enum ParseError {
    /// A syntax error at a place: GNU shows the line and a caret.
    Syntax { at: usize, message: String },
    /// `error: ...`, status 1.
    Error { at: usize, message: String },
    /// `fatal: ...`, status 2.
    Fatal { at: usize, message: String },
    /// Only what is wrong, status 1.
    Plain { at: usize, message: String },
    /// It ends, or a line does, where it should go on. @param at: the last end of a line. @param last: the last word before it. @param why: how the end was come to.
    Unfinished { at: usize, last: usize, why: Cut },
}

/// How a program came to its end, or to that of a line, too early: by that gawk numbers the line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cut {
    /// The line may not end there.
    Line,
    /// Nothing follows the line.
    Program,
    /// Nothing follows a word that goes on in the next line.
    Word,
}

impl From<LexError> for ParseError {
    /// @param error: what is wrong with a word.
    fn from(error: LexError) -> Self {
        let LexError { message, at, is_regex } = error;
        if is_regex { ParseError::Error { at, message } } else { ParseError::Syntax { at, message } }
    }
}

/// The special variables, in the order their slots are numbered.
pub(super) const SPECIALS: &[&str] = &[
    "NF",
    "NR",
    "FNR",
    "FS",
    "OFS",
    "ORS",
    "RS",
    "FILENAME",
    "SUBSEP",
    "RSTART",
    "RLENGTH",
    "CONVFMT",
    "OFMT",
    "ENVIRON",
    "ARGC",
    "ARGV",
    "RT",
    "IGNORECASE",
    "FIELDWIDTHS",
    "FPAT",
    "PROCINFO",
    "ERRNO",
    "BINMODE",
    "LINT",
    "TEXTDOMAIN",
];

/// Which kind of action is being read, for the checks gawk makes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    Begin,
    End,
    BeginFile,
    EndFile,
    Rule,
    Function,
}

/// Where reading was.
struct Saved {
    at: usize,
    is_line_over: bool,
    tok: Word,
    last: usize,
    told: Told,
}

struct Parser<'l> {
    lex: &'l mut Lexer,
    tok: Word,
    /// Where the last word before the ends of lines is, and the last of those.
    last: usize,
    line_end: usize,
    /// Whether only ends of lines came since a word that goes on in the next line.
    is_going_on: bool,
    globals: HashMap<String, usize>,
    global_names: Vec<String>,
    locals: Option<HashMap<String, usize>>,
    func_index: HashMap<String, usize>,
    funcs: Vec<Option<Func>>,
    /// Where each function was first called, for "not defined".
    called: Vec<usize>,
    regexes: Vec<String>,
    loops: u32,
    switches: u32,
    context: Context,
    /// How many levels the expression read last has above its lowest [`Expr::Deep`].
    height: usize,
    /// How many statements the one being read stands in.
    level: usize,
    /// For [`Program::takes_record`], up to here.
    takes_record: bool,
}

/// Reads a program. @param src: its text. @param assigned: the variables that are set before it runs. @param chars: what a character is. @param told: what has been warned about, which gets what is to be said now, also of a program that is wrong further on.
pub(super) fn parse(src: &str, assigned: &[&str], chars: Chars, told: &mut Told) -> Result<Program, ParseError> {
    let mut lex = Lexer::new(src, chars, std::mem::take(told));
    let first = lex.next();
    let read = first.map_err(ParseError::from).and_then(|tok| read_program(&mut lex, tok, assigned));
    *told = lex.told;
    read
}

/// Reads a program from its first word on. @param lex: gives the words after that. @param tok: that one. @param assigned: the variables that are set before it runs.
fn read_program(lex: &mut Lexer, tok: Word, assigned: &[&str]) -> Result<Program, ParseError> {
    let mut p = Parser {
        lex,
        line_end: tok.start,
        tok,
        last: 0,
        is_going_on: false,
        globals: HashMap::new(),
        global_names: Vec::new(),
        locals: None,
        func_index: HashMap::new(),
        funcs: Vec::new(),
        called: Vec::new(),
        regexes: Vec::new(),
        loops: 0,
        switches: 0,
        context: Context::Rule,
        height: 0,
        level: 0,
        takes_record: false,
    };
    for name in SPECIALS.iter().chain(assigned) {
        p.global(name);
    }
    let mut program = Program::default();
    p.program(&mut program)?;
    for (i, f) in p.funcs.iter().enumerate() {
        if f.is_none() {
            let name = p.func_index.iter().find(|(_, v)| **v == i).map(|(k, _)| k.clone()).unwrap_or_default();
            return Err(ParseError::Fatal { at: p.called[i], message: format!("function `{name}' not defined") });
        }
    }
    program.funcs = p.funcs.into_iter().flatten().collect();
    program.globals = p.global_names;
    program.regexes = p.regexes;
    program.takes_record = p.takes_record;
    Ok(program)
}

fn is_terminator(t: &Tok) -> bool {
    matches!(t, Tok::Semi | Tok::Newline | Tok::RBrace | Tok::Eof)
}

impl Parser<'_> {
    fn advance(&mut self) -> Result<Word, ParseError> {
        let next = self.lex.next()?;
        if self.tok.tok == Tok::Newline {
            self.line_end = self.tok.start;
        } else {
            (self.last, self.is_going_on) = (self.tok.start, false);
        }
        Ok(std::mem::replace(&mut self.tok, next))
    }

    /// Goes past a word that goes on in the next line, and past the ends of lines behind it.
    fn go_on(&mut self) -> Result<(), ParseError> {
        self.advance()?;
        self.is_going_on = true;
        self.opt_newlines()
    }

    /// Where reading is, to come back to after looking ahead.
    fn save(&self) -> Saved {
        Saved { at: self.lex.at, is_line_over: self.lex.is_line_over, tok: self.tok.clone(), last: self.last, told: self.lex.told.clone() }
    }

    /// Comes back. @param saved: where to.
    fn restore(&mut self, saved: Saved) {
        (self.lex.at, self.lex.is_line_over, self.lex.told) = (saved.at, saved.is_line_over, saved.told);
        (self.tok, self.last) = (saved.tok, saved.last);
    }

    /// The error of a word that can't stand where it does.
    fn error<T>(&self) -> Result<T, ParseError> {
        let (at, last) = (self.tok.start, self.last);
        Err(match self.tok.tok {
            Tok::Newline => ParseError::Unfinished { at, last, why: Cut::Line },
            Tok::Eof => ParseError::Unfinished { at: self.line_end, last, why: if self.is_going_on { Cut::Word } else { Cut::Program } },
            _ => ParseError::Syntax { at, message: "syntax error".into() },
        })
    }

    /// The name at a place of the program. @param at: where it starts.
    fn name_at(&self, at: usize) -> String {
        self.lex.src[at..].iter().take_while(|c| c.is_ascii_alphanumeric()).collect()
    }

    /// An error that is told without the line it is in. @param at: where it is. @param message: what is said.
    fn wrong<T>(at: usize, message: String) -> Result<T, ParseError> {
        Err(ParseError::Error { at, message })
    }

    fn expect(&mut self, t: &Tok) -> Result<(), ParseError> {
        if self.tok.tok == *t {
            self.advance()?;
            Ok(())
        } else {
            self.error()
        }
    }

    fn opt_newlines(&mut self) -> Result<(), ParseError> {
        while self.tok.tok == Tok::Newline {
            self.advance()?;
        }
        Ok(())
    }

    fn global(&mut self, name: &str) -> usize {
        if let Some(&i) = self.globals.get(name) {
            return i;
        }
        let i = self.global_names.len();
        self.global_names.push(name.to_string());
        self.globals.insert(name.to_string(), i);
        i
    }

    /// The variable of a name. @param name: it.
    fn var(&mut self, name: &str) -> Result<Var, ParseError> {
        if let Some(i) = self.locals.as_ref().and_then(|l| l.get(name)) {
            return Ok(Var::Local(*i));
        }
        if self.func_index.get(name).is_some_and(|slot| self.funcs[*slot].is_some()) {
            let message = format!("function `{name}' called with space between name and `(',\nor used as a variable or an array");
            return Self::wrong(self.tok.start, message);
        }
        Ok(Var::Global(self.global(name)))
    }

    fn func_slot(&mut self, name: &str, at: usize) -> usize {
        if let Some(&i) = self.func_index.get(name) {
            return i;
        }
        let i = self.funcs.len();
        self.funcs.push(None);
        self.called.push(at);
        self.func_index.insert(name.to_string(), i);
        i
    }

    /// Reads a program. @param program: gets its rules and functions.
    fn program(&mut self, program: &mut Program) -> Result<(), ParseError> {
        loop {
            while matches!(self.tok.tok, Tok::Newline | Tok::Semi) {
                self.advance()?;
            }
            let at = self.tok.start;
            match self.tok.tok {
                Tok::Eof => return Ok(()),
                Tok::Function => self.function()?,
                Tok::Begin | Tok::End | Tok::BeginFile | Tok::EndFile => {
                    let which = self.advance()?.tok;
                    self.context = match which {
                        Tok::Begin => Context::Begin,
                        Tok::End => Context::End,
                        Tok::BeginFile => Context::BeginFile,
                        _ => Context::EndFile,
                    };
                    if matches!(self.tok.tok, Tok::Newline | Tok::Semi) {
                        return Err(ParseError::Plain { at, message: format!("{} blocks must have an action part", self.name_at(at)) });
                    }
                    let body = self.block()?;
                    let list = match which {
                        Tok::Begin => &mut program.begin,
                        Tok::End => &mut program.end,
                        Tok::BeginFile => &mut program.begin_file,
                        _ => &mut program.end_file,
                    };
                    list.push(Stmt { kind: StmtKind::Block(body), at });
                }
                _ => {
                    self.context = Context::Rule;
                    let takes_record = self.takes_record;
                    let pattern = if self.tok.tok == Tok::LBrace {
                        Pattern::All
                    } else {
                        let first = self.expr(false)?;
                        if self.tok.tok == Tok::Comma {
                            self.advance()?;
                            self.opt_newlines()?;
                            Pattern::Range(first, self.expr(false)?)
                        } else {
                            Pattern::Expr(first)
                        }
                    };
                    // @param e: an expression.
                    let is_told = |e: &Expr| e.is_told_by_lines();
                    if matches!(&pattern, Pattern::Expr(e) if is_told(e))
                        || matches!(&pattern, Pattern::Range(from, to) if is_told(from) && is_told(to))
                    {
                        self.takes_record = takes_record;
                    }
                    let action = if self.tok.tok == Tok::LBrace {
                        Some(self.block()?)
                    } else if matches!(self.tok.tok, Tok::Newline | Tok::Semi | Tok::Eof) {
                        self.takes_record = true;
                        None
                    } else {
                        return self.error();
                    };
                    program.rules.push(Rule { pattern, action, at });
                }
            }
        }
    }

    fn function(&mut self) -> Result<(), ParseError> {
        let at = self.tok.start;
        self.advance()?;
        let name = match &self.tok.tok {
            Tok::Name { name, .. } => name.clone(),
            Tok::Builtin(_) => {
                let start = self.tok.start;
                let message = format!("`{}' is a built-in function, it cannot be redefined", self.name_at(start));
                return Err(ParseError::Syntax { at: start, message });
            }
            _ => return self.error(),
        };
        self.advance()?;
        self.expect(&Tok::LParen)?;
        let mut params = HashMap::new();
        let mut names = Vec::new();
        let mut wrong = None;
        while let Tok::Name { name: p, .. } = &self.tok.tok {
            let earlier = params.insert(p.clone(), names.len());
            names.push(p.clone());
            let what = if *p == name {
                Some("cannot use function name as parameter name".into())
            } else if SPECIALS.contains(&&**p) {
                Some(format!("parameter `{p}': POSIX disallows using a special variable as a function parameter"))
            } else {
                earlier.map(|first| format!("parameter #{}, `{p}', duplicates parameter #{}", names.len(), first + 1))
            };
            wrong = wrong.or(what);
            self.advance()?;
            if self.tok.tok == Tok::Comma {
                self.advance()?;
                self.opt_newlines()?;
            } else {
                break;
            }
        }
        self.expect(&Tok::RParen)?;
        self.opt_newlines()?;
        if self.tok.tok != Tok::LBrace {
            return self.error();
        }
        if let Some(what) = wrong {
            return Self::wrong(at, format!("function `{name}': {what}"));
        }
        let slot = self.func_slot(&name, at);
        if self.funcs[slot].is_some() || self.globals.contains_key(&name) {
            return Self::wrong(at, format!("function name `{name}' previously defined"));
        }
        self.funcs[slot] = Some(Func { name, params: names, body: Vec::new() });
        self.locals = Some(params);
        self.context = Context::Function;
        let body = self.block()?;
        self.locals = None;
        if let Some(function) = &mut self.funcs[slot] {
            function.body = body;
        }
        Ok(())
    }

    /// `{ statements }`.
    /// Reads what may stand in one of its own kind, as deep as it does. @param read: reads it. @returns what that does.
    fn nested<T>(&mut self, read: impl FnOnce(&mut Self) -> Result<T, ParseError>) -> Result<T, ParseError> {
        let at = self.tok.start;
        let too_deep = || Err(ParseError::Fatal { at, message: "nested too deeply".into() });
        stack::try_with_room(|| read(self)).unwrap_or_else(too_deep)
    }

    /// Marks an expression that has become too high. @param e: the one read last. @returns it.
    fn deep(&mut self, e: Expr) -> Expr {
        if self.height < HIGHEST || matches!(e, Expr::List(_)) {
            return e;
        }
        self.height = 0;
        Expr::Deep(Branch::new(e))
    }

    /// Counts the level that an expression adds to its parts. @param beside: how high the parts before the last are. @param e: the expression. @returns it.
    fn over(&mut self, beside: usize, e: Expr) -> Expr {
        self.height = self.height.max(beside) + 1;
        self.deep(e)
    }

    fn block(&mut self) -> Result<Vec<Stmt>, ParseError> {
        self.expect(&Tok::LBrace)?;
        let mut body = Vec::new();
        loop {
            while matches!(self.tok.tok, Tok::Newline | Tok::Semi) {
                self.advance()?;
            }
            if self.tok.tok == Tok::RBrace {
                self.advance()?;
                return Ok(body);
            }
            if self.tok.tok == Tok::Eof {
                return self.error();
            }
            body.push(self.stmt()?);
        }
    }

    /// Skips the newlines (and one `;`) that may come before `else`.
    fn before_else(&mut self) -> Result<bool, ParseError> {
        let save = self.save();
        while matches!(self.tok.tok, Tok::Newline | Tok::Semi) {
            self.advance()?;
        }
        if self.tok.tok == Tok::Else {
            return Ok(true);
        }
        self.restore(save);
        Ok(false)
    }

    fn body(&mut self) -> Result<Stmt, ParseError> {
        self.opt_newlines()?;
        if self.tok.tok == Tok::Semi {
            let at = self.tok.start;
            self.advance()?;
            return Ok(Stmt { kind: StmtKind::Nop, at });
        }
        self.stmt()
    }

    /// Reads a statement.
    fn stmt(&mut self) -> Result<Stmt, ParseError> {
        self.level += 1;
        let read = self.nested(Self::any_stmt);
        self.level -= 1;
        let stmt = read?;
        if self.level == 0 || !self.level.is_multiple_of(HIGHEST) {
            return Ok(stmt);
        }
        Ok(Stmt { at: stmt.at, kind: StmtKind::Deep(Branch::new(stmt)) })
    }

    /// Does the work of [`Self::stmt`].
    fn any_stmt(&mut self) -> Result<Stmt, ParseError> {
        let at = self.tok.start;
        let kind = match self.tok.tok {
            Tok::LBrace => StmtKind::Block(self.block()?),
            Tok::If => {
                self.advance()?;
                self.expect(&Tok::LParen)?;
                let cond = self.expr(false)?;
                self.expect(&Tok::RParen)?;
                let then = self.body()?;
                let otherwise = if self.before_else()? {
                    self.advance()?;
                    Some(Box::new(self.body()?))
                } else {
                    None
                };
                StmtKind::If(cond, Box::new(then), otherwise)
            }
            Tok::While => {
                self.advance()?;
                self.expect(&Tok::LParen)?;
                let cond = self.expr(false)?;
                self.expect(&Tok::RParen)?;
                if self.tok.tok == Tok::Semi {
                    self.advance()?;
                    StmtKind::While(cond, Box::new(Stmt { kind: StmtKind::Nop, at }))
                } else {
                    self.loops += 1;
                    let body = self.body();
                    self.loops -= 1;
                    StmtKind::While(cond, Box::new(body?))
                }
            }
            Tok::Do => {
                self.advance()?;
                self.loops += 1;
                let body = self.body();
                self.loops -= 1;
                let body = body?;
                while matches!(self.tok.tok, Tok::Newline | Tok::Semi) {
                    self.advance()?;
                }
                self.expect(&Tok::While)?;
                self.expect(&Tok::LParen)?;
                let cond = self.expr(false)?;
                self.expect(&Tok::RParen)?;
                return self.simple_end(StmtKind::Do(Box::new(body), cond), at);
            }
            Tok::For => return self.for_stmt(),
            Tok::Switch => return self.switch(),
            _ => {
                let kind = self.simple()?;
                return self.simple_end(kind, at);
            }
        };
        Ok(Stmt { kind, at })
    }

    /// A simple statement must end at `;`, a newline, `}` or the end.
    fn simple_end(&mut self, kind: StmtKind, at: usize) -> Result<Stmt, ParseError> {
        if !is_terminator(&self.tok.tok) {
            return self.error();
        }
        if self.tok.tok == Tok::Semi {
            self.advance()?;
        }
        Ok(Stmt { kind, at })
    }

    fn for_stmt(&mut self) -> Result<Stmt, ParseError> {
        let at = self.tok.start;
        self.advance()?;
        self.expect(&Tok::LParen)?;
        // `for (name in array)`?
        let save = self.save();
        if let Tok::Name { name, .. } = self.tok.tok.clone() {
            self.advance()?;
            if self.tok.tok == Tok::In {
                self.advance()?;
                if let Tok::Name { name: array, .. } = self.tok.tok.clone() {
                    self.advance()?;
                    if self.tok.tok == Tok::RParen {
                        self.advance()?;
                        let var = self.var(&name)?;
                        let array = self.var(&array)?;
                        self.loops += 1;
                        let body = self.body();
                        self.loops -= 1;
                        return Ok(Stmt { kind: StmtKind::ForIn(var, array, Box::new(body?)), at });
                    }
                }
            }
        }
        self.restore(save);
        let init = if self.tok.tok == Tok::Semi {
            None
        } else {
            let a = self.tok.start;
            Some(Box::new(Stmt { kind: self.simple()?, at: a }))
        };
        self.expect(&Tok::Semi)?;
        self.opt_newlines()?;
        let cond = if self.tok.tok == Tok::Semi { None } else { Some(self.expr(false)?) };
        self.expect(&Tok::Semi)?;
        self.opt_newlines()?;
        let step = if self.tok.tok == Tok::RParen {
            None
        } else {
            let a = self.tok.start;
            Some(Box::new(Stmt { kind: self.simple()?, at: a }))
        };
        self.expect(&Tok::RParen)?;
        if self.tok.tok == Tok::Semi {
            self.advance()?;
            return Ok(Stmt { kind: StmtKind::For(init, cond, step, Box::new(Stmt { kind: StmtKind::Nop, at })), at });
        }
        self.loops += 1;
        let body = self.body();
        self.loops -= 1;
        Ok(Stmt { kind: StmtKind::For(init, cond, step, Box::new(body?)), at })
    }

    fn switch(&mut self) -> Result<Stmt, ParseError> {
        let at = self.tok.start;
        self.advance()?;
        self.expect(&Tok::LParen)?;
        let subject = self.expr(false)?;
        self.expect(&Tok::RParen)?;
        self.opt_newlines()?;
        self.expect(&Tok::LBrace)?;
        let mut cases = Vec::new();
        self.switches += 1;
        loop {
            while matches!(self.tok.tok, Tok::Newline | Tok::Semi) {
                self.advance()?;
            }
            let label = match self.tok.tok.clone() {
                Tok::RBrace => {
                    self.advance()?;
                    break;
                }
                Tok::Default => {
                    self.advance()?;
                    None
                }
                Tok::Case => {
                    self.advance()?;
                    let negative = self.tok.tok == Tok::Minus;
                    if negative || self.tok.tok == Tok::Plus {
                        self.advance()?;
                    }
                    let label = match self.tok.tok.clone() {
                        Tok::Number(n) => Label::Num(if negative { -n } else { n }),
                        Tok::Str(s) if !negative => Label::Str(s.into()),
                        Tok::Slash | Tok::DivAssign if !negative => {
                            let start = self.tok.start;
                            let w = self.lex.regex(start)?;
                            let Tok::Regex(text) = &w.tok else { unreachable!() };
                            self.regexes.push(text.clone());
                            self.tok = w;
                            Label::Regex(self.regexes.len() - 1)
                        }
                        _ => {
                            self.switches -= 1;
                            return self.error();
                        }
                    };
                    self.advance()?;
                    Some(label)
                }
                _ => {
                    self.switches -= 1;
                    return self.error();
                }
            };
            self.expect(&Tok::Colon)?;
            let mut body = Vec::new();
            loop {
                while matches!(self.tok.tok, Tok::Newline | Tok::Semi) {
                    self.advance()?;
                }
                if matches!(self.tok.tok, Tok::Case | Tok::Default | Tok::RBrace | Tok::Eof) {
                    break;
                }
                body.push(self.stmt()?);
            }
            cases.push((label, body));
        }
        self.switches -= 1;
        Ok(Stmt { kind: StmtKind::Switch(subject, cases), at })
    }

    fn context_error(&self, what: &str) -> ParseError {
        let place = match self.context {
            Context::Begin => "BEGIN",
            Context::End => "END",
            Context::BeginFile => "BEGINFILE",
            Context::EndFile => "ENDFILE",
            _ => "",
        };
        ParseError::Error { at: self.tok.start, message: format!("`{what}' used in {place} action") }
    }

    /// A statement that is not a compound one, without its terminator.
    fn simple(&mut self) -> Result<StmtKind, ParseError> {
        Ok(match self.tok.tok {
            Tok::Print | Tok::Printf => self.print()?,
            Tok::Next => {
                if matches!(self.context, Context::Begin | Context::End | Context::BeginFile | Context::EndFile) {
                    return Err(self.context_error("next"));
                }
                self.advance()?;
                StmtKind::Next
            }
            Tok::NextFile => {
                if matches!(self.context, Context::Begin | Context::End | Context::EndFile) {
                    return Err(self.context_error("nextfile"));
                }
                self.advance()?;
                StmtKind::NextFile
            }
            Tok::Break => {
                if self.loops == 0 && self.switches == 0 {
                    return Err(ParseError::Error {
                        at: self.tok.start,
                        message: "`break' is not allowed outside a loop or switch".into(),
                    });
                }
                self.advance()?;
                StmtKind::Break
            }
            Tok::Continue => {
                if self.loops == 0 {
                    return Err(ParseError::Error { at: self.tok.start, message: "`continue' is not allowed outside a loop".into() });
                }
                self.advance()?;
                StmtKind::Continue
            }
            Tok::Exit => {
                self.advance()?;
                StmtKind::Exit(if is_terminator(&self.tok.tok) { None } else { Some(self.expr(false)?) })
            }
            Tok::Return => {
                if self.context != Context::Function {
                    return Err(ParseError::Syntax { at: self.tok.start, message: "`return' used outside function context".into() });
                }
                self.advance()?;
                StmtKind::Return(if is_terminator(&self.tok.tok) { None } else { Some(self.expr(false)?) })
            }
            Tok::Delete => {
                self.advance()?;
                let paren = self.tok.tok == Tok::LParen;
                if paren {
                    self.advance()?;
                }
                let Tok::Name { name, call: false } = self.tok.tok.clone() else { return self.error() };
                self.advance()?;
                let var = self.var(&name)?;
                let index = if self.tok.tok == Tok::LBracket {
                    self.advance()?;
                    let list = self.expr_list(false)?;
                    self.expect(&Tok::RBracket)?;
                    Some(list)
                } else {
                    None
                };
                if paren {
                    self.expect(&Tok::RParen)?;
                }
                StmtKind::Delete(var, index)
            }
            _ => StmtKind::Expr(self.expr(false)?),
        })
    }

    fn print(&mut self) -> Result<StmtKind, ParseError> {
        let printf = self.advance()?.tok == Tok::Printf;
        let mut args = if is_terminator(&self.tok.tok) || matches!(self.tok.tok, Tok::Gt | Tok::Append | Tok::Pipe) {
            Vec::new()
        } else {
            self.expr_list(true)?
        };
        if args.len() == 1 && matches!(args[0], Expr::List(_)) {
            let Some(Expr::List(list)) = args.pop() else { unreachable!() };
            args = list;
        }
        if printf && args.is_empty() {
            return self.error();
        }
        let redirect = match self.tok.tok {
            Tok::Gt => {
                self.advance()?;
                Some(Redirect::File(self.concat()?))
            }
            Tok::Append => {
                self.advance()?;
                Some(Redirect::Append(self.concat()?))
            }
            Tok::Pipe => {
                self.advance()?;
                Some(Redirect::Pipe(self.concat()?))
            }
            _ => None,
        };
        self.takes_record |= args.is_empty();
        Ok(StmtKind::Print { args, printf, redirect })
    }

    /// Reads expressions with commas between them. @param no_gt: as for [`Self::expr`].
    fn expr_list(&mut self, no_gt: bool) -> Result<Vec<Expr>, ParseError> {
        let mut list = vec![self.expr(no_gt)?];
        let mut highest = self.height;
        while self.tok.tok == Tok::Comma {
            self.advance()?;
            self.opt_newlines()?;
            list.push(self.expr(no_gt)?);
            highest = highest.max(self.height);
        }
        self.height = highest;
        Ok(list)
    }

    /// Reads an expression. @param no_gt: whether it stands in `print`'s list, where `>` redirects.
    pub(super) fn expr(&mut self, no_gt: bool) -> Result<Expr, ParseError> {
        let e = self.nested(|p| p.assignment(no_gt))?;
        Ok(self.deep(e))
    }

    /// Does the work of [`Self::expr`]. @param no_gt: as there.
    fn assignment(&mut self, no_gt: bool) -> Result<Expr, ParseError> {
        let left = self.ternary(no_gt)?;
        let beside = self.height;
        let op = match self.tok.tok {
            Tok::Assign => None,
            Tok::AddAssign => Some(BinOp::Add),
            Tok::SubAssign => Some(BinOp::Sub),
            Tok::MulAssign => Some(BinOp::Mul),
            Tok::DivAssign => Some(BinOp::Div),
            Tok::ModAssign => Some(BinOp::Mod),
            Tok::PowAssign => Some(BinOp::Pow),
            _ => return Ok(left),
        };
        if !left.is_lvalue() {
            return self.error();
        }
        self.advance()?;
        let right = self.expr(no_gt)?;
        Ok(self.over(beside, Expr::Assign(op, Box::new(left), Box::new(right))))
    }

    /// Reads a `? :` or what may stand before its `?`. @param no_gt: as for [`Self::expr`].
    fn ternary(&mut self, no_gt: bool) -> Result<Expr, ParseError> {
        let cond = self.or(no_gt)?;
        let mut beside = self.height;
        if self.tok.tok != Tok::Question {
            return Ok(cond);
        }
        self.go_on()?;
        let yes = self.expr(no_gt)?;
        beside = beside.max(self.height);
        if self.tok.tok != Tok::Colon {
            return self.error();
        }
        self.go_on()?;
        let no = self.expr(no_gt)?;
        Ok(self.over(beside, Expr::Cond(Box::new(cond), Box::new(yes), Box::new(no))))
    }

    /// Reads operands of `||`. @param no_gt: as for [`Self::expr`].
    fn or(&mut self, no_gt: bool) -> Result<Expr, ParseError> {
        let mut left = self.and(no_gt)?;
        while self.tok.tok == Tok::Or {
            let beside = self.height;
            self.go_on()?;
            let right = self.and(no_gt)?;
            left = self.over(beside, Expr::Or(Box::new(left), Box::new(right)));
        }
        Ok(left)
    }

    /// Reads operands of `&&`. @param no_gt: as for [`Self::expr`].
    fn and(&mut self, no_gt: bool) -> Result<Expr, ParseError> {
        let mut left = self.in_expr(no_gt)?;
        while self.tok.tok == Tok::And {
            let beside = self.height;
            self.go_on()?;
            let right = self.in_expr(no_gt)?;
            left = self.over(beside, Expr::And(Box::new(left), Box::new(right)));
        }
        Ok(left)
    }

    /// Reads what may stand before `in`, and each `in` with its array. @param no_gt: as for [`Self::expr`].
    fn in_expr(&mut self, no_gt: bool) -> Result<Expr, ParseError> {
        let mut left = self.matching(no_gt)?;
        while self.tok.tok == Tok::In {
            self.advance()?;
            let Tok::Name { name, .. } = self.tok.tok.clone() else { return self.error() };
            self.advance()?;
            let array = self.var(&name)?;
            let keys = match left {
                Expr::List(list) => list,
                other => vec![other],
            };
            left = self.over(0, Expr::In(keys, array));
        }
        Ok(left)
    }

    /// Reads operands of `~` and `!~`. @param no_gt: as for [`Self::expr`].
    fn matching(&mut self, no_gt: bool) -> Result<Expr, ParseError> {
        let mut left = self.comparison(no_gt)?;
        loop {
            let negated = match self.tok.tok {
                Tok::Tilde => false,
                Tok::NoMatch => true,
                _ => return Ok(left),
            };
            let beside = self.height;
            self.advance()?;
            let right = self.comparison(no_gt)?;
            left = self.over(beside, Expr::Match(negated, Box::new(left), Box::new(right)));
        }
    }

    /// Reads one operand of a comparison, or both. @param no_gt: as for [`Self::expr`].
    fn comparison(&mut self, no_gt: bool) -> Result<Expr, ParseError> {
        let left = self.concat()?;
        let op = match self.tok.tok {
            Tok::Lt => CmpOp::Lt,
            Tok::Le => CmpOp::Le,
            Tok::Gt if !no_gt => CmpOp::Gt,
            Tok::Ge => CmpOp::Ge,
            Tok::Eq => CmpOp::Eq,
            Tok::Ne => CmpOp::Ne,
            _ => return Ok(left),
        };
        let beside = self.height;
        self.advance()?;
        let right = self.concat()?;
        Ok(self.over(beside, Expr::Cmp(op, Box::new(left), Box::new(right))))
    }

    /// Whether the current word can start an operand of concatenation
    /// (`-` and `+` there are subtraction and addition).
    fn starts_operand(&self) -> bool {
        matches!(
            self.tok.tok,
            Tok::Number(_)
                | Tok::Str(_)
                | Tok::Name { .. }
                | Tok::Builtin(_)
                | Tok::Dollar
                | Tok::Not
                | Tok::LParen
                | Tok::Incr
                | Tok::Decr
                | Tok::At
        )
    }

    /// Reads operands that stand side by side.
    fn concat(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.additive()?;
        loop {
            let beside = self.height;
            if self.tok.tok == Tok::Pipe {
                // `command | getline [var]`.
                let save = self.save();
                self.advance()?;
                if self.tok.tok == Tok::Getline {
                    self.advance()?;
                    self.takes_record = true;
                    let target = self.getline_target()?;
                    left = self.over(beside, Expr::Getline { source: Source::Command(Box::new(left)), target });
                    continue;
                }
                self.restore(save);
                return Ok(left);
            }
            if !self.starts_operand() {
                return Ok(left);
            }
            let right = self.additive()?;
            left = self.over(beside, Expr::Concat(Box::new(left), Box::new(right)));
        }
    }

    /// Reads operands of `+` and `-`.
    fn additive(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.multiplicative()?;
        loop {
            let op = match self.tok.tok {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => return Ok(left),
            };
            let beside = self.height;
            self.advance()?;
            let right = self.multiplicative()?;
            left = self.over(beside, Expr::Bin(op, Box::new(left), Box::new(right)));
        }
    }

    /// Reads operands of `*`, `/` and `%`.
    fn multiplicative(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.unary()?;
        loop {
            let op = match self.tok.tok {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                Tok::Percent => BinOp::Mod,
                _ => return Ok(left),
            };
            let beside = self.height;
            self.advance()?;
            let right = self.unary()?;
            left = self.over(beside, Expr::Bin(op, Box::new(left), Box::new(right)));
        }
    }

    /// Reads the operand of a sign, whose level it counts. @param read: reads it.
    fn signed(&mut self, read: fn(&mut Self) -> Result<Expr, ParseError>) -> Result<Box<Expr>, ParseError> {
        self.advance()?;
        let e = self.nested(read)?;
        let e = self.deep(e);
        self.height += 1;
        Ok(Box::new(e))
    }

    /// Reads an operand with the signs before it.
    fn unary(&mut self) -> Result<Expr, ParseError> {
        match self.tok.tok {
            Tok::Not => Ok(Expr::Not(self.signed(Self::unary)?)),
            Tok::Minus => Ok(Expr::Neg(self.signed(Self::unary)?)),
            Tok::Plus => Ok(Expr::Plus(self.signed(Self::unary)?)),
            _ => self.power(),
        }
    }

    /// Reads an operand with what it is raised to.
    fn power(&mut self) -> Result<Expr, ParseError> {
        let base = self.postfix()?;
        if self.tok.tok != Tok::Caret {
            return Ok(base);
        }
        let beside = self.height;
        self.advance()?;
        let exponent = self.nested(Self::unary_power)?;
        Ok(self.over(beside, Expr::Bin(BinOp::Pow, Box::new(base), Box::new(exponent))))
    }

    /// The right side of `^`: it may have a sign, and groups to the right.
    fn unary_power(&mut self) -> Result<Expr, ParseError> {
        match self.tok.tok {
            Tok::Minus => Ok(Expr::Neg(self.signed(Self::unary_power)?)),
            Tok::Plus => Ok(Expr::Plus(self.signed(Self::unary_power)?)),
            Tok::Not => Ok(Expr::Not(self.signed(Self::unary_power)?)),
            _ => self.power(),
        }
    }

    /// Reads what stands on its own, with a `++` or `--` after it.
    fn postfix(&mut self) -> Result<Expr, ParseError> {
        let e = self.primary()?;
        if e.is_lvalue() && matches!(self.tok.tok, Tok::Incr | Tok::Decr) {
            let delta = if self.advance()?.tok == Tok::Incr { 1.0 } else { -1.0 };
            return Ok(self.over(0, Expr::Incr { pre: false, delta, target: Box::new(e) }));
        }
        Ok(e)
    }

    /// The variable `getline` sets, if one follows.
    fn getline_target(&mut self) -> Result<Option<Box<Expr>>, ParseError> {
        match self.tok.tok {
            Tok::Dollar | Tok::Name { call: false, .. } => Ok(Some(Box::new(self.primary()?))),
            _ => {
                self.height = 0;
                Ok(None)
            }
        }
    }

    /// Reads a call's arguments, with their brackets.
    fn args(&mut self) -> Result<Vec<Expr>, ParseError> {
        self.expect(&Tok::LParen)?;
        if self.tok.tok == Tok::RParen {
            self.height = 0;
            self.advance()?;
            return Ok(Vec::new());
        }
        let list = self.expr_list(false)?;
        self.expect(&Tok::RParen)?;
        Ok(list)
    }

    /// Reads what stands on its own: a constant, a variable, a call, or something in brackets.
    fn primary(&mut self) -> Result<Expr, ParseError> {
        let at = self.tok.start;
        self.height = 0;
        match self.tok.tok.clone() {
            Tok::Number(n) => {
                self.advance()?;
                Ok(Expr::Num(n))
            }
            Tok::Str(s) => {
                self.advance()?;
                Ok(Expr::Str(s.into()))
            }
            Tok::Slash | Tok::DivAssign => {
                let w = self.lex.regex(at)?;
                let Tok::Regex(text) = w.tok else { unreachable!() };
                self.regexes.push(text);
                self.takes_record = true;
                self.tok = self.lex.next()?;
                Ok(Expr::Regex(self.regexes.len() - 1))
            }
            Tok::LParen => {
                self.advance()?;
                let list = self.expr_list(false)?;
                self.expect(&Tok::RParen)?;
                if list.len() > 1 {
                    if self.tok.tok != Tok::In
                        && !matches!(self.tok.tok, Tok::Gt | Tok::Append | Tok::Pipe)
                        && !is_terminator(&self.tok.tok)
                    {
                        return self.error();
                    }
                    return Ok(Expr::List(list));
                }
                let one = list.into_iter().next().expect("one");
                Ok(self.over(0, Expr::Group(Box::new(one))))
            }
            Tok::Incr | Tok::Decr => {
                let delta = if self.advance()?.tok == Tok::Incr { 1.0 } else { -1.0 };
                let target = self.nested(Self::primary)?;
                if !target.is_lvalue() {
                    return self.error();
                }
                Ok(self.over(0, Expr::Incr { pre: true, delta, target: Box::new(target) }))
            }
            Tok::Dollar => {
                self.advance()?;
                let index = match self.tok.tok {
                    Tok::Minus => Expr::Neg(self.signed(Self::primary)?),
                    Tok::Plus => Expr::Plus(self.signed(Self::primary)?),
                    Tok::Not => Expr::Not(self.signed(Self::primary)?),
                    _ => self.nested(Self::primary)?,
                };
                let index = self.deep(index);
                self.height += 1;
                self.takes_record = true;
                Ok(Expr::Field(Box::new(index)))
            }
            Tok::Not => Ok(Expr::Not(self.signed(Self::unary)?)),
            Tok::Minus => Ok(Expr::Neg(self.signed(Self::unary)?)),
            Tok::Name { name, call: true } => {
                if self.locals.as_ref().is_some_and(|locals| locals.contains_key(&name)) {
                    return Self::wrong(at, format!("attempt to use non-function `{name}' in function call"));
                }
                self.advance()?;
                let args = self.args()?;
                let slot = self.func_slot(&name, at);
                Ok(self.over(0, Expr::Call(slot, args)))
            }
            Tok::Name { name, call: false } => {
                self.advance()?;
                let var = self.var(&name)?;
                self.takes_record |= name == "NF";
                if self.tok.tok == Tok::LBracket {
                    self.advance()?;
                    let list = self.expr_list(false)?;
                    self.expect(&Tok::RBracket)?;
                    self.height += 1;
                    return Ok(Expr::Index(var, list));
                }
                Ok(Expr::Var(var))
            }
            Tok::Builtin(b) => {
                self.advance()?;
                self.takes_record |= matches!(b, Builtin::Length | Builtin::Sub | Builtin::Gsub | Builtin::Gensub);
                if self.tok.tok == Tok::LParen {
                    let args = self.args()?;
                    if !b.takes(args.len()) {
                        let message = format!("{} is invalid as number of arguments for {}", args.len(), self.name_at(at));
                        return Err(ParseError::Syntax { at: self.last, message });
                    }
                    return Ok(self.over(0, Expr::Builtin(b, args)));
                }
                if b == Builtin::Length {
                    return Ok(Expr::Builtin(b, Vec::new()));
                }
                self.error()
            }
            Tok::At => {
                self.advance()?;
                let Tok::Name { name, call: true } = self.tok.tok.clone() else { return self.error() };
                self.advance()?;
                let var = self.var(&name)?;
                let args = self.args()?;
                Ok(self.over(0, Expr::Indirect(var, args)))
            }
            Tok::Getline => {
                self.advance()?;
                self.takes_record = true;
                let target = self.getline_target()?;
                if self.tok.tok == Tok::Lt {
                    let beside = self.height;
                    self.advance()?;
                    let file = self.nested(Self::postfix)?;
                    return Ok(self.over(beside, Expr::Getline { source: Source::File(Box::new(file)), target }));
                }
                if matches!(self.context, Context::BeginFile | Context::EndFile) {
                    return Err(ParseError::Error { at, message: "non-redirected `getline' invalid inside `BEGINFILE' rule".into() });
                }
                Ok(Expr::Getline { source: Source::Main, target })
            }
            _ => self.error(),
        }
    }
}
