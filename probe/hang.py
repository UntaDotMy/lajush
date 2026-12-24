"""Asks as the benchmark does, until something hangs. A temporary probe."""
import os
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "tools"))
import bench_fastsh
import bench_rivals as rivals
from bench_fastsh import Mcp

kind, lajush, fastsh, minutes = sys.argv[1], str(Path(sys.argv[2]).resolve()), sys.argv[3], float(sys.argv[4])
os.environ["LAJUSH_BENCH_ON_HANG"] = str(Path(__file__).resolve().parent / "stacks.py")
end = time.monotonic() + minutes * 60
root = Path(tempfile.mkdtemp(prefix="lajush-rivals-"))
facts = rivals.make_repository(root)
work = {"LAJUSH_CACHE": "off", "LAJUSH_SAME_MIN": "off"}
servers = {"lajush": Mcp(lajush, "command", root, work), "lajush, cache on": Mcp(lajush, "command", root, {})}
if fastsh != "-":
    servers["fastsh"] = Mcp(str(Path(fastsh).resolve()), "cmd", root, {})
for server in servers.values():
    server.patience.seconds = 40
order = list(servers)
hung = []
def ask(lane, call, what):
    text, failed, ms, fault = rivals.timed(call, what)
    if fault:
        print(time.strftime("%H:%M:%S"), kind, lane, str(what)[:80], fault, flush=True)
        hung.append(lane)
    return text
turn = 0
if kind in ("idle", "rows"):
    for name, command, patterns in rivals.rows(facts):
        if "background" in name or kind == "idle" and not command.startswith("grep"):
            continue
        for _ in range(6):
            for lane in order:
                ask(lane, servers[lane].call, command)
        print(time.strftime("%H:%M:%S"), name, flush=True)
if kind == "idle":
    time.sleep(325)
while time.monotonic() < end and not hung:
    turn += 1
    if kind in ("idle", "rows", "batch"):
        for lane in order:
            ask(lane, servers[lane].batch, rivals.BATCH)
            for _ in range(5):
                ask(lane, servers[lane].call, "grep -rhoE '(was|now)_000001' src")
    if kind != "batch":
        print(time.strftime("%H:%M:%S"), turn, [right for _, right, _ in rivals.ask_after_changes(root, servers, order, 3)], flush=True)
        for file in (root / "src" / "changes").iterdir():
            file.unlink()
        (root / "src" / "changes").rmdir()
print(kind, "turns", turn, "hung", hung, flush=True)
for server in servers.values():
    server.close()
sys.exit(1 if hung else 0)
