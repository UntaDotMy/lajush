use std::path::PathBuf;

use bon::bon;

use crate::ast;
use crate::program_reader::{CommandNames, read_tokens};
use crate::tokenizer::{Token, Tokenizer, TokenizerOptions, Tokens};

pub mod peg;
#[cfg(feature = "winnow-parser")]
pub mod winnow_str;

/// Parser implementation to use
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Default)]
pub enum ParserImpl {
    /// PEG-based parser (token-based)
    #[default]
    Peg,
    /// Winnow-based parser (string-based, direct)
    #[cfg(feature = "winnow-parser")]
    Winnow,
}

/// Options used to control the behavior of the parser.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct ParserOptions {
    /// Whether or not to enable extended globbing (a.k.a. `extglob`).
    pub enable_extended_globbing: bool,
    /// Whether or not to enable POSIX compliance mode.
    pub posix_mode: bool,
    /// Whether or not to enable maximal compatibility with the `sh` shell.
    pub sh_mode: bool,
    /// Whether or not to perform tilde expansion for tildes at the start of words.
    pub tilde_expansion_at_word_start: bool,
    /// Whether or not to perform tilde expansion for tildes after colons.
    pub tilde_expansion_after_colon: bool,
    /// Whether `<(` and `>(` start process substitutions in words. In arithmetic they don't.
    pub process_substitutions: bool,
    /// Whether no more input can come, so that the end of this one ends its here-documents, and
    /// a backslash there is a literal one.
    pub is_all_input: bool,
    /// Select the parser internal implementation
    pub parser_impl: ParserImpl,
}

impl Default for ParserOptions {
    fn default() -> Self {
        Self {
            enable_extended_globbing: true,
            posix_mode: false,
            sh_mode: false,
            tilde_expansion_at_word_start: true,
            tilde_expansion_after_colon: false,
            process_substitutions: true,
            is_all_input: false,
            parser_impl: ParserImpl::default(),
        }
    }
}

impl ParserOptions {
    /// Returns the tokenizer options implied by these parser options.
    pub const fn tokenizer_options(&self) -> TokenizerOptions {
        TokenizerOptions {
            enable_extended_globbing: self.enable_extended_globbing,
            posix_mode: self.posix_mode,
            sh_mode: self.sh_mode,
            is_all_input: self.is_all_input,
        }
    }
}

/// Information about the source of tokens.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct SourceInfo {
    /// The source of the tokens.
    pub source: String,
}

impl From<PathBuf> for SourceInfo {
    fn from(path: PathBuf) -> Self {
        Self {
            source: path.to_string_lossy().to_string(),
        }
    }
}

/// Implements parsing for shell programs.
pub struct Parser<R: std::io::BufRead> {
    /// The reader to use for input
    reader: R,
    /// Parsing options
    options: ParserOptions,
    /// Whether what is in a `$(…)` must be right too. If not, that shows when it's run.
    checks_substitutions: bool,
}

#[bon]
impl<R: std::io::BufRead> Parser<R> {
    ///
    /// # Arguments
    ///
    /// * `reader` - The reader to use for input.
    /// * `options` - The options to use when parsing.
    pub fn new(reader: R, options: &ParserOptions) -> Self {
        Self {
            reader,
            options: options.clone(),
            checks_substitutions: true,
        }
    }

