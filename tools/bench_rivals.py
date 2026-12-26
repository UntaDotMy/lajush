#!/usr/bin/env python3
"""The work agents give a shell, timed and checked in lajush and its rivals: whole pieces of it, on a made-up repository of 2,000 files, a log of 200,000 lines and a JSON file. Every answer is compared with the right one, which this script works out itself, so a fast wrong answer counts as wrong and not as fast.
Contenders: lajush with its answer cache off, so that each call does the work; the rival's MCP server as it comes; bash, a process a call; PowerShell 7 and Windows PowerShell 5.1, each kept open, so that their start counts in the last row only; and lajush as an agent gets it, which the verdict leaves out. Method and results: docs/benchmark.md. What a small call costs is timed by bench_fastsh.py."""

import argparse
import functools
import json
import os
import random
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from bench_fastsh import Mcp, WarmShell, snippet, version_probe

FOLDERS, FILES, LOG_LINES, RECORDS = 40, 50, 200_000, 20_000
WORDS = ("parse", "render", "index", "token", "buffer", "route", "event", "cache", "store", "layout", "signal", "worker")
VERDICT_LANES = ("lajush", "fastsh", "bash", "PowerShell 7", "PowerShell 5.1")


def make_repository(root):
    """Writes the files, the same ones each time, and works out the answers.
    @param root: an empty folder. @returns: the facts that the rows are checked against."""
    dice = random.Random(7)
    facts = {"needle": [], "todo": 0, "rust": 0, "bytes": 0}
    for folder in range(FOLDERS):
        place = root / "src" / f"{dice.choice(WORDS)}_{folder}"
        place.mkdir(parents=True)
        for number in range(FILES):
            kind = dice.choice(("rs", "rs", "ts", "py", "md"))
            name = f"{dice.choice(WORDS)}_{number}.{kind}"
            facts["rust"] += kind == "rs"
            lines = []
            for line in range(1, dice.randint(80, 260)):
                a, b = dice.choice(WORDS), dice.choice(WORDS)
                text = f"    let {a}_{line} = {b}({line * 7 % 1000}, &{a}, {dice.randint(0, 9999)});"
                if dice.random() < 0.01:
                    facts["todo"] += 1
                    text += "  // TODO: check"
                if dice.random() < 0.00004:
                    text = f"    needle_in_the_haystack({line});"
                    facts["needle"].append((f"src/{place.name}/{name}", line))
                lines.append(text)
            data = "\n".join(lines) + "\n"
            facts["bytes"] += len(data)
            (place / name).write_bytes(data.encode())
    paths = [f"/api/{word}/{number}" for word in WORDS for number in range(20)]
    weights = [dice.random() ** 3 for _ in paths]
    counts, errors, size = {}, 0, 0
    with open(root / "access.log", "wb") as log:
        for number, path in enumerate(dice.choices(paths, weights, k=LOG_LINES)):
            status = 500 if dice.random() < 0.01 else 200
            sent = dice.randint(100, 9999)
            counts[path] = counts.get(path, 0) + 1
            errors += status == 500
            size += sent
            log.write(f"10.0.{number % 256}.{number % 199} - - [24/Dec/2026:10:{number // 60 % 60:02}:{number % 60:02} +0000] \"GET {path} HTTP/1.1\" {status} {sent}\n".encode())
    most = max(counts, key=counts.get)
    facts["top"] = most, counts[most]
    facts["errors"], facts["sent"] = errors, size
    records = [{"id": n, "name": f"{dice.choice(WORDS)}_{n}", "size": dice.randint(1, 1000), "ok": dice.random() < 0.9} for n in range(RECORDS)]
    (root / "data.json").write_text(json.dumps({"items": records}))
    facts["failed"] = sum(not record["ok"] for record in records)
    long_file = [f"fn {dice.choice(WORDS)}_{n}(x: u32) -> u32 {{ x + {n} }}" for n in range(1, 5001)]
    (root / "long.rs").write_bytes(("\n".join(long_file) + "\n").encode())
    changed = list(long_file)
    for at in dice.sample(range(5000), 25):
        changed[at] = changed[at].replace("x + ", "x * ")
    (root / "long2.rs").write_bytes(("\n".join(changed) + "\n").encode())
    facts["line 2505"] = long_file[2504]
    git = ["git", "-c", "user.name=bench", "-c", "user.email=bench@example.invalid", "-c", "core.autocrlf=false", "-c", "commit.gpgsign=false"]
    subprocess.run([*git, "init", "-q"], cwd=root, check=True)
    subprocess.run([*git, "add", "-A"], cwd=root, check=True, stderr=subprocess.DEVNULL)
    subprocess.run([*git, "commit", "-q", "-m", "first commit"], cwd=root, check=True)
    (root / "long.rs").write_bytes(("\n".join(changed) + "\n").encode())
    return facts


