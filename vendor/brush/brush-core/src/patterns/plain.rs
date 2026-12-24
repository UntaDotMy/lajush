//! Patterns whose only special character is `*`, which most are: a search for the texts in them
//! answers without a regular expression.

use std::borrow::Cow;

use super::{Pattern, PatternPiece};

/// What makes a pattern more than texts with `*` between them.
const OTHER: [char; 6] = ['\\', '[', ']', '?', '(', ')'];

/// The texts of a pattern, with a `*` between each two.
pub(super) struct Plain<'a> {
    first: Cow<'a, str>,
    rest: Vec<Cow<'a, str>>,
}

impl<'a> Plain<'a> {
    /// Takes a pattern apart, if it's one of these.
    ///
    /// # Arguments
    ///
    /// * `pattern` - The pattern.
    /// * `value` - What it's to be held against, which must be nothing that a `*` can't stand for.
    pub(super) fn of(pattern: &'a Pattern, value: &str) -> Option<Self> {
        if pattern.case_insensitive || (!pattern.multiline && value.contains('\n')) {
            return None;
        }

        let mut texts = Self {
            first: Cow::Borrowed(""),
            rest: vec![],
        };
        for piece in &pattern.pieces {
            match piece {
                PatternPiece::Literal(text) => texts.append(text),
                PatternPiece::Pattern(text) if text.contains(OTHER) => return None,
                PatternPiece::Pattern(text) => {
                    for (i, text) in text.split('*').enumerate() {
                        if i > 0 {
                            texts.rest.push(Cow::Borrowed(""));
                        }
                        texts.append(text);
                    }
                }
            }
        }
        Some(texts)
    }

    /// Adds to the last text.
    ///
    /// # Arguments
    ///
    /// * `text` - What to add.
    fn append(&mut self, text: &'a str) {
        let last = self.rest.last_mut().unwrap_or(&mut self.first);
        if last.is_empty() {
            *last = Cow::Borrowed(text);
        } else if !text.is_empty() {
            last.to_mut().push_str(text);
        }
    }

    /// Whether the pattern stands for the whole of a value.
    ///
    /// # Arguments
    ///
    /// * `value` - The value.
    pub(super) fn matches(&self, value: &str) -> bool {
        let Some((last, middle)) = self.rest.split_last() else {
            return *value == *self.first;
        };
        value
            .strip_prefix(&*self.first)
            .and_then(|left| after_each(left, middle))
            .is_some_and(|left| left.ends_with(&**last))
    }

    /// What is left of a value behind the shortest start of it that the pattern stands for.
    ///
    /// # Arguments
    ///
    /// * `value` - The value.
    pub(super) fn behind_shortest<'v>(&self, value: &'v str) -> Option<&'v str> {
        after_each(value.strip_prefix(&*self.first)?, &self.rest)
    }

    /// What is left of a value behind the longest start of it that the pattern stands for.
    ///
    /// # Arguments
    ///
    /// * `value` - The value.
    pub(super) fn behind_longest<'v>(&self, value: &'v str) -> Option<&'v str> {
        let left = value.strip_prefix(&*self.first)?;
        let Some((last, middle)) = self.rest.split_last() else {
            return Some(left);
        };
        Some(after_each(left, middle)?.rsplit_once(&**last)?.1)
    }

    /// What is left of a value before the shortest end of it that the pattern stands for.
    ///
    /// # Arguments
    ///
    /// * `value` - The value.
    pub(super) fn before_shortest<'v>(&self, value: &'v str) -> Option<&'v str> {
        let Some((last, middle)) = self.rest.split_last() else {
            return value.strip_suffix(&*self.first);
        };
        let left = before_each(value.strip_suffix(&**last)?, middle)?;
        Some(left.rsplit_once(&*self.first)?.0)
    }

    /// What is left of a value before the longest end of it that the pattern stands for.
    ///
    /// # Arguments
    ///
    /// * `value` - The value.
    pub(super) fn before_longest<'v>(&self, value: &'v str) -> Option<&'v str> {
        let Some((last, middle)) = self.rest.split_last() else {
            return value.strip_suffix(&*self.first);
        };
        let left = before_each(value.strip_suffix(&**last)?, middle)?;
        Some(left.split_once(&*self.first)?.0)
    }
}

