//! `lajush.exe` copied as `bash.exe` takes bash's command line, the way coding agents and
//! other tools call Git Bash: `bash -c '<command>' [name [args]]`, `bash -lc ...`,
//! `bash script args`, or a script on standard input.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(30);

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// The lajush binary copied as `bash.exe`, once per test process.
fn bash_exe() -> &'static Path {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("lajush_bash_mode_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("bash.exe");
        std::fs::copy(env!("CARGO_BIN_EXE_lajush"), &exe).unwrap();
        exe
    })
}

#[cfg(windows)]
fn system_path() -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    format!(r"{root}\System32;{root}")
}

/// The system's own programs.
#[cfg(unix)]
fn system_path() -> String {
    "/usr/bin:/bin".into()
}

/// Runs `bash.exe` with `args` in `dir`, feeding `stdin` if given (else the null device).
fn bash(dir: &Path, args: &[&str], stdin: Option<&str>) -> Out {
    let mut child = Command::new(bash_exe())
        .args(args)
        .current_dir(dir)
        .env("PATH", system_path())
        .env_remove("PWD")
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bash.exe");
    let feeder = stdin.map(|text| {
        let mut w = child.stdin.take().unwrap();
        let bytes = text.as_bytes().to_vec();
        std::thread::spawn(move || {
            let _ = w.write_all(&bytes);
        })
    });
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let to = std::thread::spawn(move || {
        let mut s = String::new();
        so.read_to_string(&mut s).ok();
        s
    });
    let te = std::thread::spawn(move || {
        let mut s = String::new();
        se.read_to_string(&mut s).ok();
        s
    });
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().expect("wait") {
            break st;
        }
        if start.elapsed() > DEADLINE {
            child.kill().ok();
            panic!("bash.exe {args:?} did not finish within {DEADLINE:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if let Some(f) = feeder {
        f.join().unwrap();
    }
    Out { code: status.code(), stdout: to.join().unwrap(), stderr: te.join().unwrap() }
}

/// A fresh temporary directory, removed when dropped.
struct TempDir(PathBuf);

impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fresh_dir(name: &str) -> TempDir {
    let d = std::env::temp_dir().join(format!("lajush_bash_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    TempDir(d)
}

/// `C:\dir\f` as Git Bash writes it: `/c/dir/f`.
#[cfg(windows)]
fn msys(p: &Path) -> String {
    let s = p.to_str().unwrap().replace('\\', "/");
    let (drive, rest) = s.split_once(':').unwrap();
    format!("/{}{rest}", drive.to_ascii_lowercase())
}

/// `dir`'s real path the way `pwd -W` prints it: `C:/dir`.
#[cfg(windows)]
fn windows_form(dir: &Path) -> String {
    let real = std::fs::canonicalize(dir).unwrap();
    let text = real.to_str().unwrap();
    text.strip_prefix(r"\\?\").unwrap_or(text).replace('\\', "/")
}

#[test]
fn dash_c_takes_a_name_and_arguments() {
    let d = fresh_dir("dash_c");
    let o = bash(&d, &["-c", r#"echo "$0|$1|$2|$#""#, "zero", "a", "b c"], None);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "zero|a|b c|2\n"), "stderr: {}", o.stderr);
    let o = bash(&d, &["-c", "exit 7"], None);
    assert_eq!((o.code, o.stdout.as_str()), (Some(7), ""), "stderr: {}", o.stderr);
}

#[test]
fn option_clusters_and_long_options() {
    let d = fresh_dir("options");
    let o = bash(&d, &["-lc", "echo ok"], None);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "ok\n"), "stderr: {}", o.stderr);
    let o = bash(&d, &["--login", "--noprofile", "--norc", "-c", "echo ok"], None);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "ok\n"), "stderr: {}", o.stderr);
    let o = bash(&d, &["-ec", "false; echo not reached"], None);
    assert_eq!((o.code, o.stdout.as_str()), (Some(1), ""), "stderr: {}", o.stderr);
    let o = bash(&d, &["-o", "pipefail", "-c", "false | true; echo $?"], None);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "1\n"), "stderr: {}", o.stderr);
}

