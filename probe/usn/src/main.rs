//! What the change journal says, and what looking at 2,000 files costs.
#![allow(non_snake_case)]
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::Instant;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::*;
use windows_sys::Win32::System::Ioctl::*;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::ProcessStatus::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Wdk::Storage::FileSystem::*;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> { s.as_ref().encode_wide().chain([0]).collect() }

struct Journal { h: HANDLE, id: u64, next: i64, how: u32 }

fn open(vol: &str, access: u32) -> HANDLE {
    let w = wide(vol);
    unsafe { CreateFileW(w.as_ptr(), access, 7, null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, null_mut()) }
}

impl Journal {
    fn new(vol: &str, access: u32, how: u32) -> Result<Self, String> {
        let h = open(vol, access);
        if h == INVALID_HANDLE_VALUE { return Err(format!("open {}", unsafe { GetLastError() })); }
        let (mut d, mut n): (USN_JOURNAL_DATA_V1, u32) = unsafe { zeroed() };
        let ok = unsafe { DeviceIoControl(h, FSCTL_QUERY_USN_JOURNAL, null(), 0, (&raw mut d).cast(), size_of::<USN_JOURNAL_DATA_V1>() as u32, &mut n, null_mut()) };
        if ok == 0 { return Err(format!("query {}", unsafe { GetLastError() })); }
        let mut j = Self { h, id: d.UsnJournalID, next: d.NextUsn, how };
        let mut buf = vec![0u64; 8192];
        j.read(&mut buf).map_err(|e| format!("read {e}"))?;
        Ok(j)
    }
    fn read(&mut self, buf: &mut [u64]) -> Result<Vec<(u64, u64, u32, String, i64)>, u32> {
        let mut out = vec![];
        loop {
            let q = READ_USN_JOURNAL_DATA_V1 { StartUsn: self.next, ReasonMask: u32::MAX, ReturnOnlyOnClose: 0, Timeout: 0, BytesToWaitFor: 0, UsnJournalID: self.id, MinMajorVersion: 2, MaxMajorVersion: 2 };
            let mut n = 0u32;
            let ok = unsafe { DeviceIoControl(self.h, self.how, (&raw const q).cast(), size_of::<READ_USN_JOURNAL_DATA_V1>() as u32, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut n, null_mut()) };
            if ok == 0 { return Err(unsafe { GetLastError() }); }
            self.next = buf[0] as i64;
            if n <= 8 { return Ok(out); }
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n as usize) };
            let mut at = 8;
            while at < n as usize {
                let r = unsafe { &*(bytes.as_ptr().add(at).cast::<USN_RECORD_V2>()) };
                let name = unsafe { std::slice::from_raw_parts(bytes.as_ptr().add(at + r.FileNameOffset as usize).cast::<u16>(), r.FileNameLength as usize / 2) };
                out.push((r.FileReferenceNumber, r.ParentFileReferenceNumber, r.Reason, String::from_utf16_lossy(name), r.Usn));
                at += r.RecordLength as usize;
            }
        }
    }
}

fn why(r: u32) -> String {
    let names = [(1, "OVERWRITE"), (2, "EXTEND"), (4, "TRUNC"), (0x10, "NOVERWRITE"), (0x20, "NEXTEND"), (0x100, "CREATE"), (0x200, "DELETE"), (0x800, "SECURITY"), (0x1000, "OLDNAME"), (0x2000, "NEWNAME"), (0x8000, "INFO"), (0x10000, "HARDLINK"), (0x20000, "COMPRESS"), (0x100000, "REPARSE"), (0x200000, "STREAM"), (0x80000000, "CLOSE")];
    let mut s: Vec<_> = names.iter().filter(|(b, _)| r & b != 0).map(|(_, n)| n.to_string()).collect();
    let rest = r & !names.iter().map(|(b, _)| b).sum::<u32>();
    if rest != 0 { s.push(format!("{rest:x}")); }
    s.join("|")
}

fn id_of(f: &File) -> (u64, u64) {
    let mut i: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
    unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut i) };
    ((i.nFileIndexHigh as u64) << 32 | i.nFileIndexLow as u64, (i.nFileSizeHigh as u64) << 32 | i.nFileSizeLow as u64)
}

fn usn_of(f: &File) -> i64 {
    let mut buf = [0u64; 128]; let mut n = 0;
    let ok = unsafe { DeviceIoControl(f.as_raw_handle(), FSCTL_READ_FILE_USN_DATA, null(), 0, buf.as_mut_ptr().cast(), 1024, &mut n, null_mut()) };
    if ok == 0 { return -(unsafe { GetLastError() } as i64); }
    unsafe { (*buf.as_ptr().cast::<USN_RECORD_V2>()).Usn }
}

