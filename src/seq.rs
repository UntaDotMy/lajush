//! `seq` built in, as GNU coreutils 9.12 has it: the arbitrary-precision
//! fast path for whole numbers in steps of up to 200, otherwise numbers
//! printed through a C `printf` conversion.
//!
//! Numbers are x87 `long double`s, as GNU's on x86 Linux ([`crate::ldouble`]).

use std::cmp::Ordering;
use std::io::{self, Write};

use brush_core::ExecutionResult;
use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::{CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::rawbytes;

use crate::builtin_io::{BROKEN_PIPE_STATUS, CHUNK, describe, gnu_quote};
use crate::cfmt::Spec as Conversion;
use crate::getopt::{Item, Spec, scan_to_operand};
use crate::ldouble::{self, LongDouble, ONE as LD_ONE, ZERO};
use crate::text_out::TextOut;

const SPEC: Spec = Spec {
    flags: "w",
    valued: "fs",
    optional: &[],
    long: &[("equal-width", false), ("format", true), ("separator", true), ("help", false), ("version", false)],
};

/// The largest step the fast path takes.
const FAST_STEP_LIMIT: u64 = 200;

/// C's `INT_MAX` precision: "print with `%g`".
const AUTO: i64 = i32::MAX as i64;

const USAGE: &str = "Usage: seq [OPTION]... LAST
  or:  seq [OPTION]... FIRST LAST
  or:  seq [OPTION]... FIRST INCREMENT LAST
Print numbers from FIRST to LAST, in steps of INCREMENT.

Mandatory arguments to long options are mandatory for short options too.
  -f, --format=FORMAT      use printf style floating-point FORMAT
  -s, --separator=STRING   use STRING to separate numbers (default: \\n)
  -w, --equal-width        equalize width by padding with leading zeroes
      --help        display this help and exit
      --version     output version information and exit

If FIRST or INCREMENT is omitted, it defaults to 1.  That is, an
omitted INCREMENT defaults to 1 even when LAST is smaller than FIRST.
The sequence of numbers ends when the sum of the current number and
INCREMENT would become greater than LAST.
FIRST, INCREMENT, and LAST are interpreted as floating point values.
INCREMENT is usually positive if FIRST is smaller than LAST, and
INCREMENT is usually negative if FIRST is greater than LAST.
INCREMENT must not be 0; none of FIRST, INCREMENT and LAST may be NaN.
FORMAT must be suitable for printing one argument of type 'double';
it defaults to %.PRECf if FIRST, INCREMENT, and LAST are all fixed point
decimal numbers with maximum precision PREC, and to %g otherwise.
";

/// Why seq stopped before printing: GNU's message, and whether the hint to
/// try `--help` follows it.
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    Usage(String),
    Plain(String),
    Text(String),
}

/// One printf conversion with the text around it (`%%` already one `%`).
#[derive(Debug, Clone, PartialEq)]
struct Format {
    prefix: String,
    spec: Conversion,
    conv: char,
    suffix: String,
}

impl Format {
    fn plain(spec: Conversion, conv: char) -> Self {
        Self { prefix: String::new(), spec, conv, suffix: String::new() }
    }

    /// The number alone, without prefix and suffix.
    fn number(&self, x: LongDouble) -> String {
        ldouble::format(&self.spec, x, self.conv)
    }

    /// Writes a number in this format.
    /// @param x: the number; @param out: where to.
    fn write(&self, x: LongDouble, out: &mut Vec<u8>) {
        out.extend_from_slice(&rawbytes::encode(&self.prefix));
        out.extend_from_slice(self.number(x).as_bytes());
        out.extend_from_slice(&rawbytes::encode(&self.suffix));
    }
}

