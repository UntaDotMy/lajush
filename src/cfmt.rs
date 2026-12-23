//! C `printf` conversions of a number (`%d`, `%o`, `%x`, `%u`, `%e`, `%f`, `%g` and their capitals) with flags, width and precision, as glibc prints a `double`: used by `awk`'s `printf` and `seq -f`. Each is written at the end of a text that is there already, so a line of many costs no text of its own for each.

use std::fmt::{self, Write as _};

/// A conversion's flags, width and precision.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Spec {
    pub(crate) left: bool,
    pub(crate) plus: bool,
    pub(crate) space: bool,
    pub(crate) alt: bool,
    pub(crate) zero: bool,
    pub(crate) width: usize,
    pub(crate) precision: Option<usize>,
}

impl Spec {
    /// Pads `body` to the width; zeros go after the first `sign` bytes.
    /// @param body: what is padded. @param numeric: whether zeros may fill it. @param sign: how many of its bytes are its sign or prefix.
    pub(crate) fn pad(&self, mut body: String, numeric: bool, sign: usize) -> String {
        self.fill(&mut body, 0, numeric, sign);
        body
    }

    /// [`Self::pad`] for what `out` holds from byte `start` on.
    /// @param out: the text so far. @param start: where the conversion starts in it. @param numeric: whether zeros may fill it. @param sign: how many of its bytes are its sign or prefix.
    pub(crate) fn fill(&self, out: &mut String, start: usize, numeric: bool, sign: usize) {
        if self.width == 0 {
            return;
        }
        let missing = self.width.saturating_sub(out[start..].chars().count());
        if missing == 0 {
            return;
        }
        if self.left {
            out.extend(std::iter::repeat_n(' ', missing));
        } else if self.zero && numeric {
            out.insert_str(start + sign, &"0".repeat(missing));
        } else {
            out.insert_str(start, &" ".repeat(missing));
        }
    }

    /// @param negative: whether the number is below 0.
    pub(crate) fn sign(&self, negative: bool) -> &'static str {
        if negative {
            "-"
        } else if self.plus {
            "+"
        } else if self.space {
            " "
        } else {
            ""
        }
    }

    /// Writes a whole number's digits, of which at least the precision, after its prefix.
    /// @param out: the text so far. @param prefix: its sign, or `0x`. @param digits: its digits.
    fn whole(&self, out: &mut String, prefix: &str, digits: fmt::Arguments<'_>) {
        let start = out.len();
        out.push_str(prefix);
        write!(out, "{digits}").expect("writing to a string does not fail");
        let first = start + prefix.len();
        if let Some(least) = self.precision {
            if least == 0 && &out[first..] == "0" {
                out.truncate(first);
            }
            let missing = least.saturating_sub(out.len() - first);
            out.insert_str(first, &"0".repeat(missing));
        }
        Spec { zero: self.zero && self.precision.is_none(), ..*self }.fill(out, start, true, prefix.len());
    }

    /// `%d` and `%i`. @param out: the text so far. @param v: the number.
    pub(crate) fn push_int(&self, out: &mut String, v: f64) {
        if !v.is_finite() {
            return self.push_float(out, v, 'f');
        }
        let t = v.trunc();
        let sign = self.sign(t < 0.0);
        if self.width == 0 && self.precision.is_none() && t.abs() < 1e18 {
            out.push_str(sign);
            return push_whole(out, (t as i64).unsigned_abs());
        }
        if t.abs() < 1e38 {
            self.whole(out, sign, format_args!("{}", t.abs() as u128));
        } else {
            self.whole(out, sign, format_args!("{:.0}", t.abs()));
        }
    }

    /// `%o`, `%x`, `%X` and `%u`. @param out: the text so far. @param v: the number. @param conv: which of them.
    pub(crate) fn push_unsigned(&self, out: &mut String, v: f64, conv: char) {
        if !v.is_finite() {
            return self.push_float(out, v, 'f');
        }
        let t = v.trunc();
        let u = if t < 0.0 {
            (t as i64) as u64 as u128
        } else if t < 3.4e38 {
            t as u128
        } else {
            u128::MAX
        };
        let has_zero = || (u == 0 && self.precision != Some(0)) || self.precision.is_some_and(|least| least > format!("{u:o}").len());
        let prefix = match conv {
            'o' if self.alt && !has_zero() => "0",
            'x' if self.alt && u != 0 => "0x",
            'X' if self.alt && u != 0 => "0X",
            _ => "",
        };
        match conv {
            'o' => self.whole(out, prefix, format_args!("{u:o}")),
            'x' => self.whole(out, prefix, format_args!("{u:x}")),
            'X' => self.whole(out, prefix, format_args!("{u:X}")),
            _ => self.whole(out, prefix, format_args!("{u}")),
        }
    }

    /// `%e`, `%f`, `%g` and their capitals. @param v: the number. @param conv: which of them.
    pub(crate) fn float(&self, v: f64, conv: char) -> String {
        let mut out = String::new();
        self.push_float(&mut out, v, conv);
        out
    }

    /// [`Self::float`] at the end of a text. @param out: the text so far. @param v: the number. @param conv: which of them.
    pub(crate) fn push_float(&self, out: &mut String, v: f64, conv: char) {
        let start = out.len();
        let sign = self.sign(v.is_sign_negative() && !v.is_nan());
        if !v.is_finite() {
            let sign = if v.is_nan() { if v.is_sign_negative() { "-" } else { self.sign(false) } } else { sign };
            out.push_str(sign);
            out.push_str(match (v.is_nan(), conv.is_ascii_uppercase()) {
                (true, false) => "nan",
                (true, true) => "NAN",
                (false, false) => "inf",
                (false, true) => "INF",
            });
            return self.fill(out, start, false, 0);
        }
        out.push_str(sign);
        let a = v.abs();
        let p = self.precision.unwrap_or(6);
        match conv.to_ascii_lowercase() {
            'f' => {
                write!(out, "{a:.p$}").expect("writing to a string does not fail");
                if self.alt && p == 0 {
                    out.push('.');
                }
            }
            'e' => out.push_str(&exp_form(a, p, self.alt)),
            _ => push_general(out, a, p.max(1), self.alt),
        }
        if conv.is_ascii_uppercase() {
            out[start..].make_ascii_uppercase();
        }
        self.fill(out, start, true, sign.len());
    }
}