def rows(facts):
    """The work: a name, the command, and what the answer must hold, as patterns.
    @param facts: from make_repository. @returns: a list of (name, command, patterns)."""
    needles = [re.escape(path).replace("/", r"[/\\]") + f"\\D{{1,20}}{line}\\D" for path, line in facts["needle"]]
    path, count = facts["top"]
    return [
        ("search a repository, few hits", "grep -rn needle_in_the_haystack src", needles or [r"^\s*$"]),
        ("search a repository, count hits", "grep -rn TODO src | wc -l", [rf"\b{facts['todo']}\b"]),
        ("files that hold a word", "grep -rl needle_in_the_haystack src | sort", [re.escape(p).replace("/", r"[/\\]") for p, _ in facts["needle"]]),
        ("find files by name", "find . -name '*.rs' -path './src/*' | wc -l", [rf"\b{facts['rust']}\b"]),
        ("list a folder", "ls src | wc -l", [rf"\b{FOLDERS}\b"]),
        ("read part of a long file", "sed -n '2490,2520p' long2.rs", [r"\b2505 \}", r"\b2520 \}"]),
        ("read the end of a log", "tail -n 20 access.log", [r"GET /api/"]),
        ("count errors in a log", "grep -c '\" 500 ' access.log", [rf"\b{facts['errors']}\b"]),
        ("most frequent path in a log", "awk '{c[$7]++} END {for (k in c) print c[k], k}' access.log | sort -rn | head -n 1", [rf"\b{count} {path}\b"]),
        ("sum a column of a log", "awk '{s += $10} END {print s}' access.log", [rf"\b{facts['sent']}\b"]),
        ("sort and count a log", "cut -d' ' -f7 access.log | sort | uniq -c | sort -rn | head -n 1", [rf"\b{count} {path}\b"]),
        ("compare two files", "diff long2.rs long.rs && echo same", [r"\bsame\b"]),
        ("a loop in the shell", "s=0; for i in $(seq 1 1000); do s=$((s + i)); done; echo $s", [r"\b500500\b"]),
        ("git status", "git status --short", [r"M long\.rs"]),
        ("git log", "git log --oneline -n 5", [r"first commit"]),
        ("a job left in the background", "sleep 5 & echo done", [r"\bdone\b"]),
        ("long output", "seq 1 200000", [r"\b1\b", r"200000|cut|trunc|omitted|saved|spill"]),
    ]


BATCH = [f"sleep 0.2; echo $((1000 + {n}))" for n in range(10)]
QUESTIONS = ("search a repository, few hits", "search a repository, count hits", "files that hold a word", "find files by name", "list a folder",
             "read part of a long file", "read the end of a log", "count errors in a log", "compare two files", "a loop in the shell")
