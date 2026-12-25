//! Where a match of `awk`'s ends when its pattern has a repetition that takes as little as it can, as `.*?` does since gawk 5.4.
//!
//! No automaton knows that: of the matches that start at the leftmost place, the one wins whose short repetitions take the fewest bytes between them, and of those the longest. One that goes through no such repetition only wins by its length. Every way through the pattern is followed at once, byte by byte, so a long text costs no more than its length times the pattern's.

use regex_automata::util::look::{Look, LookMatcher};
use regex_syntax::hir::{Class, Hir, HirKind, Repetition};

use crate::gnu_regex::compiling;
use crate::utf8::Chars;

/// One instruction.
enum Inst {
    /// Takes a character: which, and whether that counts as taken by a short repetition.
    Take(Taken, bool),
    Look(Look),
    /// Goes both ways, the first of them before the second.
    Split(usize, usize),
    Jump(usize),
    /// Keeps the place in a group's slot.
    Save(usize),
    /// Keeps the place where a loop's body starts.
    Mark(usize),
    /// Goes back to the start of a loop, unless its body took nothing since its [`Inst::Mark`].
    Again(usize, usize),
    /// Goes into a short repetition.
    Enter,
    Match,
}

/// What an [`Inst::Take`] takes.
enum Taken {
    Byte(u8),
    /// A character of these ranges.
    Chars(Box<[(char, char)]>),
    /// A byte of these ranges.
    Bytes(Box<[(u8, u8)]>),
}

/// A way through the pattern, as far as it has come.
#[derive(Clone)]
struct Way {
    at: usize,
    /// How many bytes its short repetitions took; nothing before it comes to one.
    cost: Option<usize>,
    slots: Vec<Option<usize>>,
    marks: Vec<usize>,
}

impl Way {
    /// Whether it is better than another that has come to the same place. @param other: the other's cost.
    fn is_cheaper(&self, other: Option<usize>) -> bool {
        self.cost.zip(other).is_some_and(|(mine, other)| mine < other)
    }
}

/// A pattern with short repetitions.
pub(crate) struct Shortest {
    program: Vec<Inst>,
    /// Two for each group, group 0 (the whole match) included.
    slots: usize,
    marks: usize,
    chars: Chars,
    looks: LookMatcher,
    /// How many short repetitions the part being compiled stands in.
    depth: usize,
}

/// How many bytes a character has at most, and one more: so many places are looked at together.
const AHEAD: usize = 5;

impl Shortest {
    /// Compiles a pattern, if it has a short repetition. @param hir: the pattern. @param groups: how many groups it has. @param chars: what a character is.
    pub(crate) fn of(hir: &Hir, groups: usize, chars: Chars) -> Option<Self> {
        if !compiling(hir, || has_short(hir)) {
            return None;
        }
        let mut made = Self { program: Vec::new(), slots: 2 * (groups + 1), marks: 0, chars, looks: LookMatcher::new(), depth: 0 };
        compiling(hir, || made.compile(hir));
        made.program.push(Inst::Match);
        Some(made)
    }

    /// Compiles a part of the pattern. @param hir: the part.
    fn compile(&mut self, hir: &Hir) {
        let is_short = self.depth > 0;
        match hir.kind() {
            HirKind::Empty => {}
            HirKind::Literal(text) => self.program.extend(text.0.iter().map(|&byte| Inst::Take(Taken::Byte(byte), is_short))),
            HirKind::Class(Class::Unicode(class)) => {
                let ranges = class.ranges().iter().map(|range| (range.start(), range.end())).collect();
                self.program.push(Inst::Take(Taken::Chars(ranges), is_short));
            }
            HirKind::Class(Class::Bytes(class)) => {
                let ranges = class.ranges().iter().map(|range| (range.start(), range.end())).collect();
                self.program.push(Inst::Take(Taken::Bytes(ranges), is_short));
            }
            // The two crates' assertions share one encoding.
            HirKind::Look(look) => self.program.push(Inst::Look(Look::from_repr(look.as_repr()).expect("a known assertion"))),
            HirKind::Repetition(repetition) => self.compile_repetition(repetition),
            HirKind::Capture(group) => {
                let slot = 2 * group.index as usize;
                self.program.push(Inst::Save(slot));
                self.compile(&group.sub);
                self.program.push(Inst::Save(slot + 1));
            }
            HirKind::Concat(parts) => parts.iter().for_each(|part| self.compile(part)),
            HirKind::Alternation(branches) => {
                let mut jumps = Vec::new();
                for (n, branch) in branches.iter().enumerate() {
                    if n + 1 == branches.len() {
                        self.compile(branch);
                        break;
                    }
                    let split = self.hole();
                    self.compile(branch);
                    jumps.push(self.hole());
                    self.program[split] = Inst::Split(split + 1, self.program.len());
                }
                let end = self.program.len();
                for jump in jumps {
                    self.program[jump] = Inst::Jump(end);
                }
            }
        }
    }

