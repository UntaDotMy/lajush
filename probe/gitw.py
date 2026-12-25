"""What Git for Windows' `cmd\\git.exe` does before the git that works: its time, and the variables it sets."""
import json, os, statistics, subprocess, sys, tempfile, time
from pathlib import Path
top = Path(r'C:\Program Files\Git')
outer = top / 'cmd' / 'git.exe'
inner = [p for m in ('ucrt64', 'mingw64', 'clangarm64') for p in (top / m / 'bin' / 'git.exe', top / m / 'libexec' / 'git-core' / 'git.exe') if p.exists()]
for p in [outer, top / 'bin' / 'git.exe', *inner]:
    print(p, p.stat().st_size)
print('cmd holds', sorted(p.name for p in (top / 'cmd').iterdir()))
root = Path(tempfile.mkdtemp())
run = lambda exe, *a, **k: subprocess.run([str(exe), *a], cwd=root, stdin=subprocess.DEVNULL, capture_output=True, **k)
run(outer, 'init', '-q'); [(root / f'f{i}').write_text('x\n') for i in range(200)]; run(outer, 'add', '.')
run(outer, '-c', 'user.name=a', '-c', 'user.email=a@b', 'commit', '-qm', 'one')
for args in (['--version'], ['status', '--short'], ['log', '--oneline', '-n', '5']):
    times = {str(p): [] for p in [outer, *inner]}
    for _ in range(60):
        for p in times:
            t = time.perf_counter(); r = run(p, *args); times[p].append((time.perf_counter() - t) * 1e3); assert r.returncode == 0
    print(args, {p: round(statistics.median(v), 1) for p, v in times.items()})
(root / 'dump.py').write_text('import json, os; print(json.dumps(dict(os.environ)))\n')
base = {k: os.environ[k] for k in ('SystemRoot', 'USERPROFILE', 'HOMEDRIVE', 'HOMEPATH', 'TEMP', 'TMP', 'PATHEXT', 'ComSpec') if k in os.environ}
base['PATH'] = os.pathsep.join([str(outer.parent), str(Path(sys.executable).parent), os.environ['SystemRoot'] + r'\System32'])
more = {'bare': {}, 'home': {'HOME': r'C:\Users\Public'}, 'odd': {'MSYSTEM': 'UCRT64', 'PLINK_PROTOCOL': 'raw', 'TERM': 'dumb', 'LANG': 'C'}, 'nodrive': {'HOMEDRIVE': '', 'HOMEPATH': ''}}
pager = json.dumps(str(Path(sys.executable))).replace('\\\\', '/') + ' dump.py'
for name, extra in more.items():
    env = {k: v for k, v in {**base, **extra}.items() if v}
    got = {}
    for p in [outer, *inner]:
        r = run(p, '-c', f'alias.dump=!{pager}', 'dump', env=env)
        try: got[str(p)] = json.loads(r.stdout)
        except ValueError: print(p, r.returncode, r.stdout[:300], r.stderr[:300]); got[str(p)] = {}
        (root / 'ext').write_text(''); d = run(p, '-c', f'diff.external={pager}', 'diff', '--ext-diff', '4b825dc642cb6eb9a060e54bf8d69288fbee4904', 'HEAD', '--', 'f1', env=env)
        try: got[str(p) + ' ext'] = json.loads(d.stdout)
        except ValueError: print(p, 'ext', d.returncode, d.stdout[:200], d.stderr[:300]); got[str(p) + ' ext'] = {}
    print('=====', name)
    for how in ('', ' ext'):
        want = got[str(outer) + how]
        for k in sorted(set(want) | set(env)):
            if name == 'bare' and want.get(k) != env.get(k): print(' given by outer' + how, k, '=', want.get(k), '| before', env.get(k))
        for p in inner:
            have = got[str(p) + how]
            for k in sorted(set(want) | set(have)):
                if want.get(k) != have.get(k): print('  differs' + how, p.parent.parent.name + '/' + p.parent.name, k, ': outer', want.get(k), '| inner', have.get(k))
