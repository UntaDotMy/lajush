//! Parser for shell test commands.

use crate::ast::{self, TestExpr};
use crate::error::TestCommandParseError;
use crate::stack::{self, Branch};

/// Parses a test command expression, as bash does: what up to four words mean depends on how many
/// there are, and more are an expression of any length.
///
/// # Arguments
///
/// * `input` - The test command expression to parse, in string form.
pub fn parse<S: AsRef<str>>(input: &[S]) -> Result<TestExpr, TestCommandParseError> {
    let words: Vec<&str> = input.iter().map(AsRef::as_ref).collect();
    let read = || Words { words: &words }.whole();
    stack::reading(read).ok_or(TestCommandParseError::TooDeep)?
}

/// The words that haven't been read yet.
#[derive(Clone, Copy)]
struct Words<'a> {
    words: &'a [&'a str],
}

/// What's read of a test, or bash's words for what's wrong with it.
type Read<T = TestExpr> = Result<T, TestCommandParseError>;

fn wrong<T>(what: impl Into<String>) -> Read<T> {
    Err(TestCommandParseError::Syntax(what.into()))
}

fn not(expr: TestExpr) -> TestExpr {
    TestExpr::Not(Branch::new(expr))
}

fn literal(word: &str) -> TestExpr {
    TestExpr::Literal(word.to_owned())
}

impl<'a> Words<'a> {
    fn whole(mut self) -> Read {
        match *self.words {
            [] => return Ok(TestExpr::False),
            [word] => return Ok(literal(word)),
            [_, _] => return self.two(),
            [_, _, _] => return self.three(),
            ["!", ref rest @ ..] if rest.len() == 3 => {
                return Words { words: rest }.three().map(not);
            }
            ["(", ref rest @ .., ")"] if rest.len() == 2 => return Words { words: rest }.two(),
            _ => (),
        }
        let expr = self.either()?;
        match self.words.first() {
            None => Ok(expr),
            Some(word) if word.starts_with('-') => {
                wrong(format!("syntax error: `{word}' unexpected"))
            }
            Some(_) => wrong("too many arguments"),
        }
    }

    fn two(self) -> Read {
        let [first, second] = *self.words else {
            return wrong("argument expected");
        };
        if first == "!" {
            return Ok(not(literal(second)));
        }
        unary(first).map_or_else(
            || wrong(format!("{first}: unary operator expected")),
            |operator| Ok(TestExpr::UnaryTest(operator, second.to_owned())),
        )
    }

    fn three(self) -> Read {
        let [first, second, third] = *self.words else {
            return wrong("argument expected");
        };
        let both = || (Branch::new(literal(first)), Branch::new(literal(third)));
        if let Some(operator) = binary(second) {
            let (left, right) = (first.to_owned(), third.to_owned());
            return Ok(TestExpr::BinaryTest(operator, left, right));
        }
        match (first, second, third) {
            (_, "-a", _) => Ok(TestExpr::And(both().0, both().1)),
            (_, "-o", _) => Ok(TestExpr::Or(both().0, both().1)),
            ("!", ..) => Words {
                words: &self.words[1..],
            }
            .two()
            .map(not),
            ("(", _, ")") => Ok(literal(second)),
            _ => wrong(format!("{second}: binary operator expected")),
        }
    }

    /// Takes the next word.
    fn next(&mut self) -> Read<&'a str> {
        let Some((word, rest)) = self.words.split_first() else {
            return wrong("argument expected");
        };
        self.words = rest;
        Ok(word)
    }

    /// Takes the next word if it's the given one.
    fn take(&mut self, word: &str) -> bool {
        let is_next = self.words.first() == Some(&word);
        if is_next {
            self.words = &self.words[1..];
        }
        is_next
    }

    /// Goes down one more level; see [`stack::reading`].
    fn level() -> Read<()> {
        if stack::may_nest() {
            Ok(())
        } else {
            Err(TestCommandParseError::TooDeep)
        }
    }

    /// Reads what `-o` joins, which binds less than `-a`.
    fn either(&mut self) -> Read {
        let mut expr = self.both()?;
        while self.take("-o") {
            expr = TestExpr::Or(Branch::new(expr), Branch::new(self.both()?));
        }
        Ok(expr)
    }

    /// Reads what `-a` joins.
    fn both(&mut self) -> Read {
        let mut expr = self.term()?;
        while self.take("-a") {
            expr = TestExpr::And(Branch::new(expr), Branch::new(self.term()?));
        }
        Ok(expr)
    }

    fn term(&mut self) -> Read {
        if self.take("!") {
            Self::level()?;
            return self.term().map(not);
        }
        if self.take("(") {
            Self::level()?;
            let expr = self.either()?;
            return match self.words.first() {
                None => wrong("`)' expected"),
                Some(&")") => {
                    self.next()?;
                    Ok(TestExpr::Parenthesized(Branch::new(expr)))
                }
                Some(word) => wrong(format!("`)' expected, found {word}")),
            };
        }
        if let [left, operator, right, rest @ ..] = self.words
            && let Some(operator) = binary(operator)
        {
            self.words = rest;
            let (left, right) = ((*left).to_owned(), (*right).to_owned());
            return Ok(TestExpr::BinaryTest(operator, left, right));
        }
        if let [operator, operand, rest @ ..] = self.words
            && let Some(operator) = unary(operator)
        {
            self.words = rest;
            return Ok(TestExpr::UnaryTest(operator, (*operand).to_owned()));
        }
        self.next().map(literal)
    }
}

