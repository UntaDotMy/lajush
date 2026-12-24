//! What `fd --color` and `fd --hyperlink` put around names: `$LS_COLORS` as the lscolors crate (MIT or Apache-2.0) reads it, which differs from what `ls` makes of it.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::Metadata;
use std::path::Path;

/// The colours that hold where no `$LS_COLORS` does: those of fd, over what each kind has in any case.
const KINDS: &str = "ex=01;32:sg=30;43:su=37;41:di=01;34:st=37;44:ow=34;42:tw=30;42:ln=01;36:bd=01;33:cd=01;33:do=01;35:pi=33:so=01;35";
const NAMES: &str = include_str!("colors.txt");

/// The kinds of files that `$LS_COLORS` has names for.
const PARTS: [&str; 24] = [
    "no", "fi", "di", "ln", "pi", "so", "do", "bd", "cd", "or", "su", "sg", "st", "ow", "tw", "ex", "mi", "ca", "mh", "lc", "rc", "ec",
    "rs", "cl",
];

/// The colours of names.
pub(super) struct Colors {
    parts: HashMap<String, String>,
    /// Whether a file with no colour of its own gets that of everything.
    falls_back: bool,
    /// The colour of names that end in some way, the last that fits first.
    endings: Vec<Ending>,
}

/// The colour of names that end in some way.
struct Ending {
    text: String,
    codes: Option<String>,
    /// Whether capital and small letters differ, as where the list has both with colours of their own.
    is_exact: bool,
}

impl Colors {
    /// @param list: `$LS_COLORS`, if there is one.
    pub(super) fn new(list: Option<&str>) -> Self {
        let mut colors = Self { parts: HashMap::new(), falls_back: true, endings: Vec::new() };
        for entry in KINDS.split(':').chain(list.unwrap_or(NAMES).split(':')) {
            let mut words = entry.split('=');
            let (Some(name), Some(codes)) = (words.next(), words.next()) else { continue };
            let codes = codes_of(codes);
            if let Some(text) = name.strip_prefix('*') {
                colors.endings.push(Ending { text: text.to_owned(), codes, is_exact: false });
            } else if PARTS.contains(&name) {
                colors.falls_back &= name != "fi" || codes.is_some();
                match codes {
                    Some(codes) => colors.parts.insert(name.to_owned(), codes),
                    None => colors.parts.remove(name),
                };
            }
        }
        colors.endings.reverse();
        let (mut exact, mut any) = (HashMap::new(), HashMap::new());
        for ending in &colors.endings {
            exact.entry(&ending.text).or_insert(&ending.codes);
            any.entry(ending.text.to_ascii_lowercase()).or_insert(&ending.codes);
        }
        let differ: HashSet<String> = exact
            .into_iter()
            .map(|(text, codes)| (text.to_ascii_lowercase(), codes))
            .filter(|(text, codes)| any[text] != *codes)
            .map(|(text, _)| text)
            .collect();
        for ending in &mut colors.endings {
            ending.is_exact = differ.contains(&ending.text.to_ascii_lowercase());
        }
        colors
    }

    /// @param part: a kind of file. @returns its colour, or that of what it is a kind of.
    fn part(&self, part: &str) -> Option<&str> {
        let wider = match part {
            "su" | "sg" | "ex" | "mh" => "fi",
            "tw" | "ow" | "st" => "di",
            "or" => "ln",
            "mi" => "or",
            _ => part,
        };
        let own = self.parts.get(part).or_else(|| self.parts.get(wider));
        own.or_else(|| self.parts.get("no").filter(|_| part != "fi" || self.falls_back)).map(String::as_str)
    }

    /// The colour of folders, which what is before a name and the `/` behind it have too.
    pub(super) fn folder(&self) -> Option<&str> {
        self.part("di")
    }

