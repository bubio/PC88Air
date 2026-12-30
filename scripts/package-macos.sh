#!/usr/bin/env bash
# Puts the folder from build-macos.sh and the bundled games into a ZIP and
# checks it.
#
#   scripts/build-macos.sh
#   scripts/package-macos.sh
#
# Writes dist/pc88air-<version>-macos-<arch>.zip. Nothing is rebuilt: the
# ZIP holds the files that build-macos.sh made and checked, and the games in
# scripts/games.txt.
set -euo pipefail
source "$(dirname "$0")/common-macos.sh"

[ -d "$app" ] || fail "$app was not found. Run scripts/build-macos.sh first"
codesign --verify --deep --strict "$app" || fail "$app is not intact; run scripts/build-macos.sh again"

rm -f "dist/$name.zip"
stage="$(mktemp -d "$root/dist/.stage.XXXXXX")"
trap 'rm -rf "$stage"' EXIT

# Info-ZIP keeps the Unix mode, so pc88air stays executable when Archive
# Utility or unzip extracts it. -X leaves out uid/gid and other extra fields.
# Finder leaves .DS_Store in a folder that was opened.
(cd dist && zip -qrX "$stage/$name.zip" "$name" -x '*/.DS_Store')
# The games go only into the ZIP; the folder from build-macos.sh stays as built.
[ ! -e "dist/$name/games" ] || fail "dist/$name has a games folder; run scripts/build-macos.sh again"
scripts/fetch-games.sh "$stage/add/$name/games"
(cd "$stage/add" && zip -qrX "$stage/$name.zip" "$name/games")
archive="$stage/$name.zip"
contents="$(zipinfo -1 "$archive")"
for entry in PC88Air.app/Contents/Resources/AppIcon.icns MANUAL.md MANUAL.ja.md LICENSE THIRD-PARTY-LICENSES.txt \
    licenses/SDL3-LICENSE.txt licenses/SDL3-version.txt licenses/Shinonome-LICENSE.txt; do
    grep -Fxq "$name/$entry" <<<"$contents" || fail "the archive lacks $entry"
done
# The games are pinned by their SHA-256; nothing else may hold a disk image.
if grep -v "^$name/games/" <<<"$contents" | grep -Ei '\.(dylib|rom|d88|wav|p88s)$|\.framework(/|$)|(^|/)(\._|__MACOSX/)'; then
    fail 'the archive contains unexpected libraries, ROM, D88, rhythm or AppleDouble files'
fi
[[ "$(zipinfo -l "$archive" "$name/PC88Air.app/Contents/MacOS/pc88air")" == *-rwx* ]] ||
    fail 'pc88air is not executable in the archive'

# Check the signed app after extraction and relocation, including a path with spaces.
verify="$stage/Install Test"
unzip -q "$archive" -d "$verify"
codesign --verify --deep --strict "$verify/$name/PC88Air.app"
installed="$verify/$name/PC88Air.app/Contents"
plutil -lint "$installed/Info.plist" >/dev/null
output="$(SDL_VIDEO_DRIVER=dummy "$installed/MacOS/pc88air" --sdl-smoke-test 2>&1)" ||
    fail "the extracted app failed the SDL smoke test: $output"
"$installed/MacOS/pc88air" --help >/dev/null

mv "$archive" dist/
echo "dist/$name.zip"
