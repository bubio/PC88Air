#!/usr/bin/env bash
# Puts the folder from build-linux.sh and the bundled games into a ZIP and
# checks it.
#
#   scripts/build-linux.sh [armhf]
#   scripts/package-linux.sh [armhf]
#
# Writes dist/pc88air-<version>-linux-<arch>.zip. Nothing is rebuilt: the ZIP
# holds the files that build-linux.sh made and checked, and the games in
# scripts/games.txt.
set -euo pipefail
source "$(dirname "$0")/common-linux.sh" "$@"

command -v zip >/dev/null || fail 'zip is required'
command -v zipinfo >/dev/null || fail 'zipinfo is required'
[ -x "$folder/pc88air" ] || fail "$folder was not found. Run scripts/build-linux.sh first"

rm -f "dist/$name.zip"
stage="$(mktemp -d "$root/dist/.stage.XXXXXX")"
trap 'rm -rf "$stage"' EXIT

# Info-ZIP keeps the Unix mode, so pc88air stays executable when unzip
# extracts it. -X leaves out uid/gid and other extra fields.
(cd dist && zip -qrX "$stage/$name.zip" "$name")
# The games go only into the ZIP; the folder from build-linux.sh stays as built.
[ ! -e "dist/$name/games" ] || fail "dist/$name has a games folder; run scripts/build-linux.sh again"
scripts/fetch-games.sh "$stage/add/$name/games"
(cd "$stage/add" && zip -qrX "$stage/$name.zip" "$name/games")
archive="$stage/$name.zip"
contents="$(zipinfo -1 "$archive")"
for entry in pc88air MANUAL.md MANUAL.ja.md LICENSE THIRD-PARTY-LICENSES.txt \
    licenses/SDL3-LICENSE.txt licenses/SDL3-version.txt licenses/Shinonome-LICENSE.txt; do
    grep -Fxq "$name/$entry" <<<"$contents" || fail "the archive lacks $entry"
done
# The games are pinned by their SHA-256; nothing else may hold a disk image.
if grep -v "^$name/games/" <<<"$contents" | grep -Ei '\.(so[.0-9]*|rom|d88|wav|p88s)$|(^|/)(\._|__MACOSX/)'; then
    fail 'the archive contains shared libraries, ROM, D88, rhythm or AppleDouble files'
fi
[[ "$(zipinfo -l "$archive" "$name/pc88air")" == *-rwx* ]] ||
    fail 'pc88air is not executable in the archive'

# The extracted copy must start.
unzip -q "$archive" -d "$stage/extracted"
extracted="$stage/extracted/$name"
smoke="$(SDL_VIDEO_DRIVER=dummy SDL_AUDIO_DRIVER=dummy \
    "${runner[@]}" "$extracted/pc88air" --sdl-smoke-test 2>&1)" ||
    fail "the extracted distribution failed the smoke test: $smoke"

mv "$archive" dist/
echo "dist/$name.zip"
