//! Matches of `awk`'s as gawk 5.4 finds them: where one ends whose pattern has a repetition that takes as little as it can, as `.*?` does, and what each group holds.
//!
//! No automaton knows either: of the matches that start at the leftmost place, the one wins whose short repetitions take the fewest bytes between them, and of those the longest. One that goes through no such repetition only counts by its length.
//! Of the ways to one match, the one wins that is ahead wherever two of them meet: that came later to the innermost part of the pattern that both are in, or, from the outermost inwards, to a part around it; a group has what the last round of its repetition gave it.

use std::collections::BTreeSet;

use regex_automata::util::look::{Look, LookMatcher};
use regex_syntax::hir::{Class, Hir, HirKind, Repetition};

use crate::gnu_regex::compiling;
use crate::utf8::Chars;

/// One step of the program that a pattern becomes.
enum Step {
    /// Takes a character: which, and whether that counts as taken by a short repetition.
    Take(Taken, bool),
    Look(Look),
    /// Goes into each of these, the first of them before the others.
    Fork(Vec<usize>),
    /// Goes on elsewhere.
    Jump(usize),
    /// Goes into something that may be there once, or past it to this place.
    Skip(usize),
    /// Goes into a loop whose [`Step::Next`] is there; the flag tells whether to go past it as well.
    Loop(usize, bool),
    /// Goes on behind a loop, and once more into it unless its last round took nothing.
    Next(usize),
    /// Goes into a group; those up to this one are inside.
    Open(usize, usize),
    /// Goes out of a group.
    Close(usize),
    /// Goes into a short repetition.
    Enter,
    Match,
}

/// What a [`Step::Take`] takes.
enum Taken {
    Byte(u8),
    /// A character of these ranges.
    Chars(Box<[(char, char)]>),
    /// A byte of these ranges.
    Bytes(Box<[(u8, u8)]>),
}

/// Where a way is within the parts of the pattern around it, the outermost first: when it came to each, and what it chose there. More is better.
/// Of a loop: when it came to it, [`usize::MAX`] less how many rounds it has begun after the first, and when it began the last; 0 rounds are less than any.
type Inside = Vec<usize>;

/// A way through the pattern, as far as it has come.
#[derive(Clone)]
struct Way {
    /// How many bytes its short repetitions took; nothing before it comes to one.
    cost: Option<usize>,
    inside: Inside,
    slots: Vec<Option<usize>>,
}

impl Way {
    /// Whether it is ahead of another that has come to the same place. @param other: the other. @param depth: so many entries of theirs are about parts that both are still in.
    fn is_ahead(&self, other: &Self, depth: usize) -> bool {
        // @param a: a cost. @param b: another. @returns whether both count and the first is lower.
        let is_cheaper = |a: Option<usize>, b: Option<usize>| a.zip(b).is_some_and(|(a, b)| a < b);
        if is_cheaper(self.cost, other.cost) || is_cheaper(other.cost, self.cost) {
            return is_cheaper(self.cost, other.cost);
        }
        self.inside[..depth] > other.inside[..depth]
    }

    /// The same way within more parts. @param depth: so many entries are kept. @param more: what follows them.
    fn within(&self, depth: usize, more: &[usize]) -> Self {
        let inside = [&self.inside[..depth], more].concat();
        Self { cost: self.cost, inside, slots: self.slots.clone() }
    }
}

/// A pattern whose matches are found so.
pub(crate) struct Ways {
    /// Each step, and so many entries a way has there.
    program: Vec<(Step, usize)>,
    /// Two for each group, group 0 (the whole match) included.
    slots: usize,
    chars: Chars,
    looks: LookMatcher,
    /// How many short repetitions the part being compiled stands in.
    short: usize,
}

/// How many bytes a character has at most, and one more: so many places are looked at together.
const AHEAD: usize = 5;

impl Ways {
    /// Compiles a pattern. @param hir: the pattern. @param groups: how many groups it has. @param chars: what a character is.
    pub(crate) fn of(hir: &Hir, groups: usize, chars: Chars) -> Self {
        let mut made = Self { program: Vec::new(), slots: 2 * (groups + 1), chars, looks: LookMatcher::new(), short: 0 };
        compiling(hir, || made.compile(hir, 0));
        made.program.push((Step::Match, 0));
        made
    }

