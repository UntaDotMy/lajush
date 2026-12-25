"""tokens.py EXE ARG OUT: what a server answers to commands with much to say, and how it answers them a second time."""
import json, os, random, subprocess, sys, tempfile, time
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "tools"))
from bench_fastsh import Mcp
from bench_rivals import make_repository
exe, arg, out = sys.argv[1:4]
root = Path(tempfile.mkdtemp(prefix="tokens-")); make_repository(root)
dice = random.Random(3)
tests = ["", "running 420 tests"] + [f"test module_{n % 17}::case_{n} ... ok" for n in range(420)]
tests[200] = "test module_9::case_198 ... FAILED"
tests += ["", "failures:", "", "---- module_9::case_198 stdout ----", "thread 'module_9::case_198' panicked at src/module_9.rs:88:5:", "assertion `left == right` failed", "  left: 3", " right: 4", "", "", "failures:", "    module_9::case_198", "", "test result: FAILED. 419 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.21s"]
(root / "tests.txt").write_bytes(("\n".join(tests) + "\n").encode())
build = [f"   Compiling crate-{n} v0.{n % 9}.{n % 5}" for n in range(300)]
build[150:150] = ["warning: unused variable: `x`", " --> src/lib.rs:10:9", "  |", "10 |     let x = 5;", "  |         ^ help: if this is intentional, prefix it with an underscore: `_x`", "  |", ""]
build += ["error[E0308]: mismatched types", "  --> src/main.rs:42:18", "   |", "42 |     let y: u32 = \"a\";", "   |            ---   ^^^ expected `u32`, found `&str`", "", "error: could not compile `app` (bin \"app\") due to 1 previous error; 1 warning emitted"]
(root / "build.txt").write_bytes(("\n".join(build) + "\n").encode())
npm = [f"npm warn deprecated package-{n}@{n % 7}.0.{n % 3}: this version is no longer supported" for n in range(60)] + ["", "added 812 packages, and audited 813 packages in 12s", "", "found 0 vulnerabilities"]
(root / "npm.txt").write_bytes(("\n".join(npm) + "\n").encode())
folder = sorted((root / "src").iterdir())[3]
file = sorted(folder.iterdir())[2].relative_to(root).as_posix()
rows = ['grep -rn "parse_10 " src', "grep -rn TODO src", "grep -rn 'parse_1[0-9] ' src", f"grep -n parse_ {file}", "grep -n parse_ long.rs", "rg -n 'parse_10 ' src", "rg TODO src", "grep -rl TODO src", "grep -c '' src/*/*.rs",
        f"cat {file}", "cat long.rs", "head -n 200 long.rs", "sed -n 1,400p long.rs", "tail -n 300 access.log", "cat data.json", "head -c 20000 data.json",
        "ls -la src", f"ls -la src/{folder.name}", "ls -R src", "ls src/*", "find src -type f", "find src -name '*.rs'", "find src -type d", "du -a src", "tree src", "wc -l src/*/*.rs",
        "git status", "git diff long.rs", "git diff --stat", "git log", "git ls-files", "git show --stat HEAD", "diff long.rs long2.rs", "seq 1 5000", "seq 1 200000",
        "cat tests.txt", "cat build.txt", "cat npm.txt", "cat nothere", "ls nothere", "echo hi", "true", "false", "nosuchcommand", "echo a; echo b >&2", "exit 3"]
server = Mcp(exe, arg, root, {})
answers = {}
for row in rows:
    raw = subprocess.run([os.environ.get("BASH_EXE", "bash"), "-c", row], cwd=root, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout
    first = server.call(row)[0]; time.sleep(0.02); again = server.call(row)[0]
    answers[row] = {"raw": raw.decode("utf-8", "replace") if len(raw) < 300000 else len(raw), "size": len(raw), "first": first, "again": again}
answers["run_batch"] = {"raw": "", "size": 0, "first": server.batch(rows[:4] + ["true", "cat npm.txt", "git status"])[0], "again": ""}
server.close()
Path(out).write_text(json.dumps(answers), encoding="utf-8")
for row, it in answers.items(): print(f"{it['size']:9} {len(it['first'].encode()):7} {len(it['again'].encode()):7}  {row}")
