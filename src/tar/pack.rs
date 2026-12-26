//! Archives made of files that helpers open and read ahead, the same to the last bit as those of GNU `tar`. Only a command line with nothing unusual in it is taken.

use std::collections::{HashMap, VecDeque};
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::{self, IoSlice, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use brush_core::rawbytes;

use super::{BLOCK, RECORD, into, left_out, padding};
use crate::ahead::names;
use crate::ahead::parts::while_read;
use crate::ahead::{Desk, Folder, Reads};
use crate::builtin_io::{BROKEN_PIPE_STATUS, os_error_text};
use crate::gzip::blocks;
use crate::gzip::packer::Packer;
use crate::input::Source;
use crate::ls::win::account;
use crate::stop::Here;
use crate::tool::{Io, broken_pipe};
use crate::xz;

/// How large a file may be that a helper reads whole.
const SMALL: usize = 1 << 17;

/// How many files are asked for ahead of the one that is written.
const AHEAD: usize = 128;

/// How much is gathered before it is written, and from how much on a file's bytes are written from where they are.
const GATHERED: usize = 1 << 17;
const APART: usize = 1 << 14;

/// How much a file is told at once to take from another: little enough that a command told to stop does so.
const HANDED_ON: usize = 32 << 20;

/// How long the names in a header may be.
const NAME: usize = 100;

/// What a command line asks for.
#[derive(Default)]
struct Plan {
    file: Option<String>,
    /// What packs the archive: the letter of its option.
    packer: Option<char>,
    is_verbose: bool,
    excludes: Vec<String>,
    /// What to pack, each with the folder it is in.
    names: Vec<(Option<String>, String)>,
    folder: Option<String>,
    /// Whether `-c` was there.
    is_made: bool,
}

impl Plan {
    /// Reads a command line. @param args: it. @returns nothing if anything in it is unusual.
    fn read(args: &[&str]) -> Option<Self> {
        let mut plan = Self::default();
        let mut owed = VecDeque::new();
        let (mut ends, mut is_folder_used) = (false, true);
        for (at, &arg) in args.iter().enumerate() {
            if let Some(letter) = owed.pop_front() {
                is_folder_used &= letter != 'C';
                plan.operand(letter, arg)?;
                continue;
            }
            let is_old = at == 0 && !arg.starts_with('-');
            if ends || !(is_old || arg.starts_with('-')) {
                plan.names.push((plan.folder.clone(), arg.to_owned()));
                is_folder_used = true;
                continue;
            }
            let Some(long) = arg.strip_prefix("--") else {
                let mut letters = arg.trim_start_matches('-').chars();
                while let Some(letter) = letters.next() {
                    match letter {
                        'c' if !plan.is_made => plan.is_made = true,
                        'z' | 'j' | 'J' if plan.packer.is_none() => plan.packer = Some(letter),
                        'v' if !plan.is_verbose => plan.is_verbose = true,
                        'p' => {}
                        'f' | 'C' if is_old || letters.as_str().is_empty() => owed.push_back(letter),
                        'f' | 'C' => {
                            is_folder_used &= letter != 'C';
                            plan.operand(letter, letters.as_str())?;
                            break;
                        }
                        _ => return None,
                    }
                }
                continue;
            };
            let (name, value) = long.split_once('=').map_or((long, None), |(name, value)| (name, Some(value)));
            let letter = match name {
                "" if value.is_none() => {
                    ends = true;
                    continue;
                }
                "create" if value.is_none() && !plan.is_made => {
                    plan.is_made = true;
                    continue;
                }
                "gzip" | "bzip2" | "xz" if value.is_none() && plan.packer.is_none() => {
                    plan.packer = match name {
                        "gzip" => Some('z'),
                        "bzip2" => Some('j'),
                        _ => Some('J'),
                    };
                    continue;
                }
                "verbose" if value.is_none() && !plan.is_verbose => {
                    plan.is_verbose = true;
                    continue;
                }
                "file" => 'f',
                "directory" => 'C',
                "exclude" => 'e',
                _ => return None,
            };
            is_folder_used &= letter != 'C';
            match value {
                Some(value) => plan.operand(letter, value)?,
                None => owed.push_back(letter),
            }
        }
        (plan.is_made && owed.is_empty() && is_folder_used && !plan.names.is_empty()).then_some(plan)
    }

    /// Takes an option's operand. @param letter: the option. @param operand: it. @returns nothing if it is unusual.
    fn operand(&mut self, letter: char, operand: &str) -> Option<()> {
        match letter {
            'f' => (!operand.is_empty() && !operand.contains(':') && self.file.replace(operand.to_owned()).is_none()).then_some(()),
            'C' => {
                self.folder = Some(into(self.folder.as_deref(), operand));
                (!operand.is_empty()).then_some(())
            }
            _ => {
                self.excludes.push(operand.to_owned());
                (self.names.is_empty() && !operand.is_empty() && !operand.ends_with('/') && !operand.contains('\\')).then_some(())
            }
        }
    }
}

/// Where a file is: in a folder that is open, or by its whole path.
struct Spot {
    folder: Option<Arc<File>>,
    name: CString,
}

impl Spot {
    /// The number that the system's calls take for the folder.
    fn folder(&self) -> i32 {
        self.folder.as_ref().map_or(libc::AT_FDCWD, |folder| folder.as_raw_fd())
    }

    /// What the system says of the file itself, not of what it leads to.
    fn facts(&self) -> io::Result<Facts> {
        // SAFETY: a structure of zeros is a valid one, the path ends in a NUL, and both are there for the call.
        let (done, stat) = unsafe {
            let mut stat: libc::stat = std::mem::zeroed();
            (libc::fstatat(self.folder(), self.name.as_ptr(), &raw mut stat, libc::AT_SYMLINK_NOFOLLOW), stat)
        };
        if done == 0 { Ok(Facts::of(&stat)) } else { Err(io::Error::last_os_error()) }
    }

    /// Opens the file. @param how: more flags.
    fn open(&self, how: i32) -> io::Result<File> {
        let how = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC | how;
        // SAFETY: only reads the path.
        let file = unsafe { libc::openat(self.folder(), self.name.as_ptr(), how) };
        // SAFETY: the descriptor is new and nobody else's.
        if file < 0 { Err(io::Error::last_os_error()) } else { Ok(unsafe { File::from_raw_fd(file) }) }
    }

    /// Where the link leads.
    fn target(&self) -> io::Result<Vec<u8>> {
        let mut room = vec![0_u8; 256];
        loop {
            // SAFETY: the system writes at most as much as there is room for.
            let got = unsafe { libc::readlinkat(self.folder(), self.name.as_ptr(), room.as_mut_ptr().cast(), room.len()) };
            let got = usize::try_from(got).map_err(|_| io::Error::last_os_error())?;
            if got < room.len() {
                room.truncate(got);
                return Ok(room);
            }
            room.resize(room.len() * 4, 0);
        }
    }
}

/// What an archive holds of a file besides its name and content, and what tells whether it changed.
#[derive(Clone, Copy)]
struct Facts {
    mode: u32,
    uid: u32,
    gid: u32,
    size: u64,
    mtime: i64,
    changed: (i64, i64),
    links: u64,
    number: (u64, u64),
    device: u64,
}

impl Facts {
    /// @param stat: what the system says.
    const fn of(stat: &libc::stat) -> Self {
        Self {
            mode: stat.st_mode,
            uid: stat.st_uid,
            gid: stat.st_gid,
            size: stat.st_size.cast_unsigned(),
            mtime: stat.st_mtime,
            changed: (stat.st_ctime, stat.st_ctime_nsec),
            #[allow(clippy::unnecessary_cast, reason = "it is as wide as that on some processors only")]
            links: stat.st_nlink as u64,
            number: (stat.st_dev, stat.st_ino),
            device: stat.st_rdev,
        }
    }

    /// What the system says of an open file. @param file: it.
    fn of_file(file: &File) -> io::Result<Self> {
        // SAFETY: a structure of zeros is a valid one, and it and the descriptor are there for the call.
        let (done, stat) = unsafe {
            let mut stat: libc::stat = std::mem::zeroed();
            (libc::fstat(file.as_raw_fd(), &raw mut stat), stat)
        };
        if done == 0 { Ok(Self::of(&stat)) } else { Err(io::Error::last_os_error()) }
    }

    /// Whether it is of a kind. @param kind: one of `S_IF…`.
    const fn is(&self, kind: u32) -> bool {
        self.mode & libc::S_IFMT == kind
    }

    /// Whether a file was written to since. @param file: it.
    fn are_old(&self, file: &File) -> bool {
        Self::of_file(file).is_ok_and(|now| now.changed != self.changed || now.size > self.size)
    }
}

/// What a file holds.
enum Body {
    /// Nothing that an archive keeps.
    Nothing,
    Link(Vec<u8>),
    /// All its bytes, and whether it changed meanwhile.
    Whole(Vec<u8>, bool),
    /// More than a helper reads.
    Long(File),
}

/// Why a file cannot be packed: what could not be done, and what the system said.
struct Refused(&'static str, io::Error);

/// What is known of a file once it was looked at.
#[derive(Default)]
struct Found(Option<Result<(Facts, Body), Refused>>);

/// How files are read.
#[derive(Default)]
struct Reader {
    /// Memory of files that are written.
    rooms: Mutex<Vec<Vec<u8>>>,
}

impl Reader {
    /// Looks at a file, and reads it if it is small. @param spot: where it is.
    fn look(&self, spot: &Spot) -> Result<(Facts, Body), Refused> {
        let mut facts = spot.facts().map_err(|e| Refused("stat", e))?;
        if facts.is(libc::S_IFLNK) {
            return Ok((facts, Body::Link(spot.target().map_err(|e| Refused("readlink", e))?)));
        }
        if !facts.is(libc::S_IFREG) {
            return Ok((facts, Body::Nothing));
        }
        let file = spot.open(0).map_err(|e| Refused("open", e))?;
        facts = Facts::of_file(&file).map_err(|e| Refused("stat", e))?;
        let Some(size) = usize::try_from(facts.size).ok().filter(|size| *size <= SMALL) else { return Ok((facts, Body::Long(file))) };
        let mut room = self.rooms.lock().unwrap_or_else(PoisonError::into_inner).pop().unwrap_or_default();
        room.clear();
        room.reserve_exact(size);
        while room.len() < size {
            // SAFETY: the system writes at most what is left of the room, whose first bytes stay as they are.
            let got = unsafe { libc::read(file.as_raw_fd(), room.as_mut_ptr().add(room.len()).cast(), size - room.len()) };
            match usize::try_from(got) {
                Ok(0) => break,
                // SAFETY: the system wrote this much behind those that were there.
                Ok(got) => unsafe { room.set_len(room.len() + got) },
                Err(_) => match io::Error::last_os_error() {
                    e if e.kind() == io::ErrorKind::Interrupted => {}
                    e => return Err(Refused("read", e)),
                },
            }
        }
        Ok((facts, Body::Whole(room, facts.are_old(&file))))
    }
}

impl Reads for Reader {
    type Spot = Spot;
    type Listing = Found;

    /// What is there. @param spot: the file or folder. @param _here: is not needed.
    fn read(&self, spot: &Spot, _here: &Here) -> Found {
        Found(Some(self.look(spot)))
    }

    /// How much a file weighs: its bytes in quarters of a kilobyte. @param found: it.
    fn len(found: &Found) -> usize {
        match &found.0 {
            Some(Ok((_, Body::Whole(bytes, _)))) => bytes.len() >> 8,
            _ => 0,
        }
    }

    /// Nothing is below: the one who packs goes through the folders. @param _found: is not needed.
    fn below(&self, _found: &Found) -> Vec<Weak<Folder<Spot, Found>>> {
        Vec::new()
    }
}

/// What comes next in an archive.
enum Item {
    File {
        name: Vec<u8>,
        found: Arc<Folder<Spot, Found>>,
        is_named: bool,
    },
    Folder(Vec<u8>, Facts),
    /// All of a folder is packed: whether it changed is looked at.
    Left(Vec<u8>, Facts, Arc<File>),
    Refused {
        name: Vec<u8>,
        why: Refused,
        is_named: bool,
    },
}

/// A folder that is gone through.
struct Level {
    folder: Arc<File>,
    facts: Facts,
    names: std::vec::IntoIter<(CString, u8)>,
    /// How long the path before it is.
    before: usize,
}

/// Goes through what is to be packed, in the order in which the system lists it.
struct Walk<'a> {
    /// What the command line names: the path to each, and its name.
    tops: std::vec::IntoIter<(CString, String)>,
    excludes: &'a [String],
    levels: Vec<Level>,
    /// The name of the last folder, with the `/` behind it.
    path: Vec<u8>,
}

impl Walk<'_> {
    /// Whether a name is left out. @param name: the whole of it. @param last: its last part, or all of it for one of the command line.
    fn is_left_out(&self, name: &[u8], last: &[u8]) -> bool {
        self.excludes.iter().any(|pattern| {
            if pattern.contains(['*', '?', '[', '/']) {
                left_out(pattern, &rawbytes::decode(name))
            } else {
                last.split(|&byte| byte == b'/').any(|part| part == rawbytes::encode(pattern).as_ref())
            }
        })
    }

    /// Goes into a folder. @param spot: where it is. @param name: its whole name. @param is_named: whether the command line names it.
    fn enter(&mut self, spot: &Spot, mut name: Vec<u8>, is_named: bool) -> Item {
        let mut names = Vec::new();
        let opened = spot.open(libc::O_DIRECTORY).map_err(|e| Refused("open", e)).and_then(|folder| {
            let facts = Facts::of_file(&folder).map_err(|e| Refused("stat", e))?;
            // @param entry: something in the folder.
            let take = |entry: &names::Name| names.push((entry.text.to_owned(), entry.kind));
            names::each(&folder, take).map_err(|e| Refused("read directory", e))?;
            Ok((Arc::new(folder), facts))
        });
        match opened {
            Ok((folder, facts)) => {
                if name.last() != Some(&b'/') {
                    name.push(b'/');
                }
                let before = self.path.len();
                self.path.clone_from(&name);
                self.levels.push(Level { folder, facts, names: names.into_iter(), before });
                Item::Folder(name, facts)
            }
            Err(why) => Item::Refused { name, why, is_named },
        }
    }
}

