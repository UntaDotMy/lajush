//! Reading a program one command at a time, as bash does.

use std::collections::HashMap;
use std::io::BufRead;
use std::sync::Arc;

use crate::parser::{ParserOptions, peg};
use crate::plain;
use crate::source::{SourcePosition, SourceSpan};
use crate::tokenizer::{Subscripts, Token, TokenEndReason, Tokenizer, TokenizerError, Tokens};
use crate::{ParseError, ast};

/// How much text is kept after it has been parsed, before it's let go of all at once.
const PARSED_TEXT_KEPT: usize = 16 * 1024;

/// Reads the commands of a program one after another, no further ahead than it must.
///
/// So each can run before the next is read. What a command sets then applies to the ones after it
/// (the aliases, and options such as extended globbing), a syntax error comes after everything
/// before it has run, and nothing after an `exit` needs to be shell text at all.
pub struct ProgramReader<R> {
    source: Source<R>,
    /// Where the text goes on that hasn't been tokenized yet.
    at: SourcePosition,
    /// The tokens read, of which the first `next` have been parsed.
    tokens: Vec<Token>,
    next: usize,
    /// Which tokens come from the text of an alias.
    from_aliases: Vec<usize>,
    /// What the end of the text brought, once it has been reached.
    end: Option<Result<(), ParseError>>,
    /// Whether the text goes on after the error that ended the program.
    can_go_on: bool,
    unended_here_docs: Vec<ast::UnendedHereDocument>,
    options: ParserOptions,
    aliases: HashMap<String, String>,
    names: CommandNames,
    /// Where the lines start and end that the last command was read from.
    lines: std::ops::Range<usize>,
}

impl<R: BufRead> ProgramReader<R> {
    /// Creates a reader of a program.
    ///
    /// # Arguments
    ///
    /// * `text` - Gives the program's text.
    pub fn new(text: R) -> Self {
        Self {
            source: Source {
                inner: text,
                text: vec![],
                start: 0,
                read: 0,
                drops_returns: cfg!(windows),
            },
            at: SourcePosition {
                byte_offset: 0,
                line: 1,
                column: 1,
            },
            tokens: vec![],
            next: 0,
            from_aliases: vec![],
            end: None,
            can_go_on: false,
            unended_here_docs: vec![],
            options: ParserOptions::default(),
            aliases: HashMap::new(),
            names: CommandNames::default(),
            lines: 0..0,
        }
    }

    /// Returns the lines that were read for what [`Self::next_command`] returned last, from where
    /// those of the command before it end.
    pub fn lines(&self) -> &[u8] {
        let text = self.source.text.get(self.lines.start - self.source.start..);
        let text = text.unwrap_or_default();
        &text[..self.lines.len().min(text.len())]
    }

    /// Returns the number of the last line that was read.
    pub const fn last_line(&self) -> usize {
        let is_between_lines = self.at.column == 1 && self.at.line > 1;
        self.at.line - is_between_lines as usize
    }

    /// Returns the next complete command (the commands of one or more whole lines), as a program
    /// of its own; `None` at the end of the text, and after an error.
    ///
    /// # Arguments
    ///
    /// * `options` - The options to parse it with.
    /// * `aliases` - The aliases to substitute, if any.
    pub fn next_command(
        &mut self,
        options: &ParserOptions,
        aliases: Option<&HashMap<String, String>>,
    ) -> Option<Result<ast::Program, ParseError>> {
        self.lines.start = self.lines.end;
        self.apply(options, aliases);
        self.forget_parsed();
        if let Some(command) = self.read_plain_command() {
            self.lines.end = self.at.byte_offset;
            return Some(Ok(command));
        }
        let command = self.read_command();
        let end = match &command {
            Some(Ok(_)) => self.end_of_line(self.next),
            Some(Err(_)) => self.lines.end,
            None => self.source.end_of_line(),
        };
        self.lines.end = end.max(self.lines.start);
        command
    }

    /// Returns the here-documents that the end of the text cut short and that no command had, for
    /// an error that the end of the text brought.
    pub fn take_unended_here_docs(&mut self) -> Vec<ast::UnendedHereDocument> {
        std::mem::take(&mut self.unended_here_docs)
    }

    /// Returns where the text goes on after the line that a token is in, or that ends before it.
    ///
    /// # Arguments
    ///
    /// * `index` - The token's.
    fn end_of_line(&self, index: usize) -> usize {
        let from = index.saturating_sub(1);
        let Some(newline) = self.tokens[from..].iter().position(is_newline) else {
            return self.source.end_of_line();
        };
        // Where the text of an alias stands doesn't tell where the line does.
        let after = from + newline + 1..self.tokens.len();
        let token = after
            .filter(|index| !self.from_aliases.contains(index))
            .find_map(|index| self.tokens.get(index));
        match token {
            // What stands before the next token in its own line belongs to that line.
            Some(token) => {
                let start = token.location().start.byte_offset - self.source.start;
                let line = self.source.text[..start]
                    .iter()
                    .rposition(|&byte| byte == b'\n');
                self.source.start + line.map_or(0, |newline| newline + 1)
            }
            None => self.at.byte_offset,
        }
    }

