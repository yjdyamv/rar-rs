#!/usr/bin/env bash
# Fixture tests for the release scripts the `release` and `publish` jobs run.
#
# The point is that the release payload's rules — one addon per platform, every
# WASI file present, a reproducible generated loader, no flattened-license
# collision, the release-notes grouping, the refusal to replace published bytes
# without being asked, and what the npm tarball carries — are enforced on every
# push,
# not discovered by the first tag. These scripts are pure filesystem/git logic plus a stubbed `gh`, so
# seconds of fixtures here replace a ten-target rebuild.
#
# Run from anywhere: bash scripts/ci/release/test-release-scripts.sh
# After npm run build:wasi, set TEST_WASI_CONSUMER=1 with esbuild on PATH
# to also bundle the real browser loader. Set npm_config_offline=true to
# use a populated npm cache instead of the registry for that install.
set -euo pipefail
export LC_ALL=C

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

passed=0
failed=0
ok() {
  printf 'ok   %s\n' "$1"
  passed=$((passed + 1))
}
not_ok() {
  printf 'FAIL %s\n' "$1" >&2
  failed=$((failed + 1))
}
# check <description> <needle> <haystack>
check() {
  if grep -qF -- "$2" <<<"$3"; then ok "$1"; else not_ok "$1 (missing: $2)"; fi
}
check_absent() {
  if grep -qF -- "$2" <<<"$3"; then not_ok "$1 (unexpected: $2)"; else ok "$1"; fi
}
# expect_failure <description> <command...>
expect_failure() {
  local description=$1
  shift
  if "$@" >"$tmp/out.log" 2>&1; then
    not_ok "$description (expected a failure, exited 0)"
  else
    ok "$description"
  fi
}

# ---------------------------------------------------------------------------
# release-notes.sh
# ---------------------------------------------------------------------------
g() { git -c user.name=ci -c user.email=ci@example.invalid -c commit.gpgsign=false "$@"; }
commit() { g commit -q --allow-empty -m "$1"; }

repo="$tmp/repo"
mkdir -p "$repo"
cd "$repo"
git init -q

commit 'feat(core): add thing'
commit 'fix: repair thing'
g tag v0.1.0
commit 'feat: second thing'
commit 'fix(reader): escape path'
commit 'docs: explain thing'
commit 'random work'
g tag v0.2.0
commit 'perf: speed up'
g tag v0.3.0

notes=$(GITHUB_REPOSITORY=example/rar-rs bash "$here/release-notes.sh" v0.2.0)
check 'notes: features section' '### Features' "$notes"
check 'notes: fix section' '### Fixes' "$notes"
check 'notes: other section' '### Other changes' "$notes"
check 'notes: feat listed' '- feat: second thing' "$notes"
check 'notes: scoped fix listed' '- fix(reader): escape path' "$notes"
check 'notes: unmatched subject lands in Other' '- random work' "$notes"
check 'notes: docs counted, not listed' '_1 documentation, style, chore and test commits are omitted' "$notes"
check 'notes: commit outside the range is not listed' 'compare/v0.1.0...v0.2.0' "$notes"
check_absent 'notes: range ends at the tag' 'perf: speed up' "$notes"
check_absent 'notes: unreleased work stays out' 'feat(core): add thing' "$notes"

# Re-releasing an old tag must diff against the previous tag merged into it, not
# against the newest tag (which would produce an empty range and a blank page).
notes=$(GITHUB_REPOSITORY=example/rar-rs bash "$here/release-notes.sh" v0.3.0)
check 'notes: re-release uses the merged previous tag' 'compare/v0.2.0...v0.3.0' "$notes"
check 'notes: newest range lists perf' '- perf: speed up' "$notes"

# First release: no previous tag, so the range starts at the root commit.
cd "$tmp"
mkdir -p first && cd first
git init -q
commit 'feat: only thing'
g tag v0.1.0
root_commit=$(git rev-list --max-parents=0 HEAD)
notes=$(GITHUB_REPOSITORY=example/rar-rs bash "$here/release-notes.sh" v0.1.0)
check 'notes: first release diffs from the root commit' "compare/${root_commit}...v0.1.0" "$notes"
check 'notes: first release lists its only commit' '- feat: only thing' "$notes"