impl Iterator for Walk<'_> {
    type Item = Item;

    fn next(&mut self) -> Option<Item> {
        loop {
            let Some(level) = self.levels.last_mut() else {
                let (path, name) = self.tops.next()?;
                let (name, spot) = (rawbytes::encode(&name).into_owned(), Spot { folder: None, name: path });
                if self.is_left_out(&name, &name) {
                    continue;
                }
                let is_folder = spot.facts().is_ok_and(|facts| facts.is(libc::S_IFDIR));
                self.path.clear();
                return Some(if is_folder {
                    self.enter(&spot, name, true)
                } else {
                    Item::File { name, found: Arc::new(Folder::new(spot)), is_named: true }
                });
            };
            let Some((last, kind)) = level.names.next() else {
                let level = self.levels.pop()?;
                let name = self.path.clone();
                self.path.truncate(level.before);
                return Some(Item::Left(name, level.facts, level.folder));
            };
            let spot = Spot { folder: Some(Arc::clone(&level.folder)), name: last };
            let mut name = Vec::with_capacity(self.path.len() + spot.name.count_bytes() + 1);
            name.extend_from_slice(&self.path);
            name.extend_from_slice(spot.name.to_bytes());
            if self.is_left_out(&name, spot.name.to_bytes()) {
                continue;
            }
            let is_folder = match kind {
                libc::DT_DIR => true,
                libc::DT_UNKNOWN => spot.facts().is_ok_and(|facts| facts.is(libc::S_IFDIR)),
                _ => false,
            };
            return Some(if is_folder {
                self.enter(&spot, name, false)
            } else {
                Item::File { name, found: Arc::new(Folder::new(spot)), is_named: false }
            });
        }
    }
}

