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
| `cat`, `cut`, `head`, `tail`, `grep`, `uniq`, `wc` | Built in, no new process per command. `tail` is compared against GNU coreutils 9.12 and `grep` against GNU grep 3.11; every CI run replays answers recorded from GNU coreutils 9.12 for `wc`, `uniq` and `cut`; `cat` and `head` are not yet compared against coreutils 9.12. Known gaps: `grep` has no `-r`, context lines or binary-file handling yet; `tail` has no follow mode (`-f`); `head` does not yet quote file names in headers as coreutils 9.12 does; `tail` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; `wc` prints a file name holding a line feed as is (GNU quotes it) and prints nothing for `--debug`; `uniq` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; `cut` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; its error messages show U+FFFD where GNU shows the raw byte (read from the code, not tested); with the delimiter equal to the line end, `cut` stops reading once nothing more is selected, where GNU reads to the end; `cut --help` and `--version` are not compared against GNU. |
| Other coreutils (`ls`, `sort`, `tr`, …) | A bundled uutils copy started as a new process, so slow (see below). Being replaced one by one. |
| `find`, `timeout` | Not yet: they fail with an error that says so. |
| `sed`, `awk` | Not built in yet: today they run whatever is on `PATH`. |

### Bytes that are not UTF-8

lajush runs on [a fork of brush](https://github.com/UntaDotMy/brush/tree/lajush) that keeps such bytes as bytes inside the shell, as bash does: in `$'\x80'`, `echo -e`, `printf` (also `-v`), `${x@E}`, command substitution, here strings, `read` and `mapfile`. Inside the shell each such byte is held as a reserved character, U+10FE80 to U+10FEFF, and turns back into the byte where `echo`, `printf`, here documents and here strings write it. Where text has to stay text, the bytes become U+FFFD, as before: a program's arguments and environment, file paths and globs, and lajush's own built-in commands except `cut`, whose `-d` and `-O` take the bytes as given. Known gaps:

- A reserved character that comes from a script's text, an inherited environment value or a file name, or that escapes spell out (`printf '\xf4\x8f\xba\x80'`), is written as one byte, where bash writes its four bytes. Bytes read from a file or a pipe round-trip exactly.
- Error messages show the reserved character where bash 5.2 shows `$'\200'`; `printf %q`, `declare -p` and `set -x` are expected to do the same but are not yet checked.
- In a glob, a bad sequence split across two quoted parts gives two U+FFFD, where a path gives one.

## Benchmark

[Run 48331487451](https://github.com/UntaDotMy/lajush/actions/runs/48331487451) of [`bench.yml`](.github/workflows/bench.yml) on 2026-12-09.
- **Machine:** GitHub-hosted `windows-latest` runner (image windows-2025-vs2026 20261129.326.1), commit 305997d.
- **Contenders:**
  - lajush 0.0.1;
  - [fastsh](https://github.com/QwinkleTee/fastsh) v1.4.0, the release exe with its checksum checked;
  - PowerShell 7 (`pwsh`) and Windows PowerShell 5.1, each kept warm as one `-Command -` process.

| bash command | PowerShell command | lajush | fastsh | pwsh 7 | PowerShell 5.1 | verdict |
|---|---|---|---|---|---|---|
| `true` | `$null` | 0.361 (0.338–0.370) | 0.801 (0.718–0.819) | 0.912 (0.765–1.048) | 1.441 (1.247–1.445) | won |
| `head -5 f300.txt` | `Get-Content f300.txt -TotalCount 5` | 0.476 (0.411–0.535) | 0.894 (0.884–0.939) | 1.576 (1.501–1.622) | 2.507 (2.376–2.750) | won |
| `cat f300.txt` | `Get-Content f300.txt` | 0.440 (0.436–0.515) | 0.813 (0.805–0.959) | 20.331 (19.898–21.788) | 27.543 (26.417–29.600) | won |
| `tail -5 f300.txt` | `Get-Content f300.txt -Tail 5` | 0.443 (0.425–0.449) | 0.799 (0.788–0.815) | 1.238 (1.207–1.294) | 2.397 (2.372–2.774) | won |
| `tail -5 big.txt` | `Get-Content big.txt -Tail 5` | 0.428 (0.412–0.433) | 0.802 (0.784–0.829) | 1.211 (1.196–1.308) | 2.406 (2.377–2.504) | won |
| `cat f300.txt \| tail -5` | `Get-Content f300.txt \| Select-Object -Last 5` | 0.625 (0.611–0.631) | 0.959 (0.944–1.006) | 1.949 (1.929–1.964) | 3.947 (3.939–3.968) | won |
| `cat big.txt \| tail -5` | `Get-Content big.txt \| Select-Object -Last 5` | 1.270 (1.257–1.383) | 6.246 (6.150–6.348) | 302.708 (274.145–356.227) | 538.280 (529.024–550.605) | won |
| `tail -c 100 big.txt` | `Get-Content big.txt -Tail 9` | 0.416 (0.412–0.421) | 0.780 (0.774–0.849) | 1.516 (1.481–1.543) | 2.730 (2.716–2.804) | won |
| `tail -n 50000 big.txt \| grep -c 7` | `(Get-Content big.txt -Tail 50000 \| Select-String 7).Count` | 1.667 (1.641–1.713) | 3.536 (3.386–4.184) | 257.798 (242.615–349.765) | 418.311 (403.078–440.304) | won |
| `tail -n +100000 big.txt \| grep -c 7` | `(Get-Content big.txt \| Select-Object -Skip 99999 \| Select-String 7).Count` | 1.384 (1.365–1.478) | 10.123 (9.969–10.546) | 323.403 (297.871–377.406) | 567.277 (542.194–571.445) | won |
| `grep -n 'line 29' f300.txt` | `Select-String 'line 29' f300.txt` | 0.523 (0.455–0.554) | 3.140 (3.040–3.425) | 2.312 (2.292–2.560) | 6.385 (6.253–6.972) | won |
| `grep -c . big.txt` | `(Select-String . big.txt).Count` | 3.897 (3.767–4.050) | 8.217 (7.675–9.504) | 198.609 (148.176–220.215) | 188.237 (111.941–248.069) | won |
| `grep -n 'line 1049' big.txt \| tail -1` | `Select-String 'line 1049' big.txt \| Select-Object -Last 1` | 0.894 (0.853–0.909) | 3.409 (3.273–3.455) | 11.067 (9.743–11.978) | 21.266 (17.804–21.982) | won |
| `wc -l big.txt` | `(Get-Content big.txt).Count` | 0.574 (0.552–0.584) | 1.027 (0.994–1.114) | 772.569 (683.289–907.780) | 735.795 (657.104–1054.018) | won |
| `wc big.txt` | `Get-Content big.txt \| Measure-Object -Line -Word -Character` | 0.671 (0.657–0.679) | 2.210 (2.185–2.240) | 322.815 (276.770–380.509) | 550.495 (527.070–553.378) | won |
| `sed -n 5p f300.txt` | `(Get-Content f300.txt)[4]` | 21.841 (21.195–31.540) | 0.934 (0.901–1.102) | 1.667 (1.617–1.943) | 3.076 (2.989–3.235) | lost |
| `ls` | `Get-ChildItem -Name` | 12.114 (11.879–13.924) | 0.851 (0.830–0.861) | 1.380 (1.354–1.447) | 2.110 (2.075–2.158) | lost |
| `sort f300.txt \| head -3` | `Get-Content f300.txt \| Sort-Object \| Select-Object -First 3` | 12.974 (12.709–13.554) | 1.100 (1.089–1.117) | 2.330 (2.308–2.421) | 4.457 (4.396–4.984) | lost |
| `cut -c1-6 f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Substring(0, 6)` | 0.603 (0.591–0.619) | 1.059 (1.048–1.069) | 0.997 (0.991–1.038) | 2.099 (2.088–2.146) | won |
| `uniq f300.txt \| wc -l` | `(Get-Content f300.txt \| Get-Unique).Count` | 0.588 (0.581–0.597) | 1.087 (1.050–1.091) | 1.917 (1.903–1.934) | 3.762 (3.727–3.846) | won |
| `uniq big.txt \| tail -1` | `Get-Content big.txt \| Get-Unique \| Select-Object -Last 1` | 3.331 (3.277–3.367) | 33.404 (32.380–34.024) | 617.708 (556.940–661.290) | 772.656 (764.211–794.559) | won |
| `tr a-z A-Z < f300.txt \| head -1` | `(Get-Content f300.txt -TotalCount 1).ToUpper()` | 11.787 (11.406–12.438) | 0.946 (0.942–0.974) | 0.993 (0.974–1.023) | 2.085 (2.061–2.115) | lost |

**How to read the table**
- **Times** are ms per call: lajush and fastsh over MCP, PowerShell over stdin with an end marker after each command. Each is the median of 7 rounds, with the fastest and slowest round in brackets. Each round's value is its median call.
- **Verdict:**
  - **won:** lajush's slowest round beats every other contender's fastest;
  - **lost:** lajush's fastest round is slower than some contender's slowest;
  - **undecided:** anything else.
- **Input files:** `f300.txt` holds 300 lines; `big.txt` holds 105,000 lines.
- **Shared runners vary.** Read the numbers as a comparison within this one run.

**Why the lost rows lose:** each of them still starts a new process for every call, which costs about 12–13 ms in this run (about 22 ms for `sed`, which runs from `PATH`). Each of these commands is lined up to become an in-process built-in.

## License

MIT
