//! FA ROM and D88 boot checks. ROM loading uses synthetic files in regular test runs.

use std::{
    env, fs,
    path::{Path, PathBuf},
    slice,
};

use pc88_app::{
    BasicMode, BootConfig, BootSource, Calendar, CpuClock, InitialDisk, Launch, ResolvedSource,
    SessionMode,
    storage::{MediaStorage, RomStorage, StorageError},
};
use pc88_machine::{DiskRoute, EmptyMedia, Machine, MachineProfile};
use pc88_storage::{FsStorage, source_revision};
use pc88air::open_headless;

const FA_ROM_FILES: &[&str] = &[
    "N88.ROM",
    "N80.ROM",
    "DISK.ROM",
    "FONT.ROM",
    "KANJI1.ROM",
    "KANJI2.ROM",
    "N88_0.ROM",
    "N88_1.ROM",
    "N88_2.ROM",
    "N88_3.ROM",
    "N88EXT0.ROM",
    "N88EXT1.ROM",
    "N88EXT2.ROM",
    "N88EXT3.ROM",
];
const RHYTHM_FILES: &[&str] = &[
    "2608_BD.WAV",
    "2608_SD.WAV",
    "2608_TOP.WAV",
    "2608_HH.WAV",
    "2608_TOM.WAV",
    "2608_RIM.WAV",
];
const RTC: Calendar = Calendar {
    year: 24,
    month: 2,
    day: 28,
    weekday: 3,
    hour: 23,
    minute: 59,
    second: 58,
};

struct Assets(PathBuf);

impl Assets {
    fn new(label: &str) -> Self {
        let dir = env::temp_dir().join(format!("pc88air-fa-{label}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) {
        fs::write(self.0.join(name), bytes).unwrap();
    }

    fn machine(&self, clock: CpuClock, basic: BasicMode) -> Machine {
        let roms = FsStorage.read_roms(slice::from_ref(&self.0)).unwrap().roms;
        let profile = MachineProfile {
            main_cpu_clock: clock,
            ..MachineProfile::default()
        };
        let mut machine = Machine::new(profile, basic, true, roms, EmptyMedia);
        assert!(machine.set_calendar(RTC));
        machine
    }
}

impl Drop for Assets {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn windows_rom_contract_accepts_lengths_and_checks_found_files() {
    let assets = Assets::new("rom");
    let directories = slice::from_ref(&assets.0);
    assert!(matches!(
        FsStorage.read_roms(directories),
        Err(StorageError::MissingRom {
            name: "N88.ROM",
            ..
        })
    ));
    fs::create_dir(assets.0.join("N88.ROM")).unwrap();
    assert!(matches!(FsStorage.read_roms(directories),
        Err(StorageError::Io { path, .. }) if path.ends_with("N88.ROM")));
    fs::remove_dir(assets.0.join("N88.ROM")).unwrap();
    assets.write("N88.ROM", []);
    assets.write("DISK.ROM", []);
    assert!(
        FsStorage
            .read_roms(directories)
            .unwrap()
            .roms
            .n88
            .is_empty()
    );
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let mut machine = assets.machine(clock, BasicMode::V2);
        assert_eq!(machine.read_main_memory(0), 0xff);
        assert_eq!(machine.disk_route(), DiskRoute::Compatibility);
    }
    fs::remove_file(assets.0.join("DISK.ROM")).unwrap();
    assets.write("N88.ROM", [0xf3, 0x76]);

    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for mode in [BasicMode::V1Soft, BasicMode::V1Hard, BasicMode::V2] {
            let mut machine = assets.machine(clock, mode);
            assert_eq!(machine.read_main_memory(0), 0xf3);
            assert_eq!(machine.read_main_memory(2), 0xff);
            assert_eq!(machine.disk_route(), DiskRoute::Compatibility);
            machine.write_main_port(0x71, 0xfe);
            assert_eq!(machine.read_main_memory(0x6000), 0xff);
            assert!(machine.glyph_row(b'A', 3) != 0 || machine.glyph_row(b'A', 4) != 0);
            machine.run_frames(1, |_| {}).unwrap();
            assert!(machine.main_cpu().halted());
        }
        let mut machine = assets.machine(clock, BasicMode::N);
        assert_eq!(machine.read_main_memory(0), 0xf3);
        machine.write_main_port(0x31, 0x1d);
        assert_eq!(machine.read_main_memory(0), 0xff);
    }
    assets.write("N80.ROM", [0x76]);
    assets.write("N88EXT2.ROM", [0x4f]);
    assets.write("DISK.ROM", [0xf3, 0x76]);
    assets.write("FONT.ROM", [0x42; 2049]);
    assets.write("KANJI1.ROM", [0xcc, 0x37]);
    let mut large = vec![0x91; 0x8001];
    large[0x8000] = 0x49;
    assets.write("N88.ROM", large);
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let mut n_basic = assets.machine(clock, BasicMode::N);
        assert_eq!(n_basic.read_main_memory(0), 0x91);
        n_basic.write_main_port(0x31, 0x1d);
        assert_eq!(n_basic.read_main_memory(0), 0x76);
        let mut machine = assets.machine(clock, BasicMode::V2);
        assert_eq!(machine.read_main_memory(0x7fff), 0x91);
        assert_ne!(machine.read_main_memory(0x8000), 0x49);
        assert_eq!(machine.disk_route(), DiskRoute::SubCpu);
        assert_eq!(machine.read_sub_memory(1), 0x76);
        assert_eq!(machine.glyph_row(0xff, 7), 0x42);
        assert_eq!(machine.read_main_port(0xe8), 0x37);
        assert_eq!(machine.read_main_port(0xe9), 0xcc);
        machine.write_main_port(0x71, 0xfe);
        machine.write_main_port(0x32, 2);
        assert_eq!(machine.read_main_memory(0x6000), 0x4f);
        assert_eq!(machine.read_main_memory(0x6001), 0);
        machine.write_main_port(0x32, 3);
        assert_eq!(machine.read_main_memory(0x6000), 0);
    }
    let rhythm = FsStorage.read_rhythm(&assets.0);
    assert!(rhythm.diagnostics.is_empty());
    assert_eq!(rhythm.samples.len(), RHYTHM_FILES.len());
}

