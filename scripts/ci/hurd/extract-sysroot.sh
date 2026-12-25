#!/usr/bin/env bash
# Extract a cross sysroot for `i686-unknown-hurd-gnu` from the Hurd disk image.
#
# rustc has no `rust-std` for this tier-3 target, so the test binaries are built
# with `-Z build-std` and cross-linked by clang against the Hurd libc. There is
# no packaged cross toolchain for Hurd (`gcc-*-hurd-i386` runs *on* Hurd, not on
# Linux), so the libc headers, libs and the GCC runtime are lifted straight out
# of the same image the tests run on: `/usr` and `/lib`, symlinks preserved so
# `/lib -> usr/lib` and `/usr/lib/i386-gnu -> .` keep resolving.
#
# Needs root for losetup/mount (run via `sudo`).
set -euo pipefail

SUDO="${SUDO-sudo}"
run() { if [ -n "$SUDO" ]; then "$SUDO" "$@"; else "$@"; fi; }

CACHE="${HURD_CACHE:-.cache/hurd}"
pick_img() {
  local best="" bestsz=-1 f sz d="${1:-.cache/hurd}"
  for f in "$d"/*.img; do
    [ -f "$f" ] || continue
    sz=$(stat -c %s "$f" 2>/dev/null || echo 0)
    if [ "$sz" -gt "$bestsz" ]; then bestsz=$sz; best=$f; fi
  done
  printf '%s' "$best"
}
IMG="${HURD_IMAGE:-$(pick_img "$CACHE")}"
SYSROOT="${HURD_SYSROOT:-$CACHE/sysroot}"
MNT="$(mktemp -d)"
LOOP=""
cleanup() {
  run umount "$MNT" 2>/dev/null || true
  [ -n "$LOOP" ] && run losetup -d "$LOOP" 2>/dev/null || true
  rmdir "$MNT" 2>/dev/null || true
}
trap cleanup EXIT

[ -n "$IMG" ] && [ -f "$IMG" ] || { echo "error: no Hurd image found in $CACHE" >&2; exit 1; }
echo "image:   $IMG"
echo "sysroot: $SYSROOT"

LOOP="$(run losetup -Pf --show "$IMG")"
PART=""
for p in "${LOOP}"p*; do
  [ -b "$p" ] || continue
  if run mount -o ro "$p" "$MNT" 2>/dev/null; then PART="$p"; break; fi
done
[ -n "$PART" ] || { echo "error: no mountable partition in $IMG" >&2; exit 1; }

rm -rf "$SYSROOT"
mkdir -p "$SYSROOT"
run cp -a "$MNT/usr" "$MNT/lib" "$SYSROOT/"

# Sanity: the pieces clang needs to link must all be present.
GCCDIR="$(find "$SYSROOT/usr/lib/gcc/i686-gnu" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | sort -V | awk 'END{print}')"
for f in "$SYSROOT/usr/lib/i386-gnu/libc.so.0.3" "$SYSROOT/lib/ld.so.1" "$GCCDIR/crtbegin.o" "$GCCDIR/libgcc.a"; do
  [ -e "$f" ] || { echo "error: sysroot missing $f" >&2; exit 1; }
done
echo "ok: sysroot $(du -sh "$SYSROOT" | cut -f1), gcc runtime in $GCCDIR"
