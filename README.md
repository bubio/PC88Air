# PC88Air

English | [日本語](README.ja.md)

<p align="center">
  <img src="assets/rounded.png" alt="PC88Air" width="128" height="128">
</p>

A small, light NEC PC-8801 series emulator, written in Rust. **Batteries included**: it comes with games.

<p align="center">
  <a href="https://github.com/bubio/PC88Air/releases/latest">
    <img src="https://img.shields.io/github/v/release/bubio/PC88Air" alt="Latest Release">
  </a>
  <a href="https://github.com/bubio/PC88Air/blob/main/LICENSE">
    <img src="https://img.shields.io/github/license/bubio/PC88Air" alt="License">
  </a>
  <a href="https://www.rust-lang.org/">
    <img src="https://img.shields.io/badge/Rust-1.100-orange?logo=rust" alt="Rust 1.100">
  </a>
  <a href="https://github.com/bubio/PC88Air/actions/workflows/windows.yml">
    <img src="https://github.com/bubio/PC88Air/actions/workflows/windows.yml/badge.svg" alt="Windows">
  </a>
  <a href="https://github.com/bubio/PC88Air/actions/workflows/macos.yml">
    <img src="https://github.com/bubio/PC88Air/actions/workflows/macos.yml/badge.svg" alt="macOS">
  </a>
  <a href="https://github.com/bubio/PC88Air/actions/workflows/linux.yml">
    <img src="https://github.com/bubio/PC88Air/actions/workflows/linux.yml/badge.svg" alt="Linux">
  </a>
  <a href="https://github.com/bubio/PC88Air/releases/latest">
    <img src="https://img.shields.io/github/downloads/bubio/PC88Air/total.svg" alt="Downloads">
  </a>
</p>

<p align="center">
  <img src="docs/screenshot.png" alt="FLAPPY 88 running in PC88Air" width="752">
</p>

## Batteries Included

Unzip it, drop a game onto the window, and play. The three bundled games need no BIOS ROM.

- **Three original PC-8801 games**, in the `games/` folder:
  - **88 WARS**: tower defense. Guard a computer shop against waves of rival machines
  - **LUMINAS**: a short RPG. Relight the lighthouse of a small island
  - **FLAPPY 88**: one-screen action. One key is all you need
- **Fonts**, kanji included
- **Rhythm samples** for the YM2608 sound chip
- **SDL3**, built into the executable. There is nothing else to install

### Other games need a BIOS

The one battery we can't include is the PC-8801 BIOS ROM. PC88Air has a small boot ROM of its own that starts the bundled games, but BASIC and most other software need the real thing. Get it in one of two ways:

- **Download a compatible ROM** from its author: [PBIOS](http://retropc.net/cisc/m88/download.html) or [PC88Behavior](https://github.com/uraraworks/PC88Behavior).
- **Use your own**, dumped from a PC-8801 you have.

## Why PC88Air

- **Written in Rust.** The CPUs, video, sound and disk drives are all Rust. SDL3 only connects them to your screen, speakers and keyboard.
- **Light on the CPU.** It runs even on a laptop from about 20 years ago (a 2007 MacBook Pro with a Core 2 Duo), and on a Raspberry Pi Zero 2 W.
- **Small footprint.** The download is under 5 MB, games included. The emulator is a single executable, and it runs in less than 50 MB of memory.

## Quick Start

1. Unzip the file for your system and start PC88Air.

   | System | File | Start |
   | --- | --- | --- |
   | Windows 64-bit | `pc88air-<version>-windows-x64.zip` | `pc88air.exe` |
   | Windows 32-bit | `pc88air-<version>-windows-x86.zip` | `pc88air.exe` |
   | macOS Apple silicon (macOS 12 or later) | `pc88air-<version>-macos-apple-silicon.zip` | `PC88Air.app` |
   | macOS Intel (macOS 12 or later) | `pc88air-<version>-macos-intel.zip` | `PC88Air.app` |
   | Linux 64-bit (Ubuntu 22.04 or later) | `pc88air-<version>-linux-x64.zip` | `./pc88air` |
   | Linux ARM 64-bit (Ubuntu 22.04 or later, Raspberry Pi OS 64-bit Bookworm or later) | `pc88air-<version>-linux-arm64.zip` | `./pc88air` |
   | Linux ARM 32-bit (Raspberry Pi OS 32-bit Bookworm or later) | `pc88air-<version>-linux-armhf.zip` | `./pc88air` |

   A Raspberry Pi Zero 2 W is enough.

2. If you have no BIOS ROM, choose "Start without a ROM". If you have one, choose "Choose a ROM folder" and the folder that holds `N88.ROM`. The same screen has buttons for the two download pages above.
3. Drop a game from `games/` onto the window, for example `games/flappy88/flappy88.d88`. The screen stays black for a few seconds while it loads.

The next time, just start PC88Air: it picks up where you left off. `Ctrl+F11` opens the menu for disks, CPU clock and BASIC mode.

- macOS may block the first start, because the app is not notarized by Apple. Allow it in System Settings > Privacy & Security, or move the app to Applications and run this in Terminal:

  ```sh
  xattr -dr com.apple.quarantine /Applications/PC88Air.app
  ```

- Games write to their D88 file as you play. Use a copy of any disk image you want to keep unchanged.
- You can also get the games on their own, for other emulators, at [PC88 GAMES](https://pc88-games.bubio.workers.dev).

## Documents

| Document | Contents |
| --- | --- |
| [Manual](docs/manual.md) | Setup, command line, keyboard, game controllers, settings, control over MCP, troubleshooting |
| [Building](docs/building.md) | Building from source, tests, making the distributions |

## License

PC88Air, its [icon](assets/AppIcon.png), its 8×8 ANK font and its [six rhythm samples](crates/pc88-storage/assets/rhythm) are released under the [MIT License](LICENSE).

The kanji and the 8×16 substitute glyphs come from the Shinonome fonts and are under the [Shinonome font license](crates/pc88-machine/assets/Shinonome-LICENSE.txt). The licenses of SDL3 and the Rust crates are in each distribution, in `licenses/` and `THIRD-PARTY-LICENSES.txt`.

The bundled games are free but have terms of their own: their disk images are not for commercial use, and the documents in each game's folder must stay with them.

---

The PC-8801 is a product of NEC Corporation. PC88Air is not affiliated with NEC.
