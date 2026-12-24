"""Repeats a recorded question about mv until the time is over, and prints what is not as usual."""
import os, subprocess, sys, tempfile, threading, time, collections
EXE = os.path.abspath(sys.argv[1])
END = time.time() + float(sys.argv[2])
ROW = 'mkdir -p t/u; cd t/u; r() { "$@" 2>&1; echo "[$?]"; }; mkdir d; echo 1 > f; r mv f/ d; r mv f d/; r mv d/f/ .; r mv d/f new/; r mv d new/; ls . new; r mv --strip-trailing-slashes new/f/ .; ls'
MANY = 'for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30; do ( mkdir t$i; cd t$i; ' + ROW + ' ); done'
seen, lock = collections.Counter(), threading.Lock()
def work(kind, script):
    n = 0
    while time.time() < END:
        with tempfile.TemporaryDirectory(prefix="mvprobe", ignore_cleanup_errors=True) as folder:
            got = subprocess.run([EXE, "run", "--cap", "0", script], cwd=folder, capture_output=True, stdin=subprocess.DEVNULL)
        n += 1
        text = (got.stdout + got.stderr).decode("utf-8", "replace")
        odd = "subdirectory" in text or "PROBE" in text or got.returncode != 0
        with lock:
            seen[kind, "odd" if odd else "usual"] += 1
            if odd and seen[kind, "odd"] <= 12:
                print("ODD", kind, got.returncode, "|".join(l for l in text.splitlines() if "PROBE" in l or "itself" in l or "cannot move 'd'" in l)[:3000], flush=True)
threads = [threading.Thread(target=work, args=a) for a in [("one", ROW)] * 5 + [("many", MANY)] * 3]
[t.start() for t in threads]; [t.join() for t in threads]
print("SEEN", dict(seen), flush=True)
