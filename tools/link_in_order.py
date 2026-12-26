#!/usr/bin/env python3
"""The linker of the static Linux programs (.cargo/config.toml): puts what each command runs at its start in one place, see docs/architecture.md, "Start on Linux".
It links lajush, notes which functions its first commands get to, and links it again with these in front. Debug builds and everything else are linked once. COMMANDS holds what it runs, as (name it is started by, arguments); BREAKPOINTS holds for each processor a breakpoint, how far behind it the program stands, and where the registers hold that place."""
import ctypes
import os
import platform
import signal
import struct
import subprocess
import sys
import tempfile

COMMANDS = [
    ("bash", ["-c", ":"]),
    ("bash", ["-c", "echo hello"]),
    ("lajush", ["run", "echo hello"]),
    ("lajush", ["run", "cd / && /bin/true"]),
    ("bash", ["-c", "x=$(printf '%s\\n' b a | sort | head -n 1); [ \"$x\" = a ] && /bin/true"]),
    ("lajush", ["run", "ls -l / | grep -c e; cat /dev/null; for i in 1 2; do echo $((i + 1)); done"]),
    ("lajush", ["mcp"]),
]
PATIENCE_SECONDS = 60

PTRACE_TRACEME, PTRACE_CONT, PTRACE_DETACH, PTRACE_SETOPTIONS = 0, 7, 17, 0x4200
PTRACE_GETREGSET, PTRACE_SETREGSET, NT_PRSTATUS = 0x4204, 0x4205, 1
EVENT_EXEC = 4
FOLLOW_FORK, FOLLOW_VFORK, FOLLOW_CLONE, TELL_EXEC, END_WITH_TRACER = 0x02, 0x04, 0x08, 0x10, 0x100000
OPTIONS = FOLLOW_FORK | FOLLOW_VFORK | FOLLOW_CLONE | TELL_EXEC | END_WITH_TRACER
WALL = 0x40000000

BREAKPOINTS = {"x86_64": (b"\xcc", 1, 16), "aarch64": (b"\x00\x00\x20\xd4", 0, 32)}

libc = ctypes.CDLL(None, use_errno=True)
libc.ptrace.argtypes = [ctypes.c_long, ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p]
libc.ptrace.restype = ctypes.c_long


class Iovec(ctypes.Structure):
    _fields_ = [("base", ctypes.c_void_p), ("len", ctypes.c_size_t)]


def functions(data: bytes) -> dict[int, str]:
    """The functions of a program for a fixed address, by where they are. @param data: the program."""
    if data[:6] != b"\x7fELF\x02\x01" or struct.unpack_from("<H", data, 16)[0] != 2:
        raise ValueError("not a 64-bit program with a fixed address")
    offset, size, count = struct.unpack_from("<Q", data, 40)[0], *struct.unpack_from("<HH", data, 58)
    sections = [struct.unpack_from("<IIQQQQIIQQ", data, offset + at * size) for at in range(count)]
    found = {}
    for _, kind, _, _, start, length, link, _, _, entry in sections:
        if kind != 2:
            continue
        names = sections[link][4]
        for at in range(start, start + length, entry):
            name, info, _, _, value, extent = struct.unpack_from("<IBBHQQ", data, at)
            if info & 15 in (2, 10) and value and extent:
                text = data[names + name:data.index(b"\0", names + name)].decode()
                found.setdefault(value, text)
    return found


def places(data: bytes, wanted: dict[int, str]) -> dict[int, int]:
    """Where in the file the code of each address is. @param data: the program. @param wanted: the addresses."""
    offset = struct.unpack_from("<Q", data, 32)[0]
    size, count = struct.unpack_from("<HH", data, 54)
    code = []
    for at in range(count):
        kind, flags, start, address, _, length = struct.unpack_from("<IIQQQQ", data, offset + at * size)
        if kind == 1 and flags & 1:
            code.append((address, address + length, start))
    return {a: start + a - low for a in wanted for low, high, start in code if low <= a < high}


def ptrace(request: int, pid: int, address=None, value=None) -> None:
    """ptrace(2), its errors raised. @param request: what for. @param pid: the thread. @param address: as it says there. @param value: as it says there."""
    if libc.ptrace(request, pid, address, value) < 0:
        raise OSError(ctypes.get_errno(), f"ptrace {request:#x} of {pid}")