SEARCH = "Get-ChildItem src -Recurse -File | Select-String -CaseSensitive -SimpleMatch"
POWERSHELL = {
    "search a repository, few hits": SEARCH + " needle_in_the_haystack | ForEach-Object { \"$($_.Path):$($_.LineNumber):$($_.Line)\" }",
    "search a repository, count hits": f"({SEARCH} TODO | Measure-Object).Count",
    "files that hold a word": SEARCH + " -List needle_in_the_haystack | ForEach-Object Path | Sort-Object",
    "find files by name": "(Get-ChildItem src -Recurse -File -Filter *.rs | Measure-Object).Count",
    "list a folder": "(Get-ChildItem src | Measure-Object).Count",
    "read part of a long file": "Get-Content long2.rs -TotalCount 2520 | Select-Object -Skip 2489",
    "read the end of a log": "Get-Content access.log -Tail 20",
    "count errors in a log": "(Select-String -CaseSensitive -SimpleMatch '\" 500 ' access.log | Measure-Object).Count",
    "most frequent path in a log": "$c = @{}; foreach ($l in [IO.File]::ReadLines(\"$PWD/access.log\")) { $c[$l.Split(' ')[6]]++ }; "
    "$c.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 1 | ForEach-Object { \"$($_.Value) $($_.Key)\" }",
    "sum a column of a log": "$s = 0; foreach ($l in [IO.File]::ReadLines(\"$PWD/access.log\")) { $s += [int]$l.Split(' ')[9] }; $s",
    "sort and count a log": "[IO.File]::ReadLines(\"$PWD/access.log\") | ForEach-Object { $_.Split(' ')[6] } | Group-Object -NoElement | "
    "Sort-Object Count -Descending | Select-Object -First 1 | ForEach-Object { \"$($_.Count) $($_.Name)\" }",
    "compare two files": "if (Compare-Object (Get-Content long2.rs) (Get-Content long.rs)) { 'differ' } else { 'same' }",
    "a loop in the shell": "$s = 0; foreach ($i in 1..1000) { $s += $i }; $s",
    "a job left in the background": "$null = Start-Job { Start-Sleep 5 }; 'done'",
    "long output": "1..200000",
    **{command: f"Start-Sleep -Milliseconds 200; {1000 + n}" for n, command in enumerate(BATCH)},
}


class Bash:
    """bash as an agent's own tool runs it: a process a call."""

    def __init__(self, exe, cwd):
        """@param exe: bash. @param cwd: the repository."""
        self.exe, self.cwd = exe, cwd

    def call(self, command):
        """@param command: a command line."""
        done = subprocess.run([self.exe, "-c", command], cwd=self.cwd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=120)
        return done.stdout.decode("utf-8", "replace"), done.returncode not in (0, 1), None

    def batch(self, commands):
        """@param commands: command lines, run one after another as there is no batch."""
        return "".join(self.call(command)[0] for command in commands), False, None

    def close(self):
        """Nothing is left open."""


class PowerShell:
    """PowerShell, kept open: the work is timed and not its start."""

    def __init__(self, exe, cwd, asked):
        """@param exe: the program. @param cwd: the repository. @param asked: the command for each bash command; one that is not there is the same in both."""
        self.asked = asked
        self.shell = WarmShell([exe, "-NoProfile", "-NonInteractive", "-Command", "-"], cwd, "pwsh")

    def call(self, command):
        """@param command: the command line that bash gets."""
        return self.shell.call(self.asked.get(command, command))

    def batch(self, commands):
        """@param commands: command lines, run one after another as there is no batch."""
        return "".join(self.call(command)[0] for command in commands), False, None

    def close(self):
        """Ends it."""
        self.shell.close()


class Changes:
    """What other programs do to the repository between two calls. Each step has a word of its own that no file held before."""

    def __init__(self, root):
        """@param root: the repository."""
        self.folder = root / "src" / "changes"
        self.folder.mkdir()
        self.file, self.moved = self.folder / "held.rs", self.folder / "moved.rs"
        self.log = open(self.folder / "server.log", "ab", buffering=0)

    def begin(self, old):
        """The files as a server sees them first. @param old: the word they hold."""
        self.moved.unlink(missing_ok=True)
        (self.folder / "new.rs").unlink(missing_ok=True)
        self.file.write_bytes(f"let a = {old};\n".encode())

    def steps(self):
        """@returns: a list of (name, what is done with the new word, whether the old word is still there)."""
        return [
            ("a file is written anew", self.write, False),
            ("a line is added to a file", self.add, True),
            ("a file is written anew and keeps its size and time", self.write_same, False),
            ("a new file", self.create, True),
            ("a file is deleted", self.delete, False),
            ("a file is renamed and another takes its name", self.swap, True),
            ("a program writes to the log that it has open", self.write_log, True),
        ]

    def write(self, new):
        """@param new: the new word."""
        self.file.write_bytes(f"let changed = {new};\n".encode())

    def add(self, new):
        """@param new: the new word."""
        with open(self.file, "ab") as file:
            file.write(f"let b = {new};\n".encode())

    def write_same(self, new):
        """@param new: the new word."""
        was = self.file.stat()
        self.file.write_bytes(f"let a = {new};\n".encode())
        os.utime(self.file, ns=(was.st_atime_ns, was.st_mtime_ns))

    def create(self, new):
        """@param new: the new word."""
        (self.folder / "new.rs").write_bytes(f"let c = {new};\n".encode())

    def delete(self, new):
        """@param new: a word that is nowhere."""
        self.file.unlink()

    def swap(self, new):
        """@param new: the new word."""
        self.file.rename(self.moved)
        self.file.write_bytes(f"let a = {new};\n".encode())

    def write_log(self, new):
        """@param new: the new word."""
        self.log.write(f"error {new}\n".encode())

    def close(self):
        """Lets go of the log."""
        self.log.close()


