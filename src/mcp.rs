//! `lajush mcp`: an MCP server on stdin and stdout with one tool, `run`,
//! backed by a [`Session`]. Messages are JSON-RPC 2.0, one per line.
//!
//! Speed: two threads take turns as the reader of stdin (the Leader/Followers
//! pattern). The thread that reads a request gives the reader's turn to the
//! other thread and then answers the request itself, so no hand-off between
//! threads sits between a request arriving and its command starting. A call
//! read while another runs waits in a queue; a cancellation takes effect at
//! once, whichever thread reads it.
//!
//! Calls run one at a time. A cancelled call gets no reply. When stdin ends,
//! the running call is stopped, queued calls are dropped, and the server
//! exits, which closes every worker's job.

use std::collections::VecDeque;
use std::io::{self, BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value, json};

use crate::config::{CallTimeout, Config, MAX_TIMEOUT};
use crate::session::{Outcome, Session, Status, WorkerProgram};

const DESCRIPTION: &str = "Run a bash command line on Windows and return its output. \
Each call runs in a fresh shell: variables, functions, aliases and `cd` do not carry over, and stdin is empty. \
The reply is stdout, then stderr after a `[stderr]` line, then a status line such as `[exit 0 · 12 ms]`; \
long output is cut in the middle. \
Work left running in the background (`cmd &`) keeps running until the server exits; its later output is dropped.";

/// Protocol versions with an `initialize` handshake that this server speaks,
/// oldest first; a client asking for another one gets the newest.
const PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];

/// JSON-RPC error codes.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// Serves MCP on this process's stdin and stdout until stdin ends.
pub fn main() -> u8 {
    let config = match Config::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("lajush: {}", e.0);
            return 2;
        }
    };
    // Workers get their own pipes; none of them may also hold the client's.
    let _ = crate::job::make_uninheritable(&io::stdin());
    let _ = crate::job::make_uninheritable(&io::stdout());
    let _ = crate::job::make_uninheritable(&io::stderr());
    let program = match WorkerProgram::this_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("lajush: cannot find this program: {e}");
            return 1;
        }
    };
    let server = Arc::new(Server::new(Session::new(config, program)));
    let follower = {
        let server = server.clone();
        std::thread::spawn(move || server.serve())
    };
    server.serve();
    let _ = follower.join();
    // Dropping the last handle drops the session, which closes every job.
    0
}

/// The shared state of the two serving threads.
struct Server {
    session: Mutex<Session>,
    state: Mutex<State>,
    /// Signalled when the reader's turn is free or the client is gone.
    turn: Condvar,
}

#[derive(Default)]
struct State {
    /// A thread is reading stdin.
    reading: bool,
    /// A call is running; calls read meanwhile wait in `queue`.
    busy: bool,
    queue: VecDeque<(Value, Value)>,
    /// The id and cancel flag of the running call.
    running: Option<(Value, Arc<AtomicBool>)>,
    /// Stdin has ended.
    gone: bool,
}

/// What a message asks for.
enum Message {
    /// `tools/call`, with its id and params.
    Call(Value, Value),
    /// `notifications/cancelled` for this request id.
    Cancel(Value),
    /// Any other request, with its id, method and params.
    Request(Value, String, Value),
    /// A notification or response this server does not act on.
    Ignored,
    /// Not a JSON-RPC message: the error to send, with a null id.
    Invalid(i64, String),
}

