//! End-to-end checks of the bash engine through `lajush run`.
//!
//! Every test runs the real binary with PATH limited to the Windows system
//! folders, the way an agent launches it: no Git Bash or other GNU tools can
//! stand in for a missing built-in. Each run has its own deadline, because
//! `lajush run` has no timeout of its own yet.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(30);

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn system_path() -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    format!(r"{root}\System32;{root}")
}

/// Runs the lajush binary with `args` in `dir`, killing it at the deadline.
fn lajush_in(dir: &Path, args: &[&str]) -> Out {
    lajush_env(dir, args, &[])
}

/// Like [`lajush_in`], with extra environment variables.
fn lajush_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Out {
    let mut child = Command::new(env!("CARGO_BIN_EXE_lajush"))
        .args(args)
        .current_dir(dir)
        .envs(env.iter().copied())
        .env("PATH", system_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn lajush");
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
            panic!("lajush {args:?} did not finish within {DEADLINE:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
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
    let d = std::env::temp_dir().join(format!("lajush_test_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    TempDir(d)
}

fn run(name: &str, cmd: &str) -> Out {
    lajush_in(&fresh_dir(name), &["run", cmd])
}

#[test]
fn bash_control_flow_runs() {
    let o = run("for", "for i in 1 2 3; do echo n$i; done");
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "n1\nn2\nn3\n"), "stderr: {}", o.stderr);
}

#[test]
fn gnu_names_resolve_to_bundled_commands_not_system32() {
    let o = run("gnu_names", "type -t sort expand seq cat ls head");
    assert_eq!(o.stdout, "builtin\n".repeat(6), "stderr: {}", o.stderr);
}

#[test]
fn skip_listed_names_stay_native() {
    let o = run("native_names", "type -t whoami hostname more");
    assert_eq!(o.stdout, "file\n".repeat(3), "stderr: {}", o.stderr);
}

#[test]
fn bundled_sort_has_gnu_flags() {
    let o = run("sort", r"printf 'a\nc\nb\n' | sort -r");
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "c\nb\na\n"), "stderr: {}", o.stderr);
}

#[test]
fn bundled_commands_work_mid_pipeline() {
    let o = run("pipeline", "seq 5 | sort -r | head -n 2");
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "5\n4\n"), "stderr: {}", o.stderr);
}

#[test]
fn pipeline_ends_when_reader_exits_early() {
    let o = run("yes_head", "yes | head -n 1");
    assert_eq!(o.stdout, "y\n", "stderr: {}", o.stderr);
}

#[test]
fn redirect_writes_into_shell_working_dir() {
    let d = fresh_dir("redirect");
    let o = lajush_in(&d, &["run", "seq 3 > out.txt && cat out.txt"]);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "1\n2\n3\n"), "stderr: {}", o.stderr);
    assert_eq!(std::fs::read_to_string(d.join("out.txt")).unwrap(), "1\n2\n3\n");
}

#[test]
fn cd_applies_to_later_commands() {
    let d = fresh_dir("cd");
    std::fs::create_dir(d.join("sub")).unwrap();
    std::fs::write(d.join("sub").join("f.txt"), "hello\n").unwrap();
    let o = lajush_in(&d, &["run", "cd sub && cat f.txt"]);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "hello\n"), "stderr: {}", o.stderr);
}

#[test]
fn windows_paths_work_with_forward_slashes_and_quoted_backslashes() {
    let d = fresh_dir("winpath");
    let f = d.join("f.txt");
    std::fs::write(&f, "content\n").unwrap();
    let back = f.to_string_lossy().into_owned();
    let fwd = back.replace('\\', "/");
    for cmd in [format!("cat {fwd}"), format!("cat '{back}'")] {
        let o = lajush_in(&d, &["run", &cmd]);
        assert_eq!((o.code, o.stdout.as_str()), (Some(0), "content\n"), "{cmd}: stderr {}", o.stderr);
    }
}

#[test]
fn unquoted_windows_paths_work() {
    let d = fresh_dir("winpath_unquoted");
    std::fs::create_dir(d.join("sub")).unwrap();
    std::fs::create_dir(d.join("dir")).unwrap();
    std::fs::write(d.join("sub").join("f.txt"), "SUB\n").unwrap();
    std::fs::write(d.join("dir").join("f.txt"), "DIR\n").unwrap();
    std::fs::write(d.join("dir").join("g.txt"), "G\n").unwrap();
    std::fs::write(d.join("build.cmd"), "@echo BUILD-RAN\r\n").unwrap();
    std::fs::create_dir_all(d.join("node_modules").join("@types")).unwrap();
    std::fs::write(d.join("node_modules").join("@types").join("x.d.ts"), "TYPES\n").unwrap();
    let abs = d.to_string_lossy().into_owned();
    for (cmd, expected) in [
        (format!(r"cat {abs}\sub\f.txt"), "SUB\n"),
        (r"cat sub\f.txt".to_string(), "SUB\n"),
        (r"cmd /c .\build.cmd".to_string(), "BUILD-RAN\r\n"),
        (format!(r"cmd /c type {abs}\dir\f.txt"), "DIR\n"),
        (format!(r"cd {abs}\dir\ && cat f.txt"), "DIR\n"),
        (r"cat node_modules\@types\x.d.ts".to_string(), "TYPES\n"),
        (r"[[ a.b =~ a\.b ]] && echo yes || echo no".to_string(), "yes\n"),
        (r"case a.b in a\.b) echo yes;; *) echo no;; esac".to_string(), "yes\n"),
        (r"case axb in a\.b) echo yes;; *) echo no;; esac".to_string(), "no\n"),
    ] {
        let o = lajush_in(&d, &["run", &cmd]);
        assert_eq!((o.code, o.stdout.as_str()), (Some(0), expected), "{cmd}: stderr {}", o.stderr);
    }
    let o = lajush_in(&d, &["run", &format!(r"ls {abs}\dir\*.txt")]);
    assert_eq!(o.code, Some(0), "stderr {}", o.stderr);
    assert!(o.stdout.contains("f.txt") && o.stdout.contains("g.txt") && o.stdout.lines().count() == 2, "{:?}", o.stdout);
}

