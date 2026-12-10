//! C `printf` conversions of a number (`%d`, `%o`, `%x`, `%u`, `%e`, `%f`,
//! `%g` and their capitals) with flags, width and precision, as glibc
//! prints a `double`: used by `awk`'s `printf` and `seq -f`.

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
    pub(crate) fn pad(&self, body: String, numeric: bool, sign: usize) -> String {
        let len = body.chars().count();
        if len >= self.width {
            return body;
        }
        let fill = self.width - len;
        if self.left {
            body + &" ".repeat(fill)
        } else if self.zero && numeric {
            format!("{}{}{}", &body[..sign], "0".repeat(fill), &body[sign..])
        } else {
            " ".repeat(fill) + &body
        }
    }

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

    /// `%d` and `%i`.
    pub(crate) fn int(&self, v: f64) -> String {
        if !v.is_finite() {
            return self.float(v, 'f');
        }
        let t = v.trunc();
        let mut digits = if t.abs() < 1e38 { (t.abs() as u128).to_string() } else { format!("{:.0}", t.abs()) };
        let zero_pad = self.precision.is_none();
        if let Some(p) = self.precision {
            if p == 0 && t == 0.0 {
                digits.clear();
            }
            while digits.len() < p {
                digits.insert(0, '0');
            }
        }
        let sign = self.sign(t < 0.0);
        let s = Spec { zero: self.zero && zero_pad, ..*self };
        s.pad(format!("{sign}{digits}"), true, sign.len())
    }

    /// `%o`, `%x`, `%X` and `%u`.
    pub(crate) fn unsigned(&self, v: f64, conv: char) -> String {
        if !v.is_finite() {
            return self.float(v, 'f');
        }
        let t = v.trunc();
        let u = if t < 0.0 {
            (t as i64) as u64 as u128
        } else if t < 3.4e38 {
            t as u128
        } else {
            u128::MAX
        };
        let mut digits = match conv {
            'o' => format!("{u:o}"),
            'x' => format!("{u:x}"),
            'X' => format!("{u:X}"),
            _ => u.to_string(),
        };
        let zero_pad = self.precision.is_none();
        if let Some(p) = self.precision {
            if p == 0 && u == 0 {
                digits.clear();
            }
            while digits.len() < p {
                digits.insert(0, '0');
            }
        }
        let prefix = match conv {
            'o' if self.alt && !digits.starts_with('0') => "0",
            'x' if self.alt && u != 0 => "0x",
            'X' if self.alt && u != 0 => "0X",
            _ => "",
        };
        let s = Spec { zero: self.zero && zero_pad, ..*self };
        s.pad(format!("{prefix}{digits}"), true, prefix.len())
    }

    /// `%e`, `%f`, `%g` and their capitals.
    pub(crate) fn float(&self, v: f64, conv: char) -> String {
        let upper = conv.is_ascii_uppercase();
        let sign = self.sign(v.is_sign_negative() && !v.is_nan());
        if !v.is_finite() {
            let word = if v.is_nan() { "nan" } else { "inf" };
            let word = if upper { word.to_ascii_uppercase() } else { word.to_string() };
            let sign = if v.is_nan() { if v.is_sign_negative() { "-" } else { self.sign(false) } } else { sign };
            return self.pad(format!("{sign}{word}"), false, 0);
        }
        let a = v.abs();
        let p = self.precision.unwrap_or(6);
        let body = match conv.to_ascii_lowercase() {
            'f' => {
                let mut s = format!("{a:.p$}");
                if self.alt && p == 0 {
                    s.push('.');
                }
                s
            }
            'e' => exp_form(a, p, self.alt),
            _ => {
                let p = p.max(1);
                let e = exp_form(a, p - 1, false);
                let x: i32 = e.rsplit_once('e').and_then(|(_, x)| x.parse().ok()).unwrap_or(0);
                let mut s = if x < -4 || x >= p as i32 {
                    exp_form(a, p - 1, self.alt)
                } else {
                    let decimals = usize::try_from(p as i32 - 1 - x).unwrap_or(0);
                    let mut s = format!("{a:.decimals$}");
                    if self.alt && !s.contains('.') {
                        s.push('.');
                    }
                    s
                };
                if !self.alt {
                    s = trim_zeros(&s);
                }
                s
            }
        };
        let body = if upper { body.to_ascii_uppercase() } else { body };
        self.pad(format!("{sign}{body}"), true, sign.len())
    }
}

/// `a` (not negative) as C's `%.{p}e`: `1.500000e+03`.
fn exp_form(a: f64, p: usize, alt: bool) -> String {
    let s = format!("{a:.p$e}");
    let (mantissa, exp) = s.split_once('e').unwrap_or((&s, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let dot = if alt && p == 0 { "." } else { "" };
    format!("{mantissa}{dot}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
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
