//! `lajush` command-line entry point.

use std::ffi::OsString;
use std::process::ExitCode;

#[cfg(target_os = "linux")]
#[global_allocator]
static MEMORY: lajush::memory::Memory = lajush::memory::Memory;

const USAGE: &str = "usage: lajush --version
       lajush hook <client>
       lajush install [--dry-run] [client...]
       lajush mcp [--http 127.0.0.1:<port>]    (lajush mcp --help)
       lajush run [option]... <command>        (lajush run --help)
       lajush run_batch [option]... <command>... (lajush run_batch --help)
       lajush uninstall [--dry-run] [client...]
       lajush update [--rollback]
       lajush usage <transcript.jsonl>...      (lajush usage --help)
       lajush verify <attestation> <file>...";

fn main() -> ExitCode {
    lajush::startup_trace::mark("main");
    let mut argv = std::env::args_os();
    let argv0 = argv.next().unwrap_or_default();
    let mut args: Vec<OsString> = argv.collect();
    let is_to_itself = args.first().is_some_and(|first| first == lajush::self_exe::TO_ITSELF);
    if is_to_itself {
        args.remove(0);
        #[cfg(target_os = "linux")]
        match args.first().and_then(|first| first.to_str()) {
            Some(lajush::forked::END_SESSION) => lajush::job::end_own_session(),
            Some(lajush::forked::END_CHILDREN) => {
                lajush::forked::end_children(args.get(1).and_then(|others| others.to_str()).unwrap_or_default())
            }
            _ => {}
        }
    }
    // The versioned install's launcher: a process started from the launcher
    // or a stale versioned binary runs the version the pointer names
    // instead, so every new process is current. A shell's name is passed
    // on as the first argument, so the current version still runs as it.
    let shell = lajush::bash_cli::shell_name(std::path::Path::new(&argv0)).filter(|_| !is_to_itself);
    let first = args.first().and_then(|a| a.to_str());
    // The relay and the rollback own the install layout, so they run in
    // the binary the user invoked — the newest code — instead of the
    // version the pointer names: a pointer naming an older release
    // would exec this process into that release, whose relay has no
    // versioned logic at all (so pointer moves are never seen and the
    // relay stays silent), and whose `update` takes no `--rollback`
    // (so the rollback fails with a usage error). Every other command
    // still runs as the version the pointer names.
    let supervisor = first == Some("mcp") || (first == Some("update") && args.len() == 2 && args[1].to_str() == Some("--rollback"));
    if !supervisor && let Some(code) = lajush::layout::shim(&args, shell) {
        // The child's whole status: on Windows it may be over 255,
        // which `ExitCode` (a `u8`) cannot carry.
        std::process::exit(code);
    }
    lajush::startup_trace::mark("shim-done");
    if !first.is_some_and(lajush::bundled::is_bundled) {
        lajush::self_exe::remember();
    }
    if let Some(name) = shell {
        lajush::job::keep_std_handles_private();
        return ExitCode::from(lajush::bash_cli::main(name, &args));
    }
    // `bash`/`sh` run in a shell: lajush starts itself so (see
    // lajush::bash_cli::SHELL_NAMES).
    if let Some(name) = first.filter(|a| lajush::bash_cli::SHELL_NAMES.contains(a)) {
        lajush::job::keep_std_handles_private();
        return ExitCode::from(lajush::bash_cli::main(name, &args[1..]));
    }
    if let Some(code) = lajush::bundled::dispatch(&args) {
        // Internal busybox-style call (`lajush <bundled name> <args>`). Bundled
        // commands report full i32 codes; exit directly to keep them.
        std::process::exit(code);
    }
    let runs = matches!(first, Some("run" | "run_batch" | "timeout-run"));
    let Some(args) = lajush::bash_cli::texts(&args, runs) else {
        eprintln!("lajush: arguments must be valid Unicode\n{USAGE}");
        return ExitCode::from(2);
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if !args.first().is_some_and(|a| lajush::SUBCOMMANDS.contains(a)) {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    match args.as_slice() {
        ["--version"] => ExitCode::from(lajush::cli::print_stdout_line("lajush", &lajush::stamp::version_line())),
        ["--help"] => ExitCode::from(lajush::cli::print_stdout_line("lajush", USAGE)),
        ["run", rest @ ..] => {
            lajush::job::keep_std_handles_private();
            lajush::startup_trace::mark("run-dispatch");
            ExitCode::from(lajush::cli::run(rest))
        }
        ["run_batch", rest @ ..] => {
            lajush::job::keep_std_handles_private();
            ExitCode::from(lajush::cli::run_batch(rest))
        }
        ["mcp"] => {
            if let Some(code) = lajush::update::at_server_start(&args) {
                std::process::exit(code);
            }
            std::process::exit(lajush::mcp::main())
        }
        ["mcp", "--help"] => ExitCode::from(lajush::cli::print_stdout_line("lajush", lajush::mcp::MCP_HELP)),
        ["mcp", "--http", address] => {
            // The server-start update step runs for HTTP too (#25),
            // with the whole argv, so a staged update re-executes
            // this server on the same address instead of serving the
            // version it started from until restarted.
            if let Some(code) = lajush::update::at_server_start(&args) {
                std::process::exit(code);
            }
            std::process::exit(lajush::mcp::http_main(address))
        }
        ["hook", rest @ ..] => ExitCode::from(lajush::hook::main(rest)),
        ["install", rest @ ..] => ExitCode::from(lajush::install::main(lajush::install::Action::Install, rest)),
        ["uninstall", rest @ ..] => ExitCode::from(lajush::install::main(lajush::install::Action::Uninstall, rest)),
        ["update", rest @ ..] => ExitCode::from(lajush::update::update_now(rest)),
        ["usage", rest @ ..] => ExitCode::from(lajush::usage::main(rest)),
        ["verify", rest @ ..] => ExitCode::from(lajush::provenance::main(rest)),
        ["worker"] => {
            // The gap from "main" to here is the worker process's own
            // entry cost (shim, remember, dispatch) before worker init.
            lajush::startup_trace::mark("worker-dispatch");
            ExitCode::from(lajush::worker::main())
        }
        // Internal: the core of its own `lajush mcp` relays to (LAJUSH_RELAY, on by default).
        // Relays of earlier releases start later ones this way: keep its meaning.
        ["core"] => std::process::exit(lajush::mcp::relayed()),
        // Internal: the core `lajush mcp` relays to with LAJUSH_SHARED=on.
        ["core", name] => ExitCode::from(lajush::mcp::core_main(name)),
        // Internal: a command `timeout` runs (see lajush::timeout).
        [lajush::timeout::SUBCOMMAND, job, signal, command] => ExitCode::from(lajush::timeout::run_in_job(job, signal, command)),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}
