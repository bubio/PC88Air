//! Reproducible frame-time and digest benchmark. Build with `--release`.
//!
//! `cargo run --release -p pc88-machine --example bench [-- FRAMES]` runs the
//! synthetic loads at 4 and 8 MHz. Setting `PC88_ROM_DIR` adds a real-ROM scene
//! (BASIC boot, or a disk when `PC88_DISK` names a D88 file). ROMs and disks
//! stay outside the repository. `PC88_FRAMES` sets the real-ROM frame count and
//! `PC88_CLOCK` (4 or 8) its clock.
//!
//! The digest covers every frame's pixels and PCM, so two builds that print
//! the same digests produce identical output.

use std::env;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use pc88_machine::{
    BasicMode, CpuClock, D88Container, DiskMedia, ImageRef, Machine, MachineProfile, RomSet,
};

const WARMUP_FRAMES: u64 = 10;

struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    fn byte(&mut self, byte: u8) {
        self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    fn bytes(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|&byte| self.byte(byte));
    }
}

struct Scene {
    name: &'static str,
    main: Vec<u8>,
    sub_cpu: bool,
    /// Extra bytes placed at 0038h (the RST 38h handler).
    handler: &'static [u8],
}

fn rom(code: &[u8], handler: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0; 32 * 1024];
    bytes[..code.len()].copy_from_slice(code);
    bytes[0x38..0x38 + handler.len()].copy_from_slice(handler);
    bytes
}

fn scenes() -> Vec<Scene> {
    // DI; RST 38h; JR back. The handler is a bare RET.
    let rst = [0xf3, 0xff, 0x18, 0xfd];
    // DI; LD HL,8000h; LD DE,9000h; LD BC,1000h; LDIR; JR back.
    let ldir = [
        0xf3, 0x21, 0x00, 0x80, 0x11, 0x00, 0x90, 0x01, 0x00, 0x10, 0xed, 0xb0, 0x18, 0xf3,
    ];
    // DI; LD B,20h; loop: write register B with value B to OPNA port A8h/A9h.
    let fm = [
        0xf3, 0x06, 0x20, 0x78, 0xd3, 0xa8, 0x78, 0xd3, 0xa9, 0x04, 0x18, 0xf7,
    ];
    // DI; program timer A for the shortest period and enable it; JR $.
    let timer = [
        0xf3, 0x3e, 0x24, 0xd3, 0xa8, 0xaf, 0xd3, 0xa9, 0x3e, 0x25, 0xd3, 0xa8, 0xaf, 0xd3, 0xa9,
        0x3e, 0x27, 0xd3, 0xa8, 0x3e, 0x15, 0xd3, 0xa9, 0x18, 0xfe,
    ];
    let scene = |name, code: &[u8], sub_cpu| Scene {
        name,
        main: rom(code, &[0xc9]),
        sub_cpu,
        handler: &[0xc9],
    };
    vec![
        scene("rst38 + sub CPU", &rst, true),
        scene("rst38, no sub CPU", &rst, false),
        scene("ldir + sub CPU", &ldir, true),
        scene("ldir, no sub CPU", &ldir, false),
        scene("fm write + sub CPU", &fm, true),
        scene("opn timer + sub CPU", &timer, true),
    ]
}

struct Report {
    mean: Duration,
    p99: Duration,
    max: Duration,
    digest: u64,
}

fn measure(machine: &mut Machine<DiskMedia>, frames: u64) -> Report {
    for _ in 0..WARMUP_FRAMES {
        machine.run_frame_output().expect("warm-up frame");
    }
    let mut digest = Fnv::new();
    let mut times = Vec::with_capacity(frames as usize);
    for _ in 0..frames {
        let start = Instant::now();
        let (frame, pcm) = machine.run_frame_output().expect("frame");
        times.push(start.elapsed());
        let frame_tick = frame.guest_tick.value();
        digest.bytes(&frame.to_rgb8());
        digest.bytes(&frame_tick.to_le_bytes());
        digest.bytes(format!("{:?}", machine.main_cpu().registers).as_bytes());
        for sample in &pcm.samples {
            digest.bytes(&sample[0].to_le_bytes());
            digest.bytes(&sample[1].to_le_bytes());
        }
    }
    times.sort_unstable();
    let total: Duration = times.iter().sum();
    Report {
        mean: total / u32::try_from(frames).unwrap_or(u32::MAX).max(1),
        p99: times[(times.len() * 99 / 100).min(times.len() - 1)],
        max: *times.last().expect("at least one frame"),
        digest: digest.0,
    }
}

