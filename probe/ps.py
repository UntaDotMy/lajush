import subprocess, time, threading, sys, os
def run(argv, end, first, env=None):
    p = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env={**os.environ, **(env or {})})
    got = []; t0 = time.time()
    threading.Thread(target=lambda: [got.append((round(time.time() - t0, 2), l)) for l in iter(p.stdout.readline, b'')], daemon=True).start()
    for n, c in enumerate([first, 'Write-Output "M-1:$(if ($?) { 0 } else { 1 })"', "'two'", 'Write-Output "M-2:$(if ($?) { 0 } else { 1 })"']):
        if n == 2: time.sleep(4)
        p.stdin.write(c.encode() + end); p.stdin.flush()
    time.sleep(4); print(argv, end, first[:40], got[:12], 'alive', p.poll() is None, flush=True); p.stdin.close(); time.sleep(2); print('   after end of input', got[:14], flush=True); p.kill()
A = ['pwsh', '-NoProfile', '-NonInteractive', '-Command', '-']
G = "Get-ChildItem /etc -File | Select-String -CaseSensitive -SimpleMatch root | ForEach-Object { \"$($_.Path):$($_.LineNumber):$($_.Line)\" }"
run(A, b'\n', "'one'"); run(A, b'\r\n', "'one'"); run(A, b'\n\n', "'one'"); run(A, b'\n', G); run(A, b'\n\n', G)
run(['pwsh', '-NoProfile', '-NonInteractive', '-File', '-'], b'\n', "'one'")
run(['pwsh', '-NoProfile', '-NonInteractive', '-Command', "while ($null -ne ($l = [Console]::In.ReadLine())) { Invoke-Expression $l }"], b'\n', G)
run(['pwsh', '-NoProfile', '-Command', '-'], b'\n', "'one'"); run(A, b'\n', "'one'", {'TERM': 'dumb'})
print(subprocess.run(['pwsh', '--version'], capture_output=True))
