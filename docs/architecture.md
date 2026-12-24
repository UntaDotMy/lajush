# Architecture

Status: current for v0.0.11
Owner role: Documentation
Review date: 22 December 2026

## Components

- CLI: command parsing, client configuration, update, usage reporting and hook responses.
- Relay: accepts MCP sessions and routes requests to a suitable core, including movement to an updated core.
- Core: owns session state and the shell engine. On selected cold paths, the shell runs in the core process to reduce process-start latency.
- [Shell engine](engine.md): brush, kept in `vendor/brush`; executes bash-compatible command lines, built-ins, pipelines, background work, timeouts, cancellation, output limits and process-tree cleanup. Most text and file commands ([Commands](commands.md) lists them) run on a thread of it; each looks for itself whether its time is up or its job was killed, since a thread cannot be ended from outside.
- Worker and fallback paths: provide process separation for selected CLI and fallback execution paths.
- Installer and updater: verify release checksums, maintain versioned installations, update current and previous pointers and support rollback.

## Design trade-offs

In-process shell execution reduces cold latency and process overhead. The shell's own `kill -9 $$` ends only its command. A crash, an abort, or a program that kills the core ends the calls that run in it; the relay in front of the core answers them, ends what they started and starts a new core for the next call ([`src/relay.rs`](../src/relay.rs), [`src/relay/shared.rs`](../src/relay/shared.rs)). Worker execution (`lajush run` with `LAJUSH_FORCE_WORKER=1`) keeps even one command apart, at the cost of a process.

On Linux the server gives memory back as soon as a command has freed it: blocks of 1 MiB and more at once, and smaller ones once 1 MiB of them is free at the end of an arena. The C library would raise its own limit to 64 MB for each arena after the first large block, and a server that had run a few heavy commands held 90 to 240 MB for nothing. That is not only memory: `fork` copies the page tables of all of it, so each program the shell started took 3 to 14 ms where it takes 2.5.

On Linux the server gives memory back as soon as a command has freed it: blocks of 1 MiB and more at once, and smaller ones once 1 MiB of them is free at the end of an arena. The C library would raise its own limit to 64 MB for each arena after the first large block, and a server that had run a few heavy commands held 90 to 240 MB for nothing. That is not only memory: `fork` copies the page tables of all of it, so each program the shell started took 3 to 14 ms where it takes 2.5.

Output handling is part of the architecture. Long output is bounded for agent context while complete output remains available through a named file when truncation occurs. Status, errors and required facts must remain visible.

### Late libraries

On Windows MSVC, `build.rs` delay-loads the in-box system DLLs a plain
run never calls (`winhttp.dll` for `fetch`, `ws2_32.dll` for std net
and MCP HTTP, and `userenv.dll` for the profile directory),
so the loader maps them only on first call; `delayimp.lib` provides
the helper, and the link arguments are scoped to the `lajush` binary,
which is never linked as a test harness (`test = false` in `Cargo.toml`):
one would use none of the libraries, and the linker warns of that. CI
refuses every warning of a build (`CARGO_BUILD_WARNINGS`), and
`tools/pe_delay_check.py` reads the list of `build.rs` and checks it
against the built program. `kernel32`,
`ntdll`, `api-ms-win-core-synch` and the randomness/security DLLs are
deliberately not delayed: the helper and early startup need them.
The PE delay-import gate in CI checks the exact delay descriptor set.

The gate is there because `link.exe` takes the names of libraries without
regard to case but sorts what it keeps of them with regard to it. Where two
import libraries name one DLL in different cases, it may put a slot before
the table that the delay helper counts from, which is a crash
(0xC0000005) at the first call, or leave a hole in the table; which of them
depends on the link order, and it warns of neither. So the gate fails
unless each library of the list has exactly one delay descriptor and no
ordinary import, its address and name tables are as long as each other,
have no hole and begin where the descriptor says, every name can be read,
and nothing else is loaded late.

## The MCP server

`lajush mcp` serves two tools, `run` and `run_batch`, over JSON-RPC 2.0 on stdin and stdout, one message per line.

- **Calls run side by side**, each in a session of its own, up to `LAJUSH_MAX_CALLS` commands at once. A call read past that waits in a queue of at most four times as many calls, and one past that is refused with an error at once. As many sessions as there are processors (4 to 16) are used at once and kept warm. A command that finds them all in use waits up to 10 ms for one to come back and then gets one more: short commands share those there are, for to start a session takes longer than they do, and commands that wait for something run beside each other (`src/pool.rs`). A batch holds one place for itself and takes more while they are free, so it never waits on itself.
- **Threads take turns at reading stdin.** The thread that reads a call gives the reader's turn to a waiting thread and then runs the call itself, so no hand-off between threads stands between a request and its command. When no thread is left waiting, a new one starts, so stdin is always read and a cancellation takes effect at once.
- **An end is complete.** A cancelled call gets no reply. Its shell looks before each command, ahead of the redirections, whether it is to end ([`src/stop.rs`](../src/stop.rs)), so that the end of a program it waited for never lets it go on. When stdin ends, every running call is stopped, queued calls are dropped, and the server exits once those calls have ended, ending the programs they started. A hard crash or abort in a command, or a program that kills the server, ends the whole session with it: the price of running the shell in this process.
- **Sessions stay warm.** Those not in use are kept for the next calls, at most four of them; a further one is shut down, which ends any background work it still held. An engine built anew for each call sent runtimes and shell templates through the allocator, which the soak test measured as steady growth of the memory on Windows.

## Platform boundary

Supported release platforms are Windows x64/arm64 and Linux x86_64/aarch64 (arm64/aarch64 since v0.0.11), each built and tested on a native runner, with a glibc 2.35 floor on both Linux architectures. The installer and updater select only the native architecture's asset and refuse any other. macOS is not supported and no macOS release asset is published; macOS support is outside the product scope, not a known limitation or release gate.
