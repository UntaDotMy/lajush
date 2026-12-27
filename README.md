<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="site/assets/logo/lockup-dark-transparent.svg">
  <source media="(prefers-color-scheme: light)" srcset="site/assets/logo/lockup-light.svg">
  <img alt="lajush" src="site/assets/logo/lockup-light.svg" width="258" height="77">
</picture>

### The bash shell built for AI agents

Fast, faithful to bash, and economical with tokens, on Windows and Linux.

<p>
  <a href="https://github.com/UntaDotMy/lajush/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/UntaDotMy/lajush?label=release"></a>
  <a href="https://github.com/UntaDotMy/lajush/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/UntaDotMy/lajush/actions/workflows/ci.yml/badge.svg?branch=dev"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/github/license/UntaDotMy/lajush"></a>
  <a href="CONTRIBUTORS.md"><img alt="3 contributors" src="https://img.shields.io/badge/contributors-3-blue"></a>
  <a href="https://ko-fi.com/untadotmy"><img alt="Support on Ko-fi" src="https://img.shields.io/badge/Ko--fi-Support-ff5e5b?logo=ko-fi&logoColor=white"></a>
</p>

[Install](#install) · [Usage](#usage) · [Performance](#performance) · [Compatibility](#compatibility) · [Security](#security) · [Documentation](#documentation) · [Changelog](CHANGELOG.md) · [Support](https://ko-fi.com/untadotmy)

</div>

lajush is a single native program that runs bash command lines for AI coding agents over the [Model Context Protocol](https://modelcontextprotocol.io). The shell, `grep`, `sed`, `awk`, `jq`, `find`, `tar` and the other everyday tools are built in, so agents get the same bash on every machine, with no Git Bash and no WSL to set up.

<div align="center">

![lajush run and run_batch in a terminal](docs/demo.svg)

[Watch the video](docs/media/lajush.mp4)

</div>

| 0.2 ms | 20 of 20 | 16,500 | 22 |
|:---:|:---:|:---:|:---:|
| per small command | fastest on Windows | reference answers checked | agent clients set up |

## Why lajush

- **Speed.** Built-in tools run inside a server that is already warm, so a small command costs no process start. In all 20 Windows workloads measured, lajush is faster than fastsh, Git Bash and PowerShell. Searches, sorts and archives use several processor cores.
- **Fidelity.** Behaviour is compared with bash and the original tools themselves: output, errors and exit status. Every change is checked against 16,500 recorded answers.
- **Fewer tokens.** Up to 30,000 bytes of output come back whole, routine lines are counted instead of repeated, and output the agent has already seen is not sent again.
- **Clean processes.** Background work ends with the session that started it, and no process is left behind, even when the server itself is killed.
- **Protection by default.** Recognised tokens, keys and passwords are redacted from replies, and every update is verified against its signed build provenance.
- **No maintenance.** Updates install in the background, a stopped core is replaced at the next call, and one command returns to the previous version.

## Install

One command installs lajush and configures every agent client it finds. It needs `curl`, which Windows includes, and no GitHub account.

| Platform | Architectures |
|---|---|
| Windows | x64, arm64 |
| Linux, any distribution | x86_64, aarch64 |

**Linux**

```sh
sh -c 'set -eu; b=${LAJUSH_BOOTSTRAP_BASE_URL:-https://github.com/UntaDotMy/lajush/releases/download/v0.0.13}; case "$b" in https://*|file://*) ;; *) echo "lajush installer: refusing non-HTTPS bootstrap URL: $b" >&2; exit 1;; esac; d=$(mktemp -d); trap "rm -rf \"$d\"" EXIT; dl(){ dl_t=$(date +%s); dl_s=0; dl_n=0; while [ "$dl_n" -lt 100 ]; do dl_n=$((dl_n+1)); dl_r=$((1800-($(date +%s)-dl_t))); [ "$dl_r" -le 0 ] && return 1; dl_b=0; [ -f "$2" ] && dl_b=$(wc -c < "$2"); if curl -fsSL --proto "=https,file" --proto-redir "=https" --tlsv1.2 --connect-timeout 30 --speed-limit 102400 --speed-time 10 --max-time "$dl_r" --continue-at - -o "$2" "$1"; then return 0; fi; dl_a=0; [ -f "$2" ] && dl_a=$(wc -c < "$2"); if [ "$dl_a" -gt "$dl_b" ]; then dl_s=0; else dl_s=$((dl_s+1)); [ "$dl_s" -ge 6 ] && return 1; fi; sleep 1; done; return 1; }; dl "$b/install.sh" "$d/install.sh"; dl "$b/SHA256SUMS" "$d/SHA256SUMS"; e=$(awk "\$2==\"install.sh\"||\$2==\"*install.sh\"{print tolower(\$1);c++} END{if(c!=1)exit 1}" "$d/SHA256SUMS") || { echo "lajush installer: SHA256SUMS does not list install.sh exactly once; nothing run" >&2; exit 1; }; a=$({ sha256sum "$d/install.sh" 2>/dev/null || shasum -a 256 "$d/install.sh"; } | awk "{print \$1}"); [ -n "$a" ] && [ "$a" = "$e" ] || { echo "lajush installer: SHA-256 mismatch for install.sh; nothing run" >&2; exit 1; }; m=${LAJUSH_MODE:-install}; if [ -n "${LAJUSH_BOOTSTRAP_BASE_URL:-}" ] && [ -z "${LAJUSH_RELEASE_BASE_URL:-}" ]; then LAJUSH_RELEASE_BASE_URL=$b; export LAJUSH_RELEASE_BASE_URL; fi; if [ "$m" = install ] && [ -z "${LAJUSH_VERSION:-}" ]; then LAJUSH_VERSION=v0.0.13; export LAJUSH_VERSION; fi; sh "$d/install.sh" "$m"'
```

**Windows** (PowerShell)

```powershell
& { $ErrorActionPreference='Stop'; $b=if($env:LAJUSH_BOOTSTRAP_BASE_URL){$env:LAJUSH_BOOTSTRAP_BASE_URL.TrimEnd('/')}else{'https://github.com/UntaDotMy/lajush/releases/download/v0.0.13'}; if($b -notmatch '^(https|file)://'){throw "lajush installer: refusing non-HTTPS bootstrap URL: $b"}; $m=if($env:LAJUSH_MODE){$env:LAJUSH_MODE}else{'install'}; $oldVersion=$env:LAJUSH_VERSION; $oldBase=$env:LAJUSH_RELEASE_BASE_URL; $d=Join-Path ([IO.Path]::GetTempPath()) ('lajush-bootstrap-'+[Guid]::NewGuid().ToString('N')); New-Item -ItemType Directory -Path $d|Out-Null; try{ function dl($f){ $dst=Join-Path $d $f; if($b -like 'file://*'){Copy-Item -LiteralPath (Join-Path ([Uri]$b).LocalPath $f) -Destination $dst; return}; $curl=Join-Path $env:SystemRoot 'System32\curl.exe'; if(-not (Test-Path -LiteralPath $curl -PathType Leaf)){throw "lajush installer: curl.exe is required (expected at $curl)"}; $t=Get-Date; $s=0; for($n=1; $n -le 100; $n++){ $r=1800-[int]((Get-Date)-$t).TotalSeconds; if($r -le 0){break}; $before=if(Test-Path -LiteralPath $dst){(Get-Item -LiteralPath $dst).Length}else{0}; & $curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 --connect-timeout 30 --speed-limit 102400 --speed-time 10 --max-time $r --continue-at - -o $dst "$b/$f"; if($LASTEXITCODE -eq 0){return}; $after=if(Test-Path -LiteralPath $dst){(Get-Item -LiteralPath $dst).Length}else{0}; if($after -gt $before){$s=0}else{$s++; if($s -ge 6){break}}; Start-Sleep -Seconds 1 }; throw "lajush installer: could not download $f (curl exit $LASTEXITCODE)" }; dl 'install.ps1'; dl 'SHA256SUMS'; $entries=@(Get-Content -LiteralPath (Join-Path $d 'SHA256SUMS')|Where-Object{$_ -match '^([0-9a-fA-F]{64})\s+\*?install\.ps1\s*$'}); if($entries.Count -ne 1){throw 'lajush installer: SHA256SUMS does not list install.ps1 exactly once; nothing run'}; $expected=($entries[0]-split '\s+')[0]; $actual=(Get-FileHash -LiteralPath (Join-Path $d 'install.ps1') -Algorithm SHA256).Hash; if($actual -ine $expected){throw 'lajush installer: SHA-256 mismatch for install.ps1; nothing run'}; if($env:LAJUSH_BOOTSTRAP_BASE_URL -and -not $env:LAJUSH_RELEASE_BASE_URL){$env:LAJUSH_RELEASE_BASE_URL=$b}; if($m -eq 'install' -and -not $env:LAJUSH_VERSION){$env:LAJUSH_VERSION='v0.0.13'}; & ([scriptblock]::Create((Get-Content -Raw -LiteralPath (Join-Path $d 'install.ps1')))) $m } finally{ $env:LAJUSH_VERSION=$oldVersion; $env:LAJUSH_RELEASE_BASE_URL=$oldBase; Remove-Item -LiteralPath $d -Recurse -Force -ErrorAction SilentlyContinue } }
```

Restart the agent clients afterwards. In Codex, also trust the lajush hook in `/hooks`.

Both commands download the installer and its `SHA256SUMS` from one published release, verify the checksum and run nothing if it does not match. The installer verifies the program in the same way and places it in `~/.local/bin` or `%LOCALAPPDATA%\lajush\bin`.

### Manage the installation

| Task | Command |
|---|---|
| Preview changes to the agent clients | `lajush install --dry-run` |
| Configure selected clients only | `lajush install codex cursor` |
| Update now | `lajush update` |
| Return to the previous version | `lajush update --rollback` |
| Remove lajush from the agent clients | `lajush uninstall` |
| Remove lajush completely | the install command, with `LAJUSH_MODE=uninstall` in front of it on Linux, or after `$env:LAJUSH_MODE='uninstall'` in PowerShell |

[Releases and updates](docs/releases.md) covers the installer's options: another version, another folder, or no changes to clients.

<details>
<summary><b>Have an AI agent install it</b></summary>

Paste this into the agent:

```text
Install lajush (https://github.com/UntaDotMy/lajush) on this computer:
1. Read https://api.github.com/repos/UntaDotMy/lajush/releases/latest for the newest release.
2. Download SHA256SUMS and the program for this system: lajush.exe (Windows x64), lajush-windows-arm64.exe (Windows arm64), lajush-linux-x86_64 or lajush-linux-aarch64.
3. Check the program's SHA-256 against SHA256SUMS. Stop if it does not match.
4. Move it to C:\tools\lajush\lajush.exe on Windows, or ~/.local/bin/lajush on Linux and make it executable. It stays there: install writes this path into every client.
5. Run it with `install --dry-run`, show me the output and wait for my OK.
6. Run it with `install`.
7. Tell me to restart my agent clients and, if Codex was changed, to trust the lajush hook in /hooks.
```

</details>

<details>
<summary><b>Install by hand</b></summary>

1. Download the program for the system and `SHA256SUMS` from the [latest release](https://github.com/UntaDotMy/lajush/releases/latest).

2. Verify and place the program.

   Linux, with `lajush-linux-aarch64` on that architecture; the first command must print `OK`:

   ```sh
   sha256sum -c --ignore-missing SHA256SUMS
   install -Dm755 lajush-linux-x86_64 ~/.local/bin/lajush
   ```

   Windows, with both files in a permanent folder whose path has no spaces, such as `C:\tools\lajush`; the command must print `True`:

   ```powershell
   (Get-FileHash lajush.exe -Algorithm SHA256).Hash -eq ((Get-Content SHA256SUMS | Select-String lajush.exe).Line -split " ")[0]
   ```

   On Windows arm64 the program is `lajush-windows-arm64.exe`: verify it under that name, then rename it to `lajush.exe`.

3. Close the agent clients, preview the changes, install, and start the clients again. `lajush` below stands for its full path, such as `C:\tools\lajush\lajush.exe`, unless its folder is on `PATH`.

   ```sh
   lajush install --dry-run
   lajush install
   ```

</details>

<details>
<summary><b>Build from source</b></summary>

Requires Rust 1.99.0 and a C compiler:

```sh
cargo build --release
```

</details>

## Usage

### With an agent

`lajush install` registers lajush as an MCP server, adds a rule that tells the agent to use it and, where the client supports hooks, directs the client's own shell tool to lajush. Other settings are left as they are, and `lajush uninstall` restores each file.

**Supported clients:** Amp · Antigravity · Claude Code · Claude Desktop · Cline · Codex · Copilot CLI · Cursor · Devin · Droid · Gemini CLI · Grok · Kilo Code · Kimi · Kiro · omp · opencode · pi · Qoder · Qwen Code · ZCode · Zed

The [client reference](docs/clients.md) lists what each one receives. Any other MCP client can start the server with `lajush mcp`.

Agents get two tools:

| Tool | Purpose | Parameters |
|---|---|---|
| `run` | Run one command line | `command`, `cwd`, `timeout_ms` |
| `run_batch` | Run several command lines side by side, in dependency order where needed | `commands`, `cwd`, `timeout_ms`, `after`, `fail_fast` |

Each command runs in a fresh shell. A reply holds standard output, standard error and the exit status. This is one `run_batch` call with three commands:

```text
[1] grep -rn 'TODO' src
src/main.rs:2:    // TODO: read the port from the environment
[exit 0]
[2] wc -l src/*.rs
  4 src/main.rs
  1 src/server.rs
  5 total
[exit 0]
[3] ls missing
[stderr]
ls: cannot access 'missing': No such file or directory
[exit 2]
[batch: 3 commands, 2 exited 0 · 3 ms]
```

### Replies that save tokens

| Output | What the agent receives |
|---|---|
| Up to 30,000 bytes | All of it |
| Longer | The first and last lines, a summary of the files, errors and warnings in between, and the command that prints the next part |
| Eight or more routine lines in a row, such as `test … ok` | The first line and a count; lines that name an error or a warning are always kept |
| The same as before | A short `[same output as …]` note |
| Slightly different from before | Only the lines that changed |
| Recognised tokens, keys and passwords | `[redacted]` |

Each of these can be turned off in the [configuration](docs/configuration.md). The [MCP reference](docs/mcp.md) has the exact rules, serving over HTTP, and sharing one core among several clients.

### From a terminal

```sh
lajush run 'grep -rn TODO src | wc -l'            # one command line, with its exit status
lajush run_batch 'cargo fmt --check' 'cargo test' # several side by side
lajush usage session.jsonl                        # tokens and tool calls of a Claude Code session
```

The [command-line reference](docs/cli.md) has every option and exit status. lajush can also [serve as `bash`](docs/bash-exe.md) for scripts and interactive work; installing it leaves the system's own `bash` and `sh` untouched.

## Performance

**Windows.** Median time in milliseconds on GitHub's `windows-latest` runner, 15 rounds:

| Work | lajush | fastsh 2.0.3 | Git Bash | PowerShell 7 | PowerShell 5.1 |
|---|---:|---:|---:|---:|---:|
| search a repository, few hits | **0.95** | 1.5 | 179 | 109 | 269 |
| find files by name | **2.0** | 12 | 89 | 11 | 26 |
| read part of a long file | **0.49** | 1.9 | 35 | 9.7 | 16 |
| most frequent path in a log | **31** | 91 | 114 | 204 | 397 |
| git status | **25** | 42 | 54 | 35 | 36 |
| a job left in the background | **14** | 155 | 5,042 | 143 | 96 |
| long output | **4.3** | 128 | 41 | 9,394 | 9,679 |
| ten commands at once | **221** | 604 | 2,459 | 2,057 | 2,060 |

<details>
<summary><b>All 20 Windows workloads</b></summary>

| Work | lajush | fastsh 2.0.3 | Git Bash | PowerShell 7 | PowerShell 5.1 |
|---|---:|---:|---:|---:|---:|
| search a repository, few hits | **0.95** | 1.5 | 179 | 109 | 269 |
| search a repository, count hits | **4.3** | 5.4 | 193 | 114 | 267 |
| files that hold a word | **1.2** | 2.1 | 182 | 105 | 263 |
| find files by name | **2.0** | 12 | 89 | 11 | 26 |
| list a folder | **0.67** | 1.9 | 51 | 2.1 | 3.0 |
| read part of a long file | **0.49** | 1.9 | 35 | 9.7 | 16 |
| read the end of a log | **0.45** | 1.3 | 34 | 2.3 | 3.2 |
| count errors in a log | **3.8** | 7.5 | 57 | 45 | 121 |
| most frequent path in a log | **31** | 91 | 114 | 204 | 397 |
| sum a column of a log | **30** | 113 | 105 | 275 | 390 |
| sort and count a log | **29** | 258 | 361 | 1,329 | 1,161 |
| compare two files | **0.64** | 1.8 | 50 | 35 | 42 |
| a loop in the shell | **1.2** | 3.5 | 45 | 2.1 | 3.2 |
| git status | **25** | 42 | 54 | 35 | 36 |
| git log | **19** | 36 | 47 | 29 | 30 |
| a job left in the background | **14** | 155 | 5,042 | 143 | 96 |
| long output | **4.3** | 128 | 41 | 9,394 | 9,679 |
| ten questions at once | **8.3** | 19 | 918 | 444 | 1,063 |
| ten commands at once | **221** | 604 | 2,459 | 2,057 | 2,060 |
| a new server's first search | **34** | 83 | 194 | 529 | 570 |

</details>

**Linux.** Median time in milliseconds of a running lajush server and of `bash -c` with the native programs:

| | lajush | native |
|---|---:|---:|
| `grep -rn needle src` | **3.5** | 12 |
| `find /usr/share -name '*.txt'` | **7.7** | 23 |
| `sort -n`, 400,000 lines | **19** | 59 |
| `awk '{c[$7]++}'`, 200,000 lines | **23** | 38 |
| `jq -c .`, 1.2 MB | **12** | 42 |
| `gzip -c`, 16 MB | **67** | 240 |
| `xargs -n1 basename`, 1,000 names | **5.7** | 1,005 |
| 500 jobs with `&` and `wait` | **26** | 48 |

<details>
<summary><b>All 17 Linux commands</b></summary>

| | lajush | native |
|---|---:|---:|
| `grep -rn needle src` | **3.5** | 12 |
| `grep -rn TODO src` | **3.9** | 11 |
| `find /usr/share -name '*.txt'` | **7.7** | 23 |
| `du -sh /usr/lib` | **5.5** | 17 |
| `wc -l src/*/*` | **8.1** | 18 |
| `sort -n`, 400,000 lines | **19** | 59 |
| `awk '{c[$7]++}'`, 200,000 lines | **23** | 38 |
| `sed 's/GET/PUT/'`, 200,000 lines | **12** | 84 |
| `cut -d' ' -f7 \| sort \| uniq -c` | **27** | 65 |
| `jq -c .`, 1.2 MB | **12** | 42 |
| `gzip -c`, 16 MB | **67** | 240 |
| `tar czf`, 2,000 files | **143** | 504 |
| a loop of 200,000 steps | **72** | 330 |
| `while read`, 20,000 lines | **62** | 269 |
| `xargs -n1 basename`, 1,000 names | **5.7** | 1,005 |
| 200 `$(expr …)` | **13** | 253 |
| 500 jobs with `&` and `wait` | **26** | 48 |

</details>

Windows was measured with v0.0.11 on 25 December 2026, Linux with v0.0.13 a day later. The [benchmark report](docs/benchmark.md) has the method, the spread and every row. [`tools/bench_rivals.py`](tools/bench_rivals.py) repeats the comparison on any machine.

## Compatibility

Agents act on what a command prints, so every change is tested against the originals on Windows and Linux, x64 and arm64.

| Reference | Recorded answers | Scope |
|---|---:|---|
| bash 5.2.21 | 9,576 scripts | The shell language, chosen for the cases where shells differ; 97.6 % match exactly, and CI rejects any regression |
| GNU and other tools | 6,924 commands | 72 tools, compared with coreutils 9.12, grep 3.12, sed 4.10, gawk 5.4.2, findutils 4.11.0, diffutils 3.12, patch 2.8.1, jq 1.7.1, ripgrep 16.0.0 and fd 10.5.2 |

CI also enforces budgets for speed, program size and memory, and ends with a run of 20,000 commands that must leave no process behind. [The shell engine](docs/engine.md), [Commands](docs/commands.md) and [File tools](docs/file-tools.md) describe the behaviour in full.

## Security

- **Verified updates.** From v0.0.11 on, each release carries `lajush.sigstore.json`, the signed build provenance of its files. `lajush update` refuses a program that this repository's release workflow did not build.
- **Redaction.** Recognised credentials are removed from output before it reaches the agent.
- **Contained archives.** The built-in `patch`, `tar` and `unzip` write nothing outside their working folder.
- **Local by default.** The server speaks over standard input and output. HTTP is optional, limited to the loopback address and protected by a token.

Commands run with the permissions of the user who starts them; the [security model](docs/security.md) describes the trust boundary. Vulnerabilities are reported through the [security policy](SECURITY.md).

An installed lajush verifies any file of a release:

```sh
lajush verify lajush.sigstore.json <file>...
```

The GitHub CLI, signed in, does the same without lajush:

```sh
gh attestation verify <file> -R UntaDotMy/lajush --signer-workflow UntaDotMy/lajush/.github/workflows/release.yml
```

## Documentation

| Topic | Pages |
|---|---|
| Reference | [Command line](docs/cli.md) · [MCP](docs/mcp.md) · [Configuration](docs/configuration.md) · [Agent clients](docs/clients.md) |
| Behaviour | [Commands](docs/commands.md) · [File tools](docs/file-tools.md) · [Shell engine](docs/engine.md) · [lajush as `bash`](docs/bash-exe.md) |
| Design | [Architecture](docs/architecture.md) · [Security model](docs/security.md) · [Releases and updates](docs/releases.md) |
| Measurements | [Benchmark](docs/benchmark.md) · [Comparison with fastsh](docs/fastsh-comparison.md) |
| Help | [Troubleshooting](docs/troubleshooting.md) · [Issues](https://github.com/UntaDotMy/lajush/issues) |

## Contributing

Bug reports and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) describes the process, the build and the tests.

<table>
  <tr>
    <td align="center"><a href="https://github.com/UntaDotMy"><img src="https://avatars.githubusercontent.com/u/42847931?s=192" width="96" height="96" alt=""><br><b>UntaDotMy</b></a><br><sub>Owner and maintainer</sub></td>
    <td align="center"><a href="https://github.com/Qwertyysl"><img src="https://avatars.githubusercontent.com/u/60127160?s=192" width="96" height="96" alt=""><br><b>Qwertyysl</b></a><br><sub>Pull requests</sub></td>
    <td align="center"><a href="https://github.com/Guipini"><img src="https://avatars.githubusercontent.com/u/33492640?s=192" width="96" height="96" alt=""><br><b>Guipini</b></a><br><sub>Windows fixes and reports</sub></td>
  </tr>
</table>

[CONTRIBUTORS.md](CONTRIBUTORS.md) lists each contribution. A confirmed issue report counts as much as a merged pull request.

## License

[MIT](LICENSE). The shell engine in `vendor/brush` is based on [brush](https://github.com/reubeno/brush), also under the [MIT license](vendor/brush/LICENSE).
