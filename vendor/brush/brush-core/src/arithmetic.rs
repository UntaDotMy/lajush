//! Arithmetic evaluation

use std::borrow::Cow;

use crate::stack::{self, Branch};
use crate::{ExecutionParameters, Shell, env, error, expansion, extensions, variables};
use brush_parser::arithmetic::fault;
use brush_parser::ast;

/// Maximum recursion depth for arithmetic variable dereference chains
/// (e.g., a=b, b=c, c=a would cycle through variable dereferences).
const MAX_VARIABLE_DEREF_DEPTH: u32 = 1024;

/// What an expression reads or assigns to though there's no such element: as in bash, that's told
/// of and isn't an error.
#[derive(Clone, Debug)]
pub(crate) enum Misread {
    /// An element under whose subscript there can be nothing.
    Subscript(String),
    /// Something assigned to whose name isn't one, as `a[]` isn't.
    Name(String),
}

/// Represents an error that occurs during evaluation of an arithmetic expression.
#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    /// Division by zero.
    #[error("division by 0")]
    DivideByZero,

    /// Negative exponent.
    #[error("exponent less than 0")]
    NegativeExponent,

    /// Failed to assign to a variable, for the reason given.
    #[error("{0}")]
    AssignmentFailed(String),

    /// The variable to assign to can't be changed.
    #[error("{0}: readonly variable")]
    Readonly(String),

    /// Failed to parse an arithmetic expression.
    #[error("{text}", text = syntax_error(.0))]
    ParseError(String),

    /// Error expanding an unset variable.
    #[error("{0}: unbound variable")]
    ExpandingUnsetVariable(String),

    /// Expression recursion level exceeded.
    #[error("expression recursion level exceeded")]
    RecursionLimitExceeded,

    /// An error in the expression given.
    #[error("{text}", text = failure(.0, .1))]
    InExpression(String, Box<Self>),

    /// An error in the expression of a `((…))`, a `[[…]]` or a `${…:…}`.
    #[error("{0}: {1}")]
    InCommand(Cow<'static, str>, Box<Self>),

    /// An error in an array's subscript, which the rest of the line isn't run after.
    #[error("{0}")]
    InSubscript(Box<Self>),

    /// The subscript that the text given starts with doesn't end.
    #[error("bad array subscript (error token is \"{0}\")")]
    BadSubscript(String),
}

/// Says why an expression can't be read.
///
/// # Arguments
///
/// * `expression` - The expression.
fn syntax_error(expression: &str) -> String {
    fault::explain(expression, fault::Failure::Syntax)
        .unwrap_or_else(|| std::format!("{expression}: syntax error in expression"))
}

/// Says what an expression failed at.
///
/// # Arguments
///
/// * `expression` - The expression.
/// * `error` - What went wrong.
fn failure(expression: &str, error: &EvalError) -> String {
    let failure = match error {
        EvalError::DivideByZero => Some(fault::Failure::Division),
        EvalError::NegativeExponent => Some(fault::Failure::Exponent),
        _ => None,
    };
    failure
        .and_then(|failure| fault::explain(expression, failure))
        .unwrap_or_else(|| std::format!("{expression}: {error}"))
}

impl EvalError {
    /// Has an error say which expression it's in, if that isn't clear from it.
    ///
    /// # Arguments
    ///
    /// * `expression` - The expression.
    #[must_use]
    pub fn within(self, expression: &str) -> Self {
        match self {
            Self::DivideByZero
            | Self::NegativeExponent
            | Self::RecursionLimitExceeded
            | Self::BadSubscript(_) => {
                Self::InExpression(without_blanks(expression).to_owned(), Box::new(self))
            }
            _ => self,
        }
    }
}

/// Has an error in an expression say in which command it is, as bash does for a `((…))`; it doesn't
/// where a variable can't be changed.
///
/// # Arguments
///
/// * `command` - What bash calls the command.
/// * `error` - The error.
pub(crate) fn in_command(
    command: impl Into<Cow<'static, str>>,
    error: error::Error,
) -> error::Error {
    match error.into_eval_error() {
        Ok(error @ EvalError::Readonly(_)) => error.into(),
        Ok(error) => EvalError::InCommand(command.into(), Box::new(error)).into(),
        Err(error) => error,
    }
}