    /// Reads the next command where it's a line that needs no grammar, and passes over the empty
    /// lines before it. Returns nothing where it isn't, with nothing of the line taken.
    fn read_plain_command(&mut self) -> Option<ast::Program> {
        let is_between_lines = self.aliases.is_empty()
            && self.end.is_none()
            && self.names.open == 0
            && self.tokens[self.next..].iter().all(is_newline);
        if !is_between_lines {
            return None;
        }
        loop {
            let end = self.source.line_from(self.at.byte_offset)?;
            let line = self.at.byte_offset - self.source.start..end - self.source.start;
            let read = plain::read(&self.source.text[line], &self.at, &self.options)?;
            self.next = self.tokens.len();
            self.at = SourcePosition {
                byte_offset: end + 1,
                line: self.at.line + 1,
                column: 1,
            };
            if let plain::Line::Commands(command) = read {
                return Some(ast::Program {
                    complete_commands: vec![command],
                    unended_here_docs: vec![],
                });
            }
        }
    }

    /// Reads and parses the next complete command.
    fn read_command(&mut self) -> Option<Result<ast::Program, ParseError>> {
        loop {
            while self.tokens.get(self.next).is_some_and(is_newline) {
                self.next += 1;
            }
            if self.next < self.tokens.len() {
                break;
            }
            match self.end.take() {
                None => self.read_line(),
                Some(Ok(())) => {
                    self.end = Some(Ok(()));
                    return None;
                }
                Some(Err(error)) => return Some(self.fail(error, self.source.end_of_line())),
            }
        }

        // How many tokens there were when the command was last parsed.
        let mut tried = 0;
        loop {
            // A command that isn't closed yet needs no parsing. As its words only seem to say so,
            // it's parsed all the same once it has got twice as long.
            let count = self.tokens.len() - self.next;
            if self.names.open > 0 && self.end.is_none() && count < tried * 2 {
                self.read_line();
                continue;
            }
            tried = count;
            let tokens = Tokens {
                tokens: &self.tokens[self.next..],
            };
            let grammar = || peg::token_parser::first_complete_command(&tokens, &self.options);
            let command = match Tokens::read(grammar) {
                Ok(command) => command,
                Err(error) => return Some(self.fail(error, self.source.end_of_line())),
            };
            match command {
                Ok((command, end)) if end < count || matches!(self.end, Some(Ok(()))) => {
                    self.next += end;
                    let is_last = self.tokens[self.next..].iter().all(is_newline);
                    let last_line = match self.tokens[..self.next].last() {
                        Some(token) if !is_last => token.location().end.line,
                        _ => usize::MAX,
                    };
                    let unended_here_docs = self
                        .unended_here_docs
                        .extract_if(.., |doc| doc.last_line <= last_line)
                        .collect();
                    return Some(Ok(ast::Program {
                        complete_commands: vec![command],
                        unended_here_docs,
                    }));
                }
                Err(error) if error.location < count => {
                    let end = self.end_of_line(self.next + error.location + 1);
                    // Bash reads no further than the error.
                    self.unended_here_docs.clear();
                    let mut error = crate::error::convert_peg_parse_error(&error, tokens.tokens);
                    self.show_line(&mut error);
                    let is_at_end = self.end.is_some();
                    let error = self.fail(error, end);
                    self.can_go_on = !is_at_end;
                    return Some(error);
                }
                // This is the start of a command.
                _ => (),
            }

            match self.end.take() {
                None => self.read_line(),
                // As in bash, the last line has an end, which can't stand everywhere.
                Some(Ok(())) if !self.tokens.last().is_some_and(is_newline) => {
                    self.end_last_line();
                    self.end = Some(Ok(()));
                }
                Some(Ok(())) => {
                    let end = self.source.end_of_line();
                    let line = self.end_position().line;
                    let mut error = crate::error::at_end(tokens.tokens, line);
                    self.show_line(&mut error);
                    return Some(self.fail(error, end));
                }
                Some(Err(error)) => return Some(self.fail(error, self.source.end_of_line())),
            }
        }
    }

