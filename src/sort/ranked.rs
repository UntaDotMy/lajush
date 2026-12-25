//! Sorting lines by the ranks of what they are compared by: numbers beside each other in memory, where the lines lie all over the input.
//! Lines of the same rank are ranked again by what comes next.

use std::cmp::Ordering;

use super::{Key, Order, compare_key, key_text, rank, rank_of};
use crate::stop::{Here, Turns, caught, check as check_stop};

/// How many lines of the same rank are compared rather than ranked again.
const FEW: usize = 8;
/// How much of a text its rank holds.
const HELD: usize = 15;
/// How many lines are brought near before their turn.
const AHEAD: usize = 16;

/// Has the processor bring the start of a line near, which is to be read soon. @param line: the line.
#[inline]
pub(super) fn fetch(line: &[u8]) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: every such processor has the instruction, which reads nothing that the program sees.
    unsafe {
        std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(line.as_ptr().cast());
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the instruction changes nothing, and any address will do.
    unsafe {
        std::arch::asm!("prfm pldl1keep, [{0}]", in(reg) line.as_ptr(), options(readonly, nostack, preserves_flags));
    }
}

/// A line and the rank of what it is compared by first, the other way round where the order is.
pub(super) struct Ranked<'a> {
    rank: u128,
    pub(super) line: &'a [u8],
}

impl<'a> Ranked<'a> {
    /// @param line: a line, not ranked yet.
    pub(super) const fn new(line: &'a [u8]) -> Self {
        Self { rank: 0, line }
    }
}

/// What lines are compared by next: one of the keys, or the whole line behind the last of them; and how much of it, if it is text, is known to be the same.
#[derive(Clone, Copy)]
struct Stage {
    key: usize,
    skip: usize,
}

/// Lines that all before a stage left the same.
type Open<'l, 'a> = (&'l mut [Ranked<'a>], Stage);

impl Order {
    /// @param stage: a stage. @returns whether it compares text as it is.
    fn is_plain(&self, stage: Stage) -> bool {
        self.keys.get(stage.key).is_none_or(|key| key.is_text() && !key.alters())
    }

    /// @param stage: a stage. @returns whether it compares text.
    fn is_text(&self, stage: Stage) -> bool {
        self.keys.get(stage.key).is_none_or(Key::is_text)
    }

