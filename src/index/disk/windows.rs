//! Windows' answers for [`super::super::Disk`].

use std::cell::Cell;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{offset_of, size_of, zeroed};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_COMPLETE_IF_OPLOCKED, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_NO_MORE_FILES, GENERIC_READ, STATUS_OPLOCK_BREAK_IN_PROGRESS, STATUS_PENDING, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_OVERLAPPED, FILE_ID_EXTD_DIR_INFO, FILE_ID_INFO, FILE_INFO_BY_HANDLE_CLASS,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_TRAVERSE, FileAttributeTagInfo, FileIdExtdDirectoryInfo, FileIdInfo, GetDriveTypeW,
    GetFileInformationByHandleEx, GetFinalPathNameByHandleW, ReadFile, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, FSCTL_REQUEST_OPLOCK, OPLOCK_LEVEL_CACHE_HANDLE, OPLOCK_LEVEL_CACHE_READ,
    OPLOCK_LEVEL_CACHE_WRITE, READ_USN_JOURNAL_DATA_V1, REQUEST_OPLOCK_CURRENT_VERSION, REQUEST_OPLOCK_INPUT_BUFFER,
    REQUEST_OPLOCK_INPUT_FLAG_REQUEST, REQUEST_OPLOCK_OUTPUT_BUFFER, USN_JOURNAL_DATA_V1, USN_RECORD_COMMON_HEADER, USN_RECORD_V2,
    USN_RECORD_V3,
};
use windows_sys::Win32::System::Memory::VirtualUnlock;
use windows_sys::Win32::System::Threading::CreateEventW;

use super::super::block::{Bytes, Filling};
use super::super::routes::Step;
use super::super::volume::reason;
use super::super::{Change, Disk, Folder, Id, Item, Journal, Kind, Listing, Spot, Unread, locked};

/// What `GetDriveTypeW` says of a disk that stays where it is.
const FIXED: u32 = 3;
/// What the journal and the folders are read into, in words of eight bytes.
const WORDS: usize = 8 << 10;
/// More of the journal than this takes longer to read than what it would save.
const BACKLOG: i64 = 4 << 20;
/// The bit in the tag of what stands for something elsewhere, as links do.
const SURROGATE: u32 = 0x2000_0000;
/// How long it may take until a closed file is let go of, unless another program has got hold of the handle.
const PATIENCE: Duration = Duration::from_secs(2);
/// The files that a thread read are closed once the search is over, and others wait for them until then: not for longer than this, and not for more files.
const LATE: Duration = Duration::from_millis(25);
const MANY: usize = 1 << 10;
/// How long the thread stays that sees to that.
const STAY: Duration = Duration::from_secs(10);

/// The disks of the system.
pub(super) struct Windows;

/// A structure of Windows' that holds numbers only.
trait Plain: Copy {}
impl Plain for FILE_ID_INFO {}
impl Plain for FILE_ATTRIBUTE_TAG_INFO {}
impl Plain for USN_JOURNAL_DATA_V1 {}
impl Plain for USN_RECORD_COMMON_HEADER {}
impl Plain for USN_RECORD_V2 {}
impl Plain for USN_RECORD_V3 {}

/// @returns the size of a structure, as Windows' functions take it.
#[expect(clippy::cast_possible_truncation, reason = "they are some dozens of bytes")]
const fn size<T>() -> u32 {
    size_of::<T>() as u32
}

/// Reads a structure. @param bytes: what holds it. @param at: where it starts. @returns nothing if they end before it does.
fn plain<T: Plain>(bytes: &[u8], at: usize) -> Option<T> {
    let from = bytes.get(at..)?.get(..size_of::<T>())?;
    // SAFETY: there are enough bytes, and any are a value of such a structure.
    Some(unsafe { from.as_ptr().cast::<T>().read_unaligned() })
}

/// The bytes of a buffer that Windows wrote to. @param words: the buffer. @param len: so many bytes, or all.
fn bytes(words: &[u64], len: usize) -> &[u8] {
    // SAFETY: the bytes are those of the words, and all of them hold something.
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), len.min(size_of_val(words))) }
}

