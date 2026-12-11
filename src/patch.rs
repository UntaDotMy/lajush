//! `patch`: applies a diff to files, as GNU patch 2.7 does for the unified
//! format (`diff -u`, `git diff`) and the normal format (`diff`, with the
//! file to patch named). Options: `-p N`, `-R`, `--dry-run`, `-i FILE`,
//! `-N`, `-s`, `-f`, `-t`, `-E`, `-d DIR`. A hunk not at its line is looked
//! for above and below it (with no fuzz); one that is found nowhere goes to
//! `FILE.rej`, and the file as it was is kept as `FILE.orig`. A diff from
//! `/dev/null` makes a file; one to `/dev/null` removes it.
//! Exit status: 0 all applied, 1 some hunk failed, 2 trouble.

use std::io::{Read, Write};
use std::path::PathBuf;

use crate::builtin_io::os_error_text;
use crate::tool::{Io, tool};

tool!(Patch, "patch", "apply a diff to files", run);

/// One hunk: the lines it expects (context and removed) and the lines it
/// leaves (context and added), from line `start` (from 1; 0 for an empty
/// file).
#[derive(Clone, Debug, PartialEq)]
struct Hunk {
    start: usize,
    new_start: usize,
    old: Vec<Vec<u8>>,
    new: Vec<Vec<u8>>,
    /// The last old / new line has no newline.
    old_no_newline: bool,
    new_no_newline: bool,
    /// The lines as the diff gives them, for a `.rej` file.
    text: Vec<u8>,
}

/// The changes to one file.
#[derive(Debug, Default)]
struct FilePatch {
    old_name: Option<String>,
    new_name: Option<String>,
    hunks: Vec<Hunk>,
}

#[derive(Debug)]
struct Options {
    strip: Option<usize>,
    reverse: bool,
    dry_run: bool,
    forward: bool,
    silent: bool,
    remove_empty: bool,
    input: Option<String>,
    dir: Option<String>,
    files: Vec<String>,
}

fn parse_args(args: &[&str]) -> Result<Options, String> {
    let mut o = Options {
        strip: None,
        reverse: false,
        dry_run: false,
        forward: false,
        silent: false,
        remove_empty: false,
        input: None,
        dir: None,
        files: Vec::new(),
    };
    let mut i = 0;
    let mut options_end = false;
    while i < args.len() {
        let a = args[i];
        i += 1;
        if options_end || !a.starts_with('-') || a == "-" {
            o.files.push(a.to_owned());
            continue;
        }
        if a == "--" {
            options_end = true;
            continue;
        }
        let mut value = |inline: &str| -> Result<String, String> {
            if !inline.is_empty() {
                return Ok(inline.trim_start_matches('=').to_owned());
            }
            i += 1;
            args.get(i - 1).map(|s| (*s).to_owned()).ok_or_else(|| format!("option '{a}' requires an argument"))
        };
        let strip = |v: String| v.parse::<usize>().map_err(|_| format!("strip count {v} is not a number"));
        if let Some(rest) = a.strip_prefix("--strip") {
            o.strip = Some(strip(value(rest)?)?);
        } else if let Some(rest) = a.strip_prefix("--input") {
            o.input = Some(value(rest)?);
        } else if let Some(rest) = a.strip_prefix("--directory") {
            o.dir = Some(value(rest)?);
        } else if a.starts_with("--") {
            match a {
                "--reverse" => o.reverse = true,
                "--dry-run" => o.dry_run = true,
                "--forward" => o.forward = true,
                "--silent" | "--quiet" => o.silent = true,
                "--remove-empty-files" => o.remove_empty = true,
                "--force"
                | "--batch"
                | "--no-backup-if-mismatch"
                | "--backup-if-mismatch"
                | "--unified"
                | "--normal"
                | "--binary"
                | "--posix"
                | "--verbose" => {}
                _ => return Err(format!("unrecognized option '{a}'")),
            }
        } else {
            let chars: Vec<char> = a[1..].chars().collect();
            let mut k = 0;
            while k < chars.len() {
                let c = chars[k];
                k += 1;
                let rest: String = chars[k..].iter().collect();
                match c {
                    'R' => o.reverse = true,
                    'N' => o.forward = true,
                    's' => o.silent = true,
                    'E' => o.remove_empty = true,
                    'f' | 't' | 'u' | 'n' | 'l' | 'b' | 'Z' => {}
                    'p' => {
                        o.strip = Some(strip(value(&rest)?)?);
                        break;
                    }
                    'i' => {
                        o.input = Some(value(&rest)?);
                        break;
                    }
                    'd' => {
                        o.dir = Some(value(&rest)?);
                        break;
                    }
                    _ => return Err(format!("invalid option -- '{c}'")),
                }
            }
        }
    }
    Ok(o)
}

