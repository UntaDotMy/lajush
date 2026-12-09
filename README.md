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
| `cat`, `cut`, `head`, `tail`, `grep`, `tr`, `uniq`, `wc` | Built in, no new process per command. `tail` is compared against GNU coreutils 9.12 and `grep` against GNU grep 3.11; every CI run replays answers recorded from GNU coreutils 9.12 for `wc`, `uniq`, `cut` and `tr`; `cat` and `head` are not yet compared against coreutils 9.12. Known gaps: `grep` has no `-r`, context lines or binary-file handling yet; `tail` has no follow mode (`-f`); `head` does not yet quote file names in headers as coreutils 9.12 does; `tail` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; `wc` prints a file name holding a line feed as is (GNU quotes it) and prints nothing for `--debug`; `uniq` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; `cut` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; its error messages show U+FFFD for a byte that is not UTF-8 (not compared with GNU); with the delimiter equal to the line end, `cut` stops reading once nothing more is selected, where GNU reads to the end; `cut --help` and `--version` are not compared against GNU; `tr` quotes with `'` where GNU uses curly quotes in UTF-8 locales and exits 13 instead of 141 when its reader closes; `tr --help` and `--version` are not compared against GNU. |
| Other coreutils (`ls`, `sort`, …) | A bundled uutils copy started as a new process, so slow (see below). Being replaced one by one. |
| `find`, `timeout` | Not yet: they fail with an error that says so. |
| `sed`, `awk` | Not built in yet: today they run whatever is on `PATH`. |

### Bytes that are not UTF-8

