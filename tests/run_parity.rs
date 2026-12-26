//! Differential parity for `lajush run` (#26 C2): the same command through the worker (the behavioral oracle) and each other way a run can take must give the same status and the same bytes on each stream.
//! Windows runs a command in its own process and Linux in a copy of it; `LAJUSH_FORCE_WORKER=1` and `LAJUSH_FORCE_SINGLE_PROCESS=1` choose another way.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn lajush() -> Command {
    Command::new(env!("CARGO_BIN_EXE_lajush"))
}

/// A way to run a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    Worker,
    Single,
    /// What a run takes by itself on Linux.
    #[cfg(target_os = "linux")]
    Forked,
}

/// Every way there is here.
const WAYS: &[Way] = &[
    Way::Worker,
    Way::Single,
    #[cfg(target_os = "linux")]
    Way::Forked,
];

impl Way {
    /// The variables that choose it.
    fn variables(self) -> [(&'static str, &'static str); 2] {
        // @param way: one of them.
        let is = |way| if self == way { "1" } else { "0" };
        [("LAJUSH_FORCE_WORKER", is(Way::Worker)), ("LAJUSH_FORCE_SINGLE_PROCESS", is(Way::Single))]
    }
}

/// One backend's run: status code, stdout, stderr, and how long it took.
struct Ran {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    elapsed: Duration,
}

/// Runs `lajush run`. @param way: how; @param args: what comes after `run`; @param stdin: its input, if any; @param envs: variables on top of this process's.
fn run_backend(way: Way, args: &[&str], stdin: Option<&[u8]>, envs: &[(&str, &str)]) -> Ran {
    ask(way, "run", args, stdin, envs)
}

/// Runs one of lajush's subcommands. @param way: how; @param subcommand: which; @param args: what comes after it; @param stdin: its input, if any; @param envs: variables on top of this process's.
fn ask(way: Way, subcommand: &str, args: &[&str], stdin: Option<&[u8]>, envs: &[(&str, &str)]) -> Ran {
    let start = Instant::now();
    let mut command = lajush();
    command
        .arg(subcommand)
        .args(args)
        .envs(way.variables())
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in envs {
        command.env(name, value);
    }
    let mut child = command.spawn().expect("run lajush");
    // Bounded, with the streams read on their own threads: a run that
    // hangs, or a descendant left holding a stream pipe after lajush
    // ends, fails here naming the case instead of hanging the whole
    // suite (observed on Linux CI at 81202f2, where the Test step ran
    // past 35 minutes with no test named).
    let stdin_thread = stdin.map(|bytes| {
        let mut pipe = child.stdin.take().unwrap();
        let bytes = bytes.to_vec();
        std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        })
    });
    let (stdout_tx, stdout_rx) = std::sync::mpsc::channel();
    let mut stdout_pipe = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut bytes);
        let _ = stdout_tx.send(bytes);
    });
    let (stderr_tx, stderr_rx) = std::sync::mpsc::channel();
    let mut stderr_pipe = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut bytes);
        let _ = stderr_tx.send(bytes);
    });
    let deadline = start + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{way:?} args={args:?}: lajush did not end within 60s");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = stdout_rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap_or_else(|_| panic!("{way:?} args={args:?}: stdout pipe still held open after lajush ended"));
    let stderr = stderr_rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap_or_else(|_| panic!("{way:?} args={args:?}: stderr pipe still held open after lajush ended"));
    if let Some(thread) = stdin_thread {
        let _ = thread.join();
    }
    Ran { code: status.code(), stdout, stderr, elapsed: start.elapsed() }
}

/// Bytes with the parts that legitimately differ between two runs made equal: the kept-output file's path in a cut line, and the elapsed milliseconds in a timeout/died line.
/// @param bytes: what a run wrote.
fn normalized(bytes: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(bytes).into_owned();
    let mut out = String::new();
    for line in text.lines() {
        let mut line = line.to_owned();
        if line.starts_with("[... ")
            && line.contains(" cut")
            && let (Some(a), Some(b)) = (line.find('"'), line.rfind('"'))
            && a < b
        {
            line.replace_range(a + 1..b, "FILE");
        }
        if line.starts_with("[batch: ")
            && let Some(at) = line.rfind(" · ")
        {
            line.truncate(at);
        }
        for marker in ["timed out after ", "died after "] {
            if let Some(at) = line.find(marker) {
                let rest = &line[at + marker.len()..];
                let digits = rest.chars().take_while(char::is_ascii_digit).count();
                if digits > 0 {
                    line.replace_range(at + marker.len()..at + marker.len() + digits, "N");
                }
            }
        }
        out.push_str(&line);
        out.push('\n');
    }
    if !text.is_empty() && !text.ends_with('\n') {
        out.pop();
    }
    out.into_bytes()
}

