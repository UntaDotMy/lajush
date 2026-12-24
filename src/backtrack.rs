//! A backtracking matcher for GNU patterns with back-references (`\1` to
//! `\9`), which no automaton can run: what a back-reference matches depends
//! on what its group matched. [`crate::gnu_regex`] marks each one in the
//! pattern (see [`crate::gnu_regex::backref_of`]); only patterns holding one
//! come here, every other pattern stays on regex-automata.
//!
//! POSIX asks for the leftmost match, and at that start the longest one, as
//! glibc gives. Each start is searched through every path, keeping the
//! first path (greedy, first alternative first) that reaches the farthest
//! end; its groups are the match's. The program is run with an explicit
//! stack, never by recursion, so a long line cannot overflow the thread's
//! stack. A loop whose body matched nothing stops, so `\(a*\)*` ends.

use regex_automata::util::look::{Look, LookMatcher};
use regex_syntax::hir::{Class, Hir, HirKind};

use crate::gnu_regex::{backref_of, compiling};
use crate::utf8::Chars;

/// One instruction.
enum Inst {
    /// These bytes, exactly.
    Bytes(Box<[u8]>),
    /// One character in one of these ranges (never a byte that starts no
    /// valid character).
    Chars(Box<[(char, char)]>),
    /// One byte in one of these ranges.
    ByteRanges(Box<[(u8, u8)]>),
    Look(Look),
    /// Try the first target, then the second.
    Split(usize, usize),
    Jump(usize),
    /// Record the position in a group's slot.
    Save(usize),
    /// Record the position where a loop's body starts.
    Mark(usize),
    /// Fail if the loop's body matched nothing since its [`Inst::Mark`].
    Progress(usize),
    /// What group N matched, again.
    Backref(usize),
    Match,
}

/// What to undo when a path fails.
enum Frame {
    /// Go on from here: the other side of a split.
    Resume(usize, usize),
    Slot(usize, Option<usize>),
    Mark(usize, usize),
}

/// A compiled pattern.
pub(crate) struct Backtrack {
    prog: Vec<Inst>,
    /// Two per group, group 0 (the whole match) included.
    slots: usize,
    marks: usize,
    ignore_case: bool,
    /// What a character is.
    chars: Chars,
    looks: LookMatcher,
}

/// A match's groups: start and end of each, group 0 first; `None` for a
/// group that took no part.
pub(crate) type Slots = Vec<Option<usize>>;

impl Backtrack {
    /// Compiles `hir`; with `ignore_case`, a back-reference matches its
    /// group's text in either case. @param hir: the pattern. @param ignore_case: that. @param chars: what a character is.
    pub(crate) fn new(hir: &Hir, ignore_case: bool, chars: Chars) -> Backtrack {
        let mut b = Backtrack { prog: Vec::new(), slots: 2, marks: 0, ignore_case, chars, looks: LookMatcher::new() };
        compiling(hir, || b.compile(hir));
        b.prog.push(Inst::Match);
        b
    }

    fn compile(&mut self, hir: &Hir) {
        match hir.kind() {
            HirKind::Empty => {}
            HirKind::Literal(lit) => self.prog.push(Inst::Bytes(lit.0.clone())),
            HirKind::Class(Class::Unicode(c)) => {
                self.prog.push(Inst::Chars(c.ranges().iter().map(|r| (r.start(), r.end())).collect()));
            }
            HirKind::Class(Class::Bytes(c)) => {
                self.prog.push(Inst::ByteRanges(c.ranges().iter().map(|r| (r.start(), r.end())).collect()));
            }
            // The two crates' assertions share one encoding.
            HirKind::Look(look) => self.prog.push(Inst::Look(Look::from_repr(look.as_repr()).expect("a known assertion"))),
            HirKind::Repetition(rep) => {
                for _ in 0..rep.min {
                    self.compile(&rep.sub);
                }
                match rep.max {
                    None => {
                        let mark = self.marks;
                        self.marks += 1;
                        let split = self.hole();
                        let body = self.prog.len();
                        self.prog.push(Inst::Mark(mark));
                        self.compile(&rep.sub);
                        self.prog.push(Inst::Progress(mark));
                        self.prog.push(Inst::Jump(split));
                        let end = self.prog.len();
                        self.prog[split] = split_for(rep.greedy, body, end);
                    }
                    Some(max) => {
                        let mut holes = Vec::new();
                        for _ in rep.min..max {
                            holes.push(self.hole());
                            self.compile(&rep.sub);
                        }
                        let end = self.prog.len();
                        for h in holes {
                            self.prog[h] = split_for(rep.greedy, h + 1, end);
                        }
                    }
                }
            }
            HirKind::Capture(cap) => match backref_of(cap) {
                Some(n) => self.prog.push(Inst::Backref(n as usize)),
                None => {
                    let slot = 2 * cap.index as usize;
                    self.slots = self.slots.max(slot + 2);
                    self.prog.push(Inst::Save(slot));
                    self.compile(&cap.sub);
                    self.prog.push(Inst::Save(slot + 1));
                }
            },
            HirKind::Concat(items) => items.iter().for_each(|h| self.compile(h)),
            HirKind::Alternation(branches) => {
                let mut jumps = Vec::new();
                for (i, branch) in branches.iter().enumerate() {
                    if i + 1 == branches.len() {
                        self.compile(branch);
                        break;
                    }
                    let split = self.hole();
                    self.compile(branch);
                    jumps.push(self.hole());
                    self.prog[split] = Inst::Split(split + 1, self.prog.len());
                }
                let end = self.prog.len();
                for j in jumps {
                    self.prog[j] = Inst::Jump(end);
                }
            }
        }
    }

