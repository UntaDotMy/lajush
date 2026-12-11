//! `gzip`/`gunzip`/`zcat`, `xz`/`unxz`/`xzcat` and `bzip2`/`bunzip2`/`bzcat`:
//! files compressed and expanded in-process (flate2, lzma-rs, bzip2), with
//! GNU gzip's file handling for all three: `FILE` becomes `FILE.gz` (`.xz`,
//! `.bz2`) and back, the original removed unless `-k`; `-c` writes to
//! standard output; no files (or `-`) filters standard input.
//!
//! Options: `-c -d -k -f -q -v -t -1`..`-9`, `--stdout --decompress
//! --uncompress --keep --force --quiet --verbose --test --fast --best`; `-n
//! -N -r` and `-S` are not taken. Status: 0; 1 for an error; 2 for a warning
//! only (as GNU gzip). xz ignores the level.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;

use crate::builtin_io::{BROKEN_PIPE_STATUS, os_error_text};
use crate::tool::{Io, broken_pipe, tool};

tool!(Gzip, "gzip", "compress or expand files", run_gzip);
tool!(Gunzip, "gunzip", "expand gzip files", run_gunzip);
tool!(Zcat, "zcat", "expand gzip files to standard output", run_zcat);
tool!(Xz, "xz", "compress or expand .xz files", run_xz);
tool!(Unxz, "unxz", "expand .xz files", run_unxz);
tool!(Xzcat, "xzcat", "expand .xz files to standard output", run_xzcat);
tool!(Bzip2, "bzip2", "compress or expand .bz2 files", run_bzip2);
tool!(Bunzip2, "bunzip2", "expand .bz2 files", run_bunzip2);
tool!(Bzcat, "bzcat", "expand .bz2 files to standard output", run_bzcat);

/// A compressed format, and the file names that hold it.
pub(crate) struct Codec {
    pub name: &'static str,
    /// The suffix a compressed file gets.
    pub suffix: &'static str,
    /// Suffixes that stand for `.tar` plus the format's own.
    pub tar_suffixes: &'static [&'static str],
    /// The first bytes of the format.
    pub magic: &'static [u8],
    pub compress: fn(&[u8], u32) -> std::io::Result<Vec<u8>>,
    pub expand: fn(&[u8]) -> std::io::Result<Vec<u8>>,
}

pub(crate) static GZIP: Codec = Codec { name: "gzip", suffix: ".gz", tar_suffixes: &[".tgz"], magic: &[0x1f, 0x8b], compress, expand };

pub(crate) static XZ: Codec =
    Codec { name: "xz", suffix: ".xz", tar_suffixes: &[".txz"], magic: b"\xfd7zXZ\0", compress: xz_compress, expand: xz_expand };

pub(crate) static BZIP2: Codec =
    Codec { name: "bzip2", suffix: ".bz2", tar_suffixes: &[".tbz", ".tbz2"], magic: b"BZh", compress: bz_compress, expand: bz_expand };

fn xz_compress(data: &[u8], _level: u32) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    lzma_rs::xz_compress(&mut std::io::BufReader::new(data), &mut out)?;
    Ok(out)
}

fn xz_expand(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    lzma_rs::xz_decompress(&mut std::io::BufReader::new(data), &mut out)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{e:?}")))?;
    Ok(out)
}

fn bz_compress(data: &[u8], level: u32) -> std::io::Result<Vec<u8>> {
    let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::new(level.clamp(1, 9)));
    encoder.write_all(data)?;
    encoder.finish()
}

fn bz_expand(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    bzip2::read::MultiBzDecoder::new(data).read_to_end(&mut out)?;
    Ok(out)
}

fn run_xz(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &XZ, false, false)
}

fn run_unxz(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &XZ, true, false)
}

fn run_xzcat(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &XZ, true, true)
}

fn run_bzip2(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &BZIP2, false, false)
}

fn run_bunzip2(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &BZIP2, true, false)
}

fn run_bzcat(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &BZIP2, true, true)
}

#[derive(Default)]
struct Options {
    stdout: bool,
    decompress: bool,
    keep: bool,
    force: bool,
    quiet: bool,
    verbose: bool,
    test: bool,
    level: Option<u32>,
    files: Vec<String>,
}

fn parse(args: &[&str]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut options = true;
    for &a in args {
        if !options || a == "-" || !a.starts_with('-') {
            o.files.push(a.to_owned());
            continue;
        }
        match a {
            "--" => options = false,
            "--stdout" | "--to-stdout" => o.stdout = true,
            "--decompress" | "--uncompress" => o.decompress = true,
            "--keep" => o.keep = true,
            "--force" => o.force = true,
            "--quiet" => o.quiet = true,
            "--verbose" => o.verbose = true,
            "--test" => o.test = true,
            "--fast" => o.level = Some(1),
            "--best" => o.level = Some(9),
            _ if a.starts_with("--") => return Err(format!("unrecognized option '{a}'")),
            _ => {
                for c in a[1..].chars() {
                    match c {
                        'c' => o.stdout = true,
                        'd' => o.decompress = true,
                        'k' => o.keep = true,
                        'f' => o.force = true,
                        'q' => o.quiet = true,
                        'v' => o.verbose = true,
                        't' => o.test = true,
                        '1'..='9' => o.level = c.to_digit(10),
                        _ => return Err(format!("invalid option -- '{c}'")),
                    }
                }
            }
        }
    }
    Ok(o)
}

