//! Threads that work on the parts of one file at the same time; what comes of the parts is given back in their order.

use std::collections::VecDeque;
use std::io;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};

/// The most threads that work on one file.
const THREADS: usize = 8;

/// The threads that work on one file, and the parts they have.
pub(super) struct Crew<J, A> {
    jobs: SyncSender<(J, SyncSender<A>)>,
    /// Where what comes of each part is told, the first part first.
    under_way: VecDeque<Receiver<A>>,
    /// How many parts they may have.
    pub(super) most: usize,
}

impl<J: Send + 'static, A: Send + 'static> Crew<J, A> {
    /// Starts the threads, if the machine can do more than one thing at a time. @param more: how many parts they may have for each part that is worked on. @param tools: makes what a thread has for its work. @param work: does a part with them.
    pub(super) fn new<T: 'static>(more: usize, tools: impl Fn() -> T + Clone + Send + 'static, work: fn(&mut T, J) -> A) -> Option<Self> {
        let threads = std::thread::available_parallelism().map_or(1, usize::from).min(THREADS);
        if threads < 2 {
            return None;
        }
        let (jobs, queue) = sync_channel::<(J, SyncSender<A>)>(threads * more);
        let queue = Arc::new(Mutex::new(queue));
        for _ in 0..threads {
            let (queue, tools) = (Arc::clone(&queue), tools.clone());
            let working = move || {
                let mut tools = tools();
                loop {
                    let job = queue.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let Ok((job, answer)) = job else { break };
                    let _gone = answer.send(work(&mut tools, job));
                }
            };
            std::thread::Builder::new().name("lajush-pack".into()).spawn(working).ok()?;
        }
        Some(Self { jobs, under_way: VecDeque::new(), most: threads * more })
    }

    /// Gives them a part. @param job: it.
    pub(super) fn give(&mut self, job: J) -> io::Result<()> {
        let (answer, answered) = sync_channel(1);
        self.jobs.send((job, answer)).map_err(|_| io::Error::other("a thread ended"))?;
        self.under_way.push_back(answered);
        Ok(())
    }

    /// What came of the first part they have, as soon as that is known, if they have more than so many. @param most: how many.
    pub(super) fn next(&mut self, most: usize) -> io::Result<Option<A>> {
        if self.under_way.len() <= most {
            return Ok(None);
        }
        self.under_way.pop_front().map(|answer| answer.recv().map_err(io::Error::other)).transpose()
    }
}
