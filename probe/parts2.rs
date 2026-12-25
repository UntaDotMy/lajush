// What the first search of 2,000 small files is made of on Windows: ways to open, hold, read, close and list, with several threads.
use std::ffi::c_void;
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
#[repr(C)] struct HRef { kind: i32, h: H }
#[repr(C)] struct BRef { kind: i32, p: *mut u8 }
#[repr(C)] struct Flags { a: i32, b: i32 }
#[repr(C)] #[derive(Clone, Copy)] struct Cqe { user: usize, code: i32, info: usize }
#[link(name = "kernel32")] extern "system" {
    fn CreateFileW(n: *const u16, a: u32, s: u32, sa: *const c_void, d: u32, f: u32, t: H) -> H;
    fn CreateEventW(a: *const c_void, m: i32, i: i32, n: *const u16) -> H;
    fn GetFileInformationByHandleEx(h: H, c: i32, i: *mut u8, n: u32) -> i32;
    fn VirtualAlloc(a: *mut c_void, n: usize, t: u32, p: u32) -> *mut u8;
    fn VirtualFree(a: *mut u8, n: usize, t: u32) -> i32;
    fn GetLogicalProcessorInformation(b: *mut u8, n: *mut u32) -> i32;
    fn GetProcAddress(m: H, n: *const u8) -> *const c_void;
    fn LoadLibraryA(n: *const u8) -> H;
    fn GetProcessTimes(p: H, a: *mut u64, b: *mut u64, k: *mut u64, u: *mut u64) -> i32;
    fn GetCurrentProcess() -> H;
}
#[link(name = "ntdll")] extern "system" {
    fn NtCreateFile(h: *mut H, a: u32, oa: *const Oa, io: *mut Iosb, sz: *const i64, attr: u32, share: u32, disp: u32, opt: u32, ea: *const c_void, eal: u32) -> i32;
    fn NtReadFile(h: H, e: H, a: *const c_void, c: *const c_void, io: *mut Iosb, b: *mut u8, n: u32, off: *const i64, k: *const u32) -> i32;
    fn NtFsControlFile(h: H, e: H, a: *const c_void, c: *const c_void, io: *mut Iosb, code: u32, i: *const c_void, il: u32, o: *mut c_void, ol: u32) -> i32;
    fn NtWaitForSingleObject(h: H, alert: u8, t: *const i64) -> i32;
    fn NtQueryDirectoryFile(h: H, e: H, a: *const c_void, c: *const c_void, io: *mut Iosb, b: *mut u8, n: u32, class: i32, single: u8, name: *const Ustr, restart: u8) -> i32;
    fn NtClose(h: H) -> i32;
}
const OPLOCK: u32 = 0x0009_0240;
static VERSION: AtomicUsize = AtomicUsize::new(1);
const BAD: H = usize::MAX as H;
const READ: u32 = 0x8010_0000;
fn wide(p: &Path) -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() }
struct Dir { path: PathBuf, h: usize, names: Vec<Vec<u16>> }
unsafe fn nt_open(root: H, w: &[u16], access: u32, opt: u32) -> H {
    let len = (w.len() * 2) as u16; let u = Ustr { len, max: len, buf: w.as_ptr() };
    let oa = Oa { len: std::mem::size_of::<Oa>() as u32, root, name: &u, attr: 0, sd: std::ptr::null(), qos: std::ptr::null() };
    let (mut h, mut io) = (std::ptr::null_mut(), Iosb { status: 0, info: 0 });
    let s = NtCreateFile(&mut h, access, &oa, &mut io, std::ptr::null(), 0, 7, 1, opt, std::ptr::null(), 0); assert!(s == 0, "{s:x}"); h
}
unsafe fn hold(h: H, level: u32, room: *mut Room) -> bool {
    let i = OpIn { v: 1, l: 12, level, flags: 1 };
    NtFsControlFile(h, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), &raw mut (*room).io, OPLOCK, (&raw const i).cast(), 12, (&raw mut (*room).out).cast(), 24) == 0x103
}
unsafe fn read(h: H, ev: H, to: *mut u8, most: u32) -> usize {
    let mut b = Iosb { status: 0, info: 0 }; let zero = 0i64;
    if NtReadFile(h, ev, std::ptr::null(), std::ptr::null(), &mut b, to, most, &zero, std::ptr::null()) == 0x103 { NtWaitForSingleObject(ev, 0, std::ptr::null()); }
    b.info
}
fn cpu() -> f64 { let (mut a, mut b, mut k, mut u) = (0, 0, 0, 0); unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u); } (k + u) as f64 / 1e4 }
#[derive(Clone, Copy)] struct Way { name: &'static str, opt: u32, level: u32, arena: bool, later: bool, late_hold: bool, ring: bool, access: u32 }
type NewRing = unsafe extern "system" fn(i32, Flags, u32, u32, *mut H) -> i32;
type AddRead = unsafe extern "system" fn(H, HRef, BRef, u32, u64, usize, i32) -> i32;
type Submit = unsafe extern "system" fn(H, u32, u32, *mut u32) -> i32;
type Pop = unsafe extern "system" fn(H, *mut Cqe) -> i32;
type Shut = unsafe extern "system" fn(H) -> i32;
struct Ring { new: NewRing, add: AddRead, submit: Submit, pop: Pop, shut: Shut }
unsafe fn ring() -> Option<Ring> {
    let m = LoadLibraryA(c"kernelbase.dll".as_ptr().cast());
    let get = |n: &std::ffi::CStr| { let p = GetProcAddress(m, n.as_ptr().cast()); (!p.is_null()).then_some(p) };
    Some(Ring { new: std::mem::transmute(get(c"CreateIoRing")?), add: std::mem::transmute(get(c"BuildIoRingReadFile")?), submit: std::mem::transmute(get(c"SubmitIoRing")?), pop: std::mem::transmute(get(c"PopIoRingCompletion")?), shut: std::mem::transmute(get(c"CloseIoRing")?) })
}
fn run(way: Way, dirs: &[Dir], threads: usize, order: usize, ring: Option<&Ring>) -> (f64, f64, f64, f64) {
    let files: Vec<(usize, usize)> = (0..40).flat_map(|d| (0..50).map(move |f| (d, f))).collect();
    let next = AtomicUsize::new(0); let gate = Barrier::new(threads + 1); let mid = Barrier::new(threads + 1);
    let step = match order { 0 => 16, 1 => 50, _ => 2000usize.div_ceil(threads) };
    let used = cpu();
    let (mut a, mut b) = (0.0, 0.0);
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads).map(|_| s.spawn(|| unsafe {
            let ev = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()); let mut fixed = vec![1u8; 1 << 16];
            let size = 32usize << 20; let arena = if way.arena { VirtualAlloc(std::ptr::null_mut(), size, 0x3000, 4) } else { std::ptr::null_mut() };
            let mut at_arena = 0usize; let mut kept: Vec<H> = Vec::with_capacity(2000); let mut rooms: Vec<Room> = Vec::with_capacity(2000); let mut sum = 0;
            let mut io = std::ptr::null_mut(); if way.ring { let r = (ring.unwrap().new)(VERSION.load(Ordering::Relaxed) as i32, Flags { a: 0, b: 0 }, 64, 128, &mut io); assert!(r == 0, "{r:x}"); }
            gate.wait();
            loop {
                let at = next.fetch_add(step, Ordering::Relaxed); if at >= files.len() { break }
                if way.ring {
                    for some in files[at..(at + step).min(files.len())].chunks(32) {
                        let mut hs = [std::ptr::null_mut(); 32];
                        for (n, &(d, f)) in some.iter().enumerate() {
                            let h = nt_open(dirs[d].h as H, &dirs[d].names[f], way.access, way.opt); hs[n] = h;
                            if way.level != 0 { rooms.push(std::mem::zeroed()); let r: *mut Room = rooms.last_mut().unwrap(); sum += hold(h, way.level, r) as usize; }
                            let to = arena.add(at_arena + n * 65536 / 4);
                            let r = (ring.unwrap().add)(io, HRef { kind: 0, h }, BRef { kind: 0, p: to }, 16384, 0, n, 0); assert!(r == 0, "{r:x}");
                        }
                        let mut got = 0; let r = (ring.unwrap().submit)(io, some.len() as u32, u32::MAX, &mut got); assert!(r == 0, "{r:x}");
                        let mut c = Cqe { user: 0, code: 0, info: 0 }; let mut n = 0; while (ring.unwrap().pop)(io, &mut c) == 0 { n += 1; sum += c.info; assert!(c.code == 0, "{:x}", c.code); } assert!(n == some.len());
                        at_arena += some.len() * 16384;
                        for h in &hs[..some.len()] { if way.later { kept.push(*h) } else { NtClose(*h); } }
                    }
                    continue;
                }
                for &(d, f) in &files[at..(at + step).min(files.len())] {
                    let h = nt_open(dirs[d].h as H, &dirs[d].names[f], way.access, way.opt);
                    if way.level != 0 && !way.late_hold { rooms.push(std::mem::zeroed()); let r: *mut Room = rooms.last_mut().unwrap(); sum += hold(h, way.level, r) as usize; }
                    let to = if way.arena { arena.add(at_arena) } else { fixed.as_mut_ptr() };
                    let n = read(h, ev, to, 1 << 16); at_arena += (n + 15) & !15; sum += n;
                    if way.later { kept.push(h) } else { NtClose(h); }
                }
            }
            mid.wait(); mid.wait();
            for h in kept { if way.late_hold { rooms.push(std::mem::zeroed()); let r: *mut Room = rooms.last_mut().unwrap(); sum += hold(h, way.level, r) as usize; } NtClose(h); }
            std::hint::black_box((sum, &mut rooms, &mut fixed));
            if way.ring { (ring.unwrap().shut)(io); }
            if way.arena { VirtualFree(arena, 0, 0x8000); } NtClose(ev);
        })).collect();
        gate.wait(); let start = Instant::now(); mid.wait(); a = start.elapsed().as_secs_f64() * 1e3; let start = Instant::now(); mid.wait();
        for h in hs { h.join().unwrap(); } b = start.elapsed().as_secs_f64() * 1e3;
    });
    (a, b, cpu() - used, 0.0)
}
fn main() { unsafe {
    let mut info = vec![0u8; 1 << 14]; let mut n = info.len() as u32; GetLogicalProcessorInformation(info.as_mut_ptr(), &mut n);
    let cores: Vec<u64> = info[..n as usize].chunks(32).filter(|c| u32::from_le_bytes(c[8..12].try_into().unwrap()) == 0).map(|c| u64::from_le_bytes(c[..8].try_into().unwrap())).collect();
    if std::env::args().len() < 2 { println!("cores by their logical processors: {cores:x?}"); }
    let root = std::env::temp_dir().join("parts-probe");
    let own = std::env::args().nth(1); let is_own = own.is_some(); if !is_own { let _ = std::fs::remove_dir_all(&root); }
    let text = "fn some_function(a: usize) -> usize { a + 1 } // words of a line\n".repeat(130);
    let mut dirs = Vec::new();
    for f in 0..40 {
        let path = root.join(format!("module_{f}")); if !is_own { std::fs::create_dir_all(&path).unwrap(); } let mut names = Vec::new();
        for n in 0..50 { let name = format!("file_{n}.rs"); if !is_own { std::fs::write(path.join(&name), &text).unwrap(); } names.push(name.encode_utf16().collect()); }
        let h = CreateFileW(wide(&path).as_ptr(), 0x0010_0001 | 0x20, 7, std::ptr::null(), 3, 0x0200_0000, std::ptr::null_mut()); assert!(h != BAD);
        dirs.push(Dir { path, h: h as usize, names });
    }
    if !is_own { std::thread::sleep(std::time::Duration::from_secs(4)); }
    let mut ring = ring(); if let Some(r) = &ring { let mut io = std::ptr::null_mut(); let mut fine = false; for v in [300, 3, 2, 1] { if (r.new)(v, Flags { a: 0, b: 0 }, 64, 128, &mut io) == 0 { VERSION.store(v as usize, Ordering::Relaxed); (r.shut)(io); fine = true; break } } if !fine { ring = None; } }
    if !is_own { println!("IoRing: {} {}", ring.is_some(), VERSION.load(Ordering::Relaxed)); }
    let w = Way { name: "", opt: 0x40, level: 0, arena: false, later: false, late_hold: false, ring: false, access: READ };
    let mut ways = vec![
        Way { name: "open read close (synchronous handle)", opt: 0x60, ..w },
        Way { name: "open read close", ..w },
        Way { name: "same, only the right to read", access: 0x0010_0001, ..w },
        Way { name: "same, sequential", opt: 0x44, ..w },
        Way { name: "open hold(RW) read close", level: 5, ..w },
        Way { name: "open hold(RWH) read close", level: 7, ..w },
        Way { name: "open read>arena close", arena: true, ..w },
        Way { name: "open hold read>arena | close", level: 7, arena: true, later: true, ..w },
        Way { name: "open read>arena | hold close", level: 7, arena: true, later: true, late_hold: true, ..w },
        Way { name: "open read>arena | close", arena: true, later: true, ..w },
    ];
    if ring.is_some() {
        ways.push(Way { name: "ring: open read*>arena close", arena: true, ring: true, ..w });
        ways.push(Way { name: "ring: open read*>arena | close", arena: true, ring: true, later: true, ..w });
        ways.push(Way { name: "ring: open hold read*>arena | close", level: 7, arena: true, ring: true, later: true, ..w });
    }
    if let Some(own) = own {
        let mut n = own.parse::<usize>().unwrap(); let threads = std::env::args().nth(2).unwrap().parse().unwrap(); let pause: u64 = std::env::args().nth(3).unwrap().parse().unwrap();
        for _ in 0..4 { let r = run(ways[n], &dirs, threads, 0, ring.as_ref()); print!("{:.2}+{:.2} ", r.0, r.1); if pause > 0 { std::thread::sleep(std::time::Duration::from_millis(pause)); } n += 0; }
        println!(); return;
    }
    let exe = std::env::current_exe().unwrap();
    println!("each time a process of its own, which does it four times: best and median ms of each time, reading + the later part");
    for (n, way) in ways.iter().enumerate().filter(|(n, _)| [1, 5, 7, 8, 11, 12].contains(n)) { for threads in [2, 4] { for pause in [0, 60] {
        let mut all: Vec<Vec<(f64, f64)>> = vec![Vec::new(); 4];
        for _ in 0..12 { let o = std::process::Command::new(&exe).args([n.to_string(), threads.to_string(), pause.to_string()]).output().unwrap(); let o = String::from_utf8_lossy(&o.stdout).into_owned();
            for (k, w) in o.split_whitespace().enumerate() { let (a, b) = w.split_once('+').unwrap(); all[k].push((a.parse().unwrap(), b.parse().unwrap())); } std::thread::sleep(std::time::Duration::from_millis(20)); }
        print!("{:<42}{threads} threads, pause {pause:>2}: ", way.name);
        for mut k in all { k.sort_by(|a, b| a.0.total_cmp(&b.0)); print!("{:>6.1}{:>6.1}+{:<5.1}", k[0].0, k[k.len() / 2].0, k[k.len() / 2].1); } println!();
    } } }
    for (order, what) in ["by sixteen", "by folder", "in equal parts"].iter().enumerate() {
        println!("\n{what}: ms for 2,000 files, best and median of 5; after | the best of the later part; cpu ms at the median");
        println!("{:<42}{:>24}{:>24}{:>24}{:>24}{:>24}", "threads", 1, 2, 3, 4, 6);
        for way in &ways {
            let mut row = format!("{:<42}", way.name);
            for threads in [1, 2, 3, 4, 6] {
                if order > 0 && threads < 4 { row += &" ".repeat(24); continue }
                let mut all: Vec<_> = (0..5).map(|_| run(*way, &dirs, threads, order, ring.as_ref())).collect();
                all.sort_by(|a, b| a.0.total_cmp(&b.0)); let late = all.iter().map(|x| x.1).fold(f64::MAX, f64::min);
                row += &format!("{:>6.1}{:>5.1} |{:>4.1}{:>7.0}", all[0].0, all[2].0, late, all[2].2);
            }
            println!("{row}");
        }
    }
    println!("\nlisting 40 folders of 50 names, one thread: µs per folder, best of 9");
    for (class, what) in [(60, "IdExtdDir"), (37, "IdBothDir"), (38, "IdFullDir"), (12, "Names")] { for room in [4usize, 8, 16, 32, 64] { for fresh in [false, true] {
        let mut best = f64::MAX; let mut buf = vec![0u64; room << 7]; let mut calls = 0;
        for _ in 0..9 { calls = 0; let start = Instant::now(); for d in &dirs {
            if fresh { buf = vec![0u64; room << 7]; }
            let w: Vec<u16> = d.path.file_name().unwrap().encode_wide().collect(); let _ = &w;
            let h = CreateFileW(wide(&d.path).as_ptr(), 0x0010_0001, 7, std::ptr::null(), 3, 0x0200_0000, std::ptr::null_mut());
            loop { let mut io = Iosb { status: 0, info: 0 }; calls += 1; if NtQueryDirectoryFile(h, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), &mut io, buf.as_mut_ptr().cast(), (room << 10) as u32, class, 0, std::ptr::null(), 0) != 0 { break } }
            NtClose(h); } best = best.min(start.elapsed().as_secs_f64() * 1e6 / 40.0); }
        print!("{what} {room}K {}: {best:.1} ({} calls)   ", if fresh { "fresh" } else { "kept" }, calls / 40);
    } } println!(); }
    let mut best = f64::MAX; for _ in 0..9 { let start = Instant::now(); for d in &dirs { let h = CreateFileW(wide(&d.path).as_ptr(), 0x0010_0001, 7, std::ptr::null(), 3, 0x0200_0000, std::ptr::null_mut()); NtClose(h); } best = best.min(start.elapsed().as_secs_f64() * 1e6 / 40.0); } println!("open+close of a folder {best:.1}");
    let _ = GetFileInformationByHandleEx;
} }
