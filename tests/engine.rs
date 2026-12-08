//! End-to-end checks of the bash engine through `lajush run`.
//!
//! Every test runs the real binary with PATH limited to the Windows system
//! folders, the way an agent launches it: no Git Bash or other GNU tools can
//! stand in for a missing built-in. Each run has its own deadline, because
//! `lajush run` has no timeout of its own yet.

use std::io::{Read, Write};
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
    let raw = lajush_raw(dir, args, env, None);
    Out {
        code: raw.code,
        stdout: String::from_utf8_lossy(&raw.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&raw.stderr).into_owned(),
    }
}

/// Exit status and exact output bytes of one run.
struct RawOut {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Runs the lajush binary with `args` in `dir`, feeding `stdin` if given
/// (else the null device), killing it at the deadline.
fn lajush_raw(dir: &Path, args: &[&str], env: &[(&str, &str)], stdin: Option<&[u8]>) -> RawOut {
    let mut child = Command::new(env!("CARGO_BIN_EXE_lajush"))
        .args(args)
        .current_dir(dir)
        .envs(env.iter().copied())
        .env("PATH", system_path())
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn lajush");
    let feeder = stdin.map(|bytes| {
        let mut w = child.stdin.take().unwrap();
        let bytes = bytes.to_vec();
        std::thread::spawn(move || {
            let _ = w.write_all(&bytes);
        })
    });
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let to = std::thread::spawn(move || {
        let mut b = Vec::new();
        so.read_to_end(&mut b).ok();
        b
    });
    let te = std::thread::spawn(move || {
        let mut b = Vec::new();
        se.read_to_end(&mut b).ok();
        b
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
    if let Some(f) = feeder {
        f.join().unwrap();
    }
    RawOut { code: status.code(), stdout: to.join().unwrap(), stderr: te.join().unwrap() }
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
fn backslash_before_a_command_name_runs_the_command() {
    for script in [r"\echo hi", r"\builtin echo hi", "cat <<\\EOF\nhi\nEOF"] {
        let o = run("backslash_cmd", script);
        assert_eq!((o.code, o.stdout.as_str()), (Some(0), "hi\n"), "{script}: stderr {}", o.stderr);
    }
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
fn windows_paths_inside_command_substitution_work() {
    let d = fresh_dir("winpath_cmdsub");
    std::fs::create_dir(d.join("sub")).unwrap();
    std::fs::write(d.join("sub").join("f.txt"), "SUB\n").unwrap();
    for (cmd, expected) in [
        (r"echo $(cat sub\f.txt)", "SUB\n"),
        (r#"echo "$(cat sub\f.txt)""#, "SUB\n"),
        (r#"echo "got: $(cat sub\f.txt)""#, "got: SUB\n"),
        (r"x=$(cat sub\f.txt); echo $x", "SUB\n"),
        (r"echo $(echo $(cat sub\f.txt))", "SUB\n"),
    ] {
        let o = lajush_in(&d, &["run", cmd]);
        assert_eq!((o.code, o.stdout.as_str()), (Some(0), expected), "{cmd}: stderr {}", o.stderr);
    }
    // A heredoc body is written exactly as typed.
    let o = lajush_in(&d, &["run", "cat > s.sh <<'EOF'\necho $(cat sub\\f.txt)\nEOF"]);
    assert_eq!(o.code, Some(0), "stderr {}", o.stderr);
    assert_eq!(std::fs::read(d.join("s.sh")).unwrap(), b"echo $(cat sub\\f.txt)\n");
    // So is a heredoc inside a substitution, as in `git commit -m "$(cat <<'EOF' …)"`.
    let o = lajush_in(&d, &["run", "printf %s \"$(cat <<'EOF'\nFix sub\\f.txt\nEOF\n)\""]);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "Fix sub\\f.txt"), "stderr {}", o.stderr);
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

#[test]
fn short_descriptions_are_one_line_each() {
    let o = run("help_d", "help -d ls find cat echo");
    assert_eq!(o.code, Some(0), "stderr: {}", o.stderr);
    let names: Vec<_> = o.stdout.lines().map(|l| l.split(" - ").next().unwrap_or_default()).collect();
    assert_eq!(names, ["ls", "find", "cat", "echo"], "{:?}", o.stdout);
}

// ---- in-process `cat`: behaves like the bundled `lajush cat`, except for ----
// ---- the deliberate differences its tests name                          ----

#[test]
fn cat_runs_in_process() {
    let o = run("cat_help", "help -d cat");
    assert_eq!(o.code, Some(0), "stderr: {}", o.stderr);
    assert!(o.stdout.starts_with("cat - ") && !o.stdout.contains("bundled"), "{:?}", o.stdout);
}

/// Files covering line endings, binary bytes and awkward names.
fn cat_fixture(name: &str) -> TempDir {
    let d = fresh_dir(name);
    std::fs::create_dir(d.join("sub")).unwrap();
    for (file, bytes) in [
        ("a.txt", &b"alpha\n"[..]),
        ("b.txt", b"beta"),
        ("empty.txt", b""),
        ("crlf.txt", b"x\r\ny\r\n"),
        ("bin.dat", b"\0\xff\xfe\n\0z"),
        ("a b.txt", b"spaced\n"),
        ("-n", b"dash-n\n"),
        ("sub/f.txt", b"SUB\n"),
        ("blanks.txt", b"\n\na\n\n\n\nb\n\n"),
        ("cr.txt", b"x\ry\r"),
        ("tabs.txt", b"\ta\tb\t\n"),
    ] {
        std::fs::write(d.join(file), bytes).unwrap();
    }
    std::fs::write(d.join("all.dat"), (0..=255u8).collect::<Vec<_>>()).unwrap();
    d
}

/// A missing file is reported with the POSIX wording agents expect (the
/// bundled copy used the Windows text) and skipped; usage errors name the
/// option and print nothing.
#[test]
fn cat_reports_missing_files_and_bad_options() {
    let d = cat_fixture("cat_errors");
    let o = lajush_in(&d, &["run", r"cat a.txt nope 'no pe' sub\nope.txt b.txt"]);
    assert_eq!((o.code, o.stdout.as_str()), (Some(1), "alpha\nbeta"), "stderr: {}", o.stderr);
    assert_eq!(
        o.stderr,
        "cat: nope: No such file or directory\ncat: 'no pe': No such file or directory\n\
         cat: sub\\nope.txt: No such file or directory\n"
    );
    for (script, named) in [("cat -x a.txt", "-- 'x'"), ("cat --foo a.txt", "'--foo'"), ("cat --num a.txt", "'--num'")] {
        let o = lajush_in(&d, &["run", script]);
        assert_eq!((o.code, o.stdout.as_str()), (Some(1), ""), "{script}: stderr {}", o.stderr);
        assert!(o.stderr.starts_with("cat: ") && o.stderr.contains(named), "{script}: {:?}", o.stderr);
    }
}

/// Asserts that `lajush run <script>` in `dir` gives the same status, stdout
/// bytes and stderr as the bundled `lajush cat <args>` in `bundled_dir`.
fn assert_same_as_bundled(dir: &Path, script: &str, bundled_dir: &Path, args: &[&str], stdin: Option<&[u8]>) {
    assert_same_as_bundled_command(dir, script, bundled_dir, "cat", args, stdin);
}

/// Asserts that `lajush run <script>` in `dir` gives the same status, stdout
/// bytes and stderr as the bundled `lajush <command> <args>` in `bundled_dir`.
fn assert_same_as_bundled_command(
    dir: &Path,
    script: &str,
    bundled_dir: &Path,
    command: &str,
    args: &[&str],
    stdin: Option<&[u8]>,
) {
    let ours = lajush_raw(dir, &["run", script], &[], stdin);
    let theirs = lajush_raw(bundled_dir, &[&[command], args].concat(), &[], stdin);
    assert_eq!(ours.code, theirs.code, "{script}: status");
    assert_eq!(ours.stdout, theirs.stdout, "{script}: stdout");
    assert_eq!(String::from_utf8_lossy(&ours.stderr), String::from_utf8_lossy(&theirs.stderr), "{script}: stderr");
}

#[test]
fn cat_matches_bundled_cat() {
    let d = cat_fixture("cat_diff");
    for (script, args) in [
        ("cat a.txt", &["a.txt"][..]),
        ("cat a.txt b.txt empty.txt crlf.txt bin.dat", &["a.txt", "b.txt", "empty.txt", "crlf.txt", "bin.dat"]),
        ("cat b.txt", &["b.txt"]),
        ("cat sub", &["sub"]),
        ("cat a.txt sub b.txt", &["a.txt", "sub", "b.txt"]),
        ("cat -- -n", &["--", "-n"]),
        ("cat 'a b.txt'", &["a b.txt"]),
        (r"cat sub\f.txt", &[r"sub\f.txt"]),
        ("cat -n a.txt b.txt", &["-n", "a.txt", "b.txt"]),
        ("cat -A crlf.txt", &["-A", "crlf.txt"]),
        ("cat -n a.txt crlf.txt bin.dat b.txt a.txt", &["-n", "a.txt", "crlf.txt", "bin.dat", "b.txt", "a.txt"]),
        ("cat -b blanks.txt", &["-b", "blanks.txt"]),
        ("cat -nb blanks.txt", &["-nb", "blanks.txt"]),
        ("cat -s blanks.txt", &["-s", "blanks.txt"]),
        ("cat -sn blanks.txt blanks.txt", &["-sn", "blanks.txt", "blanks.txt"]),
        ("cat -E crlf.txt cr.txt", &["-E", "crlf.txt", "cr.txt"]),
        ("cat -n cr.txt", &["-n", "cr.txt"]),
        ("cat cr.txt b.txt", &["cr.txt", "b.txt"]),
        ("cat -T tabs.txt", &["-T", "tabs.txt"]),
        ("cat -v bin.dat all.dat", &["-v", "bin.dat", "all.dat"]),
        ("cat -A all.dat", &["-A", "all.dat"]),
        ("cat -e tabs.txt crlf.txt", &["-e", "tabs.txt", "crlf.txt"]),
        ("cat -t tabs.txt crlf.txt", &["-t", "tabs.txt", "crlf.txt"]),
        ("cat -u a.txt", &["-u", "a.txt"]),
        ("cat a.txt -n b.txt", &["a.txt", "-n", "b.txt"]),
        ("cat --number --show-e a.txt", &["--number", "--show-e", "a.txt"]),
        ("cat -n 'a b.txt' -- -n", &["-n", "a b.txt", "--", "-n"]),
    ] {
        assert_same_as_bundled(&d, script, &d, args, None);
    }
    for (script, args) in [("cat -n", &["-n"][..]), ("cat -A - a.txt", &["-A", "-", "a.txt"]), ("cat -s", &["-s"])] {
        assert_same_as_bundled(&d, script, &d, args, Some(b"x\r\n\n\n\ty\x01\n"));
    }
    let sub = d.join("sub");
    assert_same_as_bundled(&d, "cd sub && cat f.txt", &sub, &["f.txt"], None);
    assert_same_as_bundled(&d, "( cd sub; cat f.txt )", &sub, &["f.txt"], None);
    let input = b"in1\r\nin2\0\xff";
    assert_same_as_bundled(&d, "cat", &d, &[], Some(input));
    assert_same_as_bundled(&d, "cat -", &d, &["-"], Some(input));
    assert_same_as_bundled(&d, "cat a.txt - b.txt", &d, &["a.txt", "-", "b.txt"], Some(input));
}

#[test]
fn cat_reads_and_feeds_pipes() {
    let d = fresh_dir("cat_pipes");
    let line = format!("{}\n", "a".repeat(99));
    let big = line.repeat(10 * 1024 * 1024 / line.len());
    std::fs::write(d.join("big.txt"), &big).unwrap();
    std::fs::write(d.join("a.txt"), "alpha\n").unwrap();
    let o = lajush_in(&d, &["run", "cat big.txt | cat | wc -c"]);
    assert_eq!((o.code, o.stdout.trim()), (Some(0), big.len().to_string().as_str()), "stderr: {}", o.stderr);
    let o = lajush_in(&d, &["run", "printf 'p\\n' | cat a.txt -"]);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "alpha\np\n"), "stderr: {}", o.stderr);
    let o = lajush_in(&d, &["run", "x=$(cat big.txt); echo ${#x}"]);
    assert_eq!((o.code, o.stdout.trim()), (Some(0), (big.len() - 1).to_string().as_str()), "stderr: {}", o.stderr);
    // The reader leaving early ends `cat` quietly, with the bundled status.
    let o = lajush_in(&d, &["run", "set -o pipefail; cat big.txt | head -n 1; echo status=$?"]);
    assert_eq!((o.code, o.stdout.as_str(), o.stderr.as_str()), (Some(0), format!("{line}status=13\n").as_str(), ""));
    // The same through the line-showing path, which buffers its output.
    let start = Instant::now();
    let o = lajush_in(&d, &["run", "set -o pipefail; cat -n big.txt | head -n 1; echo status=$?"]);
    assert_eq!((o.code, o.stdout.as_str(), o.stderr.as_str()), (Some(0), format!("     1\t{line}status=13\n").as_str(), ""));
    assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
}

#[test]
fn cat_output_comes_before_the_next_command() {
    let d = fresh_dir("cat_order");
    std::fs::write(d.join("b.txt"), "beta").unwrap();
    let o = lajush_in(&d, &["run", "cat b.txt; cmd /c echo X"]);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "betaX\r\n"), "stderr: {}", o.stderr);
}

#[test]
fn cat_reads_heredocs_and_herestrings() {
    let d = fresh_dir("cat_heredoc");
    let o = lajush_in(&d, &["run", "cat <<'EOF'\nline1 $HOME\nline2\nEOF"]);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "line1 $HOME\nline2\n"), "stderr: {}", o.stderr);
    let o = lajush_in(&d, &["run", "cat > out.txt <<'EOF'\no1\n\to2\nEOF"]);
    assert_eq!(o.code, Some(0), "stderr: {}", o.stderr);
    assert_eq!(std::fs::read(d.join("out.txt")).unwrap(), b"o1\n\to2\n");
    let o = lajush_in(&d, &["run", "cat <<< text"]);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "text\n"), "stderr: {}", o.stderr);
}

