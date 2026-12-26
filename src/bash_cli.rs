//! bash's command line, for `lajush.exe` copied or linked as `bash.exe` or `sh.exe`: tools that run Git Bash (`bash -c '<command>' [name [args]]`, `bash -lc …`, `bash script args`, a script on standard input) run lajush instead. The command runs as written: Windows paths are not rewritten as in `lajush run` (see [`crate::winpath`]), and MSYS paths (`/c/dir`) name drives.
//! A login shell (`-l`) reads the profiles, and an interactive one (`-i`) `~/.bashrc`, as in bash. Differences from it: `-i` says nothing of a terminal that isn't there; a program's arguments are passed as written, with no MSYS path conversion but that of `//c` for Windows' own programs.

use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::Path;

/// The shells the `bash` and `sh` built-ins run: lajush itself, started
/// again with the name first (`lajush sh -c ...`).
pub const SHELL_NAMES: &[&str] = &["bash", "sh"];

/// The shell name `argv0` was invoked under, lowercased (`bash` or `sh`), whatever its case: `BASH.EXE` and `Sh` count, as on Windows. The shim passes this name on, so the current version still runs as that shell. @param argv0: how lajush was called.
pub fn shell_name(argv0: &Path) -> Option<&'static str> {
    let stem = argv0.file_stem().and_then(|s| s.to_str())?;
    if stem.eq_ignore_ascii_case("bash") {
        Some("bash")
    } else if stem.eq_ignore_ascii_case("sh") {
        Some("sh")
    } else {
        None
    }
}

/// What to run, as bash's command line gives it.
#[derive(Debug, PartialEq, Eq)]
enum Script {
    /// `-c`: the command text.
    Command(String),
    /// A script file.
    File(String),
    /// Standard input (`-s`, or no operand).
    Stdin,
}