# Without GITHUB_REPOSITORY the repo is inferred from the remote. Unset it
# explicitly: GitHub Actions exports GITHUB_REPOSITORY, so "not set locally" is
# not the same as "unset here", and the inherited value silently wins.
g remote add origin https://github.com/example/inferred.git
notes=$(env -u GITHUB_REPOSITORY bash "$here/release-notes.sh" v0.1.0)
check 'notes: repo inferred from origin' 'github.com/example/inferred/compare/' "$notes"

# OUT_FILE writes the file and keeps stdout quiet.
stdout=$(bash "$here/release-notes.sh" v0.1.0 "$tmp/notes.md" 2>/dev/null)
if [ -s "$tmp/notes.md" ] && [ -z "$stdout" ]; then
  ok 'notes: writes OUT_FILE and stays quiet'
else
  not_ok 'notes: writes OUT_FILE and stays quiet'
fi

# A tag in the OUT_FILE slot is refused, and nothing is written: this is how a
# stray `v0.18.0` body once landed in the repository root.
expect_failure 'notes: refuses a tag in the OUT_FILE slot' bash "$here/release-notes.sh" v0.1.0 v0.2.0
if [ ! -e v0.2.0 ]; then
  ok 'notes: refused tag wrote no file'
else
  not_ok 'notes: refused tag left a file behind'
  rm -f v0.2.0
fi

# A raw commit hash in the same slot is the same mistake one step removed: the
# tag passed first, the revision second, and a notes body lands in a file named
# after the hash.
expect_failure 'notes: refuses a commit in the OUT_FILE slot' bash "$here/release-notes.sh" v0.1.0 0123abc
if [ ! -e 0123abc ]; then
  ok 'notes: refused commit wrote no file'
else
  not_ok 'notes: refused commit left a file behind'
  rm -f 0123abc
fi

# A `type(scope)!:` subject is a breaking change: it gets its own heading, which
# is printed first, and is not repeated under Features/Fixes/Other. This is the
# section a reader acts on before upgrading, so it cannot hide in "Other".
mkdir -p "$tmp/brk" && cd "$tmp/brk"
git init -q
commit 'feat(core): first thing'
g tag v1.0.0
commit 'refactor(codec)!: retire the simd feature'
commit 'fix(reader)!: change the return type'
commit 'feat: an ordinary feature'
commit 'chore!: drop a dev-only knob'
commit 'unmatched work'
g tag v1.1.0
notes=$(GITHUB_REPOSITORY=example/rar-rs bash "$here/release-notes.sh" v1.1.0)
check 'notes: breaking section' '### Breaking changes' "$notes"
check 'notes: breaking refactor listed' '- refactor(codec)!: retire the simd feature' "$notes"
check 'notes: breaking fix listed' '- fix(reader)!: change the return type' "$notes"
check 'notes: breaking chore is not just counted' '- chore!: drop a dev-only knob' "$notes"
check 'notes: ordinary feature still in Features' '- feat: an ordinary feature' "$notes"
if [ "$(grep -m1 '^###' <<<"$notes")" = '### Breaking changes' ]; then
  ok 'notes: breaking section comes first'
else
  not_ok 'notes: breaking section comes first'
fi
if [ "$(grep -cF -- '- refactor(codec)!: retire the simd feature' <<<"$notes")" = 1 ]; then
  ok 'notes: breaking entry is listed once'
else
  not_ok 'notes: breaking entry is listed once'
fi
if awk '/^### Other changes/ { other = 1 } other && /^- unmatched work$/ { found = 1 } END { exit !found }' <<<"$notes"; then
  ok 'notes: unmatched subject still lands in Other'
else
  not_ok 'notes: unmatched subject still lands in Other'
fi

