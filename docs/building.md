# Building PC88Air

English | [日本語](building.ja.md)

PC88Air is written in Rust. `rust-toolchain.toml` pins the toolchain to Rust 1.100.1; with rustup installed, the first `cargo` command installs it. `Cargo.lock` pins the dependencies, so build with `--locked`.

SDL3 (3.4.22) is built with CMake from the source in the `sdl3-src` crate, pinned in `Cargo.lock` (on the first build only), and linked statically into the executable. A distribution holds only the executable and documents; SDL3 need not be installed.

| OS | Target | Status |
| --- | --- | --- |
| Windows 64-bit (x64) | `x86_64-pc-windows-msvc` | Tier 1 |
| Windows 32-bit (x86) | `i686-pc-windows-msvc` | Supported |
| macOS Apple silicon | `aarch64-apple-darwin` | Supported (macOS 12 or later) |
| macOS Intel | `x86_64-apple-darwin` | Supported (macOS 12 or later) |
| Linux 64-bit (x64) | `x86_64-unknown-linux-gnu` | Supported (Ubuntu 22.04 or later) |
| Linux ARM 64-bit (arm64) | `aarch64-unknown-linux-gnu` | Supported (Ubuntu 22.04 or later, Raspberry Pi OS 64-bit Bookworm or later) |
| Linux ARM 32-bit (armhf) | `armv7-unknown-linux-gnueabihf` | Supported (Raspberry Pi OS 32-bit Bookworm or later; Raspberry Pi 2 / Zero 2 or later) |

## Getting the source

```sh
git clone https://github.com/bubio/PC88Air.git
cd PC88Air
```

The development documents (`docs/dev/`) are a private submodule. You do not need them to build.

## Overview

Every OS has the same three scripts in `scripts/`, run in order. Local builds and the CI use the same scripts.

| Step | Windows | macOS | Linux | What it does |
| --- | --- | --- | --- | --- |
| Test | `test-windows.ps1` | `test-macos.sh` | `test-linux.sh` | Checks the formatting and runs all tests and clippy |
| Build | `build-windows.ps1` | `build-macos.sh` | `build-linux.sh` | Makes and checks the contents of the distribution, without the games, in `dist/pc88air-<version>-<os>-<arch>/` |
| Package | `package-windows.ps1` | `package-macos.sh` | `package-linux.sh` | Adds the games to the build output, without rebuilding it, and makes and checks the ZIP |

The build output is as follows. You can run it as it is.

| OS | Output |
| --- | --- |
| Windows | `dist\pc88air-<version>-windows-<arch>\pc88air.exe` |
| macOS | `dist/pc88air-<version>-macos-<arch>/PC88Air.app` |
| Linux | `dist/pc88air-<version>-linux-<arch>/pc88air` |

`<arch>` is `x64` or `x86` on Windows, and `x64`, `arm64` or `armhf` on Linux. On macOS it is `apple-silicon` or `intel`: there is no universal binary, only a build for the architecture of the Mac that builds it.

The scripts take no arguments, with three exceptions: `-Offline` on Windows, to use only crates already fetched; `-Arch x86` on Windows, for the 32-bit version; and `armhf` on Linux, to cross-compile for 32-bit ARM. During development you can use Cargo directly on every OS, for example `cargo run`.

```sh
cargo run -p pc88air -- -romdir "$HOME/PC88/roms" "$HOME/PC88/disks/game.d88"
```

Building SDL takes a few minutes, once for each profile (debug and release). Cargo reuses it after that.

## Requirements on every OS

