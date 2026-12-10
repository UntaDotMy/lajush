//! End-to-end tests of `lajush mcp`: a line-JSON MCP client over the
//! server's real stdin and stdout.

#![cfg(windows)]

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const DETACHED_PROCESS: u32 = 0x0000_0008;
const REPLY_WAIT: Duration = Duration::from_secs(20);

struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
    next_id: u64,
}

impl Client {
    fn start() -> Self {
        Self::start_with(0, "50")
    }

    fn start_with(flags: u32, drain_ms: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_lajush"))
            .arg("mcp")
            .env("LAJUSH_DRAIN_MS", drain_ms)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(serde_json::from_str(&line).expect("each line is JSON")).is_err() {
                    break;
                }
            }
        });
        let mut c = Self { stdin: child.stdin.take(), child, lines, next_id: 1 };
        let init = c.request(
            "initialize",
            json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}),
        );
        assert!(init.get("result").is_some(), "{init}");
        c.notify("notifications/initialized", json!({}));
        c
    }

    fn send(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    /// Sends a request and returns its id without waiting.
    fn start_request(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    /// Waits for the reply to `id`, skipping anything else.
    fn reply(&mut self, id: u64) -> Value {
        let until = Instant::now() + REPLY_WAIT;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(m) if m.get("id") == Some(&json!(id)) => return m,
                Ok(_) => {}
                Err(e) => panic!("no reply to {id}: {e:?}"),
            }
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.start_request(method, params);
        self.reply(id)
    }

    fn start_call(&mut self, arguments: Value) -> u64 {
        self.start_request("tools/call", json!({"name": "run", "arguments": arguments}))
    }

    /// Calls `run` and returns its text and `isError`.
    fn call(&mut self, arguments: Value) -> (String, bool) {
        let id = self.start_call(arguments);
        result_of(&self.reply(id))
    }

    fn close_stdin(&mut self) {
        self.stdin = None;
    }

    fn exited_within(&mut self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        while Instant::now() < until {
            if self.child.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn result_of(reply: &Value) -> (String, bool) {
    let result = reply.get("result").unwrap_or_else(|| panic!("not a result: {reply}"));
    let text = result["content"][0]["text"].as_str().unwrap_or_else(|| panic!("no text: {reply}"));
    (text.to_owned(), result.get("isError") == Some(&json!(true)))
}

/// Replaces the milliseconds in a status line with `N`.
fn mask(text: &str) -> String {
    let Some(end) = text.rfind(" ms") else { return text.to_owned() };
    let start = text[..end].rfind(|c: char| !c.is_ascii_digit()).map_or(0, |i| i + 1);
    format!("{}N{}", &text[..start], &text[end..])
}

/// A fresh, empty directory for one test.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lajush_mcp_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Waits until `path` holds a whole line: a redirection creates the file
/// before `echo` writes into it, so existing is not enough.
fn wait_for_file(path: &Path) {
    let until = Instant::now() + REPLY_WAIT;
    while !std::fs::read_to_string(path).is_ok_and(|text| text.ends_with('\n')) {
        assert!(Instant::now() < until, "{} never got its line", path.display());
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn alive(pid: u32) -> bool {
    let out = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).split_whitespace().any(|w| w == pid.to_string())
}

#[test]
fn lists_one_run_tool_with_a_fixed_schema() {
    let mut c = Client::start();
    let reply = c.request("tools/list", json!({}));
    let tools = reply["result"]["tools"].as_array().unwrap_or_else(|| panic!("{reply}"));
    assert_eq!(tools.len(), 1, "{reply}");
    assert_eq!(tools[0]["name"], "run");
    assert_eq!(
        tools[0]["inputSchema"],
        json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "Bash command line to run."},
                "cwd": {"type": "string", "description": "Working directory. Default: the server's working directory."},
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 86400000,
                    "description": "Stop the command and everything it started after this many milliseconds. Default: the server's setting (LAJUSH_TIMEOUT_MS, else 120000)."
                }
            },
            "required": ["command"],
            "additionalProperties": false
        })
    );
    let description = tools[0]["description"].as_str().unwrap();
    for phrase in ["fresh shell", "do not carry over", "keeps running until the server exits", "dropped"] {
        assert!(description.contains(phrase), "{phrase:?} missing from {description:?}");
    }
}

#[test]
fn renders_output_and_status() {
    let mut c = Client::start();
    let (text, error) = c.call(json!({"command": "echo hi; echo oops >&2; exit 3"}));
    assert_eq!((mask(&text).as_str(), error), ("hi\n[stderr]\noops\n[exit 3 · N ms]", false));
    let (text, error) = c.call(json!({"command": "true"}));
    assert_eq!((mask(&text).as_str(), error), ("[exit 0 · N ms]", false));
    let (text, error) = c.call(json!({"command": "printf no-newline"}));
    assert_eq!((mask(&text).as_str(), error), ("no-newline\n[exit 0 · N ms]", false));
    let (text, error) = c.call(json!({"command": "sleep 30 >/dev/null 2>&1 &"}));
    assert_eq!((mask(&text).as_str(), error), ("[exit 0 · N ms · background work still running]", false));
    let (text, error) = c.call(json!({"command": "echo before; sleep 10", "timeout_ms": 500}));
    assert_eq!((mask(&text).as_str(), error), ("before\n[timed out after N ms]", true));
}

#[test]
fn cwd_is_used() {
    let dir = scratch("cwd");
    std::fs::write(dir.join("here.txt"), "x").unwrap();
    let mut c = Client::start();
    let (text, _) = c.call(json!({"command": "ls", "cwd": dir.to_str().unwrap()}));
    assert!(text.starts_with("here.txt\n"), "{text}");
}

