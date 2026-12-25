//! The command line of the system's `tar`, told to pack and unpack with this program, which works on several parts of a file at the same time, instead of `gzip` and `bzip2`.

use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;

use crate::gzip::{BZIP2, GZIP, XZ, xz_threads};
use crate::tool::Io;

/// The letters that have nothing to do with a compression: those alone, and those with an operand.
const ALONE: &str = "cxtvpPmkhOSwWl";
const WITH_OPERAND: &str = "fCTXb";

/// The long options that have nothing to do with one either, in the same way; any other may have its operand behind a `=`, too.
const LONG_ALONE: [&str; 25] = [
    "--create",
    "--extract",
    "--get",
    "--list",
    "--verbose",
    "--dereference",
    "--hard-dereference",
    "--keep-old-files",
    "--overwrite",
    "--one-top-level",
    "--no-same-owner",
    "--same-owner",
    "--no-same-permissions",
    "--same-permissions",
    "--preserve-permissions",
    "--numeric-owner",
    "--absolute-names",
    "--exclude-vcs",
    "--exclude-vcs-ignores",
    "--wildcards",
    "--no-recursion",
    "--sparse",
    "--to-stdout",
    "--touch",
    "--totals",
];
const LONG_WITH_OPERAND: [&str; 12] = [
    "--file",
    "--directory",
    "--files-from",
    "--exclude",
    "--exclude-from",
    "--strip-components",
    "--transform",
    "--owner",
    "--group",
    "--mode",
    "--mtime",
    "--sort",
];

/// What a command line says of a compression, and the rest of it.
#[derive(Default)]
struct Line {
    /// `z`, `j` or `J`.
    codec: Option<char>,
    rest: Vec<String>,
    /// How many of those have to come first: letters without a dash, and their operands.
    first: usize,
    /// The archive, and whether it is made.
    file: Option<String>,
    is_made: bool,
}

impl Line {
    /// Notes a compression. @param letter: `tar`'s letter for it. @returns nothing if there is one already.
    fn packed(&mut self, letter: char) -> Option<()> {
        self.codec.replace(letter).is_none().then_some(())
    }

    /// Reads a command line. @param args: it. @returns nothing if something in it is unusual, and could have to do with a compression.
    fn read(args: &[&str]) -> Option<Self> {
        let mut line = Self::default();
        let mut owed = VecDeque::new();
        let mut ends = false;
        for (at, &arg) in args.iter().enumerate() {
            if let Some(letter) = owed.pop_front() {
                if letter == 'f' {
                    line.file = Some(arg.to_owned());
                }
                line.rest.push(arg.to_owned());
                continue;
            }
            let is_old = at == 0 && !arg.starts_with('-');
            if ends || arg == "-" || !(is_old || arg.starts_with('-')) {
                line.rest.push(arg.to_owned());
            } else if arg.starts_with("--") {
                match arg {
                    "--gzip" | "--gunzip" | "--ungzip" => line.packed('z')?,
                    "--bzip2" => line.packed('j')?,
                    "--xz" => line.packed('J')?,
                    _ => {
                        let (name, value) = arg.split_once('=').map_or((arg, None), |(name, value)| (name, Some(value)));
                        let has_operand = LONG_WITH_OPERAND.contains(&name);
                        ends = arg == "--";
                        (ends || has_operand || LONG_ALONE.contains(&name)).then_some(())?;
                        line.is_made |= name == "--create";
                        match value {
                            Some(value) if name == "--file" => line.file = Some(value.to_owned()),
                            None if has_operand => owed.push_back(if name == "--file" { 'f' } else { ' ' }),
                            _ => {}
                        }
                        line.rest.push(arg.to_owned());
                    }
                }
            } else {
                line.letters(arg, is_old, &mut owed)?;
                if is_old {
                    line.first = 1 + owed.len();
                }
            }
        }
        owed.is_empty().then_some(line)
    }

