//! Arithmetic with whole numbers and plain variables, read once and then worked out in place.

use std::borrow::Cow;

use brush_parser::ParserOptions;
use brush_parser::ast::{
    ArithmeticExpr, ArithmeticSubscript, ArithmeticTarget, BinaryOperator, UnaryAssignmentOperator,
    UnaryOperator,
};

use super::Before;
use super::words::{self, Piece};
use crate::variables::ShellValue;
use crate::{Shell, arithmetic, extensions};

/// How deep an expression may nest to be read here.
const MOST_NESTED: usize = 64;

/// What the stand-ins for `$name` start with in the text that the grammar reads.
const STAND_IN: &str = "__given_";

/// An expression that changes nothing.
pub(super) enum Expr {
    /// A number.
    Number(i64),
    /// A variable that is written without a `$`.
    Variable(String),
    /// An element of an array.
    Element(String, Box<Index>),
    /// What a `$` starts, and whether a sign is right before it.
    Given(Box<Piece>, bool),
    /// An operator and its operand.
    Unary(UnaryOperator, Box<Self>),
    /// An operator and its operands.
    Binary(BinaryOperator, Box<Self>, Box<Self>),
    /// A condition, and what stands behind `?` and `:`.
    Choice(Box<[Self; 3]>),
}

/// An expression that may set variables, each only once all of its value is known.
pub(super) enum Sum {
    /// One that changes nothing.
    Value(Expr),
    /// `name=…` and `name+=…`.
    Set {
        /// What gets the number.
        target: Target,
        /// The operator before the `=`.
        operator: Option<BinaryOperator>,
        /// What is behind it.
        value: Expr,
    },
    /// `name++` and the like.
    Step {
        /// What gets the number.
        target: Target,
        /// What is added to it.
        by: i64,
        /// Whether the value is the one before that.
        gives_old: bool,
    },
    /// Several, with commas between them.
    All(Vec<Self>),
}

impl Expr {
    /// Reads an expression that changes nothing. Returns nothing for any other.
    ///
    /// # Arguments
    ///
    /// * `text` - The expression as it's written.
    /// * `options` - How words are read.
    pub(super) fn read(text: &str, options: &ParserOptions) -> Option<Self> {
        match Sum::read(text, options)? {
            Sum::Value(value) => Some(value),
            _ => None,
        }
    }

    /// Makes one of what the grammar read.
    ///
    /// # Arguments
    ///
    /// * `expr` - What it read.
    /// * `given` - What the stand-ins in it are for.
    /// * `depth` - How deep it's in others.
    fn of(expr: &ArithmeticExpr, given: &mut [Option<Self>], depth: usize) -> Option<Self> {
        if depth > MOST_NESTED {
            return None;
        }
        let mut part = |expr: &ArithmeticExpr| Self::of(expr, given, depth + 1);
        Some(match expr {
            ArithmeticExpr::Literal(number) => Self::Number(*number),
            ArithmeticExpr::Reference(ArithmeticTarget::Variable(name)) => {
                match name.strip_prefix(STAND_IN) {
                    Some(place) => given.get_mut(place.parse::<usize>().ok()?)?.take()?,
                    None => Self::Variable(name.clone()),
                }
            }
            ArithmeticExpr::Reference(ArithmeticTarget::ArrayElement(name, subscript)) => {
                if subscript.key.is_empty() {
                    return None;
                }
                let place = part(subscript.index.as_deref()?)?;
                let is_key = is_key(subscript);
                Self::Element(own_name(name)?, Box::new(Index { place, is_key }))
            }
            ArithmeticExpr::UnaryOp(operator, operand) => {
                Self::Unary(*operator, Box::new(part(operand)?))
            }
            ArithmeticExpr::BinaryOp(operator, left, right) => {
                let left = Box::new(part(left)?);
                Self::Binary(*operator, left, Box::new(part(right)?))
            }
            ArithmeticExpr::Conditional(condition, then, other) => {
                Self::Choice(Box::new([part(condition)?, part(then)?, part(other)?]))
            }
            ArithmeticExpr::Assignment(..)
            | ArithmeticExpr::BinaryAssignment(..)
            | ArithmeticExpr::UnaryAssignment(..) => return None,
        })
    }