/// Opens a file or a folder, and lets everybody else do as they like. @param path: where it is. @param access: what for. @param flags: Windows' own.
fn open(path: &Path, access: u32, flags: u32) -> io::Result<File> {
    OpenOptions::new().access_mode(access).share_mode(7).custom_flags(flags).open(path)
}

/// Opens what an open folder lists, by the very name that it has there. @param folder: the folder. @param item: what. @param access: what for. @param options: the system's own.
fn open_in(folder: &File, item: &Item, access: u32, options: u32) -> Result<File, Unread> {
    let mut name: Vec<u16> = item.name.encode_wide().collect();
    let len = u16::try_from(size_of_val(&*name)).map_err(|_| Unread::Never)?;
    let name = UNICODE_STRING { Length: len, MaximumLength: len, Buffer: name.as_mut_ptr() };
    let what = OBJECT_ATTRIBUTES {
        Length: size::<OBJECT_ATTRIBUTES>(),
        RootDirectory: folder.as_raw_handle(),
        ObjectName: &raw const name,
        Attributes: 0,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let mut handle = null_mut();
    // SAFETY: zeros are a valid value.
    let mut state = unsafe { zeroed() };
    let options = options | FILE_COMPLETE_IF_OPLOCKED;
    // SAFETY: the folder is open, and all that is given stays until the call is over, the name behind its pointer too.
    let status =
        unsafe { NtCreateFile(&raw mut handle, access, &raw const what, &raw mut state, null(), 0, 7, FILE_OPEN, options, null(), 0) };
    if status < 0 {
        return Err(Unread::Never);
    }
    // SAFETY: the call went well, so the handle was just made, and nobody else has it.
    let file = unsafe { File::from_raw_handle(handle) };
    if status == STATUS_OPLOCK_BREAK_IN_PROGRESS { Err(Unread::Busy(item.id)) } else { Ok(file) }
}

/// The volume that something open is on, and its number there. @param file: the file or folder.
fn place(file: &File) -> Option<(u64, Id)> {
    let mut words = [0_u64; 8];
    ask(file, FileIdInfo, &mut words).ok()?;
    let info: FILE_ID_INFO = plain(bytes(&words, usize::MAX), 0)?;
    Some((info.VolumeSerialNumber, Id::from_le_bytes(info.FileId.Identifier)))
}

/// Asks about something open. @param file: that. @param what: the question. @param room: gets the answer.
fn ask(file: &File, what: FILE_INFO_BY_HANDLE_CLASS, room: &mut [u64]) -> io::Result<()> {
    let len = u32::try_from(size_of_val(room)).unwrap_or(u32::MAX);
    // SAFETY: the handle is open, and the room as large as is said.
    let done = unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), what, room.as_mut_ptr().cast(), len) };
    if done == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

impl Disk for Windows {
    /// @param folder: where it is.
    fn place(&self, folder: &Path) -> Option<(u64, Id)> {
        place(&open(folder, FILE_READ_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS).ok()?)
    }

