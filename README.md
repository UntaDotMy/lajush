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
| `cat`, `head`, `tail`, `grep`, `wc` | Built in, no new process per command. `tail` is compared against GNU coreutils 9.12 and `grep` against GNU grep 3.11; every CI run replays answers recorded from GNU coreutils 9.12 for `wc`; `cat` and `head` are not yet compared against coreutils 9.12. Known gaps: `grep` has no `-r`, context lines or binary-file handling yet; `tail` has no follow mode (`-f`); `head` does not yet quote file names in headers as coreutils 9.12 does; `tail` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; `wc` prints a file name holding a line feed as is (GNU quotes it) and prints nothing for `--debug`. |
| Other coreutils (`ls`, `sort`, `cut`, `uniq`, `tr`, …) | A bundled uutils copy started as a new process, so slow (see below). Being replaced one by one. |
| `find`, `timeout` | Not yet: they fail with an error that says so. |
| `sed`, `awk` | Not built in yet: today they run whatever is on `PATH`. |

## Benchmark

[Run 48230678094](https://github.com/UntaDotMy/lajush/actions/runs/48230678094) of [`bench.yml`](.github/workflows/bench.yml) on 2026-12-09.
- **Machine:** GitHub-hosted `windows-latest` runner (image windows-2025-vs2026 20261129.326.1), commit 71c8387.
- **Contenders:**
  - lajush 0.0.1;
  - [fastsh](https://github.com/QwinkleTee/fastsh) v1.4.0, the release exe with its checksum checked;
  - PowerShell 7 (`pwsh`) and Windows PowerShell 5.1, each kept warm as one `-Command -` process.

| bash command | PowerShell command | lajush | fastsh | pwsh 7 | PowerShell 5.1 | verdict |
|---|---|---|---|---|---|---|
| `true` | `$null` | 0.274 (0.240–0.279) | 0.567 (0.540–0.592) | 0.655 (0.560–0.786) | 1.049 (0.959–1.114) | won |
| `head -5 f300.txt` | `Get-Content f300.txt -TotalCount 5` | 0.341 (0.296–0.351) | 0.660 (0.557–0.689) | 1.033 (0.894–1.053) | 1.790 (1.709–2.176) | won |
| `cat f300.txt` | `Get-Content f300.txt` | 0.324 (0.320–0.330) | 0.573 (0.566–0.587) | 12.808 (12.727–13.761) | 16.968 (16.770–17.363) | won |
| `tail -5 f300.txt` | `Get-Content f300.txt -Tail 5` | 0.319 (0.318–0.329) | 0.581 (0.563–0.584) | 0.918 (0.914–0.945) | 1.722 (1.712–1.763) | won |
| `tail -5 big.txt` | `Get-Content big.txt -Tail 5` | 0.321 (0.320–0.325) | 0.579 (0.572–0.603) | 0.924 (0.914–0.950) | 1.730 (1.723–1.737) | won |
| `cat f300.txt \| tail -5` | `Get-Content f300.txt \| Select-Object -Last 5` | 0.470 (0.448–0.513) | 0.674 (0.665–0.684) | 1.589 (1.584–1.630) | 2.968 (2.953–3.062) | won |
| `cat big.txt \| tail -5` | `Get-Content big.txt \| Select-Object -Last 5` | 0.971 (0.952–0.983) | 5.189 (5.179–5.329) | 429.895 (307.524–600.870) | 433.668 (431.190–449.810) | won |
| `tail -c 100 big.txt` | `Get-Content big.txt -Tail 9` | 0.322 (0.319–0.325) | 0.568 (0.566–0.576) | 1.090 (1.086–1.116) | 1.929 (1.917–1.960) | won |
| `tail -n 50000 big.txt \| grep -c 7` | `(Get-Content big.txt -Tail 50000 \| Select-String 7).Count` | 1.256 (1.246–1.266) | 2.581 (2.567–2.594) | 207.452 (190.869–213.625) | 327.481 (319.868–329.800) | won |
| `tail -n +100000 big.txt \| grep -c 7` | `(Get-Content big.txt \| Select-Object -Skip 99999 \| Select-String 7).Count` | 0.987 (0.978–0.995) | 6.209 (6.186–6.341) | 457.477 (307.191–656.099) | 456.428 (447.441–460.253) | won |
| `grep -n 'line 29' f300.txt` | `Select-String 'line 29' f300.txt` | 0.336 (0.333–0.412) | 2.667 (2.566–3.274) | 1.730 (1.710–1.948) | 4.883 (4.875–5.935) | won |
| `grep -c . big.txt` | `(Select-String . big.txt).Count` | 3.449 (3.446–3.463) | 7.251 (6.774–7.287) | 160.876 (131.928–186.734) | 123.892 (96.923–151.904) | won |
| `grep -n 'line 1049' big.txt \| tail -1` | `Select-String 'line 1049' big.txt \| Select-Object -Last 1` | 0.609 (0.603–0.625) | 2.778 (2.708–2.870) | 9.994 (9.753–10.103) | 13.766 (13.652–19.873) | won |
| `wc -l big.txt` | `(Get-Content big.txt).Count` | 8.328 (8.218–9.067) | 0.740 (0.727–0.800) | 647.024 (570.552–694.315) | 680.299 (571.528–715.339) | lost |
| `sed -n 5p f300.txt` | `(Get-Content f300.txt)[4]` | 221.299 (47.749–521.417) | 0.711 (0.685–0.744) | 1.220 (1.195–1.251) | 2.373 (2.338–2.491) | lost |
| `ls` | `Get-ChildItem -Name` | 9.024 (8.636–10.540) | 0.629 (0.613–0.651) | 1.137 (1.079–1.174) | 1.638 (1.513–1.681) | lost |
| `sort f300.txt \| head -3` | `Get-Content f300.txt \| Sort-Object \| Select-Object -First 3` | 9.428 (9.274–11.161) | 0.837 (0.800–0.862) | 1.864 (1.818–2.215) | 3.443 (3.362–4.607) | lost |
| `cut -c1-6 f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Substring(0, 6)` | 8.934 (8.382–10.458) | 0.855 (0.791–0.895) | 0.815 (0.757–0.826) | 1.695 (1.530–1.805) | lost |
| `uniq f300.txt \| wc -l` | `(Get-Content f300.txt \| Get-Unique).Count` | 10.706 (10.230–12.620) | 0.888 (0.801–0.899) | 1.569 (1.523–1.583) | 3.138 (2.897–3.339) | lost |
| `tr a-z A-Z < f300.txt \| head -1` | `(Get-Content f300.txt -TotalCount 1).ToUpper()` | 9.148 (8.690–10.424) | 0.705 (0.677–0.725) | 0.801 (0.758–0.833) | 1.649 (1.529–1.684) | lost |

**How to read the table**
- **Times** are ms per call: lajush and fastsh over MCP, PowerShell over stdin with an end marker after each command. Each is the median of 7 rounds, with the fastest and slowest round in brackets. Each round's value is its median call.
- **Verdict:**
  - **won:** lajush's slowest round beats every other contender's fastest;
  - **lost:** lajush's fastest round is slower than some contender's slowest;
  - **undecided:** anything else.
- **Input files:** `f300.txt` holds 300 lines; `big.txt` holds 105,000 lines.
- **Shared runners vary.** Read the numbers as a comparison within this one run.

**Why the lost rows lose:** each of them still starts a new process for every call, which costs 8–11 ms (much more for `sed`, which runs from `PATH`). Each of these commands is lined up to become an in-process built-in.

## License

MIT
