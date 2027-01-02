#!/usr/bin/env bash
# Breaks the changed lines one at a time and reports what no test notices.
#
#   scripts/test-mutants.sh [base] [cargo-mutants arguments]
#
# Takes the Rust lines changed since the merge base with `base` (default: dev),
# including uncommitted changes but not untracked files. Settings are in
# .cargo/mutants.toml, results in target/mutants.out. Exits with cargo-mutants'
# status: 2 when mutants were missed, 3 when some timed out.
set -euo pipefail
cd "$(dirname "$0")/.."

fail() {
    echo "test-mutants: $*" >&2
    exit 1
}

base="${1:-dev}"
[ $# -eq 0 ] || shift
cargo mutants --version >/dev/null 2>&1 ||
    fail 'cargo-mutants is required: cargo install cargo-mutants --version 27.1.0 --locked'
merge_base="$(git merge-base "$base" HEAD)" || fail "no common commit with $base"

mkdir -p target
diff=target/mutants.diff
# Fixed prefixes: cargo-mutants does not read the user's diff settings.
# The crates were in crates/ and apps/ up to 1.1.0. Without the old paths and
# -M, every line of a moved file would count as changed.
git diff --no-ext-diff --no-color --src-prefix=a/ --dst-prefix=b/ -M \
    "$merge_base" -- 'core/*.rs' 'app/*.rs' 'crates/*.rs' 'apps/*.rs' >"$diff"
if [ ! -s "$diff" ]; then
    echo "test-mutants: no Rust changes since $base"
    exit 0
fi

# The integration tests of these packages exercise every device crate. The
# changed packages add their own tests, except pc88-sdl: mutants.toml excludes
# it, and its tests would build SDL in the scratch copy.
packages="$({
    printf '%s\n' pc88-machine pc88-app pc88-mcp
    sed -nE 's#^\+\+\+ b/(core|app)/([^/]+)/.*#\2#p' "$diff" | sed '/^pc88-sdl$/d'
} | sort -u | paste -sd, -)"

exec cargo mutants --in-diff "$diff" --test-package "$packages" "$@"
