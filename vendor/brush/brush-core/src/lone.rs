//! A command that is one program with plain words: what a new shell would start for it, and what
//! it would give the program, without the shell.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::{pathsearch, rawbytes, sys, wellknownvars};

/// The words that begin something else than a command, besides those with other characters.
const KEYWORDS: [&str; 15] = [
    "case", "coproc", "do", "done", "elif", "else", "esac", "fi", "for", "function", "if", "in",
    "select", "then", "time",
];

/// Those that do so too, and have a condition behind them.
const CONDITIONS: [&str; 2] = ["until", "while"];

/// The variables whose value in the environment has a shell do something, or that it hands on with
/// a value of its own. All that start with `BASH` are such ones too.
const HEEDED: [&str; 17] = [
    "COMP_WORDBREAKS",
    "EPOCHREALTIME",
    "EPOCHSECONDS",
    "GLOBIGNORE",
    "HISTCMD",
    "IFS",
    "LINENO",
    "OPTERR",
    "OPTIND",
    "POSIXLY_CORRECT",
    "PPID",
    "PS4",
    "RANDOM",
    "SECONDS",
    "SHELLOPTS",
    "SRANDOM",
    "TIMEFORMAT",
];

/// The level that a shell isn't to reach.
const MOST_LEVELS: i32 = 999;

/// A command that is one program with plain words.
#[derive(Debug, Eq, PartialEq)]
pub struct Lone {
    /// The program's name and its arguments.
    pub words: Vec<String>,
    /// The command as it was written, with one blank between two words.
    pub text: String,
}

impl Lone {
    /// Reads a command. Returns `None` unless it's certain that it is nothing but a program with
    /// words that mean themselves.
    ///
    /// # Arguments
    ///
    /// * `command` - The command.
    #[must_use]
    pub fn read(command: &str) -> Option<Self> {
        let mut rest = command
            .trim_start_matches([' ', '\t'])
            .trim_end_matches([' ', '\t', '\n']);
        let mut words = vec![];
        let mut text = String::with_capacity(rest.len());
        while !rest.is_empty() {
            let (word, len) = first_word(rest)?;
            let (written, behind) = rest.split_at_checked(len)?;
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(written);
            words.push(word);
            rest = behind.trim_start_matches([' ', '\t']);
        }
        let name = words.first()?;
        let is_program = !name.is_empty()
            && !name.contains('=')
            && !KEYWORDS.contains(&name.as_str())
            && !CONDITIONS.contains(&name.as_str());
        is_program.then_some(Self { words, text })
    }
}

/// Returns the first of some words, and how long it is as it's written; nothing if it may have
/// another meaning than its text.
///
/// # Arguments
///
/// * `text` - The words, of which the first begins at once.
fn first_word(text: &str) -> Option<(String, usize)> {
    let mut word = String::new();
    let mut characters = text.char_indices();
    while let Some((at, character)) = characters.next() {
        match character {
            ' ' | '\t' => return Some((word, at)),
            '\'' | '"' => loop {
                match characters.next()?.1 {
                    end if end == character => break,
                    '$' | '`' | '\\' if character == '"' => return None,
                    inner => word.push(inner),
                }
            },
            '_' | '.' | '/' | '=' | ':' | ',' | '@' | '%' | '+' | '-' => word.push(character),
            _ if character.is_alphanumeric() => word.push(character),
            _ => return None,
        }
    }
    Some((word, text.len()))
}

/// Finds the program that a new shell starts for a name, as the shell names it.
///
/// # Arguments
///
/// * `name` - The name.
/// * `dir` - The working directory.
#[must_use]
pub fn find(name: &str, dir: &Path) -> Option<PathBuf> {
    let name = rawbytes::to_os(name);
    if name.as_encoded_bytes().contains(&b'/') {
        return Some(name.into_owned().into());
    }
    let dirs = std::env::var_os("PATH")?;
    // The shell takes a `~` in there for a home directory.
    if dirs.is_empty() || dirs.as_encoded_bytes().contains(&b'~') {
        return None;
    }
    pathsearch::resolve_command(dir, sys::fs::split_paths(&dirs), &name)
}