fn scenarios(dir: &Path, vol: &str, access: u32, how: u32) {
    let mut j = match Journal::new(vol, access, how) { Ok(j) => j, Err(e) => { println!("  no journal: {e}"); return; } };
    let mut buf = vec![0u64; 8192];
    // held open from before the cursor
    let p = dir.join("held.log"); fs::write(&p, "a\n").unwrap();
    let mut f = OpenOptions::new().append(true).open(&p).unwrap(); let id = id_of(&f).0;
    let mut say = |j: &mut Journal, what: &str, id: u64| {
        let t = Instant::now(); let r = j.read(&mut buf); let t = t.elapsed();
        match r { Ok(r) => { let all = r.len(); let m: Vec<_> = r.iter().filter(|r| r.0 == id).map(|r| format!("{}{}", why(r.2), if r.3.is_empty() { " (no name)".into() } else { format!(" {}", r.3) })).collect(); println!("  {what}: {} of {all} [{}] in {:?}", m.len(), m.join("; "), t) } Err(e) => println!("  {what}: error {e}") }
    };
    say(&mut j, "before", id);
    for i in 0..4 { f.write_all(b"more\n").unwrap(); say(&mut j, &format!("held append {i}, usn {}", usn_of(&f)), id); }
    std::thread::sleep(std::time::Duration::from_secs(3));
    f.write_all(b"more\n").unwrap(); say(&mut j, "held append after 3 s", id);
    f.sync_all().unwrap(); say(&mut j, "sync", id);
    f.write_all(b"more\n").unwrap(); say(&mut j, "held append after sync", id);
    // another reader opens and closes
    fs::read(&p).unwrap(); say(&mut j, "reader came and went", id);
    f.write_all(b"more\n").unwrap(); say(&mut j, "held append after a reader", id);
    // second writer
    { let mut g = OpenOptions::new().append(true).open(&p).unwrap(); g.write_all(b"x").unwrap(); say(&mut j, "second writer", id); }
    say(&mut j, "second writer closed", id);
    f.write_all(b"more\n").unwrap(); say(&mut j, "first writer again", id);
    drop(f); say(&mut j, "closed", id);
    // overwrite in place, held
    let mut f = OpenOptions::new().write(true).read(true).open(&p).unwrap();
    say(&mut j, "opened to write", id);
    f.seek(SeekFrom::Start(0)).unwrap(); f.write_all(b"b").unwrap(); say(&mut j, "overwrite", id);
    f.seek(SeekFrom::Start(0)).unwrap(); f.write_all(b"c").unwrap(); say(&mut j, "overwrite again", id);
    f.set_len(3).unwrap(); say(&mut j, "truncate", id);
    drop(f); say(&mut j, "closed", id);
    // mapping
    let big = dir.join("map.bin"); fs::write(&big, vec![b'a'; 100_000]).unwrap();
    let f = OpenOptions::new().write(true).read(true).open(&big).unwrap(); let id = id_of(&f).0;
    say(&mut j, "map file made", id);
    unsafe {
        let m = CreateFileMappingW(f.as_raw_handle(), null(), PAGE_READWRITE, 0, 0, null());
        say(&mut j, "section made", id);
        let v = MapViewOfFile(m, FILE_MAP_WRITE, 0, 0, 0);
        say(&mut j, "mapped", id);
        *(v.Value as *mut u8) = b'z'; say(&mut j, &format!("written through the map, usn {}, read gives {}", usn_of(&f), fs::read(&big).unwrap()[0] as char), id);
        std::thread::sleep(std::time::Duration::from_secs(4)); say(&mut j, "4 s later", id);
        *(v.Value as *mut u8) = b'y'; say(&mut j, "written again", id);
        FlushViewOfFile(v.Value, 0); say(&mut j, "view flushed", id);
        *(v.Value as *mut u8) = b'x';
        UnmapViewOfFile(v); say(&mut j, "unmapped", id);
        CloseHandle(m); say(&mut j, "section closed", id);
    }
    drop(f); say(&mut j, "file closed", id);
    // mapping whose file handle is closed first
    let f = OpenOptions::new().write(true).read(true).open(&big).unwrap();
    unsafe {
        let m = CreateFileMappingW(f.as_raw_handle(), null(), PAGE_READWRITE, 0, 0, null());
        let v = MapViewOfFile(m, FILE_MAP_WRITE, 0, 0, 0);
        CloseHandle(m); drop(f); say(&mut j, "handles closed, view stays", id);
        *(v.Value as *mut u8) = b'q'; say(&mut j, "written through the view", id);
        std::thread::sleep(std::time::Duration::from_secs(4)); say(&mut j, "4 s later", id);
        UnmapViewOfFile(v); say(&mut j, "unmapped", id);
        std::thread::sleep(std::time::Duration::from_secs(2)); say(&mut j, "2 s later", id);
    }
    println!("  sections: writable user mapping known? {}", mapped(&big));
    // names
    let d = File::options().read(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(dir).unwrap(); let did = id_of(&d).0;
    let mut names = |j: &mut Journal, what: &str| { let r = j.read(&mut buf).unwrap(); println!("  {what}: {:?}", r.iter().filter(|r| r.1 & 0xffff_ffff_ffff == did & 0xffff_ffff_ffff || r.0 == did).map(|r| (why(r.2), r.3.clone(), r.1 == did)).collect::<Vec<_>>()); };
    names(&mut j, "-");
    fs::write(dir.join("n1"), "1").unwrap(); names(&mut j, "create");
    fs::rename(dir.join("n1"), dir.join("n2")).unwrap(); names(&mut j, "rename");
    fs::hard_link(dir.join("n2"), dir.join("n3")).unwrap(); names(&mut j, "hard link");
    fs::write(dir.join("n3"), "2").unwrap(); names(&mut j, "write by the other name");
    fs::create_dir(dir.join("sub")).unwrap(); names(&mut j, "folder");
    fs::remove_file(dir.join("n2")).unwrap(); names(&mut j, "one name gone");
    fs::remove_file(dir.join("n3")).unwrap(); names(&mut j, "all gone");
    let f = File::options().write(true).open(dir.join("map.bin")).unwrap(); f.set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap(); names(&mut j, "time set"); drop(f); names(&mut j, "closed");
    // cost
    let mut buf = vec![0u64; 8192]; let _ = j.read(&mut buf);
    let t = Instant::now(); for _ in 0..1000 { let _ = j.read(&mut buf); } println!("  an empty read: {:?}", t.elapsed() / 1000);
    let t = Instant::now(); let mut n = 0; for i in 0..100 { fs::write(dir.join(format!("c{i}")), "1").unwrap(); } let w = t.elapsed();
    let t = Instant::now(); n += j.read(&mut buf).unwrap().len(); println!("  {n} records of 100 files (written in {w:?}): {:?}", t.elapsed());
}

/// Whether a file can be cut: not while a user has it mapped.
fn mapped(p: &Path) -> bool {
    let f = OpenOptions::new().read(true).open(p).unwrap();
    let _ = f; false
}

fn list(dir: &Path, ex: bool, buf: &mut [u64], out: &mut Vec<(String, u64, i64, bool)>) {
    let w = wide(dir);
    unsafe {
        let h = CreateFileW(w.as_ptr(), FILE_LIST_DIRECTORY | SYNCHRONIZE, 7, null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, null_mut());
        assert!(h != INVALID_HANDLE_VALUE);
        let mut io: IO_STATUS_BLOCK = zeroed();
        loop {
            let s = if ex { NtQueryDirectoryFileEx(h, null_mut(), None, null(), &mut io, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, FileIdBothDirectoryInformation, 0, null()) }
                else { NtQueryDirectoryFile(h, null_mut(), None, null(), &mut io, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, FileIdBothDirectoryInformation, false, null(), false) };
            if s != 0 { break; }
            let mut p = buf.as_ptr().cast::<u8>();
            loop {
                let e = &*p.cast::<FILE_ID_BOTH_DIR_INFORMATION>();
                let name = std::slice::from_raw_parts((&raw const e.FileName).cast::<u16>(), e.FileNameLength as usize / 2);
                out.push((String::from_utf16_lossy(name), e.EndOfFile as u64, e.LastWriteTime, e.FileAttributes & 16 != 0));
                if e.NextEntryOffset == 0 { break; }
                p = p.add(e.NextEntryOffset as usize);
            }
        }
        CloseHandle(h);
    }
}

fn med(mut f: impl FnMut()) -> String {
    let mut v: Vec<f64> = (0..15).map(|_| { let t = Instant::now(); f(); t.elapsed().as_secs_f64() * 1e3 }).collect();
    v.sort_by(f64::total_cmp); format!("{:.2} ({:.2}-{:.2}) ms", v[7], v[0], v[14])
}

fn each<T: Sync>(threads: usize, all: &[T], f: impl Fn(&T) + Sync) {
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| for _ in 0..threads { s.spawn(|| while let Some(x) = all.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) { f(x) }); });
}

