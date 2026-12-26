# Releases and updates

Status: current for v0.0.13
Owner role: Documentation
Review date: 24 December 2026

Releases come in three lanes, `alpha`, `beta` and `release`, built by [`release.yml`](../.github/workflows/release.yml) from a commit CI passed, each with `lajush.exe` (Windows x64), `lajush-windows-arm64.exe` (Windows arm64), `lajush-linux-x86_64` and `lajush-linux-aarch64` (Linux), the one-line installers `install.sh` and `install.ps1`, and `SHA256SUMS` covering all six files, and `lajush.sigstore.json`, their build provenance. The arm64/aarch64 programs and the provenance are there from v0.0.11 on; v0.0.10 has the x64/x86_64 programs only. Every program is built and tested on a native runner of its own architecture (`windows-11-arm`, `ubuntu-24.04-arm` in CI; the release build asserts the runner architecture matches the asset), and the installer and updater each select only the native architecture's asset and refuse any other architecture. There is no macOS asset; macOS is not supported and `install.sh` refuses there. macOS support is outside the product scope, not a known limitation or release gate. `lajush --version` names the build: `lajush 0.0.1 (alpha 7, abc1234)`, `(release, …)`, or `(dev)` for a source build.

## Build provenance attestation

Releases from v0.0.11 on are attested before they are
published: the `publish` job of `release.yml` — the only job holding
`contents: write`, `id-token: write` and `attestations: write`; the
workflow's other jobs are read-only — creates a GitHub artifact
attestation (SLSA build provenance, via
`actions/attest-build-provenance` v4.2.2, SHA-pinned) for `lajush.exe`,
`lajush-windows-arm64.exe`, `lajush-linux-x86_64`,
`lajush-linux-aarch64`, `install.sh`, `install.ps1` and `SHA256SUMS`.
Attestation is retried three times with pauses, because Sigstore's
transparency log can fail an upload transiently; if the last try
fails, the job fails and no release is published, so a published
release from this workflow always carries its attestation. It is
published with the release as `lajush.sigstore.json`.

`lajush update` and the automatic updates read that file themselves, with
no GitHub CLI and no sign-in, and take the program's SHA-256 from it, not
from `SHA256SUMS`. An update goes on only when all of this holds:

1. Sigstore's certificate authority signed the certificate in it. Its
   certificate is part of lajush (`src/sigstore-intermediate.crt`).
2. The certificate belongs to this repository's `release.yml` on `dev`, the
   protected branch, and GitHub Actions vouched for that. A copy of the
   workflow on another branch does not count, though `gh` accepts one.
3. The key of that certificate signed the list of files.
4. The list names this system's program.

Otherwise the update is refused, its program is not even downloaded, and
the installed version stays. `lajush verify lajush.sigstore.json <file>...`
does the same for files already downloaded, and the release workflow runs
it with the program it just built, so a release that installed copies
would refuse is not published.

Two things are left out on purpose. The transparency log is not asked: it
makes a wrong certificate visible afterwards, it does not stop one, and
the log's keys change. The certificate's ten minutes of validity are not
compared with a clock, since every update is read later than that. The
authority's certificate runs until October 2031; if Sigstore changes it
before, a lajush released before the change refuses later updates and names
the installer as the way on, since the installer does not depend on it.

A downloaded asset can also be checked with the GitHub CLI, signed in,
pinning both the repository and the signer workflow:

```sh
gh attestation verify <file> -R UntaDotMy/lajush --signer-workflow UntaDotMy/lajush/.github/workflows/release.yml
```

`SHA256SUMS` alone proves integrity, not origin: it is unsigned and
comes from the same release as the assets. The attestation is the
origin proof — it binds the asset digest to this repository's release
workflow identity. v0.0.11 is the first release with one: the check fails for the
assets of an earlier release because they have none, not because they
were tampered with. The installer scripts check
`SHA256SUMS` only: they run where nothing is installed yet that could
read an attestation, and an installation must not need the GitHub CLI or
an account. Do not describe checksum verification as provenance
verification.

## The Linux programs

Both are static: they hold the C library and everything else they need, and
run on any distribution. The release workflow builds them for
`x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`, as CI does,
which also runs its tests on these builds. It fails if a program asks for the
system's loader, or does not run in a folder that has nothing else in it.
v0.0.10 and older need glibc 2.35 or newer.

## Pinned installer bootstrap

The documented one-liners in the README are pinned to the published
v0.0.12 release assets. The bootstrap downloads `install.sh` or
`install.ps1` together with `SHA256SUMS` from
`releases/download/v0.0.12`, requires exactly one checksum entry for the
script, compares the SHA-256 digest, and executes the script only on a
match. A missing, duplicated or mismatching entry, a non-HTTPS download
base, or a failed download aborts before the script runs. Install mode
pins the program to v0.0.12 unless `LAJUSH_VERSION`
is already set; update mode uses `lajush update` with a
checksum-verified download as fallback, and
`LAJUSH_FORCE_DOWNLOAD=1` skips that delegation and downloads the
release directly, still checksum-verified. `LAJUSH_PREFIX` sets
the install prefix (default `~/.local` on Linux,
`%LOCALAPPDATA%\lajush` on Windows); the same value must be set
for update and uninstall to address a non-default install.
Rollback uses `lajush update --rollback`, and uninstall mode
removes the launcher, version tree, PATH entry and temporary
output as before. The pinned release has programs for Windows and Linux,
each for x64 and arm64, and the installer picks the machine's own. macOS
is refused.

