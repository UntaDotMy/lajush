//! The shells that commands run in: some are kept for the commands that come next.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// How long a command waits for a shell in use before it gets one more. To start a shell takes longer than most commands do; what runs longer mostly waits for something, and others run well beside it.
pub(crate) const PATIENCE: Duration = Duration::from_millis(10);

/// How many commands run at once before the next one waits a moment for one of them to end: one for each processor, but at least 4 and at most 16.
pub(crate) fn steady() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from).clamp(4, 16)
}

/// Shells of one kind.
pub(crate) struct Pool<S> {
    held: Mutex<Held<S>>,
    /// Told when a shell comes back.
    back: Condvar,
    /// How many are in use before the next command waits, and how many are kept.
    steady: usize,
}

struct Held<S> {
    idle: Vec<S>,
    lent: usize,
}

/// A shell in use. One that is not given back is gone, as after a panic.
pub(crate) struct Lent<'a, S> {
    pub(crate) shell: S,
    out: Out<'a, S>,
}

/// Counts a shell as in use.
struct Out<'a, S>(&'a Pool<S>);

impl<S> Pool<S> {
    /// @param first: the shells it starts with.
    pub(crate) fn new(first: Vec<S>) -> Self {
        Self { held: Mutex::new(Held { idle: first, lent: 0 }), back: Condvar::new(), steady: steady() }
    }

    fn held(&self) -> MutexGuard<'_, Held<S>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A shell for one command. Where [`steady`] of them are in use, it waits for one of those first. @param patience: how long. @param choose: takes one of those not in use. @param start: makes another.
    pub(crate) fn lend(&self, patience: Duration, choose: impl FnOnce(&mut Vec<S>) -> Option<S>, start: impl FnOnce() -> S) -> Lent<'_, S> {
        let mut held = self.held();
        if held.lent >= self.steady {
            // @param held: the shells.
            let is_waiting = |held: &mut Held<S>| held.idle.is_empty();
            held = self.back.wait_timeout_while(held, patience, is_waiting).unwrap_or_else(PoisonError::into_inner).0;
        }
        held.lent += 1;
        let kept = choose(&mut held.idle);
        drop(held);
        let out = Out(self);
        Lent { shell: kept.unwrap_or_else(start), out }
    }

    /// Takes a shell that is not in use, to end it.
    pub(crate) fn take_idle(&self) -> Option<S> {
        self.held().idle.pop()
    }
}

impl<S> Lent<'_, S> {
    /// Gives the shell back. @returns it where enough are kept: the caller ends it.
    pub(crate) fn give_back(self) -> Option<S> {
        let Self { shell, out } = self;
        let mut held = out.0.held();
        if held.idle.len() >= out.0.steady {
            return Some(shell);
        }
        held.idle.push(shell);
        None
    }
}

impl<S> Drop for Out<'_, S> {
    fn drop(&mut self) {
        self.0.held().lent -= 1;
        self.0.back.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::time::Instant;

    /// A pool of numbers, two of them in use before the next command waits.
    fn two() -> Pool<u32> {
        Pool { steady: 2, ..Pool::new(Vec::new()) }
    }

    /// Lends a number out of a pool, or the next new one. @param pool: it. @param made: how many were made.
    fn lend<'a>(pool: &'a Pool<u32>, made: &Cell<u32>) -> Lent<'a, u32> {
        pool.lend(PATIENCE, Vec::pop, || made.replace(made.get() + 1))
    }

    #[test]
    fn a_shell_is_used_again() {
        let (pool, made) = (two(), Cell::new(0));
        for _ in 0..5 {
            assert_eq!(lend(&pool, &made).give_back(), None);
        }
        assert_eq!(made.get(), 1);
    }

    /// The thread that gives it back may take longer to start on a busy machine than a command waits.
    #[test]
    fn one_that_comes_back_soon_is_waited_for() {
        let (pool, made) = (two(), Cell::new(0));
        let (first, _second) = (lend(&pool, &made), lend(&pool, &made));
        let third = std::thread::scope(|scope| {
            scope.spawn(|| first.give_back());
            pool.lend(Duration::from_secs(60), Vec::pop, || made.replace(made.get() + 1)).shell
        });
        assert_eq!((third, made.get()), (0, 2));
    }

    #[test]
    fn one_that_does_not_come_back_is_not_waited_for_long() {
        let (pool, made) = (two(), Cell::new(0));
        let mut out = vec![lend(&pool, &made), lend(&pool, &made)];
        let start = Instant::now();
        out.push(lend(&pool, &made));
        assert!(start.elapsed() >= PATIENCE);
        assert_eq!(out.pop().map(|lent| lent.shell), Some(2));
        let kept: Vec<_> = out.into_iter().map(Lent::give_back).collect();
        assert_eq!((kept, pool.held().lent), (vec![None, None], 0));
    }

    #[test]
    fn no_more_are_kept_than_are_in_use_at_once() {
        let (pool, made) = (two(), Cell::new(0));
        let out: Vec<_> = (0..4).map(|_| lend(&pool, &made)).collect();
        assert_eq!(out.into_iter().filter_map(Lent::give_back).collect::<Vec<_>>(), [2, 3]);
        assert_eq!((pool.take_idle(), pool.take_idle(), pool.take_idle()), (Some(1), Some(0), None));
    }

    #[test]
    fn one_lost_in_a_panic_is_not_counted() {
        let (pool, made) = (two(), Cell::new(0));
        let lost = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _lent = lend(&pool, &made);
            panic!("lost");
        }));
        assert!(lost.is_err());
        assert_eq!(pool.held().lent, 0);
        assert_eq!(pool.take_idle(), None);
    }
}
