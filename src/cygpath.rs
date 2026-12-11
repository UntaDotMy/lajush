//! `cygpath`: converts paths between the forms Git Bash uses (`/c/dir/f`),
//! Windows uses (`C:\dir\f`) and mixed (`C:/dir/f`), as MSYS2's `cygpath`
//! does for drive paths. `-a` makes them absolute against the shell's
//! folder; `-p` converts a path list (`:` in Unix form, `;` in Windows
//! form). Paths outside a drive (`/tmp`) keep their text.

use std::io::Write;
use std::path::Path;

use crate::builtin_io::BROKEN_PIPE_STATUS;
use crate::tool::{Io, broken_pipe, tool};

tool!(Cygpath, "cygpath", "convert Unix and Windows forms of paths", run);

#[derive(Clone, Copy, PartialEq)]
enum Form {
    Unix,
    Windows,
    Mixed,
}

const USAGE: &str = "Usage: cygpath (-u|-w|-m) [-a] [-p] NAME...\n";

fn run(io: &mut Io, args: &[&str]) -> u8 {
    let mut form = None;
    let (mut absolute, mut list) = (false, false);
    let mut names = Vec::new();
    let mut options_end = false;
    for &a in args {
        if options_end || !a.starts_with('-') || a == "-" {
            names.push(a);
            continue;
        }
        match a {
            "--" => options_end = true,
            "--unix" => form = Some(Form::Unix),
            "--windows" => form = Some(Form::Windows),
            "--mixed" => form = Some(Form::Mixed),
            "--absolute" => absolute = true,
            "--path" => list = true,
            _ if !a.starts_with("--") => {
                for c in a[1..].chars() {
                    match c {
                        'u' => form = Some(Form::Unix),
                        'w' => form = Some(Form::Windows),
                        'm' => form = Some(Form::Mixed),
                        'a' => absolute = true,
                        'p' => list = true,
                        'l' | 'f' => {}
                        _ => {
                            io.complain("cygpath", &format!("unknown option -- {c}"));
                            let _ = io.err.write_all(USAGE.as_bytes());
                            return 1;
                        }
                    }
                }
            }
            _ => {
                io.complain("cygpath", &format!("unrecognized option '{a}'"));
                let _ = io.err.write_all(USAGE.as_bytes());
                return 1;
            }
        }
    }
    let Some(form) = form else {
        let _ = io.err.write_all(USAGE.as_bytes());
        return 1;
    };
    if names.is_empty() {
        let _ = io.err.write_all(USAGE.as_bytes());
        return 1;
    }
    for name in names {
        let text = if list {
            let (from_sep, to_sep) = if name.contains(';') || form == Form::Unix { (';', ':') } else { (':', ';') };
            let parts: Vec<String> = split_list(name, from_sep).iter().map(|p| convert(io, p, form, absolute)).collect();
            parts.join(&to_sep.to_string())
        } else {
            convert(io, name, form, absolute)
        };
        if let Err(e) = writeln!(io.out, "{text}") {
            return if broken_pipe(&e) { BROKEN_PIPE_STATUS } else { 1 };
        }
    }
    0
}

/// Splits a path list; in a `:` list a drive's colon (`C:/x`) is not a
/// separator.
fn split_list(text: &str, sep: char) -> Vec<String> {
    if sep == ';' {
        return text.split(';').map(str::to_owned).collect();
    }
    let mut parts = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        let drive_colon = c == ':' && current.len() == 1 && chars.get(i + 1).is_some_and(|n| *n == '/' || *n == '\\');
        if c == sep && !drive_colon {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    parts.push(current);
    parts
}

fn convert(io: &Io, name: &str, form: Form, absolute: bool) -> String {
    let full;
    let name = if absolute && !is_absolute(name) {
        full = io.path(name).to_string_lossy().into_owned();
        full.as_str()
    } else {
        name
    };
    to_form(name, form)
}

fn is_absolute(name: &str) -> bool {
    name.starts_with('/') || name.starts_with('\\') || Path::new(name).is_absolute() || drive(name).is_some()
}

/// The drive letter of `C:`, `C:\…` or `C:/…`.
fn drive(name: &str) -> Option<char> {
    let mut chars = name.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    (chars.next() == Some(':') && matches!(chars.next(), None | Some('/' | '\\'))).then_some(letter)
}

/// The drive of `/c` or `/c/…`, with the rest of the path.
fn msys_drive(name: &str) -> Option<(char, &str)> {
    let rest = name.strip_prefix('/')?;
    let mut chars = rest.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    let after = &rest[1..];
    (after.is_empty() || after.starts_with('/')).then_some((letter, after))
}

fn to_form(name: &str, form: Form) -> String {
    match form {
        Form::Unix => {
            if let Some(letter) = drive(name) {
                let rest = name[2..].replace('\\', "/");
                return format!("/{}{rest}", letter.to_ascii_lowercase());
            }
            name.replace('\\', "/")
        }
        Form::Windows | Form::Mixed => {
            let mixed = if let Some((letter, rest)) = msys_drive(name) {
                let rest = if rest.is_empty() { "/" } else { rest };
                format!("{}:{rest}", letter.to_ascii_uppercase())
            } else {
                name.replace('\\', "/")
            };
            if form == Form::Windows { mixed.replace('/', "\\") } else { mixed }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Form, split_list, to_form};

    #[test]
    fn drive_paths_change_form() {
        assert_eq!(to_form("/c/Data/x", Form::Windows), r"C:\Data\x");
        assert_eq!(to_form(r"C:\Windows\System32", Form::Unix), "/c/Windows/System32");
        assert_eq!(to_form(r"C:\Windows", Form::Mixed), "C:/Windows");
        assert_eq!(to_form("C:/a/b", Form::Windows), r"C:\a\b");
        assert_eq!(to_form(r"D:\x y\z", Form::Unix), "/d/x y/z");
        assert_eq!(to_form("/d", Form::Windows), r"D:\");
        assert_eq!(to_form("rel/dir", Form::Windows), r"rel\dir");
        assert_eq!(to_form(r"rel\dir", Form::Unix), "rel/dir");
    }

    #[test]
    fn path_lists_split_on_their_separator() {
        assert_eq!(split_list("/c/a:/d/b", ':'), ["/c/a", "/d/b"]);
        assert_eq!(split_list("C:/a:D:/b", ':'), ["C:/a", "D:/b"]);
        assert_eq!(split_list(r"C:\a;D:\b", ';'), [r"C:\a", r"D:\b"]);
    }
}
