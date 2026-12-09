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
| `cat`, `cut`, `head`, `tail`, `grep`, `sort`, `tr`, `uniq`, `wc` | Built in, no new process per command. `tail` is compared against GNU coreutils 9.12 and `grep` against GNU grep 3.11; every CI run replays answers recorded from GNU coreutils 9.12 for `wc`, `uniq`, `cut`, `tr` and `sort`; `cat` and `head` are not yet compared against coreutils 9.12. Known gaps: `grep` has no `-r`, context lines or binary-file handling yet; `tail` has no follow mode (`-f`); `head` does not yet quote file names in headers as coreutils 9.12 does; `tail` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; `wc` prints a file name holding a line feed as is (GNU quotes it) and prints nothing for `--debug`; `uniq` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; `cut` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; its error messages show U+FFFD for a byte that is not UTF-8 (not compared with GNU); with the delimiter equal to the line end, `cut` stops reading once nothing more is selected, where GNU reads to the end; `cut --help` and `--version` are not compared against GNU; `tr` quotes with `'` where GNU uses curly quotes in UTF-8 locales and exits 13 instead of 141 when its reader closes; `tr --help` and `--version` are not compared against GNU; `sort` quotes with `'` where GNU uses curly quotes in UTF-8 locales and exits 13 instead of 141 when its reader closes; it orders text as GNU does in the `C.UTF-8` locale (byte order, ASCII-only classes), and its `--debug` names that locale; it holds all input in memory and uses no temporary files, so `-S`, `-T`, `--parallel`, `--batch-size` and `--compress-program` are checked and then change nothing (`--batch-size` has no open-file limit); `-g` reads numbers as `f64` where GNU uses `long double`, so numbers past about 1e308 or differing only after 17 significant digits can order differently; `-R` keeps equal keys together but its order, even with `--random-source`, is not GNU's; `POSIXLY_CORRECT` and `_POSIX2_VERSION` are not read; `sort --help` and `--version` are not compared against GNU. |
| Other coreutils (`ls`, `seq`, …) | A bundled uutils copy started as a new process, so slow (see below). Being replaced one by one. |
| `find`, `timeout` | Not yet: they fail with an error that says so. |
| `sed`, `awk` | Not built in yet: today they run whatever is on `PATH`. |

### Bytes that are not UTF-8