/// Where an archive goes.
enum To<'a> {
    /// A file of the disk, which can take the bytes of others by itself.
    File(File),
    Stream(&'a mut dyn Write),
    Gzip(Box<Packer<Box<dyn Write + 'a>>>),
    Bzip2(Box<blocks::Packer<Box<dyn Write + 'a>>>),
    Xz(Box<xz::Packer<Box<dyn Write + 'a>>>),
}

impl<'a> To<'a> {
    /// Has an archive packed on its way. @param packer: the letter of the option that asks for it. @param to: where it goes.
    fn packed(packer: char, to: Box<dyn Write + 'a>) -> io::Result<Self> {
        Ok(match packer {
            'z' => Self::Gzip(Box::new(Packer::new(to, 6, None)?)),
            'j' => Self::Bzip2(Box::new(blocks::Packer::new(to, 9))),
            _ => Self::Xz(Box::new(xz::Packer::new(to, (6, false), xz::Blocks::AsNeeded, None))),
        })
    }
}

/// An archive that is written.
struct Out<'a> {
    to: To<'a>,
    gathered: Vec<u8>,
    total: u64,
}

impl Out<'_> {
    /// Writes what was gathered, and more behind it. @param more: that.
    fn send(&mut self, more: &[u8]) -> io::Result<()> {
        crate::stop::check();
        let to: &mut dyn Write = match &mut self.to {
            To::File(file) => file,
            To::Stream(to) => to,
            To::Gzip(to) => to,
            To::Bzip2(to) => to,
            To::Xz(to) => to,
        };
        let mut left = [IoSlice::new(&self.gathered), IoSlice::new(more)];
        let mut left = &mut left[..];
        IoSlice::advance_slices(&mut left, 0);
        while !left.is_empty() {
            match to.write_vectored(left) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(done) => IoSlice::advance_slices(&mut left, done),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        self.gathered.clear();
        Ok(())
    }

    /// Adds bytes. @param bytes: them.
    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.total += bytes.len() as u64;
        if bytes.len() >= APART || self.gathered.len() + bytes.len() > GATHERED {
            return self.send(bytes);
        }
        self.gathered.extend_from_slice(bytes);
        Ok(())
    }

    /// Adds bytes that are 0. @param count: how many.
    fn put_nothing(&mut self, mut count: u64) -> io::Result<()> {
        while count > 0 {
            let now = usize::try_from(count).unwrap_or(GATHERED).min(GATHERED);
            if self.gathered.len() + now > GATHERED {
                self.send(&[])?;
            }
            self.gathered.resize(self.gathered.len() + now, 0);
            self.total += now as u64;
            count -= now as u64;
        }
        Ok(())
    }

    /// Adds a long file. Some file systems cannot copy by themselves: there it goes the usual way. @param file: it. @param size: how much of it. @returns how much there was, and what the system said if it could not be read on.
    fn put_file(&mut self, file: File, size: u64) -> io::Result<(u64, Option<io::Error>)> {
        if let To::File(_) = self.to {
            self.send(&[])?;
        }
        let mut done = 0;
        if let To::File(to) = &self.to {
            while done < size {
                crate::stop::check();
                let most = usize::try_from(size - done).unwrap_or(HANDED_ON).min(HANDED_ON);
                // SAFETY: two open descriptors, each read or written from where it is.
                let got = unsafe { libc::sendfile(to.as_raw_fd(), file.as_raw_fd(), std::ptr::null_mut(), most) };
                match usize::try_from(got) {
                    Ok(0) => return Ok((done, None)),
                    Ok(got) => {
                        done += got as u64;
                        self.total += got as u64;
                    }
                    Err(_) => match io::Error::last_os_error() {
                        e if e.kind() == io::ErrorKind::Interrupted => {}
                        e if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOVERFLOW)) => break,
                        e => return Err(e),
                    },
                }
            }
        }
        if done == size {
            return Ok((done, None));
        }
        // @param part: what comes next. @param done: how much of the file is written.
        let mut used = |part: &[u8], done: &mut u64| {
            let part = &part[..usize::try_from(size - *done).unwrap_or(usize::MAX).min(part.len())];
            *done += part.len() as u64;
            self.put(part)
        };
        let source = match Source::of(file) {
            Ok(source) => source,
            Err(e) => return Ok((done, Some(e))),
        };
        let short = match while_read(source, |parts| {
            while done < size {
                match parts.next() {
                    Ok([]) => break,
                    Ok(part) => used(part, &mut done)?,
                    Err(e) => return Ok((done, Some(e))),
                }
            }
            Ok((done, None))
        }) {
            Ok(done) => return done,
            Err(source) => source,
        };
        let mut file = crate::stop::Watched(*short);
        let mut room = vec![0; SMALL];
        while done < size {
            match io::Read::read(&mut file, &mut room) {
                Ok(0) => break,
                Ok(got) => used(&room[..got], &mut done)?,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Ok((done, Some(e))),
            }
        }
        Ok((done, None))
    }

    /// Adds a member's header, with a record before it for each name that does not fit. @param member: the member.
    fn put_header(&mut self, member: &Member) -> io::Result<()> {
        for (text, flag) in [(member.target, b'K'), (member.name, b'L')] {
            if text.len() > NAME {
                let facts = Facts { mode: 0o644, uid: 0, gid: 0, size: text.len() as u64 + 1, mtime: 0, ..*member.facts };
                let record = Member { name: b"././@LongLink", target: &[], flag, facts: &facts, size: facts.size };
                self.put(&record.header())?;
                self.put(text)?;
                self.put_nothing(1 + padding(facts.size) as u64)?;
            }
        }
        self.put(&member.header())
    }

    /// Writes the end. @returns what the file is that it went to.
    fn end(mut self) -> io::Result<()> {
        let most = (self.total + 2 * BLOCK as u64).next_multiple_of(RECORD);
        self.put_nothing(most - self.total)?;
        self.send(&[])?;
        match self.to {
            To::File(_) => Ok(()),
            To::Stream(to) => to.flush(),
            To::Gzip(to) => to.finish()?.flush(),
            To::Bzip2(to) => to.finish()?.flush(),
            To::Xz(to) => to.finish()?.flush(),
        }
    }
}