fn costs(root: &Path) {
    let src = root.join("src"); let mut dirs = vec![]; let mut files: Vec<PathBuf> = vec![];
    for d in 0..40 { let p = src.join(format!("d{d}")); fs::create_dir_all(&p).unwrap(); for f in 0..50 { let q = p.join(format!("file_{f}.rs")); fs::write(&q, format!("{:0>60}\n", f).repeat(170)).unwrap(); files.push(q); } dirs.push(p); }
    println!(" 40 folders, 2,000 files of 10 kB");
    println!("  read_dir: {}", med(|| for d in &dirs { for e in fs::read_dir(d).unwrap() { std::hint::black_box(e.unwrap().file_type().unwrap()); } }));
    for ex in [false, true] { println!("  NtQueryDirectoryFile ex={ex}: {}", med(|| { let mut b = vec![0u64; 8192]; let mut o = vec![]; for d in &dirs { list(d, ex, &mut b, &mut o); } assert_eq!(o.len(), 2080); })); }
    for n in [2, 4, 8] { println!("  listing, {n} threads: {}", med(|| each(n, &dirs, |d| { let mut b = vec![0u64; 8192]; let mut o = vec![]; list(d, false, &mut b, &mut o); }))); }
    println!("  only open and close the folders: {}", med(|| for d in &dirs { let w = wide(d); unsafe { CloseHandle(CreateFileW(w.as_ptr(), FILE_LIST_DIRECTORY, 7, null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, null_mut())); } }));
    for n in [1, 4, 8] {
        println!("  open+close, {n} threads: {}", med(|| each(n, &files, |f| { File::open(f).unwrap(); })));
        println!("  open+read+close, {n} threads: {}", med(|| each(n, &files, |f| { let mut b = [0u8; 32768]; std::hint::black_box(File::open(f).unwrap().read(&mut b).unwrap()); })));
        println!("  open attributes only, {n} threads: {}", med(|| each(n, &files, |f| { let w = wide(f); unsafe { CloseHandle(CreateFileW(w.as_ptr(), FILE_READ_ATTRIBUTES, 7, null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, null_mut())); } })));
        println!("  GetFileAttributesEx, {n} threads: {}", med(|| each(n, &files, |f| { let w = wide(f); unsafe { let mut a: WIN32_FILE_ATTRIBUTE_DATA = zeroed(); GetFileAttributesExW(w.as_ptr(), GetFileExInfoStandard, (&raw mut a).cast()); } })));
        println!("  NtQueryInformationByName, {n} threads: {}", med(|| each(n, &files, |f| { let mut w = wide(format!("\\??\\{}", f.display())); w.pop(); unsafe {
            let name = UNICODE_STRING { Length: (w.len() * 2) as u16, MaximumLength: (w.len() * 2) as u16, Buffer: w.as_mut_ptr() };
            let mut oa: OBJECT_ATTRIBUTES = zeroed(); oa.Length = size_of::<OBJECT_ATTRIBUTES>() as u32; oa.ObjectName = &name; oa.Attributes = 0x40;
            let mut io: IO_STATUS_BLOCK = zeroed(); let mut st: FILE_STAT_INFORMATION = zeroed();
            let s = NtQueryInformationByName(&oa, &mut io, (&raw mut st).cast(), size_of::<FILE_STAT_INFORMATION>() as u32, FileStatInformation); assert_eq!(s, 0); } })));
    }
    let held: Vec<File> = files.iter().map(|f| File::open(f).unwrap()).collect();
    println!("  size by 2,000 open handles: {}", med(|| for f in &held { std::hint::black_box(id_of(f)); }));
    println!("  usn by 2,000 open handles: {}", med(|| for f in &held { std::hint::black_box(usn_of(f)); }));
}