class Watch:
    """Runs commands and notes the functions they get to, each once, in that order."""

    def __init__(self, program: str):
        """@param program: where it is."""
        self.program = os.path.abspath(program)
        with open(program, "rb") as file:
            data = file.read()
        self.names = functions(data)
        self.stop, self.behind, self.at = BREAKPOINTS[platform.machine()]
        self.code = {a: data[p:p + len(self.stop)] for a, p in places(data, self.names).items()}
        self.order = []
        self.seen = set()

    def write(self, pid: int, pieces) -> None:
        """Writes into a process. @param pid: which. @param pieces: what, each with its address."""
        memory = os.open(f"/proc/{pid}/mem", os.O_RDWR)
        try:
            for address, piece in pieces:
                os.pwrite(memory, piece, address)
        finally:
            os.close(memory)

    def watch(self, pid: int) -> None:
        """Has a process stop at each function not seen yet. @param pid: which."""
        self.write(pid, [(a, self.stop) for a in self.code if a not in self.seen])

    def reached(self, pid: int) -> bool:
        """Lets a process go on from a breakpoint. @param pid: which. @returns: False when it stopped for something else."""
        registers = (ctypes.c_ulonglong * 34)()
        room = Iovec(ctypes.addressof(registers), ctypes.sizeof(registers))
        ptrace(PTRACE_GETREGSET, pid, NT_PRSTATUS, ctypes.addressof(room))
        address = registers[self.at] - self.behind
        if address not in self.code:
            return False
        if address not in self.seen:
            self.seen.add(address)
            self.order.append(self.names[address])
        self.write(pid, [(address, self.code[address])])
        if self.behind:
            registers[self.at] = address
            ptrace(PTRACE_SETREGSET, pid, NT_PRSTATUS, ctypes.addressof(room))
        return True

    def run(self, name: str, arguments: list[str]) -> None:
        """Runs a command to its end. @param name: what the program is started by. @param arguments: the others."""
        first = os.fork()
        if first == 0:
            try:
                quiet = os.open(os.devnull, os.O_RDWR)
                for fd in (0, 1, 2):
                    os.dup2(quiet, fd)
                signal.alarm(PATIENCE_SECONDS)
                ptrace(PTRACE_TRACEME, 0)
                os.execv(self.program, [name, *arguments])
            finally:
                os._exit(127)
        os.waitpid(first, 0)
        ptrace(PTRACE_SETOPTIONS, first, None, OPTIONS)
        self.watch(first)
        ptrace(PTRACE_CONT, first)
        while True:
            try:
                pid, status = os.waitpid(-1, WALL)
            except ChildProcessError:
                return
            if not os.WIFSTOPPED(status):
                continue
            passed, event = os.WSTOPSIG(status), status >> 16
            try:
                if event == EVENT_EXEC and not os.path.samefile(f"/proc/{pid}/exe", self.program):
                    ptrace(PTRACE_DETACH, pid)
                    continue
                if event == EVENT_EXEC:
                    self.watch(pid)
                if event or passed == signal.SIGSTOP or (passed == signal.SIGTRAP and self.reached(pid)):
                    passed = 0
                ptrace(PTRACE_CONT, pid, None, passed)
            except (ProcessLookupError, FileNotFoundError):
                continue


def order_of(program: str) -> list[str]:
    """The functions of a program that its first commands get to. @param program: where it is."""
    watch = Watch(program)
    for name, arguments in COMMANDS:
        watch.run(name, arguments)
    return watch.order


def is_lajush(program: str) -> bool:
    """Whether a program is lajush itself: its unit tests have the same name. @param program: where it is."""
    told = subprocess.run([program, "--version"], check=False, capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=PATIENCE_SECONDS)
    return told.returncode == 0 and told.stdout.startswith("lajush ")


def words(arguments: list[str]) -> list[str]:
    """The linker's arguments, where rustc put them into a file when they are too long for a command line. @param arguments: what the linker was started with."""
    if len(arguments) != 1 or not arguments[0].startswith("@"):
        return arguments
    with open(arguments[0][1:], encoding="utf-8") as file:
        return [line.replace("\\ ", " ").replace("\\\\", "\\") for line in file.read().splitlines()]


def cc(arguments: list[str]) -> int:
    """Links with cc, and with the lld that comes with Rust: only that one takes an order. @param arguments: for cc."""
    host = f"{platform.machine()}-unknown-linux-gnu"
    root = subprocess.run([os.environ.get("RUSTC", "rustc"), "--print", "sysroot"], check=True, capture_output=True, text=True).stdout.strip()
    lld = ["-fuse-ld=lld", f"-B{root}/lib/rustlib/{host}/bin/gcc-ld"]
    with tempfile.NamedTemporaryFile("w", suffix=".args", encoding="utf-8") as file:
        file.write("\n".join(a.replace("\\", "\\\\").replace(" ", "\\ ") for a in arguments + lld))
        file.flush()
        return subprocess.run(["cc", f"@{file.name}"], check=False).returncode


def main() -> int:
    arguments = words(sys.argv[1:])
    output = arguments[arguments.index("-o") + 1] if "-o" in arguments else ""
    if not os.path.basename(output).startswith("lajush-") or "release" not in output.split(os.sep):
        return cc(arguments)
    with tempfile.TemporaryDirectory() as folder:
        program, order = os.path.join(folder, "lajush"), os.path.join(folder, "order")
        first = [a for a in arguments if not a.startswith("-Wl,--strip")]
        first[first.index("-o") + 1] = program
        if status := cc(first):
            return status
        if not is_lajush(program):
            return cc(arguments)
        with open(order, "w", encoding="utf-8") as file:
            file.writelines(f"{name}\n" for name in order_of(program))
        return cc([*arguments, f"-Wl,--symbol-ordering-file={order}", "-Wl,--no-warn-symbol-ordering"])


if __name__ == "__main__":
    sys.exit(main())
