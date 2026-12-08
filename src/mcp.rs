//! `lajush mcp`: an MCP server on stdin and stdout with one tool, `run`,
//! backed by a [`Session`].

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, JsonObject, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, ReadBuf};
use tokio_util::sync::CancellationToken;

use crate::config::{CallTimeout, Config, MAX_TIMEOUT};
use crate::session::{Outcome, Session, Status, WorkerProgram};

const DESCRIPTION: &str = "Run a bash command line on Windows and return its output. \
Each call runs in a fresh shell: variables, functions, aliases and `cd` do not carry over, and stdin is empty. \
The reply is stdout, then stderr after a `[stderr]` line, then a status line such as `[exit 0 · 12 ms]`; \
long output is cut in the middle. \
Work left running in the background (`cmd &`) keeps running until the server exits; its later output is dropped.";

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
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("lajush: cannot start the runtime: {e}");
            return 1;
        }
    };
    let gone = CancellationToken::new();
    let server = Server { session: Arc::new(Mutex::new(Session::new(config, program))), gone: gone.clone() };
    let stdin = EndSignal { inner: tokio::io::stdin(), gone };
    runtime.block_on(async {
        match server.serve((stdin, tokio::io::stdout())).await {
            Ok(service) => {
                let _ = service.waiting().await;
                0
            }
            Err(e) => {
                eprintln!("lajush: MCP start failed: {e}");
                1
            }
        }
    })
}

/// Cancels `gone` when the client's stream ends, so calls still running stop
/// at once instead of holding the server through rmcp's drain wait.
struct EndSignal<R> {
    inner: R,
    gone: CancellationToken,
}

impl<R: AsyncRead + Unpin> AsyncRead for EndSignal<R> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let (room, before) = (buf.remaining(), buf.filled().len());
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        match &polled {
            // Nothing read into a buffer with room is the end of the stream.
            Poll::Ready(Ok(())) if room > 0 && buf.filled().len() == before => self.gone.cancel(),
            Poll::Ready(Err(_)) => self.gone.cancel(),
            _ => {}
        }
        polled
    }
}

#[derive(Clone)]
struct Server {
    session: Arc<Mutex<Session>>,
    /// Cancelled when the client's stream ends.
    gone: CancellationToken,
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(vec![Tool::new("run", DESCRIPTION, Arc::new(input_schema()))]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name != "run" {
            return Err(ErrorData::invalid_params(format!("unknown tool: {}", request.name), None));
        }
        let run = match RunArgs::parse(request.arguments.unwrap_or_default()) {
            Ok(run) => run,
            Err(message) => return Ok(CallToolResult::error(vec![ContentBlock::text(message)]).into()),
        };
        // One flag per call, made before the session lock so a call
        // cancelled while it waits for the lock never reaches a worker.
        let cancel = Arc::new(AtomicBool::new(false));
        let (session, flag) = (self.session.clone(), cancel.clone());
        let mut call = tokio::task::spawn_blocking(move || {
            let mut session = session.lock().unwrap_or_else(PoisonError::into_inner);
            if flag.load(Ordering::Acquire) {
                return None;
            }
            Some(session.run(&run.command, run.cwd.as_deref(), run.timeout, Some(&flag)))
        });
        let joined = tokio::select! {
            joined = &mut call => joined,
            () = context.ct.cancelled() => {
                cancel.store(true, Ordering::Release);
                call.await
            }
            () = self.gone.cancelled() => {
                cancel.store(true, Ordering::Release);
                call.await
            }
        };
        let (text, error) = match joined.map_err(|e| ErrorData::internal_error(e.to_string(), None))? {
            Some(outcome) => render(&outcome),
            None => ("[cancelled before it started]".to_owned(), true),
        };
        let content = vec![ContentBlock::text(text)];
        Ok(if error { CallToolResult::error(content) } else { CallToolResult::success(content) }.into())
    }
}

fn input_schema() -> JsonObject {
    let default_ms = Config::default().timeout.get().as_millis();
    let schema = json!({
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
    });
    let Value::Object(schema) = schema else { unreachable!("a JSON object literal") };
    schema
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
    fn parse(arguments: JsonObject) -> Result<Self, String> {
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
}
