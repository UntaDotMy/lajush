//! The x87 80-bit `long double` that GNU `seq` computes in on Linux: a
//! 64-bit significand, rounded to nearest (ties to even) after every
//! operation, read as glibc's `strtold` reads and printed exactly as its
//! `printf` prints (`%Lf`, `%Le`, `%Lg`, `%La`). Values below the smallest
//! normal number keep a full significand (no gradual underflow).

use std::cmp::Ordering;

use crate::cfmt::{Spec, trim_zeros};

/// The largest binary exponent of a significand in `[1, 2)`.
const MAX_EXP: i64 = 16383;
/// The binary exponent of the smallest number there is.
const MIN_EXP: i64 = -16445;

/// A `long double`. A finite value is `m × 2^e` with the top bit of `m` set.
#[derive(Clone, Copy, Debug)]
pub(crate) enum LongDouble {
    Zero { negative: bool },
    Finite { negative: bool, m: u64, e: i64 },
    Inf { negative: bool },
    Nan,
}

use LongDouble::{Finite, Inf, Nan, Zero};

/// 1.
pub(crate) const ONE: LongDouble = Finite { negative: false, m: 1 << 63, e: -63 };
/// +0.
pub(crate) const ZERO: LongDouble = Zero { negative: false };

impl LongDouble {
    /// @param v: a whole number.
    pub(crate) fn from_u64(v: u64) -> Self {
        from_big(false, &Big::from_u64(v), 0)
    }

    pub(crate) fn is_nan(self) -> bool {
        matches!(self, Nan)
    }

    pub(crate) fn is_finite(self) -> bool {
        matches!(self, Zero { .. } | Finite { .. })
    }

    pub(crate) fn is_zero(self) -> bool {
        matches!(self, Zero { .. })
    }

    /// The sign bit (set for `-0` too).
    pub(crate) fn is_sign_negative(self) -> bool {
        match self {
            Zero { negative } | Finite { negative, .. } | Inf { negative } => negative,
            Nan => false,
        }
    }

    /// The value as a whole number, if it is one that fits.
    pub(crate) fn to_u64(self) -> Option<u64> {
        match self {
            Zero { .. } => Some(0),
            Finite { negative: false, m, e } if (-63..=0).contains(&e) => {
                let shift = (-e) as u32;
                (m.trailing_zeros() >= shift).then(|| m >> shift)
            }
            _ => None,
        }
    }

    /// The product. @param other: the other factor.
    pub(crate) fn times(self, other: Self) -> Self {
        let negative = self.is_sign_negative() != other.is_sign_negative();
        match (self, other) {
            (Nan, _) | (_, Nan) | (Inf { .. }, Zero { .. }) | (Zero { .. }, Inf { .. }) => Nan,
            (Inf { .. }, _) | (_, Inf { .. }) => Inf { negative },
            (Zero { .. }, _) | (_, Zero { .. }) => Zero { negative },
            (Finite { m: a, e: ea, .. }, Finite { m: b, e: eb, .. }) => {
                from_big(negative, &Big::from_u128(u128::from(a) * u128::from(b)), ea + eb)
            }
        }
    }

    /// The sum. @param other: the other summand.
    pub(crate) fn plus(self, other: Self) -> Self {
        match (self, other) {
            (Nan, _) | (_, Nan) => Nan,
            (Inf { negative: a }, Inf { negative: b }) if a != b => Nan,
            (Inf { .. }, _) => self,
            (_, Inf { .. }) => other,
            (Zero { negative: a }, Zero { negative: b }) => Zero { negative: a && b },
            (Zero { .. }, _) => other,
            (_, Zero { .. }) => self,
            (Finite { negative: na, m: ma, e: ea }, Finite { negative: nb, m: mb, e: eb }) => {
                // Far apart, the smaller is less than half a unit in the last
                // place of the larger, which is then the nearest result.
                if ea - eb > 130 {
                    return self;
                }
                if eb - ea > 130 {
                    return other;
                }
                let low = ea.min(eb);
                let a = Big::from_u64(ma).shl((ea - low) as u64);
                let b = Big::from_u64(mb).shl((eb - low) as u64);
                if na == nb {
                    return from_big(na, &a.add(&b), low);
                }
                match a.order(&b) {
                    Ordering::Equal => Zero { negative: false },
                    Ordering::Greater => from_big(na, &a.sub(&b), low),
                    Ordering::Less => from_big(nb, &b.sub(&a), low),
                }
            }
        }
    }

