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

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_NO_MORE_FILES, GENERIC_READ, UNICODE_STRING, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_ID_EXTD_DIR_INFO, FILE_ID_INFO,
    FILE_INFO_BY_HANDLE_CLASS, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_TRAVERSE, FileIdExtdDirectoryInfo, FileIdInfo,
    GetDriveTypeW, GetFileInformationByHandleEx, GetFinalPathNameByHandleW, ReadFile, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, FSCTL_REQUEST_OPLOCK, OPLOCK_LEVEL_CACHE_READ, OPLOCK_LEVEL_CACHE_WRITE,
    READ_USN_JOURNAL_DATA_V1, REQUEST_OPLOCK_CURRENT_VERSION, REQUEST_OPLOCK_INPUT_BUFFER, REQUEST_OPLOCK_INPUT_FLAG_REQUEST,
    REQUEST_OPLOCK_OUTPUT_BUFFER, USN_JOURNAL_DATA_V1, USN_RECORD_COMMON_HEADER, USN_RECORD_V2, USN_RECORD_V3,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST, WaitForSingleObject,
};

use super::super::volume::reason;
use super::super::{Change, Disk, Folder, Id, Item, Journal, Kind, Listing, Spot};

/// What `GetDriveTypeW` says of a disk that stays where it is.
const FIXED: u32 = 3;
/// What the journal and the folders are read into, in words of eight bytes.
const WORDS: usize = 8 << 10;
/// More of the journal than this takes longer to read than what it would save.
const BACKLOG: i64 = 4 << 20;
/// Most files are no longer than this, and are read at once without being asked how long they are.
const ROOM: usize = 64 << 10;
/// So many milliseconds pass at most until a closed file is let go of, unless another program has got hold of the handle.
const PATIENCE: u32 = 2_000;

/// The disks of the system.
pub(super) struct Windows;

/// A structure of Windows' that holds numbers only.
trait Plain: Copy {}
impl Plain for FILE_ID_INFO {}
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

/// Opens what an open folder lists, by the very name that it has there. @param spot: where it is. @param access: what for. @param options: the system's own.
/// @returns it with its number; nothing if no open folder lists it.
fn open_listed(spot: Spot<'_>, access: u32, options: u32) -> Option<io::Result<(File, Id)>> {
    let (folder, id) = spot.listed?;
    let mut name: Vec<u16> = spot.path.file_name()?.encode_wide().collect();
    let len = u16::try_from(size_of_val(&*name)).ok()?;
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
    // SAFETY: the folder is open, and all that is given stays until the call is over, the name behind its pointer too.
    let status =
        unsafe { NtCreateFile(&raw mut handle, access, &raw const what, &raw mut state, null(), 0, 7, FILE_OPEN, options, null(), 0) };
    if status != 0 {
        return Some(Err(io::Error::from(io::ErrorKind::Other)));
    }
    // SAFETY: the handle was just made, and nobody else has it.
    Some(Ok((unsafe { File::from_raw_handle(handle) }, id)))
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
        crate::laps::time(0, || self.list_it(folder, serial))
    }

    /// @param file: where it is. @param serial: the volume of the open folder that lists it. @param most: a larger one is left.
    fn read(&self, file: Spot<'_>, serial: u64, most: usize) -> Option<(u64, Id, Box<[u8]>)> {
        let (file, serial, id) = if let Some(opened) = crate::laps::time(1, || open_listed(file, GENERIC_READ, FILE_NON_DIRECTORY_FILE)) {
            let (file, id) = opened.ok()?;
            (file, serial, id)
        } else {
            let file = open(file.path, GENERIC_READ, FILE_FLAG_OVERLAPPED).ok()?;
            let (serial, id) = place(&file)?;
            (file, serial, id)
        };
        let mut reader = READER.take().map_or_else(Reader::new, Some)?;
        let is_held = crate::laps::time(2, || reader.hold(&file));
        let text = if is_held { crate::laps::time(3, || reader.whole(&file, most)) } else { None };
        crate::laps::time(5, || drop(file));
        if !is_held || reader.held.is_over() {
            READER.set(Some(reader));
        } else {
            Box::leak(reader);
        }
        Some((serial, id, text?))
    }
}

