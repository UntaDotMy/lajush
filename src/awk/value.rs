//! awk's values: numbers, strings and strings from input that look like
//! numbers, with gawk's conversions between them and its `printf`.

use std::fmt::Write as _;

use super::text::Text;
use crate::cfmt::{Spec, push_whole};

/// A scalar value.
#[derive(Clone, Debug, Default)]
pub(super) enum Value {
    /// Never assigned: both `""` and `0`.
    #[default]
    Uninit,
    Num(f64),
    Str(Text),
    /// Input (a field, `getline var`, `-v`, `split`): gawk's "strnum" when
    /// it looks like a number, compared as one, else a string. Whether it
    /// does is looked at only where that matters ([`Value::number`]), so a
    /// field that is only printed is never parsed (perf put that parse at
    /// about a tenth of `{print $2,$1}`).
    Input(Text),
}

/// A [`Value`] seen where it lies: comparing, counting and printing a field or a variable copies none of it.
#[derive(Clone, Copy, Debug)]
pub(super) enum Look<'a> {
    Uninit,
    Num(f64),
    Str(&'a str),
    Input(&'a str),
}

impl Look<'_> {
    /// The value as a number.
    pub(super) fn num(self) -> f64 {
        match self {
            Look::Uninit => 0.0,
            Look::Num(n) => n,
            Look::Str(s) | Look::Input(s) => str_to_num(s),
        }
    }

    /// The number, when this is one for comparing and sorting: never
    /// assigned (0), a number, or input that looks like one.
    pub(super) fn number(self) -> Option<f64> {
        match self {
            Look::Uninit => Some(0.0),
            Look::Num(n) => Some(n),
            Look::Str(_) => None,
            Look::Input(s) => looks_numeric(s),
        }
    }

    /// Whether a condition that is this value holds.
    pub(super) fn truthy(self) -> bool {
        match self {
            Look::Uninit => false,
            Look::Num(n) => n != 0.0,
            Look::Str(s) => !s.is_empty(),
            Look::Input(s) => looks_numeric(s).map_or(!s.is_empty(), |n| n != 0.0),
        }
    }

    /// Writes the value as text. @param out: the text so far. @param fmt: how a number that is not whole is written (`CONVFMT` or `OFMT`).
    pub(super) fn push(self, out: &mut String, fmt: &str) {
        match self {
            Look::Uninit => {}
            Look::Num(n) => push_num(out, n, fmt),
            Look::Str(s) | Look::Input(s) => out.push_str(s),
        }
    }

    /// A copy that stands when what was seen is gone.
    pub(super) fn to_value(self) -> Value {
        match self {
            Look::Uninit => Value::Uninit,
            Look::Num(n) => Value::Num(n),
            Look::Str(s) => Value::str(s),
            Look::Input(s) => Value::input(s),
        }
    }

    /// The value as text. @param fmt: as [`Self::push`] has it.
    pub(super) fn text(self, fmt: &str) -> Text {
        match self {
            Look::Uninit => Text::default(),
            Look::Num(n) => Text::from(num_to_str(n, fmt)),
            Look::Str(s) | Look::Input(s) => Text::from(s),
        }
    }
}

impl<'a> Look<'a> {
    /// The value as text that is only read. @param fmt: as [`Self::push`] has it. @param room: where a number is written.
    pub(super) fn read(self, fmt: &str, room: &'a mut String) -> &'a str {
        match self {
            Look::Uninit => "",
            Look::Num(n) => {
                push_num(room, n, fmt);
                room
            }
            Look::Str(s) | Look::Input(s) => s,
        }
    }
}

impl Value {
    /// @param s: the string.
    pub(super) fn str(s: &str) -> Value {
        Value::Str(Text::from(s))
    }

    /// A value from input (a field, `getline var`, `-v`, `split`): a number
    /// if it looks like one. @param s: the input.
    pub(super) fn input(s: impl Into<Text>) -> Value {
        Value::Input(s.into())
    }

    #[inline]
    pub(super) fn look(&self) -> Look<'_> {
        match self {
            Value::Uninit => Look::Uninit,
            Value::Num(n) => Look::Num(*n),
            Value::Str(s) => Look::Str(s),
            Value::Input(s) => Look::Input(s),
        }
    }

