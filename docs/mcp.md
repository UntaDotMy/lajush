# MCP reference

Status: current for v0.0.11
Owner role: Documentation
Review date: 22 December 2026

## Transports

The default transport is JSON-RPC 2.0 over standard input and output, one message per line. Streamable HTTP is available only on a loopback address through `lajush mcp --http 127.0.0.1:<port>` at `/mcp`.

HTTP requests require a bearer token. The token is supplied through `LAJUSH_HTTP_TOKEN`; when unset, a token is printed to standard error at startup. Non-loopback origins are refused. Sessions use the `Mcp-Session-Id` header, and `DELETE /mcp` ends a session. Each session is a server of its own over a core of its own, whose shell runs in the HTTP server process, so its version is the server's until the server is restarted after an update. At most 64 sessions live at once; a further `initialize` receives `503` with `Retry-After`. A session idle for 30 minutes by default is ended when the next message is posted, unless a request is still running. No server-sent stream is offered; each request is answered in the response body.

## Tools

Discovery is two-stage: `tools/list` returns compact descriptions so the
tool definitions cost little context on every turn, and this page carries
the full semantics.

### `run`

Runs one bash command line in a fresh shell: `cd`, variables and functions
do not carry over between calls, and standard input is empty. Required input
is `command`; optional inputs include `cwd` (default: the server's working
directory) and `timeout_ms`; when `timeout_ms` is omitted,
`LAJUSH_TIMEOUT_MS` applies, defaulting to 120000 ms (120 seconds). On
timeout the command and everything it started are stopped. The response
contains standard output, then standard error after a `[stderr]` line when
present, then a final status line such as `[exit 0 · 12 ms]`. Long output
keeps its first and last lines; its `[... cut: <command> ...]` line prints
the rest from a file. Output given before may come as a
`[same output as ...]` note or as the lines that changed
(`[stdout changed since ...]`), each naming a file with all of it; a
`· cached` mark means the answer came from memory. Calls sent together run
side by side. Work left in the background (`cmd &`) keeps running until the
server exits, however many calls come after it; its later output is dropped, but all that was written before
the command ended is in the reply.

### `run_batch`

Runs multiple command lines side by side, each in its own fresh shell.
Required input is `commands`; optional inputs include shared `cwd`,
`timeout_ms` per command (same 120-second server default, stopping the
command and everything it started), `fail_fast` (once a command fails, do
not start the ones still waiting; default false) and dependency ordering
through `after`: for each command in turn, the numbers, as in its `[n]`
line, of earlier commands it waits for; when one of them did not exit 0 it
is not run, and only the order changes. At most `LAJUSH_MAX_CALLS` commands
run at once (by default four per logical processor, and no fewer than 16);
the rest wait their turn. More of them than there are processors run at once
only where those that run take longer than 10 ms. Each command still runs through its usual fresh shell.
Results retain input order, each part headed `[n] command` with its
output and status, and end with a `[batch: ...]` summary.
Secret-shaped values in the echoed command header are redacted by
default, as command output is; `LAJUSH_REDACT_SECRETS=off` restores the
exact header. The call is an
error only when no command exited 0. The summary carries the batch elapsed time; a part's exit status omits that command's own elapsed time.

## Linux: the warm MCP path is the fast path

On Linux, agents should run commands through the MCP `run` and
`run_batch` tools, not by starting `lajush run` for each command. The
MCP server stays resident, so a call pays no process start; each
`lajush run` CLI call starts a fresh process and a fresh shell.

Measured on one Linux virtual machine with lajush 0.0.10 (n=50 per
case, interleaved with native bash, machine under load, so treat the
absolute values as indicative, not a guarantee): MCP warm `true`
median 0.15 ms and `echo hello` median 0.10 ms, against `lajush run`
cold medians of about 6.3 ms and 6.0 ms and `bash -c` medians of about
3.1 ms. The cold CLI therefore costs roughly 3 ms more per command
than a new native bash, while the warm MCP path is roughly an order
of magnitude faster than either cold path for small commands. Large
commands are dominated by their own work and the difference matters
less. The Linux benchmark gate in CI (`bench-linux.yml`, see
[Benchmark](benchmark.md)) re-measures cold CLI, MCP warm, `run_batch`,
resident memory and reply bytes against native bash on every change
to `dev`, so these numbers are checked rather than assumed.

