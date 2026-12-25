"""Where the memory of a server goes: `mem.py LAJUSH FASTSH`. What each kind of page takes of the working set, in MB, after each step of the work."""
import collections, ctypes as C, os, sys, tempfile, time
from ctypes import wintypes as W
sys.path.insert(0, 'tools')
import bench_rivals as b
from pathlib import Path
from bench_fastsh import Mcp
K = C.WinDLL('kernel32', use_last_error=True)
class Info(C.Structure):
    _fields_ = [('base', C.c_uint64), ('all', C.c_uint64), ('p', W.DWORD), ('part', W.WORD), ('size', C.c_uint64), ('state', W.DWORD), ('protect', W.DWORD), ('type', W.DWORD), ('x', W.DWORD)]
class Counters(C.Structure):
    _fields_ = [('cb', W.DWORD), ('faults', W.DWORD)] + [(n, C.c_size_t) for n in 'peak ws qpp qp qnp q page peakpage private'.split()]
K.OpenProcess.restype = W.HANDLE
K.VirtualQueryEx.argtypes = [W.HANDLE, C.c_uint64, C.POINTER(Info), C.c_size_t]; K.VirtualQueryEx.restype = C.c_size_t
K.K32QueryWorkingSet.argtypes = [W.HANDLE, C.c_void_p, W.DWORD]
K.K32GetProcessMemoryInfo.argtypes = [W.HANDLE, C.POINTER(Counters), W.DWORD]
KINDS = {0x20000: 'private', 0x40000: 'mapped', 0x1000000: 'image'}
def look(pid, what):
    h = W.HANDLE(K.OpenProcess(0x410, False, pid))
    count = Counters(); count.cb = C.sizeof(count); K.K32GetProcessMemoryInfo(h, C.byref(count), count.cb)
    room = 1 << 20; pages = (C.c_uint64 * room)()
    if not K.K32QueryWorkingSet(h, pages, C.sizeof(pages)): print('refused', C.get_last_error()); return
    there = sorted(p & ~0xfff for p in pages[1:1 + pages[0]])
    regions, at, info = [], 0, Info()
    while K.VirtualQueryEx(h, at, C.byref(info), C.sizeof(info)):
        if info.state == 0x1000: regions.append((info.base, info.base + info.size, KINDS.get(info.type, '?'), info.all, info.size))
        at = info.base + info.size
    total, big, i = collections.Counter(), collections.Counter(), 0
    for page in there:
        while i < len(regions) and regions[i][1] <= page: i += 1
        if i < len(regions) and regions[i][0] <= page: total[regions[i][2]] += 1; big[(regions[i][3], regions[i][2])] += 1
    sizes = collections.Counter()
    for (base, kind), n in big.items():
        if kind == 'private': sizes['>=4M' if n >= 1024 else '1M..4M' if n >= 256 else '64K..1M' if n >= 16 else '<64K'] += n
    mb = lambda c: ' '.join(f'{k} {v / 256:.1f}' for k, v in sorted(c.items()))
    print(f'  {what:28} ws {count.ws / 2**20:.1f} private bytes {count.private / 2**20:.1f} | {mb(total)} | private by allocation: {mb(sizes)}', flush=True)
root = Path(tempfile.mkdtemp(prefix='mem')); facts = b.make_repository(root); rows = b.rows(facts)
for exe, tool, env in ((sys.argv[1], 'command', {'LAJUSH_CACHE': 'off'}), (sys.argv[2], 'cmd', {})):
    print(os.path.basename(exe)); s = Mcp(os.path.abspath(exe), tool, root, env); pid = s.child.pid
    look(pid, 'started')
    s.call('true'); look(pid, 'true')
    s.call(rows[0][1]); look(pid, 'first search'); time.sleep(1); look(pid, 'a second later')
    for row in rows[1:]:
        s.call(row[1]); look(pid, row[0])
    time.sleep(3); look(pid, '3 s later'); s.call(rows[0][1]); look(pid, 'a search'); time.sleep(1); look(pid, 'a second later'); s.call(rows[1][1]); look(pid, 'another'); time.sleep(12); look(pid, '12 s later'); s.close()
