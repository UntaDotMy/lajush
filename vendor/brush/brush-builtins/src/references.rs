//! References to the history, as `history -p` expands them: `!!`, `!cat:2`, `!-3:s/a/b/`,
//! `^old^new^`.

use brush_core::history::History;

/// What a reference is searched with, and changed by, if it says neither itself.
#[derive(Default)]
struct Earlier {
    /// The part of the last `!?PART?`.
    part: Option<String>,
    /// The word that `part` was found in.
    word: String,
    /// The texts of the last `:s/OLD/NEW/`.
    change: Option<(String, String)>,
}

/// Expands references to the entries of a history.
pub(crate) struct References<'a> {
    history: &'a History,
    /// What begins a reference: `!`, unless `histchars` says otherwise.
    mark: char,
    /// What begins a change to the last entry: `^`. `histchars` of one character leaves it out.
    quick: Option<char>,
    /// Whether `!(…)` is a pattern.
    has_patterns: bool,
    earlier: Earlier,
}

/// Which words of an entry are meant, and what follows in the text. Nothing stands for the entry as
/// it was typed.
type Chosen<'t> = (Option<String>, &'t str);

impl<'a> References<'a> {
    /// Prepares to expand references.
    ///
    /// # Arguments
    ///
    /// * `history` - The history.
    /// * `marks` - The value of `histchars`.
    /// * `has_patterns` - Whether `!(…)` is a pattern (`shopt -s extglob`).
    pub(crate) fn new(history: &'a History, marks: &str, has_patterns: bool) -> Self {
        let mut marks = if marks.is_empty() { "!^" } else { marks }.chars();
        Self {
            history,
            mark: marks.next().unwrap_or('!'),
            quick: marks.next(),
            has_patterns,
            earlier: Earlier::default(),
        }
    }

    /// Returns a text with what it refers to in place of the references, or nothing if one refers
    /// to nothing.
    ///
    /// # Arguments
    ///
    /// * `text` - The text.
    pub(crate) fn expand(&mut self, text: &str) -> Option<String> {
        if let Some(quick) = self.quick
            && let Some(change) = text.strip_prefix(quick)
        {
            let last = self.history.last()?.command_line.clone();
            let (changed, after) = self.substitute(&last, change, quick, Every::First)?;
            let (changed, after) = self.modify(changed, after)?;
            return Some(changed + after);
        }

        let mut result = String::new();
        let mut rest = text;
        let mut quote = None;
        while let Some(c) = rest.chars().next() {
            let after = rest.get(c.len_utf8()..)?;
            match (c, quote) {
                ('\'', None) if after.contains('\'') => {
                    let end = after.find('\'')? + 2;
                    result.push_str(rest.get(..end)?);
                    rest = rest.get(end..)?;
                    continue;
                }
                ('"', None) => quote = Some(c),
                ('"', Some(_)) => quote = None,
                ('\\', _) => {
                    let escaped = after.chars().next().map_or(0, char::len_utf8);
                    result.push_str(rest.get(..=escaped)?);
                    rest = after.get(escaped..)?;
                    continue;
                }
                _ if c == self.mark && self.refers(&result, after, quote.is_some()) => {
                    let (referred, after) = self.reference(after, &result)?;
                    result.push_str(&referred);
                    rest = after;
                    continue;
                }
                _ => {}
            }
            result.push(c);
            rest = after;
        }
        Some(result)
    }

    /// Returns whether the mark begins a reference.
    ///
    /// # Arguments
    ///
    /// * `before` - What stands before it.
    /// * `after` - What stands after it.
    /// * `is_quoted` - Whether it stands between double quotes.
    fn refers(&self, before: &str, after: &str, is_quoted: bool) -> bool {
        let Some(next) = after.chars().next() else {
            return false;
        };
        let is_plain = next.is_ascii_whitespace() || next == '=' || is_quoted && next == '"';
        let is_the_shells = next != self.mark
            && (before.ends_with('[') && after.contains(']')
                || before.ends_with("${") && after.contains('}')
                || self.has_patterns && next == '(' && after.contains(')'));
        !is_plain && !is_the_shells
    }