#[test]
fn escaped_backslashes_keep_bash_meaning() {
    let o = run("tr_cr", r"printf 'a\r\n' | tr -d \\r | wc -c");
    assert_eq!((o.code, o.stdout.trim()), (Some(0), "2"), "stderr: {}", o.stderr);
}

#[test]
fn variable_followed_by_windows_path_works() {
    let d = fresh_dir("winpath_var");
    std::fs::create_dir(d.join("sub")).unwrap();
    std::fs::write(d.join("sub").join("f.txt"), "VAR\n").unwrap();
    let abs = d.to_string_lossy().into_owned();
    let o = lajush_env(&d, &["run", r"cat $LAJUSH_TEST_DIR\sub\f.txt"], &[("LAJUSH_TEST_DIR", &abs)]);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "VAR\n"), "stderr: {}", o.stderr);
}

#[test]
fn write_to_unquoted_windows_path_lands_in_the_right_place() {
    let d = fresh_dir("winpath_write");
    let target = d.join("out.txt");
    let o = lajush_in(&d, &["run", &format!("echo hi > {}", target.to_string_lossy())]);
    assert_eq!(o.code, Some(0), "stderr {}", o.stderr);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "hi\n");
    let names: Vec<_> = std::fs::read_dir(&*d).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, vec![std::ffi::OsString::from("out.txt")], "no mangled extra file");
}

#[test]
fn arguments_with_spaces_survive_the_relaunch() {
    let d = fresh_dir("spaces");
    let o = lajush_in(&d, &["run", "seq 2 > 'a b.txt' && cat 'a b.txt'"]);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "1\n2\n"), "stderr: {}", o.stderr);
    assert!(d.join("a b.txt").exists());
}

#[test]
fn failing_bundled_command_reports_on_stderr_under_its_own_name() {
    let o = run("ls_fail", "ls C:/no/such/dir");
    assert_eq!(o.code, Some(2));
    assert_eq!(o.stdout, "");
    assert!(
        o.stderr.starts_with("ls: cannot access 'C:/no/such/dir': No such file or directory"),
        "stderr: {:?}",
        o.stderr
    );
}

#[test]
fn not_yet_built_in_names_never_reach_system32() {
    for (cmd, name) in [("find .", "find"), ("timeout 1 echo hi", "timeout")] {
        let o = run(name, cmd);
        assert_eq!(o.code, Some(127), "{cmd}");
        assert_eq!(o.stdout, "", "{cmd}");
        assert!(o.stderr.contains(&format!("lajush: {name} is not built in yet")), "{cmd}: {:?}", o.stderr);
    }
}

#[test]
fn exit_status_passes_through() {
    assert_eq!(run("exit7", "exit 7").code, Some(7));
}

#[test]
fn syntax_error_is_reported_not_panicked() {
    let o = run("syntax", "if then");
    assert_eq!(o.code, Some(2));
    assert!(!o.stderr.is_empty());
    assert!(!o.stderr.contains("panicked"), "{:?}", o.stderr);
    assert!(!o.stderr.contains("usage:"), "came from the CLI, not the engine: {:?}", o.stderr);
}

#[test]
fn unknown_command_exits_127_naming_it() {
    let o = run("unknown", "nosuch_cmd_xyz");
    assert_eq!(o.code, Some(127));
    assert!(o.stderr.contains("nosuch_cmd_xyz"), "{:?}", o.stderr);
}

#[test]
fn run_without_command_prints_usage() {
    let o = lajush_in(&fresh_dir("run_noarg"), &["run"]);
    assert_eq!(o.code, Some(2));
    assert!(o.stderr.contains("usage: lajush"));
}

#[test]
fn bundled_name_as_first_argument_runs_that_command() {
    let o = lajush_in(&fresh_dir("busybox"), &["ls", "C:/no/such/dir"]);
    assert_eq!(o.code, Some(2));
    assert!(o.stderr.starts_with("ls: cannot access 'C:/no/such/dir'"), "{:?}", o.stderr);
}

#[test]
fn unknown_first_argument_prints_usage() {
    let o = lajush_in(&fresh_dir("unknown_arg"), &["nosuch"]);
    assert_eq!(o.code, Some(2));
    assert!(o.stderr.contains("usage: lajush"));
}