    /// @param line: a line. @param stage: a stage. @returns what is compared there.
    fn text<'a>(&self, line: &'a [u8], stage: Stage) -> &'a [u8] {
        self.keys.get(stage.key).map_or(line, |key| key_text(line, key, self.tab))
    }

    /// What turns the ranks of a stage round. @param stage: the stage.
    fn turned(&self, stage: Stage) -> u128 {
        if self.keys.get(stage.key).map_or(self.reverse, |key| key.reverse) { u128::MAX } else { 0 }
    }

    /// @param line: a line. @param stage: what it is ranked by.
    fn rank(&self, line: &[u8], stage: Stage) -> u128 {
        let rank = match self.keys.get(stage.key) {
            Some(key) => rank_of(self.text(line, stage), key, &self.seed, stage.skip),
            None => rank::text(&line[stage.skip..]),
        };
        rank ^ self.turned(stage)
    }

    /// The stage behind one that left lines the same, if anything else is compared. @param stage: that one.
    fn after(&self, stage: Stage) -> Option<Stage> {
        let key = stage.key + 1;
        let is_over = key > self.keys.len() || key == self.keys.len() && (self.unique || self.stable);
        (!is_over).then_some(Stage { key, skip: 0 })
    }

    /// How much of what a stage compares is the same in all lines. @param lines: some lines. @param stage: a stage that [`Order::is_plain`].
    fn shared(&self, lines: &[Ranked], stage: Stage) -> usize {
        let Some(first) = lines.first() else { return stage.skip };
        let mut same = self.text(first.line, stage);
        for line in coming(lines) {
            let other = self.text(line, stage);
            if !other.starts_with(same) {
                same = &same[..same.iter().zip(other).take_while(|(a, b)| a == b).count()];
                if same.len() <= stage.skip {
                    break;
                }
            }
        }
        same.len().max(stage.skip)
    }

    /// @param a: a line. @param b: another of the same rank. @returns how [`Order::compare`] has them.
    #[inline(never)]
    fn compare_same(&self, a: &[u8], b: &[u8]) -> Ordering {
        self.last_resort(self.keycompare(&self.keys, a, b), a, b)
    }

    /// [`Order::compare`] by rank first. @param a: a line. @param b: another.
    pub(super) fn compare_ranked(&self, a: &Ranked, b: &Ranked) -> Ordering {
        a.rank.cmp(&b.rank).then_with(|| self.compare_same(a.line, b.line))
    }

    /// [`Order::compare`] for lines that all before a stage left the same. @param a: a line. @param b: another. @param stage: the stage.
    fn compare_from(&self, a: &[u8], b: &[u8], stage: Stage) -> Ordering {
        if let Some(keys) = self.keys.get(stage.key..).filter(|keys| !keys.is_empty()) {
            return self.last_resort(self.keycompare(keys, a, b), a, b);
        }
        let diff = a[stage.skip..].cmp(&b[stage.skip..]);
        if self.reverse { diff.reverse() } else { diff }
    }

    /// Ranks lines, and puts them in the order of their ranks. @param lines: the lines. @param stage: what to rank them by.
    fn put(&self, lines: &mut [Ranked], stage: Stage) {
        self.rank_all(lines, stage);
        by_rank(lines);
    }

    /// @param lines: some lines. @param stage: what to rank them by.
    fn rank_all(&self, lines: &mut [Ranked], stage: Stage) {
        for at in 0..lines.len() {
            if let Some(later) = lines.get(at + AHEAD) {
                fetch(later.line);
            }
            lines[at].rank = self.rank(lines[at].line, stage);
        }
    }

    /// Sorts lines that a stage has in order by all behind it. @param lines: the lines. @param stage: what they are ranked by.
    fn settle(&self, lines: &mut [Ranked], stage: Stage) {
        let mut open = Vec::new();
        self.go_on(lines, stage, &mut open);
        while let Some((lines, mut stage)) = open.pop() {
            check_stop();
            if self.is_plain(stage) {
                stage.skip = self.shared(lines, stage);
            }
            self.put(lines, stage);
            self.go_on(lines, stage, &mut open);
        }
    }

    /// Sorts what a stage left the same, where that is few lines, and sees what is left to do for others. @param lines: the lines, in the order of their ranks. @param stage: what they are ranked by. @param open: gets those that are not done.
    fn go_on<'l, 'a>(&self, lines: &'l mut [Ranked<'a>], stage: Stage, open: &mut Vec<Open<'l, 'a>>) {
        for run in lines.chunk_by_mut(|a, b| a.rank == b.rank).filter(|run| run.len() > 1) {
            let Some(next) = self.next(run, stage) else { continue };
            if run.len() <= FEW {
                run.sort_by(|a, b| self.compare_from(a.line, b.line, next));
            } else if next.key == stage.key && !self.is_text(stage) {
                open.extend(self.compared(run, stage));
            } else {
                open.push((run, next));
            }
        }
    }

    /// What lines are to be compared by that a stage left the same, if there is anything. @param run: the lines. @param stage: what they are ranked by.
    fn next(&self, run: &[Ranked], stage: Stage) -> Option<Stage> {
        let is_settled = (run[0].rank ^ self.turned(stage)) & 1 == 0;
        if is_settled { self.after(stage) } else { Some(Stage { skip: if self.is_text(stage) { stage.skip + HELD } else { 0 }, ..stage }) }
    }

    /// Sorts lines by a key of which a rank does not hold all, and which is no text. @param run: the lines. @param stage: the stage of the key. @returns those that it leaves the same, if anything else is compared.
    fn compared<'l, 'a>(&self, run: &'l mut [Ranked<'a>], stage: Stage) -> Vec<Open<'l, 'a>> {
        let key = &self.keys[stage.key];
        // @param a: a line. @param b: another. @returns how the key has them.
        let compare = |a: &Ranked, b: &Ranked| {
            let diff = compare_key(self.text(a.line, stage), self.text(b.line, stage), key, &self.seed);
            if key.reverse { diff.reverse() } else { diff }
        };
        let mut turns = Turns::default();
        run.sort_by(|a, b| {
            turns.next();
            compare(a, b)
        });
        let Some(after) = self.after(stage) else { return Vec::new() };
        let same = run.chunk_by_mut(|a, b| compare(a, b) == Ordering::Equal);
        same.filter(|run| run.len() > 1).map(|run| (run, after)).collect()
    }

    /// Ranks and sorts lines. Those in order, or in the opposite order, are seen to be before they are shared out: parts cannot tell.
    /// @param lines: the lines, not ranked yet. @param threads: how many to use. @param here: what this thread does.
    pub(super) fn sort(&self, lines: &mut [Ranked], threads: usize, here: &Here) {
        let mut stage = Stage { key: 0, skip: 0 };
        if self.keys.is_empty() {
            stage.skip = self.shared(lines, stage);
        }
        share_out(lines, threads, here, &|lines: &mut [Ranked]| self.rank_all(lines, stage), &|_| ());
        if lines.is_sorted_by(|a, b| self.compare_ranked(a, b) != Ordering::Greater) {
            return;
        }
        if lines.is_sorted_by(|a, b| self.compare_ranked(a, b) == Ordering::Greater) {
            return lines.reverse();
        }
        share_out(lines, threads, here, &by_rank, &by_rank);
        self.settle_together(lines, stage, threads, here);
    }

    /// [`Order::settle`] with threads: each has lines of its own ranks, and those of one rank that are too many for that are shared out again.
    /// @param lines: the lines, in the order of their ranks. @param stage: what they are ranked by. @param threads: how many to use. @param here: what this thread does.
    fn settle_together(&self, lines: &mut [Ranked], stage: Stage, threads: usize, here: &Here) {
        if threads < 2 {
            return self.settle(lines, stage);
        }
        let share = lines.len().div_ceil(threads);
        let (mut parts, mut many) = (Vec::new(), Vec::new());
        let mut rest = lines;
        while !rest.is_empty() {
            let rank = rest[share.min(rest.len()) - 1].rank;
            let from = rest.partition_point(|line| line.rank < rank);
            let to = rest.partition_point(|line| line.rank <= rank);
            let is_many = to - from > share;
            let (part, others) = std::mem::take(&mut rest).split_at_mut(if is_many { from } else { to });
            parts.push(part);
            rest = others;
            if is_many {
                let (same, others) = std::mem::take(&mut rest).split_at_mut(to - from);
                many.push(same);
                rest = others;
            }
        }
        std::thread::scope(|scope| {
            for part in parts.into_iter().filter(|part| part.len() > 1) {
                scope.spawn(move || {
                    let _before = here.clone().enter();
                    caught(|| self.settle(part, stage))
                });
            }
        });
        check_stop();
        for same in many {
            let Some(mut next) = self.next(same, stage) else { continue };
            if next.key == stage.key && !self.is_text(stage) {
                self.compared(same, stage).into_iter().for_each(|(same, next)| self.again(same, next, threads, here));
                continue;
            }
            if self.is_plain(next) {
                next.skip = self.shared(same, next);
            }
            self.again(same, next, threads, here);
        }
    }

    /// Sorts lines that all before a stage left the same. @param lines: the lines. @param stage: the stage. @param threads: how many to use. @param here: what this thread does.
    fn again(&self, lines: &mut [Ranked], stage: Stage, threads: usize, here: &Here) {
        share_out(lines, threads, here, &|lines: &mut [Ranked]| self.put(lines, stage), &by_rank);
        self.settle_together(lines, stage, threads, here);
    }
}