def ask_after_changes(root, servers, order, rounds):
    """Asks each lane for two words before and at once after each change, as an agent does that has just edited a file.
    @param root: the repository. @param servers: a lane's server, by name. @param order: the lanes. @param rounds: how often. @returns: a list of (name, right answers by lane, a wrong one by lane)."""
    changes, results, number = Changes(root), [], 0

    def ask(lane, command):
        """The answer, or what went wrong instead of it. @param lane: whose. @param command: the command line."""
        text, _, _, fault = timed(servers[lane].call, command)
        return fault or text

    for name, change, stays in changes.steps():
        right, wrong = dict.fromkeys(order, 0), {}
        for _ in range(rounds):
            for lane in order:
                number += 1
                old, new = f"was_{number:06}", f"now_{number:06}"
                changes.begin(old)
                command = f"grep -rhoE '(was|now)_{number:06}' src"
                for _ in range(3):
                    ask(lane, command)
                change(new)
                text = ask(lane, command)
                is_new = (new in text) == (name != "a file is deleted")
                if is_new and (old in text) == stays:
                    right[lane] += 1
                else:
                    wrong[lane] = snippet(text, 200)
        results.append((name, right, wrong))
        print("after a change:", name, right, wrong, flush=True)
    changes.close()
    return results


def is_right(text, failed, patterns):
    """@param text: an answer. @param failed: whether the tool called it an error. @param patterns: what it must hold."""
    return not failed and all(re.search(pattern, text, re.M) for pattern in patterns)


def running(exe):
    """The processes of a program: their numbers, those that started them, and the memory they use, in KB. Another program of the same name is none of them.
    @param exe: the program's full path."""
    if os.name == "nt":
        wanted = "Get-CimInstance Win32_Process | Where-Object ExecutablePath -eq $env:BENCH_EXE | ForEach-Object { '{0} {1} {2}' -f $_.ProcessId, $_.ParentProcessId, $_.WorkingSetSize }"
        listed = subprocess.run(["powershell", "-NoProfile", "-Command", wanted], capture_output=True, text=True, env={**os.environ, "BENCH_EXE": exe}, check=True).stdout
        return {int(own): (int(parent), int(size) / 1024) for own, parent, size in map(str.split, listed.splitlines())}
    found = {}
    for status in Path("/proc").glob("[0-9]*/status"):
        try:
            if os.readlink(status.with_name("exe")) == exe:
                text = status.read_text()
                found[int(status.parent.name)] = int(re.search(r"PPid:\s+(\d+)", text)[1]), int(re.search(r"VmRSS:\s+(\d+)", text)[1])
        except (OSError, TypeError):
            continue
    return found


def memory(exe, server):
    """The memory in use by one server, in MB, and how many processes that is: it and those of the same program that it started. Another server of that program is not counted.
    @param exe: the program's full path. @param server: the number of the server's process."""
    found = running(exe)
    own = {server} & found.keys()
    while more := {number for number, (parent, _) in found.items() if parent in own} - own:
        own |= more
    return sum(found[number][1] for number in own) / 1024, len(own)


def timed(work, lane):
    """@param work: a call. @param lane: the lane it is made in. @returns: what it returned, and its time in ms."""
    begun = time.perf_counter_ns()
    try:
        text, failed, _ = work(lane)
    except Exception as fault:
        return "", True, (time.perf_counter_ns() - begun) / 1e6, f"{type(fault).__name__}: {fault}"
    return text, failed, (time.perf_counter_ns() - begun) / 1e6, None


