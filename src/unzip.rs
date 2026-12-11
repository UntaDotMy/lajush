//! `unzip`: lists, tests and extracts zip archives, as Info-ZIP's `unzip`
//! 6.0 does for the stored and deflated members nearly every zip holds.
//! Options: `-l` (list), `-t` (test), `-p` (members to stdout), `-d DIR`,
//! `-o` (overwrite), `-n` (never overwrite), `-j` (no folders), `-q`,
//! `-x MEMBER…` (leave out). Members may be named with wildcards. With no
//! one to ask, a file that is there already is kept and the rest of them
//! too, as Info-ZIP does when its question reads the end of input.
//! Exit status: 0, 1 (some file not replaced), 9 (no archive), 11 (a member
//! not found), 2 or 3 (a damaged archive).

use std::io::{Read, Write};

use crate::fnmatch::fnmatch;
use crate::tool::{Io, tool};

tool!(Unzip, "unzip", "list and extract zip archives", run);

/// One member, as the central directory describes it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Entry {
    pub(crate) name: String,
    pub(crate) method: u16,
    pub(crate) crc: u32,
    pub(crate) packed: u64,
    pub(crate) size: u64,
    pub(crate) local_offset: u64,
    pub(crate) date: u16,
    pub(crate) time: u16,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The members, from the central directory found by the end record.
pub(crate) fn entries(zip: &[u8]) -> Option<Vec<Entry>> {
    let floor = zip.len().saturating_sub(22 + 65535);
    let end = (floor..=zip.len().checked_sub(22)?).rev().find(|&at| zip[at..].starts_with(b"PK\x05\x06"))?;
    let count = usize::from(u16_at(zip, end + 10)?);
    let mut at = u32_at(zip, end + 16)? as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if !zip.get(at..)?.starts_with(b"PK\x01\x02") {
            return None;
        }
        let name_len = usize::from(u16_at(zip, at + 28)?);
        let extra_len = usize::from(u16_at(zip, at + 30)?);
        let comment_len = usize::from(u16_at(zip, at + 32)?);
        let raw = zip.get(at + 46..at + 46 + name_len)?;
        let utf8 = u16_at(zip, at + 8)? & 0x800 != 0;
        let name = if utf8 { String::from_utf8_lossy(raw).into_owned() } else { raw.iter().map(|&b| b as char).collect() };
        out.push(Entry {
            name: name.replace('\\', "/"),
            method: u16_at(zip, at + 10)?,
            time: u16_at(zip, at + 12)?,
            date: u16_at(zip, at + 14)?,
            crc: u32_at(zip, at + 16)?,
            packed: u64::from(u32_at(zip, at + 20)?),
            size: u64::from(u32_at(zip, at + 24)?),
            local_offset: u64::from(u32_at(zip, at + 42)?),
        });
        at += 46 + name_len + extra_len + comment_len;
    }
    Some(out)
}

/// A member's bytes, unpacked and checked against its CRC.
pub(crate) fn unpack(zip: &[u8], e: &Entry) -> Result<Vec<u8>, String> {
    let at = e.local_offset as usize;
    let bad = || format!("bad zipfile offset (local header sig):  {at}");
    if !zip.get(at..).ok_or_else(bad)?.starts_with(b"PK\x03\x04") {
        return Err(bad());
    }
    let name_len = usize::from(u16_at(zip, at + 26).ok_or_else(bad)?);
    let extra_len = usize::from(u16_at(zip, at + 28).ok_or_else(bad)?);
    let start = at + 30 + name_len + extra_len;
    let data = zip.get(start..start + e.packed as usize).ok_or_else(bad)?;
    let out = match e.method {
        0 => data.to_vec(),
        8 => {
            let mut out = Vec::with_capacity(e.size as usize);
            flate2::read::DeflateDecoder::new(data).read_to_end(&mut out).map_err(|err| format!("inflate error: {err}"))?;
            out
        }
        m => return Err(format!("unsupported compression method {m}")),
    };
    let mut crc = flate2::Crc::new();
    crc.update(&out);
    if crc.sum() != e.crc {
        return Err(format!("bad CRC {:08x}  (should be {:08x})", crc.sum(), e.crc));
    }
    Ok(out)
}

