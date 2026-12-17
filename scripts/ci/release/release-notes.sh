#!/usr/bin/env bash
# Turn commit subjects into the GitHub Release body.
#
# Commit subjects are this repo's changelog (`type(scope): summary`, see the
# `git log` history), so grouping them by prefix is enough — and unlike
# `gh release create --generate-notes` it regenerates on every run instead of
# freezing the first run's text. Docs/style/chore/test commits are counted, not
# listed: a release page that lists 200 bullets is worse than one that points at
# the changelog for them.
#
# A subject carrying `!` before the colon (`refactor(codec)!: retire the simd
# feature`) is a breaking change, whatever its type prefix: those are listed
# first, under their own heading, because they are the part a reader has to act
# on before upgrading. They are not repeated in the other sections.
#
# A script rather than an inline step so the grouping, the previous-tag lookup
# and the no-previous-tag fallback are covered by
# `scripts/ci/release/test-release-scripts.sh` on every push.
#
# Usage: release-notes.sh TAG [OUT_FILE]
#   OUT_FILE defaults to stdout. Missing previous tag = diff against the root
#   commit's parentless history (the repo's first release).
set -euo pipefail

tag=${1:?usage: release-notes.sh TAG [OUT_FILE]}
out=${2:-}
# A tag or a commit typed into the OUT_FILE slot is a mistyped invocation, not a
# request to drop a file named like a version or a hash into the working
# directory. Both have happened: a stray `v0.18.0` body and, when the tag was
# passed as a raw hash, a stray `374fc8b5`, each one commit away from being
# committed by `git add -A`.
if [[ $out =~ ^v[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.]+)?$ ]]; then
  echo "release-notes.sh: OUT_FILE looks like a tag ($out); pass the tag first, or a path" >&2
  exit 2
fi
if [[ $out =~ ^[0-9a-f]{7,40}$ ]]; then
  echo "release-notes.sh: OUT_FILE looks like a commit ($out); pass the revision first, or a path" >&2
  exit 2
fi

# The previous **release** tag, not merely the newest tag: `--merged` keeps a
# re-release of an old tag from diffing against a newer one (which would yield
# an empty range and a blank release page).
prev="$(git tag --merged "$tag" --sort=-version:refname | grep -vx "$tag" | head -1 || true)"
if [ -n "$prev" ]; then
  range="$prev..$tag"
  base=$prev
else
  # First release: there is nothing to diff against, and `root..tag` would drop
  # the root commit itself — so list the whole history and link from the root.
  base="$(git rev-list --max-parents=0 HEAD)"
  range=$tag
fi

repo=${GITHUB_REPOSITORY:-}
if [ -z "$repo" ]; then
  url=$(git config --get remote.origin.url || true)
  case $url in
    git@github.com:*) repo=${url#git@github.com:}; repo=${repo%.git} ;;
    https://github.com/*) repo=${url#https://github.com/}; repo=${repo%.git} ;;
    *) repo='<repository>' ;;
  esac
fi

mapfile -t subjects < <(git log --no-merges --format='%s' "$range")

# The patterns live in variables: bash parses a `[[ =~ ]]` operand itself, so an
# unescaped `(` there starts a subshell and the script dies with "unexpected
# token `)`".
re_breaking='^[a-z]+(\([^)]*\))?!:'
re_feature='^(feat|perf)(\(|:|$)'
re_fix='^fix(\(|:|$)'
re_skipped='^(docs|style|chore|test)(\(|:|$)'

features=() fixes=() other=() breaking=()
skipped=0
for subject in "${subjects[@]}"; do
  if [[ $subject =~ $re_breaking ]]; then
    breaking+=("- $subject")
  elif [[ $subject =~ $re_feature ]]; then
    features+=("- $subject")
  elif [[ $subject =~ $re_fix ]]; then
    fixes+=("- $subject")
  elif [[ $subject =~ $re_skipped ]]; then
    skipped=$((skipped + 1))
  else
    other+=("- $subject")
  fi
done

# An empty array expands to nothing, so `$#` is 0 and no heading is printed —
# no section with a blank body.
print_section() {
  local title="$1"
  shift
  (( $# )) || return 0
  echo "### $title"
  echo
  printf '%s\n' "$@"
  echo
}

emit() {
  echo "## What's Changed"
  echo
  print_section 'Breaking changes' "${breaking[@]}"
  print_section 'Features' "${features[@]}"
  print_section 'Fixes' "${fixes[@]}"
  print_section 'Other changes' "${other[@]}"
  if (( skipped > 0 )); then
    echo "_$skipped documentation, style, chore and test commits are omitted; the full changelog is below._"
    echo
  fi
  echo "**Full Changelog**: https://github.com/$repo/compare/${base}...${tag}"
}

if [ -n "$out" ]; then
  emit > "$out"
  echo "notes for $tag (previous tag: ${prev:-none}) -> $out" >&2
else
  emit
fi