fn run_gzip(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &GZIP, false, false)
}

fn run_gunzip(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &GZIP, true, false)
}

fn run_zcat(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &GZIP, true, true)
}

/// Compressed `data` at `level`.
pub(crate) fn compress(data: &[u8], level: u32) -> std::io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::new(level));
    encoder.write_all(data)?;
    encoder.finish()
}

/// Expanded gzip `data` (every member, as gzip reads concatenated files).
pub(crate) fn expand(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    MultiGzDecoder::new(data).read_to_end(&mut out)?;
    Ok(out)
}

fn run(io: &mut Io, args: &[&str], c: &Codec, decompress: bool, stdout: bool) -> u8 {
    let mut o = match parse(args) {
        Ok(o) => o,
        Err(message) => {
            io.complain(c.name, &message);
            let _ = writeln!(io.err, "Try `gzip --help' for more information.");
            return 1;
        }
    };
    o.decompress |= decompress || o.test;
    o.stdout |= stdout;
    let level = o.level.unwrap_or(6);
    if o.files.is_empty() {
        o.files.push("-".to_owned());
    }
    let mut status = 0;
    for name in std::mem::take(&mut o.files) {
        let result = one(io, c, &o, &name, level);
        match result {
            Ok(code) => status = status.max(code),
            Err(code) => return code,
        }
    }
    status
}

/// One file: its status (0, 1 or 2), or `Err` with the status to stop at
/// (a closed output).
fn one(io: &mut Io, c: &Codec, o: &Options, name: &str, level: u32) -> Result<u8, u8> {
    let filter = name == "-";
    if !filter && !o.decompress && name.ends_with(c.suffix) && !o.stdout {
        if !o.quiet {
            io.complain(c.name, &format!("{name} already has {} suffix -- unchanged", c.suffix));
        }
        return Ok(0);
    }
    let target = if filter || o.stdout || o.test {
        None
    } else if o.decompress {
        if let Some(t) = name.strip_suffix(c.suffix).filter(|t| !t.is_empty()) {
            Some(t.to_owned())
        } else if let Some(t) = c.tar_suffixes.iter().find_map(|s| name.strip_suffix(s)).filter(|t| !t.is_empty()) {
            Some(format!("{t}.tar"))
        } else {
            io.complain(c.name, &format!("{name}: unknown suffix -- ignored"));
            return Ok(2);
        }
    } else {
        Some(format!("{name}{}", c.suffix))
    };
    let data = match io.read_all(name) {
        Ok(d) => d,
        Err(e) => {
            io.complain(c.name, &format!("{name}: {}", os_error_text(&e)));
            return Ok(1);
        }
    };
    let made = if o.decompress { (c.expand)(&data) } else { (c.compress)(&data, level) };
    let made = match made {
        Ok(m) => m,
        Err(e) if o.decompress => {
            let what = if data.starts_with(c.magic) { e.to_string() } else { format!("not in {} format", c.name) };
            io.complain(c.name, &format!("{}: {what}", if filter { "stdin" } else { name }));
            return Ok(1);
        }
        Err(e) => {
            io.complain(c.name, &format!("{name}: {e}"));
            return Ok(1);
        }
    };
    if o.test {
        return Ok(0);
    }
    let Some(target) = target else {
        return match io.out.write_all(&made) {
            Ok(()) => Ok(0),
            Err(e) if broken_pipe(&e) => Err(BROKEN_PIPE_STATUS),
            Err(e) => {
                io.complain(c.name, &format!("write error: {}", os_error_text(&e)));
                Err(1)
            }
        };
    };
    let target_path = io.path(&target);
    if target_path.exists() && !o.force {
        io.complain(c.name, &format!("{target} already exists; not overwritten"));
        return Ok(2);
    }
    if let Err(e) = std::fs::write(&target_path, &made) {
        io.complain(c.name, &format!("{target}: {}", os_error_text(&e)));
        return Ok(1);
    }
    if o.verbose {
        let (before, after) = (data.len().max(1) as f64, made.len() as f64);
        let saved = if o.decompress { (1.0 - before / after.max(1.0)) * 100.0 } else { (1.0 - after / before) * 100.0 };
        let _ = writeln!(io.err, "{name}:\t{saved:5.1}% -- replaced with {target}");
    }
    if !o.keep
        && let Err(e) = std::fs::remove_file(io.path(name))
    {
        io.complain(c.name, &format!("{name}: {}", os_error_text(&e)));
        return Ok(1);
    }
    Ok(0)
}


#[cfg(test)]
mod tests {
    use super::{compress, expand, parse};

    #[test]
    fn round_trip_and_concatenated_members() {
        let one = compress(b"hello ", 6).unwrap();
        let two = compress(b"gzip\n", 9).unwrap();
        assert_eq!(expand(&one).unwrap(), b"hello ");
        assert_eq!(expand(&[one, two].concat()).unwrap(), b"hello gzip\n");
    }

    #[test]
    fn options_cluster() {
        let o = parse(&["-dkc9", "a.gz", "--", "-x"]).unwrap();
        assert!(o.decompress && o.keep && o.stdout);
        assert_eq!((o.level, o.files), (Some(9), vec!["a.gz".to_owned(), "-x".to_owned()]));
    }
}
