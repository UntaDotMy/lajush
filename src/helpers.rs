//! Threads that help with what one command does, and stay a while for the next: to start one takes longer than many a search.

use std::any::Any;
use std::cell::Cell;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

/// How long a helper with nothing to do stays.
const STAY: Duration = Duration::from_secs(10);

/// The helpers of this process.
static HELPERS: Helpers =
    Helpers { rest: Mutex::new(Rest { work: VecDeque::new(), idle: 0, busy: 0 }), arrived: Condvar::new(), done: Condvar::new() };

thread_local! {
    /// Whether this thread is a helper, and what it does once its part is done and nobody waits for it any more.
    static IS_HELPER: Cell<bool> = const { Cell::new(false) };
    static AFTERWARDS: Cell<Option<fn()>> = const { Cell::new(None) };
}

struct Helpers {
    rest: Mutex<Rest>,
    arrived: Condvar,
    done: Condvar,
}

/// What is to be done, and who is there for it.
struct Rest {
    work: VecDeque<Part>,
    idle: usize,
    busy: usize,
}

/// A part of what a command does. Whoever gave it waits until it is done, so what it points to stays.
struct Part {
    work: *const (dyn Fn() + Sync),
    crew: Arc<Crew>,
}

// SAFETY: the work may be done by any thread, as it is `Sync`, and is there until the crew is told that the part is done.
unsafe impl Send for Part {}

/// Those who help one command.
#[derive(Default)]
struct Crew {
    state: Mutex<Out>,
    is_back: Condvar,
}

/// How many of them are out, and what one of them failed with.
#[derive(Default)]
struct Out {
    count: usize,
    failed: Option<Box<dyn Any + Send>>,
}

/// @param lock: any of the locks here; what a thread that failed left is whole.
fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Calls helpers to the work of one command.
pub(crate) struct Call<'a> {
    work: &'a (dyn Fn() + Sync),
    crew: Arc<Crew>,
}

/// Does something that others can help with. @param work: what each helper does, until nothing of it is left. @param main: what this thread does itself, and may call helpers in. @returns what that gives, once every helper is done.
pub(crate) fn with<T>(work: &(dyn Fn() + Sync), main: impl FnOnce(&Call<'_>) -> T) -> T {
    let call = Call { work, crew: Arc::default() };
    let done = {
        let _waiting = Waiting(&call.crew);
        main(&call)
    };
    let failed = held(&call.crew.state).failed.take();
    match failed {
        Some(panic) => resume_unwind(panic),
        None => done,
    }
}

/// Waits for the helpers of a command, however it ends.
struct Waiting<'a>(&'a Crew);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut state = held(&self.0.state);
        while state.count > 0 {
            state = self.0.is_back.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Call<'_> {
    /// Has more threads do the work. @param count: how many. @returns false where the system has no more threads.
    pub(crate) fn help(&self, count: usize) -> bool {
        // SAFETY: only the lifetime changes: `with` does not return before every part is done.
        let work = unsafe { std::mem::transmute::<*const (dyn Fn() + Sync + '_), *const (dyn Fn() + Sync + 'static)>(self.work) };
        for _ in 0..count {
            held(&self.crew.state).count += 1;
            let part = Part { work, crew: Arc::clone(&self.crew) };
            let mut rest = held(&HELPERS.rest);
            rest.busy += 1;
            if rest.idle > rest.work.len() {
                rest.work.push_back(part);
                drop(rest);
                HELPERS.arrived.notify_one();
                continue;
            }
            drop(rest);
            if thread::Builder::new().name("lajush-helper".into()).spawn(move || part.first()).is_err() {
                held(&self.crew.state).count -= 1;
                HELPERS.is_done();
                return false;
            }
        }
        true
    }
}

impl Part {
    /// Does this, and then whatever else comes, until nothing does for as long as [`STAY`].
    fn first(self) {
        IS_HELPER.set(true);
        let mut next = Some(self);
        while let Some(part) = next {
            part.go();
            if let Some(work) = AFTERWARDS.take() {
                crate::laps::time(9, work);
            }
            HELPERS.is_done();
            next = HELPERS.next();
        }
    }

    /// Does this part, and says so.
    fn go(self) {
        // SAFETY: whoever gave the part waits for the word below.
        let done = catch_unwind(AssertUnwindSafe(|| unsafe { (*self.work)() }));
        let mut state = held(&self.crew.state);
        state.count -= 1;
        if let Err(panic) = done {
            state.failed.get_or_insert(panic);
        }
        if state.count == 0 {
            self.crew.is_back.notify_one();
        }
    }
}

impl Helpers {
    /// The next part, if one comes in time.
    fn next(&self) -> Option<Part> {
        let mut rest = held(&self.rest);
        rest.idle += 1;
        rest = self.arrived.wait_timeout_while(rest, STAY, |rest| rest.work.is_empty()).unwrap_or_else(PoisonError::into_inner).0;
        rest.idle -= 1;
        rest.work.pop_front()
    }

    /// Counts a helper as done with all it had to do.
    fn is_done(&self) {
        let mut rest = held(&self.rest);
        rest.busy -= 1;
        if rest.busy == 0 {
            self.done.notify_all();
        }
    }
}

/// Has a helper do something once its part is done, when nobody waits for it any more. @param work: that. @returns false for a thread that is no helper, which does not.
#[cfg_attr(not(windows), allow(dead_code, reason = "only Windows' files are closed so late"))]
pub(crate) fn afterwards(work: fn()) -> bool {
    let is_helper = IS_HELPER.get();
    if is_helper {
        AFTERWARDS.set(Some(work));
    }
    is_helper
}

/// Waits until no helper has anything left to do. @param most: for so long at most.
#[cfg_attr(not(windows), allow(dead_code, reason = "elsewhere a process need not wait for that"))]
pub(crate) fn settle(most: Duration) {
    drop(HELPERS.done.wait_timeout_while(held(&HELPERS.rest), most, |rest| rest.busy > 0));
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    use super::*;

    #[test]
    fn helpers_do_the_work_together_and_stay() {
        for turn in 0..200 {
            let (left, done) = (AtomicUsize::new(1_000), AtomicUsize::new(0));
            let work = || {
                while left.try_update(Relaxed, Relaxed, |left| left.checked_sub(1)).is_ok() {
                    done.fetch_add(1, Relaxed);
                }
            };
            let main = with(&work, |call| {
                assert!(call.help(turn % 5));
                work();
                turn
            });
            assert_eq!((main, done.into_inner()), (turn, 1_000));
        }
    }

    #[test]
    fn a_failure_of_a_helper_is_that_of_the_command() {
        let main = AtomicUsize::new(0);
        let failed = catch_unwind(AssertUnwindSafe(|| {
            with(&|| resume_unwind(Box::new("told")), |call| {
                call.help(3);
                main.fetch_add(1, Relaxed);
            });
        }));
        assert_eq!(failed.unwrap_err().downcast_ref(), Some(&"told"));
        assert_eq!(main.into_inner(), 1);
    }

    #[test]
    fn what_is_left_for_afterwards_is_done_by_helpers_only() {
        static DONE: AtomicUsize = AtomicUsize::new(0);
        /// Counts itself.
        fn count() {
            DONE.fetch_add(1, Relaxed);
        }
        assert!(!afterwards(count));
        with(&|| assert!(afterwards(count)), |call| assert!(call.help(2)));
        settle(Duration::from_secs(10));
        assert_eq!(DONE.load(Relaxed), 2);
    }
}
