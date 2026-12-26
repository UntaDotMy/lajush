//! In-process `uname`, `arch` and `nproc`, after GNU coreutils 9.12.
//! On Windows `uname` answers as Git Bash does (`MINGW64_NT-10.0-26100`, with `-ARM64` on such a machine, and `Msys`), which scripts look for to tell Windows apart; the release is that of Windows.

use std::io::Write;

use brush_core::commands::CommandArg;

use crate::builtin_io::{gnu_quote, os_error_text};
use crate::getopt::{Item, Spec, scan};
use crate::tool::{Io, tool};

const UNAME: Spec = Spec {
    flags: "asnrvmpio",
    valued: "",
    long: &[
        ("all", false),
        ("kernel-name", false),
        ("sysname", false),
        ("nodename", false),
        ("kernel-release", false),
        ("release", false),
        ("kernel-version", false),
        ("machine", false),
        ("processor", false),
        ("hardware-platform", false),
        ("operating-system", false),
        ("help", false),
        ("version", false),
    ],
    optional: &[],
};
const UNAME_USAGE: &str = "\
Usage: uname [OPTION]...
Print what the system is; without an option, the name of its kernel.

  -a, --all                all of it, in this order, but -p and -i if unknown
  -s, --kernel-name        the name of the kernel
  -n, --nodename           the machine's name on the network
  -r, --kernel-release     the release of the kernel
  -v, --kernel-version     its version
  -m, --machine            the kind of machine
  -p, --processor          the kind of processor
  -i, --hardware-platform  the hardware
  -o, --operating-system   the operating system
      --help               show this help
      --version            show the version
";
const ARCH: Spec = Spec { flags: "", valued: "", long: &[("help", false), ("version", false)], optional: &[] };
const ARCH_USAGE: &str = "\
Usage: arch [OPTION]...
Print the kind of machine, as `uname -m` does.

      --help     show this help
      --version  show the version
";
const NPROC: Spec =
    Spec { flags: "", valued: "", long: &[("all", false), ("ignore", true), ("help", false), ("version", false)], optional: &[] };
const NPROC_USAGE: &str = "\
Usage: nproc [OPTION]...
Print how many processors this process may use; OMP_NUM_THREADS and OMP_THREAD_LIMIT may lower or set it.

      --all       how many the machine has
      --ignore=N  leave out N of them, but not the last
      --help      show this help
      --version   show the version
";
/// What `uname` says of what it does not know.
const UNKNOWN: &str = "unknown";

/// What `uname` prints, in its order: kernel, node, release, version, machine, processor, hardware, operating system.
#[cfg(unix)]
fn facts() -> std::io::Result<[String; 8]> {
    // SAFETY: the call only fills in the names, which start as zeros.
    let names = unsafe {
        let mut names: libc::utsname = std::mem::zeroed();
        if libc::uname(&mut names) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        names
    };
    // @param field: a name, ended by a NUL.
    let text = |field: &[libc::c_char]| {
        let bytes: Vec<u8> = field.iter().flat_map(|c| c.to_ne_bytes()).take_while(|b| *b != 0).collect();
        brush_core::rawbytes::decode(&bytes)
    };
    let unknown = || UNKNOWN.to_owned();
    let system = "GNU/Linux".to_owned();
    Ok([
        text(&names.sysname),
        text(&names.nodename),
        text(&names.release),
        text(&names.version),
        text(&names.machine),
        unknown(),
        unknown(),
        system,
    ])
}

/// What `uname` prints, in its order: kernel, node, release, version, machine, processor, hardware, operating system.
#[cfg(windows)]
fn facts() -> std::io::Result<[String; 8]> {
    use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
    let mut of = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    // SAFETY: the structure says its size, and the call only fills it in.
    if unsafe { RtlGetVersion(&mut of) } != 0 {
        return Err(std::io::ErrorKind::Unsupported.into());
    }
    let (major, minor, build) = (of.dwMajorVersion, of.dwMinorVersion, of.dwBuildNumber);
    let node = std::env::var("COMPUTERNAME").unwrap_or_else(|_| UNKNOWN.to_owned());
    let unknown = || UNKNOWN.to_owned();
    let kernel = format!("MINGW64_NT-{major}.{minor}-{build}{}", if is_arm() { "-ARM64" } else { "" });
    Ok([kernel, node, format!("{major}.{minor}.{build}"), format!("Build {build}"), machine(), unknown(), unknown(), "Msys".to_owned()])
}