    /// Returns what a reference refers to, and what follows it.
    ///
    /// # Arguments
    ///
    /// * `text` - What follows the mark.
    /// * `line` - The line so far, which `!#` stands for.
    fn reference<'t>(&mut self, text: &'t str, line: &str) -> Option<(String, &'t str)> {
        let (entry, after) = self.entry(text, line)?;
        let (chosen, after) = self.chosen(&entry, after)?;
        self.modify(chosen.unwrap_or(entry), after)
    }

    /// Returns the entry that a reference is to, and what follows its name.
    ///
    /// # Arguments
    ///
    /// * `text` - What follows the mark.
    /// * `line` - The line so far.
    fn entry<'t>(&mut self, text: &'t str, line: &str) -> Option<(String, &'t str)> {
        let last = || Some(self.history.last()?.command_line.clone());
        if let Some(after) = text.strip_prefix(self.mark) {
            return Some((last()?, after));
        }
        if let Some(after) = text.strip_prefix('#') {
            return Some((line.to_owned(), after));
        }
        if text.starts_with(['^', '$', '*', '%', ':']) {
            return Some((last()?, text));
        }

        let digits = text.strip_prefix('-').unwrap_or(text);
        let after = digits.trim_start_matches(|c: char| c.is_ascii_digit());
        if after.len() < digits.len() {
            let number = digits.get(..digits.len() - after.len())?;
            let number = number.parse::<usize>().ok()?;
            let index = if digits.len() < text.len() {
                self.history.count().checked_sub(number)
            } else {
                number.checked_sub(1)
            };
            return Some((self.history.get(index?)?.command_line.clone(), after));
        }

        if let Some(inside) = text.strip_prefix('?') {
            let (part, after) = inside.split_once('?').unwrap_or((inside, ""));
            if !part.is_empty() {
                self.earlier.part = Some(part.to_owned());
            }
            let part = self.earlier.part.clone()?;
            let entry = self.last_that(|entry| entry.contains(&part))?;
            let word = words(&entry).into_iter().find(|word| word.contains(&part));
            word.unwrap_or_default().clone_into(&mut self.earlier.word);
            return Some((entry, after));
        }

        let ends = |c: char| c.is_whitespace() || ":^$*%;&|()<>\"'".contains(c);
        let end = text.find(ends).unwrap_or(text.len());
        let start = text.get(..end).filter(|start| !start.is_empty())?;
        let entry = self.last_that(|entry| entry.starts_with(start))?;
        Some((entry, text.get(end..)?))
    }

    /// Returns the newest entry that the condition holds for.
    ///
    /// # Arguments
    ///
    /// * `holds` - The condition.
    fn last_that(&self, holds: impl Fn(&str) -> bool) -> Option<String> {
        (0..self.history.count())
            .rev()
            .filter_map(|index| self.history.get(index))
            .find(|item| holds(&item.command_line))
            .map(|item| item.command_line.clone())
    }

    /// Returns the words of an entry that a reference asks for (`:0`, `^`, `:2-$`, `:1*`).
    ///
    /// # Arguments
    ///
    /// * `entry` - The entry.
    /// * `text` - What follows the entry's name.
    fn chosen<'t>(&self, entry: &str, text: &'t str) -> Option<Chosen<'t>> {
        let designator = text.strip_prefix(':').unwrap_or(text);
        let begins = if designator.len() < text.len() {
            designator.starts_with(|c: char| c.is_ascii_digit() || "^$*%-".contains(c))
        } else {
            designator.starts_with(['^', '$', '*', '%', '-'])
        };
        if !begins {
            return Some((None, text));
        }

        let words = words(entry);
        let last = words.len().checked_sub(1)?;
        let joined = |first: usize, end: usize| Some(words.get(first..end)?.join(" "));
        if let Some(after) = designator.strip_prefix('%') {
            return Some((Some(self.earlier.word.clone()), after));
        }
        if let Some(after) = designator.strip_prefix('*') {
            return Some((Some(joined(1, last + 1).unwrap_or_default()), after));
        }
        if let Some(after) = designator.strip_prefix('$') {
            return Some((Some(joined(last, last + 1)?), after));
        }

        let (first, after) = if designator.starts_with('-') {
            (0, designator)
        } else {
            index(designator, last)?
        };
        if let Some(after) = after.strip_prefix('*') {
            return Some((
                Some(joined(first, last + 1).filter(|_| first <= last)?),
                after,
            ));
        }
        let Some(after) = after.strip_prefix('-') else {
            return Some((Some(joined(first, first + 1)?), after));
        };
        let (end, after) = match index(after, last) {
            Some((end, _)) if end < first => return None,
            Some((end, after)) => (end + 1, after),
            None => (last, after),
        };
        let words = joined(first, end).filter(|_| first <= last)?;
        Some((Some(words), after))
    }

    /// Changes a text as the modifiers that follow it say (`:h`, `:s/a/b/`). Returns it, and what
    /// follows the modifiers.
    ///
    /// # Arguments
    ///
    /// * `text` - The text.
    /// * `modifiers` - The modifiers.
    fn modify<'t>(&mut self, mut text: String, modifiers: &'t str) -> Option<(String, &'t str)> {
        let mut rest = modifiers;
        while let Some(modifier) = rest.strip_prefix(':') {
            let (every, modifier) = match modifier.chars().next()? {
                'g' | 'a' => (Every::Place, modifier.get(1..)?),
                'G' => (Every::Word, modifier.get(1..)?),
                _ => (Every::First, modifier),
            };
            let kind = modifier.chars().next()?;
            rest = modifier.get(kind.len_utf8()..)?;
            text = match (kind, every) {
                ('s', _) => {
                    let Some(delimiter) = rest.chars().next() else {
                        break;
                    };
                    let change = rest.get(delimiter.len_utf8()..)?;
                    let (changed, after) = self.substitute(&text, change, delimiter, every)?;
                    rest = after;
                    changed
                }
                ('&', _) => {
                    let (old, new) = self.earlier.change.clone()?;
                    replaced(&text, &old, &new, every)?
                }
                (_, Every::Place | Every::Word) => return None,
                ('h', _) => cut(&text, text.rfind('/')).0.to_owned(),
                ('t', _) => cut(&text, text.rfind('/').map(|at| at + 1)).1.to_owned(),
                ('r', _) => cut(&text, text.rfind('.')).0.to_owned(),
                ('e', _) => cut(&text, text.rfind('.')).1.to_owned(),
                ('p', _) => text,
                ('q', _) => quoted(&text),
                ('x', _) => each_word(&text, |word| Some(quoted(word))).unwrap_or(text),
                _ => return None,
            };
        }
        Some((text, rest))
    }

    /// Returns a text with a part replaced, and what follows the change.
    ///
    /// # Arguments
    ///
    /// * `text` - The text.
    /// * `change` - The change: the old part and the new one, each with a delimiter behind it.
    /// * `delimiter` - The delimiter.
    /// * `every` - How often to replace it.
    fn substitute<'t>(
        &mut self,
        text: &str,
        change: &'t str,
        delimiter: char,
        every: Every,
    ) -> Option<(String, &'t str)> {
        let (mut old, after) = until(change, delimiter);
        let (new, after) = until(after, delimiter);
        if old.is_empty() {
            let earlier = self.earlier.change.as_ref().map(|(old, _)| old);
            old.clone_from(earlier.or(self.earlier.part.as_ref())?);
        }

        let mut made = String::new();
        let mut chars = new.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' if chars.next_if_eq(&'&').is_some() => made.push('&'),
                '&' => made.push_str(&old),
                _ => made.push(c),
            }
        }
        let changed = replaced(text, &old, &made, every);
        self.earlier.change = Some((old, made));
        Some((changed?, after))
    }
}

