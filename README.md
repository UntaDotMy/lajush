# lajush

> **Work in progress (v0.0.1).** There are no releases yet. Interfaces, output and numbers below may change.

A fast, native Windows command runner for AI agents. One Rust executable runs bash command lines in a bash-compatible shell kept warm in a worker process, with built-ins that start no new process per command, and serves them over MCP as a single tool, `run`.

## Use

```
lajush run <command>   run one bash command line and exit with its status
lajush mcp             serve MCP on stdin/stdout (one tool: run)
lajush --version
```

An MCP client starts it as `lajush.exe mcp`. The `run` tool takes `command`, and optionally `cwd` and `timeout_ms`. It replies with stdout, then stderr after a `[stderr]` line, then a status line such as `[exit 0 · 12 ms]`. Each call gets a fresh shell.

Build from source with `cargo build --release` (Rust 1.99.0).

## Status

| Commands | How they run today |
|---|---|
| `cat`, `cut`, `head`, `tail`, `grep`, `uniq`, `wc` | Built in, no new process per command. `tail` is compared against GNU coreutils 9.12 and `grep` against GNU grep 3.11; every CI run replays answers recorded from GNU coreutils 9.12 for `wc`, `uniq` and `cut`; `cat` and `head` are not yet compared against coreutils 9.12. Known gaps: `grep` has no `-r`, context lines or binary-file handling yet; `tail` has no follow mode (`-f`); `head` does not yet quote file names in headers as coreutils 9.12 does; `tail` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; `wc` prints a file name holding a line feed as is (GNU quotes it) and prints nothing for `--debug`; `uniq` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; `cut` quotes with `'` where GNU uses curly quotes in UTF-8 locales, exits 13 instead of 141 when its reader closes, and shows U+FFFD in its error messages where GNU shows the raw byte. |
| Other coreutils (`ls`, `sort`, `tr`, …) | A bundled uutils copy started as a new process, so slow (see below). Being replaced one by one. |
| `find`, `timeout` | Not yet: they fail with an error that says so. |
| `sed`, `awk` | Not built in yet: today they run whatever is on `PATH`. |

### Bytes that are not UTF-8