lajush runs on [a fork of brush](https://github.com/UntaDotMy/brush/tree/lajush) that keeps such bytes as bytes inside the shell, as bash does: in `$'\x80'`, `echo -e`, `printf` (also `-v`), `${x@E}`, command substitution, here strings, `read` and `mapfile`. Inside the shell each such byte is held as a reserved character, U+10FE80 to U+10FEFF, and turns back into the byte where `echo`, `printf`, here documents and here strings write it. Where text has to stay text, the bytes become U+FFFD, as before: a program's arguments and environment, file paths and globs, and lajush's own built-in commands except `cut`, `sort` and `tr`, whose `-d` and `-O` (`cut`), `-t` and keys (`sort`) and sets (`tr`) take the bytes as given. Known gaps:

- A reserved character that comes from a script's text, an inherited environment value or a file name, or that escapes spell out (`printf '\xf4\x8f\xba\x80'`), is written as one byte, where bash writes its four bytes. Bytes read from a file or a pipe round-trip exactly.
- Error messages show the reserved character where bash 5.2 shows `$'\200'`; `printf %q`, `declare -p` and `set -x` are expected to do the same but are not yet checked.
- In a glob, a bad sequence split across two quoted parts gives two U+FFFD, where a path gives one.

## Benchmark

[Run 48349469703](https://github.com/UntaDotMy/lajush/actions/runs/48349469703) of [`bench.yml`](.github/workflows/bench.yml) on 2026-12-09.
- **Machine:** GitHub-hosted `windows-latest` runner (image windows-2025-vs2026 20261129.326.1), commit 26df4c1.
- **Contenders:**
  - lajush 0.0.1;
  - [fastsh](https://github.com/QwinkleTee/fastsh) v1.4.0, the release exe with its checksum checked;
  - PowerShell 7 (`pwsh`) and Windows PowerShell 5.1, each kept warm as one `-Command -` process.

| bash command | PowerShell command | lajush | fastsh | pwsh 7 | PowerShell 5.1 | verdict |
|---|---|---|---|---|---|---|
| `true` | `$null` | 0.276 (0.235–0.282) | 0.596 (0.583–0.622) | 0.659 (0.568–0.812) | 1.110 (0.981–1.217) | won |
| `head -5 f300.txt` | `Get-Content f300.txt -TotalCount 5` | 0.376 (0.320–0.381) | 0.703 (0.598–0.736) | 1.093 (0.919–1.328) | 1.806 (1.747–2.250) | won |
| `cat f300.txt` | `Get-Content f300.txt` | 0.346 (0.334–0.367) | 0.596 (0.582–0.628) | 13.118 (13.005–17.422) | 17.843 (17.391–19.057) | won |
| `tail -5 f300.txt` | `Get-Content f300.txt -Tail 5` | 0.339 (0.336–0.345) | 0.582 (0.579–0.603) | 0.941 (0.924–1.024) | 1.757 (1.729–1.788) | won |
| `tail -5 big.txt` | `Get-Content big.txt -Tail 5` | 0.345 (0.344–0.356) | 0.588 (0.581–0.607) | 0.939 (0.931–0.962) | 1.784 (1.756–1.901) | won |
| `cat f300.txt \| tail -5` | `Get-Content f300.txt \| Select-Object -Last 5` | 0.472 (0.461–0.482) | 0.694 (0.685–0.730) | 1.681 (1.655–1.718) | 3.160 (3.121–3.337) | won |
| `cat big.txt \| tail -5` | `Get-Content big.txt \| Select-Object -Last 5` | 1.011 (0.988–1.087) | 5.481 (5.324–5.576) | 557.877 (382.985–757.804) | 474.191 (465.424–478.844) | won |
| `tail -c 100 big.txt` | `Get-Content big.txt -Tail 9` | 0.328 (0.324–0.336) | 0.581 (0.571–0.605) | 1.109 (1.098–1.152) | 1.988 (1.962–2.241) | won |
| `tail -n 50000 big.txt \| grep -c 7` | `(Get-Content big.txt -Tail 50000 \| Select-String 7).Count` | 1.295 (1.284–1.317) | 2.746 (2.695–2.823) | 233.578 (218.095–248.335) | 357.315 (346.111–367.118) | won |
| `tail -n +100000 big.txt \| grep -c 7` | `(Get-Content big.txt \| Select-Object -Skip 99999 \| Select-String 7).Count` | 1.013 (0.996–1.052) | 6.542 (6.370–7.852) | 575.252 (361.260–819.826) | 503.287 (484.346–533.033) | won |
| `grep -n 'line 29' f300.txt` | `Select-String 'line 29' f300.txt` | 0.400 (0.367–0.408) | 3.202 (2.877–4.252) | 2.193 (2.134–2.347) | 5.897 (5.682–7.454) | won |
| `grep -c . big.txt` | `(Select-String . big.txt).Count` | 3.796 (3.614–4.273) | 8.025 (7.825–9.848) | 201.741 (182.083–226.887) | 108.602 (95.411–123.248) | won |
| `grep -n 'line 1049' big.txt \| tail -1` | `Select-String 'line 1049' big.txt \| Select-Object -Last 1` | 0.689 (0.681–0.704) | 3.694 (3.432–4.984) | 12.561 (11.332–13.654) | 17.776 (16.438–18.394) | won |
| `wc -l big.txt` | `(Get-Content big.txt).Count` | 0.428 (0.424–0.431) | 0.803 (0.779–0.921) | 802.576 (733.309–809.064) | 698.338 (621.863–732.398) | won |
| `wc big.txt` | `Get-Content big.txt \| Measure-Object -Line -Word -Character` | 0.510 (0.501–0.515) | 1.633 (1.573–1.681) | 597.851 (389.190–784.450) | 502.404 (498.167–517.993) | won |
| `sed -n 5p f300.txt` | `(Get-Content f300.txt)[4]` | 20.133 (19.919–20.309) | 0.719 (0.713–0.730) | 1.335 (1.314–1.409) | 2.617 (2.534–2.686) | lost |
| `ls` | `Get-ChildItem -Name` | 11.919 (11.801–12.592) | 0.653 (0.646–0.661) | 1.143 (1.117–1.173) | 1.620 (1.592–1.647) | lost |
| `sort f300.txt \| head -3` | `Get-Content f300.txt \| Sort-Object \| Select-Object -First 3` | 12.772 (12.067–13.082) | 0.867 (0.837–0.886) | 2.099 (1.978–2.161) | 3.950 (3.862–4.176) | lost |
| `cut -c1-6 f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Substring(0, 6)` | 0.462 (0.454–0.471) | 0.839 (0.825–0.891) | 0.788 (0.783–0.827) | 1.615 (1.578–1.726) | won |
| `cut -d' ' -f2 big.txt \| tail -1` | `Get-Content big.txt \| ForEach-Object { $_.Split(' ')[1] } \| Select-Object -Last 1` | 3.486 (3.402–3.628) | 27.104 (26.208–27.650) | 1971.316 (1660.755–2249.695) | 904.020 (890.755–914.461) | won |
| `uniq f300.txt \| wc -l` | `(Get-Content f300.txt \| Get-Unique).Count` | 0.466 (0.451–0.473) | 0.880 (0.822–0.925) | 1.702 (1.685–1.789) | 3.130 (3.052–3.250) | won |
| `uniq big.txt \| tail -1` | `Get-Content big.txt \| Get-Unique \| Select-Object -Last 1` | 2.935 (2.828–2.978) | 28.649 (27.430–29.125) | 1712.328 (1693.396–1749.184) | 691.574 (683.892–697.737) | won |
| `tr a-z A-Z < f300.txt \| head -1` | `(Get-Content f300.txt -TotalCount 1).ToUpper()` | 0.423 (0.418–0.436) | 0.674 (0.668–0.690) | 0.758 (0.755–0.811) | 1.526 (1.519–1.557) | won |

**How to read the table**
- **Times** are ms per call: lajush and fastsh over MCP, PowerShell over stdin with an end marker after each command. Each is the median of 7 rounds, with the fastest and slowest round in brackets. Each round's value is its median call.
- **Verdict:**
  - **won:** lajush's slowest round beats every other contender's fastest;
  - **lost:** lajush's fastest round is slower than some contender's slowest;
  - **undecided:** anything else.
- **Input files:** `f300.txt` holds 300 lines; `big.txt` holds 105,000 lines.
- **Shared runners vary.** Read the numbers as a comparison within this one run.

**Why the lost rows lose:** each of them still starts a new process for every call, which costs 11.9–12.8 ms in this run (20.1 ms for `sed`, which runs from `PATH`). Each of these commands is lined up to become an in-process built-in.

## License

MIT
