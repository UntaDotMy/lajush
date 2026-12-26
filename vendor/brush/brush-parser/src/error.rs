use crate::{SourcePosition, Token, tokenizer};

/// Represents an error that occurred while parsing tokens.
#[derive(thiserror::Error, Debug)]
#[non_exhaustive]
pub enum ParseError {
    /// A token stands where it can't.
    #[error("{}", .0.text())]
    UnexpectedToken(Box<UnexpectedToken>),

    /// The input ends within a command.
    #[error("{}syntax error: unexpected end of file", .in_test.as_ref().map_or(String::new(), InTest::first_line))]
    UnexpectedEnd {
        /// The line that would come next.
        line: usize,
        /// What the `[[ … ]]` lacks that it ends within, if it does.
        in_test: Option<InTest>,
    },

    /// An error occurred while tokenizing the input stream.
    #[error("{inner}")]
    Tokenizing {
        /// The inner error.
        inner: tokenizer::TokenizerError,
        /// Optionally provides the position of the error.
        position: Option<SourcePosition>,
    },

    /// An error among the elements of an array. A program goes on with the line after it.
    #[error(transparent)]
    InArray(Box<Self>),

    /// An error in the command of a `$(…)`. It ends a shell that isn't interactive.
    #[error(transparent)]
    InSubstitution(Box<Self>),

    /// The `((…))` of a `for` has less than three expressions, or more.
    #[error("syntax error: {what}\nsyntax error: `(({header}))'")]
    ArithmeticFor {
        /// What's wrong with it.
        what: &'static str,
        /// What stands in its parentheses.
        header: String,
        /// The line it's in.
        line: usize,
    },

    /// More nests in the input than there can be room for.
    #[error("syntax error: nested too deeply")]
    TooDeep,
}

impl ParseError {
    /// Returns the error that an input can't be read as tokens for.
    ///
    /// # Arguments
    ///
    /// * `inner` - What the tokenizer says.
    /// * `position` - Where it was by then.
    pub(crate) fn of_tokenizer(
        inner: tokenizer::TokenizerError,
        position: Option<SourcePosition>,
    ) -> Self {
        match inner {
            tokenizer::TokenizerError::InSubstitution(error) => *error,
            inner => Self::Tokenizing { inner, position },
        }
    }

    /// Returns the line that the error is in, as bash counts it, if there's one.
    pub fn line(&self) -> Option<usize> {
        match self {
            Self::UnexpectedToken(unexpected) => Some(unexpected.position.line),
            Self::UnexpectedEnd { line, .. } | Self::ArithmeticFor { line, .. } => Some(*line),
            Self::Tokenizing { inner, position } => inner
                .start()
                .or(position.as_ref())
                .map(|position| position.line),
            Self::InArray(error) | Self::InSubstitution(error) => error.line(),
            Self::TooDeep => None,
        }
    }

    /// Returns what bash says of the error, line by line, each with the line of the input that it's
    /// about, if there's one.
    pub fn messages(&self) -> Vec<(Option<usize>, String)> {
        let in_test = match self {
            Self::InArray(error) | Self::InSubstitution(error) => return error.messages(),
            Self::UnexpectedToken(unexpected) => unexpected.in_test.as_ref(),
            Self::UnexpectedEnd { in_test, .. } => in_test.as_ref(),
            _ => None,
        };
        let line = self.line();
        let text = self.to_string();
        let count = text.lines().count();
        let mut messages: Vec<_> = text.lines().map(|text| (line, text.to_owned())).collect();
        if let Some(in_test) = in_test
            && in_test.message.is_some()
            && count > 1
        {
            messages[0].0 = Some(in_test.line);
        }
        messages
    }

