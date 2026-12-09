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

[Run 48368331412](https://github.com/UntaDotMy/lajush/actions/runs/48368331412) of [`bench.yml`](.github/workflows/bench.yml) on 2026-12-09.
- **Machine:** GitHub-hosted `windows-latest` runner (image windows-2025-vs2026 20261129.326.1), commit 91f460b.
- **Contenders:**
  - lajush 0.0.1;
  - [fastsh](https://github.com/QwinkleTee/fastsh) v1.4.2, the release exe with its checksum checked;
  - PowerShell 7 (`pwsh`) and Windows PowerShell 5.1, each kept warm as one `-Command -` process.

| bash command | PowerShell command | lajush | fastsh | pwsh 7 | PowerShell 5.1 | verdict |
|---|---|---|---|---|---|---|
| `true` | `$null` | 0.412 (0.376–0.418) | 0.343 (0.309–0.344) | 0.971 (0.820–1.106) | 1.409 (1.382–1.672) | lost |
| `head -5 f300.txt` | `Get-Content f300.txt -TotalCount 5` | 0.532 (0.515–0.560) | 0.871 (0.861–0.879) | 1.677 (1.544–1.861) | 2.795 (2.532–3.355) | won |
| `cat f300.txt` | `Get-Content f300.txt` | 0.504 (0.492–0.610) | 0.754 (0.739–0.861) | 21.846 (21.673–22.826) | 35.244 (31.390–40.189) | won |
| `tail -5 f300.txt` | `Get-Content f300.txt -Tail 5` | 0.502 (0.494–0.529) | 0.786 (0.744–0.848) | 1.318 (1.294–1.371) | 2.633 (2.585–2.730) | won |
| `tail -5 big.txt` | `Get-Content big.txt -Tail 5` | 0.491 (0.488–0.507) | 0.743 (0.737–0.780) | 1.300 (1.283–1.329) | 2.586 (2.560–2.691) | won |
| `cat f300.txt \| tail -5` | `Get-Content f300.txt \| Select-Object -Last 5` | 0.682 (0.660–0.690) | 0.977 (0.943–1.037) | 2.063 (2.038–2.169) | 4.390 (4.286–4.631) | won |
| `cat big.txt \| tail -5` | `Get-Content big.txt \| Select-Object -Last 5` | 1.266 (1.226–1.594) | 6.761 (6.684–6.848) | 490.769 (365.354–647.076) | 609.832 (598.990–619.413) | won |
| `tail -c 100 big.txt` | `Get-Content big.txt -Tail 9` | 0.481 (0.479–0.490) | 0.736 (0.732–0.751) | 1.590 (1.564–1.629) | 2.976 (2.966–3.509) | won |
| `tail -n 50000 big.txt \| grep -c 7` | `(Get-Content big.txt -Tail 50000 \| Select-String 7).Count` | 1.683 (1.672–1.839) | 3.259 (3.239–3.445) | 244.416 (230.573–251.081) | 432.439 (408.943–462.781) | won |
| `tail -n +100000 big.txt \| grep -c 7` | `(Get-Content big.txt \| Select-Object -Skip 99999 \| Select-String 7).Count` | 1.335 (1.329–1.426) | 7.952 (7.591–10.667) | 529.740 (373.931–695.566) | 630.267 (622.923–651.784) | won |
| `grep -n 'line 29' f300.txt` | `Select-String 'line 29' f300.txt` | 0.542 (0.502–0.608) | 3.102 (2.957–3.130) | 3.024 (2.537–3.435) | 7.595 (7.033–9.216) | won |
| `grep -c . big.txt` | `(Select-String . big.txt).Count` | 4.467 (4.430–8.005) | 9.250 (8.854–11.048) | 173.426 (156.716–241.546) | 142.909 (107.792–183.569) | won |
| `grep -n 'line 1049' big.txt \| tail -1` | `Select-String 'line 1049' big.txt \| Select-Object -Last 1` | 0.866 (0.857–1.042) | 3.415 (3.270–4.638) | 10.986 (10.785–14.177) | 22.191 (21.884–30.122) | won |
| `wc -l big.txt` | `(Get-Content big.txt).Count` | 0.595 (0.587–0.623) | 0.929 (0.909–1.005) | 797.556 (693.534–868.310) | 799.084 (705.966–854.870) | won |
| `wc big.txt` | `Get-Content big.txt \| Measure-Object -Line -Word -Character` | 0.698 (0.676–0.749) | 1.808 (1.759–1.849) | 679.489 (520.627–770.514) | 641.181 (617.116–668.895) | won |
| `sed -n 5p f300.txt` | `(Get-Content f300.txt)[4]` | 21.177 (20.332–21.543) | 0.796 (0.791–0.817) | 1.575 (1.541–1.746) | 3.242 (3.230–3.389) | lost |
| `ls` | `Get-ChildItem -Name` | 11.244 (11.072–12.048) | 0.453 (0.452–0.472) | 1.597 (1.588–1.614) | 2.206 (2.191–2.502) | lost |
| `sort f300.txt \| head -3` | `Get-Content f300.txt \| Sort-Object \| Select-Object -First 3` | 0.715 (0.707–0.743) | 1.049 (1.043–1.073) | 2.411 (2.360–2.553) | 4.793 (4.763–5.401) | won |
| `cut -c1-6 f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Substring(0, 6)` | 0.658 (0.644–0.663) | 1.041 (1.021–1.088) | 1.025 (1.008–1.032) | 2.210 (2.201–2.248) | won |
| `cut -d' ' -f2 big.txt \| tail -1` | `Get-Content big.txt \| ForEach-Object { $_.Split(' ')[1] } \| Select-Object -Last 1` | 4.519 (4.486–4.590) | 30.603 (30.016–31.642) | 1399.531 (1277.822–1416.230) | 1209.373 (1196.531–1234.880) | won |
| `uniq f300.txt \| wc -l` | `(Get-Content f300.txt \| Get-Unique).Count` | 0.652 (0.647–0.683) | 1.026 (1.017–1.102) | 1.933 (1.895–1.965) | 4.164 (4.137–4.293) | won |
| `uniq big.txt \| tail -1` | `Get-Content big.txt \| Get-Unique \| Select-Object -Last 1` | 4.001 (3.942–4.399) | 30.216 (29.920–31.209) | 1307.184 (1139.060–1397.044) | 921.321 (905.345–929.331) | won |
| `tr a-z A-Z < f300.txt \| head -1` | `(Get-Content f300.txt -TotalCount 1).ToUpper()` | 0.617 (0.614–0.634) | 0.924 (0.917–0.966) | 1.006 (0.998–1.073) | 2.187 (2.153–2.246) | won |

**How to read the table**
- **Times** are ms per call: lajush and fastsh over MCP, PowerShell over stdin with an end marker after each command. Each is the median of 7 rounds, with the fastest and slowest round in brackets. Each round's value is its median call.
- **Verdict:**
  - **won:** lajush's slowest round beats every other contender's fastest;
  - **lost:** lajush's fastest round is slower than some contender's slowest;
  - **undecided:** anything else.
- **Input files:** `f300.txt` holds 300 lines; `big.txt` holds 105,000 lines.
- **Shared runners vary.** Read the numbers as a comparison within this one run.

**Why the lost rows lose:** `ls` and `sed` still start a new process for every call, which costs 11.2 ms in this run (21.2 ms for `sed`, which runs from `PATH`); each is lined up to become an in-process built-in. `true` measures the cost of a call itself. lajush's is 0.412 ms here against fastsh v1.4.2's 0.343 ms. Commit 26df4c1, which won this row against fastsh v1.4.0 (0.276 ms against 0.596 ms, [run 48349469703](https://github.com/UntaDotMy/lajush/actions/runs/48349469703)), loses it against v1.4.2 on the same runner image ([run 48368310860](https://github.com/UntaDotMy/lajush/actions/runs/48368310860)), so the change is on fastsh's side: between those runs fastsh's `true` fell from 0.596 ms to 0.343 ms while every other contender's got slower (pwsh 7 from 0.659 ms to 0.971 ms). Where lajush's own 0.4 ms per call goes is not yet measured; cutting it is open work.

## License

MIT
