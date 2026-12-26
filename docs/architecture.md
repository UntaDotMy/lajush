# Architecture

Status: current for v0.0.13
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

In-process shell execution reduces cold latency and process overhead. The shell's own `kill -9 $$` ends only its command. A crash, an abort, or a program that kills the core ends the calls that run in it; the relay in front of the core answers them, ends what they started and starts a new core for the next call ([`src/relay.rs`](../src/relay.rs), [`src/relay/shared.rs`](../src/relay/shared.rs)). `lajush run` runs the shell in its own process on Windows, and on Linux in a copy of it ([`src/forked.rs`](../src/forked.rs)); a worker (`LAJUSH_FORCE_WORKER=1`) keeps the command apart on Windows too, at the cost of a process.

Output handling is part of the architecture. Long output is bounded for agent context while complete output remains available through a named file when truncation occurs. Status, errors and required facts must remain visible.

### Start on Linux

A program that agents start for each command is to be there at once. A shell (lajush under the name `bash`) starts and ends in half the time that bash itself takes, for these reasons:

- **Nothing to load.** The Linux programs hold all they need, the C library (musl) included, and are linked for a fixed address (`.cargo/config.toml`). So the system's loader is not started, no library is looked for, and none of the thirty-two thousand references inside the program has to be settled at each start. It also means that they run on every distribution, however old its C library is, and in a container that has nothing else in it; CI starts one in an empty folder. The addresses of the program's own code are the same in each run; those of its stack and its memory still change.
- **What a start needs stands together.** The linker of these builds, [`tools/link_in_order.py`](../tools/link_in_order.py), links the program, runs its first commands under `ptrace` to see which functions they get to, and links it again with these in front. A start then touches 80 pages of memory in place of 200, and each one it does not touch saves a microsecond or two.
- **Memory of its own.** [`src/memory.rs`](../src/memory.rs) gives each thread lists of free blocks, so that the many small ones a shell makes for each command take a few instructions and no lock. Threads hand each other free blocks by the chain, up to 64 at once, so that one that ends, or that frees what another made, takes the lock once and not for each block. Large blocks are mappings of their own that go back to the system once they are freed, so that a server does not go on holding what a heavy command took. Blocks are copied, filled and compared by [`src/memory/bytes.rs`](../src/memory/bytes.rs), 16 bytes at a time: musl has slow ones.
- **A copy in place of a second start.** `lajush run` keeps the command apart from itself, to see to its time and to whatever it leaves behind. It did that with a worker, a second start of the program; now it copies its own process, which holds little yet, and the shell starts in the copy at once ([`src/forked.rs`](../src/forked.rs)). `lajush run 'echo hello'` takes less time than `bash -c 'echo hello'`. `lajush run_batch` makes one copy for each command in the same way ([`src/forked/batch.rs`](../src/forked/batch.rs)).
- **A command that is only a program needs no shell.** For `lajush run 'cargo --version'` it is known without one what a shell would start: quotes are read, but nothing that would be expanded is in it, the name is none of the shell's own, and the variables are those that a shell hands on ([`lone.rs`](../vendor/brush/brush-core/src/lone.rs)). A small process that shares this one's memory stands where the shell would: it leads the session, has the program as its child and says how that ended ([`src/forked/started.rs`](../src/forked/started.rs)). `bash -c` becomes the program at once. Whatever is in doubt goes to the shell.
- **The last program runs beside an empty shell.** The shell of `lajush run 'cd src && ls -l'` has nothing left to do once `ls` runs, so it gives back all memory but a few pages while it waits, and ends without a delay ([`src/forked/guard.rs`](../src/forked/guard.rs)).
- **Nothing is worked out that a build can know.** The commands of the shell are a table with a place for each name, made by the compiler ([`registry.rs`](../vendor/brush/brush-core/src/builtins/registry.rs)); a shell copies an entry only when it changes one. The library that checks signatures looks at the processor once it is used, not at each start.
- **What the system gave is read where it is.** Variables are taken from the memory that the process started with ([`env.rs`](../vendor/brush/brush-core/src/sys/unix/env.rs)), lajush's own settings are picked out in one pass, and one question tells which descriptors came along.
- **A short command stays on one processor.** The copy begins where this process has just worked, with what it needs in the caches, in place of a processor that has to be woken first ([`src/forked/place.rs`](../src/forked/place.rs)). The command itself may run on any that lajush was given, and `lajush run` too after three milliseconds.
- **No second thread until something is waited for.** The shell runs on the thread it starts with. What sees to its input, output and times gets a thread ([`src/driver.rs`](../src/driver.rs)) only when a command waits or a part of it runs beside the rest, and most short commands are over before.
- **`git` on Windows without a program in between.** Git for Windows puts `cmd\git.exe` on the `PATH`, which only sets a few variables and starts the git that works. lajush starts that one, with the same variables ([`git.rs`](../vendor/brush/brush-core/src/sys/windows/git.rs)); a test compares what both tell a program that git starts. `command -v git` names the one on the `PATH`.
- **Room for files before there are threads.** Linux makes a process's table of open files larger as it fills up, and has a process with several threads wait 10 to 30 ms for that. So a shell and a server ask for room for 4,096 files ([`room.rs`](../src/room.rs)) while they have one thread, which takes 3 µs.
- **A front only where it is needed.** A shell that may leave a list or loop in the background is to end while that goes on. It gets a second process, which shares the memory of the first, before anything else is there; the first stands in front of it, passes signals on and ends as the shell does ([`src/front.rs`](../src/front.rs)). A program without a `&` has none.
- **Simple lines need no grammar.** Most lines of a script are commands of words, quotes and `$name`, joined by `;`, `&&`, `||` or `|`. Those are read in one pass, character by character ([`plain.rs`](../vendor/brush/brush-parser/src/plain.rs)), into what the grammar would make of them; a test compares the two over tens of thousands of lines. Whatever else a line holds goes to the grammar. A script of 200,000 lines takes half of bash's time when it comes through a pipe, and as long as bash's from a file.
- **A pipe is read as far as the line goes.** What stands behind the line belongs to the commands that the line starts. On Linux lajush looks at what is in the pipe without taking it, and takes one line ([`reading.rs`](../vendor/brush/brush-core/src/reading.rs)); bash reads a byte at a time.