/// Whether the machine itself is an ARM one, whatever this program was built for.
#[cfg(windows)]
fn is_arm() -> bool {
    use windows_sys::Win32::System::SystemInformation::IMAGE_FILE_MACHINE_ARM64;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, IsWow64Process2};
    let (mut program, mut machine) = (0, 0);
    // SAFETY: the handle always is this process, and both numbers live through the call.
    let is_told = unsafe { IsWow64Process2(GetCurrentProcess(), &raw mut program, &raw mut machine) } != 0;
    is_told && machine == IMAGE_FILE_MACHINE_ARM64
}

/// The kind of machine this program was built for.
#[cfg(windows)]
fn machine() -> String {
    std::env::consts::ARCH.to_owned()
}

/// Runs `uname`; returns its status. @param io: the command's streams. @param args: its arguments.
fn uname(io: &mut Io, args: &[&str]) -> u8 {
    let mut asked = [false; 8];
    let mut is_all = false;
    for item in scan(args, &UNAME) {
        let at = match item {
            Err(message) => return io.misused("uname", &message),
            Ok(Item::Operand(name)) => return io.misused("uname", &format!("extra operand {}", gnu_quote(&name))),
            Ok(Item::Long("help", _)) => return io.say(UNAME_USAGE),
            Ok(Item::Long("version", _)) => return io.say(concat!("uname (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(Item::Short('a', _) | Item::Long("all", _)) => {
                is_all = true;
                continue;
            }
            Ok(Item::Short(letter, _)) => "snrvmpio".find(letter),
            Ok(Item::Long(name, _)) => match name {
                "nodename" => Some(1),
                "kernel-release" | "release" => Some(2),
                "kernel-version" => Some(3),
                "machine" => Some(4),
                "processor" => Some(5),
                "hardware-platform" => Some(6),
                "operating-system" => Some(7),
                _ => Some(0),
            },
        };
        at.into_iter().for_each(|at| asked[at] = true);
    }
    let facts = match facts() {
        Ok(facts) => facts,
        Err(e) => {
            io.complain("uname", &format!("cannot get system name: {}", os_error_text(&e)));
            return 1;
        }
    };
    asked[0] |= !is_all && asked == [false; 8];
    let shown = facts.iter().enumerate().filter(|(at, fact)| if is_all { ![5, 6].contains(at) || *fact != UNKNOWN } else { asked[*at] });
    let shown: Vec<&str> = shown.map(|(_, fact)| fact.as_str()).collect();
    let _ = writeln!(io.out, "{}", shown.join(" "));
    0
}
tool!(Uname, "uname", "print what the system is", uname, asks_the_distribution);

/// Whether an answer has the kind of processor or of hardware, for which each distribution has built its `uname` to say what it likes. @param args: the arguments.
fn asks_the_distribution(args: &[CommandArg]) -> bool {
    let args: Vec<String> = args.iter().map(ToString::to_string).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    scan(&args, &UNAME)
        .iter()
        .any(|item| matches!(item, Ok(Item::Short('a' | 'p' | 'i', _) | Item::Long("all" | "processor" | "hardware-platform", _))))
}

/// Runs `arch`; returns its status. @param io: the command's streams. @param args: its arguments.
fn arch(io: &mut Io, args: &[&str]) -> u8 {
    match scan(args, &ARCH).into_iter().next() {
        None => uname(io, &["-m"]),
        Some(Err(message)) => io.misused("arch", &message),
        Some(Ok(Item::Operand(name))) => io.misused("arch", &format!("extra operand {}", gnu_quote(&name))),
        Some(Ok(Item::Long("help", _))) => io.say(ARCH_USAGE),
        Some(Ok(_)) => io.say(concat!("arch (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
    }
}
tool!(Arch, "arch", "print the kind of machine", arch);

/// The number that starts an OpenMP variable, which may be a list: more than 0, else there is none. @param value: the variable's.
fn threads(value: Option<String>) -> Option<usize> {
    let value = value?;
    let text = value.trim_start_matches([' ', '\t', '\n', '\u{b}', '\u{c}', '\r']);
    let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let after = text[digits..].trim_start_matches([' ', '\t', '\n', '\u{b}', '\u{c}', '\r']);
    let count = if digits > 0 { text[..digits].parse().unwrap_or(usize::MAX) } else { 0 };
    (count > 0 && (after.is_empty() || after.starts_with(','))).then_some(count)
}

/// Runs `nproc`; returns its status. @param io: the command's streams. @param args: its arguments.
fn nproc(io: &mut Io, args: &[&str]) -> u8 {
    let (mut is_all, mut left_out) = (false, 0);
    for item in scan(args, &NPROC) {
        match item {
            Err(message) => return io.misused("nproc", &message),
            Ok(Item::Operand(name)) => return io.misused("nproc", &format!("extra operand {}", gnu_quote(&name))),
            Ok(Item::Long("help", _)) => return io.say(NPROC_USAGE),
            Ok(Item::Long("version", _)) => return io.say(concat!("nproc (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(Item::Long("ignore", value)) => {
                let value = value.unwrap_or_default();
                let digits = value.trim_start().strip_prefix('+').unwrap_or_else(|| value.trim_start());
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    io.complain("nproc", &format!("invalid number: {}", gnu_quote(&value)));
                    return 1;
                }
                left_out = digits.parse().unwrap_or(usize::MAX);
            }
            Ok(_) => is_all = true,
        }
    }
    let count = if is_all {
        installed()
    } else {
        let limit = threads(io.env("OMP_THREAD_LIMIT")).unwrap_or(usize::MAX);
        let usable = || std::thread::available_parallelism().map_or(1, usize::from);
        threads(io.env("OMP_NUM_THREADS")).unwrap_or_else(usable).min(limit)
    };
    let _ = writeln!(io.out, "{}", count.saturating_sub(left_out).max(1));
    0
}
tool!(Nproc, "nproc", "print how many processors there are", nproc);

/// How many processors the machine has, whether this process may use them or not.
#[cfg(unix)]
fn installed() -> usize {
    let listed = std::fs::read_to_string("/sys/devices/system/cpu/possible").ok().and_then(|text| in_ranges(&text));
    listed.unwrap_or_else(|| {
        // SAFETY: sysconf only reads a number.
        let count = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_CONF) };
        usize::try_from(count).unwrap_or(1).max(1)
    })
}

/// How many numbers a list such as `0-3,8` has, or none if it is no such list. @param text: the list.
#[cfg(unix)]
fn in_ranges(text: &str) -> Option<usize> {
    text.trim().split(',').try_fold(0_usize, |count, range| {
        let (first, last) = range.split_once('-').unwrap_or((range, range));
        let (first, last) = (first.parse::<usize>().ok()?, last.parse::<usize>().ok()?);
        count.checked_add(last.checked_sub(first)?.checked_add(1)?)
    })
}

/// How many processors the machine has.
#[cfg(windows)]
fn installed() -> usize {
    use windows_sys::Win32::System::Threading::{ALL_PROCESSOR_GROUPS, GetMaximumProcessorCount};
    // SAFETY: the call only reads a number.
    let count = unsafe { GetMaximumProcessorCount(ALL_PROCESSOR_GROUPS) };
    usize::try_from(count).unwrap_or(1).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn processors_are_counted_from_the_systems_list() {
        let lists = [("0-3\n", Some(4)), ("0", Some(1)), ("0-3,8,10-11\n", Some(7)), ("", None), ("3-1", None), ("a", None)];
        for (list, count) in lists {
            assert_eq!(in_ranges(list), count, "{list:?}");
        }
    }

    #[test]
    fn openmp_counts_are_read_as_gnu_does() {
        let cases = [
            ("4", Some(4)),
            (" 3 , 2", Some(3)),
            ("0", None),
            ("2x", None),
            ("-2", None),
            ("", None),
            ("99999999999999999999999", Some(usize::MAX)),
        ];
        for (value, expected) in cases {
            assert_eq!(threads(Some(value.to_owned())), expected, "{value}");
        }
        assert_eq!(threads(None), None);
    }
}
