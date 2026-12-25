//! In-process `expr`.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::io::Write;

use brush_core::{rawbytes, stack};
use num_bigint::BigInt;
use regex_syntax::hir::{Hir, Look};

use crate::builtin_io::gnu_quote;
use crate::gnu_regex::{Dialect, Syntax, parse_as};
use crate::posix_match::Regex;
use crate::tool::{Io, tool};
use crate::utf8::Chars;

tool!(Expr, "expr", "evaluate an expression", run);

/// The status of an expression that is none.
const INVALID: u8 = 2;
/// The status where the result cannot be written.
const FAILURE: u8 = 3;

/// Why there is no result.
type Fault = String;

/// Runs `expr`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    io.write_failed = FAILURE;
    if let [only] = args
        && only.len() > 2
    {
        if "--help".starts_with(only) {
            return io.say(USAGE);
        }
        if "--version".starts_with(only) {
            return io.say(&format!("expr (lajush) {}\n", env!("CARGO_PKG_VERSION")));
        }
    }
    let args = if let ["--", rest @ ..] = args { rest } else { args };
    if args.is_empty() {
        io.misused("expr", "missing operand");
        return INVALID;
    }
    let mut reader = Reader { args, at: 0, chars: Chars::of_input(io.counts_bytes) };
    let value = reader.either(true).and_then(|value| match reader.args.get(reader.at) {
        Some(more) => Err(format!("syntax error: unexpected argument {}", gnu_quote(*more))),
        None => Ok(value),
    });
    match value {
        Ok(value) => {
            let mut shown = value.text();
            shown.push(b'\n');
            let _ = io.out.write_all(&shown);
            u8::from(value.is_null())
        }
        Err(fault) => {
            io.complain("expr", &fault);
            INVALID
        }
    }
}

/// What a part of an expression comes to.
#[derive(Clone)]
enum Value {
    Number(BigInt),
    Text(Vec<u8>),
}

impl Value {
    /// The bytes it is written as.
    fn text(&self) -> Vec<u8> {
        match self {
            Value::Number(number) => number.to_string().into_bytes(),
            Value::Text(text) => text.clone(),
        }
    }

    /// The number it is, or is written as.
    fn number(&self) -> Option<BigInt> {
        match self {
            Value::Number(number) => Some(number.clone()),
            Value::Text(text) => {
                let digits = text.strip_prefix(b"-").unwrap_or(text);
                let is_number = !digits.is_empty() && digits.iter().all(u8::is_ascii_digit);
                is_number.then(|| BigInt::parse_bytes(text, 10)).flatten()
            }
        }
    }

    /// Whether it counts as false: nothing, or a zero however it is written.
    fn is_null(&self) -> bool {
        match self {
            Value::Number(number) => *number == BigInt::ZERO,
            Value::Text(text) if text.is_empty() => true,
            Value::Text(text) => {
                let digits = text.strip_prefix(b"-").unwrap_or(text);
                !digits.is_empty() && digits.iter().all(|&digit| digit == b'0')
            }
        }
    }

    /// A length or a place, as `substr` takes it: one below 0 is past every end. It is nothing where it is no number.
    fn size(&self) -> Option<usize> {
        let number = self.number()?;
        Some(if number < BigInt::ZERO { usize::MAX } else { usize::try_from(number).unwrap_or(usize::MAX - 1).min(usize::MAX - 1) })
    }
}

/// How two values are compared.
type Test = fn(Ordering) -> bool;

/// Reads an expression and works it out on the way, each kind of operator in a function of its own.
struct Reader<'a> {
    args: &'a [&'a str],
    /// The next argument.
    at: usize,
    chars: Chars,
}