    /// A placeholder instruction, filled in once its targets are known.
    fn hole(&mut self) -> usize {
        self.prog.push(Inst::Match);
        self.prog.len() - 1
    }

    /// The leftmost-longest match in `hay[..to]` that starts at `from` or
    /// later, with its groups. @param hay: the text. @param from: from which byte. @param to: up to which.
    pub(crate) fn search(&self, hay: &[u8], from: usize, to: usize) -> Option<Slots> {
        let hay = &hay[..to];
        let mut stack = Vec::new();
        let mut start = from;
        let first_only = matches!(self.prog.first(), Some(Inst::Look(Look::Start)));
        loop {
            if let Some(Inst::Bytes(lit)) = self.prog.first() {
                start += memchr::memmem::find(&hay[start.min(hay.len())..], lit)?;
            }
            if let Some(slots) = self.longest_at(hay, start, &mut stack) {
                return Some(slots);
            }
            if start >= hay.len() || first_only {
                return None;
            }
            start += self.chars.step(&hay[start..]).0;
        }
    }

    /// The longest match starting at `start`, with the groups of the first path that reaches its end.
    /// @param hay: the text; @param start: where the match starts; @param stack: room for the steps to come back to.
    fn longest_at(&self, hay: &[u8], start: usize, stack: &mut Vec<Frame>) -> Option<Slots> {
        let mut slots: Slots = vec![None; self.slots];
        let mut marks = vec![usize::MAX; self.marks];
        let mut best: Option<Slots> = None;
        stack.clear();
        let (mut pc, mut pos) = (0, start);
        loop {
            let ok = match &self.prog[pc] {
                Inst::Bytes(lit) => {
                    let ok = hay[pos..].starts_with(lit);
                    pos += if ok { lit.len() } else { 0 };
                    ok
                }
                Inst::Chars(ranges) => match (pos < hay.len()).then(|| self.chars.step(&hay[pos..])) {
                    Some((len, Some(c))) if in_ranges(ranges, c) => {
                        pos += len;
                        true
                    }
                    _ => false,
                },
                Inst::ByteRanges(ranges) => match hay.get(pos) {
                    Some(&b) if ranges.iter().any(|&(lo, hi)| lo <= b && b <= hi) => {
                        pos += 1;
                        true
                    }
                    _ => false,
                },
                Inst::Look(look) => self.looks.matches(*look, hay, pos),
                Inst::Split(first, second) => {
                    stack.push(Frame::Resume(*second, pos));
                    pc = *first;
                    continue;
                }
                Inst::Jump(to) => {
                    pc = *to;
                    continue;
                }
                Inst::Save(slot) => {
                    stack.push(Frame::Slot(*slot, slots[*slot]));
                    slots[*slot] = Some(pos);
                    true
                }
                Inst::Mark(mark) => {
                    stack.push(Frame::Mark(*mark, marks[*mark]));
                    marks[*mark] = pos;
                    true
                }
                Inst::Progress(mark) => pos != marks[*mark],
                Inst::Backref(n) => match (slots.get(2 * n).copied().flatten(), slots.get(2 * n + 1).copied().flatten()) {
                    (Some(s), Some(e)) => match self.repeat_len(hay, s, e, pos) {
                        Some(len) => {
                            pos += len;
                            true
                        }
                        None => false,
                    },
                    // A group that took no part matches nothing, as in glibc.
                    _ => false,
                },
                Inst::Match => {
                    if best.as_ref().is_none_or(|b| b[1].is_some_and(|end| pos > end)) {
                        let mut found = slots.clone();
                        (found[0], found[1]) = (Some(start), Some(pos));
                        best = Some(found);
                        if pos == hay.len() {
                            return best;
                        }
                    }
                    false
                }
            };
            if ok {
                pc += 1;
                continue;
            }
            loop {
                match stack.pop() {
                    None => return best,
                    Some(Frame::Slot(slot, old)) => slots[slot] = old,
                    Some(Frame::Mark(mark, old)) => marks[mark] = old,
                    Some(Frame::Resume(to, at)) => {
                        (pc, pos) = (to, at);
                        break;
                    }
                }
            }
        }
    }