lajush runs on [a fork of brush](https://github.com/UntaDotMy/brush/tree/lajush) that keeps such bytes as bytes inside the shell, as bash does: in `$'\x80'`, `echo -e`, `printf` (also `-v`), `${x@E}`, command substitution, here strings, `read` and `mapfile`. Inside the shell each such byte is held as a reserved character, U+10FE80 to U+10FEFF, and turns back into the byte where `echo`, `printf`, here documents and here strings write it. Where text has to stay text, the bytes become U+FFFD, as before: a program's arguments and environment, file paths and globs, and lajush's own built-in commands except `cut`, whose `-d` and `-O` take the bytes as given. Known gaps:

- A reserved character that comes from a script's text, an inherited environment value or a file name, or that escapes spell out (`printf '\xf4\x8f\xba\x80'`), is written as one byte, where bash writes its four bytes. Bytes read from a file or a pipe round-trip exactly.
- Error messages show the reserved character where bash 5.2 shows `$'\200'`; `printf %q`, `declare -p` and `set -x` are expected to do the same but are not yet checked.
- In a glob, a bad sequence split across two quoted parts gives two U+FFFD, where a path gives one.

## Benchmark

[Run 48292048132](https://github.com/UntaDotMy/lajush/actions/runs/48292048132) of [`bench.yml`](.github/workflows/bench.yml) on 2026-12-09.
- **Machine:** GitHub-hosted `windows-latest` runner (image windows-2025-vs2026 20261129.326.1), commit 8527c7e.
- **Contenders:**
  - lajush 0.0.1;
  - [fastsh](https://github.com/QwinkleTee/fastsh) v1.4.0, the release exe with its checksum checked;
  - PowerShell 7 (`pwsh`) and Windows PowerShell 5.1, each kept warm as one `-Command -` process.

| bash command | PowerShell command | lajush | fastsh | pwsh 7 | PowerShell 5.1 | verdict |
|---|---|---|---|---|---|---|
| `true` | `$null` | 0.380 (0.331–0.392) | 0.817 (0.746–0.842) | 0.927 (0.692–1.239) | 1.459 (1.353–1.589) | won |
| `head -5 f300.txt` | `Get-Content f300.txt -TotalCount 5` | 0.545 (0.509–0.617) | 1.062 (0.962–1.504) | 1.734 (1.640–2.029) | 3.150 (2.748–3.497) | won |
| `cat f300.txt` | `Get-Content f300.txt` | 0.483 (0.470–0.571) | 0.911 (0.847–1.037) | 24.422 (22.088–29.980) | 31.530 (29.741–32.870) | won |
| `tail -5 f300.txt` | `Get-Content f300.txt -Tail 5` | 0.476 (0.467–0.491) | 0.863 (0.816–0.910) | 1.385 (1.303–1.463) | 2.748 (2.595–3.205) | won |
| `tail -5 big.txt` | `Get-Content big.txt -Tail 5` | 0.481 (0.458–0.511) | 0.884 (0.850–0.933) | 1.371 (1.290–1.712) | 2.884 (2.644–2.921) | won |
| `cat f300.txt \| tail -5` | `Get-Content f300.txt \| Select-Object -Last 5` | 0.704 (0.636–0.710) | 1.073 (1.010–1.140) | 2.478 (2.162–2.539) | 5.119 (5.018–5.689) | won |
| `cat big.txt \| tail -5` | `Get-Content big.txt \| Select-Object -Last 5` | 1.440 (1.412–1.597) | 7.497 (7.283–13.315) | 502.284 (393.669–640.343) | 654.039 (630.252–691.470) | won |
| `tail -c 100 big.txt` | `Get-Content big.txt -Tail 9` | 0.446 (0.435–0.454) | 0.854 (0.816–0.913) | 1.704 (1.669–1.804) | 3.189 (3.072–3.686) | won |
| `tail -n 50000 big.txt \| grep -c 7` | `(Get-Content big.txt -Tail 50000 \| Select-String 7).Count` | 1.902 (1.799–2.089) | 4.176 (3.957–4.286) | 313.556 (289.286–340.851) | 504.736 (484.813–549.341) | won |
| `tail -n +100000 big.txt \| grep -c 7` | `(Get-Content big.txt \| Select-Object -Skip 99999 \| Select-String 7).Count` | 1.475 (1.417–1.577) | 10.246 (9.709–10.928) | 498.681 (430.098–625.650) | 676.079 (653.785–758.329) | won |
| `grep -n 'line 29' f300.txt` | `Select-String 'line 29' f300.txt` | 0.488 (0.455–0.552) | 3.526 (3.216–4.478) | 2.775 (2.408–3.189) | 7.413 (7.064–9.337) | won |
| `grep -c . big.txt` | `(Select-String . big.txt).Count` | 4.453 (4.176–4.545) | 8.327 (8.205–9.128) | 243.520 (174.520–271.700) | 138.681 (121.311–146.940) | won |
| `grep -n 'line 1049' big.txt \| tail -1` | `Select-String 'line 1049' big.txt \| Select-Object -Last 1` | 0.827 (0.812–0.857) | 3.805 (3.364–5.218) | 11.675 (11.463–11.948) | 20.309 (19.748–22.052) | won |
| `wc -l big.txt` | `(Get-Content big.txt).Count` | 0.579 (0.564–0.589) | 1.088 (1.002–1.197) | 889.728 (855.073–925.970) | 960.260 (915.878–970.388) | won |
| `wc big.txt` | `Get-Content big.txt \| Measure-Object -Line -Word -Character` | 0.684 (0.683–0.706) | 2.153 (2.107–2.305) | 571.181 (476.276–630.054) | 658.593 (634.333–670.583) | won |
| `sed -n 5p f300.txt` | `(Get-Content f300.txt)[4]` | 24.422 (23.584–28.320) | 1.014 (0.950–1.058) | 1.755 (1.666–1.944) | 3.591 (3.347–3.832) | lost |
| `ls` | `Get-ChildItem -Name` | 14.367 (13.407–15.865) | 0.910 (0.850–0.989) | 1.564 (1.487–1.776) | 2.142 (2.096–2.460) | lost |
| `sort f300.txt \| head -3` | `Get-Content f300.txt \| Sort-Object \| Select-Object -First 3` | 14.831 (14.429–17.442) | 1.157 (1.129–1.229) | 2.598 (2.449–2.720) | 5.390 (5.046–5.779) | lost |
| `cut -c1-6 f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Substring(0, 6)` | 13.620 (13.318–14.059) | 1.155 (1.103–1.229) | 1.070 (1.004–1.169) | 2.219 (2.190–2.319) | lost |
| `uniq f300.txt \| wc -l` | `(Get-Content f300.txt \| Get-Unique).Count` | 0.614 (0.598–0.649) | 1.152 (1.097–1.234) | 2.082 (2.022–2.224) | 4.370 (4.228–4.654) | won |
| `uniq big.txt \| tail -1` | `Get-Content big.txt \| Get-Unique \| Select-Object -Last 1` | 3.527 (3.388–4.292) | 37.696 (35.492–39.538) | 1108.722 (952.663–1269.541) | 947.179 (919.996–954.989) | won |
| `tr a-z A-Z < f300.txt \| head -1` | `(Get-Content f300.txt -TotalCount 1).ToUpper()` | 14.492 (13.795–15.579) | 1.050 (0.989–1.398) | 1.086 (1.024–1.260) | 2.463 (2.392–2.860) | lost |

**How to read the table**
- **Times** are ms per call: lajush and fastsh over MCP, PowerShell over stdin with an end marker after each command. Each is the median of 7 rounds, with the fastest and slowest round in brackets. Each round's value is its median call.
- **Verdict:**
  - **won:** lajush's slowest round beats every other contender's fastest;
  - **lost:** lajush's fastest round is slower than some contender's slowest;
  - **undecided:** anything else.
- **Input files:** `f300.txt` holds 300 lines; `big.txt` holds 105,000 lines.
- **Shared runners vary.** Read the numbers as a comparison within this one run.

**Why the lost rows lose:** each of them still starts a new process for every call, which costs 13–15 ms in this run (about 24 ms for `sed`, which runs from `PATH`). Each of these commands is lined up to become an in-process built-in.

## License

MIT
