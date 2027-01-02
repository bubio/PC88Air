#![cfg(windows)]

use pc88_app::{BootConfig, Session, SessionMode};
use pc88_sdl::{WindowOptions, run_window};
use pc88_storage::FsStorage;
use sdl3::event::Event;
use sdl3::keyboard::{Keycode, Mod, Scancode};

#[test]
#[ignore = "requires SDL video and audio drivers"]
fn f12_saves_only_the_guest_and_ignores_repeat() {
    if std::env::var_os("PC88AIR_CAPTURE_CHILD").is_none() {
        let folder = std::env::temp_dir().join(format!("pc88air-f12-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env("USERPROFILE", &folder)
            .env("PC88AIR_CAPTURE_CHILD", "1")
            .args([
                "--ignored",
                "--exact",
                "f12_saves_only_the_guest_and_ignores_repeat",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        let shots = folder.join("Pictures/PC88Air");
        let files: Vec<_> = std::fs::read_dir(&shots)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1);
        assert!(
            files[0]
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("テスト-")
        );
        let png = std::fs::read(&files[0]).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[16..20], &640u32.to_be_bytes());
        assert_eq!(&png[20..24], &400u32.to_be_bytes());
        std::fs::remove_file(&files[0]).unwrap();
        std::fs::remove_dir(shots).unwrap();
        std::fs::remove_dir(folder.join("Pictures")).unwrap();
        std::fs::remove_dir(folder).unwrap();
        return;
    }
    let sdl = sdl3::init().unwrap();
    let events = sdl.event().unwrap();
    let session = Session::new(
        BootConfig::default(),
        SessionMode::Running,
        Default::default(),
        Default::default(),
    );
    let mut sent = false;
    let options = WindowOptions {
        hidden: true,
        // The saved picture stays 640x400 however the window is scaled.
        fit_scaling: true,
        frame_limit: Some(30),
        save_screenshot: Some(|frame, _| {
            pc88air::save_screenshot(frame, Some(std::path::Path::new("テスト.d88")))
        }),
        ..WindowOptions::default()
    };
    let hosted = run_window(
        session,
        FsStorage,
        vec![],
        options,
        |_| {},
        |_, _| {
            if !sent {
                sent = true;
                // SAFETY: The presentation callback runs on the SDL thread while
                // the single test window lives. Only the returned array is owned.
                let window_id = unsafe {
                    let mut count = 0;
                    let windows = sdl3::sys::video::SDL_GetWindows(&mut count);
                    assert!(!windows.is_null() && count == 1);
                    let id = sdl3::sys::video::SDL_GetWindowID(*windows).0;
                    sdl3::sys::stdinc::SDL_free(windows.cast());
                    id
                };
                for repeat in [false, true] {
                    events
                        .push_event(Event::KeyDown {
                            timestamp: 0,
                            window_id,
                            keycode: Some(Keycode::F12),
                            scancode: Some(Scancode::F12),
                            keymod: Mod::NOMOD,
                            repeat,
                            which: 0,
                            raw: 0,
                        })
                        .unwrap();
                }
            }
        },
    )
    .unwrap();
    assert!(hosted.error.is_none());
}