    pub(super) fn num(&self) -> f64 {
        self.look().num()
    }

    /// As [`Look::number`].
    pub(super) fn number(&self) -> Option<f64> {
        self.look().number()
    }

    /// gawk's `typeof`.
    pub(super) fn type_name(&self) -> &'static str {
        match self {
            Value::Uninit => "untyped",
            Value::Num(_) => "number",
            Value::Str(_) => "string",
            Value::Input(s) if looks_numeric(s).is_some() => "strnum",
            Value::Input(_) => "string",
        }
    }

    /// The string, a number converted with `convfmt`. @param convfmt: `CONVFMT`.
    pub(super) fn text(&self, convfmt: &str) -> Text {
        match self {
            Value::Str(s) | Value::Input(s) => s.clone(),
            _ => self.look().text(convfmt),
        }
    }

    pub(super) fn truthy(&self) -> bool {
        self.look().truthy()
    }
}

/// 10 to the power of each place.
const TENS: [f64; 16] = [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15];

/// The number `bytes` starts with, and where it ends, when it is written plainly: digits, perhaps with a point, few enough that the digits and the power of ten are both exact, so one division rounds as the full reading does. Nothing for any other.
/// @param bytes: the text.
fn plain(bytes: &[u8]) -> Option<(f64, usize)> {
    let mut n: u64 = 0;
    // @param i: where they may start.
    let mut digits = |mut i: usize| {
        while let Some(digit) = bytes.get(i).map(|b| b.wrapping_sub(b'0')).filter(|digit| *digit < 10) {
            n = n.wrapping_mul(10).wrapping_add(u64::from(digit));
            i += 1;
        }
        i
    };
    let whole = digits(0);
    let end = if bytes.get(whole) == Some(&b'.') { digits(whole + 1) } else { whole };
    let places = end.saturating_sub(whole + 1);
    let count = whole + places;
    let most = if places == 0 { 18 } else { 15 };
    if count == 0 || count > most || matches!(bytes.get(end), Some(b'e' | b'E')) {
        return None;
    }
    Some((if places == 0 { n as f64 } else { n as f64 / TENS[places] }, end))
}

/// The number at the start of `s`, as `strtod` reads it (decimal only, as
/// gawk reads data); 0 if none. @param s: the text.
pub(super) fn str_to_num(s: &str) -> f64 {
    if let Some((n, _)) = plain(s.as_bytes()) {
        return n;
    }
    let t = s.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let b = t.as_bytes();
    let mut i = 0;
    if matches!(b.first(), Some(b'+' | b'-')) {
        i += 1;
    }
    let rest = &t[i..];
    if rest.len() >= 3 && i == 1 {
        let word = rest[..3].to_ascii_lowercase();
        if word == "inf" {
            return if b[0] == b'-' { f64::NEG_INFINITY } else { f64::INFINITY };
        }
        if word == "nan" {
            return if b[0] == b'-' { -f64::NAN } else { f64::NAN };
        }
    }
    let digits = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut any = i > digits;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        any |= i > frac;
    }
    if !any {
        return 0.0;
    }
    if i < b.len() && matches!(b[i], b'e' | b'E') {
        let mut j = i + 1;
        if j < b.len() && matches!(b[j], b'+' | b'-') {
            j += 1;
        }
        if j < b.len() && b[j].is_ascii_digit() {
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            i = j;
        }
    }
    t[..i].parse().unwrap_or(0.0)
}

