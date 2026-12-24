"""Writes where every thread of every lajush and fastsh is. A temporary probe."""
import glob
import subprocess
import sys

hung = sys.argv[1]
print(f"===== no answer from the server with the number {hung}", flush=True)
listed = subprocess.run(["powershell", "-NoProfile", "-Command", "Get-CimInstance Win32_Process | Where-Object { $_.Name -match 'lajush|fastsh|sleep|bash|grep|git' } | "
                         "ForEach-Object { \"$($_.ProcessId) $($_.ParentProcessId) $($_.Name) threads=$($_.ThreadCount) cpu=$($_.UserModeTime) $($_.CommandLine)\" }"],
                        capture_output=True, text=True, errors="replace").stdout
print(listed, flush=True)
cdb = glob.glob(r"C:\Program Files*\Windows Kits\10\Debuggers\x64\cdb.exe")
print("cdb", cdb, flush=True)
for line in listed.splitlines():
    words = line.split()
    if len(words) > 2 and words[2].startswith("lajush") and cdb:
        print("=====", line, flush=True)
        shown = subprocess.run([cdb[0], "-pv", "-p", words[0], "-y", sys.argv[2] if len(sys.argv) > 2 else r"target\release", "-c", "~*kn 60; q"],
                               capture_output=True, text=True, errors="replace", timeout=200)
        print(shown.stdout[-60000:], shown.stderr[-2000:], flush=True)