#[test]
fn bad_invocations_fail_with_status_2() {
    let d = fresh_dir("bad");
    let o = bash(&d, &["-c"], None);
    assert_eq!(o.code, Some(2), "stdout: {} stderr: {}", o.stdout, o.stderr);
    assert!(o.stderr.contains("-c: option requires an argument"), "{}", o.stderr);
    let o = bash(&d, &["-Z", "-c", "true"], None);
    assert_eq!(o.code, Some(2), "stdout: {} stderr: {}", o.stdout, o.stderr);
    assert!(o.stderr.contains("-Z: invalid option"), "{}", o.stderr);
}

#[test]
fn a_script_comes_from_a_file_or_standard_input() {
    let d = fresh_dir("script");
    std::fs::write(d.join("s.sh"), "echo \"$0 $1 $#\"\n").unwrap();
    let o = bash(&d, &["s.sh", "x"], None);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "s.sh x 1\n"), "stderr: {}", o.stderr);
    let o = bash(&d, &[], Some("echo one\necho two\nexit 4\n"));
    assert_eq!((o.code, o.stdout.as_str()), (Some(4), "one\ntwo\n"), "stderr: {}", o.stderr);
    let o = bash(&d, &["-s", "p", "q"], Some("echo \"$1$2\"\n"));
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "pq\n"), "stderr: {}", o.stderr);
}

/// Programs whose lines end in a carriage return too, given as a file, on standard input and after `-c`: the bash of Git for Windows reads them as if that was not there, and leaves it in data. A substitution loses one before each of its last line ends. Elsewhere the scripts are asked without it, for the other answers are the same, but for those that make a program with one themselves.
#[test]
fn carriage_returns_are_no_part_of_a_program_on_windows() {
    let known: serde_json::Value = serde_json::from_str(include_str!("shell/returns.json")).unwrap();
    // @param text: a program.
    let shown = |text: &str| if cfg!(windows) { text.to_owned() } else { text.replace('\r', "") };
    let d = fresh_dir("returns");
    for (name, text) in known["files"].as_object().unwrap() {
        let text = text.as_str().unwrap();
        std::fs::write(d.join(name), if name == "src.sh" { shown(text) } else { text.to_owned() }).unwrap();
    }
    for case in known["cases"].as_array().unwrap() {
        let text = shown(case["text"].as_str().unwrap());
        if !cfg!(windows) && case["only"].is_string() {
            continue;
        }
        let (out, status) = (case["out"].as_str().unwrap(), case["status"].as_i64().and_then(|status| i32::try_from(status).ok()));
        std::fs::write(d.join("s.sh"), &text).unwrap();
        let mut ways = vec![(bash(&d, &["s.sh"], None), out), (bash(&d, &["-c", &text], None), out)];
        let out_of_stdin = case["out_of_stdin"].as_str();
        if cfg!(windows) || out_of_stdin.is_none() {
            ways.push((bash(&d, &[], Some(&text)), out_of_stdin.unwrap_or(out)));
        }
        for (way, (said, out)) in ways.iter().enumerate() {
            assert_eq!((said.code, said.stdout.as_str()), (status, *out), "way {way} of {text:?}: {}", said.stderr);
        }
    }
}

