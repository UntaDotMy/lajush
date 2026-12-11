//! `lajush hook <client>`: run by the hook lajush install puts in a client,
//! before the client's own shell tool runs. It denies the call, in the form
//! that client reads, and tells the agent to use lajush's tools instead.

use std::io::{IsTerminal, Read, Write};

use serde_json::json;

/// Why the call is denied, and what to do instead.
pub const REASON: &str = "Shell commands go through the lajush MCP server here, not this shell tool: \
use its `run` tool (one command line, with `cwd` for the folder) or `run_batch` (several side by side). \
If those tools are not listed, run `lajush install` and start this client again.";

/// How a client reads a hook's denial.
enum Deny {
    /// The reason on stderr, exit status 2 (Claude Code; also what the
    /// clients that read Claude Code's hooks take as a denial).
    Exit2,
    /// `hookSpecificOutput.permissionDecision: "deny"` on stdout (Codex, ZCode).
    PermissionDecision,
    /// `permission: "deny"` on stdout (Cursor).
    Permission,
    /// `decision: "block"` on stdout (Devin).
    Block,
    /// `decision: "deny"` on stdout (Grok, Antigravity).
    Decision,
}

fn deny_for(client: &str) -> Option<Deny> {
    Some(match client {
        "claude-code" => Deny::Exit2,
        "codex" | "zcode" => Deny::PermissionDecision,
        "cursor" => Deny::Permission,
        "devin" => Deny::Block,
        "grok" | "antigravity" => Deny::Decision,
        _ => return None,
    })
}

/// Denies the shell call for `args[0]` (a client id) and returns the exit
/// status. Never denies for a client it does not know.
pub fn main(args: &[&str]) -> u8 {
    let [client] = args else {
        // Run by hand: say what it is instead of waiting for a payload.
        if std::io::stdin().is_terminal() {
            eprintln!("usage: lajush hook <client>\nA client's guard hook: it reads the client's JSON payload on standard input.");
            return 2;
        }
        // Said before the payload is read, so a stdin left open does not
        // look like a hang.
        eprintln!("lajush hook: expected one client id (usage: lajush hook <client>, payload on stdin); not denying");
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        return 0;
    };
    // Read what the client sends, so it is never left writing to a closed pipe.
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
    let Some(deny) = deny_for(client) else {
        eprintln!("lajush hook: unknown client {client:?}; not denying");
        return 0;
    };
    let out = match deny {
        Deny::Exit2 => {
            eprintln!("{REASON}");
            return 2;
        }
        Deny::PermissionDecision => json!({"hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": REASON,
        }}),
        Deny::Permission => json!({"permission": "deny", "user_message": REASON, "agent_message": REASON}),
        Deny::Block => json!({"decision": "block", "reason": REASON}),
        Deny::Decision => json!({"decision": "deny", "reason": REASON}),
    };
    let mut stdout = std::io::stdout().lock();
    // If the answer cannot be written the client sees no denial; say so.
    if writeln!(stdout, "{out}").and_then(|()| stdout.flush()).is_err() {
        eprintln!("lajush hook: could not write the denial");
        return 1;
    }
    0
}
