"""Random calls to many servers at once, every answer checked: `many.py LAJUSH SECONDS PARALLEL SEED`."""
import json, os, random, sys, tempfile, threading, time
sys.path.insert(0, 'tools')
from bench_fastsh import Mcp
exe, seconds, par, seed = os.path.abspath(sys.argv[1]), float(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4])
d = tempfile.mkdtemp(prefix='many')
with open(os.path.join(d, 'f.txt'), 'w', newline='\n') as f: f.write(''.join(f'line {i}\n' for i in range(1, 20001)))
os.mkdir(os.path.join(d, 'src'))
for n in range(300):
    with open(os.path.join(d, 'src', f'{n}.txt'), 'w', newline='\n') as f: f.write(f'word{n % 7}\n' * 20)
CALLS = {
 'echo hi': 'hi', 'true': '', 'cat f.txt': 'line 1\n', 'cat f.txt | tail -n 1': 'line 20000', 'grep -c 9 f.txt': '6878', 'sort -r f.txt | head -n 1': 'line 9999',
 'seq 1 100000': '1\n2', 'for i in {1..3}; do echo $i; done': '1\n2\n3', 'sleep 0.05 & echo bg': 'bg', 'sleep 0.3 & echo bg2': 'bg2', '(echo a; echo b >&2)': 'a',
 'cat f.txt >&2': 'line 1\n', 'x=$(cat f.txt); echo ${#x}': '208893', 'while read -r l; do :; done < f.txt; echo done': 'done', 'bash -c "cat f.txt" | tail -n1': 'line 20000',
 'yes | head -n 50000 | wc -l': '50000', 'cat <(seq 5) <(seq 3)': '1\n2', 'exit 3': '', 'cat /dev/zero | head -c 300000 | wc -c': '300000', 'printf "%0200000d" 5 | wc -c': '200000',
 'timeout 0.1 sleep 5; echo $?': '124', 'awk 1 f.txt': 'line 1\n', 'find src -name "*.txt" | wc -l': '300', 'sha256sum f.txt': 'f.txt', 'grep -rl word3 src | wc -l': '43', 'cmd //c echo x': 'x',
 'echo $RANDOM > src/new.log; grep -rn word6 src | wc -l': '840',
}
names, bad, count, last = list(CALLS), [], [0], [time.time()]
def server(rnd):
    s = Mcp(exe, 'command', d, {'LAJUSH_SAME_MIN': 'off', 'LAJUSH_OUTPUT_DIR': os.path.join(d, 'kept')})
    for _ in range(rnd.randint(1, 12)):
        many = rnd.random() < .2
        cmds = [rnd.choice(names) for _ in range(rnd.randint(2, 6) if many else 1)]
        text = s.batch(cmds)[0] if many else s.call(cmds[0])[0]
        for c in cmds:
            if CALLS[c] not in text: bad.append(c); print('WRONG', repr(c), 'of', cmds, text[:500], flush=True)
        count[0] += 1; last[0] = time.time()
        if rnd.random() < .3: time.sleep(rnd.random() * .02)
    s.close()
def work(k):
    rnd = random.Random(seed * 1000 + k)
    while time.time() - t0 < seconds and not bad: server(rnd)
t0 = time.time()
ts = [threading.Thread(target=work, args=(k,), daemon=True) for k in range(par)]
[t.start() for t in ts]
while any(t.is_alive() for t in ts):
    time.sleep(.5)
    if time.time() - last[0] > 60: print('NO ANSWER for 60 s after', count[0], 'calls', flush=True); os._exit(1)
print('calls', count[0], 'bad', len(bad), round(time.time() - t0, 1), 's')
sys.exit(bool(bad))