    /// Compiles a part of the pattern. @param hir: the part. @param depth: so many entries a way has there.
    fn compile(&mut self, hir: &Hir, depth: usize) {
        let is_short = self.short > 0;
        // @param taken: what is taken.
        let take = |taken| (Step::Take(taken, is_short), depth);
        match hir.kind() {
            HirKind::Empty => {}
            HirKind::Literal(text) => self.program.extend(text.0.iter().map(|&byte| take(Taken::Byte(byte)))),
            HirKind::Class(Class::Unicode(class)) => {
                self.program.push(take(Taken::Chars(class.ranges().iter().map(|range| (range.start(), range.end())).collect())));
            }
            HirKind::Class(Class::Bytes(class)) => {
                self.program.push(take(Taken::Bytes(class.ranges().iter().map(|range| (range.start(), range.end())).collect())));
            }
            // The two crates' assertions share one encoding.
            HirKind::Look(look) => self.program.push((Step::Look(Look::from_repr(look.as_repr()).expect("a known assertion")), depth)),
            HirKind::Repetition(repetition) => self.compile_repetition(repetition, depth),
            HirKind::Capture(group) => {
                let (own, inner) = (group.index as usize, group.sub.properties().explicit_captures_len());
                self.program.push((Step::Open(own, own + inner), depth));
                self.compile(&group.sub, depth + 1);
                self.program.push((Step::Close(own), depth));
            }
            HirKind::Concat(parts) => parts.iter().for_each(|part| self.compile(part, depth)),
            HirKind::Alternation(branches) => {
                let fork = self.program.len();
                self.program.push((Step::Match, depth));
                let (mut starts, mut jumps) = (Vec::new(), Vec::new());
                for branch in branches {
                    starts.push(self.program.len());
                    self.compile(branch, depth + 2);
                    jumps.push(self.program.len());
                    self.program.push((Step::Match, depth + 2));
                }
                let join = self.program.len();
                for jump in jumps {
                    self.program[jump].0 = Step::Jump(join);
                }
                self.program[fork].0 = Step::Fork(starts);
                self.program.push((Step::Jump(join + 1), depth));
            }
        }
    }

    /// Compiles a repetition: the times it has to be there, then the others. @param repetition: it. @param depth: so many entries a way has there.
    fn compile_repetition(&mut self, repetition: &Repetition, depth: usize) {
        let Repetition { min, max, greedy, sub } = repetition;
        if !greedy {
            self.program.push((Step::Enter, depth));
            self.short += 1;
        }
        let is_loop_enough = max.is_none() && *min == 1;
        for _ in 0..if is_loop_enough { 0 } else { *min } {
            self.compile(sub, depth);
        }
        let start = self.program.len();
        if let Some(max) = max {
            for _ in *min..*max {
                let skip = self.program.len();
                self.program.push((Step::Match, depth));
                self.compile(sub, depth + 2);
                self.program[skip].0 = Step::Skip(self.program.len());
            }
        } else {
            self.program.push((Step::Match, depth));
            self.compile(sub, depth + 3);
            self.program[start].0 = Step::Loop(self.program.len(), !is_loop_enough);
            self.program.push((Step::Next(start + 1), depth));
        }
        if !greedy {
            self.short -= 1;
        }
    }

