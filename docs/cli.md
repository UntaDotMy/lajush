# Command-line reference

Status: current for v0.0.11
Owner role: Documentation
Review date: 22 December 2026

## Commands

| Command | Purpose |
|---|---|
| `lajush --version` | Print version, release lane and build identifier. |
| `lajush run [option]... <command>` | Run one bash command line and exit with the command status. |
| `lajush run_batch [option]... <command>...` | Run independent command lines concurrently and report each result in input order. |
| `lajush mcp` | Serve MCP over standard input and output. |
| `lajush mcp --http 127.0.0.1:<port>` | Serve MCP Streamable HTTP on a loopback address. |
| `lajush install [--dry-run] [client...]` | Configure supported agent clients. |
| `lajush uninstall [--dry-run] [client...]` | Remove agent-client configuration. |
| `lajush update [--rollback]` | Apply a newer release in the current lane or return to the previous version. |
| `lajush usage <transcript.jsonl>...` | Report token and tool-call usage from supported transcript files. |
| `lajush verify <attestation> <file>...` | Check that this repository's release workflow built each file, by the `lajush.sigstore.json` of its release. Exit 1 when one is not. |
| `lajush hook <client>` | Answer a supported client shell-tool hook. |

## `run`

Options: `--cwd <dir>`, `--cap <bytes>`, `--timeout-ms <ms>` and `--file <path>`. Use `--` before a command that begins with an option-like word. `--file -` reads the command line from standard input. The default timeout is one day. A cap of `0` disables output cutting and redaction; otherwise secret-shaped output is redacted by default (`LAJUSH_REDACT_SECRETS=off` restores exact output), a stream of up to `--cap` bytes (30,000 by default) is written whole, and of a longer one the first and last parts remain (6000 bytes at most) and a named file holds the complete stream as returned. Without `--file -`, the command receives standard input. The command runs as `bash -c` runs it, so a `trap ... EXIT` handler runs when it ends; a command that is timed out or cancelled is killed and runs no handler. Exit status is the command status, `124` for timeout, `125` when the command cannot run, `137` when the shell is killed, `141` for a closed output pipe and `2` for another output-write failure.

On Linux the command's shell runs in a copy of the CLI's process, which leads a session of its own; on Windows it runs in the CLI's process, inside a job object. Either way nothing the command started goes on after `run` has ended. On Linux the CLI is the subreaper of all of it: a program whose parent is gone, a daemon with a session of its own included, comes to the CLI. When the shell ends by itself and leaves nothing, `run` ends with it. Otherwise everything below the CLI is stopped first and then killed, again until nothing is left, so that no program sees another one's end and goes on to its next step. If the CLI itself is killed, the system tells the shell's process, which ends its whole session. The time limit holds even while the CLI is held up in writing to a pipe that nobody reads. This is containment of leftovers, not a sandbox: a command runs with the user's authority and can ask another service manager to start work outside the tree, as the security model states.

With `LAJUSH_FORCE_WORKER=1` the command runs in a worker process that is started for it. On Linux a clean `run` lets that worker go only after proving that nothing the command started is still running: the worker is stopped, and its children and the CLI's own are walked in bounded passes; what they name is ended and confirmed gone. Any doubt, such as the pass cap reached or a process list that cannot be read, counts as a leftover, and the worker is ended with all it has. A worker reads only the settings it uses (`LAJUSH_FRAME_LIMIT`, `LAJUSH_DRAIN_MS` and `LAJUSH_MAX_SHELL_TASKS`); the CLI still checks the whole configuration before the command runs, so a bad value elsewhere is status `2` in each way.

## `run_batch`

Options: `--cwd <dir>`, `--cap <bytes>`, `--timeout-ms <ms>`, `--file <path>`, `--fail-fast` and repeatable `--after <list>`. With `--file`, commands are read one per line and blank lines are skipped. `--after` lists earlier command numbers for each command in turn; a command waiting on a non-zero result is not run. A stream of up to `--cap` bytes (30,000 by default) is shown whole; when all of them together pass 48,000 bytes, or 1.6 times the cap if that is more, the longest are cut first, each to at least 2048 bytes. Routine lines are counted as in the MCP tools ([What a reply shows](mcp.md#what-a-reply-shows)). A part's header is the first line of its command, 100 characters at most. At most `LAJUSH_MAX_CALLS` commands run at once, each in a fresh shell, so `cd`, variables and functions do not carry over and a command that ends its shell ends only itself. On Linux every command's shell is a copy of the running program, as that of `run` is; on Windows, and with `LAJUSH_FORCE_WORKER=1`, the shells are in a pool of warm workers that the batch uses again. Work left in the background goes on for as long as the batch runs, however much of it there is, and ends with the batch. Each part's exit status omits that command's own elapsed time; the `[batch: ...]` summary carries the batch elapsed time. Secret-shaped values in each echoed command header are redacted by default (`LAJUSH_REDACT_SECRETS=off` restores the exact header). Commands receive no standard input. Exit status is `0` only when every command exits `0`; otherwise `1`, except usage or output-write failure (`2`) and closed output pipe (`141`).

## Client configuration

Supported client identifiers are `claude-code`, `claude-desktop`, `cursor`, `devin`, `antigravity`, `zcode`, `omp`, `pi`, `codex`, `grok`, `opencode`, and since v0.0.11 `kilo`, `gemini`, `qwen`, `copilot-cli`, `droid`, `kiro`, `kimi`, `qoder`, `cline`, `amp` and `zed`. [Agent clients](clients.md) lists what each one gets. A dry run reports planned changes before configuration is modified.

## `usage`

`lajush usage <transcript.jsonl>...` reports prompts, model calls, token use,
tool-call counts, result bytes and repeated calls from supported Claude Code
transcript files. Exit status is `0` when the report is printed, `1` when a
transcript cannot be read and `2` for a usage error.

## Update and hooks

`lajush update` applies a newer release from the current lane.
`lajush update --rollback` returns to the previous version; running rollback
again moves forward. `lajush hook <client>` is an integration entry point for
supported client shell-tool hooks, not an interactive command.
