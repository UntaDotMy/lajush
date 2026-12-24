#![allow(non_snake_case, non_camel_case_types)]
use std::ffi::c_void;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;
type H = *mut c_void;
#[repr(C)]
struct UStr { len: u16, max: u16, buf: *const u16 }
#[repr(C)]
struct Attr { len: u32, root: H, name: *const UStr, attrs: u32, sd: *const c_void, qos: *const c_void }
#[repr(C)]
struct Iosb { status: usize, info: usize }
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtOpenFile(h: *mut H, access: u32, a: *const Attr, io: *mut Iosb, share: u32, options: u32) -> i32;
    fn NtReadFile(h: H, ev: H, apc: *const c_void, ctx: *const c_void, io: *mut Iosb, buf: *mut u8, len: u32, off: *const i64, key: *const u32) -> i32;
    fn NtClose(h: H) -> i32;
    fn NtQueryInformationByName(a: *const Attr, io: *mut Iosb, buf: *mut c_void, len: u32, class: u32) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sd: *const c_void, how: u32, flags: u32, t: H) -> H;
    fn DeviceIoControl(h: H, code: u32, i: *const c_void, il: u32, o: *mut c_void, ol: u32, got: *mut u32, ov: *mut c_void) -> i32;
    fn GetFileInformationByHandleEx(h: H, class: u32, buf: *mut c_void, len: u32) -> i32;
    fn GetLastError() -> u32;
    fn CreateFileMappingW(h: H, sd: *const c_void, prot: u32, hi: u32, lo: u32, name: *const u16) -> H;
    fn MapViewOfFile(h: H, access: u32, hi: u32, lo: u32, len: usize) -> *mut u8;
}
fn wide(p: &Path) -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() }
fn open_dir(p: &Path, access: u32) -> H { unsafe { CreateFileW(wide(p).as_ptr(), access, 7, null(), 3, 0x0200_0000, null_mut()) } }
fn nt_open(root: H, name: &[u16], access: u32, options: u32) -> Result<H, i32> {
    let u = UStr { len: (name.len() * 2) as u16, max: (name.len() * 2) as u16, buf: name.as_ptr() };
    let a = Attr { len: size_of::<Attr>() as u32, root, name: &u, attrs: 0x40, sd: null(), qos: null() };
    let (mut h, mut io) = (null_mut(), Iosb { status: 0, info: 0 });
    let s = unsafe { NtOpenFile(&mut h, access, &a, &mut io, 7, options) };
    if s < 0 { Err(s) } else { Ok(h) }
}
fn by_name(root: H, name: &[u16]) -> Result<[i64; 9], i32> {
    let u = UStr { len: (name.len() * 2) as u16, max: (name.len() * 2) as u16, buf: name.as_ptr() };
    let a = Attr { len: size_of::<Attr>() as u32, root, name: &u, attrs: 0x40, sd: null(), qos: null() };
    let (mut io, mut out) = (Iosb { status: 0, info: 0 }, [0_i64; 9]);
    let s = unsafe { NtQueryInformationByName(&a, &mut io, out.as_mut_ptr().cast(), 72, 68) };
    if s < 0 { Err(s) } else { Ok(out) }
}
struct Folder { path: PathBuf, files: Vec<(PathBuf, Vec<u16>)> }
fn timed(threads: usize, folders: &[Folder], act: &(dyn Fn(&Folder, &mut [u8]) -> u64 + Sync)) -> f64 {
    let mut all = Vec::new();
    for _ in 0..15 {
        let (next, sum) = (AtomicUsize::new(0), AtomicU64::new(0));
        let from = Instant::now();
        std::thread::scope(|s| for _ in 0..threads { s.spawn(|| {
            let mut buf = vec![0_u8; 1 << 16];
            loop { let i = next.fetch_add(1, Relaxed); if i >= folders.len() { break; } sum.fetch_add(act(&folders[i], &mut buf), Relaxed); }
        }); });
        all.push(from.elapsed().as_secs_f64() * 1e3);
        assert!(sum.load(Relaxed) > 0);
    }
    all.sort_by(f64::total_cmp);
    all[7]
}
fn list(folder: &Folder, buf: &mut [u8]) -> u64 {
    let h = open_dir(&folder.path, 1);
    let mut n = 0;
    while unsafe { GetFileInformationByHandleEx(h, 10, buf.as_mut_ptr().cast(), buf.len() as u32) } != 0 { n += 1; }
    unsafe { NtClose(h) };
    n + 1
}
fn main() {
    let root = std::env::temp_dir().join("io-probe");
    let _ = fs::remove_dir_all(&root);
    let mut folders = Vec::new();
    for d in 0..100 {
        let path = root.join(format!("src{}", d % 10)).join(format!("part{d}"));
        fs::create_dir_all(&path).unwrap();
        let mut files = Vec::new();
        for f in 0..20 {
            let p = path.join(format!("file{f}.rs"));
            fs::write(&p, format!("fn value_{f}() {{ let x = {f}; }}\n").repeat(200)).unwrap();
            let name = format!("file{f}.rs").encode_utf16().collect();
            files.push((p, name));
        }
        folders.push(Folder { path, files });
    }
    println!("cpus {:?} root {root:?}", std::thread::available_parallelism());
    let std_read = |f: &Folder, buf: &mut [u8]| f.files.iter().map(|(p, _)| fs::File::open(p).unwrap().read(buf).unwrap() as u64).sum::<u64>();
    let nt_read = |f: &Folder, buf: &mut [u8]| {
        let d = open_dir(&f.path, 0x20 | 0x10_0000);
        let sum = f.files.iter().map(|(_, name)| unsafe {
            let h = nt_open(d, name, 1 | 0x10_0000, 0x20 | 0x40).unwrap();
            let mut io = Iosb { status: 0, info: 0 };
            let s = NtReadFile(h, null_mut(), null(), null(), &mut io, buf.as_mut_ptr(), buf.len() as u32, null(), null());
            assert!(s >= 0, "read {s:x}");
            NtClose(h);
            io.info as u64
        }).sum::<u64>();
        unsafe { NtClose(d) };
        sum
    };
    let nt_attr = |f: &Folder, _: &mut [u8]| {
        let d = open_dir(&f.path, 0x20 | 0x10_0000);
        for (_, name) in &f.files { unsafe { NtClose(nt_open(d, name, 0x80, 0x40).unwrap()); } }
        unsafe { NtClose(d) };
        1
    };
    let nt_name = |f: &Folder, _: &mut [u8]| {
        let d = open_dir(&f.path, 0x20 | 0x10_0000);
        for (_, name) in &f.files { by_name(d, name).unwrap(); }
        unsafe { NtClose(d) };
        1
    };
    let std_stat = |f: &Folder, _: &mut [u8]| f.files.iter().map(|(p, _)| p.metadata().unwrap().len()).sum::<u64>();
    let std_list = |f: &Folder, _: &mut [u8]| fs::read_dir(&f.path).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).sum::<u64>();
    let tests: [(&str, &(dyn Fn(&Folder, &mut [u8]) -> u64 + Sync)); 7] = [("std open+read+close", &std_read), ("nt open+read+close", &nt_read), ("nt open attributes+close", &nt_attr), ("nt by name", &nt_name), ("std metadata", &std_stat), ("list by handle", &list), ("std list", &std_list)];
    for (name, act) in tests {
        print!("io {name:26}");
        for threads in [1, 2, 4, 8, 16] { print!(" {:8.2}", timed(threads, &folders, act)); }
        println!(" ms for 2000 files in 100 folders, 1 2 4 8 16 threads");
    }
    let (mut o, mut r, mut c) = (0.0, 0.0, 0.0);
    let mut buf = vec![0_u8; 1 << 16];
    for f in &folders { for (p, _) in &f.files {
        let a = Instant::now(); let mut file = fs::File::open(p).unwrap();
        let b = Instant::now(); file.read(&mut buf).unwrap();
        let d = Instant::now(); drop(file);
        o += (b - a).as_secs_f64(); r += (d - b).as_secs_f64(); c += d.elapsed().as_secs_f64();
    } }
    println!("part per file us: open {:.1} read {:.1} close {:.1}", o * 500.0, r * 500.0, c * 500.0);
    let log = root.join("held.log");
    fs::write(&log, "0123456789\n").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let rootd = open_dir(&root, 0x20 | 0x10_0000);
    let name: Vec<u16> = "held.log".encode_utf16().collect();
    let tell = |what: &str| {
        let n = by_name(rootd, &name).map(|a| (a[1] % 100_000_000_000, a[3] % 100_000_000_000, a[4] % 100_000_000_000, a[6]));
        let m = log.metadata().unwrap();
        let l = fs::read_dir(&root).unwrap().map(|e| e.unwrap()).find(|e| e.file_name() == "held.log").unwrap().metadata().unwrap();
        println!("held {what:28} name(create,write,change,size) {n:?} | open {} {:?} | list {} {:?}", m.len(), m.modified().unwrap(), l.len(), l.modified().unwrap());
    };
    tell("before");
    let mut held = fs::OpenOptions::new().read(true).write(true).share_mode(7).open(&log).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    held.write_all(b"abc").unwrap();
    tell("same size, still open");
    std::thread::sleep(std::time::Duration::from_millis(50));
    held.seek(SeekFrom::Start(0)).unwrap(); held.write_all(b"xyz").unwrap();
    tell("same size again, still open");
    std::thread::sleep(std::time::Duration::from_millis(50));
    held.seek(SeekFrom::End(0)).unwrap(); held.write_all(b"more\n").unwrap();
    tell("longer, still open");
    unsafe {
        let map = CreateFileMappingW(held.as_raw_handle().cast(), null(), 4, 0, 0, null());
        let view = MapViewOfFile(map, 2, 0, 0, 0);
        std::thread::sleep(std::time::Duration::from_millis(50));
        *view = b'M';
        tell("by a mapping, still open");
        drop(held);
        tell("closed, mapping stays");
        std::thread::sleep(std::time::Duration::from_millis(50));
        *view = b'N';
        tell("by the mapping after close");
        println!("held now reads {:?}", fs::read_to_string(&log).unwrap());
    }
    let dir = open_dir(&root, 0x20 | 0x80);
    let mut out = [0_u64; 10];
    let mut got = 0;
    let ok = unsafe { DeviceIoControl(dir, 0x0009_00f4, null(), 0, out.as_mut_ptr().cast(), 80, &mut got, null_mut()) };
    println!("usn query on a folder {ok} {} id {:x} first {} next {}", unsafe { GetLastError() }, out[0], out[1], out[2]);
    #[repr(C)]
    struct ReadUsn { start: i64, mask: u32, only_close: u32, timeout: u64, wait: u64, id: u64, min: u16, max: u16 }
    let from = Instant::now();
    let ask = ReadUsn { start: (out[2] as i64 - 4000).max(out[1] as i64), mask: u32::MAX, only_close: 0, timeout: 0, wait: 0, id: out[0], min: 2, max: 3 };
    let mut records = vec![0_u8; 1 << 16];
    for (what, code) in [("unprivileged", 0x0009_03ab_u32), ("usual", 0x0009_00bb)] {
        let ok = unsafe { DeviceIoControl(dir, code, (&raw const ask).cast(), size_of::<ReadUsn>() as u32, records.as_mut_ptr().cast(), 1 << 16, &mut got, null_mut()) };
        println!("usn read {what} {ok} {} got {got} in {:?}", unsafe { GetLastError() }, from.elapsed());
    }
    let _ = fs::remove_dir_all(&root);
}