/// `a` (not negative) as C's `%.{p}e`: `1.500000e+03`.
/// @param a: the number. @param p: digits after the point. @param alt: keep a point with none after it.
fn exp_form(a: f64, p: usize, alt: bool) -> String {
    let s = format!("{a:.p$e}");
    let (mantissa, exp) = s.split_once('e').unwrap_or((&s, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let dot = if alt && p == 0 { "." } else { "" };
    format!("{mantissa}{dot}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
}

/// Writes `a` (not negative) as C's `%.{p}g`, or `%#.{p}g`.
/// @param out: the text so far. @param a: the number. @param p: how many digits, at least 1. @param alt: keep the zeros at the end.
fn push_general(out: &mut String, a: f64, p: usize, alt: bool) {
    let rounded = format!("{a:.*e}", p - 1);
    let (mantissa, exp) = rounded.split_once('e').unwrap_or((&rounded, "0"));
    let x: i32 = exp.parse().unwrap_or(0);
    let (first, rest) = mantissa.split_at(1);
    let rest = rest.strip_prefix('.').unwrap_or(rest);
    let rest = if alt { rest } else { rest.trim_end_matches('0') };
    // @param out: where to; @param n: how many.
    let zeros = |out: &mut String, n: usize| out.extend(std::iter::repeat_n('0', n));
    let whole = usize::try_from(x).unwrap_or(0);
    if x < -4 || x >= p as i32 {
        out.push_str(first);
        if alt || !rest.is_empty() {
            out.push('.');
        }
        out.push_str(rest);
        write!(out, "e{}{:02}", if x < 0 { '-' } else { '+' }, x.unsigned_abs()).expect("writing to a string does not fail");
    } else if x < 0 {
        out.push_str("0.");
        zeros(out, x.unsigned_abs() as usize - 1);
        out.push_str(first);
        out.push_str(rest);
    } else {
        out.push_str(first);
        out.push_str(&rest[..whole.min(rest.len())]);
        zeros(out, whole.saturating_sub(rest.len()));
        if alt || rest.len() > whole {
            out.push('.');
            out.push_str(rest.get(whole..).unwrap_or(""));
        }
    }
}

/// Writes a whole number. @param out: the text so far. @param n: the number.
pub(crate) fn push_whole(out: &mut String, mut n: u64) {
    let mut digits = [0; 20];
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.push_str(std::str::from_utf8(&digits[at..]).expect("digits are ASCII"));
}

/// `%g`'s trailing zeros removed (and a bare `.`), the exponent kept.
pub(crate) fn trim_zeros(s: &str) -> String {
    let (mantissa, exp) = match s.find('e') {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, ""),
    };
    if !mantissa.contains('.') {
        return s.to_string();
    }
    let m = mantissa.trim_end_matches('0').trim_end_matches('.');
    format!("{m}{exp}")
}
