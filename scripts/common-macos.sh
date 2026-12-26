# Shared setup for build-macos.sh, test-macos.sh and package-macos.sh.
# Source it; it is not run on its own.
#
# Moves to the repository root and sets:
#   target   Rust target of this Mac (single architecture, no universal binary)
#   arch     architecture in the distribution name: apple-silicon or intel
#   version  pc88air's version
#   build_number  CFBundleVersion, from Cargo.toml
#   name     distribution name: pc88air-<version>-macos-<arch>
#   app      the built application: dist/<name>/PC88Air.app
#   min_macos  oldest supported macOS, from .cargo/config.toml
#
# SDL is built from source and linked statically by Cargo (see Cargo.toml),
# which needs CMake.

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

fail() {
    echo "$(basename "$0" .sh): $*" >&2
    exit 1
}

[ "$(uname -s)" = Darwin ] || fail 'run this on macOS'
case "$(uname -m)" in
    arm64) target=aarch64-apple-darwin arch=apple-silicon ;;
    x86_64) target=x86_64-apple-darwin arch=intel ;;
    *) fail "unsupported architecture: $(uname -m)" ;;
esac
command -v cmake >/dev/null || fail 'cmake is required to build SDL. Install it with: brew install cmake (or: sudo port install cmake)'

version="$(cargo pkgid -p pc88air)"
version="${version##*[#@]}"
build_number="$(sed -n 's/^build-number = \([1-9][0-9]*\)$/\1/p' Cargo.toml)"
[ -n "$build_number" ] || fail 'Cargo.toml has no build-number'
name="pc88air-${version}-macos-${arch}"
app="dist/$name/PC88Air.app"
min_macos="$(sed -n 's/^MACOSX_DEPLOYMENT_TARGET = "\(.*\)"$/\1/p' .cargo/config.toml)"
[ -n "$min_macos" ] || fail '.cargo/config.toml has no MACOSX_DEPLOYMENT_TARGET'