    /// Works it out. Returns nothing if there is more to it than numbers in plain variables, or
    /// something wrong with it.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    pub(super) fn value(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Option<i64> {
        Some(match self {
            Self::Number(number) => *number,
            Self::Variable(name) => number_in(shell, name)?,
            Self::Element(name, index) => element(shell, name, index)?,
            Self::Given(piece, is_after_sign) => {
                let text = piece.text(shell)?;
                let number = decimal(&text).filter(|_| !text.is_empty())?;
                if number < 0 && *is_after_sign {
                    return None;
                }
                number
            }
            Self::Unary(operator, operand) => {
                let operand = operand.value(shell)?;
                match operator {
                    UnaryOperator::UnaryPlus => operand,
                    UnaryOperator::UnaryMinus => operand.wrapping_neg(),
                    UnaryOperator::BitwiseNot => !operand,
                    UnaryOperator::LogicalNot => i64::from(operand == 0),
                }
            }
            Self::Binary(operator, left, right) => {
                let left = left.value(shell)?;
                match operator {
                    BinaryOperator::LogicalAnd if left == 0 => 0,
                    BinaryOperator::LogicalOr if left != 0 => 1,
                    BinaryOperator::LogicalAnd | BinaryOperator::LogicalOr => {
                        i64::from(right.value(shell)? != 0)
                    }
                    operator => arithmetic::calculate(*operator, left, right.value(shell)?).ok()?,
                }
            }
            Self::Choice(parts) => {
                let [condition, then, other] = &**parts;
                let chosen = if condition.value(shell)? != 0 {
                    then
                } else {
                    other
                };
                chosen.value(shell)?
            }
        })
    }
}

impl Sum {
    /// Reads an expression. Returns nothing for one that isn't worked out here.
    ///
    /// # Arguments
    ///
    /// * `text` - The expression as it's written.
    /// * `options` - How words are read.
    pub(super) fn read(text: &str, options: &ParserOptions) -> Option<Self> {
        if text.contains(['"', '\'', '\\', '`']) || text.contains(STAND_IN) {
            return None;
        }
        let (text, mut given) = with_stand_ins(text, options)?;
        let expr = brush_parser::arithmetic::parse(&text).ok()?;
        Self::of(&expr, &mut given, 0)
    }

    /// Makes one of what the grammar read.
    ///
    /// # Arguments
    ///
    /// * `expr` - What it read.
    /// * `given` - What the stand-ins in it are for.
    /// * `depth` - How deep it's in others.
    fn of(expr: &ArithmeticExpr, given: &mut [Option<Expr>], depth: usize) -> Option<Self> {
        if depth > MOST_NESTED {
            return None;
        }
        let mut target = |target: &ArithmeticTarget| {
            Some(match target {
                ArithmeticTarget::Variable(name) => Target::Variable(own_name(name)?),
                ArithmeticTarget::ArrayElement(name, subscript) => {
                    if subscript.key.is_empty() {
                        return None;
                    }
                    let place = Expr::of(subscript.index.as_deref()?, given, depth + 1)?;
                    let is_key = is_key(subscript);
                    Target::Element(own_name(name)?, Index { place, is_key })
                }
            })
        };
        Some(match expr {
            ArithmeticExpr::Assignment(name, value) => Self::Set {
                target: target(name)?,
                operator: None,
                value: Expr::of(value, given, depth + 1)?,
            },
            ArithmeticExpr::BinaryAssignment(operator, name, value) => Self::Set {
                target: target(name)?,
                operator: Some(*operator),
                value: Expr::of(value, given, depth + 1)?,
            },
            ArithmeticExpr::UnaryAssignment(operator, name) => {
                let (by, gives_old) = match operator {
                    UnaryAssignmentOperator::PrefixIncrement => (1, false),
                    UnaryAssignmentOperator::PrefixDecrement => (-1, false),
                    UnaryAssignmentOperator::PostfixIncrement => (1, true),
                    UnaryAssignmentOperator::PostfixDecrement => (-1, true),
                };
                let target = target(name)?;
                Self::Step {
                    target,
                    by,
                    gives_old,
                }
            }
            ArithmeticExpr::BinaryOp(BinaryOperator::Comma, left, right) => {
                let mut all = vec![];
                for part in [left, right] {
                    match Self::of(part, given, depth + 1)? {
                        Self::All(parts) => all.extend(parts),
                        // All that an array holds would have to be kept in case a later part fails.
                        Self::Set {
                            target: Target::Element(..),
                            ..
                        }
                        | Self::Step {
                            target: Target::Element(..),
                            ..
                        } => return None,
                        part => all.push(part),
                    }
                }
                Self::All(all)
            }
            expr => Self::Value(Expr::of(expr, given, depth)?),
        })
    }

