#!/usr/bin/env python3
"""Times the same commands in warm lajush MCP servers and in a new native bash each, and compares what they print. @param argv: see --help."""

import argparse
import json
import os
import platform
import random
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

NATIVE = "bash"
SMALL = [
    "true", "echo hello", "head -5 small.txt", "sed -n 5p small.txt", "grep -n 'word1 ' small.txt", "cat small.txt | tail -5",
    "ls", "jq -c .a small.json", "awk '{print $2}' small.txt | sort | uniq -c | sort -rn | head -3", "find . -name '*.json'",
]
LARGE = [
    "wc big.txt", "grep -c word1 big.txt", "rg -c word1 big.txt", "sort big.txt | tail -1", "sort -n big.txt | tail -1",
    "sort -k2,2 -u big.txt | wc -l", "cut -d' ' -f2 big.txt | sort | uniq -c | sort -rn | head -3",
    "awk '{s += $1} END {print s}' big.txt", "awk '{n[$2]++} END {print length(n)}' big.txt", "sed 's/word/w/' big.txt | tail -1",
    "tr a-z A-Z < big.txt | tail -1", "jq -c .a big.json | tail -1", "jq -s 'map(.a) | add' big.json", "gzip -c big.txt | gunzip | wc -c",
    "diff big.txt big.txt; echo $?", "find /usr/share/doc | wc -l", "seq 1000000 | tail -1",
]
PROGRAMS = [
    "i=0; while [ $i -lt 20000 ]; do i=$((i+1)); done; echo $i", "for i in {1..200}; do echo $i | cat; done | tail -1",
    "for f in {1..100}; do basename /a/$f.txt .txt; done | tail -1", "seq 1000 | xargs -n1 echo | tail -1",
    "seq 100 | xargs -n1 /bin/echo | tail -1", "for i in {1..50}; do x=$(expr $i + 1); done; echo $x",
]


def make_files(folder):
    """Writes the same files for the same Python version. @param folder: where to."""
    rng = random.Random(1)
    for name, rows in (("small", 300), ("big", 400_000)):
        with open(folder / f"{name}.txt", "w", encoding="ascii") as text:
            text.writelines(f"{rng.randrange(10**9)} word{rng.randrange(5000)} {row}\n" for row in range(rows))
        with open(folder / f"{name}.json", "w", encoding="ascii") as text:
            text.writelines('{"a":%d,"b":"x%d","c":[1,2,%d]}\n' % (row, rng.randrange(1000), row) for row in range(rows * 3 // 10))


class Server:
    """One warm MCP server that answers nothing from memory."""

    def __init__(self, program, folder):
        """@param program: a lajush. @param folder: where its commands run."""
        env = {"PATH": os.environ["PATH"], "HOME": str(folder), "LC_ALL": "C.UTF-8", "LAJUSH_CACHE": "off", "LAJUSH_SAME_MIN": "off",
               "LAJUSH_UPDATE": "off"}
        self.process = subprocess.Popen([program, "mcp"], cwd=folder, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.DEVNULL, text=True)
        self.calls = 0
        self.ask("initialize", {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "bench-work", "version": "0"}})
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})

    def send(self, message):
        """@param message: what to send."""
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()

    def ask(self, method, params):
        """@param method: the method. @param params: its parameters. @returns the result."""
        self.calls += 1
        self.send({"jsonrpc": "2.0", "id": self.calls, "method": method, "params": params})
        while line := self.process.stdout.readline():
            reply = json.loads(line)
            if reply.get("id") == self.calls:
                return reply["result"]
        raise RuntimeError("the MCP server ended")

    def run(self, command):
        """@param command: a command line. @returns its time in ms, and what it printed without the status line."""
        start = time.perf_counter()
        result = self.ask("tools/call", {"name": "run", "arguments": {"command": command}})
        took = (time.perf_counter() - start) * 1000
        return took, result["content"][0]["text"].rpartition("[exit ")[0].rstrip("\n")

    def close(self):
        """Ends the server."""
        self.process.stdin.close()
        self.process.wait(timeout=10)


def run_native(command, folder):
    """@param command: a command line. @param folder: where it runs. @returns its time in ms, and what it printed."""
    env = {"PATH": os.environ["PATH"], "HOME": str(folder), "LC_ALL": "C.UTF-8"}
    start = time.perf_counter()
    done = subprocess.run([NATIVE, "-c", command], cwd=folder, env=env, capture_output=True, text=True, check=False)
    return (time.perf_counter() - start) * 1000, done.stdout.rstrip("\n")


def measure(command, runners, rounds):
    """@param command: a command line. @param runners: by name, what runs one. @param rounds: how often. @returns the median times, and who printed something else than native."""
    times = {name: [] for name in runners}
    printed = {}
    for turn in range(rounds + 1):
        names = list(runners)
        for name in names[turn % len(names):] + names[: turn % len(names)]:
            took, printed[name] = runners[name](command)
            if turn:
                times[name].append(took)
    return {name: statistics.median(took) for name, took in times.items()}, [name for name in runners if printed[name] != printed[NATIVE]]


def main():
    """Prints a table in Markdown; status 1 where the first lajush named prints something else than native."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lajush", nargs="+", metavar="NAME=PROGRAM", help="a lajush and its name in the table; the newest first")
    parser.add_argument("--rounds", type=int, default=9, help="samples of each command (default 9), after one that is not counted")
    options = parser.parse_args()
    programs = dict(item.split("=", 1) for item in options.lajush)
    newest = next(iter(programs))
    wrong = 0
    print(f"{platform.platform()}, {os.cpu_count()} processors, load {os.getloadavg()[0]:.2f}, {options.rounds} rounds\n")
    with tempfile.TemporaryDirectory(prefix="bench-work-") as name:
        folder = Path(name)
        make_files(folder)
        servers = {name: Server(program, folder) for name, program in programs.items()}
        runners = {name: server.run for name, server in servers.items()}
        # @param command: a command line.
        runners[NATIVE] = lambda command: run_native(command, folder)
        for title, commands in (("Small", SMALL), ("400,000 lines", LARGE), ("Many commands", PROGRAMS)):
            print(f"| {title} | " + " | ".join(runners) + " | |\n|---|" + "---:|" * len(runners) + "---|")
            for command in commands:
                times, other = measure(command, runners, options.rounds)
                wrong += newest in other
                cells = " | ".join(f"{times[name]:.2f}" if times[name] < 10 else f"{times[name]:.0f}" for name in runners)
                print(f"| `{command.replace('|', chr(92) + '|')}` | {cells} | {'other output: ' + ', '.join(other) if other else ''} |", flush=True)
            print()
        for server in servers.values():
            server.close()
    return wrong > 0


if __name__ == "__main__":
    sys.exit(main())
