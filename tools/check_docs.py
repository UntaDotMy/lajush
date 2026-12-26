#!/usr/bin/env python3
"""Checks the documentation: every link and anchor in it leads somewhere. With --only it says whether the files named on its input are all documentation."""

import html
import re
import subprocess
import sys
from pathlib import Path
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[1]
DOCUMENT = re.compile(r"(README|CHANGELOG|CONTRIBUTING|CONTRIBUTORS|SECURITY)\.md|(docs|release-notes|site)/.+")
FENCE = re.compile(r"^ {0,3}(```+|~~~+).*?^ {0,3}\1[`~]*\s*?$", re.M | re.S)
CODE = re.compile(r"(?<!`)(`+)(?!`)(?:(?!\n[ \t]*\n).)+?(?<!`)\1(?!`)", re.S)
LINK = re.compile(r"\]\(\s*<?([^\s()<>]+(?:\([^\s()]*\)[^\s()<>]*)?)>?(?:\s+\"[^\"]*\")?\s*\)|^ {0,3}\[[^\]]+\]:\s*<?([^\s>]+)", re.M)
ATTRIBUTE = re.compile(r"""\b(?:href|src|poster)\s*=\s*["']([^"']+)["']""")
OWN = re.compile(r"https://github\.com/UntaDotMy/lajush/(?:blob|tree|raw)/(?:dev|HEAD)/(.+)")
OUTSIDE = re.compile(r"[a-zA-Z][a-zA-Z0-9+.-]*:|//")


def only_documents(names):
    """@param names: the changed files. @returns whether there are any, and all are documentation."""
    return bool(names) and all(DOCUMENT.fullmatch(name) for name in names)


def anchors(text, is_page):
    """@param text: a document. @param is_page: whether it is HTML. @returns the names that a link to a place in it may use."""
    found = set(re.findall(r"""\b(?:id|name)\s*=\s*["']([^"']+)["']""", text))
    if is_page:
        return found
    seen = {}
    for heading in re.findall(r"^ {0,3}#{1,6}[ \t]+(.+?)[ \t]*#*[ \t]*$", FENCE.sub("", text), re.M):
        plain = html.unescape(re.sub(r"<[^>]+>", "", re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", heading)))
        slug = re.sub(r"[^\w\- ]", "", plain.lower().strip()).replace(" ", "-")
        count = seen.get(slug, 0)
        seen[slug] = count + 1
        found.add(f"{slug}-{count}" if count else slug)
    return found


def links(text, is_page):
    """@param text: a document. @param is_page: whether it is HTML. @returns what it links to."""
    if is_page:
        return ATTRIBUTE.findall(text)
    text = CODE.sub("", FENCE.sub("", text))
    return [one or other for one, other in LINK.findall(text)] + ATTRIBUTE.findall(text)


def dead_links(root, names):
    """@param root: the repository. @param names: its documents. @returns a line for each link that leads nowhere."""
    bad = []
    for name in names:
        path = root / name
        text = path.read_text(encoding="utf-8")
        for link in links(text, path.suffix == ".html"):
            own = OWN.fullmatch(html.unescape(link))
            if not own and OUTSIDE.match(link):
                continue
            place, _, anchor = (own[1] if own else html.unescape(link)).partition("#")
            place = unquote(place.partition("?")[0])
            base = root if own or place.startswith("/") else path.parent
            target = (base / place.lstrip("/")).resolve() if place else path
            if not target.is_relative_to(root) or not target.exists():
                bad.append(f"{name}: {link}: no such file")
            elif anchor and target.suffix in (".md", ".html") and unquote(anchor) not in anchors(target.read_text(encoding="utf-8"), target.suffix == ".html"):
                bad.append(f"{name}: {link}: no such place in {target.relative_to(root)}")
    return bad


def main():
    """No parameters. @returns the exit status."""
    if sys.argv[1:] == ["--only"]:
        print(str(only_documents(sys.stdin.read().splitlines())).lower())
        return 0
    tracked = subprocess.run(["git", "ls-files", "-z"], cwd=ROOT, capture_output=True, text=True, check=True).stdout.split("\0")
    names = [name for name in tracked if DOCUMENT.fullmatch(name) and name.endswith((".md", ".html"))]
    bad = dead_links(ROOT, names)
    for line in bad:
        print(f"::error::{line}")
    print(f"{len(names)} documents, {len(bad)} dead links")
    return 1 if bad or not names else 0


if __name__ == "__main__":
    sys.exit(main())
