//! Folders read ahead: helpers read those that come next while one thread goes through them all, in order.

#[cfg(unix)]
pub(crate) mod names;
pub(crate) mod parts;

use std::ops::Deref;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError, Weak};

use crate::stop::Here;

/// How many entries may lie ready before the helpers wait for them to be used.
const MOST_AHEAD: usize = 1 << 18;

/// After how much work the helpers start: about a millisecond of it, for they need part of one to start.
const ALONE: usize = 1000;

/// What a folder is worth in files, as work.
const FOLDER: usize = 8;

/// The most folders a helper takes at a time.
const MOST_TAKEN: usize = 16;

/// How often a listing that is owed is asked for before its thread sleeps: to sleep and be woken takes longer than to read a small folder.
const LOOKS: usize = 200;

/// How a command reads folders.
pub(crate) trait Reads: Sync {
    /// Where a folder is, and what else is to be known of it before it is read.
    type Spot: Send + Sync;
    /// What is in a folder.
    type Listing: Send + Default;

    /// Reads a folder. @param spot: where it is. @param here: what the thread does.
    fn read(&self, spot: &Self::Spot, here: &Here) -> Self::Listing;

    /// How many entries a listing holds. @param listing: it.
    fn len(listing: &Self::Listing) -> usize;

    /// How many files had to be looked at for a listing. @param listing: it.
    fn work(listing: &Self::Listing) -> usize {
        Self::len(listing)
    }

    /// The folders in one that are to be read next, the last of them first. @param listing: what is in it.
    fn below(&self, listing: &Self::Listing) -> Vec<Weak<Folder<Self::Spot, Self::Listing>>>;
}

/// A folder that comes next, unless nobody needs it any more.
type Ahead<R> = Weak<Folder<<R as Reads>::Spot, <R as Reads>::Listing>>;

/// A folder that is to be read.
pub(crate) struct Folder<S, L> {
    spot: S,
    /// Whether somebody reads it.
    is_taken: AtomicBool,
    found: Mutex<Found<L>>,
    /// Whether that is there.
    is_found: AtomicBool,
    is_listed: Condvar,
}

/// What a helper found in a folder.
struct Found<L> {
    listing: Option<L>,
    /// Whether somebody waits for it: waking nobody costs as much as reading a small folder.
    is_awaited: bool,
}

impl<S, L> Folder<S, L> {
    /// @param spot: where it is.
    pub(crate) const fn new(spot: S) -> Self {
        Self {
            spot,
            is_taken: AtomicBool::new(false),
            found: Mutex::new(Found { listing: None, is_awaited: false }),
            is_found: AtomicBool::new(false),
            is_listed: Condvar::new(),
        }
    }

    /// Whether whoever asks is the first to, and so is to read it.
    fn is_free(&self) -> bool {
        !self.is_taken.swap(true, Ordering::Relaxed)
    }
}

impl<S, L> Deref for Folder<S, L> {
    type Target = S;

    fn deref(&self) -> &S {
        &self.spot
    }
}

/// What a helper owes to the one who goes through the folders, who gets it in any case.
struct Owed<'a, S, L: Default>(&'a Folder<S, L>, L);

impl<S, L: Default> Drop for Owed<'_, S, L> {
    fn drop(&mut self) {
        let mut found = held(&self.0.found);
        found.listing = Some(std::mem::take(&mut self.1));
        self.0.is_found.store(true, Ordering::Release);
        if found.is_awaited {
            self.0.is_listed.notify_one();
        }
    }
}

/// @param lock: a lock; what it guards is right even if a holder of it failed.
fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The folders that wait to be read, the next on top.
struct Waiting<S, L> {
    folders: Vec<Weak<Folder<S, L>>>,
    /// How many helpers have nothing to do.
    idle: usize,
    is_over: bool,
}

/// What the threads share.
pub(crate) struct Desk<'a, R: Reads> {
    pub(crate) reader: &'a R,
    waiting: Mutex<Waiting<R::Spot, R::Listing>>,
    news: Condvar,
    /// How many entries were found and not used yet.
    ahead: AtomicUsize,
    /// How much there was to do so far.
    work: AtomicUsize,
}

impl<'a, R: Reads> Desk<'a, R> {
    /// @param reader: how to read.
    pub(crate) const fn new(reader: &'a R) -> Self {
        let waiting = Mutex::new(Waiting { folders: Vec::new(), idle: 0, is_over: false });
        Self { reader, waiting, news: Condvar::new(), ahead: AtomicUsize::new(0), work: AtomicUsize::new(0) }
    }