#[cfg(target_os = "linux")]
impl Script {
    /// What the shell runs, for the process that stands in front of it.
    fn program(&self) -> crate::front::Program<'_> {
        match self {
            Self::Command(text) => crate::front::Program::Text(text),
            Self::File(path) => crate::front::Program::File(Path::new(path)),
            Self::Stdin => crate::front::Program::Input,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Invocation {
    script: Script,
    /// `$0`, if the command line sets it.
    name: Option<String>,
    /// The positional parameters.
    args: Vec<String>,
    /// `set` arguments for the options given (`-e`, `+x`, `-o pipefail`).
    set: Vec<String>,
    /// `shopt` options turned on (`-O name`) or off (`+O name`).
    shopt: Vec<(bool, String)>,
    /// Lists that `-o`, `+o`, `-O` and `+O` with no name ask for: the command that prints each.
    lists: Vec<&'static str>,
    is_login: bool,
    is_interactive: bool,
    is_restricted: bool,
    /// Whether `-s` says that the script is on standard input.
    says_stdin: bool,
    /// Whether the debugger is asked for, which is a script of its own that bash comes without.
    wants_debugger: bool,
    /// Whether the profiles are left out.
    skips_profile: bool,
    /// Whether `~/.bashrc` is left out.
    skips_rc: bool,
    /// The file that is read in its place.
    rc_file: Option<String>,
}

/// What the command line asks for instead of running something.
#[derive(Debug, PartialEq, Eq)]
enum Other {
    Version,
    Help,
    /// A usage error: its message, and whether it shows how to call the shell.
    Usage(String, bool),
}

impl Other {
    /// An option that isn't one. @param option: as given.
    fn invalid(option: &str) -> Self {
        Self::Usage(format!("{option}: invalid option"), true)
    }

    /// An option that lacks its argument. @param option: as bash names it.
    fn lacks_argument(option: &str) -> Self {
        Self::Usage(format!("{option}: option requires an argument"), false)
    }
}

const USAGE: &str = "Usage:\tbash [option] ...\n\tbash [option] script-file ...\n\
                     bash options: -c command, -s, -l (login shell), -i (interactive shell), -r (restricted shell), -e, -u, -x, -o option, -O shopt_option, --posix, ...";

/// The `set` options bash takes as single letters on its command line.
const SET_LETTERS: &str = "abefhkmnptuvxBCEHPT";

/// Reads the command line. @param args: its words, without the program.
fn parse(args: &[String]) -> Result<Invocation, Other> {
    let mut set = Vec::new();
    let mut shopt = Vec::new();
    let mut lists = Vec::new();
    let (mut command, mut stdin, mut is_login) = (false, false, false);
    let (mut is_interactive, mut is_restricted, mut skips_profile, mut skips_rc) = (false, false, false, false);
    let mut wants_debugger = false;
    let mut rc_file = None;
    let (mut version, mut help) = (false, false);
    let mut i = 0;
    while let Some(arg) = args.get(i).filter(|a| a.starts_with('-') && a.len() > 1 && *a != "--") {
        let name = arg.strip_prefix("--").unwrap_or(&arg[1..]);
        match name {
            "login" => is_login = true,
            "posix" => set.extend(["-o", "posix"].map(str::to_owned)),
            "verbose" => set.push("-v".to_owned()),
            "version" => version = true,
            "help" => help = true,
            "noprofile" => skips_profile = true,
            "norc" => skips_rc = true,
            "restricted" => is_restricted = true,
            "noediting" | "debug" => {}
            "rcfile" | "init-file" => {
                i += 1;
                rc_file = Some(args.get(i).ok_or_else(|| Other::lacks_argument(name))?.clone());
            }
            "debugger" => wants_debugger = true,
            "dump-strings" | "dump-po-strings" | "pretty-print" => {
                return Err(Other::Usage(format!("--{name}: not supported"), true));
            }
            _ if arg.starts_with("--") => return Err(Other::invalid(arg)),
            _ => break,
        }
        i += 1;
    }
    if help {
        return Err(Other::Help);
    }
    if version {
        return Err(Other::Version);
    }
    while let Some(arg) = args.get(i) {
        let (on, letters) = match arg.as_bytes().first() {
            Some(b'-') if arg == "-" || arg == "--" => {
                i += 1;
                break;
            }
            Some(b'-') => (true, &arg[1..]),
            Some(b'+') if arg.len() > 1 => (false, &arg[1..]),
            _ => break,
        };
        i += 1;
        let sign = if on { '-' } else { '+' };
        for letter in letters.chars() {
            match letter {
                'c' if on => command = true,
                's' if on => stdin = true,
                'l' => is_login = true,
                'i' if on => is_interactive = true,
                'r' if on => is_restricted = true,
                'o' | 'O' => {
                    let Some(name) = args.get(i) else {
                        lists.push(match (letter, on) {
                            ('o', true) => "set -o",
                            ('o', false) => "set +o",
                            (_, true) => "shopt",
                            (_, false) => "shopt -p",
                        });
                        continue;
                    };
                    i += 1;
                    if letter == 'o' {
                        set.push(format!("{sign}o"));
                        set.push(name.clone());
                    } else {
                        shopt.push((on, name.clone()));
                    }
                }
                l if SET_LETTERS.contains(l) => set.push(format!("{sign}{l}")),
                l => return Err(Other::invalid(&format!("{sign}{l}"))),
            }
        }
    }
    let operands = &args[i.min(args.len())..];
    let (script, name, rest) = if command {
        let Some((text, rest)) = operands.split_first() else {
            return Err(Other::lacks_argument("-c"));
        };
        match rest.split_first() {
            Some((name, rest)) => (Script::Command(text.clone()), Some(name.clone()), rest),
            None => (Script::Command(text.clone()), None, rest),
        }
    } else if stdin || operands.is_empty() {
        (Script::Stdin, None, operands)
    } else {
        (Script::File(operands[0].clone()), Some(operands[0].clone()), &operands[1..])
    };
    let args = rest.to_vec();
    Ok(Invocation {
        script,
        name,
        args,
        set,
        shopt,
        lists,
        is_login,
        is_interactive,
        is_restricted,
        says_stdin: stdin,
        wants_debugger,
        skips_profile,
        skips_rc,
        rc_file,
    })
}

/// Arguments as the shell's text; none where one is no text and may not be so.
/// @param args: the arguments. @param may_hold_bytes: whether they may hold bytes that are not UTF-8, which only Linux gives a program.
pub fn texts(args: &[OsString], may_hold_bytes: bool) -> Option<Vec<String>> {
    let is_free = cfg!(unix) && may_hold_bytes;
    // @param arg: one of them.
    let text = |arg: &OsString| (is_free || arg.to_str().is_some()).then(|| brush_core::rawbytes::os_text(arg).into_owned());
    args.iter().map(text).collect()
}

/// Runs bash's command line as a shell of the given name (`$0` when the line gives none); returns the exit status.
/// @param shell_name: the shell's name; @param args: the command line without the program name.
pub fn main(shell_name: &str, args: &[OsString]) -> u8 {
    let Some(args) = texts(args, true) else {
        eprintln!("bash: arguments must be valid Unicode");
        return 2;
    };
    let invocation = match parse(&args) {
        Ok(invocation) => invocation,
        Err(Other::Version) => {
            return crate::cli::print_stdout_line("bash", &format!("lajush {}, a bash-compatible shell", env!("CARGO_PKG_VERSION")));
        }
        Err(Other::Help) => {
            return crate::cli::print_stdout_line("bash", USAGE);
        }
        Err(Other::Usage(message, shows_usage)) => {
            eprintln!("bash: {message}{}", if shows_usage { format!("\n{USAGE}") } else { String::new() });
            return 2;
        }
    };
    let cap = match crate::config::Config::max_shell_tasks_from_env() {
        Ok(cap) => cap,
        Err(e) => {
            eprintln!("bash: {e}");
            return 2;
        }
    };
    #[cfg(target_os = "linux")]
    if let Some(direct) = invocation.only_command().and_then(crate::direct::Direct::of) {
        direct.take_place();
    }
    #[cfg(target_os = "linux")]
    if !invocation.is_interactive {
        crate::front::stand(&invocation.script.program(), invocation.is_login);
    }
    let files = inherited_files();
    let code = crate::driver::run(async {
        let name = invocation.name.clone().or_else(|| Some(shell_name.to_owned()));
        let spawner = crate::spawner::ShellTaskSpawner::new(cap);
        let mut shell = match crate::engine::new_process_shell(name, invocation.args.clone(), invocation.is_interactive, spawner).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("bash: cannot create shell: {e}");
                return 2;
            }
        };
        #[cfg(target_os = "linux")]
        if crate::front::is_behind() {
            crate::front::give_streams(shell.open_files_mut());
        }
        for (fd, file) in files {
            shell.open_files_mut().set_fd(fd, file);
        }
        let params = shell.default_exec_params();
        let source = brush_core::SourceInfo::from("bash");
        let options = shell.options_mut();
        options.login_shell = invocation.is_login;
        options.reads_env_file = shell_name != "sh";
        if invocation.is_interactive {
            options.enable_job_control = std::io::stdin().is_terminal();
        }
        options.read_commands_from_stdin = invocation.says_stdin;
        options.command_string_mode = matches!(invocation.script, Script::Command(_));
        for command in invocation.commands() {
            match shell.run_string(command, &source, &params).await {
                Ok(result) if result.is_success() => {}
                Ok(_) => return 2,
                Err(e) => {
                    eprintln!("bash: {e}");
                    return 2;
                }
            }
        }
        if !invocation.lists.is_empty() {
            return 0;
        }
        let _terminal = if invocation.is_interactive && shell.options().enable_job_control {
            brush_core::terminal::TerminalControl::acquire().ok()
        } else {
            None
        };
        if invocation.is_interactive && matches!(invocation.script, Script::Stdin) {
            shell.begin_session();
            crate::os_signals::begin_session();
        }
        let ended = match start_up(&mut shell, shell_name, &invocation).await {
            Ok(ended) => ended,
            Err(e) => {
                eprintln!("bash: {e}");
                return 2;
            }
        };
        let result = match &invocation.script {
            _ if ended.is_some() => Ok(ended.unwrap_or_default()),
            Script::Command(text) => shell.run_dash_c_command(text.as_str()).await,
            Script::File(path) => {
                let args = shell.current_shell_args().to_vec();
                shell.set_current_shell_name(shell_name.to_owned());
                shell.run_script(Path::new(path), args.into_iter()).await
            }
            Script::Stdin => shell.run_standard_input().await,
        };
        let status = match result {
            Ok(result) => result.exit_code.into(),
            Err(e) => {
                eprintln!("bash: {e}");
                2
            }
        };
        drop(params);
        crate::engine::end(shell, status).await;
        status
    });
    code.unwrap_or_else(|e| {
        eprintln!("bash: cannot start runtime: {e}");
        2
    })
}

