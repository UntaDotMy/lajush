//! Which three bytes in a row a text holds, in few bits, so that most texts without what is looked for are passed over unread. Large and small ASCII letters count as the same.

use regex_syntax::hir::{Class, Hir, HirKind};

/// So many strings are looked for at most; more cost as much as they save.
const MANY: usize = 64;
/// A shorter string says nothing.
const SHORT: usize = 3;

/// One bit for some of the threes of some texts; how many there are is a power of two.
#[derive(Clone)]
pub(super) struct Sign(Box<[u64]>);

impl Sign {
    /// @param size: how long the texts are together. @param texts: all of them.
    pub(super) fn of<'a>(size: usize, texts: impl IntoIterator<Item = &'a [u8]>) -> Self {
        let mut words = vec![0_u64; (size / 128).next_power_of_two().min(1 << 13)];
        let last = words.len() - 1;
        for three in texts.into_iter().flat_map(Threes::of) {
            words[(three >> 6) as usize & last] |= 1 << (three & 63);
        }
        Self(words.into())
    }

    /// Whether one of the texts may hold a string; none does where this is false. @param string: at least three bytes.
    pub(super) fn may_hold(&self, string: &[u8]) -> bool {
        let last = self.0.len() - 1;
        Threes::of(string).all(|three| self.0[(three >> 6) as usize & last] >> (three & 63) & 1 == 1)
    }
}

/// The threes of a text, each mixed to a number.
struct Threes<'a> {
    rest: std::slice::Iter<'a, u8>,
    last: u32,
}

impl<'a> Threes<'a> {
    /// @param text: the text.
    fn of(text: &'a [u8]) -> Self {
        let (first, rest) = text.split_at(text.len().min(SHORT - 1));
        let last = first.iter().fold(0, |last, byte| last << 8 | u32::from(byte.to_ascii_lowercase()));
        Self { rest: rest.iter(), last }
    }
}

impl Iterator for Threes<'_> {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        let byte = self.rest.next()?;
        self.last = (self.last << 8 | u32::from(byte.to_ascii_lowercase())) & 0xff_ffff;
        Some(self.last.wrapping_mul(0x9e37_79b1) >> 11)
    }
}

/// Strings of which every match of a pattern holds at least one, with small letters. @param pattern: the pattern. @returns nothing if there are none worth looking for.
pub(crate) fn needed(pattern: &Hir) -> Option<Vec<Vec<u8>>> {
    match pattern.kind() {
        HirKind::Literal(_) => best(std::slice::from_ref(pattern)),
        HirKind::Concat(parts) => best(parts),
        HirKind::Capture(group) => needed(&group.sub),
        HirKind::Repetition(some) if some.min > 0 => needed(&some.sub),
        HirKind::Alternation(ways) => {
            let mut all = Vec::new();
            for way in ways {
                all.extend(needed(way)?);
                if all.len() > MANY {
                    return None;
                }
            }
            Some(all)
        }
        _ => None,
    }
}

/// The longest of what the parts of a match need. @param parts: they follow each other.
fn best(parts: &[Hir]) -> Option<Vec<Vec<u8>>> {
    let (mut best, mut run) = (None, Vec::new());
    // @param found: strings of which one is needed.
    let mut offer = |found: Vec<Vec<u8>>| {
        // @param strings: some. @returns the length of the shortest.
        let least = |strings: &Vec<Vec<u8>>| strings.iter().map(Vec::len).min().unwrap_or(0);
        if least(&found) >= SHORT && best.as_ref().is_none_or(|best| least(best) < least(&found)) {
            best = Some(found);
        }
    };
    for part in parts {
        match part.kind() {
            HirKind::Literal(text) => run.extend(text.0.to_ascii_lowercase()),
            HirKind::Look(_) | HirKind::Empty => {}
            HirKind::Class(class) if let Some(letter) = letter(class) => run.push(letter),
            _ => {
                offer(vec![std::mem::take(&mut run)]);
                if let Some(found) = needed(part) {
                    offer(found);
                }
            }
        }
    }
    offer(vec![run]);
    best
}

/// The small letter of a class that is one ASCII letter, large or small, and nothing else. @param class: the class.
fn letter(class: &Class) -> Option<u8> {
    let ranges: Vec<(u32, u32)> = match class {
        Class::Unicode(class) => class.iter().map(|range| (range.start().into(), range.end().into())).collect(),
        Class::Bytes(class) => class.iter().map(|range| (range.start().into(), range.end().into())).collect(),
    };
    match ranges[..] {
        [(large, a), (small, b)] if large == a && small == b => {
            let small = u8::try_from(small).ok().filter(u8::is_ascii_lowercase)?;
            (u32::from(small.to_ascii_uppercase()) == large).then_some(small)
        }
        _ => None,
    }
}