/// Has an error in an expression be one in a subscript.
///
/// # Arguments
///
/// * `error` - The error.
pub(crate) fn in_subscript(error: error::Error) -> error::Error {
    match error.into_eval_error() {
        Ok(error) => EvalError::InSubscript(Box::new(error)).into(),
        Err(error) => error,
    }
}

/// Trait implemented by arithmetic expressions that can be evaluated.
pub(crate) trait ExpandAndEvaluate {
    /// Evaluate the given expression, returning the resulting numeric value.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell to use for evaluation.
    /// * `trace_if_needed` - Whether to trace the evaluation.
    async fn eval(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
        trace_if_needed: bool,
    ) -> Result<i64, error::Error>;
}

impl ExpandAndEvaluate for ast::UnexpandedArithmeticExpr {
    async fn eval(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
        trace_if_needed: bool,
    ) -> Result<i64, error::Error> {
        expand_and_eval(shell, params, self.value.as_str(), trace_if_needed).await
    }
}

/// Evaluate the given arithmetic expression, returning the resulting numeric value.
///
/// # Arguments
///
/// * `shell` - The shell to use for evaluation.
/// * `expr` - The unexpanded arithmetic expression to evaluate.
/// * `trace_if_needed` - Whether to trace the evaluation.
pub(crate) async fn expand_and_eval(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    expr: &str,
    trace_if_needed: bool,
) -> Result<i64, error::Error> {
    // Per documentation, first shell-expand it.
    let text = expand(shell, params, expr).await?;

    // Now parse.
    let expr = brush_parser::arithmetic::parse(&text)
        .map_err(|_err| EvalError::ParseError(without_blanks(&text).to_owned()))?;

    // Trace if applicable.
    if trace_if_needed && shell.options().print_commands_and_arguments {
        shell
            .trace_command(params, std::format!("(( {text} ))"))
            .await;
    }

    // Now evaluate.
    let value = expr.eval(shell);
    shell.tell_of_misread_elements(params, trace_if_needed.then_some("(("));
    Ok(value.map_err(|err| err.within(&text))?)
}

/// Expands an arithmetic expression, without evaluating it.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The parameters of the command that it's of.
/// * `expression` - The expression.
pub(crate) async fn expand(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    expression: &str,
) -> Result<String, error::Error> {
    let options = expansion::ExpanderOptions {
        kind: expansion::WordKind::ArithmeticExpression,
        ..Default::default()
    };
    expansion::basic_expand_word_with_options(shell, params, expression, &options).await
}

/// Evaluates an expression that the shell has expanded as a word: only what's in subscripts is
/// expanded still.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The parameters of the command that evaluates it.
/// * `command` - That command's name, if it's one for expressions.
/// * `expression` - The expression.
pub async fn evaluate_expanded(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    command: Option<&str>,
    expression: &str,
) -> Result<i64, error::Error> {
    let text = expand_subscripts(shell, params, expression).await?;
    let parsed = brush_parser::arithmetic::parse(&text)
        .map_err(|_err| EvalError::ParseError(without_blanks(&text).to_owned()))?;
    let value = parsed.eval(shell);
    shell.tell_of_misread_elements(params, command);
    Ok(value.map_err(|error| error.within(&text))?)
}

/// Returns an expression as messages show it: without the blanks that it starts with.
///
/// # Arguments
///
/// * `expression` - The expression.
fn without_blanks(expression: &str) -> &str {
    expression.trim_start_matches([' ', '\t'])
}

