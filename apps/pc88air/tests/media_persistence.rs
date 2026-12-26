use std::{fs, path::PathBuf, slice};

use pc88_app::storage::{MediaStorage, StorageError};
use pc88_app::{
    BootConfig, Drive, InitialDisk, Launch, LaunchError, MountStatus, Reset, Session, SessionMode,
};
use pc88_machine::{Media, Track};
use pc88_storage::FsStorage;
use pc88air::open_headless;
use pc88air::session_factory::open_desktop;

struct Fixture {
    dir: PathBuf,
    source: PathBuf,
    candidate: PathBuf,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("pc88air-media-{label}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let source = dir.join("original.d88");
        let candidate = dir.join("candidate.d88");
        fs::write(&source, d88(b'A')).unwrap();
        fs::write(&candidate, d88(b'B')).unwrap();
        fs::write(dir.join("N88.ROM"), guest_writer()).unwrap();
        Self {
            dir,
            source,
            candidate,
        }
    }

    fn launch(&self, second: Option<InitialDisk>) -> Launch<'_> {
        Launch {
            rom_directories: slice::from_ref(&self.dir),
            rhythm_directory: &self.dir,
            config: BootConfig::default(),
            mode: SessionMode::Paused,
            disks: [Some(disk(self.source.clone())), second],
            calendar: None,
        }
    }

    fn restore_source_with_new_identity(&self) {
        let restore = self.dir.join("restore.d88");
        fs::write(&restore, d88(b'A')).unwrap();
        fs::rename(restore, &self.source).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn disk(path: PathBuf) -> InitialDisk {
    InitialDisk {
        path,
        image_index: 0,
        write_protected: false,
    }
}

fn d88(marker: u8) -> Vec<u8> {
    let image_size = 0x2b0 + 16 + 256;
    let mut bytes = vec![0; image_size];
    bytes[0] = marker;
    bytes[0x1c..0x20].copy_from_slice(&(image_size as u32).to_le_bytes());
    bytes[0x20..0x24].copy_from_slice(&0x2b0_u32.to_le_bytes());
    bytes[0x2b0..0x2b6].copy_from_slice(&[0, 0, 1, 1, 1, 0]);
    bytes[0x2be..0x2c0].copy_from_slice(&256u16.to_le_bytes());
    bytes[0x2c0..].fill(marker);
    bytes
}

fn guest_writer() -> Vec<u8> {
    let mut rom = vec![0xf3];
    // Write one complete sector through the compatibility PIO.
    for (port, value) in [
        (0xff, 0x99),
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
    rom.extend([0x06, 0, 0x3e, 0x5a, 0xd3, 0xfd, 0x10, 0xfc, 0x76]);
    rom
}

fn read_guest_sector(session: &Session, drive: Drive) -> &[u8] {
    session
        .machine()
        .media()
        .sector(
            Track {
                unit: drive.unit(),
                cylinder: 0,
                head: 0,
            },
            0,
        )
        .unwrap()
        .bytes
}

fn assert_conflict(result: Result<(), LaunchError>) {
    assert!(matches!(
        result,
        Err(LaunchError::Storage(StorageError::Conflict { .. }))
    ));
}

#[test]
fn desktop_aliases_keep_shared_protection_and_can_save_twice_after_replacement() {
    let fixture = Fixture::new("aliases");
    let alias = fixture.dir.join("same-name-by-link.d88");
    fs::hard_link(&fixture.source, &alias).unwrap();
    let mut session = open_desktop(fixture.launch(Some(disk(alias.clone()))))
        .unwrap()
        .session;
    let original = FsStorage.read_media(&fixture.source).unwrap().source;
    session.automatic_frame().unwrap().unwrap();
    assert_eq!(read_guest_sector(&session, Drive::Two), &[0x5a; 256]);
    assert_eq!(fs::read(&fixture.source).unwrap(), d88(b'A'));
    session.flush_disks(&FsStorage, false).unwrap();
    let first = FsStorage.read_media(&fixture.source).unwrap();
    assert_ne!(first.source.file_id, original.file_id);
    assert_eq!(first.container.sector_data(0, 0, 0), Some(&[0x5a; 256][..]));

    session
        .set_write_protect(Drive::Two, true, &FsStorage, false)
        .unwrap();
    assert!(
        session
            .snapshot()
            .mounted_media
            .iter()
            .flatten()
            .all(|disk| disk.write_protected)
    );
    session.change_mount(Drive::Two, None, &FsStorage).unwrap();
    session
        .change_mount(Drive::Two, Some(disk(alias)), &FsStorage)
        .unwrap();
    assert!(
        session.snapshot().mounted_media[1]
            .as_ref()
            .unwrap()
            .write_protected
    );
    session
        .set_write_protect(Drive::One, false, &FsStorage, false)
        .unwrap();
    session.reset(Reset::Warm, &FsStorage, &[]).unwrap();
    session.automatic_frame().unwrap().unwrap();
    session.flush_disks(&FsStorage, false).unwrap();
    let second = FsStorage.read_media(&fixture.source).unwrap();
    assert_ne!(second.source.file_id, first.source.file_id);
    assert_eq!(second.source.source_revision, first.source.source_revision);
}

#[test]
fn exchange_eject_protection_and_shutdown_recover_only_after_full_source_restore() {
    for operation in ["exchange", "eject", "protect", "close"] {
        let fixture = Fixture::new(operation);
        let mut session = open_desktop(fixture.launch(None)).unwrap().session;
        session.automatic_frame().unwrap().unwrap();
        assert_eq!(read_guest_sector(&session, Drive::One), &[0x5a; 256]);
        let request = |session: &mut Session, retry| match operation {
            "exchange" | "eject" => {
                let disk = (operation == "exchange").then(|| disk(fixture.candidate.clone()));
                if retry {
                    session.retry_mount(Drive::One, disk, &FsStorage)
                } else {
                    session.change_mount(Drive::One, disk, &FsStorage)
                }
                .map(|result| assert_eq!(result.value, MountStatus::Committed))
            }
            "protect" => session
                .set_write_protect(Drive::One, true, &FsStorage, retry)
                .map(|result| assert_eq!(result.value, MountStatus::Committed)),
            "close" => session.close_media(&FsStorage, retry),
            _ => unreachable!(),
        };
        let external = d88(b'X');
        fs::write(&fixture.source, &external).unwrap();
        assert_conflict(request(&mut session, false));
        assert_conflict(request(&mut session, true));
        assert_eq!(fs::read(&fixture.source).unwrap(), external);
        assert_eq!(read_guest_sector(&session, Drive::One), &[0x5a; 256]);
        assert!(
            !session.snapshot().mounted_media[0]
                .as_ref()
                .unwrap()
                .write_protected
        );
        if operation == "close" {
            assert_eq!(session.snapshot().mode, SessionMode::Closing);
            assert!(session.cancel_close().unwrap());
            assert_eq!(session.snapshot().mode, SessionMode::Running);
            assert_eq!(fs::read(&fixture.source).unwrap(), external);
        }
        fixture.restore_source_with_new_identity();
        request(&mut session, true).unwrap();
        let saved = FsStorage.read_media(&fixture.source).unwrap();
        assert_eq!(saved.container.sector_data(0, 0, 0), Some(&[0x5a; 256][..]));
        match operation {
            "exchange" => {
                // The drive stays empty for 500 ms of guest time before the new disk is in.
                for _ in 0..30 {
                    session.explicit_frame().unwrap();
                }
                assert_eq!(read_guest_sector(&session, Drive::One), &[b'B'; 256]);
            }
            "eject" => assert!(session.snapshot().mounted_media[0].is_none()),
            "protect" => assert!(
                session.snapshot().mounted_media[0]
                    .as_ref()
                    .unwrap()
                    .write_protected
            ),
            "close" => assert_eq!(session.snapshot().mode, SessionMode::Closing),
            _ => unreachable!(),
        }
    }
}

#[test]
fn headless_protection_keeps_the_session_delta_and_never_writes_the_source() {
    let fixture = Fixture::new("headless");
    let mut session = open_headless(fixture.launch(None)).unwrap().session;
    session.explicit_frame().unwrap();
    session
        .set_write_protect(Drive::One, true, &FsStorage, false)
        .unwrap();
    assert_eq!(read_guest_sector(&session, Drive::One), &[0x5a; 256]);
    session.close_media(&FsStorage, false).unwrap();
    assert_eq!(read_guest_sector(&session, Drive::One), &[0x5a; 256]);
    assert_eq!(fs::read(&fixture.source).unwrap(), d88(b'A'));
}

fn wait_until(mut check: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while !check() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for the guest owner"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn desktop_runtime_saves_media_while_the_window_is_open() {
    use pc88_app::{Runtime, RuntimeRequest};

    let fixture = Fixture::new("periodic");
    let session = open_desktop(fixture.launch(None)).unwrap().session;
    let runtime = Runtime::start(
        session,
        FsStorage,
        vec![fixture.dir.clone()],
        |_| {},
        |_| {},
    )
    .unwrap();
    wait_until(|| {
        FsStorage
            .read_media(&fixture.source)
            .is_ok_and(|disk| disk.container.sector_data(0, 0, 0) == Some(&[0x5a; 256][..]))
    });
    assert!(!runtime.is_finished());
    runtime
        .send_control(RuntimeRequest::Close { retry: false })
        .unwrap();
    wait_until(|| runtime.is_finished());
    assert!(runtime.stop().unwrap().error.is_none());
}

#[test]
fn desktop_runtime_can_cancel_close_and_retry_from_the_same_paused_state() {
    use pc88_app::{Runtime, RuntimeRequest};

    let fixture = Fixture::new("runtime-recovery");
    let mut session = open_desktop(fixture.launch(None)).unwrap().session;
    session.explicit_frame().unwrap();
    fs::write(&fixture.source, d88(b'X')).unwrap();
    let runtime = Runtime::start(
        session,
        FsStorage,
        vec![fixture.dir.clone()],
        |_| {},
        |_| {},
    )
    .unwrap();
    let before = runtime.snapshot();
    runtime
        .send_control(RuntimeRequest::Close { retry: false })
        .unwrap();
    wait_until(|| runtime.close_failure().is_some());
    assert_eq!(runtime.snapshot().mode, SessionMode::Closing);
    runtime.send_control(RuntimeRequest::CancelClose).unwrap();
    wait_until(|| runtime.snapshot().mode == SessionMode::Paused);
    let restored = runtime.snapshot();
    assert_eq!(before.guest_tick, restored.guest_tick);
    assert_eq!(before.mounted_media, restored.mounted_media);
    assert_eq!(fs::read(&fixture.source).unwrap(), d88(b'X'));
    fixture.restore_source_with_new_identity();
    runtime
        .send_control(RuntimeRequest::Close { retry: true })
        .unwrap();
    wait_until(|| runtime.is_finished());
    assert!(runtime.stop().unwrap().error.is_none());
    assert_eq!(
        FsStorage
            .read_media(&fixture.source)
            .unwrap()
            .container
            .sector_data(0, 0, 0),
        Some(&[0x5a; 256][..])
    );
}