    /// Create a new parser instance through a builder
    #[builder(
        finish_fn(doc {
            /// Instantiate a parser with the provided reader as input
        })
    )]
    pub const fn builder(
        /// The reader to use for input
        #[builder(finish_fn)]
        reader: R,

        #[builder(default = true)]
        /// Whether or not to enable extended globbing (a.k.a. `extglob`).
        enable_extended_globbing: bool,
        #[builder(default = false)]
        /// Whether or not to enable POSIX compliance mode.
        posix_mode: bool,
        #[builder(default = false)]
        /// Whether or not to enable maximal compatibility with the `sh` shell.
        sh_mode: bool,
        #[builder(default = true)]
        /// Whether or not to perform tilde expansion for tildes at the start of words.
        tilde_expansion_at_word_start: bool,
        #[builder(default = false)]
        /// Whether or not to perform tilde expansion for tildes after colons.
        tilde_expansion_after_colon: bool,
        #[builder(default)]
        /// Select the parser internal implementation
        parser_impl: ParserImpl,
    ) -> Self {
        let options = ParserOptions {
            enable_extended_globbing,
            posix_mode,
            sh_mode,
            tilde_expansion_at_word_start,
            tilde_expansion_after_colon,
            process_substitutions: true,
            is_all_input: false,
            parser_impl,
        };
        Self {
            reader,
            options,
            checks_substitutions: true,
        }
    }

    /// Parses the input into an abstract syntax tree (AST) of a shell program.
    pub fn parse_program(&mut self) -> Result<ast::Program, crate::error::ParseError> {
        //
        // References:
        //   * https://www.gnu.org/software/bash/manual/bash.html#Shell-Syntax
        //   * https://mywiki.wooledge.org/BashParser
        //   * https://aosabook.org/en/v1/bash.html
        //   * https://pubs.opengroup.org/onlinepubs/9699919799/utilities/V3_chap02.html
        //
        match self.options.parser_impl {
            ParserImpl::Peg => {
                let (tokens, unended_here_docs) = self.tokenize(CommandNames::default())?;
                let mut program = parse_tokens(&tokens, &self.options)?;
                program.unended_here_docs = unended_here_docs;
                Ok(program)
            }
            #[cfg(feature = "winnow-parser")]
            ParserImpl::Winnow => {
                // Read entire input to string for winnow_str parser
                let mut input_str = String::new();
                std::io::Read::read_to_string(&mut self.reader, &mut input_str).map_err(|e| {
                    crate::error::ParseError::Tokenizing {
                        inner: crate::tokenizer::TokenizerError::from(e),
                        position: None,
                    }
                })?;

                winnow_str::parse_program(&input_str, &self.options, &SourceInfo::default())
                    .map_err(|_e| {
                        // Convert winnow error to ParseError
                        // TODO: Extract position information from winnow error
                        crate::error::ParseError::UnexpectedEnd {
                            line: 0,
                            in_test: None,
                        }
                    })
            }
        }
    }

    /// Parses a function definition body from the input. The body is expected to be
    /// preceded by "()", but no function name.
    pub fn parse_function_parens_and_body(
        &mut self,
    ) -> Result<ast::FunctionBody, crate::error::ParseError> {
        let (tokens, _) = self.tokenize(CommandNames::default())?;
        let input = Tokens { tokens: &tokens };
        let grammar = || peg::token_parser::function_parens_and_body(&input, &self.options);
        parse_result_to_error(Tokens::read(grammar)?, &tokens)
    }

    /// Tokenizes the input; also returns the here-documents that its end cut short.
    ///
    /// # Arguments
    ///
    /// * `names` - Where the input is.
    fn tokenize(
        &mut self,
        names: CommandNames,
    ) -> Result<(Vec<Token>, Vec<ast::UnendedHereDocument>), crate::error::ParseError> {
        // First we tokenize the input, according to the policy implied by provided options.
        let mut tokenizer = Tokenizer::new(&mut self.reader, &self.options.tokenizer_options());
        if self.checks_substitutions {
            tokenizer.check_substitutions(&self.options);
        }

        tracing::debug!(target: "tokenize", "Tokenizing...");

        let tokens = read_tokens(&mut tokenizer, names).map_err(|inner| {
            crate::error::ParseError::of_tokenizer(inner, tokenizer.current_location())
        })?;

        tracing::debug!(target: "tokenize", "  => {} token(s)", tokens.len());

        Ok((tokens, tokenizer.take_unended_here_docs()))
    }
}

