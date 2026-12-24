//! Words, read once and then expanded in place: into texts that are there already.

use std::borrow::Cow;

use brush_parser::ParserOptions;
use brush_parser::word::{
    Parameter, ParameterExpr, ParameterTestType, SpecialParameter, SubstringMatchKind, WordPiece,
    WordPieceWithSource,
};

use super::arith::{Expr, push_number};
use super::glob::Glob;
use crate::case::CaseChange;
use crate::patterns::{self, Pattern, PatternPiece};
use crate::variables::ShellValue;
use crate::{Shell, extensions, rawbytes};

/// The characters that may start a pattern, or quote what is behind them.
const SPECIAL: [char; 5] = ['*', '?', '[', '(', '\\'];

/// What the words of a command come to, in texts that are used over and over.
#[derive(Default)]
pub(super) struct Fields {
    /// The texts, of which the first ones are in use.
    texts: Vec<String>,
    /// How many are.
    used: usize,
}

impl Fields {
    /// Returns the next text, which is empty.
    pub(super) fn begin(&mut self) -> &mut String {
        if self.used == self.texts.len() {
            self.texts.push(String::new());
        }
        self.used += 1;
        let text = &mut self.texts[self.used - 1];
        text.clear();
        text
    }

    /// Lets go of all of them, for the next command.
    pub(super) const fn clear(&mut self) {
        self.used = 0;
    }

    /// Returns those in use.
    pub(super) fn all(&self) -> &[String] {
        &self.texts[..self.used]
    }

    /// Takes the texts behind the first one, for a function to keep.
    pub(super) fn take_arguments(&mut self) -> Vec<String> {
        let texts = self.texts[..self.used].iter_mut().skip(1);
        texts.map(std::mem::take).collect()
    }
}

/// What a word is a part of.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Part {
    /// A command's words, which are split and taken for patterns.
    Command,
    /// What is one text whatever it comes to.
    Text,
}

/// A word of a command.
pub(super) enum Word {
    /// One that stands for itself.
    Literal(String),
    /// One of several pieces, and whether it's an argument even if it comes to nothing.
    Pieces(Vec<Piece>, bool),
    /// `"$@"`.
    Arguments,
    /// `"${name[@]}"`.
    Elements(String),
}

/// A piece of a word.
pub(super) struct Piece {
    /// What it is.
    kind: Kind,
    /// Whether it's quoted.
    is_quoted: bool,
}

/// What a piece of a word is.
enum Kind {
    /// A text.
    Text(String),
    /// What a parameter stands for.
    Value(Value),
    /// That, changed.
    Changed(Box<(Value, Change)>),
    /// `$((…))`.
    Number(Expr),
}

/// What a parameter stands for.
enum Value {
    /// A variable's value.
    Variable(String),
    /// An element of an array.
    Element(String, Subscript),
    /// How many elements an array has.
    ElementCount(String),
    /// `$1` and so on.
    Argument(usize),
    /// `$#`.
    ArgumentCount,
    /// `$?`.
    Status,
}

/// What is done to a value.
enum Change {
    /// `${#…}`.
    Length,
    /// `${…#…}` and the like, with the function that does it.
    Strip(Strip, Pattern),
    /// `${…/…/…}`, for all places or the first.
    Replace(String, String, bool),
    /// `${…^^}` and the like, for all characters or the first.
    Case(CaseChange, bool),
    /// `${…:…:…}`.
    Slice(Expr, Option<Expr>),
    /// `${…-…}`, and whether an empty value makes way too.
    Default(String, bool),
    /// `${…+…}`, and whether an empty value is as good as none.
    Alternative(String, bool),
}

/// Takes the start or end off a text that a pattern matches.
type Strip = for<'a> fn(&'a str, Option<&Pattern>) -> Result<&'a str, crate::Error>;