    /// Returns where the text ends that has been read, in a line of its own.
    fn end_position(&self) -> SourcePosition {
        let from = self.at.byte_offset.saturating_sub(self.source.start);
        let rest = self.source.text.get(from..).unwrap_or_default();
        let newlines = rest.split(|&byte| byte == b'\n').count() - 1;
        let has_open_line = rest.last().is_some_and(|&byte| byte != b'\n');
        SourcePosition {
            byte_offset: self.source.start + self.source.text.len(),
            line: self.at.line + newlines + usize::from(has_open_line),
            column: 1,
        }
    }

    /// Adds the end of a line that the text ends without.
    fn end_last_line(&mut self) {
        let after = Arc::new(self.end_position());
        let at = Arc::new(SourcePosition {
            line: after.line.saturating_sub(1).max(1),
            ..(*after).clone()
        });
        let location = SourceSpan {
            start: Arc::clone(&at),
            end: at,
        };
        self.tokens.push(Token::Operator("\n".to_owned(), location));
    }

    /// Adds the line of the text that an error is in to the error.
    fn show_line(&self, error: &mut ParseError) {
        error.show_line(&self.source.text, self.source.start);
    }

    /// Goes on with the line after the one that an error was in, as an interactive shell does.
    pub fn go_on(&mut self) {
        if std::mem::take(&mut self.can_go_on) {
            self.end = None;
            self.names = CommandNames::default();
        }
    }

    /// Lets go of what has been read and not returned, and goes on with what comes next: whoever
    /// gives an interactive shell its commands began one and thought better of it.
    pub fn start_over(&mut self) {
        let text = &self.source.text;
        let before = self.at.byte_offset.saturating_sub(self.source.start);
        let rest = text.get(before..).unwrap_or_default();
        let lines = rest.split(|&byte| byte == b'\n').count() - 1;
        self.at = SourcePosition {
            byte_offset: self.source.start + text.len(),
            line: self.at.line + lines,
            column: 1,
        };
        self.source.read = self.at.byte_offset;
        self.lines = self.at.byte_offset..self.at.byte_offset;
        self.tokens.clear();
        self.next = 0;
        self.from_aliases.clear();
        self.unended_here_docs.clear();
        self.names = CommandNames::default();
        self.end = None;
        self.can_go_on = false;
    }

    /// Ends the program with an error.
    ///
    /// # Arguments
    ///
    /// * `error` - The error.
    /// * `end` - Where the lines end that it's in.
    fn fail(&mut self, error: ParseError, end: usize) -> Result<ast::Program, ParseError> {
        self.lines.end = end;
        self.next = self.tokens.len();
        self.end = Some(Ok(()));
        Err(error)
    }

    /// Sets the options and aliases to go on with. What was read ahead with others is read again.
    fn apply(&mut self, options: &ParserOptions, aliases: Option<&HashMap<String, String>>) {
        let has_same_aliases =
            aliases.map_or(self.aliases.is_empty(), |aliases| *aliases == self.aliases);
        if has_same_aliases && *options == self.options {
            return;
        }
        self.options = options.clone();
        self.aliases = aliases.cloned().unwrap_or_default();

        // The rest of an alias's text is in the tokens alone.
        if self.from_aliases.contains(&self.next) {
            return;
        }
        if let Some(token) = self.tokens.get(self.next) {
            self.at = (*token.location().start).clone();
        }
        self.tokens.truncate(self.next);
        self.from_aliases.clear();
        self.unended_here_docs.clear();
        self.names = CommandNames::default();
        self.end = None;
    }

    /// Lets go of the tokens and the text of the commands already returned.
    fn forget_parsed(&mut self) {
        if self.next > self.tokens.len() / 2 {
            self.tokens.drain(..self.next);
            let parsed = self.next;
            self.from_aliases.retain_mut(|index| {
                let is_ahead = *index >= parsed;
                *index = index.saturating_sub(parsed);
                is_ahead
            });
            self.next = 0;
        }
        let start = match self.tokens.get(self.next) {
            Some(token) => token.location().start.byte_offset,
            None => self.at.byte_offset,
        };
        self.source.forget(start.min(self.lines.start));
    }

    /// Returns the error that the text can't be read as tokens for.
    ///
    /// # Arguments
    ///
    /// * `inner` - What the tokenizer says.
    /// * `position` - Where it was by then.
    fn tokenizing_error(
        &self,
        inner: TokenizerError,
        position: Option<SourcePosition>,
    ) -> ParseError {
        let token = match &inner {
            TokenizerError::MissingHereTag(token) if token != "\n" => token.clone(),
            TokenizerError::MissingHereTag(_) | TokenizerError::MissingHereTagAtEndOfInput => {
                "newline".to_owned()
            }
            TokenizerError::UnterminatedCommandSubstitution => {
                let position = Some(self.end_position());
                return ParseError::Tokenizing { inner, position };
            }
            _ => {
                let mut error = ParseError::of_tokenizer(inner, position);
                self.show_line(&mut error);
                return error;
            }
        };
        let position = position.unwrap_or_default();
        let mut error = ParseError::UnexpectedToken(Box::new(crate::error::UnexpectedToken {
            token,
            end: position.byte_offset,
            position,
            line: None,
            in_test: None,
        }));
        self.show_line(&mut error);
        error
    }