/// seq's `long_double_format`: `fmt` checked for exactly one floating
/// conversion.
fn parse_format(fmt: &str) -> Result<Format, Stop> {
    let b = fmt.as_bytes();
    let mut prefix = Vec::new();
    let mut i = 0;
    while !(i < b.len() && b[i] == b'%' && b.get(i + 1) != Some(&b'%')) {
        if i >= b.len() {
            return Err(Stop::Plain(format!("format {} has no % directive", gnu_quote(b))));
        }
        prefix.push(b[i]);
        i += if b[i] == b'%' { 2 } else { 1 };
    }
    i += 1;
    let mut spec = Conversion::default();
    while let Some(&f) = b.get(i).filter(|f| b"-+#0 '".contains(f)) {
        match f {
            b'-' => spec.left = true,
            b'+' => spec.plus = true,
            b' ' => spec.space = true,
            b'#' => spec.alt = true,
            b'0' => spec.zero = true,
            _ => {}
        }
        i += 1;
    }
    let digits = |i: &mut usize| {
        let mut n: usize = 0;
        while let Some(d) = b.get(*i).filter(|d| d.is_ascii_digit()) {
            n = n.saturating_mul(10).saturating_add(usize::from(d - b'0'));
            *i += 1;
        }
        n
    };
    spec.width = digits(&mut i);
    if b.get(i) == Some(&b'.') {
        i += 1;
        spec.precision = Some(digits(&mut i));
    }
    if b.get(i) == Some(&b'L') {
        i += 1;
    }
    let conv = match fmt[i..].chars().next() {
        None => return Err(Stop::Plain(format!("format {} ends in %", gnu_quote(b)))),
        Some(c) if "efgaEFGA".contains(c) => c,
        Some(c) => return Err(Stop::Plain(format!("format {} has unknown %{c} directive", gnu_quote(b)))),
    };
    i += 1;
    let mut suffix = Vec::new();
    while i < b.len() {
        if b[i] == b'%' {
            if b.get(i + 1) != Some(&b'%') {
                return Err(Stop::Plain(format!("format {} has too many % directives", gnu_quote(b))));
            }
            i += 1;
        }
        suffix.push(b[i]);
        i += 1;
    }
    let text = |v: Vec<u8>| String::from_utf8(v).unwrap_or_default();
    Ok(Format { prefix: text(prefix), spec, conv, suffix: text(suffix) })
}

/// A parsed operand, with the width and precision seq gives its output.
#[derive(Debug, Clone, Copy)]
struct Operand {
    value: LongDouble,
    width: i64,
    precision: i64,
}

const ONE: Operand = Operand { value: LD_ONE, width: 1, precision: 0 };

/// seq's `scan_arg`: reads an operand.
/// @param arg: it.
fn scan_arg(arg: &str) -> Result<Operand, Stop> {
    let Some(value) = ldouble::parse(arg) else {
        return Err(Stop::Usage(format!("invalid floating point argument: {}", gnu_quote(arg))));
    };
    if value.is_nan() {
        return Err(Stop::Usage(format!("invalid 'not-a-number' argument: {}", gnu_quote(arg))));
    }
    let a = arg.trim_start_matches(|c| ldouble::c_space(c) || c == '+');
    let mut ret = Operand { value, width: 0, precision: AUTO };
    let decimal_point = a.find('.');
    if decimal_point.is_none() && !a.contains('p') {
        ret.precision = 0;
    }
    if !a.contains(['x', 'X']) && value.is_finite() {
        let mut fraction_len = 0i64;
        ret.width = a.len() as i64;
        if let Some(d) = decimal_point {
            let after = &a[d + 1..];
            fraction_len = after.find(['e', 'E']).unwrap_or(after.len()) as i64;
            ret.precision = fraction_len;
            ret.width += if fraction_len == 0 { -1 } else { i64::from(d == 0 || !a.as_bytes()[d - 1].is_ascii_digit()) };
        }
        if let Some(e) = a.find(['e', 'E']) {
            let mut exponent = strtol(&a[e + 1..]).max(-i64::MAX);
            ret.precision += if exponent < 0 { -exponent } else { -ret.precision.min(exponent) };
            ret.width -= (a.len() - e) as i64;
            if exponent < 0 {
                if let Some(d) = decimal_point {
                    if e == d + 1 {
                        ret.width += 1;
                    }
                } else {
                    ret.width += 1;
                }
                exponent = -exponent;
            } else {
                if decimal_point.is_some() && ret.precision == 0 && fraction_len != 0 {
                    ret.width -= 1;
                }
                exponent -= fraction_len.min(exponent);
            }
            ret.width += exponent;
        }
    }
    Ok(ret)
}

/// C's `strtol` in base 10: leading digits after an optional sign, 0 when
/// there are none.
fn strtol(text: &str) -> i64 {
    let (negative, t) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let digits = &t[..t.bytes().take_while(u8::is_ascii_digit).count()];
    let n: i64 = if digits.is_empty() { 0 } else { digits.parse().unwrap_or(i64::MAX) };
    if negative { -n } else { n }
}