    /// Adds the line of the input that the error is in to it, if it's to show it.
    ///
    /// # Arguments
    ///
    /// * `text` - The input, or the part of it that has the error.
    /// * `start` - Where that part starts.
    pub(crate) fn show_line(&mut self, text: &[u8], start: usize) {
        let unexpected = match self {
            Self::InArray(error) | Self::InSubstitution(error) => {
                return error.show_line(text, start);
            }
            Self::UnexpectedToken(unexpected) => unexpected,
            _ => return,
        };
        let at = unexpected.position.byte_offset;
        let at = at.saturating_sub(start).min(text.len());
        let is_newline = |&byte: &u8| byte == b'\n';
        let from = text[..at].iter().rposition(is_newline);
        let from = from.map_or(0, |newline| newline + 1);
        let end = text[at..].iter().position(is_newline);
        let end = end.map_or(text.len(), |newline| at + newline);
        let line = String::from_utf8_lossy(&text[from..end]).into_owned();
        if unexpected.in_test.is_some() {
            let read = unexpected.end.saturating_sub(start).saturating_sub(from);
            if let Some(token) = last_token(&line, read) {
                unexpected.token = token;
            }
        }
        unexpected.line = Some(line);
    }

    /// Has the error be in an input that has the one that was parsed as a part.
    ///
    /// # Arguments
    ///
    /// * `start` - Where the part starts.
    pub(crate) fn moved(mut self, start: &SourcePosition) -> Self {
        let moved = |position: &SourcePosition| SourcePosition {
            byte_offset: position.byte_offset + start.byte_offset,
            line: position.line + start.line - 1,
            column: position.column,
        };
        match &mut self {
            Self::InArray(error) | Self::InSubstitution(error) => {
                let inner = std::mem::replace(&mut **error, Self::TooDeep);
                **error = inner.moved(start);
            }
            Self::UnexpectedToken(unexpected) => {
                unexpected.position = moved(&unexpected.position);
                unexpected.end += start.byte_offset;
                if let Some(in_test) = &mut unexpected.in_test {
                    in_test.line += start.line - 1;
                }
            }
            Self::UnexpectedEnd { line, .. } | Self::ArithmeticFor { line, .. } => {
                *line += start.line - 1;
            }
            Self::Tokenizing { inner, position } => {
                *position = inner.start().or(position.as_ref()).map(moved);
            }
            Self::TooDeep => (),
        }
        self
    }
}

/// Returns the part of a line that bash takes for the last token read of it, as it does.
///
/// # Arguments
///
/// * `line` - The line.
/// * `read` - How much of it was read.
fn last_token(line: &str, read: usize) -> Option<String> {
    let is_blank = |&byte: &u8| matches!(byte, b' ' | b'\t' | b'\n');
    let line = line.as_bytes();
    let read = &line[..line.len().min(read + 1)];
    let end = read.iter().rposition(|byte| !is_blank(byte)).unwrap_or(0);
    let is_delimiter = |byte: &u8| is_blank(byte) || matches!(byte, b';' | b'|' | b'&');
    let start = line.get(..=end)?.iter().rposition(is_delimiter);
    let start = start.map_or(0, |at| if is_blank(&line[at]) { at + 1 } else { at });
    Some(String::from_utf8_lossy(&line[start..=end]).into_owned())
}

/// What's wrong in a `[[ … ]]`.
#[derive(Debug)]
pub struct InTest {
    /// What bash says before it says where the error is, if anything.
    message: Option<String>,
    /// The line that this is about.
    line: usize,
}

impl InTest {
    fn first_line(&self) -> String {
        let message = self.message.as_ref();
        message.map_or_else(String::new, |message| format!("{message}\n"))
    }
}

/// A token that can't stand where it does.
#[derive(Debug)]
pub struct UnexpectedToken {
    /// The token.
    pub token: String,
    /// Where it starts.
    pub position: SourcePosition,
    /// How much of the input comes before its end, in bytes.
    pub end: usize,
    /// The line of the input that it's in, if it's known.
    pub line: Option<String>,
    /// What's wrong in the `[[ … ]]` that it's in, if it's in one.
    pub in_test: Option<InTest>,
}

impl UnexpectedToken {
    /// Creates one of a token.
    ///
    /// # Arguments
    ///
    /// * `token` - The token.
    /// * `in_test` - What's wrong in the test that it's in, if it's in one.
    fn new(token: &Token, in_test: Option<InTest>) -> Self {
        Self {
            token: name(token).to_owned(),
            position: (*token.location().start).clone(),
            end: token.location().end.byte_offset,
            line: None,
            in_test,
        }
    }