    /// Reads the tokens of a line, or of more where a here-document or a quotation goes on. The
    /// lines after it may be for a command to read.
    fn read_line(&mut self) {
        self.source.read = self.at.byte_offset;
        let mut tokenizer = Tokenizer::new_at(
            &mut self.source,
            &self.options.tokenizer_options(),
            self.at.clone(),
        );
        tokenizer.check_substitutions(&self.options);
        loop {
            let read = next_token(&mut tokenizer, &self.aliases, &self.names);
            self.unended_here_docs
                .extend(tokenizer.take_unended_here_docs());
            let (token, is_last) = match read {
                Ok(read) => read,
                Err(inner) => {
                    let position = tokenizer.current_location();
                    self.end = Some(Err(self.tokenizing_error(inner, position)));
                    return;
                }
            };

            let ends_line = token.as_ref().is_some_and(|(token, _)| is_newline(token))
                && tokenizer.is_between_lines();
            if let Some((token, is_from_alias)) = token {
                if is_from_alias {
                    self.from_aliases.push(self.tokens.len());
                }
                self.names.pass(&token, self.tokens.last());
                self.tokens.push(token);
            }

            if is_last {
                self.end = Some(Ok(()));
                return;
            }
            if ends_line {
                if let Some(at) = tokenizer.current_location() {
                    self.at = at;
                }
                return;
            }
        }
    }
}

/// Reads all tokens there are.
///
/// # Arguments
///
/// * `tokenizer` - The tokenizer to read from.
/// * `names` - Where the text is.
pub(crate) fn read_tokens<R: ?Sized + BufRead>(
    tokenizer: &mut Tokenizer<'_, R>,
    mut names: CommandNames,
) -> Result<Vec<Token>, TokenizerError> {
    let mut tokens = vec![];
    loop {
        names.tell(tokenizer);
        let result = tokenizer.next_token()?;
        if let Some(token) = result.token {
            names.pass(&token, tokens.last());
            tokens.push(token);
        }
        if matches!(result.reason, TokenEndReason::EndOfInput) {
            return Ok(tokens);
        }
    }
}

/// Reads the next token that isn't the name of an alias to substitute.
///
/// # Arguments
///
/// * `tokenizer` - The tokenizer to read from.
/// * `aliases` - The aliases.
/// * `names` - Where the text is.
///
/// Returns the token, if there's one, and whether it comes from an alias; and whether it's the
/// last.
fn next_token<R: ?Sized + BufRead>(
    tokenizer: &mut Tokenizer<'_, R>,
    aliases: &HashMap<String, String>,
    names: &CommandNames,
) -> Result<(Option<(Token, bool)>, bool), TokenizerError> {
    loop {
        let is_next_to_alias = tokenizer.leave_aliases()?;
        let used: Vec<String> = tokenizer.aliases_in_use().map(str::to_owned).collect();
        names.tell(tokenizer);
        let result = tokenizer.next_token()?;
        let is_last = matches!(result.reason, TokenEndReason::EndOfInput);
        let Some(token) = result.token else {
            return Ok((None, is_last));
        };

        if let Token::Word(name, _) = &token
            && !used.contains(name)
            && names.is_next(is_next_to_alias)
            && let Some(value) = aliases.get(name)
        {
            tokenizer.read_alias(name, value, &result.reason)?;
            continue;
        }
        return Ok((Some((token, !used.is_empty())), is_last));
    }
}

fn is_newline(token: &Token) -> bool {
    matches!(token, Token::Operator(operator, _) if operator == "\n")
}

/// Whether two tokens touch.
fn are_adjacent(first: &Token, second: &Token) -> bool {
    first.location().end.byte_offset == second.location().start.byte_offset
}

/// Which part of a `case` command the text is in.
enum Case {
    /// Before `in`.
    Subject,
    /// In the patterns of an item.
    Patterns,
    /// In the commands of an item.
    Commands,
}

/// Follows a program's tokens to tell where the name of a command comes next: the only place where
/// an assignment can stand, and, but for the word after an alias whose text ends in a blank, where
/// aliases are substituted.
pub(crate) struct CommandNames {
    /// Whether the next word is a command's name, or a reserved word in its place.
    is_name_next: bool,
    /// The same before the last word, which may turn out to be the number of a descriptor.
    was_name_next: bool,
    /// How many words to pass over: the target of a redirection.
    targets: usize,
    /// How many parentheses are open in the arithmetic command, or in the array's elements, that
    /// the text is in, if any.
    parentheses: usize,
    /// Whether those are the parentheses of an array's elements.
    is_in_array: bool,
    /// Whether the text is in a `[[ … ]]`.
    is_in_test: bool,
    /// Whether the next word is a regular expression.
    is_regex_next: bool,
    /// The `case` commands the text is in.
    cases: Vec<Case>,
    /// How many compound commands have begun and not ended, but for those in parentheses.
    open: usize,
}