impl Server {
    fn new(session: Session) -> Self {
        Self { session: Mutex::new(session), state: Mutex::new(State::default()), turn: Condvar::new() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One serving thread: waits for the reader's turn, reads one message,
    /// gives the turn away, and acts on the message itself.
    fn serve(&self) {
        let mut line = Vec::new();
        loop {
            let mut state = self.state();
            while state.reading && !state.gone {
                state = self.turn.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
            if state.gone {
                return;
            }
            state.reading = true;
            drop(state);

            line.clear();
            let read = io::stdin().lock().read_until(b'\n', &mut line);

            let mut state = self.state();
            state.reading = false;
            if matches!(read, Ok(0) | Err(_)) {
                state.gone = true;
                state.queue.clear();
                if let Some((_, flag)) = &state.running {
                    flag.store(true, Ordering::Release);
                }
                self.turn.notify_all();
                return;
            }
            self.turn.notify_one();
            match classify(&line) {
                Message::Call(id, params) => {
                    if state.busy {
                        state.queue.push_back((id, params));
                        continue;
                    }
                    state.busy = true;
                    drop(state);
                    self.run_calls(id, params);
                }
                Message::Cancel(id) => {
                    match &state.running {
                        Some((running, flag)) if *running == id => flag.store(true, Ordering::Release),
                        _ => state.queue.retain(|(queued, _)| *queued != id),
                    }
                }
                Message::Request(id, method, params) => {
                    drop(state);
                    self.answer(id, &method, &params);
                }
                Message::Ignored => {}
                Message::Invalid(code, message) => {
                    drop(state);
                    send(&error(&Value::Null, code, &message));
                }
            }
        }
    }

    /// Runs a call, then every call queued meanwhile.
    fn run_calls(&self, mut id: Value, mut params: Value) {
        loop {
            self.call(id, &params);
            let mut state = self.state();
            match state.queue.pop_front() {
                Some((next_id, next_params)) => (id, params) = (next_id, next_params),
                None => {
                    state.busy = false;
                    return;
                }
            }
        }
    }

    /// Runs one `tools/call` and sends its reply, unless it was cancelled.
    fn call(&self, id: Value, params: &Value) {
        let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
        if name != "run" {
            return send(&error(&id, INVALID_PARAMS, &format!("unknown tool: {name}")));
        }
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(map)) => map.clone(),
            Some(other) => return send(&error(&id, INVALID_PARAMS, &format!("`arguments` must be an object, not {other}"))),
        };
        let run = match RunArgs::parse(arguments) {
            Ok(run) => run,
            Err(message) => return send(&reply(&id, tool_result(&message, true))),
        };
        let flag = Arc::new(AtomicBool::new(false));
        {
            let mut state = self.state();
            if state.gone {
                return;
            }
            state.running = Some((id.clone(), flag.clone()));
        }
        let outcome = self.session.lock().unwrap_or_else(PoisonError::into_inner).run(
            &run.command,
            run.cwd.as_deref(),
            run.timeout,
            Some(&*flag),
        );
        self.state().running = None;
        // A cancelled request gets no reply.
        if outcome.status != Status::Cancelled {
            let (text, is_error) = render(&outcome);
            send(&reply(&id, tool_result(&text, is_error)));
        }
    }

    /// Answers a request other than `tools/call`.
    fn answer(&self, id: Value, method: &str, params: &Value) {
        let result = match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or_default();
                let version = if PROTOCOL_VERSIONS.contains(&asked) { asked } else { PROTOCOL_VERSIONS[PROTOCOL_VERSIONS.len() - 1] };
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "lajush", "version": env!("CARGO_PKG_VERSION")}
                })
            }
            "ping" => json!({}),
            "tools/list" => json!({"tools": [{"name": "run", "description": DESCRIPTION, "inputSchema": input_schema()}]}),
            _ => return send(&error(&id, METHOD_NOT_FOUND, &format!("method not found: {method}"))),
        };
        send(&reply(&id, result));
    }
}

/// Reads one line as a JSON-RPC message.
fn classify(line: &[u8]) -> Message {
    let text = line.trim_ascii();
    if text.is_empty() {
        return Message::Ignored;
    }
    let message: Value = match serde_json::from_slice(text) {
        Ok(m) => m,
        Err(e) => return Message::Invalid(PARSE_ERROR, format!("not JSON: {e}")),
    };
    let Value::Object(fields) = message else {
        return Message::Invalid(INVALID_REQUEST, "a message must be a JSON object".into());
    };
    let Some(method) = fields.get("method").and_then(Value::as_str) else {
        // A response to a request of ours; this server sends none.
        return Message::Ignored;
    };
    let params = fields.get("params").cloned().unwrap_or(Value::Null);
    match (fields.get("id"), method) {
        (None, "notifications/cancelled") => match params.get("requestId") {
            Some(id) => Message::Cancel(id.clone()),
            None => Message::Ignored,
        },
        (None, _) => Message::Ignored,
        (Some(id), "tools/call") => Message::Call(id.clone(), params),
        (Some(id), _) => Message::Request(id.clone(), method.to_owned(), params),
    }
}

fn reply(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn tool_result(text: &str, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

/// Writes one message as one line.
fn send(message: &Value) {
    let mut line = message.to_string();
    line.push('\n');
    let mut out = io::stdout().lock();
    // A client that stopped reading also closes stdin, which ends the server.
    let _ = out.write_all(line.as_bytes());
    let _ = out.flush();
}

fn input_schema() -> Value {
    let default_ms = Config::default().timeout.get().as_millis();
    json!({
        "type": "object",
        "properties": {
            "command": {"type": "string", "description": "Bash command line to run."},
            "cwd": {"type": "string", "description": "Working directory. Default: the server's working directory."},
            "timeout_ms": {
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_TIMEOUT.as_millis() as u64,
                "description": format!(
                    "Stop the command and everything it started after this many milliseconds. Default: the server's setting (LAJUSH_TIMEOUT_MS, else {default_ms})."
                )
            }
        },
        "required": ["command"],
        "additionalProperties": false
    })
}

/// The arguments of one `run` call, checked.
#[derive(Debug, PartialEq)]
struct RunArgs {
    command: String,
    cwd: Option<String>,
    timeout: Option<CallTimeout>,
}

impl RunArgs {
    /// Checks the arguments; the error names the argument at fault. A null
    /// value counts as absent, as some clients send one for an unset field.
    fn parse(arguments: Map<String, Value>) -> Result<Self, String> {
        if let Some(key) = arguments.keys().find(|k| !["command", "cwd", "timeout_ms"].contains(&k.as_str())) {
            return Err(format!("unknown argument `{key}`; the arguments are command, cwd and timeout_ms"));
        }
        let text = |key: &str| match arguments.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(other) => Err(format!("`{key}` must be a string, not {other}")),
        };
        let command = text("command")?.ok_or("missing argument `command`")?;
        let cwd = text("cwd")?;
        let timeout = match arguments.get("timeout_ms") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let ms = value
                    .as_u64()
                    .ok_or_else(|| format!("`timeout_ms` must be a whole number of milliseconds, not {value}"))?;
                Some(CallTimeout::from_millis("timeout_ms", ms).map_err(|e| e.0)?)
            }
        };
        Ok(Self { command, cwd, timeout })
    }
}

