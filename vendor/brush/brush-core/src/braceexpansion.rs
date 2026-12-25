use std::fmt::Write as _;

use brush_parser::{stack, word};

use crate::quick;

/// The words that a word with braces stands for. There may be more of them than fit into memory, so
/// that each is made only when it's asked for.
pub(crate) struct Braces {
    /// The whole word is the last of these; it and others refer to those before them by number, as
    /// braces may nest deeper than the stack is.
    words: Vec<Word>,
}

/// A word with braces in it, or one that stands within braces.
struct Word {
    /// What it consists of.
    parts: Vec<Part>,
    /// How many words it stands for.
    count: u64,
}

/// A piece of a word.
enum Part {
    /// Text that is in each of the words.
    Text(String),
    /// Braces.
    Choice {
        /// What stands between the commas, each with the number of words up to its end.
        members: Vec<(u64, Member)>,
        /// How many words the parts behind these braces stand for, which change faster.
        after: u64,
    },
}

/// What stands between two commas, or is all there is between the braces.
enum Member {
    /// Numbers.
    Numbers {
        /// The first.
        start: i64,
        /// From one to the next.
        step: i128,
        /// How long each is made with zeros, if one of the bounds had some.
        width: Option<usize>,
    },
    /// Characters.
    Chars(Vec<char>),
    /// The word with this number.
    Word(usize),
}

impl Braces {
    /// Takes in a word.
    ///
    /// # Arguments
    ///
    /// * `pieces` - What the parser made of it.
    pub(crate) fn new(pieces: Vec<word::BraceExpressionOrText>) -> Self {
        let mut braces = Self { words: vec![] };
        braces.add(pieces);
        braces
    }

    /// Takes in a word after those within its braces; returns its number.
    ///
    /// # Arguments
    ///
    /// * `pieces` - What the parser made of it.
    fn add(&mut self, pieces: Vec<word::BraceExpressionOrText>) -> usize {
        let mut parts = Vec::with_capacity(pieces.len());
        for piece in pieces {
            parts.push(match piece {
                word::BraceExpressionOrText::Text(text) => Part::Text(text),
                word::BraceExpressionOrText::Expr(expression) => {
                    let mut end = 0_u64;
                    let mut members = Vec::with_capacity(expression.len());
                    for member in expression {
                        let (count, member) = self.member(member);
                        end = end.saturating_add(count);
                        members.push((end, member));
                    }
                    Part::Choice { members, after: 1 }
                }
            });
        }
        let mut count = 1_u64;
        for part in parts.iter_mut().rev() {
            if let Part::Choice { members, after } = part {
                *after = count;
                count = count.saturating_mul(members.last().map_or(0, |(end, _)| *end));
            }
        }
        self.words.push(Word { parts, count });
        self.words.len() - 1
    }

    /// Takes in what stands between two commas; returns it with the number of its words.
    ///
    /// # Arguments
    ///
    /// * `member` - What the parser made of it.
    fn member(&mut self, member: word::BraceExpressionMember) -> (u64, Member) {
        match member {
            word::BraceExpressionMember::NumberSequence {
                start,
                end,
                increment,
                zero_padded_width: width,
            } => {
                let size = increment.unsigned_abs().max(1);
                let count = (start.abs_diff(end) / size).saturating_add(1);
                let step = i128::from(size) * if start <= end { 1 } else { -1 };
                (count, Member::Numbers { start, step, width })
            }
            word::BraceExpressionMember::CharSequence {
                start,
                end,
                increment,
            } => {
                let chars = chars(start, end, increment.unsigned_abs().max(1));
                (chars.len() as u64, Member::Chars(chars))
            }
            word::BraceExpressionMember::Child(pieces) => {
                let number = stack::with_room(|| self.add(pieces));
                (self.words[number].count, Member::Word(number))
            }
        }
    }

    /// Returns whether each of the words stands for itself.
    pub(crate) fn stand_for_themselves(&self) -> bool {
        let is_plain = |c: char| c.is_ascii_alphanumeric() || "_-+.,/:=%@^".contains(c);
        self.words
            .iter()
            .flat_map(|word| &word.parts)
            .all(|part| match part {
                Part::Text(text) => text.chars().all(is_plain),
                Part::Choice { members, .. } => members.iter().all(|(_, member)| match member {
                    Member::Chars(chars) => chars.iter().all(|c| is_plain(*c)),
                    Member::Numbers { .. } | Member::Word(_) => true,
                }),
            })
    }

    /// Returns the words, those of the last braces changing the fastest. Some may be empty.
    pub(crate) fn words(&self) -> impl Iterator<Item = String> + '_ {
        let whole = self.words.len().saturating_sub(1);
        let count = self.words.last().map_or(0, |word| word.count);
        (0..count).map(move |at| {
            let mut text = String::new();
            self.write(whole, at, &mut text);
            text
        })
    }

    /// Writes one of the words that a word stands for.
    ///
    /// # Arguments
    ///
    /// * `number` - The number of the word with braces.
    /// * `at` - Which of its words, counted from 0.
    /// * `text` - Where it goes.
    fn write(&self, number: usize, mut at: u64, text: &mut String) {
        for part in &self.words[number].parts {
            let (members, after) = match part {
                Part::Text(own) => {
                    text.push_str(own);
                    continue;
                }
                Part::Choice { members, after } => (members, *after),
            };
            let nth = at / after;
            at %= after;
            let found = members.partition_point(|(end, _)| *end <= nth);
            let begin = found.checked_sub(1).map_or(0, |before| members[before].0);
            let nth = nth - begin;
            match &members[found].1 {
                Member::Numbers { start, step, width } => {
                    let n = i128::from(*start) + i128::from(nth) * step;
                    // A bound written with a leading zero asks for every member to be padded out to
                    // the width of the longer bound, so `{01..10}` counts `01 02 ...` and not
                    // `1 2 ...`. The sign takes one of those columns.
                    match (*width, i64::try_from(n)) {
                        (None, Ok(number)) => quick::push_number(text, number),
                        (None, Err(_)) => text.push_str(&n.to_string()),
                        (Some(width), _) => {
                            let _ = write!(text, "{n:0width$}");
                        }
                    }
                }
                Member::Chars(chars) => {
                    text.extend(usize::try_from(nth).ok().and_then(|nth| chars.get(nth)));
                }
                Member::Word(number) => stack::with_room(|| self.write(*number, nth, text)),
            }
        }
    }
}

/// Returns the characters from one to another, both included.
///
/// # Arguments
///
/// * `start` - The first.
/// * `end` - The last, if the steps meet it.
/// * `size` - How far it is from one to the next.
fn chars(start: char, end: char, size: u64) -> Vec<char> {
    if start <= end {
        // A step too large for a `usize` (on 32-bit targets) goes past every character, so it
        // saturates instead of truncating to zero.
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        (start..=end).step_by(size).collect()
    } else {
        // A step too large for a `u32` goes past every character, so it ends the sequence after its
        // first member instead of being truncated.
        let size = u32::try_from(size).unwrap_or(u32::MAX);
        std::iter::successors(Some(start), |&c| {
            let next = char::from_u32((c as u32).checked_sub(size)?)?;
            (next >= end).then_some(next)
        })
        .collect()
    }
}
