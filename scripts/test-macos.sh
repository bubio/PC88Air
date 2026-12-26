#!/usr/bin/env bash
# Checks formatting, runs every test and lints the workspace on macOS.
#
#   scripts/test-macos.sh
#
# The first run builds SDL from source (debug profile), which takes a while.
set -euo pipefail
source "$(dirname "$0")/common-macos.sh"

cargo fmt --all --check
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