/// The processes that use a file, as Windows tells: `Err` with the status.
fn users(h: HANDLE) -> Result<Vec<usize>, i32> {
    let mut io: IO_STATUS_BLOCK = unsafe { zeroed() }; let mut b = [0usize; 256];
    let s = unsafe { NtQueryInformationFile(h, &mut io, b.as_mut_ptr().cast(), size_of_val(&b) as u32, 47) };
    if s != 0 { return Err(s); }
    Ok(b[1..=(b[0] & 0xffff_ffff)].to_vec())
}

fn stat_open(p: &Path, access: u32) -> HANDLE {
    let w = wide(p); unsafe { CreateFileW(w.as_ptr(), access, 7, null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, null_mut()) }
}

const HOLDERS: [(&str, &str); 4] = [
    ("another process holds it to append", "import sys;f=open('FILE','a');f.write('x');f.flush();print('ok',flush=True);sys.stdin.read()"),
        ("another process holds it to read", "import sys;f=open('FILE');print('ok',flush=True);sys.stdin.read()"),
        ("another process has it mapped, handle open", "import sys,mmap;f=open('FILE','r+b');m=mmap.mmap(f.fileno(),0);print('ok',flush=True);sys.stdin.read()"),
        ("another process has it mapped, no handle", "import sys,ctypes as c;k=c.WinDLL('kernel32');k.CreateFileW.restype=k.CreateFileMappingW.restype=k.MapViewOfFile.restype=c.c_void_p;k.MapViewOfFile.argtypes=[c.c_void_p,c.c_ulong,c.c_ulong,c.c_ulong,c.c_size_t];k.CloseHandle.argtypes=[c.c_void_p];k.CreateFileMappingW.argtypes=[c.c_void_p,c.c_void_p,c.c_ulong,c.c_ulong,c.c_ulong,c.c_void_p];h=k.CreateFileW('FILE',0xC0000000,7,None,3,0,None);m=k.CreateFileMappingW(h,None,4,0,0,None);v=k.MapViewOfFile(m,2,0,0,0);k.CloseHandle(m);k.CloseHandle(h);c.memmove(v,b'zz',2);print('ok',flush=True);sys.stdin.read()"),
];