lajush runs on [a fork of brush](https://github.com/UntaDotMy/brush/tree/lajush) that keeps such bytes as bytes inside the shell, as bash does: in `$'\x80'`, `echo -e`, `printf` (also `-v`), `${x@E}`, command substitution, here strings, `read` and `mapfile`. Inside the shell each such byte is held as a reserved character, U+10FE80 to U+10FEFF, and turns back into the byte where `echo`, `printf`, here documents and here strings write it. Where text has to stay text, the bytes become U+FFFD, as before: a program's arguments and environment, file paths and globs, and lajush's own built-in commands except `cut` and `tr`, whose `-d` and `-O` (`cut`) and sets (`tr`) take the bytes as given. Known gaps:

- A reserved character that comes from a script's text, an inherited environment value or a file name, or that escapes spell out (`printf '\xf4\x8f\xba\x80'`), is written as one byte, where bash writes its four bytes. Bytes read from a file or a pipe round-trip exactly.
- Error messages show the reserved character where bash 5.2 shows `$'\200'`; `printf %q`, `declare -p` and `set -x` are expected to do the same but are not yet checked.
- In a glob, a bad sequence split across two quoted parts gives two U+FFFD, where a path gives one.

## Benchmark

[Run 48338276155](https://github.com/UntaDotMy/lajush/actions/runs/48338276155) of [`bench.yml`](.github/workflows/bench.yml) on 2026-12-09.
- **Machine:** GitHub-hosted `windows-latest` runner (image windows-2025-vs2026 20261129.326.1), commit dffb0b0.
- **Contenders:**
  - lajush 0.0.1;
  - [fastsh](https://github.com/QwinkleTee/fastsh) v1.4.0, the release exe with its checksum checked;
  - PowerShell 7 (`pwsh`) and Windows PowerShell 5.1, each kept warm as one `-Command -` process.

| bash command | PowerShell command | lajush | fastsh | pwsh 7 | PowerShell 5.1 | verdict |
|---|---|---|---|---|---|---|
| `true` | `$null` | 0.418 (0.413–0.432) | 0.810 (0.801–0.856) | 0.969 (0.751–1.126) | 1.415 (1.394–1.514) | won |
| `head -5 f300.txt` | `Get-Content f300.txt -TotalCount 5` | 0.526 (0.517–0.581) | 0.983 (0.931–1.097) | 1.896 (1.575–2.189) | 2.999 (2.583–3.237) | won |
| `cat f300.txt` | `Get-Content f300.txt` | 0.517 (0.504–0.667) | 0.836 (0.812–0.959) | 21.765 (21.601–29.872) | 32.346 (31.681–40.562) | won |
| `tail -5 f300.txt` | `Get-Content f300.txt -Tail 5` | 0.498 (0.495–0.515) | 0.816 (0.796–0.823) | 1.319 (1.299–1.416) | 2.620 (2.597–2.701) | won |
| `tail -5 big.txt` | `Get-Content big.txt -Tail 5` | 0.491 (0.488–0.499) | 0.809 (0.798–0.849) | 1.302 (1.291–1.341) | 2.613 (2.546–2.640) | won |
| `cat f300.txt \| tail -5` | `Get-Content f300.txt \| Select-Object -Last 5` | 0.687 (0.665–0.716) | 0.945 (0.924–0.963) | 2.087 (2.069–2.222) | 4.370 (4.305–4.670) | won |
| `cat big.txt \| tail -5` | `Get-Content big.txt \| Select-Object -Last 5` | 1.309 (1.254–1.408) | 6.769 (6.624–11.234) | 544.523 (411.704–728.679) | 628.720 (617.841–642.733) | won |
| `tail -c 100 big.txt` | `Get-Content big.txt -Tail 9` | 0.500 (0.478–0.549) | 0.875 (0.804–0.925) | 1.815 (1.567–2.248) | 3.322 (3.023–3.500) | won |
| `tail -n 50000 big.txt \| grep -c 7` | `(Get-Content big.txt -Tail 50000 \| Select-String 7).Count` | 1.914 (1.821–1.995) | 3.700 (3.599–4.036) | 304.447 (255.477–317.364) | 502.856 (478.928–540.540) | won |
| `tail -n +100000 big.txt \| grep -c 7` | `(Get-Content big.txt \| Select-Object -Skip 99999 \| Select-String 7).Count` | 1.422 (1.354–1.491) | 10.063 (7.454–10.946) | 605.524 (462.516–777.488) | 666.235 (651.451–735.743) | won |
| `grep -n 'line 29' f300.txt` | `Select-String 'line 29' f300.txt` | 0.595 (0.502–0.603) | 3.076 (2.973–3.422) | 2.582 (2.501–2.877) | 7.015 (6.890–8.005) | won |
| `grep -c . big.txt` | `(Select-String . big.txt).Count` | 5.147 (5.063–5.311) | 9.393 (8.884–9.805) | 210.833 (194.384–240.682) | 150.674 (122.465–188.840) | won |
| `grep -n 'line 1049' big.txt \| tail -1` | `Select-String 'line 1049' big.txt \| Select-Object -Last 1` | 0.874 (0.868–0.900) | 3.317 (3.212–3.453) | 11.553 (11.328–11.607) | 20.639 (20.505–25.837) | won |
| `wc -l big.txt` | `(Get-Content big.txt).Count` | 0.606 (0.603–0.635) | 1.039 (1.016–1.069) | 897.714 (851.624–969.736) | 806.831 (775.137–923.990) | won |
| `wc big.txt` | `Get-Content big.txt \| Measure-Object -Line -Word -Character` | 0.694 (0.691–0.707) | 1.917 (1.871–1.960) | 756.070 (566.959–983.055) | 664.850 (649.632–668.169) | won |
| `sed -n 5p f300.txt` | `(Get-Content f300.txt)[4]` | 24.140 (23.705–24.983) | 0.996 (0.968–1.098) | 1.650 (1.609–1.762) | 3.599 (3.393–3.831) | lost |
| `ls` | `Get-ChildItem -Name` | 12.833 (11.901–13.671) | 0.877 (0.864–0.881) | 1.671 (1.640–1.724) | 2.285 (2.254–2.600) | lost |
| `sort f300.txt \| head -3` | `Get-Content f300.txt \| Sort-Object \| Select-Object -First 3` | 14.289 (13.717–14.836) | 1.151 (1.139–1.184) | 2.520 (2.462–2.725) | 5.056 (4.929–5.189) | lost |
| `cut -c1-6 f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Substring(0, 6)` | 0.676 (0.667–0.762) | 1.149 (1.133–1.185) | 1.064 (1.045–1.117) | 2.367 (2.280–2.499) | won |
| `cut -d' ' -f2 big.txt \| tail -1` | `Get-Content big.txt \| ForEach-Object { $_.Split(' ')[1] } \| Select-Object -Last 1` | 4.766 (4.656–4.835) | 31.946 (31.201–32.882) | 1901.663 (1659.885–2111.803) | 1252.131 (1244.857–1264.518) | won |
| `uniq f300.txt \| wc -l` | `(Get-Content f300.txt \| Get-Unique).Count` | 0.661 (0.658–0.687) | 1.141 (1.103–1.176) | 2.022 (1.986–2.316) | 4.274 (4.165–4.377) | won |
| `uniq big.txt \| tail -1` | `Get-Content big.txt \| Get-Unique \| Select-Object -Last 1` | 3.731 (3.683–3.788) | 32.859 (31.405–33.638) | 1649.008 (1548.618–2028.108) | 957.726 (938.278–980.910) | won |
| `tr a-z A-Z < f300.txt \| head -1` | `(Get-Content f300.txt -TotalCount 1).ToUpper()` | 12.690 (12.081–13.511) | 0.976 (0.932–1.015) | 1.024 (1.014–1.108) | 2.241 (2.201–2.326) | lost |

**How to read the table**
- **Times** are ms per call: lajush and fastsh over MCP, PowerShell over stdin with an end marker after each command. Each is the median of 7 rounds, with the fastest and slowest round in brackets. Each round's value is its median call.
- **Verdict:**
  - **won:** lajush's slowest round beats every other contender's fastest;
  - **lost:** lajush's fastest round is slower than some contender's slowest;
  - **undecided:** anything else.
- **Input files:** `f300.txt` holds 300 lines; `big.txt` holds 105,000 lines.
- **Shared runners vary.** Read the numbers as a comparison within this one run.

**Why the lost rows lose:** each of them still starts a new process for every call, which costs 12.7–14.3 ms in this run (24.1 ms for `sed`, which runs from `PATH`). Each of these commands is lined up to become an in-process built-in.

## License

MIT