/// Has a shell read the files it starts with, and become what only then it is: `sh`, or restricted. @returns the result of a file that ended it.
/// @param shell: the shell; @param shell_name: the name it was started under; @param invocation: its command line.
async fn start_up(
    shell: &mut crate::engine::Shell,
    shell_name: &str,
    invocation: &Invocation,
) -> Result<Option<brush_core::ExecutionResult>, brush_core::Error> {
    use brush_core::{ProfileLoadBehavior, RcLoadBehavior};
    let profile = if invocation.skips_profile { ProfileLoadBehavior::Skip } else { ProfileLoadBehavior::LoadDefault };
    let rc = match &invocation.rc_file {
        _ if invocation.skips_rc => RcLoadBehavior::Skip,
        Some(path) => RcLoadBehavior::LoadCustom(path.into()),
        None => RcLoadBehavior::LoadDefault,
    };
    if invocation.is_restricted || shell.options().real_effective_uid_mismatch {
        shell.funcs_mut().clear();
    }
    if invocation.wants_debugger {
        eprintln!("bash: warning: cannot start debugger; debugging mode disabled");
    }
    let ended = Box::pin(shell.load_config(&profile, &rc)).await?;
    if shell_name == "sh" {
        shell.set_posix_mode(true)?;
    }
    if invocation.is_restricted {
        shell.restrict()?;
    }
    Ok(ended)
}