#[test]
fn cat_refuses_to_append_a_file_to_itself() {
    let d = fresh_dir("cat_self");
    std::fs::write(d.join("f"), "hello\n").unwrap();
    for script in ["cat f >> f", "cat < f >> f", "cat - < f >> f"] {
        let o = lajush_in(&d, &["run", script]);
        assert_eq!(o.code, Some(1), "{script}: stderr {}", o.stderr);
        assert!(o.stderr.contains("input file is output file"), "{script}: {}", o.stderr);
        assert_eq!(std::fs::read_to_string(d.join("f")).unwrap(), "hello\n", "{script}");
    }
    let o = lajush_in(&d, &["run", "cat f > g && cat g"]);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "hello\n"), "stderr: {}", o.stderr);
}

// ---- in-process `head`: behaves like the bundled `lajush head`, except for ----
// ---- the deliberate differences its tests name                            ----

#[test]
fn head_runs_in_process() {
    let o = run("head_help", "help -d head");
    assert_eq!(o.code, Some(0), "stderr: {}", o.stderr);
    assert!(o.stdout.starts_with("head - ") && !o.stdout.contains("bundled"), "{:?}", o.stdout);
}

/// Files for `head`: more than ten lines, no final line end, CRLF, binary.
fn head_fixture(name: &str) -> TempDir {
    let d = fresh_dir(name);
    std::fs::create_dir(d.join("sub")).unwrap();
    let lines: Vec<u8> = (1..=25).flat_map(|i| format!("line {i}\n").into_bytes()).collect();
    for (file, bytes) in [
        ("lines.txt", &lines[..]),
        ("nonl.txt", b"one\ntwo\nthree"),
        ("crlf.txt", b"x\r\ny\r\nz\r\n"),
        ("bin.dat", b"\0\xff\n\xfe\n\0z"),
        ("empty.txt", b""),
        ("a b.txt", b"spaced\n"),
        ("-5", b"dash-five\n"),
    ] {
        std::fs::write(d.join(file), bytes).unwrap();
    }
    d
}

