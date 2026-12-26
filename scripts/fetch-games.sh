#!/usr/bin/env bash
# Extracts the bundled games into a folder, each into a subfolder of its own.
#
#   scripts/fetch-games.sh <folder>
#
# The ZIPs in scripts/games.txt are downloaded once, kept in target/games and
# checked against their SHA-256. Used by package-macos.sh and package-linux.sh;
# package-windows.ps1 does the same itself.
set -euo pipefail

fail() {
    echo "fetch-games: $*" >&2
    exit 1
}

[ $# -eq 1 ] || fail 'usage: scripts/fetch-games.sh <folder>'
mkdir -p "$1"
folder="$(cd "$1" && pwd)"
cd "$(dirname "$0")/.."
command -v curl >/dev/null || fail 'curl is required'
if command -v sha256sum >/dev/null; then sha256=(sha256sum); else sha256=(shasum -a 256); fi

cache=target/games
mkdir -p "$cache"
while read -r game expected url; do
    case "$game" in '' | '#'*) continue ;; esac
    zip="$cache/$expected.zip"
    if [ ! -f "$zip" ]; then
        curl -fsSL --retry 3 -o "$zip.part" "$url" || fail "$url could not be downloaded"
        actual="$("${sha256[@]}" <"$zip.part")"
        [ "${actual%% *}" = "$expected" ] ||
            fail "$url has the SHA-256 ${actual%% *}, not the one in scripts/games.txt"
        mv "$zip.part" "$zip"
    fi
    unzip -q "$zip" -d "$folder/$game"
    ls "$folder/$game"/*.d88 >/dev/null 2>&1 || fail "$game has no D88"
done <scripts/games.txt
