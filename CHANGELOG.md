# Changelog

All notable changes to lajush are recorded here. Release notes in
`release-notes/` carry the full evidence and limitations for each
published version.

## Unreleased

## 0.0.13 — 2026-12-26

[The release notes](release-notes/v0.0.13.md) have more on each.

- **A command that reads what a program beside it writes no longer hangs in the
  server.** `cat <(git log)`, `diff <(…) <(…)`, `sort <(…)`, `source <(…)`, `cat` on
  a coprocess or on a named pipe that a job writes to, and the last part of a
  pipeline under `lastpipe` waited until the call timed out, where the writer was a
  program or slept and the reader one of lajush's own commands; so did one that
  writes to `>(…)` where a program ends without reading all. The shell's thread
  was busy with the pipe and could not see the program end, which closes it. A
  second thread now sees to that while the shell is busy and work beside it waits.
  Reads that did end took up to 20 ms too long: `mapfile < <(…)`,
  `while read … < <(…)`. The same is mended in the shells that `awk` and `sed`
  start. `lajush run` was not affected.
- **Every character of a command given to the server is itself.** Of the 128
  characters from U+10FE80 to U+10FEFF each came out as one byte that is no text.

## 0.0.12 — 2026-12-26

[The release notes](release-notes/v0.0.12.md) have more on each.

- **Linux, a command run in a worker process** (`LAJUSH_FORCE_WORKER=1`): one that
  asked for `$BASHPID` in a pipeline or subshell was now and then, on a busy
  machine, said to have left background work running. The process that had stood
  for the subshell was on its way out, and is now waited for.
- **Your own `bash` and `sh` stay yours.** Installing or updating lajush no longer
  puts programs named `bash` and `sh` beside it on `PATH`, where they could stand
  in front of the system's. Agents need none: in lajush both names are lajush
  itself. Who wants lajush as their shell asks for it with one line
  ([As `bash.exe`](docs/bash-exe.md)). Those that an earlier version put there
  stay, as a tool may be set to use them; `rm ~/.local/bin/bash ~/.local/bin/sh`
  takes them away (Windows: `bash.exe` and `sh.exe` in `%LOCALAPPDATA%\lajush\bin`).
- **No session is left without a shell.** `lajush install` took the client's own
  shell from sessions that were already open, while lajush's tools came only once
  they were restarted. Now lajush's hook denies that shell only in a client that a
  lajush server runs for, and Claude Code's `permissions.deny` is filled in only
  once the sessions that were open at install have ended. Where a client has
  only the hook, its own shell is also there again when the server is turned off
  or fails. Claude Code, Qwen Code and Gemini CLI have it out of their tool list
  for as long as lajush is installed; `lajush uninstall` gives it back.
- **A symbolic link named `bash` or `sh`** to an installed lajush runs as that
  shell. It printed lajush's own usage.

## 0.0.11 — 2026-12-26

In short, against v0.0.10. [The release notes](release-notes/v0.0.11.md) have
the numbers.

- **Right answers.** The shell is held against 9,576 recorded answers of bash, and
  72 tools against 6,924 of GNU's and others' own. `awk`, `cp`, `date`, `df`,
  `diff`, `du`, `fd`, `jq`, `mv`, `patch`, `rg`, `xargs` and 19 tools for text and
  bytes are lajush's own now, in place of bundled copies.
- **Whole answers.** An output of up to 30,000 bytes comes back whole, not cut at
  4096, so an agent need not ask again. What repeats is counted or said once.
- **Speed.** Searches use several threads. `sort`, `jq`, `awk`, `find`, `du` and
  commands over many files take a half or less of the time.
- **A steady server.** One that dies is replaced at the next call. Busy commands
  stop at their time limit, deep recursion no longer ends the server, memory goes
  back once a command has freed it, and no processes are left, however it ends.
- **Safer.** Secrets in output are redacted, `lajush update` checks where a release
  was built, and archives and patches cannot write outside their folder.
- **More places.** 22 agent clients, 11 of them new, and programs for arm64.
  Installing and updating need no account and no GitHub CLI.

### Added

- A core that dies, be it killed or crashed, no longer takes the MCP session
  along. The relay answers the calls that were running with an error that says
  so, ends every program they had started, and starts a new core for the next
  call. With `LAJUSH_SHARED=on` this holds for every client of the core.
- `bash -i`, `bash -l` and `bash -r` (also `--rcfile`, `--norc`, `--noprofile`
  and `--restricted`). An interactive shell has its startup file,
  prompts, aliases, history, Ctrl-C that ends the command and not the shell, and
  word of ended jobs; a login shell reads the profiles and `~/.bash_logout`; a
  restricted one refuses what bash's refuses. Up to now `-i` and `-r` were
  refused, and `-l` read nothing.
- `ls --color` and `--hyperlink`, with `LS_COLORS` as GNU coreutils 9.12 reads
  it, and `fd --color` and `--hyperlink` as in fd 10.5.2. On a terminal `ls`
  writes columns and quotes names, as GNU's does.
- Up to 8,192 background jobs run at once in one shell, and
  `LAJUSH_MAX_SHELL_TASKS` allows 32,768. Starting one takes as long with
  thousands beside it as with none, and thousands that wait for input leave
  the processor alone.
- `CONTRIBUTORS.md`, linked from the README, lists everyone whose pull
  request was merged or whose issue proved right. The README shows their
  pictures and their number in a badge.
- `lajush install` sets up eleven more clients, 22 in all: Gemini CLI
  (`gemini`), Qwen Code (`qwen`), GitHub Copilot CLI (`copilot-cli`),
  Droid (`droid`), Kiro (`kiro`), Qoder (`qoder`), Kilo Code (`kilo`),
  Kimi Code (`kimi`), Cline CLI (`cline`), Amp (`amp`) and Zed (`zed`).
  Each gets the server and the rule in the files its own documentation
  names, and the first six a hook that denies their own shell tool.
  Gemini CLI, Qwen Code and Copilot CLI were run from the files install
  wrote: none ran its own shell, and each ran `run`.
  `docs/clients.md` lists every file.
- The shell tool of `gemini` and `qwen` is also taken out of the tool
  list, as it already was for claude-code: by a rule in
  `~/.gemini/policies/lajush.toml`, and by `tools.disabled`. In Qwen Code each model
  request is 5 KB smaller for it (40,663 to 35,521 bytes).
- `/dev/zero`, `/dev/random` and `/dev/urandom` work on Windows for the
  commands that run inside lajush, such as `head -c 32 /dev/urandom | xxd -p`.
- The built-in `jq` and `yq` run on lajush's own jq, written for it, in
  place of the jaq crates. It answers as jq 1.7.1 does, to the byte, with
  the same messages and exit statuses: every CI run replays 557 answers
  recorded from the official build of 1.7.1, and where jq 1.8 mended
  1.7.1, lajush follows 1.8.1. `docs/commands.md` names those places and
  the known gaps. New with it:
  - all functions of both versions;
  - modules: `import`, `include`, `-L`, `~/.jq` and `modulemeta`;
  - `--stream`, and `--stream-errors` with and without `--seq`;
  - input is read as the filter asks for it and output leaves as it is
    made, so `yes 1 | jq . | head -n 2` ends, and a large file is not held
    in memory (142 MB of JSON lines: 12 MiB, it was 3.1 GiB);
  - about twice as fast as native jq 1.8.1 on files of a few megabytes;
    `docs/benchmark.md` has the method, and `tools/bench_jq.py` repeats it;
  - `-e`, `halt` and `halt_error` give jq's exit statuses, an output that
    cannot be written is an error with status 2, and a reader that leaves
    ends jq quietly;
  - JSON or a filter that nests very deep is jq's error, or works; it
    ended the whole shell process before;
  - `yq` reads merge keys (`<<`), tags and YAML 1.2 numbers, gives the
    documents before a broken one, and refuses aliases that blow up.
- The built-in `jq --seq --stream-errors` reads its input as stream values
  (`[path, leaf]`, `[path]` and `[error, path]`), with a parse error as an
  input of the filter instead of an `ignoring parse error` warning, and
  jq's texts, places and paths for damaged input.
- The built-in `rg --colors` names what is wrong with a spec (output
  type, spec type, style, colour name, ansi256 number or RGB triple)
  as ripgrep does, instead of one format message for all of them. The
  GNU differential test in CI now uses ripgrep 14.1.0, so its `rg` cases
  are compared there and no longer skipped.

- The built-in `jq --seq` now follows jq inside strings: a lone low
  surrogate escape and a byte sequence that is not UTF-8 are read as
  U+FFFD, with jq's replacement boundaries (one replacement for a
  complete but invalid sequence, and a sequence cut short by the end
  of the string replaced whole). Previously both were kept as read.
  The GNU differential test compares these cases against native
  `jq`.

- The built-in `jq` (and `yq`) now follows jq for
  `-C`/`--color-output` and `-M`/`--monochrome-output`: JSON output
  is coloured byte for byte as current native jq colours it
  (the placement jq 1.7 used differs), including
  compact, pretty, tab and indent layouts, sorted keys, ASCII
  output, raw and join output (a raw string is not coloured),
  `--seq` prefixes, slurp and raw input, and NaN printed as a
  doubly wrapped `null`. `-M` wins over `-C` in either order.
  Without either option, output is coloured only when standard
  output is a terminal and `NO_COLOR` is unset or empty, as in jq;
  `TERM` does not change this. `JQ_COLORS` sets the eight styles
  (null, false, true, number, string, array, object, key) with
  jq's parsing: fields past the eighth are ignored, a field is digits
  and semicolons, with no field length limit as in current jq,
  and an invalid value
  prints `Failed to set $JQ_COLORS` and the default styles are
  used. `debug` now prints its compact `["DEBUG:", value]` line to
  standard error, coloured when colour is on and following `-S`
  and `-a`, and the `stderr` filter prints its input uncoloured,
  as in jq; `halt_error` and runtime errors stay uncoloured.
  `yq` colours its JSON output the same way and leaves YAML output
  uncoloured. `debug` and `stderr` write to standard error as the
  filter evaluates them, as in jq, so a generator that yields no
  output streams its side effects instead of holding them in memory
  until the next output, error or end of input. Secret redaction
  now reads through colour sequences
  in command output, so a coloured secret-named value is redacted
  in the reply, the summary and the kept file, with the colour
  sequences around it kept and the output cap counting the bytes
  actually returned; one colour sequence is kept only while its
  `JQ_COLORS` field is at most 131,070 digits and semicolons, so a
  longer field loses its colour sequence in redacted output, and
  other escape sequences are left out of
  redacted output, as the cleaned output path already left them
  out, and `lajush run --cap 0` remains an explicit uncut,
  unredacted stream. Previously `-C` and `-M` were accepted and
  changed nothing, and `debug` and `stderr` printed nothing. The GNU
  differential test compares these cases, including `JQ_COLORS` and `NO_COLOR` environments,
  against native `jq` and checks `yq` colour output exactly.

- The built-in `jq` (and `yq`) now follows jq for `--seq`
  (application/json-seq): each JSON output is preceded by a record
  separator, except a raw string output, input before the first
  record separator is abandoned, and a parse error in the input is
  reported as `ignoring parse error: ...` and parsing recovers from
  it, with status 0 unless `-e` or a file error says otherwise.
  With `-R` the input lines are read as before and only the output
  is prefixed; `yq` reads YAML as before and prefixes its JSON
  output (YAML output and a raw string are not prefixed). A filter
  runtime error is reported and the remaining inputs still run, as
  in jq, `halt` stops at once, `halt_error` prints its input to
  standard error as jq does (a string as it is, null not at all,
  any other value as compact JSON, so NaN prints as `null` and
  Infinity clamped) and stops with the given
  status, and a `--seq` parse error is printed in input order
  around them. Previously `--seq` was accepted and
  changed nothing, and `halt_error` printed nothing. The GNU differential test compares
  these cases against native `jq`, checks `yq --seq` output exactly,
  and compares 250,000 `--seq` parse errors and 1,000,000 `--seq`
  values across 1,000 files by checksum.

- The built-in `jq` (and `yq`) now follows jq for `--rawfile` and
  `--slurpfile`: `$NAME` is the file's string contents, or an array
  of the JSON values in the file, and both appear in `$ARGS.named`
  alongside `--arg`/`--argjson`. Files are read in argument order,
  a repeated name keeps its first value and its later file is not
  read, `-` is a literal file name rather than standard input, and
  an unreadable file or invalid JSON in a `--slurpfile` is jq's
  `Bad JSON in ...` error with status 2. Previously both options
  were unknown. The GNU differential test compares these cases
  against native `jq`.

