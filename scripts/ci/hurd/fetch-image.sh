#!/usr/bin/env bash
# Download and unpack the Debian GNU/Hurd i386 disk image used by `test-hurd`.
#
# The image is pinned to a dated snapshot filename, not the rolling
# `debian-hurd.img` alias, so the cached download, the cross sysroot extracted
# from it, and the running guest are the same bytes on every run. Debian keeps
# the dated files under `latest/` (the 2023 and 2025 snapshots are still there),
# but if one is ever retired, point HURD_IMAGE_URL at another dated file and
# update HURD_IMAGE_SHA512 to match.
#
# The tarball is kept after unpacking (not deleted) so the workflow can cache the
# ~350 MB download instead of the multi-GB extracted sparse image, and unpack it
# each run. Unpacking is cheap and the bytes are pinned by SHA512.
set -euo pipefail

URL="${HURD_IMAGE_URL:-https://cdimage.debian.org/cdimage/ports/latest/hurd-i386/debian-hurd-i386-20260314.img.tar.xz}"
SHA512="${HURD_IMAGE_SHA512:-a413fcb417fe27dd760918f38983fc7e529d3b5a94a85fbefdff7154ca6c2126fbfa2ec58b61aff38df58c668937dcff40ab0c1c68c4bfba09e7fbbdee5c2345}"
DEST="${HURD_CACHE:-.cache/hurd}"
IMG="$DEST/debian-hurd-i386-20260314.img"
TAR="$DEST/hurd.img.tar.xz"

mkdir -p "$DEST"
if [ -f "$IMG" ]; then
  echo "reusing $IMG ($(du -h "$IMG" | cut -f1))"
  exit 0
fi

if [ -f "$TAR" ]; then
  echo "reusing cached tarball $TAR ($(du -h "$TAR" | cut -f1))"
else
  echo "downloading $URL"
  curl -fL --retry 3 --retry-delay 5 -o "$TAR.part" "$URL"
  mv "$TAR.part" "$TAR"
fi

echo "verifying SHA512 of the tarball"
got="$(sha512sum "$TAR" | awk '{print $1}')"
if [ "$got" != "$SHA512" ]; then
  echo "::error::SHA512 mismatch for $URL" >&2
  echo "  expected $SHA512" >&2
  echo "  got      $got" >&2
  rm -f "$TAR"
  exit 1
fi

echo "unpacking $TAR"
tar -xJf "$TAR" -C "$DEST"

[ -f "$IMG" ] || { echo "error: expected $IMG after unpack, found:" >&2; ls -l "$DEST" >&2; exit 1; }
echo "unpacked $IMG ($(du -h "$IMG" | cut -f1))"
