//! What's wrong with an arithmetic expression, in bash's words: which part of it can't be read, or
//! which operand must not be what it is.

use super::number;

/// What an expression failed at, for [`explain`] to find where.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// It can't be read.
    Syntax,
    /// It divides by zero.
    Division,
    /// It raises something to a negative power.
    Exponent,
}

/// Returns what bash says of an expression that failed.
///
/// That's as much of it as was read, what's wrong, and the rest from there, if it's clear where
/// that is. There is nothing to say of one that has nothing wrong.
///
/// # Arguments
///
/// * `expression` - The expression.
/// * `failure` - What it failed at.
pub fn explain(expression: &str, failure: Failure) -> Option<String> {
    let text = expression.trim_start_matches([' ', '\t']);
    let mut reader = Reader {
        text,
        at: 0,
        token: Token::End,
        last: Token::End,
        start: 0,
        depth: 0,
        operands: Vec::new(),
        sought: failure,
    };
    let read = reader.whole();
    let (message, token, shown) = match failure {
        Failure::Syntax => {
            let fault = read.err()?;
            let end = fault.end.unwrap_or(text.len());
            (fault.message, text.get(reader.start..end), text.get(..end)?)
        }
        Failure::Division => ("division by 0", reader.found(), text),
        Failure::Exponent => ("exponent less than 0", reader.found(), text),
    };
    Some(token.map_or_else(
        || format!("{shown}: {message}"),
        |token| format!("{shown}: {message} (error token is \"{token}\")"),
    ))
}

/// What's wrong, and where the text ends that bash shows of it, if that isn't its end.
struct Fault {
    message: &'static str,
    end: Option<usize>,
}

impl From<&'static str> for Fault {
    fn from(message: &'static str) -> Self {
        Self { message, end: None }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    End,
    Number,
    Variable,
    /// `++` or `--` before a variable.
    Step,
    /// The same after one.
    StepAfter,
    /// `=`, or an operator with it, of which this is the first character.
    Assignment(char),
    /// Any other operator, of two characters if they're the same twice or the second is `=`.
    Operator(&'static str),
}

/// An operand that may be what an expression fails at.
struct Operand {
    /// Where what bash shows starts.
    shown: usize,
    is_zero: bool,
}

/// Reads an expression as bash does.
struct Reader<'a> {
    text: &'a str,
    /// Where the next token is looked for.
    at: usize,
    token: Token,
    /// The one before it; a number for the value of an expression that is more than a variable.
    last: Token,
    /// Where the last token starts that there was.
    start: usize,
    depth: usize,
    operands: Vec<Operand>,
    sought: Failure,
}

/// The operators of two operands but for the power, those that bind least first.
const LEVELS: [&[&str]; 10] = [
    &["||"],
    &["&&"],
    &["|"],
    &["^"],
    &["&"],
    &["==", "!="],
    &["<=", ">=", "<", ">"],
    &["<<", ">>"],
    &["+", "-"],
    &["*", "/", "%"],
];

/// All operators, the longer ones first.
const OPERATORS: [&str; 27] = [
    "==", "!=", ">=", "<=", "<<", ">>", "&&", "||", "**", "=", ">", "<", "+", "-", "*", "/", "%",
    "!", "(", ")", "&", "|", "^", "~", "?", ":", ",",
];

/// Returns how long the variable is that a text starts with, with its subscript.
///
/// # Arguments
///
/// * `text` - The text.
fn variable(text: &str) -> Result<usize, Fault> {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let len = text.find(|c| !is_name(c)).unwrap_or(text.len());
    let (_, rest) = text.split_at(len);
    if !rest.starts_with('[') {
        return Ok(len);
    }
    let mut open = 0_usize;
    let mut is_escaped = false;
    for (at, c) in rest.char_indices() {
        match c {
            _ if is_escaped => is_escaped = false,
            '\\' => is_escaped = true,
            '[' => open += 1,
            ']' if open == 1 => return Ok(len + at + 1),
            ']' => open -= 1,
            _ => (),
        }
    }
    Err("bad array subscript".into())
}

/// How deep a fault is looked for.
const DEEPEST: usize = 200;

