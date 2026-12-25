"""Many commands that agents send, in lajush and fastsh, both warm: `small.py LAJUSH FASTSH [ROUNDS]`. Prints the median and fastest ms, the bytes, and which is ahead."""
import os, statistics, sys, tempfile, time
from pathlib import Path
sys.path.insert(0, 'tools')
from bench_fastsh import Mcp
from bench_rivals import make_repository
lajush, fastsh = (os.path.abspath(p) for p in sys.argv[1:3])
rounds = int(sys.argv[3]) if len(sys.argv) > 3 else 25
root = Path(tempfile.mkdtemp(prefix='small')); make_repository(root)
sub = sorted(p.name for p in (root / 'src').iterdir())[0]
one = sorted(p.name for p in (root / 'src' / sub).iterdir())[0]
(root / 'conf.json').write_text('{"name": "x", "version": "1.2.3", "deps": {"a": 1, "b": 2}}\n')
(root / 'a.txt').write_text('alpha\nbeta\ngamma\n'); (root / 'b.txt').write_text('alpha\nBETA\ngamma\n')
C = f'''true
pwd
echo hello world
cd src && pwd
cd src/{sub} && ls
ls
ls -la
ls -la src
ls src/{sub}
ls -R src | wc -l
cat a.txt
cat src/{sub}/{one}
cat conf.json | jq .version
jq -r .deps.a conf.json
jq '.items | length' data.json
jq '[.items[] | select(.ok | not)] | length' data.json
head -n 40 long.rs
head -c 200 long.rs
tail -n 40 long.rs
sed -n '100,140p' long.rs
sed 's/alpha/ALPHA/' a.txt
sed -i 's/beta/beta/' a.txt
nl long.rs | sed -n '10,20p'
wc -l long.rs
wc -l src/*/*.rs | tail -n 1
wc -c access.log
grep -n parse_ long.rs | head
grep -rn "parse_10 " src
grep -rn --include='*.py' TODO src | head -n 5
grep -rli todo src | wc -l
grep -rnE 'parse_[0-9]+ = render' src | head -n 3
grep -rnw needle_in_the_haystack src
grep -rn -A2 -B2 needle_in_the_haystack src
grep -rc TODO src | grep -v ':0' | wc -l
grep -v GET access.log | wc -l
grep -o 'GET [^ ]*' access.log | sort -u | wc -l
grep -i 'needle' src/*/*.rs
rg -n needle_in_the_haystack src
rg TODO src -c | wc -l
rg --files src | wc -l
find . -type f | wc -l
find src -name '*.py' | head -n 5
find . -maxdepth 1
find src -type d | wc -l
find src -name '*.md' -size +8k | wc -l
find src -name '*.rs' -exec grep -l TODO {{}} + | wc -l
find src -name '*.rs' | xargs grep -l TODO | wc -l
find src -name '*.rs' -print0 | xargs -0 wc -l | tail -n 1
awk '{{print $1}}' a.txt
awk -F'"' '{{print $2}}' access.log | sort | uniq -c | sort -rn | head -n 5
awk '$9 == 500' access.log | wc -l
awk 'NR==5' access.log
sort access.log | tail -n 1
sort -k7,7 access.log | head -n 1
sort -t' ' -k10,10n access.log | tail -n 1
cut -d' ' -f1 access.log | sort -u | wc -l
uniq -c a.txt
tr -d '\\n' < a.txt
tr 'a-z' 'A-Z' < access.log | tail -n 1
sed 's/HTTP/http/g' access.log | tail -n 1
sed -n '/ 500 /p' access.log | wc -l
diff a.txt b.txt
diff -u long.rs long2.rs
diff -r src src | wc -l
cmp a.txt b.txt
du -sh src
du -a src | wc -l
df -h . | wc -l
stat -c %s long.rs
which git
date +%Y
basename /a/b/c.txt .txt
dirname /a/b/c.txt
env | wc -l
printf '%s\\n' a b c
x=5; echo $((x * 2))
for i in 1 2 3; do echo $i; done
for f in src/{sub}/*; do basename $f; done | wc -l
i=0; while [ $i -lt 1000 ]; do i=$((i+1)); done; echo $i
f() {{ echo "f $1"; }}; f x
v=$(cat a.txt | wc -l); echo $v
[ -f a.txt ] && echo yes || echo no
if [[ -d src ]]; then echo dir; fi
cat <<EOF
one
two
EOF
echo a > t.txt && cat t.txt && rm t.txt
mkdir -p t/u/v && rm -r t
cp long.rs t.rs && rm t.rs
cp -r src/{sub} t && rm -r t
touch t.txt && mv t.txt u.txt && rm u.txt
sha256sum access.log
md5sum long.rs
base64 a.txt
seq 1 1000 | tail -n 1
seq 1 100000 | awk '{{s+=$1}} END {{print s}}'
echo '3 4' | awk '{{print $1+$2}}'
tar czf t.tgz src && rm t.tgz
gzip -c access.log | wc -c
gzip -c long.rs | gunzip | wc -l
test -e nothere || echo missing
cat nothere
ls nothere
nosuchcommand
false
exit 3
echo err >&2
git diff --stat
git diff long.rs | head -n 20
git log -1 --format=%s
git branch
git show --stat HEAD | tail -n 1
git --version
git ls-files | wc -l
git grep -n needle_in_the_haystack
python --version
python -c 'print(1)'
node -e 'console.log(1)'
cmd //c echo hi
bash -c 'echo hi'
sh -c 'echo hi'
sleep 0.01
timeout 5 echo hi
time true
type ls
realpath src
readlink -f a.txt
xxd a.txt | head -n 1
od -c a.txt | head -n 1
paste a.txt b.txt
join a.txt a.txt
comm -12 a.txt a.txt
tac a.txt
rev a.txt
column -t a.txt
tree src | tail -n 1
fd -e py . src | wc -l
split -l 1000 long.rs t. && rm t.*'''
lines, commands = C.split('\n'), []
while lines:
    c = lines.pop(0)
    if '<<EOF' in c:
        while True:
            c += '\n' + lines[0]
            if lines.pop(0) == 'EOF': break
    commands.append(c)