- [rustup](https://rustup.rs/)
- CMake (to build SDL)
- [cargo-about](https://github.com/EmbarkStudios/cargo-about) 0.9.3 (for the build step)

```sh
cargo install cargo-about --version 0.9.3 --locked --features cli
```

The build output includes the licenses of the Rust crates in `THIRD-PARTY-LICENSES.txt` and the license of SDL in `licenses/SDL3-LICENSE.txt`. cargo-about is configured by `about.toml` (the accepted licenses) and `about.hbs` (the output format). The build fails if a dependency has a license that is not on the list. To change the version of cargo-about, change it in the build scripts (`scripts/common-windows.ps1`, `scripts/build-macos.sh`, `scripts/build-linux.sh`), and the version and SHA-256 in the CI (`.github/workflows/windows.yml`, `macos.yml`, `linux.yml`), all together. The tests do not need cargo-about.

## Bundled games

`package-*` downloads the ZIPs of the games listed in `scripts/games.txt` from [PC88 GAMES](https://pc88-games.bubio.workers.dev) and puts them, with their documents, in `games/<name>/`. The ZIPs are checked against their SHA-256 and kept in `target/games`, so only the first run needs a network connection.

After updating a game on the site, change its SHA-256 in `scripts/games.txt`. If the name of a game or D88 file changes, also update `docs/manual.md`, `docs/manual.ja.md` and the list in `clean-distribution` in `.github/workflows/windows.yml`.

## Updating the icon

After replacing the original image, `assets/AppIcon.png` (1024×1024), run `./scripts/build-icons.ps1` in PowerShell 7 on Windows. It updates `assets/rounded.png` with rounded corners (for the macOS app and the README), `assets/window.png` (for the SDL window) and `assets/pc88air.ico` (for the Windows executable) together. The generated files are in the repository, so a normal build does not need this step.

## Windows (64-bit / 32-bit)

### Requirements

- Build Tools for Visual Studio 2022 or later ("Desktop development with C++", which includes MSVC and the Windows SDK)
- PowerShell 7 or later (`pwsh`)
- CMake (`winget install Kitware.CMake`; `cmake` must be on PATH)
- Git

### Test, build and package

```powershell
./scripts/test-windows.ps1
./scripts/build-windows.ps1
./scripts/package-windows.ps1
```

`build-windows.ps1` builds with profile-guided optimization (PGO) and links SDL and the C runtime statically. It builds a training workload that needs no ROM (`crates/pc88-app/examples/pgo_train.rs`) with instrumentation, runs it, and uses the resulting profile (`target\pgo\<target>\pc88air.profdata`) for the real build. `llvm-profdata`, which merges the profiles, is installed by rustup as the `llvm-tools` component in `rust-toolchain.toml`. PGO does not change the results of the emulation. The script then checks that the executable does not depend on DLLs (VCRUNTIME, SDL3), the embedded version information, and `--sdl-smoke-test`.

`package-windows.ps1` makes `dist\pc88air-<version>-windows-<arch>.zip`. As on Linux, the files in the ZIP are in a folder named `pc88air-<version>-windows-<arch>`. It fails if the output folder holds anything but the expected files.

PowerShell removes a bare `--`, so quote it as `'--'` when you pass arguments through `cargo run`.

### 32-bit version (x86)

It is cross-compiled on 64-bit Windows, which also runs the tests and the PGO training directly. The requirements are the same as for x64, plus the Rust target.

```powershell
rustup target add i686-pc-windows-msvc
./scripts/test-windows.ps1 -Arch x86
./scripts/build-windows.ps1 -Arch x86
./scripts/package-windows.ps1 -Arch x86
```

## macOS (Apple silicon / Intel)

### Requirements

- Xcode Command Line Tools (`xcode-select --install`)
- CMake (`brew install cmake` or `sudo port install cmake`)

### Test, build and package

```sh
scripts/test-macos.sh
scripts/build-macos.sh
scripts/package-macos.sh
open dist/pc88air-*-macos-*/PC88Air.app
```

`build-macos.sh` assembles `PC88Air.app` and, as on Windows and Linux, puts the manual and licenses next to it.

- `Contents/MacOS/pc88air` is the executable, which also serves as the CLI and MCP server. SDL is linked statically, so it depends only on system libraries and frameworks.
- `Contents/Resources` holds `AppIcon.icns`, made from `assets/rounded.png`.

The script checks the linked libraries, `--sdl-smoke-test` and the start of headless MCP, then signs the app ad hoc and verifies the signature. There is no Developer ID signature or notarization. It uses `sips`, `iconutil`, `plutil` and `codesign` from macOS.

The oldest supported macOS is set by `MACOSX_DEPLOYMENT_TARGET` (12.0) in `.cargo/config.toml`, for both Rust and SDL. `build-macos.sh` writes it to `LSMinimumSystemVersion` in `Info.plist` and checks that it matches the minimum version of the executable. After changing it, run `cargo clean -p sdl3-sys` to rebuild SDL, because `sdl3-sys` does not notice the change.

`package-macos.sh` makes `dist/pc88air-<version>-macos-<arch>.zip`. As on the other systems, the files in the ZIP are in a folder named `pc88air-<version>-macos-<arch>`. It checks the signature and the start of an extracted copy, in a path with a space.

## Linux (x64 / arm64 / armhf)

### Requirements

- A C compiler, linker and binutils (for example `build-essential`)
- CMake, `pkg-config`, `zip`, `unzip` and `curl`
- Development packages for the SDL drivers

```sh
sudo apt install build-essential cmake pkg-config zip unzip curl \
    libasound2-dev libpulse-dev libpipewire-0.3-dev \
    libx11-dev libxext-dev libxrandr-dev libxcursor-dev libxfixes-dev libxi-dev \
    libxss-dev libxtst-dev libxkbcommon-dev \
    libwayland-dev wayland-protocols libdecor-0-dev \
    libdrm-dev libgbm-dev libegl1-mesa-dev libgl1-mesa-dev libgles2-mesa-dev \
    libdbus-1-dev libibus-1.0-dev libudev-dev
```

SDL includes the X11, Wayland, ALSA, PulseAudio and PipeWire drivers whose development packages are installed. It loads those libraries at run time, so PC88Air starts even where some are missing. After adding packages, rebuild SDL with `cargo clean -p sdl3-sys`.

### Test, build and package

```sh
scripts/test-linux.sh
scripts/build-linux.sh
scripts/package-linux.sh
./dist/pc88air-*-linux-x64/pc88air -romdir "$HOME/PC88/roms" "$HOME/PC88/disks/game.d88"
```

`test-linux.sh` uses SDL's dummy drivers, so it also runs without a display.

`build-linux.sh` builds with PGO, using the same training workload as Windows (the profile is `target/pgo/<target>/pc88air.profdata`). It checks that the executable does not need SDL as a shared library, `--sdl-smoke-test`, and the start of headless MCP. If something is wrong, it fails and leaves no output.

So that the executable runs on Ubuntu 22.04 and later, the script also checks that it requires glibc 2.35 (Ubuntu 22.04) or older. A build on a newer distribution can fail because it requires a newer glibc. Build distributions on Ubuntu 22.04, or on a system with an older glibc. For a local build meant only for newer systems, `PC88AIR_ALLOW_NEWER_GLIBC=1` turns this into a warning.

`package-linux.sh` makes `dist/pc88air-<version>-linux-<arch>.zip` and checks that an extracted copy starts.

### 32-bit ARM (armhf)

It is cross-compiled on 64-bit Linux, and QEMU runs the tests and the PGO training. On arm64 Ubuntu, install the development packages above with `:armhf` added to their names. On x64 Ubuntu, you must first add `ports.ubuntu.com`, which has the armhf packages, to apt.

```sh
sudo dpkg --add-architecture armhf
sudo apt update
sudo apt install g++-arm-linux-gnueabihf libc6-dev:armhf libstdc++6:armhf qemu-user-static
rustup target add armv7-unknown-linux-gnueabihf
sudo scripts/register-qemu-arm.sh   # lasts until a restart
scripts/test-linux.sh armhf
scripts/build-linux.sh armhf
scripts/package-linux.sh armhf
```

It uses ARMv7 and NEON, so it does not run on the original Raspberry Pi and Raspberry Pi Zero, which are ARMv6.

## Mutation testing

[cargo-mutants](https://mutants.rs/) breaks the code in one place at a time and sees whether a test fails. If none does, that behavior may not be tested. This is an aid for local use and is not part of `test-*` or the CI.

```sh
cargo install cargo-mutants --version 27.1.0 --locked
scripts/test-mutants.sh          # lines changed since dev, including uncommitted ones
scripts/test-mutants.sh main     # lines changed since main
scripts/test-mutants.sh dev -j3  # arguments after the first go to cargo-mutants
```

It runs the tests of the changed crates and of `pc88-machine`, `pc88-app` and `pc88-mcp`. The results are in `target/mutants.out/`, with the missed mutants in `missed.txt`. Exit code 2 means some mutants were missed, and 3 means some timed out. Some missed mutants do not change the behavior at all, so check them one by one.

Broken code can keep allocating memory, so a test process that exceeds 1 GB is stopped and counted as a caught mutant (on Linux, 4 GB of address space). This does not cover other processes that a test starts, which only the tests of `apps/pc88air` do.

The settings are in `.cargo/mutants.toml`. To check a whole crate, run cargo-mutants directly, as in `cargo mutants -p pc88-irq --test-package pc88-irq,pc88-machine`. If the diff includes `apps/pc88air`, SDL is rebuilt in a temporary folder for each parallel job (`-j`), which takes a few minutes more.

## CI

GitHub Actions runs the same scripts as a local build. Every job tests, builds and packages, in that order, and keeps the ZIP as an artifact.

- `.github/workflows/windows.yml`: makes the Windows x64 and x86 versions separately, both built and tested on an x64 runner. For manual runs and releases, it also extracts the ZIP on a fresh runner and checks headless MCP and starting and quitting with a window.
- `.github/workflows/macos.yml`: makes the macOS Apple silicon and Intel versions separately, each built and tested natively, on `macos-26` and `macos-26-intel` runners. The Apple silicon version runs only for pushes to `main`, pull requests to `main`, releases and manual runs; other pushes, such as to `dev`, run only the Intel version. The two are independent jobs, so if one fails or is cancelled, the distribution of the other is still attached to the release.
- `.github/workflows/linux.yml`: makes the Linux x64, arm64 and armhf versions separately (on Ubuntu 22.04). The armhf version is cross-compiled on an arm64 runner and tested with QEMU.

Every job uses [Swatinem/rust-cache](https://github.com/Swatinem/rust-cache) to keep the crates and built dependencies, including the SDL built by `sdl3-sys`, in the GitHub Actions cache. The cache key covers `Cargo.lock`, the toolchain and `.cargo/config.toml`, so changing the SDL version or the oldest supported macOS rebuilds them.

Pushes and pull requests run the CI only if they change files that affect the build. Changing only the documents in the distribution (`docs/manual.md`, `docs/manual.ja.md`, `LICENSE`) does not.

## Releasing

1. Raise `version` in `[workspace.package]` and `build-number` in `[workspace.metadata]` in `Cargo.toml`, then commit and push. `build-number` is the `CFBundleVersion` on macOS and the fourth number of the file version on Windows; it goes up by 1 with every release.
2. On GitHub, create and publish a release with the tag `v<version>` (for example `v1.0.0`).

When the release is published, the CI for Windows (x64 and x86), macOS (Apple silicon and Intel) and Linux (x64, arm64 and armhf) builds and checks each distribution, and `.github/workflows/publish-release-assets.yml` attaches them to the release. Windows is also checked in a clean environment (`clean-distribution`). If the tag does not match `version`, the CI fails without attaching anything.

## Test assets

ROMs and disk images of games are not in the repository. The automated tests use synthetic assets. The procedures and records of checks with real ROMs and D88 files are in the development documents (`docs/dev/`).