/// Reads a word of a command. Returns nothing for one that isn't expanded here.
///
/// # Arguments
///
/// * `text` - The word as it's written.
/// * `options` - How words are read.
pub(super) fn read(text: &str, options: &ParserOptions) -> Option<Word> {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "_-+.,/:=%@^!]".contains(c);
    if (!text.is_empty() && text.chars().all(is_plain)) || text == "[" {
        return Some(Word::Literal(text.to_owned()));
    }
    let pieces = brush_parser::word::parse(text, options).ok()?;
    if let [WordPieceWithSource { piece, .. }] = &*pieces
        && let WordPiece::DoubleQuotedSequence(inner) = piece
        && let [WordPieceWithSource { piece, .. }] = &**inner
        && let WordPiece::ParameterExpansion(ParameterExpr::Parameter {
            parameter,
            indirect: false,
        }) = piece
    {
        match parameter {
            Parameter::Special(SpecialParameter::AllPositionalParameters {
                concatenate: false,
            }) => {
                return Some(Word::Arguments);
            }
            Parameter::NamedWithAllIndices {
                name,
                concatenate: false,
            } => return Some(Word::Elements(name.clone())),
            _ => (),
        }
    }
    let is_something = |found: &WordPieceWithSource| {
        !matches!(
            found.piece,
            WordPiece::ParameterExpansion(_) | WordPiece::ArithmeticExpression(_)
        )
    };
    let is_kept = pieces.iter().any(is_something);
    let pieces = lower(&pieces, Part::Command, false, options)?;
    Some(Word::Pieces(pieces, is_kept))
}

/// Reads a word that is one text whatever it comes to, such as the value of an assignment.
/// Returns nothing for one that isn't expanded here.
///
/// # Arguments
///
/// * `text` - The word as it's written.
/// * `options` - How words are read.
pub(super) fn read_text(text: &str, options: &ParserOptions) -> Option<Vec<Piece>> {
    if text.contains('~') {
        return None;
    }
    let pieces = brush_parser::word::parse(text, options).ok()?;
    lower(&pieces, Part::Text, false, options)
}

/// Reads one parameter, as it's written with its `$`. Returns nothing for one that isn't expanded
/// here.
///
/// # Arguments
///
/// * `text` - The parameter.
/// * `options` - How words are read.
pub(super) fn parameter(text: &str, options: &ParserOptions) -> Option<Piece> {
    let mut pieces = read_text(text, options)?;
    pieces.pop().filter(|_| pieces.is_empty())
}

/// Makes pieces of what the grammar read.
///
/// # Arguments
///
/// * `pieces` - What it read.
/// * `part` - What the word is a part of.
/// * `is_quoted` - Whether they stand between double quotes.
/// * `options` - How words are read.
fn lower(
    pieces: &[WordPieceWithSource],
    part: Part,
    is_quoted: bool,
    options: &ParserOptions,
) -> Option<Vec<Piece>> {
    let mut lowered = Vec::with_capacity(pieces.len());
    for WordPieceWithSource { piece, .. } in pieces {
        let kind = match piece {
            WordPiece::Text(text) => {
                let is_special = |c| SPECIAL.contains(&c) || matches!(c, '{' | '~');
                if !is_quoted && part == Part::Command && text.contains(is_special) {
                    return None;
                }
                Kind::Text(text.clone())
            }
            WordPiece::SingleQuotedText(text) => {
                lowered.push(Piece {
                    kind: Kind::Text(text.clone()),
                    is_quoted: true,
                });
                continue;
            }
            WordPiece::DoubleQuotedSequence(inner) => {
                lowered.extend(lower(inner, part, true, options)?);
                continue;
            }
            WordPiece::EscapeSequence(text) => {
                lowered.push(Piece {
                    kind: Kind::Text(text.strip_prefix('\\')?.to_owned()),
                    is_quoted: true,
                });
                continue;
            }
            WordPiece::ParameterExpansion(expr) => lower_parameter(expr, is_quoted, options)?,
            WordPiece::ArithmeticExpression(expr) => {
                Kind::Number(Expr::read(&expr.value, options)?)
            }
            _ => return None,
        };
        lowered.push(Piece { kind, is_quoted });
    }
    Some(lowered)
}

