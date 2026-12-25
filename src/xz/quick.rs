//! Looks for matches at the quick levels with several threads, each at a stretch of the text. Which places are looked at depends on the symbols that are chosen, and these on the last distances, which a thread does not know where it starts. But after a few symbols it looks where whoever comes from the text's start does: that one, who writes, need not look again there.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::Scope;

use super::Level;
use super::coder::{BYTE, REPS, again};
use super::finder::{Lasts, Looks, Matches, Place, Search};
use super::optimum::Seen;

/// How much of the text a thread goes through at a time.
const STRETCH: usize = 1 << 15;

/// How many stretches may be under way for each thread.
const WAITING: usize = 3;

/// How far what is linked may be ahead of what is written. @param threads: how many there are.
pub(super) const fn ahead(threads: usize) -> usize {
    (WAITING * threads + 2) * STRETCH
}

/// Room for so many numbers, all 0, which takes no memory before it is used. @param count: how many.
fn room(count: usize) -> Box<[AtomicU64]> {
    let none = vec![0_u64; count].into_boxed_slice();
    // SAFETY: both kinds of number have the same size and values, and on the systems lajush is made for the same alignment.
    unsafe { Box::from_raw(Box::into_raw(none) as *mut [AtomicU64]) }
}

/// How far the threads are.
struct Work {
    /// Puts places into their lists, while no thread does.
    linker: Option<Lasts>,
    /// How many stretches are linked, and how many of them a thread took.
    linked: usize,
    taken: usize,
    /// The stretch that is written, and what the places have that were looked at in it and in those behind it.
    first: usize,
    done: VecDeque<Option<Vec<(usize, Place)>>>,
    is_over: bool,
}

/// A text that threads go through.
pub(super) struct Crew<'t> {
    pub(super) search: Search<'t>,
    nice: usize,
    /// For each place that is not written yet, the last ones with the same two bytes, and with the same three.
    few: Box<[AtomicU64]>,
    /// How many stretches the text has, and how many may be under way.
    count: usize,
    most: usize,
    work: Mutex<Work>,
    news: Condvar,
}

impl<'t> Crew<'t> {
    /// @param search: the text. @param level: how hard to look. @param threads: how many there will be.
    pub(super) fn new(search: Search<'t>, level: Level, threads: usize) -> Self {
        let work = Work { linker: Some(Lasts::of_all(level)), linked: 0, taken: 0, first: 0, done: VecDeque::new(), is_over: false };
        Self {
            search,
            nice: level.nice,
            few: room(ahead(threads).min(search.end)),
            count: search.end.div_ceil(STRETCH),
            most: WAITING * threads,
            work: Mutex::new(work),
            news: Condvar::new(),
        }
    }

    /// Starts the threads. @param threads: how many. @param scope: where they run. @returns what follows them, from the second byte on: the first is always one by itself.
    pub(super) fn start<'s>(&'t self, threads: usize, scope: &'s Scope<'s, 't>) -> Plan<'t> {
        for _ in 0..threads {
            scope.spawn(|| self.run());
        }
        Plan { linked: Linked { crew: self, next: 1, found: Matches::default() }, seen: Vec::new().into_iter(), until: 0 }
    }

    /// How far the threads are.
    fn work(&self) -> MutexGuard<'_, Work> {
        self.work.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What a thread does: it links the next stretch when few are left, or goes through one.
    fn run(&self) {
        let _tells = Ends(self);
        let mut work = self.work();
        while !work.is_over && work.taken < self.count {
            let is_wanted = work.linked < self.count.min(work.first + self.most) && work.linked < work.taken + 2;
            if is_wanted && let Some(mut linker) = work.linker.take() {
                let number = work.linked;
                drop(work);
                self.link(&mut linker, number);
                work = self.work();
                (work.linker, work.linked) = (Some(linker), number + 1);
                self.news.notify_all();
            } else if work.taken < work.linked {
                let number = work.taken;
                work.taken += 1;
                drop(work);
                let seen = self.go_through(number);
                work = self.work();
                let place = number - work.first;
                if work.done.len() <= place {
                    work.done.resize(place + 1, None);
                }
                work.done[place] = Some(seen);
                self.news.notify_all();
            } else {
                work = self.news.wait(work).unwrap_or_else(PoisonError::into_inner);
            }
        }
    }

    /// Where the links end that a stretch needs: for the last symbol that starts in it, the place behind it may be looked at. @param number: which stretch.
    fn linked_until(&self, number: usize) -> usize {
        ((number + 1) * STRETCH + 2).min(self.search.end)
    }