    /// The order of two values, as C compares them (`-0 == 0`).
    pub(crate) fn compare(self, other: Self) -> Option<Ordering> {
        let key = |v: Self| -> Option<(i8, i64, u64)> {
            match v {
                Nan => None,
                Zero { .. } => Some((0, 0, 0)),
                Inf { negative } => Some((if negative { -2 } else { 2 }, 0, 0)),
                Finite { negative, m, e } => Some((if negative { -1 } else { 1 }, e, m)),
            }
        };
        let (a, b) = (key(self)?, key(other)?);
        Some(match a.0.cmp(&b.0) {
            Ordering::Equal if a.0 == 1 => (a.1, a.2).cmp(&(b.1, b.2)),
            Ordering::Equal if a.0 == -1 => (b.1, b.2).cmp(&(a.1, a.2)),
            order => order,
        })
    }
}

/// `big × 2^exp`, rounded to nearest with ties to even. @param negative: its sign. @param big: the whole number. @param exp: the power of two.
fn from_big(negative: bool, big: &Big, exp: i64) -> LongDouble {
    rounded(negative, big, exp, false).value
}

/// What a text is read as.
struct Read {
    value: LongDouble,
    /// Whether it is too small for a number with all its bits, and lost some.
    is_short: bool,
}

/// `big × 2^exp`, rounded to nearest with ties to even; a very small number has fewer bits than others. @param negative: its sign. @param big: the whole number. @param exp: the power of two. @param sticky: whether less than one unit of `big` is to be added.
fn rounded(negative: bool, big: &Big, exp: i64, sticky: bool) -> Read {
    // @param value: the number, with all its bits.
    let exact = |value| Read { value, is_short: false };
    if big.is_zero() {
        return exact(Zero { negative });
    }
    let bits = big.bits();
    let top = exp + bits as i64 - 1;
    let mut low = exp.max(MIN_EXP).max(top - 63);
    let drop = low.abs_diff(exp);
    let mut m = big.shr(drop).low_u64();
    let is_exact = !sticky && !big.any_below(drop);
    if drop > 0 && big.bit(drop - 1) && (sticky || big.any_below(drop - 1) || m & 1 == 1) {
        m = m.wrapping_add(1);
        if m == 0 {
            m = 1 << 63;
            low += 1;
        }
    }
    let is_short = !is_exact && top < 1 - MAX_EXP;
    if m == 0 {
        return Read { value: Zero { negative }, is_short };
    }
    let shift = m.leading_zeros();
    let e = low - i64::from(shift);
    let value = if e + 63 > MAX_EXP { Inf { negative } } else { Finite { negative, m: m << shift, e } };
    Read { value, is_short }
}

/// C's `isspace` in the C locale.
pub(crate) fn c_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r')
}

/// A number as GNU's tools take it: none is one that is too large, nor one so small that bits of it are lost, unless it is read as 0. @param text: it, as for [`nearest`].
pub(crate) fn parse(text: &str) -> Option<LongDouble> {
    read(text).filter(|read| !read.is_short || read.value.is_zero()).map(|read| read.value)
}

/// The number nearest to what a text says. @param text: it, as for [`read`].
pub(crate) fn nearest(text: &str) -> Option<LongDouble> {
    read(text).map(|read| read.value)
}

