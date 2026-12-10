# lajush

> **Work in progress (v0.0.1).** There are no releases yet. Interfaces, output and numbers below may change.

A fast, native Windows command runner for AI agents. One Rust executable runs bash command lines in a bash-compatible shell kept warm in a worker process, with built-ins that start no new process per command, and serves them over MCP as a single tool, `run`.

## Use

```
lajush run <command>   run one bash command line and exit with its status
lajush mcp             serve MCP on stdin/stdout (one tool: run)
lajush update          put a newer release of this build's lane in place now
lajush --version       print the version, lane and build
```

An MCP client starts it as `lajush.exe mcp`. The `run` tool takes `command`, and optionally `cwd` and `timeout_ms`. It replies with stdout, then stderr after a `[stderr]` line, then a status line such as `[exit 0 · 12 ms]`. Each call gets a fresh shell.

Build from source with `cargo build --release` (Rust 1.99.0).

### As `bash.exe`

Copied (or linked) as `bash.exe` or `sh.exe`, lajush takes bash's command line, so a tool that runs Git Bash runs lajush with no change on its side: `bash -c '<command>' [name [args]]`, `bash -lc ...`, `bash script.sh args`, or a script on standard input, with option clusters, `-e`, `-u`, `-x`, `-o`, `-O`, `-s` and `+x` forms. MSYS-style paths name drives as in Git Bash: `/c/dir` is `C:\dir`, in `cd`, redirections, globs and program names, and `pwd -W` prints `C:/dir`. Differences from bash: `-l` reads no profile (no run reads `~/.bashrc`); interactive (`-i`) and restricted (`-r`) shells are refused; a script on standard input is read whole before it runs; program arguments are passed as written, with no MSYS path conversion.

### Releases and updates

Releases come in three lanes, `alpha`, `beta` and `release`, built by [`release.yml`](.github/workflows/release.yml) from a commit CI passed, each with `lajush.exe` and `SHA256SUMS`. `lajush --version` names the build: `lajush 0.0.1 (alpha 7, abc1234)`, `(release, …)`, or `(dev)` for a source build. The MCP server looks for a later release of its own lane at most once a day, checks the download against `SHA256SUMS`, and puts it in place at its next start, once no other process runs the same program file; `lajush update` does that at once. A `dev` build never updates; `LAJUSH_UPDATE=off` turns updates off. Only the program file that runs is updated: copy `bash.exe` again after an update.

## Status

