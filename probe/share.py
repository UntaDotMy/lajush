"""Times the same searches in lajush's server by itself, beside other servers, and in `lajush run`. @param argv: lajush and fastsh."""
import os, statistics, subprocess, sys, tempfile, time
from pathlib import Path
sys.path.insert(0, "tools")
import bench_rivals as b
lajush, fastsh = map(os.path.abspath, sys.argv[1:3])
root = Path(tempfile.mkdtemp(prefix="lajush-share-"))
b.make_repository(root)
WORK = ["true", "grep -rn needle_in_the_haystack src", "find . -name '*.rs' -path './src/*' | wc -l", "find .git | wc -l", "sleep 0.02", "cat src/*/* | wc -c"]
OFF = {"LAJUSH_CACHE": "off", "LAJUSH_SAME_MIN": "off"}
def show(name, call, pause=0):
    for text in WORK:
        times = []
        for _ in range(12):
            time.sleep(pause)
            begun = time.perf_counter_ns(); got = call(text); times.append((time.perf_counter_ns() - begun) / 1e6)
        print(f"SHARE {name:34} {statistics.median(times):8.2f} {min(times):8.2f} {max(times):8.2f}  {text}", flush=True)
def server(env): return b.Mcp(lajush, "command", root, env)
def inner(env):
    def call(text):
        script = "t() { local a=$EPOCHREALTIME; { " + text + "; } > /dev/null; local e=$EPOCHREALTIME; echo $(( ${e/./} - ${a/./} )); }; for i in 1 2 3 4 5 6 7 8 9; do t; done"
        return subprocess.run([lajush, "run", "--cap", "0", script], cwd=root, capture_output=True, stdin=subprocess.DEVNULL, env={**os.environ, **env}).stdout.split()
    for text in WORK: print("SHARE run", " ".join(x.decode() for x in call(text)), text, flush=True)
inner(OFF)
one = server(OFF); show("server alone", one.call); show("server alone, a pause before", one.call, 0.3)
for text in WORK: print("SHARE in the server", one.call("t() { local a=$EPOCHREALTIME; { " + text + "; } > /dev/null; local e=$EPOCHREALTIME; echo $(( ${e/./} - ${a/./} )); }; for i in 1 2 3 4 5 6 7 8 9; do t; done")[0].split()[:9], text, flush=True)
two = server({}); two.call(WORK[1]); show("beside a second lajush", one.call)
two.close()
other = b.Mcp(fastsh, "cmd", root, {})
show("beside fastsh, not asked yet", one.call)
for text in WORK[1:4]: other.call(text)
show("beside fastsh, asked", one.call); inner(OFF)
show("fastsh", other.call)
other.close(); time.sleep(2); show("after fastsh", one.call)
one.close()
for value in ("on",):
    third = server({**OFF, "LAJUSH_RELAY": "off"}); show("server without a relay", third.call); third.close()