/// A header name without its time stamp, or `None` for `/dev/null`.
fn header_name(text: &str) -> Option<String> {
    let name = text.split('\t').next().unwrap_or(text).trim_end();
    let name = name.strip_prefix('"').and_then(|n| n.strip_suffix('"')).unwrap_or(name);
    (name != "/dev/null").then(|| name.to_owned())
}

/// `N` or `N,M` as (start, count).
fn range(text: &str, single_count: usize) -> Option<(usize, usize)> {
    match text.split_once(',') {
        Some((s, c)) => Some((s.parse().ok()?, c.parse().ok()?)),
        None => Some((text.parse().ok()?, single_count)),
    }
}

/// Splits patch text into the changes per file.
fn parse_patch(data: &[u8]) -> Vec<FilePatch> {
    let lines: Vec<&[u8]> = {
        let mut l: Vec<&[u8]> = data.split(|&b| b == b'\n').collect();
        if l.last().is_some_and(|x| x.is_empty()) {
            l.pop();
        }
        l
    };
    let text = |l: &[u8]| String::from_utf8_lossy(l.strip_suffix(b"\r").unwrap_or(l)).into_owned();
    let mut out: Vec<FilePatch> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = text(lines[i]);
        if let Some(old) = line.strip_prefix("--- ")
            && i + 1 < lines.len()
            && text(lines[i + 1]).starts_with("+++ ")
        {
            let new = text(lines[i + 1])[4..].to_owned();
            out.push(FilePatch { old_name: header_name(old), new_name: header_name(&new), hunks: Vec::new() });
            i += 2;
            continue;
        }
        if let Some(rest) = line.strip_prefix("@@ -") {
            let Some((ranges, _)) = rest.split_once(" @@") else {
                i += 1;
                continue;
            };
            let Some((old_r, new_r)) = ranges.split_once(" +") else {
                i += 1;
                continue;
            };
            let (Some((old_start, old_count)), Some((new_start, new_count))) = (range(old_r, 1), range(new_r, 1)) else {
                i += 1;
                continue;
            };
            let mut hunk = Hunk {
                start: old_start,
                new_start,
                old: Vec::new(),
                new: Vec::new(),
                old_no_newline: false,
                new_no_newline: false,
                text: Vec::new(),
            };
            hunk.text.extend_from_slice(lines[i]);
            hunk.text.push(b'\n');
            i += 1;
            // Which side the last line went to, for "\ No newline".
            let mut last = b' ';
            while i < lines.len() && (hunk.old.len() < old_count || hunk.new.len() < new_count || lines[i].starts_with(b"\\")) {
                let l = lines[i];
                hunk.text.extend_from_slice(l);
                hunk.text.push(b'\n');
                let body = l.get(1..).unwrap_or_default().to_vec();
                match l.first() {
                    Some(b' ') | None => {
                        hunk.old.push(body.clone());
                        hunk.new.push(body);
                        last = b' ';
                    }
                    Some(b'-') => {
                        hunk.old.push(body);
                        last = b'-';
                    }
                    Some(b'+') => {
                        hunk.new.push(body);
                        last = b'+';
                    }
                    Some(b'\\') => {
                        if last != b'+' {
                            hunk.old_no_newline = true;
                        }
                        if last != b'-' {
                            hunk.new_no_newline = true;
                        }
                    }
                    Some(_) => break,
                }
                i += 1;
            }
            if out.is_empty() {
                out.push(FilePatch::default());
            }
            if let Some(file) = out.last_mut() {
                file.hunks.push(hunk);
            }
            continue;
        }
        // The normal format: `2c2`, `3a4`, `1,3d0`.
        if let Some((old_r, kind, new_r)) = normal_command(&line) {
            let (Some((os, oe)), Some((ns, ne))) = (range(old_r, usize::MAX), range(new_r, usize::MAX)) else {
                i += 1;
                continue;
            };
            let oe = if oe == usize::MAX { os } else { oe };
            let ne = if ne == usize::MAX { ns } else { ne };
            let old_count = if kind == 'a' { 0 } else { oe + 1 - os };
            let new_count = if kind == 'd' { 0 } else { ne + 1 - ns };
            let mut hunk = Hunk {
                start: os,
                new_start: ns,
                old: Vec::new(),
                new: Vec::new(),
                old_no_newline: false,
                new_no_newline: false,
                text: Vec::new(),
            };
            hunk.text.extend_from_slice(lines[i]);
            hunk.text.push(b'\n');
            i += 1;
            let mut last = b'<';
            while i < lines.len() {
                let l = lines[i];
                if l.starts_with(b"< ") && hunk.old.len() < old_count {
                    hunk.old.push(l[2..].to_vec());
                    last = b'<';
                } else if l.starts_with(b"> ") && hunk.new.len() < new_count {
                    hunk.new.push(l[2..].to_vec());
                    last = b'>';
                } else if l == b"---" {
                    // The line between the two sides.
                } else if l.starts_with(b"\\") {
                    if last == b'<' {
                        hunk.old_no_newline = true;
                    } else {
                        hunk.new_no_newline = true;
                    }
                } else {
                    break;
                }
                hunk.text.extend_from_slice(l);
                hunk.text.push(b'\n');
                i += 1;
            }
            if out.is_empty() {
                out.push(FilePatch::default());
            }
            if let Some(file) = out.last_mut() {
                file.hunks.push(hunk);
            }
            continue;
        }
        i += 1;
    }
    out.retain(|f| !f.hunks.is_empty());
    out
}