tidy = {'LAJUSH_CACHE': 'off', 'LAJUSH_SAME_MIN': 'off'}
servers = {'lajush': Mcp(lajush, 'command', root, tidy), 'fastsh': Mcp(fastsh, 'cmd', root, {})}
behind, total = [], [0, 0]
def ask(lane, c):
    t = time.perf_counter_ns()
    try: text = servers[lane].call(c)[0]
    except Exception as e: text = f'FAULT {e}'
    return (time.perf_counter_ns() - t) / 1e6, text
for c in commands:
    ms, text = {'lajush': [], 'fastsh': []}, {}
    for lane in servers: ask(lane, c); ask(lane, c)
    n = rounds if max(ask(l, c)[0] for l in servers) < 60 else 5
    for r in range(n):
        for lane in (list(servers) if r % 2 else list(servers)[::-1]):
            t, text[lane] = ask(lane, c); ms[lane].append(t)
    a, b = (statistics.median(ms[l]) for l in servers); size = [len(text[l].encode()) for l in servers]
    total[0] += size[0]; total[1] += size[1]
    word = 'ahead' if a <= b else 'BEHIND'
    if a > b: behind.append((round(a / b, 2), c, round(a, 2), round(b, 2)))
    print(f'{a / b:6.2f} {a:8.2f} {min(ms["lajush"]):8.2f} | {b:8.2f} {min(ms["fastsh"]):8.2f} | {size[0]:6} {size[1]:6} {word} {c!r:.90}', flush=True)
    if a > b or size[0] > size[1] * 1.3 + 30 or size[1] > size[0] * 1.5 + 60: print('     L', repr(text['lajush'][:260])); print('     F', repr(text['fastsh'][:260]), flush=True)
print('bytes', total, 'behind', len(behind), 'of', len(commands))
for row in sorted(behind, reverse=True): print(row)
os._exit(0)