/// Makes a piece of a parameter that the grammar read.
///
/// # Arguments
///
/// * `expr` - What it read.
/// * `is_quoted` - Whether it stands between double quotes.
/// * `options` - How words are read.
fn lower_parameter(expr: &ParameterExpr, is_quoted: bool, options: &ParserOptions) -> Option<Kind> {
    let of = |parameter| lower_value(parameter, options);
    let (value, change) = match expr {
        ParameterExpr::Parameter {
            parameter,
            indirect: false,
        } => return Some(Kind::Value(of(parameter)?)),
        ParameterExpr::ParameterLength {
            parameter,
            indirect: false,
        } => match parameter {
            Parameter::NamedWithAllIndices { name, .. } => {
                return Some(Kind::Value(Value::ElementCount(name.clone())));
            }
            Parameter::Special(SpecialParameter::AllPositionalParameters { .. }) => {
                return Some(Kind::Value(Value::ArgumentCount));
            }
            parameter => (of(parameter)?, Change::Length),
        },
        ParameterExpr::Substring {
            parameter,
            indirect: false,
            offset,
            length,
        } => {
            let length = match length {
                Some(length) => Some(Expr::read(&length.value, options)?),
                None => None,
            };
            let slice = Change::Slice(Expr::read(&offset.value, options)?, length);
            (of(parameter)?, slice)
        }
        ParameterExpr::ReplaceSubstring {
            parameter,
            indirect: false,
            pattern,
            replacement,
            match_kind:
                match_kind @ (SubstringMatchKind::FirstOccurrence | SubstringMatchKind::Anywhere),
        } => {
            let is_plain = |c: char| !SPECIAL.contains(&c) && !"$`'\"~&".contains(c);
            let replacement = replacement.as_deref().unwrap_or_default();
            if pattern.is_empty() || !pattern.chars().chain(replacement.chars()).all(is_plain) {
                return None;
            }
            let is_everywhere = matches!(match_kind, SubstringMatchKind::Anywhere);
            let change = Change::Replace(pattern.clone(), replacement.to_owned(), is_everywhere);
            (of(parameter)?, change)
        }
        ParameterExpr::UseDefaultValues {
            parameter,
            indirect: false,
            test_type,
            default_value,
        } => {
            let word = plain_word(default_value.as_deref(), is_quoted)?;
            (
                of(parameter)?,
                Change::Default(word, counts_empty(test_type)),
            )
        }
        ParameterExpr::UseAlternativeValue {
            parameter,
            indirect: false,
            test_type,
            alternative_value,
        } => {
            let word = plain_word(alternative_value.as_deref(), is_quoted)?;
            (
                of(parameter)?,
                Change::Alternative(word, counts_empty(test_type)),
            )
        }
        expr => lower_strip(expr, options)?,
    };
    Some(Kind::Changed(Box::new((value, change))))
}

/// Makes a value, and what is done to it, of a parameter whose start or end is taken off, or whose
/// case is changed.
///
/// # Arguments
///
/// * `expr` - What the grammar read.
/// * `options` - How words are read.
fn lower_strip(expr: &ParameterExpr, options: &ParserOptions) -> Option<(Value, Change)> {
    let (parameter, pattern, strip): (_, _, Strip) = match expr {
        ParameterExpr::RemoveSmallestSuffixPattern {
            parameter,
            indirect: false,
            pattern,
        } => (
            parameter,
            pattern,
            patterns::remove_smallest_matching_suffix,
        ),
        ParameterExpr::RemoveLargestSuffixPattern {
            parameter,
            indirect: false,
            pattern,
        } => (parameter, pattern, patterns::remove_largest_matching_suffix),
        ParameterExpr::RemoveSmallestPrefixPattern {
            parameter,
            indirect: false,
            pattern,
        } => (
            parameter,
            pattern,
            patterns::remove_smallest_matching_prefix,
        ),
        ParameterExpr::RemoveLargestPrefixPattern {
            parameter,
            indirect: false,
            pattern,
        } => (parameter, pattern, patterns::remove_largest_matching_prefix),
        ParameterExpr::UppercasePattern {
            parameter,
            indirect: false,
            pattern,
        } if is_any(pattern.as_deref()) => {
            return with_case(parameter, CaseChange::Upper, true, options);
        }
        ParameterExpr::UppercaseFirstChar {
            parameter,
            indirect: false,
            pattern,
        } if is_any(pattern.as_deref()) => {
            return with_case(parameter, CaseChange::Upper, false, options);
        }
        ParameterExpr::LowercasePattern {
            parameter,
            indirect: false,
            pattern,
        } if is_any(pattern.as_deref()) => {
            return with_case(parameter, CaseChange::Lower, true, options);
        }
        ParameterExpr::LowercaseFirstChar {
            parameter,
            indirect: false,
            pattern,
        } if is_any(pattern.as_deref()) => {
            return with_case(parameter, CaseChange::Lower, false, options);
        }
        _ => return None,
    };
    let mut pieces = vec![];
    for piece in read_text(pattern.as_deref()?, options)? {
        let Kind::Text(text) = piece.kind else {
            return None;
        };
        pieces.push(if piece.is_quoted {
            PatternPiece::Literal(text)
        } else {
            PatternPiece::Pattern(text)
        });
    }
    let pattern = Pattern::from(pieces).set_extended_globbing(options.enable_extended_globbing);
    Some((
        lower_value(parameter, options)?,
        Change::Strip(strip, pattern),
    ))
}