impl Reader<'_> {
    /// Takes the next argument if it is this word. @param word: the word.
    fn takes(&mut self, word: &str) -> bool {
        let is_it = self.args.get(self.at) == Some(&word);
        self.at += usize::from(is_it);
        is_it
    }

    /// Takes the next argument if it is one of some words. @param words: them, each with what it stands for.
    fn takes_one<T: Copy>(&mut self, words: &[(&str, T)]) -> Option<T> {
        let next = self.args.get(self.at)?;
        let (_, found) = words.iter().find(|(word, _)| word == next)?;
        self.at += 1;
        Some(*found)
    }

    /// The next argument, whatever it says.
    fn token(&mut self) -> Result<Value, Fault> {
        self.needs_more()?;
        self.at += 1;
        Ok(Value::Text(rawbytes::encode(self.args[self.at - 1]).into_owned()))
    }

    /// Says what is wrong where the arguments end too soon.
    fn needs_more(&self) -> Result<(), Fault> {
        if self.at < self.args.len() {
            return Ok(());
        }
        Err(format!("syntax error: missing argument after {}", self.last()))
    }

    /// The argument taken last, in quotes.
    fn last(&self) -> String {
        gnu_quote(self.args[self.at - 1])
    }

    /// `A | B`. @param is_live: whether the result counts; where it does not, nothing in it can fail.
    fn either(&mut self, is_live: bool) -> Result<Value, Fault> {
        let mut left = self.both(is_live)?;
        while self.takes("|") {
            let right = self.both(is_live && left.is_null())?;
            if left.is_null() {
                left = if right.is_null() { Value::Number(BigInt::ZERO) } else { right };
            }
        }
        Ok(left)
    }

    /// `A & B`. @param is_live: whether the result counts.
    fn both(&mut self, is_live: bool) -> Result<Value, Fault> {
        let mut left = self.compared(is_live)?;
        while self.takes("&") {
            let right = self.compared(is_live && !left.is_null())?;
            if left.is_null() || right.is_null() {
                left = Value::Number(BigInt::ZERO);
            }
        }
        Ok(left)
    }

    /// `A < B` and the other comparisons. @param is_live: whether the result counts.
    fn compared(&mut self, is_live: bool) -> Result<Value, Fault> {
        const TESTS: [(&str, Test); 7] = [
            ("<", Ordering::is_lt),
            ("<=", Ordering::is_le),
            ("=", Ordering::is_eq),
            ("==", Ordering::is_eq),
            ("!=", Ordering::is_ne),
            (">=", Ordering::is_ge),
            (">", Ordering::is_gt),
        ];
        let mut left = self.sum(is_live)?;
        while let Some(test) = self.takes_one(&TESTS) {
            let right = self.sum(is_live)?;
            let order = match (left.number(), right.number()) {
                (Some(left), Some(right)) => left.cmp(&right),
                _ => left.text().cmp(&right.text()),
            };
            left = Value::Number(u8::from(is_live && test(order)).into());
        }
        Ok(left)
    }

    /// `A + B` and `A - B`. @param is_live: whether the result counts.
    fn sum(&mut self, is_live: bool) -> Result<Value, Fault> {
        let mut left = self.product(is_live)?;
        while let Some(is_plus) = self.takes_one(&[("+", true), ("-", false)]) {
            let right = self.product(is_live)?;
            if is_live {
                let (a, b) = numbers(&left, &right)?;
                left = Value::Number(if is_plus { a + b } else { a - b });
            }
        }
        Ok(left)
    }

    /// `A * B`, `A / B` and `A % B`. @param is_live: whether the result counts.
    fn product(&mut self, is_live: bool) -> Result<Value, Fault> {
        let mut left = self.matched(is_live)?;
        while let Some(sign) = self.takes_one(&[("*", '*'), ("/", '/'), ("%", '%')]) {
            let right = self.matched(is_live)?;
            if is_live {
                let (a, b) = numbers(&left, &right)?;
                if sign != '*' && b == BigInt::ZERO {
                    return Err("division by zero".into());
                }
                left = Value::Number(match sign {
                    '*' => a * b,
                    '/' => a / b,
                    _ => a % b,
                });
            }
        }
        Ok(left)
    }

    /// `TEXT : PATTERN`. @param is_live: whether the result counts.
    fn matched(&mut self, is_live: bool) -> Result<Value, Fault> {
        let mut left = self.word(is_live)?;
        while self.takes(":") {
            let right = self.word(is_live)?;
            if is_live {
                left = found(&left, &right, self.chars)?;
            }
        }
        Ok(left)
    }

    /// The operators that are words, and what stands by itself. @param is_live: whether the result counts.
    fn word(&mut self, is_live: bool) -> Result<Value, Fault> {
        stack::with_room(|| self.word_here(is_live))
    }

    /// [`Self::word`], with room on the stack. @param is_live: whether the result counts.
    fn word_here(&mut self, is_live: bool) -> Result<Value, Fault> {
        self.needs_more()?;
        if self.takes("+") {
            return self.token();
        }
        if self.takes("length") {
            let text = self.word(is_live)?.text();
            return Ok(Value::Number(characters(&text, self.chars).count().into()));
        }
        if self.takes("match") {
            let text = self.word(is_live)?;
            let pattern = self.word(is_live)?;
            return if is_live { found(&text, &pattern, self.chars) } else { Ok(text) };
        }
        if self.takes("index") {
            let text = self.word(is_live)?.text();
            let wanted = self.word(is_live)?.text();
            let mut all = characters(&text, self.chars);
            let place = all.position(|one| characters(&wanted, self.chars).any(|other| one == other));
            return Ok(Value::Number(place.map_or(0, |place| place + 1).into()));
        }
        if self.takes("substr") {
            let text = self.word(is_live)?.text();
            let (from, length) = (self.word(is_live)?, self.word(is_live)?);
            let part = match (from.size(), length.size()) {
                (Some(from), Some(length)) if from > 0 && length < usize::MAX => {
                    characters(&text, self.chars).skip(from - 1).take(length).collect::<Vec<_>>().concat()
                }
                _ => Vec::new(),
            };
            return Ok(Value::Text(part));
        }
        if self.takes("(") {
            let inside = self.either(is_live)?;
            if self.at == self.args.len() {
                return Err(format!("syntax error: expecting ')' after {}", self.last()));
            }
            if !self.takes(")") {
                return Err(format!("syntax error: expecting ')' instead of {}", gnu_quote(self.args[self.at])));
            }
            return Ok(inside);
        }
        if self.takes(")") {
            return Err("syntax error: unexpected ')'".into());
        }
        self.token()
    }
}

