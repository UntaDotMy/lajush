import json, subprocess, sys, os, tempfile
B = r'C:\Program Files\Git\usr\bin\bash.exe'
d = tempfile.mkdtemp(); os.chdir(d)
open('crlf.txt', 'wb').write(b'one\r\ntwo\r\nthree')
open('src.sh', 'wb').write(b'y=5\r\necho "[$y]"\r\n')
T = {
 'simple': 'echo one\r\ntrue\r\necho $?\r\n',
 'assign': 'x=5\r\necho "[$x]"\r\n',
 'if': 'if true; then\r\n  echo two\r\nfi\r\n',
 'if-lines': 'if true\r\nthen\r\n  echo two\r\nelse\r\n echo no\r\nfi\r\n',
 'case': 'case a in\r\n  a)\r\n echo A;;\r\nesac\r\n',
 'func': 'f() {\r\n  echo f "$1"\r\n}\r\nf x\r\n',
 'quoted-lines': 'echo "a\r\nb"\r\n',
 'single-lines': "echo 'a\r\nb'\r\n",
 'dollar-single': "echo $'a\r\nb'\r\n",
 'continued': 'echo a \\\r\n  b\r\n',
 'here': 'cat <<E\r\none\r\ntwo $((1+1))\r\nE\r\necho after\r\n',
 'here-quoted': "cat <<'E'\r\none\r\ntwo $x\r\nE\r\necho after\r\n",
 'here-dash': 'cat <<-E\r\n\tone\r\n\tE\r\necho after\r\n',
 'here-string': 'cat <<<"a\r\nb"\r\n',
 'comment': '# c\r\necho x # d\r\necho y\r\n',
 'empty-lines': '\r\n\r\necho x\r\n\r\n',
 'lone-cr': 'echo a\rb\n',
 'cr-at-end': 'echo a\r',
 'cr-cr-lf': 'echo a\r\r\n',
 'cr-space-lf': 'echo a\r \n',
 'mixed': 'echo a\necho b\r\necho c\n',
 'for': 'for i in 1 2\r\ndo\r\n echo $i\r\ndone\r\n',
 'arith': 'echo $((1 +\r\n 2))\r\n((x = 3))\r\necho $x\r\n',
 'array': 'a=(1\r\n2\r\n3)\r\necho "${#a[@]}:${a[1]}"\r\n',
 'cond': '[[ a == a &&\r\n b == b ]]\r\necho $?\r\n',
 'subst': 'echo "$(echo a\r\necho b\r\n)"\r\n',
 'subst-output': "x=$(printf 'a\\r\\nb\\r\\n')\r\nprintf %s \"$x\" | od -An -c\r\n",
 'backquote': 'echo `echo a\r\necho b`\r\n',
 'read-file': 'read x < crlf.txt; printf %s "$x" | od -An -c\r\n',
 'while-read': 'while read -r x; do printf "[%s]" "$x"; done < crlf.txt | od -An -c\r\n',
 'mapfile': 'mapfile -t a < crlf.txt; printf "[%s]" "${a[@]}" | od -An -c\r\n',
 'dollar-file': 'x=$(<crlf.txt); printf %s "$x" | od -An -c\r\n',
 'dollar-cat': 'x=$(cat crlf.txt); printf %s "$x" | od -An -c\r\n',
 'source': '. ./src.sh\r\n',
 'eval': 'eval $\'echo a\\r\\necho b\\r\\n\'\r\n',
 'eval-var': "x=$'echo a\\r\\necho b'\r\neval \"$x\"\r\n",
 'read-stdin': 'read x\r\nline\r\nprintf %s "$x" | od -An -c\r\n',
 'exit': 'exit 3\r\n',
 'set-e': 'set -euo pipefail\r\necho ok\r\n',
 'shebang': '#!/bin/bash\r\necho ok\r\n',
 'pipe-end': 'echo a |\r\n cat\r\n',
 'and-end': 'true &&\r\n echo a\r\n',
 'word-cr-inside': 'printf %s a\rb | od -An -c\n',
 'dq-cr-lf': 'printf %s "a\r\nb" | od -An -c\r\n',
 'sq-cr-lf': "printf %s 'a\r\nb' | od -An -c\r\n",
 'here-od': 'od -An -c <<E\r\na\r\nE\r\n',
 'esac': 'case "$1" in\r\n"") echo none ;;\r\nesac\r\n',
}
env = {**os.environ, 'LC_ALL': 'C.UTF-8', 'MSYSTEM': 'MINGW64', 'PATH': r'C:\Program Files\Git\usr\bin;' + os.environ['PATH']}
out = {}
for name, text in T.items():
    row = {'text': text}
    open('s.sh', 'wb').write(text.encode())
    for way in ('file', 'stdin', 'c'):
        try:
            if way == 'file': p = subprocess.run([B, '--norc', 's.sh'], stdin=subprocess.DEVNULL, capture_output=True, env=env, timeout=20)
            elif way == 'stdin': p = subprocess.run([B, '--norc'], input=text.encode(), capture_output=True, env=env, timeout=20)
            else: p = subprocess.run([B, '--norc', '-c', text], stdin=subprocess.DEVNULL, capture_output=True, env=env, timeout=20)
            row[way] = [p.returncode, p.stdout.decode('latin-1'), p.stderr.decode('latin-1')]
        except Exception as e: row[way] = [str(e)[:80]]
    out[name] = row
    print('CR ' + json.dumps([name, row]), flush=True)
print(subprocess.run([B, '--version'], capture_output=True).stdout[:80])