fn in_use(tmp: &Path) {
    let p = tmp.join("used.txt"); fs::write(&p, vec![b'a'; 50_000]).unwrap();
    let me = std::process::id() as usize;
    let show = |what: &str| { let a = stat_open(&p, FILE_READ_ATTRIBUTES); let b = stat_open(&p, GENERIC_READ); println!("  {what}: by attributes {:?}, by reading {:?}, me {me}", users(a).map_err(|e| format!("{e:x}")), users(b).map_err(|e| format!("{e:x}"))); unsafe { CloseHandle(a); CloseHandle(b); } };
    show("nobody else");
    let py = |code: &str| { let mut c = std::process::Command::new("python"); c.arg("-c").arg(code.replace("FILE", &p.display().to_string().replace('\\', "/"))).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()); let mut c = c.spawn().unwrap(); let mut b = [0u8; 2]; c.stdout.as_mut().unwrap().read(&mut b).unwrap(); c };
    for (what, code) in HOLDERS { let mut c = py(code); println!("   (its id {})", c.id()); show(what); drop(c.stdin.take()); c.wait().unwrap(); show("  gone"); }
    let files: Vec<PathBuf> = (0..500).map(|i| { let q = tmp.join(format!("u{i}")); fs::write(&q, "x").unwrap(); q }).collect();
    let held: Vec<HANDLE> = files.iter().map(|f| stat_open(f, GENERIC_READ)).collect();
    println!("  asking who uses 500 files: {}", med(|| for h in &held { let _ = users(*h); }));
    println!("  asking who uses 500 files, 4 threads: {}", med(|| { let v: Vec<usize> = held.iter().map(|h| *h as usize).collect(); each(4, &v, |h| { let _ = users(*h as HANDLE); }) }));
    for h in held { unsafe { CloseHandle(h); } }
}

/// One record at a place in the journal, with ids of 128 bits.
fn one(j: &Journal, usn: i64) -> Result<(u16, u128, u32, i64), u32> {
    let q = READ_USN_JOURNAL_DATA_V1 { StartUsn: usn, ReasonMask: u32::MAX, ReturnOnlyOnClose: 0, Timeout: 0, BytesToWaitFor: 0, UsnJournalID: j.id, MinMajorVersion: 2, MaxMajorVersion: 3 };
    let mut b = [0u64; 64]; let mut n = 0;
    let ok = unsafe { DeviceIoControl(j.h, j.how, (&raw const q).cast(), size_of::<READ_USN_JOURNAL_DATA_V1>() as u32, b.as_mut_ptr().cast(), 512, &mut n, null_mut()) };
    if ok == 0 { return Err(unsafe { GetLastError() }); }
    if n <= 8 { return Err(0); }
    let r = unsafe { &*b.as_ptr().add(1).cast::<USN_RECORD_V3>() };
    Ok((r.MajorVersion, u128::from_le_bytes(r.FileReferenceNumber.Identifier), r.Reason, r.Usn))
}