#[test]
fn protected_initial_disk_is_preserved_and_resolves_auto_boot_at_both_clocks() {
    let assets = Assets::new("disk");
    assets.write("N88.ROM", [0xf3, 0x76]);
    let mut bytes = vec![0; 0x2b0];
    bytes[0x1a] = 0x10;
    bytes[0x1c..0x20].copy_from_slice(&0x2b0_u32.to_le_bytes());
    assets.write("fixture.d88", &bytes);
    let path = assets.0.join("fixture.d88");
    let digest = source_revision(&bytes);
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let mut session = open_headless(Launch {
            rom_directories: slice::from_ref(&assets.0),
            rhythm_directory: &assets.0,
            config: BootConfig {
                cpu_clock: clock,
                ..BootConfig::default()
            },
            mode: SessionMode::Headless,
            disks: [
                Some(InitialDisk {
                    path: path.clone(),
                    image_index: 0,
                    write_protected: false,
                }),
                None,
            ],
            calendar: None,
        })
        .unwrap()
        .session;
        let snapshot = session.snapshot();
        assert_eq!(snapshot.active_boot.boot_source, ResolvedSource::Disk);
        assert_eq!(snapshot.active_boot.cpu_clock, clock);
        assert!(snapshot.mounted_media[0].as_ref().unwrap().write_protected);
        session.explicit_frame().unwrap();
        assert_eq!(source_revision(&fs::read(&path).unwrap()), digest);
    }
}

fn record_asset(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    match fs::read(path) {
        Ok(bytes) if !bytes.is_empty() => {
            let revision = source_revision(&bytes);
            let hex = revision
                .sha256
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<Vec<_>>()
                .join("");
            println!("{name}\t{}\t{hex}", revision.byte_len);
            true
        }
        Ok(_) => {
            println!("{name}\t0\tPENDING (empty)");
            false
        }
        Err(error) => {
            println!("{name}\t-\tPENDING ({})", error.kind());
            false
        }
    }
}

