#!/usr/bin/env bash
# Builds PC88Air.app for this Mac's architecture as it is distributed, and
# checks it.
#
#   scripts/build-macos.sh
#
# Writes dist/pc88air-<version>-macos-<arch>/: PC88Air.app, the manual and the
# licenses. This folder is what package-macos.sh puts in the ZIP. <arch> is
# apple-silicon or intel, after the Mac that builds it (no universal binary).
# SDL is linked statically, so the app holds a single executable and depends
# only on system frameworks. Requires CMake and cargo-about (see
# docs/building.md).
set -euo pipefail
source "$(dirname "$0")/common-macos.sh"

# Pinned with the SHA-256 of its release binary in .github/workflows/macos.yml.
cargo_about_version=0.9.3
about="$(cargo about --version 2>/dev/null || true)"
[ "$about" = "cargo-about $cargo_about_version" ] ||
    fail "cargo-about $cargo_about_version is required (found: ${about:-none}). Install it with: cargo install cargo-about --version $cargo_about_version --locked --features cli"
sdl_license="$(scripts/sdl-license.sh)"

cargo build --locked --release -p pc88air

mkdir -p dist
rm -rf "dist/$name" "dist/$name.zip"
stage="$(mktemp -d "$root/dist/.stage.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
package="$stage/$name"
staged="$package/PC88Air.app"
contents="$staged/Contents"
binary="$contents/MacOS/pc88air"
mkdir -p "$package/licenses" "$contents/MacOS" "$contents/Resources"
cp target/release/pc88air "$binary"
bundle_version="${version%%[-+]*}"
cat > "$contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key><string>io.github.bubio.PC88Air</string>
    <key>CFBundleName</key><string>PC88Air</string>
    <key>CFBundleDisplayName</key><string>PC88Air</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleExecutable</key><string>pc88air</string>
    <key>CFBundleIconFile</key><string>AppIcon.icns</string>
    <key>CFBundleShortVersionString</key><string>$bundle_version</string>
    <key>CFBundleVersion</key><string>$build_number</string>
    <key>CFBundleGetInfoString</key><string>PC88Air $version</string>
    <key>LSMinimumSystemVersion</key><string>$min_macos</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$contents/Info.plist" >/dev/null
icons="$stage/AppIcon.iconset"
mkdir "$icons"
for size in 16 32 128 256 512; do
    for scale in 1 2; do
        pixels=$((size * scale))
        suffix=""
        if [ "$scale" = 2 ]; then suffix="@2x"; fi
        sips -z "$pixels" "$pixels" assets/rounded.png \
            --out "$icons/icon_${size}x${size}$suffix.png" >/dev/null
    done
done
iconutil -c icns "$icons" -o "$contents/Resources/AppIcon.icns"
rm -rf "$icons"
test -s "$contents/Resources/AppIcon.icns" || fail 'missing app icon'
cp docs/manual.md "$package/MANUAL.md"
cp docs/manual.ja.md "$package/MANUAL.ja.md"
cp LICENSE "$package/LICENSE"
cp crates/pc88-machine/assets/Shinonome-LICENSE.txt "$package/licenses/"
# cargo-about lists the crates linked for this target and fails on a license
# that about.toml does not accept.
cargo about generate --locked --fail --manifest-path apps/pc88air/Cargo.toml \
    --target "$target" --output-file "$package/THIRD-PARTY-LICENSES.txt" about.hbs ||
    fail 'cargo-about could not list the third-party licenses; check about.toml'

cp "$sdl_license" "$package/licenses/SDL3-LICENSE.txt"

# SDL is linked statically: only system libraries and frameworks may remain.
while read -r dependency _; do
    case "$dependency" in
        /usr/lib/* | /System/*) ;;
        *) fail "pc88air depends on $dependency" ;;
    esac
done < <(otool -L "$binary" | tail -n +2)
case "$arch" in apple-silicon) machine=arm64 ;; intel) machine=x86_64 ;; esac
[ "$(lipo -archs "$binary")" = "$machine" ] || fail "pc88air is $(lipo -archs "$binary"), not $machine"
# Rust and SDL must both target the oldest supported macOS.
minos="$(otool -l "$binary" | awk '$1 == "minos" { print $2; exit }')"
[ "$minos" = "$min_macos" ] || fail "pc88air targets macOS $minos, not $min_macos; run: cargo clean -p sdl3-sys --release"
codesign --force -s - "$binary"
codesign -v "$binary"

output="$(SDL_VIDEO_DRIVER=dummy "$binary" --sdl-smoke-test 2>&1)" || fail "$output"
sed -n 's/^PC88Air: SDL \([0-9.]*\) (static)$/SDL \1/p' <<<"$output" > "$package/licenses/SDL3-version.txt"
test -s "$package/licenses/SDL3-version.txt" || fail "unexpected smoke test output: $output"

# Headless MCP must answer initialize.
roms="$stage/roms"
mkdir -p "$roms"
printf '\xf3\x76' >"$roms/N88.ROM"
initialize='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"build-macos","version":"0"}}}'
reply="$(printf '%s\n' "$initialize" | "$binary" mcp --rom-dir "$roms" 2>/dev/null)" ||
    fail 'headless MCP did not start'
grep -q '"serverInfo"' <<<"$reply" || fail "unexpected MCP initialize reply: $reply"
rm -rf "$roms"

# Seal the outer bundle only after the last resource has been written.
codesign --force -s - "$staged"
codesign --verify --deep --strict "$staged"

mv "$package" dist/
echo "$app"
