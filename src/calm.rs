//! Tells whether what a command left goes on working. The reply waits a moment for what that is about to write; a server that waits for calls or a `sleep` would only hold it up.

use std::time::{Duration, Instant};

/// For how long it has to have done next to nothing.
const CALM: Duration = Duration::from_millis(20);

/// The time between two looks at it.
pub(crate) const LOOK: Duration = Duration::from_millis(5);

/// So much later than asked for a look tells of a busy machine, on which what does nothing may only wait for its turn.
const LATE: Duration = Duration::from_millis(40);

/// The processor time that is next to nothing between two looks, a tenth of a millisecond: in nanoseconds, or in turns of the processor.
const LITTLE: u64 = if cfg!(windows) { 300_000 } else { 100_000 };

/// What the looks at it said so far.
#[derive(Default)]
pub(crate) struct Calm {
    /// The last look: when, and the processor time used by then.
    last: Option<(Instant, u64)>,
    /// Since when it has done next to nothing.
    since: Option<Instant>,
}

impl Calm {
    /// Has a look. @param programs: the programs that the command left; what goes on in this process is seen as well. @returns whether all of it has been calm for long enough.
    pub(crate) fn look(&mut self, programs: &[u32]) -> bool {
        let others = programs.iter().filter_map(|&pid| crate::job::time_used(pid));
        self.told(Instant::now(), others.fold(crate::job::time_used_beside(), u64::wrapping_add))
    }

    /// Takes what a look said. @param now: when it was. @param used: the processor time used by then.
    fn told(&mut self, now: Instant, used: u64) -> bool {
        let last = self.last.replace((now, used));
        let is_calm = last.is_some_and(|(then, before)| now - then < LATE && used.abs_diff(before) <= LITTLE);
        let since = self.since.filter(|_| is_calm).or(last.filter(|_| is_calm).map(|(then, _)| then));
        self.since = since;
        since.is_some_and(|since| now - since >= CALM)
    }
}

#[cfg(test)]
mod tests {
    use super::{CALM, Calm, LATE, LITTLE, LOOK};
    use std::time::{Duration, Instant};

    /// The look at which it is found to be calm. @param used: the processor time used between two looks, in turn. @param every: the time between them.
    fn found(used: &[u64], every: Duration) -> Option<usize> {
        let (mut calm, mut now, mut total) = (Calm::default(), Instant::now(), 0);
        used.iter().position(|used| {
            now += every;
            total += used;
            calm.told(now, total)
        })
    }

    #[test]
    fn what_does_nothing_is_calm_once_it_has_done_so_for_a_while() {
        let looks = CALM.div_duration_f64(LOOK) as usize;
        assert_eq!(found(&[0; 9], LOOK), Some(looks));
        assert_eq!(found(&[LITTLE; 9], LOOK), Some(looks));
        assert_eq!(found(&[0, 0, LITTLE + 1, 0, 0, 0, 0, 0, 0], LOOK), Some(looks + 2));
        assert_eq!(found(&[LITTLE + 1; 99], LOOK), None);
        assert_eq!(found(&[0; 99], LATE), None);
    }

    /// The thread that looks does not count, but others of this process do.
    #[test]
    fn a_thread_that_works_is_seen() {
        let done = std::sync::atomic::AtomicBool::new(false);
        let begun = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            });
            let mut calm = Calm::default();
            while begun.elapsed() < CALM * 3 {
                assert!(!calm.look(&[]));
                std::thread::sleep(LOOK);
            }
            done.store(true, std::sync::atomic::Ordering::Relaxed);
        });
    }
}
