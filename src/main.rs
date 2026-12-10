//! `lajush` command-line entry point.

use std::ffi::OsString;
use std::process::ExitCode;

const USAGE: &str = "usage: lajush --version\n       lajush hook <client>\n       lajush install [--dry-run] [client...]\n       lajush mcp\n       lajush run <command>\n       lajush uninstall [--dry-run] [client...]\n       lajush update";

fn main() -> ExitCode {
    let mut argv = std::env::args_os();
    let argv0 = argv.next().unwrap_or_default();
    let args: Vec<OsString> = argv.collect();
    // Copied as bash.exe: bash's command line, for tools that run Git Bash.
    // Calls lajush makes to itself (a worker, a command under `timeout`) keep
    // their meaning whatever the binary is named.
    // A bundled command is run by starting this program again with its name
    // first (`bash.exe seq 2`; Windows has no separate argv[0]); bash would
    // only fail there, finding no script of that name.
    let internal = args
        .first()
        .and_then(|a| a.to_str())
        .is_some_and(|a| matches!(a, "worker" | "timeout-run") || (lajush::bundled::is_bundled(a) && !std::path::Path::new(a).exists()));
    if !internal && lajush::bash_cli::invoked_as_bash(std::path::Path::new(&argv0)) {
        #[cfg(windows)]
        lajush::job::keep_std_handles_private();
        return ExitCode::from(lajush::bash_cli::main(&args));
    }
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
            println!("{}", lajush::stamp::version_line());
            ExitCode::SUCCESS
        }
        ["run", command] => {
            #[cfg(windows)]
            lajush::job::keep_std_handles_private();
            ExitCode::from(lajush::engine::run(command))
        }
        #[cfg(windows)]
        ["mcp"] => {
            if let Some(code) = lajush::update::at_server_start(&args) {
                return ExitCode::from(code);
            }
            ExitCode::from(lajush::mcp::main())
        }
        ["hook", rest @ ..] => ExitCode::from(lajush::hook::main(rest)),
        ["install", rest @ ..] => ExitCode::from(lajush::install::main(lajush::install::Action::Install, rest)),
        ["uninstall", rest @ ..] => ExitCode::from(lajush::install::main(lajush::install::Action::Uninstall, rest)),
        #[cfg(windows)]
        ["update"] => ExitCode::from(lajush::update::update_now()),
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