/// How often a change is made.
#[derive(Clone, Copy)]
enum Every {
    /// Where the old part stands first.
    First,
    /// Wherever it stands.
    Place,
    /// Where it stands first in each word.
    Word,
}

/// Returns a text with a part replaced, or nothing if it isn't there.
///
/// # Arguments
///
/// * `text` - The text.
/// * `old` - The part.
/// * `new` - What to put in its place.
/// * `every` - How often.
fn replaced(text: &str, old: &str, new: &str, every: Every) -> Option<String> {
    if old.is_empty() || !text.contains(old) {
        return None;
    }
    match every {
        Every::First => Some(text.replacen(old, new, 1)),
        Every::Place => Some(text.replace(old, new)),
        Every::Word => each_word(text, |word| Some(word.replacen(old, new, 1))),
    }
}

/// Returns a text with each run of characters between blanks changed.
///
/// # Arguments
///
/// * `text` - The text.
/// * `change` - Returns what to put in place of one.
fn each_word(text: &str, change: impl Fn(&str) -> Option<String>) -> Option<String> {
    let mut result = String::new();
    for part in text.split_inclusive([' ', '\t', '\n']) {
        let word = part.trim_end_matches([' ', '\t', '\n']);
        if !word.is_empty() {
            result.push_str(&change(word)?);
        }
        result.push_str(part.get(word.len()..)?);
    }
    Some(result)
}

