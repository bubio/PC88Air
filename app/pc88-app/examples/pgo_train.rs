//! Training load for profile-guided optimization of release packages.
//!
//! `scripts/build-windows.ps1` and `scripts/build-linux.sh` build this with
//! `-Cprofile-generate`, run it and build `pc88air` with the merged profile.
//! The programs are small ROM-less loops, one that does the work of a game and
//! one that loads from a disk made here, so no real ROM or disk is needed. They run through `Session`, the path the
//! desktop and MCP take: `Machine<DiskMedia>` is instantiated in this crate,
//! so its profile applies to the shipped executable as well.

use std::num::NonZeroU32;

use pc88_app::{BootConfig, BootSource, CpuClock, Session, SessionMode};
use pc88_machine::{D88Container, DiskMedia, ImageRef, RomSet};

/// Frames per scene and clock, through each of the two frame paths.
const FRAMES: u32 = 30;

/// Frames per clock and disk ROM of the program that resembles a game.
const GAME_FRAMES: u32 = 200;

fn rom(code: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0; 32 * 1024];
    bytes[..code.len()].copy_from_slice(code);
    // RST 38h handler: RET.
    bytes[0x38] = 0xc9;
    bytes
}

fn programs() -> [&'static [u8]; 7] {
    [
        // DI; RST 38h; JR back.
        &[0xf3, 0xff, 0x18, 0xfd],
        // Scan a keyboard row until a key goes low, using IN E,(C).
        &[0x0e, 0x03, 0xed, 0x58, 0xcb, 0x53, 0x20, 0xfa, 0x76],
        // Poll PIO and CRTC status with prefixed bit tests and register ALU.
        &[
            0xf3, 0xdb, 0xfe, 0x47, 0xdb, 0x51, 0xcb, 0x60, 0xa0, 0x18, 0xf6,
        ],
        // DI; LD HL,8000h; LD DE,9000h; LD BC,1000h; LDIR; JR back.
        &[
            0xf3, 0x21, 0x00, 0x80, 0x11, 0x00, 0x90, 0x01, 0x00, 0x10, 0xed, 0xb0, 0x18, 0xf3,
        ],
        // DI; LD B,20h; loop: write register B with value B to OPNA ports A8h/A9h.
        &[
            0xf3, 0x06, 0x20, 0x78, 0xd3, 0xa8, 0x78, 0xd3, 0xa9, 0x04, 0x18, 0xf7,
        ],
        // DI; program OPN timer A for the shortest period and enable it; JR $.
        &[
            0xf3, 0x3e, 0x24, 0xd3, 0xa8, 0xaf, 0xd3, 0xa9, 0x3e, 0x25, 0xd3, 0xa8, 0xaf, 0xd3,
            0xa9, 0x3e, 0x27, 0xd3, 0xa8, 0x3e, 0x15, 0xd3, 0xa9, 0x18, 0xfe,
        ],
        // Analog mode, then rewrite palette 0 in a loop so scanlines differ.
        &[
            0x3e, 0x20, 0xd3, 0x32, 0x06, 0x00, 0x78, 0xe6, 0x3f, 0xd3, 0x54, 0x04, 0x18, 0xf8,
        ],
    ]
}