fn print(name: &str, clock: CpuClock, report: &Report) {
    println!(
        "{name:<26} {:>4.1} MHz  mean {:>8.1} us  p99 {:>8.1} us  max {:>8.1} us  digest {:016x}",
        clock.frequency() as f64 / 1e6,
        report.mean.as_secs_f64() * 1e6,
        report.p99.as_secs_f64() * 1e6,
        report.max.as_secs_f64() * 1e6,
        report.digest,
    );
}

fn profile(clock: CpuClock) -> MachineProfile {
    MachineProfile {
        main_cpu_clock: clock,
        ..MachineProfile::default()
    }
}

fn synthetic(frames: u64) {
    for scene in scenes() {
        for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
            let roms = RomSet {
                n88: scene.main.clone(),
                // A JR $ loop (the sub RAM default) keeps the sub CPU running.
                disk_rom: if scene.sub_cpu {
                    vec![0x18, 0xfe]
                } else {
                    Vec::new()
                },
                ..RomSet::default()
            };
            debug_assert_eq!(scene.handler, [0xc9]);
            let mut machine = Machine::new(
                profile(clock),
                BasicMode::V2,
                true,
                roms,
                DiskMedia::default(),
            );
            print(scene.name, clock, &measure(&mut machine, frames));
        }
    }
}

fn read_rom(dir: &std::path::Path, names: &[&str]) -> Vec<u8> {
    names
        .iter()
        .find_map(|name| std::fs::read(dir.join(name)).ok())
        .unwrap_or_default()
}

fn real_rom(dir: PathBuf) {
    let frames = env::var("PC88_FRAMES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(600);
    let clock = match env::var("PC88_CLOCK").as_deref() {
        Ok("8") => CpuClock::Mhz8,
        _ => CpuClock::Mhz4,
    };
    let mut roms = RomSet {
        n88: read_rom(&dir, &["N88.ROM"]),
        n80: read_rom(&dir, &["N80.ROM"]),
        disk_rom: read_rom(&dir, &["DISK.ROM"]),
        font: read_rom(&dir, &["FONT.ROM"]),
        kanji: [
            read_rom(&dir, &["KANJI1.ROM"]),
            read_rom(&dir, &["KANJI2.ROM"]),
        ],
        ..RomSet::default()
    };
    for (bank, bytes) in roms.extensions.iter_mut().enumerate() {
        *bytes = read_rom(
            &dir,
            &[&format!("N88_{bank}.ROM"), &format!("N88EXT{bank}.ROM")],
        );
    }
    assert!(!roms.n88.is_empty(), "N88.ROM not found in PC88_ROM_DIR");

    let disk = env::var("PC88_DISK").ok();
    let (label, rom_boot) = match disk {
        Some(_) => ("real ROM, disk boot", false),
        None => ("real ROM, BASIC boot", true),
    };
    // Each machine gets its own copy of the disk, as writes change it.
    let media = || {
        let mut media = DiskMedia::default();
        if let Some(path) = &disk {
            let bytes = std::fs::read(path).expect("read PC88_DISK");
            let container = D88Container::parse(bytes).expect("parse PC88_DISK");
            let count = container.images().len();
            let id = media.add(container);
            for (drive, image_index) in [(1, 0), (2, 1.min(count - 1))] {
                let image = ImageRef {
                    container: id,
                    image_index,
                };
                assert!(media.set_mount(drive, Some(image)));
            }
        }
        media
    };
    let mut machine = Machine::new(
        profile(clock),
        BasicMode::V2,
        rom_boot,
        roms.clone(),
        media(),
    );
    print(label, clock, &measure(&mut machine, frames));

    // Headless replays advance many frames in one call and observe only the last.
    let mut machine = Machine::new(profile(clock), BasicMode::V2, rom_boot, roms, media());
    let total = WARMUP_FRAMES + frames;
    let start = Instant::now();
    machine.run_frames(total, |_| {}).expect("frames");
    let elapsed = start.elapsed();
    let mut digest = Fnv::new();
    digest.bytes(&machine.latest_frame().expect("frame").to_rgb8());
    println!(
        "{label}, run_frames({total}) {:>4.1} MHz  mean {:>8.1} us  last frame {:016x}",
        clock.frequency() as f64 / 1e6,
        elapsed.as_secs_f64() * 1e6 / total as f64,
        digest.0
    );
}

fn main() {
    let frames = env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(200);
    synthetic(frames);
    if let Some(dir) = env::var_os("PC88_ROM_DIR") {
        real_rom(PathBuf::from(dir));
    }
}
