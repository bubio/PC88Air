use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, atomic::AtomicBool};
use std::thread;
use std::time::{Duration, Instant};

use pc88_app::storage::{MediaLoad, MediaSource, RhythmLoad, RomLoad, StorageError, WriteBack};
use pc88_app::{
    AutomationConnection, BootConfig, Drive, InitialDisk, Launch, Runtime, RuntimeRequest,
    SessionMode, open_session,
};
use pc88_storage::FsStorage;

use super::*;

const TIMEOUT: Duration = Duration::from_secs(10);

struct GatedStorage {
    entered: SyncSender<()>,
    release: Receiver<()>,
    writes: Arc<AtomicUsize>,
    failing: Arc<AtomicBool>,
}

impl RomStorage for GatedStorage {
    fn read_roms(&self, paths: &[PathBuf]) -> Result<RomLoad, StorageError> {
        FsStorage.read_roms(paths)
    }

    fn read_rhythm(&self, directory: &Path) -> RhythmLoad {
        FsStorage.read_rhythm(directory)
    }
}

impl MediaStorage for GatedStorage {
    fn read_media(&self, path: &Path) -> Result<MediaLoad, StorageError> {
        FsStorage.read_media(path)
    }

    fn write_back(&self, request: WriteBack<'_>) -> Result<MediaSource, StorageError> {
        if self.writes.fetch_add(1, Ordering::AcqRel) == 0 {
            self.entered.send(()).unwrap();
            self.release.recv_timeout(TIMEOUT).unwrap();
        }
        if self.failing.load(Ordering::Acquire) {
            return Err(StorageError::Conflict {
                path: request.source.canonical_path.clone(),
                reason: "test write-back failure".into(),
            });
        }
        FsStorage.write_back(request)
    }
}

struct Fixture(PathBuf);