def verdict(cells):
    """won: lajush's slowest round beats every rival's fastest. lost: its fastest is slower than some rival's slowest. A rival with a wrong answer is beaten.
    @param cells: the rounds of each lane; None for a wrong answer."""
    ours = cells["lajush"]
    if ours is None:
        return "wrong"
    others = [cells[lane] for lane in VERDICT_LANES[1:] if cells.get(lane)]
    if all(max(ours) < min(other) for other in others):
        return "won"
    if any(min(ours) > max(other) for other in others):
        return "lost"
    faster = all(statistics.median(ours) <= statistics.median(other) for other in others)
    return "ahead" if faster else "behind"


def main():
    """Runs all of it, and writes the results as Markdown and JSON."""
    ap = argparse.ArgumentParser()
    ap.add_argument("--lajush", required=True)
    ap.add_argument("--fastsh")
    ap.add_argument("--bash", default=r"C:\Program Files\Git\bin\bash.exe" if os.name == "nt" else "/bin/bash")
    ap.add_argument("--pwsh", help="PowerShell 7")
    ap.add_argument("--powershell", help="Windows PowerShell 5.1")
    ap.add_argument("--rounds", type=int, default=7)
    ap.add_argument("--out", default="bench-out")
    args = ap.parse_args()
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    lajush, fastsh = str(Path(args.lajush).resolve()), args.fastsh and str(Path(args.fastsh).resolve())
    root = Path(tempfile.mkdtemp(prefix="lajush-rivals-"))
    facts = make_repository(root)
    does_work = {"LAJUSH_CACHE": "off", "LAJUSH_SAME_MIN": "off"}
    makers = {
        "lajush": lambda: Mcp(lajush, "command", root, does_work),
        "bash": lambda: Bash(args.bash, root),
        "lajush, cache on": lambda: Mcp(lajush, "command", root, {}),
    }
    if fastsh:
        makers["fastsh"] = lambda: Mcp(fastsh, "cmd", root, {})
    asked = {command: POWERSHELL.get(name, command) for name, command, _ in rows(facts)} | {command: POWERSHELL[command] for command in BATCH}
    for lane, exe in (("PowerShell 7", args.pwsh), ("PowerShell 5.1", args.powershell)):
        if exe:
            makers[lane] = functools.partial(PowerShell, exe, root, asked)
    order = [lane for lane in (*VERDICT_LANES, "lajush, cache on") if lane in makers]
    results = []

    def compare(name, command, work, patterns, tidy=lambda: None):
        """Times one row in every lane, in turns, and adds it to the results. @param name: the row. @param command: shown. @param work: runs it in a lane. @param patterns: what the answer must hold. @param tidy: is done after each answer, and not timed."""
        cells, notes, sizes = {}, {}, {}
        for lane in order:
            text, failed, _, fault = timed(work, lane)
            tidy()
            cells[lane] = [] if is_right(text, failed, patterns) else None
            sizes[lane] = len(text.encode("utf-8", "replace"))
            if cells[lane] is None:
                notes[lane] = fault or snippet(text, 300)
        for turn in range(args.rounds):
            for lane in order[turn % len(order):] + order[:turn % len(order)]:
                if cells[lane] is None:
                    continue
                text, failed, ms, fault = timed(work, lane)
                tidy()
                if is_right(text, failed, patterns) or lane == "lajush, cache on" and not failed:
                    cells[lane].append(ms)
                else:
                    cells[lane], notes[lane] = None, fault or snippet(text, 300)
        results.append({"name": name, "command": command, "ms": cells, "bytes": sizes, "wrong": notes, "verdict": verdict(cells)})
        print(name, results[-1]["verdict"], {lane: cell and round(statistics.median(cell), 2) for lane, cell in cells.items()}, notes, flush=True)

    servers = {lane: makers[lane]() for lane in order}
    for name, command, patterns in rows(facts):

        def call(lane, command=command):
            """One command. @param lane: whose server runs it. @param command: the command line."""
            return servers[lane].call(command)

        compare(name, command, call, patterns)

    def batch(lane, commands=BATCH):
        """Ten commands. @param lane: whose server runs them. @param commands: the command lines."""
        return servers[lane].batch(commands)

    questions = [(command, patterns) for name, command, patterns in rows(facts) if name in QUESTIONS]
    compare("ten questions at once", "run_batch of ten rows above: searches, a list, parts of files, counts, a loop",
            functools.partial(batch, commands=[command for command, _ in questions]), [pattern for _, patterns in questions for pattern in patterns])
    compare("ten commands at once", "run_batch of 10 × `sleep 0.2`", batch, [rf"\b{1000 + n}\b" for n in range(10)])
    asked_again = [lane for lane in order if not lane.startswith("PowerShell")]
    after = ask_after_changes(root, servers, asked_again, args.rounds)
    used = {lane: memory(exe, servers[lane].child.pid) for lane, exe in (("lajush", lajush), ("lajush, cache on", lajush), ("fastsh", fastsh)) if exe}
    for server in servers.values():
        server.close()

    started = []

    def first_call(lane):
        """A new server's start and first answer. @param lane: whose."""
        started.append(makers[lane]())
        return started[-1].call(rows(facts)[0][1])

    def close_started():
        """Ends the server that gave the last answer: nobody waits for that."""
        while started:
            started.pop().close()

    compare("a new server's first search", rows(facts)[0][1], first_call, rows(facts)[0][2], close_started)
    time.sleep(7)
    left = {lane: len(running(exe)) for lane, exe in (("lajush", lajush), ("fastsh", fastsh)) if exe}

    versions = {"lajush": version_probe([lajush, "--version"]), "bash": version_probe([args.bash, "--version"])}
    if fastsh:
        versions["fastsh"] = version_probe([fastsh, "--version"])
    for lane, exe in (("PowerShell 7", args.pwsh), ("PowerShell 5.1", args.powershell)):
        if exe:
            versions[lane] = version_probe([exe, "-NoProfile", "-NonInteractive", "-Command", "$PSVersionTable.PSVersion.ToString()"])
    shown = ["| work | command | " + " | ".join(order) + " | verdict |", "|---|---|" + "---:|" * len(order) + "---|"]
    for row in results:
        cells = []
        for lane in order:
            rounds = row["ms"][lane]
            cells.append(f"{statistics.median(rounds):.2f} ({min(rounds):.2f}–{max(rounds):.2f}), {row['bytes'][lane]:,} B" if rounds else "wrong answer")
        shown.append(f"| {row['name']} | `{row['command'].replace('|', chr(92) + '|')}` | " + " | ".join(cells) + f" | {row['verdict']} |")
    tally = {word: sum(row["verdict"] == word for row in results) for word in ("won", "ahead", "behind", "lost", "wrong")}
    shown += ["", f"{len(results)} pieces of work: " + ", ".join(f"{count} {word}" for word, count in tally.items() if count) + ".",
              "Memory after the work: " + ", ".join(f"{lane} {size:.1f} MB in {number} process(es)" for lane, (size, number) in used.items()) + ".",
              "Processes left 7 s after the servers were closed: " + ", ".join(f"{lane} {number}" for lane, number in left.items()) + ".",
              "", "Right answers to a search made at once after another program's change:", "",
              "| change | " + " | ".join(asked_again) + " |", "|---|" + "---:|" * len(asked_again),
              *(f"| {name} | " + " | ".join(f"{right[lane]} of {args.rounds}" for lane in asked_again) + " |" for name, right, _ in after), "",
              f"Versions: {versions}. Repository: {FOLDERS * FILES:,} files, {facts['bytes']:,} bytes. Median (fastest–slowest) of {args.rounds} rounds in ms, and the bytes of the answer."]
    table = "\n".join(shown) + "\n"
    (out / "rivals.md").write_text(table, encoding="utf-8")
    (out / "rivals.json").write_text(json.dumps({"versions": versions, "results": results, "memory": used, "left": left, "after": after}, indent=1), encoding="utf-8")
    sys.stdout.buffer.write(table.encode())
    shutil.rmtree(root, ignore_errors=True)
    return 1 if tally["wrong"] or any(right["lajush"] < args.rounds or right["lajush, cache on"] < args.rounds for _, right, _ in after) else 0


if __name__ == "__main__":
    sys.exit(main())
