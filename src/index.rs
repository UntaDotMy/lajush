//! The names and texts below the folders that were searched, kept in the server so that the next search need not ask the disk for them again: for `grep`, `find`, `rg`, `fd` and `tree`, and for what reads many files that it is told of, as `wc` does.
//! Only on Windows, where to open a file costs most; its change journal says before each search what is no longer so. See docs/architecture.md.

mod block;
mod disk;
mod routes;
mod shelf;
mod sign;
mod volume;

use std::ffi::OsString;
use std::fs::File;
use std::path::Path;
use std::sync::atomic::Ordering::{Relaxed, SeqCst};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use block::{Bytes, Filling};
use routes::Step;
pub(crate) use routes::{Memo, remembered};
pub(crate) use shelf::{Book, Names, Shelf, number};
use sign::Sign;
pub(crate) use sign::needed;
use volume::{Fresh, Known, Volume};

/// Volumes by their serial numbers.
type Volumes = Mutex<Vec<(u64, Arc<Mutex<Volume>>)>>;

/// Whether this process keeps what it finds: only the server lives long enough.
static KEEPS: AtomicBool = AtomicBool::new(false);
/// What is known of each volume.
static VOLUMES: Volumes = Mutex::new(Vec::new());
/// The thread that signs what searches found, and forgets what nobody asks for.
static WATCHER: Mutex<Option<Thread>> = Mutex::new(None);
/// Whether that thread has to look at what searches found, and whether it waits for the searches to pause.
static HAS_NEWS: AtomicBool = AtomicBool::new(false);
static IS_WAITING: AtomicBool = AtomicBool::new(false);
/// How many searches there were.
static SEARCHES: AtomicUsize = AtomicUsize::new(0);
/// So long nobody searches before the memory of the texts is left to the system.
const PAUSE: Duration = Duration::from_millis(200);
/// How long what nobody asks for is kept.
const IDLE: Duration = Duration::from_secs(300);
/// So many bytes of texts are kept of a volume, and a larger text is always read from the disk.
const MOST: usize = 64 << 20;
const LARGE: usize = 1 << 20;

/// A file or folder of a volume, by the number that the volume has for it.
pub(crate) type Id = u128;

/// What a name in a folder is. `Other` is a link or whatever else only the disk itself can tell of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code, reason = "only Windows' disks are asked"))]
pub(crate) enum Kind {
    File,
    Folder,
    Other,
}

/// A name in a folder.
#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code, reason = "only Windows' disks are asked"))]
pub(crate) struct Item {
    pub(crate) name: OsString,
    pub(crate) id: Id,
    pub(crate) kind: Kind,
    /// How long the file was said to be, which need not be so any more.
    pub(crate) size: u64,
    /// Whether the system hides it.
    pub(crate) is_hidden: bool,
}

/// What a folder holds, in the order the disk lists it.
pub(crate) type Folder = Vec<Item>;

/// Something to read, and where it is.
#[derive(Clone, Copy)]
#[cfg_attr(not(windows), allow(dead_code, reason = "only Windows' disks are asked"))]
pub(crate) enum Spot<'a> {
    /// By its path.
    At(&'a Path),
    /// By the name that an open folder lists it with. It opens faster from there, and whoever took its name since is told by the journal.
    In(&'a File, &'a Item),
}

/// A folder as the disk has it: its volume and its number there, what it holds, and, while it is open, itself.
struct Listing {
    serial: u64,
    id: Id,
    items: Folder,
    open: Option<File>,
}

/// So many folders are kept open at once by all searches together: what is in further ones opens by its path.
const OPEN: usize = 1 << 12;
static OPENED: AtomicUsize = AtomicUsize::new(0);

/// A folder that a search keeps open.
struct Opened(File);

impl Opened {
    /// @param folder: it. @returns nothing where too many are open.
    fn new(folder: File) -> Option<Arc<Self>> {
        let opened = Arc::new(Self(folder));
        (OPENED.fetch_add(1, Relaxed) < OPEN).then_some(opened)
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        OPENED.fetch_sub(1, Relaxed);
    }
}

/// A folder as a search has it.
#[derive(Clone)]
pub(crate) struct Seen {
    pub(crate) items: Arc<Folder>,
    /// It itself, where this search has listed it.
    open: Option<Arc<Opened>>,
    /// Whether another search had listed it.
    is_known: bool,
}

impl Seen {
    /// Something that the folder holds. @param item: which. @returns nothing where only its path tells where it is.
    pub(crate) fn spot<'a>(&'a self, item: &'a Item) -> Option<Spot<'a>> {
        self.open.as_deref().map(|folder| Spot::In(&folder.0, item))
    }

