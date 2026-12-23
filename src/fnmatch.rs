//! Shell wildcard patterns matched as `fnmatch` matches them without
//! flags (`*`, `?` and `[` also match `/` and a leading `.`), or with
//! `FNM_CASEFOLD`: `find -name` and `grep --include` use them.

use crate::gnu_regex::characters;
use crate::utf8::Chars;

/// A pattern that many names are compared with: one with a `*` at an end and none but plain characters otherwise, as most are, is only looked for.
pub(crate) struct Wild {
    pattern: Vec<char>,
    fold: bool,
    /// Whether a `*` stands before the text, the text, and whether one stands after it.
    plain: Option<(bool, String, bool)>,
    chars: Chars,
}

impl Wild {
    /// @param pattern: it as written. @param fold: whether it takes no notice of case. @param chars: what a character is.
    pub(crate) fn new(pattern: &str, fold: bool, chars: Chars) -> Self {
        let (is_open, rest) = pattern.strip_prefix('*').map_or((false, pattern), |rest| (true, rest));
        let (goes_on, text) = rest.strip_suffix('*').map_or((false, rest), |text| (true, text));
        let is_plain = !fold && !text.contains(['*', '?', '[', '\\']);
        Wild { pattern: characters(pattern, chars), fold, chars, plain: is_plain.then(|| (is_open, text.to_owned(), goes_on)) }
    }

    /// Whether it matches the whole of a name. @param name: the name.
    pub(crate) fn fits(&self, name: &str) -> bool {
        match &self.plain {
            Some((false, text, false)) => name == text,
            Some((true, text, false)) => name.ends_with(text),
            Some((false, text, true)) => name.starts_with(text),
            Some((true, text, true)) => name.contains(text),
            None => fnmatch(&self.pattern, &characters(name, self.chars), self.fold),
        }
    }
}

/// `fnmatch` without flags (`*`, `?` and `[` match `/` and a leading `.`),
/// or with `FNM_CASEFOLD` when `fold`.
pub(crate) fn fnmatch(pattern: &[char], name: &[char], fold: bool) -> bool {
    let same = |a: char, b: char| a == b || (fold && a.to_lowercase().eq(b.to_lowercase()));
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    loop {
        if p < pattern.len() {
            match pattern[p] {
                '*' => {
                    star = Some((p, n));
                    p += 1;
                    continue;
                }
                '?' if n < name.len() => {
                    p += 1;
                    n += 1;
                    continue;
                }
                '[' if n < name.len() => match bracket(&pattern[p + 1..], name[n], fold) {
                    Some((true, used)) => {
                        p += 1 + used;
                        n += 1;
                        continue;
                    }
                    Some((false, _)) => {}
                    None if name[n] == '[' => {
                        p += 1;
                        n += 1;
                        continue;
                    }
                    None => {}
                },
                '\\' if p + 1 < pattern.len() => {
                    if n < name.len() && same(pattern[p + 1], name[n]) {
                        p += 2;
                        n += 1;
                        continue;
                    }
                }
                c if n < name.len() && c != '?' && c != '[' && same(c, name[n]) => {
                    p += 1;
                    n += 1;
                    continue;
                }
                _ => {}
            }
        } else if n == name.len() {
            return true;
        }
        match star {
            Some((sp, sn)) if sn < name.len() => {
                star = Some((sp, sn + 1));
                p = sp + 1;
                n = sn + 1;
            }
            _ => return false,
        }
    }
}

/// A bracket expression after its `[`, against `c`: whether it matches and
/// how much of the pattern it took; `None` if it never closes.
fn bracket(p: &[char], c: char, fold: bool) -> Option<(bool, usize)> {
    let mut i = 0;
    let negate = matches!(p.first(), Some('!' | '^'));
    if negate {
        i += 1;
    }
    let lower: Vec<char> = c.to_lowercase().collect();
    let upper: Vec<char> = c.to_uppercase().collect();
    let candidates: Vec<char> = if fold { [vec![c], lower, upper].concat() } else { vec![c] };
    let mut matched = false;
    let mut first = true;
    loop {
        let &ch = p.get(i)?;
        if ch == ']' && !first {
            return Some((matched != negate, i + 1));
        }
        first = false;
        if ch == '['
            && p.get(i + 1) == Some(&':')
            && let Some(end) = (i + 2..p.len().saturating_sub(1)).find(|&j| p[j] == ':' && p[j + 1] == ']')
        {
            let class: String = p[i + 2..end].iter().collect();
            if candidates.iter().any(|&x| in_class(&class, x)) {
                matched = true;
            }
            i = end + 2;
            continue;
        }
        let lo = if ch == '\\' {
            i += 1;
            *p.get(i)?
        } else {
            ch
        };
        i += 1;
        if p.get(i) == Some(&'-') && p.get(i + 1).is_some_and(|&e| e != ']') {
            let mut hi = p[i + 1];
            i += 2;
            if hi == '\\' {
                hi = *p.get(i)?;
                i += 1;
            }
            if candidates.iter().any(|&x| lo <= x && x <= hi) {
                matched = true;
            }
        } else if candidates.contains(&lo) {
            matched = true;
        }
    }
}

fn in_class(class: &str, c: char) -> bool {
    match class {
        "alpha" => c.is_alphabetic(),
        "digit" => c.is_ascii_digit(),
        "alnum" => c.is_alphanumeric(),
        "upper" => c.is_uppercase(),
        "lower" => c.is_lowercase(),
        "space" => c.is_whitespace(),
        "blank" => c == ' ' || c == '\t',
        "punct" => c.is_ascii_punctuation(),
        "print" => !c.is_control(),
        "graph" => !c.is_control() && !c.is_whitespace(),
        "cntrl" => c.is_control(),
        "xdigit" => c.is_ascii_hexdigit(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn fnmatch_matches_slashes_and_dots_without_flags() {
        assert!(fnmatch(&chars("*.txt"), &chars(".hidden.txt"), false));
        assert!(fnmatch(&chars("t/a/*"), &chars("t/a/b/deep.txt"), false));
        assert!(fnmatch(&chars("[ot]*"), &chars("one.txt"), false));
        assert!(!fnmatch(&chars("*\\*"), &chars("one.txt"), false));
        assert!(fnmatch(&chars("*\\*"), &chars("a*"), false));
        assert!(fnmatch(&chars("*.TXT"), &chars("two.txt"), true));
        assert!(!fnmatch(&chars("*.TXT"), &chars("two.txt"), false));
        assert!(fnmatch(&chars("[[:digit:]]?"), &chars("1x"), false));
        assert!(fnmatch(&chars("[!a]"), &chars("b"), false));
        assert!(fnmatch(&chars("a["), &chars("a["), false));
    }
}
