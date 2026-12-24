use std::{collections::BTreeMap, env, fs, io, os::windows::ffi::OsStrExt, os::windows::fs::OpenOptionsExt, os::windows::io::AsRawHandle, path::Path, process::Command, sync::atomic::{AtomicBool, Ordering}, thread, time::{Duration, Instant}};
#[link(name = "kernel32")]
unsafe extern "system" {
    fn MoveFileExW(a: *const u16, b: *const u16, flags: u32) -> i32;
    fn SetFileInformationByHandle(h: *mut core::ffi::c_void, class: i32, p: *const core::ffi::c_void, n: u32) -> i32;
}
fn wide(p: &str) -> Vec<u16> { Path::new(p).as_os_str().encode_wide().chain([0]).collect() }
fn mv(a: &str, b: &str, flags: u32) -> io::Result<()> { if unsafe { MoveFileExW(wide(a).as_ptr(), wide(b).as_ptr(), flags) } == 0 { Err(io::Error::last_os_error()) } else { Ok(()) } }
fn by_handle(a: &str, b: &str, class: i32) -> io::Result<()> {
    let f = fs::OpenOptions::new().access_mode(0x10000 | 0x100000).share_mode(7).custom_flags(0x0220_0000).open(a)?;
    let name = wide(b); let n = name.len() - 1;
    let mut info = vec![0u64; 4 + n / 4 + 1];
    let p = info.as_mut_ptr().cast::<u8>();
    unsafe {
        p.cast::<u32>().write(if class == 22 { 3 } else { 1 });
        p.add(16).cast::<u32>().write((n * 2) as u32);
        std::ptr::copy_nonoverlapping(name.as_ptr().cast::<u8>(), p.add(20), n * 2);
        if SetFileInformationByHandle(f.as_raw_handle().cast(), class, p.cast(), (20 + n * 2 + 2) as u32) == 0 { return Err(io::Error::last_os_error()); }
    }
    Ok(())
}
fn main() {
    let start = Instant::now();
    let end = Duration::from_secs(env::args().nth(1).unwrap().parse().unwrap());
    let told = AtomicBool::new(false);
    let base = env::temp_dir().join(format!("window-{}", std::process::id())).to_str().unwrap().to_owned();
    let base = &base; let told = &told;
    fs::create_dir_all(base).unwrap();
    let seen: Vec<BTreeMap<(u64, String), u64>> = thread::scope(|s| {
        let all: Vec<_> = (0..4).map(|t| s.spawn(move || {
            let mut seen = BTreeMap::new();
            let mut n = 0u64;
            while start.elapsed() < end {
                n += 1;
                let mut last: Vec<(String, io::Result<()>)> = Vec::new();
                for kind in ["empty", "full", "file"] {
                    for (name, tail) in [("none", ""), ("slash", "/"), ("back", "\\")] {
                        if kind == "file" && !tail.is_empty() { continue; }
                        for way in ["std", "move0", "handle3", "handle22", "verbatim", "forward"] {
                            let a = format!("{base}\\{t}a{n}{kind}{name}{way}"); let b = format!("{base}\\{t}b{n}{kind}{name}{way}");
                            if kind == "file" { fs::write(&a, "x").unwrap() } else { fs::create_dir(&a).unwrap() }
                            if kind == "full" { fs::write(format!("{a}\\f"), "x").unwrap() }
                            let to = format!("{b}{tail}");
                            let got = match way {
                                "std" => fs::rename(&a, &to), "move0" => mv(&a, &to, 0), "handle3" => by_handle(&a, &to.replace('/', "\\"), 3), "handle22" => by_handle(&a, &to.replace('/', "\\"), 22),
                                "verbatim" => mv(&format!("\\\\?\\{a}"), &format!("\\\\?\\{}", to.replace('/', "\\")), 1),
                                _ => mv(&a.replace('\\', "/"), &to.replace('\\', "/"), 1),
                            };
                            let gone = if got.is_ok() { &b } else { &a };
                            if kind == "file" { let _ = fs::remove_file(gone); } else { let _ = fs::remove_dir_all(gone); }
                            last.push((format!("{kind} {name} {way}"), got));
                        }
                    }
                }
                let is_odd = last.iter().any(|(_, r)| r.is_err());
                let at = start.elapsed().as_secs();
                for (what, r) in last { if let Err(e) = r { *seen.entry((at, format!("{what} {:?}", e.raw_os_error()))).or_default() += 1; } }
                *seen.entry((u64::MAX, "rounds".into())).or_default() += 1;
                if is_odd && !told.swap(true, Ordering::Relaxed) {
                    for args in [&["/c", "fltmc"][..], &["/c", "tasklist"], &["/c", "wevtutil qe System /c:12 /rd:true /f:text"], &["/c", "wevtutil qe Application /c:8 /rd:true /f:text"]] {
                        let got = Command::new("cmd").args(args).output().unwrap(); println!("AT {at} {args:?}\n{}", String::from_utf8_lossy(&got.stdout));
                    }
                }
            }
            seen
        })).collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let mut sum: BTreeMap<(u64, String), u64> = BTreeMap::new();
    for m in seen { for (k, v) in m { *sum.entry(k).or_default() += v; } }
    for ((at, k), v) in sum { println!("WINDOW {at} {k}: {v}"); }
    let _ = fs::remove_dir_all(base);
}