#[test]
fn head_matches_bundled_head() {
    let d = head_fixture("head_diff");
    for (script, args) in [
        // Forms that run in process.
        ("head lines.txt", &["lines.txt"][..]),
        ("head -5 lines.txt", &["-5", "lines.txt"]),
        ("head -0 lines.txt", &["-0", "lines.txt"]),
        ("head -05 lines.txt", &["-05", "lines.txt"]),
        ("head -100 lines.txt", &["-100", "lines.txt"]),
        ("head -n 3 lines.txt", &["-n", "3", "lines.txt"]),
        ("head -n3 lines.txt", &["-n3", "lines.txt"]),
        ("head -c 7 lines.txt", &["-c", "7", "lines.txt"]),
        ("head -c7 lines.txt", &["-c7", "lines.txt"]),
        ("head -c 0 lines.txt", &["-c", "0", "lines.txt"]),
        ("head -c 100000 lines.txt", &["-c", "100000", "lines.txt"]),
        ("head -2 nonl.txt", &["-2", "nonl.txt"]),
        ("head -3 nonl.txt", &["-3", "nonl.txt"]),
        ("head -2 crlf.txt", &["-2", "crlf.txt"]),
        ("head -2 bin.dat", &["-2", "bin.dat"]),
        ("head -c 3 bin.dat", &["-c", "3", "bin.dat"]),
        ("head -3 empty.txt", &["-3", "empty.txt"]),
        ("head 'a b.txt'", &["a b.txt"]),
        ("head -- -5", &["--", "-5"]),
        ("head -2 -- lines.txt", &["-2", "--", "lines.txt"]),
        // Forms that go to the bundled copy.
        ("head nope", &["nope"]),
        ("head sub", &["sub"]),
        ("head -5 lines.txt -n 1", &["-5", "lines.txt", "-n", "1"]),
        ("head -n 2 -c 3 lines.txt", &["-n", "2", "-c", "3", "lines.txt"]),
        ("head -n -2 lines.txt", &["-n", "-2", "lines.txt"]),
        ("head -n +2 lines.txt", &["-n", "+2", "lines.txt"]),
        ("head -c 1K lines.txt", &["-c", "1K", "lines.txt"]),
        ("head -n 99999999999999999999999 lines.txt", &["-n", "99999999999999999999999", "lines.txt"]),
        ("head -n x lines.txt", &["-n", "x", "lines.txt"]),
        ("head -q lines.txt", &["-q", "lines.txt"]),
        ("head -v lines.txt", &["-v", "lines.txt"]),
        ("head -3 lines.txt nonl.txt", &["-3", "lines.txt", "nonl.txt"]),
        ("head -n -1 nonl.txt", &["-n", "-1", "nonl.txt"]),
        ("head -n -3 nonl.txt", &["-n", "-3", "nonl.txt"]),
        ("head -n -0 lines.txt", &["-n", "-0", "lines.txt"]),
        ("head -n -24 lines.txt", &["-n", "-24", "lines.txt"]),
        ("head -c -3 lines.txt", &["-c", "-3", "lines.txt"]),
        ("head -c -1000 lines.txt", &["-c", "-1000", "lines.txt"]),
        ("head --bytes=-5 crlf.txt", &["--bytes=-5", "crlf.txt"]),
        ("head --lines=2 lines.txt", &["--lines=2", "lines.txt"]),
        ("head --lin 2 lines.txt", &["--lin", "2", "lines.txt"]),
        ("head -5c lines.txt", &["-5c", "lines.txt"]),
        ("head -1k lines.txt", &["-1k", "lines.txt"]),
        ("head -2q lines.txt nonl.txt", &["-2q", "lines.txt", "nonl.txt"]),
        ("head -2v lines.txt", &["-2v", "lines.txt"]),
        ("head -n K lines.txt", &["-n", "K", "lines.txt"]),
        ("head -c 3Q lines.txt", &["-c", "3Q", "lines.txt"]),
        ("head -c 1kB lines.txt", &["-c", "1kB", "lines.txt"]),
        ("head -qv lines.txt nonl.txt", &["-qv", "lines.txt", "nonl.txt"]),
        ("head -vq lines.txt nonl.txt", &["-vq", "lines.txt", "nonl.txt"]),
        ("head -v lines.txt nope sub empty.txt", &["-v", "lines.txt", "nope", "sub", "empty.txt"]),
        ("head -0 sub nonl.txt", &["-0", "sub", "nonl.txt"]),
        ("head -z -n 1 bin.dat", &["-z", "-n", "1", "bin.dat"]),
        ("head -z -n -1 bin.dat", &["-z", "-n", "-1", "bin.dat"]),
        ("head -2 lines.txt -", &["-2", "lines.txt", "-"]),
        // Names in messages, quoted as GNU tools quote them.
        ("head \"it's\"", &["it's"]),
        ("head 'no pe'", &["no pe"]),
        ("head 'a$b'", &["a$b"]),
        ("head 'say\"hi'", &["say\"hi"]),
    ] {
        assert_same_as_bundled_command(&d, script, &d, "head", args, None);
    }
    let input = b"in1\r\nin2\nin3\0\xff\nin4";
    for (script, args) in [
        ("head", &[][..]),
        ("head -2", &["-2"]),
        ("head -n 1 -", &["-n", "1", "-"]),
        ("head -c 6", &["-c", "6"]),
        ("head -9", &["-9"]),
        ("head -n -1", &["-n", "-1"]),
        ("head -c -4", &["-c", "-4"]),
        ("head -v -n 1", &["-v", "-n", "1"]),
        ("head -1 - lines.txt", &["-1", "-", "lines.txt"]),
    ] {
        assert_same_as_bundled_command(&d, script, &d, "head", args, Some(input));
    }
}