/// Asserts that every way agrees, and returns the worker's run for case-specific assertions. @param args: what comes after `run`; @param stdin: its input, if any; @param envs: more variables.
fn parity(args: &[&str], stdin: Option<&[u8]>, envs: &[(&str, &str)]) -> Ran {
    let worker = run_backend(Way::Worker, args, stdin, envs);
    for &way in &WAYS[1..] {
        let other = run_backend(way, args, stdin, envs);
        assert_eq!(
            (worker.code, normalized(&worker.stdout), normalized(&worker.stderr)),
            (other.code, normalized(&other.stdout), normalized(&other.stderr)),
            "worker and {way:?} disagree on {args:?}: worker stdout {:?} stderr {:?}; {way:?} stdout {:?} stderr {:?}",
            String::from_utf8_lossy(&worker.stdout),
            String::from_utf8_lossy(&worker.stderr),
            String::from_utf8_lossy(&other.stdout),
            String::from_utf8_lossy(&other.stderr),
        );
    }
    worker
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn basic_commands_and_exit_statuses_match() {
    for command in [
        "true",
        "false",
        "echo hello",
        "echo out; echo err >&2",
        "exit 0",
        "exit 1",
        "exit 2",
        "exit 42",
        "exit 125",
        "exit 127",
        "exit 255",
        // Past 255 the worker's status is a byte; single-process keeps
        // the same byte, it does not widen or truncate differently.
        "exit 256",
        "exit 300",
        "exit 65535",
        "(exit 7); echo $?",
        "echo a | tr a b | cat",
        "x=5; echo $((x * 2))",
        "for i in 1 2 3; do echo $i; done",
        "printf 'no newline'",
        "printf 'a\\tb\\n'",
    ] {
        parity(&[command], None, &[]);
    }
    let out = parity(&["echo out-ok; echo 'error: something failed' >&2; exit 3"], None, &[]);
    assert_eq!((out.code, text(&out.stdout), text(&out.stderr)), (Some(3), "out-ok\n".into(), "error: something failed\n".into()));
}

/// `run` ends as `bash -c` does: the EXIT trap runs once, last, and only an `exit` in it changes the status.
#[test]
fn the_exit_trap_runs_when_the_command_ends() {
    for (command, code, stdout) in [
        ("trap 'echo bye:$?' EXIT; echo hi", 0, "hi\nbye:0\n"),
        ("trap 'echo bye:$?' EXIT; exit 3", 3, "bye:3\n"),
        ("trap 'echo bye:$?' EXIT; false", 1, "bye:1\n"),
        ("trap 'exit 7' EXIT; exit 3", 7, ""),
        ("trap false EXIT; true", 0, ""),
        ("set -e; trap 'echo bye:$?' EXIT; false; echo no", 1, "bye:1\n"),
        ("trap 'echo bye' EXIT; trap - EXIT; echo hi", 0, "hi\n"),
        ("trap 'echo bye' EXIT; (echo sub); x=$(echo cap); echo $x | cat", 0, "sub\ncap\nbye\n"),
        ("trap 'echo bye' EXIT; printf 'a\\nb\\n' | xargs -n1 echo", 0, "a\nb\nbye\n"),
        ("d=$(mktemp -d); trap 'rm -rf \"$d\"; [ -e \"$d\" ] || echo gone' EXIT; echo x > \"$d/f\"; cat \"$d/f\"", 0, "x\ngone\n"),
        ("awk 'BEGIN { system(\"trap \\\"echo bye\\\" EXIT; echo hi\") }'", 0, "hi\nbye\n"),
    ] {
        let out = parity(&[command], None, &[]);
        assert_eq!((out.code, text(&out.stdout)), (Some(code), stdout.into()), "{command}: {}", text(&out.stderr));
    }
}

#[test]
fn the_shell_is_named_bash() {
    let out = parity(&["echo \"$0 $#\""], None, &[]);
    assert_eq!((out.code, text(&out.stdout)), (Some(0), "bash 0\n".into()), "{}", text(&out.stderr));
}

#[test]
#[cfg(target_os = "linux")]
fn a_run_in_this_program_does_not_wait_out_the_freeze_bound() {
    for way in [Way::Single, Way::Forked] {
        let out = run_backend(way, &["true"], None, &[]);
        assert_eq!(out.code, Some(0), "{way:?}: {}", text(&out.stderr));
        assert!(out.elapsed < Duration::from_millis(800), "{way:?}: true took {:?}; the freeze bound is 1s", out.elapsed);
    }
}

#[test]
fn errors_match() {
    for args in [
        &["--nope", "true"][..],
        &["--cap", "x", "true"][..],
        &["--timeout-ms", "0", "true"][..],
        &["--fail-fast", "true"][..],
        &["echo a", "echo b"][..],
        &["if then fi"][..],
        &["echo 'unterminated"][..],
        &["no_such_command_lajush_parity"][..],
        &["--cwd", "/no/such/dir/lajush-parity", "true"][..],
    ] {
        parity(args, None, &[]);
    }
    // A broken config is status 2 and the command does not run, either way.
    let out = parity(&["echo should-not-print"], None, &[("LAJUSH_OUTPUT_CAP", "lots")]);
    assert_eq!((out.code, text(&out.stdout)), (Some(2), String::new()));
    // A short command fits the smallest frame, either way; a command
    // past the frame limit is refused before it runs (in file_commands_match,
    // where the command can be longer than one argument may be).
    let out = parity(&["echo fits"], None, &[("LAJUSH_FRAME_LIMIT", "65536")]);
    assert_eq!((out.code, text(&out.stdout)), (Some(0), "fits\n".into()));
}

#[test]
fn stdin_matches() {
    parity(&["cat"], Some(b"hello\n"), &[]);
    parity(&["cat; echo done"], Some(b""), &[]);
    parity(&["wc -c"], Some(&[0u8, 1, 2, 255, 254, b'\n']), &[]);
    parity(&["read line; echo \"got:$line\""], Some(b"one\ntwo\n"), &[]);
    // No stdin passed on: the null device, either way.
    let out = parity(&["cat; echo done"], None, &[]);
    assert_eq!(text(&out.stdout), "done\n");
    // The worker's stdin variable is internal: the command never sees it.
    let out = parity(&["echo ${LAJUSH_WORKER_STDIN:-unset}"], Some(b"x"), &[]);
    assert_eq!(text(&out.stdout), "unset\n");
}

#[test]
fn cwd_and_env_match() {
    let dir = std::env::temp_dir().join(format!("lajush_parity_cwd_{}", std::process::id()));
    std::fs::create_dir_all(dir.join("inner")).unwrap();
    std::fs::write(dir.join("inner").join("marker.txt"), "x").unwrap();
    parity(&["--cwd", dir.to_str().unwrap(), "ls inner"], None, &[]);
    parity(&["echo $LAJUSH_PARITY_VAR"], None, &[("LAJUSH_PARITY_VAR", "present")]);
    parity(&["--cwd", dir.to_str().unwrap(), "cd inner; cat marker.txt"], None, &[]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn file_commands_match() {
    let dir = std::env::temp_dir().join(format!("lajush_parity_file_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["command.sh", "with space.sh", "ünïcode.sh"] {
        let file = dir.join(name);
        std::fs::write(&file, "echo from-file; exit 5").unwrap();
        let out = parity(&["--file", file.to_str().unwrap()], None, &[]);
        assert_eq!((out.code, text(&out.stdout)), (Some(5), "from-file\n".into()));
    }
    // Missing file: 125, even with a broken config, either way.
    let missing = dir.join("missing.sh");
    let out = parity(&["--file", missing.to_str().unwrap()], None, &[("LAJUSH_OUTPUT_CAP", "lots")]);
    assert_eq!(out.code, Some(125));
    // Not UTF-8: 125 either way.
    let bad = dir.join("bad.sh");
    std::fs::write(&bad, [0xff, 0xfe]).unwrap();
    let out = parity(&["--file", bad.to_str().unwrap()], None, &[]);
    assert_eq!(out.code, Some(125));
    // Past the frame limit: refused with 125 before it runs, either way,
    // even though no frame carries it single-process.
    let huge = dir.join("huge.sh");
    std::fs::write(&huge, format!("echo should-not-print #{}", "x".repeat(70_000))).unwrap();
    let out = parity(&["--file", huge.to_str().unwrap()], None, &[("LAJUSH_FRAME_LIMIT", "65536")]);
    assert_eq!(out.code, Some(125), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    // From stdin: the command does not also get the stdin.
    let out = parity(&["--file", "-"], Some(b"echo from-stdin; cat; echo end"), &[]);
    assert_eq!(text(&out.stdout), "from-stdin\nend\n");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn output_and_cap_match() {
    // Empty, one stream, both, binary, UTF-8.
    parity(&["printf ''"], None, &[]);
    parity(&["printf 'x' >&2"], None, &[]);
    parity(&["printf '\\001\\002\\377\\n'"], None, &[]);
    parity(&["echo 'héllo wörld'"], None, &[]);
    // Cap boundaries: under, at, over, far over, on each stream.
    for cap in ["10", "100"] {
        for command in ["seq 1 3", "seq 1 20", "seq 1 200", "seq 1 200 >&2", "seq 1 200; seq 1 200 >&2"] {
            parity(&["--cap", cap, command], None, &[]);
        }
    }
    // Cap 0 is raw and uncut, either way.
    let out = parity(&["--cap", "0", "seq 1 5000 | wc -l"], None, &[]);
    assert_eq!(text(&out.stdout).trim(), "5000");
    // The configured cap applies when no --cap is given, either way.
    let out = parity(&["seq 1 20"], None, &[("LAJUSH_OUTPUT_CAP", "10")]);
    assert!(text(&out.stdout).contains("bytes cut"), "{}", text(&out.stdout));
}

#[test]
fn large_concurrent_output_matches() {
    // A megabyte on each stream at once, uncut: neither backend may
    // deadlock on a full pipe or lose bytes.
    let command = "seq 1 200000 & seq 1 200000 >&2 & wait";
    let worker = run_backend(Way::Worker, &["--cap", "0", command], None, &[]);
    assert_eq!(worker.code, Some(0));
    for &way in &WAYS[1..] {
        let other = run_backend(way, &["--cap", "0", command], None, &[]);
        let sizes = (other.code, other.stdout.len(), other.stderr.len());
        assert_eq!((worker.code, worker.stdout.len(), worker.stderr.len()), sizes, "{way:?}");
        assert!(worker.stdout == other.stdout && worker.stderr == other.stderr, "{way:?}");
    }
}

#[test]
fn timeouts_match() {
    let out = parity(&["--timeout-ms", "300", "sleep 30"], None, &[]);
    assert_eq!(out.code, Some(124));
    assert!(text(&out.stderr).contains("timed out after"), "{}", text(&out.stderr));
    assert!(out.elapsed < Duration::from_secs(10), "{:?}", out.elapsed);
    // Output before the deadline is kept, either way.
    let out = parity(&["--timeout-ms", "500", "echo before; sleep 30"], None, &[]);
    assert_eq!((out.code, text(&out.stdout)), (Some(124), "before\n".into()));
    // A busy loop cannot stall the deadline, either way.
    let out = parity(&["--timeout-ms", "500", "echo before; while :; do :; done"], None, &[]);
    assert_eq!((out.code, text(&out.stdout)), (Some(124), "before\n".into()));
    // Blocked on stdin past the deadline. (Stdin is a pipe nobody writes
    // to or closes until the run ends: the helper holds it open.)
    for &way in WAYS {
        let start = Instant::now();
        let mut child = lajush()
            .args(["run", "--timeout-ms", "500", "cat; echo done"])
            .envs(way.variables())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run lajush");
        let _held_stdin = child.stdin.take().unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(124), "{way:?}: {}", text(&out.stderr));
        assert!(start.elapsed() < Duration::from_secs(10), "{way:?}: {:?}", start.elapsed());
    }
}

/// The time limit holds for a run that is held up in writing to a pipe that nobody reads, and nothing it started goes on.
#[test]
fn a_reader_that_stopped_does_not_stall_the_time_limit() {
    let dir = std::env::temp_dir().join(format!("lajush_parity_stalled_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for &way in &WAYS[1..] {
        let start = Instant::now();
        let command = "(sleep 3; echo > late) >/dev/null 2>&1 & while :; do echo 0123456789012345678901234567890123456789; done";
        let mut child = lajush()
            .args(["run", "--cap", "0", "--timeout-ms", "500", "--cwd", dir.to_str().unwrap(), command])
            .envs(way.variables())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("run lajush");
        let _unread = child.stdout.take().unwrap();
        while child.try_wait().unwrap().is_none() {
            assert!(start.elapsed() < Duration::from_secs(20), "{way:?}: the run is still held up");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(child.wait().unwrap().code(), Some(124), "{way:?}");
    }
    std::thread::sleep(Duration::from_secs(3));
    assert!(!dir.join("late").exists(), "something the command started went on");
    let _ = std::fs::remove_dir_all(dir);
}

/// The first output arrives while the command still runs, on both
/// backends: streaming, not buffered at the end.
#[test]
fn output_streams_before_the_command_ends() {
    for &way in WAYS {
        let mut child = lajush()
            .args(["run", "--cap", "0", "echo first; sleep 3; echo second"])
            .envs(way.variables())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("run lajush");
        let mut stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        // The reader keeps the pipe open after the first chunk and reads
        // to the end: dropping it here would close lajush's stdout under
        // the second line, and 141 (reader gone) would be the right
        // status, not the 0 this test asserts.
        std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            let n = stdout.read(&mut buf).unwrap_or(0);
            let _ = tx.send(buf[..n].to_vec());
            let mut rest = Vec::new();
            let _ = stdout.read_to_end(&mut rest);
            let _ = tx.send(rest);
        });
        let first = rx.recv_timeout(Duration::from_secs(2)).unwrap_or_else(|_| panic!("{way:?}: no output before the command ended"));
        assert_eq!(text(&first), "first\n", "{way:?}");
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{way:?}");
        let rest = rx.recv_timeout(Duration::from_secs(2)).unwrap_or_else(|_| panic!("{way:?}: no output after the first chunk"));
        assert_eq!(text(&rest), "second\n", "{way:?}");
    }
}

/// Race-sensitive basics, repeated: a backend that only usually works
/// fails here. Twenty each, as the #26 gate requires on Windows; the
/// same count runs on Linux, where it is cheap.
#[test]
fn repeated_runs_match() {
    for i in 0..20 {
        for &way in WAYS {
            let out = run_backend(way, &["echo ok"], None, &[]);
            assert_eq!((out.code, text(&out.stdout), text(&out.stderr)), (Some(0), "ok\n".into(), String::new()), "{way:?}, run {i}");
        }
    }
}

/// Background work left behind ends with the run, on both backends, and
/// a background child holding the output pipe does not hang the run.
#[test]
fn background_work_ends_with_the_run() {
    let dir = std::env::temp_dir().join(format!("lajush_parity_bg_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut runs = Vec::new();
    for &way in WAYS {
        let late = dir.join(format!("late-{way:?}.txt"));
        let command = format!("(sleep 2; echo late > '{}') >/dev/null 2>&1 & echo started", late.display().to_string().replace('\\', "/"));
        let out = run_backend(way, &[&command], None, &[("LAJUSH_STARTUP_TRACE", "1")]);
        assert_eq!(text(&out.stdout), "started\n", "{way:?}: {}", text(&out.stderr));
        assert!(out.elapsed < Duration::from_secs(10), "{way:?}: {:?}", out.elapsed);
        runs.push((way, out, late.exists()));
    }
    std::thread::sleep(Duration::from_secs(4));
    for (way, out, existed_at_return) in &runs {
        let late = dir.join(format!("late-{way:?}.txt"));
        let age = std::fs::metadata(&late).and_then(|m| m.modified()).map(|t| t.elapsed().unwrap_or_default()).unwrap_or_default();
        assert!(
            !late.exists(),
            "{way:?} background work outlived the run: elapsed={:?} code={:?} existed_at_return={existed_at_return} late_age={age:?} late={:?} stderr={}",
            out.elapsed,
            out.code,
            std::fs::read_to_string(&late).unwrap_or_default(),
            text(&out.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(dir);
    // Holding the pipe: the drain wait bounds it, either way.
    let out = parity(&["(sleep 5; echo late) & echo started"], None, &[("LAJUSH_DRAIN_MS", "200")]);
    assert_eq!(text(&out.stdout), "started\n");
    assert!(out.elapsed < Duration::from_secs(10), "{:?}", out.elapsed);
}

/// A program that detached itself (its parent gone, a session of its own) ends with the run too, before its next step.
#[test]
#[cfg(target_os = "linux")]
fn a_detached_program_ends_with_the_run() {
    let dir = std::env::temp_dir().join(format!("lajush_parity_detached_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for way in [Way::Single, Way::Forked].into_iter().cycle().take(20) {
        let command =
            "setsid -f sh -c 'sleep 1; echo > late' >/dev/null 2>&1; (sh -c 'sleep 1; echo > late' >/dev/null 2>&1 &); echo started";
        let out = run_backend(way, &["--cwd", dir.to_str().unwrap(), command], None, &[]);
        assert_eq!((out.code, text(&out.stdout)), (Some(0), "started\n".into()), "{way:?}: {}", text(&out.stderr));
    }
    std::thread::sleep(Duration::from_secs(2));
    assert!(!dir.join("late").exists(), "a detached program went on");
    let _ = std::fs::remove_dir_all(dir);
}

/// Ending a timed-out command's program must not send its shell on to the next step, on either backend.
#[test]
fn a_timed_out_command_runs_no_next_step() {
    let dir = std::env::temp_dir().join(format!("lajush_parity_next_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for &way in WAYS {
        for _ in 0..12 {
            let args = ["--timeout-ms", "500", "--cwd", dir.to_str().unwrap(), "sleep 30; echo > late"];
            assert_eq!(run_backend(way, &args, None, &[]).code, Some(124), "{way:?}");
        }
        std::thread::sleep(Duration::from_millis(300));
        assert!(!dir.join("late").exists(), "{way:?}: the next step ran");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A command that ends its own shell gives the signal's status and nothing else on both backends, and keeps what it wrote before.
#[test]
fn killing_the_shell_matches() {
    for (signal, status) in [("-9", 137), ("-TERM", 143), ("-INT", 130)] {
        let command = format!("echo before; kill {signal} $$; echo after");
        for args in [vec![command.as_str()], vec!["--cap", "0", &command]] {
            let out = parity(&args, None, &[]);
            assert_eq!((out.code, text(&out.stdout), text(&out.stderr)), (Some(status), "before\n".into(), String::new()), "{args:?}");
        }
    }
}

/// A nested `lajush run` inside a run: the inner single-process joins
/// its job nested inside the outer run's containment, and its background
/// work still ends with it. Windows-only, where containment is a job.
#[test]
#[cfg(windows)]
fn nested_run_is_contained() {
    let exe = env!("CARGO_BIN_EXE_lajush").replace('\\', "/");
    let dir = std::env::temp_dir().join(format!("lajush_parity_nested_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for &way in WAYS {
        let late = dir.join(format!("nested-{way:?}.txt"));
        let inner =
            format!("(sleep 2; echo late > '{}') >/dev/null 2>&1 & echo inner-started", late.display().to_string().replace('\\', "/"));
        let command = format!("'{exe}' run \"{inner}\"");
        let out = run_backend(way, &[&command], None, &[]);
        assert_eq!(text(&out.stdout), "inner-started\n", "{way:?}: {}", text(&out.stderr));
        assert_eq!(out.code, Some(0), "{way:?}");
    }
    std::thread::sleep(Duration::from_secs(4));
    for way in WAYS {
        assert!(!dir.join(format!("nested-{way:?}.txt")).exists(), "{way:?}: nested background work outlived the run");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// The backend that actually ran is provable from the startup trace,
/// without touching the measured lane: single-process marks its job and
/// readiness under one pid, the worker marks its own process.
#[test]
fn trace_names_the_backend() {
    let single = run_backend(Way::Single, &["true"], None, &[("LAJUSH_STARTUP_TRACE", "1")]);
    let err = text(&single.stderr);
    #[cfg(windows)]
    {
        assert!(err.contains("c2-job-assigned"), "no C2 job mark: {err}");
        assert!(err.contains("c2-ready"), "no C2 ready mark: {err}");
        let pids: std::collections::HashSet<&str> =
            err.lines().filter_map(|l| l.split_whitespace().nth(2)).filter(|f| f.starts_with("pid=")).collect();
        assert_eq!(pids.len(), 1, "single-process trace shows more than one process: {err}");
    }
    #[cfg(not(windows))]
    assert!(err.contains("c2-ready"), "no C2 ready mark: {err}");
    let worker = run_backend(Way::Worker, &["true"], None, &[("LAJUSH_STARTUP_TRACE", "1")]);
    let err = text(&worker.stderr);
    assert!(err.contains("worker-ready"), "no worker mark: {err}");
    assert!(!err.contains("c2-job-assigned"), "worker run joined a C2 job: {err}");
    #[cfg(target_os = "linux")]
    {
        let forked = run_backend(Way::Forked, &["true"], None, &[("LAJUSH_STARTUP_TRACE", "1")]);
        let err = text(&forked.stderr);
        assert!(err.contains("shell-ready") && !err.contains("worker-ready") && !err.contains("c2-ready"), "not a copy's marks: {err}");
    }
}

/// Killing `lajush run` ends all that its command started, before any of it takes a next step: also what the shell itself was to do next, and what left its session. So both ways do that Linux takes; the single process is Windows' way, whose job object sees to it there.
#[test]
#[cfg(target_os = "linux")]
fn a_killed_run_leaves_nothing_running() {
    let dir = std::env::temp_dir().join(format!("lajush_parity_killed_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let command =
        "echo $$; /bin/sleep 1; (sleep 1; echo > late) & sh -c 'sleep 1; echo > late' & echo ready; while :; do :; done; echo > late";
    for way in [Way::Worker, Way::Forked] {
        let mut child = lajush()
            .args(["run", "--cap", "0", "--cwd", dir.to_str().unwrap(), command])
            .envs(way.variables())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("run lajush");
        let mut lines = std::io::BufRead::lines(std::io::BufReader::new(child.stdout.take().unwrap()));
        let shell = lines.next().unwrap().unwrap();
        assert_eq!(lines.next().unwrap().unwrap(), "ready", "{way:?}");
        child.kill().unwrap();
        child.wait().unwrap();
        let start = Instant::now();
        while std::path::Path::new("/proc").join(&shell).exists() {
            assert!(start.elapsed() < Duration::from_secs(5), "{way:?}: the shell {shell} outlived its run");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(lines.next().is_none(), "{way:?}");
        std::thread::sleep(Duration::from_secs(2));
        assert!(!dir.join("late").exists(), "{way:?}: something the command started went on");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// The same at any moment of the start of a program that needs no shell: its guard is there before it is, and hears of the end of the run however early that comes.
#[test]
#[cfg(target_os = "linux")]
fn a_run_killed_at_its_start_leaves_no_program() {
    // @returns the processes that have a number of seconds of this test's own among their arguments.
    let left = || -> Vec<String> {
        let own = format!("7{:07}", std::process::id());
        // @param process: one of them.
        let args = |process: std::fs::DirEntry| std::fs::read_to_string(process.path().join("cmdline")).ok();
        std::fs::read_dir("/proc").unwrap().flatten().filter_map(args).filter(|args| args.contains(&own)).collect()
    };
    let sleep = format!("/bin/sleep 7{:07}", std::process::id());
    let two = format!("/bin/sh -c \"{sleep} & {sleep}; :\"");
    for round in 0..240_u64 {
        let args = [["run", &sleep], ["run", &two], ["run_batch", &sleep]][round as usize % 3];
        let mut child = lajush().args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("run lajush");
        std::thread::sleep(Duration::from_micros(round * 10));
        child.kill().unwrap();
        child.wait().unwrap();
    }
    let start = Instant::now();
    while !left().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(5), "outlived their runs: {:?}", left());
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A command that is only a program starts without a shell, and nothing tells the program or the caller so. An assignment in front of the same command has the shell start it.
#[test]
#[cfg(target_os = "linux")]
fn a_program_alone_starts_as_a_shell_starts_it() {
    let dir = std::env::temp_dir().join(format!("lajush_parity_alone_{}", std::process::id()));
    std::fs::create_dir_all(dir.join("real")).unwrap();
    std::os::unix::fs::symlink(dir.join("real"), dir.join("link")).unwrap();
    let link = dir.join("link");
    let link = link.to_str().unwrap();
    let environments: &[&[(&str, &str)]] = &[
        &[],
        &[("PWD", link), ("OLDPWD", "/")],
        &[("PWD", "/"), ("OLDPWD", "/no/such")],
        &[("OLDPWD", ""), ("SHLVL", "7")],
        &[("SHLVL", "x"), ("PS1", "a"), ("PS4", "b")],
        &[("SHLVL", "-3"), ("_", "x"), ("a-b", "1"), ("1a", "")],
        &[("SHLVL", "999")],
        &[("SHLVL", "5000")],
        &[("BASH_FUNC_x%%", "() { echo hi; }"), ("IFS", ":")],
        &[("UID", "7"), ("HOSTNAME", "h"), ("TERM", ""), ("OPTIND", "3")],
        &[("PATH", "")],
        &[("PATH", "/no/such:/usr/bin:/bin")],
    ];
    let commands = [
        "/usr/bin/env",
        "/bin/sh -c 'echo $PPID | grep -c .; cat; echo no >&2; exit 3'",
        "/bin/sh -c 'kill -TERM $$'",
        "/bin/sh -c 'kill -SEGV $$'",
        "/bin/sh -c 'set -- /proc/self/fd/*; echo $#; grep ^Sig[BI] /proc/self/status'",
        "/bin/no-such-program 'a b'",
        "no-such-program-either",
        "/usr/bin",
        "./env",
        "dash -c 'echo \"$0\" \"$@\"' x 'a  b' \"c\"d ü",
    ];
    for environment in environments {
        for command in commands {
            for way in [&["run"][..], &["bash", "-c"], &["run_batch"]] {
                // @param command: what to run.
                let ran = |command: String| {
                    let mut child = lajush()
                        .args(way)
                        .arg(command)
                        .current_dir(link)
                        .env_clear()
                        .env("PATH", "/usr/bin:/bin")
                        .envs(environment.iter().copied())
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn()
                        .expect("run lajush");
                    let _ = child.stdin.take().unwrap().write_all(b"given\n");
                    let ran = child.wait_with_output().unwrap();
                    // @param bytes: what was written, in whose lines the order of the variables says nothing.
                    let plain = |bytes: &[u8]| {
                        let text = String::from_utf8_lossy(&normalized(bytes)).into_owned();
                        let mut lines: Vec<_> = text.lines().filter(|line| !line.starts_with("[1] ")).map(str::to_owned).collect();
                        lines.sort_unstable();
                        lines
                    };
                    (ran.status, plain(&ran.stdout), plain(&ran.stderr))
                };
                assert_eq!(ran(command.to_owned()), ran(format!("x=; {command}")), "{way:?} {command:?} with {environment:?}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// `lajush run_batch` has two ways on Linux, and both give the same reply: what each command wrote, how it ended, which ones were not run, and what is cut or summarised.
#[cfg(target_os = "linux")]
#[test]
fn a_batch_answers_alike_in_workers_and_in_copies() {
    let dir = std::env::temp_dir().join(format!("lajush_parity_batch_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir_name = dir.to_str().unwrap();
    let many: Vec<String> = (0..60).map(|i| format!("echo {i}; exit $(({i} % 3))")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let two: &[(&str, &str)] = &[("LAJUSH_MAX_CALLS", "2")];
    let cases: &[&[&str]] = &[
        &["echo a", "echo b >&2; exit 4", "nosuchcommand", "echo 'unclosed"],
        &["--after", "", "--after", "1", "--after", "2", "echo x > made", "cat made", "exit 3"],
        &["--after", "", "--after", "1", "--after", "2", "false", "echo never", "echo nor this"],
        &["--fail-fast", "false", "sleep 2", "echo never", "echo nor this"],
        &["--timeout-ms", "700", "echo begun; sleep 30", "(sleep 30 &); echo left", "echo quick"],
        &["kill -9 $$", "exec sh -c 'echo other; exit 7'", "echo $BASHPID $$ | { read a b; [ $a != $b ] && echo own; }", "echo next"],
        &["(sleep 0.3; echo late > late) & echo begun", "sleep 0.9; cat late"],
        &["seq 1 40000", "seq 1 40000 >&2", "yes | head -c 100000 | wc -c"],
        &["export MARK=1; cd /; umask 077; echo set", "sleep 0.1; echo ${MARK:-unset} $PWD; umask"],
        &["read line; echo \"[$line]\"", "cat; echo end"],
        &["trap 'echo bye' EXIT; echo hi", "setsid sh -c 'sleep 0.1; echo of its own'; echo done"],
        &["true"],
        &many,
    ];
    for case in cases {
        let args: Vec<&str> = ["--cwd", dir_name].iter().chain(*case).copied().collect();
        // @param way: which way to take.
        let ran = |way| {
            for made in ["made", "late"] {
                let _ = std::fs::remove_file(dir.join(made));
            }
            ask(way, "run_batch", &args, None, if case[0] == "--fail-fast" { two } else { &[] })
        };
        let (worker, forked) = (ran(Way::Worker), ran(Way::Forked));
        assert_eq!(worker.code, forked.code, "{case:?}");
        let texts = [&worker, &forked].map(|ran| String::from_utf8(normalized(&ran.stdout)).unwrap());
        assert_eq!(texts[0], texts[1], "{case:?}");
        assert_eq!(worker.stderr, forked.stderr, "{case:?}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Commands of a batch run beside each other, and none sees the pipes of another: one that leaves nothing is over although a later one runs on.
#[cfg(target_os = "linux")]
#[test]
fn commands_of_a_batch_do_not_wait_for_each_other() {
    for way in [Way::Worker, Way::Forked] {
        let ran =
            ask(way, "run_batch", &["--after", "", "--after", "", "--after", "1", "echo a", "sleep 1.5", "sleep 1; echo b"], None, &[]);
        assert_eq!(ran.code, Some(0), "{way:?}");
        assert!(ran.elapsed < Duration::from_millis(2400), "{way:?}: {:?}", ran.elapsed);
        let text = String::from_utf8(ran.stdout).unwrap();
        assert!(!text.contains("background"), "{way:?}: {text}");
    }
}

/// A batch that is killed takes everything its commands started with it, also what goes on after its command.
#[cfg(target_os = "linux")]
#[test]
fn a_killed_batch_leaves_nothing_running() {
    let dir = std::env::temp_dir().join(format!("lajush_parity_batch_killed_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for way in [Way::Worker, Way::Forked] {
        let first = "echo $$ > first; (sleep 2; echo > late) & echo left";
        let second = "echo $$ > second.new; mv second.new second; sh -c 'sleep 2; echo > late'; echo > late";
        let mut child = lajush()
            .args(["run_batch", "--cwd", dir.to_str().unwrap(), "--after", "", "--after", "1", first, second])
            .envs(way.variables())
            .env("LAJUSH_DRAIN_MS", "50")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("run lajush");
        let start = Instant::now();
        while !dir.join("second").exists() {
            assert!(start.elapsed() < Duration::from_secs(20), "{way:?}: the second command did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        let shells = ["first", "second"].map(|name| std::fs::read_to_string(dir.join(name)).unwrap());
        child.kill().unwrap();
        child.wait().unwrap();
        let start = Instant::now();
        for shell in shells {
            while std::path::Path::new("/proc").join(shell.trim()).exists() {
                assert!(start.elapsed() < Duration::from_secs(5), "{way:?}: the shell {shell} outlived its batch");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        std::fs::remove_file(dir.join("second")).unwrap();
        std::thread::sleep(Duration::from_millis(2500));
        assert!(!dir.join("late").exists(), "{way:?}: something a command started went on");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Ctrl-Break ends the run with the console's status on both backends,
/// and nothing is left running: neither backend installs a handler, so
/// the contract is the worker's by construction. (Ctrl-C cannot be
/// generated to a new process group — Windows disables it there — and
/// generating it to the whole console would signal every parallel test;
/// it reaches the same default handler Ctrl-Break does, in a process
/// with no handler of its own either way.) Windows-only.
#[test]
#[cfg(windows)]
fn ctrl_break_matches() {
    use std::os::windows::process::CommandExt;
    // CREATE_NEW_PROCESS_GROUP: the child leads its own group, so the
    // console event reaches it (and its tree) and not this test.
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CTRL_BREAK_EVENT: u32 = 1;
    for &way in WAYS {
        let mut child = lajush()
            .args(["run", "echo ready; sleep 30"])
            .envs(way.variables())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .expect("run lajush");
        let pid = child.id();
        // Wait for the command to be running before signalling it.
        let mut stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            let n = stdout.read(&mut buf).unwrap_or(0);
            let _ = tx.send(buf[..n].to_vec());
        });
        let ready = rx.recv_timeout(Duration::from_secs(10)).expect("the command never started");
        assert_eq!(text(&ready), "ready\n", "{way:?}");
        // SAFETY: plain arguments; the group is the child's own.
        let sent = unsafe { windows_sys::Win32::System::Console::GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) };
        assert_ne!(sent, 0, "GenerateConsoleCtrlEvent({CTRL_BREAK_EVENT}, {pid}) failed: {}", std::io::Error::last_os_error());
        let start = Instant::now();
        let out = child.wait_with_output().unwrap();
        assert!(start.elapsed() < Duration::from_secs(10), "{way:?}: the run did not end");
        // The console's termination status, the same either way:
        // STATUS_CONTROL_C_EXIT.
        assert_eq!(out.status.code(), Some(-1073741510), "{way:?}: {:?}", out.status);
    }
}
