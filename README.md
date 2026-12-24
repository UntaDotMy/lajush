<picture>
  <source media="(prefers-color-scheme: dark)" srcset="site/assets/logo/lockup-dark-transparent.svg">
  <source media="(prefers-color-scheme: light)" srcset="site/assets/logo/lockup-light.svg">
  <img alt="lajush" src="site/assets/logo/lockup-light.svg" width="215" height="64">
</picture>

<p>
  <a href="https://github.com/UntaDotMy/lajush/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/UntaDotMy/lajush?label=release"></a>
  <a href="https://github.com/UntaDotMy/lajush/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/UntaDotMy/lajush/actions/workflows/ci.yml/badge.svg?branch=dev"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/github/license/UntaDotMy/lajush"></a>
  <a href="CONTRIBUTORS.md"><img alt="3 contributors" src="https://img.shields.io/badge/contributors-3-blue"></a>
</p>

**A fast command runner for AI agents.** One native program runs bash command lines for Claude Code, Codex, Cursor and other agents, on Windows and Linux. It needs no Git Bash and no WSL, starts no process for the usual tools, and gives the agent only what it can use.

- **Fast.** The shell stays warm inside the server, and `grep`, `sed`, `awk`, `jq`, `find`, `tar` and some ninety more tools run in it.
- **Exact.** Answers are checked in CI against recordings of bash 5.2 and the GNU tools themselves: [how](#how-it-is-checked).
- **Sparing with tokens.** An output comes back whole when it is useful, repeated lines and repeated answers do not, and secrets are redacted.
- **Tidy.** Two MCP tools, one file, no runtime to install, and no processes left behind.

![lajush run and run_batch in a terminal](docs/demo.svg)

[Install](#install) · [Use](#use) · [Speed](#speed) · [How it is checked](#how-it-is-checked) · [Limits](#known-limitations) · [Documentation](docs/index.md) · [Changelog](CHANGELOG.md)

## Install

Windows (x64, arm64) and Linux (x86_64, aarch64, glibc 2.35 or newer). macOS is not supported. Installing and updating need no GitHub account, no sign-in and no GitHub CLI.

Linux:

```
sh -c 'set -eu; b=${LAJUSH_BOOTSTRAP_BASE_URL:-https://github.com/UntaDotMy/lajush/releases/download/v0.0.10}; case "$b" in https://*|file://*) ;; *) echo "lajush installer: refusing non-HTTPS bootstrap URL: $b" >&2; exit 1;; esac; d=$(mktemp -d); trap "rm -rf \"$d\"" EXIT; dl(){ dl_t=$(date +%s); dl_s=0; dl_n=0; while [ "$dl_n" -lt 100 ]; do dl_n=$((dl_n+1)); dl_r=$((1800-($(date +%s)-dl_t))); [ "$dl_r" -le 0 ] && return 1; dl_b=0; [ -f "$2" ] && dl_b=$(wc -c < "$2"); if curl -fsSL --proto "=https,file" --proto-redir "=https" --tlsv1.2 --connect-timeout 30 --speed-limit 102400 --speed-time 10 --max-time "$dl_r" --continue-at - -o "$2" "$1"; then return 0; fi; dl_a=0; [ -f "$2" ] && dl_a=$(wc -c < "$2"); if [ "$dl_a" -gt "$dl_b" ]; then dl_s=0; else dl_s=$((dl_s+1)); [ "$dl_s" -ge 6 ] && return 1; fi; sleep 1; done; return 1; }; dl "$b/install.sh" "$d/install.sh"; dl "$b/SHA256SUMS" "$d/SHA256SUMS"; e=$(awk "\$2==\"install.sh\"||\$2==\"*install.sh\"{print tolower(\$1);c++} END{if(c!=1)exit 1}" "$d/SHA256SUMS") || { echo "lajush installer: SHA256SUMS does not list install.sh exactly once; nothing run" >&2; exit 1; }; a=$({ sha256sum "$d/install.sh" 2>/dev/null || shasum -a 256 "$d/install.sh"; } | awk "{print \$1}"); [ -n "$a" ] && [ "$a" = "$e" ] || { echo "lajush installer: SHA-256 mismatch for install.sh; nothing run" >&2; exit 1; }; m=${LAJUSH_MODE:-install}; if [ -n "${LAJUSH_BOOTSTRAP_BASE_URL:-}" ] && [ -z "${LAJUSH_RELEASE_BASE_URL:-}" ]; then LAJUSH_RELEASE_BASE_URL=$b; export LAJUSH_RELEASE_BASE_URL; fi; if [ "$m" = install ] && [ -z "${LAJUSH_VERSION:-}" ]; then LAJUSH_VERSION=v0.0.10; export LAJUSH_VERSION; fi; sh "$d/install.sh" "$m"'
```

Windows (PowerShell):

```
& { $ErrorActionPreference='Stop'; $b=if($env:LAJUSH_BOOTSTRAP_BASE_URL){$env:LAJUSH_BOOTSTRAP_BASE_URL.TrimEnd('/')}else{'https://github.com/UntaDotMy/lajush/releases/download/v0.0.10'}; if($b -notmatch '^(https|file)://'){throw "lajush installer: refusing non-HTTPS bootstrap URL: $b"}; $m=if($env:LAJUSH_MODE){$env:LAJUSH_MODE}else{'install'}; $oldVersion=$env:LAJUSH_VERSION; $oldBase=$env:LAJUSH_RELEASE_BASE_URL; $d=Join-Path ([IO.Path]::GetTempPath()) ('lajush-bootstrap-'+[Guid]::NewGuid().ToString('N')); New-Item -ItemType Directory -Path $d|Out-Null; try{ function dl($f){ $dst=Join-Path $d $f; if($b -like 'file://*'){Copy-Item -LiteralPath (Join-Path ([Uri]$b).LocalPath $f) -Destination $dst; return}; $curl=Join-Path $env:SystemRoot 'System32\curl.exe'; if(-not (Test-Path -LiteralPath $curl -PathType Leaf)){throw "lajush installer: curl.exe is required (expected at $curl)"}; $t=Get-Date; $s=0; for($n=1; $n -le 100; $n++){ $r=1800-[int]((Get-Date)-$t).TotalSeconds; if($r -le 0){break}; $before=if(Test-Path -LiteralPath $dst){(Get-Item -LiteralPath $dst).Length}else{0}; & $curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 --connect-timeout 30 --speed-limit 102400 --speed-time 10 --max-time $r --continue-at - -o $dst "$b/$f"; if($LASTEXITCODE -eq 0){return}; $after=if(Test-Path -LiteralPath $dst){(Get-Item -LiteralPath $dst).Length}else{0}; if($after -gt $before){$s=0}else{$s++; if($s -ge 6){break}}; Start-Sleep -Seconds 1 }; throw "lajush installer: could not download $f (curl exit $LASTEXITCODE)" }; dl 'install.ps1'; dl 'SHA256SUMS'; $entries=@(Get-Content -LiteralPath (Join-Path $d 'SHA256SUMS')|Where-Object{$_ -match '^([0-9a-fA-F]{64})\s+\*?install\.ps1\s*$'}); if($entries.Count -ne 1){throw 'lajush installer: SHA256SUMS does not list install.ps1 exactly once; nothing run'}; $expected=($entries[0]-split '\s+')[0]; $actual=(Get-FileHash -LiteralPath (Join-Path $d 'install.ps1') -Algorithm SHA256).Hash; if($actual -ine $expected){throw 'lajush installer: SHA-256 mismatch for install.ps1; nothing run'}; if($env:LAJUSH_BOOTSTRAP_BASE_URL -and -not $env:LAJUSH_RELEASE_BASE_URL){$env:LAJUSH_RELEASE_BASE_URL=$b}; if($m -eq 'install' -and -not $env:LAJUSH_VERSION){$env:LAJUSH_VERSION='v0.0.10'}; & ([scriptblock]::Create((Get-Content -Raw -LiteralPath (Join-Path $d 'install.ps1')))) $m } finally{ $env:LAJUSH_VERSION=$oldVersion; $env:LAJUSH_RELEASE_BASE_URL=$oldBase; Remove-Item -LiteralPath $d -Recurse -Force -ErrorAction SilentlyContinue } }
```

Each line fetches the installer and `SHA256SUMS` of one published release, checks the one against the other and runs nothing if they do not match. The installer checks the program in the same way, puts it in `~/.local/bin` or `%LOCALAPPDATA%\lajush\bin`, and adds lajush to the agent clients it finds. Restart them afterwards.

| To | On Linux and Windows |
|---|---|
| see first what would change | `lajush install --dry-run` |
| update | `lajush update` (also done by itself in the background) |
| go back to the version before | `lajush update --rollback` |
| take it out of the clients | `lajush uninstall` |
| remove it altogether | the line above with `LAJUSH_MODE=uninstall` before it (PowerShell: `$env:LAJUSH_MODE='uninstall'` first) |

Both lines name v0.0.10, the newest published release when this was written. It has programs for x64 only; `lajush update` then brings the newest version.

[Releases and updates](docs/releases.md) has the variables of the installer (another version, another folder, no changes to clients) and what is checked at each step.

### Let your AI agent install it

Paste this into your agent (Claude Code, Codex, Cursor, …):

```text
Install lajush (https://github.com/UntaDotMy/lajush) on this Windows PC:
1. Find the newest release: the first entry of https://api.github.com/repos/UntaDotMy/lajush/releases (prereleases count).
2. Download its lajush.exe and SHA256SUMS into C:\tools\lajush (make the folder). lajush stays there: install writes this path into every client.
3. Check lajush.exe's SHA-256 against SHA256SUMS. Stop if it does not match.
4. Run `C:\tools\lajush\lajush.exe install --dry-run`, show me its output, and wait for my OK. Warn me that other open agent sessions lose their own shell tool until they are restarted.
5. Run `C:\tools\lajush\lajush.exe install` as your last shell command: after it, your own shell tool may be denied. Do not work around that.
6. Tell me to restart my agent clients, and, if Codex was changed, to trust the lajush hook in /hooks.
```

### By hand

1. Close your agent clients.
2. Download `lajush.exe` and `SHA256SUMS` from the [releases page](https://github.com/UntaDotMy/lajush/releases) into a folder it will stay in, with no spaces in its path, such as `C:\tools\lajush`.
3. Check it. In PowerShell in that folder, this prints `True`:
   ```
   (Get-FileHash lajush.exe -Algorithm SHA256).Hash -eq ((Get-Content SHA256SUMS | Select-String lajush.exe).Line -split " ")[0]
   ```
4. Install, after a dry run that shows what would change:
   ```
   C:\tools\lajush\lajush.exe install --dry-run
   C:\tools\lajush\lajush.exe install
   ```
5. Start the clients again. In Codex, trust the lajush hook in `/hooks`.

On Linux, manual installation follows the same pattern: download the
program for the machine's architecture (`lajush-linux-x86_64` or
`lajush-linux-aarch64`; glibc 2.35 or newer) and `SHA256SUMS` from the
release, verify the binary with `sha256sum -c --ignore-missing SHA256SUMS`
and confirm its `OK` line, place it in a stable directory on `PATH` as
`lajush`, make it executable, then run `lajush install --dry-run` before
`lajush install`. On Windows arm64 the manual program is
`lajush-windows-arm64.exe`, kept in its folder as `lajush.exe`.

Install adds lajush as an MCP server to every agent client it finds ([the list](docs/clients.md)), with a rule telling agents to use it and, where the client takes one, a hook that turns the client's own shell off, in every project. `lajush.exe uninstall` gives each file back as it was. [Agent clients](docs/clients.md) has the details, ZCode's hook switch included.

### Where a release comes from

From v0.0.11 on, every release carries `lajush.sigstore.json`, the signed build provenance of all its files. `lajush update` checks it by itself and refuses a program that this repository's release workflow did not build. An installed lajush checks any file of a release with `lajush verify lajush.sigstore.json <file>...`; with the GitHub CLI, signed in, it goes without lajush:

```sh
gh attestation verify <file> -R UntaDotMy/lajush --signer-workflow UntaDotMy/lajush/.github/workflows/release.yml
```

The installer scripts check `SHA256SUMS` only.

## Use

### From an agent

A client starts lajush as `lajush mcp`; `lajush install` sets that up. Each command gets a fresh shell, so `cd` and variables do not carry over to the next call.

| Tool | Takes | Gives |
|---|---|---|
| `run` | `command`, and if needed `cwd` and `timeout_ms` (120 seconds by default) | stdout, then stderr after a `[stderr]` line, then a status line such as `[exit 0 · 12 ms]` |
| `run_batch` | `commands`, run side by side, and if needed `cwd`, `timeout_ms`, `fail_fast` and `after` (which earlier commands each one waits for) | each command's part in the order given, then a `[batch: …]` summary |

What keeps a reply short, and still enough to go on with:

- **Up to 30,000 bytes come back whole**, so the agent need not ask again. A longer output comes back as its first and last lines, a summary of the files, errors and warnings between them, and the command that prints the next part.
- **Routine lines are counted.** Eight or more lines in a row such as `test … ok` become the first of them and a count. A line that names an error or a warning never does.
- **What the agent has seen is not sent again.** The same command with the same result gives a `[same output as …]` note, and with a slightly different one only the lines that changed.
- **Secrets are redacted.** What looks like a token, a key or a password comes back as `[redacted]`.

[Configuration](docs/configuration.md) turns each of them off, and the [MCP reference](docs/mcp.md) has the rules in full, with serving over HTTP and one core for several clients.

### From a terminal

```
lajush run [option]... <command>          run one bash command line and exit with its status
lajush run_batch [option]... <command>... run several side by side; report each
lajush mcp                                serve MCP on stdin/stdout
lajush install | uninstall [--dry-run] [client...]
lajush update [--rollback]
lajush verify <attestation> <file>...     check that a release's files were built here
lajush usage <transcript.jsonl>...        count a Claude Code session's tokens and calls
```

The program is a `bash` too: under that name it takes `-c`, a script or standard input ([bash.exe](docs/bash-exe.md)). The [command-line reference](docs/cli.md) has every option and exit status.

### From source

`cargo build --release`, with Rust 1.99.0 and a C compiler.

## Speed

lajush answers a small call through its server in well under a millisecond, for nothing has to be started. Measured on GitHub's Windows runner with the same work given to each, in milliseconds (median; less is better):

| Work | lajush | fastsh 2.0.3 | Git Bash |
|---|---:|---:|---:|
| search a repository, few hits | 36 | **1.8** | 275 |
| search a repository, count hits | 37 | **6.8** | 290 |
| files that hold a word | 35 | **2.6** | 280 |
| find files by name | 21 | **16** | 128 |
| list a folder | **1.1** | 2.4 | 65 |
| read part of a long file | **0.8** | 2.2 | 44 |
| read the end of a log | **0.6** | 1.6 | 42 |
| count errors in a log | **3.7** | 8.0 | 70 |
| most frequent path in a log | **36** | 114 | 148 |
| sum a column of a log | **35** | 143 | 135 |
| sort and count a log | **46** | 294 | 424 |
| compare two files | **0.9** | 2.0 | 64 |
| a loop in the shell | 5.0 | **4.5** | 59 |
| git status | **45** | 54 | 69 |
| git log | **42** | 49 | 60 |
| a job left in the background | **103** | 159 | 5,053 |
| long output | **8.7** | 177 | 52 |
| ten commands at once | **236** | 604 | 2,584 |
| a new server's first search | **46** | 91 | 272 |

A search that changes nothing is not all that counts. After another program had written to a file, lajush and Git Bash gave the new answer every time; fastsh 2.0.3 gave the old one, 5 times of 5, where the program still held the file open. `tools/bench_rivals.py` repeats the run, and CI does so for every pull request.

On Linux, against the native programs over 2,000 files (best time, milliseconds):

| | lajush 0.0.11 | lajush 0.0.10 | native |
|---|---:|---:|---:|
| `grep -rn needle src` | 10 | 20 | 32 |
| `grep -rn TODO src` (3,463 hits) | 12 | 37 | 19 |
| `wc -l src/*/*` | 21 | 50 | 32 |
| `du -sh /usr/lib` | 17 | 51 | 29 |
| `sort -n`, 400,000 lines | 93 | 547 | 155 |
| `awk '{c[$2]++}'`, 10 MB | 40 | 101 | 48 (mawk) |
| `find /usr/share -name '*.txt'` | 27 | 66 | 33 |

Not everything is faster there: a new `lajush run` takes 1 to 2 ms more to start than `bash -c`, and `cat`, `tar` and the checksums over large files take longer than the native ones. [The benchmark](docs/benchmark.md) has the method and all rows, those lost too.

## How it is checked

Being fast is worth nothing if an agent acts on a wrong answer. Every change runs through:

- **bash's own answers.** 6,849 scripts with what bash 5.2.21 prints and returns; 96.2 % are answered alike, and the others are listed one by one in `tests/shell/bash.json`. They were chosen to find differences, so the share says nothing of everyday commands. [The shell engine](docs/engine.md) says what differs.
- **The GNU tools' own answers.** 6,247 questions to 61 tools (coreutils 9.12, grep 3.12, sed 4.10, gawk 5.4.2, findutils 4.11.0, diffutils 3.12, patch 2.8.1, jq 1.7.1, ripgrep 16.0.0, fd 10.5.2), recorded from the originals and asked again on each system.
- **Four systems.** Windows and Linux, x64 and arm64, with warnings refused, a soak of 20,000 commands, and gates for speed, program size and memory.

## Known limitations

- **One process.** Commands run inside the server. What crashes that process or kills it from outside (`taskkill /F`, `/bin/kill -9`) ends the session and the calls beside it. `LAJUSH_FORCE_WORKER=1` gives `lajush run` a process of its own.
- **Daemons.** The programs a command starts end with it or with the server. One that detaches itself (`setsid -f`) can outlive a server that is killed with `KILL`.
- **Shell tasks.** At most 1,024 run at once in one shell (`LAJUSH_MAX_SHELL_TASKS`). One more is refused with a message, not queued.
- **Not quite bash.** `bash -i`, `-r` and the debugger are refused, and some rare forms answer otherwise: [what differs](docs/engine.md#what-differs-from-bash), and [the gaps of the tools](docs/file-tools.md#known-gaps).
- **Colours.** `ls` prints none.

## Documentation

| | |
|---|---|
| Using it | [Command line](docs/cli.md) · [MCP](docs/mcp.md) · [Configuration](docs/configuration.md) · [Agent clients](docs/clients.md) · [Troubleshooting](docs/troubleshooting.md) |
| What it runs | [Commands](docs/commands.md) · [File tools](docs/file-tools.md) · [The shell engine](docs/engine.md) · [bash.exe](docs/bash-exe.md) |
| How it works | [Architecture](docs/architecture.md) · [Security model](docs/security.md) · [Releases and updates](docs/releases.md) |
| Measurements | [Benchmark](docs/benchmark.md) · [Against fastsh](docs/fastsh-comparison.md) |

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) and the [standard for code comments and documentation](docs/code-comment-standard.md).

### Contributors

<table>
  <tr>
    <td align="center"><a href="https://github.com/UntaDotMy"><img src="https://avatars.githubusercontent.com/u/42847931?s=192" width="96" height="96" alt=""><br><b>UntaDotMy</b></a><br><sub>Owner and maintainer</sub></td>
    <td align="center"><a href="https://github.com/Qwertyysl"><img src="https://avatars.githubusercontent.com/u/60127160?s=192" width="96" height="96" alt=""><br><b>Qwertyysl</b></a><br><sub>Pull requests</sub></td>
    <td align="center"><a href="https://github.com/Guipini"><img src="https://avatars.githubusercontent.com/u/33492640?s=192" width="96" height="96" alt=""><br><b>Guipini</b></a><br><sub>Windows fixes and reports</sub></td>
  </tr>
</table>

[CONTRIBUTORS.md](CONTRIBUTORS.md) says what each did. An issue that proves right counts as much as a merged pull request.

## License

MIT. The shell engine in `vendor/brush` grew out of [brush](https://github.com/reubeno/brush) (MIT); its licence stands beside it.