/// What reads its input piece by piece finds the same in it as whole: lines and runs may be longer than a piece, or go from one into the next.
#[test]
fn pieces_of_an_input_make_no_difference() {
    let d = fresh_dir("pieces");
    let lengths = [65_535, 65_536, 65_537, 3, 0, 131_072, 65_530, 200_000, 1];
    let mut text = Vec::new();
    for (number, length) in lengths.iter().enumerate() {
        text.extend((0..*length).map(|at| b"abcdefghijklmnopqrstuvwxyz0123456789"[(at * 7 + number) % 36]));
        text.push(b'\n');
    }
    text.extend(b"no end");
    std::fs::write(d.join("f"), &text).unwrap();
    let turned: Vec<Vec<u8>> = text.split(|byte| *byte == b'\n').map(|line| line.iter().rev().copied().collect()).collect();
    let turned = String::from_utf8(turned.join(&b'\n')).unwrap();
    let mut runs = String::new();
    let mut at = 0;
    for line in text.split(|byte| *byte == b'\n') {
        if line.len() >= 4 {
            runs += &format!("{at:7} {}\n", std::str::from_utf8(line).unwrap());
        }
        at += line.len() + 1;
    }
    for (command, out) in [("rev f", &turned), ("rev < f", &turned), ("strings -t d f", &runs), ("cat f | strings -t d", &runs)] {
        let said = bash(&d, &["-c", command], None);
        assert!(said.code == Some(0) && said.stdout == *out, "{command}: {:?} {} {}", said.code, said.stdout.len(), said.stderr);
    }
}

/// `sed` replaces a fixed text in many lines at once where it can; with an address it goes line by line, and has to say the same.
#[test]
fn a_replacement_in_many_lines_is_the_one_in_each() {
    let d = fresh_dir("swaps");
    let mut seed = 7_u64;
    for round in 0..6 {
        let mut text = Vec::new();
        for _ in 0..3000 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            text.push(b"aaabbc \n"[(seed >> 60) as usize % 8]);
        }
        if round % 2 == 0 {
            text.push(b'\n');
        }
        std::fs::write(d.join("f"), &text).unwrap();
        std::fs::write(d.join("g"), &text[..text.len() / 2]).unwrap();
        for swaps in
            ["s/ab/X/", "s/ab/X/g", "s/a/aa/g", "s/ab//g;s/c/ab/", "s/b/<&>/g", "s/a/x\\ny/", "s/ /b/;s/bb/a/g;s/aa/ /", "s/abc/&/g;s/q/z/"]
        {
            let each = swaps.split(';').map(|swap| format!("1,$ {swap}")).collect::<Vec<_>>().join(";");
            for (options, files) in [("", "f"), ("", "f g"), ("-s", "f g"), ("", "- < f"), ("-i", "h; cat h")] {
                // @param script: what `sed` is to do.
                let said = |script: &str| bash(&d, &["-c", &format!("cp f h; sed {options} '{script}' {files}")], None);
                let (all, one) = (said(swaps), said(&each));
                assert!(all.code == one.code && all.stdout == one.stdout, "sed {options} '{swaps}' {files}: {:?} {}", all.code, all.stderr);
                assert!(all.stdout.len() > 100, "{}", all.stderr);
            }
        }
    }
}

#[test]
fn the_exit_trap_runs_however_the_script_is_given() {
    let d = fresh_dir("exit_trap");
    for (script, code, stdout) in [
        ("trap 'echo bye:$?' EXIT\necho hi\n", 0, "hi\nbye:0\n"),
        ("trap 'echo bye:$?' EXIT\nexit 4\n", 4, "bye:4\n"),
        ("trap 'exit 7' EXIT\nexit 4\n", 7, ""),
    ] {
        std::fs::write(d.join("t.sh"), script).unwrap();
        for (args, stdin) in [(vec!["-c", script], None), (vec!["t.sh"], None), (vec![], Some(script))] {
            let o = bash(&d, &args, stdin);
            assert_eq!((o.code, o.stdout.as_str()), (Some(code), stdout), "{args:?} stderr: {}", o.stderr);
        }
    }
}