/// The text a call returns, and whether it is a tool error. A command that
/// exits non-zero is not an error: its status is in the text.
fn render(outcome: &Outcome) -> (String, bool) {
    let mut text = outcome.stdout.clone();
    if !outcome.stderr.is_empty() {
        end_line(&mut text);
        text.push_str("[stderr]\n");
        text.push_str(&outcome.stderr);
    }
    end_line(&mut text);
    let ms = outcome.elapsed.as_millis();
    let (status, error) = match &outcome.status {
        Status::Done { exit } => (format!("[exit {exit} · {ms} ms]"), false),
        Status::Background { exit } => (format!("[exit {exit} · {ms} ms · background work still running]"), false),
        Status::Timeout => (format!("[timed out after {ms} ms]"), true),
        Status::Cancelled => (format!("[cancelled after {ms} ms]"), true),
        Status::WorkerDied => (format!("[the shell process died after {ms} ms]"), true),
        Status::Error(message) => (format!("[error: {message}]"), true),
    };
    text.push_str(&status);
    (text, error)
}

fn end_line(text: &mut String) {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn outcome(stdout: &str, stderr: &str, status: Status) -> Outcome {
        Outcome { stdout: stdout.into(), stderr: stderr.into(), status, elapsed: Duration::from_millis(7) }
    }

    #[test]
    fn every_status_renders() {
        for (o, expected) in [
            (outcome("a\n", "", Status::Done { exit: 0 }), ("a\n[exit 0 · 7 ms]", false)),
            (outcome("a", "b", Status::Done { exit: 1 }), ("a\n[stderr]\nb\n[exit 1 · 7 ms]", false)),
            (outcome("", "b\n", Status::Done { exit: 2 }), ("[stderr]\nb\n[exit 2 · 7 ms]", false)),
            (outcome("", "", Status::Background { exit: 0 }), ("[exit 0 · 7 ms · background work still running]", false)),
            (outcome("a\n", "", Status::Timeout), ("a\n[timed out after 7 ms]", true)),
            (outcome("", "", Status::Cancelled), ("[cancelled after 7 ms]", true)),
            (outcome("", "", Status::WorkerDied), ("[the shell process died after 7 ms]", true)),
            (outcome("", "", Status::Error("no".into())), ("[error: no]", true)),
        ] {
            let (text, error) = render(&o);
            assert_eq!((text.as_str(), error), expected, "{o:?}");
        }
    }

    fn args(value: Value) -> Result<RunArgs, String> {
        let Value::Object(map) = value else { panic!("not an object") };
        RunArgs::parse(map)
    }

    #[test]
    fn arguments_are_checked() {
        assert_eq!(
            args(json!({"command": "ls", "cwd": "C:/", "timeout_ms": 5})),
            Ok(RunArgs {
                command: "ls".into(),
                cwd: Some("C:/".into()),
                timeout: Some(CallTimeout::from_millis("timeout_ms", 5).unwrap())
            })
        );
        assert_eq!(
            args(json!({"command": "ls", "cwd": null, "timeout_ms": null})),
            Ok(RunArgs { command: "ls".into(), cwd: None, timeout: None })
        );
        for (bad, field) in [
            (json!({}), "command"),
            (json!({"command": null}), "command"),
            (json!({"command": 1}), "command"),
            (json!({"command": "ls", "cwd": 1}), "cwd"),
            (json!({"command": "ls", "timeout_ms": -1}), "timeout_ms"),
            (json!({"command": "ls", "timeout_ms": 1.5}), "timeout_ms"),
            (json!({"command": "ls", "timeout_ms": 0}), "timeout_ms"),
            (json!({"command": "ls", "extra": 0}), "extra"),
        ] {
            let err = args(bad.clone()).unwrap_err();
            assert!(err.contains(field), "{bad}: {err}");
        }
    }

    #[test]
    fn the_schema_maximum_is_the_timeout_limit() {
        assert_eq!(input_schema()["properties"]["timeout_ms"]["maximum"], json!(MAX_TIMEOUT.as_millis() as u64));
    }

    #[test]
    fn messages_are_classified() {
        assert!(matches!(classify(br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{}}"#), Message::Call(..)));
        assert!(matches!(
            classify(br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"a"}}"#),
            Message::Cancel(Value::String(_))
        ));
        assert!(matches!(classify(br#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#), Message::Request(..)));
        assert!(matches!(classify(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#), Message::Ignored));
        assert!(matches!(classify(b"  \r\n"), Message::Ignored));
        assert!(matches!(classify(b"{nope"), Message::Invalid(PARSE_ERROR, _)));
        assert!(matches!(classify(b"[1]"), Message::Invalid(INVALID_REQUEST, _)));
    }
}