/// Two values as numbers. @param left: the first. @param right: the second.
fn numbers(left: &Value, right: &Value) -> Result<(BigInt, BigInt), Fault> {
    left.number().zip(right.number()).ok_or_else(|| "non-integer argument".to_owned())
}

/// The characters of a text, and the bytes that belong to none. @param text: the text. @param chars: what a character is.
fn characters(mut text: &[u8], chars: Chars) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let (first, rest) = text.split_at(chars.step(text).0);
        text = rest;
        Some(first)
    })
}

/// A pattern, as it was compiled last: a loop asks for the same one over and over.
struct Kept {
    pattern: Vec<u8>,
    chars: Chars,
    regex: Regex,
    has_groups: bool,
}

thread_local! {
    static KEPT: RefCell<Option<Kept>> = const { RefCell::new(None) };
}

/// What a pattern finds at the start of a text: its first group, or how many characters it takes. @param text: the text. @param pattern: the pattern. @param chars: what a character is.
fn found(text: &Value, pattern: &Value, chars: Chars) -> Result<Value, Fault> {
    let (text, pattern) = (text.text(), pattern.text());
    KEPT.with_borrow_mut(|kept| {
        if kept.as_ref().is_none_or(|kept| kept.pattern != pattern || kept.chars != chars) {
            *kept = None;
            let mut parsed = parse_as(&rawbytes::decode(&pattern), Syntax::Basic, Dialect::Loose, false, chars)?;
            let has_groups = parsed.groups > 0;
            parsed.hir = Hir::concat(vec![Hir::look(Look::Start), parsed.hir]);
            let regex = Regex::new(parsed, pattern.clone(), false, false)?;
            *kept = Some(Kept { pattern, chars, regex, has_groups });
        }
        let Some(kept) = kept else { return Err("no pattern".into()) };
        let mut places = Vec::new();
        let is_found = kept.regex.search(&text, 0, kept.has_groups, &mut places)?;
        // @param nth: which group.
        let part = |nth: usize| places.get(nth).copied().flatten().map_or(&[][..], |(from, to)| &text[from..to]);
        Ok(match (is_found, kept.has_groups) {
            (true, true) => Value::Text(part(1).to_vec()),
            (true, false) => Value::Number(characters(part(0), chars).count().into()),
            (false, true) => Value::Text(Vec::new()),
            (false, false) => Value::Number(BigInt::ZERO),
        })
    })
}