/// Whoever reads what a script writes does not wait for what it left in the background, if that writes elsewhere.
#[test]
fn work_that_writes_elsewhere_holds_nobody_up() {
    let d = fresh_dir("elsewhere");
    std::fs::write(d.join("work.sh"), "sleep 25; echo x\n").unwrap();
    for command in [
        "(sleep 25; echo x) >/dev/null 2>&1 &",
        "{ sleep 25; echo x; } >/dev/null 2>&1 &",
        "f() { sleep 25; echo x; }; f >/dev/null 2>&1 &",
        "while sleep 25; do break; done >/dev/null 2>&1 &",
        "eval 'sleep 25; echo x' >/dev/null 2>&1 &",
        ". ./work.sh >/dev/null 2>&1 &",
        "sleep 25 2>&1 | (cat; echo x) >/dev/null 2>&1 &",
        "((sleep 25; echo x) >/dev/null 2>&1) &",
        "((sleep 25; echo x) &) >/dev/null 2>&1;",
        "coproc sleep 25 2>/dev/null;",
        "(exec >/dev/null 2>&1; sleep 25; echo x) &",
        "x=$( (sleep 25; echo x) >/dev/null 2>&1 & );",
    ] {
        let start = Instant::now();
        let o = bash(&d, &["-c", &format!("{command} echo done")], None);
        assert_eq!((o.code, o.stdout.as_str(), o.stderr.as_str()), (Some(0), "done\n", ""), "{command}");
        assert!(start.elapsed() < Duration::from_secs(15), "{command}: {:?}", start.elapsed());
    }
}

/// The shape of a coding agent's tool call: source the shell snapshot by its MSYS path, run
/// the command, and leave the working directory in a file named by its MSYS path.
#[cfg(windows)]
#[test]
fn agent_tool_call_shape() {
    let d = fresh_dir("tool_call");
    let snapshot = d.join("snapshot.sh");
    std::fs::write(&snapshot, "f() { echo from-snapshot; }\nexport SNAP=1\n").unwrap();
    let cwd_file = d.join("cwd.txt");
    let command = format!(
        "source {} 2>/dev/null || true && \\builtin shopt -u extglob 2>/dev/null || true && \
         {{ eval 'f; echo $SNAP' < /dev/null; }} && {{ case ${{PWD-}} in /?|/?/*|//*) false;; esac \
         && pwd -PW 2>/dev/null >| '{cwd}' || pwd -P >| '{cwd}'; }}",
        msys(&snapshot),
        cwd = msys(&cwd_file),
    );
    let o = bash(&d, &["-c", &command], None);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "from-snapshot\n1\n"), "stderr: {}", o.stderr);
    let cwd = std::fs::read_to_string(&cwd_file).unwrap();
    assert_eq!(cwd, format!("{}\n", windows_form(&d)));
}

/// Commands lajush runs by starting itself again (`timeout`, bundled `factor`) work
/// under the name `bash.exe` too.
#[test]
fn commands_lajush_starts_itself_for_still_run() {
    let d = fresh_dir("self");
    #[cfg(windows)]
    let (program, hi) = ("cmd /c echo hi", "hi\r\n");
    #[cfg(unix)]
    let (program, hi) = ("/bin/echo hi", "hi\n");
    let o = bash(&d, &["-c", &format!("timeout 20 {program}; factor 6")], None);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), format!("{hi}6: 2 3\n").as_str()), "stderr: {}", o.stderr);
    let o = bash(&d, &["-c", "bash -c 'echo $0 $1' x y; sh -c 'echo $0'"], None);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "x y\nsh\n"), "stderr: {}", o.stderr);
}

/// A script is one whatever its name: `worker` and `factor` are also what lajush calls work of its own, which it starts itself for.
#[test]
fn names_of_its_own_work_are_free_for_scripts() {
    let d = fresh_dir("names");
    for name in ["worker", "core", "factor", "bash", "timeout-run"] {
        std::fs::write(d.join(name), "echo script $1\n").unwrap();
        let o = bash(&d, &[name, "x"], None);
        assert_eq!((o.code, o.stdout.as_str()), (Some(0), "script x\n"), "{name}: {}", o.stderr);
    }
    let o = bash(&d, &["-c", "factor 6; timeout 9 factor 9; bash -c 'echo inner'; bash factor y"], None);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "6: 2 3\n9: 3 3\ninner\nscript y\n"), "{}", o.stderr);
}