    /// Goes through folders with helpers at hand. @param here: what the thread does. @param work: does it, and is given what starts the helpers. @returns what that gives.
    pub(crate) fn run<T, F>(&self, here: &Here, work: F) -> T
    where
        F: FnOnce(&mut (dyn FnMut() + Send)) -> T,
    {
        std::thread::scope(|scope| {
            let _closing = Closing(self);
            let mut helpers = 1..crate::walk::threads();
            let mut start = || {
                let is_started = helpers.all(|_| std::thread::Builder::new().spawn_scoped(scope, || self.help(here)).is_ok());
                if !is_started {
                    helpers = 0..0;
                }
            };
            work(&mut start)
        })
    }

    /// Has helpers read what is asked for, behind all that waits already. @param spots: that, in the order in which it is wanted.
    #[cfg(target_os = "linux")]
    pub(crate) fn offer(&self, spots: impl DoubleEndedIterator<Item = Weak<Folder<R::Spot, R::Listing>>>) {
        let mut waiting = held(&self.waiting);
        waiting.folders.splice(..0, spots.rev());
        let wanted = waiting.idle.min(waiting.folders.len());
        drop(waiting);
        (0..wanted).for_each(|_| self.news.notify_one());
    }

    /// Reads a folder. What is in it is to be read next. The next one is read by whoever is here. @param folder: the folder. @param here: what the thread does.
    fn read(&self, folder: &Folder<R::Spot, R::Listing>, here: &Here) -> R::Listing {
        let listing = self.reader.read(folder, here);
        self.ahead.fetch_add(R::len(&listing), Ordering::Relaxed);
        let below = self.reader.below(&listing);
        if !below.is_empty() {
            let mut waiting = held(&self.waiting);
            waiting.folders.extend(below);
            let wanted = waiting.idle.min(waiting.folders.len() - 1);
            drop(waiting);
            (0..wanted).for_each(|_| self.news.notify_one());
        }
        listing
    }

    /// What is in a folder, as soon as it is known. @param folder: the folder. @param here: what the thread does.
    pub(crate) fn listing(&self, folder: &Folder<R::Spot, R::Listing>, here: &Here) -> R::Listing {
        let listing = if folder.is_free() { self.read(folder, here) } else { self.awaited(folder) };
        self.work.fetch_add(FOLDER + R::work(&listing), Ordering::Relaxed);
        listing
    }

    /// What a helper finds in a folder. @param folder: the folder.
    fn awaited(&self, folder: &Folder<R::Spot, R::Listing>) -> R::Listing {
        for _ in 0..LOOKS {
            if folder.is_found.load(Ordering::Acquire) {
                break;
            }
            std::hint::spin_loop();
        }
        let mut found = held(&folder.found);
        loop {
            if let Some(listing) = found.listing.take() {
                return listing;
            }
            found.is_awaited = true;
            found = folder.is_listed.wait(found).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Lets the helpers go on once a listing was used. @param entries: how many were in it.
    pub(crate) fn is_used(&self, entries: usize) {
        let before = self.ahead.fetch_sub(entries, Ordering::Relaxed);
        if before > MOST_AHEAD && before - entries <= MOST_AHEAD {
            drop(held(&self.waiting));
            self.news.notify_all();
        }
    }

    /// Whether there was enough to do for helpers to be worth their start, and more waits.
    pub(crate) fn wants_help(&self) -> bool {
        self.work.load(Ordering::Relaxed) >= ALONE && !held(&self.waiting).folders.is_empty()
    }

    /// Reads folders ahead of the one who goes through them, until that is over. Those that come last are read first: the one who goes through them comes from the other side. @param here: what the thread does.
    fn help(&self, here: &Here) {
        let _polite = crate::helpers::Polite::new();
        while let Some(folders) = self.next(here) {
            for folder in folders.iter().filter_map(Weak::upgrade).filter(|folder| folder.is_free()) {
                let mut owed = Owed(&folder, R::Listing::default());
                owed.1 = self.read(&folder, here);
            }
        }
    }

    /// Some of the folders that come next, the last of them first, or nothing if it is over. @param here: what the thread does.
    fn next(&self, here: &Here) -> Option<Vec<Ahead<R>>> {
        let mut waiting = held(&self.waiting);
        while !waiting.is_over && !here.is_told() {
            let count = waiting.folders.len();
            if count > 0 && self.ahead.load(Ordering::Relaxed) <= MOST_AHEAD {
                return Some(waiting.folders.split_off(count - count.div_ceil(4).min(MOST_TAKEN)));
            }
            waiting.idle += 1;
            waiting = self.news.wait(waiting).unwrap_or_else(PoisonError::into_inner);
            waiting.idle -= 1;
        }
        None
    }
}

/// Sends the helpers home once all is done, however it ends.
struct Closing<'a, 'd, R: Reads>(&'a Desk<'d, R>);

impl<R: Reads> Drop for Closing<'_, '_, R> {
    fn drop(&mut self) {
        held(&self.0.waiting).is_over = true;
        self.0.news.notify_all();
    }
}