#[test]
fn head_stops_its_writer_early() {
    let d = fresh_dir("head_early");
    let line = format!("{}\n", "a".repeat(99));
    std::fs::write(d.join("big.txt"), line.repeat(10 * 1024 * 1024 / line.len())).unwrap();
    for (script, want) in [("yes | head -1", "y\n".to_string()), ("cat big.txt | head -2", line.repeat(2))] {
        let start = Instant::now();
        let o = lajush_in(&d, &["run", script]);
        assert_eq!((o.code, o.stdout.as_str()), (Some(0), want.as_str()), "{script}: stderr {}", o.stderr);
        assert!(start.elapsed() < Duration::from_secs(5), "{script} took {:?}", start.elapsed());
    }
}

#[test]
fn head_reports_a_closed_reader_like_the_bundled_head() {
    let d = fresh_dir("head_closed");
    let line = format!("{}\n", "a".repeat(99));
    std::fs::write(d.join("big.txt"), line.repeat(10 * 1024 * 1024 / line.len())).unwrap();
    let o = lajush_in(&d, &["run", "head -c 100000000 big.txt | true; echo \"st=${PIPESTATUS[0]}\""]);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), "st=1\n"), "stderr: {}", o.stderr);
    assert!(o.stderr.starts_with("head: error writing 'standard output': "), "{:?}", o.stderr);
    assert_eq!(o.stderr.lines().count(), 1, "{:?}", o.stderr);
}

