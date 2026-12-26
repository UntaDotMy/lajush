//! Threads that help with what one command does, and stay a while for the next: to start one takes longer than many a search.

use std::any::Any;
use std::cell::{Cell, OnceCell};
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

/// How long the system lets threads run at a time, which Linux can be told since 6.12.
#[cfg(target_os = "linux")]
mod slice {
    /// `struct sched_attr` of the system, as it was at first; it takes this size too.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(super) struct Slice {
        size: u32,
        policy: u32,
        flags: u64,
        nice: i32,
        priority: u32,
        runtime: u64,
        deadline: u64,
        period: u64,
    }

    const SIZE: u32 = size_of::<Slice>() as u32;

    impl Slice {
        /// What is left of the time when nobody else wants any.
        pub(super) fn rest() -> Self {
            Self { size: SIZE, policy: libc::SCHED_IDLE.cast_unsigned(), ..Self::default() }
        }

        /// That of this thread; nothing where the system gives none, or by other rules than usual.
        pub(super) fn own() -> Option<Self> {
            let mut own = Self::default();
            // SAFETY: the system writes so many bytes at most, which are there.
            let done = unsafe { libc::syscall(libc::SYS_sched_getattr, 0, &raw mut own, SIZE, 0) };
            (done == 0 && own.policy == libc::SCHED_OTHER.cast_unsigned() && own.runtime > 0).then_some(own)
        }

        /// One that is several times as long as is usual; nothing for one that is already, as of a thread that such a one started. The system's own are of 3 ms at most.
        pub(super) fn longer(self) -> Option<Self> {
            const LONG: u64 = 20_000_000;
            (self.runtime < LONG).then_some(Self { runtime: LONG, ..self })
        }

        /// Gives it to this thread.
        pub(super) fn set(&self) {
            // SAFETY: the system only reads it.
            unsafe { libc::syscall(libc::SYS_sched_setattr, 0, std::ptr::from_ref(self), 0) };
        }
    }
}

/// Has this thread give way to all others until its end: for work that nobody waits for. Whoever is not root cannot take that back on Linux.
pub(crate) fn step_back() {
    #[cfg(target_os = "linux")]
    slice::Slice::rest().set();
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
        // SAFETY: it takes a word for the calling thread, and a number.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
    }
}

/// While this is there, a thread of others that wakes up runs at once, also where this one has the processor: who reads the first results of a search would wait for up to 3 ms otherwise, with every processor taken by those who search.
/// The system has whoever may run for a shorter time go first. Windows does so by itself.
pub(crate) struct Polite {
    #[cfg(target_os = "linux")]
    before: Option<slice::Slice>,
}

impl Polite {
    pub(crate) fn new() -> Self {
        #[cfg(target_os = "linux")]
        {
            let own = slice::Slice::own();
            let longer = own.and_then(slice::Slice::longer);
            if let Some(longer) = longer {
                longer.set();
            }
            Self { before: longer.and(own) }
        }
        #[cfg(not(target_os = "linux"))]
        Self {}
    }
}

#[cfg(target_os = "linux")]
impl Drop for Polite {
    fn drop(&mut self) {
        if let Some(before) = self.before {
            before.set();
        }
    }
}

/// Calls helpers to the work of one command.
pub(crate) struct Call<'a> {
    work: &'a (dyn Fn() + Sync),
    crew: Arc<Crew>,
    /// This thread shares the processors with them.
    polite: OnceCell<Polite>,
}