    /// Compiles a repetition: the times it has to be there, then the others, each with a way past it. @param repetition: it.
    fn compile_repetition(&mut self, repetition: &Repetition) {
        let Repetition { min, max, greedy, sub } = repetition;
        // @param body: where it goes on. @param end: where it is over.
        let split = |body, end| if *greedy { Inst::Split(body, end) } else { Inst::Split(end, body) };
        if !greedy {
            self.program.push(Inst::Enter);
            self.depth += 1;
        }
        for _ in 0..*min {
            self.compile(sub);
        }
        if let Some(max) = max {
            let holes: Vec<usize> = (*min..*max)
                .map(|_| {
                    let hole = self.hole();
                    self.compile(sub);
                    hole
                })
                .collect();
            let end = self.program.len();
            for hole in holes {
                self.program[hole] = split(hole + 1, end);
            }
        } else {
            let mark = self.marks;
            self.marks += 1;
            let start = self.hole();
            self.program.push(Inst::Mark(mark));
            self.compile(sub);
            self.program.push(Inst::Again(mark, start));
            self.program[start] = split(start + 1, self.program.len());
        }
        if !greedy {
            self.depth -= 1;
        }
    }

    /// A placeholder instruction, filled in once its targets are known.
    fn hole(&mut self) -> usize {
        self.program.push(Inst::Match);
        self.program.len() - 1
    }

    /// The match that starts at a place, if one does: where its groups start and end, group 0 first.
    /// @param hay: the text. @param start: the place. @param groups: whether the groups are wanted.
    pub(crate) fn at(&self, hay: &[u8], start: usize, groups: bool) -> Option<Vec<Option<usize>>> {
        let slots = vec![None; if groups { self.slots } else { 2 }];
        let mut ahead: [Vec<Way>; AHEAD] = Default::default();
        ahead[start % AHEAD].push(Way { at: 0, cost: None, slots, marks: vec![usize::MAX; self.marks] });
        let mut step = Step { best: None, ways: Vec::new(), seen: vec![(usize::MAX, None, 0); self.program.len()] };
        for place in start..=hay.len() {
            for way in std::mem::take(&mut ahead[place % AHEAD]) {
                self.follow(way, hay, place, &mut step);
            }
            for mut way in step.ways.drain(..) {
                let Inst::Take(taken, is_short) = &self.program[way.at] else { continue };
                let Some(length) = self.taken(taken, &hay[place..]) else { continue };
                if *is_short {
                    way.cost = Some(way.cost.unwrap_or(0) + length);
                    if step.best.as_ref().is_some_and(|best| best.is_cheaper(way.cost)) {
                        continue;
                    }
                }
                way.at += 1;
                ahead[(place + length) % AHEAD].push(way);
            }
            if ahead.iter().all(Vec::is_empty) {
                break;
            }
        }
        step.best.map(|mut best| {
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

    /// Follows a way through all that takes nothing, up to where it next takes a character or matches.
    /// @param way: it. @param hay: the text. @param place: where in the text it is. @param step: gets what came of it.
    fn follow(&self, way: Way, hay: &[u8], place: usize, step: &mut Step) {
        let mut left = vec![way];
        while let Some(mut way) = left.pop() {
            loop {
                let (seen_at, cost, n) = step.seen[way.at];
                let is_known = seen_at == place;
                if is_known && !way.is_cheaper(cost) {
                    break;
                }
                step.seen[way.at] = (place, way.cost, if is_known { n } else { step.ways.len() });
                match &self.program[way.at] {
                    Inst::Take(..) => {
                        if is_known {
                            step.ways[n] = way;
                        } else {
                            step.ways.push(way);
                        }
                        break;
                    }
                    Inst::Match => {
                        if !step.best.as_ref().is_some_and(|best| best.is_cheaper(way.cost)) {
                            way.slots[1] = Some(place);
                            step.best = Some(way);
                        }
                        break;
                    }
                    Inst::Look(look) if !self.looks.matches(*look, hay, place) => break,
                    Inst::Split(first, second) => {
                        left.push(Way { at: *second, ..way.clone() });
                        way.at = *first;
                    }
                    Inst::Jump(to) => way.at = *to,
                    Inst::Again(mark, to) if way.marks[*mark] != place => way.at = *to,
                    other => {
                        match other {
                            Inst::Save(slot) if *slot < way.slots.len() => way.slots[*slot] = Some(place),
                            Inst::Mark(mark) => way.marks[*mark] = place,
                            Inst::Enter => way.cost = way.cost.or(Some(0)),
                            _ => {}
                        }
                        way.at += 1;
                    }
                }
            }
        }
    }
}

/// What one place of the text has come to.
struct Step {
    /// The best match so far.
    best: Option<Way>,
    /// The ways that next take a character.
    ways: Vec<Way>,
    /// For each instruction the place where a way last came to it, with what cost, and its number in `ways`.
    seen: Vec<(usize, Option<usize>, usize)>,
}

/// Whether a pattern has a repetition that takes as little as it can. @param hir: the pattern.
fn has_short(hir: &Hir) -> bool {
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
            let parsed = parse_awk(pattern, false, Chars::Utf8).unwrap();
            let short = Shortest::of(&parsed.hir, parsed.groups as usize, parsed.chars).unwrap();
            assert_eq!(short.at(text.as_bytes(), 0, true).unwrap()[1], Some(want), "{pattern}");
        }
        assert!(Shortest::of(&parse_awk("a+b?", false, Chars::Utf8).unwrap().hir, 0, Chars::Utf8).is_none());
    }
}
