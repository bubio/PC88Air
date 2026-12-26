//! Session assertions for the desktop media-control acceptance cases.

use std::sync::mpsc;
use std::time::{Duration, Instant};
use std::{fs, path::PathBuf, process, slice};

use pc88_app::storage::StorageError;
use pc88_app::{
    BasicMode, BootConfig, BootPatch, BootSource, CpuClock, Drive, InitialDisk, Launch,
    LaunchError, MountStatus, Reset, ResolvedSource, Runtime, RuntimeRequest, Session, SessionMode,
};
use pc88_machine::{Media, Track};
use pc88_storage::FsStorage;
use pc88air::session_factory::open_desktop;

struct Fixture(PathBuf);

impl Fixture {
    fn new(label: &str, drive: Drive) -> Self {
        let root = std::env::temp_dir().join(format!(
            "pc88air-controls-{}-{label}-{}",
            process::id(),
            drive.number()
        ));
        fs::create_dir(&root).unwrap();
        for (name, labels) in [
            ("first.d88", b"A".as_slice()),
            ("second.d88", b"B"),
            ("replacement.d88", b"CD"),
        ] {
            let bytes: Vec<_> = labels.iter().flat_map(|&label| image(label)).collect();
            fs::write(root.join(name), bytes).unwrap();
        }
        fs::write(root.join("N88.ROM"), writer(drive.unit())).unwrap();
        Self(root)
    }

    fn disk(&self, name: &str, image_index: usize) -> InitialDisk {
        InitialDisk {
            path: self.0.join(name),
            image_index,
            write_protected: false,
        }
    }