fn wide_ids(tmp: &Path, vol: &str) {
    let j = match Journal::new(vol, FILE_TRAVERSE, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL) { Ok(j) => j, Err(e) => { println!("  no journal on {vol}: {e}"); return; } };
    let p = tmp.join("wide.txt"); fs::write(&p, "a").unwrap(); let f = File::open(&p).unwrap();
    let mut i: FILE_ID_INFO = unsafe { zeroed() }; unsafe { GetFileInformationByHandleEx(f.as_raw_handle(), FileIdInfo, (&raw mut i).cast(), size_of::<FILE_ID_INFO>() as u32) };
    println!("  its id {:x}, usn {}, that record {:x?}", u128::from_le_bytes(i.FileId.Identifier), usn_of(&f), one(&j, usn_of(&f)));
    let g = OpenOptions::new().append(true).open(&p).unwrap(); (&g).write_all(b"b").unwrap();
    println!("  held and written to: usn {}, that record {:x?}", usn_of(&f), one(&j, usn_of(&f)));
    let u = usn_of(&f); println!("  one record 1,000 times: {}", med(|| for _ in 0..1000 { let _ = one(&j, u); }));
    println!("  a record from long ago: {:x?}", one(&j, 4096));
    let mut old = vec![]; for e in fs::read_dir("C:\\Windows\\System32").unwrap().take(3000) { let e = e.unwrap(); if let Ok(f) = File::open(e.path()) { old.push((usn_of(&f), e.path())); } }
    let none = old.iter().filter(|o| o.0 <= 0).count(); let gone = old.iter().filter(|o| o.0 > 0 && one(&j, o.0).is_ok_and(|r| r.3 == o.0)).count();
    println!("  System32: {} opened, {none} without a usn, {gone} whose record is still there", old.len());
    let dir = tmp.join("list"); fs::create_dir_all(&dir).unwrap(); for i in 0..50 { fs::write(dir.join(format!("f{i}")), "x").unwrap(); }
    println!("  40 listings with wide ids: {}", med(|| { let mut buf = vec![0u64; 8192]; for _ in 0..40 { let h = stat_open(&dir, FILE_LIST_DIRECTORY | SYNCHRONIZE); unsafe { let mut io: IO_STATUS_BLOCK = zeroed(); let mut n = 0; while NtQueryDirectoryFile(h, null_mut(), None, null(), &mut io, buf.as_mut_ptr().cast(), 65536, FileIdExtdBothDirectoryInformation, false, null(), false) == 0 { n += 1; } assert!(n > 0); CloseHandle(h); } } }));
}

/// Whether a read oplock is granted, and by what error it's refused.
fn oplock(h: HANDLE, level: u32) -> String { unsafe {
    let mut i: REQUEST_OPLOCK_INPUT_BUFFER = zeroed(); i.StructureVersion = 1; i.StructureLength = size_of::<REQUEST_OPLOCK_INPUT_BUFFER>() as u16; i.RequestedOplockLevel = level; i.Flags = 1;
    let mut o: Box<REQUEST_OPLOCK_OUTPUT_BUFFER> = Box::new(zeroed()); let mut ov: Box<OVERLAPPED> = Box::new(zeroed()); ov.hEvent = CreateEventW(null(), 1, 0, null()); let mut n = 0;
    let ok = DeviceIoControl(h, FSCTL_REQUEST_OPLOCK, (&raw const i).cast(), size_of::<REQUEST_OPLOCK_INPUT_BUFFER>() as u32, (&raw mut *o).cast(), size_of::<REQUEST_OPLOCK_OUTPUT_BUFFER>() as u32, &mut n, &mut *ov);
    let e = GetLastError();
    let said = if ok != 0 { "done at once".into() } else if e == ERROR_IO_PENDING { "granted".into() } else { format!("refused {e}") };
    if ok == 0 && e == ERROR_IO_PENDING { CancelIoEx(h, &*ov); GetOverlappedResult(h, &*ov, &mut n, 1); }
    CloseHandle(ov.hEvent); said
} }

fn over(p: &Path, access: u32) -> HANDLE { let w = wide(p); unsafe { CreateFileW(w.as_ptr(), access, 7, null(), OPEN_EXISTING, FILE_FLAG_OVERLAPPED | FILE_FLAG_BACKUP_SEMANTICS, null_mut()) } }

fn close_record(h: HANDLE) -> Result<i64, u32> { let mut usn = 0i64; let mut n = 0; if unsafe { DeviceIoControl(h, FSCTL_WRITE_USN_CLOSE_RECORD, null(), 0, (&raw mut usn).cast(), 8, &mut n, null_mut()) } == 0 { Err(unsafe { GetLastError() }) } else { Ok(usn) } }

