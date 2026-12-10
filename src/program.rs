//! Whether a command name runs as a program, the way GNU tools that `execvp`
//! a command (`timeout`, `find -exec`) find it: a path must exist and not be
//! a directory; a bare name must be a program on PATH or a built-in that
//! stands for one (lajush's tools, `echo`, `printf`, ...), never a shell-only
//! built-in such as `cd`.

use brush_core::Shell;
use brush_core::extensions::ShellExtensions;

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

/// Whether `name` is found as a program: `Err` with GNU's status and reason
/// when not.
pub(crate) fn findable<SE: ShellExtensions>(shell: &mut Shell<SE>, name: &str) -> Result<(), (u8, &'static str)> {
    const MISSING: (u8, &str) = (NOT_FOUND, "No such file or directory");
    if name.is_empty() {
        return Err(MISSING);
    }
    if name.contains(['/', '\\']) {
        let text = brush_core::rawbytes::lossy(name).into_owned();
        return match std::fs::metadata(shell.absolute_path(&text)) {
            Ok(m) if m.is_dir() => Err((CANNOT_INVOKE, "Permission denied")),
            Ok(_) => Ok(()),
            Err(_) => Err(MISSING),
        };
    }
    let builtin = shell.builtins().get(name).is_some_and(|b| b.is_enabled());
    if builtin && !SHELL_ONLY.contains(&name) {
        return Ok(());
    }
    match shell.resolve_external_command(&brush_core::rawbytes::lossy(name)) {
        Some(_) => Ok(()),
        None => Err(MISSING),
    }
}
