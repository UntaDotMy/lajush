//! The bash engine: an embedded brush shell with bash built-ins and the
//! bundled GNU coreutils.

use std::sync::Arc;

use brush_core::builtins::{Builtin, Named, Registration, Table};
use brush_core::extensions::ShellExtensionsImpl;

use crate::bundled;

/// The shell type lajush runs commands in.
pub type Shell = brush_core::Shell<Extensions>;

/// brush's defaults, but programs start through [`crate::psub::Launcher`], so
/// they can read `<(…)` and `/dev/null`, and tasks start through
/// [`crate::spawner::ShellTaskSpawner`], so a busy-loop job cannot starve
/// the runtime's timers (D-2, #24).
pub type Extensions = ShellExtensionsImpl<LajushErrorFormatter, crate::psub::Launcher, crate::spawner::ShellTaskSpawner>;

/// brush's error formatting, but an error in a script file starts with the file and the line, as in bash, and a task error keeps its cause. brush displays `TaskError` as just "task error", which would hide why a task was rejected at the admission cap (D-2, #24) or why it panicked. A shell that was started as `bash` or `sh` says everything in bash's words, with bash's `NAME: line N: ` before it.
#[derive(Clone, Default)]
pub struct LajushErrorFormatter {
    is_bash: bool,
}

impl LajushErrorFormatter {
    /// @param is_bash: whether the shell was started as `bash` or `sh`.
    pub(crate) const fn new(is_bash: bool) -> Self {
        Self { is_bash }
    }

    /// Where a message is about, as bash says it. @param shell: the shell. @param line: the line, counted in what the message is about.
    fn bash_place(shell: &brush_core::Shell<impl brush_core::extensions::ShellExtensions>, line: Option<usize>) -> (String, String) {
        let calls = shell.call_stack();
        let is_interactive = shell.options().interactive;
        let source = calls.calls().next().filter(|_| !is_interactive).map(|call| call.source.to_owned());
        let name = source.or_else(|| shell.current_shell_name().map(|name| name.to_string())).unwrap_or_else(|| "bash".to_owned());
        let line = line.map(|line| calls.line_in_source(line)).or_else(|| calls.current_frame()?.current_line());
        let line = line.filter(|_| !is_interactive).map_or_else(String::new, |line| format!("line {line}: "));
        (name, line)
    }

    /// What bash says of a syntax error, each of its lines with its place. An only line has the place before it already. @param error: the error. @param source: what the text comes from. @param shell: the shell.
    fn syntax_error(
        &self,
        error: &brush_parser::ParseError,
        source: &str,
        shell: &brush_core::Shell<impl brush_core::extensions::ShellExtensions>,
    ) -> String {
        if self.is_bash {
            let is_named = matches!(source, "-c" | "eval" | "command substitution") || source.ends_with("trap");
            let source = if is_named { format!("{source}: ") } else { String::new() };
            let shown = error.messages().into_iter().filter(|(_, text)| !shell.options().interactive || !text.starts_with('`'));
            return shown
                .map(|(line, text)| {
                    let (name, line) = Self::bash_place(shell, line.or(Some(1)));
                    format!("{name}: {source}{line}{text}\n")
                })
                .collect();
        }
        let text = error.to_string();
        let line = error.line();
        if let Some((file, line)) = line.and_then(|line| shell.call_stack().place_of_line(line)) {
            return format!("{file}: line {line}: {text}\n");
        }
        match line {
            None | Some(0 | 1) => {
                let text: Vec<&str> = text.lines().filter(|text| !text.starts_with('`')).collect();
                format!("error: {}\n", text.join("\n"))
            }
            Some(line) => format!("error: line {}: {text}\n", shell.call_stack().line_in_source(line)),
        }
    }
}