impl Default for CommandNames {
    fn default() -> Self {
        Self {
            is_name_next: true,
            was_name_next: true,
            targets: 0,
            parentheses: 0,
            is_in_array: false,
            is_in_test: false,
            is_regex_next: false,
            cases: vec![],
            open: 0,
        }
    }
}

impl CommandNames {
    /// Returns where a text is that is the value of a compound assignment.
    pub(crate) fn in_array() -> Self {
        Self {
            is_name_next: false,
            parentheses: 1,
            is_in_array: true,
            ..Self::default()
        }
    }

    /// Whether an alias can stand for the next word.
    ///
    /// # Arguments
    ///
    /// * `is_next_to_alias` - Whether the text of an alias ended in a blank right before.
    fn is_next(&self, is_next_to_alias: bool) -> bool {
        (self.is_name_next || is_next_to_alias)
            && self.targets == 0
            && self.parentheses == 0
            && !self.is_in_test
            && !matches!(self.cases.last(), Some(Case::Patterns))
    }

    /// Whether a `((…))` can come next: a command, or what's to be done before and after each turn of
    /// a `for`.
    fn can_be_arithmetic(&self) -> bool {
        self.targets == 0
            && self.parentheses == 0
            && !self.is_in_test
            && !matches!(self.cases.last(), Some(Case::Subject | Case::Patterns))
    }

    /// Where a subscript can stand in the next word.
    fn subscripts(&self) -> Subscripts {
        if self.is_in_array && self.parentheses > 0 {
            Subscripts::AtStart
        } else if self.is_next(false) {
            Subscripts::BehindName
        } else {
            Subscripts::None
        }
    }

    /// Tells a tokenizer what can come next.
    ///
    /// # Arguments
    ///
    /// * `tokenizer` - The tokenizer.
    fn tell<R: ?Sized + BufRead>(&self, tokenizer: &mut Tokenizer<'_, R>) {
        tokenizer.expect_subscripts(self.subscripts());
        tokenizer.expect_arithmetic(self.can_be_arithmetic());
        tokenizer.expect_regex(self.is_regex_next);
    }

    /// Goes on past a token.
    ///
    /// # Arguments
    ///
    /// * `token` - The token.
    /// * `last` - The one before it.
    fn pass(&mut self, token: &Token, last: Option<&Token>) {
        self.is_regex_next = self.is_in_test
            && matches!(token, Token::Word(word, _) if word == "=~")
            && matches!(last, Some(Token::Word(word, _)) if word != "[[");
        let touching = last.filter(|last| are_adjacent(last, token));
        match token {
            Token::Operator(operator, _) => self.pass_operator(operator, touching),
            Token::Word(word, _) => self.pass_word(word),
        }
    }

    fn pass_operator(&mut self, operator: &str, touching: Option<&Token>) {
        if self.parentheses > 0 {
            match operator {
                "(" => self.parentheses += 1,
                ")" => self.parentheses -= 1,
                _ => (),
            }
            return;
        }
        if self.is_in_test {
            return;
        }
        match operator {
            "(" => match touching {
                Some(Token::Operator(before, _)) if before == "(" => {
                    self.parentheses = 2;
                    self.is_in_array = false;
                }
                Some(Token::Word(before, _)) if before.ends_with('=') => {
                    self.parentheses = 1;
                    self.is_in_array = true;
                }
                _ => self.is_name_next = true,
            },
            ")" => {
                if let Some(case @ Case::Patterns) = self.cases.last_mut() {
                    *case = Case::Commands;
                }
                self.is_name_next = true;
            }
            ";;" | ";&" | ";;&" => {
                if let Some(case) = self.cases.last_mut() {
                    *case = Case::Patterns;
                }
            }
            "\n" | ";" | "&" | "&&" | "||" | "|" | "|&" => self.is_name_next = true,
            _ => {
                // A here-document's body and end come right after its tag.
                self.targets = if matches!(operator, "<<" | "<<-") {
                    3
                } else {
                    1
                };
                if let Some(Token::Word(number, _)) = touching
                    && number.bytes().all(|byte| byte.is_ascii_digit())
                {
                    self.is_name_next = self.was_name_next;
                }
            }
        }
    }