### The end on Windows

Windows' own way to end a process stops its other threads wherever they are, and then has every library tidy up behind them. One that was stopped in the middle of the heap's work can leave that waiting for ever: about one `lajush run` in 10,000 had given its answer and did not end. lajush writes what is left in its buffers and then ends its process at once ([`src/ending.rs`](../src/ending.rs)); the system takes back all that it held, as it does anyway.

### Programs that the shell starts

- **The environment is made once.** What a program gets is kept from one start to the next, and only what has changed since is put in anew ([`handed.rs`](../vendor/brush/brush-core/src/handed.rs)). A script with 200 exported variables does not list them for each of its programs.
- **The last program takes the shell's place.** Where nothing is left to do after it, no job, trap or substitution waits and no built-in goes on, the shell becomes the program in place of starting it and waiting, as bash does for `bash -c`. The same goes for a built-in command that leaves its work to the system's program.

### Text, 64 bytes at a time

`grep`, `sed`, `awk`, `wc`, `cat -A`, `diff` and `split` look for the ends of lines, and for what a pattern must hold, with the widest instructions that the processor has ([`src/line_search.rs`](../src/line_search.rs)); each has a plain way that gives the same, and tests hold them against each other.

- **Lines without a match are passed over in blocks**, not one by one. `sed` and `awk` do so for the lines that none of their rules is about: an `awk` program that only counts does not cut its lines into fields, or read them at all where it only asks how many there are.
- **A long file is read by a second thread**, part by part, while the first uses what has come ([`src/ahead/parts.rs`](../src/ahead/parts.rs)). `diff` reads both of its files at the same time.
- **Many files** are read by several threads, and what is said of them stands in their order. Folders are read ahead in the same way ([`src/ahead.rs`](../src/ahead.rs)).
- **Checksums** are lajush's own for MD5, SHA-512 and SM3, and use the processor's instructions for the others where it has them ([`src/text/sums`](../src/text/sums)).

### A warm call

Most calls to a server are over in a fraction of a millisecond, so what they cost is the threads they pass through: each hand-over from one to the next takes 10 to 20 microseconds on Linux, more on Windows. A call has two, there and back:

- **The thread that runs a call reads the client's line itself.** Whether an update waits is looked at on the way ([`src/relay.rs`](../src/relay.rs)), at most every 20 milliseconds, and another thread takes over the reading before the call starts, so that a cancel or the next call is heard.
- **The shell has a thread of its own**, for a command that cannot be stopped must not keep its call from ending in time ([`src/core_shell.rs`](../src/core_shell.rs)). It gets the command, and its answer goes back to the thread that waits.
- **A second thread comes only when the shell's own is not enough.** While the shell's thread waits, it sees to timers and to the ends of programs. In `cat <(git log)` it reads a pipe instead, which closes once somebody has seen `git` end. So a second thread starts when a job, a coprocess or a process substitution waits while the shell's thread is busy ([`src/driver.rs`](../src/driver.rs)), and goes when the command is over.
- **The shell's thread also reads what the command wrote**, once that is over: a pipe holds 64 KiB, and most commands write less. One that takes longer than 300 microseconds gets threads that read while it writes ([`src/exec_core.rs`](../src/exec_core.rs)). Windows gives a pipe 4 KiB unless asked for more, and ends a wait up to 15.6 milliseconds late unless a timer of its own is used ([`src/moment.rs`](../src/moment.rs)); lajush does both there.
- **The next command's shell is copied ahead**, after the answer has gone.

### Another C library

What another C library would do otherwise is kept as on other programs of the system:

