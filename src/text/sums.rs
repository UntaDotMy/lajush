//! In-process `md5sum`, `sha1sum` and their like, `b2sum` and `cksum`, after GNU coreutils 9.12.

mod blocks;
mod check;
mod crc;
mod crew;
mod hash;
mod md5;
mod sha512;
mod sm3;

use std::io::{self, Write};

use base64::Engine;
use brush_core::rawbytes;

use crate::builtin_io::{gnu_quote, maybe_quote};
use crate::getopt::{Item, Spec, argmatch_exact, scan};
use crate::text::{Stop, status_of};
use crate::tool::{Io, tool};
use hash::{Kind, LONGEST, Sum};

/// Makes a built-in of [`run`]: `$name`, for the command `$cmd`, whose function is `$run`; what it does, and the digest it makes. @param $name: the built-in. @param $cmd: its command. @param $run: its function. @param $what: what it does. @param $kind: the digest.
macro_rules! sums {
    ($($name:ident, $cmd:literal, $run:ident, $what:literal, $kind:ident;)*) => {
        $(
            tool!($name, $cmd, $what, $run);

            #[doc = concat!("Runs `", $cmd, "`. @param io: the command's streams. @param args: its arguments. @returns the status.")]
            fn $run(io: &mut Io, args: &[&str]) -> u8 {
                run(io, args, $cmd, Kind::$kind)
            }
        )*
    };
}

sums! {
    Md5Sum, "md5sum", md5sum, "print or check MD5 digests", Md5;
    Sha1Sum, "sha1sum", sha1sum, "print or check SHA-1 digests", Sha1;
    Sha224Sum, "sha224sum", sha224sum, "print or check SHA-224 digests", Sha224;
    Sha256Sum, "sha256sum", sha256sum, "print or check SHA-256 digests", Sha256;
    Sha384Sum, "sha384sum", sha384sum, "print or check SHA-384 digests", Sha384;
    Sha512Sum, "sha512sum", sha512sum, "print or check SHA-512 digests", Sha512;
    B2Sum, "b2sum", b2sum, "print or check BLAKE2b digests", Blake2b;
    Cksum, "cksum", cksum, "print or check checksums and digests", Crc;
}

/// The options of them all.
const LONG: &[(&str, bool)] = &[
    ("check", false),
    ("ignore-missing", false),
    ("quiet", false),
    ("status", false),
    ("warn", false),
    ("strict", false),
    ("tag", false),
    ("zero", false),
    ("binary", false),
    ("text", false),
    ("help", false),
    ("version", false),
];

const SPEC: Spec = Spec { flags: "bctwz", valued: "", long: LONG, optional: &[] };

const SPEC_B2: Spec = Spec { flags: "bctwz", valued: "l", long: &with_more(&[("length", true)]), optional: &[] };

const SPEC_CKSUM: Spec = Spec { flags: "bctwz", valued: "al", long: &with_more(CKSUM_ONLY), optional: &[] };

/// What only `cksum` takes.
const CKSUM_ONLY: &[(&str, bool)] =
    &[("length", true), ("algorithm", true), ("base64", false), ("debug", false), ("raw", false), ("untagged", false)];