/// The number `s` is, if all of it (but surrounding blanks) is one.
/// @param s: the text.
pub(super) fn looks_numeric(s: &str) -> Option<f64> {
    if s.as_bytes().first().is_none_or(u8::is_ascii_alphabetic) {
        return None;
    }
    if let Some((n, end)) = plain(s.as_bytes())
        && end == s.len()
    {
        return Some(n);
    }
    let t = s.trim_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let b = t.as_bytes();
    if b.is_empty() {
        return None;
    }
    let mut i = usize::from(matches!(b[0], b'+' | b'-'));
    if b.len() == i + 3 && i == 1 {
        let word = t[1..].to_ascii_lowercase();
        if word == "inf" || word == "nan" {
            return Some(str_to_num(t));
        }
    }
    let start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut any = i > start;
    // A whole string of digits (with an optional sign) is the common
    // field: add it up directly instead of paying for the float parser
    // (F23: the parse was most of a field's number cost). At most 18
    // digits fit in a `u64`, and the `u64` to `f64` step rounds the exact
    // integer the same way the parser does, so longer strings fall
    // through to the parser below.
    if i == b.len() && any {
        let digits = &b[start..i];
        if digits.len() <= 18 {
            let mut n: u64 = 0;
            for &d in digits {
                n = n * 10 + u64::from(d - b'0');
            }
            let n = n as f64;
            return Some(if b[0] == b'-' { -n } else { n });
        }
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        any |= i > frac;
    }
    if !any {
        return None;
    }
    if i < b.len() && matches!(b[i], b'e' | b'E') {
        i += 1;
        if i < b.len() && matches!(b[i], b'+' | b'-') {
            i += 1;
        }
        let exp = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp {
            return None;
        }
    }
    (i == b.len()).then(|| t.parse().unwrap_or(0.0))
}

/// The digits a `CONVFMT` or `OFMT` of the usual form (`%.6g`) asks for. @param fmt: the format.
fn digits_of(fmt: &str) -> Option<usize> {
    let digits = fmt.strip_prefix("%.")?.strip_suffix('g')?;
    (!digits.is_empty() && digits.len() < 3 && digits.bytes().all(|b| b.is_ascii_digit())).then(|| digits.parse().ok())?
}

/// A number as text: an integer in full, anything else through `fmt`
/// (`CONVFMT` or `OFMT`). @param n: the number. @param fmt: the format.
pub(super) fn num_to_str(n: f64, fmt: &str) -> String {
    let mut out = String::new();
    push_num(&mut out, n, fmt);
    out
}

/// Writes a whole number of a usual size; false, with nothing written, for any other. @param out: the text so far. @param n: the number.
#[inline]
pub(super) fn push_if_whole(out: &mut String, n: f64) -> bool {
    let whole = n as i64;
    if whole as f64 != n || whole.unsigned_abs() >= 1_000_000_000_000_000_000 || whole == 0 && n.is_sign_negative() {
        return false;
    }
    if whole < 0 {
        out.push('-');
    }
    push_whole(out, whole.unsigned_abs());
    true
}

/// [`num_to_str`] at the end of a text. @param out: the text so far. @param n: the number. @param fmt: the format.
pub(super) fn push_num(out: &mut String, n: f64, fmt: &str) {
    if n == n.trunc() && n.is_finite() {
        if n.is_sign_negative() {
            out.push('-');
        }
        let size = n.abs();
        if size < 1e18 {
            push_whole(out, size as u64);
        } else {
            write!(out, "{size:.0}").expect("writing to a string does not fail");
        }
    } else if n.is_finite() {
        match digits_of(fmt) {
            Some(digits) => Spec { precision: Some(digits), ..Spec::default() }.push_float(out, n, 'g'),
            None if Format::new(fmt).write(out, &[Value::Num(n)], fmt, fmt).is_ok() => {}
            None => write!(out, "{n}").expect("writing to a string does not fail"),
        }
    } else {
        out.push_str(match (n.is_nan(), n.is_sign_negative()) {
            (true, true) => "-nan",
            (true, false) => "+nan",
            (false, true) => "-inf",
            (false, false) => "+inf",
        });
    }
}

/// Why `printf` failed: gawk's fatal message.
#[derive(Debug)]
pub(super) struct FormatError(pub(super) String);

/// A `printf` format, read once however often it is used.
pub(super) struct Format(Vec<Piece>);

/// A part of a [`Format`].
enum Piece {
    Text(String),
    Conversion(Conversion),
}

/// What writes an argument.
struct Conversion {
    spec: Spec,
    /// Where the `*` stands that takes the width from an argument.
    width: Option<usize>,
    /// Where the `*` stands that takes the precision from an argument.
    precision: Option<usize>,
    /// Which it is, or its text where that is not one of awk's: it is written as it stands.
    conv: Result<char, String>,
    /// Where its letter stands.
    at: usize,
}

/// A number written in the format, and where it ends. @param chars: the format. @param i: where the number starts.
fn number_in(chars: &[char], mut i: usize) -> (usize, usize) {
    let mut n: usize = 0;
    while let Some(d) = chars.get(i).and_then(|c| c.to_digit(10)) {
        n = n.saturating_mul(10).saturating_add(d as usize);
        i += 1;
    }
    (n, i)
}