    /// What bash says of it, in one or more lines, of which the last one shows the input's.
    fn text(&self) -> String {
        let token = &self.token;
        let mut text = self.in_test.as_ref().map_or_else(
            || format!("syntax error near unexpected token `{token}'"),
            |in_test| format!("{}syntax error near `{token}'", in_test.first_line()),
        );
        if let Some(line) = &self.line {
            text.push_str("\n`");
            text.push_str(line);
            text.push('\'');
        }
        text
    }
}

#[cfg(feature = "diagnostics")]
#[allow(clippy::cast_sign_loss)]
#[allow(unused)] // Workaround unused warnings in nightly versions of the compiler
pub mod miette {
    use super::ParseError;
    use miette::SourceOffset;

    impl ParseError {
        /// Convert the original error to one miette can pretty print
        pub fn to_pretty_error(self, input: impl Into<String>) -> PrettyError {
            let input = input.into();
            let location = match self {
                Self::UnexpectedToken(ref unexpected) => Some(SourceOffset::from_location(
                    &input,
                    unexpected.position.line,
                    unexpected.position.column,
                )),
                Self::Tokenizing { ref position, .. } => position
                    .as_ref()
                    .map(|p| SourceOffset::from_location(&input, p.line, p.column)),
                Self::InArray(error) | Self::InSubstitution(error) => {
                    return error.to_pretty_error(input);
                }
                Self::UnexpectedEnd { .. } | Self::ArithmeticFor { .. } | Self::TooDeep => {
                    Some(SourceOffset::from_location(&input, usize::MAX, usize::MAX))
                }
            };

            PrettyError {
                cause: self,
                input,
                location,
            }
        }
    }

    /// Represents an error that occurred while parsing tokens.
    #[derive(thiserror::Error, Debug, miette::Diagnostic)]
    #[error("Cannot parse the input script")]
    pub struct PrettyError {
        cause: ParseError,
        #[source_code]
        input: String,
        #[label("{cause}")]
        location: Option<SourceOffset>,
    }
}

/// Represents a parsing error with its location information
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct ParseErrorLocation {
    #[from]
    inner: peg::error::ParseError<peg::str::LineCol>,
}

/// Represents an error that occurred while parsing a word.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum WordParseError {
    /// An error occurred while parsing an arithmetic expression.
    #[error("failed to parse arithmetic expression")]
    ArithmeticExpression(ParseErrorLocation),

    /// An error occurred while parsing a shell pattern.
    #[error("failed to parse pattern")]
    Pattern(ParseErrorLocation),

    /// An error occurred while parsing a prompt string.
    #[error("failed to parse prompt string")]
    Prompt(ParseErrorLocation),

    /// An error occurred while parsing a parameter.
    #[error("failed to parse parameter '{0}'")]
    Parameter(String, ParseErrorLocation),

    /// An error occurred while parsing for brace expansion.
    #[error("failed to parse for brace expansion: '{0}'")]
    BraceExpansion(String, ParseErrorLocation),

    /// An error occurred while parsing a word.
    #[error("failed to parse word '{0}'")]
    Word(String, ParseErrorLocation),

    /// More nests in the text than there can be room for.
    #[error("nested too deeply")]
    TooDeep,
}

/// Represents an error that occurred while parsing a (non-extended) test command.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TestCommandParseError {
    /// It's no test.
    #[error("{0}")]
    Syntax(String),

    /// More nests in it than there can be room for.
    #[error("nested too deeply")]
    TooDeep,
}

/// Represents an error that occurred while parsing a key-binding specification.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BindingParseError {
    /// An unknown error occurred while parsing a key-binding specification.
    #[error("unknown error while parsing key-binding: '{0}'")]
    Unknown(String),

    /// A key code was missing from the key-binding specification.
    #[error("missing key code in key-binding")]
    MissingKeyCode,
}

pub(crate) fn convert_peg_parse_error(
    err: &peg::error::ParseError<usize>,
    tokens: &[Token],
) -> ParseError {
    if let Some(token) = tokens.get(err.location) {
        return in_context(tokens, err.location, 0).unwrap_or_else(|| unexpected(token));
    }
    let end = tokens.last().map(|token| &token.location().end);
    let line = end.map_or(1, |end| end.line + usize::from(end.column > 1));
    at_end(tokens, line)
}

