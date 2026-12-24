use std::{collections::BTreeMap, env, fs, path::Path, process::Command, thread, time::{Duration, Instant}};
fn child(dir: &str) {
    let d = Path::new(dir);
    let _ = fs::create_dir_all(d);
    let mut out = String::new();
    for round in 0..3 {
        for (name, end) in [("none", ""), ("slash", "/"), ("back", "\\")] {
            let a = format!("{dir}\\a{round}{name}");
            let b = format!("{dir}\\b{round}{name}{end}");
            let c = format!("{dir}\\c{round}{name}{end}");
            let mut note = |what: &str, r: std::io::Result<()>| out += &format!("{what} {name} {}\n", r.err().map_or("ok".into(), |e| format!("{:?}", e.raw_os_error())));
            fs::create_dir(&a).unwrap();
            note("rename-folder", fs::rename(&a, &b));
            note("create-folder", fs::create_dir(&c));
            note("remove-folder", fs::remove_dir(&c));
            let f = format!("{a}f");
            fs::write(&f, "x").unwrap();
            if end.is_empty() { note("rename-file", fs::rename(&f, format!("{f}2"))); }
            let e = format!("{dir}\\e{round}{name}");
            fs::create_dir(&e).unwrap();
            note("rename-from", fs::rename(format!("{e}{end}"), format!("{e}2")));
        }
    }
    print!("{out}");
    let _ = fs::remove_dir_all(d);
}
fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() > 2 { return child(&args[2]); }
    let end = Instant::now() + Duration::from_secs(args[1].parse().unwrap());
    let exe = env::current_exe().unwrap();
    let all: Vec<_> = (0..8).map(|t| { let exe = exe.clone(); thread::spawn(move || {
        let mut seen: BTreeMap<String, u64> = BTreeMap::new();
        let mut n = 0;
        while Instant::now() < end {
            n += 1;
            let dir = env::temp_dir().join(format!("slash-{}-{t}-{n}", std::process::id()));
            let got = Command::new(&exe).arg("child").arg(&dir).output().unwrap();
            for line in String::from_utf8_lossy(&got.stdout).lines() { *seen.entry(line.to_owned()).or_default() += 1; }
            *seen.entry("processes".into()).or_default() += 1;
        }
        seen
    })}).collect();
    let mut sum: BTreeMap<String, u64> = BTreeMap::new();
    for t in all { for (k, v) in t.join().unwrap() { *sum.entry(k).or_default() += v; } }
    for (k, v) in sum { println!("SLASH {k}: {v}"); }
}