/// The files above the standard three that this process was given open, which its shell has under the same numbers. To be asked before anything here opens files of its own.
/// They are closed to programs from here on: a program gets the files that its shell gives it, and no others.
#[cfg(unix)]
pub(crate) fn inherited_files() -> Vec<(i32, brush_core::openfiles::OpenFile)> {
    use std::os::fd::FromRawFd;
    let numbers = open_numbers().into_iter().filter(|&fd| fd > 2);
    // @param fd: a descriptor.
    let is_given = |&fd: &i32| {
        // SAFETY: plain numbers; a descriptor that is closed already gives -1.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 || flags & libc::FD_CLOEXEC != 0 {
            return false;
        }
        // SAFETY: as above.
        unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) };
        true
    };
    // @param fd: a descriptor that was given.
    let own = |fd: i32| {
        // SAFETY: nothing else in this process has a descriptor that programs would get.
        (fd, unsafe { std::fs::File::from_raw_fd(fd) }.into())
    };
    numbers.filter(is_given).map(own).collect()
}

/// The descriptors that this process has open. The system says at once which of the first ones are and, since Linux 6.2, how many there are at all; only if those are more is every one looked for.
#[cfg(unix)]
fn open_numbers() -> Vec<i32> {
    use std::os::unix::fs::MetadataExt;
    let mut asked: [libc::pollfd; 256] = std::array::from_fn(|fd| libc::pollfd { fd: fd as i32, events: 0, revents: 0 });
    // SAFETY: the list is as long as it says.
    let is_answered = unsafe { libc::poll(asked.as_mut_ptr(), asked.len() as libc::nfds_t, 0) } >= 0;
    let first: Vec<i32> = asked.iter().filter(|asked| is_answered && asked.revents & libc::POLLNVAL == 0).map(|asked| asked.fd).collect();
    if is_answered && std::fs::metadata("/proc/self/fd").is_ok_and(|listed| listed.size() == first.len() as u64) {
        return first;
    }
    let Ok(listed) = std::fs::read_dir("/proc/self/fd") else { return first };
    listed.filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok()).collect()
}

/// The files above the standard three that this process was given open: Windows numbers none.
#[cfg(not(unix))]
pub(crate) fn inherited_files() -> Vec<(i32, brush_core::openfiles::OpenFile)> {
    Vec::new()
}

impl Invocation {
    /// The command that a shell without any options is for: a program in there may be all that it takes.
    #[cfg(target_os = "linux")]
    fn only_command(&self) -> Option<&str> {
        let is_plain = self.set.is_empty() && self.shopt.is_empty() && self.lists.is_empty();
        let is_other = self.is_login || self.is_interactive || self.is_restricted || self.says_stdin || self.wants_debugger;
        match &self.script {
            Script::Command(text) if is_plain && !is_other && !crate::direct::is_guarded() => Some(text),
            _ => None,
        }
    }

    /// The commands that set the options and print the lists asked for, in order.
    fn commands(&self) -> Vec<String> {
        let mut commands = Vec::new();
        if !self.set.is_empty() {
            let words: Vec<String> = self.set.iter().map(|w| quote(w)).collect();
            commands.push(format!("set {}", words.join(" ")));
        }
        for (on, name) in &self.shopt {
            commands.push(format!("shopt {} {}", if *on { "-s" } else { "-u" }, quote(name)));
        }
        commands.extend(self.lists.iter().map(|&list| list.to_owned()));
        commands
    }
}