/// Reads a text as glibc's `strtold` does: decimal, hexadecimal (`0x1.8p3`), `inf`, `infinity` or `nan`, with blanks before it. @param text: it. @returns nothing if something follows the number, or a finite one is too large.
fn read(text: &str) -> Option<Read> {
    // @param value: the number, with all its bits.
    let exact = |value| Some(Read { value, is_short: false });
    let t = text.trim_start_matches(c_space);
    let (negative, t) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let lower = t.to_ascii_lowercase();
    if lower == "inf" || lower == "infinity" {
        return exact(Inf { negative });
    }
    if lower == "nan"
        || lower
            .strip_prefix("nan(")
            .and_then(|r| r.strip_suffix(')'))
            .is_some_and(|r| r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    {
        return exact(Nan);
    }
    let value = match lower.strip_prefix("0x") {
        Some(h) => parse_hex(negative, h)?,
        None => parse_decimal(negative, &lower)?,
    };
    (!matches!(value.value, Inf { .. })).then_some(value)
}

/// Digits, an optional point and digits, then an optional exponent after
/// `marker`: the digits (without the point) and the exponent's value.
fn split_number(text: &str, is_digit: fn(u8) -> bool, marker: u8) -> Option<(String, usize, i64)> {
    let b = text.as_bytes();
    let whole = b.iter().take_while(|&&c| is_digit(c)).count();
    let point = b.get(whole) == Some(&b'.');
    let fraction_start = whole + usize::from(point);
    let fraction = if point { b[fraction_start..].iter().take_while(|&&c| is_digit(c)).count() } else { 0 };
    let at = fraction_start + fraction;
    if whole + fraction == 0 {
        return None;
    }
    let mut digits = String::with_capacity(whole + fraction);
    digits.push_str(&text[..whole]);
    digits.push_str(&text[fraction_start..at]);
    let exponent = if b.get(at) == Some(&marker) {
        let rest = &text[at + 1..];
        let (sign, body) = match rest.as_bytes().first() {
            Some(b'-') => (-1, &rest[1..]),
            Some(b'+') => (1, &rest[1..]),
            _ => (1, rest),
        };
        if body.is_empty() || !body.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        // Past a million, the number is zero or too large either way.
        sign * body.parse::<i64>().unwrap_or(i64::MAX).min(1_000_000)
    } else if at == b.len() {
        0
    } else {
        return None;
    };
    Some((digits, fraction, exponent))
}

/// Reads a decimal number. @param negative: its sign. @param text: the rest of it.
fn parse_decimal(negative: bool, text: &str) -> Option<Read> {
    // @param value: the number; @param is_short: whether it lost bits.
    let far = |value, is_short| Some(Read { value, is_short });
    let (digits, fraction, exponent) = split_number(text, |c| c.is_ascii_digit(), b'e')?;
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return far(Zero { negative }, false);
    }
    let mut d = Big::zero();
    for chunk in digits.as_bytes().chunks(9) {
        let n: u32 = std::str::from_utf8(chunk).ok()?.parse().ok()?;
        d.mul_small(10u32.pow(chunk.len() as u32));
        d.add_small(n);
    }
    let k = exponent - fraction as i64;
    let magnitude = digits.len() as i64 + k;
    if magnitude > 4940 {
        return far(Inf { negative }, false);
    }
    if magnitude < -4960 {
        return far(Zero { negative }, true);
    }
    if k >= 0 {
        d.mul_pow10(k as u64);
        return Some(rounded(negative, &d, 0, false));
    }
    let mut q = Big::from_u64(1);
    q.mul_pow10((-k) as u64);
    let shift = (66 + q.bits()).saturating_sub(d.bits());
    let (quotient, remainder) = d.shl(shift).divmod(&q);
    Some(rounded(negative, &quotient, -(shift as i64), !remainder.is_zero()))
}

/// Reads a hexadecimal number. @param negative: its sign. @param text: the rest of it.
fn parse_hex(negative: bool, text: &str) -> Option<Read> {
    let (digits, fraction, exponent) = split_number(text, |c| c.is_ascii_hexdigit(), b'p')?;
    let mut h = Big::zero();
    for c in digits.chars() {
        h.mul_small(16);
        h.add_small(c.to_digit(16)?);
    }
    Some(rounded(negative, &h, exponent - 4 * fraction as i64, false))
}

/// The digits of `round(m × 2^e × 10^t)`, ties to even.
fn scaled_digits(m: u64, e: i64, t: i64) -> String {
    // Most numbers fit 128 bits: no big arithmetic.
    if (0..=19).contains(&t) && (-127..=0).contains(&e) {
        let num = u128::from(m) * 10u128.pow(t as u32);
        let down = (-e) as u32;
        if down == 0 {
            return num.to_string();
        }
        let mut q = num >> down;
        let rest = num & ((1u128 << down) - 1);
        let half = 1u128 << (down - 1);
        if rest > half || (rest == half && q & 1 == 1) {
            q += 1;
        }
        return q.to_string();
    }
    scaled(m, e, t).to_decimal()
}