    /// @param path: it.
    fn step(&self, path: &Path) -> Option<Step> {
        let file = match open(path, FILE_READ_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT) {
            Ok(file) => file,
            Err(e) => {
                let is_nothing =
                    matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::InvalidFilename);
                return is_nothing.then_some(Step::Nothing);
            }
        };
        let (serial, id) = place(&file)?;
        let mut words = [0_u64; 1];
        ask(&file, FileAttributeTagInfo, &mut words).ok()?;
        let info: FILE_ATTRIBUTE_TAG_INFO = plain(bytes(&words, usize::MAX), 0)?;
        let is_link = info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 && info.ReparseTag & SURROGATE != 0;
        Some(if is_link { Step::Link(serial, id, std::fs::read_link(path).ok()?) } else { Step::Here(serial, id) })
    }

    /// @param folder: where it is.
    fn journal(&self, folder: &Path) -> Option<Box<dyn Journal>> {
        let folder = open(folder, FILE_READ_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS).ok()?;
        let root = root(&folder)?;
        let name = crate::builtin_io::wide(&root);
        // SAFETY: the name ends in a NUL.
        if unsafe { GetDriveTypeW(name.as_ptr()) } != FIXED {
            return None;
        }
        let root = open(&root, FILE_TRAVERSE, FILE_FLAG_BACKUP_SEMANTICS).ok()?;
        if place(&root)?.0 != place(&folder)?.0 {
            return None;
        }
        let journal: USN_JOURNAL_DATA_V1 = {
            let mut words = [0_u64; 16];
            control(&root, FSCTL_QUERY_USN_JOURNAL, &(), &mut words).ok()?;
            plain(bytes(&words, usize::MAX), 0)?
        };
        Some(Box::new(Changes { root, id: journal.UsnJournalID, next: journal.NextUsn, room: vec![0; WORDS] }))
    }

    /// @param folder: where it is. @param serial: the volume of the open folder that lists it.
    fn list(&self, folder: Spot<'_>, serial: u64) -> Option<Listing> {
        let access = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        let (folder, serial, id) = match folder {
            Spot::In(above, item) => {
                (open_in(above, item, access, FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT).ok()?, serial, item.id)
            }
            Spot::At(path) => {
                let folder = open(path, access, FILE_FLAG_BACKUP_SEMANTICS).ok()?;
                let (serial, id) = place(&folder)?;
                (folder, serial, id)
            }
        };
        let (mut items, mut room) = (Vec::new(), NAMES.take());
        room.resize(WORDS, 0);
        let is_whole = loop {
            match ask(&folder, FileIdExtdDirectoryInfo, &mut room) {
                Ok(()) if entries(bytes(&room, usize::MAX), &mut items).is_some() => {}
                Ok(()) => break false,
                Err(e) => break e.raw_os_error() == Some(ERROR_NO_MORE_FILES.cast_signed()),
            }
        };
        NAMES.set(room);
        is_whole.then_some(Listing { serial, id, items, open: Some(folder) })
    }

    /// @param file: where it is. @param serial: the volume of the open folder that lists it. @param most: a larger one is left.
    fn read(&self, file: Spot<'_>, serial: u64, most: usize) -> Result<(u64, Id, Bytes), Unread> {
        let (file, serial, id, size) = match file {
            Spot::In(folder, item) => (open_in(folder, item, GENERIC_READ, FILE_NON_DIRECTORY_FILE)?, serial, item.id, item.size),
            Spot::At(path) => {
                let file = open(path, GENERIC_READ, FILE_FLAG_OVERLAPPED).map_err(|_| Unread::Never)?;
                let (serial, id) = place(&file).ok_or(Unread::Never)?;
                let size = file.metadata().map_err(|_| Unread::Never)?.len();
                (file, serial, id, size)
            }
        };
        let mut reader = READER.take().map_or_else(Reader::new, Some).ok_or(Unread::Never)?;
        let text = reader.read(file, usize::try_from(size).unwrap_or(usize::MAX), most);
        READER.set(Some(reader));
        Ok((serial, id, text.ok_or(Unread::Never)?))
    }

    /// @param file: which.
    fn number(&self, file: &File) -> Option<(u64, Id)> {
        place(file)
    }

    fn rest(&self) {
        CLOSER.hurry();
    }
}

/// Takes some memory out of what this process has in use. @param start: where it is. @param size: how much.
pub(super) fn rest_memory(start: *const u8, size: usize) {
    // SAFETY: it only looks at numbers. Pages that were never locked leave the working set by this, which it then calls an error.
    unsafe { VirtualUnlock(start.cast(), size) };
}