    /// Puts the places of a stretch into their lists. @param linker: does so. @param number: which stretch.
    fn link(&self, linker: &mut Lasts, number: usize) {
        let from = if number == 0 { 0 } else { self.linked_until(number - 1) };
        for at in from..self.linked_until(number) {
            if let Some(before) = linker.before(self.search, at) {
                self.few[at % self.few.len()].store(u64::from(before.three) << 32 | u64::from(before.two), Relaxed);
            }
        }
    }

    /// Chooses the symbols of a stretch, of which the text's first is a byte by itself. @param number: which stretch. @returns what the places have that were looked at for that.
    fn go_through(&self, number: usize) -> Vec<(usize, Place)> {
        let next = (number * STRETCH).max(1);
        let until = ((number + 1) * STRETCH).min(self.search.end);
        let mut notes = Notes { linked: Linked { crew: self, next, found: Matches::default() }, seen: Vec::with_capacity(STRETCH / 2) };
        let (mut seen, mut reps) = (Seen::default(), [0; REPS]);
        while notes.next() - seen.ahead < until {
            let symbol = seen.first_good(&mut notes, self.nice, reps);
            seen.ahead -= symbol.len;
            reps = match symbol.back {
                BYTE => reps,
                rep if (rep as usize) < REPS => again(reps, rep as usize),
                far => [far - REPS as u32, reps[0], reps[1], reps[2]],
            };
        }
        notes.seen
    }
}

/// Tells the others that a thread ended before its time, for they would wait for it.
struct Ends<'c>(&'c Crew<'c>);

impl Drop for Ends<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.work().is_over = true;
            self.0.news.notify_all();
        }
    }
}

/// Looks at the places that are linked.
struct Linked<'c> {
    crew: &'c Crew<'c>,
    next: usize,
    found: Matches,
}

impl Looks for Linked<'_> {
    fn text(&self) -> &[u8] {
        self.crew.search.text
    }

    fn end(&self) -> usize {
        self.crew.search.end
    }

    fn next(&self) -> usize {
        self.next
    }

    #[inline]
    fn look(&mut self) -> Place {
        let (at, few) = (self.next, &self.crew.few);
        let few = few[at % few.len()].load(Relaxed);
        self.next += 1;
        self.crew.search.look(at, (few as u32, (few >> 32) as u32), &mut self.found)
    }

    /// Passes over some places. @param count: how many.
    fn skip(&mut self, count: usize) {
        self.next += count;
    }
}

/// Notes what it finds.
struct Notes<'c> {
    linked: Linked<'c>,
    seen: Vec<(usize, Place)>,
}

impl Looks for Notes<'_> {
    fn text(&self) -> &[u8] {
        self.linked.text()
    }

    fn end(&self) -> usize {
        self.linked.end()
    }

    fn next(&self) -> usize {
        self.linked.next
    }

    #[inline]
    fn look(&mut self) -> Place {
        let place = self.linked.look();
        self.seen.push((self.linked.next - 1, place));
        place
    }

    /// Passes over some places. @param count: how many.
    fn skip(&mut self, count: usize) {
        self.linked.next += count;
    }
}

/// Tells of the places as the threads noted them, for whoever writes; what none of them looked at it sees to itself.
pub(super) struct Plan<'c> {
    linked: Linked<'c>,
    /// What is left of the notes of a stretch, and where that ends.
    seen: std::vec::IntoIter<(usize, Place)>,
    until: usize,
}

impl Plan<'_> {
    /// Waits for the notes of the next stretch.
    #[cold]
    fn turn(&mut self) {
        let crew = self.linked.crew;
        let mut work = crew.work();
        if self.until != 0 {
            work.done.pop_front();
            work.first += 1;
            crew.news.notify_all();
        }
        while !work.is_over && !matches!(work.done.front(), Some(Some(_))) {
            work = crew.news.wait(work).unwrap_or_else(PoisonError::into_inner);
        }
        self.seen = work.done.front_mut().and_then(Option::take).unwrap_or_default().into_iter();
        self.until += STRETCH;
    }
}

impl Looks for Plan<'_> {
    fn text(&self) -> &[u8] {
        self.linked.text()
    }

    fn end(&self) -> usize {
        self.linked.end()
    }

    fn next(&self) -> usize {
        self.linked.next
    }

    #[inline]
    fn look(&mut self) -> Place {
        let at = self.linked.next;
        while at >= self.until && at < self.end() {
            self.turn();
        }
        while let Some((noted, place)) = self.seen.as_slice().first().copied()
            && noted <= at
        {
            self.seen.next();
            if noted == at {
                self.linked.next += 1;
                return place;
            }
        }
        self.linked.look()
    }

    /// Passes over some places. @param count: how many.
    fn skip(&mut self, count: usize) {
        self.linked.next += count;
    }
}

impl Drop for Plan<'_> {
    fn drop(&mut self) {
        self.linked.crew.work().is_over = true;
        self.linked.crew.news.notify_all();
    }
}