    /// Works it out and sets its variables. Returns nothing, with all of them as they were, if
    /// there is more to it than numbers in plain variables, or something wrong with it.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    pub(super) fn work(&self, shell: &mut Shell<impl extensions::ShellExtensions>) -> Option<i64> {
        match self {
            Self::Value(value) => value.value(shell),
            Self::Set {
                target,
                operator,
                value,
            } => {
                let mut value = value.value(shell)?;
                if let Some(operator) = operator {
                    value = arithmetic::calculate(*operator, target.number(shell)?, value).ok()?;
                }
                target.set(shell, value)?;
                Some(value)
            }
            Self::Step {
                target,
                by,
                gives_old,
            } => {
                let old = target.number(shell)?;
                let new = old.wrapping_add(*by);
                target.set(shell, new)?;
                Some(if *gives_old { old } else { new })
            }
            Self::All(parts) => {
                let mut before = Before::default();
                let mut last = 0;
                for part in parts {
                    if let Self::Set { target, .. } | Self::Step { target, .. } = part
                        && let Target::Variable(name) = target
                    {
                        before.note(shell, name);
                    }
                    let Some(value) = part.work(shell) else {
                        before.restore(shell);
                        return None;
                    };
                    last = value;
                }
                Some(last)
            }
        }
    }
}

/// Returns whether what stands between brackets is just a name or a stand-in for something.
///
/// # Arguments
///
/// * `subscript` - It.
fn is_key(subscript: &ArithmeticSubscript) -> bool {
    matches!(
        subscript.index.as_deref(),
        Some(ArithmeticExpr::Reference(ArithmeticTarget::Variable(name))) if *name == subscript.key
    )
}

/// Returns the name, unless it's a stand-in: what is given may say another one.
///
/// # Arguments
///
/// * `name` - The name.
fn own_name(name: &str) -> Option<String> {
    (!name.starts_with(STAND_IN)).then(|| name.to_owned())
}

/// Puts names in the place of what each `$` in an expression starts, for the grammar to read it.
/// Returns what they stand for as well, or nothing if a `$` doesn't stand for a number of its own.
///
/// # Arguments
///
/// * `text` - The expression as it's written.
/// * `options` - How words are read.
fn with_stand_ins(text: &str, options: &ParserOptions) -> Option<(String, Vec<Option<Expr>>)> {
    let is_in_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '#' | '@');
    let mut read = String::with_capacity(text.len());
    let mut given = vec![];
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('$') {
        read.push_str(before);
        let length = if let Some(braced) = after.strip_prefix('{') {
            let (inner, _) = braced.split_once('}')?;
            if inner.contains(['$', '{']) {
                return None;
            }
            inner.len() + 2
        } else if after.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '#' | '?')) {
            1
        } else {
            let is_named = |c: char| c.is_ascii_alphanumeric() || c == '_';
            after.find(|c| !is_named(c)).unwrap_or(after.len())
        };
        let (parameter, behind) = after.split_at_checked(length)?;
        let is_apart = !parameter.is_empty()
            && !read.ends_with(is_in_name)
            && !behind.starts_with(|c| is_in_name(c) || c == '[' || c == '$');
        if !is_apart {
            return None;
        }
        let piece = words::parameter(&std::format!("${parameter}"), options)?;
        let is_after_sign = read.ends_with(['+', '-']);
        read.push_str(STAND_IN);
        read.push_str(&given.len().to_string());
        given.push(Some(Expr::Given(Box::new(piece), is_after_sign)));
        rest = behind;
    }
    read.push_str(rest);
    Some((read, given))
}

/// Returns the number in a variable, which is 0 if there's nothing in it. Returns nothing for a
/// variable that isn't plain, or has more than a number in it.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `name` - The variable.
fn number_in(shell: &Shell<impl extensions::ShellExtensions>, name: &str) -> Option<i64> {
    let value = shell.env().get_own(name).map(|(_, var)| var);
    match value.map(crate::ShellVariable::value) {
        Some(ShellValue::String(text)) if !value?.is_treated_as_nameref() => decimal(text),
        None | Some(ShellValue::Unset(_)) if !shell.options().treat_unset_variables_as_error => {
            Some(0)
        }
        _ => None,
    }
}

