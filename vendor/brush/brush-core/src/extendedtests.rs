use std::borrow::Cow;

use brush_parser::ast;

use crate::{
    ExecutionParameters, Shell, ShellFd, arithmetic, env, error, expansion, extensions, filetests,
    namedoptions, patterns, places, rawbytes, regex, stack,
};

/// Works out a `[[ … ]]`.
///
/// # Arguments
///
/// * `expr` - What's in it.
/// * `shell` - The shell.
/// * `params` - The parameters of the command.
pub(crate) async fn eval_extended_test_expr(
    expr: &ast::ExtendedTestExpr,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<bool, error::Error> {
    evaluate_test(expr, false, shell, params).await
}

/// Works out a test, or some joined.
///
/// # Arguments
///
/// * `expr` - It.
/// * `is_inverted` - Whether a `!` is right before it. Its caller sees to that.
/// * `shell` - The shell.
/// * `params` - The parameters of the command.
#[allow(clippy::double_must_use)]
#[async_recursion::async_recursion]
async fn evaluate_test(
    expr: &ast::ExtendedTestExpr,
    is_inverted: bool,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<bool, error::Error> {
    match expr {
        ast::ExtendedTestExpr::UnaryTest(op, operand) => {
            apply_unary_predicate(op, operand, is_inverted, shell, params).await
        }
        ast::ExtendedTestExpr::BinaryTest(op, left, right) => {
            apply_binary_predicate(op, [left, right], is_inverted, shell, params).await
        }
        ast::ExtendedTestExpr::And(left, right) => {
            let result = stack::roomy(evaluate_test(left, false, shell, params)).await?
                && stack::roomy(evaluate_test(right, false, shell, params)).await?;
            Ok(result)
        }
        ast::ExtendedTestExpr::Or(left, right) => {
            let result = stack::roomy(evaluate_test(left, false, shell, params)).await?
                || stack::roomy(evaluate_test(right, false, shell, params)).await?;
            Ok(result)
        }
        ast::ExtendedTestExpr::Not(expr) => {
            let result = stack::roomy(evaluate_test(expr, !is_inverted, shell, params)).await?;
            Ok(!result)
        }
        ast::ExtendedTestExpr::Parenthesized(expr) => {
            stack::roomy(evaluate_test(expr, false, shell, params)).await
        }
    }
}

/// Shows a test that is about to be made, as bash does: with what its words have become, and no
/// quotes around them.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The parameters of the command.
/// * `is_inverted` - Whether there's a `!` before it.
/// * `test` - Its operator and operands, in their order.
async fn trace_test(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    is_inverted: bool,
    test: [&str; 3],
) {
    let mark = if is_inverted { "! " } else { "" };
    let [first, second, third] = test;
    let text = std::format!("[[ {mark}{first} {second}{third} ]]");
    shell.trace_command(params, text).await;
}

/// Returns an operand as [`trace_test`] shows it.
///
/// # Arguments
///
/// * `operand` - It.
const fn shown(operand: &str) -> &str {
    if operand.is_empty() { "''" } else { operand }
}

async fn apply_unary_predicate(
    op: &ast::UnaryPredicate,
    operand: &ast::Word,
    is_inverted: bool,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<bool, error::Error> {
    let expanded_operand = expansion::basic_expand_word(shell, params, operand).await?;

    if shell.options().print_commands_and_arguments {
        let test = [&*op.to_string(), shown(&expanded_operand), ""];
        trace_test(shell, params, is_inverted, test).await;
    }

    if matches!(op, ast::UnaryPredicate::ShellVariableIsSetAndAssigned) {
        // As in bash, a key is expanded once more unless the word itself has its bracket.
        let quoted = quoted_text(&operand.value);
        let Some((name, rest)) = quoted.unwrap_or(&operand.value).split_once('[') else {
            return is_set(shell, params, &expanded_operand, false).await;
        };
        let is_element = env::valid_variable_name(name);
        if let Some(key) = rest
            .strip_suffix(']')
            .filter(|_| quoted.is_some() && is_element)
        {
            let key = expansion::basic_expand_word(shell, params, key).await?;
            let element = std::format!("{name}[{key}]");
            return is_set(shell, params, &element, true).await;
        }
        return is_set(shell, params, &expanded_operand, is_element).await;
    }
    apply_unary_predicate_to_str(op, expanded_operand.as_str(), shell, params).await
}

/// Returns an expression without the single quotes in the subscripts of its first array, unless
/// that's an associative one.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `text` - The expression.
fn without_subscript_quotes<'a>(
    shell: &Shell<impl extensions::ShellExtensions>,
    text: &'a str,
) -> Cow<'a, str> {
    let is_in_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let parts = text
        .split_once('[')
        .and_then(|(before, rest)| Some((before, rest.rsplit_once(']')?)));
    let Some((before, (subscript, after))) = parts else {
        return text.into();
    };
    let name = before.rsplit(|c| !is_in_name(c)).next().unwrap_or_default();
    if places::is_keyed(shell, name) {
        return text.into();
    }
    std::format!("{before}[{}]{after}", subscript.replace('\'', "")).into()
}

/// Returns what stands between the quotes of a word that's all in one pair of double quotes.
///
/// # Arguments
///
/// * `word` - The word, as written.
fn quoted_text(word: &str) -> Option<&str> {
    let text = word.strip_prefix('"')?.strip_suffix('"')?;
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'\\' => {
                bytes.next()?;
            }
            b'"' | b'`' => return None,
            _ => (),
        }
    }
    Some(text)
}