The trust boundary is exact: verification proves the script matches the
`SHA256SUMS` published in the same pinned release. `SHA256SUMS` is
unsigned and same-origin, so a release compromised consistently across
script and sums would still verify; residual trust rests on the copied
bootstrap text, TLS, the hosting service and the release publisher. The
installer script does not claim to verify itself after execution has
started. `LAJUSH_BOOTSTRAP_BASE_URL` is a trusted-mirror and testing
override (`https://` or `file://` only); when set without
`LAJUSH_RELEASE_BASE_URL`, the same base is used for the program
download so a mirror stays self-consistent.

Release procedure for the pin: publish the new release first, then bump
the pinned tag in the README one-liners and this section in a follow-up
change, in the same hour. Each one-liner names it twice: in the address of the
installer and as the `LAJUSH_VERSION` of the program;
`e2e-sandbox/installer_test.py` takes the tag from this section and refuses any
other in them. Such a change touches the documentation alone, so it is
[checked in a minute](../CONTRIBUTING.md#changes-to-the-documentation-alone).
Then verify the new one-liners against the published assets. Until that bump lands, the pin keeps installing the
previous published release, which is the intended fail-safe state. The
pin must never point at an unpublished tag or a mutable branch.

## Updating

A release install is versioned. The program on PATH is a launcher (`<prefix>/bin/lajush`, on Windows `lajush.exe`), and each version lives in its own directory under `<prefix>/lib/lajush/<tag>`, with a plain-text file `<prefix>/lib/lajush/current` naming the current tag and `previous` naming the one before it. The launcher reads the pointer and starts the version it names, so every new process is current. Install and update put no `bash` or `sh` on PATH; one that you [put beside the launcher](bash-exe.md) dispatches through the pointer the same way. A single-file install moves into this layout the first time `lajush install` or `lajush update` runs from it (a `dev` build, and a program not in a `bin` directory, stay single-file).

The MCP server looks for a later release of its own lane at most once an hour (and again each hour it keeps running; `LAJUSH_UPDATE_CHECK_SECS` sets the interval in seconds), checks the download against the release's attestation, stages it into its version directory, and swaps the pointer to it at once: the swap is atomic, running processes keep their old version, and every new process is the new one. A running relay server picks the new version up at its next request, including after a rollback to a version it served before; `lajush update` does that at once. `lajush update --rollback` puts the previous version back with the same swap (a second rollback goes forward again). A version whose binary does not answer `--version` is never swapped to (it is probed once per apply), and a swap to the version already current returns without taking the swap lock. A swap-lock holder that is dead, a zombie included, loses the lock at once; a live holder is never displaced. Stale pointer temporary files (`current.tmp-<pid>-<n>`, `previous.tmp-<pid>-<n>`) from a crashed write are swept once their writer is dead. On Windows a child exit code is reported whole, over 255 included. Two processes staging the same release do not both download it: a stage lock is held across the download and the second finds the version staged. A download is bounded overall in the unreleased code (30 minutes and 100 attempts for the program, resuming from the bytes already received while progress continues and giving up after six stagnant attempts; 60 seconds for the release list and the attestation). The published v0.0.10 program and installer assets predate that bound and lack it until a later release. With no pointer file, a staged version is picked by the running version's lane and floor, never across lanes. A relay also picks up bytes changed under an unchanged tag, and `lajush mcp --http` runs the same server-start update step as `lajush mcp`, re-executing on the same address when a staged update applies. `LAJUSH_UPDATE=off` turns updates off. A `dev` build (one not made by `release.yml`) never updates, and `lajush update` says so.

A single-file install keeps updating in place: the checked download waits beside the program as `lajush.exe.update` (`lajush.update` on Linux), and the next server start puts it in the program's place once no other process runs that file, keeps the old program as `<program>.old` until a later start removes it, and goes on as the new one. The `bash`/`sh` copies beside the program are updated with it; a copy elsewhere is not, and a symbolic link follows by itself.

`lajush install` writes the launcher's path into each client's settings, so clients keep launching the current version across updates; `lajush uninstall` takes those entries out again and leaves the install itself on disk. For a clean removal use the installer's uninstall mode (see the README): it runs `lajush uninstall`, then removes the launcher, `<prefix>/lib/lajush`, lajush's own `bash`/`sh` copies, the PATH entry and temporary output. By hand: delete `<prefix>/lib/lajush`, the launcher, and the `bash`/`sh` copies beside it. A single-file install still updates the old way: the download waits beside the program as `lajush.exe.update`, and the next server start puts it in the program's place once no other process runs the same program file.

By default (`LAJUSH_RELAY=off` turns it off), `lajush mcp` is a relay to a core of its own and moves to an update without a restart. Started from the launcher, as every release install is, the core is a child `lajush core` process that runs the pointer's binary. Should it die, the calls that ran are answered with an error that says so, everything they started is ended, and the next call starts a new core. A single program file that runs outside that layout has its first core in the relay process, which saves a process start; every core it moves to is a child. In both cases, once the pointer names a new version, the next request made while no reply is awaited goes to a new core run from that version's binary; a version that waits already when the relay starts is moved to on the client's first request, and a core that does not answer within `LAJUSH_READY_MS` is passed over. Earlier cores stay, so files their replies named stay readable and their background work goes on, at most two of them beside the current core: moving to a further update ends and waits for the oldest, whose background work ends with it, and an old core that dies on its own is reaped on the next request; answers kept in memory start again, and the client keeps the tool list it read first. `LAJUSH_SHARED=on` comes first.

## v0.0.13 status

- In the MCP server a command that reads from or writes to a program beside it,
  as in `cat <(git log)`, ends when the program does. v0.0.11 and v0.0.12 let it
  wait until the call timed out.

## v0.0.12 status

- Installing takes nothing away: no `bash` or `sh` of lajush's on `PATH`, and a
  session that is open keeps its own shell until it has lajush's tools.
- On Linux a worker process waits for the processes that stood for its subshells
  before it says that a command left nothing running.

## v0.0.11 status

- What v0.0.10 left open and v0.0.11 closes: a busy command can be stopped,
  by its time limit, by a cancelled call or by `kill %1`; a command that ends
  itself no longer ends the server; `patch`, `tar` and `unzip` write nothing
  outside their folder; `lajush update` checks where a release was built.
- A core that dies is replaced at the next call, for one client and for all
  that share a core, and takes every program it started along, also those that
  detached themselves and also when it is killed with `KILL`.
- Interactive, login and restricted shells (`bash -i`, `-l`, `-r`), colors and
  links in `ls` and `fd`, and up to 8,192 background jobs in one shell.
- Speed, answers and the comparison with fastsh v2.0.3 are measured in every
  CI run; [Benchmark](benchmark.md) has all numbers of the release.
- Endurance: every CI run ends with 20,000 commands on each arm64 system,
  after which no process may be left and memory may not have grown. A soak
  of 24 hours has not been run.

## v0.0.10 status: fixed, not fixed, and qualified

- Fixed in v0.0.10: #21 outer-host `ENOSPC`/`EPIPE`, D-2 scheduler
  starvation (#24), awk #15-#20 and #36, update/relay hardening (#25),
  resource caps and leak fixes #49-#54, and one-line
  install/update/uninstall for Windows x64 and Linux x86_64 (#55;
  macOS not supported). See the
  [v0.0.10 release notes](../release-notes/v0.0.10.md).
- Startup (#26, closed): the combined gate passed in 3/3 valid Windows
  CI sessions. Startup continues to be optimised and measured, with
  no fixed 5 ms target or claim.
- Benchmark: pinned fastsh v1.5.0 bench run 49633653526 on the exact
  pre-RC head won warm 4/4 and process-cold 4/4 on p50 and p95
  (n=1000 per lane/command, 32,000 samples, 0 failures). Lajush output
  was one character shorter per command, so output was not
  byte-identical.
- Qualified: single-process Windows `lajush run` and in-core MCP shell
  remove worker isolation; hard crash/abort/self-kill can end the
  parent/MCP session and concurrent calls, busy-loop shell threads
  cannot be stopped in-process, and pre-containment/daemonized
  descendants can escape containment. This divergence was accepted
  explicitly before release.
- Endurance scope: a 24-hour soak has not been run and is outside
  the release gate. The recorded shorter run reached 4,991.77 seconds
  and 99,660 operations with 0 errors and no zombies when stopped;
  that is not 24-hour evidence.

## v0.0.9 status: fixed, not fixed, and qualified

- Fixed in v0.0.9: awk flush/finalisation errors on the covered redirect
  paths are reported (exit code 2) instead of swallowed; see the
  [v0.0.9 release notes](../release-notes/v0.0.9.md).
- Not fixed in v0.0.9, tracked as known limitations: #21 outer host
  `ENOSPC`/`EPIPE` output failures may still go unreported (high
  priority, first fix planned after v0.0.9); D-2 scheduler starvation;
  awk #15 pipe streaming/`Broken pipe`, #16 fatal cleanup ordering,
  #17 file/pipe same name, #18 closed fd 1 `EBADF`, #19 multibyte
  character field separator in paragraph mode, #20 `BEGINFILE` before
  cannot-open fatal. The update/relay limitations tracked as #25
  were fixed after v0.0.9 (see above).
  Issues #15–#21 were closed administratively on 14 Dec 2026 and
  reopened the same day so tracking matches the code; closure was never
  evidence of a fix.
- Qualified, not unconditional: F20-1 startup is a qualified pass;
  F20-2 startup passed its ≤1.50x ratio gate (0.9462x) while the
  absolute ≤5.0 ms target was not met and is not claimed.