/// Whether a change of case is one of any character.
///
/// # Arguments
///
/// * `pattern` - What the characters are to match, if anything was given.
fn is_any(pattern: Option<&str>) -> bool {
    pattern.is_none_or(str::is_empty)
}

/// Makes a value whose case is changed.
///
/// # Arguments
///
/// * `parameter` - The parameter.
/// * `change` - What is done to it.
/// * `is_whole` - Whether that is done to all of its characters, not only the first.
/// * `options` - How words are read.
fn with_case(
    parameter: &Parameter,
    change: CaseChange,
    is_whole: bool,
    options: &ParserOptions,
) -> Option<(Value, Change)> {
    Some((
        lower_value(parameter, options)?,
        Change::Case(change, is_whole),
    ))
}

/// Whether a test counts an empty value as none.
///
/// # Arguments
///
/// * `test` - The test.
const fn counts_empty(test: &ParameterTestType) -> bool {
    matches!(test, ParameterTestType::UnsetOrNull)
}

/// Returns the word that takes a value's place, if it stands for itself.
///
/// # Arguments
///
/// * `word` - The word, if there is one.
/// * `is_quoted` - Whether it stands between double quotes.
fn plain_word(word: Option<&str>, is_quoted: bool) -> Option<String> {
    let is_plain =
        |c: char| c.is_ascii_alphanumeric() || "_-+.,/:=%@".contains(c) || (is_quoted && c == ' ');
    let word = word.unwrap_or_default();
    word.chars().all(is_plain).then(|| word.to_owned())
}

/// Makes a value of a parameter that the grammar read.
///
/// # Arguments
///
/// * `parameter` - What it read.
/// * `options` - How words are read.
fn lower_value(parameter: &Parameter, options: &ParserOptions) -> Option<Value> {
    Some(match parameter {
        Parameter::Named(name) => Value::Variable(name.clone()),
        Parameter::NamedWithIndex { name, index } => {
            Value::Element(name.clone(), Subscript::read(index, options)?)
        }
        Parameter::Positional(number @ 1..) => Value::Argument(usize::try_from(*number).ok()?),
        Parameter::Special(SpecialParameter::PositionalParameterCount) => Value::ArgumentCount,
        Parameter::Special(SpecialParameter::LastExitStatus) => Value::Status,
        _ => return None,
    })
}

impl Word {
    /// Adds what the word comes to, to those before it. Returns nothing if it can't be known here.
    ///
    /// # Arguments
    ///
    /// * `fields` - Gets it.
    /// * `shell` - The shell.
    pub(super) fn expand(
        &self,
        fields: &mut Fields,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> Option<()> {
        match self {
            Self::Literal(text) => fields.begin().push_str(text),
            Self::Pieces(pieces, is_kept) => {
                let field = fields.begin();
                for piece in pieces {
                    if piece.is_quoted || matches!(piece.kind, Kind::Text(_)) {
                        piece.append(field, shell)?;
                        continue;
                    }
                    let start = field.len();
                    piece.append(field, shell)?;
                    if !is_whole(field.get(start..)?, shell) {
                        return None;
                    }
                }
                if field.is_empty() && !is_kept {
                    fields.used -= 1;
                }
            }
            Self::Arguments => {
                for argument in shell.current_shell_args() {
                    fields.begin().push_str(argument);
                }
            }
            Self::Elements(name) => match shell.env().get_own(name)?.1.value() {
                ShellValue::IndexedArray(elements) => {
                    for element in elements.values() {
                        fields.begin().push_str(element);
                    }
                }
                _ => return None,
            },
        }
        Some(())
    }
}

/// Whether what a word that isn't quoted came to stays as it is: whether nothing in it separates
/// fields or may start a pattern.
///
/// # Arguments
///
/// * `text` - What it came to.
/// * `shell` - The shell.
fn is_whole(text: &str, shell: &Shell<impl extensions::ShellExtensions>) -> bool {
    let ifs = shell.ifs();
    ifs.is_ascii()
        && !text
            .bytes()
            .any(|b| matches!(b, b'*' | b'?' | b'[' | b'(' | b'\\') || ifs.as_bytes().contains(&b))
}

/// Puts together what the pieces of a text come to. Returns nothing if that can't be known here.
///
/// # Arguments
///
/// * `pieces` - The pieces.
/// * `text` - Gets it, behind what is there.
/// * `shell` - The shell.
pub(super) fn append_all(
    pieces: &[Piece],
    text: &mut String,
    shell: &Shell<impl extensions::ShellExtensions>,
) -> Option<()> {
    pieces
        .iter()
        .try_for_each(|piece| piece.append(text, shell))
}

/// Returns what the pieces of a text come to, or nothing if that can't be known here.
///
/// # Arguments
///
/// * `pieces` - The pieces.
/// * `shell` - The shell.
pub(super) fn whole<'a>(
    pieces: &'a [Piece],
    shell: &'a Shell<impl extensions::ShellExtensions>,
) -> Option<Cow<'a, str>> {
    match pieces {
        [] => Some(Cow::Borrowed("")),
        [piece] => piece.text(shell),
        pieces => {
            let mut text = String::new();
            append_all(pieces, &mut text, shell)?;
            Some(Cow::Owned(text))
        }
    }
}