/// An interactive shell reads its startup file, goes on after an error, keeps aliases and says what it is.
#[test]
fn an_interactive_shell() {
    let d = fresh_dir("interactive");
    std::fs::write(d.join("rc"), "alias hi='echo hello'\nPS1=; PS2=\nx=from-rc\n").unwrap();
    let o = bash(&d, &["--rcfile", "rc", "-i", "-c", "case $- in *i*) echo $x;; esac"], None);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "from-rc\n"), "{}", o.stderr);
    let o = bash(&d, &["--rcfile", "rc", "-i"], Some("hi\n: ${none?gone}\nhi again\nfor i in 1 2\ndo echo $i\ndone\nexit 3\n"));
    assert_eq!((o.code, o.stdout.as_str()), (Some(3), "hello\nhello again\n1\n2\n"), "{}", o.stderr);
    assert!(o.stderr.contains("none: gone"), "{}", o.stderr);
    let o = bash(&d, &["--rcfile", "rc"], Some("echo ${x-none}\nread y\ndata\necho $y\n"));
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "none\ndata\n"), "{}", o.stderr);
}

/// A restricted shell refuses what bash's refuses, and goes on.
#[test]
fn a_restricted_shell() {
    let d = fresh_dir("restricted");
    std::fs::write(d.join("f"), "echo sourced\n").unwrap();
    for command in ["cd /", "PATH=/x", "unset PATH", "./f", "echo x > new", "exec ls", ". ./f", "command -p ls", "hash -p /x y"] {
        let o = bash(&d, &["-r", "-c", &format!("{command}\necho $?")], None);
        assert!(o.stderr.contains("restricted") || o.stderr.contains("readonly"), "{command}: {:?} {:?}", o.stdout, o.stderr);
        assert_ne!(o.stdout, "0\n", "{command}");
    }
    assert!(!d.join("new").exists());
    let o = bash(&d, &["-r", "-c", "echo a | tr a b; x=$(echo c); echo $x; cat < f"], None);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "b\nc\necho sourced\n"), "{}", o.stderr);
}

/// A shell on a terminal of its own.
#[cfg(target_os = "linux")]
struct Terminal {
    screen: std::fs::File,
    shell: std::process::Child,
    seen: String,
}

#[cfg(target_os = "linux")]
impl Terminal {
    /// Starts it, its prompt `P> `. @param dir: the folder it runs in.
    fn start(dir: &Path) -> Self {
        use std::os::fd::FromRawFd;
        use std::os::unix::process::CommandExt;
        let (mut screen, mut keys) = (0, 0);
        let none = std::ptr::null_mut::<libc::c_char>();
        // SAFETY: both numbers are written before they are read, and nothing else is asked for.
        assert_eq!(unsafe { libc::openpty(&raw mut screen, &raw mut keys, none.cast(), none.cast(), none.cast()) }, 0);
        // SAFETY: the call above opened both, and nothing else has them.
        let (screen, keys) = unsafe { (std::fs::File::from_raw_fd(screen), std::fs::File::from_raw_fd(keys)) };
        let mut command = Command::new(bash_exe());
        command.args(["--norc", "--noediting", "-i"]).current_dir(dir).env_clear();
        command.envs([("PATH", "/usr/bin:/bin"), ("PS1", "P> "), ("TERM", "dumb"), ("LC_ALL", "C.UTF-8")]).env("HOME", dir);
        command.stdin(keys.try_clone().unwrap()).stdout(keys.try_clone().unwrap()).stderr(keys);
        // SAFETY: both calls are safe between fork and exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let shell = command.spawn().unwrap();
        // SAFETY: the descriptor is open; reads of it give up when there is nothing to read.
        unsafe { libc::fcntl(std::os::fd::AsRawFd::as_raw_fd(&screen), libc::F_SETFL, libc::O_NONBLOCK) };
        let mut terminal = Self { screen, shell, seen: String::new() };
        terminal.wait_for("P> ");
        terminal
    }