fn three(tmp: &Path, vol: &str) {
    let j = Journal::new(vol, FILE_TRAVERSE, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL).unwrap();
    let p = tmp.join("lock.txt"); fs::write(&p, vec![b'a'; 50_000]).unwrap();
    let show = |what: &str| { for (access, name) in [(FILE_READ_ATTRIBUTES | SYNCHRONIZE, "attributes"), (GENERIC_READ, "read")] { let h = over(&p, access); println!("  {what}, by {name}: R {}, RH {}, RW {}", oplock(h, 1), oplock(h, 3), oplock(h, 5)); unsafe { CloseHandle(h); } } };
    show("nobody else");
    for (what, code) in HOLDERS {
        let mut c = std::process::Command::new("python"); c.arg("-c").arg(code.replace("FILE", &p.display().to_string().replace('\\', "/"))).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()); let mut c = c.spawn().unwrap(); let mut b = [0u8; 2]; let _ = c.stdout.as_mut().unwrap().read(&mut b).unwrap();
        show(what); drop(c.stdin.take()); c.wait().unwrap();
    }
    let files: Vec<PathBuf> = (0..500).map(|i| { let q = tmp.join(format!("v{i}")); fs::write(&q, "x").unwrap(); q }).collect();
    println!("  500 files opened and closed: {}", med(|| for f in &files { let h = over(f, GENERIC_READ); unsafe { CloseHandle(h); } }));
    println!("  with an oplock asked for: {}", med(|| for f in &files { let h = over(f, GENERIC_READ); oplock(h, 1); unsafe { CloseHandle(h); } }));
    println!("close records");
    for access in [FILE_READ_ATTRIBUTES | SYNCHRONIZE, GENERIC_READ, GENERIC_WRITE] { let h = stat_open(&p, access); println!("  access {access:x}: {:?}", close_record(h)); unsafe { CloseHandle(h); } }
    let g = OpenOptions::new().append(true).open(&p).unwrap(); let r = File::open(&p).unwrap();
    for i in 0..3 { (&g).write_all(b"b").unwrap(); println!("  write {i}: usn {}, record {:x?}", usn_of(&r), one(&j, usn_of(&r))); (&g).write_all(b"b").unwrap(); println!("   again: usn {}", usn_of(&r)); println!("   close record {:?}, then usn {}, record {:x?}", close_record(r.as_raw_handle()), usn_of(&r), one(&j, usn_of(&r))); }
    let hs: Vec<HANDLE> = files.iter().map(|f| stat_open(f, GENERIC_READ)).collect();
    println!("  500 close records: {}", med(|| for h in &hs { let _ = close_record(*h); }));
    println!("  500 last usns: {}", med(|| for f in &files { let f = File::open(f).unwrap(); usn_of(&f); }));
}

fn stores() {
    let n = 24 << 20; let data = vec![b'q'; n];
    println!("  24 MB scanned in own memory: {}", med(|| { std::hint::black_box(memchr(&data)); }));
    unsafe {
        let p = std::env::temp_dir().join("store.tmp"); let w = wide(&p);
        let h = CreateFileW(w.as_ptr(), GENERIC_READ | GENERIC_WRITE | 0x10000, 7, null(), CREATE_ALWAYS, FILE_ATTRIBUTE_TEMPORARY | FILE_FLAG_DELETE_ON_CLOSE, null_mut());
        let m = CreateFileMappingW(h, null(), PAGE_READWRITE, 0, n as u32, null()); let v = MapViewOfFile(m, FILE_MAP_WRITE, 0, 0, 0);
        let t = Instant::now(); std::ptr::copy_nonoverlapping(data.as_ptr(), v.Value.cast(), n); println!("  24 MB written into a temporary file's mapping: {:?}", t.elapsed());
        let s = std::slice::from_raw_parts(v.Value.cast::<u8>(), n);
        println!("  scanned there: {}", med(|| { std::hint::black_box(memchr(s)); }));
        let mut c: PROCESS_MEMORY_COUNTERS_EX = zeroed(); K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32); println!("  private {} MB, working set {} MB", c.PrivateUsage >> 20, c.WorkingSetSize >> 20);
        println!("  let go of the working set: {}", VirtualUnlock(v.Value, n)); K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32); println!("  private {} MB, working set {} MB", c.PrivateUsage >> 20, c.WorkingSetSize >> 20);
        let t = Instant::now(); std::hint::black_box(memchr(s)); println!("  scanned after that: {:?}", t.elapsed());
        UnmapViewOfFile(v); CloseHandle(m); CloseHandle(h);
    }
}
fn memchr(s: &[u8]) -> usize { s.iter().filter(|b| **b == b'\n').count() }