/// Returns what's wrong with the command of a `$(…)`, if anything. What is in a `$(…)` of its own
/// isn't looked at again.
///
/// # Arguments
///
/// * `command` - The command.
/// * `options` - The options to use when parsing.
/// * `start` - Where it starts.
/// * `end` - The parenthesis that ends it.
pub(crate) fn check_substitution(
    command: &str,
    options: &ParserOptions,
    start: &crate::SourcePosition,
    end: &Token,
) -> Result<(), crate::error::ParseError> {
    if is_plain_command(command) {
        return Ok(());
    }
    let mut parser = Parser::new(command.as_bytes(), options);
    parser.checks_substitutions = false;
    let Err(error) = parser.parse_program() else {
        return Ok(());
    };
    Err(match error.moved(start) {
        error @ crate::error::ParseError::InArray(_) => error,
        crate::error::ParseError::UnexpectedEnd { .. } => {
            crate::error::ParseError::InSubstitution(Box::new(crate::error::unexpected(end)))
        }
        error => crate::error::ParseError::InSubstitution(Box::new(error)),
    })
}

/// Whether a text is surely a command, or a pipeline or list of some: words, quoted or not, and
/// nothing between them but `|`, `;` and `&&`.
fn is_plain_command(text: &str) -> bool {
    const RESERVED: [&str; 22] = [
        "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac",
        "in", "select", "function", "time", "coproc", "{", "}", "!", "[[", "]]",
    ];
    let mut rest = text.trim_matches([' ', '\t', '\n']);
    if rest.is_empty() {
        return true;
    }
    loop {
        let name = rest.split([' ', '\t', '|', ';', '&']).next().unwrap_or("");
        if name.is_empty() || RESERVED.contains(&name) {
            return false;
        }
        let mut quote = None;
        let end = rest.bytes().position(|byte| match (quote, byte) {
            (_, b'\\' | b'`' | b'\n' | b'(' | b')' | b'{' | b'<' | b'>' | b'#') => true,
            (None, b'\'' | b'"') => {
                quote = Some(byte);
                false
            }
            (Some(open), _) => {
                if open == byte {
                    quote = None;
                }
                false
            }
            (None, _) => matches!(byte, b'|' | b';' | b'&'),
        });
        let Some(end) = end else {
            return quote.is_none();
        };
        let Some(next) = ["&&", "||", "|", ";"]
            .iter()
            .find_map(|operator| rest.get(end..)?.strip_prefix(operator))
        else {
            return false;
        };
        rest = next.trim_start_matches([' ', '\t']);
    }
}

/// Parses a sequence of tokens into the abstract syntax tree (AST) of a shell program.
///
/// # Arguments
///
/// * `tokens` - The tokens to parse.
/// * `options` - The options to use when parsing.
pub fn parse_tokens(
    tokens: &[Token],
    options: &ParserOptions,
) -> Result<ast::Program, crate::error::ParseError> {
    let input = Tokens { tokens };
    let parse_result = Tokens::read(|| peg::token_parser::program(&input, options))?;
    parse_result_to_error(parse_result, tokens)
}

/// Tokenizes and parses text as a compound assignment value, returning its element words. Returns
/// `None` if the text is not a well-formed compound value.
///
/// # Arguments
///
/// * `input` - The text to parse.
/// * `options` - The options to use when parsing.
pub(crate) fn parse_compound_assignment_value(
    input: &str,
    options: &ParserOptions,
) -> Option<Vec<String>> {
    let mut parser = Parser::new(input.as_bytes(), options);
    let (tokens, _) = parser.tokenize(CommandNames::in_array()).ok()?;
    let tokens = Tokens { tokens: &tokens };
    let grammar = || peg::token_parser::compound_assignment_value(&tokens, options);
    let elements = Tokens::read(grammar).ok()?.ok()?;
    Some(elements.into_iter().cloned().collect())
}

fn parse_result_to_error<R>(
    parse_result: Result<R, ::peg::error::ParseError<usize>>,
    tokens: &[Token],
) -> Result<R, crate::error::ParseError>
where
    R: std::fmt::Debug,
{
    match parse_result {
        Ok(program) => {
            tracing::debug!(target: "parse", "PROG: {:?}", program);
            Ok(program)
        }
        Err(parse_error) => {
            tracing::debug!(target: "parse", "Parse error: {:?}", parse_error);
            Err(crate::error::convert_peg_parse_error(&parse_error, tokens))
        }
    }
}

#[cfg(test)]
mod tests;