/// `round(m × 2^e × 10^t)`, ties to even.
fn scaled(m: u64, e: i64, t: i64) -> Big {
    let mut num = Big::from_u64(m);
    if t >= 0 {
        num.mul_pow10(t as u64);
    }
    if e >= 0 {
        num = num.shl(e as u64);
    }
    let down = if e < 0 { (-e) as u64 } else { 0 };
    if t >= 0 {
        // A power of two below: a shift.
        if down == 0 {
            return num;
        }
        let mut q = num.shr(down);
        if num.bit(down - 1) && (num.any_below(down - 1) || q.bit(0)) {
            q.add_small(1);
        }
        return q;
    }
    let mut den = Big::from_u64(1);
    den.mul_pow10((-t) as u64);
    let den = den.shl(down);
    let (mut q, r) = num.divmod(&den);
    match r.shl(1).order(&den) {
        Ordering::Greater => q.add_small(1),
        Ordering::Equal if q.bit(0) => q.add_small(1),
        _ => {}
    }
    q
}

/// The `p + 1` significant digits of a finite nonzero `|v|` rounded, and its
/// decimal exponent: `%.{p}e`'s parts.
fn exp_digits(m: u64, e: i64, p: usize) -> (String, i64) {
    let mut x = ((m as f64).log10() + e as f64 * std::f64::consts::LOG10_2).floor() as i64;
    loop {
        let digits = scaled_digits(m, e, p as i64 - x);
        match digits.len().cmp(&(p + 1)) {
            Ordering::Greater => x += 1,
            Ordering::Less => x -= 1,
            Ordering::Equal => return (digits, x),
        }
    }
}

/// `%.{p}f` of `|v|` (finite).
fn fixed(v: LongDouble, p: usize, alt: bool) -> String {
    let mut digits = match v {
        Finite { m, e, .. } => scaled_digits(m, e, p as i64),
        _ => "0".into(),
    };
    while digits.len() < p + 1 {
        digits.insert(0, '0');
    }
    let point = digits.len() - p;
    let mut out = digits[..point].to_string();
    if p > 0 || alt {
        out.push('.');
    }
    out.push_str(&digits[point..]);
    out
}

/// `%.{p}e` of `|v|` (finite).
fn exponent_form(v: LongDouble, p: usize, alt: bool) -> String {
    let (digits, x) = match v {
        Finite { m, e, .. } => exp_digits(m, e, p),
        _ => ("0".repeat(p + 1), 0),
    };
    let mut out = digits[..1].to_string();
    if p > 0 || alt {
        out.push('.');
    }
    out.push_str(&digits[1..]);
    out.push_str(&format!("e{}{:02}", if x < 0 { '-' } else { '+' }, x.abs()));
    out
}

/// `%.{p}g` of `|v|` (finite).
fn general(v: LongDouble, p: usize, alt: bool) -> String {
    let p = p.max(1);
    let x = match v {
        Finite { m, e, .. } => exp_digits(m, e, p - 1).1,
        _ => 0,
    };
    let body = if x < -4 || x >= p as i64 { exponent_form(v, p - 1, alt) } else { fixed(v, (p as i64 - 1 - x) as usize, alt) };
    if alt { body } else { trim_zeros(&body) }
}