/// The root folder of the volume that a folder is on, where that has a letter. @param folder: the folder.
fn root(folder: &File) -> Option<PathBuf> {
    let mut name = vec![0_u16; 1 << 15];
    // SAFETY: the handle is open, and the room as large as is said.
    let len = unsafe { GetFinalPathNameByHandleW(folder.as_raw_handle(), name.as_mut_ptr(), 1 << 15, 0) };
    let name = String::from_utf16_lossy(name.get(..len as usize)?.get(..7)?);
    let letter = name.strip_prefix(r"\\?\")?;
    letter.ends_with(r":\").then(|| PathBuf::from(letter))
}

/// The names of a folder that Windows wrote to a buffer. @param from: the buffer. @param items: gets them. @returns nothing if they make no sense.
fn entries(from: &[u8], items: &mut Folder) -> Option<()> {
    /// A file whose bytes are elsewhere, and are fetched when it is opened.
    const AWAY: u32 = FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN;
    let mut at = 0;
    loop {
        let entry = from.get(at..)?;
        // @param offset: where a number of four bytes is.
        let number = |offset: usize| entry.get(offset..offset + 4)?.try_into().ok().map(u32::from_le_bytes);
        let attributes = number(offset_of!(FILE_ID_EXTD_DIR_INFO, FileAttributes))?;
        let len = number(offset_of!(FILE_ID_EXTD_DIR_INFO, FileNameLength))? as usize;
        let size = u64::from_le_bytes(*entry.get(offset_of!(FILE_ID_EXTD_DIR_INFO, EndOfFile)..)?.first_chunk()?);
        let id = entry.get(offset_of!(FILE_ID_EXTD_DIR_INFO, FileId)..)?.first_chunk::<16>()?;
        let name = entry.get(offset_of!(FILE_ID_EXTD_DIR_INFO, FileName)..)?.get(..len)?;
        let name = self::name(name.as_chunks::<2>().0);
        let kind = match attributes {
            some if some & (FILE_ATTRIBUTE_REPARSE_POINT | AWAY) != 0 => Kind::Other,
            some if some & FILE_ATTRIBUTE_DIRECTORY != 0 => Kind::Folder,
            _ => Kind::File,
        };
        if name != "." && name != ".." {
            items.push(Item { name, id: Id::from_le_bytes(*id), kind, size, is_hidden: attributes & FILE_ATTRIBUTE_HIDDEN != 0 });
        }
        match number(offset_of!(FILE_ID_EXTD_DIR_INFO, NextEntryOffset))? {
            0 => return Some(()),
            next => at += next as usize,
        }
    }
}

/// A name as Windows gives it. @param units: its units of two bytes.
fn name(units: &[[u8; 2]]) -> OsString {
    // @param unit: one of them. @returns it if it is ASCII.
    let ascii = |unit: &[u8; 2]| (unit[1] == 0 && unit[0].is_ascii()).then_some(char::from(unit[0]));
    let mut name = String::with_capacity(units.len());
    if units.iter().map_while(ascii).map(|one| name.push(one)).count() == units.len() {
        return name.into();
    }
    let units: Vec<u16> = units.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
    OsString::from_wide(&units)
}

/// Has a file system do something of its own. @param file: what for. @param what: the command. @param given: what it is given. @param room: gets the answer. @returns its length.
fn control<T>(file: &File, what: u32, given: &T, room: &mut [u64]) -> io::Result<usize> {
    let mut len = 0;
    let most = u32::try_from(size_of_val(room)).unwrap_or(u32::MAX);
    let given = (std::ptr::from_ref(given).cast(), size::<T>());
    // SAFETY: the handle is open, and what is given and the room are as large as is said.
    let done =
        unsafe { DeviceIoControl(file.as_raw_handle(), what, given.0, given.1, room.as_mut_ptr().cast(), most, &raw mut len, null_mut()) };
    if done == 0 { Err(io::Error::last_os_error()) } else { Ok(len as usize) }
}

/// The change journal of a volume, from some place on.
struct Changes {
    root: File,
    id: u64,
    next: i64,
    room: Vec<u64>,
}

impl Journal for Changes {
    /// @param each: gets the changes.
    fn changes(&mut self, each: &mut dyn FnMut(Change)) -> bool {
        let start = self.next;
        while self.next - start <= BACKLOG {
            let from = READ_USN_JOURNAL_DATA_V1 {
                StartUsn: self.next,
                ReasonMask: reason::ALL,
                ReturnOnlyOnClose: 0,
                Timeout: 0,
                BytesToWaitFor: 0,
                UsnJournalID: self.id,
                MinMajorVersion: 2,
                MaxMajorVersion: 3,
            };
            let Ok(len) = control(&self.root, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, &from, &mut self.room) else { return false };
            let next = self.room[0].cast_signed();
            let Some(()) = records(bytes(&self.room, len), each) else { return false };
            if next == self.next {
                return true;
            }
            self.next = next;
        }
        false
    }
}

/// The records of the journal in a buffer, after the place where the next ones are. @param from: the buffer. @param each: gets them. @returns nothing if they make no sense.
fn records(from: &[u8], each: &mut dyn FnMut(Change)) -> Option<()> {
    let mut at = size_of::<i64>();
    while at < from.len() {
        let head: USN_RECORD_COMMON_HEADER = plain(from, at)?;
        // @param offset: where the name is in the record. @param length: how long it is.
        let is_dotted =
            |offset: u16, length: u16| length >= 2 && from.get(at + usize::from(offset)..).is_some_and(|name| name.starts_with(b".\0"));
        let change = match head.MajorVersion {
            2 => {
                let record: USN_RECORD_V2 = plain(from, at)?;
                let [id, parent] = [record.FileReferenceNumber, record.ParentFileReferenceNumber].map(Id::from);
                Change { id, parent, reason: record.Reason, is_dotted: is_dotted(record.FileNameOffset, record.FileNameLength) }
            }
            3 => {
                let record: USN_RECORD_V3 = plain(from, at)?;
                let [id, parent] =
                    [record.FileReferenceNumber, record.ParentFileReferenceNumber].map(|id| Id::from_le_bytes(id.Identifier));
                Change { id, parent, reason: record.Reason, is_dotted: is_dotted(record.FileNameOffset, record.FileNameLength) }
            }
            _ => return None,
        };
        each(change);
        at += usize::try_from(head.RecordLength).ok().filter(|len| *len > 0)?;
    }
    Some(())
}

thread_local! {
    /// What this thread reads files with, and what it listed the last folder with.
    static READER: Cell<Option<Reader>> = const { Cell::new(None) };
    static NAMES: Cell<Vec<u64>> = const { Cell::new(Vec::new()) };
}

/// The state of something that Windows does with a file, before it is begun.
const fn state() -> OVERLAPPED {
    // SAFETY: zeros are a valid value.
    unsafe { zeroed() }
}

/// A file that nobody else has open or mapped. Whoever opens it waits until this handle of it is closed, and the system writes here until then, so this stays where it is.
struct Held {
    file: Option<File>,
    state: OVERLAPPED,
    answer: REQUEST_OPLOCK_OUTPUT_BUFFER,
}

impl Held {
    fn new() -> Box<Self> {
        // SAFETY: zeros are a valid value.
        let answer = unsafe { zeroed() };
        Box::new(Self { file: None, state: state(), answer })
    }

    /// Has others wait for a file. @param file: opened to be read. @returns the file, unless somebody else uses it.
    fn hold(&mut self, file: File) -> Option<&File> {
        #[expect(clippy::cast_possible_truncation, reason = "both are small")]
        let input = REQUEST_OPLOCK_INPUT_BUFFER {
            StructureVersion: REQUEST_OPLOCK_CURRENT_VERSION as u16,
            StructureLength: size_of::<REQUEST_OPLOCK_INPUT_BUFFER>() as u16,
            RequestedOplockLevel: OPLOCK_LEVEL_CACHE_READ | OPLOCK_LEVEL_CACHE_WRITE | OPLOCK_LEVEL_CACHE_HANDLE,
            Flags: REQUEST_OPLOCK_INPUT_FLAG_REQUEST,
        };
        self.state = state();
        // SAFETY: what is given and the room are as large as is said; the system has its own copy of the first, and the room and the state stay until `close` says that it is over.
        let done = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_REQUEST_OPLOCK,
                (&raw const input).cast(),
                size::<REQUEST_OPLOCK_INPUT_BUFFER>(),
                (&raw mut self.answer).cast(),
                size::<REQUEST_OPLOCK_OUTPUT_BUFFER>(),
                null_mut(),
                &raw mut self.state,
            )
        };
        let is_held = done == 0 && io::Error::last_os_error().raw_os_error() == Some(ERROR_IO_PENDING.cast_signed());
        if is_held { Some(self.file.insert(file)) } else { None }
    }

    /// Closes the file. @returns whether the system is done with this, so that it can be used again.
    fn close(&mut self) -> bool {
        if self.file.take().is_none() {
            return true;
        }
        // SAFETY: the word is there; the system may write to it at any time.
        let is_over = || unsafe { (&raw const self.state.Internal).read_volatile() } != STATUS_PENDING.cast_unsigned() as usize;
        let begun = Instant::now();
        while !is_over() {
            if begun.elapsed() > PATIENCE {
                return false;
            }
            thread::yield_now();
        }
        true
    }
}

