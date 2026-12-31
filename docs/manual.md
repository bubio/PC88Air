# PC88Air Manual

English | [日本語](manual.ja.md)

PC88Air is an emulator of the PC-8801 series. It starts games from disk images in the D88 format. This manual covers installation, starting, the on-screen controls, saved settings, and control from other programs over MCP.

- [Installation](#installation)
- [Bundled games](#bundled-games)
- [What you need](#what-you-need)
- [Dropping D88 files](#dropping-d88-files)
- [Starting](#starting)
- [On-screen controls](#on-screen-controls)
- [Control panel](#control-panel)
- [Keyboard](#keyboard)
- [Game controllers](#game-controllers)
- [How disks are saved](#how-disks-are-saved)
- [Saved settings](#saved-settings)
- [Resume](#resume)
- [Several windows](#several-windows)
- [Control over MCP](#control-over-mcp)
- [Troubleshooting](#troubleshooting)
- [Not supported](#not-supported)
- [License](#license)

## Installation

Get the ZIP for your system and unzip it. PC88Air uses SDL3 for video, sound and input. SDL3 is built into the executable, so there is nothing else to install.

The first time, start the app and, in [ROM Setup](#rom-setup), either choose a ROM folder or start without a ROM. To start a game, drop a working copy of its D88 file onto the window. After that, starting the app alone resumes from where you quit.

### Windows (64-bit / 32-bit)

Get the `windows-x64` ZIP for 64-bit Windows, or the `windows-x86` ZIP for 32-bit Windows. Unzip it and double-click `pc88air.exe`.

### macOS (Apple silicon / Intel)

Requires macOS 12 or later.

1. Get the `macos-apple-silicon` ZIP for Apple silicon, or the `macos-intel` ZIP for an Intel Mac. Unzip it and drag `PC88Air.app` to Applications.
2. Double-click PC88Air in Finder. The first time, follow the screen to choose a ROM folder or to start without a ROM.

The app is ad-hoc signed and not notarized by Apple. If macOS blocks the first start, and only if you trust where you got the app, choose "Open Anyway" in Privacy & Security, as [Apple describes](https://support.apple.com/en-us/102445). You can also unblock it by running this in Terminal:

```sh
xattr -dr com.apple.quarantine /Applications/PC88Air.app
```

### Linux / Raspberry Pi OS

Unzip the file for your system and run `pc88air`.

| ZIP | System |
| --- | --- |
| `linux-x64` | 64-bit x64 PC. Ubuntu 22.04 or later |
| `linux-arm64` | 64-bit ARM. Ubuntu 22.04 or later, Raspberry Pi OS 64-bit (Bookworm or later) |
| `linux-armhf` | 32-bit ARM. Raspberry Pi OS 32-bit (Bookworm or later) |

It runs even on a Raspberry Pi Zero 2 W. It does not run on the original Raspberry Pi or Raspberry Pi Zero.

If you get a "permission denied" message, allow the file to run in its properties, or run `chmod +x pc88air`.

## Bundled games

The `games/` folder holds three original games. All of them run without a ROM, and also with ROMs from a real machine or compatible ROMs.

| Game | Genre | Disk image |
| --- | --- | --- |
| 88 WARS | Tower defense | `games/88wars/88wars.d88` |
| LUMINAS | Short RPG | `games/luminas/LUMINAS.d88` |
| FLAPPY 88 | One-screen action | `games/flappy88/flappy88.d88` |

Drop a disk image onto the window to start it. All three run with the default settings (N88 V2 mode, 4 MHz). While a game loads, the screen stays black for a few seconds without a ROM, or up to about 10 seconds with one. The controls are in the `README.txt` in each folder.

When you move `PC88Air.app` to Applications on macOS, put `games/` anywhere you like, such as your Documents folder. FLAPPY 88 saves its records in the disk image, so keep using your current `flappy88.d88` when you move to a new version of PC88Air.

You can also get the games on their own at [PC88 GAMES](https://pc88-games.bubio.workers.dev).

## What you need

### ROM

Put the ROM files dumped from a PC-8801 together in one folder (the "ROM folder" below). ROMs are not included in the distribution. The bundled games need no ROM (see [Built-in boot ROM](#built-in-boot-rom)).

| File | Required | Contents |
| --- | --- | --- |
| `N88.ROM` | Yes | N88-BASIC |
| `N80.ROM` | | N-BASIC, for the N-BASIC mode |
| `N88_0.ROM` to `N88_3.ROM` | With ROMs from a real machine | N88 extension ROMs (also looked for as `N88EXT0.ROM` to `N88EXT3.ROM`). Without them, an `N88.ROM` from a real machine stops at a black screen. PBIOS does not need them |
| `DISK.ROM` | | The disk subsystem. Without it, a built-in substitute reads the disks, and games that send their own loader to the subsystem do not start |
| `FONT.ROM` | | Character font. Without it, the bundled substitute glyphs are used |
| `KANJI1.ROM`, `KANJI2.ROM` | | Kanji ROMs, levels 1 and 2. Without them, the bundled substitute glyphs are used |
| Six files such as `2608_BD.WAV` | | YM2608 rhythm samples (`2608_BD`, `2608_SD`, `2608_TOP`, `2608_HH`, `2608_TOM`, `2608_RIM`) |

Files are looked for by the names above. On a case-sensitive macOS volume, spell the names exactly like this.

### ROM Setup

If you start PC88Air with a window and without a D88 file, and `N88.ROM` is not found, the ROM Setup screen opens. "Start without a ROM" starts with the [built-in boot ROM](#built-in-boot-rom). "Choose a ROM folder" lets you pick the folder that holds `N88.ROM`; PC88Air then starts, and looks in that folder first from the next time on. If you cancel the choice, you return to the ROM Setup screen. The screen is in Japanese when the system language is Japanese, and in English otherwise.

To choose a hidden folder such as `.local` in the folder dialog:

- Linux (GTK dialogs, as on Raspberry Pi OS): `Ctrl+H` shows hidden folders. `Ctrl+L` lets you type a path.
- macOS: `Command+Shift+.` shows hidden folders. `Command+Shift+G` lets you type a path.

You can also skip the dialog and give the folder at start, as in `pc88air -romdir ~/.local/share/roms`. If PC88Air starts successfully, it uses the same folder from then on.

The buttons for [PBIOS](http://retropc.net/cisc/m88/download.html) and [PC88Behavior](https://github.com/uraraworks/PC88Behavior) open the authors' pages in your default browser. Follow each page to get or build the ROM, then choose the folder you put it in. Some software does not run with compatible ROMs. PC88Air never downloads a ROM by itself.

Headless MCP does not show this screen. Give the ROM folder with `--rom-dir`.

### Built-in boot ROM

Without `N88.ROM`, you can start with a small boot ROM of PC88Air's own. All it can do is start the disk in drive 1. BASIC is not available, and software that uses the BIOS does not run. If the screen stays black, you need a ROM.

- While it is in use, the status bar shows `Built-in boot ROM`. Other ROM files, such as `DISK.ROM`, are not loaded.
- If you give a D88 file at start, PC88Air starts with this ROM without showing ROM Setup.
- Until you have a ROM, ROM Setup opens every time you start without a D88 file. "Start without a ROM" resumes from where you quit.
- If you put `N88.ROM` in [a place PC88Air looks in](#where-files-are-looked-for), such as the folder of the settings file, it is used from the next start or Cold Reset. Because the ROM is then different, you cannot resume what you were playing with the built-in boot ROM.
- Headless MCP does not use it.

### Disk images

PC88Air uses disk images in the D88 format (`.d88`), including D88 files that hold several images (disks).

### Dropping D88 files

**When you drop files onto a running window, PC88Air does one cold reset once every disk has been inserted.** The contents of RAM are lost. To change disks in the middle of a game, use `Insert / Replace` or `Select Image` in the control panel, which do not reset.

- **To start PC88Air on Windows**, drop one or two D88 files onto `pc88air.exe` in Explorer. This does the same as giving the files on the command line. If Boot Source is Auto, it starts from drive 1.
- **While running**, a D88 file with a single image goes into drive 1. To replace only drive 2, move the cursor to a drive 2 row in the control panel and then drop the file. This does a cold reset too.
- If you drop two different D88 files at once, the first image of each goes into drive 1 and drive 2, in the order the system hands them over. If the second fails while PC88Air is running, the first stays replaced.
- If you drop one D88 file with several images, the first goes into drive 1 and the second into drive 2, both at start and while running. Choose the third and later images with `Select Image` in the control panel.
- If inserting a disk fails, there is no reset. When `Retry` succeeds for all of them, PC88Air does the cold reset. Where it starts from follows Boot Source.

## Starting

You can also start PC88Air from the command line. It accepts some of the QUASI88 arguments.

```text
pc88air [options] [D88 [image number ...]] [D88 [image number ...]]
```

D88 files go into drive 1 and drive 2 in the order given.

```powershell
# Windows: give the ROM folder and start from the D88 in drive 1
.\pc88air.exe -romdir "$HOME\PC88\roms" "$HOME\PC88\disks\game.d88"
```

```sh
# macOS (opens a new window)
open -n /Applications/PC88Air.app --args -romdir "$HOME/PC88/roms" "$HOME/PC88/disks/game.d88"

# Linux
./pc88air -romdir "$HOME/PC88/roms" "$HOME/PC88/disks/game.d88"
```

With `open` on macOS, put the PC88Air arguments after `--args` and give files as absolute paths. To use relative paths or the exit code in Terminal, run `/Applications/PC88Air.app/Contents/MacOS/pc88air` directly.

The folder given with `-romdir` is remembered, so you can leave it out the next time.

```powershell
.\pc88air.exe "$HOME\PC88\disks\game.d88"
```

### Options

| Option | Meaning |
| --- | --- |
| `-n` | N-BASIC mode |
| `-v1s` | N88 V1S mode |
| `-v1h` | N88 V1H mode |
| `-v2` | N88 V2 mode (default) |
| `-4mhz` | 4 MHz CPU clock (default) |
| `-8mhz` | 8 MHz CPU clock |
| `-extram N` | Number of 128 KB extended RAM cards: `0` (none), `1` (128 KB, default) or `8` (1 MB) |
| `-romboot` | Start from the ROM (BASIC) |
| `-diskboot` | Start from the disk |
| `-romdir DIR` | ROM folder. Remembered after a successful start |
| `-diskdir DIR` | Folder to look in when a D88 is given by file name only |
| `--ym2203` | Use the YM2203 (OPN) sound chip. The default is the YM2608 (OPNA) |
| `--volume PERCENT` | Volume, 0 to 100. The default is 80. For this run only; not saved |
| `--mcp-listen` | Turn on local MCP (HTTP) |
| `--mcp-port PORT` | Port of local MCP (default 18801). Also turns on `--mcp-listen` |
| `--help` | Show the usage |

- If you do not say where to start from, PC88Air starts from the disk if there is one in drive 1, and from the ROM otherwise.
- If you give several options of the same kind, the last one counts.
- The BASIC mode, CPU clock and boot source given on the command line are for that run only and are not saved (see [Saved settings](#saved-settings)).

### Image numbers

For a D88 file with several images, write image numbers (starting at 1) after the file name to choose which ones to insert.

```powershell
# Put image 1 of game.d88 in drive 1 and image 2 in drive 2
.\pc88air.exe -8mhz game.d88 1 game.d88 2
```

Without a number, the first image of each D88 is used. If you give just one D88 with several images and no number, its second image goes into drive 2. If you give a number that does not exist, PC88Air shows the reason and exits.

### Where files are looked for

- D88: a file given with a path is opened as it is. If you give only a file name, PC88Air looks in the `-diskdir` folder and then the working folder.
- ROM: PC88Air looks in the working folder and then the `-romdir` folder. Without `-romdir`, it looks in the remembered folder and then the working folder. Either way, it looks last in the folder of the [settings file](#saved-settings).
- The six YM2608 rhythm sounds use PC88Air's own built-in samples. A `2608_*.WAV` in the ROM folder replaces the built-in sample of that sound.

If `N88.ROM` is not found, PC88Air with a window starts with the [built-in boot ROM](#built-in-boot-rom) if you gave a D88 file, and opens [ROM Setup](#rom-setup) if not. Headless, it shows the file name and folders it looked for and exits.

```text
PC88Air: missing required ROM N88.ROM in ["C:\\PC88", "C:\\PC88\\roms"]
```

## On-screen controls

| Key | Action |
| --- | --- |
| `Ctrl+F11` | Open or close the control panel |
| `Ctrl+P` | Pause or resume |
| `F12` | Save a screenshot as a PNG |
| `Ctrl+Shift+R` | Warm reset (the same as the reset button) |

`F12` saves only the emulated screen, as a 640×400 PNG, and shows a message in the status bar for two seconds. It also works while paused or with the control panel open. Screenshots go to `%USERPROFILE%\Pictures\PC88Air` on Windows and `$HOME/Pictures/PC88Air` on macOS and Linux. The file name is made from the name of the disk file in drive 1 (`PC88Air` if there is none) and the date and time, with a number added if the name is taken.

`F11` alone does not pause. `Ctrl+P` and `Ctrl+Shift+R` work while the control panel is closed.

The status bar at the bottom shows:

- Access lamps for drives 1 and 2, lit while a disk is being accessed.
- Icons for inserted disks and write protection.
- The CPU clock and BASIC mode, with a `*` if a setting will change at the next reset.
- Whether emulation is paused.
- `Built-in boot ROM`, while the [built-in boot ROM](#built-in-boot-rom) is used in place of `N88.ROM`.
- The `Ctrl+F11 Menu` button at the right end. Click it to open the control panel.

You can resize the window freely. The picture is enlarged by whole numbers (1×, 2×, …) and the rest is filled with black. With Scaling set to Fit in the control panel, the picture fills the window as far as its aspect ratio allows. Neither goes below 1×.

## Control panel

Open it with `Ctrl+F11` or the button at the right end of the status bar. While it is open, the game gets no key input.

| Item | Action |
| --- | --- |
| Drive 1: Insert / Replace | Insert or replace the disk in drive 1. Opens a file dialog |
| Drive 1: Select Image | Insert another image from the D88 in drive 1 |
| Drive 1: Eject | Eject the disk in drive 1 |
| Drive 2: … | The same for drive 2 |
| CPU Clock | Switch between 4 MHz and 8 MHz |
| BASIC Mode | Switch between N-BASIC, N88 V1S, N88 V1H and N88 V2 |
| Boot Source | Switch between Auto, ROM and Disk |
| Extended RAM | Switch between None, 128 KB and 1 MB |
| Volume | Change the volume in steps of 10%. Takes effect at once |
| Audio Buffer | Choose how much sound is queued before it plays: 40 ms (default), 100 ms, 150 ms or 200 ms. Takes effect at once, after a short gap in the sound. A larger value helps when the sound breaks up, but delays the sound by as much |
| CRT Filter | Turn the CRT look (gaps between scan lines, afterglow, darker corners) on or off. Takes effect at once. The default is Off. Does not apply to screenshots or the MCP screen |
| Scaling | Choose how the picture is enlarged. Takes effect at once. Integer (default) enlarges by whole numbers only. Fit fills the window, and smooths the edges of the dots when the scale is not a whole number. The CRT Filter may show uneven scan lines with Fit. The size of screenshots and the MCP screen does not change |
| Auto Resume | Turn saving at exit and resuming at the next start on or off. The default is On |
| Hot Reset | Warm reset (the same as `Ctrl+Shift+R`). Main RAM, VRAM and ADPCM RAM keep their contents |
| Cold Reset | Turn the power off and on. RAM returns to its power-on state, and the ROMs are read again |

| Key | Action |
| --- | --- |
| `↑`, `↓`, `Tab` | Choose an item. Hold to keep moving; past one end, it goes to the other |
| `Enter` | Carry out the chosen item |
| `←`, `→` | Switch the value of CPU Clock, BASIC Mode, Boot Source, Extended RAM, CRT Filter, Scaling or Auto Resume. For Volume and Audio Buffer, turn the value down or up |
| `Esc` | Close the panel |

You can also click an item. For Volume, `Enter` and a click raise it by 10%, and 100% goes back to 0%. Audio Buffer goes up in the same way, and 200 ms goes back to 40 ms.

- **Choosing an image**: when you open a D88 with several images from the control panel, a list of them appears. Choose with `↑`/`↓` (or `←`/`→`) and press `Enter`. `Esc` cancels.
- **Changing settings**: changes to CPU Clock, BASIC Mode, Boot Source and Extended RAM take effect at the next reset (Hot Reset or Cold Reset). Until then the item shows "current value -> new value (at Reset)". With Boot Source on Auto, every reset chooses again where to start from, depending on whether drive 1 has a disk. Values changed in the panel are remembered and used at the next start.
- **Changing disks**: to the game, the drive is empty for 0.5 seconds (of emulated time) before the new disk goes in. This is for games that detect a disk change. During that time the same drive accepts no other operation (`Drive 1 is busy.`).
- **Local MCP**: if you started with `--mcp-listen`, the panel shows the MCP address (URL) and Bearer token.

## Keyboard

The keys of your keyboard act as the PC-8801 keys in the same position or with the same name. The main special keys are:

| PC-8801 | Windows | Mac (JIS) | Mac (US) |
| --- | --- | --- | --- |
| GRPH | Alt | Option | Option |
| CTRL | Ctrl | control | control |
| BS | Backspace | delete | delete |
| DEL | Delete | fn+delete | fn+delete |
| INS | Insert | — | — |
| HOME CLR | Home | fn+← | fn+← |
| f･1 to f･10 | F1 to F10 | fn+F1 to F10 | fn+F1 to F10 |
| Numeric keypad | Numeric keypad | Numeric keypad | Numeric keypad |
| ¥ | ¥ | ¥ | `\` |
| _ | ろ | ろ | — |

- Keys that a PC keyboard does not have, such as KANA, STOP and COPY, cannot be typed.
- On macOS, combinations with Command are not sent to the game. Shortcuts that macOS itself uses, such as Mission Control and switching input sources, do not reach the game.
- When you open the control panel or the window loses focus, held keys count as released. A key still held when you return is ignored until you let go of it.

## Game controllers

The buttons of a game controller press the PC-8801 keys assigned to them. To the game, it looks the same as the keyboard. You can connect and disconnect controllers while PC88Air is running.

The first time PC88Air starts with a window, it creates `keyconfig.ini` in the folder of the settings file (see the table in [Saved settings](#saved-settings), with `keyconfig.ini` in place of `settings.ini`). Edit this file to change the assignments; there is no screen for it. Changes take effect at the next start.

```ini
up = kp8
down = kp2
left = kp4
right = kp6
a = space
b = esc
x = return
y = z
lb = x
rb = shift
lt =
start =
```

- The left side is the button: `up` `down` `left` `right` (D-pad), `a` `b` `x` `y` (the bottom, right, left and top buttons), `lb` `rb` (shoulder buttons), `lt` `rt` (triggers), `back` `start`, and `ls` `rs` (stick presses). Buttons go by position on PlayStation and Nintendo controllers too.
- The left stick works like the D-pad.
- The right side is the PC-8801 key. The names are those of the MCP `key` tool: `a` to `z`, `0` to `9`, `kp0` to `kp9`, `f1` to `f10`, `space`, `return`, `esc`, `shift`, `ctrl`, `grph`, `kana`, `stop` and so on. The full list is at the top of the file.
- Join keys with `+`, as in `shift+z`, to press them together. Leave the right side empty to assign nothing.
- STOP is not assigned by default, because pressing it by mistake stops a BASIC program.
- Lines that cannot be read are ignored with a warning. If you delete the file, the next start creates it again with the defaults.
- Only the first window, the one that saves settings, creates the file (see [Several windows](#several-windows)). If there is no file, later windows use the defaults without creating it.
- As with the keyboard, nothing is sent to the game while the control panel is open or the window is not focused.

## How disks are saved

What a game writes to a disk is saved in the original D88 file. Changes are written back about every two seconds while running, and also when you replace or eject the disk and when you quit normally. This happens even with resume turned off. Use a copy to keep the original unchanged.

- PC88Air does not write to a read-only D88 file, or to an image with the D88 write-protect flag set.
- If saving fails, or if the D88 file was changed outside PC88Air, a dialog appears. The changes are kept while you choose: `Retry` or `Cancel` when replacing or ejecting, and `Retry`, `Cancel Exit` or `Exit Without Saving` when quitting.
- Make a copy of any disk image that matters to you before using it.
- Do not open the same D88 file in another emulator at the same time.

## Saved settings

The CPU clock, BASIC mode, boot source, extended RAM, volume, Audio Buffer, CRT Filter, Scaling and Auto Resume set in the control panel, and the ROM folder given in ROM Setup or with `-romdir`, are saved in this file:

| OS | Location |
| --- | --- |
| Windows | `%APPDATA%\PC88Air\settings.ini` |
| macOS | `$HOME/Library/Application Support/PC88Air/settings.ini` |
| Linux | `$XDG_CONFIG_HOME/pc88air/settings.ini` (`$HOME/.config/pc88air/settings.ini` if not set) |

To use another place, set the environment variable `PC88AIR_SETTINGS` to the path of the file.

```ini
# PC88Air settings
rom_directory = C:\PC88\roms
volume = 80
audio_buffer = 40
resume = on
crt_filter = off
scaling = integer
cpu_clock = 8mhz
basic_mode = n88-v2
boot_source = auto
```

| Key | Value |
| --- | --- |
| `rom_directory` | Absolute path of the ROM folder |
| `volume` | Volume, `0` to `100` |
| `audio_buffer` | Sound queued before it plays, in milliseconds: `40` (default), `100`, `150` or `200` |
| `resume` | Saving at exit and resuming at start: `on` (default) or `off` |
| `crt_filter` | CRT look: `on` or `off` (default) |
| `scaling` | How the picture is enlarged: `integer` (default) or `fit` |
| `cpu_clock` | `4mhz`, `8mhz` |
| `ext_ram` | `none`, `128kb` (default), `1mb` |
| `basic_mode` | `n-basic`, `n88-v1s`, `n88-v1h`, `n88-v2` |
| `boot_source` | `auto`, `rom`, `disk` |

- At start, the saved settings override the defaults, and the command line overrides both.
- Values given with command line options (except `-romdir`) or with the MCP tools `reset` and `set_volume` are not saved.
- Lines that cannot be read are ignored with a warning.
- Headless PC88Air (`pc88air mcp`) does not read this file.

### Resume

When you quit normally with a window, PC88Air writes back the D88 files and then updates `resume.p88s` in the folder of the settings file. The next time you start without a D88 file, you continue from there. If you give a D88 file, BASIC mode, CPU clock, extended RAM, boot source or sound chip, PC88Air starts afresh and saves that state when you quit. Headless MCP does not use this file.

If you quit while paused, the next start shows that screen, still paused. Press `Ctrl+P` to continue. D88 files that were ejected and written back are not needed to resume.

If the state cannot be restored, for example because the ROM or a D88 file does not match, PC88Air moves the file to `resume.failed.p88s` in the same folder and starts normally. If that name is taken, it adds a number, as in `resume.failed.1.p88s`. Only if the file cannot be moved does PC88Air skip the automatic save for that run. To try the old state again, quit, move the current `resume.p88s` somewhere else, rename the moved file back to `resume.p88s`, and have the original ROM and D88 files ready.

To turn off both saving and resuming, set `Auto Resume` to `Off` in the control panel, or write `resume = off` in the settings file. A state already saved stays. If you set it back to `On`, saving starts again with the next normal exit. If the place to save to cannot be used, or the old file could not be moved, the panel shows `Unavailable`.

`resume.p88s` contains the contents of ROMs and disks. Keep it for your own use and do not share it.

### Several windows

When several windows use the same settings folder, only the first one saves settings and uses resume. Later ones read the saved settings, start afresh, and show `Auto Resume  Off (Multiple instances)` in the control panel. Changes to the ROM folder, volume or startup settings apply only to that window. Writing back to D88 files and screenshots work as usual.

Closing the first window does not pass its role to windows that are already open. The next window you start takes it over. `session.lock` in the settings folder stays after you quit. The lock itself is released when the process ends, so you do not need to delete the file. Headless MCP does not use this lock.

## Control over MCP

PC88Air works as an MCP (Model Context Protocol) server, so AI agents and other programs can control and observe it. There are two ways to use it.

| Kind | Start | Window | Time in the game |
| --- | --- | --- | --- |
| Headless (stdio) | `pc88air mcp …` | No | Advances only as far as `run_frames` and `step` take it |
| Local HTTP | `pc88air --mcp-listen …` | Yes | Runs in real time |

### Tools

| Tool | What it does |
| --- | --- |
| `status` | Machine settings, run state and drive state |
| `reset` | Reset (cold or warm, optionally with settings) |
| `pause`, `resume` | Pause and resume (local HTTP only) |
| `step` | Run a given number of instructions |
| `run_frames` | Run a given number of frames |
| `key` | Press, release or tap a key |
| `type_text` | Type a string |
| `screenshot` | Get the screen as a PNG |
| `read_text` | Read the characters on the text screen |
| `mount_disk`, `eject_disk` | Insert and eject a disk |
| `disk_images` | List the images in a D88 file |
| `set_write_protect` | Turn write protection on or off |
| `set_volume` | Set the volume, 0 to 100 (local HTTP only) |
| `measure_speed` | Run a given number of frames and measure the speed on this computer |

These match the Bubilator88 MCP tools for the same operations. `set_volume` and `measure_speed` are PC88Air's own. Give files as absolute paths.

### Headless (stdio)

In an MCP client on macOS, set `command` to `/Applications/PC88Air.app/Contents/MacOS/pc88air`. Do not use `open`, because the client connects directly to standard input and output. On Linux, give the absolute path of `pc88air`.

```text
pc88air mcp --rom-dir DIR [--mode MODE] [--clock 4mhz|8mhz] [--ext-ram none|128kb|1mb] [--disk PATH[:IMAGE]] [--disk2 PATH[:IMAGE]]
```

| Option | Meaning |
| --- | --- |
| `--rom-dir DIR` | ROM folder. No other place is looked in |
| `--mode MODE` | BASIC mode (`n-basic`, `n88-v1s`, `n88-v1h`, `n88-v2`) |
| `--clock` | CPU clock |
| `--ext-ram` | Extended RAM (`none`, `128kb`, `1mb`) |
| `--disk`, `--disk2` | D88 for drive 1 and drive 2. `:IMAGE` gives the image number, starting at 0 |

- Headless, the same ROMs, D88 files and input always give the same result. The clock (RTC) starts from a fixed time too.
- Headless, nothing is written back to D88 files.
- Only MCP responses go to standard output. Logs go to standard error.

Example of an MCP client configuration (Windows):

```json
{
  "mcpServers": {
    "pc88air": {
      "command": "C:\\PC88Air\\pc88air.exe",
      "args": ["mcp", "--rom-dir", "C:\\PC88\\roms"]
    }
  }
}
```

### Local HTTP

Started with a window and `--mcp-listen`, PC88Air listens at `http://127.0.0.1:18801/mcp`. Change the port with `--mcp-port`.

- Connecting requires a Bearer token, which is generated at every start. The control panel shows the address and token.
- Only connections from the same computer are accepted.
- If another app uses the default port 18801, choose another, as in `--mcp-port 18802`.

## Troubleshooting

### PC88Air does not start

| Message | What to do |
| --- | --- |
| `missing required ROM N88.ROM in …` | Give the folder that holds `N88.ROM` with `-romdir` (`--rom-dir` for headless MCP) |
| `image N exceeds the M available images` | Use an image number that the D88 file has |

`pc88air --sdl-smoke-test` tries to initialize SDL video and shows the version of the built-in SDL.

### A game does not start, or stops

- If the status bar shows `Built-in boot ROM`, you need a [ROM](#rom). Games that use the BIOS do not run with the built-in boot ROM.
- Try another BASIC mode. Some games made for V1 start only with `-v1s`.
- Try the other CPU clock (`-4mhz` / `-8mhz`).
- If your `N88.ROM` is from a real machine, add `N88_0.ROM` to `N88_3.ROM`. Without them the screen stays black.
- Put `DISK.ROM` in the ROM folder. Without it, games that send their own loader to the disk subsystem do not start.
- Some titles have not been tested.

### No sound

- If a `2608_*.WAV` of yours cannot be read, PC88Air shows a warning and uses the built-in sample for that sound.
- With `--ym2203`, the sounds that only the YM2608 has (rhythm, ADPCM and FM channels 4 to 6) are silent.
- Check that Volume in the control panel is not 0%.

### The sound breaks up

- Raise Audio Buffer in the control panel. This helps on slow computers such as the Raspberry Pi Zero 2.
- Turn CRT Filter off.

## Not supported

- Cassette tape, CD-ROM, expansion interfaces and the dictionary ROM (`JISYO.ROM`)
- Saving and loading states by hand in slots, and state files of other emulators (for automatic saving and resuming, see [Resume](#resume))
- Debugging features such as breakpoints and tracing

## License

These documents are in the unzipped folder.

| Item | License or document |
| --- | --- |
| PC88Air and its icon | MIT (`LICENSE`) |
| The 8×8 ANK font and six rhythm samples, originally made for Bubilator88 | MIT in PC88Air (`LICENSE`) |
| Kanji and 8×16 substitute glyphs from the Shinonome fonts | `licenses/Shinonome-LICENSE.txt` |
| SDL3 (statically linked into the executable) | `licenses/SDL3-LICENSE.txt` (version in `licenses/SDL3-version.txt`) |
| Rust crates | `THIRD-PARTY-LICENSES.txt` |
| Bundled games | The documents in each folder of `games/`. The disk images are not for commercial use. Pass the documents along when you redistribute them |

ROMs and rhythm samples from a real machine are not included.
