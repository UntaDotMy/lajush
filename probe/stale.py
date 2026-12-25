"""Whether a search sees what another program has just written, held open or not, on each drive: `stale.py LAJUSH FASTSH`."""
import os, sys, tempfile, time
sys.path.insert(0, 'tools')
import bench_rivals as b
from pathlib import Path
from bench_fastsh import Mcp
for where in (Path(tempfile.mkdtemp(prefix='stale')), Path(os.path.abspath(os.sep)) / 'stale'):
    where.mkdir(exist_ok=True)
    b.make_repository(where)
    for name, make in (('lajush', lambda: Mcp(os.path.abspath(sys.argv[1]), 'command', where, {"LAJUSH_CACHE": "off", "LAJUSH_SAME_MIN": "off"})), ('fastsh', lambda: Mcp(os.path.abspath(sys.argv[2]), 'cmd', where, {}))):
        lane = make(); seen = {'closed': 0, 'held open': 0, 'written over, held open': 0}
        log = where / 'src' / ('log_%s.txt' % name); log.write_bytes(b'start\n' * 50)
        for _ in range(5): lane.call('grep -rn nothing_like_it src'); time.sleep(.05)
        for n in range(20):
            with open(log, 'ab') as f: f.write(b'closed_%d_\n' % n)
            seen['closed'] += 'closed_%d_' % n in str(lane.call('grep -rn closed_%d_ src' % n)).replace('grep -rn', '').split('closed_%d_ src' % n)[-1] if False else ('log_%s.txt' % name) in str(lane.call('grep -rln closed_%d_ src' % n))
        with open(log, 'r+b', buffering=0) as f:
            f.seek(0, 2)
            for n in range(20):
                f.write(b'open_%d_\n' % n)
                seen['held open'] += ('log_%s.txt' % name) in str(lane.call('grep -rln open_%d_ src' % n))
            for n in range(20):
                f.seek(0); f.write(b'over_%02d_\n' % n)
                seen['written over, held open'] += ('log_%s.txt' % name) in str(lane.call('grep -rln over_%02d_ src' % n))
        print(where, name, seen, 'of 20 each')
        lane.close()
