use std::{fs, path::PathBuf, slice};

use pc88_app::{
    BootConfig, BootPatch, BootSource, CpuClock, Drive, InitialDisk, Launch, MountStatus, Reset,
    ResolvedSource, SessionMode,
};
use pc88_storage::FsStorage;
use pc88air::open_headless;
use pc88air::session_factory::{open_desktop, open_desktop_without_rom};

struct Assets(PathBuf);

impl Assets {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("pc88air-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("N88.ROM"), [0xf3, 0x76]).unwrap();
        let mut disk = vec![0; 0x2b0];
        disk[..3].copy_from_slice(b"FA!");
        disk[0x1c..0x20].copy_from_slice(&0x2b0_u32.to_le_bytes());
        fs::write(dir.join("disk.d88"), disk).unwrap();
        fs::hard_link(dir.join("disk.d88"), dir.join("alias.d88")).unwrap();
        Self(dir)
    }

    fn launch(&self) -> Launch<'_> {
        Launch {
            rom_directories: slice::from_ref(&self.0),
            rhythm_directory: &self.0,
            config: BootConfig::default(),
            mode: SessionMode::Paused,
            disks: [
                None,
                Some(InitialDisk {
                    path: self.0.join("disk.d88"),
                    image_index: 0,
                    write_protected: true,
                }),
            ],
            calendar: None,
        }
    }
}

impl Drop for Assets {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn both_frontends_share_mounts_and_reset_without_losing_their_execution_mode() {
    let assets = Assets::new("session");
    let mut desktop = open_desktop(assets.launch()).unwrap().session;
    let mut headless = open_headless(assets.launch()).unwrap().session;
    assert!(desktop.automatic_frame().unwrap().is_some());
    assert!(headless.automatic_frame().unwrap().is_none());
    assert_eq!(headless.snapshot().guest_tick.value(), 0);
    for session in [&mut desktop, &mut headless] {
        let initial = session.snapshot();
        assert_eq!(initial.active_boot.boot_source, ResolvedSource::Rom);
        let mounted = session
            .change_mount(
                Drive::One,
                Some(InitialDisk {
                    path: assets.0.join("alias.d88"),
                    image_index: 0,
                    write_protected: false,
                }),
                &FsStorage,
            )
            .unwrap();
        assert_eq!(mounted.value, MountStatus::Committed);
        assert!(
            session
                .snapshot()
                .mounted_media
                .iter()
                .flatten()
                .all(|m| m.write_protected)
        );
        let config = BootConfig {
            boot_source: BootSource::Auto,
            cpu_clock: CpuClock::Mhz8,
            ..BootConfig::default()
        };
        session.stage_boot(config).unwrap();
        let before_reset = session.snapshot();
        session.reset(Reset::Warm, &FsStorage, &[]).unwrap();
        let warm = session.snapshot();
        // A warm reset applies the staged settings and boots the new disk.
        assert_eq!(warm.pending_boot, None);
        assert_eq!(warm.active_config, config);
        assert_eq!(warm.active_boot.boot_source, ResolvedSource::Disk);
        assert_eq!(warm.active_boot.cpu_clock, CpuClock::Mhz8);
        assert_eq!(warm.guest_tick, before_reset.guest_tick);
        assert!(
            session
                .reset(Reset::Cold(BootPatch::default()), &FsStorage, &[])
                .is_err()
        );
        assert_eq!(session.snapshot(), warm);
        let result = session
            .reset(
                Reset::Cold(BootPatch::default()),
                &FsStorage,
                slice::from_ref(&assets.0),
            )
            .unwrap();
        let cold = session.snapshot();
        assert_eq!(cold.active_boot.boot_source, ResolvedSource::Disk);
        assert_eq!(cold.active_boot.cpu_clock, CpuClock::Mhz8);
        assert_eq!(cold.pending_boot, None);
        assert_eq!(cold.mode, initial.mode);
        assert_eq!(cold.mounted_media, before_reset.mounted_media);
        assert_eq!(result.generation, cold.generation);
        let pcm = session.explicit_frame().unwrap().value;
        assert!(pcm.start_tick > cold.guest_tick);
        assert_eq!(
            session
                .change_mount(Drive::One, None, &FsStorage)
                .unwrap()
                .value,
            MountStatus::Committed
        );
        assert!(session.snapshot().mounted_media[0].is_none());
    }
    assert_eq!(desktop.snapshot().mode, SessionMode::Paused);
    assert_eq!(headless.snapshot().mode, SessionMode::Headless);
}

#[test]
fn builtin_boot_rom_lasts_until_a_cold_reset_finds_a_rom() {
    let assets = Assets::new("builtin");
    let rom = assets.0.join("N88.ROM");
    let directories = slice::from_ref(&assets.0);
    fs::rename(&rom, assets.0.join("away")).unwrap();
    assert!(open_desktop(assets.launch()).is_err());

    let mut session = open_desktop_without_rom(assets.launch()).unwrap().session;
    assert!(session.snapshot().builtin_boot_rom);
    for reset in [Reset::Warm, Reset::Cold(BootPatch::default())] {
        session.reset(reset, &FsStorage, directories).unwrap();
        assert!(session.snapshot().builtin_boot_rom);
    }

    fs::rename(assets.0.join("away"), &rom).unwrap();
    let cold = Reset::Cold(BootPatch::default());
    session.reset(cold, &FsStorage, directories).unwrap();
    assert!(!session.snapshot().builtin_boot_rom);

    // A session that began with the user's ROM still reports its loss.
    fs::remove_file(&rom).unwrap();
    assert!(session.reset(cold, &FsStorage, directories).is_err());
    assert!(!session.snapshot().builtin_boot_rom);
}
