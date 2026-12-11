//! `zip` and `unzip`. `unzip` answers as Info-ZIP unzip 6.00 does: `-l`,
//! `-p`, `-q`, `-o`, `-n`, `-d DIR`, and members named or matched by
//! wildcards; sizes and checksums come from the central directory, so
//! members written with data descriptors read too. With nobody to ask
//! whether to replace a file already there, it is left, as Info-ZIP leaves
//! it on end of input. `zip` writes Info-ZIP's `adding:` lines: `-r`, `-q`,
//! `-j`, `-0` to `-9`; members are deflated when that makes them smaller,
//! else stored, and an archive already there keeps the members not added
//! again. No zip64, encryption or comments.

use std::io::{Read, Write};
use std::path::Path;

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;

use crate::fnmatch::fnmatch;
use crate::tar::{place_of, stored_name};
use crate::tool::{Io, tool};

tool!(Zip, "zip", "package files in a zip archive", run_zip);
tool!(Unzip, "unzip", "list and extract zip archives", run_unzip);

const LOCAL: u32 = 0x0403_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const END: u32 = 0x0605_4b50;

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    data.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    data.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// One member, as the central directory describes it.
struct Entry {
    name: String,
    method: u16,
    time: u16,
    date: u16,
    crc: u32,
    size: u32,
    /// The member's data as stored (compressed or not).
    raw: Vec<u8>,
}

impl Entry {
    fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }

    fn content(&self) -> Result<Vec<u8>, String> {
        match self.method {
            0 => Ok(self.raw.clone()),
            8 => {
                let mut out = Vec::with_capacity(self.size as usize);
                DeflateDecoder::new(&self.raw[..]).read_to_end(&mut out).map_err(|e| format!("{}: {e}", self.name))?;
                Ok(out)
            }
            m => Err(format!("{}: unsupported compression method {m}", self.name)),
        }
    }
}

/// The members of a zip archive; `None` when it has no readable central
/// directory.
fn entries(data: &[u8]) -> Option<Vec<Entry>> {
    let last = data.len().checked_sub(22)?;
    let first = last.saturating_sub(65535);
    let end = (first..=last).rev().find(|&i| u32_at(data, i) == Some(END))?;
    let count = usize::from(u16_at(data, end + 10)?);
    let mut at = u32_at(data, end + 16)? as usize;
    let mut list = Vec::with_capacity(count);
    for _ in 0..count {
        if u32_at(data, at)? != CENTRAL {
            return None;
        }
        let name_len = usize::from(u16_at(data, at + 28)?);
        let extra_len = usize::from(u16_at(data, at + 30)?);
        let comment_len = usize::from(u16_at(data, at + 32)?);
        let offset = u32_at(data, at + 42)? as usize;
        let csize = u32_at(data, at + 20)? as usize;
        let name = String::from_utf8_lossy(data.get(at + 46..at + 46 + name_len)?).into_owned();
        if u32_at(data, offset)? != LOCAL {
            return None;
        }
        let start = offset + 30 + usize::from(u16_at(data, offset + 26)?) + usize::from(u16_at(data, offset + 28)?);
        list.push(Entry {
            name,
            method: u16_at(data, at + 10)?,
            time: u16_at(data, at + 12)?,
            date: u16_at(data, at + 14)?,
            crc: u32_at(data, at + 16)?,
            size: u32_at(data, at + 24)?,
            raw: data.get(start..start + csize)?.to_vec(),
        });
        at += 46 + name_len + extra_len + comment_len;
    }
    Some(list)
}

/// MS-DOS date and time as `YYYY-MM-DD` and `HH:MM`.
fn dos_text(date: u16, time: u16) -> (String, String) {
    let day = format!("{:04}-{:02}-{:02}", 1980 + (date >> 9), (date >> 5) & 0xf, date & 0x1f);
    (day, format!("{:02}:{:02}", time >> 11, (time >> 5) & 0x3f))
}

/// The local time an MS-DOS date and time stand for.
fn dos_moment(date: u16, time: u16) -> Option<std::time::SystemTime> {
    let civil = jiff::civil::DateTime::new(
        i16::try_from(1980 + (date >> 9)).ok()?,
        i8::try_from((date >> 5) & 0xf).ok()?,
        i8::try_from(date & 0x1f).ok()?,
        i8::try_from(time >> 11).ok()?,
        i8::try_from((time >> 5) & 0x3f).ok()?,
        i8::try_from((time & 0x1f) * 2).ok()?,
        0,
    )
    .ok()?;
    let zoned = civil.to_zoned(jiff::tz::TimeZone::system()).ok()?;
    Some(std::time::SystemTime::from(zoned.timestamp()))
}