    /// The colour of a file. @param path: the file. @param data: what the file system says of it.
    pub(super) fn of(&self, path: &Path, data: Option<&Metadata>) -> Option<&str> {
        let part = data.map_or("fi", |data| self.part_of(path, data));
        if part == "fi" {
            let name = path.file_name()?.to_str()?;
            if let Some(ending) = self.endings.iter().find(|ending| ending.fits(name))
                && let Some(codes) = &ending.codes
            {
                return Some(codes);
            }
        }
        self.part(part)
    }

    /// What kind of file it is, of those that have a colour. @param path: the file. @param data: what the file system says of it.
    fn part_of(&self, path: &Path, data: &Metadata) -> &'static str {
        let kind = data.file_type();
        if kind.is_symlink() {
            return if self.parts.contains_key("or") && !path.exists() { "or" } else { "ln" };
        }
        let (mode, names) = mode_and_names(data);
        // @param part: a kind. @param bits: what the mode of such a file has.
        let has = |part: &str, bits: u32| mode & bits == bits && self.parts.contains_key(part);
        if kind.is_dir() {
            return ["tw", "ow", "st"]
                .into_iter()
                .zip([0o1002, 0o2, 0o1000])
                .find(|(part, bits)| has(part, *bits))
                .map_or("di", |(part, _)| part);
        }
        if kind.is_file() {
            return if has("su", 0o4000) {
                "su"
            } else if has("sg", 0o2000) {
                "sg"
            } else if mode & 0o111 != 0 && has("ex", 0) {
                "ex"
            } else if names > 1 && has("mh", 0) {
                "mh"
            } else {
                "fi"
            };
        }
        special(kind)
    }
}

impl Ending {
    /// @param name: that of a file.
    fn fits(&self, name: &str) -> bool {
        let Some(at) = name.len().checked_sub(self.text.len()) else { return false };
        let end = &name.as_bytes()[at..];
        end == self.text.as_bytes() || !self.is_exact && end.eq_ignore_ascii_case(self.text.as_bytes())
    }
}

/// What a file that is neither one of text nor a folder nor a link is. @param kind: its kind.
#[cfg(unix)]
fn special(kind: std::fs::FileType) -> &'static str {
    use std::os::unix::fs::FileTypeExt;
    if kind.is_fifo() {
        "pi"
    } else if kind.is_socket() {
        "so"
    } else if kind.is_block_device() {
        "bd"
    } else {
        "cd"
    }
}

/// Windows has no such files. @param _kind: its kind.
#[cfg(not(unix))]
fn special(_kind: std::fs::FileType) -> &'static str {
    "mi"
}

/// The mode of a file, and how many names it has. @param data: what the file system says of it.
#[cfg(unix)]
fn mode_and_names(data: &Metadata) -> (u32, u64) {
    use std::os::unix::fs::MetadataExt;
    (data.mode(), data.nlink())
}

/// Windows has no modes, and fd does not ask it for the names. @param _data: what the file system says of it.
#[cfg(not(unix))]
fn mode_and_names(_data: &Metadata) -> (u32, u64) {
    (0, 1)
}

/// Codes for a terminal as fd writes them: styles first and in order, then what is behind the text, then its own colour. @param list: codes as `$LS_COLORS` gives them.
fn codes_of(list: &str) -> Option<String> {
    if ["", "0", "00"].contains(&list) {
        return None;
    }
    let mut codes = list.split(';').map(|code| code.parse::<u8>().ok()).collect::<Option<Vec<_>>>()?.into_iter();
    let mut styles = [false; 10];
    let (mut before, mut behind) = (None, None);
    while let Some(code) = codes.next() {
        match code {
            0 => styles = [false; 10],
            1..=9 => styles[usize::from(code)] = true,
            22 => (styles[1], styles[2]) = (false, false),
            25 => (styles[5], styles[6]) = (false, false),
            23 | 24 | 27..=29 => styles[usize::from(code - 20)] = false,
            30..=37 => before = Some(code.to_string()),
            39 => before = None,
            40..=47 => behind = Some(code.to_string()),
            49 => behind = None,
            38 | 48 | 58 => {
                let color = match (codes.next(), codes.next()) {
                    (Some(5), Some(color)) => format!("{code};5;{color}"),
                    (Some(2), Some(red)) => match (codes.next(), codes.next()) {
                        (Some(green), Some(blue)) => format!("{code};2;{red};{green};{blue}"),
                        _ => break,
                    },
                    _ => break,
                };
                match code {
                    38 => before = Some(color),
                    48 => behind = Some(color),
                    _ => {}
                }
            }
            90..=97 => before = Some(format!("38;5;{}", code - 82)),
            100..=107 => behind = Some(format!("48;5;{}", code - 92)),
            _ => {}
        }
    }
    styles[5] |= styles[6];
    styles[6] = false;
    let styles = (1..10).filter(|&style| styles[style]).map(|style| style.to_string());
    Some(styles.chain(behind).chain(before).collect::<Vec<_>>().join(";"))
}