/// glibc's `%La` for an x87 `long double`: the significand's top nibble (8 to f, or less in a very small number) before the point, the other 60 bits after it. @param c: how it is to be shown. @param v: it.
fn hex(c: &Spec, v: LongDouble) -> String {
    let (mut lead, mut frac, mut exp) = match v {
        Finite { m, e, .. } => {
            let (m, e) = if e < MIN_EXP { (m >> (MIN_EXP - e), MIN_EXP) } else { (m, e) };
            (m >> 60, m & ((1 << 60) - 1), e + 60)
        }
        _ => (0, 0, 0),
    };
    let mut digits: Vec<u8> = (0..15).rev().map(|k| ((frac >> (4 * k)) & 0xf) as u8).collect();
    match c.precision {
        Some(p) if p < 15 => {
            let rest = frac & ((1u64 << (4 * (15 - p))) - 1);
            let half = 1u64 << (4 * (15 - p) - 1);
            frac >>= 4 * (15 - p);
            let odd = if p == 0 { lead & 1 == 1 } else { frac & 1 == 1 };
            if rest > half || (rest == half && odd) {
                frac += 1;
                if p == 0 || frac >> (4 * p) != 0 {
                    frac &= (1u64 << (4 * p)) - 1;
                    lead += 1;
                    if lead == 16 {
                        lead = 1;
                        exp += 4;
                    }
                }
            }
            digits = (0..p).rev().map(|k| ((frac >> (4 * k)) & 0xf) as u8).collect();
        }
        Some(p) => digits.resize(p, 0),
        None => {
            while digits.last() == Some(&0) {
                digits.pop();
            }
        }
    }
    let hexdigit = |d: u8| char::from_digit(u32::from(d), 16).unwrap_or('0');
    let mut body = format!("0x{}", hexdigit(lead as u8));
    if !digits.is_empty() || c.alt {
        body.push('.');
    }
    body.extend(digits.into_iter().map(hexdigit));
    body.push_str(&format!("p{}{}", if exp < 0 { '-' } else { '+' }, exp.abs()));
    body
}

/// `v` through one C conversion (`e f g a` or a capital) with `c`'s flags,
/// width and precision, as glibc prints a `long double`.
pub(crate) fn format(c: &Spec, v: LongDouble, conv: char) -> String {
    let upper = conv.is_ascii_uppercase();
    match v {
        Nan => return c.float(f64::NAN, conv),
        Inf { negative } => return c.float(if negative { f64::NEG_INFINITY } else { f64::INFINITY }, conv),
        _ => {}
    }
    let alt = c.alt;
    let p = c.precision.unwrap_or(6);
    let body = match conv.to_ascii_lowercase() {
        'f' => fixed(v, p, alt),
        'e' => exponent_form(v, p, alt),
        'a' => hex(c, v),
        _ => general(v, p, alt),
    };
    let body = if upper { body.to_ascii_uppercase() } else { body };
    let sign = c.sign(v.is_sign_negative());
    let zeros_after = sign.len() + if conv.eq_ignore_ascii_case(&'a') { 2 } else { 0 };
    c.pad(format!("{sign}{body}"), true, zeros_after)
}

/// An unsigned whole number of any size: 32-bit limbs, least significant
/// first, with no zero limb at the top.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Big(Vec<u32>);

impl Big {
    fn zero() -> Self {
        Big(Vec::new())
    }

    fn from_u64(v: u64) -> Self {
        let mut b = Big(vec![v as u32, (v >> 32) as u32]);
        b.trim();
        b
    }

    fn from_u128(v: u128) -> Self {
        let mut b = Big((0..4).map(|k| (v >> (32 * k)) as u32).collect());
        b.trim();
        b
    }

    fn trim(&mut self) {
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
    }

    fn is_zero(&self) -> bool {
        self.0.is_empty()
    }

    fn bits(&self) -> u64 {
        match self.0.last() {
            None => 0,
            Some(&top) => (self.0.len() as u64 - 1) * 32 + u64::from(32 - top.leading_zeros()),
        }
    }

    fn low_u64(&self) -> u64 {
        u64::from(self.0.first().copied().unwrap_or(0)) | (u64::from(self.0.get(1).copied().unwrap_or(0)) << 32)
    }

    fn bit(&self, i: u64) -> bool {
        self.0.get((i / 32) as usize).is_some_and(|&l| (l >> (i % 32)) & 1 == 1)
    }

    /// Whether any bit below bit `i` is set.
    fn any_below(&self, i: u64) -> bool {
        let limb = (i / 32) as usize;
        let full = limb.min(self.0.len());
        self.0[..full].iter().any(|&l| l != 0)
            || self.0.get(limb).is_some_and(|&l| !i.is_multiple_of(32) && l & ((1u32 << (i % 32)) - 1) != 0)
    }