/// Returns the test that a word is the operator of, with one operand.
fn unary(word: &str) -> Option<ast::UnaryPredicate> {
    Some(match word {
        "-a" => ast::UnaryPredicate::FileExists,
        "-b" => ast::UnaryPredicate::FileExistsAndIsBlockSpecialFile,
        "-c" => ast::UnaryPredicate::FileExistsAndIsCharSpecialFile,
        "-d" => ast::UnaryPredicate::FileExistsAndIsDir,
        "-e" => ast::UnaryPredicate::FileExists,
        "-f" => ast::UnaryPredicate::FileExistsAndIsRegularFile,
        "-g" => ast::UnaryPredicate::FileExistsAndIsSetgid,
        "-h" => ast::UnaryPredicate::FileExistsAndIsSymlink,
        "-k" => ast::UnaryPredicate::FileExistsAndHasStickyBit,
        "-n" => ast::UnaryPredicate::StringHasNonZeroLength,
        "-o" => ast::UnaryPredicate::ShellOptionEnabled,
        "-p" => ast::UnaryPredicate::FileExistsAndIsFifo,
        "-r" => ast::UnaryPredicate::FileExistsAndIsReadable,
        "-s" => ast::UnaryPredicate::FileExistsAndIsNotZeroLength,
        "-t" => ast::UnaryPredicate::FdIsOpenTerminal,
        "-u" => ast::UnaryPredicate::FileExistsAndIsSetuid,
        "-v" => ast::UnaryPredicate::ShellVariableIsSetAndAssigned,
        "-w" => ast::UnaryPredicate::FileExistsAndIsWritable,
        "-x" => ast::UnaryPredicate::FileExistsAndIsExecutable,
        "-z" => ast::UnaryPredicate::StringHasZeroLength,
        "-G" => ast::UnaryPredicate::FileExistsAndOwnedByEffectiveGroupId,
        "-L" => ast::UnaryPredicate::FileExistsAndIsSymlink,
        "-N" => ast::UnaryPredicate::FileExistsAndModifiedSinceLastRead,
        "-O" => ast::UnaryPredicate::FileExistsAndOwnedByEffectiveUserId,
        "-R" => ast::UnaryPredicate::ShellVariableIsSetAndNameRef,
        "-S" => ast::UnaryPredicate::FileExistsAndIsSocket,
        _ => return None,
    })
}

/// Returns the test that a word is the operator of, with two operands.
fn binary(word: &str) -> Option<ast::BinaryPredicate> {
    Some(match word {
        "==" => ast::BinaryPredicate::StringExactlyMatchesString,
        "-ef" => ast::BinaryPredicate::FilesReferToSameDeviceAndInodeNumbers,
        "-eq" => ast::BinaryPredicate::ArithmeticEqualTo,
        "-ge" => ast::BinaryPredicate::ArithmeticGreaterThanOrEqualTo,
        "-gt" => ast::BinaryPredicate::ArithmeticGreaterThan,
        "-le" => ast::BinaryPredicate::ArithmeticLessThanOrEqualTo,
        "-lt" => ast::BinaryPredicate::ArithmeticLessThan,
        "-ne" => ast::BinaryPredicate::ArithmeticNotEqualTo,
        "-nt" => ast::BinaryPredicate::LeftFileIsNewerOrExistsWhenRightDoesNot,
        "-ot" => ast::BinaryPredicate::LeftFileIsOlderOrDoesNotExistWhenRightDoes,
        "=" => ast::BinaryPredicate::StringExactlyMatchesString,
        "!=" => ast::BinaryPredicate::StringDoesNotExactlyMatchString,
        "<" => ast::BinaryPredicate::LeftSortsBeforeRight,
        ">" => ast::BinaryPredicate::LeftSortsAfterRight,
        _ => return None,
    })
}