// SAFETY: the pointers in it are the system's, which does not mind who has them.
unsafe impl Send for Held {}

/// The files that a thread has read and not closed yet, and places for others.
#[derive(Default)]
#[expect(clippy::vec_box, reason = "the system writes to each until it is closed")]
struct Late {
    files: Vec<Box<Held>>,
    free: Vec<Box<Held>>,
}

/// Closes files. @param late: those of a thread, which may go on reading.
fn close(late: &Mutex<Late>) {
    let files = std::mem::take(&mut locked(late).files);
    for mut held in files {
        if held.close() {
            locked(late).free.push(held);
        } else {
            Box::leak(held);
        }
    }
}

/// Sees to it that no file stays open for long, whatever the threads that read them wait for: the search may, for one, write to a program that wants one of the files.
struct Closer {
    state: Mutex<Closing>,
    told: Condvar,
}

#[derive(Default)]
struct Closing {
    /// The files of each thread.
    all: Vec<Weak<Mutex<Late>>>,
    /// Whether some thread has some.
    is_begun: bool,
    /// Whether the search is over.
    is_over: bool,
    /// Whether there is a thread that sees to it.
    is_there: bool,
}

static CLOSER: Closer =
    Closer { state: Mutex::new(Closing { all: Vec::new(), is_begun: false, is_over: false, is_there: false }), told: Condvar::new() };