    /// The length of `hay[s..e]` found again at `pos`, if it is there. @param hay: the text. @param s: where the first starts. @param e: where it ends. @param pos: where it is to be again.
    fn repeat_len(&self, hay: &[u8], s: usize, e: usize, pos: usize) -> Option<usize> {
        let (want, rest) = (&hay[s..e], &hay[pos..]);
        if !self.ignore_case {
            return rest.starts_with(want).then_some(want.len());
        }
        let (mut i, mut j) = (0, 0);
        while i < want.len() {
            if j >= rest.len() {
                return None;
            }
            let (a_len, a) = self.chars.step(&want[i..]);
            let (b_len, b) = self.chars.step(&rest[j..]);
            let same = match (a, b) {
                (Some(a), Some(b)) => a == b || a.to_lowercase().eq(b.to_lowercase()),
                _ => want[i..i + a_len] == rest[j..j + b_len],
            };
            if !same {
                return None;
            }
            (i, j) = (i + a_len, j + b_len);
        }
        Some(j)
    }
}

/// A loop's split: into the body first when greedy.
fn split_for(greedy: bool, body: usize, end: usize) -> Inst {
    if greedy { Inst::Split(body, end) } else { Inst::Split(end, body) }
}

fn in_ranges(ranges: &[(char, char)], c: char) -> bool {
    let i = ranges.partition_point(|&(_, hi)| hi < c);
    ranges.get(i).is_some_and(|&(lo, _)| lo <= c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gnu_regex::{Syntax, parse_sed};

    /// Where the groups of the first match are.
    /// @param pattern: an extended regular expression; @param icase: whether it takes no notice of case; @param hay: the text.
    fn find(pattern: &str, icase: bool, hay: &str) -> Option<Vec<Option<(usize, usize)>>> {
        let parsed = parse_sed(pattern, Syntax::Basic, icase, false, Chars::Utf8).unwrap();
        assert!(parsed.backrefs, "{pattern} holds a back-reference");
        let b = Backtrack::new(&parsed.hir, icase, Chars::Utf8);
        let slots = b.search(hay.as_bytes(), 0, hay.len())?;
        Some(
            (0..=parsed.groups as usize)
                .map(|g| slots.get(2 * g).copied().flatten().zip(slots.get(2 * g + 1).copied().flatten()))
                .collect(),
        )
    }

    #[test]
    fn leftmost_then_longest() {
        assert_eq!(find(r"\(.\)\1", false, "abccd"), Some(vec![Some((2, 4)), Some((2, 3))]));
        assert_eq!(find(r"\(a*\)\1", false, "aaaaa"), Some(vec![Some((0, 4)), Some((0, 2))]));
        assert_eq!(find(r"\(a\|ab\)\1", false, "abab"), Some(vec![Some((0, 4)), Some((0, 2))]));
        assert_eq!(find(r"x\(.\)\1", false, "xyxzz"), Some(vec![Some((2, 5)), Some((3, 4))]));
        assert_eq!(find(r"\(.\)\1", false, "abc"), None);
    }

    #[test]
    fn unset_groups_and_empty_loops() {
        assert_eq!(find(r"\(a\)*b\1", false, "b"), None);
        // A loop whose body matches nothing ends (no answer asserted: only
        // that the search comes back).
        let _ = find(r"\(a*\)*\1", false, "b");
    }

    #[test]
    fn case_and_characters() {
        assert_eq!(find(r"\(a\)\1", true, "xAa"), Some(vec![Some((1, 3)), Some((1, 2))]));
        assert_eq!(find(r"\(a\)\1", false, "xAa"), None);
        assert_eq!(find(r"\(.\)\1", false, "aéé"), Some(vec![Some((1, 5)), Some((1, 3))]));
    }

    #[test]
    fn long_lines_do_not_recurse() {
        let line = "a".repeat(200_000);
        assert_eq!(find(r"\(a*\)\1", false, &line), Some(vec![Some((0, 200_000)), Some((0, 100_000))]));
    }
}