- Errors have GNU's names ([`src/error_texts.rs`](../src/error_texts.rs)), as scripts read them.
- `~name`, `id` and the like find users and groups in `/etc/passwd` and `/etc/group`; the system's `getent` is asked where `/etc/nsswitch.conf` names more sources, such as a directory server.
- Hosts are looked up in `/etc/hosts` and with the name servers of `/etc/resolv.conf`, and then with `getent` in the same way ([`src/hosts.rs`](../src/hosts.rs)).

### What a search keeps on Windows

On Windows a server that searches the same folders again and again spends nearly all the time opening files: each open passes the filter drivers of the system. So the server keeps what `grep -r`, `rg`, `find`, `fd` and `tree` read, for the next search ([`src/index.rs`](../src/index.rs)), and `wc` over many files uses it too. Nothing is read ahead. What a search has opened is closed as soon as its answer is out, by the threads that read it.

What is kept is never older than the search that uses it. Each search first reads what the volume's change journal has recorded since the last one, which takes microseconds, and drops every file and folder that it names. A file is kept only if nobody else has it open or mapped to memory at that moment, since the journal hears of a write as it is made but a program may hold what it writes to a mapped file until the system stores it: Windows itself says so when it grants an oplock on the file, and refuses one otherwise. The same oplock has any program that opens the file in the meantime wait until it is closed again, which is when the search is over and 25 ms later at the latest, so none is told that the file is in use. A volume without a journal is searched as before, file by file: that is every read as it is now, and slower. FAT and most network shares have none. A second drive with NTFS may have none yet; an administrator gives it one, for all programs, with `fsutil usn createjournal m=33554432 a=8388608 D:`.

It holds the texts of files up to 1 MiB, 64 MiB of them at most for each volume, and forgets a volume that no command has searched for five minutes. Of each text it also keeps which three-byte strings occur in it, and of each folder which occur in any of its files, so that a search for a word passes over most folders and files without looking into them. These are worked out once the answer is out.

The same journal lets the server remember where programs are ([`src/index/routes.rs`](../src/index/routes.rs)). To look one up takes a question for each folder of `PATH`, a millisecond where that has sixty, and every program that starts is looked up. A place is remembered with the numbers of all folders on the way there, also those behind links, and of the last folder that exists on the way to one that does not. A record of the journal about one of these, or about anything in a folder of `PATH`, has it looked up anew. Where a link is among the files of that name, or a folder of `PATH` is on a volume without a journal or depends on the current one, nothing is remembered.

The files of rules that `rg` and `fd` heed are kept in the same way: `.gitignore`, `.ignore`, `.rgignore` and `.git/info/exclude` in the searched folder and in all above it, and git's own settings, which name the user's file. Each search would otherwise look for some fifty files, most of which are not there. A file that comes into one of these folders has them read again, since the journal does not give its name to a program without an administrator's rights. Where `.git` is a file, as in a linked work tree, they are read each time.

While nobody searches, the texts take up no memory that another program could need: a fifth of a second after the last search their pages leave the server's working set ([`src/index/block.rs`](../src/index/block.rs), `Lent`). Windows keeps them as they are, on its list of memory that is free for whoever asks first, and the next search has each page back at its first touch, in less than a microsecond. The three-byte strings stay, so most texts are never asked for.

A first search is mostly waiting for the system too. So files are opened by their names in the folder that is open already, not by their paths; texts are read one behind the other into blocks of 1 MiB, where they stay ([`src/index/block.rs`](../src/index/block.rs)); a folder's files are handed to the threads in runs; and the threads that help stay for ten seconds for the next command ([`src/helpers.rs`](../src/helpers.rs)). On Linux an open file takes a few microseconds, and nothing is kept.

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
- **Nothing outlives it.** A process that `KILL` ends can do nothing more, and its programs would be nobody's. So on Linux the server runs in a copy of the process that was started, which stays in front of it with 0.3 MB of memory and one task ([`src/front/server.rs`](../src/front/server.rs)). It passes signals on and ends as the server ends. If the server is killed, its programs come to the front, which ends them; if the front is killed, the system tells the server, which ends them itself. On Windows a job object does all that.
- **Sessions stay warm.** Those not in use are kept for the next calls, as many as are used at once; a further one is shut down. An engine built anew for each call sent runtimes and shell templates through the allocator, which the soak test measured as steady growth of the memory on Windows.
- **Background work belongs to the core.** The shell of a call that leaves work running (`npm run dev &`) goes to the core, frees what only a next command would need, and stays until that work ends or the server does, whatever other calls and batches start after it.

## Platform boundary

Supported release platforms are Windows x64/arm64 and Linux x86_64/aarch64 (arm64/aarch64 since v0.0.11), each built and tested on a native runner. The Linux programs are static and need nothing of the system but its kernel. The installer and updater select only the native architecture's asset and refuse any other. macOS is not supported and no macOS release asset is published; macOS support is outside the product scope, not a known limitation or release gate.