/// Returns what the pieces of a pattern come to. Returns nothing if that can't be known here, or if
/// it's more than a text that stands for itself.
///
/// # Arguments
///
/// * `pieces` - The pieces.
/// * `shell` - The shell.
pub(super) fn whole_and_plain<'a>(
    pieces: &'a [Piece],
    shell: &'a Shell<impl extensions::ShellExtensions>,
) -> Option<Cow<'a, str>> {
    for piece in pieces.iter().filter(|piece| !piece.is_quoted) {
        if piece.text(shell)?.contains(SPECIAL) {
            return None;
        }
    }
    whole(pieces, shell)
}

/// Makes a pattern of its pieces, if all of them stand for themselves.
///
/// # Arguments
///
/// * `pieces` - The pieces.
pub(super) fn glob(pieces: &[Piece]) -> Option<Glob> {
    let texts = pieces.iter().map(|piece| match &piece.kind {
        Kind::Text(text) => Some((text.as_str(), piece.is_quoted)),
        _ => None,
    });
    Glob::read(texts.collect::<Option<Vec<_>>>()?.into_iter())
}

impl Piece {
    /// Adds what the piece comes to, to what is before it. Returns nothing if that can't be known
    /// here.
    ///
    /// # Arguments
    ///
    /// * `text` - Gets it.
    /// * `shell` - The shell.
    fn append(
        &self,
        text: &mut String,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> Option<()> {
        match &self.kind {
            Kind::Text(more) => rawbytes::append(text, more),
            Kind::Number(expr) => push_number(text, expr.value(shell)?),
            Kind::Value(_) | Kind::Changed(_) => rawbytes::append(text, &self.text(shell)?),
        }
        Some(())
    }

    /// Returns what the piece comes to, and whether it stands for itself in a pattern. Returns
    /// nothing if that can't be known here.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    pub(super) fn part<'a>(
        &'a self,
        shell: &'a Shell<impl extensions::ShellExtensions>,
    ) -> Option<(Cow<'a, str>, bool)> {
        Some((self.text(shell)?, self.is_quoted))
    }

    /// Returns what the piece comes to, or nothing if that can't be known here.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    pub(super) fn text<'a>(
        &'a self,
        shell: &'a Shell<impl extensions::ShellExtensions>,
    ) -> Option<Cow<'a, str>> {
        match &self.kind {
            Kind::Text(text) => Some(Cow::Borrowed(text)),
            Kind::Number(expr) => Some(number(expr.value(shell)?)),
            Kind::Value(value) => match value.text(shell)? {
                Found::Text(text) => Some(text),
                Found::Nothing => absent(shell),
            },
            Kind::Changed(changed) => changed.1.apply(changed.0.text(shell)?, shell),
        }
    }
}

/// Returns a number as a text.
///
/// # Arguments
///
/// * `number` - The number.
fn number<'a>(number: i64) -> Cow<'a, str> {
    let mut text = String::new();
    push_number(&mut text, number);
    Cow::Owned(text)
}

/// Returns what a parameter without a value comes to, or nothing where that is an error.
///
/// # Arguments
///
/// * `shell` - The shell.
fn absent<'a>(shell: &Shell<impl extensions::ShellExtensions>) -> Option<Cow<'a, str>> {
    (!shell.options().treat_unset_variables_as_error).then_some(Cow::Borrowed(""))
}