/// Returns the error of a token that can't stand where it does.
pub(crate) fn unexpected(token: &Token) -> ParseError {
    ParseError::UnexpectedToken(Box::new(UnexpectedToken::new(token, None)))
}

/// Returns the error of an input that ends too early.
///
/// # Arguments
///
/// * `tokens` - Its tokens, from where a command starts.
/// * `line` - The line that would come next.
pub(crate) fn at_end(tokens: &[Token], line: usize) -> ParseError {
    in_context(tokens, tokens.len(), line).unwrap_or(ParseError::UnexpectedEnd {
        line,
        in_test: None,
    })
}

/// Returns an error in what has errors of its own: a `[[ … ]]`, an array, or a `((…))`.
///
/// # Arguments
///
/// * `tokens` - Those of the input.
/// * `index` - The one that can't stand where it does, or the end.
/// * `end_line` - The line that would come after them.
fn in_context(tokens: &[Token], index: usize, end_line: usize) -> Option<ParseError> {
    if let Some(error) = in_arithmetic_for(&tokens[..index]) {
        return Some(error);
    }
    if let Some((at, in_test)) = conditional::explain(tokens, index, end_line) {
        let in_test = Some(in_test);
        return Some(match tokens.get(at) {
            Some(token) => {
                ParseError::UnexpectedToken(Box::new(UnexpectedToken::new(token, in_test)))
            }
            None => ParseError::UnexpectedEnd {
                line: end_line,
                in_test,
            },
        });
    }
    let unended = |start: &Token| ParseError::Tokenizing {
        inner: tokenizer::TokenizerError::UnterminatedExpansion(
            ')',
            (*start.location().start).clone(),
        ),
        position: None,
    };
    if let Some(open) = open_array(&tokens[..index]) {
        let error = match tokens.get(index) {
            Some(token) => unexpected(token),
            None => unended(&tokens[open]),
        };
        return Some(ParseError::InArray(Box::new(error)));
    }
    if index < tokens.len() {
        return None;
    }
    open_arithmetic(tokens).map(|open| unended(&tokens[open]))
}

/// Returns what's wrong with the last `for ((…))` in some tokens, if there's one.
fn in_arithmetic_for(tokens: &[Token]) -> Option<ParseError> {
    let is_for = |&at: &usize| tokens[at].to_str() == "for" && starts_command(tokens, at);
    let at = (0..tokens.len()).rev().find(is_for)?;
    let [first, second, header, ..] = &tokens[at + 1..] else {
        return None;
    };
    if first.to_str() != "(" || second.to_str() != "(" || !are_touching(first, second) {
        return None;
    }
    let header = match header {
        Token::Word(header, _) => header.as_str(),
        Token::Operator(..) => "",
    };
    let what = match split_arithmetic(header).len() {
        3 => return None,
        0..3 => "arithmetic expression required",
        _ => "`;' unexpected",
    };
    Some(ParseError::ArithmeticFor {
        what,
        header: header.to_owned(),
        line: second.location().start.line,
    })
}

/// Splits what stands in the parentheses of a `for ((…))` at each `;`.
///
/// # Arguments
///
/// * `header` - It.
pub(crate) fn split_arithmetic(header: &str) -> Vec<&str> {
    let mut ends = vec![];
    let mut depth = 0_usize;
    let mut quote = None;
    let mut chars = header.char_indices();
    while let Some((at, c)) = chars.next() {
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') | (Some('`'), '`') => quote = None,
            (Some('"' | '`') | None, '\\') => {
                chars.next();
            }
            (Some(_), _) => (),
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, '(' | '{') => depth += 1,
            (None, ')' | '}') => depth = depth.saturating_sub(1),
            (None, ';') if depth == 0 => ends.push(at),
            (None, _) => (),
        }
    }
    let mut parts = vec![];
    let mut rest = header;
    for end in ends.into_iter().rev() {
        let (before, part) = rest.split_at(end);
        parts.push(part.strip_prefix(';').unwrap_or(part));
        rest = before;
    }
    parts.push(rest);
    parts.reverse();
    parts
}

