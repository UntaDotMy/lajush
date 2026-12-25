//! How long it takes to give memory back to Windows and to get it again, by several ways.
use std::ffi::c_void;
use std::time::Instant;
type P = *mut c_void;
#[repr(C)]
struct Range { at: P, size: usize }
#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualAlloc(at: P, size: usize, kind: u32, protect: u32) -> P;
    fn VirtualLock(at: P, size: usize) -> i32;
    fn VirtualUnlock(at: P, size: usize) -> i32;
    fn GetCurrentProcess() -> P;
    fn SetProcessWorkingSetSizeEx(p: P, min: usize, max: usize, flags: u32) -> i32;
    fn CreateFileMappingW(f: P, a: P, protect: u32, high: u32, low: u32, name: *const u16) -> P;
    fn MapViewOfFile(m: P, access: u32, high: u32, low: u32, size: usize) -> P;
    fn UnmapViewOfFile(at: P) -> i32;
    fn GetLastError() -> u32;
    fn K32GetProcessMemoryInfo(p: P, c: *mut [usize; 10], size: u32) -> i32;
    fn PrefetchVirtualMemory(p: P, n: usize, r: *const Range, flags: u32) -> i32;
}
#[link(name = "api-ms-win-core-memory-l1-1-2", kind = "raw-dylib")]
unsafe extern "system" {
    fn OfferVirtualMemory(at: P, size: usize, priority: u32) -> u32;
    fn ReclaimVirtualMemory(at: P, size: usize) -> u32;
    fn DiscardVirtualMemory(at: P, size: usize) -> u32;
}
const ALL: usize = 16 << 20;
#[derive(Clone, Copy)]
struct At(usize);
fn ws() -> f64 {
    let mut c = [0usize; 10];
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, 80) };
    c[2] as f64 / 1048576.0
}
fn touch(at: At, size: usize) -> u64 {
    let mut sum = 0u64;
    let mut o = 0;
    while o < size { sum += unsafe { std::ptr::read_volatile((at.0 + o) as *const u8) } as u64; o += 4096; }
    sum
}
fn each(at: At, size: usize, part: usize, f: impl Fn(At, usize)) {
    let mut o = 0;
    while o < size { f(At(at.0 + o), part.min(size - o)); o += part; }
}
/// Runs `f` for the whole by `n` threads, that are there already.
fn by(n: usize, at: At, f: impl Fn(At, usize) + Sync) -> f64 {
    let gate = std::sync::Barrier::new(n + 1);
    let share = ALL / n;
    std::thread::scope(|s| {
        for t in 0..n { let (gate, f) = (&gate, &f); s.spawn(move || { gate.wait(); f(At(at.0 + t * share), share); gate.wait(); }); }
        gate.wait();
        let t0 = Instant::now();
        gate.wait();
        t0.elapsed().as_secs_f64() * 1000.0
    })
}
fn median(mut v: Vec<f64>) -> f64 { v.sort_by(f64::total_cmp); v[v.len() / 2] }
fn trial(name: &str, at: At, out: impl Fn(At, usize) + Sync, back: impl Fn(At, usize) + Sync) {
    for n in [1, 2, 4] {
        let (mut a, mut b, mut w) = (vec![], vec![], (0.0, 0.0));
        for _ in 0..15 {
            touch(at, ALL);
            let before = ws();
            a.push(by(n, at, &out));
            w = (before, ws());
            b.push(by(n, at, &back));
        }
        println!("{name:44} {n} threads: out {:.2} ms, back {:.2} ms, working set {:.1} -> {:.1} -> {:.1}", median(a), median(b), w.0, w.1, ws());
    }
}
fn main() {
    unsafe {
        let p = GetCurrentProcess();
        let at = At(VirtualAlloc(std::ptr::null_mut(), ALL, 0x3000, 4) as usize);
        let fill = |at: At| for i in 0..ALL { std::ptr::write((at.0 + i) as *mut u8, (i % 251) as u8) };
        fill(at);
        let offer = |part| move |a: At, s: usize| each(a, s, part, |a, s| assert_eq!(OfferVirtualMemory(a.0 as P, s, 3), 0));
        let reclaim = |a: At, s: usize| assert_eq!(ReclaimVirtualMemory(a.0 as P, s), 0);
        trial("nothing", at, |_, _| (), |a, s| { touch(a, s); });
        for part in [64 << 10, 256 << 10, 1 << 20] {
            trial(&format!("offer, reclaim {}K, touch", part >> 10), at, offer(part), |a, s| each(a, s, part, |a, s| { reclaim(a, s); touch(a, s); }));
            trial(&format!("offer, reclaim {}K alone", part >> 10), at, offer(part), |a, s| each(a, s, part, |a, s| reclaim(a, s)));
        }
        trial("VirtualUnlock, touch", at, |a, s| { VirtualUnlock(a.0 as P, s); }, |a, s| { touch(a, s); });
        trial("offer, reclaim 64K, prefetch, touch", at, offer(64 << 10), |a, s| each(a, s, 64 << 10, |a, s| {
            reclaim(a, s);
            let r = Range { at: a.0 as P, size: s };
            PrefetchVirtualMemory(GetCurrentProcess(), 1, &r, 0);
            touch(a, s);
        }));
        println!("raise the smallest working set: {} {}", SetProcessWorkingSetSizeEx(p, 8 << 20, 64 << 20, 2 | 8), GetLastError());
        for part in [64 << 10, 256 << 10, 1 << 20] {
            trial(&format!("offer, reclaim {}K, lock, unlock, touch", part >> 10), at, offer(part), |a, s| each(a, s, part, |a, s| {
                reclaim(a, s);
                if VirtualLock(a.0 as P, s) == 0 { println!("no lock {}", GetLastError()); }
                VirtualUnlock(a.0 as P, s);
                touch(a, s);
            }));
            trial(&format!("offer, reclaim {}K, lock alone", part >> 10), at, |a, s| { VirtualUnlock(a.0 as P, s); VirtualUnlock(a.0 as P, s); offer(part)(a, s) }, |a, s| each(a, s, part, |a, s| {
                reclaim(a, s);
                VirtualLock(a.0 as P, s);
            }));
        }
        let m = CreateFileMappingW(-1isize as P, std::ptr::null_mut(), 4, 0, ALL as u32, std::ptr::null());
        let view = At(MapViewOfFile(m, 6, 0, 0, ALL) as usize);
        fill(view);
        trial("section: VirtualUnlock, touch", view, |a, s| { VirtualUnlock(a.0 as P, s); }, |a, s| { touch(a, s); });
        trial("section: VirtualUnlock, lock 64K, touch", view, |a, s| { VirtualUnlock(a.0 as P, s); }, |a, s| each(a, s, 64 << 10, |a, s| { VirtualLock(a.0 as P, s); VirtualUnlock(a.0 as P, s); touch(a, s); }));
        for n in [1usize, 2, 4] {
            let (mut a, mut b) = (vec![], vec![]);
            let mut low = 0.0;
            UnmapViewOfFile(view.0 as P);
            for _ in 0..15 {
                let v = At(MapViewOfFile(m, 4, 0, 0, ALL) as usize);
                b.push(by(n, v, |a, s| { touch(a, s); }));
                let t0 = Instant::now();
                UnmapViewOfFile(v.0 as P);
                a.push(t0.elapsed().as_secs_f64() * 1000.0);
                low = ws();
            }
            println!("section: unmap, map, touch                   {n} threads: out {:.2} ms, back {:.2} ms, working set {low:.1}", median(a), median(b));
        }
        let _ = DiscardVirtualMemory;
    }
}