/// A program that resembles a game: it plays FM and SSG notes, waits for the
/// retrace, copies to graphics memory, updates objects and signals the disk CPU.
fn game() -> Vec<u8> {
    let mut ports: Vec<[u8; 2]> = vec![
        [0xff, 0x80], // PIO outputs
        [0x31, 0x08], // graphics on
        [0x64, 0x00],
        [0x64, 0xf0],
        [0x65, 0xff],
        [0x65, 0x87],
        [0x68, 0x04], // text DMA
        [0x51, 0x20], // display on
        [0xe6, 0x02],
        [0xe4, 0x07], // retrace interrupt
    ];
    let mut opn = |register: u8, value: u8| ports.extend([[0x44, register], [0x45, value]]);
    for channel in 0..3 {
        for slot in 0..4 {
            let at = channel + 4 * slot;
            opn(0x30 + at, 1 + slot); // multiple
            opn(0x40 + at, if slot == 3 { 8 } else { 32 }); // level
            opn(0x50 + at, 0x1f); // attack
            opn(0x60 + at, 0x08); // decay
            opn(0x70 + at, 0x02); // sustain rate
            opn(0x80 + at, 0x27); // sustain level, release
        }
        opn(0xa4 + channel, 0x22);
        opn(0xa0 + channel, 0x69 + 16 * channel);
        opn(0xb0 + channel, 0x28 + channel); // feedback, algorithm
        opn(0x28, 0xf0 + channel); // key on
        opn(2 * channel, 0xc0 + channel);
        opn(2 * channel + 1, 1);
        opn(8 + channel, 0x0c);
    }
    opn(7, 0x38); // SSG tones
    let mut bytes = vec![0; 32 * 1024];
    let mut put = |at: usize, code: &[u8]| bytes[at..at + code.len()].copy_from_slice(code);
    put(0x00, &[0x18, 0x5e]); // JR 0060h
    // INC (90F0h), set the interrupt level again, EI, RET.
    put(
        0x38,
        &[
            0xf5, 0xe5, 0x21, 0xf0, 0x90, 0x34, 0x3e, 0x07, 0xd3, 0xe4, 0xe1, 0xf1, 0xfb, 0xc9,
        ],
    );
    // Write the port table, then IM 1 and EI.
    put(
        0x60,
        &[0x31, 0xe0, 0x90, 0x21, 0x00, 0x01, 0x06, ports.len() as u8],
    );
    put(
        0x68,
        &[
            0x4e, 0x23, 0x7e, 0x23, 0xed, 0x79, 0x10, 0xf8, 0xed, 0x56, 0xfb, 0x18, 0x0b,
        ],
    );
    // Wait, then LDIR 512 bytes to graphics memory.
    put(
        0x80,
        &[
            0xcd, 0xc0, 0x00, 0xd3, 0x5c, 0x21, 0x00, 0x03, 0x11, 0x00, 0xc0,
        ],
    );
    put(0x8b, &[0x01, 0x00, 0x02, 0xed, 0xb0, 0xd3, 0x5f]);
    // Update 32 objects through IX.
    put(0x92, &[0xdd, 0x21, 0x00, 0x91, 0x06, 0x20]);
    put(
        0x98,
        &[
            0xdd, 0x34, 0x00, 0xdd, 0x7e, 0x01, 0xdd, 0x86, 0x00, 0xdd, 0x77, 0x01,
        ],
    );
    put(0xa4, &[0x11, 0x08, 0x00, 0xdd, 0x19, 0x10, 0xed]);
    // Key a channel on or off from the counter, and pass it to the disk CPU.
    put(
        0xab,
        &[
            0x3e, 0x28, 0xd3, 0x44, 0x3a, 0xf0, 0x90, 0xe6, 0xf2, 0xd3, 0x45, 0xd3, 0xfe,
        ],
    );
    put(0xb8, &[0x18, 0xc6]);
    // Poll the sound chip and the retrace until it begins, then until it ends.
    put(
        0xc0,
        &[0xdb, 0x44, 0x47, 0xdb, 0x40, 0xe6, 0x20, 0x28, 0xf7],
    );
    put(0xc9, &[0xdb, 0x40, 0xe6, 0x20, 0x20, 0xfa, 0xc9]);
    put(0x100, ports.as_flattened());
    for (i, byte) in bytes[0x300..0x500].iter_mut().enumerate() {
        *byte = (i * 37) as u8;
    }
    bytes
}

/// Disk CPU programs that wait for the main CPU while counting down a timeout.
/// The second one also moves a drive's head on each change.
fn disk_waits() -> [Vec<u8>; 2] {
    let wait = [
        0x3e, 0x9b, 0xd3, 0xff, // PIO inputs
        0x06, 0x00, 0xdb, 0xfe, 0xba, 0x20, 0x06, // until port C changes
        0x05, 0x20, 0xf8, 0x2c, 0x18, 0xf3, // DEC B / JR NZ / INC L / JR
        0x57, 0x34, // LD D,A / INC (HL)
    ];
    let seek = [
        0x3e, 0x07, 0xd3, 0xfb, 0xaf, 0xd3, 0xfb, 0xfb, 0x76, // recalibrate, EI, HALT
        0x3e, 0x08, 0xd3, 0xfb, 0xdb, 0xfb, 0xdb, 0xfb, 0xf3, // sense interrupt
    ];
    [
        [&wait[..], &[0x18, 0xef]].concat(),
        [&wait[..], &seek, &[0x18, 0xdd]].concat(),
    ]
}

