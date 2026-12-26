# Troubleshooting

Status: current for v0.0.11
Owner role: Documentation
Review date: 22 December 2026

| Symptom | Check | Action |
|---|---|---|
| Installer refuses on macOS | Operating system | Use Windows x64/arm64 or Linux x86_64/aarch64; macOS is unsupported and outside the product scope. |
| Installer refuses the architecture | Native architecture (`uname -m`, `PROCESSOR_ARCHITECTURE`) | Only Windows x64/arm64 and Linux x86_64/aarch64 have release assets; the installer never substitutes another architecture's program. The pinned v0.0.10 one-liners are x64/x86_64 only, so arm64/aarch64 waits for the pin to move to a release with those assets. |
| Linux program will not start, `GLIBC_2.35` not found | `lajush --version` | v0.0.10 and older need glibc 2.35 or newer. The programs from v0.0.11 on need no library of the system: install that version. |
| `LAJUSH_VERSION` is refused | Value is not a full release tag (`vX.Y.Z`, `vX.Y.Z-alpha.N` or `vX.Y.Z-beta.N`) | Set `LAJUSH_VERSION` to a published release tag, or unset it to use the pinned release. |
| Download stalls or restarts | Connection and stall bounds: 30 seconds to connect, a 102400 byte-per-second floor over 10 seconds, resume while progress continues, six stagnant attempts, 100 attempts and 30 minutes overall (v0.0.10 and earlier have no such bound) | Check the connection and retry; a resumed download continues from the bytes already received, and the completed file is still checksum-verified before use. |
| Checksum mismatch | Release tag, asset name and `SHA256SUMS` | Stop installation, download from the official release again and verify before retrying. |
| `cannot move … aside`, "being used by another process" (Windows) | Whether a virus scanner reads the new program; v0.0.10 gives up at once | Run the installer or `lajush install` again. Later versions wait up to ten seconds for the file to come free. |
| Searches are quick on one drive and slower on another (Windows) | `fsutil usn queryjournal D:` as an administrator | A drive whose change journal is not active is searched file by file each time. `fsutil usn createjournal m=33554432 a=8388608 D:` as an administrator turns it on for good; the next search but one is as quick as on `C:`. |
| Client does not see lajush | Client restart state and dry-run output | Run client installation dry run, review changes, apply configuration and restart the client. |
| The client's own shell tool is still there after install | `lajush install` again: it names the open programs that it waits for; the file `~/.claude/settings.json.lajush-waiting` | Restart the client. Its own shell is closed once lajush's tools are there, and leaves Claude Code's tool list once no session from before the install runs. |
| A call says that lajush was `killed or crashed while this ran` | A program sent a signal to `$$` or `$PPID`, or the core crashed | Go on: the next call runs in a new core, without the variables and background jobs of the old one. In v0.0.10 the session ended, also for a script's `kill 0`; update. |
| CPU remains busy after timeout | The version: in v0.0.10 any busy command that runs inside lajush goes on; a later one stops | End the core process if necessary; report the command if the version is later. |
| Background process remains | Whether it detached itself (`setsid`, a daemon) and the server still runs; in v0.0.10 also any program whose parent had ended, any of a server that is asked over HTTP, and any of a server that was killed with `KILL` | End the server, which ends what its commands started, or the program itself; report the process ancestry and platform if it outlives a server that ended. |
| Output appears incomplete | Output cap and named complete-output file | Read the named file or increase the cap for the call. |
| Update does not apply | Release lane, update setting and version probe | Check `lajush --version`, update configuration and rollback state. |
| HTTP MCP request is refused | Loopback address, origin, bearer token and session header | Correct the client configuration without exposing the token in logs. |
