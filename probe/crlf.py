"""Every script with Windows line ends in the three ways, over and over; where one hangs, the stacks of its threads. A temporary probe."""
import concurrent.futures as cf, glob, json, os, shutil, subprocess, sys, tempfile, time
exe, rounds = os.path.abspath(sys.argv[1]), int(sys.argv[2])
home = tempfile.mkdtemp(prefix='crlf'); bash = os.path.join(home, 'bash.exe'); shutil.copy(exe, bash)
known = json.load(open('tests/shell/returns.json', encoding='utf-8'))
root = os.environ['SystemRoot']; env = dict(os.environ, PATH=rf'{root}\System32;{root}'); env.pop('PWD', None)
cdb = glob.glob(r'C:\Program Files*\Windows Kits\10\Debuggers\x64\cdb.exe'); print('cdb', cdb)
sym = os.path.dirname(exe); shown = [0]
def one(job):
    turn, number, way = job; case = known['cases'][number]; text = case['text']
    d = tempfile.mkdtemp(dir=home)
    for name, t in known['files'].items(): open(os.path.join(d, name), 'w', newline='').write(t)
    open(os.path.join(d, 's.sh'), 'w', newline='').write(text)
    args = {'file': ['s.sh'], 'c': ['-c', text], 'stdin': []}[way]
    p = subprocess.Popen([bash, *args], cwd=d, env=env, stdin=subprocess.PIPE if way == 'stdin' else subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try: out, err = p.communicate(text.encode() if way == 'stdin' else None, timeout=25)
    except subprocess.TimeoutExpired:
        print('HUNG', turn, way, repr(text), flush=True)
        if shown[0] < 3 and cdb:
            shown[0] += 1
            r = subprocess.run([cdb[0], '-pv', '-p', str(p.pid), '-y', sym, '-c', '~*kn 40; q'], capture_output=True, text=True, errors='replace', timeout=200)
            print(r.stdout[-40000:], flush=True)
        p.kill(); return 1
    want = case.get('out_of_stdin', case['out']) if way == 'stdin' else case['out']
    if (out.decode('utf-8', 'replace'), p.returncode) != (want, case['status']):
        print('WRONG', way, repr(text), out, err, p.returncode, 'wanted', repr(want), flush=True); return 1
    return 0
jobs = [(t, n, w) for t in range(rounds) for n in range(len(known['cases'])) for w in ('file', 'c', 'stdin')]
start = time.time()
with cf.ThreadPoolExecutor(8) as pool: bad = sum(pool.map(one, jobs))
print('runs', len(jobs), 'bad', bad, 'seconds', round(time.time() - start)); sys.exit(bad > 0)
