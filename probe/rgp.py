"""Where the time of `rg` goes: `rgp.py LAJUSH FASTSH`, both warm, one command after the other."""
import os, statistics, sys, tempfile, time
sys.path.insert(0, 'tools')
import bench_rivals as b
from pathlib import Path
from bench_fastsh import Mcp
off = {"LAJUSH_CACHE": "off", "LAJUSH_SAME_MIN": "off"}
CMDS = """true
grep -rn needle_in_the_haystack src
rg -n needle_in_the_haystack src
rg --no-ignore-parent -n needle_in_the_haystack src
rg --no-ignore -n needle_in_the_haystack src
rg -uu -n needle_in_the_haystack src
rg -j1 -n needle_in_the_haystack src
rg -n needle_in_the_haystack src/buffer_10
rg --no-ignore -n needle_in_the_haystack src/buffer_10
grep -rn needle_in_the_haystack src/buffer_10
rg TODO src -c | wc -l
rg --no-ignore TODO src -c | wc -l
rg -j1 TODO src -c | wc -l
grep -rc TODO src | wc -l
grep -rn TODO src | wc -l
rg -n TODO src | wc -l
rg --files src | wc -l
rg --no-ignore --files src | wc -l
fd -e py . src | wc -l
fd -I -e py . src | wc -l
find src -name '*.py' | wc -l""".split('\n')
for where in (Path(tempfile.mkdtemp(prefix='rgp')), Path(os.path.abspath(os.sep)) / 'rgp'):
    where.mkdir(exist_ok=True)
    b.make_repository(where)
    print(where)
    lanes = [Mcp(os.path.abspath(sys.argv[1]), 'command', where, off), Mcp(os.path.abspath(sys.argv[2]), 'cmd', where, {})]
    took = {}
    for turn in range(43):
        for command in CMDS:
            for n, lane in enumerate(lanes):
                t = time.perf_counter(); lane.call(command)
                if turn > 2: took.setdefault((command, n), []).append((time.perf_counter() - t) * 1000)
    for command in CMDS:
        print('%7.2f %7.2f | %7.2f %7.2f  %s' % (*[f(took[command, n]) for n in (0, 1) for f in (statistics.median, min)], command))
    for lane in lanes: lane.close()