    /// Whether another search had listed it.
    pub(crate) const fn is_known(&self) -> bool {
        self.is_known
    }
}

/// What a file holds.
pub(crate) struct Text {
    bytes: Bytes,
    /// Whether a byte of it is 0.
    pub(crate) has_nul: bool,
    /// Made once the search that read the file is over.
    sign: OnceLock<Sign>,
    /// When it was last asked for, in searches of its volume.
    used: AtomicU64,
    /// The folder whose [`Digest`] covers it.
    home: OnceLock<Id>,
}

impl Text {
    /// @param bytes: what the file holds.
    fn new(bytes: Bytes) -> Self {
        let has_nul = memchr::memchr(0, &bytes).is_some();
        Self { bytes, has_nul, sign: OnceLock::new(), used: AtomicU64::new(0), home: OnceLock::new() }
    }

    /// What the file holds.
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Whether it says that its letters take two bytes each: a search that heeds that does not look for the bytes of its pattern.
    pub(crate) fn is_wide(&self) -> bool {
        matches!(*self.bytes, [0xff, 0xfe, ..] | [0xfe, 0xff, ..])
    }

    /// The same text elsewhere. @param to: where.
    fn moved(&self, to: &mut Filling) -> Self {
        let used = AtomicU64::new(self.used.load(Relaxed));
        Self { bytes: to.copy(&self.bytes), has_nul: self.has_nul, sign: self.sign.clone(), used, home: self.home.clone() }
    }

    /// Notes what it holds, for [`Text::may_hold`].
    fn sign(&self) {
        self.sign.get_or_init(|| Sign::of(self.bytes.len(), [&*self.bytes]));
    }

    /// Whether it may hold one of some strings. @param any: the strings, as [`needed`] gives them.
    pub(crate) fn may_hold(&self, any: &[Vec<u8>]) -> bool {
        self.sign.get().is_none_or(|sign| any.iter().any(|one| sign.may_hold(one)))
    }
}

/// Why a file is not read to be kept.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code, reason = "only Windows' disks are asked"))]
pub(crate) enum Unread {
    /// Somebody else has it for a moment: this search itself, perhaps, which came to it by another of its names. That is its number.
    Busy(Id),
    /// It is too large, not to be read, or used by another program.
    Never,
}

/// What the files of a folder hold between them, so that one look tells that none of them holds what is looked for.
struct Digest {
    sign: Sign,
    /// How much they hold.
    bytes: usize,
    /// As in [`Text`].
    used: AtomicU64,
}

/// What a volume's change journal says of one file or folder: its number, that of the folder it is in, and Windows' reasons for the record. Its name is not told to a program without an administrator's rights.
#[derive(Clone, Copy, Debug)]
struct Change {
    id: Id,
    parent: Id,
    reason: u32,
}

/// The change journal of a volume, from some place on.
trait Journal: Send {
    /// Hands on what changed since the last call. @param each: gets the changes. @returns false if that can't be told any more.
    fn changes(&mut self, each: &mut dyn FnMut(Change)) -> bool;
}

