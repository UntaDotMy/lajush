# The shell engine

Status: current for v0.0.11
Owner role: Documentation
Review date: 24 December 2026

What reads and runs the command lines given to lajush, how it is held against bash, and what it still answers differently.

## Where it comes from

lajush's shell is [brush](https://github.com/reubeno/brush), a bash-compatible shell written in Rust (MIT, [its licence](../vendor/brush/LICENSE)), changed for lajush. Its source stands in this repository, under [`vendor/brush`](../vendor/brush), so a change to the shell and a change to lajush are one pull request, checked by one CI run, and a build needs no other repository.

| Crate | What it holds |
|---|---|
| `brush-parser` | Reading: words, quotes, here-documents, arithmetic, patterns, aliases. |
| `brush-core` | Running: variables, expansion, functions, pipelines, jobs, traps, redirections, limits. |
| `brush-builtins` | `cd`, `declare`, `read`, `printf`, `trap`, `wait`, `ulimit` and the other built-in commands of bash. |
| `brush-coreutils-builtins` | The uutils coreutils (`md5sum`, `dd`, `csplit`, …) as commands inside the process. |

What agents call most (`grep`, `sed`, `awk`, `jq`, `rg`, `find`, `sort`, `tar`, `kill`, …) is lajush's own, in `src/`: see [Commands](commands.md) and [File tools](file-tools.md).

## How it is checked

- **Bash's own answers.** `tests/shell/bash.json` holds 9,576 scripts with what bash 5.2.21 answers: standard output, status, and whether it writes to standard error. CI on Linux replays them all through lajush (`tests/shell.rs`). 9,348 of them (97.6 %) are answered as by bash; the other 228 stand in a list of their own, which has to be true as well: a script that is answered right has to leave it. The scripts come from brush's compatibility cases and from lines written while each part was mended. They were chosen to find differences, so the share says nothing about everyday commands.
- **The recording is checked too.** `python3 tools/record_shell.py` asks the bash of the machine again and fails when an answer differs; `--write` records anew. Both give the scripts the same resource limits and no other descriptors than the three standard ones, whatever the machine has. A script whose answer depends on the machine (its name, its processor, its coreutils) does not belong in the file.
- The engine's own unit tests run in CI: `cargo test --manifest-path vendor/brush/Cargo.toml`.
- Clippy and the compiler refuse any warning in the engine, as in lajush.

## What a command can and cannot do to the server

One server process runs the commands of all sessions. Of what a command changes, only this command sees it, or its session:

- `umask` and `ulimit` hold for the shell that sets them and the programs it starts. The server's own mask and limits stay. A shell that is all there is to its process, as in `bash -c` and scripts, is itself held to `ulimit -t` and `ulimit -f`.
- On Linux each list, loop or function in the background has a process of its own that stands for it ([`src/stand_in.rs`](../src/stand_in.rs)): `$!` is its number, `ps`, `kill`, `pkill -P $$` and `tail --pid` of other programs find it, and what they send it reaches the list. It shares the memory of the shell and takes about 50 µs to start.
- A program that a signal ended is told of in bash's words, with bash's line numbers (`build.sh: line 7:  4242 Killed                  make`), and in the replies of the MCP server in short ones.
- `kill -9 $$`, `kill $$`, `exit` and `exec PROGRAM` end the command's shell with the status bash gives (137, 143, …), not the server.
- The programs of a command share a process group of their own, so a script's `kill 0` ends them, and neither the server nor the agent's client.
- `trap`, `set`, `shopt`, variables, functions and the folder belong to the session, or to the subshell they are set in.
- `$$` is the server's process ID. A program that signals it (`/bin/kill -9 $$`) does end the process, and the next call starts another: see [When the core dies](mcp.md#when-the-core-dies).

What a command leaves running goes on in the MCP server until its session or the server ends; `lajush run` ends it with the command. On Linux the server takes in programs that lose their parent or detach themselves, collects them when they end, and ends them with itself, also when `KILL` ends it ([`src/front/server.rs`](../src/front/server.rs)). At most 8,192 shell tasks run at once (`LAJUSH_MAX_SHELL_TASKS` sets another number, up to 32,768); one past that does not start, which the shell says at once, and `wait` gives 1 for it.