/// A member of an archive.
struct Member<'a> {
    name: &'a [u8],
    target: &'a [u8],
    flag: u8,
    facts: &'a Facts,
    size: u64,
}

/// Puts a number in a field: in octal digits, or in base 256 where it is too big for them or below 0. @param field: where to. @param value: the number.
fn put_number(field: &mut [u8], value: i64) {
    let digits = field.len() - 1;
    let mut left = value;
    if value < 0 || value >> (3 * digits) != 0 {
        for byte in field.iter_mut().rev() {
            *byte = left.cast_unsigned().to_le_bytes()[0];
            left >>= 8;
        }
        field[0] = if value < 0 { 0xff } else { 0x80 };
        return;
    }
    for digit in field[..digits].iter_mut().rev() {
        *digit = b'0' + left.cast_unsigned().to_le_bytes()[0] % 8;
        left >>= 3;
    }
}

/// Puts the start of a text in a field. @param field: where to. @param text: it.
fn put_text(field: &mut [u8], text: &[u8]) {
    let count = text.len().min(field.len());
    field[..count].copy_from_slice(&text[..count]);
}

impl Member<'_> {
    /// Its header.
    fn header(&self) -> [u8; BLOCK] {
        let mut header = [0; BLOCK];
        let facts = self.facts;
        put_text(&mut header[..NAME], self.name);
        put_number(&mut header[100..108], i64::from(facts.mode & 0o7777));
        put_number(&mut header[108..116], i64::from(facts.uid));
        put_number(&mut header[116..124], i64::from(facts.gid));
        put_number(&mut header[124..136], self.size.cast_signed());
        put_number(&mut header[136..148], facts.mtime);
        header[156] = self.flag;
        put_text(&mut header[157..257], self.target);
        header[257..265].copy_from_slice(b"ustar  \0");
        for (is_group, id, field) in [(false, facts.uid, 265..297), (true, facts.gid, 297..329)] {
            if let Some(name) = account(is_group, id) {
                put_text(&mut header[field], &rawbytes::encode(&name));
            }
        }
        if matches!(self.flag, b'3' | b'4') {
            put_number(&mut header[329..337], i64::from(libc::major(facts.device)));
            put_number(&mut header[337..345], i64::from(libc::minor(facts.device)));
        }
        header[148..156].fill(b' ');
        let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
        put_number(&mut header[148..155], i64::from(sum));
        header[154] = 0;
        header
    }
}

