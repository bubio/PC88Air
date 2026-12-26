#!/usr/bin/env bash
# Checks formatting, runs every test and lints the workspace on Linux.
#
#   scripts/test-linux.sh          for this machine (x64 or arm64)
#   scripts/test-linux.sh armhf    for 32-bit ARM, under QEMU
#
# The first run builds SDL from source (debug profile), which takes a while.
# Tests run with SDL's dummy drivers, which also works without a display.
set -euo pipefail
source "$(dirname "$0")/common-linux.sh" "$@"

cargo fmt --all --check
SDL_VIDEO_DRIVER=dummy SDL_AUDIO_DRIVER=dummy cargo test --locked --workspace "${cargo_target[@]}"
cargo clippy --locked --workspace --all-targets "${cargo_target[@]}" -- -D warnings