## Concurrency and output

Concurrent calls are bounded by `LAJUSH_MAX_CALLS`, defaulting to four per logical processor and no fewer than 16: much of what agents start waits for a program, a disk or a server. Excess calls wait in a queue of at most four times that many calls; a call past that limit is refused immediately. Replies leave out colour codes and text that a carriage return overwrites, and redact secret-shaped output and `run_batch` command headers by default (`LAJUSH_REDACT_SECRETS=off` restores exact output). Eligible read-only pipelines over unchanged files can be answered from memory and are marked `cached` in the status line. [Configuration](configuration.md) names the setting for each of the rules below.

### What a reply shows

An agent that gets half an answer asks again, and every further turn costs more than the bytes the cut saved. So a reply is meant to be enough (before v0.0.11 every stream past 4096 bytes was cut to that size):

- **A stream of up to 30,000 bytes comes back whole.** That is as much as Claude Code's own shell tool shows. `LAJUSH_OUTPUT_CAP` sets another size.
- **A longer one comes back as at most 6000 bytes**: its first and last lines, a `[summary: …]` of the files its lines name and of its error and warning lines, and one line that says what was cut and how to read on:

  ```text
  [... lines 104-2816 of 2931 cut, 104-798 next: sed -n '104,798p' "/tmp/lajush-output/lajush-output-7-0.txt" ...]
  ```

  The command prints as much as a reply shows whole, so its answer is not cut again. The file holds all of the output.
- **Routine lines are counted.** In a stream past 4096 bytes, eight or more lines in a row that only say that a step went well (`test … ok`, `Compiling …`, `--- PASS: …`, `✓ … (3 ms)`, `Downloading …`) become the first of them and a count, and so does one line that repeats. A line that names an error or a warning is never one of them. Source code and data come as they are, unless they hold one and the same line eight times in a row. `LAJUSH_FOLD=off` shows every line.

  ```text
  running 472 tests
  test awk::run::tests::awk_patterns_become_gnu_ere ... ok
  [... 471 more lines like it; all output in "/tmp/lajush-output/lajush-output-7-1.txt" ...]
  test result: ok. 472 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 15.05s
  ```
- **A name that lines in a row share is said once.** In a stream past 4096 bytes, three or more hits of a search in one file (`src/fold.rs:12:…`, with their lines of context) stand under that file's name, and so do four or more lines that start with a path in one folder: names, as `find` and `git ls-files` print them, or a hit or two in each of several files. Nothing is left out: the heading is just what was taken off, and one line says so. It is done only where it saves 400 bytes or more, and `LAJUSH_FOLD=off` turns it off too. What a command writes to a pipe or a file is never touched.

  ```text
  [each line under a heading was printed with that heading in front of it, up to the next blank line]
  src/fold.rs:
  12:const RUN: u64 = 8;
  85:            if self.count < RUN {

  src/jq/
  ast.rs
  lex.rs
  ```