/// A name in a message or a list: what cannot be printed stands as a C string has it. @param name: it. @param counts_bytes: whether only ASCII can be printed.
fn shown(name: &[u8], counts_bytes: bool) -> String {
    let mut text = String::with_capacity(name.len());
    for part in name.utf8_chunks() {
        for c in part.valid().chars() {
            match c {
                '\\' => text.push_str("\\\\"),
                '\n' => text.push_str("\\n"),
                '\t' => text.push_str("\\t"),
                '\r' => text.push_str("\\r"),
                '\x07' => text.push_str("\\a"),
                '\x08' => text.push_str("\\b"),
                '\x0b' => text.push_str("\\v"),
                '\x0c' => text.push_str("\\f"),
                _ if c.is_control() || (counts_bytes && !c.is_ascii()) => {
                    c.encode_utf8(&mut [0; 4]).bytes().for_each(|byte| text.push_str(&format!("\\{byte:03o}")));
                }
                _ => text.push(c),
            }
        }
        part.invalid().iter().for_each(|byte| text.push_str(&format!("\\{byte:03o}")));
    }
    text
}

/// What is said while an archive is made.
struct Talk<'a> {
    /// Where the names go, if they are asked for.
    list: Option<&'a mut dyn Write>,
    err: Option<&'a mut dyn Write>,
    counts_bytes: bool,
    status: u8,
    /// Whether it was said that names lose their first `/`, and that those of links do.
    is_told: [bool; 2],
}