impl Closer {
    /// Has files closed in time. @param late: those of a thread, which has had none so far. @returns false where nobody can.
    fn begin(&'static self, late: &Arc<Mutex<Late>>) -> bool {
        let mut state = locked(&self.state);
        if !state.all.iter().any(|other| other.as_ptr() == Arc::as_ptr(late)) {
            state.all.retain(|late| late.strong_count() > 0);
            state.all.push(Arc::downgrade(late));
        }
        if !state.is_there {
            state.is_there = thread::Builder::new().name("lajush-closer".into()).stack_size(64 << 10).spawn(|| self.work()).is_ok();
        }
        if state.is_there && !state.is_begun {
            (state.is_begun, state.is_over) = (true, false);
            self.told.notify_one();
        }
        state.is_there
    }

    /// Has all files closed now.
    fn hurry(&self) {
        let mut state = locked(&self.state);
        if state.is_begun && !state.is_over {
            state.is_over = true;
            self.told.notify_one();
        }
    }

    /// Closes files in time, as long as searches come.
    fn work(&self) {
        let mut state = locked(&self.state);
        loop {
            state = self.told.wait_timeout_while(state, STAY, |state| !state.is_begun).unwrap_or_else(PoisonError::into_inner).0;
            if !state.is_begun {
                state.is_there = false;
                return;
            }
            state = self.told.wait_timeout_while(state, LATE, |state| !state.is_over).unwrap_or_else(PoisonError::into_inner).0;
            state.is_begun = false;
            let all = state.all.clone();
            drop(state);
            all.iter().filter_map(Weak::upgrade).for_each(|late| close(&late));
            state = locked(&self.state);
        }
    }
}

