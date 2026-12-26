#!/usr/bin/env bash
# Prints the path of SDL's LICENSE.txt in the pinned sdl3-src crate, the SDL
# that Cargo builds and links statically. Used by build-macos.sh and
# build-linux.sh; build-windows.ps1 finds the same file itself.
set -euo pipefail
cd "$(dirname "$0")/.."

manifest="$(cargo metadata --locked --format-version 1 |
    grep -o '"manifest_path":"[^"]*sdl3-src-[^"]*Cargo.toml"' | head -1 |
    sed 's/^"manifest_path":"//; s/"$//')"
[ -n "$manifest" ] || {
    echo 'sdl-license: sdl3-src is not in the dependency graph' >&2
    exit 1
}
license="$(dirname "$manifest")/SDL/LICENSE.txt"
[ -s "$license" ] || {
    echo "sdl-license: $license was not found" >&2
    exit 1
}
echo "$license"