#[test]
#[ignore = "requires locally supplied FA ROMs and a D88 working copy"]
fn inventory_real_fa_assets() {
    let directory =
        PathBuf::from(env::var_os("PC88AIR_FA_ROM_DIR").expect("set PC88AIR_FA_ROM_DIR"));
    let disk = PathBuf::from(env::var_os("PC88AIR_FA_D88_COPY").expect("set PC88AIR_FA_D88_COPY"));
    let provenance = env::var("PC88AIR_FA_PROVENANCE")
        .expect("describe asset provenance in PC88AIR_FA_PROVENANCE");
    assert!(!provenance.trim().is_empty());
    println!("Provenance: {provenance}");
    println!("RTC seed: {RTC:?}");
    println!("File\tBytes\tSHA-256");
    let mut available = Vec::new();
    for name in FA_ROM_FILES.iter().chain(RHYTHM_FILES) {
        if record_asset(&directory.join(name)) {
            available.push(*name);
        }
    }
    let have_disk = record_asset(&disk);
    let has = |name: &str| available.contains(&name);
    let disk_load = have_disk
        .then(|| FsStorage.read_media(&disk))
        .transpose()
        .expect("validate the D88 working copy");
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for mode in [
            BasicMode::N,
            BasicMode::V1Soft,
            BasicMode::V1Hard,
            BasicMode::V2,
        ] {
            for source in [BootSource::Rom, BootSource::Disk] {
                let ready = has("N88.ROM")
                    && (mode != BasicMode::N || has("N80.ROM"))
                    && (source != BootSource::Disk || disk_load.is_some() && has("DISK.ROM"));
                println!(
                    "{clock:?}\t{mode:?}\t{source:?}\t{}",
                    if ready {
                        "base assets present; check the reference trace for extension banks"
                    } else {
                        "PENDING (required assets missing)"
                    }
                );
            }
        }
    }
    for name in ["FONT.ROM", "KANJI1.ROM", "KANJI2.ROM"] {
        if !has(name) {
            println!("PENDING (real glyph comparison requires {name})");
        }
    }
    if !RHYTHM_FILES.iter().all(|name| has(name)) {
        println!("PENDING (six valid WAVs are needed for rhythm comparison)");
    } else {
        let rhythm = FsStorage.read_rhythm(&directory);
        if !rhythm.diagnostics.is_empty() {
            println!(
                "PENDING ({} invalid rhythm files)",
                rhythm.diagnostics.len()
            );
        }
    }
}

#[test]
#[ignore = "requires locally supplied FA ROMs and a D88 working copy"]
fn capture_real_fa_boot_checkpoints() {
    let directory =
        PathBuf::from(env::var_os("PC88AIR_FA_ROM_DIR").expect("set PC88AIR_FA_ROM_DIR"));
    let disk = PathBuf::from(env::var_os("PC88AIR_FA_D88_COPY").expect("set PC88AIR_FA_D88_COPY"));
    let original = source_revision(&fs::read(&disk).unwrap());
    let image_count = FsStorage
        .read_media(&disk)
        .unwrap()
        .container
        .images()
        .len();
    let frames = env::var("PC88AIR_FA_BOOT_FRAMES")
        .map(|value| value.parse::<u32>().expect("positive frame count"))
        .unwrap_or(120);
    assert!(frames > 0);
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for source in [BootSource::Rom, BootSource::Disk] {
            let launched = open_headless(Launch {
                rom_directories: slice::from_ref(&directory),
                rhythm_directory: &directory,
                config: BootConfig {
                    basic_mode: BasicMode::V2,
                    cpu_clock: clock,
                    boot_source: source,
                    ..BootConfig::default()
                },
                mode: SessionMode::Headless,
                disks: [0, 1].map(|image_index| {
                    (source == BootSource::Disk && image_index < image_count).then(|| InitialDisk {
                        path: disk.clone(),
                        image_index,
                        write_protected: true,
                    })
                }),
                calendar: None,
            })
            .unwrap();
            assert!(
                launched.diagnostics.is_empty(),
                "{:?}",
                launched.diagnostics
            );
            let mut session = launched.session;
            assert_eq!(session.machine().disk_route(), DiskRoute::SubCpu);
            let mut access = [false; 2];
            let mut peak = 0;
            let mut count = 0;
            for target in 1..=frames {
                let pcm = session.explicit_frame().unwrap().value;
                let snapshot = session.snapshot();
                for (observed, busy) in access.iter_mut().zip(snapshot.drive_activity) {
                    *observed |= busy;
                }
                count += pcm.samples.len();
                peak = peak.max(
                    pcm.samples
                        .iter()
                        .flatten()
                        .map(|value| value.unsigned_abs())
                        .max()
                        .unwrap_or(0),
                );
                if matches!(target, 1 | 30 | 60 | 120 | 240 | 480) || target == frames {
                    let machine = session.machine();
                    let frame = machine.latest_frame().unwrap();
                    let lit = frame.pixels.iter().filter(|pixel| **pixel != 0).count();
                    let digest = source_revision(&frame.to_rgb8()).sha256;
                    println!(
                        "{clock:?} {source:?} frame={target} tick={} main={:04x} sub={:04x} lit={lit} pcm_frames={count} peak={peak} drive_busy={access:?} rgb_sha256={digest:02x?}",
                        snapshot.guest_tick.value(),
                        machine.main_cpu().registers.pc,
                        machine.sub_cpu().unwrap().registers.pc,
                    );
                }
            }
        }
    }
    assert_eq!(source_revision(&fs::read(&disk).unwrap()), original);
}