/// A normal-format command line split into (old range, letter, new range).
fn normal_command(line: &str) -> Option<(&str, char, &str)> {
    let at = line.find(['a', 'c', 'd'])?;
    let (old, rest) = line.split_at(at);
    let kind = rest.chars().next()?;
    let new = &rest[1..];
    let numeric = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == ',');
    (numeric(old) && numeric(new)).then_some((old, kind, new))
}

/// `name` with its first `n` folders taken off; `None` when it has fewer.
fn strip_name(name: &str, n: usize) -> Option<String> {
    if n == 0 {
        return Some(name.to_owned());
    }
    let parts: Vec<&str> = name.split('/').filter(|p| !p.is_empty()).collect();
    (parts.len() > n).then(|| parts[n..].join("/"))
}

/// A header's name under `-p N`; with no `-p`, its last part, as GNU patch
/// takes it.
fn stripped(name: &str, strip: Option<usize>) -> Option<String> {
    match strip {
        Some(n) => strip_name(name, n),
        None => Some(name.rsplit('/').next().unwrap_or(name).to_owned()),
    }
}

/// Where `old` lines sit in `lines`, looked for from `want` outwards.
fn locate(lines: &[Vec<u8>], old: &[Vec<u8>], want: usize) -> Option<usize> {
    let fits = |at: usize| at + old.len() <= lines.len() && lines[at..at + old.len()] == *old;
    let last = lines.len().saturating_sub(old.len());
    let want = want.min(last);
    for d in 0..=lines.len() {
        if want >= d && fits(want - d) {
            return Some(want - d);
        }
        if d > 0 && want + d <= last && fits(want + d) {
            return Some(want + d);
        }
        if want < d && want + d > last {
            break;
        }
    }
    None
}