/// Returns the parenthesis that opens the array that some tokens end in the elements of.
fn open_array(tokens: &[Token]) -> Option<usize> {
    let is_operator = |token: &Token| matches!(token, Token::Operator(text, _) if text != "\n");
    let open = tokens.iter().rposition(is_operator)?;
    let name = tokens.get(open.checked_sub(1)?)?;
    let is_array = tokens[open].to_str() == "("
        && matches!(name, Token::Word(name, _) if is_array_name(name))
        && are_touching(name, &tokens[open]);
    is_array.then_some(open)
}

/// Returns the first parenthesis of the `((…))` that some tokens end in.
fn open_arithmetic(tokens: &[Token]) -> Option<usize> {
    let is_open = |token: &Token| matches!(token, Token::Operator(text, _) if text == "(");
    let is_close = |token: &Token| matches!(token, Token::Operator(text, _) if text == ")");
    let mut at = 0;
    while at + 1 < tokens.len() {
        let is_start = is_open(&tokens[at])
            && is_open(&tokens[at + 1])
            && are_touching(&tokens[at], &tokens[at + 1])
            && starts_command(tokens, at);
        if !is_start {
            at += 1;
            continue;
        }
        let mut depth = 1_usize;
        let rest = tokens[at + 2..].iter().position(|token| {
            depth += usize::from(is_open(token));
            depth -= usize::from(is_close(token));
            depth == 0
        });
        match rest {
            Some(rest) => at += rest + 3,
            None => return Some(at),
        }
    }
    None
}

/// Whether two tokens touch.
fn are_touching(first: &Token, second: &Token) -> bool {
    first.location().end.byte_offset == second.location().start.byte_offset
}

/// Whether a word is the start of an assignment to an array, without its elements.
pub(crate) fn is_array_name(word: &str) -> bool {
    word.strip_suffix('=')
        .is_some_and(|name| is_variable(name.strip_suffix('+').unwrap_or(name)))
}

/// Whether a word is an assignment as far as its beginning tells.
pub(crate) fn begins_assignment(word: &str) -> bool {
    word.split_once('=')
        .is_some_and(|(name, _)| is_variable(name.strip_suffix('+').unwrap_or(name)))
}

/// Whether a text names a variable, or an element of one.
fn is_variable(name: &str) -> bool {
    let is_part = |c: char| c == '_' || c.is_ascii_alphanumeric();
    let (name, subscript) = name.split_at(name.find('[').unwrap_or(name.len()));
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(is_part)
        && (subscript.is_empty() || subscript.ends_with(']'))
}

/// Whether a command can start with a token.
///
/// # Arguments
///
/// * `tokens` - Those of the input.
/// * `index` - The token.
fn starts_command(tokens: &[Token], index: usize) -> bool {
    match index.checked_sub(1).and_then(|before| tokens.get(before)) {
        None => true,
        Some(Token::Operator(operator, _)) => !operator.contains(['<', '>']),
        Some(Token::Word(word, _)) => matches!(
            word.as_str(),
            "if" | "then" | "else" | "elif" | "while" | "until" | "do" | "!" | "{" | "time"
        ),
    }
}

/// Returns a token as an error shows it.
fn name(token: &Token) -> &str {
    match token.to_str() {
        "\n" => "newline",
        text => text,
    }
}

/// What's wrong within `[[ … ]]`, in bash's words.
mod conditional {
    use super::{InTest, name, starts_command};
    use crate::Token;

    /// Returns what a `[[ … ]]` has wrong, and at which token, if it's the one that an input fails
    /// in.
    ///
    /// # Arguments
    ///
    /// * `tokens` - Those of the input.
    /// * `index` - The one that can't stand where it does, or the end.
    /// * `end_line` - The line that would come after them.
    pub(super) fn explain(
        tokens: &[Token],
        index: usize,
        end_line: usize,
    ) -> Option<(usize, InTest)> {
        let is_open = |&open: &usize| tokens[open].to_str() == "[[" && starts_command(tokens, open);
        let open = (0..tokens.len().min(index + 1)).rev().find(is_open)?;
        let mut test = Test {
            tokens,
            at: open + 1,
        };
        let line = |at: usize| {
            let token = tokens.get(at);
            token.map_or(end_line, |token| token.location().start.line)
        };
        let (message, line) = match test.either() {
            Err(message) => (message, line(test.at)),
            Ok(()) => match tokens.get(test.at) {
                None => {
                    let message = "unexpected EOF while looking for `]]'".to_owned();
                    (Some(message), line(open))
                }
                Some(_) if test.is_at_end() => return None,
                Some(_) => {
                    let message = "syntax error in conditional expression".to_owned();
                    let message = test.token().map_or_else(
                        || message.clone(),
                        |token| format!("{message}: unexpected token `{token}'"),
                    );
                    (Some(message), line(open))
                }
            },
        };
        Some((test.at, InTest { message, line }))
    }

