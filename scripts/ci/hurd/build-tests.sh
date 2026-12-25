#!/usr/bin/env bash
# Cross-build the Hurd test binaries with `-Z build-std` and stage them for the
# VM. Each executable is copied to $STAGE/bin/<n>-<pkg>-<target> and listed in
# $STAGE/manifest so `run-in-vm.sh` knows how many to expect.
#
# Requires: nightly with `rust-src`, `clang`, and a sysroot from
# `extract-sysroot.sh` (clang is the cross linker; RUSTFLAGS points it at the
# Hurd sysroot and the GCC runtime inside it).
set -euo pipefail

SYSROOT="${HURD_SYSROOT:-.cache/hurd/sysroot}"
TARGET=i686-unknown-hurd-gnu
STAGE="${HURD_TESTBINS:-target/hurd-testbins}"
GCCDIR="$(find "$SYSROOT/usr/lib/gcc/i686-gnu" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | sort -V | awk 'END{print}')"
[ -n "$GCCDIR" ] || { echo "error: no Hurd sysroot at $SYSROOT (run extract-sysroot.sh)" >&2; exit 1; }

export CARGO_TARGET_I686_UNKNOWN_HURD_GNU_LINKER=clang
export RUSTFLAGS="-C link-arg=--target=i686-unknown-gnu -C link-arg=--sysroot=$SYSROOT -C link-arg=-B$GCCDIR -C link-arg=-B$SYSROOT/usr/lib/i386-gnu -C link-arg=-B$SYSROOT/usr/lib"

rm -rf "$STAGE"
mkdir -p "$STAGE/bin"
MSGS="$(mktemp)"
trap 'rm -f "$MSGS"' EXIT

# Suites mirror `test-powerpc`, minus `--test cli_behavior`: unlike qemu-user, a
# real Hurd guest *can* spawn a native child, but we keep this first cut to the
# hermetic in-process suites (rar-rs lib, rar-cli bin, rar-rs-napi lib) so a red
# run means a port
# bug, not a subprocess/env surprise. Each is `--no-run` so the test harness is
# compiled for the target; the guest only executes.
build_suite() {
  echo ">>> cargo test --no-run $*"
  cargo +nightly test --no-run --target "$TARGET" -Z build-std=std,panic_abort \
    --message-format=json "$@" >> "$MSGS"
}

build_suite -p rar-rs --lib --all-features --locked
build_suite -p rar-cli --bins --locked
build_suite -p rar-rs-napi --lib --locked

python3 - "$MSGS" "$STAGE" <<'PY'
import json, os, shutil, sys, re
msgs, stage = sys.argv[1], sys.argv[2]
rows, i, seen = [], 0, set()

def slug(s):
    return re.sub(r"[^A-Za-z0-9_.-]", "_", s)
for line in open(msgs, encoding="utf-8", errors="replace"):
    line = line.strip()
    if not line:
        continue
    try:
        m = json.loads(line)
    except ValueError:
        continue
    if m.get("reason") != "compiler-artifact":
        continue
    exe = m.get("executable")
    if not exe or not m.get("profile", {}).get("test"):
        continue
    if exe in seen:
        continue
    seen.add(exe)
    i += 1
    name = slug(m["target"]["name"])
    dst = f"{i:02d}-{name}"
    shutil.copy2(exe, os.path.join(stage, "bin", dst))
    rows.append((dst, exe))

with open(os.path.join(stage, "manifest"), "w", encoding="utf-8") as fh:
    for dst, exe in rows:
        fh.write(f"{dst}\t{exe}\n")
print(f"staged {len(rows)} test binaries")
for dst, _ in rows:
    print("  ", dst)
if not rows:
    sys.exit("error: no test executables were produced")
PY