fn date_text(e: &Entry) -> (String, String) {
    let (d, t) = (e.date, e.time);
    let date = format!("{:04}-{:02}-{:02}", 1980 + (d >> 9), (d >> 5) & 0xf, d & 0x1f);
    let time = format!("{:02}:{:02}", t >> 11, (t >> 5) & 0x3f);
    (date, time)
}

#[derive(Default)]
struct Options {
    list: bool,
    test: bool,
    pipe: bool,
    quiet: bool,
    overwrite: Option<bool>,
    junk: bool,
    dir: Option<String>,
    archive: Option<String>,
    members: Vec<String>,
    excluded: Vec<String>,
}

fn parse(args: &[&str]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut i = 0;
    let mut excluding = false;
    while i < args.len() {
        let a = args[i];
        i += 1;
        if a.starts_with('-') && a.len() > 1 {
            excluding = false;
            let chars: Vec<char> = a[1..].chars().collect();
            let mut k = 0;
            while k < chars.len() {
                let c = chars[k];
                k += 1;
                match c {
                    'l' | 'v' | 'Z' => o.list = true,
                    't' => o.test = true,
                    'p' | 'c' => o.pipe = true,
                    'q' => o.quiet = true,
                    'o' => o.overwrite = Some(true),
                    'n' => o.overwrite = Some(false),
                    'j' => o.junk = true,
                    'a' | 'b' | 'C' | 'L' | 'U' | 'X' | 'D' | 'u' | 'f' => {}
                    'x' => excluding = true,
                    'd' => {
                        let rest: String = chars[k..].iter().collect();
                        o.dir = Some(if rest.is_empty() {
                            i += 1;
                            args.get(i - 1).map(|s| (*s).to_owned()).ok_or("option -d requires a folder")?
                        } else {
                            rest
                        });
                        break;
                    }
                    _ => return Err(format!("invalid option -- {c}")),
                }
            }
            continue;
        }
        if o.archive.is_none() {
            o.archive = Some(a.to_owned());
        } else if excluding {
            o.excluded.push(a.to_owned());
        } else {
            o.members.push(a.to_owned());
        }
    }
    Ok(o)
}

fn wanted(o: &Options, name: &str) -> bool {
    let chars: Vec<char> = name.chars().collect();
    let hit = |p: &String| fnmatch(&p.chars().collect::<Vec<_>>(), &chars, false);
    (o.members.is_empty() || o.members.iter().any(hit)) && !o.excluded.iter().any(hit)
}