/// What stands between the brackets behind an array's name. Which of the two it is, is up to the
/// array.
pub(super) struct Subscript {
    /// The element's place, if it's worked out here.
    place: Option<Expr>,
    /// The element's key, if it's expanded here.
    key: Option<Vec<Piece>>,
}

impl Subscript {
    /// Reads one. Returns nothing for one that always takes the long way.
    ///
    /// # Arguments
    ///
    /// * `text` - It, as it's written.
    /// * `options` - How words are read.
    pub(super) fn read(text: &str, options: &ParserOptions) -> Option<Self> {
        if matches!(text.trim(), "" | "@" | "*") {
            return None;
        }
        let place = Expr::read(text, options);
        // What these do is up to the quotes around the whole.
        let is_plain = !text.contains(['\'', '\\']);
        let key = if is_plain {
            read_text(text, options)
        } else {
            None
        };
        (place.is_some() || key.is_some()).then_some(Self { place, key })
    }

    /// Returns the place it names, or nothing if that can't be known here.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    pub(super) fn place(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Option<u64> {
        u64::try_from(self.place.as_ref()?.value(shell)?).ok()
    }

    /// Returns the key it is, or nothing if that can't be known here.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    pub(super) fn key<'a>(
        &'a self,
        shell: &'a Shell<impl extensions::ShellExtensions>,
    ) -> Option<Cow<'a, str>> {
        whole(self.key.as_ref()?, shell).filter(|key| !matches!(&**key, "" | "@" | "*"))
    }
}

/// Says that something can't be known here.
#[derive(Clone, Copy, Debug)]
pub(super) struct Unknown;

/// Returns an element of an array, or nothing if there is none.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `name` - The array.
/// * `place` - Gives the element's place, if the array is an indexed one.
/// * `key` - Gives the element's key, if the array is an associative one.
pub(super) fn element<'a, 'k>(
    shell: &'a Shell<impl extensions::ShellExtensions>,
    name: &str,
    place: impl FnOnce() -> Option<u64>,
    key: impl FnOnce() -> Option<Cow<'k, str>>,
) -> Result<Option<&'a str>, Unknown> {
    let element = match shell.env().get_own(name).ok_or(Unknown)?.1.value() {
        ShellValue::IndexedArray(elements) => elements.get(place().ok_or(Unknown)?),
        ShellValue::AssociativeArray(elements) => elements.get(&*key().ok_or(Unknown)?),
        _ => return Err(Unknown),
    };
    Ok(element.map(String::as_str))
}

/// Returns an element of an array, to be changed; it's made, and empty, if there is none. Returns
/// nothing if that can't be done here.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `name` - The array.
/// * `place` - Gives the element's place, if the array is an indexed one.
/// * `key` - Gives the element's key, if the array is an associative one.
pub(super) fn element_mut<'a, SE: extensions::ShellExtensions>(
    shell: &'a mut Shell<SE>,
    name: &str,
    place: impl FnOnce(&Shell<SE>) -> Option<u64>,
    key: impl FnOnce(&Shell<SE>) -> Option<String>,
) -> Option<&'a mut String> {
    if matches!(
        shell.env().get_own(name)?.1.value(),
        ShellValue::AssociativeArray(_)
    ) {
        let key = key(shell)?;
        let elements = shell.env_mut().plain_keyed_elements(name)?;
        return Some(elements.entry(key).or_default());
    }
    let place = place(shell)?;
    let elements = shell.env_mut().plain_elements(name)?;
    if elements.get(place).is_none() {
        elements.insert(place, String::new());
    }
    elements.get_mut(place)
}

/// What a value is.
enum Found<'a> {
    /// A text.
    Text(Cow<'a, str>),
    /// There is none: the variable isn't set.
    Nothing,
}