impl<'a> Reader<'a> {
    /// The rest of the text from the operand that must be the one at fault.
    fn found(&self) -> Option<&'a str> {
        let mut zeros = self.operands.iter().filter(|operand| operand.is_zero);
        let operand = match (self.operands.as_slice(), zeros.next(), zeros.next()) {
            ([only], ..) => only,
            (_, Some(zero), None) => zero,
            _ => return None,
        };
        self.text.get(operand.shown..)
    }

    fn rest(&self) -> &'a str {
        self.text.get(self.at..).unwrap_or_default()
    }

    fn whole(&mut self) -> Result<(), Fault> {
        self.next()?;
        if self.token == Token::End {
            return Ok(());
        }
        self.list()?;
        if self.token == Token::End {
            Ok(())
        } else {
            Err("syntax error in expression".into())
        }
    }

    /// Goes on to the next token.
    fn next(&mut self) -> Result<(), Fault> {
        let rest = self.rest();
        let token = rest.trim_start_matches([' ', '\t', '\n']);
        self.at += rest.len() - token.len();
        let Some(first) = token.chars().next() else {
            self.last = self.token;
            self.token = Token::End;
            return Ok(());
        };
        self.start = self.at;
        let (read, len) = if first.is_ascii_alphabetic() || first == '_' {
            (Token::Variable, variable(token)?)
        } else if first.is_ascii_digit() {
            let len = token.find(|c| !number::has(c)).unwrap_or(token.len());
            let (digits, _) = token.split_at(len);
            number::read(digits).map_err(|message| Fault {
                message,
                end: Some(self.at + len),
            })?;
            (Token::Number, len)
        } else {
            self.operator(token)?
        };
        self.at += len;
        self.last = self.token;
        self.token = read;
        if read == Token::Variable {
            // What follows a variable is looked at before its value is.
            let (at, start, token, last) = (self.at, self.start, self.token, self.last);
            self.next()?;
            (self.at, self.start, self.token, self.last) = (at, start, token, last);
        }
        Ok(())
    }

    /// Returns the operator that a text starts with, and how long it is.
    fn operator(&self, text: &str) -> Result<(Token, usize), Fault> {
        if let Some(rest) = text.strip_prefix("++").or_else(|| text.strip_prefix("--")) {
            let is_before = rest
                .trim_start()
                .starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
            if self.token == Token::Variable {
                return Ok((Token::StepAfter, 2));
            }
            if self.token == Token::Number && self.last == Token::Step {
                return Err(if text.starts_with('+') {
                    "++: assignment requires lvalue".into()
                } else {
                    "--: assignment requires lvalue".into()
                });
            }
            if is_before {
                return Ok((Token::Step, 2));
            }
            let sign = if text.starts_with('+') { "+" } else { "-" };
            return Ok((Token::Operator(sign), 1));
        }
        let Some(operator) = OPERATORS.into_iter().find(|known| text.starts_with(known)) else {
            let is_operand_due = !matches!(self.token, Token::Number | Token::Variable)
                && self.token != Token::StepAfter;
            return Err(if is_operand_due {
                "syntax error: operand expected".into()
            } else {
                "syntax error: invalid arithmetic operator".into()
            });
        };
        let len = operator.len();
        let first = operator.chars().next().unwrap_or_default();
        let can_assign =
            matches!(operator, "<<" | ">>") || (len == 1 && "*/%+-&^|".contains(first));
        if can_assign && text.as_bytes().get(len) == Some(&b'=') {
            return Ok((Token::Assignment(first), len + 1));
        }
        if operator == "=" {
            return Ok((Token::Assignment('='), 1));
        }
        Ok((Token::Operator(operator), len))
    }

    fn is_at(&self, operator: &str) -> bool {
        matches!(self.token, Token::Operator(token) if token == operator)
    }

    /// Reads what commas join.
    fn list(&mut self) -> Result<(), Fault> {
        self.depth += 1;
        if self.depth > DEEPEST {
            return Err("expression recursion level exceeded".into());
        }
        self.assignment()?;
        while self.is_at(",") {
            self.next()?;
            self.assignment()?;
        }
        self.depth -= 1;
        Ok(())
    }

    fn assignment(&mut self) -> Result<(), Fault> {
        self.choice()?;
        if let Token::Assignment(operator) = self.token {
            if self.last != Token::Variable {
                return Err("attempted assignment to non-variable".into());
            }
            self.next()?;
            let start = self.start;
            self.assignment()?;
            if self.sought == Failure::Division && matches!(operator, '/' | '%') {
                self.note(start, self.start);
            }
        }
        Ok(())
    }

    fn choice(&mut self) -> Result<(), Fault> {
        self.binary(0)?;
        if !self.is_at("?") {
            return Ok(());
        }
        self.next()?;
        if self.token == Token::End || self.is_at(":") {
            return Err("expression expected".into());
        }
        self.list()?;
        if !self.is_at(":") {
            return Err("`:' expected for conditional expression".into());
        }
        self.next()?;
        if self.token == Token::End {
            return Err("expression expected".into());
        }
        self.choice()?;
        self.last = Token::Operator("?");
        Ok(())
    }

    /// Notes an operand that has been read.
    ///
    /// # Arguments
    ///
    /// * `start` - Where it starts.
    /// * `shown` - Where what bash shows does.
    fn note(&mut self, start: usize, shown: usize) {
        let end = if self.token == Token::End {
            self.text.len()
        } else {
            self.start
        };
        let text = self.text.get(start..end).unwrap_or_default().trim_end();
        self.operands.push(Operand {
            shown,
            is_zero: number::read(text) == Ok(0) && !text.is_empty(),
        });
    }

    fn binary(&mut self, level: usize) -> Result<(), Fault> {
        let Some(operators) = LEVELS.get(level) else {
            return self.power();
        };
        self.binary(level + 1)?;
        while let Token::Operator(operator) = self.token
            && operators.contains(&operator)
        {
            self.next()?;
            let start = self.start;
            self.binary(level + 1)?;
            if self.sought == Failure::Division && matches!(operator, "/" | "%") {
                self.note(start, start);
            }
            self.last = Token::Number;
        }
        Ok(())
    }

    fn power(&mut self) -> Result<(), Fault> {
        self.unary()?;
        while self.is_at("**") {
            self.next()?;
            let start = self.start;
            self.power()?;
            if self.sought == Failure::Exponent {
                self.note(start, self.start);
            }
            self.last = Token::Number;
        }
        Ok(())
    }

    fn unary(&mut self) -> Result<(), Fault> {
        let mut has_sign = false;
        while matches!(self.token, Token::Operator("!" | "~" | "+" | "-")) {
            self.next()?;
            has_sign = true;
        }
        self.operand()?;
        if has_sign {
            self.last = Token::Number;
        }
        Ok(())
    }

    fn operand(&mut self) -> Result<(), Fault> {
        match self.token {
            Token::Step => {
                self.last = Token::Step;
                self.next()?;
                self.token = Token::Number;
                self.last = Token::Step;
                self.next()
            }
            Token::Operator("(") => {
                self.next()?;
                self.list()?;
                if !self.is_at(")") {
                    return Err("missing `)'".into());
                }
                self.next()
            }
            Token::Number => self.next(),
            Token::Variable => {
                self.next()?;
                if self.token == Token::StepAfter {
                    self.token = Token::Number;
                    self.next()?;
                }
                Ok(())
            }
            _ => Err("syntax error: operand expected".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_bash_says() {
        for (expression, said) in [
            (
                "1+",
                "1+: syntax error: operand expected (error token is \"+\")",
            ),
            (
                " 1 + ",
                "1 + : syntax error: operand expected (error token is \"+ \")",
            ),
            (
                "1 + 08 + 2",
                "1 + 08: value too great for base (error token is \"08\")",
            ),
            (
                "1 2",
                "1 2: syntax error in expression (error token is \"2\")",
            ),
            (
                "1=2",
                "1=2: attempted assignment to non-variable (error token is \"=2\")",
            ),
            (
                "a?1",
                "a?1: `:' expected for conditional expression (error token is \"1\")",
            ),
            ("a?:2", "a?:2: expression expected (error token is \":2\")"),
            (
                "1.5",
                "1.5: syntax error: invalid arithmetic operator (error token is \".5\")",
            ),
            ("a[", "a[: bad array subscript (error token is \"a[\")"),
            ("(1+2", "(1+2: missing `)' (error token is \"2\")"),
        ] {
            assert_eq!(explain(expression, Failure::Syntax).as_deref(), Some(said));
        }
        assert_eq!(explain("a = (1 + 2) * 3", Failure::Syntax), None);
    }

    #[test]
    fn where_a_division_fails() {
        let division = |expression| explain(expression, Failure::Division).unwrap();
        assert_eq!(
            division("5/(3-3)+2"),
            "5/(3-3)+2: division by 0 (error token is \"(3-3)+2\")"
        );
        assert_eq!(
            division("6/2+1/0"),
            "6/2+1/0: division by 0 (error token is \"0\")"
        );
        assert_eq!(division("a/b/c"), "a/b/c: division by 0");
        let power = explain("2**-1", Failure::Exponent);
        assert_eq!(
            power.unwrap(),
            "2**-1: exponent less than 0 (error token is \"1\")"
        );
    }
}