/// `moment` as MS-DOS date and time, in local time.
fn dos_stamp(moment: std::time::SystemTime) -> (u16, u16) {
    let Ok(ts) = jiff::Timestamp::try_from(moment) else { return (0x21, 0) };
    let z = ts.to_zoned(jiff::tz::TimeZone::system());
    let year = u16::try_from(z.year() - 1980).unwrap_or(0).min(127);
    let part = |v: i8| u16::try_from(v).unwrap_or(0);
    ((year << 9) | (part(z.month()) << 5) | part(z.day()), (part(z.hour()) << 11) | (part(z.minute()) << 5) | (part(z.second()) / 2))
}

#[derive(Default)]
struct UnzipOptions {
    list: bool,
    pipe: bool,
    quiet: bool,
    overwrite: bool,
    never: bool,
    dir: Option<String>,
    archive: Option<String>,
    names: Vec<String>,
}

fn parse_unzip(args: &[&str]) -> Result<UnzipOptions, String> {
    let mut o = UnzipOptions::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        i += 1;
        if a.len() > 1 && a.starts_with('-') {
            let flags: Vec<char> = a[1..].chars().collect();
            for (k, c) in flags.iter().enumerate() {
                match c {
                    'l' => o.list = true,
                    'p' => o.pipe = true,
                    'q' => o.quiet = true,
                    'o' => o.overwrite = true,
                    'n' => o.never = true,
                    'd' => {
                        let rest: String = flags[k + 1..].iter().collect();
                        o.dir = Some(if rest.is_empty() {
                            i += 1;
                            args.get(i - 1).ok_or("error:  must specify directory to which to extract with -d option")?.to_string()
                        } else {
                            rest
                        });
                        break;
                    }
                    _ => return Err(format!("error:  unknown option -{c}")),
                }
            }
        } else if o.archive.is_none() {
            o.archive = Some(a.to_owned());
        } else {
            o.names.push(a.to_owned());
        }
    }
    Ok(o)
}

/// Whether member `name` matches `pattern`, where `*` also matches `/`.
fn matches(pattern: &str, name: &str) -> bool {
    fnmatch(&pattern.chars().collect::<Vec<_>>(), &name.chars().collect::<Vec<_>>(), false)
}

&
/// stay in order when they go to one place.
fn say(io: &mut Io, message: &str) {
    let _ = io.out.flush();
    let _ = writeln!(io.err, "{message}");
}