/// seq's `get_default_format`.
fn default_format(first: Operand, step: Operand, last: Operand, equal_width: bool) -> Format {
    let prec = first.precision.max(step.precision);
    if prec != AUTO && last.precision != AUTO {
        let p = usize::try_from(prec).unwrap_or(0);
        if !equal_width {
            return Format::plain(Conversion { precision: Some(p), ..Default::default() }, 'f');
        }
        let mut first_width = first.width + (prec - first.precision);
        let mut last_width = last.width + (prec - last.precision);
        if last.precision != 0 && prec == 0 {
            last_width -= 1;
        }
        if last.precision == 0 && prec != 0 {
            last_width += 1;
        }
        if first.precision == 0 && prec != 0 {
            first_width += 1;
        }
        let width = usize::try_from(first_width.max(last_width)).unwrap_or(0);
        return Format::plain(Conversion { zero: true, width, precision: Some(p), ..Default::default() }, 'f');
    }
    Format::plain(Conversion::default(), 'g')
}

/// The most digits of the numbers [`Even`] writes, and the most text between them.
const SMALL: (usize, usize) = (17, 40);

/// A sequence of numbers that are not negative, have few digits, and all as many after the point: counted in the last of these.
#[derive(Debug, Clone, PartialEq)]
struct Even {
    first: u64,
    last: u64,
    step: u64,
    is_down: bool,
    /// How many digits each has at least.
    width: usize,
    /// How many of them are after the point.
    decimals: usize,
    /// What stands before each number, and behind it.
    around: [Vec<u8>; 2],
}

/// What to print: a sequence, through the fast path or a format.
#[derive(Debug)]
enum Plan {
    Even(Even),
    /// Whole numbers as decimal digits, `last` `None` for no end.
    Fast {
        first: Vec<u8>,
        last: Option<Vec<u8>>,
        step: u64,
    },
    Numbers {
        format: Format,
        first: LongDouble,
        step: LongDouble,
        last: LongDouble,
    },
}

#[derive(Debug)]
struct Run {
    plan: Plan,
    separator: String,
}

/// A step the fast path takes: more than 0, at most [`FAST_STEP_LIMIT`].
fn fast_step(step: LongDouble) -> Option<u64> {
    step.to_u64().filter(|n| (1..=FAST_STEP_LIMIT).contains(n))
}

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// The index of the first argument that is a negative number where an
/// option could start: GNU's seq stops reading options there.
fn negative_number_at(args: &[&str]) -> usize {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_bytes();
        if a.len() >= 2 && a[0] == b'-' && (a[1] == b'.' || a[1].is_ascii_digit()) {
            return i;
        }
        if a == b"--" || a == b"-" || a.first() != Some(&b'-') {
            return args.len();
        }
        i += 1;
        if let Some(long) = args[i - 1].strip_prefix("--") {
            let takes = |n: &str| n.starts_with(long);
            if !long.contains('=') && (takes("format") || takes("separator")) && !takes("equal-width") {
                i += 1;
            }
        } else {
            for (j, c) in args[i - 1][1..].char_indices() {
                if c == 'f' || c == 's' {
                    if j + 1 == args[i - 1].len() - 1 {
                        i += 1;
                    }
                    break;
                }
                if c != 'w' {
                    break;
                }
            }
        }
    }
    args.len()
}

