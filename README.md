# lajush

> **Work in progress (v0.0.1).** Only alpha prereleases exist so far ([releases](https://github.com/UntaDotMy/lajush/releases)). Interfaces, output and numbers below may change.

A fast, native Windows command runner for AI agents. One Rust executable runs bash command lines in a bash-compatible shell kept warm in a worker process, with built-ins that start no new process per command, and serves them over MCP as two tools, `run` and `run_batch`.

## Install

Windows only: the release exe is built on GitHub's `windows-latest` runner (x64). Only alpha prereleases exist so far, so name a tag from the [releases page](https://github.com/UntaDotMy/lajush/releases): GitHub's "latest release" skips prereleases and finds none.

1. Download `lajush.exe` and `SHA256SUMS` into the folder it will stay in, such as `C:\tools\lajush`: install writes this path into every client, so moving the exe later breaks them. The hooks need a path of only a drive letter, letters, digits, `-`, `_`, `.` and slashes (no spaces). Get them from the release page or with the GitHub CLI:
   ```
   gh release download v0.0.1-alpha.2 -R UntaDotMy/lajush -D C:\tools\lajush
   ```
2. Check the download. In PowerShell, in that folder, this prints `True`:
   ```
   (Get-FileHash lajush.exe -Algorithm SHA256).Hash -eq ((Get-Content SHA256SUMS | Select-String lajush.exe).Line -split " ")[0]
   ```
3. Close your agent clients. A running Claude Code obeys the new hook at once, so its own shell is denied, but it loads lajush's tools only when it starts again.
4. See what install would change, then install (both name every client found; add client names to limit it):
   ```
   C:\tools\lajush\lajush.exe install --dry-run
   C:\tools\lajush\lajush.exe install
   ```
5. Start the clients again. In Codex, trust the lajush hook in `/hooks`. In ZCode, turn hooks on (`hooks.enabled`) and run `lajush.exe install zcode` again.

The hook is in the user settings, so it applies to every project. `lajush.exe uninstall` takes everything out again and gives each file back as it was. [In agent clients](#in-agent-clients) says what each client gets.

## Use

```
lajush run <command>   run one bash command line and exit with its status
lajush mcp             serve MCP on stdin/stdout (tools: run, run_batch)
lajush update          put a newer release of this build's lane in place now
lajush install [--dry-run] [client...]    add the MCP server to the agent clients here
lajush uninstall [--dry-run] [client...]  take it out of them again
lajush hook <client>   answer a client's shell-tool hook: deny the call, pointing at `run`
lajush --version       print the version, lane and build
```

An MCP client starts it as `lajush.exe mcp`. The `run` tool takes `command`, and optionally `cwd` and `timeout_ms`. It replies with stdout, then stderr after a `[stderr]` line, then a status line such as `[exit 0 · 12 ms]`. Each call gets a fresh shell. Calls sent together run side by side, up to `LAJUSH_MAX_CALLS` commands at once (one per logical processor by default); later calls wait their turn. `run_batch` takes `commands`, a list of command lines run side by side, with an optional shared `cwd` and `timeout_ms` and `fail_fast` (do not start what still waits once one fails); it replies with each command's part in the order given, then a `[batch: …]` summary, and is an error only when no command exited 0.

Build from source with `cargo build --release` (Rust 1.99.0).

### In agent clients

`lajush install` adds `lajush` as an MCP server (this program's path, with `mcp`) to the user settings of each agent client installed on this computer, or of the clients named (`~` is `%USERPROFILE%`):

| Client | File |
|---|---|
| `claude-code` | `~/.claude.json` (in `CLAUDE_CONFIG_DIR` if set) |
| `claude-desktop` | `%APPDATA%\Claude\claude_desktop_config.json` |
| `cursor` | `~/.cursor/mcp.json` |
| `devin` | `%APPDATA%\devin\mcp_config.json` |
| `antigravity` | `~/.gemini/config/mcp_config.json` |
| `zcode` | `~/.zcode/cli/config.json` |
| `omp` | `~/.omp/agent/mcp.json` |
| `pi` | `~/.pi/agent/mcp.json` |
| `codex` | `config.toml` in `CODEX_HOME`, else `~/.codex` |
| `grok` | `config.toml` in `GROK_HOME`, else `~/.grok` |
| `opencode` | `~/.config/opencode/opencode.jsonc`, else `opencode.json` there (the V1 entry, which V2 reads too) |

A client counts as installed when its folder exists; lajush never makes one. omp and pi are left alone when `PI_CODING_AGENT_DIR` or `PI_CONFIG_DIR` is set, and opencode when `XDG_CONFIG_HOME` is set or both its files are there. Clients that end a tool call sooner than lajush's longest timeout by default (antigravity, omp, pi, codex, grok, opencode) get a tool timeout of one day, so lajush's own timeout is what ends a call. Only lajush's entry changes: the rest of the file stays byte for byte, comments included, and an entry already there keeps its other settings (an `env`, say). Before lajush first changes a file, it keeps a copy beside it as `<file>.lajush-backup`, never replaced afterwards. A file it cannot edit safely is left alone and named in an error. `--dry-run` says what would change and writes nothing. `lajush uninstall` takes the entry out, giving back the file as it was before install (and deletes the copy then, or the file if install made it). Start a client again to load the change.

Install also adds a short rule, between `<!-- lajush:start -->` and `<!-- lajush:end -->` lines, to the instructions file a client reads for every project, telling agents to run shell commands with lajush's `run` and `run_batch`: `~/.claude/rules/lajush.md` (claude-code), `AGENTS.md` in the codex home, `%APPDATA%\devin\AGENTS.md`, `~/.grok/AGENTS.md`, `~/.gemini/config/AGENTS.md` (antigravity) and `~/.config/opencode/AGENTS.md` (not made while OpenCode would read `~/.claude/CLAUDE.md` in its place). It goes in only once the server entry is in, only where the client's folder is there, and not for claude-code or grok when `CLAUDE_CONFIG_DIR` or `GROK_HOME` is set (their documentation does not say where global rules are then). The other clients get no rule file from lajush: cursor keeps user rules in its settings, claude-desktop runs no shell, and lajush adds none for zcode, omp or pi. Uninstall takes the rule out the same way, byte for byte.

Last, install adds a hook that denies the client's own shell tool and points the agent at `run` (`lajush hook <client>` gives each client its denial): for claude-code, a `PreToolUse` group for `Bash|PowerShell` in `~/.claude/settings.json`, left out when `CLAUDE_CONFIG_DIR` is set, or when this program is not named `lajush.exe` (uninstall finds the hook by that name). cursor, devin and grok read that file's hooks too, so the hook goes in only once each of them installed here has lajush's server, and `lajush uninstall` refuses to take their server out while the hook is in; uninstall takes hooks out first. For cursor, a `beforeShellExecution` command line in `~/.cursor/hooks.json` (made with `"version": 1` if missing; left out of a file of another version), which grok reads too. For grok, a `PreToolUse` group for `Bash` in its own file, `~/.grok/hooks/lajush.json` (left out when `GROK_HOME` is set; uninstall leaves the `hooks` folder). For codex, a `PreToolUse` group for `^Bash$` in `hooks.json` in the codex home; Codex runs it only once you trust it in `/hooks`. For devin, a `PreToolUse` group for `^exec$` under `hooks` in `%APPDATA%\devin\config.json`. For antigravity, a hook named `lajush` with a `PreToolUse` group for `^run_command$` in `~/.gemini/config/hooks.json` (left out while a `lajush` hook there has `"enabled": false`, or the file is not plain JSON). For zcode, a `PreToolUse` group for `Bash` (a guess: its documentation does not name its shell tool) under `hooks.events` in `~/.zcode/cli/config.json`, run with no shell; left out unless `hooks.enabled` is already true there. OpenCode gets no hook: its hooks are plugins and lajush writes none, so install says its own shell stays on (deny the shell in OpenCode's permissions to turn it off). Nor do omp and pi, whose hooks are TypeScript extensions; install says so for them too. A command line is written only when this program's path has nothing but a drive letter, letters, digits, `-`, `_`, `.` and slashes, so cmd, PowerShell and Git Bash all read it as written; otherwise the hook is left out with how to fix it (put lajush in such a folder). Other hooks in the file stay as they are.

### As `bash.exe`

Copied (or linked) as `bash.exe` or `sh.exe`, lajush takes bash's command line, so a tool that runs Git Bash runs lajush with no change on its side: `bash -c '<command>' [name [args]]`, `bash -lc ...`, `bash script.sh args`, or a script on standard input, with option clusters, `-e`, `-u`, `-x`, `-o`, `-O`, `-s` and `+x` forms. MSYS-style paths name drives as in Git Bash: `/c/dir` is `C:\dir`, in `cd`, redirections, globs and program names, and `pwd -W` prints `C:/dir`. Differences from bash: `-l` reads no profile (no run reads `~/.bashrc`); interactive (`-i`) and restricted (`-r`) shells are refused; a script on standard input is read whole before it runs; program arguments are passed as written, with no MSYS path conversion.

### Releases and updates

Releases come in three lanes, `alpha`, `beta` and `release`, built by [`release.yml`](.github/workflows/release.yml) from a commit CI passed, each with `lajush.exe` and `SHA256SUMS`. `lajush --version` names the build: `lajush 0.0.1 (alpha 7, abc1234)`, `(release, …)`, or `(dev)` for a source build. The MCP server looks for a later release of its own lane at most once a day, checks the download against `SHA256SUMS`, and puts it in place at its next start, once no other process runs the same program file; `lajush update` does that at once. A `dev` build never updates; `LAJUSH_UPDATE=off` turns updates off. A `bash.exe` or `sh.exe` copy beside the program is updated with it; a copy kept elsewhere is not (link it instead, or copy it again after an update).

## Status

| Commands | How they run today |
|---|---|
| `cat`, `cut`, `head`, `tail`, `grep`, `sort`, `tr`, `uniq`, `wc` | Built in, no new process per command. Every CI run replays answers recorded from GNU coreutils 9.12 for `cat`, `head`, `tail`, `wc`, `uniq`, `cut`, `tr` and `sort`, and from GNU grep 3.12 for `grep` (recursive search, `--include`/`--exclude`/`--exclude-dir` and context lines included). Known gaps: there is no `/dev/full`, so how `cat` and `head` report a full device is not compared; `head`'s hidden `--presume-input-pipe` option takes two dashes, where GNU's takes three; `grep` has no binary-file handling, `-P` or `--color=always` yet, and walks a directory in the order Windows lists it (alphabetical on NTFS); its back-references (`\1` to `\9`, run by the same matcher as `sed`'s) are not compared against GNU grep; `tail -f` and `-F` check their files every `-s` seconds as GNU does without inotify, and do not follow a pipe or other file that is not regular; `tail` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; `wc` prints a file name holding a line feed as is (GNU quotes it) and prints nothing for `--debug`; `uniq` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; `cut` quotes with `'` where GNU uses curly quotes in UTF-8 locales, and exits 13 instead of 141 when its reader closes; its error messages show U+FFFD for a byte that is not UTF-8 (not compared with GNU); with the delimiter equal to the line end, `cut` stops reading once nothing more is selected, where GNU reads to the end; `cut --help` and `--version` are not compared against GNU; `tr` quotes with `'` where GNU uses curly quotes in UTF-8 locales and exits 13 instead of 141 when its reader closes; `tr --help` and `--version` are not compared against GNU; `sort` quotes with `'` where GNU uses curly quotes in UTF-8 locales and exits 13 instead of 141 when its reader closes; it orders text as GNU does in the `C.UTF-8` locale (byte order, ASCII-only classes), and its `--debug` names that locale; it holds all input in memory and uses no temporary files, so `-S`, `-T`, `--parallel`, `--batch-size` and `--compress-program` are checked and then change nothing (`--batch-size` has no open-file limit); `-g` reads numbers as `f64` where GNU uses `long double`, so numbers past about 1e308 or differing only after 17 significant digits can order differently; `-R` keeps equal keys together but its order, even with `--random-source`, is not GNU's; `POSIXLY_CORRECT` and `_POSIX2_VERSION` are not read; `sort --help` and `--version` are not compared against GNU. |
| `seq`, `basename`, `dirname` | Built in, and every CI run replays answers recorded from GNU coreutils 9.12. A backslash counts as a slash in `basename` and `dirname`, as in the bundled copies they replace. `seq` computes in the 80-bit `long double` GNU uses on x86 Linux and prints it as glibc does; it exits 13 instead of 141 when its reader closes. |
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

[Run 48506819697](https://github.com/UntaDotMy/lajush/actions/runs/48506819697) of [`bench.yml`](.github/workflows/bench.yml) on 2026-12-10.
- **Machine:** GitHub-hosted `windows-latest` runner (image windows-2025-vs2026 20261129.326.1), commit 5111ab9.
- **Contenders:**
  - lajush 0.0.1;
  - [fastsh](https://github.com/QwinkleTee/fastsh) v1.4.2, the release exe with its checksum checked;
  - PowerShell 7 (`pwsh`) and Windows PowerShell 5.1, each kept warm as one `-Command -` process.

| bash command | PowerShell command | lajush | fastsh | pwsh 7 | PowerShell 5.1 | verdict |
|---|---|---|---|---|---|---|
| `true` | `$null` | 0.282 (0.251–0.304) | 0.348 (0.325–0.355) | 0.969 (0.767–1.121) | 1.444 (1.384–1.679) | won |
| `head -5 f300.txt` | `Get-Content f300.txt -TotalCount 5` | 0.414 (0.406–0.428) | 0.854 (0.844–0.882) | 1.606 (1.546–2.025) | 2.963 (2.567–3.395) | won |
| `cat f300.txt` | `Get-Content f300.txt` | 0.380 (0.372–0.484) | 0.767 (0.763–0.865) | 22.711 (22.401–33.124) | 32.276 (31.910–33.805) | won |
| `tail -5 f300.txt` | `Get-Content f300.txt -Tail 5` | 0.390 (0.386–0.427) | 0.763 (0.754–0.779) | 1.327 (1.293–1.477) | 2.599 (2.562–2.636) | won |
| `tail -5 big.txt` | `Get-Content big.txt -Tail 5` | 0.393 (0.384–0.404) | 0.764 (0.758–0.792) | 1.329 (1.313–1.332) | 2.616 (2.609–2.722) | won |
| `cat f300.txt \| tail -5` | `Get-Content f300.txt \| Select-Object -Last 5` | 0.567 (0.551–0.597) | 1.044 (0.965–1.119) | 2.098 (2.063–2.127) | 4.333 (4.274–4.594) | won |
| `cat big.txt \| tail -5` | `Get-Content big.txt \| Select-Object -Last 5` | 1.276 (1.236–1.339) | 6.850 (6.716–7.178) | 510.844 (378.172–703.832) | 606.994 (602.136–623.962) | won |
| `tail -c 100 big.txt` | `Get-Content big.txt -Tail 9` | 0.369 (0.365–0.374) | 0.746 (0.742–0.778) | 1.626 (1.603–2.094) | 3.031 (3.001–3.090) | won |
| `tail -n 50000 big.txt \| grep -c 7` | `(Get-Content big.txt -Tail 50000 \| Select-String 7).Count` | 1.577 (1.560–1.665) | 3.433 (3.338–3.670) | 247.547 (238.135–259.821) | 455.904 (440.820–460.321) | won |
| `tail -n +100000 big.txt \| grep -c 7` | `(Get-Content big.txt \| Select-Object -Skip 99999 \| Select-String 7).Count` | 1.259 (1.227–1.280) | 7.969 (7.759–8.221) | 554.400 (387.628–743.728) | 631.421 (624.799–636.298) | won |
| `grep -n 'line 29' f300.txt` | `Select-String 'line 29' f300.txt` | 0.505 (0.382–0.526) | 2.980 (2.943–3.712) | 2.639 (2.538–2.853) | 7.572 (6.938–8.008) | won |
| `grep -c . big.txt` | `(Select-String . big.txt).Count` | 4.154 (4.135–4.239) | 9.224 (8.840–9.591) | 187.413 (171.248–209.893) | 152.138 (111.708–180.852) | won |
| `grep -n 'line 1049' big.txt \| tail -1` | `Select-String 'line 1049' big.txt \| Select-Object -Last 1` | 0.755 (0.744–0.773) | 3.522 (3.298–4.694) | 11.239 (11.050–11.717) | 23.384 (22.525–29.505) | won |
| `wc -l big.txt` | `(Get-Content big.txt).Count` | 0.483 (0.474–0.503) | 0.952 (0.925–0.980) | 864.985 (804.354–1072.316) | 781.723 (731.015–854.759) | won |
| `wc big.txt` | `Get-Content big.txt \| Measure-Object -Line -Word -Character` | 0.562 (0.558–0.580) | 1.785 (1.775–1.810) | 669.197 (528.591–843.115) | 621.824 (609.931–633.634) | won |
| `sed -n 5p f300.txt` | `(Get-Content f300.txt)[4]` | 0.374 (0.371–0.390) | 0.812 (0.786–0.818) | 1.585 (1.559–1.664) | 3.235 (3.200–3.403) | won |
| `ls` | `Get-ChildItem -Name` | 0.357 (0.354–0.367) | 0.459 (0.456–0.471) | 1.590 (1.587–1.694) | 2.197 (2.185–2.559) | won |
| `sort f300.txt \| head -3` | `Get-Content f300.txt \| Sort-Object \| Select-Object -First 3` | 0.600 (0.591–0.601) | 1.058 (1.041–1.188) | 2.460 (2.327–2.762) | 4.823 (4.734–5.124) | won |
| `cut -c1-6 f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Substring(0, 6)` | 0.537 (0.530–0.654) | 1.056 (1.049–1.273) | 1.023 (1.019–1.257) | 2.223 (2.176–2.308) | won |
| `cut -d' ' -f2 big.txt \| tail -1` | `Get-Content big.txt \| ForEach-Object { $_.Split(' ')[1] } \| Select-Object -Last 1` | 4.370 (4.319–4.480) | 31.633 (30.850–32.566) | 1773.716 (1508.394–2047.111) | 1192.938 (1175.340–1232.461) | won |
| `uniq f300.txt \| wc -l` | `(Get-Content f300.txt \| Get-Unique).Count` | 0.530 (0.523–0.566) | 1.045 (1.034–1.073) | 1.980 (1.974–2.014) | 4.142 (4.116–4.289) | won |
| `uniq big.txt \| tail -1` | `Get-Content big.txt \| Get-Unique \| Select-Object -Last 1` | 3.674 (3.644–3.722) | 30.755 (30.658–31.681) | 1623.240 (1560.160–1642.656) | 919.899 (897.380–928.309) | won |
| `tr a-z A-Z < f300.txt \| head -1` | `(Get-Content f300.txt -TotalCount 1).ToUpper()` | 0.500 (0.495–0.518) | 0.947 (0.928–0.972) | 1.018 (1.008–1.073) | 2.186 (2.141–2.362) | won |
| `find . -name '*.txt'` | `Get-ChildItem -Recurse -Filter *.txt -Name` | 0.404 (0.400–0.431) | 2.978 (2.928–3.064) | 2.182 (2.139–2.362) | 2.520 (2.501–2.527) | won |
| `awk 'BEGIN{}'` | `$null` | 0.351 (0.349–0.354) | 0.716 (0.711–0.742) | 0.570 (0.561–0.606) | 1.398 (1.385–1.409) | won |
| `awk 'END{print NR}' big.txt` | `(Get-Content big.txt).Count` | 12.521 (12.390–12.642) | 21.605 (21.488–21.633) | 780.904 (756.629–832.534) | 776.016 (706.129–841.865) | won |
| `awk '{print $2}' f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Split(' ')[1]` | 0.830 (0.810–0.850) | 1.165 (1.129–1.187) | 1.035 (1.020–1.085) | 2.203 (2.202–2.275) | won |
| `awk '{s += length($0)} END {print s}' big.txt` | `(Get-Content big.txt \| Measure-Object -Property Length -Sum).Sum` | 29.702 (29.570–30.035) | 51.526 (51.198–52.720) | 982.289 (802.017–1137.627) | 1491.498 (1479.030–1508.383) | won |

**How to read the table**
- **Times** are ms per call: lajush and fastsh over MCP, PowerShell over stdin with an end marker after each command. Each is the median of 7 rounds, with the fastest and slowest round in brackets. Each round's value is its median call.
- **Verdict:**
  - **won:** lajush's slowest round beats every other contender's fastest;
  - **lost:** lajush's fastest round is slower than some contender's slowest;
  - **undecided:** anything else.
- **Input files:** `f300.txt` holds 300 lines; `big.txt` holds 105,000 lines.
- **Shared runners vary.** Read the numbers as a comparison within this one run.

**No row is lost in this run:** lajush wins all 28, `find` and `awk` included. `true` measures the cost of a call itself: 0.282 ms here against fastsh v1.4.2's 0.348 ms, since lajush serves MCP on its own threads. This runner was slower than the one in the run before ([48409716759](https://github.com/UntaDotMy/lajush/actions/runs/48409716759), where `true` took 0.172 ms), for every contender alike.

## License

MIT