#[test]
fn bad_arguments_are_tool_errors_naming_the_field() {
    let mut c = Client::start();
    for (arguments, field) in [
        (json!({"command": "true", "timeout_ms": 0}), "timeout_ms"),
        (json!({"command": "true", "timeout_ms": 86400001}), "timeout_ms"),
        (json!({"command": "true", "timeout_ms": "soon"}), "timeout_ms"),
        (json!({"command": "true", "bogus": 1}), "bogus"),
        (json!({}), "command"),
    ] {
        let (text, error) = c.call(arguments.clone());
        assert!(error && text.contains(field), "{arguments}: {text}");
    }
}

#[test]
fn an_unknown_tool_is_a_protocol_error() {
    let mut c = Client::start();
    let reply = c.request("tools/call", json!({"name": "nope", "arguments": {}}));
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
}

#[test]
fn a_cancelled_call_stops_and_frees_the_session() {
    let dir = scratch("cancel");
    let cwd = dir.to_str().unwrap();
    let mut c = Client::start();
    let id = c.start_call(json!({"command": "echo > started; sleep 2; echo > late; sleep 10", "cwd": cwd}));
    wait_for_file(&dir.join("started"));
    let start = Instant::now();
    c.notify("notifications/cancelled", json!({"requestId": id, "reason": "test"}));
    // No reply comes for a cancelled request; the next call shows the session is free.
    let (text, _) = c.call(json!({"command": "echo next"}));
    assert!(text.starts_with("next\n"), "{text}");
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
    std::thread::sleep(Duration::from_secs(3).saturating_sub(start.elapsed()));
    assert!(!dir.join("late").exists(), "the cancelled command went on running");
}

#[test]
fn a_call_cancelled_while_queued_never_runs() {
    let dir = scratch("queued");
    let cwd = dir.to_str().unwrap();
    let mut c = Client::start();
    let first = c.start_call(json!({"command": "echo $$ > started; sleep 2", "cwd": cwd}));
    wait_for_file(&dir.join("started"));
    let queued = c.start_call(json!({"command": "echo > queued", "cwd": cwd}));
    std::thread::sleep(Duration::from_millis(200));
    c.notify("notifications/cancelled", json!({"requestId": queued, "reason": "test"}));
    let (_, error) = result_of(&c.reply(first));
    assert!(!error);
    // A call that reached the worker would have been stopped with it, so the
    // next call would run in a new worker.
    let pid = std::fs::read_to_string(dir.join("started")).unwrap();
    let (text, _) = c.call(json!({"command": "echo $$"}));
    assert!(text.starts_with(&pid), "worker changed: {pid:?} then {text:?}");
    assert!(!dir.join("queued").exists(), "a cancelled queued call ran");
}

#[test]
fn closing_stdin_mid_call_ends_the_server_and_its_tree() {
    let dir = scratch("gone");
    let cwd = dir.to_str().unwrap();
    let mut c = Client::start();
    c.start_call(json!({"command": "echo $$ > pid; (sleep 2 && echo > late) & sleep 30", "cwd": cwd}));
    wait_for_file(&dir.join("pid"));
    let pid: u32 = std::fs::read_to_string(dir.join("pid")).unwrap().trim().parse().unwrap();
    let start = Instant::now();
    c.close_stdin();
    assert!(c.exited_within(Duration::from_secs(3)), "server still up after {:?}", start.elapsed());
    assert!(!alive(pid), "worker {pid} outlived the server");
    std::thread::sleep(Duration::from_secs(3).saturating_sub(start.elapsed()));
    assert!(!dir.join("late").exists(), "background work outlived the server");
}

#[test]
fn closing_stdin_after_a_background_call_ends_that_work() {
    let dir = scratch("bg");
    let cwd = dir.to_str().unwrap();
    let mut c = Client::start();
    let (text, _) = c.call(json!({"command": "(sleep 2; echo > late) >/dev/null 2>&1 &", "cwd": cwd}));
    assert!(text.contains("background work still running"), "{text}");
    let start = Instant::now();
    c.close_stdin();
    assert!(c.exited_within(Duration::from_secs(3)));
    std::thread::sleep(Duration::from_secs(3).saturating_sub(start.elapsed()));
    assert!(!dir.join("late").exists(), "background work outlived the server");
}

#[test]
fn finished_commands_are_clean_with_no_drain_wait() {
    // With no drain wait, a pipe reader not yet scheduled made a finished
    // command look like it left work running, about 1 call in 400. These
    // counts caught it in about 98% of runs.
    let dir = scratch("drain");
    std::fs::write(dir.join("f.txt"), "x\n").unwrap();
    let cwd = dir.to_str().unwrap();
    let mut c = Client::start_with(0, "0");
    for i in 0..1500 {
        let (text, _) = c.call(json!({"command": "echo hi"}));
        assert_eq!(mask(&text), "hi\n[exit 0 · N ms]", "echo call {i}");
    }
    for i in 0..200 {
        let (text, _) = c.call(json!({"command": "cat -n f.txt", "cwd": cwd}));
        assert_eq!(mask(&text), "     1\tx\n[exit 0 · N ms]", "cat call {i}");
    }
}

#[test]
fn works_without_a_console() {
    let mut c = Client::start_with(DETACHED_PROCESS, "50");
    let (text, error) = c.call(json!({"command": "echo hi"}));
    assert_eq!((mask(&text).as_str(), error), ("hi\n[exit 0 · N ms]", false));
}