impl brush_core::extensions::ErrorFormatter for LajushErrorFormatter {
    /// Names the script and the line in front of the error, as bash does. It gives a bad interpreter as the system's word, without a line. @param error: the error. @param shell: the shell, which knows the script and the line that it runs.
    fn format_error(&self, error: &brush_core::Error, shell: &brush_core::Shell<impl brush_core::extensions::ShellExtensions>) -> String {
        if let brush_core::ErrorKind::ParseError(error, source) = error.kind() {
            return self.syntax_error(error, &source.source, shell);
        }
        let place = if self.is_bash {
            let (name, line) = Self::bash_place(shell, None);
            let line = if matches!(error.kind(), brush_core::ErrorKind::BadInterpreter(..)) { "" } else { &line };
            format!("{name}: {line}").trim_end_matches(": ").to_owned()
        } else {
            let place = shell.call_stack().place_in_file();
            place.map_or_else(|| "error".to_owned(), |(file, line)| format!("{file}: line {line}"))
        };
        if !matches!(error.kind(), brush_core::ErrorKind::TaskError(_)) {
            return format!("{place}: {error:#}\n");
        }
        // The chain is error -> kind ("task error" again) -> cause; skip
        // the kind so the cause follows the headline once.
        let mut message = format!("{place}: {error}");
        let mut source = std::error::Error::source(error).and_then(std::error::Error::source);
        while let Some(cause) = source {
            message.push_str(&format!(": {cause}"));
            source = cause.source();
        }
        message.push('\n');
        message
    }

    /// @param shell: the shell. @param line: the line that a message is about, if it isn't the one that runs.
    fn place(&self, shell: &brush_core::Shell<impl brush_core::extensions::ShellExtensions>, line: Option<usize>) -> String {
        if self.is_bash {
            let (name, line) = Self::bash_place(shell, line);
            return format!("{name}: {line}");
        }
        line.and_then(|line| shell.call_stack().place_of_line(line))
            .map_or_else(String::new, |(file, line)| format!("{file}: line {line}: "))
    }

    /// @param shell: the shell. @param job: what a signal ended.
    fn ending(
        &self,
        shell: &brush_core::Shell<impl brush_core::extensions::ShellExtensions>,
        job: &brush_core::endings::EndedJob,
    ) -> String {
        if !self.is_bash || job.command_line.is_none() || shell.options().interactive {
            return job.short_text() + "\n";
        }
        let mut text = self.place(shell, shell.call_stack().current_frame().and_then(|frame| frame.line_around));
        let own = i64::from(std::process::id());
        let first = job.commands.first().map(|(ending, _)| (ending.status, ending.signal));
        for (at, (ending, command)) in job.commands.iter().enumerate() {
            let is_same = at > 0 && first == Some((ending.status, ending.signal));
            let state = if is_same { "  ".into() } else { ending.text() };
            let state = format!("{state:<width$}", width = if is_same { 22 } else { 24 });
            let (indent, bar) = if at > 0 { ("     ", "| ") } else { ("", "") };
            let core = if ending.has_dumped_core { "(core dumped) " } else { "" };
            let folder = job.folder.as_deref().filter(|folder| at + 1 == job.commands.len() && *folder != shell.working_dir());
            let folder = folder.map_or_else(String::new, |folder| format!("  (wd: {})", shell.tilde_shorten(folder.display().to_string())));
            text.push_str(&format!("{indent}{:>5} {state}{core}{bar}{command}{folder}\n", ending.pid.unwrap_or(own)));
        }
        text
    }
}

/// Builds a shell with bash built-ins, the in-process `cat`, `cut`, `head`, `grep`,
/// `sort`, `ls`, `sed`, `tail`, `tr`, `uniq` and `wc` ([`crate::cat`], [`crate::cut`], [`crate::head`],
/// [`crate::grep`], [`crate::sort`], [`crate::ls`], [`crate::sed`], [`crate::tail`], [`crate::tr`], [`crate::uniq`],
/// [`crate::wc`]), `awk`, `find` and `timeout` ([`crate::awk`], [`crate::find`], [`crate::timeout`]) and the bundled coreutils
/// (except [`bundled::NATIVE_NAMES`]).
pub async fn new_shell() -> Result<Shell, brush_core::Error> {
    new_named_shell(None, Vec::new()).await
}