impl Talk<'_> {
    /// Says something. @param status: what it makes the command's status, unless that is higher. @param message: it.
    fn say(&mut self, status: u8, message: &str) {
        self.status = self.status.max(status);
        if let Some(list) = &mut self.list {
            let _ = list.flush();
        }
        let to = if let Some(err) = &mut self.err { err } else { self.list.as_mut().expect("one of them is there") };
        let _ = writeln!(to, "tar: {message}");
    }

    /// Says why a file is not packed. @param name: its name. @param why: that. @param is_named: whether the command line names it.
    fn refuse(&mut self, name: &[u8], why: &Refused, is_named: bool) {
        let name = shown(name, self.counts_bytes);
        if !is_named && why.1.kind() == io::ErrorKind::NotFound {
            return self.say(1, &format!("{name}: File removed before we read it"));
        }
        self.say(2, &format!("{name}: Cannot {}: {}", why.0, os_error_text(&why.1)));
    }

    /// A name as an archive has it, without the first `/`. @param name: it. @param is_link: whether a link leads there.
    fn stored<'n>(&mut self, name: &'n [u8], is_link: bool) -> &'n [u8] {
        let from = name.iter().position(|&byte| byte != b'/').unwrap_or(0);
        if from > 0 && !std::mem::replace(&mut self.is_told[usize::from(is_link)], true) {
            let what = if is_link { "hard link targets" } else { "member names" };
            self.say(0, &format!("Removing leading `{}' from {what}", String::from_utf8_lossy(&name[..from])));
        }
        &name[from..]
    }

    /// Lists a member. @param name: its name.
    fn list(&mut self, name: &[u8]) {
        let name = self.list.is_some().then(|| shown(name, self.counts_bytes));
        if let (Some(list), Some(name)) = (&mut self.list, name) {
            let _ = writeln!(list, "{name}");
        }
    }
}

/// An archive in the making.
struct Making<'a, 't, 'd> {
    out: Out<'a>,
    talk: &'t mut Talk<'a>,
    desk: &'d Desk<'d, Reader>,
    /// The files that may be met again, and the name in the archive of each.
    seen: HashMap<(u64, u64), Vec<u8>>,
    /// Whether the command line names more than one thing, so that any file may be met twice.
    has_many: bool,
    /// The archive's own number.
    itself: Option<(u64, u64)>,
}