    fn pass_word(&mut self, word: &str) {
        if self.targets > 0 {
            self.targets -= 1;
            return;
        }
        if self.parentheses > 0 {
            return;
        }
        if self.is_in_test {
            self.is_in_test = word != "]]";
            return;
        }
        match self.cases.last_mut() {
            Some(case @ Case::Subject) => {
                if word == "in" {
                    *case = Case::Patterns;
                }
                return;
            }
            Some(Case::Patterns) => {
                if word == "esac" {
                    self.open = self.open.saturating_sub(1);
                    self.cases.pop();
                    self.is_name_next = true;
                }
                return;
            }
            _ => (),
        }

        self.was_name_next = self.is_name_next;
        if !self.is_name_next {
            return;
        }
        match word {
            "if" | "while" | "until" | "for" | "select" | "case" | "{" => self.open += 1,
            "fi" | "done" | "esac" | "}" => self.open = self.open.saturating_sub(1),
            _ => (),
        }
        match word {
            "!" | "{" | "}" | "do" | "done" | "elif" | "else" | "fi" | "if" | "then" | "time"
            | "-p" | "until" | "while" | "coproc" => (),
            "esac" => {
                self.cases.pop();
            }
            "case" => {
                self.cases.push(Case::Subject);
                self.is_name_next = false;
            }
            "[[" => {
                self.is_in_test = true;
                self.is_name_next = false;
            }
            _ => self.is_name_next = is_assignment(word),
        }
    }
}

/// Whether a word sets a variable: `name=…`, `name+=…` or `name[…]=…`.
fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let name = name.strip_suffix('+').unwrap_or(name);
    let name = name.split_once('[').map_or(name, |(name, _)| name);
    !name.is_empty()
        && !name.starts_with(|first: char| first.is_ascii_digit())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Text that can be read again from any place that hasn't been let go of.
struct Source<R> {
    inner: R,
    /// The text kept, which starts at the offset `start`, without its NUL bytes: as in bash, a
    /// program reads as if they weren't there.
    text: Vec<u8>,
    start: usize,
    /// The offset to read on from.
    read: usize,
    /// Whether carriage returns read as if they weren't there either, as in the bash of Git for
    /// Windows, where the lines of many a script end in one.
    drops_returns: bool,
}

impl<R> Source<R> {
    /// Returns where the line ends that has been read up to now.
    fn end_of_line(&self) -> usize {
        let last = self.read.saturating_sub(self.start + 1);
        let rest = self.text.get(last..).unwrap_or_default();
        let newline = rest.iter().position(|&byte| byte == b'\n');
        self.start + newline.map_or(self.text.len(), |count| last + count + 1)
    }

    /// Lets go of the text before an offset, now or later.
    fn forget(&mut self, before: usize) {
        let count = before.saturating_sub(self.start).min(self.text.len());
        if count > PARSED_TEXT_KEPT {
            self.text.drain(..count);
            self.start += count;
        }
    }
}

impl<R: BufRead> Source<R> {
    /// Reads up to the end of a line, and returns where that is; nothing if the text ends before,
    /// or can't be read.
    ///
    /// # Arguments
    ///
    /// * `start` - Where the line starts.
    fn line_from(&mut self, start: usize) -> Option<usize> {
        self.read = start;
        loop {
            let from = self.read;
            let more = self.fill_buf().ok().filter(|more| !more.is_empty())?;
            let newline = more.iter().position(|&byte| byte == b'\n');
            if let Some(newline) = newline {
                return Some(from + newline);
            }
            self.read = from + more.len();
        }
    }
}

impl<R: BufRead> std::io::Read for Source<R> {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        let count = self.fill_buf()?.read(into)?;
        self.consume(count);
        Ok(count)
    }
}