/// `word` single-quoted for the shell.
fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn shell_names_match_whatever_their_case() {
        assert_eq!(shell_name(Path::new("BASH.EXE")), Some("bash"));
        assert_eq!(shell_name(Path::new("/usr/bin/Sh")), Some("sh"));
        assert_eq!(shell_name(Path::new("bash")), Some("bash"));
        assert_eq!(shell_name(Path::new("sh.exe")), Some("sh"));
        #[cfg(windows)]
        assert_eq!(shell_name(Path::new(r"C:\Git\bin\BASH.EXE")), Some("bash"));
        assert_eq!(shell_name(Path::new("zsh")), None);
        assert_eq!(shell_name(Path::new("lajush.exe")), None);
        assert_eq!(shell_name(Path::new("bashful.exe")), None);
    }

    #[test]
    fn dash_c_takes_its_name_and_arguments() {
        let got = parse(&args(&["-c", "echo", "zero", "a", "b"])).unwrap();
        assert_eq!(got.script, Script::Command("echo".into()));
        assert_eq!((got.name.as_deref(), got.args), (Some("zero"), args(&["a", "b"])));
        let got = parse(&args(&["-lc", "echo"])).unwrap();
        assert_eq!((got.script, got.name), (Script::Command("echo".into()), None));
    }

    #[test]
    fn options_become_set_and_shopt() {
        let got = parse(&args(&["--login", "-e", "+x", "-o", "pipefail", "-O", "extglob", "+O", "failglob", "-c", ":"])).unwrap();
        assert_eq!(got.set, args(&["-e", "+x", "-o", "pipefail"]));
        assert_eq!(got.shopt, vec![(true, "extglob".to_owned()), (false, "failglob".to_owned())]);
    }

    #[test]
    fn long_options_need_one_dash_only() {
        let got = parse(&args(&["-norc", "-login", "-posix", "-c", ":"])).unwrap();
        assert_eq!((got.is_login, got.commands()), (true, args(&["set '-o' 'posix'"])));
        assert!(!parse(&args(&["-c", ":"])).unwrap().is_login);
    }

    #[test]
    fn an_option_without_its_name_asks_for_the_list() {
        for (option, command) in [("-o", "set -o"), ("+o", "set +o"), ("-O", "shopt"), ("+O", "shopt -p")] {
            assert_eq!(parse(&args(&[option])).unwrap().commands(), args(&[command]), "{option}");
        }
    }

    #[test]
    fn kinds_of_shells() {
        let got = parse(&args(&["--norc", "--rcfile", "f", "-ir", "-c", ":"])).unwrap();
        assert!(got.is_interactive && got.is_restricted && got.skips_rc && !got.is_login);
        assert_eq!(got.rc_file.as_deref(), Some("f"));
        let got = parse(&args(&["--restricted", "--debugger", "--noediting", "-s"])).unwrap();
        assert!(got.is_restricted && got.wants_debugger && got.says_stdin && !got.is_interactive);
    }

    #[test]
    fn scripts_come_from_files_or_stdin() {
        let got = parse(&args(&["s.sh", "x"])).unwrap();
        assert_eq!((got.script, got.name.as_deref(), got.args), (Script::File("s.sh".into()), Some("s.sh"), args(&["x"])));
        assert_eq!(parse(&args(&[])).unwrap().script, Script::Stdin);
        let got = parse(&args(&["-s", "p"])).unwrap();
        assert_eq!((got.script, got.args), (Script::Stdin, args(&["p"])));
        let got = parse(&args(&["--", "-x.sh"])).unwrap();
        assert_eq!(got.script, Script::File("-x.sh".into()));
    }

    #[test]
    fn usage_errors() {
        // @param list: the words.
        let usage = |list: &[&str]| match parse(&args(list)) {
            Err(Other::Usage(m, _)) => m,
            other => panic!("{list:?}: {other:?}"),
        };
        assert_eq!(usage(&["-c"]), "-c: option requires an argument");
        assert_eq!(usage(&["-Z"]), "-Z: invalid option");
        assert_eq!(usage(&["--bogus"]), "--bogus: invalid option");
        assert_eq!(usage(&["--rcfile"]), "rcfile: option requires an argument");
        assert_eq!(usage(&["--pretty-print"]), "--pretty-print: not supported");
        assert_eq!(parse(&args(&["--version"])), Err(Other::Version));
        assert_eq!(parse(&args(&["--version", "--help"])), Err(Other::Help));
        assert_eq!(usage(&["--version", "--bogus"]), "--bogus: invalid option");
    }
}
