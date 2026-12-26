//! Training load for profile-guided optimization of release packages.
//!
//! `scripts/build-windows.ps1` builds this with `-Cprofile-generate`, runs it
//! and builds `pc88air` with the merged profile. The programs are small
//! ROM-less loops, so no real ROM or disk is needed. They run through
//! `Session`, the path the desktop and MCP take: `Machine<DiskMedia>` is
//! instantiated in this crate, so its profile applies to the shipped
//! executable as well.

use std::num::NonZeroU32;

use pc88_app::{BootConfig, BootSource, CpuClock, Session, SessionMode};
use pc88_machine::{DiskMedia, RomSet};

/// Frames per scene and clock, through each of the two frame paths.
const FRAMES: u32 = 150;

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

fn main() {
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