    /// The match that starts at a place, if one does: where its groups start and end, group 0 first.
    /// @param hay: the text. @param start: the place. @param last: where it ends at the latest. @param groups: whether the groups are wanted.
    pub(crate) fn at(&self, hay: &[u8], start: usize, last: usize, groups: bool) -> Option<Vec<Option<usize>>> {
        let slots = vec![None; if groups { self.slots } else { 2 }];
        let mut ahead: [Here; AHEAD] = std::array::from_fn(|_| Here { ways: vec![None; self.program.len()], waiting: BTreeSet::new() });
        let mut best = None;
        ahead[start % AHEAD].put(0, Way { cost: None, inside: Vec::new(), slots }, 0);
        for place in start..=last {
            let mut here = std::mem::replace(&mut ahead[place % AHEAD], Here { ways: Vec::new(), waiting: BTreeSet::new() });
            let takers = self.follow(&mut here, hay, place, &mut best);
            for at in takers {
                let Some(mut way) = here.ways[at].take() else { continue };
                let (Step::Take(taken, is_short), depth) = &self.program[at] else { continue };
                let Some(length) = self.taken(taken, &hay[place..]) else { continue };
                if *is_short {
                    way.cost = Some(way.cost.unwrap_or(0) + length);
                }
                // @param best: the best match so far.
                let is_beaten = |best: &Way| best.cost.zip(way.cost).is_some_and(|(best, cost)| best < cost);
                if !best.as_ref().is_some_and(is_beaten) {
                    ahead[(place + length) % AHEAD].put(at + 1, way, *depth);
                }
            }
            here.ways.fill(None);
            ahead[place % AHEAD] = here;
            if ahead.iter().all(|here| here.waiting.is_empty()) {
                break;
            }
        }
        best.map(|mut best| {
            best.slots[0] = Some(start);
            best.slots
        })
    }

    /// How many bytes a character has that is one of those taken, if the text starts with one. @param taken: those. @param text: the text.
    fn taken(&self, taken: &Taken, text: &[u8]) -> Option<usize> {
        let first = *text.first()?;
        let is_taken = match taken {
            Taken::Byte(byte) => first == *byte,
            Taken::Bytes(ranges) => ranges.iter().any(|&(low, high)| low <= first && first <= high),
            Taken::Chars(ranges) => {
                let (length, Some(char)) = self.chars.step(text) else { return None };
                let next = ranges.partition_point(|&(_, high)| high < char);
                return ranges.get(next).is_some_and(|&(low, _)| low <= char).then_some(length);
            }
        };
        is_taken.then_some(1)
    }

    /// Follows the ways that have come to a place through all that takes nothing, step after step of the program. @param here: the ways. @param hay: the text. @param place: where in the text that is. @param best: the best match so far.
    /// @returns the steps that next take a character.
    fn follow(&self, here: &mut Here, hay: &[u8], place: usize, best: &mut Option<Way>) -> BTreeSet<usize> {
        let mut takers = BTreeSet::new();
        while let Some(at) = here.waiting.pop_first() {
            let Some(way) = &here.ways[at] else { continue };
            let (step, depth) = &self.program[at];
            let (depth, next) = (*depth, at + 1);
            match step {
                Step::Take(..) => {
                    takers.insert(at);
                }
                Step::Match => {
                    // @param best: the best match so far.
                    let is_beaten = |best: &Way| best.cost.zip(way.cost).is_some_and(|(best, cost)| best < cost);
                    if !best.as_ref().is_some_and(is_beaten) {
                        let mut way = way.clone();
                        way.slots[1] = Some(place);
                        *best = Some(way);
                    }
                }
                Step::Look(look) if !self.looks.matches(*look, hay, place) => {}
                Step::Look(_) => here.put(next, way.clone(), depth),
                Step::Jump(to) => here.put(*to, way.clone(), depth),
                Step::Fork(starts) => {
                    let way = way.clone();
                    for (n, start) in starts.iter().enumerate() {
                        here.put(*start, way.within(depth, &[place, starts.len() - n]), depth);
                    }
                }
                Step::Skip(end) => {
                    let (inside, past) = (way.within(depth, &[place, 1]), way.within(depth, &[place, 0]));
                    here.put(next, inside, depth);
                    here.put(*end, past, depth);
                }
                Step::Loop(end, is_optional) => {
                    let (inside, past) = (way.within(depth, &[place, usize::MAX, place]), way.within(depth, &[place, 0, place]));
                    here.put(next, inside, depth);
                    if *is_optional {
                        here.put(*end, past, depth);
                    }
                }
                Step::Next(start) => {
                    let (rounds, began) = (way.inside[depth + 1], way.inside[depth + 2]);
                    let once_more = (began < place).then(|| way.within(depth + 1, &[rounds - 1, place]));
                    let way = way.clone();
                    here.put(next, way, depth);
                    if let Some(way) = once_more {
                        here.put(*start, way, depth);
                    }
                }
                Step::Open(own, last) => {
                    let mut way = way.within(depth, &[place]);
                    if let Some(inner) = way.slots.get_mut(2 * own + 2..2 * last + 2) {
                        inner.fill(None);
                    }
                    here.put(next, way, depth);
                }
                Step::Close(own) => {
                    let mut way = way.clone();
                    if let Some(slots) = way.slots.get_mut(2 * own..2 * own + 2) {
                        slots.copy_from_slice(&[Some(way.inside[depth]), Some(place)]);
                    }
                    here.put(next, way, depth);
                }
                Step::Enter => {
                    let way = Way { cost: way.cost.or(Some(0)), ..way.clone() };
                    here.put(next, way, depth);
                }
            }
        }
        takers
    }
}