/// Returns a text between single quotes.
///
/// # Arguments
///
/// * `text` - The text.
fn quoted(text: &str) -> String {
    ["'", &text.replace('\'', "'\\''"), "'"].concat()
}

/// Returns the parts of a text before and after a place; both are the whole text if there's no
/// such place.
///
/// # Arguments
///
/// * `text` - The text.
/// * `at` - The place.
fn cut(text: &str, at: Option<usize>) -> (&str, &str) {
    at.and_then(|at| text.split_at_checked(at))
        .unwrap_or((text, text))
}

/// Returns a text up to a delimiter, which a backslash escapes, and what follows the delimiter.
///
/// # Arguments
///
/// * `text` - The text.
/// * `delimiter` - The delimiter.
fn until(text: &str, delimiter: char) -> (String, &str) {
    let mut result = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == delimiter {
            break;
        }
        if c == '\\' && chars.as_str().starts_with(delimiter) {
            result.extend(chars.next());
        } else {
            result.push(c);
        }
    }
    (result, chars.as_str())
}

/// Returns the word that a text begins with the number of, and what follows the number.
///
/// # Arguments
///
/// * `text` - The text.
/// * `last` - The last word, `$`.
fn index(text: &str, last: usize) -> Option<(usize, &str)> {
    if let Some(after) = text.strip_prefix('^') {
        return Some((1, after));
    }
    if let Some(after) = text.strip_prefix('$') {
        return Some((last, after));
    }
    let after = text.trim_start_matches(|c: char| c.is_ascii_digit());
    let number = text.get(..text.len() - after.len())?;
    Some((number.parse().ok()?, after))
}

/// Returns the words of a line as the history counts them: an operator is one of its own, and a
/// redirection has its descriptors with it.
///
/// # Arguments
///
/// * `line` - The line.
fn words(line: &str) -> Vec<&str> {
    let mut words = vec![];
    let mut rest = line.trim_start_matches([' ', '\t', '\n']);
    while !rest.is_empty() {
        let end = operator(rest).unwrap_or_else(|| word(rest));
        let (first, after) = rest.split_at_checked(end).unwrap_or((rest, ""));
        words.push(first);
        rest = after.trim_start_matches([' ', '\t', '\n']);
    }
    words
}

/// Returns the length of the operator that a text begins with, if it does.
///
/// # Arguments
///
/// * `text` - The text.
fn operator(text: &str) -> Option<usize> {
    let after = text.trim_start_matches(|c: char| c.is_ascii_digit());
    let from = text.len() - after.len();
    let mut chars = after.chars();
    let (first, second, third) = (chars.next()?, chars.next(), chars.next());
    let is_redirection = matches!(first, '<' | '>');
    if from > 0 && !is_redirection || is_redirection && from == 0 && second == Some('(') {
        return None;
    }
    let length = match (first, second) {
        ('(' | ')', _) => 1,
        ('<', Some('<')) if matches!(third, Some('<' | '-')) => 3,
        ('<' | '>', Some('&')) => {
            let to = after.get(2..)?;
            let number = to.trim_start_matches(|c: char| c.is_ascii_digit());
            let closes = usize::from(number.starts_with('-'));
            2 + to.len() - number.len() + closes
        }
        ('<' | '>' | ';' | '&' | '|', Some(second)) if second == first => 2,
        ('&', Some('>')) | ('>', Some('|')) => 2,
        ('<' | '>' | ';' | '&' | '|', _) => 1,
        _ => return None,
    };
    Some(from + length)
}

