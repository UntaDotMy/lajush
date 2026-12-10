# lajush

> **Work in progress (v0.0.1).** Only alpha prereleases exist so far ([releases](https://github.com/UntaDotMy/lajush/releases)). Interfaces, output and numbers below may change.

A fast, native Windows command runner for AI agents. One Rust executable runs bash command lines in a bash-compatible shell kept warm in a worker process, with built-ins that start no new process per command, and serves them over MCP as two tools, `run` and `run_batch`.

## Install

Windows only: the release exe is built on GitHub's `windows-latest` runner (x64). Only alpha prereleases exist so far, so name a tag from the [releases page](https://github.com/UntaDotMy/lajush/releases): GitHub's "latest release" skips prereleases and finds none.

1. Download `lajush.exe` and `SHA256SUMS` into the folder it will stay in, such as `C:\tools\lajush`: install writes this path into every client, so moving the exe later breaks them. The hooks need a path of only a drive letter, letters, digits, `-`, `_`, `.` and slashes (no spaces). Get them from the release page or with the GitHub CLI:
   ```
   gh release download v0.0.1-alpha.2 -R UntaDotMy/lajush -D C:\tools\lajush
   ```
2. Check the download. In PowerShell, in that folder, this prints `True`:
   ```
   (Get-FileHash lajush.exe -Algorithm SHA256).Hash -eq ((Get-Content SHA256SUMS | Select-String lajush.exe).Line -split " ")[0]
   ```
3. Close your agent clients. A running Claude Code obeys the new hook at once, so its own shell is denied, but it loads lajush's tools only when it starts again.
4. See what install would change, then install (both name every client found; add client names to limit it):
   ```
   C:\tools\lajush\lajush.exe install --dry-run
   C:\tools\lajush\lajush.exe install
   ```
5. Start the clients again. In Codex, trust the lajush hook in `/hooks`. In ZCode, turn hooks on (`hooks.enabled`) and run `lajush.exe install zcode` again.

The hook is in the user settings, so it applies to every project. `lajush.exe uninstall` takes everything out again and gives each file back as it was. [Agent clients](docs/clients.md) says what each client gets.

## Use

```
lajush run <command>   run one bash command line and exit with its status
lajush mcp             serve MCP on stdin/stdout (tools: run, run_batch)
lajush update          put a newer release of this build's lane in place now
lajush install [--dry-run] [client...]    add the MCP server to the agent clients here
lajush uninstall [--dry-run] [client...]  take it out of them again
lajush hook <client>   answer a client's shell-tool hook: deny the call, pointing at `run`
lajush --version       print the version, lane and build
```

An MCP client starts it as `lajush.exe mcp`. The `run` tool takes `command`, and optionally `cwd` and `timeout_ms`. It replies with stdout, then stderr after a `[stderr]` line, then a status line such as `[exit 0 · 12 ms]`. Each call gets a fresh shell. Calls sent together run side by side, up to `LAJUSH_MAX_CALLS` commands at once (one per logical processor by default); later calls wait their turn. `run_batch` takes `commands`, a list of command lines run side by side, with an optional shared `cwd` and `timeout_ms` and `fail_fast` (do not start what still waits once one fails); it replies with each command's part in the order given, then a `[batch: …]` summary, and is an error only when no command exited 0.

Build from source with `cargo build --release` (Rust 1.99.0).

## Documentation

- [Agent clients](docs/clients.md): what `lajush install` changes in each client, the rules and the hooks.
- [As `bash.exe`](docs/bash-exe.md): lajush standing in for Git Bash.
- [Releases and updates](docs/releases.md): lanes, versions and self-update.
- [Commands](docs/commands.md): which commands are built in, how they are checked against GNU, known gaps, and bytes that are not UTF-8.
- [Benchmark](docs/benchmark.md): the full timing table.

## License

MIT