impl<R: BufRead> BufRead for Source<R> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        while self.read - self.start >= self.text.len() {
            let more = self.inner.fill_buf()?;
            if more.is_empty() {
                break;
            }
            let count = more.len();
            let dropped = if self.drops_returns { b'\r' } else { 0 };
            self.text
                .extend(more.iter().filter(|&&byte| byte != 0 && byte != dropped));
            self.inner.consume(count);
        }
        Ok(&self.text[self.read - self.start..])
    }

    fn consume(&mut self, count: usize) {
        self.read += count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads all of a text, substituting aliases; an error is the last item.
    fn read(text: &str, aliases: &[(&str, &str)]) -> Vec<String> {
        let aliases = aliases
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let options = ParserOptions {
            is_all_input: true,
            ..ParserOptions::default()
        };
        let mut reader = ProgramReader::new(text.as_bytes());
        std::iter::from_fn(|| reader.next_command(&options, Some(&aliases)))
            .map(|read| match read {
                Ok(program) => program.to_string(),
                Err(error) => format!("error: {error}"),
            })
            .collect()
    }

    #[test]
    fn carriage_returns_are_part_of_a_program_except_on_windows() {
        let text = "a 'b\r\nc'\r\nif d\r\nthen e\rf \\\r\n g; fi\r\ncat <<X\r\nh\r\nX\r\n";
        let plain = text.replace('\r', "");
        let options = ParserOptions::default();
        for drops_returns in [true, false] {
            let mut reader = ProgramReader::new(text.as_bytes());
            reader.source.drops_returns = drops_returns;
            let mut expected = ProgramReader::new(plain.as_bytes());
            let programs = [&mut reader, &mut expected].map(|reader| {
                std::iter::from_fn(|| reader.next_command(&options, None))
                    .map(|read| read.map_or_else(|e| e.to_string(), |program| program.to_string()))
                    .collect::<Vec<_>>()
            });
            assert_eq!(programs[0] == programs[1], drops_returns, "{programs:?}");
        }
    }

    #[test]
    fn commands_come_one_at_a_time() {
        for (text, commands) in [
            ("", &[][..]),
            ("\n\n# only a comment", &[]),
            ("a; b\nc", &["a; b", "c"]),
            ("a &&\nb\n\nc |\nd\n", &["a && b", "c | d"]),
            ("f()\n{\na\n}\nf", &["function f () \n{ \n    a\n}", "f"]),
            ("cat <<X; b\nif\nX\nc", &["cat <<X\nif\nX\n b", "c"]),
        ] {
            assert_eq!(read(text, &[]), commands, "{text}");
        }
    }

    /// What the lines of a test are put together from.
    const PIECES: &[&str] = &[
        "echo",
        "a",
        "if",
        "}",
        "time",
        "x=1",
        "a+=b",
        "$x",
        "\"$x y\"",
        "'q s'",
        "\\;",
        "[",
        "]",
        "a[1]",
        "${x}",
        "${#x}",
        "${a[0]:-b}",
        "\"${x%.*}\"",
        "$?",
        "$",
        "$$",
        ";",
        "&&",
        "||",
        "|",
        "#c",
        " ",
        "\t",
        "  ",
        "*.txt",
        "~/a",
        "-n",
        "=",
        "!",
        "{a,b}",
        "\"\\\"\"",
        "1",
        "a#b",
        "%s",
        "''",
        "\"\"",
        "&",
        ">f",
        "$(",
        "\\",
        "[[",
        "é",
    ];

    /// Lines that need no grammar are read as it reads them, by the same trees, places included.
    #[test]
    fn plain_lines_are_what_the_grammar_makes_of_them() {
        let options = ParserOptions::default();
        let start = SourcePosition {
            byte_offset: 0,
            line: 1,
            column: 1,
        };
        // Two texts that differ are told by the line.
        let check = |line: &str| {
            let plain = plain::read(line.as_bytes(), &start, &options)?;
            let mut reader = ProgramReader::new(line.as_bytes());
            let by_grammar = match reader.read_command() {
                None => None,
                Some(Ok(mut program)) => program.complete_commands.pop(),
                Some(Err(error)) => return Some(format!("{line:?} is wrong: {error:?}")),
            };
            let plain = match plain {
                plain::Line::Empty => None,
                plain::Line::Commands(commands) => Some(commands),
            };
            (plain != by_grammar).then(|| format!("{line:?}: {plain:?} != {by_grammar:?}"))
        };
        // Every line of up to three pieces, and longer ones that a simple sequence of numbers picks.
        let mut lines: Vec<String> = PIECES.iter().map(|&piece| piece.to_owned()).collect();
        for first in PIECES {
            for second in PIECES {
                lines.push(format!("{first}{second}"));
                lines.push(format!("{first} {second}"));
                for third in PIECES {
                    lines.push(format!("{first} {second}{third}"));
                }
            }
        }
        let mut number = 1_u64;
        for _ in 0..20_000 {
            let mut line = String::new();
            for _ in 0..12 {
                number = number
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let piece = usize::try_from(number >> 33).unwrap_or(0) % PIECES.len();
                line.push_str(PIECES[piece]);
                line.push_str(if number >> 60 < 9 { " " } else { "" });
            }
            lines.push(line);
        }
        let wrong: Vec<String> = lines
            .iter()
            .filter_map(|line| check(line))
            .take(5)
            .collect();
        assert_eq!(wrong, Vec::<String>::new());
        let plain = lines
            .iter()
            .filter(|line| plain::read(line.as_bytes(), &start, &options).is_some());
        assert!(plain.count() > 10_000);
    }

    #[test]
    fn a_command_has_its_lines() {
        for (text, lines) in [
            ("a; b\nc", &["a; b\n", "c"][..]),
            ("# x\n\na &&\nb\n\nc\n", &["# x\n\na &&\nb\n", "\nc\n"]),
            (
                "cat <<X; b\nif\nX\nc \\\nd",
                &["cat <<X; b\nif\nX\n", "c \\\nd"],
            ),
            ("a\n)(\nb", &["a\n", ")(\n"]),
            ("a\nb 'c\n\nd", &["a\n", "b 'c\n\nd"]),
            ("if a\nb; }\nc", &["if a\nb; }\n"]),
        ] {
            let mut reader = ProgramReader::new(text.as_bytes());
            let read = std::iter::from_fn(|| {
                let _ = reader.next_command(&ParserOptions::default(), None)?;
                Some(String::from_utf8_lossy(reader.lines()).into_owned())
            });
            assert_eq!(read.collect::<Vec<_>>(), lines, "{text}");
        }
    }

    #[test]
    fn what_comes_before_an_error_is_read() {
        for (text, commands) in [
            (
                "a\n)(\nb",
                &["a", "error: syntax error near unexpected token `)'\n`)('"][..],
            ),
            (
                "a; )(",
                &["error: syntax error near unexpected token `)'\n`a; )('"],
            ),
            (
                "a\nif b; then c",
                &["a", "error: syntax error: unexpected end of file"],
            ),
            (
                "a\nb 'c",
                &["a", "error: unexpected EOF while looking for matching `''"],
            ),
        ] {
            assert_eq!(read(text, &[]), commands, "{text}");
        }
    }

    #[test]
    fn a_long_command_is_read_whole() {
        let body = "x\n".repeat(5_000);
        let text = format!("{{\n{body}}}\nlast\n");
        let commands = read(&text, &[]);
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].matches('x').count(), 5_000);
        assert_eq!(commands[1], "last");
    }

    #[test]
    fn aliases_are_substituted_where_a_command_starts() {
        let aliases = &[
            ("g", "echo hi"),
            ("two", "a; b"),
            ("sudo", "sudo "),
            ("ls", "ls -F"),
            ("loop1", "loop2 x"),
            ("loop2", "loop1 y"),
            ("begin", "{"),
            ("end", "}"),
            ("none", ""),
        ];
        for (text, command) in [
            ("g there", "echo hi there"),
            ("g>x", "echo hi >x"),
            ("echo g", "echo g"),
            ("X=1 g", "X=1 echo hi"),
            (">x g", ">x echo hi"),
            ("2>x g", "2>x echo hi"),
            ("a | g && g", "a | echo hi && echo hi"),
            ("two c", "a; b c"),
            ("sudo g", "sudo echo hi"),
            ("sudo x g", "sudo x g"),
            ("ls ls", "ls -F ls"),
            ("loop1", "loop1 y x"),
            ("begin g; end", "{ \n    echo hi\n}"),
            ("none g", "echo hi"),
            ("\\g", "\\g"),
            ("'g'", "'g'"),
            ("a=(g g)", "a=(g g)"),
            ("[[ g && g ]]", "[[ g && g ]]"),
            ("((g))", "((g))"),
            (
                "for g in g; do g; done",
                "for g in g; do\n    echo hi\ndone",
            ),
            ("if g; then g; fi", "if echo hi; then\n    echo hi\nfi"),
            ("cat <<g | g\ng\ng", "cat <<g | echo hi\ng\necho hi"),
        ] {
            assert_eq!(read(text, aliases), read(command, &[]), "{text}");
        }
        let case = read("case g in g) g;; (g) g;; esac; g", aliases).join("\n");
        assert_eq!(case.matches("echo hi").count(), 3, "{case}");
    }

    #[test]
    fn options_and_aliases_apply_from_the_next_command_on() {
        let mut options = ParserOptions {
            enable_extended_globbing: false,
            ..ParserOptions::default()
        };
        let mut reader = ProgramReader::new(&b"a\necho !(b)\ng\ng\n"[..]);
        // @param options: what to read it with; @param aliases: what to substitute.
        let mut next = |options: &ParserOptions, aliases: Option<&HashMap<String, String>>| {
            reader
                .next_command(options, aliases)
                .map(|read| read.map(|program| program.to_string()).ok())
        };

        assert_eq!(next(&options, None), Some(Some("a".into())));
        options.enable_extended_globbing = true;
        assert_eq!(next(&options, None), Some(Some("echo !(b)".into())));
        assert_eq!(next(&options, None), Some(Some("g".into())));
        let aliases = HashMap::from([("g".to_owned(), "echo\nc\n".to_owned())]);
        assert_eq!(next(&options, Some(&aliases)), Some(Some("echo".into())));
        assert_eq!(next(&options, None), Some(Some("c".into())));
        assert_eq!(next(&options, None), None);
    }
}