/// Reads `seq`'s arguments.
/// @param args: what follows the name.
fn parse(args: &[&str]) -> Result<Run, Stop> {
    let stop = negative_number_at(args);
    let (items, first_operand) = scan_to_operand(&args[..stop], &SPEC);
    let (mut format, mut separator, mut equal_width) = (None, "\n".to_string(), false);
    for item in items {
        match item.map_err(Stop::Usage)? {
            Item::Long("help", _) => return Err(Stop::Text(USAGE.into())),
            Item::Long("version", _) => return Err(Stop::Text(format!("seq (lajush) {}\n", env!("CARGO_PKG_VERSION")))),
            Item::Short('f', v) | Item::Long("format", v) => format = v,
            Item::Short('s', v) | Item::Long("separator", v) => separator = v.unwrap_or_default(),
            Item::Short('w', _) | Item::Long("equal-width", _) => equal_width = true,
            _ => {}
        }
    }
    let operands = &args[first_operand.min(stop)..];
    if operands.is_empty() {
        return Err(Stop::Usage("missing operand".into()));
    }
    if operands.len() > 3 {
        return Err(Stop::Usage(format!("extra operand {}", gnu_quote(operands[3]))));
    }
    let format = format.map(|f| parse_format(&f)).transpose()?;
    if format.is_some() && equal_width {
        return Err(Stop::Usage("format string may not be specified when printing equal width strings".into()));
    }
    let simple = format.is_none() && !equal_width && separator.len() == 1;
    let n = operands.len();
    let fast_step_ok = n != 3 || (all_digits(operands[1]) && ldouble::parse(operands[1]).and_then(fast_step).is_some());
    if simple && all_digits(operands[0]) && (n == 1 || all_digits(operands[1])) && (n < 3 || (fast_step_ok && all_digits(operands[2]))) {
        let step = if n == 3 { ldouble::parse(operands[1]).and_then(fast_step).unwrap_or(1) } else { 1 };
        let first = if n == 1 { "1" } else { operands[0] };
        if let Some(even) = Even::new([first, &step.to_string(), operands[n - 1]], &whole_numbers(), &separator) {
            return Ok(Run { plan: Plan::Even(even), separator });
        }
        return Ok(Run { plan: Plan::Fast { first: first.into(), last: Some(operands[n - 1].into()), step }, separator });
    }
    let mut last = scan_arg(operands[0])?;
    let (mut first, mut step) = (ONE, ONE);
    if n > 1 {
        first = last;
        last = scan_arg(operands[1])?;
        if n > 2 {
            step = last;
            if step.value.is_zero() {
                return Err(Stop::Usage(format!("invalid Zero increment value: {}", gnu_quote(operands[1]))));
            }
            last = scan_arg(operands[2])?;
        }
    }
    if simple
        && first.precision == 0
        && step.precision == 0
        && last.precision == 0
        && first.value.is_finite()
        && first.value.compare(ZERO).is_some_and(Ordering::is_ge)
        && last.value.compare(ZERO).is_some_and(Ordering::is_ge)
        && let Some(step_size) = fast_step(step.value)
    {
        // `%0.Lf`, as GNU's asprintf gives it.
        let whole = |v: LongDouble| ldouble::format(&Conversion { precision: Some(0), ..Default::default() }, v, 'f').into_bytes();
        let fast_first = whole(first.value);
        let fast_last = last.value.is_finite().then(|| whole(last.value));
        if fast_first[0] != b'-' && fast_last.as_ref().is_none_or(|l| l[0] != b'-') {
            let plan = Plan::Fast { first: fast_first, last: fast_last, step: step_size };
            return Ok(Run { plan, separator });
        }
    }
    let format = format.unwrap_or_else(|| default_format(first, step, last, equal_width));
    let given = match *operands {
        [last] => ["1", "1", last],
        [first, last] => [first, "1", last],
        _ => [operands[0], operands[1], operands[2]],
    };
    if let Some(even) = Even::new(given, &format, &separator) {
        return Ok(Run { plan: Plan::Even(even), separator });
    }
    Ok(Run { plan: Plan::Numbers { format, first: first.value, step: step.value, last: last.value }, separator })
}

/// The format of whole numbers.
fn whole_numbers() -> Format {
    Format::plain(Conversion { precision: Some(0), ..Default::default() }, 'f')
}

/// A number written in plain digits, counted in the last of some decimals. @param text: it. @param decimals: how many. @returns whether it is negative, and what it is; nothing if it has more decimals, many digits, or is written another way.
fn counted(text: &str, decimals: usize) -> Option<(bool, u64)> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (whole, part) = digits.split_once('.').unwrap_or((digits, ""));
    if !all_digits(whole) || part.len() > decimals || !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let all = format!("{whole}{part:0<decimals$}");
    let all = all.trim_start_matches('0');
    let number = if all.is_empty() { 0 } else { all.parse().ok().filter(|_| all.len() <= SMALL.0)? };
    Some((digits.len() < text.len(), number))
}