/// The options of them all and more. A name that nobody can write fills what is left. @param more: those.
const fn with_more(more: &[(&'static str, bool)]) -> [(&'static str, bool); 18] {
    let mut all = [("\0", false); 18];
    let mut n = 0;
    while n < LONG.len() {
        all[n] = LONG[n];
        n += 1;
    }
    let mut n = 0;
    while n < more.len() {
        all[LONG.len() + n] = more[n];
        n += 1;
    }
    all
}

/// The names of `cksum --algorithm`.
const ALGORITHMS: &[(&str, Kind)] = &[
    ("bsd", Kind::Bsd),
    ("sysv", Kind::Sysv),
    ("crc", Kind::Crc),
    ("crc32b", Kind::Crc32b),
    ("md5", Kind::Md5),
    ("sha1", Kind::Sha1),
    ("sha224", Kind::Sha224),
    ("sha256", Kind::Sha256),
    ("sha384", Kind::Sha384),
    ("sha512", Kind::Sha512),
    ("sha2", Kind::Sha2),
    ("sha3", Kind::Sha3),
    ("blake2b", Kind::Blake2b),
    ("sm3", Kind::Sm3),
];

/// What a command line asks for.
#[derive(Clone)]
#[expect(clippy::struct_excessive_bools, reason = "each is an option of its own")]
struct Options {
    tool: &'static str,
    kind: Kind,
    /// Whether the command line names the kind.
    is_named: bool,
    /// How long the digest is, in bits, and how that was written.
    length: Option<(usize, String)>,
    /// `--binary` or `--text`, the last of them.
    is_binary: Option<bool>,
    /// `--tag` or `--untagged`, the last of them.
    has_tag: Option<bool>,
    checks: bool,
    is_base64: bool,
    is_raw: bool,
    end: u8,
    ignores_missing: bool,
    is_quiet: bool,
    only_status: bool,
    warns: bool,
    is_strict: bool,
}

/// How many bits a digest is to have; more than a number can hold are the most there are. @param text: as it is written.
fn bits_of(text: &str) -> Result<usize, Refusal> {
    let number = text.trim_start();
    let digits = number.trim_start_matches(['+', '-']);
    if digits.is_empty() || number.len() - digits.len() > 1 || !digits.bytes().all(|digit| digit.is_ascii_digit()) {
        return Err(Refusal::Wrong(format!("invalid length: {}", gnu_quote(text))));
    }
    let bits = digits.parse().unwrap_or(usize::MAX);
    if number.starts_with('-') && bits > 0 {
        return Err(Refusal::Wrong(format!("invalid length: {}: Value too large for defined data type", gnu_quote(text))));
    }
    Ok(bits)
}

/// Why a command line is not run.
enum Refusal {
    /// Something is wrong; the message.
    Wrong(String),
    /// The options do not go together: that, and where help is.
    Misused(String),
}

/// Runs one of the commands. @param io: its streams. @param args: its arguments. @param tool: its name. @param kind: the digest it makes. @returns the status.
fn run(io: &mut Io, args: &[&str], tool: &'static str, kind: Kind) -> u8 {
    let mut o = Options {
        tool,
        kind,
        is_named: false,
        length: None,
        is_binary: None,
        has_tag: None,
        checks: false,
        is_base64: false,
        is_raw: false,
        end: b'\n',
        ignores_missing: false,
        is_quiet: false,
        only_status: false,
        warns: false,
        is_strict: false,
    };
    let spec = match kind {
        Kind::Blake2b => &SPEC_B2,
        Kind::Crc => &SPEC_CKSUM,
        _ => &SPEC,
    };
    let mut names = Vec::new();
    for item in scan(args, spec) {
        let done = match item {
            Ok(Item::Operand(name)) => {
                names.push(name);
                Ok(())
            }
            Ok(Item::Long("help", _)) => return if io.leave_to_system() { 0 } else { io.say(&usage(tool, kind)) },
            Ok(Item::Long("version", _)) => {
                return if io.leave_to_system() { 0 } else { io.say(&format!("{tool} (lajush) {}\n", env!("CARGO_PKG_VERSION"))) };
            }
            Ok(Item::Long("debug", _)) if io.leave_to_system() => return 0,
            Ok(Item::Short(letter, value)) => o.take(io, &letter.to_string(), value),
            Ok(Item::Long(name, value)) => o.take(io, name, value),
            Err(message) => Err(Refusal::Misused(message)),
        };
        if let Err(refusal) = done {
            return refusal.told(io, tool);
        }
    }
    if let Err(refusal) = o.settle(io, names.len()) {
        return refusal.told(io, tool);
    }
    let is_given = !names.is_empty();
    if !is_given {
        names.push("-".to_owned());
    }
    let result = if o.checks { check::files(io, &o, &names) } else { o.print(io, &names, is_given) };
    status_of(io, tool, result)
}

impl Refusal {
    /// Says it. @param io: the command's streams. @param tool: its name. @returns the status.
    fn told(self, io: &mut Io, tool: &str) -> u8 {
        match self {
            Self::Wrong(message) => {
                io.complain(tool, &message);
                1
            }
            Self::Misused(message) => io.misused(tool, &message),
        }
    }
}

impl Options {
    /// Takes an option. @param io: the command's streams. @param name: its name or letter. @param value: what comes with it.
    fn take(&mut self, io: &mut Io, name: &str, value: Option<String>) -> Result<(), Refusal> {
        match name {
            "a" | "algorithm" => {
                self.kind = argmatch_exact("--algorithm", &value.unwrap_or_default(), ALGORITHMS).map_err(Refusal::Misused)?;
                self.is_named = true;
            }
            "l" | "length" => {
                let text = value.unwrap_or_default();
                self.length = Some((bits_of(&text)?, text));
                if self.tool == "b2sum" {
                    self.fits_blake(io)?;
                }
            }
            "base64" => self.is_base64 = true,
            "raw" => self.is_raw = true,
            "untagged" => {
                if self.has_tag == Some(true) {
                    self.is_binary = None;
                }
                self.has_tag = Some(false);
            }
            "tag" => (self.has_tag, self.is_binary) = (Some(true), Some(true)),
            "c" | "check" => self.checks = true,
            "b" | "binary" => self.is_binary = Some(true),
            "t" | "text" => self.is_binary = Some(false),
            "z" | "zero" => self.end = 0,
            "ignore-missing" => self.ignores_missing = true,
            "strict" => self.is_strict = true,
            "status" => (self.only_status, self.warns, self.is_quiet) = (true, false, false),
            "w" | "warn" => (self.only_status, self.warns, self.is_quiet) = (false, true, false),
            "quiet" => (self.only_status, self.warns, self.is_quiet) = (false, false, true),
            _ => {}
        }
        Ok(())
    }

    /// Whether the length is one that BLAKE2b has. @param io: the command's streams, for the first of two messages.
    fn fits_blake(&self, io: &mut Io) -> Result<(), Refusal> {
        let Some((bits, text)) = &self.length else { return Ok(()) };
        let why = if *bits > LONGEST {
            format!("maximum digest length for 'BLAKE2b' is {LONGEST} bits")
        } else if !bits.is_multiple_of(8) {
            "length is not a multiple of 8".to_owned()
        } else {
            return Ok(());
        };
        io.complain(self.tool, &format!("invalid length: {}", gnu_quote(text)));
        Err(Refusal::Wrong(why))
    }
}

impl Options {
    /// Looks at the options together, once all are read. @param io: the command's streams. @param files: how many files there are.
    fn settle(&mut self, io: &mut Io, files: usize) -> Result<(), Refusal> {
        let is_cksum = self.tool == "cksum";
        if is_cksum {
            self.settle_length(io)?;
            if self.checks && self.is_named && self.kind.is_short() {
                return Err(Refusal::Wrong("--check is not supported with --algorithm={bsd,sysv,crc,crc32b}".to_owned()));
            }
            if self.is_base64 && self.is_raw {
                return Err(Refusal::Misused("--base64 and --raw are mutually exclusive".to_owned()));
            }
        }
        // @param option: one that only goes with `--check`.
        let only_checks = |option| Err(Refusal::Misused(format!("the --{option} option is meaningful only when verifying checksums")));
        let has_tag = self.has_tag.unwrap_or(is_cksum);
        let wrong = if has_tag && self.is_binary == Some(false) {
            if is_cksum { "--text mode is only supported with --untagged" } else { "--tag does not support --text mode" }
        } else if self.end == 0 && self.checks {
            "the --zero option is not supported when verifying checksums"
        } else if !is_cksum && has_tag && self.checks {
            "the --tag option is meaningless when verifying checksums"
        } else if self.is_binary.is_some() && self.checks {
            "the --binary and --text options are meaningless when verifying checksums"
        } else if self.checks {
            return Ok(());
        } else if self.ignores_missing {
            return only_checks("ignore-missing");
        } else if self.only_status {
            return only_checks("status");
        } else if self.warns {
            return only_checks("warn");
        } else if self.is_quiet {
            return only_checks("quiet");
        } else if self.is_strict {
            return only_checks("strict");
        } else if self.is_raw && files > 1 {
            return Err(Refusal::Wrong("the --raw option is not supported with multiple files".to_owned()));
        } else {
            return Ok(());
        };
        Err(Refusal::Misused(wrong.to_owned()))
    }

    /// Whether the kind has the length that `cksum` was given for it. @param io: the command's streams.
    fn settle_length(&self, io: &mut Io) -> Result<(), Refusal> {
        let Some((bits, text)) = &self.length else {
            return match self.kind {
                Kind::Sha2 | Kind::Sha3 if !self.checks => Err(Refusal::Wrong(format!(
                    "--algorithm={} requires specifying --length 224, 256, 384, or 512",
                    if self.kind == Kind::Sha2 { "sha2" } else { "sha3" }
                ))),
                _ => Ok(()),
            };
        };
        match self.kind {
            Kind::Blake2b => self.fits_blake(io),
            Kind::Sha2 | Kind::Sha3 if hash::LENGTHS.contains(bits) => Ok(()),
            Kind::Sha2 | Kind::Sha3 => {
                io.complain(self.tool, &format!("invalid length: {}", gnu_quote(text)));
                let name = if self.kind == Kind::Sha2 { "SHA2" } else { "SHA3" };
                Err(Refusal::Wrong(format!("digest length for '{name}' must be 224, 256, 384, or 512")))
            }
            _ if *bits == 0 => Ok(()),
            _ => Err(Refusal::Wrong("--length is only supported with --algorithm blake2b, sha2, or sha3".to_owned())),
        }
    }

    /// How long the digest is, in bits.
    fn bits(&self) -> usize {
        self.length.as_ref().map(|(bits, _)| *bits).filter(|bits| *bits > 0).unwrap_or(self.kind.bits())
    }

    /// Writes the digest of every file. @param io: the command's streams. @param names: the files. @param is_given: whether the command line names them.
    fn print(&self, io: &mut Io, names: &[String], is_given: bool) -> Result<u8, Stop> {
        let mut status = 0;
        let jobs: Vec<_> = names.iter().map(|name| crew::Job { name: name.clone(), kind: self.kind, bits: self.bits() }).collect();
        crew::each(io, &jobs, |io, job, found| {
            match found {
                Ok(sum) => self.write(&mut io.out, &job.name, &sum, is_given)?,
                Err(e) => {
                    io.complain_io(self.tool, &maybe_quote(&job.name), &e);
                    status = 1;
                }
            }
            Ok::<_, Stop>(())
        })?;
        Ok(status)
    }

    /// Writes a file's digest. @param out: where to. @param name: the file. @param sum: what came of it. @param is_given: whether the command line names it.
    fn write(&self, out: &mut impl Write, name: &str, sum: &Sum, is_given: bool) -> io::Result<()> {
        if self.is_raw {
            return out.write_all(&sum.digest);
        }
        if self.kind.is_short() {
            let number = sum.digest.iter().fold(0_u32, |number, &byte| number << 8 | u32::from(byte));
            match self.kind {
                Kind::Bsd => write!(out, "{number:05} {:5}", sum.length.div_ceil(1024))?,
                Kind::Sysv => write!(out, "{number} {}", sum.length.div_ceil(512))?,
                _ => write!(out, "{number} {}", sum.length)?,
            }
            if is_given {
                out.write_all(b" ")?;
                out.write_all(&rawbytes::encode(name))?;
            }
            return out.write_all(&[self.end]);
        }
        let name = rawbytes::encode(name);
        let is_odd = self.end == b'\n' && check::is_odd(&name);
        if is_odd {
            out.write_all(b"\\")?;
        }
        let digest = if self.is_base64 { base64::engine::general_purpose::STANDARD.encode(&sum.digest) } else { check::hex(&sum.digest) };
        if self.has_tag.unwrap_or(self.tool == "cksum") {
            let bits = self.bits();
            out.write_all(self.kind.tag(bits).as_bytes())?;
            if self.kind == Kind::Sha3 || self.kind == Kind::Blake2b && bits < LONGEST {
                write!(out, "-{bits}")?;
            }
            out.write_all(b" (")?;
            check::write_name(out, &name, is_odd)?;
            write!(out, ") = {digest}")?;
        } else {
            let mark = if self.is_binary == Some(true) { '*' } else { ' ' };
            write!(out, "{digest} {mark}")?;
            check::write_name(out, &name, is_odd)?;
        }
        out.write_all(&[self.end])
    }
}

/// What `--help` says. @param tool: the command. @param kind: the digest it makes.
fn usage(tool: &str, kind: Kind) -> String {
    let what = if tool == "cksum" { "checksums (CRC, or what -a names)" } else { kind.tag(kind.bits()) };
    let more = match tool {
        "cksum" => {
            "  -a, --algorithm=TYPE  one of bsd, sysv, crc, crc32b, md5, sha1, sha2, sha3, blake2b, sm3
      --base64          digests in base64, not hexadecimal
  -l, --length=BITS     how long a sha2, sha3 or blake2b digest is
      --raw             the digest's bytes alone
      --untagged        the digest first, without its type
"
        }
        "b2sum" => "  -l, --length=BITS     how long the digest is, a multiple of 8 up to 512\n",
        _ => "",
    };
    format!(
        "Usage: {tool} [OPTION]... [FILE]...
Print or check {what} digests. With no FILE, or when FILE is -, read standard input.

  -b, --binary          mark the names with * for binary
  -c, --check           read digests from the FILEs and check them
      --tag             write the digest's type and the name first
  -t, --text            mark the names with a space for text
  -z, --zero            end lines with NUL, and leave names as they are
{more}
With --check:
      --ignore-missing  pass over files that are not there
      --quiet           write no OK
      --status          write nothing, the status tells
      --strict          fail for lines that are no digests
  -w, --warn            warn of lines that are no digests

      --help     display this help and exit
      --version  output version information and exit
"
    )
}
