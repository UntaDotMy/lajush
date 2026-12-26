#!/usr/bin/env python3
"""Tests for tools/bench_rivals.py (stdlib unittest, no build needed): the answers that every lane is held to are the ones bash gives, and a wrong or missing answer never counts as a fast one."""

import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bench_rivals as bench
from test_bench_fastsh import bash_path


class Answers(unittest.TestCase):
    """The made-up repository and what is asked of it."""

    def setUp(self):
        """A small repository: the same files, fewer of them."""
        self.root = Path(tempfile.mkdtemp(prefix="lajush-rivals-test-"))
        self.addCleanup(shutil.rmtree, self.root, ignore_errors=True)
        with mock.patch.multiple(bench, FOLDERS=12, FILES=20, LOG_LINES=3000, RECORDS=50):
            self.facts = bench.make_repository(self.root)
            self.rows = bench.rows(self.facts)

    def test_bash_gives_the_answers_the_rows_expect(self):
        """Each row but the slow job, asked of bash."""
        exe = bash_path()
        if not exe:
            self.skipTest("no bash")
        shell = bench.Bash(exe, self.root)
        for name, command, patterns in self.rows:
            if name != "a job left in the background":
                with self.subTest(name):
                    text, failed, _ = shell.call(command)
                    self.assertTrue(bench.is_right(text, failed, patterns), f"{command}: {text[:300]!r}, not {patterns}")

    def test_powershell_gives_the_answers_the_rows_expect(self):
        """The same rows, asked of every PowerShell there is, each in one process."""
        names = [name for name, _, _ in self.rows]
        self.assertFalse(set(bench.POWERSHELL) - set(names) - set(bench.BATCH))
        found = [exe for exe in (shutil.which("pwsh"), os.name == "nt" and shutil.which("powershell")) if exe]
        if not found:
            self.skipTest("no PowerShell")
        asked = {command: bench.POWERSHELL.get(name, command) for name, command, _ in self.rows} | {bench.BATCH[3]: bench.POWERSHELL[bench.BATCH[3]]}
        for exe in found:
            shell = bench.PowerShell(exe, self.root, asked)
            for name, command, patterns in self.rows:
                with self.subTest(name, exe=exe):
                    text, failed, detail = shell.call(command)
                    self.assertTrue(bench.is_right(text, failed, patterns), f"{asked[command]}: {text[:300]!r} {detail}, not {patterns}")
            self.assertIn("1003", shell.batch([bench.BATCH[3]])[0])
            shell.close()

    def test_bash_answers_rightly_after_every_change(self):
        """bash reads the files anew each time, so a step that it fails asks for the wrong thing; a server that never looks again fails them all."""

        class Stale:
            """Gives its first answer to a command for ever, whatever word is asked for."""

            def call(self, command):
                """@param command: a command line."""
                return re.search(r"\d{6}", command)[0].join(("was_", "\n")), False, None

        exe = bash_path()
        if not exe:
            self.skipTest("no bash")
        servers = {"bash": bench.Bash(exe, self.root), "stale": Stale()}
        for name, right, _ in bench.ask_after_changes(self.root, servers, ["bash", "stale"], 1):
            self.assertEqual(right, {"bash": 1, "stale": 0}, name)

    def test_a_wrong_answer_is_told_from_a_right_one(self):
        """An answer that lacks what a row wants, and one that failed."""
        for name, _, patterns in self.rows:
            with self.subTest(name):
                self.assertFalse(bench.is_right("nothing of the kind", False, patterns))
                self.assertFalse(bench.is_right("", True, patterns))


class Verdicts(unittest.TestCase):
    """What a row's times come to."""

    def test_only_a_clear_lead_is_won(self):
        """won and lost need rounds that do not overlap; a wrong answer beats nobody and is beaten by any."""
        cases = [
            ("won", {"lajush": [1, 2], "bash": [3, 4], "fastsh": [5, 6]}),
            ("won", {"lajush": [1, 2], "bash": None, "fastsh": [5, 6]}),
            ("behind", {"lajush": [2, 4], "bash": [5, 6], "PowerShell 5.1": [1, 3]}),
            ("lost", {"lajush": [5, 6], "bash": [3, 4], "fastsh": [9, 9]}),
            ("ahead", {"lajush": [1, 2, 9], "bash": [3, 4, 5]}),
            ("behind", {"lajush": [3, 5, 6], "bash": [2, 4, 5]}),
            ("wrong", {"lajush": None, "bash": [3, 4]}),
        ]
        for word, cells in cases:
            with self.subTest(word=word, cells=cells):
                self.assertEqual(bench.verdict(cells), word)


class Memory(unittest.TestCase):
    """The processes that count as a server's."""

    def test_only_the_server_and_what_it_started_count(self):
        """Two processes of this Python, the first of which starts one more, and a path where nothing runs."""
        exe = os.path.realpath(sys.executable)
        starts = "import subprocess, sys; subprocess.run([sys.argv[1], '-c', 'print(flush=True); input()'])"
        children = [subprocess.Popen([exe, "-c", text, exe], stdin=subprocess.PIPE, stdout=subprocess.PIPE) for text in (starts, "print(flush=True); input()")]
        for child in children:
            child.stdout.readline()
        found = bench.running(exe)
        (more, many), (less, one) = (bench.memory(exe, child.pid) for child in children)
        for child in children:
            child.communicate(b"\n")
        self.assertGreaterEqual(len(found), 3)
        self.assertEqual((many, one), (2, 1))
        self.assertGreater(more, less)
        self.assertGreater(less, 1)
        nowhere = os.path.join(tempfile.gettempdir(), "none", os.path.basename(exe))
        self.assertEqual(bench.memory(nowhere, children[0].pid), (0, 0))


if __name__ == "__main__":
    unittest.main(verbosity=2)
