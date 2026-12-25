//! The names and texts below the folders that were searched, kept in the server so that the next search need not ask the disk for them again.
//! Only on Windows, where to open a file costs most; its change journal says before each search what is no longer so. See docs/architecture.md.

mod disk;
mod sign;
mod volume;

use std::ffi::OsString;
use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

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
pub(crate) struct Item {
    pub(crate) name: OsString,
    pub(crate) id: Id,
    pub(crate) kind: Kind,
}

/// What a folder holds, in the order the disk lists it.
pub(crate) type Folder = Vec<Item>;

/// Something to read, and where it is.
#[derive(Clone, Copy)]
#[cfg_attr(not(windows), allow(dead_code, reason = "only Windows' disks are asked"))]
pub(crate) struct Spot<'a> {
    pub(crate) path: &'a Path,
    /// The open folder that listed it, and the number that it is listed with. It opens faster from there, and whoever took its name since is told by the journal.
    pub(crate) listed: Option<(&'a File, Id)>,
}

impl<'a> Spot<'a> {
    /// @param path: where something is that no open folder has listed.
    pub(crate) const fn at(path: &'a Path) -> Self {
        Self { path, listed: None }
    }
}

/// A folder as the disk has it: its volume and its number there, what it holds, and, while it is open, itself.
struct Listing {
    serial: u64,
    id: Id,
    items: Folder,
    open: Option<File>,
}

/// A folder as a search has it.
#[derive(Clone)]
pub(crate) struct Seen {
    pub(crate) items: Arc<Folder>,
    /// It itself, where this search has listed it.
    open: Option<Arc<File>>,
}

impl Seen {
    /// Something that the folder holds. @param item: which. @param path: where it is.
    pub(crate) fn spot<'a>(&'a self, item: &Item, path: &'a Path) -> Spot<'a> {
        Spot { path, listed: self.open.as_deref().map(|folder| (folder, item.id)) }
    }
}

/// What a file holds.
pub(crate) struct Text {
    pub(crate) bytes: Box<[u8]>,
    /// Made once the search that read the file is over.
    sign: OnceLock<Sign>,
    /// When it was last asked for, in searches of its volume.
    used: AtomicU64,
}

impl Text {
    /// @param bytes: what the file holds.
    fn new(bytes: Box<[u8]>) -> Self {
        Self { sign: OnceLock::new(), bytes, used: AtomicU64::new(0) }
    }

    /// Notes what it holds, for [`Text::may_hold`].
    fn sign(&self) {
        self.sign.get_or_init(|| Sign::of(&self.bytes));
    }

    /// Whether it may hold one of some strings. @param any: the strings, as [`needed`] gives them.
    pub(crate) fn may_hold(&self, any: &[Vec<u8>]) -> bool {
        self.sign.get().is_none_or(|sign| any.iter().any(|one| sign.may_hold(one)))
    }
}

/// What a volume's change journal says of one file or folder: its number, that of the folder it is in, and Windows' reasons for the record.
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
    /// The journal of the volume that a folder is on, from now on. @param folder: where it is.
    fn journal(&self, folder: &Path) -> Option<Box<dyn Journal>>;
    /// What a folder holds. @param folder: where it is. @param serial: the volume of the open folder that lists it, if one does.
    fn list(&self, folder: Spot<'_>, serial: u64) -> Option<Listing>;
    /// What a file holds that nobody else has open or mapped, as it can change without a word else. @param file: where it is. @param serial: the volume of the open folder that lists it, if one does. @param most: a larger one is left.
    /// @returns the volume, its number there, and the bytes.
    fn read(&self, file: Spot<'_>, serial: u64, most: usize) -> Option<(u64, Id, Box<[u8]>)>;
}

/// Has this process keep what it finds.
pub(crate) fn keep() {
    KEEPS.store(true, Relaxed);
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

    /// What a folder holds. @param id: its number. @param spot: where it is. @returns nothing where the disk is to be asked as it always was.
    pub(crate) fn folder(&self, id: Id, spot: Spot<'_>) -> Option<Seen> {
        if let Some(folder) = self.known.as_ref()?.folders.get(&id) {
            return Some(Seen { items: Arc::clone(folder), open: None });
        }
        let Listing { serial, id, items, open } = self.disk.list(spot, self.serial)?;
        let items = Arc::new(items);
        let is_here = serial == self.serial;
        if is_here {
            locked(&self.fresh).folders.push((id, Arc::clone(&items)));
        }
        Some(Seen { items, open: open.filter(|_| is_here).map(Arc::new) })
    }

    /// What a file is known to hold. @param id: its number.
    pub(crate) fn text(&self, id: Id) -> Option<Arc<Text>> {
        let text = self.known.as_ref()?.texts.get(&id)?;
        if text.used.swap(self.start, Relaxed) != self.start {
            self.take_room(text.bytes.len());
        }
        Some(Arc::clone(text))
    }

    /// Reads a file to keep what it holds. @param spot: where it is. @returns nothing where it is to be read as it always was.
    pub(crate) fn read(&self, spot: Spot<'_>) -> Option<Arc<Text>> {
        let room = self.room.load(Relaxed);
        if room == 0 {
            return None;
        }
        let (serial, id, bytes) = self.disk.read(spot, self.serial, room.min(LARGE))?;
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
        self.known = None;
        let fresh = std::mem::take(&mut *locked(&self.fresh));
        let is_more = !fresh.is_empty();
        crate::laps::time(8, || locked(&self.volume).end(self.start, fresh));
        if is_more && KEEPS.load(Relaxed) {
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

/// Signs what searches find, until all of it is forgotten.
fn watch() {
    disk::step_back();
    loop {
        sign(&VOLUMES);
        thread::park_timeout(IDLE / 5);
        if forget(&VOLUMES, Instant::now(), IDLE, || *locked(&WATCHER) = None) {
            return;
        }
    }
}

/// Signs the texts that are not signed yet. @param volumes: what is known.
fn sign(volumes: &Volumes) {
    let all: Vec<_> = locked(volumes).iter().map(|(_, volume)| Arc::clone(volume)).collect();
    for volume in all {
        let texts = locked(&volume).unsigned();
        texts.iter().for_each(|text| text.sign());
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

/// What a search is given of a file it comes to: who that is, and what is known.
pub(crate) struct Kept {
    view: Arc<View>,
    text: Option<Arc<Text>>,
    /// The open folder that lists it, and its number there.
    listed: Option<(Arc<File>, Id)>,
}

impl Kept {
    /// @param view: what is known. @param text: what the file is known to hold. @param folder: the folder that lists it. @param item: what it is there.
    pub(crate) fn new(view: Arc<View>, text: Option<Arc<Text>>, folder: &Seen, item: &Item) -> Self {
        let listed = folder.open.as_ref().filter(|_| text.is_none()).map(|open| (Arc::clone(open), item.id));
        Self { view, text, listed }
    }

    /// How long the file is known to be.
    pub(crate) fn len(&self) -> Option<u64> {
        self.text.as_ref().map(|text| text.bytes.len() as u64)
    }

    /// What the file holds. @param path: where it is. @returns nothing where it is to be read as it always was.
    pub(crate) fn text(&self, path: &Path) -> Option<Arc<Text>> {
        let spot = Spot { path, listed: self.listed.as_ref().map(|(folder, id)| (&**folder, *id)) };
        self.text.clone().or_else(|| self.view.read(spot))
    }
}

#[cfg(test)]
mod tests;