/// A disk whose tracks have 16 sectors of 256 bytes.
fn disk() -> DiskMedia {
    const HEADER: usize = 0x2b0;
    const SECTOR: usize = 16 + 256;
    let mut track = Vec::new();
    for record in 1..=16 {
        track.extend([0, 0, record, 1, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        track.extend((0..=255_u8).map(|i| i.wrapping_mul(37) ^ record));
    }
    let size = HEADER + 16 * SECTOR;
    let mut bytes = vec![0; HEADER];
    bytes[0x1c..0x20].copy_from_slice(&(size as u32).to_le_bytes());
    bytes[0x20..0x24].copy_from_slice(&(HEADER as u32).to_le_bytes());
    bytes.extend(track);
    let mut media = DiskMedia::default();
    let container = media.add(D88Container::parse(bytes).expect("a disk image"));
    let image = ImageRef {
        container,
        image_index: 0,
    };
    assert!(media.set_mount(1, Some(image)));
    media
}

/// Asks the disk CPU for bytes by toggling bit 5 of port C, and stores them
/// below 9100h, whose byte counts the 256-byte blocks.
fn receiver() -> Vec<u8> {
    rom(&[
        0xf3, 0x3e, 0x91, 0xd3, 0xff, 0x16, 0x00, 0x21, 0x00, 0x90, // LD D,0 / LD HL,9000h
        0x7a, 0xee, 0x20, 0x57, 0xd3, 0xfe, // ask
        0xdb, 0xfe, 0x0f, 0x30, 0xfb, // until bit 0 is set
        0xdb, 0xfc, 0x77, 0x2c, // IN A,(FCh) / LD (HL),A / INC L
        0x7a, 0xee, 0x20, 0x57, 0xd3, 0xfe, // ask
        0xdb, 0xfe, 0xe6, 0x01, 0x20, 0xfa, // until bit 0 is clear
        0xdb, 0xfc, 0x77, 0x2c, 0x20, 0xdf, // the next two bytes
        0x24, 0x34, 0x25, 0x18, 0xda, // INC H / INC (HL) / DEC H
    ])
}

/// Reads a track over and over, one interrupt a byte, and hands on each byte
/// when the main CPU asks for it.
fn sender() -> Vec<u8> {
    let mut code = vec![
        0x3e, 0x91, 0xd3, 0xff, 0x11, 0x02, 0x00, // LD DE,0002h
        0x21, 0x40, 0x00, 0x01, 0xfb, 0x09, // LD HL,command / LD BC,09FBh
        0xdb, 0xfa, 0x07, 0x30, 0xfb, 0xed, 0xa3, 0x20, 0xf7, // send it
        0xfb, 0x76, 0xdb, 0xfa, 0xe6, 0x20, 0x28, 0x17, // a byte, or the result
        0xdb, 0xfb, 0xd3, 0xfd, // IN A,(FBh) / OUT (FDh),A
        0xdb, 0xfe, 0xab, 0xe6, 0x02, 0x20, 0xf9, // until bit 1 is as in E
        0x7b, 0xee, 0x02, 0x5f, 0x7a, 0xee, 0x10, 0x57, 0xd3, 0xfe, // answer
        0x18, 0xe1, //
        0xdb, 0xfa, 0xe6, 0x10, 0x28, 0xcc, 0xdb, 0xfb, 0x18, 0xf6, // result
    ];
    code.resize(0x40, 0);
    // READ DATA from sector 1 to the end of the track.
    code.extend([0x46, 0, 0, 0, 1, 1, 16, 0x0e, 0xff]);
    code
}

fn train_loading() {
    for cpu_clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let roms = RomSet {
            n88: receiver(),
            disk_rom: sender(),
            ..RomSet::default()
        };
        let config = BootConfig {
            cpu_clock,
            boot_source: BootSource::Rom,
            ..BootConfig::default()
        };
        let mut session = Session::new(config, SessionMode::Headless, roms, disk());
        for _ in 0..GAME_FRAMES {
            session.explicit_frame().expect("a frame");
        }
        let blocks = session.machine().peek_main_memory(0x9100);
        assert!(blocks > 50, "{blocks} blocks loaded");
    }
}

fn train_game() {
    for cpu_clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for disk_rom in disk_waits().into_iter().chain([Vec::new()]) {
            let roms = RomSet {
                n88: game(),
                disk_rom,
                ..RomSet::default()
            };
            let config = BootConfig {
                cpu_clock,
                boot_source: BootSource::Rom,
                ..BootConfig::default()
            };
            let mut session =
                Session::new(config, SessionMode::Headless, roms, DiskMedia::default());
            for _ in 0..GAME_FRAMES {
                session.explicit_frame().expect("a frame");
            }
            // A program that stopped early would train the wrong code.
            let machine = session.machine();
            assert!(machine.peek_main_memory(0x90f0) > 100, "retrace interrupts");
            assert!(machine.peek_main_memory(0x9100) > 100, "object updates");
        }
    }
}

fn main() {
    train_game();
    train_loading();
    let frames = NonZeroU32::new(FRAMES).expect("a positive frame count");
    for program in programs() {
        for cpu_clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
            // Exercise status polling, including a countdown between reads.
            let poll = vec![
                0xdb, 0xfa, 0xcb, 0x7f, 0xdb, 0xfe, 0x2b, 0x7c, 0xb5, 0x20, 0xf5, 0x18, 0xf3,
            ];
            for disk_rom in [poll, Vec::new()] {
                let roms = RomSet {
                    n88: rom(program),
                    disk_rom,
                    ..RomSet::default()
                };
                let config = BootConfig {
                    cpu_clock,
                    boot_source: BootSource::Rom,
                    ..BootConfig::default()
                };
                let mut session =
                    Session::new(config, SessionMode::Headless, roms, DiskMedia::default());
                for _ in 0..FRAMES {
                    session.explicit_frame().expect("a frame");
                }
                session.execute_frames(frames).expect("frames");
            }
        }
    }
}
