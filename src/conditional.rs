//! The regular expressions of `[[ … =~ … ]]`: POSIX extended ones, matched as the C library matches them for bash. Of the matches at the first place that has any, that is the longest.

use std::cell::RefCell;

use crate::gnu_regex::{self, Dialect, Syntax};
use crate::posix_match::Regex;
use crate::utf8::Chars;

/// So many are kept compiled.
const MOST: usize = 64;

/// A regular expression that was asked for: its text, whether it takes no notice of case, what a character is, and it.
type Kept = (String, bool, Chars, Regex);

thread_local! {
    /// Those asked for, the last of them at the end.
    static KEPT: RefCell<Vec<Kept>> = const { RefCell::new(Vec::new()) };
}

/// What a regular expression and its groups match in a text. @param pattern: the expression. @param icase: whether it takes no notice of case. @param counts_bytes: whether every byte is a character. @param text: the text.
pub(crate) fn find(pattern: &str, icase: bool, counts_bytes: bool, text: &str) -> Result<Option<Vec<String>>, String> {
    let chars = if counts_bytes { Chars::TextOfBytes } else { Chars::Strict };
    KEPT.with_borrow_mut(|kept| {
        let at = kept.iter().rposition(|(its, case, its_chars, _)| its == pattern && (*case, *its_chars) == (icase, chars));
        match at {
            Some(at) if at + 1 == kept.len() => {}
            Some(at) => kept[at..].rotate_left(1),
            None => {
                let parsed = gnu_regex::parse_as(pattern, Syntax::Extended, Dialect::Posix, icase, chars)?;
                let regex = Regex::new(parsed, Vec::new(), icase, false)?;
                if kept.len() == MOST {
                    kept.remove(0);
                }
                kept.push((pattern.to_owned(), icase, chars, regex));
            }
        }
        let (.., regex) = kept.last_mut().expect("it is there now");
        let mut places = Vec::new();
        let is_found = regex.search(text.as_bytes(), 0, true, &mut places)?;
        // @param place: where a group matched, if it did.
        let part = |place: &Option<(usize, usize)>| place.and_then(|(from, to)| text.get(from..to)).unwrap_or_default().to_owned();
        Ok(is_found.then(|| places.iter().map(part).collect()))
    })
}
