//! Parser for shell arithmetic expressions.

use crate::ast;
use crate::error;
use crate::stack::{self, Branch};

use peg::error::ParseError;
use peg::str::LineCol;

/// Parses a shell arithmetic expression.
///
/// # Arguments
///
/// * `input` - The arithmetic expression to parse, in string form.
pub fn parse(input: &str) -> Result<ast::ArithmeticExpr, error::WordParseError> {
    plain_number(input).map_or_else(
        || cacheable_parse(input),
        |n| Ok(ast::ArithmeticExpr::Literal(n)),
    )
}

/// Reads an expression that is no more than a decimal number, as most values of variables are.
///
/// # Arguments
///
/// * `input` - The expression.
fn plain_number(input: &str) -> Option<i64> {
    let is_decimal = matches!(input.as_bytes(), [b'0'] | [b'1'..=b'9', ..])
        && input.bytes().all(|b| b.is_ascii_digit());
    is_decimal.then(|| input.parse().ok()).flatten()
}

#[cached::macros::cached(max_size = 64, key = "String", convert = r#"{ input.to_owned() }"#)]
fn cacheable_parse(input: &str) -> Result<ast::ArithmeticExpr, error::WordParseError> {
    tracing::debug!(target: "arithmetic", "parsing arithmetic expression: '{input}'");
    read(input)?.map_err(|e| error::WordParseError::ArithmeticExpression(e.into()))
}

/// Reads an expression with the grammar, which has room on the stack for all that nests in it.
///
/// # Arguments
///
/// * `input` - The expression.
fn read(
    input: &str,
) -> Result<Result<ast::ArithmeticExpr, ParseError<LineCol>>, error::WordParseError> {
    stack::reading(|| full_expression(input)).ok_or(error::WordParseError::TooDeep)
}

/// Writes text that is to stand within a subscript, so that nothing in it ends the subscript.
///
/// # Arguments
///
/// * `text` - The text.
pub fn escape_in_subscript(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '[' | ']' | '\\') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// Reads text written by [`escape_in_subscript`].
///
/// # Arguments
///
/// * `text` - The text.
fn unescape(text: &str) -> String {
    let mut unescaped = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        unescaped.push(if c == '\\' {
            chars.next().unwrap_or(c)
        } else {
            c
        });
    }
    unescaped
}

/// The text of a variable or an array's element. What is in its subscript is read only once it's
/// known what stands there: each way to read an element would otherwise read it again, and what
/// is in the subscripts within it that much oftener.
struct LValue<'a> {
    name: &'a str,
    subscript: Option<&'a str>,
}

impl LValue<'_> {
    /// Reads the subscript, if there is one.
    fn target(self) -> ast::ArithmeticTarget {
        let name = self.name.to_owned();
        let Some(text) = self.subscript else {
            return ast::ArithmeticTarget::Variable(name);
        };
        let key = unescape(text);
        let index = read(&key).ok().and_then(Result::ok).map(Branch::new);
        ast::ArithmeticTarget::ArrayElement(name, ast::ArithmeticSubscript { key, index })
    }
}

use arithmetic::full_expression;