/// Returns whether a variable, an array's element or a positional parameter is set.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The parameters of the command that asks.
/// * `operand` - Its name: `x`, `a[1]` or `1`.
/// * `is_word_expanded` - Whether the key of an associative array is taken as it is.
async fn is_set(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    operand: &str,
    is_word_expanded: bool,
) -> Result<bool, error::Error> {
    if let Ok(position) = operand.parse::<usize>() {
        return Ok(position == 0 || position <= shell.current_shell_args().len());
    }

    let Some((array, subscript)) = env::split_element(operand) else {
        return Ok(match shell.env().get(operand) {
            // An array's name alone stands for its first element.
            Some((_, var)) if var.value().is_array() => var.value().get_at("0", shell)?.is_some(),
            Some((_, var)) => var.value().is_set(),
            None => false,
        });
    };

    let Some((_, var)) = shell.env().get(array) else {
        return Ok(false);
    };
    let is_associative = var.value().is_associative_array();
    if matches!(subscript, "@" | "*") && !is_associative {
        return Ok(!var.value().element_keys(shell).is_empty());
    }

    let key = if is_word_expanded {
        places::find_expanded_key(shell, params, array, subscript).await
    } else {
        places::find_given_key(shell, params, array, subscript).await
    };
    let key = match key {
        Ok(key) => key,
        Err(err) if matches!(err.kind(), error::ErrorKind::BadArraySubscript(_)) => {
            shell.complain(params, None, format_args!("{err}"));
            return Ok(false);
        }
        Err(err) => return Err(err),
    };
    let Some((_, var)) = shell.env().get(array) else {
        return Ok(false);
    };
    if let Ok(element) = var.value().get_at(&key, shell) {
        return Ok(element.is_some());
    }
    shell.complain(params, None, format_args!("{array}: bad array subscript"));
    Ok(false)
}