impl Value {
    /// Returns it, or nothing within if there is none. Returns nothing if that can't be known here.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    fn text<'a>(&self, shell: &'a Shell<impl extensions::ShellExtensions>) -> Option<Found<'a>> {
        let text = match self {
            Self::Variable(name) => {
                let Some((_, var)) = shell.env().get_own(name) else {
                    return Some(Found::Nothing);
                };
                if var.is_treated_as_nameref() {
                    return None;
                }
                match var.value() {
                    ShellValue::String(text) => Some(Cow::Borrowed(text.as_str())),
                    ShellValue::Unset(_) => None,
                    ShellValue::IndexedArray(elements) => {
                        elements.get(0).map(|text| Cow::Borrowed(text.as_str()))
                    }
                    ShellValue::AssociativeArray(_) | ShellValue::Dynamic { .. } => return None,
                }
            }
            Self::Element(name, index) => {
                let text = element(shell, name, || index.place(shell), || index.key(shell)).ok()?;
                text.map(Cow::Borrowed)
            }
            Self::ElementCount(name) => {
                let count = match shell.env().get_own(name)?.1.value() {
                    ShellValue::IndexedArray(elements) => elements.len(),
                    ShellValue::AssociativeArray(elements) => elements.len(),
                    _ => return None,
                };
                Some(number(i64::try_from(count).ok()?))
            }
            Self::Argument(place) => {
                let argument = shell.current_shell_args().get(place - 1);
                argument.map(|text| Cow::Borrowed(text.as_str()))
            }
            Self::ArgumentCount => {
                let count = shell.current_shell_args().len();
                Some(number(i64::try_from(count).ok()?))
            }
            Self::Status => Some(number(shell.last_exit_status().into())),
        };
        Some(text.map_or(Found::Nothing, Found::Text))
    }
}

impl Change {
    /// Changes a value. Returns nothing if what comes of it can't be known here.
    ///
    /// # Arguments
    ///
    /// * `value` - The value, if there is one.
    /// * `shell` - The shell.
    fn apply<'a>(
        &'a self,
        value: Found<'a>,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> Option<Cow<'a, str>> {
        let value = match value {
            Found::Text(text) => Some(text),
            Found::Nothing => None,
        };
        let is_there = |counts_empty: &bool| {
            value
                .as_ref()
                .is_some_and(|value| !(*counts_empty && value.is_empty()))
        };
        match self {
            Self::Default(word, counts_empty) => {
                let is_there = is_there(counts_empty);
                return value.filter(|_| is_there).or(Some(Cow::Borrowed(word)));
            }
            Self::Alternative(word, counts_empty) => {
                return Some(Cow::Borrowed(if is_there(counts_empty) {
                    word
                } else {
                    ""
                }));
            }
            _ => (),
        }
        let value = match value {
            Some(value) => value,
            None => absent(shell)?,
        };
        // What a character is, and its other case, is up to the locale.
        if !value.is_ascii() {
            return None;
        }
        Some(match self {
            Self::Length => number(i64::try_from(value.len()).ok()?),
            Self::Strip(strip, pattern) => match value {
                Cow::Borrowed(value) => Cow::Borrowed(strip(value, Some(pattern)).ok()?),
                Cow::Owned(value) => Cow::Owned(strip(&value, Some(pattern)).ok()?.to_owned()),
            },
            Self::Replace(..) if shell.options().case_insensitive_conditionals => return None,
            Self::Replace(from, to, true) => Cow::Owned(value.replace(from, to)),
            Self::Replace(from, to, false) => Cow::Owned(value.replacen(from, to, 1)),
            Self::Case(change, true) => {
                let mut value = value.into_owned();
                match change {
                    CaseChange::Upper => value.make_ascii_uppercase(),
                    _ => value.make_ascii_lowercase(),
                }
                Cow::Owned(value)
            }
            Self::Case(change, false) => Cow::Owned(change.apply_to_first(&value)),
            Self::Slice(offset, length) => {
                let size = i64::try_from(value.len()).ok()?;
                let mut start = offset.value(shell)?;
                if start < 0 {
                    start += size;
                }
                let is_from_end = matches!(length, Some(length) if length.value(shell)? < 0);
                if !(0..size).contains(&start) && !is_from_end {
                    return Some(Cow::Borrowed(""));
                }
                let end = match length {
                    Some(length) => match length.value(shell)? {
                        length if length < 0 => size + length,
                        length => start.saturating_add(length).min(size),
                    },
                    None => size,
                };
                if end < start {
                    return None;
                }
                let range = usize::try_from(start).ok()?..usize::try_from(end).ok()?;
                match value {
                    Cow::Borrowed(value) => Cow::Borrowed(value.get(range)?),
                    Cow::Owned(value) => Cow::Owned(value.get(range)?.to_owned()),
                }
            }
            Self::Default(..) | Self::Alternative(..) => return None,
        })
    }
}