/// Expands the subscripts in an expression that no shell expansion has reached, as in
/// `let 'a[$k] += 2'`. The text is the same where there is nothing to expand.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The parameters of the command that evaluates it.
/// * `expression` - The expression.
pub async fn expand_subscripts<'a>(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    expression: &'a str,
) -> Result<Cow<'a, str>, error::Error> {
    let is_special = |c: char| matches!(c, '$' | '`' | '\\' | '\'' | '"');
    if !expression.contains('[') || !expression.contains(is_special) {
        return Ok(Cow::Borrowed(expression));
    }
    let mut expanded = String::with_capacity(expression.len());
    let mut rest = expression;
    while let Some((before, after)) = rest.split_once('[') {
        expanded.push_str(before);
        expanded.push('[');
        rest = after;
        let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let name = before.trim_end_matches(is_name).len();
        let name = before.get(name..).unwrap_or_default();
        let is_key = shell
            .env()
            .get(name)
            .is_some_and(|(_, var)| var.value().is_associative_array());
        let is_expanded = is_key && shell.options().assoc_expand_once;
        let mut depth = 1_usize;
        let end = after.char_indices().find(|(_, c)| {
            match c {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
            depth == 0
        });
        if let Some((end, _)) = end.filter(|_| !name.is_empty() && !is_expanded)
            && let Some((key, behind)) = after.split_at_checked(end)
        {
            let key = if is_key {
                expansion::basic_expand_word(shell, params, key).await?
            } else {
                expand(shell, params, key).await?
            };
            expanded.push_str(&key);
            rest = behind;
        }
    }
    expanded.push_str(rest);
    Ok(Cow::Owned(expanded))
}

/// Trait implemented by evaluatable arithmetic expressions.
pub trait Evaluatable {
    /// Evaluate the given arithmetic expression, returning the resulting numeric value.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell to use for evaluation.
    fn eval(&self, shell: &mut Shell<impl extensions::ShellExtensions>) -> Result<i64, EvalError>;
}

impl Evaluatable for ast::ArithmeticExpr {
    fn eval(&self, shell: &mut Shell<impl extensions::ShellExtensions>) -> Result<i64, EvalError> {
        evaluate(self, shell, 0)
    }
}

/// Evaluates an expression, with room on the stack for all that nests in it.
///
/// # Arguments
///
/// * `expr` - The expression.
/// * `shell` - The shell.
/// * `depth` - How deep the evaluation is in variables that refer to others.
fn evaluate(
    expr: &ast::ArithmeticExpr,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    depth: u32,
) -> Result<i64, EvalError> {
    if let ast::ArithmeticExpr::Literal(value) = expr {
        return Ok(*value);
    }
    stack::with_room(|| evaluate_here(expr, shell, depth))
}

/// Evaluates an expression.
///
/// # Arguments
///
/// * `expr` - The expression.
/// * `shell` - The shell.
/// * `depth` - How deep the evaluation is in variables that refer to others.
fn evaluate_here(
    expr: &ast::ArithmeticExpr,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    depth: u32,
) -> Result<i64, EvalError> {
    let value = match expr {
        ast::ArithmeticExpr::Literal(l) => *l,
        ast::ArithmeticExpr::Reference(lvalue) => deref_lvalue(shell, lvalue, depth)?,
        ast::ArithmeticExpr::UnaryOp(op, operand) => apply_unary_op(shell, *op, operand, depth)?,
        ast::ArithmeticExpr::BinaryOp(op, left, right) => {
            apply_binary_op(shell, *op, left, right, depth)?
        }
        ast::ArithmeticExpr::Conditional(condition, then_expr, else_expr) => {
            let conditional_eval = evaluate(condition, shell, depth)?;

            // Ensure we only evaluate the branch indicated by the condition.
            if conditional_eval != 0 {
                evaluate(then_expr, shell, depth)?
            } else {
                evaluate(else_expr, shell, depth)?
            }
        }
        ast::ArithmeticExpr::Assignment(lvalue, rhs) => {
            // As in bash, the value comes before the subscript of what it's assigned to.
            let expr_eval = evaluate(rhs, shell, depth)?;
            let place = locate(shell, lvalue, depth)?;
            assign(shell, place, expr_eval)?
        }
        ast::ArithmeticExpr::UnaryAssignment(op, lvalue) => {
            apply_unary_assignment_op(shell, lvalue, *op, depth)?
        }
        ast::ArithmeticExpr::BinaryAssignment(op, lvalue, operand) => {
            let place = locate(shell, lvalue, depth)?;
            let current = ast::ArithmeticExpr::Literal(read(shell, &place, depth)?);
            let value = apply_binary_op(shell, *op, &current, operand, depth)?;
            assign(shell, place, value)?
        }
    };

    Ok(value)
}

