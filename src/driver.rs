//! The runtime of a shell that a process is there for. Waiting takes a thread that sees to input, output and times, and that one starts only once there is something to wait for: most short commands are over before.

use std::future::{pending, poll_fn};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::JoinHandle;
use std::time::Duration;

use tokio::runtime::{Builder, Runtime};
use tokio::sync::{Notify, oneshot};

/// How often a shell may ask for its next turn at once before it is taken for one that waits.
const TURNS: u32 = 64;

/// How long to leave the system alone that has no thread to give.
const PAUSE: Duration = Duration::from_millis(10);

/// The runtime of this process, once it has a shell.
static DRIVER: OnceLock<Driver> = OnceLock::new();

/// A runtime, and whether its thread is there.
struct Driver {
    runtime: Runtime,
    is_driven: AtomicBool,
}

/// Wakes the shell, and notes that it was woken.
struct Bell {
    shell: Waker,
    has_rung: AtomicBool,
}

impl Wake for Bell {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.has_rung.store(true, Ordering::Release);
        self.shell.wake_by_ref();
    }
}

impl Driver {
    fn new() -> std::io::Result<Self> {
        let mut runtime = Builder::new_current_thread();
        runtime.enable_all().max_blocking_threads(crate::config::MAX_BLOCKING_THREADS);
        #[cfg(unix)]
        runtime.on_thread_start(crate::os_signals::leave_to_first);
        let runtime = runtime.build()?;
        Ok(Self { runtime, is_driven: AtomicBool::new(false) })
    }

    /// Has the thread there from now on. Returns whether it is.
    fn start(&'static self) -> bool {
        if self.is_driven.load(Ordering::Acquire) || self.is_driven.swap(true, Ordering::AcqRel) {
            return true;
        }
        let drive = || {
            #[cfg(unix)]
            crate::os_signals::leave_to_first();
            self.runtime.block_on(pending::<()>());
        };
        let is_started = std::thread::Builder::new().name("lajush-driver".to_owned()).spawn(drive).is_ok();
        if !is_started {
            self.is_driven.store(false, Ordering::Release);
        }
        is_started
    }

    /// Runs something on this thread, and returns what comes of it. @param work: it.
    fn run<T>(&'static self, work: impl Future<Output = T>) -> T {
        let mut work = pin!(work);
        let mut turns = 0;
        self.runtime.handle().block_on(poll_fn(|context| {
            if self.is_driven.load(Ordering::Acquire) {
                return work.as_mut().poll(context);
            }
            let bell = Arc::new(Bell { shell: context.waker().clone(), has_rung: AtomicBool::new(false) });
            let polled = work.as_mut().poll(&mut Context::from_waker(&Waker::from(Arc::clone(&bell))));
            if polled.is_pending() {
                turns += 1;
                let goes_on = turns < TURNS && bell.has_rung.load(Ordering::Acquire);
                if !goes_on && !self.start() {
                    std::thread::sleep(PAUSE);
                    context.waker().wake_by_ref();
                }
            }
            polled
        }))
    }
}

/// Runs what a process is there for on this thread, and returns what comes of it. The runtime stays as it is afterwards, for a process that ends next: stopping it would fail the `sleep` of a job left behind, which then runs its next command.
/// @param work: the shell and its command.
pub(crate) fn run<T>(work: impl Future<Output = T>) -> std::io::Result<T> {
    let driver = match DRIVER.get() {
        Some(driver) => driver,
        None => {
            #[cfg(target_os = "linux")]
            crate::room::make();
            let driver = Driver::new()?;
            DRIVER.get_or_init(|| driver)
        }
    };
    brush_core::processes::let_shells_wait();
    Ok(driver.run(work))
}

/// Has the thread there from now on, if this process is a shell's: a task needs it as soon as it waits.
pub(crate) fn start() {
    if let Some(driver) = DRIVER.get() {
        driver.start();
    }
}

/// The runtime of a shell that shares its process with others. The shell's thread sees to input, output, times and the ends of programs while it waits; a built-in command that reads a pipe there does not let it, so a [`Helper`] does.
pub(crate) struct Own {
    runtime: Arc<Runtime>,
    helper: Arc<Helper>,
}