On Linux the engine starts programs itself ([`sys/unix/child.rs`](../vendor/brush/brush-core/src/sys/unix/child.rs)): the new process borrows the shell's memory until it has become the program, so that a start costs the same however much memory the server holds and however many jobs it has. `exec PROGRAM` replaces the process of `bash -c` or `lajush run`.

## How deep a script can go

A function that calls itself, `eval` in `eval`, a file that sources itself, commands inside commands, brackets in brackets: what one level needs, lajush keeps on the stack, and the stack grows by pieces of 4 MiB as it is needed. A script gets as deep as in bash, or deeper, in a thread of the server as at the start of a program, and one that never ends is told so. It cannot end the server.

| What nests | Most levels | Then |
|---|---|---|
| Functions | 7,000, or `FUNCNEST` if that is less | `f: maximum function nesting level exceeded (7000)`; the command ends with 1, as in bash with `FUNCNEST` |
| `eval`, `source` and `.` | 7,000 each | `maximum eval nesting level exceeded (7000)`; status 1 |
| Subshells in subshells: `( … )`, `$( … )`, pipelines | 1,000 | `commands nested too deeply`; status 1 |
| Brackets, quotes, `if`, `case`, … in the text of a script | what 512 MiB of stack hold: tens of thousands | `syntax error: nested too deeply` |
| `awk`: calls of a function | 100,000 | ``function `f': calls nested too deeply``; status 2 |
| Regular expressions of `grep`, `sed`, `awk`, `find` | 1,000 groups in one another | `Regular expression too big` |

Bash has no limit of its own for functions unless `FUNCNEST` sets one: it ends with a segmentation fault once the stack of 8 MiB is full, which was after 3,000 to 6,400 levels when measured.

## Ctrl-C and other interrupts

While the shell waits for a program, a pipeline or a `( … )`, Ctrl-C (`SIGINT`) is for what runs there. The shell goes on if that chose to go on, and ends with it if the signal ended it; a `trap` for `INT` runs either way. When the shell itself is at work, in a loop, in `read`, in `wait`, it ends at once. Background jobs ignore `SIGINT` and `SIGQUIT`, as in bash, except a function or built-in command started on its own with `&`, which heeds `SIGINT`. The process decides in the signal's handler ([`src/os_signals.rs`](../src/os_signals.rs), on Windows the console's, [`src/os_signals_windows.rs`](../src/os_signals_windows.rs)), so the answer does not depend on which of the two, the program's end or the signal, the shell hears of first. With job control (`set -m`) the signal reaches the program alone, and a script ends with 130 when it ended the program, after its `EXIT` trap.

## The end of a script

An `EXIT` trap runs where the shell is when it ends, as in bash: after `exit` in a function it sees the function's `local` variables and arguments, and writes where the function's output goes. Some of it depends on how the end came:

| The end | What the `EXIT` trap sees |
| --- | --- |
| `exit` in a function | the function's variables, arguments, `FUNCNAME`, options of `local -`, and redirections |
| `exit` elsewhere, in a script file or a subshell | the redirections of the commands around it, as in `{ exit 3; } > log` |
| `exit` elsewhere in `bash -c` | neither, for bash leaves the commands around it first |
| a command that fails under `set -e`, in a function | `FUNCNAME` and the arguments of the function; in a subshell its variables too |
| an unset variable under `set -u`, a signal | the script's own variables and arguments; after a signal `$?` is the status before then |

`$LINENO` in a trap for `ERR`, `DEBUG` or `RETURN` is the line of the command the trap runs for, and `caller`, `BASH_LINENO` and `FUNCNAME` count as in bash. Where bash gives the line of an earlier command (an `ERR` trap for a compound command whose redirection fails, a `RETURN` trap of a function whose body is not a `{ }` group), lajush gives the command's own.

## Jobs

`jobs`, `wait %N` and `fg` answer from a list that bash keeps in ways of its own, and scripts depend on some of them:

| What | How long the shell knows a job that is over |
| --- | --- |
| `bash -c`, `lajush run`, the MCP server | until it has waited for another program or job, or told of it |
| A script from a file or standard input | until `jobs` or `wait` has told of it |
| Inside `$(…)` and `<(…)` | the same, but the job that `$!` names stays until something tells of it |

A substitution takes jobs off the list that were known to be over when it began. A job that the shell's own `kill` ended still counts as running until the shell has waited for something, or for 10 ms: `kill %1; x=$(date); wait %1` gives 143. In bash that depends on how fast the system is; lajush gives the answer that bash gives most often. The rules are in [`src/jobs.rs`](../src/jobs.rs) and [`src/background.rs`](../src/background.rs).

A program, subshell or job that a signal ended is told of on standard error, but for `INT` and `PIPE`: `Terminated` for `TERM` and for signals the shell has a trap for, `Killed: sleep 5` otherwise. What runs directly in a substitution is not told of.

## Names of files

`*`, `?`, `[…]` and the extended patterns stand for names as in bash: sorted by their bytes over the whole name, with the slashes of the pattern as they are written before its first special part. With `shopt -s globstar`, `**` stands for everything below a folder; it goes into no folder through a link. `GLOBIGNORE` names what to leave out, and `dotglob`, `nullglob`, `failglob`, `nocaseglob` and `globskipdots` do what bash's manual says. The names of 2,000 files take 1.6 ms (bash: 2.0).

## Mistakes in a script

A mistake is told of in bash's words and with the token bash names, and ends as much as it does there:

- **In the syntax:** nothing of the command that holds it runs, nor anything behind it. That is also so for the command of a `$(…)`, which is read together with the line it stands in, before that line runs.
- **In an array's elements or a subscript** (`a=(1 2`, `a[1/0]=x`): the rest of its line is left out, `$?` is 1, and the script goes on. A wrong subscript also leaves every `eval`, sourced file and trap that it stands in, and ends a program given with `-c`.
- **In arithmetic:** the message has the expression and the part that is wrong (`1 + : syntax error: operand expected (error token is "+ ")`). A subscript that is out of range is only told of there, and its element counts as 0.

Such errors never leave a command half done. The rules are in [`brush-parser/src/error.rs`](../vendor/brush/brush-parser/src/error.rs) and [`brush-core/src/error.rs`](../vendor/brush/brush-core/src/error.rs).

## `set -x`

A trace shows what bash's shows, to the character: a `+` for the script and one more for each `eval`, sourced file, trap or substitution that the command is in, `$PS4` expanded, the parts of `for ((…))` each time they are worked out, a test with what its words have become and with a backslash before each quoted character of a pattern, and an array as it is written.

## What differs from bash

By choice:

- `extglob` is on from the start.
- `bash --dump-strings`, `-D` and `--pretty-print` are refused with a message, and `--debugger` has nothing to load, as in a bash without bashdb.
- An interactive shell (`bash -i`) reads lines as the terminal gives them, without readline's keys, and Ctrl-Z stops programs, not what runs in the shell itself.
- In the replies of the MCP server and of `lajush run`, messages of the shell itself start with `error:` or the command's name, which costs an agent fewer tokens than `bash: line 1:`. Started as `bash` or `sh`, they have bash's words and its name and line before them, and in a script file they name the file and the line in both (`build.sh: line 12: …`).
- `enable -n NAME` works for each command that runs in process, such as `enable -n sort`: the system's program is run instead.
- On Windows a loop or list in the background, such as `(sleep 5; rm x) &`, ends with `bash -c` or `lajush run`, for the shell that would go on is this process. Programs go on. In the MCP server, and on Linux everywhere, both do.

Known, and listed under `differing` in `tests/shell/bash.json`: a listing of `/dev/fd` shows what lajush has open; `declare -p PIPESTATUS` knows the variable before the first command has run; of a here-document that is opened inside a `$(…)` on one line, nothing is said when its end is missing.

## Changing it

1. Change `vendor/brush` and add the script that showed the fault to `tests/shell/bash.json` (`tools/record_shell.py --write` records bash's answer).
2. Look for the same fault elsewhere: a rule of bash is often read in more than one place, such as `declare`, `local`, `export` and `readonly`.
3. Run `cargo test --test shell`, and the engine's own tests.
