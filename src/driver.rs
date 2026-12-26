//! The runtime of a shell that a process is there for. Waiting takes a thread that sees to input, output and times, and that one starts only once there is something to wait for: most short commands are over before.

use std::future::{pending, poll_fn};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Wake, Waker};
use std::time::Duration;

use tokio::runtime::{Builder, Runtime};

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

#[cfg(test)]
mod tests {
    use super::*;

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