    fn mul_small(&mut self, k: u32) {
        let mut carry = 0u64;
        for l in &mut self.0 {
            let v = u64::from(*l) * u64::from(k) + carry;
            *l = v as u32;
            carry = v >> 32;
        }
        if carry > 0 {
            self.0.push(carry as u32);
        }
        self.trim();
    }

    fn add_small(&mut self, k: u32) {
        let mut carry = u64::from(k);
        for l in &mut self.0 {
            if carry == 0 {
                return;
            }
            let v = u64::from(*l) + carry;
            *l = v as u32;
            carry = v >> 32;
        }
        if carry > 0 {
            self.0.push(carry as u32);
        }
    }

    fn mul_pow10(&mut self, mut n: u64) {
        while n >= 9 {
            self.mul_small(1_000_000_000);
            n -= 9;
        }
        if n > 0 {
            self.mul_small(10u32.pow(n as u32));
        }
    }

    fn shl(&self, n: u64) -> Big {
        if self.is_zero() {
            return Big::zero();
        }
        let bits = (n % 32) as u32;
        let mut out = vec![0u32; (n / 32) as usize];
        if bits == 0 {
            out.extend_from_slice(&self.0);
        } else {
            let mut carry = 0u32;
            for &l in &self.0 {
                out.push((l << bits) | carry);
                carry = l >> (32 - bits);
            }
            if carry != 0 {
                out.push(carry);
            }
        }
        Big(out)
    }

    fn shr(&self, n: u64) -> Big {
        let limbs = (n / 32) as usize;
        if limbs >= self.0.len() {
            return Big::zero();
        }
        let bits = (n % 32) as u32;
        let src = &self.0[limbs..];
        let out = if bits == 0 {
            src.to_vec()
        } else {
            src.iter().enumerate().map(|(i, &l)| (l >> bits) | (src.get(i + 1).copied().unwrap_or(0) << (32 - bits))).collect()
        };
        let mut b = Big(out);
        b.trim();
        b
    }

    fn order(&self, other: &Big) -> Ordering {
        self.0.len().cmp(&other.0.len()).then_with(|| self.0.iter().rev().cmp(other.0.iter().rev()))
    }

    fn add(&self, other: &Big) -> Big {
        let (long, short) = if self.0.len() >= other.0.len() { (self, other) } else { (other, self) };
        let mut out = Vec::with_capacity(long.0.len() + 1);
        let mut carry = 0u64;
        for (i, &l) in long.0.iter().enumerate() {
            let v = u64::from(l) + u64::from(short.0.get(i).copied().unwrap_or(0)) + carry;
            out.push(v as u32);
            carry = v >> 32;
        }
        if carry > 0 {
            out.push(carry as u32);
        }
        Big(out)
    }

    /// `self - other`, for `self >= other`.
    fn sub(&self, other: &Big) -> Big {
        let mut out = Vec::with_capacity(self.0.len());
        let mut borrow = 0i64;
        for (i, &l) in self.0.iter().enumerate() {
            let mut v = i64::from(l) - i64::from(other.0.get(i).copied().unwrap_or(0)) - borrow;
            borrow = i64::from(v < 0);
            if v < 0 {
                v += 1 << 32;
            }
            out.push(v as u32);
        }
        let mut b = Big(out);
        b.trim();
        b
    }

    fn divmod_small(&self, d: u32) -> (Big, u32) {
        let mut q = vec![0u32; self.0.len()];
        let mut rem = 0u64;
        for (out, &l) in q.iter_mut().zip(&self.0).rev() {
            let cur = (rem << 32) | u64::from(l);
            *out = (cur / u64::from(d)) as u32;
            rem = cur % u64::from(d);
        }
        let mut q = Big(q);
        q.trim();
        (q, rem as u32)
    }

