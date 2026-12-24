"""Times pieces of a search in the bench's repository, with what the program notes of itself."""
import os, subprocess, sys, tempfile, time
from pathlib import Path
sys.path.insert(0, "tools")
import bench_rivals as b
exe = os.path.abspath(sys.argv[1])
root = Path(tempfile.mkdtemp(prefix="lajush-speed-"))
b.make_repository(root)
print("folders", sum(1 for _ in os.walk(root)), "of them .git", sum(1 for _ in os.walk(root / ".git")), flush=True)
for text in ["true", "grep -rn needle_in_the_haystack src", "grep -rl needle_in_the_haystack src", "grep -r --include=*.none x src", "grep -rn TODO src | wc -l", "find src -name '*.rs' | wc -l",
             "find . -name '*.rs' -path './src/*' | wc -l", "find .git -name '*.rs' | wc -l", "find . -name '*.rs' | wc -l", "find . > /dev/null", "find src | wc -l", "ls -R . > /dev/null", "cat src/*/* > /dev/null", "wc -c src/*/* > /dev/null"]:
    script = "t() { local a=$EPOCHREALTIME; { " + text + "; } > /dev/null; local e=$EPOCHREALTIME; echo $(( ${e/./} - ${a/./} )); }; for i in 1 2 3 4 5 6 7 8 9; do t; done"
    got = subprocess.run([exe, "run", "--cap", "0", script], cwd=root, capture_output=True, stdin=subprocess.DEVNULL, env={**os.environ, "LAJUSH_CACHE": "off"}, timeout=120)
    times = got.stdout.decode().split()
    notes = got.stderr.decode("utf-8", "replace").splitlines()
    print("SPEED", text, "| us:", " ".join(times), flush=True)
    for line in notes[-6:]:
        print("   ", line, flush=True)
