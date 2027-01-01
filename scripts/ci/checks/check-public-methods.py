#!/usr/bin/env python3
"""Snapshot rar-rs's public inherent methods using stable rustdoc and stdlib Python."""

import argparse
import difflib
from html.parser import HTMLParser
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[3]
SNAPSHOT = ROOT / "docs/public-methods.txt"


def normalize(text):
    # Rustdoc wraps long parameter lists and adds a trailing comma. Only
    # remove it at the line break, not in a single-element tuple type.
    text = re.sub(r"\(\s*\n\s*", "(", text)
    text = re.sub(r",\s*\n\s*\)", ")", text)
    return " ".join(text.split()).rstrip(",")


class InherentMethods(HTMLParser):
    def __init__(self):
        super().__init__()
        self.depth = 0
        self.impl = None
        self.section = ""
        self.header = None
        self.skip_link = False
        self.methods = set()

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        # The separate trait, blanket and deref lists also have method.* IDs.
        if tag == "div" and (self.depth or attrs.get("id") == "implementations-list"):
            self.depth += 1
        if not self.depth:
            return
        if tag == "section":
            self.section = attrs.get("id", "")
        elif tag in ("h3", "h4") and self.section.startswith(("impl-", "method.")):
            self.header = []
        elif self.header is not None:
            if tag == "div" and attrs.get("class") == "where":
                self.header.append(" ")
            elif tag == "a":
                # Keep local type identity (including module), not rustdoc URLs
                # or the notable-trait tooltip shown on some return types.
                _, _, local = attrs.get("title", "").partition(" rar_rs::")
                self.skip_link = bool(local) or "tooltip" in attrs.get("class", "").split()
                if local:
                    self.header.append(local)

    def handle_data(self, data):
        if self.header is not None and not self.skip_link:
            self.header.append(data)

    def handle_endtag(self, tag):
        if not self.depth:
            return
        if tag == "div":
            self.depth -= 1
        elif tag == "a":
            self.skip_link = False
        elif tag in ("h3", "h4") and self.header is not None:
            signature = normalize("".join(self.header))
            if self.section.startswith("impl-"):
                self.impl = signature
            else:
                if not self.impl or not signature.startswith("pub ") or " fn " not in signature:
                    raise ValueError(f"unexpected rustdoc method: {self.impl} / {signature}")
                self.methods.add(f"{self.impl} {{ {signature}; }}")
            self.header = None
            self.section = ""
        elif tag == "section" and self.section.startswith(("impl-", "method.")):
            raise ValueError(f"missing rustdoc header for {self.section}")


def collect(target):
    subprocess.run(
        ["cargo", "doc", "--locked", "--no-deps", "--all-features", "--lib",
         "-p", "rar-rs", "--target-dir", target],
        # Do not inherit --document-private-items from other documentation jobs.
        env={**os.environ, "CARGO_ENCODED_RUSTDOCFLAGS": "-Dwarnings"},
        cwd=ROOT, check=True,
    )
    docs = Path(target) / "doc/rar_rs"
    methods = set()
    for page in docs.rglob("*.html"):
        if not page.name.startswith(("struct.", "enum.", "union.")):
            continue
        parser = InherentMethods()
        parser.feed(page.read_text(encoding="utf-8"))
        parser.close()
        # The same type can be documented through multiple re-exports.
        methods.update(parser.methods)
    if not methods:
        raise ValueError(f"no inherent methods found in {docs}; check rustdoc output")
    return sorted(methods)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--update", action="store_true", help="replace docs/public-methods.txt")
    args = cli.parse_args()
    # Cargo leaves stale pages behind when types move or disappear.
    with tempfile.TemporaryDirectory() as target:
        actual = collect(target)
    if args.update:
        SNAPSHOT.write_bytes(("\n".join(actual) + "\n").encode())
    else:
        expected = SNAPSHOT.read_text(encoding="utf-8").splitlines()
        if expected != actual:
            diff = difflib.unified_diff(
                expected, actual, "docs/public-methods.txt", "rustdoc", lineterm=""
            )
            for line in diff:
                print(line, file=sys.stderr)
            sys.exit("Public methods changed. If intentional, rerun with --update and review the diff.")
    print(f"{len(actual)} public inherent methods")


if __name__ == "__main__":
    main()