/// Like [`new_shell`], with tasks admitted by `spawner`: a worker passes
/// the spawner it also reads for background-work accounting, and every
/// shell cloned from the one built here shares its admission cap.
pub async fn new_shell_with_spawner(spawner: crate::spawner::ShellTaskSpawner) -> Result<Shell, brush_core::Error> {
    new_named_shell_with_spawner(None, Vec::new(), spawner).await
}

/// The shell of a copy of this process: see [`crate::forked`]. @param spawner: admits its tasks.
#[cfg(target_os = "linux")]
pub(crate) async fn new_copy_shell(spawner: crate::spawner::ShellTaskSpawner) -> Result<Shell, brush_core::Error> {
    build_shell(None, Vec::new(), false, spawner, crate::psub::Launcher::of_copy(), LajushErrorFormatter::new(false)).await
}

/// The MCP core's in-process shell template: tasks admitted by `spawner`, programs started through `launcher` (which contains them), and the worker's passed-stdin variable removed from the shell's environment, as the worker removed it from its own before any command could see it. The core process's environment itself is left alone: other engines and the server still read it. @param spawner: admits its tasks. @param launcher: starts its programs.
pub(crate) async fn new_core_shell(
    spawner: crate::spawner::ShellTaskSpawner,
    launcher: crate::psub::Launcher,
) -> Result<Shell, brush_core::Error> {
    let mut shell = build_shell(None, Vec::new(), false, spawner, launcher, LajushErrorFormatter::new(false)).await?;
    let _ = shell.env_mut().unset(crate::worker::STDIN_VAR);
    Ok(shell)
}

/// Like [`new_shell`], with a name and positional parameters.
/// @param name: `$0`, `bash` when not given; @param args: `$1` and on.
pub async fn new_named_shell(name: Option<String>, args: Vec<String>) -> Result<Shell, brush_core::Error> {
    new_named_shell_with_spawner(name, args, crate::spawner::ShellTaskSpawner::default()).await
}

/// The shell a process is there for: `exec` puts a program in the process's place, and the shell takes the signals the process is sent.
/// @param name: `$0`, `bash` when not given; @param args: `$1` and on; @param is_interactive: whether it is one that `bash -i` starts; @param spawner: admits its tasks.
pub(crate) async fn new_process_shell(
    name: Option<String>,
    args: Vec<String>,
    is_interactive: bool,
    spawner: crate::spawner::ShellTaskSpawner,
) -> Result<Shell, brush_core::Error> {
    let formatter = LajushErrorFormatter::new(name.is_some());
    let shell = build_shell(name, args, is_interactive, spawner, crate::psub::Launcher::whole_process(), formatter).await?;
    #[cfg(unix)]
    let shell = {
        let mut shell = shell;
        shell.traps_mut().ignore_for_good(crate::os_signals::ignored_at_start());
        shell
    };
    crate::os_signals::pass_on(shell.signals());
    Ok(shell)
}

/// How long the process of a shell that is gone waits for `>(…)` that something in the background still writes to, and for such work to start a program.
const LEFT: std::time::Duration = std::time::Duration::from_millis(200);