fn run(io: &mut Io, args: &[&str]) -> u8 {
    let o = match parse(args) {
        Ok(o) => o,
        Err(message) => {
            io.complain("unzip", &message);
            return 10;
        }
    };
    let Some(archive) = o.archive.clone() else {
        let _ = writeln!(io.err, "Usage: unzip [-Z] [-opts[modifiers]] file[.zip] [list] [-x xlist] [-d exdir]");
        return 10;
    };
    let candidates = [archive.clone(), format!("{archive}.zip"), format!("{archive}.ZIP")];
    let Some((shown, zip)) = candidates.iter().find_map(|name| {
        let path = io.path(name);
        if path.is_file() { std::fs::read(path).ok().map(|z| (name.clone(), z)) } else { None }
    }) else {
        let _ = writeln!(io.err, "unzip:  cannot find or open {archive}, {archive}.zip or {archive}.ZIP.");
        return 9;
    };
    let Some(list) = entries(&zip) else {
        let _ = writeln!(io.out, "Archive:  {shown}");
        let _ = io.out.flush();
        let _ = writeln!(io.err, "  End-of-central-directory signature not found.  Either this file is not");
        let _ = writeln!(io.err, "  a zipfile, or it constitutes one disk of a multi-part archive.  In the");
        let _ = writeln!(io.err, "  latter case the central directory and zipfile comment will be found on");
        let _ = writeln!(io.err, "  the last disk(s) of this archive.");
        let _ = writeln!(io.err, "unzip:  cannot find zipfile directory in one of {shown} or");
        let _ = writeln!(io.err, "        {shown}.zip, and cannot find {shown}.ZIP, period.");
        return 9;
    };
    let mut status = 0u8;
    let selected: Vec<&Entry> = list.iter().filter(|e| wanted(&o, &e.name)).collect();
    if !o.pipe && !(o.quiet && !o.list) {
        let _ = writeln!(io.out, "Archive:  {shown}");
    }
    if o.list {
        let _ = writeln!(io.out, "  Length      Date    Time    Name");
        let _ = writeln!(io.out, "---------  ---------- -----   ----");
        let mut total = 0;
        for e in &selected {
            let (date, time) = date_text(e);
            let _ = writeln!(io.out, "{:>9}  {date} {time}   {}", e.size, e.name);
            total += e.size;
        }
        let n = selected.len();
        let _ = writeln!(io.out, "---------                     -------");
        let _ = writeln!(io.out, "{total:>9}                     {n} file{}", if n == 1 { "" } else { "s" });
    } else {
        let mut asked = false;
        let mut errors = 0;
        for e in &selected {
            if e.name.ends_with('/') {
                if !o.pipe && !o.test && !o.junk {
                    let target = join(o.dir.as_deref(), &e.name);
                    // Info-ZIP names only the folders it makes.
                    let made = !io.path(&target).is_dir() && std::fs::create_dir_all(io.path(&target)).is_ok();
                    if made && !o.quiet {
                        let _ = writeln!(io.out, "   creating: {target}");
                    }
                }
                continue;
            }
            let data = match unpack(&zip, e) {
                Ok(d) => d,
                Err(message) => {
                    let _ = io.out.flush();
                    let _ = writeln!(io.err, "{}:  {message}", e.name);
                    errors += 1;
                    continue;
                }
            };
            if o.test {
                if !o.quiet {
                    let _ = writeln!(io.out, "    testing: {:<23} OK", e.name);
                }
                continue;
            }
            if o.pipe {
                let _ = io.out.write_all(&data);
                continue;
            }
            let rel = if o.junk { e.name.rsplit('/').next().unwrap_or(&e.name).to_owned() } else { e.name.clone() };
            if rel.split('/').any(|part| part == "..") || rel.starts_with('/') {
                let _ = writeln!(io.err, "warning:  skipped \"../\" path component(s) in {}", e.name);
                continue;
            }
            let target = join(o.dir.as_deref(), &rel);
            let path = io.path(&target);
            if path.exists() {
                match o.overwrite {
                    Some(true) => {}
                    Some(false) => continue,
                    None => {
                        if !asked {
                            let _ = io.out.flush();
                            let _ = writeln!(io.err, "replace {target}? [y]es, [n]o, [A]ll, [N]one, [r]ename:  NULL");
                            let _ = writeln!(io.err, "(EOF or read error, treating as \"[N]one\" ...)");
                            asked = true;
                        }
                        status = status.max(1);
                        continue;
                    }
                }
            }
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(err) = std::fs::write(&path, &data) {
                let _ = io.out.flush();
                let _ = writeln!(io.err, "error:  cannot create {target}\n        {}", crate::builtin_io::os_error_text(&err));
                errors += 1;
                continue;
            }
            if !o.quiet {
                let verb = if e.method == 0 { " extracting:" } else { "  inflating:" };
                let _ = writeln!(io.out, "{verb} {target:<23} ");
            }
        }
        if o.test && errors == 0 && !o.quiet {
            let _ = writeln!(io.out, "No errors detected in compressed data of {shown}.");
        }
        if errors > 0 {
            status = 2;
        }
    }
    for m in &o.members {
        let p: Vec<char> = m.chars().collect();
        if !list.iter().any(|e| fnmatch(&p, &e.name.chars().collect::<Vec<_>>(), false)) {
            let _ = io.out.flush();
            let _ = writeln!(io.err, "caution: filename not matched:  {m}");
            status = status.max(11);
        }
    }
    let _ = io.out.flush();
    status
}

fn join(dir: Option<&str>, name: &str) -> String {
    match dir {
        Some(d) => format!("{}/{name}", d.trim_end_matches('/')),
        None => name.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, date_text};

    #[test]
    fn dos_dates_read_as_unzip_shows_them() {
        // 2026-12-11 10:01, as Windows wrote it.
        let e = Entry { name: "a".into(), method: 8, crc: 0, packed: 0, size: 0, local_offset: 0, date: 0x5d8b, time: 0x5037 };
        assert_eq!(date_text(&e), ("2026-12-11".to_owned(), "10:01".to_owned()));
    }
}