fn run(io: &mut Io, args: &[&str]) -> u8 {
    let o = match parse_args(args) {
        Ok(o) => o,
        Err(message) => {
            io.complain("patch", &message);
            let _ = writeln!(io.err, "patch: Try 'patch --help' for more information.");
            return 2;
        }
    };
    let patch_file = o.input.clone().or_else(|| o.files.get(1).cloned());
    let mut data = Vec::new();
    let read = match &patch_file {
        Some(name) if name != "-" => io.read_all(name).map(|d| data = d),
        _ => io.stdin().read_to_end(&mut data).map(|_| ()),
    };
    if let Err(e) = read {
        let name = patch_file.unwrap_or_default();
        let _ = writeln!(io.err, "patch: **** Can't open patch file {name} : {}", os_error_text(&e));
        return 2;
    }
    let files = parse_patch(&data);
    if files.is_empty() {
        let _ = writeln!(io.err, "patch: **** Only garbage was found in the patch input.");
        return 2;
    }
    let base = |name: &str| -> String {
        match &o.dir {
            Some(dir) => format!("{}/{name}", dir.trim_end_matches('/')),
            None => name.to_owned(),
        }
    };
    let mut status = 0;
    for file in files {
        let (mut old_name, mut new_name) = (file.old_name.clone(), file.new_name.clone());
        if o.reverse {
            std::mem::swap(&mut old_name, &mut new_name);
        }
        // Which file: the one named on the command line, else the first of
        // the headers' names (with -p) that exists, else the one made.
        let candidates: Vec<String> = [&old_name, &new_name].into_iter().flatten().filter_map(|n| stripped(n, o.strip)).collect();
        let target = match o.files.first() {
            Some(f) => Some(f.clone()),
            None => {
                let existing = candidates.iter().find(|c| io.path(&base(c)).exists()).cloned();
                existing.or_else(|| if old_name.is_none() { candidates.first().cloned() } else { None })
            }
        };
        let Some(name) = target else {
            let _ = writeln!(io.out, "can't find file to patch at input line 1");
            let _ = writeln!(io.out, "No file to patch.  Skipping patch.");
            let n = file.hunks.len();
            let _ = writeln!(io.out, "{n} out of {n} hunk{} ignored", if n == 1 { "" } else { "s" });
            status = 1;
            continue;
        };
        let shown = name.clone();
        let path: PathBuf = io.path(&base(&name));
        let creating = old_name.is_none();
        let removing = new_name.is_none();
        let original = if creating && !path.exists() {
            Vec::new()
        } else {
            match std::fs::read(&path) {
                Ok(d) => d,
                Err(e) => {
                    io.complain("patch", &format!("**** Can't open file {shown} : {}", os_error_text(&e)));
                    status = 2;
                    continue;
                }
            }
        };
        if !o.silent {
            let _ = writeln!(io.out, "{} file {shown}", if o.dry_run { "checking" } else { "patching" });
        }
        let mut lines: Vec<Vec<u8>> = original.split(|&b| b == b'\n').map(<[u8]>::to_vec).collect();
        let mut no_newline = !original.is_empty() && original.last() != Some(&b'\n');
        if !no_newline {
            lines.pop();
        }
        let mut failed: Vec<&Hunk> = Vec::new();
        let mut delta: isize = 0;
        let hunks: Vec<Hunk> = file
            .hunks
            .iter()
            .map(|h| {
                if o.reverse {
                    Hunk {
                        start: h.new_start,
                        new_start: h.start,
                        old: h.new.clone(),
                        new: h.old.clone(),
                        old_no_newline: h.new_no_newline,
                        new_no_newline: h.old_no_newline,
                        text: h.text.clone(),
                    }
                } else {
                    h.clone()
                }
            })
            .collect();
        for (n, h) in hunks.iter().enumerate() {
            let declared = if h.old.is_empty() { h.start } else { h.start.saturating_sub(1) };
            let want = (declared as isize + delta).max(0) as usize;
            match locate(&lines, &h.old, want) {
                Some(at) => {
                    let offset = at as isize - declared as isize - delta;
                    let ends_file = at + h.old.len() == lines.len();
                    lines.splice(at..at + h.old.len(), h.new.iter().cloned());
                    if ends_file {
                        no_newline = h.new_no_newline;
                    }
                    delta += h.new.len() as isize - h.old.len() as isize;
                    if offset != 0 && !o.silent {
                        let s = if offset.abs() == 1 { "" } else { "s" };
                        let _ = writeln!(io.out, "Hunk #{} succeeded at {} (offset {offset} line{s}).", n + 1, at + 1);
                    }
                }
                None => {
                    let _ = writeln!(io.out, "Hunk #{} FAILED at {}.", n + 1, h.start);
                    failed.push(&file.hunks[n]);
                }
            }
        }
        if !failed.is_empty() {
            let (k, m) = (failed.len(), hunks.len());
            let s = if m == 1 { "" } else { "s" };
            let _ = writeln!(io.out, "{k} out of {m} hunk{s} FAILED -- saving rejects to file {shown}.rej");
            status = status.max(1);
            if !o.dry_run {
                let mut rej = format!("--- {shown}\n+++ {shown}\n").into_bytes();
                for h in &failed {
                    rej.extend_from_slice(&h.text);
                }
                let _ = std::fs::write(io.path(&format!("{}.rej", base(&name))), rej);
                let _ = std::fs::write(io.path(&format!("{}.orig", base(&name))), &original);
            }
        }
        if o.dry_run {
            continue;
        }
        let mut result = Vec::new();
        for (k, l) in lines.iter().enumerate() {
            result.extend_from_slice(l);
            if k + 1 < lines.len() || !no_newline {
                result.push(b'\n');
            }
        }
        let written = if (removing || o.remove_empty) && result.is_empty() {
            std::fs::remove_file(&path).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
        } else {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&path, &result)
        };
        if let Err(e) = written {
            io.complain("patch", &format!("**** Can't write {shown} : {}", os_error_text(&e)));
            status = 2;
        }
    }
    let _ = io.out.flush();
    status
}