fn run_unzip(io: &mut Io, args: &[&str]) -> u8 {
    let o = match parse_unzip(args) {
        Ok(o) => o,
        Err(message) => {
            say(io, &message);
            return 10;
        }
    };
    let Some(archive) = o.archive.clone() else {
        say(io, "UnZip 6.00: list and extract zip archives (lajush).\nUsage: unzip [-lpqon] [-d exdir] file[.zip] [list]");
        return 0;
    };
    let candidates = [archive.clone(), format!("{archive}.zip"), format!("{archive}.ZIP")];
    let Some((shown, data)) = candidates.iter().find_map(|c| std::fs::read(io.path(c)).ok().map(|d| (c.clone(), d))) else {
        say(io, &format!("unzip:  cannot find or open {archive}, {archive}.zip or {archive}.ZIP."));
        return 9;
    };
    if !o.pipe && (o.list || !o.quiet) {
        let _ = writeln!(io.out, "Archive:  {shown}");
    }
    let Some(list) = entries(&data) else {
        say(
            io,
            &format!(
                "  End-of-central-directory signature not found.  Either this file is not\n  \
                 a zipfile, or it constitutes one disk of a multi-part archive.  In the\n  \
                 latter case the central directory and zipfile comment will be found on\n  \
                 the last disk(s) of this archive.\n\
                 unzip:  cannot find zipfile directory in one of {shown} or\n        \
                 {shown}.zip, and cannot find {shown}.ZIP, period."
            ),
        );
        return 9;
    };
    let chosen = |e: &Entry| o.names.is_empty() || o.names.iter().any(|p| matches(p, &e.name));
    let unmatched: Vec<&String> = o.names.iter().filter(|p| !list.iter().any(|e| matches(p, &e.name))).collect();
    let mut status = 0;
    if o.list {
        let _ = writeln!(io.out, "  Length      Date    Time    Name\n---------  ---------- -----   ----");
        let (mut total, mut count) = (0u64, 0);
        for e in list.iter().filter(|e| chosen(e)) {
            let (day, time) = dos_text(e.date, e.time);
            let _ = writeln!(io.out, "{:>9}  {day} {time}   {}", e.size, e.name);
            total += u64::from(e.size);
            count += 1;
        }
        let files = if count == 1 { "file" } else { "files" };
        let _ = writeln!(io.out, "---------                     -------\n{total:>9}                     {count} {files}");
    } else {
        let base = o.dir.as_deref().map(|d| d.trim_end_matches(['/', '\\']).to_owned());
        let mut asked = false;
        for e in list.iter().filter(|e| chosen(e)) {
            if o.pipe {
                match e.content() {
                    Ok(bytes) => {
                        let _ = io.out.write_all(&bytes);
                    }
                    Err(message) => {
                        say(io, &message);
                        status = 2;
                    }
                }
                continue;
            }
            let Some(relative) = place_of(&e.name) else {
                say(io, &format!("warning:  skipped \"../\" path component(s) in {}", e.name));
                status = 1;
                continue;
            };
            let named = match &base {
                Some(b) => format!("{b}/{relative}"),
                None => relative.clone(),
            };
            let target = io.path(&named);
            if e.is_dir() {
                if !target.is_dir() {
                    if let Err(err) = std::fs::create_dir_all(&target) {
                        say(io, &format!("checkdir error:  cannot create {named}\n                 {err}"));
                        status = 1;
                        continue;
                    }
                    if !o.quiet {
                        let _ = writeln!(io.out, "   creating: {named}");
                    }
                }
                continue;
            }
            if target.exists() && !o.overwrite {
                if !o.never && !asked {
                    let ask = "[y]es, [n]o, [A]ll, [N]one, [r]ename:  NULL\n(EOF or read error, treating as \"[N]one\" ...)";
                    say(io, &format!("replace {named}? {ask}"));
                    asked = true;
                }
                if !o.never {
                    status = 1;
                }
                continue;
            }
            let bytes = match e.content() {
                Ok(b) => b,
                Err(message) => {
                    say(io, &message);
                    status = 2;
                    continue;
                }
            };
            if !o.quiet {
                let verb = if e.method == 0 { "extracting" } else { "inflating" };
                let _ = writeln!(io.out, "{verb:>11}: {named:<22}  ");
            }
            if let Some(parent) = target.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let written = std::fs::write(&target, &bytes).and_then(|()| match dos_moment(e.date, e.time) {
                Some(moment) => std::fs::File::options().write(true).open(&target)?.set_modified(moment),
                None => Ok(()),
            });
            if let Err(err) = written {
                say(io, &format!("error:  cannot create {named}\n        {err}"));
                status = 1;
            }
        }
    }
    for name in &unmatched {
        say(io, &format!("caution: filename not matched:  {name}"));
    }
    if !unmatched.is_empty() && status == 0 {
        status = 11;
    }
    let _ = io.out.flush();
    status
}

struct ZipOptions {
    recurse: bool,
    quiet: bool,
    junk: bool,
    level: u32,
    archive: Option<String>,
    paths: Vec<String>,
}

/// A member to write: its name, data as given, and time.
struct NewMember {
    name: String,
    data: Vec<u8>,
    stamp: (u16, u16),
}

fn gather(o: &ZipOptions, path: &Path, name: &str, out: &mut Vec<NewMember>) -> std::io::Result<()> {
    let meta = std::fs::metadata(path)?;
    let stamp = dos_stamp(meta.modified().unwrap_or(std::time::UNIX_EPOCH));
    if !meta.is_dir() {
        let shown = if o.junk { name.rsplit('/').next().unwrap_or(name).to_owned() } else { name.to_owned() };
        out.push(NewMember { name: shown, data: std::fs::read(path)?, stamp });
        return Ok(());
    }
    if o.junk {
        // Folders are not stored without their paths; with -r, what they hold is.
        if !o.recurse {
            return Ok(());
        }
    } else {
        out.push(NewMember { name: format!("{}/", name.trim_end_matches('/')), data: Vec::new(), stamp });
    }
    if o.recurse {
        let mut names: Vec<String> = std::fs::read_dir(path)?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        for entry in names {
            gather(o, &path.join(&entry), &format!("{}/{entry}", name.trim_end_matches('/')), out)?;
        }
    }
    Ok(())
}