    /// Reads letters. @param arg: them. @param is_old: whether they stand without a dash, and their operands all behind them. @param owed: is given the letters whose operands come next.
    fn letters(&mut self, arg: &str, is_old: bool, owed: &mut VecDeque<char>) -> Option<()> {
        let mut kept = String::new();
        let mut left = arg.trim_start_matches('-').chars();
        while let Some(letter) = left.next() {
            match letter {
                'z' | 'j' | 'J' => {
                    self.packed(letter)?;
                    continue;
                }
                _ if ALONE.contains(letter) => self.is_made |= letter == 'c',
                _ if WITH_OPERAND.contains(letter) => {
                    if !is_old && !left.as_str().is_empty() {
                        if letter == 'f' {
                            self.file = Some(left.as_str().to_owned());
                        }
                        kept.push(letter);
                        kept.push_str(left.as_str());
                        break;
                    }
                    owed.push_back(letter);
                }
                _ => return None,
            }
            kept.push(letter);
        }
        match (kept.is_empty(), is_old) {
            (true, true) => return None,
            (true, false) => {}
            (false, true) => self.rest.push(kept),
            (false, false) => self.rest.push(format!("-{kept}")),
        }
        Some(())
    }
}

/// The compression that an archive has, by what it begins with. @param path: the archive.
fn sniffed(path: &Path) -> Option<char> {
    let mut begins = Vec::new();
    path.is_file().then_some(())?;
    std::fs::File::open(path).ok()?.take(6).read_to_end(&mut begins).ok()?;
    [(&GZIP, 'z'), (&BZIP2, 'j'), (&XZ, 'J')].into_iter().find(|(codec, _)| begins.starts_with(codec.magic)).map(|(_, letter)| letter)
}

/// The command line that has the system's `tar` pack and unpack faster. @param io: the command's streams. @param args: the command line. @returns nothing where it is to stay as it is: without a compression, or with anything unusual that could have to do with one.
pub(super) fn crewed(io: &Io, args: &[&str]) -> Option<Vec<String>> {
    let is_told = ["TAR_OPTIONS", "GZIP", "BZIP", "BZIP2", "XZ_DEFAULTS", "XZ_OPT"].iter().any(|name| io.env(name).is_some());
    if cfg!(windows) || is_told {
        return None;
    }
    let mut line = Line::read(args)?;
    let packed_by = match &line.file {
        _ if line.codec.is_some() || line.is_made => line.codec,
        file => file.as_ref().filter(|file| *file != "-").and_then(|file| sniffed(&io.path(file))),
    };
    let packer = match packed_by? {
        'J' if !line.is_made => format!("xz {}", xz_threads(6)?),
        letter => {
            let exe = crate::self_exe::path().ok()?;
            let exe = exe.to_str().filter(|exe| exe.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"/._+-".contains(&byte)))?;
            let before = crate::self_exe::before_arguments(Path::new(exe)).concat();
            format!(
                "{exe} {before} bash -c '{} \"$@\"' tar",
                ["gzip", "bzip2", "xz"][usize::from(letter != 'z') + usize::from(letter == 'J')]
            )
        }
    };
    line.rest.insert(line.first, format!("--use-compress-program={packer}"));
    Some(line.rest)
}

#[cfg(test)]
mod tests {
    use super::Line;

    /// What is left of a command line: its compression, the rest, how many come first, and the archive. @param args: it.
    fn read(args: &str) -> Option<(Option<char>, String, usize, Option<String>)> {
        let args: Vec<&str> = args.split(' ').collect();
        Line::read(&args).map(|line| (line.codec, line.rest.join(" "), line.first, line.file))
    }

    #[test]
    fn a_compression_is_taken_out_of_a_command_line() {
        // @param args: a command line. @param codec: its compression. @param rest: what stays. @param first: how many come first.
        let is = |args: &str, codec: char, rest: &str, first: usize| {
            assert_eq!(read(args), Some((Some(codec), rest.to_owned(), first, Some("a".to_owned()))), "{args}");
        };
        is("czf a d", 'z', "cf a d", 2);
        is("cvzfC a d e", 'z', "cvfC a d e", 3);
        is("-czf a d", 'z', "-cf a d", 0);
        is("-z -c -fa d", 'z', "-c -fa d", 0);
        is("-xj --file=a -C d", 'j', "-x --file=a -C d", 0);
        is("--create --xz --file a --exclude .git d", 'J', "--create --file a --exclude .git d", 0);
        is("-czf a -- -z --gzip", 'z', "-cf a -- -z --gzip", 0);
        assert_eq!(read("xf a d"), Some((None, "xf a d".to_owned(), 2, Some("a".to_owned()))));
    }

    #[test]
    fn what_is_unusual_is_left_alone() {
        for args in
            ["czjf a d", "z -cf a d", "-czaf a d", "-I gzip -cf a d", "--use-compress-program=x -cf a d", "--gz -cf a", "-czf", "-zZf a"]
        {
            assert_eq!(read(args), None, "{args}");
        }
    }
}