/// The thread that sees to a runtime beside the shell's own. It starts once something goes on beside the shell, a part of its work waits, and the shell's own thread is busy: whichever of the three comes last starts it.
pub(crate) struct Helper {
    is_apart: AtomicBool,
    waiting: AtomicUsize,
    is_busy: AtomicBool,
    is_there: AtomicBool,
    seat: Mutex<Seat>,
}

/// A runtime that is not over yet, and the thread that sees to it, which gives the runtime back when it is told to end.
#[derive(Default)]
struct Seat {
    runtime: Weak<Runtime>,
    thread: Option<(oneshot::Sender<()>, JoinHandle<Arc<Runtime>>)>,
}

/// Tells the shell's thread that its work can go on.
struct Call(Notify);

impl Wake for Call {
    fn wake(self: Arc<Self>) {
        self.0.notify_one();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.notify_one();
    }
}

impl Helper {
    fn seat(&self) -> std::sync::MutexGuard<'_, Seat> {
        self.seat.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes that work goes on beside what the shell does next: a job, or the other parts of a pipeline.
    pub(crate) fn goes_apart(&self) {
        self.is_apart.store(true, Ordering::SeqCst);
        self.start_if_needed();
    }

    /// Runs a part of the shell's work, and notes when that waits. @param part: it.
    pub(crate) async fn watch<T>(&self, part: impl Future<Output = T>) -> T {
        let mut part = pin!(part);
        let mut is_waiting = false;
        poll_fn(|context| {
            if std::mem::take(&mut is_waiting) {
                self.waiting.fetch_sub(1, Ordering::SeqCst);
            }
            let polled = part.as_mut().poll(context);
            if polled.is_pending() {
                is_waiting = true;
                self.waiting.fetch_add(1, Ordering::SeqCst);
                self.start_if_needed();
            }
            polled
        })
        .await
    }

    /// Notes whether the shell's own thread does something. @param is_busy: whether it does.
    fn note_busy(&self, is_busy: bool) {
        self.is_busy.store(is_busy, Ordering::SeqCst);
        self.start_if_needed();
    }

    fn start_if_needed(&self) {
        if self.is_busy.load(Ordering::SeqCst) && self.is_apart.load(Ordering::SeqCst) && self.waiting.load(Ordering::SeqCst) > 0 {
            self.start();
        }
    }

    /// Has the thread there, until [`Own::rest`]. It waits for its turn as long as the shell's own thread sees to the runtime.
    fn start(&self) {
        if self.is_there.load(Ordering::Acquire) {
            return;
        }
        let mut seat = self.seat();
        if seat.thread.is_some() {
            return;
        }
        let Some(runtime) = seat.runtime.upgrade() else { return };
        let (end, told) = oneshot::channel();
        let drive = move || {
            let _ = runtime.block_on(told);
            runtime
        };
        if let Ok(thread) = std::thread::Builder::new().name("lajush-driver".to_owned()).spawn(drive) {
            seat.thread = Some((end, thread));
            self.is_there.store(true, Ordering::Release);
        }
    }

    /// Ends the thread, if it is there. @param seat: what the shell has of it.
    fn end(&self, seat: &mut Seat) {
        if let Some((end, thread)) = seat.thread.take() {
            drop(end);
            let _ = thread.join();
            self.is_there.store(false, Ordering::Release);
        }
    }
}

impl Own {
    /// @param runtime: a runtime of one thread, for the shell on this one.
    pub(crate) fn new(runtime: Runtime) -> Self {
        let runtime = Arc::new(runtime);
        let seat = Seat { runtime: Arc::downgrade(&runtime), thread: None };
        let helper = Helper {
            is_apart: AtomicBool::new(false),
            waiting: AtomicUsize::new(0),
            is_busy: AtomicBool::new(true),
            is_there: AtomicBool::new(false),
            seat: Mutex::new(seat),
        };
        Self { runtime, helper: Arc::new(helper) }
    }

    /// The runtime itself.
    pub(crate) fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    /// What has the second thread there when it is needed.
    pub(crate) fn helper(&self) -> Arc<Helper> {
        Arc::clone(&self.helper)
    }