impl Format {
    /// @param fmt: the format as written.
    pub(super) fn new(fmt: &str) -> Self {
        let chars: Vec<char> = fmt.chars().collect();
        let mut pieces = Vec::new();
        let mut text = String::new();
        let mut i = 0;
        while i < chars.len() {
            let start = i;
            i += 1;
            if chars[start] != '%' || chars.get(i) == Some(&'%') {
                i += usize::from(chars[start] == '%');
                text.push(chars[start]);
                continue;
            }
            let mut spec = Spec::default();
            while let Some(&f) = chars.get(i) {
                match f {
                    '-' => spec.left = true,
                    '+' => spec.plus = true,
                    ' ' => spec.space = true,
                    '#' => spec.alt = true,
                    '0' => spec.zero = true,
                    _ => break,
                }
                i += 1;
            }
            // @param i: where it may stand.
            let star = |i: usize| (chars.get(i) == Some(&'*')).then_some(i);
            let width = star(i);
            if width.is_some() {
                i += 1;
            } else {
                (spec.width, i) = number_in(&chars, i);
            }
            let mut precision = None;
            if chars.get(i) == Some(&'.') {
                i += 1;
                precision = star(i);
                if precision.is_some() {
                    i += 1;
                } else {
                    let (digits, end) = number_in(&chars, i);
                    spec.precision = Some(digits);
                    i = end;
                }
            }
            while matches!(chars.get(i), Some('h' | 'l' | 'L' | 'q' | 'j' | 'z' | 't')) {
                i += 1;
            }
            let conv = chars.get(i).copied().filter(|c| "cdiouxXeEfFgGs".contains(*c));
            let at = i;
            i = (i + 1).min(chars.len());
            pieces.push(Piece::Text(std::mem::take(&mut text)));
            let conv = conv.ok_or_else(|| chars[start..i].iter().collect());
            pieces.push(Piece::Conversion(Conversion { spec, width, precision, conv, at }));
        }
        pieces.push(Piece::Text(text));
        pieces.retain(|piece| !matches!(piece, Piece::Text(text) if text.is_empty()));
        Format(pieces)
    }