/// Returns the length of the word that a text begins with.
///
/// # Arguments
///
/// * `text` - The text.
fn word(text: &str) -> usize {
    let mut chars = text.char_indices().peekable();
    let mut closing = None;
    while let Some((at, c)) = chars.next() {
        let opens = matches!(chars.peek(), Some((_, '(')));
        if c == '\\' {
            chars.next();
        } else if closing.is_some() {
            closing = closing.filter(|closing| *closing != c);
        } else if opens && "$<>!@?+*".contains(c) {
            closing = Some(')');
            chars.next();
        } else if "'\"`".contains(c) {
            closing = Some(c);
        } else if " \t\n()<>;&|".contains(c) {
            return at;
        }
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn history(lines: &[&str]) -> History {
        History::import(lines.join("\n").as_bytes()).unwrap_or_default()
    }

    #[test]
    fn references_become_what_they_name() {
        let history = history(&["one a", "two b", "three c /d/e.f.g"]);
        let cases = [
            ("x!1y", Some("xone ay")),
            ("!-2", Some("two b")),
            ("!tw; !on", Some("two b; one a")),
            ("!?ee?:0!", Some("three!")),
            ("!?ee?:%", Some("three")),
            ("a! b a!=b !", Some("a! b a!=b !")),
            ("'!!' \\!! \"!\"", Some("'!!' \\!! \"!\"")),
            ("[!a] ${!a}", Some("[!a] ${!a}")),
            ("^c^d^ e", Some("three d /d/e.f.g e")),
            ("^q^d", None),
            ("!9", None),
            ("!q", None),
            ("!!:", None),
            ("!!:7", None),
            ("!!:1 !!^ !$ !-3*", Some("c c /d/e.f.g a")),
            ("!!:0- !!:1-2 !!:2*", Some("three c c /d/e.f.g /d/e.f.g")),
            ("!$:h !$:t !$:r !$:e", Some("/d e.f.g /d/e.f .g")),
            ("!!:q", Some("'three c /d/e.f.g'")),
            ("!!:1*:x", Some("'c' '/d/e.f.g'")),
            ("!!:s/e/[&]/", Some("thr[e]e c /d/e.f.g")),
            ("!!:gs/e/\\&/", Some("thr&& c /d/&.f.g")),
            ("!!:Gs,/,\\,, !1:&", None),
            ("!!:2:gs,/,-, !!:&", Some("-d-e.f.g three c -d/e.f.g")),
            ("a b !#:1", Some("a b b")),
        ];
        for (text, expected) in cases {
            let mut references = References::new(&history, "", false);
            assert_eq!(references.expand(text).as_deref(), expected, "{text}");
        }
        let mut references = References::new(&history, "@%", true);
        assert_eq!(references.expand("@1 !!").as_deref(), Some("one a !!"));
        assert_eq!(references.expand("%a%b").as_deref(), None);
    }

    #[test]
    fn a_line_is_taken_apart_as_the_history_does() {
        let cases = [
            ("a 2>&1 b >&2 3<&- c>&d", "a|2>&1|b|>&2|3<&-|c|>&|d"),
            ("a>>b c<<<d;;e&&f", "a|>>|b|c|<<<|d|;;|e|&&|f"),
            ("a 'b c' \"d \\\" e\" f\\ g", "a|'b c'|\"d \\\" e\"|f\\ g"),
            ("a $(b c)d <(e f) !(g h)", "a|$(b c)d|<(e f)|!(g h)"),
            ("a=(1 2) 12a 'b", "a=|(|1|2|)|12a|'b"),
        ];
        for (line, expected) in cases {
            assert_eq!(words(line).join("|"), expected, "{line}");
        }
    }
}