fn get_var_value<'a>(
    shell: &'a Shell<impl extensions::ShellExtensions>,
    name: &str,
) -> Result<Cow<'a, str>, EvalError> {
    let value = shell.env_var(name).map(|var| var.resolve_value(shell));

    if let Some(value) = value
        && value.is_set()
    {
        return Ok(value.to_cow_str(shell).to_string().into());
    }

    if shell.options().treat_unset_variables_as_error {
        return Err(EvalError::ExpandingUnsetVariable(name.into()));
    }

    Ok("".into())
}

fn deref_lvalue(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    lvalue: &ast::ArithmeticTarget,
    depth: u32,
) -> Result<i64, EvalError> {
    let place = locate(shell, lvalue, depth)?;
    read(shell, &place, depth)
}

/// What a variable or an array's element in an expression is, once its subscript is evaluated
/// and name references are followed. That's done once, however often it's read or assigned to.
struct Located<'a> {
    name: Cow<'a, str>,
    key: Option<String>,
    /// The subscript as written, if there's one.
    written: Cow<'a, str>,
}

impl Located<'_> {
    /// Returns what the expression calls it.
    fn to_name(&self) -> String {
        std::format!("{}[{}]", self.name, self.written)
    }
}

/// Works out what a variable or an array's element in an expression is.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `lvalue` - The variable or element.
/// * `depth` - How deep the evaluation is in variables that refer to others.
fn locate<'a>(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    lvalue: &'a ast::ArithmeticTarget,
    depth: u32,
) -> Result<Located<'a>, EvalError> {
    match lvalue {
        ast::ArithmeticTarget::Variable(name) => {
            if !shell.env().is_reference(name) {
                return Ok(Located {
                    name: name.into(),
                    key: None,
                    written: Cow::Borrowed(""),
                });
            }
            let env::Reached::Element(array, given) = shell.env().follow(name) else {
                return Ok(Located {
                    name: name.into(),
                    key: None,
                    written: Cow::Borrowed(""),
                });
            };

            let (array, given) = (array.to_owned(), expand_names(shell, given));
            let subscript = ast::ArithmeticSubscript {
                index: brush_parser::arithmetic::parse(&given)
                    .ok()
                    .map(Branch::new),
                key: given,
            };
            Ok(Located {
                key: Some(evaluate_key(shell, &array, &subscript, depth)?),
                name: array.into(),
                written: subscript.key.into(),
            })
        }
        ast::ArithmeticTarget::ArrayElement(name, subscript) => Ok(Located {
            key: Some(evaluate_key(shell, name, subscript, depth)?),
            name: name.into(),
            written: subscript.key.as_str().into(),
        }),
    }
}

/// Expands `$name` and `${name}` in the subscript of a name reference (`declare -n r='a[$i]'`),
/// which is expanded each time the reference is used.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `subscript` - The subscript.
fn expand_names(shell: &Shell<impl extensions::ShellExtensions>, subscript: &str) -> String {
    let mut expanded = String::with_capacity(subscript.len());
    let mut rest = subscript;
    while let Some((before, after)) = rest.split_once('$') {
        expanded.push_str(before);
        let (inner, braced) = after
            .strip_prefix('{')
            .and_then(|a| a.split_once('}'))
            .map_or((after, None), |(name, tail)| (name, Some(tail)));
        let length = inner
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(inner.len());
        let (name, tail) = inner.split_at(length);
        if name.is_empty() || (braced.is_some() && !tail.is_empty()) {
            expanded.push('$');
            rest = after;
            continue;
        }
        if let Some(value) = shell.env_str(name) {
            expanded.push_str(&value);
        }
        rest = braced.unwrap_or(tail);
    }
    expanded.push_str(rest);
    expanded
}