# ---------------------------------------------------------------------------
# collect-release-assets.sh
# ---------------------------------------------------------------------------
addon_targets=(
  darwin-arm64
  darwin-x64
  win32-x64-msvc
  win32-ia32-msvc
  win32-arm64-msvc
  linux-x64-gnu
  linux-x64-musl
  linux-arm64-gnu
  linux-arm64-musl
  linux-arm-gnueabihf
)
wasi_files=(
  rar-rs-napi.wasm32-wasi.wasm
  rar-rs-napi.wasm32-wasi.debug.wasm
  rar-rs-napi.wasi.cjs
  rar-rs-napi.wasi.d.cts
  rar-rs-napi.wasi-browser.js
  wasi-path-map.cjs
  wasi-worker.mjs
  wasi-worker-browser.mjs
)
cli_archives=(
  rar-rs-cli.darwin-arm64.tar.gz
  rar-rs-cli.darwin-x64.tar.gz
  rar-rs-cli.win32-x64-msvc.tar.gz
  rar-rs-cli.win32-ia32-msvc.tar.gz
  rar-rs-cli.win32-arm64-msvc.tar.gz
  rar-rs-cli.linux-x64-gnu.tar.gz
  rar-rs-cli.linux-x64-musl.tar.gz
  rar-rs-cli.linux-arm64-musl.tar.gz
)
expected_files=$(( ${#addon_targets[@]} + ${#wasi_files[@]} + 2 + 3 + 2 + 1 ))
expected_files_cli=$(( expected_files + ${#cli_archives[@]} ))

make_fixture() {
  local dir=$1
  rm -rf "$dir"
  mkdir -p "$dir/bindings" "$dir/wasm" "$dir/LICENSES/vendor"
  printf 'license\n' >"$dir/LICENSE"
  printf 'notice\n' >"$dir/NOTICE"
  printf 'third party\n' >"$dir/THIRD_PARTY_LICENSES.md"
  printf 'apache\n' >"$dir/LICENSES/Apache-2.0.txt"
  printf 'mit\n' >"$dir/LICENSES/vendor/MIT.txt"
  printf 'export const loader = 1;\n' >"$dir/bindings/binding.js"
  printf 'export declare const loader: 1;\n' >"$dir/bindings/binding.d.ts"
  local target
  for target in "${addon_targets[@]}"; do
    mkdir -p "$dir/bindings/$target"
    printf 'addon for %s\n' "$target" >"$dir/bindings/$target/rar-rs-napi.$target.node"
    cp "$dir/bindings/binding.js" "$dir/bindings/$target/binding.js"
    cp "$dir/bindings/binding.d.ts" "$dir/bindings/$target/binding.d.ts"
  done
  local name
  for name in "${wasi_files[@]}"; do
    printf 'wasi %s\n' "$name" >"$dir/wasm/$name"
  done
  # The CLI archives are present in every fixture; a run without `--cli` ignores
  # them, and the `--cli` cases below are what require them.
  mkdir -p "$dir/bindings/cli"
  local archive
  for archive in "${cli_archives[@]}"; do
    printf 'cli %s\n' "$archive" >"$dir/bindings/cli/$archive"
  done
}

fixture="$tmp/assets"
make_fixture "$fixture"
bash "$here/collect-release-assets.sh" \
  "$fixture/bindings" "$fixture/wasm" "$fixture/release" "$fixture" >/dev/null

count=$(find "$fixture/release" -maxdepth 1 -type f | wc -l | tr -d ' ')
if [ "$count" = "$expected_files" ]; then
  ok "assets: complete payload ($count files)"
else
  not_ok "assets: complete payload (expected $expected_files files, found $count)"
fi

if (cd "$fixture/release" && sha256sum --quiet -c SHA-256SUMS >/dev/null); then
  ok 'assets: SHA-256SUMS verifies every shipped file'
else
  not_ok 'assets: SHA-256SUMS verifies every shipped file'
fi

if grep -qxF 'SHA-256SUMS' <(sed 's/^[0-9a-f]*  //' "$fixture/release/SHA-256SUMS"); then
  not_ok 'assets: the manifest does not hash itself'
else
  ok 'assets: the manifest does not hash itself'
fi

if [ -f "$fixture/release/THIRD_PARTY_LICENSE-vendor__MIT.txt" ]; then
  ok 'assets: nested license text is flattened'
else
  not_ok 'assets: nested license text is flattened'
fi

if [ -f "$fixture/release/binding.js" ]; then
  ok 'assets: one copy of the generated loader'
else
  not_ok 'assets: one copy of the generated loader'
fi

# `--cli` is the `release` job's mode: it also requires and copies one rar/unrar
# archive per CLI row of the build matrix. A fresh fixture, because collect is
# not idempotent for the flattened license names (the second pass would collide
# with the files the first one left in `release/`).
make_fixture "$fixture"
bash "$here/collect-release-assets.sh" --cli \
  "$fixture/bindings" "$fixture/wasm" "$fixture/release" "$fixture" >/dev/null
cli_count=$(find "$fixture/release" -maxdepth 1 -type f | wc -l | tr -d ' ')
if [ "$cli_count" = "$expected_files_cli" ]; then
  ok "assets: a --cli payload carries the CLI archives too ($cli_count files)"
else
  not_ok "assets: a --cli payload (expected $expected_files_cli files, found $cli_count)"
fi
if [ -f "$fixture/release/rar-rs-cli.linux-x64-musl.tar.gz" ]; then
  ok 'assets: the CLI archive reaches the payload'
else
  not_ok 'assets: the CLI archive reaches the payload'
fi

# Negative cases: each rule that protects a release must actually fire.
make_fixture "$fixture"
rm "$fixture/bindings/linux-arm-gnueabihf/rar-rs-napi.linux-arm-gnueabihf.node"
expect_failure 'assets: missing addon fails' bash "$here/collect-release-assets.sh" \
  "$fixture/bindings" "$fixture/wasm" "$fixture/release" "$fixture"

make_fixture "$fixture"
mkdir -p "$fixture/bindings/extra"
cp "$fixture/bindings/linux-x64-gnu/rar-rs-napi.linux-x64-gnu.node" \
  "$fixture/bindings/extra/rar-rs-napi.linux-x64-gnu.node"
expect_failure 'assets: duplicated addon fails' bash "$here/collect-release-assets.sh" \
  "$fixture/bindings" "$fixture/wasm" "$fixture/release" "$fixture"

make_fixture "$fixture"
printf 'export const loader = 2;\n' >"$fixture/bindings/darwin-arm64/binding.js"
expect_failure 'assets: loader that differs between targets fails' bash "$here/collect-release-assets.sh" \
  "$fixture/bindings" "$fixture/wasm" "$fixture/release" "$fixture"

make_fixture "$fixture"
rm "$fixture/wasm/wasi-worker.mjs"
expect_failure 'assets: missing WASI file fails' bash "$here/collect-release-assets.sh" \
  "$fixture/bindings" "$fixture/wasm" "$fixture/release" "$fixture"

make_fixture "$fixture"
rm -rf "$fixture/LICENSES"
expect_failure 'assets: missing license tree fails' bash "$here/collect-release-assets.sh" \
  "$fixture/bindings" "$fixture/wasm" "$fixture/release" "$fixture"

make_fixture "$fixture"
printf 'dupes\n' >"$fixture/LICENSES/vendor__MIT.txt"
expect_failure 'assets: flattened license collision fails' bash "$here/collect-release-assets.sh" \
  "$fixture/bindings" "$fixture/wasm" "$fixture/release" "$fixture"

make_fixture "$fixture"
rm "$fixture/bindings/cli/rar-rs-cli.win32-arm64-msvc.tar.gz"
expect_failure 'assets: a CLI build that never ran fails the --cli payload' \
  bash "$here/collect-release-assets.sh" --cli \
  "$fixture/bindings" "$fixture/wasm" "$fixture/release" "$fixture"

# ---------------------------------------------------------------------------
# publish-crates.sh: the sparse index path is a URL built from the crate name,
# and the skip rule is what makes a re-leased tag a no-op instead of a failure
# on the versions that are already up. A `file://` index exercises both
# branches without a network or a token.
# ---------------------------------------------------------------------------
publish="$here/publish-crates.sh"
check 'publish: a long name splits into two directories' \
  'ra/r-/rar-rs' "$(bash "$publish" --index-path rar-rs)"
check 'publish: a three character name nests under its first letter' \
  '3/a/abc' "$(bash "$publish" --index-path abc)"

# A stub `curl` stands in for the registry: only the names it was given a file
# for exist, so the dry run proves both branches without a network or a token.
fake_index="$tmp/fake-index"
stub_bin="$tmp/bin"
mkdir -p "$fake_index" "$stub_bin"
tree_version=$(sed -n '/^\[package\]/,/^\[/{s/^version[[:space:]]*=[[:space:]]*"\(.*\)"/\1/p}' \
  "$here/../../../crates/rar/Cargo.toml" | head -1)
printf '{"name":"rar-rs","vers":"%s"}\n' "$tree_version" >"$fake_index/rar-rs"
cat >"$stub_bin/curl" <<'STUB'
#!/usr/bin/env bash
# Emulates `curl -fsS <url>` against $FAKE_INDEX: the last path segment is the
# crate name, and a missing file is the sparse index's 404.
for arg in "$@"; do url=$arg; done
if [ -f "$FAKE_INDEX/${url##*/}" ]; then cat "$FAKE_INDEX/${url##*/}"; else exit 22; fi
STUB
chmod +x "$stub_bin/curl"
dry=$(PATH="$stub_bin:$PATH" FAKE_INDEX="$fake_index" bash "$publish" --dry-run)
check 'publish: skips the crate already in the index' "skip  rar-rs $tree_version" "$dry"
check 'publish: still publishes the crates that are missing' 'would publish rar-cli' "$dry"

# The list is data: a crate added to the workspace but not to the script would
# compile, test and release, and never reach the registry — the failure is
# silent until someone tries to install the new name.
script_crates=$(sed -n 's/^CRATES=(\(.*\))$/\1/p' "$publish" | tr ' ' '\n' | sort)
workspace_crates=$(for manifest in "$here"/../../../crates/*/Cargo.toml; do
  sed -n '/^\[package\]/,/^\[/{s/^name[[:space:]]*=[[:space:]]*"\(.*\)"/\1/p}' "$manifest"
done | sort)
if [ "$script_crates" = "$workspace_crates" ]; then
  ok 'publish: the crate list covers every workspace crate'
else
  not_ok "publish: crate list is [$script_crates], workspace has [$workspace_crates]"
fi

# ---------------------------------------------------------------------------
# publish-npm.sh: one package carrying every platform binary. What a fixture
# proves is exactly what a real tag would get wrong — a target shipping without
# its addon, an artifact that never reaches the tarball, a notice dropped from
# `files`, a README that ignores the package's own copy, or a staged manifest
# that still names per-platform packages nobody publishes any more.
# ---------------------------------------------------------------------------
npm_publish="$here/publish-npm.sh"
# `json()` in the script reads package.json with node, and node.exe does not
# resolve the `/tmp/...` spelling Git Bash hands out — give the fixture the
# Windows form here and the plain path on Linux.
fixture=$(cd "$tmp" && { pwd -W 2>/dev/null || pwd; })/npm
payload="$fixture/payload"
root="$fixture/root"
npm_package="$root/crates/rar-napi"
mkdir -p "$payload" "$npm_package/LICENSES"

# Three native targets plus the WASI one stand in for the real matrix: the
# script derives what it expects from `napi.targets`, so a fixture with three
# triples and three addons exercises the same arithmetic as ten.
source_package="$here/../../../crates/rar-napi"
cp "$source_package/rar-rs.js" "$source_package/package.json" "$npm_package/"
node - "$npm_package/package.json" <<'JS'
const fs = require('node:fs')
const path = process.argv[2]
const manifest = require(path)
manifest.version = '1.2.3'
manifest.napi.targets = [
  'x86_64-pc-windows-msvc',
  'aarch64-apple-darwin',
  'x86_64-unknown-linux-gnu',
  'wasm32-wasip1-threads',
]
fs.writeFileSync(path, JSON.stringify(manifest, null, 2))
JS
for file in rar-rs.d.ts binding.d.ts LICENSE NOTICE THIRD_PARTY_LICENSES.md wasi-path-map.cjs; do
  printf '%s\n' "$file" >"$npm_package/$file"
done
printf 'MIT\n' >"$npm_package/LICENSES/MIT.txt"
printf '# rar-rs\n\nROOT-README marker.\n' >"$root/README.md"
for file in rar-rs-napi.win32-x64-msvc.node rar-rs-napi.darwin-arm64.node \
  rar-rs-napi.linux-x64-gnu.node rar-rs-napi.wasm32-wasi.wasm \
  rar-rs-napi.wasi.cjs rar-rs-napi.wasi.d.cts wasi-worker.mjs wasi-worker-browser.mjs; do
  printf '%s\n' "$file" >"$payload/$file"
done

# Stand in for the generated loaders, not the public wrappers. The condition
# marker in the progress event proves which one was actually called.
node - "$npm_package" "$payload" <<'JS'
const fs = require('node:fs')
const [pkg, payload] = process.argv.slice(2)
const entry = fs.readFileSync(`${pkg}/rar-rs.js`, 'utf8')
const names = [...entry.matchAll(/^module\.exports\.(\w+) = wrapped\.\1$/gm)].map(m => m[1])
for (const condition of ['default', 'browser']) {
  const browser = condition === 'browser'
  const path = browser ? `${payload}/rar-rs-napi.wasi-browser.js` : `${pkg}/binding.js`
  const prefix = browser ? 'export const ' : 'module.exports.'
  const binding = names.map(name => `${prefix}${name} = operation`).join('\n')
  fs.writeFileSync(path, `
    function operation(_, progress) {
      progress(null, { done: 1, total: 2, condition: '${condition}' })
      return Promise.reject(new Error('[rar-rs:encrypted] password required'))
    }
    ${binding}
  `)
}
JS

# The stub answers the two commands the script makes: `view` decides the skip
# rule from $FAKE_NPM_PUBLISHED (one `name@version` per line), and `publish`
# records the name it was handed, so a publish that never happened is visible.
cat >"$stub_bin/npm" <<'STUB'
#!/usr/bin/env bash
case "${1:-}" in
  view) grep -qxF -- "$2" "$FAKE_NPM_PUBLISHED" 2>/dev/null ;;
  publish)
    grep -o '"name": *"[^"]*"' package.json |
      sed 's/.*"\([^"]*\)"$/\1/' >>"$FAKE_NPM_LOG"
    ;;
  *) exit 1 ;;
esac
STUB
chmod +x "$stub_bin/npm"

published="$tmp/npm-published"
log="$tmp/npm-log"
stage="$fixture/stage"
: >"$published"
: >"$log"
mkdir -p "$tmp/empty-home"
run_npm() {
  PATH="$stub_bin:$PATH" ROOT="$root" NPM_STAGE_DIR="$stage" \
    NODE_AUTH_TOKEN=fixture-token HOME="$tmp/empty-home" \
    FAKE_NPM_PUBLISHED="$published" FAKE_NPM_LOG="$log" \
    bash "$npm_publish" "$payload" "$@"
}
staged="$stage/@yjdyamv/rar-rs"

plan=$(run_npm --dry-run)
check 'publish-npm: the dry run plans the package' \
  'would publish @yjdyamv/rar-rs 1.2.3' "$plan"
check 'publish-npm: the dry run counts every artifact' \
  'with 4 artifact(s)' "$plan"
check_absent 'publish-npm: the dry run publishes nothing' rar-rs "$(cat "$log")"

run_npm >"$tmp/npm.log"
published_count=$(wc -l <"$log" | tr -d ' ')
if [ "$published_count" = 1 ]; then
  ok 'publish-npm: publishes one package, not one per platform'
else
  not_ok "publish-npm: published [$published_count] packages, expected 1"
fi
check 'publish-npm: the published name carries the scope' '@yjdyamv/rar-rs' \
  "$(cat "$log")"

check 'publish-npm: every native addon travels with the package' \
  rar-rs-napi.linux-x64-gnu.node "$(ls "$staged")"
check 'publish-npm: the platform spelling is not needed to fill the package' \
  rar-rs-napi.win32-x64-msvc.node "$(ls "$staged")"
check 'publish-npm: the WASI binary travels too' rar-rs-napi.wasm32-wasi.wasm \
  "$(ls "$staged")"
check 'publish-npm: the WASI worker scripts travel too' wasi-worker.mjs \
  "$(ls "$staged")"
check 'publish-npm: the staged manifest globs the addons in' '"*.node"' \
  "$(cat "$staged/package.json")"
check 'publish-npm: the README comes from the repository root' ROOT-README \
  "$(cat "$staged/README.md")"
# Exercise package resolution against npm's actual files selection, not
# relative imports of the source tree or Node's forced-WASI resolver.
(
  cd "$fixture"
  mkdir -p node_modules/@yjdyamv/rar-rs
  tarball=$(npm pack --silent --ignore-scripts "$staged")
  tar -xzf "$tarball" --strip-components=1 -C node_modules/@yjdyamv/rar-rs
  node - "$npm_package/package.json" <<'JS'
const assert = require('node:assert/strict')
const source = require(process.argv[2])
const packed = require('@yjdyamv/rar-rs/package.json')
const runtime = ['@napi-rs/wasm-runtime', '@emnapi/runtime', '@emnapi/core']
assert.deepEqual(Object.keys(packed.optionalDependencies).sort(), runtime.slice().sort())
for (const name of runtime) {
  assert.ok(source.devDependencies[name], name)
  assert.equal(packed.optionalDependencies[name], source.devDependencies[name], name)
  assert.ok(!packed.dependencies?.[name], name)
  assert.ok(!(name in packed.devDependencies), name)
}
JS
  cat >check.mjs <<'JS'
import assert from 'node:assert/strict'
import { createArchive, RarError, isRarError } from '@yjdyamv/rar-rs'

const events = []
for (const callback of [
  event => events.push(event),
  (err, event) => {
    assert.equal(err, null)
    events.push(event)
  },
]) {
  await assert.rejects(createArchive({}, callback), error => {
    assert.ok(error instanceof RarError && isRarError(error))
    assert.equal(error.rarCode, 'encrypted')
    assert.equal(error.message, 'password required')
    return true
  })
}
const expected = { done: 1, total: 2, condition: process.argv[2] }
assert.deepEqual(events, [expected, expected])
JS
  node check.mjs default
  node --conditions=browser check.mjs browser
)
ok 'publish-npm: the staged manifest names no platform packages'
ok 'publish-npm: packed WASI runtimes use the build manifest versions'
ok 'publish-npm: packed default and browser entries adapt progress and errors'
check 'publish-npm: the notices travel with the package' NOTICE "$(ls "$staged")"
check 'publish-npm: the license texts travel with the package' MIT.txt \
  "$(ls "$staged/LICENSES")"

# A package README (`crates/rar-napi/README.md`, the Node-facing one) wins over
# the repository root README when it exists; the fixture above has none, so the
# check just above proves the root fallback.
printf '# rar-rs (node)\n\nPACKAGE-README marker.\n' >"$npm_package/README.md"
: >"$log"
run_npm >"$tmp/npm2.log"
check 'publish-npm: the package README wins when present' PACKAGE-README \
  "$(cat "$staged/README.md")"

# A version already on the registry is a skip, not a failure: npm owns a
# version number forever, so re-running a half-finished publish has to work.
printf '@yjdyamv/rar-rs@1.2.3\n' >"$published"
: >"$log"
skipped=$(run_npm)
check 'publish-npm: skips a version already on the registry' \
  'skip  @yjdyamv/rar-rs 1.2.3' "$skipped"
check_absent 'publish-npm: a skipped package is not published' rar-rs \
  "$(cat "$log")"
: >"$published"

# No token and no `~/.npmrc` must fail before the first publish, naming the
# secret: npm can only take a token for a *new* package name, so the
# alternative is a bare `ENEEDAUTH` after the Release has gone up.
expect_failure 'publish-npm: a run without credentials fails' \
  env -u NODE_AUTH_TOKEN HOME="$tmp/empty-home" PATH="$stub_bin:$PATH" \
  ROOT="$root" bash "$npm_publish" "$payload"
check 'publish-npm: a run without credentials names the secret' \
  'no npm credentials' "$(cat "$tmp/out.log")"

# npm's OIDC exchange is the other way in, and it is the one CI uses: the job
# grants `id-token: write` and Actions exports `ACTIONS_ID_TOKEN_REQUEST_URL`.
# A run with no token at all must therefore proceed (here: to the skip rule).
printf '@yjdyamv/rar-rs@1.2.3\n' >"$published"
oidc_run=$(env -u NODE_AUTH_TOKEN ACTIONS_ID_TOKEN_REQUEST_URL=https://example.invalid/token \
  PATH="$stub_bin:$PATH" ROOT="$root" NPM_STAGE_DIR="$stage" HOME="$tmp/empty-home" \
  FAKE_NPM_PUBLISHED="$published" FAKE_NPM_LOG="$log" bash "$npm_publish" "$payload")
check 'publish-npm: an OIDC identity alone is enough to run' \
  'skip  @yjdyamv/rar-rs 1.2.3' "$oidc_run"
: >"$published"

# The payload is the authority: an addon the build matrix promised but the
# payload does not carry must fail here, not publish a package that installs on
# that platform and cannot load.
mv "$payload/rar-rs-napi.darwin-arm64.node" "$tmp/held-addon.node"
expect_failure 'publish-npm: a target without its artifact fails' run_npm
check 'publish-npm: a missing build is named' 'a build is missing' \
  "$(cat "$tmp/out.log")"
mv "$tmp/held-addon.node" "$payload/rar-rs-napi.darwin-arm64.node"

sed -i.bak '/"NOTICE",/d' "$npm_package/package.json"
expect_failure 'publish-npm: a files list without the notices fails' run_npm
check 'publish-npm: a missing notice is named' 'does not list NOTICE' \
  "$(cat "$tmp/out.log")"
mv "$npm_package/package.json.bak" "$npm_package/package.json"

# Not just the `main`: a package that ships without its WASI worker scripts
# installs fine and then cannot spawn, which is the failure this check exists
# to stop — it is how this repo's own payload was missing them.
mv "$payload/wasi-worker.mjs" "$tmp/held-worker.mjs"
expect_failure 'publish-npm: a payload missing a listed file fails' run_npm
check 'publish-npm: a missing listed file is named' 'wasi-worker.mjs' \
  "$(cat "$tmp/out.log")"
mv "$tmp/held-worker.mjs" "$payload/wasi-worker.mjs"

# The fast fixture needs neither a WASI build nor a registry. When both the
# build and npm packages are available, resolve the actual imports outside
# the repository and the mock consumer. Bundle the URL-loaded worker too.
if [[ ${TEST_WASI_CONSUMER:-0} == 1 ]]; then
  cp "$source_package"/{rar-rs-napi.wasi-browser.js,wasi-worker-browser.mjs,rar-rs-napi.wasm32-wasi.wasm} "$payload/"
  run_npm --dry-run >"$tmp/npm-consumer.log"
  (
    mkdir "$tmp/consumer"
    cd "$tmp/consumer"
    unset NODE_PATH
    echo '{"private":true}' >package.json
    tarball=$(npm pack --silent --ignore-scripts "$staged")
    npm install --ignore-scripts --omit=dev --omit=optional --no-audit --no-fund "./$tarball"
    test ! -d node_modules/@napi-rs/wasm-runtime
    cp "$fixture/check.mjs" .
    node check.mjs default
    npm ci --ignore-scripts --omit=dev --include=optional --no-audit --no-fund
    echo "export * from '@yjdyamv/rar-rs'" >index.mjs
    esbuild index.mjs node_modules/@yjdyamv/rar-rs/wasi-worker-browser.mjs \
      --bundle --platform=browser --format=esm --outdir=dist --metafile=meta.json
    node -e "require('node:assert/strict').ok(require('./meta.json').inputs['node_modules/@yjdyamv/rar-rs/rar-rs-napi.wasi-browser.js'])"
  )
  ok 'publish-npm: a native consumer loads without the optional WASI runtime'
  ok 'publish-npm: a clean consumer bundles the real browser loader and worker'
fi

# ---------------------------------------------------------------------------
# The lists that have to agree: what the build matrix produces (addons and the
# CLI archives) and what the release insists on. Editing one without the other
# is the failure mode this whole file exists to catch, so check it here rather
# than in a comment.
# ---------------------------------------------------------------------------
matrix_addons=$(grep -o "addon: '[^']*'" "$here/build-matrix.js" | sed "s/addon: '//; s/'$//" | sort)
release_addons=$(grep -o 'rar-rs-napi\.[a-z0-9-]*\.node' "$here/collect-release-assets.sh" | sort -u)
if [ "$matrix_addons" = "$release_addons" ]; then
  ok 'contract: the build matrix ships exactly the addons the release expects'
else
  not_ok 'contract: the build matrix and the release addon lists disagree'
  diff <(echo "$release_addons") <(echo "$matrix_addons") >&2 || true
fi

matrix_cli=$(grep -oE "cli: '[^']+'" "$here/build-matrix.js" | sed "s/cli: '//; s/'$//" | sort)
release_cli=$(grep -o 'rar-rs-cli\.[a-z0-9.-]*\.tar\.gz' "$here/collect-release-assets.sh" | sort -u)
if [ "$matrix_cli" = "$release_cli" ]; then
  ok 'contract: the build matrix ships exactly the CLI archives the release expects'
else
  not_ok 'contract: the build matrix and the release CLI lists disagree'
  diff <(echo "$release_cli") <(echo "$matrix_cli") >&2 || true
fi

smoke_entries=$(grep -c '^    smoke: true' "$here/build-matrix.js" || true)
if [ "$smoke_entries" = "1" ]; then
  ok 'contract: exactly one smoke entry for pull requests'
else
  not_ok "contract: expected exactly one smoke entry, found $smoke_entries"
fi

printf '\n%d passed, %d failed\n' "$passed" "$failed"
(( failed == 0 ))