/// Ends a shell that a process was there for. What its `>(…)` still write comes first, for they end with the process, and the programs it left in the background start; and the process ends as the shell did: by a signal where one ended it. A shell with a front leaves all of that behind. @param shell: the shell, whose last trap has run. @param status: its status.
pub(crate) async fn end(shell: Shell, status: u8) {
    let signals = Arc::clone(shell.signals());
    if crate::background::is_unused() {
        std::mem::forget(shell);
    } else {
        drop(shell);
    }
    #[cfg(target_os = "linux")]
    if crate::front::is_behind() && crate::background::is_any_inside(None) {
        crate::front::leave(&signals, status).await;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = status;
    crate::background::settle(signals.root(), LEFT).await;
    crate::background::launch(signals.root(), LEFT).await;
    #[cfg(unix)]
    if let Some(signal) = signals.ended_by().and_then(|signal| i32::try_from(signal).ok()) {
        let _ = std::io::Write::flush(&mut std::io::stdout());
        crate::os_signals::die_of(signal);
    }
}

/// Like [`new_named_shell`], with tasks admitted by `spawner`. @param name: its `$0`. @param args: its parameters. @param spawner: admits its tasks.
pub async fn new_named_shell_with_spawner(
    name: Option<String>,
    args: Vec<String>,
    spawner: crate::spawner::ShellTaskSpawner,
) -> Result<Shell, brush_core::Error> {
    build_shell(name, args, false, spawner, crate::psub::Launcher::default(), LajushErrorFormatter::new(false)).await
}

/// A command that bash runs as a program.
const fn program<B: Builtin<Extensions> + Send>() -> Registration<Extensions> {
    Registration::of::<crate::background::Program<B>>().program()
}

/// The commands that lajush has in place of the engine's.
const JOBS: &Named<Extensions> = &[
    ("bg", Registration::of::<crate::jobs::Bg>()),
    ("disown", Registration::of::<crate::jobs::Disown>()),
    ("fg", Registration::of::<crate::jobs::Fg>()),
    ("jobs", Registration::of::<crate::jobs::Jobs>()),
    ("kill", Registration::of::<crate::kill::Kill>()),
    ("logout", Registration::of::<crate::jobs::Logout>()),
    ("suspend", Registration::of::<crate::jobs::Suspend>()),
    ("wait", Registration::of::<crate::jobs::Wait>()),
];

/// The programs that lajush runs itself.
const PROGRAMS: &Named<Extensions> = &[
    ("arch", program::<crate::uname::Arch>()),
    ("awk", program::<crate::awk::Awk>()),
    ("b2sum", program::<crate::text::sums::B2Sum>()),
    ("base32", program::<crate::text::basenc::Base32>()),
    ("base64", program::<crate::text::basenc::Base64>()),
    ("basename", program::<crate::pathname::Basename>()),
    ("basenc", program::<crate::text::basenc::Basenc>()),
    ("bunzip2", program::<crate::gzip::Bunzip2>()),
    ("bzcat", program::<crate::gzip::Bzcat>()),
    ("bzip2", program::<crate::gzip::Bzip2>()),
    ("cat", program::<crate::cat::Cat>()),
    #[cfg(windows)]
    ("chmod", program::<crate::chmod::Chmod>()),
    #[cfg(windows)]
    ("chown", program::<crate::chmod::Chown>()),
    ("cksum", program::<crate::text::sums::Cksum>()),
    ("cmp", program::<crate::cmp::Cmp>()),
    ("column", program::<crate::column::Column>()),
    ("comm", program::<crate::text::comm::Comm>()),
    ("cp", program::<crate::cp::Cp>()),
    ("cut", program::<crate::cut::Cut>()),
    ("cygpath", program::<crate::cygpath::Cygpath>()),
    ("date", program::<crate::date::Date>()),
    ("df", program::<crate::df::Df>()),
    ("diff", program::<crate::diff::Diff>()),
    ("dir", program::<crate::ls::Ls>()),
    ("dirname", program::<crate::pathname::Dirname>()),
    ("dos2unix", program::<crate::dos2unix::Dos2unix>()),
    ("du", program::<crate::du::Du>()),
    ("egrep", program::<crate::grep::Grep>()),
    ("env", program::<crate::env::Env>().making_way(crate::env::successor)),
    ("expand", program::<crate::text::tabs::Expand>()),
    ("expr", program::<crate::text::expr::Expr>()),
    ("fd", program::<crate::fd::Fd>()),
    ("fetch", program::<crate::fetch::Fetch>()),
    ("fgrep", program::<crate::grep::Grep>()),
    ("file", program::<crate::file::FileKind>()),
    ("find", program::<crate::find::Find>()),
    ("fmt", program::<crate::text::fmt::Fmt>()),
    ("fold", program::<crate::text::fold::Fold>()),
    ("grep", program::<crate::grep::Grep>()),
    ("gunzip", program::<crate::gzip::Gunzip>()),
    ("gzip", program::<crate::gzip::Gzip>()),
    ("head", program::<crate::head::Head>()),
    ("iconv", program::<crate::iconv::Iconv>()),
    ("join", program::<crate::text::join::Join>()),
    ("jq", program::<crate::jq::Jq>()),
    #[cfg(windows)]
    ("killall", program::<crate::pgrep::Killall>()),
    ("link", program::<crate::ln::Link>()),
    ("ln", program::<crate::ln::Ln>()),
    ("ls", program::<crate::ls::Ls>()),
    ("md5sum", program::<crate::text::sums::Md5Sum>()),
    ("mkdir", program::<crate::mkdir::Mkdir>()),
    ("mktemp", program::<crate::mktemp::Mktemp>()),
    ("mv", program::<crate::mv::Mv>()),
    ("nl", program::<crate::text::nl::Nl>()),
    ("nohup", program::<crate::nohup::Nohup>().making_way(crate::nohup::successor)),
    ("nproc", program::<crate::uname::Nproc>()),
    ("od", program::<crate::text::od::Od>()),
    ("paste", program::<crate::text::paste::Paste>()),
    ("patch", program::<crate::patch::Patch>()),
    ("peek", program::<crate::peek::Peek>()),
    #[cfg(windows)]
    ("pgrep", program::<crate::pgrep::Pgrep>()),
    #[cfg(windows)]
    ("pkill", program::<crate::pgrep::Pkill>()),
    ("printenv", program::<crate::env::PrintEnv>()),
    #[cfg(windows)]
    ("ps", program::<crate::ps::Ps>()),
    ("readlink", program::<crate::realpath::Readlink>()),
    ("realpath", program::<crate::realpath::Realpath>()),
    ("rev", program::<crate::rev::Rev>()),
    ("rg", program::<crate::rg::Rg>()),
    ("rm", program::<crate::rm::Rm>()),
    ("rmdir", program::<crate::rm::Rmdir>()),
    ("sed", program::<crate::sed::Sed>()),
    ("seq", program::<crate::seq::Seq>()),
    ("sha1sum", program::<crate::text::sums::Sha1Sum>()),
    ("sha224sum", program::<crate::text::sums::Sha224Sum>()),
    ("sha256sum", program::<crate::text::sums::Sha256Sum>()),
    ("sha384sum", program::<crate::text::sums::Sha384Sum>()),
    ("sha512sum", program::<crate::text::sums::Sha512Sum>()),
    ("shuf", program::<crate::text::shuf::Shuf>()),
    ("sleep", program::<crate::sleep::Sleep>().making_way(crate::sleep::successor)),
    ("sort", program::<crate::sort::Sort>()),
    ("split", program::<crate::text::split::Split>()),
    ("stat", program::<crate::stat::StatCmd>()),
    ("strings", program::<crate::strings::Strings>()),
    ("sum", program::<crate::text::sum::Sum>()),
    ("tac", program::<crate::text::tac::Tac>()),
    ("tail", program::<crate::tail::Tail>()),
    ("tar", program::<crate::tar::Tar>()),
    ("tee", program::<crate::text::tee::Tee>()),
    ("timeout", program::<crate::timeout::Timeout>()),
    ("touch", program::<crate::touch::Touch>()),
    ("tr", program::<crate::tr::Tr>()),
    ("tree", program::<crate::tree::Tree>()),
    ("truncate", program::<crate::text::truncate::Truncate>()),
    ("uname", program::<crate::uname::Uname>()),
    ("unexpand", program::<crate::text::tabs::Unexpand>()),
    ("uniq", program::<crate::uniq::Uniq>()),
    ("unix2dos", program::<crate::dos2unix::Unix2dos>()),
    ("unlink", program::<crate::rm::Unlink>()),
    ("unxz", program::<crate::gzip::Unxz>()),
    ("unzip", program::<crate::unzip::Unzip>()),
    ("vdir", program::<crate::ls::Ls>()),
    ("wc", program::<crate::wc::Wc>()),
    ("websearch", program::<crate::websearch::Websearch>()),
    ("which", program::<crate::which::Which>()),
    ("xargs", program::<crate::xargs::Xargs>()),
    ("xxd", program::<crate::xxd::Xxd>()),
    ("xz", program::<crate::gzip::Xz>()),
    ("xzcat", program::<crate::gzip::Xzcat>()),
    ("yes", program::<crate::text::yes::Yes>()),
    ("yq", program::<crate::jq::Yq>()),
    ("zcat", program::<crate::gzip::Zcat>()),
    ("zip", program::<crate::zip::Zip>()),
];

/// Every command of a shell that is no program of the system: first those that run in this process, then the ones it starts lajush again for.
pub(crate) static COMMANDS: Table<Extensions> = {
    type Engine = brush_builtins::Builtins<Extensions>;
    Table::of(&[JOBS, Engine::SPECIAL, Engine::PLAIN, Engine::BASH, PROGRAMS, bundled::SHIMS])
};

/// Builds a shell with [`COMMANDS`].
/// @param name: `$0`, `bash` when not given; @param args: `$1` and on; @param is_interactive: whether it is one that `bash -i` starts; @param spawner: admits its tasks; @param launcher: starts its programs; @param formatter: words its errors.
async fn build_shell(
    name: Option<String>,
    args: Vec<String>,
    is_interactive: bool,
    spawner: crate::spawner::ShellTaskSpawner,
    launcher: crate::psub::Launcher,
    formatter: LajushErrorFormatter,
) -> Result<Shell, brush_core::Error> {
    brush_core::regex::find_with(crate::conditional::find);
    let shell = brush_core::Shell::builder_with_extensions::<Extensions>()
        .builtin_table(&COMMANDS)
        .shell_name(name.unwrap_or_else(|| "bash".to_owned()))
        .shell_args(args)
        .interactive(is_interactive)
        .profile(brush_core::ProfileLoadBehavior::Skip)
        .rc(brush_core::RcLoadBehavior::Skip)
        .task_spawner(spawner)
        .process_launcher(launcher)
        .error_formatter(formatter)
        .build()
        .await?;
    crate::startup_trace::mark("shell-brush-built");
    crate::startup_trace::mark("shell-registered");
    Ok(shell)
}

/// Runs a command in this process as `bash -c` does and returns its status: no timeout, no cleanup of leftovers, and it can end the process ([`crate::session`] contains one).
/// @param command: the command line; unquoted Windows paths are kept as written (see [`crate::winpath`]).
pub fn run(command: &str) -> u8 {
    let cap = match crate::config::Config::max_shell_tasks_from_env() {
        Ok(cap) => cap,
        Err(e) => {
            eprintln!("lajush: {e}");
            return 2;
        }
    };
    let code = crate::driver::run(async {
        let mut shell = match new_process_shell(None, Vec::new(), false, crate::spawner::ShellTaskSpawner::new(cap)).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("lajush: cannot create shell: {e}");
                return 1;
            }
        };
        let command = crate::winpath::normalize(command);
        let result = shell.run_dash_c_command(command.as_ref()).await;
        end(shell, 0).await;
        match result {
            Ok(result) => result.exit_code.into(),
            Err(e) => {
                eprintln!("lajush: {e}");
                2
            }
        }
    });
    code.unwrap_or_else(|e| {
        eprintln!("lajush: cannot start runtime: {e}");
        1
    })
}