#[cfg(test)]
mod tests {
    use super::{locate, normal_command, parse_patch, strip_name};

    #[test]
    fn unified_and_normal_hunks_parse() {
        let files = parse_patch(b"--- a/a.txt\t2026\n+++ b/a.txt\n@@ -1,3 +1,4 @@\n one\n-two\n+2\n three\n+four\n");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].old_name.as_deref(), Some("a/a.txt"));
        let h = &files[0].hunks[0];
        assert_eq!((h.start, h.old.len(), h.new.len()), (1, 3, 4));
        let files = parse_patch(b"2c2\n< two\n---\n> 2\n3a4\n> four\n");
        assert_eq!(files[0].hunks.len(), 2);
        assert_eq!((files[0].hunks[1].start, files[0].hunks[1].new.clone()), (3, vec![b"four".to_vec()]));
        assert_eq!(normal_command("1,3d0"), Some(("1,3", 'd', "0")));
        assert_eq!(normal_command("added"), None);
    }

    #[test]
    fn names_strip_and_hunks_are_found_near_their_line() {
        assert_eq!(strip_name("a/b/c.txt", 1).as_deref(), Some("b/c.txt"));
        assert_eq!(strip_name("c.txt", 1), None);
        let lines: Vec<Vec<u8>> = ["x", "y", "one", "two"].iter().map(|s| s.as_bytes().to_vec()).collect();
        assert_eq!(locate(&lines, &[b"one".to_vec(), b"two".to_vec()], 0), Some(2));
        assert_eq!(locate(&lines, &[b"zz".to_vec()], 0), None);
    }
}
