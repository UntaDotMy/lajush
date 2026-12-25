//! What a backslash means in awk's strings and regular expressions, and what awk warns about there.

use std::collections::BTreeSet;

use brush_core::rawbytes;

/// The classes of characters that may be named in a bracket expression.
const CLASSES: [&str; 12] = ["alpha", "digit", "alnum", "upper", "lower", "space", "blank", "punct", "print", "graph", "xdigit", "cntrl"];

/// What awk has warned about, as it says most of it only once.
#[derive(Clone, Debug, Default)]
pub(super) struct Told {
    /// The escapes of strings that mean nothing.
    in_strings: BTreeSet<char>,
    /// The same of regular expressions.
    in_patterns: BTreeSet<char>,
    /// The classes named outside of a bracket expression.
    classes: BTreeSet<&'static str>,
    /// What is still to be said, and where in the program it is about.
    pub(super) news: Vec<(usize, String)>,
    /// Where the program is read.
    pub(super) at: usize,
}

impl Told {
    /// Notes something to warn about. @param message: what.
    fn say(&mut self, message: String) {
        self.news.push((self.at, message));
    }

    /// Sees an escape in a string that means nothing. @param c: the character behind the backslash.
    pub(super) fn see_plain(&mut self, c: char) {
        if matches!(c, 'u' | 'x') {
            self.say(format!("no hex digits in `\\{c}' escape sequence"));
        } else if self.in_strings.insert(c) {
            self.say(format!("escape sequence `\\{c}' treated as plain `{c}'"));
        }
    }

    /// Sees a number that no character has. @returns what stands for it.
    pub(super) fn see_no_character(&mut self) -> char {
        self.say("invalid `\\u' escape sequence".to_owned());
        '?'
    }

    /// Sees an escape in a regular expression that stands for no other character. @param c: the character behind the backslash.
    fn see_escape(&mut self, c: char) {
        if "$'()*+-./<>?BSW[\\]^`swy{|}".contains(c) {
            return;
        }
        if matches!(c, 'u' | 'x') {
            self.see_plain(c);
        } else if self.in_patterns.insert(c) {
            let what = if matches!(c, '8' | '9') { format!("treated as plain `{c}'") } else { "is not a known regexp operator".to_owned() };
            self.say(format!("regexp escape sequence `\\{c}' {what}"));
        }
    }

    /// Looks for a class that is named outside of a bracket expression: `[:alpha:]` is any of those characters. @param chars: the regular expression.
    fn see_classes(&mut self, chars: &[char]) {
        let mut at = 0;
        while let Some(start) = chars[at..].iter().position(|&c| c == '[').map(|found| at + found) {
            let mut open = 1;
            let mut end = start + 1;
            while open > 0 {
                match chars.get(end) {
                    None => return,
                    Some('[') => open += 1,
                    Some(']') if end != start + 2 || chars[end - 1] != '^' => open -= 1,
                    Some(_) => {}
                }
                end += 1;
            }
            at = end;
            let inside: String = chars[start + 1..end - 1].iter().collect();
            let named = inside.strip_prefix(':').and_then(|name| name.strip_suffix(':'));
            if let Some(name) = CLASSES.into_iter().find(|&name| Some(name) == named)
                && self.classes.insert(name)
            {
                self.say(format!("regexp component `[:{name}:]' should probably be `[[:{name}:]]'"));
            }
        }
    }
}

/// The number of the character that `\u` and the digits behind it stand for, and how many those are. @param chars: what is behind the `u`.
pub(super) fn code_point(chars: &[char]) -> Option<(u32, usize)> {
    let digits = chars.iter().take(8).map_while(|c| c.to_digit(16));
    let (count, value) = digits.fold((0, 0_u32), |(count, value), digit| (count + 1, value << 4 | digit));
    (count > 0).then_some((value, count))
}

/// The character an escape of a regular expression stands for and what follows it; nothing for one that is not such an escape.
/// @param chars: the expression. @param at: where the character after the backslash is. @param told: what has been warned about.
fn escaped(chars: &[char], at: usize, told: &mut Told) -> Option<(char, usize)> {
    let first = *chars.get(at)?;
    // @param from: where the digits start. @param most: how many there may be. @param base: of the number.
    let number = |from: usize, most: usize, base: u32| {
        let digits = chars[from..].iter().take(most).map_while(|c| c.to_digit(base));
        let (count, value) = digits.fold((0, 0), |(count, value), digit| (count + 1, value * base + digit));
        let byte = u8::try_from(value & 0xff).unwrap_or_default();
        (count > 0).then(|| (rawbytes::char_for(byte), from + count))
    };
    let c = match first {
        'n' => '\n',
        't' => '\t',
        'r' => '\r',
        'f' => '\x0c',
        'v' => '\x0b',
        'a' => '\x07',
        'b' => '\x08',
        '0'..='7' => return number(at, 3, 8),
        'x' => return number(at + 1, 2, 16),
        'u' => {
            let (value, count) = code_point(&chars[at + 1..])?;
            return Some((char::from_u32(value).unwrap_or_else(|| told.see_no_character()), at + 1 + count));
        }
        _ => return None,
    };
    Some((c, at + 1))
}