pub(crate) async fn apply_unary_predicate_to_str(
    op: &ast::UnaryPredicate,
    operand: &str,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<bool, error::Error> {
    if let Some(answer) = filetests::of_one(op, shell, params, operand) {
        return Ok(answer);
    }
    match op {
        ast::UnaryPredicate::StringHasNonZeroLength => Ok(!operand.is_empty()),
        ast::UnaryPredicate::StringHasZeroLength => Ok(operand.is_empty()),
        ast::UnaryPredicate::FdIsOpenTerminal => {
            // Trim whitespace before parsing, matching bash behavior.
            if let Ok(fd) = operand.trim().parse::<ShellFd>() {
                if let Some(open_file) = params.try_fd(shell, fd) {
                    Ok(open_file.is_terminal())
                } else {
                    Ok(false)
                }
            } else {
                Ok(false)
            }
        }
        ast::UnaryPredicate::ShellOptionEnabled => {
            let shopt_name = operand;
            if let Some(option) =
                namedoptions::options(namedoptions::ShellOptionKind::SetO).get(shopt_name)
            {
                Ok(option.get(shell.options()))
            } else {
                Ok(false)
            }
        }
        ast::UnaryPredicate::ShellVariableIsSetAndAssigned => {
            is_set(shell, params, operand, false).await
        }
        ast::UnaryPredicate::ShellVariableIsSetAndNameRef => Ok(shell
            .env()
            .get_own(operand)
            .and_then(|(_, var)| var.reference_target())
            .is_some_and(|target| !target.is_empty())),
        _ => error::unimp("unsupported test unary predicate"),
    }
}

/// Expands an operand of a comparison of numbers.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The parameters of the command.
/// * `operand` - The operand.
async fn expand_number(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    operand: &ast::Word,
) -> Result<String, error::Error> {
    // As in bash, the quotes in a subscript that's within double quotes are gone too.
    let quoted = quoted_text(&operand.value).filter(|text| text.contains('['));
    let expanded = if let Some(text) = quoted.filter(|text| text.contains('\'')) {
        let text = without_subscript_quotes(shell, text);
        arithmetic::expand(shell, params, &text).await
    } else {
        expansion::basic_expand_word(shell, params, operand).await
    };
    expanded.map_err(|error| arithmetic::in_command("[[", error))
}

/// Works out an operand of a comparison of numbers.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The parameters of the command.
/// * `operand` - The operand, expanded.
async fn evaluate(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    operand: &str,
) -> Result<i64, error::Error> {
    let value = arithmetic::evaluate_expanded(shell, params, None, operand).await;
    value.map_err(|error| arithmetic::in_command("[[", error))
}

/// Returns whether two numbers compare as an operator asks, if it's one that compares numbers.
///
/// # Arguments
///
/// * `op` - The operator.
const fn of_numbers(op: &ast::BinaryPredicate) -> Option<fn(&i64, &i64) -> bool> {
    Some(match op {
        ast::BinaryPredicate::ArithmeticEqualTo => i64::eq,
        ast::BinaryPredicate::ArithmeticNotEqualTo => i64::ne,
        ast::BinaryPredicate::ArithmeticLessThan => i64::lt,
        ast::BinaryPredicate::ArithmeticLessThanOrEqualTo => i64::le,
        ast::BinaryPredicate::ArithmeticGreaterThan => i64::gt,
        ast::BinaryPredicate::ArithmeticGreaterThanOrEqualTo => i64::ge,
        _ => return None,
    })
}

async fn apply_binary_predicate(
    op: &ast::BinaryPredicate,
    [left, right]: [&ast::Word; 2],
    is_inverted: bool,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<bool, error::Error> {
    let is_traced = shell.options().print_commands_and_arguments;
    let name = std::format!("{op} ");

    if let Some(compares) = of_numbers(op) {
        let left = expand_number(shell, params, left).await?;
        let right = expand_number(shell, params, right).await?;
        if is_traced {
            let test = [shown(&left), &name, shown(&right)];
            trace_test(shell, params, is_inverted, test).await;
        }
        let left = evaluate(shell, params, &left).await?;
        let right = evaluate(shell, params, &right).await?;
        return Ok(compares(&left, &right));
    }

    let s = expansion::basic_expand_word(shell, params, left).await?;
    match op {
        ast::BinaryPredicate::StringMatchesRegex => {
            let regex = expansion::basic_expand_regex(shell, params, right)
                .await?
                .set_multiline(true);
            if is_traced {
                let asked = regex.shown();
                let test = [shown(&s), &name, shown(&asked)];
                trace_test(shell, params, is_inverted, test).await;
            }

            let found = regex.matches(&shell.characters(&s), shell.counts_bytes())?;
            let found: regex::Found =
                found.map(|texts| texts.into_iter().map(rawbytes::rejoin).collect());
            let matches = found.is_some();
            regex::keep(shell, found)?;

            Ok(matches)
        }
        // N.B. The "=", "==", and "!=" operators don't compare 2 strings; they check
        // for whether the lefthand operand (a string) is matched by the righthand
        // operand (treated as a shell pattern).
        ast::BinaryPredicate::StringExactlyMatchesPattern
        | ast::BinaryPredicate::StringExactlyMatchesPatternWrittenShort
        | ast::BinaryPredicate::StringDoesNotExactlyMatchPattern => {
            let pattern = expansion::basic_expand_pattern(shell, params, right)
                .await?
                .set_extended_globbing(shell.options().extended_globbing)
                .set_case_insensitive(shell.options().case_insensitive_conditionals);
            if is_traced {
                let asked = pattern.shown();
                let test = [shown(&s), &name, shown(&asked)];
                trace_test(shell, params, is_inverted, test).await;
            }

            let matches = pattern.exactly_matches(&shell.characters(&s))?;
            let is_asked_for =
                !matches!(op, ast::BinaryPredicate::StringDoesNotExactlyMatchPattern);
            Ok(matches == is_asked_for)
        }
        _ => {
            let right = expansion::basic_expand_word(shell, params, right).await?;
            if is_traced {
                let test = [shown(&s), &name, shown(&right)];
                trace_test(shell, params, is_inverted, test).await;
            }
            // Files are looked up as the shell sees them; what is left compares texts.
            apply_binary_predicate_to_strs(op, &s, &right, shell, params)
        }
    }
}

pub(crate) fn apply_binary_predicate_to_strs(
    op: &ast::BinaryPredicate,
    left: &str,
    right: &str,
    shell: &Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<bool, error::Error> {
    if let Some(answer) = filetests::of_two(op, shell, params, left, right) {
        return Ok(answer);
    }
    match op {
        ast::BinaryPredicate::LeftSortsBeforeRight => {
            // TODO(test): According to docs, should be lexicographical order of the current locale.
            Ok(left < right)
        }
        ast::BinaryPredicate::LeftSortsAfterRight => {
            // TODO(test): According to docs, should be lexicographical order of the current locale.
            Ok(left > right)
        }
        ast::BinaryPredicate::ArithmeticEqualTo => {
            apply_test_binary_arithmetic_predicate(left, right, |left, right| left == right)
        }
        ast::BinaryPredicate::ArithmeticNotEqualTo => {
            apply_test_binary_arithmetic_predicate(left, right, |left, right| left != right)
        }
        ast::BinaryPredicate::ArithmeticLessThan => {
            apply_test_binary_arithmetic_predicate(left, right, |left, right| left < right)
        }
        ast::BinaryPredicate::ArithmeticLessThanOrEqualTo => {
            apply_test_binary_arithmetic_predicate(left, right, |left, right| left <= right)
        }
        ast::BinaryPredicate::ArithmeticGreaterThan => {
            apply_test_binary_arithmetic_predicate(left, right, |left, right| left > right)
        }
        ast::BinaryPredicate::ArithmeticGreaterThanOrEqualTo => {
            apply_test_binary_arithmetic_predicate(left, right, |left, right| left >= right)
        }
        ast::BinaryPredicate::StringExactlyMatchesPattern
        | ast::BinaryPredicate::StringExactlyMatchesPatternWrittenShort => {
            let pattern = patterns::Pattern::from(&*shell.characters(right))
                .set_extended_globbing(shell.options().extended_globbing)
                .set_case_insensitive(shell.options().case_insensitive_conditionals);

            pattern.exactly_matches(&shell.characters(left))
        }
        ast::BinaryPredicate::StringDoesNotExactlyMatchPattern => {
            let pattern = patterns::Pattern::from(&*shell.characters(right))
                .set_extended_globbing(shell.options().extended_globbing)
                .set_case_insensitive(shell.options().case_insensitive_conditionals);

            let eq = pattern.exactly_matches(&shell.characters(left))?;
            Ok(!eq)
        }
        ast::BinaryPredicate::StringExactlyMatchesString => Ok(left == right),
        ast::BinaryPredicate::StringDoesNotExactlyMatchString => Ok(left != right),
        _ => error::unimp("unsupported test binary predicate"),
    }
}

fn apply_test_binary_arithmetic_predicate(
    left: &str,
    right: &str,
    op: fn(i64, i64) -> bool,
) -> Result<bool, error::Error> {
    Ok(op(parse_test_integer(left)?, parse_test_integer(right)?))
}

/// Parses an operand of an arithmetic comparison in a test command. Like bash, an operand that
/// isn't an integer is an error, not just a false result.
fn parse_test_integer(s: &str) -> Result<i64, error::Error> {
    // We trim leading/trailing whitespace (including newlines) before parsing integers.
    s.trim()
        .parse()
        .map_err(|_| error::ErrorKind::IntegerExpressionExpected(s.to_owned()).into())
}