fn main() {
    if std::env::args().nth(1).as_deref() == Some("two") {
        let tmp = std::env::temp_dir().join(format!("usnprobe{}", std::process::id())); fs::create_dir_all(&tmp).unwrap();
        println!("in use"); in_use(&tmp); println!("wide ids"); wide_ids(&tmp, "C:\\"); println!("stores"); stores();
        if let Some(d) = std::env::args().nth(2) { let t = PathBuf::from(format!("{d}\\probe")); fs::create_dir_all(&t).unwrap(); println!("on {d}"); wide_ids(&t, &format!("{d}\\")); scenarios(&t, &format!("{d}\\"), FILE_TRAVERSE, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL); }
        let _ = fs::remove_dir_all(&tmp); return;
    }
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    if mode == "three" {
        let tmp = std::env::temp_dir().join(format!("usnprobe{}", std::process::id())); fs::create_dir_all(&tmp).unwrap(); three(&tmp, "C:\\");
        if let Some(d) = args.next() { println!("on {d}"); let t = PathBuf::from(format!("{d}\\probe3")); if fs::create_dir_all(&t).is_ok() { three(&t, &format!("{d}\\")); } else { println!("  not allowed there"); } }
        let _ = fs::remove_dir_all(&tmp); return;
    }
    if mode == "low" { let rest = args.next().unwrap_or("run".into()); unsafe {
        let mut t = null_mut(); OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut t);
        let mut sid = [0u8; 68]; let mut n = 68; CreateWellKnownSid(WinBuiltinAdministratorsSid, null_mut(), sid.as_mut_ptr().cast(), &mut n);
        let deny = SID_AND_ATTRIBUTES { Sid: sid.as_mut_ptr().cast(), Attributes: 0 }; let mut r = null_mut();
        println!("restricted token: {}", CreateRestrictedToken(t, DISABLE_MAX_PRIVILEGE | LUA_TOKEN, 1, &deny, 0, null(), 0, null(), &mut r));
        let exe = std::env::current_exe().unwrap(); let mut cmd = wide(format!("\"{}\" {rest}", exe.display()));
        let mut si: STARTUPINFOW = zeroed(); si.cb = size_of::<STARTUPINFOW>() as u32; let mut pi: PROCESS_INFORMATION = zeroed();
        let ok = CreateProcessAsUserW(r, null(), cmd.as_mut_ptr(), null(), null(), 1, 0, null(), null(), &si, &mut pi);
        println!("started: {ok} {}", if ok == 0 { GetLastError() } else { 0 });
        WaitForSingleObject(pi.hProcess, INFINITE);
    } return; }
    for d in ["C", "D", "E"] {
        if !Path::new(&format!("{d}:\\")).exists() { continue; }
        let mut fs_name = [0u16; 32]; let root = wide(format!("{d}:\\")); unsafe { GetVolumeInformationW(root.as_ptr(), null_mut(), 0, null_mut(), null_mut(), null_mut(), fs_name.as_mut_ptr(), 32); }
        println!("{d}: {}", String::from_utf16_lossy(&fs_name).trim_end_matches('\0'));
        for (vol, what) in [(format!("\\\\.\\{d}:"), "volume"), (format!("{d}:\\"), "root folder")] { for access in [0, FILE_TRAVERSE, FILE_READ_ATTRIBUTES, FILE_LIST_DIRECTORY, GENERIC_READ] { for (how, name) in [(FSCTL_READ_USN_JOURNAL, "privileged"), (FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, "unprivileged")] {
            println!(" {what} access {access:x} {name}: {}", match Journal::new(&vol, access, how) { Ok(j) => format!("works, at {}", j.next), Err(e) => e });
        } } }
    }
    let tmp = std::env::temp_dir().join(format!("usnprobe{}", std::process::id())); fs::create_dir_all(&tmp).unwrap(); println!("temp {}", tmp.display());
    let vol = format!("\\\\.\\{}:", &tmp.display().to_string()[..1]);
    for (access, how, name) in [(FILE_TRAVERSE, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, "unprivileged"), (GENERIC_READ, FSCTL_READ_USN_JOURNAL, "privileged")] {
        println!("{name}"); let d = tmp.join(name); fs::create_dir_all(&d).unwrap(); scenarios(&d, &vol, access, how);
    }
    costs(&tmp);
    let _ = fs::remove_dir_all(&tmp);
}