/// An awk regular expression as GNU's extended syntax writes it, for [`gnu_regex::parse_awk`]: awk's escapes are the characters they stand for, special ones included (`\x2e` is any character, as `.` is), `\y` is `\b`, and a bracket expression, where awk reads a backslash as an escape and the syntax does not, holds none.
/// @param src: the expression. @param told: what has been warned about, which gets what is to be said of this one.
pub(super) fn gnu_text(src: &str, told: &mut Told) -> String {
    if !src.contains(['\\', '[']) {
        return src.to_owned();
    }
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut has_bytes = false;
    while i < chars.len() {
        match chars[i] {
            '\\' if i + 1 < chars.len() => {
                if let Some((c, next)) = escaped(&chars, i + 1, told) {
                    has_bytes |= !c.is_ascii();
                    out.push(c);
                    i = next;
                    continue;
                }
                told.see_escape(chars[i + 1]);
                match chars[i + 1] {
                    e @ ('8' | '9' | 'x' | 'u') => out.push(e),
                    'y' => out.push_str("\\b"),
                    e @ ('/' | '"') => out.push(e),
                    e => out.extend(['\\', e]),
                }
                i += 2;
            }
            '[' => {
                let start = out.len();
                out.push('[');
                i += 1;
                for first in ['^', ']'] {
                    if chars.get(i) == Some(&first) {
                        out.push(first);
                        i += 1;
                    }
                }
                i = copy_bracket(&chars, i, &mut out, told);
                has_bytes |= !out[start..].is_ascii();
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    told.see_classes(&chars);
    if has_bytes { rawbytes::decode(&rawbytes::encode(&out)) } else { out }
}

/// Copies the inside of a bracket expression, with a character behind a backslash written so that it is only itself; returns what comes after the closing `]`.
/// @param chars: the expression. @param at: where the inside starts. @param out: gets it. @param told: what has been warned about.
fn copy_bracket(chars: &[char], at: usize, out: &mut String, told: &mut Told) -> usize {
    let mut i = at;
    while i < chars.len() && chars[i] != ']' {
        if chars[i] == '[' && matches!(chars.get(i + 1), Some(':' | '.' | '=')) {
            let kind = chars[i + 1];
            let end = (i + 2..chars.len() - 1).find(|&j| chars[j] == kind && chars[j + 1] == ']').map_or(chars.len(), |j| j + 2);
            out.extend(&chars[i..end]);
            i = end;
            continue;
        }
        if chars[i] != '\\' || i + 1 == chars.len() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if let Some((c, next)) = escaped(chars, i + 1, told) {
            out.push(c);
            i = next;
            continue;
        }
        i += 2;
        told.see_escape(chars[i - 1]);
        match chars[i - 1] {
            c @ (']' | '[' | '-' | '^') => out.extend(['[', '.', c, '.', ']']),
            'y' => out.push('b'),
            c => out.push(c),
        }
    }
    if i < chars.len() {
        out.push(']');
    }
    i + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_means_nothing_is_said_once() {
        let mut told = Told::default();
        for pattern in ["\\q[\\d]", "a\\q", "[:alpha:]", "[[:alpha:]][:digit:]", "[:alpha:]\\u", "\\u", "[]a[:alpha:]]", "\\."] {
            gnu_text(pattern, &mut told);
        }
        let news: Vec<String> = told.news.into_iter().map(|(_, message)| message).collect();
        assert_eq!(
            news,
            [
                "regexp escape sequence `\\q' is not a known regexp operator",
                "regexp escape sequence `\\d' is not a known regexp operator",
                "regexp component `[:alpha:]' should probably be `[[:alpha:]]'",
                "regexp component `[:digit:]' should probably be `[[:digit:]]'",
                "no hex digits in `\\u' escape sequence",
                "no hex digits in `\\u' escape sequence",
            ]
        );
    }

    #[test]
    fn code_points_have_up_to_eight_digits() {
        // @param text: what follows the `u`.
        let read = |text: &str| code_point(&text.chars().collect::<Vec<_>>());
        assert_eq!(read("41"), Some((0x41, 2)));
        assert_eq!(read("1F600x"), Some((0x1f600, 5)));
        assert_eq!(read("000000e91"), Some((0xe9, 8)));
        assert_eq!(read("g"), None);
    }
}