/// stdin that is a regular file is left just after what `head` printed, as
/// GNU `head` leaves it, so the next reader goes on from there. (The bundled
/// copy read it all, leaving nothing.)
#[test]
fn head_leaves_regular_file_stdin_after_what_it_printed() {
    let d = head_fixture("head_stdin_file");
    for (script, want) in [
        ("{ head -2; head -2; } < lines.txt", "line 1\nline 2\nline 3\nline 4\n"),
        ("{ head -c 3; head -1; } < lines.txt", "line 1\n"),
        ("{ head -1; cat; } < nonl.txt", "one\ntwo\nthree"),
        ("{ head -n -24; head -1; } < lines.txt", "line 1\nline 2\n"),
        ("{ head -c -170; head -1; } < lines.txt", "line 1\nline 2\nline 3\nline 4\n"),
        ("head -1 - < lines.txt", "line 1\n"),
    ] {
        let o = lajush_in(&d, &["run", script]);
        assert_eq!((o.code, o.stdout.as_str()), (Some(0), want), "{script}: stderr {}", o.stderr);
    }
}

/// Usage errors name the problem, print nothing on standard output and
/// fail, before any file is read.
#[test]
fn head_usage_errors_name_the_problem() {
    let d = head_fixture("head_usage");
    for (script, named) in [
        ("head -n", "-- 'n'"),
        ("head -x lines.txt", "-- 'x'"),
        ("head --foo lines.txt", "'--foo'"),
        ("head -5x lines.txt", "'-5x'"),
        ("head lines.txt -3", "-- '3'"),
        ("head --quiet=1 lines.txt", "'--quiet'"),
    ] {
        let o = lajush_in(&d, &["run", script]);
        assert_eq!((o.code, o.stdout.as_str()), (Some(1), ""), "{script}: stderr {}", o.stderr);
        assert!(o.stderr.starts_with("head: ") && o.stderr.contains(named), "{script}: {:?}", o.stderr);
    }
    let o = lajush_in(&d, &["run", "head --help"]);
    assert_eq!(o.code, Some(0), "stderr: {}", o.stderr);
    assert!(o.stdout.starts_with("Usage: head "), "{:?}", o.stdout);
}