/// Expands the variables in the subscripts of an expression that a variable holds, and takes the
/// double quotes there away.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `expression` - The expression.
fn expand_within_brackets(
    shell: &Shell<impl extensions::ShellExtensions>,
    expression: &str,
) -> String {
    let mut expanded = String::with_capacity(expression.len());
    let mut rest = expression;
    while let Some((before, after)) = rest.split_once('[') {
        expanded.push_str(before);
        expanded.push('[');
        let mut depth = 1_usize;
        let end = after.find(|c: char| {
            match c {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => (),
            }
            depth == 0
        });
        let (subscript, behind) = after.split_at(end.unwrap_or(after.len()));
        expanded.push_str(&expand_names(shell, subscript).replace('"', ""));
        rest = behind;
    }
    expanded.push_str(rest);
    expanded
}

/// Works out which element of an array a subscript is about.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `array` - The array's name; it needn't exist.
/// * `subscript` - The subscript.
/// * `depth` - How deep the evaluation is in variables that refer to others.
fn evaluate_key(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    array: &str,
    subscript: &ast::ArithmeticSubscript,
    depth: u32,
) -> Result<String, EvalError> {
    if matches!(subscript.key.as_str(), "" | "@" | "*") || crate::places::is_keyed(shell, array) {
        return Ok(subscript.key.clone());
    }

    let index = subscript
        .index
        .as_ref()
        .ok_or_else(|| EvalError::ParseError(without_blanks(&subscript.key).to_owned()));
    let value = index.and_then(|index| {
        let value = evaluate(index, shell, depth);
        value.map_err(|error| error.within(&subscript.key))
    });
    match value {
        Ok(value) => Ok(value.to_string()),
        Err(error @ EvalError::InSubscript(_)) => Err(error),
        Err(error) => Err(EvalError::InSubscript(Box::new(error))),
    }
}

/// Evaluates a variable or an array's element.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `place` - The variable or element.
/// * `depth` - How deep the evaluation is in variables that refer to others.
fn read(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    place: &Located<'_>,
    depth: u32,
) -> Result<i64, EvalError> {
    let value_str: Cow<'_, str> = match &place.key {
        None => get_var_value(shell, &place.name)?,
        Some(key) if key.is_empty() => {
            // As bash does, once for its value and once for its type.
            for _ in 0..2 {
                let misread = Misread::Subscript(place.to_name());
                shell.misread_elements.push(misread);
            }
            return Ok(0);
        }
        Some(key)
            if matches!(key.as_str(), "@" | "*")
                && !crate::places::is_keyed(shell, &place.name) =>
        {
            let misread = Misread::Subscript(place.to_name());
            shell.misread_elements.push(misread);
            return Ok(0);
        }
        Some(key) => {
            // Nothing is there either if it's counted from the end of what isn't an array.
            let is_counted_back = key.starts_with('-');
            let var = shell.env().get(&place.name).map(|(_, var)| var.value());
            let element = match var {
                Some(value) if value.is_array() || !is_counted_back => {
                    value.get_at(key, shell).ok()
                }
                _ if is_counted_back => None,
                _ => Some(None),
            };
            let Some(element) = element else {
                let misread = Misread::Subscript(place.name.to_string());
                shell.misread_elements.push(misread);
                return Ok(0);
            };
            element.unwrap_or(Cow::Borrowed(""))
        }
    };
    let value_str = if value_str.contains('[') && value_str.contains(['$', '"']) {
        Cow::Owned(expand_within_brackets(shell, &value_str))
    } else {
        value_str
    };

    let parsed_value = brush_parser::arithmetic::parse(value_str.as_ref())
        .map_err(|_err| EvalError::ParseError(value_str.to_string()))?;

    // Literals don't need depth tracking — they can't cause recursion.
    // Only increment depth when the parsed value requires further evaluation
    // (i.e., it references other variables), matching bash's behavior.
    if matches!(parsed_value, ast::ArithmeticExpr::Literal(_)) {
        return evaluate(&parsed_value, shell, depth);
    }

    let new_depth = depth + 1;
    if new_depth > MAX_VARIABLE_DEREF_DEPTH {
        return Err(EvalError::RecursionLimitExceeded);
    }

    let text = value_str.into_owned();
    evaluate(&parsed_value, shell, new_depth).map_err(|error| error.within(&text))
}