- **One reply holds at most 48,000 bytes of output**, stdout and stderr and all commands of a `run_batch` together. Only when they pass that are the longest cut, one after another, until all fit; the others stay whole. The tools tell Claude Code (`anthropic/maxResultSizeChars`) to take their answers as they are, since it puts answers past 50,000 characters in a file otherwise.
- **Output the agent already has is not sent again**: see [Repeated and changed output](#repeated-and-changed-output).

The files go in `LAJUSH_OUTPUT_DIR` (`lajush-output` in the temporary folder by default) and hold at most 16 MiB each and 256 MiB together; the oldest go first. They outlive the server, so a file a reply named can still be read in a later session. A later start removes those older than a day. That is best effort, not a promise that a file is there for a day.

What this changes, over the 2,930 command outputs of one long Claude Code session (14.5 MB; 2.8 KB the median, 12.9 KB the 90th percentile):

| | Cut past 4096 bytes | Now |
|---|---:|---:|
| Replies that were cut | 1,183 | 1 |
| Further calls to read all that was cut | 2,579 | 35 |

Studies of coding agents come to the same end: the number of turns explains most of what a session costs and the size of the answers little ([TurnCost](https://arxiv.org/abs/2610.15093)), and cutting tool output hard can raise the bill, since the agent goes back for the rest ([Token Reduction Is Not Cost Reduction](https://arxiv.org/abs/2607.12161)).

### Repeated and changed output

When a command run again in the same folder gives the same status and output as last time, and that output is at least `LAJUSH_SAME_MIN` bytes (4096 by default), the reply carries a `[same output as …]` note naming a file that holds it. An agent that has not seen the first answer asks once more and gets the output.

When its stdout is different, and the lines that changed (two lines around each, as unified-diff hunks) are under half of it and smaller than the reply they replace, the reply carries those lines under a `[stdout changed since …]` line naming a file that holds all of it. That also works when the output was cut both times and the change sits in the middle: the kept files are compared, up to 4 MiB and 100,000 lines each. When the changed lines cannot be shown and the output is cut, a notice above it says that it changed, or that the part cut could not be compared.

`LAJUSH_DELTA=off` turns the changed lines off (the notice stays); `LAJUSH_SAME_MIN=off` turns off both.

### Answers from memory

A pipeline of plain words joined by `|`, made of built-ins that only read and reading at least one existing file, is answered from memory while each file is still the same file with the same size and times. The status line then says `· cached`. The built-ins are `cat`, `head`, `tail`, `wc`, `grep`, `sort`, `uniq`, `cut`, `tr`, `seq`, `echo`, `sed -n N,Mp`, `rev`, `strings`, `cmp`, `diff`, `column`, `file`, `od`, `tac`, `base64`, the `*sum` checksums without `-c`, and `jq` or `yq` with a filter that reads no clock, environment or further input. A file written in the last two seconds is never cached, and identical calls that run together share one run. `LAJUSH_CACHE=off` turns this off.

### What the server says when it ends

When the server ends it writes one line to standard error that counts its calls, cached answers, notes and changed-line replies, and the bytes that commands wrote against the bytes it sent. It also counts its guesses at each next `run` call (the call that followed the same one last time): how many were right, and how many of those the cache could have answered ahead. None of the guessed calls is run.

## When the core dies

Commands run inside the core process, which is what makes a small one take less than a millisecond. The client talks to a relay in front of it. A program that kills the core (`/bin/kill -9 $$`) ends the calls that are running: each is answered with an error that says what became of it, and every program that they had started ends. The next call starts a new core, in the folder the client began in and without the variables and background work of the old one. With `LAJUSH_SHARED=on` this holds for every client of the core. A lajush that runs from a single program file outside the installed layout has its first core in the relay, and ends with it, as does what its commands started.

## Relay and shared core

By default, standard-input/output MCP operation uses a relay so a later
request can move to an updated core without restarting the client. With
`LAJUSH_SHARED=on`, `lajush mcp` is a thin relay to one core shared by every
client started the same way: the same program file, user, elevation and
environment, which together name the core's pipe (`LAJUSH_PIPE` names it
instead). The first client starts the core. Answers kept in memory serve every
client, while each keeps its own same-output notes, runs commands without `cwd`
in the folder it was started in (a relative `cwd` is taken from there), and runs
as many commands at once as its own `LAJUSH_MAX_CALLS` allows. Commands run with
the environment of the client that started the core, so clients share a core only
when their environments match, unless `LAJUSH_PIPE` joins them. The pipe admits
only the user (at high integrity when elevated) and no remote client, and a
client talks only to a core that runs the same program file. The core ends once
no client has been connected for `LAJUSH_CORE_IDLE_MS` (ten minutes by default). See [Releases and updates](releases.md)
and [Configuration](configuration.md).