/// Text in a colour. @param out: gets it. @param text: the text. @param codes: the colour, if any.
pub(super) fn paint(out: &mut String, text: &str, codes: Option<&str>) {
    match codes.filter(|codes| !codes.is_empty()) {
        Some(codes) => _ = write!(out, "\x1b[{codes}m{text}\x1b[0m"),
        None => out.push_str(text),
    }
}

/// A name without what would steer a terminal. @param name: the name.
pub(super) fn harmless(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        let hides = matches!(c, '\u{ad}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}');
        let code = u32::from(c);
        _ = match c {
            '\t' => out.write_char(c),
            _ if !c.is_control() && !hides => out.write_char(c),
            _ if code <= 0xff => write!(out, "\\x{code:02X}"),
            _ => write!(out, "\\u{{{code:04X}}}"),
        };
    }
    out
}

/// The address of a file for a link. @param path: the whole path.
pub(super) fn address(path: &[u8]) -> String {
    let host = if cfg!(windows) { "/".into() } else { String::from_utf8(crate::ls::host()).unwrap_or_default() };
    let mut out = format!("file://{host}");
    for &byte in path {
        if byte.is_ascii_alphanumeric() || b"/:-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Colors, codes_of, harmless};
    use std::path::Path;

    #[test]
    fn codes_are_written_in_order() {
        for (list, codes) in [
            ("01;34", Some("1;34")),
            ("38;5;16;48;5;203;4;1", Some("1;4;48;5;203;38;5;16")),
            ("6;91;103", Some("5;48;5;11;38;5;9")),
            ("1;3;22;38;2;1;2;3", Some("3;38;2;1;2;3")),
            ("1;38;5", Some("1")),
            ("39", Some("")),
            ("0", None),
            ("1;x", None),
        ] {
            assert_eq!(codes_of(list).as_deref(), codes, "{list}");
        }
    }

    #[test]
    fn the_last_ending_that_fits_counts() {
        // @param list: `$LS_COLORS`. @param name: that of a file.
        let of = |list: &str, name: &str| Colors::new(Some(list)).of(Path::new(name), None).map(str::to_owned);
        assert_eq!(of("*.gz=31:*.tar.gz=32", "a.TAR.gz").as_deref(), Some("32"));
        assert_eq!(of("*.tar.gz=32:*.gz=31", "a.tar.gz").as_deref(), Some("31"));
        assert_eq!(of("*.a=31:*.A=32", "x.a").as_deref(), Some("31"));
        assert_eq!(of("*.a=31:*.A=31", "x.A").as_deref(), Some("31"));
        assert_eq!(of("no=33:*.a=0", "x.a").as_deref(), Some("33"));
        assert_eq!(of("no=33:fi=0", "x.a"), None);
        assert_eq!(Colors::new(None).of(Path::new("d/Makefile"), None), Some("38;5;149"));
    }

    #[test]
    fn a_terminal_gets_no_codes_of_names() {
        assert_eq!(harmless("a\tb\x1b[1m\u{202e}\u{e9}"), "a\tb\\x1B[1m\\u{202E}\u{e9}");
    }
}