fn run_zip(io: &mut Io, args: &[&str]) -> u8 {
    let mut o = ZipOptions { recurse: false, quiet: false, junk: false, level: 6, archive: None, paths: Vec::new() };
    for a in args {
        if a.len() > 1 && a.starts_with('-') {
            for c in a[1..].chars() {
                match c {
                    'r' => o.recurse = true,
                    'q' => o.quiet = true,
                    'j' => o.junk = true,
                    '0'..='9' => o.level = c.to_digit(10).unwrap_or(6),
                    _ => {
                        say(io, &format!("zip error: Invalid command arguments (no such option: {c})"));
                        return 16;
                    }
                }
            }
        } else if o.archive.is_none() {
            o.archive = Some((*a).to_owned());
        } else {
            o.paths.push((*a).to_owned());
        }
    }
    let Some(mut archive) = o.archive.clone() else {
        say(io, "zip error: Invalid command arguments (nothing to select from)");
        return 16;
    };
    if !archive.rsplit(['/', '\\']).next().unwrap_or(&archive).contains('.') {
        archive.push_str(".zip");
    }
    let mut added = Vec::new();
    for p in &o.paths {
        let name = stored_name(p).trim_start_matches("./").to_owned();
        if gather(&o, &io.path(p), &name, &mut added).is_err() {
            say(io, &format!("\tzip warning: name not matched: {p}"));
        }
    }
    if added.is_empty() {
        say(io, &format!("\nzip error: Nothing to do! ({archive})"));
        return 12;
    }
    let target = io.path(&archive);
    let kept: Vec<Entry> = std::fs::read(&target).ok().and_then(|d| entries(&d)).unwrap_or_default();
    let mut members: Vec<Entry> = Vec::new();
    for e in &kept {
        if !added.iter().any(|m| m.name == e.name) {
            members.push(Entry { name: e.name.clone(), raw: e.raw.clone(), ..*e });
        }
    }
    for m in added {
        let mut crc = flate2::Crc::new();
        crc.update(&m.data);
        let deflated = (!m.data.is_empty())
            .then(|| {
                let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(o.level));
                encoder.write_all(&m.data).and_then(|()| encoder.finish()).ok()
            })
            .flatten()
            .filter(|d| o.level > 0 && d.len() < m.data.len());
        let size = u32::try_from(m.data.len()).unwrap_or(u32::MAX);
        let (method, raw, how) = match deflated {
            Some(d) => {
                let saved = (m.data.len() - d.len()) * 100 / m.data.len();
                (8, d, format!("deflated {saved}%"))
            }
            None => (0, m.data, "stored 0%".to_owned()),
        };
        if !o.quiet {
            let verb = if kept.iter().any(|e| e.name == m.name) { "updating" } else { "  adding" };
            let _ = writeln!(io.out, "{verb}: {} ({how})", m.name);
        }
        let (date, time) = m.stamp;
        members.push(Entry { name: m.name, method, time, date, crc: crc.sum(), size, raw });
    }
    let mut out = Vec::new();
    let mut central = Vec::new();
    for Entry { name, method, time, date, crc, size, raw } in &members {
        let offset = u32::try_from(out.len()).unwrap_or(u32::MAX);
        let flags: u16 = if name.is_ascii() { 0 } else { 0x0800 };
        let name_len = u16::try_from(name.len()).unwrap_or(u16::MAX);
        let csize = u32::try_from(raw.len()).unwrap_or(u32::MAX);
        let common = |buf: &mut Vec<u8>| {
            buf.extend_from_slice(&20u16.to_le_bytes());
            buf.extend_from_slice(&flags.to_le_bytes());
            buf.extend_from_slice(&method.to_le_bytes());
            buf.extend_from_slice(&time.to_le_bytes());
            buf.extend_from_slice(&date.to_le_bytes());
            buf.extend_from_slice(&crc.to_le_bytes());
            buf.extend_from_slice(&csize.to_le_bytes());
            buf.extend_from_slice(&size.to_le_bytes());
            buf.extend_from_slice(&name_len.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
        };
        out.extend_from_slice(&LOCAL.to_le_bytes());
        common(&mut out);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(raw);
        central.extend_from_slice(&CENTRAL.to_le_bytes());
        // Made by: MS-DOS, zip 2.0.
        central.extend_from_slice(&20u16.to_le_bytes());
        common(&mut central);
        // Comment length, disk, internal attributes.
        central.extend_from_slice(&[0; 6]);
        let external: u32 = if name.ends_with('/') { 0x10 } else { 0x20 };
        central.extend_from_slice(&external.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let count = u16::try_from(members.len()).unwrap_or(u16::MAX);
    let central_at = u32::try_from(out.len()).unwrap_or(u32::MAX);
    let central_len = u32::try_from(central.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&central);
    out.extend_from_slice(&END.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&central_len.to_le_bytes());
    out.extend_from_slice(&central_at.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    if let Err(e) = std::fs::write(&target, &out) {
        say(io, &format!("zip I/O error: {e}\nzip error: Could not create output file ({archive})"));
        return 15;
    }
    let _ = io.out.flush();
    0
}

#[cfg(test)]
mod tests {
    use super::{dos_text, entries};

    #[test]
    fn a_member_past_the_end_is_no_archive() {
        let mut data = b"PK\x05\x06".to_vec();
        data.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0, 46, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert!(entries(&data).is_none());
        assert_eq!(dos_text(0x5b8b, 0x6e6e), ("2025-12-11".to_owned(), "13:51".to_owned()));
    }
}
