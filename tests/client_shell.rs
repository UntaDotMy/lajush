//! A client keeps its own shell until lajush's tools are there: the hook denies nothing before, and the denials that would take the shell
//! from sessions that already run wait for these to end.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const EXE: &str = env!("CARGO_BIN_EXE_lajush");
const CLIENTS: [&str; 13] =
    ["claude-code", "codex", "zcode", "qwen", "droid", "qoder", "kiro", "copilot-cli", "cursor", "devin", "grok", "antigravity", "gemini"];

/// One test at a time: each looks at what else runs.
static ALONE: Mutex<()> = Mutex::new(());

/// @param bytes: what a program wrote.
fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A home folder of its own that Claude Code has settings in. @param name: the test's. @param settings: what they hold.
fn home(name: &str, settings: &str) -> PathBuf {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("client-shell-{name}_{}.d", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(settings_file(&home), settings).unwrap();
    home
}

/// @param home: the home folder.
fn settings_file(home: &Path) -> PathBuf {
    home.join(".claude").join("settings.json")
}

/// @param home: the home folder.
fn waiting_file(home: &Path) -> PathBuf {
    home.join(".claude").join("settings.json.lajush-waiting")
}

/// @param exe: a program. @param home: the home folder it is told. @param args: its arguments.
fn command(exe: &Path, home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(exe);
    command.args(args).env("HOME", home).env("USERPROFILE", home).env("APPDATA", home.join("AppData"));
    command.env_remove("XDG_CONFIG_HOME").env_remove("CLAUDE_CONFIG_DIR");
    command
}

/// @param home: the home folder. @param args: what lajush is asked for. @returns what it said, and that it did it.
fn lajush(home: &Path, args: &[&str]) -> String {
    let out = command(Path::new(EXE), home, args).output().unwrap();
    let said = format!("{}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{said}");
    said
}

/// An MCP server that has answered its client: this process.
struct Server(Child);

impl Server {
    /// @param exe: the program, by the name it is to have. @param home: the home folder.
    fn start(exe: &Path, home: &Path) -> Self {
        let mut child = command(exe, home, &["mcp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params":
            {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}});
        writeln!(child.stdin.as_mut().unwrap(), "{hello}").unwrap();
        let mut reply = String::new();
        BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut reply).unwrap();
        assert!(reply.contains("serverInfo"), "{reply}");
        Self(child)
    }

    /// Ends it, as a client does that closes.
    fn end(mut self) {
        drop(self.0.stdin.take());
        self.0.wait().unwrap();
    }
}

/// @param client: whose hook runs, with this process as the client.
fn hook(client: &str) -> Output {
    Command::new(EXE).args(["hook", client]).stdin(Stdio::null()).output().unwrap()
}

/// @param home: the home folder. @returns what Claude Code is told to deny.
fn denied(home: &Path) -> Value {
    let text = std::fs::read_to_string(settings_file(home)).unwrap();
    serde_json::from_str::<Value>(&text).unwrap()["permissions"]["deny"].clone()
}

/// A program named as Claude Code's is, that runs until its input ends. @param home: where it is put, and the home folder it has.
fn open_session(home: &Path) -> Server {
    let program = home.join(if cfg!(windows) { "claude.exe" } else { "claude" });
    if !program.exists() {
        #[cfg(windows)]
        std::fs::copy(EXE, &program).unwrap();
        #[cfg(unix)]
        std::fs::hard_link(EXE, &program).unwrap();
    }
    Server::start(&program, home)
}

/// Starts servers until one has nothing to wait for any more: what a session started, its worker, may end a moment after it. @param home: the home folder.
fn settle(home: &Path) {
    let until = Instant::now() + Duration::from_secs(20);
    while waiting_file(home).exists() {
        assert!(Instant::now() < until, "still waiting for {:?}", std::fs::read_to_string(waiting_file(home)));
        Server::start(Path::new(EXE), home).end();
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_client_is_denied_its_shell_only_while_it_has_the_tools() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let home = home("hook", "{}\n");
    let free = || {
        for client in CLIENTS {
            let out = hook(client);
            assert_eq!(out.status.code(), Some(0), "{client}: {}", text(&out.stderr));
            assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{client}: {}{}", text(&out.stdout), text(&out.stderr));
        }
    };
    free();
    let server = Server::start(Path::new(EXE), &home);
    for client in CLIENTS {
        let out = hook(client);
        assert!(format!("{}{}", text(&out.stdout), text(&out.stderr)).contains("`run_batch`"), "{client} is not denied");
    }
    server.end();
    free();
}

/// Where they are denied already, there is nothing to wait for.
#[test]
fn denials_wait_for_the_sessions_open_at_install_to_end() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let mine = "{\n  \"model\": \"x\"\n}\n";
    let home = home("wait", mine);
    let session = open_session(&home);
    let said = lajush(&home, &["install", "--dry-run", "claude-code"]);
    assert!(said.contains("would wait"), "{said}");
    assert!(!waiting_file(&home).exists() && denied(&home).is_null());

    let said = lajush(&home, &["install", "claude-code"]);
    assert!(said.contains(&session.0.id().to_string()) && said.contains("Bash and PowerShell"), "{said}");
    assert!(waiting_file(&home).exists() && denied(&home).is_null(), "the open session keeps its shell");
    Server::start(Path::new(EXE), &home).end();
    assert!(waiting_file(&home).exists() && denied(&home).is_null(), "another session starts, and the first still runs");
    session.end();
    settle(&home);
    assert_eq!(denied(&home), json!(["Bash", "PowerShell"]));

    let session = open_session(&home);
    let said = lajush(&home, &["install", "claude-code"]);
    assert!(!said.contains("keep Bash") && !waiting_file(&home).exists(), "{said}");
    session.end();
    lajush(&home, &["uninstall", "claude-code"]);
    assert_eq!(std::fs::read_to_string(settings_file(&home)).unwrap(), mine);
}

#[test]
fn uninstall_and_a_hook_taken_out_by_hand_end_the_wait() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let mine = "{\n  \"model\": \"x\"\n}\n";
    let home = home("undone", mine);
    let session = open_session(&home);
    lajush(&home, &["install", "claude-code"]);
    assert!(waiting_file(&home).exists());
    lajush(&home, &["uninstall", "claude-code"]);
    assert_eq!(std::fs::read_to_string(settings_file(&home)).unwrap(), mine);
    assert!(!waiting_file(&home).exists());

    lajush(&home, &["install", "claude-code"]);
    std::fs::write(settings_file(&home), mine).unwrap();
    session.end();
    settle(&home);
    assert_eq!(std::fs::read_to_string(settings_file(&home)).unwrap(), mine, "nothing is put back");
}

/// On Windows its handle keeps an ended process known, on Linux one that no one has asked about it: neither runs.
#[test]
fn a_session_that_has_ended_is_not_waited_for_while_its_starter_holds_it() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let home = home("held", "{}\n");
    let mut session = open_session(&home);
    lajush(&home, &["install", "claude-code"]);
    assert!(waiting_file(&home).exists());
    drop(session.0.stdin.take());
    std::io::copy(session.0.stdout.as_mut().unwrap(), &mut std::io::sink()).unwrap();
    settle(&home);
    assert_eq!(denied(&home), json!(["Bash", "PowerShell"]));
    session.0.wait().unwrap();
}
