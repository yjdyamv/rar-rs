#!/usr/bin/env bash
# Boot the Hurd image under qemu, run the staged test binaries natively inside
# the guest, and fail the job if any test binary exits non-zero.
#
# The guest is driven entirely over the serial console, with no interactive
# login: GRUB is told to use ttyS0, gnumach to put its console on com0, and an
# `/etc/boot.d` hook (run by `/etc/rc.local`) runs the tests and powers off.
# `/etc/boot.d` names must contain no dot — `run-parts` silently skips them.
#
# Injects into a *copy* of the cached image (target/hurd-vm/hurd.img) so the
# cached image stays pristine — on a cache miss `actions/cache` re-saves whatever
# is left behind, so mutating the cache path itself would carry the previous
# run's edits forward.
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
STAGE="${HURD_TESTBINS:-target/hurd-testbins}"
WORK=target/hurd-vm
LOG="$WORK/serial.log"
MNT="$(mktemp -d)"
LOOP=""
cleanup() {
  run umount "$MNT" 2>/dev/null || true
  [ -n "$LOOP" ] && run losetup -d "$LOOP" 2>/dev/null || true
  rmdir "$MNT" 2>/dev/null || true
}
trap cleanup EXIT

[ -n "$IMG" ] && [ -f "$IMG" ] || { echo "error: no Hurd image in $CACHE" >&2; exit 1; }
[ -f "$STAGE/manifest" ] || { echo "error: no staged binaries in $STAGE (run build-tests.sh)" >&2; exit 1; }
mkdir -p "$WORK"
# Work on a copy so the cached image stays pristine (a cache miss re-saves it).
src_img="$IMG"
IMG="$WORK/hurd.img"
cp --reflink=auto "$src_img" "$IMG" 2>/dev/null || cp "$src_img" "$IMG"
: > "$LOG"

# --- inject: serial console, test binaries, boot hook ---
LOOP="$(run losetup -Pf --show "$IMG")"
# If a previous run was killed mid-test the ext2 is dirty and the guest would
# drop to a forced fsck/reboot loop; repair it offline first (fast when clean).
for p in "${LOOP}"p*; do
  [ -b "$p" ] || continue
  case "$(run blkid -o value -s TYPE "$p" 2>/dev/null || true)" in
    ext2|ext3|ext4) run e2fsck -fy "$p" >/dev/null 2>&1 || true ;;
  esac
done
PART=""
for p in "${LOOP}"p*; do
  [ -b "$p" ] || continue
  if run mount "$p" "$MNT" 2>/dev/null; then PART="$p"; break; fi
done
[ -n "$PART" ] || { echo "error: no mountable partition in $IMG" >&2; exit 1; }

CFG="$MNT/boot/grub/grub.cfg"
grep -q '^serial --unit=0' "$CFG" || \
  sed -i '1a serial --unit=0 --speed=115200\nterminal_input serial\nterminal_output serial' "$CFG"
sed -i 's|^[[:space:]]*set timeout=.*|set timeout=0|' "$CFG"
sed -i 's|root=part:2:device:hd0|root=part:2:device:hd0 console=com0|g' "$CFG"

rm -rf "$MNT/root/tests"
mkdir -p "$MNT/root/tests"
cp "$STAGE"/bin/* "$MNT/root/tests/"
chmod 755 "$MNT"/root/tests/*

mkdir -p "$MNT/etc/boot.d"
# Drop any hook left by a previous run on a reused image before installing ours.
rm -f "$MNT"/etc/boot.d/*
cat > "$MNT/etc/boot.d/99run" <<'HOOK'
#!/bin/sh
export TMPDIR=/root/tmp
mkdir -p "$TMPDIR"
there=/root/tests
total=0
failed=0
echo "=== HURD TESTS START ==="
uname -a
for t in "$there"/*; do
  total=$((total + 1))
  echo "### RUN $(basename "$t")"
  # `the_knob_inventory_matches_the_literals_read_by_the_crate` greps the crate's
  # own `src/` at the compile-time `CARGO_MANIFEST_DIR`; a pure static check with
  # no source tree here. It is covered by the regular `test` job, so skip it so a
  # red run still means a real Hurd port bug, not a missing source directory.
  "$t" --test-threads=1 --skip the_knob_inventory_matches_the_literals_read_by_the_crate
  rc=$?
  if [ "$rc" -ne 0 ]; then
    failed=$((failed + 1))
    echo "### FAIL $(basename "$t") rc=$rc"
  else
    echo "### OK $(basename "$t")"
  fi
done
echo "HURD_SUMMARY total=$total failed=$failed"
sync
poweroff
HOOK
chmod 755 "$MNT/etc/boot.d/99run"
# HURD_TEST_ARGS lets a developer run just a filter (e.g. one module) locally;
# empty in CI so the whole suite runs.
sed -i "s|--test-threads=1|--test-threads=1 ${HURD_TEST_ARGS:-}|" "$MNT/etc/boot.d/99run"
sync

run umount "$MNT"
run losetup -d "$LOOP"
LOOP=""
rmdir "$MNT" 2>/dev/null || true
trap - EXIT

# --- boot and run ---
accel=()
# GitHub's Linux runners expose /dev/kvm but a session without read/write on it
# (or a sandbox) would make qemu die instantly instead of falling back, so gate
# on actual access rather than existence.
if [ -r /dev/kvm ] && [ -w /dev/kvm ]; then accel=(-enable-kvm -cpu host); fi
echo "booting Hurd (log: $LOG, accel: ${accel[*]:-tcg}) ..."
set +e
timeout "${HURD_BOOT_TIMEOUT:-2400}" \
  qemu-system-i386 -m 2048 "${accel[@]}" \
  -drive file="$IMG",format=raw,cache=writeback -nographic -no-reboot \
  >"$LOG" 2>&1
qemu_rc=$?
set -e

echo "--- serial log ($LOG) ---"
# Print the whole console: a failure anywhere in the run must be visible, so the
# log is never truncated (repo rule: no tail/head on logs).
cat "$LOG" || true

if ! grep -qa 'HURD_SUMMARY' "$LOG"; then
  echo "::error::guest never reported HURD_SUMMARY (qemu rc=$qemu_rc); see $LOG" >&2
  exit 1
fi
summary="$(grep -a 'HURD_SUMMARY' "$LOG" | awk 'END{print}')"
echo "$summary"
failed="$(printf '%s' "$summary" | sed -E 's/.*failed=([0-9]+).*/\1/')"
if [ "$failed" != "0" ]; then
  # The full log above carries the assertion/panic text; this annotation just
  # lifts the count into the job's error banner.
  echo "::error::$failed test binaries failed on Hurd (see the serial log above)"
  exit 1
fi
echo "ok: all Hurd test binaries passed"