fn apply_unary_op(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    op: ast::UnaryOperator,
    operand: &ast::ArithmeticExpr,
    depth: u32,
) -> Result<i64, EvalError> {
    let operand_eval = evaluate(operand, shell, depth)?;

    match op {
        ast::UnaryOperator::UnaryPlus => Ok(operand_eval),
        ast::UnaryOperator::UnaryMinus => Ok(operand_eval.wrapping_neg()),
        ast::UnaryOperator::BitwiseNot => Ok(!operand_eval),
        ast::UnaryOperator::LogicalNot => Ok(bool_to_i64(operand_eval == 0)),
    }
}

fn apply_binary_op(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    op: ast::BinaryOperator,
    left: &ast::ArithmeticExpr,
    right: &ast::ArithmeticExpr,
    depth: u32,
) -> Result<i64, EvalError> {
    // First, special-case short-circuiting operators. For those, we need
    // to ensure we don't eagerly evaluate both operands. After we
    // get these out of the way, we can easily just evaluate operands
    // for the other operators.
    match op {
        ast::BinaryOperator::LogicalAnd => {
            let left = evaluate(left, shell, depth)?;
            if left == 0 {
                return Ok(bool_to_i64(false));
            }

            let right = evaluate(right, shell, depth)?;
            return Ok(bool_to_i64(right != 0));
        }
        ast::BinaryOperator::LogicalOr => {
            let left = evaluate(left, shell, depth)?;
            if left != 0 {
                return Ok(bool_to_i64(true));
            }

            let right = evaluate(right, shell, depth)?;
            return Ok(bool_to_i64(right != 0));
        }
        _ => (),
    }

    // The remaining operators unconditionally operate both operands.
    let left = evaluate(left, shell, depth)?;
    let right = evaluate(right, shell, depth)?;
    calculate(op, left, right)
}

/// Works out an operator whose operands are known, both of them.
///
/// # Arguments
///
/// * `op` - The operator.
/// * `left` - What is on its left.
/// * `right` - What is on its right.
pub(crate) const fn calculate(
    op: ast::BinaryOperator,
    left: i64,
    right: i64,
) -> Result<i64, EvalError> {
    #[expect(clippy::cast_possible_truncation)]
    #[expect(clippy::cast_sign_loss)]
    match op {
        ast::BinaryOperator::Power => {
            if right >= 0 {
                Ok(wrapping_pow_u64(left, right as u64))
            } else {
                Err(EvalError::NegativeExponent)
            }
        }
        ast::BinaryOperator::Multiply => Ok(left.wrapping_mul(right)),
        ast::BinaryOperator::Divide => {
            if right == 0 {
                Err(EvalError::DivideByZero)
            } else {
                Ok(left.wrapping_div(right))
            }
        }
        ast::BinaryOperator::Modulo => {
            if right == 0 {
                Err(EvalError::DivideByZero)
            } else {
                Ok(left.wrapping_rem(right))
            }
        }
        ast::BinaryOperator::Comma => Ok(right),
        ast::BinaryOperator::Add => Ok(left.wrapping_add(right)),
        ast::BinaryOperator::Subtract => Ok(left.wrapping_sub(right)),
        ast::BinaryOperator::ShiftLeft => Ok(left.wrapping_shl(right as u32)),
        ast::BinaryOperator::ShiftRight => Ok(left.wrapping_shr(right as u32)),
        ast::BinaryOperator::LessThan => Ok(bool_to_i64(left < right)),
        ast::BinaryOperator::LessThanOrEqualTo => Ok(bool_to_i64(left <= right)),
        ast::BinaryOperator::GreaterThan => Ok(bool_to_i64(left > right)),
        ast::BinaryOperator::GreaterThanOrEqualTo => Ok(bool_to_i64(left >= right)),
        ast::BinaryOperator::Equals => Ok(bool_to_i64(left == right)),
        ast::BinaryOperator::NotEquals => Ok(bool_to_i64(left != right)),
        ast::BinaryOperator::BitwiseAnd => Ok(left & right),
        ast::BinaryOperator::BitwiseXor => Ok(left ^ right),
        ast::BinaryOperator::BitwiseOr => Ok(left | right),
        ast::BinaryOperator::LogicalAnd => Ok(bool_to_i64(left != 0 && right != 0)),
        ast::BinaryOperator::LogicalOr => Ok(bool_to_i64(left != 0 || right != 0)),
    }
}