const USAGE: &str = r"Usage: expr EXPRESSION
Work out EXPRESSION, each part of it an argument of its own, and print what it
comes to. Later kinds of operators in this list bind closer:

  A | B                A unless it is empty or 0, else B
  A & B                A if neither is empty or 0, else 0
  A < B  <=  =  !=  >=  >   1 or 0; by value if both are integers, else as text
  A + B    A - B       integers of any size
  A * B  A / B  A % B
  TEXT : PATTERN       match a basic regular expression at the start of TEXT:
                       what \(...\) took, or how many characters were matched
  match TEXT PATTERN   the same
  substr TEXT FROM N   N characters of TEXT from FROM on; the first is 1
  index TEXT CHARS     where the first of CHARS stands in TEXT, or 0
  length TEXT          how many characters TEXT has
  + WORD               WORD as text, even if it is an operator
  ( EXPRESSION )

      --help     display this help and exit
      --version  output version information and exit

The status is 0, or 1 if the result is empty or 0, 2 if EXPRESSION is none, and
3 if the result cannot be written. Quote operators that mean something to the
shell, as \* and '('.
";

#[cfg(test)]
mod tests {
    use super::*;

    /// What an expression comes to, or what is wrong with it. @param words: its arguments, a space between them.
    fn of(words: &str) -> Result<String, String> {
        let args: Vec<&str> = words.split(' ').collect();
        let value = Reader { args: &args, at: 0, chars: Chars::Utf8 }.either(true)?;
        Ok(String::from_utf8(value.text()).unwrap())
    }

    #[test]
    fn operators_bind_as_they_do_in_gnu() {
        for (words, result) in [
            ("1 + 2 * 3", "7"),
            ("( 1 + 2 ) * 3", "9"),
            ("-7 / 2", "-3"),
            ("-7 % 2", "-1"),
            ("10 < 9", "0"),
            ("a10 < a9", "1"),
            ("01 = 1", "1"),
            ("0 | b", "b"),
            ("-0 | 0", "0"),
            ("a & b", "a"),
            ("1 | 1 / 0", "1"),
            ("99999999999999999999 + 1", "100000000000000000000"),
        ] {
            assert_eq!(of(words).as_deref(), Ok(result), "{words}");
        }
    }

    #[test]
    fn text_is_counted_in_characters() {
        for (words, result) in [
            ("length héé", "3"),
            ("substr héé 2 9", "éé"),
            ("substr abc 0 2", ""),
            ("substr abc 2 -1", ""),
            ("index héé é", "2"),
            ("index abc x", "0"),
            ("héé : h.*", "3"),
            ("a/b.c : .*/\\(.*\\)", "b.c"),
            ("abc : \\(x\\)", ""),
            ("xabc : a", "0"),
            ("abab : \\(ab\\)\\1", "ab"),
            ("+ length", "length"),
        ] {
            assert_eq!(of(words).as_deref(), Ok(result), "{words}");
        }
    }

    #[test]
    fn what_is_wrong_is_told_in_gnus_words() {
        for (words, message) in [
            ("1 +", "syntax error: missing argument after '+'"),
            ("( 1", "syntax error: expecting ')' after '1'"),
            ("( 1 2", "syntax error: expecting ')' instead of '2'"),
            (")", "syntax error: unexpected ')'"),
            ("1 / 0", "division by zero"),
            ("1 + a", "non-integer argument"),
            ("a : \\(", "Unmatched ( or \\("),
        ] {
            assert_eq!(of(words), Err(message.to_owned()), "{words}");
        }
    }

    #[test]
    fn brackets_nest_as_deep_as_there_are_arguments() {
        let words = format!("{}1{}", "( ".repeat(100_000), " )".repeat(100_000));
        assert_eq!(of(&words).as_deref(), Ok("1"));
    }
}
