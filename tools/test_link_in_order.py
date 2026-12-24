#!/usr/bin/env python3
"""Tests for tools/link_in_order.py (stdlib unittest, needs a C compiler and Linux): the order is the one in which a program gets to its functions, whichever of its processes does."""

import os
import platform
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
IS_LINUX = sys.platform == "linux"
if IS_LINUX:
    import link_in_order as link

PROGRAM = """
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>
#define STEP(name) __attribute__((noinline)) void name(void) { __asm__ volatile(""); }
STEP(unused) STEP(third) STEP(first) STEP(in_child) STEP(second) STEP(after_exec) STEP(only_other)
int main(int argc, char **argv) {
  if (argc > 1 && !strcmp(argv[1], "--version")) { puts(argc > 2 ? argv[2] : "lajush 1.2.3"); return 0; }
  if (argc > 1 && !strcmp(argv[1], "again")) { after_exec(); return 0; }
  if (argc > 1 && !strcmp(argv[1], "other")) { first(); only_other(); return 0; }
  first(); first(); second();
  if (fork() == 0) { in_child(); execl("/proc/self/exe", "x", "again", (char *)0); _exit(1); }
  wait(0); third();
  if (fork() == 0) { execl("/bin/true", "true", (char *)0); _exit(1); }
  wait(0);
  return 0;
}
"""
STEPS = ["unused", "third", "first", "in_child", "second", "after_exec", "only_other"]


@unittest.skipUnless(IS_LINUX and shutil.which("cc") and platform.machine() in ("x86_64", "aarch64"), "needs Linux and a C compiler")
class Order(unittest.TestCase):
    """A small program whose functions stand in another order than they are called in."""

    def setUp(self):
        """Builds it at a fixed address."""
        self.folder = Path(tempfile.mkdtemp(prefix="link-in-order-"))
        self.addCleanup(shutil.rmtree, self.folder, ignore_errors=True)
        (self.folder / "program.c").write_text(PROGRAM)
        self.program = str(self.folder / "program")
        subprocess.run(["cc", "-O1", "-static", "-no-pie", "-o", self.program, str(self.folder / "program.c")], check=True)

    def test_functions_come_in_the_order_they_are_called_in(self):
        """Over all processes of a command, and over all commands; those of another program do not count."""
        with mock.patch.object(link, "COMMANDS", [("x", []), ("x", ["other"])]):
            order = link.order_of(self.program)
        self.assertEqual([name for name in order if name in STEPS], ["first", "second", "in_child", "after_exec", "third", "only_other"])

    def test_only_lajush_is_run_for_its_order(self):
        """Its unit tests are linked under the same name and must not be run."""
        self.assertTrue(link.is_lajush(self.program))
        self.assertFalse(link.is_lajush("/bin/false"))
        self.assertFalse(link.is_lajush("/bin/echo"))


@unittest.skipUnless(IS_LINUX, "needs Linux")
class Words(unittest.TestCase):
    """What rustc passes."""

    def test_a_file_of_arguments_is_read(self):
        """rustc writes one a line, with a backslash before spaces and backslashes."""
        with tempfile.NamedTemporaryFile("w", suffix=".args") as file:
            file.write("-o\n/a\\ b/lajush-1\n-Wl,x\\\\y\n")
            file.flush()
            self.assertEqual(link.words([f"@{file.name}"]), ["-o", "/a b/lajush-1", "-Wl,x\\y"])
        self.assertEqual(link.words(["-o", "x"]), ["-o", "x"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