peg::parser! {
    grammar arithmetic() for str {
        // An expression holding nothing but whitespace evaluates to 0, wherever it came from:
        // `$(( ))`, `let ''`, or a blank array subscript.
        pub(crate) rule full_expression() -> ast::ArithmeticExpr =
            _ ![_] { ast::ArithmeticExpr::Literal(0) } /
            _ e:expression() _ { e }

        // Goes down one more level; see `stack::reading`.
        rule level() = #{|_input, pos| {
            if stack::may_nest() {
                peg::RuleResult::Matched(pos, ())
            } else {
                peg::RuleResult::Failed
            }
        }}

        pub(crate) rule expression() -> ast::ArithmeticExpr = precedence!{
            x:(@) _ "," _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::Comma, Branch::new(x), Branch::new(y)) }
            --
            x:assignment() { x }
        }

        // Assignment sits outside the precedence table below. As in bash, only a variable
        // or array element can be assigned to, so something like `-x = 1` or `(x) = 1` is
        // an error instead of an assignment nested inside a unary or binary operator.
        rule assignment() -> ast::ArithmeticExpr =
            x:lvalue() _ op:assignment_operator() level() _ y:assignment() {
                match op {
                    Some(op) => ast::ArithmeticExpr::BinaryAssignment(op, x.target(), Branch::new(y)),
                    None => ast::ArithmeticExpr::Assignment(x.target(), Branch::new(y)),
                }
            } /
            conditional()

        rule assignment_operator() -> Option<ast::BinaryOperator> =
            "*=" { Some(ast::BinaryOperator::Multiply) } /
            "/=" { Some(ast::BinaryOperator::Divide) } /
            "%=" { Some(ast::BinaryOperator::Modulo) } /
            "+=" { Some(ast::BinaryOperator::Add) } /
            "-=" { Some(ast::BinaryOperator::Subtract) } /
            "<<=" { Some(ast::BinaryOperator::ShiftLeft) } /
            ">>=" { Some(ast::BinaryOperator::ShiftRight) } /
            "&=" { Some(ast::BinaryOperator::BitwiseAnd) } /
            "|=" { Some(ast::BinaryOperator::BitwiseOr) } /
            "^=" { Some(ast::BinaryOperator::BitwiseXor) } /
            "=" !"=" { None }

        rule conditional() -> ast::ArithmeticExpr =
            x:binary() choice:(_ "?" level() _ y:expression() _ ":" _ z:conditional() { (y, z) })? {
                match choice {
                    Some((y, z)) => ast::ArithmeticExpr::Conditional(Branch::new(x), Branch::new(y), Branch::new(z)),
                    None => x,
                }
            }

        rule binary() -> ast::ArithmeticExpr = precedence!{
            x:(@) _ "||" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::LogicalOr, Branch::new(x), Branch::new(y)) }
            --
            x:(@) _ "&&" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::LogicalAnd, Branch::new(x), Branch::new(y)) }
            --
            x:(@) _ "|" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::BitwiseOr, Branch::new(x), Branch::new(y)) }
            --
            x:(@) _ "^" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::BitwiseXor, Branch::new(x), Branch::new(y)) }
            --
            x:(@) _ "&" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::BitwiseAnd, Branch::new(x), Branch::new(y)) }
            --
            x:(@) _ "==" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::Equals, Branch::new(x), Branch::new(y)) }
            x:(@) _ "!=" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::NotEquals, Branch::new(x), Branch::new(y)) }
            --
            x:(@) _ "<" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::LessThan, Branch::new(x), Branch::new(y)) }
            x:(@) _ ">" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::GreaterThan, Branch::new(x), Branch::new(y)) }
            x:(@) _ "<=" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::LessThanOrEqualTo, Branch::new(x), Branch::new(y)) }
            x:(@) _ ">=" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::GreaterThanOrEqualTo, Branch::new(x), Branch::new(y)) }
            --
            x:(@) _ "<<" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::ShiftLeft, Branch::new(x), Branch::new(y)) }
            x:(@) _ ">>" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::ShiftRight, Branch::new(x), Branch::new(y)) }
            --
            x:(@) _ "+" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::Add, Branch::new(x), Branch::new(y)) }
            x:(@) _ "-" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::Subtract, Branch::new(x), Branch::new(y)) }
            --
            x:(@) _ "*" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::Multiply, Branch::new(x), Branch::new(y)) }
            x:(@) _ "%" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::Modulo, Branch::new(x), Branch::new(y)) }
            x:(@) _ "/" _ y:@ { ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::Divide, Branch::new(x), Branch::new(y)) }
            --
            x:power() { x }
        }

        rule power() -> ast::ArithmeticExpr =
            x:unary() exponent:(_ "**" level() _ y:power() { y })? {
                match exponent {
                    Some(y) => ast::ArithmeticExpr::BinaryOp(ast::BinaryOperator::Power, Branch::new(x), Branch::new(y)),
                    None => x,
                }
            }

        // As in bash, two signs together are one operator only in front of a variable: `++1` is
        // `+(+1)`.
        rule unary() -> ast::ArithmeticExpr =
            "!" level() _ x:unary() { ast::ArithmeticExpr::UnaryOp(ast::UnaryOperator::LogicalNot, Branch::new(x)) } /
            "~" level() _ x:unary() { ast::ArithmeticExpr::UnaryOp(ast::UnaryOperator::BitwiseNot, Branch::new(x)) } /
            "++" _ x:lvalue() { ast::ArithmeticExpr::UnaryAssignment(ast::UnaryAssignmentOperator::PrefixIncrement, x.target()) } /
            "--" _ x:lvalue() { ast::ArithmeticExpr::UnaryAssignment(ast::UnaryAssignmentOperator::PrefixDecrement, x.target()) } /
            "+" level() _ x:unary() { ast::ArithmeticExpr::UnaryOp(ast::UnaryOperator::UnaryPlus, Branch::new(x)) } /
            "-" level() _ x:unary() { ast::ArithmeticExpr::UnaryOp(ast::UnaryOperator::UnaryMinus, Branch::new(x)) } /
            n:literal_number() { ast::ArithmeticExpr::Literal(n) } /
            x:lvalue() step:(_ op:postfix_operator() { op })? {
                match step {
                    Some(op) => ast::ArithmeticExpr::UnaryAssignment(op, x.target()),
                    None => ast::ArithmeticExpr::Reference(x.target()),
                }
            } /
            "(" level() _ x:expression() _ ")" { x }

        rule postfix_operator() -> ast::UnaryAssignmentOperator =
            "++" { ast::UnaryAssignmentOperator::PostfixIncrement } /
            "--" { ast::UnaryAssignmentOperator::PostfixDecrement }

        rule lvalue() -> LValue<'input> =
            name:variable_name() "[" subscript:$(subscript_piece()+) "]" {
                LValue { name, subscript: Some(subscript) }
            } /
            name:variable_name() {
                LValue { name, subscript: None }
            }

        // A backslash keeps the next character from ending the subscript: what expands within
        // one is written so.
        rule subscript_piece() =
            "\\" [_] {} / "[" level() subscript_piece()* "]" {} / [^ '[' | ']' | '\\'] {}

        rule variable_name() -> &'input str =
            $(['a'..='z' | 'A'..='Z' | '_'](['a'..='z' | 'A'..='Z' | '_' | '0'..='9']*))

        rule _() -> () = quiet!{[' ' | '\t' | '\n' | '\r']*} {}

        rule literal_number() -> i64 =
            // Literal with explicit radix (format: <base>#<literal>)
            radix:decimal_literal() "#" s:$(['0'..='9' | 'a'..='z' | 'A'..='Z' | '@' | '_']+) {?
                parse_shell_literal_number(s, radix.cast_unsigned())
            } /
            // Hex literal
            "0" ['x' | 'X'] s:$(['0'..='9' | 'a'..='f' | 'A'..='F']*) {?
                i64::from_str_radix(s, 16).or(Err("i64"))
            } /
            // Octal literal
            s:$("0" ['0'..='8']*) {?
                i64::from_str_radix(s, 8).or(Err("i64"))
            } /
            // Decimal literal
            decimal_literal()

        rule decimal_literal() -> i64 =
            s:$(['1'..='9'] ['0'..='9']*) {?
                // Parse as u64 first, then cast to i64. This handles values like
                // 9223372036854775808 (i64::MAX + 1) which is needed for INT64_MIN
                // when preceded by unary minus: -(9223372036854775808) wraps to i64::MIN.
                s.parse::<u64>().map(|v| v.cast_signed()).or(Err("i64"))
            }
    }
}

