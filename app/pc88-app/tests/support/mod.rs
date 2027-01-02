//! Synthetic ROM, D88 and fixed inputs shared by the headless replay tests.

use std::{env, fs, path::PathBuf, process, slice};

use pc88_app::{
    BootConfig, BootSource, Calendar, CpuClock, Drive, Frame, InitialDisk, Key, Launch,
    MountStatus, PcmBlock, Session, SessionMode, SessionSnapshot, open_session,
};
use pc88_machine::{ImageRef, Media, Track};
use pc88_storage::FsStorage;

const TRACK: Track = Track {
    unit: 0,
    cylinder: 0,
    head: 0,
};

pub struct Assets(PathBuf);

impl Assets {
    pub fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("pc88air-{name}-{}", process::id()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("N88.ROM"), guest_rom()).unwrap();
        let mut disk = vec![0; 0x2b0 + 16 + 256];
        let len = disk.len() as u32;
        disk[..6].copy_from_slice(b"REPLAY");
        disk[0x1c..0x20].copy_from_slice(&len.to_le_bytes());
        disk[0x20..0x24].copy_from_slice(&0x2b0u32.to_le_bytes());
        disk[0x2b0..0x2b6].copy_from_slice(&[0, 0, 1, 1, 1, 0]);
        disk[0x2be..0x2c0].copy_from_slice(&256u16.to_le_bytes());
        fs::write(dir.join("replay.d88"), disk).unwrap();
        Self(dir)
    }

    pub fn disk(&self) -> PathBuf {
        self.0.join("replay.d88")
    }

    pub fn open(&self, clock: CpuClock, second: u8) -> Session {
        let initial = InitialDisk {
            path: self.disk(),
            image_index: 0,
            write_protected: false,
        };
        open_session(
            &FsStorage,
            &FsStorage,
            Launch {
                rom_directories: slice::from_ref(&self.0),
                rhythm_directory: &self.0,
                config: BootConfig {
                    boot_source: BootSource::Rom,
                    cpu_clock: clock,
                    ..BootConfig::default()
                },
                mode: SessionMode::Headless,
                disks: [Some(initial.clone()), Some(initial)],
                calendar: Some(Calendar {
                    year: 24,
                    month: 2,
                    day: 28,
                    weekday: 3,
                    hour: 23,
                    minute: 59,
                    second,
                }),
            },
        )
        .unwrap()
        .session
    }
}

impl Drop for Assets {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_sector(rom: &mut Vec<u8>, marker: u8) {
    for (port, value) in [
        (0xff, 0x0f),
        (0xfd, 1),
        (0xff, 0x0e),
        (0xfd, 1),
        (0xfd, 0),
        (0xfd, 0),
        (0xfd, 1),
    ] {
        rom.extend([0x3e, value, 0xd3, port]);
    }
    rom.extend([0x06, 0, 0x3e, marker, 0xd3, 0xfd, 0x10, 0xfc]);
}

fn guest_rom() -> Vec<u8> {
    let mut rom = vec![0xf3];
    for (port, value) in [
        (0xff, 0x99),
        (0x5c, 0),
        // Read the time, then shift it out. Each command runs as STB falls.
        (0x10, 3),
        (0x40, 2),
        (0x40, 0),
        (0x10, 1),
        (0x40, 2),
        (0x40, 0),
    ] {
        rom.extend([0x3e, value, 0xd3, port]);
    }
    // Display the RTC seconds low bit in the blue plane.
    rom.extend([0xdb, 0x40, 0xe6, 0x10, 0x32, 0x00, 0xc0, 0xd3, 0x5f]);
    // Wait for A, start SSG tone A, and write the first marker.
    rom.extend([0xdb, 2, 0xe6, 2, 0x20, 0xfa]);
    for (register, value) in [(0, 0x80), (1, 0), (7, 0x3e), (8, 0x0f)] {
        rom.extend([0x3e, register, 0xd3, 0x44, 0x3e, value, 0xd3, 0x45]);
    }
    write_sector(&mut rom, 0x5a);
    // Wait for B and attempt a different write after protection is enabled.
    rom.extend([0xdb, 2, 0xe6, 4, 0x20, 0xfa]);
    write_sector(&mut rom, 0xa5);
    rom.push(0x76);
    rom
}

#[derive(Debug, Eq, PartialEq)]
pub struct Observation {
    pub state: SessionSnapshot,
    pub frame: Frame,
    pub pcm: PcmBlock,
    pub sector: Vec<u8>,
    pub medium_generation: u64,
}

pub fn observe(session: &mut Session) -> Observation {
    let pcm = session.explicit_frame().unwrap().value;
    let machine = session.machine();
    let media = machine.media();
    let mounted = media.mounted(1).unwrap();
    Observation {
        state: session.snapshot(),
        frame: machine.latest_frame().unwrap().clone(),
        pcm,
        sector: media.sector(TRACK, 0).unwrap().bytes.to_vec(),
        medium_generation: media
            .generation(ImageRef {
                container: mounted.container,
                image_index: mounted.image_index,
            })
            .unwrap(),
    }
}

fn input_at(session: &mut Session, boundary: &Observation, key: Key, pressed: bool) {
    session.set_guest_key(key, pressed).unwrap();
    assert_eq!(session.snapshot().guest_tick, boundary.state.guest_tick);
}

/// Presses A to write the first sector, optionally protects drive 2, then
/// presses B to attempt the second write; returns the three boundaries.
pub fn replay(assets: &Assets, clock: CpuClock, second: u8, protect: bool) -> Vec<Observation> {
    let mut session = assets.open(clock, second);
    assert!(session.automatic_frame().unwrap().is_none());
    let initial = observe(&mut session);
    let a = Key::new(2, 1).unwrap();
    input_at(&mut session, &initial, a, true);
    let written = observe(&mut session);
    if protect {
        let protection = session
            .set_write_protect(Drive::Two, true, &FsStorage, false)
            .unwrap();
        assert_eq!(protection.value, MountStatus::Committed);
    }
    input_at(&mut session, &written, a, false);
    input_at(&mut session, &written, Key::new(2, 2).unwrap(), true);
    let protected = observe(&mut session);
    let cpu = session.machine().main_cpu();
    assert!(
        cpu.halted(),
        "{clock:?}, pc={:04X}, sector={:02X}",
        cpu.registers.pc,
        written.sector[0]
    );
    session.close_media(&FsStorage, false).unwrap();
    vec![initial, written, protected]
}
