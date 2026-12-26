#!/usr/bin/env python3
"""Tests for tools/check_docs.py (stdlib unittest)."""

import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import check_docs as docs


class CheckDocsTests(unittest.TestCase):
    def test_only_documentation_leaves_the_programs_untested(self):
        for names in (["README.md"], ["docs/cli.md", "docs/media/lajush.mp4", "site/index.html", "release-notes/v0.0.12.md", "CHANGELOG.md"]):
            self.assertTrue(docs.only_documents(names), names)
        for names in ([], [""], ["README.md", "src/main.rs"], ["Cargo.toml"], [".github/workflows/ci.yml"], ["install.sh"], ["tests/oracle/cp.json"],
                      ["tests/fixtures/README.md"], ["vendor/brush/README.md"], ["src/docs/a.md"], ["docs"], ['"docs/\\303\\251.md"'], ["README.md.rs"]):
            self.assertFalse(docs.only_documents(names), names)

    def test_a_link_that_leads_nowhere_is_told_of(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            (root / "docs").mkdir()
            (root / "docs" / "b.md").write_text("# One `two` & three\n## Same\n## Same\n```\n# not a heading\n```\n")
            (root / "site.html").write_text('<a href="#here">x</a><p id="here"></p><img src="no.png"><a href="docs/b.md?raw=1#same">y</a>')
            good = ["docs/b.md", "docs/b.md#one-two--three", "docs/b.md#same-1", "#top", "https://example.com/x#y", "mailto:a@example.com",
                    "https://github.com/UntaDotMy/lajush/blob/dev/docs/b.md#same", "https://github.com/UntaDotMy/lajush/blob/v0.0.1/gone.md"]
            bad = ["docs/c.md", "docs/b.md#not-a-heading", "docs/b.md#same-2", "#gone", "../outside.md", "https://github.com/UntaDotMy/lajush/blob/dev/gone.md"]
            (root / "a.md").write_text("# Top\n" + "".join(f"[`x`]({link})\n" for link in good + bad) + "`[x](code.md)` and `one\n[x](code.md)`\n```\n[x](code.md)\n```\n[z]: none.md\n")
            found = docs.dead_links(root, ["a.md", "site.html"])
            self.assertEqual([line.split(": ")[1] for line in found], bad + ["none.md", "no.png"])


if __name__ == "__main__":
    unittest.main()
