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

[Run 48243424133](https://github.com/UntaDotMy/lajush/actions/runs/48243424133) of [`bench.yml`](.github/workflows/bench.yml) on 2026-12-09.
- **Machine:** GitHub-hosted `windows-latest` runner (image windows-2025-vs2026 20261129.326.1), commit 59c5dd2.
- **Contenders:**
  - lajush 0.0.1;
  - [fastsh](https://github.com/QwinkleTee/fastsh) v1.4.0, the release exe with its checksum checked;
  - PowerShell 7 (`pwsh`) and Windows PowerShell 5.1, each kept warm as one `-Command -` process.

| bash command | PowerShell command | lajush | fastsh | pwsh 7 | PowerShell 5.1 | verdict |
|---|---|---|---|---|---|---|
| `true` | `$null` | 0.400 (0.387–0.414) | 0.888 (0.879–0.928) | 1.126 (1.052–1.249) | 1.748 (1.643–1.865) | won |
| `head -5 f300.txt` | `Get-Content f300.txt -TotalCount 5` | 0.539 (0.531–0.580) | 1.052 (0.978–1.082) | 1.772 (1.607–2.022) | 3.123 (2.874–3.878) | won |
| `cat f300.txt` | `Get-Content f300.txt` | 0.540 (0.531–0.545) | 0.873 (0.855–0.898) | 32.543 (31.411–33.647) | 42.305 (41.464–43.892) | won |
| `tail -5 f300.txt` | `Get-Content f300.txt -Tail 5` | 0.522 (0.511–0.542) | 0.888 (0.860–0.901) | 1.555 (1.523–1.595) | 3.034 (2.917–3.185) | won |
| `tail -5 big.txt` | `Get-Content big.txt -Tail 5` | 0.520 (0.510–0.526) | 0.885 (0.871–0.899) | 1.573 (1.512–1.630) | 3.011 (2.952–3.109) | won |
| `cat f300.txt \| tail -5` | `Get-Content f300.txt \| Select-Object -Last 5` | 0.771 (0.755–0.789) | 1.059 (1.041–1.083) | 2.334 (2.258–2.896) | 4.934 (4.743–5.389) | won |
| `cat big.txt \| tail -5` | `Get-Content big.txt \| Select-Object -Last 5` | 1.350 (1.331–1.622) | 6.840 (6.653–7.841) | 528.583 (389.182–664.230) | 635.466 (627.832–642.852) | won |
| `tail -c 100 big.txt` | `Get-Content big.txt -Tail 9` | 0.493 (0.486–0.517) | 0.805 (0.797–0.854) | 1.604 (1.581–1.659) | 3.009 (2.948–3.037) | won |
| `tail -n 50000 big.txt \| grep -c 7` | `(Get-Content big.txt -Tail 50000 \| Select-String 7).Count` | 1.743 (1.713–1.773) | 3.377 (3.318–3.435) | 255.469 (246.138–261.803) | 465.584 (453.939–466.560) | won |
| `tail -n +100000 big.txt \| grep -c 7` | `(Get-Content big.txt \| Select-Object -Skip 99999 \| Select-String 7).Count` | 1.381 (1.367–1.420) | 7.767 (7.687–7.965) | 546.202 (383.819–729.420) | 659.960 (652.400–671.189) | won |
| `grep -n 'line 29' f300.txt` | `Select-String 'line 29' f300.txt` | 0.521 (0.509–0.616) | 3.107 (3.012–3.599) | 2.704 (2.524–3.144) | 7.211 (6.998–7.943) | won |
| `grep -c . big.txt` | `(Select-String . big.txt).Count` | 4.429 (4.397–4.472) | 9.399 (9.210–9.854) | 213.173 (168.789–236.915) | 137.795 (103.293–142.885) | won |
| `grep -n 'line 1049' big.txt \| tail -1` | `Select-String 'line 1049' big.txt \| Select-Object -Last 1` | 0.894 (0.879–0.898) | 3.749 (3.380–4.472) | 11.381 (11.326–11.517) | 23.568 (22.770–24.764) | won |
| `wc -l big.txt` | `(Get-Content big.txt).Count` | 0.611 (0.597–0.623) | 1.019 (0.981–1.119) | 837.846 (736.351–894.336) | 759.448 (743.855–871.598) | won |
| `wc big.txt` | `Get-Content big.txt \| Measure-Object -Line -Word -Character` | 0.699 (0.689–0.719) | 1.867 (1.850–1.900) | 592.885 (540.367–729.161) | 653.803 (642.734–663.427) | won |
| `sed -n 5p f300.txt` | `(Get-Content f300.txt)[4]` | 22.644 (21.223–23.766) | 0.983 (0.946–1.000) | 1.564 (1.558–1.727) | 3.319 (3.299–3.338) | lost |
| `ls` | `Get-ChildItem -Name` | 11.775 (11.393–12.220) | 0.857 (0.850–0.860) | 1.628 (1.603–1.649) | 2.218 (2.182–2.683) | lost |
| `sort f300.txt \| head -3` | `Get-Content f300.txt \| Sort-Object \| Select-Object -First 3` | 13.300 (12.860–13.768) | 1.123 (1.102–1.174) | 2.409 (2.379–2.611) | 4.945 (4.830–4.976) | lost |
| `cut -c1-6 f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Substring(0, 6)` | 11.612 (11.204–12.424) | 1.107 (1.089–1.166) | 1.040 (1.032–1.107) | 2.202 (2.186–2.299) | lost |
| `uniq f300.txt \| wc -l` | `(Get-Content f300.txt \| Get-Unique).Count` | 12.422 (12.076–12.915) | 1.139 (1.134–1.198) | 1.959 (1.951–1.984) | 4.247 (4.212–4.409) | lost |
| `tr a-z A-Z < f300.txt \| head -1` | `(Get-Content f300.txt -TotalCount 1).ToUpper()` | 11.944 (11.559–12.396) | 0.947 (0.936–0.979) | 1.029 (1.022–1.081) | 2.184 (2.161–2.252) | lost |

**How to read the table**
- **Times** are ms per call: lajush and fastsh over MCP, PowerShell over stdin with an end marker after each command. Each is the median of 7 rounds, with the fastest and slowest round in brackets. Each round's value is its median call.
- **Verdict:**
  - **won:** lajush's slowest round beats every other contender's fastest;
  - **lost:** lajush's fastest round is slower than some contender's slowest;
  - **undecided:** anything else.
- **Input files:** `f300.txt` holds 300 lines; `big.txt` holds 105,000 lines.
- **Shared runners vary.** Read the numbers as a comparison within this one run.

**Why the lost rows lose:** each of them still starts a new process for every call, which costs 11–13 ms in this run (about 22 ms for `sed`, which runs from `PATH`). Each of these commands is lined up to become an in-process built-in.

## License

MIT
