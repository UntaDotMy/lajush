//! Bundled GNU coreutils (uutils) that ship inside the lajush binary.
//!
//! uutils write to the process's own standard streams, so each one runs as a
//! child process, busybox-style: `lajush <name> <args>`. That way shell
//! redirections, pipes and the shell's working directory apply to it exactly
//! as they do to any external program. This form is internal, not part of the
//! documented CLI.
//!
//! The name goes in argv\[1\], not argv\[0\], because Windows cannot set a
//! child's argv\[0\]; uutils is told to read its name from argv\[1\] so its
//! messages say `ls:`, not `lajush.exe:`.
//!
//! The shim builtin follows brush-shell's
//! `src/bundled.rs`, used under its MIT license:
//!
//! ```text
//! MIT License
//!
//! Copyright (c) 2024 reuben olinsky
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy
//! of this software and associated documentation files (the "Software"), to deal
//! in the Software without restriction, including without limitation the rights
//! to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
//! copies of the Software, and to permit persons to whom the Software is
//! furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in all
//! copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
//! SOFTWARE.
//! ```

use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::{self, CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::{ExecutionExitCode, ExecutionResult};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write;
use std::sync::OnceLock;

/// Bundled names that stay with the Windows program of the same name: their
/// output is compatible enough, and agents rarely need the GNU form.
pub const NATIVE_NAMES: &[&str] = &["hostname", "whoami", "more"];

type BundledFn = fn(Vec<OsString>) -> i32;

/// All bundled commands, keyed by name.
pub fn registry() -> &'static HashMap<String, BundledFn> {
    static REGISTRY: OnceLock<HashMap<String, BundledFn>> = OnceLock::new();
    REGISTRY.get_or_init(brush_coreutils_builtins::bundled_commands)
}

/// Bundled names the shell should take over (all but [`NATIVE_NAMES`]).
pub fn shim_names() -> impl Iterator<Item = &'static String> {
    registry().keys().filter(|n| !NATIVE_NAMES.contains(&n.as_str()))
}

/// Whether [`dispatch`] runs `name` as a bundled command.
pub fn is_bundled(name: &str) -> bool {
    !crate::SUBCOMMANDS.contains(&name) && registry().contains_key(name)
}

/// If the first of `args` (argv without argv\[0\]) names a bundled command and
/// is not one of [`crate::SUBCOMMANDS`], runs it with `args` as its argv and
/// returns its exit code; otherwise returns `None`.
pub fn dispatch(args: &[OsString]) -> Option<i32> {
    let name = args.first()?.to_str()?;
    if !is_bundled(name) {
        return None;
    }
    let func = registry().get(name)?;
    // Must run before the command first asks uucore for its name (it is cached).
    uucore::set_utility_is_second_arg();
    if name == "cp" && args.iter().any(|a| a.eq_ignore_ascii_case("NUL")) {
        return Some(cp_with_null(*func, args));
    }
    Some(func(args.to_vec()))
}

/// Runs `cp` with each `NUL` source operand (what `/dev/null` reaches a
/// started program as) taken by an empty file named `null` in a temporary
/// folder of its own, removed afterwards: Windows cannot copy from its null
/// device. A `NUL` destination is left alone: copying into it works.
fn cp_with_null(func: BundledFn, args: &[OsString]) -> i32 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("lajush-null-{}-{n}", std::process::id()));
    let empty = dir.join("null");
    if let Err(e) = std::fs::create_dir(&dir).and_then(|()| std::fs::File::create(&empty)) {
        eprintln!("cp: cannot stand in for the null device: {e}");
        return 1;
    }
    // With a target-directory option every operand is a source; else the last is the destination.
    let targeted = args.iter().map(|a| a.to_string_lossy()).any(|a| a.starts_with("-t") || a.starts_with("--target-directory"));
    let last = args.len() - 1;
    let args = args
        .iter()
        .enumerate()
        .map(|(i, a)| if a.eq_ignore_ascii_case("NUL") && (targeted || i != last) { empty.clone().into_os_string() } else { a.clone() })
        .collect();
    let code = func(args);
    let _ = std::fs::remove_dir_all(&dir);
    code
}

/// The builtin behind every bundled name: relaunches this binary to run it.
pub struct Shim {
    args: Vec<CommandArg>,
}

impl ParseArgs for Shim {
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - bundled GNU command\n"),
            _ => String::new(),
        })
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Shim {
    type Error = brush_core::Error;

    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        relaunch(context, self.args).await
    }
}

/// Runs the bundled command named `context.command_name` with `args` by
/// relaunching this binary; returns its status.
async fn relaunch<SE: ShellExtensions>(
    context: ExecutionContext<'_, SE>,
    args: Vec<CommandArg>,
) -> Result<ExecutionResult, brush_core::Error> {
    let Ok(exe) = crate::self_exe::path() else {
        let _ = writeln!(context.stderr(), "lajush: cannot find its own executable");
        return Ok(ExecutionExitCode::CannotExecute.into());
    };
    let name = context.command_name.clone();
    // args[0] is dropped by the external-command path; argv0 below names the child.
    let mut child_args = vec![CommandArg::String(String::new()), CommandArg::String(name.clone())];
    child_args.extend(args);
    let mut cmd = commands::SimpleCommand::new(
        commands::ShellForCommand::ParentShell(context.shell),
        context.params,
        exe.to_string_lossy().into_owned(),
        child_args,
    );
    cmd.use_functions = false;
    // On Unix the child keeps this program's path as argv[0], as it does on
    // Windows (which has no separate argv[0]): named `sh` or `bash` there,
    // it would read its first argument as a script when a file of that name
    // is in the folder.
    #[cfg(windows)]
    {
        cmd.argv0 = Some(name);
    }
    Ok(cmd.execute().await?.wait().await?.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_subcommand_is_a_bundled_name() {
        for sub in crate::SUBCOMMANDS {
            assert!(!registry().contains_key(*sub), "subcommand {sub} collides with a bundled command");
        }
    }

    #[test]
    fn native_names_are_bundled_but_not_shimmed() {
        for n in NATIVE_NAMES {
            assert!(registry().contains_key(*n), "{n} is not bundled; drop it from NATIVE_NAMES");
            assert!(!shim_names().any(|s| s == n));
        }
    }
}