/// Digit strings compared as numbers (no leading zeros past the first).
fn cmp_digits(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// `digits += step`, in decimal.
fn add(digits: &mut Vec<u8>, step: u64) {
    let mut carry = step;
    for d in digits.iter_mut().rev() {
        if carry == 0 {
            return;
        }
        let sum = u64::from(*d - b'0') + carry;
        *d = b'0' + (sum % 10) as u8;
        carry = sum / 10;
    }
    while carry > 0 {
        digits.insert(0, b'0' + (carry % 10) as u8);
        carry /= 10;
    }
}

/// seq's `seq_fast`: whole numbers from `first` by `step`. @param out: where to. @param first: the first number, as text. @param last: the last, if there is one. @param step: how much each is more than the one before. @param separator: what stands between two.
fn fast(out: &mut impl Write, first: &[u8], last: Option<&[u8]>, step: u64, separator: u8) -> io::Result<()> {
    let trim = |d: &[u8]| {
        let zeros = d.iter().take_while(|&&b| b == b'0').count().min(d.len() - 1);
        d[zeros..].to_vec()
    };
    let mut p = trim(first);
    let q = last.map(trim);
    if q.as_ref().is_some_and(|q| cmp_digits(&p, q).is_gt()) {
        return Ok(());
    }
    let mut buf = Vec::with_capacity(CHUNK + 64);
    buf.extend_from_slice(&p);
    loop {
        add(&mut p, step);
        if q.as_ref().is_some_and(|q| cmp_digits(&p, q).is_gt()) {
            break;
        }
        buf.push(separator);
        buf.extend_from_slice(&p);
        if buf.len() >= CHUNK {
            out.write_all(&buf[..CHUNK])?;
            buf.drain(..CHUNK);
        }
    }
    buf.push(b'\n');
    out.write_all(&buf)
}

/// The digits of the numbers below 100, two for each.
const PAIRS: [[u8; 2]; 100] = {
    let mut pairs = [[0; 2]; 100];
    let mut number = 0;
    while number < 100 {
        pairs[number as usize] = [b'0' + number / 10, b'0' + number % 10];
        number += 1;
    }
    pairs
};

impl Even {
    /// The sequence, if it is one. With six digits `%g` writes no larger number whole, and on the way down to 0 with decimals the last number may come out as a `-0`. @param given: the first number, the step and the last one, as they were written. @param format: how each is to be written. @param separator: what stands between two.
    fn new(given: [&str; 3], format: &Format, separator: &str) -> Option<Self> {
        let Conversion { width, precision, .. } = format.spec;
        let is_plain = format.spec == Conversion { width, precision, zero: format.spec.zero, ..Default::default() };
        let decimals = match (format.conv, precision) {
            ('f', Some(decimals)) => decimals,
            ('g', None) => 0,
            _ => return None,
        };
        if !is_plain || !format.spec.zero && width > 1 || width > SMALL.0 || decimals >= SMALL.0 {
            return None;
        }
        let [(is_negative, first), (is_down, step), (is_below, last)] = given.map(|text| counted(text, decimals).unwrap_or((true, 0)));
        let is_large = format.conv == 'g' && first.max(last) >= 1_000_000;
        if is_negative || is_below || step == 0 || is_large || is_down && last == 0 && decimals > 0 {
            return None;
        }
        let around = [&format.prefix, &format.suffix].map(|text| rawbytes::encode(text).into_owned());
        if around[0].len() + around[1].len() + rawbytes::encode(separator).len() > SMALL.1 {
            return None;
        }
        let width = (width - usize::from(decimals > 0).min(width)).max(decimals + 1);
        Some(Self { first, last, step, is_down, width, decimals, around })
    }

    /// How many numbers after one are written with the same digits before the last four. On the way down a number may get a digit less. @param number: that one. @param digits: how many it is written with.
    fn more_like(&self, number: u64, digits: usize) -> u64 {
        let low = number % 10_000;
        if !self.is_down {
            return (9_999 - low).min(self.last - number) / self.step;
        }
        let least = if digits > self.width { 10u64.pow(digits as u32 - 1) } else { 0 };
        low.min(number - self.last.max(least)) / self.step
    }

    /// Writes the sequence: the digits before the last four stay the same for many numbers in a row.
    /// @param out: where to; @param separator: what stands between two numbers.
    fn write(&self, out: &mut impl Write, separator: &[u8]) -> io::Result<()> {
        /// Room for a number, what stands around it and a separator.
        const ROOM: usize = 64;
        // @param number: a number.
        let is_past = |number: u64| if self.is_down { number < self.last } else { number > self.last };
        if is_past(self.first) {
            return Ok(());
        }
        let [before, behind] = &self.around;
        let between = [behind, separator, before].concat();
        let mut buf = vec![0; CHUNK + 2 * ROOM];
        let (mut start, mut at, mut number) = (behind.len() + separator.len(), 0, self.first);
        let mut like = [0; ROOM];
        like[..between.len()].copy_from_slice(&between);
        loop {
            let digits = (number.checked_ilog10().unwrap_or(0) as usize + 1).max(self.width);
            let size = between.len() + digits + usize::from(self.decimals > 0);
            // @param digit: which digit, counted from the last one.
            let place = |digit: usize| size - 1 - digit - usize::from(self.decimals > 0 && digit >= self.decimals);
            if self.decimals > 0 {
                like[size - 1 - self.decimals] = b'.';
            }
            let mut left = number;
            for digit in 0..digits {
                like[place(digit)] = b'0' + (left % 10) as u8;
                left /= 10;
            }
            let more = if digits < 4 { 0 } else { self.more_like(number, digits) };
            let last_four = if digits < 4 { [0; 4] } else { [place(3), place(2), place(1), place(0)] };
            let are_together = last_four[0] + 3 == last_four[3];
            let mut low = (number % 10_000) as usize;
            for _ in 0..=more {
                let room: &mut [u8; ROOM] = buf[at..].first_chunk_mut().expect("there is room for one more");
                *room = like;
                if digits >= 4 {
                    let (high, low) = (PAIRS[low / 100 % 100], PAIRS[low % 100]);
                    let digits = [high[0], high[1], low[0], low[1]];
                    if are_together {
                        room[last_four[0]..last_four[0] + 4].copy_from_slice(&digits);
                    } else {
                        for (place, digit) in last_four.iter().zip(digits) {
                            room[*place] = digit;
                        }
                    }
                }
                low = if self.is_down { low.wrapping_sub(self.step as usize) } else { low + self.step as usize };
                at += size;
                if at >= CHUNK {
                    out.write_all(&buf[start..CHUNK])?;
                    buf.copy_within(CHUNK..at, 0);
                    (start, at) = (0, at - CHUNK);
                }
            }
            let gone = (more + 1) * self.step;
            let next = if self.is_down { number.checked_sub(gone) } else { Some(number + gone) };
            match next.filter(|next| !is_past(*next)) {
                Some(next) => number = next,
                None => break,
            }
        }
        let end = [behind.as_slice(), b"\n"].concat();
        buf[at..at + end.len()].copy_from_slice(&end);
        out.write_all(&buf[start..at + end.len()])
    }
}

/// seq's `print_numbers`.
/// @param out: where to; @param format: how each is written; @param first: the first number; @param step: the distance to the next; @param last: the last; @param separator: what stands between two.
fn numbers(
    out: &mut impl Write,
    format: &Format,
    first: LongDouble,
    step: LongDouble,
    last: LongDouble,
    separator: &[u8],
) -> io::Result<()> {
    let descending = step.compare(ZERO) == Some(Ordering::Less);
    let past = |x: LongDouble| if descending { x.compare(last) == Some(Ordering::Less) } else { last.compare(x) == Some(Ordering::Less) };
    if past(first) {
        return Ok(());
    }
    let mut buf = Vec::with_capacity(CHUNK + 256);
    let mut x = first;
    let mut out_of_range = false;
    let mut i = 1u64;
    loop {
        let x0 = x;
        format.write(x, &mut buf);
        if out_of_range {
            break;
        }
        x = first.plus(LongDouble::from_u64(i).times(step));
        i += 1;
        out_of_range = past(x);
        // GNU prints the number just past LAST when it prints as LAST and
        // not as the number before: rounding must not lose the end.
        if out_of_range {
            let shown = format.number(x);
            if !(ldouble::parse(&shown).is_some_and(|v| v.compare(last) == Some(Ordering::Equal)) && shown != format.number(x0)) {
                break;
            }
        }
        buf.extend_from_slice(separator);
        if buf.len() >= CHUNK {
            out.write_all(&buf[..CHUNK])?;
            buf.drain(..CHUNK);
        }
    }
    buf.push(b'\n');
    out.write_all(&buf)
}

/// Writes the numbers.
/// @param out: where to; @param run: what is asked for.
fn print(out: &mut impl Write, run: &Run) -> io::Result<()> {
    match &run.plan {
        Plan::Even(even) => even.write(out, &rawbytes::encode(&run.separator)),
        Plan::Fast { first, last, step } => fast(out, first, last.as_deref(), *step, run.separator.as_bytes()[0]),
        Plan::Numbers { format, first, step, last } => numbers(out, format, *first, *step, *last, &rawbytes::encode(&run.separator)),
    }?;
    out.flush()
}

/// The `seq` builtin.
pub struct Seq {
    args: Vec<CommandArg>,
}

impl ParseArgs for Seq {
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - print a sequence of numbers\n"),
            _ => String::new(),
        })
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Seq {
    type Error = brush_core::Error;

    /// @param context: the running command.
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let args = crate::builtin_io::arg_texts(&self.args);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let result = match parse(&args) {
            Ok(run) => print(&mut TextOut::with_capacity(CHUNK, crate::stop::Watched(context.stdout())), &run),
            Err(Stop::Text(text)) => context.stdout().write_all(text.as_bytes()),
            Err(Stop::Usage(message)) => {
                let _ = writeln!(context.stderr(), "seq: {message}\nTry 'seq --help' for more information.");
                return Ok(ExecutionResult::new(1));
            }
            Err(Stop::Plain(message)) => {
                let _ = writeln!(context.stderr(), "seq: {message}");
                return Ok(ExecutionResult::new(1));
            }
        };
        let status = match result {
            Ok(()) => 0,
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => BROKEN_PIPE_STATUS,
            Err(e) => {
                let _ = writeln!(context.stderr(), "seq: write error: {}", describe(&e));
                1
            }
        };
        Ok(ExecutionResult::new(status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seq(args: &[&str]) -> Result<String, Stop> {
        let run = parse(args)?;
        let mut out = Vec::new();
        print(&mut out, &run).unwrap();
        Ok(String::from_utf8(out).unwrap())
    }

    #[test]
    fn whole_numbers_as_one_by_one() {
        let ends = [0, 1, 2, 7, 9, 10, 11, 99, 100, 101, 998, 1000, 9_990, 9_999, 10_000, 10_001, 12_345, 19_999, 20_003, 110_000];
        for (first, last) in ends.iter().flat_map(|first| ends.iter().map(move |last| (*first, *last))) {
            for (step, width, separator, decimals) in
                [(1, 1, "\n", 0), (7, 5, ", ", 2), (3, 1, "", 0), (250, 4, "--", 3), (9_999, 3, " ", 1), (12_345, 9, "\n", 5)]
            {
                for is_down in [false, true] {
                    let mut out = Vec::new();
                    let around = [b"<".to_vec(), vec![b'>'; decimals]];
                    let even = Even { first, last, step, is_down, width: width.max(decimals + 1), decimals, around };
                    even.write(&mut out, separator.as_bytes()).unwrap();
                    let mut numbers = vec![];
                    let mut next = Some(first);
                    while let Some(number) = next.filter(|number| if is_down { *number >= last } else { *number <= last }) {
                        let mut text = format!("{number:0width$}", width = even.width);
                        if decimals > 0 {
                            text.insert(text.len() - decimals, '.');
                        }
                        numbers.push(format!("<{text}{}", ">".repeat(decimals)));
                        next = if is_down { number.checked_sub(step) } else { Some(number + step) };
                    }
                    let end = if numbers.is_empty() { "" } else { "\n" };
                    let shown = format!("{first} {step} {last} {width} {is_down} {decimals}");
                    assert!(String::from_utf8(out).unwrap() == numbers.join(separator) + end, "{shown}");
                }
            }
        }
        assert_eq!(seq(&["-w", "8", "11"]).unwrap(), "08\n09\n10\n11\n");
        assert_eq!(seq(&["-s", ", ", "3", "-1", "0"]).unwrap(), "3, 2, 1, 0\n");
        assert_eq!(seq(&["-w", "3", "-1", "-1"]).unwrap(), "03\n02\n01\n00\n-1\n");
        assert_eq!(seq(&["007", "9"]).unwrap(), "7\n8\n9\n");
        assert_eq!(seq(&["-f", "a%03gb", "9", "11"]).unwrap(), "a009b\na010b\na011b\n");
        assert_eq!(seq(&["-f", "%g", "999999", "1000001"]).unwrap(), "999999\n1e+06\n1e+06\n");
        assert_eq!(seq(&["-f", "%.1f", "9.5", ".25", "10"]).unwrap(), "9.5\n9.8\n10.0\n");
        assert_eq!(seq(&["-w", "9.95", "0.05", "10.1"]).unwrap(), "09.95\n10.00\n10.05\n10.10\n");
        assert_eq!(seq(&["0.3", "-0.1", "0.1"]).unwrap(), "0.3\n0.2\n0.1\n");
    }

    #[test]
    fn sequences() {
        for (args, want) in [
            (&["3"][..], "1\n2\n3\n"),
            (&["-3"], ""),
            (&["--", "-3", "-1"], "-3\n-2\n-1\n"),
            (&["1", "0.5", "3"], "1.0\n1.5\n2.0\n2.5\n3.0\n"),
            (&["-0", "2"], "-0\n1\n2\n"),
            (&["0x1p1", "4"], "2\n3\n4\n"),
            (&["18446744073709551614", "18446744073709551616"], "18446744073709551614\n18446744073709551615\n18446744073709551616\n"),
            (&["-w", "-1", "1"], "-1\n00\n01\n"),
            (&["-w", "1", "0.5", "2"], "1.0\n1.5\n2.0\n"),
            (&["-s", "", "3"], "123\n"),
            (&["-f", "%%%g", "2"], "%1\n%2\n"),
            (&["-f", "%a", "1"], "0x8p-3\n"),
            (&["-f", "%a", "0.1", "1"], "0xc.ccccccccccccccdp-7\n"),
            (&["-f", "%.20g", "0.1", "0.1", "0.3"], "0.1\n0.2\n0.30000000000000000001\n"),
            (
                &["-f", "%.0f", "18446744073709551615", "18446744073709551617"],
                "18446744073709551615\n18446744073709551616\n18446744073709551616\n",
            ),
            (&["-f", "%5.1f", "-s,", "3"], "  1.0,  2.0,  3.0\n"),
            (&["-f", "%G", "0.00001", "1", "2"], "1E-05\n1.00001\n"),
            (&["0", "0.1", "0.3"], "0.0\n0.1\n0.2\n0.3\n"),
            (&["1e2", "1e2", "3e2"], "100\n200\n300\n"),
            (&["5", "1"], ""),
        ] {
            assert_eq!(seq(args).as_deref(), Ok(want), "{args:?}");
        }
    }

    #[test]
    fn errors() {
        for (args, want) in [
            (&[][..], Stop::Usage("missing operand".into())),
            (&["1", "2", "3", "4"], Stop::Usage("extra operand '4'".into())),
            (&["1", "0", "5"], Stop::Usage("invalid Zero increment value: '0'".into())),
            (&["nan"], Stop::Usage("invalid 'not-a-number' argument: 'nan'".into())),
            (&["a"], Stop::Usage("invalid floating point argument: 'a'".into())),
            (&["-inf"], Stop::Usage("invalid option -- 'i'".into())),
            (&["-f", "%d", "3"], Stop::Plain("format '%d' has unknown %d directive".into())),
            (&["-f", "%g %g", "3"], Stop::Plain("format '%g %g' has too many % directives".into())),
            (&["-f", "", "3"], Stop::Plain("format '' has no % directive".into())),
            (&["-f", "x%", "3"], Stop::Plain("format 'x%' ends in %".into())),
            (&["-w", "-f", "%g", "3"], Stop::Usage("format string may not be specified when printing equal width strings".into())),
        ] {
            assert_eq!(seq(args), Err(want), "{args:?}");
        }
    }

    #[test]
    fn options_stop_at_a_negative_number() {
        assert_eq!(negative_number_at(&["-s", "-1", "-2"]), 2, "-1 is -s's value");
        assert_eq!(negative_number_at(&["-ws", "-1", "-.5"]), 2);
        assert_eq!(negative_number_at(&["--sep", "-1", "-2"]), 2);
        assert_eq!(negative_number_at(&["--sep=-1", "-2"]), 1);
        assert_eq!(negative_number_at(&["1", "-2"]), 2);
    }
}
