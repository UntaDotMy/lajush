// What it costs to read 2,000 small files on Windows, by several ways and with several threads.
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
type H = *mut c_void;
#[repr(C)] struct Ovl { a: usize, b: usize, c: u64, e: H }
#[repr(C)] struct Ustr { len: u16, max: u16, buf: *const u16 }
#[repr(C)] struct Oa { len: u32, root: H, name: *const Ustr, attr: u32, sd: *const c_void, qos: *const c_void }
#[repr(C)] struct Iosb { status: usize, info: usize }
#[repr(C)] struct OpIn { v: u16, l: u16, level: u32, flags: u32 }
#[link(name = "kernel32")] extern "system" {
    fn CreateFileW(n: *const u16, a: u32, s: u32, sa: *const c_void, d: u32, f: u32, t: H) -> H;
    fn CloseHandle(h: H) -> i32;
    fn ReadFile(h: H, b: *mut u8, n: u32, got: *mut u32, o: *mut Ovl) -> i32;
    fn GetFileInformationByHandle(h: H, i: *mut u8) -> i32;
    fn GetFileInformationByHandleEx(h: H, c: i32, i: *mut u8, n: u32) -> i32;
    fn CreateEventW(a: *const c_void, m: i32, i: i32, n: *const u16) -> H;
    fn DeviceIoControl(h: H, c: u32, i: *const c_void, il: u32, o: *mut c_void, ol: u32, r: *mut u32, ov: *mut Ovl) -> i32;
    fn GetOverlappedResult(h: H, o: *mut Ovl, n: *mut u32, w: i32) -> i32;
    fn CancelIoEx(h: H, o: *mut Ovl) -> i32;
}
#[link(name = "ntdll")] extern "system" {
    fn NtCreateFile(h: *mut H, a: u32, oa: *const Oa, io: *mut Iosb, sz: *const i64, attr: u32, share: u32, disp: u32, opt: u32, ea: *const c_void, eal: u32) -> i32;
    fn NtReadFile(h: H, e: H, a: *const c_void, c: *const c_void, io: *mut Iosb, b: *mut u8, n: u32, off: *const i64, k: *const u32) -> i32;
    fn NtFsControlFile(h: H, e: H, a: *const c_void, c: *const c_void, io: *mut Iosb, code: u32, i: *const c_void, il: u32, o: *mut c_void, ol: u32) -> i32;
    fn NtCancelIoFileEx(h: H, io: *mut Iosb, out: *mut Iosb) -> i32;
    fn NtWaitForSingleObject(h: H, alert: u8, t: *const i64) -> i32;
    fn NtClose(h: H) -> i32;
}
const OPLOCK: u32 = 0x0009_0240;
const BAD: H = usize::MAX as H;
fn wide(p: &Path) -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() }
struct Dir { path: PathBuf, h: usize, names: Vec<String> }
struct Here { buf: Vec<u8>, ev: H, ev2: H }
unsafe fn open(p: &Path, flags: u32) -> H { let h = CreateFileW(wide(p).as_ptr(), 0x8000_0000, 7, std::ptr::null(), 3, flags, std::ptr::null_mut()); assert!(h != BAD); h }
unsafe fn nt_open(d: &Dir, n: &str, opt: u32) -> H {
    let w: Vec<u16> = n.encode_utf16().collect(); let len = (w.len() * 2) as u16;
    let u = Ustr { len, max: len, buf: w.as_ptr() };
    let oa = Oa { len: std::mem::size_of::<Oa>() as u32, root: d.h as H, name: &u, attr: 0x40, sd: std::ptr::null(), qos: std::ptr::null() };
    let (mut h, mut io) = (std::ptr::null_mut(), Iosb { status: 0, info: 0 });
    let s = NtCreateFile(&mut h, 0x0010_0000 | 0x8000_0000, &oa, &mut io, std::ptr::null(), 0, 7, 1, opt, std::ptr::null(), 0); assert!(s == 0, "{s:x}"); h
}
unsafe fn one(way: usize, d: &Dir, n: &str, me: &mut Here) -> usize {
    let p = || d.path.join(n);
    match way {
        0 => { CloseHandle(open(&p(), 0x0200_0000)); 1 }
        1 => { CloseHandle(open(&p(), 0)); 1 }
        2 => { let h = open(&p(), 0); let mut got = 0; ReadFile(h, me.buf.as_mut_ptr(), me.buf.len() as u32, &mut got, std::ptr::null_mut()); CloseHandle(h); got as usize }
        3 => std::fs::read(p()).unwrap().len(),
        4 => {
            let h = open(&p(), 0x0200_0000 | 0x4000_0000); let mut info = [0u8; 64]; GetFileInformationByHandle(h, info.as_mut_ptr());
            GetFileInformationByHandleEx(h, 18, info.as_mut_ptr(), 24);
            let e1 = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()); let mut o1 = Ovl { a: 0, b: 0, c: 0, e: e1 };
            let i = OpIn { v: 1, l: 12, level: 1 | 4, flags: 1 }; let mut out = [0u8; 64];
            DeviceIoControl(h, OPLOCK, (&raw const i).cast(), 12, out.as_mut_ptr().cast(), 24, std::ptr::null_mut(), &mut o1);
            let e2 = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()); let mut o2 = Ovl { a: 0, b: 0, c: 0, e: e2 };
            ReadFile(h, me.buf.as_mut_ptr(), me.buf.len() as u32, std::ptr::null_mut(), &mut o2); let mut got = 0; GetOverlappedResult(h, &mut o2, &mut got, 1);
            CancelIoEx(h, &mut o1); let mut x = 0; GetOverlappedResult(h, &mut o1, &mut x, 1); CloseHandle(e1); CloseHandle(e2); CloseHandle(h); got as usize
        }
        5 => { let h = nt_open(d, n, 0x20 | 0x40); let mut io = Iosb { status: 0, info: 0 }; NtReadFile(h, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), &mut io, me.buf.as_mut_ptr(), me.buf.len() as u32, std::ptr::null(), std::ptr::null()); NtClose(h); io.info }
        6 => {
            let h = nt_open(d, n, 0x40); let (mut a, mut b) = (Iosb { status: 0, info: 0 }, Iosb { status: 0, info: 0 });
            let i = OpIn { v: 1, l: 12, level: 1 | 4, flags: 1 }; let mut out = [0u8; 64];
            let s = NtFsControlFile(h, me.ev, std::ptr::null(), std::ptr::null(), &mut a, OPLOCK, (&raw const i).cast(), 12, out.as_mut_ptr().cast(), 24); assert!(s == 0x103, "{s:x}");
            let zero = 0i64; if NtReadFile(h, me.ev2, std::ptr::null(), std::ptr::null(), &mut b, me.buf.as_mut_ptr(), me.buf.len() as u32, &zero, std::ptr::null()) == 0x103 { NtWaitForSingleObject(me.ev2, 0, std::ptr::null()); }
            let mut c = Iosb { status: 0, info: 0 }; NtCancelIoFileEx(h, &mut a, &mut c); NtWaitForSingleObject(me.ev, 0, std::ptr::null()); NtClose(h); b.info
        }
        7 => {
            let h = nt_open(d, n, 0x40); let (mut a, mut b) = (Iosb { status: 0, info: 0 }, Iosb { status: 0, info: 0 });
            let i = OpIn { v: 1, l: 12, level: 1 | 4, flags: 1 }; let mut out = [0u8; 64];
            NtFsControlFile(h, me.ev, std::ptr::null(), std::ptr::null(), &mut a, OPLOCK, (&raw const i).cast(), 12, out.as_mut_ptr().cast(), 24);
            let zero = 0i64; if NtReadFile(h, me.ev2, std::ptr::null(), std::ptr::null(), &mut b, me.buf.as_mut_ptr(), me.buf.len() as u32, &zero, std::ptr::null()) == 0x103 { NtWaitForSingleObject(me.ev2, 0, std::ptr::null()); }
            NtClose(h); NtWaitForSingleObject(me.ev, 0, std::ptr::null()); b.info
        }
        _ => { NtClose(nt_open(d, n, 0x20 | 0x40)); 1 }
    }
}
fn main() {
    let root = std::env::temp_dir().join("parts-probe"); let _ = std::fs::remove_dir_all(&root);
    let text = "fn some_function(a: usize) -> usize { a + 1 } // words of a line\n".repeat(60);
    let mut dirs = Vec::new();
    for f in 0..40 {
        let path = root.join(format!("module_{f}")); std::fs::create_dir_all(&path).unwrap(); let mut names = Vec::new();
        for n in 0..50 { let name = format!("file_{n}.rs"); std::fs::write(path.join(&name), &text).unwrap(); names.push(name); }
        let h = unsafe { CreateFileW(wide(&path).as_ptr(), 0x0010_0001 | 0x20, 7, std::ptr::null(), 3, 0x0200_0000, std::ptr::null_mut()) }; assert!(h != BAD);
        dirs.push(Dir { path, h: h as usize, names });
    }
    std::thread::sleep(std::time::Duration::from_secs(3));
    let ways = ["open(backup)+close", "open+close", "open+read+close", "std::fs::read", "as the index does", "Nt open+read+close", "Nt open+oplock+read+cancel+close", "Nt open+oplock+read+close", "Nt open+close"];
    let files: Vec<(usize, usize)> = (0..40).flat_map(|d| (0..50).map(move |f| (d, f))).collect();
    println!("{:<36}{:>10}{:>10}{:>10}{:>10}{:>10}   (ms for 2,000 files, best and median of 9)", "threads", 1, 2, 3, 4, 8);
    for (way, name) in ways.iter().enumerate() {
        let mut row = format!("{name:<36}");
        for threads in [1, 2, 3, 4, 8] {
            let mut times = Vec::new();
            for _ in 0..9 {
                let next = AtomicUsize::new(0); let start = Instant::now();
                std::thread::scope(|s| for _ in 0..threads { s.spawn(|| unsafe {
                    let ev = || CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
                    let mut me = Here { buf: vec![0; 1 << 16], ev: ev(), ev2: ev() }; let mut sum = 0;
                    loop { let at = next.fetch_add(8, Ordering::Relaxed); if at >= files.len() { break } for &(d, f) in &files[at..(at + 8).min(files.len())] { sum += one(way, &dirs[d], &dirs[d].names[f], &mut me); } }
                    std::hint::black_box(sum); CloseHandle(me.ev); CloseHandle(me.ev2);
                }); });
                times.push(start.elapsed().as_secs_f64() * 1e3);
            }
            times.sort_by(f64::total_cmp); row += &format!("{:>6.1}{:>5.1}", times[0], times[4]);
        }
        println!("{row}");
    }
}
