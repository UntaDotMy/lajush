//! Whether a command name runs as a program, the way GNU tools that `execvp`
//! a command (`timeout`, `find -exec`) find it: a path must exist and not be
//! a directory; a bare name must be a program on PATH or a built-in that
//! stands for one (lajush's tools, `echo`, `printf`, ...), never a shell-only
//! built-in such as `cd`.

use brush_core::Shell;
use brush_core::extensions::ShellExtensions;

use crate::builtin_io::{About, os_error_text};

/// The status for a command found but not runnable (a directory).
pub(crate) const CANNOT_INVOKE: u8 = 126;
/// The status for a command not found.
pub(crate) const NOT_FOUND: u8 = 127;

/// Shell built-ins that are not programs, so GNU's `execvp` does not find
/// them. (`echo`, `printf`, `test`, `[`, `true`, `false`, `kill` and `pwd`
/// are programs too.)
const SHELL_ONLY: &[&str] = &[
    ".",
    ":",
    "alias",
    "bg",
    "bind",
    "break",
    "builtin",
    "caller",
    "cd",
    "command",
    "compgen",
    "complete",
    "compopt",
    "continue",
    "declare",
    "dirs",
    "disown",
    "enable",
    "eval",
    "exec",
    "exit",
    "export",
    "fc",
    "fg",
    "getopts",
    "hash",
    "help",
    "history",
    "jobs",
    "let",
    "local",
    "logout",
    "mapfile",
    "popd",
    "pushd",
    "read",
    "readarray",
    "readonly",
    "return",
    "set",
    "shift",
    "shopt",
    "source",
    "suspend",
    "times",
    "trap",
    "type",
    "typeset",
    "ulimit",
    "umask",
    "unalias",
    "unset",
    "wait",
];

/// Whether a program is found: `Err` with GNU's status and reason when not.
/// @param shell: the shell; @param name: the program's.
pub(crate) fn findable<SE: ShellExtensions>(shell: &mut Shell<SE>, name: &str) -> Result<(), (u8, String)> {
    let missing = || (NOT_FOUND, "No such file or directory".to_owned());
    if name.is_empty() {
        return Err(missing());
    }
    if name.contains(crate::builtin_io::is_separator) {
        let path = shell.absolute_path(name);
        return match std::fs::metadata(&path).about(&path) {
            Ok(m) if m.is_dir() => Err((CANNOT_INVOKE, "Permission denied".to_owned())),
            Ok(_) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(missing()),
            Err(e) => Err((CANNOT_INVOKE, os_error_text(&e))),
        };
    }
    if [".", ".."].contains(&name) {
        return Err((CANNOT_INVOKE, "Permission denied".to_owned()));
    }
    let builtin = shell.builtins().get(name).is_some_and(|b| b.is_enabled());
    if builtin && !SHELL_ONLY.contains(&name) {
        return Ok(());
    }
    match shell.resolve_external_command(name) {
        Some(_) => Ok(()),
        None => Err(missing()),
    }
}