fn parse_shell_literal_number(s: &str, radix: u64) -> Result<i64, &'static str> {
    if !(2..=64).contains(&radix) {
        return Err("invalid base");
    }

    // For bases <= 36: case-insensitive (a-z and A-Z both map to 10-35)
    // For bases > 36 (bash extension):
    //   0-9 = 0-9, a-z = 10-35, A-Z = 36-61, @ = 62, _ = 63
    let mut result: i64 = 0;

    for ch in s.chars() {
        let digit_val = if radix <= 36 {
            match ch {
                '0'..='9' => (ch as u64) - ('0' as u64),
                'a'..='z' => (ch as u64) - ('a' as u64) + 10,
                'A'..='Z' => (ch as u64) - ('A' as u64) + 10,
                _ => return Err("invalid digit"),
            }
        } else {
            match ch {
                '0'..='9' => (ch as u64) - ('0' as u64),
                'a'..='z' => (ch as u64) - ('a' as u64) + 10,
                'A'..='Z' => (ch as u64) - ('A' as u64) + 36,
                '@' => 62,
                '_' => 63,
                _ => return Err("invalid digit"),
            }
        };

        if digit_val >= radix {
            return Err("value too great for base");
        }

        result = result
            .wrapping_mul(radix.cast_signed())
            .wrapping_add(digit_val.cast_signed());
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::{assert_eq, assert_matches};

    #[test]
    fn parse_blank_expression_yields_zero() {
        for input in ["", " ", "\t", " \n "] {
            assert!(
                matches!(parse(input), Ok(ast::ArithmeticExpr::Literal(0))),
                "expected 0 for {input:?}"
            );
        }
    }

    #[test]
    fn parse_rejects_an_incomplete_expression() {
        assert!(parse("1 +").is_err());
    }

    #[test]
    fn two_signs_are_one_operator_only_in_front_of_a_variable() {
        for (input, expected) in [
            (
                "++1",
                "UnaryOp(UnaryPlus, Branch(UnaryOp(UnaryPlus, Branch(Literal(1)))))",
            ),
            (
                "--1",
                "UnaryOp(UnaryMinus, Branch(UnaryOp(UnaryMinus, Branch(Literal(1)))))",
            ),
            ("++x", "UnaryAssignment(PrefixIncrement, Variable(\"x\"))"),
            (
                "- --x",
                "UnaryOp(UnaryMinus, Branch(UnaryAssignment(PrefixDecrement, Variable(\"x\"))))",
            ),
        ] {
            let read = std::format!("{:?}", parse(input).unwrap());
            assert_eq!(read, expected, "for {input:?}");
        }
    }

    #[test]
    fn parse_a_long_or_deeply_nested_expression() {
        let nested = |depth| parse(&std::format!("{}1{}", "(".repeat(depth), ")".repeat(depth)));
        assert_matches!(nested(5_000), Ok(ast::ArithmeticExpr::Literal(1)));
        assert_matches!(nested(200_000), Err(error::WordParseError::TooDeep));

        let subscripts = std::format!("{}0{}", "a[".repeat(1_000), "]".repeat(1_000));
        assert_matches!(parse(&subscripts), Ok(ast::ArithmeticExpr::Reference(_)));
        for repeated in ["1+", "- ", "a=", "1?1:", "1**", "!"] {
            let sum = parse(&std::format!("{}1", repeated.repeat(50_000))).unwrap();
            drop(sum.clone());
        }
    }
}
