//! Stop watches for the probe.
use std::io::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;
pub(crate) static SUMS: [(AtomicU64, AtomicU64); 12] = [const { (AtomicU64::new(0), AtomicU64::new(0)) }; 12];
static MARKS: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());
pub(crate) fn time<T>(n: usize, f: impl FnOnce() -> T) -> T {
    let t = Instant::now();
    let r = f();
    SUMS[n].0.fetch_add(t.elapsed().as_nanos() as u64, Relaxed);
    SUMS[n].1.fetch_add(1, Relaxed);
    r
}
pub(crate) fn mark(what: &str) {
    MARKS.lock().unwrap().push((what.to_owned(), Instant::now()));
}
pub(crate) fn show() {
    let marks = std::mem::take(&mut *MARKS.lock().unwrap());
    let Some(path) = std::env::var_os("LAPS") else { return };
    let Some(first) = marks.first() else { return };
    let mut out = String::new();
    for (what, at) in &marks {
        out.push_str(&format!("{what} {:.2}; ", (*at - first.1).as_secs_f64() * 1000.0));
    }
    const NAMES: [&str; 12] = ["list", "open", "hold", "read", "copy", "close", "search", "wait", "keep", "closed at once", "kept", ""];
    for (n, (sum, count)) in SUMS.iter().enumerate() {
        let (sum, count) = (sum.swap(0, Relaxed), count.swap(0, Relaxed));
        if count > 0 {
            out.push_str(&format!("[{} {:.2} x{count}] ", NAMES[n], sum as f64 / 1e6));
        }
    }
    out.push('\n');
    let _ = std::fs::OpenOptions::new().append(true).create(true).open(path).and_then(|mut f| f.write_all(out.as_bytes()));
}