| Commands | How they run today |
|---|---|
| `cat`, `cut`, `head`, `tail`, `grep`, `sort`, `tr`, `uniq`, `wc` | Built in, no new process per command. Every CI run replays answers recorded from GNU coreutils 9.12 for `cat`, `head`, `tail`, `wc`, `uniq`, `cut`, `tr` and `sort`, and from GNU grep 3.12 for `grep` (recursive search, `--include`/`--exclude`/`--exclude-dir` and context lines included). Known gaps: there is no `/dev/full`, so how `cat` and `head` report a full device is not compared; `head`'s hidden `--presume-input-pipe` option takes two dashes, where GNU's takes three; `grep` has no binary-file handling, `-P` or `--color=always` yet, walks a directory in the order Windows lists it (alphabetical on NTFS), and joins the digits of `-1 -2` into 12 where GNU takes 2; its back-references (`\1` to `\9`, run by the same matcher as `sed`'s) are not compared against GNU grep; `tail -f` and `-F` check their files every `-s` seconds as GNU does without inotify, do not follow a pipe or other file that is not regular, and do not notice that their reader has gone until they next write; `tail` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; `wc` prints a file name holding a line feed as is (GNU quotes it) and prints nothing for `--debug`; `uniq` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; `cut` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; its error messages show U+FFFD for a byte that is not UTF-8 (not compared with GNU); with the delimiter equal to the line end, `cut` stops reading once nothing more is selected, where GNU reads to the end; `cut --help` and `--version` are not compared against GNU; `tr` quotes with `'` where GNU uses curly quotes in UTF-8 locales and exits 13 instead of 141 when its reader closes; `tr --help` and `--version` are not compared against GNU; `sort` quotes with `'` where GNU uses curly quotes in UTF-8 locales and exits 13 instead of 141 when its reader closes; it orders text as GNU does in the `C.UTF-8` locale (byte order, ASCII-only classes), and its `--debug` names that locale; it holds all input in memory and uses no temporary files, so `-S`, `-T`, `--parallel`, `--batch-size` and `--compress-program` are checked and then change nothing (`--batch-size` has no open-file limit); `-g` reads numbers as `f64` where GNU uses `long double`, so numbers past about 1e308 or differing only after 17 significant digits can order differently; `-R` keeps equal keys together but its order, even with `--random-source`, is not GNU's; `POSIXLY_CORRECT` and `_POSIX2_VERSION` are not read; `sort --help` and `--version` are not compared against GNU. |
| `seq`, `basename`, `dirname` | Built in, and every CI run replays answers recorded from GNU coreutils 9.12. A backslash counts as a slash in `basename` and `dirname`, as in the bundled copies they replace. `seq` computes in `f64` where GNU uses `long double`, so past its fast path (whole numbers in steps of up to 200) a sequence needing more than 53 bits of precision can differ in its last digits; it exits 13 instead of 141 when its reader closes. |
| Other coreutils (`cp`, `mkdir`, …) | A bundled uutils copy started as a new process, so slow (about 10 ms a call). Being replaced one by one. |
| `find` | Built in on Windows: a port of GNU findutils 4.11.0's `find`, and every CI run replays 166 answers recorded from it. Every test and action is there except `-context`. Differences, because Windows is not Linux: directories are listed in the order Windows gives (alphabetical on NTFS); a file's mode is the one `ls -l` shows (Cygwin-style: read-only files lose `w`, directories and `.exe`, `.com`, `.bat`, `.cmd` get `x`); owners and groups are Windows account names; inode numbers are file indexes and `%D` is the volume serial number. Deliberate differences: warnings are off unless `-warn` is given (GNU turns them on when standard input is a terminal); `-execdir` does not refuse a PATH holding relative directories; `-D` and `-O` are accepted and do nothing. |
| `timeout` | Built in on Windows, after GNU coreutils 9.12, and every CI run replays 85 answers recorded from it. Windows has no signals: ending the command stands for every signal that ends a Linux process by default, and the command cannot catch it; the command and everything it starts run in a Windows job and are ended together (with `--foreground`, only the command itself). A program started from lajush gets only its standard streams: descriptors above 2 that the shell holds (`exec 3>&2`) stay with the shell. |
| `ls` | Built in. Every CI run replays answers recorded from GNU coreutils 9.12. Known gaps: no colors or hyperlinks; `-Z` prints `?`; the long format's mode, owner, group and link count are made from Windows file data, so they are not what a Linux `ls` would show. |
| `sed` | Built in: a port of GNU sed 4.10, and every CI run replays 309 answers recorded from it (back-references, `e`, `s///e` and `--debug` included). `e` and `s///e` run their command in a new lajush shell (bash, where GNU uses `/bin/sh`) that gets only exported variables and the working directory. Deliberate differences: `--version` names lajush, and `--help` leaves out GNU's home-page and bug-report lines. |
| `awk` | Built in on Windows: the language of GNU Awk (gawk) 5.4.2 in its default mode, run in process, and every CI run replays 205 answers recorded from gawk 5.4.2. `system()`, `print \| "cmd"` and `"cmd" \| getline` run their command in a new lajush shell (bash, where gawk uses `/bin/sh`) that gets only exported variables and the working directory. Differences: `--version` (and `-C`) names lajush; `-l` (load an extension) is an error, as lajush has no gawk extensions; `-i` reads the file as named or with `.awk` added, without searching `AWKPATH`; `-E` stops reading options but still lets `var=value` operands assign; `-b`, `-c`, `-d`, `-D`, `-g`, `-I`, `-L`, `-M`, `-n`, `-N`, `-o`, `-O`, `-p`, `-P`, `-r`, `-s`, `-S` and `-t` are accepted and do nothing, so `--sandbox` does not stop `system()` or redirections, `--posix` and `--traditional` keep gawk's own behaviour, and no profile, variable dump or pretty-printed program is written. |

### Bytes that are not UTF-8

lajush runs on [a fork of brush](https://github.com/UntaDotMy/brush/tree/lajush) that keeps such bytes as bytes inside the shell, as bash does: in `$'\x80'`, `echo -e`, `printf` (also `-v`), `${x@E}`, command substitution, here strings, `read` and `mapfile`. Inside the shell each such byte is held as a reserved character, U+10FE80 to U+10FEFF, and turns back into the byte where `echo`, `printf`, here documents and here strings write it. Where text has to stay text, the bytes become U+FFFD, as before: a program's arguments and environment, file paths and globs, and lajush's own built-in commands except `cut`, `sort` and `tr`, whose `-d` and `-O` (`cut`), `-t` and keys (`sort`) and sets (`tr`) take the bytes as given. Known gaps:

- A reserved character that comes from a script's text, an inherited environment value or a file name, or that escapes spell out (`printf '\xf4\x8f\xba\x80'`), is written as one byte, where bash writes its four bytes. Bytes read from a file or a pipe round-trip exactly.
- Error messages show the reserved character where bash 5.2 shows `$'\200'`; `printf %q`, `declare -p` and `set -x` are expected to do the same but are not yet checked.
- In a glob, a bad sequence split across two quoted parts gives two U+FFFD, where a path gives one.

## Benchmark

[Run 48409716759](https://github.com/UntaDotMy/lajush/actions/runs/48409716759) of [`bench.yml`](.github/workflows/bench.yml) on 2026-12-09.
- **Machine:** GitHub-hosted `windows-latest` runner (image windows-2025-vs2026 20261207.335), commit c81c724.
- **Contenders:**
  - lajush 0.0.1;
  - [fastsh](https://github.com/QwinkleTee/fastsh) v1.4.2, the release exe with its checksum checked;
  - PowerShell 7 (`pwsh`) and Windows PowerShell 5.1, each kept warm as one `-Command -` process.

| bash command | PowerShell command | lajush | fastsh | pwsh 7 | PowerShell 5.1 | verdict |
|---|---|---|---|---|---|---|
| `true` | `$null` | 0.172 (0.168–0.176) | 0.242 (0.208–0.245) | 0.674 (0.566–0.805) | 1.066 (0.953–1.210) | won |
| `head -5 f300.txt` | `Get-Content f300.txt -TotalCount 5` | 0.278 (0.227–0.299) | 0.614 (0.522–0.627) | 1.053 (0.893–1.283) | 1.708 (1.691–2.178) | won |
| `cat f300.txt` | `Get-Content f300.txt` | 0.252 (0.246–0.258) | 0.546 (0.541–0.550) | 12.629 (12.372–12.802) | 17.075 (16.631–18.215) | won |
| `tail -5 f300.txt` | `Get-Content f300.txt -Tail 5` | 0.246 (0.244–0.258) | 0.533 (0.529–0.548) | 0.916 (0.909–0.950) | 1.715 (1.711–1.903) | won |
| `tail -5 big.txt` | `Get-Content big.txt -Tail 5` | 0.249 (0.247–0.254) | 0.530 (0.528–0.542) | 0.912 (0.909–0.933) | 1.718 (1.709–1.750) | won |
| `cat f300.txt \| tail -5` | `Get-Content f300.txt \| Select-Object -Last 5` | 0.366 (0.363–0.386) | 0.693 (0.674–0.753) | 1.612 (1.604–1.667) | 2.978 (2.956–3.044) | won |
| `cat big.txt \| tail -5` | `Get-Content big.txt \| Select-Object -Last 5` | 0.854 (0.846–0.882) | 5.247 (5.226–5.356) | 470.880 (341.706–674.553) | 453.174 (448.402–462.865) | won |
| `tail -c 100 big.txt` | `Get-Content big.txt -Tail 9` | 0.240 (0.239–0.242) | 0.518 (0.515–0.535) | 1.081 (1.075–1.128) | 1.933 (1.927–1.986) | won |
| `tail -n 50000 big.txt \| grep -c 7` | `(Get-Content big.txt -Tail 50000 \| Select-String 7).Count` | 1.167 (1.163–1.187) | 2.553 (2.538–2.647) | 220.545 (210.529–225.063) | 328.048 (319.534–344.340) | won |
| `tail -n +100000 big.txt \| grep -c 7` | `(Get-Content big.txt \| Select-Object -Skip 99999 \| Select-String 7).Count` | 0.889 (0.884–0.908) | 6.467 (6.360–6.495) | 500.780 (324.991–682.915) | 468.657 (460.069–474.573) | won |
| `grep -n 'line 29' f300.txt` | `Select-String 'line 29' f300.txt` | 0.257 (0.254–0.338) | 2.615 (2.526–3.115) | 1.719 (1.708–1.955) | 4.983 (4.845–5.429) | won |
| `grep -c . big.txt` | `(Select-String . big.txt).Count` | 3.437 (3.429–3.456) | 6.976 (6.665–7.240) | 174.655 (154.057–191.767) | 108.673 (79.576–129.000) | won |
| `grep -n 'line 1049' big.txt \| tail -1` | `Select-String 'line 1049' big.txt \| Select-Object -Last 1` | 0.517 (0.504–0.566) | 2.836 (2.753–3.034) | 10.517 (10.224–10.608) | 14.327 (14.106–20.427) | won |
| `wc -l big.txt` | `(Get-Content big.txt).Count` | 0.325 (0.324–0.333) | 0.665 (0.663–0.680) | 694.297 (650.601–729.024) | 615.891 (574.385–687.124) | won |
| `wc big.txt` | `Get-Content big.txt \| Measure-Object -Line -Word -Character` | 0.406 (0.405–0.414) | 1.436 (1.416–1.447) | 629.849 (447.269–804.509) | 473.865 (470.125–481.410) | won |
| `sed -n 5p f300.txt` | `(Get-Content f300.txt)[4]` | 0.249 (0.248–0.250) | 0.554 (0.549–0.570) | 1.250 (1.235–1.258) | 2.327 (2.262–2.357) | won |
| `ls` | `Get-ChildItem -Name` | 0.239 (0.237–0.284) | 0.321 (0.321–0.334) | 1.080 (1.064–1.134) | 1.525 (1.512–1.534) | won |
| `sort f300.txt \| head -3` | `Get-Content f300.txt \| Sort-Object \| Select-Object -First 3` | 0.393 (0.389–0.402) | 0.746 (0.742–0.756) | 1.893 (1.874–1.971) | 3.423 (3.403–3.480) | won |
| `cut -c1-6 f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Substring(0, 6)` | 0.360 (0.354–0.371) | 0.735 (0.728–0.777) | 0.761 (0.759–0.771) | 1.522 (1.515–1.590) | won |
| `cut -d' ' -f2 big.txt \| tail -1` | `Get-Content big.txt \| ForEach-Object { $_.Split(' ')[1] } \| Select-Object -Last 1` | 3.170 (3.153–3.175) | 25.100 (24.089–25.765) | 1773.983 (1485.585–2038.680) | 871.891 (857.606–897.995) | won |
| `uniq f300.txt \| wc -l` | `(Get-Content f300.txt \| Get-Unique).Count` | 0.360 (0.352–0.373) | 0.755 (0.731–0.812) | 1.627 (1.613–1.667) | 2.954 (2.939–3.028) | won |
| `uniq big.txt \| tail -1` | `Get-Content big.txt \| Get-Unique \| Select-Object -Last 1` | 2.740 (2.712–2.781) | 25.651 (25.472–26.323) | 1644.730 (1534.455–1872.299) | 678.003 (674.060–690.081) | won |
| `tr a-z A-Z < f300.txt \| head -1` | `(Get-Content f300.txt -TotalCount 1).ToUpper()` | 0.336 (0.332–0.342) | 0.663 (0.660–0.687) | 0.747 (0.742–0.756) | 1.498 (1.490–1.519) | won |

**How to read the table**
- **Times** are ms per call: lajush and fastsh over MCP, PowerShell over stdin with an end marker after each command. Each is the median of 7 rounds, with the fastest and slowest round in brackets. Each round's value is its median call.
- **Verdict:**
  - **won:** lajush's slowest round beats every other contender's fastest;
  - **lost:** lajush's fastest round is slower than some contender's slowest;
  - **undecided:** anything else.
- **Input files:** `f300.txt` holds 300 lines; `big.txt` holds 105,000 lines.
- **Shared runners vary.** Read the numbers as a comparison within this one run.

**No row is lost in this run.** `ls` and `sed`, which lost while they started a new process per call (11.2 ms and 21.2 ms in [run 48368331412](https://github.com/UntaDotMy/lajush/actions/runs/48368331412)), are now built in. `true` measures the cost of a call itself: 0.172 ms here against fastsh v1.4.2's 0.242 ms, since lajush serves MCP on its own threads.

## License

MIT
