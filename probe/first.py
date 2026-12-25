"""Where the time of a new server's first search goes: `first.py LAJUSH [FASTSH]`."""
import os, statistics, sys, tempfile, time
sys.path.insert(0, 'tools')
import bench_rivals as b
from pathlib import Path
root = Path(tempfile.mkdtemp(prefix='first'))
facts = b.make_repository(root)
command = b.rows(facts)[0][1]
table = {row[0]: row[1] for row in b.rows(facts)}
print(list(table))
print(command)
from pathlib import Path
from bench_fastsh import Mcp
laps = os.path.join(tempfile.gettempdir(), "laps.txt")
off = {"LAJUSH_CACHE": "off", "LAJUSH_SAME_MIN": "off"}
lanes = {'lajush': lambda: Mcp(os.path.abspath(sys.argv[1]), 'command', root, off), 'lajush, memory kept': lambda: Mcp(os.path.abspath(sys.argv[1]), 'command', root, {**off, 'X_COOL': '1000000'})}
if len(sys.argv) > 2: lanes['fastsh'] = lambda: Mcp(os.path.abspath(sys.argv[2]), 'cmd', root, {})
for name, make in list(lanes.items()) * 2:
    rows = {}
    for n in range(12):
        t0 = time.perf_counter(); s = make()
        def lap(what):
            global t
            now = time.perf_counter(); rows.setdefault(what, []).append((now - t) * 1000); t = now
        t = t0; lap('start and initialize')
        if n % 2: s.call('true'); lap('true')
        s.call(command); lap('first search after true' if n % 2 else 'first search')
        s.call(command); lap('second search')
        s.call('grep -rn zzqqzz . | head -3'); lap('other search')
        time.sleep(.3); s.call(command); t = time.perf_counter()
        for _ in range(9): s.call(command); lap('warm search')
        for name_, of in (('few hits', command), ('count', b.rows(facts)[1][1]), ('files with word', table['files that hold a word'])):
            time.sleep(1.2); t = time.perf_counter(); s.call(of); lap(name_ + ' after a pause'); s.call(of); lap(name_ + ' again')
        s.close()
    print(name, {k: (round(statistics.median(v), 2), round(min(v), 2)) for k, v in rows.items()})

