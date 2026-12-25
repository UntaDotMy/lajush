"""Runs short commands over and over until one does not end. A temporary probe."""
import os
import subprocess
import sys
import time
from pathlib import Path

exe, minutes = str(Path(sys.argv[1]).resolve()), float(sys.argv[2])
stacks = str(Path(__file__).resolve().parent / "stacks.py")
end = time.monotonic() + minutes * 60
CASES = [
    (["run", "echo before; kill -9 $$; echo after"], "LAJUSH_FORCE_SINGLE_PROCESS", 137),
    (["run", "echo before; kill -9 $$; echo after"], "LAJUSH_FORCE_WORKER", 137),
    (["run", "echo before; kill -TERM $$; echo after"], "LAJUSH_FORCE_SINGLE_PROCESS", 143),
    (["run", "echo hi; exit 3"], "LAJUSH_FORCE_SINGLE_PROCESS", 3),
    (["run", "echo hi | cat; (exit 4)"], "LAJUSH_FORCE_SINGLE_PROCESS", 4),
]
turns, worst = 0, 0
while time.monotonic() < end:
    turns += 1
    for args, way, status in CASES:
        env = dict(os.environ, **{way: "1"})
        start = time.monotonic()
        child = subprocess.Popen([exe, *args], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
        try:
            out, err = child.communicate(timeout=15)
        except subprocess.TimeoutExpired:
            print("HUNG at turn", turns, args, way, flush=True)
            shown = subprocess.run([sys.executable, stacks, str(child.pid)], capture_output=True, text=True, errors="replace")
            print(shown.stdout, shown.stderr, flush=True)
            sys.exit(1)
        worst = max(worst, time.monotonic() - start)
        if child.returncode != status:
            print("status", child.returncode, args, way, out, err, flush=True)
            sys.exit(1)
print("turns", turns, "slowest", round(worst, 3), flush=True)