impl Fixture {
    fn new(case: usize) -> Self {
        let dir =
            std::env::temp_dir().join(format!("pc88air-automation-{}-{case}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        for (file, label) in [("original.d88", b'A'), ("replacement.d88", b'B')] {
            let mut disk = vec![0; 0x2c0 + 256];
            let size = disk.len() as u32;
            disk[0] = label;
            disk[0x1c..0x20].copy_from_slice(&size.to_le_bytes());
            disk[0x20..0x24].copy_from_slice(&0x2b0u32.to_le_bytes());
            disk[0x2b0..0x2b6].copy_from_slice(&[0, 0, 1, 1, 1, 0]);
            disk[0x2be..0x2c0].copy_from_slice(&256u16.to_le_bytes());
            fs::write(dir.join(file), disk).unwrap();
        }
        let mut rom = vec![0xf3];
        for (port, value) in [
            (0xff, 0x99),
            (0xff, 0xf),
            (0xfd, 1),
            (0xff, 0xe),
            (0xfd, 1),
            (0xfd, 0),
            (0xfd, 0),
            (0xfd, 1),
        ] {
            rom.extend([0x3e, value, 0xd3, port]);
        }
        rom.extend([0x06, 0, 0x3e, 0x5a, 0xd3, 0xfd, 0x10, 0xfc, 0x76]);
        fs::write(dir.join("N88.ROM"), rom).unwrap();
        Self(dir)
    }

    fn disk(&self, file: &str) -> InitialDisk {
        InitialDisk {
            path: self.0.join(file),
            image_index: 0,
            write_protected: false,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rpc(port: u16, auth: &AutomationConnection, id: u32, name: &str, arguments: &str) -> String {
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    socket.set_read_timeout(Some(TIMEOUT)).unwrap();
    let body = format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{name}","arguments":{arguments}}}}}"#
    );
    write!(socket, "POST /mcp HTTP/1.1\r\nHost: localhost:{port}\r\nAuthorization: Bearer {}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", auth.token, body.len()).unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    response
}

fn wait_for<T>(mut condition: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + TIMEOUT;
    loop {
        if let Some(value) = condition() {
            return value;
        }
        assert!(
            Instant::now() < until,
            "timed out waiting for desktop automation"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn desktop_automation_orders_media_conflicts_close_and_restart() {
    for (case, (ui_first, replace, fail, port_conflict, close_first)) in [
        (true, true, false, false, true),
        (true, false, true, false, true),
        (false, true, false, false, true),
        (false, false, true, false, true),
        (false, true, true, true, true),
        (true, false, false, false, false),
        (false, true, false, false, false),
    ]
    .into_iter()
    .enumerate()
    {
        let fixture = Fixture::new(case);
        let dirs = [fixture.0.clone()];
        let mut session = open_session(
            &FsStorage,
            &FsStorage,
            Launch {
                rom_directories: &dirs,
                rhythm_directory: &fixture.0,
                config: BootConfig::default(),
                mode: SessionMode::Paused,
                disks: [Some(fixture.disk("original.d88")), None],
                calendar: None,
            },
        )
        .unwrap()
        .session;
        session.execute_frames(NonZeroU32::MIN).unwrap();
        let original = session.snapshot();
        let (entered, saved) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel(1);
        let writes = Arc::new(AtomicUsize::new(0));
        let failing = Arc::new(AtomicBool::new(fail));
        let storage = GatedStorage {
            entered,
            release: gate,
            writes: Arc::clone(&writes),
            failing: Arc::clone(&failing),
        };
        // Port 0 lets the OS pick a free port, so another emulator on the
        // default port cannot fail this test.
        let automation = DesktopAutomation::new(true, 0);
        let port = automation.listening.as_ref().unwrap().0.address().port();
        let control = automation.control.clone();
        let runtime = Runtime::start_with_automation(
            session,
            storage,
            dirs.into(),
            |_| {},
            |_| {},
            automation,
        )
        .unwrap();
        let auth = runtime.automation_connection().unwrap();
        let (reply, result) = mpsc::sync_channel(1);
        let ui_change = RuntimeRequest::ChangeMedia {
            drive: Drive::One,
            disk: replace.then(|| fixture.disk("replacement.d88")),
            retry: false,
            reply,
        };
        let mcp = if ui_first {
            runtime.request(ui_change).unwrap();
            None
        } else {
            let auth = auth.clone();
            let (tool, arguments) = if replace {
                let candidate = fixture.disk("replacement.d88");
                (
                    "mount_disk",
                    format!(
                        r#"{{"drive":1,"path":{:?}}}"#,
                        candidate.path.to_string_lossy()
                    ),
                )
            } else {
                ("eject_disk", r#"{"drive":1}"#.to_owned())
            };
            Some(thread::spawn(move || {
                rpc(port, &auth, 21, tool, &arguments)
            }))
        };
        saved.recv_timeout(TIMEOUT).unwrap();
        if ui_first {
            let busy = rpc(port, &auth, 22, "eject_disk", r#"{"drive":1}"#);
            assert!(
                busy.starts_with("HTTP/1.1 200")
                    && busy.contains(r#""id":22"#)
                    && busy.contains("busy"),
                "{busy}"
            );
        } else {
            let (reply, result) = mpsc::sync_channel(1);
            runtime
                .request(RuntimeRequest::ChangeMedia {
                    drive: Drive::One,
                    disk: None,
                    retry: false,
                    reply,
                })
                .unwrap();
            assert!(
                result
                    .recv_timeout(TIMEOUT)
                    .unwrap()
                    .unwrap_err()
                    .contains("busy")
            );
        }
        if !close_first {
            release.send(()).unwrap();
            if let Some(mcp) = mcp {
                let response = mcp.join().unwrap();
                assert!(
                    response.starts_with("HTTP/1.1 200")
                        && response.contains(r#""id":21"#)
                        && response.contains(r#""isError":false"#),
                    "{response}"
                );
            } else {
                result.recv_timeout(TIMEOUT).unwrap().unwrap();
            }
            let committed = wait_for(|| {
                let observed = runtime.snapshot();
                (observed.mounted_media != original.mounted_media).then_some(observed)
            });
            assert_eq!(
                committed.mounted_media[0]
                    .as_ref()
                    .map(|media| media.name.as_slice()),
                replace.then_some(b"B".as_slice())
            );
            runtime
                .send_control(RuntimeRequest::Close { retry: false })
                .unwrap();
            wait_for(|| runtime.is_finished().then_some(()));
            assert_eq!(
                runtime.stop().unwrap().session.snapshot().mounted_media,
                committed.mounted_media
            );
            assert_eq!(writes.load(Ordering::Acquire), 1);
            continue;
        }
        let other_auth = auth.clone();
        let queued =
            thread::spawn(move || rpc(port, &other_auth, 23, "eject_disk", r#"{"drive":2}"#));
        wait_for(|| control.reserve(Drive::Two).is_none().then_some(()));
        runtime
            .send_control(RuntimeRequest::Close { retry: false })
            .unwrap();
        wait_for(|| {
            TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                .is_err()
                .then_some(())
        });
        release.send(()).unwrap();
        if let Some(mcp) = mcp {
            let response = mcp.join().unwrap();
            assert!(
                response.starts_with("HTTP/1.1 200")
                    && response.contains(r#""id":21"#)
                    && response.contains(r#""isError":true"#)
                    && response.contains("canceled: shutdown"),
                "{response}"
            );
        } else {
            let result = result.recv_timeout(TIMEOUT).unwrap().unwrap_err();
            assert!(result.contains("canceled: shutdown"), "{result}");
            assert_eq!(result.contains("save failed"), fail, "{result}");
        }
        let canceled = queued.join().unwrap();
        assert!(
            canceled.starts_with("HTTP/1.1 200")
                && canceled.contains(r#""id":23"#)
                && canceled.contains("Canceled: shutdown"),
            "{canceled}"
        );
        let mut expected_media = original.mounted_media.clone();
        if fail {
            wait_for(|| runtime.close_failure());
            let conflict =
                port_conflict.then(|| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap());
            runtime.send_control(RuntimeRequest::CancelClose).unwrap();
            wait_for(|| (runtime.snapshot().mode == SessionMode::Paused).then_some(()));
            assert_eq!(runtime.snapshot().guest_tick, original.guest_tick);
            assert_eq!(runtime.snapshot().mounted_media, original.mounted_media);
            assert_eq!(writes.load(Ordering::Acquire), 2);
            if port_conflict {
                assert!(wait_for(|| runtime.diagnostic()).contains("Cannot restart local MCP"));
                assert!(runtime.automation_connection().is_none());
                drop(conflict);
            } else {
                let restored = runtime.automation_connection().unwrap();
                assert!(restored.token == auth.token);
                assert_eq!(restored.endpoint, auth.endpoint);
                let reply = rpc(port, &auth, 24, "status", "{}");
                assert!(reply.starts_with("HTTP/1.1 200") && reply.contains(r#""isError":false"#));
            }
            failing.store(false, Ordering::Release);
            if !port_conflict {
                if ui_first {
                    let retry = rpc(port, &auth, 25, "eject_disk", r#"{"drive":1}"#);
                    assert!(
                        retry.starts_with("HTTP/1.1 200")
                            && retry.contains(r#""id":25"#)
                            && retry.contains(r#""isError":false"#),
                        "{retry}"
                    );
                } else {
                    let (reply, outcome) = mpsc::sync_channel(1);
                    runtime
                        .request(RuntimeRequest::ChangeMedia {
                            drive: Drive::One,
                            disk: None,
                            retry: true,
                            reply,
                        })
                        .unwrap();
                    outcome.recv_timeout(TIMEOUT).unwrap().unwrap();
                }
                wait_for(|| runtime.snapshot().mounted_media[0].is_none().then_some(()));
                expected_media[0] = None;
            }
            runtime
                .send_control(RuntimeRequest::Close { retry: false })
                .unwrap();
        }
        wait_for(|| runtime.is_finished().then_some(()));
        let hosted = runtime.stop().unwrap();
        assert_eq!(hosted.session.snapshot().mounted_media, expected_media);
        assert_eq!(writes.load(Ordering::Acquire), if fail { 3 } else { 1 });
        assert_eq!(
            &fs::read(fixture.0.join("original.d88")).unwrap()[0x2c0..],
            &[0x5a; 256]
        );
    }
}
