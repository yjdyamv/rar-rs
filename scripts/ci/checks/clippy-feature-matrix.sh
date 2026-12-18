#!/usr/bin/env bash
# Clippy over every `rar-rs` feature combination the workspace build cannot
# cover, plus the ungated build.
#
# A workspace-wide build unifies features across crates (`rar-rs-napi` pulls in
# `parallel`), which hides targets that use a gated API without
# declaring `required-features` for it — the `mtwin` example failed
# `cargo check -p rar-rs --all-targets` for exactly that reason while the
# workspace check stayed green. That is also why the feature-on combination is
# not listed here: `crates/rar` has `default = []` and one feature, so
# `--features parallel` is byte-for-byte what
# `cargo clippy --workspace --all-features` already runs, in the step above.
#
# What is left to prove is the ungated build (where `cfg`-gated code is
# genuinely absent, so dead code and unused imports surface) and the
# `parallel`-only build (where a gated item that needs the ungated one fails to
# resolve).
#
# Shared by the `check`/`check-windows` jobs and `scripts/ci-lint.sh`;
# `scripts/dev/wsl/ci-linux.sh` keeps its own copy because it interleaves the
# loop with its step numbering.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../../.." || exit 1

for features in "" parallel; do
  printf '\n--- rar-rs features=%s\n' "${features:-<none>}"
  # Word splitting is the point: "" must stay a single empty `--features`.
  # shellcheck disable=SC2086
  cargo clippy -p rar-rs --no-default-features --features "$features" \
    --all-targets --locked -- -D warnings
done