/// What follows the first place where each of some texts stands, one behind the other.
///
/// # Arguments
///
/// * `value` - Where to look.
/// * `texts` - The texts.
fn after_each<'v>(value: &'v str, texts: &[Cow<'_, str>]) -> Option<&'v str> {
    let mut texts = texts.iter();
    texts.try_fold(value, |left, text| Some(left.split_once(&**text)?.1))
}

/// What comes before the last place where each of some texts stands, one behind the other.
///
/// # Arguments
///
/// * `value` - Where to look.
/// * `texts` - The texts.
fn before_each<'v>(value: &'v str, texts: &[Cow<'_, str>]) -> Option<&'v str> {
    let mut texts = texts.iter().rev();
    texts.try_fold(value, |left, text| Some(left.rsplit_once(&**text)?.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every text of up to `length` of the given letters.
    fn texts(letters: &[char], length: usize) -> Vec<String> {
        let mut texts = vec![String::new()];
        let mut start = 0;
        for _ in 0..length {
            let end = texts.len();
            for i in start..end {
                for letter in letters {
                    let text = std::format!("{}{letter}", texts[i]);
                    texts.push(text);
                }
            }
            start = end;
        }
        texts
    }

    /// What is left of a value without the first of some parts of it that a pattern stands for.
    fn left<'v>(
        regex: &fancy_regex::Regex,
        mut splits: impl Iterator<Item = (&'v str, &'v str)>,
    ) -> Option<&'v str> {
        splits
            .find(|(part, _)| regex.is_match(part).unwrap())
            .map(|(_, left)| left)
    }

    #[test]
    fn a_search_for_texts_answers_as_the_regular_expression_does() {
        let values = texts(&['a', 'é'], 5);
        for text in texts(&['a', 'é', '*'], 5) {
            let pattern = Pattern::from(text.as_str());
            let regex = pattern.to_regex(true, true).unwrap();
            for value in &values {
                let plain = Plain::of(&pattern, value).unwrap();
                let named = std::format!("{text} at {value}");
                assert_eq!(
                    plain.matches(value),
                    regex.is_match(value).unwrap(),
                    "{named}"
                );

                let mut places: Vec<_> = value.char_indices().map(|(at, _)| at).collect();
                places.push(value.len());
                let starts = places.iter().map(|at| value.split_at(*at));
                let ends = starts.clone().map(|(left, part)| (part, left));
                assert_eq!(
                    plain.behind_shortest(value),
                    left(&regex, starts.clone()),
                    "{named}"
                );
                assert_eq!(
                    plain.behind_longest(value),
                    left(&regex, starts.rev()),
                    "{named}"
                );
                assert_eq!(
                    plain.before_longest(value),
                    left(&regex, ends.clone()),
                    "{named}"
                );
                assert_eq!(
                    plain.before_shortest(value),
                    left(&regex, ends.rev()),
                    "{named}"
                );
            }
        }
    }

    #[test]
    fn a_quoted_star_is_a_letter_and_texts_side_by_side_are_one() {
        let pattern = Pattern::from(vec![
            PatternPiece::Pattern("*a".to_owned()),
            PatternPiece::Literal("*".to_owned()),
            PatternPiece::Pattern("b*".to_owned()),
        ]);
        let plain = Plain::of(&pattern, "").unwrap();
        assert!(plain.matches("xa*by"));
        assert!(!plain.matches("xacby"));
        assert_eq!(plain.behind_shortest("xa*by"), Some("y"));
    }

    #[test]
    fn other_patterns_and_line_ends_are_left_to_the_regular_expression() {
        for text in ["a?", "[a]", "\\a", "@(a)"] {
            assert!(Plain::of(&Pattern::from(text), "a").is_none(), "{text}");
        }
        let one_line = Pattern::from("*").set_multiline(false);
        assert!(Plain::of(&one_line, "a\nb").is_none());
        let any_case = Pattern::from("a").set_case_insensitive(true);
        assert!(Plain::of(&any_case, "A").is_none());
    }
}