fn apply_unary_assignment_op(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    lvalue: &ast::ArithmeticTarget,
    op: ast::UnaryAssignmentOperator,
    depth: u32,
) -> Result<i64, EvalError> {
    let place = locate(shell, lvalue, depth)?;
    let value = read(shell, &place, depth)?;

    match op {
        ast::UnaryAssignmentOperator::PrefixIncrement => {
            let new_value = value.wrapping_add(1);
            assign(shell, place, new_value)?;
            Ok(new_value)
        }
        ast::UnaryAssignmentOperator::PrefixDecrement => {
            let new_value = value.wrapping_sub(1);
            assign(shell, place, new_value)?;
            Ok(new_value)
        }
        ast::UnaryAssignmentOperator::PostfixIncrement => {
            let new_value = value.wrapping_add(1);
            assign(shell, place, new_value)?;
            Ok(value)
        }
        ast::UnaryAssignmentOperator::PostfixDecrement => {
            let new_value = value.wrapping_sub(1);
            assign(shell, place, new_value)?;
            Ok(value)
        }
    }
}

/// Assigns to a variable or an array's element.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `place` - The variable or element.
/// * `value` - The value.
fn assign(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    place: Located<'_>,
    value: i64,
) -> Result<i64, EvalError> {
    // As in bash, what can't be assigned to is told of, and the value is still that of the
    // assignment.
    if place.key.as_ref().is_some_and(String::is_empty) {
        shell.misread_elements.push(Misread::Name(place.to_name()));
        return Ok(value);
    }
    if matches!(place.key.as_deref(), Some("@" | "*"))
        && !crate::places::is_keyed(shell, &place.name)
    {
        let misread = Misread::Subscript(place.to_name());
        shell.misread_elements.push(misread);
        return Ok(value);
    }
    let element = (place.key.as_ref())
        .is_some_and(|key| key.starts_with('-'))
        .then(|| place.to_name());
    let name = place.name.into_owned();
    let assigned = if let Some(key) = place.key {
        let assigned = shell.env_mut().update_or_add_array_element(
            name,
            key,
            value.to_string(),
            |_| Ok(()),
            env::EnvironmentLookup::Anywhere,
            env::EnvironmentScope::Global,
        );
        if let (Err(error), Some(element)) = (&assigned, element)
            && matches!(error.kind(), error::ErrorKind::BadArraySubscript(_))
        {
            shell.misread_elements.push(Misread::Subscript(element));
            return Ok(value);
        }
        assigned
    } else {
        shell.env_mut().update_or_add(
            name,
            variables::ShellValueLiteral::Scalar(value.to_string()),
            |_| Ok(()),
            env::EnvironmentLookup::Anywhere,
            env::EnvironmentScope::Global,
        )
    };

    assigned.map_err(|err| match err.kind() {
        error::ErrorKind::ReadonlyVariable(name) => EvalError::Readonly(name.clone()),
        _ => EvalError::AssignmentFailed(err.to_string()),
    })?;
    Ok(value)
}

const fn bool_to_i64(value: bool) -> i64 {
    if value { 1 } else { 0 }
}

// N.B. We implement our own version of wrapping_pow that takes a 64-bit exponent.
// This seems to be the best way to guarantee that we handle overflow cases
// with exponents correctly.
const fn wrapping_pow_u64(mut base: i64, mut exponent: u64) -> i64 {
    let mut result: i64 = 1;

    while exponent > 0 {
        if exponent % 2 == 1 {
            result = result.wrapping_mul(base);
        }

        base = base.wrapping_mul(base);
        exponent /= 2;
    }

    result
}