    /// Quotient and remainder, by the long division of Knuth's Algorithm D: a digit is guessed from the first ones, and the guess is at most one too large. @param d: what is divided by, not 0.
    fn divmod(&self, d: &Big) -> (Big, Big) {
        if let [small] = d.0[..] {
            let (q, r) = self.divmod_small(small);
            return (q, Big::from_u64(u64::from(r)));
        }
        if self.order(d) == Ordering::Less {
            return (Big::zero(), self.clone());
        }
        let n = d.0.len();
        let shift = u64::from(d.0[n - 1].leading_zeros());
        let below = d.shl(shift).0;
        let mut rest = self.shl(shift).0;
        rest.push(0);
        let (first, second) = (u64::from(below[n - 1]), u64::from(below[n - 2]));
        let mut q = vec![0; rest.len() - n];
        for at in (0..q.len()).rev() {
            let top = u64::from(rest[at + n]) << 32 | u64::from(rest[at + n - 1]);
            let (mut guess, mut left) = (top / first, top % first);
            while guess >> 32 != 0 || guess * second > (left << 32 | u64::from(rest[at + n - 2])) {
                guess -= 1;
                left += first;
                if left >> 32 != 0 {
                    break;
                }
            }
            let (mut carry, mut borrow) = (0, false);
            for (digit, by) in rest[at..=at + n].iter_mut().zip(below.iter().chain([&0])) {
                let product = guess * u64::from(*by) + carry;
                carry = product >> 32;
                let (less, one) = digit.overflowing_sub(product as u32);
                let (less, other) = less.overflowing_sub(u32::from(borrow));
                (*digit, borrow) = (less, one || other);
            }
            if borrow {
                guess -= 1;
                let mut carry = 0;
                for (digit, by) in rest[at..=at + n].iter_mut().zip(below.iter().chain([&0])) {
                    let sum = u64::from(*digit) + u64::from(*by) + carry;
                    *digit = sum as u32;
                    carry = sum >> 32;
                }
            }
            q[at] = guess as u32;
        }
        let (mut q, mut rest) = (Big(q), Big(rest));
        q.trim();
        rest.trim();
        (q, rest.shr(shift))
    }