    /// Runs something on this thread, and returns what comes of it. The runtime is this thread's only while the work waits, so that another one can see to it while the work is busy. @param work: it.
    pub(crate) fn run<T>(&self, work: impl Future<Output = T>) -> T {
        let mut work = pin!(work);
        let call = Arc::new(Call(Notify::new()));
        let waker = Waker::from(Arc::clone(&call));
        loop {
            let inside = self.runtime.enter();
            if let Poll::Ready(done) = work.as_mut().poll(&mut Context::from_waker(&waker)) {
                return done;
            }
            drop(inside);
            self.helper.note_busy(false);
            self.runtime.block_on(call.0.notified());
            self.helper.note_busy(true);
        }
    }

    /// Lets the second thread go: between two commands there is nothing to see to.
    pub(crate) fn rest(&self) {
        self.helper.is_apart.store(false, Ordering::SeqCst);
        if self.helper.is_there.load(Ordering::Acquire) {
            self.helper.end(&mut self.helper.seat());
        }
    }

    /// Gives the runtime back, for it to be ended. No thread sees to it from here on, whatever its tasks start.
    pub(crate) fn into_runtime(self) -> Runtime {
        let mut seat = self.helper.seat();
        seat.runtime = Weak::new();
        self.helper.end(&mut seat);
        drop(seat);
        Arc::into_inner(self.runtime).expect("only the thread that has ended had the runtime too")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own() -> Own {
        Own::new(Builder::new_current_thread().enable_all().build().unwrap())
    }

    /// The shell's own thread blocks until another part of its work has slept, which takes the second thread to notice.
    #[test]
    fn a_second_thread_sees_to_the_runtime_while_the_shell_is_busy() {
        let own = own();
        let helper = own.helper();
        let has_thread = || helper.is_there.load(Ordering::Acquire);
        // @param is_early: whether the part waits before it is known to go on beside the shell.
        let part = |is_early: bool| {
            let (runtime, helper) = (tokio::runtime::Handle::current(), own.helper());
            let (tell, told) = std::sync::mpsc::channel();
            let work = async move {
                let _ = tell.send(is_early);
                tokio::time::sleep(Duration::from_millis(2)).await;
                let _ = tell.send(!is_early);
            };
            tokio::task::spawn_blocking(move || runtime.block_on(helper.watch(work)));
            told
        };
        for turn in 0..60 {
            own.run(async {
                let told = part(true);
                if turn % 3 == 0 {
                    helper.goes_apart();
                }
                assert_eq!(told.recv_timeout(Duration::from_secs(20)), Ok(true));
                if turn % 3 == 1 {
                    std::thread::sleep(Duration::from_millis(1));
                    helper.goes_apart();
                }
                if turn % 3 == 2 {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    helper.goes_apart();
                }
                assert_eq!(told.recv_timeout(Duration::from_secs(20)), Ok(false));
            });
            own.rest();
            assert!(!has_thread());
        }
        own.run(async {
            let told = part(true);
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert_eq!(told.recv(), Ok(true));
            assert_eq!(told.recv(), Ok(false));
        });
        assert!(!has_thread(), "nothing went on beside the shell");
        own.into_runtime().shutdown_background();
        helper.start();
        assert!(!has_thread(), "the runtime is over");
    }

    #[test]
    fn the_thread_starts_once_there_is_something_to_wait_for() {
        let driver: &'static Driver = Box::leak(Box::new(Driver::new().unwrap()));
        let has_thread = || driver.is_driven.load(Ordering::Acquire);
        driver.run(async {
            for _ in 0..TURNS / 2 {
                tokio::task::yield_now().await;
            }
        });
        assert!(!has_thread(), "nothing has been waited for");
        driver.run(async { tokio::time::sleep(Duration::from_millis(5)).await });
        assert!(has_thread());
        assert_eq!(driver.run(async { tokio::spawn(async { 7 }).await.unwrap() }), 7);
        assert!(driver.start());
    }

    #[test]
    fn a_shell_that_only_takes_turns_gets_the_thread_at_last() {
        let driver: &'static Driver = Box::leak(Box::new(Driver::new().unwrap()));
        let has_come = driver.run(async {
            let task = tokio::spawn(async {});
            while !task.is_finished() {
                tokio::task::yield_now().await;
            }
            true
        });
        assert!(has_come);
    }
}