    /// gawk's `format_tree`: writes the format filled from `args`.
    /// @param out: the text so far. @param args: what fills it. @param fmt: the format as written, for the message. @param convfmt: `CONVFMT`.
    pub(super) fn write(&self, out: &mut String, args: &[Value], fmt: &str, convfmt: &str) -> Result<(), FormatError> {
        let mut args = args.iter();
        // @param at: how far the output has got.
        let mut next = |at: usize| {
            args.next().ok_or_else(|| {
                let place = " ".repeat(at);
                FormatError(format!("not enough arguments to satisfy format string\n\t`{fmt}'\n\t{place}^ ran out for this one"))
            })
        };
        for piece in &self.0 {
            let conversion = match piece {
                Piece::Text(text) => {
                    out.push_str(text);
                    continue;
                }
                Piece::Conversion(conversion) => conversion,
            };
            let mut spec = conversion.spec;
            if let Some(at) = conversion.width {
                let width = next(at)?.num().trunc();
                spec.left |= width < 0.0;
                spec.width = width.abs() as usize;
            }
            if let Some(at) = conversion.precision {
                let precision = next(at)?.num().trunc();
                spec.precision = (precision >= 0.0).then_some(precision as usize);
            }
            let conv = match &conversion.conv {
                Ok(conv) => *conv,
                Err(text) => {
                    out.push_str(text);
                    continue;
                }
            };
            let arg = next(conversion.at)?.look();
            let start = out.len();
            match conv {
                'c' => {
                    match arg {
                        Look::Num(n) => {
                            out.extend(Some(n.trunc()).filter(|n| (0.0..1_114_112.0).contains(n)).and_then(|n| char::from_u32(n as u32)))
                        }
                        other => out.extend(other.text(convfmt).chars().next()),
                    }
                    spec.fill(out, start, false, 0);
                }
                'd' | 'i' => spec.push_int(out, arg.num()),
                'o' | 'u' | 'x' | 'X' => spec.push_unsigned(out, arg.num(), conv),
                'e' | 'E' | 'f' | 'F' | 'g' | 'G' => spec.push_float(out, arg.num(), conv),
                _ => {
                    arg.push(out, convfmt);
                    if let Some(most) = spec.precision
                        && let Some((end, _)) = out[start..].char_indices().nth(most)
                    {
                        out.truncate(start + end);
                    }
                    spec.fill(out, start, false, 0);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Input is a strnum only when the whole of it looks like a number, as
    /// gawk's `typeof` says, though that is decided only when asked.
    #[test]
    fn input_is_a_number_only_when_the_whole_of_it_looks_like_one() {
        // @param s: the input.
        let i = |s: &str| Value::input(s);
        for (s, kind, number, truthy) in [
            (" 12 ", "strnum", 12.0, true),
            ("1e3", "strnum", 1000.0, true),
            ("0", "strnum", 0.0, false),
            ("-0.0", "strnum", 0.0, false),
            ("12abc", "string", 12.0, true),
            ("abc", "string", 0.0, true),
            ("", "string", 0.0, false),
        ] {
            let v = i(s);
            assert_eq!((v.type_name(), v.num(), v.truthy()), (kind, number, truthy), "{s:?}");
            assert_eq!(v.number().is_some(), kind == "strnum", "{s:?}");
        }
    }

    /// What `printf` writes, or says. @param fmt: the format. @param args: what fills it.
    fn f(fmt: &str, args: &[Value]) -> String {
        let mut out = String::new();
        Format::new(fmt).write(&mut out, args, fmt, "%.6g").map_or_else(|e| e.0, |()| out)
    }

    #[test]
    fn numbers_print_as_gawk_prints_them() {
        assert_eq!(num_to_str(1.0 / 3.0, "%.6g"), "0.333333");
        assert_eq!(num_to_str(1e6, "%.6g"), "1000000");
        assert_eq!(num_to_str(1e20, "%.6g"), "100000000000000000000");
        assert_eq!(num_to_str(0.1 + 0.2, "%.6g"), "0.3");
        assert_eq!(num_to_str(2.5, "%.6g"), "2.5");
        assert_eq!(num_to_str(1.23456, "%.2g"), "1.2");
        assert_eq!(num_to_str(1e-5, "%.6g"), "1e-05");
    }

    /// The answers are glibc's own.
    #[test]
    fn printf_writes_a_number_as_c_does() {
        for (fmt, n, want) in [
            ("%d", 0.0, "0"),
            ("%d", 42.0, "42"),
            ("%d", -42.0, "-42"),
            ("%5d", -7.0, "   -7"),
            ("%-5d|", -7.0, "-7   |"),
            ("%05d", -42.0, "-0042"),
            ("%+d", 7.0, "+7"),
            ("% d", 7.0, " 7"),
            ("%.3d", -7.0, "-007"),
            ("%+08.3d", -7.0, "    -007"),
            ("%.0d", 0.0, ""),
            ("%.0d", -42.0, "-42"),
            ("%o", 8.0, "10"),
            ("%#o", 8.0, "010"),
            ("%#o", 0.0, "0"),
            ("%x", 255.0, "ff"),
            ("%x", 0.0, "0"),
            ("%#x", 255.0, "0xff"),
            ("%#x", 0.0, "0"),
            ("%#X", 255.0, "0XFF"),
            ("%#010x", 255.0, "0x000000ff"),
            ("%#.3o", 8.0, "010"),
            ("%.0x", 0.0, ""),
            ("%8.4u", 42.0, "    0042"),
            ("%f", 0.1, "0.100000"),
            ("%f", -1e10, "-10000000000.000000"),
            ("%.0f", 0.5, "0"),
            ("%.0f", 1.5, "2"),
            ("%.0f", 2.5, "2"),
            ("%#.0f", 3.0, "3."),
            ("%08.2f", -3.25, "-0003.25"),
            ("%+.3f", 2.0, "+2.000"),
            ("%-9.1f|", 2.25, "2.2      |"),
            ("%e", 0.0, "0.000000e+00"),
            ("%e", 12_345.678, "1.234568e+04"),
            ("%.0e", 15.0, "2e+01"),
            ("%#.0E", 15.0, "2.E+01"),
            ("%012.3e", -1.5e-07, "-001.500e-07"),
            ("%g", 0.0, "0"),
            ("%g", 1e5, "100000"),
            ("%g", 1e6, "1e+06"),
            ("%g", 0.0001, "0.0001"),
            ("%g", 1e-05, "1e-05"),
            ("%g", 123_456_789.0, "1.23457e+08"),
            ("%g", 0.1 + 0.2, "0.3"),
            ("%g", 100.0, "100"),
            ("%G", 1e-10, "1E-10"),
            ("%#g", 1.0, "1.00000"),
            ("%#g", 1e10, "1.00000e+10"),
            ("%.3g", 1234.0, "1.23e+03"),
            ("%.3g", 0.000_123_45, "0.000123"),
            ("%.17g", 0.1, "0.10000000000000001"),
            ("%.0g", 25.0, "2e+01"),
            ("%10.3g|", 2.71875, "      2.72|"),
            ("%010g", -2.5, "-0000002.5"),
        ] {
            assert_eq!(f(fmt, &[Value::Num(n)]), want, "{fmt} of {n}");
        }
    }

    #[test]
    fn strings_read_as_strtod_reads_them() {
        assert_eq!(str_to_num("3x"), 3.0);
        assert_eq!(str_to_num("0x10"), 0.0);
        assert_eq!(str_to_num(" 1e2 "), 100.0);
        assert_eq!(str_to_num(".5"), 0.5);
        assert_eq!(str_to_num("e5"), 0.0);
        assert_eq!(looks_numeric(" 12 "), Some(12.0));
        assert_eq!(looks_numeric("1e"), None);
        assert_eq!(looks_numeric("."), None);
        assert_eq!(looks_numeric("0x11"), None);
        // Whole digit strings add up directly (F23 fast path), with the
        // same values the float parser gives, including the sign of -0.
        assert_eq!(looks_numeric("007"), Some(7.0));
        assert_eq!(looks_numeric("+42"), Some(42.0));
        assert_eq!(looks_numeric("-42"), Some(-42.0));
        assert!(looks_numeric("-0").unwrap().is_sign_negative());
        assert_eq!(looks_numeric("123456789012345678"), Some(123456789012345678.0));
        // Past 18 digits it falls back to the parser, which rounds the
        // same way; the values agree with a straight parse.
        assert_eq!(looks_numeric("1234567890123456789"), Some("1234567890123456789".parse().unwrap()));
        assert_eq!(looks_numeric("999999999999999999999999999999"), Some("999999999999999999999999999999".parse().unwrap()));
        assert_eq!(looks_numeric("12 "), Some(12.0));
        assert_eq!(Value::input("123").num(), 123.0);
    }

    #[test]
    fn printf_matches_c() {
        let n = |v: f64| Value::Num(v);
        let s = Value::str;
        assert_eq!(f("%s|%5s|%-5s|%.2s", &[s("abc"), s("abc"), s("abc"), s("abc")]), "abc|  abc|abc  |ab");
        assert_eq!(f("%d|%5d|%-5d|%05d|%+d|% d", &[n(42.0), n(42.0), n(42.0), n(42.0), n(42.0), n(42.0)]), "42|   42|42   |00042|+42| 42");
        assert_eq!(
            f("%x %X %o %c %c %e %g %G", &[n(255.0), n(255.0), n(8.0), n(65.0), s("hello"), n(1234.5), n(0.0001), n(1e20)]),
            "ff FF 10 A h 1.234500e+03 0.0001 1E+20"
        );
        assert_eq!(f("%5.1f%%", &[n(99.44)]), " 99.4%");
        assert_eq!(f("%*d|%-*d|", &[n(4.0), n(7.0), n(3.0), n(8.0)]), "   7|8  |");
        assert_eq!(f("%i %u", &[n(-3.9), n(3.0)]), "-3 3");
        assert_eq!(f("%d %d", &[Value::input("0x11"), n(1e3)]), "0 1000");
        assert_eq!(f("%03d-%s", &[n(7.0), s("z")]), "007-z");
        assert_eq!(f("%.4f", &[n(2f64.sqrt())]), "1.4142");
        assert_eq!(f("%s\n", &[]), "not enough arguments to satisfy format string\n\t`%s\n'\n\t ^ ran out for this one");
    }
}