    fn to_decimal(&self) -> String {
        if self.is_zero() {
            return "0".into();
        }
        let mut chunks = Vec::new();
        let mut n = self.clone();
        while !n.is_zero() {
            let (q, r) = n.divmod_small(1_000_000_000);
            chunks.push(r);
            n = q;
        }
        let mut out = chunks.pop().map(|c| c.to_string()).unwrap_or_default();
        for c in chunks.iter().rev() {
            out.push_str(&format!("{c:09}"));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(fmt: &str, text: &str) -> String {
        let (spec, conv) = match fmt {
            "%.20g" => (Spec { precision: Some(20), ..Default::default() }, 'g'),
            "%.18f" => (Spec { precision: Some(18), ..Default::default() }, 'f'),
            "%.25e" => (Spec { precision: Some(25), ..Default::default() }, 'e'),
            "%.30g" => (Spec { precision: Some(30), ..Default::default() }, 'g'),
            "%.0f" => (Spec { precision: Some(0), ..Default::default() }, 'f'),
            "%g" => (Spec::default(), 'g'),
            "%a" => (Spec::default(), 'a'),
            "%e" => (Spec::default(), 'e'),
            _ => unreachable!("{fmt}"),
        };
        format(&spec, parse(text).unwrap(), conv)
    }

    /// Values from glibc on x86-64 (GNU seq's goldens).
    #[test]
    fn prints_as_glibc_long_double() {
        for (fmt, text, want) in [
            ("%.20g", "0.1", "0.1"),
            ("%.18f", "1.1", "1.100000000000000000"),
            ("%.25e", "0.3", "3.0000000000000000001084202e-01"),
            ("%.30g", "1e-30", "1.00000000000000000003169012343e-30"),
            ("%.0f", "9007199254740993", "9007199254740993"),
            ("%.0f", "18446744073709551617", "18446744073709551616"),
            ("%a", "0.1", "0xc.ccccccccccccccdp-7"),
            ("%a", "1", "0x8p-3"),
            ("%a", "3", "0xcp-2"),
            ("%a", "0", "0x0p+0"),
            ("%g", "0.00001", "1e-05"),
            ("%g", "100000", "100000"),
            ("%g", "1000000", "1e+06"),
            ("%g", "-0", "-0"),
            ("%e", "0", "0.000000e+00"),
            ("%g", "0x10", "16"),
        ] {
            assert_eq!(f(fmt, text), want, "{fmt} {text}");
        }
        assert!(f("%.0f", "1e4000").starts_with("99999999999999999999"));
        let a = |precision, text| hex(&Spec { precision, ..Default::default() }, parse(text).unwrap());
        assert_eq!(a(Some(0), "1.5"), "0xcp-3");
        assert_eq!(a(Some(0), "1.75"), "0xep-3");
        assert_eq!(a(Some(2), "2"), "0x8.00p-2");
        assert_eq!(a(Some(1), "0x8.f8p0"), "0x9.0p+0");
        assert_eq!(a(Some(0), "0xf.8p0"), "0x1p+4");
        assert_eq!(a(None, "0x1p-16440"), "0x0.00000000000002p-16385");
    }

    /// What is divided is the quotient times the divisor and the rest, which is less than it; also where a digit is guessed one too large.
    #[test]
    fn a_quotient_and_its_rest_make_the_number() {
        let edges = [0, 1, 2, 0x7fff_ffff, 0x8000_0000, 0x8000_0001, u32::MAX - 1, u32::MAX];
        let mut seed = 1_u64;
        // @param count: how many numbers there are to choose from.
        let mut draw = |count: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % count
        };
        for _ in 0..20_000 {
            // @param most: how many digits it has at most.
            let mut number = |most: u64| {
                let mut big =
                    Big((0..=draw(most)).map(|_| if draw(4) == 0 { draw(1 << 31) as u32 } else { edges[draw(8) as usize] }).collect());
                big.trim();
                big
            };
            let (all, by) = (number(9), number(5));
            if by.is_zero() {
                continue;
            }
            let (q, rest) = all.divmod(&by);
            assert_eq!(rest.order(&by), Ordering::Less);
            let mut sum = rest;
            for (at, digit) in q.0.iter().enumerate() {
                let mut part = by.shl(32 * at as u64);
                part.mul_small(*digit);
                sum = sum.add(&part);
            }
            assert_eq!(sum, all, "{by:?}");
        }
    }

    #[test]
    fn sums_round_to_nearest_even() {
        let p = |t: &str| parse(t).unwrap();
        let third = p("0.1").plus(p("0.1").times(LongDouble::from_u64(2)));
        assert_eq!(f_value("%.20g", third), "0.30000000000000000001");
        let big = p("18446744073709551615").plus(LongDouble::from_u64(2));
        assert_eq!(f_value("%.0f", big), "18446744073709551616");
        assert_eq!(p("1").plus(p("-1")).compare(p("0")), Some(Ordering::Equal));
        assert_eq!(p("-2").compare(p("-1")), Some(Ordering::Less));
        assert_eq!(p("inf").compare(p("1e4000")), Some(Ordering::Greater));
        assert_eq!(p("200").to_u64(), Some(200));
        assert_eq!(p("2.5").to_u64(), None);
    }

    fn f_value(fmt: &str, v: LongDouble) -> String {
        let spec = Spec { precision: Some(if fmt == "%.20g" { 20 } else { 0 }), ..Default::default() };
        format(&spec, v, if fmt == "%.20g" { 'g' } else { 'f' })
    }

    #[test]
    fn reads_as_strtold() {
        for bad in ["", "x", "1e", "1e+", "0x", "0x1p", "1 ", ". ", "1e5000", "--1", "1.2.3"] {
            assert!(parse(bad).is_none(), "{bad:?}");
        }
        for small in ["4e-4940", "1e-4945"] {
            assert!(parse(small).is_none() && nearest(small).is_some_and(|value| !value.is_zero()), "{small:?}");
        }
        assert_eq!(
            nearest("4.0659285347559e-4937").unwrap().compare(nearest("4.0659285347559030349e-4937").unwrap()),
            Some(Ordering::Equal)
        );
        for good in ["0x1p-16445", "1e-4951", " 1", "+1", "1.", ".5", "1e-5000", "INF", "-Infinity", "nan", "0X1P-2", "0x.8"] {
            assert!(parse(good).is_some(), "{good:?}");
        }
        assert_eq!(parse("1e-5000").map(LongDouble::is_zero), Some(true));
        assert_eq!(parse("0x.8").and_then(|v| v.compare(parse("0.5").unwrap())), Some(Ordering::Equal));
    }
}
