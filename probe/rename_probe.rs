use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::collections::BTreeMap;
fn fresh(root: &Path) { let _ = fs::remove_dir_all(root); fs::create_dir_all(root.join("d")).unwrap(); fs::write(root.join("d").join("f"), "1\n").unwrap(); }
fn code(r: std::io::Result<()>) -> String { match r { Ok(()) => "ok".into(), Err(e) => format!("{:?} {:?}", e.raw_os_error(), e.kind()) } }
fn main() {
    let root = std::env::temp_dir().join("rename-probe");
    for slash in ["", "/", "\\"] {
        for hold in ["none", "child-all", "child-none", "child-read", "dir-all", "dir-none", "sub-all", "cwd"] {
            fresh(&root);
            fs::create_dir(root.join("d").join("s")).unwrap();
            let mut o = OpenOptions::new(); o.read(true);
            let held: Option<File> = match hold {
                "child-all" => Some(o.share_mode(7).open(root.join("d").join("f")).unwrap()),
                "child-none" => Some(o.share_mode(0).open(root.join("d").join("f")).unwrap()),
                "child-read" => Some(o.share_mode(1).open(root.join("d").join("f")).unwrap()),
                "dir-all" => Some(o.share_mode(7).custom_flags(0x0200_0000).open(root.join("d")).unwrap()),
                "dir-none" => Some(o.share_mode(0).custom_flags(0x0200_0000).open(root.join("d")).unwrap()),
                "sub-all" => Some(o.share_mode(7).custom_flags(0x0200_0000).open(root.join("d").join("s")).unwrap()),
                _ => None,
            };
            let to = format!("{}{slash}", root.join("new").display());
            println!("{hold:12} {slash:2} {}", code(fs::rename(root.join("d"), &to)));
            drop(held);
        }
        fresh(&root);
        println!("itself       {slash:2} {}", code(fs::rename(root.join("d"), format!("{}{slash}", root.join("d").join("new").display()))));
        fresh(&root);
        println!("itself-below {slash:2} {}", code(fs::rename(root.join("d"), format!("{}{slash}", root.join("d").join("x").join("new").display()))));
    }
    for slash in ["", "/"] {
        let mut seen: BTreeMap<String, u32> = BTreeMap::new();
        let from = std::time::Instant::now();
        let mut n = 0;
        while from.elapsed().as_secs() < 60 {
            let here = root.join(format!("r{n}"));
            fs::create_dir_all(here.join("d")).unwrap();
            fs::write(here.join("f"), "1\n").unwrap();
            fs::rename(here.join("f"), here.join("d").join("f")).unwrap();
            let to = format!("{}{slash}", here.join("new").display());
            let mut first = code(fs::rename(here.join("d"), &to));
            if first != "ok" { let mut again = 0; while fs::rename(here.join("d"), &to).is_err() && again < 1000 { again += 1; std::thread::sleep(std::time::Duration::from_millis(1)); } first = format!("{first} then after {}", if again < 1000 { "a while ok" } else { "1000 tries not" }); }
            *seen.entry(first).or_default() += 1;
            n += 1;
        }
        println!("loop {slash:2} {seen:?}");
    }
    let _ = fs::remove_dir_all(&root);
}