/// The ways that have come to one place of the text, by the step they are at.
struct Here {
    ways: Vec<Option<Way>>,
    /// The steps to go on from.
    waiting: BTreeSet<usize>,
}

impl Here {
    /// Lets a way go on from a step, unless one that is there already is as good. @param at: the step. @param way: the way. @param depth: so many entries of theirs are compared.
    fn put(&mut self, at: usize, way: Way, depth: usize) {
        if self.ways[at].as_ref().is_none_or(|other| way.is_ahead(other, depth)) {
            self.ways[at] = Some(way);
            self.waiting.insert(at);
        }
    }
}

/// Whether a pattern has a repetition that takes as little as it can. @param hir: the pattern.
pub(crate) fn has_short(hir: &Hir) -> bool {
    match hir.kind() {
        HirKind::Repetition(repetition) => !repetition.greedy || has_short(&repetition.sub),
        HirKind::Capture(group) => has_short(&group.sub),
        HirKind::Concat(parts) | HirKind::Alternation(parts) => parts.iter().any(has_short),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gnu_regex::parse_awk;

    /// The match at the start of a text. @param pattern: the pattern. @param text: the text. @returns each group's text, group 0 first.
    fn groups<'a>(pattern: &str, text: &'a str) -> Vec<Option<&'a str>> {
        let parsed = parse_awk(pattern, false, Chars::Utf8).unwrap();
        let slots = Ways::of(&parsed.hir, parsed.groups as usize, parsed.chars).at(text.as_bytes(), 0, text.len(), true).unwrap();
        slots.as_chunks::<2>().0.iter().map(|[start, end]| Some(&text[(*start)?..(*end)?])).collect()
    }

    /// How long the match at the start of a text is, by gawk 5.4.2's answers.
    #[test]
    fn short_repetitions_take_as_little_as_they_can() {
        for (pattern, text, want) in [
            ("a+?", "aaab", 1),
            ("a??", "aaab", 0),
            ("a{2,3}?", "aaab", 2),
            ("a*?b", "aaab", 4),
            ("a+?a", "aaab", 2),
            ("a+??", "aaab", 1),
            ("x*?|aaa", "aaab", 3),
            ("(ab??)*", "aaab", 3),
            ("(a+?)+", "aaab", 1),
            ("(a*?)*", "aaab", 0),
            ("<.*?>", "<é><b>", 4),
            ("(a|ab)(c|bcd)*?", "abcabcd", 2),
        ] {
            assert_eq!(groups(pattern, text)[0].unwrap().len(), want, "{pattern}");
        }
        // @param pattern: a pattern.
        let is_short = |pattern: &str| has_short(&parse_awk(pattern, false, Chars::Utf8).unwrap().hir);
        assert!(is_short("(a|b+?)c") && !is_short("a+b?"));
    }

    /// What the groups hold, by gawk 5.4.2's answers, in which one that is not there is empty.
    #[test]
    fn groups_hold_what_gawk_gives_them() {
        for (pattern, text, whole, want) in [
            ("(a|ab)(c|bcd)(d*)", "abcd", "abcd", "a|bcd|"),
            ("(a|ab)(bcd|c)(d*)", "abcd", "abcd", "a|bcd|"),
            ("(ab|a)(c|bcd)(d*)", "abcd", "abcd", "a|bcd|"),
            ("(a*)(b|abc)(c*)", "abc", "abc", "|abc|"),
            ("(a*)(ab)*(b*)", "aabb", "aabb", "a|ab|b"),
            ("(a|ab)(c|bcd)*(d*)", "abcdcd", "abcdcd", "a|c|d"),
            ("(a*)*", "aa", "aa", "aa"),
            ("(a*)+", "aa", "aa", "aa"),
            ("(a|b)*", "ab", "ab", "b"),
            ("(ab|a)(bc)?", "abc", "abc", "a|bc"),
            ("(a)|b", "b", "b", ""),
            ("()(a)", "a", "a", "|a"),
            ("(a|)+", "aa", "aa", "a"),
            ("(a*)(b*)*", "aabb", "aabb", "aa|bb"),
            ("((a)|(b))*", "ab", "ab", "b||b"),
            ("(a(b)?)+", "aba", "aba", "a|"),
            ("((a*)(b)?)*", "aabab", "aabab", "ab|a|b"),
            ("(.*)(.*)", "ab", "ab", "ab|"),
            ("(.*)-(.*)", "a-b-c", "a-b-c", "a-b|c"),
            ("([a-z]+)([0-9]*)", "ab12", "ab12", "ab|12"),
            ("(a+)(a+)", "aaa", "aaa", "aa|a"),
            ("(a{1,2})(a{1,2})", "aaa", "aaa", "aa|a"),
            ("(x*)(a|aa)(a*)", "aaa", "aaa", "|aa|a"),
            ("(foo|foobar)(bar|)(.*)", "foobarbaz", "foobarbaz", "foobar||baz"),
            ("((foo)|(bar))*", "foobar", "foobar", "bar||bar"),
            ("(a|ab|c|bcd)*(d*)", "abcd", "abcd", "bcd|"),
            ("(a*)(a|aa)", "aaaa", "aaaa", "aaa|a"),
            ("(a|(ab))(c|(bcd))(d*)", "abcd", "abcd", "a||bcd|bcd|"),
            ("((a|b)*c)*", "abcbc", "abcbc", "bc|b"),
            ("(a|ab)*?(bcd|c)(d*)", "abcd", "abcd", "a|bcd|"),
            ("(a*)(b*?)(b|bc)", "abbbc", "ab", "a||b"),
            ("(a|b)*?(b)", "abab", "ab", "a|b"),
            ("((a|b)+?)(.*)", "abab", "abab", "a|a|bab"),
            ("(a??)(b|ab)", "ab", "ab", "|ab"),
            ("(a*?)(a*?)(b)", "aab", "aab", "aa||b"),
            ("(a+)(a+?)", "aaaa", "aaaa", "aaa|a"),
            ("(a+?)(a+?)$", "aaaa", "aaaa", "aaa|a"),
            ("(.*?)(a|ab)(.*)", "xabab", "xabab", "x|ab|ab"),
            ("(.*)(a+?)b", "aabaab", "aabaab", "aaba|a"),
            ("(a*?)(a|aa)(a*?)$", "aaaa", "aaaa", "aa|aa|"),
            ("((a)|(b))+?$", "abab", "abab", "b||b"),
            ("(a(b)??)+", "aba", "a", "a|"),
            ("((a*?)(b)?)*", "aabab", "", "||"),
            ("(.*?)-(.*)", "a-b-c", "a-b-c", "a|b-c"),
            ("(.*)-(.*?)", "a-b-c", "a-b-", "a-b|"),
            ("(x+?|y+)(x|y)*", "xxyy", "xxyy", "x|y"),
            ("(a|b|c+?)*(c)", "abcc", "abcc", "c|c"),
            ("(a{2,}?)(a*)", "aaaaa", "aaaaa", "aa|aaa"),
            ("(a{1,3}?)(a{1,3})", "aaaaa", "aaaa", "a|aaa"),
            ("(a{1,3})(a{1,3}?)", "aaaaa", "aaaa", "aaa|a"),
            ("(é|éa)(a*)", "éaa", "éaa", "éa|a"),
        ] {
            let found: Vec<_> = groups(pattern, text).into_iter().map(Option::unwrap_or_default).collect();
            assert_eq!((found[0], found[1..].join("|").as_str()), (whole, want), "{pattern}");
        }
    }
}