/// Reads a decimal number as it's written by the shell itself, and nothing at all as 0. Returns
/// nothing for any other text.
///
/// # Arguments
///
/// * `text` - The text.
pub(super) fn decimal(text: &str) -> Option<i64> {
    /// The most digits that are a number of 64 bits whatever they are.
    const MOST_DIGITS: usize = 18;

    let digits = text.strip_prefix('-').unwrap_or(text).as_bytes();
    if digits.len() > MOST_DIGITS || (digits.first() == Some(&b'0') && digits.len() > 1) {
        return None;
    }
    if digits.is_empty() {
        return text.is_empty().then_some(0);
    }
    let mut number = 0;
    for digit in digits {
        let digit = digit.wrapping_sub(b'0');
        if digit > 9 {
            return None;
        }
        number = number * 10 + i64::from(digit);
    }
    Some(if digits.len() < text.len() {
        -number
    } else {
        number
    })
}

/// The most digits that a number has.
const DIGITS: usize = 20;

/// Writes a number behind a text.
///
/// # Arguments
///
/// * `text` - The text.
/// * `number` - The number.
pub(crate) fn push_number(text: &mut String, number: i64) {
    if number < 0 {
        text.push('-');
    }
    let mut rest = number.unsigned_abs();
    let mut digits = ['0'; DIGITS];
    let mut start = DIGITS;
    while start == DIGITS || rest > 0 {
        start -= 1;
        // It's below 10.
        digits[start] = char::from(b'0' + (rest % 10).to_le_bytes()[0]);
        rest /= 10;
    }
    text.extend(&digits[start..]);
}

/// Returns the number in an element of an array, which is 0 if there is none. Returns nothing if it
/// has more than a number in it, or that can't be known here.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `name` - The array.
/// * `index` - What stands between the brackets.
fn element(
    shell: &Shell<impl extensions::ShellExtensions>,
    name: &str,
    index: &Index,
) -> Option<i64> {
    let element = words::element(shell, name, || index.place(shell), || index.key(shell)).ok()?;
    match element {
        Some(text) => decimal(text),
        None => (!shell.options().treat_unset_variables_as_error).then_some(0),
    }
}

/// What a sum sets.
pub(super) enum Target {
    /// A variable.
    Variable(String),
    /// An element of an array.
    Element(String, Index),
}

/// What stands between the brackets behind an array's name.
pub(super) struct Index {
    /// The place it names, in an indexed array.
    place: Expr,
    /// Whether it's a key too, in an associative one.
    is_key: bool,
}

impl Index {
    /// Returns the place, or nothing if that can't be known here.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    fn place(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Option<u64> {
        u64::try_from(self.place.value(shell)?).ok()
    }

    /// Returns the key, or nothing if that can't be known here.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    fn key<'a>(
        &'a self,
        shell: &'a Shell<impl extensions::ShellExtensions>,
    ) -> Option<Cow<'a, str>> {
        // Any other may stand for more, as the text is expanded once more.
        let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/');
        let key = match &self.place {
            Expr::Variable(name) if self.is_key => Cow::Borrowed(name.as_str()),
            Expr::Given(piece, _) if self.is_key => piece.text(shell)?,
            _ => return None,
        };
        (!key.is_empty() && key.chars().all(is_plain)).then_some(key)
    }
}

impl Target {
    /// Returns the number in it, as [`number_in`] and [`element`] do.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    fn number(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Option<i64> {
        match self {
            Self::Variable(name) => number_in(shell, name),
            Self::Element(name, index) => element(shell, name, index),
        }
    }

    /// Sets it to a number. Returns nothing, with nothing done, if it isn't plain.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `number` - The number.
    fn set<SE: extensions::ShellExtensions>(
        &self,
        shell: &mut Shell<SE>,
        number: i64,
    ) -> Option<()> {
        let value = match self {
            Self::Variable(name) => shell.env_mut().plain_or_new(name)?,
            Self::Element(name, index) => words::element_mut(
                shell,
                name,
                |shell| index.place(shell),
                |shell| index.key(shell).map(Cow::into_owned),
            )?,
        };
        value.clear();
        push_number(value, number);
        Some(())
    }
}