/// The lines one after another, each brought near before its turn. @param lines: some lines.
fn coming<'l, 'a>(lines: &'l [Ranked<'a>]) -> impl Iterator<Item = &'a [u8]> + use<'l, 'a> {
    lines.iter().enumerate().map(|(at, line)| {
        if let Some(later) = lines.get(at + AHEAD) {
            fetch(later.line);
        }
        line.line
    })
}

/// Sorts lines by nothing but their ranks; those of the same rank stay as they come. @param lines: the lines.
fn by_rank(lines: &mut [Ranked]) {
    let mut turns = Turns::default();
    lines.sort_by(|a, b| {
        turns.next();
        a.rank.cmp(&b.rank)
    });
}

/// Works on lines in as many parts at the same time as there are threads. @param lines: the lines. @param threads: how many to use.
/// @param here: what this thread does. @param part: the work on each part. @param join: the work on two parts that are done, together.
fn share_out<'a>(
    lines: &mut [Ranked<'a>],
    threads: usize,
    here: &Here,
    part: &(impl Fn(&mut [Ranked<'a>]) + Sync),
    join: &(impl Fn(&mut [Ranked<'a>]) + Sync),
) {
    if threads < 2 {
        return part(lines);
    }
    let (left, right) = lines.split_at_mut(lines.len() / threads * (threads / 2));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let _before = here.clone().enter();
            caught(|| share_out(left, threads / 2, here, part, join))
        });
        share_out(right, threads - threads / 2, here, part, join);
    });
    check_stop();
    join(lines);
}
