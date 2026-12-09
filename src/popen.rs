//! Commands run as GNU's `popen` runs them through `/bin/sh`, for `sed`'s
//! `e` command.

use std::io::Read;
use std::path::PathBuf;

use brush_core::extensions::ShellExtensions;
use brush_core::openfiles::{OpenFile, OpenFiles};
use brush_core::{ShellValue, ShellVariable, rawbytes};

/// Runs `command`, as GNU's `popen` runs it through `/bin/sh`: in a new
/// shell (here a lajush shell on a thread of its own)
/// that gets only `shell`'s exported variables and working directory, reads
/// nothing, and writes its errors to `stderr`. Returns what it wrote to its
/// standard output, not its status (GNU `sed` does not look at it).
pub(crate) fn run_command<SE: ShellExtensions>(shell: &brush_core::Shell<SE>, stderr: Option<OpenFile>, command: &[u8]) -> Result<Vec<u8>, String> {
    let vars: Vec<(String, String)> = shell
        .env()
        .iter_exported()
        .filter_map(|(name, var)| match var.resolve_value(shell) {
            ShellValue::String(value) => Some((name.clone(), value)),
            _ => None,
        })
        .collect();
    let cwd = shell.working_dir().to_path_buf();
    // As written: `/bin/sh` would see no Windows path rewriting either.
    let command = rawbytes::decode(command);
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
                runtime.block_on(run_in_new_shell(vars, cwd, stderr, command))
            })
            .join()
            .unwrap_or_else(|_| Err("the command's thread stopped".into()))
    })
}

/// The body of [`run_command`], on its own thread and runtime.
async fn run_in_new_shell(vars: Vec<(String, String)>, cwd: PathBuf, stderr: Option<OpenFile>, command: String) -> Result<Vec<u8>, String> {
    let mut shell = crate::engine::new_shell().await.map_err(|e| e.to_string())?;
    let inherited: Vec<String> = shell.env().iter_exported().map(|(name, _)| name.clone()).collect();
    for name in inherited {
        shell.env_mut().unset(&name).map_err(|e| e.to_string())?;
    }
    for (name, value) in vars {
        let mut var = ShellVariable::new(value);
        var.export();
        shell.set_env_global(&name, var).map_err(|e| e.to_string())?;
    }
    shell.set_working_dir(&cwd).map_err(|e| e.to_string())?;
    let (mut reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
    let null = brush_core::openfiles::null().map_err(|e| e.to_string())?;
    let mut files = vec![(OpenFiles::STDIN_FD, null), (OpenFiles::STDOUT_FD, OpenFile::from(writer))];
    files.extend(stderr.map(|e| (OpenFiles::STDERR_FD, e)));
    shell.replace_open_files(files.into_iter());
    let collector = std::thread::spawn(move || {
        let mut out = Vec::new();
        reader.read_to_end(&mut out).map(|_| out)
    });
    let params = shell.default_exec_params();
    let _ = shell.run_string(&command, &brush_core::SourceInfo::default(), &params).await;
    // The writer's last copies go with the shell, so the reader sees the end.
    drop(params);
    drop(shell);
    collector.join().map_err(|_| "the reader stopped".to_string())?.map_err(|e| e.to_string())
}
