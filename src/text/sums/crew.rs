//! The digests of many files at the same time, given in the order they are asked for.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use super::hash::{Kind, Sum, Work, sum};
use crate::ahead::parts::{Parts, while_read};
use crate::input::{Room, Source};
use crate::stop::Here;
use crate::tool::Io;

/// So many bytes are worth another thread.
const WORTH: u64 = 1 << 19;

/// How much is read at a time: what the processor keeps close.
const STEP: usize = 1 << 17;

/// A file whose digest is wanted.
pub(super) struct Job {
    pub(super) name: String,
    pub(super) kind: Kind,
    pub(super) bits: usize,
}

/// What is known of a job: whether somebody does it, and what came of it.
#[derive(Default)]
struct Place {
    is_taken: AtomicBool,
    found: Mutex<Option<io::Result<Sum>>>,
    is_found: Condvar,
}

/// Has the helpers end when the one who asks them does.
struct Closing<'a>(&'a AtomicBool);

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

/// What a lock holds. @param lock: it.
fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The digest of an open file. @param from: the file. @param room: is read into. @param job: which digest.
fn of_reader(from: &mut (impl Read + ?Sized), room: &mut Room, job: &Job) -> io::Result<Sum> {
    sum(|room| from.read(room), room, job.kind, job.bits)
}

/// The digest of a file of the disk. @param path: the file. @param room: is read into. @param job: which digest. @param is_over: whether nobody wants it any more.
fn of_file(path: &Path, room: &mut Room, job: &Job, is_over: impl Fn() -> bool) -> io::Result<Sum> {
    let mut source = Source::open(path)?;
    // @param room: gets what is read.
    let read = |room: &mut [u8]| if is_over() { Err(io::ErrorKind::Other.into()) } else { source.read(room) };
    sum(read, room, job.kind, job.bits)
}

/// The digest of a long file, read by another thread. @param path: the file. @param job: which digest. @returns nothing where that is not worth it.
fn of_long_file(path: &Path, job: &Job) -> Option<io::Result<Sum>> {
    let source = Source::open(path).ok()?;
    // @param parts: the parts of the file.
    let digest = |parts: &mut Parts| {
        let (mut work, mut length) = (Work::new(job.kind, job.bits), 0);
        loop {
            let part = parts.next()?;
            if part.is_empty() {
                return Ok(work.end(length));
            }
            work.take(part);
            length += part.len() as u64;
        }
    };
    while_read(source, digest).ok()
}

/// Finds the digests of files and tells of each, in order. @param io: the command's streams. @param jobs: the files. @param tell: gets what came of each; the rest is left when it fails.
pub(super) fn each<E>(io: &mut Io, jobs: &[Job], mut tell: impl FnMut(&mut Io, &Job, io::Result<Sum>) -> Result<(), E>) -> Result<(), E> {
    let mut room = Room::new();
    room.resize(STEP, 0);
    let (here, threads) = (Here::now(), crate::walk::threads());
    let paths: Vec<Option<PathBuf>> = if threads > 1 { jobs.iter().map(|job| on_disk(io, &job.name)).collect() } else { Vec::new() };
    let size: u64 =
        paths.iter().flatten().filter_map(|path| path.metadata().ok()).filter(std::fs::Metadata::is_file).map(|meta| meta.len()).sum();
    let helpers = usize::try_from(size / WORTH).unwrap_or(usize::MAX).min(threads.min(jobs.len())).saturating_sub(1);
    // @param io: the command's streams. @param job: the file.
    let mut alone = |io: &mut Io, job: &Job| io.open(&job.name).and_then(|mut from| of_reader(&mut *from, &mut room, job));
    if let ([job], [Some(path)]) = (jobs, &paths[..])
        && let Some(found) = of_long_file(path, job)
    {
        return tell(io, job, found);
    }
    if helpers == 0 {
        return jobs.iter().try_for_each(|job| {
            let found = alone(io, job);
            tell(io, job, found)
        });
    }
    let places: Vec<Place> = jobs.iter().map(|_| Place::default()).collect();
    let (next, is_over) = (AtomicUsize::new(0), AtomicBool::new(false));
    let help = || {
        let mut room = Room::new();
        room.resize(STEP, 0);
        let is_over = || is_over.load(Relaxed) || here.is_told();
        while !is_over() {
            let n = next.fetch_add(1, Relaxed);
            let Some((job, path)) = jobs.get(n).zip(paths.get(n)) else { return };
            let Some(path) = path.as_ref().filter(|path| path.is_file()) else { continue };
            if !places[n].is_taken.swap(true, Relaxed) {
                let found = of_file(path, &mut room, job, is_over);
                *held(&places[n].found) = Some(found);
                places[n].is_found.notify_one();
            }
        }
    };
    std::thread::scope(|scope| {
        let _closing = Closing(&is_over);
        for _ in 0..helpers {
            if std::thread::Builder::new().spawn_scoped(scope, help).is_err() {
                break;
            }
        }
        for (job, place) in jobs.iter().zip(&places) {
            let found = if place.is_taken.swap(true, Relaxed) {
                let mut found = held(&place.found);
                loop {
                    crate::stop::check();
                    if let Some(found) = found.take() {
                        break found;
                    }
                    found = place.is_found.wait(found).unwrap_or_else(PoisonError::into_inner);
                }
            } else {
                alone(io, job)
            };
            tell(io, job, found)?;
        }
        Ok(())
    })
}

/// Where a file is that can be read apart from the command's streams. @param io: those. @param name: its name.
fn on_disk(io: &Io, name: &str) -> Option<PathBuf> {
    (name != "-" && io.device(name).is_none()).then(|| io.followed(name))
}