/// What files are read with, one after the other: to make it anew takes as long as to read one.
struct Reader {
    event: OwnedHandle,
    filling: Filling,
    late: Arc<Mutex<Late>>,
}

impl Reader {
    fn new() -> Option<Self> {
        // SAFETY: it takes nothing that must be there.
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return None;
        }
        // SAFETY: the handle was just made, and nobody else has it.
        let event = unsafe { OwnedHandle::from_raw_handle(event) };
        Some(Self { event, filling: Filling::default(), late: Arc::default() })
    }

    /// Reads a file that nobody else uses, and has it closed: soon, or now if it could not be read, as it is asked for again then, by its path. @param file: the file. @param size: how long it was said to be. @param most: a longer one is left.
    fn read(&mut self, file: File, size: usize, most: usize) -> Option<Bytes> {
        let mut held = locked(&self.late).free.pop().unwrap_or_else(Held::new);
        let text = held.hold(file).and_then(|file| self.whole(file, size, most));
        let mut late = locked(&self.late);
        let is_late = text.is_some() && late.files.len() < MANY && (!late.files.is_empty() || CLOSER.begin(&self.late));
        if is_late {
            crate::helpers::afterwards(let_go);
            late.files.push(held);
        } else if held.close() {
            late.free.push(held);
        } else {
            Box::leak(held);
        }
        text
    }

    /// All that a file holds. @param file: the file. @param size: how long it was said to be. @param most: a longer one is left.
    fn whole(&mut self, file: &File, size: usize, most: usize) -> Option<Bytes> {
        if size > most {
            return None;
        }
        let room = size + 1;
        let to = self.filling.room(room);
        // SAFETY: there is so much room.
        let mut len = unsafe { self.some(file, 0, to, room) }?;
        if len <= size {
            // SAFETY: so much of the room was written.
            return Some(unsafe { self.filling.take(len) });
        }
        // SAFETY: as above, and nobody else writes there.
        let mut text = unsafe { std::slice::from_raw_parts(to, len) }.to_vec();
        while len > 0 && text.len() <= most {
            text.reserve(text.len().max(1 << 16));
            let (at, rest) = (text.len(), text.spare_capacity_mut());
            // SAFETY: there is so much room behind the text.
            len = unsafe { self.some(file, at, rest.as_mut_ptr().cast(), rest.len()) }?;
            // SAFETY: so many bytes were written there.
            unsafe { text.set_len(at + len) };
        }
        (text.len() <= most).then(|| Bytes::from(&*text))
    }

    /// Reads once, and waits for it. # Safety: there must be room for `most` bytes.
    /// @param file: the file. @param from: where. @param to: gets it. @param most: so much at most. @returns how much came: nothing at the end.
    unsafe fn some(&self, file: &File, from: usize, to: *mut u8, most: usize) -> Option<usize> {
        let mut state = state();
        state.hEvent = self.event.as_raw_handle();
        state.Anonymous.Anonymous.Offset = u32::try_from(from).ok()?;
        let most = u32::try_from(most).unwrap_or(u32::MAX);
        let mut len = 0;
        let is_end = || io::Error::last_os_error().raw_os_error() == Some(ERROR_HANDLE_EOF.cast_signed());
        // SAFETY: there is so much room, as the caller says, and both it and the state stay until the wait below is over.
        let done = unsafe { ReadFile(file.as_raw_handle(), to, most, null_mut(), &raw mut state) };
        if done == 0 && io::Error::last_os_error().raw_os_error() != Some(ERROR_IO_PENDING.cast_signed()) {
            return is_end().then_some(0);
        }
        // SAFETY: the state is that of what was just started with this file.
        let done = unsafe { GetOverlappedResult(file.as_raw_handle(), &raw const state, &raw mut len, 1) };
        if done == 0 { is_end().then_some(0) } else { Some(len as usize) }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        close(&self.late);
    }
}

/// Closes the files that this thread has read.
fn let_go() {
    if let Some(reader) = READER.take() {
        close(&reader.late);
        READER.set(Some(reader));
    }
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
