#!/usr/bin/env bash
# One-command unit tests for the connector maintenance-window routing module.
#
# Compiles crates/router/src/core/payments/routing/maintenance_window.rs and its unit tests in the
# isolated harness bundled with the maintenance-window-review skill, inside Docker. The harness
# does not build the router crate (or diesel), so this needs no full router build.
# It does NOT compile or test the decide_connector integration in crates/router/src/core/payments.rs.
#
# Usage:   scripts/test-maintenance-windows.sh [--clippy]
# Needs:   Docker. The first run downloads the Rust image and crates (network required);
#          later runs reuse the named cache volumes.
set -euo pipefail

cd "$(dirname "$0")/.."
# Docker Desktop on Windows (Git Bash) needs a C:/... path; `pwd -W` gives it. Elsewhere, pwd.
REPO="$(pwd -W 2>/dev/null || pwd)"
HARNESS="$REPO/.claude/skills/maintenance-window-review/harness"

CARGO_CMD='cargo test --locked -j 1'
if [ "${1:-}" = "--clippy" ]; then
  CARGO_CMD='rustup component add clippy && cargo clippy --locked -j 1 --all-targets -- -D warnings && cargo test --locked -j 1'
fi

MSYS_NO_PATHCONV=1 docker run --rm --memory 4g \
  -v "$REPO:/app:ro" \
  -v "$HARNESS:/harness" \
  -v hs-mw-cargo-registry:/usr/local/cargo/registry \
  -v hs-mw-cargo-git:/usr/local/cargo/git \
  -v hs-mw-target:/target \
  -e CARGO_TARGET_DIR=/target -e CARGO_BUILD_JOBS=1 \
  -w /harness rust:1.100.1 bash -c "$CARGO_CMD"
