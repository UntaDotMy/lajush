//! Tasks the shell runs concurrently with itself.

#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{
    any::Any,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use futures::future::BoxFuture;

use crate::error;

/// A future that yields a task's output when it finishes.
type TaskFuture<T> = Pin<Box<dyn Future<Output = Result<T, error::Error>> + Send + Sync>>;

/// What a host knows of a background job it runs; see
/// [`TaskSpawner::spawn_job`](crate::extensions::TaskSpawner::spawn_job). The shell keeps
/// it for as long as `$!` names the job, and hands it to subshells.
pub trait JobInfo: Any + Send + Sync {
    /// Returns the process ID `$!` expands to: that of a process that stands for the
    /// job, or a number of the host's own that its `kill` and `wait` know. It's awaited
    /// when a script asks for it, so it may wait for the job's program to start, but
    /// shouldn't wait for long.
    fn process_id(&self) -> BoxFuture<'_, Option<i64>>;
}

/// Tracks a task started on the shell's behalf. Awaiting it yields the task's
/// output, or an error if the task couldn't run to completion (e.g., it
/// panicked).
///
/// Dropping the handle doesn't stop the task.
pub struct TaskHandle<T> {
    future: TaskFuture<T>,
    info: Option<Arc<dyn JobInfo>>,
}

impl<T> TaskHandle<T> {
    /// Tracks a task through a future that yields its output when it finishes.
    ///
    /// # Arguments
    ///
    /// * `future` - The future to await for the task's output.
    pub fn from_future(
        future: impl Future<Output = Result<T, error::Error>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            future: Box::pin(future),
            info: None,
        }
    }

    /// Adds what the host knows of the task, for one that's a background job.
    ///
    /// # Arguments
    ///
    /// * `info` - What the host knows.
    #[must_use]
    pub fn with_info(mut self, info: Arc<dyn JobInfo>) -> Self {
        self.info = Some(info);
        self
    }

    /// Returns what the host knows of the task, if it said so.
    pub const fn info(&self) -> Option<&Arc<dyn JobInfo>> {
        self.info.as_ref()
    }
}

impl<T> Future for TaskHandle<T> {
    type Output = Result<T, error::Error>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.future.as_mut().poll(cx)
    }
}

/// How many of the runtime's threads for blocking work may wait for tasks at once.
#[cfg(not(target_family = "wasm"))]
const MOST_POOLED: usize = 8;

/// How many of them do.
#[cfg(not(target_family = "wasm"))]
static POOLED: AtomicUsize = AtomicUsize::new(0);

/// A place among the [`MOST_POOLED`].
#[cfg(not(target_family = "wasm"))]
struct Place;

#[cfg(not(target_family = "wasm"))]
impl Place {
    /// Takes a place, if one is free.
    fn take() -> Option<Self> {
        let place = Self;
        // A place that's one too many is given back at once.
        (POOLED.fetch_add(1, Ordering::Relaxed) < MOST_POOLED).then_some(place)
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for Place {
    fn drop(&mut self) {
        POOLED.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Does work that blocks until a task of the shell is done, such as reading what the task writes.
///
/// The runtime has only so many threads for blocking work, and tasks run on them. If all of them
/// waited for tasks that still need one, none would ever go on. So only a few do such work, and
/// what comes beyond that gets a thread of its own.
///
/// # Arguments
///
/// * `work` - The work.
#[cfg(not(target_family = "wasm"))]
pub async fn wait_for_task<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<T> {
    if let Some(place) = Place::take() {
        return tokio::task::spawn_blocking(move || {
            let _place = place;
            work()
        })
        .await
        .map_err(std::io::Error::other);
    }
    let (tell, told) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("shell-wait".to_owned())
        .stack_size(256 * 1024)
        .spawn(move || drop(tell.send(work())))?;
    told.await.map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Work that waits for work that waits, far more of it than the runtime has threads.
    #[test]
    fn waiting_never_takes_the_last_thread() {
        const DEEP: usize = 100;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(MOST_POOLED + 1)
            .build()
            .unwrap();
        let (last, first) = std::sync::mpsc::channel();
        let (mut waiting, mut above) = (vec![], first);
        for _ in 0..DEEP {
            let (tell, next) = std::sync::mpsc::channel();
            waiting.push(runtime.spawn(wait_for_task(move || {
                above.recv().map(|turns: usize| tell.send(turns + 1))
            })));
            above = next;
        }
        runtime.spawn_blocking(move || last.send(0));
        assert_eq!(above.recv(), Ok(DEEP));
    }
}