impl Windows {
    fn list_it(&self, folder: Spot<'_>, serial: u64) -> Option<Listing> {
        let access = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        let (folder, serial, id) = if let Some(opened) = open_listed(folder, access, FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT) {
            let (folder, id) = opened.ok()?;
            (folder, serial, id)
        } else {
            let folder = open(folder.path, access, FILE_FLAG_BACKUP_SEMANTICS).ok()?;
            let (serial, id) = place(&folder)?;
            (folder, serial, id)
        };
        let (mut items, mut room) = (Vec::new(), vec![0; WORDS]);
        loop {
            match ask(&folder, FileIdExtdDirectoryInfo, &mut room) {
                Ok(()) => entries(bytes(&room, usize::MAX), &mut items)?,
                Err(e) if e.raw_os_error() == Some(ERROR_NO_MORE_FILES.cast_signed()) => {
                    return Some(Listing { serial, id, items, open: Some(folder) });
                }
                Err(_) => return None,
            }
        }
    }
}

/// Lets this thread work only while nobody else wants to.
pub(super) fn step_back() {
    // SAFETY: it takes a word for the calling thread, and a number.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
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
        let id = entry.get(offset_of!(FILE_ID_EXTD_DIR_INFO, FileId)..)?.first_chunk::<16>()?;
        let name = entry.get(offset_of!(FILE_ID_EXTD_DIR_INFO, FileName)..)?.get(..len)?;
        let name: Vec<u16> = name.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        let kind = match attributes {
            some if some & (FILE_ATTRIBUTE_REPARSE_POINT | AWAY) != 0 => Kind::Other,
            some if some & FILE_ATTRIBUTE_DIRECTORY != 0 => Kind::Folder,
            _ => Kind::File,
        };
        if name != [0x2e] && name != [0x2e, 0x2e] {
            items.push(Item { name: OsString::from_wide(&name), id: Id::from_le_bytes(*id), kind });
        }
        match number(offset_of!(FILE_ID_EXTD_DIR_INFO, NextEntryOffset))? {
            0 => return Some(()),
            next => at += next as usize,
        }
    }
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
        let change = match head.MajorVersion {
            2 => {
                let record: USN_RECORD_V2 = plain(from, at)?;
                Change { id: record.FileReferenceNumber.into(), parent: record.ParentFileReferenceNumber.into(), reason: record.Reason }
            }
            3 => {
                let record: USN_RECORD_V3 = plain(from, at)?;
                let [id, parent] =
                    [record.FileReferenceNumber, record.ParentFileReferenceNumber].map(|id| Id::from_le_bytes(id.Identifier));
                Change { id, parent, reason: record.Reason }
            }
            _ => return None,
        };
        each(change);
        at += usize::try_from(head.RecordLength).ok().filter(|len| *len > 0)?;
    }
    Some(())
}

/// Something that goes on with a file, and what tells when it is over.
struct Pending {
    state: OVERLAPPED,
    _event: OwnedHandle,
}

impl Pending {
    fn new() -> Option<Self> {
        // SAFETY: it takes nothing that must be there.
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return None;
        }
        // SAFETY: the handle was just made, and nobody else has it.
        let owned = unsafe { OwnedHandle::from_raw_handle(event) };
        // SAFETY: zeros are a valid value.
        let mut state: OVERLAPPED = unsafe { zeroed() };
        state.hEvent = event;
        Some(Self { state, _event: owned })
    }

    /// Waits until it is over, for as long as [`PATIENCE`]. @returns whether it is.
    fn is_over(&self) -> bool {
        // SAFETY: the event is this one's own.
        unsafe { WaitForSingleObject(self.state.hEvent, PATIENCE) == WAIT_OBJECT_0 }
    }
}

thread_local! {
    /// What this thread read the last file with.
    static READER: Cell<Option<Box<Reader>>> = const { Cell::new(None) };
}

/// What files are read with, one after the other: to make it anew takes as long as to read one. The system writes to it until what goes on is over, so it stays where it is.
struct Reader {
    /// The system's word that nobody else has the file open or mapped, which holds up whoever opens it until this handle of it is closed.
    held: Pending,
    given: (REQUEST_OPLOCK_INPUT_BUFFER, REQUEST_OPLOCK_OUTPUT_BUFFER),
    read: Pending,
    room: Box<[u8]>,
}