    /// Waits until the screen has shown a text since the last wait. @param text: the text. @returns what it showed up to the end of that.
    fn wait_for(&mut self, text: &str) -> String {
        let start = Instant::now();
        loop {
            if let Some(at) = self.seen.find(text) {
                let rest = self.seen.split_off(at + text.len());
                return std::mem::replace(&mut self.seen, rest);
            }
            assert!(start.elapsed() < DEADLINE, "no {text:?} in {:?}", self.seen);
            let mut bytes = [0; 4096];
            match self.screen.read(&mut bytes) {
                Ok(read) if read > 0 => self.seen.push_str(&String::from_utf8_lossy(&bytes[..read]).replace('\r', "")),
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    /// Types keys. @param keys: the keys.
    fn press(&mut self, keys: &str) {
        self.screen.write_all(keys.as_bytes()).unwrap();
    }

    /// Runs a command. @param line: the command. @returns what it printed, before the next prompt.
    fn run(&mut self, line: &str) -> String {
        self.press(&format!("{line}\n"));
        let said = self.wait_for("\nP> ");
        let said = said.strip_suffix("P> ").unwrap();
        said.split_once('\n').map(|(_, said)| said.to_owned()).unwrap()
    }
}

/// On a terminal ^C ends what runs and not the shell, ^Z stops a program, and `fg` goes on with it.
#[cfg(target_os = "linux")]
#[test]
fn keys_on_a_terminal() {
    let d = fresh_dir("terminal");
    let mut t = Terminal::start(&d);
    assert_eq!(t.run("echo one; echo two"), "one\ntwo\n");
    for busy in [
        "/bin/sleep 60",
        "sleep 60",
        "while :; do :; done",
        "for i in 1 2; do /bin/sleep 60; done",
        "(/bin/sleep 60; echo no); echo no",
        "cat",
    ] {
        t.press(&format!("{busy}\n"));
        t.wait_for("\n");
        std::thread::sleep(Duration::from_millis(300));
        t.press("\x03");
        let said = t.wait_for("P> ");
        assert!(!said.contains("no\n"), "{busy}: {said:?}");
        assert_eq!(t.run("echo status $?"), "status 130\n", "{busy}");
    }
    t.press("half a line\x03");
    t.wait_for("P> ");
    t.press("/bin/sleep 61\n");
    t.wait_for("\n");
    std::thread::sleep(Duration::from_millis(300));
    t.press("\x1a");
    t.wait_for("Stopped");
    t.wait_for("P> ");
    assert!(t.run("jobs").contains("/bin/sleep 61"));
    t.press("fg\n");
    t.wait_for("/bin/sleep 61\n");
    std::thread::sleep(Duration::from_millis(300));
    t.press("\x03");
    t.wait_for("P> ");
    assert_eq!(t.run("jobs; echo none"), "none\n");
    t.press("exit 5\n");
    assert_eq!(t.shell.wait().unwrap().code(), Some(5));
}

/// A hook: `bash -c "<program>"` with JSON on standard input, read by the program.
#[test]
fn dash_c_passes_standard_input_on() {
    let d = fresh_dir("hook");
    let o = bash(&d, &["-c", "cat"], Some("{\"tool\":\"x\"}\n"));
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "{\"tool\":\"x\"}\n"), "stderr: {}", o.stderr);
}

#[test]
fn a_shell_named_sh_starts_in_posix_mode() {
    let dir = fresh_dir("sh");
    let script = "shopt -qo posix && echo posix; sh -c 'shopt -qo posix && echo posix; export -Z; echo on'; echo $?; bash -c 'shopt -qo posix; echo $?'";
    let got = bash(&dir, &["-c", script], None);
    assert_eq!((got.code, got.stdout.as_str()), (Some(0), "posix\n2\n1\n"), "{}", got.stderr);
}