impl Making<'_, '_, '_> {
    /// Adds what comes next. @param item: that. @param here: what the thread does.
    fn add(&mut self, item: Item, here: &Here) -> io::Result<()> {
        match item {
            Item::Folder(name, facts) => {
                self.talk.list(&name);
                let name = self.talk.stored(&name, false);
                self.out.put_header(&Member { name, target: &[], flag: b'5', facts: &facts, size: 0 })
            }
            Item::Left(name, facts, folder) => {
                if facts.are_old(&folder) {
                    self.is_changed(&name);
                }
                Ok(())
            }
            Item::Refused { name, why, is_named } => {
                self.talk.refuse(&name, &why, is_named);
                Ok(())
            }
            Item::File { name, found, is_named } => {
                let found = self.desk.listing(&found, here);
                self.desk.is_used(Reader::len(&found));
                match found.0 {
                    Some(Ok((facts, body))) => self.add_file(&name, &facts, body),
                    Some(Err(why)) => {
                        self.talk.refuse(&name, &why, is_named);
                        Ok(())
                    }
                    None => Err(io::ErrorKind::Interrupted.into()),
                }
            }
        }
    }

    /// Says that a file changed. @param name: its name.
    fn is_changed(&mut self, name: &[u8]) {
        let name = shown(name, self.talk.counts_bytes);
        self.talk.say(1, &format!("{name}: file changed as we read it"));
    }

    /// Adds something other than a folder. @param name: its name. @param facts: what the system says of it. @param body: what it holds.
    fn add_file(&mut self, name: &[u8], facts: &Facts, body: Body) -> io::Result<()> {
        if self.itself == Some(facts.number) {
            let name = shown(name, self.talk.counts_bytes);
            self.talk.say(0, &format!("{name}: archive cannot contain itself; not dumped"));
            return Ok(());
        }
        if facts.is(libc::S_IFSOCK) {
            let name = shown(name, self.talk.counts_bytes);
            self.talk.say(0, &format!("{name}: socket ignored"));
            return Ok(());
        }
        self.talk.list(name);
        let stored = self.talk.stored(name, false);
        let may_recur = self.has_many || facts.links > 1;
        if may_recur && let Some(target) = self.seen.get(&facts.number) {
            return self.out.put_header(&Member { name: stored, target, flag: b'1', facts, size: 0 });
        }
        let (target, size) = match &body {
            Body::Link(target) => (target.as_slice(), 0),
            Body::Whole(..) | Body::Long(_) => (&[][..], facts.size),
            Body::Nothing => (&[][..], 0),
        };
        let flag = match facts.mode & libc::S_IFMT {
            libc::S_IFLNK => b'2',
            libc::S_IFCHR => b'3',
            libc::S_IFBLK => b'4',
            libc::S_IFIFO => b'6',
            _ => b'0',
        };
        self.out.put_header(&Member { name: stored, target, flag, facts, size })?;
        if may_recur && matches!(flag, b'0' | b'2') {
            let target = self.talk.stored(name, true).to_vec();
            self.seen.insert(facts.number, target);
        }
        let (done, failure, is_changed) = match body {
            Body::Link(_) | Body::Nothing => return Ok(()),
            Body::Whole(bytes, is_changed) => {
                self.out.put(&bytes)?;
                let done = bytes.len() as u64;
                self.desk.reader.rooms.lock().unwrap_or_else(PoisonError::into_inner).push(bytes);
                (done, None, is_changed)
            }
            Body::Long(file) => {
                let same = file.try_clone();
                let (done, failure) = self.out.put_file(file, size)?;
                (done, failure, same.is_ok_and(|file| facts.are_old(&file)))
            }
        };
        self.out.put_nothing(size - done + padding(size) as u64)?;
        if let Some(e) = failure {
            let name = shown(name, self.talk.counts_bytes);
            self.talk.say(2, &format!("{name}: Read error at byte {done}, while reading {} bytes: {}", size - done, os_error_text(&e)));
        } else if done < size {
            let name = shown(name, self.talk.counts_bytes);
            let less = size - done;
            let bytes = if less == 1 { "byte" } else { "bytes" };
            self.talk.say(1, &format!("{name}: File shrank by {less} {bytes}; padding with zeros"));
        }
        if is_changed && done == size {
            self.is_changed(name);
        }
        Ok(())
    }
}

/// Whether an operand is one whose name in the archive is as it stands: GNU's `tar` reads `\\n` and the like in one. @param name: it.
fn is_plain(name: &str) -> bool {
    !name.is_empty() && !name.contains('\\') && !name.contains("//") && name != "/" && name.split('/').all(|part| part != "..")
}

/// A path for the system's calls. @param path: it.
fn for_system(path: &Path) -> Option<CString> {
    CString::new(path.as_os_str().as_bytes()).ok()
}

