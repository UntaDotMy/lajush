# As `bash.exe`

Status: current for v0.0.11
Owner role: Documentation
Review date: 22 December 2026

lajush is for agents, and installing it leaves your own `bash` and `sh` alone. If you want it as your shell too, or a tool of yours is to run it in place of Git Bash, put it beside the installed program under that name:

```bash
ln -s lajush ~/.local/bin/bash        # Linux
```

```powershell
cd "$env:LOCALAPPDATA\lajush\bin"; New-Item -ItemType HardLink bash.exe -Target lajush.exe   # Windows
```

It follows updates, and uninstalling lajush takes it away. To go back to your own shell, delete that file. Versions 0.0.9 to 0.0.11 put `bash` and `sh` there unasked; delete them if you do not use them.

Copied (or linked) as `bash.exe` or `sh.exe`, lajush takes bash's command line, so a tool that runs Git Bash runs lajush with no change on its side: `bash -c '<command>' [name [args]]`, `bash -lc ...`, `bash script.sh args`, or a script on standard input, with option clusters, `-e`, `-u`, `-v`, `-x`, `-o`, `-O`, `-s`, `--posix` and `+x` forms. `-l` reads the profiles (`/etc/profile`, then `~/.bash_profile`, `~/.bash_login` or `~/.profile`; `--noprofile` leaves them out) and `~/.bash_logout` at its end. `-i` is an interactive shell: `~/.bashrc` (or `--rcfile FILE`, `--norc`), prompts from `PS1` and `PS2`, aliases, history, Ctrl-C that ends the command and not the shell, and word of jobs that have ended, on a terminal or on a pipe. `-r` and `--restricted` give a restricted shell: no `cd`, no other `PATH`, no commands by path, no output into files. A script on standard input is read as it runs, so its own `read` gets the lines behind it; `BASH_ENV` names a file to read first; under the name `sh` the shell starts in POSIX mode. MSYS-style paths name drives as in Git Bash: `/c/dir` is `C:\dir`, in `cd`, redirections, globs, program names and the operands of the built-in file commands (`ls`, `cat`, `cp`, `mv`, `rm`, `mkdir`, …), and `pwd -W` prints `C:/dir`. Differences from bash: a loop or list left in the background, such as `(sleep 5; rm x) &`, ends when its shell ends, where bash's goes on (a program left in the background goes on in both); other programs get their arguments as written, with no MSYS path conversion, so `cmd /c dir` works; `cmd //c dir`, `taskkill //F` and the like, as Git Bash needs them, work as well, for Windows' own programs (those below `%SystemRoot%`) get such a switch with one slash. An argument `/dev/null` reaches a program as `NUL` (as Git Bash passes it), and the `/dev/fd/N` that `<(…)` and `>(…)` leave, also behind an option as in `--file=/dev/fd/63`, becomes the path of a temporary file, removed once the program ends. For `<(…)` it holds the command's whole output, so the program starts only once that command has finished; what the program writes to a `>(…)` reaches the command once the program has ended. `/dev/stdin` and its like reach a program as written; built-in commands read them.