/// What the index asks of the system.
trait Disk: Sync {
    /// The volume a folder is on, and its number there. @param folder: where it is.
    fn place(&self, folder: &Path) -> Option<(u64, Id)>;
    /// What stands at a path itself, whatever it leads to. @param _path: it. @returns nothing where that can't be told.
    fn step(&self, _path: &Path) -> Option<Step> {
        None
    }
    /// The journal of the volume that a folder is on, from now on. @param folder: where it is.
    fn journal(&self, folder: &Path) -> Option<Box<dyn Journal>>;
    /// What a folder holds. @param folder: where it is. @param serial: the volume of the open folder that lists it, if one does.
    fn list(&self, folder: Spot<'_>, serial: u64) -> Option<Listing>;
    /// What a file holds that nobody else has open or mapped, as it can change without a word else. @param file: where it is. @param serial: the volume of the open folder that lists it, if one does. @param most: a larger one is left.
    /// @returns the volume, its number there, and the bytes.
    fn read(&self, file: Spot<'_>, serial: u64, most: usize) -> Result<(u64, Id, Bytes), Unread>;

    /// The volume of an open file, and its number there. @param _file: the file.
    fn number(&self, _file: &File) -> Option<(u64, Id)> {
        None
    }

    /// Is told that a search is over.
    fn rest(&self) {}
}

/// Has this process keep what it finds.
pub(crate) fn keep() {
    KEEPS.store(true, Relaxed);
    if disk::system().is_some() {
        brush_core::pathsearch::remember_with(&routes::Programs);
    }
}

/// Whether this process keeps what it finds, on a system where that is worth it.
pub(crate) fn keeps() -> bool {
    KEEPS.load(Relaxed) && disk::system().is_some()
}

/// @param lock: any of the locks here; what a thread that failed left is whole.
fn locked<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What is known when a search starts, and what it finds itself, which is kept for the next once it is over.
pub(crate) struct View {
    disk: &'static dyn Disk,
    serial: u64,
    volume: Arc<Mutex<Volume>>,
    known: Option<Arc<Known>>,
    start: u64,
    /// So many more bytes of texts can be kept.
    room: AtomicUsize,
    fresh: Mutex<Fresh>,
}

impl View {
    /// What is known of the volume that a folder is on, brought up to date. @param folder: where it is. @returns nothing where the disk is to be asked for all; else the folder's number too.
    pub(crate) fn of(folder: &Path) -> Option<(Arc<Self>, Id)> {
        if KEEPS.load(Relaxed) { Self::on(disk::system()?, &VOLUMES, folder) } else { None }
    }

    /// @param disk: the system. @param volumes: what is known. @param folder: where the search starts.
    fn on(disk: &'static dyn Disk, volumes: &Volumes, folder: &Path) -> Option<(Arc<Self>, Id)> {
        let (serial, id) = disk.place(folder)?;
        let mut all = locked(volumes);
        let known = all.iter().find(|(other, _)| *other == serial).map(|(_, volume)| Arc::clone(volume));
        let (volume, begun) = match known.and_then(|volume| locked(&volume).begin().map(|begun| (Arc::clone(&volume), begun))) {
            Some(found) => found,
            None => {
                all.retain(|(other, _)| *other != serial);
                let volume = Arc::new(Mutex::new(Volume::new(disk.journal(folder)?)));
                let begun = locked(&volume).begin()?;
                all.push((serial, Arc::clone(&volume)));
                (volume, begun)
            }
        };
        drop(all);
        let (start, known) = begun;
        Some((
            Arc::new(Self { disk, serial, volume, known: Some(known), start, room: AtomicUsize::new(MOST), fresh: Mutex::default() }),
            id,
        ))
    }

    /// The number of a folder, unless it is on another volume. @param folder: where it is.
    fn place(&self, folder: &Path) -> Option<Id> {
        self.disk.place(folder).filter(|(serial, _)| *serial == self.serial).map(|(_, id)| id)
    }

    /// The same as [`View::of`] where a test has this process keep nothing. @param folder: where it is.
    #[cfg(test)]
    pub(crate) fn of_test(folder: &Path) -> Option<(Arc<Self>, Id)> {
        Self::on(disk::system()?, &VOLUMES, folder)
    }

    /// What a folder holds. @param id: its number. @param spot: where it is. @returns nothing where the disk is to be asked as it always was.
    pub(crate) fn folder(&self, id: Id, spot: Spot<'_>) -> Option<Seen> {
        if let Some(folder) = self.known.as_ref()?.folders.get(&id) {
            return Some(Seen { items: Arc::clone(folder), open: None, is_known: true });
        }
        let Listing { serial, id, items, open } = self.disk.list(spot, self.serial)?;
        let items = Arc::new(items);
        let is_here = serial == self.serial;
        if is_here {
            locked(&self.fresh).folders.push((id, Arc::clone(&items)));
        }
        Some(Seen { items, open: open.filter(|_| is_here).and_then(Opened::new), is_known: false })
    }

    /// What a file is known to hold. @param id: its number.
    pub(crate) fn text(&self, id: Id) -> Option<Arc<Text>> {
        let text = self.known.as_ref()?.texts.get(&id)?;
        if text.used.swap(self.start, Relaxed) != self.start {
            self.take_room(text.bytes.len());
        }
        Some(Arc::clone(text))
    }

    /// Whether no file of a folder holds what is looked for, as far as one look tells. @param id: the folder's number. @param needed: strings of which a match holds one, as [`needed`] gives them.
    pub(crate) fn holds_none(&self, id: Id, needed: &[Vec<u8>]) -> bool {
        let Some(digest) = self.known.as_ref().and_then(|known| known.digests.get(&id)) else { return false };
        if needed.iter().any(|one| digest.sign.may_hold(one)) {
            return false;
        }
        if digest.used.swap(self.start, Relaxed) != self.start {
            self.take_room(digest.bytes);
        }
        true
    }

    /// Reads a file to keep what it holds. @param spot: where it is. @returns nothing where it is to be read as it always was.
    pub(crate) fn read(&self, spot: Spot<'_>) -> Option<Arc<Text>> {
        let room = self.room.load(Relaxed);
        if room == 0 {
            return None;
        }
        let (serial, id, bytes) = match self.disk.read(spot, self.serial, room.min(LARGE)) {
            Ok(read) => read,
            Err(Unread::Busy(id)) => {
                return locked(&self.fresh).texts.iter().find(|(other, _)| *other == id).map(|(_, text)| Arc::clone(text));
            }
            Err(Unread::Never) => return None,
        };
        let text = Text::new(bytes);
        text.used.store(self.start, Relaxed);
        let text = Arc::new(text);
        if serial == self.serial {
            self.take_room(text.bytes.len());
            locked(&self.fresh).texts.push((id, Arc::clone(&text)));
        }
        Some(text)
    }

    /// @param bytes: so many more are kept.
    fn take_room(&self, bytes: usize) {
        let _ = self.room.try_update(Relaxed, Relaxed, |room| Some(room.saturating_sub(bytes)));
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.disk.rest();
        self.known = None;
        let fresh = std::mem::take(&mut *locked(&self.fresh));
        let is_new = !fresh.is_empty();
        locked(&self.volume).end(self.start, fresh);
        if !KEEPS.load(Relaxed) {
            return;
        }
        if is_new {
            HAS_NEWS.store(true, SeqCst);
        }
        SEARCHES.fetch_add(1, SeqCst);
        if !IS_WAITING.swap(true, SeqCst) || is_new {
            let mut watcher = locked(&WATCHER);
            match &*watcher {
                Some(watcher) => watcher.unpark(),
                None => {
                    let thread = thread::Builder::new().name("lajush-index".into()).stack_size(64 << 10).spawn(watch);
                    *watcher = thread.ok().map(|thread| thread.thread().clone());
                }
            }
        }
    }
}

/// Signs what searches find, and has their memory rest whenever they pause, until all of it is forgotten. A search that ends just as the memory is put to rest found this thread waiting and did not wake it, so it looks for one afterwards.
fn watch() {
    crate::helpers::step_back();
    let mut before = None;
    loop {
        if HAS_NEWS.swap(false, SeqCst) {
            sign(&VOLUMES);
            tidy(&VOLUMES);
        }
        if IS_WAITING.load(SeqCst) {
            let searches = SEARCHES.load(SeqCst);
            if before.replace(searches) == Some(searches) {
                rest(&VOLUMES);
                before = None;
                IS_WAITING.store(false, SeqCst);
                if SEARCHES.load(SeqCst) != searches {
                    IS_WAITING.store(true, SeqCst);
                }
            }
        }
        thread::park_timeout(if IS_WAITING.load(SeqCst) { PAUSE } else { IDLE / 5 });
        if forget(&VOLUMES, Instant::now(), IDLE, || *locked(&WATCHER) = None) {
            return;
        }
    }
}

/// Leaves the memory of all texts to the system until somebody looks at them again. @param volumes: what is known.
fn rest(volumes: &Volumes) {
    for volume in all(volumes) {
        let memory = locked(&volume).memory();
        memory.iter().for_each(block::Lent::rest);
    }
}

/// The volumes that something is known of. @param volumes: these.
fn all(volumes: &Volumes) -> Vec<Arc<Mutex<Volume>>> {
    locked(volumes).iter().map(|(_, volume)| Arc::clone(volume)).collect()
}

/// Signs the texts that are not signed yet, and then the folders that have all of theirs signed. @param volumes: what is known.
fn sign(volumes: &Volumes) {
    for volume in all(volumes) {
        let texts = locked(&volume).unsigned();
        texts.iter().for_each(|text| text.sign());
        let folders = locked(&volume).undigested();
        for whole in folders {
            let digest = whole.digest();
            locked(&volume).digest(whole, digest);
        }
    }
}

/// Puts texts together that are the last of much memory, so that the rest of it is free again. @param volumes: what is known.
fn tidy(volumes: &Volumes) {
    for volume in all(volumes) {
        let scattered = locked(&volume).scattered();
        let mut together = Filling::of(scattered.iter().map(|(_, text)| text.bytes.len()).sum());
        for (id, text) in scattered {
            let moved = Arc::new(text.moved(&mut together));
            locked(&volume).replace(id, &text, moved);
        }
    }
}

/// Forgets the volumes that nobody asked for lately. @param volumes: what is known. @param now: the time. @param idle: how long they are kept. @param at_last: done when none is left.
/// @returns whether none is left.
fn forget(volumes: &Volumes, now: Instant, idle: Duration, at_last: impl FnOnce()) -> bool {
    let mut all = locked(volumes);
    let gone: Vec<_> = all.extract_if(.., |(_, volume)| now.saturating_duration_since(locked(volume).asked) >= idle).collect();
    let is_empty = all.is_empty();
    if is_empty {
        at_last();
    }
    drop(all);
    drop(gone);
    is_empty
}

#[cfg(test)]
mod tests;
