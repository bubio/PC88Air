#!/usr/bin/env bash
# Builds PC88Air for Linux as it is distributed, and checks it.
#
#   scripts/build-linux.sh          for this machine (x64 or arm64)
#   scripts/build-linux.sh armhf    for 32-bit ARM, cross-compiled
#
# Writes dist/pc88air-<version>-linux-<arch>/: pc88air, the manual and the
# licenses. This folder is what package-linux.sh puts in the ZIP.
#
# The executable is optimized with a profile (PGO) from a ROM-less training
# load; armhf runs it under QEMU.
#
# SDL is linked statically. It loads X11, Wayland, ALSA, PulseAudio and
# PipeWire at run time, so the executable starts on systems without some of
# them, and builds in the drivers whose development packages are installed.
# Build on Ubuntu 22.04 (or an older glibc) so the result runs there: the
# executable is checked against glibc 2.35. PC88AIR_ALLOW_NEWER_GLIBC=1
# downgrades that check to a warning for local builds that only target newer
# distributions. Requires CMake and cargo-about (see docs/building.md).
set -euo pipefail
source "$(dirname "$0")/common-linux.sh" "$@"

# Pinned with the SHA-256 of its release binary in .github/workflows/linux.yml.
cargo_about_version=0.9.3
about="$(cargo about --version 2>/dev/null || true)"
[ "$about" = "cargo-about $cargo_about_version" ] ||
    fail "cargo-about $cargo_about_version is required (found: ${about:-none}). Install it with: cargo install cargo-about --version $cargo_about_version --locked --features cli"
command -v readelf >/dev/null || fail 'readelf is required (binutils)'

sdl_license="$(scripts/sdl-license.sh)"

# Profile-guided optimization: an instrumented build of the ROM-less training
# load (crates/pc88-app/examples/pgo_train.rs) records which branches the
# emulation takes, and the shipped build is optimized with that profile. Guest
# output is unchanged; only the machine code differs.
host="$(rustc -vV | sed -n 's/^host: //p')"
profdata="$(rustc --print sysroot)/lib/rustlib/$host/bin/llvm-profdata"
[ -x "$profdata" ] ||
    fail 'llvm-profdata was not found. Install it with: rustup component add llvm-tools'
pgo="$root/target/pgo/$target"
rm -rf "$pgo/raw"
# --target keeps the flags away from build scripts, also in a native build.
# Cargo adds these flags to those in .cargo/config.toml.
build() {
    cargo build --locked --release --target "$target" --config "target.$target.rustflags=['-C', '$1']" "${@:2}"
}
build "profile-generate=$pgo/raw" --target-dir "$pgo/build" -p pc88-app --example pgo_train
"${runner[@]}" "$pgo/build/$target/release/examples/pgo_train"
"$profdata" merge -o "$pgo/pc88air.profdata" "$pgo/raw"
build "profile-use=$pgo/pc88air.profdata" -p pc88air

mkdir -p dist
rm -rf "$folder" "dist/$name.zip"
stage="$(mktemp -d "$root/dist/.stage.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
package="$stage/$name"

mkdir -p "$package/licenses"
cp "target/$target/release/pc88air" "$package/"
# The manuals link to each other, and file names are case-sensitive here.
sed 's/(manual\.ja\.md)/(MANUAL.ja.md)/' docs/manual.md >"$package/MANUAL.md"
sed 's/(manual\.md)/(MANUAL.md)/' docs/manual.ja.md >"$package/MANUAL.ja.md"
cp LICENSE "$package/LICENSE"
cp crates/pc88-machine/assets/Shinonome-LICENSE.txt "$package/licenses/"
cp "$sdl_license" "$package/licenses/SDL3-LICENSE.txt"
# cargo-about lists the crates linked for this target and fails on a license
# that about.toml does not accept.
cargo about generate --locked --fail --manifest-path apps/pc88air/Cargo.toml \
    --target "$target" --output-file "$package/THIRD-PARTY-LICENSES.txt" about.hbs ||
    fail 'cargo-about could not list the third-party licenses; check about.toml'

binary="$package/pc88air"

# SDL is linked statically: no shared SDL may be needed at run time.
if readelf -d "$binary" | grep -q 'libSDL3'; then
    fail 'pc88air needs a shared SDL; it must be linked statically'
fi

# Ubuntu 22.04 ships glibc 2.35; the executable may not require a newer one.
check_glibc() {
    local file="$1" newest
    newest="$(readelf --version-info --wide "$file" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1)"
    [ -n "$newest" ] || return 0
    if [ "$(printf '%s\n%s\n' "$newest" 'GLIBC_2.35' | sort -V | tail -1)" != 'GLIBC_2.35' ]; then
        if [ -n "${PC88AIR_ALLOW_NEWER_GLIBC:-}" ]; then
            echo "build-linux: warning: $file requires $newest; it may not run on Ubuntu 22.04" >&2
        else
            fail "$file requires $newest, newer than Ubuntu 22.04's glibc 2.35. Build on Ubuntu 22.04, or set PC88AIR_ALLOW_NEWER_GLIBC=1 for a local build"
        fi
    fi
}
check_glibc "$binary"

# SDL must initialize video (the dummy driver works without a display).
smoke="$(SDL_VIDEO_DRIVER=dummy SDL_AUDIO_DRIVER=dummy "${runner[@]}" "$binary" --sdl-smoke-test 2>&1)" ||
    fail "the SDL smoke test failed: $smoke"
sdl_version="$(sed -n 's/^PC88Air: SDL \([0-9.]*\) (static)$/\1/p' <<<"$smoke")"
[ -n "$sdl_version" ] || fail "unexpected smoke test output: $smoke"
printf 'SDL %s\n' "$sdl_version" > "$package/licenses/SDL3-version.txt"

# Headless MCP must answer initialize.
alone="$stage/alone"
mkdir -p "$alone/roms"
cp "$binary" "$alone/"
printf '\xf3\x76' >"$alone/roms/N88.ROM"
initialize='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"build-linux","version":"0"}}}'
reply="$(printf '%s\n' "$initialize" | timeout 30 "${runner[@]}" "$alone/pc88air" mcp --rom-dir "$alone/roms" 2>/dev/null)" ||
    fail 'headless MCP did not start'
grep -q '"serverInfo"' <<<"$reply" || fail "unexpected MCP initialize reply: $reply"

mv "$package" dist/
echo "$folder/pc88air"