/// Returns the environment that a new shell gives a program that is all it runs, as `execve`
/// takes it; nothing if only the shell can tell.
///
/// # Arguments
///
/// * `variables` - The shell's own environment.
/// * `program` - The program, as [`find`] names it.
/// * `dir` - The working directory.
pub fn environment(
    variables: impl IntoIterator<Item = (OsString, OsString)>,
    program: &Path,
    dir: &Path,
) -> Option<Vec<OsString>> {
    let mut given = vec![];
    let mut level = OsString::new();
    let mut name_of_dir = None;
    for (name, value) in variables {
        match name.to_str()? {
            "PS1" | "PS2" | "_" => {}
            "SHLVL" => level = value,
            "PWD" => name_of_dir = sys::fs::same_dir_by_name(Path::new(&value), dir),
            "OLDPWD" if value.is_empty() || !dir.join(&value).is_dir() => {}
            name if name.starts_with("BASH") || HEEDED.contains(&name) => return None,
            _ => given.push((name, value)),
        }
    }
    let level = wellknownvars::number(level.to_str()?);
    if level >= MOST_LEVELS {
        return None;
    }
    let dir = name_of_dir.unwrap_or_else(|| dir.to_owned());
    given.push(("PWD".into(), dir.into_os_string()));
    given.sort_unstable();
    let is_once = given.is_sorted_by(|one, next| one.0 < next.0);
    given.push(("SHLVL".into(), level.max(0).to_string().into()));
    given.push(("_".into(), program.as_os_str().to_owned()));
    is_once.then(|| given.into_iter().map(entry).collect())
}

/// Returns a variable as a program gets it.
///
/// # Arguments
///
/// * `variable` - Its name and its value.
fn entry(variable: (OsString, OsString)) -> OsString {
    let (mut name, value) = variable;
    name.push(OsStr::new("="));
    name.push(value);
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_words_are_read() {
        for command in [
            "",
            "  ",
            "a;b",
            "a\nb",
            "a $x",
            "a \"$x\"",
            "a \"`x`\"",
            "a \"\\x\"",
            "a \\x",
            "a *",
            "a ~",
            "a {b,c}",
            "a #b",
            "a !b",
            "a >b",
            "a &",
            "a [b]",
            "a 'b",
            "a \"b",
            "x=1",
            "x=1 a",
            "'' a",
            "if",
            "while",
            "time a",
            "a\rb",
        ] {
            assert_eq!(Lone::read(command), None, "{command:?}");
        }
    }

    #[test]
    fn words_mean_themselves() {
        let read = Lone::read("\t /bin/a  'b  $c'\t\"d e\"f'' --g=h ü '' \n").unwrap();
        assert_eq!(read.words, ["/bin/a", "b  $c", "d ef", "--g=h", "ü", ""]);
        assert_eq!(read.text, "/bin/a 'b  $c' \"d e\"f'' --g=h ü ''");
    }

    /// Returns what a program gets in `/`.
    ///
    /// # Arguments
    ///
    /// * `given` - The variables of the shell's own environment.
    fn environment_of(given: &[(&str, &str)]) -> Option<Vec<OsString>> {
        let given = given
            .iter()
            .map(|&(name, value)| (name.into(), value.into()));
        environment(given, Path::new("/bin/a"), Path::new("/"))
    }

    #[test]
    fn a_program_gets_what_a_shell_hands_on() {
        assert_eq!(
            environment_of(&[
                ("b", "1"),
                ("_", "x"),
                ("PS1", "x"),
                ("a-b", ""),
                ("SHLVL", "3")
            ])
            .unwrap(),
            ["PWD=/", "SHLVL=3", "_=/bin/a", "a-b=", "b=1"]
        );
        for (level, handed_on) in [
            ("", "0"),
            ("-4", "0"),
            ("x", "0"),
            (" 7", "7"),
            ("998", "998"),
        ] {
            assert_eq!(
                environment_of(&[("SHLVL", level)]).unwrap(),
                ["PWD=/", &std::format!("SHLVL={handed_on}"), "_=/bin/a"],
                "{level:?}"
            );
        }
    }

    #[test]
    fn what_takes_a_shell_is_left_to_it() {
        for given in [
            [("SHLVL", "999"), ("a", "")],
            [("BASH_ENV", "x"), ("a", "")],
            [("IFS", ":"), ("a", "")],
            [("a", "1"), ("a", "2")],
        ] {
            assert_eq!(environment_of(&given), None, "{given:?}");
        }
    }
}
