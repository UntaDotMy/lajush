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
| `cat`, `head`, `tail`, `grep`, `uniq`, `wc` | Built in, no new process per command. `tail` is compared against GNU coreutils 9.12 and `grep` against GNU grep 3.11; every CI run replays answers recorded from GNU coreutils 9.12 for `wc` and `uniq`; `cat` and `head` are not yet compared against coreutils 9.12. Known gaps: `grep` has no `-r`, context lines or binary-file handling yet; `tail` has no follow mode (`-f`); `head` does not yet quote file names in headers as coreutils 9.12 does; `tail` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; `wc` prints a file name holding a line feed as is (GNU quotes it) and prints nothing for `--debug`; `uniq` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes. |
| Other coreutils (`ls`, `sort`, `cut`, `tr`, …) | A bundled uutils copy started as a new process, so slow (see below). Being replaced one by one. |
| `find`, `timeout` | Not yet: they fail with an error that says so. |
| `sed`, `awk` | Not built in yet: today they run whatever is on `PATH`. |

## Benchmark

[Run 48254021216](https://github.com/UntaDotMy/lajush/actions/runs/48254021216) of [`bench.yml`](.github/workflows/bench.yml) on 2026-12-09.
- **Machine:** GitHub-hosted `windows-latest` runner (image windows-2025-vs2026 20261129.326.1), commit a16483e.
- **Contenders:**
  - lajush 0.0.1;
  - [fastsh](https://github.com/QwinkleTee/fastsh) v1.4.0, the release exe with its checksum checked;
  - PowerShell 7 (`pwsh`) and Windows PowerShell 5.1, each kept warm as one `-Command -` process.

| bash command | PowerShell command | lajush | fastsh | pwsh 7 | PowerShell 5.1 | verdict |
|---|---|---|---|---|---|---|
| `true` | `$null` | 0.420 (0.412–0.430) | 0.825 (0.724–0.836) | 0.971 (0.773–1.113) | 1.423 (1.418–1.589) | won |
| `head -5 f300.txt` | `Get-Content f300.txt -TotalCount 5` | 0.550 (0.545–0.572) | 0.976 (0.969–0.996) | 1.648 (1.570–2.069) | 3.036 (2.561–3.512) | won |
| `cat f300.txt` | `Get-Content f300.txt` | 0.513 (0.497–0.616) | 0.815 (0.803–0.885) | 22.361 (21.986–32.801) | 32.393 (31.892–37.457) | won |
| `tail -5 f300.txt` | `Get-Content f300.txt -Tail 5` | 0.500 (0.498–0.507) | 0.822 (0.809–0.862) | 1.331 (1.313–1.389) | 2.664 (2.630–2.716) | won |
| `tail -5 big.txt` | `Get-Content big.txt -Tail 5` | 0.504 (0.499–0.513) | 0.821 (0.807–0.858) | 1.324 (1.309–1.339) | 2.655 (2.605–2.686) | won |
| `cat f300.txt \| tail -5` | `Get-Content f300.txt \| Select-Object -Last 5` | 0.688 (0.674–0.708) | 0.952 (0.933–1.003) | 2.093 (2.078–2.114) | 4.351 (4.306–4.568) | won |
| `cat big.txt \| tail -5` | `Get-Content big.txt \| Select-Object -Last 5` | 1.274 (1.264–1.296) | 7.064 (6.806–7.075) | 534.994 (408.999–712.856) | 623.382 (610.425–633.248) | won |
| `tail -c 100 big.txt` | `Get-Content big.txt -Tail 9` | 0.490 (0.488–0.493) | 0.823 (0.806–0.858) | 1.653 (1.613–1.836) | 3.177 (3.008–3.685) | won |
| `tail -n 50000 big.txt \| grep -c 7` | `(Get-Content big.txt -Tail 50000 \| Select-String 7).Count` | 1.714 (1.686–1.748) | 3.524 (3.336–3.656) | 254.817 (228.623–272.963) | 442.294 (436.865–454.445) | won |
| `tail -n +100000 big.txt \| grep -c 7` | `(Get-Content big.txt \| Select-Object -Skip 99999 \| Select-String 7).Count` | 1.384 (1.368–1.411) | 7.753 (7.525–7.950) | 566.820 (394.661–749.974) | 644.722 (638.634–652.684) | won |
| `grep -n 'line 29' f300.txt` | `Select-String 'line 29' f300.txt` | 0.596 (0.509–0.623) | 3.286 (3.189–4.606) | 2.639 (2.609–3.061) | 7.439 (7.173–8.572) | won |
| `grep -c . big.txt` | `(Select-String . big.txt).Count` | 4.596 (4.462–4.766) | 9.668 (9.319–9.959) | 205.901 (172.451–216.390) | 155.844 (133.302–210.186) | won |
| `grep -n 'line 1049' big.txt \| tail -1` | `Select-String 'line 1049' big.txt \| Select-Object -Last 1` | 0.876 (0.856–0.902) | 3.475 (3.189–4.824) | 11.763 (11.468–11.948) | 21.887 (20.624–29.354) | won |
| `wc -l big.txt` | `(Get-Content big.txt).Count` | 0.600 (0.593–0.620) | 1.036 (0.988–1.051) | 788.058 (752.968–893.204) | 756.980 (710.006–850.625) | won |
| `wc big.txt` | `Get-Content big.txt \| Measure-Object -Line -Word -Character` | 0.694 (0.678–0.706) | 1.911 (1.844–1.960) | 735.066 (555.133–873.618) | 638.837 (622.652–654.254) | won |
| `sed -n 5p f300.txt` | `(Get-Content f300.txt)[4]` | 23.957 (22.482–24.548) | 0.964 (0.961–0.996) | 1.628 (1.596–1.720) | 3.540 (3.275–3.683) | lost |
| `ls` | `Get-ChildItem -Name` | 14.114 (13.465–19.261) | 0.988 (0.862–1.173) | 2.231 (1.655–3.385) | 2.866 (2.283–3.250) | lost |
| `sort f300.txt \| head -3` | `Get-Content f300.txt \| Sort-Object \| Select-Object -First 3` | 15.892 (13.364–17.783) | 1.239 (1.140–1.350) | 2.759 (2.426–3.968) | 5.448 (4.839–5.578) | lost |
| `cut -c1-6 f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Substring(0, 6)` | 13.348 (11.233–13.908) | 1.132 (1.126–1.142) | 1.050 (1.047–1.122) | 2.332 (2.267–2.469) | lost |
| `uniq f300.txt \| wc -l` | `(Get-Content f300.txt \| Get-Unique).Count` | 0.662 (0.659–0.681) | 1.134 (1.126–1.166) | 1.975 (1.957–2.048) | 4.218 (4.131–4.416) | won |
| `tr a-z A-Z < f300.txt \| head -1` | `(Get-Content f300.txt -TotalCount 1).ToUpper()` | 12.844 (11.037–13.435) | 0.947 (0.920–0.990) | 1.023 (1.014–1.099) | 2.238 (2.182–2.397) | lost |

**How to read the table**
- **Times** are ms per call: lajush and fastsh over MCP, PowerShell over stdin with an end marker after each command. Each is the median of 7 rounds, with the fastest and slowest round in brackets. Each round's value is its median call.
- **Verdict:**
  - **won:** lajush's slowest round beats every other contender's fastest;
  - **lost:** lajush's fastest round is slower than some contender's slowest;
  - **undecided:** anything else.
- **Input files:** `f300.txt` holds 300 lines; `big.txt` holds 105,000 lines.
- **Shared runners vary.** Read the numbers as a comparison within this one run.

**Why the lost rows lose:** each of them still starts a new process for every call, which costs 11–16 ms in this run (about 24 ms for `sed`, which runs from `PATH`). Each of these commands is lined up to become an in-process built-in.

## License

MIT