/// Makes an archive if the command line asks for nothing unusual. The system's `tar` would pack an archive that it is packing with another program, for it does not know which file that writes: such a command is left to it. The names go where the archive does not. @param io: the command's streams. @param args: the command line. @returns the status, or nothing if the system's `tar` is to do it.
pub(super) fn packed(io: &mut Io, args: &[&str]) -> Option<u8> {
    let plan = Plan::read(args)?;
    let is_told = ["TAR_OPTIONS", "TAPE", "GZIP", "POSIXLY_CORRECT"].iter().any(|name| io.env(name).is_some());
    let file = plan.file.as_deref().filter(|file| *file != "-");
    if is_told || (file.is_none() && io.out_is_tty) || file.is_some_and(|file| io.shell_file(file).is_some()) {
        return None;
    }
    let mut tops = Vec::with_capacity(plan.names.len());
    for (folder, name) in &plan.names {
        let base = io.path(folder.as_deref().unwrap_or("."));
        if !is_plain(name) || folder.as_ref().is_some_and(|folder| folder.contains('\\')) || !base.is_dir() {
            return None;
        }
        let path = base.join(OsStr::from_bytes(&rawbytes::encode(name.strip_suffix('/').unwrap_or(name))));
        let is_folder = path.symlink_metadata().is_ok_and(|meta| meta.is_dir());
        if !is_folder && name.ends_with('/') {
            return None;
        }
        tops.push((for_system(&path)?, name.clone()));
    }
    let (to, itself) = match file {
        Some(name) => {
            let path = io.followed(name);
            if path.metadata().is_ok_and(|meta| !meta.is_file()) {
                return None;
            }
            let folder = path.parent()?.canonicalize().ok()?;
            // @param top: something that is packed.
            let holds = |(top, _): &(CString, String)| {
                Path::new(OsStr::from_bytes(top.to_bytes()))
                    .canonicalize()
                    .is_ok_and(|top| folder.starts_with(&top) || top.starts_with(&path))
            };
            if plan.packer.is_some() && tops.iter().any(holds) {
                return None;
            }
            let file = File::create(&path).ok()?;
            let meta = file.metadata().ok()?;
            (Some(file), plan.packer.is_none().then(|| (meta.dev(), meta.ino())))
        }
        None => {
            let file = io.stdout_file().ok()?.filter(|file| file.metadata().is_ok_and(|meta| meta.is_file()));
            let meta = file.as_ref().and_then(|file| file.metadata().ok());
            if plan.packer.is_some() && file.is_some() {
                return None;
            }
            (file, meta.map(|meta| (meta.dev(), meta.ino())))
        }
    };
    let counts_bytes = io.counts_bytes;
    let (made, status) = {
        let (out, err): (&mut dyn Write, &mut dyn Write) = (&mut io.out, &mut io.err);
        let (stream, list, err) = match (file.is_some(), plan.is_verbose) {
            (true, true) => (None, Some(out), Some(err)),
            (true, false) => (None, None, Some(err)),
            (false, true) => (Some(out), Some(err), None),
            (false, false) => (Some(out), None, Some(err)),
        };
        let to = match (to, stream) {
            (Some(file), _) => match plan.packer {
                Some(packer) => To::packed(packer, Box::new(file)),
                None => Ok(To::File(file)),
            },
            (None, Some(stream)) => match plan.packer {
                Some(packer) => To::packed(packer, Box::new(stream)),
                None => Ok(To::Stream(stream)),
            },
            (None, None) => return None,
        };
        let mut talk = Talk { list, err, counts_bytes, status: 0, is_told: [false; 2] };
        let made = to.and_then(|to| make(to, &mut talk, &plan, tops, itself));
        if made.is_ok() && talk.status == 2 {
            talk.say(2, "Exiting with failure status due to previous errors");
        }
        (made, talk.status)
    };
    Some(match made {
        Ok(()) => status,
        Err(e) if broken_pipe(&e) => {
            io.let_go();
            BROKEN_PIPE_STATUS
        }
        Err(e) => {
            io.let_go();
            io.complain("tar", &format!("{}: Cannot write: {}", file.unwrap_or("-"), os_error_text(&e)));
            io.complain("tar", "Error is not recoverable: exiting now");
            2
        }
    })
}

/// Packs files. @param to: where the archive goes. @param talk: what is said. @param plan: what is asked for. @param tops: what is to be packed: the path to each, and its name. @param itself: the archive's own number.
fn make<'a>(to: To<'a>, talk: &mut Talk<'a>, plan: &Plan, tops: Vec<(CString, String)>, itself: Option<(u64, u64)>) -> io::Result<()> {
    let (reader, here) = (Reader::default(), Here::now());
    let desk = Desk::new(&reader);
    let mut walk = Walk { tops: tops.into_iter(), excludes: &plan.excludes, levels: Vec::new(), path: Vec::new() };
    let out = Out { to, gathered: Vec::with_capacity(GATHERED), total: 0 };
    let mut making = Making { out, talk, desk: &desk, seen: HashMap::new(), has_many: plan.names.len() > 1, itself };
    desk.run(&here, |start| {
        let mut ready = VecDeque::with_capacity(AHEAD);
        let mut is_helped = false;
        loop {
            if ready.len() <= AHEAD / 2 {
                let old = ready.len();
                ready.extend(walk.by_ref().take(AHEAD - old));
                // @param item: something that comes next.
                let asked = |item: &Item| if let Item::File { found, .. } = item { Some(Arc::downgrade(found)) } else { None };
                desk.offer(ready.range(old..).filter_map(asked));
            }
            let Some(item) = ready.pop_front() else { return io::Result::Ok(()) };
            making.add(item, &here)?;
            if !is_helped && desk.wants_help() {
                is_helped = true;
                start();
            }
        }
    })?;
    making.out.end()
}