- Secret-shaped command output is redacted by default before it is
  returned, summarised, kept in a complete-output file or echoed in a
  `run_batch` command header, including a secret split across output
  chunks. Covered shapes are the provider token prefixes listed in
  `docs/security.md` (including generic `sk-`, `hf_`, `npm_` and
  `ya29.`), private-key blocks including lower-case markers,
  `Authorization` bearer, basic, token and `ApiKey` values, a Digest
  `response` parameter and bare bearer/basic credential shapes,
  passwords in URL userinfo including protocol-relative URLs, and
  secret-named assignments (including backslash-escaped quoted
  keys and values), XML element text and `--flag` values
  including camelCase keys such as `accessToken`, `clientSecret` and
  `passwordValue`, explicit password values including crypt-style
  hashes, and `=>` and `:=` separators; the replacement is the fixed
  marker `[redacted]`. Value scanning is bounded to a short prefix, a
  decided long value is swallowed whole and URL authority scanning is
  amortized across repeated triggers, so repeated assignment and URL
  patterns stay linear. Ordinary output such as counters, hashes,
  short values, type annotations, prose and spaced-separator code
  references is unchanged; a trailing key-like word of at most 128
  bytes, with a single backslash after it, may be held until the
  next chunk or the end of the stream, because a later chunk could
  complete it into a prefixed or
  namespaced secret-named key, and is then released unchanged if it
  does not.
  `LAJUSH_REDACT_SECRETS=off` restores exact output, and
  `lajush run --cap 0` remains an explicit uncut, unredacted stream.
  This is a safety net against accidental exposure into an agent
  context, not a guarantee: generic, encoded or otherwise uncovered
  secret shapes can still pass, as `docs/security.md` states exactly.

- A worker started for one call (`lajush run`) now spends its template
  shell on that call instead of cloning it first, and makes no copy
  for a next call that never comes. The session states the
  expectation explicitly either way, so an inherited value cannot
  decide it, and the worker removes the variable before any command
  can see it. The expectation is a hint only: a further request
  rebuilds the template and is served in a fresh shell as usual, so
  containment, isolation between requests and the warm worker paths
  are unchanged. Cold-path change only; no parity claim beyond the
  measured CI lanes.

- The built-in `jq` (and `yq`) now follows jq for `--args` and
  `--jsonargs`: the remaining non-option arguments are positional
  string or JSON values instead of files (options after them are
  still options, and `--` still ends option parsing), invalid JSON
  for `--jsonargs` is the same usage error jq gives, and `$ARGS` is
  always defined as `{positional, named}`, with `named` holding the
  `--arg`/`--argjson` values (first value wins for a repeated name,
  for `$name` and `named` alike). Only `-` followed by a letter or
  `-` starts an option, as in jq, so `-1` is a filter, file or
  positional value instead of an unknown option. Previously both
  options were unknown and `$ARGS` was not defined. The GNU differential test compares
  these cases against native `jq`.

- The built-in `jq` now reads JSON numbers as jq 1.7 reads them, in
  the input, `--argjson` and `--jsonargs` alike: `-.5`, `.5`, `01`,
  `+1`, `1.`, `NaN` and `Infinity` are numbers (nested too), a number
  keeps jq's written form (`-1e3` reads back `-1E+3`, where it was
  written back as read before), and hex or a bare `1e` is still an
  error. Previously the strict JSON reader rejected every loose form
  with a usage or parse error. Filter literals follow jq too (`.5`
  and `1.` are numbers, `+1` and `NaN` are still errors). Numbers or literals
  written together with no separator (`[1+.5]`, `1NaN`) are errors,
  as in jq. The GNU differential
  test compares these cases against native `jq`.

- On Linux, a clean `lajush run` now proves its worker alone from the
  bounded children tree instead of scanning every process in `/proc`:
  the one-shot CLI marks itself a child subreaper before the worker
  starts, so orphaned and daemonized leftovers reparent to it and are
  named, ended and confirmed gone by the release proof, with a
  further sweep for children reparented by those deaths. Doubt after
  the guard is armed — the pass cap reached under fork/exit churn, an
  unreadable stat or task list, or a leftover not confirmed gone —
  fails closed as not-alone instead of falling back to a session scan
  orphaned leftovers have left; the scan is used only when the guard
  could not be armed, and a failed arm removes the subreaper mark.
  Cold-path containment change only; no parity or
  speed claim beyond the measured CI lanes.

- The Linux benchmark gate now also measures a cold `awk` sum against
  native `awk`, runs fault-injection checks in CI (timeout and
  background containment, bad configuration, broken pipe, mixed
  `run_batch` statuses and a `--after` dependency), and reports
  median startup-trace stage offsets for cold `true`. The GNU
  differential test now compares the built-in `awk` against native
  `awk` as well as `grep`, `jq` and `rg`. Harness and documentation
  change only; no program behaviour change, and no parity or speed
  claim beyond the measured lanes.

- Binary size and memory budget gate in the Linux CI job
  (`tools/check_binary_budget.py` with tests): deterministic size
  and gzip ceilings plus a median-of-3 peak-RSS ceiling for
  `lajush run true`. The budget tiers in `docs/binary-budget.md`
  (Linux binary CI ceiling 28 MiB, target 24 MiB, gzip ceiling
  12 MiB, smoke peak RSS ceiling 64 MiB) were approved by the owner
  on 20 December 2026, from the 18 December 2026 measured baseline
  (Linux binary 26,405,376 bytes).

- `jq` output modes now follow jq for `--raw-output0` (implies `-r`,
  a NUL byte after each output, `-j` or not), `-a`/`--ascii-output`
  (non-ASCII output escaped as `\uXXXX` with surrogate pairs, strings
  quoted again even with `-r`; previously accepted and ignored, so
  the output differed from jq) and `--unbuffered` (flush after each
  output; previously an unknown option). The differential test
  against native `grep`/`jq`/`rg` covers the new modes on a
  non-ASCII fixture.

- Silent 18-second product video (no audio, English text) under
  `site/assets/video/` with a poster frame, embedded in the landing
  page hero and linked from the README poster. The Pages workflow now
  also deploys on pushes to `dev` that touch `site/**` or the workflow
  itself, alongside manual dispatch, so a merged site change deploys
  once GitHub Pages is enabled. The code-comment checker now treats
  binary media suffixes (`.mp4`, `.mov`, `.webm`, `.mp3`, `.wav`,
  `.ogg` and similar) as non-source instead of scanning them as text.
  Documentation, site, workflow and checker change only; no program
  behaviour change.

- GNU-style flags agents commonly write are now accepted by the
  built-ins instead of failing with a usage error: `grep -I`, `-a`,
  `--binary-files=binary|text|without-match`, `-b`/`--byte-offset`,
  `-U`/`--binary`, `-d`/`--directories=read|recurse|skip`, `-V`,
  `--line-buffered` and `--label`; `jq`/`yq --version`/`-V`,
  `--help`/`-h` and `-f`/`--from-file`; `rg --version`/`-V`,
  `--help`/`-h`, `-a`/`--text`, `--no-text` and
  `-d`/`--max-depth`. Binary handling
  in `grep` follows GNU: a matching binary input reports `binary
  file matches` on standard error instead of printing lines, `-I`
  treats it as no match, and `-a` searches it as text. A
  differential test (`tools/differential_gnu.py`) compares status,
  stdout and stderr against the native tools in CI.
- A Linux benchmark gate (`bench-linux` workflow,
  `tools/bench_linux.py`) runs on pushes and pull requests to `dev`:
  cold CLI, MCP warm, `run_batch`, resident memory and reply bytes
  against native bash, as medians of per-round medians with
  interleaved native samples and thresholds set for
  order-of-magnitude regressions rather than runner noise. The table
  and JSON summary are uploaded as an artifact. `docs/mcp.md`
  has what a command takes on Linux through the server, over HTTP, with
  `lajush run` and with lajush as `bash`, next to bash itself.

- Brand logo assets under `site/assets/logo/` (mark, lockup, favicon
  and app icon in light, dark and mono variants), wired into the
  landing page header and favicon links and shown at the top of the
  README with a light/dark variant; the dark lockup used there and in
  the page header is transparent, so it sits on the reader's own
  background instead of a plate, and a 180x180 PNG apple-touch icon
  is linked from the landing page. Asset and documentation change
  only; no program behaviour change.

- Static landing page under `site/` (plain HTML and CSS, no build step
  and no JavaScript) presenting the current version, supported
  platforms, the two MCP tools and measured comparisons, with a
  `Deploy site to GitHub Pages` workflow that runs on manual dispatch
  only, never on push or merge; the page is not deployed by this
  change. The installer end-to-end test asserts the workflow's exact
  permissions, job bounds and pinned action commits. Documentation
  and workflow change only; no program behaviour change.

- Linux aarch64 and Windows arm64 release assets
  (`lajush-linux-aarch64`, `lajush-windows-arm64.exe`) alongside the
  existing x86_64/x64 programs, built and tested on native arm64
  runners in CI (test, shim and installer legs) and in the release
  workflow, which asserts the runner architecture matches each asset.
  `SHA256SUMS` and the SLSA build-provenance attestation now cover all
  six files. The
  installers select the native architecture's asset, verify the
  downloaded program really is that architecture, and refuse any other
  architecture; the built-in updater's asset is chosen by the build's
  own architecture, so no update ever crosses architectures. The
  pinned v0.0.10 one-liners remain x64/x86_64 only until the pin moves
  after the first release carrying the arm64 assets. The oracle golden
  replay now pins `TZ=UTC`, the zone the goldens were recorded in, so it
  no longer depends on the runner's local time zone (the Windows arm64
  runner is not on UTC); on aarch64, where no earlier release binary
  exists, the shared-core end-to-end test uses the binary under test as
  the old install and the relay-swap test is ignored until the first
  aarch64 release (the shim end-to-end leg covers relay pickup with
  stamped old and new builds on arm64 meanwhile).

- CI now reports the required `test` status check through an
  aggregator job that needs every native `test-matrix` leg and
  fails unless all of them succeed, so branch
  protection sees the exact `test` name again. Workflow and
  installer-fixture change only; no program behaviour change.

### Security

- The built-in `patch` writes nothing outside its folder. A patch whose
  names held `..` or were absolute, or that went through a symbolic link,
  could create, change or remove files elsewhere. Such names are refused as
  GNU patch 2.8.1 refuses them, also with `-R` (CVE-2026-115207 in GNU
  patch), and rejects and old versions never go through a link.
- The built-in `tar` and `unzip` write nothing through a symbolic link that
  the same archive made. On Linux `sed -i`, `gzip` and the like set a
  file's mode before anyone else can read its new content.
- The release workflow now attests SLSA build provenance for every
  release asset (both programs, both installer scripts and
  `SHA256SUMS`) before publishing, using the SHA-pinned
  `actions/attest-build-provenance` with three tries; a release
  whose attestation still fails is not published. Only the publish
  job holds `contents: write`, `id-token: write` and
  `attestations: write`; the workflow's other jobs are read-only
  (previously the whole workflow held `contents: write`). The
  attestation is published with the release as
  `lajush.sigstore.json`. The published v0.0.10 release predates it
  and has none.
- `lajush update` and the automatic updates check where a release was
  built, by that attestation: an update that this repository's release
  workflow on `dev` did not build is refused before its program is
  downloaded, and the installed version stays. Before, the checksum
  came from the same release as the program, so a release replaced as a
  whole would have been taken. No GitHub CLI and no sign-in is needed.
  `lajush verify <attestation> <file>...` does the same check for files
  already downloaded, and the release workflow runs it before it
  publishes. See `docs/releases.md`.

- Dependabot now proposes weekly updates, capped at three open pull
  requests per ecosystem, for the SHA-pinned GitHub Actions and the
  Cargo dependencies, targeting the `dev` branch. Pinned actions and
  locked dependencies otherwise age silently until a manual sweep.
  Each proposal still passes the normal review and CI gate; nothing
  is merged automatically. The installer end-to-end test asserts the
  exact ecosystems, directory, target branch, schedule and limit,
  with fixtures proving schedule or branch drift, a duplicate
  ecosystem and an unreviewed extra key are caught. Configuration
  and test change only; no program behaviour change.

- Every GitHub Actions step now pins its action to a full commit
  SHA instead of a mutable major-version tag (`actions/checkout`,
  `actions/cache`, `actions/upload-artifact` and
  `actions/download-artifact`; the code-comment gate checkout was
  already pinned). The installer end-to-end test asserts that every
  workflow action reference is one of the exact pinned commits, with
  fixtures proving a mutable tag, an unknown commit, an alias, a
  duplicate flow-mapping key, and explicit, tagged or escaped
  `uses` keys are rejected. Workflow and test change only; no
  program behaviour change.

