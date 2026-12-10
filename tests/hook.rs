//! `lajush hook <client>`: what each client's hook entry runs before a shell
//! tool call. It must deny the call in the form that client reads, and must
//! never deny when it does not know the client.

use std::io::Write;
use std::process::{Command, Output, Stdio};

use serde_json::Value;

const EXE: &str = env!("CARGO_BIN_EXE_lajush");

/// What a client sends a hook before a shell call (Claude Code's shape).
const EVENT: &str = r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls"}}"#;

fn hook(args: &[&str]) -> Output {
    let mut child = Command::new(EXE)
        .arg("hook")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(EVENT.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}", text(&out.stdout)))
}

/// The reason names the tools to use instead, and the fix when they are missing.
fn explains(reason: &str) {
    for needed in ["`run`", "`run_batch`", "lajush install"] {
        assert!(reason.contains(needed), "{needed} missing from: {reason}");
    }
}

#[test]
fn claude_code_is_denied_by_exit_status_2_with_the_reason_on_stderr() {
    let out = hook(&["claude-code"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    explains(&text(&out.stderr));
}

#[test]
fn codex_and_zcode_are_denied_by_a_permission_decision() {
    for id in ["codex", "zcode"] {
        let out = hook(&[id]);
        assert_eq!(out.status.code(), Some(0), "{id}");
        let v = json(&out);
        let o = &v["hookSpecificOutput"];
        assert_eq!(o["hookEventName"], "PreToolUse", "{id}");
        assert_eq!(o["permissionDecision"], "deny", "{id}");
        explains(o["permissionDecisionReason"].as_str().unwrap());
    }
}

#[test]
fn cursor_is_denied_by_permission_deny() {
    let out = hook(&["cursor"]);
    assert_eq!(out.status.code(), Some(0));
    let v = json(&out);
    assert_eq!(v["permission"], "deny");
    explains(v["agent_message"].as_str().unwrap());
    explains(v["user_message"].as_str().unwrap());
}

#[test]
fn devin_is_denied_by_decision_block() {
    let out = hook(&["devin"]);
    assert_eq!(out.status.code(), Some(0));
    let v = json(&out);
    assert_eq!(v["decision"], "block");
    explains(v["reason"].as_str().unwrap());
}

#[test]
fn grok_and_antigravity_are_denied_by_decision_deny() {
    for id in ["grok", "antigravity"] {
        let out = hook(&[id]);
        assert_eq!(out.status.code(), Some(0), "{id}");
        let v = json(&out);
        assert_eq!(v["decision"], "deny", "{id}");
        explains(v["reason"].as_str().unwrap());
    }
}

#[test]
fn an_unknown_or_missing_client_is_never_denied() {
    for args in [&["nobody"][..], &[], &["claude-code", "extra"], &["claude-desktop"]] {
        let out = hook(args);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", text(&out.stderr));
        assert!(out.stdout.is_empty(), "{args:?}: {}", text(&out.stdout));
    }
}
