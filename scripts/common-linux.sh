# Shared setup for build-linux.sh, test-linux.sh and package-linux.sh.
# Source it with the script's arguments; it is not run on its own.
#
#   (no argument)  build for this machine: x64 or arm64
#   armhf          cross-build for 32-bit ARM (ARMv7 with NEON: Raspberry Pi 2,
#                  Zero 2 and later). There are no 32-bit build machines, and
#                  most 64-bit ARM CPUs cannot run 32-bit code, so the checks
#                  run the result under QEMU.
#
# Moves to the repository root and sets:
#   arch          x64, arm64 or armhf
#   target        the Rust target triple
#   cargo_target  Cargo's --target option; empty for a native build
#   release       the folder of the release executable
#   runner        the command that runs an executable for the target
#   version       pc88air's version
#   name          distribution name: pc88air-<version>-linux-<arch>
#   folder        the built distribution: dist/<name>
#
# SDL is built from source and linked statically by Cargo (see Cargo.toml),
# which needs CMake and the development packages of the drivers it should
# support (see docs/building.md).

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

fail() {
    echo "$(basename "$0" .sh): $*" >&2
    exit 1
}

[ "$(uname -s)" = Linux ] || fail 'run this on Linux'
[ $# -eq 0 ] || [ "$*" = armhf ] || fail 'the only argument is armhf; without it, the build is for this machine'
cargo_target=()
runner=()
release=target/release
if [ "${1:-}" = armhf ]; then
    arch=armhf
    target=armv7-unknown-linux-gnueabihf
    cargo_target=(--target "$target")
    runner=(qemu-arm-static)
    export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_RUNNER=qemu-arm-static
    release="target/$target/release"
    command -v arm-linux-gnueabihf-g++ >/dev/null || fail 'the armhf cross compiler is required (g++-arm-linux-gnueabihf)'
    command -v qemu-arm-static >/dev/null || fail 'QEMU is required (qemu-user-static)'
    [ -e /proc/sys/fs/binfmt_misc/qemu-arm ] ||
        fail 'QEMU is not registered for 32-bit ARM executables: sudo scripts/register-qemu-arm.sh'
    [ -d "$(rustc --print target-libdir --target "$target")" ] ||
        fail "the Rust target is required: rustup target add $target"
    # SDL's CMake looks for the drivers' packages with pkg-config.
    export PKG_CONFIG_LIBDIR=/usr/lib/arm-linux-gnueabihf/pkgconfig:/usr/share/pkgconfig
else
    case "$(uname -m)" in
        x86_64) arch=x64 target=x86_64-unknown-linux-gnu ;;
        aarch64) arch=arm64 target=aarch64-unknown-linux-gnu ;;
        *) fail "$(uname -m) is not supported; run this on x86_64 or aarch64" ;;
    esac
fi
command -v cmake >/dev/null || fail 'cmake is required to build SDL (for example: sudo apt install cmake)'

version="$(cargo pkgid -p pc88air)"
version="${version##*[#@]}"
name="pc88air-${version}-linux-${arch}"
folder="dist/$name"