    fn open(&self) -> Session {
        open_desktop(Launch {
            rom_directories: slice::from_ref(&self.0),
            rhythm_directory: &self.0,
            config: BootConfig::default(),
            mode: SessionMode::Running,
            disks: [
                Some(self.disk("first.d88", 0)),
                Some(self.disk("second.d88", 0)),
            ],
            calendar: None,
        })
        .unwrap()
        .session
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn image(label: u8) -> Vec<u8> {
    let mut image = vec![0; 0x2b0 + 16 + 256];
    let size = image.len() as u32;
    image[0] = label;
    image[0x1c..0x20].copy_from_slice(&size.to_le_bytes());
    image[0x20..0x24].copy_from_slice(&0x2b0u32.to_le_bytes());
    image[0x2b0..0x2b6].copy_from_slice(&[0, 0, 1, 1, 1, 0]);
    image[0x2be..0x2c0].copy_from_slice(&256u16.to_le_bytes());
    image[0x2c0..].fill(label);
    image
}

#[test]
fn window_requests_publish_committed_media_and_cold_settings() {
    let assets = Fixture::new("runtime", Drive::One);
    let runtime = Runtime::start(
        assets.open(),
        FsStorage,
        vec![assets.0.clone()],
        |_| {},
        |_| {},
    )
    .unwrap();
    let disk = assets.disk("replacement.d88", 1);
    let (reply, images) = mpsc::sync_channel(1);
    runtime
        .send_control(RuntimeRequest::InspectMedia {
            path: disk.path.clone(),
            reply,
        })
        .unwrap();
    let images = images
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    assert_eq!(
        images
            .iter()
            .map(|image| image.name.as_slice())
            .collect::<Vec<_>>(),
        [b"C", b"D"]
    );
    let stable = runtime.snapshot();
    let (reply, outcome) = mpsc::sync_channel(1);
    runtime
        .send_control(RuntimeRequest::ChangeMedia {
            drive: Drive::Two,
            disk: Some(disk),
            retry: false,
            reply,
        })
        .unwrap();
    outcome
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    let replaced = runtime.snapshot();
    assert_eq!(replaced.mounted_media[0], stable.mounted_media[0]);
    assert_eq!(replaced.mounted_media[1].as_ref().unwrap().name, b"D");
    assert_eq!(replaced.mounted_media[1].as_ref().unwrap().image_index, 1);
    let config = BootConfig {
        basic_mode: BasicMode::V1Soft,
        cpu_clock: CpuClock::Mhz8,
        boot_source: BootSource::Rom,
        ..BootConfig::default()
    };
    runtime
        .send_control(RuntimeRequest::StageBoot(config))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while runtime.snapshot().pending_boot != Some(config) {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    runtime
        .send_control(RuntimeRequest::Reset(Reset::Cold(BootPatch::default())))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let state = runtime.snapshot();
        if state.pending_boot.is_none() {
            assert_eq!(state.active_boot.cpu_clock, CpuClock::Mhz8);
            assert_eq!(state.active_boot.basic_mode, BasicMode::V1Soft);
            assert_eq!(state.active_boot.boot_source, ResolvedSource::Rom);
            assert_eq!(state.mounted_media, replaced.mounted_media);
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(runtime.stop().unwrap().error.is_none());
}

fn writer(unit: u8) -> Vec<u8> {
    let mut rom = vec![0xf3];
    for (port, value) in [
        (0xff, 0x99),
        (0xff, 0x0f),
        (0xfd, 1),
        (0xff, 0x0e),
        (0xfd, 1),
        (0xfd, unit),
        (0xfd, 0),
        (0xfd, 1),
    ] {
        rom.extend([0x3e, value, 0xd3, port]);
    }
    rom.extend([0x06, 0, 0x3e, 0x5a, 0xd3, 0xfd, 0x10, 0xfc, 0x76]);
    rom
}

#[test]
fn committed_drive_selection_does_not_change_the_other_drive() {
    let assets = Fixture::new("select", Drive::One);
    let mut desktop = assets.open();
    for drive in Drive::ALL {
        let unit = usize::from(drive.unit());
        let other = 1 - unit;
        let old = desktop.snapshot();
        assert_eq!(
            desktop
                .change_mount(drive, Some(assets.disk("replacement.d88", 1)), &FsStorage)
                .unwrap()
                .value,
            MountStatus::Committed
        );
        let mounted = desktop.snapshot();
        let selected = mounted.mounted_media[unit].as_ref().unwrap();
        assert_eq!(
            (
                selected.drive,
                selected.image_index,
                selected.name.as_slice()
            ),
            (drive, 1, b"D".as_slice())
        );
        assert_eq!(mounted.mounted_media[other], old.mounted_media[other]);
        assert_eq!(
            desktop.change_mount(drive, None, &FsStorage).unwrap().value,
            MountStatus::Committed
        );
        let ejected = desktop.snapshot();
        assert!(ejected.mounted_media[unit].is_none());
        assert_eq!(ejected.mounted_media[other], old.mounted_media[other]);
    }
}

#[test]
fn either_reset_applies_all_pending_options_and_clears_the_pending_snapshot() {
    for reset in [Reset::Warm, Reset::Cold(BootPatch::default())] {
        let assets = Fixture::new("reset", Drive::One);
        let mut desktop = assets.open();
        let initial = desktop.snapshot();
        let config = BootConfig {
            basic_mode: BasicMode::V1Soft,
            cpu_clock: CpuClock::Mhz8,
            boot_source: BootSource::Rom,
            ..BootConfig::default()
        };
        desktop.stage_boot(config).unwrap();
        let staged = desktop.snapshot();
        assert_eq!(staged.active_boot, initial.active_boot);
        assert_eq!(staged.pending_boot, Some(config));
        let result = desktop
            .reset(reset, &FsStorage, slice::from_ref(&assets.0))
            .unwrap();
        let committed = desktop.snapshot();
        assert_eq!(result.generation, committed.generation);
        assert_eq!(committed.pending_boot, None, "{reset:?}");
        assert_eq!(committed.active_boot.boot_source, ResolvedSource::Rom);
        assert_eq!(committed.active_boot.basic_mode, config.basic_mode);
        assert_eq!(committed.active_boot.cpu_clock, config.cpu_clock);
        assert_eq!(committed.mounted_media, initial.mounted_media);
    }
}

#[test]
fn failed_exchange_and_eject_preserve_old_media_and_guest_data_on_either_drive() {
    for drive in Drive::ALL {
        let assets = Fixture::new("conflict", drive);
        let mut desktop = assets.open();
        desktop.automatic_frame().unwrap().unwrap();
        let old = desktop.snapshot();
        let path = assets.0.join(if drive == Drive::One {
            "first.d88"
        } else {
            "second.d88"
        });
        fs::write(&path, image(b'X')).unwrap();
        for candidate in [Some(assets.disk("replacement.d88", 1)), None] {
            assert!(matches!(
                desktop.change_mount(drive, candidate, &FsStorage),
                Err(LaunchError::Storage(StorageError::Conflict { .. }))
            ));
            assert_eq!(desktop.snapshot().mounted_media, old.mounted_media);
            let track = Track {
                unit: drive.unit(),
                cylinder: 0,
                head: 0,
            };
            assert_eq!(
                desktop.machine().media().sector(track, 0).unwrap().bytes,
                &[0x5a; 256]
            );
            assert_eq!(fs::read(&path).unwrap(), image(b'X'));
        }
    }
}