- Every workflow checkout now sets `persist-credentials: false`, so
  the workflow token is not left in the local git configuration for
  later steps. Previously only the code-comment gate disabled it;
  the other sixteen checkout steps persisted the token, including
  in the release workflow, whose token can write repository
  contents. No workflow pushes with git, and the `gh` calls already
  receive their token explicitly. The installer end-to-end test now
  asserts the exact top-level token permissions of every workflow
  (read-only, except the code-comment gate's pull-request read and
  the release workflow's contents write and actions read), rejects
  job-level permission overrides, and asserts that each checkout step
  disables credential persistence, with fixtures proving a missing
  permissions block, a `write-all` block and an unguarded second
  checkout are caught. Workflow and test change only; no program
  behaviour change.

- Both installers now anchor `LAJUSH_VERSION` to the full release-tag
  grammar (`vX.Y.Z`, `vX.Y.Z-alpha.N` or `vX.Y.Z-beta.N`) and refuse
  any other value before downloading. Previously a value such as
  `v0.0.10/../../v0.0.9` passed the prefix check and was interpolated
  into the release download URL, so the requested tag was not the
  tag actually fetched.

- The built-in updater now pins curl redirect protocols to HTTPS
  (`--proto-redir "=https"`) alongside the existing initial-request
  pin, so a release, checksum or release-list download cannot be
  redirected from HTTPS to `file://` or another weaker protocol.
  This closes the remaining download route after the installer and
  oracle workflow pins. `SHA256SUMS` remains unsigned and
  same-origin, so verification still proves consistency with the
  sums, not the release itself.

- The manually dispatched oracle workflow now pins its GNU tarball
  downloads to HTTPS for both the initial request and redirects
  (`--proto "=https" --proto-redir "=https"`), matching the installer
  redirect pin; each tarball remains verified against its pinned
  SHA256 before extraction. The installer end-to-end test now asserts
  that every curl download line in the `.yml` and `.yaml` workflow
  files, including backslash-continued lines, carries both pins, with
  regression fixtures proving an unpinned `.yaml` download is caught.
  Workflow and test change only; no program behaviour change.

- The Linux installer bootstrap now pins curl redirect protocols
  (`--proto-redir "=https"`) to HTTPS only, so an HTTPS bootstrap
  download cannot be redirected to `file://` or another weaker
  protocol; a `file://` bootstrap download does not redirect.
  `install.sh` pins each download and its redirects to its initial
  scheme (HTTPS or `file://`). The installer end-to-end test asserts
  both pins and rejects the weaker union redirect pin. Limit: the
  published v0.0.10 `install.sh` asset predates this pin and lacks
  it until a later release, so downloads made by that published
  script remain unpinned; only the bootstrap one-liner in this
  repository and `install.sh` from this change onward carry the pin.

- The documented one-line installers are pinned to the published
  v0.0.10 release assets instead of the mutable `dev` branch. The
  bootstrap downloads the installer script and `SHA256SUMS`, verifies
  the script checksum before execution, and fails closed on a missing,
  duplicated or mismatching entry. Install mode pins the program to
  v0.0.10 unless `LAJUSH_VERSION` is set; update, rollback and
  uninstall behaviour is preserved, and macOS refusal is unchanged.
  `SHA256SUMS` remains unsigned and same-origin, so verification proves
  script-to-sums consistency, not the release itself; the residual
  trust model and pin-bump release procedure are recorded in
  `docs/releases.md`.

### Documentation

- README benchmark labels corrected: the "With and without lajush"
  table is now labelled before the table as lajush v0.0.1 measured
  on 10 Dec 2026 (median of 7 rounds), the pinned v0.0.10 fastsh
  comparison carries its 15 Dec 2026 UTC run date, the Linux
  paragraph and its gaps paragraph are labelled as the v0.0.8
  measurement of 12 Dec 2026 without the stale replacement
  wording, an unlabelled bundled-process timing figure is replaced
  by a sentence without a number, and the known-limitations opener
  now states which version it describes. No existing benchmark number was
  changed and no new performance claim was added. Documentation
  only; no behaviour change.

- Documentation completeness audit corrections: `docs/releases.md`
  now states the current download bound (100 attempts with resume
  while progress continues, replacing the stale 20-attempt figure);
  `docs/configuration.md` now lists `LAJUSH_BOOTSTRAP_BASE_URL`;
  `docs/commands.md` carries its correct title; `SECURITY.md` names
  the supported release; troubleshooting covers a refused
  `LAJUSH_VERSION` value and bounded, resuming downloads; the README
  no longer calls the current release an alpha and its duplicated
  MCP containment limitation is merged into one entry; and the
  package description and metadata in `Cargo.toml` name both
  supported platforms and the repository, documentation and README.
  Documentation and metadata only; no behaviour change.

- The README and `docs/releases.md` now document the installer
  variables `LAJUSH_PREFIX` (install prefix; default `~/.local`
  on Linux, `%LOCALAPPDATA%\lajush` on Windows) and
  `LAJUSH_FORCE_DOWNLOAD=1` (installer update downloads the
  release directly instead of delegating to `lajush update`).
  `docs/configuration.md` already listed both. Documentation
  only; no behaviour change.

### Changed

- On Linux lajush is one program without needs: it runs on every distribution,
  whatever its C library, and starts faster than bash. `bash -c true` with
  lajush as `bash` takes 0.9 to 1.1 ms (bash 5.2: 1.7 to 2.2), `lajush run` 1.1
  (v0.0.10: 7.0), and ten commands with `lajush run_batch` 4.3 (v0.0.10: 32,
  a `bash -c` for each: 10). A command that is only a program is started at once,
  without a shell in between, and gets what a shell would have handed on.
- The shell's own work is faster than bash's: loops with `$((…))`, `[ … ]`,
  `[[ … ]]`, `case`, `read`, arrays, `=~`, `{1..n}` and functions 1.3 to 3.4
  times, starting thousands of jobs 3 to 5 times and waiting for them 2 to 5
  times, `mapfile` 2 times from a file and 40 from a pipe. The last program of
  `bash -c` takes the shell's place, as with bash.
- A folder that is searched in the MCP server again and again is kept in mind on
  Windows, with the system's own change journal to say what is no longer so:
  `grep -r` and `find` over a repository answer in 1 to 7 ms there, where they took
  21 to 46. Each answer is checked against the journal first, so it is never an old
  one, and between searches the memory for it is given back to the system
  (`docs/architecture.md`).
- Warm MCP calls hand over between two threads instead of six: `echo hello` takes
  0.10 ms on Linux instead of 0.15, and work that a call leaves in the background goes
  on until the server ends, whichever call comes next.
- The tools for large files are lajush's own now and look at 32 to 64 bytes at a
  time where the processor can: `grep`, `sed`, `awk`, `wc`, `cat -A`, `split`,
  `base64`, the checksums (`md5sum`, `sha*sum`, `b2sum`, `cksum` and `sum`) and
  `sort`. Several files are read by several threads: `sha256sum` over many small
  files takes a third of GNU's time.
- `gzip`, `bzip2` and `xz` pack with every processor and write what the original
  programs write, `xz` and `tar -c` to the last bit: `gzip` 3 to 7 times as fast
  as GNU's, `bzip2` 2 to 3 times, `xz` 1.2 to 4.7 times at every level, and
  `tar -cz` 5 times. `bzip2 -d` uses every processor too.
- `rg`, `fd` and `tree` use what a Windows server knows of a folder as `grep -r` and
  `find` do, and so does `wc` over many files. `rg` and `fd` walk folders by lajush's
  own code on every system, with the same rules for `.gitignore` and hidden files.
- A search that is followed by `head` writes what it finds first at once, and stops as
  soon as `head` has seen enough.
- What a server does of itself gives way to every command. After its start it hashes its
  own program, some 20 ms of work, and a command that needed the processor it did so on
  had to wait for up to 4 ms. The check for a program changed in place, once a minute, held
  up the call that it came with for as long as that; now no call waits for it.
- The rules of `.gitignore`, `.ignore` and `.rgignore` are read again for each search
  of `rg` and `fd`, but only made anew where they say something else than last time. A
  server on Windows does not even read those in and above the searched folder again, nor
  git's own settings, until the change journal says that one of them changed.
- Long output is taken in two to seven times as fast: the MCP server hides secrets in
  it, sums it up and writes it to a file at the pace at which it comes. `cat` of a
  4.6 MB table takes 6 ms where v0.0.10 took 43, `cat` of a 13 MB log 18 instead of 67,
  and `seq 1 200000` 4 instead of 10.
- `ls -l`, and `ls` by time or size, ask Windows about the files of a folder with
  several threads.
- `tr` changes, takes out and squeezes many bytes at once, not one after the other.
- `grep -v`, `grep -c` and `sed 's/text/other/g'` go over many lines at once, also
  where nearly every line has what is searched for: `grep -c .` over 13 MB takes 5 ms
  (GNU: 8).
- `timeout` runs lajush's own commands without a process for them: `timeout 5 cat f`
  takes as long as `cat f`. On Windows it starts a program directly too, `sleep`
  ends to the millisecond, and `ls -l` asks once for each file.
- On Windows a program is found with one question for each folder of `PATH`, and the
  server remembers where it was: the change journal says when a folder on the way
  there has changed, and it is looked for anew.
- `rev` and `strings` write as they read, so `rev big | head` need not read it all.
- `find`, `ls -R`, `du` and `grep -r` read folders ahead with several threads, and
  answer in the order the original programs do: about twice as fast as GNU's.
- `file` is lajush's own and starts the system's program only for kinds it does
  not know. Over 1,500 files it gives the same answers, in a fifth of the time.
- On Linux the programs of coreutils that lajush does not have itself are the
  system's own; the bundled copies are gone but for eleven.
- `awk` reads its input and keeps its values another way. Of 37 programs over a
  10 MB file on Linux, 30 take less time than with `mawk`; with v0.0.10 it was 5.
  In milliseconds, v0.0.10, now and `mawk`: `/word1/` 69, 18 and 27,
  `{c[$2]++}` 101, 40 and 48, `{sub(/ .*/,"")} 1` 384, 46 and 37,
  `{a[NR]=$0}` printed backwards 629, 98 and 123, a loop that counts to
  2,000,000 426, 70 and 55.
- `find` asks for a file's status only where a test or an action needs it: over
  `/usr/share`, `find -name '*.txt'` takes 13 ms where v0.0.10 took 69 and GNU's
  `find` takes 32. `ls -la /usr/bin` takes 8 ms instead of 12 (GNU: 7).
- On Linux the shell starts 300 programs one after another in 0.31 s instead of
  1.07 (bash: 0.32), and runs 500 jobs with `&` and `wait` in 32 ms instead of 123
  (bash: 60). It copied its whole
  memory table for each, which cost more the more jobs there were; now it
  shares the memory with the new process until that has begun, as
  `posix_spawn` does.
- Each `git` command on Windows takes a quarter to a third less time: `git status`
  17 ms instead of 23, and 34 instead of 50 on arm64. What Git for Windows puts on the
  `PATH` is a small program that starts the git that works; lajush starts that itself,
  as Git Bash does, with the variables that the small one would have set.
- On Linux a shell has room for 4,096 open files from its start, which takes 3 µs.
  The system had made its table larger while threads were at work, and stopped the
  shell for 10 to 30 ms each time: at the 45th job in the background, the 109th, the
  237th and so on. 1,000 jobs of `sleep` now start in 0.16 s (bash: 0.30).
- Commands that read thousands of small files ask the system less: each file is
  opened once, its end is known from its size, and the room to read it in is
  used again. Over 2,000 files, against v0.0.10: `wc -l` takes 21 ms instead of
  50, `wc` 23 instead of 52, `awk 'FNR == 1'` 32 instead of 54, `tail -n 1` 16
  instead of 24, `grep -c` 16 instead of 20, and `sort -m` 0.11 s instead of
  4.8.
- `grep` searches many files with several threads and still writes what it finds
  in the order of the files, as `rg` does. Over 2,000 files, in milliseconds,
  v0.0.10, now and GNU's: `grep -rn needle` 20, 10 and 32, `grep -rn TODO` with
  3,463 hits 37, 12 and 19, `grep -rl TODO` 24, 11 and 14, `grep -rn` with
  `'let [a-z]*_1 = '` 56, 16 and 39. Under `-z` the `--` between two groups ends
  with a line end, as GNU's does, and not with a NUL byte.
- A command that leaves work behind in the background waits for it only while it is
  at work: `sleep 5 & echo done` answers after 2 ms instead of 200, and what goes
  on working gets 100 ms to say something (`LAJUSH_DRAIN_MS`). Up to four commands
  per processor run at once instead of one (`LAJUSH_MAX_CALLS`), but no fewer than
  16: what an agent starts mostly waits for something. More than one per
  processor run only while those that run take longer than 10 ms, so short
  commands still share the shells there are. On four processors ten commands
  that each wait 200 ms take 220 ms instead of 617, and 20 times `echo` as long
  as before.
- What `grep -c` and `grep -l` say about a file they cannot read comes after what
  they found in the files before it. `column` goes on with the files after a
  missing one. `head` ends without a word when its reader goes, as the native one
  does.
- On Linux the MCP server gives memory back once a command has freed it. After
  a few heavy commands (`sort` or `jq` over some megabytes) it held 90 to
  240 MB that it did not use; it holds under 10 now. Starting a program takes
  longer the more the server holds, so `seq 100 | xargs -n1 /bin/echo` after
  such commands takes 216 ms, not 443 (v0.0.10: 394).
- The server no longer loads its whole program file (28 MB) into memory soon
  after it starts, nor once a minute in an installed layout, only to tell
  whether an update has replaced it: it hashes the file in pieces.
- A reply is meant to be enough, so that an agent need not ask again for what
  was cut (`docs/mcp.md`, "What a reply shows"):
  - An output stream of up to 30,000 bytes comes back whole; it was cut past
    4096. Of a longer one 6000 bytes come, with the command that prints the
    next part, and that part is no longer cut again. Of the 2,930 command
    outputs of one long session, 1 is cut now, where 1,183 were.
  - In a stream past 4096 bytes, runs of lines that only say that a step went
    well (`test … ok`, `Compiling …`), and one line that repeats, are counted:
    the output of this project's own tests is 7 KB, not 190.
    `LAJUSH_FOLD=off` shows them all.
  - One reply holds at most 48,000 bytes of output. The commands of a batch
    that fit stay whole, and only the longest are cut; each had an equal small
    share before. A batch names each command by its first line.
  - The tools tell Claude Code to take their answers as they are
    (`anthropic/maxResultSizeChars`).
  - The note that an output is the same as last time starts at 4096 bytes, not
    1024, and a command asked for once more after it gives its output.
  - `LAJUSH_OUTPUT_CAP` and `--cap` say how much of a stream is shown whole,
    and default to 30,000.
  - Past 4096 bytes, three or more search hits in one file, and four or more
    paths in one folder (names, or a hit or two in each of several files), stand
    under that name once instead of repeating it on every line, and a line says
    so; nothing is left out. Over real
    outputs `grep -rn` and `rg -n` got 11 to 19 % smaller, `find` 40 to 45 %.
    `LAJUSH_FOLD=off` turns it off.
- `sort` reads the key of each line once, not at each comparison, and sorts on
  up to eight processors, as GNU's does; `--parallel` says how many. For
  400,000 lines on four processors `sort -n` takes 93 ms, not 547 (GNU's: 155),
  `sort -k2,2 -u` 85, not 592 (199), and `sort -f` 80, not 1969 (282).
  Lines that come in order, or in the opposite order, are not sorted again:
  1,000,000 numbers from `seq` go through `sort -rn` in 80 ms (GNU's: 180).
- The check of all output for secrets, control codes and error lines is several
  times as fast, with the same result: source text goes through the search for
  secrets at 300 to 550 MB a second, where it was 60 to 75. It was most of the
  time of a command that prints many megabytes.
- `xargs` no longer finds a shell function, as GNU's does not:
  `export -f f`, then `xargs bash -c 'f "$@"' _`.
- `lajush install` and `lajush uninstall` name the clients that are not
  installed here on one line, not one line each. A client you name that
  is not here is still an error with the folder looked for.
- The native macOS installer-refusal check runs on manual dispatch while
  hosted runner capacity is limited. The Linux PR job still checks refusal
  by stubbing `uname` to report Darwin; macOS remains unsupported.

- On Linux, a clean `lajush run` release proof settles in one bounded
  pass when that pass names no leftover and no death, followed by a
  clean recheck of the CLI's own children: the worker is stopped
  during the proof, so the only leftover a clean pass can have missed
  is an orphan reparented to the CLI subreaper while the worker's
  children were read, and the recheck names exactly that. Any
  leftover, death, unreadable list or unclean recheck keeps the
  previous bounded passes, the same pass cap and the same fail-closed
  doubt. The children walk also reuses one path and read buffer
  across a process's threads instead of allocating both per thread.
  Containment semantics are unchanged; cold-path change only.

- A worker now reads only the settings it uses
  (`LAJUSH_FRAME_LIMIT`, `LAJUSH_DRAIN_MS` and
  `LAJUSH_MAX_SHELL_TASKS`, with the same validation and defaults)
  instead of the whole configuration, so worker start no longer pays
  for settings only the caller uses, such as the output folder and
  the processor count behind `LAJUSH_MAX_CALLS`. The CLI and server
  still validate the whole configuration before a request runs, so a
  bad value elsewhere is still the same error; containment, request
  isolation and the warm worker paths are unchanged. Cold-path
  change only.

- The binary no longer carries two datetime stacks: the direct `jiff`
  dependency matches the version already in the tree through
  brush-core and uucore (0.2.46), instead of shipping a second major
  with its own time-zone database copy beside it, and `parse_datetime`
  is gone. The bundled
  `hostname`, `whoami` and `more` coreutils copies are also dropped:
  those names already stayed with the native program of the same
  name, so the bundled copies were unreachable from the shell. Date
  and time formatting call sites use the jiff 0.2 names for the same
  types; no program behaviour change is intended. On Windows the
  dropped `more` copy also removes the binary's only `user32.dll`
  import (through crossterm), so `user32` leaves the delay-load list
  and the PE delay-import gate expectations with it.

- Startup work no longer carries a fixed 5 ms target: cold worker,
  cold single-process and warm MCP timing is measured in CI and the
  Unix process scans on those paths are cheaper (the single-process
  descendant baseline walks children files instead of scanning all of
  `/proc`, and the session scan drops the all-pids list and the
  per-process session field, hashing only tree ids). macOS remains unsupported and a 24-hour
  soak remains not run; both are stated plainly in the README and
  release documentation, outside the known limitations and the
  release gate.

- `lajush run_batch` on the command line now runs its commands in a
  pool of warm workers, one per concurrent place, reused for every
  command that place runs, instead of starting a fresh worker
  process for every command. Each command still gets a fresh shell
  copy in its worker, so `cd`, variables and functions do not carry
  over, and a command that ends its shell, times out or leaves work
  behind ends or retires only its worker, which the place replaces
  for the next command. Work left in the background now runs on
  while the batch continues instead of ending with its command
  (past sixteen retired workers in one place, the oldest background
  work ends first); its later
  output is still dropped, and it is stopped and waited for before
  the batch returns. Order, per-command exit status, the output cap
  share, `--after`, `--fail-fast` and the batch exit status are
  unchanged. A batch part's exit status no longer carries that
  command's own elapsed time (`[exit 0]`, not `[exit 0 · 7 ms]`),
  and parts are separated by one newline instead of a blank line;
  the `[batch: ...]` summary still carries the batch elapsed time,
  and timeout, cancellation and shell-death statuses keep theirs.
  This applies to the MCP `run_batch` reply as well, which already
  pooled its shell engines. An ignored timing test in
  `tests/soak.rs` prints p50, p95 and output bytes for twenty small
  commands, so the CI soak step measures both sides of the change.
- The reply to a command that leaves a `sleep` running, alone or in a list, does not
  wait for it: `sleep 5 & echo done` answers in 2 ms, where it took 27, through the
  server and with `lajush run`, wherever the system keeps its `sleep`.
- `grep -P` and `rg -P` on Linux for arm64 have PCRE2 make machine code of a pattern,
  as everywhere else.

### Fixed

- A signal that a program sends its shell runs the shell's `trap` before the next
  command. On a busy machine the shell could go on first, or end without having run
  the trap at all.
- An `EXIT` trap of a background shell that `kill` ended always sees the `$?` from
  before the command that ran just then, as in bash. On a busy machine it saw 143
  in 1 to 8 of 100 cases, when the command had ended first.
- `run_batch` no longer says `background work still running` of a command that left
  nothing. On a busy machine it did in 2 to 4 of 100 batches where a part of a
  command asked for its `$BASHPID`.
- `lajush run` and `lajush run_batch` stop a command that writes on when nobody
  reads the output any more, as in `lajush run yes | head -1`. Until now one that
  had written more than is shown at once ran on until its time limit.
- `! { …; } >file` where the file cannot be opened has the status 1 and runs no `ERR`
  trap, as in bash, and the same before `&` the status 0.
- An interrupt to a whole group (`kill -INT 0`, Ctrl-C) that ended a program ends the
  shell too on a machine so busy that the shell had not seen its own yet: 5 of 1,500
  such scripts went on with their next command. `find -exec`, `xargs` and `time`
  then have nothing more to say, as in bash.
- `timeout` runs its command also while as many background jobs run as are allowed.
- A background job lets go of the output that its own redirections replace, so
  `bash -c '(server; echo ended) >log 2>&1 & echo started'` gives whoever reads its
  output the end of it at once, as in bash, and not when the job is over. What an
  `EXIT` trap of such a job writes goes where the job writes, and `time server &`
  says how long it took, also when the shell has ended.
- `time` takes `TIMEFORMAT` with all it can hold (`%3lR`, `%P`), rounds as bash does,
  says how long something took also when it ended the shell, and says it where the
  shell's messages go, not where the command's do. `! cmd &` gives `wait` the status
  turned round. An `ERR` trap runs once for each subshell of `( ( false ) )` that
  inherits it, and not for what stands behind `!`. An error that ends a shell, such
  as `${x?gone}`, gives 127 with `-c` and 1 in a file.
- A script or program that cannot run is told of in bash's words and with its status:
  `x.sh: /no/such: bad interpreter: No such file or directory`, `cannot execute:
  required file not found`, `cannot execute binary file`. `exec` names the whole path,
  and says that a folder is one.
- What the shell says about errors is what bash says, with its `name: line N: ` in
  front: syntax errors, `test`, arithmetic and all built-in commands. Of 812 wrong
  scripts 792 get bash's words and all get its status. A command whose `$(…)`
  cannot be read no longer runs, `for 1a in …` and `[[ a =~ b c ]]` are refused,
  and arrays are allowed only where bash allows them.
- `=~` finds the longest match, as POSIX says, takes quoted parts as they are
  (`[[ $x =~ "a"b.* ]]`), and fills `BASH_REMATCH` also where a variable of that
  name was read-only or typed. `sed`, `awk`, `find -regex`, `nl`, `expr` and `=~`
  read regular expressions through one reader, by the rules of each program.
- Variables set for one command (`x=1 f`, `x=1 export x`, `x=1 eval …`), a
  function's `local` of an exported variable, name references to elements and the
  order of associative arrays are as in bash, and `set -x` writes what bash writes.
- `lajush run` that is killed no longer lets its shell go on to the next command.
- A command whose reader has left ends when it would in bash, and not before:
  `make | grep error | head -n 1` lets `make` finish, where lajush stopped it as soon
  as `head` had its line. `grep`, `rg`, `head`, `tail`, `find -exec` and `xargs` give
  the status that bash sees, also in `PIPESTATUS` and with `set -o pipefail`.
- On Windows, scripts whose lines end in a carriage return too run as in Git Bash,
  however they are given: from a file, on standard input, after `-c`, with `eval` or
  `.`. `$(…)` drops it from the last line of what a program wrote.
- On Windows `read`, `mapfile` and the like find the end of an input that is nothing
  (`NUL`), as a program gives that starts `bash -c` without one; they waited for ever.
- For a user that the system does not list, as in many containers, `~` is `/`, `\u` in
  a prompt is `I have no name!` and `SHELL` is `/bin/sh`, as in bash.
- `bash nosuch.sh` says so in bash's words, and errors of `find` stand where they
  happened between its results with `2>&1`.
- On Linux a list, loop or function in the background is a process of its own to the
  rest of the system, as with bash: `$!` names it, and `ps`, `kill`, `pkill -P $$`
  and `tail --pid` find it. It also goes on after `bash -c`, a script or
  `lajush run` has ended, where it was ended with it.
- Programs that a signal ended are told of in bash's words, with its line numbers
  and its silence where it keeps silent (`$(…)`, `PIPE`, a job that `INT` ended).
- `ulimit -t` and `ulimit -f` hold for the shell itself in `bash -c` and scripts.
- A `bash` or `sh` that stops itself under `set -m`, or is stopped, no longer keeps
  the shell that started it from going on: `jobs` lists it and `fg` wakes it.
- Jobs that are stopped, and those that a command of a pipeline or in the background
  asks for, are seen where bash sees them: in `$(jobs)`, `kill $(jobs -p)` and
  `echo "$(jobs -s)" | cat`. A shell that is stopped takes the signals sent to it
  meanwhile when it goes on, before its next command.
- `${!list[@]-word}` of an array without elements is the word, where it ended the
  line with an error, and `unset BASH_SOURCE` is refused as in bash.
- A session that is killed takes every program along, also one that its shell was
  only just starting.
- Programs still start where the folder that the shell is in has been removed, as
  in a script that ends with `trap 'rm -r "$tmp"; docker stop x' EXIT`, and `cd ..`
  leads out of it.
- What a shell takes from its environment and hands on is what bash does: `SHLVL`
  in nested shells and with `exec`, `PWD` where its folder has two names,
  `SHELLOPTS`, `BASHOPTS`, `BASH_COMPAT` and `POSIXLY_CORRECT` as given, and
  `HOSTNAME`, `OLDPWD` and `UID` only for programs that would get them from bash.
- `declare`, `export`, `readonly` and `local` keep the words of `x=$v` together only
  where bash does (not as `"declare"`, `$cmd` or `builtin declare`), list variables
  in bash's form for every option, and `alias x=$v` keeps them together too.
- `set` reads its options as bash does: `set -oeu pipefail`, which listed the
  options, `set + …`, `set -o -e` and names that are empty. `getopts --`, `caller`,
  `break --help`, `mapfile -n` and `alias` take and refuse what bash's do.
- A read-only variable is refused in bash's words and with its outcome in every
  command that sets one; in POSIX mode a script goes on with its next line where
  bash's does.
- A trap for `CHLD` runs right behind the command that read a `<(…)` to its end,
  each time.
- `$BASH_SUBSHELL`, `$BASH_COMMAND` and the `ERR` trap have bash's values in and
  after `( … )`, pipelines and jobs.
- `tail -f` follows devices and named pipes: `tail -f /dev/null` ended at once,
  where scripts wait with it. With `-n 0` it shows nothing that was there before.
- Every call over `lajush mcp --http` took 44 ms: the server wrote its answer in two
  pieces, and the second waited until the client's system had confirmed the first.
  It takes 0.2 ms now.
- A search with the index on Windows could make the server wait for itself for
  ever, after another program had refused it a file.
- On Windows about one `lajush run` in 10,000 gave its answer and then did not end
  (`docs/architecture.md`, "The end on Windows").
- A program that reads commands from a pipe (`bash -s`, `… | bash`) is given a line at
  a time, not a byte at a time, so a shell that is left open answers sooner. Lines of
  simple commands are read without the full grammar: a script of 200,000 lines takes
  half of bash's time through a pipe.
- On Windows, what nests deep (3,000 brackets in `[[ … ]]`) could now and then end
  lajush with a stack overflow. The first new piece of stack could leave its own
  limit behind as that of the thread, which then seemed to have room without end.
- A script named `worker` or `core`, or like a bundled command (`seq`, `vdir`),
  is one: a lajush that stands in as `bash` took the name for work of its own.
  For the same reason `vdir` failed in a folder that has a file of that name.
- On Linux, programs went on when the server was killed with `KILL`, and those of
  `lajush mcp --http` however it ended, also with `TERM` or Ctrl-C. They end with
  it now, whichever way the server is started and ended, also programs that had
  detached themselves.
- Bytes that are not UTF-8, and the `C` locale (`docs/commands.md`):
  - names with such bytes, as an old archive leaves them, can be listed,
    globbed, copied, searched and removed. The shell gave programs another name
    (`no\ufffd` for `$'no\x80'`), and most built-in commands did not find the file;
  - a variable in the environment that is not UTF-8 ended lajush at its start
    with a panic;
  - `sed`, `grep`, `awk`, `find -name` and the shell match such bytes, also from
    `-f FILE`, as GNU's do and as bash does;
  - `LC_ALL=C` counts: `${#x}`, `${x:i:1}` and patterns in the shell, `sed`,
    `grep`, `awk`, `wc -m`, `cut -c`, `uniq` and `diff` go by bytes there. A loop
    that encodes a URL byte by byte gave `%E9` for `é`; it gives `%C3%A9`;
  - halves of a character that come together again (`printf` of one byte after
    another, `x+=…`) are that character;
  - `$'\x41{b}'` lost the text between the braces.
- On Linux `\` is a character like any other in a name. `basename`, `dirname`,
  `find`, `patch`, `file`, `zip`, `unzip`, `gzip`, `which`, `fd` and `tar` took it
  for a `/`, and `tar` dropped `a:` from the name `a:b`.
- `awk`:
  - `"cmd" | getline` reads the command while it writes: with a command that does
    not end (`yes`) it never came back;
  - `system()` and `"cmd" | getline` give the command awk's standard input, and
    `sed`'s `e` gives it sed's; it was empty;
  - `length(NF)` was 0;
  - `\x1b` and `\033` in a pattern are the character, so
    `gsub(/\x1b\[[0-9;]*m/, "")` takes colours out. As in gawk, a special
    character written so stays special: `/a\x2eb/` is `/a.b/`;
  - patterns are those of gawk 5.4: `.*?` and the like take as little as they can,
    `\u` names a character, and what is wrong with a pattern, `-F`, `-v` or `FS` is
    said where gawk says it, in its words.
- The checksum commands name files as GNU coreutils 9.12 does, also in their
  messages, and commands that write quote a name that holds a colon.
- `ls`, `dir` and `vdir` give columns GNU's widths, and warn of `COLUMNS`, `TABSIZE`
  and `LS_COLORS` that they cannot read.
- `ls` on Linux: `+` for an access control list, link targets with `\`, the mark
  behind a link under `-lF`, pipes and sockets under `--file-type`; `-q` shows
  every character that cannot be printed as `?`.
- `find -L` reports a link that leads to itself and a folder that holds itself,
  and goes on; `-printf %Y` gives `L` and `?`, `-xtype l` finds such links.
- `shopt -s xpg_echo` works.
- Commands name a file with a blank, a quote or a control character in it in
  quotes, as GNU's do: `wc`, `stat`, `xargs -a`. `wc` also quotes a name that
  holds a line feed in its counts, which made two lines of one.
- Commands that write now do on Windows what they do in Git Bash (#166):
  - `pwd`, `$PWD`, `$OLDPWD`, `$HOME`, `$TMPDIR`, `~`, `command -v`, `type`
    and `hash` give paths with `/`. With `\`, `x=$(pwd); echo ${x##*/}`
    printed the whole path;
  - `sed -i` edits a read-only file, which stays read-only. It gave status 4
    and left a `sedXXXXXX` file behind. `gzip -f`, `gunzip -f`, `gzip` and
    `tar -x` had the same trouble;
  - `x/..` names nothing where there is no folder `x`: `rm -rf x/../dir`
    removed `dir`. `link/..` is the folder of what the link leads to;
  - `tar` reads member names such as `/c/dir/f` as the file they name.
- `touch` is lajush's own, compared with GNU's: every CI run replays 90
  answers recorded from coreutils 9.12. The bundled copy read `-d 'DATE TIME'`
  as UTC, on Linux too, and left out the files after one that failed (#166).
- `realpath`, `readlink` and `mktemp` are lajush's own too, compared with GNU's
  the same way, and run in process. On Windows they give paths with `/`; the
  bundled copies gave `\`, and `$(mktemp -d)` with it in every script that
  asked for a folder of its own (#166). `realpath` gives each name as its folder
  has it there, whatever letters or short name (`RUNNER~1`) it was asked with.
- `date` is lajush's own, compared with GNU's: every CI run replays answers
  recorded from coreutils 9.12 for 556 commands. Of 1,011 readings of texts for
  `date -d` the bundled copy gave 143 another answer than GNU's 9.4; now nine
  are left, all of them answers that 9.12 changed. `2020-01-02 03:04:05 +1 day` was another time (GNU reads `+1` as the
  time zone), `Fri 2020-01-02` another date, `BST`, `AST` and `GST` other zones,
  `TZ="EST5EDT" …`, `Jan. 2, 2020` and years after 9999 no dates at all, and
  `%-z`, `%10x` or `%Ez` in a format were shown otherwise. `touch -d`,
  `find -newermt`, awk's `mktime` and the dates of `ls`, `stat`, `find -printf`,
  `diff -u`, `tar -tv`, `gzip -lv`, `zip` and `unzip` go through the same code,
  also for years after 9999, where they showed `-`, `?` or nothing. Twelve
  crates left the program with the copy, and a call no longer starts a process.
- An option cut short that could be several, as `ls --co`, is refused with the
  names that glibc lists: those that mean the same as the first are left out.
- `printf '%(…)T'`, `\D{…}` and `HISTTIMEFORMAT` know summer time after the year
  9999 too.
- `rm`, `ln`, `mkdir`, `rmdir`, `unlink` and `link` are lajush's own as well and
  run in process, where each call of the bundled copies started a program
  (about 10 ms). On Windows `rm -rf` failed on a link to a folder, and
  `ln -s d/e x` made a link that Windows cannot follow.
- `cp` and `mv` too: every option of GNU coreutils 9.12, checked against its
  recorded answers and with some 9,000 random command lines beside the native
  programs. They start no process now. What was wrong before: `cp -f` onto a
  file that is read-only gave it a new file's mode, and the answers to
  `-i`, `-b` and `-u` and most messages were not GNU's. Six crates left the
  program with the copy.
- Programs behind `env` and `nohup` are lajush's own commands where it has them.
  `env LC_ALL=C sort` started the system's `sort`, and on Windows without Git's
  tools it failed: `env: 'sort': No such file or directory`. `env`, `printenv`, `nohup`,
  `uname`, `arch` and `nproc` are written for lajush now, and CI replays answers
  recorded from GNU's. On Windows `nohup` was missing.
- `$!` was a made-up number for `env PROGRAM &`, `nohup PROGRAM &`, `command PROGRAM &`
  and `(cd app && PROGRAM) &`, so that only lajush's own `kill` could end the program.
  It is the program's now.
- On Windows `uname` said `Windows_NT` and `$OSTYPE` `windows`, which no script
  asks for. `uname` answers as in Git's bash, and `$OSTYPE` is `msys`, the name that
  scripts know (the bash of Git 2.56 says `cygwin`).
- On Windows a path that leads through a file (`cat file/x`) is told of as elsewhere:
  `Not a directory`, not `No such file or directory`. So is a folder given for a file
  (`awk -f folder`, `patch -i folder`, `sort --random-source=folder`):
  `Is a directory`, not `Permission denied`.
- 19 tools for text and bytes too: `base32`, `base64`, `basenc`, `comm`,
  `expand`, `fmt`, `fold`, `join`, `nl`, `od`, `paste`, `shuf`, `split`, `sum`,
  `tac`, `tee`, `truncate`, `unexpand` and `yes`. CI replays 1,513 answers that
  GNU's 9.12 gave; the bundled copies gave another one to 344 of them, and to 149
  of those another result or status. `fmt` and `paste` lost the files after one
  that is missing, `fold`, `split`, `tac` and `join` refused an option given
  twice, `fmt` often broke lines elsewhere, `base64 -d` of a text cut short
  gave nothing of it, and `od -tfL` printed 0 for what is no number. Each call
  started a process.
- `du` and `df` as well. The bundled `du` ended in a crash in folders some
  thousand levels deep, took twice as long as the native one, and answered 109
  of 396 random command lines otherwise than it; now none, and `du -sh /usr`
  takes less than half of the native time.
- On a full disk `xargs` and `find -exec` wrote `error: echo: i/o error: …`
  for a command that could not write, `sed` spoke of "0 items", and some
  bundled tools said why twice, the second time as `brush: error flushing
  stdout: …`. They say what the native ones do: `echo: write error: No space
  left on device`.
- `find -fstype` never matched on Linux, and `-printf %F` wrote `unknown` for
  every file: `find` knows what is mounted now.
- On Windows `ls`, `stat` and `find` could not look at a file whose path is
  longer than 260 characters.
- On Windows a link's size was 0 in `ls -l`, `stat`, `find -size` and
  `find -printf %s`; it is that of the path the link holds, as elsewhere. `stat`
  and `ls` say "Not a directory" of a path that goes through a file.
- `[ -N file ]`, whether a file changed since it was read, was "not yet
  implemented". On Windows `[ a -ef b ]` was refused too, and `[ -O file ]` and
  `[ -G file ]` did not look whose the file is.
- On Windows the installer, `lajush install`, updates, `mv`, `rm`, `ln -b`,
  `sed -i`, `patch` and `zip` wait for a file that another program reads for a
  moment, as virus scanners read every new program. They gave up at once with
  "being used by another process", and an installation could be left without its
  `bash.exe`.
- `umask` is there on Windows too, as in Git Bash: a script that begins with
  `umask 077` said "command not found". It keeps the mask; files have no such bits.
- On Windows, `mv folder new/` works also while Windows Defender puts a new version
  of itself in place. For those ten seconds Windows refused a folder's new name
  with a `/` at its end, and `mv` said "Invalid argument".
- Commands see only the variables that the shell exports: `TZ=x; ls -l` showed
  the times of a zone that no program would have been told of.
- `timeout` ends a command also where what started lajush ignores the signal, as
  a script's background jobs ignore `INT`: the command went on to its end.
- `POSIXLY_CORRECT` counts in the built-in commands (options end at the first
  operand, `ls -s` counts in 512 bytes, a no-break space ends no word of `wc`)
  and in the shell, which is in POSIX mode while it is set, as bash is.
- In POSIX mode, and so in every `sh script`, aliases are expanded, errors count
  in `$(…)` under `set -e`, and an assignment before a special built-in
  (`X=1 export Y`, `X=1 :`) stays. A script that `sh` runs could not use its
  own aliases.
- "Operation not permitted" is no longer worded as "Permission denied" by the
  small commands, and what a command says of an error comes after what it had
  printed before.
- "File exists" and "Invalid argument" are said in the system's words; some
  built-ins said "Already exists" and "Invalid input".
- A command whose standard output is closed (`cmd >&-`) or cannot take what
  is written says why and gives GNU's status; one that has nothing to write
  no longer fails.
- A redirection that fails names the file as it was written, as bash does,
  and not its whole path.
- The built-in `find` reads `/c/dir` as `C:/dir` on Windows, as `ls`, `cat` and
  the shell do, for its starting folders and for the files its tests name
  (`-newer`, `-samefile`). It answered "No such file or directory", which
  `find /c/dir … 2>/dev/null | head` hid behind an empty answer (#163).
- `lajush mcp` no longer refuses a call with "too many calls waiting for a
  place" when a client sends as many as it takes right after a reply: the
  call that had just ended still held its place for a moment.
- **The shell engine stands in this repository** (`vendor/brush`), and 9,576
  scripts with bash 5.2.21's own answers are replayed through it in CI; 9,348
  are answered as by bash, the other 228 are listed. `docs/engine.md` says
  how, and what differs. What was wrong before:
  - **The server.** `umask` and `ulimit`, in a subshell or in one call,
    changed the whole server and every later call of every session.
    `kill $$` and `kill -9 $$` ended the MCP server, a trap for the signal or
    not; the trap runs now, and without one only the command's shell ends, with
    143 and 137. A script's `kill 0`, as in `trap 'kill 0' EXIT`, ended the
    server and the agent's client with it; it reaches the programs of its own
    command. More than 48 background jobs were refused;
    the limit is 8,192, and the shell says so at once where it is reached,
    not only to a `wait`. With `BASH_ENV` set, as some CI services do, lajush
    could not run anything.
  - **Programs that stay behind.** On Linux a program went on for good when its
    parent had ended, when it had detached itself (`setsid`, a daemon), or when
    the server got TERM or HUP. All of them end with the server now, and one
    whose parent is gone leaves no zombie. A program that detached itself but
    kept the output open (`setsid -f PROGRAM`) held the reply back until the
    time limit; the reply comes at once and says that it is still running.
  - **How deep a script can go.** A function that called itself some 230 times, 145
    `eval`s in one another, or 40 levels in a pipeline or in the server ended lajush with
    "stack overflow", and the MCP server with every session in it. So did a sum of
    50,000 numbers, deeply nested programs for `awk`, `jq` and `find`, and
    deeply nested patterns. The stack grows as it is needed now: 7,000 levels,
    where bash gets to between 3,000 and 6,400, and what never ends is
    an error with bash's words. `FUNCNEST` is honoured. Nested `case`, subscripts
    and brackets that are not closed took twice the time with every level.
    On Windows, some 500 `$( … )` at the same time, one in another or in background
    jobs, waited for each other for ever: each took two of the shell's threads.
  - **Reading nested text.** `(case a in a) echo x;; esac)` was refused, so were
    `$((++1))` and expansions more than 32 deep; `case esac in esac) …` was taken, which
    bash refuses; `[ A -o B -a C ]` was worked out from left to right, where
    `-a` binds closer.
  - **Jobs.** `kill %1` did not reach a job written as `( … )` or `{ …; }`, nor
    run its trap. A program that stopped (`kill -STOP`) counted as ended, also
    without job control; with it, `jobs` lists it as stopped, and `fg` and `bg`
    let it go on. `jobs` in a subshell lists the subshell's own.
    `exec 3>&-` ends the input of an earlier `exec 3> >(command)`.
  - **Programs.** `(exec PROGRAM; echo no)` went on after the program. A script
    without `#!` could not be run, and on Windows no `./script.sh` could. `bash FILE` and `. FILE` did not look in `PATH`, and a missing file
    gave 2 instead of 127. A `bash` that lajush started did not get the
    descriptors above 2 and the ignored signals it was given. Closed standard
    streams were `/dev/null` to programs. The commands of `awk`'s `system()` and
    pipes and of `sed`'s `e` ran without the `umask`, limits, ignored signals
    and descriptors of the shell. Entries of `PATH` that are empty or
    relative were looked up in the wrong folder.
  - **Reading a program.** One syntax error, or binary data behind `exit`, kept
    a script from running at all; what stands before it runs now. A syntax
    error in `eval` or `.` ended the shell. A program on standard input was
    read whole before it ran, so its own `read` got nothing. NUL bytes and
    bytes that are not UTF-8 stopped a script. A here-document cut short by the
    end of input was refused. `shopt -s extglob` and aliases had no effect on
    the lines after them.
  - **Here-documents without an end.** Where the closing tag has a blank before it or is
    missing, the shell says so as bash does, with the file and the line where the text begins,
    and goes on. `x=$(cat <<EOF … EOF)`, the tag right before the bracket, was
    refused; bash takes it.
  - **Messages.** An error in a script file names the file and the line, as in bash:
    `build.sh: line 12: nosuch: command not found`. It was `error: command not found: nosuch`.
  - **Completion, history and prompts.** `compgen` and `complete` know every kind of word
    that bash's do. `history -p` and `fc` understand `!!:1`, `!$`, `!!:s/a/b/`. `${x@P}`
    counts for `\#` and knows `\l`. A script does not set `HISTFILE`.
  - **Signals and traps.** `trap` takes the real-time signals (`RTMIN+1`). Under `trap '' PIPE`
    a built-in tool whose reader has gone says so and fails, as the program does.
    DEBUG traps never ran, EXIT traps did not in
    subshells and when set in a function, and no trap did during `wait` and
    `read`. On Windows `trap` refused the names of signals. Background jobs did
    not ignore INT. A program that a signal ended was not reported.
    Once `lajush run` or `bash` had waited for a program, Ctrl-C no longer
    ended it in a loop or in `read`. As in bash, the shell now leaves Ctrl-C to
    a program in the foreground, and ends if that ended the program.
    `$BASH_COMMAND` was empty, and `wait -n` failed with 99.
  - **`EXIT` traps where `exit` was called.** In a script such as
    `build() { local tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT; exit 1; }`
    the trap ran once the function was left: `$tmp`, `$1`, `$#` and `FUNCNAME`
    were empty, and what the function was redirected to was closed. It sees
    them now, also in subshells and from `set -e`, as far as bash has it so.
  - **Line numbers.** In `ERR`, `DEBUG` and `RETURN` traps `$LINENO` was the
    line of the `trap` command, not of the command that failed. `FUNCNAME`,
    `BASH_LINENO` and `caller` had no `main`, and gave other lines than bash
    for commands of several lines.
  - **`$?`.** `false; sleep 1 & echo $?` printed 1. When a signal ends a
    script, its `EXIT` trap sees the `$?` from before then.
  - **Loops.** `while :; do echo y; done | head -1` never ended. `for x in; do`
    went over the positional parameters. `select` was missing. A read-only loop variable
    ended the shell.
  - **Variables.** Name references (`local -n`) gave wrong values without a
    word. `((count[$word]++))` on an associative array counted everything under
    one key. `declare -i` with an expression gave 0. `${#x}` and `${x:1:2}`
    counted bytes. `a[i++]++` counted twice. `[[ -v a[i] ]]`, `local -`,
    `${x~}`, `${a[@]@K}`, `a=([1+1]=v)` and `m+=([k]+=v)` were unknown or wrong.
    `declare -g` changed the local variable and `local -g` made one. Setting
    `SECONDS`, `RANDOM`, `BASH_ALIASES`, `BASH_CMDS` or `DIRSTACK` had no effect
    or failed with 99. `${x y}` and other expansions that are none were printed
    as text, with status 0. `set -u` and `${x:?}` had the wrong status,
    and `set -u` let `((n))`, `[[ n -eq 0 ]]` and `let` go on with an unset `n`.
  - **Patterns.** `[$x]`, `@($x)` and `@(a|"b")` as file patterns were printed
    as text. A quoted `-` or `!` in brackets kept its meaning. `[\d]` matched
    digits, not `d`. An invalid regular expression gave 1 without a message.
  - **Redirections.** `2>/dev/null echo $(…)` hid the errors of the
    substitution; `> f echo $(cat f)` emptied `f` first; `N>&M-` closed the
    wrong descriptor; `exec {fd}>file` was unknown; errors of a redirected
    `{ …; }` were still shown.
  - **`read` and `mapfile`.** `read` took up to 8 KiB from an inherited
    standard input, which the next program then missed; ended at the bytes
    `\x03` and `\x04`; split at escaped blanks; had no `-t` on
    Windows; ignored `TMOUT`; could not be interrupted, nor could a very large
    brace expansion. `mapfile -C` and `-c` did nothing.
  - **`printf`.** An invalid number gave status 0. `%b` with a width, `%n` and
    `%(…)T` were errors, and `%q` ignored its width.
  - **`cd`, `pushd`, `hash`, `ulimit`, `coproc`.** `CDPATH`, `cdable_vars`,
    `cd -e` and `pushd +N` were missing, and errors did not name the folder.
    A `coproc` did not end when its input was closed.
  - **Options.** `bash -v`, `-l` and unknown `-o` names did nothing.
    `sh` runs in POSIX mode, as bash does under that name. In POSIX mode an
    error of a special built-in did not end the shell.
    `shift` and `set --` in a sourced file brought the caller's parameters
    back wrong.
  - **Commands beside a command: `<(…)` and `>(…)`.** They stand anywhere in a
    word now. `--file=<(…)` was split in two, and `a=(<(…))` and `&> >(…)` were
    syntax errors. The shell waited for `>(…)` neither at its end, when what the
    command had still to write was lost, nor in `wait`, and `$!` did not name it.
    On Windows a program can be given `>(…)` and `--option=<(…)` too.
  - **`cmd //c` on Windows.** Git Bash needs `cmd //c dir` and `taskkill //F`, for
    it takes `/c` for a drive. Windows' own programs get such switches with one
    slash now; `cmd //c` used to start an interactive `cmd`.
  - **Names of open files.** `/dev/stdin`, `/dev/stdout`, `/dev/stderr`,
    `/dev/fd/N` and `/proc/self/fd/N` in redirections, tests, `source` and
    the operands of built-in commands name what the command has open. Some meant
    what lajush itself has open: `[ -p /dev/stdin ]` in a pipeline was false,
    `[ -e /dev/fd/9 ]` true, `read x < /dev/fd/5` took lajush's own output, and
    `fetch -o /dev/stdout` wrote past the command's. They work on Windows too.
    A regular file behind such a name is opened anew, as on Linux: `> /dev/stdout`
    or `tee /dev/stdout` cuts it off, where the output used to be added to it.
  - **`fc`, `history` and `enable`.** `fc` can edit and run commands again (`-e`,
    `-s`), and `history` reads files, takes ranges and expands `!!`, `!N` and
    `!text` (`-r`, `-n`, `-p`, `-d 2-5`). In a script both failed, also after
    `set -o history`, which records the script's lines now.
    `enable` lists the 61 built-ins of bash, not every command that runs in process.
  - **Job control in scripts.** With `set -m`, `kill -INT %1` was ignored,
    `kill -- -$!` did not find the group, and a script did not hear of a job that had
    ended while it waited for a program. A program that Ctrl-C ends under `set -m` ends
    the script as well.
  - **What the shell knows of its jobs.** `jobs` and `wait %1` know a job that is over for
    just as long as in bash, which differs between `-c` and a script, and in `$(…)`.
    `wait` says that a stopped job is stopped, and jobs get their `+` and `-` anew when the
    current one leaves the list.
  - **What signals end.** A program that one ended is named as in bash: `Terminated`, or
    `Killed: sleep 5`; the shell said nothing. `kill -SEGV $$` had no effect.
  - **Names of files.** `shopt -s globstar` was accepted, but `**` looked only one
    folder deep, so `ls **/*.ts` left files out without a word. `GLOBIGNORE` was
    ignored. Names from several folders came in another order than bash's
    (`a/x a-b/x`, not `a-b/x a/x`), and `d//*` lost a slash.
  - **Options that did nothing.** `localvar_inherit`, `localvar_unset`,
    `assoc_expand_once` and `globskipdots` of `shopt` and `set -k` were accepted
    without effect; `shopt` listed two options of bash 5.3.
  - **`let` with a variable as the subscript.** `let 'a[$k]+=1'` and `let 'b[$i]=1'`
    were errors.
  - **Small things.** `command_not_found_handle` is called. `BASH_ARGV0` sets
    `$0`, `BASH_EXECUTION_STRING` holds the text of `-c`. `bash -c 'x & PROGRAM &'`
    could end before the last program had started.
- `grep -r` no longer waits for ever for a named pipe that it meets in a folder.
  `grep` knows `-D` and `-d`, and `rg x <(cmd)` names the pipe as ripgrep does.
- On Windows 11 24H2 and later, programs start as fast when lajush has no
  console as when it has one: it asks for one hidden console, once, that they
  share. Windows made a new console for each, and `git rev-parse HEAD` took
  730 ms where it takes 84 (#165).
- The built-in `diff` and `cmp` answer as GNU diffutils 3.12 does; every CI run
  replays its recorded answers. Two files of 20,000 different lines took
  `diff` 5.7 GB of memory, which could end the shell: it is 9 MB now, for its
  memory no longer grows with the square of the changes. It chooses the hunks
  GNU chooses, and knows every option but `-l`: `-y`, `-e`, `-n`, `-D`, `-B`,
  `-I`, `-E`, `-Z`, `-p`, `-F`, `-x`, `--color`, `--label`, line and group
  formats, `--from-file` and the rest. `cmp` reads its files a block at a time,
  takes sizes such as `-n 10K`, `-i 1:2` and `SKIP` operands, and compares two
  files of 30 MB in 20 ms, where it took 149 and GNU's takes 40.
- The built-in `rg` is built on ripgrep's own libraries now, and answers as
  ripgrep 16 does; every CI run replays its recorded answers. On a repository of
  2,800 files `rg PATTERN` takes 38 ms, where it took 555 ms and ripgrep itself
  takes 33 ms. The rules of `.gitignore`, `.ignore` and `.rgignore` hold at every
  depth and from the folders above, globs know `{a,b}`, links are not followed
  unless `-L` says so, UTF-16 files are read, and `--json`, `--stats`,
  `--heading`, `--sort`, `--replace`, `-P` (PCRE2 itself), `-U`, `-z`, `-f`,
  `RIPGREP_CONFIG_PATH` and the other options do what they do there, where many were refused or
  ignored. `command | rg PATTERN` searched the folder in place of the pipe when
  the pipe was lajush's own standard input.
- The built-in `grep` has `-P`, on PCRE2 itself with GNU grep 3.12's settings, so
  look-around, `\K`, `\d` and the rest work on Windows too, where `-P` was
  refused; on Linux it no longer starts the system's `grep`. A NUL byte ends a
  line in a binary file, as in GNU's, so `-c`, `-v`, `-x`, `^` and `$` count the
  same lines, and one in an unfinished last line makes the file binary too.
  `-E`, `-F`, `-G` and `-P` together are refused, and `-m 0`, `-v ''` and
  `-f /dev/null` end before anything is read.
- The built-in `fd` has every option of fd 10.5.2 (`-S`, `--changed-within`, `-o`,
  `--and`, `--format`, `-l`, `--prune`, `-C` and more), its messages and its
  rules; every CI run replays its recorded answers. `-t x` on Linux asks the
  system who may run a file, where it went by the name; `-e` finds folders too;
  `fd -0` and `fd -x` keep the `./` before a name; and `-x` runs commands at the
  same time, where it ran one after another.
- The built-in `xargs` answers as GNU findutils 4.11.0's does; every CI run
  replays 238 answers recorded from it. `-P` runs commands at the same time,
  where it was taken and ignored: eight times `sleep 0.2` with `-P8` takes
  0.25 s, not 1.7 s. Input is read as commands need it, so
  `yes | xargs -n1 echo | head -n 2` ends. `-s` and `-x` count as GNU's do,
  a command that a signal ended stops `xargs` with status 125, and a long
  list on Windows is split where the system needs it. New are `-o`,
  `--process-slot-var`, `--show-limits` and `--exit`.
- `xargs -p` ran every command without asking. There is no terminal to ask
  at, so it fails now, as GNU's does without one, and runs nothing.
- `kill` on Linux sent `KILL` where no signal was named, so a program had no
  chance to clean up; it sends `TERM` now, as bash does. It takes several
  processes, `--` and process groups, uses bash's messages, and `kill $$` runs
  the shell's own `trap`, where it ended the shell. `pkill -0` on Windows
  ended the processes it was asked about.
- Work in the background answers to the shell as in bash. `kill %1` ends a job,
  whatever it is made of, where it said that it could not. `jobs` no longer
  shows a job that is over as `Running` for good: it says how the job went, if the
  shell has waited for no other process since. It knows `-l`, `-n`, `-x` and job
  specs. `jobs -p` prints an ID for each job, where it printed nothing, and
  `kill` and `wait` take that ID, `kill` also in a later command of the same MCP
  session. `wait` knows `-n`, `-f`, `-p` and several jobs, where it said "not
  yet implemented", and forgets the statuses of earlier jobs once it has waited
  for all.
- A busy command that runs inside lajush stops when its time is up, its call
  is cancelled or its job is killed: `while :; do :; done`,
  `awk 'BEGIN { while (1); }'`, `jq -n '[range(1e12)]'`, `cat /dev/zero`,
  `grep`, `sort`, `find`, `gzip` and the like. Each such time-out left a thread
  that used a whole processor until the server ended. The reply comes at the
  time limit too, where it came half a second later, and a file that `sed -i`,
  `gzip` or `zip` had not finished goes with it. `docs/file-tools.md` names the
  few things that still cannot be stopped.
- `for i in {1..100000000}` and `echo {a,b}{a,b}…` stop at their time limit as
  well, and so do words made of millions of lines, `$(cat FILE)`, and
  `${x//a/b}` in a long text. Braces filled the memory after the reply had
  come, until the system ended the server.
- What awk's `system()` and pipes and sed's `e` run belongs to the job that awk
  or sed is part of, so `kill %1` ends it.
- `$!` is the ID of the last job started with `&`; it was empty. `$(jobs -p)`
  and `jobs | wc -l` see the jobs of the shell they are part of, so
  `kill $(jobs -p)` works, and a loop that keeps `N` jobs running waits.
- A job past the limit of concurrent shell tasks is told as such by `wait`,
  where it said `task error`.
- `disown` and `logout` failed with status 99 and no message; `disown` works
  now, and `logout` says that this is no login shell. `suspend` stopped lajush
  itself, which left an MCP session without an answer; it now says, as bash
  does without job control, that it cannot.
- `find -ok` and `-okdir` on Linux gave `find`'s own input to the command,
  which could read the answers to the next questions.
- File modes, owners, links and times on Linux. `chmod` and `chown` answered
  0 there and changed nothing, so `chmod +x f && ./f` failed: they are the
  system's now. `tar`, `zip`, `unzip`, `patch`, `xz`, `bzip2` and most of
  `gzip` are left to the system's programs where there are any. Lajush's
  own, for machines without them, keep modes, links and times: links from a
  `tar` came out as empty files, and programs lost their `x`.
- On Linux a built-in no longer refuses what the system can do: a command
  line with an option it does not know (`diff -l`, `stat -f`) goes to the
  system's program as it stands.
  `docs/file-tools.md` is new and lists who answers, every option and the
  gaps.
- The built-in `patch` answers as GNU patch 2.8.1 does; every CI run replays
  232 answers recorded from it. New are fuzz, git's renames, copies, modes
  and links, context diffs, `-F`, `-o`, `-r`, `-z`, `--read-only` and
  `--follow-symlinks`; `-f`, `-t`, `-l`, `-b` and `--verbose` do what they
  say, where they were taken and ignored. `--posix` and `-Z`, ignored before, are refused.
- The built-in `zip` takes `-x`, `-i`, `-y`, `-D`, `-X`, `-u`, `-f`, `-d`
  and `-@`, and `unzip` takes `-v`, `-Z1`, `-c`, `-C`, `-u`, `-f` and `-D`.
  `tar` takes `-a`, `-h`, `-m`, `-p`, `-P`, `-T`, `-X`, `--mode`, `--owner`,
  `--group` and `--mtime`. `gzip`, `xz` and `bzip2` take `-l`, `-r`, `-n`,
  `-N` and `-S`, keep a file's time, leave links alone as GNU gzip does, and
  read and write as they go.
- `file` names a pipe, device or socket on Linux instead of reading it: on
  a pipe it waited for ever. `stat`, `ls -l` and `find` there show device
  numbers and set-ID bits, and `find -readable`, `-writable` and
  `-executable` ask the system. `touch -h` gives a link the present time;
  it was 1970.
- `tar`, `zip`, `unzip` and `gzip -l` show and read times in the zone the
  shell's `TZ` names; an empty or unknown `TZ` is UTC, as in glibc.
- `cmp -s` says nothing of a missing file, and `cmp`, `file`, `iconv`,
  `stat`, `strings` and `column` name an unknown long option whole
  (`unrecognized option '--frob'`), as GNU's do.
- A job left in the background no longer runs its next command early when
  its shell ends. Lajush's own `sh` and `bash` stopped their engine on
  the way out, which made the job's `sleep` fail at once, so
  `sh -c '(sleep 60; rm -r build) &'` could remove `build` straight away
  (19 of 96 such jobs on a busy machine; none now). Such a job now ends
  with its shell instead; `docs/bash-exe.md` names the difference from
  bash. What awk's `system()` and pipes and sed's `e` leave in the
  background runs to its end while the command does.
- What a command wrote before it ended is always in its reply. When other
  work still held its output pipe, and the thread reading that pipe was
  not scheduled in time, the last of it was dropped as late output.
- The comment checker (`scripts/check_code_comments.py`) no longer reads
  whole unchanged modules because a line of the file that declares them
  changed: removing one `mod` line from `src/lib.rs` reported 7,800
  findings in untouched code. It is now the one codegraphV uses, which also
  leaves inline iterator closures alone and tells a `match` pattern
  `A | B | C` from a closure. A `// @param` line above `let name = |…|`
  still counts, as rustc warns about a doc comment there.
- Pi shows the model lajush's tools from the start (`"exposure":
  "direct"`). By default Pi lists an MCP server's tools only to scripts
  the model writes, so `run` was out of sight. Run `lajush install pi`
  again to update the entry.
- `lajush uninstall` deletes a folder inside a client's own folder that
  it leaves empty, such as `~/.claude/rules` or `~/.grok/hooks`.
- The one-line uninstall on Linux ends with its last message and status 0
  when `sh` or `bash` is lajush's own copy, as it is with `~/.local/bin`
  first in `PATH`. It removed everything, but then ended with status 1 and
  said nothing. An update there stopped with "downloaded program does not
  run", as the `chmod` of lajush's own `sh` does nothing on Linux;
  `install.sh` now runs the system's. The installer test in CI runs an
  update and an uninstall with lajush's own `sh`.
- A forced single-process `lajush run` on Linux
  (`LAJUSH_FORCE_SINGLE_PROCESS=1`, a test path) could hang at its
  very end: it parks its other threads before it exits, and one
  parked inside the allocator left the exiting thread waiting for the
  allocator's lock for ever. Everything after the parking now needs no
  lock and no memory. The programs a command left running are found
  below the process itself, detached ones too, and stopped parent
  first. It no longer leaves an empty `lajush-c2-*` cgroup behind for
  every run, and a short command ends sooner.

- A `trap ... EXIT` handler now runs when the command ends, in
  `lajush run`, the MCP `run` and `run_batch` tools, a script given to
  the bash mode on standard input, and a command started by awk or sed.
  Before, only `bash -c` and a script file ran it, so
  `d=$(mktemp -d); trap 'rm -rf "$d"' EXIT` left its directory behind.
  An `exit` inside the handler sets the status, as in bash. A command
  that is timed out or cancelled is killed and runs no handler. `$0` is
  `bash` in these commands; it was empty.
- A command that timed out or was cancelled under `lajush mcp` could
  still run its next step: ending the program it was waiting for woke
  its shell before the shell looked at the stop. `sleep 5; rm -r out`
  could run the `rm` after the reply said "timed out". Measured on
  Linux with a 150 ms timeout: 79 of 100 calls before, none of 200
  now. `lajush run` was not affected; the single-process runner that
  tests force off Windows had the same fault and is fixed too. The shell
  also looks before each of its commands, ahead of the redirections: a
  call cancelled in the moment a program started could still make the
  file of the next command, `sleep 2; echo > late` (seen once on Windows
  in CI).

- Continuous integration no longer runs the same commit twice for a
  pull-request branch push: `ci` and `seamless-repeat` push triggers
  are scoped to `dev`, pull-request triggers are scoped to the `dev`
  base, and superseded pull-request runs are cancelled while `dev`
  push runs are never cancelled, so exact-head evidence for the
  latest head is kept. The `bench-linux` workflow follows the same
  cancellation rule. The installer end-to-end test asserts the
  trigger of every workflow, `bench-linux` included, with a fixture
  proving an unscoped push trigger is caught. Workflow and test
  change only; no program behaviour change.

- The worker heartbeat test no longer reports a slow runner as a
  dead worker. Its five-second total budget expired under load
  beside the busy-loop jobs and the timeout was reported as
  "worker ended"; the budget is now fifteen seconds, a timeout and
  a disconnect are reported distinctly with the tick count, and
  the one-second worst-gap assertion between ticks is unchanged
  (admission latency beside busy jobs stays covered by the
  candidate case). Test change only; no program behaviour change.

- The soak test's warm-up plateau is now the thread-count maximum
  stopping rising for ten samples, with that maximum as the baseline.
  A stable low count could still be under-saturated (25 threads in
  warm-up, then a bounded 33 for the whole measured run), and a
  bounded pool oscillating between two levels never satisfied the
  previous stability window. The end-of-run allowance, RSS slope and
  zombie assertions are unchanged. Test change only; no program
  behaviour change.

- A panic inside an MCP call, request, message classification or one
  batch slot no longer kills the serving thread or leaks call places:
  the call is answered with an internal error, batch places are
  returned on every path, a panicking batch slot fails as a command
  error, and a failed serving-thread spawn is logged and uncounted
  instead of panicking under the state lock. Regression tests cover a
  panicking call, panicking batch slots, a panicking request followed
  by a normal one, and a failed spawn. The soak test now saturates all
  four call places before its warm-up plateau, and the thread baseline
  is the plateau window maximum, so a one-thread dip in the last
  warm-up sample does not read as growth; its leak assertions are
  unchanged.

- The awk pipe-flush test cases no longer race the pipe command's
  exit. Both cases printed to a `cat <file>` command that never
  reads its standard input, so whether the buffered print reached
  the pipe before `cat` exited decided between success and a fatal
  broken pipe (the same head passed one CI run and failed its
  duplicate). The pipe commands now drain standard input after
  reading the file, which keeps the flush-order assertion exact
  and removes the scheduling race. Test change only; no program
  behaviour change.

- A forced single-process run on Linux no longer waits a full second
  in teardown. Teardown freezes the process's other threads twice —
  once when the outcome is reported and once at the end of the tree —
  and the parking signal handler blocked its own signal while it ran,
  so already-parked threads could never acknowledge the second
  freeze, which then waited out its one-second bound on every run
  (`true` measured at about 1,016 ms). The handler is now installed
  with `SA_NODEFER`, so a parked thread re-enters it, acknowledges
  again and parks again; containment, statuses and output are
  unchanged, and single-process remains opt-in on Linux
  (`LAJUSH_FORCE_SINGLE_PROCESS=1`), with the worker still the
  default there.

- The `tokio` dependency is updated from 1.54.1 to 1.54.2.
  Dependency update only; no program behaviour change is intended.

- The Linux benchmark gate thresholds are now set from measured
  runner figures: cold CLI is gated on absolute overhead (native
  bash plus 4 ms, capped at 10 ms) instead of a ratio that flips on
  denominator noise when native bash is about 1 ms, and the warm,
  batch and RSS bounds are tightened to measured headroom. Test and
  documentation change only; no program behaviour change.

- The Windows `windows-sys` dependency is updated from 0.61.2 to
  0.101.0 with the same feature set. Dependency update only; no
  program behaviour change is intended.

- The `f20-2` workflow now publishes its summary from a dedicated
  always-run PowerShell step when `f20-2-summary.md` exists, instead
  of appending it from the benchmark process, so the summary still
  reaches the job summary when the benchmark step exits non-zero.
  The step writes UTF-8 with an explicit 32767-character width, so
  long summary table lines are not wrapped or truncated by the
  PowerShell host width. Workflow change only; no program behaviour
  change.

- The installer end-to-end test now asserts the job-to-timeout
  mapping for every workflow file, not only `ci`, `Code comment
  gate`, `format` and `release`, and fails when a workflow file
  has no asserted bound, so removing a bound from `bench`,
  `f20-2`, `macos-refusal`, `oracle`, `profile`, `repeat` or
  `seamless-repeat`, or adding an unbounded workflow, is caught
  instead of silently restoring GitHub's six-hour default.
  Test-only change; no program behaviour change.

- The `ci`, `Code comment gate` and `format` workflow jobs now carry
  `timeout-minutes` bounds (45/30/15/30, 10 and 15 minutes) instead
  of GitHub's six-hour default, so a hung test, build or checker
  fails in bounded time instead of holding a runner and the queue.
  Each `ci` bound is at least 2.7 times that job's slowest time in
  the last 24 successful `ci` runs; the checker finishes in about
  a minute and the slowest of the last five format runs took 5.5
  minutes. The installer end-to-end
  test asserts the exact bounds. Workflow and test change only;
  no program behaviour change.

- The `release` workflow jobs now carry `timeout-minutes` bounds
  (`check` 10, `build` 30 and `publish` 15 minutes) instead of
  GitHub's six-hour default, so a hung release check, build or
  publish step fails in bounded time. Each bound is more than
  three times that job's slowest time in the last three successful
  release runs. The installer end-to-end test now asserts the
  job-to-timeout mapping for the `ci`, `Code comment gate`,
  `format` and `release` workflows, so swapping two jobs' bounds
  is caught. Workflow and test change only; no program behaviour
  change.

- Installer and updater downloads now bound connection and stall
  time instead of hanging indefinitely on a stalled connection, and
  resume a dropped slow download from the bytes already received.
  The Linux and Windows installers, both bootstrap one-liners and
  the built-in updater share one bound: curl
  (`%SystemRoot%\System32\curl.exe` on Windows) with
  `--connect-timeout 30 --speed-limit 102400 --speed-time 10`, a new
  `--continue-at -` invocation while the file keeps growing, six
  stagnant attempts (installers), 100 attempts and 30 minutes
  overall, with each attempt capped at the time left
  (`--max-time`), so a healthy link below the speed floor can still
  finish. The updater no longer passes curl `--retry` for a file
  download, which restarted it at byte 0, and its attempt bound
  rises from 20 to the installers' 100; body fetches keep
  `--retry 5` inside 60 seconds. Local `file://` downloads in
  `install.sh` and `install.ps1` are unchanged. Limit: the
  published v0.0.10 installer assets predate this bound and lack it
  until a later release.

- The soak test now warms up with the same mixed operations until
  the server thread count plateaus
  (six samples 1k operations apart spanning at most one thread,
  capped at 30k warm-up operations) instead of taking the sample at
  a fixed operation count as the baseline, and compares the median
  of three settled end samples against that plateau. The thread
  bound (+4), RSS slope and total-growth bounds are unchanged; a
  fixed-count baseline could sit below the pool plateau under load
  and fail on pool growth alone (29 to 34 threads on one CI run,
  a flat 33 on the rerun of the same head). Test-only change, no
  behaviour change.

- The awk pipe tests that open a pipe to a command which exits at
  once without reading (`exit 3`, `-`, `/dev/stdout`, `/dev/stderr`,
  `/dev/full`) now open it with an empty `printf` instead of
  printing data into it. A data print raced the command's exit:
  when the reader closed first, the write met a broken pipe and
  the print was fatal, as gawk 5.2.1's is when the same timing
  occurs, so the expected `close` status depended on scheduling.
  The empty `printf` opens the same entry and writes no bytes, so
  no broken pipe is possible; every expected status, output and
  message is unchanged. Test-only change, no behaviour change.

- The installer end-to-end test now asserts the exact published
  release tag pinned by both README one-liners and
  `docs/releases.md`, and rejects any other pinned release tag in
  the README, release documentation or installer scripts, instead
  of asserting only a download-path prefix that a stale tag would
  also satisfy. The same test file's comments and parameter
  documentation now meet the code comment gate. Test-only change,
  no behaviour change.

- The awk pipe-ordering tests no longer assert stdout order where a
  buffered line is flushed before the pipe command is waited for:
  a standard-output entry opened after the pipe, a `/dev/full`
  finalisation flush, or an explicit `close`, which synchronises
  the command's completion but not its emission. Those pipes write
  to a file read after the process exits instead; cases whose
  order finalisation guarantees are unchanged. Flush-failure
  fatality, exit codes and messages are asserted exactly as
  before. Test-only change, no behaviour change.

- The code comment checker now fails closed on unknown, double, trailing
  and Unicode suffixes, with the trailing suffix deciding the language so a
  stem cannot spoof another language. It full-scans rename, copy and mode
  changes, including a source file renamed into an excluded root, parses
  diffs statefully so embedded headers cannot spoof files or documentation
  credit, requires substantive qualified documentation, and recursively
  scans include, path, module and symlink targets.

### Changed

- MCP discovery is compact in two stages: `tools/list` carries short
  tool and argument descriptions (the full reply drops from 2,838 to
  about 2,112 bytes, roughly a quarter less context on every turn),
  and the full semantics live in `docs/mcp.md`. Tool names, schemas,
  required arguments and behaviour are unchanged; an end-to-end test
  budgets the whole discovery reply so it cannot quietly bloat again.
  The same change brings `src/mcp/http.rs` comments into code-comment
  gate compliance (two-line blocks, `@param` on named parameters) with
  behaviour-preserving rewrites of closure chains as explicit matches
  and loops, and teaches the comment checker
  (`scripts/check_code_comments.py`, with a unit test) to recognise a
  Rust `move` closure as a parameter-bearing definition. No HTTP or
  checker behaviour change is intended beyond that recognition.

### Added

- Code comment gate: new or changed comment blocks are limited to two
  lines, summary `//` comments are prohibited, every named parameter
  requires `@param`, and documentation is mandatory in the same change.
  Checked on pull-request diffs by the `Code comment gate` workflow, which
  is advisory at server level until a repository ruleset requires the
  `code-comments` check; see `docs/code-comment-standard.md` and
  `CONTRIBUTING.md`.

- Complete documentation index covering installation, CLI, MCP,
  configuration, architecture, security, benchmark method, limitations,
  troubleshooting, release history and contribution process.

## 0.0.10 — 2026-12-16

### Added

- One-line install, update and uninstall for Windows x64 and Linux
  x86_64 (#55, PR #56). macOS is not supported; the installer refuses
  there and no macOS asset is published.
- Cold MCP single-process path (PR #70): the MCP shell runs in the core
  process with no worker on the cold stdio relay/shared HTTP path. A
  worker remains for CLI `run_batch` and fallback `run`.

### Changed

- Windows `lajush run` uses the single-process core-shell path (C2,
  integrated in PR #67). A hard crash, abort or self-kill can end the
  parent/MCP session and every concurrent call; `LAJUSH_FORCE_WORKER=1`
  restores a worker for `lajush run`. This hard-crash divergence is
  documented in the v0.0.10 release notes.
- Resource caps bound long-running sessions: retired engines are capped
  at one per MCP session (#49, PR #59; tightened in PR #70), HTTP
  sessions at 64 with 30 idle minutes (#50, PR #62), queued MCP calls
  at 4x `LAJUSH_MAX_CALLS` and the idle engine pool at 4 (#51, PR #60),
  and old relay cores at two with dead cores reaped on request (#53,
  PR #61).
- Shell tasks run on a bounded blocking pool (D-2, #24, PR #34; default
  up to 48 concurrent per shell engine, `LAJUSH_MAX_SHELL_TASKS` 1-48 to
  lower). Tasks past the limit are rejected, not queued.

### Fixed

- A shell death or channel disconnect received after a call's deadline
  is now reported as the timeout it was, not as the shell dying. The
  deadline and cancel flag are checked again when the death is
  received in the core-shell, worker-session and single-process paths,
  with deterministic regression tests for death before, at and after
  the deadline (PR #71).
- Finished thread handles are pruned and free threads reused (#52,
  PR #63).
- Cut-output summaries keep middle errors, the delta notice is trimmed,
  and pointer lifetime handling is fixed (#54, PR #58). Output accuracy
  was verified at 46/46 required facts with 98.94% token saving on the
  accuracy corpus.
- Outer host `ENOSPC`/`EPIPE` output failures are reported instead of
  exiting 0 (#21, PR #27).
- awk correctness: file and pipe with the same name coexist (#17,
  PR #28); stdout/stderr on a closed descriptor fails with EBADF at
  finish (#18, PR #29); fatal cleanup ordering for pipes, pending
  stdout and file flush (#16, PR #30); paragraph-mode newline separator
  only for one-ASCII-character FS (#19, PR #31); `BEGINFILE` runs
  before a cannot-open fatal (#20, PR #32); getline on closed stdin
  reports EBADF like gawk (#36, PR #39); output pipes stream and report
  `Broken pipe` (#15, PR #40 and PR #42).
- Update/relay hardening (#25, PR #35 and PR #38): zombie swap-lock
  holders lose the lock, single version probe, stale pointer temp
  sweep, whole Windows exit status, stage lock across download,
  bounded downloads, same-tag relay pickup, pointer floor by lane, and
  the HTTP server-start update step.

### Known limitations

- The absolute <=5.0 ms fresh-process startup target was not met and is
  not claimed (NOT ACHIEVED). Issue #26 closed on the combined gate
  (median <=22.408 ms, p95 <=24.650 ms, Git Bash ratio <=1.00x, empty2
  ratio <=2.00x), passed in 3/3 valid Windows CI sessions at n=120 per
  lane.
- The sustained >=24-hour soak (#66) is WAIVED/INCOMPLETE, not PASS.
- macOS is not supported.
- The single-process hard-crash divergence described above remains.
- Full evidence, benchmark figures and limitation detail are recorded
  in `release-notes/v0.0.10.md`.

## 0.0.9 — 2026-12-14

### Fixed

- Awk flush and finalisation errors on covered redirect paths are reported
  instead of being silently discarded.

### Known limitations

- Outer-host `ENOSPC`/`EPIPE` output failures could still go unreported
  (#21), and scheduler starvation under heavy parallel load remained open
  (D-2).
- Awk pipe streaming, fatal cleanup ordering, same-name file/pipe handling,
  closed-stdout handling, multibyte paragraph-mode separators and
  `BEGINFILE` ordering still differed from gawk in recorded edge cases.
- Update/relay limitations in `docs/releases.md` still applied, including
  Windows child exit codes over 255 being reported as 1.
- Fresh-process startup was a qualified relative-gate pass; the absolute
  5.0 ms target was not achieved and was not claimed.

## 0.0.8 — 2026-12-12

### Changed

- Release-lane build published for Windows and Linux with checksum-covered
  assets. Historical benchmark records in `docs/fastsh-comparison.md` were
  measured against this version.

## 0.0.1-alpha.7 — 2026-12-11

### Added

- MCP Streamable HTTP transport on a loopback address with bearer-token
  authentication and session headers.
- Relay operation by default, with movement to an updated core without a
  client restart.
- Claude Code shell-tool denial entries during client installation.

## 0.0.1-alpha.6 — 2026-12-11

### Added

- `lajush usage` reporting for supported Claude Code transcript files.

### Fixed

- MCP tools accept and ignore `run_in_background` and `description` inputs
  sent by clients.
- Bundled commands end with status 141 when their output reader closes the
  pipe, matching the recorded platform behaviour.

## 0.0.1-alpha.5 — 2026-12-11

### Changed

- Alpha-lane build published with checksum-covered Windows and Linux assets.

## 0.0.1-alpha.4 — 2026-12-11

### Changed

- Alpha-lane build published with checksum-covered Windows and Linux assets.

## 0.0.1-alpha.3 — 2026-12-11

### Changed

- Alpha-lane build published with checksum-covered Windows assets.

## 0.0.1-alpha.2 — 2026-12-11

### Changed

- Alpha-lane build published with checksum-covered Windows assets.

## 0.0.1-alpha.1 — 2026-12-10

### Added

- First published alpha build with checksum-covered Windows assets.
