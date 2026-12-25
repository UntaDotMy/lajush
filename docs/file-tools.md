# File tools, archives and small commands

Status: current for v0.0.11
Owner role: Documentation
Review date: 23 December 2026

What lajush's own `tar`, `zip`, `unzip`, `gzip`, `xz`, `bzip2`, `patch`, `chmod`, `chown` and small text tools take, and when they leave a command line to the system's program. The larger commands (`grep`, `sed`, `find`, `ls`, `awk`, `jq`, …) are in [Commands](commands.md).

## Who answers

On **Windows** lajush always answers itself: other programs stand under these names there (`tar`, `sort`, `find`).

On **Linux** a built-in takes nothing away from the system:

| Commands | Who answers on Linux |
|---|---|
| `chmod`, `chown`, `ps`, `pgrep`, `pkill`, `killall` | The system's program. lajush has these on Windows only. |
| `kill` | The shell's own, as in bash. |
| `tar -c` with plain options | lajush's own, several files read at a time: the archive is GNU's to the last bit. See [`tar`](#tar). |
| `xz` | lajush, in-process, at every level and with `-e`: threads look for matches while another writes, so a small file is packed by several processors too, and the file is that of `xz` 5.4 to the last bit. A file longer than a block (24 MiB at level 6; at the levels 0 to 3 up to four blocks' worth at once) goes into several blocks at the same time, as with `xz -T`. |
| Other `tar`, `zip`, `unzip`, `patch`, `unxz`, `xzcat`, and `xz` with options that lajush's does not know | The program `PATH` names, when there is one: archives and patches depend on all it can do. It is started so that it works on several parts at the same time: `xz` with a thread for each processor, and `tar -z`, `tar -j` and `tar -J` with lajush as what packs, and what unpacks the first two. Where there is none, as in a small container, lajush's own. |
| `bzip2`, `bunzip2`, `bzcat` | lajush, in-process, with several threads. The data is cut where bzip2 itself ends its blocks, so the result is the same to the last bit. The program `PATH` names for what lajush's does not know, such as `-v`. |
| `gzip`, `gunzip`, `zcat` | lajush, in-process: it packs with several threads, each block knowing what came before it, so the result is an ordinary file no larger than GNU's. The program `PATH` names with `-l`, `-r`, `-t` or `-v`, when the variable `GZIP` is set, or when the output is a terminal. |
| `dd`, `factor`, `numfmt`, `sync` and what else lajush would start itself again for | The program `PATH` names, when there is one, started at once. |
| `file` | lajush, in-process, for folders, links, devices, empty files and ELF programs, in the words of `file` 5.45. For what the content of another file tells, the system's `file` with its thousands of patterns; where there is none, lajush's own words for the kinds most often met. |
| `cmp`, `column`, `diff`, `dos2unix`, `unix2dos`, `fd`, `grep`, `iconv`, `rg`, `stat`, `strings`, `tree`, `which`, `xargs`, `xxd` | lajush, in-process. A command line with an option it does not know goes to the system's program as it stands (`grep --color=always`, `diff -l`), before anything is read. Where there is none, it is refused with the command's own message and status. |

The program gets the same arguments, streams, folder and environment. To hide the system's programs from one command, give it another `PATH`: `(PATH=/nowhere; tar -tf a.tar)`.

`TZ` as the shell has it decides the times these commands read and show.

## Modes, owners, links and times

- On Linux what lajush writes keeps its mode: a file that `sed -i`, `patch`, `dos2unix`, `gzip`, `xz` or `bzip2` puts in the place of another has the mode of that one, and its owner when the administrator runs it. `gzip`, `xz` and `bzip2` keep the time too.
- `tar`, `zip` and `unzip` keep modes, times and symbolic links; `tar` also hard links, and owners for the administrator. New files lose the bits of the `umask`, as with the programs they stand in for (`tar -p` keeps them all).
- Windows files have no modes or owners. There `chmod` makes a file read-only when the mode leaves its owner no write permission (`444`, `a-w`) and writable when it gives it (`644`, `u+w`); other changes (`+x`) are accepted with nothing to do, as Git Bash accepts them. `chown` checks its files and changes nothing. `tar` stores folders as 0755 and files as 0644 (0444 when read-only), owned by 0. A symbolic link that Windows does not let the account make becomes a copy of what it names.

A file is written beside its place and then takes it whole, so a stopped command leaves the old one. The mode is set before the content can be read by others.

## Nothing is written outside the folder

- `tar` and `unzip` take a leading `/` and everything up to the last `..` off member names, and say so. They make links last or refuse to write through one that the same archive made.
- `patch` refuses names that are absolute, hold `..` or lead out of the folder through a symbolic link, turned around with `-R` or not. It answers as GNU patch 2.8.1, which mended [CVE-2026-115207](https://www.openwall.com/lists/oss-security/2026/10/26/14).

## `tar`

| | |
|---|---|
| Modes | `-c`, `-x`, `-t`; the first word may be letters without `-` (`tar czf a.tgz d`) |
| Archive | `-f FILE` (`-` or none: standard input or output), `-z`, `-J`, `-j` (gzip, xz, bzip2), `-a` (by the name's ending); a packed archive is known by its first bytes when read |
| Which members | names, `-C DIR`, `-T FILE`, `-X FILE`, `--exclude=GLOB`, `--exclude-vcs`, `--wildcards`, `--strip-components=N`, `-h` (what links name) |
| Extracting | `-O` (to standard output), `-k`, `--skip-old-files`, `-m` (no times), `-p`, `--no-same-permissions`, `--same-owner`, `-o`, `-P` (names as they are) |
| Written headers | `--mode=OCTAL`, `--owner=N`, `--group=N`, `--mtime=@SECONDS`, `--numeric-owner` |
| Status | 0, or 2 after an error |

Headers are GNU's, with `L` and `K` records for long names; pax records are read. Members are copied as they are read, never held whole.

On Linux lajush packs by itself when the command line holds no more than `-c`, `-f`, `-z`, `-j`, `-J`, `-v`, `-p`, `-C`, `--exclude` and names: helper threads open and read the small files ahead of the one that is written, and long files go from file to file inside the system. Order, headers, links between files, messages and statuses are those of GNU `tar` 1.35. With anything else the system's `tar` does it, where there is one. Where there is none, lajush's own does what the table says; not there: `-r`, `-u`, `-d`, `--delete`, multi-volume, sparse and incremental archives, zstd and other compressors.

## `zip` and `unzip`

`zip`: `-r`, `-q`, `-j` (names without folders), `-0` to `-9`, `-y` (links as links), `-D` (no entries for folders), `-X` (no exact times and owners), `-x` and `-i` with wildcards, `-u` and `-f` (only newer files), `-d` (take out), `-@` (names from standard input), `-` as the archive or as a file. A member is deflated when that makes it smaller, else stored. An archive already there keeps its other members as they are. Status: 0; 3 (not a zip archive), 6 (too big without zip64), 12 (nothing to do), 15 (the archive could not be written), 16 (bad arguments), 18 (a file could not be read).

`unzip`: `-l` and `-v` (list), `-Z1` (names only), `-t` (test), `-p` and `-c` (to standard output), `-d DIR`, `-o` (overwrite), `-n` (never), `-u` and `-f` (only newer ones), `-j` (no folders), `-C` (names in any case), `-D` (folders keep their time), `-q`, `-x MEMBER…`; members may be named with wildcards. With no one to ask, a file that is there already is kept, and the rest of them too, as Info-ZIP does when its question reads the end of input. Status: 0; 1 (a file not replaced, or a name made safe), 2 or 3 (a damaged archive), 9 (no archive), 11 (a member not found), 81 (a method or an encryption it cannot read).

Not there: zip64, encryption, archive comments, and methods other than stored and deflated.

## `gzip`, `xz` and `bzip2`

With `gunzip`, `zcat`, `unxz`, `xzcat`, `bunzip2` and `bzcat`. All three follow GNU gzip in how they treat files: `FILE` becomes `FILE.gz` (`.xz`, `.bz2`) and back, the original goes unless `-k`, no file or `-` filters standard input. Options: `-c`, `-d`, `-k`, `-f`, `-q`, `-v`, `-t`, `-l`, `-r`, `-n`, `-N`, `-S SUF`, `-1` to `-9` and their long names. Data is read and written as it goes. `gzip` packs with several threads, in blocks of 128 KiB that each know what comes before, so what it makes is one ordinary member that every `gunzip` reads, about as large as GNU's but not the same byte for byte. `bzip2` and `xz` give the very bytes that the programs of these names give, on Windows too. `xz` takes `-0`, `-e` and `-T` as well: with `-T1` all goes into one block, with `-T0` or more threads each block tells its size, so that several can be unpacked at the same time. A block is held in memory while it is packed, and there are no more threads than a quarter of the machine's memory is enough for. A link, or a file with other links, is left alone unless `-f`. Status: 0; 1 for an error, 2 for a warning only.

## `patch`

Unified diffs (`diff -u`, `git diff` with its renames, copies, modes and links), context diffs and normal ones. Every CI run replays 232 answers recorded from GNU patch 2.8.1: what it says, its status, and every file it leaves behind.

A hunk is looked for near its line and, with less and less of its context (`-F N`), taken where it fits. One that fits nowhere goes to `FILE.rej`; a file changed at another place than the patch says is kept as `FILE.orig`. When a patch changes a file more than once, `FILE.rej` collects what failed each time and `FILE.orig` stays the version from before the first change. What GNU patch would ask at a terminal is answered as it is without one: with no.

Options: `-p N`, `-F N`, `-R`, `-N`, `-f`, `-t`, `-s`, `-E`, `-b`, `-z SUF`, `-l`, `-i FILE`, `-o FILE`, `-r FILE`, `-d DIR`, `--dry-run`, `--binary`, `--read-only=ignore|warn|fail`, `--no-backup-if-mismatch`, `--follow-symlinks`, `--verbose`, `-u`, `-c`, `-n` and their long names. Status: 0 when all applied, 1 when some hunk did not, 2 for trouble.

Differences from GNU: a patch with CR LF lines applies to a file whose own lines end in CR LF, where GNU reports the hunks as failed; a series may go on with a file it renamed before, or make a file again that it removed, where GNU loses that file; a `.rej` file says where a last line has no newline.

Nothing is written outside the folder, whatever names the patch holds and whatever links it makes first: a name with `..`, an absolute one and one that leads out through a link are refused, and rejects and old versions never go through a link. A file named on the command line may be anywhere.

Not there: ed scripts, binary patches, `--merge`, `--posix`, `-D`, `-Y`, `-B`, `-V`, `-g`, `-T`, `-Z`.

## `diff` and `cmp`

As GNU diffutils 3.12, to the byte: every CI run replays the answers recorded from it, which are the hunks it chooses, its messages and its statuses (0 same, 1 different, 2 trouble).

`diff` takes every output form (normal, `-u`, `-c`, `-y`, `-e`, `-f`, `-n`, `-D NAME`, `--line-format` and the rest), what to leave out (`-i`, `-E`, `-Z`, `-b`, `-w`, `-B`, `-I RE`, `--strip-trailing-cr`), folders (`-r`, `-N`, `-x`, `-X`, `-S`, `--no-dereference`, `--from-file`, `--to-file`), `-p`, `-F RE`, `--label`, `--color`, `--palette`, `-d`, `-H` and their long names. The search is Myers' with GNU's limits, so that where several sets of changes are equally short it chooses the one GNU does; its memory grows with the number of lines, not with the number of changes. A file with a NUL byte near its start is binary: two such files are read only up to the first difference.

`cmp` takes `-b`, `-i SKIP[:SKIP]`, `-l`, `-n LIMIT`, `-s`, the `SKIP` operands and sizes such as `10K` or `2MB`. It reads both files a block at a time, whatever their size.

Differences from GNU 3.12: names and values in messages stand between `'`, not curly quotes. `diff -Z` takes lines that end in several white-space characters for alike, as its manual says and GNU 3.10 does, where 3.12 reports some of them as changed even when they are the same; and `-E` still counts beside `-Z`. A control character before a tab takes up no column for `-E`, as for `-t`; 3.12 takes one off for it. `-l`, which pages with `pr`, and `--sdiff-merge-assist` go to the system's `diff`. `--help` is worded otherwise.

## Small commands

| Command | What it takes |
|---|---|
| `cmp` | Every option of GNU diffutils 3.12: see [`diff` and `cmp`](#diff-and-cmp). |
| `column` | `-t` with `-s` and `-o`, `-c N`, `-x`, as util-linux. |
| `cygpath` | Between `/c/dir/f`, `C:\dir\f` (`-w`) and `C:/dir/f` (`-m`), `-a`, `-p`, as MSYS2 for drive paths. |
| `cp`, `mv` | Every option of GNU coreutils 9.12, its questions, messages and statuses; CI replays its recorded answers. A copy shares the file's blocks where the file system can (`--reflink=auto`), is made by the system otherwise, and keeps holes; `mv` to another file system copies and then removes. See [`cp` and `mv`](#cp-and-mv). |
| `date` | Every option of GNU coreutils 9.12, texts for `-d`, `-f` and `-s` as GNU reads them (`next friday 10:00`, `3 days ago`, `@1700000000`, `TZ="Asia/Tokyo" 09:00`), and every conversion, flag and width of a format, in English whatever the locale. CI replays its recorded answers. `--debug` is left to the system's own `date`. Setting the clock (`-s`, `MMDDhhmm`) takes the same rights as it does there. |
| `df` | Every option of GNU coreutils 9.12; CI replays its recorded answers. Without operands `devtmpfs` and `squashfs` are left out besides what GNU leaves out, as Ubuntu's does: `-a` shows them. On Windows each drive is a file system (`C:`, mounted on `C:/`), and so is a volume that is mounted on a folder; its type is in small letters (`ntfs`), a drive of the network counts as remote for `-l`, and there are no numbers of files (`-i` prints `-`). |
| `diff` | Every option of GNU diffutils 3.12 but `-l`: see [`diff` and `cmp`](#diff-and-cmp). |
| `dos2unix`, `unix2dos` | Files in place, or a filter without files; `-q`. A file with a NUL byte is skipped. |
| `du` | Every option of GNU coreutils 9.12, folders in the order GNU lists them, however deep they are; CI replays its recorded answers. Several folders are read at a time, which changes nothing but the time it takes. On Windows a file's size on disk is what the drive says (compressed and sparse files take less), a file of several names counts once, and a junction is a link: it is counted and not entered. The sizes are those in the folder's entry, which Windows brings up to date when a file that is open for writing is closed. |
| `fd` | Every option of fd 10.5.2, with its statuses and messages (not the usage line below them); CI replays its recorded answers. Results come in path order, and `-x` runs commands at the same time but writes what they say in that order. Names have colors (`-c`, `LS_COLORS`, `NO_COLOR`) and links (`--hyperlink`) where fd gives them: on a terminal, or where they are asked for. |
| `file` | The kinds agents meet: text and its line ends, scripts, common images, archives and programs, devices, pipes and sockets; anything else is `data`. `-b`, `-i`, `-L`, `-h`. |
| `iconv` | `-f`, `-t`, `-c`, `-l`, `//IGNORE`, `//TRANSLIT`, the WHATWG encodings and UTF-16/32. `latin1` reads as windows-1252. |
| `ln`, `link` | Every option of GNU coreutils 9.12. On Windows a link's target is written with `\`, without which Windows cannot follow it, and `readlink` shows it with `/`; without the right to make symbolic links (Developer Mode or an administrator) `ln -s` says so. CI replays the recorded answers of these and of the next row. |
| `mkdir`, `rm`, `rmdir`, `unlink` | Every option of GNU coreutils 9.12. `rm` refuses `/` (but for `--no-preserve-root`), `.` and `..` as GNU's does, never follows a link, on Windows neither a junction nor a link to a folder, and removes read-only files there as `rm` does on Linux. Modes (`mkdir -m`) mean nothing on Windows. |
| `mktemp` | Every option of GNU coreutils 9.12, in `$TMPDIR` or `/tmp`. On Windows `$TMPDIR` is the user's folder for temporary files, and the name has `/`. |
| `realpath`, `readlink` | Every option of GNU coreutils 9.12. On Windows a path is shown as `pwd` shows it, `C:/dir/f`, a junction counts as a link, and names that differ in case alone are one for `--relative-to`. |
| `rev`, `strings` | As util-linux and GNU binutils (`-n`, `-t`, `-f`). |
| `rg` | ripgrep's search on ripgrep 16's own libraries, with its options, `RIPGREP_CONFIG_PATH`, messages and statuses; CI replays its recorded answers. Results come in path order, however many threads search. Without a path it reads standard input where that is a file or a pipe, as ripgrep does, and the folder otherwise; a socket, which some programs leave open when they start lajush, counts only if there is something in it. `-P` is PCRE2 10.46 itself, as in ripgrep's releases. `--pre` goes to the system's `rg`. `-z` reads gzip, bzip2 and xz. |
| `stat` | The report, `-t`, `-L`, `-c`, `--printf` and the `%` directives of GNU coreutils; not `-f` (the file system); `%C` prints `?`. |
| `touch` | Every option of GNU coreutils 9.12, and dates as `date -d` reads them (it is the same code): in the zone of `TZ` or the system, counted from `-r FILE` where one is given. It goes on after a file that cannot be touched. CI replays its recorded answers. |
| `tree` | `-a`, `-d`, `-L N`, `-I`, `-P`, `-f`, `-F`, `-i`, `--dirsfirst`, `--noreport`, as tree 2. |
| `which` | `-a`; a command lajush runs itself, with no program on `PATH`, prints `NAME: shell built-in command`. |
| `xargs` | Every option of GNU findutils 4.11.0, with its messages, statuses and size limits; CI replays its recorded answers. `-P N` runs N commands at a time, and input is read as commands need it. As with GNU's, a shell function is not found: `export -f f`, then `xargs bash -c 'f "$@"' _`. `-p` and `-o` need a terminal, which lajush never takes from its caller: they fail as GNU's do without one, and run nothing. On Windows a command line stops at 32,000 characters, as the system's limit is 32,767. |
| `xxd` | `-p`, `-i`, `-u`, `-c N`, `-g N`, `-l N`, `-s N`, `-r`, as vim's. |
| `kill` | As bash's: `TERM` unless another signal is named, several processes, groups (`-- -ID`), `-l` and its messages. A signal the shell sends itself (`kill $$`) or one of its jobs (`kill %1`) runs the `trap` set there; one that another program sends to `$$` reaches lajush itself. On Windows any signal but 0 ends the process, with status 128 plus its number. |
| `jobs`, `wait`, `disown` | As bash's: every option, job specs (`%1`, `%+`, `%name`, `%?part`), `wait -n` for the next job to end and `wait -p VAR` for its ID, and `kill %1` ends a job whatever it is made of. A subshell lists its own jobs, and only `$(jobs)` and `jobs \| …` those of the shell around it. A job that is over is listed until the shell has waited for another process, and always with job control (`set -m`); its status stays for `wait`. |
| `fg`, `bg` | As bash's with job control (`set -m`): a program that was stopped (`kill -STOP %1`) is listed as `Stopped` and goes on in front or behind. Without job control they say so, status 1. |
| `logout`, `suspend` | As bash's in a shell that is not a login shell or has no job control: they say so, status 1. `suspend -f` too, for it would stop lajush, and with it every other command of an MCP session. |
| `ps`, `pgrep`, `pkill`, `killall` | Windows only: processes by id or name. Signals as for `kill` there. |

## `cp` and `mv`

Both do what GNU's do, but for this:

- `cp -r` stops where a folder would be copied into itself through a link (`cp -rl t/ld ld`, where both lead to one folder). GNU's goes on until no name is long enough.
- `cp --parents` looks at the place of every file; GNU's takes each for new once it has made a folder, and then fails with `File exists`.
- `mv --strip-trailing-slashes link/ new` moves the link, as the option says. GNU's tries it with the `/` first and keeps that error.
- `mv --exchange` says why it could not (`No such file or directory`), and so does `mv f ''`. GNU's say `Unknown error -1`, and that `''` is a folder.
- On Linux `-Z` and `--context` go to the system's program where SELinux is on (those of `mkdir` too). Without it they warn or do nothing, as GNU's do.
- Windows copies files itself, with the streams beside their content and in blocks shared where the drive can do it (ReFS). A folder of any depth and a path of any length will do. Of a mode only whether a file is read-only is kept (`-p`, and for new files), owners stay those of who copies, and `--sparse` has no effect. `mv foo Foo` changes the letters.

### env, printenv, nohup, uname, arch and nproc

`env COMMAND` and `nohup COMMAND` become the command, as natively: a program keeps the number that `$!` gives and its own signals, and a command of lajush's runs inside lajush, so that `env LC_ALL=C sort` needs no `sort` of the system's.

- Variables print sorted by name, then those that the command line adds. A value prints as it is, as in every release before coreutils 9.11.
- `env --ignore-signal`, `--block-signal`, `--default-signal` and `--list-signal-handling` go to the system's `env`. Windows has no signals; there they change nothing.
- `env -a NAME` gives a program that name. A command of lajush's cannot tell it, so the system's program runs where there is one.
- On Windows `env -i` leaves `SYSTEMROOT`, `SYSTEMDRIVE` and `WINDIR`, without which no program starts there; Cygwin does the same.
- On Windows `uname`, `$OSTYPE` and `$MACHTYPE` give what Git's bash gives (`MINGW64_NT-10.0-26100`, with `-ARM64` on such a machine; `msys`; `x86_64-pc-msys`), which is what scripts ask for. The bash of Git 2.56 says `cygwin` where all before it said `msys`; lajush stays with `msys`, which scripts written for Git Bash look for.

### Text and bytes

`base32`, `base64`, `basenc`, `comm`, `expand`, `fmt`, `fold`, `join`, `nl`, `od`, `paste`, `shuf`, `split`, `sum`, `tac`, `tee`, `truncate`, `unexpand` and `yes` take every option of GNU coreutils 9.12 and give its output, messages and statuses. Differences:

- `od -t fL` reads the 80-bit numbers of x86 on every machine.
- `od` goes on with the next file after one that cannot be read, as its manual says. GNU's stops when the unreadable one is not the first.
- `split -n l/N` makes N pieces of a file with fewer bytes than N. GNU's goes on until no name is left.
- `unexpand` puts its tab before a blank of several bytes. GNU's 9.12 writes it over the first of them.
- `shuf` draws its order from the system's random numbers. With `--random-source=FILE` the order is GNU's for the same file.
- `split --filter=COMMAND` runs the command in a new lajush shell, which finds the name in `$FILE`.
- On Windows `truncate -o` counts blocks of 4,096 bytes, as its file systems do.

### How `sort` sorts

What a line is compared by becomes a number (the first 15 bytes of a text, or the value for `-n` and its like), and these numbers lie beside each other and are sorted, by several threads if there are many. Only lines with the same number are looked at again, by what comes next in them. The order is GNU's.

### Searching with several threads

`grep` and `rg` read many files with several threads and write what they find in the order of the files: the output is the same as with one. What is read from a pipe is searched as it comes. With its output going to `/dev/null`, `grep` stops at the first line it finds in each file, as GNU's does.

`find`, `ls -R` and `du` read folders ahead with helpers, and list them in the order they would have alone.

## Jobs, devices and bytes

- The ID of a job (`$!`, `jobs -p`) is its program's where the job is one program, a pipeline of them, or a program behind `env`, `nohup`, `command` or as the last command of `( … )`. Anything else has a number of its own, above every process ID, that only lajush's `kill` and `wait` know, also in a later command of the same MCP session.
- A command that runs inside lajush (`awk`, `jq`, `grep`; a loop of built-ins) has no process to end. It looks for itself whether `kill %1`, a time limit or a cancelled call has ended it, each time it reads or writes and every so often in between, and stops there; a file it had not finished (`sed -i`, `gzip`, `zip`) goes with it.
- On Linux a program that detaches itself (`setsid -f`, a daemon) goes on after its command, as under bash, and ends with the MCP server, however that ends. What has to outlive the server belongs to a service manager, such as `systemd-run --user`.
- On Windows `/dev/zero`, `/dev/random` and `/dev/urandom` are known as operands of the commands that run inside lajush, but not after `<`: write `cat /dev/zero | …`.
- `grep` prints a line that is not UTF-8 as it is, as GNU does in the C locale; in a UTF-8 locale GNU says `binary file matches` for it. A NUL byte makes a file binary in both.
