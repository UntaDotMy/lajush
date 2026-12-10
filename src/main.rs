//! `lajush` command-line entry point.

use std::ffi::OsString;
use std::process::ExitCode;

const USAGE: &str = "usage: lajush --version\n       lajush mcp\n       lajush run <command>";

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if let Some(code) = lajush::bundled::dispatch(&args) {
        // Internal busybox-style call (`lajush <bundled name> <args>`). Bundled
        // commands report full i32 codes; exit directly to keep them.
        std::process::exit(code);
    }
    let Some(args) = args.iter().map(|a| a.to_str()).collect::<Option<Vec<&str>>>() else {
        eprintln!("lajush: arguments must be valid Unicode\n{USAGE}");
        return ExitCode::from(2);
    };
    if !args.first().is_some_and(|a| lajush::SUBCOMMANDS.contains(a)) {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    match args.as_slice() {
        ["--version"] => {
            println!("lajush {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        ["run", command] => {
            #[cfg(windows)]
            lajush::job::keep_std_handles_private();
            ExitCode::from(lajush::engine::run(command))
        }
        #[cfg(windows)]
        ["mcp"] => ExitCode::from(lajush::mcp::main()),
        #[cfg(windows)]
        ["worker"] => ExitCode::from(lajush::worker::main()),
        // Internal: a command `timeout` runs (see lajush::timeout).
        #[cfg(windows)]
        [lajush::timeout::SUBCOMMAND, job, command] => ExitCode::from(lajush::timeout::run_in_job(job, command)),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}