    /// A test, and how far it has been read.
    struct Test<'a> {
        tokens: &'a [Token],
        at: usize,
    }

    /// What's wrong, if there are words for it.
    type Fault = Option<String>;

    impl<'a> Test<'a> {
        /// The operator that comes next, if that's what comes.
        fn operator(&self) -> Option<&'a str> {
            match self.tokens.get(self.at) {
                Some(Token::Operator(operator, _)) => Some(operator),
                _ => None,
            }
        }

        /// The word that comes next, if that's what comes. What ends the test is none.
        fn word(&self) -> Option<&'a str> {
            match self.tokens.get(self.at) {
                Some(Token::Word(word, _)) if word != "]]" => Some(word),
                _ => None,
            }
        }

        fn is_at_end(&self) -> bool {
            let token = self.tokens.get(self.at);
            token.is_some_and(|token| token.to_str() == "]]")
        }

        /// What bash can name of what comes next: anything but a word.
        fn token(&self) -> Option<&'a str> {
            let Some(token) = self.tokens.get(self.at) else {
                return Some("EOF");
            };
            self.word().is_none().then(|| name(token))
        }

        fn pass_lines(&mut self) {
            while self.operator() == Some("\n") {
                self.at += 1;
            }
        }

        fn either(&mut self) -> Result<(), Fault> {
            loop {
                self.term()?;
                if !matches!(self.operator(), Some("&&" | "||")) {
                    return Ok(());
                }
                self.at += 1;
            }
        }

        fn term(&mut self) -> Result<(), Fault> {
            const UNARY: &str = "abcdefghknoprstuvwxzGLNORS";
            self.pass_lines();
            if self.operator() == Some("(") {
                self.at += 1;
                self.either()?;
                if self.operator() != Some(")") {
                    return Err(Some(self.token().map_or_else(
                        || "expected `)'".to_owned(),
                        |token| format!("unexpected token `{token}', expected `)'"),
                    )));
                }
                self.at += 1;
                self.pass_lines();
                return Ok(());
            }
            if self.is_at_end() {
                return Err(None);
            }
            let Some(word) = self.word() else {
                let token = self.token().unwrap_or("newline");
                return Err(Some(format!(
                    "unexpected token `{token}' in conditional command"
                )));
            };
            self.at += 1;
            if word == "!" {
                return self.term();
            }
            let is_unary = word
                .strip_prefix('-')
                .is_some_and(|letter| letter.len() == 1 && UNARY.contains(letter));
            if is_unary {
                return self.operand("unary");
            }
            let is_binary = matches!(self.operator(), Some("<" | ">"))
                || matches!(
                    self.word(),
                    Some(
                        "=" | "=="
                            | "=~"
                            | "!="
                            | "-eq"
                            | "-ne"
                            | "-lt"
                            | "-le"
                            | "-gt"
                            | "-ge"
                            | "-ef"
                            | "-nt"
                            | "-ot"
                    )
                );
            if is_binary {
                self.at += 1;
                return self.operand("binary");
            }
            if self.is_at_end() || matches!(self.operator(), Some("&&" | "||" | ")")) {
                return Ok(());
            }
            Err(Some(self.token().map_or_else(
                || "conditional binary operator expected".to_owned(),
                |token| format!("unexpected token `{token}', conditional binary operator expected"),
            )))
        }

        /// Passes the operand of an operator.
        fn operand(&mut self, kind: &str) -> Result<(), Fault> {
            if self.word().is_none() {
                let token = self.token().unwrap_or("newline");
                return Err(Some(format!(
                    "unexpected argument `{token}' to conditional {kind} operator"
                )));
            }
            self.at += 1;
            self.pass_lines();
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a script that can't be parsed is said to have wrong, each line with its number.
    fn said(script: &str) -> String {
        let mut commands = crate::ProgramReader::new(script.as_bytes());
        let options = crate::ParserOptions::default();
        let error = loop {
            match commands.next_command(&options, None) {
                Some(Err(error)) => break error,
                Some(Ok(_)) => (),
                None => return "nothing".to_owned(),
            }
        };
        let messages = error.messages().into_iter();
        let shown = messages.map(|(line, text)| format!("{}: {text}", line.unwrap_or(0)));
        shown.collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn tokens_that_cannot_stand_where_they_do() {
        for (script, expected) in [
            ("fi", "1: syntax error near unexpected token `fi'\n1: `fi'"),
            (
                "a\nif b; then; c; fi",
                "2: syntax error near unexpected token `;'\n2: `if b; then; c; fi'",
            ),
            ("a |", "2: syntax error: unexpected end of file"),
            (
                "a &&\n)",
                "2: syntax error near unexpected token `)'\n2: `)'",
            ),
            (
                "a=1 (b)",
                "1: syntax error near unexpected token `('\n1: `a=1 (b)'",
            ),
            (
                "echo a=(b)",
                "1: syntax error near unexpected token `('\n1: `echo a=(b)'",
            ),
            (
                "a= (b)",
                "1: syntax error near unexpected token `('\n1: `a= (b)'",
            ),
            ("((1 +", "1: unexpected EOF while looking for matching `)'"),
            (
                "a\necho 'b",
                "2: unexpected EOF while looking for matching `''",
            ),
        ] {
            assert_eq!(said(script), expected, "{script}");
        }
        for script in ["declare a=(b)", "a=1 local b=(c d)", "a+=(b)", "a=(b\n\nc)"] {
            assert_eq!(said(script), "nothing", "{script}");
        }
    }

    #[test]
    fn what_is_wrong_in_a_test() {
        for (script, expected) in [
            ("[[ ]]", "1: syntax error near `]]'\n1: `[[ ]]'"),
            (
                "[[ a b ]]",
                "1: conditional binary operator expected\n1: syntax error near `b'\n1: `[[ a b ]]'",
            ),
            (
                "[[ && a ]]",
                "1: unexpected token `&&' in conditional command\n1: syntax error near `&'\n1: `[[ && a ]]'",
            ),
            (
                "[[ -f ]]",
                "1: unexpected argument `]]' to conditional unary operator\n1: syntax error near `]]'\n1: `[[ -f ]]'",
            ),
            (
                "[[ a == b c ]]",
                "1: syntax error in conditional expression\n1: syntax error near `c'\n1: `[[ a == b c ]]'",
            ),
            (
                "[[ a =~ (b|c) d ]]",
                "1: syntax error in conditional expression\n1: syntax error near `d'\n1: `[[ a =~ (b|c) d ]]'",
            ),
            (
                "[[ a == b",
                "1: unexpected EOF while looking for `]]'\n2: syntax error: unexpected end of file",
            ),
        ] {
            assert_eq!(said(script), expected, "{script}");
        }
    }

    #[test]
    fn errors_that_end_no_program_or_all_of_it() {
        let error = |script: &str| {
            let options = crate::ParserOptions::default();
            let parsed = crate::Parser::new(script.as_bytes(), &options).parse_program();
            parsed.err()
        };
        assert!(matches!(error("a=(b & c)"), Some(ParseError::InArray(_))));
        assert!(matches!(error("a=(b"), Some(ParseError::InArray(_))));
        assert!(matches!(
            error("x $(a=(b & c))"),
            Some(ParseError::InArray(_))
        ));
        for script in ["x $(fi)", "x \"a $(if b) c\"", "x <(a &&)", "$(a $(b ;;))"] {
            assert!(
                matches!(error(script), Some(ParseError::InSubstitution(_))),
                "{script}"
            );
        }
        assert_eq!(
            said("a\nb $(c\nif d) e"),
            "3: syntax error near unexpected token `)'\n3: `if d) e'",
        );
        assert_eq!(said("a `fi` '$(fi)' \"\\$(fi)\""), "nothing");
    }
}
