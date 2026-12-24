//! The names and texts below the folders that were searched, kept in the server so that the next search need not ask the disk for them again.
//! Only on Windows, where to open a file costs most; its change journal says before each search what is no longer so. See docs/architecture.md.

mod disk;
mod sign;
mod volume;

use std::ffi::OsString;
use std::fs::FileType;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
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
/// Whether a thread waits to forget what nobody asks for.
static IS_WATCHED: AtomicBool = AtomicBool::new(false);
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

/// What a file holds.
pub(crate) struct Text {
    pub(crate) bytes: Box<[u8]>,
    sign: Sign,
    /// When it was last asked for, in searches of its volume.
    used: AtomicU64,
}

impl Text {
    /// @param bytes: what the file holds.
    fn new(bytes: Vec<u8>) -> Self {
        Self { sign: Sign::of(&bytes), bytes: bytes.into(), used: AtomicU64::new(0) }
    }

    /// Whether it may hold one of some strings. @param any: the strings, as [`needed`] gives them.
    pub(crate) fn may_hold(&self, any: &[Vec<u8>]) -> bool {
        any.iter().any(|one| self.sign.may_hold(one))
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
    /// What a folder holds. @param folder: where it is. @returns the volume, its number there, and the names.
    fn list(&self, folder: &Path) -> Option<(u64, Id, Folder)>;
    /// What a file holds that nobody else has open or mapped, as it can change without a word else. @param file: where it is. @param most: a larger one is left.
    /// @returns the volume, its number there, and the bytes.
    fn read(&self, file: &Path, most: usize) -> Option<(u64, Id, Vec<u8>)>;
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

    /// What a folder holds. @param id: its number. @param path: where it is. @returns nothing where the disk is to be asked as it always was.
    pub(crate) fn folder(&self, id: Id, path: &Path) -> Option<Arc<Folder>> {
        if let Some(folder) = self.known.as_ref()?.folders.get(&id) {
            return Some(Arc::clone(folder));
        }
        let (serial, id, folder) = self.disk.list(path)?;
        let folder = Arc::new(folder);
        if serial == self.serial {
            locked(&self.fresh).folders.push((id, Arc::clone(&folder)));
        }
        Some(folder)
    }

    /// What a file is known to hold. @param id: its number.
    pub(crate) fn text(&self, id: Id) -> Option<Arc<Text>> {
        let text = self.known.as_ref()?.texts.get(&id)?;
        if text.used.swap(self.start, Relaxed) != self.start {
            self.take_room(text.bytes.len());
        }
        Some(Arc::clone(text))
    }

    /// Reads a file to keep what it holds. @param path: where it is. @returns nothing where it is to be read as it always was.
    pub(crate) fn read(&self, path: &Path) -> Option<Arc<Text>> {
        let room = self.room.load(Relaxed);
        if room == 0 {
            return None;
        }
        let (serial, id, bytes) = self.disk.read(path, room.min(LARGE))?;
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
        locked(&self.volume).end(self.start, fresh);
        if is_more && KEEPS.load(Relaxed) && !IS_WATCHED.swap(true, Relaxed) {
            let watch = || {
                while !forget(&VOLUMES, Instant::now(), IDLE, || IS_WATCHED.store(false, Relaxed)) {
                    thread::sleep(IDLE / 5)
                }
            };
            if thread::Builder::new().name("lajush-index".into()).stack_size(64 << 10).spawn(watch).is_err() {
                IS_WATCHED.store(false, Relaxed);
            }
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

/// What a search is given of a file it comes to: who that is, and what is known.
pub(crate) struct Kept {
    view: Arc<View>,
    text: Option<Arc<Text>>,
}

impl Kept {
    /// @param view: what is known. @param text: what the file is known to hold.
    pub(crate) const fn new(view: Arc<View>, text: Option<Arc<Text>>) -> Self {
        Self { view, text }
    }

    /// How long the file is known to be.
    pub(crate) fn len(&self) -> Option<u64> {
        self.text.as_ref().map(|text| text.bytes.len() as u64)
    }

    /// What the file holds. @param path: where it is. @returns nothing where it is to be read as it always was.
    pub(crate) fn text(&self, path: &Path) -> Option<Arc<Text>> {
        self.text.clone().or_else(|| self.view.read(path))
    }
}

/// The system's kind for a file or a folder that the index lists. @param kind: which. @returns nothing for others, which only the disk can tell.
pub(crate) fn file_type(kind: Kind) -> Option<FileType> {
    /// A file's, and a folder's.
    static KINDS: OnceLock<Option<[FileType; 2]>> = OnceLock::new();
    let [file, folder] = (*KINDS.get_or_init(|| {
        let program = crate::self_exe::path().ok()?;
        // @param path: something of that kind.
        let kind = |path: &Path| path.metadata().ok().map(|meta| meta.file_type());
        Some([kind(&program)?, kind(program.parent()?)?])
    }))?;
    match kind {
        Kind::File => Some(file),
        Kind::Folder => Some(folder),
        Kind::Other => None,
    }
}

#[cfg(test)]
mod tests;
