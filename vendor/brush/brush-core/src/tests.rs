//! Shell test conditional expressions

use brush_parser::ast::{BinaryPredicate, UnaryPredicate};

use crate::{ExecutionParameters, Shell, error, extendedtests, extensions, filetests, stack};

/// Evaluate the given test expression within the provided shell and
/// execution context. Returns true if the expression evaluates to true,
/// false otherwise.
///
/// # Arguments
///
/// * `expr` - The test expression to evaluate.
/// * `shell` - The shell context in which to evaluate the expression.
/// * `params` - The execution parameters to use during evaluation.
pub async fn eval_expr(
    expr: &brush_parser::ast::TestExpr,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<bool, error::Error> {
    match expr {
        brush_parser::ast::TestExpr::False => Ok(false),
        brush_parser::ast::TestExpr::Literal(s) => Ok(!s.is_empty()),
        // Like bash, both sides are always evaluated, so an invalid operand on either side is
        // reported even when the other side decides the result.
        brush_parser::ast::TestExpr::And(left, right) => {
            let left = stack::roomy(Box::pin(eval_expr(left, shell, params))).await?;
            let right = stack::roomy(Box::pin(eval_expr(right, shell, params))).await?;
            Ok(left && right)
        }
        brush_parser::ast::TestExpr::Or(left, right) => {
            let left = stack::roomy(Box::pin(eval_expr(left, shell, params))).await?;
            let right = stack::roomy(Box::pin(eval_expr(right, shell, params))).await?;
            Ok(left || right)
        }
        brush_parser::ast::TestExpr::Not(expr) => {
            Ok(!stack::roomy(Box::pin(eval_expr(expr, shell, params))).await?)
        }
        brush_parser::ast::TestExpr::Parenthesized(expr) => {
            stack::roomy(Box::pin(eval_expr(expr, shell, params))).await
        }
        brush_parser::ast::TestExpr::UnaryTest(op, operand) => {
            extendedtests::apply_unary_predicate_to_str(op, operand, shell, params).await
        }
        brush_parser::ast::TestExpr::BinaryTest(op, left, right) => {
            extendedtests::apply_binary_predicate_to_strs(op, left, right, shell, params)
        }
    }
}

/// Evaluates a test of at most four words at once. Returns nothing for one that takes more than
/// looking at them: the whole of `test` says what it comes to then, or what is wrong with it.
///
/// # Arguments
///
/// * `words` - The words.
/// * `shell` - The shell.
/// * `params` - The parameters of the command.
pub fn eval_quickly(
    words: &[String],
    shell: &Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Option<bool> {
    match words {
        [] => Some(false),
        [word] => Some(!word.is_empty()),
        [test, word] => match test.as_str() {
            "!" => Some(word.is_empty()),
            "-n" => Some(!word.is_empty()),
            "-z" => Some(word.is_empty()),
            test => filetests::of_one(&of_a_file(test)?, shell, params, word),
        },
        [left, test, right] => match compare(left, test, right, shell, params) {
            None if left == "!" => eval_quickly(words.get(1..)?, shell, params).map(|holds| !holds),
            answer => answer,
        },
        [not, left, test, right] if not == "!" => {
            compare(left, test, right, shell, params).map(|holds| !holds)
        }
        _ => None,
    }
}

/// Returns the test of a file that a word is.
///
/// # Arguments
///
/// * `word` - The word.
fn of_a_file(word: &str) -> Option<UnaryPredicate> {
    Some(match word {
        "-e" => UnaryPredicate::FileExists,
        "-f" => UnaryPredicate::FileExistsAndIsRegularFile,
        "-d" => UnaryPredicate::FileExistsAndIsDir,
        "-r" => UnaryPredicate::FileExistsAndIsReadable,
        "-w" => UnaryPredicate::FileExistsAndIsWritable,
        "-x" => UnaryPredicate::FileExistsAndIsExecutable,
        "-s" => UnaryPredicate::FileExistsAndIsNotZeroLength,
        "-L" | "-h" => UnaryPredicate::FileExistsAndIsSymlink,
        _ => return None,
    })
}

/// Compares two words as a third says. Returns nothing if it says something else, or if they are to
/// be numbers and aren't.
///
/// # Arguments
///
/// * `left` - The first word.
/// * `test` - How to compare them.
/// * `right` - The second word.
/// * `shell` - The shell.
/// * `params` - The parameters of the command.
fn compare(
    left: &str,
    test: &str,
    right: &str,
    shell: &Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Option<bool> {
    let numbers = || {
        let number = |word: &str| word.trim_ascii().parse::<i64>().ok();
        Some((number(left)?, number(right)?))
    };
    match test {
        "=" | "==" => Some(left == right),
        "!=" => Some(left != right),
        "-eq" => numbers().map(|(left, right)| left == right),
        "-ne" => numbers().map(|(left, right)| left != right),
        "-lt" => numbers().map(|(left, right)| left < right),
        "-le" => numbers().map(|(left, right)| left <= right),
        "-gt" => numbers().map(|(left, right)| left > right),
        "-ge" => numbers().map(|(left, right)| left >= right),
        "-nt" | "-ot" | "-ef" => {
            let test = match test {
                "-nt" => BinaryPredicate::LeftFileIsNewerOrExistsWhenRightDoesNot,
                "-ot" => BinaryPredicate::LeftFileIsOlderOrDoesNotExistWhenRightDoes,
                _ => BinaryPredicate::FilesReferToSameDeviceAndInodeNumbers,
            };
            filetests::of_two(&test, shell, params, left, right)
        }
        _ => None,
    }
}