impl Reader {
    fn new() -> Option<Box<Self>> {
        #[expect(clippy::cast_possible_truncation, reason = "both are small")]
        let input = REQUEST_OPLOCK_INPUT_BUFFER {
            StructureVersion: REQUEST_OPLOCK_CURRENT_VERSION as u16,
            StructureLength: size_of::<REQUEST_OPLOCK_INPUT_BUFFER>() as u16,
            RequestedOplockLevel: OPLOCK_LEVEL_CACHE_READ | OPLOCK_LEVEL_CACHE_WRITE,
            Flags: REQUEST_OPLOCK_INPUT_FLAG_REQUEST,
        };
        // SAFETY: zeros are a valid value.
        let output = unsafe { zeroed() };
        Some(Box::new(Self { held: Pending::new()?, given: (input, output), read: Pending::new()?, room: vec![0; ROOM].into() }))
    }

    /// Has others wait for a file. @param file: opened to be read. @returns false if somebody uses it.
    fn hold(&mut self, file: &File) -> bool {
        let (input, output) = (&raw const self.given.0, &raw mut self.given.1);
        // SAFETY: what is given, the room and the state are as large as is said, and stay until the file is closed and `held` is over.
        let done = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_REQUEST_OPLOCK,
                input.cast(),
                size::<REQUEST_OPLOCK_INPUT_BUFFER>(),
                output.cast(),
                size::<REQUEST_OPLOCK_OUTPUT_BUFFER>(),
                null_mut(),
                &raw mut self.held.state,
            )
        };
        done == 0 && io::Error::last_os_error().raw_os_error() == Some(ERROR_IO_PENDING.cast_signed())
    }

    /// All that a file holds. @param file: the file. @param most: a larger one is left.
    fn whole(&mut self, file: &File, most: usize) -> Option<Box<[u8]>> {
        let room = self.room.as_mut_ptr();
        // SAFETY: the room is this one's own, and that long.
        let len = unsafe { self.some(file, 0, room, ROOM) }?;
        if len < ROOM {
            return crate::laps::time(4, || (len <= most).then(|| self.room[..len].into()));
        }
        let len = usize::try_from(file.metadata().ok()?.len()).ok().filter(|len| *len <= most)?;
        let mut text = Vec::with_capacity(len);
        text.extend_from_slice(self.room.get(..len.min(ROOM))?);
        while text.len() < len {
            let (at, rest) = (text.len(), text.spare_capacity_mut().as_mut_ptr());
            // SAFETY: there is so much room behind the text.
            let more = unsafe { self.some(file, at, rest.cast(), len - at) }?;
            if more == 0 {
                return None;
            }
            // SAFETY: so many bytes were written there.
            unsafe { text.set_len(at + more) };
        }
        Some(text.into())
    }

    /// Reads once, and waits for it. @param file: the file. @param from: where. @param to: gets it. @param most: so much at most. @returns how much came: nothing at the end.
    /// # Safety
    /// There must be room for `most` bytes.
    unsafe fn some(&mut self, file: &File, from: usize, to: *mut u8, most: usize) -> Option<usize> {
        let state = &raw mut self.read.state;
        let most = u32::try_from(most).unwrap_or(u32::MAX);
        let mut len = 0;
        let is_end = || io::Error::last_os_error().raw_os_error() == Some(ERROR_HANDLE_EOF.cast_signed());
        // SAFETY: there is so much room, as the caller says, and both it and the state stay until the wait below is over.
        let done = unsafe {
            (*state).Anonymous.Anonymous.Offset = u32::try_from(from).ok()?;
            ReadFile(file.as_raw_handle(), to, most, null_mut(), state)
        };
        if done == 0 && io::Error::last_os_error().raw_os_error() != Some(ERROR_IO_PENDING.cast_signed()) {
            return is_end().then_some(0);
        }
        // SAFETY: the state is that of what was just started with this file.
        let done = unsafe { GetOverlappedResult(file.as_raw_handle(), state, &raw mut len, 1) };
        if done == 0 { is_end().then_some(0) } else { Some(len as usize) }
    }
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
