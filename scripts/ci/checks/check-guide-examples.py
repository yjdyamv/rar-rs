#!/usr/bin/env python3
"""Compile the Rust examples in the user guides against the current workspace."""

import json
from pathlib import Path
import subprocess


ROOT = Path(__file__).resolve().parents[3]


def main():
    # Use Cargo's actual artifact paths: a configured build-dir need not contain
    # target/debug/deps. Pass only the dependency directories of this build.
    build = subprocess.run(
        ["cargo", "build", "--locked", "-p", "rar-rs", "--lib",
         "--message-format=json-render-diagnostics"],
        cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True,
    )
    deps = set()
    library = None
    for line in build.stdout.splitlines():
        item = json.loads(line)
        if item["reason"] != "compiler-artifact":
            continue
        for filename in item["filenames"]:
            path = Path(filename)
            if path.suffix in {".rlib", ".so", ".dylib", ".dll"}:
                deps.add(path.parent)
            if item["target"]["name"] == "rar_rs" and path.suffix == ".rlib":
                library = path
    if library is None:
        raise SystemExit("cargo did not emit the rar_rs library")

    for guide in ("README.md", "docs/USAGE.md", "docs/MIGRATION.md"):
        print(f"Checking {guide}", flush=True)
        subprocess.run(
            ["rustdoc", "--test", "--edition=2024", guide, "--extern", f"rar_rs={library}",
             *(f"-Ldependency={directory}" for directory in sorted(deps))],
            cwd=ROOT, check=True,
        )


if __name__ == "__main__":
    main()