/// Does something that others can help with. @param work: what each helper does, until nothing of it is left. @param main: what this thread does itself, and may call helpers in. @returns what that gives, once every helper is done.
pub(crate) fn with<T>(work: &(dyn Fn() + Sync), main: impl FnOnce(&Call<'_>) -> T) -> T {
    let call = Call { work, crew: Arc::default(), polite: OnceCell::new() };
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

/// Waits for the helpers of a command, however it ends, but not for those who have not begun.
struct Waiting<'a>(&'a Arc<Crew>);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if held(&self.0.state).count == 0 {
            return;
        }
        let mut rest = held(&HELPERS.rest);
        let before = rest.work.len();
        rest.work.retain(|part| !Arc::ptr_eq(&part.crew, self.0));
        let spared = before - rest.work.len();
        HELPERS.are_done(rest, spared);
        let mut state = held(&self.0.state);
        state.count -= spared;
        while state.count > 0 {
            state = self.0.is_back.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Call<'_> {
    /// Has more threads do the work. @param count: how many. @returns false where the system has no more threads.
    /// Only the first is woken here, and wakes the next: woken at once, the system often has two of them share a processor while another has nothing to do.
    pub(crate) fn help(&self, count: usize) -> bool {
        // SAFETY: only the lifetime changes: `with` does not return before every part is done.
        let work = unsafe { std::mem::transmute::<*const (dyn Fn() + Sync + '_), *const (dyn Fn() + Sync + 'static)>(self.work) };
        if count > 0 {
            self.polite.get_or_init(Polite::new);
        }
        held(&self.crew.state).count += count;
        let mut rest = held(&HELPERS.rest);
        rest.busy += count;
        let waiting = count.min(rest.idle.saturating_sub(rest.work.len()));
        rest.work.extend((0..waiting).map(|_| Part { work, crew: Arc::clone(&self.crew) }));
        drop(rest);
        if waiting > 0 {
            HELPERS.arrived.notify_one();
        }
        for number in waiting..count {
            let part = Part { work, crew: Arc::clone(&self.crew) };
            let begin = move || {
                #[cfg(unix)]
                crate::os_signals::leave_to_first();
                part.first();
            };
            if thread::Builder::new().name("lajush-helper".into()).spawn(begin).is_err() {
                held(&self.crew.state).count -= count - number;
                HELPERS.are_done(held(&HELPERS.rest), count - number);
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
        let _polite = Polite::new();
        let mut next = Some(self);
        while let Some(part) = next {
            part.go();
            if let Some(work) = AFTERWARDS.take() {
                work();
            }
            HELPERS.are_done(held(&HELPERS.rest), 1);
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
    /// The next part, if one comes in time. If more wait, others are woken for them: one for few, so that each finds a processor of its own.
    fn next(&self) -> Option<Part> {
        let mut rest = held(&self.rest);
        rest.idle += 1;
        rest = self.arrived.wait_timeout_while(rest, STAY, |rest| rest.work.is_empty()).unwrap_or_else(PoisonError::into_inner).0;
        rest.idle -= 1;
        let part = rest.work.pop_front();
        let more = rest.work.len().div_ceil(4).min(rest.idle);
        drop(rest);
        (0..more).for_each(|_| self.arrived.notify_one());
        part
    }

    /// Counts parts as done, with all there was to do. @param rest: what is known of all. @param count: how many.
    fn are_done(&self, mut rest: MutexGuard<'_, Rest>, count: usize) {
        rest.busy -= count;
        let is_all = count > 0 && rest.busy == 0;
        drop(rest);
        if is_all {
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

    /// Waits until so many have begun: who has not when the command is done, is not waited for. @param begun: counts them. @param count: how many.
    fn until(begun: &AtomicUsize, count: usize) {
        while begun.load(Relaxed) < count {
            thread::yield_now();
        }
    }

    #[test]
    fn who_has_not_begun_is_not_waited_for() {
        for _ in 0..2_000 {
            let done = AtomicUsize::new(0);
            let work = || {
                done.fetch_add(1, Relaxed);
            };
            with(&work, |call| assert!(call.help(3)));
            assert!(done.into_inner() <= 3);
        }
        settle(Duration::from_secs(10));
    }

    #[test]
    fn a_failure_of_a_helper_is_that_of_the_command() {
        let (main, begun) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let work = || {
            begun.fetch_add(1, Relaxed);
            resume_unwind(Box::new("told"));
        };
        let failed = catch_unwind(AssertUnwindSafe(|| {
            with(&work, |call| {
                call.help(3);
                main.fetch_add(1, Relaxed);
                until(&begun, 3);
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
        let begun = AtomicUsize::new(0);
        let work = || {
            assert!(afterwards(count));
            begun.fetch_add(1, Relaxed);
        };
        with(&work, |call| {
            assert!(call.help(2));
            until(&begun, 2);
        });
        settle(Duration::from_secs(10));
        assert_eq!(DONE.load(Relaxed), 2);
    }
}
