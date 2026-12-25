//! `[[ … ]]` with texts, patterns and numbers.

use std::cmp::Ordering;

use brush_parser::ParserOptions;
use brush_parser::ast::{BinaryPredicate, ExtendedTestExpr, UnaryPredicate};

use super::arith::{self, Expr};
use super::glob::Glob;
use super::words::{self, Piece};
use crate::{Shell, extensions, regex};

/// How deep a test may nest to be read here.
const MOST_NESTED: usize = 32;

/// A test.
pub(super) enum Test {
    /// Both.
    And(Box<[Self; 2]>),
    /// One or the other.
    Or(Box<[Self; 2]>),
    /// Not this one.
    Not(Box<Self>),
    /// Whether a text is empty.
    IsEmpty(Vec<Piece>),
    /// Whether a text is one that a pattern matches.
    Matches(Vec<Piece>, Glob),
    /// Whether two texts are the same. The second one is a pattern if there's anything special in
    /// a part of it that isn't quoted.
    Same(Vec<Piece>, Vec<Piece>),
    /// Whether a regular expression matches a text. What it and its groups match is kept, so that
    /// nothing comes after it in a test.
    Fits(Vec<Piece>, Vec<Piece>),
    /// How two numbers compare.
    Compares(Number, fn(Ordering) -> bool, Number),
}

/// A number in a test.
pub(super) enum Number {
    /// An expression, as it's written.
    Expr(Expr),
    /// A text that has to be a number.
    Text(Vec<Piece>),
}

impl Test {
    /// Reads a test. Returns nothing for one that always takes the long way.
    ///
    /// # Arguments
    ///
    /// * `expr` - The test.
    /// * `options` - How words are read.
    pub(super) fn read(expr: &ExtendedTestExpr, options: &ParserOptions) -> Option<Self> {
        Self::of(expr, options, 0)
    }

    /// Reads a test. Returns nothing for one that always takes the long way.
    ///
    /// # Arguments
    ///
    /// * `expr` - The test.
    /// * `options` - How words are read.
    /// * `depth` - How deep it's in others.
    fn of(expr: &ExtendedTestExpr, options: &ParserOptions, depth: usize) -> Option<Self> {
        if depth > MOST_NESTED {
            return None;
        }
        let part = |expr: &ExtendedTestExpr| Self::of(expr, options, depth + 1);
        let text = |word: &brush_parser::ast::Word| words::read_text(&word.value, options);
        let not = |test| Self::Not(Box::new(test));
        let first = |expr| part(expr).filter(|test| !test.has_regex());
        Some(match expr {
            ExtendedTestExpr::And(left, right) => Self::And(Box::new([first(left)?, part(right)?])),
            ExtendedTestExpr::Or(left, right) => Self::Or(Box::new([first(left)?, part(right)?])),
            ExtendedTestExpr::Not(test) => not(part(test)?),
            ExtendedTestExpr::Parenthesized(test) => part(test)?,
            ExtendedTestExpr::UnaryTest(UnaryPredicate::StringHasZeroLength, word) => {
                Self::IsEmpty(text(word)?)
            }
            ExtendedTestExpr::UnaryTest(UnaryPredicate::StringHasNonZeroLength, word) => {
                not(Self::IsEmpty(text(word)?))
            }
            ExtendedTestExpr::UnaryTest(..) => return None,
            ExtendedTestExpr::BinaryTest(predicate, left, right) => {
                let compares = |holds| {
                    let left = Number::read(&left.value, options)?;
                    let right = Number::read(&right.value, options)?;
                    Some(Self::Compares(left, holds, right))
                };
                let same = || {
                    let (left, right) = (text(left)?, text(right)?);
                    Some(match words::glob(&right) {
                        Some(glob) => Self::Matches(left, glob),
                        None => Self::Same(left, right),
                    })
                };
                match predicate {
                    BinaryPredicate::StringExactlyMatchesPattern
                    | BinaryPredicate::StringExactlyMatchesPatternWrittenShort
                    | BinaryPredicate::StringExactlyMatchesString => same()?,
                    BinaryPredicate::StringDoesNotExactlyMatchPattern
                    | BinaryPredicate::StringDoesNotExactlyMatchString => not(same()?),
                    BinaryPredicate::StringMatchesRegex => Self::Fits(text(left)?, text(right)?),
                    BinaryPredicate::ArithmeticEqualTo => compares(Ordering::is_eq)?,
                    BinaryPredicate::ArithmeticNotEqualTo => compares(Ordering::is_ne)?,
                    BinaryPredicate::ArithmeticLessThan => compares(Ordering::is_lt)?,
                    BinaryPredicate::ArithmeticLessThanOrEqualTo => compares(Ordering::is_le)?,
                    BinaryPredicate::ArithmeticGreaterThan => compares(Ordering::is_gt)?,
                    BinaryPredicate::ArithmeticGreaterThanOrEqualTo => compares(Ordering::is_ge)?,
                    _ => return None,
                }
            }
        })
    }

    /// Returns whether there's a regular expression in it.
    fn has_regex(&self) -> bool {
        match self {
            Self::And(parts) | Self::Or(parts) => parts.iter().any(Self::has_regex),
            Self::Not(test) => test.has_regex(),
            Self::Fits(..) => true,
            Self::IsEmpty(_) | Self::Matches(..) | Self::Same(..) | Self::Compares(..) => false,
        }
    }

    /// Returns whether it holds, or nothing, with nothing done, if that takes the long way.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    pub(super) fn holds(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
    ) -> Option<bool> {
        Some(match self {
            Self::And(parts) => parts[0].holds(shell)? && parts[1].holds(shell)?,
            Self::Or(parts) => parts[0].holds(shell)? || parts[1].holds(shell)?,
            Self::Not(test) => !test.holds(shell)?,
            Self::IsEmpty(pieces) => words::whole(pieces, shell)?.is_empty(),
            Self::Matches(..) | Self::Same(..) if shell.options().case_insensitive_conditionals => {
                return None;
            }
            Self::Matches(pieces, glob) => glob.matches(&words::whole(pieces, shell)?)?,
            Self::Same(left, right) => {
                let left = words::whole(left, shell)?;
                left == words::whole_and_plain(right, shell)?
            }
            Self::Fits(text, pattern) => {
                let text = words::whole(text, shell)?;
                let pattern = regex::pattern_of(pattern.iter().map(|piece| piece.part(shell)))?;
                if !text.is_ascii() {
                    return None;
                }
                let is_caseless = shell.options().case_insensitive_conditionals;
                let found = regex::found_in(pattern, (is_caseless, false), true, &text).ok()?;
                let holds = found.is_some();
                regex::keep(shell, found).ok()?;
                holds
            }
            Self::Compares(left, holds, right) => {
                let left = left.value(shell)?;
                holds(left.cmp(&right.value(shell)?))
            }
        })
    }
}

impl Number {
    /// Reads one. Returns nothing for one that always takes the long way.
    ///
    /// # Arguments
    ///
    /// * `text` - What stands for it.
    /// * `options` - How words are read.
    fn read(text: &str, options: &ParserOptions) -> Option<Self> {
        if let Some(expr) = Expr::read(text, options) {
            return Some(Self::Expr(expr));
        }
        words::read_text(text, options).map(Self::Text)
    }

    /// Returns it, or nothing if that takes the long way.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    fn value(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Option<i64> {
        match self {
            Self::Expr(expr) => expr.value(shell),
            Self::Text(pieces) => arith::decimal(&words::whole(pieces, shell)?),
        }
    }
}
