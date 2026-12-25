// Whether an open may itself tell that nobody else has a file open (FILE_RESERVE_OPFILTER), what that costs, and what reading into room of the right size costs.
use std::ffi::c_void;
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Barrier;
use std::time::Instant;
type H = *mut c_void;
#[repr(C)] struct Ustr { len: u16, max: u16, buf: *const u16 }
#[repr(C)] struct Oa { len: u32, root: H, name: *const Ustr, attr: u32, sd: *const c_void, qos: *const c_void }
#[repr(C)] #[derive(Clone, Copy)] struct Iosb { status: usize, info: usize }
#[repr(C)] struct OpIn { v: u16, l: u16, level: u32, flags: u32 }
#[repr(C)] struct Room { io: Iosb, out: [u8; 32] }
#[link(name = "kernel32")] extern "system" {
    fn CreateFileW(n: *const u16, a: u32, s: u32, sa: *const c_void, d: u32, f: u32, t: H) -> H;
    fn CreateEventW(a: *const c_void, m: i32, i: i32, n: *const u16) -> H;
    fn CreateFileMappingW(h: H, a: *const c_void, p: u32, hi: u32, lo: u32, n: *const u16) -> H;
    fn MapViewOfFile(h: H, a: u32, hi: u32, lo: u32, n: usize) -> *mut u8;
    fn UnmapViewOfFile(p: *mut u8) -> i32;
    fn WriteFile(h: H, b: *const u8, n: u32, w: *mut u32, o: H) -> i32;
    fn CreateIoCompletionPort(h: H, p: H, k: usize, n: u32) -> H; fn GetFileInformationByHandleEx(h: H, c: i32, i: *mut u8, n: u32) -> i32; fn TerminateProcess(h: H, c: u32) -> i32;
    fn GetCurrentProcess() -> H;
}
#[link(name = "ntdll")] extern "system" {
    fn NtCreateFile(h: *mut H, a: u32, oa: *const Oa, io: *mut Iosb, sz: *const i64, attr: u32, share: u32, disp: u32, opt: u32, ea: *const c_void, eal: u32) -> i32;
    fn NtReadFile(h: H, e: H, a: *const c_void, c: *const c_void, io: *mut Iosb, b: *mut u8, n: u32, off: *const i64, k: *const u32) -> i32;
    fn NtFsControlFile(h: H, e: H, a: *const c_void, c: *const c_void, io: *mut Iosb, code: u32, i: *const c_void, il: u32, o: *mut c_void, ol: u32) -> i32;
    fn NtWaitForSingleObject(h: H, alert: u8, t: *const i64) -> i32;
    fn NtClose(h: H) -> i32;
}
const OPLOCK: u32 = 0x0009_0240;
const FILTER: u32 = 0x0009_005C;
const RESERVE: u32 = 0x0010_0000;
const NEEDS: u32 = 0x0001_0000;
const READ: u32 = 0x8010_0000;
const NIL: H = std::ptr::null_mut();
fn wide(p: &Path) -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() }
struct Dir { path: PathBuf, h: usize, names: Vec<Vec<u16>>, ids: Vec<Vec<u16>> }
unsafe fn nt(root: H, w: &[u16], access: u32, share: u32, opt: u32) -> (i32, H) {
    let len = (w.len() * 2) as u16; let u = Ustr { len, max: len, buf: w.as_ptr() };
    let oa = Oa { len: std::mem::size_of::<Oa>() as u32, root, name: &u, attr: 0, sd: std::ptr::null(), qos: std::ptr::null() };
    let (mut h, mut io) = (NIL, Iosb { status: 0, info: 0 });
    let s = NtCreateFile(&mut h, access, &oa, &mut io, std::ptr::null(), 0, share, 1, opt, std::ptr::null(), 0); (s, h)
}
unsafe fn hold(h: H, level: u32, room: *mut Room) -> i32 {
    let i = OpIn { v: 1, l: 12, level, flags: 1 };
    NtFsControlFile(h, NIL, std::ptr::null(), std::ptr::null(), &raw mut (*room).io, OPLOCK, (&raw const i).cast(), 12, (&raw mut (*room).out).cast(), 24)
}
unsafe fn read(h: H, ev: H, to: *mut u8, most: u32) -> usize {
    let mut b = Iosb { status: 0, info: 0 }; let zero = 0i64;
    if NtReadFile(h, ev, std::ptr::null(), std::ptr::null(), &mut b, to, most, &zero, std::ptr::null()) == 0x103 { NtWaitForSingleObject(ev, 0, std::ptr::null()); }
    b.info
}
#[derive(Clone, Copy)] struct Way { name: &'static str, opt: u32, level: u32, exact: bool, later: bool, late_hold: bool, by_id: bool, port: bool }
fn run(way: Way, dirs: &[Dir], threads: usize, size: usize) -> (f64, f64) {
    let files: Vec<(usize, usize)> = (0..40).flat_map(|d| (0..50).map(move |f| (d, f))).collect();
    let next = AtomicUsize::new(0); let gate = Barrier::new(threads + 1); let mid = Barrier::new(threads + 1);
    let (mut a, mut b) = (0.0, 0.0); let port = unsafe { CreateIoCompletionPort(-1isize as H, NIL, 0, 0) } as usize;
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads).map(|_| s.spawn(|| unsafe {
            let ev = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()); let mut fixed = vec![1u8; 1 << 16]; let mut texts: Vec<Vec<u8>> = Vec::with_capacity(2000);
            let mut kept: Vec<usize> = Vec::with_capacity(2000); let mut rooms: Vec<Room> = Vec::with_capacity(4000); let mut sum = 0usize;
            gate.wait();
            loop {
                let at = next.fetch_add(16, Ordering::Relaxed); if at >= files.len() { break }
                for &(d, f) in &files[at..(at + 16).min(files.len())] {
                    let (s, h) = if way.by_id { nt(dirs[d].h as H, &dirs[d].ids[f], READ, 7, 0x2040) } else { nt(dirs[d].h as H, &dirs[d].names[f], READ, 7, way.opt | 0x40) }; assert!(s == 0, "{s:x}"); if way.port { assert!(!CreateIoCompletionPort(h, port as H, 0, 0).is_null()); }
                    if way.level != 0 && !way.late_hold { rooms.push(std::mem::zeroed()); let r: *mut Room = rooms.last_mut().unwrap(); sum += hold(h, way.level, r) as usize; }
                    if way.exact { let mut t: Vec<u8> = Vec::with_capacity(size + 1); let n = read(h, ev, t.as_mut_ptr(), size as u32 + 1); t.set_len(n); sum += n; texts.push(t) } else { sum += read(h, ev, fixed.as_mut_ptr(), 1 << 16); }
                    if way.later { kept.push(h as usize) } else { NtClose(h); }
                }
            }
            mid.wait(); mid.wait();
            for h in kept { let h = h as H; if way.late_hold { rooms.push(std::mem::zeroed()); let r: *mut Room = rooms.last_mut().unwrap(); sum += hold(h, way.level, r) as usize; } NtClose(h); }
            mid.wait();
            std::hint::black_box((sum, &mut rooms, &mut fixed, &mut texts)); NtClose(ev);
        })).collect();
        gate.wait(); let start = Instant::now(); mid.wait(); a = start.elapsed().as_secs_f64() * 1e3; let start = Instant::now(); mid.wait(); mid.wait(); b = start.elapsed().as_secs_f64() * 1e3;
        for h in hs { h.join().unwrap(); }
    });
    (a, b)
}
/// What Windows says to each way of asking, while somebody else does something with the file.
unsafe fn meaning(root: &Path) {
    let folder = root.join("meaning"); std::fs::create_dir_all(&folder).unwrap(); let file = folder.join("a.txt"); let name: Vec<u16> = "a.txt".encode_utf16().collect();
    let dir = CreateFileW(wide(&folder).as_ptr(), 0x0010_0001 | 0x20, 7, std::ptr::null(), 3, 0x0200_0000, NIL);
    std::fs::write(&file, vec![b'a'; 5000]).unwrap();
    let ask = |what: &str| {
        let mut line = format!("{what:<34}");
        for (way, opt, access) in [("reserve", RESERVE, READ), ("reserve+attributes", RESERVE, 0x0010_0080), ("needs", NEEDS, READ), ("both", RESERVE | NEEDS, READ), ("plain", 0, READ)] {
            let (s, h) = nt(dir, &name, access, 7, opt | 0x40);
            line += &format!(" {way}: {s:x}");
            if s == 0 { let mut r: Box<Room> = Box::new(std::mem::zeroed()); let l = hold(h, 7, &mut *r); line += &format!(" hold {l:x}"); NtClose(h); Box::leak(r); }
            line += ";";
        }
        println!("{line}");
    };
    ask("nobody");
    let h = CreateFileW(wide(&file).as_ptr(), 0x8000_0000, 7, std::ptr::null(), 3, 0, NIL); ask("a reader"); NtClose(h);
    let h = CreateFileW(wide(&file).as_ptr(), 0x80, 7, std::ptr::null(), 3, 0, NIL); ask("one who asks for attributes only"); NtClose(h);
    let h = CreateFileW(wide(&file).as_ptr(), 0x4000_0000, 7, std::ptr::null(), 3, 0, NIL); ask("a writer"); let mut n = 0; WriteFile(h, b"bb".as_ptr(), 2, &mut n, NIL); ask("a writer that wrote"); NtClose(h); ask("nobody again");
    for (what, protect, access) in [("mapped to be read, closed", 2u32, 4u32), ("mapped to be written, closed", 4, 2)] {
        let h = CreateFileW(wide(&file).as_ptr(), 0xC000_0000, 7, std::ptr::null(), 3, 0, NIL); let m = CreateFileMappingW(h, std::ptr::null(), protect, 0, 0, std::ptr::null()); let p = MapViewOfFile(m, access, 0, 0, 0); assert!(!p.is_null());
        NtClose(m); NtClose(h); ask(what); if access == 2 { *p = b'c'; ask("the same after a write"); } UnmapViewOfFile(p); ask("unmapped");
    }
    // What another meets while a file is open in each way.
    for (way, opt, held) in [("plain", 0u32, false), ("reserve", RESERVE, false), ("reserve and held", RESERVE, true), ("plain and held", 0, true)] {
        let (s, h) = nt(dir, &name, READ, 7, opt | 0x40); let mut r: Box<Room> = Box::new(std::mem::zeroed()); let l = if held { hold(h, 7, &mut *r) } else { 0 };
        let other = std::thread::spawn({ let file = file.clone(); move || { let start = Instant::now(); let mut out = String::new();
            for (what, access, share) in [("read", 0x8000_0000u32, 7u32), ("write", 0x4000_0000, 7), ("write, shares nothing", 0x4000_0000, 0), ("write, shares reading", 0x4000_0000, 1), ("delete", 0x0001_0000, 7)] {
                let h = CreateFileW(wide(&file).as_ptr(), access, share, std::ptr::null(), 3, 0, NIL); let e = std::io::Error::last_os_error().raw_os_error(); let ok = h as isize != -1; if ok { NtClose(h); }
                out += &format!(" {what}: {} after {:.1};", if ok { "fine".to_owned() } else { format!("{e:?}") }, start.elapsed().as_secs_f64() * 1e3); } out } });
        std::thread::sleep(std::time::Duration::from_millis(200)); NtClose(h); println!("open {way:<18} {s:x} {l:x}: others:{}", other.join().unwrap()); Box::leak(r);
    }
}
fn main() { unsafe {
    let root = std::env::temp_dir().join("parts-probe3"); let own = std::env::args().nth(1); let is_own = own.is_some();
    if !is_own { let _ = std::fs::remove_dir_all(&root); }
    let text = "fn some_function(a: usize) -> usize { a + 1 } // words of a line\n".repeat(130); let mut dirs = Vec::new();
    for f in 0..40 {
        let path = root.join(format!("module_{f}")); if !is_own { std::fs::create_dir_all(&path).unwrap(); } let mut names = Vec::new();
        for n in 0..50 { let name = format!("file_{n}.rs"); if !is_own { std::fs::write(path.join(&name), &text).unwrap(); } names.push(name.encode_utf16().collect()); }
        let h = CreateFileW(wide(&path).as_ptr(), 0x0010_0001 | 0x20, 7, std::ptr::null(), 3, 0x0200_0000, NIL); assert!(h as isize != -1);
        let mut ids = Vec::new(); if !is_own { for n in 0..50 { let f = CreateFileW(wide(&path.join(format!("file_{n}.rs"))).as_ptr(), 0x80, 7, std::ptr::null(), 3, 0, NIL); let mut b = [0u16; 12]; assert!(GetFileInformationByHandleEx(f, 18, b.as_mut_ptr().cast(), 24) != 0); NtClose(f); ids.push(b[4..8].to_vec()); } }
        dirs.push(Dir { path, h: h as usize, names, ids });
    }
    if let Some(own) = own { // a process that ends with so many files open
        let mut n = 0; if own != "none" { for d in &dirs { for f in &d.names { let (s, h) = nt(d.h as H, f, READ, 7, 0x40); assert!(s == 0); if own == "held" { let r = Box::leak(Box::new(std::mem::zeroed())); n += hold(h, 7, r) as usize; } n += 1; } } }
        println!("{}", if n > 0 { "some" } else { "none" }); std::io::stdout().flush().unwrap(); TerminateProcess(GetCurrentProcess(), 0);
    }
    meaning(&root);
    std::thread::sleep(std::time::Duration::from_secs(3));
    let w = Way { name: "open read close", opt: 0, level: 0, exact: false, later: false, late_hold: false, by_id: false, port: false };
    let h = Way { name: "open hold read close", level: 7, ..w };
    let ways = [w, Way { name: "by number: open read close", by_id: true, ..w }, h, Way { name: "by number: open hold read close", by_id: true, ..h }, Way { name: "open read>exact close", exact: true, ..w }, Way { name: "open hold read>exact close", exact: true, ..h },
        Way { name: "open hold(RW) read>exact close", exact: true, level: 5, ..h }, Way { name: "open hold read>exact | close", exact: true, later: true, ..h }, Way { name: "open port hold read>exact | close", exact: true, later: true, port: true, ..h }, Way { name: "open read>exact | hold close", exact: true, later: true, late_hold: true, ..h }, Way { name: "open read>exact | close", exact: true, later: true, ..w }];
    println!("ms for 2,000 files, best and median of 9 | the best of the later part");
    for way in ways { let mut row = format!("{:<42}", way.name); for threads in [1, 2, 4, 6] { let mut all: Vec<_> = (0..9).map(|_| run(way, &dirs, threads, text.len())).collect(); all.sort_by(|a, b| a.0.total_cmp(&b.0)); let late = all.iter().map(|x| x.1).fold(f64::MAX, f64::min); row += &format!("{:>8.1}{:>5.1} |{:>4.1}", all[0].0, all[4].0, late); } println!("{row}"); }
    let exe = std::env::current_exe().unwrap();
    for own in ["none", "open", "held"] { let mut all: Vec<f64> = (0..12).map(|_| { let mut c = std::process::Command::new(&exe).arg(own).stdout(std::process::Stdio::piped()).spawn().unwrap(); let mut b = [0u8; 4]; c.stdout.as_mut().unwrap().read_exact(&mut b).unwrap(); let start = Instant::now(); c.wait().unwrap(); start.elapsed().as_secs_f64() * 1e3 }).collect(); all.sort_by(f64::total_cmp); println!("end of a process with files {own}: {:.2} {:.2}", all[0], all[6]); }
    let _ = (FILTER, dirs.iter().map(|d| d.path.as_os_str().len()).sum::<usize>());
} }
